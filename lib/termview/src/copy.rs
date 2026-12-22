//! Selecting all and copying, with the copy feedback: flashes over what was
//! copied and the "Copied" chip.

use stencil_ui::{Tag, input::TextPos};

use super::*;

/// Result of [`Grid::copy_outcome`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyOutcome {
	/// Nothing was selected.
	None,
	/// Selection text was copied immediately.
	Copied,
	/// Selection crosses unloaded pages; copy will complete once they load.
	Deferred,
}

#[derive(Clone)]
struct PendingCopy {
	grid:        NodeId,
	selection:   stencil_ui::input::Selection,
	clear_after: bool,
	primary:     bool,
	containers:  Vec<NodeId>,
}

/// A paged transcript's Copy gate: never publish a partial document selection.
pub struct PagedCopy {
	missing: Box<dyn Fn(&Document) -> bool>,
	pending: Option<PendingCopy>,
}

impl PagedCopy {
	/// Binds the transcript's page lookup to its virtual container.
	pub fn bind(ui: &mut Document, main: NodeId, missing: impl Fn(&Document) -> bool + 'static) {
		ui.set_state(main, Self { missing: Box::new(missing), pending: None });
	}

	/// Only selected text matters: an unrelated viewport rebind can stay
	/// pending.
	fn ready(&self, ui: &Document, main: NodeId) -> bool {
		!(self.missing)(ui) && ui.missing_item_texts(main).is_empty()
	}

	/// Every `PagedCopy`-bound container intersected by `selection`.
	fn intersected_containers(
		ui: &Document,
		selection: stencil_ui::input::Selection,
	) -> Vec<NodeId> {
		let anchor = selection.anchor.node;
		let focus = selection.focus.node;
		let mut containers = Vec::new();
		let mut push_unique = |node: NodeId| {
			if !containers.contains(&node) {
				containers.push(node);
			}
		};
		let anchor_ancestors: Vec<NodeId> = ui.ancestors(anchor).collect();
		for &node in &anchor_ancestors {
			if ui.state::<Self>(node).is_some() {
				push_unique(node);
			}
		}
		if anchor == focus {
			return containers;
		}
		let mut lca = None;
		for node in ui.ancestors(focus) {
			if ui.state::<Self>(node).is_some() {
				push_unique(node);
			}
			if lca.is_none() && anchor_ancestors.contains(&node) {
				lca = Some(node);
			}
		}
		let Some(lca) = lca else {
			return containers;
		};
		// Pre-order DFS over `lca` to find any bound containers between
		// `anchor` and `focus` in document order.
		let mut stack = vec![lca];
		let mut in_range = false;
		while let Some(node) = stack.pop() {
			let boundary = node == anchor || node == focus;
			if boundary {
				in_range = !in_range;
			}
			if (in_range || boundary) && ui.state::<Self>(node).is_some() {
				push_unique(node);
			}
			let children = ui.children(node);
			for &child in children.iter().rev() {
				stack.push(child);
			}
		}
		containers
	}

	/// Queues this exact selection if its text still needs pages.
	fn defer(ui: &mut Document, grid: NodeId, clear_after: bool) -> bool {
		Self::defer_inner(ui, grid, clear_after, false)
	}

	/// Queues this exact selection for Linux primary-selection publication if
	/// its text still needs pages.
	pub(crate) fn defer_primary(ui: &mut Document, grid: NodeId) -> bool {
		Self::defer_inner(ui, grid, false, true)
	}

	fn defer_inner(ui: &mut Document, grid: NodeId, clear_after: bool, primary: bool) -> bool {
		let Some(selection) = ui.input().selection() else {
			return false;
		};
		let containers = Self::intersected_containers(ui, selection);
		if containers.is_empty() {
			return false;
		}
		let all_ready = containers
			.iter()
			.all(|&c| ui.state::<Self>(c).is_none_or(|gate| gate.ready(ui, c)));
		if all_ready {
			return false;
		}
		let pending =
			PendingCopy { grid, selection, clear_after, primary, containers: containers.clone() };
		for c in containers {
			if let Some(gate) = ui.state_mut::<Self>(c) {
				gate.pending = Some(pending.clone());
			}
		}
		true
	}

	/// Completes a queued Copy after the selected items have their text, unless
	/// selection changed.
	pub fn finish(ui: &mut Document, main: NodeId) {
		let Some(pending) = ui.state::<Self>(main).and_then(|g| g.pending.clone()) else {
			return;
		};
		let current = ui.input().selection() == Some(pending.selection);
		if current {
			let all_ready = pending
				.containers
				.iter()
				.all(|&c| ui.state::<Self>(c).is_none_or(|gate| gate.ready(ui, c)));
			if !all_ready {
				return;
			}
		}
		for &c in &pending.containers {
			if let Some(gate) = ui.state_mut::<Self>(c) {
				gate.pending = None;
			}
		}
		if current {
			let text = stencil_ui::input::selection_text(ui);
			if !text.is_empty() {
				if pending.primary {
					ui.set_primary_selection(text);
				} else {
					ui.copy(text);
					run_bare(ui, pending.grid, |grid, ui| grid.flash_selection(ui));
					if pending.clear_after {
						ui.clear_selection();
					}
				}
			}
		}
	}
}

/// Viewport rectangle `r` in the px of a box at `origin` that shows `zoom`
/// times its layout size ([`Grid::zoom`]).
fn local(r: gfx::Rect, origin: gfx::Rect, zoom: f32) -> gfx::Rect {
	gfx::Rect::new((r.x - origin.x) / zoom, (r.y - origin.y) / zoom, r.w / zoom, r.h / zoom)
}

/// Where rectangle `r` of such a box shows in the viewport: [`local`]'s
/// inverse.
fn shown(r: gfx::Rect, origin: gfx::Rect, zoom: f32) -> gfx::Rect {
	gfx::Rect::new(origin.x + r.x * zoom, origin.y + r.y * zoom, r.w * zoom, r.h * zoom)
}

impl Grid {
	/// Flashes the selected cells and shows the "Copied" chip at the
	/// selection's trailing end, starting this frame.
	fn flash_copied(&mut self, ui: &mut Document) {
		let Some(m) = self.sizing.metrics else {
			return;
		};
		let spans: Vec<(usize, u16, u16, u16)> = ui
			.painted::<Cells>(self.drawn.rows_el)
			.iter()
			.flat_map(|cells| cells.frame.rows.iter().enumerate())
			.filter_map(|(r, row)| {
				let runs = row.runs.as_deref()?;
				let from = runs.iter().filter(|x| x.selected).map(|x| x.col).min()?;
				let to = runs
					.iter()
					.filter(|x| x.selected)
					.map(|x| x.col + x.cols)
					.max()?;
				// Where the row's text ends (trailing blanks aside), so the
				// chip lands after it, not on it.
				let text_end = runs
					.iter()
					.filter(|x| !x.text.trim_end().is_empty())
					.map(|x| {
						let blanks = x.text.len() - x.text.trim_end().len();
						(x.col + x.cols).saturating_sub(u16::try_from(blanks).unwrap_or(u16::MAX))
					})
					.max()
					.unwrap_or(0);
				Some((r, from, to, text_end))
			})
			.collect();
		let rects: Vec<gfx::Rect> = spans
			.iter()
			.map(|&(r, from, to, _)| {
				let top = u16::try_from(r).map_or_default(|r| self.slot_top(ui, r));
				gfx::Rect::new(f32::from(from) * m.w, top, f32::from(to - from) * m.w, m.h)
			})
			.collect();
		let text_end = spans.last().map(|&(.., end)| f32::from(end) * m.w);
		self.show_copied(ui, &rects, text_end);
	}

	/// Flashes the document selection's text inside surface blocks and
	/// shows the "Copied" chip at its trailing end, starting this frame.
	/// Text selected in a surface overlay (a sheet in the layer) gets both
	/// over the overlays, as a surface's `copy` action does.
	fn flash_selection(&mut self, ui: &mut Document) {
		let (host, zoom) = (ui.rect(self.flash.flashes).raw(), self.zoom(ui));
		// The selected text itself, run by run (not the highlight's blank
		// line ends and empty lines); the highlight where the selection is
		// not the document's own.
		let lit = stencil_ui::input::selection_rects(ui);
		let runs = match ui.input().selection() {
			// Each run kept only within the highlight, which is exactly
			// what is selected (the range's characters can include text
			// the selection skips: hidden or unselectable nodes).
			Some(sel) => text_runs(ui, sel.anchor, sel.focus)
				.into_iter()
				.filter_map(|run| {
					lit.iter()
						.map(|l| run.intersect(l))
						.filter(|r| r.w > 0.5 && r.h > 0.5)
						.max_by(|a, b| (a.w * a.h).total_cmp(&(b.w * b.h)))
				})
				.collect(),
			None => lit,
		};
		let rects: Vec<gfx::Rect> = runs
			.into_iter()
			.map(|r| local(r, host, zoom))
			.filter(|r| r.bottom() > 0.0 && r.y < host.h / zoom && r.w > 0.0)
			.collect();
		self.show_copied(ui, &rects, None);
		let layer = self.surfaces.layer;
		let in_layer = ui
			.input()
			.selection()
			.is_some_and(|sel| ui.ancestors(sel.anchor.node).any(|a| a == layer));
		if in_layer {
			for node in [self.flash.chip, self.flash.flashes] {
				ui.add_class(node, "over");
			}
		}
	}

	/// Flashes `rect` (viewport px: the node a surface's `copy` action
	/// copied) and shows the "Copied" chip at its end, starting this frame.
	/// Both draw over the surface's overlays (`.over`), since the node may
	/// sit in a sheet; nothing shows when the node is out of sight.
	pub fn flash_copied_at(&mut self, ui: &mut Document, rect: gfx::Rect) {
		let pane = ui.rect(self.root).raw();
		let seen = rect.intersect(&pane);
		if seen.is_empty() {
			return;
		}
		let (host, zoom) = (ui.rect(self.flash.flashes).raw(), self.zoom(ui));
		let at = local(seen, host, zoom);
		self.show_copied(ui, &[at], Some(at.right()));
		for node in [self.flash.chip, self.flash.flashes] {
			ui.add_class(node, "over");
		}
	}

	/// Shows the copy feedback over `rects` (grid-local px): a flash per
	/// rectangle and the chip, which never covers text. It takes the first
	/// free spot of: 8px past the last line's end (past `text_end`, where
	/// that row's text ends in px, when known), 6px above the first line
	/// right-aligned to it, 6px below the last line, the last line's right
	/// edge in the pane; above the first line when none is free. At the
	/// grid's level under the surface's overlays ([`Grid::flash_copied_at`]
	/// lifts them).
	fn show_copied(&mut self, ui: &mut Document, rects: &[gfx::Rect], text_end: Option<f32>) {
		let host = self.flash.flashes;
		set_flashes(ui, host, rects);
		if rects.is_empty() {
			return;
		}
		// The selection's extent whatever order the rects come in: its top
		// line, its bottom line (the rightmost rect on it).
		let top_y = rects.iter().map(|r| r.y).fold(f32::MAX, f32::min);
		let bottom = rects.iter().map(|r| r.bottom()).fold(f32::MIN, f32::max);
		let last = rects
			.iter()
			.filter(|r| r.bottom() >= bottom - 0.5)
			.copied()
			.max_by(|a, b| a.right().total_cmp(&b.right()))
			.unwrap_or(rects[rects.len() - 1]);
		let first_right = rects
			.iter()
			.filter(|r| r.y <= top_y + 0.5)
			.map(|r| r.right())
			.fold(0.0, f32::max);
		// The box the chip must stay in: the flash host where it shows in
		// the pane (host-local px).
		let (origin, zoom) = (ui.rect(host).raw(), self.zoom(ui));
		let seen = local(origin.intersect(&ui.rect(self.root).raw()), origin, zoom);
		// The terminal cursor, where it shows: the chip keeps off it too.
		let cursor = (!ui.has_class(self.cursor.el, "gone"))
			.then(|| local(ui.rect(self.cursor.el).raw(), origin, zoom))
			.filter(|r| r.w > 0.0);
		let on_row = last.y + (last.h - CHIP_H) * 0.5;
		let above = ((first_right - CHIP_ROOM).max(0.0), top_y - CHIP_H - 6.0);
		let candidates = [
			(
				last
					.right()
					.max(text_end.unwrap_or(0.0))
					// past the cursor where it stands on that row
					.max(
						cursor
							.filter(|c| c.y < last.bottom() && c.bottom() > last.y)
							.map_or(0.0, |c| c.right()),
					)
					+ 8.0,
				on_row,
			),
			above,
			((last.right() - CHIP_ROOM).max(0.0), bottom + 6.0),
			(seen.right() - CHIP_ROOM, on_row),
		];
		let inside = |x: f32, y: f32| {
			x >= seen.x && y >= seen.y && x + CHIP_ROOM <= seen.right() && y + CHIP_H <= seen.bottom()
		};
		let (left, top) = candidates
			.into_iter()
			.find(|&(x, y)| {
				// Its core: the chip may stand a few px into the line
				// boxes around a row, where no glyph ink reaches.
				let chip = gfx::Rect::new(x, y + 4.0, CHIP_ROOM, CHIP_H - 8.0);
				inside(x, y)
					&& !rects.iter().any(|r| r.intersects(&chip))
					&& !cursor.is_some_and(|c| c.intersects(&chip))
					&& self.cells_free(ui, chip)
					&& text_free(ui, shown(chip, origin, zoom))
			})
			// None free: above the first line, kept in sight.
			.unwrap_or_else(|| {
				(
					above
						.0
						.clamp(seen.x, (seen.right() - CHIP_ROOM).max(seen.x)),
					above.1.clamp(seen.y, (seen.bottom() - CHIP_H).max(seen.y)),
				)
			});
		ui.set_style(self.flash.chip, InlineStyle::new().with(P::Left, left).with(P::Top, top));
		self.flash.copy_odd = !self.flash.copy_odd;
		for node in [self.flash.chip, self.flash.flashes] {
			ui.toggle_class(node, "a", self.flash.copy_odd);
			ui.toggle_class(node, "b", !self.flash.copy_odd);
			ui.add_class(node, "on");
			ui.remove_class(node, "over");
		}
		self.flash.copied = ui.now + COPIED_MS;
	}

	/// Selects everything `term` keeps (Edit › Select All,
	/// [`stencil_term::Screen::select_all`]) and draws it; false when no
	/// line holds text.
	pub fn select_all(&mut self, ui: &mut Document, term: &mut Terminal) -> bool {
		let selected = term.screen_mut().select_all();
		self.mouse.mode = SelectionMode::Char;
		self.draw(ui, term);
		selected
	}

	/// Puts `term`'s selection on the clipboard (a surface anchor inside it
	/// contributes the surface's text), flashing it and raising a "Copied"
	/// chip; without one, the text selected inside a surface block. False
	/// when nothing is selected.
	pub fn copy(&mut self, ui: &mut Document, term: Option<&Terminal>) -> bool {
		self.copy_outcome(ui, term, false) != CopyOutcome::None
	}

	/// Copies the active terminal or surface selection, deferring publication
	/// when the selection crosses unloaded pages. When `clear_after` is true,
	/// clears the document selection only after the complete text is copied.
	pub fn copy_outcome(
		&mut self,
		ui: &mut Document,
		term: Option<&Terminal>,
		clear_after: bool,
	) -> CopyOutcome {
		let text = term
			.and_then(|t| t.screen().selection_text())
			.filter(|t| !t.is_empty());
		if let Some(text) = text {
			ui.copy(text);
			self.flash_copied(ui);
			return CopyOutcome::Copied;
		}
		// Text selected inside a surface block is the document's selection.
		if PagedCopy::defer(ui, self.root, clear_after) {
			return CopyOutcome::Deferred;
		}
		let text = stencil_ui::input::selection_text(ui);
		if text.is_empty() {
			return CopyOutcome::None;
		}
		ui.copy(text);
		self.flash_selection(ui);
		if clear_after {
			ui.clear_selection();
		}
		CopyOutcome::Copied
	}
}

impl Grid {
	/// Whether no painted cell text lies under `chip` (grid-local px).
	fn cells_free(&self, ui: &Document, chip: gfx::Rect) -> bool {
		let Some(m) = self.sizing.metrics else {
			return true;
		};
		let Some(cells) = ui.painted::<Cells>(self.drawn.rows_el) else {
			return true;
		};
		let frame = &cells.frame;
		frame.rows.iter().enumerate().all(|(r, row)| {
			#[expect(clippy::cast_precision_loss, reason = "row index of a visible grid")]
			let top = frame.tops.get(r).copied().unwrap_or(r as f32 * m.h);
			if top >= chip.bottom() || top + m.h <= chip.y {
				return true;
			}
			row.runs.as_deref().unwrap_or_default().iter().all(|run| {
				let lead = run.text.len() - run.text.trim_start().len();
				let trail = run.text.len() - run.text.trim_end().len();
				if lead == run.text.len() {
					return true;
				}
				let cols = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
				let x0 = f32::from(run.col.saturating_add(cols(lead))) * m.w;
				let x1 = f32::from((run.col + run.cols).saturating_sub(cols(trail))) * m.w;
				x1 <= chip.x || x0 >= chip.right()
			})
		})
	}
}

/// Whether no laid-out document text lies under `chip` (viewport px): the
/// text nearest each probe down its right edge ends left of it, or on
/// another line.
fn text_free(ui: &Document, chip: gfx::Rect) -> bool {
	[chip.y + 3.0, chip.y + chip.h * 0.5, chip.bottom() - 3.0]
		.into_iter()
		.all(|y| {
			let Some(caret) = ui
				.text_position_at(gfx::Vec2::new(chip.right(), y))
				.and_then(|pos| ui.caret_rect(pos))
			else {
				return true;
			};
			caret.y >= chip.bottom() || caret.bottom() <= chip.y || caret.x <= chip.x + 0.5
		})
}

/// Whether viewport point `at` lies inside every clipping (`overflow` not
/// `visible`) ancestor of `node`, as last laid out.
fn unclipped(ui: &mut Document, node: NodeId, at: gfx::Vec2) -> bool {
	let clippers: Vec<NodeId> = ui
		.ancestors(node)
		.filter(|&el| {
			let style = &ui.node(el).style().computed;
			[P::OverflowX, P::OverflowY]
				.into_iter()
				.any(|p| !matches!(style.keyword(p), None | Some(stencil_ui::css::Keyword::Visible)))
		})
		.collect();
	clippers.into_iter().all(|el| {
		let r = ui.rect(el).raw();
		at.x >= r.x && at.x <= r.right() && at.y >= r.y && at.y <= r.bottom()
	})
}

/// The viewport rects (CSS px) of the text between `a` and `b` that shows,
/// a rect per run of characters on a line, blanks at a run's ends left out:
/// what a copy flashes, without the highlight's blank line ends or empty
/// lines. A run whose first character its clipping ancestors cut away
/// (text laid out in a collapsed card's body) is left out.
fn text_runs(ui: &mut Document, a: TextPos, b: TextPos) -> Vec<gfx::Rect> {
	// Runs: rect up to the last non-blank character, how far the characters
	// (blanks included) reach, and the first character's node and rect.
	let mut runs: Vec<(gfx::Rect, f32, NodeId, gfx::Rect)> = Vec::new();
	let mut text: Option<(NodeId, String)> = None;
	for (node, range, rect) in ui.char_rects(a, b) {
		if text.as_ref().is_none_or(|(n, _)| *n != node) {
			text = Some((node, ui.text_content(node)));
		}
		let blank = text
			.as_ref()
			.and_then(|(_, t)| t.get(range))
			.is_none_or(|c| c.trim().is_empty());
		match runs.last_mut() {
			Some((run, reach, ..)) if (rect.y - run.y).abs() < 0.5 && rect.x <= *reach + 1.0 => {
				*reach = reach.max(rect.right());
				if !blank {
					run.w = rect.right() - run.x;
				}
			},
			// A blank starts no run.
			_ if blank => {},
			_ => runs.push((rect, rect.right(), node, rect)),
		}
	}
	runs
		.into_iter()
		.filter(|&(_, _, node, first)| {
			unclipped(ui, node, gfx::Vec2::new(first.x + first.w * 0.5, first.y + first.h * 0.5))
		})
		.map(|(run, ..)| run)
		.collect()
}

/// Reconciles the `.tv-flash` rectangles inside `host`.
pub(super) fn set_flashes(doc: &mut Document, host: NodeId, rects: &[gfx::Rect]) {
	doc.reconcile_children(
		host,
		rects.iter().copied().enumerate().map(|(i, r)| (host, i, r)),
		|doc, parent, _, &r| {
			let flash = doc.create(Tag::Div);
			doc.add_class(flash, "tv-flash");
			doc.append(parent, flash);
			doc.set_style(
				flash,
				InlineStyle::new()
					.with(P::Left, r.x)
					.with(P::Top, r.y)
					.with(P::Width, r.w)
					.with(P::Height, r.h),
			);
			flash
		},
		|doc, flash, _, &r| {
			doc.set_style(
				flash,
				InlineStyle::new()
					.with(P::Left, r.x)
					.with(P::Top, r.y)
					.with(P::Width, r.w)
					.with(P::Height, r.h),
			);
		},
	);
}
