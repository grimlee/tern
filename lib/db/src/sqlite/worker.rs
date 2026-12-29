//! A [`Conn`] on its own thread, so the UI never waits for SQLite or DuckDB.
//!
//! The UI hands the worker [`Op`]s ([`Engine::submit`]) whose events it
//! drains ([`Engine::drain`]). They run one at a time, in order, on an
//! [`engine::Session`] (or a DuckDB session in Route B dual-engine mode), and
//! the UI checks once the window's [`Wake`] fires (the worker wakes it after
//! every job). A long statement stops at [`Engine::interrupt`]
//! (`sqlite3_interrupt`); a long op (import, export) reports
//! [`Event::Progress`] and stops at its next report once
//! [`Engine::cancel`]ed.
//!
//! ```ignore
//! let db = Db::spawn(wake);
//! let opened = db.submit(Op::Open { target, options, quotes, project: None });
//! // later, on the UI thread after a wake:
//! for (ticket, event) in db.drain() { … }
//! ```

use std::{
	sync::{
		Arc,
		atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
	},
	thread,
	time::Duration,
};

use parking_lot::Mutex;
use stencil_thread::{Builder, Qos, Wake};

use crate::sqlite::{
	conn::Log,
	duckdb::{self, DuckSession},
	engine::{self, Canceled, Generations},
	ident,
	ops::{Engine, Event, Landed, Op, PageCaps, Reply, Status, Ticket},
};

/// A job for the worker.
enum Job {
	/// Holds the worker until the sender goes (tests queue behind it).
	#[cfg(test)]
	Hold(flume::Receiver<()>),
	/// An op and its ticket.
	Op(Ticket, Box<Op>),
	/// The data file being read whole got on, or ended
	/// ([`engine::Session::poll_load`]).
	Load,
}

struct DuckActive {
	ticket: Ticket,
	model:  Option<(u32, u64)>,
	handle: Arc<::duckdb::InterruptHandle>,
}

/// What the UI and the worker share.
struct Shared {
	/// Interrupts the open connection's running statement.
	interrupt:   Mutex<Option<rusqlite::InterruptHandle>>,
	duck_active: Mutex<Option<DuckActive>>,
	duck_chunk:  AtomicUsize,
	/// Jobs queued or running.
	queued:      AtomicUsize,
	/// Ops' events not drained yet.
	events:      Mutex<Vec<(Ticket, Event)>>,
}

/// The UI's handle on a connection running on its own thread. Dropping it
/// interrupts what runs and lets the thread finish on its own.
pub struct Db {
	/// Where jobs go.
	jobs:        flume::Sender<Job>,
	/// The interrupt handle and the queue depth.
	shared:      Arc<Shared>,
	/// The connection's statement log.
	log:         Log,
	/// The last ticket given.
	ticket:      AtomicU64,
	/// Each model's current generation.
	generations: Generations,
	/// Stops the Execute SQL run under way before its next statement.
	halt:        Arc<AtomicBool>,
	/// The tickets given up on.
	canceled:    Canceled,
}

impl Db {
	/// Starts a worker with no database open (send [`Op::Open`]).
	pub fn spawn(wake: Wake) -> Self {
		Self::spawn_with(wake, PageCaps::default())
	}

	/// Starts a worker with no database open whose pages carry at most what
	/// `caps` allows (an engine serving another host's window).
	pub fn spawn_with(wake: Wake, caps: PageCaps) -> Self {
		Self::spawn_backend(wake, caps, false)
	}

	/// Starts an explicitly SQLite-only worker, including in-memory targets.
	pub fn spawn_sqlite(wake: Wake) -> Self {
		Self::spawn_backend(wake, PageCaps::default(), true)
	}

	fn spawn_backend(wake: Wake, caps: PageCaps, sqlite_only: bool) -> Self {
		let (jobs, inbox) = flume::unbounded::<Job>();
		let shared = Arc::new(Shared {
			interrupt:   Mutex::new(None),
			duck_active: Mutex::new(None),
			duck_chunk:  AtomicUsize::new(0),
			queued:      AtomicUsize::new(0),
			events:      Mutex::new(Vec::new()),
		});
		let generations = Generations::default();
		let mut session = engine::Session::new(Arc::clone(&generations), caps);
		// The read of a data file asks the worker to report it and to put it
		// in place; it doesn't keep the worker alive.
		let poke = jobs.downgrade();
		let loads = Arc::clone(&shared);
		session.conn_mut().set_load_wake(Wake::new(move || {
			let Some(jobs) = poke.upgrade() else {
				return;
			};
			loads.queued.fetch_add(1, Ordering::AcqRel);
			if jobs.send(Job::Load).is_err() {
				loads.queued.fetch_sub(1, Ordering::AcqRel);
			}
		}));
		let log = session.conn().log().clone();
		let duck_log = log.clone();
		let duck_generations = Arc::clone(&generations);
		let halt = session.halt();
		let duck_halt = Arc::clone(&halt);
		let canceled = session.canceled();
		let finished = Arc::clone(&canceled);
		let worker = Arc::clone(&shared);
		// A dedicated thread: it blocks on the job channel and on SQLite/DuckDB.
		// The user waits on its pages and query results.
		Builder::new("sqlite", Qos::User)
			.spawn(move || {
				tracing::debug!("sqlite worker started");
				let mut session = session;
				let mut duck: Option<DuckSession> = None;
				for job in inbox {
					// Ops answered by this job; an op waiting for a data file
					// stays queued until it is.
					let mut answered = 0;
					{
						let _span = tracing::debug_span!("sqlite_job").entered();
						let mut out = |ticket: Ticket, event: Event| {
							if matches!(event, Event::Done(_)) {
								finished.lock().remove(&ticket);
								answered += 1;
							}
							worker.events.lock().push((ticket, event));
							wake.wake();
						};
						match job {
							#[cfg(test)]
							Job::Hold(wait) => {
								wait.recv().ok();
								answered += 1;
							},
							Job::Op(ticket, op) => match *op {
								Op::Open { target, options, quotes, project }
									if !sqlite_only
										&& project.is_none()
										&& duckdb::should_use_duckdb(&target) =>
								{
									ident::set_quotes(quotes);
									worker.interrupt.lock().take();
									worker.duck_chunk.store(0, Ordering::Release);
									let _ = session.conn_mut().close();
									duck = None;
									let reply = Reply::Opened(
										DuckSession::open(target, &options, duck_log.clone()).map(
											|(d, opened)| {
												worker.duck_chunk.store(d.page_chunk(), Ordering::Release);
												duck = Some(d);
												Box::new(opened)
											},
										),
									);
									out(ticket, Event::Done(Box::new(reply)));
								},
								Op::Open { target, options, quotes, project } => {
									worker.duck_chunk.store(0, Ordering::Release);
									duck = None;
									session.run(
										ticket,
										Op::Open { target, options, quotes, project },
										&mut out,
									);
								},
								Op::Close if duck.is_some() => {
									worker.duck_chunk.store(0, Ordering::Release);
									duck = None;
									let reply = Reply::Landed(Landed {
										result: Ok(String::new()),
										status: Status::default(),
										schema: None,
									});
									out(ticket, Event::Done(Box::new(reply)));
								},
								other if duck.is_some() => {
									if let Some(d) = duck.as_mut() {
										let model = match &other {
											Op::Page { model, generation, .. }
											| Op::Count { model, generation, .. } => Some((*model, *generation)),
											_ => None,
										};
										*worker.duck_active.lock() =
											Some(DuckActive { ticket, model, handle: d.interrupt_handle() });
										let canceled = || finished.lock().contains(&ticket);
										let reply = if canceled() {
											other.failed(String::from("Operation canceled"), d.status())
										} else {
											let mut forward = |ev: Event| out(ticket, ev);
											d.apply(
												other,
												&duck_generations,
												caps,
												&duck_halt,
												&canceled,
												&mut forward,
											)
										};
										worker.duck_active.lock().take();
										out(ticket, Event::Done(Box::new(reply)));
									}
								},
								other => session.run(ticket, other, &mut out),
							},
							Job::Load => {
								session.poll_load(&mut out);
								answered += 1;
							},
						}
					}
					*worker.interrupt.lock() = session.conn().interrupt_handle();
					worker.queued.fetch_sub(answered, Ordering::AcqRel);
					wake.wake();
				}
				drop(duck);
				if let Err(error) = session.conn_mut().close() {
					tracing::warn!(error = %error, "cannot close the database as the worker ends");
				}
				tracing::debug!("sqlite worker done");
			})
			.expect("spawning the sqlite worker");
		Self { jobs, shared, log, ticket: AtomicU64::new(0), generations, halt, canceled }
	}

	/// Queues `job`, counting it.
	fn send(&self, job: Job) {
		self.shared.queued.fetch_add(1, Ordering::AcqRel);
		if self.jobs.send(job).is_err() {
			self.shared.queued.fetch_sub(1, Ordering::AcqRel);
		}
	}

	/// Blocks until no op is queued or running (tests, headless tools).
	pub fn settle(&self) {
		while self.busy() {
			thread::sleep(Duration::from_millis(1));
		}
	}
}

impl Engine for Db {
	fn submit(&self, op: Op) -> Ticket {
		if matches!(&op, Op::RunStart { .. }) {
			self.halt.store(false, Ordering::Relaxed);
		}
		let ticket = self.ticket.fetch_add(1, Ordering::Relaxed) + 1;
		self.send(Job::Op(ticket, Box::new(op)));
		ticket
	}

	fn drain(&self) -> Vec<(Ticket, Event)> {
		std::mem::take(&mut *self.shared.events.lock())
	}

	/// `sqlite3_interrupt`: the running statement fails with
	/// `SQLITE_INTERRUPT`.
	fn interrupt(&self) {
		self.halt.store(true, Ordering::Relaxed);
		if let Some(active) = self.shared.duck_active.lock().as_ref() {
			active.handle.interrupt();
		} else if let Some(handle) = self.shared.interrupt.lock().as_ref() {
			handle.interrupt();
		}
	}

	/// Every op still answers: a long one canceled before it started
	/// stops at its first progress report.
	fn cancel(&self, ticket: Ticket) {
		if ticket <= self.ticket.load(Ordering::Relaxed) {
			self.canceled.lock().insert(ticket);
			if let Some(active) = self.shared.duck_active.lock().as_ref()
				&& active.ticket == ticket
			{
				active.handle.interrupt();
			}
		}
	}

	fn stale(&self, model: u32, generation: u64) {
		let mut generations = self.generations.lock();
		let current = generations.entry(model).or_default();
		*current = (*current).max(generation);
		drop(generations);
		if let Some(active) = self.shared.duck_active.lock().as_ref()
			&& active
				.model
				.is_some_and(|(m, old)| m == model && old < generation)
		{
			active.handle.interrupt();
		}
	}

	/// The connection's statement log (the SQL Log), readable while jobs run.
	fn log(&self) -> &Log {
		&self.log
	}

	fn chunk(&self, preferred: usize) -> usize {
		let cap = self.shared.duck_chunk.load(Ordering::Acquire);
		if cap == 0 {
			preferred
		} else {
			preferred.min(cap)
		}
	}

	fn busy(&self) -> bool {
		self.shared.queued.load(Ordering::Acquire) > 0
	}
}

impl Drop for Db {
	fn drop(&mut self) {
		self.interrupt();
	}
}

#[cfg(test)]
mod tests {
	use std::time::{Duration, Instant};

	use stencil_thread::Wake;

	use super::{Db, Job};
	use crate::sqlite::{
		conn::{OpenOptions, Target},
		ident::Quotes,
		import::{ImportOptions, Source},
		ops::{Engine as _, Event, Failed, Op, Reply},
	};

	/// Opens a memory database on `db`.
	fn open(db: &Db) {
		db.submit(Op::Open {
			target:  Target::Memory,
			options: OpenOptions::default(),
			quotes:  Quotes::Double,
			project: None,
		});
		db.settle();
		assert!(matches!(
			db.drain().as_slice(),
			[(_, Event::Done(reply))] if matches!(**reply, Reply::Opened(Ok(_)))
		));
	}

	#[test]
	fn ops_answer_under_their_tickets() {
		let db = Db::spawn_sqlite(Wake::Noop);
		// Holds the worker until the ops below are queued (and one canceled).
		let (go, wait) = flume::bounded::<()>(0);
		db.send(Job::Hold(wait));
		let open = db.submit(Op::Open {
			target:  Target::Memory,
			options: OpenOptions::default(),
			quotes:  Quotes::Double,
			project: None,
		});
		let canceled = db.submit(Op::CsvImport {
			source: Source::Text(String::from("1,2\n3,4\n")),
			table:  String::from("t"),
			opts:   ImportOptions::default(),
		});
		db.cancel(canceled);
		let value = db.submit(Op::Value { sql: String::from("SELECT count(*) FROM sqlite_schema") });
		go.send(()).unwrap();
		db.settle();
		let events: Vec<_> = db
			.drain()
			.into_iter()
			.filter(|(_, e)| matches!(e, Event::Done(_)))
			.collect();
		assert_eq!(events.len(), 3, "every op answers");
		assert!(
			matches!(&events[0], (t, Event::Done(r)) if matches!(**r, Reply::Opened(Ok(_))) && *t == open)
		);
		assert!(
			matches!(&events[1], (t, Event::Done(r)) if matches!(**r, Reply::Imported(Err(None))) && *t == canceled),
			"the canceled import stops at its first report"
		);
		assert!(
			matches!(
				&events[2],
				(t, Event::Done(r)) if matches!(**r, Reply::Value(Ok(crate::sqlite::Value::Integer(0)))) && *t == value
			),
			"and takes its table back"
		);
		assert!(db.drain().is_empty());
	}

	#[test]
	fn interrupt_stops_the_running_job() {
		let db = Db::spawn_sqlite(Wake::Noop);
		open(&db);
		db.submit(Op::Count {
			snapshot:   None,
			model:      0,
			generation: 0,
			sql:        String::from(
				"WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM c) SELECT i FROM c",
			),
			count_sql:  None,
			whole:      None,
		});
		assert!(db.busy());
		// An interrupt before the statement starts is lost: repeat until one
		// lands while it runs.
		let deadline = Instant::now() + Duration::from_secs(10);
		let stopped = loop {
			db.interrupt();
			if let Some((_, Event::Done(reply))) = db.drain().into_iter().next() {
				break reply;
			}
			assert!(Instant::now() < deadline, "the job never stopped");
			std::thread::sleep(Duration::from_millis(10));
		};
		assert!(matches!(*stopped, Reply::Counted(Err(Failed::Sql(_)))), "{stopped:?}");
		db.submit(Op::Value { sql: String::from("SELECT 1") });
		db.settle();
		assert!(matches!(
			db.drain().as_slice(),
			[(_, Event::Done(reply))] if matches!(**reply, Reply::Value(Ok(crate::sqlite::Value::Integer(1))))
		));
	}
	#[test]
	fn duckdb_interrupts_native_queries_and_reuses_connection() {
		let db = Db::spawn(Wake::Noop);
		open(&db);
		assert_eq!(db.chunk(50_000), 10_000);
		let ticket = db.submit(Op::Value {
			sql: String::from("SELECT sum(sin(i*j)) FROM range(1000000) a(i), range(1000000) b(j)"),
		});
		let deadline = Instant::now() + Duration::from_secs(10);
		let interrupted = loop {
			if let Some(active) = db.shared.duck_active.lock().as_ref() {
				assert_eq!(active.ticket, ticket);
				active.handle.interrupt();
			}
			if let Some((_, Event::Done(reply))) = db.drain().into_iter().next() {
				break reply;
			}
			assert!(Instant::now() < deadline, "DuckDB query never stopped");
			std::thread::sleep(Duration::from_millis(5));
		};
		assert!(matches!(*interrupted, Reply::Value(Err(_))), "{interrupted:?}");
		db.submit(Op::Value { sql: String::from("SELECT 1") });
		db.settle();
		assert!(matches!(&db.drain()[0], (_, Event::Done(reply))
			if matches!(**reply, Reply::Value(Ok(crate::sqlite::Value::Integer(1))))));
	}

	#[test]
	fn duckdb_canceled_queued_job_does_not_execute() {
		let db = Db::spawn(Wake::Noop);
		open(&db);
		let (go, wait) = flume::bounded::<()>(0);
		db.send(Job::Hold(wait));
		let canceled = db.submit(Op::Value { sql: "SELECT 2".into() });
		db.cancel(canceled);
		let valid = db.submit(Op::Value { sql: "SELECT 1".into() });
		go.send(()).unwrap();
		db.settle();
		let events = db.drain();
		assert!(
			matches!(&events[0], (t, Event::Done(reply)) if *t == canceled && matches!(**reply, Reply::Value(Err(_))))
		);
		assert!(
			matches!(&events[1], (t, Event::Done(reply)) if *t == valid && matches!(**reply, Reply::Value(Ok(crate::sqlite::Value::Integer(1)))))
		);
	}

	#[test]
	fn duckdb_worker_pages_831039_rows_and_exports_captured_result_without_replay() {
		use crate::sqlite::{
			Value,
			export::DataFormat,
			ident::ObjectId,
			ops::{Dest, Given},
			query::{Direction, OrderBy, Query},
			run::{Outcome, Scope, Step},
		};
		let db = Db::spawn(Wake::Noop);
		open(&db);
		let done = |op| {
			let ticket = db.submit(op);
			db.settle();
			db.drain()
				.into_iter()
				.find_map(|(t, event)| match event {
					Event::Done(reply) if t == ticket => Some(*reply),
					_ => None,
				})
				.expect("worker reply")
		};
		let create = done(Op::RunStart {
			text:  "CREATE TABLE t AS SELECT i AS id FROM range(831039)t(i); CREATE TABLE probe(i \
			        INT);"
				.into(),
			scope: Scope::All,
			at:    0..0,
		});
		let Reply::Paused(created) = create else {
			panic!("expected run reply")
		};
		let schema = created.schema.expect("schema after create");
		let table: ObjectId = schema
			.browsables()
			.into_iter()
			.find(|id| id.name == "t")
			.unwrap();
		let mut q = Query::for_relation(table.clone(), schema.relation(&table).unwrap());
		q.order = vec![OrderBy::column("id", Direction::Ascending)];
		let count = done(Op::Count {
			snapshot:   None,
			model:      6,
			generation: 0,
			sql:        q.select_sql(true),
			count_sql:  Some(q.count_sql()),
			whole:      Some(table),
		});
		assert!(matches!(count, Reply::Counted(Ok(831_039))));
		let page = |start, asked| {
			done(Op::Page {
				snapshot: None,
				model: 6,
				generation: 0,
				sql: q.select_sql(true),
				start,
				asked,
				lead: 1,
				encoding: None,
				thumbs: false,
				ahead: None,
			})
		};
		let Reply::Paged(Ok(first)) = page(800_000, db.chunk(50_000) as u64) else {
			panic!("missing page")
		};
		assert_eq!(first.rows.len(), 10_000);
		assert_eq!(first.rows[0], [Value::Null, Value::Integer(800_000)]);
		assert!(!first.end);
		let Reply::Paged(Ok(last)) = page(830_000, db.chunk(50_000) as u64) else {
			panic!("missing last page")
		};
		assert_eq!(last.rows.len(), 1_039);
		assert!(last.end);
		let result = done(Op::RunStart {
			text:  "WITH ins AS (INSERT INTO probe VALUES (17) RETURNING i) SELECT i FROM ins;".into(),
			scope: Scope::All,
			at:    0..0,
		});
		let Reply::Paused(p) = result else {
			panic!("not a run")
		};
		let Ok(Some(Step::Statement(s))) = p.step else {
			panic!("missing statement")
		};
		let Outcome::Snapshot { id, .. } = s.outcome else {
			panic!("not captured")
		};
		assert!(matches!(
			done(Op::Count {
				snapshot:   Some(id),
				model:      7,
				generation: 0,
				sql:        "SELECT nextval('bad')".into(),
				count_sql:  None,
				whole:      None,
			}),
			Reply::Counted(Ok(1))
		));
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("result.csv");
		let format =
			DataFormat::Csv(crate::csv::CsvOptions { newline: "\n".into(), ..Default::default() });
		let exported =
			done(Op::Export { given: Given::Snapshot(id), format, dest: Dest::File(path.clone()) });
		assert!(matches!(exported, Reply::Exported(ref r) if matches!(r.as_slice(), [Ok(1)])));
		assert_eq!(std::fs::read_to_string(path).unwrap(), "i\n17\n");
		assert!(matches!(
			done(Op::Value { sql: "SELECT count(*) FROM probe".into() }),
			Reply::Value(Ok(Value::Integer(1)))
		));
	}

	#[test]
	fn duckdb_parquet_show_tables_after_browse_smoke() {
		use crate::sqlite::{
			Value,
			query::Query,
			run::{Outcome, Scope, Step},
		};

		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("fixture.parquet");
		let literal = path.to_string_lossy().replace('\\', "/").replace('\'', "''");
		let writer = ::duckdb::Connection::open_in_memory().unwrap();
		writer
			.execute_batch(&format!(
				"COPY (SELECT i, md5(i::VARCHAR) AS payload FROM range(1000000) t(i)) \
				 TO '{literal}' (FORMAT PARQUET, COMPRESSION UNCOMPRESSED)"
			))
			.unwrap();
		drop(writer);
		let bytes = std::fs::metadata(&path).unwrap().len();
		assert!(bytes > 32 * 1024 * 1024, "fixture too small: {bytes}");

		let db = Db::spawn(Wake::Noop);
		let done = |op| {
			let ticket = db.submit(op);
			let start = Instant::now();
			loop {
				if let Some(reply) = db.drain().into_iter().find_map(|(t, ev)| match ev {
					Event::Done(reply) if t == ticket => Some(*reply),
					_ => None,
				}) {
					break reply;
				}
				assert!(
					start.elapsed() < Duration::from_secs(30),
					"Parquet smoke: worker ticket {ticket} did not finish"
				);
				std::thread::sleep(Duration::from_millis(2));
			}
		};
		let Reply::Opened(Ok(opened)) = done(Op::Open {
			target:  Target::File { path, read_only: true },
			options: OpenOptions::default(),
			quotes:  Quotes::Double,
			project: None,
		}) else {
			panic!("failed opening synthetic Parquet");
		};
		let relation = opened.schema.browsables().into_iter().next().unwrap();
		let q = Query::for_relation(relation.clone(), opened.schema.relation(&relation).unwrap());
		let execute = |sql: &str, model: u32, expected: Value| {
			let Reply::Paused(paused) =
				done(Op::RunStart { text: sql.into(), scope: Scope::All, at: 0..0 })
			else {
				panic!("missing Execute reply: {sql}");
			};
			let Ok(Some(Step::Statement(statement))) = paused.step else {
				panic!("missing Execute statement: {sql}");
			};
			let Outcome::Snapshot { id, rows, .. } = statement.outcome else {
				panic!("Execute did not return snapshot: {sql}");
			};
			assert_eq!(rows, 1);
			let Reply::Paged(Ok(page)) = done(Op::Page {
				snapshot: Some(id),
				model,
				generation: 0,
				sql: sql.into(),
				start: 0,
				asked: 10,
				lead: 1,
				encoding: None,
				thumbs: false,
				ahead: None,
			}) else {
				panic!("missing Execute page: {sql}");
			};
			assert_eq!(page.rows, vec![vec![expected]]);
			assert!(matches!(
				done(Op::RunContinue),
				Reply::Paused(p) if matches!(p.step, Ok(None))
			));
		};

		execute("SELECT 42;", 10, Value::Integer(42));
		execute("SHOW TABLES;", 11, Value::Text("fixture".into()));
		assert!(matches!(
			done(Op::Page {
				snapshot: None,
				model: 12,
				generation: 0,
				sql: q.select_sql(true),
				start: 0,
				asked: 2000,
				lead: 1,
				encoding: None,
				thumbs: false,
				ahead: Some(28),
			}),
			Reply::Paged(Ok(_))
		));
		assert!(matches!(
			done(Op::Count {
				snapshot:   None,
				model:      12,
				generation: 0,
				sql:        q.select_sql(true),
				count_sql:  Some(q.count_sql()),
				whole:      Some(relation),
			}),
			Reply::Counted(Ok(1_000_000))
		));
		execute("SHOW TABLES;", 13, Value::Text("fixture".into()));
		execute("SELECT 42;", 14, Value::Integer(42));
	}
}
