//! Importing CSV files (or clipboard text) into tables: the Import CSV
//! dialog without its UI.
//!
//! The dialog's flow, per file:
//! 1. [`preview`] shows the first rows and the columns [`fields`] derives
//!    (names from the header or `field<N>`, types detected over the first 20
//!    rows).
//! 2. [`decide`] tells whether the table is new, exists with a different column
//!    count (refused), or exists and the user must be asked ([`Answer`]: Yes /
//!    No / Yes to all / Cancel, remembered in [`Asked`]).
//! 3. [`import`] creates the table if needed and inserts every row inside a
//!    savepoint that is reverted on error or cancel.

use std::{
	cell::Cell,
	fs::File,
	io::{self, Read},
	path::{Path, PathBuf},
	rc::Rc,
};

use serde::{Deserialize, Serialize};

#[cfg(native)]
use crate::sqlite::{
	ObjectId, Value,
	conn::{Conn, Source as LogSource, generate_savepoint_name},
	ident,
	schema::{Create, Field, Table},
};
use crate::{
	csv::{self, Outcome, ParseOptions, Progress, Row},
	sqlite::{Error, Result},
};

/// How many rows type detection and the preview look at (DB4S's fixed 20).
pub const PREVIEW_ROWS: usize = 20;

/// The longest preview cell, in bytes (DB4S: 1024 characters).
pub const PREVIEW_CELL: usize = 1024;

/// What to do with rows that violate a uniqueness constraint (DB4S
/// "On conflict").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnConflict {
	/// Abort the import and roll it back.
	#[default]
	Abort,
	/// Skip the conflicting row (`INSERT OR IGNORE`).
	Ignore,
	/// Replace the existing row (`INSERT OR REPLACE`).
	Replace,
}

impl OnConflict {
	/// The `INSERT` modifier: empty, `OR IGNORE`, `OR REPLACE`.
	pub const fn sql(self) -> &'static str {
		match self {
			Self::Abort => "",
			Self::Ignore => "OR IGNORE",
			Self::Replace => "OR REPLACE",
		}
	}
}

/// The number conventions of a locale, for "Use local number
/// conventions": the decimal and digit-group separators.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NumberLocale {
	/// The decimal separator (`.` in English, `,` in German).
	pub decimal: char,
	/// The digit-group separator (`,` in English, `.` in German).
	pub group:   char,
}

impl NumberLocale {
	/// The C locale (Qt's `QLocale::c()`): `.` and `,`.
	pub const C: Self = Self { decimal: '.', group: ',' };
}

impl Default for NumberLocale {
	fn default() -> Self {
		Self::C
	}
}

/// Every option of the import dialog (defaults as DB4S's settings).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ImportOptions {
	/// The first row holds the column names.
	pub header:            bool,
	/// The field separator (`None`: lines are not split).
	pub separator:         Option<char>,
	/// The quote character (`None`: quotes are data).
	pub quote:             Option<char>,
	/// The file's encoding label (`UTF-8`, `UTF-16`, `ISO-8859-1`, any
	/// WHATWG label); a byte-order mark overrides it.
	pub encoding:          String,
	/// Trim whitespace around fields.
	pub trim:              bool,
	/// With several files, each goes into its own table named after it.
	pub separate_tables:   bool,
	/// Leave the new table's columns untyped.
	pub no_type_detection: bool,
	/// Read numbers with [`Self::locale`]'s separators, detecting types and
	/// storing them as numbers.
	pub local_conventions: bool,
	/// The user's locale's separators (used with
	/// [`Self::local_conventions`]).
	pub locale:            NumberLocale,
	/// Into an existing table: abort when a `NOT NULL` column without a
	/// default gets an empty value.
	pub fail_on_missing:   bool,
	/// Into an existing table: don't use column defaults for empty values.
	pub ignore_defaults:   bool,
	/// What to do on uniqueness conflicts.
	pub conflict:          OnConflict,
	/// Replace characters other than letters, digits and `_` in header
	/// names with `_`.
	pub sanitize_names:    bool,
}

impl Default for ImportOptions {
	fn default() -> Self {
		Self {
			header:            false,
			separator:         Some(','),
			quote:             Some('"'),
			encoding:          String::from("UTF-8"),
			trim:              true,
			separate_tables:   false,
			no_type_detection: false,
			local_conventions: false,
			locale:            NumberLocale::C,
			fail_on_missing:   false,
			ignore_defaults:   false,
			conflict:          OnConflict::Abort,
			sanitize_names:    false,
		}
	}
}

impl ImportOptions {
	const fn parse_options(&self) -> ParseOptions {
		ParseOptions { separator: self.separator, quote: self.quote, trim: self.trim }
	}

	/// The locale numbers are read with: the user's with local
	/// conventions, else C.
	const fn number_locale(&self) -> NumberLocale {
		if self.local_conventions {
			self.locale
		} else {
			NumberLocale::C
		}
	}
}

/// Where the CSV (or an imported SQL script) comes from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Source {
	/// A file, decoded with the chosen encoding.
	File(PathBuf),
	/// Text already in memory (Import from clipboard), read as is.
	Text(String),
	/// A file the window uploaded to the engine's host (by upload id); the
	/// host's daemon hands the engine its staged file instead.
	Staged(u64),
}

impl Source {
	/// The name DB4S proposes for the table: a file's name up to its first
	/// dot (`QFileInfo::baseName`); empty for text.
	pub fn table_name(&self) -> String {
		match self {
			Self::File(path) => table_name(path),
			Self::Text(_) | Self::Staged(_) => String::new(),
		}
	}
}

/// A file's name up to its first dot (`data.2024.csv` → `data`).
pub fn table_name(path: &Path) -> String {
	let name = path
		.file_name()
		.map_or_default(|n| n.to_string_lossy().into_owned());
	match name.split_once('.') {
		Some((base, _)) => base.to_owned(),
		None => name,
	}
}

/// One column of the table an import creates.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportField {
	/// Its name.
	pub name: String,
	/// `INTEGER`, `REAL`, `TEXT` or empty (no detection, or no data).
	pub ty:   String,
}

/// What the preview shows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preview {
	/// The columns.
	pub fields: Vec<ImportField>,
	/// The first data rows, cells cut at [`PREVIEW_CELL`] bytes; rows may
	/// be shorter or longer than [`Self::fields`].
	pub rows:   Vec<Vec<String>>,
}

/// Counts the bytes read from a file for progress.
struct Counting<R> {
	inner: R,
	count: Rc<Cell<u64>>,
}

impl<R: Read> Read for Counting<R> {
	fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
		let n = self.inner.read(buf)?;
		self
			.count
			.update(|count| count + u64::try_from(n).unwrap_or(0));
		Ok(n)
	}
}

/// Decodes a byte stream to UTF-8 (BOM sniffed and dropped, invalid
/// sequences replaced), as `QTextStream` with a codec does.
struct Decode<R> {
	inner:   R,
	decoder: encoding_rs::Decoder,
	input:   Vec<u8>,
	output:  Vec<u8>,
	at:      usize,
	done:    bool,
}

impl<R: Read> Read for Decode<R> {
	fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
		loop {
			if self.at < self.output.len() {
				let n = buf.len().min(self.output.len() - self.at);
				buf[..n].copy_from_slice(&self.output[self.at..self.at + n]);
				self.at += n;
				return Ok(n);
			}
			if self.done {
				return Ok(0);
			}
			let n = loop {
				match self.inner.read(&mut self.input) {
					Ok(n) => break n,
					Err(e) if e.kind() == io::ErrorKind::Interrupted => {},
					Err(e) => return Err(e),
				}
			};
			let last = n == 0;
			let room = self.decoder.max_utf8_buffer_length(n).unwrap_or(n * 3 + 16);
			self.output.clear();
			self.output.resize(room, 0);
			let (_, _, written, _) =
				self
					.decoder
					.decode_to_utf8(&self.input[..n], &mut self.output, last);
			self.output.truncate(written);
			self.at = 0;
			self.done = last;
		}
	}
}

/// An opened source: the decoded reader, its size and a counter of bytes
/// read.
struct Opened {
	reader: Box<dyn Read>,
	total:  Option<u64>,
	read:   Rc<Cell<u64>>,
}

fn open(source: &Source, encoding: &str) -> Result<Opened> {
	let read = Rc::new(Cell::new(0));
	match source {
		Source::File(path) => {
			let label = if encoding.trim().is_empty() {
				"UTF-8"
			} else {
				encoding.trim()
			};
			let encoding = encoding_rs::Encoding::for_label(label.as_bytes()).ok_or_else(|| {
				Error::Message(stencil_i18n::tr!("import.unknown_encoding", label = label))
			})?;
			let file = File::open(path)?;
			let total = file.metadata().ok().map(|m| m.len());
			let inner = Counting { inner: io::BufReader::new(file), count: Rc::clone(&read) };
			let reader = Decode {
				inner,
				decoder: encoding.new_decoder(),
				input: vec![0; 32 * 1024],
				output: Vec::new(),
				at: 0,
				done: false,
			};
			Ok(Opened { reader: Box::new(reader), total, read })
		},
		Source::Text(text) => {
			let text = text.strip_prefix('\u{feff}').unwrap_or(text);
			let total = u64::try_from(text.len()).ok();
			let inner =
				Counting { inner: io::Cursor::new(text.as_bytes().to_vec()), count: Rc::clone(&read) };
			Ok(Opened { reader: Box::new(inner), total, read })
		},
		Source::Staged(_) => Err(Error::Message(stencil_i18n::tr!("import.unstaged").into_owned())),
	}
}

/// Parses `source`: `limit` rows, or all with `progress` (DB4S shows the
/// progress dialog only for full parses).
pub(super) fn parse_source(
	source: &Source,
	options: &ImportOptions,
	limit: Option<usize>,
	progress: &mut dyn FnMut(Progress) -> bool,
	on_row: impl FnMut(usize, &Row<'_>) -> bool,
) -> Result<Outcome> {
	let opened = open(source, &options.encoding)?;
	let (total, read) = (opened.total, opened.read);
	let mut report = |_| progress(Progress { done: read.get(), total });
	Ok(csv::parse(opened.reader, &options.parse_options(), limit, &mut report, on_row)?)
}

/// A field name from a header cell (DB4S `generateFieldList`): sanitized
/// when asked, `field<N>` when empty.
fn field_name(header: Option<&str>, i: usize, sanitize: bool) -> String {
	let mut name = header.unwrap_or_default().to_owned();
	if sanitize {
		name = name
			.chars()
			.map(|c| {
				if c.is_alphanumeric() || c == '_' {
					c
				} else {
					'_'
				}
			})
			.collect();
	}
	if name.is_empty() {
		format!("field{}", i + 1)
	} else {
		name
	}
}

/// The type a column moves to after one more value (DB4S's detection):
/// `TEXT` is final; integers widen to `REAL` when a value is only a real.
/// (DB4S turns a `REAL` column that sees another real into `INTEGER`, a
/// slip; here it stays `REAL`.)
fn next_type(old: &str, value: &str, locale: NumberLocale) -> &'static str {
	let integer = parse_integer(value, locale).is_some();
	let real = parse_real(value, locale).is_some();
	match old {
		"INTEGER" if integer => "INTEGER",
		"INTEGER" if real => "REAL",
		"REAL" if real => "REAL",
		"" if integer => "INTEGER",
		"" if real => "REAL",
		_ => "TEXT",
	}
}

/// The columns an import creates (DB4S `generateFieldList`).
///
/// One per field
/// of the widest of the first [`PREVIEW_ROWS`] rows, named from the header
/// row or `field<N>`, typed from the data rows unless detection is off.
pub fn fields(source: &Source, options: &ImportOptions) -> Result<Vec<ImportField>> {
	let mut fields: Vec<ImportField> = Vec::new();
	let locale = options.number_locale();
	parse_source(source, options, Some(PREVIEW_ROWS), &mut |_| true, |n, row| {
		let header_row = n == 0 && options.header;
		for i in fields.len()..row.len() {
			let header = if header_row { row.get(i) } else { None };
			fields.push(ImportField {
				name: field_name(header, i, options.sanitize_names),
				ty:   String::new(),
			});
		}
		if !options.no_type_detection && !header_row {
			for (field, value) in fields.iter_mut().zip(row.iter()) {
				if field.ty != "TEXT" {
					field.ty = next_type(&field.ty, value, locale).to_owned();
				}
			}
		}
		true
	})?;
	Ok(fields)
}

/// The preview (DB4S `updatePreview`): [`fields`] and the data rows among
/// the first `rows` parsed rows (the header row is not data).
pub fn preview(source: &Source, options: &ImportOptions, rows: usize) -> Result<Preview> {
	let fields = fields(source, options)?;
	let mut out = Vec::new();
	if !fields.is_empty() {
		parse_source(source, options, Some(rows), &mut |_| true, |n, row| {
			if !(n == 0 && options.header) {
				out.push(
					row.iter()
						.map(|cell| cut(cell, PREVIEW_CELL).to_owned())
						.collect(),
				);
			}
			true
		})?;
	}
	Ok(Preview { fields, rows: out })
}

/// `text` cut to at most `max` bytes on a character boundary.
fn cut(text: &str, max: usize) -> &str {
	if text.len() <= max {
		return text;
	}
	&text[..text.floor_char_boundary(max)]
}

/// Whether two files have the same columns by name (DB4S "Match Similar"
/// checks every file whose header matches the selected one's).
pub fn similar(a: &[ImportField], b: &[ImportField]) -> bool {
	a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.name == b.name)
}

/// The user's answer to "There is already a table named '%1'. Do you want
/// to import the data into it?".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
	/// Import into it (and don't ask again for this table).
	Yes,
	/// Skip this file.
	No,
	/// Import into it and into every other existing table without asking.
	YesToAll,
	/// Stop importing (this and the remaining files).
	Cancel,
}

/// What to do with the current file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Decision {
	/// The file has no data: nothing to do.
	Empty,
	/// The table does not exist: create it and import.
	Create,
	/// Import into the existing table (already answered).
	Append,
	/// The table exists: ask the user ([`Asked::answer`]).
	Ask,
	/// The table exists with another column count: "There is already a
	/// table named '%1' and an import into an existing table is only
	/// possible if the number of columns match." Skip the file.
	Mismatch {
		/// The existing table's columns.
		table: usize,
		/// The file's columns.
		file:  usize,
	},
}

/// What to do after an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Proceed {
	/// Import this file.
	Import,
	/// Skip this file, continue with the next.
	Skip,
	/// Stop importing altogether.
	Stop,
}

/// The answers given during one import session (DB4S
/// `dontAskForExistingTableAgain`): tables answered Yes, tables the
/// session created, and Yes to all.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asked {
	tables: Vec<String>,
	all:    bool,
}

impl Asked {
	/// Whether importing into existing `table` needs the question.
	pub fn must_ask(&self, table: &str) -> bool {
		!self.all && !self.tables.iter().any(|t| t == table)
	}

	/// Records `answer` for `table` and says what to do.
	pub fn answer(&mut self, table: &str, answer: Answer) -> Proceed {
		match answer {
			Answer::Yes => {
				self.tables.push(table.to_owned());
				Proceed::Import
			},
			Answer::YesToAll => {
				self.all = true;
				Proceed::Import
			},
			Answer::No => Proceed::Skip,
			Answer::Cancel => Proceed::Stop,
		}
	}

	/// Remembers that the session created `table`: later files go into it
	/// without asking.
	pub fn created(&mut self, table: &str) {
		self.tables.push(table.to_owned());
	}
}

#[cfg(native)]
/// The existing relation named `table` in `main`, if any.
fn existing<'a>(conn: &'a Conn, table: &str) -> Option<crate::sqlite::schema::Relation<'a>> {
	conn.schema().relation(&ObjectId::main(table))
}

#[cfg(native)]
/// Decides how a file with `fields` goes into `table` (DB4S `importCsv`'s
/// checks before it writes anything).
pub fn decide(conn: &Conn, table: &str, fields: &[ImportField], asked: &Asked) -> Decision {
	if fields.is_empty() {
		return Decision::Empty;
	}
	match existing(conn, table) {
		None => Decision::Create,
		Some(relation) if relation.fields().len() != fields.len() => {
			Decision::Mismatch { table: relation.fields().len(), file: fields.len() }
		},
		Some(_) if asked.must_ask(table) => Decision::Ask,
		Some(_) => Decision::Append,
	}
}

/// What a CSV import did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Imported {
	/// The table.
	pub table:   String,
	/// Rows inserted (header excluded; ignored conflicts included).
	pub rows:    u64,
	/// Whether the table was created.
	pub created: bool,
}

#[cfg(native)]
/// How an empty field is stored in an existing table's column (DB4S's
/// rules): its default unless defaults are ignored; else `0` in an
/// integer `NOT NULL` column, `''` in another `NOT NULL` column (or the
/// import fails when asked to); else `NULL`.
#[derive(Clone, Debug, PartialEq)]
enum Empty {
	Value(Value),
	Fail(String),
}

#[cfg(native)]
fn empty_rules(conn: &Conn, table: &str, options: &ImportOptions) -> Vec<Empty> {
	let Some(relation) = existing(conn, table) else {
		return Vec::new();
	};
	let mut rules = Vec::with_capacity(relation.fields().len());
	for field in relation.fields() {
		let rule = match field.default_value() {
			Some(default) if !options.ignore_defaults && !default.is_empty() => {
				Empty::Value(default_value(conn, default))
			},
			_ if field.is_not_null() => {
				if options.fail_on_missing {
					Empty::Fail(field.name.clone())
				} else if field.is_integer() {
					Empty::Value(Value::Text(String::from("0")))
				} else {
					Empty::Value(Value::Text(String::new()))
				}
			},
			_ => Empty::Value(Value::Null),
		};
		rules.push(rule);
	}
	rules
}

#[cfg(native)]
/// A column default's value. DB4S binds the default's SQL text itself
/// (`'abc'` with its quotes); evaluating it stores what the column would
/// get from SQLite. Expressions that can't be evaluated alone are bound as
/// text like DB4S.
fn default_value(conn: &Conn, default: &str) -> Value {
	let sql = format!("SELECT {default};");
	conn
		.raw()
		.and_then(|db| Ok(db.query_row(&sql, [], |row| row.get::<_, Value>(0))?))
		.unwrap_or_else(|_| Value::Text(default.to_owned()))
}

#[cfg(native)]
/// Imports `source` into `table` in `main` (DB4S `importCsv` after [`decide`]).
///
/// Creates the table from [`fields`] unless it
/// exists (then the columns must match in number), inserts every data row
/// with the conflict strategy inside savepoint `db4s_csvimport_<time>`,
/// reverted when a row fails or `progress` cancels (then the error is
/// [`Error::Interrupted`]). The savepoint stays until Write Changes.
pub fn import(
	conn: &mut Conn,
	source: &Source,
	table: &str,
	options: &ImportOptions,
	progress: &mut dyn FnMut(Progress) -> bool,
) -> Result<Imported> {
	let _span = tracing::debug_span!("sqlite_import").entered();
	let fields = fields(source, options)?;
	if fields.is_empty() {
		return Ok(Imported { table: table.to_owned(), rows: 0, created: false });
	}
	let into_existing = match existing(conn, table) {
		Some(relation) if relation.fields().len() != fields.len() => {
			return Err(Error::Message(stencil_i18n::tr!("import.column_mismatch", table = table)));
		},
		Some(_) => true,
		None => false,
	};

	let savepoint = generate_savepoint_name("csvimport");
	conn.set_savepoint(&savepoint).map_err(|e| {
		Error::Message(stencil_i18n::tr!("import.restore_failed", error = e.to_string()))
	})?;

	match insert_all(conn, source, table, &fields, into_existing, options, progress) {
		Ok(rows) => {
			if !into_existing {
				conn.reload_schema()?;
			}
			Ok(Imported { table: table.to_owned(), rows, created: !into_existing })
		},
		Err(failure) => {
			conn.revert_to_savepoint(&savepoint)?;
			Err(failure)
		},
	}
}

#[cfg(native)]
/// Creates the table if needed and inserts the rows; errors carry DB4S's
/// wording.
fn insert_all(
	conn: &Conn,
	source: &Source,
	table: &str,
	fields: &[ImportField],
	into_existing: bool,
	options: &ImportOptions,
	progress: &mut dyn FnMut(Progress) -> bool,
) -> Result<u64> {
	let failed = |record: usize, message: String| {
		let message = if record > 0 {
			stencil_i18n::tr!("import.failed_record", record = record, message = message)
		} else {
			stencil_i18n::tr!("import.failed", message = message)
		};
		Error::Message(message)
	};

	let empty = if into_existing {
		empty_rules(conn, table, options)
	} else {
		let mut definition = Table::new(table);
		definition.fields.extend(
			fields
				.iter()
				.map(|f| Field::new(f.name.clone(), f.ty.clone())),
		);
		let sql = definition.sql("main", Create::Plain);
		conn.log().push(LogSource::App, sql.as_str());
		conn
			.raw()?
			.execute_batch(&sql)
			.map_err(|e| failed(0, stencil_i18n::tr!("import.create_table", error = e.to_string())))?;
		Vec::new()
	};

	let placeholders: Vec<String> = (1..=fields.len()).map(|i| format!("?{i}")).collect();
	let sql = format!(
		"INSERT {} INTO {} VALUES({})",
		options.conflict.sql(),
		ident::quote(table),
		placeholders.join(",")
	);
	conn.log().push(LogSource::App, sql.as_str());
	let db = conn.raw()?;
	let mut stmt = db
		.prepare(&sql)
		.map_err(|e| failed(0, format!("Could not prepare INSERT statement: {e}")))?;

	let locale = options.local_conventions.then_some(options.locale);
	let mut rows = 0;
	let mut last = 0;
	let mut row_error: Option<String> = None;
	let outcome = parse_source(source, options, None, progress, |n, row| {
		last = n;
		if n == 0 && options.header {
			return true;
		}
		match insert_row(&mut stmt, row, fields.len(), into_existing, &empty, locale) {
			Ok(()) => {
				rows += 1;
				true
			},
			Err(message) => {
				row_error = Some(message);
				false
			},
		}
	})?;

	match outcome {
		Outcome::Success => Ok(rows),
		Outcome::Cancelled => Err(Error::Interrupted),
		Outcome::Aborted => Err(failed(
			last,
			stencil_i18n::tr!("import.insert_row", error = row_error.unwrap_or_default()),
		)),
		Outcome::UnexpectedEof => {
			Err(failed(last, stencil_i18n::tr!("import.unexpected_eof").into_owned()))
		},
	}
}

#[cfg(native)]
/// Binds one row and runs the `INSERT`. Missing fields stay `NULL`, extra
/// fields are dropped.
fn insert_row(
	stmt: &mut rusqlite::Statement<'_>,
	row: &Row<'_>,
	columns: usize,
	into_existing: bool,
	empty: &[Empty],
	locale: Option<NumberLocale>,
) -> std::result::Result<(), String> {
	stmt.clear_bindings();
	for (i, value) in row.iter().take(columns).enumerate() {
		let index = i + 1;
		let bound = if value.is_empty() {
			match empty.get(i) {
				Some(Empty::Fail(name)) if into_existing => {
					return Err(format!("field '{name}' must not be empty"));
				},
				Some(Empty::Value(value)) if into_existing => stmt.raw_bind_parameter(index, value),
				// Empty values in new tables are NULL, the default binding.
				_ => Ok(()),
			}
		} else {
			match locale.and_then(|locale| number(value, locale)) {
				Some(number) => stmt.raw_bind_parameter(index, number),
				None => stmt.raw_bind_parameter(index, value),
			}
		};
		bound.map_err(|e| e.to_string())?;
	}
	stmt.raw_execute().map(drop).map_err(|e| e.to_string())
}

/// How an import ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImportOutcome {
	/// A CSV file went into a table.
	Csv(Imported),
	/// A SQL script ran; foreign keys are violated after it with
	/// `violations` (checked while they are on).
	Sql {
		/// `PRAGMA foreign_key_check` found violations.
		violations: bool,
	},
}

/// A script's text: a byte-order mark picks the encoding and goes (DB4S
/// `removeBom`); without one it is UTF-8.
pub fn script_text(bytes: &[u8]) -> String {
	match encoding_rs::Encoding::for_bom(bytes) {
		Some((encoding, len)) => encoding
			.decode_without_bom_handling(&bytes[len..])
			.0
			.into_owned(),
		None => String::from_utf8_lossy(bytes).into_owned(),
	}
}

#[cfg(native)]
/// Runs the SQL script from `source` (DB4S `importDatabaseFromSQL`).
///
/// Defers foreign keys for the script, runs it in `mode` with
/// `progress` (bytes; `false` stops it with [`Error::Interrupted`]),
/// checks foreign keys and puts `defer_foreign_keys` back. Returns
/// whether foreign keys are violated after it.
pub fn import_sql(
	conn: &mut Conn,
	source: &Source,
	mode: crate::sqlite::run::Batch,
	progress: &mut dyn FnMut(crate::sqlite::run::Progress) -> bool,
) -> Result<bool> {
	let sql: std::borrow::Cow<'_, str> = match source {
		Source::File(path) => script_text(&std::fs::read(path)?).into(),
		Source::Text(text) => text.into(),
		Source::Staged(_) => {
			return Err(Error::Message(stencil_i18n::tr!("import.unstaged").into_owned()));
		},
	};
	let deferred = conn
		.pragma("main", "defer_foreign_keys")
		.unwrap_or(Value::Integer(0));
	conn.set_pragma("main", "defer_foreign_keys", "1")?;
	let result = crate::sqlite::run::batch(conn, &sql, mode, progress).map(|()| {
		let checks = conn
			.pragma("main", "foreign_keys")
			.is_ok_and(|v| v == Value::Integer(1));
		checks
			&& conn
				.query_value("PRAGMA foreign_key_check")
				.is_ok_and(|v| !v.is_null())
	});
	// Best effort, like DB4S: the import's outcome is what matters.
	let _ = conn.set_pragma("main", "defer_foreign_keys", &deferred.text());
	result
}

#[cfg(native)]
/// A value read with local conventions: an integer, else a real.
fn number(text: &str, locale: NumberLocale) -> Option<Value> {
	parse_integer(text, locale)
		.map(Value::Integer)
		.or_else(|| parse_real(text, locale).map(Value::Real))
}

/// The sign and digits of a number with group separators removed, as
/// `QLocale` accepts them: surrounding whitespace ignored, groups of three
/// after a first group of one to three digits.
fn integer_digits(text: &str, group: char) -> Option<(bool, String)> {
	let text = text.trim();
	let (negative, digits) = match text.strip_prefix('-') {
		Some(rest) => (true, rest),
		None => (false, text.strip_prefix('+').unwrap_or(text)),
	};
	if digits.is_empty() {
		return None;
	}
	let groups: Vec<&str> = digits.split(group).collect();
	let valid = groups
		.iter()
		.all(|g| !g.is_empty() && g.bytes().all(|b| b.is_ascii_digit()))
		&& (groups.len() == 1 || (groups[0].len() <= 3 && groups[1..].iter().all(|g| g.len() == 3)));
	valid.then(|| (negative, groups.concat()))
}

/// `text` as a 64-bit integer the way `QLocale::toLongLong` reads it.
pub fn parse_integer(text: &str, locale: NumberLocale) -> Option<i64> {
	let (negative, digits) = integer_digits(text, locale.group)?;
	let text = if negative {
		format!("-{digits}")
	} else {
		digits
	};
	text.parse().ok()
}

/// `text` as a double the way `QLocale::toDouble` reads it: optional sign,
/// grouped integer part, decimal separator, exponent; `inf` and `nan`.
pub fn parse_real(text: &str, locale: NumberLocale) -> Option<f64> {
	let trimmed = text.trim();
	let unsigned = trimmed.strip_prefix(['+', '-']).unwrap_or(trimmed);
	if unsigned.eq_ignore_ascii_case("inf") || unsigned.eq_ignore_ascii_case("nan") {
		return trimmed.to_ascii_lowercase().parse().ok();
	}
	let (mantissa, exponent) = match unsigned.find(['e', 'E']) {
		Some(at) => (&unsigned[..at], Some(&unsigned[at + 1..])),
		None => (unsigned, None),
	};
	let (int_part, frac_part) = match mantissa.split_once(locale.decimal) {
		Some((int_part, frac_part)) => (int_part, Some(frac_part)),
		None => (mantissa, None),
	};
	if int_part.is_empty() && frac_part.is_none_or(str::is_empty) {
		return None;
	}
	let int_digits = if int_part.is_empty() {
		String::new()
	} else {
		integer_digits(int_part, locale.group)?.1
	};
	if frac_part.is_some_and(|f| !f.bytes().all(|b| b.is_ascii_digit())) {
		return None;
	}
	let mut normalized = String::with_capacity(trimmed.len() + 2);
	if trimmed.starts_with('-') {
		normalized.push('-');
	}
	normalized.push_str(if int_digits.is_empty() {
		"0"
	} else {
		&int_digits
	});
	if let Some(frac) = frac_part.filter(|f| !f.is_empty()) {
		normalized.push('.');
		normalized.push_str(frac);
	}
	if let Some(exponent) = exponent {
		let digits = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
		if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
			return None;
		}
		normalized.push('e');
		normalized.push_str(exponent);
	}
	normalized.parse().ok()
}

#[cfg(test)]
mod tests {
	use std::io::Write as _;

	use super::{
		Answer, Asked, Decision, ImportField, ImportOptions, NumberLocale, OnConflict, Proceed,
		Source, decide, fields, import, import_sql, parse_integer, parse_real, preview, script_text,
		table_name,
	};
	use crate::sqlite::{
		Value,
		conn::{Conn, OpenOptions, Target},
		run::Batch,
	};

	fn memory() -> Conn {
		let mut conn = Conn::new();
		conn.open(Target::Memory, &OpenOptions::default()).unwrap();
		conn
	}

	fn text(csv: &str) -> Source {
		Source::Text(csv.to_owned())
	}

	fn field(name: &str, ty: &str) -> ImportField {
		ImportField { name: name.into(), ty: ty.into() }
	}

	fn rows(conn: &Conn, sql: &str) -> Vec<Vec<Value>> {
		conn.fetch_all(sql, None).unwrap().rows
	}

	#[test]
	fn types_are_detected_over_the_data_rows() {
		let opts = ImportOptions { header: true, ..ImportOptions::default() };
		let csv = "id,price,name,mixed,empty\n1,2,a,3,\n2,2.5,b,x,\n3,4.25,c,4,\n";
		assert_eq!(fields(&text(csv), &opts).unwrap(), [
			field("id", "INTEGER"),
			field("price", "REAL"),
			field("name", "TEXT"),
			field("mixed", "TEXT"),
			field("empty", "TEXT"),
		]);
		let off = ImportOptions { no_type_detection: true, ..opts };
		assert!(
			fields(&text(csv), &off)
				.unwrap()
				.iter()
				.all(|f| f.ty.is_empty())
		);
	}

	#[test]
	fn field_names_from_header_or_generated() {
		let opts = ImportOptions { header: true, sanitize_names: true, ..ImportOptions::default() };
		let names: Vec<String> = fields(&text("first name,,a-b\n1,2,3,4\n"), &opts)
			.unwrap()
			.into_iter()
			.map(|f| f.name)
			.collect();
		assert_eq!(names, ["first_name", "field2", "a_b", "field4"]);
		let names: Vec<String> = fields(&text("x,y\n"), &ImportOptions::default())
			.unwrap()
			.into_iter()
			.map(|f| f.name)
			.collect();
		assert_eq!(names, ["field1", "field2"]);
	}

	#[test]
	fn preview_skips_the_header_and_cuts_long_cells() {
		let long = "é".repeat(600);
		let opts = ImportOptions { header: true, ..ImportOptions::default() };
		let p = preview(&text(&format!("a,b\n1,{long}\n2\n")), &opts, 20).unwrap();
		assert_eq!(p.fields.len(), 2);
		assert_eq!(p.rows.len(), 2);
		assert_eq!(p.rows[0][1].len(), 1024);
		assert_eq!(p.rows[1], ["2"]);
	}

	#[test]
	fn locale_numbers() {
		let de = NumberLocale { decimal: ',', group: '.' };
		assert_eq!(parse_integer(" 1,234 ", NumberLocale::C), Some(1234));
		assert_eq!(parse_integer("12,34", NumberLocale::C), None);
		assert_eq!(parse_integer("1.234.567", de), Some(1_234_567));
		assert_eq!(parse_integer("9223372036854775808", NumberLocale::C), None);
		assert_eq!(parse_real("1.234,5", de), Some(1234.5));
		assert_eq!(parse_real("-.5e2", NumberLocale::C), Some(-50.0));
		assert_eq!(parse_real("1e", NumberLocale::C), None);
		assert_eq!(parse_real("", NumberLocale::C), None);
		assert_eq!(parse_real("abc", NumberLocale::C), None);
	}

	#[test]
	fn import_creates_typed_table_and_reads_files_with_encodings() {
		let mut conn = memory();
		let mut file = tempfile::NamedTempFile::new().unwrap();
		// "Größe" in Latin-1.
		file.write_all(b"name,n\nGr\xf6\xdfe,1\n,2\n").unwrap();
		let opts =
			ImportOptions { header: true, encoding: "ISO-8859-1".into(), ..ImportOptions::default() };
		let source = Source::File(file.path().to_path_buf());
		let done = import(&mut conn, &source, "t", &opts, &mut |_| true).unwrap();
		assert_eq!((done.rows, done.created), (2, true));
		assert!(conn.dirty());
		assert_eq!(rows(&conn, "SELECT name, n, typeof(n) FROM t"), [
			vec![Value::Text("Größe".into()), Value::Integer(1), Value::Text("integer".into())],
			vec![Value::Null, Value::Integer(2), Value::Text("integer".into())],
		]);
	}

	#[test]
	fn existing_tables_ask_once_and_refuse_other_column_counts() {
		let mut conn = memory();
		conn
			.execute("CREATE TABLE t(a, b);", crate::sqlite::conn::Source::App)
			.unwrap();
		let mut asked = Asked::default();
		let two = [field("a", ""), field("b", "")];
		assert_eq!(decide(&conn, "t", &two, &asked), Decision::Ask);
		assert_eq!(decide(&conn, "t", &two[..1], &asked), Decision::Mismatch { table: 2, file: 1 });
		assert_eq!(decide(&conn, "new", &two, &asked), Decision::Create);
		assert_eq!(decide(&conn, "t", &[], &asked), Decision::Empty);
		assert_eq!(asked.answer("t", Answer::Yes), Proceed::Import);
		assert_eq!(decide(&conn, "t", &two, &asked), Decision::Append);
		assert_eq!(decide(&conn, "u", &two, &asked), Decision::Create);
		conn
			.execute("CREATE TABLE u(a, b);", crate::sqlite::conn::Source::App)
			.unwrap();
		assert_eq!(decide(&conn, "u", &two, &asked), Decision::Ask);
		assert_eq!(asked.answer("u", Answer::YesToAll), Proceed::Import);
		assert!(!asked.must_ask("anything"));
		assert_eq!(Asked::default().answer("t", Answer::Cancel), Proceed::Stop);

		let err = import(&mut conn, &text("1\n"), "t", &ImportOptions::default(), &mut |_| true)
			.unwrap_err();
		assert!(err.to_string().contains("number of columns match"), "{err}");
	}

	#[test]
	fn empty_values_in_existing_tables_follow_db4s_rules() {
		let mut conn = memory();
		conn
			.execute(
				"CREATE TABLE t(id INTEGER, d TEXT DEFAULT 'dflt', ni INTEGER NOT NULL, nt TEXT NOT \
				 NULL, n TEXT);",
				crate::sqlite::conn::Source::App,
			)
			.unwrap();
		let csv = text("1,,,,\n");
		import(&mut conn, &csv, "t", &ImportOptions::default(), &mut |_| true).unwrap();
		let ignore = ImportOptions { ignore_defaults: true, ..ImportOptions::default() };
		import(&mut conn, &csv, "t", &ignore, &mut |_| true).unwrap();
		assert_eq!(rows(&conn, "SELECT id, d, ni, typeof(ni), nt, n FROM t ORDER BY rowid"), [
			vec![
				Value::Integer(1),
				Value::Text("dflt".into()),
				Value::Integer(0),
				Value::Text("integer".into()),
				Value::Text(String::new()),
				Value::Null,
			],
			vec![
				Value::Integer(1),
				Value::Null,
				Value::Integer(0),
				Value::Text("integer".into()),
				Value::Text(String::new()),
				Value::Null,
			],
		]);

		let fail = ImportOptions { fail_on_missing: true, ..ImportOptions::default() };
		let before = rows(&conn, "SELECT count(*) FROM t");
		let err =
			import(&mut conn, &text("2,x,5,y,z\n3,x,,y,z\n"), "t", &fail, &mut |_| true).unwrap_err();
		assert!(
			err.to_string()
				.starts_with("Error importing data from record number 1."),
			"{err}"
		);
		assert_eq!(rows(&conn, "SELECT count(*) FROM t"), before, "the failed import is reverted");
	}

	#[test]
	fn conflicts_abort_ignore_or_replace() {
		let mut conn = memory();
		conn
			.execute("CREATE TABLE t(id INTEGER PRIMARY KEY, v);", crate::sqlite::conn::Source::App)
			.unwrap();
		conn
			.execute("INSERT INTO t VALUES(1, 'old');", crate::sqlite::conn::Source::App)
			.unwrap();
		let csv = text("2,new\n1,new\n");
		assert!(import(&mut conn, &csv, "t", &ImportOptions::default(), &mut |_| true).is_err());
		assert_eq!(rows(&conn, "SELECT count(*) FROM t"), [[Value::Integer(1)]]);
		let ignore = ImportOptions { conflict: OnConflict::Ignore, ..ImportOptions::default() };
		import(&mut conn, &csv, "t", &ignore, &mut |_| true).unwrap();
		assert_eq!(rows(&conn, "SELECT v FROM t WHERE id = 1"), [[Value::Text("old".into())]]);
		let replace = ImportOptions { conflict: OnConflict::Replace, ..ImportOptions::default() };
		import(&mut conn, &csv, "t", &replace, &mut |_| true).unwrap();
		assert_eq!(rows(&conn, "SELECT v FROM t WHERE id = 1"), [[Value::Text("new".into())]]);
	}

	#[test]
	fn local_conventions_store_numbers_cancel_reverts() {
		let mut conn = memory();
		let opts = ImportOptions {
			separator: Some(';'),
			local_conventions: true,
			locale: NumberLocale { decimal: ',', group: '.' },
			..ImportOptions::default()
		};
		import(&mut conn, &text("1.000;2,5;x\n"), "t", &opts, &mut |_| true).unwrap();
		assert_eq!(rows(&conn, "SELECT * FROM t"), [[
			Value::Integer(1000),
			Value::Real(2.5),
			Value::Text("x".into())
		]]);

		let err = import(&mut conn, &text("1;2;3\n"), "u", &opts, &mut |_| false).unwrap_err();
		assert!(matches!(err, crate::sqlite::Error::Interrupted));
		assert!(
			conn
				.schema()
				.relation(&crate::sqlite::ObjectId::main("u"))
				.is_none(),
			"cancel drops the new table"
		);

		let err = import(&mut conn, &text("\"open\n"), "v", &ImportOptions::default(), &mut |_| true)
			.unwrap_err();
		assert!(err.to_string().contains("Unexpected end of file"), "{err}");
	}

	#[test]
	fn byte_order_marks_pick_the_encoding_and_go() {
		assert_eq!(script_text(b"\xEF\xBB\xBFSELECT 1;"), "SELECT 1;");
		let utf16: Vec<u8> = [0xff, 0xfe]
			.into_iter()
			.chain("SELECT 'é';".encode_utf16().flat_map(u16::to_le_bytes))
			.collect();
		assert_eq!(script_text(&utf16), "SELECT 'é';");
		assert_eq!(script_text(b"SELECT 2;"), "SELECT 2;");
	}

	/// A memory database with foreign keys on and `sql` run.
	fn keyed(sql: &str) -> Conn {
		let mut conn = Conn::new();
		conn
			.open(Target::Memory, &OpenOptions { foreign_keys: true, ..OpenOptions::default() })
			.unwrap();
		conn
			.execute_clean(sql, crate::sqlite::conn::Source::App)
			.unwrap();
		conn
	}

	/// `sql` as a script file.
	fn script(sql: &[u8]) -> (tempfile::NamedTempFile, Source) {
		let mut file = tempfile::NamedTempFile::new().unwrap();
		file.write_all(sql).unwrap();
		let source = Source::File(file.path().to_path_buf());
		(file, source)
	}

	#[test]
	fn sql_imports_report_foreign_key_violations_and_restore_deferral() {
		let mut conn = keyed(
			"CREATE TABLE p(id INTEGER PRIMARY KEY); CREATE TABLE c(p INTEGER REFERENCES p(id));",
		);
		let (_ok, ok) = script(b"\xEF\xBB\xBFINSERT INTO p VALUES(1); INSERT INTO c VALUES(1);");
		assert!(!import_sql(&mut conn, &ok, Batch::Revertible, &mut |_| true).unwrap());
		assert_eq!(conn.query_value("SELECT count(*) FROM c").unwrap(), Value::Integer(1));
		assert_eq!(conn.pragma("main", "defer_foreign_keys").unwrap(), Value::Integer(0));
		// Deferred, the dangling child goes in; the check then reports it.
		let bad = text("INSERT INTO c VALUES(7);");
		assert!(import_sql(&mut conn, &bad, Batch::Revertible, &mut |_| true).unwrap());
		assert_eq!(conn.pragma("main", "defer_foreign_keys").unwrap(), Value::Integer(0));
	}

	#[test]
	fn failed_sql_imports_name_the_statement_and_stops_say_so() {
		let mut conn = keyed("CREATE TABLE t(x);");
		let (_bad, bad) = script(b"INSERT INTO t VALUES(1);\nINSERT INTO nowhere VALUES(2);");
		let message = import_sql(&mut conn, &bad, Batch::Revertible, &mut |_| true)
			.unwrap_err()
			.to_string();
		assert!(message.contains("#2") && message.contains("nowhere"), "{message}");
		// Revertible: the first insert went back too.
		assert_eq!(conn.query_value("SELECT count(*) FROM t").unwrap(), Value::Integer(0));
		let fine = text("INSERT INTO t VALUES(1); INSERT INTO t VALUES(2);");
		let stopped = import_sql(&mut conn, &fine, Batch::Revertible, &mut |_| false).unwrap_err();
		assert!(matches!(stopped, crate::sqlite::Error::Interrupted));
	}

	#[test]
	fn table_names_stop_at_the_first_dot() {
		assert_eq!(table_name(std::path::Path::new("/x/data.2024.csv")), "data");
		assert_eq!(table_name(std::path::Path::new("plain")), "plain");
	}
}
