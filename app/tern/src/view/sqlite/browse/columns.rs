//! Browse Data column tools (DB4S `TableBrowser` header menu, sorting,
//! column search, Save Table As, encodings, view unlocking).
//!
//! Everything here edits the shown table's project settings
//! (`BrowseSettings`) and asks the grid to fetch again
//! ([`super::requery`]); the grid applies the column layout through
//! [`configure`] and draws sort marks with [`header_sort`]:
//!
//! - header click sorts by that column alone (again: flips), ⌘-click adds it to
//!   (or flips it in) a multi-column sort; Clear Sorting.
//! - the header menu: Select column, Copy name; Freeze columns up to here, Hide
//!   column(s), Show all columns (while some are hidden), Show rowid column
//!   (tables with a rowid); Edit display format…, Conditional formats…, Unlock
//!   view editing (views: a pseudo primary key); the Encoding submenu (this
//!   table… / all tables…).
//! - resizing stores widths; a table first shown fits its columns.
//! - the column tools: Clear Filters, Clear Sorting, Save table as ▾ (CSV,
//!   JSON, view), the format toolbar toggle, Find column, and the global
//!   filter.
//! - Find column: a bar matching column names (case option), ⏎ / ⇧⏎ or the
//!   arrows step with wrap-around, the match is selected and scrolled to.

use std::{convert::Infallible, fmt, str::FromStr};

use stencil_db::sqlite::{
	conn::Source,
	ident::{self, ObjectId},
	ops::{Op, Points, Reply, Ticket},
	project::BrowseSettings,
	query::{self, Additive, Direction, Query},
};
#[cfg(native)]
use stencil_harness::{CommandError, Settle};
use stencil_i18n::tr;
use stencil_kit::{
	CheckAction, Checkbox, CheckboxHandle, Combo, Dialog, DialogHandle, DialogSize, FieldAction,
	FieldHandle, MenuChild, MenuItem, SearchField, SelectMode, TextField, form,
	grid::{Grid, Pos, Sort},
};
#[cfg(native)]
use stencil_math::Vec2;
use stencil_ui::{Document, EventKind, Key, Modifiers, NodeId, Signal, Tag, ui};
use stencil_window::grammar::{Arg, Grammar, OnOff};
use tern_icons::Icon;

use super::{
	super::{SqliteView, dialogs},
	condformats, display, filters, formats,
};
use crate::{
	session::sqlite::SqliteBlock,
	settings::sqlite::SqliteSettings,
	view::{
		Tern,
		keymap::{self, sqlite::browse::Key as Chord},
		menus,
	},
};

/// An op in flight and what its reply goes to.
type Job = (Ticket, Box<dyn FnOnce(&mut Tern, Reply)>);

#[derive(Clone)]
enum ColToolsAct {
	Chord(Chord),
	SaveMenu(NodeId),
}

#[derive(Clone)]
enum FinderAct {
	Step(bool),
	Close,
}

/// The column tools' state in the Browse area.
pub struct ColumnsView {
	/// The column tools' retained root.
	root:        NodeId,
	/// The filter fields and the global filter.
	pub filters: filters::Filters,
	/// The format toolbar.
	pub toolbar: formats::Toolbar,
	/// The Find column bar.
	finder:      Finder,
	/// The conditional formats manager, while open.
	pub condfmt: Option<condformats::Editor>,
	/// The display format dialog, while open.
	pub display: Option<display::Editor>,
	/// The small prompts (view name, encoding, pseudo primary key).
	prompt:      Option<Prompt>,
	/// Worker jobs in flight.
	jobs:        Vec<Job>,
}

/// An open prompt dialog.
struct Prompt {
	/// The dialog.
	dialog: DialogHandle,
	/// Its text field (name, encoding).
	field:  Option<FieldHandle>,
	/// Its checkboxes (pseudo primary key columns) with their names.
	checks: Vec<(String, CheckboxHandle)>,
}

/// The Find column bar.
struct Finder {
	/// `.sq-findcol`.
	root:  NodeId,
	/// The name field.
	field: FieldHandle,
	/// Case sensitive.
	case:  CheckboxHandle,
	/// The match counter.
	count: Signal<String>,
	/// Shown.
	open:  bool,
	/// The last match (grid column).
	last:  Option<usize>,
}

/// Patches the tools around the global filter's persistent input slot.
fn patch_tools(
	ui: &mut Document,
	root: NodeId,
	filtered: bool,
	sorted: bool,
	format: bool,
	find: bool,
) -> NodeId {
	let mut global = NodeId::default();
	ui!(patch ui, root =>
		<span class="sq-coltools sq-hbs">
			<button class="icon-btn sq-hb" disabled={(!filtered).then_some("")}
				aria-label={Chord::ClearFilters.label()} title={chord_title(Chord::ClearFilters)}
				on:click={ColToolsAct::Chord(Chord::ClearFilters)}><i:funnel-x/></button>
			<button class="icon-btn sq-hb" disabled={(!sorted).then_some("")}
				aria-label={Chord::ClearSorting.label()} title={chord_title(Chord::ClearSorting)}
				on:click={ColToolsAct::Chord(Chord::ClearSorting)}><i:sort-x/></button>
			<button class="icon-btn sq-hb" aria-label={tr!("sqlite.browse_columns.save_table_as")} title={tr!("sqlite.browse_columns.save_table_as")}
				aria-haspopup="menu"
				on:click={move |doc, ev| doc.emit(ev.current, ColToolsAct::SaveMenu(ev.current))}><i:download/></button>
			<span class="sq-div"/>
			<button class="icon-btn sq-hb sq-tg" class:on={format} aria-pressed={if format { "true" } else { "false" }}
				aria-label={Chord::FormatToolbar.label()} title={chord_title(Chord::FormatToolbar)}
				on:click={ColToolsAct::Chord(Chord::FormatToolbar)}><i:palette/></button>
			<button class="icon-btn sq-hb sq-tg" class:on={find} aria-pressed={if find { "true" } else { "false" }}
				aria-label={Chord::FindColumn.label()} title={chord_title(Chord::FindColumn)}
				on:click={ColToolsAct::Chord(Chord::FindColumn)}><i:columns/></button>
			<span ref={&mut global} class="sq-gslot"/>
		</span>
	);
	global
}

/// Mounts the column tools into `tools` (the Browse toolbar's trailing
/// end) and the format toolbar and Find column bar into `bar` (under it),
/// for block `id`.
pub fn mount(ui: &mut Document, tools: NodeId, bar: NodeId, id: u64) -> ColumnsView {
	let root = ui.create(Tag::Span);
	ui.append(tools, root);
	let global = patch_tools(ui, root, false, false, false, false);
	ui.on_action(root, move |doc, act: &ColToolsAct| {
		let act = act.clone();
		crate::view::defer(doc, move |app| match act {
			ColToolsAct::Chord(chord) => run(app, id, chord),
			ColToolsAct::SaveMenu(anchor) => save_menu(app, id, anchor),
		});
		true
	});
	let filters = filters::Filters::mount(ui, global, id);
	let toolbar = formats::Toolbar::mount(ui, bar, id);
	let finder = mount_finder(ui, bar, id);
	ColumnsView {
		root,
		filters,
		toolbar,
		finder,
		condfmt: None,
		display: None,
		prompt: None,
		jobs: Vec::new(),
	}
}

/// Mounts the Find column bar (hidden).
fn mount_finder(ui: &mut Document, bar: NodeId, id: u64) -> Finder {
	let mut field_host = NodeId::default();
	let mut case_host = NodeId::default();
	let count = Signal::new(String::new());
	let root = ui!(retain ui, bar =>
		<div class="sq-findcol" role="search" aria-label={tr!("sqlite.browse_columns.find_column")} hidden="">
			<span ref={&mut field_host} class="sq-findcol-field"/>
			<span ref={&mut case_host} class="sq-findcol-case"/>
			<span class="sq-findcol-n" bind:text={count}/>
			<button class="icon-btn sq-hb" aria-label={tr!("sqlite.browse_columns.previous_column")} title={tr!("sqlite.browse_columns.previous_column_2", shortcut = stencil_kit::named_chord(&["shift", "enter"]))}
				on:click={FinderAct::Step(false)}><i:chev-up/></button>
			<button class="icon-btn sq-hb" aria-label={tr!("sqlite.browse_columns.next_column")} title={tr!("sqlite.browse_columns.next_column_2", shortcut = stencil_kit::named_chord(&["enter"]))}
				on:click={FinderAct::Step(true)}><i:arrow-down/></button>
			<span class="sq-sp"/>
			<button class="icon-btn sq-hb" aria-label={tr!("sqlite.browse_columns.close")} title={tr!("sqlite.browse_columns.close_esc")}
				on:click={FinderAct::Close}><i:x/></button>
		</div>
	);
	ui.on_action(root, move |doc, act: &FinderAct| {
		let act = act.clone();
		crate::view::defer(doc, move |app| match act {
			FinderAct::Step(forward) => step(app, id, forward),
			FinderAct::Close => set_finder(app, id, false),
		});
		true
	});
	let field = SearchField::<()>::default()
		.claim_empty_escape(true)
		.sm(true)
		.placeholder(tr!("sqlite.browse_columns.enter_column_name"))
		.label(tr!("sqlite.browse_columns.column_name"))
		.render(ui, field_host);
	ui.on_action::<FieldAction>(field.root, move |doc, act| {
		match act {
			FieldAction::Input(_) => crate::view::defer(doc, move |app| search(app, id, true, true)),
			FieldAction::Escape => crate::view::defer(doc, move |app| set_finder(app, id, false)),
			FieldAction::Submit(_) => {},
		}
		true
	});
	ui.set_attr(field.input, "spellcheck", "false");
	let input = field.input;
	ui.on(input, EventKind::KeyDown, move |doc, ev| {
		if ev.key == Some(Key::Enter) && !ev.mods.primary && !ev.mods.secondary && !ev.mods.alt {
			ev.prevent();
			let shift = ev.mods.shift;
			crate::view::defer(doc, move |app| step(app, id, !shift));
		}
	});
	let case = Checkbox::<()>::default()
		.label(tr!("sqlite.browse_columns.case_sensitive"))
		.render(ui, case_host);
	ui.on_action::<CheckAction>(case.root, move |doc, _| {
		crate::view::defer(doc, move |app| search(app, id, true, true));
		true
	});
	Finder { root, field, case, count, open: false, last: None }
}

impl ColumnsView {
	/// Whether a job of its own is in flight.
	pub fn busy(&self) -> bool {
		!self.jobs.is_empty()
	}
}

/// Takes finished ops from block `id`'s inbox and delivers them; whether any
/// landed.
pub fn poll(app: &mut Tern, id: u64) -> bool {
	let done: Vec<(Box<dyn FnOnce(&mut Tern, Reply)>, Reply)> = {
		let Some(view) = app.stage.registered_mut::<SqliteView>(id) else {
			return false;
		};
		let mut out = Vec::new();
		let mut i = 0;
		while i < view.browse.columns.jobs.len() {
			let Some(reply) = view.inbox.take_ticket(view.browse.columns.jobs[i].0) else {
				i += 1;
				continue;
			};
			let (_, then) = view.browse.columns.jobs.remove(i);
			out.push((then, reply));
		}
		out
	};
	let landed = !done.is_empty();
	for (then, reply) in done {
		then(app, reply);
	}
	landed
}

/// Sends `op` to block `view`'s engine; `then` gets its reply on the UI
/// thread.
pub fn submit(view: &mut SqliteView, op: Op, then: impl FnOnce(&mut Tern, Reply) + 'static) {
	let Some(db) = &view.db else { return };
	let ticket = db.submit(op);
	view.browse.columns.jobs.push((ticket, Box::new(then)));
}

/// The keycaps of `chord` for a menu row (nothing: no key).
pub fn caps(chord: Chord) -> MenuChild {
	crate::view::menus::chord(&keymap::shown_caps(&keymap::Action::Sqlite(
		keymap::SqliteChord::Browse(chord),
	)))
}

/// `"Label  ⌘K"` for a title.
pub fn chord_title(chord: Chord) -> String {
	let keys = keymap::shown_label(&keymap::Action::Sqlite(keymap::SqliteChord::Browse(chord)));
	if keys.is_empty() {
		chord.label().into_owned()
	} else {
		format!("{}  {keys}", chord.label())
	}
}

/// Whether the shown relation can show its rowid column (DB4S: tables
/// with a rowid; not views nor `WITHOUT ROWID` tables).
pub fn rowid_allowed(query: &Query) -> bool {
	if query.table.is_duckdb() {
		return false;
	}
	!query.is_view && !query.has_custom_rowid()
}

/// Applies `settings`' column layout to `grid`.
///
/// This is DB4S's `TableBrowser::refresh` part: the rowid column 0 hidden
/// unless shown and allowed, hidden columns, frozen columns, stored widths, and
/// the filter row. The grid calls it before `Grid::refresh`.
pub fn configure(
	ui: &mut Document,
	grid: stencil_kit::GridHandle,
	settings: &BrowseSettings,
	query: &Query,
) {
	let Some(grid) = grid.get_mut(ui) else {
		return;
	};
	let mut hidden = Vec::new();
	if !(settings.show_rowid && rowid_allowed(query)) {
		hidden.push(0);
	}
	let cols = query.columns.len() + 1;
	hidden.extend(
		settings
			.hidden_columns
			.iter()
			.filter(|&(&c, &h)| h && c > 0)
			.filter_map(|(&c, _)| usize::try_from(c).ok())
			.filter(|&c| c < cols),
	);
	grid.set_hidden(&hidden);
	grid.set_frozen(settings.frozen_columns.min(cols));
	for (&c, &w) in &settings.column_widths {
		if let (Ok(c), Ok(w)) = (usize::try_from(c), u16::try_from(w)) {
			grid.set_width(c, f32::from(w));
		}
	}
	grid.set_extra_row(true);
}

/// The sort mark of grid column `col` (DB4S's ` ▴`/` ▾` with an ordinal
/// once several columns sort).
pub fn header_sort(query: &Query, col: usize) -> Option<Sort> {
	let name = if col == 0 {
		query::ROWID.to_owned()
	} else {
		query.columns.get(col - 1)?.clone()
	};
	let at = query
		.order
		.iter()
		.position(|o| !o.is_expression && o.expr == name)?;
	let ordinal = (query.order.len() > 1).then(|| u16::try_from(at + 1).unwrap_or(u16::MAX));
	Some(Sort { descending: query.order[at].direction == Direction::Descending, ordinal })
}

/// The sort column name of grid column `col` (`_rowid_` for column 0).
fn sort_name(app: &Tern, id: u64, col: usize) -> Option<String> {
	if col == 0 {
		Some(query::ROWID.to_owned())
	} else {
		filters::column_name(app, id, col)
	}
}

/// The current table of block `id`.
fn table(app: &Tern, id: u64) -> Option<ObjectId> {
	app.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(super::tab)
		.map(|t| t.table.clone())
}

/// Whether grid column `col` of block `id`'s current table has
/// conditional formats.
pub(super) fn has_cond_formats(app: &Tern, id: u64, col: usize) -> bool {
	table(app, id).is_some_and(|t| {
		super::super::block_of(&app.session, id)
			.and_then(|b| b.project.settings(&t))
			.is_some_and(|s| s.cond_formats.get(&col).is_some_and(|f| !f.is_empty()))
	})
}

/// The current table's settings (defaults when it has none yet).
fn settings(app: &Tern, id: u64) -> BrowseSettings {
	table(app, id)
		.and_then(|t| {
			super::super::block_of(&app.session, id)?
				.project
				.settings(&t)
				.cloned()
		})
		.unwrap_or_default()
}

/// Changes the current table's settings with `f`, then fetches again.
fn update(app: &mut Tern, id: u64, f: impl FnOnce(&mut BrowseSettings)) {
	use stencil_kit::grid::table::TableSource as _;

	let mut source = super::BrowseSource { app, id };
	let mut query = source.query();
	f(&mut query);
	source.submit(query);
}

/// A header click on grid column `col` (DB4S `headerClicked`): sorts
/// (⌘/⌃ adds to the sort), then selects the column's first cell.
pub fn header_click(app: &mut Tern, id: u64, col: usize, mods: Modifiers) {
	let additive = if mods.primary || mods.secondary {
		Additive::Yes
	} else {
		Additive::No
	};
	sort(app, id, col, additive);
}

/// Sorts by grid column `col`.
fn sort(app: &mut Tern, id: u64, col: usize, additive: Additive) {
	let Some(name) = sort_name(app, id, col) else {
		return;
	};
	update(app, id, |s| query::click_sort(&mut s.sort, &name, additive));
	super::with_current(app, id, |grid, ui, _| {
		grid.select(ui, Pos::new(0, col), SelectMode::Replace);
	});
}

/// The grid column the header menu acts on: the clicked one, else the
/// current cell's (else the first data column).
fn current_col(app: &Tern, id: u64) -> usize {
	app.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(super::tab)
		.and_then(|t| t.grid.get(&app.ui)?.current())
		.map_or(1, |p| p.col)
}

/// The header menu of grid column `col` (`None`: the corner) at viewport
/// (`x`, `y`) (DB4S `popupHeaderMenu`).
pub fn header_menu(app: &mut Tern, id: u64, col: Option<usize>, x: f32, y: f32) {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return;
	};
	let Some(tab) = super::tab(view) else { return };
	let s = settings(app, id);
	let query = &tab.query;
	let col = col.unwrap_or(1).min(query.columns.len());
	let name = filters::column_name(app, id, col).unwrap_or_else(|| query.rowid_header());
	let item = |chord: Chord| MenuItem::new(chord.label()).sub(caps(chord));
	let mut items = Vec::new();
	if view.phone.on {
		// The phone's long-press: sorting and filtering first, the column's
		// type beside its name.
		let ty = col
			.checked_sub(1)
			.and_then(|c| tab.model.decltypes().get(c).cloned().flatten())
			.filter(|t| !t.is_empty());
		items.push(MenuItem::section(match ty {
			Some(ty) => format!("{name} · {}", ty.to_uppercase()),
			None => name.clone(),
		}));
		for (label, desc, icon) in [
			(tr!("sqlite.browse_columns.sort_ascending"), false, Icon::ArrowUp),
			(tr!("sqlite.browse_columns.sort_descending"), true, Icon::ArrowDown),
		] {
			let sort = name.clone();
			items.push(
				MenuItem::new(label)
					.lead(icon)
					.on_click(move |doc: &mut Document| {
						let sort = sort.clone();
						crate::view::defer(doc, move |app| {
							let direction = if desc {
								query::Direction::Descending
							} else {
								query::Direction::Ascending
							};
							let order = query::OrderBy::column(sort, direction);
							update(app, id, |s| s.sort = vec![order]);
						});
					}),
			);
		}
		items.push(
			MenuItem::new(tr!("sqlite.browse_columns.filter_this_column"))
				.lead(Icon::Funnel)
				.on_click(move |doc: &mut Document| {
					crate::view::defer(doc, move |app| {
						super::super::phone::open_filter(app, id, Some(col))
					});
				}),
		);
		items.push(MenuItem::separator());
	} else {
		items.push(MenuItem::section(name));
	}
	items.push(item(Chord::SelectColumn).on_click(move |doc: &mut Document| {
		crate::view::defer(doc, move |app| select_column(app, id, col));
	}));
	// The column's own menu: its name is the heading's, no noun needed.
	items.push(
		MenuItem::new(tr!("sqlite.structure.copy_name"))
			.sub(caps(Chord::CopyColumnName))
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| copy_name(app, id, col));
			}),
	);
	items.push(MenuItem::separator());
	let frozen = s.frozen_columns != 0;
	items.push(
		item(Chord::FreezeColumns)
			.checked(frozen)
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| freeze(app, id, col));
			}),
	);
	items.push(item(Chord::HideColumns).on_click(move |doc: &mut Document| {
		crate::view::defer(doc, move |app| hide(app, id, Some(col)));
	}));
	if s.hidden_columns.iter().any(|(&c, &h)| h && c > 0) {
		items.push(item(Chord::ShowAllColumns).on_click(move |doc: &mut Document| {
			crate::view::defer(doc, move |app| show_all(app, id));
		}));
	}
	if rowid_allowed(query) {
		items.push(item(Chord::ShowRowid).checked(s.show_rowid).on_click(
			move |doc: &mut Document| {
				crate::view::defer(doc, move |app| show_rowid(app, id, None));
			},
		));
	}
	items.push(MenuItem::separator());
	if col > 0 {
		items.push(item(Chord::EditDisplayFormat).on_click(move |doc: &mut Document| {
			crate::view::defer(doc, move |app| display::open(app, id, col));
		}));
	}
	items.push(item(Chord::EditCondFormats).on_click(move |doc: &mut Document| {
		crate::view::defer(doc, move |app| condformats::open(app, id, col));
	}));
	if query.is_view && !query.table.is_duckdb() {
		let unlocked = query.has_custom_rowid();
		items.push(
			item(Chord::UnlockView)
				.checked(unlocked)
				.on_click(move |doc: &mut Document| {
					crate::view::defer(doc, move |app| unlock(app, id));
				}),
		);
	}
	// The table's text encoding, this one's or every table's.
	items.push(MenuItem::submenu(tr!("sqlite.browse_columns.encoding"), vec![
		MenuItem::new(tr!("sqlite.menus.this_table"))
			.sub(caps(Chord::SetEncoding))
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| ask_encoding(app, id, false));
			}),
		MenuItem::new(tr!("sqlite.menus.all_tables"))
			.sub(caps(Chord::SetEncodingAll))
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| ask_encoding(app, id, true));
			}),
	]));
	drop(tab);
	menus::open_at(app, x, y, items);
}

/// Show rowid column (DB4S `showRowidColumn`): toggles, or sets `on`.
fn show_rowid(app: &mut Tern, id: u64, on: Option<bool>) {
	let allowed = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(super::tab)
		.is_some_and(|t| rowid_allowed(&t.query));
	if !allowed {
		return;
	}
	update(app, id, |s| {
		s.show_rowid = on.unwrap_or(!s.show_rowid);
		s.column_widths.remove(&0);
	});
}

/// Freeze columns (DB4S `freezeColumns`): up to grid column `col`, or
/// none when some are frozen.
fn freeze(app: &mut Tern, id: u64, col: usize) {
	update(app, id, |s| s.frozen_columns = if s.frozen_columns == 0 { col + 1 } else { 0 });
}

/// Hide column(s) (DB4S `hideColumns`): the fully selected columns, else
/// `col` (or the current one); if every data column ends hidden, column
/// 1 shows again.
fn hide(app: &mut Tern, id: u64, col: Option<usize>) {
	let Some((grid, count)) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(super::tab)
		.map(|t| (t.grid, t.query.columns.len()))
	else {
		return;
	};
	let Some(grid) = grid.get(&app.ui) else {
		return;
	};
	let (rows, cols) = grid.shape();
	let mut targets: Vec<usize> = grid
		.selection()
		.full_columns(rows)
		.into_iter()
		.flatten()
		.collect();
	if targets.is_empty() || col.is_some_and(|c| !targets.contains(&c)) {
		targets = vec![col.unwrap_or_else(|| current_col(app, id))];
	}
	update(app, id, |s| {
		for c in targets
			.iter()
			.copied()
			.filter(|&c| c >= 1 && c < cols.max(count + 1))
		{
			if let Ok(c) = i32::try_from(c) {
				s.hidden_columns.insert(c, true);
			}
		}
		let all = (1..=count)
			.all(|c| i32::try_from(c).is_ok_and(|c| s.hidden_columns.get(&c) == Some(&true)));
		if all && count > 0 {
			s.hidden_columns.insert(1, false);
		}
	});
}

/// Show all columns.
fn show_all(app: &mut Tern, id: u64) {
	update(app, id, |s| {
		for (&c, hidden) in &mut s.hidden_columns {
			if c > 0 {
				*hidden = false;
			}
		}
	});
}

/// Selects grid column `col` (DB4S ⌃Space).
fn select_column(app: &mut Tern, id: u64, col: usize) {
	super::with_current(app, id, |grid, ui, _| {
		grid.select_columns(ui, col, SelectMode::Replace);
	});
}

/// Copy column name.
fn copy_name(app: &mut Tern, id: u64, col: usize) {
	let Some(name) = filters::column_name(app, id, col) else {
		return;
	};
	stencil_kit::toast_level(
		&mut app.ui,
		stencil_kit::ToastLevel::Success,
		&tr!("sqlite.browse_columns.copied_column_name"),
		&name,
	);
	app.ui.copy(name);
}

/// Stores resized widths (DB4S `updateColumnWidth`).
pub fn resized(app: &mut Tern, id: u64, widths: &[(usize, f32)]) {
	let Some(table) = table(app, id) else { return };
	app.session.update_sqlite_project(id, |p| {
		let s = p.settings_mut(&table);
		for &(c, w) in widths {
			#[expect(
				clippy::cast_possible_truncation,
				reason = "column widths are small positive pixel counts"
			)]
			if let Ok(c) = i32::try_from(c) {
				s.column_widths.insert(c, w.round() as i32);
			}
		}
	});
}

/// Clear Sorting.
fn clear_sort(app: &mut Tern, id: u64) {
	update(app, id, |s| s.sort.clear());
	stencil_kit::toast_level(
		&mut app.ui,
		stencil_kit::ToastLevel::Success,
		&tr!("sqlite.browse_columns.cleared_sorting"),
		"",
	);
}

/// The Save Table As menu (DB4S `actionSaveFilterAsPopup`).
fn save_menu(app: &mut Tern, id: u64, anchor: NodeId) {
	let item = |chord: Chord| MenuItem::new(chord.label()).sub(caps(chord));
	let writable = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.is_some_and(SqliteView::writable);
	let items = vec![
		item(Chord::ExportCsv).on_click(move |doc: &mut Document| {
			crate::view::defer(doc, move |app| export(app, id, dialogs::DataKind::Csv));
		}),
		item(Chord::ExportJson).on_click(move |doc: &mut Document| {
			crate::view::defer(doc, move |app| export(app, id, dialogs::DataKind::Json));
		}),
		MenuItem::separator(),
		item(Chord::SaveAsView)
			.disabled(!writable)
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| ask_view(app, id));
			}),
	];
	menus::toggle_below(app, anchor, items);
}

/// Export the filtered, sorted rows (DB4S `exportCsvFilteredTable`).
fn export(app: &mut Tern, id: u64, kind: dialogs::DataKind) {
	let Some((sql, name)) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(super::tab)
		.map(|tab| (tab.query.select_sql(false), tab.table.name.clone()))
	else {
		return;
	};
	dialogs::export_query(app, id, sql, name, kind);
}

/// A prompt's controls: its text field and its named checkboxes.
type Controls = (Option<FieldHandle>, Vec<(String, CheckboxHandle)>);

/// Opens a small prompt dialog over block `id`; `build` fills its body.
fn prompt(
	app: &mut Tern,
	id: u64,
	dialog: Dialog,
	build: impl FnOnce(&mut Document, NodeId) -> Controls,
) {
	close_prompt(app, id);
	let Some(root) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.map(|v| v.root)
	else {
		return;
	};
	let handle = dialog
		.on_close(move |doc: &mut Document| {
			crate::view::defer(doc, move |app| {
				if let Some(v) = app
					.stage
					.registered_mut::<crate::view::sqlite::SqliteView>(id)
				{
					v.browse.columns.prompt = None;
				}
			});
		})
		.open(&mut app.ui, root);
	let (field, checks) = build(&mut app.ui, handle.body);
	handle.focus_first(&mut app.ui);
	if let Some(v) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	{
		v.browse.columns.prompt = Some(Prompt { dialog: handle, field, checks });
	}
}

/// Closes the open prompt.
fn close_prompt(app: &mut Tern, id: u64) {
	if let Some(p) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.browse.columns.prompt.take())
	{
		p.dialog.close(&mut app.ui);
	}
}

/// The open prompt's dialog, field and named checkboxes.
type PromptParts = (DialogHandle, Option<FieldHandle>, Vec<(String, CheckboxHandle)>);

/// The open prompt's parts.
fn prompt_parts(app: &Tern, id: u64) -> Option<PromptParts> {
	let p = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)?
		.browse
		.columns
		.prompt
		.as_ref()?;
	Some((p.dialog, p.field, p.checks.clone()))
}

/// Save current filter as view: asks the name (DB4S `saveAsView`).
fn ask_view(app: &mut Tern, id: u64) {
	let Some(sub) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(super::tab)
		.map(|tab| tab.table.name.clone())
	else {
		return;
	};
	let dialog = Dialog::new(tr!("sqlite.browse_columns.save_as_view"))
		.subtitle(tr!(
			"sqlite.browse_columns.the_filtered_sorted_rows_of_sub_as",
			sub = stencil_i18n::Arg::display(&(sub))
		))
		.icon(tern_icons::Icon::Layers)
		.size(DialogSize::Sm)
		.primary(tr!("sqlite.browse_columns.create_view"), move |doc: &mut Document| {
			crate::view::defer(doc, move |app| {
				let name = prompt_parts(app, id)
					.and_then(|(_, f, _)| f)
					.map_or_default(|f| f.value(&app.ui));
				create_view(app, id, name.trim());
			});
		});
	prompt(app, id, dialog, |ui, body| {
		let rows = form::section(ui, body, None);
		let row = form::row(ui, rows, &tr!("sqlite.browse_columns.view_name"));
		let field = TextField::<()>::default()
			.label(tr!("sqlite.browse_columns.view_name"))
			.render(ui, row.control);
		ui.set_attr(field.input, "spellcheck", "false");
		(Some(field), Vec::new())
	});
}

/// Creates view `name` over the current query (DB4S `saveAsView`).
pub fn create_view(app: &mut Tern, id: u64, name: &str) {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return;
	};
	let Some(tab) = super::tab(view) else { return };
	let dialog = view.browse.columns.prompt.as_ref().map(|p| p.dialog);
	let error = if name.is_empty() {
		Some(tr!("sqlite.browse_columns.please_specify_the_view_name").into_owned())
	} else if view.schema.relation(&ObjectId::new("main", name)).is_some() {
		Some(tr!("sqlite.browse_columns.there_is_already_an_object_with_that").into_owned())
	} else {
		None
	};
	if let Some(error) = error {
		match dialog {
			Some(d) => {
				d.set_error(&mut app.ui, Some(&error));
				d.shake(&mut app.ui);
			},
			None => stencil_kit::toast_level(
				&mut app.ui,
				stencil_kit::ToastLevel::Error,
				&tr!("sqlite.browse_columns.couldn_t_create_the_view"),
				&error,
			),
		}
		return;
	}
	let sql = format!("CREATE VIEW {} AS {};", ident::quote(name), tab.query.select_sql(false));
	drop(tab);
	let detail = name.to_owned();
	close_prompt(app, id);
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	{
		view.submit(tr!("sqlite.browse_columns.created_view"), true, Op::Exec {
			sql,
			source: Source::App,
			points: Points::None,
			detail,
		});
	}
}

/// Encodings the encoding field suggests (WHATWG labels `encoding_rs`
/// knows).
const ENCODINGS: [&str; 24] = [
	"UTF-8",
	"UTF-16LE",
	"UTF-16BE",
	"windows-1252",
	"ISO-8859-1",
	"ISO-8859-2",
	"ISO-8859-5",
	"ISO-8859-7",
	"ISO-8859-15",
	"windows-1250",
	"windows-1251",
	"windows-1253",
	"windows-1254",
	"windows-1256",
	"KOI8-R",
	"KOI8-U",
	"macintosh",
	"IBM866",
	"Shift_JIS",
	"EUC-JP",
	"EUC-KR",
	"GBK",
	"gb18030",
	"Big5",
];

/// Whether `name` is an encoding the grid can decode (empty: the
/// database's own).
pub fn valid_encoding(name: &str) -> bool {
	name.is_empty() || encoding_rs::Encoding::for_label(name.trim().as_bytes()).is_some()
}

/// Set encoding… (DB4S `setTableEncoding`): asks for the table's (or,
/// `all`, every table's) encoding.
fn ask_encoding(app: &mut Tern, id: u64, all: bool) {
	let current = settings(app, id).encoding;
	let lead = if all {
		tr!("sqlite.browse_columns.choose_a_new_encoding_for_all_tables")
	} else {
		tr!("sqlite.browse_columns.choose_a_new_encoding_for_this_table")
	};
	let dialog = Dialog::new(if all {
		tr!("sqlite.browse_columns.set_encoding_for_all_tables")
	} else {
		tr!("sqlite.browse_columns.set_encoding")
	})
	.size(DialogSize::Sm)
	.primary(tr!("sqlite.browse_columns.set_encoding"), move |doc: &mut Document| {
		crate::view::defer(doc, move |app| {
			let text = prompt_parts(app, id)
				.and_then(|(_, f, _)| f)
				.map_or_default(|f| f.value(&app.ui));
			set_encoding(app, id, text.trim(), all);
		});
	});
	prompt(app, id, dialog, move |ui, body| {
		form::help(
			ui,
			body,
			&tr!(
				"sqlite.browse_columns.lead_leave_it_empty_to_use_the",
				lead = stencil_i18n::Arg::display(&(lead))
			),
		);
		let rows = form::section(ui, body, None);
		let row = form::row(ui, rows, &tr!("sqlite.browse_columns.encoding"));
		let combo = Combo::default()
			.label(tr!("sqlite.browse_columns.encoding"))
			.placeholder(tr!("sqlite.browse_columns.database_encoding"))
			.value(current)
			.suggestions(ENCODINGS.map(String::from).to_vec())
			.mount_in(ui, row.control);
		(Some(combo.field()), Vec::new())
	});
}

/// Sets the current table's encoding (and, `all`, the project default and
/// every stored table's).
pub fn set_encoding(app: &mut Tern, id: u64, name: &str, all: bool) {
	if !valid_encoding(name) {
		let message = tr!("sqlite.browse_columns.this_encoding_is_either_not_valid_or");
		match prompt_parts(app, id) {
			Some((d, ..)) => {
				d.set_error(&mut app.ui, Some(&message));
				d.shake(&mut app.ui);
			},
			None => stencil_kit::toast_level(
				&mut app.ui,
				stencil_kit::ToastLevel::Error,
				&tr!("sqlite.browse_columns.couldn_t_set_the_encoding"),
				&message,
			),
		}
		return;
	}
	let Some(table) = table(app, id) else { return };
	close_prompt(app, id);
	let name = name.to_owned();
	app.session.update_sqlite_project(id, |p| {
		p.settings_mut(&table).encoding.clone_from(&name);
		if all {
			p.default_encoding.clone_from(&name);
			for t in &mut p.tables {
				t.settings.encoding.clone_from(&name);
			}
		}
	});
	super::requery(app, id);
	let detail = if name.is_empty() {
		tr!("sqlite.browse_columns.database_encoding_2").into_owned()
	} else {
		name
	};
	stencil_kit::toast_level(
		&mut app.ui,
		stencil_kit::ToastLevel::Success,
		&tr!("sqlite.browse_columns.set_encoding"),
		&detail,
	);
}

/// Unlock view editing (DB4S `unlockViewEditing`): locks an unlocked
/// view, else asks for the pseudo primary key.
fn unlock(app: &mut Tern, id: u64) {
	let Some((is_view, custom, columns)) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(super::tab)
		.map(|tab| (tab.query.is_view, tab.query.has_custom_rowid(), tab.query.columns.clone()))
	else {
		return;
	};
	if !is_view {
		return;
	}
	if custom {
		set_pseudo_pk(app, id, &[]);
		return;
	}
	let dialog = Dialog::new(tr!("sqlite.browse_columns.unlock_view_editing"))
		.subtitle(tr!("sqlite.browse_columns.pick_a_pseudo_primary_key_columns_whose"))
		.icon(tern_icons::Icon::Lock)
		.size(DialogSize::Sm)
		.primary(tr!("sqlite.browse_columns.unlock"), move |doc: &mut Document| {
			crate::view::defer(doc, move |app| {
				let Some((_, _, checks)) = prompt_parts(app, id) else {
					return;
				};
				let pk: Vec<String> = checks
					.iter()
					.filter(|(_, c)| c.checked(&app.ui))
					.map(|(n, _)| n.clone())
					.collect();
				check_pseudo_pk(app, id, pk);
			});
		});
	prompt(app, id, dialog, move |ui, body| {
		let rows = form::section(ui, body, Some(&tr!("sqlite.browse_columns.key_columns")));
		let mut checks = Vec::new();
		for (i, name) in columns.iter().enumerate() {
			let row = form::bare(ui, rows);
			let c = Checkbox::<()>::default()
				.label(name.clone())
				.checked(i == 0)
				.render(ui, row.control);
			checks.push((name.clone(), c));
		}
		(None, checks)
	});
}

/// Tries `pk` on the view (DB4S's `SELECT pk FROM view LIMIT 1`), then
/// unlocks with it, or shows SQLite's message.
pub fn check_pseudo_pk(app: &mut Tern, id: u64, pk: Vec<String>) {
	if pk.is_empty() {
		if let Some((d, ..)) = prompt_parts(app, id) {
			d.set_error(&mut app.ui, Some(&tr!("sqlite.browse_columns.choose_at_least_one_column")));
		}
		return;
	}
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	else {
		return;
	};
	let Some(table) = super::tab(view).map(|t| t.table.clone()) else {
		return;
	};
	let cols: Vec<String> = pk.iter().map(|c| ident::quote(c)).collect();
	let sql = format!("SELECT {} FROM {} LIMIT 1;", cols.join(","), table.qualified());
	submit(view, Op::Value { sql }, move |app: &mut Tern, reply| match reply {
		Reply::Value(Ok(_)) => set_pseudo_pk(app, id, &pk),
		other => {
			let message = match other {
				Reply::Value(Err(message)) => message,
				other => {
					tr!("sqlite.browse_columns.unexpected_reply_other", other = format!("{:?}", other))
				},
			};
			match prompt_parts(app, id) {
				Some((d, ..)) => d.set_error(&mut app.ui, Some(&message)),
				None => stencil_kit::toast_level(
					&mut app.ui,
					stencil_kit::ToastLevel::Error,
					&tr!("sqlite.browse_columns.couldn_t_unlock_the_view"),
					&message,
				),
			}
		},
	});
}

/// Sets the view's pseudo primary key (empty: locks it again).
fn set_pseudo_pk(app: &mut Tern, id: u64, pk: &[String]) {
	close_prompt(app, id);
	let stored = if pk.is_empty() {
		query::ROWID.to_owned()
	} else {
		pk.join(",")
	};
	update(app, id, |s| s.unlock_view_pk = stored);
	let (text, detail) = if pk.is_empty() {
		(tr!("sqlite.browse_columns.locked_view_editing"), String::new())
	} else {
		(tr!("sqlite.browse_columns.unlocked_view_editing"), pk.join(", "))
	};
	stencil_kit::toast_level(&mut app.ui, stencil_kit::ToastLevel::Success, &text, &detail);
}

/// The column names the finder searches: grid columns' headers (the
/// rowid's for column 0).
fn names(query: &Query) -> Vec<String> {
	std::iter::once(query.rowid_header())
		.chain(query.columns.iter().cloned())
		.collect()
}

/// The next column whose name contains `text` (DB4S `findNextColumn`):
/// from `last` forward (or backward) with wrap-around, skipping hidden
/// columns; `check_current` tries `last` itself first (typing).
pub fn find_column(
	names: &[String],
	hidden: &dyn Fn(usize) -> bool,
	text: &str,
	case: bool,
	last: Option<usize>,
	forward: bool,
	check_current: bool,
) -> Option<usize> {
	if text.is_empty() || names.is_empty() {
		return None;
	}
	let needle = if case {
		text.to_owned()
	} else {
		text.to_lowercase()
	};
	let hit = |i: usize| {
		!hidden(i) && {
			let n = &names[i];
			if case {
				n.contains(&needle)
			} else {
				n.to_lowercase().contains(&needle)
			}
		}
	};
	let n = names.len();
	let last = last.filter(|&l| l < n);
	if let Some(l) = last
		&& check_current
		&& hit(l)
	{
		return Some(l);
	}
	let order: Vec<usize> = match (last, forward) {
		(Some(l), true) => (l + 1..n).chain(0..l).collect(),
		(Some(l), false) => (0..l).rev().chain((l + 1..n).rev()).collect(),
		(None, true) => (0..n).collect(),
		(None, false) => (0..n).rev().collect(),
	};
	order.into_iter().find(|&i| hit(i))
}

/// Shows or hides the Find column bar.
fn set_finder(app: &mut Tern, id: u64, open: bool) {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	else {
		return;
	};
	let f = &mut view.browse.columns.finder;
	f.open = open;
	let (root, input) = (f.root, f.field.input);
	if open {
		app.ui.remove_attr(root, "hidden");
		app.ui.focus(input);
		app.ui.select_input(input);
	} else {
		app.ui.set_attr(root, "hidden", "");
		super::focus_grid(app, id);
	}
	app.render();
}

/// Searches with the finder's text (typing: from the last match itself).
fn search(app: &mut Tern, id: u64, forward: bool, check_current: bool) {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return;
	};
	let Some((names, grid)) = super::tab(view).map(|tab| (names(&tab.query), tab.grid)) else {
		return;
	};
	let Some(grid) = grid.get(&app.ui) else {
		return;
	};
	let f = &view.browse.columns.finder;
	let text = f.field.value(&app.ui);
	let case = f.case.checked(&app.ui);
	let found =
		find_column(&names, &|c| grid.is_hidden(c), &text, case, f.last, forward, check_current);
	let total = (0..names.len())
		.filter(|&c| {
			!grid.is_hidden(c)
				&& if case {
					names[c].contains(&text)
				} else {
					names[c].to_lowercase().contains(&text.to_lowercase())
				}
		})
		.count();
	let missing = !text.is_empty() && found.is_none();
	f.field.set_invalid(&mut app.ui, missing);
	let label = match (text.is_empty(), found) {
		(true, _) => String::new(),
		(false, None) => tr!("sqlite.browse_columns.no_column").into_owned(),
		(false, Some(_)) => {
			tr!("sqlite.browse_columns.total_found", total = stencil_i18n::Arg::display(&total))
		},
	};
	f.count.set(&mut app.ui, label);
	let Some(col) = found else { return };
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	{
		view.browse.columns.finder.last = Some(col);
	}
	reveal_column(app, id, col);
}

/// Selects grid column `col` and scrolls it into view.
fn reveal_column(app: &mut Tern, id: u64, col: usize) {
	select_column(app, id, col);
	let row = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(super::tab)
		.and_then(|t| t.grid.get(&app.ui)?.visible_rows().next())
		.unwrap_or(0);
	super::with_current(app, id, |grid, ui, model| {
		grid.scroll_to(ui, model, Pos::new(row, col), false);
	});
}

/// Next or previous match.
fn step(app: &mut Tern, id: u64, forward: bool) {
	search(app, id, forward, false);
}

/// Shows or hides the format toolbar.
fn set_toolbar(app: &mut Tern, id: u64, open: bool) {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	else {
		return;
	};
	view.browse.columns.toolbar.set_open(&mut app.ui, open);
	app.render();
}

/// Brings the column tools of block `view`'s Browse area up to date
/// (after the grid's own sync): filter fields, enabled tools, the format
/// toolbar and finished jobs.
pub fn sync(
	ui: &mut Document,
	view: &mut SqliteView,
	block: &SqliteBlock,
	settings: &SqliteSettings,
	dark: bool,
) {
	let id = view.id;
	let Some((stored, sorted)) = super::tab(view).map(|tab| {
		let stored = block
			.project
			.settings(&tab.table)
			.cloned()
			.unwrap_or_default();
		(stored, !tab.query.order.is_empty())
	}) else {
		return;
	};
	filters::sync(ui, view, id, &stored.filters, &stored.global_filters);
	let c = &view.browse.columns;
	let filtered = !stored.filters.is_empty() || !stored.global_filters.is_empty();
	patch_tools(ui, c.root, filtered, sorted, c.toolbar.open, c.finder.open);
	formats::sync(ui, view, settings, dark);
}

/// Whether `chord` can run now.
pub fn applies(app: &Tern, view: &SqliteView, chord: Chord) -> bool {
	if view.in_sheet(&app.ui) {
		return false;
	}
	let Some(tab) = super::tab(view) else {
		return false;
	};
	let s = super::super::block_of(&app.session, view.id)
		.and_then(|b| b.project.settings(&tab.table).cloned())
		.unwrap_or_default();
	let grid = tab.grid.get(&app.ui);
	match chord {
		Chord::ClearFilters => !s.filters.is_empty() || !s.global_filters.is_empty(),
		Chord::ClearSorting => !s.sort.is_empty(),
		Chord::ShowRowid => rowid_allowed(&tab.query),
		Chord::ShowAllColumns => s.hidden_columns.iter().any(|(&c, &h)| h && c > 0),
		Chord::UnlockView => tab.query.is_view && !tab.table.is_duckdb(),
		Chord::EditDisplayFormat => grid.and_then(Grid::current).is_none_or(|p| p.col > 0),
		Chord::SaveAsView => view.writable(),
		Chord::ExportCsv | Chord::ExportJson => true,
		Chord::Bold
		| Chord::Italic
		| Chord::Underline
		| Chord::AlignLeft
		| Chord::AlignCenter
		| Chord::AlignRight
		| Chord::AlignJustify
		| Chord::ClearFormat => grid.is_some_and(|g| !g.selection().is_empty()),
		_ => chord.is_columns(),
	}
}

/// Runs `chord` in block `id`'s Browse area.
pub fn chord(app: &mut Tern, id: u64, chord: Chord) {
	let col = current_col(app, id);
	match chord {
		Chord::ClearFilters => filters::clear(app, id),
		Chord::ClearSorting => clear_sort(app, id),
		Chord::FocusFilter => {
			filters::focus(app, id, col);
		},
		Chord::GlobalFilter => filters::focus_global(app, id),
		Chord::FindColumn => {
			let open = app
				.stage
				.registered::<crate::view::sqlite::SqliteView>(id)
				.is_some_and(|v| v.browse.columns.finder.open);
			set_finder(app, id, !open);
		},
		Chord::ShowRowid => show_rowid(app, id, None),
		Chord::FreezeColumns => freeze(app, id, col),
		Chord::HideColumns => hide(app, id, None),
		Chord::ShowAllColumns => show_all(app, id),
		Chord::SelectColumn => select_column(app, id, col),
		Chord::UnlockView => unlock(app, id),
		Chord::EditDisplayFormat => display::open(app, id, col.max(1)),
		Chord::SetEncoding => ask_encoding(app, id, false),
		Chord::SetEncodingAll => ask_encoding(app, id, true),
		Chord::CopyColumnName => copy_name(app, id, col),
		Chord::EditCondFormats => condformats::open(app, id, col),
		Chord::FormatToolbar => {
			let open = app
				.stage
				.registered::<crate::view::sqlite::SqliteView>(id)
				.is_some_and(|v| v.browse.columns.toolbar.open);
			set_toolbar(app, id, !open);
		},
		Chord::SaveAsView => ask_view(app, id),
		Chord::ExportCsv => export(app, id, dialogs::DataKind::Csv),
		Chord::ExportJson => export(app, id, dialogs::DataKind::Json),
		Chord::Bold
		| Chord::Italic
		| Chord::Underline
		| Chord::AlignLeft
		| Chord::AlignCenter
		| Chord::AlignRight
		| Chord::AlignJustify
		| Chord::ClearFormat => formats::chord(app, id, chord),
		_ => {},
	}
}

/// Runs `chord` from a button when it applies.
pub fn run(app: &mut Tern, id: u64, chord: Chord) {
	app.session.focus(id);
	let ready = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.is_some_and(|v| applies(app, v, chord));
	if ready {
		self::chord(app, id, chord);
	}
}

/// The column tools' part of `state.sqlite_blocks.blocks[].browse`: the shown
/// table's settings as the user set them, plus what the tools show.
pub fn state(
	ui: &stencil_ui::Document,
	view: &SqliteView,
	block: &SqliteBlock,
) -> serde_json::Value {
	let Some(tab) = super::tab(view) else {
		return serde_json::json!({});
	};
	let grid = tab.grid.get(ui);
	let s = block
		.project
		.settings(&tab.table)
		.cloned()
		.unwrap_or_default();
	let c = &view.browse.columns;
	let fmt = |f: &stencil_db::sqlite::format::CondFormat| {
		serde_json::json!({
			"filter": f.filter, "fg": f.fg, "bg": f.bg, "font": f.font, "size": f.size,
			"bold": f.bold, "italic": f.italic, "underline": f.underline, "align": f.align.label(),
		})
	};
	let map =
		|m: &std::collections::BTreeMap<usize, Vec<stencil_db::sqlite::format::CondFormat>>| {
			m.iter()
				.map(|(k, v)| (k.to_string(), serde_json::Value::Array(v.iter().map(fmt).collect())))
				.collect::<serde_json::Map<_, _>>()
		};
	serde_json::json!({
		"filters": s.filters,
		"global": s.global_filters,
		"where": tab.query.where_sql(),
		"sort": tab.query.order.iter().map(query::OrderBy::sql).collect::<Vec<_>>(),
		"hidden": (0..=tab.query.columns.len()).filter(|&c| grid.is_some_and(|g| g.is_hidden(c))).collect::<Vec<_>>(),
		"frozen": grid.map_or(0, Grid::frozen),
		"show_rowid": s.show_rowid,
		"widths": s.column_widths,
		"display_formats": s.display_formats,
		"cond_formats": map(&s.cond_formats),
		"row_id_formats": map(&s.row_id_formats),
		"encoding": s.encoding,
		"pseudo_pk": s.unlock_view_pk,
		"editable": tab.query.is_editable(),
		"toolbar": c.toolbar.open,
		"find_column": c.finder.open.then_some(c.finder.last),
		"dialog": if c.condfmt.is_some() { "condformats" } else if c.display.is_some() { "display" } else if c.prompt.is_some() { "prompt" } else { "" },
		"cond_editor": c.condfmt.as_ref().map(|e| serde_json::json!({"column": e.column(), "formats": e.formats().iter().map(fmt).collect::<Vec<_>>()})),
	})
}

/// A column reference in a script, as the grid's commands spell it: a
/// column name, `rowid`, or a 1-based column number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Col(pub String);

impl Col {
	/// The grid column it names in block `id`'s current tab.
	#[cfg(native)]
	fn resolve(&self, app: &Tern, id: u64) -> Result<usize, String> {
		let tab = app
			.stage
			.registered::<crate::view::sqlite::SqliteView>(id)
			.and_then(super::tab)
			.ok_or_else(|| tr!("sqlite.browse_columns.no_table_is_browsed").into_owned())?;
		if self.0 == "rowid" {
			return Ok(0);
		}
		let count = tab.query.columns.len();
		tab.query
			.columns
			.iter()
			.position(|c| c == &self.0)
			.map(|i| i + 1)
			.or_else(|| {
				self
					.0
					.parse::<usize>()
					.ok()
					.filter(|&n| n >= 1 && n <= count)
			})
			.ok_or_else(|| {
				tr!("sqlite.browse_columns.no_column_value", value = format!("{:?}", self.0))
			})
	}
}

/// Any text names a column; [`Col::resolve`] says whether the tab has it.
impl FromStr for Col {
	type Err = Infallible;

	fn from_str(s: &str) -> Result<Self, Infallible> {
		Ok(Self(s.to_owned()))
	}
}

impl fmt::Display for Col {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(&self.0)
	}
}

impl Arg for Col {}

/// The columns `sqlite browse unlock` makes a view's pseudo primary key,
/// written `COL[,COL…]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PkColumns(pub Vec<String>);

impl FromStr for PkColumns {
	type Err = Infallible;

	fn from_str(s: &str) -> Result<Self, Infallible> {
		let names = s.split(',').map(str::trim).filter(|s| !s.is_empty());
		Ok(Self(names.map(String::from).collect()))
	}
}

impl fmt::Display for PkColumns {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(&self.0.join(","))
	}
}

impl Arg for PkColumns {}

/// A column tools chord ([`Chord::is_columns`]) named by its id
/// (`clear_filters`, `format_toolbar`, …).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColumnChord(pub Chord);

impl ColumnChord {
	/// Runs it on block `id`, when it applies there.
	#[cfg(native)]
	pub fn run(self, app: &mut Tern, id: u64) -> Result<Settle<Tern>, CommandError> {
		let Self(c) = self;
		if !app
			.stage
			.registered::<crate::view::sqlite::SqliteView>(id)
			.is_some_and(|v| applies(app, v, c))
		{
			return Err(CommandError::Failed(tr!(
				"sqlite.browse_columns.value_can_t_run_now",
				value = stencil_i18n::Arg::display(&(c.label()))
			)));
		}
		chord(app, id, c);
		app.render();
		Ok(Settle::Until { done: super::super::settled, then: super::super::world::SETTLE_MS })
	}
}

impl FromStr for ColumnChord {
	type Err = String;

	fn from_str(s: &str) -> Result<Self, String> {
		Chord::ALL
			.into_iter()
			.find(|c| c.is_columns() && c.id() == s)
			.map(Self)
			.ok_or_else(|| tr!("sqlite.browse_columns.no_column_tools_chord_has_that_id").into_owned())
	}
}

impl fmt::Display for ColumnChord {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.0.id())
	}
}

impl Arg for ColumnChord {}

/// A format toolbar action in a script.
#[derive(Clone, Debug, PartialEq, Grammar)]
pub enum Fmt {
	/// Toggles bold.
	#[op("bold")]
	Bold,
	/// Toggles italic.
	#[op("italic")]
	Italic,
	/// Toggles underline.
	#[op("underline")]
	Underline,
	/// Aligns left.
	#[op("left")]
	Left,
	/// Centers.
	#[op("center")]
	Center,
	/// Aligns right.
	#[op("right")]
	Right,
	/// Justifies.
	#[op("justify")]
	Justify,
	/// Clears the formats.
	#[op("clear")]
	Clear,
	/// Sets the text color (`#rrggbb`; none clears it).
	#[op("fg {color...}")]
	Fg(String),
	/// Sets the background color (`#rrggbb`; none clears it).
	#[op("bg {color...}")]
	Bg(String),
	/// Sets the font family.
	#[op("font {family...}")]
	Font(String),
	/// Sets the font size in points.
	#[op("size {pt}")]
	Size(f32),
}

impl Fmt {
	/// Applies it to the selected cells of block `id`.
	#[cfg(native)]
	fn run(&self, app: &mut Tern, id: u64) {
		use formats::Change;
		match self {
			Self::Bold => formats::chord(app, id, Chord::Bold),
			Self::Italic => formats::chord(app, id, Chord::Italic),
			Self::Underline => formats::chord(app, id, Chord::Underline),
			Self::Left => formats::chord(app, id, Chord::AlignLeft),
			Self::Center => formats::chord(app, id, Chord::AlignCenter),
			Self::Right => formats::chord(app, id, Chord::AlignRight),
			Self::Justify => formats::chord(app, id, Chord::AlignJustify),
			Self::Clear => formats::chord(app, id, Chord::ClearFormat),
			Self::Fg(v) => formats::change(app, id, &Change::Fg(v.clone())),
			Self::Bg(v) => formats::change(app, id, &Change::Bg(v.clone())),
			Self::Font(v) => formats::change(app, id, &Change::Font(v.clone())),
			Self::Size(v) => formats::change(app, id, &Change::Size(*v)),
		}
	}
}

/// A `sqlite browse …` command of the column tools.
#[derive(Clone, Debug, PartialEq, Grammar)]
pub enum Script {
	/// Sets a column filter; no text clears it.
	#[op("sqlite browse filter {col} {text...}")]
	Filter(Col, String),
	/// Sets the global filter; no text clears it.
	#[op("sqlite browse global {text...}")]
	Global(String),
	/// Sorts by a column as a header click does (`add`: a ⌘-click).
	#[op("sqlite browse sort {col} [add]")]
	Sort(Col, bool),
	/// Hides a column.
	#[op("sqlite browse hide {col}")]
	Hide(Col),
	/// Shows every hidden column.
	#[op("sqlite browse show-all")]
	ShowAll,
	/// Shows or hides the rowid column.
	#[op("sqlite browse rowid {on}")]
	Rowid(OnOff),
	/// Unfreezes the columns.
	#[op("sqlite browse freeze off")]
	FreezeOff,
	/// Freezes the columns up to a column.
	#[op("sqlite browse freeze {col}")]
	Freeze(Col),
	/// Sets a column's width in px.
	#[op("sqlite browse width {col} {px}")]
	Width(Col, u16),
	/// Sets a column's display format.
	///
	/// The format is a preset key, `default`, or a custom expression, which
	/// goes through the display format dialog to be vetted.
	#[op("sqlite browse format {col} {format...}")]
	Format(Col, String),
	/// Opens a column's display format dialog.
	#[op("sqlite browse format-dialog {col}")]
	FormatDialog(Col),
	/// Adds a conditional format to a column from a filter text.
	#[op("sqlite browse condformat {col} {filter...}")]
	CondFormat(Col, String),
	/// Opens a column's conditional formats manager.
	#[op("sqlite browse condformats {col}")]
	CondFormats(Col),
	/// Presses the conditional formats manager's Add button.
	#[op("sqlite browse condformats-add")]
	ManagerAdd,
	/// Presses the conditional formats manager's Save button.
	#[op("sqlite browse condformats-save")]
	ManagerSave,
	/// Runs a format toolbar action on the selected cells.
	#[op("sqlite browse fmt {action...}")]
	Fmt(Fmt),
	/// Selects a column.
	#[op("sqlite browse select-col {col}")]
	SelectCol(Col),
	/// Opens the Find column bar and searches for the text.
	#[op("sqlite browse findcol {text...}")]
	FindCol(String),
	/// Steps Find column to the next match.
	#[op("sqlite browse findcol-next")]
	FindNext,
	/// Steps Find column to the previous match.
	#[op("sqlite browse findcol-prev")]
	FindPrev,
	/// Unlocks view editing with a pseudo primary key of the columns.
	#[op("sqlite browse unlock {columns}")]
	Unlock(PkColumns),
	/// Locks view editing again (drops the pseudo primary key).
	#[op("sqlite browse lock")]
	Lock,
	/// Sets the text encoding of the table, or of every table with `all`.
	#[op("sqlite browse encoding [all] {name...}")]
	Encoding(bool, String),
	/// Saves the current filter and sort as a view.
	#[op("sqlite browse saveview {name...}")]
	SaveView(String),
	/// Opens a column's header menu.
	#[op("sqlite browse header-menu {col}")]
	HeaderMenu(Col),
	/// Opens a column's filter menu.
	#[op("sqlite browse filter-menu {col}")]
	FilterMenu(Col),
	/// Opens the filter syntax help.
	#[op("sqlite browse filter-help")]
	FilterHelp,
}

impl Script {
	/// Runs it on block `id`.
	#[cfg(native)]
	pub fn run(&self, app: &mut Tern, id: u64) -> Result<Settle<Tern>, CommandError> {
		let fail = |e: String| CommandError::Failed(e);
		let at = |app: &Tern, c: &Col| c.resolve(app, id).map_err(fail);
		let point = |app: &mut Tern, col: usize| -> Vec2 {
			let grid = app
				.stage
				.registered::<crate::view::sqlite::SqliteView>(id)
				.and_then(super::tab)
				.map(|t| t.grid);
			let root = grid.map(stencil_kit::GridHandle::root);
			let x = grid
				.and_then(|g| g.get(&app.ui))
				.and_then(|g| {
					g.columns()
						.pos(col)
						.and_then(|p| g.columns().x.get(p).copied())
				})
				.unwrap_or(0.0);
			// The grid's px are window px over the block's zoom.
			let z = crate::view::zoom::factor(app);
			root
				.map(|root| app.ui.rect(root).raw())
				.map_or_default(|r| r.origin() + Vec2::new((x + 40.0) * z, 24.0 * z))
		};
		match self {
			Self::Filter(c, text) => {
				let col = at(app, c)?;
				filters::set_filter(app, id, col, text);
			},
			Self::Global(text) => filters::set_global(app, id, text),
			Self::Sort(c, add) => {
				let col = at(app, c)?;
				sort(app, id, col, if *add { Additive::Yes } else { Additive::No });
			},
			Self::Hide(c) => {
				let col = at(app, c)?;
				hide(app, id, Some(col));
			},
			Self::ShowAll => show_all(app, id),
			Self::Rowid(on) => show_rowid(app, id, Some(on.on())),
			Self::FreezeOff => update(app, id, |s| s.frozen_columns = 0),
			Self::Freeze(c) => {
				let col = at(app, c)?;
				update(app, id, |s| s.frozen_columns = col + 1);
			},
			Self::Width(c, px) => {
				let col = at(app, c)?;
				resized(app, id, &[(col, f32::from(*px))]);
				super::requery(app, id);
			},
			Self::Format(c, key) => {
				let col = at(app, c)?;
				let name = filters::column_name(app, id, col)
					.ok_or_else(|| fail(tr!("sqlite.browse_columns.not_a_data_column").into_owned()))?;
				if let Some(expr) = stencil_db::sqlite::format::expr_for(key, &name) {
					let stored = if key == stencil_db::sqlite::format::DEFAULT {
						String::new()
					} else {
						expr
					};
					update(app, id, |s| {
						if stored.is_empty() {
							s.display_formats.remove(&col);
						} else {
							s.display_formats.insert(col, stored);
						}
					});
				} else {
					display::open(app, id, col);
					display::type_custom(app, id, key);
				}
			},
			Self::FormatDialog(c) => {
				let col = at(app, c)?;
				display::open(app, id, col);
			},
			Self::CondFormat(c, filter) => {
				let col = at(app, c)?;
				condformats::add_from_filter(app, id, col, filter);
			},
			Self::CondFormats(c) => {
				let col = at(app, c)?;
				condformats::open(app, id, col);
			},
			Self::ManagerAdd | Self::ManagerSave => {
				let primary = matches!(self, Self::ManagerSave);
				condformats::press(app, id, primary);
			},
			Self::Fmt(action) => action.run(app, id),
			Self::SelectCol(c) => {
				let col = at(app, c)?;
				select_column(app, id, col);
			},
			Self::FindCol(text) => {
				set_finder(app, id, true);
				if let Some(field) = app
					.stage
					.registered::<crate::view::sqlite::SqliteView>(id)
					.map(|v| v.browse.columns.finder.field)
				{
					field.set_value(&mut app.ui, text);
				}
				search(app, id, true, true);
			},
			Self::FindNext => step(app, id, true),
			Self::FindPrev => step(app, id, false),
			Self::Lock => set_pseudo_pk(app, id, &[]),
			Self::Unlock(PkColumns(pk)) if pk.is_empty() => set_pseudo_pk(app, id, &[]),
			Self::Unlock(PkColumns(pk)) => check_pseudo_pk(app, id, pk.clone()),
			Self::Encoding(all, name) => set_encoding(app, id, name, *all),
			Self::SaveView(name) => create_view(app, id, name),
			Self::HeaderMenu(c) => {
				let col = at(app, c)?;
				let Vec2 { x, y } = point(app, col);
				header_menu(app, id, Some(col), x, y);
			},
			Self::FilterMenu(c) => {
				let col = at(app, c)?;
				let Vec2 { x, y } = point(app, col);
				filters::menu(app, id, Some(col), x, y + 32.0);
			},
			Self::FilterHelp => {
				let Vec2 { x, y } = point(app, 1);
				filters::help(app, id, x, y + 32.0);
			},
		}
		app.render();
		Ok(Settle::Until { done: super::super::settled, then: super::super::world::SETTLE_MS })
	}
}

#[cfg(test)]
mod tests {
	use stencil_db::sqlite::{ObjectId, query::Query};

	use super::{Script, find_column, header_sort};

	fn names() -> Vec<String> {
		["_rowid_", "id", "title", "Artist_ID", "year"]
			.map(String::from)
			.to_vec()
	}

	#[test]
	fn column_search_wraps_skips_hidden_and_respects_case() {
		let n = names();
		let none = |_| false;
		assert_eq!(find_column(&n, &none, "i", false, None, true, false), Some(0));
		assert_eq!(find_column(&n, &none, "i", false, Some(2), true, false), Some(3));
		assert_eq!(find_column(&n, &none, "i", false, Some(3), true, false), Some(0), "wraps");
		assert_eq!(find_column(&n, &none, "i", false, Some(1), false, false), Some(0));
		assert_eq!(find_column(&n, &none, "ID", true, None, true, false), Some(3));
		assert_eq!(
			find_column(&n, &none, "id", false, Some(3), true, true),
			Some(3),
			"typing keeps the match"
		);
		assert_eq!(find_column(&n, &|c| c == 0, "_rowid_", false, None, true, false), None);
		assert_eq!(find_column(&n, &none, "", false, None, true, false), None);
	}

	#[test]
	fn sort_marks_number_columns_only_when_several_sort() {
		let mut q = Query::new(ObjectId::new("main", "t"), vec!["a".into(), "b".into()]);
		stencil_db::sqlite::query::click_sort(
			&mut q.order,
			"b",
			stencil_db::sqlite::query::Additive::No,
		);
		let s = header_sort(&q, 2).unwrap();
		assert_eq!((s.descending, s.ordinal), (false, None));
		stencil_db::sqlite::query::click_sort(
			&mut q.order,
			"a",
			stencil_db::sqlite::query::Additive::Yes,
		);
		stencil_db::sqlite::query::click_sort(
			&mut q.order,
			"a",
			stencil_db::sqlite::query::Additive::Yes,
		);
		let a = header_sort(&q, 1).unwrap();
		assert_eq!((a.descending, a.ordinal), (true, Some(2)));
		assert!(header_sort(&q, 0).is_none());
	}

	#[test]
	fn scripts_round_trip() {
		for (line, spelled) in [
			("sqlite browse filter title >5", "sqlite browse filter title >5"),
			("sqlite browse filter 2", "sqlite browse filter 2"),
			("sqlite browse global rock 19", "sqlite browse global \"rock 19\""),
			("sqlite browse sort year add", "sqlite browse sort year add"),
			("sqlite browse rowid off", "sqlite browse rowid off"),
			("sqlite browse freeze off", "sqlite browse freeze off"),
			("sqlite browse freeze year", "sqlite browse freeze year"),
			("sqlite browse width title 180", "sqlite browse width title 180"),
			("sqlite browse format year epoch", "sqlite browse format year epoch"),
			("sqlite browse condformat year >1990", "sqlite browse condformat year >1990"),
			("sqlite browse fmt bg \"#ff0000\"", "sqlite browse fmt bg \"#ff0000\""),
			("sqlite browse fmt bold", "sqlite browse fmt bold"),
			("sqlite browse fmt font Helvetica Neue", "sqlite browse fmt font \"Helvetica Neue\""),
			("sqlite browse unlock id,title", "sqlite browse unlock id,title"),
			("sqlite browse lock", "sqlite browse lock"),
			("sqlite browse encoding all windows-1252", "sqlite browse encoding all windows-1252"),
			("sqlite browse findcol-prev", "sqlite browse findcol-prev"),
		] {
			let script: Script = line.parse().unwrap_or_else(|e| panic!("{line}: {e}"));
			assert_eq!(script.to_string(), spelled, "{line}");
			assert_eq!(spelled.parse::<Script>(), Ok(script), "{spelled}");
		}
	}
}
