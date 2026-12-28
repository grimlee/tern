//! `scroll`: a stuck view follows its growing content until the user
//! scrolls up from its end, then counts what arrives unseen; the `fade`
//! chip counts the children below the fold.

use serde_json::{Value, json};
use stencil_ui::{NodeId, ScrollBehavior};

use crate::support::Pane;

/// Child `i`: a text two lines tall.
fn kid(i: usize) -> Value {
	let text = format!("line {i}");
	json!({"id": format!("k{i}"), "k": "text", "p": {"text": text, "min": {"h": "2lines"}}})
}

/// A pane drawing `scroll` node `log` six lines tall with `props` over
/// children `k0`…, `n` of them.
fn pane(props: &Value, n: usize) -> Pane {
	let mut pane = Pane::new();
	let mut p = json!({"max": {"h": "6lines"}});
	if let (Some(p), Some(extra)) = (p.as_object_mut(), props.as_object()) {
		p.extend(extra.clone());
	}
	let kids: Vec<Value> = (0..n).map(kid).collect();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "log", "k": "scroll", "p": p, "c": kids},
	]}]]));
	pane.sync();
	pane
}

fn log(pane: &Pane) -> NodeId {
	pane.el("log").expect("log drawn")
}

/// The element that scrolls.
fn view(pane: &Pane) -> NodeId {
	pane.child(log(pane), "sf-scroll-view")
}

fn top(pane: &Pane) -> f32 {
	pane.app.ui.node(view(pane)).scroll[1]
}

fn max(pane: &Pane) -> f32 {
	pane.app.ui.max_scroll(view(pane))[1]
}

fn at_end(pane: &Pane) -> bool {
	(top(pane) - max(pane)).abs() < 1.0
}

/// The height of one child.
fn row(pane: &Pane) -> f32 {
	pane.app.ui.box_size(pane.el("k0").expect("k0 drawn")).h
}

/// The user scrolls the view to `to`.
fn scroll_to(pane: &mut Pane, to: f32) {
	let view = view(pane);
	pane
		.app
		.ui
		.scroll_to(view, 0.0, to, ScrollBehavior::Instant);
	pane.app.ui.dispatch_pending();
	pane.sync();
}

/// Lets the view's smooth scroll run to its end.
fn glide(pane: &mut Pane) {
	pane.app.ui.update(pane.now);
	pane.now += 2000.0;
	pane.app.ui.update(pane.now);
	pane.app.ui.dispatch_pending();
	pane.sync();
}

/// Appends children `from..to` to `log`.
fn add(pane: &mut Pane, from: usize, to: usize) {
	let ops: Vec<Value> = (from..to)
		.map(|i| json!(["add", format!("k{i}"), "log", null, kid(i)]))
		.collect();
	pane.frame(Value::Array(ops));
	pane.sync();
}

/// The "↓ N new" pill.
fn pill(pane: &Pane) -> NodeId {
	let dock = pane.child(log(pane), "sf-scroll-dock");
	pane.child(dock, "sf-scroll-jump")
}

/// The "N more" chip.
fn chip(pane: &Pane) -> NodeId {
	pane.child(log(pane), "sf-scroll-more")
}

fn shown(pane: &Pane, el: NodeId) -> bool {
	pane.app.ui.has_class(el, "on")
}

/// The count `el` (pill or chip) shows.
fn count(pane: &Pane, el: NodeId) -> String {
	pane.child_text(el, "n")
}

#[test]
fn a_stuck_view_opens_at_its_end_and_follows_streamed_text_and_new_children() {
	let mut pane = pane(&json!({"stick": "end"}), 10);
	let before = max(&pane);
	assert!(before > 0.0, "ten two-line children overflow six lines");
	assert!(at_end(&pane), "pinned to the end from the start");

	pane.frame(json!([["text", "k9", "append", "\nmore\nmore\nmore\nmore"]]));
	pane.sync();
	assert!(max(&pane) > before + 1.0, "the last child grew");
	assert!(at_end(&pane), "streamed text keeps the pin");

	add(&mut pane, 10, 12);
	assert!(at_end(&pane), "new children keep the pin");
	assert!(!shown(&pane, pill(&pane)), "no pill while pinned");
}

#[test]
fn scrolling_up_unpins_and_the_pill_counts_children_not_seen() {
	let mut pane = pane(&json!({"stick": "end"}), 10);
	let old_max = max(&pane);
	scroll_to(&mut pane, 0.0);
	let pill = pill(&pane);
	assert!(shown(&pane, pill), "scrolled up: the pill offers the way back");
	assert!(pane.app.ui.has_class(pill, "bare"), "nothing new yet: the arrow alone");

	add(&mut pane, 10, 13);
	assert!(top(&pane) < 1.0, "growth below leaves an unpinned view where it is");
	assert!(!pane.app.ui.has_class(pill, "bare"));
	assert_eq!(count(&pane, pill), "3", "three children arrived unseen");

	// Down far enough to bring the first of them into view.
	let h = row(&pane);
	scroll_to(&mut pane, old_max + h);
	assert!(shown(&pane, pill), "still short of the end");
	assert_eq!(count(&pane, pill), "2", "the one now in view is seen");
}

#[test]
fn scrolling_back_to_the_end_or_the_programs_end_scroll_pins_again() {
	let mut pane = pane(&json!({"stick": "end"}), 10);
	scroll_to(&mut pane, 0.0);
	let end = max(&pane);
	scroll_to(&mut pane, end);
	assert!(!shown(&pane, pill(&pane)), "back at the end: pinned, no pill");
	add(&mut pane, 10, 11);
	assert!(at_end(&pane), "pinned again: follows");

	scroll_to(&mut pane, 0.0);
	pane.frame(json!([["scroll", "log", "end"]]));
	pane.sync();
	pane.app.ui.dispatch_pending();
	pane.sync();
	assert!(at_end(&pane), "the scroll op reaches the scroll node's view");
	add(&mut pane, 11, 12);
	assert!(at_end(&pane), "and pins it again");
	assert!(!shown(&pane, pill(&pane)));
}

#[test]
fn the_pill_jumps_to_the_end_and_pins_again() {
	let mut pane = pane(&json!({"stick": "end"}), 10);
	scroll_to(&mut pane, 0.0);
	add(&mut pane, 10, 12);
	let pill = pill(&pane);
	assert!(shown(&pane, pill));
	pane.click(pill);
	pane.app.ui.dispatch_pending();
	pane.sync();
	glide(&mut pane);
	assert!(at_end(&pane), "the pill jumps to the end");
	assert!(!shown(&pane, pill), "and goes");
	add(&mut pane, 12, 13);
	assert!(at_end(&pane), "pinned again");
}

#[test]
fn the_programs_pinned_wins_when_it_changes() {
	let mut pane = pane(&json!({"stick": "end", "pinned": false}), 10);
	assert!(top(&pane) < 1.0, "opened unpinned, at the top");
	let pill = pill(&pane);
	assert!(shown(&pane, pill));
	assert_eq!(count(&pane, pill), "7", "three of ten in view");

	pane.frame(json!([["set", "log", {"pinned": true}]]));
	pane.sync();
	assert!(at_end(&pane), "the program pins it");
	assert!(!shown(&pane, pill));

	// Unchanged, the prop leaves the user's scroll alone.
	scroll_to(&mut pane, 0.0);
	pane.frame(json!([["set", "log", {"pinned": true, "gap": "sm"}]]));
	pane.sync();
	assert!(top(&pane) < 1.0, "an unchanged `pinned` does not jump");
	assert!(shown(&pane, pill));
}

#[test]
fn the_fade_chip_counts_children_below_and_scrolls_a_page() {
	let mut pane = pane(&json!({"variant": "fade", "noun": "line"}), 10);
	let chip = chip(&pane);
	assert!(shown(&pane, chip));
	assert_eq!(count(&pane, chip), "7", "three of ten in view");
	assert_eq!(pane.child_text(chip, "w"), "more lines");
	assert!(pane.app.ui.has_class(view(&pane), "down"));
	assert!(!pane.app.ui.has_class(view(&pane), "up"));

	pane.click(chip);
	pane.app.ui.dispatch_pending();
	pane.sync();
	glide(&mut pane);
	assert!(top(&pane) > 0.0, "a click scrolls down");
	assert!(top(&pane) < row(&pane) * 3.0, "by less than a view");
	assert_eq!(count(&pane, chip), "4");
	assert!(pane.app.ui.has_class(view(&pane), "up"));

	let end = max(&pane);
	scroll_to(&mut pane, end);
	assert!(!shown(&pane, chip), "nothing below: no chip");
	assert!(!pane.app.ui.has_class(view(&pane), "down"));
}

#[test]
fn short_content_scrolls_nothing_and_shows_nothing() {
	let pane = pane(&json!({"variant": "fade", "stick": "end"}), 2);
	assert!(max(&pane) < 0.5);
	assert!(!pane.app.ui.has_class(log(&pane), "can"));
	assert!(!shown(&pane, chip(&pane)));
	assert!(!shown(&pane, pill(&pane)));
}

/// Lets scrolling rest past the `report` delay.
fn rest(pane: &mut Pane) {
	pane.now += 500.0;
	pane.app.ui.update(pane.now);
	pane.app.ui.run_callbacks();
	pane.sync();
}

#[test]
fn a_report_view_sends_where_it_rests_once_scrolling_stops() {
	let mut pane = pane(&json!({"report": true}), 12);
	let ui = &pane.app.ui;
	let (shown, content) = (ui.client_size(view(&pane)), ui.scroll_size(view(&pane)));
	let to = row(&pane) * 2.0;
	scroll_to(&mut pane, to);
	let by = to + row(&pane);
	scroll_to(&mut pane, by);
	assert!(pane.events().is_empty(), "nothing while the view may still move");
	rest(&mut pane);
	let events = pane.events();
	assert_eq!(events.len(), 1, "one event for the stretch: {events:?}");
	let ev = &events[0];
	assert_eq!((ev["ev"].as_str(), ev["id"].as_str()), (Some("scroll"), Some("log")));
	let value = &ev["value"];
	assert_eq!(value["top"], json!(top(&pane).round() as i64));
	assert_eq!(value["left"], json!(0));
	assert_eq!(value["view"]["h"], json!(shown.h.round() as i64));
	assert_eq!(value["content"]["h"], json!(content.h.round() as i64));
	rest(&mut pane);
	assert!(pane.events().is_empty(), "resting on sends nothing more");

	let mut quiet = self::pane(&json!({}), 12);
	scroll_to(&mut quiet, to);
	rest(&mut quiet);
	assert!(quiet.events().is_empty(), "without `report` the view tells nothing");
}

/// A view stuck to its end whose last child is a closed section of `n` lines.
fn stuck_section(n: usize) -> Pane {
	let mut pane = pane(&json!({"stick": "end"}), 10);
	let body: Vec<Value> = (0..n)
		.map(|i| json!({"id": format!("b{i}"), "k": "text", "p": {"text": format!("body {i}")}}))
		.collect();
	pane.frame(json!([["add", "sec", "log", null, {"id": "sec", "k": "section",
		"p": {"title": "Details", "collapsible": true, "collapsed": true}, "c": body}]]));
	pane.sync();
	assert!(at_end(&pane));
	pane
}

/// Presses the section's head and lets what it did settle, the head staying
/// where it was in the view.
fn press_section(pane: &mut Pane) {
	let head = pane.child(pane.el("sec").expect("sec drawn"), "sf-section-head");
	let y = pane.app.ui.rect(head).raw().y;
	pane.click(head);
	for _ in 0..8 {
		pane.pass(50.0);
		let at = pane.app.ui.rect(head).raw().y;
		assert!((at - y).abs() <= 1.0, "the head was at {y} and is at {at}");
	}
}

#[test]
fn a_section_opened_at_a_stuck_end_keeps_its_head_and_unpins() {
	let mut pane = stuck_section(20);
	press_section(&mut pane);
	assert!(!at_end(&pane));
	assert!(shown(&pane, pill(&pane)), "the pill offers the way back");
	let at = top(&pane);
	add(&mut pane, 10, 13);
	assert!((top(&pane) - at).abs() < 1.0, "what arrives does not move it");
	let end = max(&pane);
	scroll_to(&mut pane, end);
	add(&mut pane, 13, 14);
	assert!(at_end(&pane), "back at the end, it follows again");
}

#[test]
fn a_section_its_program_opens_at_a_stuck_end_keeps_the_end() {
	let mut pane = stuck_section(20);
	pane.frame(json!([["set", "sec", {"collapsed": false}]]));
	pane.sync();
	assert!(at_end(&pane));
}

/// A log stuck to its end whose last child is a column with a `scroll` node
/// `box` of `props` (right in the full log, it would shrink to nothing),
/// holding a closed section of `n` lines and `below` lines under it.
fn stuck_box(props: &Value, n: usize, below: usize) -> Pane {
	let mut pane = pane(&json!({"stick": "end"}), 10);
	let text = |id: String| json!({"id": id, "k": "text", "p": {"text": id}});
	let body: Vec<Value> = (0..n).map(|i| text(format!("b{i}"))).collect();
	let mut kids = vec![json!({"id": "sec", "k": "section",
		"p": {"title": "Details", "collapsible": true, "collapsed": true}, "c": body})];
	kids.extend((0..below).map(|i| text(format!("u{i}"))));
	pane.frame(json!([["add", "wrap", "log", null,
	{"id": "wrap", "k": "col", "c": [
		{"id": "box", "k": "scroll", "p": props, "c": kids},
	]}]]));
	pane.sync();
	assert!(at_end(&pane));
	pane
}

/// How far `box` of [`stuck_box`] can scroll.
fn box_max(pane: &Pane) -> f32 {
	let view = pane.child(pane.el("box").expect("box drawn"), "sf-scroll-view");
	pane.app.ui.max_scroll(view)[1]
}

#[test]
fn a_section_opened_in_a_scroll_with_room_unpins_the_stuck_one_around_it() {
	// Four lines fit the inner bound, thirty start it scrolling.
	for n in [4, 30] {
		for stick in [None, Some("end")] {
			let mut pane = stuck_box(&json!({"max": {"h": "10lines"}, "stick": stick}), n, 0);
			assert!(box_max(&pane) < 0.5, "the inner one has room");
			press_section(&mut pane);
			assert_eq!(box_max(&pane) > 0.5, n == 30, "{n} lines, {stick:?}");
			assert!(!at_end(&pane) && shown(&pane, pill(&pane)));
			let at = top(&pane);
			add(&mut pane, 10, 13);
			assert!((top(&pane) - at).abs() < 1.0, "what arrives does not move it");
		}
	}
}

#[test]
fn a_section_opened_in_a_scroll_that_scrolls_leaves_the_one_around_it_pinned() {
	let mut pane = stuck_box(&json!({"max": {"h": "3lines"}}), 30, 10);
	assert!(box_max(&pane) > 0.5);
	press_section(&mut pane);
	assert!(at_end(&pane), "only the inner one grew");
	add(&mut pane, 10, 13);
	assert!(at_end(&pane), "it follows what comes next");
}
