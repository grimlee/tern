//! The SQLite block's preferences (Settings › Databases): every preference
//! that applies to a block, with DB4S's defaults, plus the recently opened
//! databases.
//!
//! The view feeds them to the engine (`stencil_db::sqlite::conn::OpenOptions`,
//! the identifier quotes) and to the areas (browse colors and limits, the
//! SQL editor). What DB4S keeps that a Tern block has no use for (toolbar
//! styles, language, application style, `SQLCipher`, proxy, update checks)
//! has no field here.

use std::path::Path;

use serde::{Deserialize, Serialize};
use stencil_db::{format, sqlite::ident::Quotes};
use stencil_settings::settings;

/// Where New database… and Open database… start (DB4S
/// `db/savedefaultlocation`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Location {
	/// The folder last opened from or saved to, remembered across launches
	/// (DB4S 2, its default).
	#[default]
	Remember,
	/// Always [`SqliteSettings::location_dir`] (DB4S 1).
	Always,
	/// The folder last used while Tern runs; each launch starts at
	/// [`SqliteSettings::location_dir`] (DB4S 0).
	Session,
}

impl Location {
	/// Every policy, in the order the preferences list them.
	pub const ALL: [Self; 3] = [Self::Remember, Self::Always, Self::Session];

	/// Its label on the preferences page.
	pub const fn label(self) -> &'static str {
		match self {
			Self::Remember => "Remember last location",
			Self::Always => "Always use this location",
			Self::Session => "Remember last location for this session",
		}
	}

	/// The display text in the active locale.
	pub fn localized_label(self) -> std::borrow::Cow<'static, str> {
		match self {
			Self::Remember => stencil_i18n::tr!("core.settings_location_label.remember_last_location"),
			Self::Always => stencil_i18n::tr!("core.settings_location_label.always_use_this_location"),
			Self::Session => stencil_i18n::tr!(
				"core.settings_location_label.remember_last_location_for_this_session"
			),
		}
	}

	/// Its name in `settings.json`.
	pub const fn code(self) -> &'static str {
		match self {
			Self::Remember => "remember",
			Self::Always => "always",
			Self::Session => "session",
		}
	}
}

/// How the SQL editor wraps long lines (DB4S `editor/wrap_lines`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Wrap {
	/// Never (DB4S's default).
	#[default]
	Never,
	/// At word boundaries.
	Word,
	/// At character boundaries.
	Character,
	/// At whitespace boundaries.
	Whitespace,
}

impl Wrap {
	/// Every mode, in the preferences' order.
	pub const ALL: [Self; 4] = [Self::Never, Self::Word, Self::Character, Self::Whitespace];

	/// Its label on the preferences page.
	pub const fn label(self) -> &'static str {
		match self {
			Self::Never => "Never",
			Self::Word => "At word boundaries",
			Self::Character => "At character boundaries",
			Self::Whitespace => "At whitespace boundaries",
		}
	}

	/// The display text in the active locale.
	pub fn localized_label(self) -> std::borrow::Cow<'static, str> {
		match self {
			Self::Never => stencil_i18n::tr!("core.settings_wrap_label.never"),
			Self::Word => stencil_i18n::tr!("core.settings_wrap_label.at_word_boundaries"),
			Self::Character => stencil_i18n::tr!("core.settings_wrap_label.at_character_boundaries"),
			Self::Whitespace => stencil_i18n::tr!("core.settings_wrap_label.at_whitespace_boundaries"),
		}
	}

	/// Its name in `settings.json`.
	pub const fn code(self) -> &'static str {
		match self {
			Self::Never => "never",
			Self::Word => "word",
			Self::Character => "character",
			Self::Whitespace => "whitespace",
		}
	}
}

/// Completion's keyword case (DB4S `editor/upper_keywords`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeywordCase {
	/// `SELECT` (DB4S's default).
	#[default]
	Upper,
	/// `select`.
	Lower,
}

/// A database file type the open and save dialogs offer (DB4S's DB file
/// extensions, edited in its extension manager).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileType {
	/// What the dialog calls it (`SQLite database files`).
	pub description: String,
	/// Its patterns (`*.db`, `*.sqlite`).
	pub patterns:    Vec<String>,
}

impl FileType {
	/// The extensions its patterns name (`*.db` → `db`); patterns that
	/// aren't `*.ext` (`*`, `data-*`) name none.
	pub fn extensions(&self) -> impl Iterator<Item = &str> {
		self
			.patterns
			.iter()
			.filter_map(|p| p.strip_prefix("*."))
			.filter(|e| !e.is_empty() && !e.contains(['*', '?']))
	}

	/// How DB4S lists it: `description (*.a *.b)`.
	pub fn filter(&self) -> String {
		format!("{} ({})", self.description, self.patterns.join(" "))
	}
}

/// A recently opened database or project (DB4S `General/recentFileList`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recent {
	/// The file's absolute path.
	pub path:      String,
	/// Opened read-only (DB4S's `[ro]` marker): a separate entry from the
	/// same file opened for writing.
	#[serde(default)]
	pub read_only: bool,
}

/// The data browser's colors for a kind of cell, `#rrggbb`; `None` keeps the
/// theme's.
#[settings]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CellColors {
	/// Text.
	pub fg: Option<String>,
	/// Background.
	pub bg: Option<String>,
}

/// What the Structure area drags into an editor (DB4S's schema dock
/// options, `SchemaDock/drop*`).
#[settings]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DropSettings {
	/// Dropping a table or columns writes a `SELECT` of them.
	pub select_query: bool = true,
	/// Dropping writes an `INSERT` of them.
	pub insert:       bool,
	/// Names come schema-qualified.
	pub qualified:    bool,
	/// Names come quoted.
	pub quoted:       bool = true,
}

/// The SQLite block's preferences (Settings › Databases) and its recent
/// list.
#[settings]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SqliteSettings {
	// General
	/// Where file dialogs start.
	pub location:           Location = Location::Remember,
	/// The folder [`Location::Always`] uses and [`Location::Session`]
	/// starts each launch at; empty: home.
	pub location_dir:       String,
	/// The folder last opened from or saved to ([`Location::Remember`]).
	pub last_dir:           String,
	/// How many databases Open recent lists (DB4S 5).
	pub max_recent:         u8 = 5,
	/// Recently opened databases and projects, newest first.
	pub recent:             Vec<Recent>,
	/// ⌃⇧1–9 open the recent entries read-only (DB4S's read-only recent
	/// file shortcuts).
	pub recent_ro_keys:     bool,
	/// Database file types the dialogs offer, before "All files".
	pub file_types:         Vec<FileType> = default_file_types(),
	/// Restored blocks reopen their database at once (DB4S's "auto-load
	/// last database at startup"); off, a restored block waits for Open.
	pub reopen_on_restore:  bool,
	/// Saving a project asks whether to keep each SQL tab's text in it
	/// (DB4S `General/promptsqltabsinnewproject`).
	pub ask_sql_tabs:       bool = true,
	// Database
	/// The encoding new databases get (`UTF-8`, `UTF-16`, `UTF-16le`,
	/// `UTF-16be`).
	pub encoding:           String = String::from("UTF-8"),
	/// `PRAGMA foreign_keys` on at open.
	pub foreign_keys:       bool = true,
	/// The structure shows `CREATE` statements on one line.
	pub hide_line_breaks:   bool = true,
	/// Rows the data browser fetches per page.
	pub prefetch:           u32 = 50_000,
	/// Most rows a browse query fetches (DB4S `databrowser/rows_limit`).
	pub rows_limit:         usize = 10_000_000,
	/// The type new fields get in Edit Table.
	pub default_field_type: String = String::from("INTEGER"),
	/// The structure's font size (pt). Every SQLite text size is points
	/// read at 96 dpi and is the size at the default font size: the block
	/// follows the font size beyond it. The tree defaults to 9pt (12px),
	/// a source list's density, a step under the chrome.
	pub structure_font:     u8 = 9,
	/// A read-only database refreshes when its file changes on disk.
	pub watch_read_only:    bool,
	/// SQL run after opening a database (not read-only ones).
	pub startup_sql:        String,
	/// A database asking for a collation SQLite doesn't know gets DB4S's
	/// stand-in without asking (DB4S `db/dont_ask_collation`, the "don't
	/// ask again" box of its "Collation needed! Proceed?").
	pub dont_ask_collation: bool,
	// Data browser
	/// The grid's font family; empty: the monospace face.
	pub browse_font:        String,
	/// The grid's and Edit Cell's font size (pt).
	pub browse_font_size:   u8 = 10,
	/// Characters a cell shows before it truncates.
	pub symbol_limit:       u32 = 5000,
	/// Rows past which the grid stops completing filters and computing
	/// column sums.
	pub complete_threshold: u32 = 1000,
	/// Image cells show the image.
	pub image_preview:      bool,
	/// Cells wrap their text.
	pub cell_word_wrap:     bool = true,
	/// Filters apply this long after typing stops (ms).
	pub filter_delay_ms:    u32 = 200,
	/// The filter's escape character.
	pub filter_escape:      String = String::from("\\"),
	/// What `NULL` cells read.
	pub null_text:          String = String::from("NULL"),
	/// What binary cells read.
	pub blob_text:          String = String::from("BLOB"),
	/// `NULL` cells' colors.
	#[section]
	pub null_colors:        CellColors,
	/// Binary cells' colors.
	#[section]
	pub blob_colors:        CellColors,
	/// Plain cells' colors.
	#[section]
	pub regular_colors:     CellColors,
	/// Cells under a display format's colors.
	#[section]
	pub formatted_colors:   CellColors,
	/// Edit Cell indents JSON and XML compactly.
	pub indent_compact:     bool,
	/// Edit Cell sorts JSON object keys.
	pub sort_keys:          bool = true,
	/// Edit Cell switches its mode to the cell's kind.
	pub auto_switch_mode:   bool = true,
	/// Edit Cell wraps text.
	pub editor_word_wrap:   bool = true,
	/// What dragging from the structure writes.
	#[section]
	pub drop:               DropSettings,
	// SQL
	/// The SQL editor's font family; empty: the monospace face.
	pub editor_font:        String,
	/// The SQL editor's font size (pt).
	// DB4S's own are 12 on macOS (where Qt draws a point as a
	// pixel), else 9; read at 96 dpi like every size here, 10pt
	// matches the other SQLite text.
	pub editor_font_size:   u8 = 10,
	/// The results' and messages' font size (pt).
	pub results_font_size:  u8 = 10,
	/// Columns per tab stop.
	pub tab_size:           u8 = 4,
	/// Indent with tabs (else spaces).
	pub indent_tabs:        bool = true,
	/// How long lines wrap.
	pub wrap:               Wrap = Wrap::Never,
	/// How generated SQL quotes identifiers.
	pub quotes:             Quotes = Quotes::Double,
	/// The editor completes keywords, tables and columns.
	pub completion:         bool = true,
	/// Completion's keyword case.
	pub keyword_case:       KeywordCase = KeywordCase::Upper,
	/// The editor marks the statement that failed.
	pub error_indicators:   bool = true,
	/// The editor and its results sit side by side.
	pub horizontal_tiling:  bool,
	/// SQL tabs show a close button.
	pub close_buttons:      bool = true,
	/// The Execute area's editor share of the editor/results split, per
	/// mille (DB4S `editor/splitter1_sizes`).
	pub editor_split:       u16 = 500,
	/// The results' share of the results/messages split, per mille (DB4S
	/// `editor/splitter2_sizes`).
	pub results_split:      u16 = 720,
	// Extensions
	/// Extension libraries loaded into every database opened.
	pub extensions:         Vec<String>,
	/// No `REGEXP` function is registered.
	pub disable_regex:      bool,
	/// SQL may call `load_extension()`.
	pub load_extension:     bool,
	// Plot
	/// The Plot sheet's line type, as DB4S's combo index (`PlotDock/lineType`:
	/// `None`, `Line`, `StepLeft`, `StepRight`, `StepCenter`, `Impulse`;
	/// default `Line`).
	pub plot_line_type:     u8 = 1,
	/// The Plot sheet's point shape, as DB4S's combo index
	/// (`PlotDock/pointShape`: None, Cross, Plus, Circle, Disc, …; default
	/// Disc).
	pub plot_point_shape:   u8 = 4,
	// Dialogs
	/// What Import CSV and the exports used last.
	#[section]
	pub dialogs:            DialogMemory,
}

/// What the import and export dialogs used last, offered again next time
/// (DB4S `importcsv/*`, `exportcsv/*`, `exportjson/*`, `exportsql/*`).
#[settings]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DialogMemory {
	/// Import CSV: the first line holds the column names.
	pub csv_header:            bool = true,
	/// Import CSV: the field separator (`None`: none).
	pub csv_separator:         Option<char> = Some(','),
	/// Import CSV: the quote character (`None`: none).
	pub csv_quote:             Option<char> = Some('"'),
	/// Import CSV: the file encoding.
	pub csv_encoding:          String = String::from("UTF-8"),
	/// Import CSV: trim fields.
	pub csv_trim:              bool = true,
	/// Import CSV: each file into a table of its own.
	pub csv_separate_tables:   bool,
	/// Import CSV: every column TEXT.
	pub csv_no_type_detection: bool,
	/// Import CSV: numbers in the system's local format.
	pub csv_local_conventions: bool,
	/// Import CSV: an empty value in a NOT NULL column without default
	/// fails the import.
	pub csv_fail_on_missing:   bool,
	/// Import CSV: empty values don't take the column default.
	pub csv_ignore_defaults:   bool,
	/// Import CSV: `""`, `IGNORE` or `REPLACE`.
	pub csv_conflict:          String,
	/// Import CSV: non-alphanumeric characters in column names become `_`.
	pub csv_sanitize:          bool,
	/// Export CSV: column names in the first line.
	pub export_header:         bool = true,
	/// Export CSV: the field separator.
	pub export_separator:      Option<char> = Some(','),
	/// Export CSV: the quote character.
	pub export_quote:          Option<char> = Some('"'),
	/// Export CSV: the line break.
	pub export_newline:        String = String::from(if cfg!(windows) { "\r\n" } else { "\n" }),
	/// Export JSON: indented.
	pub json_pretty:           bool = true,
	/// Export SQL: `everything`, `schema` or `data`.
	pub sql_what:              String = String::from("everything"),
	/// Export SQL: column names in each `INSERT`.
	pub sql_column_names:      bool,
	/// Export SQL: one `INSERT` with many rows.
	pub sql_multi_row:         bool,
	/// Export SQL: the `CREATE` statements as stored.
	pub sql_keep_original:     bool,
	/// Export SQL: `IF NOT EXISTS` instead of dropping first.
	pub sql_keep_old_schema:   bool = true,
}

/// DB4S's default database file type: SQLite's extensions.
pub fn default_file_types() -> Vec<FileType> {
	vec![FileType {
		description: String::from("SQLite database files"),
		patterns:    format::SQLITE
			.extensions()
			.map(|e| format!("*.{e}"))
			.collect(),
	}]
}

/// Most entries [`SqliteSettings::max_recent`] allows.
pub const MAX_RECENT: u8 = 30;

/// The extension of DB4S project files.
pub const PROJECT_EXTENSION: &str = stencil_filetype::FileType::Sqbpro.extensions()[0];

impl SqliteSettings {
	/// Records `path` as opened (DB4S `addToRecentFilesMenu`): the same file
	/// opened the same way moves to the front, the list keeps
	/// [`SqliteSettings::max_recent`] entries.
	pub fn remember(&mut self, path: &str, read_only: bool) {
		let entry = Recent { path: path.to_owned(), read_only };
		self.recent.retain(|r| *r != entry);
		self.recent.insert(0, entry);
		self.recent.truncate(usize::from(self.max_recent));
	}

	/// Up to [`SqliteSettings::max_recent`] recent entries, read directly from
	/// memory without synchronous filesystem probing (which can freeze the UI
	/// thread on unreachable Windows SMB/UNC or offline mapped drives).
	pub fn recent_existing(&self) -> impl Iterator<Item = &Recent> {
		self.recent.iter().take(usize::from(self.max_recent))
	}

	/// Kept as a non-blocking no-op so opening the recent menu never stalls the
	/// UI thread on synchronous `Path::exists()` checks or drops temporarily
	/// unreachable network-share entries.
	pub fn forget_missing(&mut self) -> bool {
		let _ = self;
		false
	}

	/// The folder a file dialog starts in under the location policy;
	/// `None`: the platform's default (home).
	pub fn dialog_dir(&self, session_dir: Option<&str>) -> Option<String> {
		let fixed = || Some(self.location_dir.clone()).filter(|d| !d.is_empty());
		match self.location {
			Location::Remember => Some(self.last_dir.clone())
				.filter(|d| !d.is_empty())
				.or_else(fixed),
			Location::Always => fixed(),
			Location::Session => session_dir.map(str::to_owned).or_else(fixed),
		}
	}

	/// Whether the configured database file types explicitly claim `path`.
	pub(crate) fn configured_name(&self, path: &Path) -> bool {
		path
			.extension()
			.and_then(|e| e.to_str())
			.is_some_and(|ext| {
				self
					.file_types
					.iter()
					.flat_map(FileType::extensions)
					.any(|e| e.eq_ignore_ascii_case(ext))
			})
	}

	/// Clamps values a hand-edited file may have put out of range.
	pub fn clamp(&mut self) {
		self.max_recent = self.max_recent.clamp(1, MAX_RECENT);
		self.prefetch = self.prefetch.max(1);
		self.tab_size = self.tab_size.clamp(1, 16);
		self.editor_split = self.editor_split.clamp(50, 950);
		self.results_split = self.results_split.clamp(50, 950);
		self.recent.truncate(usize::from(self.max_recent));
	}
}

/// Whether `path` names a DB4S project file (`.sqbpro`).
pub fn is_project(path: &Path) -> bool {
	stencil_filetype::FileType::from_path(path) == Some(stencil_filetype::FileType::Sqbpro)
}

#[cfg(test)]
mod tests {
	use super::{Recent, SqliteSettings};

	#[test]
	fn square_quotes_load_and_save_unchanged() {
		let text = r#"{"sqlite":{"quotes":"square"}}"#;
		let settings = crate::settings::Settings::parse(text.as_bytes());
		assert_eq!(settings.sqlite.quotes, stencil_db::sqlite::ident::Quotes::Brackets);
		assert_eq!(
			settings.changes().expect("json"),
			serde_json::from_str::<serde_json::Value>(text).expect("json")
		);
	}

	#[test]
	fn recent_moves_reopened_files_to_the_front_and_keeps_the_maximum() {
		let mut s = SqliteSettings { max_recent: 3, ..SqliteSettings::default() };
		for path in ["/a.db", "/b.db", "/c.db"] {
			s.remember(path, false);
		}
		s.remember("/a.db", false);
		s.remember("/a.db", true);
		let list: Vec<(&str, bool)> = s
			.recent
			.iter()
			.map(|r| (r.path.as_str(), r.read_only))
			.collect();
		assert_eq!(
			list,
			[("/a.db", true), ("/a.db", false), ("/c.db", false)],
			"read-only is its own entry"
		);
		assert_eq!(s.recent[0], Recent { path: String::from("/a.db"), read_only: true });
	}

	#[test]
	fn missing_files_leave_the_recent_list() {
		let dir = tempfile::tempdir().expect("tempdir");
		let here = dir.path().join("here.db");
		std::fs::write(&here, b"").expect("write");
		let here = here.to_string_lossy().into_owned();
		let mut s = SqliteSettings::default();
		s.remember("/nowhere/gone.db", false);
		s.remember(&here, false);
		assert_eq!(s.recent_existing().count(), 2);
		assert!(!s.forget_missing());
		assert_eq!(s.recent.len(), 2);
	}

	#[test]
	fn dialogs_start_where_the_location_policy_says() {
		let mut s = SqliteSettings {
			last_dir: String::from("/last"),
			location_dir: String::from("/fixed"),
			..SqliteSettings::default()
		};
		assert_eq!(s.dialog_dir(Some("/now")).as_deref(), Some("/last"));
		s.location = super::Location::Always;
		assert_eq!(s.dialog_dir(Some("/now")).as_deref(), Some("/fixed"));
		s.location = super::Location::Session;
		assert_eq!(s.dialog_dir(Some("/now")).as_deref(), Some("/now"));
		assert_eq!(s.dialog_dir(None).as_deref(), Some("/fixed"));
	}

	#[cfg(native)]
	#[test]
	fn files_open_as_databases_by_project_extension_name_or_header() {
		use crate::session::place::{TargetKind, classify_target};
		let opens = |s: &SqliteSettings, path: &std::path::Path| {
			matches!(
				classify_target(path, false, s),
				TargetKind::Sqlite | TargetKind::TextTable | TargetKind::Project
			)
		};
		let dir = tempfile::tempdir().expect("tempdir");
		let s = SqliteSettings::default();
		let sniffed = dir.path().join("data.bin");
		std::fs::write(&sniffed, b"SQLite format 3\0and the rest").expect("write");
		let parquet = dir.path().join("part-0.bin");
		std::fs::write(&parquet, b"PAR1\x15\x04\x15").expect("write");
		let text = dir.path().join("notes.bin");
		std::fs::write(&text, b"just some text here").expect("write");
		assert!(opens(&s, &sniffed), "SQLite's header opens whatever the name");
		assert!(opens(&s, &parquet), "so does Parquet's");
		assert!(!opens(&s, &text));
		assert!(opens(&s, &dir.path().join("app.SQLITE3")), "databases open by name");
		assert!(opens(&s, &dir.path().join("part-0.snappy.Parquet")));
		let csv = dir.path().join("table.csv");
		assert!(!opens(&s, &csv), "a CSV file not written yet is new text");
		std::fs::write(&csv, b"a,b\n1,2\n").expect("write");
		assert!(opens(&s, &csv), "one on disk opens as its table");
		assert!(opens(&s, &dir.path().join("shop.SQBPRO")), "projects open by name");
		assert!(!opens(&s, dir.path()), "a folder never does");

		// Plain JSON config objects stay code; JSON arrays of objects and HAR
		// open as tables. JSON Lines offers Table without opening in it.
		let pkg = dir.path().join("package.json");
		std::fs::write(&pkg, br#"{"name":"tern"}"#).expect("write");
		assert!(!opens(&s, &pkg), "plain JSON object opens as code");
		assert!(!stencil_db::format::is_text_table(&pkg));
		let users = dir.path().join("users.json");
		std::fs::write(&users, br#"[{"id":1,"name":"Ada"}]"#).expect("write");
		assert!(opens(&s, &users), "JSON array of objects opens as a table");
		assert!(stencil_db::format::is_text_table(&users));
		for name in ["events.jsonl", "events.NDJSON"] {
			let path = dir.path().join(name);
			assert!(!opens(&s, &path), "missing JSON Lines opens in a file block");
			std::fs::write(&path, b"{\"id\":1}\n").expect("write");
			assert!(!opens(&s, &path), "existing JSON Lines also opens in a file block");
			assert!(
				stencil_db::format::is_text_table(&path),
				"an explicit Table selection still works"
			);
		}
		let mut configured = s.clone();
		configured.file_types[0]
			.patterns
			.push(String::from("*.ndjson"));
		let path = dir.path().join("events.NDJSON");
		assert!(opens(&configured, &path));
		let har = dir.path().join("trace.har");
		std::fs::write(&har, br#"{"log":{"entries":[]}}"#).expect("write");
		assert!(opens(&s, &har), "existing HAR opens as a table");
		assert!(stencil_db::format::is_text_table(&har));
	}
}
