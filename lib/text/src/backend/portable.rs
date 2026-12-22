//! Pure-Rust backend: installed fonts from the platform's font directories
//! ([`system`]), cascade fallback over the registered then the installed
//! faces, advances from skrifa ([`super::advances`]), skrifa outlines
//! filled by tiny-skia ([`super::outline`]) and color glyphs (COLR, embedded
//! bitmaps) painted by [`super::color`]; OpenType SVG glyphs draw on the GPU.
//!
//! Outlines rasterize like Chrome's text on Linux: hinted for fontconfig's
//! default `hintslight` (Skia's `kSlight`, FreeType's `FT_LOAD_TARGET_LIGHT`),
//! so horizontal stems, x-height and baseline snap to whole pixels vertically
//! while x and the advances stay linear (glyphs keep their subpixel bins and
//! layout), and pre-blended for the text luminance with Chrome's Linux mask
//! gamma.

mod system;

use std::sync::LazyLock;

use skrifa::{
	MetadataProvider,
	outline::{DrawError, Engine, HintingInstance},
};
use stencil_color::Rgb8;

pub use self::system::{
	Installed, fallback, installed_families, installed_generation, latin, register_font_folder,
	system,
};
use super::{color, outline};
use crate::{
	fonts::{Face, FontInstance, SizedFont},
	raster::{
		DeviceGamma, FontSmoothing, GlyphBitmap, GlyphMask, gamma_table, mask_gamma_tables, pre_blend,
	},
};

/// Per-face state: faces are read straight from their bytes, plus the
/// hinting engine and the parsed SVG documents every size of the face
/// shares.
#[derive(Default)]
pub struct FaceHandle {
	/// The light target's engine (with the autohinter's per-glyph styles),
	/// chosen when the face is first hinted.
	engine: Option<Engine>,
}

/// Per-size state: the hinter, created on the first raster.
#[derive(Default)]
pub struct SizedHandle {
	/// Set by the first raster; an error when the face cannot be hinted (its
	/// outlines then draw unhinted).
	hinter: Option<Result<HintingInstance, DrawError>>,
}

/// Chrome's mask gamma on Linux (`SK_GAMMA_EXPONENT=1.2`,
/// `SK_GAMMA_CONTRAST=0.2`).
static PRE_BLEND: LazyLock<[[u8; 256]; 8]> =
	LazyLock::new(|| mask_gamma_tables(DeviceGamma::Power(1.2), 0.2));

/// The coverage mask for text color `rgb`: antialiased coverage pre-blended
/// for its luminance like Chrome's A8 text on Linux. `smoothing` is ignored,
/// since Chrome honors `-webkit-font-smoothing` on macOS only.
pub fn glyph_mask(_smoothing: FontSmoothing, rgb: Rgb8) -> GlyphMask {
	GlyphMask::PreBlended(gamma_table(rgb, 1, 1))
}

/// Rasterizes `glyph` of `sized` (an instance `font` of `face`) at x-subpixel
/// `bin` as light-hinted anti-aliased coverage, mapped through Chrome's Linux
/// mask gamma for [`GlyphMask::PreBlended`] (the masks [`glyph_mask`] never
/// selects keep plain coverage). Color glyphs of color faces paint in RGBA
/// ([`color::rasterize`]); the rest draw their outline. `None` when the
/// outline fails to draw or is too large.
pub fn rasterize(
	face: &mut Face,
	font: &FontInstance,
	sized: &mut SizedFont,
	glyph: u16,
	bin: u8,
	mask: GlyphMask,
) -> Option<GlyphBitmap> {
	if face.color
		&& let Some(bitmap) = color::rasterize(face, font, sized.px, glyph, bin)
	{
		return Some(bitmap);
	}
	let font_ref = skrifa::FontRef::from_index(&face.data, face.index).ok()?;
	let outlines = font_ref.outline_glyphs();
	let hinter = sized
		.platform
		.hinter
		.get_or_insert_with(|| {
			outline::light_hinter(&mut face.platform.engine, &outlines, font, sized.px)
		})
		.as_ref()
		.ok();
	let mut bitmap = outline::rasterize(&outlines, font, sized.px, glyph, bin, hinter)?;
	pre_blend(&PRE_BLEND, mask, &mut bitmap.data);
	Some(bitmap)
}
