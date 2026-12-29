//! Import ▸ Table from CSV file… and Table from CSV data in Clipboard…
//! (DB4S `ImportCsvDialog`): one or more text files (or the clipboard's
//! text) into tables, with a live preview of what the options make of the
//! selected file.
//!
//! The dialog: with several files a list of them (checkbox, name, its own
//! table name while *Separate tables* is on, a status note; Select All /
//! Deselect All, Match Similar); the options (table name, column names in
//! the first line, field separator, quote character, encoding, trim; the
//! advanced ones folded: no type detection, local number conventions, fail
//! on missing values, ignore default values, conflict strategy, sanitized
//! column names) beside a read-only kit grid previewing the first
//! [`import::PREVIEW_ROWS`] rows, re-read on every change. Import runs
//! file by file: [`import::decide`] first (an existing table asks inline,
//! Yes / No / Yes to all / Cancel, remembered for the dialog's life; a
//! different column count skips the file with DB4S's warning), then
//! [`import::import`] as a job with progress and Stop (reverted on error
//! or Stop). Files imported stay listed as done; the dialog closes once
//! none is left. The options are remembered for next time.
//!
//! World words (`sqlite dialogs …` while it is open) are `Verb`'s.

#[cfg(native)]
use std::num::NonZero;
use std::{
	cell::RefCell,
	collections::VecDeque,
	rc::{Rc, Weak},
	sync::Arc,
};

use stencil_db::sqlite::{
	import::{
		self, Answer, Decision, ImportOptions, ImportOutcome, Imported, NumberLocale, OnConflict,
		Preview, Proceed, Source,
	},
	ops::{self, CsvReply, Op},
};
use stencil_i18n::tr;
use stencil_kit::{
	CheckAction, Checkbox, Combo, ComboAction, Dialog, DialogHandle, DialogSize, Empty, EmptySkin,
	FieldAction, NumberAction, NumberField, NumberRange, Select, SelectAction, SelectOption,
	TextField, ToastLevel, Toolbar,
	grid::{Cell, CellKind, EditMode, GridData, GridHandle, GridModel, Header},
};
use stencil_ui::{Document, NodeId, RetainedComponent, Tag, ui};
#[cfg(native)]
use stencil_window::grammar::OnOff;
use stencil_window::{
	grammar::Grammar,
	system::{DialogResult, FileFilter, OpenDialog, Pick},
};
use tern_icons::Icon;

use super::ImportFile;
#[cfg(native)]
use super::Words;
use crate::{settings::sqlite::DialogMemory, view::Tern};

/// The table name DB4S proposes for clipboard text: the base name of the
/// temporary file it writes it to (`csv_clipboard.XXXXXX`).
const CLIPBOARD_TABLE: &str = "csv_clipboard";

/// The field separators offered by name (DB4S's combo).
const SEPARATORS: [char; 4] = [',', ';', '\t', '|'];

/// The quote characters offered by name.
const QUOTES: [char; 2] = ['"', '\''];

/// The encodings offered by name; anything else is Other.
const ENCODINGS: [&str; 3] = ["UTF-8", "UTF-16", "ISO-8859-1"];

/// The Other encoding choice.
const OTHER_ENCODING: &str = "Other";

/// Encoding labels the Other field suggests (WHATWG labels the engine
/// decodes).
const MORE_ENCODINGS: [&str; 14] = [
	"windows-1252",
	"windows-1251",
	"windows-1250",
	"ISO-8859-2",
	"ISO-8859-15",
	"KOI8-R",
	"macintosh",
	"Shift_JIS",
	"EUC-JP",
	"GBK",
	"gb18030",
	"Big5",
	"EUC-KR",
	"UTF-16BE",
];

/// What the native dialogs Import CSV opened ask.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
	/// Choose text files (the open dialog).
	Files,
}

/// A separator or quote choice as its select holds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CharPick {
	/// One of the named characters.
	Char(char),
	/// No quote character (quotes are data).
	None,
	/// A printable character typed in.
	Other,
	/// A character by its code (0: none).
	Code,
}

impl CharPick {
	/// Serialized option id for `Select`.
	fn id(self) -> String {
		match self {
			Self::Char(c) => format!("c:{c}"),
			Self::None => String::from("none"),
			Self::Other => String::from("other"),
			Self::Code => String::from("code"),
		}
	}

	/// Parses an option id back into a [`CharPick`].
	fn from_id(s: &str) -> Option<Self> {
		match s {
			"none" => Some(Self::None),
			"other" => Some(Self::Other),
			"code" => Some(Self::Code),
			_ => s
				.strip_prefix("c:")
				.and_then(|r| r.chars().next())
				.map(Self::Char),
		}
	}
}

/// A separator or quote setting: the choice, the typed character and the
/// code (DB4S keeps all three, showing the field the choice needs).
#[derive(Clone, Debug, PartialEq, Eq)]
struct CharSetting {
	/// The choice.
	pick:  CharPick,
	/// Other (printable): the typed text (its first character counts).
	other: String,
	/// Other (code): the code point.
	code:  u32,
}

impl CharSetting {
	/// The setting picking `pick`, the typed fields empty.
	#[cfg(native)]
	const fn pick(pick: CharPick) -> Self {
		Self { pick, other: String::new(), code: 0 }
	}

	/// Other (printable) with `text` typed.
	#[cfg(native)]
	fn other(text: &str) -> Self {
		Self { pick: CharPick::Other, other: text.to_owned(), code: 0 }
	}

	/// Other (code) with `code`.
	#[cfg(native)]
	const fn code(code: u32) -> Self {
		Self { pick: CharPick::Code, other: String::new(), code }
	}

	/// The setting showing `c` (DB4S `setSeparatorChar`/`setQuoteChar`):
	/// a named character, None when offered, a printable character typed
	/// in, else its code.
	fn of(c: Option<char>, presets: &[char], offers_none: bool) -> Self {
		let code = c.map_or_default(u32::from);
		let pick = match c {
			None if offers_none => CharPick::None,
			None => CharPick::Code,
			Some(c) if presets.contains(&c) => CharPick::Char(c),
			Some(c) if !c.is_control() => CharPick::Other,
			Some(_) => CharPick::Code,
		};
		let other = match (pick, c) {
			(CharPick::Other, Some(c)) => c.to_string(),
			_ => String::new(),
		};
		Self { pick, other, code }
	}

	/// The character it means (DB4S `currentSeparatorChar`): empty Other
	/// text and code 0 mean none.
	fn value(&self) -> Option<char> {
		match self.pick {
			CharPick::Char(c) => Some(c),
			CharPick::None => None,
			CharPick::Other => self.other.chars().next(),
			CharPick::Code => char::from_u32(self.code).filter(|c| *c != '\0'),
		}
	}
}

/// The encoding choice for `encoding` (DB4S `setEncoding`): a named one,
/// else Other with its label.
fn encoding_pick(encoding: &str) -> (&'static str, String) {
	ENCODINGS
		.iter()
		.find(|e| **e == encoding)
		.map_or_else(|| (OTHER_ENCODING, encoding.to_owned()), |e| (*e, String::new()))
}

/// The encoding chosen (DB4S `currentEncoding`): Other's label, UTF-8
/// while it is empty.
fn encoding_of(pick: &str, other: &str) -> String {
	if pick != OTHER_ENCODING {
		return pick.to_owned();
	}
	let other = other.trim();
	if other.is_empty() {
		String::from("UTF-8")
	} else {
		other.to_owned()
	}
}

/// The conflict strategy remembered as `word` (`""`, `IGNORE`, `REPLACE`).
fn conflict_of(word: &str) -> OnConflict {
	match word {
		"IGNORE" => OnConflict::Ignore,
		"REPLACE" => OnConflict::Replace,
		_ => OnConflict::Abort,
	}
}

/// How `conflict` is remembered.
const fn conflict_word(conflict: OnConflict) -> &'static str {
	match conflict {
		OnConflict::Abort => "",
		OnConflict::Ignore => "IGNORE",
		OnConflict::Replace => "REPLACE",
	}
}

/// The options last used (DB4S reads `importcsv/*` on open); `locale` is
/// the system's number conventions.
fn options_from(m: &DialogMemory, locale: NumberLocale) -> ImportOptions {
	ImportOptions {
		header: m.csv_header,
		separator: m.csv_separator,
		quote: m.csv_quote,
		encoding: if m.csv_encoding.trim().is_empty() {
			String::from("UTF-8")
		} else {
			m.csv_encoding.clone()
		},
		trim: m.csv_trim,
		separate_tables: m.csv_separate_tables,
		no_type_detection: m.csv_no_type_detection,
		local_conventions: m.csv_local_conventions,
		locale,
		fail_on_missing: m.csv_fail_on_missing,
		ignore_defaults: m.csv_ignore_defaults,
		conflict: conflict_of(&m.csv_conflict),
		sanitize_names: m.csv_sanitize,
	}
}

/// Remembers `o` for the next import (DB4S writes `importcsv/*` on
/// accept).
fn remember(m: &mut DialogMemory, o: &ImportOptions) {
	m.csv_header = o.header;
	m.csv_separator = o.separator;
	m.csv_quote = o.quote;
	m.csv_encoding.clone_from(&o.encoding);
	m.csv_trim = o.trim;
	m.csv_separate_tables = o.separate_tables;
	m.csv_no_type_detection = o.no_type_detection;
	m.csv_local_conventions = o.local_conventions;
	m.csv_fail_on_missing = o.fail_on_missing;
	m.csv_ignore_defaults = o.ignore_defaults;
	conflict_word(o.conflict).clone_into(&mut m.csv_conflict);
	m.csv_sanitize = o.sanitize_names;
}

/// The number conventions of locale `tag` (`de_DE.UTF-8`, `fr-CA`, `C`):
/// decimal comma with a dot or a no-break space between digit groups
/// where the language writes them so, else the C locale's.
fn locale_for(tag: &str) -> NumberLocale {
	let tag = tag.split('.').next().unwrap_or_default();
	let mut parts = tag.split(['_', '-']);
	let lang = parts.next().unwrap_or_default().to_ascii_lowercase();
	let region = parts.next().unwrap_or_default().to_ascii_uppercase();
	match (lang.as_str(), region.as_str()) {
		("de" | "it", "CH") => NumberLocale { decimal: '.', group: '\'' },
		(
			"de" | "es" | "it" | "nl" | "pt" | "da" | "id" | "tr" | "el" | "ro" | "hr" | "sl" | "sr"
			| "vi" | "ca",
			_,
		) => NumberLocale { decimal: ',', group: '.' },
		(
			"fr" | "ru" | "pl" | "cs" | "sk" | "sv" | "fi" | "nb" | "nn" | "no" | "uk" | "hu" | "bg"
			| "lt" | "lv" | "et" | "be" | "kk",
			_,
		) => NumberLocale { decimal: ',', group: '\u{a0}' },
		_ => NumberLocale::C,
	}
}

/// The conventions of the system's number format; a locale writing no
/// group separator gets the one its decimal separator leaves free.
fn locale_of(format: stencil_platform::NumberFormat) -> NumberLocale {
	let decimal = format.decimal;
	let group = format
		.group
		.filter(|g| *g != decimal)
		.unwrap_or(if decimal == ',' { '.' } else { ',' });
	NumberLocale { decimal, group }
}

/// The system's number conventions, for "Use local number conventions"
/// (DB4S `QLocale::system()`): an explicit `LC_ALL` / `LC_NUMERIC`
/// first, then the effective platform format (the regional settings
/// GUI launches carry, which have no locale variables), then `LANG`.
fn system_locale() -> NumberLocale {
	let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
	if let Some(tag) = env("LC_ALL").or_else(|| env("LC_NUMERIC")) {
		return locale_for(&tag);
	}
	if let Some(format) = stencil_platform::number_format() {
		return locale_of(format);
	}
	env("LANG").map_or(NumberLocale::C, |tag| locale_for(&tag))
}

/// The name proposed for `source`'s table: the file's base name, DB4S's
/// temporary file's for clipboard text.
fn default_table(source: &Source) -> String {
	match source {
		Source::File(path) => import::table_name(path),
		Source::Text(_) => String::from(CLIPBOARD_TABLE),
		Source::Staged(_) => String::new(),
	}
}

/// The table a file goes into (DB4S `importCsv`): with several files and
/// Separate tables its own name (its base name while that is empty), else
/// the dialog's table name.
fn table_for(several: bool, separate: bool, own: &str, source: &Source, name: &str) -> String {
	if several && separate {
		if own.is_empty() {
			default_table(source)
		} else {
			own.to_owned()
		}
	} else {
		name.to_owned()
	}
}

/// `n` rows, singular for one.
fn rows_text(n: u64) -> String {
	if n == 1 {
		String::from("1 row")
	} else {
		tr!("sqlite.dialogs_import_csv.n_rows", n = stencil_i18n::Arg::display(&n))
	}
}

/// Where a file is in this dialog's imports.
#[derive(Clone, Debug, PartialEq, Eq)]
enum FileState {
	/// Not imported yet.
	Waiting,
	/// Match Similar found its columns match the selected file's.
	Similar,
	/// Imported (rows).
	Imported(u64),
	/// It had no data.
	Empty,
	/// The user answered No to importing into the existing table.
	Declined,
	/// The existing table has another column count (DB4S's warning).
	Mismatch(Rc<str>),
}

impl FileState {
	/// Whether it is behind us (DB4S hides these rows).
	const fn done(&self) -> bool {
		matches!(self, Self::Imported(_) | Self::Empty | Self::Declined)
	}

	/// Its name in `state`.
	const fn code(&self) -> &'static str {
		match self {
			Self::Waiting => "waiting",
			Self::Similar => "similar",
			Self::Imported(_) => "imported",
			Self::Empty => "empty",
			Self::Declined => "declined",
			Self::Mismatch(_) => "mismatch",
		}
	}
}

/// One file (or the clipboard's text) to import.
struct Entry {
	/// What is read, as shown (a window file's path or name).
	source:  Source,
	/// What the engine reads: the same, or the upload of a window file to
	/// the engine's host.
	read:    Source,
	/// Its name (the file's, `Clipboard`).
	label:   String,
	/// The table it goes into with Separate tables (empty: its base name).
	table:   Rc<str>,
	/// Import it.
	checked: bool,
	/// Where it is.
	state:   FileState,
}

/// The separator or quote setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Which {
	/// Field separator.
	Separator,
	/// Quote character.
	Quote,
}

/// The on/off options, as world words name them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Grammar)]
enum Flag {
	/// Column names in first line.
	#[op("header")]
	Header,
	/// Trim fields.
	#[op("trim")]
	Trim,
	/// Separate tables.
	#[op("separate")]
	Separate,
	/// Disable data type detection.
	#[op("no-types")]
	NoTypes,
	/// Use local number conventions.
	#[op("local")]
	Local,
	/// Fail on missing values.
	#[op("fail-missing")]
	FailMissing,
	/// Ignore default values.
	#[op("ignore-defaults")]
	IgnoreDefaults,
	/// Replace non-alphanumeric characters in column names.
	#[op("sanitize")]
	Sanitize,
}

/// An import going through the checked files.
struct Run {
	/// Files still to go.
	queue: VecDeque<usize>,
	/// Rows imported per table so far.
	done:  Vec<(String, u64)>,
}

impl Run {
	/// Counts `rows` into `table`.
	fn add(&mut self, table: &str, rows: u64) {
		match self.done.iter_mut().find(|(t, _)| t == table) {
			Some((_, n)) => *n += rows,
			None => self.done.push((table.to_owned(), rows)),
		}
	}
}

/// The open Import CSV dialog.
pub(super) struct ImportCsv {
	/// The kit dialog.
	pub(super) handle: DialogHandle,
	/// The files (one entry for clipboard text).
	files:             Vec<Entry>,
	/// The file previewed.
	selected:          usize,
	/// The options.
	opts:              ImportOptions,
	/// Field separator choice.
	separator:         CharSetting,
	/// Quote choice.
	quote:             CharSetting,
	/// Encoding choice.
	enc_pick:          &'static str,
	/// Other encoding's label.
	enc_other:         String,
	/// The advanced options are shown.
	advanced:          bool,
	/// The Table name.
	name:              Rc<str>,
	/// The preview shown, shared with its grid.
	preview:           Rc<RefCell<Option<Preview>>>,
	/// Why the preview failed (the parser's or decoder's words).
	preview_error:     Option<String>,
	/// The preview asked for last.
	preview_seq:       u64,
	/// A preview is being read.
	previewing:        bool,
	/// Answers to "import into the existing table?" (for the dialog's
	/// life, as DB4S).
	asked:             import::Asked,
	/// The import running.
	run:               Option<Run>,
	/// The question shown: file and table.
	question:          Option<(usize, String)>,
}

impl ImportCsv {
	/// Whether several files are listed.
	const fn several(&self) -> bool {
		self.files.len() > 1
	}

	/// The table file `i` goes into.
	fn table_of(&self, i: usize) -> String {
		let e = &self.files[i];
		table_for(self.several(), self.opts.separate_tables, &e.table, &e.source, &self.name)
	}

	/// Files not done yet.
	fn left(&self) -> usize {
		self.files.iter().filter(|e| !e.state.done()).count()
	}

	/// Files to import on accept: checked and not done.
	fn queued(&self) -> VecDeque<usize> {
		(0..self.files.len())
			.filter(|&i| self.files[i].checked && !self.files[i].state.done())
			.collect()
	}

	/// Whether Import can run (DB4S `checkInput`): a table name unless
	/// each file names its own, and a file to import.
	fn can_accept(&self) -> bool {
		let named = (self.several() && self.opts.separate_tables) || !self.name.is_empty();
		self.run.is_none() && self.question.is_none() && named && self.has_selection()
	}

	fn has_selection(&self) -> bool {
		self.files.iter().any(|e| e.checked && !e.state.done())
	}

	fn all_selected(&self) -> bool {
		self.files.iter().all(|e| e.checked || e.state.done())
	}
}

/// The preview as the grid reads it.
struct Model<'a> {
	/// What is shown.
	preview: Option<&'a Preview>,
}

impl GridModel for Model<'_> {
	fn rows(&self) -> usize {
		self.preview.map_or_default(|p| p.rows.len())
	}

	fn columns(&self) -> usize {
		self.preview.map_or_default(|p| p.fields.len())
	}

	fn header(&self, col: usize) -> Header<'_> {
		let Some(field) = self.preview.and_then(|p| p.fields.get(col)) else {
			return Header::default();
		};
		if field.ty.is_empty() {
			Header::new(field.name.as_str()).title(tr!(
				"sqlite.dialogs_import_csv.value_no_type",
				value = stencil_i18n::Arg::display(&(field.name))
			))
		} else {
			Header::new(format!("{} \u{b7} {}", field.name, field.ty))
				.title(format!("{}: {}", field.name, field.ty))
		}
	}

	fn cell(&self, row: usize, col: usize) -> Cell<'_> {
		let Some(p) = self.preview else {
			return Cell::loading(CellKind::Plain);
		};
		let number = p
			.fields
			.get(col)
			.is_some_and(|f| f.ty == "INTEGER" || f.ty == "REAL");
		match p.rows.get(row).and_then(|r| r.get(col)) {
			Some(text) if !text.is_empty() => Cell::new(
				text.as_str(),
				if number {
					CellKind::Number
				} else {
					CellKind::Plain
				},
			),
			_ => Cell::new("", CellKind::Absent),
		}
	}

	fn edit_mode(&self, _: usize, _: usize) -> EditMode {
		EditMode::ReadOnly
	}
}

/// The preview grid's source: the dialog's preview, while it is open.
struct Previewed(Weak<RefCell<Option<Preview>>>);

impl GridData for Previewed {
	fn with_model(&self, f: &mut dyn FnMut(&dyn GridModel)) -> bool {
		let Some(preview) = self.0.upgrade() else {
			return false;
		};
		let Ok(preview) = preview.try_borrow() else {
			return false;
		};
		f(&Model { preview: preview.as_ref() });
		true
	}
}

// Opening.

/// Import ▸ Table from CSV file…: asks for the files (DB4S "Choose text
/// files").
pub(super) fn ask_files(app: &mut Tern, id: u64) {
	if !writable(app, id) {
		return;
	}
	let filter = |name: &str, ext: &str| FileFilter {
		name:       name.to_owned(),
		extensions: vec![ext.to_owned()],
	};
	let dialog = OpenDialog {
		title: Some(tr!("sqlite.dialogs_import_csv.choose_text_files").into_owned()),
		button: Some(tr!("sqlite.dialogs_import_csv.import").into_owned()),
		pick: Pick::Files,
		multiple: true,
		filters: vec![
			filter(&tr!("sqlite.dialogs_import_csv.comma_separated_values_files"), "csv"),
			filter(&tr!("sqlite.dialogs_import_csv.tab_separated_values_files"), "tsv"),
			filter(&tr!("sqlite.dialogs_import_csv.delimiter_separated_values_files"), "dsv"),
			filter(&tr!("sqlite.dialogs_import_csv.text_files"), "txt"),
			filter(&tr!("sqlite.dialogs_import_csv.concordance_dat_files"), "dat"),
			filter(&tr!("sqlite.dialogs_import_csv.all_files"), "*"),
		],
		..OpenDialog::default()
	};
	super::ask_open(app, id, dialog, super::Asked::Csv(Asked::Files));
}

/// A native dialog answered.
pub(super) fn answer(app: &mut Tern, id: u64, asked: Asked, result: &DialogResult) {
	match (asked, result) {
		(Asked::Files, DialogResult::Open { files, blobs })
			if !files.is_empty() || !blobs.is_empty() =>
		{
			if let Some(first) = files.first() {
				super::note_dir(app, first);
			}
			let blobs = blobs.iter().map(|b| (b.name.clone(), Arc::clone(&b.bytes)));
			open_files(app, id, ImportFile::window(files, blobs));
		},
		_ => {},
	}
}

/// Whether block `id` can take an import (open and writable); toasts why
/// not.
fn writable(app: &mut Tern, id: u64) -> bool {
	let ok = app
		.stage
		.registered::<super::super::SqliteView>(id)
		.is_some_and(super::super::SqliteView::can_import_csv);
	if !ok {
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Error,
			&tr!("sqlite.dialogs_import_csv.can_t_import_here"),
			&tr!("sqlite.dialogs_import_csv.the_database_isn_t_open_for_writing"),
		);
	}
	ok
}

/// Opens the dialog on `files` (window files that don't exist are left
/// out, as DB4S does; those for an engine on another host start
/// uploading).
pub(super) fn open_files(app: &mut Tern, id: u64, files: Vec<ImportFile>) {
	if !writable(app, id) {
		return;
	}
	let mut missing = None;
	let mut entries = Vec::with_capacity(files.len());
	for file in files {
		let shown = file.shown();
		if matches!(file, ImportFile::Window(_)) && !shown.is_file() {
			missing.get_or_insert_with(|| shown.to_string_lossy().into_owned());
			continue;
		}
		let read = match super::engine_source(app, id, &file) {
			Ok(read) => read,
			Err(why) => {
				missing.get_or_insert(why);
				continue;
			},
		};
		let label = shown
			.file_name()
			.map_or_default(|n| n.to_string_lossy().into_owned());
		let source = Source::File(shown);
		entries.push(Entry {
			table: default_table(&source).into(),
			source,
			read,
			label,
			checked: true,
			state: FileState::Waiting,
		});
	}
	if entries.is_empty() {
		let detail = missing.unwrap_or_default();
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Error,
			&tr!("sqlite.dialogs_import_csv.no_such_file_to_import"),
			&detail,
		);
		return;
	}
	open(app, id, entries);
}

/// Opens the dialog on clipboard `text` (DB4S writes it to a temporary
/// file first; here it is read as is).
pub(super) fn open_text(app: &mut Tern, id: u64, text: String) {
	if !writable(app, id) {
		return;
	}
	if text.is_empty() {
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Info,
			&tr!("sqlite.dialogs_import_csv.nothing_to_import"),
			&tr!("sqlite.dialogs_import_csv.the_clipboard_holds_no_text"),
		);
		return;
	}
	let source = Source::Text(text);
	let entry = Entry {
		table: default_table(&source).into(),
		read: source.clone(),
		source,
		label: tr!("sqlite.dialogs_import_csv.clipboard").into_owned(),
		checked: true,
		state: FileState::Waiting,
	};
	open(app, id, vec![entry]);
}

/// The dialog's subtitle: the file, the clipboard text's size, or the
/// file count.
fn subtitle(files: &[Entry]) -> String {
	match files {
		[Entry { source: Source::Text(text), .. }] => {
			let lines = xutf::lines_str(text, xutf::LineEnds::Lf).count();
			tr!("sqlite.dialogs_import_csv.clipboard_text_lines_line_value_2", lines = lines)
		},
		[Entry { source: Source::File(path), .. }] => path.to_string_lossy().into_owned(),
		[Entry { label, .. }] => label.clone(),
		_ => tr!(
			"sqlite.dialogs_import_csv.count_plural_one_count_file_other_count",
			count = files.len()
		),
	}
}

/// Opens the dialog on `files` with the remembered options.
fn open(app: &mut Tern, id: u64, files: Vec<Entry>) {
	let opts = options_from(&app.session.settings.sqlite.dialogs, system_locale());
	let text = matches!(files.first().map(|e| &e.source), Some(Source::Text(_)));
	let title = if text {
		tr!("sqlite.dialogs_import_csv.import_csv_data_from_the_clipboard")
	} else {
		tr!("sqlite.dialogs_import_csv.import_csv_file")
	};
	let dialog = Dialog::new(title)
		.subtitle(subtitle(&files))
		.icon(Icon::Download)
		.size(DialogSize::Lg)
		.primary(tr!("sqlite.dialogs_import_csv.import"), move |doc: &mut Document| {
			crate::view::defer(doc, move |app| accept(app, id));
		})
		.cancel(tr!("sqlite.dialogs_import_csv.cancel"));
	let Some(handle) = super::open_dialog(app, id, dialog) else {
		return;
	};
	app.ui.add_class(handle.card, "sq-wide");
	app.ui.add_class(handle.card, "sq-ic-dlg");
	let separator = CharSetting::of(opts.separator, &SEPARATORS, false);
	let quote = CharSetting::of(opts.quote, &QUOTES, true);
	let (enc_pick, enc_other) = encoding_pick(&opts.encoding);
	let name = Rc::clone(&files[0].table);
	app.ui.on_action(handle.card, move |doc, action: &CsvAct| {
		let action = action.clone();
		crate::view::defer(doc, move |app| action.apply(app, id));
		true
	});
	let d = ImportCsv {
		handle,
		files,
		selected: 0,
		opts,
		separator,
		quote,
		enc_pick,
		enc_other,
		advanced: false,
		name,
		preview: Rc::new(RefCell::new(None)),
		preview_error: None,
		preview_seq: 0,
		previewing: false,
		asked: import::Asked::default(),
		run: None,
		question: None,
	};
	super::put(app, id, super::Open::Csv(Box::new(d)));
	preview(app, id, Change::Open);
	handle.focus_first(&mut app.ui);
	app.render();
}

#[derive(Clone)]
enum CsvAct {
	ToggleAll,
	MatchSimilar,
	Choose(usize),
	Check(usize, bool),
	Table(usize, Rc<str>),
	Name(Rc<str>),
	Flag(Flag, bool),
	Pick(Which, CharPick),
	Character(Which, Rc<str>),
	Code(Which, u32),
	Encoding(&'static str),
	OtherEncoding(Rc<str>),
	Conflict(OnConflict),
	Advanced,
	Answer(Answer),
}

impl CsvAct {
	fn apply(self, app: &mut Tern, id: u64) {
		match self {
			Self::ToggleAll => toggle_all(app, id),
			Self::MatchSimilar => match_similar(app, id),
			Self::Choose(i) => choose(app, id, i),
			Self::Check(i, on) => set_file_checked(app, id, i, on),
			Self::Table(i, name) => set_file_table(app, id, i, name),
			Self::Name(name) => set_name(app, id, name),
			Self::Flag(which, on) => set_flag(app, id, which, on),
			Self::Pick(which, pick) => edit_char(app, id, which, |s| s.pick = pick),
			Self::Character(which, text) => {
				edit_char(app, id, which, |s| text.as_ref().clone_into(&mut s.other));
			},
			Self::Code(which, code) => edit_char(app, id, which, |s| s.code = code),
			Self::Encoding(pick) => set_encoding(app, id, Some(pick), None),
			Self::OtherEncoding(label) => set_encoding(app, id, None, Some(&label)),
			Self::Conflict(strategy) => set_conflict(app, id, strategy),
			Self::Advanced => set_advanced(app, id, None),
			Self::Answer(answer) => answer_question(app, id, answer),
		}
	}
}

fn flag(which: Flag) -> impl Fn(&mut Document, NodeId, &CheckAction) -> bool {
	move |doc, node, &CheckAction::Changed(on)| doc.emit(node, CsvAct::Flag(which, on))
}

/// A separator or quote's select, printable character and code point share
/// one row. The selected variant owns its input, not the dialog.
struct Character;

impl RetainedComponent for Character {
	type Action = CsvAct;
	type Props<'a> = (Which, &'a CharSetting);
	type State = ();

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, ()) {
		let root = doc.create(Tag::Div);
		doc.append(parent, root);
		Self::patch(doc, root, &mut (), props);
		(root, ())
	}

	fn patch(doc: &mut Document, root: NodeId, (): &mut (), (which, setting): Self::Props<'_>) {
		let label = match which {
			Which::Separator => tr!("sqlite.dialogs_import_csv.field_separator"),
			Which::Quote => tr!("sqlite.dialogs_import_csv.quote_character"),
		};
		let label: &str = &label;
		let mut other = None;
		ui!(patch doc, root =>
			<div class="fm-row">
				<label class="fm-lbl" part="label">{label}</label>
				<div class="fm-cell"><div class="fm-ctl" part="control">
					<Select memo={setting.pick} label={label} options={char_options(which)}
						value={setting.pick.id()} on:action={move |doc, node, act: &SelectAction| {
							let SelectAction::Change(v) = act;
							if let Some(pick) = CharPick::from_id(v) {
								doc.emit(node, CsvAct::Pick(which, pick));
							}
							true
						}}/>
					if setting.pick == CharPick::Other {
						<TextField ref={&mut other} class="sq-ic-char" label={format!("{label}: character")}
							placeholder={tr!("sqlite.dialogs_import_csv.char")} value={setting.other.as_str()}
							on:action={move |doc, node, act: &FieldAction| {
								if let FieldAction::Input(v) = act {
									doc.emit(node, CsvAct::Character(which, Rc::from(v.as_str())));
								}
								true
							}}/>
					}
					if setting.pick == CharPick::Code {
						<NumberField class="sq-ic-code" label={format!("{label}: code")}
							number={i64::from(setting.code)} range={NumberRange { min: 0, max: 0x10_ffff, step: 1 }}
							on:action={move |doc, node, act: &NumberAction| {
								if let NumberAction::Int(n) = *act {
									doc.emit(node, CsvAct::Code(which, u32::try_from(n).unwrap_or(0)));
								}
								true
							}}/>
					}
				</div></div>
			</div>
		);
		if let Some(field) = other.and_then(|node| doc.component_state::<TextField>(node)) {
			doc.set_attr(field.field().input, "maxlength", "1");
		}
	}
}

fn char_options(which: Which) -> Vec<SelectOption<String>> {
	let mut options = match which {
		Which::Separator => vec![
			SelectOption::new(CharPick::Char(',').id(), ",")
				.detail(tr!("sqlite.dialogs_import_csv.comma")),
			SelectOption::new(CharPick::Char(';').id(), ";")
				.detail(tr!("sqlite.dialogs_import_csv.semicolon")),
			SelectOption::new(CharPick::Char('\t').id(), tr!("sqlite.dialogs_import_csv.tab")),
			SelectOption::new(CharPick::Char('|').id(), "|")
				.detail(tr!("sqlite.dialogs_import_csv.pipe")),
		],
		Which::Quote => vec![
			SelectOption::new(CharPick::Char('"').id(), "\"")
				.detail(tr!("sqlite.dialogs_import_csv.double")),
			SelectOption::new(CharPick::Char('\'').id(), "'")
				.detail(tr!("sqlite.dialogs_import_csv.single")),
			SelectOption::new(CharPick::None.id(), tr!("sqlite.dialogs_import_csv.none"))
				.detail(tr!("sqlite.dialogs_import_csv.quotes_are_data")),
		],
	};
	options.push(SelectOption::new(
		CharPick::Other.id(),
		tr!("sqlite.dialogs_import_csv.other_printable"),
	));
	options
		.push(SelectOption::new(CharPick::Code.id(), tr!("sqlite.dialogs_import_csv.other_code")));
	options
}

fn encoding_options() -> Vec<SelectOption<String>> {
	let mut options: Vec<_> = ENCODINGS
		.iter()
		.map(|&e| SelectOption::new(e.to_owned(), e))
		.collect();
	options
		.push(SelectOption::new(OTHER_ENCODING.to_owned(), tr!("sqlite.dialogs_import_csv.other")));
	options
}

fn advanced(
	d: &ImportCsv,
) -> [(Flag, std::borrow::Cow<'static, str>, std::borrow::Cow<'static, str>, bool); 5] {
	let opts = &d.opts;
	[
		(
			Flag::NoTypes,
			tr!("sqlite.dialogs_import_csv.disable_type_detection"),
			tr!("sqlite.dialogs_import_csv.disable_type_detection_hint"),
			opts.no_type_detection,
		),
		(
			Flag::Local,
			tr!("sqlite.dialogs_import_csv.local_number_conventions"),
			tr!("sqlite.dialogs_import_csv.local_number_conventions_hint"),
			opts.local_conventions,
		),
		(
			Flag::FailMissing,
			tr!("sqlite.dialogs_import_csv.fail_on_missing"),
			tr!("sqlite.dialogs_import_csv.fail_on_missing_hint"),
			opts.fail_on_missing,
		),
		(
			Flag::IgnoreDefaults,
			tr!("sqlite.dialogs_import_csv.ignore_defaults"),
			tr!("sqlite.dialogs_import_csv.ignore_defaults_hint"),
			opts.ignore_defaults,
		),
		(
			Flag::Sanitize,
			tr!("sqlite.dialogs_import_csv.sanitize_column_names"),
			tr!("sqlite.dialogs_import_csv.sanitize_column_names_hint"),
			opts.sanitize_names,
		),
	]
}

fn options(doc: &mut Document, root: NodeId, d: &ImportCsv) {
	let clipboard = matches!(d.files[0].source, Source::Text(_));
	let separate = d.several() && d.opts.separate_tables;
	let opts = &d.opts;
	let conflict = match opts.conflict {
		OnConflict::Abort => "abort",
		OnConflict::Ignore => "ignore",
		OnConflict::Replace => "replace",
	};
	ui!(patch doc, root =>
		<div class="sq-ic-opts">
			<section class="fm-sec"><div class="fm-rows">
				<div class="fm-row" hidden={separate.then_some("")}>
					<label class="fm-lbl" part="label">{tr!("sqlite.dialogs_import_csv.table_name")}</label>
					<div class="fm-cell"><div class="fm-ctl" part="control">
						<TextField label={tr!("sqlite.dialogs_import_csv.table_name")} value={d.name.as_ref()}
							on:action={|doc, node, act: &FieldAction| {
								if let FieldAction::Input(v) = act {
									doc.emit(node, CsvAct::Name(Rc::from(v.as_str())));
								}
								true
							}}/>
					</div></div>
				</div>
				<div class="fm-row bare">
					<label class="fm-lbl" part="label"/>
					<div class="fm-cell"><div class="fm-ctl" part="control">
						<Checkbox label={tr!("sqlite.dialogs_import_csv.column_names_in_first_line")}
							checked={opts.header} on:action={flag(Flag::Header)}/>
					</div></div>
				</div>
				for (which, setting) in [(Which::Separator, &d.separator), (Which::Quote, &d.quote)], key = which {
					<Character props={(which, setting)}/>
				}
				<div class="fm-row" title={clipboard.then(|| tr!("sqlite.dialogs_import_csv.clipboard_text_is_read_as_it_is"))}>
					<label class="fm-lbl" part="label">{tr!("sqlite.dialogs_import_csv.encoding")}</label>
					<div class="fm-cell"><div class="fm-ctl" part="control">
						<Select memo={d.enc_pick} label={tr!("sqlite.dialogs_import_csv.encoding")}
							options={encoding_options()} value={d.enc_pick.to_owned()} disabled={clipboard}
							on:action={|doc, node, act: &SelectAction| {
								let SelectAction::Change(v) = act;
								let pick = ENCODINGS.iter().copied().find(|&e| e == v.as_str()).unwrap_or(OTHER_ENCODING);
								doc.emit(node, CsvAct::Encoding(pick))
							}}/>
						if d.enc_pick == OTHER_ENCODING {
							<Combo label={tr!("sqlite.dialogs_import_csv.other_encoding")}
								placeholder={tr!("sqlite.dialogs_import_csv.windows_1252")}
								value={d.enc_other.as_str()}
								suggestions={MORE_ENCODINGS.iter().map(|s| (*s).to_owned()).collect()}
								on:action={|doc, node, act: &ComboAction| {
									let ComboAction::Change(v) = act;
									doc.emit(node, CsvAct::OtherEncoding(Rc::from(v.as_str())))
								}}/>
						}
					</div></div>
				</div>
				<div class="fm-row bare">
					<label class="fm-lbl" part="label"/>
					<div class="fm-cell"><div class="fm-ctl" part="control">
						<Checkbox label={tr!("sqlite.dialogs_import_csv.trim_fields")}
							title={tr!("sqlite.dialogs_import_csv.remove_spaces_around_each_field")}
							checked={opts.trim} on:action={flag(Flag::Trim)}/>
					</div></div>
				</div>
			</div></section>
			<button class="sq-ic-adv" class:open={d.advanced} aria-expanded={if d.advanced { "true" } else { "false" }}
				on:click={CsvAct::Advanced}>
				<i:chev-r/>{tr!("sqlite.dialogs_import_csv.advanced")}
			</button>
			<section class="fm-sec">
				<div class="fm-rows sq-ic-advanced" hidden={(!d.advanced).then_some("")}>
					for (which, label, title, checked) in advanced(d), key = which {
						<div class="fm-row bare" memo={checked}>
							<label class="fm-lbl" part="label"/>
							<div class="fm-cell"><div class="fm-ctl" part="control">
								<Checkbox label={label} title={title} checked={checked} on:action={flag(which)}/>
							</div></div>
						</div>
					}
					<div class="fm-row" memo={opts.conflict}
						title={tr!("sqlite.dialogs_import_csv.conflict_hint")}>
						<label class="fm-lbl" part="label">{tr!("sqlite.dialogs_import_csv.on_conflict")}</label>
						<div class="fm-cell"><div class="fm-ctl" part="control">
							<Select label={tr!("sqlite.dialogs_import_csv.conflict_strategy")}
								options={vec![
									SelectOption::new("abort".into(), tr!("sqlite.dialogs_import_csv.abort_import")),
									SelectOption::new("ignore".into(), tr!("sqlite.dialogs_import_csv.ignore_row")),
									SelectOption::new("replace".into(), tr!("sqlite.dialogs_import_csv.replace_existing_row")),
								]} value={conflict.to_owned()} on:action={|doc, node, act: &SelectAction| {
									let SelectAction::Change(v) = act;
									doc.emit(node, CsvAct::Conflict(match v.as_str() {
										"ignore" => OnConflict::Ignore,
										"replace" => OnConflict::Replace,
										_ => OnConflict::Abort,
									}))
								}}/>
						</div></div>
					</div>
				</div>
			</section>
		</div>
	);
}

impl Entry {
	fn directory(&self) -> String {
		match &self.source {
			Source::File(path) => path
				.parent()
				.map_or_default(|p| format!("{}/", crate::session::display_path(p))),
			Source::Text(_) | Source::Staged(_) => String::new(),
		}
	}

	fn full_name(&self) -> std::borrow::Cow<'_, str> {
		match &self.source {
			Source::File(path) => path.to_string_lossy(),
			Source::Text(_) | Source::Staged(_) => self.label.as_str().into(),
		}
	}
}

/// Borrow the entry just while patching. The keyed row owns the editor's
/// draft and the checkbox, even while the list scrolls or a preview arrives.
struct CsvFile;

impl RetainedComponent for CsvFile {
	type Action = CsvAct;
	type Props<'a> = (&'a ImportCsv, usize);
	type State = ();

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, ()) {
		let root = doc.create(Tag::Div);
		doc.append(parent, root);
		Self::patch(doc, root, &mut (), props);
		(root, ())
	}

	fn patch(doc: &mut Document, root: NodeId, (): &mut (), (d, i): Self::Props<'_>) {
		let e = &d.files[i];
		let done = e.state.done();
		let (note, title) = match &e.state {
			FileState::Waiting => (String::new(), String::new()),
			FileState::Similar => (
				tr!("sqlite.dialogs_import_csv.matches").into_owned(),
				tr!("sqlite.dialogs_import_csv.same_columns_as_the_selected_file").into_owned(),
			),
			FileState::Imported(n) => (
				rows_text(*n),
				tr!(
					"sqlite.dialogs_import_csv.imported_into_value",
					value = stencil_i18n::Arg::display(&(d.table_of(i)))
				),
			),
			FileState::Empty => (
				tr!("sqlite.dialogs_import_csv.no_data").into_owned(),
				tr!("sqlite.dialogs_import_csv.the_file_holds_no_rows").into_owned(),
			),
			FileState::Declined => (
				tr!("sqlite.dialogs_import_csv.skipped").into_owned(),
				tr!("sqlite.dialogs_import_csv.not_imported_into_the_existing_table").into_owned(),
			),
			FileState::Mismatch(m) => {
				(tr!("sqlite.dialogs_import_csv.columns_differ").into_owned(), m.to_string())
			},
		};
		ui!(patch doc, root =>
			<div class="sq-lt-row sq-ic-file" role="listitem" class:on={i == d.selected}
				class:done={done} class:similar={e.state == FileState::Similar}
				class:bad={matches!(e.state, FileState::Mismatch(_))}
				on:pointerdown={CsvAct::Choose(i)}>
				<span class="c">
					<Checkbox memo={(done, e.checked, d.run.is_some())}
						aria_label={tr!("sqlite.dialogs_import_csv.import_value", value = stencil_i18n::Arg::display(&e.label))}
						checked={e.checked && !done} disabled={done || d.run.is_some()}
						on:action={move |doc, node, &CheckAction::Changed(on)| doc.emit(node, CsvAct::Check(i, on))}/>
				</span>
				<span class="sq-ic-fname" memo={()} title={e.full_name()}>
					<span class="dim">{e.directory()}</span><span class="leaf">{e.label.as_str()}</span>
				</span>
				<input class="sq-in" spellcheck="false" aria-label={tr!("sqlite.dialogs_import_csv.table_name")}
					placeholder={default_table(&e.source)} value:sync={e.table.as_ref()}
					on:input={move |doc, ev| {
						let name = Rc::from(doc.input_value(ev.current));
						doc.emit(ev.current, CsvAct::Table(i, name));
					}}/>
				<span class="sq-ic-note" title={title}>{note}</span>
			</div>
		);
	}
}

fn files(doc: &mut Document, root: NodeId, d: &ImportCsv, opening: bool) {
	let mut tools = NodeId::default();
	let separate = d.opts.separate_tables;
	let all = d.all_selected();
	// The input order is fixed for the dialog's life. Even two uploads with
	// identical paths are distinct files, addressed by this ordinal throughout.
	ui!(patch doc, root =>
		<section class="sq-ic-files" aria-label={tr!("sqlite.dialogs_import_csv.files")}>
			<div ref={&mut tools} class="sq-tools" aria-label={tr!("sqlite.dialogs_import_csv.files")}>
				<span class="sq-ic-lbl">{tr!("sqlite.dialogs_import_csv.files")}</span>
				<button class="btn sm quiet" on:click={CsvAct::ToggleAll}>
					{if all { tr!("sqlite.dialogs_import_csv.deselect_all") } else { tr!("sqlite.dialogs_import_csv.select_all") }}
				</button>
				<button class="btn sm quiet" title={tr!("sqlite.dialogs_import_csv.check_the_files_whose_columns_match_the")}
					on:click={CsvAct::MatchSimilar}>{tr!("sqlite.dialogs_import_csv.match_similar")}</button>
				<span class="sq-sp"/>
				<span class="sq-ic-sep">
					<Checkbox label={tr!("sqlite.dialogs_import_csv.separate_tables")} checked={separate}
						title={tr!("sqlite.dialogs_import_csv.import_each_file_into_its_own_table")}
						on:action={flag(Flag::Separate)}/>
				</span>
			</div>
			<div class="sq-lt sq-ic-list" class:sep={separate} role="list">
				<div class="sq-lt-head">
					<span/><span>{tr!("sqlite.dialogs_import_csv.file")}</span>
					<span class="sq-ic-tcol">{tr!("sqlite.dialogs_import_csv.table")}</span>
					<span>{tr!("sqlite.dialogs_import_csv.status")}</span>
				</div>
				for (i, e) in d.files.iter().enumerate(), key = i {
					<CsvFile props={(d, i)} memo={(
						e.checked, e.state.clone(), Rc::clone(&e.table), i == d.selected, d.run.is_some(),
						(!separate && matches!(e.state, FileState::Imported(_))).then(|| Rc::clone(&d.name)),
					)}/>
				}
			</div>
		</section>
	);
	if opening {
		Toolbar::attach(doc, tools);
	}
}

/// Outside the scrolling body, directly above the dialog footer.
fn question(doc: &mut Document, d: &ImportCsv, focus: bool) {
	let mut no = NodeId::default();
	let ask = ui!(retain doc, d.handle.card =>
		<div class="sq-callout sq-ic-ask" role="alertdialog"
			aria-label={tr!("sqlite.dialogs_import_csv.import_into_the_existing_table")}
			hidden={d.question.is_none().then_some("")}>
			<i:help/>
			<span class="sq-ic-ask-t">
				if let Some((_, table)) = &d.question {
					{tr!("sqlite.dialogs_import_csv.there_is_already_a_table_named_table", table = stencil_i18n::Arg::display(table))}
				}
			</span>
			<div class="acts">
				<button class="btn sm" on:click={CsvAct::Answer(Answer::Yes)}>{tr!("sqlite.dialogs_import_csv.yes")}</button>
				<button ref={&mut no} class="btn sm" on:click={CsvAct::Answer(Answer::No)}>{tr!("sqlite.dialogs_import_csv.no")}</button>
				<button class="btn sm" on:click={CsvAct::Answer(Answer::YesToAll)}>{tr!("sqlite.dialogs_import_csv.yes_to_all")}</button>
				<button class="btn sm quiet" on:click={CsvAct::Answer(Answer::Cancel)}>{tr!("sqlite.dialogs_import_csv.cancel")}</button>
			</div>
		</div>
	);
	if focus {
		doc.insert_before(d.handle.card, ask, Some(d.handle.foot));
		// DB4S's default answer is No.
		doc.focus(no);
	}
}

/// The heavyweight grid stays mounted when the preview has no rows, is
/// loading, or fails. Only a new reply refreshes its model.
struct PreviewPane;

impl RetainedComponent for PreviewPane {
	type Action = std::convert::Infallible;
	type Props<'a> = (&'a ImportCsv, bool);
	type State = GridHandle;

	fn mount(doc: &mut Document, parent: NodeId, (d, _): Self::Props<'_>) -> (NodeId, GridHandle) {
		let root = doc.create(Tag::Section);
		doc.append(parent, root);
		let gridbox = show_preview(doc, root, d);
		let source = Rc::new(Previewed(Rc::downgrade(&d.preview)));
		let grid = super::super::grid::mount(doc, gridbox, source, |_, _| {});
		// Columns fitted while the card still scales in measure short.
		doc.after_for(root, ARRIVAL_MS, move |doc| {
			grid.with(doc, |grid, doc, model| {
				grid.fit_all(doc, model);
			});
		});
		(root, grid)
	}

	fn patch(doc: &mut Document, root: NodeId, grid: &mut GridHandle, (d, refit): Self::Props<'_>) {
		show_preview(doc, root, d);
		if !d.previewing {
			grid.with(doc, |grid, doc, model| {
				grid.refresh(doc, model);
				if refit {
					grid.fit_all(doc, model);
				}
			});
		}
	}
}

fn show_preview(ui: &mut Document, root: NodeId, d: &ImportCsv) -> NodeId {
	let file = d.files[d.selected].label.as_str();
	let preview = d.preview.borrow();
	let (meta, problem) = match (&d.preview_error, &*preview) {
		(Some(e), _) => (file.to_owned(), Some(e.clone())),
		(None, Some(p)) if p.fields.is_empty() => (
			file.to_owned(),
			Some(tr!("sqlite.dialogs_import_csv.nothing_to_import_the_file_holds_no").into_owned()),
		),
		(None, Some(p)) => {
			let cols = p.fields.len();
			let rows = p.rows.len();
			let first = if rows >= import::PREVIEW_ROWS - usize::from(d.opts.header) {
				"first "
			} else {
				""
			};
			(
				format!(
					"{file} \u{b7} {cols} column{} \u{b7} {first}{rows} row{}",
					if cols == 1 { "" } else { "s" },
					if rows == 1 { "" } else { "s" }
				),
				None,
			)
		},
		(None, None) => (
			tr!("sqlite.dialogs_import_csv.file_reading", file = stencil_i18n::Arg::display(&(file))),
			None,
		),
	};
	let mut gridbox = NodeId::default();
	ui!(patch ui, root =>
		<section class="sq-ic-prev" aria-label={tr!("sqlite.dialogs_import_csv.preview")}>
			<div class="sq-ic-prev-head">
				<span class="sq-ic-lbl">{tr!("sqlite.dialogs_import_csv.preview")}</span>
				<span class="sq-ic-meta">{meta}</span>
			</div>
			<div ref={&mut gridbox} class="sq-ic-grid" class:loading={d.previewing}
				hidden={problem.is_some().then_some("")}/>
			if let Some(problem) = problem {
				<Empty skin={EmptySkin { root: "sq-ic-empty", ..Default::default() }} class:err={d.preview_error.is_some()}>
					<i:warn/><span class="sq-ic-empty-t">{problem}</span>
				</Empty>
			}
		</section>
	);
	gridbox
}

/// Each change visits just the affected view. Preview updates never walk
/// the file list, and a table edit doesn't disturb the options' drafts.
#[derive(Clone, Copy)]
enum Change {
	Open,
	Files,
	Options,
	Destination,
	Preview { refit: bool },
}

fn layout(doc: &mut Document, d: &ImportCsv, change: Change) {
	let mut list = None;
	let mut form = NodeId::default();
	ui!(retain doc, d.handle.body =>
		<div class="sq-ic">
			if d.several() {
				<section ref={&mut list}/>
			}
			<div class="sq-ic-main">
				<div ref={&mut form}/>
				<PreviewPane memo={(d.preview_seq, d.previewing)}
					props={(d, matches!(change, Change::Preview { refit: true }))}/>
			</div>
		</div>
	);
	if let Some(list) = list
		&& matches!(change, Change::Open | Change::Files | Change::Destination)
	{
		files(doc, list, d, matches!(change, Change::Open));
	}
	if matches!(change, Change::Open | Change::Options | Change::Destination) {
		options(doc, form, d);
	}
	if !matches!(change, Change::Preview { .. }) {
		d.handle.set_primary_enabled(doc, d.can_accept());
	}
}

// Changes.

/// Applies `f` to the open dialog, then shows the change and reads the
/// preview again when `repreview`.
fn update(
	app: &mut Tern,
	id: u64,
	change: Change,
	repreview: bool,
	f: impl FnOnce(&mut ImportCsv),
) {
	let found = super::with::<ImportCsv, _>(app, id, |ui, d| {
		f(d);
		d.handle.set_error(ui, None);
		if !repreview {
			layout(ui, d, change);
		}
	});
	if found.is_some() {
		if repreview {
			preview(app, id, change);
		}
		app.render();
	}
}

/// An on/off option changed (a checkbox or a world command).
fn set_flag(app: &mut Tern, id: u64, which: Flag, on: bool) {
	let change = if which == Flag::Separate {
		Change::Destination
	} else {
		Change::Options
	};
	update(app, id, change, which != Flag::Separate, |d| {
		let o = &mut d.opts;
		match which {
			Flag::Header => o.header = on,
			Flag::Trim => o.trim = on,
			Flag::Separate => o.separate_tables = on,
			Flag::NoTypes => o.no_type_detection = on,
			Flag::Local => o.local_conventions = on,
			Flag::FailMissing => o.fail_on_missing = on,
			Flag::IgnoreDefaults => o.ignore_defaults = on,
			Flag::Sanitize => o.sanitize_names = on,
		}
	});
}

/// The separator or quote setting changed through `f`.
fn edit_char(app: &mut Tern, id: u64, which: Which, f: impl FnOnce(&mut CharSetting)) {
	update(app, id, Change::Options, true, |d| {
		let setting = match which {
			Which::Separator => &mut d.separator,
			Which::Quote => &mut d.quote,
		};
		f(setting);
		let value = setting.value();
		match which {
			Which::Separator => d.opts.separator = value,
			Which::Quote => d.opts.quote = value,
		}
	});
}

/// The encoding choice (`pick`) or Other's label (`other`) changed.
fn set_encoding(app: &mut Tern, id: u64, pick: Option<&'static str>, other: Option<&str>) {
	update(app, id, Change::Options, true, |d| {
		if let Some(p) = pick {
			d.enc_pick = p;
		}
		if let Some(o) = other {
			o.clone_into(&mut d.enc_other);
		}
		d.opts.encoding = encoding_of(d.enc_pick, &d.enc_other);
	});
}

/// The conflict strategy changed.
fn set_conflict(app: &mut Tern, id: u64, conflict: OnConflict) {
	update(app, id, Change::Options, false, |d| d.opts.conflict = conflict);
}

/// Folds or unfolds the advanced options (`None` toggles).
fn set_advanced(app: &mut Tern, id: u64, open: Option<bool>) {
	update(app, id, Change::Options, false, |d| d.advanced = open.unwrap_or(!d.advanced));
}

/// The Table name changed.
fn set_name(app: &mut Tern, id: u64, name: Rc<str>) {
	update(app, id, Change::Destination, false, |d| d.name = name);
}

/// File `i`'s own table name changed (Separate tables).
fn set_file_table(app: &mut Tern, id: u64, i: usize, name: Rc<str>) {
	update(app, id, Change::Files, false, |d| {
		if let Some(e) = d.files.get_mut(i) {
			e.table = name;
		}
	});
}

/// File `i` is checked or unchecked.
fn set_file_checked(app: &mut Tern, id: u64, i: usize, on: bool) {
	update(app, id, Change::Files, false, |d| {
		if let Some(e) = d.files.get_mut(i).filter(|e| !e.state.done()) {
			e.checked = on;
		}
	});
}

/// File `i` is previewed (DB4S `updateSelectedFilePreview`).
fn choose(app: &mut Tern, id: u64, i: usize) {
	if get(app, id).is_some_and(|d| d.selected == i) {
		return;
	}
	update(app, id, Change::Files, true, |d| {
		if i < d.files.len() {
			d.selected = i;
		}
	});
}

/// Select All / Deselect All (DB4S `updateSelection`).
fn toggle_all(app: &mut Tern, id: u64) {
	let all = get(app, id).is_some_and(ImportCsv::all_selected);
	set_all(app, id, !all);
}

/// Checks or unchecks every file left.
fn set_all(app: &mut Tern, id: u64, on: bool) {
	update(app, id, Change::Files, false, |d| {
		for e in d.files.iter_mut().filter(|e| !e.state.done()) {
			e.checked = on;
		}
	});
}

/// The open dialog.
fn get(app: &Tern, id: u64) -> Option<&ImportCsv> {
	super::get::<ImportCsv>(app, id)
}

// The preview.

/// Reads the selected file's preview again with the options (stale
/// answers are dropped by sequence number).
fn preview(app: &mut Tern, id: u64, change: Change) {
	let asked = super::with::<ImportCsv, _>(app, id, |ui, d| {
		d.preview_seq += 1;
		d.previewing = true;
		layout(ui, d, change);
		(d.preview_seq, d.files[d.selected].read.clone(), d.opts.clone())
	});
	let Some((seq, source, opts)) = asked else {
		return;
	};
	super::query(app, id, Op::CsvPreview { source, opts }, move |app, id, reply| {
		let result = match reply {
			ops::Reply::Csv(CsvReply::Preview(result)) => result,
			_ => Err(tr!("sqlite.dialogs_import_csv.the_preview_didn_t_run").into_owned()),
		};
		previewed(app, id, seq, result);
	});
}

/// The card's arrival animation (kit `glassIn` and `mdlMove`), in ms.
const ARRIVAL_MS: f64 = 360.0;

/// A preview landed.
fn previewed(app: &mut Tern, id: u64, seq: u64, result: Result<Preview, String>) {
	super::with::<ImportCsv, _>(app, id, |ui, d| {
		if d.preview_seq != seq {
			return;
		}
		d.previewing = false;
		let (preview, error) = match result {
			Ok(p) => (Some(p), None),
			Err(e) => (None, Some(e)),
		};
		let refit =
			d.preview.borrow().as_ref().map(|p| &p.fields) != preview.as_ref().map(|p| &p.fields);
		*d.preview.borrow_mut() = preview;
		d.preview_error = error;
		layout(ui, d, Change::Preview { refit });
	});
	app.render();
}

/// Match Similar (DB4S `matchSimilar`): files whose columns are named like
/// the selected file's are checked and marked, the others unchecked.
fn match_similar(app: &mut Tern, id: u64) {
	let Some((sources, opts, selected)) = get(app, id).filter(|d| d.run.is_none()).map(|d| {
		let sources: Vec<Source> = d.files.iter().map(|e| e.read.clone()).collect();
		(sources, d.opts.clone(), d.selected)
	}) else {
		return;
	};
	let op = Op::CsvSimilar { sources, opts, selected };
	super::query(app, id, op, move |app, id, reply| {
		let ops::Reply::Csv(CsvReply::Similar(similar)) = reply else {
			return;
		};
		update(app, id, Change::Files, false, |d| {
			for (e, same) in d.files.iter_mut().zip(similar) {
				if e.state.done() {
					continue;
				}
				e.checked = same;
				e.state = if same {
					FileState::Similar
				} else {
					FileState::Waiting
				};
			}
		});
	});
}

// Importing.

/// Import (⌘⏎): remembers the options, then imports the checked files one
/// by one (DB4S `accept`).
pub(super) fn accept(app: &mut Tern, id: u64) {
	let Some(d) = get(app, id) else {
		return;
	};
	if d.run.is_some() || d.question.is_some() {
		return;
	}
	let handle = d.handle;
	if !d.can_accept() {
		let why = if !d.has_selection() {
			tr!("sqlite.dialogs_import_csv.choose_a_file_to_import")
		} else {
			tr!("sqlite.dialogs_import_csv.please_enter_a_table_name")
		};
		super::error(app, id, Some(&why));
		return;
	}
	let opts = d.opts.clone();
	remember(&mut app.session.settings.sqlite.dialogs, &opts);
	app.session.save_settings();
	handle.set_error(&mut app.ui, None);
	super::with::<ImportCsv, _>(app, id, |ui, d| {
		for e in &mut d.files {
			if matches!(e.state, FileState::Mismatch(_) | FileState::Similar) {
				e.state = FileState::Waiting;
			}
		}
		d.run = Some(Run { queue: d.queued(), done: Vec::new() });
		d.handle.set_busy(ui, true);
		layout(ui, d, Change::Files);
	});
	next(app, id);
}

/// What the run does next.
enum Step {
	/// Every file went: finish.
	Finish,
	/// Decide about file `i` going into `table`.
	Decide(usize, String, Source, ImportOptions, import::Asked),
}

/// Goes on with the next file of the run.
fn next(app: &mut Tern, id: u64) {
	let step = super::with::<ImportCsv, _>(app, id, |ui, d| {
		d.handle.set_busy(ui, true);
		let i = d.run.as_mut()?.queue.pop_front();
		Some(match i {
			None => Step::Finish,
			Some(i) => {
				Step::Decide(i, d.table_of(i), d.files[i].read.clone(), d.opts.clone(), d.asked.clone())
			},
		})
	})
	.flatten();
	match step {
		None => {},
		Some(Step::Finish) => finish(app, id, None),
		Some(Step::Decide(i, table, source, opts, asked)) => {
			let op = Op::CsvDecide { source, opts, table: table.clone(), asked };
			super::query(app, id, op, move |app, id, reply| {
				let result = match reply {
					ops::Reply::Csv(CsvReply::Decided(result)) => result,
					_ => Err(tr!("sqlite.dialogs_import_csv.the_import_didn_t_run").into_owned()),
				};
				decided(app, id, i, table, result);
			});
		},
	}
}

/// What to do with file `i` is known.
fn decided(app: &mut Tern, id: u64, i: usize, table: String, decision: Result<Decision, String>) {
	match decision {
		Err(message) => finish(app, id, Some(message)),
		Ok(Decision::Empty) => {
			set_state(app, id, i, FileState::Empty);
			next(app, id);
		},
		Ok(Decision::Mismatch { .. }) => {
			let message = format!(
				"There is already a table named '{table}' and an import into an existing table is \
				 only possible if the number of columns match."
			);
			set_state(app, id, i, FileState::Mismatch(message.into()));
			next(app, id);
		},
		Ok(Decision::Ask) => {
			super::with::<ImportCsv, _>(app, id, |ui, d| {
				d.question = Some((i, table));
				d.handle.set_error(ui, None);
				d.handle.set_busy(ui, false);
				d.handle.set_primary_enabled(ui, false);
				question(ui, d, true);
			});
			app.render();
		},
		Ok(Decision::Create | Decision::Append) => start(app, id, i, table),
	}
}

/// Records file `i`'s state.
fn set_state(app: &mut Tern, id: u64, i: usize, state: FileState) {
	super::with::<ImportCsv, _>(app, id, |ui, d| {
		if let Some(e) = d.files.get_mut(i) {
			e.state = state;
		}
		layout(ui, d, Change::Files);
	});
}

/// The existing-table question answered (DB4S's message box: Yes, No,
/// Yes to All, Cancel).
fn answer_question(app: &mut Tern, id: u64, answer: Answer) {
	let proceed = super::with::<ImportCsv, _>(app, id, |ui, d| {
		let (i, table) = d.question.take()?;
		let proceed = d.asked.answer(&table, answer);
		question(ui, d, false);
		Some((i, table, proceed))
	})
	.flatten();
	let Some((i, table, proceed)) = proceed else {
		return;
	};
	match proceed {
		Proceed::Import => start(app, id, i, table),
		Proceed::Skip => {
			set_state(app, id, i, FileState::Declined);
			next(app, id);
		},
		Proceed::Stop => finish(app, id, None),
	}
	app.render();
}

/// Imports file `i` into `table` as a job with progress and Stop.
fn start(app: &mut Tern, id: u64, i: usize, table: String) {
	let Some((source, opts, label)) =
		get(app, id).map(|d| (d.files[i].read.clone(), d.opts.clone(), d.files[i].label.clone()))
	else {
		return;
	};
	let title = tr!(
		"sqlite.dialogs_import_csv.importing_label",
		label = stencil_i18n::Arg::display(&(label))
	);
	let op = Op::CsvImport { source, table, opts };
	let started = super::job(app, id, &title, op, move |app, id, reply| {
		let result = match reply {
			ops::Reply::Imported(Ok(ImportOutcome::Csv(done))) => Ok(done),
			ops::Reply::Imported(Err(e)) => Err(e),
			_ => Err(Some(tr!("sqlite.dialogs_import_csv.the_import_didn_t_run").into_owned())),
		};
		imported(app, id, i, result);
	});
	if !started {
		finish(app, id, None);
	}
}

/// File `i`'s import landed.
fn imported(app: &mut Tern, id: u64, i: usize, result: Result<Imported, Option<String>>) {
	if get(app, id).is_none() {
		// The dialog closed meanwhile (Esc stops the job; a finished one
		// still counts).
		if let Ok(done) = result {
			toast_done(app, &[(done.table, done.rows)]);
			super::refresh(app, id);
		}
		return;
	}
	match result {
		Ok(done) => {
			super::with::<ImportCsv, _>(app, id, |ui, d| {
				if done.created {
					d.asked.created(&done.table);
				}
				if let Some(run) = &mut d.run {
					run.add(&done.table, done.rows);
				}
				if let Some(e) = d.files.get_mut(i) {
					e.state = FileState::Imported(done.rows);
				}
				layout(ui, d, Change::Files);
			});
			next(app, id);
		},
		Err(None) => {
			finish(
				app,
				id,
				Some(tr!("sqlite.dialogs_import_csv.import_stopped_the_file_s_rows_were").into_owned()),
			);
		},
		Err(Some(message)) => finish(app, id, Some(message)),
	}
}

/// Toasts what a run imported.
fn toast_done(app: &mut Tern, done: &[(String, u64)]) {
	let total: u64 = done.iter().map(|(_, n)| n).sum();
	match done {
		[] => {},
		[(table, n)] => {
			stencil_kit::toast(
				&mut app.ui,
				&tr!(
					"sqlite.dialogs_import_csv.imported_value_into_table",
					value = stencil_i18n::Arg::display(&(rows_text(*n))),
					table = stencil_i18n::Arg::display(&(table))
				),
				"",
			);
		},
		_ => {
			let detail = done
				.iter()
				.map(|(t, n)| format!("{t} {n}"))
				.collect::<Vec<_>>()
				.join(" \u{b7} ");
			stencil_kit::toast(
				&mut app.ui,
				&tr!(
					"sqlite.dialogs_import_csv.imported_value_1_into_value_2_tables",
					value_1 = stencil_i18n::Arg::display(&(rows_text(total))),
					value_2 = stencil_i18n::Arg::display(&(done.len()))
				),
				&detail,
			);
		},
	}
}

/// Ends the run: toasts what it imported, then closes the dialog when no
/// file is left, else keeps it open with `error` (SQLite's message, a
/// stop) or the first column-count warning.
fn finish(app: &mut Tern, id: u64, error: Option<String>) {
	let Some((done, left, warning)) = super::with::<ImportCsv, _>(app, id, |ui, d| {
		let run = d.run.take();
		if d.question.take().is_some() {
			question(ui, d, false);
		}
		d.handle.set_busy(ui, false);
		let warning = d.files.iter().find_map(|e| match &e.state {
			FileState::Mismatch(m) => Some(m.to_string()),
			_ => None,
		});
		layout(ui, d, Change::Files);
		(run.map_or_default(|r| r.done), d.left(), warning)
	}) else {
		return;
	};
	toast_done(app, &done);
	if !done.is_empty() {
		super::refresh(app, id);
	}
	match error.or(warning) {
		Some(message) => super::error(app, id, Some(&message)),
		None if left == 0 => super::close(app, id),
		None => {},
	}
	app.render();
}

// State and world commands.

/// The dialog for `state`.
pub(super) fn state(d: &ImportCsv) -> serde_json::Value {
	let files: Vec<serde_json::Value> = d
		.files
		.iter()
		.enumerate()
		.map(|(i, e)| {
			let (path, text) = match &e.source {
				Source::File(p) => (Some(p.to_string_lossy().into_owned()), None),
				Source::Text(t) => (None, Some(t.len())),
				Source::Staged(_) => (None, None),
			};
			serde_json::json!({
				"label": e.label,
				"path": path,
				"text_bytes": text,
				"table": d.table_of(i),
				"checked": e.checked,
				"state": e.state.code(),
				"rows": match e.state { FileState::Imported(n) => Some(n), _ => None },
				"note": match &e.state { FileState::Mismatch(m) => Some(m.as_ref()), _ => None },
			})
		})
		.collect();
	let preview = d.preview.borrow().as_ref().map(|p| {
		serde_json::json!({
			"fields": p.fields.iter().map(|f| serde_json::json!({ "name": f.name, "type": f.ty })).collect::<Vec<_>>(),
			"rows": p.rows,
		})
	});
	serde_json::json!({
		"files": files,
		"selected": d.selected,
		"name": d.name.as_ref(),
		"options": {
			"header": d.opts.header,
			"separator": d.opts.separator.map(String::from),
			"quote": d.opts.quote.map(String::from),
			"encoding": d.opts.encoding,
			"trim": d.opts.trim,
			"separate_tables": d.opts.separate_tables,
			"no_type_detection": d.opts.no_type_detection,
			"local_conventions": d.opts.local_conventions,
			"fail_on_missing": d.opts.fail_on_missing,
			"ignore_defaults": d.opts.ignore_defaults,
			"conflict": conflict_word(d.opts.conflict),
			"sanitize_names": d.opts.sanitize_names,
		},
		"advanced": d.advanced,
		"preview": preview,
		"preview_error": d.preview_error,
		"previewing": d.previewing,
		"question": d.question.as_ref().map(|(_, t)| t),
		"running": d.run.is_some(),
		"can_accept": d.can_accept(),
	})
}

/// A field separator as world words name it.
#[cfg(native)]
#[derive(Clone, Debug, PartialEq, Eq, Grammar)]
enum SepMark {
	/// `,`.
	#[op("comma")]
	Comma,
	/// `;`.
	#[op("semicolon")]
	Semicolon,
	/// A tab.
	#[op("tab")]
	Tab,
	/// `|`.
	#[op("pipe")]
	Pipe,
	/// Other, with its text.
	#[op("other {text}")]
	Other(String),
	/// A character by its code.
	#[op("code {code}")]
	Code(u32),
	/// The character itself (a preset when it is one).
	#[op("{c}")]
	Char(char),
}

#[cfg(native)]
impl SepMark {
	/// The setting it names.
	fn setting(&self) -> CharSetting {
		match self {
			Self::Comma => CharSetting::pick(CharPick::Char(',')),
			Self::Semicolon => CharSetting::pick(CharPick::Char(';')),
			Self::Tab => CharSetting::pick(CharPick::Char('\t')),
			Self::Pipe => CharSetting::pick(CharPick::Char('|')),
			Self::Other(text) => CharSetting::other(text),
			Self::Code(code) => CharSetting::code(*code),
			Self::Char(c) => CharSetting::of(Some(*c), &SEPARATORS, false),
		}
	}
}

/// A quote character as world words name it.
#[cfg(native)]
#[derive(Clone, Debug, PartialEq, Eq, Grammar)]
enum QuoteMark {
	/// `"`.
	#[op("double")]
	Double,
	/// `'`.
	#[op("single")]
	Single,
	/// No quoting.
	#[op("none")]
	None,
	/// Other, with its text.
	#[op("other {text}")]
	Other(String),
	/// A character by its code.
	#[op("code {code}")]
	Code(u32),
	/// The character itself (a preset when it is one).
	#[op("{c}")]
	Char(char),
}

#[cfg(native)]
impl QuoteMark {
	/// The setting it names.
	fn setting(&self) -> CharSetting {
		match self {
			Self::Double => CharSetting::pick(CharPick::Char('"')),
			Self::Single => CharSetting::pick(CharPick::Char('\'')),
			Self::None => CharSetting::pick(CharPick::None),
			Self::Other(text) => CharSetting::other(text),
			Self::Code(code) => CharSetting::code(*code),
			Self::Char(c) => CharSetting::of(Some(*c), &QUOTES, false),
		}
	}
}

/// A conflict strategy as world words name it.
#[cfg(native)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Grammar)]
enum Strategy {
	/// Abort the import.
	#[op("abort")]
	Abort,
	/// Skip the row.
	#[op("ignore")]
	Ignore,
	/// Replace the existing row.
	#[op("replace")]
	Replace,
}

/// An answer to the inline question as world words name it.
#[cfg(native)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Grammar)]
enum Reply {
	/// Yes.
	#[op("yes")]
	Yes,
	/// No.
	#[op("no")]
	No,
	/// Yes to All.
	#[op("all")]
	All,
	/// Cancel.
	#[op("cancel")]
	Cancel,
}

/// The dialog's world words: the words after `sqlite dialogs` while it is
/// open. Files are numbered from 1.
#[cfg(native)]
#[derive(Clone, Debug, PartialEq, Eq, Grammar)]
enum Verb {
	/// Folds or unfolds the advanced options.
	#[op("advanced {on}")]
	Advanced(OnOff),
	/// Sets the field separator.
	#[op("separator {mark...}")]
	Separator(SepMark),
	/// Sets the quote character.
	#[op("quote {mark...}")]
	Quote(QuoteMark),
	/// Picks an encoding by name (others: Other, with the name typed).
	#[op("encoding {name}")]
	Encoding(String),
	/// Sets the conflict strategy.
	#[op("conflict {strategy}")]
	Conflict(Strategy),
	/// Names the table (the previewed file's, with separate tables).
	#[op("table {name}")]
	Table(String),
	/// Previews a file.
	#[op("file {row}")]
	File(NonZero<usize>),
	/// Names a file's own table (separate tables).
	#[op("file {row} table {name}")]
	FileTable(NonZero<usize>, String),
	/// Checks or unchecks a file.
	#[op("file {row} {on}")]
	FileChecked(NonZero<usize>, OnOff),
	/// Checks or unchecks every file left.
	#[op("all {on}")]
	All(OnOff),
	/// Checks the files shaped like the previewed one, unchecking the others.
	#[op("match-similar")]
	MatchSimilar,
	/// Answers the inline question about an existing table.
	#[op("answer {reply}")]
	Answer(Reply),
	/// Turns an on/off option on or off.
	#[op("{flag} {on}")]
	Flag(Flag, OnOff),
}

/// Runs the open dialog's world verbs (see the module docs).
#[cfg(native)]
pub(super) fn command(app: &mut Tern, id: u64, words: &Words) -> Result<(), String> {
	let verb: Verb = words.read()?;
	let files = get(app, id).map_or_default(|d| d.files.len());
	match verb {
		Verb::Flag(flag, on) => set_flag(app, id, flag, on.on()),
		Verb::Advanced(on) => set_advanced(app, id, Some(on.on())),
		Verb::Separator(mark) => {
			let s = mark.setting();
			edit_char(app, id, Which::Separator, |c| *c = s);
		},
		Verb::Quote(mark) => {
			let s = mark.setting();
			edit_char(app, id, Which::Quote, |c| *c = s);
		},
		Verb::Encoding(name) => match ENCODINGS.iter().find(|e| **e == name) {
			Some(e) => set_encoding(app, id, Some(e), None),
			None => set_encoding(app, id, Some(OTHER_ENCODING), Some(&name)),
		},
		Verb::Conflict(strategy) => set_conflict(app, id, match strategy {
			Strategy::Abort => OnConflict::Abort,
			Strategy::Ignore => OnConflict::Ignore,
			Strategy::Replace => OnConflict::Replace,
		}),
		Verb::Table(name) => {
			let per_file = get(app, id).is_some_and(|d| d.several() && d.opts.separate_tables);
			if per_file {
				let i = get(app, id).map_or_default(|d| d.selected);
				set_file_table(app, id, i, name.into());
			} else {
				set_name(app, id, name.into());
			}
		},
		Verb::File(n) => choose(app, id, super::row(n, files)?),
		Verb::FileTable(n, name) => set_file_table(app, id, super::row(n, files)?, name.into()),
		Verb::FileChecked(n, on) => set_file_checked(app, id, super::row(n, files)?, on.on()),
		Verb::All(on) => set_all(app, id, on.on()),
		Verb::MatchSimilar => match_similar(app, id),
		Verb::Answer(reply) => {
			if get(app, id).is_none_or(|d| d.question.is_none()) {
				return Err(tr!("sqlite.dialogs_import_csv.no_question_is_asked").into_owned());
			}
			answer_question(app, id, match reply {
				Reply::Yes => Answer::Yes,
				Reply::No => Answer::No,
				Reply::All => Answer::YesToAll,
				Reply::Cancel => Answer::Cancel,
			});
		},
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use std::path::PathBuf;

	use stencil_db::sqlite::import::{NumberLocale, OnConflict, Source};

	use super::{
		CharPick, CharSetting, DialogMemory, QUOTES, SEPARATORS, Verb, conflict_of, conflict_word,
		encoding_of, encoding_pick, locale_for, locale_of, options_from, remember, table_for,
	};

	#[test]
	fn separator_and_quote_settings_round_trip_like_db4s() {
		// Named characters pick their entry; printable others are typed;
		// control characters go by code; no separator is code 0.
		for (c, pick) in [
			(Some(','), CharPick::Char(',')),
			(Some('\t'), CharPick::Char('\t')),
			(Some('#'), CharPick::Other),
			(Some(' '), CharPick::Other),
			(Some('\u{1f}'), CharPick::Code),
			(None, CharPick::Code),
		] {
			let s = CharSetting::of(c, &SEPARATORS, false);
			assert_eq!(s.pick, pick, "{c:?}");
			assert_eq!(s.value(), c, "{c:?}");
		}
		let none = CharSetting::of(None, &QUOTES, true);
		assert_eq!(none.pick, CharPick::None);
		assert_eq!(none.value(), None);
		// An empty Other field means none, as does code 0.
		assert_eq!(
			CharSetting { pick: CharPick::Other, other: String::new(), code: 44 }.value(),
			None
		);
		assert_eq!(
			CharSetting { pick: CharPick::Other, other: String::from("ab"), code: 0 }.value(),
			Some('a')
		);
		assert_eq!(
			CharSetting { pick: CharPick::Code, other: String::new(), code: 59 }.value(),
			Some(';')
		);
		assert_eq!(
			CharSetting { pick: CharPick::Code, other: String::new(), code: 0xd800 }.value(),
			None
		);
	}

	#[test]
	fn world_words_name_separators_and_quotes() {
		let v = |line: &str| match line.parse::<Verb>() {
			Ok(Verb::Separator(mark)) => Ok(mark.setting().value()),
			Ok(Verb::Quote(mark)) => Ok(mark.setting().value()),
			Ok(other) => Err(format!("{other:?}")),
			Err(e) => Err(e),
		};
		assert_eq!(v("separator tab"), Ok(Some('\t')));
		assert_eq!(v("separator ;"), Ok(Some(';')));
		assert_eq!(v("separator other \"#\""), Ok(Some('#')));
		assert_eq!(v("separator code 31"), Ok(Some('\u{1f}')));
		assert_eq!(v("quote none"), Ok(None));
		assert_eq!(v("quote '"), Ok(Some('\'')));
		assert!(v("separator none").is_err());
		assert!(v("quote code x").is_err());
		for line in ["separator other \"#\"", "separator ;", "quote '", "file 4 off", "trim on"] {
			let verb: Verb = line.parse().expect(line);
			assert_eq!(verb.to_string().parse(), Ok(verb), "{line}");
		}
	}

	#[test]
	fn encodings_fall_back_to_other_and_utf8() {
		assert_eq!(encoding_pick("UTF-16"), ("UTF-16", String::new()));
		assert_eq!(encoding_pick("windows-1252"), ("Other", String::from("windows-1252")));
		assert_eq!(encoding_of("ISO-8859-1", "ignored"), "ISO-8859-1");
		assert_eq!(encoding_of("Other", "  "), "UTF-8");
		assert_eq!(encoding_of("Other", " KOI8-R "), "KOI8-R");
	}

	#[test]
	fn remembered_options_come_back_and_conflicts_map_to_words() {
		for c in [OnConflict::Abort, OnConflict::Ignore, OnConflict::Replace] {
			assert_eq!(conflict_of(conflict_word(c)), c);
		}
		assert_eq!(conflict_of("bogus"), OnConflict::Abort);
		let locale = NumberLocale { decimal: ',', group: '.' };
		let mut m = DialogMemory::default();
		let mut o = options_from(&m, locale);
		o.header = false;
		o.separator = Some(';');
		o.quote = None;
		o.encoding = String::from("ISO-8859-1");
		o.conflict = OnConflict::Replace;
		o.sanitize_names = true;
		o.local_conventions = true;
		remember(&mut m, &o);
		assert_eq!(m.csv_conflict, "REPLACE");
		assert_eq!(options_from(&m, locale), o);
		m.csv_encoding.clear();
		assert_eq!(options_from(&m, locale).encoding, "UTF-8");
	}

	#[test]
	fn system_number_formats_give_their_conventions() {
		use stencil_platform::NumberFormat;
		let of = |decimal, group| locale_of(NumberFormat { decimal, group });
		assert_eq!(of(',', Some('.')), NumberLocale { decimal: ',', group: '.' });
		assert_eq!(of(',', Some('\u{202f}')), NumberLocale { decimal: ',', group: '\u{202f}' });
		// No group separator (or the decimal one again): the free one.
		assert_eq!(of(',', None), NumberLocale { decimal: ',', group: '.' });
		assert_eq!(of('.', None), NumberLocale::C);
		assert_eq!(of('.', Some('.')), NumberLocale::C);
	}

	#[test]
	fn locales_give_their_number_conventions() {
		assert_eq!(locale_for("de_DE.UTF-8"), NumberLocale { decimal: ',', group: '.' });
		assert_eq!(locale_for("de-CH"), NumberLocale { decimal: '.', group: '\'' });
		assert_eq!(locale_for("fr_CA"), NumberLocale { decimal: ',', group: '\u{a0}' });
		assert_eq!(locale_for("en_US.UTF-8"), NumberLocale::C);
		assert_eq!(locale_for("C"), NumberLocale::C);
		assert_eq!(locale_for(""), NumberLocale::C);
	}

	#[test]
	fn tables_come_from_the_dialog_or_each_file() {
		let file = Source::File(PathBuf::from("/tmp/sales.2024.csv"));
		let text = Source::Text(String::from("a,b"));
		// One table for all unless several files go to separate tables.
		assert_eq!(table_for(false, true, "own", &file, "shared"), "shared");
		assert_eq!(table_for(true, false, "own", &file, "shared"), "shared");
		assert_eq!(table_for(true, true, "own", &file, "shared"), "own");
		// An emptied own name falls back to the file's base name; clipboard
		// text to DB4S's temporary file's.
		assert_eq!(table_for(true, true, "", &file, "shared"), "sales");
		assert_eq!(table_for(true, true, "", &text, "shared"), "csv_clipboard");
	}
}
