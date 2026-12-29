//! Turn a cell into its UI/export representation only when the requested
//! page/export needs it.
use arrow_array::{
	array::*,
	types::{
		Int8Type, Int16Type, Int32Type, Int64Type, UInt8Type, UInt16Type, UInt32Type, UInt64Type,
	},
};
use arrow_schema::{DataType as A, IntervalUnit, TimeUnit as TU};
use duckdb::{
	core::{LogicalTypeHandle, LogicalTypeId as D},
	types::{Decimal, TimeUnit, ValueRef},
};

use super::super::cell::{Cell, quoted};
use crate::sqlite::{Error, Value};

pub(super) struct Logical {
	id:       D,
	children: Vec<Logical>,
}
impl Logical {
	pub(super) fn from_handle(t: LogicalTypeHandle) -> Self {
		let id = t.id();
		let children = (0..t.num_children())
			.map(|i| Self::from_handle(t.child(i)))
			.collect();
		Self { id, children }
	}

	pub(super) fn child_bytes(&self) -> usize {
		self.children.capacity() * std::mem::size_of::<Self>()
			+ self.children.iter().map(Self::child_bytes).sum::<usize>()
	}

	fn child(&self, i: usize) -> Result<&Self, Error> {
		self
			.children
			.get(i)
			.ok_or_else(|| Error::Message("DuckDB result missing nested logical metadata".into()))
	}
}

fn problem(message: impl std::fmt::Display) -> Error {
	Error::Message(message.to_string())
}
fn decimal(v: i128, width: u8, scale: i8, t: &Logical) -> Result<Cell, Error> {
	if width == 38 && scale == 0 {
		match t.id {
			D::UHugeint => return Ok(Cell::capture(ValueRef::UHugeInt(v as u128))),
			D::Hugeint => return Ok(Cell::capture(ValueRef::HugeInt(v))),
			D::Decimal => {},
			id => {
				return Err(problem(format!(
					"Ambiguous Arrow Decimal128(38,0) with DuckDB metadata {id:?}; refusing a lossy \
					 conversion"
				)));
			},
		}
	}
	let scale = u8::try_from(scale).map_err(problem)?;
	Ok(Cell::capture(ValueRef::Decimal(Decimal::new(width, scale, v).map_err(problem)?)))
}

// Resolve a page's common physical/logical column pairs once per block. JSON
// export retains the typed path below. Do not select a numeric fast path on
// the Arrow carrier alone: signed, unsigned and decimal slots can coincide.
pub(super) enum GridColumn<'a> {
	I64(&'a Int64Array),
	Decimal32(&'a Decimal32Array, u8, usize),
	Decimal64(&'a Decimal64Array, u8, usize),
	Decimal128(&'a Decimal128Array, u8, usize),
	Utf8(&'a StringArray),
	LargeUtf8(&'a LargeStringArray),
	View(&'a StringViewArray),
	Date(&'a Date32Array),
	Other(&'a ArrayRef, &'a Logical),
}
impl<'a> GridColumn<'a> {
	pub(super) fn new(a: &'a ArrayRef, t: &'a Logical) -> Result<Self, Error> {
		macro_rules! arr {
			($ty:ty) => {
				a.as_any()
					.downcast_ref::<$ty>()
					.ok_or_else(|| problem("DuckDB snapshot array/type mismatch"))?
			};
		}
		let dec =
			|w: u8, s: i8| t.id == D::Decimal && (1..=38).contains(&w) && s >= 0 && s as u8 <= w;
		Ok(match a.data_type() {
			A::Int64 => Self::I64(arr!(Int64Array)),
			A::Decimal32(w, s) if dec(*w, *s) => {
				Self::Decimal32(arr!(Decimal32Array), *w, *s as usize)
			},
			A::Decimal64(w, s) if dec(*w, *s) => {
				Self::Decimal64(arr!(Decimal64Array), *w, *s as usize)
			},
			A::Decimal128(w, s) if dec(*w, *s) => {
				Self::Decimal128(arr!(Decimal128Array), *w, *s as usize)
			},
			A::Utf8 => Self::Utf8(arr!(StringArray)),
			A::LargeUtf8 => Self::LargeUtf8(arr!(LargeStringArray)),
			A::Utf8View => Self::View(arr!(StringViewArray)),
			A::Date32 => Self::Date(arr!(Date32Array)),
			_ => Self::Other(a, t),
		})
	}

	// Borrow stored strings directly; keep the existing CSV writer responsible
	// for quoting, separators, line breaks and binary-to-text encoding.
	pub(super) fn csv_bytes(&self, row: usize) -> Result<std::borrow::Cow<'a, [u8]>, Error> {
		use std::borrow::Cow;
		macro_rules! text_bytes {
			($a:expr) => {
				Cow::Borrowed(if $a.is_null(row) {
					&[]
				} else {
					$a.value(row).as_bytes()
				})
			};
		}
		Ok(match self {
			Self::Utf8(a) => text_bytes!(a),
			Self::LargeUtf8(a) => text_bytes!(a),
			Self::View(a) => text_bytes!(a),
			_ => match self.get(row)? {
				Value::Null => Cow::Borrowed(&[]),
				Value::Text(s) => Cow::Owned(s.into_bytes()),
				Value::Blob(b) => Cow::Owned(b),
				other => Cow::Owned(other.bytes().into_owned()),
			},
		})
	}

	pub(super) fn get(&self, row: usize) -> Result<Value, Error> {
		macro_rules! checked {
			($a:expr, $v:expr) => {
				if $a.is_null(row) { Value::Null } else { $v }
			};
		}
		Ok(match self {
			Self::I64(a) => checked!(a, Value::Integer(a.value(row))),
			Self::Decimal32(a, w, s) => checked!(a, decimal_grid(a.value(row).into(), *w, *s)?),
			Self::Decimal64(a, w, s) => checked!(a, decimal_grid(a.value(row).into(), *w, *s)?),
			Self::Decimal128(a, w, s) => checked!(a, decimal_grid(a.value(row), *w, *s)?),
			Self::Utf8(a) => checked!(a, Value::Text(a.value(row).to_owned())),
			Self::LargeUtf8(a) => checked!(a, Value::Text(a.value(row).to_owned())),
			Self::View(a) => checked!(a, Value::Text(a.value(row).to_owned())),
			Self::Date(a) => checked!(a, Value::Text(super::super::format_date(a.value(row).into()))),
			Self::Other(a, t) => cell(a, row, t)?.grid(),
		})
	}
}
// Exact scaled-integer representation, never via float, including leading
// zeroes after the point and all declared trailing zeroes.
fn decimal_grid(v: i128, width: u8, scale: usize) -> Result<Value, Error> {
	let mut digits = v.unsigned_abs().to_string();
	if digits.len() > usize::from(width) {
		return Err(problem("DuckDB decimal exceeds its declared width"));
	}
	if scale > 0 && digits.len() <= scale {
		let mut s = String::with_capacity(scale + 3);
		if v < 0 {
			s.push('-');
		}
		s.push_str("0.");
		s.extend(std::iter::repeat_n('0', scale - digits.len()));
		s.push_str(&digits);
		return Ok(Value::Text(s));
	}
	if scale > 0 {
		digits.insert(digits.len() - scale, '.');
	}
	if v < 0 {
		digits.insert(0, '-');
	}
	Ok(Value::Text(digits))
}

pub(super) fn cell(array: &ArrayRef, row: usize, t: &Logical) -> Result<Cell, Error> {
	if row >= array.len() {
		return Err(problem("Invalid DuckDB snapshot row"));
	}
	if array.is_null(row) {
		return Ok(Cell::Null);
	}
	macro_rules! down {
		($ty:ty) => {
			array
				.as_any()
				.downcast_ref::<$ty>()
				.ok_or_else(|| problem("DuckDB snapshot array/type mismatch"))?
		};
	}
	macro_rules! v {
		($ty:ty) => {
			down!($ty).value(row)
		};
	}
	macro_rules! dict {
		($key:ty) => {{
			let a = down!(DictionaryArray<$key>);
			let i = a
				.key(row)
				.ok_or_else(|| problem("Invalid dictionary index"))?;
			return cell(a.values(), i, t);
		}};
	}
	// Arrow's default time64 encoding has already discarded the original
	// TIMETZ offset. Do not invent UTC or silently display local time only.
	// The optional lossless carrier has the native 64-bit value intact.
	if t.id == D::TimeTZ {
		return match array.data_type() {
			A::FixedSizeBinary(8) => {
				let bits = u64::from_ne_bytes(v!(FixedSizeBinaryArray).try_into().map_err(problem)?);
				// SAFETY: pure DuckDB value decomposition; no pointers or DB
				// handle.
				let parts =
					unsafe { duckdb::ffi::duckdb_from_time_tz(duckdb::ffi::duckdb_time_tz { bits }) };
				let tm = parts.time;
				let off = parts.offset.unsigned_abs();
				let sign = if parts.offset < 0 { '-' } else { '+' };
				let sec = if off % 60 == 0 {
					String::new()
				} else {
					format!(":{:02}", off % 60)
				};
				Ok(Cell::Text(format!(
					"{:02}:{:02}:{:02}{}{sign}{:02}:{:02}{sec}",
					tm.hour,
					tm.min,
					tm.sec,
					super::super::format_subsec((tm.micros as u32) * 1_000),
					off / 3600,
					(off % 3600) / 60
				)))
			},
			_ => Err(problem(
				"DuckDB Arrow did not preserve the TIMETZ offset; SQL was not rerun. For a new query, \
				 cast the column to VARCHAR or set arrow_lossless_conversion=true first.",
			)),
		};
	}
	// These are opaque DuckDB extension payloads, not user BLOBs. Never
	// silently export their internal binary encoding as application data.
	if matches!(t.id, D::Bignum | D::Variant)
		&& !matches!(array.data_type(), A::Utf8 | A::LargeUtf8 | A::Utf8View)
	{
		return Err(problem(format!(
			"No lossless display for captured {:?} extension; SQL was not rerun. Cast the column to \
			 VARCHAR in a new query if needed.",
			t.id
		)));
	}
	if t.id == D::Uuid && matches!(array.data_type(), A::FixedSizeBinary(16)) {
		use std::fmt::Write as _;
		let b = v!(FixedSizeBinaryArray);
		let mut out = String::with_capacity(36);
		for (i, x) in b.iter().enumerate() {
			if matches!(i, 4 | 6 | 8 | 10) {
				out.push('-');
			}
			write!(out, "{x:02x}").expect("writing to a String");
		}
		return Ok(Cell::Text(out));
	}
	if t.id == D::Bit {
		let raw = match array.data_type() {
			A::Binary => v!(BinaryArray),
			A::LargeBinary => v!(LargeBinaryArray),
			A::BinaryView => v!(BinaryViewArray),
			_ => return Err(problem("Unsupported DuckDB BIT carrier; SQL was not rerun")),
		};
		let (&padding, bytes) = raw
			.split_first()
			.ok_or_else(|| problem("Empty DuckDB BIT payload"))?;
		let bits = bytes
			.len()
			.checked_mul(8)
			.ok_or_else(|| problem("Oversized DuckDB BIT"))?;
		if padding > 7 || usize::from(padding) > bits {
			return Err(problem("Invalid DuckDB BIT padding"));
		}
		let mut out = String::with_capacity(bits - usize::from(padding));
		for k in usize::from(padding)..bits {
			out.push(if bytes[k / 8] & (1 << (7 - k % 8)) != 0 {
				'1'
			} else {
				'0'
			});
		}
		return Ok(Cell::Text(out));
	}
	let val = match array.data_type() {
		A::Null => Cell::Null,
		A::Boolean => Cell::Bool(v!(BooleanArray)),
		A::Int8 if t.id == D::Boolean => Cell::Bool(v!(Int8Array) != 0),
		A::Int8 => Cell::Integer(v!(Int8Array).into()),
		A::Int16 => Cell::Integer(v!(Int16Array).into()),
		A::Int32 => Cell::Integer(v!(Int32Array).into()),
		A::Int64 => Cell::Integer(v!(Int64Array)),
		A::UInt8 => Cell::Integer(v!(UInt8Array).into()),
		A::UInt16 => Cell::Integer(v!(UInt16Array).into()),
		A::UInt32 => Cell::Integer(v!(UInt32Array).into()),
		A::UInt64 => Cell::capture(ValueRef::UBigInt(v!(UInt64Array))),
		A::Float16 => Cell::Real(v!(Float16Array).to_f64()),
		A::Float32 => Cell::Real(v!(Float32Array).into()),
		A::Float64 => Cell::Real(v!(Float64Array)),
		A::Utf8 => Cell::Text(v!(StringArray).to_owned()),
		A::LargeUtf8 => Cell::Text(v!(LargeStringArray).to_owned()),
		A::Utf8View => Cell::Text(v!(StringViewArray).to_owned()),
		A::Binary => Cell::Blob(v!(BinaryArray).to_vec()),
		A::LargeBinary => Cell::Blob(v!(LargeBinaryArray).to_vec()),
		A::BinaryView => Cell::Blob(v!(BinaryViewArray).to_vec()),
		A::FixedSizeBinary(16) if matches!(t.id, D::Hugeint | D::UHugeint) => {
			// arrow_lossless_conversion: DuckDB's own fixed-binary extension
			// stores its native lower and upper 64-bit words, unlike Decimal128.
			let bytes = v!(FixedSizeBinaryArray);
			let lo = u64::from_ne_bytes(bytes[..8].try_into().map_err(problem)?);
			let hi = u64::from_ne_bytes(bytes[8..].try_into().map_err(problem)?);
			let bits = (u128::from(hi) << 64) | u128::from(lo);
			if t.id == D::UHugeint {
				Cell::capture(ValueRef::UHugeInt(bits))
			} else {
				Cell::capture(ValueRef::HugeInt(bits as i128))
			}
		},
		A::FixedSizeBinary(_) => Cell::Blob(v!(FixedSizeBinaryArray).to_vec()),
		A::Decimal32(w, s) => return decimal(v!(Decimal32Array).into(), *w, *s, t),
		A::Decimal64(w, s) => return decimal(v!(Decimal64Array).into(), *w, *s, t),
		A::Decimal128(w, s) => return decimal(v!(Decimal128Array), *w, *s, t),
		A::Date32 => Cell::capture(ValueRef::Date32(v!(Date32Array))),
		A::Timestamp(unit, _) => {
			let (unit, raw) = match unit {
				TU::Second => (TimeUnit::Second, v!(TimestampSecondArray)),
				TU::Millisecond => (TimeUnit::Millisecond, v!(TimestampMillisecondArray)),
				TU::Microsecond => (TimeUnit::Microsecond, v!(TimestampMicrosecondArray)),
				TU::Nanosecond => (TimeUnit::Nanosecond, v!(TimestampNanosecondArray)),
			};
			let mut text = super::super::format_timestamp(unit, raw);
			// TIMESTAMPTZ represents an instant, not the original input offset.
			// Arrow timestamps are Unix epoch counts: label our rendering as UTC
			// instead of letting a consumer interpret it in its local timezone.
			if t.id == D::TimestampTZ && raw != i64::MAX && raw != -i64::MAX {
				text.push_str("+00:00");
			}
			Cell::Text(text)
		},
		A::Time64(TU::Microsecond) => {
			Cell::capture(ValueRef::Time64(TimeUnit::Microsecond, v!(Time64MicrosecondArray)))
		},
		A::Time64(TU::Nanosecond) => {
			Cell::capture(ValueRef::Time64(TimeUnit::Nanosecond, v!(Time64NanosecondArray)))
		},
		A::Interval(IntervalUnit::MonthDayNano) => {
			let x = v!(IntervalMonthDayNanoArray);
			Cell::capture(ValueRef::Interval {
				months: x.months,
				days:   x.days,
				nanos:  x.nanoseconds,
			})
		},
		A::List(_)
		| A::LargeList(_)
		| A::ListView(_)
		| A::LargeListView(_)
		| A::FixedSizeList(..) => {
			let vals = match array.data_type() {
				A::List(_) => v!(ListArray),
				A::LargeList(_) => v!(LargeListArray),
				A::ListView(_) => v!(ListViewArray),
				A::LargeListView(_) => v!(LargeListViewArray),
				_ => v!(FixedSizeListArray),
			};
			let mut parts = Vec::with_capacity(vals.len());
			let child = t.child(0)?;
			for i in 0..vals.len() {
				parts.push(cell(&vals, i, child)?.json());
			}
			Cell::Json(format!("[{}]", parts.join(",")))
		},
		A::Struct(fields) => {
			let a = down!(StructArray);
			let mut parts = Vec::with_capacity(fields.len());
			for (i, f) in fields.iter().enumerate() {
				parts.push(format!(
					"{}:{}",
					quoted(f.name()),
					cell(a.column(i), row, t.child(i)?)?.json()
				));
			}
			Cell::Json(format!("{{{}}}", parts.join(",")))
		},
		A::Map(..) => {
			let a = down!(MapArray);
			let offsets = a.value_offsets();
			let mut parts = Vec::new();
			let key = t.child(0)?;
			let val = t.child(1)?;
			for i in offsets[row] as usize..offsets[row + 1] as usize {
				parts.push(format!(
					"[{},{}]",
					cell(a.keys(), i, key)?.json(),
					cell(a.values(), i, val)?.json()
				));
			}
			Cell::Json(format!("[{}]", parts.join(",")))
		},
		A::Union(fields, _) => {
			let a = down!(UnionArray);
			let id = a.type_id(row);
			let n = fields
				.iter()
				.position(|(k, _)| k == id)
				.ok_or_else(|| problem("Invalid DuckDB union tag"))?;
			return cell(a.child(id), a.value_offset(row), t.child(n)?);
		},
		A::RunEndEncoded(r, _) => {
			macro_rules! run {
				($r:ty) => {{
					let a = down!($r);
					return cell(a.values(), a.get_physical_index(row), t);
				}};
			}
			match r.data_type() {
				A::Int16 => run!(Int16RunArray),
				A::Int32 => run!(Int32RunArray),
				A::Int64 => run!(Int64RunArray),
				_ => return Err(problem("Unsupported Arrow run-end index")),
			}
		},
		A::Decimal256(..) if t.id == D::Decimal => {
			Cell::Json(down!(Decimal256Array).value_as_string(row))
		},
		A::Dictionary(k, _) => match k.as_ref() {
			A::Int8 => dict!(Int8Type),
			A::Int16 => dict!(Int16Type),
			A::Int32 => dict!(Int32Type),
			A::Int64 => dict!(Int64Type),
			A::UInt64 => dict!(UInt64Type),
			A::UInt8 => dict!(UInt8Type),
			A::UInt16 => dict!(UInt16Type),
			A::UInt32 => dict!(UInt32Type),
			_ => return Err(problem("Unsupported DuckDB enum dictionary key")),
		},
		// Preserve the engine's native display for additional Arrow temporal
		// encodings. Physical carriers that cannot be interpreted losslessly must
		// not turn into invented numbers.
		A::Date64 | A::Time32(_) | A::Duration(_) | A::Interval(_) => Cell::Text(
			duckdb::arrow::util::display::array_value_to_string(array.as_ref(), row)
				.map_err(problem)?,
		),
		other => {
			return Err(problem(format!(
				"Unsupported DuckDB result cell in captured Arrow batch: {:?}/{other:?}; SQL was not \
				 rerun",
				t.id
			)));
		},
	};
	Ok(val)
}
