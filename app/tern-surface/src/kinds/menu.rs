//! Menus (`docs/src/elements/lists.md`).
//!
//! `menu` is a button that opens a dropdown of commands; [`open`] draws the
//! popover other kinds open from their own anchors (a menubar's titles, a
//! nav's or breadcrumb's overflow).
//!
//! The rows are [`Item`]s, the model `actions.menu` context menus share
//! ([`crate::view::parse_menu`]): an action with an icon, shortcut keys, a
//! detail line (a rich two-line row), a check or radio mark, a submenu, a
//! disabled reason or a danger tone; `"-"` a separator, `{header}` a title.
//!
//! DOM: `div.sf.sf-menu[.open] > [button.sf-menu-trigger.sf-button(…as the
//! `button` kind…, aria-haspopup=menu, aria-expanded)[> span.sf-menu-caret],
//! div.sf-menu-pop]`, the popover being `div.sf-menu-pop[role=menu]
//! [data-variant=default|dense][data-align=start|end][.marks] > (
//! div.sf-menu-sep[role=separator] | div.sf-menu-head[role=presentation] |
//! div.sf-menu-item[role=menuitem|menuitemcheckbox|menuitemradio]
//! [data-act][.active][.open][.dis][.danger][.rich][.sub](aria-checked,
//! aria-disabled) > [span.sf-menu-lead > (svg.ico | i.sf-menu-check |
//! i.sf-menu-dot), span.sf-menu-text > [span.sf-menu-label,
//! span.sf-menu-detail], span.sf-menu-keys, span.sf-menu-more > svg,
//! div.sf-menu-pop.sf-menu-subpop]) )`.
//!
//! Pointer acts locally (like `el` controls): a click on the trigger opens or
//! closes the menu at once and sends `toggle {open}`; a click on a row sends
//! `action {act, checked?}` (a check flips, a radio turns on and its group's
//! others off), closes the menu and sends `toggle {open: false}`. A press
//! outside closes it too. Resting on a submenu row opens its submenu. A
//! changed `open` (or any item's `checked`) prop wins over what the pointer
//! did. Keys stay with the program, which drives `open` and `active` (the
//! highlighted row; its submenus open along the way).

use std::{cell::RefCell, rc::Rc};

use serde_json::{Value, json};
use stencil_hash::HashMap;
use stencil_i18n::tr;
use stencil_term::Node;
use stencil_ui::{
	Document, EventKind, NodeId, PointerButton, Tag, gfx,
	top_layer::{InputTrap, LayerTier},
};

pub use crate::view::{MenuItem as Item, MenuRow as Row};
use crate::{
	icons,
	kinds::{button, chips},
	props::Props,
	view::{Cx, Mounted, Pass, State},
};

/// Reads menu entries (an `items` prop, an `actions.menu`): strings, `"-"`,
/// `{header}` and item objects ([`crate::view::parse_menu`]).
pub(crate) fn items(v: &[Value]) -> Vec<Item> {
	crate::view::parse_menu(v)
}

/// The popover's look.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Variant {
	/// Kit's menu: 32px rows.
	#[default]
	Default,
	/// 24px rows, 12.5px text.
	Dense,
}

impl Variant {
	/// The `variant` prop (unknown: default).
	pub(crate) fn from_prop(v: Option<&str>) -> Self {
		if v == Some("dense") {
			Self::Dense
		} else {
			Self::Default
		}
	}

	/// Its `data-variant`.
	const fn name(self) -> &'static str {
		match self {
			Self::Default => "default",
			Self::Dense => "dense",
		}
	}
}

/// How [`open`] draws a popover.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Opts<'a> {
	/// Row size.
	pub variant: Variant,
	/// The highlighted row's id (the program's keyboard cursor); the
	/// submenus holding it, and its own, open.
	pub active:  Option<&'a str>,
	/// Align the popover's right edge with the anchor's (else its left).
	pub end:     bool,
}

/// Draws a menu popover of `items` into `anchor` (which it makes the
/// positioning box: `.sf-menu-anchor`, `position: relative`), below it, and
/// returns it (`div.sf-menu-pop`; remove it, or toggle its `hidden` class,
/// to close). A click on a choosable row while the surface listens flips its
/// mark in place and calls `pick`; it does not close the popover (the
/// caller does). Resting on a submenu row opens its submenu.
pub(crate) fn open(
	cx: &mut Cx<'_>,
	anchor: NodeId,
	items: &[Item],
	opts: Opts<'_>,
	pick: impl Fn(&mut State, &mut Document, &str, Option<bool>) + 'static,
) -> NodeId {
	cx.ui.add_class(anchor, "sf-menu-anchor");
	let pop = level(cx, anchor, items, opts);
	cx.ui.set_attr(pop, "data-variant", opts.variant.name());
	cx.ui
		.set_attr(pop, "data-align", if opts.end { "end" } else { "start" });
	// One click handler for every level: the innermost row hit.
	let marks: Rc<Marks> = Rc::new({
		let mut m = HashMap::default();
		collect(items, &mut m);
		m
	});
	cx.on(pop, EventKind::PointerDown, |_: &mut State, _ui, ev| {
		if ev.button == PointerButton::Primary {
			ev.keep_focus();
		}
	});
	cx.on(pop, EventKind::Click, move |st, ui, ev| {
		ev.stop();
		let Some(row) = ui
			.inclusive_ancestors(ev.target)
			.find(|&n| ui.has_class(n, "sf-menu-item"))
		else {
			return;
		};
		if ui.has_class(row, "dis") {
			return;
		}
		if ui.has_class(row, "sub") {
			stencil_kit::menu_show_submenu(ui, row);
			return;
		}
		let Some(act) = ui
			.attr(row, "data-act")
			.and_then(|v| v.text())
			.map(|t| t.into_owned())
		else {
			return;
		};
		if !st.host.listens {
			return;
		}
		let (checked, radio) = marks.get(&act).cloned().unwrap_or_default();
		// The row's drawn state: an earlier flip stands until a rebuild.
		let now = checked.map(|_| radio.is_some() || !ui.has_class(row, "on"));
		if let Some(on) = now {
			if let Some(group) = &radio {
				// The group's rows are this row's siblings in the same level.
				if let Some(parent) = ui.parent(row) {
					for sib in ui.children(parent).to_vec() {
						if ui.attr(sib, "data-radio").and_then(|v| v.text()).as_deref()
							== Some(group.as_str())
						{
							set_mark(ui, sib, sib == row);
						}
					}
				}
			} else {
				set_mark(ui, row, on);
			}
		}
		pick(st, ui, &act, now);
	});
	pop
}

/// Every row's `checked` and `radio` group, by id.
type Marks = HashMap<String, (Option<bool>, Option<String>)>;

/// Records every row's mark state by id.
fn collect(items: &[Item], out: &mut Marks) {
	for i in items {
		if i.row == Row::Item {
			out.insert(i.act.clone(), (i.checked, i.radio.clone()));
			collect(&i.items, out);
		}
	}
}

/// Adapts surface props to the shared menu data model.
fn menu_data(item: &Item) -> stencil_kit::MenuData<String> {
	let mut data = stencil_kit::MenuData::new(item.act.clone(), item.label.clone());
	data.kind = match item.row {
		Row::Item => stencil_kit::MenuDataKind::Item,
		Row::Separator => stencil_kit::MenuDataKind::Separator,
		Row::Header => stencil_kit::MenuDataKind::Section,
	};
	data.icon = item
		.icon
		.as_ref()
		.filter(|name| icons::named(name).is_some())
		.cloned();
	data.keys = (!item.keys.is_empty()).then(|| stencil_kit::named_chord(&item.keys));
	data.detail.clone_from(&item.detail);
	data.checked = item.checked;
	data.radio = item.radio.is_some();
	data.radio_group.clone_from(&item.radio);
	data.enabled = item.disabled.is_none();
	data.disabled_reason.clone_from(&item.disabled);
	data.danger = item.danger;
	data.submenu = item.items.iter().map(menu_data).collect();
	data
}

/// Draws a controlled menu through kit's nested-level renderer.
fn level(cx: &mut Cx<'_>, parent: NodeId, items: &[Item], opts: Opts<'_>) -> NodeId {
	let items: Vec<_> = items.iter().map(menu_data).collect();
	let classes = stencil_kit::MenuLevelClasses {
		menu:      "sf-menu-pop",
		submenu:   "sf-menu-subpop",
		separator: "sf-menu-sep",
		section:   "sf-menu-head",
		row:       stencil_kit::MenuRowClasses {
			row:   "sf-menu-item",
			lead:  "sf-menu-lead",
			check: "sf-menu-check",
			dot:   "sf-menu-dot",
			icon:  "sf-menu-ic",
			text:  stencil_kit::MenuTextClasses {
				text:   "sf-menu-text",
				label:  "sf-menu-label",
				detail: "sf-menu-detail",
			},
			keys:  "sf-menu-keys",
			more:  "sf-menu-more",
		},
	};
	let (pop, rows) = stencil_kit::menu_inline_levels(
		cx.ui,
		parent,
		&items,
		opts.active,
		&classes,
		&|ui, parent, name| {
			if let Some(icon) = icons::named(name) {
				chips::append_icon(ui, parent, icon);
				true
			} else {
				false
			}
		},
	);
	for row in rows {
		cx.on(row, EventKind::PointerEnter, move |_: &mut State, ui, _| {
			if !ui.has_class(row, "dis") {
				stencil_kit::menu_show_submenu(ui, row);
			}
		});
	}
	pop
}

/// Draws check or radio row `row` checked or not.
fn set_mark(ui: &mut Document, row: NodeId, on: bool) {
	ui.toggle_class(row, "on", on);
	ui.set_attr(row, "aria-checked", if on { "true" } else { "false" });
}

/// Fits visible top-level popovers beneath this kind's anchors, inside the
/// viewport, and inside the overlay card holding `root` when there is one:
/// the card clips, so a menu in a sheet's foot (plan review's dock) opens
/// upward instead of under the card's edge.
pub(crate) fn fit(ui: &mut Document, root: NodeId) {
	let viewport = ui.viewport;
	let mut bounds = gfx::Rect::from_origin_size(gfx::Vec2::ZERO, viewport);
	let mut up = ui.parent(root);
	while let Some(node) = up {
		if ui.has_class(node, "sf-ov-card") {
			bounds = bounds.intersect(&ui.rect_now(node).raw());
			break;
		}
		up = ui.parent(node);
	}
	let mut pending = vec![root];
	while let Some(node) = pending.pop() {
		for i in 0..ui.children(node).len() {
			let child = ui.children(node)[i];
			if ui.has_class(child, "sf-menu-pop") {
				if !ui.has_class(child, "sf-menu-subpop") {
					let size = ui.box_size(child);
					if size.w > 0.0 && size.h > 0.0 {
						let end = ui
							.attr(child, "data-align")
							.and_then(|v| v.text())
							.as_deref()
							== Some("end");
						stencil_kit::menu_place_inline(ui, node, child, end, bounds);
					}
				}
			} else {
				pending.push(child);
			}
		}
	}
}

/// Appends a `<tag class=class>` to `parent`.
fn el(ui: &mut Document, parent: NodeId, tag: Tag, class: &str) -> NodeId {
	let n = ui.create(tag);
	ui.add_class(n, class);
	ui.append(parent, n);
	n
}

/// The pointer's choices, kept until a changed prop takes over.
#[derive(Default)]
struct Local {
	/// Opened or closed by the pointer.
	open:   Option<bool>,
	/// Check rows flipped, by id.
	checks: HashMap<String, bool>,
	/// Radio groups' picked row, by group.
	radios: HashMap<String, String>,
}

/// A drawn `menu` node.
#[derive(Default)]
struct Menu {
	/// The trigger button.
	trigger: Option<NodeId>,
	/// Retained trigger parts.
	button:  button::Btn,
	caret:   Option<NodeId>,
	/// The popover drawn.
	pop:     Option<NodeId>,
	/// The pointer's choices (shared with the handlers).
	local:   Rc<RefCell<Local>>,
	/// The `open` prop last drawn.
	open:    Option<bool>,
	/// Every row's `checked` prop last drawn, in order.
	checked: Vec<Option<bool>>,
}

/// Every row's `checked` prop, depth first.
fn checks(items: &[Item], out: &mut Vec<Option<bool>>) {
	for i in items {
		out.push(i.checked);
		checks(&i.items, out);
	}
}

/// Applies the pointer's flips to `items`.
fn apply(items: &mut [Item], local: &Local) {
	for i in items {
		if i.checked.is_some() {
			if let Some(group) = &i.radio {
				if let Some(on) = local.radios.get(group) {
					i.checked = Some(*on == i.act);
				}
			} else if let Some(&on) = local.checks.get(&i.act) {
				i.checked = Some(on);
			}
		}
		apply(&mut i.items, local);
	}
}

/// Opens or closes `menu` node element `root` as the pointer did.
fn show(
	ui: &mut Document,
	root: NodeId,
	pop: Option<NodeId>,
	trigger: NodeId,
	open: bool,
	present: bool,
) {
	ui.toggle_class(root, "open", open);
	ui.set_attr(trigger, "aria-expanded", if open { "true" } else { "false" });
	if let Some(pop) = pop {
		if open && present {
			ui.show_top_layer(pop, LayerTier::Popover, InputTrap::None);
			ui.set_layer_light_dismiss(pop, Some(trigger));
		} else {
			ui.hide_top_layer(pop);
		}
	}
}

/// Builds or patches a `menu` node.
pub fn render(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, pass: Pass) {
	let root = m.el;
	let id = node.id().to_owned();
	if pass.first {
		let trigger = cx.ui.create(Tag::Button);
		cx.ui.add_class(trigger, "sf-menu-trigger");
		cx.ui.append(root, trigger);
		cx.ui.set_attr(trigger, "aria-haspopup", "menu");
		let local = Rc::clone(&m.state::<Menu>().local);
		m.state::<Menu>().trigger = Some(trigger);
		cx.on(trigger, EventKind::PointerDown, |_: &mut State, _ui, ev| {
			if ev.button == PointerButton::Primary {
				ev.keep_focus();
			}
		});
		let tid = id.clone();
		cx.on(trigger, EventKind::Click, move |st, ui, ev| {
			ev.stop();
			if !st.host.listens || ui.has_class(trigger, "disabled") {
				return;
			}
			let open = !ui.has_class(root, "open");
			local.borrow_mut().open = Some(open);
			let pop = st
				.nodes
				.get(&tid)
				.and_then(|m| m.get::<Menu>())
				.and_then(|m| m.pop);
			show(ui, root, pop, trigger, open, true);
			st.event(json!({ "ev": "toggle", "id": tid, "open": open }));
			st.dirty = true;
		});
	}
	let p = Props(node.props());
	let mut items = items(p.arr("items"));
	let menu = m.state::<Menu>();
	let Some(trigger) = menu.trigger else {
		return;
	};
	let local = Rc::clone(&menu.local);
	// A changed prop takes over from the pointer.
	let open_prop = p.get("open").and_then(Value::as_bool);
	if open_prop != menu.open {
		local.borrow_mut().open = None;
		menu.open = open_prop;
	}
	let mut drawn = Vec::new();
	checks(&items, &mut drawn);
	if drawn != menu.checked {
		let mut l = local.borrow_mut();
		l.checks.clear();
		l.radios.clear();
		menu.checked = drawn;
	}
	apply(&mut items, &local.borrow());
	if let Some(pop) = menu.pop.take() {
		cx.ui.remove(pop);
	}
	let is_open = local
		.borrow()
		.open
		.unwrap_or_else(|| open_prop.unwrap_or(false));

	// The trigger: a `button` with the trigger look.
	let mut look = button::Look::from_props(p);
	look.variant = match p.str("trigger") {
		Some("primary") => "primary",
		Some("quiet") => "quiet",
		_ => "default",
	};
	look.keys = Vec::new();
	look.on = false;
	look.busy = false;
	if look.text.is_empty() && look.icon.is_none() {
		look.icon = icons::named("more");
	}
	let title = button::tooltip(&look, p.str("title"), button::disabled(p));
	button::sync(cx.ui, trigger, &look, title, &mut menu.button, pass.first);
	if look.text.is_empty() {
		cx.ui.set_attr(
			trigger,
			"aria-label",
			p.str("title")
				.map_or_else(|| tr!("menu.menu").into_owned(), str::to_owned),
		);
	} else {
		cx.ui.remove_attr(trigger, "aria-label");
	}
	if p.flag("caret") {
		if menu.caret.is_none()
			&& let Some(icon) = icons::named("chev")
		{
			let caret = el(cx.ui, trigger, Tag::Span, "sf-menu-caret");
			cx.ui.set_attr(caret, "aria-hidden", "true");
			chips::append_icon(cx.ui, caret, icon);
			menu.caret = Some(caret);
		}
	} else if let Some(caret) = menu.caret.take() {
		cx.ui.remove(caret);
	}
	let opts = Opts {
		variant: Variant::from_prop(p.str("variant")),
		active:  p.str("active"),
		end:     p.str("align") == Some("end"),
	};
	let mut groups = HashMap::default();
	radio_groups(&items, &mut groups);
	let (pid, plocal) = (id.clone(), Rc::clone(&local));
	let pick = move |st: &mut State, ui: &mut Document, act: &str, checked: Option<bool>| {
		{
			let mut l = plocal.borrow_mut();
			if let Some(on) = checked {
				match groups.get(act) {
					Some(group) => {
						l.radios.insert(group.clone(), act.to_owned());
					},
					None => {
						l.checks.insert(act.to_owned(), on);
					},
				}
			}
			l.open = Some(false);
		}
		let mut ev = json!({ "ev": "action", "id": pid, "act": act });
		if let Some(on) = checked {
			ev["checked"] = json!(on);
		}
		st.event(ev);
		let pop = st
			.nodes
			.get(&pid)
			.and_then(|m| m.get::<Menu>())
			.and_then(|m| m.pop);
		show(ui, root, pop, trigger, false, false);
		st.event(json!({ "ev": "toggle", "id": pid, "open": false }));
		st.dirty = true;
	};
	let pop = open(cx, root, &items, opts, pick);
	let (dl, did) = (Rc::clone(&local), id);
	cx.on(pop, EventKind::Dismiss, move |st, ui, ev| {
		if ev.target != pop {
			return;
		}
		ev.prevent();
		if !ui.has_class(root, "open") {
			ui.hide_top_layer(pop);
			return;
		}
		dl.borrow_mut().open = Some(false);
		show(ui, root, Some(pop), trigger, false, false);
		st.event(json!({ "ev": "toggle", "id": did, "open": false }));
		st.dirty = true;
	});
	m.state::<Menu>().pop = Some(pop);
	show(cx.ui, root, Some(pop), trigger, is_open, cx.st.host.listens);
}

/// Every radio row's group, by id.
fn radio_groups(items: &[Item], out: &mut HashMap<String, String>) {
	for i in items {
		if let Some(g) = &i.radio {
			out.insert(i.act.clone(), g.clone());
		}
		radio_groups(&i.items, out);
	}
}
