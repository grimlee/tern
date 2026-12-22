//! `menu`: opening, picking, check and radio rows, disabled and submenu rows,
//! program precedence, inert surfaces, and right-click menus with rich entries.

use serde_json::{Value, json};
use stencil_ui::{InputEvent, Modifiers, NodeId, Pointer, PointerButton};
use tern_surface::{
	Output,
	view::{MenuItem, MenuRow},
};

use crate::support::{Pane, apc};

fn menu(id: &str, props: Value) -> Value {
	json!({"id": id, "k": "menu", "p": props})
}

/// Rows of every type: an action, a check, a radio group, a disabled row, a
/// submenu and a danger row.
fn items() -> Value {
	json!([
		{"header": "Deployment"},
		{"id": "logs", "label": "Open logs", "icon": "list", "keys": ["cmd", "L"]},
		{"id": "follow", "label": "Follow output", "checked": false},
		"-",
		{"id": "name", "label": "Name", "radio": "sort", "checked": true},
		{"id": "size", "label": "Size", "radio": "sort"},
		{"id": "pin", "label": "Pin", "disabled": "Sign in first"},
		{"id": "export", "label": "Export", "items": [{"id": "csv", "label": "CSV"}]},
		"-",
		{"id": "delete", "label": "Delete…", "danger": true},
	])
}

impl Pane {
	fn is_open(&self, id: &str) -> bool {
		self.app.ui.has_class(self.el(id).expect("drawn"), "open")
	}

	fn trigger(&self, id: &str) -> NodeId {
		let el = self.el(id).expect("drawn");
		self.child(el, "sf-menu-trigger")
	}

	fn item_checked(&self, act: &str) -> bool {
		let row = self.row(act);
		self
			.app
			.ui
			.attr(row, "aria-checked")
			.and_then(|v| v.text())
			.as_deref()
			== Some("true")
	}

	fn right_click(&mut self, el: NodeId) {
		let r = self.app.ui.rect(el).raw();
		self.app.ui.handle_input(InputEvent::PointerDown {
			x:       r.x + 4.0,
			y:       r.center().y,
			button:  PointerButton::Secondary,
			clicks:  1,
			pointer: Pointer::default(),
			mods:    Modifiers::default(),
		});
	}
}

#[test]
fn the_trigger_opens_at_once_and_a_row_sends_its_action() {
	let mut pane = Pane::new();
	pane.main(&[menu("m", json!({"text": "Deploy", "items": items()}))]);
	assert!(!pane.is_open("m"));
	let trigger = pane.trigger("m");
	pane.click(trigger);
	assert!(pane.is_open("m"), "open before the sync");
	pane.sync();
	assert_eq!(pane.events(), [json!({"ev": "toggle", "id": "m", "open": true, "sf": "s1"})]);
	let logs = pane.row("logs");
	pane.click(logs);
	assert!(!pane.is_open("m"), "a pick closes it");
	pane.sync();
	assert_eq!(pane.events(), [
		json!({"ev": "action", "id": "m", "act": "logs", "sf": "s1"}),
		json!({"ev": "toggle", "id": "m", "open": false, "sf": "s1"}),
	]);
}

#[test]
fn a_check_row_flips_and_reports_its_state() {
	let mut pane = Pane::new();
	pane.main(&[menu("m", json!({"open": true, "items": items()}))]);
	assert!(!pane.item_checked("follow"));
	let row = pane.row("follow");
	pane.click(row);
	assert!(pane.item_checked("follow"), "flipped before the sync");
	pane.sync();
	let events = pane.events();
	assert_eq!(
		events[0],
		json!({"ev": "action", "id": "m", "act": "follow", "checked": true, "sf": "s1"})
	);
	// Open again: the flip stands until the program changes `checked`.
	let trigger = pane.trigger("m");
	pane.click(trigger);
	pane.sync();
	pane.events();
	assert!(pane.item_checked("follow"));
	let row = pane.row("follow");
	pane.click(row);
	pane.sync();
	assert_eq!(
		pane.events()[0],
		json!({"ev": "action", "id": "m", "act": "follow", "checked": false, "sf": "s1"})
	);
}

#[test]
fn a_radio_row_turns_its_group_over() {
	let mut pane = Pane::new();
	pane.main(&[menu("m", json!({"open": true, "items": items()}))]);
	assert!(pane.item_checked("name") && !pane.item_checked("size"));
	let size = pane.row("size");
	pane.click(size);
	assert!(pane.item_checked("size") && !pane.item_checked("name"));
	pane.sync();
	assert_eq!(
		pane.events()[0],
		json!({"ev": "action", "id": "m", "act": "size", "checked": true, "sf": "s1"})
	);
	// The program moves the group itself: its change wins.
	let mut changed = items();
	changed[4]["checked"] = json!(false);
	changed[5]["checked"] = json!(false);
	pane.frame(json!([["set", "m", {"open": true, "items": changed}]]));
	pane.sync();
	assert!(!pane.item_checked("size") && !pane.item_checked("name"));
}

#[test]
fn disabled_rows_and_submenu_rows_send_nothing() {
	let mut pane = Pane::new();
	pane.main(&[menu("m", json!({"open": true, "items": items()}))]);
	let pin = pane.row("pin");
	assert_eq!(
		pane
			.app
			.ui
			.attr(pin, "title")
			.and_then(|v| v.text())
			.as_deref(),
		Some("Sign in first")
	);
	pane.click(pin);
	let export = pane.row("export");
	pane.click(export);
	pane.sync();
	assert!(pane.is_open("m"));
	assert_eq!(pane.events(), [] as [Value; 0]);
	// The submenu opened; its row sends its own id.
	let csv = pane.row("csv");
	pane.click(csv);
	pane.sync();
	assert_eq!(pane.events()[0], json!({"ev": "action", "id": "m", "act": "csv", "sf": "s1"}));
}

#[test]
fn a_changed_open_prop_wins_over_the_pointer() {
	let mut pane = Pane::new();
	pane.main(&[menu("m", json!({"open": true, "items": items()}))]);
	let trigger = pane.trigger("m");
	pane.click(trigger);
	pane.sync();
	assert!(!pane.is_open("m"));
	pane.events();
	// Same prop again: the pointer's close stands.
	pane.frame(json!([["set", "m", {"open": true, "items": items(), "text": "x"}]]));
	pane.sync();
	assert!(!pane.is_open("m"));
	pane.frame(json!([["set", "m", {"open": false, "items": items()}]]));
	pane.sync();
	assert!(!pane.is_open("m"));
	pane.frame(json!([["set", "m", {"open": true, "items": items()}]]));
	pane.sync();
	assert!(pane.is_open("m"));
	assert_eq!(pane.events(), [] as [Value; 0]);
}

#[test]
fn a_quiet_surface_neither_opens_nor_sends() {
	let mut pane = Pane::new();
	pane
		.screen
		.feed(&apc("o", &json!({"id": "q", "mode": "inline", "listen": false})));
	pane.screen.feed(&apc(
		"f",
		&json!({"sf": "q", "s": 1, "ops": [
			["add", "main", "q", null, {"id": "main", "k": "col", "c": [
				menu("m", json!({"items": items()})),
				menu("o", json!({"open": true, "items": [{"id": "go"}]})),
			]}],
		]}),
	));
	pane.sync();
	let trigger = pane.trigger("m");
	pane.click(trigger);
	assert!(!pane.is_open("m"));
	let go = pane.row("go");
	pane.click(go);
	pane.sync();
	assert!(pane.is_open("o"));
	assert_eq!(pane.events(), [] as [Value; 0]);
}

/// The context menu `node` right-clicked asks for.
fn context_menu(pane: &mut Pane, node: &str) -> Vec<MenuItem> {
	let el = pane.el(node).expect("drawn");
	pane.right_click(el);
	pane
		.view
		.take()
		.into_iter()
		.find_map(|out| match out {
			Output::Menu { items, .. } => Some(items),
			_ => None,
		})
		.expect("a context menu")
}

#[test]
fn a_string_context_menu_stays_as_it_was() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "t", "k": "text", "p": {"text": "api", "actions": {"menu": ["restart", "open-file"]}}})]);
	let items = context_menu(&mut pane, "t");
	let rows: Vec<(&str, &str)> = items
		.iter()
		.map(|i| (i.act.as_str(), i.label.as_str()))
		.collect();
	assert_eq!(rows, [("restart", "Restart"), ("open-file", "Open file"), ("copy", "Copy")]);
	assert!(
		items
			.iter()
			.all(|i| i.row == MenuRow::Item && i.icon.is_none())
	);
}

#[test]
fn a_hidden_copy_leaves_copy_out_of_the_context_menu() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "t", "k": "text", "p": {"text": "To do 3", "actions": {"menu": [
		"reset-order",
		{"id": "copy", "hidden": true},
		{"id": "spare", "hidden": true},
	]}}})]);
	let acts: Vec<String> = context_menu(&mut pane, "t")
		.into_iter()
		.map(|i| i.act)
		.collect();
	assert_eq!(acts, ["reset-order"]);
}

#[test]
fn a_rich_context_menu_keeps_its_rows_and_reports_checks() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "t", "k": "text", "p": {"text": "api", "actions": {"menu": [
		{"id": "logs", "label": "Open logs", "icon": "list", "keys": ["cmd", "L"]},
		{"id": "follow", "label": "Follow output", "checked": true},
		"-",
		{"header": "Danger"},
		{"id": "delete", "label": "Delete…", "danger": true, "disabled": "Read only"},
	]}}})]);
	let items = context_menu(&mut pane, "t");
	let rows: Vec<(MenuRow, &str)> = items.iter().map(|i| (i.row, i.act.as_str())).collect();
	assert_eq!(rows, [
		(MenuRow::Item, "logs"),
		(MenuRow::Item, "follow"),
		(MenuRow::Separator, ""),
		(MenuRow::Header, ""),
		(MenuRow::Item, "delete"),
		(MenuRow::Separator, ""),
		(MenuRow::Item, "copy"),
	]);
	assert_eq!(items[0].keys, ["cmd", "L"]);
	assert_eq!(items[0].icon.as_deref(), Some("list"));
	assert_eq!(items[3].label, "Danger");
	assert_eq!(items[4].disabled.as_deref(), Some("Read only"));
	assert!(items[4].danger);
	pane.view.menu_chosen("t", None, "follow");
	pane.sync();
	assert_eq!(pane.events(), [
		json!({"ev": "action", "id": "t", "act": "follow", "checked": false, "sf": "s1"})
	]);
}

/// A trigger's caret sits on its label's line, past its end, inside the
/// trigger: it doesn't wrap under the label.
#[test]
fn a_caret_sits_beside_its_label() {
	let mut pane = Pane::new();
	pane.main(&[menu("m", json!({"text": "Claude Opus 4.5", "caret": true, "items": items()}))]);
	let trigger = pane.trigger("m");
	let parts = [trigger, pane.child(trigger, "sf-btn-label"), pane.child(trigger, "sf-menu-caret")];
	let [cell, label, caret] = parts.map(|el| pane.app.ui.rect(el).raw());
	assert!(caret.x >= label.x + label.w, "past the label: {label:?} {caret:?}");
	assert!((caret.center().y - label.center().y).abs() < 1.0, "on its line: {label:?} {caret:?}");
	assert!(
		label.y >= cell.y && caret.y + caret.h <= cell.y + cell.h,
		"inside the trigger: {cell:?} {label:?} {caret:?}"
	);
}

/// A split's options chevron centers in its cell: a plain split's, and plan
/// review's wider Approve one.
#[test]
fn a_split_chevron_centers_in_its_cell() {
	for role in ["", "omp.plan.approve"] {
		let mut pane = Pane::new();
		pane.main(&[
			json!({"id": "b", "k": "buttons", "p": {"variant": "split", "role": role}, "c": [
				{"id": "go", "k": "button", "p": {"text": "Approve", "variant": "primary"}},
				menu("more", json!({"trigger": "primary", "icon": "chev", "items": items()})),
			]}),
		]);
		let trigger = pane.trigger("more");
		let parts = [trigger, pane.child(trigger, "ico")];
		let [cell, icon] = parts.map(|el| pane.app.ui.rect(el).raw());
		assert!(
			(icon.center().x - cell.center().x).abs() < 0.5,
			"{role:?} centered: {cell:?} {icon:?}"
		);
		assert!(
			(icon.center().y - cell.center().y).abs() < 0.5,
			"{role:?} centered: {cell:?} {icon:?}"
		);
	}
}

/// On a phone, plan review's Approve chevron centers in its wider cell too.
#[test]
fn a_phone_plan_approve_chevron_centers_in_its_cell() {
	let mut pane = Pane::new();
	pane.phone = true;
	let root = pane.app.ui.root();
	pane.app.ui.add_class(root, "tn-phone");
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
	["add", "ov", "layer", null, {"id": "ov", "k": "overlay", "p": {
		"anchor": "center", "size": "lg", "modal": true, "role": "omp.overlay.planReview", "head": "Plan",
	}, "c": [{"id": "b", "k": "buttons", "p": {"variant": "split", "role": "omp.plan.approve"}, "c": [
		{"id": "go", "k": "button", "p": {"text": "Approve", "variant": "primary"}},
		menu("more", json!({"trigger": "primary", "icon": "chev", "items": items()})),
	]}]}]]));
	pane.sync();
	let trigger = pane.trigger("more");
	let [cell, icon] = [trigger, pane.child(trigger, "ico")].map(|el| pane.app.ui.rect(el).raw());
	assert!((icon.center().x - cell.center().x).abs() < 0.5, "centered: {cell:?} {icon:?}");
}

#[test]
fn copy_on_a_list_row_copies_its_label_and_detail() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "l", "k": "list", "c": [
		{"id": "pg", "k": "item", "p": {"label": [{"t": "Postgres"}], "detail": "Relational", "actions": {"menu": ["note"]}}},
	]})]);
	let acts: Vec<String> = context_menu(&mut pane, "pg")
		.into_iter()
		.map(|i| i.act)
		.collect();
	assert_eq!(acts, ["note", "copy"]);
	pane.view.menu_chosen("pg", None, "copy");
	pane.sync();
	let out = pane.view.take();
	assert!(
		out.contains(&Output::Copy { text: "Postgres\nRelational".into(), node: Some("pg".into()) }),
		"{out:?}"
	);
	assert!(!out.iter().any(|o| matches!(o, Output::Event(_))), "copy is Tern's: {out:?}");
}
