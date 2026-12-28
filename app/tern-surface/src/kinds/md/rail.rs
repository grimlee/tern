//! A thought's rail: the body of a thought (an `md` right under a thought
//! section, [`view::is_thought`]) drawn as steps on a line rather than as a
//! stack of paragraphs.
//!
//! Models summarize their thinking in a few shapes: bold titles, one per
//! summary part, bare (`OpenAI`'s `**Checking the cache**`) or each over a
//! paragraph (Gemini's); first-person paragraphs (Anthropic's), which turn to
//! "Still writing the parser..." while the model writes at length, often the
//! same line several times in a row. A paragraph opening with "Still " reads
//! without it, its next letter capitalized ("Writing the parser...",
//! [`shown`]). The rail reads them alike ([`steps`]):
//! - a bold-title paragraph opens a step, and the paragraphs after it are its
//!   body;
//! - any other paragraph is a step of its own;
//! - a step said again right after itself (the same title, or the same
//!   paragraph up to its closing `.` or `…`, with or without "Still ") is one
//!   step, its repeats never shown: a ring spinner after its head, with the
//!   times it was said in small type, turning while it is the newest step of a
//!   thought still streaming and at rest once the model moved on; a stream's
//!   unfinished paragraph that so far starts the step before it, or is still
//!   typing "Still ", is taken for a repeat until it says otherwise, so a
//!   repeat typing out never flashes up as a step of its own;
//! - anything else (code, a list, a table) belongs to the step before it.
//!
//! Each step is a dot on the line and its head. While the thought streams,
//! every step is open (its head wraps whole, its body shows), so the thought
//! only grows as it is written and a view pinned to its end never jumps back;
//! once it is done, they stay open a moment more ([`SETTLE_MS`], [`hold`]),
//! then only the newest stays open (a chain's newest, where a run reads it
//! inline as one rail, [`Seat`]). When a tool call or reply follows, all
//! steps fold to their heads, on as many lines as Tern's "Thought lines"
//! says ([`crate::Env::thought_lines`], `--sf-step-lines` on the regions).
//! A step that opens or folds eases its
//! height from what it showed over the work fold's motion ([`ease`]). A click
//! on a step's head, or Enter or Space on it, opens or folds it, a choice the
//! view keeps over that default ([`crate::view::Local::steps`]); find opens a
//! folded step holding the match ([`super::open_hit`]).
//!
//! DOM: `div.sf-md.sf-rail` > `div.sf-step[.sf-step-title][.sf-step-open]`
//! `[.sf-step-live]` > (`div.sf-step-head` > `div.md` +
//! `span.sf-step-rep`(`span.sf-step-ring` + `span.sf-step-n`)) + `div.md…`:
//! the chunks' views ([`super::Chunk`]) moved
//! into their steps, a repeat's carrying `.sf-step-again`. The first step
//! also holds `span.sf-step-ic`, a brain the sheets show in place of its dot
//! where a work run reads the thought inline (`crate::fold`).
//!
//! A run reads the rails of one step as one ([`Seat`]): `sf-rail-join` marks
//! a rail going on from the one shown above it (its first step takes a dot,
//! not the brain), `sf-rail-on` one going on to the one below and
//! `sf-rail-held` one whose every step the run's head holds.

use std::borrow::Cow;

use stencil_hash::HashMap;
use stencil_i18n::tr;
use stencil_kit::motion::{Keyframe, OUT, timing};
use stencil_markdown::{Block, Math, Options};
use stencil_ui::{
	Document, Event, Key, NodeId, Tag,
	anim::Fill,
	css::{Keyword, Property},
};
use tern_icons::Icon;

use super::{MdState, Seat};
use crate::{
	fold,
	kinds::chips,
	view::{self, State},
};

/// How long a thought's steps stay open once its stream ended (document
/// ms), unless the model has already moved on.
pub(super) const SETTLE_MS: f64 = 800.0;

/// What a chunk is to the rail.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Line {
	/// A paragraph that is one bold run: a step's title.
	Title,
	/// Any other paragraph.
	#[default]
	Prose,
	/// Anything but a paragraph: code, a list, a table, a quote.
	Block,
}

/// What chunk `src` is to the rail, finished.
pub(super) fn line(src: &str) -> Line {
	if title(src).is_some() {
		return Line::Title;
	}
	let doc = stencil_markdown::parse(src, &Options { math: Math::Strict, ..Options::default() });
	if matches!(doc.blocks.as_slice(), [Block::Paragraph(_)]) {
		Line::Prose
	} else {
		Line::Block
	}
}

/// The words of title `src` (`**Checking the cache**`): a paragraph that is
/// one bold run on one line.
fn title(src: &str) -> Option<&str> {
	let words = src.trim().strip_prefix("**")?.strip_suffix("**")?;
	(!words.is_empty() && !words.contains("**") && !words.contains('\n')).then(|| words.trim())
}

/// The words so far of a title a stream is still writing (`**Checking th`).
fn opening(src: &str) -> Option<&str> {
	let words = src.trim_start().strip_prefix("**")?;
	(!words.contains("**") && !words.contains('\n')).then(|| words.trim())
}

/// What a model opens a paragraph with while it goes on with the same work,
/// which the rail leaves out ([`cut`]).
const STILL: &str = "Still ";

/// Bytes the rail leaves out at the start of chunk `src` (its [`line`]):
/// [`STILL`] opening a paragraph that says more.
pub(super) fn cut(src: &str, line: Line) -> usize {
	match src.strip_prefix(STILL) {
		Some(rest) if line == Line::Prose && !rest.trim().is_empty() => STILL.len(),
		_ => 0,
	}
}

/// Chunk `src` as the rail draws it: without its first `cut` bytes
/// ([`cut`]), the letter after them capitalized. The same length as
/// `src[cut..]`, so offsets in it are offsets in the source past the cut.
pub(super) fn shown(src: &str, cut: usize) -> Cow<'_, str> {
	let rest = &src[cut..];
	match rest.as_bytes().first() {
		Some(b) if cut > 0 && b.is_ascii_lowercase() => {
			let mut out = String::with_capacity(rest.len());
			out.push(char::from(b.to_ascii_uppercase()));
			out.push_str(&rest[1..]);
			Cow::Owned(out)
		},
		_ => Cow::Borrowed(rest),
	}
}

/// What a paragraph says again when it repeats: itself, without the
/// [`STILL`] opening it or the `.` or `…` closing it.
fn said(src: &str) -> &str {
	let src = src.trim();
	src.strip_prefix(STILL)
		.unwrap_or(src)
		.trim_end_matches(['.', '…'])
		.trim_end()
}

/// Whether `says` begins `head`, the case of their first letters aside
/// ("writing" begins "Writing the axis").
fn begins(head: &str, says: &str) -> bool {
	let Some(head) = head.get(..says.len()) else {
		return false;
	};
	let (mut a, mut b) = (head.chars(), says.chars());
	match (a.next(), b.next()) {
		(Some(x), Some(y)) => x.eq_ignore_ascii_case(&y) && a.as_str() == b.as_str(),
		(x, y) => x == y,
	}
}

/// Whether `says` says `head` again ([`begins`] it whole).
fn same(head: &str, says: &str) -> bool {
	head.len() == says.len() && begins(head, says)
}

/// One step: chunk indices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Step {
	/// The chunk heading it.
	head:  usize,
	/// Its head is a bold title.
	title: bool,
	/// The chunks after the head, in order, each with whether it repeats the
	/// head (hidden).
	rest:  Vec<(usize, bool)>,
	/// Times its head was said in a row.
	n:     usize,
}

impl Step {
	/// Whether opening it shows more than its head folded does: a body, or a
	/// paragraph head, which folds to one line.
	fn folds(&self) -> bool {
		!self.title || self.rest.iter().any(|&(_, again)| !again)
	}
}

/// Groups chunks (each its source, its [`line`] and whether it is a
/// stream's unfinished tail) into steps (see the module docs).
pub(super) fn steps<'a>(chunks: impl IntoIterator<Item = (&'a str, Line, bool)>) -> Vec<Step> {
	let mut steps: Vec<Step> = Vec::new();
	// What the newest step's head says, `None` for a block.
	let mut head: Option<&str> = None;
	for (i, (src, line, live)) in chunks.into_iter().enumerate() {
		let (line, says) = match line {
			Line::Title => (Line::Title, title(src)),
			Line::Prose => match opening(src).filter(|_| live) {
				Some(words) => (Line::Title, Some(words)),
				None => (Line::Prose, Some(said(src))),
			},
			Line::Block => (Line::Block, None),
		};
		// A stream that has typed no more than "Still " says nothing yet.
		let typing_still = live && line == Line::Prose && STILL.starts_with(src.trim_start());
		let Some(step) = steps.last_mut() else {
			steps.push(Step { head: i, title: line == Line::Title, rest: Vec::new(), n: 1 });
			head = says;
			continue;
		};
		let said_again = says.zip(head).is_some_and(|(s, h)| same(h, s));
		let again = typing_still
			|| (line != Line::Block
				&& step.title == (line == Line::Title)
				&& (said_again || (live && says.zip(head).is_some_and(|(s, h)| begins(h, s)))));
		if again {
			if said_again {
				step.n += 1;
			}
			step.rest.push((i, true));
		} else if line == Line::Block || (line == Line::Prose && step.title) {
			step.rest.push((i, false));
		} else {
			steps.push(Step { head: i, title: line == Line::Title, rest: Vec::new(), n: 1 });
			head = says;
		}
	}
	steps
}

/// A step's elements.
struct Els {
	/// `div.sf-step`.
	step: NodeId,
	/// `div.sf-step-head`: the head chunk's view and the repeats.
	head: NodeId,
	/// `span.sf-step-rep`, a spinner and the count, placed while the head
	/// was said more than once.
	rep:  NodeId,
	/// `span.sf-step-n`, the count in `rep`.
	n:    NodeId,
}

/// A drawn rail, kept in [`MdState`].
#[derive(Default)]
pub(super) struct Rail {
	/// Each step's elements, in order.
	els:   Vec<Els>,
	/// The steps drawn.
	steps: Vec<Step>,
	/// `span.sf-step-ic`: the first step's brain, made with the rail.
	ic:    Option<NodeId>,
	/// The last draw kept every step open ([`hold`]).
	held:  bool,
	/// Thoughts are expanded (Fold thinking off): no step folds unless the
	/// user folds it, so "Thought lines" never cuts one.
	open:  bool,
}

impl Rail {
	/// Puts chunk views `roots` (one per chunk, in order) on `steps` under
	/// `el`, seated where the work fold says ([`Rail::seat`]);
	/// `picked` holds the steps the user opened or folded, `stream` says the
	/// current thought is still being written, and `hold` that every step
	/// stays open ([`hold`]), `expanded` that thoughts are expanded (every
	/// step open unless picked). A shown step that opens or folds goes on
	/// `moves` with its height, to ease from it ([`ease`]).
	#[expect(clippy::too_many_arguments, reason = "one draw of the rail's inputs")]
	pub(super) fn draw(
		&mut self,
		ui: &mut Document,
		el: NodeId,
		roots: &[NodeId],
		steps: Vec<Step>,
		picked: Option<&HashMap<usize, bool>>,
		stream: bool,
		current: bool,
		hold: bool,
		expanded: bool,
		seat: Seat,
		moves: &mut Vec<(NodeId, f32)>,
	) {
		self.held = hold;
		self.open = expanded;
		while self.els.len() < steps.len() {
			let step = ui.create(Tag::Div);
			ui.add_class(step, "sf-step");
			let head = ui.create(Tag::Div);
			ui.add_class(head, "sf-step-head");
			ui.append(step, head);
			let rep = ui.create(Tag::Span);
			ui.add_class(rep, "sf-step-rep");
			let ring = ui.create(Tag::Span);
			ui.add_class(ring, "sf-step-ring");
			ui.set_attr(ring, "aria-hidden", "true");
			ui.append(rep, ring);
			let n = ui.create(Tag::Span);
			ui.add_class(n, "sf-step-n");
			ui.append(rep, n);
			self.els.push(Els { step, head, rep, n });
		}
		let newest = steps.len().saturating_sub(1);
		let skip = seat.skip.min(steps.len());
		// Made with the first step, so a seat moving later finds it.
		let ic = (!steps.is_empty()).then(|| *self.ic.get_or_insert_with(|| brain(ui)));
		let mut kids = Vec::new();
		for (i, (step, els)) in steps.iter().zip(&self.els).enumerate() {
			let head = roots[step.head];
			ui.remove_class(head, "sf-step-again");
			if step.n > 1 {
				ui.set_text(els.n, step.n.format_into(&mut std::fmt::NumBuffer::new()));
				ui.set_attr(els.rep, "title", tr!("md.step_repeats", count = step.n));
				view::place(ui, els.head, &[head, els.rep]);
			} else {
				view::place(ui, els.head, &[head]);
			}
			ui.toggle_class(els.step, "sf-step-live", stream && i == newest);
			kids.clear();
			if i == skip && !seat.above {
				kids.extend(ic);
			}
			kids.push(els.head);
			for &(chunk, again) in &step.rest {
				ui.toggle_class(roots[chunk], "sf-step-again", again);
				kids.push(roots[chunk]);
			}
			view::place(ui, els.step, &kids);
			// The newest step of a chain is in the last rail it goes on to.
			let open = picked
				.and_then(|p| p.get(&i))
				.copied()
				.unwrap_or(hold || expanded || (current && i == newest && !seat.below));
			ui.toggle_class(els.step, "sf-step-title", step.title);
			show_open(ui, els, step, open, moves);
		}
		let shown: Vec<NodeId> = self.els[skip..steps.len()].iter().map(|e| e.step).collect();
		view::place(ui, el, &shown);
		ui.toggle_class(el, "sf-rail", true);
		mark(ui, el, seat, shown.is_empty() && !steps.is_empty());
		// Every chunk is on a step now: the steps gone hold none (nor the
		// brain, once the first is gone).
		if steps.is_empty()
			&& let Some(ic) = self.ic.take()
		{
			ui.remove(ic);
		}
		for gone in self.els.drain(steps.len()..) {
			ui.remove(gone.rep);
			ui.remove(gone.step);
		}
		self.steps = steps;
	}

	/// Shows the steps from `seat.skip` on under `el`, the first of them
	/// marked by the brain unless a rail above it in its run step shows
	/// ([`Seat`]), and its newest step open while `current` unless one below
	/// goes on or the user `picked` it. The work fold holds earlier steps out
	/// of sight when a long thought reads inline
	/// ([`crate::fold`]). `el` goes on `moves` with its height, to ease from
	/// it ([`ease`]). A no-op until the rail is drawn.
	pub(super) fn seat(
		&self,
		ui: &mut Document,
		el: NodeId,
		seat: Seat,
		current: bool,
		picked: Option<&HashMap<usize, bool>>,
		moves: &mut Vec<(NodeId, f32)>,
	) {
		if self.els.is_empty() {
			return;
		}
		changing(ui, el, moves);
		let shown: Vec<NodeId> = self.els[seat.skip.min(self.els.len())..]
			.iter()
			.map(|e| e.step)
			.collect();
		view::place(ui, el, &shown);
		mark(ui, el, seat, shown.is_empty());
		let newest = self.steps.len().saturating_sub(1);
		if !self.held
			&& !self.open
			&& picked.is_none_or(|p| !p.contains_key(&newest))
			&& let (Some(els), Some(step)) = (self.els.get(newest), self.steps.get(newest))
		{
			show_open(ui, els, step, current && !seat.below, moves);
		}
		if seat.above {
			if let Some(ic) = self.ic {
				ui.lift(ic);
			}
		} else if let (Some(ic), Some(&first)) = (self.ic, shown.first()) {
			// Before the step's head, past its generated pseudo-elements.
			let at = ui
				.children(first)
				.iter()
				.copied()
				.find(|&c| ui.node(c).pseudo.is_none());
			if at != Some(ic) {
				ui.lift(ic);
				ui.insert_before(first, ic, at);
			}
		}
	}

	/// Takes the rail away from `el`, whose chunk views were placed in it
	/// again.
	pub(super) fn clear(&mut self, ui: &mut Document, el: NodeId) {
		if self.els.is_empty() {
			return;
		}
		if let Some(ic) = self.ic.take() {
			ui.remove(ic);
		}
		for els in self.els.drain(..) {
			ui.remove(els.rep);
			ui.remove(els.step);
		}
		self.steps.clear();
		self.held = false;
		ui.toggle_class(el, "sf-rail", false);
		mark(ui, el, Seat::default(), false);
	}

	/// Whether the last draw kept every step open ([`hold`]).
	pub(super) const fn held(&self) -> bool {
		self.held
	}

	/// The step chunk `chunk` is on and the chunk its words show in: its
	/// step's head when it repeats it, else itself.
	pub(super) fn step_of(&self, chunk: usize) -> Option<(usize, usize)> {
		self.steps.iter().enumerate().find_map(|(i, step)| {
			if step.head == chunk {
				return Some((i, chunk));
			}
			let &(_, again) = step.rest.iter().find(|&&(c, _)| c == chunk)?;
			Some((i, if again { step.head } else { chunk }))
		})
	}

	/// Whether step `i` is drawn open.
	pub(super) fn is_open(&self, ui: &Document, i: usize) -> bool {
		self
			.els
			.get(i)
			.is_some_and(|els| ui.has_class(els.step, "sf-step-open"))
	}
}

/// Opens or folds `step` (its `els`), easing its height ([`moving`]); a
/// step with something to fold takes clicks on its head.
fn show_open(
	ui: &mut Document,
	els: &Els,
	step: &Step,
	open: bool,
	moves: &mut Vec<(NodeId, f32)>,
) {
	moving(ui, els.step, open, moves);
	ui.toggle_class(els.step, "sf-step-open", open);
	if step.folds() {
		ui.set_attr(els.head, "role", "button");
		ui.set_attr(els.head, "tabindex", "0");
		ui.set_attr(els.head, "aria-expanded", if open { "true" } else { "false" });
	} else {
		for attr in ["role", "tabindex", "aria-expanded"] {
			ui.remove_attr(els.head, attr);
		}
	}
}

/// Marks rail `el` with where it is seated in its run step ([`Seat`]);
/// `held`: the run's head holds every step.
fn mark(ui: &mut Document, el: NodeId, seat: Seat, held: bool) {
	ui.toggle_class(el, "sf-rail-join", seat.above);
	ui.toggle_class(el, "sf-rail-on", seat.below);
	ui.toggle_class(el, "sf-rail-held", held);
}

/// The first step's brain (`span.sf-step-ic`), hidden unless a work run
/// reads the thought inline.
fn brain(ui: &mut Document) -> NodeId {
	let ic = ui.create(Tag::Span);
	ui.add_class(ic, "sf-step-ic");
	ui.set_attr(ic, "aria-hidden", "true");
	chips::set_icon(ui, ic, Some(Icon::Brain));
	ic
}

/// Whether a `current` rail stays open: while it streams, and for
/// [`SETTLE_MS`] after a draw that `held` it. [`super::settle`] redraws it
/// when due. A rail first drawn after streaming holds nothing.
pub(super) fn hold(
	clocks: &mut HashMap<String, f64>,
	id: &str,
	current: bool,
	stream: bool,
	held: bool,
	now: f64,
) -> bool {
	if !current || stream || !held {
		clocks.remove(id);
		return current && stream;
	}
	let due = if let Some(&due) = clocks.get(id) {
		due
	} else {
		clocks.insert(id.to_owned(), now + SETTLE_MS);
		now + SETTLE_MS
	};
	if now < due {
		return true;
	}
	clocks.remove(id);
	false
}

/// Puts shown step `step` on `moves` with its laid-out height when it is
/// about to open (`open`) or fold.
fn moving(ui: &Document, step: NodeId, open: bool, moves: &mut Vec<(NodeId, f32)>) {
	if ui.has_class(step, "sf-step-open") != open {
		changing(ui, step, moves);
	}
}

/// Puts `el` on `moves` with its laid-out height, about to change, when it
/// has a box.
fn changing(ui: &Document, el: NodeId, moves: &mut Vec<(NodeId, f32)>) {
	let layout = ui.node(el).layout();
	if layout.has_box {
		moves.retain(|&(m, _)| m != el);
		moves.push((el, layout.height));
	}
}

/// How many steps thought body `src` reads once finished: its chunks as the
/// `md` kind cuts them ([`super::render`]), grouped by [`steps`].
pub(super) fn count(src: &str) -> usize {
	let chunks = stencil_markdown::chunk_iter(src).eager().map(|range| {
		let chunk = &src[range];
		(chunk, line(chunk), false)
	});
	steps(chunks).len()
}

/// Eases the steps on `st`'s rail moves, now laid out, from the height they
/// showed to their new one over the work fold's motion ([`fold::motion_ms`]),
/// what overflows meanwhile cut ([`fold::cut`]). The view's fit calls it;
/// returns whether a step moved.
pub(super) fn ease(ui: &mut Document, st: &mut State) -> bool {
	if st.rail_moves.is_empty() {
		return false;
	}
	let moves = std::mem::take(&mut st.rail_moves);
	let Some(ms) = fold::motion_ms(ui, st) else {
		return false;
	};
	let zoom = st.zoom;
	let mut moved = false;
	for (el, from) in moves {
		if !ui.contains(el) || !ui.node(el).layout().has_box {
			continue;
		}
		let node = ui.node(el);
		let (l, style) = (node.layout(), &node.style().computed);
		// `height` sets the content box unless the step sizes its border box.
		let frame = if style.keyword(Property::BoxSizing) == Some(Keyword::BorderBox) {
			0.0
		} else {
			l.padding.top + l.padding.bottom + l.border.top + l.border.bottom
		};
		let (from, to) = ((from - frame) / zoom, (l.height - frame) / zoom);
		if (from - to).abs() < 0.5 {
			continue;
		}
		ui.animate(
			el,
			vec![
				Keyframe::new()
					.set(Property::Height, from)
					.set(Property::MinHeight, 0.0_f32)
					.set(Property::ClipPath, fold::cut()),
				Keyframe::new()
					.set(Property::Height, to)
					.set(Property::MinHeight, 0.0_f32)
					.set(Property::ClipPath, fold::cut()),
			],
			timing(ms, OUT, Fill::None),
		);
		moved = true;
	}
	moved
}

/// Opens (`open`) or folds step `i` of `md` node `id`'s rail, and keeps the
/// choice over the default.
pub(super) fn set_open(st: &mut State, ui: &mut Document, id: &str, i: usize, open: bool) {
	let Some(els) = st
		.nodes
		.get(id)
		.and_then(|m| m.get::<MdState>())
		.and_then(|s| s.rail.els.get(i))
		.map(|els| (els.step, els.head))
	else {
		return;
	};
	moving(ui, els.0, open, &mut st.rail_moves);
	ui.toggle_class(els.0, "sf-step-open", open);
	if ui.attr(els.1, "aria-expanded").is_some() {
		ui.set_attr(els.1, "aria-expanded", if open { "true" } else { "false" });
	}
	st.local
		.steps
		.entry(id.to_owned())
		.or_default()
		.insert(i, open);
}

/// A click on, or Enter or Space at, a foldable step's head in `md` node
/// `id`: opens or folds the step. Links in the head keep their clicks, and a
/// click that ended a text selection leaves it as it is.
pub(super) fn press(st: &mut State, ui: &mut Document, id: &str, ev: &mut Event) {
	let Some(head) = ui.closest(ev.target, ".sf-step-head[role='button']") else {
		return;
	};
	let pressed = match ev.key {
		Some(Key::Enter | Key::Space) => ev.target == head,
		Some(_) => false,
		None => {
			!ev.mods.primary
				&& !view::click_selected(ui)
				&& ui.closest(ev.target, "a,.sf-link").is_none()
		},
	};
	if !pressed {
		return;
	}
	if ev.key.is_some() {
		ev.prevent();
	}
	let Some(s) = st.nodes.get(id).and_then(|m| m.get::<MdState>()) else {
		return;
	};
	let Some(i) = s.rail.els.iter().position(|els| els.head == head) else {
		return;
	};
	ev.stop();
	let open = s.rail.is_open(ui, i);
	set_open(st, ui, id, i, !open);
	st.folded(ui, id, !open);
}

#[cfg(test)]
mod tests {
	use super::*;

	/// The steps of finished `paragraphs`, then a stream's unfinished `tail`.
	fn grouped(paragraphs: &[&str], tail: Option<&str>) -> Vec<Step> {
		let done = paragraphs.iter().map(|&p| (p, line(p), false));
		steps(done.chain(tail.map(|t| (t, line(t), true))))
	}

	fn step(head: usize, title: bool, rest: &[(usize, bool)], n: usize) -> Step {
		Step { head, title, rest: rest.to_vec(), n }
	}

	#[test]
	fn a_line_said_again_is_one_step_counted() {
		let still = "Still writing axis module...";
		let steps = grouped(
			&[still, still, "Still writing axis module.", "Still writing the view logic..."],
			None,
		);
		assert_eq!(steps, [step(0, false, &[(1, true), (2, true)], 3), step(3, false, &[], 1),]);
	}

	#[test]
	fn still_opening_a_paragraph_is_left_out_and_said_again_without_it() {
		assert_eq!(
			shown("Still writing axis.", cut("Still writing axis.", Line::Prose)),
			"Writing axis."
		);
		assert_eq!(shown("Still `axis.rs`.", cut("Still `axis.rs`.", Line::Prose)), "`axis.rs`.");
		assert_eq!(cut("Still, the axis.", Line::Prose), 0, "only the word and its space");
		assert_eq!(cut("Still ", Line::Prose), 0, "nothing after it");
		assert_eq!(cut("**Still checking**", Line::Title), 0, "titles keep it");
		let steps = grouped(&["Writing the axis.", "Still writing the axis..."], None);
		assert_eq!(steps, [step(0, false, &[(1, true)], 2)]);
		// A stream typing "Still " hides until what follows says whether it
		// repeats.
		assert_eq!(grouped(&["Still writing the axis..."], Some("Stil")), [step(
			0,
			false,
			&[(1, true)],
			1
		)]);
		assert_eq!(grouped(&["Writing the axis."], Some("Still writing the")), [step(
			0,
			false,
			&[(1, true)],
			1
		)]);
		assert_eq!(grouped(&["Writing the axis."], Some("Still writing a")), [
			step(0, false, &[], 1),
			step(1, false, &[], 1),
		]);
	}

	#[test]
	fn a_title_holds_the_paragraphs_after_it_and_counts_its_repeats() {
		let steps = grouped(
			&[
				"**Refining the lease**",
				"I'm tracking pins.",
				"**Refining the lease**",
				"I'm checking release order.",
				"**Checking cleanup**",
				"**Checking cleanup**",
			],
			None,
		);
		assert_eq!(steps, [
			step(0, true, &[(1, false), (2, true), (3, false)], 2),
			step(4, true, &[(5, true)], 2),
		]);
		assert!(steps[0].folds(), "a body opens");
		assert!(!steps[1].folds(), "a bare title shows whole folded");
	}

	#[test]
	fn code_belongs_to_the_step_before_it_and_never_repeats() {
		let code = "```rust\nfn a() {}\n```";
		let steps = grouped(&[code, "I'm writing the axis.", code, code], None);
		assert_eq!(steps, [step(0, false, &[], 1), step(1, false, &[(2, false), (3, false)], 1)]);
	}

	#[test]
	fn a_stream_typing_a_repeat_stays_hidden_until_it_says_something_else() {
		let still = "Still writing axis module...";
		// Typing the same line again: hidden, counted once it is said whole.
		assert_eq!(grouped(&[still], Some("Still writing ax")), [step(0, false, &[(1, true)], 1)]);
		assert_eq!(grouped(&[still], Some("Still writing axis module")), [step(
			0,
			false,
			&[(1, true)],
			2
		)]);
		// Saying something else: a step of its own.
		assert_eq!(grouped(&[still], Some("Still writing the")), [
			step(0, false, &[], 1),
			step(1, false, &[], 1),
		]);
		// The same words finished are only a repeat when they match whole.
		assert_eq!(grouped(&[still, "Still writing ax"], None), [
			step(0, false, &[], 1),
			step(1, false, &[], 1),
		]);
	}

	#[test]
	fn a_title_being_written_opens_its_step_at_once() {
		// Not the last title's body while its closing `**` is on its way.
		let steps = grouped(&["**Checking the cache**", "Body."], Some("**Inspecting th"));
		assert_eq!(steps, [step(0, true, &[(1, false)], 1), step(2, true, &[], 1)]);
		// Bold opening a finished paragraph is prose.
		assert_eq!(line("**Note:** the cache is cold."), Line::Prose);
		assert_eq!(line("**a** and **b**"), Line::Prose);
	}
}
