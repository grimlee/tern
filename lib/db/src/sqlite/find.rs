//! Find & Replace over a browse query (DB4S `TableBrowser::find`,
//! `SqliteTableModel::nextMatch`, `replaceInValue`).
//!
//! A [`Search`] names the query, the row values searched and where to
//! start; [`runs`] gives its cells in order from there, wrapping once. On
//! the engine's side ([`find_next`]) a run is read row by row
//! ([`each_match`]), in parts from the end the search starts at, each
//! twice as long as the one before. Rows a grid hasn't loaded are searched
//! too, the query does not run again for every page, and cells are matched
//! with a [`Matcher`] in the dialect SQL `REGEXP` runs.

use std::ops::Range;
#[cfg(native)]
use std::{borrow::Cow, ops::ControlFlow};

use serde::{Deserialize, Serialize};

#[cfg(native)]
use crate::sqlite::{
	Value,
	conn::Conn,
	regex::{Flags, Regex},
};

/// Rows a search reads first, nearest its start; each later read is twice
/// as long as the one before.
#[cfg(native)]
const FIRST_READ_ROWS: usize = 2000;

/// The find options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Options {
	/// Match case.
	pub case:  bool,
	/// The whole cell must match.
	pub whole: bool,
	/// The text is a regular expression.
	pub regex: bool,
}

/// Where to look: the query, its searched values, the start and direction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Search {
	/// The browse query (rowid first).
	pub sql:      String,
	/// Its text encoding's label (`encoding_rs`), when not UTF-8.
	pub encoding: Option<String>,
	/// Row values searched, in order (0 is the rowid).
	pub cols:     Vec<usize>,
	/// Rows in the query.
	pub rows:     usize,
	/// The cell to start from (row, index into `cols`).
	pub start:    (usize, usize),
	/// Whether the start cell itself counts.
	pub include:  bool,
	/// Search backwards.
	pub back:     bool,
}

impl Search {
	/// The text encoding [`Search::encoding`] names.
	pub fn encoding(&self) -> Option<&'static encoding_rs::Encoding> {
		self
			.encoding
			.as_deref()
			.and_then(|label| encoding_rs::Encoding::for_label(label.as_bytes()))
	}
}

/// The cells in search order from `search.start`, as two runs.
///
/// Cells are numbered row-major over `cols`. A search walks the first run,
/// then the second (the wrap), each upwards, or downwards when it goes
/// back. The start cell comes last unless `include`.
pub fn runs(search: &Search) -> [Range<usize>; 2] {
	let width = search.cols.len();
	let total = search.rows * width;
	if total == 0 {
		return [0..0, 0..0];
	}
	let at = (search.start.0 * width + search.start.1) % total;
	if search.back {
		let end = at + usize::from(search.include);
		[0..end, end..total]
	} else {
		let from = at + usize::from(!search.include);
		[from..total, 0..from]
	}
}

/// What a search looks for, compiled with the engine's regex (the one
/// SQL `REGEXP` runs, Perl syntax as DB4S's `QRegularExpression`).
#[cfg(native)]
pub struct Matcher {
	/// The pattern (escaped text unless a regular expression), anchored
	/// for whole cells.
	find:    Regex,
	/// Replacements expand Qt's `\N` groups (regular expressions only).
	expands: bool,
}

#[cfg(native)]
impl Matcher {
	/// Compiles `text` under `options`; a bad regular expression fails
	/// with its message.
	pub fn new(text: &str, options: Options) -> Result<Self, String> {
		let pattern = if options.regex {
			text.to_owned()
		} else {
			escape(text)
		};
		let flags = Flags { ignore_case: !options.case, anchored: options.whole };
		let find = Regex::with_flags(&pattern, flags).map_err(|e| e.to_string())?;
		Ok(Self { find, expands: options.regex })
	}

	/// Whether `text` matches.
	pub fn matches(&self, text: &str) -> bool {
		self.find.is_match(text)
	}

	/// `text` with every match replaced by `with` (DB4S `replaceInValue`):
	/// a regular expression expands Qt's `\N` back references and keeps
	/// `$` literal; plain text replaces literally.
	pub fn replace<'a>(&self, text: &'a str, with: &str) -> Cow<'a, str> {
		if self.expands {
			Cow::Owned(self.find.replace_all(text, with))
		} else {
			literal_replace(&self.find, text, with)
		}
	}
}

/// `text` as a pattern matching it literally: ASCII punctuation escaped.
#[cfg(native)]
fn escape(text: &str) -> String {
	let mut out = String::with_capacity(text.len() * 2);
	for c in text.chars() {
		if c.is_ascii_punctuation() {
			out.push('\\');
		}
		out.push(c);
	}
	out
}

/// Every match of `find` in `text` replaced by `with`, taken literally.
#[cfg(native)]
fn literal_replace<'a>(find: &Regex, text: &'a str, with: &str) -> Cow<'a, str> {
	let mut out = String::new();
	let mut done = 0;
	let mut at = 0;
	let mut replaced = false;
	while at <= text.len() {
		let Some(m) = find.find(&text[at..]) else {
			break;
		};
		replaced = true;
		let (start, end) = (at + m.start, at + m.end);
		out.push_str(&text[done..start]);
		out.push_str(with);
		done = end;
		at = if end > start {
			end
		} else {
			// An empty match: step over one character.
			end + text[end..].chars().next().map_or(1, char::len_utf8)
		};
	}
	if !replaced {
		return Cow::Borrowed(text);
	}
	out.push_str(&text[done..]);
	Cow::Owned(out)
}

/// A value as find reads it (`None`: `NULL` or binary, never matched).
#[cfg(native)]
pub fn searchable<'a>(
	value: &'a Value,
	encoding: Option<&'static encoding_rs::Encoding>,
) -> Option<Cow<'a, str>> {
	match value {
		Value::Null => None,
		v if crate::sqlite::data::value_is_binary(v, encoding) => None,
		v => Some(v.text()),
	}
}

/// Hands `visit` each match among `cells`, lowest first, until it breaks.
///
/// `cells` are cell numbers ([`runs`]), read by one statement, a row at a
/// time. `visit` gets the match's cell number, its place (row, row value),
/// its row's values and its text.
#[cfg(native)]
pub fn each_match(
	conn: &Conn,
	search: &Search,
	matcher: &Matcher,
	cells: Range<usize>,
	mut visit: impl FnMut(usize, (usize, usize), &[Value], &str) -> ControlFlow<()>,
) -> crate::sqlite::Result<()> {
	if cells.is_empty() {
		return Ok(());
	}
	let width = search.cols.len();
	let encoding = search.encoding();
	let rows = cells.start / width..cells.end.div_ceil(width);
	let mut row = rows.start;
	conn.fetch_each(&search.sql, rows.start as u64, rows.len() as u64, encoding, &mut |values| {
		for (i, &col) in search.cols.iter().enumerate() {
			let cell = row * width + i;
			if cells.contains(&cell)
				&& let Some(text) = values.get(col).and_then(|v| searchable(v, encoding))
				&& matcher.matches(&text)
				&& visit(cell, (row, col), &values, &text).is_break()
			{
				return ControlFlow::Break(());
			}
		}
		row += 1;
		ControlFlow::Continue(())
	})
}

/// The first match in search order: (row, row value).
#[cfg(native)]
pub fn find_next(
	conn: &Conn,
	search: &Search,
	matcher: &Matcher,
) -> crate::sqlite::Result<Option<(usize, usize)>> {
	for run in runs(search) {
		let found = if search.back {
			last_match(conn, search, matcher, run)?
		} else {
			first_match(conn, search, matcher, run)?
		};
		if found.is_some() {
			return Ok(found);
		}
	}
	Ok(None)
}

/// The first match among `cells`.
///
/// A statement that asks for a whole sorted run sorts all of it before it
/// returns a row, however near the match is. So the cells are read in parts
/// from their start: `FIRST_READ_ROWS` rows, then twice as many each time.
#[cfg(native)]
fn first_match(
	conn: &Conn,
	search: &Search,
	matcher: &Matcher,
	cells: Range<usize>,
) -> crate::sqlite::Result<Option<(usize, usize)>> {
	let mut start = cells.start;
	let mut len = FIRST_READ_ROWS * search.cols.len();
	while start < cells.end {
		let to = start.saturating_add(len).min(cells.end);
		let mut found = None;
		each_match(conn, search, matcher, start..to, |_, at, _, _| {
			found = Some(at);
			ControlFlow::Break(())
		})?;
		if found.is_some() {
			return Ok(found);
		}
		start = to;
		len = len.saturating_mul(2);
	}
	Ok(None)
}

/// The last match among `cells`.
///
/// A statement reads upwards only, so the cells are read in parts from
/// their end: `FIRST_READ_ROWS` rows, then twice as many each time. The
/// first part with a match holds the last one.
#[cfg(native)]
fn last_match(
	conn: &Conn,
	search: &Search,
	matcher: &Matcher,
	cells: Range<usize>,
) -> crate::sqlite::Result<Option<(usize, usize)>> {
	let mut end = cells.end;
	let mut len = FIRST_READ_ROWS * search.cols.len();
	while end > cells.start {
		let from = end.saturating_sub(len).max(cells.start);
		let mut found = None;
		each_match(conn, search, matcher, from..end, |_, at, _, _| {
			found = Some(at);
			ControlFlow::Continue(())
		})?;
		if found.is_some() {
			return Ok(found);
		}
		end = from;
		len = len.saturating_mul(2);
	}
	Ok(None)
}

#[cfg(test)]
mod tests {
	use super::{Matcher, Options, Search, runs};

	fn opts(case: bool, whole: bool, regex: bool) -> Options {
		Options { case, whole, regex }
	}

	#[test]
	fn matching_follows_case_whole_cell_and_regex() {
		let m = Matcher::new("rock", opts(false, false, false)).unwrap();
		assert!(m.matches("Hard Rock"));
		let m = Matcher::new("rock", opts(true, false, false)).unwrap();
		assert!(!m.matches("Hard Rock"));
		let m = Matcher::new("rock", opts(false, true, false)).unwrap();
		assert!(!m.matches("Hard Rock") && m.matches("ROCK"));
		let m = Matcher::new("a.c", opts(false, false, false)).unwrap();
		assert!(!m.matches("abc"), "plain text escapes regex syntax");
		let m = Matcher::new("^a.c$", opts(false, false, true)).unwrap();
		assert!(m.matches("abc"));
		assert!(Matcher::new("(", opts(false, false, true)).is_err());
	}

	#[test]
	fn replacing_covers_every_occurrence_and_qt_groups() {
		let m = Matcher::new("o", opts(false, false, false)).unwrap();
		assert_eq!(m.replace("Foo Bar", "0"), "F00 Bar");
		let m = Matcher::new("$", opts(false, false, false)).unwrap();
		assert_eq!(m.replace("a$b", "$1"), "a$1b", "plain text replacements are literal");
		let m = Matcher::new("(\\w+)@(\\w+)", opts(false, false, true)).unwrap();
		assert_eq!(m.replace("me@host", "\\2 at \\1"), "host at me");
		let m = Matcher::new("foo", opts(false, false, true)).unwrap();
		assert_eq!(m.replace("a foo", "$5"), "a $5", "a regex replacement keeps `$` literal");
		let m = Matcher::new("a.b", opts(false, false, false)).unwrap();
		assert_eq!(m.replace("a.b axb", "\\0"), "\\0 axb", "plain text replaces literally");
		let m = Matcher::new("x", opts(false, true, false)).unwrap();
		assert_eq!(m.replace("X", "y"), "y", "a whole-cell match replaces the cell");
		assert_eq!(m.replace("xx", "y"), "xx");
	}

	#[test]
	fn search_runs_split_at_the_start_cell() {
		let s = |start, include, back| Search {
			sql: String::new(),
			encoding: None,
			cols: vec![1, 2],
			rows: 2,
			start,
			include,
			back,
		};
		// Cells 0..4 (two rows of two): the start (0, 1) is cell 1.
		assert_eq!(runs(&s((0, 1), false, false)), [2..4, 0..2]);
		assert_eq!(runs(&s((0, 1), true, false)), [1..4, 0..1]);
		// A search back walks each run downwards.
		assert_eq!(runs(&s((0, 1), false, true)), [0..1, 1..4]);
		assert_eq!(runs(&s((0, 1), true, true)), [0..2, 2..4]);
		// A start past the last cell wraps into the table.
		assert_eq!(runs(&s((2, 1), true, false)), [1..4, 0..1]);
		// No rows or no searched values: nothing to search.
		assert_eq!(runs(&Search { rows: 0, ..s((0, 0), true, false) }), [0..0, 0..0]);
		assert_eq!(runs(&Search { cols: Vec::new(), ..s((0, 0), true, false) }), [0..0, 0..0]);
	}
}
