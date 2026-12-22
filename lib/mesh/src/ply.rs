//! Stanford PLY: ASCII and binary (little and big endian).
//!
//! The header declares elements and their properties. Read are:
//! - `vertex`: positions (doubles rebased onto the first vertex, see
//!   [`Mesh::origin`]), normals, colors (`ushort` ones span 0..=65535 once one
//!   is above 255, as LAS colors do), uvs, `material_index`, and the DC color
//!   and opacity of Gaussian-splat files (a point preview; their other
//!   attributes are ignored);
//! - `face`: index lists (ear-clipped when concave), `red/green/blue/alpha` and
//!   `nx/ny/nz` per face, MeshLab `texcoord` lists and `texnumber` (choosing
//!   among `comment TextureFile` images), `material_index`;
//! - `edge`: `vertex1`/`vertex2` with optional colors;
//! - `tristrips` (`-1` restarts a strip) and `range_grid` (scanner grids sized
//!   by `obj_info num_cols`/`num_rows`);
//! - `material`: diffuse and specular colors and `specular_power`.
//!
//! Every other element and property is skipped with its size honored.
//! Per-face and per-edge attributes split shared vertices, so neighbors keep
//! their own colors, normals and texture coordinates. ASCII records are read
//! token by token, so they may share or span lines. A record is used only
//! once it is read whole, so a streamed prefix shows the records that have
//! arrived. A malformed ASCII vertex keeps its number but is never drawn;
//! what uses it is skipped.
//!
//! Ending early: a partial input simply stops at its last whole record. A
//! complete input that ends before its declared counts is
//! [`Error::Truncated`] when not a single vertex could be read; otherwise
//! what was read is used and the missing records are counted in
//! [`crate::Stats::skipped`].

use stencil_color::Rgba8;
use stencil_hash::HashMap;
use stencil_math::{DVec3, Vec2, Vec3};

use crate::{
	Error, Input,
	mesh::{Groups, Map, Material, Mesh, Primitive, accumulate_normals, byte16, unit},
	polygon::Triangulator,
};

/// No index: a hole in a range grid, a face without a texture or material.
const NONE: u32 = u32::MAX;

/// The zeroth-order spherical-harmonic constant that turns a Gaussian
/// splat's `f_dc_*` coefficients into a color.
const SH_C0: f64 = 0.282_094_791_773_878_14;

/// A PLY scalar type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ty {
	/// `char` / `int8`.
	I8,
	/// `uchar` / `uint8`.
	U8,
	/// `short` / `int16`.
	I16,
	/// `ushort` / `uint16`.
	U16,
	/// `int` / `int32`.
	I32,
	/// `uint` / `uint32`.
	U32,
	/// `float` / `float32`.
	F32,
	/// `double` / `float64`.
	F64,
}

impl Ty {
	/// The type a header word names.
	const fn parse(word: &[u8]) -> Option<Self> {
		Some(match word {
			b"char" | b"int8" => Self::I8,
			b"uchar" | b"uint8" => Self::U8,
			b"short" | b"int16" => Self::I16,
			b"ushort" | b"uint16" => Self::U16,
			b"int" | b"int32" => Self::I32,
			b"uint" | b"uint32" => Self::U32,
			b"float" | b"float32" => Self::F32,
			b"double" | b"float64" => Self::F64,
			_ => return None,
		})
	}

	/// Bytes in binary.
	const fn size(self) -> usize {
		match self {
			Self::I8 | Self::U8 => 1,
			Self::I16 | Self::U16 => 2,
			Self::I32 | Self::U32 | Self::F32 => 4,
			Self::F64 => 8,
		}
	}

	/// Whether it is a floating-point type.
	const fn is_float(self) -> bool {
		matches!(self, Self::F32 | Self::F64)
	}

	/// The value at the start of `b` (at least [`Ty::size`] bytes).
	const fn read(self, b: &[u8], big: bool) -> f64 {
		macro_rules! num {
			($t:ty, $n:literal) => {{
				let a: [u8; $n] = *b.first_chunk().unwrap();
				(if big {
					<$t>::from_be_bytes(a)
				} else {
					<$t>::from_le_bytes(a)
				}) as f64
			}};
		}
		match self {
			Self::I8 => b[0].cast_signed() as f64,
			Self::U8 => b[0] as f64,
			Self::I16 => num!(i16, 2),
			Self::U16 => num!(u16, 2),
			Self::I32 => num!(i32, 4),
			Self::U32 => num!(u32, 4),
			Self::F32 => num!(f32, 4),
			Self::F64 => num!(f64, 8),
		}
	}
}

/// A property's shape.
#[derive(Clone, Copy, Debug)]
enum Kind {
	/// One value.
	Scalar(Ty),
	/// A count, then that many items.
	List {
		/// The count's type.
		count: Ty,
		/// The items' type.
		item:  Ty,
	},
}

/// One `property` of an element.
#[derive(Debug)]
struct Property {
	/// Its name.
	name: Vec<u8>,
	/// Its shape.
	kind: Kind,
}

impl Property {
	/// Its scalar type (lists: their item type).
	const fn ty(&self) -> Ty {
		match self.kind {
			Kind::Scalar(ty) | Kind::List { item: ty, .. } => ty,
		}
	}
}

/// One `element` of the header.
#[derive(Debug)]
struct Element {
	/// Its name.
	name:  Vec<u8>,
	/// Declared record count.
	count: usize,
	/// Properties in record order.
	props: Vec<Property>,
}

/// How the data after the header is encoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Encoding {
	/// Whitespace-separated text.
	Ascii,
	/// Binary, little endian.
	Little,
	/// Binary, big endian.
	Big,
}

/// A parsed header.
#[derive(Debug)]
struct Header {
	/// The data encoding.
	encoding: Encoding,
	/// Elements in data order.
	elements: Vec<Element>,
	/// `comment TextureFile` paths in order.
	textures: Vec<String>,
	/// `obj_info num_rows`.
	rows:     Option<usize>,
	/// `obj_info num_cols`.
	cols:     Option<usize>,
	/// Where the data starts.
	data:     usize,
}

/// Parses PLY `bytes`.
pub fn parse(bytes: &[u8], input: Input) -> Result<Mesh, Error> {
	let Some(header) = header(bytes, input)? else {
		return Ok(Mesh::default());
	};
	let data = &bytes[header.data..];
	let reader = match header.encoding {
		Encoding::Ascii => {
			// A partial input's last token is whole only once whitespace
			// follows it.
			let data = match input {
				Input::Complete => data,
				Input::Partial => data
					.iter()
					.rposition(u8::is_ascii_whitespace)
					.map_or_default(|e| &data[..=e]),
			};
			Reader::Ascii { data, pos: 0 }
		},
		Encoding::Little => Reader::Binary { data, pos: 0, big: false },
		Encoding::Big => Reader::Binary { data, pos: 0, big: true },
	};
	Body::new(&header).read(&header, reader, input)
}

/// The first whitespace-separated word of `s` and what follows it.
fn word(s: &[u8]) -> (&[u8], &[u8]) {
	let s = s.trim_ascii_start();
	let end = s
		.iter()
		.position(u8::is_ascii_whitespace)
		.unwrap_or(s.len());
	s.split_at(end)
}

/// The header of `bytes`; None while a partial input has not finished it.
fn header(bytes: &[u8], input: Input) -> Result<Option<Header>, Error> {
	let incomplete = |what: &str| match input {
		Input::Partial => Ok(None),
		Input::Complete => Err(Error::Header(what.to_owned())),
	};
	let mut pos = 0;
	let mut next_line = || {
		let rest = &bytes[pos..];
		let end = rest.iter().position(|&b| b == b'\n')?;
		pos += end + 1;
		let line = &rest[..end];
		Some((line.strip_suffix(b"\r").unwrap_or(line), pos))
	};
	match next_line() {
		Some((b"ply", _)) => {},
		Some(_) => return Err(Error::NotPly),
		None if input == Input::Partial && b"ply\r".starts_with(bytes) => return Ok(None),
		None => return Err(Error::NotPly),
	}
	let mut encoding = None;
	let mut elements: Vec<Element> = Vec::new();
	let mut textures = Vec::new();
	let (mut rows, mut cols) = (None, None);
	loop {
		let Some((line, end)) = next_line() else {
			return incomplete("missing end_header");
		};
		let (keyword, rest) = word(line);
		match keyword {
			b"format" => {
				let (word, _) = word(rest);
				encoding = Some(match word {
					b"ascii" => Encoding::Ascii,
					b"binary_little_endian" => Encoding::Little,
					b"binary_big_endian" => Encoding::Big,
					_ => {
						return Err(Error::Header(stencil_i18n::tr!(
							"error.unknown_format",
							detail = lossy(word)
						)));
					},
				});
			},
			b"element" => {
				let (name, rest) = word(rest);
				let (count, _) = word(rest);
				let count = std::str::from_utf8(count).ok().and_then(|c| c.parse().ok());
				let (false, Some(count)) = (name.is_empty(), count) else {
					return Err(Error::Header(stencil_i18n::tr!(
						"error.malformed_element",
						detail = lossy(line)
					)));
				};
				elements.push(Element { name: name.to_vec(), count, props: Vec::new() });
			},
			b"property" => {
				let Some(element) = elements.last_mut() else {
					return Err(Error::Header(
						stencil_i18n::tr!("error.property_before_any_element").into_owned(),
					));
				};
				let (ty, rest) = word(rest);
				let (kind, rest) = if ty == b"list" {
					let (count, rest) = word(rest);
					let (item, rest) = word(rest);
					match (Ty::parse(count), Ty::parse(item)) {
						(Some(count), Some(item)) if !count.is_float() => {
							(Kind::List { count, item }, rest)
						},
						_ => {
							return Err(Error::Header(stencil_i18n::tr!(
								"error.unknown_list_type_in",
								detail = lossy(line)
							)));
						},
					}
				} else {
					match Ty::parse(ty) {
						Some(ty) => (Kind::Scalar(ty), rest),
						None => {
							return Err(Error::Header(stencil_i18n::tr!(
								"error.unknown_property_type",
								detail = lossy(ty)
							)));
						},
					}
				};
				let (name, _) = word(rest);
				element.props.push(Property { name: name.to_vec(), kind });
			},
			b"comment" => {
				let (what, rest) = word(rest);
				let path = rest.trim_ascii();
				if what == b"TextureFile" && !path.is_empty() {
					textures.push(lossy(path));
				}
			},
			b"obj_info" => {
				let (what, rest) = word(rest);
				let value = std::str::from_utf8(word(rest).0)
					.ok()
					.and_then(|v| v.parse().ok());
				match what {
					b"num_rows" => rows = value,
					b"num_cols" => cols = value,
					_ => {},
				}
			},
			b"end_header" => {
				let Some(encoding) = encoding else {
					return Err(Error::Header(stencil_i18n::tr!("error.missing_format").into_owned()));
				};
				return Ok(Some(Header { encoding, elements, textures, rows, cols, data: end }));
			},
			// Anything else a writer adds.
			_ => {},
		}
	}
}

/// Header text for an error message.
fn lossy(bytes: &[u8]) -> String {
	String::from_utf8_lossy(bytes).into_owned()
}

/// Why a record could not be read.
enum Stop {
	/// The data ended inside it.
	End,
	/// A malformed ASCII token (the rest of its line is passed over).
	Bad,
}

/// Reads records' values.
enum Reader<'a> {
	/// Whitespace-separated tokens; records may share or span lines.
	Ascii {
		/// The data (a partial input's ends after whitespace).
		data: &'a [u8],
		/// The next unread byte.
		pos:  usize,
	},
	/// Packed values.
	Binary {
		/// The data.
		data: &'a [u8],
		/// The next value.
		pos:  usize,
		/// Big endian.
		big:  bool,
	},
}

/// The next token of `data` from `pos` (moved past it); None at the end.
fn token<'a>(data: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
	let rest = &data[*pos..];
	let start = rest.iter().position(|b| !b.is_ascii_whitespace())?;
	let len = rest[start..]
		.iter()
		.position(u8::is_ascii_whitespace)
		.unwrap_or(rest.len() - start);
	*pos += start + len;
	Some(&rest[start..start + len])
}

impl Reader<'_> {
	/// Whether any data is left for another record.
	fn start(&mut self) -> bool {
		match self {
			Self::Ascii { data, pos } => {
				let rest = &data[*pos..];
				match rest.iter().position(|b| !b.is_ascii_whitespace()) {
					Some(skip) => {
						*pos += skip;
						true
					},
					None => false,
				}
			},
			Self::Binary { data, pos, .. } => *pos < data.len(),
		}
	}

	/// A value that cannot be right: ASCII passes over the rest of its line
	/// ([`Stop::Bad`]); binary cannot resynchronize ([`Stop::End`]).
	fn malformed(&mut self) -> Stop {
		match self {
			Self::Ascii { data, pos } => {
				*pos = data[*pos..]
					.iter()
					.position(|&b| b == b'\n')
					.map_or(data.len(), |e| *pos + e + 1);
				Stop::Bad
			},
			Self::Binary { .. } => Stop::End,
		}
	}

	/// The next value of the record.
	fn value(&mut self, ty: Ty) -> Result<f64, Stop> {
		match self {
			Self::Ascii { data, pos } => {
				let t = token(data, pos).ok_or(Stop::End)?;
				match std::str::from_utf8(t).ok().and_then(|t| t.parse().ok()) {
					Some(v) => Ok(v),
					None => Err(self.malformed()),
				}
			},
			Self::Binary { data, pos, big } => {
				let bytes = data.get(*pos..*pos + ty.size()).ok_or(Stop::End)?;
				*pos += ty.size();
				Ok(ty.read(bytes, *big))
			},
		}
	}

	/// Whether `n` values of `ty` can still follow (binary; ASCII finds out
	/// while reading them).
	const fn fits(&self, ty: Ty, n: usize) -> Result<(), Stop> {
		match self {
			Self::Binary { data, pos, .. } => match n.checked_mul(ty.size()) {
				Some(len) if len <= data.len() - *pos => Ok(()),
				_ => Err(Stop::End),
			},
			Self::Ascii { .. } => Ok(()),
		}
	}

	/// Skips `n` values of `ty` without decoding them.
	fn skip(&mut self, ty: Ty, n: usize) -> Result<(), Stop> {
		self.fits(ty, n)?;
		match self {
			Self::Binary { pos, .. } => *pos += n * ty.size(),
			Self::Ascii { data, pos } => {
				for _ in 0..n {
					token(data, pos).ok_or(Stop::End)?;
				}
			},
		}
		Ok(())
	}
}

/// What an element is read as.
#[derive(Clone, Copy, PartialEq, Eq)]
enum What {
	/// The vertices (positions present).
	Vertex,
	/// Polygons.
	Face,
	/// Segments.
	Edge,
	/// Triangle strips.
	Strips,
	/// A scanner range grid matching `num_rows × num_cols`.
	Grid,
	/// A material table.
	Material,
	/// Skipped.
	Other,
}

impl What {
	/// What an element named `name` is read as before checking its roles.
	const fn of(name: &[u8]) -> Self {
		match name {
			b"vertex" => Self::Vertex,
			b"face" => Self::Face,
			b"edge" => Self::Edge,
			b"tristrips" => Self::Strips,
			b"range_grid" => Self::Grid,
			b"material" => Self::Material,
			_ => Self::Other,
		}
	}
}

/// What a property means.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
	/// Position x, y, z.
	Position(usize),
	/// Normal x, y, z (vertex or face).
	Normal(usize),
	/// Red, green, blue, alpha (vertex, face or edge).
	Color(usize),
	/// Texture u, v.
	Uv(usize),
	/// Gaussian splat DC coefficient `f_dc_0..2`.
	Dc(usize),
	/// Gaussian splat opacity (a logit).
	Opacity,
	/// `material_index` (vertex or face).
	MaterialIndex,
	/// The vertex index list (face, strip, grid cell).
	Indices,
	/// A face's texture coordinates, two per corner.
	TexCoord,
	/// A face's `TextureFile` number.
	TexNumber,
	/// An edge's first vertex.
	Vertex1,
	/// An edge's second vertex.
	Vertex2,
	/// A material's diffuse red, green, blue.
	Diffuse(usize),
	/// A material's specular red, green, blue.
	Specular(usize),
	/// A material's `specular_power`.
	Power,
	/// Not read.
	Skip,
}

impl Role {
	/// The meaning of property `name` (a list when `list`) of a `what`.
	fn of(what: What, name: &[u8], list: bool) -> Self {
		let color = |name: &[u8]| match name {
			b"red" | b"r" => Some(0),
			b"green" | b"g" => Some(1),
			b"blue" | b"b" => Some(2),
			b"alpha" | b"a" => Some(3),
			_ => None,
		};
		let normal = |name: &[u8]| match name {
			b"nx" => Some(0),
			b"ny" => Some(1),
			b"nz" => Some(2),
			_ => None,
		};
		match (what, list) {
			(What::Vertex, false) => match name {
				b"x" => Self::Position(0),
				b"y" => Self::Position(1),
				b"z" => Self::Position(2),
				b"diffuse_red" => Self::Color(0),
				b"diffuse_green" => Self::Color(1),
				b"diffuse_blue" => Self::Color(2),
				b"diffuse_alpha" => Self::Color(3),
				b"s" | b"u" | b"texture_u" | b"texture_s" => Self::Uv(0),
				b"t" | b"v" | b"texture_v" | b"texture_t" => Self::Uv(1),
				b"f_dc_0" => Self::Dc(0),
				b"f_dc_1" => Self::Dc(1),
				b"f_dc_2" => Self::Dc(2),
				b"opacity" => Self::Opacity,
				b"material_index" => Self::MaterialIndex,
				_ => normal(name)
					.map(Self::Normal)
					.or_else(|| color(name).map(Self::Color))
					.unwrap_or(Self::Skip),
			},
			(What::Face, true) => match name {
				b"vertex_indices" | b"vertex_index" => Self::Indices,
				b"texcoord" => Self::TexCoord,
				_ => Self::Skip,
			},
			(What::Face, false) => match name {
				b"texnumber" => Self::TexNumber,
				b"material_index" => Self::MaterialIndex,
				_ => normal(name)
					.map(Self::Normal)
					.or_else(|| color(name).map(Self::Color))
					.unwrap_or(Self::Skip),
			},
			(What::Edge, false) => match name {
				b"vertex1" => Self::Vertex1,
				b"vertex2" => Self::Vertex2,
				_ => color(name).map_or(Self::Skip, Self::Color),
			},
			(What::Strips | What::Grid, true) => match name {
				b"vertex_indices" | b"vertex_index" => Self::Indices,
				_ => Self::Skip,
			},
			(What::Material, false) => match name {
				b"diffuse_red" => Self::Diffuse(0),
				b"diffuse_green" => Self::Diffuse(1),
				b"diffuse_blue" => Self::Diffuse(2),
				b"specular_red" => Self::Specular(0),
				b"specular_green" => Self::Specular(1),
				b"specular_blue" => Self::Specular(2),
				b"specular_power" => Self::Power,
				_ => Self::Skip,
			},
			_ => Self::Skip,
		}
	}

	/// The list buffer a list role reads into.
	const fn list(self) -> Option<usize> {
		match self {
			Self::Indices => Some(0),
			Self::TexCoord => Some(1),
			_ => None,
		}
	}

	/// The roles of `element`'s properties when read as `what`: a second
	/// list of the same role and an incomplete splat schema are skipped.
	fn all(what: What, element: &Element) -> Vec<Self> {
		let mut seen = [false; 2];
		let mut roles: Vec<Self> = element
			.props
			.iter()
			.map(|p| {
				let role = Self::of(what, &p.name, matches!(p.kind, Kind::List { .. }));
				match role.list() {
					Some(slot) if seen[slot] => Self::Skip,
					Some(slot) => {
						seen[slot] = true;
						role
					},
					None => role,
				}
			})
			.collect();
		let splat = (0..3).all(|i| roles.contains(&Self::Dc(i))) && roles.contains(&Self::Opacity);
		if !splat {
			for role in &mut roles {
				if matches!(role, Self::Dc(_) | Self::Opacity) {
					*role = Self::Skip;
				}
			}
		}
		roles
	}
}

/// The fixed record layout of an element without lists: binary records are
/// decoded straight from their bytes, skipped fields never touched.
struct Layout {
	/// Bytes per record.
	stride: usize,
	/// (byte offset, type, property) of every used field.
	fields: Vec<(usize, Ty, usize)>,
}

impl Layout {
	/// The layout of `element` with `roles`; None when it has a list.
	fn of(element: &Element, roles: &[Role]) -> Option<Self> {
		let mut stride = 0;
		let mut fields = Vec::new();
		for (k, (prop, role)) in element.props.iter().zip(roles).enumerate() {
			let Kind::Scalar(ty) = prop.kind else {
				return None;
			};
			if *role != Role::Skip {
				fields.push((stride, ty, k));
			}
			stride += ty.size();
		}
		Some(Self { stride, fields })
	}
}

/// A color channel as a byte: floats are 0..=1, integers 0..=255.
fn byte(value: f64, ty: Ty) -> u8 {
	if ty.is_float() {
		(value.clamp(0.0, 1.0) * 255.0).round() as u8
	} else {
		value.clamp(0.0, 255.0) as u8
	}
}

/// A color channel as 0..=1: floats as they are, integers over 255.
fn fraction(value: f64, ty: Ty) -> f32 {
	if ty.is_float() {
		value.clamp(0.0, 1.0) as f32
	} else {
		(value.clamp(0.0, 255.0) / 255.0) as f32
	}
}

/// `value` as a non-negative integer below `bound`.
fn integer(value: f64, bound: usize) -> Option<u32> {
	let bound = bound.min(NONE as usize) as f64;
	(value >= 0.0 && value.fract() == 0.0 && value < bound).then_some(value as u32)
}

/// One corner of a face or end of an edge with the primitive's own
/// attributes; corners with the same vertex and attributes share an output
/// vertex.
#[derive(Clone, Copy)]
struct Corner {
	/// The vertex number.
	vertex: u32,
	/// The face or edge color.
	color:  Option<Rgba8>,
	/// The face normal.
	normal: Option<Vec3>,
	/// The corner's texture coordinates.
	uv:     Option<Vec2>,
}

/// What makes [`Corner`]s share an output vertex.
type CornerKey = (u32, Option<[u8; 4]>, Option<[u32; 3]>, Option<[u32; 2]>);

impl Corner {
	/// A corner without attributes of its own.
	const fn plain(vertex: u32) -> Self {
		Self { vertex, color: None, normal: None, uv: None }
	}

	/// Whether it is the vertex as read.
	const fn is_plain(&self) -> bool {
		self.color.is_none() && self.normal.is_none() && self.uv.is_none()
	}

	/// Its sharing key.
	fn key(&self) -> CornerKey {
		(
			self.vertex,
			self.color.map(|c| c.0),
			self.normal.map(|n| n.to_array().map(f32::to_bits)),
			self.uv.map(|u| u.to_array().map(f32::to_bits)),
		)
	}
}

/// The data being collected.
#[derive(Default)]
struct Body {
	/// Positions read, one per vertex record (invalid ones zero).
	positions:    Vec<Vec3>,
	/// Whether each vertex record was read whole with finite coordinates.
	valid:        Vec<bool>,
	/// Normals read (when the vertex element has any normal property).
	normals:      Vec<Vec3>,
	/// Colors read (when it has any color property or is a splat).
	colors:       Vec<Rgba8>,
	/// Uvs read (when it has any uv property).
	uvs:          Vec<Vec2>,
	/// Vertex material indices (when it has `material_index`).
	materials:    Vec<u32>,
	/// Whether the vertex element has normals.
	has_normal:   bool,
	/// Whether it has colors.
	has_color:    bool,
	/// Which of its color channels are `ushort`.
	sixteen:      [bool; 4],
	/// A `ushort` color above 255 was read: those channels span 0..=65535.
	wide:         bool,
	/// Whether it has uvs.
	has_uv:       bool,
	/// Whether it has material indices.
	has_material: bool,
	/// Whether it is a Gaussian splat.
	splat:        bool,
	/// Whether its positions are doubles (rebased onto `origin`).
	double:       bool,
	/// The first finite double position.
	origin:       Option<DVec3>,
	/// The declared vertex count (indices are checked against it).
	declared:     usize,
	/// `comment TextureFile` paths.
	textures:     Vec<String>,
	/// Whether faces or edges carry attributes: their index runs then hold
	/// positions in `corners`, resolved by [`Body::finish`].
	deindex:      bool,
	/// Corners with their own attributes (when `deindex`).
	corners:      Vec<Corner>,
	/// Whether any corner has a color.
	corner_color: bool,
	/// Whether any corner has texture coordinates.
	corner_uv:    bool,
	/// Index runs; group materials are positions in `combos`.
	groups:       Groups,
	/// (table material, texture) pairs parts use.
	combos:       Vec<(u32, u32)>,
	/// Position of each pair in `combos`.
	combo_index:  HashMap<(u32, u32), usize>,
	/// Primitives using each pair.
	combo_uses:   Vec<usize>,
	/// The `material` table.
	table:        Vec<Material>,
	/// The range grid size (rows, columns) when it matches its element.
	dims:         Option<(usize, usize)>,
	/// Range grid cells read: a vertex or [`NONE`].
	grid:         Vec<u32>,
	/// Polygon triangulation scratch.
	triangulator: Triangulator,
	/// A face's vertex numbers.
	verts:        Vec<u32>,
	/// A face's corner positions.
	flat:         Vec<Vec3>,
	/// A face's triangles as corner positions.
	local:        Vec<u32>,
	/// Faces read (strip and grid triangles count one each).
	faces:        usize,
	/// Records skipped.
	skipped:      usize,
}

impl Body {
	/// Collection state for `header`'s vertex and face layout.
	fn new(header: &Header) -> Self {
		let mut body = Self { textures: header.textures.clone(), ..Self::default() };
		if let Some(vertex) = header.elements.iter().find(|e| e.name == b"vertex") {
			body.declared = vertex.count;
			let roles = Role::all(What::Vertex, vertex);
			for (role, prop) in roles.iter().zip(&vertex.props) {
				match role {
					Role::Normal(_) => body.has_normal = true,
					Role::Color(i) => {
						body.has_color = true;
						body.sixteen[*i] = prop.ty() == Ty::U16;
					},
					Role::Dc(_) => {
						body.has_color = true;
						body.splat = true;
					},
					Role::Uv(_) => body.has_uv = true,
					Role::MaterialIndex => body.has_material = true,
					Role::Position(_) if prop.ty() == Ty::F64 => body.double = true,
					_ => {},
				}
			}
		}
		body.deindex = header.elements.iter().any(|e| {
			let what = What::of(&e.name);
			matches!(what, What::Face | What::Edge)
				&& Role::all(what, e)
					.iter()
					.any(|r| matches!(r, Role::Color(_) | Role::Normal(_) | Role::TexCoord))
		});
		body
	}

	/// What `element` is read as, given its `roles` and whether a vertex
	/// element came before.
	fn what(&mut self, element: &Element, roles: &[Role], header: &Header, vertex: bool) -> What {
		let has = |role| roles.contains(&role);
		match What::of(&element.name) {
			What::Vertex
				if !vertex
					&& has(Role::Position(0))
					&& has(Role::Position(1))
					&& has(Role::Position(2)) =>
			{
				What::Vertex
			},
			What::Vertex => {
				// No positions: none of its records can be a vertex.
				What::Other
			},
			What::Face | What::Strips if has(Role::Indices) => What::of(&element.name),
			What::Edge if has(Role::Vertex1) && has(Role::Vertex2) => What::Edge,
			What::Grid => match (header.rows, header.cols) {
				(Some(rows), Some(cols))
					if has(Role::Indices)
						&& cols > 0
						&& rows.checked_mul(cols) == Some(element.count) =>
				{
					self.dims = Some((rows, cols));
					What::Grid
				},
				_ => {
					self.skipped = self.skipped.saturating_add(1);
					What::Other
				},
			},
			What::Material => What::Material,
			_ => What::Other,
		}
	}

	/// Reads every element's records from `reader`.
	fn read(mut self, header: &Header, mut reader: Reader, input: Input) -> Result<Mesh, Error> {
		let mut scalars: Vec<f64> = Vec::new();
		let mut lists: [Vec<f64>; 2] = Default::default();
		let mut missing = 0usize;
		let mut ended = false;
		let mut vertex = false;
		for element in &header.elements {
			let count = element.count;
			if ended {
				missing = missing.saturating_add(count);
				continue;
			}
			let is_vertex = element.name == b"vertex";
			if element.props.is_empty() {
				// Nothing to read: no record takes any data.
				if is_vertex {
					self.skipped = self.skipped.saturating_add(count);
				}
				continue;
			}
			let mut roles = Role::all(What::of(&element.name), element);
			let what = self.what(element, &roles, header, vertex);
			vertex |= what == What::Vertex;
			if what == What::Other {
				roles.fill(Role::Skip);
			}
			scalars.clear();
			scalars.resize(element.props.len(), 0.0);
			let mut done = 0;
			match (&mut reader, Layout::of(element, &roles)) {
				(Reader::Binary { data, pos, big }, Some(layout)) => {
					if layout.fields.is_empty() {
						done = ((data.len() - *pos) / layout.stride).min(count);
						*pos += done * layout.stride;
					} else {
						while done < count {
							let Some(record) = data.get(*pos..*pos + layout.stride) else {
								break;
							};
							for &(offset, ty, k) in &layout.fields {
								scalars[k] = ty.read(&record[offset..], *big);
							}
							*pos += layout.stride;
							self.apply(what, element, &roles, &scalars, &lists);
							done += 1;
						}
					}
				},
				(reader, _) => {
					while done < count && reader.start() {
						match record(reader, element, &roles, &mut scalars, &mut lists) {
							Ok(()) => self.apply(what, element, &roles, &scalars, &lists),
							Err(Stop::Bad) => self.bad(what),
							Err(Stop::End) => break,
						}
						done += 1;
					}
				},
			}
			if is_vertex && what == What::Other {
				self.skipped = self.skipped.saturating_add(done);
			}
			if done < count {
				missing = missing.saturating_add(count - done);
				ended = true;
			}
		}
		if ended && input == Input::Complete {
			if self.positions.is_empty() {
				return Err(Error::Truncated);
			}
			self.skipped = self.skipped.saturating_add(missing);
		}
		Ok(self.finish())
	}

	/// A malformed ASCII record of a `what`.
	fn bad(&mut self, what: What) {
		self.skipped = self.skipped.saturating_add(1);
		match what {
			// Keep the numbering faces rely on.
			What::Vertex => {
				self.push_vertex(Vec3::ZERO, false, Vec3::ZERO, [255; 4], Vec2::ZERO, NONE);
			},
			What::Grid => self.grid.push(NONE),
			_ => {},
		}
	}

	/// Uses a whole record.
	fn apply(
		&mut self,
		what: What,
		element: &Element,
		roles: &[Role],
		scalars: &[f64],
		lists: &[Vec<f64>; 2],
	) {
		match what {
			What::Vertex => self.vertex(element, roles, scalars),
			What::Face => self.face(element, roles, scalars, lists),
			What::Edge => self.edge(element, roles, scalars),
			What::Strips => self.strip(&lists[0]),
			What::Grid => self.cell(&lists[0]),
			What::Material => self.material(element, roles, scalars),
			What::Other => {},
		}
	}

	/// `value` as a vertex number below the declared count.
	fn index(&self, value: f64) -> Option<u32> {
		integer(value, self.declared)
	}

	/// Whether vertex `v` was read and is invalid.
	fn known_bad(&self, v: u32) -> bool {
		self.valid.get(v as usize).is_some_and(|ok| !ok)
	}

	/// What a primitive's index run holds for vertex `v` without attributes.
	fn plain(&mut self, v: u32) -> u32 {
		if self.deindex {
			self.corners.push(Corner::plain(v));
			(self.corners.len() - 1) as u32
		} else {
			v
		}
	}

	/// The material key of (table material, texture), counting its use.
	fn combo(&mut self, table: u32, texture: u32) -> Option<usize> {
		if table == NONE && texture == NONE {
			return None;
		}
		let next = self.combos.len();
		let at = *self.combo_index.entry((table, texture)).or_insert(next);
		if at == next {
			self.combos.push((table, texture));
			self.combo_uses.push(0);
		}
		self.combo_uses[at] += 1;
		Some(at)
	}

	/// Appends one vertex slot.
	fn push_vertex(
		&mut self,
		position: Vec3,
		valid: bool,
		normal: Vec3,
		color: [u8; 4],
		uv: Vec2,
		material: u32,
	) {
		self.positions.push(position);
		self.valid.push(valid);
		if self.has_normal {
			self.normals.push(unit(normal));
		}
		if self.has_color {
			self.colors.push(Rgba8(color));
		}
		if self.has_uv {
			self
				.uvs
				.push(uv.map(|c| if c.is_finite() { c } else { 0.0 }));
		}
		if self.has_material {
			self.materials.push(material);
		}
	}

	/// Reads the `ushort` channels of a vertex's `color` over their whole
	/// range once one (`raw`, as read) is above 255. Until then they are
	/// bytes stored in 16 bits and stay as read.
	fn widen(&mut self, color: &mut [u8; 4], raw: [f64; 4]) {
		let sixteen = self.sixteen;
		if !self.wide
			&& sixteen
				.iter()
				.zip(raw)
				.any(|(&on, value)| on && value > 255.0)
		{
			self.wide = true;
			// The vertices before this one hold their values as read.
			for stored in &mut self.colors {
				for (c, on) in stored.0.iter_mut().zip(sixteen) {
					if on {
						*c = byte16(f64::from(*c));
					}
				}
			}
		}
		if self.wide {
			for ((c, value), on) in color.iter_mut().zip(raw).zip(sixteen) {
				if on {
					*c = byte16(value);
				}
			}
		}
	}

	/// Uses one vertex record.
	fn vertex(&mut self, element: &Element, roles: &[Role], scalars: &[f64]) {
		let mut position = DVec3::ZERO;
		let mut normal = Vec3::ZERO;
		let mut color = [255u8; 4];
		let mut raw = [0.0f64; 4];
		let mut uv = Vec2::ZERO;
		let mut dc = DVec3::ZERO;
		let mut opacity = 0.0f64;
		let mut material = NONE;
		for ((role, &value), prop) in roles.iter().zip(scalars).zip(&element.props) {
			match *role {
				Role::Position(i) => position[i] = value,
				Role::Normal(i) => normal[i] = value as f32,
				Role::Color(i) => {
					color[i] = byte(value, prop.ty());
					raw[i] = value;
				},
				Role::Uv(i) => uv[i] = value as f32,
				Role::Dc(i) => dc[i] = value,
				Role::Opacity => opacity = value,
				Role::MaterialIndex => match integer(value, usize::MAX) {
					Some(m) => material = m,
					None => self.skipped = self.skipped.saturating_add(1),
				},
				_ => {},
			}
		}
		if self.sixteen != [false; 4] {
			self.widen(&mut color, raw);
		}
		if self.splat {
			for (c, d) in color.iter_mut().zip(dc.to_array()) {
				*c = byte(0.5 + SH_C0 * d, Ty::F64);
			}
			color[3] = byte(1.0 / (1.0 + (-opacity).exp()), Ty::F64);
		}
		let finite = position.is_finite();
		let local = match (self.double, finite) {
			(true, true) => {
				let o = *self.origin.get_or_insert(position);
				(position - o).as_vec3()
			},
			_ => position.as_vec3(),
		};
		let valid = finite && local.is_finite();
		if !valid {
			self.skipped = self.skipped.saturating_add(1);
		}
		let local = if valid { local } else { Vec3::ZERO };
		self.push_vertex(local, valid, normal, color, uv, material);
	}

	/// Uses one face record.
	fn face(&mut self, element: &Element, roles: &[Role], scalars: &[f64], lists: &[Vec<f64>; 2]) {
		self.verts.clear();
		for &v in &lists[0] {
			let Some(v) = self.index(v) else {
				self.skipped = self.skipped.saturating_add(1);
				return;
			};
			self.verts.push(v);
		}
		let n = self.verts.len();
		if n < 3 || self.verts.iter().any(|&v| self.known_bad(v)) {
			self.skipped = self.skipped.saturating_add(1);
			return;
		}
		let mut rgba = [255u8; 4];
		let mut colored = false;
		let mut normal = Vec3::ZERO;
		let mut normaled = false;
		let mut texnumber = None;
		let mut table = NONE;
		let mut texcoords = false;
		for ((role, &value), prop) in roles.iter().zip(scalars).zip(&element.props) {
			match *role {
				Role::Color(i) => {
					rgba[i] = byte(value, prop.ty());
					colored = true;
				},
				Role::Normal(i) => {
					normal[i] = value as f32;
					normaled = true;
				},
				Role::TexNumber => texnumber = Some(value),
				Role::MaterialIndex => match integer(value, usize::MAX) {
					Some(m) => table = m,
					None => self.skipped = self.skipped.saturating_add(1),
				},
				Role::TexCoord => texcoords = true,
				_ => {},
			}
		}
		let uvs = (texcoords && !lists[1].is_empty()).then_some(lists[1].as_slice());
		if uvs.is_some_and(|uvs| uvs.len() != 2 * n)
			|| (self.deindex && self.corners.len() + n > NONE as usize)
		{
			self.skipped = self.skipped.saturating_add(1);
			return;
		}
		let texture = if self.textures.is_empty() {
			NONE
		} else {
			let chosen = texnumber.map_or(Some(0), |t| integer(t, self.textures.len()));
			chosen.unwrap_or_else(|| {
				self.skipped = self.skipped.saturating_add(1);
				NONE
			})
		};
		// Triangulate in the polygon's plane once its corners are known;
		// faces declared before the vertices fan.
		self.local.clear();
		let triangles = if self
			.verts
			.iter()
			.all(|&v| (v as usize) < self.positions.len())
		{
			self.flat.clear();
			self
				.flat
				.extend(self.verts.iter().map(|&v| self.positions[v as usize]));
			self.triangulator.run(&self.flat, &mut self.local)
		} else {
			for i in 1..n as u32 - 1 {
				self.local.extend([0, i, i + 1]);
			}
			n - 2
		};
		if triangles == 0 {
			self.skipped = self.skipped.saturating_add(1);
			return;
		}
		let base = self.corners.len();
		if self.deindex {
			let color = colored.then_some(Rgba8(rgba));
			let normal = normaled.then(|| unit(normal));
			self.corner_color |= colored;
			self.corner_uv |= uvs.is_some();
			for (k, &vertex) in self.verts.iter().enumerate() {
				let uv = uvs.map(|uvs| {
					Vec2::new(uvs[2 * k] as f32, uvs[2 * k + 1] as f32)
						.map(|c| if c.is_finite() { c } else { 0.0 })
				});
				self.corners.push(Corner { vertex, color, normal, uv });
			}
		}
		let material = self.combo(table, texture);
		let target = if texture != NONE && uvs.is_none() && !self.has_uv {
			self.groups.target_unmapped(Primitive::Triangles, material)
		} else {
			self.groups.target(Primitive::Triangles, material)
		};
		for &l in &self.local {
			target.push(if self.deindex {
				(base + l as usize) as u32
			} else {
				self.verts[l as usize]
			});
		}
		self.faces += 1;
	}

	/// Uses one edge record.
	fn edge(&mut self, element: &Element, roles: &[Role], scalars: &[f64]) {
		let (mut a, mut b) = (None, None);
		let mut rgba = [255u8; 4];
		let mut colored = false;
		for ((role, &value), prop) in roles.iter().zip(scalars).zip(&element.props) {
			match *role {
				Role::Vertex1 => a = self.index(value),
				Role::Vertex2 => b = self.index(value),
				Role::Color(i) => {
					rgba[i] = byte(value, prop.ty());
					colored = true;
				},
				_ => {},
			}
		}
		let (Some(a), Some(b)) = (a, b) else {
			self.skipped = self.skipped.saturating_add(1);
			return;
		};
		if self.known_bad(a) || self.known_bad(b) {
			self.skipped = self.skipped.saturating_add(1);
			return;
		}
		let ends = if self.deindex {
			let color = colored.then_some(Rgba8(rgba));
			self.corner_color |= colored;
			[a, b].map(|vertex| {
				self.corners.push(Corner { color, ..Corner::plain(vertex) });
				(self.corners.len() - 1) as u32
			})
		} else {
			[a, b]
		};
		self.groups.target(Primitive::Lines, None).extend(ends);
	}

	/// Uses one triangle strip: `-1` restarts it, winding alternates, and
	/// triangles repeating a vertex (strip connectors) are left out.
	fn strip(&mut self, list: &[f64]) {
		if list.iter().any(|&v| v != -1.0 && self.index(v).is_none()) {
			self.skipped = self.skipped.saturating_add(1);
			return;
		}
		let (mut a, mut b) = (None, None);
		let mut odd = false;
		for &v in list {
			if v == -1.0 {
				(a, b, odd) = (None, None, false);
				continue;
			}
			let c = v as u32;
			if let (Some(x), Some(y)) = (a, b) {
				if x != y && y != c && x != c {
					let corners = if odd { [y, x, c] } else { [x, y, c] };
					let refs = corners.map(|v| self.plain(v));
					self.groups.target(Primitive::Triangles, None).extend(refs);
					self.faces += 1;
				}
				odd = !odd;
			}
			(a, b) = (b, Some(c));
		}
	}

	/// Uses one range grid cell: its first vertex, or a hole.
	fn cell(&mut self, list: &[f64]) {
		let cell = match list.first() {
			None => NONE,
			Some(&v) => self.index(v).unwrap_or_else(|| {
				self.skipped = self.skipped.saturating_add(1);
				NONE
			}),
		};
		self.grid.push(cell);
	}

	/// Uses one material record.
	fn material(&mut self, element: &Element, roles: &[Role], scalars: &[f64]) {
		let mut material = Material::named(format!("material {}", self.table.len()));
		material.defined = true;
		let (mut diffuse, mut specular) = ([0.0f32; 3], [0.0f32; 3]);
		for ((role, &value), prop) in roles.iter().zip(scalars).zip(&element.props) {
			match *role {
				Role::Diffuse(i) => {
					diffuse[i] = fraction(value, prop.ty());
					material.diffuse = Some(diffuse);
				},
				Role::Specular(i) => {
					specular[i] = fraction(value, prop.ty());
					material.specular = Some(specular);
				},
				Role::Power if value.is_finite() => material.shininess = Some(value as f32),
				_ => {},
			}
		}
		self.table.push(material);
	}

	/// Triangles between neighboring range grid cells whose vertices are
	/// valid: two per whole quad, one when a corner is a hole.
	fn grid_triangles(&mut self) {
		let Some((rows, cols)) = self.dims else {
			return;
		};
		let grid = std::mem::take(&mut self.grid);
		let valid = &self.valid;
		let at = |r: usize, c: usize| {
			grid
				.get(r * cols + c)
				.copied()
				.filter(|&v| valid.get(v as usize).copied().unwrap_or(false))
		};
		let mut triangles: Vec<[u32; 3]> = Vec::new();
		for r in 0..rows.saturating_sub(1) {
			if (r + 1) * cols >= grid.len() {
				break;
			}
			for c in 0..cols - 1 {
				let quad = (at(r, c), at(r, c + 1), at(r + 1, c), at(r + 1, c + 1));
				let (first, second) = match quad {
					(Some(ll), Some(lr), Some(ul), Some(ur)) => (Some([ll, lr, ur]), Some([ll, ur, ul])),
					(None, Some(lr), Some(ul), Some(ur)) => (Some([lr, ur, ul]), None),
					(Some(ll), None, Some(ul), Some(ur)) => (Some([ll, ur, ul]), None),
					(Some(ll), Some(lr), None, Some(ur)) => (Some([ll, lr, ur]), None),
					(Some(ll), Some(lr), Some(ul), None) => (Some([ll, lr, ul]), None),
					_ => (None, None),
				};
				triangles.extend(first.into_iter().chain(second));
			}
		}
		for triangle in triangles {
			let refs = triangle.map(|v| self.plain(v));
			self.groups.target(Primitive::Triangles, None).extend(refs);
			self.faces += 1;
		}
	}

	/// The mesh: primitives naming missing or invalid vertices dropped,
	/// attributed corners split into their own vertices, materials resolved,
	/// a point cloud when no face or edge survives, smooth normals when the
	/// file has none.
	fn finish(mut self) -> Mesh {
		self.grid_triangles();
		let count = self.positions.len();
		let (valid, corners, deindex) = (&self.valid, &self.corners, self.deindex);
		let dropped = self.groups.retain(|i| {
			let v = if deindex {
				corners[i as usize].vertex
			} else {
				i
			};
			valid.get(v as usize).copied().unwrap_or(false)
		});
		self.skipped = self.skipped.saturating_add(dropped);
		let (mut indices, mut parts) = std::mem::take(&mut self.groups).finish();
		let size = |primitive: Primitive| {
			parts
				.iter()
				.filter(|p| p.primitive == primitive)
				.map(|p| (p.range.end - p.range.start) as usize)
				.sum::<usize>()
		};
		let (triangles, lines) = (size(Primitive::Triangles) / 3, size(Primitive::Lines) / 2);

		// Corners with attributes of their own become vertices of their own.
		let mut sources: Vec<u32> = Vec::new();
		let mut face_normals: Vec<Option<Vec3>> = Vec::new();
		if deindex {
			if self.corner_color && !self.has_color {
				self.colors = vec![Rgba8([255; 4]); count];
				self.has_color = true;
			}
			if self.corner_uv && !self.has_uv {
				self.uvs = vec![Vec2::ZERO; count];
				self.has_uv = true;
			}
			let mut shared: HashMap<CornerKey, u32> = HashMap::default();
			for i in &mut indices {
				let corner = self.corners[*i as usize];
				if corner.is_plain() {
					*i = corner.vertex;
					continue;
				}
				let next = self.positions.len() as u32;
				let at = *shared.entry(corner.key()).or_insert(next);
				if at == next {
					let v = corner.vertex as usize;
					self.positions.push(self.positions[v]);
					self.valid.push(true);
					if self.has_normal {
						self.normals.push(corner.normal.unwrap_or(self.normals[v]));
					}
					if self.has_color {
						self.colors.push(corner.color.unwrap_or(self.colors[v]));
					}
					if self.has_uv {
						self.uvs.push(corner.uv.unwrap_or(self.uvs[v]));
					}
					if self.has_material {
						self.materials.push(self.materials[v]);
					}
					sources.push(corner.vertex);
					face_normals.push(corner.normal);
				}
				*i = at;
			}
		}

		let points = if triangles == 0 && lines == 0 {
			let mut groups = Groups::default();
			let mut points = 0;
			for v in 0..count {
				if !self.valid[v] {
					continue;
				}
				let material = match self.materials.get(v) {
					Some(&m) => self.combo(m, NONE),
					None => None,
				};
				groups.target(Primitive::Points, material).push(v as u32);
				points += 1;
			}
			(indices, parts) = groups.finish();
			points
		} else {
			0
		};

		let normals = if self.has_normal {
			self.normals
		} else {
			let mut acc = vec![Vec3::ZERO; count];
			if triangles > 0 {
				let lists = parts
					.iter()
					.filter(|p| p.primitive == Primitive::Triangles)
					.map(|p| &indices[p.range.start as usize..p.range.end as usize]);
				let source = |i: u32| {
					Some(match (i as usize).checked_sub(count) {
						Some(k) => sources[k],
						None => i,
					})
				};
				accumulate_normals(&self.positions, lists, &mut acc, source);
			}
			let mut normals: Vec<Vec3> = acc.into_iter().map(unit).collect();
			for (&source, normal) in sources.iter().zip(face_normals) {
				normals.push(normal.unwrap_or(normals[source as usize]));
			}
			normals
		};

		// Materials: one per texture file, the table, then table materials
		// a texture was combined with.
		let mut materials: Vec<Material> = self
			.textures
			.iter()
			.map(|path| {
				let mut m = Material::named(path.clone());
				m.defined = true;
				m.diffuse_map = Some(Map::file(path.clone()));
				m
			})
			.collect();
		let textures = materials.len();
		materials.extend(self.table.iter().cloned());
		let mut resolved: Vec<Option<usize>> = Vec::with_capacity(self.combos.len());
		for (&(table, texture), &uses) in self.combos.iter().zip(&self.combo_uses) {
			let table = (table != NONE).then_some(table as usize);
			let found = table.filter(|&t| t < self.table.len());
			if table.is_some() && found.is_none() {
				self.skipped = self.skipped.saturating_add(uses);
			}
			resolved.push(match (found, texture) {
				(None, NONE) => None,
				(None, t) => Some(t as usize),
				(Some(t), NONE) => Some(textures + t),
				(Some(t), x) => {
					let path = &self.textures[x as usize];
					let mut m = self.table[t].clone();
					m.name = format!("{} {path}", m.name);
					m.diffuse_map = Some(Map::file(path.clone()));
					materials.push(m);
					Some(materials.len() - 1)
				},
			});
		}
		for part in &mut parts {
			part.material = part.material.and_then(|k| resolved[k]);
		}

		let stats = crate::Stats {
			// The file's vertex records, not the corners split off them.
			vertices: count,
			faces: self.faces,
			triangles,
			lines,
			points,
			skipped: self.skipped,
		};
		Mesh {
			positions: self.positions,
			normals,
			colors: self.has_color.then_some(self.colors),
			uvs: self.has_uv.then_some(self.uvs),
			indices,
			parts,
			materials,
			origin: self.origin.unwrap_or(DVec3::ZERO),
			stats,
			..Mesh::default()
		}
	}
}

/// Reads one record's values: used scalars into `scalars`, used lists into
/// `lists`; the rest is passed over.
fn record(
	reader: &mut Reader,
	element: &Element,
	roles: &[Role],
	scalars: &mut [f64],
	lists: &mut [Vec<f64>; 2],
) -> Result<(), Stop> {
	for (k, (prop, role)) in element.props.iter().zip(roles).enumerate() {
		match prop.kind {
			Kind::Scalar(ty) if *role == Role::Skip => reader.skip(ty, 1)?,
			Kind::Scalar(ty) => scalars[k] = reader.value(ty)?,
			Kind::List { count, item } => {
				let n = reader.value(count)?;
				if !(n >= 0.0 && n.fract() == 0.0) {
					return Err(reader.malformed());
				}
				let n = n as usize;
				match role.list() {
					Some(slot) => {
						reader.fits(item, n)?;
						let list = &mut lists[slot];
						list.clear();
						for _ in 0..n {
							list.push(reader.value(item)?);
						}
					},
					None => reader.skip(item, n)?,
				}
			},
		}
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use std::fmt::Write as _;

	use super::*;
	use crate::{Files, Format, Part, parse as parse_any};

	const ASCII: &str = "ply\nformat ascii 1.0\ncomment made by hand\nelement vertex 4\nproperty \
	                     float x\nproperty float y\nproperty float z\nproperty uchar red\nproperty \
	                     uchar green\nproperty uchar blue\nelement face 1\nproperty list uchar int \
	                     vertex_indices\nend_header\n0 0 0 255 0 0\n1 0 0 0 255 0\n1 1 0 0 0 \
	                     255\n0 1 0 10 20 30\n4 0 1 2 3\n";

	/// Binary data in one byte order.
	struct Out {
		/// The bytes so far.
		bytes: Vec<u8>,
		/// Big endian.
		big:   bool,
	}

	impl Out {
		/// A file starting with `header` (its `format` line is added).
		fn new(big: bool, header: &str) -> Self {
			let format = if big {
				"binary_big_endian"
			} else {
				"binary_little_endian"
			};
			let bytes = format!("ply\nformat {format} 1.0\n{header}end_header\n").into_bytes();
			Self { bytes, big }
		}

		/// Appends a float.
		fn f32(&mut self, v: f32) {
			let b = if self.big {
				v.to_be_bytes()
			} else {
				v.to_le_bytes()
			};
			self.bytes.extend_from_slice(&b);
		}

		/// Appends a double.
		fn f64(&mut self, v: f64) {
			let b = if self.big {
				v.to_be_bytes()
			} else {
				v.to_le_bytes()
			};
			self.bytes.extend_from_slice(&b);
		}

		/// Appends an int.
		fn i32(&mut self, v: i32) {
			let b = if self.big {
				v.to_be_bytes()
			} else {
				v.to_le_bytes()
			};
			self.bytes.extend_from_slice(&b);
		}

		/// Appends a uchar.
		fn u8(&mut self, v: u8) {
			self.bytes.push(v);
		}
	}

	/// The colors of each triangle's corners.
	fn triangle_colors(mesh: &Mesh) -> Vec<[Rgba8; 3]> {
		let colors = mesh.colors.as_ref().unwrap();
		mesh
			.indices
			.as_chunks::<3>()
			.0
			.iter()
			.map(|t| t.map(|i| colors[i as usize]))
			.collect()
	}

	#[test]
	fn ascii_colors_and_faces() {
		let mesh =
			parse_any(Format::Ply, ASCII.as_bytes(), Input::Complete, &Files::default()).unwrap();
		assert_eq!(mesh.indices, [0, 1, 2, 0, 2, 3]);
		assert_eq!(mesh.stats.faces, 1);
		assert_eq!(mesh.stats.triangles, 2);
		assert_eq!(mesh.stats.points, 0);
		let colors = mesh.colors.as_ref().unwrap();
		assert_eq!(colors[0], Rgba8::new(255, 0, 0, 255));
		assert_eq!(colors[3], Rgba8::new(10, 20, 30, 255));
		// Smooth normals of a flat quad in z = 0 face +z.
		assert!(mesh.normals.iter().all(|n| (n[2] - 1.0).abs() < 1e-6));
		assert!(mesh.uvs.is_none());
		assert_eq!(mesh.origin, DVec3::ZERO);
	}

	#[test]
	fn crlf_header_and_float_colors() {
		let text = "ply\r\nformat ascii 1.0\r\nelement vertex 2\r\nproperty double x\r\nproperty \
		            double y\r\nproperty double z\r\nproperty float r\r\nproperty float \
		            g\r\nproperty float b\r\nproperty float s\r\nproperty float \
		            t\r\nend_header\r\n0 0 0 1 0.5 0 0.25 0.75\r\n1 1 1 0 0 0 1 1\r\n";
		let mesh =
			parse_any(Format::Ply, text.as_bytes(), Input::Complete, &Files::default()).unwrap();
		assert_eq!(mesh.colors.as_ref().unwrap()[0], Rgba8::new(255, 128, 0, 255));
		assert_eq!(mesh.uvs.as_ref().unwrap()[0], Vec2::new(0.25, 0.75));
		assert_eq!(mesh.stats.points, 2, "no faces: a point cloud");
	}

	#[test]
	fn ushort_vertex_colors_span_sixteen_bits() {
		let header = "ply\nformat ascii 1.0\nelement vertex 4\nproperty float x\nproperty float \
		              y\nproperty float z\nproperty uint16 red\nproperty uint16 green\nproperty \
		              ushort blue\nproperty uchar alpha\nend_header\n";
		let colors = |records: &str| {
			let text = format!("{header}{records}");
			parse(text.as_bytes(), Input::Complete)
				.unwrap()
				.colors
				.unwrap()
		};
		// As PDAL writes a LAS cloud's colors; the first value above 255
		// comes after a whole record and after its own record's red.
		assert_eq!(
			colors(
				"0 0 0 200 100 0 128\n1 0 0 300 65535 0 128\n0 1 0 65535 32896 0 7\n1 1 0 0 257 65535 \
				 255\n"
			),
			[
				Rgba8::new(1, 0, 0, 128),
				Rgba8::new(1, 255, 0, 128),
				Rgba8::new(255, 128, 0, 7),
				Rgba8::new(0, 1, 255, 255),
			]
		);
		// Bytes stored in 16 bits stay bytes.
		assert_eq!(
			colors("0 0 0 255 128 0 128\n1 0 0 0 255 64 128\n0 1 0 10 20 30 7\n1 1 0 0 0 0 255\n"),
			[
				Rgba8::new(255, 128, 0, 128),
				Rgba8::new(0, 255, 64, 128),
				Rgba8::new(10, 20, 30, 7),
				Rgba8::new(0, 0, 0, 255),
			]
		);
	}

	/// A binary PLY: a triangle's vertices (with an unknown `quality` double
	/// between y and z, and an unknown list), one face with an extra list
	/// after the indices, and an unknown element.
	fn binary(big: bool) -> Vec<u8> {
		let mut out = Out::new(
			big,
			"element vertex 3\nproperty float x\nproperty float y\nproperty double quality\nproperty \
			 float z\nproperty list uchar ushort tags\nproperty uchar alpha\nelement face \
			 1\nproperty list uchar uint vertex_indices\nproperty list int float extra\nelement junk \
			 2\nproperty short j\n",
		);
		for (i, p) in [[0.0f32, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 2.0, 0.0]]
			.iter()
			.enumerate()
		{
			out.f32(p[0]);
			out.f32(p[1]);
			out.f64(7.5);
			out.f32(p[2]);
			out.u8(i as u8);
			for _ in 0..i {
				out.u8(0xbe);
				out.u8(0xef);
			}
			out.u8(128);
		}
		out.u8(3);
		for i in [0, 1, 2] {
			out.i32(i);
		}
		out.i32(2);
		out.f32(1.0);
		out.f32(2.0);
		out.bytes.extend_from_slice(&[0xff; 4]);
		out.bytes
	}

	#[test]
	fn binary_both_endians() {
		for big in [false, true] {
			let bytes = binary(big);
			let mesh = parse_any(Format::Ply, &bytes, Input::Complete, &Files::default()).unwrap();
			assert_eq!(
				mesh.positions,
				[Vec3::ZERO, Vec3::new(2.0, 0.0, 0.0), Vec3::new(0.0, 2.0, 0.0)],
				"big {big}"
			);
			assert_eq!(mesh.indices, [0, 1, 2]);
			assert_eq!(mesh.stats.skipped, 0);
			assert_eq!(mesh.colors.as_ref().unwrap()[1], Rgba8::new(255, 255, 255, 128));
			assert_eq!(mesh.parts, [Part {
				primitive: Primitive::Triangles,
				range:     0..3,
				material:  None,
				mapped:    true,
				scope:     0,
			}]);
		}
	}

	#[test]
	fn partial_binary_uses_whole_records() {
		let bytes = binary(false);
		let header_end = bytes
			.array_windows()
			.position(|w| w == b"end_header\n")
			.unwrap()
			+ 11;
		// Header cut: an empty Ok mesh.
		for cut in [0, 2, 3, 4, 20, header_end - 1] {
			let mesh = parse(&bytes[..cut], Input::Partial).unwrap();
			assert!(mesh.is_empty() && mesh.positions.is_empty(), "cut {cut}");
		}
		// The first vertex is 4 + 4 + 8 + 4 + 1 + 0 + 1 = 22 bytes; cut inside
		// the second one.
		let mesh = parse(&bytes[..header_end + 30], Input::Partial).unwrap();
		assert_eq!(mesh.positions.len(), 1);
		assert_eq!(mesh.stats.points, 1, "points until faces arrive");
		assert_eq!(mesh.stats.skipped, 0);
		// Faces arrived but the junk did not.
		let mesh = parse(&bytes[..bytes.len() - 3], Input::Partial).unwrap();
		assert_eq!(mesh.stats.triangles, 1);
		// Complete but short: what was read, the rest counted.
		let mesh = parse(&bytes[..header_end + 30], Input::Complete).unwrap();
		assert_eq!(mesh.positions.len(), 1);
		assert_eq!(mesh.stats.skipped, 2 + 1 + 2);
		// Complete and nothing readable: truncated.
		assert!(matches!(parse(&bytes[..header_end + 5], Input::Complete), Err(Error::Truncated)));
	}

	#[test]
	fn partial_ascii() {
		let cut = ASCII.find("1 1 0 0 0").unwrap() + 4;
		let mesh = parse(&ASCII.as_bytes()[..cut], Input::Partial).unwrap();
		assert_eq!(mesh.positions.len(), 2);
		assert_eq!(mesh.stats.points, 2);
		let cut = ASCII.find("4 0 1 2 3").unwrap() + 7;
		let mesh = parse(&ASCII.as_bytes()[..cut], Input::Partial).unwrap();
		assert_eq!(mesh.positions.len(), 4);
		assert_eq!(mesh.stats.triangles, 0);
		assert!(parse(b"pl", Input::Partial).unwrap().is_empty());
		assert!(parse(b"ply\r", Input::Partial).unwrap().is_empty());
		assert!(
			parse(b"ply\nformat ascii 1.0\nelem", Input::Partial)
				.unwrap()
				.is_empty()
		);
	}

	#[test]
	fn packed_and_wrapped_ascii_records() {
		let text = "ply\nformat ascii 1.0\nelement vertex 3\nproperty float x\nproperty float \
		            y\nproperty float z\nelement face 1\nproperty list uchar int \
		            vertex_indices\nend_header\n10 0 0 0 20\r\n0\t0 0 30\n3\n0 1\n  2\n";
		let full = [Vec3::new(10.0, 0.0, 0.0), Vec3::new(0.0, 20.0, 0.0), Vec3::new(0.0, 0.0, 30.0)];
		let mesh = parse(text.as_bytes(), Input::Complete).unwrap();
		assert_eq!(mesh.positions, full);
		assert_eq!(mesh.indices, [0, 1, 2]);
		assert_eq!(mesh.stats.skipped, 0);
		for cut in 0..=text.len() {
			let mesh = parse(&text.as_bytes()[..cut], Input::Partial).unwrap();
			let n = mesh.positions.len();
			assert_eq!(mesh.positions, full[..n], "cut {cut}");
			// The face's last index is whole once its newline arrived.
			assert_eq!(mesh.stats.triangles == 1, cut == text.len(), "cut {cut}");
			assert_eq!(mesh.stats.skipped, 0, "cut {cut}");
		}
		// The last token counts once the whole file is there.
		let mesh = parse(text.trim_end().as_bytes(), Input::Complete).unwrap();
		assert_eq!(mesh.stats.triangles, 1);
	}

	#[test]
	fn malformed_vertex_keeps_numbering() {
		let text = "ply\nformat ascii 1.0\nelement vertex 4\nproperty float x\nproperty float \
		            y\nproperty float z\nelement face 2\nproperty list uchar int \
		            vertex_indices\nelement edge 2\nproperty int vertex1\nproperty int \
		            vertex2\nend_header\n0 0 0\n1 oops 0\n1 1 0\n0 1 0\n3 0 2 3\n3 0 1 2\n0 3\n0 1\n";
		let mesh = parse(text.as_bytes(), Input::Complete).unwrap();
		assert_eq!(mesh.positions[2], Vec3::new(1.0, 1.0, 0.0));
		assert_eq!(mesh.positions[3], Vec3::new(0.0, 1.0, 0.0));
		assert_eq!(mesh.indices, [0, 2, 3, 0, 3]);
		assert_eq!(mesh.stats.triangles, 1);
		assert_eq!(mesh.stats.lines, 1);
		assert_eq!(mesh.stats.skipped, 3, "the vertex, the face and the edge using it");
		// Without faces the invalid vertex is not a point either.
		let cloud = text.split("element face").next().unwrap().to_owned()
			+ "end_header\n0 0 0\n1 oops 0\n1 1 0\n0 1 0\n";
		let mesh = parse(cloud.as_bytes(), Input::Complete).unwrap();
		assert_eq!(mesh.indices, [0, 2, 3]);
		assert_eq!(mesh.stats.points, 3);
	}

	#[test]
	fn huge_counts_stay_bounded() {
		let max = usize::MAX;
		// Property-free elements read nothing and make no vertices; a huge
		// skipped element ends with the data.
		let header = format!(
			"element junk {max}\nelement vertex {max}\nproperty float x\nproperty float y\nproperty \
			 float z\nelement face {max}\nproperty list uchar int vertex_indices\nelement pad \
			 {max}\nproperty uchar p\n"
		);
		for big in [false, true] {
			let mut out = Out::new(big, &header);
			for c in [1.0, 2.0, 3.0] {
				out.f32(c);
			}
			out.u8(7);
			let mesh = parse(&out.bytes, Input::Complete).unwrap();
			assert_eq!(mesh.positions, [Vec3::new(1.0, 2.0, 3.0)]);
			assert_eq!(mesh.stats.points, 1);
			assert_eq!(mesh.stats.skipped, max);
			let mesh = parse(&out.bytes, Input::Partial).unwrap();
			assert_eq!(mesh.stats.points, 1);
		}
		let text = format!("ply\nformat ascii 1.0\n{header}end_header\n1 2 3\n");
		let mesh = parse(text.as_bytes(), Input::Complete).unwrap();
		assert_eq!(mesh.stats.points, 1);
		assert_eq!(mesh.stats.skipped, max);
		// A property-free vertex element: no vertices at all.
		let mut out = Out::new(
			false,
			&format!("element vertex {max}\nelement face 1\nproperty list uchar int vertex_indices\n"),
		);
		out.u8(3);
		for i in [0, 1, 2] {
			out.i32(i);
		}
		let mesh = parse(&out.bytes, Input::Complete).unwrap();
		assert!(mesh.positions.is_empty() && mesh.is_empty());
		// A huge fixed-width element over short data is passed in one step.
		let mut out = Out::new(false, &format!("element pad {max}\nproperty double p\n"));
		out.bytes.resize(out.bytes.len() + 1000, 0);
		assert!(matches!(parse(&out.bytes, Input::Complete), Err(Error::Truncated)));
		assert!(parse(&out.bytes, Input::Partial).unwrap().is_empty());
	}

	#[test]
	fn adjacent_faces_keep_their_colors_and_normals() {
		let header = "element vertex 4\nproperty float x\nproperty float y\nproperty float \
		              z\nelement face 2\nproperty list uchar int vertex_indices\nproperty uchar \
		              red\nproperty uchar green\nproperty uchar blue\nproperty float nx\nproperty \
		              float ny\nproperty float nz\n";
		let positions = [
			Vec3::new(0.0, 0.0, 0.0),
			Vec3::new(1.0, 0.0, 0.0),
			Vec3::new(1.0, 1.0, 0.0),
			Vec3::new(0.0, 1.0, 0.0),
		];
		let faces: [([i32; 3], [u8; 3], Vec3); 2] = [
			([0, 1, 2], [255, 0, 0], Vec3::new(0.0, 0.0, 2.0)),
			([0, 2, 3], [0, 255, 0], Vec3::new(0.0, 1.0, 0.0)),
		];
		let mut files = vec![{
			let mut text = format!("ply\nformat ascii 1.0\n{header}end_header\n");
			for p in positions {
				writeln!(text, "{} {} {}", p[0], p[1], p[2]).unwrap();
			}
			for (v, c, n) in faces {
				writeln!(
					text,
					"3 {} {} {} {} {} {} {} {} {}",
					v[0], v[1], v[2], c[0], c[1], c[2], n[0], n[1], n[2]
				)
				.unwrap();
			}
			text.into_bytes()
		}];
		for big in [false, true] {
			let mut out = Out::new(big, header);
			for c in positions.iter().flat_map(|p| p.to_array()) {
				out.f32(c);
			}
			for (v, c, n) in faces {
				out.u8(3);
				for i in v {
					out.i32(i);
				}
				for c in c {
					out.u8(c);
				}
				for c in n.to_array() {
					out.f32(c);
				}
			}
			files.push(out.bytes);
		}
		let red = Rgba8::new(255, 0, 0, 255);
		let green = Rgba8::new(0, 255, 0, 255);
		for bytes in files {
			let mesh = parse(&bytes, Input::Complete).unwrap();
			assert_eq!(triangle_colors(&mesh), [[red; 3], [green; 3]]);
			let normals: Vec<Vec3> = mesh
				.indices
				.iter()
				.map(|&i| mesh.normals[i as usize])
				.collect();
			assert_eq!(normals[..3], [Vec3::new(0.0, 0.0, 1.0); 3]);
			assert_eq!(normals[3..], [Vec3::new(0.0, 1.0, 0.0); 3]);
			let corners: Vec<Vec3> = mesh
				.indices
				.iter()
				.map(|&i| mesh.positions[i as usize])
				.collect();
			assert_eq!(corners, [0, 1, 2, 0, 2, 3].map(|i| positions[i]));
			assert_eq!(mesh.stats.triangles, 2);
		}
	}

	#[test]
	fn texture_files_texcoords_and_texnumbers() {
		let text = "ply\nformat ascii 1.0\ncomment TextureFile wood grain.png\ncomment TextureFile \
		            b.png\nelement vertex 4\nproperty float x\nproperty float y\nproperty float \
		            z\nelement face 4\nproperty list uchar int vertex_indices\nproperty list uchar \
		            float texcoord\nproperty int texnumber\nend_header\n0 0 0\n1 0 0\n1 1 0\n0 1 \
		            0\n3 0 1 2 6 0 0 1 0 1 1 0\n3 0 2 3 6 0.5 0.5 0.5 0.5 0 1 1\n3 0 1 3 4 0 0 1 1 \
		            0\n3 1 2 3 0 0\n";
		let mesh = parse(text.as_bytes(), Input::Complete).unwrap();
		let paths: Vec<_> = mesh
			.materials
			.iter()
			.map(|m| (m.defined, m.diffuse_map.clone()))
			.collect();
		assert_eq!(paths, [
			(true, Some(Map::file("wood grain.png".to_owned()))),
			(true, Some(Map::file("b.png".to_owned()))),
		]);
		let parts: Vec<_> = mesh
			.parts
			.iter()
			.map(|p| (p.range.clone(), p.material, p.mapped))
			.collect();
		assert_eq!(parts, [(0..3, Some(0), true), (3..6, Some(1), true), (6..9, Some(0), false)]);
		let uvs = mesh.uvs.as_ref().unwrap();
		let corner_uvs: Vec<Vec2> = mesh.indices[..6].iter().map(|&i| uvs[i as usize]).collect();
		assert_eq!(corner_uvs, [
			Vec2::new(0.0, 0.0),
			Vec2::new(1.0, 0.0),
			Vec2::new(1.0, 1.0),
			Vec2::new(0.5, 0.5),
			Vec2::new(0.5, 0.5),
			Vec2::new(0.0, 1.0)
		]);
		// Vertex 0 and 2 sit on a seam: two output vertices each.
		assert_ne!(mesh.indices[0], mesh.indices[3]);
		assert_ne!(mesh.indices[2], mesh.indices[4]);
		assert_eq!(
			mesh.positions[mesh.indices[0] as usize],
			mesh.positions[mesh.indices[3] as usize]
		);
		assert_eq!(mesh.stats.skipped, 1, "the face with three texcoord values");
		assert_eq!(mesh.stats.faces, 3);
	}

	#[test]
	fn material_table_after_faces() {
		let text = "ply\nformat ascii 1.0\nelement vertex 3\nproperty float x\nproperty float \
		            y\nproperty float z\nelement face 3\nproperty list uchar int \
		            vertex_indices\nproperty int material_index\nelement material 2\nproperty uchar \
		            diffuse_red\nproperty uchar diffuse_green\nproperty uchar \
		            diffuse_blue\nproperty float specular_power\nend_header\n0 0 0\n1 0 0\n0 1 0\n3 \
		            0 1 2 1\n3 0 2 1 5\n3 0 1 2 0\n0 0 255 20\n255 0 0 10\n";
		let mesh = parse(text.as_bytes(), Input::Complete).unwrap();
		assert_eq!(mesh.materials.len(), 2);
		assert_eq!(mesh.materials[0].diffuse, Some([0.0, 0.0, 1.0]));
		assert_eq!(mesh.materials[0].shininess, Some(20.0));
		assert_eq!(mesh.materials[1].diffuse, Some([1.0, 0.0, 0.0]));
		let parts: Vec<_> = mesh
			.parts
			.iter()
			.map(|p| (p.range.clone(), p.material))
			.collect();
		assert_eq!(parts, [(0..3, Some(1)), (3..6, None), (6..9, Some(0))]);
		assert_eq!(mesh.stats.skipped, 1, "material 5 does not exist");
	}

	#[test]
	fn vertex_materials_color_point_clouds() {
		let text = "ply\nformat ascii 1.0\nelement material 1\nproperty float diffuse_red\nproperty \
		            float diffuse_green\nproperty float diffuse_blue\nelement vertex 2\nproperty \
		            float x\nproperty float y\nproperty float z\nproperty int \
		            material_index\nend_header\n1 0.5 0\n0 0 0 0\n1 0 0 0\n";
		let mesh = parse(text.as_bytes(), Input::Complete).unwrap();
		assert_eq!(mesh.parts.len(), 1);
		assert_eq!(mesh.parts[0].material, Some(0));
		assert_eq!(mesh.materials[0].diffuse, Some([1.0, 0.5, 0.0]));
	}

	#[test]
	fn tristrips_restart_and_alternate() {
		let header = "element vertex 7\nproperty float x\nproperty float y\nproperty float \
		              z\nelement tristrips 1\nproperty list int int vertex_indices\n";
		let positions = [[0, 0], [0, 1], [1, 0], [1, 1], [5, 0], [6, 0], [5, 1]];
		let strip = [0, 1, 2, 3, -1, 4, 5, 6, 6];
		let mut text = format!("ply\nformat ascii 1.0\n{header}end_header\n");
		for p in positions {
			writeln!(text, "{} {} 0", p[0], p[1]).unwrap();
		}
		writeln!(text, "{} {}", strip.len(), strip.map(|i| i.to_string()).join(" ")).unwrap();
		let mut files = vec![text.into_bytes()];
		for big in [false, true] {
			let mut out = Out::new(big, header);
			for p in positions {
				out.f32(p[0] as f32);
				out.f32(p[1] as f32);
				out.f32(0.0);
			}
			out.i32(strip.len() as i32);
			for i in strip {
				out.i32(i);
			}
			files.push(out.bytes);
		}
		for bytes in files {
			let mesh = parse(&bytes, Input::Complete).unwrap();
			assert_eq!(mesh.indices, [0, 1, 2, 2, 1, 3, 4, 5, 6]);
			assert_eq!(mesh.stats.triangles, 3);
			assert_eq!(mesh.stats.skipped, 0);
		}
	}

	#[test]
	fn range_grid_skips_holes() {
		let grid = |rows: usize| {
			format!(
				"ply\nformat ascii 1.0\nobj_info num_cols 3\nobj_info num_rows {rows}\nelement vertex \
				 5\nproperty float x\nproperty float y\nproperty float z\nelement range_grid \
				 6\nproperty list uchar int vertex_indices\nend_header\n0 0 0\n1 0 0\n2 0 0\n0 1 0\n2 \
				 1 0\n1 0\n1 1\n1 2\n1 3\n0\n1 4\n"
			)
		};
		let mesh = parse(grid(2).as_bytes(), Input::Complete).unwrap();
		assert_eq!(mesh.indices, [0, 1, 3, 1, 2, 4]);
		assert_eq!(mesh.stats.triangles, 2);
		assert_eq!(mesh.stats.skipped, 0);
		let mesh = parse(grid(3).as_bytes(), Input::Complete).unwrap();
		assert_eq!(mesh.stats.points, 5, "mismatched dimensions keep the points");
		assert_eq!(mesh.stats.skipped, 1);
	}

	#[test]
	fn gaussian_splats_preview_dc_and_opacity() {
		let mut out = Out::new(
			false,
			"element vertex 2\nproperty float x\nproperty float y\nproperty float z\nproperty float \
			 f_dc_0\nproperty float f_dc_1\nproperty float f_dc_2\nproperty float f_rest_0\nproperty \
			 float opacity\nproperty float scale_0\nproperty float rot_0\n",
		);
		let half = (0.5 / SH_C0) as f32;
		for v in [[0.0, 0.0, 0.0, 0.0, half, -half, 9.0, 0.0, 1.0, 1.0], [
			1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 100.0, 1.0, 1.0,
		]] {
			for c in v {
				out.f32(c);
			}
		}
		let mesh = parse(&out.bytes, Input::Complete).unwrap();
		let colors = mesh.colors.as_ref().unwrap();
		assert_eq!(colors[0], Rgba8::new(128, 255, 0, 128));
		assert_eq!(colors[1], Rgba8::new(128, 128, 128, 255));
		assert_eq!(mesh.stats.points, 2);
	}

	#[test]
	fn double_positions_rebase_onto_the_first_vertex() {
		let header = "element vertex 3\nproperty double x\nproperty double y\nproperty double z\n";
		// A millimeter-ish step (2⁻¹⁰) that doubles hold exactly at 10⁸.
		let d = 0.000_976_562_5;
		let points = [
			DVec3::new(1e8 + d, 0.0, 5.0),
			DVec3::new(1e8 + 2.0 * d, 0.0, 5.0),
			DVec3::new(1e8 + d, d, 5.0),
		];
		let text = format!(
			"ply\nformat ascii 1.0\n{header}end_header\n100000000.0009765625 0 \
			 5\n100000000.001953125 0 5\n100000000.0009765625 0.0009765625 5\n"
		);
		let mut files = vec![text.into_bytes()];
		for big in [false, true] {
			let mut out = Out::new(big, header);
			for c in points.iter().flat_map(|p| p.to_array()) {
				out.f64(c);
			}
			files.push(out.bytes);
		}
		for bytes in files {
			let mesh = parse(&bytes, Input::Complete).unwrap();
			assert_eq!(mesh.origin, points[0]);
			let p = &mesh.positions;
			assert_eq!(p[0], Vec3::ZERO);
			assert_eq!(p[1], Vec3::new(d as f32, 0.0, 0.0));
			assert_eq!(p[2], Vec3::new(0.0, d as f32, 0.0));
			// A prefix rebases onto the same vertex.
			let prefix = parse(&bytes[..bytes.len() - 4], Input::Partial).unwrap();
			assert_eq!(prefix.origin, points[0]);
			assert_eq!(prefix.positions[..2], p[..2]);
		}
	}

	#[test]
	fn faces_before_vertices_fall_back_to_points() {
		let text = "ply\nformat ascii 1.0\nelement face 1\nproperty list uchar int \
		            vertex_indices\nelement vertex 3\nproperty float x\nproperty float y\nproperty \
		            float z\nend_header\n3 0 1 2\n0 0 0\n1 0";
		for input in [Input::Partial, Input::Complete] {
			let mesh = parse(text.as_bytes(), input).unwrap();
			assert_eq!(mesh.positions.len(), 1);
			assert_eq!(mesh.indices, [0]);
			assert_eq!(mesh.parts[0].primitive, Primitive::Points);
			assert_eq!((mesh.stats.triangles, mesh.stats.points), (0, 1));
		}
		let mesh = parse(text.as_bytes(), Input::Complete).unwrap();
		assert_eq!(mesh.stats.skipped, 2 + 1, "the two missing vertices and the face");
	}

	#[test]
	fn concave_faces_fill_only_their_inside() {
		let text = "ply\nformat ascii 1.0\nelement vertex 6\nproperty float x\nproperty float \
		            y\nproperty float z\nelement face 2\nproperty list uchar int \
		            vertex_indices\nend_header\n0 0 0\n2 0 0\n2 1 0\n1 1 0\n1 2 0\n0 2 0\n6 3 4 5 0 \
		            1 2\n3 0 1 1\n";
		let mesh = parse(text.as_bytes(), Input::Complete).unwrap();
		assert_eq!(mesh.stats.triangles, 4);
		let mut area = 0.0;
		for t in mesh.indices.as_chunks::<3>().0 {
			let [a, b, c] = t.map(|i| mesh.positions[i as usize]);
			let z = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
			assert!(z > 0.0, "wound like the polygon");
			area += z / 2.0;
			let centroid = [(a[0] + b[0] + c[0]) / 3.0, (a[1] + b[1] + c[1]) / 3.0];
			assert!(!(centroid[0] > 1.0 && centroid[1] > 1.0), "nothing in the notch");
		}
		assert!((area - 3.0).abs() < 1e-6);
		assert_eq!(mesh.stats.skipped, 1, "the degenerate face");
	}

	#[test]
	fn faces_and_edges_naming_missing_vertices() {
		let text = "ply\nformat ascii 1.0\nelement vertex 3\nproperty float x\nproperty float \
		            y\nproperty float z\nelement face 3\nproperty list uchar int \
		            vertex_index\nelement edge 2\nproperty int vertex1\nproperty int \
		            vertex2\nend_header\n0 0 0\n1 0 0\n0 1 0\n3 0 1 2\n3 0 1 7\n2 0 1\n0 2\n1 9\n";
		let mesh = parse(text.as_bytes(), Input::Complete).unwrap();
		assert_eq!(mesh.stats.triangles, 1);
		assert_eq!(mesh.stats.lines, 1);
		assert_eq!(mesh.stats.skipped, 3);
		assert_eq!(mesh.parts.len(), 2);
		assert_eq!(mesh.parts[1].primitive, Primitive::Lines);
		assert_eq!(&mesh.indices[3..], [0, 2]);
	}

	#[test]
	fn point_cloud() {
		let text = "ply\nformat ascii 1.0\nelement vertex 3\nproperty float x\nproperty float \
		            y\nproperty float z\nproperty float nx\nproperty float ny\nproperty float \
		            nz\nend_header\n0 0 0 0 0 2\n1 0 0 0 1 0\n0 1 0 1 0 0\n";
		let mesh =
			parse_any(Format::Ply, text.as_bytes(), Input::Complete, &Files::default()).unwrap();
		assert_eq!(mesh.parts, [Part {
			primitive: Primitive::Points,
			range:     0..3,
			material:  None,
			mapped:    true,
			scope:     0,
		}]);
		assert_eq!(mesh.indices, [0, 1, 2]);
		assert_eq!(mesh.normals[0], Vec3::new(0.0, 0.0, 1.0));
		assert_eq!(mesh.stats.points, 3);
	}

	#[test]
	fn header_errors() {
		assert!(matches!(parse(b"obj\n", Input::Complete), Err(Error::NotPly)));
		assert!(matches!(parse(b"plx", Input::Partial), Err(Error::NotPly)));
		assert!(matches!(parse(b"ply\nformat ascii 1.0\n", Input::Complete), Err(Error::Header(_))));
		assert!(matches!(
			parse(b"ply\nformat ebcdic 1.0\nend_header\n", Input::Complete),
			Err(Error::Header(_))
		));
		assert!(matches!(
			parse(b"ply\nformat ascii 1.0\nproperty float x\nend_header\n", Input::Complete),
			Err(Error::Header(_))
		));
		assert!(matches!(
			parse(
				b"ply\nformat ascii 1.0\nelement vertex 1\nproperty quad x\nend_header\n",
				Input::Complete
			),
			Err(Error::Header(_))
		));
		assert!(matches!(
			parse_any(
				Format::Ply,
				b"ply\nformat ascii 1.0\nelement vertex 0\nend_header\n",
				Input::Complete,
				&Files::default(),
			),
			Err(Error::Empty)
		));
	}
}
