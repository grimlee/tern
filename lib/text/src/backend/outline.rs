//! Glyph outlines filled by tiny-skia: the portable backend's glyphs, small
//! unhinted TrueType faces and path fallback on Windows, and color glyphs'
//! clip and fill paths ([`super::color`]).

use skrifa::outline::OutlinePen;
#[cfg(not(coretext))]
use skrifa::{
	GlyphId,
	instance::{LocationRef, Size},
	outline::{
		DrawError, DrawSettings, Engine, GlyphStyles, HintingInstance, HintingOptions,
		OutlineGlyphCollection, OutlineGlyphFormat, SmoothMode, Target,
	},
};
use tiny_skia::PathBuilder;
#[cfg(not(coretext))]
use tiny_skia::{FillRule, Mask, Transform};

#[cfg(not(coretext))]
use super::{MAX_EDGE, PAD};
#[cfg(not(coretext))]
use crate::{fonts::FontInstance, raster::GlyphBitmap};

/// skrifa outline commands collected into a tiny-skia path.
pub struct PathPen(pub PathBuilder);

impl OutlinePen for PathPen {
	fn move_to(&mut self, x: f32, y: f32) {
		self.0.move_to(x, y);
	}

	fn line_to(&mut self, x: f32, y: f32) {
		self.0.line_to(x, y);
	}

	fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
		self.0.quad_to(cx0, cy0, x, y);
	}

	fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
		self.0.cubic_to(cx0, cy0, cx1, cy1, x, y);
	}

	fn close(&mut self) {
		self.0.close();
	}
}

/// The light hinter for `font` at `px` device px. Cache the choice of engine
/// and the autohinter's glyph styles once per face. As with FreeType's
/// `FT_LOAD_TARGET_LIGHT`, only PostScript and "tricky" TrueType outlines
/// need their own interpreter; the rest use the automatic hinter.
#[cfg(not(coretext))]
pub fn light_hinter(
	engine: &mut Option<Engine>,
	outlines: &OutlineGlyphCollection<'_>,
	font: &FontInstance,
	px: f32,
) -> Result<HintingInstance, DrawError> {
	let engine = engine.get_or_insert_with(|| {
		let postscript =
			matches!(outlines.format(), Some(OutlineGlyphFormat::Cff | OutlineGlyphFormat::Cff2));
		if postscript || outlines.require_interpreter() {
			Engine::Interpreter
		} else {
			Engine::Auto(Some(GlyphStyles::new(outlines)))
		}
	});
	// Grid-fit vertically only. The shaper's linear advances and the glyph's
	// quarter-pixel x position must survive hinting.
	let target = Target::Smooth {
		mode:                    SmoothMode::Light,
		symmetric_rendering:     true,
		preserve_linear_metrics: true,
	};
	let options = HintingOptions { engine: engine.clone(), target };
	HintingInstance::new(outlines, Size::new(px), LocationRef::new(&font.coords), options)
		.inspect_err(|error| {
			tracing::warn!(error = %error, size = px, "font hinting unavailable");
		})
}

/// Draws `glyph` with the sized font's hinter, or as designed if hinting
/// is unavailable or fails for this glyph. The backend applies its own
/// mask gamma to the resulting A8 coverage.
#[cfg(not(coretext))]
pub fn rasterize(
	outlines: &OutlineGlyphCollection<'_>,
	font: &FontInstance,
	px: f32,
	glyph: u16,
	bin: u8,
	hinter: Option<&HintingInstance>,
) -> Option<GlyphBitmap> {
	let Some(shape) = outlines.get(GlyphId::from(glyph)) else {
		return Some(GlyphBitmap::default());
	};
	let mut pen = PathPen(PathBuilder::new());
	if let Some(hinter) = hinter {
		if shape
			.draw(DrawSettings::hinted(hinter, false), &mut pen)
			.is_ok()
		{
			return fill(pen.0, font.skew, bin);
		}
		pen = PathPen(PathBuilder::new());
	}
	let settings = DrawSettings::unhinted(Size::new(px), LocationRef::new(&font.coords));
	shape.draw(settings, &mut pen).ok()?;
	fill(pen.0, font.skew, bin)
}

/// Antialiased A8 coverage of `outline`, a glyph drawn in device px around
/// its pen (y up), sheared for synthetic italic and shifted right by
/// x-subpixel `bin` quarter pixels; cropped to its ink, empty without any.
/// `None` when the glyph is larger than [`MAX_EDGE`].
#[cfg(not(coretext))]
fn fill(outline: PathBuilder, skew: f32, bin: u8) -> Option<GlyphBitmap> {
	// Glyph space is y-up and device rows run down; synthetic italic shears x
	// by the glyph-space y, and the bin shifts right in quarter pixels.
	let transform = Transform::from_row(1.0, 0.0, skew, -1.0, f32::from(bin) * 0.25, 0.0);
	let Some(path) = outline.finish().and_then(|path| path.transform(transform)) else {
		return Some(GlyphBitmap::default());
	};
	let bounds = path.bounds();
	let left = (f64::from(bounds.left()) - PAD).floor();
	let right = (f64::from(bounds.right()) + PAD).ceil();
	let top = (f64::from(bounds.top()) - PAD).floor();
	let bottom = (f64::from(bounds.bottom()) + PAD).ceil();
	if right - left > MAX_EDGE || bottom - top > MAX_EDGE {
		return None;
	}
	let (width, height) = ((right - left) as u32, (bottom - top) as u32);
	let mut coverage = Mask::new(width, height)?;
	let origin = Transform::from_translate(-left as f32, -top as f32);
	coverage.fill_path(&path, FillRule::Winding, true, origin);
	Some(crop(coverage.data(), width as usize, left as i32, -top as i32))
}

/// Crops A8 `coverage` (`width` bytes per row, top-left at `left`/`top` with
/// `top` positive up) to the rows and columns with ink.
#[cfg(not(coretext))]
fn crop(coverage: &[u8], width: usize, left: i32, top: i32) -> GlyphBitmap {
	let (mut x0, mut y0, mut x1, mut y1) = (width, usize::MAX, 0, 0);
	for (y, row) in coverage.chunks_exact(width).enumerate() {
		if let Some(first) = row.iter().position(|&c| c != 0) {
			let last = row.iter().rposition(|&c| c != 0).unwrap_or(first);
			x0 = x0.min(first);
			x1 = x1.max(last + 1);
			y0 = y0.min(y);
			y1 = y + 1;
		}
	}
	if x0 >= x1 {
		return GlyphBitmap::default();
	}
	let mut data = Vec::with_capacity((x1 - x0) * (y1 - y0));
	for row in coverage.chunks_exact(width).take(y1).skip(y0) {
		data.extend_from_slice(&row[x0..x1]);
	}
	GlyphBitmap {
		width: (x1 - x0) as u32,
		height: (y1 - y0) as u32,
		left: left + x0 as i32,
		top: top - y0 as i32,
		data,
		color: false,
	}
}
