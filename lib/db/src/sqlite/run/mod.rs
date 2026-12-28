//! Executing SQL scripts statement by statement: Execute SQL (DB4S
//! `RunSql` driven by `MainWindow::executeQuery`) and plain script runs
//! (DB4S `executeMultiSQL`: startup SQL, Import ▸ Database from SQL file).
//!
//! A [`Run`] walks the editor buffer one statement at a time
//! ([`Run::step`]; the engine's run ops step it to the next statement
//! returning rows, so the UI can page a result between statements and stop
//! at will). Each step reports a [`Statement`]: its
//! byte range in the buffer, its kind and its [`Outcome`]. Statements that
//! return rows hand back their SQL; the results grid pages it with
//! [`Conn::fetch`]/[`Conn::count`] as DB4S's model does. A modifying run
//! sets one [`RESTOREPOINT`] plus one undo point, so Write, Revert and Undo
//! treat the whole run as one change. Pragma assignments and `VACUUM`
//! can't run inside that transaction: with changes outstanding the run
//! pauses with [`Step::NeedsCommit`] until the user
//! allows the commit ([`Run::allow_commit`]) or refuses
//! ([`Run::refuse_commit`]).
//!
//! The texts DB4S shows in the message pane and the SQL log come from
//! [`Statement::status`], [`Statement::result_text`],
//! [`Statement::log_text`], [`finished_text`] and [`Scope::header`]. As in
//! DB4S, the user's log gets the run as one entry once it ends (the
//! header, then each statement's [`Statement::log_text`]), pushed by the
//! Execute area since a row count only the grid knows goes into it; the
//! savepoints a run sets are logged as application statements.

use std::{ops::Range, time::Duration};

use serde::{Deserialize, Serialize};

use crate::sqlite::{conn::Rows, lexer::StatementKind};

#[cfg(native)]
mod exec;

#[cfg(native)]
pub use exec::{Run, batch};

/// Which part of the editor a run executes (DB4S's three execute actions).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Scope {
	/// Execute all.
	All,
	/// Execute the selection.
	Selection,
	/// Execute the current line.
	Line,
}

impl Scope {
	/// The line DB4S writes to the user's SQL log before a run of the tab
	/// named `tab`: `-- EXECUTING ALL IN 'Query 1'\n--`.
	pub fn header(self, tab: &str) -> String {
		let what = match self {
			Self::All => "ALL",
			Self::Selection => "SELECTION",
			Self::Line => "LINE",
		};
		format!("-- EXECUTING {what} IN '{tab}'\n--")
	}
}

/// What one statement did.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Outcome {
	/// It returns rows; this is its SQL for the results grid to page with
	/// [`Conn::fetch`] and count with [`Conn::count`] (it has not run yet).
	Rows {
		/// The statement, trimmed.
		sql: String,
	},
	/// A user statement already executed once; pages/export use its captured
	/// result.
	Snapshot {
		/// Original SQL for the log, never replayed to page or export.
		sql:       String,
		/// Connection-local captured result id.
		id:        u64,
		/// Number of captured rows.
		rows:      u64,
		/// The capture exceeded its bounded storage.
		truncated: bool,
	},
	/// It wrote and returned rows (`… RETURNING`, a pragma assignment that
	/// reports its new value), so it ran once here and these are its rows.
	Returned {
		/// What it returned.
		rows: Rows,
	},
	/// An `INSERT`, `UPDATE` or `DELETE` ran.
	Changed {
		/// `sqlite3_changes()` after it.
		rows_affected: u64,
	},
	/// Any other statement ran.
	Ok,
	/// It failed; the run stops here.
	Error {
		/// SQLite's message (or DB4S's "Execution aborted by user").
		message: String,
		/// Where in the buffer SQLite located the error, when it did.
		offset:  Option<usize>,
	},
	/// It was interrupted ([`crate::sqlite::Db::interrupt`]); the run stops
	/// here.
	Interrupted,
}

/// One executed statement.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Statement {
	/// Its bytes in the editor buffer, without surrounding whitespace (the
	/// error underline, the "At line" reference).
	pub range:             Range<usize>,
	/// The 1-based line it starts on.
	pub line:              usize,
	/// Its text, trimmed.
	pub sql:               String,
	/// What kind of statement it is.
	pub kind:              StatementKind,
	/// What it did.
	pub outcome:           Outcome,
	/// Time spent preparing and running it (for [`Outcome::Rows`], only
	/// preparing: add the grid's first fetch).
	pub elapsed:           Duration,
	/// Whether the run changed the schema so far (the UI reloads its
	/// structure views; the run rereads the schema when it ends).
	pub structure_changed: bool,
}

impl Statement {
	/// Whether it succeeded.
	pub const fn ok(&self) -> bool {
		!matches!(self.outcome, Outcome::Error { .. } | Outcome::Interrupted)
	}

	/// DB4S's result status: "N rows returned in Xms", "query executed
	/// successfully. Took Xms, N rows affected", or the error. For
	/// [`Outcome::Rows`], `rows` is the grid's count and `fetch` the time
	/// its first page took.
	pub fn status(&self, rows: Option<u64>, fetch: Duration) -> String {
		match &self.outcome {
			Outcome::Rows { .. } => stencil_i18n::tr!(
				"run.returned",
				rows = rows.unwrap_or(0),
				ms = (self.elapsed + fetch).as_millis().to_string()
			),
			Outcome::Snapshot { rows, truncated, .. } => {
				let shown = stencil_i18n::tr!(
					"run.returned",
					rows = *rows,
					ms = self.elapsed.as_millis().to_string()
				);
				if *truncated {
					format!("{shown} (result truncated at the local capture limit)")
				} else {
					shown
				}
			},
			Outcome::Returned { rows } => stencil_i18n::tr!(
				"run.returned",
				rows = rows.rows.len(),
				ms = self.elapsed.as_millis().to_string()
			),
			Outcome::Changed { rows_affected } => stencil_i18n::tr!(
				"run.changed",
				ms = self.elapsed.as_millis().to_string(),
				rows = *rows_affected
			),
			Outcome::Ok => stencil_i18n::tr!("run.ok", ms = self.elapsed.as_millis().to_string()),
			Outcome::Error { message, .. } => message.clone(),
			Outcome::Interrupted => stencil_i18n::tr!("database.interrupted").into_owned(),
		}
	}

	/// The message pane's text after this statement:
	/// `Result: <status>\nAt line N:\n<sql>`.
	pub fn result_text(&self, status: &str) -> String {
		stencil_i18n::tr!("run.result", status = status, line = self.line, sql = &self.sql)
	}

	/// The statement's entry in the user's SQL log:
	/// `-- At line N:\n<sql>\n-- Result: <status>`.
	pub fn log_text(&self, status: &str) -> String {
		stencil_i18n::tr!("run.log", status = status, line = self.line, sql = &self.sql)
	}
}

/// The message pane once a run ended.
///
/// "Execution finished without errors." (or "with errors." when `last`,
/// the final statement, failed: a run stops at its first error) above
/// `last`'s [`Statement::result_text`] for `status`.
pub fn finished_text(last: &Statement, status: &str) -> String {
	let head = if last.ok() {
		stencil_i18n::tr!("run.finished")
	} else {
		stencil_i18n::tr!("run.finished_with_errors")
	};
	format!("{head}\n{}", last.result_text(status))
}

/// What one [`Run::step`] produced.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Step {
	/// A statement ran (or failed).
	Statement(Statement),
	/// The next statement (a pragma assignment or `VACUUM`) must commit
	/// the outstanding changes first. Ask "Setting
	/// PRAGMA values or vacuuming will commit your current transaction.
	/// Are you sure?", then [`Run::allow_commit`] and step again, or
	/// [`Run::refuse_commit`].
	NeedsCommit {
		/// The statement's range in the buffer.
		at: Range<usize>,
	},
}

/// How far a [`batch`] got, for its progress bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
	/// Bytes of the script done.
	pub done:  usize,
	/// Bytes in the script.
	pub total: usize,
}

/// Whether a [`batch`] may be taken back.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Batch {
	/// Run as it comes (DB4S `executeMultiSQL` with `dirty` off: the
	/// startup SQL); `BEGIN`/`COMMIT` in it still open a savepoint.
	Clean,
	/// Run inside a savepoint that a failure rolls back and Write/Revert
	/// settle (Import ▸ Database from SQL file into an open database).
	Revertible,
}

#[cfg(test)]
mod tests {
	use std::time::Duration;

	use super::{Outcome, Statement};
	use crate::sqlite::{Value, conn::Rows, lexer::StatementKind};

	#[test]
	fn statements_round_trip_through_json() {
		let statements = [
			Statement {
				range:             3..20,
				line:              2,
				sql:               "SELECT x'00ff'".to_owned(),
				kind:              StatementKind::Select,
				outcome:           Outcome::Returned {
					rows: Rows {
						columns:   vec!["b".to_owned()],
						decltypes: vec![None],
						rows:      vec![vec![Value::Blob(vec![0, 255]), Value::Real(f64::INFINITY)]],
					},
				},
				elapsed:           Duration::from_micros(1500),
				structure_changed: false,
			},
			Statement {
				range:             0..4,
				line:              1,
				sql:               "oops".to_owned(),
				kind:              StatementKind::Other,
				outcome:           Outcome::Error {
					message: "syntax error".to_owned(),
					offset:  Some(0),
				},
				elapsed:           Duration::ZERO,
				structure_changed: true,
			},
		];
		for statement in statements {
			let json = serde_json::to_string(&statement).unwrap();
			assert_eq!(serde_json::from_str::<Statement>(&json).unwrap(), statement);
		}
	}
}
