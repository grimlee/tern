//! Drag and drop (the common props `drag` and `drop`): a mouse drag or a
//! finger's long press and drag moves a `drag` container's child to a new
//! index or onto another container's `drop` node, the program hears one
//! event on the release and nothing before, a click stays a click, and the
//! child shows where it landed until the program's frame answers (or goes
//! home when none does, or when a frame redraws the container mid-drag).

use serde_json::{Value, json};
use stencil_math::Vec2;
use stencil_ui::{
	NodeId,
	css::{Keyword, Property},
};
use tern_surface::{Haptic, Output};

use crate::support::Pane;

impl Pane {
	/// Element `id`'s box.
	fn bounds(&mut self, id: &str) -> stencil_ui::gfx::Rect {
		let el = self.el(id).expect("drawn");
		self.app.ui.rect(el).raw()
	}

	/// The middle of element `id`.
	fn middle_id(&mut self, id: &str) -> Vec2 {
		self.bounds(id).center()
	}

	/// A point in element `id` at `share` of its height.
	fn at(&mut self, id: &str, share: f32) -> Vec2 {
		let r = self.bounds(id);
		r.origin() + Vec2::new(r.w / 2.0, r.h * share)
	}

	/// The ids of container `id`'s child elements, in order (the slot
	/// shows as `slot`).
	fn order(&self, id: &str) -> Vec<String> {
		let ui = &self.app.ui;
		let el = self.el(id).expect("drawn");
		ui.children(el)
			.iter()
			.filter_map(|&c| {
				if ui.has_class(c, "sf-drag-slot") {
					return Some("slot".to_owned());
				}
				ui.attr(c, "data-id")
					.and_then(|v| v.text())
					.map(|v| v.into_owned())
			})
			.collect()
	}

	/// Whether element `id` has class `class`.
	fn has(&self, id: &str, class: &str) -> bool {
		self.app.ui.has_class(self.el(id).expect("drawn"), class)
	}

	/// The insertion mark container `list`'s drag shows, while it shows one.
	fn mark_of(&self, list: &str) -> Option<NodeId> {
		let ui = &self.app.ui;
		ui.children(self.el(list).expect("drawn"))
			.iter()
			.copied()
			.find(|&c| ui.has_class(c, "sf-drop-mark") && !ui.has_class(c, "sf-gone"))
	}

	/// The box of the insertion mark the layers' drag shows, while it shows one.
	fn drop_mark(&mut self) -> Option<stencil_ui::gfx::Rect> {
		let mark = self.mark_of("layers")?;
		Some(self.app.ui.rect(mark).raw())
	}

	/// Whether element `el`, made to take hits for the probe, is what the
	/// pointer finds at `at`: drawn there, not cut off by a clipping
	/// ancestor, and not covered.
	fn shows_at(&mut self, el: NodeId, at: Vec2) -> bool {
		let ui = &mut self.app.ui;
		ui.style(el).set(Property::PointerEvents, Keyword::Auto);
		ui.update(self.now);
		let hit = ui.hit_test(at.x, at.y);
		ui.style(el).clear(Property::PointerEvents);
		ui.update(self.now);
		hit.is_some_and(|h| ui.inclusive_ancestors(h).any(|n| n == el))
	}
}

/// A row of text `id`.
fn row(id: &str, props: Value) -> Value {
	let mut p = json!({"text": format!("layer {id}")});
	if let (Some(p), Some(extra)) = (p.as_object_mut(), props.as_object()) {
		p.extend(extra.clone());
	}
	json!({"id": id, "k": "text", "p": p})
}

/// Shows the layers (a `drag` column: a, b with a click action, c) over
/// the facts (f1 and f2, each a `drop` target).
fn show(pane: &mut Pane) {
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "layers", "k": "col", "p": {"drag": "reorder-layer"}, "c": [
			row("a", json!({})),
			row("b", json!({"actions": {"click": "open-layer"}})),
			row("c", json!({})),
		]},
		{"id": "facts", "k": "col", "p": {"gap": "md"}, "c": [
			row("f1", json!({"drop": "move-fact"})),
			row("f2", json!({"drop": "move-fact"})),
		]},
	]}]]));
	pane.sync();
	pane.view.take();
}

#[test]
fn a_mouse_drag_moves_a_child_to_a_new_index_with_one_event_on_the_release() {
	let mut pane = Pane::new();
	show(&mut pane);
	assert!(pane.has("a", "sf-drag-item"), "the children grab");
	let from = pane.middle_id("a");
	let top = pane.bounds("a").y;
	let to = pane.at("c", 0.8);
	pane.press(from, 1);
	pane.move_to(to);
	// Lifted: it floats, a slot opened after c, and the program heard nothing.
	assert!(pane.has("a", "sf-lifted"));
	assert!(pane.has("layers", "sf-dragging"));
	assert_eq!(pane.order("layers"), ["a", "b", "c", "slot"]);
	assert_eq!(pane.events(), Vec::<Value>::new(), "nothing per move");
	// Held where it was grabbed.
	let floating = pane.bounds("a");
	assert!((floating.y - (to.y - (from.y - top))).abs() < 1.0, "under the pointer: {floating:?}");

	pane.release(to);
	assert_eq!(pane.events(), [json!({
		"ev": "action", "sf": "s1", "id": "layers", "act": "reorder-layer", "item": "a", "value": 2,
	})]);
	// It shows where it landed until the program answers.
	assert!(!pane.has("a", "sf-lifted"));
	assert!(!pane.has("layers", "sf-dragging"));
	assert_eq!(pane.order("layers"), ["b", "c", "a"]);

	// The program moves it: the order is the document's, and it stays.
	pane.frame(json!([["move", "a", "layers", null]]));
	pane.sync();
	assert_eq!(pane.order("layers"), ["b", "c", "a"]);
	pane.now += 5000.0;
	pane.app.ui.update(pane.now);
	pane.view.tick(&mut pane.app.ui, pane.now);
	assert_eq!(pane.order("layers"), ["b", "c", "a"]);
}

#[test]
fn a_move_the_program_never_answers_goes_back_home() {
	let mut pane = Pane::new();
	show(&mut pane);
	let to = pane.at("c", 0.8);
	let from = pane.middle_id("a");
	pane.press(from, 1);
	pane.move_to(to);
	pane.release(to);
	assert_eq!(pane.events().len(), 1);
	assert_eq!(pane.order("layers"), ["b", "c", "a"]);
	pane.now += 5000.0;
	pane.app.ui.update(pane.now);
	pane.view.tick(&mut pane.app.ui, pane.now);
	assert_eq!(pane.order("layers"), ["a", "b", "c"]);
}

#[test]
fn a_release_where_it_started_or_a_click_sends_no_move() {
	let mut pane = Pane::new();
	show(&mut pane);
	// Lifted and put back in its own place: nothing.
	let from = pane.middle_id("a");
	pane.press(from, 1);
	pane.move_to(from + Vec2::new(0.0, 5.0));
	assert!(pane.has("a", "sf-lifted"));
	pane.release(from + Vec2::new(0.0, 5.0));
	assert_eq!(pane.events(), Vec::<Value>::new());
	assert_eq!(pane.order("layers"), ["a", "b", "c"]);
	// A click on a child stays its click.
	let b = pane.el("b").expect("drawn");
	pane.click(b);
	pane.sync();
	assert_eq!(pane.events(), [json!({
		"ev": "action", "sf": "s1", "id": "b", "act": "open-layer",
	})]);
}

#[test]
fn a_child_dropped_on_another_containers_node_names_it_and_the_side() {
	let mut pane = Pane::new();
	show(&mut pane);
	let to = pane.at("f1", 0.8);
	let from = pane.middle_id("a");
	pane.press(from, 1);
	pane.move_to(to);
	// The slot closes; the insertion mark lies in the gap after f1, as wide as
	// it.
	assert!(pane.has("f1", "sf-drop-at"));
	assert!(pane.has("f1", "sf-drop-after"));
	let (f1, f2) = (pane.bounds("f1"), pane.bounds("f2"));
	let mark = pane.drop_mark().expect("shown");
	assert!(mark.y >= f1.bottom() && mark.bottom() <= f2.y, "{mark:?} between {f1:?} and {f2:?}");
	assert!((mark.x - f1.x).abs() < 0.5 && (mark.w - f1.w).abs() < 0.5, "{mark:?} along {f1:?}");
	assert_eq!(pane.events(), Vec::<Value>::new());
	// Back over the layers the slot takes over.
	pane.move_to(from);
	assert_eq!(pane.drop_mark(), None);
	pane.move_to(to);
	pane.release(to);
	assert_eq!(pane.events(), [json!({
		"ev": "action", "sf": "s1", "id": "f1", "act": "move-fact", "item": "a", "value": "after",
	})]);
	assert!(!pane.has("f1", "sf-drop-at"));
	assert_eq!(pane.drop_mark(), None);
	assert!(pane.has("a", "sf-drag-gone"), "hidden until the program moves it");
	assert_eq!(pane.order("layers"), ["a", "b", "c"]);

	// Before f2's upper half: before it.
	pane.frame(json!([["del", "a"], [
		"add",
		"a2",
		"facts",
		"f2",
		row("a2", json!({"drop": "move-fact"}))
	]]));
	pane.sync();
	pane.view.take();
	let to = pane.at("f2", 0.2);
	let from = pane.middle_id("b");
	pane.press(from, 1);
	pane.move_to(to);
	pane.release(to);
	assert_eq!(pane.events(), [json!({
		"ev": "action", "sf": "s1", "id": "f2", "act": "move-fact", "item": "b", "value": "before",
	})]);
}

#[test]
fn a_lifted_child_and_its_mark_show_over_a_list_beside_its_clipping_one() {
	let mut pane = Pane::new();
	// Two lanes side by side, each clipped to two of its four rows.
	let lane = |id: &str| {
		let rows: Vec<Value> = (1..=4)
			.map(|i| row(&format!("{id}{i}"), json!({"drop": "into"})))
			.collect();
		json!({"id": id, "k": "col", "p": {
			"drag": "move", "max": {"h": "2lines"}, "min": {"w": "20ch"},
		}, "c": rows})
	};
	pane
		.main(&[json!({"id": "board", "k": "row", "p": {"gap": "lg"}, "c": [lane("x"), lane("y")]})]);
	pane.view.take();
	let from = pane.middle_id("x1");
	let to = pane.at("y1", 0.8);
	pane.press(from, 1);
	pane.move_to(to);
	assert!(pane.has("x1", "sf-lifted"));
	assert!(pane.has("y1", "sf-drop-at"));
	let lane_x = pane.bounds("x");
	let floating = pane.bounds("x1");
	assert!(floating.x >= lane_x.right(), "over lane y: {floating:?}, lane x {lane_x:?}");

	// The mark shows in the gap after y1, under the child.
	let mark = pane.mark_of("x").expect("shown");
	let line = pane.app.ui.rect(mark).raw().center();
	assert!(pane.shows_at(mark, line), "the mark at {line:?}");
	let x1 = pane.el("x1").expect("drawn");
	assert!(pane.shows_at(x1, floating.center()), "the child at {floating:?}");

	pane.release(to);
	assert_eq!(pane.events(), [json!({
		"ev": "action", "sf": "s1", "id": "y1", "act": "into", "item": "x1", "value": "after",
	})]);
}

#[test]
fn a_frame_redrawing_the_container_mid_drag_puts_the_child_back() {
	let mut pane = Pane::new();
	show(&mut pane);
	let to = pane.at("c", 0.8);
	let from = pane.middle_id("a");
	pane.press(from, 1);
	pane.move_to(to);
	assert!(pane.has("a", "sf-lifted"));
	pane.frame(json!([["set", "c", {"text": "layer c, renamed"}]]));
	pane.sync();
	assert!(!pane.has("a", "sf-lifted"));
	assert_eq!(pane.order("layers"), ["a", "b", "c"]);
	pane.release(to);
	assert_eq!(pane.events(), Vec::<Value>::new());
}

#[test]
fn a_finger_held_on_a_child_lifts_it_instead_of_opening_a_menu() {
	let mut pane = Pane::new();
	pane.phone = true;
	show(&mut pane);
	let pane_menu = pane.pane_menu();
	let from = pane.middle_id("b");
	pane.hold_at(from);
	let out = pane.view.take();
	assert!(pane.has("b", "sf-lifted"), "the hold lifts it");
	assert!(!pane_menu.get(), "the pane's menu stays shut");
	assert!(
		out.iter()
			.any(|o| matches!(o, Output::Haptic(Haptic::Medium))),
		"{out:?}"
	);
	assert!(
		!out
			.iter()
			.any(|o| matches!(o, Output::Event(_) | Output::Menu { .. })),
		"{out:?}"
	);

	let to = pane.at("c", 0.8);
	pane.drag_to(to);
	assert_eq!(pane.order("layers"), ["a", "b", "c", "slot"]);
	pane.lift(to);
	assert_eq!(pane.events(), [json!({
		"ev": "action", "sf": "s1", "id": "layers", "act": "reorder-layer", "item": "b", "value": 2,
	})]);
	assert_eq!(pane.order("layers"), ["a", "c", "b"]);
}
