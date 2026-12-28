//! Browse Data filters (DB4S `FilterLineEdit`, `FilterTableHeader`, the
//! global filter field).
//!
//! Every grid column gets a filter field in the grid's extra header row.
//! Typing applies after the `filter_delay_ms` setting (⏎ or leaving the
//! field at once), Tab/⇧Tab move between the fields (Tab past the last
//! one gives the grid focus), and the text follows the filter grammar of
//! `stencil_db::sqlite::filter` with the escape-character setting. A field's
//! context menu sets presets and operator helpers (the `?` placeholder
//! comes selected), shows the grammar, and turns the filter into a
//! conditional format. The global filter matches each space-separated term
//! in any column. Filters live in the table's project settings (`filters`
//! by column name, `global_filters`), so they come back with the table.

use stencil_db::sqlite::{
	Value,
	filter::{self, CellFilter},
};
use stencil_i18n::tr;
use stencil_kit::{FieldAction, FieldHandle, MenuItem, SearchField, TextField};
use stencil_ui::{
	Document, EventKind, Key, NodeId, PointerButton, TimerId, css::Property as P, ui,
};

use super::super::SqliteView;
use crate::view::{Tern, keymap::sqlite::browse::Key as Chord, menus};

/// One column's filter field.
struct Field {
	/// Grid column.
	col:    usize,
	/// The grid's extra-row slot it lives in.
	slot:   NodeId,
	/// The field.
	handle: FieldHandle,
}

/// The filter fields of the shown tab and the global filter.
pub struct Filters {
	/// The column fields.
	fields:       Vec<Field>,
	/// The global filter field (column tools).
	global:       FieldHandle,
	/// The shared hint for columns without a filter error.
	column_title: String,
	/// Pending delayed applies, by grid column (`usize::MAX`: global).
	timers:       Vec<(usize, TimerId)>,
	/// The grammar popover.
	help:         Option<NodeId>,
}

/// The global filter's timer key.
const GLOBAL: usize = usize::MAX;

#[derive(Clone)]
enum FilterAct {
	Apply { col: usize, text: String },
	CloseHelp,
}

impl Filters {
	/// Mounts the global filter field into `tools` for block `id`.
	pub fn mount(ui: &mut Document, tools: NodeId, id: u64) -> Self {
		let global = SearchField::<()>::default()
			.claim_empty_escape(true)
			.claim_submit(true)
			.sm(true)
			.placeholder(tr!("sqlite.browse_filters.filter_in_any_column"))
			.label(tr!("sqlite.browse_filters.filter_in_any_column"))
			.render(ui, tools);
		ui.add_class(global.root, "sq-gfilter");
		ui.set_attr(global.input, "spellcheck", "false");
		let input = global.input;
		ui.on_action::<FieldAction>(global.root, move |doc, act| {
			match act {
				FieldAction::Input(text) => {
					let text = text.clone();
					crate::view::defer(doc, move |app| delay(app, id, GLOBAL, &text));
				},
				FieldAction::Submit(text) => {
					let text = text.clone();
					crate::view::defer(doc, move |app| set_global(app, id, &text));
				},
				FieldAction::Escape => {
					crate::view::defer(doc, move |app| super::focus_grid(app, id));
				},
			}
			true
		});
		ui.on(input, EventKind::Focus, move |doc, _| {
			crate::view::defer(doc, move |app| guard_focus(app, id, input));
		});
		ui.on_action(global.root, move |doc, act: &FilterAct| {
			let act = act.clone();
			crate::view::defer(doc, move |app| match act {
				FilterAct::Apply { col, text } => {
					if col == GLOBAL {
						set_global(app, id, &text);
					} else {
						set_filter(app, id, col, &text);
					}
				},
				FilterAct::CloseHelp => close_help(app, id),
			});
			true
		});
		Self {
			fields: Vec::new(),
			global,
			column_title: String::new(),
			timers: Vec::new(),
			help: None,
		}
	}

	pub(in crate::view::sqlite) fn set_keys(
		&mut self,
		ui: &mut Document,
		global: String,
		mut column: String,
	) {
		self.global.set_keys(ui, global);
		if !column.is_empty() {
			column.insert_str(0, "  ");
		}
		self.column_title = tr!(
			"sqlite.browse_filters.filter_right_click_for_expressions",
			shortcut = stencil_i18n::Arg::display(&column)
		);
	}

	/// The field of grid column `col`.
	fn field(&self, col: usize) -> Option<&Field> {
		self.fields.iter().find(|f| f.col == col)
	}

	/// The filter fields' inputs in column order.
	fn inputs(&self) -> Vec<(usize, NodeId)> {
		let mut v: Vec<(usize, NodeId)> = self
			.fields
			.iter()
			.map(|f| (f.col, f.handle.input))
			.collect();
		v.sort_unstable();
		v
	}
}

/// Fills the grid's extra row of block `id`'s current tab with filter fields.
///
/// The fields show the table's filters (DB4S `generateFilters`): one per
/// data column, and one for the rowid column while it shows; the global
/// field shows the global terms. An unchanged model preserves the draft.
pub fn sync(
	ui: &mut Document,
	view: &mut SqliteView,
	id: u64,
	filters: &std::collections::BTreeMap<String, String>,
	global: &[String],
) {
	let Some((uid, names, slots)) = super::tab(view).and_then(|tab| {
		let grid = tab.grid.get(ui)?;
		let (_, cols) = grid.shape();
		let rowid_name = match tab.query.rowid.as_slice() {
			[one] if !grid.is_hidden(0) => Some(one.clone()),
			_ => None,
		};
		let names: Vec<Option<String>> = (0..cols)
			.map(|c| {
				if c == 0 {
					rowid_name.clone()
				} else {
					tab.query.columns.get(c - 1).cloned()
				}
			})
			.collect();
		let slots: Vec<Option<NodeId>> = (0..cols).map(|c| grid.extra_slot(c)).collect();
		Some((u64::from(tab.uid), names, slots))
	}) else {
		return;
	};
	let cols = names.len();
	let state = &mut view.browse.columns.filters;
	state
		.fields
		.retain(|f| f.col < cols && slots[f.col] == Some(f.slot) && names[f.col].is_some());
	for (col, (name, slot)) in names.iter().zip(&slots).enumerate() {
		let (Some(name), Some(slot)) = (name, slot) else {
			if let Some(slot) = slot {
				for child in ui.children(*slot).to_vec() {
					ui.remove(child);
				}
			}
			continue;
		};
		if state.field(col).is_none() {
			for child in ui.children(*slot).to_vec() {
				ui.remove(child);
			}
			let handle = mount_field(ui, *slot, id, col, name);
			state.fields.push(Field { col, slot: *slot, handle });
		}
		let Some(field) = state.field(col) else {
			continue;
		};
		let text = filters.get(name).map_or_default(String::as_str);
		field.handle.sync_value(ui, name, text);
		mark(ui, field.handle, text, &state.column_title);
	}
	state.global.sync_value(ui, uid, &global.join(" "));
}

/// Marks a field whose `/regex/` does not compile (it would fail the
/// query) invalid, titled with why, and one holding a filter `has-text`
/// (it keeps its box at rest, sqlite-columns.css).
fn mark(ui: &mut Document, field: FieldHandle, text: &str, title: &str) {
	let error = invalid(text);
	field.set_invalid(ui, error.is_some());
	ui.toggle_class(field.root, "has-text", !text.is_empty());
	match error {
		Some(e) => ui.set_attr(
			field.input,
			"title",
			tr!(
				"sqlite.browse_filters.invalid_regular_expression_e",
				e = stencil_i18n::Arg::display(&(e))
			),
		),
		None => ui.patch_attr(field.input, "title", title),
	}
}

/// Why filter `text` cannot run (`None`: it can): a `/regex/` the
/// connection's `REGEXP` would reject.
pub fn invalid(text: &str) -> Option<String> {
	let pattern = text.strip_circumfix('/', '/').filter(|p| !p.is_empty())?;
	pattern_error(pattern)
}

/// Why `pattern` does not compile in the dialect `REGEXP` runs.
#[cfg(native)]
fn pattern_error(pattern: &str) -> Option<String> {
	stencil_db::sqlite::regex::Regex::new(pattern)
		.err()
		.map(|e| {
			e.to_string()
				.lines()
				.last()
				.unwrap_or_default()
				.trim()
				.to_owned()
		})
}

/// A browser tab has no regex engine of its own: the query reports a bad
/// pattern.
#[cfg(wasm)]
const fn pattern_error(_pattern: &str) -> Option<String> {
	None
}

/// Mounts the filter field of grid column `col` (`name`) into `slot`.
fn mount_field(ui: &mut Document, slot: NodeId, id: u64, col: usize, name: &str) -> FieldHandle {
	let field = TextField::<()>::default()
		.claim_submit(true)
		.sm(true)
		.placeholder(tr!("sqlite.browse_filters.filter"))
		.label(tr!("sqlite.browse_filters.filter_name", name = stencil_i18n::Arg::display(&(name))));
	let handle = stencil_kit::grid::table::filter_field_with(ui, slot, field);
	ui.add_class(handle.root, "sq-filter");
	ui.set_attr(handle.input, "spellcheck", "false");
	ui.on_action::<FieldAction>(handle.root, move |doc, act| {
		match act {
			FieldAction::Input(text) => {
				let text = text.clone();
				crate::view::defer(doc, move |app| delay(app, id, col, &text));
			},
			FieldAction::Submit(text) => {
				let text = text.clone();
				crate::view::defer(doc, move |app| set_filter(app, id, col, &text));
			},
			FieldAction::Escape => {},
		}
		true
	});
	let input = handle.input;
	ui.on(input, EventKind::KeyDown, move |doc, ev| {
		if ev.key == Some(Key::Tab) && !ev.mods.primary && !ev.mods.secondary && !ev.mods.alt {
			ev.prevent();
			ev.stop();
			let text = doc.input_value(input).to_owned();
			let shift = ev.mods.shift;
			crate::view::defer(doc, move |app| {
				set_filter(app, id, col, &text);
				cycle(app, id, col, shift);
			});
		}
	});
	ui.on(input, EventKind::Blur, move |doc, _| {
		let text = doc.input_value(input).to_owned();
		crate::view::defer(doc, move |app| set_filter(app, id, col, &text));
	});
	ui.on(input, EventKind::Focus, move |doc, _| {
		crate::view::defer(doc, move |app| guard_focus(app, id, input));
	});
	ui.on(input, EventKind::PointerDown, move |doc, ev| {
		let secondary =
			ev.button == PointerButton::Secondary || (cfg!(target_os = "macos") && ev.mods.secondary);
		if secondary {
			ev.prevent();
			ev.stop();
			let (x, y) = (ev.x, ev.y);
			crate::view::defer(doc, move |app| menu(app, id, Some(col), x, y));
		}
	});
	ui.on(handle.root, EventKind::PointerDown, |_, ev| ev.stop());
	handle
}

/// A filter field (`input`) takes focus: an unapplied Edit Cell edit is
/// resolved first (DB4S `TableBrowser` asks on filter focus). While the
/// question is open the field keeps focus; Cancel leaves the edit pending.
fn guard_focus(app: &mut Tern, id: u64, input: NodeId) {
	super::super::cell::resolve_then(app, id, move |app: &mut Tern| {
		if app.ui.focused() != Some(input) {
			app.ui.focus(input);
		}
	});
}

/// Tab (or ⇧Tab) out of column `col`'s filter: the next (previous) one,
/// past the last the grid (DB4S `FilterLineEdit::keyPressEvent`).
fn cycle(app: &mut Tern, id: u64, col: usize, back: bool) {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return;
	};
	let inputs = view.browse.columns.filters.inputs();
	let at = inputs.iter().position(|(c, _)| *c == col);
	let next = match (at, back) {
		(Some(i), false) => inputs.get(i + 1),
		(Some(i), true) => i.checked_sub(1).and_then(|i| inputs.get(i)),
		(None, _) => None,
	};
	match next {
		Some((_, input)) => {
			let input = *input;
			app.ui.focus(input);
			app.ui.select_input(input);
		},
		None => super::focus_grid(app, id),
	}
}

/// Restarts the delay before column `col`'s (or the global) filter
/// applies `text`.
fn delay(app: &mut Tern, id: u64, col: usize, text: &str) {
	let ms = f64::from(app.session.settings.sqlite.filter_delay_ms);
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	else {
		return;
	};
	let owner = view.browse.columns.filters.global.root;
	let timers = &mut view.browse.columns.filters.timers;
	if let Some(at) = timers.iter().position(|(c, _)| *c == col) {
		let (_, timer) = timers.remove(at);
		app.ui.cancel_timer_for(owner, timer);
	}
	let text = text.to_owned();
	let timer = app.ui.after_for(owner, ms, move |doc| {
		doc.emit(owner, FilterAct::Apply { col, text });
	});
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	{
		view.browse.columns.filters.timers.push((col, timer));
	}
}

/// Drops the pending delay of `col`.
fn settle(app: &mut Tern, id: u64, col: usize) {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	else {
		return;
	};
	let owner = view.browse.columns.filters.global.root;
	let timers = &mut view.browse.columns.filters.timers;
	if let Some(at) = timers.iter().position(|(c, _)| *c == col) {
		let (_, timer) = timers.remove(at);
		app.ui.cancel_timer_for(owner, timer);
	}
}

/// The column name of grid column `col` in block `id`'s current tab (the
/// rowid's for column 0).
pub fn column_name(app: &Tern, id: u64, col: usize) -> Option<String> {
	let tab = super::tab(
		app.stage
			.registered::<crate::view::sqlite::SqliteView>(id)?,
	)?;
	if col == 0 {
		match tab.query.rowid.as_slice() {
			[one] => Some(one.clone()),
			_ => None,
		}
	} else {
		tab.query.columns.get(col - 1).cloned()
	}
}

/// Sets grid column `col`'s filter text in block `id` (DB4S `updateFilter`).
///
/// Stored in the table's settings (removed when empty),
/// the rows fetched again when it changed. An unapplied Edit Cell edit is
/// resolved first, so the filter sees the values it would write.
pub fn set_filter(app: &mut Tern, id: u64, col: usize, text: &str) {
	settle(app, id, col);
	if filter_change(app, id, col, text).is_none() {
		return;
	}
	let text = text.to_owned();
	super::super::cell::resolve_then(app, id, move |app: &mut Tern| {
		apply_filter(app, id, col, &text);
	});
}

/// The table and column name whose filter `text` would change (`None`:
/// no current tab, or the filter already reads `text`).
fn filter_change(
	app: &Tern,
	id: u64,
	col: usize,
	text: &str,
) -> Option<(stencil_db::sqlite::ObjectId, String)> {
	let name = column_name(app, id, col)?;
	let table = super::tab(
		app.stage
			.registered::<crate::view::sqlite::SqliteView>(id)?,
	)?
	.table
	.clone();
	let current = super::super::block_of(&app.session, id)
		.and_then(|b| b.project.settings(&table))
		.and_then(|s| s.filters.get(&name).cloned())
		.unwrap_or_default();
	(current != text).then_some((table, name))
}

/// [`set_filter`] once edits are resolved.
fn apply_filter(app: &mut Tern, id: u64, col: usize, text: &str) {
	use stencil_kit::grid::table::TableSource as _;

	let Some((_, name)) = filter_change(app, id, col, text) else {
		return;
	};
	let mut source = super::BrowseSource { app, id };
	let mut query = source.query();
	if text.is_empty() {
		query.filters.remove(&name);
	} else {
		query.filters.insert(name, text.to_owned());
	}
	source.submit(query);
}

/// Sets block `id`'s global filter from the field's `text`: its
/// space-separated terms (DB4S `updateGlobalFilter`), once an unapplied
/// Edit Cell edit is resolved.
pub fn set_global(app: &mut Tern, id: u64, text: &str) {
	settle(app, id, GLOBAL);
	if global_change(app, id, text).is_none() {
		return;
	}
	let text = text.to_owned();
	super::super::cell::resolve_then(app, id, move |app: &mut Tern| {
		apply_global(app, id, &text);
	});
}

/// The table and the global filter terms `text` would set (`None`: no
/// current tab, or the terms are already set).
fn global_change(
	app: &Tern,
	id: u64,
	text: &str,
) -> Option<(stencil_db::sqlite::ObjectId, Vec<String>)> {
	let table = super::tab(
		app.stage
			.registered::<crate::view::sqlite::SqliteView>(id)?,
	)?
	.table
	.clone();
	let terms = filter::global_terms(text);
	let current = super::super::block_of(&app.session, id)
		.and_then(|b| b.project.settings(&table))
		.map_or_default(|s| s.global_filters.clone());
	(current != terms).then_some((table, terms))
}

/// [`set_global`] once edits are resolved.
fn apply_global(app: &mut Tern, id: u64, text: &str) {
	use stencil_kit::grid::table::TableSource as _;

	let Some((_, terms)) = global_change(app, id, text) else {
		return;
	};
	let mut source = super::BrowseSource { app, id };
	let mut query = source.query();
	query.global_filters = terms;
	source.submit(query);
}

/// Clear Filters: every column filter and the global filter of the
/// current table.
pub fn clear(app: &mut Tern, id: u64) {
	let Some(table) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(super::tab)
		.map(|t| t.table.clone())
	else {
		return;
	};
	app.session.update_sqlite_project(id, |p| {
		let s = p.settings_mut(&table);
		s.filters.clear();
		s.global_filters.clear();
	});
	super::requery(app, id);
	stencil_kit::toast_level(
		&mut app.ui,
		stencil_kit::ToastLevel::Success,
		&tr!("sqlite.browse_filters.cleared_filters"),
		&table.name,
	);
}

/// Whether the current table has a filter to clear.
pub fn any(app: &Tern, view: &SqliteView) -> bool {
	super::tab(view)
		.and_then(|t| {
			super::super::block_of(&app.session, view.id)?
				.project
				.settings(&t.table)
		})
		.is_some_and(|s| !s.filters.is_empty() || !s.global_filters.is_empty())
}

/// The cell menu's "Use as filter" (DB4S `useAsFilter`).
///
/// Grid column `column`'s filter becomes `filter` of `value`, applied now; the
/// field takes focus with the caret at the end (a range waits for its upper
/// bound there).
pub fn use_as_filter(app: &mut Tern, id: u64, column: usize, filter: CellFilter, value: &Value) {
	let esc = super::escape(&app.session.settings.sqlite);
	let text = match value {
		Value::Null => filter.text(None, esc),
		v => filter.text(Some(&v.text()), esc),
	};
	set_filter(app, id, column, &text);
	if let Some(input) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| {
			v.browse
				.columns
				.filters
				.field(column)
				.map(|f| f.handle.input)
		}) {
		app.ui.set_input_value(input, &text);
		if filter == CellFilter::Range {
			app.ui.focus(input);
			let n = text.chars().count();
			app.ui.select_input_range(input, n, n);
		}
	}
}

/// Focuses grid column `col`'s filter field (⌃⇧F on the current column).
pub fn focus(app: &mut Tern, id: u64, col: usize) -> bool {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return false;
	};
	let filters = &view.browse.columns.filters;
	let input = filters
		.field(col)
		.or_else(|| filters.fields.iter().min_by_key(|f| f.col))
		.map(|f| f.handle.input);
	let Some(input) = input else { return false };
	app.ui.focus(input);
	app.ui.select_input(input);
	true
}

/// Focuses the global filter field.
pub fn focus_global(app: &mut Tern, id: u64) {
	let Some(input) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.map(|v| v.browse.columns.filters.global.input)
	else {
		return;
	};
	app.ui.focus(input);
	app.ui.select_input(input);
}

/// Writes `text` into grid column `col`'s field; with a `?` placeholder
/// in `selection`, selects it so typing replaces it (DB4S
/// `setFilterHelper`). Applies like typing does.
fn put(app: &mut Tern, id: u64, col: usize, template: &filter::Template) {
	let Some(input) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.browse.columns.filters.field(col).map(|f| f.handle.input))
	else {
		return;
	};
	let text = template.text();
	app.ui.set_input_value(input, &text);
	app.ui.focus(input);
	match template.selection() {
		Some(r) => {
			app.ui.select_input_range(input, r.start, r.end);
			delay(app, id, col, &text);
		},
		None => set_filter(app, id, col, &text),
	}
}

/// The filter field menu of grid column `col` (`None`: the global field,
/// only What's this?) at viewport (`x`, `y`) (DB4S
/// `FilterLineEdit::showContextMenu`): the Set filter expression submenu,
/// then the column's conditional formats (Clear all while it has some).
pub fn menu(app: &mut Tern, id: u64, col: Option<usize>, x: f32, y: f32) {
	let text = col
		.and_then(|c| {
			app.stage
				.registered::<crate::view::sqlite::SqliteView>(id)?
				.browse
				.columns
				.filters
				.field(c)
				.map(|f| f.handle)
		})
		.map_or_default(|h| h.value(&app.ui));
	let help_item = MenuItem::new(tr!("sqlite.browse_filters.what_s_this"))
		.on_click(move |doc: &mut Document| crate::view::defer(doc, move |app| help(app, id, x, y)));
	let Some(col) = col else {
		menus::open_at(app, x, y, vec![help_item]);
		return;
	};
	let mut expr = vec![help_item, MenuItem::separator()];
	for t in filter::PRESETS.iter().chain(&filter::HELPERS) {
		if t == &filter::HELPERS[0] {
			expr.push(MenuItem::separator());
		}
		let t = *t;
		expr.push(MenuItem::new(t.label()).on_click(move |doc: &mut Document| {
			crate::view::defer(doc, move |app| put(app, id, col, &t));
		}));
	}
	let mut items = vec![
		MenuItem::submenu(tr!("sqlite.browse_filters.set_filter_expression"), expr),
		MenuItem::separator(),
	];
	if !text.is_empty() {
		items.push(MenuItem::new(tr!("sqlite.browse_filters.use_for_conditional_format")).on_click(
			move |doc: &mut Document| {
				let t = text.clone();
				crate::view::defer(doc, move |app| {
					super::condformats::add_from_filter(app, id, col, &t);
				});
			},
		));
	}
	items.push(
		MenuItem::new(tr!("sqlite.browse_filters.edit_conditional_formats"))
			.sub(super::columns::caps(Chord::EditCondFormats))
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| super::condformats::open(app, id, col));
			}),
	);
	if super::columns::has_cond_formats(app, id, col) {
		items.push(
			MenuItem::new(tr!("sqlite.browse_filters.clear_all_conditional_formats")).on_click(
				move |doc: &mut Document| {
					crate::view::defer(doc, move |app| {
						super::condformats::clear_column(app, id, col);
					});
				},
			),
		);
	}
	menus::open_at(app, x, y, items);
}

/// Shows the filter grammar (DB4S's What's This) in a popover at
/// viewport (`x`, `y`); Esc, a click or leaving it closes it.
pub fn help(app: &mut Tern, id: u64, x: f32, y: f32) {
	close_help(app, id);
	let Some((root, owner)) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.map(|v| (v.root, v.browse.columns.filters.global.root))
	else {
		return;
	};
	let r = app.ui.rect(root).raw();
	let grammar = filter::help();
	let mut lines = grammar.lines();
	let lead = lines.next().unwrap_or_default().to_owned();
	enum HelpRow {
		Op(String, String),
		Note(String),
	}
	let items: Vec<HelpRow> = lines
		.filter_map(|line| {
			let line = line.trim();
			if line.is_empty() {
				return None;
			}
			Some(match line.split_once('\t') {
				Some((op, what)) => HelpRow::Op(op.to_owned(), what.trim().to_owned()),
				None => HelpRow::Note(line.to_owned()),
			})
		})
		.collect();
	let ui = &mut app.ui;
	let pop_root = ui!(retain ui, root =>
		<div class="sq-help" role="dialog" aria-label={tr!("sqlite.browse_filters.filter_expressions")} tabindex="-1"
			on:keydown={move |doc, ev| {
				if ev.key == Some(Key::Escape) {
					ev.prevent();
					ev.stop();
					doc.emit(owner, FilterAct::CloseHelp);
				}
			}}
			on:pointerdown={move |doc, ev| {
				ev.stop();
				doc.emit(owner, FilterAct::CloseHelp);
			}}
			on:blur={move |doc, _| doc.emit(owner, FilterAct::CloseHelp)}>
			<div class="sq-help-t">{tr!("sqlite.browse_filters.filter_expressions")}</div>
			<p class="sq-help-s">{lead}</p>
			<div class="sq-help-rows">
				for (i, item) in items.iter().enumerate(), key = i {
					<div class:sq-help-row={matches!(item, HelpRow::Op(..))}
						class:sq-help-s={matches!(item, HelpRow::Note(_))}>
						match item {
							HelpRow::Op(op, what) => { <code>{op}</code><span>{what}</span> },
							HelpRow::Note(line) => { {line} },
						}
					</div>
				}
			</div>
		</div>
	);
	// In the popover's px: it follows the font size, so window px over its
	// zoom.
	let z = ui.zoom_of(pop_root);
	let left = z.local(x - r.x).clamp(8.0, (z.local(r.w) - 340.0).max(8.0));
	let top = (z.local(y - r.y) + 8.0).clamp(8.0, (z.local(r.h) - 300.0).max(8.0));
	ui.style(pop_root).set(P::Left, left).set(P::Top, top);
	ui.focus(pop_root);
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	{
		view.browse.columns.filters.help = Some(pop_root);
	}
}

/// Closes the grammar popover.
fn close_help(app: &mut Tern, id: u64) {
	let Some(node) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.browse.columns.filters.help.take())
	else {
		return;
	};
	app.ui.remove(node);
}

#[cfg(test)]
mod tests {
	use super::invalid;

	#[test]
	fn only_regex_filters_that_do_not_compile_are_invalid() {
		assert!(invalid("/(/").is_some());
		assert!(invalid("/^a+$/").is_none());
		assert!(invalid(">5").is_none());
		assert!(invalid("//").is_none(), "two slashes are a LIKE filter");
	}
}
