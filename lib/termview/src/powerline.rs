//! Powerline separators (U+E0B0–U+E0BF) painted as cell-sized sprites
//! instead of as font glyphs.
//!
//! A face draws a separator to its own ascent and descent, not to the grid's
//! row: on a row taller than that (line height 1.42) the arrow between two
//! prompt segments stops short of the row's top and bottom, leaving notches
//! of the next segment's color around its point, and its advance and side
//! bearings seldom match the cell, so it overlaps or falls short of the
//! backgrounds beside it. Each separator is rasterized to exactly its
//! cell's device pixels and drawn as a coverage mask: the sides on the
//! cell's edges are flush with the neighbouring backgrounds and only the
//! slanted or curved edges are anti-aliased. A covering cursor on one
//! draws the same sprite in its ink ([`crate::paint::Covered`]). The
//! rasterizer is [`crate::shape`]'s, which shaped prompt bars share.

use stencil_ui::{PaintCx, gfx};

use crate::shape::{self, LEFT, LOWER_LEFT, LOWER_RIGHT, Outline, RIGHT, UPPER_LEFT, UPPER_RIGHT};

/// Tags the separators' masks in the shared mask cache.
const KEY: u64 = u64::from_be_bytes(*b"tv-pline");

/// A powerline separator.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
	code:    u32,
	outline: Outline,
}

/// The sprite of powerline separator `c` (U+E0B0–U+E0BF: the solid and thin
/// arrows, half circles and slants), or `None` for any other character.
pub const fn shape(c: char) -> Option<Shape> {
	const BACKSLASH: &[gfx::Vec2] = &[gfx::Vec2 { x: 0.0, y: 0.0 }, gfx::Vec2 { x: 1.0, y: 1.0 }];
	const SLASH: &[gfx::Vec2] = &[gfx::Vec2 { x: 1.0, y: 0.0 }, gfx::Vec2 { x: 0.0, y: 1.0 }];
	let outline = match c {
		'\u{e0b0}' => Outline::Fill(RIGHT),
		'\u{e0b1}' => Outline::Line(RIGHT),
		'\u{e0b2}' => Outline::Fill(LEFT),
		'\u{e0b3}' => Outline::Line(LEFT),
		'\u{e0b4}' => Outline::Half { right: true, solid: true },
		'\u{e0b5}' => Outline::Half { right: true, solid: false },
		'\u{e0b6}' => Outline::Half { right: false, solid: true },
		'\u{e0b7}' => Outline::Half { right: false, solid: false },
		// ◣ ◢ ◤ ◥ and the slashes between them.
		'\u{e0b8}' => Outline::Fill(LOWER_LEFT),
		'\u{e0ba}' => Outline::Fill(LOWER_RIGHT),
		'\u{e0bc}' => Outline::Fill(UPPER_LEFT),
		'\u{e0be}' => Outline::Fill(UPPER_RIGHT),
		'\u{e0b9}' | '\u{e0bf}' => Outline::Line(BACKSLASH),
		'\u{e0bb}' | '\u{e0bd}' => Outline::Line(SLASH),
		_ => return None,
	};
	Some(Shape { code: c as u32, outline })
}

/// Paints separator `sprite` over `rect` (the character's box on the grid),
/// tinted `paint`.
pub fn draw(cx: &mut PaintCx<'_>, sprite: Shape, rect: gfx::Rect, scale: f32, paint: &gfx::Paint) {
	shape::sprite(cx, KEY ^ u64::from(sprite.code), sprite.outline, rect, scale, paint);
}

#[cfg(test)]
mod tests {
	use tiny_skia::Pixmap;

	use super::*;
	use crate::shape::rasterize;

	/// The coverage of `c`'s sprite on a `w`×`h` px cell, one row per `Vec`.
	fn coverage(c: char, w: u32, h: u32) -> Vec<Vec<u8>> {
		let mut pix = Pixmap::new(w, h).unwrap();
		rasterize(shape(c).unwrap().outline, &mut pix.as_mut());
		pix.pixels()
			.chunks(w as usize)
			.map(|row| row.iter().map(|p| p.alpha()).collect())
			.collect()
	}

	/// The bug: the font's arrow spans its face's ascent and descent, short
	/// of a 1.42 line-height row, and its own advance. The sprite fills the
	/// row: its base covers the whole cell edge and its point reaches the
	/// opposite one, on odd and even cells alike.
	#[test]
	fn a_solid_arrow_spans_its_whole_cell() {
		for (w, h) in [(9, 26), (8, 23), (17, 51)] {
			let right = coverage('\u{e0b0}', w, h);
			let left = coverage('\u{e0b2}', w, h);
			let last = w as usize - 1;
			// The slants leave the corner pixels partly covered.
			for y in 2..h as usize - 2 {
				assert_eq!(right[y][0], 255, "▶ base at row {y} of {w}×{h}");
				assert_eq!(left[y][last], 255, "◀ base at row {y} of {w}×{h}");
			}
			assert!(right[0][0] > 0 && right[h as usize - 1][0] > 0, "▶ corners of {w}×{h}");
			let mid = h as usize / 2;
			assert!(right[mid][last] > 0, "▶ point of {w}×{h}");
			assert!(left[mid][0] > 0, "◀ point of {w}×{h}");
			// Nothing above or below the slants: the far corners are empty.
			assert_eq!(right[0][last], 0, "▶ top right of {w}×{h}");
			assert_eq!(right[h as usize - 1][last], 0, "▶ bottom right of {w}×{h}");
			// ◀ is ▶ mirrored: as much ink on every row, give or take the
			// rasterizer's rounding.
			let ink = |row: &Vec<u8>| row.iter().map(|&a| u32::from(a)).sum::<u32>();
			for (y, (a, b)) in right.iter().zip(&left).enumerate() {
				assert!(ink(a).abs_diff(ink(b)) <= 64, "◀ mirrors ▶ at row {y} of {w}×{h}");
			}
		}
	}

	/// The half circles and the corner triangles also fill to the cell's
	/// edges, so the segment they close is flush with the row.
	#[test]
	fn half_circles_and_triangles_reach_the_cell_edges() {
		let (w, h) = (9, 26);
		let last = w as usize - 1;
		let disc = coverage('\u{e0b4}', w, h);
		assert!((2..h as usize - 2).all(|y| disc[y][0] == 255), "◗ base");
		assert!(disc[h as usize / 2][last] > 240, "◗ reaches the right edge");
		let lower_left = coverage('\u{e0b8}', w, h);
		assert_eq!(lower_left[h as usize - 1][..last], vec![255; last], "◣ bottom");
		assert!((3..h as usize).all(|y| lower_left[y][0] == 255), "◣ left side");
		assert_eq!(lower_left[0][last], 0, "◣ top right");
		let upper_right = coverage('\u{e0be}', w, h);
		assert_eq!(upper_right[0][1..], vec![255; last], "◥ top");
		assert_eq!(upper_right[h as usize - 1][0], 0, "◥ bottom left");
	}

	/// A thin separator is a light stroke: inked along its path, hollow
	/// beside it.
	#[test]
	fn thin_separators_are_strokes() {
		let (w, h) = (16, 40);
		let thin = coverage('\u{e0b1}', w, h);
		assert_eq!(thin[h as usize / 2][0], 0, "› is hollow at its base");
		assert!(thin[h as usize / 2][w as usize - 1] > 0, "› reaches its point");
		let arc = coverage('\u{e0b5}', w, h);
		assert_eq!(arc[h as usize / 2][0], 0, "◗ outline is hollow");
		assert!(arc[h as usize / 2][w as usize - 1] > 0, "◗ outline reaches the edge");
	}

	#[test]
	fn the_table_covers_the_separators() {
		for cp in 0xe0b0..=0xe0bf {
			assert!(shape(char::from_u32(cp).unwrap()).is_some(), "U+{cp:04X} unhandled");
		}
		assert!(shape('\u{e0c0}').is_none());
		assert!(shape('A').is_none());
	}
}
