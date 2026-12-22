//! Phone sheets: what a program's glass card becomes on a phone.
//!
//! On a phone ([`crate::Env::phone`]) it is a bottom sheet with a grabber, at
//! the medium detent (floating 8px off the edges, 40px corners) or the large
//! one (attached under the status bar), that a finger drags.
//!
//! [`build`] adds the parts to a card: `div.sf-ov-grab` first in it and
//! `button.sf-ov-done` (Done) at the end of its head. Dragging the grabber
//! or the head follows the finger (`--ph-dy` on the overlay's element,
//! which the card translates by); released past [`DISMISS`] px down, or
//! flung down, the sheet asks the program to close it ([`Output::Escape`],
//! as Escape would); pulled up past [`RAISE`] px, a medium sheet takes the
//! large detent (`.ph-up`). Done asks the same as a drag down; a sheet that
//! shows it always has a head, titled by its `aria` label when the program
//! sent no title. Styles: `omp-phone.css`.

use std::{cell::Cell, rc::Rc};

use stencil_i18n::tr;
use stencil_term::{Document, Kind, Node};
use stencil_ui::{
	Document as UiDoc, Event, EventKind, InlineStyle, NodeId, PointerButton, Tag,
	css::{Length, Property as P},
};

use crate::{
	Haptic,
	props::Props,
	view::{Cx, Output, State},
};

/// Roles of omp's sheets that open at the large detent whatever their size:
/// long reading or editing, or a settings wizard (full width, as settings are).
pub const LARGE: [&str; 4] =
	["omp.overlay.planReview", "omp.overlay.hook-editor", "omp.overlay.usage", "omp.overlay.mcpAdd"];

/// Roles of omp's sheets that open at the medium detent on the modal glass
/// whatever size they ask for, turning solid once pulled up: live views read
/// at a glance.
pub const MEDIUM: [&str; 1] = ["omp.overlay.jobs"];

/// How far down (px) a released drag closes the sheet.
pub const DISMISS: f32 = 96.0;
/// How far up (px) a drag takes a medium sheet to the large detent.
pub const RAISE: f32 = 48.0;
/// Down speed (px/ms) past which a release closes the sheet however far it
/// went (a fling).
const FLING: f32 = 0.8;

/// A sheet's phone parts.
#[derive(Clone, Copy, Debug)]
pub struct Parts {
	/// The grabber.
	pub grab: NodeId,
	/// The Done capsule.
	pub done: NodeId,
}

impl Parts {
	/// Shows the grabber while the card is a phone sheet, and Done while it
	/// also is a read-only panel's.
	pub fn show(self, ui: &mut UiDoc, sheet: bool, done: bool) {
		ui.toggle_class(self.grab, "sf-hidden", !sheet);
		ui.toggle_class(self.done, "sf-hidden", !done);
	}
}

/// A drag in progress on a sheet.
#[derive(Clone, Copy, Debug, Default)]
struct Drag {
	/// Where it started and where it is (window px, y).
	from: f32,
	at:   f32,
	/// When it last moved (document ms) and its speed then (px/ms, down
	/// positive).
	t:    f64,
	v:    f32,
	held: bool,
}

/// Adds the grabber and Done to `card` (its head `head`) of the overlay
/// whose element is `root`, and hooks the drag.
pub fn build(cx: &mut Cx<'_>, root: NodeId, card: NodeId, head: NodeId) -> Parts {
	let ui = &mut *cx.ui;
	let grab = ui.create(Tag::Div);
	ui.add_class(grab, "sf-ov-grab");
	ui.set_attr(grab, "aria-hidden", "true");
	let first = ui.children(card).first().copied();
	ui.insert_before(card, grab, first);
	let done = ui.create(Tag::Button);
	ui.add_class(done, "sf-ov-done");
	ui.add_class(done, "tp-press");
	ui.add_class(done, "tp-btn");
	ui.set_text(done, &tr!("phone_sheet.done"));
	ui.append(head, done);
	cx.on(done, EventKind::Click, |st: &mut State, _ui, ev: &mut Event| {
		ev.stop();
		st.out.push(Output::Escape);
	});
	for el in [grab, head] {
		hook(cx, el, root, |st, _ui| st.out.push(Output::Escape));
	}
	Parts { grab, done }
}

/// Hooks the sheet drag on `el` (the grabber or the head).
///
/// The sheet's element is `root` (it carries `--ph-dy`, `.ph-held` and
/// `.ph-up`): a release past [`DISMISS`] (or a fling down) runs `dismiss`, a
/// pull up past [`RAISE`] takes the large detent.
pub fn hook(
	cx: &mut Cx<'_>,
	el: NodeId,
	root: NodeId,
	dismiss: impl Fn(&mut State, &mut UiDoc) + 'static,
) {
	let drag = Rc::new(Cell::new(Drag::default()));
	let d = Rc::clone(&drag);
	cx.on(el, EventKind::PointerDown, move |_st: &mut State, ui, ev| {
		if ev.button != PointerButton::Primary || on_button(ui, ev.target, el) {
			return;
		}
		d.set(Drag { from: ev.y, at: ev.y, t: ui.now, v: 0.0, held: true });
		ev.prevent();
	});
	let d = Rc::clone(&drag);
	cx.on(el, EventKind::PointerMove, move |st: &mut State, ui, ev| {
		let mut g = d.get();
		if !g.held {
			return;
		}
		ev.prevent();
		let now = ui.now;
		let dt = (now - g.t).max(1.0);
		#[expect(clippy::cast_possible_truncation, reason = "ms")]
		let v = (ev.y - g.at) / dt as f32;
		g.v = v;
		g.at = ev.y;
		g.t = now;
		d.set(g);
		follow(ui, root, (g.at - g.from) / st.zoom.max(0.01));
	});
	let dismiss = Rc::new(dismiss);
	for kind in [EventKind::PointerUp, EventKind::PointerCancel] {
		let d = Rc::clone(&drag);
		let dismiss = Rc::clone(&dismiss);
		cx.on(el, kind, move |st: &mut State, ui, ev| {
			let g = d.take();
			if !g.held {
				return;
			}
			follow(ui, root, 0.0);
			if ev.kind == EventKind::PointerCancel {
				return;
			}
			let dy = (g.at - g.from) / st.zoom.max(0.01);
			if dy > DISMISS || (dy > 16.0 && g.v > FLING) {
				dismiss(st, ui);
			} else if dy < -RAISE && !ui.has_class(root, "ph-up") && !ui.has_class(root, "ph-lg") {
				ui.add_class(root, "ph-up");
				st.out.push(Output::Haptic(Haptic::Light));
			} else if dy > 24.0 && ui.has_class(root, "ph-up") {
				ui.remove_class(root, "ph-up");
				st.out.push(Output::Haptic(Haptic::Light));
			}
		});
	}
}

/// A phone suggestion strip's own parts.
///
/// They are the Commands head
/// (`div.ph-strip-head`: title, count, Done) shown while it is the full
/// Commands list (`.ph-all` on the overlay), and the All commands row
/// (`button.ph-strip-all`) under a command strip's matches, which opens it.
/// A press on the strip never takes the keys from the prompt: the keyboard
/// stays up. A command row's tap runs it, its fill arrow puts it in the
/// prompt ([`super::list`]).
#[derive(Clone, Copy, Debug)]
pub struct Strip {
	head:  NodeId,
	count: NodeId,
	all:   NodeId,
	total: NodeId,
}

impl Strip {
	/// Adds the parts to `card` of the strip whose element is `root`.
	pub fn build(cx: &mut Cx<'_>, root: NodeId, card: NodeId) -> Self {
		let ui = &mut *cx.ui;
		let head = ui.create(Tag::Div);
		ui.add_class(head, "ph-strip-head");
		let title = ui.create(Tag::Span);
		ui.add_class(title, "t");
		ui.set_text(title, &tr!("phone_sheet.commands"));
		let count = ui.create(Tag::Span);
		ui.add_class(count, "n");
		let done = ui.create(Tag::Button);
		ui.add_class(done, "sf-ov-done");
		ui.add_class(done, "tp-press");
		ui.add_class(done, "tp-btn");
		ui.set_text(done, &tr!("phone_sheet.done"));
		ui.append(head, title);
		ui.append(head, count);
		ui.append(head, done);
		let first = ui.children(card).first().copied();
		ui.insert_before(card, head, first);
		let all = ui.create(Tag::Button);
		ui.add_class(all, "ph-strip-all");
		ui.add_class(all, "tp-press");
		let slash = ui.create(Tag::Span);
		ui.add_class(slash, "ic");
		ui.set_text(slash, "/");
		let label = ui.create(Tag::Span);
		ui.add_class(label, "t");
		ui.set_text(label, &tr!("phone_sheet.all_commands"));
		let total = ui.create(Tag::Span);
		ui.add_class(total, "n");
		let chev = ui.create(Tag::Span);
		ui.add_class(chev, "chev");
		ui.set_text(chev, "›");
		for part in [slash, label, total, chev] {
			ui.append(all, part);
		}
		ui.append(card, all);
		cx.on(all, EventKind::Click, move |st: &mut State, ui, ev: &mut Event| {
			ev.stop();
			ui.add_class(root, "ph-all");
			st.out.push(Output::Haptic(Haptic::Light));
		});
		cx.on(done, EventKind::Click, move |_st: &mut State, ui, ev: &mut Event| {
			ev.stop();
			ui.remove_class(root, "ph-all");
		});
		Self { head, count, all, total }
	}

	/// Shows the parts for a strip of commands (`commands`, else files or
	/// none) matching `count`.
	pub fn show(self, ui: &mut UiDoc, commands: bool, count: usize) {
		ui.toggle_class(self.head, "sf-hidden", !commands);
		ui.toggle_class(self.all, "sf-hidden", !commands);
		let n = count.to_string();
		ui.set_text(self.count, &n);
		ui.set_text(self.total, &n);
	}
}

/// What an `omp.autocomplete` overlay `node` suggests: whether its rows are
/// files and folders (`@`; else commands, `/`), and how many there are.
pub fn suggestions(doc: &Document, node: &Node) -> (bool, usize) {
	fn walk(doc: &Document, node: &Node, files: &mut bool, count: &mut usize) {
		for kid in doc.children(node) {
			if kid.kind() == Kind::Item {
				*count += 1;
				let icon = Props(kid.props()).str("icon");
				*files |= matches!(icon, Some("file" | "folder"));
			} else {
				walk(doc, kid, files, count);
			}
		}
	}
	let (mut files, mut count) = (false, 0);
	walk(doc, node, &mut files, &mut count);
	(files, count)
}

/// A suggestion strip's inset from the layer's sides and the gap over the
/// composer (CSS px).
const STRIP_INSET: f32 = 8.0;
const STRIP_GAP: f32 = 6.0;

/// Where a phone's `/` or `@` suggestion strip (`card`, its scrolling `body`)
/// sits.
///
/// It spans full width over the layer (less [`STRIP_INSET`]), its foot
/// [`STRIP_GAP`] above `edge` (the composer), growing up to the layer's
/// top. Lengths in the layer's CSS px (window px over `zoom`).
pub fn strip_style(
	ui: &mut UiDoc,
	layer: NodeId,
	edge: NodeId,
	card: NodeId,
	body: NodeId,
	zoom: f32,
) -> InlineStyle {
	let css = |v: f32| v / zoom.max(0.01);
	let (lr, er) = (ui.rect_now(layer).raw(), ui.rect_now(edge).raw());
	let foot = css(er.y - lr.y) - STRIP_GAP;
	let room = (foot - STRIP_INSET).max(0.0);
	let card_h = ui.box_size(card).h;
	let natural = css(card_h - ui.client_size(body).h + ui.scroll_size(body).h);
	// The full Commands list takes all the room above the composer.
	let all = ui
		.parent(card)
		.is_some_and(|root| ui.has_class(root, "ph-all"));
	let h = if all { room } else { natural.min(room) };
	InlineStyle::new()
		.with(P::Left, STRIP_INSET)
		.with(P::Top, (foot - h).max(STRIP_INSET))
		.with(P::Right, STRIP_INSET)
		.with(P::MaxHeight, room)
}

/// Moves the sheet `root` holds `dy` CSS px down (none at 0; up rubber-bands
/// to a third).
fn follow(ui: &mut UiDoc, root: NodeId, dy: f32) {
	ui.toggle_class(root, "ph-held", dy != 0.0);
	if dy == 0.0 {
		ui.set_style(root, InlineStyle::new());
		return;
	}
	let dy = if dy < 0.0 { dy / 3.0 } else { dy };
	ui.set_style(root, InlineStyle::new().with_var("--ph-dy", Length::Px(dy)));
}

/// Whether `target` is in a button inside `el` (a press there clicks it
/// rather than dragging the sheet).
fn on_button(ui: &UiDoc, target: NodeId, el: NodeId) -> bool {
	ui.closest(target, "button,[role=button],[data-role='omp.btn']")
		.is_some_and(|b| b != el && ui.inclusive_ancestors(b).any(|n| n == el))
}
