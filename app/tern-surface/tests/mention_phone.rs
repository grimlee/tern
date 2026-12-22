//! omp's `@` file strip on a phone: the crumb steps back out of a folder
//! through the composer's text, and a file reference deletes as one token.
//! omp's mention bar (`@`, `^`, `#`) docks above the composer, where a
//! finger's tap on a row inserts it. In the `/` strip a tap runs a command
//! and its fill arrow puts it in the prompt, the keyboard staying up.

use serde_json::{Value, json};
use stencil_ui::{EditCommand, NodeId};
use tern_surface::EditOp;

use crate::support::Pane;

impl Pane {
	/// A phone pane whose composer editor `in` holds `text`, the caret at
	/// `cursor`, with `decor`.
	fn phone_editor(text: &str, cursor: usize, decor: Value) -> Self {
		let mut pane = Self::new();
		pane.phone = true;
		pane.frame(json!([
			["add", "main", "s1", null, {"id": "main", "k": "col"}],
			["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
				{"id": "k", "k": "col", "p": {"role": "omp.editor"}, "c": [
					{"id": "in", "k": "editor", "p": {"text": text, "cursor": cursor, "decor": decor}}
				]}
			]}],
			["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
			["focus", "in"]
		]));
		pane.sync();
		pane
	}

	/// The `@` strip listing `src/`: a folder and a file.
	fn strip(&mut self) {
		let item = |id: &str, name: &str, icon: &str| {
			json!({"id": format!("f.list/{id}"), "k": "item", "p": {
				"label": [{"t": name, "s": "strong"}], "detail": "", "icon": icon
			}})
		};
		self.frame(json!([["add", "ac", "layer", null, {"id": "ac", "k": "overlay", "p": {
			"anchor": {"caret": "in"}, "role": "omp.autocomplete"
		}, "c": [{"id": "f", "k": "col", "c": [{"id": "f.list", "k": "list", "c": [
			item("src/surface/", "surface/", "folder"),
			item("src/lib.rs", "lib.rs", "file")
		]}]}]}]]));
		self.sync();
		self.sync();
	}

	/// The `/` strip listing two commands.
	fn commands(&mut self) {
		let item = |name: &str, detail: &str| {
			json!({"id": format!("c.list/{name}"), "k": "item", "p": {
				"label": [{"t": format!("/{name}")}], "detail": [{"t": detail, "s": "muted"}]
			}})
		};
		self.frame(json!([["add", "ac", "layer", null, {"id": "ac", "k": "overlay", "p": {
			"anchor": {"caret": "in"}, "role": "omp.autocomplete"
		}, "c": [{"id": "c", "k": "col", "c": [{"id": "c.list", "k": "list", "c": [
			item("compact", "Compact the context"),
			item("model", "Pick a model")
		]}]}]}]]));
		self.sync();
		self.sync();
	}

	/// Lays the pane out as a phone host does with the keyboard up: a
	/// 390×508 window, the chat over the composer, the layer over both.
	fn keyboard_up(&mut self) {
		let ui = &mut self.app.ui;
		ui.set_viewport(390.0, 508.0, 1.0);
		ui.set_style(self.host, "height:380px".to_owned());
		let layer = ui.children(ui.body())[2];
		ui.set_style(layer, "position:absolute;left:0;top:0;width:390px;height:508px".to_owned());
		ui.update(ui.now);
		self.sync();
	}

	/// omp's `@` palette over the composer editor `in`: three files, the
	/// first selected, under the scopes' bar, reading up from it.
	fn mention_bar(&mut self) {
		let file = |name: &str, dir: &str| {
			json!({"id": format!("file:{dir}/{name}"), "label": name, "icon": "file",
				"facts": {"right": dir}})
		};
		let items = [
			file("main.rs", "crates/tern/src"),
			file("picker.rs", "crates/surface/src/kinds"),
			file("lists.md", "docs/src/elements"),
		];
		let order: Vec<&Value> = items.iter().map(|i| &i["id"]).collect();
		self.frame(json!([["add", "mp", "layer", null, {"id": "mp", "k": "picker", "p": {
			"role": "omp.mention-picker", "modal": false, "size": "md", "density": "snug",
			"layout": "rows", "search": "bar", "flow": "up", "preview": "none",
			"anchor": {"caret": "in"},
			"columns": [{"id": "right", "format": "text", "priority": 1, "min": 6}],
			"items": items, "order": order, "selected": "file:crates/tern/src/main.rs",
			"scopes": [
				{"id": "files", "label": "Files", "icon": "file"},
				{"id": "models", "label": "Models", "icon": "cpu"},
				{"id": "chat", "label": "Chat", "icon": "message"}
			],
			"query": "", "placeholder": "Search"
		}}]]));
		for _ in 0..3 {
			self.sync();
		}
	}

	/// The attached elements with class `class`.
	fn all_by_class(&self, class: &str) -> Vec<NodeId> {
		let ui = &self.app.ui;
		ui.nodes
			.iter()
			.map(|(id, _)| id)
			.filter(|&id| ui.is_attached(id) && ui.has_class(id, class))
			.collect()
	}

	/// The attached element with class `class`.
	fn by_class(&self, class: &str) -> NodeId {
		let ui = &self.app.ui;
		ui.nodes
			.iter()
			.map(|(id, _)| id)
			.find(|&id| ui.is_attached(id) && ui.has_class(id, class))
			.unwrap_or_else(|| panic!("no .{class}"))
	}
}

#[test]
fn the_crumb_steps_back_out_of_the_folder() {
	let mut pane = Pane::phone_editor("look at @src/", 13, json!([]));
	pane.strip();
	let crumb = pane.by_class("ph-crumb");
	assert!(!pane.app.ui.has_class(crumb, "sf-hidden"), "inside src/");
	assert_eq!(pane.app.ui.text_content(crumb), "‹src/");
	pane.events();
	pane.click(crumb);
	pane.sync();
	assert_eq!(pane.events(), [
		json!({"ev": "edit", "sf": "s1", "id": "in", "from": 9, "to": 13, "text": "", "cursor": 9, "len": 13})
	]);
}

#[test]
fn the_mention_bar_docks_above_the_composer_and_a_tap_inserts() {
	let mut pane = Pane::phone_editor("look at @", 9, json!([]));
	pane.keyboard_up();
	pane.mention_bar();
	let composer = pane.el("k").expect("composer drawn");
	let top = pane.app.ui.rect(composer).raw().y;
	let rows: Vec<NodeId> = pane
		.all_by_class("pk-row")
		.into_iter()
		.filter(|&r| pane.app.ui.attr(r, "data-pk").is_some())
		.collect();
	assert_eq!(rows.len(), 3, "every file a row");
	let parts = [pane.by_class("pk-sheet"), pane.by_class("pk-sbar")];
	for el in parts.into_iter().chain(rows.iter().copied()) {
		let r = pane.app.ui.rect(el).raw();
		assert!(r.h > 0.0, "drawn");
		assert!(r.bottom() <= top, "{r:?} clears the composer's top {top}");
	}
	let row = rows
		.iter()
		.copied()
		.find(|&r| pane.app.ui.text_content(r).contains("picker.rs"))
		.expect("picker.rs drawn");
	pane.events();
	let at = pane.middle(row);
	pane.tap_at(at);
	pane.sync();
	let item = "file:crates/surface/src/kinds/picker.rs";
	assert_eq!(pane.events(), [
		json!({"ev": "select", "sf": "s1", "id": "mp", "item": item}),
		json!({"ev": "activate", "sf": "s1", "id": "mp", "item": item}),
	]);
	pane.frame(json!([["set", "mp", {"tap": "select"}]]));
	pane.sync();
	pane.tap_at(at);
	pane.sync();
	assert_eq!(pane.events(), [json!({"ev": "select", "sf": "s1", "id": "mp", "item": item})]);
}

#[test]
fn a_tap_on_a_command_runs_it_and_its_fill_arrow_puts_it_in_the_prompt() {
	let mut pane = Pane::phone_editor("/", 1, json!([]));
	// Tern's phone shell: the strip's phone sheet (`omp-phone.css`) applies.
	let root = pane.app.ui.root();
	pane.app.ui.add_class(root, "tn-phone");
	pane.keyboard_up();
	pane.commands();
	// The keys (and so the keyboard) sit on the pane's host, as in Tern; the
	// strip in the layer is outside it.
	let host = pane.host;
	pane.app.ui.set_attr(host, "tabindex", 0);
	pane.app.ui.focus(host);
	let field = Some(host);
	assert_eq!(pane.app.ui.focused(), field, "the prompt has the keys");
	let row = pane.el("c.list/compact").expect("the command drawn");
	let fill = pane
		.all_by_class("sf-item-fill")
		.into_iter()
		.find(|&f| pane.app.ui.parent(f) == Some(row))
		.expect("the row ends in its fill arrow");
	assert!(pane.app.ui.rect(fill).raw().w > 0.0, "the arrow shows");
	let ev = |ev: &str| json!({"ev": ev, "sf": "s1", "id": "c.list", "item": "c.list/compact"});

	pane.events();
	let at = pane.middle(row);
	pane.tap_at(at);
	pane.sync();
	assert_eq!(pane.events(), [ev("activate")], "a tap runs the command");
	assert_eq!(pane.app.ui.focused(), field, "the keyboard stays up");

	let at = pane.middle(fill);
	pane.tap_at(at);
	pane.sync();
	assert_eq!(pane.events(), [ev("select")], "the fill arrow completes it");
	assert_eq!(pane.app.ui.focused(), field, "the keyboard stays up to type its arguments");
}

#[test]
fn a_file_reference_deletes_as_one_token() {
	let decor = json!([{"from": 8, "to": 19, "s": "accent strong"}]);
	let mut pane = Pane::phone_editor("look at @src/lib.rs ", 19, decor);
	let erase = EditOp::Command(EditCommand::DeleteBackward);
	assert!(pane.view.accepts(&pane.app.ui, erase), "the token is native editing's");
	let edited = pane
		.view
		.edit(&mut pane.app.ui, erase)
		.expect("deletes the token");
	assert_eq!(
		edited.event,
		Some(
			json!({"ev": "edit", "sf": "s1", "id": "in", "from": 8, "to": 19, "text": "", "cursor": 8, "len": 20})
		)
	);
}
