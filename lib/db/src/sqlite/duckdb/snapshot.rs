//! Materialized DuckDB Execute results. Paging or exporting a captured result
//! must never run the user's statement again (SELECT can have side effects).
//! The anonymous temporary file is owned by this connection and removed on
//! close/eviction. It is local, not an export or a shared DuckDB relation.
use std::{
	fs::File,
	io::{BufRead, BufReader, BufWriter, Seek as _, SeekFrom, Write as _},
	sync::atomic::{AtomicBool, Ordering},
};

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
				.map(|i| {
					row.get_ref(i)
						.map(super::value_from_duck)
						.map_err(|e| e.to_string())
				})
				.collect::<Result<Vec<_>, _>>()?;
			let encoded = serde_json::to_vec(&values).map_err(|e| e.to_string())?;
			let length = encoded.len() as u64 + 1;
			if bytes.saturating_add(length) > MAX_BYTES {
				truncated = true;
				break;
			}
			if row_count.is_multiple_of(STRIDE) {
				offsets.push(bytes);
			}
			file
				.write_all(&encoded)
				.and_then(|()| file.write_all(b"\n"))
				.map_err(|e| e.to_string())?;
			bytes += length;
			row_count += 1;
		}
		let file = file.into_inner().map_err(|e| e.to_string())?;
		Ok(Self { columns, rows: row_count, truncated, offsets, file })
	}

	fn read_row(reader: &mut impl BufRead, buf: &mut String) -> Result<Vec<Value>, Error> {
		buf.clear();
		if reader.read_line(buf)? == 0 {
			return Err(Error::Message(String::from("Incomplete DuckDB result snapshot")));
		}
		serde_json::from_str(buf).map_err(|e| Error::Message(e.to_string()))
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
		let mut buf = String::new();
		for _ in 0..(start % STRIDE) {
			buf.clear();
			reader
				.read_line(&mut buf)
				.map_err(|e| Failed::Sql(e.to_string()))?;
		}
		let mut bytes = 0usize;
		for _ in 0..asked.min(10_000).min(self.rows - start) {
			if stale() {
				return Err(Failed::Stale);
			}
			let mut row =
				Self::read_row(&mut reader, &mut buf).map_err(|e| Failed::Sql(e.to_string()))?;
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
		let mut buf = String::new();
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
					let cells: Vec<_> = row.iter().map(Value::bytes).collect();
					writer.row(&cells)?;
					done += 1;
				}
				if canceled() {
					return Err(Error::Interrupted);
				}
				Ok(done)
			},
			DataFormat::Json { pretty } => {
				export::export_rows_json_iter(&self.columns, &mut rows, out, *pretty)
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
