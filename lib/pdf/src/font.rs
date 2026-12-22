//! PDF font parser, character decoder, metrics provider, and vector glyph
//! outliner (ISO 32000-1 §9.6–§9.10).
//!
//! Supports `Type1`, `MMType1`, `TrueType`, `Type0` (`CIDFontType0` and
//! `CIDFontType2`), `Type3`, bare CFF (`FontFile3` `/Type1C` and
//! `/CIDFontType0C`, wrapped in a synthetic OpenType `OTTO` SFNT container for
//! `skrifa`), OpenType (`FontFile3` `/OpenType`), embedded PostScript Type 1
//! (`FontFile`), and all 14 Standard PDF fonts.
//!
//! ## Coordinate Convention for Outlines
//!
//! [`PdfFont::glyph_outline`] always returns outlines in **1-em PDF glyph
//! coordinates (y-up, `1.0` = 1 em)**:
//! - TrueType, OpenType, and synthetic-SFNT-wrapped CFF outlines from `skrifa`
//!   are divided by `units_per_em` with y-up preserved.
//! - PostScript Type 1 outlines are transformed by the font's `/FontMatrix`
//!   (typically `0.001`).
//! - Type 3 glyphs have no vector outline returned here (`None`) and are
//!   instead rendered via [`PdfFont::type3_char_proc`] and
//!   [`PdfFont::type3_resources`] scaled by [`PdfFont::font_matrix`].

use std::sync::{Arc, LazyLock, OnceLock};

use parking_lot::RwLock;
use skrifa::{
	FontRef, GlyphId, GlyphId16, MetadataProvider,
	instance::{LocationRef, Size},
	metrics::GlyphMetrics,
	outline::{DrawSettings, OutlinePen},
	raw::{
		FontData, FontRead, TableProvider,
		ps::cff::{
			charset::Charset, dict as cff_dict, encoding::Encoding as CffEncoding, index::Index,
			v1::Cff,
		},
		tables::cmap::{Cmap, PlatformId},
	},
};
use stencil_hash::HashMap;
use stencil_math::{Affine2, Vec2};
use stencil_path::{Path, PathBuilder};

use crate::{
	agl::glyph_name_to_unicode,
	cmap::CMap,
	encoding::FontEncoding,
	error::Result,
	object::{Dict, Object},
	ops::{FallbackFamily, FallbackFont},
	type1::Type1Font,
	xref::XRef,
};

/// A single decoded character produced by [`PdfFont::decode_string`].
#[derive(Clone, Debug)]
pub struct DecodedChar {
	/// Raw character code from the content stream.
	pub code:     u32,
	/// Decoded Unicode string (may be multi-char for ligatures, or empty if
	/// unmapped).
	pub unicode:  String,
	/// Horizontal advance width in em units (`1.0` = 1 em, i.e. PDF width /
	/// 1000).
	pub width_em: f32,
	/// Resolved glyph ID in the embedded font (`0` if unmapped, Type 1, Type 3,
	/// or non-embedded).
	pub glyph_id: u16,
	/// `true` when PDF word spacing (`Tw`) applies to this character
	/// (single-byte `0x20`).
	pub is_space: bool,
}

/// Classification of the PDF font dictionary `/Subtype`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FontKind {
	Type1,
	TrueType,
	Type0,
	Type3,
}

/// Embedded font program backing vector outline extraction.
#[derive(Debug)]
enum EmbeddedFont {
	/// No embedded font program (relies on fallback font / Standard 14 metrics).
	None,
	/// TrueType, OpenType, or synthetic-SFNT-wrapped bare CFF bytes parsed by
	/// `skrifa`.
	Sfnt {
		data:            Arc<[u8]>,
		units_per_em:    f32,
		/// Whether this SFNT was synthesized around a bare CFF (`Type1C` /
		/// `CIDFontType0C`).
		is_bare_cff:     bool,
		/// Whether a bare CFF font is CID-keyed (has a ROS operator).
		cff_is_cid:      bool,
		/// Glyph name -> GID lookup built from `post` table or CFF charset.
		name_to_gid:     HashMap<Arc<str>, u16>,
		/// CFF built-in encoding: code (0..=255) -> GID (for non-CID bare CFF).
		cff_code_to_gid: Option<Box<[u16; 256]>>,
		/// CFF CID -> GID mapping (for CID-keyed bare CFF).
		cff_cid_to_gid:  HashMap<u16, u16>,
		/// Reverse GID -> Unicode char built from the SFNT Unicode cmap as a
		/// last-resort text-extraction fallback when `/ToUnicode` is absent.
		gid_to_unicode:  HashMap<u16, char>,
	},
	/// Embedded PostScript Type 1 font program (`/FontFile`).
	Type1(Arc<Type1Font>),
}

/// `/CIDToGIDMap` representation for `CIDFontType2` (and optionally
/// `CIDFontType0`).
#[derive(Debug)]
enum CidToGidMap {
	Identity,
	Table(Vec<u16>),
}

impl CidToGidMap {
	fn map(&self, cid: u32) -> u16 {
		match self {
			Self::Identity => cid.min(u32::from(u16::MAX)) as u16,
			Self::Table(tbl) => tbl.get(cid as usize).copied().unwrap_or(0),
		}
	}
}

/// Parsed width table for a PDF font.
#[derive(Debug)]
enum WidthTable {
	/// Simple font `/Widths` starting at `first_char`.
	Simple {
		first_char:    u8,
		widths:        Vec<f32>,
		missing_width: f32,
		std14:         Option<Std14Font>,
	},
	/// Type 0 / `CIDFont` `/DW` and `/W` width mappings.
	Composite {
		default_width: f32,
		singles:       HashMap<u32, f32>,
		ranges:        Vec<(u32, u32, f32)>,
	},
}

/// Identifier for the 14 Standard PDF fonts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Std14Font {
	Helvetica,
	HelveticaBold,
	HelveticaOblique,
	HelveticaBoldOblique,
	TimesRoman,
	TimesBold,
	TimesItalic,
	TimesBoldItalic,
	Courier,
	CourierBold,
	CourierOblique,
	CourierBoldOblique,
	Symbol,
	ZapfDingbats,
}

/// Predefined Adobe CID character collection ordering used as a last-resort
/// Unicode fallback when a `Type0` `CIDFont` omits `/ToUnicode` and has no SFNT
/// Unicode `cmap`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CidOrdering {
	None,
	/// `Adobe-Japan1`, `Adobe-GB1`, `Adobe-CNS1`, or `Adobe-Korea1`: CIDs
	/// `1..=95` map directly to printable ASCII `U+0020..=U+007E` (`cid + 31`).
	AdobeCjk,
}

/// Guard mode for legacy multibyte `encoding_rs` decoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LegacyDecodeMode {
	/// Pass all codespace-valid multibyte codes to the underlying decoder.
	Standard,
	/// `KSCpc-EUC-H`: only pass KS X 1001 2-byte codes (`trail >= 0xA1`) to
	/// `EUC_KR`, leaving Mac Korean extension codes (`trail < 0xA1`) unmapped
	/// instead of decoding them as unrelated Windows UHC Hangul.
	MacKoreanEuc,
}

/// Predefined horizontal CJK `/Encoding` classification (ISO 32000-1 Table
/// 118).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PredefinedCjkEncoding {
	/// Not a predefined Unicode or horizontal legacy CJK `CMap` (`Identity-H`/
	/// `V`, other `-V` vertical `CMap`s, custom `CMap` stream, or simple font).
	None,
	/// Fixed 2-byte BMP UCS-2 predefined Unicode `CMap`
	/// (`Uni{GB,CNS,JIS,KS}-UCS2-H`/`V`).
	Ucs2,
	/// UTF-16BE predefined Unicode `CMap` with surrogate-pair support
	/// (`Uni{GB,CNS,JIS,KS}-UTF16-H`/`V`).
	Utf16,
	/// UTF-32BE predefined horizontal Unicode `CMap`
	/// (`Uni{GB,CNS,JIS,KS}-UTF32-H`).
	Utf32,
	/// Variable-length legacy horizontal CJK `CMap` (`GBK-EUC-H`, `90ms-RKSJ-H`,
	/// `ETen-B5-H`, `KSCms-UHC-H`, `EUC-H`, etc.) with collection-specific
	/// Unicode overrides (e.g. JIS `0x5C` -> `¥`, CID 326 half-width blank,
	/// Mac single-byte extensions).
	Legacy {
		encoding:  &'static encoding_rs::Encoding,
		overrides: &'static [(u32, char)],
		mode:      LegacyDecodeMode,
	},
}

impl PredefinedCjkEncoding {
	/// Classifies a named Type 0 `/Encoding` and returns its matching `CMap`
	/// (populated with each named horizontal Adobe `CMap`'s exact codespace and
	/// ASCII / half-width katakana / Mac single-byte `begincidrange` entries)
	/// and Unicode decoding mode.
	fn parse(name: &str) -> (Self, CMap) {
		if name.ends_with("-V") || name == "Identity-V" {
			// Vertical CID mapping stays identity, but UCS-2/UTF-16 codes still
			// carry their Unicode value for text and fallback glyphs.
			let cjk = if name.contains("UTF16") {
				Self::Utf16
			} else if name.contains("UCS2") {
				Self::Ucs2
			} else {
				Self::None
			};
			return (cjk, CMap::identity_v());
		}
		let Some(base) = name.strip_suffix("-H") else {
			return (Self::None, CMap::identity_h());
		};

		// Predefined horizontal Unicode CMaps (UCS-2 / UTF-16 / UTF-32).
		if name.contains("UTF32") {
			let cmap = CMap::utf32_h().with_cid_ranges(unicode_cjk_cid_ranges(base));
			return (Self::Utf32, cmap);
		}
		if name.contains("UTF16") {
			let cmap = CMap::identity_h().with_cid_ranges(unicode_cjk_cid_ranges(base));
			return (Self::Utf16, cmap);
		}
		if name.contains("UCS2") {
			let cmap = CMap::identity_h().with_cid_ranges(unicode_cjk_cid_ranges(base));
			return (Self::Ucs2, cmap);
		}

		// Simplified Chinese (Adobe-GB1): GB2312 / GBK / GB18030.
		if base == "GBpc-EUC" {
			// Mac GBpc-EUC defines 0x80 and 0xFD..=0xFF as 1-byte extension codes.
			let cmap = CMap::predefined_codespace_h(&[
				(1, [0x00, 0, 0, 0], [0x80, 0, 0, 0]),
				(1, [0xfd, 0, 0, 0], [0xff, 0, 0, 0]),
				(2, [0xa1, 0xa1, 0, 0], [0xfc, 0xfe, 0, 0]),
			])
			.with_cid_ranges(&[(0x20, 0x7e, 1), (0x80, 0x80, 7712), (0xfd, 0xff, 7713)]);
			return (
				Self::Legacy {
					encoding:  encoding_rs::GBK,
					overrides: &[(0x80, 'ü'), (0xfd, '©'), (0xfe, '™'), (0xff, '…')],
					mode:      LegacyDecodeMode::Standard,
				},
				cmap,
			);
		}
		if base == "GB-EUC" {
			// Adobe GB-EUC-H two-byte codespace starts at <A1A1>, not <8140>.
			let cmap = CMap::predefined_codespace_h(&[
				(1, [0x00, 0, 0, 0], [0x80, 0, 0, 0]),
				(2, [0xa1, 0xa1, 0, 0], [0xfe, 0xfe, 0, 0]),
			])
			.with_cid_ranges(&[(0x20, 0x20, 7716), (0x21, 0x7e, 814)]);
			return (
				Self::Legacy {
					encoding:  encoding_rs::GBK,
					overrides: &[],
					mode:      LegacyDecodeMode::Standard,
				},
				cmap,
			);
		}
		if matches!(base, "GBK-EUC" | "GBKp-EUC") {
			let cid_ranges: &[(u32, u32, u32)] = match base {
				// GBK-EUC maps space (0x20) -> 7716 and !..~ (0x21..=0x7E) ->
				// 814..=907.
				"GBK-EUC" => &[(0x20, 0x20, 7716), (0x21, 0x7e, 814)],
				// GBKp-EUC maps 0x20..=0x7E -> 1..=95.
				_ => &[(0x20, 0x7e, 1)],
			};
			let cmap = CMap::predefined_codespace_h(&[
				(1, [0x00, 0, 0, 0], [0x80, 0, 0, 0]),
				(2, [0x81, 0x40, 0, 0], [0xfe, 0xfe, 0, 0]),
			])
			.with_cid_ranges(cid_ranges);
			return (
				Self::Legacy {
					encoding:  encoding_rs::GBK,
					overrides: &[],
					mode:      LegacyDecodeMode::Standard,
				},
				cmap,
			);
		}
		if base == "GBK2K" {
			let cmap = CMap::predefined_codespace_h(&[
				(1, [0x00, 0, 0, 0], [0x80, 0, 0, 0]),
				(2, [0x81, 0x40, 0, 0], [0xfe, 0xfe, 0, 0]),
				(4, [0x81, 0x30, 0x81, 0x30], [0xfe, 0x39, 0xfe, 0x39]),
			])
			.with_cid_ranges(&[(0x20, 0x7e, 1)]);
			return (
				Self::Legacy {
					encoding:  encoding_rs::GB18030,
					overrides: &[],
					mode:      LegacyDecodeMode::Standard,
				},
				cmap,
			);
		}

		// Traditional Chinese (Adobe-CNS1): Big5 / HKSCS.
		if base == "B5pc" {
			// Mac B5pc defines 0x80 and 0xFD..=0xFF as 1-byte extension codes.
			let cmap = CMap::predefined_codespace_h(&[
				(1, [0x00, 0, 0, 0], [0x80, 0, 0, 0]),
				(1, [0xfd, 0, 0, 0], [0xff, 0, 0, 0]),
				(2, [0xa1, 0x40, 0, 0], [0xfc, 0x7e, 0, 0]),
				(2, [0xa1, 0xa1, 0, 0], [0xfc, 0xfe, 0, 0]),
			])
			.with_cid_ranges(&[(0x20, 0x7e, 1), (0x80, 0x80, 61), (0xfd, 0xff, 96)]);
			return (
				Self::Legacy {
					encoding:  encoding_rs::BIG5,
					overrides: &[(0x80, '\\'), (0xfd, '©'), (0xfe, '™'), (0xff, '…')],
					mode:      LegacyDecodeMode::Standard,
				},
				cmap,
			);
		}
		if matches!(base, "HKscs-B5" | "ETen-B5" | "ETenms-B5") {
			let cid_ranges: &[(u32, u32, u32)] = match base {
				// ETen-B5 maps 0x20..=0x7E -> 13648..=13742 (half-width fixed).
				"ETen-B5" => &[(0x20, 0x7e, 13648)],
				// HKscs-B5 and ETenms-B5 map 0x20..=0x7E -> 1..=95.
				_ => &[(0x20, 0x7e, 1)],
			};
			let lead_low = if base == "HKscs-B5" { 0x87 } else { 0xa1 };
			let cmap = CMap::predefined_codespace_h(&[
				(1, [0x00, 0, 0, 0], [0x80, 0, 0, 0]),
				(2, [lead_low, 0x40, 0, 0], [0xfe, 0xfe, 0, 0]),
			])
			.with_cid_ranges(cid_ranges);
			return (
				Self::Legacy {
					encoding:  encoding_rs::BIG5,
					overrides: &[],
					mode:      LegacyDecodeMode::Standard,
				},
				cmap,
			);
		}

		// Japanese (Adobe-Japan1): Shift-JIS / RKSJ.
		if matches!(
			base,
			"83pv-RKSJ"
				| "90ms-RKSJ"
				| "90msp-RKSJ"
				| "90pv-RKSJ"
				| "78-RKSJ"
				| "78ms-RKSJ"
				| "Add-RKSJ"
				| "Ext-RKSJ"
				| "RKSJ"
		) {
			let cid_ranges: &[(u32, u32, u32)] = match base {
				// Mac 83pv-RKSJ / 90pv-RKSJ: proportional Latin + 0x80, 0xFD..=0xFF
				// extensions.
				"83pv-RKSJ" | "90pv-RKSJ" => &[
					(0x20, 0x7e, 1),
					(0x80, 0x80, 97),
					(0xa0, 0xdf, 326),
					(0xfd, 0xfd, 152),
					(0xfe, 0xfe, 228),
					(0xff, 0xff, 124),
				],
				// Proportional Shift-JIS (90msp-RKSJ).
				"90msp-RKSJ" => &[(0x20, 0x7e, 1), (0xa0, 0xdf, 326)],
				// 90ms-RKSJ and 78ms-RKSJ map 0x20..=0x7D -> 231..=324, 0x7E ->
				// 631.
				"90ms-RKSJ" | "78ms-RKSJ" => &[(0x20, 0x7d, 231), (0x7e, 0x7e, 631), (0xa0, 0xdf, 326)],
				// 78-RKSJ, Add-RKSJ, Ext-RKSJ, RKSJ map 0x20..=0x7E -> 231..=325.
				_ => &[(0x20, 0x7e, 231), (0xa0, 0xdf, 326)],
			};
			// 0xA0 -> CID 326 is Adobe-Japan1's half-width katakana blank
			// (`Katakana` CMap 0x20); WHATWG Shift-JIS rejects 0xA0 and
			// Adobe-Japan1-UCS2's legacy U+FF60 would draw `｠`.
			let overrides: &[(u32, char)] = match base {
				"83pv-RKSJ" | "90pv-RKSJ" => {
					&[(0x5c, '¥'), (0x80, '\\'), (0xa0, ' '), (0xfd, '©'), (0xfe, '™'), (0xff, '…')]
				},
				"90msp-RKSJ" | "90ms-RKSJ" | "78ms-RKSJ" => &[(0x5c, '¥'), (0xa0, ' ')],
				_ => &[(0x5c, '¥'), (0x7e, '‾'), (0xa0, ' ')],
			};
			let is_mac_pv = matches!(base, "83pv-RKSJ" | "90pv-RKSJ");
			let codespaces: &[(usize, [u8; 4], [u8; 4])] = if is_mac_pv {
				&[
					(1, [0x00, 0, 0, 0], [0x80, 0, 0, 0]),
					(1, [0xa0, 0, 0, 0], [0xdf, 0, 0, 0]),
					(1, [0xfd, 0, 0, 0], [0xff, 0, 0, 0]),
					(2, [0x81, 0x40, 0, 0], [0x9f, 0xfc, 0, 0]),
					(2, [0xe0, 0x40, 0, 0], [0xfc, 0xfc, 0, 0]),
				]
			} else {
				&[
					(1, [0x00, 0, 0, 0], [0x80, 0, 0, 0]),
					(1, [0xa0, 0, 0, 0], [0xdf, 0, 0, 0]),
					(2, [0x81, 0x40, 0, 0], [0x9f, 0xfc, 0, 0]),
					(2, [0xe0, 0x40, 0, 0], [0xfc, 0xfc, 0, 0]),
				]
			};
			let cmap = CMap::predefined_codespace_h(codespaces).with_cid_ranges(cid_ranges);
			return (
				Self::Legacy {
					encoding: encoding_rs::SHIFT_JIS,
					overrides,
					mode: LegacyDecodeMode::Standard,
				},
				cmap,
			);
		}

		// Japanese (Adobe-Japan1): EUC-JP.
		if matches!(base, "EUC" | "78-EUC") {
			let cmap = CMap::predefined_codespace_h(&[
				(1, [0x00, 0, 0, 0], [0x7f, 0, 0, 0]),
				(2, [0x8e, 0xa0, 0, 0], [0x8e, 0xdf, 0, 0]),
				(2, [0xa1, 0xa1, 0, 0], [0xfe, 0xfe, 0, 0]),
				(3, [0x8f, 0xa1, 0xa1, 0], [0x8f, 0xfe, 0xfe, 0]),
			])
			.with_cid_ranges(&[(0x20, 0x7e, 231), (0x8ea0, 0x8edf, 326)]);
			return (
				Self::Legacy {
					encoding:  encoding_rs::EUC_JP,
					// 0x8EA0 -> CID 326 is Adobe-Japan1's half-width katakana blank.
					overrides: &[(0x5c, '¥'), (0x7e, '‾'), (0x8ea0, ' ')],
					mode:      LegacyDecodeMode::Standard,
				},
				cmap,
			);
		}

		// Korean (Adobe-Korea1): EUC-KR / UHC.
		if base == "KSCpc-EUC" {
			// Mac KSCpc-EUC defines 0x00..=0x84 and 0xFE..=0xFF as 1-byte codes
			// (0x81 -> CID 96 '₩', 0x82 -> '‐', 0x83 -> '©', 0xFE -> '™', 0xFF ->
			// '⋯'). Two-byte codes with trail < 0xA1 are Mac Korean extensions
			// (not Windows UHC), guarded by `LegacyDecodeMode::MacKoreanEuc`.
			let cmap = CMap::predefined_codespace_h(&[
				(1, [0x00, 0, 0, 0], [0x84, 0, 0, 0]),
				(1, [0xfe, 0, 0, 0], [0xff, 0, 0, 0]),
				(2, [0xa1, 0x41, 0, 0], [0xfd, 0xfe, 0, 0]),
			])
			.with_cid_ranges(&[(0x20, 0x7e, 1), (0x81, 0x83, 96), (0xfe, 0xff, 99)]);
			return (
				Self::Legacy {
					encoding:  encoding_rs::EUC_KR,
					overrides: &[(0x81, '₩'), (0x82, '‐'), (0x83, '©'), (0xfe, '™'), (0xff, '⋯')],
					mode:      LegacyDecodeMode::MacKoreanEuc,
				},
				cmap,
			);
		}
		if base == "KSC-EUC" {
			// Adobe KSC-EUC-H two-byte codespace starts at <A1A1>, not <8141>.
			let cmap = CMap::predefined_codespace_h(&[
				(1, [0x00, 0, 0, 0], [0x80, 0, 0, 0]),
				(2, [0xa1, 0xa1, 0, 0], [0xfe, 0xfe, 0, 0]),
			])
			.with_cid_ranges(&[(0x20, 0x7e, 8094)]);
			return (
				Self::Legacy {
					encoding:  encoding_rs::EUC_KR,
					overrides: &[],
					mode:      LegacyDecodeMode::Standard,
				},
				cmap,
			);
		}
		if matches!(base, "KSCms-UHC" | "KSCms-UHC-HW") {
			let cid_ranges: &[(u32, u32, u32)] = match base {
				// KSCms-UHC-HW maps 0x20..=0x7E -> 8094..=8188.
				"KSCms-UHC-HW" => &[(0x20, 0x7e, 8094)],
				// KSCms-UHC maps 0x20..=0x7E -> 1..=95.
				_ => &[(0x20, 0x7e, 1)],
			};
			let cmap = CMap::predefined_codespace_h(&[
				(1, [0x00, 0, 0, 0], [0x80, 0, 0, 0]),
				(2, [0x81, 0x41, 0, 0], [0xfe, 0xfe, 0, 0]),
			])
			.with_cid_ranges(cid_ranges);
			return (
				Self::Legacy {
					encoding:  encoding_rs::EUC_KR,
					overrides: &[],
					mode:      LegacyDecodeMode::Standard,
				},
				cmap,
			);
		}

		(Self::None, CMap::identity_h())
	}

	/// Decodes a character code to Unicode using the predefined encoding rules.
	fn decode_unicode(self, code: u32, byte_len: usize) -> Option<String> {
		match self {
			Self::None => None,
			Self::Ucs2 | Self::Utf32 => char::from_u32(code).map(|ch| ch.to_string()),
			Self::Utf16 => {
				if byte_len == 4 {
					let hi = (code >> 16) & 0xffff;
					let lo = code & 0xffff;
					if (0xd800..=0xdbff).contains(&hi) && (0xdc00..=0xdfff).contains(&lo) {
						let scalar = 0x10000 + ((hi - 0xd800) << 10) + (lo - 0xdc00);
						return char::from_u32(scalar).map(|ch| ch.to_string());
					}
					return None;
				}
				char::from_u32(code).map(|ch| ch.to_string())
			},
			Self::Legacy { encoding, overrides, mode } => {
				if let Some(&(_, ch)) = overrides.iter().find(|&&(c, _)| c == code) {
					return Some(ch.to_string());
				}
				if byte_len == 1 && (0x20..=0x7e).contains(&code) {
					return char::from_u32(code).map(|ch| ch.to_string());
				}
				if mode == LegacyDecodeMode::MacKoreanEuc && byte_len == 2 && (code & 0xff) < 0xa1 {
					return None;
				}
				let mut buf = [0u8; 4];
				let len = byte_len.clamp(1, 4);
				for i in 0..len {
					buf[len - 1 - i] = (code >> (i * 8)) as u8;
				}
				let (decoded, had_errors) = encoding.decode_without_bom_handling(&buf[..len]);
				if had_errors {
					return None;
				}
				Some(decoded.into_owned())
			},
		}
	}
}

/// Returns the official Adobe ASCII and Japanese half-width katakana
/// `begincidrange` entries for predefined Unicode CJK `CMap`s
/// (`UniGB-*`, `UniCNS-*`, `UniJIS-*`, `UniKS-*`).
fn unicode_cjk_cid_ranges(base: &str) -> &'static [(u32, u32, u32)] {
	if base.starts_with("UniJIS") {
		if base.contains("-HW") {
			&[(0x20, 0x5b, 231), (0x5c, 0x5c, 8719), (0x5d, 0x7e, 292), (0xff61, 0xff9f, 327)]
		} else if base.contains("UCS2") {
			&[(0x20, 0x5b, 1), (0x5c, 0x5c, 97), (0x5d, 0x7e, 62), (0xff61, 0xff9f, 327)]
		} else {
			// UniJIS-UTF16, UniJIS2004-UTF16, UniJIS-UTF32.
			&[
				(0x20, 0x5b, 1),
				(0x5c, 0x5c, 97),
				(0x5d, 0x7b, 62),
				(0x7c, 0x7c, 99),
				(0x7d, 0x7d, 94),
				(0x7e, 0x7e, 100),
				(0xff61, 0xff9f, 327),
			]
		}
	} else if base.starts_with("UniGB") || base.starts_with("UniCNS") || base.starts_with("UniKS") {
		&[(0x20, 0x7e, 1)]
	} else {
		&[]
	}
}

/// Cached per-byte decode entry (`0..=255`) for a simple PDF font.
#[derive(Clone, Debug)]
struct SimpleGlyphCache {
	glyph_id: u16,
	unicode:  Arc<str>,
	width_em: f32,
}

/// A parsed PDF font ready for string decoding, metric lookup, and cached
/// vector outlining.
#[derive(Debug)]
pub struct PdfFont {
	name:                  String,
	kind:                  FontKind,
	fallback:              FallbackFont,
	is_symbolic:           bool,
	has_explicit_encoding: bool,
	encoding:              FontEncoding,
	cmap:                  Option<CMap>,
	to_unicode:            Option<CMap>,
	predefined_cjk:        PredefinedCjkEncoding,
	cid_ordering:          CidOrdering,
	cid_to_gid:            CidToGidMap,
	widths:                WidthTable,
	font_matrix:           Affine2,
	ascent:                f32,
	descent:               f32,
	embedded:              EmbeddedFont,
	type3_char_procs:      HashMap<Arc<str>, Box<[u8]>>,
	type3_resources:       Option<Dict>,
	simple_cache:          OnceLock<Box<[SimpleGlyphCache; 256]>>,
	outline_cache:         RwLock<HashMap<(u32, u16), Option<Path>>>,
}

impl PdfFont {
	/// Parses a PDF font dictionary (resolving `/FontDescriptor`,
	/// `/DescendantFonts`, `/Encoding`, `/ToUnicode`, `/CharProcs`, and embedded
	/// font streams via `xref`).
	pub fn parse(dict: &Dict, xref: &XRef) -> Result<Arc<Self>> {
		let subtype = dict.get_name("Subtype").unwrap_or("Type1");
		let kind = match subtype {
			"TrueType" => FontKind::TrueType,
			"Type0" => FontKind::Type0,
			"Type3" => FontKind::Type3,
			_ => FontKind::Type1,
		};

		let base_font = dict
			.get("BaseFont")
			.and_then(|o| xref.resolve(o).ok())
			.and_then(|o| o.as_name().map(str::to_owned))
			.or_else(|| {
				dict
					.get("Name")
					.and_then(|o| xref.resolve(o).ok())
					.and_then(|o| o.as_name().map(str::to_owned))
			})
			.unwrap_or_default();

		// Parse optional /ToUnicode CMap stream.
		let to_unicode = dict.get("ToUnicode").and_then(|obj| {
			let obj_ref = obj.as_ref();
			let resolved = xref.resolve(obj).ok()?;
			let stream = resolved.as_stream()?;
			let bytes = xref.resolve_stream_bytes(stream, obj_ref).ok()?;
			Some(CMap::parse(&bytes))
		});

		// For Type 0 fonts, resolve the descendant CIDFont dictionary.
		let descendant_dict = if kind == FontKind::Type0 {
			dict
				.get("DescendantFonts")
				.and_then(|o| xref.resolve_array(o).ok().flatten())
				.and_then(|arr| arr.into_iter().next())
				.and_then(|first| xref.resolve_dict(&first).ok().flatten())
		} else {
			None
		};

		// Resolve /FontDescriptor from descendant CIDFont (for Type0) or the font
		// dict itself.
		let descriptor = descendant_dict
			.as_ref()
			.and_then(|d| d.get("FontDescriptor"))
			.or_else(|| dict.get("FontDescriptor"))
			.and_then(|o| xref.resolve_dict(o).ok().flatten());

		let flags = descriptor
			.as_ref()
			.and_then(|d| d.get_i64("Flags"))
			.unwrap_or(0) as u32;
		let italic_angle = descriptor
			.as_ref()
			.and_then(|d| d.get_f32("ItalicAngle"))
			.unwrap_or(0.0);
		let font_weight = descriptor
			.as_ref()
			.and_then(|d| d.get_f32("FontWeight"))
			.unwrap_or(400.0);

		let std14 = match_std14(&base_font);
		let is_symbolic =
			(flags & 4 != 0) || matches!(std14, Some(Std14Font::Symbol | Std14Font::ZapfDingbats));

		let fallback = classify_fallback(&base_font, flags, italic_angle, font_weight);

		// Parse /Encoding (simple fonts vs Type0 CMap).
		let mut cmap = None;
		let mut predefined_cjk = PredefinedCjkEncoding::None;
		let mut has_explicit_encoding = false;
		let encoding = if kind == FontKind::Type0 {
			if let Some(enc_obj) = dict.get("Encoding") {
				let obj_ref = enc_obj.as_ref();
				if let Ok(resolved) = xref.resolve(enc_obj) {
					if let Some(name) = resolved.as_name() {
						let (cjk, parsed_cmap) = PredefinedCjkEncoding::parse(name);
						predefined_cjk = cjk;
						cmap = Some(parsed_cmap);
					} else if let Some(stream) = resolved.as_stream()
						&& let Ok(bytes) = xref.resolve_stream_bytes(stream, obj_ref)
					{
						cmap = Some(CMap::parse(&bytes));
					}
				}
			}
			if cmap.is_none() {
				cmap = Some(CMap::identity_h());
			}
			FontEncoding::Standard
		} else if let Some(enc_obj) = dict.get("Encoding") {
			has_explicit_encoding = true;
			FontEncoding::from_obj(enc_obj, xref)
		} else {
			match std14 {
				Some(Std14Font::Symbol) => FontEncoding::Symbol,
				Some(Std14Font::ZapfDingbats) => FontEncoding::ZapfDingbats,
				_ if kind == FontKind::TrueType && !is_symbolic => FontEncoding::WinAnsi,
				_ => FontEncoding::Standard,
			}
		};

		// Parse /CIDSystemInfo ordering for Adobe CJK CID-to-Unicode fallback.
		let cid_ordering = descendant_dict
			.as_ref()
			.and_then(|d| d.get("CIDSystemInfo"))
			.and_then(|o| xref.resolve_dict(o).ok().flatten())
			.map_or(CidOrdering::None, |info| {
				let registry = info
					.get("Registry")
					.and_then(|o| xref.resolve(o).ok())
					.and_then(|o| {
						o.as_bytes()
							.map(|b| String::from_utf8_lossy(b).into_owned())
					})
					.unwrap_or_default();
				let ordering = info
					.get("Ordering")
					.and_then(|o| xref.resolve(o).ok())
					.and_then(|o| {
						o.as_bytes()
							.map(|b| String::from_utf8_lossy(b).into_owned())
					})
					.unwrap_or_default();
				if registry.eq_ignore_ascii_case("Adobe")
					&& matches!(ordering.as_str(), "Japan1" | "GB1" | "CNS1" | "Korea1")
				{
					CidOrdering::AdobeCjk
				} else {
					CidOrdering::None
				}
			});

		// Parse /CIDToGIDMap for Type 0 descendant CIDFonts.
		let cid_to_gid = descendant_dict
			.as_ref()
			.and_then(|d| d.get("CIDToGIDMap"))
			.and_then(|obj| {
				let obj_ref = obj.as_ref();
				let resolved = xref.resolve(obj).ok()?;
				if resolved.as_name() == Some("Identity") {
					return Some(CidToGidMap::Identity);
				}
				let stream = resolved.as_stream()?;
				let bytes = xref.resolve_stream_bytes(stream, obj_ref).ok()?;
				let table: Vec<u16> = bytes
					.as_chunks::<2>()
					.0
					.iter()
					.map(|c| u16::from_be_bytes([c[0], c[1]]))
					.collect();
				Some(CidToGidMap::Table(table))
			})
			.unwrap_or(CidToGidMap::Identity);

		// Parse embedded font stream (/FontFile, /FontFile2, /FontFile3).
		let embedded = if let Some(desc) = descriptor.as_ref() {
			load_embedded_font(desc, xref)
		} else {
			EmbeddedFont::None
		};

		// Parse /FontMatrix (Type 3 uses its own matrix; Type 1 uses embedded
		// matrix if present).
		let default_matrix = Affine2::from_cols_array(&[0.001, 0.0, 0.0, 0.001, 0.0, 0.0]);
		let font_matrix = if kind == FontKind::Type3 {
			dict
				.get("FontMatrix")
				.and_then(|o| xref.resolve(o).ok())
				.and_then(|o| crate::object::object_to_matrix(&o))
				.unwrap_or(default_matrix)
		} else if let EmbeddedFont::Type1(ref t1) = embedded {
			t1.font_matrix()
		} else {
			default_matrix
		};

		// Parse width tables.
		let missing_width = descriptor
			.as_ref()
			.and_then(|d| d.get_f32("MissingWidth"))
			.unwrap_or(0.0);

		let widths = if kind == FontKind::Type0 {
			parse_cid_widths(descendant_dict.as_ref(), xref)
		} else {
			let first_char = dict
				.get("FirstChar")
				.and_then(|o| xref.resolve(o).ok())
				.and_then(|o| o.as_i64())
				.unwrap_or(0)
				.clamp(0, 255) as u8;
			let w_vec = dict
				.get("Widths")
				.and_then(|o| xref.resolve_array(o).ok().flatten())
				.map_or_default(|arr| {
					arr.iter()
						.map(|o| {
							xref
								.resolve(o)
								.ok()
								.and_then(|r| r.as_f32())
								.unwrap_or(missing_width)
						})
						.collect()
				});
			WidthTable::Simple { first_char, widths: w_vec, missing_width, std14 }
		};

		// Compute ascent & descent in em units.
		let (ascent, descent) = compute_vertical_metrics(descriptor.as_ref(), &embedded, std14);

		// Parse Type 3 /CharProcs and /Resources.
		let mut type3_char_procs = HashMap::default();
		let mut type3_resources = None;
		if kind == FontKind::Type3 {
			if let Some(cp_obj) = dict.get("CharProcs")
				&& let Ok(Some(cp_dict)) = xref.resolve_dict(cp_obj)
			{
				for (glyph_name, proc_obj) in cp_dict.iter() {
					let obj_ref = proc_obj.as_ref();
					if let Ok(resolved) = xref.resolve(proc_obj)
						&& let Some(stream) = resolved.as_stream()
					{
						// Decrypt and decode once here; the interpreter runs these
						// bytes as-is, so they must not be filtered again.
						let decoded = xref
							.resolve_stream_bytes(stream, obj_ref)
							.unwrap_or_else(|_| stream.raw_bytes().to_vec());
						type3_char_procs.insert(Arc::from(glyph_name), decoded.into_boxed_slice());
					}
				}
			}
			if let Some(res_obj) = dict.get("Resources") {
				type3_resources = xref.resolve_dict(res_obj).ok().flatten();
			}
		}

		Ok(Arc::new(Self {
			name: base_font,
			kind,
			fallback,
			is_symbolic,
			has_explicit_encoding,
			encoding,
			cmap,
			to_unicode,
			predefined_cjk,
			cid_ordering,
			cid_to_gid,
			widths,
			font_matrix,
			ascent,
			descent,
			embedded,
			type3_char_procs,
			type3_resources,
			simple_cache: OnceLock::new(),
			outline_cache: RwLock::new(HashMap::default()),
		}))
	}

	/// Returns the font's `/BaseFont` (or `/Name`) string.
	pub fn name(&self) -> &str {
		&self.name
	}

	/// Returns the classified fallback family/style used when no embedded
	/// outline is available.
	pub const fn fallback(&self) -> FallbackFont {
		self.fallback
	}

	/// Returns `true` if this font uses vertical writing mode (`/WMode 1`).
	pub fn is_vertical(&self) -> bool {
		self.cmap.as_ref().is_some_and(CMap::is_vertical)
	}

	/// Returns `true` if this is a PDF Type 3 font whose glyphs are drawn via
	/// content-stream procedures.
	pub fn is_type3(&self) -> bool {
		self.kind == FontKind::Type3
	}

	/// Returns the font matrix mapping glyph space to 1-em text space (typically
	/// `0.001` scale).
	pub const fn font_matrix(&self) -> Affine2 {
		self.font_matrix
	}

	/// Returns the font's typographic ascent in em units (positive, typically
	/// `~0.75..0.90`).
	pub const fn ascent(&self) -> f32 {
		self.ascent
	}

	/// Returns the font's typographic descent in em units (negative, typically
	/// `~-0.25`).
	pub const fn descent(&self) -> f32 {
		self.descent
	}

	/// Decodes a raw PDF content-stream string into positioned character codes,
	/// Unicode text, em-space advance widths, and resolved embedded glyph IDs.
	pub fn decode_string(&self, bytes: &[u8]) -> Vec<DecodedChar> {
		if self.kind == FontKind::Type0 {
			self.decode_type0_string(bytes)
		} else {
			self.decode_simple_string(bytes)
		}
	}

	/// Extracts (and caches) the vector outline for `(code, glyph_id)` in **1-em
	/// PDF glyph space (y-up, `1.0` = 1 em)**.
	///
	/// Returns `None` for non-embedded fonts, Type 3 fonts, or empty/whitespace
	/// glyphs.
	pub fn glyph_outline(&self, code: u32, glyph_id: u16) -> Option<Path> {
		if matches!(self.embedded, EmbeddedFont::None) || self.kind == FontKind::Type3 {
			return None;
		}
		if let Some(cached) = self.outline_cache.read().get(&(code, glyph_id)) {
			return cached.clone();
		}
		let outline = self.extract_outline_uncached(code, glyph_id);
		self
			.outline_cache
			.write()
			.insert((code, glyph_id), outline.clone());
		outline
	}

	/// Returns the decrypted, filter-decoded content stream bytes of the
	/// character procedure for `code` in a Type 3 font.
	pub fn type3_char_proc(&self, code: u32) -> Option<&[u8]> {
		if self.kind != FontKind::Type3 || code > 255 {
			return None;
		}
		let name = self.encoding.glyph_name(code as u8)?;
		self.type3_char_procs.get(name).map(AsRef::as_ref)
	}

	/// Returns the optional `/Resources` dictionary attached to a Type 3 font.
	pub const fn type3_resources(&self) -> Option<&Dict> {
		self.type3_resources.as_ref()
	}

	/// Decodes a string for simple fonts (`Type1`, `TrueType`, `Type3`).
	fn decode_simple_string(&self, bytes: &[u8]) -> Vec<DecodedChar> {
		let cache = self.simple_cache.get_or_init(|| self.build_simple_cache());
		let mut out = Vec::with_capacity(bytes.len());
		for &b in bytes {
			let entry = &cache[usize::from(b)];
			out.push(DecodedChar {
				code:     u32::from(b),
				unicode:  entry.unicode.to_string(),
				width_em: entry.width_em,
				glyph_id: entry.glyph_id,
				is_space: b == 0x20,
			});
		}
		out
	}

	/// Lazily computes the 256-entry simple-font decode table using a single
	/// `FontRef::new` parse.
	fn build_simple_cache(&self) -> Box<[SimpleGlyphCache; 256]> {
		let sfnt_lookup = match &self.embedded {
			EmbeddedFont::Sfnt { data, units_per_em, is_bare_cff: false, .. } => {
				SfntLookup::new(data, *units_per_em)
			},
			_ => None,
		};

		let mut entries = Vec::with_capacity(256);
		for code in 0..=255u8 {
			let glyph_name = self.simple_glyph_name(code);
			let glyph_id = self.resolve_simple_gid(code, glyph_name, sfnt_lookup.as_ref());
			let unicode: Arc<str> = Arc::from(self.simple_to_unicode(code, glyph_name, glyph_id));
			let width_em = self.simple_width_em(code, glyph_name, glyph_id, sfnt_lookup.as_ref());
			entries.push(SimpleGlyphCache { glyph_id, unicode, width_em });
		}
		entries
			.into_boxed_slice()
			.try_into()
			.expect("simple font cache always has 256 entries")
	}

	/// Decodes a string for composite `Type0` fonts.
	fn decode_type0_string(&self, bytes: &[u8]) -> Vec<DecodedChar> {
		let codes = if let Some(cmap) = &self.cmap {
			cmap.decode_codes_checked(bytes)
		} else {
			bytes
				.iter()
				.map(|&b| crate::cmap::DecodedCode { code: u32::from(b), len: 1, valid: true })
				.collect()
		};

		let is_utf16 = self.predefined_cjk == PredefinedCjkEncoding::Utf16;
		let mut out = Vec::with_capacity(codes.len());
		let mut i = 0;
		while i < codes.len() {
			let entry = codes[i];
			i += 1;
			if !entry.valid {
				// ISO 32000-1 §9.7.6.3 recovery consumed an out-of-codespace or
				// truncated byte sequence: do not manufacture text or index `/W`
				// with the partial code.
				out.push(DecodedChar {
					code:     entry.code,
					unicode:  String::new(),
					width_em: self.cid_width_em(None, 0),
					glyph_id: 0,
					is_space: false,
				});
				continue;
			}

			let mut code = entry.code;
			let mut byte_len = entry.len;
			// Combine UTF-16BE surrogate pairs into their packed 4-byte code so
			// `/ToUnicode` lookups see the original 4-byte code while
			// `PredefinedCjkEncoding::Utf16` derives the supplementary scalar.
			if is_utf16
				&& byte_len == 2
				&& (0xd800..=0xdbff).contains(&code)
				&& let Some(&next) = codes.get(i)
				&& next.valid
				&& next.len == 2
				&& (0xdc00..=0xdfff).contains(&next.code)
			{
				code = (code << 16) | next.code;
				byte_len = 4;
				i += 1;
			}

			let mapped_cid = if self.predefined_cjk == PredefinedCjkEncoding::None {
				Some(
					self
						.cmap
						.as_ref()
						.and_then(|c| c.lookup_cid(code))
						.unwrap_or(code),
				)
			} else {
				self.cmap.as_ref().and_then(|c| c.lookup_cid(code))
			};
			let glyph_id = mapped_cid.map_or(0, |cid| self.resolve_cid_gid(cid));
			let unicode = self.type0_to_unicode(code, byte_len, mapped_cid.unwrap_or(0), glyph_id);
			let width_em = self.cid_width_em(mapped_cid, glyph_id);
			out.push(DecodedChar {
				code,
				unicode,
				width_em,
				glyph_id,
				is_space: code == 0x20 && byte_len == 1,
			});
		}
		out
	}

	/// Resolves the PostScript glyph name for a simple-font byte `code`.
	fn simple_glyph_name(&self, code: u8) -> Option<&str> {
		if self.has_explicit_encoding
			&& let Some(name) = self.encoding.glyph_name(code)
		{
			return Some(name);
		}
		if let EmbeddedFont::Type1(ref t1) = self.embedded
			&& let Some(name) = t1.glyph_name_for_code(code)
		{
			return Some(name);
		}
		self.encoding.glyph_name(code)
	}

	/// Maps a simple-font byte `code` to Unicode.
	fn simple_to_unicode(&self, code: u8, glyph_name: Option<&str>, glyph_id: u16) -> String {
		if let Some(ref tu) = self.to_unicode
			&& let Some(s) = tu.lookup_unicode(u32::from(code))
		{
			return s.to_owned();
		}
		if self.has_explicit_encoding
			&& let Some(s) = self.encoding.to_unicode(code)
		{
			return s;
		}
		if let Some(name) = glyph_name
			&& let Some(s) = glyph_name_to_unicode(name)
		{
			return s;
		}
		if !self.has_explicit_encoding
			&& let Some(s) = self.encoding.to_unicode(code)
		{
			return s;
		}
		if let EmbeddedFont::Sfnt { ref gid_to_unicode, .. } = self.embedded
			&& glyph_id != 0
			&& let Some(&ch) = gid_to_unicode.get(&glyph_id)
		{
			return ch.to_string();
		}
		if (0x20..=0x7e).contains(&code) {
			(code as char).to_string()
		} else {
			String::new()
		}
	}

	/// Maps a composite `Type0` character code to Unicode.
	fn type0_to_unicode(&self, code: u32, byte_len: usize, cid: u32, glyph_id: u16) -> String {
		if let Some(tu) = &self.to_unicode
			&& let Some(s) = tu.lookup_unicode(code)
		{
			return s.to_owned();
		}
		if let Some(s) = self.predefined_cjk.decode_unicode(code, byte_len) {
			return s;
		}
		if let EmbeddedFont::Sfnt { gid_to_unicode, .. } = &self.embedded
			&& glyph_id != 0
			&& let Some(&ch) = gid_to_unicode.get(&glyph_id)
		{
			return ch.to_string();
		}
		if self.cid_ordering == CidOrdering::AdobeCjk
			&& (1..=95).contains(&cid)
			&& let Some(ch) = char::from_u32(cid + 31)
		{
			return ch.to_string();
		}
		String::new()
	}

	/// Resolves a simple-font byte `code` to a glyph ID in an embedded SFNT/CFF
	/// font per ISO 32000-1 §9.6.6.4.
	fn resolve_simple_gid(
		&self,
		code: u8,
		glyph_name: Option<&str>,
		sfnt: Option<&SfntLookup<'_>>,
	) -> u16 {
		let EmbeddedFont::Sfnt { is_bare_cff, ref name_to_gid, ref cff_code_to_gid, .. } =
			self.embedded
		else {
			return 0;
		};

		// Bare CFF (Type1C): prefer glyph name lookup (respecting PDF /Encoding &
		// /Differences), then built-in CFF encoding.
		if is_bare_cff {
			if self.has_explicit_encoding
				&& let Some(name) = glyph_name
				&& let Some(&gid) = name_to_gid.get(name)
			{
				return gid;
			}
			if let Some(table) = cff_code_to_gid {
				let gid = table[code as usize];
				if gid != 0 {
					return gid;
				}
			}
			if let Some(name) = glyph_name
				&& let Some(&gid) = name_to_gid.get(name)
			{
				return gid;
			}
			return 0;
		}

		// TrueType / OpenType SFNT: follow ISO 32000-1 §9.6.6.4 cmap resolution
		// order.
		let Some(sfnt) = sfnt else {
			return 0;
		};

		// Symbolic TrueType fonts without a Unicode cmap (including subset fonts
		// that attach `/Encoding /Differences` for text extraction while storing
		// glyphs in `(3,0)` Windows Symbol / `(1,0)` raw-code cmaps) map raw byte
		// codes directly per ISO 32000-1 §9.6.6.4.
		if self.is_symbolic && !sfnt.has_unicode_cmap {
			if sfnt.has_symbol_cmap
				&& let Some(gid) = sfnt.lookup_symbol_cmap(code)
			{
				return gid;
			}
			if !self.has_explicit_encoding
				&& sfnt.has_mac_roman_cmap
				&& let Some(gid) = sfnt.lookup_mac_roman_cmap(code)
			{
				return gid;
			}
		}

		// Non-symbolic (or explicit `/Encoding` with Unicode/post tables):
		// 1) `glyph_name` -> AGL Unicode -> Unicode cmap `(3,1)` / `(3,10)` /
		//    `(0,*)`
		// 2) `glyph_name` -> `post` table glyph name
		// 3) `glyph_name` -> MacRoman code -> `(1,0)` cmap (only when nonsymbolic
		//    and no `(3,0)` symbol cmap is present, so a symbol `(1,0)` table is
		//    never mis-indexed by MacRoman ASCII codes).
		if let Some(name) = glyph_name {
			if sfnt.has_unicode_cmap
				&& let Some(uni) = glyph_name_to_unicode(name)
				&& let Some(ch) = uni.chars().next()
			{
				if let Some(gid) = sfnt.lookup_unicode_cmap(ch) {
					return gid;
				}
				// Common PDF quirk: nbspace (U+00A0) maps to space (U+0020) when
				// missing.
				if ch == '\u{00A0}'
					&& let Some(gid) = sfnt.lookup_unicode_cmap(' ')
				{
					return gid;
				}
			}
			if let Some(&gid) = name_to_gid.get(name) {
				return gid;
			}
			if !self.is_symbolic
				&& !sfnt.has_symbol_cmap
				&& sfnt.has_mac_roman_cmap
				&& let Some(mac_code) = glyph_name_to_mac_roman(name)
				&& let Some(gid) = sfnt.lookup_mac_roman_cmap(mac_code)
			{
				return gid;
			}
		}

		// Fallbacks for symbolic/subset TrueType fonts with missing `/Flags` or
		// `/Encoding`.
		if sfnt.has_symbol_cmap
			&& let Some(gid) = sfnt.lookup_symbol_cmap(code)
		{
			return gid;
		}
		if sfnt.has_mac_roman_cmap
			&& let Some(gid) = sfnt.lookup_mac_roman_cmap(code)
		{
			return gid;
		}
		if sfnt.has_unicode_cmap
			&& let Some(ref tu) = self.to_unicode
			&& let Some(s) = tu.lookup_unicode(u32::from(code))
			&& let Some(ch) = s.chars().next()
			&& let Some(gid) = sfnt.lookup_unicode_cmap(ch)
		{
			return gid;
		}
		if let Some(gid) = sfnt.font.charmap().map(u32::from(code)) {
			let id = gid.to_u32();
			if u16::try_from(id).is_ok() {
				return id as u16;
			}
		}
		0
	}

	/// Resolves a CID to a glyph ID for Type 0 composite fonts.
	fn resolve_cid_gid(&self, cid: u32) -> u16 {
		match (&self.cid_to_gid, &self.embedded) {
			(CidToGidMap::Table(_), _) => self.cid_to_gid.map(cid),
			(CidToGidMap::Identity, EmbeddedFont::Sfnt { cff_is_cid: true, cff_cid_to_gid, .. }) => {
				if u16::try_from(cid).is_ok()
					&& let Some(&gid) = cff_cid_to_gid.get(&(cid as u16))
				{
					return gid;
				}
				cid.min(u32::from(u16::MAX)) as u16
			},
			_ => self.cid_to_gid.map(cid),
		}
	}

	/// Computes horizontal advance width in em units for a simple-font
	/// character.
	fn simple_width_em(
		&self,
		code: u8,
		glyph_name: Option<&str>,
		glyph_id: u16,
		sfnt: Option<&SfntLookup<'_>>,
	) -> f32 {
		let WidthTable::Simple { first_char, ref widths, missing_width, std14 } = self.widths else {
			return 0.5;
		};

		let raw_w = if code >= first_char && usize::from(code - first_char) < widths.len() {
			Some(widths[usize::from(code - first_char)])
		} else if let Some(s14) = std14 {
			Some(std14_glyph_width(s14, glyph_name, code))
		} else if let Some(hmtx_em) = sfnt.and_then(|s| s.advance_em(glyph_id)) {
			return hmtx_em;
		} else if missing_width > 0.0 {
			Some(missing_width)
		} else {
			None
		};

		let Some(w) = raw_w else {
			return if self.fallback.family == FallbackFamily::Mono {
				0.6
			} else {
				0.5
			};
		};

		if self.kind == FontKind::Type3 {
			self.font_matrix.transform_vector2(Vec2::new(w, 0.0)).x
		} else {
			w / 1000.0
		}
	}

	/// Computes horizontal advance width in em units for a composite `CIDFont`
	/// character. When `cid` is `None` (an unmapped multibyte code or recovered
	/// invalid byte sequence), uses `/DW` directly instead of indexing `/W`
	/// with a raw codepoint.
	fn cid_width_em(&self, cid: Option<u32>, glyph_id: u16) -> f32 {
		let WidthTable::Composite { default_width, singles, ranges } = &self.widths else {
			return 1.0;
		};
		if let Some(cid) = cid {
			if let Some(&w) = singles.get(&cid) {
				return w / 1000.0;
			}
			for &(lo, hi, w) in ranges {
				if cid >= lo && cid <= hi {
					return w / 1000.0;
				}
			}
		}
		if cid.is_none() || *default_width > 0.0 {
			return default_width / 1000.0;
		}
		self.embedded_advance_em(glyph_id).unwrap_or(1.0)
	}

	/// Reads the unscaled advance width from an embedded SFNT font (ignoring
	/// synthetic CFF `hmtx`).
	fn embedded_advance_em(&self, glyph_id: u16) -> Option<f32> {
		let EmbeddedFont::Sfnt { ref data, units_per_em, is_bare_cff: false, .. } = self.embedded
		else {
			return None;
		};
		if glyph_id == 0 || units_per_em <= 0.0 {
			return None;
		}
		let font = FontRef::new(data).ok()?;
		let metrics = font.glyph_metrics(Size::unscaled(), LocationRef::default());
		let adv = metrics.advance_width(GlyphId::from(glyph_id))?;
		Some(adv / units_per_em)
	}

	/// Extracts an uncached glyph outline in **1-em PDF glyph space (y-up, `1.0`
	/// = 1 em)**.
	fn extract_outline_uncached(&self, code: u32, glyph_id: u16) -> Option<Path> {
		match &self.embedded {
			EmbeddedFont::None => None,
			EmbeddedFont::Sfnt { data, units_per_em, .. } => {
				if glyph_id == 0 || *units_per_em <= 0.0 {
					return None;
				}
				let font = FontRef::new(data).ok()?;
				let outline = font.outline_glyphs().get(GlyphId::from(glyph_id))?;
				let inv_upem = 1.0 / *units_per_em;
				let mut pen = EmOutlinePen { builder: PathBuilder::default(), scale: inv_upem };
				outline
					.draw(DrawSettings::unhinted(Size::unscaled(), LocationRef::default()), &mut pen)
					.ok()?;
				pen.builder.finish()
			},
			EmbeddedFont::Type1(t1) => {
				let raw = if code <= 255 {
					let b = code as u8;
					self
						.simple_glyph_name(b)
						.and_then(|name| t1.glyph_outline(name))
						.or_else(|| t1.glyph_outline_by_code(b))
				} else {
					None
				}?;
				let fm = t1.font_matrix();
				raw.transformed(&fm)
			},
		}
	}
}

/// Pre-parsed SFNT `cmap` and `hmtx` lookup context used once per font when
/// populating the 256-entry simple-font cache.
struct SfntLookup<'a> {
	font:               FontRef<'a>,
	cmap:               Option<Cmap<'a>>,
	has_unicode_cmap:   bool,
	has_symbol_cmap:    bool,
	has_mac_roman_cmap: bool,
	metrics:            GlyphMetrics<'a>,
	units_per_em:       f32,
}

impl<'a> SfntLookup<'a> {
	fn new(data: &'a [u8], units_per_em: f32) -> Option<Self> {
		let font = FontRef::new(data).ok()?;
		let cmap = font.cmap().ok();
		let mut has_unicode_cmap = false;
		let mut has_symbol_cmap = false;
		let mut has_mac_roman_cmap = false;
		if let Some(ref c) = cmap {
			for rec in c.encoding_records() {
				let pid = rec.platform_id();
				let eid = rec.encoding_id();
				if (pid == PlatformId::Windows && (eid == 1 || eid == 10)) || pid == PlatformId::Unicode
				{
					has_unicode_cmap = true;
				} else if pid == PlatformId::Windows && eid == 0 {
					has_symbol_cmap = true;
				} else if pid == PlatformId::Macintosh && eid == 0 {
					has_mac_roman_cmap = true;
				}
			}
		}
		let metrics = font.glyph_metrics(Size::unscaled(), LocationRef::default());
		Some(Self {
			font,
			cmap,
			has_unicode_cmap,
			has_symbol_cmap,
			has_mac_roman_cmap,
			metrics,
			units_per_em,
		})
	}

	fn lookup_unicode_cmap(&self, ch: char) -> Option<u16> {
		let cmap = self.cmap.as_ref()?;
		for rec in cmap.encoding_records() {
			let is_unicode = (rec.platform_id() == PlatformId::Windows
				&& (rec.encoding_id() == 1 || rec.encoding_id() == 10))
				|| rec.platform_id() == PlatformId::Unicode;
			if is_unicode
				&& let Ok(sub) = rec.subtable(cmap.offset_data())
				&& let Some(gid) = sub.map_codepoint(ch)
			{
				let id = gid.to_u32();
				if id != 0 && u16::try_from(id).is_ok() {
					return Some(id as u16);
				}
			}
		}
		None
	}

	fn lookup_symbol_cmap(&self, code: u8) -> Option<u16> {
		let cmap = self.cmap.as_ref()?;
		for rec in cmap.encoding_records() {
			if rec.platform_id() == PlatformId::Windows
				&& rec.encoding_id() == 0
				&& let Ok(sub) = rec.subtable(cmap.offset_data())
			{
				// ISO 32000-1 §9.6.6.4: try 0xF000|c, 0x0000|c, 0xF100|c,
				// 0xF200|c.
				for prefix in [0xf000u32, 0x0000u32, 0xf100u32, 0xf200u32] {
					if let Some(gid) = sub.map_codepoint(prefix | u32::from(code)) {
						let id = gid.to_u32();
						if id != 0 && u16::try_from(id).is_ok() {
							return Some(id as u16);
						}
					}
				}
			}
		}
		None
	}

	fn lookup_mac_roman_cmap(&self, mac_code: u8) -> Option<u16> {
		let cmap = self.cmap.as_ref()?;
		for rec in cmap.encoding_records() {
			if rec.platform_id() == PlatformId::Macintosh
				&& rec.encoding_id() == 0
				&& let Ok(sub) = rec.subtable(cmap.offset_data())
				&& let Some(gid) = sub.map_codepoint(u32::from(mac_code))
			{
				let id = gid.to_u32();
				if id != 0 && u16::try_from(id).is_ok() {
					return Some(id as u16);
				}
			}
		}
		None
	}

	fn advance_em(&self, glyph_id: u16) -> Option<f32> {
		if glyph_id == 0 || self.units_per_em <= 0.0 {
			return None;
		}
		let adv = self.metrics.advance_width(GlyphId::from(glyph_id))?;
		Some(adv / self.units_per_em)
	}
}

/// `skrifa::outline::OutlinePen` adapter scaling unscaled font units into 1-em
/// PDF y-up space.
struct EmOutlinePen {
	builder: PathBuilder,
	scale:   f32,
}

impl OutlinePen for EmOutlinePen {
	fn move_to(&mut self, x: f32, y: f32) {
		self
			.builder
			.move_to(Vec2::new(x * self.scale, y * self.scale));
	}

	fn line_to(&mut self, x: f32, y: f32) {
		self
			.builder
			.line_to(Vec2::new(x * self.scale, y * self.scale));
	}

	fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
		self.builder.quad_to(
			Vec2::new(cx * self.scale, cy * self.scale),
			Vec2::new(x * self.scale, y * self.scale),
		);
	}

	fn curve_to(&mut self, ax: f32, ay: f32, bx: f32, by: f32, x: f32, y: f32) {
		self.builder.cubic_to(
			Vec2::new(ax * self.scale, ay * self.scale),
			Vec2::new(bx * self.scale, by * self.scale),
			Vec2::new(x * self.scale, y * self.scale),
		);
	}

	fn close(&mut self) {
		self.builder.close();
	}
}

/// Loads an embedded font program from `/FontDescriptor`'s `/FontFile`,
/// `/FontFile2`, or `/FontFile3`.
fn load_embedded_font(descriptor: &Dict, xref: &XRef) -> EmbeddedFont {
	// 1. TrueType (/FontFile2).
	if let Some(obj) = descriptor.get("FontFile2")
		&& let Some(bytes) = resolve_stream_obj(obj, xref)
		&& let Some(sfnt) = build_sfnt_embedded(bytes, false)
	{
		return sfnt;
	}

	// 2. CFF or OpenType (/FontFile3).
	if let Some(obj) = descriptor.get("FontFile3") {
		let obj_ref = obj.as_ref();
		if let Ok(resolved) = xref.resolve(obj)
			&& let Some(stream) = resolved.as_stream()
			&& let Ok(bytes) = xref.resolve_stream_bytes(stream, obj_ref)
		{
			let sub = stream.dict.get_name("Subtype").unwrap_or("");
			let looks_sfnt = bytes.len() >= 12
				&& (bytes.starts_with(b"OTTO")
					|| bytes.starts_with(&[0x00, 0x01, 0x00, 0x00])
					|| bytes.starts_with(b"true")
					|| bytes.starts_with(b"ttcf"));

			if sub == "OpenType" || looks_sfnt {
				if let Some(sfnt) = build_sfnt_embedded(bytes, false) {
					return sfnt;
				}
			} else if let Some(sfnt) = build_sfnt_embedded(bytes, true) {
				return sfnt;
			}
		}
	}

	// 3. Type 1 (/FontFile).
	if let Some(obj) = descriptor.get("FontFile")
		&& let Some(bytes) = resolve_stream_obj(obj, xref)
		&& let Some(t1) = Type1Font::parse(&bytes)
	{
		return EmbeddedFont::Type1(Arc::new(t1));
	}

	EmbeddedFont::None
}

fn resolve_stream_obj(obj: &Object, xref: &XRef) -> Option<Vec<u8>> {
	let obj_ref = obj.as_ref();
	let resolved = xref.resolve(obj).ok()?;
	let stream = resolved.as_stream()?;
	xref.resolve_stream_bytes(stream, obj_ref).ok()
}

/// Builds an [`EmbeddedFont::Sfnt`] from TrueType/OpenType bytes or bare CFF
/// bytes.
fn build_sfnt_embedded(raw_bytes: Vec<u8>, is_bare_cff: bool) -> Option<EmbeddedFont> {
	let mut cff_is_cid = false;
	let mut name_to_gid: HashMap<Arc<str>, u16> = HashMap::default();
	let mut cff_code_to_gid: Option<Box<[u16; 256]>> = None;
	let mut cff_cid_to_gid: HashMap<u16, u16> = HashMap::default();
	let mut gid_to_unicode: HashMap<u16, char> = HashMap::default();

	let sfnt_bytes: Arc<[u8]> = if is_bare_cff {
		let info = inspect_bare_cff(&raw_bytes);
		cff_is_cid = info.is_cid;
		name_to_gid = info.name_to_gid;
		cff_code_to_gid = info.code_to_gid;
		cff_cid_to_gid = info.cid_to_gid;
		Arc::from(wrap_cff_in_sfnt(&raw_bytes, info.num_glyphs))
	} else {
		Arc::from(raw_bytes)
	};

	let font = FontRef::new(&sfnt_bytes).ok()?;
	let units_per_em = font
		.head()
		.ok()
		.map_or(1000.0, |h| f32::from(h.units_per_em()));

	if !is_bare_cff {
		// Extract `post` table glyph names for non-CFF TrueType/OpenType fonts.
		if let Ok(post) = font.post() {
			let num_glyphs = font.maxp().map_or(0, |m| m.num_glyphs());
			for gid in 0..num_glyphs {
				if let Some(name) = post.glyph_name(GlyphId16::new(gid))
					&& !name.is_empty()
				{
					name_to_gid.entry(Arc::from(name)).or_insert(gid);
				}
			}
		}

		// Also inspect an embedded OpenType `CFF ` table if present and `post`
		// had no names.
		if name_to_gid.is_empty()
			&& let Ok(cff) = font.cff()
		{
			let info = inspect_bare_cff(cff.offset_data().as_bytes());
			cff_is_cid = info.is_cid;
			name_to_gid = info.name_to_gid;
			cff_code_to_gid = info.code_to_gid;
			cff_cid_to_gid = info.cid_to_gid;
		}

		// Build reverse GID -> Unicode lookup from the font's Unicode cmap
		// (`(3,1)`, `(0,3)`, `(0,4)`, `(3,10)`), skipping `(3,0)` symbol cmaps.
		let charmap = font.charmap();
		if !charmap.is_symbol() {
			for (cp, gid) in charmap.mappings() {
				let g = gid.to_u32();
				if g != 0
					&& u16::try_from(g).is_ok()
					&& let Some(ch) = char::from_u32(cp)
				{
					gid_to_unicode.entry(g as u16).or_insert(ch);
				}
			}
		}
	}

	Some(EmbeddedFont::Sfnt {
		data: sfnt_bytes,
		units_per_em: if units_per_em > 0.0 {
			units_per_em
		} else {
			1000.0
		},
		is_bare_cff,
		cff_is_cid,
		name_to_gid,
		cff_code_to_gid,
		cff_cid_to_gid,
		gid_to_unicode,
	})
}

/// Extracted metadata from a bare CFF v1 table.
struct CffInfo {
	num_glyphs:  u16,
	is_cid:      bool,
	name_to_gid: HashMap<Arc<str>, u16>,
	code_to_gid: Option<Box<[u16; 256]>>,
	cid_to_gid:  HashMap<u16, u16>,
}

/// Inspects a bare CFF v1 byte slice to extract glyph count, CID status,
/// charset, and encoding.
fn inspect_bare_cff(cff_bytes: &[u8]) -> CffInfo {
	let mut info = CffInfo {
		num_glyphs:  1,
		is_cid:      false,
		name_to_gid: HashMap::default(),
		code_to_gid: None,
		cid_to_gid:  HashMap::default(),
	};

	let Ok(cff) = Cff::read(FontData::new(cff_bytes)) else {
		return info;
	};
	let Ok(top_dict) = cff.top_dicts().get(0) else {
		return info;
	};

	let offset_data = cff.offset_data();
	let mut charset_offset: usize = 0;
	let mut encoding_offset: usize = 0;
	let mut num_glyphs: u32 = 1;

	for entry in cff_dict::entries(top_dict, None) {
		match entry {
			Ok(cff_dict::Entry::CharstringsOffset(off)) => {
				if let Some(slice) = cff_bytes.get(off..)
					&& let Ok(idx) = Index::new(slice, false)
				{
					num_glyphs = idx.count().max(1);
				}
			},
			Ok(cff_dict::Entry::Charset(off)) => {
				charset_offset = off;
			},
			Ok(cff_dict::Entry::Encoding(off)) => {
				encoding_offset = off;
			},
			Ok(cff_dict::Entry::Ros { .. }) => {
				info.is_cid = true;
			},
			_ => {},
		}
	}

	info.num_glyphs = num_glyphs.min(u32::from(u16::MAX)) as u16;

	if let Ok(charset) = Charset::new(offset_data, charset_offset, num_glyphs) {
		if info.is_cid {
			// In CID-keyed CFF fonts, charset maps GID -> CID (stored in the Sid
			// field).
			for (gid, sid) in charset.iter() {
				let g = gid.to_u32();
				if u16::try_from(g).is_ok() {
					info.cid_to_gid.insert(sid.to_u16(), g as u16);
				}
			}
		} else {
			for (gid, sid) in charset.iter() {
				let g = gid.to_u32();
				if u16::try_from(g).is_ok()
					&& let Some(bytes) = cff.string(sid)
					&& let Ok(name) = std::str::from_utf8(bytes)
				{
					info.name_to_gid.insert(Arc::from(name), g as u16);
				}
			}
			if let Ok(enc) = CffEncoding::new(cff_bytes, encoding_offset) {
				let mut table = Box::new([0u16; 256]);
				for code in 0..=255u8 {
					if let Some(gid) = enc.map(&charset, code) {
						let g = gid.to_u32();
						if u16::try_from(g).is_ok() {
							table[code as usize] = g as u16;
						}
					}
				}
				info.code_to_gid = Some(table);
			}
		}
	}

	// Ensure `.notdef` (GID 0) is always mapped for CID 0.
	if info.is_cid {
		info.cid_to_gid.entry(0).or_insert(0);
	}

	info
}

/// Wraps a bare CFF (`Type1C` / `CIDFontType0C`) table in a minimal valid
/// OpenType `OTTO` SFNT container (`CFF `, `head`, `hhea`, `hmtx`, `maxp`) so
/// `skrifa::FontRef` can parse and outline its charstrings natively.
pub(crate) fn wrap_cff_in_sfnt(cff_bytes: &[u8], num_glyphs: u16) -> Vec<u8> {
	let num_glyphs = num_glyphs.max(1);

	// 1. `head` table (54 bytes).
	let mut head = vec![0u8; 54];
	head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes()); // version 1.0
	head[4..8].copy_from_slice(&0x0001_0000u32.to_be_bytes()); // fontRevision 1.0
	head[12..16].copy_from_slice(&0x5f0f_3cf5u32.to_be_bytes()); // magicNumber
	head[18..20].copy_from_slice(&1000u16.to_be_bytes()); // unitsPerEm = 1000
	head[36..38].copy_from_slice(&(-1000i16).to_be_bytes()); // xMin
	head[38..40].copy_from_slice(&(-1000i16).to_be_bytes()); // yMin
	head[40..42].copy_from_slice(&2000i16.to_be_bytes()); // xMax
	head[42..44].copy_from_slice(&2000i16.to_be_bytes()); // yMax
	head[46..48].copy_from_slice(&8u16.to_be_bytes()); // lowestRecPPEM
	head[48..50].copy_from_slice(&2i16.to_be_bytes()); // fontDirectionHint

	// 2. `hhea` table (36 bytes).
	let mut hhea = vec![0u8; 36];
	hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes()); // version 1.0
	hhea[4..6].copy_from_slice(&800i16.to_be_bytes()); // ascender
	hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes()); // descender
	hhea[10..12].copy_from_slice(&1000u16.to_be_bytes()); // advanceWidthMax
	hhea[34..36].copy_from_slice(&1u16.to_be_bytes()); // numberOfHMetrics = 1

	// 3. `hmtx` table: 1 longHorMetric (4 bytes) + (num_glyphs - 1) i16
	//    leftSideBearings.
	let hmtx_len = 4 + 2 * usize::from(num_glyphs.saturating_sub(1));
	let mut hmtx = vec![0u8; hmtx_len];
	hmtx[0..2].copy_from_slice(&1000u16.to_be_bytes()); // default advance = 1000

	// 4. `maxp` table (version 0.5 for CFF, 6 bytes).
	let mut maxp = vec![0u8; 6];
	maxp[0..4].copy_from_slice(&0x0000_5000u32.to_be_bytes()); // version 0.5
	maxp[4..6].copy_from_slice(&num_glyphs.to_be_bytes());

	// Tables MUST be sorted by 4-byte tag in ascending ASCII order:
	// "CFF ", "head", "hhea", "hmtx", "maxp".
	let tables: [(&[u8; 4], &[u8]); 5] = [
		(b"CFF ", cff_bytes),
		(b"head", &head),
		(b"hhea", &hhea),
		(b"hmtx", &hmtx),
		(b"maxp", &maxp),
	];

	let num_tables = tables.len() as u16;
	let header_size = 12 + usize::from(num_tables) * 16;
	let mut total_size = header_size;
	for &(_, data) in &tables {
		total_size += (data.len() + 3) & !3;
	}

	let mut out = Vec::with_capacity(total_size);
	// Offset table (12 bytes): sfntVersion = "OTTO".
	out.extend_from_slice(b"OTTO");
	out.extend_from_slice(&num_tables.to_be_bytes());
	// For 5 tables: largest power of 2 <= 5 is 4 -> searchRange = 64,
	// entrySelector = 2, rangeShift = 16.
	let max_pow2 = num_tables.next_power_of_two() >> usize::from(!num_tables.is_power_of_two());
	let search_range = max_pow2 * 16;
	let entry_selector = max_pow2.trailing_zeros() as u16;
	let range_shift = num_tables * 16 - search_range;
	out.extend_from_slice(&search_range.to_be_bytes());
	out.extend_from_slice(&entry_selector.to_be_bytes());
	out.extend_from_slice(&range_shift.to_be_bytes());

	// Table directory records (16 bytes each).
	let mut offset = header_size as u32;
	let mut head_offset = 0usize;
	for &(tag, data) in &tables {
		let checksum = sfnt_checksum(data);
		if tag == b"head" {
			head_offset = offset as usize;
		}
		out.extend_from_slice(tag);
		out.extend_from_slice(&checksum.to_be_bytes());
		out.extend_from_slice(&offset.to_be_bytes());
		out.extend_from_slice(&(data.len() as u32).to_be_bytes());
		offset += ((data.len() + 3) & !3) as u32;
	}

	// Table payloads (4-byte aligned).
	for &(_, data) in &tables {
		out.extend_from_slice(data);
		let pad = (4 - (data.len() % 4)) % 4;
		out.extend(std::iter::repeat_n(0u8, pad));
	}

	// Patch `head.checkSumAdjustment = 0xB1B0AFBA - whole_font_checksum`.
	let whole_sum = sfnt_checksum(&out);
	let adj = 0xb1b0_afbau32.wrapping_sub(whole_sum);
	if head_offset + 12 <= out.len() {
		out[head_offset + 8..head_offset + 12].copy_from_slice(&adj.to_be_bytes());
	}

	out
}

/// Computes an OpenType big-endian 32-bit word sum over `data` (zero-padded to
/// 4 bytes).
fn sfnt_checksum(data: &[u8]) -> u32 {
	let mut sum = 0u32;
	let (chunks, rem) = data.as_chunks::<4>();
	for c in chunks {
		sum = sum.wrapping_add(u32::from_be_bytes(*c));
	}
	if !rem.is_empty() {
		let mut last = [0u8; 4];
		last[..rem.len()].copy_from_slice(rem);
		sum = sum.wrapping_add(u32::from_be_bytes(last));
	}
	sum
}

/// Parses `/DW` and `/W` width tables from a `CIDFont` dictionary
/// (ISO 32000-1 §9.7.4.3).
fn parse_cid_widths(cid_dict: Option<&Dict>, xref: &XRef) -> WidthTable {
	let Some(dict) = cid_dict else {
		return WidthTable::Composite {
			default_width: 1000.0,
			singles:       HashMap::default(),
			ranges:        Vec::new(),
		};
	};

	let mut singles: HashMap<u32, f32> = HashMap::default();
	let mut ranges: Vec<(u32, u32, f32)> = Vec::new();

	let default_width = dict
		.get("DW")
		.and_then(|o| xref.resolve(o).ok())
		.and_then(|o| o.as_f32())
		.unwrap_or(1000.0);

	if let Some(w_obj) = dict.get("W")
		&& let Ok(Some(arr)) = xref.resolve_array(w_obj)
	{
		let mut i = 0;
		while i + 1 < arr.len() {
			let Some(c_first) = xref
				.resolve(&arr[i])
				.ok()
				.and_then(|o| o.as_i64())
				.and_then(|v| u32::try_from(v).ok())
			else {
				i += 1;
				continue;
			};
			let Ok(second) = xref.resolve(&arr[i + 1]) else {
				i += 2;
				continue;
			};
			if let Some(sub_arr) = second.as_array() {
				// Form 1: `c [ w1 w2 ... wn ]`.
				for (off, item) in sub_arr.iter().enumerate() {
					let Some(cid) = u32::try_from(off).ok().and_then(|o| c_first.checked_add(o)) else {
						break;
					};
					if let Some(w) = xref.resolve(item).ok().and_then(|o| o.as_f32()) {
						singles.insert(cid, w);
					}
				}
				i += 2;
			} else if let Some(c_last) = second.as_i64().and_then(|v| u32::try_from(v).ok())
				&& i + 2 < arr.len()
			{
				// Form 2: `c_first c_last w`.
				if let Some(w) = xref.resolve(&arr[i + 2]).ok().and_then(|o| o.as_f32())
					&& c_last >= c_first
				{
					ranges.push((c_first, c_last, w));
				}
				i += 3;
			} else {
				i += 2;
			}
		}
	}

	WidthTable::Composite { default_width, singles, ranges }
}

/// Computes `(ascent, descent)` in em units from `/FontDescriptor`, embedded
/// SFNT metrics, Standard 14 tables, or defaults.
fn compute_vertical_metrics(
	descriptor: Option<&Dict>,
	embedded: &EmbeddedFont,
	std14: Option<Std14Font>,
) -> (f32, f32) {
	if let Some(desc) = descriptor {
		let asc = desc.get_f32("Ascent");
		let dsc = desc.get_f32("Descent");
		if let (Some(a), Some(d)) = (asc, dsc)
			&& a > 0.0
		{
			let a_em = (a / 1000.0).clamp(0.4, 1.5);
			let d_em = if d > 0.0 { -(d / 1000.0) } else { d / 1000.0 }.clamp(-0.8, 0.0);
			return (a_em, d_em);
		}
	}

	if let EmbeddedFont::Sfnt { data, units_per_em, is_bare_cff: false, .. } = embedded
		&& *units_per_em > 0.0
		&& let Ok(font) = FontRef::new(data)
		&& let Ok(hhea) = font.hhea()
	{
		let a = f32::from(hhea.ascender().to_i16()) / *units_per_em;
		let d = f32::from(hhea.descender().to_i16()) / *units_per_em;
		if a > 0.1 {
			return (a.clamp(0.4, 1.5), d.min(0.0).clamp(-0.8, 0.0));
		}
	}

	match std14 {
		Some(
			Std14Font::Helvetica
			| Std14Font::HelveticaBold
			| Std14Font::HelveticaOblique
			| Std14Font::HelveticaBoldOblique,
		) => (0.718, -0.207),
		Some(
			Std14Font::TimesRoman
			| Std14Font::TimesBold
			| Std14Font::TimesItalic
			| Std14Font::TimesBoldItalic,
		) => (0.683, -0.217),
		Some(
			Std14Font::Courier
			| Std14Font::CourierBold
			| Std14Font::CourierOblique
			| Std14Font::CourierBoldOblique,
		) => (0.629, -0.157),
		_ => (0.85, -0.20),
	}
}

/// Strips a 6-uppercase-letter PDF subset prefix (`ABCDEF+FontName` ->
/// `FontName`).
fn strip_subset_prefix(name: &str) -> &str {
	if name.len() > 7
		&& name.as_bytes()[6] == b'+'
		&& name.as_bytes()[..6].iter().all(u8::is_ascii_uppercase)
	{
		&name[7..]
	} else {
		name
	}
}

/// Classifies a font's [`FallbackFont`] from its `/BaseFont` name and
/// `/FontDescriptor` flags.
fn classify_fallback(
	base_font: &str,
	flags: u32,
	italic_angle: f32,
	font_weight: f32,
) -> FallbackFont {
	let clean = strip_subset_prefix(base_font);
	let lower = clean.to_ascii_lowercase();

	let family = if lower.contains("zapfdingbats") || lower.contains("dingbat") {
		FallbackFamily::Dingbats
	} else if lower == "symbol" || lower.starts_with("symbol-") || lower.contains("symbolmt") {
		FallbackFamily::Symbol
	} else if (flags & 1 != 0)
		|| lower.contains("courier")
		|| lower.contains("mono")
		|| lower.contains("consolas")
		|| lower.contains("menlo")
		|| lower.contains("monaco")
		|| lower.contains("inconsolata")
		|| lower.contains("cmtt")
		|| lower.contains("typewriter")
	{
		FallbackFamily::Mono
	} else if (flags & 2 != 0)
		|| lower.contains("times")
		|| lower.contains("serif")
		|| lower.contains("georgia")
		|| lower.contains("garamond")
		|| lower.contains("palatino")
		|| lower.contains("cambria")
		|| lower.contains("baskerville")
		|| lower.contains("minion")
		|| lower.contains("cmr")
		|| lower.contains("cmbx")
		|| lower.contains("cmti")
		|| lower.contains("cmmi")
		|| lower.contains("stsong")
		|| lower.contains("songti")
		|| lower.contains("simsun")
		|| lower.contains("nsimsun")
		|| lower.contains("fangsong")
		|| lower.contains("kaiti")
		|| lower
			.split_once('+')
			.map_or(lower.as_str(), |(_, rest)| rest)
			.starts_with("msung")
		|| lower.contains("mingliu")
		|| lower.contains("pmingliu")
		|| lower.contains("mincho")
		|| lower.contains("ryumin")
		|| lower.contains("heiseimin")
		|| lower.contains("batang")
		|| lower.contains("myeongjo")
		|| lower.contains("sourcehanserif")
		|| lower.contains("notoserifcjk")
	{
		FallbackFamily::Serif
	} else {
		FallbackFamily::Sans
	};

	let bold = (flags & (1 << 18) != 0)
		|| font_weight >= 600.0
		|| lower.contains("bold")
		|| lower.contains("black")
		|| lower.contains("heavy")
		|| lower.contains("demi")
		|| lower.contains("semibold")
		|| lower.contains("cmbx");

	let italic = (flags & (1 << 6) != 0)
		|| italic_angle < -1.0
		|| lower.contains("italic")
		|| lower.contains("oblique")
		|| lower.contains("slant")
		|| lower.contains("cmti")
		|| lower.contains("cmmi")
		|| lower.contains("cmsl");

	FallbackFont { family, bold, italic }
}

/// Matches a PDF `/BaseFont` name (or common Windows/PS alias) to one of the 14
/// Standard PDF fonts.
fn match_std14(base_font: &str) -> Option<Std14Font> {
	let clean = strip_subset_prefix(base_font);
	match clean {
		"Helvetica" | "Arial" | "ArialMT" | "NimbusSanL-Regu" => Some(Std14Font::Helvetica),
		"Helvetica-Bold" | "Arial-BoldMT" | "Arial,Bold" | "Arial-Bold" | "NimbusSanL-Bold" => {
			Some(Std14Font::HelveticaBold)
		},
		"Helvetica-Oblique"
		| "Arial-ItalicMT"
		| "Arial,Italic"
		| "Arial-Italic"
		| "NimbusSanL-ReguItal" => Some(Std14Font::HelveticaOblique),
		"Helvetica-BoldOblique"
		| "Arial-BoldItalicMT"
		| "Arial,BoldItalic"
		| "Arial-BoldItalic"
		| "NimbusSanL-BoldItal" => Some(Std14Font::HelveticaBoldOblique),
		"Times-Roman" | "TimesNewRoman" | "TimesNewRomanPSMT" | "TimesNewRomanMT"
		| "NimbusRomNo9L-Regu" => Some(Std14Font::TimesRoman),
		"Times-Bold"
		| "TimesNewRoman,Bold"
		| "TimesNewRomanPS-BoldMT"
		| "TimesNewRoman-Bold"
		| "NimbusRomNo9L-Medi" => Some(Std14Font::TimesBold),
		"Times-Italic"
		| "TimesNewRoman,Italic"
		| "TimesNewRomanPS-ItalicMT"
		| "TimesNewRoman-Italic"
		| "NimbusRomNo9L-ReguItal" => Some(Std14Font::TimesItalic),
		"Times-BoldItalic"
		| "TimesNewRoman,BoldItalic"
		| "TimesNewRomanPS-BoldItalicMT"
		| "TimesNewRoman-BoldItalic"
		| "NimbusRomNo9L-MediItal" => Some(Std14Font::TimesBoldItalic),
		"Courier" | "CourierNew" | "CourierNewPSMT" | "NimbusMonL-Regu" => Some(Std14Font::Courier),
		"Courier-Bold" | "CourierNew,Bold" | "CourierNewPS-BoldMT" | "NimbusMonL-Bold" => {
			Some(Std14Font::CourierBold)
		},
		"Courier-Oblique" | "CourierNew,Italic" | "CourierNewPS-ItalicMT" | "NimbusMonL-ReguObli" => {
			Some(Std14Font::CourierOblique)
		},
		"Courier-BoldOblique"
		| "CourierNew,BoldItalic"
		| "CourierNewPS-BoldItalicMT"
		| "NimbusMonL-BoldObli" => Some(Std14Font::CourierBoldOblique),
		"Symbol" | "SymbolMT" => Some(Std14Font::Symbol),
		"ZapfDingbats" => Some(Std14Font::ZapfDingbats),
		_ => None,
	}
}

static MAC_ROMAN_NAME_TO_CODE: LazyLock<HashMap<&'static str, u8>> = LazyLock::new(|| {
	let mut map = HashMap::default();
	for code in 0x20..=0xffu8 {
		if let Some(name) = FontEncoding::MacRoman.glyph_name(code) {
			map.entry(name).or_insert(code);
		}
	}
	map
});

/// Reverse lookup from PostScript glyph name to `MacRomanEncoding` byte code
/// (for TrueType Macintosh `1/0` cmap lookup per ISO 32000-1 §9.6.6.4).
fn glyph_name_to_mac_roman(name: &str) -> Option<u8> {
	MAC_ROMAN_NAME_TO_CODE.get(name).copied()
}

/// Returns the Adobe AFM glyph width (in 1/1000 em) for a Standard 14 font.
fn std14_glyph_width(font: Std14Font, glyph_name: Option<&str>, code: u8) -> f32 {
	match font {
		Std14Font::Courier
		| Std14Font::CourierBold
		| Std14Font::CourierOblique
		| Std14Font::CourierBoldOblique => 600.0,
		Std14Font::Symbol => symbol_width(glyph_name, code),
		Std14Font::ZapfDingbats => zapf_dingbats_width(code),
		Std14Font::Helvetica | Std14Font::HelveticaOblique => {
			helvetica_regular_width(glyph_name, code)
		},
		Std14Font::HelveticaBold | Std14Font::HelveticaBoldOblique => {
			helvetica_bold_width(glyph_name, code)
		},
		Std14Font::TimesRoman => times_roman_width(glyph_name, code),
		Std14Font::TimesBold => times_bold_width(glyph_name, code),
		Std14Font::TimesItalic => times_italic_width(glyph_name, code),
		Std14Font::TimesBoldItalic => times_bold_italic_width(glyph_name, code),
	}
}

/// Helvetica / Helvetica-Oblique AFM widths (1/1000 em) for ASCII + key Latin
/// glyphs.
fn helvetica_regular_width(glyph_name: Option<&str>, code: u8) -> f32 {
	// ASCII 0x20..=0x7E exact AFM table for Helvetica.
	#[rustfmt::skip]
	const ASCII: [u16; 95] = [
		278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, // 20..2F
		556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, // 30..3F
		1015, 667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, 722, 778, // 40..4F
		667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 278, 278, 278, 469, 556, // 50..5F
		333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556, // 60..6F
		556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,      // 70..7E
	];
	if let Some(name) = glyph_name {
		match name {
			"endash" | "Euro" | "sterling" | "yen" | "cent" | "currency" | "section" | "paragraph"
			| "dagger" | "daggerdbl" | "florin" | "guillemotleft" | "guillemotright"
			| "guilsinglleft" | "guilsinglright" => return 556.0,
			"emdash" | "perthousand" | "ellipsis" | "trademark" | "OE" | "AE" => return 1000.0,
			"bullet" => return 350.0,
			"quoteleft" | "quoteright" | "quotesinglbase" => return 222.0,
			"quotedblleft" | "quotedblright" | "quotedblbase" => return 333.0,
			"fi" | "fl" => return 500.0,
			"oe" | "ae" => return 889.0,
			"germandbls" => return 611.0,
			"copyright" | "registered" => return 737.0,
			"minus" | "multiply" | "divide" | "plusminus" => return 584.0,
			_ => {},
		}
		if let Some(w) = ascii_width_by_name(name, &ASCII) {
			return w;
		}
	}
	if (0x20..=0x7e).contains(&code) {
		f32::from(ASCII[(code - 0x20) as usize])
	} else {
		556.0
	}
}

/// Helvetica-Bold / Helvetica-BoldOblique AFM widths (1/1000 em).
fn helvetica_bold_width(glyph_name: Option<&str>, code: u8) -> f32 {
	#[rustfmt::skip]
	const ASCII: [u16; 95] = [
		278, 333, 474, 556, 556, 889, 722, 238, 333, 333, 389, 584, 278, 333, 278, 278, // 20..2F
		556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 333, 333, 584, 584, 584, 611, // 30..3F
		975, 722, 722, 722, 722, 667, 611, 778, 722, 278, 556, 722, 611, 833, 722, 778, // 40..4F
		667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 333, 278, 333, 584, 556, // 50..5F
		333, 556, 611, 556, 611, 556, 333, 611, 611, 278, 278, 556, 278, 889, 611, 611, // 60..6F
		611, 611, 389, 556, 333, 611, 556, 778, 556, 556, 500, 389, 280, 389, 584,      // 70..7E
	];
	if let Some(name) = glyph_name {
		match name {
			"endash" | "Euro" | "sterling" | "yen" | "cent" | "section" | "dagger" | "daggerdbl" => {
				return 556.0;
			},
			"emdash" | "perthousand" | "ellipsis" | "trademark" | "OE" | "AE" => return 1000.0,
			"bullet" => return 350.0,
			"quoteleft" | "quoteright" | "quotesinglbase" => return 278.0,
			"quotedblleft" | "quotedblright" | "quotedblbase" => return 500.0,
			"fi" | "fl" => return 611.0,
			"oe" | "ae" => return 944.0,
			"copyright" | "registered" => return 737.0,
			_ => {},
		}
		if let Some(w) = ascii_width_by_name(name, &ASCII) {
			return w;
		}
	}
	if (0x20..=0x7e).contains(&code) {
		f32::from(ASCII[(code - 0x20) as usize])
	} else {
		556.0
	}
}

/// Times-Roman AFM widths (1/1000 em).
fn times_roman_width(glyph_name: Option<&str>, code: u8) -> f32 {
	#[rustfmt::skip]
	const ASCII: [u16; 95] = [
		250, 333, 408, 500, 500, 833, 778, 180, 333, 333, 500, 564, 250, 333, 250, 278, // 20..2F
		500, 500, 500, 500, 500, 500, 500, 500, 500, 500, 278, 278, 564, 564, 564, 444, // 30..3F
		921, 722, 667, 667, 722, 611, 556, 722, 722, 333, 389, 722, 611, 889, 722, 722, // 40..4F
		556, 722, 667, 556, 611, 722, 722, 944, 722, 722, 611, 333, 278, 333, 469, 500, // 50..5F
		333, 444, 500, 444, 500, 444, 333, 500, 500, 278, 278, 500, 278, 778, 500, 500, // 60..6F
		500, 500, 333, 389, 278, 500, 500, 722, 500, 500, 444, 480, 200, 480, 541,      // 70..7E
	];
	if let Some(name) = glyph_name {
		match name {
			"endash" | "Euro" | "sterling" | "yen" | "section" | "dagger" | "daggerdbl" => {
				return 500.0;
			},
			"emdash" | "perthousand" | "ellipsis" => return 1000.0,
			"trademark" => return 980.0,
			"bullet" => return 350.0,
			"quoteleft" | "quoteright" | "quotesinglbase" => return 333.0,
			"quotedblleft" | "quotedblright" | "quotedblbase" => return 444.0,
			"fi" | "fl" => return 556.0,
			"OE" | "AE" => return 889.0,
			"oe" => return 722.0,
			"ae" => return 667.0,
			"copyright" | "registered" => return 760.0,
			_ => {},
		}
		if let Some(w) = ascii_width_by_name(name, &ASCII) {
			return w;
		}
	}
	if (0x20..=0x7e).contains(&code) {
		f32::from(ASCII[(code - 0x20) as usize])
	} else {
		500.0
	}
}

/// Times-Bold AFM widths (1/1000 em).
fn times_bold_width(glyph_name: Option<&str>, code: u8) -> f32 {
	#[rustfmt::skip]
	const ASCII: [u16; 95] = [
		250, 333, 555, 500, 500, 1000, 833, 278, 333, 333, 500, 570, 250, 333, 250, 278, // 20..2F
		500, 500, 500, 500, 500, 500, 500, 500, 500, 500, 333, 333, 570, 570, 570, 500,  // 30..3F
		930, 722, 667, 722, 722, 667, 611, 778, 778, 389, 500, 778, 667, 944, 722, 778,  // 40..4F
		611, 778, 722, 556, 667, 722, 722, 1000, 722, 722, 667, 333, 278, 333, 581, 500, // 50..5F
		333, 500, 556, 444, 556, 444, 333, 500, 556, 278, 333, 556, 278, 833, 556, 500,  // 60..6F
		556, 556, 444, 389, 333, 556, 500, 722, 500, 500, 444, 394, 220, 394, 520,       // 70..7E
	];
	if let Some(name) = glyph_name
		&& let Some(w) = ascii_width_by_name(name, &ASCII)
	{
		return w;
	}
	if (0x20..=0x7e).contains(&code) {
		f32::from(ASCII[(code - 0x20) as usize])
	} else {
		500.0
	}
}

/// Times-Italic AFM widths (1/1000 em).
fn times_italic_width(glyph_name: Option<&str>, code: u8) -> f32 {
	#[rustfmt::skip]
	const ASCII: [u16; 95] = [
		250, 333, 420, 500, 500, 833, 778, 214, 333, 333, 500, 675, 250, 333, 250, 278, // 20..2F
		500, 500, 500, 500, 500, 500, 500, 500, 500, 500, 333, 333, 675, 675, 675, 500, // 30..3F
		920, 611, 611, 667, 722, 611, 611, 722, 722, 333, 444, 667, 556, 833, 667, 722, // 40..4F
		611, 722, 611, 500, 556, 722, 611, 833, 611, 556, 556, 389, 278, 389, 422, 500, // 50..5F
		333, 500, 500, 444, 500, 444, 278, 500, 500, 278, 278, 444, 278, 722, 500, 500, // 60..6F
		500, 500, 389, 389, 278, 500, 444, 667, 444, 444, 389, 400, 275, 400, 541,      // 70..7E
	];
	if let Some(name) = glyph_name
		&& let Some(w) = ascii_width_by_name(name, &ASCII)
	{
		return w;
	}
	if (0x20..=0x7e).contains(&code) {
		f32::from(ASCII[(code - 0x20) as usize])
	} else {
		500.0
	}
}

/// Times-BoldItalic AFM widths (1/1000 em).
fn times_bold_italic_width(glyph_name: Option<&str>, code: u8) -> f32 {
	#[rustfmt::skip]
	const ASCII: [u16; 95] = [
		250, 389, 555, 500, 500, 833, 778, 278, 333, 333, 500, 570, 250, 333, 250, 278, // 20..2F
		500, 500, 500, 500, 500, 500, 500, 500, 500, 500, 333, 333, 570, 570, 570, 500, // 30..3F
		832, 667, 667, 667, 722, 667, 667, 722, 778, 389, 500, 667, 611, 889, 722, 722, // 40..4F
		611, 722, 667, 556, 611, 722, 667, 889, 667, 611, 611, 333, 278, 333, 570, 500, // 50..5F
		333, 500, 500, 444, 500, 444, 333, 500, 556, 278, 278, 500, 278, 778, 556, 500, // 60..6F
		500, 500, 389, 389, 278, 556, 444, 667, 500, 444, 389, 348, 220, 348, 570,      // 70..7E
	];
	if let Some(name) = glyph_name
		&& let Some(w) = ascii_width_by_name(name, &ASCII)
	{
		return w;
	}
	if (0x20..=0x7e).contains(&code) {
		f32::from(ASCII[(code - 0x20) as usize])
	} else {
		500.0
	}
}

/// Symbol AFM widths (1/1000 em) for key glyphs.
fn symbol_width(glyph_name: Option<&str>, code: u8) -> f32 {
	if let Some(name) = glyph_name {
		match name {
			"space" => return 250.0,
			"alpha" => return 631.0,
			"beta" | "delta" | "epsilon" | "zeta" | "theta" | "lambda" | "xi" | "pi" | "rho"
			| "sigma" | "upsilon" | "chi" => return 549.0,
			"gamma" | "tau" => return 439.0,
			"eta" | "mu" | "nu" | "omicron" | "phi" => return 576.0,
			"iota" => return 329.0,
			"omega" | "psi" => return 686.0,
			"Alpha" | "Delta" | "Lambda" | "Pi" | "Omega" => return 768.0,
			"Beta" | "Gamma" | "Epsilon" | "Zeta" | "Eta" | "Kappa" | "Nu" | "Rho" | "Sigma"
			| "Tau" | "Upsilon" | "Xi" => return 667.0,
			"Iota" => return 333.0,
			"Mu" => return 889.0,
			"Theta" | "Omicron" | "Phi" | "Psi" | "Chi" => return 741.0,
			"plus" | "minus" | "equal" | "multiply" | "divide" | "plusminus" | "lessequal"
			| "greaterequal" | "notequal" | "equivalence" | "approxequal" => return 549.0,
			"infinity" | "element" | "notelement" | "intersection" | "union" | "propersubset"
			| "propersuperset" | "reflexsubset" | "reflexsuperset" => return 713.0,
			"summation" => return 713.0,
			"product" => return 823.0,
			"integral" => return 274.0,
			"bullet" => return 460.0,
			"arrowleft" | "arrowright" | "arrowboth" | "arrowdblleft" | "arrowdblright"
			| "arrowdblboth" => return 987.0,
			"arrowup" | "arrowdown" | "arrowdblup" | "arrowdbldown" => return 603.0,
			_ => {},
		}
	}
	if code == 0x20 { 250.0 } else { 549.0 }
}

/// `ZapfDingbats` AFM widths (1/1000 em).
const fn zapf_dingbats_width(code: u8) -> f32 {
	match code {
		0x20 => 278.0,
		0x21..=0x25 => 974.0,
		0x33..=0x38 => 790.0,
		0x40..=0x5f => 792.0,
		0x6c => 761.0,
		0x70..=0x78 => 760.0,
		0xa1..=0xbf => 788.0,
		0xc0..=0xfe => 890.0,
		_ => 760.0,
	}
}

/// Looks up an ASCII glyph name's width in a 95-entry `0x20..=0x7E` AFM table.
fn ascii_width_by_name(name: &str, ascii: &[u16; 95]) -> Option<f32> {
	if name.len() == 1 {
		let b = name.as_bytes()[0];
		if (0x20..=0x7e).contains(&b) {
			return Some(f32::from(ascii[(b - 0x20) as usize]));
		}
	}
	let code = match name {
		"space" | "nbspace" => b' ',
		"exclam" => b'!',
		"quotedbl" => b'"',
		"numbersign" => b'#',
		"dollar" => b'$',
		"percent" => b'%',
		"ampersand" => b'&',
		"quotesingle" => b'\'',
		"parenleft" => b'(',
		"parenright" => b')',
		"asterisk" => b'*',
		"plus" => b'+',
		"comma" => b',',
		"hyphen" => b'-',
		"period" => b'.',
		"slash" => b'/',
		"zero" => b'0',
		"one" => b'1',
		"two" => b'2',
		"three" => b'3',
		"four" => b'4',
		"five" => b'5',
		"six" => b'6',
		"seven" => b'7',
		"eight" => b'8',
		"nine" => b'9',
		"colon" => b':',
		"semicolon" => b';',
		"less" => b'<',
		"equal" => b'=',
		"greater" => b'>',
		"question" => b'?',
		"at" => b'@',
		"bracketleft" => b'[',
		"backslash" => b'\\',
		"bracketright" => b']',
		"asciicircum" => b'^',
		"underscore" => b'_',
		"grave" => b'`',
		"braceleft" => b'{',
		"bar" => b'|',
		"braceright" => b'}',
		"asciitilde" => b'~',
		_ => return None,
	};
	Some(f32::from(ascii[(code - 0x20) as usize]))
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::object::Stream;

	/// Builds a minimal valid bare CFF v1 font containing `.notdef` (GID 0) and
	/// glyph `A` (GID 1) with a 200x400 rectangle charstring.
	fn build_minimal_cff() -> Vec<u8> {
		fn make_index(items: &[&[u8]]) -> Vec<u8> {
			let mut v = Vec::new();
			v.extend_from_slice(&(items.len() as u16).to_be_bytes());
			if items.is_empty() {
				return v;
			}
			v.push(1); // offSize = 1
			let mut off = 1u8;
			v.push(off);
			for item in items {
				off += item.len() as u8;
				v.push(off);
			}
			for item in items {
				v.extend_from_slice(item);
			}
			v
		}

		fn encode_int_2byte(n: i32) -> [u8; 3] {
			[28, ((n >> 8) & 0xff) as u8, (n & 0xff) as u8]
		}

		// Type 2 CharStrings:
		// GID 0 (.notdef): endchar (14)
		let cs0: &[u8] = &[14];
		// GID 1 ('A'): 0 0 rmoveto (21), 200 hlineto (6), 400 vlineto (7), -200
		// hlineto (6), endchar (14)
		let mut cs1 = Vec::new();
		cs1.push(139); // 0
		cs1.push(139); // 0
		cs1.push(21); // rmoveto
		cs1.extend_from_slice(&encode_int_2byte(200));
		cs1.push(6); // hlineto
		cs1.extend_from_slice(&encode_int_2byte(400));
		cs1.push(7); // vlineto
		cs1.extend_from_slice(&encode_int_2byte(-200));
		cs1.push(6); // hlineto
		cs1.push(14); // endchar

		let header = [1u8, 0, 4, 1];
		let name_idx = make_index(&[b"MiniCFF"]);
		let string_idx = make_index(&[]);
		let global_subrs = make_index(&[]);

		// Charset format 0: [format=0, SID_for_GID1=34 ('A' in CFF Standard
		// Strings)].
		let charset: &[u8] = &[0, 0, 34];
		let charstrings_idx = make_index(&[cs0, &cs1]);
		let private_dict: &[u8] = &[];

		// Top DICT with fixed-size 5-byte integer offsets (op 29 + 4 bytes BE) so
		// offsets are exact: charset_off op(15), charstrings_off op(17),
		// private_size private_off op(18).
		let top_dict_len = 6 + 6 + 11;
		let top_dict_idx_len = 2 + 1 + 2 + top_dict_len;

		let charset_off =
			header.len() + name_idx.len() + top_dict_idx_len + string_idx.len() + global_subrs.len();
		let charstrings_off = charset_off + charset.len();
		let private_off = charstrings_off + charstrings_idx.len();

		let mut top_dict = Vec::with_capacity(top_dict_len);
		top_dict.push(29);
		top_dict.extend_from_slice(&(charset_off as i32).to_be_bytes());
		top_dict.push(15); // charset
		top_dict.push(29);
		top_dict.extend_from_slice(&(charstrings_off as i32).to_be_bytes());
		top_dict.push(17); // CharStrings
		top_dict.push(29);
		top_dict.extend_from_slice(&(private_dict.len() as i32).to_be_bytes());
		top_dict.push(29);
		top_dict.extend_from_slice(&(private_off as i32).to_be_bytes());
		top_dict.push(18); // Private

		let top_dict_idx = make_index(&[&top_dict]);
		assert_eq!(top_dict_idx.len(), top_dict_idx_len);

		let mut cff = Vec::new();
		cff.extend_from_slice(&header);
		cff.extend_from_slice(&name_idx);
		cff.extend_from_slice(&top_dict_idx);
		cff.extend_from_slice(&string_idx);
		cff.extend_from_slice(&global_subrs);
		cff.extend_from_slice(charset);
		cff.extend_from_slice(&charstrings_idx);
		cff.extend_from_slice(private_dict);
		cff
	}

	#[test]
	fn wrap_bare_cff_in_sfnt_and_outline_via_skrifa() {
		let cff = build_minimal_cff();
		let info = inspect_bare_cff(&cff);
		assert_eq!(info.num_glyphs, 2);
		assert!(!info.is_cid);
		assert_eq!(info.name_to_gid.get("A").copied(), Some(1));

		let sfnt = wrap_cff_in_sfnt(&cff, info.num_glyphs);
		assert_eq!(&sfnt[0..4], b"OTTO");
		// Whole SFNT checksum must equal 0xB1B0AFBA when head.checkSumAdjustment
		// is patched.
		assert_eq!(sfnt_checksum(&sfnt), 0xb1b0_afba);

		let font = FontRef::new(&sfnt).expect("skrifa should parse synthetic SFNT");
		let outline = font
			.outline_glyphs()
			.get(GlyphId::from(1u16))
			.expect("GID 1 outline should exist");
		let mut pen = EmOutlinePen { builder: PathBuilder::default(), scale: 0.001 };
		outline
			.draw(DrawSettings::unhinted(Size::unscaled(), LocationRef::default()), &mut pen)
			.expect("CFF outline draw should succeed");
		let path = pen.builder.finish().expect("should emit non-empty path");
		let bounds = path.bounds();
		assert!((bounds.w - 0.2).abs() < 1e-3);
		assert!((bounds.h - 0.4).abs() < 1e-3);
	}

	#[test]
	fn std14_metrics_and_fallback_classification() {
		assert_eq!(match_std14("ABCDEF+Helvetica-Bold"), Some(Std14Font::HelveticaBold));
		assert_eq!(match_std14("TimesNewRomanPSMT"), Some(Std14Font::TimesRoman));
		assert_eq!(match_std14("CourierNewPS-ItalicMT"), Some(Std14Font::CourierOblique));

		// Helvetica 'A' = 667, Courier 'i' = 600, Times-Roman 'W' = 944.
		assert_eq!(std14_glyph_width(Std14Font::Helvetica, Some("A"), b'A'), 667.0);
		assert_eq!(std14_glyph_width(Std14Font::Courier, Some("i"), b'i'), 600.0);
		assert_eq!(std14_glyph_width(Std14Font::TimesRoman, Some("W"), b'W'), 944.0);

		let fb = classify_fallback("XYZABC+TimesNewRomanPS-BoldItalicMT", 0, 0.0, 400.0);
		assert_eq!(fb.family, FallbackFamily::Serif);
		assert!(fb.bold);
		assert!(fb.italic);

		let mono = classify_fallback("Menlo-Regular", 1, 0.0, 400.0);
		assert_eq!(mono.family, FallbackFamily::Mono);
		assert!(!mono.bold);
		assert!(!mono.italic);
	}

	/// Builds a minimal valid TrueType SFNT containing `head`, `hhea`, `hmtx`,
	/// `maxp`, `loca`, `glyf`, and optional `cmap` subtables.
	fn build_minimal_ttf(num_glyphs: u16, cmap_subtables: &[((u16, u16), Vec<u8>)]) -> Vec<u8> {
		let mut head = vec![0u8; 54];
		head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
		head[4..8].copy_from_slice(&0x0001_0000u32.to_be_bytes());
		head[12..16].copy_from_slice(&0x5f0f_3cf5u32.to_be_bytes());
		head[18..20].copy_from_slice(&1000u16.to_be_bytes());
		head[46..48].copy_from_slice(&8u16.to_be_bytes());
		head[50..52].copy_from_slice(&0i16.to_be_bytes()); // indexToLocFormat = short

		let mut hhea = vec![0u8; 36];
		hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
		hhea[4..6].copy_from_slice(&800i16.to_be_bytes());
		hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes());
		hhea[34..36].copy_from_slice(&1u16.to_be_bytes());

		let mut hmtx = vec![0u8; 4 + 2 * usize::from(num_glyphs.saturating_sub(1))];
		hmtx[0..2].copy_from_slice(&600u16.to_be_bytes());

		let mut maxp = vec![0u8; 32];
		maxp[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
		maxp[4..6].copy_from_slice(&num_glyphs.to_be_bytes());

		let loca = vec![0u8; 2 * (usize::from(num_glyphs) + 1)];
		let glyf = vec![0u8; 4];

		let mut tables: Vec<([u8; 4], Vec<u8>)> = vec![
			(*b"glyf", glyf),
			(*b"head", head),
			(*b"hhea", hhea),
			(*b"hmtx", hmtx),
			(*b"loca", loca),
			(*b"maxp", maxp),
		];

		if !cmap_subtables.is_empty() {
			let header_len = 4 + cmap_subtables.len() * 8;
			let mut cmap = Vec::new();
			cmap.extend_from_slice(&0u16.to_be_bytes());
			cmap.extend_from_slice(&(cmap_subtables.len() as u16).to_be_bytes());
			let mut off = header_len as u32;
			for ((pid, eid), body) in cmap_subtables {
				cmap.extend_from_slice(&pid.to_be_bytes());
				cmap.extend_from_slice(&eid.to_be_bytes());
				cmap.extend_from_slice(&off.to_be_bytes());
				off += body.len() as u32;
			}
			for (_, body) in cmap_subtables {
				cmap.extend_from_slice(body);
			}
			tables.push((*b"cmap", cmap));
		}

		tables.sort_by_key(|(tag, _)| *tag);
		let num_tables = tables.len() as u16;
		let dir_size = 12 + usize::from(num_tables) * 16;
		let mut out = Vec::new();
		out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
		out.extend_from_slice(&num_tables.to_be_bytes());
		let max_pow2 = num_tables.next_power_of_two() >> usize::from(!num_tables.is_power_of_two());
		let search_range = max_pow2 * 16;
		out.extend_from_slice(&search_range.to_be_bytes());
		out.extend_from_slice(&(max_pow2.trailing_zeros() as u16).to_be_bytes());
		out.extend_from_slice(&(num_tables * 16 - search_range).to_be_bytes());

		let mut offset = dir_size as u32;
		for (tag, data) in &tables {
			out.extend_from_slice(tag);
			out.extend_from_slice(&sfnt_checksum(data).to_be_bytes());
			out.extend_from_slice(&offset.to_be_bytes());
			out.extend_from_slice(&(data.len() as u32).to_be_bytes());
			offset += ((data.len() + 3) & !3) as u32;
		}
		for (_, data) in &tables {
			out.extend_from_slice(data);
			let pad = (4 - (data.len() % 4)) % 4;
			out.extend(std::iter::repeat_n(0u8, pad));
		}
		out
	}

	/// Builds a cmap format 0 subtable mapping single bytes to 8-bit GIDs.
	fn build_cmap_format0(pairs: &[(u8, u8)]) -> Vec<u8> {
		let mut sub = vec![0u8; 262];
		sub[0..2].copy_from_slice(&0u16.to_be_bytes());
		sub[2..4].copy_from_slice(&262u16.to_be_bytes());
		for &(code, gid) in pairs {
			sub[6 + usize::from(code)] = gid;
		}
		sub
	}

	/// Builds a cmap format 4 subtable from sorted `(codepoint, gid)` entries.
	fn build_cmap_format4(entries: &[(u16, u16)]) -> Vec<u8> {
		let mut sorted = entries.to_vec();
		sorted.sort_by_key(|&(cp, _)| cp);
		let seg_count = (sorted.len() + 1) as u16;
		let seg_count_x2 = seg_count * 2;
		let max_pow2 = seg_count.next_power_of_two() >> usize::from(!seg_count.is_power_of_two());
		let search_range = max_pow2 * 2;
		let entry_selector = max_pow2.trailing_zeros() as u16;
		let range_shift = seg_count_x2 - search_range;
		let length = 16 + usize::from(seg_count) * 8;

		let mut sub = Vec::with_capacity(length);
		sub.extend_from_slice(&4u16.to_be_bytes());
		sub.extend_from_slice(&(length as u16).to_be_bytes());
		sub.extend_from_slice(&0u16.to_be_bytes());
		sub.extend_from_slice(&seg_count_x2.to_be_bytes());
		sub.extend_from_slice(&search_range.to_be_bytes());
		sub.extend_from_slice(&entry_selector.to_be_bytes());
		sub.extend_from_slice(&range_shift.to_be_bytes());

		// endCode
		for &(cp, _) in &sorted {
			sub.extend_from_slice(&cp.to_be_bytes());
		}
		sub.extend_from_slice(&0xffffu16.to_be_bytes());
		sub.extend_from_slice(&0u16.to_be_bytes()); // reservedPad
		// startCode
		for &(cp, _) in &sorted {
			sub.extend_from_slice(&cp.to_be_bytes());
		}
		sub.extend_from_slice(&0xffffu16.to_be_bytes());
		// idDelta
		for &(cp, gid) in &sorted {
			let delta = gid.wrapping_sub(cp) as i16;
			sub.extend_from_slice(&delta.to_be_bytes());
		}
		sub.extend_from_slice(&1i16.to_be_bytes());
		// idRangeOffset (all 0)
		for _ in 0..seg_count {
			sub.extend_from_slice(&0u16.to_be_bytes());
		}
		sub
	}

	fn dummy_xref() -> XRef {
		let pdf = b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog >>\nendobj\nxref\n0 2\n0000000000 65535 f \n0000000009 00000 n \ntrailer\n<< /Size 2 /Root 1 0 R >>\nstartxref\n47\n%%EOF\n";
		XRef::parse(Arc::from(pdf.as_slice()), "").unwrap()
	}

	#[test]
	fn truetype_encoding_differences_and_symbolic_cmap_resolution() {
		let xref = dummy_xref();

		// Case 1: Symbolic subset TrueType (`Flags 4`) with `/Encoding
		// /Differences` and `(1,0)` + `(3,0)` cmaps (mirroring `canvas.pdf`).
		// Code 6 = space -> GID 3, 20 = M -> GID 48, 25 = L -> GID 47,
		// 32 = I -> GID 44, 34 = T -> GID 55, 40 = H -> GID 43,
		// 41 = five -> GID 24, 53 = z -> GID 93.
		let sym_pairs: &[(u8, u8)] =
			&[(6, 3), (20, 48), (25, 47), (32, 44), (34, 55), (40, 43), (41, 24), (53, 93)];
		let cmap10 = build_cmap_format0(sym_pairs);
		let sym_entries: Vec<(u16, u16)> = sym_pairs
			.iter()
			.map(|&(c, g)| (0xf000 | u16::from(c), u16::from(g)))
			.collect();
		let cmap30 = build_cmap_format4(&sym_entries);
		let ttf_sym = build_minimal_ttf(100, &[((1, 0), cmap10), ((3, 0), cmap30)]);

		let mut fd = Dict::new();
		fd.insert("Flags", Object::Int(4));
		fd.insert("FontFile2", Object::Stream(Stream::from_bytes(Dict::new(), ttf_sym)));

		let mut enc = Dict::new();
		enc.insert("BaseEncoding", Object::Name("WinAnsiEncoding".into()));
		enc.insert(
			"Differences",
			Object::Array(vec![
				Object::Int(6),
				Object::Name("space".into()),
				Object::Int(20),
				Object::Name("M".into()),
				Object::Int(25),
				Object::Name("L".into()),
				Object::Int(32),
				Object::Name("I".into()),
				Object::Int(34),
				Object::Name("T".into()),
				Object::Int(40),
				Object::Name("H".into()),
				Object::Name("five".into()),
				Object::Int(53),
				Object::Name("z".into()),
			]),
		);

		let mut font_dict = Dict::new();
		font_dict.insert("Subtype", Object::Name("TrueType".into()));
		font_dict.insert("BaseFont", Object::Name("JONZVR+TrebuchetMS".into()));
		font_dict.insert("FontDescriptor", Object::Dict(fd));
		font_dict.insert("Encoding", Object::Dict(enc));

		let font = PdfFont::parse(&font_dict, &xref).unwrap();
		// "HTML5 " encoded as [40, 34, 20, 25, 41, 6]
		let decoded = font.decode_string(&[40, 34, 20, 25, 41, 6]);
		let gids: Vec<u16> = decoded.iter().map(|c| c.glyph_id).collect();
		let text: String = decoded.iter().map(|c| c.unicode.as_str()).collect();
		assert_eq!(gids, vec![43, 55, 48, 47, 24, 3]);
		assert_eq!(text, "HTML5 ");

		// Case 2: Non-symbolic TrueType (`Flags 32`) with `/Differences [1 /H /T
		// /M /L /five /space]` and a `(3,1)` Windows Unicode cmap + colliding
		// `(1,0)` cmap.
		let cmap31 = build_cmap_format4(&[
			(u16::from(b' '), 10),
			(u16::from(b'5'), 11),
			(u16::from(b'H'), 12),
			(u16::from(b'L'), 13),
			(u16::from(b'M'), 14),
			(u16::from(b'T'), 15),
		]);
		let wrong_cmap10 =
			build_cmap_format0(&[(1, 90), (2, 91), (3, 92), (4, 93), (5, 94), (6, 95)]);
		let ttf_uni = build_minimal_ttf(100, &[((1, 0), wrong_cmap10), ((3, 1), cmap31)]);

		let mut fd2 = Dict::new();
		fd2.insert("Flags", Object::Int(32));
		fd2.insert("FontFile2", Object::Stream(Stream::from_bytes(Dict::new(), ttf_uni)));

		let mut enc2 = Dict::new();
		enc2.insert(
			"Differences",
			Object::Array(vec![
				Object::Int(1),
				Object::Name("H".into()),
				Object::Name("T".into()),
				Object::Name("M".into()),
				Object::Name("L".into()),
				Object::Name("five".into()),
				Object::Name("space".into()),
			]),
		);

		let mut font_dict2 = Dict::new();
		font_dict2.insert("Subtype", Object::Name("TrueType".into()));
		font_dict2.insert("BaseFont", Object::Name("CustomTT".into()));
		font_dict2.insert("FontDescriptor", Object::Dict(fd2));
		font_dict2.insert("Encoding", Object::Dict(enc2));

		let font2 = PdfFont::parse(&font_dict2, &xref).unwrap();
		let decoded2 = font2.decode_string(&[1, 2, 3, 4, 5, 6]);
		let gids2: Vec<u16> = decoded2.iter().map(|c| c.glyph_id).collect();
		let text2: String = decoded2.iter().map(|c| c.unicode.as_str()).collect();
		assert_eq!(gids2, vec![12, 15, 14, 13, 11, 10]);
		assert_eq!(text2, "HTML5 ");
		// Second call exercises the cached 256-entry simple decode table.
		let decoded2_cached = font2.decode_string(&[1, 2, 3, 4, 5, 6]);
		assert_eq!(
			decoded2_cached
				.iter()
				.map(|c| c.glyph_id)
				.collect::<Vec<_>>(),
			gids2
		);
	}

	#[test]
	fn cidfont_type2_reverse_cmap_and_adobe_cjk_fallback_without_tounicode() {
		let xref = dummy_xref();

		// Case 1: CIDFontType2 without `/ToUnicode`, with embedded SFNT `(3,1)`
		// Unicode cmap + `/CIDToGIDMap` stream.
		let cmap31 =
			build_cmap_format4(&[(u16::from(b'H'), 5), (u16::from(b'i'), 6), (u16::from(b'!'), 7)]);
		let ttf_with_cmap = build_minimal_ttf(16, &[((3, 1), cmap31)]);
		let mut fd = Dict::new();
		fd.insert("FontFile2", Object::Stream(Stream::from_bytes(Dict::new(), ttf_with_cmap)));

		// CID 1 -> GID 5 ('H'), CID 2 -> GID 6 ('i'), CID 3 -> GID 7 ('!')
		let cid_to_gid_bytes: Vec<u8> = [0u16, 5, 6, 7]
			.iter()
			.flat_map(|g| g.to_be_bytes())
			.collect();
		let mut desc_font = Dict::new();
		desc_font.insert("Subtype", Object::Name("CIDFontType2".into()));
		desc_font.insert("BaseFont", Object::Name("SubsetCID".into()));
		desc_font.insert("FontDescriptor", Object::Dict(fd));
		desc_font
			.insert("CIDToGIDMap", Object::Stream(Stream::from_bytes(Dict::new(), cid_to_gid_bytes)));

		let mut type0 = Dict::new();
		type0.insert("Subtype", Object::Name("Type0".into()));
		type0.insert("BaseFont", Object::Name("SubsetCID".into()));
		type0.insert("Encoding", Object::Name("Identity-H".into()));
		type0.insert("DescendantFonts", Object::Array(vec![Object::Dict(desc_font)]));

		let font = PdfFont::parse(&type0, &xref).unwrap();
		let decoded = font.decode_string(&[0x00, 0x01, 0x00, 0x02, 0x00, 0x03]);
		let text: String = decoded.iter().map(|c| c.unicode.as_str()).collect();
		assert_eq!(text, "Hi!");

		// Case 2: CIDFontType2 without `/ToUnicode` AND without SFNT `cmap`,
		// with `/CIDSystemInfo << /Registry (Adobe) /Ordering (Japan1) >>`
		// (mirroring `arial_unicode_en_cidfont.pdf`).
		let ttf_no_cmap = build_minimal_ttf(32, &[]);
		let mut fd2 = Dict::new();
		fd2.insert("FontFile2", Object::Stream(Stream::from_bytes(Dict::new(), ttf_no_cmap)));

		let mut csi = Dict::new();
		csi.insert("Registry", Object::String(b"Adobe".to_vec()));
		csi.insert("Ordering", Object::String(b"Japan1".to_vec()));
		csi.insert("Supplement", Object::Int(2));

		let mut desc_font2 = Dict::new();
		desc_font2.insert("Subtype", Object::Name("CIDFontType2".into()));
		desc_font2.insert("BaseFont", Object::Name("BAAAAA+ArialUnicodeMS".into()));
		desc_font2.insert("CIDSystemInfo", Object::Dict(csi));
		desc_font2.insert("FontDescriptor", Object::Dict(fd2));
		desc_font2.insert("CIDToGIDMap", Object::Name("Identity".into()));

		let mut type0_cjk = Dict::new();
		type0_cjk.insert("Subtype", Object::Name("Type0".into()));
		type0_cjk.insert("BaseFont", Object::Name("BAAAAA+ArialUnicodeMS".into()));
		type0_cjk.insert("Encoding", Object::Name("Identity-H".into()));
		type0_cjk.insert("DescendantFonts", Object::Array(vec![Object::Dict(desc_font2)]));

		let font2 = PdfFont::parse(&type0_cjk, &xref).unwrap();
		// Adobe-Japan1 CIDs: 0x0035='T', 0x0049='h', 0x004A='i', 0x0054='s'
		let decoded2 = font2.decode_string(&[0x00, 0x35, 0x00, 0x49, 0x00, 0x4a, 0x00, 0x54]);
		let text2: String = decoded2.iter().map(|c| c.unicode.as_str()).collect();
		assert_eq!(text2, "This");
	}

	#[test]
	fn predefined_unicode_cjk_cmap_maps_ascii_widths_and_surrogates() {
		let xref = dummy_xref();
		let mut csi = Dict::new();
		csi.insert("Registry", Object::String(b"Adobe".to_vec()));
		csi.insert("Ordering", Object::String(b"GB1".to_vec()));
		csi.insert("Supplement", Object::Int(0));

		// Adobe-GB1 CIDs: 34='A' (684), 45='L' (526), 74='i' (241).
		let mut desc_font = Dict::new();
		desc_font.insert("Subtype", Object::Name("CIDFontType0".into()));
		desc_font.insert("BaseFont", Object::Name("STSong-Light".into()));
		desc_font.insert("CIDSystemInfo", Object::Dict(csi));
		desc_font.insert("DW", Object::Int(1000));
		desc_font.insert(
			"W",
			Object::Array(vec![
				Object::Int(34),
				Object::Array(vec![Object::Int(684)]),
				Object::Int(45),
				Object::Array(vec![Object::Int(526)]),
				Object::Int(74),
				Object::Array(vec![Object::Int(241)]),
			]),
		);

		let mut type0 = Dict::new();
		type0.insert("Subtype", Object::Name("Type0".into()));
		type0.insert("BaseFont", Object::Name("STSong-Light".into()));
		type0.insert("Encoding", Object::Name("UniGB-UTF16-H".into()));
		type0.insert("DescendantFonts", Object::Array(vec![Object::Dict(desc_font.clone())]));

		let font = PdfFont::parse(&type0, &xref).unwrap();
		assert_eq!(font.fallback().family, FallbackFamily::Serif);

		// UTF-16BE: "LiA中𠀀" (including surrogate pair D840 DC00 for U+20000).
		let bytes = [0x00, b'L', 0x00, b'i', 0x00, b'A', 0x4e, 0x2d, 0xd8, 0x40, 0xdc, 0x00];
		let decoded = font.decode_string(&bytes);
		let text: String = decoded.iter().map(|c| c.unicode.as_str()).collect();
		assert_eq!(text, "LiA中\u{20000}");
		assert_eq!(decoded[4].code, 0xd840_dc00);
		assert!((decoded[0].width_em - 0.526).abs() < 1e-4);
		assert!((decoded[1].width_em - 0.241).abs() < 1e-4);
		assert!((decoded[2].width_em - 0.684).abs() < 1e-4);
		assert!((decoded[3].width_em - 1.0).abs() < 1e-4);
		assert!((decoded[4].width_em - 1.0).abs() < 1e-4);

		// Explicit /ToUnicode keyed by the packed 4-byte UTF-16BE code <D840DC87>
		// must take precedence over the surrogate fallback.
		let tu_cmap = b"3 begincodespacerange\n<0000> <D7FF>\n<E000> <FFFF>\n<D800DC00> <DBFFDFFF>\nendcodespacerange\n1 beginbfchar\n<D840DC87> <0041>\nendbfchar\n";
		let mut type0_tu = type0.clone();
		type0_tu.insert(
			"ToUnicode",
			Object::Stream(crate::object::Stream {
				dict:   Dict::new(),
				data:   Arc::from(tu_cmap.as_slice()),
				offset: 0,
				len:    tu_cmap.len(),
			}),
		);
		let font_tu = PdfFont::parse(&type0_tu, &xref).unwrap();
		let tu_decoded = font_tu.decode_string(&[0xd8, 0x40, 0xdc, 0x87]);
		assert_eq!(tu_decoded.len(), 1);
		assert_eq!(tu_decoded[0].unicode, "A");

		// Truncated UTF-32BE bytes (<000041>) must be consumed by recovery
		// without manufacturing 'A' or applying CID 34's `/W` width.
		let mut utf32_type0 = type0.clone();
		utf32_type0.insert("Encoding", Object::Name("UniGB-UTF32-H".into()));
		let utf32_font = PdfFont::parse(&utf32_type0, &xref).unwrap();
		let trunc = utf32_font.decode_string(&[0x00, 0x00, 0x00, b'A', 0x00, 0x00, b'A']);
		assert_eq!(trunc.len(), 2);
		assert_eq!(trunc[0].unicode, "A");
		assert!((trunc[0].width_em - 0.684).abs() < 1e-4);
		assert_eq!(trunc[1].unicode, "");
		assert!((trunc[1].width_em - 1.0).abs() < 1e-4);

		// Zero horizontal default width (/DW 0) for an unmapped predefined code
		// (e.g. combining accent U+0301) must be preserved.
		let mut desc_zero = desc_font;
		desc_zero.insert("DW", Object::Int(0));
		let mut horiz_zero_dict = type0;
		horiz_zero_dict.insert("DescendantFonts", Object::Array(vec![Object::Dict(desc_zero)]));
		let horiz_zero = PdfFont::parse(&horiz_zero_dict, &xref).unwrap();
		let hz = horiz_zero.decode_string(&[0x03, 0x01]);
		assert!(hz[0].width_em.abs() < 1e-4);
	}

	#[test]
	fn predefined_legacy_cjk_cmaps_decode_mixed_ascii_and_multibyte() {
		let xref = dummy_xref();
		let make_font = |base: &str, encoding: &str, w: Vec<Object>| {
			let mut desc_font = Dict::new();
			desc_font.insert("Subtype", Object::Name("CIDFontType0".into()));
			desc_font.insert("BaseFont", Object::Name(base.into()));
			desc_font.insert("DW", Object::Int(1000));
			if !w.is_empty() {
				desc_font.insert("W", Object::Array(w));
			}
			let mut type0 = Dict::new();
			type0.insert("Subtype", Object::Name("Type0".into()));
			type0.insert("BaseFont", Object::Name(base.into()));
			type0.insert("Encoding", Object::Name(encoding.into()));
			type0.insert("DescendantFonts", Object::Array(vec![Object::Dict(desc_font)]));
			PdfFont::parse(&type0, &xref).unwrap()
		};

		// GBK-EUC-H: Adobe-GB1 maps 0x20 -> CID 7716 and 0x21..=0x7E -> 814..=907
		// ('A' -> 846).
		let gbk = make_font("SimSun", "GBK-EUC-H", vec![
			Object::Int(846),
			Object::Array(vec![Object::Int(500)]),
			Object::Int(7716),
			Object::Array(vec![Object::Int(500)]),
		]);
		assert_eq!(gbk.fallback().family, FallbackFamily::Serif);
		let gbk_decoded = gbk.decode_string(&[b'A', b' ', 0xd6, 0xd0, 0xce, 0xc4, b' ', b'B']);
		let gbk_text: String = gbk_decoded.iter().map(|c| c.unicode.as_str()).collect();
		assert_eq!(gbk_text, "A 中文 B");
		assert!((gbk_decoded[0].width_em - 0.500).abs() < 1e-4);
		assert!(gbk_decoded[1].is_space);
		assert!((gbk_decoded[1].width_em - 0.500).abs() < 1e-4);
		assert!((gbk_decoded[2].width_em - 1.0).abs() < 1e-4);

		// GBK2K-H: Adobe-GB1 proportional 0x20..=0x7E -> CID 1..=95 ('A' -> 34).
		let gbk2k = make_font("STSong-Light", "GBK2K-H", vec![
			Object::Int(1),
			Object::Array(vec![Object::Int(207)]),
			Object::Int(34),
			Object::Array(vec![Object::Int(684)]),
		]);
		let gbk2k_decoded = gbk2k.decode_string(b"A ");
		assert!((gbk2k_decoded[0].width_em - 0.684).abs() < 1e-4);
		assert!((gbk2k_decoded[1].width_em - 0.207).abs() < 1e-4);

		// GB-EUC-H has two-byte codespace <A1A1>..<FEFE> (distinct from GBK-EUC-H
		// <8140>..<FEFE>): out-of-codespace 0x81 recovers cleanly before 'A'.
		let gb_euc = make_font("SimSun", "GB-EUC-H", vec![
			Object::Int(846),
			Object::Array(vec![Object::Int(500)]),
		]);
		let gb_euc_decoded = gb_euc.decode_string(&[0x81, b'A']);
		assert_eq!(gb_euc_decoded.len(), 2);
		assert_eq!(gb_euc_decoded[0].unicode, "");
		assert!((gb_euc_decoded[0].width_em - 1.0).abs() < 1e-4);
		assert_eq!(gb_euc_decoded[1].unicode, "A");
		assert!((gb_euc_decoded[1].width_em - 0.5).abs() < 1e-4);

		// 90ms-RKSJ-H (Shift-JIS): 0x20..=0x7D -> 231..=324 ('A' -> 264), 0x7E ->
		// 631, 0xA0..=0xDF -> 326..=389 (0xA0 half-width blank -> 326, 0xB1 'ｱ'
		// -> 343).
		let sjis = make_font("HeiseiMin-W3", "90ms-RKSJ-H", vec![
			Object::Int(264),
			Object::Array(vec![Object::Int(500)]),
			Object::Int(326),
			Object::Array(vec![Object::Int(500)]),
			Object::Int(343),
			Object::Array(vec![Object::Int(500)]),
			Object::Int(631),
			Object::Array(vec![Object::Int(500)]),
		]);
		assert_eq!(sjis.fallback().family, FallbackFamily::Serif);
		let sjis_decoded = sjis.decode_string(&[b'A', b'~', 0x93, 0xfa, 0x96, 0x7b, 0xa0, 0xb1]);
		let sjis_text: String = sjis_decoded.iter().map(|c| c.unicode.as_str()).collect();
		assert_eq!(sjis_text, "A~日本 ｱ");
		assert!((sjis_decoded[0].width_em - 0.5).abs() < 1e-4);
		assert!((sjis_decoded[1].width_em - 0.5).abs() < 1e-4);
		assert!((sjis_decoded[2].width_em - 1.0).abs() < 1e-4);
		assert!(!sjis_decoded[4].is_space);
		assert!((sjis_decoded[4].width_em - 0.5).abs() < 1e-4);
		assert!((sjis_decoded[5].width_em - 0.5).abs() < 1e-4);

		// EUC-H <8EA0> -> CID 326 half-width blank next to <8EB1> 'ｱ'.
		let euc_jp = make_font("HeiseiMin-W3", "EUC-H", vec![
			Object::Int(326),
			Object::Array(vec![Object::Int(500)]),
			Object::Int(343),
			Object::Array(vec![Object::Int(500)]),
		]);
		let euc_jp_decoded = euc_jp.decode_string(&[0x8e, 0xa0, 0x8e, 0xb1]);
		let euc_jp_text: String = euc_jp_decoded.iter().map(|c| c.unicode.as_str()).collect();
		assert_eq!(euc_jp_text, " ｱ");
		assert!((euc_jp_decoded[0].width_em - 0.5).abs() < 1e-4);
		assert!((euc_jp_decoded[1].width_em - 0.5).abs() < 1e-4);

		// ETen-B5-H (Big5): Adobe-CNS1 maps 0x20..=0x7E -> CID 13648..=13742 (' '
		// -> 13648, '1' -> 13665).
		let big5 = make_font("MSung-Light", "ETen-B5-H", vec![
			Object::Int(13648),
			Object::Array(vec![Object::Int(500)]),
			Object::Int(13665),
			Object::Array(vec![Object::Int(500)]),
		]);
		assert_eq!(big5.fallback().family, FallbackFamily::Serif);
		let big5_decoded = big5.decode_string(&[0xc1, 0x63, 0xc5, 0xe9, b' ', b'1']);
		let big5_text: String = big5_decoded.iter().map(|c| c.unicode.as_str()).collect();
		assert_eq!(big5_text, "繁體 1");
		assert!((big5_decoded[0].width_em - 1.0).abs() < 1e-4);
		assert!((big5_decoded[2].width_em - 0.5).abs() < 1e-4);
		assert!((big5_decoded[3].width_em - 0.5).abs() < 1e-4);

		// KSC-EUC-H: Adobe-Korea1 maps 0x20..=0x7E -> CID 8094..=8188 ('1' ->
		// 8111).
		let ksc_euc = make_font("Batang", "KSC-EUC-H", vec![
			Object::Int(8111),
			Object::Array(vec![Object::Int(500)]),
		]);
		assert_eq!(ksc_euc.fallback().family, FallbackFamily::Serif);
		let ksc_decoded = ksc_euc.decode_string(&[0xc7, 0xd1, 0xb1, 0xdb, b'1']);
		let ksc_text: String = ksc_decoded.iter().map(|c| c.unicode.as_str()).collect();
		assert_eq!(ksc_text, "한글1");
		assert!((ksc_decoded[0].width_em - 1.0).abs() < 1e-4);
		assert!((ksc_decoded[2].width_em - 0.5).abs() < 1e-4);

		// KSCms-UHC-H: Adobe-Korea1 proportional maps 0x20..=0x7E -> CID 1..=95
		// ('1' -> 18).
		let uhc = make_font("Batang", "KSCms-UHC-H", vec![
			Object::Int(18),
			Object::Array(vec![Object::Int(540)]),
		]);
		let uhc_decoded = uhc.decode_string(&[0xc7, 0xd1, 0xb1, 0xdb, b'1']);
		let uhc_text: String = uhc_decoded.iter().map(|c| c.unicode.as_str()).collect();
		assert_eq!(uhc_text, "한글1");
		assert!((uhc_decoded[2].width_em - 0.540).abs() < 1e-4);

		// UniJIS-UTF16-H: '\' (0x5C) -> CID 97, '|' (0x7C) -> CID 99, '~' (0x7E)
		// -> CID 100, half-width katakana 'ｱ' (0xFF71) -> CID 343.
		let unijis = make_font("HeiseiMin-W3", "UniJIS-UTF16-H", vec![
			Object::Int(97),
			Object::Array(vec![Object::Int(310)]),
			Object::Int(99),
			Object::Array(vec![Object::Int(280)]),
			Object::Int(100),
			Object::Array(vec![Object::Int(580)]),
			Object::Int(343),
			Object::Array(vec![Object::Int(500)]),
		]);
		let unijis_decoded = unijis.decode_string(&[0x00, b'\\', 0x00, b'|', 0x00, b'~', 0xff, 0x71]);
		let unijis_text: String = unijis_decoded.iter().map(|c| c.unicode.as_str()).collect();
		assert_eq!(unijis_text, "\\|~ｱ");
		assert!((unijis_decoded[0].width_em - 0.310).abs() < 1e-4);
		assert!((unijis_decoded[1].width_em - 0.280).abs() < 1e-4);
		assert!((unijis_decoded[2].width_em - 0.580).abs() < 1e-4);
		assert!((unijis_decoded[3].width_em - 0.500).abs() < 1e-4);

		// Japanese CMap ASCII exceptions: 90ms-RKSJ-H maps 0x5C -> '¥' and 0x7E
		// -> '~', while RKSJ-H maps 0x5C -> '¥' and 0x7E -> '‾'.
		let sjis_exc: String = sjis
			.decode_string(&[0x5c, 0x7e])
			.iter()
			.map(|c| c.unicode.as_str())
			.collect();
		assert_eq!(sjis_exc, "¥~");
		let rksj = make_font("HeiseiMin-W3", "RKSJ-H", vec![]);
		let rksj_exc: String = rksj
			.decode_string(&[0x5c, 0x7e])
			.iter()
			.map(|c| c.unicode.as_str())
			.collect();
		assert_eq!(rksj_exc, "¥‾");

		// Mac KSCpc-EUC-H: 0x81 is 1-byte '₩' (CID 96); KS X 1001 <C7D1> decodes
		// as '한'; Mac extension <A141> (CID 8191) must stay unmapped instead of
		// decoding as Windows UHC Hangul U+C8A5 ('좥').
		let ksc_pc = make_font("Batang", "KSCpc-EUC-H", vec![
			Object::Int(96),
			Object::Array(vec![Object::Int(750)]),
		]);
		let ksc_pc_decoded = ksc_pc.decode_string(&[0x81, 0xc7, 0xd1, 0xa1, 0x41, b'A']);
		assert_eq!(ksc_pc_decoded.len(), 4);
		assert_eq!(ksc_pc_decoded[0].unicode, "₩");
		assert!((ksc_pc_decoded[0].width_em - 0.750).abs() < 1e-4);
		assert_eq!(ksc_pc_decoded[1].unicode, "한");
		assert_eq!(ksc_pc_decoded[2].unicode, "");
		assert_eq!(ksc_pc_decoded[3].unicode, "A");

		// Malformed multibyte recovery (§9.7.6.3): GBK-EUC-H [0x81, 0x20, b'A']
		// consumes 0x81 0x20 as a 2-byte invalid sequence rather than treating
		// 0x20 as an ASCII space with Tw or leaking a space into extracted text.
		let malformed = gbk.decode_string(&[0x81, 0x20, b'A']);
		assert_eq!(malformed.len(), 2);
		assert!(!malformed[0].is_space);
		assert_eq!(malformed[0].unicode, "");
		assert_eq!(malformed[1].unicode, "A");

		// SamsungSans / SamsungOne must not false-match MSung as Serif.
		let samsung = make_font("SamsungSans", "Identity-H", vec![]);
		assert_eq!(samsung.fallback().family, FallbackFamily::Sans);
		let subset_msung = make_font("ABCDEF+MSung-Light", "ETen-B5-H", vec![]);
		assert_eq!(subset_msung.fallback().family, FallbackFamily::Serif);

		// Vertical predefined Unicode CMaps keep deriving text from the code
		// (non-embedded vertical Japanese would otherwise render blank).
		let unijis_v = make_font("KozMinPr6N-Regular", "UniJIS-UTF16-V", vec![]);
		let unijis_v_text: String = unijis_v
			.decode_string(&[0x30, 0x42, 0xd8, 0x40, 0xdc, 0x00])
			.iter()
			.map(|c| c.unicode.as_str())
			.collect();
		assert_eq!(unijis_v_text, "あ\u{20000}");
		let unigb_v = make_font("STSong-Light", "UniGB-UCS2-V", vec![]);
		let unigb_v_text: String = unigb_v
			.decode_string(&[0x4e, 0x2d])
			.iter()
			.map(|c| c.unicode.as_str())
			.collect();
		assert_eq!(unigb_v_text, "中");
	}
}
