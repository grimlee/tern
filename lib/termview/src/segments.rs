//! The segmented layout of a pane (anchoring in the grid,
//! `docs/src/protocol/surfaces.md`): grid rows at a fixed height
//! interleaved with surface blocks at their natural height and with gaps
//! inserted above rows.
//!
//! A surface occupies one grid row, its anchor; the pane draws the block in
//! that row's place. A gap is drawn *above* a row and adds its whole height
//! without taking a grid row (a prompt's bar, [`stencil_term::PromptBar`]).
//! Everything that converts between pixels and rows goes through [`Layout`]:
//! content y of a row, the row under a content y, the scroll extent. Rows
//! are kitty "range rows" (grid rows from the top of the live screen,
//! negative in the scrollback), so positions survive the viewport's own
//! scrolling.
//!
//! Scroll positions are content px measured from the oldest line ([`Pos`]
//! stores one relative to the terminal's display offset, which the
//! terminal keeps on the same text as output arrives).

/// One surface block (drawn in its anchor row's place) or gap (drawn above
/// its row) in the content.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Span {
	/// The range row it replaces or sits above.
	pub row:  i64,
	/// How many range rows it stands in for (`1` for gaps and normal blocks,
	/// `> 1` for a `ConPTY` shadow block covering trailing grid rows).
	pub rows: i64,
	/// Its drawn height (px; a block's at least a row).
	pub h:    f64,
}

/// A row with a block or a gap, and the px the layout adds before it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Mark {
	/// Its range row.
	row:   i64,
	/// Covered range rows (`1` for gaps and normal blocks).
	rows:  i64,
	/// The gap above it (px, 0 for none).
	gap:   f64,
	/// Its block's height, `None` for a grid row.
	block: Option<f64>,
	/// Px the gaps and blocks before it add to the plain rows.
	extra: f64,
}

impl Default for Mark {
	fn default() -> Self {
		Self { row: 0, rows: 1, gap: 0.0, block: None, extra: 0.0 }
	}
}

impl Mark {
	/// Px it adds itself: its gap and its block's height beyond the covered
	/// rows it stands in for.
	fn adds(&self, row_h: f64) -> f64 {
		self.gap + self.block.map_or_default(|h| h - rows(self.rows) * row_h)
	}
}

/// The pane's content: range rows `first..end` with their blocks and gaps.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
	/// Row height (px).
	pub row_h:  f64,
	/// The oldest range row (minus the scrollback's length).
	pub first:  i64,
	/// One past the last range row shown.
	pub end:    i64,
	/// Rows with a block or a gap, ascending.
	marks:      Vec<Mark>,
	/// Px every mark adds.
	extra:      f64,
	/// Whether any block covers multiple range rows.
	has_hidden: bool,
}

impl Layout {
	/// Rows `first..end` of `row_h` px with surface `blocks` and `gaps` (any
	/// order; those outside the rows are left out).
	pub fn new(row_h: f64, first: i64, end: i64, blocks: &[Span], gaps: &[Span]) -> Self {
		let mut marks: Vec<Mark> = Vec::with_capacity(blocks.len() + gaps.len());
		let inside = |s: &&Span| (first..end).contains(&s.row);
		for b in blocks.iter().filter(inside) {
			let covered = b.rows.max(1).min((end - b.row).max(1));
			marks.push(Mark { row: b.row, rows: covered, block: Some(b.h), ..Mark::default() });
		}
		for g in gaps.iter().filter(inside) {
			marks.push(Mark { row: g.row, rows: 1, gap: g.h, ..Mark::default() });
		}
		marks.sort_by_key(|m| m.row);
		marks.dedup_by(|next, kept| {
			let same = next.row == kept.row;
			if same {
				kept.gap += next.gap;
				if kept.block.is_none()
					&& let Some(h) = next.block
				{
					kept.block = Some(h);
					kept.rows = next.rows;
				}
			}
			same
		});
		let mut cleaned: Vec<Mark> = Vec::with_capacity(marks.len());
		let mut cover: Option<(usize, i64)> = None;
		for mut m in marks {
			if let Some((idx, cover_end)) = cover
				&& m.row < cover_end
			{
				if m.block.is_none() {
					continue;
				}
				cleaned[idx].rows = (m.row - cleaned[idx].row).max(1);
				cover = None;
			}
			if cover.is_some_and(|(_, cover_end)| m.row >= cover_end) {
				cover = None;
			}
			if m.block.is_some() && m.rows > 1 {
				let end_at = m.row.saturating_add(m.rows).min(end);
				m.rows = (end_at - m.row).max(1);
				if m.rows > 1 {
					cover = Some((cleaned.len(), m.row + m.rows));
				}
			} else {
				m.rows = 1;
			}
			cleaned.push(m);
		}
		let mut marks = cleaned;
		let mut extra = 0.0;
		for m in &mut marks {
			m.extra = extra;
			extra += m.adds(row_h);
		}
		let has_hidden = marks.iter().any(|m| m.block.is_some() && m.rows > 1);
		Self { row_h, first, end, marks, extra, has_hidden }
	}

	/// Whether any block hides trailing grid/scrollback rows.
	pub const fn has_hidden(&self) -> bool {
		self.has_hidden
	}

	/// Whether `row` is a trailing row hidden behind a multi-row block.
	pub fn hidden(&self, row: i64) -> bool {
		if !self.has_hidden {
			return false;
		}
		let i = self.marks.partition_point(|m| m.row < row);
		i.checked_sub(1)
			.and_then(|j| self.marks.get(j))
			.is_some_and(|m| m.block.is_some() && row < m.row + m.rows)
	}

	/// If `row` is hidden behind a multi-row block, returns the first visible
	/// range row after that block; otherwise returns `row`.
	pub fn next_visible(&self, row: i64) -> i64 {
		if !self.has_hidden {
			return row;
		}
		let i = self.marks.partition_point(|m| m.row < row);
		match i.checked_sub(1).and_then(|j| self.marks.get(j)) {
			Some(m) if m.block.is_some() && row < m.row + m.rows => m.row + m.rows,
			_ => row,
		}
	}

	/// Whether the content has any block or gap (the pane then scrolls by
	/// pixels).
	pub const fn segmented(&self) -> bool {
		!self.marks.is_empty()
	}

	/// The mark at `row`.
	fn mark(&self, row: i64) -> Option<&Mark> {
		self
			.marks
			.binary_search_by(|m| m.row.cmp(&row))
			.ok()
			.map(|i| &self.marks[i])
	}

	/// The block anchored at `row`.
	pub fn block(&self, row: i64) -> Option<Span> {
		let m = self.mark(row)?;
		m.block.map(|h| Span { row, rows: m.rows, h })
	}

	/// The gap above `row` (px, 0 for none).
	pub fn gap(&self, row: i64) -> f64 {
		self.mark(row).map_or_default(|m| m.gap)
	}

	/// Content y of the top of `row` itself, below its gap (rows past the
	/// end continue at the row height; rows hidden behind a multi-row block
	/// clamp to that block's top so `y` remains monotonic).
	pub fn y(&self, row: i64) -> f64 {
		let i = self.marks.partition_point(|m| m.row < row);
		if self.has_hidden
			&& let Some(prev) = i.checked_sub(1).and_then(|j| self.marks.get(j))
			&& prev.block.is_some()
			&& row < prev.row + prev.rows
		{
			return rows(prev.row - self.first).mul_add(self.row_h, prev.extra + prev.gap);
		}
		let extra = match self.marks.get(i) {
			Some(m) if m.row == row => m.extra + m.gap,
			Some(m) => m.extra,
			None => self.extra,
		};
		rows(row - self.first).mul_add(self.row_h, extra)
	}

	/// Content y of the top of `row`'s gap (its own top without one).
	pub fn top(&self, row: i64) -> f64 {
		self.y(row) - self.gap(row)
	}

	/// The content's height.
	pub const fn total(&self) -> f64 {
		rows(self.end - self.first).mul_add(self.row_h, self.extra)
	}

	/// The row under content y `y` (clamped to the content) and how far into
	/// it `y` is; negative inside the gap above it (no row's text).
	pub fn at(&self, y: f64) -> (i64, f64) {
		if self.end <= self.first || self.row_h <= 0.0 {
			return (self.first, 0.0);
		}
		let y = y.clamp(0.0, (self.total() - 1e-6).max(0.0));
		let mark_top = |m: &Mark| rows(m.row - self.first).mul_add(self.row_h, m.extra);
		let i = self.marks.partition_point(|m| mark_top(m) <= y);
		let (row, top) = match i.checked_sub(1).map(|i| &self.marks[i]) {
			None => (self.first, 0.0),
			Some(m) => {
				let text = mark_top(m) + m.gap;
				let h = m.block.unwrap_or(self.row_h);
				if y < text + h {
					return (m.row, y - text);
				}
				(m.row + m.rows, text + h)
			},
		};
		#[expect(clippy::cast_possible_truncation, reason = "a row count inside the content")]
		let n = ((y - top) / self.row_h).floor() as i64;
		let hit = (row + n).min(self.end - 1);
		if self.hidden(hit) {
			let anchor = self
				.marks
				.iter()
				.rfind(|m| m.block.is_some() && m.row <= hit)
				.map_or(hit, |m| m.row);
			return (anchor, y - self.y(anchor));
		}
		(hit, y - top - rows(hit - row) * self.row_h)
	}

	/// The largest scroll position for a `view` px viewport: the content's
	/// end at the viewport's bottom (0 when it all fits).
	pub fn max_scroll(&self, view: f64) -> f64 {
		(self.total() - view).max(0.0)
	}

	/// The tail-locked scroll position for a `view` px viewport: the
	/// content's end at the viewport's bottom, raised so row `pin` starts in
	/// view with its gap, but never so far that row `keep` (the cursor's)
	/// leaves the bottom.
	pub fn tail(&self, view: f64, pin: Option<i64>, keep: Option<i64>) -> f64 {
		let max = self.max_scroll(view);
		let s = pin.map_or(max, |row| max.min(self.top(row)));
		keep
			.map_or(s, |row| s.max(self.y(row) + self.row_h - view))
			.min(max)
	}

	/// Scroll position `s` with a grid row or a gap at the top moved to its
	/// nearest edge (grid rows and gaps scroll whole, blocks by the pixel),
	/// and the px it moved by.
	pub fn snap(&self, s: f64) -> (f64, f64) {
		let (row, px) = self.at(s);
		let (into, h) = if px < 0.0 {
			let gap = self.gap(row);
			(px + gap, gap)
		} else if self.block(row).is_some() {
			return (s, 0.0);
		} else {
			(px, self.row_h)
		};
		if into == 0.0 {
			return (s, 0.0);
		}
		let top = s - into;
		let snapped = if into < h * 0.5 { top } else { top + h };
		(snapped, s - snapped)
	}
}

/// A scroll position kept across draws.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pos {
	/// The top row, in rows after the display offset's first visible row
	/// (the terminal keeps that row on its text as output arrives).
	pub lead:   i64,
	/// How far into the top row the viewport starts (px).
	pub px:     f64,
	/// Tail-locked: the end of the content stays at the viewport's bottom.
	pub follow: bool,
}

impl Default for Pos {
	fn default() -> Self {
		Self { lead: 0, px: 0.0, follow: true }
	}
}

/// `n` rows as a float for geometry (scrollbacks are far below 2⁵³ rows).
#[expect(clippy::cast_precision_loss, reason = "row counts stay far below f64's exact range")]
pub const fn rows(n: i64) -> f64 {
	n as f64
}

#[cfg(test)]
mod tests {
	use super::*;

	/// 10 px rows `-5..8`, a 45 px block at row 0, a 10 px one at row 3,
	/// 10 px gaps above rows -2 and 5 and a 4 px one above row 0's block.
	fn layout() -> Layout {
		Layout::new(
			10.0,
			-5,
			8,
			&[Span { row: 3, rows: 1, h: 10.0 }, Span { row: 0, rows: 1, h: 45.0 }],
			&[
				Span { row: 5, rows: 1, h: 10.0 },
				Span { row: -2, rows: 1, h: 10.0 },
				Span { row: 0, rows: 1, h: 4.0 },
				Span { row: 9, rows: 1, h: 10.0 },
			],
		)
	}

	#[test]
	fn rows_below_a_block_or_a_gap_move_down_by_its_extra_height() {
		let l = layout();
		assert_eq!(l.y(-5), 0.0);
		assert_eq!(l.y(-3), 20.0);
		assert_eq!((l.top(-2), l.y(-2)), (30.0, 40.0));
		assert_eq!((l.top(0), l.y(0)), (60.0, 64.0));
		assert_eq!(l.y(1), 109.0);
		assert_eq!(l.y(4), 139.0);
		assert_eq!((l.top(5), l.y(5)), (149.0, 159.0));
		// The gap past the end is left out.
		assert_eq!(l.total(), 189.0);
		assert_eq!(l.gap(9), 0.0);
	}

	#[test]
	fn the_row_under_a_y_round_trips_clamps_and_marks_gaps_as_no_text() {
		let l = layout();
		for row in -5..8 {
			assert_eq!(l.at(l.y(row)), (row, 0.0), "row {row}");
		}
		assert_eq!(l.at(84.0), (0, 20.0));
		assert_eq!(l.at(111.5), (1, 2.5));
		assert_eq!(l.at(-40.0), (-5, 0.0));
		assert_eq!(l.at(1e9).0, 7);
		// Inside a gap: the row below, before its top.
		assert_eq!(l.at(33.0), (-2, -7.0));
		assert_eq!(l.at(61.0), (0, -3.0));
		assert_eq!(l.at(158.0), (5, -1.0));
		assert_eq!(l.at(165.0), (5, 6.0));
	}

	#[test]
	fn grid_rows_and_gaps_at_the_top_snap_to_their_nearest_edge_and_a_block_never() {
		let l = layout();
		assert_eq!(l.snap(13.0), (10.0, 3.0));
		assert_eq!(l.snap(17.0), (20.0, -3.0));
		assert_eq!(l.snap(33.0), (30.0, 3.0));
		assert_eq!(l.snap(36.0), (40.0, -4.0));
		assert_eq!(l.snap(61.0), (60.0, 1.0));
		assert_eq!(l.snap(62.0), (64.0, -2.0));
		assert_eq!(l.snap(76.0), (76.0, 0.0));
	}

	#[test]
	fn the_tail_shows_the_live_bar_unless_that_hides_the_cursor_row() {
		let l = layout();
		// The end at the bottom: the bar above row 5 is in view.
		assert_eq!(l.tail(100.0, Some(5), Some(5)), 89.0);
		// A short view: raised to the bar above row 5.
		assert_eq!(l.tail(35.0, Some(5), Some(5)), 149.0);
		// The cursor two rows below the bar: its row stays at the bottom.
		assert_eq!(l.tail(25.0, Some(5), Some(6)), 154.0);
		assert_eq!(l.tail(35.0, None, None), l.max_scroll(35.0));
	}

	#[test]
	fn content_shorter_than_the_view_never_scrolls() {
		let l = layout();
		assert_eq!(l.max_scroll(400.0), 0.0);
		assert_eq!(l.max_scroll(100.0), 89.0);
		let empty = Layout::new(10.0, 0, 0, &[], &[]);
		assert_eq!(empty.at(5.0), (0, 0.0));
		assert!(!empty.segmented());
	}

	#[test]
	fn multi_row_blocks_handle_expanded_collapsed_gaps_overlap_and_monotonicity() {
		// 10 px rows `0..12`, a block at row 2 covering 5 rows (`2..7`):
		// first expanded (`h = 70.0 > 50.0`), then collapsed (`h = 20.0 < 50.0`).
		// Also include a gap inside the covered tail (row 4) which must be
		// dropped, and an overlapping later block starting at row 5 (only for
		// the overlap subtest) clamping the earlier block to `rows = 3`.
		let expanded = Layout::new(10.0, 0, 12, &[Span { row: 2, rows: 5, h: 70.0 }], &[
			Span { row: 4, rows: 1, h: 10.0 },
			Span { row: 8, rows: 1, h: 10.0 },
		]);
		assert!(expanded.has_hidden());
		assert_eq!(expanded.gap(4), 0.0, "gap inside covered tail is discarded");
		assert!(!expanded.hidden(2));
		for r in 3..7 {
			assert!(expanded.hidden(r), "row {r} hidden");
			assert_eq!(expanded.next_visible(r), 7);
		}
		assert!(!expanded.hidden(7));
		assert_eq!(expanded.next_visible(7), 7);
		assert_eq!(expanded.y(2), 20.0);
		assert_eq!(expanded.y(7), 90.0);
		assert_eq!((expanded.top(8), expanded.y(8)), (100.0, 110.0));
		// Rows: 0..2 (20) + block (70) + 7..12 (50) + gap@8 (10) = 150.
		assert_eq!(expanded.total(), 150.0);
		assert_eq!(expanded.at(55.0), (2, 35.0));
		assert_eq!(expanded.at(92.0), (7, 2.0));

		// Collapsed multi-row block: 5 rows compressed into 20 px; y must stay
		// monotonic across hidden rows and step directly to row 7 after it.
		let collapsed = Layout::new(10.0, 0, 10, &[Span { row: 2, rows: 5, h: 20.0 }], &[Span {
			row:  4,
			rows: 1,
			h:    10.0,
		}]);
		assert_eq!(collapsed.gap(4), 0.0);
		// Total: 2 rows (20) + block (20) + 3 trailing rows 7..10 (30) = 70.
		assert_eq!(collapsed.total(), 70.0);
		assert_eq!(collapsed.y(2), 20.0);
		assert_eq!(collapsed.y(7), 40.0);
		assert_eq!(collapsed.at(25.0), (2, 5.0));
		assert_eq!(collapsed.at(45.0), (7, 5.0));
		let mut prev_y = -1.0;
		for r in 0..10 {
			let y = collapsed.y(r);
			assert!(y >= prev_y, "y must never go backwards at row {r}: {y} < {prev_y}");
			prev_y = y;
		}

		// Overlapping later block at row 5 clamps the earlier block from 5 rows
		// to 3 (`2..5`).
		let overlap = Layout::new(
			10.0,
			0,
			8,
			&[Span { row: 2, rows: 5, h: 20.0 }, Span { row: 5, rows: 1, h: 15.0 }],
			&[],
		);
		assert_eq!(overlap.block(2).map(|s| s.rows), Some(3));
		assert!(!overlap.hidden(5));
		assert_eq!(overlap.y(2), 20.0);
		assert_eq!(overlap.y(5), 40.0);
		assert_eq!(overlap.y(6), 55.0);
		// Total: 0..2 (20) + block@2 (20) + block@5 (15) + 6..8 (20) = 75.
		assert_eq!(overlap.total(), 75.0);
	}
}
