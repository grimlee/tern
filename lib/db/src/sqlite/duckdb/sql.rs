//! DuckDB statement boundaries. SQLite's lexical rules differ from DuckDB's;
//! a truncated syntactically valid write may modify more rows than requested.
use std::ops::Range;

use crate::sqlite::run::Scope;

fn ident_byte(b: u8) -> bool {
	b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b >= 0x80
}

fn dollar_delimiter(bytes: &[u8], start: usize) -> Option<&[u8]> {
	let next = *bytes.get(start + 1)?;
	if next == b'$' {
		return Some(&bytes[start..start + 2]);
	}
	if !next.is_ascii_alphabetic() && next != b'_' && next < 0x80 {
		return None;
	}
	let mut i = start + 2;
	while bytes.get(i).is_some_and(|&b| ident_byte(b) && b != b'$') {
		i += 1;
	}
	(bytes.get(i) == Some(&b'$')).then(|| &bytes[start..=i])
}

fn quoted(bytes: &[u8], opening: usize, escape: bool) -> Result<usize, String> {
	let q = bytes[opening];
	let mut i = opening + 1;
	while let Some(&b) = bytes.get(i) {
		i += 1;
		if escape && b == b'\\' {
			i += usize::from(i < bytes.len());
		} else if b == q {
			if bytes.get(i) == Some(&q) {
				i += 1;
			} else {
				return Ok(i);
			}
		}
	}
	Err(String::from("Unterminated DuckDB quoted string or identifier"))
}

fn block_comment(bytes: &[u8], start: usize) -> Result<usize, String> {
	let mut i = start + 2;
	let mut depth = 1usize;
	while i + 1 < bytes.len() {
		match &bytes[i..i + 2] {
			b"/*" => {
				depth += 1;
				i += 2;
			},
			b"*/" => {
				depth -= 1;
				i += 2;
				if depth == 0 {
					return Ok(i);
				}
			},
			_ => i += 1,
		}
	}
	Err(String::from("Unterminated DuckDB block comment"))
}

/// Complete statement byte ranges; trivia between statements is excluded.
pub(super) fn split(text: &str) -> Result<Vec<Range<usize>>, String> {
	let bytes = text.as_bytes();
	let mut i = 0;
	let mut start = None;
	let mut end = 0;
	let mut out = Vec::new();
	let mut stack = Vec::new();
	while let Some(&b) = bytes.get(i) {
		if b.is_ascii_whitespace() {
			i += 1;
			continue;
		}
		if bytes.get(i..i + 2) == Some(b"--") {
			i += 2;
			while i < bytes.len() && bytes[i] != b'\n' {
				i += 1;
			}
			continue;
		}
		if bytes.get(i..i + 2) == Some(b"/*") {
			i = block_comment(bytes, i)?;
			continue;
		}
		if b == b';' && stack.is_empty() {
			if let Some(from) = start.take() {
				out.push(from..i + 1);
			}
			i += 1;
			continue;
		}
		start.get_or_insert(i);
		let boundary = i == 0 || !ident_byte(bytes[i - 1]);
		match b {
			b'e' | b'E' if boundary && bytes.get(i + 1) == Some(&b'\'') => {
				i = quoted(bytes, i + 1, true)?;
			},
			b'\'' | b'"' | b'\x60' => i = quoted(bytes, i, false)?,
			b'$' if boundary => {
				if let Some(delimiter) = dollar_delimiter(bytes, i) {
					let body = i + delimiter.len();
					let closing = bytes[body..]
						.windows(delimiter.len())
						.position(|w| w == delimiter)
						.ok_or_else(|| String::from("Unterminated DuckDB dollar-quoted string"))?;
					i = body + closing + delimiter.len();
				} else {
					i += 1;
				}
			},
			b'(' | b'[' | b'{' => {
				stack.push(b);
				i += 1;
			},
			b')' | b']' | b'}' => {
				let opening = match b {
					b')' => b'(',
					b']' => b'[',
					_ => b'{',
				};
				if stack.pop() != Some(opening) {
					return Err(String::from("Unbalanced DuckDB statement delimiters"));
				}
				i += 1;
			},
			_ => i += 1,
		}
		end = i;
	}
	if !stack.is_empty() {
		return Err(String::from("Unclosed DuckDB statement delimiter"));
	}
	if let Some(from) = start {
		out.push(from..end);
	}
	Ok(out)
}

/// The one statement without its real terminal semicolon, for generated SQL.
pub(super) fn single_body(text: &str) -> Result<&str, String> {
	let ranges = split(text)?;
	let [range] = ranges.as_slice() else {
		return Err(String::from("Expected one DuckDB statement"));
	};
	Ok(text[range.clone()]
		.strip_suffix(';')
		.unwrap_or(&text[range.clone()]))
}

/// The visible line selects complete statements, never truncates one.
pub(super) fn ranges(
	text: &str,
	scope: Scope,
	at: Range<usize>,
) -> Result<Vec<Range<usize>>, String> {
	match scope {
		Scope::All => split(text),
		Scope::Selection => {
			let end = text.floor_char_boundary(at.end.min(text.len()));
			let start = text.ceil_char_boundary(at.start.min(text.len())).min(end);
			Ok(split(&text[start..end])?
				.into_iter()
				.map(|r| start + r.start..start + r.end)
				.collect())
		},
		Scope::Line => {
			let caret = text.floor_char_boundary(at.start.min(text.len()));
			let line_start = text[..caret].rfind('\n').map_or(0, |i| i + 1);
			let line_end = text[caret..].find('\n').map_or(text.len(), |i| caret + i);
			Ok(split(text)?
				.into_iter()
				.filter(|r| r.start < line_end && r.end > line_start)
				.collect())
		},
	}
}

#[cfg(test)]
mod tests {
	use super::{ranges, split};
	use crate::sqlite::run::Scope;

	#[test]
	fn line_runs_the_complete_statement_including_where_clause() {
		let text = "SELECT ';';\nUPDATE probe SET flag=1\nWHERE id=1;\nSELECT 2;";
		let expected = "UPDATE probe SET flag=1\nWHERE id=1;";
		for pos in [text.find("UPDATE").unwrap(), text.find("WHERE").unwrap()] {
			let r = ranges(text, Scope::Line, pos..pos).unwrap();
			assert_eq!(r.len(), 1);
			assert_eq!(&text[r[0].clone()], expected);
		}
	}

	#[test]
	fn duckdb_literals_and_nested_comments_never_split() {
		for sql in [
			"SELECT 'a;''b';",
			"SELECT $$a;b$$;",
			"SELECT $tag$a;b$tag$;",
			r"SELECT E'a\';b';",
			"SELECT \"a;\"\"b\";",
			"SELECT [1,2,3][1];",
			"SELECT /* outer /* inner ; */ comment ; */ 1;",
		] {
			let text = format!("{sql}\nSELECT 2;");
			let statements = split(&text).unwrap();
			assert_eq!(statements.len(), 2, "{sql}");
			assert_eq!(&text[statements[0].clone()], sql);
			assert_eq!(&text[statements[1].clone()], "SELECT 2;");
		}
	}

	#[test]
	fn incomplete_scripts_do_not_return_executable_prefixes() {
		for sql in [
			"UPDATE t SET x=1; SELECT $$broken;",
			"SELECT 'broken;",
			"SELECT /* outer /* inner */ 1;",
			"SELECT (1;",
		] {
			assert!(split(sql).is_err(), "{sql}");
		}
	}

	#[test]
	fn unicode_offsets_and_comments_are_safe() {
		let text = "SELECT '中;文';\n-- no statement here;\nSELECT 3;";
		let pos = text.find("中").unwrap() + 1;
		let r = ranges(text, Scope::Line, pos..pos).unwrap();
		assert_eq!(&text[r[0].clone()], "SELECT '中;文';");
		let pos = text.find("--").unwrap();
		assert!(ranges(text, Scope::Line, pos..pos).unwrap().is_empty());
	}
}
