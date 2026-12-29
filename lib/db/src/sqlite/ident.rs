//! Quoting identifiers and literals into SQL, and naming objects by schema.
//!
//! Every statement the engine generates quotes names through [`quote`],
//! whose style follows the user's preference ([`set_quotes`], per thread:
//! double quotes by default).

use std::{cell::Cell, fmt};

use serde::{Deserialize, Serialize};
use stencil_encoding::hex;

/// How generated SQL quotes identifiers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Quotes {
	/// `"name"` (standard SQL).
	#[default]
	Double,
	/// `` `name` `` (MySQL).
	Grave,
	/// `[name]` (MS Access, SQL Server); `square` in settings.
	#[serde(rename = "square", alias = "brackets")]
	Brackets,
}

impl Quotes {
	/// Every style, in the preferences' order.
	pub const ALL: [Self; 3] = [Self::Double, Self::Grave, Self::Brackets];
}

thread_local! {
	/// This thread's style: each engine session (and the UI, for the SQL it
	/// builds) quotes its own way.
	static QUOTES: Cell<Quotes> = const { Cell::new(Quotes::Double) };
}

/// Sets how [`quote`] quotes identifiers on this thread from now on.
pub fn set_quotes(quotes: Quotes) {
	QUOTES.with(|q| q.set(quotes));
}

/// How [`quote`] quotes identifiers on this thread.
pub fn quotes() -> Quotes {
	QUOTES.with(Cell::get)
}

/// An identifier quoted for SQL in the current [`quotes`] style, the
/// closing quote doubled inside it.
pub fn quote(name: &str) -> String {
	let (open, close) = match quotes() {
		Quotes::Double => ('"', '"'),
		Quotes::Grave => ('`', '`'),
		Quotes::Brackets => ('[', ']'),
	};
	let mut out = String::with_capacity(name.len() + 2);
	out.push(open);
	for c in name.chars() {
		out.push(c);
		if c == close {
			out.push(close);
		}
	}
	out.push(close);
	out
}

/// Quote a DuckDB identifier, independently of the SQLite display preference.
pub fn quote_double(name: &str) -> String {
	format!("\"{}\"", name.replace('"', "\"\""))
}

/// A string literal: `'it''s'`.
pub fn string(text: &str) -> String {
	let mut out = String::with_capacity(text.len() + 2);
	out.push('\'');
	for c in text.chars() {
		out.push(c);
		if c == '\'' {
			out.push('\'');
		}
	}
	out.push('\'');
	out
}

/// A blob literal: `X'00FF'`.
pub fn blob(bytes: &[u8]) -> String {
	let mut out = String::with_capacity(bytes.len() * 2 + 3);
	out.push_str("X'");
	hex::encode_upper_into(bytes, &mut out);
	out.push('\'');
	out
}

/// Bytes as a literal: a string literal when they are UTF-8 text without
/// NULs, else a blob literal (DB4S's `escapeByteArray`).
pub fn bytes(bytes: &[u8]) -> String {
	match std::str::from_utf8(bytes) {
		Ok(text) if !text.contains('\0') => string(text),
		_ => blob(bytes),
	}
}

/// A value as a SQL literal: numbers bare, text quoted, blobs hex, `NULL`.
pub fn literal(value: &crate::sqlite::Value) -> String {
	use crate::sqlite::Value;
	match value {
		Value::Null => String::from("NULL"),
		Value::Integer(i) => i.to_string(),
		Value::Real(f) if f.is_finite() => crate::sqlite::value::real_text(*f),
		Value::Real(f) => string(&f.to_string()),
		Value::Text(s) => string(s),
		Value::Blob(b) => blob(b),
	}
}

/// A string literal holding `text` as a table encoding stores it.
///
/// Plain [`string`] when the bytes are UTF-8's, else `CAST(X'…' AS TEXT)` so
/// the encoding's bytes reach SQLite as `TEXT` (DB4S encodes filter
/// operands with the table codec, `CondFormat::filterToSqlCondition`).
pub fn string_in(text: &str, encoding: Option<&'static encoding_rs::Encoding>) -> String {
	match crate::sqlite::value::encode_text(text, encoding) {
		std::borrow::Cow::Borrowed(_) => string(text),
		std::borrow::Cow::Owned(bytes) => format!("CAST({} AS TEXT)", blob(&bytes)),
	}
}

/// [`literal`] with text in a table encoding ([`string_in`]), for SQL
/// that names records by a value read through that encoding.
pub fn literal_in(
	value: &crate::sqlite::Value,
	encoding: Option<&'static encoding_rs::Encoding>,
) -> String {
	match value {
		crate::sqlite::Value::Text(s) => string_in(s, encoding),
		other => literal(other),
	}
}

/// The actual catalog and schema of a DuckDB object; never a display alias.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DuckNamespace {
	/// The database/catalog name.
	pub catalog: String,
	/// The schema within that catalog.
	pub schema:  String,
}

/// An object named within a schema (`main`, `temp` or an attached
/// database's alias).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ObjectId {
	/// The schema; `main` unless attached or temporary.
	pub schema: String,
	/// The object's name.
	pub name:   String,
	/// Actual DuckDB namespace, absent for SQLite or older saved ids.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub duckdb: Option<DuckNamespace>,
}

impl ObjectId {
	/// `name` in `schema`.
	pub fn new(schema: impl Into<String>, name: impl Into<String>) -> Self {
		Self { schema: schema.into(), name: name.into(), duckdb: None }
	}

	/// `name` in `main`.
	pub fn main(name: impl Into<String>) -> Self {
		Self::new("main", name)
	}

	/// Whether this id carries a DuckDB namespace.
	pub const fn is_duckdb(&self) -> bool {
		self.duckdb.is_some()
	}

	/// The name quoted, schema-qualified unless it is `main`:
	/// `"t"`, `"aux"."t"`.
	pub fn sql(&self) -> String {
		if self.is_duckdb() {
			return self.qualified();
		}
		if self.schema.is_empty() || self.schema == "main" {
			quote(&self.name)
		} else {
			format!("{}.{}", quote(&self.schema), quote(&self.name))
		}
	}

	/// The name quoted and always schema-qualified: `"main"."t"`.
	pub fn qualified(&self) -> String {
		if let Some(ns) = &self.duckdb {
			return format!(
				"{}.{}.{}",
				quote_double(&ns.catalog),
				quote_double(&ns.schema),
				quote_double(&self.name)
			);
		}
		let schema = if self.schema.is_empty() {
			"main"
		} else {
			&self.schema
		};
		format!("{}.{}", quote(schema), quote(&self.name))
	}
}

impl fmt::Display for ObjectId {
	/// How people read it: `t`, or `aux.t` outside `main`.
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		if self.schema.is_empty() || self.schema == "main" {
			f.write_str(&self.name)
		} else {
			write!(f, "{}.{}", self.schema, self.name)
		}
	}
}

#[cfg(test)]
mod tests {
	use super::{ObjectId, blob, bytes, quote, string};

	#[test]
	fn quoting_doubles_the_closing_quote() {
		assert_eq!(quote(r#"a"b"#), r#""a""b""#);
		assert_eq!(string("it's"), "'it''s'");
		assert_eq!(blob(&[0, 255]), "X'00FF'");
	}

	#[test]
	fn bytes_with_nul_or_invalid_utf8_become_blobs() {
		assert_eq!(bytes(b"ok"), "'ok'");
		assert_eq!(bytes(b"a\0b"), "X'610062'");
		assert_eq!(bytes(&[0xff]), "X'FF'");
	}

	#[test]
	fn main_objects_are_not_qualified() {
		assert_eq!(ObjectId::main("t").sql(), r#""t""#);
		assert_eq!(ObjectId::new("aux", "t").sql(), r#""aux"."t""#);
	}
}
