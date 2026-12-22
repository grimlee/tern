//! Synchronized updates (?2026, or DCS BSU/ESU): while a program holds one,
//! renderers draw the screen as the update began. The screen itself goes on
//! parsing, so queries inside an update are answered at once, and a frame the
//! program completes shows however its output was split into reads: an update
//! that ends and the next that begins in one read leave the frame between
//! them frozen.

use std::sync::atomic::Ordering;

use super::{CursorShape, Marker, NEXT_VERSION, Run, Screen, Selection};
use crate::cell::{Color, Line};

/// The live screen as a synchronized update began: its [`Frame`] and what
/// draws over it.
#[derive(Debug)]
pub(super) struct Frozen {
	/// The frame's [`Shown::version`], one no screen state had before.
	version:        u64,
	/// What it draws.
	frame:          Frame,
	/// The absolute line number of the first row.
	first:          u64,
	/// The selection.
	selection:      Option<Selection>,
	/// The marker.
	marker:         Option<Marker>,
	/// The marker's version.
	marker_version: u64,
}

/// What a held synchronized update draws: the grid's rows and the cursor,
/// all a snapshot carries of the update ([`Screen::save`]).
#[derive(Debug)]
pub(super) struct Frame {
	/// The grid's rows.
	pub(super) lines:       Vec<Line>,
	/// The cursor's (row, column), shown or hidden ([`Screen::cursor_cell`]).
	pub(super) cursor:      Option<(u16, u16)>,
	/// Whether the cursor was shown (DECTCEM).
	pub(super) show_cursor: bool,
	/// [`Screen::cursor_shape`].
	pub(super) shape:       CursorShape,
	/// [`Screen::cursor_shape_set`].
	pub(super) shape_set:   bool,
	/// [`Screen::cursor_blink`].
	pub(super) blink:       bool,
}

impl Screen {
	/// Whether a synchronized update is in progress (?2026 / BSU): renderers
	/// draw [`Screen::shown`], the screen as the update began.
	#[must_use]
	pub const fn synchronized(&self) -> bool {
		self.modes.synchronized
	}

	/// What renderers draw: the live screen or, while a synchronized update
	/// holds, the screen as the update began. A viewport scrolled back shows
	/// the live screen (kitty ends the update on a scroll).
	#[must_use]
	pub fn shown(&self) -> Shown<'_> {
		Shown { screen: self, frozen: self.vt.frozen.as_ref().filter(|_| self.scroll.offset == 0) }
	}

	/// The held synchronized update's [`Shown::version`], new for every
	/// update, or `None` when none holds: how [`crate::Terminal::pump`] tells
	/// an update that just began from the one it is timing.
	pub(crate) fn held_frame(&self) -> Option<u64> {
		self.vt.frozen.as_ref().map(|frozen| frozen.version)
	}

	/// Begins (BSU) or ends (ESU) a synchronized update. Beginning one
	/// freezes what renderers draw, unless one already holds (as in kitty),
	/// and marks the running command as drawing in the cells
	/// ([`Screen::command_drew`]).
	pub(super) fn set_synchronized(&mut self, on: bool) {
		self.modes.synchronized = on;
		if !on {
			self.vt.frozen = None;
			return;
		}
		self.shell.command_drew = true;
		if self.vt.frozen.is_none() {
			self.freeze();
		}
	}

	/// Ends a held synchronized update, e.g. when the embedder's timeout
	/// expires.
	pub(crate) fn clear_synchronized(&mut self) {
		self.set_synchronized(false);
	}

	/// Fits a held frame to a resize: its rows take the new size as the
	/// alternate screen's do (truncate/pad, the cursor clamped), so renderers
	/// go on drawing the frame the update began on rather than leaking the
	/// half-drawn one the program has in flight. Nothing when no update holds:
	/// the update still ends on its own (ESU or [`crate::pty::SYNC_TIMEOUT`]).
	pub(super) fn fit_held(&mut self, cols: usize, rows: usize) {
		let Some(frozen) = self.vt.frozen.as_mut() else {
			return;
		};
		let frame = &mut frozen.frame;
		for line in &mut frame.lines {
			line.fit(cols);
		}
		frame
			.lines
			.resize_with(rows, || Line::blank(cols, Color::Default));
		let last = |n: usize| u16::try_from(n.saturating_sub(1)).unwrap_or(u16::MAX);
		frame.cursor = frame
			.cursor
			.map(|(row, col)| (row.min(last(rows)), col.min(last(cols))));
	}

	/// Freezes what renderers draw as the live screen is now.
	pub(super) fn freeze(&mut self) {
		self.hold(Frame {
			lines:       self.grid.iter().cloned().collect(),
			cursor:      self.cursor_cell_at(0),
			show_cursor: self.modes.show_cursor,
			shape:       self.look.cursor_shape,
			shape_set:   self.look.cursor_shape_set,
			blink:       self.modes.cursor_blink,
		});
	}

	/// Holds `frame` as what renderers draw, under the live screen's
	/// selection and marker; a snapshot restores the frame it carried so.
	pub(super) fn hold(&mut self, frame: Frame) {
		self.vt.frozen = Some(Frozen {
			version: NEXT_VERSION.fetch_add(1, Ordering::Relaxed),
			frame,
			first: self.scroll.pushed,
			selection: self.selection.range(),
			marker: self.scroll.marker.clone(),
			marker_version: self.scroll.marker_version,
		});
	}

	/// The frame a held synchronized update draws; `None` when none holds.
	pub(super) fn held(&self) -> Option<&Frame> {
		self.vt.frozen.as_ref().map(|frozen| &frozen.frame)
	}
}

/// What renderers draw of a [`Screen`] ([`Screen::shown`]): the live screen,
/// or the frame a held synchronized update froze. What reads the screen's
/// text (search, copying, links) reads the live screen instead.
#[derive(Clone, Copy, Debug)]
pub struct Shown<'a> {
	screen: &'a Screen,
	frozen: Option<&'a Frozen>,
}

impl Shown<'_> {
	/// [`Screen::version`] of what shows: equal values read equal runs.
	#[must_use]
	pub const fn version(&self) -> u64 {
		match self.frozen {
			Some(frozen) => frozen.version,
			None => self.screen.version(),
		}
	}

	/// The absolute line number of a row of what shows.
	#[must_use]
	pub fn abs_row(&self, row: u16) -> u64 {
		match self.frozen {
			Some(frozen) => frozen.first + u64::from(row),
			None => self.screen.abs_row(usize::from(row)),
		}
	}

	/// Range-row counterpart of [`Shown::abs_row`].
	#[must_use]
	pub const fn abs_row_at_range(&self, row: i64) -> u64 {
		match self.frozen {
			Some(frozen) => frozen.first.wrapping_add_signed(row),
			None => self.screen.abs_row_at_range(row),
		}
	}

	/// [`Screen::row_stamp`] of what shows.
	#[must_use]
	pub fn row_stamp(&self, row: u16) -> u64 {
		match self.frozen {
			Some(frozen) => frozen.frame.lines.get(usize::from(row)).map_or(0, |line| {
				Screen::frozen_row_stamp(
					line,
					frozen.version,
					frozen.first + u64::from(row),
					frozen.selection,
					frozen.marker.is_some(),
					frozen.marker_version,
					self.screen.cols(),
				)
			}),
			None => self.screen.row_stamp(row),
		}
	}

	/// Range-row counterpart of [`Shown::row_stamp`].
	#[must_use]
	pub fn row_stamp_at_range(&self, row: i64) -> u64 {
		match self.frozen {
			Some(frozen) => usize::try_from(row)
				.ok()
				.and_then(|r| frozen.frame.lines.get(r))
				.map_or(0, |line| {
					Screen::frozen_row_stamp(
						line,
						frozen.version,
						frozen.first.wrapping_add_signed(row),
						frozen.selection,
						frozen.marker.is_some(),
						frozen.marker_version,
						self.screen.cols(),
					)
				}),
			None => self.screen.row_stamp_at_range(row),
		}
	}

	/// [`Screen::runs`] of what shows, with the text typed for a first prompt
	/// drawn ahead of the shell (`screen/ahead.rs`).
	#[must_use]
	pub fn runs(&self, row: u16) -> Vec<Run> {
		let Some(frozen) = self.frozen else {
			let mut runs = self.screen.runs(row);
			self.screen.ahead_text(row, &mut runs);
			return runs;
		};
		frozen
			.frame
			.lines
			.get(usize::from(row))
			.map_or_default(|line| {
				Screen::line_runs(
					line,
					frozen.selection,
					frozen.marker.as_ref(),
					frozen.first + u64::from(row),
				)
			})
	}

	/// Range-row counterpart of [`Shown::runs`].
	#[must_use]
	pub fn runs_at_range(&self, row: i64) -> Vec<Run> {
		let Some(frozen) = self.frozen else {
			let mut runs = self.screen.runs_at_range(row);
			if let Ok(vis) = u16::try_from(row + self.screen.scroll.offset as i64)
				&& usize::from(vis) < self.screen.rows
			{
				self.screen.ahead_text(vis, &mut runs);
			}
			return runs;
		};
		usize::try_from(row)
			.ok()
			.and_then(|r| frozen.frame.lines.get(r))
			.map_or_default(|line| {
				Screen::line_runs(
					line,
					frozen.selection,
					frozen.marker.as_ref(),
					frozen.first.wrapping_add_signed(row),
				)
			})
	}

	/// [`Screen::cursor`] of what shows.
	#[must_use]
	pub fn cursor(&self) -> Option<(u16, u16)> {
		match self.frozen {
			Some(frozen) => frozen.frame.cursor.filter(|_| frozen.frame.show_cursor),
			None => self.screen.cursor(),
		}
	}

	/// Range-row counterpart of [`Shown::cursor`].
	#[must_use]
	pub fn cursor_range(&self) -> Option<(i64, u16)> {
		match self.frozen {
			Some(frozen) => frozen
				.frame
				.cursor
				.filter(|_| frozen.frame.show_cursor)
				.map(|(r, c)| (i64::from(r), c)),
			None => self.screen.cursor_range(),
		}
	}

	/// [`Screen::cursor_cell`] of what shows.
	#[must_use]
	pub fn cursor_cell(&self) -> Option<(u16, u16)> {
		match self.frozen {
			Some(frozen) => frozen.frame.cursor,
			None => self.screen.cursor_cell(),
		}
	}

	/// Range-row counterpart of [`Shown::cursor_cell`].
	#[must_use]
	pub fn cursor_cell_range(&self) -> Option<(i64, u16)> {
		match self.frozen {
			Some(frozen) => frozen.frame.cursor.map(|(r, c)| (i64::from(r), c)),
			None => Some(self.screen.cursor_cell_range()),
		}
	}

	/// [`Screen::cursor_shape`] of what shows.
	#[must_use]
	pub const fn cursor_shape(&self) -> CursorShape {
		match self.frozen {
			Some(frozen) => frozen.frame.shape,
			None => self.screen.cursor_shape(),
		}
	}

	/// [`Screen::cursor_shape_set`] of what shows.
	#[must_use]
	pub const fn cursor_shape_set(&self) -> bool {
		match self.frozen {
			Some(frozen) => frozen.frame.shape_set,
			None => self.screen.cursor_shape_set(),
		}
	}

	/// [`Screen::cursor_blink`] of what shows.
	#[must_use]
	pub const fn cursor_blink(&self) -> bool {
		match self.frozen {
			Some(frozen) => frozen.frame.blink,
			None => self.screen.cursor_blink(),
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{Inbox, Terminal, pty::Silent};

	/// Row `row` of `shown` as text.
	fn text(shown: Shown<'_>, row: u16) -> String {
		shown.runs(row).into_iter().map(|run| run.text).collect()
	}

	#[test]
	fn a_held_update_shows_the_frame_it_began_on() {
		let mut s = Screen::new(10, 3);
		// One update ends and the next begins before it is drawn.
		s.feed(b"\x1b[?2026hone\x1b[?2026l\x1b[?2026h\r\x1b[K\x1b[?25ltw");
		assert_eq!(text(s.shown(), 0), "one");
		assert_eq!(s.shown().cursor(), Some((0, 3)));
		assert_eq!(s.runs(0)[0].text, "tw", "the live screen goes on parsing");
		s.feed(b"o\x1b[?2026l");
		assert_eq!(text(s.shown(), 0), "two");
		assert_eq!(s.shown().cursor(), None);
		// The DCS form; a BSU while an update holds keeps its frame.
		s.feed(b"\x1bP=1s\x1b\\\rsix\x1b[?2026h\rten");
		assert_eq!(text(s.shown(), 0), "two");
		s.feed(b"\x1bP=2s\x1b\\");
		assert_eq!(text(s.shown(), 0), "ten");
	}

	#[test]
	fn a_scroll_shows_the_live_screen_and_a_resize_fits_the_held_frame() {
		let mut s = Screen::with_config(4, 2, crate::Config {
			scrollback_lines: 10,
			..crate::Config::default()
		});
		s.feed(b"a\r\nb\r\nc\x1b[?2026h\r\nd");
		assert_eq!([text(s.shown(), 0), text(s.shown(), 1)], ["b", "c"]);
		s.scroll_display(2);
		assert_eq!([text(s.shown(), 0), text(s.shown(), 1)], ["a", "b"], "live, scrolled back");
		s.scroll_display(-2);
		assert_eq!(text(s.shown(), 1), "c", "held again at the live screen");
		// A resize keeps the update held, its frame fitted: the half-drawn
		// `d` stays hidden until the update ends.
		s.resize(5, 2);
		assert!(s.synchronized(), "the resize keeps the update held");
		assert_eq!([text(s.shown(), 0), text(s.shown(), 1)], ["b", "c"], "the frame is fitted");
		s.feed(b"\x1b[?2026l");
		assert_eq!(text(s.shown(), 1), "d");
	}

	#[test]
	fn the_terminal_draws_each_frame_back_to_back_updates_complete() {
		let inbox = Inbox::new();
		let mut term = Terminal::remote(Screen::new(10, 2), Silent, &inbox);
		let frame = |n: u32| format!("\x1b[H\x1b[2Jframe {n}\x1b[?2026l\x1b[?2026hjunk");
		inbox.push(format!("\x1b[?2026h{}", frame(1)).as_bytes());
		assert!(term.pump(), "the update began on a finished frame");
		assert_eq!(text(term.screen().shown(), 0), "frame 1");
		assert!(!term.pump(), "the same update holds");
		inbox.push(frame(2).as_bytes());
		assert!(term.pump(), "another update began on another finished frame");
		assert_eq!(text(term.screen().shown(), 0), "frame 2");
	}
}
