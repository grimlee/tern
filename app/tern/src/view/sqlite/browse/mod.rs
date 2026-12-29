//! The Browse Data area (DB4S's second tab): one table's or view's rows
//! in a grid, filtered and sorted, edited in place.
//!
//! Layout, top to bottom: the Data Browser tabs (once there are two), the
//! toolbar (table picker with ⌃⇞/⌃⇟ to step through tables, Refresh, New
//! Record ▾, Delete, Find, the column tools), the column bar (format
//! toolbar, find column), the find bar, the grid, and the foot (page
//! buttons, the record label `1 – 50 of 3,201`, Go to row, the selection's
//! statistics).
//!
//! Each tab owns a kit grid ([`GridHandle`]) reading the tab itself (its
//! lazy [`model::QueryModel`], query and editing shape, through [`TabRows`])
//! and reporting to [`grid_event`]; the table's browse settings in the
//! block's project are the truth: when they change, [`sync`] rebuilds
//! the query (sort, filters, formats, pseudo key, encoding) or the grid's
//! layout (widths, hidden, frozen, rowid column). Grid column 0 is the
//! rowid column (hidden unless shown), column `c ≥ 1` is the query's
//! column `c − 1`, as DB4S numbers them in its settings.
//!
//! Modules: [`model`] (the lazy query model, shared with Execute SQL's
//! results), [`edit`] (inline edits, foreign-key and completion lists,
//! NULL, paste and drop writes), [`records`] (new, insert, delete,
//! duplicate), [`clipboard`] (copy and paste formats), [`find`] (find &
//! replace in the grid).

pub mod clipboard;
pub mod columns;
pub mod condformats;
pub mod display;
pub mod edit;
pub mod filters;
pub mod find;
pub mod formats;
pub mod model;
pub mod records;

use std::{
	borrow::Cow,
	cell::{Ref, RefCell, RefMut},
	fmt::{self, Write as _},
	ops::Range,
	rc::{Rc, Weak},
	str::FromStr,
};

use stencil_db::sqlite::{
	Class, ObjectId, Value,
	conn::EditColumn,
	project::{BrowseSettings, BrowseTab, Project},
	query::Query,
	schema::{Relation, Schema},
};
#[cfg(native)]
use stencil_harness::{CommandError, Settle};
use stencil_i18n::tr;
use stencil_kit::{
	Dialog, DialogHandle, DialogSize, Empty, FieldAction, FieldHandle, MenuItem, PageAction, Pager,
	Select, SelectAction, SelectHandle, SelectMode, SelectOption, Tabs, TabsAction, TextField,
	ToastLevel, Toolbar,
	grid::{
		Cell, CellKind, CellStyle, EditMode, Grid, GridData, GridEvent, GridHandle, GridModel,
		GridSelection, Header, MenuTarget, Pos,
		table::{ColumnDef, CopyMode, TableSource},
	},
};
use stencil_ui::{
	AttrValue, Document, EventKind, NodeId, PointerButton, RetainedComponent, Tag, VarValue,
	css::Length, ui,
};
use stencil_window::grammar::{Arg, Grammar};
use tern_icons::Icon;

use self::model::{Display, QueryModel, RowCount, Source};
use super::{
	SqliteView, cell, dialogs, font_px,
	grid::{Presentation, SharedLook},
	plot,
};
use crate::{
	session::{Pane, sqlite::SqliteBlock},
	settings::sqlite::{CellColors, SqliteSettings},
	view::{
		Tern,
		keymap::{self, sqlite::browse::Key as Chord},
		menus,
	},
};

/// One column of the browsed relation as editing needs it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ColumnMeta {
	/// Its name.
	pub name:      String,
	/// How an edit types its text ([`stencil_db::sqlite::conn::coerce_edit`]).
	pub edit:      Option<EditColumn>,
	/// Its storage class by affinity (numbers right-align).
	pub affinity:  Option<Class>,
	/// A generated column (never written).
	pub generated: bool,
	/// `NOT NULL`.
	pub not_null:  bool,
	/// Part of the primary key.
	pub pk:        bool,
	/// The table and column it references (the FK dropdown and jump).
	pub fk:        Option<(ObjectId, String)>,
}

/// The browsed relation's shape for editing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Meta {
	/// Its columns, in query order.
	pub columns:       Vec<ColumnMeta>,
	/// A view (editable only with a pseudo primary key).
	pub is_view:       bool,
	/// Rows can change through it (a table, or a view with a pseudo key).
	pub editable:      bool,
	/// The view's pseudo primary key (empty for tables).
	pub pseudo_pk:     Vec<String>,
	/// The rowid column may show (tables with a rowid).
	pub rowid_allowed: bool,
	/// The single integer primary key that is the rowid (edits to it move
	/// the row's identity).
	pub rowid_alias:   Option<usize>,
}

impl Meta {
	/// Grid column `col`'s metadata (`None` for the rowid column).
	pub fn column(&self, col: usize) -> Option<&ColumnMeta> {
		col.checked_sub(1).and_then(|c| self.columns.get(c))
	}
}

/// State card shown over the browse grid when there are no rows or an error.
#[derive(Clone, Default, PartialEq, Eq)]
enum BrowseStateKind {
	#[default]
	None,
	Empty {
		title: String,
		sub:   String,
	},
	Error {
		message: String,
	},
}

/// The persisted query settings and column metadata of a Browse table.
struct BrowseSource<'a> {
	app: &'a mut Tern,
	id:  u64,
}

impl TableSource for BrowseSource<'_> {
	type Clipboard = clipboard::Clip;
	type Query = BrowseSettings;
	type Selection = GridSelection;

	fn query(&self) -> BrowseSettings {
		let Some(tab) = self
			.app
			.stage
			.registered::<crate::view::sqlite::SqliteView>(self.id)
			.and_then(tab)
		else {
			return BrowseSettings::default();
		};
		super::block_of(&self.app.session, self.id)
			.and_then(|block| block.project.settings(&tab.table))
			.cloned()
			.unwrap_or_default()
	}

	fn submit(&mut self, query: BrowseSettings) {
		let Some(table) = self
			.app
			.stage
			.registered::<crate::view::sqlite::SqliteView>(self.id)
			.and_then(tab)
			.map(|t| t.table.clone())
		else {
			return;
		};
		self.app.session.update_sqlite_project(self.id, |project| {
			*project.settings_mut(&table) = query;
		});
		requery(self.app, self.id);
	}

	fn header_menu(&mut self, col: usize, at: stencil_math::Vec2) {
		columns::header_menu(self.app, self.id, Some(col), at.x, at.y);
	}

	fn copy(&self, selection: &GridSelection, mode: CopyMode) -> Option<clipboard::Clip> {
		let view = self
			.app
			.stage
			.registered::<crate::view::sqlite::SqliteView>(self.id)?;
		let tab = view.browse.tab()?;
		let grid = tab.grid.get(&self.app.ui)?;
		let picked = clipboard::pick(selection, |col| grid.is_hidden(col))?;
		let prefs = &self.app.session.settings.sqlite;
		let look = view.browse.look.borrow();
		let source = edit::CopySource {
			tab:     &tab,
			display: &look.display,
			colors:  &look.colors,
			font:    (prefs.browse_font.as_str(), prefs.browse_font_size),
		};
		if mode == CopyMode::CsvWithHeaders {
			use clipboard::Source as _;
			let names: Vec<_> = picked.cols.iter().map(|&col| source.name(col)).collect();
			let headers: Vec<_> = names.iter().map(|name| name.as_ref()).collect();
			let rows: Vec<Vec<String>> = picked
				.rows
				.iter()
				.map(|&row| {
					picked
						.cols
						.iter()
						.map(|&col| {
							picked
								.contains(row, col)
								.then(|| source.value(row, col))
								.flatten()
								.filter(|value| !value.is_null() && !source.is_binary(value))
								.map_or_else(String::new, |value| value.text().into_owned())
						})
						.collect()
				})
				.collect();
			let fields: Vec<Vec<&str>> = rows
				.iter()
				.map(|row| row.iter().map(String::as_str).collect())
				.collect();
			let mut clip =
				clipboard::copy(&picked, &source, clipboard::Copy::Headers, Some(&tab.table));
			clip.text = stencil_kit::grid::table::delimited(
				Some(&headers),
				fields.iter().map(Vec::as_slice),
				',',
			);
			return Some(clip);
		}
		let mode = match mode {
			CopyMode::Tsv => clipboard::Copy::Plain,
			CopyMode::TsvWithHeaders => clipboard::Copy::Headers,
			CopyMode::SqlInsert => clipboard::Copy::Sql,
			CopyMode::CsvWithHeaders => unreachable!(),
		};
		Some(clipboard::copy(&picked, &source, mode, Some(&tab.table)))
	}

	fn columns(&self) -> Vec<ColumnDef> {
		let Some(tab) = self
			.app
			.stage
			.registered::<crate::view::sqlite::SqliteView>(self.id)
			.and_then(tab)
		else {
			return Vec::new();
		};
		let Some(grid) = tab.grid.get(&self.app.ui) else {
			return Vec::new();
		};
		std::iter::once(tab.query.rowid_header())
			.chain(tab.query.columns.iter().cloned())
			.enumerate()
			.map(|(col, name)| ColumnDef {
				name,
				sortable: true,
				filterable: col != 0 || tab.query.rowid.len() == 1,
				menu: true,
				hidden: grid.is_hidden(col),
				frozen: col < tab.settings.frozen_columns,
				..ColumnDef::default()
			})
			.collect()
	}
}

/// One Data Browser tab: a table in its own grid.
pub struct Tab {
	/// Its grid slot (stable while the tab lives).
	pub uid:      u32,
	/// Project identity, independent of the dock's position in the strip.
	dock_id:      u32,
	/// The browsed table or view.
	pub table:    ObjectId,
	/// The query its settings build.
	pub query:    Query,
	/// Its rows.
	pub model:    QueryModel,
	/// Its grid, reading this tab ([`TabRows`]).
	pub grid:     GridHandle,
	/// The browse settings last applied.
	pub settings: BrowseSettings,
	/// The relation's editing shape.
	pub meta:     Meta,
	/// Its conditional and row formats, compiled.
	pub styles:   formats::Styles,
	/// The schema and data versions its rows are from.
	seen:         (u64, u64),
	/// The LIKE escape used by this tab's filters and conditional formats.
	escape:       Option<char>,
	/// The model version the grid last showed.
	model_seq:    u64,
	/// Columns were fitted on their first look.
	fitted:       bool,
	/// Select this record once it shows (after an insert or a jump).
	focus:        Option<Value>,
	/// A confirmed select-all waits for the entire selected result, not just a prefix.
	select_when_loaded: Option<u64>,
	/// The selection the statistics are of.
	stats_sel:    Option<GridSelection>,
	/// The statistics text.
	stats:        String,
	/// The table is gone from the schema.
	missing:      bool,
	/// The cell font (family, pt) last applied to its grid.
	font:         Option<(String, u8)>,
}

/// The Browse Data area.
pub struct BrowseView {
	/// `.sq-area.sq-browse` (`BrowsePane`).
	pub root:           NodeId,
	/// The table picker.
	picker:             SelectHandle<ObjectId>,
	/// The bindings last shown by the table picker.
	shortcuts:          keymap::Revision,
	/// The column tools (filters, sorting, columns, formats).
	pub columns:        columns::ColumnsView,
	/// The find & replace bar.
	pub(crate) find:    find::FindBar,
	/// Go to row.
	goto:               stencil_kit::FieldHandle,
	/// The tabs, parallel to the project's browse tabs; each shared with
	/// its grid's source.
	pub tabs:           Vec<Rc<RefCell<Tab>>>,
	/// The current tab.
	pub current:        usize,
	/// The next tab uid.
	next_uid:           u32,
	/// How cells read and look (shared with the grids, and the Execute
	/// results').
	pub look:           SharedLook,
	/// The complete threshold (statistics and completion lists).
	threshold:          usize,
	/// Record jobs in flight.
	pub(crate) jobs:    Vec<records::Job>,
	/// The internal copy buffer: the text written with it, and the values.
	pub(crate) clip:    Option<clipboard::Clip>,
	/// The inline editor's extras (FK list, completion).
	pub(crate) editing: Option<edit::Editing>,
	/// Rows adjust to their contents (taller, wrapped).
	adjust_rows:        bool,
	/// The rename dialog.
	rename:             Option<(DialogHandle, FieldHandle)>,
}

impl BrowseView {
	/// Cancel background pages and pending full-selection requests when
	/// leaving Browse or starting foreground SQL. Never cancel edits.
	pub(super) fn yield_reads(&mut self, db: &dyn stencil_db::sqlite::ops::Engine) {
		for tab in &self.tabs {
			let mut tab = tab.borrow_mut();
			tab.select_when_loaded = None;
			tab.model.yield_reads(db);
		}
	}

	/// The table picker mounts once, outside the toolbar's retained patch.
	fn sync_shortcuts(&mut self, ui: &mut Document) {
		let current = keymap::revision();
		if self.shortcuts == current {
			return;
		}
		self.shortcuts = current;
		let mut title = tr!("sqlite.browse.table_or_view_to_browse").into_owned();
		let mut separator = "  ";
		for chord in [Chord::PreviousTable, Chord::NextTable] {
			let label = keys(chord);
			if !label.is_empty() {
				title.push_str(separator);
				title.push_str(&label);
				separator = " ";
			}
		}
		ui.set_attr(self.picker.root(), "title", title);
	}

	fn parts<'a>(&self, doc: &'a Document) -> &'a BrowsePaneState {
		doc.component_state::<BrowsePane>(self.root)
			.expect("mounted data browser")
	}

	pub(super) fn body(&self, doc: &Document) -> NodeId {
		self.parts(doc).body
	}

	/// Whether it waits for a job of its own (pages, counts, records).
	pub fn busy(&self) -> bool {
		!self.jobs.is_empty()
			|| self.find.busy()
			|| self.columns.busy()
			|| self.tabs.iter().any(|t| {
				let t = t.borrow();
				t.model.busy() || t.styles.busy()
			})
	}

	/// The current tab.
	pub fn tab(&self) -> Option<Ref<'_, Tab>> {
		self.tabs.get(self.current).map(|t| t.borrow())
	}

	/// The current tab, mutably (its grid can't read it meanwhile: lend
	/// the grid [`Cells`] over it with [`GridHandle::with_model`]).
	pub fn tab_mut(&mut self) -> Option<RefMut<'_, Tab>> {
		self.tabs.get(self.current).map(|t| t.borrow_mut())
	}
}

/// Block view `view`'s current Browse Data tab.
pub fn tab(view: &SqliteView) -> Option<Ref<'_, Tab>> {
	view.browse.tab()
}

/// Block view `view`'s current Browse Data tab, mutably.
pub fn tab_mut(view: &mut SqliteView) -> Option<RefMut<'_, Tab>> {
	view.browse.tab_mut()
}

fn keys(chord: Chord) -> String {
	keymap::shown_label(&keymap::Action::Sqlite(keymap::SqliteChord::Browse(chord)))
}

/// A chord's tooltip: its label and keys (`Refresh  F5`).
fn title(chord: Chord) -> String {
	let keys = keys(chord);
	if keys.is_empty() {
		chord.label().into_owned()
	} else {
		format!("{}  {keys}", chord.label())
	}
}

/// A menu row running `chord` on block `id`, with its keys.
fn chord_item(id: u64, chord: Chord, icon: Option<Icon>, disabled: bool) -> MenuItem {
	let caps = keymap::shown_caps(&keymap::Action::Sqlite(keymap::SqliteChord::Browse(chord)));
	let mut item = MenuItem::new(chord.label())
		.sub(crate::view::menus::chord(&caps))
		.disabled(disabled)
		.on_click(move |doc: &mut Document| crate::view::defer(doc, move |app| run(app, id, chord)));
	if let Some(icon) = icon {
		item = item.lead(icon);
	}
	item
}

#[derive(Clone, Default)]
struct BrowsePaneProps {
	tabs:       Vec<(u32, String)>,
	current:    Option<u32>,
	can_new:    bool,
	can_del:    bool,
	can_nav:    bool,
	stats:      String,
	state_kind: BrowseStateKind,
}

#[derive(Default)]
struct BrowsePaneState {
	props:     BrowsePaneProps,
	picker:    NodeId,
	col_tools: NodeId,
	col_bar:   NodeId,
	find:      NodeId,
	body:      NodeId,
	pager:     NodeId,
}

#[derive(Clone, Copy)]
enum TabAction {
	Select,
	Close,
	Rename,
	Menu(f32, f32),
}

#[derive(Clone, Copy)]
enum BrowseAct {
	Chord(Chord),
	NewMenu(NodeId),
	FindOpen(bool),
	Tab(u32, TabAction),
	FollowViewport(u32),
	ScriptMenu { row: usize, col: usize, header: bool, x: f32, y: f32 },
}

struct BrowsePane;

impl RetainedComponent for BrowsePane {
	type Action = BrowseAct;
	type Props<'a> = BrowsePaneProps;
	type State = BrowsePaneState;

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Section);
		doc.add_classes(root, "sq-area sq-browse");
		doc.append(parent, root);
		(root, BrowsePaneState { props, ..Default::default() })
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut Self::State, props: Self::Props<'_>) {
		state.props = props;
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut Self::State) {
		let p = &state.props;
		let fresh = state.body == NodeId::default();
		let mut bar = NodeId::default();
		let mut tabs = NodeId::default();
		let mut error: Option<NodeId> = None;
		let tabs_props = Tabs::<()>::default()
			.class("sq-br-tabs")
			.tab_class("sq-br-tab")
			.label(tr!("sqlite.browse.data_browsers"))
			.tabs(
				p.tabs
					.iter()
					.map(|(uid, title)| {
						stencil_kit::Tab::new(uid.to_string(), title)
							.icon(Icon::Grid)
							.label_slot()
							.closable()
					})
					.collect(),
			)
			.selected(p.current.map_or_default(|uid| uid.to_string()));
		let has_tabs = p.tabs.len() > 1;
		let can_new = p.can_new;
		let can_del = p.can_del;
		let state_kind = p.state_kind.clone();
		let state_on = !matches!(state_kind, BrowseStateKind::None);

		ui!(patch doc, root =>
			<section class="sq-area sq-browse" aria-label={tr!("sqlite.browse.browse_data").into_owned()}>
				<Tabs ref={&mut tabs} props={tabs_props}
					class:on={has_tabs}
					on:action={move |doc, _, act: &TabsAction| {
						match act {
							TabsAction::Select(value) => {
								if let Ok(i) = value.parse() {
									doc.emit(root, BrowseAct::Tab(i, TabAction::Select));
								}
							},
							TabsAction::Close(value) => {
								if let Ok(i) = value.parse() {
									doc.emit(root, BrowseAct::Tab(i, TabAction::Close));
								}
							},
						}
						true
					}}
					on:dblclick={move |doc, ev| {
						if let Some(btn) = doc.closest(ev.target, "[data-m]")
							&& let Some(v) = doc.attr(btn, "data-m").and_then(AttrValue::text)
							&& let Ok(i) = v.parse()
						{
							doc.emit(root, BrowseAct::Tab(i, TabAction::Rename));
						}
					}}
					on:pointerdown={move |doc, ev| {
						if ev.button == PointerButton::Secondary
							&& let Some(btn) = doc.closest(ev.target, "[data-m]")
							&& let Some(v) = doc.attr(btn, "data-m").and_then(AttrValue::text)
							&& let Ok(i) = v.parse()
						{
							ev.stop();
							doc.emit(root, BrowseAct::Tab(i, TabAction::Menu(ev.x, ev.y)));
						}
					}}/>
				<div ref={&mut bar} class="sq-br-bar sq-hbs" role="toolbar"
					aria-label={tr!("sqlite.browse.browse_data").into_owned()}>
					<span ref={&mut state.picker} class="sq-br-picker"/>
					<button class="icon-btn sq-hb"
						aria-label={tr!("sqlite.browse.refresh").into_owned()}
						title={title(Chord::Refresh)}
						on:click={BrowseAct::Chord(Chord::Refresh)}><i:repeat/></button>
					<button class="icon-btn sq-hb"
						aria-label={tr!("sqlite.browse.new_data_browser").into_owned()}
						title={title(Chord::NewTab)}
						on:click={BrowseAct::Chord(Chord::NewTab)}><i:plus/></button>
					<span class="sq-div"/>
					<button class="btn sm quiet sq-br-new"
						disabled={(!can_new).then_some("")}
						title={title(Chord::NewRecord)}
						on:click={BrowseAct::Chord(Chord::NewRecord)}>
						<i:file-plus/><span class="lbl">{tr!("sqlite.browse.new_record")}</span>
					</button>
					<button class="icon-btn sq-hb sq-br-more"
						aria-label={tr!("sqlite.browse.new_record_options").into_owned()}
						title={tr!("sqlite.browse.new_record_insert_values").into_owned()}
						on:click={move |doc, ev| doc.emit(ev.current, BrowseAct::NewMenu(ev.current))}><i:chev/></button>
					<button class="icon-btn sq-hb"
						disabled={(!can_del).then_some("")}
						aria-label={tr!("sqlite.browse.delete_records").into_owned()}
						title={title(Chord::DeleteRecords)}
						on:click={BrowseAct::Chord(Chord::DeleteRecords)}><i:trash/></button>
					<span class="sq-div"/>
					<button class="icon-btn sq-hb"
						aria-label={tr!("sqlite.browse.find").into_owned()}
						title={title(Chord::Find)}
						on:click={BrowseAct::FindOpen(false)}><i:search/></button>
					<button class="icon-btn sq-hb"
						aria-label={tr!("sqlite.browse.find_and_replace").into_owned()}
						title={title(Chord::Replace)}
						on:click={BrowseAct::FindOpen(true)}><i:swap/></button>
					<span ref={&mut state.col_tools} class="sq-br-coltools"/>
				</div>
				<div ref={&mut state.col_bar} class="sq-br-colbar"/>
				<div ref={&mut state.find} class="sq-br-find"/>
				<div ref={&mut state.body} class="sq-br-body">
					<div class="sq-br-state" class:on={state_on}>
						match state_kind {
							BrowseStateKind::None => {},
							BrowseStateKind::Empty { title: t, sub } => {
								<Empty props={Empty::default()
									.icon(Icon::Grid)
									.title(t)
									.body(sub)
									.skin(stencil_kit::EmptySkin {
										root:  "sq-empty",
										icon:  "sq-ring",
										title: "sq-empty-t",
										body:  "sq-empty-s",
										..Default::default()
									})}/>
							},
							BrowseStateKind::Error { message } => {
								<Empty ref={&mut error} props={Empty::default()
									.icon(Icon::Warn)
									.title(tr!("sqlite.browse.sqlite_couldn_t_read_the_rows"))
									.kind(stencil_kit::EmptyKind::Error)
									.skin(stencil_kit::EmptySkin {
										root:  "sq-empty",
										icon:  "sq-ring",
										title: "sq-empty-t",
										..Default::default()
									})} class="sq-br-error">
									<div>
										<pre class="sq-br-msg">{message}</pre>
										<div class="sq-empty-s">{tr!("sqlite.browse.check_the_filters_and_display_formats_then")}</div>
									</div>
								</Empty>
							},
						}
					</div>
				</div>
				<Pager ref={&mut state.pager} memo={0u8} props={Pager::<()>::default()
					.class("sq-br-foot")
					.icons(Icon::Rewind, Icon::Back, Icon::ChevR, Icon::FrameNext)}/>
			</section>
		);
		if fresh {
			Toolbar::attach(doc, bar);
			// The close affordance follows the enclosing tab's hover and focus.
			doc.attach_component_sheets(tabs, "tabs", [&super::BROWSE]);
			doc.set_attr(state.find, "hidden", true);
		}
		if let Some(error) = error {
			doc.attach_component_sheets(error, "empty", [&super::SHEET, &super::BROWSE]);
		}
		let pager = Pager::<()>::handle(doc, state.pager).expect("mounted browse pager");
		doc.set_text(pager.stats, &p.stats);
		doc.toggle_class(pager.root, "has-stats", !p.stats.is_empty());
		doc.toggle_class(pager.root, "can-nav", p.can_nav);
		for node in pager.nav {
			doc.set_attr(node, "disabled", !p.can_nav);
		}
	}
}

/// Mounts block `id`'s Browse Data area into `parent`.
pub fn mount(ui: &mut Document, parent: NodeId, id: u64) -> BrowseView {
	let root = ui.mount_component::<BrowsePane>(parent, BrowsePaneProps::default());
	ui.on_action(root, move |doc, act: &BrowseAct| {
		let act = *act;
		crate::view::defer(doc, move |app| match act {
			BrowseAct::Chord(c) => run(app, id, c),
			BrowseAct::NewMenu(anchor) => records::new_menu(app, id, anchor),
			BrowseAct::FindOpen(replace) => find::open(app, id, replace),
			BrowseAct::Tab(uid, action) => {
				let Some(i) = app
					.stage
					.registered::<SqliteView>(id)
					.and_then(|v| v.browse.tabs.iter().position(|tab| tab.borrow().uid == uid))
				else {
					return;
				};
				match action {
					TabAction::Select => set_current(app, id, i),
					TabAction::Close => close_tab(app, id, i),
					TabAction::Rename => rename_tab(app, id, i),
					TabAction::Menu(x, y) => tab_menu(app, id, i, x, y),
				}
			},
			BrowseAct::FollowViewport(uid) => follow_viewport(app, id, uid),
			BrowseAct::ScriptMenu { row, col, header, x, y } => {
				if header {
					record_menu(app, id, row, x, y);
				} else {
					cell_menu(app, id, Pos::new(row, col), x, y);
				}
			},
		});
		true
	});

	let slots = ui
		.component_state::<BrowsePane>(root)
		.expect("mounted data browser");
	let (picker_host, col_tools, col_bar) = (slots.picker, slots.col_tools, slots.col_bar);
	let (find_host, pager_root) = (slots.find, slots.pager);
	ui.on_action::<PageAction>(pager_root, move |doc, action| {
		let action = *action;
		crate::view::defer(doc, move |app| {
			let chord = match action {
				PageAction::First => Chord::FirstPage,
				PageAction::Previous => Chord::PreviousPage,
				PageAction::Next => Chord::NextPage,
				PageAction::Last => Chord::LastPage,
				// A footer pager has no "show more" row.
				PageAction::More => return,
				PageAction::Page(index) => {
					let grid = app
						.stage
						.registered::<crate::view::sqlite::SqliteView>(id)
						.and_then(tab)
						.map(|t| t.grid);
					if let Some(grid) = grid.and_then(|g| g.get(&app.ui)) {
						let size = grid.visible_rows().len().saturating_sub(1).max(1);
						goto_row(app, id, index.saturating_mul(size));
					}
					return;
				},
			};
			run(app, id, chord);
		});
		true
	});
	let pager = Pager::<()>::handle(ui, pager_root).expect("mounted browse pager");
	ui.set_attr(pager.label, "part", "label");
	ui.set_attr(pager.goto, "part", "goto");
	ui.set_attr(pager.stats, "part", "stats");
	ui.watch_context::<(Option<RecordRange>, u64)>(pager.label, |doc, label| {
		let text = doc
			.context::<(Option<RecordRange>, u64)>(label)
			.and_then(|(range, _)| *range)
			.map_or_default(RecordRange::label);
		doc.set_text(label, &text);
	});
	for (node, chord) in [
		(pager.nav[0], Chord::FirstPage),
		(pager.nav[1], Chord::PreviousPage),
		(pager.nav[2], Chord::NextPage),
		(pager.nav[3], Chord::LastPage),
	] {
		ui.set_attr(node, "title", title(chord));
		if let Some(&icon) = ui.children(node).first() {
			ui.set_attr(icon, "part", "nav-icon");
		}
	}
	let picker = Select::<ObjectId>::default()
		.placeholder(tr!("sqlite.browse.pick_a_table"))
		.label(tr!("sqlite.browse.table"))
		.sm(true)
		.mount_in(ui, picker_host);
	ui.on_action::<SelectAction>(picker.root(), move |doc, _| {
		if let Some(table) = picker.value(doc) {
			crate::view::defer(doc, move |app| show_table(app, id, &table));
		}
		true
	});
	let goto = TextField::<()>::default()
		.claim_submit(true)
		.placeholder(tr!("sqlite.browse.go_to_row"))
		.sm(true)
		.render(ui, pager.goto);
	ui.set_attr(goto.root, "part", "field");
	ui.on_action::<FieldAction>(goto.root, move |doc, act| {
		if let FieldAction::Submit(text) = act {
			let text = text.clone();
			crate::view::defer(doc, move |app| goto_text(app, id, &text));
		}
		true
	});
	ui.set_attr(goto.input, "aria-label", tr!("sqlite.browse.go_to_row"));
	ui.set_attr(goto.input, "spellcheck", "false");
	let find = find::mount(ui, find_host, id);
	let mut browse = BrowseView {
		root,
		picker,
		shortcuts: keymap::Revision::default(),
		columns: columns::mount(ui, col_tools, col_bar, id),
		find,
		goto,
		tabs: Vec::new(),
		current: 0,
		next_uid: 0,
		look: Rc::new(RefCell::new(Presentation::default())),
		threshold: 1000,
		jobs: Vec::new(),
		clip: None,
		editing: None,
		adjust_rows: false,
		rename: None,
	};
	browse.sync_shortcuts(ui);
	browse
}

/// The LIKE escape the settings ask for (DB4S `filter_escape`).
pub fn escape(settings: &SqliteSettings) -> Option<char> {
	settings.filter_escape.chars().next()
}

/// A settings color pair as a cell style (`None`: the theme's).
fn style_of(colors: &CellColors) -> Option<CellStyle> {
	let parse = |c: &Option<String>| {
		c.as_deref()
			.and_then(stencil_ui::color::Rgba8::parse_hex)
			.map(stencil_ui::color::Rgba::from)
	};
	let (fg, bg) = (parse(&colors.fg), parse(&colors.bg));
	(fg.is_some() || bg.is_some()).then(|| CellStyle { fg, bg, ..CellStyle::default() })
}

/// The tabs the project asks for: its browse tabs, or one showing the
/// first table (a database opened without a project).
fn wanted(project: &Project, schema: &Schema) -> Vec<BrowseTab> {
	if project.browse_tabs.is_empty() {
		schema
			.browsables()
			.into_iter()
			.next()
			.map(|table| BrowseTab {
				title: table.to_string(),
				custom_title: false,
				dock_id: 1,
				table,
			})
			.into_iter()
			.collect()
	} else {
		project.browse_tabs.clone()
	}
}

/// The query and editing shape of `table` under `settings`; filter
/// operands are encoded through `encoding` (the table's text encoding).
fn build(
	schema: &Schema,
	table: &ObjectId,
	settings: &BrowseSettings,
	escape: Option<char>,
	encoding: Option<&'static encoding_rs::Encoding>,
) -> Option<(Query, Meta)> {
	let relation = schema.relation(table)?;
	let mut query = Query::for_relation(table.clone(), relation);
	query.apply_settings(settings, escape, encoding);
	let meta = meta_of(schema, table, relation, &query);
	Some((query, meta))
}

/// The editing shape of `relation` browsed through `query`.
fn meta_of(schema: &Schema, table: &ObjectId, relation: Relation<'_>, query: &Query) -> Meta {
	let as_table = relation.as_table();
	let class_of = |f: &stencil_db::sqlite::schema::Field| {
		if f.is_integer() {
			Some(Class::Integer)
		} else if f.is_real() || f.is_numeric() {
			Some(Class::Real)
		} else {
			None
		}
	};
	let columns = relation
		.fields()
		.iter()
		.map(|f| {
			let fk = as_table.and_then(|t| t.foreign_key_for(&f.name)).map(|fk| {
				let target = schema.object_id(&table.schema, &fk.table);
				let column = fk.target_columns.first().cloned().unwrap_or_else(|| {
					schema
						.table(&target)
						.and_then(|t| {
							t.primary_key_columns()
								.first()
								.map(|c| c.name_or_expr.clone())
						})
						.unwrap_or_else(|| String::from("rowid"))
				});
				(target, column)
			});
			ColumnMeta {
				name: f.name.clone(),
				edit: Some(match as_table {
					Some(t) => EditColumn::of(t, f),
					None => {
						EditColumn { class: class_of(f).unwrap_or(Class::Text), integer_pk: false }
					},
				}),
				affinity: class_of(f),
				generated: f.generated.is_some(),
				not_null: f.is_not_null(),
				pk: as_table.is_some_and(|t| t.is_pk(&f.name)),
				fk,
			}
		})
		.collect::<Vec<_>>();
	let rowid_alias =
		as_table
			.filter(|t| !t.without_rowid)
			.and_then(|t| match t.primary_key_columns() {
				[one] if !one.is_expr => {
					let i = t.field_index(&one.name_or_expr)?;
					t.fields[i].is_integer().then_some(i)
				},
				_ => None,
			});
	Meta {
		columns,
		is_view: relation.is_view(),
		// Virtual tables are editable as SQLite lets them be (a read-only
		// module refuses with its own message), as in DB4S.
		editable: query.is_editable(),
		pseudo_pk: if relation.is_view() && query.has_custom_rowid() {
			query.rowid.clone()
		} else {
			Vec::new()
		},
		rowid_allowed: !table.is_duckdb() && as_table.is_some_and(|t| !t.without_rowid),
		rowid_alias,
	}
}

/// The settings fields that change the query.
fn query_key(s: &BrowseSettings) -> impl PartialEq + '_ {
	(&s.sort, &s.filters, &s.global_filters, &s.display_formats, &s.unlock_view_pk, &s.encoding)
}

/// The settings fields that change the grid's layout.
fn layout_key(s: &BrowseSettings) -> impl PartialEq + '_ {
	(&s.column_widths, &s.hidden_columns, s.show_rowid, s.frozen_columns)
}

/// A table's text encoding (DB4S `setEncoding`): its own setting, else
/// the project's default one (`None`: UTF-8 as SQLite stores it).
fn encoding_of(
	settings: &BrowseSettings,
	project: &Project,
) -> Option<&'static encoding_rs::Encoding> {
	let label = if settings.encoding.trim().is_empty() {
		&project.default_encoding
	} else {
		&settings.encoding
	};
	encoding_rs::Encoding::for_label(label.trim().as_bytes())
}

/// The model source `query` pages through: text decodes through the
/// query's encoding ([`encoding_of`]).
fn source_of(query: &Query, meta: &Meta, prefs: &SqliteSettings) -> Source {
	let mut source = Source::new(query.select_sql(true), prefs);
	source.count_sql = Some(query.count_sql());
	source.whole = query.whole().cloned();
	source.offset = 1;
	source.encoding = query.encoding;
	source.affinity = meta
		.columns
		.iter()
		.map(|c| {
			if query.formats.contains_key(&c.name) {
				None
			} else {
				c.affinity
			}
		})
		.collect();
	source
}

/// The grid model of one tab, borrowed for a call.
pub(crate) struct Cells<'a> {
	/// The rows.
	pub model:    &'a QueryModel,
	/// The query (columns, formats, sort).
	pub query:    &'a Query,
	/// The editing shape.
	pub meta:     &'a Meta,
	/// Conditional and row formats.
	pub styles:   &'a formats::Styles,
	/// How cells read.
	pub display:  &'a Display,
	/// Settings colors: regular, NULL, binary, formatted.
	pub colors:   &'a [Option<CellStyle>; 4],
	/// Cells may change (writable, an editable relation, rows counted).
	pub editable: bool,
	/// The phone's tint of cells with unwritten edits.
	pub tint:     Option<&'a super::phone::Tint>,
}

impl<'a> Cells<'a> {
	/// Tab `tab` as its grid reads it through the area's `look`.
	pub(crate) fn new(tab: &'a Tab, look: &'a Presentation) -> Self {
		Self {
			model:    &tab.model,
			query:    &tab.query,
			meta:     &tab.meta,
			styles:   &tab.styles,
			display:  &look.display,
			colors:   &look.colors,
			editable: editable(look.writable, tab),
			tint:     look.tint.as_ref(),
		}
	}
}

/// A tab's grid source: the tab itself (its rows, query, editing shape and
/// formats) and the area's presentation, read on each grid event. A closed
/// tab, or one the app is changing, is disconnected.
pub(crate) struct TabRows {
	/// The tab.
	tab:  Weak<RefCell<Tab>>,
	/// The area's presentation.
	look: SharedLook,
}

impl GridData for TabRows {
	fn with_model(&self, f: &mut dyn FnMut(&dyn GridModel)) -> bool {
		let Some(tab) = self.tab.upgrade() else {
			return false;
		};
		let (Ok(tab), Ok(look)) = (tab.try_borrow(), self.look.try_borrow()) else {
			return false;
		};
		f(&Cells::new(&tab, &look));
		true
	}
}

/// What a data cell's look comes from: its kind's settings colors, then
/// its conditional format (shared by the grid and the HTML copy).
pub(crate) struct Look<'a> {
	/// The rows.
	pub model:   &'a QueryModel,
	/// The query (display formats).
	pub query:   &'a Query,
	/// The editing shape.
	pub meta:    &'a Meta,
	/// Conditional and row formats.
	pub styles:  &'a formats::Styles,
	/// How cells read.
	pub display: &'a Display,
	/// Settings colors: regular, NULL, binary, formatted.
	pub colors:  &'a [Option<CellStyle>; 4],
}

impl<'a> Look<'a> {
	/// Grid cell (`row`, `col`) (`col` ≥ 1, a data column) as the grid
	/// paints it.
	pub fn cell(&self, row: usize, col: usize) -> Cell<'a> {
		let mut cell = self.model.cell(self.display, row, col - 1);
		let formatted = self
			.meta
			.column(col)
			.is_some_and(|c| self.query.formats.contains_key(&c.name));
		if cell.loading {
			if formatted {
				cell.kind = CellKind::Formatted;
			}
			return cell;
		}
		let tone = match cell.kind {
			CellKind::Absent => 1,
			CellKind::Binary => 2,
			_ if formatted => {
				cell.kind = CellKind::Formatted;
				3
			},
			_ => 0,
		};
		if let Some(style) = &self.colors[tone] {
			cell.style = Some(style.clone());
		}
		if !self.styles.is_empty()
			&& let (Some(rowid), Some(value)) =
				(self.model.lead(row, 0), self.model.value(row, col - 1))
			&& let Some(style) = formats::style(self.styles, col, rowid, value, tone == 0 || tone == 3)
		{
			cell.style = Some(style);
		}
		cell
	}
}

impl Cells<'_> {
	/// Whether grid column `col` may be written at all.
	fn column_editable(&self, col: usize) -> bool {
		self.editable
			&& self
				.meta
				.column(col)
				.is_some_and(|c| !c.generated && !self.query.formats.contains_key(&c.name))
	}
}

impl GridModel for Cells<'_> {
	fn rows(&self) -> usize {
		self.model.rows()
	}

	fn columns(&self) -> usize {
		self.meta.columns.len() + 1
	}

	fn header(&self, col: usize) -> Header<'_> {
		let Some(meta) = self.meta.column(col) else {
			return Header::new(self.query.rowid_header())
				.title(tr!("sqlite.browse.the_row_s_identity"));
		};
		let mut header = Header::new(meta.name.as_str());
		if let Some(sort) = columns::header_sort(self.query, col) {
			header = header.sort(sort);
		}
		if meta.pk {
			header = header.underline();
		}
		if let Some((table, column)) = &meta.fk {
			header = header.italic().title(tr!(
				"sqlite.browse.references_value_column_hold_and_click_to",
				value = stencil_i18n::Arg::display(&(table.name)),
				column = stencil_i18n::Arg::display(&(column)),
				keys = keymap::modifier_label(stencil_ui::Modifiers {
					primary: true,
					shift: true,
					..Default::default()
				})
			));
		}
		header
	}

	fn cell(&self, row: usize, col: usize) -> Cell<'_> {
		if col == 0 {
			let Some(values) = self.model.row(row) else {
				return Cell::loading(if self.query.is_editable() {
					CellKind::Number
				} else {
					CellKind::Absent
				});
			};
			return match values.first() {
				None | Some(Value::Null) => Cell::new("", CellKind::Absent),
				Some(v) => Cell::new(v.text(), CellKind::Number),
			};
		}
		let look = Look {
			model:   self.model,
			query:   self.query,
			meta:    self.meta,
			styles:  self.styles,
			display: self.display,
			colors:  self.colors,
		};
		let mut cell = look.cell(row, col);
		if !cell.loading
			&& let Some(tint) = self.tint
			&& let Some(meta) = self.meta.column(col)
			&& let Some(key) = self.model.lead(row, 0)
			&& tint.has(&self.query.table, &meta.name, key)
		{
			cell.style = Some(tint.style.clone());
		}
		cell
	}

	fn edit_mode(&self, row: usize, col: usize) -> EditMode {
		if !self.column_editable(col) || self.model.row(row).is_none() {
			return EditMode::ReadOnly;
		}
		let data = col - 1;
		let long = self
			.model
			.value(row, data)
			.is_some_and(|v| v.text().chars().nth(self.display.symbol_limit).is_some());
		if self.model.is_binary(row, data) || long {
			EditMode::Custom
		} else {
			EditMode::Text
		}
	}

	fn edit_text(&self, row: usize, col: usize) -> std::borrow::Cow<'_, str> {
		if col == 0 {
			return self
				.model
				.lead(row, 0)
				.map_or(std::borrow::Cow::Borrowed(""), Value::text);
		}
		self.model.edit_text(row, col - 1)
	}

	fn accepts_drop(&self, row: usize, col: usize) -> bool {
		self.column_editable(col) && self.model.row(row).is_some()
	}
}

/// Whether tab `tab` lets cells change now (DB4S `enableEditing`): the
/// connection is `writable`, the relation editable, its rows counted.
fn editable(writable: bool, tab: &Tab) -> bool {
	writable && tab.meta.editable && tab.model.count() != RowCount::Unknown && !tab.missing
}

/// Runs `f` with the current tab's grid of block `id`, the document and
/// the tab as its grid reads it; `None` without one.
pub(crate) fn with_current<R>(
	app: &mut Tern,
	id: u64,
	f: impl FnOnce(&mut Grid, &mut stencil_ui::Document, &dyn GridModel) -> R,
) -> Option<R> {
	let Tern { ui, stage, .. } = app;
	let grid = stage.registered::<SqliteView>(id)?.browse.tab()?.grid;
	grid.with(ui, f)
}

/// The rows tab `slot` of block `id` wants mounted: load what is missing
/// (and land what already arrived, repainting when it did), and send the
/// conditions painting couldn't decide.
fn need(app: &mut Tern, id: u64, slot: u32, rows: Range<usize>) {
	if !super::block_of(&app.session, id).is_some_and(|b| b.area == super::Area::Browse) {
		return;
	}
	let Some(view) = app.stage.registered_mut::<SqliteView>(id) else {
		return;
	};
	let SqliteView { browse, db, inbox, .. } = view;
	let Some(db) = db.as_deref() else {
		return;
	};
	let Some(tab) = browse.tabs.get(browse.current).filter(|t| t.borrow().uid == slot) else {
		return;
	};
	let mut tab = tab.borrow_mut();
	let landed = tab.model.bind_ready(Some(db), inbox);
	tab.model.need(db, rows);
	tab.styles.resolve(db);
	drop(tab);
	if landed {
		app.render();
	}
}

/// Cells a horizontal change painted in tab `slot` of block `id` met
/// conditions painting couldn't decide (only theirs are asked): SQLite
/// decides them, and the grid repaints when the verdicts land.
fn decide(app: &mut Tern, id: u64, slot: u32) {
	let Some(view) = app.stage.registered::<SqliteView>(id) else {
		return;
	};
	let Some(db) = view.db.as_deref() else {
		return;
	};
	if let Some(tab) = view.browse.tabs.iter().find(|t| t.borrow().uid == slot) {
		tab.borrow_mut().styles.resolve(db);
	}
}

/// Grid `slot` of block `id` reported `event`.
fn grid_event(app: &mut Tern, id: u64, slot: u32, event: &GridEvent) {
	match event {
		GridEvent::Need(rows) => {
			need(app, id, slot, rows.clone());
			return;
		},
		GridEvent::Shown { .. } => {
			decide(app, id, slot);
			return;
		},
		_ => {},
	}
	if app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.browse.tab())
		.map(|t| t.uid)
		!= Some(slot)
	{
		return;
	}
	if super::phone::grid_event(app, id, event) {
		app.render();
		return;
	}
	match event {
		GridEvent::Need(_) | GridEvent::Shown { .. } => {},
		GridEvent::Selection => selection_changed(app, id),
		GridEvent::Commit { row, col, text } => edit::commit(app, id, *row, *col, text),
		&GridEvent::EditOpened { row, col, input, slot } => {
			edit::opened(app, id, row, col, input, slot);
		},
		GridEvent::EditClosed { .. } => edit::closed(app, id),
		&(GridEvent::EditRequested { row, col, .. } | GridEvent::Activated { row, col }) => {
			open_cell(app, id, row, col);
		},
		&GridEvent::Denied { row, col } => edit::denied(app, id, row, col),
		GridEvent::TabPastEnd => records::insert_after_last(app, id),
		&GridEvent::Menu { target, x, y } => match target {
			MenuTarget::Cell(p) => cell_menu(app, id, p, x, y),
			MenuTarget::RowHeader(row) => record_menu(app, id, row, x, y),
			MenuTarget::Header(col) => {
				BrowseSource { app, id }.header_menu(col, stencil_math::Vec2::new(x, y));
			},
			MenuTarget::Corner => columns::header_menu(app, id, None, x, y),
		},
		GridEvent::Drop { row, col, data } => edit::dropped(app, id, *row, *col, data),
		&GridEvent::ModClick { row, col, .. } => follow_link(app, id, row, col),
		&GridEvent::HeaderClick { col, mods } => columns::header_click(app, id, col, mods),
		GridEvent::Resized(widths) => columns::resized(app, id, widths),
	}
	app.render();
}

/// The current cell of block `id` as Edit Cell takes it.
fn cell_ref(ui: &stencil_ui::Document, view: &SqliteView) -> Option<cell::CellRef> {
	let tab = view.browse.tab()?;
	let p = tab.grid.get(ui)?.current()?;
	let meta = tab.meta.column(p.col)?;
	let row = tab.model.row(p.row)?;
	Some(cell::CellRef {
		source:   cell::Source::Browse,
		table:    Some(tab.table.clone()),
		row:      p.row,
		column:   p.col - 1,
		name:     meta.name.clone(),
		key:      row.first().cloned().unwrap_or_default(),
		value:    tab
			.model
			.value(p.row, p.col - 1)
			.cloned()
			.unwrap_or_default(),
		editable: editable(view.writable(), &tab)
			&& !meta.generated
			&& !tab.query.formats.contains_key(&meta.name),
	})
}

/// The selection moved: Edit Cell follows the current cell, Plot the
/// selected rows.
fn selection_changed(app: &mut Tern, id: u64) {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return;
	};
	let cell = cell_ref(&app.ui, view);
	let rows = view
		.browse
		.tab()
		.and_then(|t| {
			let touched = t.grid.get(&app.ui)?.selection().touched_rows();
			Some(touched.first()?.start..touched.last()?.end)
		})
		.unwrap_or(0..0);
	cell::follow(app, id, cell);
	plot::follow_selection(app, id, rows);
}

/// Opens Edit Cell on cell (`row`, `col`) (a double-click, ⌘E, a binary
/// or long value).
fn open_cell(app: &mut Tern, id: u64, row: usize, col: usize) {
	with_current(app, id, |grid, ui, _| {
		grid.select(ui, Pos::new(row, col), SelectMode::Replace);
	});
	if let Some(cell) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(|view| cell_ref(&app.ui, view))
	{
		cell::open(app, id, cell);
	}
}

/// Brings the area up to date with the view and its block.
pub fn sync(
	ui: &mut Document,
	view: &mut SqliteView,
	block: &SqliteBlock,
	settings: &SqliteSettings,
) {
	let dark = stencil_kit::Theme::current(ui) == stencil_kit::Theme::Dark;
	let id = view.id;
	let phone_on = view.phone.on;
	let tint_changed = super::phone::sync_tint(ui, view);
	let browse = &mut view.browse;
	let colors = [
		style_of(&settings.regular_colors),
		style_of(&settings.null_colors),
		style_of(&settings.blob_colors),
		style_of(&settings.formatted_colors),
	];
	let look_changed = {
		let mut look = browse.look.borrow_mut();
		let display_changed = look.follow(settings);
		let colors_changed = colors != look.colors;
		look.colors = colors;
		display_changed || colors_changed || tint_changed
	};
	let threshold = usize::try_from(settings.complete_threshold).unwrap_or(usize::MAX);
	let threshold_changed = browse.threshold != threshold;
	browse.threshold = threshold;
	let wanted = wanted(&block.project, &view.schema);
	reconcile(ui, browse, &wanted, id);
	browse.current = block
		.project
		.current_browse_tab
		.min(browse.tabs.len().saturating_sub(1));
	let schema = std::sync::Arc::clone(&view.schema);
	let seen = (view.schema_seq, view.data_seq);
	let current = browse.current;
	let escape = escape(settings);
	let adjust = browse.adjust_rows;
	let font = (settings.browse_font.clone(), settings.browse_font_size);
	for (i, tab) in browse.tabs.iter().enumerate() {
		let mut tab = tab.borrow_mut();
		if i != current && tab.table.is_duckdb() && let Some(db) = view.db.as_deref() {
			tab.model.yield_reads(db);
			tab.select_when_loaded = None;
		}
		if look_changed {
			tab.model.invalidate_grid();
		}
		if threshold_changed {
			tab.stats_sel = None;
		}
		ui.toggle_class(tab.grid.root(), "on", i == current);
		ui.set_attr(tab.grid.root(), "hidden", i != current);
		if tab.font.as_ref() != Some(&font) {
			apply_font(ui, tab.grid, &font.0, font.1);
			// New metrics: fit the columns without a stored width again.
			if tab.font.is_some() {
				tab.fitted = false;
				tab.model.invalidate_grid();
			}
			tab.font = Some(font.clone());
		}
	}
	let row_height = row_height(font.1);
	if let (Some(tab), Some(db)) = (browse.tabs.get(current), view.db.as_deref()) {
		let mut tab = tab.borrow_mut();
		let tab = &mut *tab;
		let table_settings = block
			.project
			.settings(&tab.table)
			.cloned()
			.unwrap_or_default();
		let schema_changed = tab.seen.0 != seen.0;
		let encoding = if tab.table.is_duckdb() {
			None
		} else {
			encoding_of(&table_settings, &block.project)
		};
		let fresh = !tab.model.is_started()
			|| schema_changed
			|| tab.escape != escape
			|| tab.query.encoding != encoding
			|| query_key(&tab.settings) != query_key(&table_settings);
		if fresh {
			if let Some((query, meta)) = build(&schema, &tab.table, &table_settings, escape, encoding)
			{
				let keep = tab.model.is_started() && tab.query.columns == query.columns;
				let source = source_of(&query, &meta, settings);
				tab.query = query;
				tab.meta = meta;
				tab.missing = false;
				tab.model.start(db, source, keep);
				if !keep {
					tab.fitted = false;
					tab.stats_sel = None;
				}
			} else {
				tab.missing = true;
				tab.model.clear(Some(db));
			}
			tab.seen = seen;
			tab.escape = escape;
			tab.styles = formats::Styles::new(&table_settings, escape);
			columns::configure(ui, tab.grid, &table_settings, &tab.query);
			tab.settings = table_settings;
		} else {
			if tab.seen.1 != seen.1 {
				// Data changed: refetch with the current paging preferences.
				tab.model
					.start(db, source_of(&tab.query, &tab.meta, settings), true);
				tab.seen = seen;
			} else {
				tab.model.sync_paging(db, settings);
			}
			if tab.settings != table_settings {
				if layout_key(&tab.settings) != layout_key(&table_settings) {
					columns::configure(ui, tab.grid, &table_settings, &tab.query);
				}
				tab.styles = formats::Styles::new(&table_settings, escape);
				tab.model.invalidate_grid();
				tab.settings = table_settings;
			}
		}
		tab.model.follow_up(db);
		tab.model.take_thumbs(ui, tab.grid.root());
		if phone_on {
			super::phone::shape_grid(ui, tab.grid, &tab.query, &tab.meta, &tab.settings, &view.phone);
		}
		let pitch = if phone_on {
			super::phone::ROW_PX
		} else if adjust {
			row_height * 3.0
		} else {
			row_height
		};
		// What changed since the grid last read the tab, taken before the
		// grid borrows the tab to read it.
		let shape = (tab.model.rows(), tab.meta.columns.len() + 1);
		let stale = tab.model.grid_invalidated()
			|| tab.model_seq != tab.model.seq()
			|| tab.grid.get(ui).map(Grid::shape) != Some(shape);
		let mut damage = None;
		let mut fit = None;
		let mut focus_row = None;
		if stale {
			tab.model_seq = tab.model.seq();
			let rows = tab.model.take_grid_rows();
			let hit = rows.as_ref().is_none_or(|rows| {
				tab.stats_sel.as_ref().is_some_and(|sel| {
					sel.ranges().iter().any(|span| {
						rows
							.iter()
							.any(|r| r.start < span.rows.end && r.end > span.rows.start)
					})
				})
			});
			if hit {
				tab.stats_sel = None;
			}
			damage = Some(rows);
			if !tab.fitted && tab.model.rows() > 0 && tab.model.cache().loaded() > 0 {
				tab.fitted = true;
				fit = Some(
					(0..shape.1)
						.filter(|c| !browse_width_set(&block.project, &tab.query.table, *c))
						.collect::<Vec<usize>>(),
				);
			}
			if let Some(rowid) = tab.focus.clone()
				&& let Some(row) = (0..tab.model.rows()).find(|&r| tab.model.lead(r, 0) == Some(&rowid))
			{
				tab.focus = None;
				focus_row = Some(row);
			}
		}
		{
			let look = browse.look.borrow();
			let shown: &Tab = tab;
			let cells = Cells::new(shown, &look);
			shown.grid.with_model(ui, &cells, |grid, ui, cells| {
				grid.set_row_height(pitch);
				grid.set_wrap(ui, adjust && settings.cell_word_wrap);
				match damage {
					Some(Some(rows)) => {
						grid.refresh_rows(ui, cells, &rows);
					},
					Some(None) => {
						grid.refresh(ui, cells);
					},
					None => grid.sync(ui, cells),
				}
				if let Some(unset) = fit {
					let cap = grid.policy().autofit_cap;
					grid.fit(ui, cells, &unset, cap);
				}
				if let Some(row) = focus_row {
					let col = grid.current().map_or(1, |p| p.col.max(1));
					grid.select(ui, Pos::new(row, col), SelectMode::Replace);
					grid.scroll_to(ui, cells, Pos::new(row, col), false);
				}
			});
		}
		// Conditions painting could not decide go to SQLite.
		tab.styles.resolve(db);
	}
	sync_chrome(ui, view, wanted);
	columns::sync(ui, view, block, settings, dark);
}

/// Gives `grid`'s cells (text, numbers, blobs alike) the Data Browser font
/// (DB4S `databrowser/font` and `fontsize`): `family` (empty: the kit's
/// own faces, text in the sans and numbers mono) at `points`.
fn apply_font(ui: &mut Document, grid: GridHandle, family: &str, points: u8) {
	let chosen = !family.trim().is_empty();
	ui.toggle_class(grid.root(), "sq-own-font", chosen);
	let mut style = ui.style(grid.root());
	if chosen {
		style.var("--sq-cell-font", VarValue::Quoted(family));
	} else {
		style.clear_var("--sq-cell-font");
	}
	style.var("--sq-cell-size", Length::Px(font_px(points)));
}

/// The grid's row height for a cell font of `points`: the kit's, or
/// taller when the font needs it.
fn row_height(points: u8) -> f32 {
	stencil_kit::grid::ROW_HEIGHT.max(font_px(points).mul_add(1.3, 8.0).ceil())
}

/// Whether the project stores a width for `table`'s column `col`.
fn browse_width_set(project: &Project, table: &ObjectId, col: usize) -> bool {
	let Ok(col) = i32::try_from(col) else {
		return false;
	};
	project
		.settings(table)
		.is_some_and(|s| s.column_widths.contains_key(&col))
}

/// Makes `browse.tabs` match `wanted` (mounting grids for new tabs,
/// dropping closed ones, following table changes).
fn reconcile(ui: &mut Document, browse: &mut BrowseView, wanted: &[BrowseTab], id: u64) {
	for (i, want) in wanted.iter().enumerate() {
		// Moving a dock must not replace its grid, editor or selection.
		if let Some(offset) = browse.tabs[i..]
			.iter()
			.position(|t| t.borrow().dock_id == want.dock_id)
		{
			if offset != 0 {
				browse.tabs[i..=i + offset].rotate_right(1);
			}
			let mut tab = browse.tabs[i].borrow_mut();
			if tab.table != want.table {
				tab.table = want.table.clone();
				ui.set_attr(tab.grid.root(), "aria-label", want.table.to_string());
				tab.model.clear(None);
				tab.settings = BrowseSettings::default();
				let grid = tab.grid;
				drop(tab);
				// The cleared tab reads as empty: the grid may read it now.
				grid.with(ui, |grid, ui, _| grid.set_selection(ui, GridSelection::new()));
				browse.tabs[i].borrow_mut().fitted = false;
			}
			continue;
		}
		let uid = browse.next_uid;
		browse.next_uid += 1;
		let look = Rc::clone(&browse.look);
		let body = browse.body(ui);
		let browse_root = browse.root;
		let tab = Rc::new_cyclic(|weak: &Weak<RefCell<Tab>>| {
			let source = Rc::new(TabRows { tab: weak.clone(), look });
			let grid = super::grid::mount(ui, body, source, move |app, event| {
				grid_event(app, id, uid, event);
			});
			RefCell::new(Tab {
				uid,
				dock_id: want.dock_id,
				table: want.table.clone(),
				query: Query::default(),
				model: QueryModel::new(),
				grid,
				settings: BrowseSettings::default(),
				meta: Meta::default(),
				styles: formats::Styles::default(),
				seen: (0, 0),
				escape: None,
				model_seq: 0,
				fitted: false,
				focus: None,
				select_when_loaded: None,
				stats_sel: None,
				stats: String::new(),
				missing: false,
				font: None,
			})
		});
		let grid = tab.borrow().grid;
		browse.tabs.insert(i, tab);
		let Some(scroller) = grid.get_mut(ui).map(|g| {
			g.set_activate(true);
			g.scroller()
		}) else {
			continue;
		};
		ui.add_class(grid.root(), "sq-br-grid");
		ui.set_attr(grid.root(), "aria-label", want.table.to_string());
		// The grid subscribed to its scroller first: the range, page
		// requests and inline editor already follow the new viewport.
		ui.on(scroller, EventKind::Scroll, move |doc, _| {
			crate::view::defer(doc, move |app| follow_viewport(app, id, uid));
		});
		// After layout the grid has its actual viewport and can borrow the tab.
		ui.observe_size(scroller, move |doc, _, size| {
			if size.w > 0.0 && size.h > 0.0 {
				grid.sync(doc);
				doc.emit(browse_root, BrowseAct::FollowViewport(uid));
			}
		});
	}
	for tab in browse.tabs.drain(wanted.len()..) {
		let grid = tab.borrow().grid;
		if grid.get(ui).and_then(Grid::editing).is_some() {
			browse.editing = None;
		}
		ui.remove(grid.root());
	}
}

/// What the record label names: the first and last records on screen
/// (one-based), and the row count before and after the configured limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RecordRange {
	from:  usize,
	to:    usize,
	count: RowCount,
	rows:  usize,
}

impl RecordRange {
	fn of(ui: &stencil_ui::Document, tab: &Tab) -> Self {
		let visible = tab.grid.get(ui).map_or(0..0, Grid::visible_rows);
		let rows = tab.model.rows();
		let from = visible.start.saturating_add(1).min(rows);
		Self { from, to: visible.end.min(rows), count: tab.model.count(), rows }
	}

	/// "1 – 50 of 3,201" (DB4S `updateRecordsetLabel`).
	fn label(self) -> String {
		let Self { from, to, count, rows } = self;
		match count {
			RowCount::Unknown => tr!("sqlite.browse.determining_row_count").into_owned(),
			RowCount::Partial(n) => {
				format!("{} – {} of ≥ {}", thousands(from), thousands(to), thousands(n))
			},
			RowCount::Complete(n) => {
				let mut text = tr!(
					"sqlite.browse.value_1_value_2_of_value_3",
					value_1 = stencil_i18n::Arg::display(&(thousands(from))),
					value_2 = stencil_i18n::Arg::display(&(thousands(to))),
					value_3 = stencil_i18n::Arg::display(&(thousands(n)))
				);
				if rows < n {
					write!(text, " (clipped at {} rows)", thousands(rows)).ok();
				}
				text
			},
		}
	}
}

/// Updates only the controls that move with the grid. A late event from
/// the previously shown tab must not move this tab's controls.
fn follow_viewport(app: &mut Tern, id: u64, uid: u32) {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	else {
		return;
	};
	if !view.browse.tab().is_some_and(|t| t.uid == uid) {
		return;
	}
	sync_record_label(&mut app.ui, &view.browse);
	if view.phone.on {
		super::phone::follow_idx(app, id);
	}
}

fn sync_record_label(ui: &mut Document, browse: &BrowseView) {
	let range = browse.tab().map(|tab| RecordRange::of(ui, &tab));
	let pager = browse.parts(ui).pager;
	ui.provide(pager, (range, stencil_i18n::revision()));
}

/// `n` with thousands separators.
pub fn thousands(n: usize) -> String {
	let digits = n.to_string();
	let mut out = String::with_capacity(digits.len() + digits.len() / 3);
	for (i, c) in digits.chars().enumerate() {
		if i > 0 && (digits.len() - i).is_multiple_of(3) {
			out.push(',');
		}
		out.push(c);
	}
	out
}

/// The selection's statistics line (DB4S's status message).
fn stats_text(grid: &Grid, tab: &Tab, threshold: usize) -> String {
	let sel = grid.selection();
	let hidden = |c: usize| grid.is_hidden(c);
	let Some(picked) = clipboard::pick(sel, hidden) else {
		return String::new();
	};
	let cells = picked.cells();
	if cells <= 1 {
		return String::new();
	}
	let plural = |n: usize, one: &str, many: &str| {
		format!("{} {}", thousands(n), if n == 1 { one } else { many })
	};
	let mut text = format!(
		"{} · {}",
		plural(picked.rows.len(), "row", "rows"),
		plural(picked.cols.len(), "column", "columns")
	);
	if cells < threshold {
		let picked = &picked;
		let values = picked.rows.iter().flat_map(|&r| {
			picked
				.cols
				.iter()
				.filter(move |&&c| picked.contains(r, c))
				.map(move |&c| {
					if c == 0 {
						tab.model.lead(r, 0)
					} else {
						tab.model.value(r, c - 1)
					}
				})
		});
		if let Some(s) = clipboard::stats(values) {
			let n = clipboard::number_text;
			write!(
				text,
				" · Σ {} · avg {} · min {} · max {}",
				n(s.sum),
				n(s.average()),
				n(s.min),
				n(s.max)
			)
			.ok();
		}
	}
	text
}

/// The toolbar, tabs, state card and foot.
fn sync_chrome(ui: &mut Document, view: &mut SqliteView, wanted: Vec<BrowseTab>) {
	let writable = view.writable();
	let open = view.is_open();
	let schema_seq = view.schema_seq;
	let browse = &mut view.browse;
	browse.sync_shortcuts(ui);
	ui.memo::<BrowsePane, _>(browse.picker.root(), schema_seq, |ui, _| {
		let options: Vec<SelectOption<ObjectId>> = view
			.schema
			.browsables()
			.into_iter()
			.map(|t| {
				let is_view = view.schema.view(&t).is_some();
				let mut option = SelectOption::new(t.clone(), t.name.clone()).icon(if is_view {
					Icon::Eye
				} else {
					Icon::Grid
				});
				if !(t.schema.is_empty() || t.schema == "main") {
					option = option.detail(t.schema);
				}
				option
			})
			.collect();
		browse.picker.set_options(ui, options);
	});
	let threshold = browse.threshold;
	let current = browse.current;
	let tabs = browse
		.tabs
		.iter()
		.zip(wanted)
		.map(|(tab, want)| (tab.borrow().uid, want.title))
		.collect();
	sync_record_label(ui, browse);

	let (can_new, can_del, can_nav, stats, state_kind) = match browse.tabs.get(current) {
		None => {
			browse.picker.set_value(ui, None);
			let code = if view.schema.browsables().is_empty() {
				"empty"
			} else {
				"pick"
			};
			let state_kind = if open {
				empty_state_kind(code)
			} else {
				BrowseStateKind::None
			};
			(false, false, false, String::new(), state_kind)
		},
		Some(tab_cell) => {
			let mut tab = tab_cell.borrow_mut();
			browse.picker.set_value(ui, Some(tab.table.clone()));
			let sel = tab
				.grid
				.get(ui)
				.map(|g| g.selection().clone())
				.unwrap_or_default();
			if tab.stats_sel.as_ref() != Some(&sel) {
				if let Some(grid) = tab.grid.get(ui) {
					tab.stats = stats_text(grid, &tab, threshold);
				}
				tab.stats_sel = Some(sel.clone());
			}
			let stats = tab.stats.clone();
			let state = if tab.missing {
				"missing"
			} else if let Some(e) = tab.model.error() {
				if e.is_empty() { "" } else { "error" }
			} else if tab.model.count() == RowCount::Complete(0) {
				if tab.settings.filters.is_empty() && tab.settings.global_filters.is_empty() {
					"norows"
				} else {
					"nomatch"
				}
			} else {
				""
			};
			let error = tab.model.error().unwrap_or_default().to_owned();
			let rows_selected = !sel.full_rows(tab.meta.columns.len() + 1).is_empty();
			let can = editable(writable, &tab);
			let can_nav = tab.model.rows() > 0;
			let state_kind = if state.is_empty() {
				BrowseStateKind::None
			} else if state == "error" {
				BrowseStateKind::Error { message: error }
			} else {
				empty_state_kind(state)
			};
			(can, can && rows_selected, can_nav, stats, state_kind)
		},
	};

	ui.patch_component::<BrowsePane>(browse.root, BrowsePaneProps {
		tabs,
		current: browse.tab().map(|t| t.uid),
		can_new,
		can_del,
		can_nav,
		stats,
		state_kind,
	});
	find::sync(ui, view);
}

fn empty_state_kind(state: &str) -> BrowseStateKind {
	let (title, sub) = match state {
		"empty" => (
			tr!("sqlite.browse.no_tables_yet"),
			tr!("sqlite.browse.create_one_in_execute_sql_with_create"),
		),
		"pick" => (
			tr!("sqlite.browse.pick_a_table_to_browse"),
			tr!("sqlite.browse.its_rows_show_here_ready_to_filter"),
		),
		"missing" => (
			tr!("sqlite.browse.this_table_is_gone"),
			tr!("sqlite.browse.it_was_dropped_or_renamed_pick_another"),
		),
		"norows" => {
			(tr!("sqlite.browse.no_rows_yet"), tr!("sqlite.browse.add_one_with_new_record_or_press"))
		},
		"nomatch" => (
			tr!("sqlite.browse.no_rows_match_the_filters"),
			tr!("sqlite.browse.clear_the_filters_to_see_every_row"),
		),
		_ => return BrowseStateKind::None,
	};
	BrowseStateKind::Empty { title: title.into_owned(), sub: sub.into_owned() }
}

/// Takes block `id`'s landed pages, counts and record jobs; whether any
/// landed.
pub fn poll(app: &mut Tern, id: u64) -> bool {
	let mut landed = columns::poll(app, id);
	let visible = app
		.session
		.pane(id)
		.and_then(Pane::sqlite)
		.is_some_and(|b| b.area == super::Area::Browse);
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	else {
		return landed;
	};
	let current = view.browse.current;
	let mut follow = false;
	let mut select_all_ready = false;
	for (i, tab) in view.browse.tabs.iter().enumerate() {
		let mut tab = tab.borrow_mut();
		if !visible || i != current {
			tab.model.invalidate_grid();
		}
		if tab.model.poll(&mut view.inbox) {
			landed = true;
			follow |= i == current;
		}
		if let Some(generation) = tab.select_when_loaded {
			if tab.model.generation() != generation || tab.model.error().is_some() || !visible || i != current {
				tab.select_when_loaded = None;
			} else if tab.model.complete() {
				tab.select_when_loaded = None;
				select_all_ready = true;
			}
		}
		if tab.styles.poll(&mut view.inbox) {
			// SQLite decided conditions: repaint with them.
			tab.model.invalidate_grid();
			landed = true;
		}
	}
	if select_all_ready {
		with_current(app, id, |grid, ui, _| grid.select_all(ui));
		selection_changed(app, id);
		landed = true;
	}
	landed |= records::poll(app, id);
	landed |= find::poll(app, id);
	if follow {
		let cell = app
			.stage
			.registered::<crate::view::sqlite::SqliteView>(id)
			.and_then(|view| cell_ref(&app.ui, view));
		if app
			.stage
			.registered::<crate::view::sqlite::SqliteView>(id)
			.is_some_and(|v| v.cell_follows(&app.ui, cell.as_ref()))
		{
			cell::follow(app, id, cell);
		}
	}
	landed
}

impl SqliteView {
	/// Whether Edit Cell shows something other than `cell` (it follows
	/// the grid's current cell after a fetch only when that changed).
	fn cell_follows(&self, ui: &stencil_ui::Document, cell: Option<&cell::CellRef>) -> bool {
		self
			.browse
			.tab()
			.and_then(|t| t.grid.get(ui)?.current())
			.is_some()
			&& cell.is_some()
	}
}

/// Shows `table` in block `id`'s current Data Browser tab (Structure's
/// Browse Table, the table picker).
pub fn show_table(app: &mut Tern, id: u64, table: &ObjectId) {
	ensure_tabs(app, id);
	let table = table.clone();
	app.session.update_sqlite_project(id, |p| {
		let at = p
			.current_browse_tab
			.min(p.browse_tabs.len().saturating_sub(1));
		if let Some(tab) = p.browse_tabs.get_mut(at) {
			tab.table = table.clone();
			if !tab.custom_title {
				tab.title = table.to_string();
			}
		}
	});
	super::show_area(app, id, crate::session::sqlite::Area::Browse);
	focus_grid(app, id);
	app.render();
}

/// Writes the tabs the area shows into the project when it has none yet
/// (the one implied by the first table).
fn ensure_tabs(app: &mut Tern, id: u64) {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return;
	};
	let schema = std::sync::Arc::clone(&view.schema);
	let Some(block) = app.session.pane(id).and_then(Pane::sqlite) else {
		return;
	};
	if !block.project.browse_tabs.is_empty() {
		return;
	}
	let tabs = wanted(&block.project, &schema);
	app.session.update_sqlite_project(id, |p| {
		p.browse_tabs = tabs;
		p.current_browse_tab = 0;
	});
}

/// Rebuilds block `id`'s current tab's query from its settings now and
/// fetches again (after a settings change outside the project's notice).
pub fn requery(app: &mut Tern, id: u64) {
	if let Some(mut tab) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.and_then(tab_mut)
	{
		// As if the schema changed: the next sync builds the query again.
		tab.seen.0 = u64::MAX;
	}
	app.render();
}

/// Makes tab `i` of block `id` current.
pub fn set_current(app: &mut Tern, id: u64, i: usize) {
	ensure_tabs(app, id);
	app.session.update_sqlite_project(id, |p| {
		p.current_browse_tab = i.min(p.browse_tabs.len().saturating_sub(1));
	});
	app.render();
	focus_grid(app, id);
}

/// Opens a new Data Browser tab on `table` (the current tab's table when
/// `None`) in block `id`, with `filter` on a column (a foreign-key jump).
pub fn new_tab(app: &mut Tern, id: u64, table: Option<ObjectId>) {
	ensure_tabs(app, id);
	let current = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(tab)
		.map(|t| t.table.clone());
	let first = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.schema.browsables().into_iter().next());
	let Some(table) = table.or(current).or(first) else {
		return;
	};
	app.session.update_sqlite_project(id, |p| {
		let dock_id = p.browse_tabs.iter().map(|t| t.dock_id).max().unwrap_or(0) + 1;
		p.browse_tabs.push(BrowseTab {
			title: table.to_string(),
			custom_title: false,
			dock_id,
			table,
		});
		p.current_browse_tab = p.browse_tabs.len() - 1;
	});
	super::show_area(app, id, crate::session::sqlite::Area::Browse);
	focus_grid(app, id);
	app.render();
}

/// Closes Data Browser tab `i` of block `id`; the last one comes back
/// on the first table (DB4S recreates a blank dock).
pub fn close_tab(app: &mut Tern, id: u64, i: usize) {
	ensure_tabs(app, id);
	let in_grid = app
		.stage
		.registered::<SqliteView>(id)
		.and_then(|v| v.browse.tabs.get(i))
		.is_some_and(|tab| app.ui.focused_within(tab.borrow().grid.root()).is_some());
	app.session.update_sqlite_project(id, |p| {
		if i < p.browse_tabs.len() {
			p.browse_tabs.remove(i);
		}
		if p.current_browse_tab >= i && p.current_browse_tab > 0 {
			p.current_browse_tab -= 1;
		}
	});
	app.render();
	if in_grid {
		focus_grid(app, id);
	}
}

/// Asks for a new title for tab `i` of block `id` (DB4S "Rename Data
/// Browser"); an empty title follows the table again.
pub fn rename_tab(app: &mut Tern, id: u64, i: usize) {
	ensure_tabs(app, id);
	let Some(title) = app
		.session
		.pane(id)
		.and_then(Pane::sqlite)
		.and_then(|b| b.project.browse_tabs.get(i))
		.map(|t| t.title.clone())
	else {
		return;
	};
	let Some(scope) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.map(|v| v.root)
	else {
		return;
	};
	let field = std::rc::Rc::new(std::cell::Cell::new(None));
	let slot = std::rc::Rc::clone(&field);
	let handle = Dialog::new(tr!("sqlite.browse.rename_data_browser"))
		.subtitle(tr!("sqlite.browse.leave_it_empty_to_follow_the_table"))
		.icon(Icon::Pen)
		.size(DialogSize::Sm)
		.body(move |ui, body| {
			let f = TextField::<()>::default()
				.value(title)
				.label(tr!("sqlite.browse.title"))
				.render(ui, body);
			ui.set_attr(f.input, "spellcheck", "false");
			slot.set(Some(f));
		})
		.primary(tr!("sqlite.browse.rename"), move |doc: &mut Document| {
			crate::view::defer(doc, move |app| finish_rename(app, id, i));
		})
		.on_close(move |doc: &mut Document| {
			crate::view::defer(doc, move |app| {
				if let Some(view) = app
					.stage
					.registered_mut::<crate::view::sqlite::SqliteView>(id)
				{
					view.browse.rename = None;
				}
			});
		})
		.open(&mut app.ui, scope);
	if let Some(f) = field.get() {
		f.focus(&mut app.ui);
		if let Some(view) = app
			.stage
			.registered_mut::<crate::view::sqlite::SqliteView>(id)
		{
			view.browse.rename = Some((handle, f));
		}
	}
}

/// The rename dialog's Rename.
fn finish_rename(app: &mut Tern, id: u64, i: usize) {
	let Some((handle, field)) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.browse.rename.take())
	else {
		return;
	};
	let text = field.value(&app.ui).trim().to_owned();
	handle.close(&mut app.ui);
	app.session.update_sqlite_project(id, |p| {
		if let Some(tab) = p.browse_tabs.get_mut(i) {
			tab.custom_title = !text.is_empty();
			tab.title = if text.is_empty() {
				tab.table.to_string()
			} else {
				text
			};
		}
	});
	app.render();
}

/// A tab's context menu: Rename, Close (a new tab is the strip's +).
fn tab_menu(app: &mut Tern, id: u64, i: usize, x: f32, y: f32) {
	let items = vec![
		MenuItem::new(tr!("sqlite.menus.rename"))
			.lead(Icon::Pen)
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| rename_tab(app, id, i));
			}),
		MenuItem::separator(),
		MenuItem::new(tr!("core.menus.close"))
			.lead(Icon::X)
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| close_tab(app, id, i));
			}),
	];
	menus::open_at(app, x, y, items);
}

/// Steps block `id`'s current tab to the previous (`back`) or next table,
/// wrapping (DB4S ⌃⇞/⌃⇟).
pub fn step_table(app: &mut Tern, id: u64, back: bool) {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return;
	};
	let all = view.schema.browsables();
	if all.is_empty() {
		return;
	}
	let at = tab(view).and_then(|t| all.iter().position(|o| *o == t.table));
	let next = match (at, back) {
		(None, _) => 0,
		(Some(i), true) => (i + all.len() - 1) % all.len(),
		(Some(i), false) => (i + 1) % all.len(),
	};
	let table = all[next].clone();
	show_table(app, id, &table);
}

/// Focuses block `id`'s current grid.
pub fn focus_grid(app: &mut Tern, id: u64) {
	with_current(app, id, |grid, ui, _| grid.focus(ui));
}

/// Moves to row `row` (0-based, clamped), selecting it and revealing it.
fn goto_row(app: &mut Tern, id: u64, row: usize) {
	with_current(app, id, |grid, ui, model| {
		let rows = model.rows();
		if rows == 0 {
			return;
		}
		let row = row.min(rows - 1);
		let col = grid.current().map_or(1, |p| p.col);
		grid.select(ui, Pos::new(row, col), SelectMode::Replace);
		grid.select_rows(ui, row, SelectMode::Replace);
		grid.scroll_to(ui, model, Pos::new(row, col), true);
		grid.focus(ui);
	});
	selection_changed(app, id);
	app.render();
}

/// Go to row's ⏎: the 1-based row typed.
fn goto_text(app: &mut Tern, id: u64, text: &str) {
	match text.trim().replace(',', "").parse::<usize>() {
		Ok(n) => goto_row(app, id, n.saturating_sub(1)),
		Err(_) => stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Info,
			&tr!("sqlite.browse.type_a_row_number"),
			text,
		),
	}
}

/// A page step: first, previous, next, last (DB4S navigate*; a page is
/// the rows in view less one).
fn page(app: &mut Tern, id: u64, chord: Chord) {
	let Some((grid, rows)) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(tab)
		.map(|t| (t.grid, t.model.rows()))
	else {
		return;
	};
	let Some(grid) = grid.get(&app.ui) else {
		return;
	};
	let visible = grid.visible_rows();
	let page = visible.len().saturating_sub(1).max(1);
	let at = grid.current().map_or(visible.start, |p| p.row);
	let row = match chord {
		Chord::FirstPage => 0,
		Chord::PreviousPage => at.saturating_sub(page),
		Chord::NextPage => at + page,
		_ => rows.saturating_sub(1),
	};
	goto_row(app, id, row);
}

/// ⌘⇧-click on cell (`row`, `col`): follows its foreign key into a new
/// tab filtered to the referenced row, or opens its value as a URL or
/// file (DB4S `cellClicked`).
fn follow_link(app: &mut Tern, id: u64, row: usize, col: usize) {
	let Some(tab) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(tab)
	else {
		return;
	};
	let Some(fk) = tab.meta.column(col).map(|meta| meta.fk.clone()) else {
		return;
	};
	let Some(value) = tab.model.value(row, col - 1).cloned() else {
		return;
	};
	drop(tab);
	if let Some((table, column)) = fk {
		let filter = match &value {
			Value::Null => String::from("=NULL"),
			v => format!("={}", v.text()),
		};
		app.session.update_sqlite_project(id, |p| {
			p.settings_mut(&table)
				.filters
				.insert(column.clone(), filter.clone());
		});
		new_tab(app, id, Some(table.clone()));
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Info,
			&tr!("sqlite.browse.opened_value", value = stencil_i18n::Arg::display(&(table.name))),
			&format!("{column} {filter}"),
		);
	} else {
		let text = value.text().trim().to_owned();
		if text.is_empty() {
			return;
		}
		if text.contains("://") || text.starts_with("mailto:") {
			if !crate::view::github::route(app, id, &text) {
				app.system.open_url(text);
			}
		} else {
			let path = std::path::PathBuf::from(&text);
			if path.exists() {
				app.system.open_path(path);
			} else {
				stencil_kit::toast_level(
					&mut app.ui,
					ToastLevel::Info,
					&tr!("sqlite.browse.not_a_link_or_a_file"),
					&text,
				);
			}
		}
	}
}

/// The menu acts on `p`, whereas a key edits the grid's current cell.
/// The sheet shortcut only opens it when the sheet is following that cell.
fn edit_cell_keys(app: &Tern, view: &SqliteView, tab: &Tab, p: Pos) -> Vec<Cow<'static, str>> {
	use crate::{
		session::sqlite::{Area, Sheet},
		view::{
			keymap::{Action, SqliteChord},
			keys::available_caps,
		},
	};

	let edit = SqliteChord::Browse(Chord::EditCell);
	let Some(block) = app
		.session
		.focused()
		.filter(|pane| pane.id == view.id)
		.and_then(Pane::sqlite)
	else {
		return Vec::new();
	};
	if block.area != Area::Browse
		|| !view.is_open()
		|| tab.grid.get(&app.ui).and_then(Grid::current) != Some(p)
		|| tab.meta.column(p.col).is_none()
	{
		return Vec::new();
	}
	let Some(key) = tab.model.lead(p.row, 0) else {
		return Vec::new();
	};
	if super::applies(app, edit) {
		let keys = available_caps(app, &Action::Sqlite(edit));
		if !keys.is_empty() {
			return keys;
		}
	}
	let toggle = SqliteChord::Sheet(Sheet::Cell);
	if block.sheet == Some(Sheet::Cell)
		|| !super::applies(app, toggle)
		|| !view
			.cell
			.follows_browse_cell(&tab.table, p.row, p.col - 1, key)
	{
		return Vec::new();
	}
	available_caps(app, &Action::Sqlite(toggle))
}

/// The context menu of cell `p` (DB4S's grid menu): Edit cell and Set to
/// NULL, the clipboard, then filtering by its value. What a read-only grid
/// can't do is left out; its column's formats are the header's.
fn cell_menu(app: &mut Tern, id: u64, p: Pos, x: f32, y: f32) {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return;
	};
	let Some(tab) = tab(view) else {
		return;
	};
	let can = editable(view.writable(), &tab);
	let data = p.col.checked_sub(1);
	let filterable = data.is_some()
		&& tab.model.value(p.row, p.col - 1).is_some()
		&& !tab.model.is_binary(p.row, p.col.saturating_sub(1));
	let edit_keys = edit_cell_keys(app, view, &tab, p);
	drop(tab);
	let mut items = vec![
		MenuItem::new(tr!("sqlite.browse.edit_cell"))
			.lead(Icon::Pen)
			.sub(menus::chord_fragment(edit_keys))
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| open_cell(app, id, p.row, p.col));
			}),
	];
	if can {
		items.push(chord_item(id, Chord::SetNull, Some(Icon::SlashCircle), false));
	}
	items.push(MenuItem::separator());
	if can {
		items.push(chord_item(id, Chord::Cut, Some(Icon::Scissors), false));
	}
	items.extend([
		MenuItem::new(tr!("sqlite.browse.copy"))
			.lead(Icon::Copy)
			.sub(menus::keycaps(crate::view::commands::Command::Copy))
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| {
					copy_as(app, id, clipboard::Copy::Plain);
				});
			}),
		chord_item(id, Chord::CopyHeaders, Some(Icon::Table), false),
		chord_item(id, Chord::CopySql, Some(Icon::Code), false),
	]);
	if can {
		items.push(
			MenuItem::new(tr!("sqlite.browse.paste"))
				.lead(Icon::Clipboard)
				.on_click(move |doc: &mut Document| {
					crate::view::defer(doc, move |app| {
						app.input.paste = Some(crate::view::Paste::Pane);
						app.render();
					});
				}),
		);
	}
	if filterable {
		items.push(MenuItem::separator());
		items.push(edit::filter_item(id, p));
	}
	menus::open_at(app, x, y, items);
}

/// The record header's menu (row `row`'s number): Duplicate and Adjust
/// rows to contents, then Delete; a read-only grid keeps only Adjust.
fn record_menu(app: &mut Tern, id: u64, _row: usize, x: f32, y: f32) {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return;
	};
	let Some(tab) = tab(view) else {
		return;
	};
	let can = editable(view.writable(), &tab);
	let n = tab.grid.get(&app.ui).map_or(0, |grid| {
		grid
			.selection()
			.touched_rows()
			.iter()
			.map(ExactSizeIterator::len)
			.sum::<usize>()
	});
	drop(tab);
	let adjust = view.browse.adjust_rows;
	let mut items = Vec::new();
	if can {
		items.push(
			MenuItem::new(tr!("sqlite.browse.duplicate_record", count = n))
				.sub(crate::view::menus::chord(&keymap::shown_caps(&keymap::Action::Sqlite(
					keymap::SqliteChord::Browse(Chord::DuplicateRecord),
				))))
				.on_click(move |doc: &mut Document| {
					crate::view::defer(doc, move |app| run(app, id, Chord::DuplicateRecord));
				}),
		);
	}
	items.push(
		MenuItem::new(Chord::AdjustRows.label())
			.checked(adjust)
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| run(app, id, Chord::AdjustRows));
			}),
	);
	if can {
		items.extend([
			MenuItem::separator(),
			MenuItem::new(tr!("sqlite.browse.delete_record", count = n))
				.lead(Icon::Trash)
				.sub(crate::view::menus::chord(&keymap::shown_caps(&keymap::Action::Sqlite(
					keymap::SqliteChord::Browse(Chord::DeleteRecords),
				))))
				.danger()
				.on_click(move |doc: &mut Document| {
					crate::view::defer(doc, move |app| run(app, id, Chord::DeleteRecords));
				}),
		]);
	}
	menus::open_at(app, x, y, items);
}

/// Whether the grid (not a field in the area) has focus in block view
/// `view`.
fn grid_focused(app: &Tern, view: &SqliteView) -> bool {
	let Some(tab) = view.browse.tab() else {
		return false;
	};
	let root = tab.grid.root();
	app.ui
		.focused()
		.is_some_and(|f| f == root || app.ui.ancestors(f).any(|a| a == root))
		&& tab.grid.get(&app.ui).and_then(Grid::editing).is_none()
}

/// Whether `chord` can run (never while focus is in the right sheet,
/// whose own keys come first there).
pub fn applies(app: &Tern, view: &SqliteView, chord: Chord) -> bool {
	if chord.is_columns() {
		return columns::applies(app, view, chord);
	}
	if view.in_sheet(&app.ui) {
		return false;
	}
	let Some(tab) = view.browse.tab() else {
		return matches!(
			chord,
			Chord::NewTab | Chord::Refresh | Chord::PreviousTable | Chord::NextTable
		);
	};
	let can = editable(view.writable(), &tab);
	let in_grid = grid_focused(app, view);
	let grid = tab.grid.get(&app.ui);
	let has_sel = grid.is_some_and(|g| !g.selection().is_empty());
	let current = grid.and_then(Grid::current);
	match chord {
		Chord::Refresh
		| Chord::PreviousTable
		| Chord::NextTable
		| Chord::NewTab
		| Chord::RenameTab => true,
		Chord::CloseTab => !view.browse.tabs.is_empty(),
		Chord::NewRecord | Chord::InsertValues => can,
		Chord::DeleteRecords => can && has_sel,
		Chord::DuplicateRecord => can && has_sel,
		Chord::CopyAbove => can && in_grid && current.is_some_and(|p| p.row > 0 && p.col > 0),
		Chord::SetNull | Chord::ClearCells | Chord::Delete | Chord::Cut => can && in_grid && has_sel,
		Chord::CopyHeaders | Chord::CopySql => in_grid && has_sel,
		Chord::SelectAll => in_grid,
		Chord::EditCell => current.is_some_and(|p| p.col > 0),
		Chord::Find | Chord::Replace => true,
		Chord::FindNext | Chord::FindPrevious => !view.browse.find.query(&app.ui).is_empty(),
		Chord::ReplaceNext | Chord::ReplaceAll => can && !view.browse.find.query(&app.ui).is_empty(),
		Chord::AdjustRows => true,
		Chord::FirstPage | Chord::PreviousPage | Chord::NextPage | Chord::LastPage => {
			tab.model.rows() > 0
		},
		Chord::GotoRow => true,
		_ => false,
	}
}

/// Runs `chord` in block `id`.
pub fn chord(app: &mut Tern, id: u64, chord: Chord) {
	run(app, id, chord);
}

/// Runs `chord` on block `id` (keys, buttons, menus).
fn run(app: &mut Tern, id: u64, chord: Chord) {
	match chord {
		k if k.is_columns() => columns::chord(app, id, k),
		Chord::Refresh => refresh(app, id),
		Chord::PreviousTable => step_table(app, id, true),
		Chord::NextTable => step_table(app, id, false),
		Chord::NewTab => new_tab(app, id, None),
		Chord::RenameTab => {
			let i = app
				.stage
				.registered::<crate::view::sqlite::SqliteView>(id)
				.map_or_default(|v| v.browse.current);
			rename_tab(app, id, i);
		},
		Chord::CloseTab => {
			let i = app
				.stage
				.registered::<crate::view::sqlite::SqliteView>(id)
				.map_or_default(|v| v.browse.current);
			close_tab(app, id, i);
		},
		Chord::NewRecord => records::new_record(app, id),
		Chord::InsertValues => records::insert_values(app, id),
		Chord::DeleteRecords => records::delete(app, id),
		Chord::DuplicateRecord => records::duplicate(app, id),
		Chord::CopyAbove => edit::copy_above(app, id),
		Chord::SetNull => edit::set_null(app, id),
		Chord::ClearCells => edit::clear(app, id),
		Chord::Delete => edit::clear_or_delete(app, id),
		Chord::Cut => edit::cut(app, id),
		Chord::CopyHeaders => {
			copy_as(app, id, clipboard::Copy::Headers);
		},
		Chord::CopySql => {
			copy_as(app, id, clipboard::Copy::Sql);
		},
		Chord::SelectAll => select_all(app, id),
		Chord::EditCell => {
			let grid = app
				.stage
				.registered::<crate::view::sqlite::SqliteView>(id)
				.and_then(tab)
				.map(|t| t.grid);
			if let Some(p) = grid.and_then(|g| g.get(&app.ui)?.current()) {
				open_cell(app, id, p.row, p.col);
			}
		},
		Chord::Find => find::open(app, id, false),
		Chord::Replace => find::open(app, id, true),
		Chord::FindNext => find::step(app, id, false),
		Chord::FindPrevious => find::step(app, id, true),
		Chord::ReplaceNext => find::replace(app, id),
		Chord::ReplaceAll => find::replace_all(app, id),
		Chord::AdjustRows => {
			if let Some(view) = app
				.stage
				.registered_mut::<crate::view::sqlite::SqliteView>(id)
			{
				view.browse.adjust_rows = !view.browse.adjust_rows;
			}
		},
		Chord::FirstPage | Chord::PreviousPage | Chord::NextPage | Chord::LastPage => {
			page(app, id, chord);
		},
		Chord::GotoRow => {
			if let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) {
				let field = view.browse.goto;
				field.focus(&mut app.ui);
			}
		},
		_ => {},
	}
	app.render();
}

/// Refresh (F5, ⌘R): reads the schema's rows again from the database.
pub fn refresh(app: &mut Tern, id: u64) {
	if let Some(mut tab) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.and_then(tab_mut)
	{
		tab.model.clear(None);
		tab.fitted = false;
	}
	app.render();
}

/// Select All (⌘A from the menu): with rows not loaded yet, asks to load
/// them first (DB4S warns about memory).
fn select_all(app: &mut Tern, id: u64) {
	let complete = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(tab)
		.is_none_or(|t| t.model.complete());
	if complete {
		with_current(app, id, |grid, ui, _| grid.select_all(ui));
		selection_changed(app, id);
		return;
	}
	let message = stencil_window::system::MessageBox {
		kind:     stencil_window::system::MessageKind::Question,
		title:    Some(tr!("sqlite.browse.load_every_row_first").into_owned()),
		message:  tr!("sqlite.browse.not_all_rows_are_loaded_load_them").into_owned(),
		detail:   Some(tr!("sqlite.browse.loading_a_big_table_can_take_a").into_owned()),
		buttons:  vec![
			tr!("sqlite.browse.load_and_select_all").into_owned(),
			tr!("sqlite.browse.cancel").into_owned(),
		],
		default:  0,
		cancel:   Some(1),
		checkbox: None,
	};
	ask(app, message, move |app| {
		load_all(app, id);
		if let Some(mut tab) = app
			.stage
			.registered_mut::<crate::view::sqlite::SqliteView>(id)
			.and_then(tab_mut)
		{
			tab.focus = None;
			tab.select_when_loaded = Some(tab.model.generation());
		}
		app.render();
	});
}

/// Asks the area's native question `message` (load every row, paste
/// anyway); its button 0 runs `yes`.
fn ask(
	app: &mut Tern,
	message: stencil_window::system::MessageBox,
	yes: impl FnOnce(&mut Tern) + 'static,
) {
	super::message_box_then(app, message, move |app, result| {
		if matches!(result, stencil_window::system::DialogResult::Message { button: 0, .. }) {
			yes(app);
		}
	});
}

/// Loads every row of block `id`'s current tab (DB4S `completeCache`).
pub fn load_all(app: &mut Tern, id: u64) {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	else {
		return;
	};
	let SqliteView { browse, db, .. } = view;
	if let (Some(mut tab), Some(db)) = (browse.tab_mut(), db.as_deref()) {
		tab.model.load_all(db);
	}
}

/// Selects rows `rows` of block `id`'s grid, revealing the first (Plot's
/// selection; DB4S `selectTableLines`).
pub fn select_rows(app: &mut Tern, id: u64, rows: Range<usize>) {
	if rows.is_empty() {
		return;
	}
	with_current(app, id, |grid, ui, model| {
		let total = model.rows();
		if rows.start >= total {
			return;
		}
		grid.select_rows(ui, rows.start, SelectMode::Replace);
		grid.select_rows(ui, (rows.end - 1).min(total - 1), SelectMode::Extend);
		let col = grid.current().map_or(1, |p| p.col);
		grid.scroll_to(ui, model, Pos::new(rows.start, col), false);
	});
	app.render();
}

/// Reads what block `view`'s current tab gives Plot (its columns and
/// rows) with `f`.
pub fn plot_feed<R>(view: &SqliteView, f: impl FnOnce(&plot::Feed<'_>) -> R) -> Option<R> {
	let tab = view.browse.tab()?;
	let total = match tab.model.count() {
		RowCount::Complete(_) => Some(tab.model.rows()),
		_ => None,
	};
	Some(f(&plot::Feed {
		source: (tab.uid, 0),
		table: Some(&tab.table),
		columns: &tab.query.columns,
		rows: plot::Rows::Cache(tab.model.cache()),
		offset: 1,
		total,
		seq: tab.model.seq(),
	}))
}

/// Edit Cell's Apply: writes `value` into `cell` (typed like an inline
/// edit when it is text), then Edit Cell follows the new value.
pub fn apply_cell(app: &mut Tern, id: u64, cell: &cell::CellRef, value: Value) {
	// A new record's field on the phone: the value waits for Insert.
	if super::phone::take_draft(app, id, cell, &value) {
		let mut followed = cell.clone();
		followed.value = value;
		cell::follow(app, id, Some(followed));
		return;
	}
	let Some(table) = cell.table.as_ref() else {
		return;
	};
	edit::write_to(app, id, table, &cell.name, cell.row, &cell.key, value.clone());
	// Edit Cell follows the cell it wrote (the value as typed for the
	// column), whichever tab is current.
	let mut followed = cell.clone();
	followed.value = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| {
			let t = v
				.browse
				.tabs
				.iter()
				.map(|t| t.borrow())
				.find(|t| t.table == *table)?;
			(t.model.lead(cell.row, 0) == Some(&cell.key))
				.then(|| t.model.value(cell.row, cell.column).cloned())
				.flatten()
		})
		.unwrap_or(value);
	cell::follow(app, id, Some(followed));
}

/// Copies block `id`'s selection as `mode`; whether anything was copied.
fn copy_as(app: &mut Tern, id: u64, mode: clipboard::Copy) -> bool {
	let (image, selection) = {
		let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
			return false;
		};
		let Some(tab) = view.browse.tab() else {
			return false;
		};
		let Some(grid) = tab.grid.get(&app.ui) else {
			return false;
		};
		let Some(picked) = clipboard::pick(grid.selection(), |c| grid.is_hidden(c)) else {
			return false;
		};
		let prefs = &app.session.settings.sqlite;
		let look = view.browse.look.borrow();
		let source = edit::CopySource {
			tab:     &tab,
			display: &look.display,
			colors:  &look.colors,
			font:    (prefs.browse_font.as_str(), prefs.browse_font_size),
		};
		let image = (mode == clipboard::Copy::Plain)
			.then(|| clipboard::single_image(&picked, &source))
			.flatten()
			.and_then(|bytes| edit::clipboard_image(bytes));
		(image, grid.selection().clone())
	};
	if let Some(image) = image {
		app.system
			.set_clipboard(stencil_window::ClipboardData { image: Some(image), ..Default::default() });
		if let Some(view) = app
			.stage
			.registered_mut::<crate::view::sqlite::SqliteView>(id)
		{
			view.browse.clip = None;
		}
		return true;
	}
	let mode = match mode {
		clipboard::Copy::Plain => CopyMode::Tsv,
		clipboard::Copy::Headers => CopyMode::TsvWithHeaders,
		clipboard::Copy::Sql => CopyMode::SqlInsert,
	};
	let Some(clip) = (BrowseSource { app, id }).copy(&selection, mode) else {
		return false;
	};
	app.system.set_clipboard(stencil_window::ClipboardData {
		text: Some(clip.text.clone()),
		html: clip.html.clone(),
		..Default::default()
	});
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	{
		view.browse.clip = Some(clip);
	}
	true
}

/// Copies the grid's selection (⌘C); whether it did.
pub fn copy(app: &mut Tern, id: u64) -> bool {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return false;
	};
	if !grid_focused(app, view) {
		return false;
	}
	copy_as(app, id, clipboard::Copy::Plain)
}

/// Pastes clipboard `text` into the selection (⌘V); whether it took it.
pub fn paste(app: &mut Tern, id: u64, text: &str) -> bool {
	edit::paste(app, id, stencil_window::ClipboardData {
		text: Some(text.to_owned()),
		..Default::default()
	})
}

/// Pastes the whole clipboard (text, our HTML stamp, an image) into the
/// selection; whether it took it.
pub fn paste_data(app: &mut Tern, id: u64, data: stencil_window::ClipboardData) -> bool {
	edit::paste(app, id, data)
}

/// ⌘F in the area: opens the find bar; whether it took the key.
pub fn find(app: &mut Tern, id: u64) -> bool {
	find::open(app, id, false);
	true
}

/// The area's `state`: tabs, the current table, the row count's state,
/// the selection, the current cell, editing, find and the column tools.
pub fn state(
	ui: &stencil_ui::Document,
	view: &SqliteView,
	block: &SqliteBlock,
) -> serde_json::Value {
	let browse = &view.browse;
	let tabs: Vec<serde_json::Value> = browse
		.tabs
		.iter()
		.map(|t| {
			let t = t.borrow();
			serde_json::json!({ "uid": t.uid, "table": t.table.to_string() })
		})
		.collect();
	let columns = columns::state(ui, view, block);
	let Some(tab) = browse.tab() else {
		return serde_json::json!({ "tabs": tabs, "current": browse.current, "columns": columns });
	};
	let count = match tab.model.count() {
		RowCount::Unknown => serde_json::json!({ "state": "unknown" }),
		RowCount::Partial(n) => serde_json::json!({ "state": "partial", "rows": n }),
		RowCount::Complete(n) => {
			serde_json::json!({ "state": "complete", "rows": n, "clipped": tab.model.clipped() })
		},
	};
	let Some(grid) = tab.grid.get(ui) else {
		return serde_json::json!({ "tabs": tabs, "current": browse.current, "columns": columns });
	};
	let ranges: Vec<serde_json::Value> = grid
		.selection()
		.ranges()
		.iter()
		.map(|r| serde_json::json!({ "rows": [r.rows.start, r.rows.end], "cols": [r.cols.start, r.cols.end] }))
		.collect();
	let current = grid.current().map(|p| {
		serde_json::json!({
			"row": p.row,
			"col": p.col,
			"column": tab.meta.column(p.col).map(|c| c.name.clone()),
			"value": if p.col == 0 { tab.model.lead(p.row, 0) } else { tab.model.value(p.row, p.col - 1) }.map(|v| v.text().into_owned()),
		})
	});
	let editing = grid.editing().map(|p| {
		serde_json::json!({
			"row": p.row,
			"col": p.col,
			"choices": browse.editing.as_ref().map(edit::Editing::choices),
		})
	});
	serde_json::json!({
		"tabs": tabs,
		"current": browse.current,
		"table": tab.table.to_string(),
		"sql": tab.query.select_sql(true),
		"count": count,
		"loaded": tab.model.cache().loaded(),
		"label": RecordRange::of(ui, &tab).label(),
		"stats": tab.stats,
		"editable": editable(view.writable(), &tab),
		"selection": ranges,
		"cell": current,
		"editing": editing,
		"error": tab.model.error(),
		"find": browse.find.state(),
		"adjust_rows": browse.adjust_rows,
		"columns": columns,
	})
}

/// A cell a script names, written `ROW:COL`: a 1-based row and a column
/// name, `rowid` for the rowid column, or a 1-based column number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellAt {
	/// The row, from 0.
	pub row: usize,
	/// The column as written.
	pub col: String,
}

impl FromStr for CellAt {
	type Err = String;

	fn from_str(s: &str) -> Result<Self, String> {
		let (row, col) = s
			.split_once(':')
			.ok_or_else(|| tr!("sqlite.browse.expected_row_column").into_owned())?;
		let row: usize = row
			.parse()
			.map_err(|_| tr!("sqlite.browse.bad_row_row", row = format!("{:?}", row)))?;
		Ok(Self { row: row.max(1) - 1, col: col.to_owned() })
	}
}

impl fmt::Display for CellAt {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "{}:{}", self.row + 1, self.col)
	}
}

impl Arg for CellAt {}

/// Which Data Browser tab `sqlite browse tab` works on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Grammar)]
pub enum TabOp {
	/// Opens a new tab.
	#[op("new")]
	New,
	/// Closes the current tab.
	#[op("close")]
	Close,
	/// Switches to the `n`th tab (from 1).
	#[op("{n}")]
	Nth(usize),
}

/// The grid column `name` names in `tab` (a column name, `rowid`, or a
/// 1-based number).
#[cfg(native)]
fn column_index(tab: &Tab, name: &str) -> Option<usize> {
	if name == "rowid" {
		return Some(0);
	}
	tab.meta
		.columns
		.iter()
		.position(|c| c.name == name)
		.map(|i| i + 1)
		.or_else(|| {
			name
				.parse::<usize>()
				.ok()
				.filter(|&n| n >= 1 && n <= tab.meta.columns.len())
		})
}

/// A `sqlite browse …` world command.
#[derive(Clone, Debug, PartialEq, Grammar)]
pub enum Script {
	/// Runs a column tools command (filter, sort, hide, format, …).
	#[op(flatten)]
	Columns(columns::Script),
	/// Shows a table or view, by its name or its schema-qualified name.
	#[op("sqlite browse table {name}")]
	Table(String),
	/// Selects a cell, or the range from one cell to another.
	#[op("sqlite browse select {from} [{to}]")]
	Select(CellAt, Option<CellAt>),
	/// Selects rows `from` through `to` (from 1).
	#[op("sqlite browse rows {from} {to}")]
	Rows(usize, usize),
	/// Opens the inline editor on a cell, typing the text when one is given.
	#[op("sqlite browse edit {cell} [{text}]")]
	Edit(CellAt, Option<String>),
	/// Commits the inline editor.
	#[op("sqlite browse commit")]
	Commit,
	/// Edits a cell to the text at once.
	#[op("sqlite browse set {cell} {text...}")]
	Set(CellAt, String),
	/// Runs a Browse Data chord by its id.
	#[op("sqlite browse key {chord}")]
	Key(String),
	/// Copies the selection.
	#[op("sqlite browse copy")]
	Copy,
	/// Copies the selection under a row of column names.
	#[op("sqlite browse copy headers")]
	CopyHeaders,
	/// Copies the selection as `INSERT` statements.
	#[op("sqlite browse copy sql")]
	CopySql,
	/// Pastes text (rows split by newlines, cells by tabs).
	#[op("sqlite browse paste {text...}")]
	Paste(String),
	/// Opens the find bar and finds the text.
	#[op("sqlite browse find {text} [case] [whole] [regex]")]
	Find {
		/// What to find.
		text:  String,
		/// Match case.
		case:  bool,
		/// The whole cell must match.
		whole: bool,
		/// The text is a regular expression.
		regex: bool,
	},
	/// Replaces the current match with the text, or every match with `all`.
	#[op("sqlite browse replace {with} [all]")]
	Replace(String, bool),
	/// Opens a record header's context menu (rows from 1).
	#[op("sqlite browse menu row {row}")]
	MenuRow(usize),
	/// Opens a cell's context menu.
	#[op("sqlite browse menu {cell}")]
	Menu(CellAt),
	/// Opens a new tab, closes the current one or switches to one.
	#[op("sqlite browse tab {tab}")]
	Tab(TabOp),
	/// Goes to a row (from 1).
	#[op("sqlite browse goto {row}")]
	Goto(usize),
	/// Follows a cell's foreign key, as a ⌘⇧-click does.
	#[op("sqlite browse jump {cell}")]
	Jump(CellAt),
	/// Runs a column tools chord by its id (`clear_filters`, …).
	///
	/// Last: its form takes any word after `sqlite browse`.
	#[op("sqlite browse {chord}")]
	ColumnChord(columns::ColumnChord),
}

impl Script {
	/// Runs it on block `id`.
	#[cfg(native)]
	pub fn run(&self, app: &mut Tern, id: u64) -> Result<Settle<Tern>, CommandError> {
		let fail = |m: String| CommandError::Failed(m);
		let pos = |app: &Tern, at: &CellAt| -> Result<Pos, CommandError> {
			let tab = app
				.stage
				.registered::<crate::view::sqlite::SqliteView>(id)
				.and_then(tab)
				.ok_or_else(|| fail(tr!("sqlite.browse.no_table_shows").into_owned()))?;
			let col = column_index(&tab, &at.col).ok_or_else(|| {
				fail(tr!("sqlite.browse.no_column_value", value = format!("{:?}", at.col)))
			})?;
			Ok(Pos::new(at.row, col))
		};
		match self {
			Self::Columns(script) => return script.run(app, id),
			Self::ColumnChord(c) => return c.run(app, id),
			Self::Table(name) => {
				let table = app
					.stage
					.registered::<crate::view::sqlite::SqliteView>(id)
					.and_then(|v| {
						v.schema
							.browsables()
							.into_iter()
							.find(|t| t.name == *name || t.to_string() == *name)
					})
					.ok_or_else(|| {
						fail(tr!(
							"sqlite.browse.no_table_or_view_is_called_name",
							name = format!("{:?}", name)
						))
					})?;
				show_table(app, id, &table);
			},
			Self::Select(a, b) => {
				let a = pos(app, a)?;
				let b = b.as_ref().map(|b| pos(app, b)).transpose()?;
				with_current(app, id, |grid, ui, model| {
					grid.select(ui, a, SelectMode::Replace);
					if let Some(b) = b {
						grid.select(ui, b, SelectMode::Extend);
					}
					grid.scroll_to(ui, model, a, false);
					grid.focus(ui);
				});
				selection_changed(app, id);
			},
			Self::Rows(a, b) => select_rows(app, id, a.saturating_sub(1)..*b),
			Self::Edit(p, text) => {
				let p = pos(app, p)?;
				with_current(app, id, |grid, ui, _| {
					grid.select(ui, p, SelectMode::Replace);
					grid.focus(ui);
				});
				edit::start(app, id, p, text.as_deref());
			},
			Self::Commit => edit::commit_open(app, id),
			Self::Set(p, text) => {
				let p = pos(app, p)?;
				edit::commit(app, id, p.row, p.col, text);
			},
			Self::Key(k) => {
				let chord = Chord::ALL
					.into_iter()
					.find(|c| c.id() == k)
					.ok_or_else(|| {
						fail(tr!("sqlite.browse.no_browse_chord_k", k = format!("{:?}", k)))
					})?;
				focus_grid(app, id);
				run(app, id, chord);
			},
			Self::Copy | Self::CopyHeaders | Self::CopySql => {
				let mode = match self {
					Self::CopyHeaders => clipboard::Copy::Headers,
					Self::CopySql => clipboard::Copy::Sql,
					_ => clipboard::Copy::Plain,
				};
				focus_grid(app, id);
				if !copy_as(app, id, mode) {
					return Err(fail(tr!("sqlite.browse.nothing_selected_to_copy").into_owned()));
				}
			},
			Self::Paste(text) => {
				focus_grid(app, id);
				paste(app, id, text);
			},
			Self::Find { text, case, whole, regex } => {
				let options =
					stencil_db::sqlite::find::Options { case: *case, whole: *whole, regex: *regex };
				find::run(app, id, text, options);
			},
			Self::Replace(with, all) => find::run_replace(app, id, with, *all),
			Self::MenuRow(n) => script_menu(app, id, n.saturating_sub(1), 1, true),
			Self::Menu(at) => {
				let p = pos(app, at)?;
				script_menu(app, id, p.row, p.col, false);
			},
			Self::Tab(TabOp::New) => new_tab(app, id, None),
			Self::Tab(TabOp::Close) => {
				let i = app
					.stage
					.registered::<crate::view::sqlite::SqliteView>(id)
					.map_or_default(|v| v.browse.current);
				close_tab(app, id, i);
			},
			Self::Tab(TabOp::Nth(n)) => set_current(app, id, n.saturating_sub(1)),
			Self::Goto(n) => goto_row(app, id, n.saturating_sub(1)),
			Self::Jump(p) => {
				let p = pos(app, p)?;
				follow_link(app, id, p.row, p.col);
			},
		}
		app.render();
		Ok(Settle::Until { done: super::settled, then: super::world::SETTLE_MS })
	}
}

/// Opens the context menu of record `row` (`header`) or of cell
/// (`row`, `col`) of block `id` as a secondary click there does: the grid
/// takes focus and selects first.
#[cfg(native)]
fn script_menu(app: &mut Tern, id: u64, row: usize, col: usize, header: bool) {
	let Some((root, at)) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.map(|v| (v.browse.root, tab(v).map(|t| app.ui.rect(t.grid.root()).raw())))
	else {
		return;
	};
	let z = crate::view::zoom::factor(app);
	let (x, y) = at.map_or((200.0, 200.0), |r| (r.x + 160.0 * z, r.y + 80.0 * z));
	with_current(app, id, |grid, ui, _| {
		grid.focus(ui);
		if header {
			grid.select_rows(ui, row, SelectMode::Replace);
		} else {
			grid.select(ui, Pos::new(row, col), SelectMode::Replace);
		}
	});
	app.ui.after_layout(root, move |doc| {
		doc.emit(root, BrowseAct::ScriptMenu { row, col, header, x, y });
	});
}

#[cfg(test)]
mod tests {
	use super::{Script, thousands};

	#[cfg(desktop)]
	#[test]
	fn edit_cell_hint_only_names_a_key_that_opens_the_menu_cell() {
		use stencil_kit::grid::Pos;

		use crate::{
			session::sqlite::{Area, Sheet},
			settings::Binding,
			view::{
				Tern, keys,
				sqlite::{
					self, SqliteView,
					host_tests::{shortcut_app, until},
				},
			},
		};

		let (_dir, mut app, id) = shortcut_app([
			("f4", Binding::Many(vec!["palette".into(), "sqlite.sheet.cell".into()])),
			("f6", Binding::Many(vec!["palette".into(), "sqlite.browse.edit_cell".into()])),
			("f7", Binding::One("sqlite.sheet.cell".into())),
		]);
		sqlite::world::Script::Exec("CREATE TABLE t(a); INSERT INTO t VALUES(1),(2);".into())
			.run(&mut app)
			.unwrap();
		until(&mut app, "the table", sqlite::settled);
		sqlite::show_area(&mut app, id, Area::Browse);
		until(&mut app, "the rows", sqlite::settled);
		"sqlite browse select 1:a"
			.parse::<Script>()
			.unwrap()
			.run(&mut app, id)
			.unwrap();

		let cell = Pos::new(0, 1);
		let hint = |app: &Tern, p| {
			let view = app.stage.registered::<SqliteView>(id).unwrap();
			super::edit_cell_keys(app, view, &view.browse.tab().unwrap(), p)
		};
		assert_eq!(hint(&app, cell), ["F7"], "F6 opens the palette");
		assert!(hint(&app, Pos::new(1, 1)).is_empty(), "another cell is current");
		sqlite::cell::follow(&mut app, id, None);
		assert!(hint(&app, cell).is_empty(), "the sheet isn't following this cell");
		super::selection_changed(&mut app, id);
		sqlite::set_sheet(&mut app, id, Some(Sheet::Cell));
		assert!(hint(&app, cell).is_empty(), "F7 would close the sheet");
		app.session
			.settings
			.keybinds
			.insert("f8".into(), Binding::One("sqlite.browse.edit_cell".into()));
		keys::apply(&mut app);
		assert_eq!(hint(&app, cell), ["F8"]);
		assert!(hint(&app, Pos::new(1, 1)).is_empty());
		sqlite::set_sheet(&mut app, id, Some(Sheet::Schema));
		let sheet = app.ui.query_all(".sq-sheet-head button").unwrap()[0];
		app.ui.focus(sheet);
		assert_eq!(hint(&app, cell), ["F7"], "the sheet takes F8 but not the toggle");
	}

	#[test]
	fn scripts_round_trip() {
		for (line, spelled) in [
			("sqlite browse table \"albums\"", "sqlite browse table albums"),
			("sqlite browse select 2:title 4:notes", "sqlite browse select 2:title 4:notes"),
			("sqlite browse select 2:5", "sqlite browse select 2:5"),
			("sqlite browse rows 1 3", "sqlite browse rows 1 3"),
			("sqlite browse edit 2:artist_id", "sqlite browse edit 2:artist_id"),
			("sqlite browse edit 1:title \"New\\tname\"", "sqlite browse edit 1:title \"New\\tname\""),
			("sqlite browse commit", "sqlite browse commit"),
			("sqlite browse set 3:released 1999", "sqlite browse set 3:released 1999"),
			(
				"sqlite browse set 1:title Blue Train (Remastered)",
				"sqlite browse set 1:title \"Blue Train (Remastered)\"",
			),
			("sqlite browse key set_null", "sqlite browse key set_null"),
			("sqlite browse copy", "sqlite browse copy"),
			("sqlite browse copy sql", "sqlite browse copy sql"),
			("sqlite browse paste \"a\\tb\\nc\\td\"", "sqlite browse paste \"a\\tb\\nc\\td\""),
			("sqlite browse find \"Rock\" case whole", "sqlite browse find Rock case whole"),
			("sqlite browse replace \"Pop\" all", "sqlite browse replace Pop all"),
			("sqlite browse menu row 2", "sqlite browse menu row 2"),
			("sqlite browse menu 2:released", "sqlite browse menu 2:released"),
			("sqlite browse tab new", "sqlite browse tab new"),
			("sqlite browse tab 2", "sqlite browse tab 2"),
			("sqlite browse goto 40", "sqlite browse goto 40"),
			("sqlite browse jump 1:artist_id", "sqlite browse jump 1:artist_id"),
			("sqlite browse filter name e", "sqlite browse filter name e"),
			("sqlite browse clear_filters", "sqlite browse clear_filters"),
			("sqlite browse format_toolbar", "sqlite browse format_toolbar"),
			// `#` starts a comment: the color never reaches the command.
			("sqlite browse fmt bg #ffd320", "sqlite browse fmt bg"),
		] {
			let script: Script = line.parse().unwrap_or_else(|e| panic!("{line}: {e}"));
			assert_eq!(script.to_string(), spelled, "{line}");
			assert_eq!(spelled.parse::<Script>(), Ok(script), "{spelled}");
		}
	}

	#[test]
	fn thousands_group_digits() {
		assert_eq!(thousands(0), "0");
		assert_eq!(thousands(999), "999");
		assert_eq!(thousands(3201), "3,201");
		assert_eq!(thousands(10_000_000), "10,000,000");
	}

	#[test]
	fn rows_grow_only_for_fonts_that_need_it() {
		assert_eq!(super::row_height(10), stencil_kit::grid::ROW_HEIGHT);
		assert_eq!(super::row_height(0), stencil_kit::grid::ROW_HEIGHT);
		assert!(super::row_height(24) > stencil_kit::grid::ROW_HEIGHT);
	}
}
