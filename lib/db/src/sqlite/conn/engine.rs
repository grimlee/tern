//! The connection itself: SQLite through rusqlite (native only).

use std::{
	cmp::Ordering,
	collections::HashMap,
	ops::ControlFlow,
	path::{Path, PathBuf},
	sync::{
		Arc, LazyLock,
		atomic::{AtomicU32, Ordering as AtomicOrdering},
	},
};

use parking_lot::Mutex;
use rusqlite::{OpenFlags, functions::FunctionFlags};
use stencil_thread::Wake;

use super::{
	Collations, Log, LogInner, NewEncoding, ObjectKind, OpenOptions, OpenReport, RESTOREPOINT, Rows,
	Source, Target, UNDOPOINT, needed_collation,
};
use crate::{
	format::{self, Format},
	sqlite::{
		Error, ObjectId, Result, Value, ident, lexer,
		query::{self, MAKE_SINGLE_VALUE},
		schema::{Create, Field, MasterRow, Schema, Table},
	},
	table::{
		self,
		load::{Head, Loading},
	},
};

/// How much of a data file opens at once when its format can open on the
/// leading rows ([`Conn::loading`]): enough for Browse Data's first page.
const HEAD_BYTES: u64 = 16 << 20;

/// One virtual table opened from a data file.
struct DataTable {
	/// The table's name in `main`.
	name:   String,
	/// The statement that made it.
	create: String,
	/// The rows it holds: the leading ones while `loading`.
	table:  Arc<dyn table::Table>,
}

/// A data file opened as one or more read-only tables ([`Conn::data_file`]).
struct Data {
	/// The tables in `main` (one for single-table formats, one per worksheet
	/// for spreadsheets).
	tables:  Vec<DataTable>,
	/// The read of the whole file, while it goes on ([`Conn::loading`]).
	loading: Option<Loading>,
}

/// Every live [`Log`] of a [`Conn`], which SQLite's error log reaches.
static LOGS: LazyLock<Mutex<Vec<std::sync::Weak<Mutex<LogInner>>>>> =
	LazyLock::new(|| Mutex::new(Vec::new()));

/// Adds `log` to the logs SQLite's error log reaches, forgetting dropped
/// ones.
fn register_log(log: &Log) {
	let mut logs = LOGS.lock();
	logs.retain(|l| l.strong_count() > 0);
	logs.push(Arc::downgrade(&log.0));
}

/// SQLite's error log callback (DB4S `errorLogCallback`): `(code)
/// message` into every live log.
fn error_log(code: std::ffi::c_int, message: &str) {
	let logs: Vec<Log> = LOGS
		.lock()
		.iter()
		.filter_map(std::sync::Weak::upgrade)
		.map(Log)
		.collect();
	tracing::debug!(code, logs = logs.len(), "sqlite error log entry");
	for log in logs {
		log.push(Source::Error, format!("({code}) {message}"));
	}
}

/// Installs [`error_log`] as SQLite's log callback, once per process and
/// before the first connection (DB4S does in `DBBrowserDB`'s constructor):
/// SQLite takes it only before it initializes, so a process that used
/// SQLite earlier goes without (warned).
fn install_error_log() {
	static INSTALL: std::sync::Once = std::sync::Once::new();
	INSTALL.call_once(|| {
		// SAFETY: runs once, before this crate opens any connection; a
		// SQLite that is already initialized refuses with SQLITE_MISUSE,
		// which is handled below.
		if let Err(error) = unsafe { rusqlite::trace::config_log(Some(error_log)) } {
			tracing::warn!(error = %error, "cannot install the sqlite error log; the Error Log stays empty");
		}
	});
}
/// Collations SQLite has built in and asks for anyway; DB4S never stands
/// in for them.
const BUILTIN_COLLATIONS: [&str; 3] = ["BINARY", "NOCASE", "RTRIM"];

/// Per-connection state the collation-needed callback reaches (SQLite's
/// callback is a plain function, so it finds its connection by handle).
struct Needed {
	/// Ask first or stand in at once.
	policy:  Collations,
	/// Names stood in for so far (allowed).
	created: Vec<String>,
	/// Names asked for and not allowed yet.
	pending: Vec<String>,
	/// The connection's log, where each stand-in is noted.
	log:     Log,
}

/// [`Needed`] by connection handle address.
static NEEDED: LazyLock<Mutex<HashMap<usize, Needed>>> =
	LazyLock::new(|| Mutex::new(HashMap::new()));

/// The key [`NEEDED`] files a connection under.
fn handle_key(db: &rusqlite::Connection) -> usize {
	// SAFETY: only the pointer's address is read, never dereferenced.
	let handle = unsafe { db.handle() };
	handle.addr()
}

/// DB4S's stand-in collation (`collCompare`): shorter sorts first, equal
/// lengths compare bytes.
fn fallback_compare(a: &str, b: &str) -> Ordering {
	a.len()
		.cmp(&b.len())
		.then_with(|| a.as_bytes().cmp(b.as_bytes()))
}

/// Registers the stand-in for `name` when the connection's policy allows,
/// else notes it as pending (the statement then fails for the UI to ask).
fn stand_in(db: &rusqlite::Connection, name: &str) -> rusqlite::Result<()> {
	if BUILTIN_COLLATIONS
		.iter()
		.any(|b| b.eq_ignore_ascii_case(name))
	{
		return Ok(());
	}
	let mut needed = NEEDED.lock();
	let Some(entry) = needed.get_mut(&handle_key(db)) else {
		return Ok(());
	};
	if entry.created.iter().any(|c| c.eq_ignore_ascii_case(name)) {
		return Ok(());
	}
	if entry.policy == Collations::Ask {
		if !entry.pending.iter().any(|c| c.eq_ignore_ascii_case(name)) {
			tracing::debug!("collation needed; waiting for the user");
			entry.pending.push(name.to_owned());
		}
		return Ok(());
	}
	register_stand_in(db, entry, name)
}

/// Registers DB4S's stand-in collation for `name` on `db` (DB4S
/// `requestCollation` after "Yes") and notes it.
fn register_stand_in(
	db: &rusqlite::Connection,
	entry: &mut Needed,
	name: &str,
) -> rusqlite::Result<()> {
	db.create_collation(name, fallback_compare)?;
	entry.pending.retain(|c| !c.eq_ignore_ascii_case(name));
	entry.created.push(name.to_owned());
	tracing::debug!("collation stand-in registered");
	entry.log.push(
		Source::App,
		format!(
			"-- Collation '{name}' is not available; using a byte-comparing stand-in. Create a \
			 backup before writing."
		),
	);
	Ok(())
}

/// SQLite's collation-needed callback.
fn collation_needed(db: &rusqlite::Connection, name: &str) -> rusqlite::Result<()> {
	stand_in(db, name)
}

/// The `UTF16` collation: compares UTF-16 code units (DB4S
/// `sqlite_compare_utf16`, `QString::compare`).
fn compare_utf16(a: &str, b: &str) -> Ordering {
	a.encode_utf16().cmp(b.encode_utf16())
}

/// The `UTF16CI` collation: [`compare_utf16`] after case folding.
fn compare_utf16_ci(a: &str, b: &str) -> Ordering {
	let fold = |s: &str| s.chars().flat_map(char::to_lowercase).collect::<String>();
	compare_utf16(&fold(a), &fold(b))
}

/// The error a user function reports to SQLite.
#[derive(Debug)]
struct FunctionError;

impl std::fmt::Display for FunctionError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(&stencil_i18n::tr!("database.invalid_operand"))
	}
}

impl std::error::Error for FunctionError {}

/// How many compiled patterns `REGEXP` keeps across statements (DB4S
/// caches the last 50).
const REGEX_CACHE: usize = 50;

/// Registers `REGEXP(pattern, text)` in the PCRE-style dialect of
/// [`crate::sqlite::regex`] (Unicode-aware; an invalid pattern fails with
/// DB4S's "invalid operand"; `NULL` reads as empty text).
fn register_regexp(db: &rusqlite::Connection) -> rusqlite::Result<()> {
	type Regex = crate::sqlite::regex::Regex;
	// Least recently used at the front.
	let cache: Mutex<Vec<(String, Arc<Regex>)>> = Mutex::new(Vec::with_capacity(REGEX_CACHE));
	db.create_scalar_function(
		"REGEXP",
		2,
		FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
		move |ctx| {
			let regex = ctx
				.get_or_create_aux(0, |raw| -> Result<Arc<Regex>, FunctionError> {
					let owned;
					let pattern = match raw {
						rusqlite::types::ValueRef::Text(b) if let Ok(s) = std::str::from_utf8(b) => s,
						other => {
							owned = Value::from_ref(other, None).text().into_owned();
							&owned
						},
					};
					let mut cache = cache.lock();
					if let Some(at) = cache.iter().position(|(p, _)| p == pattern) {
						let hit = cache.remove(at);
						let regex = Arc::clone(&hit.1);
						cache.push(hit);
						return Ok(regex);
					}
					let compiled = Arc::new(Regex::new(pattern).map_err(|_| FunctionError)?);
					if cache.len() == REGEX_CACHE {
						cache.remove(0);
					}
					cache.push((pattern.to_owned(), Arc::clone(&compiled)));
					Ok(compiled)
				})
				.map_err(|_| rusqlite::Error::UserFunctionError(Box::new(FunctionError)))?;
			match ctx.get_raw(1) {
				rusqlite::types::ValueRef::Text(b) if let Ok(s) = std::str::from_utf8(b) => {
					Ok(regex.is_match(s))
				},
				other => Ok(regex.is_match(&Value::from_ref(other, None).text())),
			}
		},
	)
}

/// Registers [`MAKE_SINGLE_VALUE`]: every argument as
/// `<byte length>:<text>`, concatenated ([`query::rowid_value`]).
fn register_make_single_value(db: &rusqlite::Connection) -> rusqlite::Result<()> {
	db.create_scalar_function(
		MAKE_SINGLE_VALUE,
		-1,
		FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
		|ctx| {
			let values: Vec<Value> = (0..ctx.len())
				.map(|i| Value::from_ref(ctx.get_raw(i), None))
				.collect();
			Ok(query::rowid_value(&values))
		},
	)
}

/// Reads up to `take` rows of `stmt` after skipping `skip`; `ahead`, when
/// given, gets its first rows as soon as they are read
/// ([`Conn::fetch_ahead`]), and the result holds the rest.
fn read_rows(
	stmt: &mut rusqlite::Statement<'_>,
	skip: u64,
	take: Option<u64>,
	encoding: Option<&'static encoding_rs::Encoding>,
	mut ahead: Option<Ahead<'_>>,
) -> Result<Rows> {
	let columns: Vec<String> = stmt.column_names().map(str::to_owned).collect();
	let decltypes = stmt
		.columns()
		.map(|c| c.decl_type().map(str::to_owned))
		.collect();
	let mut out = Rows { columns, decltypes, rows: Vec::new() };
	each_row(stmt, skip, take, encoding, &mut |cells| {
		out.rows.push(cells);
		if let Some((rows, take)) = &mut ahead
			&& out.rows.len() as u64 == *rows
		{
			take(Rows {
				columns:   out.columns.clone(),
				decltypes: out.decltypes.clone(),
				rows:      std::mem::take(&mut out.rows),
			});
			ahead = None;
		}
		ControlFlow::Continue(())
	})?;
	Ok(out)
}

/// Hands `visit` up to `take` rows of `stmt` after skipping `skip`, each as
/// it is read, until `visit` breaks.
fn each_row(
	stmt: &mut rusqlite::Statement<'_>,
	skip: u64,
	take: Option<u64>,
	encoding: Option<&'static encoding_rs::Encoding>,
	visit: &mut dyn FnMut(Vec<Value>) -> ControlFlow<()>,
) -> Result<()> {
	if take == Some(0) {
		return Ok(());
	}
	let width = stmt.column_count();
	let mut rows = stmt.raw_query();
	let mut index = 0u64;
	while let Some(row) = rows.next()? {
		if index >= skip {
			if take.is_some_and(|take| index - skip >= take) {
				break;
			}
			let mut cells = Vec::with_capacity(width);
			for i in 0..width {
				cells.push(Value::from_ref(row.get_ref(i)?, encoding));
			}
			if visit(cells).is_break() {
				break;
			}
		}
		index += 1;
	}
	Ok(())
}

/// How many of a read's first rows go ahead, and what takes them
/// ([`Conn::fetch_ahead`]).
pub type Ahead<'a> = (u64, &'a mut dyn FnMut(Rows));

/// Whether `sql` starts (after whitespace and comments) with a statement
/// that changes the schema, so DB4S's `executeSQL` reloads it.
fn changes_structure(sql: &str) -> bool {
	matches!(lexer::first_keyword(sql).as_deref(), Some("ALTER" | "CREATE" | "DROP" | "ROLLBACK"))
}

/// A table name in `schema` nobody uses: `sqlb_temp_table_<n>` (DB4S
/// `generateTemporaryTableName`).
fn temporary_table_name(schema: &Schema, in_schema: &str) -> String {
	static COUNTER: AtomicU32 = AtomicU32::new(0);
	loop {
		let name = format!("sqlb_temp_table_{}", COUNTER.fetch_add(1, AtomicOrdering::Relaxed) + 1);
		if schema
			.relation(&ObjectId::new(in_schema, name.as_str()))
			.is_none()
		{
			return name;
		}
	}
}

/// One connection (or none open yet).
pub struct Conn {
	/// The open database.
	db: Option<rusqlite::Connection>,
	/// What ran through it.
	log: Log,
	/// The open file; `None` in memory or closed.
	path: Option<PathBuf>,
	/// Opened read-only (asked for, or the file or its directory is not
	/// writable).
	read_only: bool,
	/// The data file opened as its one table.
	data: Option<Data>,
	/// Fires once a data file being read whole is ([`Conn::set_load_wake`]).
	load_wake: Wake,
	/// How much of a data file opens at once ([`HEAD_BYTES`]).
	pub(crate) head_bytes: u64,
	/// The savepoints set and not yet released, oldest first (DB4S
	/// `savepointList`); non-empty = unsaved changes.
	savepoints: Vec<String>,
	/// The schema as last read.
	schema: Schema,
	/// Whether SQL may call `load_extension()` (restored after
	/// [`Conn::load_extension`]).
	load_extension_from_sql: bool,
	/// What the open database was opened with ([`Conn::save_as`] reopens
	/// with it).
	options: OpenOptions,
}

impl Conn {
	/// No database open yet. The first one in the process installs
	/// SQLite's error log ([`Source::Error`]), which reaches this
	/// connection's log from now on.
	pub fn new() -> Self {
		install_error_log();
		let log = Log::default();
		register_log(&log);
		Self {
			db: None,
			log,
			path: None,
			read_only: false,
			data: None,
			load_wake: Wake::Noop,
			head_bytes: HEAD_BYTES,
			savepoints: Vec::new(),
			schema: Schema::new(),
			load_extension_from_sql: false,
			options: OpenOptions::default(),
		}
	}

	/// The statement log.
	pub const fn log(&self) -> &Log {
		&self.log
	}

	/// The raw connection, for the engine's own modules.
	pub(crate) fn raw(&self) -> Result<&rusqlite::Connection> {
		self.db.as_ref().ok_or(Error::Closed)
	}

	/// What interrupts the open database's running statement.
	pub fn interrupt_handle(&self) -> Option<rusqlite::InterruptHandle> {
		self
			.db
			.as_ref()
			.map(rusqlite::Connection::get_interrupt_handle)
	}

	// ── open / close ────────────────────────────────────────────────

	/// Opens `target` (DB4S `open`/`create`), closing what was open first
	/// without committing it (decide Write or Revert before). Registers the
	/// UTF16/UTF16CI collations, the collation stand-in, `REGEXP` (unless
	/// disabled), [`MAKE_SINGLE_VALUE`] and every table format's module and
	/// functions ([`table::register`]), sets `foreign_keys`, loads
	/// the extensions, runs the startup SQL on writable databases and reads
	/// the schema. Extension and startup-SQL failures don't stop it; they
	/// come back in the report.
	///
	/// A [`Target::File`] whose [`crate::format`] opens as a table (a
	/// Parquet or CSV file) opens read-only as an in-memory database holding
	/// that one table, named after the file ([`format::table_name`]). A
	/// large file of a format that can opens on its leading rows and is read
	/// whole on a thread of its own ([`Conn::loading`]).
	pub fn open(&mut self, target: Target, options: &OpenOptions) -> Result<OpenReport> {
		let _span = tracing::debug_span!("sqlite_open").entered();
		self.close()?;
		let flags = OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX;
		let mut data = None;
		let (db, path, read_only) = match target {
			Target::Memory => (rusqlite::Connection::open_in_memory()?, None, false),
			Target::File { path, .. }
				if let Some(format) = format::detect(&path).and_then(Format::table) =>
			{
				let opened = match format.module {
					"xlsx" | "ods" | "xls" => {
						let sheets = table::vtab::guarded(|| match format.module {
							"xlsx" => crate::spreadsheet::open_xlsx_sheets(&path),
							"ods" => crate::spreadsheet::open_ods_sheets(&path),
							"xls" => crate::xls::open_xls_sheets(&path),
							_ => unreachable!(),
						})?;
						let tables = sheets
							.into_iter()
							.map(|sheet| {
								let create =
									table::create_sql_with(format.module, &sheet.table_name, &path, &[(
										"sheet",
										&sheet.sheet_name,
									)]);
								DataTable { name: sheet.table_name, create, table: sheet.table }
							})
							.collect();
						(tables, None)
					},
					_ => {
						let name = format::table_name(&path);
						let create = table::create_sql(format.module, &name, &path);
						// Opened here, so the connection knows the table it makes.
						let Head { table, rest } = table::vtab::guarded(|| match format.head {
							Some(head) => head(&path, self.head_bytes),
							None => (format.open)(&path, &[]).map(|table| Head { table, rest: None }),
						})?;
						(vec![DataTable { name, create, table }], rest)
					},
				};
				data = Some(opened);
				(rusqlite::Connection::open_in_memory()?, Some(path), true)
			},
			Target::Create(path) => {
				create_file(&path, options.encoding, &self.log)?;
				let db = rusqlite::Connection::open_with_flags(
					&path,
					flags | OpenFlags::SQLITE_OPEN_READ_WRITE,
				)?;
				let read_only = db.is_readonly("main")? || !dir_writable(&path);
				(db, Some(path), read_only)
			},
			Target::File { path, read_only } => {
				let mode = if read_only {
					OpenFlags::SQLITE_OPEN_READ_ONLY
				} else {
					OpenFlags::SQLITE_OPEN_READ_WRITE
				};
				let db = rusqlite::Connection::open_with_flags(&path, flags | mode)?;
				let read_only = read_only || db.is_readonly("main")? || !dir_writable(&path);
				(db, Some(path), read_only)
			},
		};
		table::register(&db)?;
		let data = match data {
			Some((tables, rest)) => {
				for entry in &tables {
					self.log.push(Source::App, entry.create.as_str());
					table::create_with(&db, &entry.create, Arc::clone(&entry.table))?;
				}
				let loading = rest.map(|rest| Loading::spawn(rest, self.load_wake.clone()));
				Some(Data { tables, loading })
			},
			None => None,
		};
		let report = self.adopt(db, path, read_only, options, &[])?;
		self.data = data;
		Ok(report)
	}

	/// Whether the open data file's table holds only its leading rows
	/// while the whole file is read ([`Conn::finish_loading`]).
	pub fn loading(&self) -> bool {
		self.data.as_ref().is_some_and(|d| d.loading.is_some())
	}

	/// How far the data file being read whole got: units read and in all
	/// ([`Conn::loading`]).
	pub fn load_progress(&self) -> Option<(u64, u64)> {
		Some(self.data.as_ref()?.loading.as_ref()?.progress())
	}

	/// How many rows relation `id` holds, when the connection knows without
	/// reading them: the data file's table, from what opening it read (a
	/// Parquet footer, a CSV's whole read), unless the file is still being
	/// read whole.
	pub fn known_rows(&self, id: &ObjectId) -> Option<u64> {
		let data = self.data.as_ref().filter(|d| d.loading.is_none())?;
		if id.schema != "main" {
			return None;
		}
		data
			.tables
			.iter()
			.find(|entry| entry.name == id.name)
			.map(|entry| entry.table.chunks().last().map_or(0, |rows| rows.end))
	}

	/// Sets what fires as a data file being read whole gets on and once it
	/// is, so its owner reports [`Conn::load_progress`] and calls
	/// [`Conn::finish_loading`] (the next open's read on).
	pub fn set_load_wake(&mut self, wake: Wake) {
		self.load_wake = wake;
	}

	/// Puts the data file read whole in place of its leading rows, once it
	/// is ([`Conn::loading`]): the table is made again over every row and
	/// the schema read again. `None` while the read goes on.
	///
	/// # Errors
	///
	/// The file didn't read whole (changed, unreadable): the table keeps
	/// its leading rows. SQLite refused making the table again.
	pub fn finish_loading(&mut self) -> Option<Result<()>> {
		let data = self.data.as_mut()?;
		let whole = data.loading.as_ref()?.take()?;
		data.loading = None;
		let whole = match whole {
			Ok(whole) => whole,
			Err(error) => return Some(Err(Error::Message(error.to_string()))),
		};
		let Some(first) = data.tables.first() else {
			return Some(Ok(()));
		};
		let (name, create) = (first.name.clone(), first.create.clone());
		let swapped = (|| {
			let drop = format!("DROP TABLE \"main\".{}", table::source::quote(&name));
			self.log.push(Source::App, drop.as_str());
			self.raw()?.execute_batch(&drop)?;
			self.log.push(Source::App, create.as_str());
			table::create_with(self.raw()?, &create, Arc::clone(&whole))?;
			self.reload_schema()
		})();
		if swapped.is_ok()
			&& let Some(data) = &mut self.data
			&& let Some(first) = data.tables.first_mut()
		{
			first.table = whole;
		}
		Some(swapped)
	}

	/// Stops reading the data file whole; its table keeps the leading
	/// rows.
	pub fn stop_loading(&mut self) {
		if let Some(data) = &mut self.data {
			data.loading = None;
		}
	}

	/// Makes `db` the open database and sets it up as [`Conn::open`]
	/// describes; `allowed` are collations the user already allowed (they
	/// get the stand-in at once). A setup failure closes it again.
	fn adopt(
		&mut self,
		db: rusqlite::Connection,
		path: Option<PathBuf>,
		read_only: bool,
		options: &OpenOptions,
		allowed: &[String],
	) -> Result<OpenReport> {
		db.create_collation("UTF16", compare_utf16)?;
		db.create_collation("UTF16CI", compare_utf16_ci)?;
		let mut entry = Needed {
			policy:  options.collations,
			created: Vec::new(),
			pending: Vec::new(),
			log:     self.log.clone(),
		};
		for name in allowed {
			register_stand_in(&db, &mut entry, name)?;
		}
		NEEDED.lock().insert(handle_key(&db), entry);
		db.collation_needed(collation_needed)?;
		self.db = Some(db);
		self.path = path;
		self.read_only = read_only;
		self.data = None;
		self.savepoints.clear();
		self.load_extension_from_sql = options.load_extension_from_sql;
		options.clone_into(&mut self.options);
		match self.setup(options) {
			Ok(report) => {
				if let Some(path) = &self.path {
					tracing::info!(path = %path.display(), read_only, "database opened");
				} else {
					tracing::info!("in-memory database opened");
				}
				Ok(report)
			},
			Err(error) => {
				tracing::debug!(error = %error, "database setup failed; closing it");
				if let Err(close) = self.close() {
					tracing::warn!(error = %close, "cannot close the half-opened database");
				}
				Err(error)
			},
		}
	}

	/// The part of [`Conn::open`] after the file is open.
	fn setup(&mut self, options: &OpenOptions) -> Result<OpenReport> {
		self.set_pragma("main", "foreign_keys", if options.foreign_keys { "1" } else { "0" })?;
		let db = self.raw()?;
		if options.regex {
			register_regexp(db)?;
		}
		register_make_single_value(db)?;
		let mut report = OpenReport::default();
		self.set_load_extension_enabled(options.load_extension_from_sql)?;
		for path in &options.extensions {
			if let Err(error) = self.load_extension(path, None) {
				report
					.extension_errors
					.push((path.clone(), error.to_string()));
			}
		}
		if !self.read_only
			&& !options.startup_sql.trim().is_empty()
			&& let Err(error) = crate::sqlite::run::batch(
				self,
				&options.startup_sql,
				crate::sqlite::run::Batch::Clean,
				&mut |_| true,
			) {
			report.startup_sql_error = Some(error.to_string());
		}
		self.reload_schema()?;
		Ok(report)
	}

	/// Closes the database (DB4S `close` after its Save/Discard question):
	/// nothing is committed here; open savepoints are rolled back by
	/// SQLite. Call [`Conn::release_all`] or [`Conn::revert_all`] first.
	pub fn close(&mut self) -> Result<()> {
		if let Some(db) = self.db.take() {
			NEEDED.lock().remove(&handle_key(&db));
			if let Err((_, error)) = db.close() {
				tracing::warn!(error = %error, "database didn't close cleanly");
				self.log.push(
					Source::App,
					format!("-- Database didn't close correctly, probably still busy: {error}"),
				);
			}
			if let Some(path) = &self.path {
				tracing::info!(path = %path.display(), "database closed");
			} else {
				tracing::info!("in-memory database closed");
			}
		}
		self.path = None;
		self.read_only = false;
		self.data = None;
		self.savepoints.clear();
		self.schema = Schema::new();
		Ok(())
	}

	/// Whether a database is open.
	pub const fn is_open(&self) -> bool {
		self.db.is_some()
	}

	/// The open file; `None` for an in-memory database or when closed.
	pub fn path(&self) -> Option<&Path> {
		self.path.as_deref()
	}

	/// Whether the open database lives in memory.
	pub const fn is_memory(&self) -> bool {
		self.db.is_some() && self.path.is_none()
	}

	/// Whether the open database is read-only (the header chip; edits are
	/// refused).
	pub const fn read_only(&self) -> bool {
		self.read_only
	}

	/// Whether the open database is a data file (Parquet, CSV) opened as
	/// its one read-only table, which has no structure to edit: no
	/// indices, triggers or columns to change.
	pub const fn data_file(&self) -> bool {
		self.data.is_some()
	}

	/// The main database's text encoding (`PRAGMA encoding`: `UTF-8`,
	/// `UTF-16le`, `UTF-16be`), shown next to the file name.
	pub fn encoding(&self) -> Result<String> {
		Ok(self.pragma("main", "encoding")?.text().into_owned())
	}

	/// The collations the stand-in was registered for since opening, so
	/// the UI can tell the user once.
	pub fn auto_collations(&self) -> Vec<String> {
		let Ok(db) = self.raw() else {
			return Vec::new();
		};
		NEEDED
			.lock()
			.get(&handle_key(db))
			.map_or_default(|n| n.created.clone())
	}

	/// The collations statements (or the schema) asked for that wait for
	/// the user's consent ([`Collations::Ask`]), oldest first: what to ask
	/// about after an [`Error::CollationNeeded`], or right after opening.
	pub fn pending_collations(&self) -> Vec<String> {
		let Ok(db) = self.raw() else {
			return Vec::new();
		};
		NEEDED
			.lock()
			.get(&handle_key(db))
			.map_or_default(|n| n.pending.clone())
	}

	/// The user said yes to "Collation needed! Proceed?" for `name` (DB4S
	/// `requestCollation`): registers the byte-comparing stand-in, noted in
	/// the log and kept for this connection (also across
	/// [`Conn::save_as`]); retry what failed. Built-in collations need
	/// nothing.
	pub fn allow_collation(&mut self, name: &str) -> Result<()> {
		let db = self.raw()?;
		if BUILTIN_COLLATIONS
			.iter()
			.any(|b| b.eq_ignore_ascii_case(name))
		{
			return Ok(());
		}
		let mut needed = NEEDED.lock();
		let Some(entry) = needed.get_mut(&handle_key(db)) else {
			return Err(Error::Closed);
		};
		if entry.created.iter().any(|c| c.eq_ignore_ascii_case(name)) {
			return Ok(());
		}
		register_stand_in(db, entry, name)?;
		Ok(())
	}

	/// Changes whether unknown collations are asked about (DB4S's "Yes.
	/// Don't ask again" turns asking off): [`Collations::Fallback`] also
	/// allows every pending one.
	pub fn set_collation_policy(&mut self, policy: Collations) -> Result<()> {
		self.options.collations = policy;
		let db = self.raw()?;
		let mut needed = NEEDED.lock();
		let Some(entry) = needed.get_mut(&handle_key(db)) else {
			return Err(Error::Closed);
		};
		entry.policy = policy;
		if policy == Collations::Fallback {
			for name in entry.pending.clone() {
				register_stand_in(db, entry, &name)?;
			}
		}
		Ok(())
	}

	/// Saves the database under a new name (DB4S Save Database As,
	/// `DBBrowserDB::saveAs`): copies `main` to `path` through SQLite's
	/// backup API (an existing file is overwritten; the UI's save dialog
	/// confirms that), reporting pages copied, then continues on the new
	/// file as DB4S does: the old connection closes, attached databases
	/// and temporary objects go with it, the new file opens writable with
	/// the same options (functions, extensions and allowed collations
	/// again; the startup SQL doesn't run again) and the schema is reread.
	/// Works for in-memory and read-only databases. Refused while
	/// [`Conn::dirty`] (DB4S disables the action then); `progress`
	/// returning `false` cancels with [`Error::Interrupted`] and the
	/// database stays as it was.
	pub fn save_as(
		&mut self,
		path: &Path,
		progress: &mut dyn FnMut(crate::csv::Progress) -> bool,
	) -> Result<()> {
		let _span = tracing::debug_span!("sqlite_save_as").entered();
		let source = self.raw()?;
		if self.dirty() {
			return Err(Error::Message(stencil_i18n::tr!("database.save_dirty").into_owned()));
		}
		self.log.push(
			Source::App,
			stencil_i18n::tr!("database.saving_as", path = path.display().to_string()),
		);
		let mut target = rusqlite::Connection::open_with_flags(
			path,
			OpenFlags::SQLITE_OPEN_READ_WRITE
				| OpenFlags::SQLITE_OPEN_CREATE
				| OpenFlags::SQLITE_OPEN_URI
				| OpenFlags::SQLITE_OPEN_NO_MUTEX,
		)?;
		backup(source, &mut target, progress)?;
		table::register(&target)?;
		let read_only = target.is_readonly("main")? || !dir_writable(path);
		let allowed = self.auto_collations();
		let startup_sql = self.options.startup_sql.clone();
		let options = OpenOptions { startup_sql: String::new(), ..self.options.clone() };
		self.close()?;
		let report = self.adopt(target, Some(path.to_path_buf()), read_only, &options, &allowed)?;
		self.options.startup_sql = startup_sql;
		for (extension, error) in &report.extension_errors {
			tracing::warn!(
				path = %extension.display(),
				error = %error,
				"extension didn't load again after save as"
			);
		}
		Ok(())
	}

	// ── schema ──────────────────────────────────────────────────────

	/// The schema as last read (all databases: `main`, `temp`, attached).
	pub const fn schema(&self) -> &Schema {
		&self.schema
	}

	/// Reads the schema again (DB4S `updateSchema`): `PRAGMA database_list`,
	/// each database's `sqlite_master` (`sqlite_temp_master` for `temp`),
	/// and `PRAGMA table_info` for views, virtual and unparsable tables.
	/// Collations the schema names that SQLite lacks get the stand-in now,
	/// or wait in [`Conn::pending_collations`] while asking
	/// ([`Collations::Ask`]) (the collation-needed callback misses UTF-16
	/// databases).
	pub fn reload_schema(&mut self) -> Result<()> {
		let _span = tracing::debug_span!("sqlite_schema").entered();
		let mut schema = Schema::new();
		for (name, _) in self.databases()? {
			schema.add_schema(&name);
			let sql = if name == "temp" {
				String::from("SELECT type,name,sql,tbl_name FROM sqlite_temp_master;")
			} else {
				format!("SELECT type,name,sql,tbl_name FROM {}.sqlite_master;", ident::quote(&name))
			};
			self.log.push(Source::App, sql.as_str());
			let db = self.raw()?;
			let mut stmt = db.prepare(&sql)?;
			let mut rows = stmt.query([])?;
			while let Some(row) = rows.next()? {
				schema.insert(MasterRow {
					schema: name.clone(),
					kind:   row.get(0)?,
					name:   row.get(1)?,
					sql:    row.get(2)?,
					table:  row.get(3)?,
				});
			}
		}
		schema.fill_columns(|id| {
			self
				.column_info(id)
				.inspect_err(|error| {
					tracing::warn!(error = %error, "cannot read a relation's columns; showing none");
				})
				.unwrap_or_default()
		});
		tracing::debug!(schemata = schema.schemata.len(), "schema loaded");
		self.schema = schema;
		self.stand_in_schema_collations()
	}

	/// Registers the stand-in for collations the schema uses that SQLite
	/// doesn't have (`PRAGMA collation_list`), or notes them as pending.
	fn stand_in_schema_collations(&self) -> Result<()> {
		let db = self.raw()?;
		let mut used: Vec<String> = Vec::new();
		for objects in self.schema.schemata.values() {
			for table in objects.tables.values() {
				used.extend(
					table
						.fields
						.iter()
						.filter_map(|f| f.collation().map(str::to_owned)),
				);
			}
			for index in objects.indices.values() {
				used.extend(index.columns.iter().filter_map(|c| c.collate.clone()));
			}
		}
		// `PRAGMA collation_list` can't tell: the schema's own parse leaves
		// placeholders for collations it names. Compiling one is the test
		// (the collation-needed callback skips UTF-16 databases, so a
		// missing one is noted here as well).
		for name in used {
			let name = lexer::unquote(&name).into_owned();
			// A comparison: a bare `COLLATE` isn't resolved until one needs it.
			let probe = format!("SELECT '' = '' COLLATE {}", ident::quote(&name));
			if let Err(error) = db.prepare(&probe)
				&& needed_collation(&error.to_string()).is_some()
			{
				stand_in(db, &name)?;
			}
		}
		Ok(())
	}

	/// A relation's columns as SQLite reports them (DB4S
	/// `queryColumnInformation`): `(name, type)` from `PRAGMA table_info`.
	pub fn column_info(&self, id: &ObjectId) -> Result<Vec<(String, String)>> {
		let schema = if id.schema.is_empty() {
			"main"
		} else {
			id.schema.as_str()
		};
		let sql = format!("PRAGMA {}.TABLE_INFO({});", ident::quote(schema), ident::quote(&id.name));
		self.log.push(Source::App, sql.as_str());
		let db = self.raw()?;
		let mut stmt = db.prepare(&sql)?;
		let columns = stmt
			.query_map([], |row| {
				let name: Option<String> = row.get(1)?;
				let ty: Option<String> = row.get(2)?;
				Ok((name.unwrap_or_default(), ty.unwrap_or_default()))
			})?
			.collect::<rusqlite::Result<_>>()?;
		Ok(columns)
	}

	/// The open databases `(alias, file)` from `PRAGMA database_list`:
	/// `main`, `temp` and every attached one (empty file in memory).
	pub fn databases(&self) -> Result<Vec<(String, String)>> {
		let sql = "PRAGMA database_list;";
		self.log.push(Source::App, sql);
		let db = self.raw()?;
		let mut stmt = db.prepare(sql)?;
		let list = stmt
			.query_map([], |row| {
				let file: Option<String> = row.get(2)?;
				Ok((row.get::<_, String>(1)?, file.unwrap_or_default()))
			})?
			.collect::<rusqlite::Result<_>>()?;
		Ok(list)
	}

	/// Attaches the database file `path` as `alias` (DB4S `attach`; the UI
	/// proposes [`super::default_alias`]) and rereads the schema. SQLite refuses
	/// it inside a transaction: offer Write Changes first while dirty.
	pub fn attach(&mut self, path: &Path, alias: &str) -> Result<()> {
		let sql =
			format!("ATTACH {} AS {}", ident::string(&path.to_string_lossy()), ident::quote(alias));
		self.execute_clean(&sql, Source::App)?;
		self.reload_schema()
	}

	/// Detaches the database attached as `alias` (DB4S `detach`) and
	/// rereads the schema.
	pub fn detach(&mut self, alias: &str) -> Result<()> {
		let sql = format!("DETACH {};", ident::quote(alias));
		self.execute_clean(&sql, Source::App)?;
		self.reload_schema()
	}

	// ── statements ──────────────────────────────────────────────────

	/// Runs `sql` (one or more statements) and logs it, nothing more: no
	/// savepoint, no schema reload (DB4S `executeSQL` under
	/// `NoStructureUpdateChecks` with `dirtyDB` off).
	pub(crate) fn exec(&self, sql: &str, source: Source) -> Result<()> {
		self.log.push(source, sql);
		self.raw()?.execute_batch(sql)?;
		Ok(())
	}

	/// Runs `sql` as an edit (DB4S `executeSQL` with `dirtyDB`): sets the
	/// [`RESTOREPOINT`] savepoint first (on writable databases), logs it,
	/// and rereads the schema after `ALTER`/`CREATE`/`DROP`/`ROLLBACK`.
	pub fn execute(&mut self, sql: &str, source: Source) -> Result<()> {
		if !self.read_only {
			self.set_savepoint(RESTOREPOINT)?;
		}
		self.execute_clean(sql, source)
	}

	/// Runs `sql` without a savepoint (DB4S `executeSQL` with `dirtyDB`
	/// off: statements that must not run in a transaction, or that change
	/// nothing worth reverting); logs it and rereads the schema after
	/// structure changes.
	pub fn execute_clean(&mut self, sql: &str, source: Source) -> Result<()> {
		self.exec(sql, source)?;
		self.sync_transaction();
		if changes_structure(sql) {
			self.reload_schema()?;
		}
		Ok(())
	}

	/// The first column of the first row `sql` returns, `NULL` when it
	/// returns none (DB4S `querySingleValueFromDb`).
	pub fn query_value(&self, sql: &str) -> Result<Value> {
		self.log.push(Source::App, sql);
		let db = self.raw()?;
		let mut stmt = db.prepare(sql)?;
		let mut rows = stmt.raw_query();
		match rows.next()? {
			Some(row) if row.as_ref().column_count() > 0 => Ok(Value::from_ref(row.get_ref(0)?, None)),
			_ => Ok(Value::Null),
		}
	}

	/// One page of what `sql` returns (DB4S `RowLoader::process`): `limit`
	/// rows from row `offset`, text decoded through `encoding` when given.
	/// `SELECT`s get `LIMIT … OFFSET …` appended; `PRAGMA`, `EXPLAIN`,
	/// `INSERT`/`UPDATE`/`DELETE`, and queries with their own `LIMIT` or a
	/// compound operator run as written and are paged here.
	pub fn fetch(
		&self,
		sql: &str,
		offset: u64,
		limit: u64,
		encoding: Option<&'static encoding_rs::Encoding>,
	) -> Result<Rows> {
		self.paged(sql, offset, limit, |stmt, skip, take| read_rows(stmt, skip, take, encoding, None))
	}

	/// [`Conn::fetch`] in two parts from one statement: `ahead` gets the
	/// first rows as soon as they are read, the result the rest (all of
	/// them when there are no more than `ahead` asks for).
	pub fn fetch_ahead(
		&self,
		sql: &str,
		offset: u64,
		limit: u64,
		encoding: Option<&'static encoding_rs::Encoding>,
		ahead: Ahead<'_>,
	) -> Result<Rows> {
		self.paged(sql, offset, limit, |stmt, skip, take| {
			read_rows(stmt, skip, take, encoding, Some(ahead))
		})
	}

	/// [`Conn::fetch`] without keeping the rows: `visit` gets each as it is
	/// read, until it breaks (a search, over a query of any length).
	pub fn fetch_each(
		&self,
		sql: &str,
		offset: u64,
		limit: u64,
		encoding: Option<&'static encoding_rs::Encoding>,
		visit: &mut dyn FnMut(Vec<Value>) -> ControlFlow<()>,
	) -> Result<()> {
		self.paged(sql, offset, limit, |stmt, skip, take| each_row(stmt, skip, take, encoding, visit))
	}

	/// Prepares the statement that reads rows `offset..offset + limit` of
	/// `sql` ([`lexer::paged`]) and hands it to `read` with the rows `read`
	/// skips and takes itself: none and all when the statement pages.
	fn paged<T>(
		&self,
		sql: &str,
		offset: u64,
		limit: u64,
		read: impl FnOnce(&mut rusqlite::Statement<'_>, u64, Option<u64>) -> Result<T>,
	) -> Result<T> {
		let _span = tracing::debug_span!("sqlite_fetch", offset, limit).entered();
		let paged_in_sql = lexer::is_select_like(sql) && !lexer::has_limit_or_compound(sql);
		let sql = lexer::paged(sql, limit, offset);
		self.log.push(Source::App, sql.as_str());
		let db = self.raw()?;
		let mut stmt = db.prepare(&sql)?;
		if paged_in_sql {
			read(&mut stmt, 0, None)
		} else {
			read(&mut stmt, offset, Some(limit))
		}
	}

	/// Runs one row-producing, read-only statement, returning at most
	/// `limit` rows. SQLite's prepared-statement classification enforces
	/// this even on writable connections; writes belong in an explicit
	/// execution operation instead. The SQL is not rewritten.
	pub fn query_readonly(&self, sql: &str, limit: u64) -> Result<Rows> {
		self.log.push(Source::App, sql);
		let mut stmt = self.raw()?.prepare(sql)?;
		if !stmt.readonly() || stmt.column_count() == 0 {
			return Err(Error::Message(stencil_i18n::tr!("database.requires_result").into_owned()));
		}
		read_rows(&mut stmt, 0, Some(limit), None, None)
	}

	/// Every row of `sql` (exports, small queries).
	pub fn fetch_all(
		&self,
		sql: &str,
		encoding: Option<&'static encoding_rs::Encoding>,
	) -> Result<Rows> {
		self.log.push(Source::App, sql);
		let db = self.raw()?;
		let mut stmt = db.prepare(sql)?;
		read_rows(&mut stmt, 0, None, encoding, None)
	}

	/// How many rows `sql` returns (DB4S `RowLoader::countRows`):
	/// `SELECT COUNT(*) FROM (sql)`, or stepping through `PRAGMA` and
	/// `EXPLAIN` results, which `COUNT` can't wrap.
	pub fn count(&self, sql: &str) -> Result<u64> {
		let _span = tracing::debug_span!("sqlite_count").entered();
		let db = self.raw()?;
		if matches!(lexer::first_keyword(sql).as_deref(), Some("PRAGMA" | "EXPLAIN")) {
			self.log.push(Source::App, sql);
			let mut stmt = db.prepare(sql)?;
			let mut rows = stmt.raw_query();
			let mut count = 0u64;
			while rows.next()?.is_some() {
				count += 1;
			}
			return Ok(count);
		}
		let count_sql = format!("SELECT COUNT(*) FROM ({}\n);", lexer::trim_trailing_semicolons(sql));
		self.log.push(Source::App, count_sql.as_str());
		let count: i64 = db.query_row(&count_sql, [], |row| row.get(0))?;
		Ok(u64::try_from(count).unwrap_or(0))
	}

	// ── savepoints ──────────────────────────────────────────────────

	/// Whether there are unsaved changes (savepoints set and not released;
	/// DB4S `getDirty`): enables Write, Revert and Undo.
	pub const fn dirty(&self) -> bool {
		!self.savepoints.is_empty()
	}

	/// The savepoints set and not released, oldest first.
	pub fn savepoints(&self) -> &[String] {
		&self.savepoints
	}

	/// Sets savepoint `name` unless it is already set (DB4S `setSavepoint`
	/// with `unique`). Read-only databases refuse.
	pub fn set_savepoint(&mut self, name: &str) -> Result<()> {
		if self.savepoints.iter().any(|s| s == name) {
			return Ok(());
		}
		self.push_savepoint(name)
	}

	/// Sets another [`UNDOPOINT`] (DB4S `setUndoSavepoint`), before a
	/// single write Undo should take back.
	pub fn set_undo_savepoint(&mut self) -> Result<()> {
		self.push_savepoint(UNDOPOINT)
	}

	/// `SAVEPOINT name`, remembered.
	fn push_savepoint(&mut self, name: &str) -> Result<()> {
		self.raw()?;
		if self.read_only {
			return Err(Error::ReadOnly);
		}
		self.exec(&format!("SAVEPOINT {};", ident::quote(name)), Source::App)?;
		self.savepoints.push(name.to_owned());
		Ok(())
	}

	/// Releases the latest savepoint `name` and every one set after it
	/// (DB4S `releaseSavepoint`); not set = already released, fine.
	pub fn release_savepoint(&mut self, name: &str) -> Result<()> {
		self.raw()?;
		let Some(at) = self.savepoints.iter().rposition(|s| s == name) else {
			return Ok(());
		};
		self.exec(&format!("RELEASE {};", ident::quote(name)), Source::App)?;
		self.savepoints.truncate(at);
		Ok(())
	}

	/// Rolls back to the latest savepoint `name` and releases it and
	/// everything after it (DB4S `revertToSavepoint`), then rereads the
	/// schema. Not set: nothing to do.
	pub fn revert_to_savepoint(&mut self, name: &str) -> Result<()> {
		if self.rollback_savepoint(name)? {
			self.reload_schema()?;
		}
		Ok(())
	}

	/// `ROLLBACK TO` + `RELEASE` without the schema reload; whether `name`
	/// was set.
	fn rollback_savepoint(&mut self, name: &str) -> Result<bool> {
		self.raw()?;
		let Some(at) = self.savepoints.iter().rposition(|s| s == name) else {
			return Ok(false);
		};
		let quoted = ident::quote(name);
		self.exec(&format!("ROLLBACK TO SAVEPOINT {quoted};"), Source::App)?;
		self.exec(&format!("RELEASE {quoted};"), Source::App)?;
		self.savepoints.truncate(at);
		Ok(true)
	}

	/// Write Changes (DB4S `releaseAllSavepoints`): releases every
	/// savepoint, then commits a transaction still open (one the user's
	/// SQL began).
	pub fn release_all(&mut self) -> Result<()> {
		while let Some(first) = self.savepoints.first().cloned() {
			self.release_savepoint(&first)?;
		}
		if !self.raw()?.is_autocommit() {
			self.exec("COMMIT;", Source::App)?;
		}
		Ok(())
	}

	/// Revert Changes (DB4S `revertAll`): rolls every savepoint back, then
	/// rereads the schema.
	pub fn revert_all(&mut self) -> Result<()> {
		let mut reverted = false;
		while let Some(first) = self.savepoints.first().cloned() {
			reverted |= self.rollback_savepoint(&first)?;
		}
		if reverted {
			self.reload_schema()?;
		}
		Ok(())
	}

	/// Undo (DB4S `revertToUndoSavepoint`): rolls back to the latest
	/// [`UNDOPOINT`], taking back only the last write.
	pub fn undo(&mut self) -> Result<()> {
		self.revert_to_savepoint(UNDOPOINT)
	}

	/// Whether [`Conn::undo`] has a write to take back.
	pub fn can_undo(&self) -> bool {
		self.savepoints.iter().any(|s| s == UNDOPOINT)
	}

	/// Forgets the savepoints once the transaction they lived in ended
	/// (the user's SQL ran `COMMIT`, `END` or `ROLLBACK`), so Write and
	/// Revert don't name savepoints SQLite no longer has.
	pub(crate) fn sync_transaction(&mut self) {
		if let Some(db) = &self.db
			&& db.is_autocommit()
		{
			self.savepoints.clear();
		}
	}

	// ── pragmas ─────────────────────────────────────────────────────

	/// A pragma's value in `schema` (DB4S `getPragma`); `NULL` when it
	/// returns nothing. `case_sensitive_like` can't be read, so it is
	/// probed: `SELECT 'x' NOT LIKE 'X'`.
	pub fn pragma(&self, schema: &str, name: &str) -> Result<Value> {
		check_pragma_name(name)?;
		if name.eq_ignore_ascii_case("case_sensitive_like") {
			return self.query_value("SELECT 'x' NOT LIKE 'X';");
		}
		self.query_value(&format!("PRAGMA {}.{name};", ident::quote(schema)))
	}

	/// Sets a pragma in `schema` (DB4S `setPragma`): commits outstanding
	/// changes first (pragmas can't be rolled back and many fail inside a
	/// transaction) except `defer_foreign_keys`, which must stay settable
	/// inside one; `page_size` and `auto_vacuum` take effect through the
	/// `VACUUM` that follows. Ask "Setting PRAGMA values will commit your
	/// current transaction" while [`Conn::dirty`].
	pub fn set_pragma(&mut self, schema: &str, name: &str, value: &str) -> Result<()> {
		check_pragma_name(name)?;
		if !name.eq_ignore_ascii_case("defer_foreign_keys") {
			self.release_all()?;
		}
		let schema = ident::quote(schema);
		self.exec(&format!("PRAGMA {schema}.{name} = {};", ident::string(value)), Source::App)?;
		if name.eq_ignore_ascii_case("page_size") || name.eq_ignore_ascii_case("auto_vacuum") {
			self.exec(&format!("VACUUM {schema};"), Source::App)?;
		}
		Ok(())
	}

	/// Compacts database `schema` (DB4S Compact Database): commits
	/// outstanding changes, then `VACUUM`.
	pub fn vacuum(&mut self, schema: &str) -> Result<()> {
		self.release_all()?;
		self.exec(&format!("VACUUM {};", ident::quote(schema)), Source::App)
	}

	// ── records ─────────────────────────────────────────────────────

	/// The table `id` from the schema, or an error naming it.
	fn table(&self, id: &ObjectId) -> Result<&Table> {
		self.schema.table(id).ok_or_else(|| {
			Error::Message(stencil_i18n::tr!(
				"database.missing_table",
				table = &id.name,
				schema = &id.schema
			))
		})
	}

	/// The columns identifying a row for editing (DB4S
	/// `primaryKeyForEditing`): the pseudo primary key when given (views),
	/// else the table's rowid columns; empty for a view without one, which
	/// can't be edited.
	pub fn primary_key_for_editing(&self, table: &ObjectId, pseudo_pk: &[String]) -> Vec<String> {
		if !pseudo_pk.is_empty() {
			return pseudo_pk.to_vec();
		}
		self
			.schema
			.table(table)
			.map_or_default(Table::rowid_columns)
	}

	/// The largest value of `field` in `table` as an integer (DB4S `max`),
	/// or the table's `sqlite_sequence` entry when `field` is its only
	/// primary-key column and the database has one; 0 when empty.
	pub fn max(&self, table: &ObjectId, field: &str) -> Result<u64> {
		let mut sql =
			format!("SELECT MAX(CAST({} AS INTEGER)) FROM {}", ident::quote(field), table.qualified());
		let has_sequence = self
			.schema
			.objects(if table.schema.is_empty() {
				"main"
			} else {
				&table.schema
			})
			.is_some_and(|o| o.tables.contains_key("sqlite_sequence"));
		if has_sequence
			&& let Some(t) = self.schema.table(table)
			&& let [pk] = t.primary_key_columns()
			&& pk.name_or_expr == field
		{
			sql = format!(
				"SELECT COALESCE(SUM(seq), ({sql})) FROM sqlite_sequence WHERE name={}",
				ident::string(&table.name)
			);
		}
		Ok(match self.query_value(&sql)? {
			Value::Integer(i) => u64::try_from(i).unwrap_or(0),
			Value::Real(f) if f >= 0.0 => u64_of(f),
			Value::Text(t) => t.trim().parse().unwrap_or(0),
			_ => 0,
		})
	}

	/// The `INSERT` that adds a blank record (DB4S `emptyInsertStmt`):
	/// a single primary-key column gets `pk_value`, else max + 1 when it is
	/// `NOT NULL`, else `NULL`; other `NOT NULL` columns without a default
	/// get `0` (integer) or `''`; columns with a default are left out so it
	/// applies, the rest get `NULL`; generated columns are never written.
	pub fn empty_insert_sql(&self, table: &ObjectId, pk_value: Option<&str>) -> Result<String> {
		let t = self.table(table)?;
		let pk = t.primary_key_columns();
		let single_pk = match pk {
			[one] if !one.is_expr => Some(one.name_or_expr.as_str()),
			_ => None,
		};
		let mut fields = Vec::new();
		let mut values = Vec::new();
		for f in &t.fields {
			if f.generated.is_some() {
				continue;
			}
			let quote_text = |v: String| if f.is_text() { format!("'{v}'") } else { v };
			if single_pk == Some(f.name.as_str()) {
				fields.push(ident::quote(&f.name));
				match pk_value {
					Some(v) => values.push(quote_text(v.to_owned())),
					None if f.is_not_null() => {
						values.push(quote_text((self.max(table, &f.name)? + 1).to_string()));
					},
					None => values.push(String::from("NULL")),
				}
			} else if f.is_not_null() && f.default_value().is_none_or(str::is_empty) {
				fields.push(ident::quote(&f.name));
				values.push(String::from(if f.is_integer() { "0" } else { "''" }));
			} else if f.default_value().is_none_or(str::is_empty) {
				fields.push(ident::quote(&f.name));
				values.push(String::from("NULL"));
			}
		}
		let target = format!("{}.{}", ident::quote(schema_of(table)), ident::quote(&t.name));
		Ok(if fields.is_empty() {
			format!("INSERT INTO {target} DEFAULT VALUES;")
		} else {
			format!("INSERT INTO {target}({}) VALUES ({});", fields.join(","), values.join(","))
		})
	}

	/// Adds a blank record to `table` (DB4S `addRecord`, after an undo
	/// point) and returns its rowid; `WITHOUT ROWID` tables get max + 1 of
	/// their last primary-key column, which is what comes back.
	pub fn add_record(&mut self, table: &ObjectId) -> Result<Value> {
		let t = self.table(table)?;
		let (sql, pk_value) = if t.without_rowid {
			let rowid = t.rowid_columns();
			let last = rowid.last().cloned().unwrap_or_default();
			let text = t.find_field(&last).is_some_and(Field::is_text);
			let next = self.max(table, &last)? + 1;
			let value = if text {
				Value::Text(next.to_string())
			} else {
				Value::Integer(i64::try_from(next).unwrap_or(i64::MAX))
			};
			(self.empty_insert_sql(table, Some(&next.to_string()))?, Some(value))
		} else {
			(self.empty_insert_sql(table, None)?, None)
		};
		self.set_undo_savepoint()?;
		self.execute(&sql, Source::App)?;
		Ok(match pk_value {
			Some(value) => value,
			None => Value::Integer(self.raw()?.last_insert_rowid()),
		})
	}

	/// The `WHERE` condition matching `rowid` through `pks`, a text rowid
	/// in the table's `encoding` (it was decoded through it).
	fn rowid_condition(
		pks: &[String],
		rowid: &Value,
		encoding: Option<&'static encoding_rs::Encoding>,
	) -> String {
		format!("{}={}", query::rowid_expr(pks), ident::literal_in(rowid, encoding))
	}

	/// Deletes the records whose rowid (the value the browse query selects
	/// first) is in `rowids` (DB4S `deleteRecords`, after an undo point);
	/// views need their pseudo primary key. `encoding` is the table's text
	/// encoding the rowids were decoded with.
	pub fn delete_records(
		&mut self,
		table: &ObjectId,
		rowids: &[Value],
		pseudo_pk: &[String],
		encoding: Option<&'static encoding_rs::Encoding>,
	) -> Result<()> {
		let pks = self.primary_key_for_editing(table, pseudo_pk);
		if pks.is_empty() {
			return Err(Error::Message(stencil_i18n::tr!("database.cannot_delete").into_owned()));
		}
		let list: Vec<String> = rowids
			.iter()
			.map(|rowid| ident::literal_in(rowid, encoding))
			.collect();
		let sql = format!(
			"DELETE FROM {} WHERE {} IN ({});",
			table.qualified(),
			query::rowid_expr(&pks),
			list.join(", ")
		);
		self.set_undo_savepoint()?;
		self.execute(&sql, Source::App)
	}

	/// Stores `value` in `column` of the record `rowid` (DB4S
	/// `setTypedData` + `updateRecord`): an undo point, the restore point,
	/// then a parameterised `UPDATE` binding the value with its own type
	/// (see [`coerce_edit`](super::coerce_edit) for typed text edits); the log
	/// shows it expanded. Text is stored in the table's `encoding` (DB4S
	/// `SqliteTableModel::encode`), which the rowid was decoded with too,
	/// so a legacy-encoded table keeps its bytes.
	pub fn update_record(
		&mut self,
		table: &ObjectId,
		column: &str,
		rowid: &Value,
		value: &Value,
		pseudo_pk: &[String],
		encoding: Option<&'static encoding_rs::Encoding>,
	) -> Result<()> {
		let pks = self.primary_key_for_editing(table, pseudo_pk);
		if pks.is_empty() {
			return Err(Error::Message(stencil_i18n::tr!("database.cannot_set_data").into_owned()));
		}
		let sql = format!(
			"UPDATE {} SET {}=? WHERE {}",
			table.qualified(),
			ident::quote(column),
			Self::rowid_condition(&pks, rowid, encoding)
		);
		self.set_undo_savepoint()?;
		self.set_savepoint(RESTOREPOINT)?;
		let db = self.raw()?;
		let mut stmt = db.prepare(&sql)?;
		stmt.raw_bind_parameter(1, value.encoded(encoding))?;
		self
			.log
			.push(Source::App, stmt.expanded_sql().unwrap_or(sql));
		stmt.raw_execute()?;
		Ok(())
	}

	/// The record `rowid` of `table` (DB4S `getRow`), every column decoded
	/// through the table's `encoding`, to show a new record's defaults;
	/// `None` when there is no such record.
	pub fn row(
		&self,
		table: &ObjectId,
		rowid: &Value,
		encoding: Option<&'static encoding_rs::Encoding>,
	) -> Result<Option<Vec<Value>>> {
		let pks = self.table(table)?.rowid_columns();
		let sql = format!(
			"SELECT * FROM {} WHERE {}",
			table.qualified(),
			Self::rowid_condition(&pks, rowid, encoding)
		);
		let rows = self.fetch_all(&sql, encoding)?;
		Ok(rows.rows.into_iter().next())
	}

	/// Duplicates the record `rowid` (DB4S `dittoRecord`), one undo point
	/// for all of it. A table gets a blank record ([`Conn::add_record`])
	/// whose columns outside the primary key (generated ones excepted) are
	/// then copied from the old record in SQL, so their bytes stay exact;
	/// the new rowid comes back. A view needs its pseudo primary key and an
	/// `INSTEAD OF INSERT` trigger: its columns outside that key are
	/// inserted from the old record, and `None` comes back since SQLite
	/// can't tell the new record's key through a view. `encoding` is the
	/// text encoding `rowid` was decoded with.
	pub fn duplicate_record(
		&mut self,
		table: &ObjectId,
		rowid: &Value,
		pseudo_pk: &[String],
		encoding: Option<&'static encoding_rs::Encoding>,
	) -> Result<Option<Value>> {
		let gone = || Error::Message(stencil_i18n::tr!("database.record_gone").into_owned());
		let Some(t) = self.schema.table(table).cloned() else {
			return self
				.duplicate_view_record(table, rowid, pseudo_pk, encoding)
				.map(|()| None);
		};
		let old = Self::rowid_condition(&t.rowid_columns(), rowid, encoding);
		let exists = format!("SELECT 1 FROM {} WHERE {old}", table.qualified());
		if self.query_value(&exists)?.is_null() {
			return Err(gone());
		}
		let new_rowid = self.add_record(table)?;
		let pk: Vec<&str> = t
			.primary_key_columns()
			.iter()
			.map(|c| c.name_or_expr.as_str())
			.collect();
		let copies: Vec<String> = t
			.fields
			.iter()
			.filter(|f| f.generated.is_none() && !pk.contains(&f.name.as_str()))
			.map(|f| {
				let column = ident::quote(&f.name);
				format!("{column}=(SELECT {column} FROM {} WHERE {old})", table.qualified())
			})
			.collect();
		if !copies.is_empty() {
			let sql = format!(
				"UPDATE {} SET {} WHERE {};",
				table.qualified(),
				copies.join(", "),
				Self::rowid_condition(&t.rowid_columns(), &new_rowid, None)
			);
			self.execute(&sql, Source::App)?;
		}
		Ok(Some(new_rowid))
	}

	/// [`Conn::duplicate_record`] for a view: `INSERT INTO view(…) SELECT
	/// … FROM view WHERE <pseudo key> = rowid`, after an undo point.
	fn duplicate_view_record(
		&mut self,
		view: &ObjectId,
		rowid: &Value,
		pseudo_pk: &[String],
		encoding: Option<&'static encoding_rs::Encoding>,
	) -> Result<()> {
		if pseudo_pk.is_empty() {
			return Err(Error::Message(stencil_i18n::tr!("database.cannot_duplicate").into_owned()));
		}
		let relation = self.schema.relation(view).ok_or_else(|| {
			Error::Message(stencil_i18n::tr!(
				"database.missing_table",
				table = &view.name,
				schema = &view.schema
			))
		})?;
		let columns: Vec<String> = relation
			.fields()
			.iter()
			.filter(|f| !pseudo_pk.contains(&f.name))
			.map(|f| ident::quote(&f.name))
			.collect();
		let old = Self::rowid_condition(pseudo_pk, rowid, encoding);
		let sql = if columns.is_empty() {
			format!("INSERT INTO {} DEFAULT VALUES;", view.qualified())
		} else {
			let list = columns.join(",");
			format!(
				"INSERT INTO {target}({list}) SELECT {list} FROM {target} WHERE {old};",
				target = view.qualified()
			)
		};
		self.set_undo_savepoint()?;
		self.execute(&sql, Source::App)
	}

	// ── structure ───────────────────────────────────────────────────

	/// Creates table `id` with `fields` (DB4S `createTable`).
	pub fn create_table(&mut self, id: &ObjectId, fields: Vec<Field>) -> Result<()> {
		let mut table = Table::new(id.name.as_str());
		table.fields = fields;
		self.execute(&table.sql(schema_of(id), Create::Plain), Source::App)
	}

	/// Adds `field` to `table` (DB4S `addColumn`).
	pub fn add_column(&mut self, table: &ObjectId, field: &Field) -> Result<()> {
		self.execute(
			&format!("ALTER TABLE {} ADD COLUMN {}", table.qualified(), field.sql_with("", " ")),
			Source::App,
		)
	}

	/// Renames table `from` in `schema` to `to` (DB4S `renameTable`),
	/// through a temporary name when only the case differs (SQLite refuses
	/// `t` → `T` directly), then rereads the schema.
	pub fn rename_table(&mut self, schema: &str, from: &str, to: &str) -> Result<()> {
		self.rename_table_quiet(schema, from, to)?;
		self.reload_schema()
	}

	/// [`Conn::rename_table`] without the schema reload (table rebuilds).
	pub(crate) fn rename_table_quiet(&mut self, schema: &str, from: &str, to: &str) -> Result<()> {
		if from == to {
			return Ok(());
		}
		if from.eq_ignore_ascii_case(to) {
			let temp = temporary_table_name(&self.schema, schema);
			self.rename_table_quiet(schema, from, &temp)?;
			return self.rename_table_quiet(schema, &temp, to);
		}
		if !self.read_only {
			self.set_savepoint(RESTOREPOINT)?;
		}
		let sql = format!(
			"ALTER TABLE {}.{} RENAME TO {}",
			ident::quote(schema),
			ident::quote(from),
			ident::quote(to)
		);
		self.exec(&sql, Source::App).map_err(|error| {
			Error::Message(stencil_i18n::tr!(
				"alter.rename_table",
				from = from,
				to = to,
				error = error.to_string()
			))
		})
	}

	/// A table name in `schema` that doesn't exist yet (table rebuilds).
	pub(crate) fn temporary_table_name(&self, schema: &str) -> String {
		temporary_table_name(&self.schema, schema)
	}

	/// Drops the object `id` of `kind` (DB4S Delete Object:
	/// `DROP <KIND> "schema"."name";`) and rereads the schema.
	pub fn drop_object(&mut self, kind: ObjectKind, id: &ObjectId) -> Result<()> {
		self.execute(&format!("DROP {} {};", kind.keyword(), id.qualified()), Source::App)
	}

	// ── extensions ──────────────────────────────────────────────────

	/// Whether SQL may call `load_extension()` (DB4S
	/// `extensions/enable_load_extension`).
	pub fn set_load_extension_enabled(&mut self, enabled: bool) -> Result<()> {
		let db = self.raw()?;
		if enabled {
			// SAFETY: enabling extension loading is what the user asked
			// for; it only lets SQL load libraries they name.
			unsafe { db.load_extension_enable()? };
		} else {
			db.load_extension_disable()?;
		}
		self.load_extension_from_sql = enabled;
		Ok(())
	}

	/// Loads the extension library at `path` through `entry_point` (SQLite
	/// derives it from the file name when `None`) (DB4S `loadExtension`);
	/// SQL's own `load_extension()` stays as the preference set it.
	pub fn load_extension(&mut self, path: &Path, entry_point: Option<&str>) -> Result<()> {
		if !path.exists() {
			return Err(Error::Message(stencil_i18n::tr!("database.file_not_found").into_owned()));
		}
		let db = self.raw()?;
		self
			.log
			.push(Source::App, format!("-- Loading extension {}", path.display()));
		// SAFETY: loading a library the user chose runs its code, which is
		// the point; SQLite's API requires the caller to vouch for it.
		let loaded = unsafe {
			db.load_extension_enable()?;
			db.load_extension(path, entry_point)
		};
		if !self.load_extension_from_sql {
			db.load_extension_disable()?;
		}
		loaded?;
		Ok(())
	}
}

impl Default for Conn {
	fn default() -> Self {
		Self::new()
	}
}

/// `id`'s schema, `main` when unset.
fn schema_of(id: &ObjectId) -> &str {
	if id.schema.is_empty() {
		"main"
	} else {
		&id.schema
	}
}

/// A non-negative float's integer part, as DB4S's `toULong` reads a
/// `MAX` that came back as a real.
#[expect(
	clippy::cast_possible_truncation,
	clippy::cast_sign_loss,
	reason = "callers pass non-negative values; saturation is the intent"
)]
const fn u64_of(f: f64) -> u64 {
	f as u64
}

/// Refuses pragma names that are not plain words (they are spliced into
/// SQL).
fn check_pragma_name(name: &str) -> Result<()> {
	if !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
		Ok(())
	} else {
		Err(Error::Message(stencil_i18n::tr!("database.invalid_pragma", name = name)))
	}
}

/// Whether the directory holding `path` is writable (DB4S opens a file
/// in a read-only directory read-only: SQLite can't create its journal).
fn dir_writable(path: &Path) -> bool {
	let dir = match path.parent() {
		Some(dir) if !dir.is_empty() => dir.to_path_buf(),
		_ => PathBuf::from("."),
	};
	std::fs::metadata(dir).is_ok_and(|m| !m.permissions().readonly())
}

/// Copies `source`'s `main` database into `target`'s through SQLite's
/// backup API, a hundred pages a step, reporting pages copied; `progress`
/// returning `false` stops it with [`Error::Interrupted`] and `target`'s
/// write transaction rolls back, leaving it as it was.
fn backup(
	source: &rusqlite::Connection,
	target: &mut rusqlite::Connection,
	progress: &mut dyn FnMut(crate::csv::Progress) -> bool,
) -> Result<()> {
	use rusqlite::backup::{Backup, StepResult};
	let backup = Backup::new(source, target)?;
	loop {
		let step = backup.step(100)?;
		let state = backup.progress();
		let total = u64::try_from(state.pagecount).unwrap_or(0);
		let done = total.saturating_sub(u64::try_from(state.remaining).unwrap_or(0));
		if !progress(crate::csv::Progress { done, total: Some(total) }) {
			tracing::debug!(done, total, "backup canceled");
			return Err(Error::Interrupted);
		}
		match step {
			StepResult::Done => {
				tracing::debug!(pages = total, "backup finished");
				return Ok(());
			},
			StepResult::More => {},
			StepResult::Busy | StepResult::Locked => {
				std::thread::sleep(std::time::Duration::from_millis(10));
			},
			_ => {},
		}
	}
}

/// Writes a new database file with a valid header (DB4S `create`: sets
/// the encoding, then creates and drops a table so the file isn't empty).
fn create_file(path: &Path, encoding: NewEncoding, log: &Log) -> Result<()> {
	let db = rusqlite::Connection::open_with_flags(
		path,
		OpenFlags::SQLITE_OPEN_READ_WRITE
			| OpenFlags::SQLITE_OPEN_CREATE
			| OpenFlags::SQLITE_OPEN_URI
			| OpenFlags::SQLITE_OPEN_NO_MUTEX,
	)?;
	if encoding != NewEncoding::Utf8 {
		let sql = format!("PRAGMA encoding = {};", ident::string(encoding.name()));
		log.push(Source::App, sql.as_str());
		db.execute_batch(&sql)?;
	}
	let sql = "CREATE TABLE notempty (id integer primary key);\nDROP TABLE notempty;";
	db.execute_batch(sql)?;
	db.close().map_err(|(_, error)| Error::from(error))
}

#[cfg(test)]
mod tests {
	use std::path::Path;

	use crate::sqlite::{
		Class, ObjectId, Value,
		conn::{
			Collations, Conn, EditColumn, NewEncoding, ObjectKind, OpenOptions, Source, Target,
			coerce_edit, default_alias,
		},
		schema::Field,
	};

	fn text(s: &str) -> Value {
		Value::Text(s.to_owned())
	}

	fn memory(sql: &str) -> Conn {
		let mut conn = Conn::new();
		conn.open(Target::Memory, &OpenOptions::default()).unwrap();
		if !sql.is_empty() {
			conn.execute_clean(sql, Source::App).unwrap();
		}
		conn
	}

	fn values(conn: &Conn, sql: &str) -> Vec<Vec<Value>> {
		conn.fetch_all(sql, None).unwrap().rows
	}

	#[test]
	fn write_revert_and_undo_follow_the_savepoints() {
		let mut conn =
			memory("CREATE TABLE t(id INTEGER PRIMARY KEY, v TEXT); INSERT INTO t VALUES (1, 'a');");
		let t = ObjectId::main("t");
		assert!(!conn.dirty());
		conn
			.update_record(&t, "v", &Value::Integer(1), &text("b"), &[], None)
			.unwrap();
		conn
			.update_record(&t, "v", &Value::Integer(1), &text("c"), &[], None)
			.unwrap();
		assert!(conn.dirty() && conn.can_undo());
		conn.undo().unwrap();
		assert_eq!(values(&conn, "SELECT v FROM t"), vec![vec![text("b")]]);
		assert!(conn.dirty());
		conn.revert_all().unwrap();
		assert!(!conn.dirty());
		assert_eq!(values(&conn, "SELECT v FROM t"), vec![vec![text("a")]]);
		conn
			.update_record(&t, "v", &Value::Integer(1), &text("d"), &[], None)
			.unwrap();
		conn.release_all().unwrap();
		assert!(!conn.dirty() && !conn.can_undo());
		conn.revert_all().unwrap();
		assert_eq!(values(&conn, "SELECT v FROM t"), vec![vec![text("d")]]);
	}

	#[test]
	fn undo_after_the_only_edit_leaves_nothing_to_write() {
		let mut conn = memory("CREATE TABLE t(v);");
		conn.add_record(&ObjectId::main("t")).unwrap();
		conn.undo().unwrap();
		assert!(!conn.dirty());
		assert!(values(&conn, "SELECT * FROM t").is_empty());
	}

	#[test]
	fn write_commits_a_transaction_the_user_began() {
		let mut conn = memory("CREATE TABLE t(v);");
		conn
			.execute_clean("BEGIN; INSERT INTO t VALUES (1);", Source::User)
			.unwrap();
		conn.release_all().unwrap();
		assert!(conn.raw().unwrap().is_autocommit());
	}

	#[test]
	fn user_commit_forgets_savepoints_sqlite_dropped() {
		let mut conn = memory("CREATE TABLE t(v);");
		conn
			.execute("INSERT INTO t VALUES (1)", Source::App)
			.unwrap();
		assert!(conn.dirty());
		conn.execute_clean("COMMIT", Source::User).unwrap();
		assert!(!conn.dirty());
		conn.release_all().unwrap();
	}

	#[test]
	fn read_only_refuses_savepoints() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("ro.db");
		let mut conn = Conn::new();
		conn
			.open(Target::Create(path.clone()), &OpenOptions::default())
			.unwrap();
		conn.execute("CREATE TABLE t(v)", Source::App).unwrap();
		conn.release_all().unwrap();
		conn
			.open(Target::File { path, read_only: true }, &OpenOptions::default())
			.unwrap();
		assert!(conn.read_only());
		assert!(matches!(conn.set_savepoint("x"), Err(crate::sqlite::Error::ReadOnly)));
		assert!(conn.add_record(&ObjectId::main("t")).is_err());
		assert!(conn.schema().table(&ObjectId::main("t")).is_some());
		assert!(conn.raw().unwrap().is_readonly("main").unwrap());
		assert!(
			conn
				.execute_clean("INSERT INTO t VALUES (1)", Source::User)
				.is_err()
		);
	}

	#[test]
	fn data_files_open_read_only_as_their_table() {
		let dir = tempfile::tempdir().unwrap();
		// Parquet goes by its first bytes, whatever the name; CSV by name.
		let parquet = dir.path().join("trips.v2.data");
		let fares: arrow_array::ArrayRef =
			std::sync::Arc::new(arrow_array::Float64Array::from(vec![12.5, 3.0, 40.25]));
		let batch = arrow_array::RecordBatch::try_from_iter([("fare", fares)]).unwrap();
		let file = std::fs::File::create(&parquet).unwrap();
		let mut writer = parquet::arrow::ArrowWriter::try_new(file, batch.schema(), None).unwrap();
		writer.write(&batch).unwrap();
		writer.close().unwrap();
		let csv = dir.path().join("trips.v3.csv");
		std::fs::write(&csv, "fare\n12.5\n3\n40.25\n").unwrap();

		for (path, table) in [(parquet, "trips.v2"), (csv, "trips.v3")] {
			let mut conn = Conn::new();
			conn
				.open(Target::file(&path), &OpenOptions::default())
				.unwrap();
			assert!(conn.read_only() && conn.data_file() && !conn.is_memory());
			assert_eq!(conn.path(), Some(path.as_path()));
			let fields = conn
				.schema()
				.table(&ObjectId::main(table))
				.expect("the file's table")
				.field_names()
				.join(",");
			assert_eq!(fields, "fare");
			// What Browse Data asks: rowid-keyed pages and a count.
			let sql = format!(r#"SELECT "_rowid_",* FROM "main"."{table}" WHERE "fare" > 10"#);
			let page = conn.fetch(&sql, 0, 50, None).unwrap();
			assert_eq!(page.rows, [[Value::Integer(0), Value::Real(12.5)], [
				Value::Integer(2),
				Value::Real(40.25)
			],]);
			assert_eq!(conn.count(&sql).unwrap(), 2);
		}
	}

	#[test]
	fn create_writes_a_header_in_the_chosen_encoding() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("new.db");
		let mut conn = Conn::new();
		let options = OpenOptions { encoding: NewEncoding::Utf16le, ..OpenOptions::default() };
		conn.open(Target::Create(path.clone()), &options).unwrap();
		assert!(std::fs::metadata(&path).unwrap().len() > 0);
		assert_eq!(conn.encoding().unwrap(), "UTF-16le");
		assert_eq!(conn.path(), Some(path.as_path()));
		assert!(!conn.is_memory() && !conn.read_only() && !conn.data_file());
		assert!(conn.schema().objects("main").unwrap().is_empty());
	}

	#[test]
	fn attach_and_detach_reload_the_schema() {
		let dir = tempfile::tempdir().unwrap();
		let other = dir.path().join("other.v1.db");
		{
			let db = rusqlite::Connection::open(&other).unwrap();
			db.execute_batch("CREATE TABLE elsewhere(x);").unwrap();
		}
		assert_eq!(default_alias(&other), "other");
		let mut conn = memory("");
		conn.attach(&other, "aux").unwrap();
		assert!(
			conn
				.schema()
				.table(&ObjectId::new("aux", "elsewhere"))
				.is_some()
		);
		assert!(
			conn
				.databases()
				.unwrap()
				.iter()
				.any(|(alias, _)| alias == "aux")
		);
		conn.detach("aux").unwrap();
		assert!(conn.schema().objects("aux").is_none());
	}

	#[test]
	fn pragmas_commit_first_except_defer_foreign_keys() {
		let mut conn = memory("CREATE TABLE t(v);");
		assert_eq!(conn.pragma("main", "foreign_keys").unwrap(), Value::Integer(1));
		assert_eq!(conn.pragma("main", "case_sensitive_like").unwrap(), Value::Integer(0));
		conn
			.execute("INSERT INTO t VALUES (1)", Source::App)
			.unwrap();
		conn.set_pragma("main", "defer_foreign_keys", "1").unwrap();
		assert!(conn.dirty());
		assert_eq!(conn.pragma("main", "defer_foreign_keys").unwrap(), Value::Integer(1));
		conn.set_pragma("main", "case_sensitive_like", "1").unwrap();
		assert!(!conn.dirty());
		assert_eq!(conn.pragma("main", "case_sensitive_like").unwrap(), Value::Integer(1));
		conn.set_pragma("main", "user_version", "7").unwrap();
		assert_eq!(conn.pragma("main", "user_version").unwrap(), Value::Integer(7));
		assert!(conn.pragma("main", "x; DROP TABLE t").is_err());
	}

	#[test]
	fn page_size_takes_effect_through_vacuum() {
		let dir = tempfile::tempdir().unwrap();
		let mut conn = Conn::new();
		conn
			.open(Target::Create(dir.path().join("p.db")), &OpenOptions::default())
			.unwrap();
		conn
			.execute("CREATE TABLE t(v); INSERT INTO t VALUES (1)", Source::App)
			.unwrap();
		conn.set_pragma("main", "page_size", "8192").unwrap();
		assert_eq!(conn.pragma("main", "page_size").unwrap(), Value::Integer(8192));
		assert!(!conn.dirty());
	}

	#[test]
	fn add_record_fills_db4s_defaults() {
		let mut conn = memory(
			"CREATE TABLE w(code TEXT PRIMARY KEY, n INTEGER NOT NULL, s TEXT NOT NULL, d TEXT \
			 DEFAULT 'x', o REAL) WITHOUT ROWID;
			 INSERT INTO w VALUES ('41', 1, 'a', 'b', 2.0);
			 CREATE TABLE r(id INTEGER PRIMARY KEY NOT NULL, g INTEGER GENERATED ALWAYS AS (id * 2));
			 INSERT INTO r(id) VALUES (9);
			 CREATE TABLE e(v DEFAULT 3);",
		);
		let rowid = conn.add_record(&ObjectId::main("w")).unwrap();
		assert_eq!(rowid, text("42"));
		assert_eq!(values(&conn, "SELECT * FROM w WHERE code = '42'"), vec![vec![
			text("42"),
			Value::Integer(0),
			text(""),
			text("x"),
			Value::Null
		]]);
		assert_eq!(conn.add_record(&ObjectId::main("r")).unwrap(), Value::Integer(10));
		assert_eq!(
			conn
				.row(&ObjectId::main("r"), &Value::Integer(10), None)
				.unwrap(),
			Some(vec![Value::Integer(10), Value::Integer(20)])
		);
		conn.add_record(&ObjectId::main("e")).unwrap();
		assert_eq!(values(&conn, "SELECT v FROM e"), vec![vec![Value::Integer(3)]]);
	}

	#[test]
	fn max_prefers_the_autoincrement_sequence() {
		let mut conn = memory(
			"CREATE TABLE a(id INTEGER PRIMARY KEY AUTOINCREMENT, v); INSERT INTO a VALUES (5, 1); \
			 DELETE FROM a;",
		);
		assert_eq!(conn.max(&ObjectId::main("a"), "id").unwrap(), 5);
		assert_eq!(conn.add_record(&ObjectId::main("a")).unwrap(), Value::Integer(6));
	}

	#[test]
	fn composite_keys_edit_and_delete_through_make_single_value() {
		let mut conn = memory(
			"CREATE TABLE k(a, b, v, PRIMARY KEY(a, b)) WITHOUT ROWID; INSERT INTO k VALUES (1, 'x', \
			 'one'), (2, 'y', 'two');",
		);
		let rowid = conn
			.query_value("SELECT sqlb_make_single_value(a, b) FROM k WHERE a = 1")
			.unwrap();
		assert_eq!(rowid, text("1:11:x"));
		let k = ObjectId::main("k");
		conn
			.update_record(&k, "v", &rowid, &Value::Blob(vec![0, 1]), &[], None)
			.unwrap();
		assert_eq!(values(&conn, "SELECT typeof(v) FROM k WHERE a = 1"), vec![vec![text("blob")]]);
		conn.delete_records(&k, &[rowid], &[], None).unwrap();
		assert_eq!(values(&conn, "SELECT a FROM k"), vec![vec![Value::Integer(2)]]);
	}

	#[test]
	fn views_edit_only_through_a_pseudo_primary_key() {
		let mut conn = memory(
			"CREATE TABLE t(id INTEGER PRIMARY KEY, v); INSERT INTO t VALUES (1, 'a'); CREATE VIEW w \
			 AS SELECT * FROM t;",
		);
		let w = ObjectId::main("w");
		assert!(conn.primary_key_for_editing(&w, &[]).is_empty());
		assert!(
			conn
				.delete_records(&w, &[Value::Integer(1)], &[], None)
				.is_err()
		);
		assert_eq!(conn.primary_key_for_editing(&ObjectId::main("t"), &[]), vec![String::from(
			"_rowid_"
		)]);
	}

	#[test]
	fn duplicate_copies_everything_but_the_key() {
		let mut conn = memory(
			"CREATE TABLE t(id INTEGER PRIMARY KEY, a, b); INSERT INTO t VALUES (1, 'x', 2.5);",
		);
		let new = conn
			.duplicate_record(&ObjectId::main("t"), &Value::Integer(1), &[], None)
			.unwrap();
		assert_eq!(new, Some(Value::Integer(2)));
		assert_eq!(values(&conn, "SELECT * FROM t WHERE id = 2"), vec![vec![
			Value::Integer(2),
			text("x"),
			Value::Real(2.5)
		]]);
	}

	#[test]
	fn duplicating_through_a_view_needs_its_key_and_a_trigger() {
		let mut conn = memory(
			"CREATE TABLE t(id INTEGER PRIMARY KEY, a); INSERT INTO t VALUES (1, 'x');
			 CREATE VIEW v AS SELECT id, a FROM t;
			 CREATE VIEW plain AS SELECT id, a FROM t;
			 CREATE TRIGGER v_insert INSTEAD OF INSERT ON v BEGIN INSERT INTO t(a) VALUES (NEW.a); END;",
		);
		let key = [String::from("id")];
		assert!(
			conn
				.duplicate_record(&ObjectId::main("v"), &Value::Integer(1), &[], None)
				.is_err()
		);
		assert!(
			conn
				.duplicate_record(&ObjectId::main("plain"), &Value::Integer(1), &key, None)
				.is_err()
		);
		let new = conn
			.duplicate_record(&ObjectId::main("v"), &Value::Integer(1), &key, None)
			.unwrap();
		assert_eq!(new, None);
		assert_eq!(values(&conn, "SELECT id, a FROM t ORDER BY id"), vec![
			vec![Value::Integer(1), text("x")],
			vec![Value::Integer(2), text("x")]
		]);
		conn.undo().unwrap();
		assert_eq!(values(&conn, "SELECT count(*) FROM t"), vec![vec![Value::Integer(1)]]);
	}

	#[test]
	fn legacy_encoded_tables_keep_their_bytes_through_edits_and_filters() {
		let latin = Some(encoding_rs::WINDOWS_1252);
		let mut conn = memory(
			"CREATE TABLE t(k TEXT PRIMARY KEY, v TEXT) WITHOUT ROWID; INSERT INTO t VALUES \
			 (CAST(X'E9' AS TEXT), CAST(X'63616665' AS TEXT));",
		);
		let t = ObjectId::main("t");
		let rows = conn.fetch_all("SELECT k, v FROM t", latin).unwrap().rows;
		assert_eq!(rows, vec![vec![text("é"), text("cafe")]]);
		conn
			.update_record(&t, "v", &rows[0][0], &text("café"), &[], latin)
			.unwrap();
		assert_eq!(values(&conn, "SELECT hex(v) FROM t"), vec![vec![text("636166E9")]]);
		let duplicate_key = text("é");
		assert!(
			conn
				.row(&t, &duplicate_key, latin)
				.unwrap()
				.is_some_and(|row| row == vec![text("é"), text("café")])
		);
		let mut query =
			crate::sqlite::query::Query::new(t.clone(), vec![String::from("k"), String::from("v")]);
		query.rowid = vec![String::from("k")];
		query.apply_settings(&crate::sqlite::project::BrowseSettings::default(), None, latin);
		query.set_filter("v", "=café", None);
		assert_eq!(conn.count(&query.select_sql(false)).unwrap(), 1);
		query.set_global_filter(&[String::from("é")], None);
		assert_eq!(conn.count(&query.select_sql(false)).unwrap(), 1);
		conn
			.delete_records(&t, &[duplicate_key], &[], latin)
			.unwrap();
		assert_eq!(values(&conn, "SELECT count(*) FROM t"), vec![vec![Value::Integer(0)]]);
	}

	#[test]
	fn save_as_copies_and_continues_on_the_new_file() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("saved.db");
		let mut conn = memory("CREATE TABLE t(v); INSERT INTO t VALUES (1), (2);");
		conn
			.execute("INSERT INTO t VALUES (3)", Source::App)
			.unwrap();
		assert!(conn.save_as(&path, &mut |_| true).is_err());
		conn.release_all().unwrap();
		let mut canceled = Conn::new();
		canceled
			.open(Target::Memory, &OpenOptions::default())
			.unwrap();
		canceled
			.execute_clean("CREATE TABLE gone(x)", Source::App)
			.unwrap();
		let other = dir.path().join("canceled.db");
		assert!(matches!(
			canceled.save_as(&other, &mut |_| false),
			Err(crate::sqlite::Error::Interrupted)
		));
		assert!(canceled.is_memory());
		let mut last = None;
		conn
			.save_as(&path, &mut |p| {
				last = Some(p);
				true
			})
			.unwrap();
		let last = last.unwrap();
		assert_eq!(Some(last.done), last.total);
		assert_eq!(conn.path(), Some(path.as_path()));
		assert!(!conn.is_memory() && !conn.read_only() && !conn.dirty());
		assert!(conn.schema().table(&ObjectId::main("t")).is_some());
		assert_eq!(conn.query_value("SELECT 'ab' REGEXP 'b'").unwrap(), Value::Integer(1));
		conn
			.execute("INSERT INTO t VALUES (4)", Source::App)
			.unwrap();
		conn.release_all().unwrap();
		let on_disk = rusqlite::Connection::open(&path).unwrap();
		let count: i64 = on_disk
			.query_row("SELECT count(*) FROM t", [], |r| r.get(0))
			.unwrap();
		assert_eq!(count, 4);
	}

	#[test]
	fn sqlite_error_log_reaches_every_live_log() {
		let first = Conn::new();
		let second = Conn::new();
		let entry = "(284) automatic index on error_log_test(a)";
		let has = |conn: &Conn| {
			conn
				.log()
				.entries(Source::Error)
				.iter()
				.any(|e| e.sql == entry)
		};
		let before = first.log().seq();
		super::error_log(284, "automatic index on error_log_test(a)");
		assert!(first.log().seq() > before);
		for conn in [&first, &second] {
			assert!(has(conn));
			assert!(conn.log().entries(Source::App).is_empty());
		}
		first.log().clear(Source::Error);
		assert!(!has(&first));
		assert!(has(&second));
	}

	#[test]
	fn pragma_saves_reach_the_file_in_any_order() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("pragmas.db");
		let mut conn = Conn::new();
		conn
			.open(Target::Create(path.clone()), &OpenOptions::default())
			.unwrap();
		conn
			.execute("CREATE TABLE t(v); INSERT INTO t VALUES (1)", Source::App)
			.unwrap();
		assert!(conn.dirty());
		for (name, value) in [
			("journal_mode", "TRUNCATE"),
			("user_version", "7"),
			("page_size", "8192"),
			("auto_vacuum", "1"),
			("journal_mode", "WAL"),
			("user_version", "8"),
		] {
			conn.set_pragma("main", name, value).unwrap();
			assert!(!conn.dirty());
			assert!(conn.raw().unwrap().is_autocommit());
			let on_disk = rusqlite::Connection::open(&path).unwrap();
			let read = |pragma: &str| -> String {
				on_disk
					.query_row(&format!("PRAGMA {pragma}"), [], |r| r.get::<_, Value>(0))
					.unwrap()
					.text()
					.to_uppercase()
			};
			let expected = value.to_uppercase();
			match name {
				"journal_mode" if value == "WAL" => assert_eq!(read(name), expected),
				"journal_mode" => {},
				_ => assert_eq!(read(name), expected, "{name} after setting it"),
			}
		}
		assert_eq!(conn.pragma("main", "user_version").unwrap(), Value::Integer(8));
		assert_eq!(values(&conn, "SELECT v FROM t"), vec![vec![Value::Integer(1)]]);
	}

	#[test]
	fn edits_are_typed_like_db4s() {
		let int_pk = EditColumn { class: Class::Integer, integer_pk: true };
		let int = EditColumn { class: Class::Integer, integer_pk: false };
		let real = EditColumn { class: Class::Real, integer_pk: false };
		let plain = EditColumn { class: Class::Text, integer_pk: false };
		assert_eq!(coerce_edit("", int_pk), Value::Integer(0));
		assert_eq!(coerce_edit("", int), text(""));
		assert_eq!(coerce_edit(" 12 ", int), Value::Integer(12));
		assert_eq!(coerce_edit("1.5", int), text("1.5"));
		assert_eq!(coerce_edit("1.5", real), Value::Real(1.5));
		assert_eq!(coerce_edit("12", plain), text("12"));
		let conn = memory("CREATE TABLE t(id INTEGER PRIMARY KEY, n NUMERIC, b BLOB, x);");
		let table = conn.schema().table(&ObjectId::main("t")).unwrap();
		let column = |name: &str| EditColumn::of(table, table.find_field(name).unwrap());
		assert_eq!(column("id"), int_pk);
		assert_eq!(column("n").class, Class::Real);
		assert_eq!(column("b").class, Class::Blob);
		assert_eq!(column("x").class, Class::Blob);
	}

	#[test]
	fn structure_changes_reload_the_schema() {
		let mut conn = memory("");
		conn
			.create_table(&ObjectId::main("t"), vec![Field::new("a", "INTEGER")])
			.unwrap();
		conn
			.add_column(&ObjectId::main("t"), &Field::new("b", "TEXT"))
			.unwrap();
		assert_eq!(
			conn
				.schema()
				.table(&ObjectId::main("t"))
				.unwrap()
				.field_names(),
			vec!["a", "b"]
		);
		conn.rename_table("main", "t", "T").unwrap();
		assert_eq!(conn.schema().table(&ObjectId::main("T")).unwrap().name, "T");
		conn
			.drop_object(ObjectKind::Table, &ObjectId::main("T"))
			.unwrap();
		assert!(conn.schema().table(&ObjectId::main("T")).is_none());
		assert!(conn.dirty());
	}

	#[test]
	fn views_and_virtual_tables_get_columns_from_table_info() {
		let conn =
			memory("CREATE TABLE t(a INTEGER, b TEXT); CREATE VIEW v AS SELECT a AS x, b FROM t;");
		let view = conn.schema().view(&ObjectId::main("v")).unwrap();
		let names: Vec<&str> = view.fields.iter().map(|f| f.name.as_str()).collect();
		assert_eq!(names, vec!["x", "b"]);
	}

	#[test]
	fn regexp_and_collations_are_registered() {
		let mut conn = Conn::new();
		let options = OpenOptions { collations: Collations::Fallback, ..OpenOptions::default() };
		conn.open(Target::Memory, &options).unwrap();
		conn
			.execute_clean(
				"CREATE TABLE t(a TEXT COLLATE mystery); INSERT INTO t VALUES ('bb'), ('a');",
				Source::App,
			)
			.unwrap();
		assert_eq!(conn.query_value("SELECT 'Grüße' REGEXP '^\\w+$'").unwrap(), Value::Integer(1));
		assert!(conn.query_value("SELECT 'x' REGEXP '('").is_err());
		let not_containing = "REGEXP '^((?!b).)*$'";
		assert_eq!(
			conn
				.query_value(&format!("SELECT 'abc' {not_containing}"))
				.unwrap(),
			Value::Integer(0)
		);
		assert_eq!(
			conn
				.query_value(&format!("SELECT 'acd' {not_containing}"))
				.unwrap(),
			Value::Integer(1)
		);
		assert_eq!(conn.query_value("SELECT 'abab' REGEXP '(ab)\\1'").unwrap(), Value::Integer(1));
		assert_eq!(conn.auto_collations(), vec![String::from("mystery")]);
		assert_eq!(values(&conn, "SELECT a FROM t ORDER BY a"), vec![vec![text("a")], vec![text(
			"bb"
		)]]);
		assert_eq!(
			conn
				.query_value("SELECT 'a' < 'B' COLLATE UTF16CI")
				.unwrap(),
			Value::Integer(1)
		);
		let ad_hoc = conn.query_value("SELECT 'a' = 'b' COLLATE other");
		assert!(ad_hoc.is_ok());
		assert!(conn.auto_collations().contains(&String::from("other")));
	}

	#[test]
	fn unknown_collations_wait_for_consent() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("collate.db");
		{
			let db = rusqlite::Connection::open(&path).unwrap();
			db.create_collation("mystery", |a: &str, b: &str| a.cmp(b))
				.unwrap();
			db.execute_batch(
				"CREATE TABLE t(a TEXT COLLATE mystery); INSERT INTO t VALUES ('bb'), ('a');",
			)
			.unwrap();
		}
		let mut conn = Conn::new();
		let options = OpenOptions { regex: false, ..OpenOptions::default() };
		conn.open(Target::file(&path), &options).unwrap();
		assert_eq!(conn.pending_collations(), vec![String::from("mystery")]);
		assert!(conn.auto_collations().is_empty());
		let sorted = "SELECT a FROM t ORDER BY a";
		assert!(matches!(
			conn.fetch_all(sorted, None),
			Err(crate::sqlite::Error::CollationNeeded(name)) if name == "mystery"
		));
		conn.allow_collation("mystery").unwrap();
		assert!(conn.pending_collations().is_empty());
		assert_eq!(conn.auto_collations(), vec![String::from("mystery")]);
		assert_eq!(values(&conn, sorted), vec![vec![text("a")], vec![text("bb")]]);
		let ad_hoc = "SELECT 'a' = 'b' COLLATE other";
		assert!(matches!(
			conn.query_value(ad_hoc),
			Err(crate::sqlite::Error::CollationNeeded(name)) if name == "other"
		));
		assert_eq!(conn.pending_collations(), vec![String::from("other")]);
		conn.set_collation_policy(Collations::Fallback).unwrap();
		assert!(conn.pending_collations().is_empty());
		assert!(conn.query_value(ad_hoc).is_ok());
		assert!(conn.query_value("SELECT 'a' = 'b' COLLATE third").is_ok());
		assert!(conn.query_value("SELECT 'a' REGEXP 'a'").is_err());
		assert_eq!(super::needed_collation("no such collation sequence: x y"), Some("x y"));
		assert_eq!(super::needed_collation("no such table: x"), None);
	}

	#[test]
	fn startup_sql_runs_on_open_and_failures_are_reported() {
		let mut conn = Conn::new();
		let options = OpenOptions {
			startup_sql: String::from("CREATE TEMP TABLE hello(x);"),
			extensions: vec![Path::new("/nonexistent/ext.so").to_path_buf()],
			..OpenOptions::default()
		};
		let report = conn.open(Target::Memory, &options).unwrap();
		assert_eq!(report.extension_errors.len(), 1);
		assert_eq!(report.startup_sql_error, None);
		assert!(
			conn
				.schema()
				.table(&ObjectId::new("temp", "hello"))
				.is_some()
		);
		let bad =
			OpenOptions { startup_sql: String::from("CREATE nonsense;"), ..OpenOptions::default() };
		assert!(
			conn
				.open(Target::Memory, &bad)
				.unwrap()
				.startup_sql_error
				.is_some()
		);
	}

	#[test]
	fn readonly_query_caps_rows_and_refuses_writes_on_writable_connections() {
		let conn = memory("CREATE TABLE t(v); INSERT INTO t VALUES (1), (2), (3);");
		let rows = conn
			.query_readonly("SELECT v FROM t ORDER BY v", 2)
			.unwrap();
		assert_eq!(rows.columns, vec!["v"]);
		assert_eq!(rows.rows, vec![vec![Value::Integer(1)], vec![Value::Integer(2)]]);
		let empty = conn.query_readonly("SELECT v FROM t", 0).unwrap();
		assert_eq!(empty.columns, vec!["v"]);
		assert!(empty.rows.is_empty());
		assert!(
			conn
				.query_readonly("INSERT INTO t VALUES (4) RETURNING v", 1)
				.is_err()
		);
		assert!(conn.query_readonly("DELETE FROM t", 1).is_err());
		assert!(conn.query_readonly("PRAGMA user_version = 1", 1).is_err());
		assert!(
			conn
				.query_readonly("CREATE TEMP TABLE hidden(v)", 1)
				.is_err()
		);
		assert_eq!(conn.query_value("SELECT count(*) FROM t").unwrap(), Value::Integer(3));
	}

	#[test]
	fn fetch_pages_and_count_counts() {
		let conn = memory(
			"CREATE TABLE t(v); WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM c WHERE \
			 i < 10) INSERT INTO t SELECT i FROM c;",
		);
		let page = conn
			.fetch("SELECT v FROM t ORDER BY v;", 3, 2, None)
			.unwrap();
		assert_eq!(page.columns, vec!["v"]);
		assert_eq!(page.rows, vec![vec![Value::Integer(4)], vec![Value::Integer(5)]]);
		let limited = conn
			.fetch("SELECT v FROM t ORDER BY v LIMIT 5", 3, 10, None)
			.unwrap();
		assert_eq!(limited.rows.len(), 2);
		let pragma = conn.fetch("PRAGMA table_info(t)", 0, 10, None).unwrap();
		assert_eq!(pragma.rows.len(), 1);
		assert_eq!(conn.count("SELECT v FROM t WHERE v > 4 -- tail").unwrap(), 6);
		assert_eq!(conn.count("PRAGMA table_info(t)").unwrap(), 1);
		let typed = conn.fetch("SELECT v FROM t", 0, 1, None).unwrap();
		assert_eq!(typed.decltypes, vec![None]);
	}

	#[test]
	fn interrupting_a_query_reports_interrupted() {
		use std::sync::{
			Arc,
			atomic::{AtomicBool, Ordering},
		};
		let conn = memory("");
		let handle = conn.interrupt_handle().unwrap();
		let stopped = Arc::new(AtomicBool::new(false));
		// An interrupt before the statement starts is lost: repeat until it
		// stops.
		let stopper = stencil_thread::Builder::new("interrupt", stencil_thread::Qos::User)
			.spawn({
				let stopped = Arc::clone(&stopped);
				move || {
					while !stopped.load(Ordering::Acquire) {
						handle.interrupt();
						std::thread::sleep(std::time::Duration::from_millis(10));
					}
				}
			})
			.unwrap();
		let result = conn
			.count("WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM c) SELECT i FROM c");
		stopped.store(true, Ordering::Release);
		stopper.join().unwrap();
		assert!(matches!(result, Err(crate::sqlite::Error::Interrupted)));
	}
}
