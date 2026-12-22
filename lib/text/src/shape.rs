//! harfrust shaping with a result cache keyed by (text, instance, size,
//! features).

use std::{
	hash::{Hash, Hasher},
	ops::Range,
};

use harfrust::{
	Direction, Feature, ShapeOptions, ShapePlan, Tag, UnicodeBuffer, font::FontFuncs, script,
};
use smallvec::SmallVec;
use stencil_css::values::Ligatures;
use stencil_hash::HashMap;
use unicode_bidi::{BidiClass, BidiInfo, Level, bidi_class};
use unicode_vo::{Orientation, char_orientation};

use crate::{
	backend::Advances,
	fonts::{FontSystem, Kerning, SizeCache, TextStyle},
};

/// Enable `tnum` (`font-variant-numeric: tabular-nums`).
const TABULAR_NUMS: u8 = 1;
/// Shape right to left; glyphs come out in visual order with clusters
/// descending.
const RIGHT_TO_LEFT: u8 = 2;
/// Enable `smcp` (`font-variant-caps: small-caps`).
const SMALL_CAPS: u8 = 4;
/// Use the font's vertical advances, origins and substitutions.
const TOP_TO_BOTTOM: u8 = 8;
/// Read advances and positioning from font tables rather than a platform
/// scaler.
const FONT_UNITS: u8 = 16;
/// Turn off optional pair kerning (`font-kerning: none`).
const NO_KERNING: u8 = 32;
/// Explicitly enable vertical pair kerning (`vkrn`).
const VERTICAL_KERNING: u8 = 64;

/// Resolved OpenType settings and shaper mode, shared by both cache keys.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Shaping {
	flags:     u8,
	ligatures: Ligatures,
}

impl Shaping {
	pub(crate) fn new(style: &TextStyle) -> Self {
		let mut flags = 0;
		if style.tabular_nums {
			flags |= TABULAR_NUMS;
		}
		if style.small_caps {
			flags |= SMALL_CAPS;
		}
		// Nonzero letter-spacing suppresses optional ligatures unless the
		// author explicitly enables the group. Required shaping is untouched.
		let ligatures = if style.letter_spacing == 0.0 {
			style.ligatures
		} else {
			style.ligatures.with_defaults(Ligatures::NONE)
		};
		Self { flags, ligatures }
	}

	pub(crate) fn for_run(mut self, kerning: Kerning, upright: bool, rtl: bool) -> Self {
		self.flags |= match (kerning, upright) {
			(Kerning::None, _) => NO_KERNING,
			(Kerning::Normal, true) => VERTICAL_KERNING,
			_ => 0,
		};
		if rtl {
			self.flags |= RIGHT_TO_LEFT;
		}
		self
	}

	fn upright(mut self) -> Self {
		self.flags = (self.flags & !RIGHT_TO_LEFT) | TOP_TO_BOTTOM | FONT_UNITS;
		self
	}
}

/// Entries kept across both cache generations; the current one rotates at half.
const MAX_ENTRIES: usize = 16_384;
/// Bound the text and glyph buffers too. A few hundred long, unbroken
/// lines can otherwise cost more than thousands of labels. Generations
/// rotate at half the budget, but a single long run may borrow the rest.
const MAX_PAYLOAD: usize = 16 * 1024 * 1024;

/// `harfrust` retains both input and output arrays on `clear`. Keep the
/// scratch space for ordinary runs, not a pasted file's longest line.
const MAX_BUFFER_LEN: usize = 64 * 1024;

/// One shaped glyph in CSS px.
#[derive(Clone, Copy, Debug)]
pub struct ShapedGlyph {
	/// Glyph id.
	pub glyph:    u16,
	/// Byte offset of the glyph's cluster in the shaped text.
	pub cluster:  u32,
	/// Horizontal advance.
	pub advance:  f32,
	/// Horizontal offset from the pen.
	pub x_offset: f32,
	/// Vertical offset from the baseline, y down.
	pub y_offset: f32,
}

/// A cached shaping result.
struct Entry {
	/// Shaped text.
	text:   Box<str>,
	/// Font instance id.
	font:   u32,
	/// Size bits.
	size:   u32,
	/// OpenType settings and shaper mode.
	mode:   Shaping,
	/// Result.
	glyphs: Box<[ShapedGlyph]>,
}

impl Entry {
	fn payload(&self) -> usize {
		self.text.len() + std::mem::size_of_val(&*self.glyphs)
	}
}

/// Shaping results plus reusable harfrust state.
#[derive(Default)]
pub struct ShapeCache {
	/// Current generation by hash of the key; collisions resolved by comparing
	/// keys.
	entries:        HashMap<u64, SmallVec<[Entry; 1]>>,
	/// Number of entries in `entries`.
	len:            usize,
	/// Text and glyph bytes in `entries`. Promotions count as insertions.
	bytes:          usize,
	/// Previous generation; hits move back into `entries`.
	previous:       HashMap<u64, SmallVec<[Entry; 1]>>,
	/// Payload still owned by the previous generation.
	previous_bytes: usize,
	/// Reused input buffer.
	buffer:         Option<UnicodeBuffer>,
	/// Backend advances by (instance, size bits).
	advances:       SizeCache<Advances>,
	/// Shape plans by (instance, script, shaping mode).
	plans:          HashMap<(u32, Option<harfrust::Script>, Shaping), ShapePlan>,
	/// Whether each face's lookups never involve the space glyph, by face
	/// ([`crate::spaces::isolated`]): its runs shape word by word.
	isolated:       HashMap<u32, bool>,

	/// Writable glyph storage for paragraph layout.
	pub(crate) scratch: Vec<ShapedGlyph>,
	/// Fallback chain reused across paragraphs.
	pub(crate) chain:   Vec<crate::fonts::Resolved>,
	/// Processed byte boundaries needed only while preparing a paragraph.
	pub(crate) starts:  Vec<u32>,
}

impl ShapeCache {
	/// Adds `entry`, retiring the current generation at either limit.
	fn insert(&mut self, hash: u64, entry: Entry) {
		let bytes = entry.payload();
		if self.len >= MAX_ENTRIES / 2 || self.bytes + bytes > MAX_PAYLOAD / 2 {
			self.previous = std::mem::take(&mut self.entries);
			self.previous_bytes = self.bytes;
			self.len = 0;
			self.bytes = 0;
		}
		if self.previous_bytes + self.bytes + bytes > MAX_PAYLOAD {
			self.previous.clear();
			self.previous_bytes = 0;
		}
		self.entries.entry(hash).or_default().push(entry);
		self.len += 1;
		self.bytes += bytes;
	}

	/// Visit a hit in place. Only a miss returns a hash for insertion, so
	/// the text is hashed once even when the caller needs writable glyphs.
	fn lookup(
		&mut self,
		font: u32,
		size: f32,
		mode: Shaping,
		text: &str,
		hit: impl FnOnce(&[ShapedGlyph]),
	) -> Option<u64> {
		let hash = {
			let mut hasher = stencil_hash::hasher();
			text.hash(&mut hasher);
			font.hash(&mut hasher);
			size.to_bits().hash(&mut hasher);
			mode.hash(&mut hasher);
			hasher.finish()
		};
		let matches = |e: &Entry| {
			e.font == font && e.size == size.to_bits() && e.mode == mode && &*e.text == text
		};
		if let Some(entry) = self
			.entries
			.get(&hash)
			.and_then(|entries| entries.iter().find(|e| matches(e)))
		{
			hit(&entry.glyphs);
			return None;
		}
		if let Some(entries) = self.previous.get_mut(&hash)
			&& let Some(at) = entries.iter().position(matches)
		{
			let entry = entries.swap_remove(at);
			self.previous_bytes -= entry.payload();
			if entries.is_empty() {
				self.previous.remove(&hash);
			}
			hit(&entry.glyphs);
			self.insert(hash, entry);
			return None;
		}
		Some(hash)
	}
}

impl FontSystem {
	/// Appends the glyphs of `text` shaped with instance `font` at `size` CSS
	/// px; clusters are byte offsets into `text`.
	pub(crate) fn shape(
		&mut self,
		font: u32,
		size: f32,
		mode: Shaping,
		text: &str,
		out: &mut Vec<ShapedGlyph>,
	) {
		if size.is_nan() || size <= 0.0 {
			// A 0px font (`font-size: 0` hiding a label) is 0 wide. CoreText
			// reads size 0 as "keep the font's own size" (12pt), so shape at
			// 1px for the glyphs and clusters, and take every advance away.
			let start = out.len();
			self.shape(font, 1.0, mode, text, out);
			for glyph in &mut out[start..] {
				glyph.advance = 0.0;
				glyph.x_offset = 0.0;
				glyph.y_offset = 0.0;
			}
			return;
		}
		if let Some(hash) = self
			.shaping
			.lookup(font, size, mode, text, |glyphs| out.extend_from_slice(glyphs))
		{
			self.shape_miss(hash, font, size, mode, text, out);
		}
	}

	/// Horizontal layout can consume cached glyphs directly. Only misses and
	/// zero-size shaping need a writable buffer.
	pub(crate) fn with_horizontal_glyphs(
		&mut self,
		font: u32,
		size: f32,
		mode: Shaping,
		text: &str,
		scratch: &mut Vec<ShapedGlyph>,
		mut consume: impl FnMut(&[ShapedGlyph]),
	) {
		scratch.clear();
		if size > 0.0 {
			let Some(hash) = self.shaping.lookup(font, size, mode, text, &mut consume) else {
				return;
			};
			self.shape_miss(hash, font, size, mode, text, scratch);
		} else {
			self.shape(font, size, mode, text, scratch);
		}
		consume(scratch);
	}

	fn shape_miss(
		&mut self,
		hash: u64,
		font: u32,
		size: f32,
		mode: Shaping,
		text: &str,
		out: &mut Vec<ShapedGlyph>,
	) {
		if self.shape_words(font, size, mode, text, out) {
			return;
		}
		let start = out.len();
		self.shape_with_context(font, size, mode, text, ("", ""), out);
		let glyphs = &out[start..];
		if text.len() + std::mem::size_of_val(glyphs) <= MAX_PAYLOAD {
			self.shaping.insert(hash, Entry {
				text: text.into(),
				font,
				size: size.to_bits(),
				mode,
				glyphs: glyphs.into(),
			});
		}
	}

	/// Appends the glyphs of `text` shaped a word at a time, each word with the
	/// spaces after it, through the cache, as Blink's word cache does: a
	/// paragraph of words seen before shapes nothing. Only where that gives
	/// the glyphs shaping `text` whole does: left-to-right horizontal text
	/// in a face whose lookups never involve the space glyph
	/// ([`crate::spaces::isolated`]), of printable ASCII and precomposed
	/// Latin letters ([`latin`]) whose every word has a letter, so each word
	/// takes the run's script (Latin) and the run's shape plan. Returns
	/// whether it did.
	fn shape_words(
		&mut self,
		font: u32,
		size: f32,
		mode: Shaping,
		text: &str,
		out: &mut Vec<ShapedGlyph>,
	) -> bool {
		if mode.flags & (RIGHT_TO_LEFT | TOP_TO_BOTTOM) != 0 {
			return false;
		}
		if !text.chars().all(latin) {
			return false;
		}
		let bytes = text.as_bytes();
		let mut words: SmallVec<[Range<usize>; 16]> = SmallVec::new();
		let mut start = 0;
		for at in 1..bytes.len() {
			if bytes[at - 1] == b' ' && bytes[at] != b' ' {
				words.push(start..at);
				start = at;
			}
		}
		words.push(start..bytes.len());
		if words.len() < 2
			|| !words
				.iter()
				.all(|word| text[word.clone()].chars().any(char::is_alphabetic))
		{
			return false;
		}
		let face = self.fonts[font as usize].face;
		let faces = &self.faces;
		let isolated = *self.shaping.isolated.entry(face).or_insert_with(|| {
			let face = &faces[face as usize];
			skrifa::FontRef::from_index(&face.data, face.index)
				.is_ok_and(|font| crate::spaces::isolated(&font))
		});
		if !isolated {
			return false;
		}
		// Reserve once for the assembled Latin run, not for cache hits that
		// layout can read directly or for each word as it is appended.
		out.reserve(text.len().min(1024));
		for word in words {
			let at = out.len();
			self.shape(font, size, mode, &text[word.clone()], out);
			for glyph in &mut out[at..] {
				glyph.cluster += word.start as u32;
			}
		}
		true
	}

	/// Shapes each range of a single unbroken vector line, in bidi visual
	/// order. The callback receives the style index, font instance, upright
	/// orientation and each glyph, whose cluster indexes the original text.
	/// Rotation and authored positioning can then be applied to entire clusters.
	pub fn shape_vector_line(
		&mut self,
		text: &str,
		spans: &[(Range<usize>, TextStyle)],
		rtl: bool,
		vertical: bool,
		mut glyph: impl FnMut(usize, u32, bool, ShapedGlyph),
	) {
		let mut chain = Vec::new();
		let mut units = Vec::<(Range<usize>, u32, bool)>::new();
		let mut shaped = Vec::new();
		let mut shape_visual_run = |visual: Range<usize>, rtl: bool| {
			let first = spans.partition_point(|(range, ..)| range.end <= visual.start);
			let end = first + spans[first..].partition_point(|(range, ..)| range.start < visual.end);
			let mut shape_span = |group: Range<usize>| {
				let (range, style) = &spans[group.start];
				let start = range.start.max(visual.start);
				let end = spans[group.end - 1].0.end.min(visual.end);
				if start >= end || style.size <= 0.0 || !style.size.is_finite() {
					return;
				}
				self.resolve_chain(style, &mut chain);
				units.clear();
				let mut last = None;
				for (offset, cluster) in xutf::grapheme_indices_str(&text[start..end]) {
					let at = start + offset;
					let end = at + cluster.len();
					let upright = vertical && upright_cluster(cluster, &text[visual.start..at]);
					let matched = self.face_for_cluster(&chain, cluster, style, true);
					let font = match last {
						Some((previous, font)) if previous == matched => font,
						_ => {
							let font = self.instance(matched, style);
							last = Some((matched, font));
							font
						},
					};
					if let Some((range, previous, orientation)) = units.last_mut()
						&& *previous == font
						&& *orientation == upright
					{
						range.end = end;
					} else {
						units.push((at..end, font, upright));
					}
				}
				let shaping = Shaping::new(style);
				let mut shape_unit = |(range, font, upright): &(Range<usize>, u32, bool)| {
					let mut mode = shaping.for_run(style.kerning, *upright, rtl);
					if *upright {
						mode = mode.upright();
					} else {
						mode.flags |= FONT_UNITS;
					}
					shaped.clear();
					let context = (&text[visual.start..range.start], &text[range.end..visual.end]);
					if context.0.is_empty() && context.1.is_empty() {
						self.shape(*font, style.size, mode, &text[range.clone()], &mut shaped);
					} else {
						self.shape_with_context(
							*font,
							style.size,
							mode,
							&text[range.clone()],
							context,
							&mut shaped,
						);
					}
					if *upright && rtl {
						shaped.reverse();
						for cluster in shaped.chunk_by_mut(|a, b| a.cluster == b.cluster) {
							cluster.reverse();
						}
					}
					for &g in &shaped {
						let cluster = range.start + g.cluster as usize;
						let index = group.start
							+ spans[group.clone()].partition_point(|(range, ..)| range.end <= cluster);
						glyph(index, *font, *upright, ShapedGlyph { cluster: cluster as u32, ..g });
					}
				};
				if rtl {
					units.iter().rev().for_each(&mut shape_unit);
				} else {
					units.iter().for_each(&mut shape_unit);
				}
			};
			// A paint-only tspan boundary does not break kerning, ligatures, or
			// grapheme fallback. Paint still comes from the cluster's first
			// scalar.
			let same_face = |a: usize, b: usize| spans[a].1 == spans[b].1;
			if rtl {
				let mut next = end;
				while next > first {
					let mut start = next - 1;
					while start > first && same_face(start - 1, start) {
						start -= 1;
					}
					shape_span(start..next);
					next = start;
				}
			} else {
				let mut start = first;
				while start < end {
					let mut next = start + 1;
					while next < end && same_face(start, next) {
						next += 1;
					}
					shape_span(start..next);
					start = next;
				}
			}
		};
		if text.is_ascii() && (!rtl || text.bytes().all(|b| b.is_ascii_alphanumeric())) {
			shape_visual_run(0..text.len(), false);
		} else {
			let bidi = BidiInfo::new(text, Some(if rtl { Level::rtl() } else { Level::ltr() }));
			for para in &bidi.paragraphs {
				let (levels, runs) = bidi.visual_runs(para, para.range.clone());
				for range in runs {
					let rtl = levels[range.start].is_rtl();
					shape_visual_run(range, rtl);
				}
			}
		}
	}

	/// Shapes with OpenType vertical advances and origins. Keep glyphs of
	/// each cluster together when its surrounding bidi run reads backward.
	pub(crate) fn shape_upright(
		&mut self,
		font: u32,
		size: f32,
		mode: Shaping,
		text: &str,
		out: &mut Vec<ShapedGlyph>,
	) {
		let start = out.len();
		self.shape(font, size, mode.upright(), text, out);
		if mode.flags & RIGHT_TO_LEFT != 0 {
			out[start..].reverse();
			for cluster in out[start..].chunk_by_mut(|a, b| a.cluster == b.cluster) {
				cluster.reverse();
			}
		}
	}

	fn shape_with_context(
		&mut self,
		font: u32,
		size: f32,
		mode: Shaping,
		text: &str,
		context: (&str, &str),
		out: &mut Vec<ShapedGlyph>,
	) {
		let _span = tracing::trace_span!("shape", id = font, bytes = text.len()).entered();
		let key = (font, size.to_bits());
		let Shaping { flags, ligatures } = mode;
		let vertical = flags & TOP_TO_BOTTOM != 0;
		let instance = &self.fonts[font as usize];
		let advances = if flags & FONT_UNITS != 0 {
			None
		} else {
			self.shaping.advances.get_or_insert_with(key, || {
				Advances::new(&mut self.faces[instance.face as usize], instance, size)
			})
		};
		let face = &self.faces[instance.face as usize];
		let mut funcs = advances.map(|advances| advances.funcs(face, instance));
		let font_ref = match harfrust::FontRef::from_index(&face.data, face.index) {
			Ok(font_ref) => font_ref,
			Err(error) => {
				tracing::debug!(id = font, error = %error, "cannot parse font for shaping");
				return;
			},
		};
		let shaper = face
			.shaper
			.shaper(&font_ref)
			.instance(Some(&instance.shaper))
			.build();
		let direction = if vertical {
			Direction::TopToBottom
		} else if flags & RIGHT_TO_LEFT != 0 {
			Direction::RightToLeft
		} else {
			Direction::LeftToRight
		};
		let mut buffer = self.shaping.buffer.take().unwrap_or_default();
		buffer.push_str(text);
		if !context.0.is_empty() {
			buffer.set_pre_context(context.0);
		}
		if !context.1.is_empty() {
			buffer.set_post_context(context.1);
		}
		buffer.set_direction(direction);
		buffer.guess_segment_properties();
		let script = Some(buffer.script()).filter(|&s| s != script::UNKNOWN);
		// Two variant flags, five optional ligature tags and at most one
		// kerning setting fit inline.
		let mut features: SmallVec<[Feature; 8]> = SmallVec::new();
		if flags & TABULAR_NUMS != 0 {
			features.push(Feature::new(Tag::new(b"tnum"), 1, ..));
		}
		if flags & SMALL_CAPS != 0 {
			features.push(Feature::new(Tag::new(b"smcp"), 1, ..));
		}
		if ligatures.bits() != 0 {
			features.extend(
				ligatures
					.features()
					.map(|(tag, value)| Feature::new(Tag::new(&tag), value, ..)),
			);
		}
		if flags & NO_KERNING != 0 {
			// Required script shaping (such as Arabic joining and mark placement)
			// uses other features, not optional pair kerning.
			let tag = if vertical { b"vkrn" } else { b"kern" };
			features.push(Feature::new(Tag::new(tag), 0, ..));
		} else if flags & VERTICAL_KERNING != 0 {
			features.push(Feature::new(Tag::new(b"vkrn"), 1, ..));
		}
		let plan = self
			.shaping
			.plans
			.entry((font, script, mode))
			.or_insert_with(|| ShapePlan::new(&shaper, direction, script, None, &features));
		// Blink shapes at 16.16 fixed-point scale with backend advances.
		// For vertical text HarfRust reads the font's vmtx and vertical origin.
		let scale = (f64::from(size) * 65536.0).trunc() as i32;
		let options = ShapeOptions::new()
			.plan(Some(&*plan))
			.features(&features)
			.point_size(Some(size))
			.scale(funcs.is_some().then_some(scale))
			.font_funcs(funcs.as_mut().map(|funcs| funcs as &mut dyn FontFuncs));
		let glyphs = shaper.shape(buffer, options);
		let unit = if funcs.is_some() {
			1.0 / 65536.0
		} else {
			f64::from(size) / f64::from(face.upem)
		};
		let px = |value: i32| (f64::from(value) * unit) as f32;
		out.extend(
			glyphs
				.glyph_infos()
				.iter()
				.zip(glyphs.glyph_positions())
				.map(|(info, pos)| ShapedGlyph {
					glyph:    info.glyph_id as u16,
					cluster:  info.cluster,
					advance:  if vertical {
						-px(pos.y_advance)
					} else {
						px(pos.x_advance)
					},
					x_offset: px(pos.x_offset),
					y_offset: -px(pos.y_offset),
				}),
		);
		if text.len() <= MAX_BUFFER_LEN && glyphs.glyph_infos().len() <= MAX_BUFFER_LEN {
			self.shaping.buffer = Some(glyphs.clear());
		}
	}
}

/// Whether `c` is printable ASCII or a precomposed letter of the Latin-1
/// Supplement and Latin Extended-A and -B blocks: Latin script or common
/// punctuation, digits and symbols, none combining, none joining.
pub const fn latin(c: char) -> bool {
	matches!(c, ' '..='~' | '\u{c0}'..='\u{24f}') && !matches!(c, '\u{d7}' | '\u{f7}')
}

pub fn upright_cluster(cluster: &str, before: &str) -> bool {
	let base = |ch: &char| {
		!matches!(*ch, '\u{200c}' | '\u{200d}')
			&& (ch.is_ascii() || bidi_class(*ch) != BidiClass::NSM)
	};
	cluster
		.chars()
		.find(base)
		.or_else(|| before.chars().rev().find(base))
		.is_some_and(|ch| {
			// CSS `text-orientation: mixed`: U and Tu stay upright, R and Tr turn.
			matches!(char_orientation(ch), Orientation::Upright | Orientation::TransformedOrUpright)
		})
}

#[cfg(test)]
mod tests {
	use super::{ShapedGlyph, Shaping};
	use crate::fonts::{Family, FontSystem, MAX_SIZES, TextStyle};

	/// `fonts` with the test font `file` as the family `Test`, and its
	/// instance at 15 px.
	fn font(file: &str) -> (FontSystem, u32) {
		let mut fonts = FontSystem::new();
		fonts
			.add_face(
				"Test",
				&std::path::Path::new("tests/fixtures").join(file),
				(100.0, 900.0),
				false,
			)
			.unwrap();
		let style = TextStyle {
			families: vec![Family::Named("Test".to_owned())],
			size: 15.0,
			..TextStyle::default()
		};
		let font = fonts.primary_font(&style);
		(fonts, font)
	}

	fn bits(glyphs: &[ShapedGlyph]) -> Vec<(u16, u32, u32, u32, u32)> {
		glyphs
			.iter()
			.map(|g| {
				(g.glyph, g.cluster, g.advance.to_bits(), g.x_offset.to_bits(), g.y_offset.to_bits())
			})
			.collect()
	}

	#[test]
	fn hot_advances_survive_font_size_animation() {
		let (mut fonts, font) = font("GeistVariable.ttf");
		let mode = Shaping::new(&TextStyle::default());
		let mut out = Vec::new();
		let hot = 15.125_f32;
		let cold = 17.5_f32;
		let shape = |fonts: &mut FontSystem, size, out: &mut Vec<ShapedGlyph>| {
			out.clear();
			// Bypass the shaping-result cache to exercise backend advances.
			fonts.shape_with_context(font, size, mode, "AV fi", ("", ""), out);
		};
		shape(&mut fonts, hot, &mut out);
		let expected = bits(&out);
		shape(&mut fonts, cold, &mut out);
		for i in 0..MAX_SIZES * 3 {
			shape(&mut fonts, 20.0 + i as f32 / 32.0, &mut out);
			assert!(fonts.shaping.advances.len() <= MAX_SIZES);
			if i % 32 == 0 {
				assert!(fonts.shaping.advances.contains_key((font, hot.to_bits())));
				shape(&mut fonts, hot, &mut out);
				assert_eq!(bits(&out), expected);
			}
		}
		assert!(!fonts.shaping.advances.contains_key((font, cold.to_bits())));

		// Shaping with font-unit advances does not cache backend advances.
		let before = fonts.shaping.advances.len();
		out.clear();
		fonts.shape_with_context(font, 12.0, mode.upright(), "A", ("", ""), &mut out);
		assert_eq!(fonts.shaping.advances.len(), before);
	}

	#[test]
	fn words_shaped_apart_match_the_whole_run() {
		let (mut fonts, font) = font("GeistVariable.ttf");
		let mode = Shaping::new(&TextStyle::default());
		let face = &fonts.faces[fonts.fonts[font as usize].face as usize];
		let parsed = skrifa::FontRef::from_index(&face.data, face.index).unwrap();
		assert!(crate::spaces::isolated(&parsed), "Geist's lookups never involve the space");
		for text in [
			"AVATAR Toward Yes, Wave. LT fi ffl office",
			"Hazel Kernel  quietly   types 1st 2nd 3rd naïve piñata façade Ångström Łódź",
			"To Ty Ta Te We Wa Vo Yo P. F. T, \"quoted\" (paren) [brack]",
		] {
			// Twice: the second run takes every word from the cache.
			for _ in 0..2 {
				let mut words = Vec::new();
				fonts.shape(font, 15.0, mode, text, &mut words);
				let mut whole = Vec::new();
				fonts.shape_with_context(font, 15.0, mode, text, ("", ""), &mut whole);
				assert_eq!(bits(&words), bits(&whole), "{text}");
			}
		}
	}

	#[test]
	fn words_are_shaped_apart_only_where_that_cannot_differ() {
		let (mut fonts, font) = font("GeistVariable.ttf");
		let ltr = Shaping::new(&TextStyle::default());
		let mut out = Vec::new();
		assert!(fonts.shape_words(font, 15.0, ltr, "naïve words apart", &mut out));
		for text in [
			"single",
			// Another script: each word's guessed script must be the run's.
			"λόγος καὶ μῦθος",
			// A word without a letter guesses no script.
			"chapter 12 ends",
			" leading space",
		] {
			assert!(!fonts.shape_words(font, 15.0, ltr, text, &mut out), "{text}");
		}
		let rtl = ltr.for_run(crate::fonts::Kerning::Auto, false, true);
		assert!(!fonts.shape_words(font, 15.0, rtl, "words apart", &mut out));
	}

	#[test]
	fn faces_with_random_alternates_are_not_isolated() {
		let data = std::fs::read("tests/fixtures/GeistVariable.ttf").unwrap();
		let isolated = |data: &[u8]| crate::spaces::isolated(&skrifa::FontRef::new(data).unwrap());
		assert!(isolated(&data));
		// Rename Geist's `ss01` feature `rand`.
		let mut patched = data.clone();
		let gsub = {
			let font = skrifa::FontRef::new(&data).unwrap();
			let table = font
				.table_data(skrifa::Tag::new(b"GSUB"))
				.unwrap()
				.as_bytes();
			table.as_ptr() as usize - data.as_ptr() as usize
		};
		let list = gsub + usize::from(u16::from_be_bytes([data[gsub + 6], data[gsub + 7]]));
		let count = usize::from(u16::from_be_bytes([data[list], data[list + 1]]));
		let record = (0..count)
			.map(|i| list + 2 + i * 6)
			.find(|&at| &data[at..at + 4] == b"ss01")
			.unwrap();
		patched[record..record + 4].copy_from_slice(b"rand");
		assert!(!isolated(&patched));
	}
}
