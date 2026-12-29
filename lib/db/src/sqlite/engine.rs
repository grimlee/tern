//! The engine's side of [`crate::sqlite::ops`]: a connection and what it keeps
//! between ops, with one function per op.
//!
//! [`Session::apply`] runs an [`Op`] to its [`Reply`]; [`crate::sqlite::Db`]
//! runs it on its worker thread, a daemon in a session of its own, through
//! [`Session::run`], which holds the ops that read rows while a data file
//! is read whole ([`Conn::loading`]) until [`Session::poll_load`] finds it
//! read.

use std::{
	collections::{HashMap, HashSet},
	ops::ControlFlow,
	path::{Path, PathBuf},
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
};

use parking_lot::Mutex;

use crate::{
	csv::Progress,
	sqlite::{
		ObjectId, Value, alter,
		conn::{
			Collations, Conn, EditColumn, ObjectKind, OpenOptions, RESTOREPOINT, Rows, Source, Target,
			coerce_edit,
		},
		export::{self, DataFormat},
		find, format, ident,
		import::{self, ImportOptions, ImportOutcome},
		ops::{
			CellData, CsvReply, DataFlag, Dest, Event, Failed, Given, Landed, Op, Opened, Page,
			PageCaps, Paused, Points, Reply, Status, TableCommit, TableReply, Thumb, Ticket,
		},
		project::{self, Project},
		run::{self, Outcome, Run, Scope, Step},
	},
};

/// Longest side a cell thumbnail keeps, in px (a grid row is ~26px; this
/// leaves room for taller rows and the backing scale).
const THUMB_SIDE: u32 = 96;

/// Each model's current generation ([`crate::sqlite::ops::Engine::stale`]),
/// shared with whoever marks them stale.
pub type Generations = Arc<Mutex<HashMap<u32, u64>>>;

/// The tickets given up on ([`crate::sqlite::ops::Engine::cancel`]), shared
/// with whoever cancels: queued ops are skipped, long ones stop at their next
/// progress report.
pub type Canceled = Arc<Mutex<HashSet<Ticket>>>;

/// One connection and what it keeps between ops.
pub struct Session {
	/// The connection.
	conn:        Conn,
	/// Each model's current generation: older paged reads are skipped.
	generations: Generations,
	/// What a page may carry.
	caps:        PageCaps,
	/// The Execute SQL run under way.
	run:         Option<Run>,
	/// Set by an interrupt: the run stops before its next statement.
	halt:        Arc<AtomicBool>,
	/// The tickets given up on.
	canceled:    Canceled,
	/// The ops waiting for the data file being read whole, in order.
	parked:      Vec<(Ticket, Op)>,
	/// Why the last data file didn't read whole, for [`Op::Loaded`].
	load_error:  Option<String>,
}

impl Session {
	/// No database open yet; pages are bounded by `caps`.
	pub fn new(generations: Generations, caps: PageCaps) -> Self {
		Self {
			conn: Conn::new(),
			generations,
			caps,
			run: None,
			halt: Arc::new(AtomicBool::new(false)),
			canceled: Canceled::default(),
			parked: Vec::new(),
			load_error: None,
		}
	}

	/// Runs `op` (ticket `ticket`) as [`Session::apply`] does, `out` getting
	/// its events and then its reply (`Event::Done`), unless a data file is
	/// being read whole ([`Conn::loading`]) and `op` reads its rows: then it
	/// waits for [`Session::poll_load`]. Pages read the leading rows meanwhile;
	/// opening or closing stops the read and answers what waited.
	pub fn run(&mut self, ticket: Ticket, op: Op, out: &mut dyn FnMut(Ticket, Event)) {
		if self.conn.loading() {
			if waits(&op) {
				self.parked.push((ticket, op));
				return;
			}
			if matches!(op, Op::Open { .. } | Op::Close) {
				self.conn.stop_loading();
				self.replay(out);
			}
		}
		self.answer(ticket, op, out);
	}

	/// Follows the data file being read whole ([`Conn::loading`]): while the
	/// read goes on, tells each waiting [`Op::Loaded`] how far it got
	/// (`Event::Progress`); once read, puts it in place
	/// ([`Conn::finish_loading`]) and runs the ops that waited for it, in
	/// order.
	pub fn poll_load(&mut self, out: &mut dyn FnMut(Ticket, Event)) {
		match self.conn.finish_loading() {
			None => {
				if let Some((done, total)) = self.conn.load_progress() {
					for (ticket, op) in &self.parked {
						if matches!(op, Op::Loaded) {
							out(*ticket, Event::Progress { done, total: Some(total) });
						}
					}
				}
				return;
			},
			Some(Ok(())) => tracing::debug!("data file read whole"),
			Some(Err(error)) => {
				tracing::warn!(%error, "data file kept its leading rows");
				self.load_error = Some(error.to_string());
			},
		}
		self.replay(out);
	}

	/// Runs the ops that waited for the data file.
	fn replay(&mut self, out: &mut dyn FnMut(Ticket, Event)) {
		for (ticket, op) in std::mem::take(&mut self.parked) {
			self.answer(ticket, op, out);
		}
	}

	/// Applies `op` and hands `out` its events and reply.
	fn answer(&mut self, ticket: Ticket, op: Op, out: &mut dyn FnMut(Ticket, Event)) {
		let reply = self.apply(ticket, op, &mut |event| out(ticket, event));
		out(ticket, Event::Done(Box::new(reply)));
	}

	/// The tickets given up on, for whoever cancels them.
	pub fn canceled(&self) -> Canceled {
		Arc::clone(&self.canceled)
	}

	/// The flag an interrupt sets so the run under way stops before its
	/// next statement (`sqlite3_interrupt` misses the gap between them).
	pub fn halt(&self) -> Arc<AtomicBool> {
		Arc::clone(&self.halt)
	}

	/// The connection.
	pub const fn conn(&self) -> &Conn {
		&self.conn
	}

	/// The connection, to change.
	pub const fn conn_mut(&mut self) -> &mut Conn {
		&mut self.conn
	}

	/// Runs `op` (ticket `ticket`) to its reply; `out` gets the events it
	/// produces before it ends.
	pub fn apply(&mut self, ticket: Ticket, op: Op, out: &mut dyn FnMut(Event)) -> Reply {
		let c = &mut self.conn;
		match op {
			Op::Open { target, options, quotes, project } => {
				let _span = tracing::debug_span!("open_database").entered();
				ident::set_quotes(quotes);
				Reply::Opened(open(c, target, &options, project).map(Box::new))
			},
			Op::Close => {
				let result = c.close().map(|()| String::new()).map_err(|e| e.to_string());
				Reply::Landed(land(c, result, false))
			},
			Op::Configure { quotes } => {
				ident::set_quotes(quotes);
				Reply::Landed(land(c, Ok(String::new()), false))
			},
			Op::Refresh { schema } => Reply::Landed(land(c, Ok(String::new()), schema)),
			Op::Loaded => {
				let result = self
					.load_error
					.take()
					.map_or_else(|| Ok(String::new()), Err);
				Reply::Landed(land(c, result, true))
			},
			Op::Write => {
				let result = c
					.release_all()
					.map(|()| String::new())
					.map_err(|e| e.to_string());
				Reply::Landed(land(c, result, false))
			},
			Op::Revert => {
				let result = c
					.revert_all()
					.map(|()| String::new())
					.map_err(|e| e.to_string());
				Reply::Landed(land(c, result, true))
			},
			Op::Undo => {
				let result = c.undo().map(|()| String::new()).map_err(|e| e.to_string());
				Reply::Landed(land(c, result, true))
			},
			Op::AllowCollation(name) => {
				let result = match name {
					Some(name) => c.allow_collation(&name),
					None => c.set_collation_policy(Collations::Fallback),
				};
				let result = result.map(|()| String::new()).map_err(|e| e.to_string());
				Reply::Landed(land(c, result, true))
			},
			Op::Count { model, generation, sql, count_sql, whole, snapshot } => {
				if snapshot.is_some() {
					return Reply::Counted(Err(Failed::Sql(String::from(
						"Result snapshot belongs to DuckDB",
					))));
				}
				if self.stale(model, generation) {
					return Reply::Counted(Err(Failed::Stale));
				}
				let _span = tracing::debug_span!("browse count", generation).entered();
				Reply::Counted(count(&self.conn, &sql, count_sql.as_deref(), whole.as_ref()))
			},
			Op::Page {
				model,
				generation,
				sql,
				start,
				asked,
				lead,
				encoding,
				thumbs,
				ahead,
				snapshot,
			} => {
				if snapshot.is_some() {
					return Reply::Paged(Err(Failed::Sql(String::from(
						"Result snapshot belongs to DuckDB",
					))));
				}
				if self.stale(model, generation) {
					return Reply::Paged(Err(Failed::Stale));
				}
				let _span = tracing::debug_span!("browse page", start, rows = asked).entered();
				let encoding = encoding
					.as_deref()
					.and_then(|label| encoding_rs::Encoding::for_label(label.as_bytes()));
				let ask = PageAsk { start, asked, lead, encoding, thumbs, ahead };
				let loading = self.conn.loading();
				Reply::Paged(page(&self.conn, &sql, &ask, self.caps, out).map(|mut page| {
					// More rows may come with the rest of the file.
					page.end &= !loading;
					page
				}))
			},
			Op::Value { sql } => Reply::Value(c.query_value(&sql).map_err(|e| e.to_string())),
			Op::Rows { sql, limit, readonly } => Reply::Rows(
				if readonly {
					c.query_readonly(&sql, limit.unwrap_or(u64::MAX))
				} else {
					c.fetch_all(&sql, None).map(|mut rows| {
						if let Some(limit) = limit {
							rows
								.rows
								.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
						}
						rows
					})
				}
				.map_err(|e| e.to_string()),
			),
			Op::LoadCell { table, column, rowid } => Reply::Cell(load_cell(c, &table, &column, rowid)),
			Op::Databases => Reply::Databases(c.databases().map_err(|e| e.to_string())),
			Op::Pragmas { names } => Reply::Values(
				names
					.iter()
					.map(|name| c.pragma("main", name))
					.collect::<crate::sqlite::Result<Vec<_>>>()
					.map_err(|e| e.to_string()),
			),
			Op::CheckFormat { table, column, expr } => Reply::Text(
				format::check_custom(c, &table, &column, &expr)
					.map(|()| String::new())
					.map_err(|e| e.to_string()),
			),
			Op::Verdicts { escape, batch } => Reply::Verdicts(
				batch
					.iter()
					.map(|(format, text)| format.matches_in(c, text, escape))
					.collect(),
			),
			Op::Find { search, pattern, options } => {
				let _span =
					tracing::debug_span!("find", back = search.back, rows = search.rows).entered();
				let matcher = find::Matcher::new(&pattern, options)
					.map_err(|e| stencil_i18n::tr!("database.bad_pattern", error = e));
				Reply::Found(matcher.and_then(|matcher| {
					find::find_next(c, &search, &matcher).map_err(|e| e.to_string())
				}))
			},
			Op::Inserts { objects } => Reply::Text(inserts(c, &objects).map_err(|e| e.to_string())),
			op @ (Op::RunStart { .. } | Op::RunContinue | Op::RunCommit { .. } | Op::RunStop) => {
				Reply::Paused(self.script_run(op, out))
			},
			Op::Batch { sql, mode, undo_point } => {
				let _span = tracing::debug_span!("sqlite_batch_op", bytes = sql.len()).entered();
				let result = batch(c, &sql, mode, undo_point)
					.map(|()| String::new())
					.map_err(|e| e.to_string());
				Reply::Landed(land(c, result, true))
			},
			Op::ExecClean { sql, source } => {
				let result = if c.read_only() {
					Err(stencil_i18n::tr!("database.write_read_only").into_owned())
				} else {
					c.execute_clean(&sql, source)
						.map(|()| String::new())
						.map_err(|e| e.to_string())
				};
				Reply::Landed(land(c, result, true))
			},
			// Group 5: find and replace
			Op::ReplaceAll { search, pattern, options, with, columns, table, pseudo } => {
				let result = find::Matcher::new(&pattern, options)
					.map_err(|e| stencil_i18n::tr!("database.bad_pattern", error = e))
					.and_then(|matcher| {
						replace_all(c, &search, &matcher, &with, &columns, &table, &pseudo)
							.map_err(|e| e.to_string())
					});
				Reply::Landed(land(c, result, false))
			},
			// Group 6: record edits
			Op::SetCells { table, cells, pseudo, encoding } => {
				let encoding = encoding_of(encoding.as_deref());
				let result = set_cells(c, &table, &cells, &pseudo, encoding).map_err(|e| e.to_string());
				Reply::Landed(land(c, result, false))
			},
			Op::AddRecord { table } => {
				Reply::Record(c.add_record(&table).map(Some).map_err(|e| e.to_string()))
			},
			Op::DeleteRecords { table, rowids, pseudo, encoding } => Reply::Record(
				c.delete_records(&table, &rowids, &pseudo, encoding_of(encoding.as_deref()))
					.map(|()| None)
					.map_err(|e| e.to_string()),
			),
			Op::DuplicateRecords { table, rowids, pseudo, encoding } => Reply::Record(
				duplicate_records(c, &table, &rowids, &pseudo, encoding_of(encoding.as_deref()))
					.map_err(|e| e.to_string()),
			),
			Op::Insert { sql } => {
				let result = insert(c, &sql)
					.map(|()| String::new())
					.map_err(|e| e.to_string());
				Reply::Landed(land(c, result, false))
			},
			// Group 7: DDL and dialog transactions
			Op::Exec { sql, source, points, detail } => {
				let result = exec(c, &sql, source, points, detail).map_err(|e| e.to_string());
				Reply::Landed(land(c, result, true))
			},
			Op::Drop { kind, id } => {
				let result = drop_object(c, kind, &id).map_err(|e| e.to_string());
				Reply::Landed(land(c, result, true))
			},
			Op::TableProbe => Reply::Table(TableReply::Probed {
				fk_on: c
					.pragma("main", "foreign_keys")
					.is_ok_and(|v| v.text() == "1"),
				dirty: c.dirty(),
			}),
			Op::TableBegin { fk_on, savepoint } => Reply::Table(table_begin(c, fk_on, &savepoint)),
			Op::DataCheck { table, column, rowid, flag } => {
				Reply::Table(TableReply::Checked(data_check(c, &table, &column, &rowid, flag)))
			},
			Op::TableCommit(commit) => Reply::Table(table_commit(c, &commit)),
			Op::TableCancel { savepoint, schema, fk_restore } => {
				let reverted = c
					.revert_to_savepoint(&savepoint)
					.err()
					.map(|e| e.to_string());
				let warning = if fk_restore {
					fk_finish(c, &schema, false)
				} else {
					None
				};
				Reply::Table(TableReply::Cancelled(reverted.or(warning)))
			},
			Op::Savepoint { name } => {
				let result = c
					.set_savepoint(&name)
					.map(|()| String::new())
					.map_err(|e| e.to_string());
				Reply::Landed(land(c, result, false))
			},
			Op::IndexSave { drop, create, savepoint } => {
				let result = index_save(c, drop.as_deref(), &create)
					.map(|()| String::new())
					.inspect_err(|_| {
						// Take back a drop that went through and stay where
						// the dialog started.
						let _ = c.revert_to_savepoint(&savepoint);
						let _ = c.set_savepoint(&savepoint);
					});
				Reply::Landed(land(c, result, false))
			},
			Op::RevertTo { name } => {
				let result = c
					.revert_to_savepoint(&name)
					.map(|()| String::new())
					.map_err(|e| e.to_string());
				Reply::Landed(land(c, result, false))
			},
			// Group 9: pragmas
			Op::SetPragmas { changes } => {
				let result = set_pragmas(c, &changes).map_err(|e| e.to_string());
				Reply::Landed(land(c, result, true))
			},
			// Group 10: tools
			Op::Vacuum { schemas } => {
				let result = vacuum(c, &schemas).map_err(|e| e.to_string());
				Reply::Landed(land(c, result, true))
			},
			Op::LoadExtension { path } => {
				let result = c
					.load_extension(&path, None)
					.map(|()| path.display().to_string())
					.map_err(|e| e.to_string());
				Reply::Landed(land(c, result, true))
			},
			Op::Attach { path, alias } => {
				let result = attach(c, &path, &alias).map_err(|e| e.to_string());
				Reply::Landed(land(c, result, true))
			},
			Op::Detach { alias } => {
				let result = detach(c, &alias).map_err(|e| e.to_string());
				Reply::Landed(land(c, result, true))
			},
			Op::SaveAs { path } => {
				let _span = tracing::debug_span!("save_database_as").entered();
				let result = c
					.save_as(&path, &mut |_| true)
					.map(|()| path.display().to_string())
					.map_err(|e| e.to_string());
				Reply::Landed(land(c, result, true))
			},
			// Group 11: project
			Op::ProjectXml { project, path } => {
				Reply::Text(project_xml(c, *project, &path).map_err(|e| e.to_string()))
			},
			// Group 12: import
			Op::CsvPreview { source, opts } => Reply::Csv(CsvReply::Preview(
				import::preview(&source, &opts, import::PREVIEW_ROWS).map_err(|e| e.to_string()),
			)),
			Op::CsvSimilar { sources, opts, selected } => {
				Reply::Csv(CsvReply::Similar(csv_similar(&sources, &opts, selected)))
			},
			Op::CsvDecide { source, opts, table, asked } => Reply::Csv(CsvReply::Decided(
				import::fields(&source, &opts)
					.map(|fields| import::decide(c, &table, &fields, &asked))
					.map_err(|e| e.to_string()),
			)),
			Op::CsvImport { source, table, opts } => {
				let mut meter = Meter::new(ticket, &self.canceled, out);
				Reply::Imported(csv_import(c, &source, &table, &opts, &mut meter))
			},
			Op::SqlImport { source, mode } => {
				let mut meter = Meter::new(ticket, &self.canceled, out);
				Reply::Imported(sql_import(c, &source, mode, &mut meter))
			},
			// Group 13: export
			Op::Export { given, format, dest } => {
				let mut meter = Meter::new(ticket, &self.canceled, out);
				Reply::Exported(vec![export_given(c, &given, &format, &dest, &mut meter)])
			},
			Op::ExportTables { files, format } => {
				let mut meter = Meter::new(ticket, &self.canceled, out);
				Reply::Exported(export_tables(c, &files, &format, &mut meter))
			},
			Op::Dump { options, dest } => {
				let _span = tracing::debug_span!("sqlite.export_sql").entered();
				let mut meter = Meter::new(ticket, &self.canceled, out);
				let result = match dest.path() {
					Ok(path) => export::dump_to_file(c, &options, path, &mut |p| meter.tick(p))
						.map(|()| 0)
						.map_err(failure),
					Err(why) => Err(Some(why)),
				};
				Reply::Exported(vec![result])
			},
		}
	}

	/// Runs a run op ([`Op::RunStart`], [`Op::RunContinue`],
	/// [`Op::RunCommit`], [`Op::RunStop`]) to the run's next pause,
	/// streaming the statements that ran before it to `out`.
	fn script_run(&mut self, op: Op, out: &mut dyn FnMut(Event)) -> Paused {
		let _span = tracing::debug_span!("sql_run").entered();
		let c = &mut self.conn;
		if let Op::RunStart { text, scope, at } = &op {
			if let Some(mut old) = self.run.take()
				&& let Err(e) = old.stop(c)
			{
				tracing::warn!(error = %e, "couldn't end the run before");
			}
			self.halt.store(false, Ordering::Relaxed);
			self.run = Some(match scope {
				Scope::All => Run::all(c, text),
				Scope::Selection => Run::selection(c, text, at.clone()),
				Scope::Line => Run::line(c, text, at.start),
			});
		}
		let step = match (self.run.as_mut(), op) {
			(None, _) => Ok(None),
			(Some(run), Op::RunStop) => run.stop(c).map(|()| None).map_err(|e| e.to_string()),
			(Some(run), Op::RunCommit { allow: false }) => run
				.refuse_commit(c)
				.map(|s| Some(Step::Statement(s)))
				.map_err(|e| e.to_string()),
			(Some(run), op) => {
				if matches!(op, Op::RunCommit { allow: true }) {
					run.allow_commit();
				}
				advance(run, c, &self.halt, out)
			},
		};
		let ended = step.is_err() || self.run.as_ref().is_none_or(Run::done);
		let mut schema = None;
		if ended && let Some(run) = self.run.take() {
			self.halt.store(false, Ordering::Relaxed);
			if run.structure_changed() {
				schema = Some(self.conn.schema().clone());
			}
		}
		Paused { step, status: status(&self.conn), schema }
	}

	/// Whether `generation` of `model` is older than its current one.
	fn stale(&self, model: u32, generation: u64) -> bool {
		self
			.generations
			.lock()
			.get(&model)
			.is_some_and(|&current| current > generation)
	}
}

/// Steps `run` until a statement returns rows or fails, a commit question,
/// the end or a halt; `out` gets [`Event::Ran`] for each statement before.
fn advance(
	run: &mut Run,
	c: &mut Conn,
	halt: &AtomicBool,
	out: &mut dyn FnMut(Event),
) -> Result<Option<Step>, String> {
	loop {
		if halt.load(Ordering::Relaxed) {
			tracing::debug!("sql run halted between statements");
			return run.stop(c).map(|()| None).map_err(|e| e.to_string());
		}
		match run.step(c).map_err(|e| e.to_string())? {
			Some(Step::Statement(s)) if s.ok() && !matches!(s.outcome, Outcome::Rows { .. }) => {
				out(Event::Ran(s));
			},
			other => return Ok(other),
		}
	}
}

/// Runs script `sql` as `mode` says, after an undo point with `undo_point`.
fn batch(c: &mut Conn, sql: &str, mode: run::Batch, undo_point: bool) -> crate::sqlite::Result<()> {
	if undo_point {
		c.set_undo_savepoint()?;
	}
	run::batch(c, sql, mode, &mut |_| true)
}

/// `conn`'s status.
pub fn status(conn: &Conn) -> Status {
	let mut live = Project::default();
	if let Err(e) = live.sync_from(conn) {
		tracing::warn!(error = %e, "couldn't read the project's live state");
	}
	Status {
		dirty:      conn.dirty(),
		can_undo:   conn.can_undo(),
		read_only:  conn.read_only(),
		memory:     conn.is_memory(),
		data_file:  conn.data_file(),
		encoding:   conn.encoding().unwrap_or_default(),
		pragmas:    live.pragmas,
		attached:   live.attached,
		collations: conn.pending_collations(),
	}
}

/// A job's [`Landed`]: its result, the status after it and, with
/// `schema`, the schema read again.
pub fn land(conn: &mut Conn, result: Result<String, String>, schema: bool) -> Landed {
	let schema = schema
		.then(|| conn.reload_schema().ok().map(|()| conn.schema().clone()))
		.flatten();
	Landed { result, status: status(conn), schema }
}

/// Opens `target`, applies a project's attachments and pragmas and reads
/// its settings against the schema.
fn open(
	c: &mut Conn,
	target: Target,
	options: &OpenOptions,
	project: Option<(PathBuf, String)>,
) -> Result<Opened, String> {
	let report = c.open(target, options).map_err(|e| e.to_string())?;
	let mut warnings: Vec<String> = report
		.extension_errors
		.iter()
		.map(|(path, error)| format!("{}: {error}", path.display()))
		.collect();
	warnings.extend(
		report
			.startup_sql_error
			.map(|e| stencil_i18n::tr!("database.startup_sql", error = e)),
	);
	let mut read = None;
	if let Some((path, xml)) = project {
		apply_head(c, &xml, &path, &mut warnings);
		let schema = c.schema().clone();
		let mut columns = |id: &ObjectId| {
			schema
				.relation(id)
				.map(|r| r.fields().iter().map(|f| f.name.clone()).collect())
		};
		match project::read(&xml, &path, &mut columns) {
			Ok(project) => read = Some(project),
			Err(e) => warnings.push(format!("Project: {e}")),
		}
	}
	Ok(Opened {
		status: status(c),
		schema: c.schema().clone(),
		warnings,
		project: read,
		loading: c.loading(),
	})
}

/// Whether `op` waits for the data file being read whole
/// ([`Session::run`]): every op but the pages Browse shows meanwhile and
/// those that don't read rows.
const fn waits(op: &Op) -> bool {
	!matches!(
		op,
		Op::Page { .. }
			| Op::Open { .. }
			| Op::Close
			| Op::Configure { .. }
			| Op::Refresh { .. }
			| Op::AllowCollation(_)
			| Op::Pragmas { .. }
			| Op::Databases
	)
}

/// Attaches a project's databases and sets its pragmas.
fn apply_head(c: &mut Conn, xml: &str, path: &Path, warnings: &mut Vec<String>) {
	match project::head(xml, path) {
		Ok(head) => {
			for attached in &head.attached {
				if let Err(e) = c.attach(&attached.path, &attached.schema) {
					warnings.push(format!("Attaching {}: {e}", attached.path.display()));
				}
			}
			for (name, value) in head.pragmas.pairs() {
				if let Err(e) = c.set_pragma("main", name, &value) {
					warnings.push(format!("PRAGMA {name}: {e}"));
				}
			}
			let _ = c.reload_schema();
		},
		Err(e) => warnings.push(format!("Project: {e}")),
	}
}

/// Counts `sql`'s rows: what the connection knows of relation `whole` when
/// `sql` reads all of it ([`Conn::known_rows`]), else by running
/// `count_sql`, or `sql` wrapped in a count.
fn count(
	c: &Conn,
	sql: &str,
	count_sql: Option<&str>,
	whole: Option<&ObjectId>,
) -> Result<u64, Failed> {
	if let Some(rows) = whole.and_then(|id| c.known_rows(id)) {
		return Ok(rows);
	}
	match count_sql {
		Some(sql) => c.query_value(sql).map(|v| match v {
			Value::Integer(i) => u64::try_from(i).unwrap_or(0),
			other => other.text().trim().parse().unwrap_or(0),
		}),
		None => c.count(sql),
	}
	.map_err(|e| Failed::Sql(e.to_string()))
}

/// What [`page`] reads.
struct PageAsk {
	/// The first row.
	start:    u64,
	/// Rows asked for.
	asked:    u64,
	/// Leading values per row never cut.
	lead:     u32,
	/// The text encoding.
	encoding: Option<&'static encoding_rs::Encoding>,
	/// Decode image thumbnails.
	thumbs:   bool,
	/// Rows to send ahead of the rest.
	ahead:    Option<u64>,
}

/// Reads a page within `caps`, decoding image thumbnails when asked. With
/// `ask.ahead` (fewer than asked), its first rows go to `out` as an
/// [`Event::Part`] as soon as they are read, and the page holds the rest.
fn page(
	c: &Conn,
	sql: &str,
	ask: &PageAsk,
	caps: PageCaps,
	out: &mut dyn FnMut(Event),
) -> Result<Page, Failed> {
	let mut sent = 0;
	let rows = match ask.ahead.filter(|&n| n > 0 && n < ask.asked) {
		Some(n) => {
			let mut part = |rows: Rows| {
				sent = n;
				// More rows follow in the reply.
				out(Event::Part(Box::new(shape(rows, ask.start, false, ask, caps))));
			};
			c.fetch_ahead(sql, ask.start, ask.asked, ask.encoding, (n, &mut part))
		},
		None => c.fetch(sql, ask.start, ask.asked, ask.encoding),
	}
	.map_err(|e| Failed::Sql(e.to_string()))?;
	let read = sent + u64::try_from(rows.rows.len()).unwrap_or(u64::MAX);
	Ok(shape(rows, ask.start + sent, read < ask.asked, ask, caps))
}

/// `rows` as the page from row `start` (`end`: the data ends inside it),
/// cut to what `caps` let a page carry, thumbnails decoded when asked.
fn shape(rows: Rows, start: u64, mut end: bool, ask: &PageAsk, caps: PageCaps) -> Page {
	let mut out = Page {
		start,
		columns: rows.columns,
		decltypes: rows.decltypes,
		rows: Vec::with_capacity(rows.rows.len()),
		end,
		..Page::default()
	};
	let lead = usize::try_from(ask.lead).unwrap_or(usize::MAX);
	// Each blob's key and whether it decoded.
	let mut seen: HashMap<u64, bool> = HashMap::new();
	let mut bytes = 0usize;
	for (r, mut row) in rows.rows.into_iter().enumerate() {
		if caps.bytes.is_some_and(|max| bytes >= max) && !out.rows.is_empty() {
			end = false;
			break;
		}
		let r32 = u32::try_from(r).unwrap_or(u32::MAX);
		for (i, value) in row.iter_mut().enumerate() {
			let i32 = u32::try_from(i).unwrap_or(u32::MAX);
			if ask.thumbs
				&& let Value::Blob(blob) = &*value
			{
				let key = content_hash(blob);
				let shown = *seen.entry(key).or_insert_with(|| match thumbnail(blob) {
					Some(thumb) => {
						out.thumbs.push((key, thumb));
						true
					},
					None => false,
				});
				if shown {
					out.thumb_of.push((r32, i32, key));
				}
			}
			if i >= lead
				&& let Some(max) = caps.cell_bytes
				&& let Some(full) = cut(value, max)
			{
				out.cut.push((r32, i32, full));
			}
			bytes += cell_bytes(value);
		}
		out.rows.push(row);
	}
	out.end = end;
	out
}

/// The bytes a value carries.
const fn cell_bytes(value: &Value) -> usize {
	match value {
		Value::Text(text) => text.len(),
		Value::Blob(blob) => blob.len(),
		_ => 8,
	}
}

/// Shortens a text or blob over `max` bytes to its first `max` (text at a
/// character boundary); its full length when it did.
fn cut(value: &mut Value, max: usize) -> Option<u64> {
	match value {
		Value::Text(text) if text.len() > max => {
			let full = u64::try_from(text.len()).unwrap_or(u64::MAX);
			text.truncate(text.floor_char_boundary(max));
			Some(full)
		},
		Value::Blob(blob) if blob.len() > max => {
			let full = u64::try_from(blob.len()).unwrap_or(u64::MAX);
			blob.truncate(max);
			Some(full)
		},
		_ => None,
	}
}

/// A blob's thumbnail key.
fn content_hash(bytes: &[u8]) -> u64 {
	stencil_hash::hash(bytes)
}

/// A small premultiplied rendition of image `bytes` (DB4S's preview).
fn thumbnail(bytes: &[u8]) -> Option<Thumb> {
	let limits = stencil_image::Limits { side: 8192, pixels: 32 * 1024 * 1024 };
	let small = stencil_image::preview(bytes, THUMB_SIDE, limits)?;
	Some(Thumb { width: small.width, height: small.height, bytes: small.into_bytes() })
}

/// Column `column` of `table`'s row with rowid `rowid`, and the rows
/// before it.
fn load_cell(c: &Conn, table: &ObjectId, column: &str, rowid: i64) -> Result<CellData, String> {
	let sql = format!(
		"SELECT {}, (SELECT count(*) FROM {} WHERE _rowid_ < {rowid}) FROM {} WHERE _rowid_ = \
		 {rowid}",
		ident::quote(column),
		table.sql(),
		table.sql()
	);
	let rows = c.fetch_all(&sql, None).map_err(|e| e.to_string())?;
	let row = rows
		.rows
		.into_iter()
		.next()
		.ok_or_else(|| stencil_i18n::tr!("database.missing_row", rowid = rowid))?;
	let mut values = row.into_iter();
	let value = values.next().unwrap_or_default();
	let row = match values.next() {
		Some(Value::Integer(n)) => u64::try_from(n).unwrap_or(0),
		_ => 0,
	};
	Ok(CellData { value, row })
}

/// The encoding labelled `label`.
fn encoding_of(label: Option<&str>) -> Option<&'static encoding_rs::Encoding> {
	label.and_then(|label| encoding_rs::Encoding::for_label(label.as_bytes()))
}

// Group 5: find and replace

/// Replace All: every match of `matcher` in `search` replaced by `with`,
/// then written to `table` (`columns`: each row value's column and edit
/// typing after the rowid).
///
/// The query is read once from its first row. The writes are made in
/// `search`'s order from its start cell: each one's outcome under a
/// constraint, and the cell Undo restores first, depend on that order.
fn replace_all(
	c: &mut Conn,
	search: &find::Search,
	matcher: &find::Matcher,
	with: &str,
	columns: &[(String, Option<EditColumn>)],
	table: &ObjectId,
	pseudo: &[String],
) -> crate::sqlite::Result<String> {
	let _span = tracing::debug_span!("replace all", rows = search.rows).entered();
	let mut writes = Vec::new();
	let encoding = search.encoding();
	let cells = 0..search.rows * search.cols.len();
	// The search order's two runs meet at one cell: the matches below it
	// are searched after the others, or before them for a search back.
	let [first, second] = find::runs(search);
	let split = first.start.max(second.start);
	let mut below = 0;
	find::each_match(c, search, matcher, cells, |cell, (_, col), values, text| {
		let new = matcher.replace(text, with).into_owned();
		let (name, edit) = &columns[col - 1];
		let value = edit.map_or(Value::Text(new.clone()), |e| coerce_edit(&new, e));
		writes.push((values[0].clone(), name.clone(), value));
		below += usize::from(cell < split);
		ControlFlow::Continue(())
	})?;
	if writes.is_empty() {
		return Err(crate::sqlite::Error::Message(
			stencil_i18n::tr!("database.no_match").into_owned(),
		));
	}
	// Found lowest first; written in search order.
	writes.rotate_left(below);
	if search.back {
		writes.reverse();
	}
	for (rowid, column, value) in &writes {
		c.update_record(table, column, rowid, value, pseudo, encoding)?;
	}
	tracing::debug!(writes = writes.len(), "replace all done");
	Ok(format!("{} replacement(s) made.", writes.len()))
}

// Group 6: record edits

/// Stores each (column, rowid, value) of `table`.
fn set_cells(
	c: &mut Conn,
	table: &ObjectId,
	cells: &[(String, Value, Value)],
	pseudo: &[String],
	encoding: Option<&'static encoding_rs::Encoding>,
) -> crate::sqlite::Result<String> {
	for (column, rowid, value) in cells {
		c.update_record(table, column, rowid, value, pseudo, encoding)?;
	}
	let count = cells.len();
	Ok(stencil_i18n::tr!("database.replaced", table = table.to_string(), count = count))
}

/// Duplicates each record; the last copy's rowid (a view, through its
/// `INSTEAD OF` trigger, can't name the new record: `None` then).
fn duplicate_records(
	c: &mut Conn,
	table: &ObjectId,
	rowids: &[Value],
	pseudo: &[String],
	encoding: Option<&'static encoding_rs::Encoding>,
) -> crate::sqlite::Result<Option<Value>> {
	let mut last = None;
	for rowid in rowids {
		last = c.duplicate_record(table, rowid, pseudo, encoding)?;
	}
	Ok(last)
}

/// Add Record's `INSERT` after an undo point (dropped when it fails).
fn insert(c: &mut Conn, sql: &str) -> crate::sqlite::Result<()> {
	c.set_undo_savepoint().and_then(|()| {
		c.execute(sql, Source::App).inspect_err(|_| {
			// Nothing was written: drop the empty undo point.
			let _ = c.undo();
		})
	})
}

// Group 7: DDL and dialog transactions

/// Runs `sql` after `points`; `detail` on success.
fn exec(
	c: &mut Conn,
	sql: &str,
	source: Source,
	points: Points,
	detail: String,
) -> crate::sqlite::Result<String> {
	if points == Points::Undo {
		c.set_undo_savepoint()?;
	}
	c.execute(sql, source)?;
	Ok(detail)
}

/// Drops `id`; Undo takes the drop back (DB4S only reverts it).
fn drop_object(c: &mut Conn, kind: ObjectKind, id: &ObjectId) -> crate::sqlite::Result<String> {
	c.set_savepoint(RESTOREPOINT)?;
	c.set_undo_savepoint()?;
	if let Err(e) = c.drop_object(kind, id) {
		c.undo()?;
		return Err(e);
	}
	Ok(format!("DROP {} {}", kind.keyword(), id.sql()))
}

/// Edit Table opens: writes and turns foreign keys off with `fk_on`, reads
/// the collations, then sets `savepoint`.
fn table_begin(c: &mut Conn, fk_on: bool, savepoint: &str) -> TableReply {
	let mut failed = if fk_on {
		c.release_all()
			.and_then(|()| c.set_pragma("main", "foreign_keys", "0"))
			.err()
	} else {
		None
	};
	let mut collations: Vec<String> =
		c.fetch_all("PRAGMA collation_list;", None)
			.map_or_default(|r| {
				r.rows
					.iter()
					.filter_map(|row| row.get(1).map(|v| v.text().into_owned()))
					.collect()
			});
	if !collations.iter().any(String::is_empty) {
		collations.push(String::new());
	}
	collations.sort();
	if failed.is_none() {
		match c.set_savepoint(savepoint) {
			Ok(()) | Err(crate::sqlite::Error::ReadOnly) => {},
			Err(e) => failed = Some(e),
		}
	}
	TableReply::Begun {
		failed: failed.map(|e| e.to_string()),
		collations,
		schema: Box::new(c.schema().clone()),
	}
}

/// DB4S's data checks before a flag goes on an existing column: no NULLs
/// for NOT NULL, only integers for AUTOINCREMENT, no duplicates for
/// UNIQUE. `Err` holds the message.
fn data_check(
	c: &Conn,
	table: &ObjectId,
	column: &str,
	rowid: &str,
	flag: DataFlag,
) -> Result<(), String> {
	let t = table.sql();
	let col = ident::quote(column);
	let count = |sql: String| -> Result<i64, String> {
		c.query_value(&sql)
			.map(|v| v.text().parse().unwrap_or(0))
			.map_err(|e| e.to_string())
	};
	match flag {
		DataFlag::NotNull => {
			let n = count(format!(
				"SELECT COUNT({}) FROM {t} WHERE coalesce(NULL,{col}) IS NULL;",
				ident::quote(rowid)
			))?;
			if n > 0 {
				return Err(stencil_i18n::tr!("alter.not_null").into_owned());
			}
		},
		DataFlag::AutoIncrement => {
			let n = count(format!("SELECT COUNT(*) FROM {t} WHERE {col} <> CAST({col} AS INTEGER);"))?;
			if n > 0 {
				return Err(stencil_i18n::tr!("alter.autoincrement").into_owned());
			}
		},
		DataFlag::Unique => {
			let all = count(format!("SELECT COUNT({col}) FROM {t};"))?;
			let distinct = count(format!("SELECT COUNT(DISTINCT {col}) FROM {t};"))?;
			if all != distinct {
				return Err(stencil_i18n::tr!("alter.duplicate_data", column = column));
			}
		},
	}
	Ok(())
}

/// Edit Table's Save: creates the table, or rebuilds it with the
/// tracking; then the foreign key check when they were turned off.
fn table_commit(c: &mut Conn, commit: &TableCommit) -> TableReply {
	let result = match &commit.original {
		None => c
			.execute(&commit.create, Source::App)
			.map(|()| None)
			.map_err(|e| stencil_i18n::tr!("database.create_table", error = e.to_string())),
		Some(orig) => {
			let moved = (commit.schema != orig.schema).then_some(commit.schema.as_str());
			alter::alter_table(c, orig, &commit.table, &commit.tracking, moved)
				.map(Some)
				.map_err(|e| e.to_string())
		},
	};
	let warning = (result.is_ok() && commit.fk_restore)
		.then(|| fk_finish(c, &commit.schema, true))
		.flatten();
	TableReply::Committed { result, warning }
}

/// DB4S's foreign key check after the dialog (with foreign keys turned
/// off for it): violations revert everything (with the warning for an
/// accepted or a cancelled edit), else the changes are written; then
/// foreign keys go back on.
fn fk_finish(c: &mut Conn, schema: &str, accepted: bool) -> Option<String> {
	let check = c.query_value(&format!("PRAGMA {}.foreign_key_check", ident::quote(schema)));
	let violated = check.as_ref().is_ok_and(|v| !matches!(v, Value::Null));
	let warning = if violated {
		let _ = c.revert_all();
		Some(if accepted {
			stencil_i18n::tr!("alter.fk_reverted").into_owned()
		} else {
			stencil_i18n::tr!("alter.fk_check").into_owned()
		})
	} else {
		c.release_all().err().map(|e| e.to_string())
	};
	let restored = c
		.set_pragma("main", "foreign_keys", "1")
		.err()
		.map(|e| e.to_string());
	warning.or(restored)
}

/// Drops the edited index (when editing), then creates the new one; the
/// error says which step failed (DB4S's messages).
fn index_save(c: &mut Conn, drop: Option<&str>, create: &str) -> Result<(), String> {
	if let Some(drop) = drop {
		c.execute(drop, Source::App)
			.map_err(|e| stencil_i18n::tr!("database.delete_index", error = e.to_string()))?;
	}
	c.execute(create, Source::App)
		.map_err(|e| stencil_i18n::tr!("database.create_index", error = e.to_string()))
}

// Group 9: pragmas

/// Sets each edited pragma in order.
fn set_pragmas(c: &mut Conn, changes: &[(String, String)]) -> crate::sqlite::Result<String> {
	let mut done = Vec::new();
	for (name, value) in changes {
		c.set_pragma("main", name, value)
			.map_err(|e| crate::sqlite::Error::Message(format!("{name} = {value}: {e}")))?;
		done.push(format!("{name} = {value}"));
	}
	Ok(done.join(", "))
}

// Group 10: tools

/// `VACUUM`s each schema.
fn vacuum(c: &mut Conn, schemas: &[String]) -> crate::sqlite::Result<String> {
	for schema in schemas {
		c.vacuum(schema)?;
	}
	Ok(schemas.join(", "))
}

/// Writes pending changes, then attaches `path` as `alias`.
fn attach(c: &mut Conn, path: &Path, alias: &str) -> crate::sqlite::Result<String> {
	if c.dirty() {
		c.release_all()?;
	}
	c.attach(path, alias).map(|()| path.display().to_string())
}

/// Writes pending changes, then detaches `alias`.
fn detach(c: &mut Conn, alias: &str) -> crate::sqlite::Result<String> {
	if c.dirty() {
		c.release_all()?;
	}
	c.detach(alias).map(|()| String::new())
}

// Group 11: project

/// `project` with the connection's database, read-only state, pragmas and
/// attachments, as the XML of a project file at `path`.
fn project_xml(c: &Conn, mut project: Project, path: &Path) -> crate::sqlite::Result<String> {
	project.db = c.path().map(Path::to_path_buf);
	project.sync_from(c)?;
	Ok(project::write(&project, path, |t| project::schema_columns(c.schema(), t)))
}

/// Each statement followed, for a table, by its rows as `INSERT`s.
fn inserts(c: &Conn, objects: &[(String, Option<ObjectId>)]) -> crate::sqlite::Result<String> {
	use std::fmt::Write as _;
	let mut out = String::new();
	for (sql, table) in objects {
		out.push_str(sql);
		out.push_str(";\n");
		let Some(table) = table else {
			continue;
		};
		let rows: Rows = c.fetch_all(&format!("SELECT * FROM {};", table.sql()), None)?;
		for row in rows.rows {
			let values: Vec<String> = row.iter().map(ident::literal).collect();
			writeln!(out, "INSERT INTO {} VALUES({});", table.sql(), values.join(",")).ok();
		}
	}
	Ok(out)
}

/// A long op's progress: sent as [`Event::Progress`] when its permille
/// changes; the op stops once its ticket is canceled.
struct Meter<'a> {
	/// The op's ticket.
	ticket:   Ticket,
	/// The tickets given up on.
	canceled: &'a Canceled,
	/// Where events go.
	out:      &'a mut dyn FnMut(Event),
	/// The permille last sent, and whether the total was known then.
	shown:    Option<(u64, bool)>,
}

impl<'a> Meter<'a> {
	/// Ticket `ticket`'s progress, sent to `out`.
	const fn new(ticket: Ticket, canceled: &'a Canceled, out: &'a mut dyn FnMut(Event)) -> Self {
		Self { ticket, canceled, out, shown: None }
	}

	/// Reports `progress`; false once the op was canceled.
	fn tick(&mut self, progress: Progress) -> bool {
		let Progress { done, total } = progress;
		let shown = (permille(done, total), total.is_some());
		if self.shown != Some(shown) {
			self.shown = Some(shown);
			(self.out)(Event::Progress { done, total });
		}
		!self.canceled.lock().contains(&self.ticket)
	}
}

/// `done` of `total` in thousandths (unknown or empty totals: 0).
fn permille(done: u64, total: Option<u64>) -> u64 {
	match total {
		Some(total) if total > 0 => (u128::from(done.min(total)) * 1000 / u128::from(total))
			.try_into()
			.unwrap_or(1000),
		_ => 0,
	}
}

/// A failed import's or export's message; `None` when it was stopped.
fn failure(error: crate::sqlite::Error) -> Option<String> {
	match error {
		crate::sqlite::Error::Interrupted => None,
		error => Some(error.to_string()),
	}
}

/// Whether each of `sources` has columns named like `sources[selected]`'s
/// (DB4S `matchSimilar`; a file that can't be read is not).
pub(super) fn csv_similar(sources: &[import::Source], opts: &ImportOptions, selected: usize) -> Vec<bool> {
	let fields: Vec<Option<Vec<import::ImportField>>> = sources
		.iter()
		.map(|s| import::fields(s, opts).ok())
		.collect();
	let base = fields.get(selected).and_then(Option::as_ref);
	fields
		.iter()
		.map(|f| matches!((base, f), (Some(a), Some(b)) if import::similar(a, b)))
		.collect()
}

/// [`Op::CsvImport`]: `source` into `table`.
fn csv_import(
	c: &mut Conn,
	source: &import::Source,
	table: &str,
	opts: &ImportOptions,
	meter: &mut Meter<'_>,
) -> Result<ImportOutcome, Option<String>> {
	let _span = tracing::debug_span!("sqlite.import_csv").entered();
	let result = import::import(c, source, table, opts, &mut |p| meter.tick(p));
	match &result {
		Ok(done) => {
			tracing::debug!(rows = done.rows, created = done.created, "CSV import finished");
		},
		Err(crate::sqlite::Error::Interrupted) => {},
		Err(_) => tracing::warn!("CSV import failed"),
	}
	result.map(ImportOutcome::Csv).map_err(failure)
}

/// [`Op::SqlImport`]: the script from `source`, progress in bytes.
fn sql_import(
	c: &mut Conn,
	source: &import::Source,
	mode: run::Batch,
	meter: &mut Meter<'_>,
) -> Result<ImportOutcome, Option<String>> {
	let _span = tracing::debug_span!("sqlite.import_sql").entered();
	let result = import::import_sql(c, source, mode, &mut |p| {
		let total = u64::try_from(p.total).unwrap_or(u64::MAX);
		let done = u64::try_from(p.done).unwrap_or(total);
		meter.tick(Progress { done, total: Some(total) })
	});
	match &result {
		Ok(violations) => tracing::debug!(violations, "SQL import ended"),
		Err(crate::sqlite::Error::Interrupted) => {},
		Err(_) => tracing::warn!("SQL import failed"),
	}
	result
		.map(|violations| ImportOutcome::Sql { violations })
		.map_err(failure)
}

/// [`Op::Export`]: `given` into `dest`; the rows written.
fn export_given(
	c: &Conn,
	given: &Given,
	format: &DataFormat,
	dest: &Dest,
	meter: &mut Meter<'_>,
) -> Result<u64, Option<String>> {
	let _span = tracing::debug_span!("sqlite.export_data").entered();
	let path = dest.path().map_err(Some)?;
	let tick = &mut |p| meter.tick(p);
	let result = match given {
		Given::Snapshot(_) => return Err(Some(String::from("Result snapshot belongs to DuckDB"))),
		Given::Sql(sql) => export::export_to_file(c, sql, path, format, tick),
		Given::Rows { columns, rows } => {
			export::export_rows_to_file(c, columns, rows, path, format, tick)
		},
	};
	result.map_err(failure)
}

/// [`Op::ExportTables`]: each table into its file, until a stop.
fn export_tables(
	c: &Conn,
	files: &[(ObjectId, Dest)],
	format: &DataFormat,
	meter: &mut Meter<'_>,
) -> Vec<Result<u64, Option<String>>> {
	let _span = tracing::debug_span!("sqlite.export_tables", files = files.len()).entered();
	let resolved: Result<Vec<(ObjectId, PathBuf)>, String> = files
		.iter()
		.map(|(table, dest)| dest.path().map(|path| (table.clone(), path.to_owned())))
		.collect();
	let files = match resolved {
		Ok(files) => files,
		Err(why) => return files.iter().map(|_| Err(Some(why.clone()))).collect(),
	};
	export::export_tables(c, &files, format, &mut |p| meter.tick(p))
		.into_iter()
		.map(|done| done.result.map_err(failure))
		.collect()
}

#[cfg(test)]
mod tests {
	use std::{fmt::Write as _, sync::Arc};

	use parking_lot::Mutex;

	use super::Session;
	use crate::sqlite::{
		ObjectId, Value,
		conn::{OpenOptions, Source, Target},
		find,
		ident::Quotes,
		ops::{Event, Failed, Op, PageCaps, Reply, Ticket},
	};

	fn session(rows: usize, caps: PageCaps) -> Session {
		let mut s = Session::new(Arc::new(Mutex::new(Default::default())), caps);
		let reply = s.apply(
			1,
			Op::Open {
				target:  Target::Memory,
				options: OpenOptions::default(),
				quotes:  Quotes::Double,
				project: None,
			},
			&mut |_| {},
		);
		let Reply::Opened(Ok(opened)) = reply else {
			panic!("didn't open: {reply:?}");
		};
		assert!(opened.status.memory);
		s.conn_mut()
			.execute_clean(
				&format!(
					"CREATE TABLE t(a, b); WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM \
					 c WHERE i<{rows}) INSERT INTO t SELECT i, printf('row %d', i) FROM c;"
				),
				Source::App,
			)
			.unwrap();
		s
	}

	fn page(s: &mut Session, generation: u64, start: u64, asked: u64) -> Reply {
		s.apply(
			2,
			Op::Page {
				snapshot: None,
				model: 7,
				generation,
				sql: String::from("SELECT rowid, a, b FROM t"),
				start,
				asked,
				lead: 1,
				encoding: None,
				thumbs: false,
				ahead: None,
			},
			&mut |_| {},
		)
	}

	#[test]
	fn open_reports_status_and_schema() {
		let mut s = session(3, PageCaps::default());
		let reply = s.apply(3, Op::Refresh { schema: true }, &mut |_| {});
		let Reply::Landed(landed) = reply else {
			panic!("{reply:?}");
		};
		assert!(
			landed
				.schema
				.is_some_and(|schema| { schema.table(&crate::sqlite::ObjectId::main("t")).is_some() })
		);
		assert!(!landed.status.dirty);
	}

	/// The ops answered while `run` goes: each one's ticket and reply.
	fn answered(run: impl FnOnce(&mut dyn FnMut(Ticket, Event))) -> Vec<(Ticket, Reply)> {
		let mut done = Vec::new();
		run(&mut |ticket, event| {
			if let Event::Done(reply) = event {
				done.push((ticket, *reply));
			}
		});
		done
	}

	#[test]
	fn a_data_file_counts_its_whole_table_from_what_opening_read() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("t.parquet");
		let ids = arrow_array::Int64Array::from_iter_values(0..10_000);
		let batch =
			arrow_array::RecordBatch::try_from_iter([("id", Arc::new(ids) as arrow_array::ArrayRef)])
				.unwrap();
		let properties = parquet::file::properties::WriterProperties::builder()
			.set_max_row_group_row_count(Some(1000))
			.build();
		let file = std::fs::File::create(&path).unwrap();
		let mut writer =
			parquet::arrow::ArrowWriter::try_new(file, batch.schema(), Some(properties)).unwrap();
		writer.write(&batch).unwrap();
		writer.close().unwrap();
		let mut s = Session::new(Arc::new(Mutex::new(Default::default())), PageCaps::default());
		let open = Op::Open {
			target:  Target::File { path, read_only: true },
			options: OpenOptions::default(),
			quotes:  Quotes::Double,
			project: None,
		};
		assert!(matches!(s.apply(1, open, &mut |_| {}), Reply::Opened(Ok(_))));
		let mut count = |filter: &str, whole: Option<ObjectId>| {
			let seen = s.conn().log().since(0).len();
			let op = Op::Count {
				snapshot: None,
				model: 1,
				generation: 0,
				sql: format!("SELECT * FROM \"main\".\"t\"{filter}"),
				count_sql: Some(format!("SELECT COUNT(*) FROM \"main\".\"t\"{filter}")),
				whole,
			};
			let reply = s.apply(2, op, &mut |_| {});
			let ran = s.conn().log().since(seen).len();
			match reply {
				Reply::Counted(Ok(rows)) => (rows, ran),
				other => panic!("{other:?}"),
			}
		};
		assert_eq!(count("", Some(ObjectId::main("t"))), (10_000, 0), "no statement counts it");
		assert_eq!(count(" WHERE id < 2500", None), (2500, 1), "a filtered count runs");
		assert_eq!(count("", Some(ObjectId::main("other"))).0, 10_000, "another relation counts");
	}

	#[test]
	fn a_large_data_file_shows_its_leading_rows_while_the_rest_is_read() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("big.csv");
		let mut csv = String::from("n,word\n");
		for i in 0..20_000 {
			writeln!(csv, "{i},w{i}").unwrap();
		}
		// Past the leading rows, `n` turns out text.
		csv.push_str("late,end\n");
		std::fs::write(&path, csv).unwrap();
		let (tx, woken) = flume::bounded(1);
		let mut s = Session::new(Arc::new(Mutex::new(Default::default())), PageCaps::default());
		s.conn_mut().head_bytes = 4 << 10;
		s.conn_mut()
			.set_load_wake(stencil_thread::Wake::Channel(tx));
		let target = Target::File { path, read_only: true };
		let open = Op::Open {
			target,
			options: OpenOptions::default(),
			quotes: Quotes::Double,
			project: None,
		};
		let sql = String::from("SELECT rowid, n FROM big");
		let page = Op::Page {
			snapshot:   None,
			model:      1,
			generation: 0,
			sql:        sql.clone(),
			start:      0,
			asked:      50_000,
			lead:       1,
			encoding:   None,
			thumbs:     false,
			ahead:      None,
		};
		let count = Op::Count {
			snapshot: None,
			model: 1,
			generation: 0,
			sql,
			count_sql: None,
			whole: Some(ObjectId::main("big")),
		};
		let ops = [(1, open), (2, page), (3, count), (4, Op::Loaded)];
		let first = answered(|out| {
			for (ticket, op) in ops {
				s.run(ticket, op, out);
			}
		});
		let n_type = |schema: &crate::sqlite::schema::Schema| {
			schema.relation(&ObjectId::main("big")).unwrap().fields()[0]
				.ty
				.clone()
		};
		match &first[..] {
			[(1, Reply::Opened(Ok(opened))), (2, Reply::Paged(Ok(page)))] => {
				assert!(opened.loading);
				assert_eq!(n_type(&opened.schema), "BIGINT", "typed by the leading rows");
				assert!(page.rows.len() < 20_000 && !page.rows.is_empty(), "{} rows", page.rows.len());
				assert!(!page.end, "more rows are coming");
			},
			other => panic!("the count and Loaded should wait: {other:?}"),
		}
		// Each wake: how far the read got, until it ended.
		let rest = loop {
			woken
				.recv_timeout(std::time::Duration::from_secs(30))
				.unwrap();
			let rest = answered(|out| s.poll_load(out));
			if !s.conn().loading() {
				break rest;
			}
			assert!(rest.is_empty(), "nothing answers while the read goes on: {rest:?}");
		};
		match &rest[..] {
			[(3, Reply::Counted(Ok(count))), (4, Reply::Landed(landed))] => {
				assert_eq!(*count, 20_001);
				assert!(landed.result.is_ok(), "{landed:?}");
				assert_eq!(n_type(landed.schema.as_ref().unwrap()), "TEXT", "typed by every row");
			},
			other => panic!("{other:?}"),
		}
		assert!(!s.conn().loading());
	}

	#[test]
	fn a_page_sends_its_first_rows_ahead_of_the_rest() {
		let mut s = session(100, PageCaps::default());
		// What a page asking `asked` rows from `start`, 10 ahead, produces:
		// each part's and the reply's (start, rows, end).
		let mut read = |start: u64, asked: u64| {
			let mut parts = Vec::new();
			let op = Op::Page {
				snapshot: None,
				model: 7,
				generation: 1,
				sql: String::from("SELECT rowid, a, b FROM t"),
				start,
				asked,
				lead: 1,
				encoding: None,
				thumbs: false,
				ahead: Some(10),
			};
			let reply = s.apply(2, op, &mut |event| {
				if let Event::Part(page) = event {
					parts.push((page.start, page.rows.len(), page.end, page.rows[0][1].clone()));
				}
			});
			let Reply::Paged(Ok(page)) = reply else {
				panic!("{reply:?}");
			};
			(parts, (page.start, page.rows.len(), page.end, page.rows.first().map(|r| r[1].clone())))
		};
		assert_eq!(
			read(0, 50),
			(vec![(0, 10, false, Value::Integer(1))], (10, 40, false, Some(Value::Integer(11))))
		);
		assert_eq!(
			read(80, 50),
			(vec![(80, 10, false, Value::Integer(81))], (90, 10, true, Some(Value::Integer(91)))),
			"the data ends in the rest"
		);
		assert_eq!(
			read(95, 50),
			(vec![], (95, 5, true, Some(Value::Integer(96)))),
			"too few for a part"
		);
		assert_eq!(
			read(0, 10),
			(vec![], (0, 10, false, Some(Value::Integer(1)))),
			"no more than ahead"
		);
	}

	#[test]
	fn pages_end_only_where_the_data_does() {
		let mut s = session(25, PageCaps::default());
		let Reply::Paged(Ok(first)) = page(&mut s, 1, 0, 10) else {
			panic!("no page");
		};
		assert_eq!(first.rows.len(), 10);
		assert!(!first.end);
		let Reply::Paged(Ok(last)) = page(&mut s, 1, 20, 10) else {
			panic!("no page");
		};
		assert_eq!(last.start, 20);
		assert_eq!(last.rows.len(), 5);
		assert!(last.end, "the data ended inside the page");
		assert_eq!(last.rows[0][1], Value::Integer(21));
	}

	#[test]
	fn caps_end_pages_early_and_cut_long_cells() {
		let caps = PageCaps { bytes: Some(40), cell_bytes: Some(4) };
		let mut s = session(25, caps);
		let Reply::Paged(Ok(p)) = page(&mut s, 1, 0, 25) else {
			panic!("no page");
		};
		assert!(p.rows.len() < 25 && !p.rows.is_empty());
		assert!(!p.end, "a page cut short by the caps has more");
		assert_eq!(p.rows[0][2], Value::Text(String::from("row ")));
		assert!(p.cut.contains(&(0, 2, 5)));
		assert!(!p.cut.iter().any(|&(_, col, _)| col == 0), "lead values are never cut");
	}

	#[test]
	fn stale_reads_are_skipped() {
		let generations = Arc::new(Mutex::new(std::collections::HashMap::new()));
		let mut s = Session::new(Arc::clone(&generations), PageCaps::default());
		s.conn_mut()
			.open(Target::Memory, &OpenOptions::default())
			.unwrap();
		s.conn_mut()
			.execute_clean("CREATE TABLE t(a, b); INSERT INTO t VALUES(1, 2);", Source::App)
			.unwrap();
		generations.lock().insert(7, 2);
		assert!(matches!(page(&mut s, 1, 0, 10), Reply::Paged(Err(Failed::Stale))));
		let count = Op::Count {
			snapshot:   None,
			model:      7,
			generation: 1,
			sql:        String::from("SELECT * FROM t"),
			count_sql:  None,
			whole:      None,
		};
		assert!(matches!(s.apply(3, count, &mut |_| {}), Reply::Counted(Err(Failed::Stale))));
		assert!(matches!(page(&mut s, 2, 0, 10), Reply::Paged(Ok(p)) if p.rows.len() == 1));
	}

	/// The query the find tests search: row `r` holds `r + 1` and
	/// `row {r + 1}` ([`session`]).
	const FIND_SQL: &str = "SELECT rowid, a, b FROM t";

	/// Whole cells, as a regular expression.
	const FIND_OPTIONS: find::Options = find::Options { case: true, whole: true, regex: true };

	/// A search of [`FIND_SQL`]'s values `cols`, forward from `start` and
	/// counting it.
	fn search(rows: usize, cols: &[usize], start: (usize, usize)) -> find::Search {
		find::Search {
			sql: String::from(FIND_SQL),
			encoding: None,
			cols: cols.to_vec(),
			rows,
			start,
			include: true,
			back: false,
		}
	}

	/// How many times the session has read [`FIND_SQL`].
	fn find_reads(s: &Session) -> usize {
		let log = s.conn().log().entries(Source::App);
		log.iter().filter(|e| e.sql.starts_with(FIND_SQL)).count()
	}

	/// What `search` finds for `pattern`, and how many statements it ran.
	fn find_from(
		s: &mut Session,
		search: &find::Search,
		pattern: &str,
	) -> (Option<(usize, usize)>, usize) {
		let seen = find_reads(s);
		let op = Op::Find {
			search:  search.clone(),
			pattern: String::from(pattern),
			options: FIND_OPTIONS,
		};
		let reply = s.apply(4, op, &mut |_| {});
		let ran = find_reads(s) - seen;
		match reply {
			Reply::Found(Ok(found)) => (found, ran),
			other => panic!("{other:?}"),
		}
	}

	/// What [`find_from`] should find: the first match on a walk of both
	/// values of every row, one cell at a time from the start, wrapping
	/// once.
	fn walk_from(search: &find::Search, pattern: &str) -> Option<(usize, usize)> {
		let matcher = find::Matcher::new(pattern, FIND_OPTIONS).unwrap();
		let text = |cell: usize| {
			if cell.is_multiple_of(2) {
				(cell / 2 + 1).to_string()
			} else {
				format!("row {}", cell / 2 + 1)
			}
		};
		let total = search.rows * 2;
		let at = search.start.0 * 2 + search.start.1;
		let skip = usize::from(!search.include);
		(0..total)
			.map(|k| {
				if search.back {
					(at + total * 2 - k - skip) % total
				} else {
					(at + k + skip) % total
				}
			})
			.find(|&cell| matcher.matches(&text(cell)))
			.map(|cell| (cell / 2, cell % 2 + 1))
	}

	#[test]
	fn find_reports_the_first_match_or_a_bad_pattern() {
		let mut s = session(30, PageCaps::default());
		let search = search(30, &[1, 2], (0, 0));
		let found = s.apply(
			4,
			Op::Find {
				search:  search.clone(),
				pattern: String::from("ROW 12"),
				options: find::Options::default(),
			},
			&mut |_| {},
		);
		assert!(matches!(found, Reply::Found(Ok(Some((11, 2))))), "{found:?}");
		let bad = s.apply(
			5,
			Op::Find {
				search,
				pattern: String::from("("),
				options: find::Options { regex: true, ..find::Options::default() },
			},
			&mut |_| {},
		);
		assert!(matches!(bad, Reply::Found(Err(_))));
	}

	#[test]
	fn find_equals_a_walk_of_the_cells_from_every_start() {
		let rows = 6;
		let mut s = session(rows, PageCaps::default());
		for pattern in ["none", "row 4", "2|row 2|5"] {
			for at in 0..rows * 2 {
				for (include, back) in [(true, false), (false, false), (true, true), (false, true)] {
					let search =
						find::Search { include, back, ..search(rows, &[1, 2], (at / 2, at % 2)) };
					assert_eq!(
						find_from(&mut s, &search, pattern).0,
						walk_from(&search, pattern),
						"{pattern:?} in {search:?}"
					);
				}
			}
		}
	}

	#[test]
	fn find_runs_the_query_a_few_times_however_long_it_is() {
		const FORWARD: bool = false;
		const BACK: bool = true;
		// Several times the rows a search reads first.
		let rows = 9000;
		let start = (4500, 0);
		let mut s = session(rows, PageCaps::default());
		let mut check = |pattern: &str, start: (usize, usize), back: bool, statements: usize| {
			let search = find::Search { back, ..search(rows, &[1, 2], start) };
			assert_eq!(
				find_from(&mut s, &search, pattern),
				(walk_from(&search, pattern), statements),
				"{pattern:?} from {start:?}, back {back}"
			);
		};
		// Forward: the rows nearest the start, then twice as many after them
		// (here the rest of the run), then the same two from the top.
		check("row 5000", start, FORWARD, 1);
		check("row 8000", start, FORWARD, 2);
		check("row 100", start, FORWARD, 3);
		check("row 4000", start, FORWARD, 4);
		check("none", start, FORWARD, 4);
		// Back: the same from the other end.
		check("row 4000", start, BACK, 1);
		check("row 100", start, BACK, 2);
		check("row 8000", start, BACK, 3);
		check("row 5000", start, BACK, 4);
		check("none", start, BACK, 4);
		// The cells either side of the first read's edge: none is lost
		// between reads.
		check("row 6500", start, FORWARD, 1);
		check("6501", start, FORWARD, 2);
		check("row 2501", start, BACK, 1);
		check("2501", start, BACK, 2);
		// From the first or the last row the run is long enough for a third
		// read, twice as long again.
		check("row 5000", (0, 0), FORWARD, 2);
		check("row 8000", (0, 0), FORWARD, 3);
		check("row 5000", (rows - 1, 0), BACK, 2);
		check("row 100", (rows - 1, 0), BACK, 3);

		// Replace All reads the whole query once, and changes the cells that
		// match and no other.
		let seen = find_reads(&s);
		let replaced = s.apply(
			5,
			Op::ReplaceAll {
				search:  search(rows, &[2], start),
				pattern: String::from("row (100|8000)"),
				options: FIND_OPTIONS,
				with:    String::from("gone"),
				columns: vec![(String::from("a"), None), (String::from("b"), None)],
				table:   ObjectId::main("t"),
				pseudo:  Vec::new(),
			},
			&mut |_| {},
		);
		assert!(matches!(&replaced, Reply::Landed(l) if l.result.is_ok()), "{replaced:?}");
		assert_eq!(find_reads(&s) - seen, 1);
		let sql = String::from(
			"SELECT group_concat(b, ',' ORDER BY a) FROM t WHERE a IN (99, 100, 101, 7999, 8000, \
			 8001)",
		);
		let stored = s.apply(6, Op::Value { sql }, &mut |_| {});
		assert!(
			matches!(&stored, Reply::Value(Ok(Value::Text(b))) if b == "row 99,gone,row 101,row 7999,gone,row 8001"),
			"{stored:?}"
		);
	}

	#[test]
	fn replace_all_writes_in_search_order_from_the_start_cell() {
		let mut s = session(1, PageCaps::default());
		s.conn_mut()
			.execute_clean(
				"CREATE TABLE fwd(k TEXT UNIQUE); INSERT INTO fwd VALUES ('xx'), ('x'); CREATE TABLE \
				 bwd(k TEXT UNIQUE); INSERT INTO bwd VALUES ('xxx'), ('xx'), ('x');",
				Source::App,
			)
			.unwrap();
		// Each write frees the value the next one takes, so only the search
		// order from the start cell passes the `UNIQUE` constraint: the last
		// row first, then on from the top, or back up for a search back.
		for (table, rows, back, after) in [("fwd", 2, false, "x,"), ("bwd", 3, true, "xx,x,")] {
			let replaced = s.apply(
				6,
				Op::ReplaceAll {
					search:  find::Search {
						sql: format!("SELECT rowid, k FROM {table}"),
						back,
						..search(rows, &[1], (rows - 1, 0))
					},
					pattern: String::from("^x"),
					options: find::Options { regex: true, ..find::Options::default() },
					with:    String::new(),
					columns: vec![(String::from("k"), None)],
					table:   ObjectId::main(table),
					pseudo:  Vec::new(),
				},
				&mut |_| {},
			);
			assert!(
				matches!(&replaced, Reply::Landed(l) if l.result.is_ok()),
				"{table}: {replaced:?}"
			);
			let sql = format!("SELECT group_concat(k, ',' ORDER BY rowid) FROM {table}");
			let stored = s.apply(7, Op::Value { sql }, &mut |_| {});
			assert!(
				matches!(&stored, Reply::Value(Ok(Value::Text(k))) if k == after),
				"{table}: {stored:?}"
			);
		}
	}

	#[test]
	fn a_script_pauses_at_its_query_and_at_its_end() {
		use crate::sqlite::{
			ops::{Event, Paused},
			run::{Outcome, Scope, Step},
		};

		let mut s = session(2, PageCaps::default());
		let text = String::from("CREATE TABLE u(x); SELECT * FROM t; INSERT INTO u VALUES(1);");
		let at = 0..text.len();
		let mut ran = Vec::new();
		let first = s.apply(6, Op::RunStart { text, scope: Scope::All, at }, &mut |e| {
			if let Event::Ran(statement) = e {
				ran.push(statement.sql);
			}
		});
		let Reply::Paused(Paused { step: Ok(Some(Step::Statement(query))), schema: None, .. }) =
			first
		else {
			panic!("didn't pause at the query: {first:?}");
		};
		assert_eq!(query.outcome, Outcome::Rows { sql: String::from("SELECT * FROM t;") });
		assert_eq!(ran, ["CREATE TABLE u(x);"]);
		ran.clear();
		let second = s.apply(7, Op::RunContinue, &mut |e| {
			if let Event::Ran(statement) = e {
				ran.push(statement.sql);
			}
		});
		let Reply::Paused(Paused { step: Ok(None), status, schema: Some(schema) }) = second else {
			panic!("didn't pause at the end: {second:?}");
		};
		assert_eq!(ran, ["INSERT INTO u VALUES(1);"]);
		assert!(status.dirty);
		assert!(
			schema
				.relation(&crate::sqlite::ObjectId::main(String::from("u")))
				.is_some(),
			"the run's table is in the schema it hands back"
		);
		let after = s.apply(8, Op::RunContinue, &mut |_| {});
		assert!(matches!(after, Reply::Paused(Paused { step: Ok(None), .. })), "{after:?}");
	}

	#[test]
	fn exports_and_imports_report_progress_and_stop_when_canceled() {
		use crate::{
			csv::CsvOptions,
			sqlite::{
				export::{DataFormat, DumpOptions},
				import::{ImportOptions, ImportOutcome, Imported, Source as CsvSource},
				ops::{Dest, Event, Given},
			},
		};

		let mut s = session(600, PageCaps::default());
		let dir = tempfile::tempdir().unwrap();
		let csv = dir.path().join("t.csv");
		let header = CsvOptions { header: true, ..CsvOptions::default() };
		let mut progress = 0;
		let exported = s.apply(
			9,
			Op::Export {
				given:  Given::Sql(String::from("SELECT a, b FROM t")),
				format: DataFormat::Csv(header),
				dest:   Dest::File(csv.clone()),
			},
			&mut |e| {
				if matches!(e, Event::Progress { .. }) {
					progress += 1;
				}
			},
		);
		assert!(matches!(&exported, Reply::Exported(r) if r[..] == [Ok(600)]), "{exported:?}");
		assert!(progress > 0, "the export reported progress");

		let opts = ImportOptions { header: true, ..ImportOptions::default() };
		let source = CsvSource::File(csv);
		let imported = s.apply(
			10,
			Op::CsvImport {
				source: source.clone(),
				table:  String::from("back"),
				opts:   opts.clone(),
			},
			&mut |_| {},
		);
		let Reply::Imported(Ok(ImportOutcome::Csv(Imported { rows: 600, created: true, .. }))) =
			imported
		else {
			panic!("didn't import: {imported:?}");
		};

		// Canceled: the import stops at its first report and keeps nothing.
		s.canceled().lock().insert(11);
		let stopped =
			s.apply(11, Op::CsvImport { source, table: String::from("gone"), opts }, &mut |_| {});
		assert!(matches!(stopped, Reply::Imported(Err(None))), "{stopped:?}");
		assert!(
			s.conn()
				.schema()
				.relation(&crate::sqlite::ObjectId::main("gone"))
				.is_none()
		);

		s.canceled().lock().insert(12);
		let sql = dir.path().join("dump.sql");
		let dumped = s.apply(
			12,
			Op::Dump { options: DumpOptions::default(), dest: Dest::File(sql.clone()) },
			&mut |_| {},
		);
		assert!(matches!(&dumped, Reply::Exported(r) if r[..] == [Err(None)]), "{dumped:?}");
		assert!(!sql.exists(), "a stopped dump writes nothing");
	}

	#[test]
	fn record_edits_and_replace_all_land() {
		let mut s = session(3, PageCaps::default());
		let t = crate::sqlite::ObjectId::main("t");
		let set = s.apply(
			20,
			Op::SetCells {
				table:    t.clone(),
				cells:    vec![(String::from("a"), Value::Integer(1), Value::Integer(10))],
				pseudo:   Vec::new(),
				encoding: None,
			},
			&mut |_| {},
		);
		assert!(matches!(&set, Reply::Landed(l) if l.result.is_ok() && l.status.dirty), "{set:?}");
		let added = s.apply(21, Op::AddRecord { table: t.clone() }, &mut |_| {});
		assert!(matches!(added, Reply::Record(Ok(Some(Value::Integer(4))))), "{added:?}");
		let search = search(4, &[2], (0, 0));
		let replaced = s.apply(
			22,
			Op::ReplaceAll {
				search,
				pattern: String::from("row"),
				options: find::Options::default(),
				with: String::from("line"),
				columns: vec![(String::from("a"), None), (String::from("b"), None)],
				table: t,
				pseudo: Vec::new(),
			},
			&mut |_| {},
		);
		let Reply::Landed(landed) = replaced else {
			panic!("{replaced:?}");
		};
		assert_eq!(landed.result.as_deref(), Ok("3 replacement(s) made."));
		let sql = String::from("SELECT b FROM t WHERE a = 10");
		let value = s.apply(23, Op::Value { sql }, &mut |_| {});
		assert!(matches!(&value, Reply::Value(Ok(Value::Text(b))) if b == "line 1"), "{value:?}");
	}
}
