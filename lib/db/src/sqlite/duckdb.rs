//! DuckDB backend for Tern's database block (Route B dual-engine mode).
//!
//! Routes `.duckdb`/`.ddb` files, new in-memory databases, and analytical data
//! files (`.parquet`, `.csv`, `.tsv`, `.jsonl`, `.ndjson`) to DuckDB while
//! keeping SQLite (`rusqlite`) intact for `.sqlite`/`.db` files and DB4S
//! projects.
//!
//! Environment toggles:
//! - `TERN_DB_ENGINE=sqlite`: force SQLite for all files.
//! - `TERN_DUCKDB_READ_WRITE=1`: open existing `.duckdb`/`.ddb` files in
//!   read-write mode (default is read-only to avoid blocking external readers
//!   and writers; falls back to read-only if locked).

use std::{
	collections::BTreeMap,
	fs::File,
	io::Read as _,
	ops::Range,
	path::Path,
	sync::atomic::{AtomicBool, AtomicU64, Ordering},
	time::Instant,
};

use duckdb::{
	AccessMode, Config, Connection,
	types::{TimeUnit, ValueRef},
};
mod cell;
mod csv_import;
mod save;
mod snapshot;
mod sql;

use crate::sqlite::{
	Value,
	conn::{Log, OpenOptions, Rows, Source, Target},
	engine::Generations,
	export::DataFormat,
	ident, import,
	lexer::{self, StatementKind},
	ops::{
		CsvReply, Dest, Event, Failed, Given, Landed, Op, Opened, Page, PageCaps, Paused, Reply,
		Status,
	},
	project::{Attached, Pragmas},
	run::{Outcome, Statement, Step},
	schema::{Field, Objects, Schema, Table, View},
};

/// SQLite file magic header (`"SQLite format 3\0"`).
const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\0";

/// DuckDB file magic header (`"DUCK"` at byte offset 8..12).
const DUCKDB_MAGIC: &[u8; 4] = b"DUCK";

/// Returns whether `target` should be opened with DuckDB instead of SQLite.
pub fn should_use_duckdb(target: &Target) -> bool {
	if let Ok(mode) = std::env::var("TERN_DB_ENGINE") {
		if mode.eq_ignore_ascii_case("sqlite") {
			return false;
		}
	}
	match target {
		Target::Memory => true,
		Target::Create(path) => !is_sqlite_extension(path),
		Target::File { path, .. } => {
			// Recognized headers take precedence over misleading filename
			// extensions, and are sniffed only once on the database worker.
			match sniff_database(path) {
				Some(duckdb) => duckdb,
				None => {
					is_duckdb_extension(path)
						|| (!is_sqlite_extension(path) && is_duckdb_data_file(path))
				},
			}
		},
	}
}

/// Whether existing `.duckdb`/`.ddb` files should open read-write by default.
///
/// Defaults to `false` (read-only) so Tern does not grab an exclusive write
/// lock that blocks other DuckDB processes.
fn allow_duckdb_write() -> bool {
	std::env::var("TERN_DUCKDB_READ_WRITE")
		.ok()
		.is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

/// `.duckdb` or `.ddb` extension.
fn is_duckdb_extension(path: &Path) -> bool {
	path
		.extension()
		.and_then(|e| e.to_str())
		.is_some_and(|e| e.eq_ignore_ascii_case("duckdb") || e.eq_ignore_ascii_case("ddb"))
}

/// Explicit SQLite database extensions.
fn is_sqlite_extension(path: &Path) -> bool {
	path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
		matches!(
			e.to_ascii_lowercase().as_str(),
			"sqlite" | "sqlite3" | "db" | "db3" | "s3db" | "itdb" | "sqbpro"
		)
	})
}

/// Analytical data files handled natively by DuckDB.
fn is_duckdb_data_file(path: &Path) -> bool {
	path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
		matches!(e.to_ascii_lowercase().as_str(), "parquet" | "csv" | "tsv" | "jsonl" | "ndjson")
	})
}

/// Identifies a database with one header read. Unknown or unreachable
/// paths fall back to extension routing and normal open errors.
fn sniff_database(path: &Path) -> Option<bool> {
	let mut file = File::open(path).ok()?;
	let mut buf = [0_u8; 16];
	file.read_exact(&mut buf).ok()?;
	if &buf == SQLITE_MAGIC {
		Some(false)
	} else if &buf[8..12] == DUCKDB_MAGIC {
		Some(true)
	} else {
		None
	}
}

/// Escapes single quotes for SQL string literals.
fn sql_string(text: &str) -> String {
	format!("'{}'", text.replace('\'', "''"))
}

/// Converts days since 1970-01-01 to `(year, month, day)` (Howard Hinnant).
const fn civil_from_days(days: i64) -> (i64, u32, u32) {
	let z = days + 719_468;
	let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
	let doe = (z - era * 146_097) as u64;
	let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
	let y = yoe as i64 + era * 400;
	let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
	let mp = (5 * doy + 2) / 153;
	let d = doy - (153 * mp + 2) / 5 + 1;
	let m = if mp < 10 { mp + 3 } else { mp - 9 };
	let year = y + if m <= 2 { 1 } else { 0 };
	(year, m as u32, d as u32)
}

/// Formats days since Unix epoch as `YYYY-MM-DD`.
fn format_date(days: i64) -> String {
	// DuckDB reserves ±INT32_MAX (not INT32_MIN) as unbounded date sentinels.
	if days == i64::from(i32::MAX) {
		return "infinity".into();
	}
	if days == -i64::from(i32::MAX) {
		return "-infinity".into();
	}
	let (y, m, d) = civil_from_days(days);
	format!("{y:04}-{m:02}-{d:02}")
}

/// Splits a DuckDB [`TimeUnit`] value into `(whole_seconds, subsec_nanos)`.
const fn split_time_unit(unit: TimeUnit, value: i64) -> (i64, u32) {
	let scale: i64 = match unit {
		TimeUnit::Second => 1,
		TimeUnit::Millisecond => 1_000,
		TimeUnit::Microsecond => 1_000_000,
		TimeUnit::Nanosecond => 1_000_000_000,
	};
	let secs = value.div_euclid(scale);
	let rem = value.rem_euclid(scale);
	let nanos = match unit {
		TimeUnit::Second => 0,
		TimeUnit::Millisecond => (rem * 1_000_000) as u32,
		TimeUnit::Microsecond => (rem * 1_000) as u32,
		TimeUnit::Nanosecond => rem as u32,
	};
	(secs, nanos)
}

/// Formats fractional nanoseconds cleanly (omits trailing zeros).
fn format_subsec(nanos: u32) -> String {
	if nanos == 0 {
		return String::new();
	}
	let full = format!("{nanos:09}");
	format!(".{}", full.trim_end_matches('0'))
}

/// Formats a DuckDB `TIME` value as `HH:MM:SS[.fff]`.
fn format_time(unit: TimeUnit, value: i64) -> String {
	let (secs, nanos) = split_time_unit(unit, value);
	if secs == 86_400 && nanos == 0 {
		// DuckDB distinguishes the end of a day from its beginning.
		return "24:00:00".into();
	}
	let day_secs = secs.rem_euclid(86_400);
	let h = day_secs / 3600;
	let m = (day_secs % 3600) / 60;
	let s = day_secs % 60;
	format!("{h:02}:{m:02}:{s:02}{}", format_subsec(nanos))
}

/// Formats a DuckDB `TIMESTAMP` value as `YYYY-MM-DD HH:MM:SS[.fff]`.
fn format_timestamp(unit: TimeUnit, value: i64) -> String {
	// The same sentinels apply in seconds, milliseconds, microseconds and
	// nanoseconds.
	if value == i64::MAX {
		return "infinity".into();
	}
	if value == -i64::MAX {
		return "-infinity".into();
	}
	let (secs, nanos) = split_time_unit(unit, value);
	let days = secs.div_euclid(86_400);
	let day_secs = secs.rem_euclid(86_400);
	let (y, mo, d) = civil_from_days(days);
	let h = day_secs / 3600;
	let mi = (day_secs % 3600) / 60;
	let s = day_secs % 60;
	format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}{}", format_subsec(nanos))
}

/// Formats a DuckDB `INTERVAL` value.
fn format_interval(months: i32, days: i32, nanos: i64) -> String {
	let mut parts = Vec::new();
	if months != 0 {
		parts.push(format!("{months}m"));
	}
	if days != 0 {
		parts.push(format!("{days}d"));
	}
	if nanos != 0 || parts.is_empty() {
		let sign = if nanos < 0 { "-" } else { "" };
		let abs = nanos.unsigned_abs();
		let total_secs = abs / 1_000_000_000;
		let rem_nanos = (abs % 1_000_000_000) as u32;
		let h = total_secs / 3600;
		let m = (total_secs % 3600) / 60;
		let s = total_secs % 60;
		parts.push(format!("{sign}{h:02}:{m:02}:{s:02}{}", format_subsec(rem_nanos)));
	}
	parts.join(" ")
}

/// Converts a DuckDB [`ValueRef`] into Tern's [`Value`].
fn value_from_duck(value: ValueRef<'_>) -> Value {
	match value {
		ValueRef::Null => Value::Null,
		ValueRef::Boolean(b) => Value::Integer(i64::from(b)),
		ValueRef::TinyInt(i) => Value::Integer(i64::from(i)),
		ValueRef::SmallInt(i) => Value::Integer(i64::from(i)),
		ValueRef::Int(i) => Value::Integer(i64::from(i)),
		ValueRef::BigInt(i) => Value::Integer(i),
		ValueRef::UTinyInt(u) => Value::Integer(i64::from(u)),
		ValueRef::USmallInt(u) => Value::Integer(i64::from(u)),
		ValueRef::UInt(u) => Value::Integer(i64::from(u)),
		ValueRef::UBigInt(u) => {
			i64::try_from(u).map_or_else(|_| Value::Text(u.to_string()), Value::Integer)
		},
		ValueRef::HugeInt(i) => {
			i64::try_from(i).map_or_else(|_| Value::Text(i.to_string()), Value::Integer)
		},
		ValueRef::UHugeInt(u) => {
			i64::try_from(u).map_or_else(|_| Value::Text(u.to_string()), Value::Integer)
		},
		ValueRef::Float(f) => Value::Real(f64::from(f)),
		ValueRef::Double(f) => Value::Real(f),
		ValueRef::Decimal(d) => Value::Text(d.to_string()),
		ValueRef::Date32(days) => Value::Text(format_date(i64::from(days))),
		ValueRef::Time64(unit, v) => Value::Text(format_time(unit, v)),
		ValueRef::Timestamp(unit, v) => Value::Text(format_timestamp(unit, v)),
		ValueRef::Interval { months, days, nanos } => {
			Value::Text(format_interval(months, days, nanos))
		},
		ValueRef::Text(bytes) => Value::Text(String::from_utf8_lossy(bytes).into_owned()),
		ValueRef::Blob(bytes) | ValueRef::Geometry(bytes) => Value::Blob(bytes.to_vec()),
		other @ (ValueRef::List(..)
		| ValueRef::Array(..)
		| ValueRef::Struct(..)
		| ValueRef::Map(..)
		| ValueRef::Union(..)
		| ValueRef::Enum(..)) => cell::Cell::capture(other).grid(),
		other => Value::Text(format!("{other:?}")),
	}
}

/// How an Execute SQL statement should be run in DuckDB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExecMode {
	/// Pageable query that can safely be wrapped in `SELECT COUNT(*) FROM (...)`
	/// and `LIMIT ... OFFSET ...`.
	Pageable,
	/// Row-returning utility query (`SHOW`, `DESCRIBE`, `SUMMARIZE`, `EXPLAIN`,
	/// `CALL`) executed directly and returned as [`Outcome::Returned`].
	DirectRows,
	/// Statement with no result grid (`USE`, `CREATE`, `ATTACH`, `COPY`, `SET`,
	/// `INSERT`, `UPDATE`, `DELETE`, `PRAGMA`, etc.).
	Execute,
}

/// Classifies a DuckDB SQL statement by its leading keyword.
fn classify_sql(sql: &str) -> ExecMode {
	let Some(first) = lexer::first_keyword(sql) else {
		return ExecMode::Execute;
	};
	match first.to_ascii_uppercase().as_str() {
		"SELECT" | "WITH" | "VALUES" | "FROM" | "TABLE" | "PIVOT" | "UNPIVOT" => ExecMode::Pageable,
		"SHOW" | "DESCRIBE" | "DESC" | "SUMMARIZE" | "EXPLAIN" | "CALL" => ExecMode::DirectRows,
		"INSERT" | "UPDATE" | "DELETE" | "MERGE"
			if lexer::tokens(sql)
				.iter()
				.any(|t| t.is_word(sql, "RETURNING")) =>
		{
			ExecMode::DirectRows
		},
		_ => ExecMode::Execute,
	}
}

/// Whether `sql` changes the active catalog/schema and should refresh the tree.
fn changes_structure(sql: &str, kind: StatementKind) -> bool {
	if matches!(
		kind,
		StatementKind::Create
			| StatementKind::Alter
			| StatementKind::Drop
			| StatementKind::Attach
			| StatementKind::Detach
	) {
		return true;
	}
	matches!(
		lexer::first_keyword(sql).as_deref(),
		Some("USE" | "ROLLBACK" | "ABORT" | "COMMIT" | "END")
	)
}

/// One queued statement in an Execute SQL run.
struct PendingStmt {
	range: Range<usize>,
	line:  usize,
	sql:   String,
	kind:  StatementKind,
}

/// Active DuckDB session handled inside [`crate::sqlite::worker::Db`].
static NEXT_SNAPSHOT: AtomicU64 = AtomicU64::new(1);

pub struct DuckSession {
	conn:              Connection,
	home_catalog:      String,
	transaction:       bool,
	attached:          Vec<Attached>,
	read_only:         bool,
	memory:            bool,
	data_file:         bool,
	schema:            Schema,
	log:               Log,
	run_queue:         Vec<PendingStmt>,
	run_index:         usize,
	structure_changed: bool,
	snapshots:         BTreeMap<u64, snapshot::Snapshot>,
}

impl DuckSession {
	/// Opens `target` in DuckDB and reads its initial schema.
	pub fn open(target: Target, options: &OpenOptions, log: Log) -> Result<(Self, Opened), String> {
		let mut read_only = false;
		let mut memory = false;
		let mut data_file = false;
		let mut view_sql: Option<String> = None;
		let mut warnings = Vec::new();

		let conn = match target {
			Target::Memory => {
				memory = true;
				Connection::open_in_memory().map_err(|e| e.to_string())?
			},
			Target::Create(path) => Connection::open(&path).map_err(|e| e.to_string())?,
			Target::File { path, read_only: ro } => {
				if is_duckdb_data_file(&path) && sniff_database(&path) != Some(true) {
					read_only = true;
					memory = true;
					data_file = true;
					let table_name = path
						.file_stem()
						.and_then(|s| s.to_str())
						.filter(|s| !s.is_empty())
						.unwrap_or("data");
					let ext = path
						.extension()
						.and_then(|e| e.to_str())
						.unwrap_or_default()
						.to_ascii_lowercase();
					let reader = match ext.as_str() {
						"parquet" => "read_parquet",
						"jsonl" | "ndjson" => "read_json_auto",
						_ => "read_csv_auto",
					};
					let path_lit = sql_string(&path.to_string_lossy());
					view_sql = Some(format!(
						"CREATE VIEW {} AS SELECT * FROM {reader}({path_lit})",
						ident::quote_double(table_name)
					));
					Connection::open_in_memory().map_err(|e| e.to_string())?
				} else {
					let want_ro = ro || !allow_duckdb_write();
					if want_ro {
						read_only = true;
						let cfg = Config::default()
							.access_mode(AccessMode::ReadOnly)
							.map_err(|e| e.to_string())?;
						Connection::open_with_flags(&path, cfg).map_err(|e| e.to_string())?
					} else {
						match Connection::open(&path) {
							Ok(c) => c,
							Err(rw_err) => {
								let cfg = Config::default()
									.access_mode(AccessMode::ReadOnly)
									.map_err(|e| e.to_string())?;
								match Connection::open_with_flags(&path, cfg) {
									Ok(c) => {
										read_only = true;
										warnings.push(format!(
											"Opened read-only because write lock was unavailable: {rw_err}"
										));
										c
									},
									Err(_) => return Err(rw_err.to_string()),
								}
							},
						}
					}
				}
			},
		};

		let home_catalog: String = conn
			.query_row("SELECT current_database()", [], |r| r.get(0))
			.map_err(|e| e.to_string())?;
		if let Some(sql) = view_sql {
			log.push(Source::App, &sql);
			conn.execute(&sql, []).map_err(|e| e.to_string())?;
		}

		if !read_only && !memory {
			warnings.push(String::from(
				"DuckDB SQL writes auto-commit unless explicitly transacted; GUI undo/editing is \
				 disabled.",
			));
		}
		let mut session = Self {
			transaction: false,
			attached: Vec::new(),
			conn,
			home_catalog,
			read_only,
			memory,
			data_file,
			schema: Schema::new(),
			log,
			run_queue: Vec::new(),
			run_index: 0,
			structure_changed: false,
			snapshots: BTreeMap::new(),
		};
		if !read_only && !options.startup_sql.trim().is_empty() {
			let startup = &options.startup_sql;
			session.log.push(Source::App, startup);
			let result = sql::split(startup).and_then(|ranges| {
				for range in ranges {
					session.execute(&startup[range])?;
				}
				Ok(())
			});
			if let Err(err) = result {
				warnings.push(format!("Startup SQL failed: {err}"));
			}
		}
		session.reload_schema()?;
		let opened = Opened {
			status: session.status(),
			schema: session.schema.clone(),
			warnings,
			project: None,
			loading: false,
		};
		Ok((session, opened))
	}

	/// Interrupt handle detached from the worker-owned connection.
	pub fn interrupt_handle(&self) -> std::sync::Arc<duckdb::InterruptHandle> {
		self.conn.interrupt_handle()
	}

	/// Match the UI's requested page size to the engine's actual cap.
	pub fn page_chunk(&self) -> usize {
		if self.data_file { 2_000 } else { 10_000 }
	}

	/// Current connection status reported to Tern's UI.
	pub fn status(&self) -> Status {
		Status {
			dirty:      self.transaction,
			can_undo:   false,
			read_only:  self.read_only,
			memory:     self.memory,
			data_file:  self.data_file,
			encoding:   String::from("UTF-8 (DuckDB)"),
			pragmas:    Pragmas::default(),
			attached:   self.attached.clone(),
			collations: Vec::new(),
		}
	}

	// The pinned duckdb-rs is_autocommit() always returns true. Change state
	// only after a complete transaction statement has succeeded.
	fn execute(&mut self, sql: &str) -> Result<usize, String> {
		let changed = self.conn.execute(sql, []).map_err(|e| e.to_string())?;
		match lexer::first_keyword(sql).as_deref() {
			Some("BEGIN" | "START") => self.transaction = true,
			Some("COMMIT" | "END" | "ROLLBACK" | "ABORT") => self.transaction = false,
			_ => {},
		}
		Ok(changed)
	}

	fn finish_transaction(&mut self, commit: bool) -> Landed {
		if !self.transaction {
			return self.land(Err(String::from("No open DuckDB transaction")), false);
		}
		let sql = if commit { "COMMIT" } else { "ROLLBACK" };
		self.log.push(Source::App, sql);
		let result = self.execute(sql).map(|_| String::new());
		self.land(result, true)
	}

	/// Reads catalog metadata without flattening distinct DuckDB namespaces.
	fn reload_schema(&mut self) -> Result<(), String> {
		let mut schemata: BTreeMap<String, Objects> = BTreeMap::new();
		let mut duck_namespaces: BTreeMap<String, ident::DuckNamespace> = BTreeMap::new();
		let namespace_key = |catalog: &str, schema: &str| {
			if catalog == self.home_catalog && schema == "main" {
				String::from("main")
			} else {
				format!("{}.{}", ident::quote_double(catalog), ident::quote_double(schema))
			}
		};
		let mut cols: BTreeMap<(String, String, String), Vec<Field>> = BTreeMap::new();
		{
			let mut stmt = self
				.conn
				.prepare(
					"SELECT database_name, schema_name, table_name, column_name, data_type FROM \
					 duckdb_columns() WHERE NOT internal ORDER BY database_name, schema_name, \
					 table_name, column_index",
				)
				.map_err(|e| e.to_string())?;
			let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
			while let Some(row) = rows.next().map_err(|e| e.to_string())? {
				let catalog: String = row.get(0).map_err(|e| e.to_string())?;
				let schema: String = row.get(1).map_err(|e| e.to_string())?;
				let name: String = row.get(2).map_err(|e| e.to_string())?;
				let col: String = row.get(3).map_err(|e| e.to_string())?;
				let ty: String = row.get(4).map_err(|e| e.to_string())?;
				cols
					.entry((catalog, schema, name))
					.or_default()
					.push(Field::new(col, ty));
			}
		}
		for (is_view, metadata_sql) in [
			(
				false,
				"SELECT database_name, schema_name, table_name, COALESCE(sql, '') FROM \
				 duckdb_tables() WHERE NOT internal ORDER BY database_name, schema_name, table_name",
			),
			(
				true,
				"SELECT database_name, schema_name, view_name, COALESCE(sql, '') FROM duckdb_views() \
				 WHERE NOT internal ORDER BY database_name, schema_name, view_name",
			),
		] {
			let mut stmt = self.conn.prepare(metadata_sql).map_err(|e| e.to_string())?;
			let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
			while let Some(row) = rows.next().map_err(|e| e.to_string())? {
				let catalog: String = row.get(0).map_err(|e| e.to_string())?;
				let schema: String = row.get(1).map_err(|e| e.to_string())?;
				let name: String = row.get(2).map_err(|e| e.to_string())?;
				let original_sql: String = row.get(3).map_err(|e| e.to_string())?;
				let key = namespace_key(&catalog, &schema);
				let fields = cols
					.remove(&(catalog.clone(), schema.clone(), name.clone()))
					.unwrap_or_default();
				duck_namespaces.insert(key.clone(), ident::DuckNamespace { catalog, schema });
				let objects = schemata.entry(key).or_default();
				if is_view {
					objects
						.views
						.insert(name.clone(), View { name, fields, original_sql });
				} else {
					objects.tables.insert(name.clone(), Table {
						name,
						fields,
						without_rowid: true,
						original_sql,
						fully_parsed: false,
						..Table::default()
					});
				}
			}
		}
		if schemata.is_empty() {
			schemata.insert(String::from("main"), Objects::default());
			duck_namespaces.insert(String::from("main"), ident::DuckNamespace {
				catalog: self.home_catalog.clone(),
				schema:  String::from("main"),
			});
		}
		let mut stmt = self
			.conn
			.prepare(
				"SELECT database_name, coalesce(path, '') FROM duckdb_databases()
			 WHERE NOT internal AND database_name <> ? ORDER BY database_name",
			)
			.map_err(|e| e.to_string())?;
		let attachments = stmt
			.query_map([&self.home_catalog], |row| {
				Ok(Attached { schema: row.get(0)?, path: row.get::<_, String>(1)?.into() })
			})
			.map_err(|e| e.to_string())?;
		self.attached = attachments
			.collect::<Result<Vec<_>, _>>()
			.map_err(|e| e.to_string())?;
		self.schema = Schema { schemata, duck_namespaces };
		Ok(())
	}

	/// Executes `sql` and returns up to `limit` rows.
	fn query_rows(&self, sql: &str, limit: Option<u64>) -> Result<Rows, String> {
		let mut stmt = self.conn.prepare(sql).map_err(|e| e.to_string())?;
		let mut rows_iter = stmt.query([]).map_err(|e| e.to_string())?;
		let prepared = rows_iter
			.as_ref()
			.ok_or_else(|| String::from("No DuckDB result metadata"))?;
		let n = prepared.column_count();
		let columns: Vec<String> = (0..n)
			.map(|i| {
				prepared
					.column_name(i)
					.map_or_else(|_| format!("col_{i}"), Clone::clone)
			})
			.collect();
		let decltypes = vec![None; n];
		let mut out = Vec::new();
		let cap = limit.unwrap_or(u64::MAX);
		while let Some(row) = rows_iter.next().map_err(|e| e.to_string())? {
			if (out.len() as u64) >= cap {
				break;
			}
			let mut values = Vec::with_capacity(columns.len());
			for i in 0..columns.len() {
				let v = row
					.get_ref(i)
					.map(value_from_duck)
					.map_err(|e| e.to_string())?;
				values.push(v);
			}
			out.push(values);
		}
		Ok(Rows { columns, decltypes, rows: out })
	}

	/// Runs a paged query for Tern's Browse Data / Execute SQL results grid.
	///
	/// Streams the first `ahead` rows immediately via [`Event::Part`] so the
	/// grid paints without waiting for a full 50,000-row chunk, caps per-page
	/// fetches (especially for Parquet/CSV views that may live on SMB shares),
	/// and aborts early if a newer scroll/filter generation supersedes this op.
	fn query_page(
		&self,
		sql: &str,
		start: u64,
		asked: u64,
		ahead: Option<u64>,
		caps: PageCaps,
		is_stale: &dyn Fn() -> bool,
		events: &mut dyn FnMut(Event),
	) -> Result<Page, Failed> {
		let max_chunk = self.page_chunk() as u64;
		let effective_asked = asked.min(max_chunk);
		let ahead_n = ahead.filter(|&n| n > 0 && n < effective_asked);
		let fetch_limit = effective_asked.saturating_add(1);
		let body = sql::single_body(sql).map_err(Failed::Sql)?;
		let paged_sql = format!("{body}\n LIMIT {fetch_limit} OFFSET {start}");
		let mut stmt = self
			.conn
			.prepare(&paged_sql)
			.map_err(|e| Failed::Sql(e.to_string()))?;
		let mut rows_iter = stmt.query([]).map_err(|e| Failed::Sql(e.to_string()))?;
		let prepared = rows_iter
			.as_ref()
			.ok_or_else(|| Failed::Sql(String::from("No DuckDB result metadata")))?;
		let n = prepared.column_count();
		let columns: Vec<String> = (0..n)
			.map(|i| {
				prepared
					.column_name(i)
					.map_or_else(|_| format!("col_{i}"), Clone::clone)
			})
			.collect();
		let decltypes = vec![None; n];
		let mut out = Vec::new();
		let mut cut = Vec::new();
		let mut total_bytes: usize = 0;
		let mut read_total: u64 = 0;
		let mut page_start = start;
		let mut sent_ahead = false;
		let mut has_more = false;

		while let Some(row) = rows_iter.next().map_err(|e| Failed::Sql(e.to_string()))? {
			if read_total > 0 && (read_total & 127) == 0 && is_stale() {
				return Err(Failed::Stale);
			}
			if read_total >= effective_asked {
				has_more = true;
				break;
			}
			let row_idx = out.len() as u32;
			let mut values = Vec::with_capacity(columns.len());
			for i in 0..columns.len() {
				let mut v = row
					.get_ref(i)
					.map(value_from_duck)
					.map_err(|e| Failed::Sql(e.to_string()))?;
				if let Some(max_cell) = caps.cell_bytes {
					match &mut v {
						Value::Text(s) if s.len() > max_cell => {
							let full = s.len() as u64;
							let mut end = max_cell;
							while end > 0 && !s.is_char_boundary(end) {
								end -= 1;
							}
							s.truncate(end);
							cut.push((row_idx, i as u32, full));
						},
						Value::Blob(b) if b.len() > max_cell => {
							let full = b.len() as u64;
							b.truncate(max_cell);
							cut.push((row_idx, i as u32, full));
						},
						_ => {},
					}
				}
				total_bytes += v.bytes().len();
				values.push(v);
			}
			out.push(values);
			read_total += 1;
			if !sent_ahead
				&& let Some(n) = ahead_n
				&& read_total >= n
			{
				sent_ahead = true;
				let part_len = out.len() as u64;
				events(Event::Part(Box::new(Page {
					start:     page_start,
					columns:   columns.clone(),
					decltypes: decltypes.clone(),
					rows:      std::mem::take(&mut out),
					end:       false,
					cut:       std::mem::take(&mut cut),
					thumbs:    Vec::new(),
					thumb_of:  Vec::new(),
				})));
				page_start += part_len;
				total_bytes = 0;
				continue;
			}
			if let Some(max_bytes) = caps.bytes
				&& total_bytes >= max_bytes
			{
				has_more = true;
				break;
			}
		}

		Ok(Page {
			start: page_start,
			columns,
			decltypes,
			rows: out,
			end: !has_more,
			cut,
			thumbs: Vec::new(),
			thumb_of: Vec::new(),
		})
	}

	/// Counts rows returned by `sql` (or `count_sql`).
	fn query_count(&self, sql: &str, count_sql: Option<&str>) -> Result<u64, Failed> {
		let query = if let Some(c) = count_sql {
			c.to_owned()
		} else {
			let inner = lexer::trim_trailing_semicolons(sql);
			format!("SELECT COUNT(*) FROM (\n{inner}\n) AS _tern_count")
		};
		let mut stmt = self
			.conn
			.prepare(&query)
			.map_err(|e| Failed::Sql(e.to_string()))?;
		let mut rows = stmt.query([]).map_err(|e| Failed::Sql(e.to_string()))?;
		if let Some(row) = rows.next().map_err(|e| Failed::Sql(e.to_string()))? {
			let n: i64 = row.get(0).map_err(|e| Failed::Sql(e.to_string()))?;
			Ok(u64::try_from(n).unwrap_or(0))
		} else {
			Ok(0)
		}
	}

	/// Runs an Execute SQL script step-by-step, pausing on row-returning
	/// queries so Tern's Results Grid can page or render them.
	fn script_run(&mut self, op: Op, halt: &AtomicBool, out: &mut dyn FnMut(Event)) -> Paused {
		match op {
			Op::RunStart { text, scope, at } => {
				self.run_queue.clear();
				self.run_index = 0;
				self.structure_changed = false;

				let ranges = match sql::ranges(&text, scope, at) {
					Ok(ranges) => ranges,
					Err(message) => {
						return Paused { step: Err(message), status: self.status(), schema: None };
					},
				};
				for range in ranges {
					let raw = &text[range.clone()];
					let line = text[..range.start].bytes().filter(|&b| b == b'\n').count() + 1;
					self.run_queue.push(PendingStmt {
						range,
						line,
						sql: raw.to_owned(),
						kind: lexer::statement_kind(raw),
					});
				}
			},
			Op::RunStop => {
				self.run_queue.clear();
				self.run_index = 0;
				let schema = if self.structure_changed {
					self.structure_changed = false;
					self.reload_schema().ok().map(|()| self.schema.clone())
				} else {
					None
				};
				return Paused { step: Ok(None), status: self.status(), schema };
			},
			Op::RunContinue | Op::RunCommit { .. } => {},
			_ => {},
		}

		let step = loop {
			if halt.load(Ordering::Relaxed) {
				self.run_queue.clear();
				self.run_index = 0;
				break Ok(None);
			}
			let Some(pending) = self.run_queue.get(self.run_index) else {
				self.run_queue.clear();
				self.run_index = 0;
				break Ok(None);
			};
			self.run_index += 1;
			let sql = pending.sql.clone();
			let range = pending.range.clone();
			let line = pending.line;
			let kind = pending.kind;
			let started = Instant::now();
			self.log.push(Source::User, &sql);

			match classify_sql(&sql) {
				ExecMode::Pageable | ExecMode::DirectRows => {
					// Execute exactly once, including DML CTEs, RETURNING and
					// volatile functions.
					let used_mem: u64 = self
						.snapshots
						.values()
						.map(snapshot::Snapshot::memory_bytes)
						.sum();
					let mem_budget = snapshot::MAX_CONN_MEM_BYTES.saturating_sub(used_mem);
					match snapshot::Snapshot::capture(&self.conn, &sql, halt, mem_budget) {
						Ok(captured) => {
							let id = NEXT_SNAPSHOT.fetch_add(1, Ordering::Relaxed);
							let rows = captured.rows;
							let truncated = captured.truncated;
							// Bound total memory and disk use without evicting a small
							// result after four queries.
							while self.snapshots.len() >= snapshot::MAX_SNAPSHOTS
								|| self
									.snapshots
									.values()
									.map(snapshot::Snapshot::memory_bytes)
									.sum::<u64>()
									.saturating_add(captured.memory_bytes())
									> snapshot::MAX_CONN_MEM_BYTES
								|| self
									.snapshots
									.values()
									.map(snapshot::Snapshot::total_bytes)
									.sum::<u64>()
									.saturating_add(captured.total_bytes())
									> snapshot::MAX_CONN_TOTAL_BYTES
							{
								if self.snapshots.pop_first().is_none() {
									break;
								}
							}
							self.snapshots.insert(id, captured);
							let stmt = Statement {
								range,
								line,
								sql: sql.clone(),
								kind,
								outcome: Outcome::Snapshot { sql, id, rows, truncated },
								elapsed: started.elapsed(),
								structure_changed: self.structure_changed,
							};
							break Ok(Some(Step::Statement(stmt)));
						},
						Err(message) => {
							self.run_queue.clear();
							self.run_index = 0;
							let stmt = Statement {
								range,
								line,
								sql,
								kind,
								outcome: Outcome::Error { message, offset: None },
								elapsed: started.elapsed(),
								structure_changed: self.structure_changed,
							};
							break Ok(Some(Step::Statement(stmt)));
						},
					}
				},
				ExecMode::Execute => match self.execute(&sql) {
					Ok(changed) => {
						if changes_structure(&sql, kind) {
							self.structure_changed = true;
						}
						let outcome = if matches!(
							kind,
							StatementKind::Insert | StatementKind::Update | StatementKind::Delete
						) {
							Outcome::Changed { rows_affected: changed as u64 }
						} else {
							Outcome::Ok
						};
						let stmt = Statement {
							range,
							line,
							sql,
							kind,
							outcome,
							elapsed: started.elapsed(),
							structure_changed: self.structure_changed,
						};
						out(Event::Ran(stmt));
					},
					Err(err) => {
						self.run_queue.clear();
						self.run_index = 0;
						let stmt = Statement {
							range,
							line,
							sql,
							kind,
							outcome: Outcome::Error { message: err.to_string(), offset: None },
							elapsed: started.elapsed(),
							structure_changed: self.structure_changed,
						};
						break Ok(Some(Step::Statement(stmt)));
					},
				},
			}
		};

		let schema = if self.run_queue.is_empty() && self.structure_changed {
			self.structure_changed = false;
			self.reload_schema().ok().map(|()| self.schema.clone())
		} else {
			None
		};
		Paused { step, status: self.status(), schema }
	}

	/// Exports a query or table using DuckDB's native `COPY (...) TO ...`.
	fn export_sql(
		&self,
		sql: &str,
		format: &DataFormat,
		dest: &Dest,
	) -> Result<u64, Option<String>> {
		let path = dest.path().map_err(Some)?;
		let inner = sql::single_body(sql).map_err(Some)?;
		let path_lit = sql_string(
			path
				.to_str()
				.ok_or_else(|| Some(String::from("Export path is not Unicode")))?,
		);
		let options = match format {
			DataFormat::Csv(opts) => {
				let delimiter = opts
					.separator
					.ok_or_else(|| Some(String::from("DuckDB CSV needs a delimiter")))?;
				let quote = opts
					.quote
					.ok_or_else(|| Some(String::from("DuckDB CSV needs a quote character")))?;
				format!(
					"FORMAT CSV, HEADER {}, DELIMITER {}, QUOTE {}, ESCAPE {}, NEW_LINE {}, \
					 USE_TMP_FILE true",
					opts.header,
					sql_string(&delimiter.to_string()),
					sql_string(&quote.to_string()),
					sql_string(&quote.to_string()),
					sql_string(&opts.newline)
				)
			},
			DataFormat::Json { pretty: false } => {
				String::from("FORMAT JSON, ARRAY true, USE_TMP_FILE true")
			},
			DataFormat::Json { pretty: true } => {
				return Err(Some(String::from(
					"Pretty JSON from a live query is not supported by native DuckDB COPY; export \
					 captured Execute results instead",
				)));
			},
		};
		let copy_sql = format!("COPY (\n{inner}\n) TO {path_lit} ({options})");
		self.log.push(Source::App, &copy_sql);
		let written: i64 = self
			.conn
			.query_row(&copy_sql, [], |r| r.get(0))
			.map_err(|e| Some(e.to_string()))?;
		u64::try_from(written).map_err(|e| Some(e.to_string()))
	}

	/// Helper to build a [`Landed`] reply, optionally reloading the schema.
	fn land(&mut self, result: Result<String, String>, reload: bool) -> Landed {
		let schema = reload
			.then(|| self.reload_schema().ok().map(|()| self.schema.clone()))
			.flatten();
		Landed { result, status: self.status(), schema }
	}

	/// Dispatches one [`Op`] against this DuckDB session.
	pub fn apply(
		&mut self,
		op: Op,
		generations: &Generations,
		caps: PageCaps,
		halt: &AtomicBool,
		canceled: &dyn Fn() -> bool,
		out: &mut dyn FnMut(Event),
	) -> Reply {
		let is_stale = |model: u32, generation: u64| {
			generations
				.lock()
				.get(&model)
				.is_some_and(|&current| current > generation)
		};

		match op {
			Op::Configure { quotes } => {
				ident::set_quotes(quotes);
				Reply::Landed(self.land(Ok(String::new()), false))
			},
			Op::Refresh { schema } => Reply::Landed(self.land(Ok(String::new()), schema)),
			Op::Loaded => Reply::Landed(self.land(Ok(String::new()), false)),
			Op::Count { model, generation, sql, count_sql, snapshot, .. } => {
				if is_stale(model, generation) || canceled() {
					return Reply::Counted(Err(Failed::Stale));
				}
				if let Some(id) = snapshot {
					return Reply::Counted(self.snapshots.get(&id).map(|s| s.rows).ok_or_else(|| {
						Failed::Sql(String::from("Captured result expired; execute again explicitly"))
					}));
				}
				if count_sql.is_none() {
					return Reply::Counted(Err(Failed::Sql(String::from(
						"Execute SQL results need a captured result id",
					))));
				}
				let result = self.query_count(&sql, count_sql.as_deref());
				Reply::Counted(if is_stale(model, generation) || canceled() {
					Err(Failed::Stale)
				} else {
					result
				})
			},
			Op::Page { model, generation, sql, start, asked, ahead, lead, snapshot, .. } => {
				if is_stale(model, generation) || canceled() {
					return Reply::Paged(Err(Failed::Stale));
				}
				let stale = || is_stale(model, generation) || canceled();
				if let Some(id) = snapshot {
					return Reply::Paged(
						self
							.snapshots
							.get_mut(&id)
							.ok_or_else(|| {
								Failed::Sql(String::from(
									"Captured result expired; execute again explicitly",
								))
							})
							.and_then(|s| s.page(start, asked, caps, &stale)),
					);
				}
				if lead == 0 {
					return Reply::Paged(Err(Failed::Sql(String::from(
						"Execute SQL results need a captured result id",
					))));
				}
				let result = self.query_page(&sql, start, asked, ahead, caps, &stale, out);
				Reply::Paged(if stale() { Err(Failed::Stale) } else { result })
			},
			Op::Value { sql } => {
				let res = self.query_rows(&sql, Some(1)).map(|rows| {
					rows
						.rows
						.into_iter()
						.next()
						.and_then(|r| r.into_iter().next())
						.unwrap_or(Value::Null)
				});
				Reply::Value(res)
			},
			Op::Rows { sql, limit, readonly } => {
				if readonly {
					// The pinned Rust API cannot certify a statement is read-only
					// (even SELECT may modify data through a CTE or function).
					return Reply::Rows(Err(String::from(
						"Read-only statement certification is not supported in DuckDB mode; use Execute \
						 SQL on a read-only database",
					)));
				}
				Reply::Rows(self.query_rows(&sql, limit))
			},
			Op::Databases => {
				let res = self
					.query_rows(
						"SELECT database_name, COALESCE(path, '') FROM duckdb_databases() WHERE NOT \
						 internal",
						None,
					)
					.map(|r| {
						r.rows
							.into_iter()
							.map(|row| {
								let name = row.first().map_or_default(|v| v.text().into_owned());
								let path = row.get(1).map_or_default(|v| v.text().into_owned());
								(name, path)
							})
							.collect()
					});
				Reply::Databases(res)
			},
			Op::Pragmas { names } => Reply::Values(Ok(vec![Value::Null; names.len()])),
			op @ (Op::RunStart { .. } | Op::RunContinue | Op::RunCommit { .. } | Op::RunStop) => {
				Reply::Paused(self.script_run(op, halt, out))
			},
			// The GUI's SQLite edit operations assume savepoints and undo.
			// DuckDB writes are explicit Execute SQL actions, not these ops.
			Op::Write => Reply::Landed(self.finish_transaction(true)),
			Op::Revert => Reply::Landed(self.finish_transaction(false)),
			other @ (Op::Undo
			| Op::Drop { .. }
			| Op::Batch { .. }
			| Op::Exec { .. }
			| Op::ExecClean { .. }) => other.failed(
				String::from("DuckDB GUI editing/undo is not supported; use explicit Execute SQL"),
				self.status(),
			),

			Op::SaveAs { path } => {
				let result = self.save_as(&path);
				Reply::Landed(self.land(result, true))
			},
			Op::Attach { path, alias } => {
				if self.transaction {
					return Reply::Landed(
						self.land(Err("Finish the transaction before attaching".into()), false),
					);
				}
				let suffix = if !self.read_only && allow_duckdb_write() {
					""
				} else {
					" (READ_ONLY)"
				};
				let sql = format!(
					"ATTACH {} AS {}{suffix}",
					sql_string(&path.to_string_lossy()),
					ident::quote_double(&alias)
				);
				self.log.push(Source::App, &sql);
				let res = self
					.conn
					.execute(&sql, [])
					.map(|_| String::new())
					.map_err(|e| e.to_string());
				Reply::Landed(self.land(res, true))
			},
			Op::Detach { alias } => {
				if self.transaction || !self.attached.iter().any(|db| db.schema == alias) {
					return Reply::Landed(
						self.land(Err("Cannot detach this database now".into()), false),
					);
				}
				let sql = format!("DETACH {}", ident::quote_double(&alias));
				self.log.push(Source::App, &sql);
				let result = self.execute(&sql).map(|_| String::new());
				Reply::Landed(self.land(result, true))
			},

			Op::CsvPreview { source, opts } => Reply::Csv(CsvReply::Preview(
				import::preview(&source, &opts, import::PREVIEW_ROWS).map_err(|e| e.to_string()),
			)),
			Op::CsvSimilar { sources, opts, selected } => Reply::Csv(CsvReply::Similar(
				crate::sqlite::engine::csv_similar(&sources, &opts, selected),
			)),
			Op::CsvDecide { source, opts, table, asked } => {
				Reply::Csv(CsvReply::Decided(self.csv_decide(&source, &table, &opts, &asked)))
			},
			Op::CsvImport { source, table, opts } => {
				let result = self.csv_import(&source, &table, &opts, canceled, out);
				Reply::Imported(result.map(import::ImportOutcome::Csv))
			},
			Op::Export { given, format, dest } => {
				let res = match given {
					Given::Sql(sql) => self.export_sql(&sql, &format, &dest),
					Given::Snapshot(id) => dest.path().map_err(Some).and_then(|path| {
						self
							.snapshots
							.get_mut(&id)
							.ok_or_else(|| {
								Some(String::from("Captured result expired; execute again explicitly"))
							})
							.and_then(|s| s.export(path, &format, canceled))
					}),
					Given::Rows { .. } => Err(Some(String::from(
						"Exporting materialized rows is not supported in DuckDB mode",
					))),
				};
				Reply::Exported(vec![if canceled() && res.is_err() {
					Err(None)
				} else {
					res
				}])
			},
			Op::ExportTables { files, format } => {
				let results = files
					.into_iter()
					.map(|(id, dest)| {
						if canceled() {
							return Err(None);
						}
						if self.schema.relation(&id).is_none() {
							return Err(Some(String::from("DuckDB relation changed; select it again")));
						}
						let sql = format!("SELECT * FROM {}", id.qualified());
						let res = self.export_sql(&sql, &format, &dest);
						if canceled() && res.is_err() {
							Err(None)
						} else {
							res
						}
					})
					.collect();
				Reply::Exported(results)
			},
			other => other.failed(
				String::from("Not supported in DuckDB mode (use Execute SQL instead)"),
				self.status(),
			),
		}
	}
}

#[cfg(test)]
mod tests {
	use std::sync::atomic::AtomicBool;

	use super::DuckSession;
	use crate::sqlite::{
		Value,
		conn::{Log, OpenOptions, Target},
		ops::Op,
		run::Scope,
	};

	#[test]
	fn explicit_transactions_survive_errors_and_finish_from_the_ui() {
		let (mut d, _) =
			DuckSession::open(Target::Memory, &OpenOptions::default(), Log::default()).unwrap();
		let run = |session: &mut DuckSession, sql: &str| {
			session.script_run(
				Op::RunStart { text: sql.into(), scope: Scope::All, at: 0..0 },
				&AtomicBool::new(false),
				&mut |_| {},
			)
		};
		let started = run(&mut d, "-- start\nBEGIN; CREATE TABLE pending(i INT);");
		assert!(started.status.dirty);
		assert!(
			started
				.schema
				.unwrap()
				.objects("main")
				.unwrap()
				.tables
				.contains_key("pending")
		);
		assert!(run(&mut d, "INSERT INTO missing VALUES (1)").status.dirty);
		let rolled = d.finish_transaction(false);
		assert!(rolled.result.is_ok() && !rolled.status.dirty);
		assert!(rolled.schema.unwrap().browsables().is_empty());
		assert!(run(&mut d, "BEGIN; CREATE TABLE kept(i INT);").status.dirty);
		assert!(d.finish_transaction(true).result.is_ok());
		assert!(!d.status().dirty);
		assert!(run(&mut d, "BEGIN; DROP TABLE kept;").status.dirty);
		let undo = run(&mut d, "ROLLBACK;");
		assert!(!undo.status.dirty);
		assert_eq!(undo.schema.unwrap().browsables()[0].name, "kept");
	}

	#[test]
	fn execute_current_line_does_not_truncate_update() {
		let (mut session, _) =
			DuckSession::open(Target::Memory, &OpenOptions::default(), Log::default()).unwrap();
		session
			.conn
			.execute_batch(
				"CREATE TABLE probe(id INT, flag INT); INSERT INTO probe VALUES (1,0), (2,0);",
			)
			.unwrap();
		let text = String::from("UPDATE probe SET flag=1\nWHERE id=1;");
		let result = session.script_run(
			Op::RunStart { text, scope: Scope::Line, at: 0..0 },
			&AtomicBool::new(false),
			&mut |_| {},
		);
		assert!(matches!(result.step, Ok(None)));
		let rows = session
			.query_rows("SELECT flag FROM probe ORDER BY id", None)
			.unwrap();
		assert_eq!(rows.rows, vec![vec![Value::Integer(1)], vec![Value::Integer(0)]]);
	}
	#[test]
	fn detach_uses_catalog_aliases_even_for_empty_databases() {
		let (mut d, _) =
			DuckSession::open(Target::Memory, &OpenOptions::default(), Log::default()).unwrap();
		let halt = AtomicBool::new(false);
		let text = String::from("ATTACH ':memory:' AS \"empty.db\";");
		let paused =
			d.script_run(Op::RunStart { text, scope: Scope::All, at: 0..0 }, &halt, &mut |_| {});
		assert_eq!(paused.status.attached.len(), 1);
		assert_eq!(paused.status.attached[0].schema, "empty.db");
		let reply = d.apply(
			Op::Detach { alias: "empty.db".into() },
			&Default::default(),
			Default::default(),
			&halt,
			&|| false,
			&mut |_| {},
		);
		assert!(matches!(reply, super::Reply::Landed(r) if r.result.is_ok()));
		assert!(d.status().attached.is_empty());
	}

	#[test]
	fn duckdb_catalog_identity_stays_stable_after_use() {
		let (mut d, _) =
			DuckSession::open(Target::Memory, &OpenOptions::default(), Log::default()).unwrap();
		d.conn
			.execute_batch(
				"CREATE TABLE t(i INTEGER); INSERT INTO t VALUES (10);
			 CREATE SCHEMA alt; CREATE TABLE alt.t(s VARCHAR); INSERT INTO alt.t VALUES ('twenty');
			 ATTACH ':memory:' AS aux; CREATE SCHEMA aux.a; CREATE SCHEMA aux.b;
			 CREATE TABLE aux.a.t(a INT); INSERT INTO aux.a.t VALUES (31);
			 CREATE TABLE aux.b.t(b INT); INSERT INTO aux.b.t VALUES (42);",
			)
			.unwrap();
		d.reload_schema().unwrap();
		let ids = d.schema.browsables();
		assert_eq!(ids.iter().filter(|id| id.name == "t").count(), 4);
		assert!(
			d.schema
				.relation(&crate::sqlite::ObjectId::main("t"))
				.is_none()
		);
		d.conn.execute_batch("USE aux.b").unwrap();
		d.reload_schema().unwrap();
		assert_eq!(ids, d.schema.browsables());
		for id in &ids {
			let ns = id.duckdb.as_ref().unwrap();
			let expected = match (ns.catalog.as_str(), ns.schema.as_str()) {
				("aux", "a") => ("a", "31"),
				("aux", "b") => ("b", "42"),
				(_, "alt") => ("s", "twenty"),
				(_, "main") => ("i", "10"),
				_ => panic!("unexpected namespace"),
			};
			let fields = d.schema.relation(id).unwrap().fields();
			assert_eq!(fields[0].name, expected.0);
			let value: String = d
				.conn
				.query_row(
					&format!(
						"SELECT CAST({} AS VARCHAR) FROM {}",
						super::ident::quote_double(expected.0),
						id.qualified()
					),
					[],
					|row| row.get(0),
				)
				.unwrap();
			assert_eq!(value, expected.1);
		}
	}

	#[test]
	fn duckdb_execute_sql_is_not_browse_sql() {
		let (d, _) =
			DuckSession::open(Target::Memory, &OpenOptions::default(), Log::default()).unwrap();
		let rows = d
			.query_rows("SELECT \"_rowid_\", n FROM (VALUES (17,1)) AS t(\"_rowid_\",n)", None)
			.unwrap();
		assert_eq!(rows.rows, vec![vec![Value::Integer(17), Value::Integer(1)]]);
		let rows = d
			.query_rows("SELECT 'prefix WHERE \"a\" LIKE 13' AS s", None)
			.unwrap();
		assert_eq!(rows.rows, vec![vec![Value::Text("prefix WHERE \"a\" LIKE 13".into())]]);
	}

	#[test]
	fn snapshot_pages_preserve_limit_offsets_names_and_single_execution() {
		use crate::sqlite::ops::{Page, PageCaps};
		let (mut d, _) =
			DuckSession::open(Target::Memory, &OpenOptions::default(), Log::default()).unwrap();
		d.conn
			.execute_batch("CREATE TABLE probe(i INT); CREATE SEQUENCE seq START 1;")
			.unwrap();
		let halt = AtomicBool::new(false);
		fn execute(d: &mut DuckSession, halt: &AtomicBool, sql: &str) -> u64 {
			let p = d.script_run(
				Op::RunStart { text: sql.into(), scope: Scope::All, at: 0..0 },
				halt,
				&mut |_| {},
			);
			let Ok(Some(crate::sqlite::run::Step::Statement(s))) = p.step else {
				panic!("unexpected reply: {p:?}")
			};
			let crate::sqlite::run::Outcome::Snapshot { id, .. } = s.outcome else {
				panic!("not captured: {s:?}")
			};
			id
		}
		let id = execute(
			&mut d,
			&halt,
			"SELECT i AS x, i+1 AS x FROM range(30000) t(i) ORDER BY i LIMIT 25000;",
		);
		let s = d.snapshots.get_mut(&id).unwrap();
		assert_eq!(s.rows, 25_000);
		assert!(!s.is_in_memory());
		let page: Page = s
			.page(10_000, 10_000, PageCaps::default(), &|| false)
			.unwrap();
		assert_eq!(page.columns, ["x", "x"]);
		assert_eq!(page.rows[0], vec![Value::Integer(10_000), Value::Integer(10_001)]);
		assert!(!page.end);
		assert_eq!(
			s.page(24_999, 10, PageCaps::default(), &|| false)
				.unwrap()
				.rows
				.len(),
			1
		);
		let id = execute(
			&mut d,
			&halt,
			"WITH ins AS (INSERT INTO probe VALUES (7) RETURNING i) SELECT i FROM ins;",
		);
		let s = d.snapshots.get_mut(&id).unwrap();
		assert!(s.is_in_memory());
		assert_eq!(s.page(0, 5, PageCaps::default(), &|| false).unwrap().rows[0], vec![
			Value::Integer(7)
		]);
		assert_eq!(s.page(0, 5, PageCaps::default(), &|| false).unwrap().rows[0], vec![
			Value::Integer(7)
		]);
		assert_eq!(
			d.conn
				.query_row("SELECT count(*) FROM probe", [], |r| r.get::<_, i64>(0))
				.unwrap(),
			1
		);
		let id = execute(&mut d, &halt, "SELECT nextval('seq');");
		let s = d.snapshots.get_mut(&id).unwrap();
		assert_eq!(s.page(0, 1, PageCaps::default(), &|| false).unwrap().rows[0], vec![
			Value::Integer(1)
		]);
		assert_eq!(s.page(0, 1, PageCaps::default(), &|| false).unwrap().rows[0], vec![
			Value::Integer(1)
		]);
		assert_eq!(
			d.conn
				.query_row("SELECT nextval('seq')", [], |r| r.get::<_, i64>(0))
				.unwrap(),
			2
		);
	}

	#[test]
	fn duckdb_copy_respects_csv_options_and_row_count() {
		use crate::{
			csv::CsvOptions,
			sqlite::{export::DataFormat, ops::Dest},
		};
		let (d, _) =
			DuckSession::open(Target::Memory, &OpenOptions::default(), Log::default()).unwrap();
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("probe.csv");
		let format = DataFormat::Csv(CsvOptions {
			header:    false,
			separator: Some(';'),
			quote:     Some('\''),
			newline:   "\r\n".into(),
		});
		let count = d
			.export_sql("SELECT 1, 'a;b'", &format, &Dest::File(path.clone()))
			.unwrap();
		assert_eq!(count, 1);
		assert_eq!(std::fs::read(&path).unwrap(), b"1;'a;b'\r\n");
		let unsupported = dir.path().join("unsupported.csv");
		let format = DataFormat::Csv(CsvOptions { separator: None, ..CsvOptions::default() });
		assert!(
			d.export_sql("SELECT 1", &format, &Dest::File(unsupported.clone()))
				.is_err()
		);
		assert!(!unsupported.exists());
	}

	#[test]
	fn database_magic_overrides_misleading_extensions_and_readonly_is_real() {
		let dir = tempfile::tempdir().unwrap();
		let sqlite = dir.path().join("sqlite.duckdb");
		rusqlite::Connection::open(&sqlite)
			.unwrap()
			.execute_batch("CREATE TABLE t(i INT)")
			.unwrap();
		assert_eq!(super::sniff_database(&sqlite), Some(false));
		let duck = dir.path().join("duck.db");
		duckdb::Connection::open(&duck)
			.unwrap()
			.execute_batch("CREATE TABLE t(i INT)")
			.unwrap();
		assert_eq!(super::sniff_database(&duck), Some(true));
		let (opened, _) = DuckSession::open(
			Target::File { path: duck, read_only: true },
			&OpenOptions::default(),
			Log::default(),
		)
		.unwrap();
		assert!(opened.status().read_only);
		assert!(opened.conn.execute("INSERT INTO t VALUES(1)", []).is_err());
	}

	#[test]
	fn query_metadata_survives_zero_rows_and_large_decimal_is_exact() {
		let (d, _) =
			DuckSession::open(Target::Memory, &OpenOptions::default(), Log::default()).unwrap();
		let empty = d.query_rows("SELECT 1 AS id WHERE false", None).unwrap();
		assert_eq!(empty.columns, ["id"]);
		assert!(empty.rows.is_empty());
		let amount = "123456789012345678901234567890123456.12";
		let rows = d
			.query_rows(&format!("SELECT {amount}::DECIMAL(38,2)"), None)
			.unwrap();
		assert_eq!(rows.rows, vec![vec![Value::Text(amount.into())]]);
	}
}
