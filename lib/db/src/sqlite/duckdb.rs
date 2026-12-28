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
	sync::{
		OnceLock,
		atomic::{AtomicBool, Ordering},
	},
	time::Instant,
};

use duckdb::{
	AccessMode, Config, Connection,
	types::{TimeUnit, ValueRef},
};
use regex::Regex;

mod sql;

use crate::sqlite::{
	Value,
	conn::{Log, ObjectKind, OpenOptions, Rows, Source, Target},
	engine::Generations,
	export::DataFormat,
	ident,
	lexer::{self, StatementKind},
	ops::{
		Dest, Event, Failed, Given, Landed, Op, Opened, Page, PageCaps, Paused, Reply, Status,
	},
	project::Pragmas,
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
			if is_duckdb_extension(path) || has_duckdb_magic(path) {
				return true;
			}
			if is_sqlite_extension(path) || has_sqlite_magic(path) {
				return false;
			}
			is_duckdb_data_file(path)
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
	path.extension()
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
		matches!(
			e.to_ascii_lowercase().as_str(),
			"parquet" | "csv" | "tsv" | "jsonl" | "ndjson"
		)
	})
}

/// Sniffs the first 16 bytes for SQLite's header.
fn has_sqlite_magic(path: &Path) -> bool {
	let Ok(mut file) = File::open(path) else {
		return false;
	};
	let mut buf = [0_u8; 16];
	file.read_exact(&mut buf).is_ok() && &buf == SQLITE_MAGIC
}

/// Sniffs bytes 8..12 for DuckDB's `"DUCK"` magic header.
fn has_duckdb_magic(path: &Path) -> bool {
	let Ok(mut file) = File::open(path) else {
		return false;
	};
	let mut buf = [0_u8; 12];
	file.read_exact(&mut buf).is_ok() && &buf[8..12] == DUCKDB_MAGIC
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
	let day_secs = secs.rem_euclid(86_400);
	let h = day_secs / 3600;
	let m = (day_secs % 3600) / 60;
	let s = day_secs % 60;
	format!("{h:02}:{m:02}:{s:02}{}", format_subsec(nanos))
}

/// Formats a DuckDB `TIMESTAMP` value as `YYYY-MM-DD HH:MM:SS[.fff]`.
fn format_timestamp(unit: TimeUnit, value: i64) -> String {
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
		ValueRef::UBigInt(u) => i64::try_from(u).map_or_else(|_| Value::Text(u.to_string()), Value::Integer),
		ValueRef::HugeInt(i) => i64::try_from(i).map_or_else(|_| Value::Text(i.to_string()), Value::Integer),
		ValueRef::UHugeInt(u) => i64::try_from(u).map_or_else(|_| Value::Text(u.to_string()), Value::Integer),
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
		other => Value::Text(format!("{other:?}")),
	}
}

/// Rewrites SQLite-isms generated by Tern's Browse Data query builder so
/// DuckDB tables and views browse, filter, and regex-search cleanly:
/// 1. Replaces the leading SQLite row key (including the empty packed key)
///    with `CAST(NULL AS BIGINT) AS "_rowid_"`, preserving Browse column offsets.
/// 2. Casts quoted columns to `VARCHAR` before `LIKE` / `NOT LIKE` in `WHERE`
///    clauses (DuckDB forbids `INTEGER LIKE '...'`).
/// 3. Rewrites `"col" REGEXP 'pat'` in `WHERE` clauses to
///    `regexp_matches(CAST("col" AS VARCHAR), 'pat')`.
fn rewrite_browse_sql(sql: &str) -> String {
	static LIKE_RE: OnceLock<Regex> = OnceLock::new();
	static REGEXP_RE: OnceLock<Regex> = OnceLock::new();

	let mut out = sql.to_owned();
	for prefix in [
		"SELECT \"_rowid_\",",
		"SELECT `_rowid_`,",
		"SELECT [_rowid_],",
		"SELECT _rowid_,",
		"SELECT sqlb_make_single_value(),",
	] {
		if let Some(rest) = out.strip_prefix(prefix) {
			out = format!("SELECT CAST(NULL AS BIGINT) AS \"_rowid_\",{rest}");
			break;
		}
	}

	if let Some(where_pos) = out.find(" WHERE ") {
		let (head, tail) = out.split_at(where_pos);
		let like_re = LIKE_RE.get_or_init(|| {
			Regex::new(r#"(?i)(?P<col>"(?:[^"]|"")+")\s+(?P<not>NOT\s+)?LIKE\b"#)
				.expect("valid LIKE regex")
		});
		let regexp_re = REGEXP_RE.get_or_init(|| {
			Regex::new(r#"(?i)(?P<col>"(?:[^"]|"")+")\s+REGEXP\s+(?P<pat>'(?:[^']|'')*')"#)
				.expect("valid REGEXP regex")
		});
		let step1 = like_re.replace_all(tail, "CAST(${col} AS VARCHAR) ${not}LIKE");
		let step2 = regexp_re.replace_all(&step1, "regexp_matches(CAST(${col} AS VARCHAR), ${pat})");
		out = format!("{head}{step2}");
	}

	out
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
	lexer::first_keyword(sql).is_some_and(|kw| kw.eq_ignore_ascii_case("USE"))
}

/// One queued statement in an Execute SQL run.
struct PendingStmt {
	range: Range<usize>,
	line:  usize,
	sql:   String,
	kind:  StatementKind,
}

/// Active DuckDB session handled inside [`crate::sqlite::worker::Db`].
pub struct DuckSession {
	conn:              Connection,
	read_only:         bool,
	memory:            bool,
	data_file:         bool,
	schema:            Schema,
	log:               Log,
	run_queue:         Vec<PendingStmt>,
	run_index:         usize,
	structure_changed: bool,
}

impl DuckSession {
	/// Opens `target` in DuckDB and reads its initial schema.
	pub fn open(
		target: Target,
		options: &OpenOptions,
		log: Log,
	) -> Result<(Self, Opened), String> {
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
				if is_duckdb_data_file(&path) {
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
						ident::quote(table_name)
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

		if let Some(sql) = view_sql {
			log.push(Source::App, &sql);
			conn.execute(&sql, []).map_err(|e| e.to_string())?;
		}

		if !read_only && !options.startup_sql.trim().is_empty() {
			log.push(Source::App, &options.startup_sql);
			if let Err(err) = conn.execute_batch(&options.startup_sql) {
				warnings.push(format!("Startup SQL failed: {err}"));
			}
		}

		let mut session = Self {
			conn,
			read_only,
			memory,
			data_file,
			schema: Schema::new(),
			log,
			run_queue: Vec::new(),
			run_index: 0,
			structure_changed: false,
		};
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

	/// Current connection status reported to Tern's UI.
	pub fn status(&self) -> Status {
		Status {
			dirty:      false,
			can_undo:   false,
			read_only:  self.read_only,
			memory:     self.memory,
			data_file:  self.data_file,
			encoding:   String::from("UTF-8 (DuckDB)"),
			pragmas:    Pragmas::default(),
			attached:   Vec::new(),
			collations: Vec::new(),
		}
	}

	/// Reads tables, views, and columns from DuckDB's catalog functions.
	///
	/// Maps DuckDB's 3-level `database_name.schema_name.table_name` onto
	/// Tern's 2-level `schema.table` model by using `schema_name` for the
	/// active database (`current_database()`) and `database_name` for attached
	/// databases, so `"sf"."SF"` resolves cleanly to `sf.main.SF`.
	fn reload_schema(&mut self) -> Result<(), String> {
		let mut schemata: BTreeMap<String, Objects> = BTreeMap::new();

		// 1. Columns grouped by (display_schema, table_name).
		let mut cols: BTreeMap<(String, String), Vec<Field>> = BTreeMap::new();
		{
			let mut stmt = self
				.conn
				.prepare(
					"SELECT CASE WHEN database_name = current_database() THEN schema_name ELSE database_name END, \
					        table_name, column_name, data_type \
					 FROM duckdb_columns() \
					 WHERE NOT internal \
					 ORDER BY database_name, schema_name, table_name, column_index",
				)
				.map_err(|e| e.to_string())?;
			let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
			while let Some(row) = rows.next().map_err(|e| e.to_string())? {
				let schema_name: String = row.get(0).unwrap_or_else(|_| String::from("main"));
				let table_name: String = row.get(1).unwrap_or_default();
				let col_name: String = row.get(2).unwrap_or_default();
				let data_type: String = row.get(3).unwrap_or_default();
				cols.entry((schema_name, table_name))
					.or_default()
					.push(Field::new(col_name, data_type));
			}
		}

		// 2. Base tables.
		{
			let mut stmt = self
				.conn
				.prepare(
					"SELECT CASE WHEN database_name = current_database() THEN schema_name ELSE database_name END, \
					        table_name, COALESCE(sql, '') \
					 FROM duckdb_tables() \
					 WHERE NOT internal \
					 ORDER BY database_name, schema_name, table_name",
				)
				.map_err(|e| e.to_string())?;
			let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
			while let Some(row) = rows.next().map_err(|e| e.to_string())? {
				let schema_name: String = row.get(0).unwrap_or_else(|_| String::from("main"));
				let name: String = row.get(1).unwrap_or_default();
				let original_sql: String = row.get(2).unwrap_or_default();
				let fields = cols
					.remove(&(schema_name.clone(), name.clone()))
					.unwrap_or_default();
				let table = Table {
					name: name.clone(),
					fields,
					without_rowid: true,
					original_sql,
					fully_parsed: false,
					..Table::default()
				};
				schemata
					.entry(schema_name)
					.or_default()
					.tables
					.insert(name, table);
			}
		}

		// 3. Views (including data-file views over Parquet/CSV/JSONL).
		{
			let mut stmt = self
				.conn
				.prepare(
					"SELECT CASE WHEN database_name = current_database() THEN schema_name ELSE database_name END, \
					        view_name, COALESCE(sql, '') \
					 FROM duckdb_views() \
					 WHERE NOT internal \
					 ORDER BY database_name, schema_name, view_name",
				)
				.map_err(|e| e.to_string())?;
			let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
			while let Some(row) = rows.next().map_err(|e| e.to_string())? {
				let schema_name: String = row.get(0).unwrap_or_else(|_| String::from("main"));
				let name: String = row.get(1).unwrap_or_default();
				let original_sql: String = row.get(2).unwrap_or_default();
				let fields = cols
					.remove(&(schema_name.clone(), name.clone()))
					.unwrap_or_default();
				let view = View { name: name.clone(), fields, original_sql };
				schemata
					.entry(schema_name)
					.or_default()
					.views
					.insert(name, view);
			}
		}

		if schemata.is_empty() {
			schemata.insert(String::from("main"), Objects::default());
		}
		self.schema = Schema { schemata };
		Ok(())
	}

	/// Executes `sql` and returns up to `limit` rows.
	fn query_rows(&self, sql: &str, limit: Option<u64>) -> Result<Rows, String> {
		let rewritten = rewrite_browse_sql(sql);
		let mut stmt = self.conn.prepare(&rewritten).map_err(|e| e.to_string())?;
		let mut rows_iter = stmt.query([]).map_err(|e| e.to_string())?;
		let mut columns = Vec::new();
		let mut decltypes = Vec::new();
		let mut out = Vec::new();
		let cap = limit.unwrap_or(u64::MAX);
		while let Some(row) = rows_iter.next().map_err(|e| e.to_string())? {
			if columns.is_empty() {
				let s = row.as_ref();
				let n = s.column_count();
				columns.reserve(n);
				decltypes.reserve(n);
				for i in 0..n {
					columns.push(s.column_name(i).map_or_else(|_| format!("col_{i}"), Clone::clone));
					decltypes.push(None);
				}
			}
			if (out.len() as u64) >= cap {
				break;
			}
			let mut values = Vec::with_capacity(columns.len());
			for i in 0..columns.len() {
				let v = row
					.get_ref(i)
					.map(value_from_duck)
					.unwrap_or(Value::Null);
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
		let rewritten = rewrite_browse_sql(sql);
		let max_chunk: u64 = if self.data_file { 2_000 } else { 10_000 };
		let effective_asked = asked.min(max_chunk);
		let ahead_n = ahead.filter(|&n| n > 0 && n < effective_asked);
		let fetch_limit = effective_asked.saturating_add(1);
		let paged_sql = lexer::paged(&rewritten, fetch_limit, start);
		let mut stmt = self
			.conn
			.prepare(&paged_sql)
			.map_err(|e| Failed::Sql(e.to_string()))?;
		let mut rows_iter = stmt.query([]).map_err(|e| Failed::Sql(e.to_string()))?;
		let mut columns = Vec::new();
		let mut decltypes = Vec::new();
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
			if columns.is_empty() {
				let s = row.as_ref();
				let n = s.column_count();
				columns.reserve(n);
				decltypes.reserve(n);
				for i in 0..n {
					columns.push(s.column_name(i).map_or_else(|_| format!("col_{i}"), Clone::clone));
					decltypes.push(None);
				}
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
					.unwrap_or(Value::Null);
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
					start: page_start,
					columns: columns.clone(),
					decltypes: decltypes.clone(),
					rows: std::mem::take(&mut out),
					end: false,
					cut: std::mem::take(&mut cut),
					thumbs: Vec::new(),
					thumb_of: Vec::new(),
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
			rewrite_browse_sql(c)
		} else {
			let rewritten = rewrite_browse_sql(sql);
			let inner = lexer::trim_trailing_semicolons(&rewritten);
			format!("SELECT COUNT(*) FROM ({inner}) AS _tern_count")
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
				halt.store(false, Ordering::Relaxed);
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
				return Paused { step: Ok(None), status: self.status(), schema: None };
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
				ExecMode::Pageable => match self.conn.prepare(&sql) {
					Ok(_) => {
						let stmt = Statement {
							range,
							line,
							sql: sql.clone(),
							kind,
							outcome: Outcome::Rows { sql },
							elapsed: started.elapsed(),
							structure_changed: self.structure_changed,
						};
						break Ok(Some(Step::Statement(stmt)));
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
				ExecMode::DirectRows => match self.query_rows(&sql, Some(10_000)) {
					Ok(rows) => {
						let stmt = Statement {
							range,
							line,
							sql,
							kind,
							outcome: Outcome::Returned { rows },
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
				},
				ExecMode::Execute => match self.conn.execute(&sql, []) {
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
	fn export_sql(&self, sql: &str, format: &DataFormat, dest: &Dest) -> Result<u64, Option<String>> {
		let path = dest.path().map_err(Some)?;
		let rewritten = rewrite_browse_sql(sql);
		let inner = lexer::trim_trailing_semicolons(&rewritten);
		let path_lit = sql_string(&path.to_string_lossy());
		let copy_sql = match format {
			DataFormat::Csv(_) => {
				format!("COPY ({inner}) TO {path_lit} (FORMAT CSV, HEADER)")
			},
			DataFormat::Json { .. } => {
				format!("COPY ({inner}) TO {path_lit} (FORMAT JSON, ARRAY true)")
			},
		};
		self.log.push(Source::App, &copy_sql);
		let written = self
			.conn
			.execute(&copy_sql, [])
			.map_err(|e| Some(e.to_string()))?;
		Ok(written as u64)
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
			Op::Loaded | Op::Write | Op::Revert | Op::Undo | Op::AllowCollation(_) => {
				Reply::Landed(self.land(Ok(String::new()), false))
			},
			Op::Count { model, generation, sql, count_sql, .. } => {
				if is_stale(model, generation) {
					return Reply::Counted(Err(Failed::Stale));
				}
				Reply::Counted(self.query_count(&sql, count_sql.as_deref()))
			},
			Op::Page { model, generation, sql, start, asked, ahead, .. } => {
				if is_stale(model, generation) {
					return Reply::Paged(Err(Failed::Stale));
				}
				let stale = || is_stale(model, generation);
				Reply::Paged(self.query_page(&sql, start, asked, ahead, caps, &stale, out))
			},
			Op::Value { sql } => {
				let res = self.query_rows(&sql, Some(1)).map(|rows| {
					rows.rows
						.into_iter()
						.next()
						.and_then(|r| r.into_iter().next())
						.unwrap_or(Value::Null)
				});
				Reply::Value(res)
			},
			Op::Rows { sql, limit, .. } => Reply::Rows(self.query_rows(&sql, limit)),
			Op::Databases => {
				let res = self
					.query_rows(
						"SELECT database_name, COALESCE(path, '') FROM duckdb_databases() WHERE NOT internal",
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
			Op::Batch { sql, .. } | Op::Exec { sql, .. } | Op::ExecClean { sql, .. } => {
				self.log.push(Source::User, &sql);
				let res = self
					.conn
					.execute_batch(&sql)
					.map(|()| String::new())
					.map_err(|e| e.to_string());
				Reply::Landed(self.land(res, true))
			},
			Op::Drop { kind, id } => {
				let kw = match kind {
					ObjectKind::Table => "TABLE",
					ObjectKind::View => "VIEW",
					ObjectKind::Index => "INDEX",
					ObjectKind::Trigger => "TRIGGER",
				};
				let sql = format!("DROP {kw} {}", id.sql());
				self.log.push(Source::App, &sql);
				let res = self
					.conn
					.execute(&sql, [])
					.map(|_| String::new())
					.map_err(|e| e.to_string());
				Reply::Landed(self.land(res, true))
			},
			Op::Attach { path, alias } => {
				let suffix = if allow_duckdb_write() { "" } else { " (READ_ONLY)" };
				let sql = format!(
					"ATTACH {} AS {}{suffix}",
					sql_string(&path.to_string_lossy()),
					ident::quote(&alias)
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
				let sql = format!("DETACH {}", ident::quote(&alias));
				self.log.push(Source::App, &sql);
				let res = self
					.conn
					.execute(&sql, [])
					.map(|_| String::new())
					.map_err(|e| e.to_string());
				Reply::Landed(self.land(res, true))
			},
			Op::Export { given, format, dest } => {
				let res = match given {
					Given::Sql(sql) => self.export_sql(&sql, &format, &dest),
					Given::Rows { .. } => {
						Err(Some(String::from("Exporting materialized rows is not supported in DuckDB mode")))
					},
				};
				Reply::Exported(vec![res])
			},
			Op::ExportTables { files, format } => {
				let results = files
					.into_iter()
					.map(|(id, dest)| {
						let sql = format!("SELECT * FROM {}", id.sql());
						self.export_sql(&sql, &format, &dest)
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
	use super::DuckSession;
	use crate::sqlite::{
		Value,
		conn::{Log, OpenOptions, Target},
		ops::Op,
		run::Scope,
	};
	use std::sync::atomic::AtomicBool;

	#[test]
	fn execute_current_line_does_not_truncate_update() {
		let (mut session, _) =
			DuckSession::open(Target::Memory, &OpenOptions::default(), Log::default()).unwrap();
		session.conn.execute_batch(
			"CREATE TABLE probe(id INT, flag INT); INSERT INTO probe VALUES (1,0), (2,0);",
		).unwrap();
		let text = String::from("UPDATE probe SET flag=1\nWHERE id=1;");
		let result = session.script_run(
			Op::RunStart { text, scope: Scope::Line, at: 0..0 },
			&AtomicBool::new(false),
			&mut |_| {},
		);
		assert!(matches!(result.step, Ok(None)));
		let rows = session.query_rows("SELECT flag FROM probe ORDER BY id", None).unwrap();
		assert_eq!(rows.rows, vec![vec![Value::Integer(1)], vec![Value::Integer(0)]]);
	}
}
