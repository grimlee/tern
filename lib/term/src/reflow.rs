//! Rewrapping lines to a new width on resize.
//!
//! The rewrap engine: when the main screen is resized, its logical lines —
//! the rows joined by the wrap flag, from the scrollback *and* the grid — are
//! joined back together and split again at the new width, so a paragraph stays
//! readable instead of being truncated or padded. Wide characters are never
//! split, shell-integration marks travel with the first row of their logical
//! line, and tracked points (the cursor, saved cursors) are rewritten to their
//! new position.
//!
//! The alternate screen is *not* rewrapped: the integrator keeps
//! `screen::fit_grid` for it (truncate/pad, cursor clamped, no history). The
//! only extra behavior there is cosmetic — new rows at the bottom take the
//! most common background color of the old content, and widening extends the
//! last cell's background to the edge.
//!
//! # What the screen integrator must do around [`Reflow`]
//!
//! * Push the scrollback (oldest first) followed by the grid rows, a row at a
//!   time, so a long scrollback is never held unpacked whole, and split the
//!   output the same way: the last `height` rows are the new grid, the rest is
//!   the new scrollback, and if fewer than `height` rows come out the grid is
//!   padded with blank rows at the bottom (the reflow drops the blank rows
//!   below the content, [`content_end`]). The rows come out at most `cols`
//!   cells wide, ending at their last copied cell: pad the grid's to the full
//!   width ([`Line::pad`]); the scrollback keeps rows trimmed anyway.
//! * Then clamp every tracked point: rows to the new height (a row equal to the
//!   result length means the point was below the content), columns to `cols -
//!   1`.
//! * A cursor that was below the content goes to the first row *after* the
//!   reflowed content; if that is the row past the bottom of the grid, put the
//!   cursor on the last row and scroll one line up, pushing the top row into
//!   the scrollback.
//! * With OSC 133 shell integration and prompt redrawing enabled (no
//!   `redraw=0`), save the lines from the prompt mark nearest above the cursor
//!   down to the bottom of the grid, blank them, reflow, then paste the saved
//!   lines back *unreflowed* starting at `cursor.row -
//!   rows_saved_above_cursor`: the shell is about to redraw the prompt, and
//!   keeping it in place avoids a flicker. Scanning upward stops at the first
//!   `Prompt::Start`/`Prompt::Secondary` (found) or `Prompt::Output` (no
//!   prompt, nothing to do). Prompts that never redraw (`OSC 133;A;…;redraw=0`)
//!   skip this entirely.
//! * A TSP surface anchor row (`Line::surface`) stays one row of its own,
//!   without text: it never joins the row above or below and is never dropped
//!   as blank.
//! * A prompt bar (`Line::bar`, drawn above its row) goes with the first row of
//!   its logical line, and a row carrying one is never dropped as blank.
//! * [`content_end`] preserves the start line of blank output: a tracked point
//!   at column 0 of a blank row that does not continue the row above keeps that
//!   row (see the marker rule below), so a cursor waiting on a fresh line keeps
//!   its place.

use crate::{
	cell::{Cell, Line, OutputTab, Prompt, Width},
	prompt_bar::RowBar,
	surface::SurfaceId,
};

/// Where a [`Reflow`] writes its rows, oldest first, as each is finished: the
/// screen sends all but the newest straight into its new scrollback.
pub(crate) trait Output {
	/// Rows written so far.
	fn len(&self) -> usize;
	/// Appends a finished row.
	fn push(&mut self, line: Line);
	/// Gives the written row `index` the prompt bar `bar` unless it has one: a
	/// bar arriving on a continuation row goes to the first row of its logical
	/// line, which may have been written already.
	fn put_bar(&mut self, index: usize, bar: RowBar);
}

/// Rewraps source rows to `cols` columns as they are pushed, writing the
/// result to an [`Output`].
///
/// The source rows are the scrollback (oldest first) followed by the grid
/// rows; only the first `end` of them are copied ([`content_end`]). Each
/// tracked point in `track` is a `(row, column)` index into the source rows
/// and is rewritten by [`Reflow::finish`] to its index into the output:
///
/// * points in the reflowed rows land on the cell they were on (a point in the
///   trailing blanks of its row lands past that row's last cell, clamped to the
///   last column);
/// * points in the blank rows *below* the content — which are dropped — are
///   rewritten to the row one past the output's end, so the caller can put the
///   cursor right after the reflowed content (or scroll it into view when the
///   grid is full);
/// * if there is no content at all, a point keeps its row and only the column
///   is clamped.
///
/// Rules: logical lines are joined across the wrap flag, the
/// blank rows below the content are dropped, the blank cells trailing every
/// physical row are dropped (a cell with no character is padding whatever its
/// background — a printed space is text), wide characters (and their spacers)
/// are never split across rows, the wrap flag of the result is recomputed,
/// prompt marks stay on the first row a logical line's text lands on, and
/// cells keep their characters, attributes and links.
///
/// OSC 66 blocks are copied whole: a block one row tall moves as a unit (like
/// a wide character, its cells and their offsets travel together), while a
/// block spanning rows is dropped — this crate reflows a row at a time and has
/// no scratch buffer for blocks, and keeping a fragment of one would leave the
/// grid inconsistent. See `unit_width`.
pub(crate) struct Reflow<'a, O: Output> {
	/// The rows being written.
	rewrap:       Rewrap<'a, O>,
	/// Source rows pushed so far.
	row:          usize,
	/// Source rows copied; the rest are the blank rows below the content.
	end:          usize,
	/// Whether the previous source row continues on the next.
	prev_wrapped: bool,
}

impl<'a, O: Output> Reflow<'a, O> {
	/// A reflow writing `cols`-wide rows to `out`, copying the first `end`
	/// source rows ([`content_end`]) and tracking every point in `track`.
	pub(crate) fn new(out: O, cols: usize, track: &'a mut [(usize, usize)], end: usize) -> Self {
		Self { rewrap: Rewrap::new(out, cols.max(1), track), row: 0, end, prev_wrapped: false }
	}

	/// Rewraps the next source row (dropping it past `end`).
	pub(crate) fn push(&mut self, mut source: Line) {
		let row = self.row;
		self.row += 1;
		if row >= self.end {
			return;
		}
		let rewrap = &mut self.rewrap;
		let cols = rewrap.cols;
		let x_limit = limit(&source);
		if source.surface.is_some() && x_limit == 0 && !source.wrapped {
			// A blank surface anchor ends the row before it and stands alone,
			// without text; the next source row starts afresh.
			rewrap.pending = source.prompt;
			rewrap.pending_surface = source.surface;
			rewrap.next_row(false);
			let anchor = (rewrap.out.len(), 0);
			rewrap.assign_rest(row, anchor);
			rewrap.pending = Prompt::None;
			self.prev_wrapped = false;
			return;
		}
		// A row that continues the one above carries on in the row being
		// filled; a row carrying a surface anchor with output text starts a
		// fresh row so its anchor stays on the first row of that output.
		let newline = !self.prev_wrapped || source.surface.is_some();
		self.prev_wrapped = source.wrapped;
		rewrap.pending = source.prompt;
		if source.surface.is_some() {
			rewrap.pending_surface = source.surface;
		}
		if newline {
			rewrap.next_row(false);
			rewrap.first = rewrap.out.len();
		}
		rewrap.put_bar(source.bar.take());
		// Where this row's text starts: tracked points of rows that place
		// nothing (blank lines) anchor here.
		let anchor = (rewrap.out.len(), rewrap.row.cells().len());
		if newline
			&& !source.wrapped
			&& x_limit <= cols
			&& source.cells()[..x_limit]
				.iter()
				.all(|cell| cell.multicell().is_none())
		{
			// A logical line of one row that fits comes out as it went in
			// (most of a scrollback): the row moves whole, its trailing
			// blanks dropped, and its tracked points keep their columns.
			source.truncate(x_limit);
			rewrap.row = source;
			rewrap.assign_rest(row, anchor);
			rewrap.pending = Prompt::None;
			return;
		}
		if newline {
			// Filled cell by cell from here: room for a whole row at once.
			rewrap.row = Line::from_cells(Vec::with_capacity(cols));
		}
		let mut src = 0;
		while src < x_limit {
			if rewrap.row.cells().len() == cols {
				rewrap.next_row(true);
			}
			// Narrow cells go a run at a time, as far as the row has room.
			let room = (cols - rewrap.row.cells().len()).min(x_limit - src);
			let run = source.cells()[src..src + room]
				.iter()
				.take_while(|cell| {
					cell.width() != Width::Wide
						&& cell.multicell().is_none()
						&& cell.output_tab().is_none()
				})
				.count();
			if run > 0 {
				rewrap.assign(row, src, run, x_limit);
				rewrap
					.row
					.extend_cells(&source.cells()[src..src + run], &source);
				src += run;
				continue;
			}
			let width = unit_width(source.cells(), src);
			if width > cols && source.cells()[src].output_tab().is_some() {
				// The HT no longer fits on any row. Keep its display spaces,
				// not fragments claiming to be an intact source character.
				source.dissolve_output_tab(src);
				continue;
			}
			if width == 0 {
				// A cell of a block that is not copied whole: either a
				// non-origin cell of a block whose origin comes with it, or
				// any cell of a multi-row block (dropped, see `unit_width`).
				// The cell carries no text of its own, but it must not leave a
				// half-copied block behind.
				source.set(src, Cell::default());
				rewrap.assign(row, src, 1, x_limit);
				src += 1;
				continue;
			}
			if width > cols || width > source.cells().len() - src {
				// A character wider than the grid — or a block whose cells do
				// not all exist in this row, which a fitted row never holds —
				// has nowhere to go: kitty drops it, leaving the columns blank.
				rewrap.assign(row, src, width, x_limit);
				src += width;
				continue;
			}
			if rewrap.row.cells().len() + width > cols {
				// A wide character whose spacer does not fit moves down whole.
				rewrap.next_row(true);
			}
			rewrap.assign(row, src, width, x_limit);
			rewrap
				.row
				.extend_cells(&source.cells()[src..src + width], &source);
			src += width;
		}
		rewrap.assign_rest(row, anchor);
		rewrap.pending = Prompt::None;
	}

	/// Completes the last row and rewrites the tracked points (see
	/// [`Reflow`]), handing the output back.
	pub(crate) fn finish(self) -> O {
		self.rewrap.finish(self.end)
	}
}

/// How many leading source rows a [`Reflow`] copies: the first `content`
/// (through the last row holding content, see [`content_rows`]), and through
/// any blank row a tracked point waits at column 0 of when that row does not
/// continue the row above, so a cursor waiting on a line the shell is about to
/// draw on is not swallowed by the reflow. `row` looks source rows up by index.
#[must_use]
pub(crate) fn content_end<'l>(
	content: usize,
	track: &[(usize, usize)],
	row: impl Fn(usize) -> Option<&'l Line>,
) -> usize {
	let mut end = content;
	for &(at, col) in track {
		if col == 0
			&& let Some(line) = row(at)
			&& (at == 0 || row(at - 1).is_some_and(|above| !above.wrapped))
			&& line.cells().first().is_none_or(|cell| cell.is_blank())
		{
			end = end.max(at + 1);
		}
	}
	end
}

/// Whether `line` holds content: a cell with a character, a surface anchor
/// or a prompt bar. A row of colored blanks is empty (only characters count,
/// whatever the background).
#[must_use]
pub(crate) fn has_content(line: &Line) -> bool {
	line.surface.is_some() || line.bar.is_some() || line.cells().iter().any(|cell| !cell.is_blank())
}

/// The number of leading rows of `lines` that hold content ([`has_content`]):
/// everything after is blank and dropped by a [`Reflow`].
#[must_use]
pub(crate) fn content_rows<'a>(
	mut lines: impl DoubleEndedIterator<Item = &'a Line> + ExactSizeIterator,
) -> usize {
	lines.rposition(has_content).map_or_default(|row| row + 1)
}

/// How many cells of `line` take part in the reflow.
///
/// The trailing blanks of every physical row are dropped, exactly as kitty
/// does when it sets up a source line: a cell with no character (`'\0'`) is
/// padding, whatever its background, while a printed space is text. The one
/// exception is the spacer of a wide character, which this crate stores as its
/// own cell: dropping it would leave a wide character without its second
/// column (kitty keeps the pair together while copying).
fn limit(line: &Line) -> usize {
	let cells = line.cells();
	let mut len = cells.len();
	while len > 0 {
		let cell = cells[len - 1];
		if cell.width() == Width::Spacer || !cell.is_blank() {
			break;
		}
		len -= 1;
	}
	len
}

/// The cells the character at `cells[at]` occupies: two for a wide character
/// followed by its spacer, the whole block for an OSC 66 block's top-left
/// cell, one for anything else, and zero for a cell that is not copied on its
/// own.
///
/// A block is copied whole: a one-row block (a plain wide character included)
/// moves as a unit, cells that are not its top-left one (its other columns, and
/// every cell of a multi-row block) return zero so the loop clears them, and a
/// multi-row block is dropped — this crate does not reproduce kitty's
/// scratch-buffer machinery
/// for blocks spanning rows, so keeping a fragment of one would leave the grid
/// inconsistent.
fn unit_width(cells: &[Cell], at: usize) -> usize {
	if let Some(tab) = cells[at].output_tab() {
		return match tab {
			OutputTab::Head(len) => usize::from(len),
			OutputTab::Tail(_) => 0,
		};
	}
	let Some(block) = cells[at].multicell() else {
		return if cells[at].width() == Width::Wide
			&& cells
				.get(at + 1)
				.is_some_and(|cell| cell.width() == Width::Spacer)
		{
			2
		} else {
			1
		};
	};
	if !block.is_origin() || block.cells_high() > 1 {
		return 0;
	}
	usize::from(block.cells_wide())
}

/// A reflow in progress, writing fresh `cols`-wide rows.
struct Rewrap<'a, O: Output> {
	/// Columns of every row produced.
	cols:            usize,
	/// Destination rows completed so far, oldest first.
	out:             O,
	/// The destination row being filled (its cells and their continuation
	/// text; the row's other fields are set when it is taken).
	row:             Line,
	/// Whether `row` is a started destination row.
	started:         bool,
	/// Mark of the row being filled, fixed when it was started.
	mark:            Prompt,
	/// Mark the next started row takes (the source row being reflowed).
	pending:         Prompt,
	/// Surface anchored by the row being filled.
	surface:         Option<SurfaceId>,
	/// Surface the next started row anchors.
	pending_surface: Option<SurfaceId>,
	/// Prompt bar of the row being filled.
	bar:             Option<RowBar>,
	/// Index in `out` of the first row of the logical line being copied.
	first:           usize,
	/// The tracked points; rewritten by [`Rewrap::finish`].
	track:           &'a mut [(usize, usize)],
	/// Where each tracked point went, `None` until the copy loop places it.
	dest:            Vec<Option<(usize, usize)>>,
}

impl<'a, O: Output> Rewrap<'a, O> {
	/// A reflow writing `cols`-wide rows to `out`, tracking every point in
	/// `track`.
	fn new(out: O, cols: usize, track: &'a mut [(usize, usize)]) -> Self {
		let dest = vec![None; track.len()];
		Self {
			cols,
			out,
			row: Line::default(),
			started: false,
			mark: Prompt::None,
			pending: Prompt::None,
			surface: None,
			pending_surface: None,
			bar: None,
			first: 0,
			track,
			dest,
		}
	}

	/// Completes the row being filled and starts a fresh one. The row just
	/// finished continues on the new one when `continued`, which is the wrap
	/// flag the renderer and the next reflow use.
	fn next_row(&mut self, continued: bool) {
		if self.started {
			let done = self.take_row(continued);
			self.out.push(done);
		}
		self.started = true;
		self.mark = std::mem::take(&mut self.pending);
		self.surface = self.pending_surface.take();
	}

	/// Puts a source row's prompt bar on the first row of its logical line,
	/// unless that row has one already.
	fn put_bar(&mut self, bar: Option<RowBar>) {
		let Some(bar) = bar else { return };
		if self.first < self.out.len() {
			self.out.put_bar(self.first, bar);
		} else if self.bar.is_none() {
			self.bar = Some(bar);
		}
	}

	/// Takes the row being filled and leaves an empty one to continue in:
	/// with a buffer when `continued` (the rest of the logical line fills it
	/// cell by cell), without one otherwise (the next source row may move in
	/// whole, see [`Reflow::push`]).
	fn take_row(&mut self, continued: bool) -> Line {
		let next = if continued {
			Line::from_cells(Vec::with_capacity(self.cols))
		} else {
			Line::default()
		};
		let mut line = std::mem::replace(&mut self.row, next);
		line.wrapped = continued;
		line.prompt = self.mark;
		line.surface = self.surface;
		line.bar = self.bar.take();
		line
	}

	/// Completes the last row and rewrites `track` with the new positions.
	fn finish(mut self, content_end: usize) -> O {
		if self.started {
			let done = self.take_row(false);
			self.out.push(done);
		}
		let cols = self.cols;
		let dest = std::mem::take(&mut self.dest);
		for (i, point) in self.track.iter_mut().enumerate() {
			*point = match dest[i] {
				Some(at) => at,
				// Below the content: report it one row past the result (the
				// caller puts the cursor there and scrolls if it must).
				None if content_end > 0 => (self.out.len(), point.1.min(cols - 1)),
				// Nothing was reflowed: keep the row, the caller clamps it.
				None => (point.0, point.1.min(cols - 1)),
			};
		}
		self.out
	}

	/// Records where the cells `src..src + width` of source row `row` are
	/// placed for every tracked point they cover.
	///
	/// A point in the row's trailing blanks (`col >= x_limit`) is placed
	/// relative to this run of cells too, so — as in kitty — the last run of
	/// the row wins, which leaves such a point just past the row's text.
	fn assign(&mut self, row: usize, src: usize, width: usize, x_limit: usize) {
		let (dest_row, dest_col, cols) = (self.out.len(), self.row.cells().len(), self.cols);
		let track: &[(usize, usize)] = &*self.track;
		for (i, &(y, x)) in track.iter().enumerate() {
			if y == row && src <= x && (x < src + width || x >= x_limit) {
				self.dest[i] = Some((dest_row, (dest_col + (x - src)).min(cols - 1)));
			}
		}
	}

	/// Records a row's own position for the tracked points the copy loop did
	/// not place (a blank row, which contributes no cells).
	fn assign_rest(&mut self, row: usize, anchor: (usize, usize)) {
		let cols = self.cols;
		let track: &[(usize, usize)] = &*self.track;
		for (i, &(y, x)) in track.iter().enumerate() {
			if y == row && self.dest[i].is_none() {
				self.dest[i] = Some((anchor.0, (anchor.1 + x).min(cols - 1)));
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::cell::{Attrs, Color, Multicell};

	impl Output for Vec<Line> {
		fn len(&self) -> usize {
			Self::len(self)
		}

		fn push(&mut self, line: Line) {
			Self::push(self, line);
		}

		fn put_bar(&mut self, index: usize, bar: RowBar) {
			self[index].bar.get_or_insert(bar);
		}
	}

	/// `lines` rewrapped whole, every row then padded to the full width as
	/// the screen pads its grid's.
	fn reflow(lines: Vec<Line>, cols: usize, track: &mut [(usize, usize)]) -> Vec<Line> {
		let end = content_end(content_rows(lines.iter()), track, |row| lines.get(row));
		let cols = cols.max(1);
		let mut reflow = Reflow::new(Vec::new(), cols, track, end);
		for line in lines {
			reflow.push(line);
		}
		let mut out = reflow.finish();
		for line in &mut out {
			assert!(line.cells().len() <= cols, "a row wider than the grid");
			line.pad(cols);
		}
		out
	}

	/// The cells of `text`; `世` is two columns wide like any CJK ideograph.
	fn cells(text: &str) -> Vec<Cell> {
		let mut out = Vec::new();
		for ch in text.chars() {
			let mut cell = Cell::default();
			cell.set_ch(ch);
			if ch == '世' {
				cell.set_width(Width::Wide);
				out.push(cell);
				let mut spacer = Cell::default();
				spacer.set_width(Width::Spacer);
				out.push(spacer);
			} else {
				out.push(cell);
			}
		}
		out
	}

	/// A `cols`-wide row holding `text`, padded with erased blanks.
	fn row(text: &str, cols: usize, wrapped: bool) -> Line {
		let mut line = Line::from_cells(cells(text));
		line.wrapped = wrapped;
		line.cells_mut().resize(cols, Cell::default());
		line
	}

	/// `text` laid out in `cols`-wide rows; every row but the last is wrapped.
	fn layout(text: &str, cols: usize) -> Vec<Line> {
		let chars: Vec<char> = text.chars().collect();
		let rows = chars.len().div_ceil(cols);
		chars
			.chunks(cols)
			.enumerate()
			.map(|(i, chunk)| row(&chunk.iter().collect::<String>(), cols, i + 1 < rows))
			.collect()
	}

	/// A row's text with the trailing blanks removed.
	fn row_text(line: &Line) -> String {
		let mut out = String::new();
		for col in 0..line.cells().len() {
			line.push_text(col, &mut out);
		}
		let end = out.trim_end_matches(' ').len();
		out.truncate(end);
		out
	}

	/// Every row's text (trailing blanks removed), for comparing layouts.
	fn rows(lines: &[Line]) -> Vec<String> {
		lines.iter().map(row_text).collect()
	}

	/// The whole text: rows joined without separators, with the padding of the
	/// last row dropped.
	fn text(lines: &[Line]) -> String {
		let mut out = String::new();
		for line in lines {
			for col in 0..line.cells().len() {
				line.push_text(col, &mut out);
			}
		}
		let end = out.trim_end_matches(' ').len();
		out.truncate(end);
		out
	}

	#[test]
	fn narrowing_and_widening_round_trips_a_paragraph() {
		const PARA: &str = "The quick brown fox jumps over the lazy dog, and then it does it again.";
		// The paragraph on screen, with blank rows below the content.
		let mut screen = layout(PARA, 10);
		screen.extend((0..3).map(|_| Line::blank(10, Color::Default)));

		let narrow = reflow(screen, 6, &mut []);
		assert_eq!(text(&narrow), PARA);
		assert_eq!(rows(&narrow), layout(PARA, 6).iter().map(row_text).collect::<Vec<_>>());
		assert!(narrow[..narrow.len() - 1].iter().all(|line| line.wrapped));
		assert!(!narrow[narrow.len() - 1].wrapped);

		let back = reflow(narrow, 10, &mut []);
		assert_eq!(rows(&back), layout(PARA, 10).iter().map(row_text).collect::<Vec<_>>());
		assert_eq!(back.len(), layout(PARA, 10).len());
	}

	#[test]
	fn narrowing_then_widening_reproduces_the_layout() {
		// Letters only, so no space can sit on a wrap point: whatever route the
		// width takes, the rows must come back exactly.
		let letters: String = ('a'..='z').cycle().take(53).collect();
		for width in 3..=12 {
			let source = layout(&letters, width);
			assert_eq!(text(&source), letters);
			for narrower in 1..width {
				let narrow = reflow(source.clone(), narrower, &mut []);
				assert_eq!(text(&narrow), letters, "narrowing {width} -> {narrower}");
				for wider in narrower..=14 {
					let back = reflow(narrow.clone(), wider, &mut []);
					assert_eq!(
						rows(&back),
						rows(&layout(&letters, wider)),
						"width {width} -> {narrower} -> {wider}"
					);
					assert!(back[..back.len() - 1].iter().all(|line| line.wrapped));
				}
			}
		}
	}

	#[test]
	fn widening_joins_wrapped_rows() {
		// A wrapped row is full, and the next row continues it.
		let lines = vec![row("abcd", 4, true), row("ef", 4, false)];
		let out = reflow(lines, 8, &mut []);
		assert_eq!(rows(&out), ["abcdef"]);
		assert!(!out[0].wrapped);
	}

	#[test]
	fn a_space_at_a_wrap_point_is_not_dropped() {
		// The trailing space of the wrapped row is text, not padding: it must
		// survive being joined with the row below.
		let lines = vec![row("abc ", 4, true), row("de", 4, false)];
		let out = reflow(lines, 4, &mut []);
		assert_eq!(text(&out), "abc de");
		assert_eq!(out.len(), 2);
		assert!(out[0].wrapped && !out[1].wrapped);
	}

	#[test]
	fn a_wide_char_moves_down_when_its_spacer_does_not_fit() {
		let lines = vec![row("aa世b", 5, false), Line::blank(5, Color::Default)];
		let out = reflow(lines, 3, &mut []);
		assert_eq!(rows(&out), ["aa", "世b"]);
		assert!(out[0].wrapped && !out[1].wrapped);
		assert_eq!(out[1].cells()[0].width(), Width::Wide);
		assert_eq!(out[1].cells()[1].width(), Width::Spacer);
		assert!(out[0].cells()[2].is_blank());
	}

	#[test]
	fn a_wide_char_fills_the_last_columns_of_a_row() {
		let out = reflow(vec![row("ab世", 4, false)], 4, &mut []);
		assert_eq!(rows(&out), ["ab世"]);
		assert_eq!(out.len(), 1);
		assert!(!out[0].wrapped);
	}

	#[test]
	fn a_wide_char_wider_than_the_grid_is_dropped() {
		let out = reflow(vec![row("a世b", 4, false)], 1, &mut []);
		assert_eq!(rows(&out), ["a", "b"]);
		assert!(out[0].wrapped);
		assert_eq!(out[1].cells()[0].ch(), 'b');
	}

	#[test]
	fn cursor_tracking_mid_line_and_in_trailing_blanks() {
		// "abcdefghij" wrapped over two 8-wide rows; the grid narrows to 5.
		let lines = vec![row("abcdefgh", 8, true), row("ij", 8, false)];
		let mut track = [(1, 1), (1, 6)];
		let out = reflow(lines, 5, &mut track);
		assert_eq!(rows(&out), ["abcde", "fghij"]);
		assert_eq!(track[0], (1, 4)); // on 'j', now the last column
		assert_eq!(track[1], (1, 4)); // in the blanks: clamped to the last column
	}

	#[test]
	fn cursor_tracking_keeps_its_column_when_the_width_is_unchanged() {
		let lines = vec![row("abc", 8, false), Line::blank(8, Color::Default)];
		let mut track = [(0, 6)];
		let out = reflow(lines, 8, &mut track);
		assert_eq!(rows(&out), ["abc"]);
		assert_eq!(track[0], (0, 6));
	}

	#[test]
	fn a_point_below_the_content_is_reported_past_the_end() {
		let lines =
			vec![row("ab", 6, false), Line::blank(6, Color::Default), Line::blank(6, Color::Default)];
		let mut track = [(2, 3)];
		let out = reflow(lines, 6, &mut track);
		assert_eq!(rows(&out), ["ab"]);
		assert_eq!(track[0], (1, 3)); // one past the single row produced
	}

	#[test]
	fn a_cursor_at_column_zero_keeps_its_blank_row() {
		let lines =
			vec![row("ab", 6, false), Line::blank(6, Color::Default), Line::blank(6, Color::Default)];
		let mut track = [(2, 0)];
		let out = reflow(lines, 6, &mut track);
		assert_eq!(rows(&out), ["ab", "", ""]);
		assert_eq!(track[0], (2, 0));
	}

	#[test]
	fn a_fully_blank_grid_keeps_the_points_where_they_were() {
		let lines = vec![Line::blank(4, Color::Default), Line::blank(4, Color::Default)];
		let mut track = [(1, 2)];
		let out = reflow(lines, 4, &mut track);
		assert!(out.is_empty());
		assert_eq!(track[0], (1, 2));
	}

	#[test]
	fn prompt_marks_stay_on_the_first_row_of_a_logical_line() {
		let mut first = row("> he", 4, true);
		first.prompt = Prompt::Start;
		let mut second = row("llo", 4, false);
		second.prompt = Prompt::Output;
		let out = reflow(vec![first, second], 3, &mut []);
		assert_eq!(rows(&out), ["> h", "ell", "o"]);
		assert_eq!(out[0].prompt, Prompt::Start);
		assert_eq!(out[1].prompt, Prompt::None);
		// The mark of the row the text continued from lands where that row's
		// text starts in the new layout.
		assert_eq!(out[2].prompt, Prompt::Output);
	}

	#[test]
	fn interior_empty_lines_are_kept_and_trailing_ones_dropped() {
		let blank = || Line::blank(4, Color::Default);
		let lines = vec![row("a", 4, false), blank(), row("b", 4, false), blank(), blank()];
		let out = reflow(lines, 4, &mut []);
		assert_eq!(rows(&out), ["a", "", "b"]);
		assert!(out.iter().all(|line| !line.wrapped));
	}

	#[test]
	fn characters_attributes_and_links_survive() {
		let mut lines = vec![row("abcd", 4, false)];
		let mut pen = lines[0].cells()[1].pen();
		pen.attrs.insert(Attrs::BOLD);
		pen.fg = Color::Indexed(3);
		lines[0].cells_mut()[1].set_pen(&pen);
		lines[0].cells_mut()[2].set_link(7);
		lines[0].set_extra(3, Some("e\u{301}"));
		let out = reflow(lines, 2, &mut []);
		assert_eq!(row_text(&out[1]), "cde\u{301}");
		assert_eq!(out[0].cells()[1].ch(), 'b');
		assert!(out[0].cells()[1].pen().attrs.contains(Attrs::BOLD));
		assert_eq!(out[0].cells()[1].pen().fg, Color::Indexed(3));
		assert_eq!(out[1].cells()[0].ch(), 'c');
		assert_eq!(out[1].cells()[0].link(), 7);
		assert_eq!(out[1].cells()[1].ch(), 'd');
		assert_eq!(out[1].extra(1), Some("e\u{301}"));
	}

	#[test]
	fn content_rows_stops_after_the_last_row_with_content() {
		let blank = || Line::blank(3, Color::Default);
		assert_eq!(content_rows([row("a", 3, false), blank(), blank()].iter()), 1);
		assert_eq!(content_rows([blank(), blank()].iter()), 0);
		assert_eq!(content_rows([].iter()), 0);
		// A colored blank is still blank (kitty counts only the character).
		assert_eq!(content_rows([Line::blank(3, Color::Indexed(1))].iter()), 0);
		// A printed space is content.
		let mut printed = Line::blank(3, Color::Default);
		printed.cells_mut()[2].set_ch(' ');
		assert_eq!(content_rows([printed].iter()), 1);
	}

	#[test]
	fn a_printed_space_is_never_trimmed() {
		// A space printed on the last row of a logical line is text, and the
		// blanks after it are padding.
		let mut line = row("ab", 4, false);
		line.set(2, Cell::default());
		line.cells_mut()[2].set_ch(' ');
		let out = reflow(vec![line], 4, &mut []);
		assert_eq!(out[0].cells()[2].ch(), ' ');
		assert!(out[0].cells()[3].is_blank());
	}

	#[test]
	fn erased_blanks_are_trimmed_on_every_row() {
		// A wide character pushed to the next row leaves blanks behind; they
		// must not come back as text when the row is widened again.
		let narrow = reflow(vec![row("aa世b", 5, false)], 3, &mut []);
		assert_eq!(rows(&narrow), ["aa", "世b"]);
		assert!(narrow[0].cells()[2].is_blank());
		let wide = reflow(narrow, 5, &mut []);
		assert_eq!(rows(&wide), ["aa世b"]);
		assert_eq!(wide.len(), 1);
	}

	#[test]
	fn a_zero_width_grid_still_produces_rows() {
		let out = reflow(vec![row("ab", 2, false)], 0, &mut []);
		assert_eq!(out.len(), 2);
		assert!(out[0].wrapped && !out[1].wrapped);
	}

	/// Places an OSC 66 block of `text` (`width` scaled cells wide, `scale`
	/// rows tall) with its origin at (`at`, 0) of `lines`.
	fn place_block(lines: &mut [Line], text: &str, width: u8, scale: u8, at: usize) {
		let block = Multicell::new(width, scale, 0, 0, 0, 0, true).expect("a block");
		let wide = usize::from(block.cells_wide());
		let mut chars = text.chars();
		let first = chars.next().unwrap_or('\0');
		let rest = chars.as_str();
		for y in 0..usize::from(scale).min(lines.len()) {
			for x in at..(at + wide).min(lines[y].cells().len()) {
				let mut cell = Cell::default();
				cell.set_multicell(Some(block.offset((x - at) as u8, y as u8)));
				lines[y].set(x, cell);
			}
		}
		lines[0].cells_mut()[at].set_ch(first);
		lines[0].set_extra(at, (!rest.is_empty()).then_some(rest));
	}

	#[test]
	fn a_one_row_block_moves_whole_or_is_dropped() {
		// The block does not fit after "ab": it moves to the next row intact.
		let mut line = row("ab", 5, false);
		place_block(std::slice::from_mut(&mut line), "XY", 2, 1, 2);
		let out = reflow(vec![line], 3, &mut []);
		assert_eq!(rows(&out), ["ab", "XY"]);
		assert!(out[0].wrapped && !out[1].wrapped);
		assert_eq!(out[1].cells()[0].ch(), 'X');
		assert!(
			out[1].cells()[0]
				.multicell()
				.is_some_and(Multicell::is_origin)
		);
		assert_eq!(out[1].cells()[1].ch(), '\0');
		assert_eq!(out[1].cells()[1].multicell().map(Multicell::x), Some(1));
		// A block wider than the new grid is dropped, leaving blanks. The row
		// it would have started stays, as for any text too wide to place.
		let mut line = row("a", 5, false);
		place_block(std::slice::from_mut(&mut line), "XY", 2, 1, 1);
		let out = reflow(vec![line], 1, &mut []);
		assert_eq!(rows(&out), ["a", ""]);
		assert!(
			out.iter()
				.all(|line| line.cells().iter().all(|cell| cell.multicell().is_none()))
		);
	}

	#[test]
	fn a_block_that_fits_is_kept_as_a_unit() {
		let mut line = row("", 5, false);
		place_block(std::slice::from_mut(&mut line), "XY", 2, 1, 0);
		let out = reflow(vec![line], 5, &mut []);
		assert_eq!(rows(&out), ["XY"]);
		assert_eq!(out[0].cells()[0].ch(), 'X');
		assert!(out[0].cells()[1].multicell().is_some());
	}

	#[test]
	fn a_multi_row_block_is_dropped_by_reflow() {
		// A block spanning rows cannot be rewrapped a row at a time; it is
		// dropped whole rather than left half-copied. Its second row stays as
		// the blank grid row it now is, like any interior empty line.
		let mut lines = vec![row("ab", 5, false), Line::blank(5, Color::Default)];
		place_block(&mut lines, "X", 1, 2, 2);
		let out = reflow(lines, 5, &mut []);
		assert_eq!(rows(&out), ["ab", ""]);
		assert_eq!(out.len(), 2);
		assert!(
			out.iter()
				.all(|line| line.cells().iter().all(|cell| cell.multicell().is_none()))
		);
	}
}
