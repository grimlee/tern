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

/// What the UI and the worker share.
struct Shared {
	/// Interrupts the open connection's running statement.
	interrupt: Mutex<Option<rusqlite::InterruptHandle>>,
	/// Jobs queued or running.
	queued:    AtomicUsize,
	/// Ops' events not drained yet.
	events:    Mutex<Vec<(Ticket, Event)>>,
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
		let (jobs, inbox) = flume::unbounded::<Job>();
		let shared = Arc::new(Shared {
			interrupt: Mutex::new(None),
			queued:    AtomicUsize::new(0),
			events:    Mutex::new(Vec::new()),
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
									if project.is_none() && duckdb::should_use_duckdb(&target) =>
								{
									ident::set_quotes(quotes);
									let _ = session.conn_mut().close();
									duck = None;
									let reply = Reply::Opened(
										DuckSession::open(target, &options, duck_log.clone()).map(
											|(d, opened)| {
												duck = Some(d);
												Box::new(opened)
											},
										),
									);
									out(ticket, Event::Done(Box::new(reply)));
								},
								Op::Open { target, options, quotes, project } => {
									duck = None;
									session.run(
										ticket,
										Op::Open { target, options, quotes, project },
										&mut out,
									);
								},
								Op::Close if duck.is_some() => {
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
										let reply = {
											let mut forward = |ev: Event| out(ticket, ev);
											d.apply(
												other,
												&duck_generations,
												caps,
												&duck_halt,
												&mut forward,
											)
										};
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
		if let Some(handle) = self.shared.interrupt.lock().as_ref() {
			handle.interrupt();
		}
	}

	/// Every op still answers: a long one canceled before it started
	/// stops at its first progress report.
	fn cancel(&self, ticket: Ticket) {
		if ticket <= self.ticket.load(Ordering::Relaxed) {
			self.canceled.lock().insert(ticket);
		}
	}

	fn stale(&self, model: u32, generation: u64) {
		let mut generations = self.generations.lock();
		let current = generations.entry(model).or_default();
		*current = (*current).max(generation);
	}

	/// The connection's statement log (the SQL Log), readable while jobs run.
	fn log(&self) -> &Log {
		&self.log
	}

	fn chunk(&self, preferred: usize) -> usize {
		preferred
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
		let db = Db::spawn(Wake::Noop);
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
		let db = Db::spawn(Wake::Noop);
		open(&db);
		db.submit(Op::Count {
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
}
