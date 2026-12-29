//! Local snapshot values. Keep exact numbers and booleans until the
//! destination is known. SQLite's grid value has no equivalent for them.
use duckdb::types::{Value as Duck, ValueRef};
use serde::{Deserialize, Serialize};
use stencil_encoding::base64::{Engine as _, STANDARD};

use crate::sqlite::Value;

#[derive(Serialize, Deserialize)]
pub(super) enum Cell {
	Null,
	Integer(i64),
	Real(f64),
	Text(String),
	Blob(Vec<u8>),
	Bool(bool),
	// Numeric literals from DuckDB and JSON rendered from typed containers.
	Json(String),
}

impl Cell {
	pub(super) fn capture(value: ValueRef<'_>) -> Self {
		match value {
			ValueRef::Boolean(b) => Self::Bool(b),
			ValueRef::Decimal(d) => Self::Json(d.to_string()),
			ValueRef::HugeInt(i) if i64::try_from(i).is_err() => Self::Json(i.to_string()),
			ValueRef::UHugeInt(i) if i64::try_from(i).is_err() => Self::Json(i.to_string()),
			ValueRef::UBigInt(i) if i64::try_from(i).is_err() => Self::Json(i.to_string()),
			ValueRef::List(..)
			| ValueRef::Array(..)
			| ValueRef::Struct(..)
			| ValueRef::Map(..)
			| ValueRef::Union(..)
			| ValueRef::Enum(..) => Self::nested(&value.to_owned()),
			_ => match super::value_from_duck(value) {
				Value::Null => Self::Null,
				Value::Integer(i) => Self::Integer(i),
				Value::Real(f) => Self::Real(f),
				Value::Text(s) => Self::Text(s),
				Value::Blob(b) => Self::Blob(b),
			},
		}
	}

	fn nested(value: &Duck) -> Self {
		match value {
			Duck::Enum(s) => Self::Text(s.clone()),
			Duck::Union(inner) => Self::nested(inner),
			Duck::List(values) | Duck::Array(values) => {
				let fields: Vec<_> = values.iter().map(|v| Self::nested(v).json()).collect();
				Self::Json(format!("[{}]", fields.join(",")))
			},
			Duck::Struct(values) => {
				let fields: Vec<_> = values
					.iter()
					.map(|(k, v)| format!("{}:{}", quoted(k), Self::nested(v).json()))
					.collect();
				Self::Json(format!("{{{}}}", fields.join(",")))
			},
			// JSON object keys cannot retain arbitrary DuckDB map key types.
			Duck::Map(values) => {
				let pairs: Vec<_> = values
					.iter()
					.map(|(k, v)| format!("[{},{}]", Self::nested(k).json(), Self::nested(v).json()))
					.collect();
				Self::Json(format!("[{}]", pairs.join(",")))
			},
			_ => Self::capture(ValueRef::from(value)),
		}
	}

	pub(super) fn grid(self) -> Value {
		match self {
			Self::Null => Value::Null,
			Self::Bool(b) => Value::Integer(i64::from(b)),
			Self::Integer(i) => Value::Integer(i),
			Self::Real(f) => Value::Real(f),
			Self::Text(s) | Self::Json(s) => Value::Text(s),
			Self::Blob(b) => Value::Blob(b),
		}
	}

	pub(super) fn to_grid(&self) -> Value {
		match self {
			Self::Null => Value::Null,
			Self::Bool(b) => Value::Integer(i64::from(*b)),
			Self::Integer(i) => Value::Integer(*i),
			Self::Real(f) => Value::Real(*f),
			Self::Text(s) | Self::Json(s) => Value::Text(s.clone()),
			Self::Blob(b) => Value::Blob(b.clone()),
		}
	}

	pub(super) fn heap_bytes(&self) -> usize {
		match self {
			Self::Text(s) | Self::Json(s) => s.capacity(),
			Self::Blob(b) => b.capacity(),
			Self::Null | Self::Integer(_) | Self::Real(_) | Self::Bool(_) => 0,
		}
	}

	pub(super) fn json(&self) -> String {
		match self {
			Self::Null => "null".into(),
			Self::Bool(b) => b.to_string(),
			Self::Integer(i) => i.to_string(),
			Self::Real(f) => serde_json::to_string(f).expect("JSON float"),
			Self::Text(s) => quoted(s),
			Self::Json(s) => s.clone(),
			Self::Blob(b) => quoted(&STANDARD.encode(b)),
		}
	}
}

pub(super) fn quoted(s: &str) -> String {
	serde_json::to_string(s).expect("JSON string")
}
