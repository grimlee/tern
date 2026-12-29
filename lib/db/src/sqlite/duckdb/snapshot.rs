//! Materialized DuckDB Execute results. Paging or exporting a captured result
//! must never run the user's statement again (SELECT can have side effects).
//! Small results stay in memory as typed `Cell` rows; once a snapshot exceeds
//! its memory or row budget (or the connection memory budget), it spills to an
//! anonymous temporary file owned by this connection and removed on
//! close/eviction.
use std::{
	fs::File,
	io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write},
	mem::size_of,
	sync::atomic::{AtomicBool, Ordering},
};

use super::cell::{Cell, quoted};
use crate::sqlite::{
	Error, Value, export,
	export::DataFormat,
	ops::{Failed, Page, PageCaps},
};

const STRIDE: u64 = 1024;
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

enum Storage {
	Memory { rows: Vec<Vec<Cell>>, bytes: u64 },
	Disk { offsets: Vec<u64>, file: File, bytes: u64 },
}

pub(super) struct Snapshot {
	pub(super) columns:   Vec<String>,
	pub(super) rows:      u64,
	pub(super) truncated: bool,
	storage:              Storage,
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
		let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
		let mut source = stmt.query([]).map_err(|e| e.to_string())?;
		let prepared = source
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
		let base_bytes =
			(size_of::<Self>() as u64).saturating_add(columns_mem_bytes(&columns, columns.capacity()));
		let mut mem_rows: Vec<Vec<Cell>> = Vec::new();
		let mut mem_bytes = 0u64;
		let mut disk: Option<DiskWriter> = None;
		let mut truncated = false;
		while let Some(row) = source.next().map_err(|e| e.to_string())? {
			if halt.load(Ordering::Relaxed) {
				return Err(String::from(
					"Stopped while capturing DuckDB result; check any preceding writes before retrying",
				));
			}
			let values = (0..n)
				.map(|i| row.get_ref(i).map(Cell::capture).map_err(|e| e.to_string()))
				.collect::<Result<Vec<_>, _>>()?;
			if let Some(writer) = disk.as_mut() {
				if !writer.write_row(&values)? {
					truncated = true;
					break;
				}
				continue;
			}
			let row_bytes = row_mem_bytes(&values, values.capacity());
			// Account for outer Vec reallocation growth before pushing.
			let next_cap = if mem_rows.len() == mem_rows.capacity() {
				mem_rows.capacity().saturating_mul(2).max(4)
			} else {
				mem_rows.capacity()
			};
			let outer_slack = next_cap
				.saturating_sub(mem_rows.len())
				.saturating_mul(size_of::<Vec<Cell>>()) as u64;
			let projected = base_bytes
				.saturating_add(mem_bytes)
				.saturating_add(outer_slack)
				.saturating_add(row_bytes);
			let over_rows = mem_rows.len() as u64 >= limits.max_mem_rows;
			let over_mem = projected > limits.max_mem_bytes;
			if over_rows || over_mem {
				let file = create_spill().map_err(spill_error)?;
				let mut writer = DiskWriter::new(file, limits.max_disk_bytes);
				for buffered in mem_rows.drain(..) {
					if halt.load(Ordering::Relaxed) {
						return Err(String::from(
							"Stopped while capturing DuckDB result; check any preceding writes before \
							 retrying",
						));
					}
					if !writer.write_row(&buffered)? {
						truncated = true;
						break;
					}
				}
				if truncated || !writer.write_row(&values)? {
					truncated = true;
					disk = Some(writer);
					break;
				}
				disk = Some(writer);
				continue;
			}
			mem_bytes = mem_bytes.saturating_add(row_bytes);
			mem_rows.push(values);
		}
		if let Some(writer) = disk {
			let rows = writer.rows;
			let storage = writer.finish()?;
			Ok(Self { columns, rows, truncated, storage })
		} else {
			let rows = mem_rows.len() as u64;
			Ok(Self {
				columns,
				rows,
				truncated,
				storage: Storage::Memory { rows: mem_rows, bytes: mem_bytes },
			})
		}
	}

	pub(super) fn memory_bytes(&self) -> u64 {
		let base = (size_of::<Self>() as u64)
			.saturating_add(columns_mem_bytes(&self.columns, self.columns.capacity()));
		let storage_mem = match &self.storage {
			Storage::Memory { rows, bytes } => {
				let slack = rows
					.capacity()
					.saturating_sub(rows.len())
					.saturating_mul(size_of::<Vec<Cell>>()) as u64;
				bytes.saturating_add(slack)
			},
			Storage::Disk { offsets, .. } => {
				offsets.capacity().saturating_mul(size_of::<u64>()) as u64
			},
		};
		base.saturating_add(storage_mem)
	}

	pub(super) fn total_bytes(&self) -> u64 {
		match &self.storage {
			Storage::Memory { .. } => self.memory_bytes(),
			Storage::Disk { bytes, .. } => bytes.saturating_add(self.memory_bytes()),
		}
	}

	#[cfg(test)]
	pub(super) fn is_in_memory(&self) -> bool {
		matches!(self.storage, Storage::Memory { .. })
	}

	fn length(reader: &mut impl Read) -> Result<usize, Error> {
		let mut len = [0; 4];
		reader.read_exact(&mut len)?;
		let length = u32::from_le_bytes(len);
		if u64::from(length) > MAX_DISK_BYTES {
			return Err(Error::Message("Invalid DuckDB snapshot length".into()));
		}
		Ok(length as usize)
	}

	fn read_row(reader: &mut impl Read, buf: &mut Vec<u8>) -> Result<Vec<Cell>, Error> {
		buf.resize(Self::length(reader)?, 0);
		reader.read_exact(buf)?;
		postcard::from_bytes(buf).map_err(|e| Error::Message(e.to_string()))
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
		if page.end || asked == 0 {
			return Ok(page);
		}
		let limit = asked.min(10_000).min(self.rows - start);
		let mut bytes = 0usize;
		match &mut self.storage {
			Storage::Memory { rows, .. } => {
				let from = start as usize;
				let to = from.saturating_add(limit as usize).min(rows.len());
				for stored in &rows[from..to] {
					if stale() {
						return Err(Failed::Stale);
					}
					let row: Vec<_> = stored.iter().map(Cell::to_grid).collect();
					if push_page_row(&mut page, row, caps, &mut bytes) {
						break;
					}
				}
			},
			Storage::Disk { offsets, file, .. } => {
				let block = start / STRIDE;
				let offset = offsets[block as usize];
				file
					.seek(SeekFrom::Start(offset))
					.map_err(|e| Failed::Sql(e.to_string()))?;
				let mut reader = BufReader::new(file);
				let mut buf = Vec::new();
				for _ in 0..(start % STRIDE) {
					let len = Self::length(&mut reader).map_err(|e| Failed::Sql(e.to_string()))?;
					reader
						.seek_relative(len as i64)
						.map_err(|e| Failed::Sql(e.to_string()))?;
				}
				for _ in 0..limit {
					if stale() {
						return Err(Failed::Stale);
					}
					let row: Vec<_> = Self::read_row(&mut reader, &mut buf)
						.map_err(|e| Failed::Sql(e.to_string()))?
						.into_iter()
						.map(Cell::grid)
						.collect();
					if push_page_row(&mut page, row, caps, &mut bytes) {
						break;
					}
				}
			},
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
		let mut rows = match &mut self.storage {
			Storage::Memory { rows, .. } => RowIter::Memory { iter: rows.iter(), canceled },
			Storage::Disk { file, .. } => {
				file
					.seek(SeekFrom::Start(0))
					.map_err(|e| Some(e.to_string()))?;
				RowIter::Disk {
					reader: BufReader::new(file),
					buf: Vec::new(),
					remaining: total_rows,
					canceled,
				}
			},
		};
		export::write_file(path, |out| match format {
			DataFormat::Csv(options) => {
				let mut writer = crate::csv::Writer::new(out, options);
				if options.header {
					writer.header(columns)?;
				}
				let mut done = 0;
				for row in &mut rows {
					let values = row?.into_grid();
					let cells: Vec<_> = values.iter().map(Value::bytes).collect();
					writer.row(&cells)?;
					done += 1;
				}
				if canceled() {
					return Err(Error::Interrupted);
				}
				Ok(done)
			},
			DataFormat::Json { pretty } => {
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

struct DiskWriter {
	file:      BufWriter<File>,
	offsets:   Vec<u64>,
	bytes:     u64,
	rows:      u64,
	max_bytes: u64,
}

impl DiskWriter {
	fn new(file: File, max_bytes: u64) -> Self {
		Self { file: BufWriter::new(file), offsets: Vec::new(), bytes: 0, rows: 0, max_bytes }
	}

	fn write_row(&mut self, values: &[Cell]) -> Result<bool, String> {
		let encoded = postcard::to_allocvec(values).map_err(spill_error)?;
		let len =
			u32::try_from(encoded.len()).map_err(|_| spill_error("encoded row exceeds 4 GiB"))?;
		let length = u64::from(len) + 4;
		if self.bytes.saturating_add(length) > self.max_bytes {
			return Ok(false);
		}
		if self.rows.is_multiple_of(STRIDE) {
			self.offsets.push(self.bytes);
		}
		self
			.file
			.write_all(&len.to_le_bytes())
			.and_then(|()| self.file.write_all(&encoded))
			.map_err(spill_error)?;
		self.bytes += length;
		self.rows += 1;
		Ok(true)
	}

	fn finish(self) -> Result<Storage, String> {
		let file = self.file.into_inner().map_err(spill_error)?;
		Ok(Storage::Disk { offsets: self.offsets, file, bytes: self.bytes })
	}
}

enum RowRef<'a> {
	Borrowed(&'a [Cell]),
	Owned(Vec<Cell>),
}

impl RowRef<'_> {
	fn as_slice(&self) -> &[Cell] {
		match self {
			Self::Borrowed(row) => row,
			Self::Owned(row) => row,
		}
	}

	fn into_grid(self) -> Vec<Value> {
		match self {
			Self::Borrowed(row) => row.iter().map(Cell::to_grid).collect(),
			Self::Owned(row) => row.into_iter().map(Cell::grid).collect(),
		}
	}
}

enum RowIter<'a> {
	Memory {
		iter:     std::slice::Iter<'a, Vec<Cell>>,
		canceled: &'a dyn Fn() -> bool,
	},
	Disk {
		reader:    BufReader<&'a mut File>,
		buf:       Vec<u8>,
		remaining: u64,
		canceled:  &'a dyn Fn() -> bool,
	},
}

impl<'a> Iterator for RowIter<'a> {
	type Item = Result<RowRef<'a>, Error>;

	fn next(&mut self) -> Option<Self::Item> {
		match self {
			Self::Memory { iter, canceled } => {
				let row = iter.next()?;
				if canceled() {
					return Some(Err(Error::Interrupted));
				}
				Some(Ok(RowRef::Borrowed(row.as_slice())))
			},
			Self::Disk { reader, buf, remaining, canceled } => {
				if *remaining == 0 {
					return None;
				}
				*remaining -= 1;
				if canceled() {
					return Some(Err(Error::Interrupted));
				}
				Some(Snapshot::read_row(reader, buf).map(RowRef::Owned))
			},
		}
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

fn row_mem_bytes(row: &[Cell], cap: usize) -> u64 {
	let vec_bytes = size_of::<Vec<Cell>>().saturating_add(cap.saturating_mul(size_of::<Cell>()));
	let heap_bytes = row
		.iter()
		.fold(0usize, |acc, cell| acc.saturating_add(cell.heap_bytes()));
	vec_bytes.saturating_add(heap_bytes) as u64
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
		for (label, n, runs, sql) in cases {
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
				assert!(!first.rows.is_empty());

				let t2 = Instant::now();
				let mid = s.page(n / 2, 200, PageCaps::default(), &|| false).unwrap();
				mid_us.push(t2.elapsed().as_secs_f64() * 1_000_000.0);
				assert!(!mid.rows.is_empty());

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
	}
}
