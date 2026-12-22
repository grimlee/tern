//! Drag and drop of a container's children: the common props `drag` and
//! `drop` (`docs/src/elements/index.md`, `docs/src/protocol/input.md`).
//!
//! A node with `drag: act` lets the user pick up any of its children: a
//! mouse or pen press that moves past a few px, or a finger's long press
//! (which then opens no menu, with a medium haptic) lifts the child out of
//! the flow (`.sf-lifted`: its size kept, under the pointer where it was
//! grabbed, shown in the window's top layer so no scrolling or clipping
//! ancestor cuts it off) and leaves a slot of its size
//! (`div.sf-deco.sf-drag-slot`) where it would land among its siblings: before
//! the first one past the pointer, row by row when they run across (a wrapping
//! row of chips). Outside the container, over a node with `drop: act` (the
//! smallest one under the pointer), the slot closes and an insertion mark
//! (`div.sf-deco.sf-drop-mark[.sf-across]`: a line with a ring at its head,
//! in the top layer under the child) shows the child going before or after
//! that node, in the gap on that side of it; the node carries
//! `.sf-drop-at[.sf-drop-after][.sf-drop-across]` meanwhile. Anywhere else the
//! slot stays where the pointer is nearest. A finger's drag ticks a selection
//! haptic at each new place.
//!
//! Nothing reaches the program until the release, which sends one event:
//!
//! - landing at another index: `{"ev":"action","id":<container>,"act":<drag>,
//!   "item":<child>,"value":<index>}`, the 0-based index the child has among
//!   the container's children once moved;
//! - on a `drop` node: `{"ev":"action","id":<drop node>,"act":<drop>,
//!   "item":<child>,"value":"before"|"after"}`.
//!
//! The child then shows where it landed (hidden when it went to a `drop`
//! node) until the program's next frame redraws the container, or for at
//! most [`SETTLE_MS`]: a reorder the program makes lands without a jump
//! back, and one it refuses puts the child back home. A release where the
//! drag started, a lost pointer or a frame that redraws the container
//! mid-drag puts it back, gliding home.

use serde_json::json;
use stencil_hash::HashMap;
use stencil_kit::motion::{Keyframe, OUT, timing};
use stencil_math::Vec2;
use stencil_term::Node;
use stencil_ui::{
	Document, Event, EventKind, NodeId, NodeKind, PointerButton, PointerType, Tag,
	anim::Fill,
	css::{Length, Property, Transform},
	gfx::Rect,
	top_layer::{InputTrap, LayerTier},
};

use crate::{
	Haptic,
	props::Props,
	view::{Cx, Mounted, Output, State},
};

/// How far a mouse press moves before it lifts the child (window px).
const THRESHOLD: f32 = 4.0;

/// How long a landed child shows where it landed when no frame redraws its
/// container (ms).
const SETTLE_MS: f64 = 1500.0;

/// How long a released child glides into its place (ms).
const GLIDE_MS: f64 = 180.0;

/// The widest gap the insertion mark centers in (window px): beside a wider
/// one it stays half this far from its `drop` node.
const MARK_GAP: f32 = 16.0;

/// The view's drag containers and drop targets, the drag under way and the
/// drop waiting for the program.
#[derive(Default)]
pub struct Drags {
	/// `drag` containers' actions, by node id.
	lists:  HashMap<String, String>,
	/// `drop` targets' actions, by node id.
	drops:  HashMap<String, String>,
	/// The child pressed or lifted.
	held:   Option<Held>,
	/// The child released, until the program answers.
	landed: Option<Landed>,
}

/// A child pressed (armed) or lifted.
struct Held {
	/// The container's node id.
	list:    String,
	/// Its `drag` action.
	act:     String,
	/// The child's node id.
	item:    String,
	/// The child's element.
	el:      NodeId,
	/// The element the children sit in.
	parent:  NodeId,
	/// The element after the child when it was pressed (`None`: last).
	home:    Option<NodeId>,
	/// The child's index among the container's children.
	from:    usize,
	/// Where the press was (window px).
	press:   Vec2,
	/// Where the pointer is (window px).
	pointer: Vec2,
	/// A finger's (lifted by its long press).
	touch:   bool,
	/// The child left the flow and follows the pointer.
	lifted:  bool,
	/// The children run across (rows) rather than down.
	across:  bool,
	/// Where in the child it was grabbed (window px).
	grab:    Vec2,
	/// The translation applied to the child (window px).
	shift:   Vec2,
	/// The slot open where it would land.
	slot:    Option<NodeId>,
	/// The insertion mark beside the `drop` node it would land on.
	mark:    Option<NodeId>,
	/// Where it would land.
	target:  Option<Target>,
}

/// Where a lifted child would land.
#[derive(Clone, PartialEq)]
enum Target {
	/// Its container, before the `n`th of its other children.
	Slot(usize),
	/// Before or after `drop` node `id`.
	Drop {
		/// The node's id.
		id:     String,
		/// Its `drop` action.
		act:    String,
		/// Its element.
		el:     NodeId,
		/// After it, not before.
		after:  bool,
		/// It sits in a row: before is left of it.
		across: bool,
	},
}

/// A child released, shown where it landed until the program answers.
struct Landed {
	/// The container's node id.
	list:   String,
	/// The child's element.
	el:     NodeId,
	/// The element the children sit in.
	parent: NodeId,
	/// The element it goes back before (`None`: last).
	home:   Option<NodeId>,
	/// When it goes back unanswered (document ms).
	until:  f64,
}

/// Records node `node`'s `drag` and `drop` props (from the common props) and
/// hooks a container's pointer handlers once.
pub fn props(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted) {
	let p = Props(node.props());
	let id = node.id();
	let drag = p.str("drag").filter(|a| !a.is_empty());
	let drop = p.str("drop").filter(|a| !a.is_empty());
	cx.ui.toggle_class(m.el, "sf-drop", drop.is_some());
	match drop {
		Some(act) => {
			cx.st
				.chrome
				.drag
				.drops
				.insert(id.to_owned(), act.to_owned());
		},
		None if !cx.st.chrome.drag.drops.is_empty() => {
			cx.st.chrome.drag.drops.remove(id);
		},
		None => {},
	}
	cx.ui.toggle_class(m.el, "sf-drag", drag.is_some());
	let Some(act) = drag else {
		if !cx.st.chrome.drag.lists.is_empty() && cx.st.chrome.drag.lists.remove(id).is_some() {
			for kid in &m.kids {
				if let Some(k) = cx.st.nodes.get(kid) {
					cx.ui.remove_class(k.el, "sf-drag-item");
				}
			}
		}
		return;
	};
	cx.st
		.chrome
		.drag
		.lists
		.insert(id.to_owned(), act.to_owned());
	if m.drags {
		return;
	}
	m.drags = true;
	let list = id.to_owned();
	cx.on(m.el, EventKind::PointerDown, move |st, ui, ev| press(st, ui, &list, ev));
	let list = id.to_owned();
	cx.on(m.el, EventKind::PointerMove, move |st, ui, ev| follow(st, ui, &list, ev));
	let list = id.to_owned();
	cx.on(m.el, EventKind::PointerUp, move |st, ui, ev| release(st, ui, &list, ev));
	for kind in [EventKind::PointerCancel, EventKind::LostPointerCapture] {
		let list = id.to_owned();
		cx.on(m.el, kind, move |st, ui, _| {
			if st.chrome.drag.held.as_ref().is_some_and(|h| h.list == list) {
				finish(st, ui, false);
			}
		});
	}
}

/// Marks the children of `drag` container `node` (drawn as `m`), which grab
/// rather than select (`.sf-drag-item`).
pub fn kids(cx: &mut Cx<'_>, node: &Node, m: &Mounted) {
	if cx.st.chrome.drag.lists.is_empty() || !cx.st.chrome.drag.lists.contains_key(node.id()) {
		return;
	}
	for kid in &m.kids {
		if let Some(k) = cx.st.nodes.get(kid) {
			cx.ui.add_class(k.el, "sf-drag-item");
		}
	}
}

/// A press in container `list`: arms the drag of the child under it (a
/// mouse's or pen's primary press), or lifts it at once (a finger's long
/// press, which the engine delivers as a secondary press), taking that
/// press from every menu.
fn press(st: &mut State, ui: &mut Document, list: &str, ev: &mut Event) {
	if !st.host.listens {
		return;
	}
	let touch = ev.pointer.kind == PointerType::Touch;
	let long = touch && ev.button == PointerButton::Secondary;
	if !long && (touch || ev.button != PointerButton::Primary) {
		return;
	}
	let Some(list_el) = st.nodes.get(list).map(|m| m.el) else {
		return;
	};
	if let Some(h) = &st.chrome.drag.held {
		// A container inside this one took the press.
		if !h.lifted
			&& h.list != list
			&& ui.contains(h.el)
			&& ui.inclusive_ancestors(h.el).any(|n| n == list_el)
		{
			return;
		}
		// What is left of a press that never ended.
		finish(st, ui, false);
	}
	let Some(act) = st.chrome.drag.lists.get(list) else {
		return;
	};
	let Some(m) = st.nodes.get(list) else {
		return;
	};
	if ui
		.closest(ev.target, "input,textarea,button,select")
		.is_some()
	{
		return;
	}
	// The child holding the press: the element up from it with the id of one.
	let hit = ui
		.inclusive_ancestors(ev.target)
		.take_while(|&n| n != m.el)
		.find_map(|n| {
			let id = ui.attr(n, "data-id").and_then(|v| v.text())?;
			Some((m.kids.iter().position(|k| *k == *id)?, n))
		});
	let Some((from, el)) = hit else {
		return;
	};
	let Some(parent) = ui.parent(el) else {
		return;
	};
	let siblings = ui.children(parent);
	let home = siblings
		.iter()
		.position(|&c| c == el)
		.and_then(|at| siblings.get(at + 1))
		.copied();
	st.chrome.drag.held = Some(Held {
		list: list.to_owned(),
		act: act.clone(),
		item: m.kids[from].clone(),
		el,
		parent,
		home,
		from,
		press: Vec2::new(ev.x, ev.y),
		pointer: Vec2::new(ev.x, ev.y),
		touch,
		lifted: false,
		across: false,
		grab: Vec2::ZERO,
		shift: Vec2::ZERO,
		slot: None,
		mark: None,
		target: None,
	});
	if long {
		// The finger's hold is the drag's: no hold menu, no pane menu.
		ev.stop();
		ev.prevent();
		lift(st, ui);
		follow_pointer(st, ui);
		st.out.push(Output::Haptic(Haptic::Medium));
		st.dirty = true;
	}
}

/// The pointer moved over container `list`: past the threshold the pressed
/// child lifts; a lifted one follows it and its slot moves to where it would
/// land.
fn follow(st: &mut State, ui: &mut Document, list: &str, ev: &mut Event) {
	let Some(h) = st.chrome.drag.held.as_mut().filter(|h| h.list == list) else {
		return;
	};
	h.pointer = Vec2::new(ev.x, ev.y);
	if !h.lifted {
		if (h.pointer - h.press).length() < THRESHOLD {
			return;
		}
		lift(st, ui);
	}
	ev.prevent();
	ev.stop();
	follow_pointer(st, ui);
	retarget(st, ui);
}

/// The release over container `list`: a lifted child lands (a press that
/// never lifted was a click).
fn release(st: &mut State, ui: &mut Document, list: &str, ev: &mut Event) {
	let Some(h) = st.chrome.drag.held.as_ref().filter(|h| h.list == list) else {
		return;
	};
	// The long press's own release: the finger is still down.
	if h.touch && ev.button == PointerButton::Secondary {
		return;
	}
	if !h.lifted {
		st.chrome.drag.held = None;
		return;
	}
	ev.prevent();
	ev.stop();
	finish(st, ui, true);
}

/// Takes the held child out of the flow, a slot of its size left in its
/// place, and shows it (over its insertion mark, hidden until a `drop` node
/// takes it) in the window's top layer, above every clipping ancestor.
fn lift(st: &mut State, ui: &mut Document) {
	let Some(list_el) = st
		.chrome
		.drag
		.held
		.as_ref()
		.and_then(|h| st.nodes.get(&h.list))
		.map(|m| m.el)
	else {
		return;
	};
	let boxes = st
		.chrome
		.drag
		.held
		.as_ref()
		.map_or_default(|h| shown(st, ui, h, true));
	let Some(h) = st.chrome.drag.held.as_mut() else {
		return;
	};
	let _span = tracing::debug_span!("surface_drag", list = %h.list, item = %h.item).entered();
	h.across = runs_across(boxes.iter().map(|s| s.1));
	let r = ui.rect(h.el).raw();
	let z = ui.zoom_of(h.el);
	h.grab = h.press - r.origin();
	h.lifted = true;
	ui.deny_click();
	let slot = ui.create(Tag::Div);
	// It draws no node: the view's placement of the children leaves it be.
	ui.add_class(slot, "sf-deco");
	ui.add_class(slot, "sf-drag-slot");
	ui.set_attr(slot, "aria-hidden", "true");
	ui.style(slot)
		.set(Property::Width, z.local(r.w))
		.set(Property::Height, z.local(r.h));
	ui.insert_before(h.parent, slot, Some(h.el));
	h.slot = Some(slot);
	h.target = Some(Target::Slot(h.from));
	let mark = ui.create(Tag::Div);
	// Neither draws a node: the view's placement of the children leaves them be.
	ui.add_class(mark, "sf-deco");
	ui.add_class(mark, "sf-drop-mark");
	ui.add_class(mark, "sf-gone");
	ui.set_attr(mark, "aria-hidden", "true");
	ui.append(h.parent, mark);
	h.mark = Some(mark);
	ui.add_class(h.el, "sf-lifted");
	ui.style(h.el)
		.set(Property::Width, z.local(r.w))
		.set(Property::Height, z.local(r.h));
	// Passive, as a tooltip: they own no keys, and the child, presented
	// last, draws over the mark.
	ui.show_top_layer(mark, LayerTier::Tooltip, InputTrap::None);
	ui.show_top_layer(h.el, LayerTier::Tooltip, InputTrap::None);
	ui.add_class(list_el, "sf-dragging");
	ui.set_pointer_capture(list_el);
	st.dirty = true;
}

/// Puts the lifted child under the pointer where it was grabbed.
fn follow_pointer(st: &mut State, ui: &mut Document) {
	let Some(h) = st.chrome.drag.held.as_mut().filter(|h| h.lifted) else {
		return;
	};
	let r = ui.rect(h.el).raw();
	let z = ui.zoom_of(h.el);
	// Where it lies untranslated, then the shift putting the grabbed point
	// under the pointer.
	let base = r.origin() - h.shift;
	h.shift = h.pointer - h.grab - base;
	ui.style(h.el)
		.set(Property::Transform, Transform::translate(z.local(h.shift.x), z.local(h.shift.y)));
}

/// Moves the slot (or the drop mark) to where the lifted child would land.
fn retarget(st: &mut State, ui: &mut Document) {
	let Some(h) = st.chrome.drag.held.as_ref().filter(|h| h.lifted) else {
		return;
	};
	let Some(list_el) = st.nodes.get(&h.list).map(|m| m.el) else {
		return;
	};
	let (x, y) = (h.pointer.x, h.pointer.y);
	let inside = holds(ui.rect(list_el).raw(), x, y);
	let drop = if inside {
		None
	} else {
		drop_at(st, ui, h, x, y)
	};
	let others = others(st, h);
	let target = drop.unwrap_or_else(|| {
		let shown = shown(st, ui, h, false);
		Target::Slot(index_at(&shown, others.len(), h.across, x, y))
	});
	let Some(h) = st.chrome.drag.held.as_mut() else {
		return;
	};
	if h.target.as_ref() == Some(&target) {
		return;
	}
	if let Some(Target::Drop { el, .. }) = h.target.replace(target.clone()) {
		unmark(ui, el);
	}
	let Some(slot) = h.slot else {
		return;
	};
	match target {
		Target::Slot(at) => {
			let before = others.get(at).copied().or_else(|| {
				// After the last other child: before whatever follows it.
				let last = *others.last()?;
				let kids = ui.children(h.parent);
				let i = kids.iter().position(|&c| c == last)?;
				kids[i + 1..].iter().copied().find(|&c| c != slot)
			});
			ui.remove_class(slot, "sf-gone");
			ui.insert_before(h.parent, slot, before);
			if let Some(mark) = h.mark {
				ui.add_class(mark, "sf-gone");
			}
		},
		Target::Drop { el, after, across, .. } => {
			ui.add_class(slot, "sf-gone");
			ui.add_class(el, "sf-drop-at");
			ui.toggle_class(el, "sf-drop-after", after);
			ui.toggle_class(el, "sf-drop-across", across);
			place_mark(ui, h, el, after, across);
		},
	}
	if h.touch {
		st.out.push(Output::Haptic(Haptic::Selection));
	}
	st.dirty = true;
}

/// Ends the drag under way: when `commit`, the lifted child lands where its
/// slot or drop mark shows and the program hears of it; else it goes home.
fn finish(st: &mut State, ui: &mut Document, commit: bool) {
	let Some(h) = st.chrome.drag.held.take() else {
		return;
	};
	if !h.lifted {
		return;
	}
	if let Some(el) = st.nodes.get(&h.list).map(|m| m.el) {
		ui.remove_class(el, "sf-dragging");
	}
	ui.release_pointer_capture();
	if let Some(Target::Drop { el, .. }) = &h.target {
		unmark(ui, *el);
	}
	let alive = ui.contains(h.el);
	let floated = alive.then(|| ui.rect(h.el).raw());
	if alive {
		ui.hide_top_layer(h.el);
		ui.remove_class(h.el, "sf-lifted");
		ui.style(h.el)
			.clear(Property::Transform)
			.clear(Property::Width)
			.clear(Property::Height);
	}
	let target = if commit && alive {
		h.target.clone()
	} else {
		None
	};
	let landed = match target {
		Some(Target::Slot(at)) if at != h.from => {
			if let Some(slot) = h.slot {
				ui.insert_before(h.parent, h.el, Some(slot));
			}
			st.event(json!({
				"ev": "action", "id": h.list, "act": h.act, "item": h.item, "value": at,
			}));
			true
		},
		Some(Target::Drop { id, act, after, .. }) => {
			ui.add_class(h.el, "sf-drag-gone");
			let side = if after { "after" } else { "before" };
			st.event(json!({
				"ev": "action", "id": id, "act": act, "item": h.item, "value": side,
			}));
			true
		},
		_ => false,
	};
	for deco in [h.slot, h.mark].into_iter().flatten() {
		if ui.contains(deco) {
			ui.remove(deco);
		}
	}
	if landed {
		st.chrome.drag.landed = Some(Landed {
			list:   h.list,
			el:     h.el,
			parent: h.parent,
			home:   h.home,
			until:  ui.now + SETTLE_MS,
		});
		if h.touch {
			st.out.push(Output::Haptic(Haptic::Light));
		}
	}
	if let Some(from) = floated
		&& !ui.has_class(h.el, "sf-drag-gone")
	{
		glide(st, ui, h.el, from);
	}
	st.dirty = true;
}

/// Before the regions draw a new document: a drag whose container the frame
/// redraws (or whose child went) goes home, and a landed child whose
/// container it redraws goes back where the program's order puts it.
pub fn sync(cx: &mut Cx<'_>) {
	let doc = cx.doc();
	// A forced redraw (a new font, zoom or setting) draws every node again.
	let redrawn = |st: &State, list: &str| match (doc.get(list), st.nodes.get(list)) {
		(Some(node), Some(m)) => st.look.force || Some(doc.subtree_epoch(node)) != m.subtree,
		_ => true,
	};
	if cx
		.st
		.chrome
		.drag
		.held
		.as_ref()
		.is_some_and(|h| redrawn(cx.st, &h.list) || !cx.ui.contains(h.el))
	{
		finish(cx.st, cx.ui, false);
	}
	if cx
		.st
		.chrome
		.drag
		.landed
		.as_ref()
		.is_some_and(|l| redrawn(cx.st, &l.list))
	{
		settle(cx.st, cx.ui, false);
	}
}

/// Puts a landed child the program left unanswered back home once its time
/// is up; returns when that is (document ms) while it waits.
pub fn tick(ui: &mut Document, st: &mut State, now: f64) -> Option<f64> {
	let until = st.chrome.drag.landed.as_ref()?.until;
	if now < until {
		return Some(until);
	}
	settle(st, ui, true);
	None
}

/// Puts the landed child back home and shown, gliding there when `glides`.
fn settle(st: &mut State, ui: &mut Document, glides: bool) {
	let Some(l) = st.chrome.drag.landed.take() else {
		return;
	};
	if !ui.contains(l.el) {
		return;
	}
	let was = ui.rect(l.el).raw();
	let hidden = ui.has_class(l.el, "sf-drag-gone");
	ui.remove_class(l.el, "sf-drag-gone");
	if ui.contains(l.parent)
		&& ui.parent(l.el) == Some(l.parent)
		&& l.home.is_none_or(|n| ui.parent(n) == Some(l.parent))
	{
		ui.insert_before(l.parent, l.el, l.home);
	}
	if glides && !hidden {
		glide(st, ui, l.el, was);
	}
	st.dirty = true;
}

/// Glides `el` from box `from` into where it is laid out now.
fn glide(st: &State, ui: &mut Document, el: NodeId, from: Rect) {
	if st.out_of_sight() {
		return;
	}
	let to = ui.rect(el).raw();
	let d = from.origin() - to.origin();
	if d.x.abs() < 0.5 && d.y.abs() < 0.5 {
		return;
	}
	let z = ui.zoom_of(el);
	ui.animate(
		el,
		vec![
			Keyframe::new().set(Property::Transform, Transform::translate(z.local(d.x), z.local(d.y))),
			Keyframe::new().set(Property::Transform, Transform::translate(0.0_f32, 0.0_f32)),
		],
		timing(GLIDE_MS, OUT, Fill::None),
	);
}

/// Takes the drop target's classes off `el`.
fn unmark(ui: &mut Document, el: NodeId) {
	if ui.contains(el) {
		ui.remove_class(el, "sf-drop-at");
		ui.remove_class(el, "sf-drop-after");
		ui.remove_class(el, "sf-drop-across");
	}
}

/// Shows the insertion mark on the side of `drop` node `el` the lifted child
/// would land on (see [`mark_line`]).
fn place_mark(ui: &mut Document, h: &Held, el: NodeId, after: bool, across: bool) {
	let Some(mark) = h.mark else {
		return;
	};
	ui.remove_class(mark, "sf-gone");
	ui.toggle_class(mark, "sf-across", across);
	let r = ui.rect(el).raw();
	let near = neighbour(ui, el, after);
	let (start, len) = mark_line(r, near, after, across);
	// The mark lies where the lifted child does untranslated: both sit at
	// their container's origin.
	let at = start - (ui.rect(h.el).raw().origin() - h.shift);
	let z = ui.zoom_of(h.el);
	ui.style(mark)
		.set(Property::Transform, Transform::translate(z.local(at.x), z.local(at.y)))
		.var("--sf-mark-len", Length::Px(z.local(len)));
}

/// The box of the sibling a child landing before `el` (`after`: after it)
/// would lie against: the nearest one on that side that takes room.
fn neighbour(ui: &mut Document, el: NodeId, after: bool) -> Option<Rect> {
	let kids = ui.children(ui.parent(el)?).to_vec();
	let at = kids.iter().position(|&c| c == el)?;
	let mut boxed = |&c: &NodeId| {
		if matches!(ui.node(c).kind, NodeKind::Text(_)) {
			return None;
		}
		let r = ui.rect(c).raw();
		(r.w > 0.0 || r.h > 0.0).then_some(r)
	};
	if after {
		kids[at + 1..].iter().find_map(&mut boxed)
	} else {
		kids[..at].iter().rev().find_map(&mut boxed)
	}
}

/// Where the insertion mark's line runs for a child landing before (`after`:
/// after) a node boxed `r` whose neighbour on that side is boxed `near`: its
/// start (window px) and length. It runs along the node's side, midway into
/// the gap between the two, at most [`MARK_GAP`] / 2 from the node; on the
/// node's edge itself with no neighbour there or one that overlaps it.
fn mark_line(r: Rect, near: Option<Rect>, after: bool, across: bool) -> (Vec2, f32) {
	// Along the way the siblings run: a box's near and far edge.
	let span = |b: Rect| {
		if across {
			(b.x, b.x + b.w)
		} else {
			(b.y, b.y + b.h)
		}
	};
	let (lo, hi) = span(r);
	let side = if after { hi } else { lo };
	let gap = near.map_or(0.0, |n| {
		let (lo, hi) = span(n);
		if after { lo - side } else { side - hi }
	});
	let out = gap.clamp(0.0, MARK_GAP) / 2.0;
	let at = if after { side + out } else { side - out };
	if across {
		(Vec2::new(at, r.y), r.h)
	} else {
		(Vec2::new(r.x, at), r.w)
	}
}

/// The elements of the held child's siblings, in order.
fn others(st: &State, h: &Held) -> Vec<NodeId> {
	st.nodes.get(&h.list).map_or_default(|m| {
		m.kids
			.iter()
			.filter(|k| **k != h.item)
			.filter_map(|k| st.nodes.get(k).map(|n| n.el))
			.collect()
	})
}

/// The boxes of the container's children that take room, with their index
/// among the held child's siblings (`with`: the held child too, at its
/// index among all of them).
fn shown(st: &State, ui: &mut Document, h: &Held, with: bool) -> Vec<(usize, Rect)> {
	let Some(m) = st.nodes.get(&h.list) else {
		return Vec::new();
	};
	m.kids
		.iter()
		.filter(|k| with || **k != h.item)
		.enumerate()
		.filter_map(|(i, k)| Some((i, st.nodes.get(k)?.el)))
		.filter_map(|(i, el)| {
			let r = ui.rect(el).raw();
			(r.w > 0.0 || r.h > 0.0).then_some((i, r))
		})
		.collect()
}

/// Whether boxes `rects`, in order, run across: one starts right of the one
/// before it, on its line.
fn runs_across(rects: impl IntoIterator<Item = Rect>) -> bool {
	let mut last: Option<Rect> = None;
	for r in rects {
		if let Some(a) = last
			&& r.x >= a.right() - 1.0
			&& r.y < a.bottom()
			&& a.y < r.bottom()
		{
			return true;
		}
		last = Some(r);
	}
	false
}

/// The index among `len` siblings, of which `shown` take room, that a child
/// dropped at `(x, y)` takes: before the first shown one past the pointer
/// (below its middle; `across`: on a later row, or on the pointer's row
/// right of its middle).
fn index_at(shown: &[(usize, Rect)], len: usize, across: bool, x: f32, y: f32) -> usize {
	if !across {
		return shown
			.iter()
			.find(|(_, r)| y < r.y + r.h / 2.0)
			.map_or(len, |s| s.0);
	}
	// Rows: a box starting below the middle of the row so far starts the
	// next.
	let mut rows: Vec<(f32, f32)> = Vec::new();
	let mut row_of = Vec::with_capacity(shown.len());
	for (_, r) in shown {
		match rows.last_mut() {
			Some((top, bottom)) if r.y < *top + (*bottom - *top) / 2.0 => {
				*bottom = (*bottom).max(r.bottom());
			},
			_ => rows.push((r.y, r.bottom())),
		}
		row_of.push(rows.len() - 1);
	}
	let row = rows
		.iter()
		.position(|&(_, bottom)| y < bottom)
		.unwrap_or_else(|| rows.len().saturating_sub(1));
	shown
		.iter()
		.zip(row_of)
		.find(|((_, r), at)| *at > row || (*at == row && x < r.x + r.w / 2.0))
		.map_or(len, |((i, _), _)| *i)
}

/// The `drop` node under `(x, y)` that the held child may land on (the
/// smallest; not the child or inside it), and on which side of it.
fn drop_at(st: &State, ui: &mut Document, h: &Held, x: f32, y: f32) -> Option<Target> {
	let mut best: Option<(f32, Target)> = None;
	for (id, act) in &st.chrome.drag.drops {
		let Some(el) = st.nodes.get(id).map(|m| m.el) else {
			continue;
		};
		if !ui.contains(el) || ui.inclusive_ancestors(el).any(|n| n == h.el) {
			continue;
		}
		let r = ui.rect(el).raw();
		if !holds(r, x, y) {
			continue;
		}
		let area = r.w * r.h;
		// The smallest wins; of two as large, the one inside the other.
		if let Some((best_area, Target::Drop { el: best_el, .. })) = &best
			&& area >= *best_area
			&& !ui.ancestors(el).any(|n| n == *best_el)
		{
			continue;
		}
		let across = ui.parent(el).is_some_and(|p| {
			let kids: Vec<NodeId> = ui
				.children(p)
				.iter()
				.copied()
				.filter(|&c| !matches!(ui.node(c).kind, NodeKind::Text(_)))
				.collect();
			let rects: Vec<Rect> = kids.into_iter().map(|c| ui.rect(c).raw()).collect();
			runs_across(rects.into_iter().filter(|r| r.w > 0.0 || r.h > 0.0))
		});
		let after = if across {
			x > r.x + r.w / 2.0
		} else {
			y > r.y + r.h / 2.0
		};
		best = Some((area, Target::Drop { id: id.clone(), act: act.clone(), el, after, across }));
	}
	best.map(|(_, t)| t)
}

/// Whether box `r` holds point `(x, y)`.
fn holds(r: Rect, x: f32, y: f32) -> bool {
	x >= r.x && x < r.right() && y >= r.y && y < r.bottom()
}

#[cfg(test)]
mod tests {
	use super::*;

	fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
		Rect { x, y, w, h }
	}

	#[test]
	fn the_mark_runs_in_the_gap_on_the_landing_side() {
		let node = rect(10.0, 20.0, 100.0, 30.0);
		// After it, an 8px gap down: the gap's middle, as wide as the node.
		let next = rect(10.0, 58.0, 100.0, 30.0);
		assert_eq!(mark_line(node, Some(next), true, false), (Vec2::new(10.0, 54.0), 100.0));
		// Before it with nothing above: its own top edge.
		assert_eq!(mark_line(node, None, false, false), (Vec2::new(10.0, 20.0), 100.0));
		// In a row, a neighbour far to the left keeps the mark by the node, as
		// tall as it.
		let far = rect(-300.0, 20.0, 100.0, 30.0);
		assert_eq!(mark_line(node, Some(far), false, true), (Vec2::new(2.0, 20.0), 30.0));
		// A neighbour wrapped to the next line starts before the node ends: no
		// gap to split.
		let wrapped = rect(0.0, 60.0, 40.0, 30.0);
		assert_eq!(mark_line(node, Some(wrapped), true, true), (Vec2::new(110.0, 20.0), 30.0));
	}

	#[test]
	fn a_column_lands_before_the_first_middle_below_the_pointer() {
		let shown = [(0, rect(0.0, 0.0, 100.0, 20.0)), (1, rect(0.0, 20.0, 100.0, 20.0))];
		assert_eq!(index_at(&shown, 2, false, 50.0, 5.0), 0);
		assert_eq!(index_at(&shown, 2, false, 50.0, 15.0), 1);
		assert_eq!(index_at(&shown, 2, false, 50.0, 35.0), 2);
	}

	#[test]
	fn wrapped_rows_land_by_row_then_across() {
		// Two rows of two chips.
		let shown = [
			(0, rect(0.0, 0.0, 40.0, 20.0)),
			(1, rect(50.0, 0.0, 40.0, 20.0)),
			(2, rect(0.0, 30.0, 40.0, 20.0)),
			(3, rect(50.0, 30.0, 40.0, 20.0)),
		];
		assert!(runs_across(shown.iter().map(|s| s.1)));
		assert_eq!(index_at(&shown, 4, true, 60.0, 10.0), 1);
		assert_eq!(index_at(&shown, 4, true, 95.0, 10.0), 2);
		assert_eq!(index_at(&shown, 4, true, 5.0, 40.0), 2);
		assert_eq!(index_at(&shown, 4, true, 95.0, 40.0), 4);
		// Above the first row: on it.
		assert_eq!(index_at(&shown, 4, true, 60.0, -10.0), 1);
	}
}
