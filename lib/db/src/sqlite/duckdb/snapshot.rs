//! Exactly-once DuckDB Execute snapshots. Retain Arrow batches in memory; spill
//! to an anonymous, indexed IPC file at the existing row/byte budgets. Only
//! requested cells are decoded for the grid or export.
#[cfg(test)]
use std::io::BufWriter;
use std::{
	fs::File,
	io::Write,
	mem::size_of,
	sync::atomic::{AtomicBool, Ordering},
};

use arrow_array::{Array, RecordBatch};

use super::cell::{Cell, quoted};
use crate::sqlite::{
	Error, Value, export,
	export::DataFormat,
	ops::{Failed, Page, PageCaps},
};

mod blocks;
mod values;
use blocks::Blocks;
use values::Logical;
pub(super) const MAX_MEM_BYTES: u64 = 16 * 1024 * 1024;
pub(super) const MAX_MEM_ROWS: u64 = 20_000;
pub(super) const MAX_CONN_MEM_BYTES: u64 = 128 * 1024 * 1024;
pub(super) const MAX_DISK_BYTES: u64 = 512 * 1024 * 1024;
pub(super) const MAX_CONN_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub(super) const MAX_SNAPSHOTS: usize = 32;

#[derive(Clone, Copy)]
struct CaptureLimits {
	max_mem_bytes:  u64,
	max_mem_rows:   u64,
	max_disk_bytes: u64,
}

pub(super) struct Snapshot {
	pub(super) columns:   Vec<String>,
	pub(super) rows:      u64,
	pub(super) truncated: bool,
	logical:              Vec<Logical>,
	meta_bytes:           u64,
	blocks:               Blocks,
}

fn stopped() -> String {
	"Stopped while capturing DuckDB result; check any preceding writes before retrying".into()
}

impl Snapshot {
	pub(super) fn capture(
		conn: &duckdb::Connection,
		sql: &str,
		halt: &AtomicBool,
		mem_budget: u64,
	) -> Result<Self, String> {
		Self::capture_with(
			conn,
			sql,
			halt,
			CaptureLimits {
				max_mem_bytes:  MAX_MEM_BYTES.min(mem_budget),
				max_mem_rows:   MAX_MEM_ROWS,
				max_disk_bytes: MAX_DISK_BYTES,
			},
			tempfile::tempfile,
		)
	}

	fn capture_with<F>(
		conn: &duckdb::Connection,
		sql: &str,
		halt: &AtomicBool,
		limits: CaptureLimits,
		mut create_spill: F,
	) -> Result<Self, String>
	where
		F: FnMut() -> std::io::Result<File>,
	{
		if halt.load(Ordering::Relaxed) {
			return Err(stopped());
		}
		let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
		// The only execution. ArrowStream borrows Statement; its cursor/result
		// actually belongs to the statement. End that borrow, read the *executed*
		// logical types (not a second DESCRIBE/SELECT), then consume the same
		// cursor with step().
		let schema = stmt
			.stream_arrow([])
			.map_err(|e| match e {
				duckdb::Error::FromSqlConversionFailure(..) => format!(
					"{e}; no result snapshot was created and SQL was not rerun. Check any writes \
					 before retrying."
				),
				_ => e.to_string(),
			})?
			.get_schema();
		let columns: Vec<String> = schema.fields().iter().map(|f| f.name().clone()).collect();
		let logical: Vec<Logical> = (0..stmt.column_count())
			.map(|i| Logical::from_handle(stmt.column_logical_type(i)))
			.collect();
		// One shared Arrow schema for all retained batches. Conservatively
		// include it even on disk; field sizes include nested types, names and
		// metadata.
		let schema_bytes = schema.fields().iter().map(|f| f.size()).sum::<usize>()
			+ schema
				.metadata()
				.iter()
				.map(|(k, v)| k.capacity() + v.capacity() + size_of::<(String, String)>())
				.sum::<usize>();
		let meta_bytes = (size_of::<Self>()
			+ schema_bytes
			+ logical.capacity() * size_of::<Logical>()
			+ logical.iter().map(Logical::child_bytes).sum::<usize>()) as u64
			+ columns_mem_bytes(&columns, columns.capacity());
		let mut capture_error = if logical.len() != columns.len() {
			Some(String::from("DuckDB executed/Arrow schema mismatch; SQL was not rerun"))
		} else if meta_bytes > MAX_CONN_MEM_BYTES {
			Some(String::from(
				"DuckDB result metadata exceeds the connection memory limit; SQL was not rerun",
			))
		} else {
			None
		};
		let mut blocks = Blocks::new();
		let mut truncated = false;
		let stopped_now = || halt.load(Ordering::Relaxed);
		loop {
			if stopped_now() {
				return Err(stopped());
			}
			let chunk = match stmt.step() {
				Ok(Some(c)) => c,
				Ok(None) => break,
				Err(e) => {
					let fetching =
						format!("Reading the executed DuckDB result failed: {e}; SQL was not rerun");
					return Err(
						capture_error.map_or(fetching.clone(), |first| format!("{first}; {fetching}")),
					);
				},
			};
			// Truncation or a spill/codec error is a storage outcome, NOT a reason
			// to drop a streaming result early: that can roll back a
			// data-modifying CTE. Drain this exact statement to its terminal
			// state. Only explicit cancellation or a genuine engine/cursor failure
			// interrupts it; never replay the SQL.
			if truncated || capture_error.is_some() || chunk.is_empty() {
				continue;
			}
			let write: Result<bool, String> = (|| {
				let batch = RecordBatch::try_new(schema.clone(), chunk.columns().to_vec())
					.map_err(spill_error)?;
				if blocks.in_memory()
					&& (blocks.rows.saturating_add(batch.num_rows() as u64) > limits.max_mem_rows
						|| meta_bytes.saturating_add(blocks.predicted_bytes(&batch))
							> limits.max_mem_bytes)
					&& !blocks.spill(
						create_spill().map_err(spill_error)?,
						limits.max_disk_bytes,
						MAX_MEM_BYTES.min(MAX_CONN_MEM_BYTES.saturating_sub(meta_bytes)),
						&stopped_now,
					)? {
					return Ok(false);
				}
				blocks.append(batch, &stopped_now)
			})();
			match write {
				Ok(true) => {},
				Ok(false) => truncated = true,
				Err(e) => capture_error = Some(e),
			}
		}
		if let Some(e) = capture_error {
			return Err(e);
		}

		Ok(Self { rows: blocks.rows, truncated, columns, logical, meta_bytes, blocks })
	}

	pub(super) fn memory_bytes(&self) -> u64 {
		self.meta_bytes.saturating_add(self.blocks.mem_bytes())
	}

	pub(super) fn total_bytes(&self) -> u64 {
		self.memory_bytes().saturating_add(self.blocks.disk_bytes())
	}

	#[cfg(test)]
	pub(super) fn is_in_memory(&self) -> bool {
		self.blocks.in_memory()
	}

	pub(super) fn page(
		&mut self,
		start: u64,
		asked: u64,
		caps: PageCaps,
		stale: &dyn Fn() -> bool,
	) -> Result<Page, Failed> {
		let start = start.min(self.rows);
		let mut page = Page {
			start,
			columns: self.columns.clone(),
			decltypes: vec![None; self.columns.len()],
			end: start == self.rows,
			..Page::default()
		};
		let end = start + asked.min(10_000).min(self.rows - start);
		let mut pos = start;
		let mut bytes = 0;
		'blocks: while pos < end {
			if stale() {
				return Err(Failed::Stale);
			}
			let (first, batch) = self
				.blocks
				.at(pos)
				.map_err(|e| Failed::Sql(e.to_string()))?;
			if batch.num_columns() != self.logical.len() {
				return Err(Failed::Sql("DuckDB snapshot column count changed".into()));
			}
			let columns = batch
				.columns()
				.iter()
				.zip(&self.logical)
				.map(|(a, t)| values::GridColumn::new(a, t))
				.collect::<Result<Vec<_>, _>>()
				.map_err(|e| Failed::Sql(e.to_string()))?;
			let block_end = end.min(first + batch.num_rows() as u64);
			while pos < block_end {
				if stale() {
					return Err(Failed::Stale);
				}
				let local = (pos - first) as usize;
				let row = columns
					.iter()
					.map(|c| c.get(local))
					.collect::<Result<Vec<_>, _>>()
					.map_err(|e| Failed::Sql(e.to_string()))?;
				pos += 1;
				if push_page_row(&mut page, row, caps, &mut bytes) {
					break 'blocks;
				}
			}
		}
		page.end = start + page.rows.len() as u64 == self.rows;
		Ok(page)
	}

	pub(super) fn export(
		&mut self,
		path: &std::path::Path,
		format: &DataFormat,
		canceled: &dyn Fn() -> bool,
	) -> Result<u64, Option<String>> {
		// A truncated snapshot is explicit in the UI; export must not silently
		// deliver a partial result as if it were the entire query.
		if self.truncated {
			return Err(Some(String::from(
				"Captured result exceeded its size limit; run a narrower query before exporting",
			)));
		}
		let columns = &self.columns;
		let total_rows = self.rows;
		export::write_file(path, |out| match format {
			DataFormat::Csv(options) => {
				let mut writer = crate::csv::Writer::new(out, options);
				if options.header {
					writer.header(columns)?;
				}
				// CSV needs the grid presentation, not JSON's typed Cell. Resolve
				// per-column adapters once per batch and borrow common UTF-8 data.
				let mut done = 0;
				while done < total_rows {
					if canceled() {
						return Err(Error::Interrupted);
					}
					let (first, batch) = self.blocks.at(done)?;
					if first != done
						|| batch.num_rows() == 0
						|| batch.num_columns() != self.logical.len()
					{
						return Err(Error::Message("Invalid DuckDB CSV snapshot block".into()));
					}
					let cols = batch
						.columns()
						.iter()
						.zip(&self.logical)
						.map(|(a, t)| values::GridColumn::new(a, t))
						.collect::<Result<Vec<_>, _>>()?;
					let mut cells = Vec::with_capacity(cols.len());
					for row in 0..batch.num_rows() {
						if canceled() {
							return Err(Error::Interrupted);
						}
						cells.clear();
						for c in &cols {
							cells.push(c.csv_bytes(row)?);
						}
						writer.row(&cells)?;
					}
					done += batch.num_rows() as u64;
				}
				if canceled() {
					return Err(Error::Interrupted);
				}
				Ok(done)
			},
			DataFormat::Json { pretty } => {
				let mut rows = Cursor {
					blocks: &mut self.blocks,
					types: &self.logical,
					row: 0,
					end: total_rows,
					loaded: None,
					canceled,
				};
				let keys = unique_keys(columns);
				let mut done = 0;
				out.write_all(b"[")?;
				for row in &mut rows {
					let row = row?;
					let cells = row.as_slice();
					if cells.len() != keys.len() {
						return Err(Error::Message("Incomplete DuckDB result row".into()));
					}
					if done != 0 {
						out.write_all(b",")?;
					}
					if *pretty {
						out.write_all(b"\n  ")?;
					}
					out.write_all(b"{")?;
					for (i, (key, cell)) in keys.iter().zip(cells).enumerate() {
						if i != 0 {
							out.write_all(b",")?;
						}
						if *pretty {
							out.write_all(b"\n    ")?;
						}
						write!(out, "{key}:{}{}", if *pretty { " " } else { "" }, cell.json())?;
					}
					if *pretty {
						out.write_all(b"\n  ")?;
					}
					out.write_all(b"}")?;
					done += 1;
				}
				if *pretty && done > 0 {
					out.write_all(b"\n")?;
				}
				out.write_all(b"]")?;
				if canceled() {
					return Err(Error::Interrupted);
				}
				Ok(done)
			},
		})
		.map_err(|e| {
			if matches!(e, Error::Interrupted) {
				None
			} else {
				Some(e.to_string())
			}
		})
	}
}

struct Cursor<'a> {
	blocks:   &'a mut Blocks,
	types:    &'a [Logical],
	row:      u64,
	end:      u64,
	loaded:   Option<(u64, RecordBatch)>,
	canceled: &'a dyn Fn() -> bool,
}
impl Iterator for Cursor<'_> {
	type Item = Result<Vec<Cell>, Error>;

	fn next(&mut self) -> Option<Self::Item> {
		if self.row >= self.end {
			return None;
		}
		let row = self.row;
		self.row += 1;
		let result = (|| {
			if (self.canceled)() {
				return Err(Error::Interrupted);
			}
			if self
				.loaded
				.as_ref()
				.is_none_or(|(start, b)| row - *start >= b.num_rows() as u64)
			{
				self.loaded = Some(self.blocks.at(row)?);
			}
			let (first, batch) = self.loaded.as_ref().expect("loaded a snapshot block");
			if batch.num_columns() != self.types.len() {
				return Err(Error::Message("DuckDB snapshot column count changed".into()));
			}
			batch
				.columns()
				.iter()
				.zip(self.types)
				.map(|(a, t)| values::cell(a, (row - *first) as usize, t))
				.collect()
		})();
		if result.is_err() {
			self.row = self.end;
		}
		Some(result)
	}
}
// Conservative O(1) payload estimate for paging byte caps without formatting
// numbers to heap Strings.
fn page_value_bytes(value: &Value) -> usize {
	match value {
		Value::Null => 0,
		Value::Integer(_) | Value::Real(_) => 16,
		Value::Text(s) => s.len(),
		Value::Blob(b) => b.len(),
	}
}

fn push_page_row(page: &mut Page, mut row: Vec<Value>, caps: PageCaps, bytes: &mut usize) -> bool {
	if caps.cell_bytes.is_some() || caps.bytes.is_some() {
		let row_index = page.rows.len() as u32;
		for (column, value) in row.iter_mut().enumerate() {
			if let Some(max_cell) = caps.cell_bytes {
				match value {
					Value::Text(s) if s.len() > max_cell => {
						let full = s.len() as u64;
						s.truncate(s.floor_char_boundary(max_cell));
						page.cut.push((row_index, column as u32, full));
					},
					Value::Blob(b) if b.len() > max_cell => {
						let full = b.len() as u64;
						b.truncate(max_cell);
						page.cut.push((row_index, column as u32, full));
					},
					_ => {},
				}
			}
			if caps.bytes.is_some() {
				*bytes = bytes.saturating_add(page_value_bytes(value));
			}
		}
	}
	page.rows.push(row);
	caps.bytes.is_some_and(|max| *bytes >= max)
}

// Heap allocation owned by `columns` (the Vec header itself is part of
// `size_of::<Snapshot>()`).
fn columns_mem_bytes(columns: &[String], cap: usize) -> u64 {
	let buf_bytes = cap.saturating_mul(size_of::<String>());
	let heap_bytes = columns
		.iter()
		.fold(0usize, |acc, name| acc.saturating_add(name.capacity()));
	buf_bytes.saturating_add(heap_bytes) as u64
}

fn spill_error(err: impl std::fmt::Display) -> String {
	format!(
		"Failed to spill DuckDB result to temporary file ({err}); the statement already executed, \
		 so check any preceding writes before retrying"
	)
}

/// Reserve original names before assigning suffixes, so x, x, x_1 keeps x_1.
fn unique_keys(columns: &[String]) -> Vec<String> {
	use std::collections::{BTreeMap, BTreeSet};
	let mut used: BTreeSet<_> = columns.iter().cloned().collect();
	let mut next = BTreeMap::new();
	columns
		.iter()
		.map(|name| {
			let suffix = next.entry(name).or_insert(0usize);
			if *suffix == 0 {
				*suffix = 1;
				return quoted(name);
			}
			loop {
				let candidate = format!("{name}_{suffix}");
				*suffix += 1;
				if used.insert(candidate.clone()) {
					return quoted(&candidate);
				}
			}
		})
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn arrow_logical_tags_preserve_bigint_extremes_decimal_scale_and_nested_unsigned() {
		let conn = duckdb::Connection::open_in_memory().unwrap();
		let tmp = tempfile::tempdir().unwrap();
		let out = tmp.path().join("result.json");
		let q = "SELECT '340282366920938463463374607431768211455'::UHUGEINT AS n,
        '-170141183460469231731687303715884105728'::HUGEINT AS n,
        7::DECIMAL(38,0) AS n, 7::HUGEINT AS small_signed, 7::UHUGEINT AS small_unsigned,
        '1.2300'::DECIMAL(38,4) AS scaled, \
		         ['340282366920938463463374607431768211455'::UHUGEINT,NULL] AS nested,
        MAP([1], ['170141183460469231731687303715884105728'::UHUGEINT]) AS m, true AS flag, 1 AS \
		         dup, 2 AS dup, NULL::UHUGEINT AS nul_u, NULL::DECIMAL(38,0) AS nul_d";
		for lossless in [false, true] {
			conn
				.execute_batch(if lossless {
					"SET arrow_lossless_conversion=true"
				} else {
					"SET arrow_lossless_conversion=false"
				})
				.unwrap();
			for limit in [0, MAX_MEM_BYTES] {
				let mut snap = Snapshot::capture(&conn, q, &AtomicBool::new(false), limit).unwrap();
				let page = snap.page(0, 1, PageCaps::default(), &|| false).unwrap();
				assert_eq!(snap.is_in_memory(), limit > 0);
				assert_eq!(page.rows[0][0], Value::Text(u128::MAX.to_string()));
				assert_eq!(page.rows[0][1], Value::Text(i128::MIN.to_string()));
				assert_eq!(page.rows[0][2], Value::Text("7".into()));
				assert_eq!(page.rows[0][3], Value::Integer(7));
				assert_eq!(page.rows[0][4], Value::Integer(7));
				assert_eq!(page.rows[0][5], Value::Text("1.2300".into()));
				assert_eq!(page.rows[0][6], Value::Text(format!("[{},null]", u128::MAX)));
				assert_eq!(page.rows[0][7], Value::Text(format!("[[1,{}]]", 1_u128 << 127)));
				assert_eq!(&page.columns[..3], ["n", "n", "n"]);
				assert_eq!(&page.columns[9..11], ["dup", "dup"]);
				assert_eq!(&page.rows[0][11..], [Value::Null, Value::Null]);
				assert_eq!(snap.export(&out, &DataFormat::Json { pretty: false }, &|| false), Ok(1));
				let json = std::fs::read_to_string(&out).unwrap();
				assert!(json.contains(&format!("\"n\":{}", u128::MAX)));
				assert!(json.contains("\"scaled\":1.2300"));
				assert!(json.contains("\"dup_1\":2"));
				assert!(json.contains("\"flag\":true"));
			}
		}
	}

	#[test]
	fn captured_extension_values_do_not_silently_lose_a_timezone_or_expose_private_bytes() {
		let conn = duckdb::Connection::open_in_memory().unwrap();
		conn.execute_batch("CREATE SEQUENCE tzseq").unwrap();
		let halt = AtomicBool::new(false);
		for lossless in [false, true] {
			conn
				.execute_batch(if lossless {
					"SET arrow_lossless_conversion=true"
				} else {
					"SET arrow_lossless_conversion=false"
				})
				.unwrap();
			for limit in [0, MAX_MEM_BYTES] {
				let mut s = Snapshot::capture(
					&conn,
					"SELECT TIMETZ '14:03:12.125+04:30',nextval('tzseq')",
					&halt,
					limit,
				)
				.unwrap();
				if lossless {
					assert_eq!(
						s.page(0, 1, PageCaps::default(), &|| false).unwrap().rows[0][0],
						Value::Text("14:03:12.125+04:30".into())
					);
				} else {
					assert!(
						matches!(s.page(0,1,PageCaps::default(),&||false),Err(Failed::Sql(e)) if e.contains("TIMETZ offset") && e.contains("not rerun"))
					);
				}
				let mut s = Snapshot::capture(
					&conn,
					"SELECT '12345678-abcd-ef34-0011-0123456789ab'::UUID,'10101'::BIT",
					&halt,
					limit,
				)
				.unwrap();
				let row = &s.page(0, 1, PageCaps::default(), &|| false).unwrap().rows[0];
				assert_eq!(row, &[
					Value::Text("12345678-abcd-ef34-0011-0123456789ab".into()),
					Value::Text("10101".into())
				]);
				let mut s = Snapshot::capture(
					&conn,
					"SELECT '12345678912345678912345678912345678912345678'::BIGNUM",
					&halt,
					limit,
				)
				.unwrap();
				assert!(
					matches!(s.page(0,1,PageCaps::default(),&||false),Err(Failed::Sql(e)) if e.contains("lossless display") && e.contains("not rerun"))
				);
			}
		}
		assert_eq!(
			conn
				.query_row("SELECT currval('tzseq')", [], |r| r.get::<_, i64>(0))
				.unwrap(),
			4
		);
	}

	#[test]
	fn temporal_boundaries_zoned_instants_and_json_special_floats_are_not_silent_losses() {
		let conn = duckdb::Connection::open_in_memory().unwrap();
		let tmp = tempfile::tempdir().unwrap();
		let out = tmp.path().join("boundary.json");
		let sql = "SELECT DATE 'infinity' AS unbounded, DATE '-infinity' AS past, TIMESTAMP \
		           'infinity' AS t, TIMESTAMP_NS '-infinity' AS nt, TIMESTAMPTZ '2026-12-29 \
		           08:15:00+08' AS instant, TIMESTAMP '2026-12-29 00:15:00' AS naive, TIME \
		           '24:00:00' AS midnight24, 'NaN'::DOUBLE AS nan, 'Infinity'::FLOAT AS pinf, \
		           '-Infinity'::DOUBLE AS ninf, NULL::DOUBLE AS unknown, [1.0, 'Infinity'::DOUBLE] \
		           AS nested";
		for limit in [0, MAX_MEM_BYTES] {
			let mut snapshot = Snapshot::capture(&conn, sql, &AtomicBool::new(false), limit).unwrap();
			let page = snapshot.page(0, 1, PageCaps::default(), &|| false).unwrap();
			assert_eq!(snapshot.export(&out, &DataFormat::Json { pretty: false }, &|| false), Ok(1));
			let doc: serde_json::Value =
				serde_json::from_slice(&std::fs::read(&out).unwrap()).unwrap();
			assert_eq!(
				doc[0],
				serde_json::json!({"unbounded":"infinity","past":"-infinity","t":"infinity","nt":"-infinity","instant":"2026-12-29 00:15:00+00:00","naive":"2026-12-29 00:15:00","midnight24":"24:00:00","nan":"NaN","pinf":"Infinity","ninf":"-Infinity","unknown":null,"nested":[1.0,"Infinity"]})
			);
			for (i, name) in ["unbounded", "past", "t", "nt", "instant", "naive", "midnight24"]
				.iter()
				.enumerate()
			{
				assert_eq!(page.rows[0][i], Value::Text(doc[0][*name].as_str().unwrap().to_owned()));
			}
		}
	}

	#[test]
	fn csv_block_writer_matches_grid_for_mixed_nullable_values_and_custom_options() {
		let conn = duckdb::Connection::open_in_memory().unwrap();
		let tmp = tempfile::tempdir().unwrap();
		let path = tmp.path().join("result.csv");
		let options = crate::csv::CsvOptions {
			header:    true,
			separator: Some(';'),
			quote:     Some('~'),
			newline:   "\r\n".into(),
		};
		let q = "SELECT i, CASE WHEN i%2=0 THEN 'a;~中' END s, (i*0.0100)::DECIMAL(38,4) AS price, \
		         '340282366920938463463374607431768211455'::UHUGEINT AS huge, TIMESTAMPTZ \
		         '2026-12-29 08:15:00+08' AS t, from_hex('0001ff') AS raw, [i, NULL] AS nested FROM \
		         range(7) t(i)";
		for limit in [0, MAX_MEM_BYTES] {
			let mut snap = Snapshot::capture(&conn, q, &AtomicBool::new(false), limit).unwrap();
			let page = snap.page(0, 7, PageCaps::default(), &|| false).unwrap();
			let mut expected = Vec::new();
			{
				let mut w = crate::csv::Writer::new(&mut expected, &options);
				w.header(&page.columns).unwrap();
				for row in &page.rows {
					let bytes: Vec<_> = row.iter().map(Value::bytes).collect();
					w.row(&bytes).unwrap();
				}
			}
			assert_eq!(snap.export(&path, &DataFormat::Csv(options.clone()), &|| false), Ok(7));
			assert_eq!(std::fs::read(&path).unwrap(), expected);
		}
	}

	#[test]
	fn opaque_variant_is_refused_without_replaying_or_publishing_a_snapshot() {
		// duckdb-rs rejects VARIANT at stream initialization, before Tern gets
		// any Arrow batch, and checks DML RETURNING metadata before the write.
		for budget in [MAX_MEM_BYTES, 0] {
			let conn = duckdb::Connection::open_in_memory().unwrap();
			conn
				.execute_batch(
					"CREATE SEQUENCE v_seen; SELECT nextval('v_seen'); CREATE TABLE ledger(id INTEGER);",
				)
				.unwrap();
			let sql = "SELECT ({'n':nextval('v_seen')})::VARIANT AS v";
			let err = Snapshot::capture(&conn, sql, &AtomicBool::new(false), budget)
				.err()
				.expect("VARIANT must not yield a misleading snapshot");
			assert!(err.contains("Variant") && err.contains("not rerun"), "{err}");
			let observed = conn
				.query_row("SELECT currval('v_seen')", [], |r| r.get::<_, i64>(0))
				.unwrap();
			assert!((1..=2).contains(&observed), "sequence was replayed: {observed}");
			let write = "INSERT INTO ledger VALUES (9) RETURNING ({'n':id})::VARIANT";
			assert!(Snapshot::capture(&conn, write, &AtomicBool::new(false), budget).is_err());
			assert_eq!(
				conn
					.query_row("SELECT count(*) FROM ledger", [], |r| r.get::<_, i64>(0))
					.unwrap(),
				0
			);
		}
	}

	#[test]
	fn grid_decimal_display_matches_typed_export_for_sign_scale_and_null() {
		let conn = duckdb::Connection::open_in_memory().unwrap();
		let sql = "SELECT -0.0001::DECIMAL(8,4) AS a, 0::DECIMAL(8,4) AS b, \
		           -12345.6700::DECIMAL(18,4) AS c, \
		           99999999999999999999999999999999999999::DECIMAL(38,0) AS d, NULL::DECIMAL(10,2) \
		           AS e, DATE '1970-01-01' AS f";
		for limit in [0, MAX_MEM_BYTES] {
			let mut snap = Snapshot::capture(&conn, sql, &AtomicBool::new(false), limit).unwrap();
			let fast = snap.page(0, 1, PageCaps::default(), &|| false).unwrap();
			let (_, b) = snap.blocks.at(0).unwrap();
			let typed = b
				.columns()
				.iter()
				.zip(&snap.logical)
				.map(|(a, t)| values::cell(a, 0, t).unwrap().grid())
				.collect::<Vec<_>>();
			assert_eq!(fast.rows[0], typed);
			assert_eq!(typed[0], Value::Text("-0.0001".into()));
			assert_eq!(typed[1], Value::Text("0.0000".into()));
			assert_eq!(typed[2], Value::Text("-12345.6700".into()));
			assert_eq!(typed[4], Value::Null);
		}
	}

	#[test]
	fn explicit_cancel_never_replays_a_write_or_publishes_a_snapshot() {
		let conn = duckdb::Connection::open_in_memory().unwrap();
		conn
			.execute_batch("CREATE TABLE written(i BIGINT)")
			.unwrap();
		let sql = "WITH ins AS (INSERT INTO written VALUES (1),(2) RETURNING i) SELECT i FROM ins";
		let cancelled = AtomicBool::new(true);
		assert!(Snapshot::capture(&conn, sql, &cancelled, MAX_MEM_BYTES).is_err());
		let count = || {
			conn
				.query_row("SELECT count(*) FROM written", [], |r| r.get::<_, i64>(0))
				.unwrap()
		};
		assert_eq!(count(), 0);
		cancelled.store(false, Ordering::Relaxed);
		let e = Snapshot::capture_with(
			&conn,
			sql,
			&cancelled,
			CaptureLimits { max_mem_bytes: 0, max_mem_rows: 0, max_disk_bytes: MAX_DISK_BYTES },
			|| {
				cancelled.store(true, Ordering::Relaxed);
				tempfile::tempfile()
			},
		)
		.err()
		.unwrap();
		assert!(e.contains("Stopped") && e.contains("check any preceding writes"), "{e}");
		// The engine owns the transaction outcome at the interrupt boundary;
		// never imply rollback, never run this writer a second time.
		assert!(matches!(count(), 0 | 2));
		conn
			.execute_batch("INSERT INTO written VALUES (3)")
			.unwrap();
		assert_eq!(
			conn
				.query_row("SELECT count(*) FROM written WHERE i=3", [], |r| r.get::<_, i64>(0))
				.unwrap(),
			1
		);
	}

	#[test]
	fn irregular_batch_boundaries_use_absolute_row_offsets_in_memory_and_ipc() {
		use std::sync::Arc;

		use arrow_array::Int64Array;
		use arrow_schema::{DataType, Field, Schema};
		let schema = Arc::new(Schema::new(vec![Field::new("id", DataType::Int64, false)]));
		let conn = duckdb::Connection::open_in_memory().unwrap();
		for disk in [false, true] {
			let mut blocks = Blocks::new();
			for (i, ids) in [vec![0i64, 1, 2], vec![3], vec![4, 5, 6, 7]]
				.into_iter()
				.enumerate()
			{
				if disk && i == 1 {
					assert!(
						blocks
							.spill(tempfile::tempfile().unwrap(), MAX_DISK_BYTES, MAX_MEM_BYTES, &|| false)
							.unwrap()
					);
				}
				let b =
					RecordBatch::try_new(schema.clone(), vec![Arc::new(Int64Array::from(ids))]).unwrap();
				assert!(blocks.append(b, &|| false).unwrap());
			}
			let stmt = conn.prepare("SELECT 0::BIGINT AS id").unwrap();
			let mut snap = Snapshot {
				columns: vec!["id".into()],
				rows: blocks.rows,
				truncated: false,
				logical: vec![Logical::from_handle(stmt.column_logical_type(0))],
				meta_bytes: 0,
				blocks,
			};
			let p = snap.page(2, 3, PageCaps::default(), &|| false).unwrap();
			assert_eq!(p.start, 2);
			assert!(!p.end);
			assert_eq!(p.rows, (2..=4).map(|i| vec![Value::Integer(i)]).collect::<Vec<_>>());
			assert_eq!(
				snap
					.page(7, 3, PageCaps::default(), &|| false)
					.unwrap()
					.rows,
				vec![vec![Value::Integer(7)]]
			);
		}
	}

	#[test]
	fn truncated_ipc_spill_is_bounded_exports_nothing_and_does_not_repeat_or_short_circuit_sql() {
		let conn = duckdb::Connection::open_in_memory().unwrap();
		conn
			.execute_batch("SET threads=1; CREATE SEQUENCE probe START 1")
			.unwrap();
		let mut s = Snapshot::capture_with(
			&conn,
			"SELECT nextval('probe') AS n FROM range(10000)",
			&AtomicBool::new(false),
			CaptureLimits { max_mem_bytes: 0, max_mem_rows: 0, max_disk_bytes: 5000 },
			tempfile::tempfile,
		)
		.unwrap();
		assert!(s.truncated);
		assert!(s.rows > 0 && s.rows < 10000);
		assert!(s.blocks.disk_bytes() <= 5000);
		assert_eq!(
			s.page(s.rows - 1, 1, PageCaps::default(), &|| false)
				.unwrap()
				.rows[0][0],
			Value::Integer(s.rows as i64)
		);
		assert_eq!(s.page(0, 1, PageCaps::default(), &|| true), Err(Failed::Stale));
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("no_partial.json");
		assert!(
			s.export(&path, &DataFormat::Json { pretty: false }, &|| false)
				.is_err()
		);
		assert!(!path.exists());
		assert_eq!(
			conn
				.query_row("SELECT currval('probe')", [], |r| r.get::<_, i64>(0))
				.unwrap(),
			10000
		);
	}
	#[test]
	fn post_start_engine_errors_do_not_publish_a_complete_or_truncated_snapshot() {
		let conn = duckdb::Connection::open_in_memory().unwrap();
		let e = Snapshot::capture_with(
			&conn,
			"SELECT CASE WHEN i>5000 THEN error('deliberate late row') ELSE i END FROM range(10000) \
			 t(i)",
			&AtomicBool::new(false),
			CaptureLimits { max_mem_bytes: 0, max_mem_rows: 0, max_disk_bytes: 5000 },
			tempfile::tempfile,
		)
		.err()
		.unwrap();
		assert!(e.contains("deliberate late row"), "{e}");
	}

	#[test]
	fn mid_write_disk_error_leaves_transaction_control_and_does_not_replay() {
		let conn = duckdb::Connection::open_in_memory().unwrap();
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("readonly.bin");
		std::fs::write(&path, b"untouched").unwrap();
		conn
			.execute_batch(
				"CREATE TABLE ledger(id BIGINT); CREATE SEQUENCE posting; BEGIN TRANSACTION",
			)
			.unwrap();
		let err = Snapshot::capture_with(
			&conn,
			"WITH writes AS (INSERT INTO ledger VALUES(nextval('posting')) RETURNING id) SELECT id \
			 FROM writes",
			&AtomicBool::new(false),
			CaptureLimits { max_mem_bytes: 0, max_mem_rows: 0, max_disk_bytes: MAX_DISK_BYTES },
			|| File::open(&path),
		)
		.err()
		.expect("IPC write must fail on a read-only file handle");
		assert!(err.contains("spill") && err.contains("before retrying"), "{err}");
		assert_eq!(std::fs::read(path).unwrap(), b"untouched");
		assert_eq!(
			conn
				.query_row("SELECT count(*) FROM ledger", [], |r| r.get::<_, i64>(0))
				.unwrap(),
			1
		);
		assert_eq!(
			conn
				.query_row("SELECT currval('posting')", [], |r| r.get::<_, i64>(0))
				.unwrap(),
			1
		);
		conn.execute_batch("ROLLBACK").unwrap();
		assert_eq!(
			conn
				.query_row("SELECT count(*) FROM ledger", [], |r| r.get::<_, i64>(0))
				.unwrap(),
			0
		);
	}

	#[test]
	fn late_export_error_preserves_existing_file_and_releases_spill_on_drop() {
		let conn = duckdb::Connection::open_in_memory().unwrap();
		let dir = tempfile::tempdir().unwrap();
		let scratch = tempfile::tempdir().unwrap();
		let out = dir.path().join("saved.json");
		std::fs::write(&out, b"previous complete export").unwrap();
		for memory in [true, false] {
			let mut s = Snapshot::capture_with(
				&conn,
				"SELECT CASE WHEN i=999 THEN TIMETZ '00:00:00+01:00' END AS t FROM range(1000) t(i)",
				&AtomicBool::new(false),
				CaptureLimits {
					max_mem_bytes:  MAX_MEM_BYTES,
					max_mem_rows:   if memory { 1000 } else { 0 },
					max_disk_bytes: MAX_DISK_BYTES,
				},
				|| tempfile::tempfile_in(scratch.path()),
			)
			.unwrap();
			assert_eq!(s.is_in_memory(), memory);
			assert_eq!(s.page(0, 1, PageCaps::default(), &|| false).unwrap().rows[0][0], Value::Null);
			for fmt in [DataFormat::Json { pretty: false }, DataFormat::Csv(Default::default())] {
				assert!(s.export(&out, &fmt, &|| false).is_err());
				assert_eq!(std::fs::read(&out).unwrap(), b"previous complete export");
				assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
				let ticks = std::cell::Cell::new(0);
				assert_eq!(
					s.export(&out, &fmt, &|| {
						ticks.set(ticks.get() + 1);
						ticks.get() > 10
					}),
					Err(None)
				);
				assert_eq!(std::fs::read(&out).unwrap(), b"previous complete export");
				assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
			}
			drop(s);
			assert_eq!(std::fs::read_dir(scratch.path()).unwrap().count(), 0);
		}
	}

	#[test]
	fn captured_json_keeps_duplicates_exact_numbers_and_nested_values() {
		let conn = duckdb::Connection::open_in_memory().unwrap();
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("out.json");
		let halt = AtomicBool::new(false);
		let sql = "SELECT 1 AS x, true AS x, 3 AS x_1,
			 12345678901234567890.12::DECIMAL(22,2) AS price,
			 [1, NULL, 3] AS items, {'k': 'hi'} AS obj, 'hello' AS msg";
		let mut mem = Snapshot::capture(&conn, sql, &halt, MAX_MEM_BYTES).unwrap();
		assert!(mem.is_in_memory());
		let mut disk = Snapshot::capture(&conn, sql, &halt, 0).unwrap();
		assert!(!disk.is_in_memory());
		for pretty in [true, false] {
			assert_eq!(mem.export(&path, &DataFormat::Json { pretty }, &|| false), Ok(1));
			let mem_text = std::fs::read_to_string(&path).unwrap();
			assert_eq!(disk.export(&path, &DataFormat::Json { pretty }, &|| false), Ok(1));
			let disk_text = std::fs::read_to_string(&path).unwrap();
			assert_eq!(mem_text, disk_text);
			assert!(mem_text.contains("12345678901234567890.12"));
			let json: serde_json::Value = serde_json::from_str(&mem_text).unwrap();
			let row = &json[0];
			assert_eq!(row["x"], 1);
			assert_eq!(row["x_2"], true);
			assert_eq!(row["x_1"], 3);
			assert_eq!(row["items"], serde_json::json!([1, null, 3]));
			assert_eq!(row["obj"]["k"], "hi");
			assert_eq!(row["msg"], "hello");
		}
	}

	#[test]
	fn small_result_stays_in_memory_without_creating_spill_file() {
		let conn = duckdb::Connection::open_in_memory().unwrap();
		let mut s = Snapshot::capture_with(
			&conn,
			"SELECT i, 'row_' || i AS label FROM range(10) t(i)",
			&AtomicBool::new(false),
			CaptureLimits {
				max_mem_bytes:  MAX_MEM_BYTES,
				max_mem_rows:   MAX_MEM_ROWS,
				max_disk_bytes: MAX_DISK_BYTES,
			},
			|| panic!("small result must not create a temporary spill file"),
		)
		.unwrap();
		assert!(s.is_in_memory());
		assert_eq!(s.rows, 10);
		assert!(s.memory_bytes() > 0);
		let page = s.page(3, 4, PageCaps::default(), &|| false).unwrap();
		assert_eq!(page.rows.len(), 4);
		assert_eq!(page.rows[0], vec![Value::Integer(3), Value::Text("row_3".into())]);
		assert!(!page.end);
	}

	#[test]
	fn row_threshold_spills_to_disk_and_pages_across_stride() {
		let conn = duckdb::Connection::open_in_memory().unwrap();
		let mut s = Snapshot::capture_with(
			&conn,
			"SELECT i, 'v' || i AS label FROM range(2500) t(i)",
			&AtomicBool::new(false),
			CaptureLimits {
				max_mem_bytes:  MAX_MEM_BYTES,
				max_mem_rows:   1500,
				max_disk_bytes: MAX_DISK_BYTES,
			},
			tempfile::tempfile,
		)
		.unwrap();
		assert!(!s.is_in_memory());
		assert!(s.memory_bytes() > 0);
		assert!(s.total_bytes() > s.memory_bytes());
		assert_eq!(s.rows, 2500);
		let page = s.page(1505, 5, PageCaps::default(), &|| false).unwrap();
		assert_eq!(page.rows[0], vec![Value::Integer(1505), Value::Text("v1505".into())]);
		assert!(!page.end);
		let last = s.page(2499, 5, PageCaps::default(), &|| false).unwrap();
		assert_eq!(last.rows.len(), 1);
		assert_eq!(last.rows[0], vec![Value::Integer(2499), Value::Text("v2499".into())]);
		assert!(last.end);
	}

	#[test]
	fn memory_byte_threshold_counts_heap_allocations_and_spills() {
		let conn = duckdb::Connection::open_in_memory().unwrap();
		let mut s = Snapshot::capture_with(
			&conn,
			"SELECT i, repeat('a', 4096) AS payload FROM range(6) t(i)",
			&AtomicBool::new(false),
			CaptureLimits {
				max_mem_bytes:  16 * 1024,
				max_mem_rows:   MAX_MEM_ROWS,
				max_disk_bytes: MAX_DISK_BYTES,
			},
			tempfile::tempfile,
		)
		.unwrap();
		assert!(!s.is_in_memory());
		assert_eq!(s.rows, 6);
		let page = s.page(5, 1, PageCaps::default(), &|| false).unwrap();
		assert_eq!(page.rows[0][0], Value::Integer(5));
		assert!(page.end);
	}

	#[test]
	fn wide_numeric_page_respects_byte_cap() {
		let conn = duckdb::Connection::open_in_memory().unwrap();
		let cols: Vec<_> = (0..30)
			.map(|c| format!("(i * 1000000000 + {c}) AS c{c}"))
			.collect();
		let sql = format!("SELECT {} FROM range(200) t(i)", cols.join(", "));
		let halt = AtomicBool::new(false);
		let mut s = Snapshot::capture(&conn, &sql, &halt, MAX_MEM_BYTES).unwrap();
		assert!(s.is_in_memory());
		let caps = PageCaps { bytes: Some(8 * 1024), ..PageCaps::default() };
		let mut start = 0u64;
		let mut pages = 0u64;
		loop {
			let page = s.page(start, 200, caps, &|| false).unwrap();
			assert!(!page.rows.is_empty());
			assert_eq!(page.rows[0][0], Value::Integer((start * 1_000_000_000) as i64));
			start += page.rows.len() as u64;
			pages += 1;
			if page.end {
				break;
			}
		}
		assert_eq!(start, 200);
		assert!(pages > 1);
	}

	#[test]
	fn spill_failure_reports_execution_without_retrying_dml() {
		let conn = duckdb::Connection::open_in_memory().unwrap();
		conn.execute_batch("CREATE TABLE probe(i INT)").unwrap();
		let err = Snapshot::capture_with(
			&conn,
			"WITH ins AS (INSERT INTO probe VALUES (7), (8) RETURNING i) SELECT i FROM ins",
			&AtomicBool::new(false),
			CaptureLimits {
				max_mem_bytes:  MAX_MEM_BYTES,
				max_mem_rows:   1,
				max_disk_bytes: MAX_DISK_BYTES,
			},
			|| Err(std::io::Error::other("disk full")),
		)
		.err()
		.expect("spill failure must return an error");
		assert!(err.contains("already executed"), "unexpected error: {err}");
		assert!(
			err.contains("check any preceding writes before retrying"),
			"unexpected error: {err}"
		);
		let inserted: i64 = conn
			.query_row("SELECT count(*) FROM probe", [], |r| r.get(0))
			.unwrap();
		assert_eq!(inserted, 2);
	}
}

#[cfg(test)]
mod volume {
	use std::time::Instant;

	use super::*;

	fn percentile(samples: &mut [f64], p: f64) -> f64 {
		samples.sort_by(f64::total_cmp);
		let idx = ((samples.len().saturating_sub(1)) as f64 * p).round() as usize;
		samples[idx.min(samples.len() - 1)]
	}

	fn wide_sql(cols: usize, rows: u64) -> String {
		let exprs: Vec<_> = (0..cols)
			.map(|c| match c % 4 {
				0 => format!("i + {c} AS n{c}"),
				1 => format!("(i * 0.01 + {c})::DECIMAL(18,2) AS d{c}"),
				2 => format!("'dealer_' || ((i + {c}) % 5000) AS s{c}"),
				_ => format!("DATE '2025-01-01' + ((i + {c}) % 365)::INT AS dt{c}"),
			})
			.collect();
		format!("SELECT {} FROM range({rows}) t(i)", exprs.join(", "))
	}

	// Explicit opt-in for the largest captures so normal local tests stay small.
	#[test]
	#[ignore = "large snapshot regression"]
	fn capture_and_seek_large_results() {
		let conn = duckdb::Connection::open_in_memory().unwrap();
		let halt = AtomicBool::new(false);
		for n in [1_000_000u64, 5_000_000, 10_000_000] {
			let sql = format!("SELECT i, i % 1000 AS dealer, i * 0.01 AS amount FROM range({n}) t(i)");
			let mut s = Snapshot::capture(&conn, &sql, &halt, MAX_MEM_BYTES).unwrap();
			assert_eq!(s.rows, n);
			assert!(!s.truncated);
			for start in [0, n / 2, n - 1] {
				let page = s.page(start, 1, PageCaps::default(), &|| false).unwrap();
				assert_eq!(page.rows[0][0], Value::Integer(start as i64));
				assert_eq!(page.end, start == n - 1);
			}
		}
	}

	// Run with: cargo test -p stencil-db --lib -- --ignored
	// benchmark_snapshot_scales --nocapture
	#[test]
	#[ignore = "snapshot benchmark"]
	fn benchmark_snapshot_scales() {
		let conn = duckdb::Connection::open_in_memory().unwrap();
		let halt = AtomicBool::new(false);
		let cases = [
			("narrow_3c", 100u64, 5usize, wide_sql(3, 100)),
			("narrow_3c", 1_000, 5, wide_sql(3, 1_000)),
			("narrow_3c", 10_000, 5, wide_sql(3, 10_000)),
			("narrow_3c", 20_001, 5, wide_sql(3, 20_001)),
			("mixed_30c", 10_000, 3, wide_sql(30, 10_000)),
			("mixed_30c", 20_001, 3, wide_sql(30, 20_001)),
			("mixed_30c", 100_000, 3, wide_sql(30, 100_000)),
			("wide_100c", 1_000, 3, wide_sql(100, 1_000)),
			(
				"strings",
				10_000,
				3,
				"SELECT i, 'DEALER-' || (i % 5000) AS dealer, 'CONTRACT-2026-' || lpad(i::VARCHAR, \
				 10, '0') AS contract, repeat('memo ', 12) AS remark FROM range(10000) t(i)"
					.into(),
			),
			(
				"money",
				10_000,
				3,
				"SELECT i, (i * 1234.56)::DECIMAL(22,2) AS amt, (i * 0.13)::DECIMAL(22,2) AS tax, \
				 DATE '2026-01-01' + (i % 365)::INT AS biz_date FROM range(10000) t(i)"
					.into(),
			),
			("narrow_3c", 1_000_000, 2, wide_sql(3, 1_000_000)),
			("narrow_3c", 10_000_000, 1, wide_sql(3, 10_000_000)),
		];
		let acceptance = std::env::var_os("TERN_BENCH_ACCEPTANCE").is_some();
		for (label, n, mut runs, sql) in cases {
			if acceptance {
				runs = match (label, n) {
					("narrow_3c", 100) => 9,
					("narrow_3c", 10_000) => 7,
					("narrow_3c", 1_000_000) => 5,
					("narrow_3c", 10_000_000) => 3,
					("mixed_30c", 100_000) => 5,
					_ => continue,
				};
			}
			// Warmup one run before timing.
			let _ = Snapshot::capture(&conn, &sql, &halt, MAX_MEM_BYTES).unwrap();
			let mut cap_ms = Vec::with_capacity(runs);
			let mut first_us = Vec::with_capacity(runs);
			let mut mid_us = Vec::with_capacity(runs);
			let mut last_mem = 0u64;
			let mut last_disk = 0u64;
			let mut mode = "";
			for _ in 0..runs {
				let t0 = Instant::now();
				let mut s = Snapshot::capture(&conn, &sql, &halt, MAX_MEM_BYTES).unwrap();
				cap_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
				assert_eq!(s.rows, n);
				assert!(!s.truncated);

				let t1 = Instant::now();
				let first = s.page(0, 200, PageCaps::default(), &|| false).unwrap();
				first_us.push(t1.elapsed().as_secs_f64() * 1_000_000.0);
				assert_eq!(first.rows[0][0], Value::Integer(0));

				let t2 = Instant::now();
				let mid = s.page(n / 2, 200, PageCaps::default(), &|| false).unwrap();
				mid_us.push(t2.elapsed().as_secs_f64() * 1_000_000.0);
				assert_eq!(mid.rows[0][0], Value::Integer((n / 2) as i64));

				last_mem = s.memory_bytes();
				last_disk = s.total_bytes().saturating_sub(last_mem);
				mode = if s.is_in_memory() { "mem" } else { "disk" };
			}
			let cap_p50 = percentile(&mut cap_ms, 0.50);
			let cap_p95 = percentile(&mut cap_ms, 0.95);
			let f_p50 = percentile(&mut first_us, 0.50);
			let m_p50 = percentile(&mut mid_us, 0.50);
			eprintln!(
				"{label:<10} rows={n:>10} mode={mode:<4} cap_p50={cap_p50:>8.2}ms \
				 cap_p95={cap_p95:>8.2}ms first_p50={f_p50:>8.1}us mid_p50={m_p50:>8.1}us \
				 mem={last_mem:>10} disk={last_disk:>10}"
			);
		}
	}

	#[test]
	#[ignore = "scattered deep-page latency distribution, 10M rows"]
	fn benchmark_ten_million_deep_pages() {
		let conn = duckdb::Connection::open_in_memory().unwrap();
		let mut s =
			Snapshot::capture(&conn, &wide_sql(3, 10_000_000), &AtomicBool::new(false), MAX_MEM_BYTES)
				.unwrap();
		assert_eq!(s.rows, 10_000_000);
		assert!(!s.truncated);
		let mut us = Vec::new();
		for i in 0..61u64 {
			// The midpoint first, then distinct ranges across the central 2M rows.
			let at = 4_000_000 + (1_000_000 + i * 32_789) % 2_000_000;
			let t = Instant::now();
			let page = s.page(at, 200, PageCaps::default(), &|| false).unwrap();
			us.push(t.elapsed().as_secs_f64() * 1e6);
			assert_eq!(page.rows.len(), 200);
			for (j, row) in page.rows.iter().enumerate() {
				assert_eq!(row[0], Value::Integer((at + j as u64) as i64));
			}
		}
		let first = us[0];
		eprintln!(
			"10M central 61x200: midpoint_us={first:.1} p50_us={:.1} p95_us={:.1} max_us={:.1}",
			percentile(&mut us, 0.5),
			percentile(&mut us, 0.95),
			percentile(&mut us, 1.0)
		);
	}

	/// Local or CI opt-in: file-backed synthetic database, first visits to
	/// scattered pages, and a fully checked CSV export. Timing is diagnostic,
	/// not asserted.
	#[test]
	#[ignore = "file-backed result and export acceptance"]
	fn benchmark_file_backed_pages_and_csv() {
		use std::io::{BufRead as _, BufReader};
		const N: u64 = 831_039;
		let tmp = tempfile::tempdir().unwrap();
		let db = tmp.path().join("fixture.duckdb");
		{
			let conn = duckdb::Connection::open(&db).unwrap();
			conn
				.execute_batch(&format!(
					"SET threads=1; CREATE TABLE ledger AS SELECT i, (i*.05)::DECIMAL(18,2) AS amount, \
					 'dealer-'||(i%100) AS dealer FROM range({N}) t(i)"
				))
				.unwrap();
		}
		let conn = duckdb::Connection::open_with_flags(
			&db,
			duckdb::Config::default()
				.access_mode(duckdb::AccessMode::ReadOnly)
				.unwrap(),
		)
		.unwrap();
		let start = Instant::now();
		let mut s = Snapshot::capture(
			&conn,
			"SELECT i,amount,dealer FROM ledger ORDER BY i",
			&AtomicBool::new(false),
			MAX_MEM_BYTES,
		)
		.unwrap();
		let capture_ms = start.elapsed().as_secs_f64() * 1000.0;
		assert_eq!(s.rows, N);
		assert!(!s.truncated && !s.is_in_memory());
		let mut timings = Vec::new();
		for i in 0..61 {
			let offset = (i * 123_457 + 10_001) % (N - 200);
			let t = Instant::now();
			let page = s.page(offset, 200, PageCaps::default(), &|| false).unwrap();
			timings.push(t.elapsed().as_secs_f64() * 1e6);
			assert_eq!(page.rows.len(), 200);
			for (idx, row) in page.rows.iter().enumerate() {
				let k = offset + idx as u64;
				assert_eq!(row[0], Value::Integer(k as i64));
				assert_eq!(row[1], Value::Text(format!("{}.{:02}", k * 5 / 100, k * 5 % 100)));
				assert_eq!(row[2], Value::Text(format!("dealer-{}", k % 100)));
			}
		}
		let path = tmp.path().join("result.csv");
		let t = Instant::now();
		assert_eq!(s.export(&path, &DataFormat::Csv(Default::default()), &|| false), Ok(N));
		let export_s = t.elapsed().as_secs_f64();
		let bytes = path.metadata().unwrap().len();
		let mut lines = BufReader::new(File::open(&path).unwrap()).lines();
		assert_eq!(lines.next().unwrap().unwrap(), "i,amount,dealer");
		for k in 0..N {
			assert_eq!(
				lines.next().unwrap().unwrap(),
				format!("{k},{}.{:02},dealer-{}", k * 5 / 100, k * 5 % 100, k % 100)
			);
		}
		assert!(lines.next().is_none());
		eprintln!(
			"file-backed: rows={N} capture_ms={capture_ms:.2} page_p50_us={:.1} page_p95_us={:.1} \
			 csv_s={export_s:.3} csv_bytes={bytes} spill_bytes={}",
			percentile(&mut timings, 0.5),
			percentile(&mut timings, 0.95),
			s.total_bytes() - s.memory_bytes()
		);
	}

	// Run with: cargo test -p stencil-db --lib -- --ignored
	// benchmark_capture_breakdown --nocapture
	#[test]
	#[ignore = "snapshot benchmark"]
	fn benchmark_capture_breakdown() {
		let conn = duckdb::Connection::open_in_memory().unwrap();
		let sql = wide_sql(30, 100_000);
		let mut stmt = conn.prepare(&sql).unwrap();

		let t_query = Instant::now();
		let mut source = stmt.query([]).unwrap();
		let n_cols = source.as_ref().unwrap().column_count();
		let mut raw_rows = 0u64;
		while source.next().unwrap().is_some() {
			raw_rows += 1;
		}
		let query_ms = t_query.elapsed().as_secs_f64() * 1000.0;
		assert_eq!(raw_rows, 100_000);

		let t_cell = Instant::now();
		let mut source = stmt.query([]).unwrap();
		let mut cells: Vec<Vec<Cell>> = Vec::with_capacity(100_000);
		while let Some(row) = source.next().unwrap() {
			let vals = (0..n_cols)
				.map(|i| Cell::capture(row.get_ref(i).unwrap()))
				.collect();
			cells.push(vals);
		}
		let query_plus_cell_ms = t_cell.elapsed().as_secs_f64() * 1000.0;

		let t_encode = Instant::now();
		let mut encoded_rows = Vec::with_capacity(cells.len());
		for row in &cells {
			encoded_rows.push(postcard::to_allocvec(row).unwrap());
		}
		let postcard_ms = t_encode.elapsed().as_secs_f64() * 1000.0;

		let t_write = Instant::now();
		let mut writer = BufWriter::new(tempfile::tempfile().unwrap());
		for buf in &encoded_rows {
			writer.write_all(&(buf.len() as u32).to_le_bytes()).unwrap();
			writer.write_all(buf).unwrap();
		}
		writer.flush().unwrap();
		let disk_write_ms = t_write.elapsed().as_secs_f64() * 1000.0;

		eprintln!(
			"breakdown(30c x 100k): duckdb_query={query_ms:.2}ms cell_convert={:.2}ms \
			 postcard={postcard_ms:.2}ms disk_write={disk_write_ms:.2}ms",
			(query_plus_cell_ms - query_ms).max(0.0)
		);

		// This is a *different, synthetic test execution*, never a retry of a UI
		// query. Separate actual cursor/engine+Arrow fetch time from indexed IPC
		// output and a cold 200-row page. I/O below is buffered, not fsync
		// latency.
		let start = Instant::now();
		let mut stmt = conn.prepare(&sql).unwrap();
		let schema = stmt.stream_arrow([]).unwrap().get_schema();
		let types = (0..stmt.column_count())
			.map(|i| Logical::from_handle(stmt.column_logical_type(i)))
			.collect::<Vec<_>>();
		let setup = start.elapsed();
		let mut blocks = Blocks::new();
		blocks
			.spill(tempfile::tempfile().unwrap(), MAX_DISK_BYTES, MAX_MEM_BYTES, &|| false)
			.unwrap();
		let mut fetch = std::time::Duration::ZERO;
		let mut write = std::time::Duration::ZERO;
		loop {
			let t = Instant::now();
			let chunk = stmt.step().unwrap();
			fetch += t.elapsed();
			let Some(chunk) = chunk else {
				break;
			};
			let t = Instant::now();
			let batch = RecordBatch::try_new(schema.clone(), chunk.columns().to_vec()).unwrap();
			assert!(blocks.append(batch, &|| false).unwrap());
			write += t.elapsed();
		}
		assert_eq!(blocks.rows, 100_000);
		let mut snap = Snapshot {
			columns: schema.fields().iter().map(|f| f.name().clone()).collect(),
			rows: blocks.rows,
			logical: types,
			meta_bytes: 0,
			truncated: false,
			blocks,
		};
		let t = Instant::now();
		let page = snap
			.page(50_000, 200, PageCaps::default(), &|| false)
			.unwrap();
		let page_time = t.elapsed();
		assert_eq!(page.rows.len(), 200);
		assert_eq!(page.rows[0][0], Value::Integer(50_000));
		eprintln!(
			"arrow_stages(30c x 100k): duckdb_query={:.2}ms (prepare+start={:.2}ms, \
			 fetch_incl_arrow={:.2}ms); indexed_ipc_buffered={:.2}ms; middle_200={:.1}us",
			(setup + fetch).as_secs_f64() * 1000.0,
			setup.as_secs_f64() * 1000.0,
			fetch.as_secs_f64() * 1000.0,
			write.as_secs_f64() * 1000.0,
			page_time.as_secs_f64() * 1e6
		);
	}
}
