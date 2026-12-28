//! The Files pane's view switcher: the header's title.
//!
//! In a git checkout the title (folder glyph, root name, host chip and a
//! chevron) is the door to the pane's views (Files, Changes, Branches &
//! tags): a click on it, or ↓ while it has focus, drops them down out of it
//! as one body with it (`.ft-views.open`, files.css), the view shown
//! marked. A choice shows that view and folds the column, as do Esc,
//! another click on the title and input elsewhere. ↑ ↓ Home End move
//! through the views (kit roving focus). Outside a checkout, or while the
//! segmented switcher shows the views ([`super::band`]), the title is a
//! label (`disabled`).

use stencil_ui::{
	Document, Event, EventKind, Key, NodeId,
	top_layer::{InputTrap, LayerTier},
};

use super::{FilesTab, Tern, show_tab};

/// Wires the title and the views' column (the pane's mount).
pub fn attach(app: &mut Tern) {
	let Some((title, views, tab_buttons)) = super::switch_nodes(app) else {
		return;
	};
	let doc = &mut app.ui;
	doc.set_attr(views, "inert", true);
	doc.set_attr(views, "aria-orientation", "vertical");
	for node in [title, views] {
		doc.on(node, EventKind::KeyDown, move |doc, ev| {
			key(doc, ev, title, views, tab_buttons);
		});
	}
}

/// Offers the views from the title while the pane follows a git checkout
/// (`on`), else folds them and leaves the title a label.
pub fn offer(app: &mut Tern, on: bool) {
	if !on {
		fold(app);
	}
	let expanded = is_open(app);
	let Some((title, views, _)) = super::switch_nodes(app) else {
		return;
	};
	let ui = &mut app.ui;
	ui.toggle_class(views, "on", on);
	if on {
		ui.remove_attr(title, "disabled");
		ui.set_attr(title, "aria-haspopup", "true");
		ui.set_attr(title, "aria-expanded", if expanded { "true" } else { "false" });
	} else {
		ui.set_attr(title, "disabled", true);
		ui.remove_attr(title, "aria-haspopup");
		ui.remove_attr(title, "aria-expanded");
	}
}

/// Whether the views are down.
fn is_open(app: &Tern) -> bool {
	super::switch_nodes(app).is_some_and(|(_, views, _)| app.ui.has_class(views, "open"))
}

/// Chooses view `tab`: the column folds and the pane shows it.
pub fn choose(app: &mut Tern, tab: FilesTab) {
	fold(app);
	show_tab(app, tab);
}

/// The title's click: drops the views, or folds them when they're down.
pub fn toggle(app: &mut Tern) {
	if is_open(app) { fold(app) } else { open(app) }
}

/// Drops the views out of the title. Input outside both folds them.
fn open(app: &mut Tern) {
	let Some((title, views, _)) = super::switch_nodes(app) else {
		return;
	};
	open_doc(&mut app.ui, title, views);
}

fn open_doc(doc: &mut Document, title: NodeId, views: NodeId) {
	if doc.has_class(views, "open") || !doc.has_class(views, "on") {
		return;
	}
	doc.add_class(title, "open");
	doc.add_class(views, "open");
	doc.remove_attr(views, "inert");
	doc.set_attr(title, "aria-expanded", "true");
	doc.show_top_layer(views, LayerTier::Popover, InputTrap::None);
	doc.set_layer_light_dismiss(views, Some(title));
	doc.on_layer_dismiss(views, move |doc| fold_doc(doc, title, views));
}

/// Folds the views back into the title, handing focus back to it if it
/// was in them.
pub fn fold(app: &mut Tern) {
	let Some((title, views, _)) = super::switch_nodes(app) else {
		return;
	};
	fold_doc(&mut app.ui, title, views);
}

fn fold_doc(doc: &mut Document, title: NodeId, views: NodeId) {
	if !doc.has_class(views, "open") {
		return;
	}
	let had_focus = doc
		.focused()
		.is_some_and(|f| doc.inclusive_ancestors(f).any(|n| n == views));
	doc.hide_top_layer(views);
	doc.remove_class(title, "open");
	doc.remove_class(views, "open");
	doc.set_attr(views, "inert", true);
	doc.set_attr(title, "aria-expanded", "false");
	if had_focus {
		doc.focus(title);
	}
}

/// Keys on the title and the views: ↓ on the title drops them, focus on
/// the view shown; Esc folds them.
fn key(doc: &mut Document, ev: &mut Event, title: NodeId, views: NodeId, tab_buttons: [NodeId; 3]) {
	match ev.key {
		Some(Key::Down) if ev.target == title => {
			if !doc.has_class(views, "on") {
				return;
			}
			ev.prevent();
			open_doc(doc, title, views);
			let shown = tab_buttons.into_iter().find(|&b| doc.has_class(b, "on"));
			if let Some(view) = shown {
				doc.focus(view);
			}
		},
		Some(Key::Escape) if doc.has_class(views, "open") => {
			ev.prevent();
			ev.stop();
			fold_doc(doc, title, views);
		},
		_ => {},
	}
}
