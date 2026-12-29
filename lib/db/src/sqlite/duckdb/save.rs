//! Save a standalone DuckDB catalog, including an in-memory one. Stage the
//! copy beside its destination. Never unlink or overwrite a live database.
use std::{fs, path::Path};

use super::{DuckSession, OpenOptions, Target, ident::quote_double, sql_string};

impl DuckSession {
	pub(super) fn save_as(&mut self, path: &Path) -> Result<String, String> {
		if self.transaction || self.data_file {
			return Err("Finish the transaction or export the data file instead".into());
		}
		if !super::is_duckdb_extension(path) {
			return Err("Choose a new .duckdb or .ddb file".into());
		}
		if path.try_exists().map_err(|e| e.to_string())? {
			return Err("Choose an unused name to avoid overwriting an open database".into());
		}
		self.reload_schema()?;
		if !self.attached.is_empty() {
			return Err("Detach other databases before saving a standalone copy".into());
		}
		let temporary: bool = self.conn.query_row(
			"SELECT EXISTS (SELECT 1 FROM duckdb_tables() WHERE temporary AND NOT internal
			 UNION ALL SELECT 1 FROM duckdb_views() WHERE temporary AND NOT internal
			 UNION ALL SELECT 1 FROM duckdb_sequences() WHERE temporary
			 UNION ALL SELECT 1 FROM duckdb_functions() WHERE database_name = 'temp' AND NOT internal)",
			[], |r| r.get(0),
		).map_err(|e| e.to_string())?;
		if temporary {
			return Err("Persist or remove temporary objects before switching databases".into());
		}
		let dir = path
			.parent()
			.filter(|p| !p.as_os_str().is_empty())
			.unwrap_or(Path::new("."));
		let stage = tempfile::tempdir_in(dir).map_err(|e| e.to_string())?;
		let file = stage.path().join("copy.duckdb");
		let literal = sql_string(file.to_str().ok_or("Invalid DuckDB destination path")?);
		let alias = if self.home_catalog.eq_ignore_ascii_case("tern_copy") {
			"tern_copy_2"
		} else {
			"tern_copy"
		};
		let source = quote_double(&self.home_catalog);
		self.execute(&format!("ATTACH {literal} AS {alias} (READ_WRITE)"))?;
		let copied = self
			.execute(&format!("COPY FROM DATABASE {source} TO {alias}"))
			.and_then(|_| self.execute(&format!("CHECKPOINT {alias}")));
		let detached = self.execute(&format!("DETACH {alias}"));
		copied?;
		detached?;
		// Publish only a closed, checkpointed copy. An existing destination
		// wins even if another process created it during the copy.
		fs::hard_link(&file, path).map_err(|e| e.to_string())?;
		let (saved, _) =
			Self::open(Target::Create(path.to_owned()), &OpenOptions::default(), self.log.clone())
				.map_err(|e| format!("Saved the copy but could not switch to it: {e}"))?;
		*self = saved;
		Ok(String::new())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::sqlite::conn::Log;

	#[test]
	fn save_switches_only_after_a_complete_copy() {
		let (mut db, _) =
			DuckSession::open(Target::Memory, &OpenOptions::default(), Log::default()).unwrap();
		db.execute("CREATE TABLE t AS SELECT 42 AS n").unwrap();
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("a'b.duckdb");
		fs::write(&path, b"existing").unwrap();
		assert!(db.save_as(&path).is_err());
		assert_eq!(fs::read(&path).unwrap(), b"existing");
		assert!(db.status().memory);
		fs::remove_file(&path).unwrap();
		db.execute("BEGIN").unwrap();
		assert!(db.save_as(&path).is_err());
		assert!(!path.exists());
		db.execute("ROLLBACK").unwrap();
		db.save_as(&path).unwrap();
		assert!(!db.status().memory);
		db.execute("INSERT INTO t VALUES (8)").unwrap();
		drop(db);
		let reopened = duckdb::Connection::open(&path).unwrap();
		let n: i64 = reopened
			.query_row("SELECT sum(n)::BIGINT FROM t", [], |r| r.get(0))
			.unwrap();
		assert_eq!(n, 50);
	}
}
