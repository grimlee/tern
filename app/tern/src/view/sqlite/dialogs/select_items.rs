//! Edit Table's popovers: the ordered column picker (DB4S
//! `SelectItemsPopup`: Available and Selected lists, add/remove, move
//! up/down) and the foreign key editor (DB4S `ForeignKeyEditorDelegate`:
//! referenced table, current table first, its column and the clauses).
//!
//! Both float over the dialog card next to the control that opened them,
//! which closes them again; Esc, Cancel or input outside them
//! ([`super::set_popover`]) closes them without a change, Apply hands the
//! result to Edit Table ([`super::edit_table::picked`]). In the column lists ↑↓
//! move the highlight, ⏎/Space (or a double click) moves the item across, and
//! ⌥↑/⌥↓ reorder the selected columns.

use stencil_i18n::tr;
use stencil_kit::{FieldAction, Select, SelectAction, SelectOption, TextField};
use stencil_ui::{
	Document, Event, EventKind, InlineStyle, Key, NodeId, RetainedComponent, Tag,
	css::Property as P, ui,
};
use tern_icons::Icon;

use super::edit_table::{Picked, Target};
use crate::view::Tern;

/// An open popover.
pub(super) enum Popover {
	/// The column picker.
	Items(Items),
	/// The foreign key editor.
	Fk(Fk),
}

impl Popover {
	/// Its root.
	pub(super) const fn root(&self) -> NodeId {
		match self {
			Self::Items(p) => p.root,
			Self::Fk(p) => p.root,
		}
	}

	/// What opened it (focus returns there).
	pub(super) const fn anchor(&self) -> NodeId {
		match self {
			Self::Items(p) => p.anchor,
			Self::Fk(p) => p.anchor,
		}
	}

	/// Removes it; focus inside it returns to its anchor.
	pub(super) fn close(self, ui: &mut Document) {
		let root = self.root();
		let inside = ui
			.focused()
			.is_none_or(|f| ui.inclusive_ancestors(f).any(|n| n == root));
		ui.hide_top_layer(root);
		ui.remove(root);
		if inside && ui.contains(self.anchor()) {
			stencil_kit::focus::focus(ui, self.anchor());
		}
	}

	/// What `state` shows of it.
	pub(super) fn state(&self) -> serde_json::Value {
		match self {
			Self::Items(p) => serde_json::json!({
				"kind": "columns",
				"available": p.available,
				"selected": p.selected,
			}),
			Self::Fk(p) => serde_json::json!({
				"kind": "foreign-key",
				"table": p.table,
				"column": p.column,
				"tables": p.tables.iter().map(|(t, _)| t).collect::<Vec<_>>(),
			}),
		}
	}
}

#[derive(Clone, Copy)]
enum ItemsAct {
	Highlight(usize, usize),
	Shift(usize),
	Reorder(bool),
	Cancel,
	Apply,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct ItemsProps {
	available: Vec<String>,
	selected:  Vec<String>,
	hi:        Option<(usize, usize)>,
}

struct ItemsPaneState {
	props: ItemsProps,
	dirty: bool,
}

struct ItemsPane;

impl RetainedComponent for ItemsPane {
	type Action = ItemsAct;
	type Props<'a> = ItemsProps;
	type State = ItemsPaneState;

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Div);
		doc.add_class(root, "sq-pop");
		doc.add_class(root, "sq-items");
		doc.set_attr(root, "role", "dialog");
		doc.set_attr(root, "aria-label", tr!("sqlite.dialogs_select_items.choose_columns"));
		doc.append(parent, root);
		(root, ItemsPaneState { props, dirty: true })
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut Self::State, props: Self::Props<'_>) {
		if state.props != props {
			state.props = props;
			state.dirty = true;
		}
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut Self::State) {
		if !state.dirty {
			return;
		}
		state.dirty = false;
		let p = &state.props;
		ui!(patch doc, root =>
			<div class="sq-pop sq-items" role="dialog" aria-label={tr!("sqlite.dialogs_select_items.choose_columns")}>
				<div class="sq-pop-head">{tr!("sqlite.dialogs_select_items.columns")}</div>
				<div class="sq-pick2">
					<div class="col">
						<span class="lbl">{tr!("sqlite.dialogs_select_items.available")}</span>
						<div class="list" tabindex="0" role="listbox"
							aria-label={tr!("sqlite.dialogs_select_items.available_columns")}
							on:keydown={move |doc, ev| list_key_at(doc, root, 0, ev)}>
							if p.available.is_empty() {
								<div class="sq-lt-empty"><div class="sq-lt-empty-b">{tr!("sqlite.dialogs_select_items.all_columns_chosen")}</div></div>
							} else {
								for (i, name) in p.available.iter().enumerate(), key = i {
									<div class="it" class:on={p.hi == Some((0, i))} role="option"
										aria-selected={if p.hi == Some((0, i)) { "true" } else { "false" }}
										on:click={ItemsAct::Highlight(0, i)}
										on:dblclick={move |doc, ev| {
											doc.emit(ev.current, ItemsAct::Highlight(0, i));
											doc.emit(ev.current, ItemsAct::Shift(0));
										}}>
										<span>{name.clone()}</span>
									</div>
								}
							}
						</div>
					</div>
					<div class="mid">
						<button class="icon-btn" title={tr!("sqlite.dialogs_select_items.add", shortcut = stencil_kit::named_chord(&["enter"]))}
							aria-label={tr!("sqlite.dialogs_select_items.add_2")}
							on:click={ItemsAct::Shift(0)}><i:chev-r/></button>
						<button class="icon-btn" title={tr!("sqlite.dialogs_select_items.remove", shortcut = stencil_kit::named_chord(&["enter"]))}
							aria-label={tr!("sqlite.dialogs_select_items.remove_2")}
							on:click={ItemsAct::Shift(1)}><i:back/></button>
					</div>
					<div class="col">
						<span class="lbl">{tr!("sqlite.dialogs_select_items.selected")}</span>
						<div class="list" tabindex="0" role="listbox"
							aria-label={tr!("sqlite.dialogs_select_items.selected_columns")}
							on:keydown={move |doc, ev| list_key_at(doc, root, 1, ev)}>
							if p.selected.is_empty() {
								<div class="sq-lt-empty"><div class="sq-lt-empty-b">{tr!("sqlite.dialogs_select_items.none_yet")}</div></div>
							} else {
								for (i, name) in p.selected.iter().enumerate(), key = i {
									<div class="it" class:on={p.hi == Some((1, i))} role="option"
										aria-selected={if p.hi == Some((1, i)) { "true" } else { "false" }}
										on:click={ItemsAct::Highlight(1, i)}
										on:dblclick={move |doc, ev| {
											doc.emit(ev.current, ItemsAct::Highlight(1, i));
											doc.emit(ev.current, ItemsAct::Shift(1));
										}}>
										<span>{name.clone()}</span>
										<span class="n">{(i + 1).to_string()}</span>
									</div>
								}
							}
						</div>
					</div>
					<div class="side">
						<button class="icon-btn" title={tr!("sqlite.dialogs_select_items.move_up", shortcut = stencil_kit::named_chord(&["alt", "up"]))}
							aria-label={tr!("sqlite.dialogs_select_items.move_up_2")}
							on:click={ItemsAct::Reorder(true)}><i:chev-up/></button>
						<button class="icon-btn" title={tr!("sqlite.dialogs_select_items.move_down", shortcut = stencil_kit::named_chord(&["alt", "down"]))}
							aria-label={tr!("sqlite.dialogs_select_items.move_down_2")}
							on:click={ItemsAct::Reorder(false)}><i:chev/></button>
					</div>
				</div>
				<div class="sq-pop-foot">
					<button class="btn sm ghost" on:click={ItemsAct::Cancel}>{tr!("sqlite.dialogs_select_items.cancel")}</button>
					<button class="btn sm" on:click={ItemsAct::Apply}>{tr!("sqlite.dialogs_select_items.apply")}</button>
				</div>
			</div>
		);
	}
}

/// The column picker's state.
pub(super) struct Items {
	/// `.sq-pop` (`ItemsPane`).
	root:      NodeId,
	/// What opened it.
	anchor:    NodeId,
	/// Columns not chosen, in table order.
	available: Vec<String>,
	/// Chosen columns, in key order.
	selected:  Vec<String>,
	/// Every column, in table order (removed ones go back in place).
	all:       Vec<String>,
	/// The highlighted row: list (0 available, 1 selected) and index.
	hi:        Option<(usize, usize)>,
	/// What the result is for.
	target:    Target,
}

#[derive(Clone)]
enum FkAct {
	Table(String),
	Column(String),
	Clauses(String),
	Clear,
	Cancel,
	Apply,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct FkProps {
	tables:  Vec<(String, Vec<String>)>,
	table:   String,
	column:  String,
	clauses: String,
}

struct FkPaneState {
	props: FkProps,
	dirty: bool,
}

struct FkPane;

impl RetainedComponent for FkPane {
	type Action = FkAct;
	type Props<'a> = FkProps;
	type State = FkPaneState;

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Div);
		doc.add_class(root, "sq-pop");
		doc.add_class(root, "sq-fk");
		doc.set_attr(root, "role", "dialog");
		doc.set_attr(root, "aria-label", tr!("sqlite.dialogs_select_items.foreign_key"));
		doc.append(parent, root);
		(root, FkPaneState { props, dirty: true })
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut Self::State, props: Self::Props<'_>) {
		if state.props != props {
			state.props = props;
			state.dirty = true;
		}
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut Self::State) {
		if !state.dirty {
			return;
		}
		state.dirty = false;
		let p = &state.props;
		let first = p.tables.first().map_or_default(|(t, _)| t.clone());
		let table_options: Vec<SelectOption<String>> = p
			.tables
			.iter()
			.map(|(t, _)| {
				let o = SelectOption::new(t.clone(), t.clone());
				if *t == first {
					o.detail(tr!("sqlite.dialogs_select_items.this_table"))
						.icon(Icon::Grid)
				} else {
					o.icon(Icon::Grid)
				}
			})
			.collect();
		let mut t_select = Select::default()
			.options(table_options)
			.placeholder(tr!("sqlite.dialogs_select_items.none"));
		if !p.table.is_empty() {
			t_select = t_select.value(p.table.clone());
		}
		let c_select = Select::default()
			.options(column_options(&p.tables, &p.table))
			.value(p.column.clone());
		ui!(patch doc, root =>
			<div class="sq-pop sq-fk" role="dialog" aria-label={tr!("sqlite.dialogs_select_items.foreign_key")}>
				<div class="sq-pop-head"><i:link/>{tr!("sqlite.dialogs_select_items.foreign_key")}</div>
				<div class="fm-rows">
					<section class="fm-sec">
						<div class="fm-rows">
							<div class="fm-row">
								<label class="fm-lbl" part="label">{tr!("sqlite.dialogs_select_items.table")}</label>
								<div class="fm-cell">
									<div class="fm-ctl" part="control">
										<Select props={t_select} on:action={move |doc, _, act: &SelectAction| {
											let SelectAction::Change(t) = act;
											doc.emit(root, FkAct::Table(t.clone()));
											true
										}}/>
									</div>
									<p class="fm-note" part="note" hidden/>
								</div>
							</div>
							<div class="fm-row">
								<label class="fm-lbl" part="label">{tr!("sqlite.dialogs_select_items.column")}</label>
								<div class="fm-cell">
									<div class="fm-ctl" part="control">
										<Select props={c_select} on:action={move |doc, _, act: &SelectAction| {
											let SelectAction::Change(c) = act;
											doc.emit(root, FkAct::Column(c.clone()));
											true
										}}/>
									</div>
									<p class="fm-note" part="note" hidden/>
								</div>
							</div>
							<div class="fm-row">
								<label class="fm-lbl" part="label">{tr!("sqlite.dialogs_select_items.clauses")}</label>
								<div class="fm-cell">
									<div class="fm-ctl" part="control">
										<TextField mono claim-submit value={p.clauses.as_str()} placeholder="ON DELETE CASCADE"
											on:action={move |doc, _, act: &FieldAction| {
												match act {
													FieldAction::Input(v) => {
														doc.emit(root, FkAct::Clauses(v.clone()));
													},
													FieldAction::Submit(v) => {
														doc.emit(root, FkAct::Clauses(v.clone()));
														doc.emit(root, FkAct::Apply);
													},
													FieldAction::Escape => {},
												}
												true
											}}/>
									</div>
									<p class="fm-note" part="note" hidden/>
								</div>
							</div>
						</div>
					</section>
				</div>
				<div class="sq-pop-foot">
					<button class="btn sm ghost lead" title={tr!("sqlite.dialogs_select_items.no_foreign_key")}
						on:click={FkAct::Clear}>{tr!("sqlite.dialogs_select_items.clear")}</button>
					<button class="btn sm ghost" on:click={FkAct::Cancel}>{tr!("sqlite.dialogs_select_items.cancel")}</button>
					<button class="btn sm" on:click={FkAct::Apply}>{tr!("sqlite.dialogs_select_items.apply")}</button>
				</div>
			</div>
		);
	}
}

/// The foreign key editor's state.
pub(super) struct Fk {
	/// `.sq-pop` (`FkPane`).
	root:    NodeId,
	/// What opened it.
	anchor:  NodeId,
	/// Tables to reference with their columns (the edited table first).
	tables:  Vec<(String, Vec<String>)>,
	/// The chosen table.
	table:   String,
	/// The chosen column (empty: the referenced table's primary key).
	column:  String,
	/// The clauses text.
	clauses: String,
	/// What the result is for.
	target:  Target,
}

/// Positions popover `root` in `card` under `anchor` (kept inside the
/// card), in the card's px: it follows the font size, so window px over
/// its zoom.
fn place(doc: &mut Document, card: NodeId, anchor: NodeId, root: NodeId) {
	if !doc.contains(root) || !doc.contains(card) || !doc.contains(anchor) {
		return;
	}
	// Tab stays inside the popover.
	doc.set_focus_boundary(root, true);
	let z = doc.zoom_of(root);
	let (c, a) = (doc.rect(card).raw(), doc.rect(anchor).raw());
	let stencil_ui::gfx::Size { w, h } = z.local_size(doc.box_size(root));
	let d = (a.origin() - c.origin()).map(|v| z.local(v));
	let ch = z.local(c.h);
	let left = d.x.clamp(12.0, (z.local(c.w) - w - 12.0).max(12.0));
	let below = d.y + z.local(a.h) + 6.0;
	let top = if below + h > ch - 8.0 {
		(d.y - h - 6.0).max(8.0)
	} else {
		below
	};
	doc.set_style(root, InlineStyle::new().with(P::Left, left).with(P::Top, top));
}

/// The popover's keys: Tab cycles within it; Esc closes it without
/// touching the dialog.
fn popover_key_at(doc: &mut Document, id: u64, ev: &mut Event) {
	if ev.key == Some(Key::Escape) {
		ev.stop();
		ev.prevent();
		crate::view::defer(doc, move |app| {
			super::close_popover(app, id);
			app.render();
		});
	}
}

/// Opens the column picker over `card` under `anchor` for `target`:
/// `all` the table's columns, `selected` the current ones in order.
pub(super) fn open_items(
	app: &mut Tern,
	id: u64,
	card: NodeId,
	anchor: NodeId,
	all: Vec<String>,
	selected: Vec<String>,
	target: Target,
) {
	let available: Vec<String> = all
		.iter()
		.filter(|c| !selected.iter().any(|s| s.eq_ignore_ascii_case(c)))
		.cloned()
		.collect();
	let props =
		ItemsProps { available: available.clone(), selected: selected.clone(), hi: None };
	let root = app.ui.mount_component::<ItemsPane>(card, props);
	app.ui
		.on(root, EventKind::KeyDown, move |doc, ev| popover_key_at(doc, id, ev));
	app.ui.on_action(root, move |doc, act: &ItemsAct| {
		let act = *act;
		crate::view::defer(doc, move |app| match act {
			ItemsAct::Highlight(side, i) => highlight(app, id, side, i),
			ItemsAct::Shift(side) => shift(app, id, side),
			ItemsAct::Reorder(up) => reorder(app, id, up),
			ItemsAct::Cancel => {
				super::close_popover(app, id);
				app.render();
			},
			ItemsAct::Apply => apply_items(app, id),
		});
		true
	});
	let items = Items { root, anchor, available, selected, all, hi: None, target };
	app.ui
		.after_layout(root, move |doc| place(doc, card, anchor, root));
	if let Some(left) = app
		.ui
		.query_all_in(root, ".list")
		.ok()
		.and_then(|v| v.into_iter().next())
	{
		app.ui.focus(left);
	}
	super::set_popover(app, id, Popover::Items(items));
	app.render();
}

/// The column picker of block `id`, mutably.
fn items_mut(app: &mut Tern, id: u64) -> Option<(&mut Document, &mut Items)> {
	let Tern { ui, stage, .. } = app;
	match stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)?
		.dialogs
		.popover
		.as_mut()?
	{
		Popover::Items(p) => Some((ui, p)),
		Popover::Fk(_) => None,
	}
}

/// Redraws both lists.
fn render_items(ui: &mut Document, _id: u64, p: &Items) {
	ui.patch_component::<ItemsPane>(p.root, ItemsProps {
		available: p.available.clone(),
		selected:  p.selected.clone(),
		hi:        p.hi,
	});
}

/// Highlights row `i` of list `side`.
fn highlight(app: &mut Tern, id: u64, side: usize, i: usize) {
	if let Some((ui, p)) = items_mut(app, id) {
		p.hi = Some((side, i));
		render_items(ui, id, p);
	}
	app.render();
}

/// Moves the highlighted item of list `side` to the other list.
fn shift(app: &mut Tern, id: u64, side: usize) {
	if let Some((ui, p)) = items_mut(app, id) {
		let at = match p.hi {
			Some((s, i)) if s == side => Some(i),
			_ => None,
		};
		let from_len = if side == 0 {
			p.available.len()
		} else {
			p.selected.len()
		};
		if let Some(i) = at.filter(|&i| i < from_len) {
			if side == 0 {
				let name = p.available.remove(i);
				p.selected.push(name);
			} else {
				let name = p.selected.remove(i);
				// Back where the table has it.
				let order = |n: &String| p.all.iter().position(|a| a == n).unwrap_or(usize::MAX);
				let at = p
					.available
					.iter()
					.position(|a| order(a) > order(&name))
					.unwrap_or(p.available.len());
				p.available.insert(at, name);
			}
			let left = if side == 0 {
				p.available.len()
			} else {
				p.selected.len()
			};
			p.hi = (left > 0).then(|| (side, i.min(left - 1)));
			render_items(ui, id, p);
		}
	}
	app.render();
}

/// Moves the highlighted selected column up or down.
fn reorder(app: &mut Tern, id: u64, up: bool) {
	if let Some((ui, p)) = items_mut(app, id)
		&& let Some((1, i)) = p.hi
	{
		let to = if up {
			i.checked_sub(1)
		} else {
			Some(i + 1).filter(|&t| t < p.selected.len())
		};
		if let Some(to) = to {
			p.selected.swap(i, to);
			p.hi = Some((1, to));
			render_items(ui, id, p);
		}
	}
	app.render();
}

/// Keys in list `side`: ↑↓ highlight, ⏎/Space move across, ⌥↑/⌥↓
/// reorder.
fn list_key_at(doc: &mut Document, root: NodeId, side: usize, ev: &mut Event) {
	let Some(key) = ev.key else {
		return;
	};
	let alt = ev.mods.alt;
	let Some((len, at)) = doc.component_state::<ItemsPane>(root).map(|s| {
		let len = if side == 0 {
			s.props.available.len()
		} else {
			s.props.selected.len()
		};
		let at = match s.props.hi {
			Some((s_side, i)) if s_side == side => Some(i),
			_ => None,
		};
		(len, at)
	}) else {
		return;
	};
	let act = match key {
		Key::Up if alt && side == 1 => ItemsAct::Reorder(true),
		Key::Down if alt && side == 1 => ItemsAct::Reorder(false),
		Key::Up if len > 0 => ItemsAct::Highlight(side, at.map_or_default(|i| i.saturating_sub(1))),
		Key::Down if len > 0 => {
			ItemsAct::Highlight(side, at.map_or_default(|i| (i + 1).min(len - 1)))
		},
		Key::Enter | Key::Space => ItemsAct::Shift(side),
		_ => return,
	};
	ev.stop();
	ev.prevent();
	doc.emit(root, act);
}

/// Apply: hands the selected columns to Edit Table.
fn apply_items(app: &mut Tern, id: u64) {
	let picked = items_mut(app, id).map(|(_, p)| (p.target, p.selected.clone()));
	super::close_popover(app, id);
	if let Some((target, columns)) = picked {
		super::edit_table::picked(app, id, target, Picked::Columns(columns));
	}
	app.render();
}

/// Opens the foreign key editor over `card` under `anchor` for `target`:
/// `tables` to choose from (the edited table first) and the key's current
/// table, column and clauses.
pub(super) fn open_fk(
	app: &mut Tern,
	id: u64,
	card: NodeId,
	anchor: NodeId,
	tables: Vec<(String, Vec<String>)>,
	current: (String, String, String),
	target: Target,
) {
	let (table, column, clauses) = current;
	let ui = &mut app.ui;
	let root = ui.mount_component::<FkPane>(card, FkProps {
		tables:  tables.clone(),
		table:   table.clone(),
		column:  column.clone(),
		clauses: clauses.clone(),
	});
	ui.on(root, EventKind::KeyDown, move |doc, ev| popover_key_at(doc, id, ev));
	ui.on_action(root, move |doc, act: &FkAct| {
		let act = act.clone();
		crate::view::defer(doc, move |app| match act {
			FkAct::Table(t) => fk_table(app, id, &t),
			FkAct::Column(c) => {
				if let Some(Popover::Fk(p)) = app
					.stage
					.registered_mut::<crate::view::sqlite::SqliteView>(id)
					.and_then(|v| v.dialogs.popover.as_mut())
				{
					p.column = c;
				}
			},
			FkAct::Clauses(c) => {
				if let Some(Popover::Fk(p)) = app
					.stage
					.registered_mut::<crate::view::sqlite::SqliteView>(id)
					.and_then(|v| v.dialogs.popover.as_mut())
				{
					p.clauses = c;
				}
			},
			FkAct::Clear => apply_fk(app, id, true),
			FkAct::Cancel => {
				super::close_popover(app, id);
				app.render();
			},
			FkAct::Apply => apply_fk(app, id, false),
		});
		true
	});
	ui.after_layout(root, move |doc| place(doc, card, anchor, root));
	if let Some(&first) = ui.tab_stops(root).first() {
		stencil_kit::focus::focus(ui, first);
	}
	let fk = Fk { root, anchor, tables, table, column, clauses, target };
	super::set_popover(app, id, Popover::Fk(fk));
	app.render();
}

/// Column choices of `table` among `tables`: the primary key (no column),
/// then its columns.
fn column_options(tables: &[(String, Vec<String>)], table: &str) -> Vec<SelectOption<String>> {
	let mut out = vec![
		SelectOption::new(String::new(), tr!("sqlite.dialogs_select_items.primary_key"))
			.detail("default"),
	];
	if let Some((_, columns)) = tables.iter().find(|(t, _)| t == table) {
		out.extend(
			columns
				.iter()
				.map(|c| SelectOption::new(c.clone(), c.clone())),
		);
	}
	out
}

/// The editor's table changed: its columns become the choices.
fn fk_table(app: &mut Tern, id: u64, table: &str) {
	let Tern { ui, stage, .. } = app;
	let Some(Popover::Fk(p)) = stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.dialogs.popover.as_mut())
	else {
		return;
	};
	table.clone_into(&mut p.table);
	p.column.clear();
	p.clauses = ui
		.query_all_in(p.root, "input")
		.ok()
		.and_then(|v| v.into_iter().next())
		.map_or_else(|| p.clauses.clone(), |n| ui.input_value(n).to_owned());
	ui.patch_component::<FkPane>(p.root, FkProps {
		tables:  p.tables.clone(),
		table:   p.table.clone(),
		column:  p.column.clone(),
		clauses: p.clauses.clone(),
	});
	app.render();
}

/// Apply (or Clear): hands the key to Edit Table.
fn apply_fk(app: &mut Tern, id: u64, clear: bool) {
	let picked = {
		let Tern { ui, stage, .. } = &*app;
		match stage
			.registered::<crate::view::sqlite::SqliteView>(id)
			.and_then(|v| v.dialogs.popover.as_ref())
		{
			Some(Popover::Fk(p)) => {
				let raw = ui
					.query_all_in(p.root, "input")
					.ok()
					.and_then(|v| v.into_iter().next())
					.map_or_else(|| p.clauses.clone(), |n| ui.input_value(n).to_owned());
				let clauses = raw.split_whitespace().collect::<Vec<_>>().join(" ");
				let key = (!clear && !p.table.is_empty())
					.then(|| (p.table.clone(), p.column.clone(), clauses));
				Some((p.target, key))
			},
			_ => None,
		}
	};
	super::close_popover(app, id);
	if let Some((target, key)) = picked {
		super::edit_table::picked(app, id, target, Picked::Fk(key));
	}
	app.render();
}

/// What a world command can do to the open popover: Apply with these
/// columns (picker) or this key (editor).
#[cfg(native)]
pub(super) fn apply_columns(app: &mut Tern, id: u64, columns: Vec<String>) -> bool {
	let Some((_, p)) = items_mut(app, id) else {
		return false;
	};
	p.selected = columns;
	apply_items(app, id);
	true
}
