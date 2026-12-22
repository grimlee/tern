//! Caps on the per-fragment loops of the 2D shaders.
//!
//! Every shader loop whose trip count comes from scene data stops at one of
//! these, and the planner keeps what it encodes within them, so no draw can
//! keep a GPU busy for seconds: a hung command buffer on the AMD GPUs of
//! Intel Macs takes the window server down with it until the driver resets
//! the GPU.
//!
//! Every 2D shader module starts with [`wgsl`], which declares each cap as a
//! WGSL `const` of the value here, so the two cannot disagree: a cap the
//! shaders read but this module lacks fails shader creation. Plain constants,
//! not pipeline-overridable ones: Safari 26 silently drops every draw of a
//! pipeline given an override its stage's entry point does not read (WebKit
//! bug 317110).
//!
//! Shader loops are `while` with hand-stepped counters, not `for`: Naga writes
//! a WGSL `for` as a gated MSL loop that hangs legacy AMD Metal drivers on
//! OpenCore Legacy Patcher Macs.

use std::fmt::Write;

/// Records of a clip chain one fragment walks (`clip_cov_at_scale`). Each
/// record is already intersected with the rectangles above it, so a deeper
/// chain only loses the rounded corners and curves of its outermost clips.
pub const MAX_CLIP_DEPTH: u32 = 64;

/// Radius in device px of the separable window passes registered filters
/// take (a stroke's least alpha along a row, then a column): each pass
/// reading this cap takes `2 * MAX_DILATE + 1` taps per pixel. Larger radii
/// are drawn at this one.
pub const MAX_DILATE: u32 = 256;

/// Gaussian radius per side: `FParams` has 28 (offset, weight) pairs in
/// `v[1..15]` for the symmetric kernel. The filter graph shares the cap.
pub const MAX_TAPS: u32 = 55;

/// Coefficients of one convolution kernel (`graph_convolve`), each up to four
/// texel reads per fragment: Skia's limit. A filter graph with a larger
/// kernel is invalid, so its layer draws unfiltered.
pub const MAX_KERNEL: u32 = 256;

/// Noise octaves one fragment sums (`noise`). Octave k weighs 2^-k, so all
/// past this together weigh under 2^-24 of the first: below the precision of
/// the f32 sum.
pub const MAX_OCTAVES: u32 = 25;

/// Edges in one path bin (`path_cov`), which every fragment of the bin
/// tests 17 times in one pass (its center and a 4x4 supersample). The tiler
/// splits a fuller 32 device px bin into up to 8x8 sub-bins, and a fuller
/// sub-bin again ([`MAX_BIN_SPLITS`]). 64 edges fit any curve flattened to
/// 1/8 px and the outlines of a few small glyphs per bin.
pub const MAX_BIN_EDGES: u32 = 64;

/// Levels below a 32 device px path bin (`path_cov`), each up to 8x8.
/// A 4 px sub-bin still over the cap splits into sample cells spanning
/// 6 px including the one-pixel sampling border. Only a cell with more
/// than [`MAX_BIN_EDGES`] edges through it drops its most distant edges.
pub const MAX_BIN_SPLITS: u32 = 2;

/// Polyline segments in one stroke tile (`shade_stroke`). The planner halves
/// fuller tiles while they stay at least 4 device px wide; a tile that
/// small still over the cap keeps the segments nearest its center, which
/// are the ones its pixels show unless more than this many overlap within a
/// few pixels.
pub const MAX_TILE_SEGMENTS: u32 = 64;

/// Shapes one `ShapeSet` unions (`shape_sample`): a smooth union needs every
/// shape at every fragment, so a set draws, bounds and clips with its first
/// this many valid shapes and ignores the rest. Far above any CSS
/// `stencil-shape` union.
pub const MAX_SHAPES: u32 = 64;

/// Triangles one mesh paint bin lists (`mesh_paint`). The planner bins a
/// mesh's triangles into a quadtree over its local plane and splits fuller
/// cells down to half a device px; a cell that small still over the cap
/// keeps the triangles reaching deepest into it, so only pixels where more
/// than this many triangles meet within half a pixel lose any.
pub const MAX_MESH_TRIANGLES: u32 = 64;

/// Quadtree levels below a paint bin's top grid cell (`bin_list`). Splitting
/// stops here even above half a device px; the cell's list is then capped
/// like a minimum-size one.
pub const MAX_PAINT_BIN_DEPTH: u32 = 12;

/// Every cap above by its WGSL name.
const CAPS: [(&str, u32); 11] = [
	("MAX_CLIP_DEPTH", MAX_CLIP_DEPTH),
	("MAX_DILATE", MAX_DILATE),
	("MAX_TAPS", MAX_TAPS),
	("MAX_KERNEL", MAX_KERNEL),
	("MAX_OCTAVES", MAX_OCTAVES),
	("MAX_BIN_EDGES", MAX_BIN_EDGES),
	("MAX_BIN_SPLITS", MAX_BIN_SPLITS),
	("MAX_TILE_SEGMENTS", MAX_TILE_SEGMENTS),
	("MAX_SHAPES", MAX_SHAPES),
	("MAX_MESH_TRIANGLES", MAX_MESH_TRIANGLES),
	("MAX_PAINT_BIN_DEPTH", MAX_PAINT_BIN_DEPTH),
];

/// The caps as WGSL `const` declarations, one per line: the head of every 2D
/// shader module the renderer builds.
pub fn wgsl() -> String {
	let mut out = String::new();
	for (name, value) in CAPS {
		// Writing to a `String` cannot fail.
		let _ = writeln!(out, "const {name}: u32 = {value}u;");
	}
	out
}
