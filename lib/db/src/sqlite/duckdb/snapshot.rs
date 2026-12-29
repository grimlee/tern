//! Materialized DuckDB Execute results. Paging or exporting a captured result
//! must never run the user's statement again (SELECT can have side effects).
//! The anonymous temporary file is owned by this connection and removed on
//! close/eviction. It is local, not an export or a shared DuckDB relation.
use std::{
	fs::File,
	io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write},
	sync::atomic::{AtomicBool, Ordering},
};

use super::cell::{Cell, quoted};
use crate::sqlite::{
	Error, Value, export,
	export::DataFormat,
	ops::{Failed, Page, PageCaps},
};

const STRIDE: u64 = 1024;
const MAX_BYTES: u64 = 512 * 1024 * 1024;

pub(super) struct Snapshot {
	pub(super) columns:   Vec<String>,
	pub(super) rows:      u64,
	pub(super) bytes:     u64,
	pub(super) truncated: bool,
	offsets:              Vec<u64>,
	file:                 File,
}

impl Snapshot {
	pub(super) fn capture(
		conn: &duckdb::Connection,
		sql: &str,
		halt: &AtomicBool,
	) -> Result<Self, String> {
		// Create the result destination before executing any SQL.
		let mut file = BufWriter::new(tempfile::tempfile().map_err(|e| e.to_string())?);
		let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
		let mut source = stmt.query([]).map_err(|e| e.to_string())?;
		let prepared = source
			.as_ref()
			.ok_or_else(|| String::from("No DuckDB result metadata"))?;
		let n = prepared.column_count();
		let columns = (0..n)
			.map(|i| {
				prepared
					.column_name(i)
					.map_or_else(|_| format!("col_{i}"), Clone::clone)
			})
			.collect();
		let mut offsets = Vec::new();
		let mut row_count = 0u64;
		let mut bytes = 0u64;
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
			let encoded = postcard::to_allocvec(&values).map_err(|e| e.to_string())?;
			let length = encoded.len() as u64 + 4;
			if bytes.saturating_add(length) > MAX_BYTES {
				truncated = true;
				break;
			}
			if row_count.is_multiple_of(STRIDE) {
				offsets.push(bytes);
			}
			file
				.write_all(&(encoded.len() as u32).to_le_bytes())
				.and_then(|()| file.write_all(&encoded))
				.map_err(|e| e.to_string())?;
			bytes += length;
			row_count += 1;
		}
		let file = file.into_inner().map_err(|e| e.to_string())?;
		Ok(Self { columns, rows: row_count, bytes, truncated, offsets, file })
	}

	fn length(reader: &mut impl Read) -> Result<usize, Error> {
		let mut len = [0; 4];
		reader.read_exact(&mut len)?;
		let length = u32::from_le_bytes(len);
		if u64::from(length) > MAX_BYTES {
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
		let block = start / STRIDE;
		let offset = self.offsets[block as usize];
		self
			.file
			.seek(SeekFrom::Start(offset))
			.map_err(|e| Failed::Sql(e.to_string()))?;
		let mut reader = BufReader::new(&mut self.file);
		let mut buf = Vec::new();
		for _ in 0..(start % STRIDE) {
			let len = Self::length(&mut reader).map_err(|e| Failed::Sql(e.to_string()))?;
			reader
				.seek_relative(len as i64)
				.map_err(|e| Failed::Sql(e.to_string()))?;
		}
		let mut bytes = 0usize;
		for _ in 0..asked.min(10_000).min(self.rows - start) {
			if stale() {
				return Err(Failed::Stale);
			}
			let mut row: Vec<_> = Self::read_row(&mut reader, &mut buf)
				.map_err(|e| Failed::Sql(e.to_string()))?
				.into_iter()
				.map(Cell::grid)
				.collect();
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
				bytes = bytes.saturating_add(value.bytes().len());
			}
			page.rows.push(row);
			if caps.bytes.is_some_and(|max| bytes >= max) {
				break;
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
		self
			.file
			.seek(SeekFrom::Start(0))
			.map_err(|e| Some(e.to_string()))?;
		let mut reader = BufReader::new(&mut self.file);
		let mut buf = Vec::new();
		let mut rows = (0..self.rows).map(|_| {
			if canceled() {
				return Err(Error::Interrupted);
			}
			Self::read_row(&mut reader, &mut buf)
		});
		export::write_file(path, |out| match format {
			DataFormat::Csv(options) => {
				let mut writer = crate::csv::Writer::new(out, options);
				if options.header {
					writer.header(&self.columns)?;
				}
				let mut done = 0;
				for row in &mut rows {
					let row = row?;
					let values: Vec<_> = row.into_iter().map(Cell::grid).collect();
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
				let keys = unique_keys(&self.columns);
				let mut done = 0;
				out.write_all(b"[")?;
				for row in &mut rows {
					let cells = row?;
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
		let mut s = Snapshot::capture(
			&conn,
			"SELECT 1 AS x, true AS x, 3 AS x_1, 12345678901234567890.12::DECIMAL(22,2) AS price,
			 [1, NULL, 3] AS items, {'k': 'hi'} AS obj, 'hello' AS msg",
			&AtomicBool::new(false),
		)
		.unwrap();
		for pretty in [true, false] {
			assert_eq!(s.export(&path, &DataFormat::Json { pretty }, &|| false), Ok(1));
			let text = std::fs::read_to_string(&path).unwrap();
			assert!(text.contains("12345678901234567890.12"));
			let json: serde_json::Value = serde_json::from_str(&text).unwrap();
			let row = &json[0];
			assert_eq!(row["x"], 1);
			assert_eq!(row["x_2"], true);
			assert_eq!(row["x_1"], 3);
			assert_eq!(row["items"], serde_json::json!([1, null, 3]));
			assert_eq!(row["obj"]["k"], "hi");
			assert_eq!(row["msg"], "hello");
		}
	}
}

#[cfg(test)]
mod volume {
	use super::*;

	// Explicit opt-in for the largest captures so normal local tests stay small.
	#[test]
	#[ignore = "large snapshot regression"]
	fn capture_and_seek_large_results() {
		let conn = duckdb::Connection::open_in_memory().unwrap();
		for n in [1_000_000u64, 5_000_000, 10_000_000] {
			let sql = format!("SELECT i, i % 1000 AS dealer, i * 0.01 AS amount FROM range({n}) t(i)");
			let mut s = Snapshot::capture(&conn, &sql, &AtomicBool::new(false)).unwrap();
			assert_eq!(s.rows, n);
			assert!(!s.truncated);
			for start in [0, n / 2, n - 1] {
				let page = s.page(start, 1, PageCaps::default(), &|| false).unwrap();
				assert_eq!(page.rows[0][0], Value::Integer(start as i64));
				assert_eq!(page.end, start == n - 1);
			}
		}
	}
}
