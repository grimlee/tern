//! Use the same parser for preview and import. A file is a single DuckDB
//! transaction. Do not commit a transaction opened by the user's SQL.
use super::{DuckSession, Event, ident::quote_double};
use crate::{
	csv::Outcome,
	sqlite::import::{self, Asked, Decision, ImportOptions, Imported, Source},
};

impl DuckSession {
	fn csv_columns(&self, table: &str) -> Result<Option<usize>, String> {
		let count: i64 = self
			.conn
			.query_row(
				"SELECT count(*) FROM duckdb_columns() WHERE database_name = ?
			 AND schema_name = 'main' AND lower(table_name) = lower(?)",
				[&self.home_catalog[..], table],
				|row| row.get(0),
			)
			.map_err(|e| e.to_string())?;
		Ok((count > 0).then_some(count as usize))
	}

	pub(super) fn csv_decide(
		&self,
		source: &Source,
		table: &str,
		opts: &ImportOptions,
		asked: &Asked,
	) -> Result<Decision, String> {
		let file = import::fields(source, opts)
			.map_err(|e| e.to_string())?
			.len();
		if file == 0 {
			return Ok(Decision::Empty);
		}
		Ok(match self.csv_columns(table)? {
			None => Decision::Create,
			Some(n) if n != file => Decision::Mismatch { table: n, file },
			Some(_) if asked.must_ask(table) => Decision::Ask,
			Some(_) => Decision::Append,
		})
	}

	pub(super) fn csv_import(
		&mut self,
		source: &Source,
		table: &str,
		opts: &ImportOptions,
		canceled: &dyn Fn() -> bool,
		out: &mut dyn FnMut(Event),
	) -> Result<Imported, Option<String>> {
		if self.read_only || self.transaction {
			return Err(Some("CSV import needs a writable database outside a transaction".into()));
		}
		if opts.local_conventions {
			return Err(Some("Disable local number conventions for DuckDB CSV import".into()));
		}
		if canceled() {
			return Err(None);
		}
		let fields = import::fields(source, opts).map_err(|e| Some(e.to_string()))?;
		let width = fields.len();
		if width == 0 {
			return Ok(Imported { table: table.into(), rows: 0, created: false });
		}
		let existing = self.csv_columns(table).map_err(Some)?;
		if existing.is_some_and(|n| n != width) {
			return Err(Some("CSV column count differs from the destination table".into()));
		}
		let target = format!("{}.main.{}", quote_double(&self.home_catalog), quote_double(table));
		let tx = self.conn.transaction().map_err(|e| Some(e.to_string()))?;
		if existing.is_none() {
			let defs: Vec<_> = fields
				.iter()
				.map(|f| {
					let ty = match f.ty.as_str() {
						"INTEGER" => "BIGINT",
						"REAL" => "DOUBLE",
						_ => "VARCHAR",
					};
					format!("{} {ty}", quote_double(&f.name))
				})
				.collect();
			tx.execute(&format!("CREATE TABLE {target} ({})", defs.join(",")), [])
				.map_err(|e| Some(e.to_string()))?;
		}
		let prefix = format!("INSERT {} INTO {target} VALUES ", opts.conflict.sql());
		let mut rows = 0u64;
		let mut bad = None;
		let mut last = None;
		// Bound parameter count and batch memory. Only SQL DEFAULT and
		// placeholders enter the statement. All CSV data is bound.
		let mut groups = Vec::<String>::new();
		let mut params = Vec::<Option<String>>::new();
		let mut bytes = 0usize;
		let flush = |groups: &mut Vec<String>, params: &mut Vec<Option<String>>| {
			let sql = format!("{prefix}{}", groups.join(","));
			tx.execute(&sql, duckdb::params_from_iter(params.iter()))
				.map_err(|e| e.to_string())?;
			groups.clear();
			params.clear();
			Ok::<(), String>(())
		};
		let outcome = import::parse_source(
			source,
			opts,
			None,
			&mut |p| {
				let bucket = p.done / (256 * 1024);
				if last != Some(bucket) {
					out(Event::Progress { done: p.done, total: p.total });
					last = Some(bucket);
				}
				!canceled()
			},
			|n, row| {
				if canceled() {
					return false;
				}
				if n == 0 && opts.header {
					return true;
				}
				if row.len() > width {
					bad = Some(format!("Too many fields at CSV record {}", n + 1));
					return false;
				}
				let mut slots = Vec::with_capacity(width);
				for i in 0..width {
					let value = row.get(i).filter(|v| !v.is_empty());
					if value.is_none() && existing.is_some() && !opts.ignore_defaults {
						slots.push("DEFAULT");
					} else {
						slots.push("?");
						bytes += value.map_or(0, str::len);
						params.push(value.map(str::to_owned));
					}
				}
				groups.push(format!("({})", slots.join(",")));
				rows += 1;
				if groups.len() >= 256 || groups.len() * width >= 8192 || bytes >= 1024 * 1024 {
					if let Err(e) = flush(&mut groups, &mut params) {
						bad = Some(e);
						return false;
					}
					bytes = 0;
				}
				true
			},
		)
		.map_err(|e| Some(e.to_string()))?;
		if canceled() || matches!(outcome, Outcome::Cancelled) {
			return Err(None);
		}
		if !matches!(outcome, Outcome::Success) {
			return Err(Some(bad.unwrap_or_else(|| "Malformed CSV record".into())));
		}
		if !groups.is_empty() {
			flush(&mut groups, &mut params).map_err(Some)?;
		}
		if canceled() {
			return Err(None);
		}
		tx.commit().map_err(|e| Some(e.to_string()))?;
		Ok(Imported { table: table.into(), rows, created: existing.is_none() })
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::sqlite::conn::{Log, OpenOptions, Target};

	#[test]
	fn imports_into_home_catalog_and_rolls_back_late_errors() {
		let (mut d, _) =
			DuckSession::open(Target::Memory, &OpenOptions::default(), Log::default()).unwrap();
		d.conn
			.execute_batch("ATTACH ':memory:' AS other; USE other;")
			.unwrap();
		let opts = ImportOptions { header: true, ..Default::default() };
		let source = Source::Text("id,label\n1,first\n2,O'Brien\n".into());
		let done = d
			.csv_import(&source, "sales", &opts, &|| false, &mut |_| {})
			.unwrap();
		assert!(done.created);
		assert_eq!(done.rows, 2);
		let bad = Source::Text(format!("id,label\n{}oops,x\n", "3,ok\n".repeat(300)));
		assert!(
			d.csv_import(&bad, "sales", &opts, &|| false, &mut |_| {})
				.is_err()
		);
		let count: i64 = d
			.conn
			.query_row("SELECT count(*) FROM memory.main.sales", [], |r| r.get(0))
			.unwrap();
		assert_eq!(count, 2);
		// Cancel after the first 256-row INSERT has already run.
		let many = Source::Text(format!("id,label\n{}", "4,ok\n".repeat(400)));
		let polls = std::cell::Cell::new(0);
		let cancel = || {
			polls.set(polls.get() + 1);
			polls.get() > 300
		};
		assert_eq!(d.csv_import(&many, "new_table", &opts, &cancel, &mut |_| {}), Err(None));
		assert_eq!(d.csv_columns("new_table").unwrap(), None);
	}
}
