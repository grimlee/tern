//! The Database Structure area (DB4S's first tab) and the Schema sheet.
//!
//! The sheet is DB4S's DB Schema dock: every table, index, view and trigger of
//! each schema the connection sees (`main` at the top, then `temp` and each
//! attached database as a node of its own), with their `CREATE` statements;
//! tables and views unfold into their fields (key and link marks on primary-
//! and foreign-key columns), indices into their columns with their order.
//!
//! ```text
//! .sq-area.sq-structure
//!   .sq-st-bar     Create table · Create index · Modify · Delete │ Row counts · Refresh
//!   .sq-st-head    Name | Type | Schema
//!   .sq-st-list    sections (Tables 8 …) of rows; schema nodes; field rows
//! .sq-sheet-pane.sq-schema
//!   .sq-st-list.compact   the same rows, names and types only
//! ```
//!
//! Selection is a tree's: a press selects a row, ⌘ adds or removes one, ⇧
//! extends a range (⇧↑↓ too); ←/→ fold, ⏎ browses a table or view, ⌫
//! deletes (asking with DB4S's text and the `DROP` it runs), ⌘C copies the
//! `CREATE` statement (in the Schema sheet: the selection as a drop would
//! insert it), ⇧F10 or a secondary press opens the row's menu: Browse,
//! Modify (Edit Table/Index, or a view's or trigger's SQL in a new Execute
//! tab), Create index, Delete, Detach (attached databases), Copy create
//! statement, Copy name, Export as CSV/JSON, and in the sheet DB4S's
//! Clipboard/Drop options.
//!
//! Dragging rows out carries text: from the name column the names as the
//! drop options say (just names, a `SELECT` or an `INSERT`, qualified,
//! quoted: [`drop_text`]); from the Schema column the `CREATE` statements,
//! with every row of a table as `INSERT`s. Text dropped onto the listing
//! from elsewhere (another block's tables) runs as SQL, as DB4S copies
//! tables between databases.

use std::{
	borrow::Cow,
	collections::{HashMap, HashSet},
	rc::Rc,
};

use stencil_db::sqlite::{
	conn::ObjectKind,
	ident::{self, ObjectId},
	ops::{Failed, Op, Reply, Ticket},
	project::ExpandedItem,
	schema::{Objects, Schema},
};
#[cfg(native)]
use stencil_harness::{CommandError, Settle};
use stencil_i18n::tr;
use stencil_kit::{
	MenuItem, SelectMode, Selection, ToastLevel, TreeDriver, TreeNav, TreeNavAction, TreeNavRow,
	TreeNodes, TreeSelectMode,
};
use stencil_math::Vec2;
use stencil_ui::{
	Document, DragData, DragOps, DropOp, Event, Key, NodeId, PointerButton, RetainedComponent, Tag,
	css::Length, ui,
};
use stencil_window::{
	grammar::Grammar,
	system::{MessageBox, MessageKind},
};
use tern_icons::Icon;

use super::{Inbox, Reload, SqliteView, browse, dialogs, execute, tools};
use crate::{
	session::sqlite::{Area, SqliteBlock},
	settings::sqlite::{DropSettings, SqliteSettings},
	view::{
		Tern,
		keymap::{self, SqliteChord, sqlite::structure::Key as Chord},
		menus::{self, RowButton, icon_row},
	},
};

/// Pointer travel (px) before a press on a row becomes a drag.
const DRAG_THRESHOLD: f32 = 4.0;

/// The kinds of objects, in the order the area lists them (DB4S's group
/// order, which project files number expanded rows by).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
	/// Tables.
	Table,
	/// Indices.
	Index,
	/// Views.
	View,
	/// Triggers.
	Trigger,
}

impl Kind {
	/// Every kind, in listing order (DB4S's).
	pub const ALL: [Self; 4] = [Self::Table, Self::Index, Self::View, Self::Trigger];

	/// The section's title.
	fn plural(self) -> std::borrow::Cow<'static, str> {
		match self {
			Self::Table => tr!("sqlite.structure.tables"),
			Self::Index => tr!("sqlite.structure.indices"),
			Self::View => tr!("sqlite.structure.views"),
			Self::Trigger => tr!("sqlite.structure.triggers"),
		}
	}

	/// Its name in `state`, world commands and sentences (`table`).
	pub const fn code(self) -> &'static str {
		match self {
			Self::Table => "table",
			Self::Index => "index",
			Self::View => "view",
			Self::Trigger => "trigger",
		}
	}

	/// The engine's kind for `DROP`.
	const fn object_kind(self) -> ObjectKind {
		match self {
			Self::Table => ObjectKind::Table,
			Self::Index => ObjectKind::Index,
			Self::View => ObjectKind::View,
			Self::Trigger => ObjectKind::Trigger,
		}
	}

	/// Whether Browse shows it (tables and views).
	const fn browsable(self) -> bool {
		matches!(self, Self::Table | Self::View)
	}
}

/// What a row of the listing is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
	/// A schema other than `main` (`temp`, an attached database): its
	/// name.
	Schema(String),
	/// An object.
	Object(Kind, ObjectId),
	/// A field of a table or view, or a column of an index: its object's
	/// kind and id, and its name.
	Field(Kind, ObjectId, String),
}

impl Item {
	/// The object it is or belongs to.
	const fn object(&self) -> Option<(Kind, &ObjectId)> {
		match self {
			Self::Schema(_) => None,
			Self::Object(kind, id) | Self::Field(kind, id, _) => Some((*kind, id)),
		}
	}

	/// The table or view Browse shows for it.
	fn browsable(&self) -> Option<&ObjectId> {
		self
			.object()
			.filter(|(kind, _)| kind.browsable())
			.map(|(_, id)| id)
	}

	/// Its name as Copy name copies it.
	fn name(&self) -> &str {
		match self {
			Self::Schema(name) | Self::Field(_, _, name) => name,
			Self::Object(_, id) => &id.name,
		}
	}

	/// How `state` and world commands spell it: `main.table.albums`,
	/// `main.table.albums/title`, `aux`.
	fn spelled(&self) -> String {
		match self {
			Self::Schema(name) => name.clone(),
			Self::Object(kind, id) => format!("{}.{}.{}", id.schema, kind.code(), id.name),
			Self::Field(kind, id, field) => {
				format!("{}.{}.{}/{field}", id.schema, kind.code(), id.name)
			},
		}
	}
}

/// The text a drop of `items` onto the SQL editor inserts.
///
/// (DB4S
/// `DbStructureModel::mimeData` for names): each item's name as `opts`
/// say (schema-qualified, quoted), fields joined by `, `; when every item
/// is a field of one table (or one table) and the options ask, a `SELECT`
/// of them or an `INSERT` with `?name` parameters instead.
pub fn drop_text(items: &[Item], opts: DropSettings) -> String {
	let name = |domain: &str, object: &str, field: &str| {
		let q = |s: &str| {
			if opts.quoted {
				ident::quote(s)
			} else {
				s.to_owned()
			}
		};
		let mut out = String::new();
		if (domain != "main" && opts.qualified) || object.is_empty() {
			out.push_str(&q(domain));
			out.push('.');
		}
		if !object.is_empty() && (opts.qualified || field.is_empty()) {
			out.push_str(&q(object));
			out.push('.');
		}
		if !field.is_empty() {
			out.push_str(&q(field));
			out.push_str(", ");
		}
		out
	};
	let object_name = |id: &ObjectId, field: &str| {
		if !id.is_duckdb() {
			return name(&id.schema, &id.name, field);
		}
		if field.is_empty() {
			format!("{}.", id.qualified())
		} else {
			format!(
				"{}{}, ",
				if opts.qualified && !opts.insert {
					format!("{}.", id.qualified())
				} else {
					String::new()
				},
				ident::quote_double(field)
			)
		}
	};
	let mut names = String::new();
	let mut params = String::new();
	// The one table every item belongs to: `None` none yet, `Some("")`
	// none can be, `Some("*")` several.
	let mut table: Option<String> = None;
	let mut kinds: Option<&str> = None;
	let note_table = |t: String, table: &mut Option<String>| match table {
		Some(have) if *have != t => *have = String::from("*"),
		Some(_) => {},
		None => *table = Some(t),
	};
	for item in items {
		let kind = match item {
			Item::Schema(_) => "database",
			Item::Field(..) => "field",
			Item::Object(kind, _) => kind.code(),
		};
		kinds = match kinds {
			None => Some(kind),
			Some(k) if k == kind => Some(k),
			Some(_) => Some("*"),
		};
		match item {
			Item::Field(_, id, field) => {
				names.push_str(&object_name(id, field));
				params.push('?');
				params.push_str(field);
				params.push_str(", ");
				note_table(object_name(id, ""), &mut table);
			},
			Item::Object(Kind::Table, id) => {
				let t = object_name(id, "");
				names.push_str(&t);
				note_table(t, &mut table);
			},
			Item::Schema(schema) => {
				table = Some(String::new());
				names.push_str(&name(schema, "", ""));
			},
			Item::Object(_, id) => {
				table = Some(String::new());
				names.push_str(&object_name(id, ""));
			},
		}
	}
	let chop = |s: &mut String| {
		if s.ends_with(", ") {
			s.truncate(s.len() - 2);
		} else if s.ends_with('.') {
			s.pop();
		}
	};
	chop(&mut names);
	chop(&mut params);
	let mut table = table.unwrap_or_default();
	if table.ends_with('.') {
		table.pop();
	}
	if table.is_empty() || table == "*" {
		return names;
	}
	match (kinds, opts.select_query, opts.insert) {
		(Some("field"), true, _) => format!("SELECT {names} FROM {table};\n"),
		(Some("table"), true, _) => format!("SELECT * FROM {table};"),
		(Some("field"), false, true) => format!("INSERT INTO {table} ({names}) VALUES ({params});\n"),
		(Some("table"), false, true) => format!("INSERT INTO {table} DEFAULT VALUES;\n"),
		_ => names,
	}
}

/// The `UNION` query counting every table's and view's rows in `main`
/// (DB4S Show Row Counts); `None` without any.
pub fn row_counts_sql(schema: &Schema) -> Option<String> {
	let objects = schema.schemata.get("main")?;
	let parts: Vec<String> = objects
		.tables
		.keys()
		.map(|n| (n, "table"))
		.chain(objects.views.keys().map(|n| (n, "view")))
		.map(|(name, kind)| {
			format!(
				"SELECT {} AS \"name\", '{kind}' AS \"type\", COUNT(*) AS \"rows\" FROM {}",
				ident::string(name),
				if schema.duck_namespaces.is_empty() {
					ident::quote(name)
				} else {
					schema.object_id("main", name).qualified()
				}
			)
		})
		.collect();
	(!parts.is_empty()).then(|| parts.join("\nUNION "))
}

/// The SQL DB4S opens for editing a view or trigger: drop it, then create
/// it again as stored.
pub fn edit_sql(kind: Kind, id: &ObjectId, sql: &str) -> String {
	let sql = sql.trim_end().trim_end_matches(';');
	match kind {
		Kind::View => format!("DROP VIEW IF EXISTS {};\n{sql};\n", id.qualified()),
		_ => format!("DROP TRIGGER {};\n{sql};\n", id.qualified()),
	}
}

/// A row as the listing keeps it.
struct Row {
	/// Its key in folds and the selection.
	key:  String,
	/// What it is.
	item: Item,
	/// Its node.
	node: NodeId,
	/// What Copy create statement copies: the object's `CREATE`, a
	/// field's definition, a database's file.
	sql:  String,
}

/// A press on a row that may become a drag.
struct Press {
	/// Where it started.
	at:       Vec2,
	/// It pressed the Schema (SQL) column: the drag carries statements.
	sql:      bool,
	/// The row pressed inside a larger selection: selected alone when the
	/// press ends without a drag.
	collapse: Option<String>,
	/// The statements (and rows) a drag from the Schema column carries,
	/// read from the engine before the drag starts.
	carried:  Carried,
}

/// What a drag of statements carries, while it is read.
enum Carried {
	/// Not asked yet.
	Unasked,
	/// Asked: the op.
	Asked(Ticket),
	/// Read.
	Ready(String),
}

/// A list of objects mounted somewhere (the area, the sheet).
struct Listing {
	/// The scrolling list (`TreeList`; focusable: it takes ↑↓ ←→).
	list:      NodeId,
	/// Unfolded objects (their keys).
	open:      HashSet<String>,
	/// Folded schema nodes and sections (their keys).
	shut:      HashSet<String>,
	/// The selected row keys, cursor and range anchor.
	selection: Selection<String>,
	/// Keyboard navigation and type-ahead state.
	nav:       TreeNav,
	/// Every selectable row in order.
	rows:      Rc<[Row]>,
	/// Bumped by folds.
	folds:     u64,
	/// An armed press.
	press:     Option<Press>,
	/// A drag out of it is in progress.
	dragging:  bool,
	/// The project's expanded rows were applied.
	restored:  bool,
	/// The font size (pt) the list shows (Settings › Databases).
	font:      u8,
}

impl Listing {
	/// Takes the statements an armed press asked for from `inbox`; whether
	/// they landed.
	fn poll(&mut self, inbox: &mut Inbox) -> bool {
		let Some(press) = &mut self.press else {
			return false;
		};
		let Carried::Asked(ticket) = press.carried else {
			return false;
		};
		let Some(reply) = inbox.take_ticket(ticket) else {
			return false;
		};
		press.carried = Carried::Ready(match reply {
			Reply::Text(Ok(text)) => text,
			Reply::Text(Err(message)) => {
				tracing::warn!(error = %message, "couldn't read the dragged tables' rows");
				String::new()
			},
			other => {
				tracing::warn!(?other, "a drag's statements got an unexpected reply");
				String::new()
			},
		});
		true
	}

	/// An empty listing in `list`.
	fn new(list: NodeId) -> Self {
		Self {
			list,
			open: HashSet::new(),
			shut: HashSet::new(),
			selection: Selection::new(),
			nav: TreeNav::default(),
			rows: Rc::default(),
			folds: 0,
			press: None,
			dragging: false,
			restored: false,
			font: 0,
		}
	}

	/// Records the font size (pt) the list shows (Settings › Databases).
	const fn set_font(&mut self, pt: u8) {
		self.font = pt;
	}

	/// The current row.
	fn current(&self) -> Option<&Row> {
		let key = self.selection.cursor()?;
		self.rows.iter().find(|r| &r.key == key)
	}

	/// The selected rows, in listing order.
	fn picked(&self) -> Vec<&Row> {
		self
			.rows
			.iter()
			.filter(|r| self.selection.contains(&r.key))
			.collect()
	}

	/// Selects `key` alone.
	fn select(&mut self, key: &str) {
		self.selection.select_only(key.to_owned());
	}

	/// Extends the selection over the visible rows.
	fn extend(&mut self, key: &str) {
		let order: Vec<_> = self.rows.iter().map(|r| r.key.clone()).collect();
		self.selection.extend_to(key.to_owned(), &order);
	}

	/// Adds or removes `key` from the selection.
	fn toggle(&mut self, key: &str) {
		self.selection.toggle(key.to_owned());
	}
}

/// Row counts as the area shows them (DB4S Show Row Counts, inline).
#[derive(Default)]
struct Counts {
	/// Shown.
	on:      bool,
	/// The counts by table or view name in `main`.
	by_name: HashMap<String, u64>,
	/// A count's error.
	error:   Option<String>,
	/// The schema and data sequences they were counted at.
	at:      Option<(u64, u64)>,
	/// The counts in flight, by name.
	pending: Vec<(String, Ticket)>,
	/// The counts of the round in flight that landed; they replace
	/// `by_name` once the last one did.
	round:   HashMap<String, u64>,
}

impl Counts {
	/// Takes the counts that landed from `inbox`; whether any did.
	fn poll(&mut self, inbox: &mut Inbox) -> bool {
		let mut landed = false;
		let mut i = 0;
		while i < self.pending.len() {
			let Some(reply) = inbox.take_ticket(self.pending[i].1) else {
				i += 1;
				continue;
			};
			let (name, _) = self.pending.remove(i);
			landed = true;
			match reply {
				Reply::Counted(Ok(rows)) => {
					self.round.insert(name, rows);
				},
				Reply::Counted(Err(Failed::Sql(e))) => self.error = Some(e),
				Reply::Counted(Err(Failed::Stale)) => {},
				other => {
					self.error = Some(tr!(
						"sqlite.structure.unexpected_reply_other",
						other = format!("{other:?}")
					));
				},
			}
		}
		if landed && self.pending.is_empty() {
			self.by_name = std::mem::take(&mut self.round);
		}
		landed
	}
}

#[derive(Clone, PartialEq, Eq)]
enum FieldMark {
	None,
	Key,
	ForeignKey,
}

#[derive(Clone, PartialEq, Eq)]
enum CountBadge {
	Off,
	Skeleton,
	Value(String),
	Error(String),
}

#[derive(Clone, PartialEq, Eq)]
enum TreeEntry {
	Empty {
		sheet: bool,
	},
	Schema {
		key:   String,
		name:  String,
		file:  String,
		shut:  bool,
		sheet: bool,
	},
	Section {
		key:    String,
		kind:   Kind,
		count:  usize,
		shut:   bool,
		nested: bool,
		sheet:  bool,
	},
	Object {
		key:       String,
		kind:      Kind,
		id:        ObjectId,
		sql_shown: String,
		sql:       String,
		foldable:  bool,
		open:      bool,
		nested:    bool,
		count:     CountBadge,
		sheet:     bool,
	},
	Field {
		key:    String,
		kind:   Kind,
		id:     ObjectId,
		name:   String,
		ty:     String,
		sql:    String,
		mark:   FieldMark,
		nested: bool,
		sheet:  bool,
	},
}

impl TreeEntry {
	fn dom_key(&self) -> String {
		match self {
			Self::Empty { .. } => String::from("__empty__"),
			Self::Schema { key, .. } => format!("schema:{key}"),
			Self::Section { key, .. } => format!("sec:{key}"),
			Self::Object { key, .. } => format!("obj:{key}"),
			Self::Field { key, .. } => format!("fld:{key}"),
		}
	}

	fn as_row(&self, node: NodeId) -> Option<Row> {
		match self {
			Self::Schema { key, name, file, .. } => Some(Row {
				key: key.clone(),
				item: Item::Schema(name.clone()),
				node,
				sql: file.clone(),
			}),
			Self::Object { key, kind, id, sql, .. } => Some(Row {
				key: key.clone(),
				item: Item::Object(*kind, id.clone()),
				node,
				sql: sql.clone(),
			}),
			Self::Field { key, kind, id, name, sql, .. } => Some(Row {
				key: key.clone(),
				item: Item::Field(*kind, id.clone(), name.clone()),
				node,
				sql: sql.clone(),
			}),
			Self::Empty { .. } | Self::Section { .. } => None,
		}
	}
}

#[derive(Clone)]
enum StructureAct {
	CreateTable,
	CreateIndex,
	Modify,
	Delete,
	ToggleCounts,
	Refresh,
	RowPress {
		sheet:     bool,
		key:       String,
		secondary: bool,
		chev:      bool,
		sql:       bool,
		mode:      SelectMode,
		x:         f32,
		y:         f32,
	},
	RowFold {
		sheet: bool,
		key:   String,
	},
	SectionPress {
		sheet: bool,
		key:   String,
	},
}

#[derive(Clone, Default, PartialEq, Eq)]
struct TreeListProps {
	sheet:   bool,
	font:    u8,
	entries: Vec<TreeEntry>,
}

struct TreeListState {
	props:         TreeListProps,
	content_dirty: bool,
	font_dirty:    bool,
	rows:          Rc<[Row]>,
}

struct TreeList;

impl RetainedComponent for TreeList {
	type Action = std::convert::Infallible;
	type Props<'a> = TreeListProps;
	type State = TreeListState;

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Div);
		doc.add_class(root, "sq-st-list");
		if props.sheet {
			doc.add_class(root, "compact");
		}
		doc.set_attr(root, "role", "tree");
		doc.set_attr(
			root,
			"aria-label",
			if props.sheet {
				tr!("sqlite.structure.schema")
			} else {
				tr!("sqlite.structure.database_structure")
			},
		);
		doc.set_attr(root, "aria-multiselectable", "true");
		doc.set_attr(root, "tabindex", "0");
		doc.append(parent, root);
		let font_dirty = props.font != 0;
		let content_dirty = !props.entries.is_empty();
		(root, TreeListState { props, content_dirty, font_dirty, rows: Rc::default() })
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut Self::State, props: Self::Props<'_>) {
		if state.props.font != props.font {
			state.font_dirty = true;
		}
		if state.props.sheet != props.sheet || state.props.entries != props.entries {
			state.content_dirty = true;
		}
		state.props = props;
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut Self::State) {
		if state.font_dirty {
			state.font_dirty = false;
			if state.props.font != 0 {
				let px = (f32::from(state.props.font.clamp(6, 32)) * 4.0 / 3.0).round();
				doc.style(root).var("--sq-st-fs", Length::Px(px));
			}
		}
		if !state.content_dirty {
			return;
		}
		state.content_dirty = false;
		let items: Vec<(NodeId, String, &TreeEntry)> = state
			.props
			.entries
			.iter()
			.map(|entry| (root, entry.dom_key(), entry))
			.collect();
		doc.reconcile_children(
			root,
			items,
			|doc, parent, _key, entry| {
				let node = doc.create(Tag::Div);
				doc.append(parent, node);
				patch_tree_entry(doc, node, entry);
				node
			},
			|doc, node, _key, entry| {
				patch_tree_entry(doc, node, entry);
			},
		);
		state.rows = doc
			.children(root)
			.iter()
			.copied()
			.zip(&state.props.entries)
			.filter_map(|(node, entry)| entry.as_row(node))
			.collect();
	}
}

fn emit_row_press(doc: &mut Document, ev: &mut Event, sheet: bool, key: &str) {
	let secondary =
		ev.button == PointerButton::Secondary || (cfg!(target_os = "macos") && ev.mods.secondary);
	if ev.button != PointerButton::Primary && !secondary {
		return;
	}
	if secondary {
		ev.prevent();
	}
	ev.stop();
	let chev = doc.closest(ev.target, ".sq-st-chev").is_some();
	let sql = doc.closest(ev.target, ".sql").is_some();
	doc.emit(ev.current, StructureAct::RowPress {
		sheet,
		key: key.to_owned(),
		secondary,
		chev,
		sql,
		mode: SelectMode::of(ev.mods),
		x: ev.x,
		y: ev.y,
	});
}

fn patch_tree_entry(doc: &mut Document, node: NodeId, entry: &TreeEntry) {
	match entry {
		TreeEntry::Empty { sheet } => {
			let act = StructureAct::CreateTable;
			ui!(patch doc, node =>
				<div class="sq-empty">
					<span class="sq-ring"><i:database/></span>
					<div class="sq-empty-t">{tr!("sqlite.structure.no_tables_yet")}</div>
					<div class="sq-empty-s">{tr!("sqlite.structure.create_the_first_one_write_create_table")}</div>
					<button class="btn sm" class:off={*sheet} on:click={act}>{tr!("sqlite.structure.create_table_2")}</button>
				</div>
			);
		},
		TreeEntry::Schema { key, name, file, shut, sheet } => {
			let label = if name == "temp" {
				tr!("sqlite.structure.temporary").into_owned()
			} else {
				name.clone()
			};
			let title = if file.is_empty() {
				name.clone()
			} else {
				file.clone()
			};
			let k1 = key.clone();
			let k2 = key.clone();
			let sh = *shut;
			let is_sheet = *sheet;
			ui!(patch doc, node =>
				<div class="sq-st-row db" class:open={!sh} role="treeitem"
					aria-expanded={if sh { "false" } else { "true" }}
					title={title}
					on:pointerdown={move |doc, ev| emit_row_press(doc, ev, is_sheet, &k1)}
					on:dblclick={move |doc, ev| doc.emit(ev.current, StructureAct::RowFold { sheet: is_sheet, key: k2.clone() })}>
					<span class="sq-st-c name">
						<span class="sq-st-chev"><i:chev-r/></span>
						<span class="sq-st-ic"><i:database/></span>
						<span class="sq-st-n">{label}</span>
					</span>
					<span class="sq-st-c type">{tr!("sqlite.structure.database")}</span>
					<span class="sq-st-c sql mono">{file.clone()}</span>
				</div>
			);
		},
		TreeEntry::Section { key, kind, count, shut, nested, sheet } => {
			let k1 = key.clone();
			let is_sheet = *sheet;
			ui!(patch doc, node =>
				<div class="sq-st-sec" class:none={*count == 0} class:open={!shut} class:nested={*nested} role="presentation"
					on:pointerdown={move |doc, ev| {
						if ev.button == PointerButton::Primary {
							ev.stop();
							doc.emit(ev.current, StructureAct::SectionPress { sheet: is_sheet, key: k1.clone() });
						}
					}}>
					<span class="sq-st-chev"><i:chev-r/></span>
					<span class="lbl">{kind.plural()}</span>
					<span class="n">{count.to_string()}</span>
				</div>
			);
		},
		TreeEntry::Object { key, kind, id, sql_shown, sql, foldable, open, nested, count, sheet } => {
			let k1 = key.clone();
			let k2 = key.clone();
			let is_sheet = *sheet;
			let (cnt_text, cnt_bad, cnt_sk, cnt_off, cnt_title) = match count {
				CountBadge::Off => (String::new(), false, false, true, None),
				CountBadge::Skeleton => (String::new(), false, true, false, None),
				CountBadge::Value(s) => (s.clone(), false, false, false, None),
				CountBadge::Error(e) => (String::from("!"), true, false, false, Some(e.clone())),
			};
			ui!(patch doc, node =>
				<div class="sq-st-row obj"
					class:table={*kind == Kind::Table}
					class:index={*kind == Kind::Index}
					class:view={*kind == Kind::View}
					class:trigger={*kind == Kind::Trigger}
					class:nested={*nested}
					class:open={*open}
					role="treeitem"
					aria-expanded={(*foldable).then_some(if *open { "true" } else { "false" })}
					title={sql.clone()}
					on:pointerdown={move |doc, ev| emit_row_press(doc, ev, is_sheet, &k1)}
					on:dblclick={move |doc, ev| doc.emit(ev.current, StructureAct::RowFold { sheet: is_sheet, key: k2.clone() })}>
					<span class="sq-st-c name">
						<span class="sq-st-chev" class:off={!foldable}><i:chev-r/></span>
						<span class="sq-st-ic">
							match kind {
								Kind::Table => <i:grid/>,
								Kind::Index => <i:key/>,
								Kind::View => <i:eye/>,
								Kind::Trigger => <i:bolt/>,
							}
						</span>
						<span class="sq-st-n">{id.name.clone()}</span>
						<span class="sq-st-count" class:bad={cnt_bad} class:sk={cnt_sk} class:off={cnt_off} title={cnt_title}>{cnt_text}</span>
					</span>
					<span class="sq-st-c type">{kind.code()}</span>
					<span class="sq-st-c sql mono">{sql_shown.clone()}</span>
				</div>
			);
		},
		TreeEntry::Field { key, name, ty, sql, mark, nested, sheet, .. } => {
			let k1 = key.clone();
			let is_sheet = *sheet;
			let mark_title = match mark {
				FieldMark::Key => Some(tr!("sqlite.structure.primary_key")),
				FieldMark::ForeignKey => Some(tr!("sqlite.structure.foreign_key")),
				FieldMark::None => None,
			};
			ui!(patch doc, node =>
				<div class="sq-st-row field" class:nested={*nested} role="treeitem"
					on:pointerdown={move |doc, ev| emit_row_press(doc, ev, is_sheet, &k1)}>
					<span class="sq-st-c name">
						<span class="sq-st-mk" title={mark_title}>
							if *mark == FieldMark::Key {
								<i:key/>
							} else if *mark == FieldMark::ForeignKey {
								<i:link/>
							}
						</span>
						<span class="sq-st-n">{name.clone()}</span>
					</span>
					<span class="sq-st-c type">{ty.clone()}</span>
					<span class="sq-st-c sql mono">{sql.clone()}</span>
				</div>
			);
		},
	}
}

#[derive(Clone, Default, PartialEq, Eq)]
struct StructureBarProps {
	writable:      bool,
	counts_on:     bool,
	modify_label:  String,
	delete_label:  String,
	modify_title:  String,
	delete_title:  String,
	can_modify:    bool,
	can_delete:    bool,
	counts_title:  String,
	refresh_title: String,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct StructureProps {
	empty_schema: bool,
	bar:          StructureBarProps,
	tree:         TreeListProps,
}

struct StructurePaneState {
	props:     StructureProps,
	bar_dirty: bool,
	list:      NodeId,
}

struct StructurePane;

impl RetainedComponent for StructurePane {
	type Action = StructureAct;
	type Props<'a> = StructureProps;
	type State = StructurePaneState;

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Section);
		doc.add_class(root, "sq-area");
		doc.add_class(root, "sq-structure");
		doc.set_attr(root, "aria-label", tr!("sqlite.structure.database_structure"));
		doc.append(parent, root);
		(root, StructurePaneState { props, bar_dirty: true, list: NodeId::default() })
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut Self::State, props: Self::Props<'_>) {
		if state.props.empty_schema != props.empty_schema || state.props.bar != props.bar {
			state.bar_dirty = true;
		}
		state.props = props;
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut Self::State) {
		if !state.bar_dirty && state.list != NodeId::default() {
			doc.patch_component::<TreeList>(state.list, state.props.tree.clone());
			return;
		}
		state.bar_dirty = false;
		let p = &state.props;
		let b = &p.bar;
		let tree = p.tree.clone();
		let create_dis = (!b.writable).then_some("");
		let modify_dis = (!b.can_modify).then_some("");
		let delete_dis = (!b.can_delete).then_some("");
		ui!(patch doc, root =>
			<section class="sq-area sq-structure" aria-label={tr!("sqlite.structure.database_structure")}>
				<div class="sq-st-bar" role="toolbar" aria-label={tr!("sqlite.structure.structure")}>
					<button class="sq-tb" disabled={create_dis} title={tr!("sqlite.structure.create_a_table")}
						on:click={StructureAct::CreateTable}>
						<i:plus/><span class="lbl">{tr!("sqlite.structure.create_table")}</span>
					</button>
					<button class="sq-tb" disabled={create_dis} title={tr!("sqlite.structure.create_an_index")}
						on:click={StructureAct::CreateIndex}>
						<i:key/><span class="lbl">{tr!("sqlite.structure.create_index")}</span>
					</button>
					<span class="sq-tb-sep"/>
					<button class="sq-tb" disabled={modify_dis} title={b.modify_title.clone()}
						on:click={StructureAct::Modify}>
						<i:pen/><span class="lbl">{b.modify_label.clone()}</span>
					</button>
					<button class="sq-tb danger" disabled={delete_dis} title={b.delete_title.clone()}
						on:click={StructureAct::Delete}>
						<i:trash/><span class="lbl">{b.delete_label.clone()}</span>
					</button>
					<span class="sq-sp"/>
					<button class="sq-tb" class:on={b.counts_on} role="switch"
						aria-checked={if b.counts_on { "true" } else { "false" }}
						title={b.counts_title.clone()}
						on:click={StructureAct::ToggleCounts}>
						<i:hash/><span class="lbl">{tr!("sqlite.structure.row_counts")}</span>
					</button>
					<button class="sq-tb icon" aria-label={tr!("sqlite.structure.refresh")}
						title={b.refresh_title.clone()}
						on:click={StructureAct::Refresh}><i:repeat/></button>
				</div>
				<div class="sq-st-head" class:off={p.empty_schema}>
					<span class="sq-st-c name">{tr!("sqlite.structure.name")}</span>
					<span class="sq-st-c type">{tr!("sqlite.structure.type")}</span>
					<span class="sq-st-c sql">{tr!("sqlite.structure.schema")}</span>
				</div>
				<TreeList ref={&mut state.list} props={tree}/>
			</section>
		);
	}
}

struct SchemaSheetPaneState {
	tree: TreeListProps,
	list: NodeId,
}

struct SchemaSheetPane;

impl RetainedComponent for SchemaSheetPane {
	type Action = StructureAct;
	type Props<'a> = TreeListProps;
	type State = SchemaSheetPaneState;

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Section);
		doc.add_class(root, "sq-sheet-pane");
		doc.add_class(root, "sq-schema");
		doc.set_attr(root, "aria-label", tr!("sqlite.structure.schema"));
		doc.append(parent, root);
		(root, SchemaSheetPaneState { tree: props, list: NodeId::default() })
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut Self::State, props: Self::Props<'_>) {
		state.tree = props;
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut Self::State) {
		if state.list != NodeId::default() {
			doc.patch_component::<TreeList>(state.list, state.tree.clone());
			return;
		}
		let tree = state.tree.clone();
		ui!(patch doc, root =>
			<section class="sq-sheet-pane sq-schema" aria-label={tr!("sqlite.structure.schema")}>
				<TreeList ref={&mut state.list} props={tree}/>
			</section>
		);
	}
}

/// The Database Structure area.
pub struct StructureView {
	/// `.sq-area.sq-structure` (`StructurePane`).
	pub root:  NodeId,
	/// The objects.
	listing:   Listing,
	/// Row counts.
	counts:    Counts,
	/// Each schema's file (`PRAGMA database_list`).
	files:     HashMap<String, String>,
	/// The schema sequence the files were read at.
	files_at:  Option<u64>,
	/// The files in flight.
	files_job: Option<Ticket>,
	/// Bumped whenever counts or files land.
	facts:     u64,
	/// Tools, project and dialogs state (`tools`).
	pub tools: tools::Tools,
}

impl StructureView {
	/// The objects list (the area's keyboard home).
	pub const fn list(&self) -> NodeId {
		self.listing.list
	}

	/// Table or view `name`'s row count in `main`, once counted (the phone's
	/// database page counts them always).
	pub fn row_count(&self, name: &str) -> Option<u64> {
		self.counts.by_name.get(name).copied()
	}

	/// Bumped whenever row counts or database files land.
	pub const fn facts(&self) -> u64 {
		self.facts
	}

	/// Each attached schema's file (`PRAGMA database_list`).
	pub const fn files(&self) -> &HashMap<String, String> {
		&self.files
	}

	/// Whether it waits for a job of its own.
	pub const fn busy(&self) -> bool {
		!self.counts.pending.is_empty() || self.files_job.is_some() || self.tools.busy()
	}

	/// Takes its ops' results from `inbox`; whether any landed.
	pub fn poll(&mut self, inbox: &mut Inbox) -> bool {
		let counted = self.counts.poll(inbox);
		if counted {
			self.facts += 1;
		}
		let listed = if let Some(reply) = inbox.take(&mut self.files_job) {
			self.files = match reply {
				Reply::Databases(Ok(list)) => list.into_iter().collect(),
				_ => HashMap::new(),
			};
			self.facts += 1;
			true
		} else {
			false
		};
		let dragged = self.listing.poll(inbox);
		counted || listed || dragged
	}
}

/// The Schema sheet: the same listing beside another area.
pub struct SchemaSheet {
	/// `.sq-sheet-pane.sq-schema`.
	pub root: NodeId,
	/// The objects.
	listing:  Listing,
}

impl SchemaSheet {
	/// Takes its listing's results from `inbox`; whether any landed.
	pub fn poll(&mut self, inbox: &mut Inbox) -> bool {
		self.listing.poll(inbox)
	}
}

#[derive(Clone, Copy, Default)]
struct DropMeta {
	writable: bool,
	own:      bool,
}

/// The listing's events, wired the same in the area and the sheet.
fn wire(ui: &mut Document, list: NodeId, id: u64, sheet: bool) {
	use stencil_ui::EventKind as K;
	ui.set_state(list, DropMeta::default());
	ui.on(list, K::KeyDown, move |doc, ev| {
		let Some(key) = ev.key else {
			return;
		};
		if ev.mods.primary || ev.mods.secondary || ev.mods.alt {
			return;
		}
		if matches!(
			key,
			Key::Up
				| Key::Down
				| Key::Left
				| Key::Right
				| Key::Home
				| Key::End
				| Key::PageUp
				| Key::PageDown
		) {
			ev.prevent();
		}
		let (shift, time) = (ev.mods.shift, ev.time);
		crate::view::defer(doc, move |app| key_at(app, id, sheet, key, shift, time));
	});
	ui.on(list, K::PointerMove, move |doc, ev| {
		let (x, y) = (ev.x, ev.y);
		crate::view::defer(doc, move |app| drag_move_at(app, id, sheet, x, y));
	});
	ui.on(list, K::PointerUp, move |doc, _| {
		crate::view::defer(doc, move |app| {
			let Some(l) = listing_mut(app, id, sheet) else {
				return;
			};
			if let Some(key) = l.press.take().and_then(|p| p.collapse) {
				l.select(&key);
				repaint(app, id, sheet);
			}
		});
	});
	ui.on(list, K::DragEnd, move |doc, _| {
		crate::view::defer(doc, move |app| {
			if let Some(view) = app
				.stage
				.registered_mut::<crate::view::sqlite::SqliteView>(id)
			{
				view.structure.listing.dragging = false;
				view.structure.listing.press = None;
				view.schema_tree.listing.dragging = false;
				view.schema_tree.listing.press = None;
				let lists = [view.structure.listing.list, view.schema_tree.listing.list];
				for l in lists {
					if let Some(m) = app.ui.state_mut::<DropMeta>(l) {
						m.own = false;
					}
				}
			}
		});
	});
	for kind in [K::DragEnter, K::DragOver] {
		ui.on(list, kind, move |doc, ev| {
			let meta = doc.state::<DropMeta>(list).copied().unwrap_or_default();
			if !ev.kinds.text || ev.kinds.files > 0 || meta.own || !meta.writable {
				return;
			}
			ev.set_drop_operation(Some(DropOp::Copy));
			doc.add_class(list, "drop");
		});
	}
	ui.on(list, K::DragLeave, move |doc, ev| {
		if ev.target == ev.current {
			doc.remove_class(list, "drop");
		}
	});
	ui.on(list, K::Drop, move |doc, ev| {
		doc.remove_class(list, "drop");
		let Some(text) = ev
			.data
			.as_ref()
			.and_then(|d| d.text.clone())
			.filter(|t| !t.trim().is_empty())
		else {
			return;
		};
		ev.prevent();
		crate::view::defer(doc, move |app| run_dropped(app, id, text));
	});
}

/// Mounts block `id`'s Structure area into `parent`.
pub fn mount(ui: &mut Document, parent: NodeId, id: u64) -> StructureView {
	let props = StructureProps {
		empty_schema: true,
		bar:          bar_props(None, true, false),
		tree:         TreeListProps { sheet: false, font: 0, entries: Vec::new() },
	};
	let root = ui.mount_component::<StructurePane>(parent, props);
	let list = ui
		.component_state::<StructurePane>(root)
		.map_or(NodeId::default(), |s| s.list);
	ui.on_action(root, move |doc, act: &StructureAct| {
		let act = act.clone();
		crate::view::defer(doc, move |app| handle_action(app, id, &act));
		true
	});
	wire(ui, list, id, false);
	StructureView {
		root,
		listing: Listing::new(list),
		counts: Counts::default(),
		files: HashMap::new(),
		files_at: None,
		files_job: None,
		facts: 0,
		tools: tools::Tools::default(),
	}
}

/// Mounts block `id`'s Schema sheet into `parent`.
pub fn mount_sheet(ui: &mut Document, parent: NodeId, id: u64) -> SchemaSheet {
	let props = TreeListProps { sheet: true, font: 0, entries: Vec::new() };
	let root = ui.mount_component::<SchemaSheetPane>(parent, props);
	let list = ui
		.component_state::<SchemaSheetPane>(root)
		.map_or(NodeId::default(), |s| s.list);
	ui.on_action(root, move |doc, act: &StructureAct| {
		let act = act.clone();
		crate::view::defer(doc, move |app| handle_action(app, id, &act));
		true
	});
	wire(ui, list, id, true);
	SchemaSheet { root, listing: Listing::new(list) }
}

fn handle_action(app: &mut Tern, id: u64, act: &StructureAct) {
	match act {
		StructureAct::CreateTable => dialogs::edit_table(app, id, None),
		StructureAct::CreateIndex => create_index(app, id),
		StructureAct::Modify => modify(app, id, false),
		StructureAct::Delete => delete(app, id, false),
		StructureAct::ToggleCounts => toggle_counts(app, id),
		StructureAct::Refresh => refresh(app, id),
		StructureAct::RowPress { sheet, key, secondary, chev, sql, mode, x, y } => {
			row_press(app, id, *sheet, key, *secondary, *chev, *sql, *mode, *x, *y);
		},
		StructureAct::RowFold { sheet, key } => fold(app, id, *sheet, key, None),
		StructureAct::SectionPress { sheet, key } => section_press_key(app, id, *sheet, key),
	}
}

/// A chord's tooltip: its label and keys.
fn chord_title(chord: Chord) -> String {
	let caps = keymap::shown_caps(&keymap::Action::Sqlite(SqliteChord::Structure(chord)));
	if caps.is_empty() {
		chord.label().into_owned()
	} else {
		format!("{}  {}", chord.label(), keymap::label(&caps))
	}
}

/// The keycaps a menu row shows for `chord`.
fn caps(chord: SqliteChord) -> String {
	keymap::label(&keymap::shown_caps(&keymap::Action::Sqlite(chord)))
}

/// Brings the area up to date with the view's schema.
pub fn sync(
	ui: &mut Document,
	view: &mut SqliteView,
	block: &SqliteBlock,
	settings: &SqliteSettings,
) {
	start_jobs(view);
	let counts = view.structure.counts.on.then_some(&view.structure.counts);
	let files = &view.structure.files;
	let writable = view.writable();
	let own = view.structure.listing.dragging || view.schema_tree.listing.dragging;
	ui.set_state(view.structure.listing.list, DropMeta { writable, own });
	let counts_on = view.structure.counts.on;
	let empty_schema = view.schema.is_empty();
	let listing = &mut view.structure.listing;
	listing.set_font(settings.structure_font);
	restore_expanded(listing, &view.schema, block);
	let entries =
		build_entries(&view.schema, listing, settings.hide_line_breaks, false, counts, files);
	forget_missing_entries(listing, &entries);
	let cur = current_item_in_entries(&entries, listing.selection.cursor());
	let props = StructureProps {
		empty_schema,
		bar: bar_props(cur, writable, counts_on),
		tree: TreeListProps { sheet: false, font: listing.font, entries },
	};
	ui.patch_component::<StructurePane>(view.structure.root, props);
	if let Some(rows) = ui
		.component_state::<TreeList>(view.structure.listing.list)
		.map(|s| Rc::clone(&s.rows))
	{
		view.structure.listing.rows = rows;
	}
	paint(ui, &view.structure.listing);
}

/// Brings the Schema sheet up to date with the view's schema.
pub fn sync_sheet(
	ui: &mut Document,
	view: &mut SqliteView,
	_block: &SqliteBlock,
	settings: &SqliteSettings,
) {
	start_jobs(view);
	let writable = view.writable();
	let own = view.structure.listing.dragging || view.schema_tree.listing.dragging;
	ui.set_state(view.schema_tree.listing.list, DropMeta { writable, own });
	let files = &view.structure.files;
	let listing = &mut view.schema_tree.listing;
	listing.set_font(settings.structure_font);
	let entries = build_entries(&view.schema, listing, true, true, None, files);
	forget_missing_entries(listing, &entries);
	let props = TreeListProps { sheet: true, font: listing.font, entries };
	ui.patch_component::<SchemaSheetPane>(view.schema_tree.root, props);
	if let Some(rows) = ui
		.component_state::<TreeList>(view.schema_tree.listing.list)
		.map(|s| Rc::clone(&s.rows))
	{
		view.schema_tree.listing.rows = rows;
	}
	paint(ui, &view.schema_tree.listing);
}

/// Starts the reads the listing shows beside the schema: the databases'
/// files (when anything is attached) and, while shown, the row counts.
fn start_jobs(view: &mut SqliteView) {
	let Some(db) = &view.db else {
		return;
	};
	let s = &mut view.structure;
	if s.files_at != Some(view.schema_seq) && s.files_job.is_none() {
		s.files_at = Some(view.schema_seq);
		if view.schema.schemata.len() > 1 {
			s.files_job = Some(db.submit(Op::Databases));
		} else if !s.files.is_empty() {
			s.files.clear();
			s.facts += 1;
		}
	}
	let at = (view.schema_seq, view.data_seq);
	// The phone's database page always shows them.
	let shown = s.counts.on || view.phone.on;
	if shown && s.counts.at != Some(at) && s.counts.pending.is_empty() {
		s.counts.at = Some(at);
		s.counts.error = None;
		// One count per relation: the engine answers those it knows (a data
		// file's table) without counting.
		s.counts.pending = view
			.schema
			.schemata
			.get("main")
			.into_iter()
			.flat_map(|objects| objects.tables.keys().chain(objects.views.keys()))
			.map(|name| {
				let id = view.schema.object_id("main", name);
				let op = Op::Count {
					snapshot:   None,
					// No model: never stale.
					model:      u32::MAX,
					generation: 0,
					sql:        format!("SELECT * FROM {}", id.qualified()),
					count_sql:  Some(format!("SELECT COUNT(*) FROM {}", id.qualified())),
					whole:      Some(id),
				};
				(name.clone(), db.submit(op))
			})
			.collect();
		if s.counts.pending.is_empty() {
			s.counts.by_name.clear();
			s.facts += 1;
		}
	}
}

fn bar_props(item: Option<Item>, writable: bool, counts_on: bool) -> StructureBarProps {
	let object = item.as_ref().and_then(Item::object).map(|(k, _)| k);
	let (modify_label, delete_label, can_modify, can_delete) = match (&item, object) {
		(Some(Item::Schema(name)), _) => (
			tr!("sqlite.structure.modify").into_owned(),
			tr!("sqlite.structure.detach_database").into_owned(),
			false,
			name != "temp",
		),
		(_, Some(kind)) => (
			tr!("sqlite.structure.modify_value", value = stencil_i18n::Arg::display(&(kind.code()))),
			tr!("sqlite.structure.delete_value", value = stencil_i18n::Arg::display(&(kind.code()))),
			writable,
			writable,
		),
		_ => (
			tr!("sqlite.structure.modify").into_owned(),
			tr!("sqlite.structure.delete").into_owned(),
			false,
			false,
		),
	};
	let modify_title = format!("{modify_label}…");
	let delete_title = format!("{delete_label}…  {}", caps(SqliteChord::Structure(Chord::Delete)));
	StructureBarProps {
		writable,
		counts_on,
		modify_label,
		delete_label,
		modify_title,
		delete_title,
		can_modify,
		can_delete,
		counts_title: chord_title(Chord::RowCounts),
		refresh_title: chord_title(Chord::Refresh),
	}
}

/// Opens the objects the block's project lists as expanded (DB4S's
/// `tab_structure`: main's groups by index, then objects by their index in
/// the group), once.
fn restore_expanded(listing: &mut Listing, schema: &Schema, block: &SqliteBlock) {
	if listing.restored || schema.is_empty() {
		return;
	}
	listing.restored = true;
	let expanded = &block.project.structure.expanded;
	if expanded.is_empty() {
		return;
	}
	let Some(main) = schema.schemata.get("main") else {
		return;
	};
	let objects = listed(schema, "main", main);
	for (g, kind) in Kind::ALL.into_iter().enumerate() {
		let section = section_key("main", kind);
		let group = i32::try_from(g).unwrap_or(-1);
		if !expanded.iter().any(|e| e.parent == -1 && e.row == group) {
			listing.shut.insert(section);
		}
		let of_kind: Vec<&Object> = objects.iter().filter(|o| o.kind == kind).collect();
		for e in expanded.iter().filter(|e| e.parent == group) {
			if let Some(o) = usize::try_from(e.row).ok().and_then(|r| of_kind.get(r)) {
				listing.open.insert(o.key());
			}
		}
	}
	listing.folds += 1;
}

/// The area's expanded rows as a project stores them (DB4S's
/// `expanded_item`s: main's open groups, then its open objects by index in
/// their group).
pub fn expanded(view: &SqliteView) -> Vec<ExpandedItem> {
	let listing = &view.structure.listing;
	let mut out = Vec::new();
	let Some(main) = view.schema.schemata.get("main") else {
		return out;
	};
	let objects = listed(&view.schema, "main", main);
	for (g, kind) in Kind::ALL.into_iter().enumerate() {
		let group = i32::try_from(g).unwrap_or(0);
		if !listing.shut.contains(&section_key("main", kind)) {
			out.push(ExpandedItem { row: group, parent: -1 });
		}
		for (i, o) in objects.iter().filter(|o| o.kind == kind).enumerate() {
			if listing.open.contains(&o.key()) {
				out.push(ExpandedItem { row: i32::try_from(i).unwrap_or(0), parent: group });
			}
		}
	}
	out
}

/// One object of a schema as the listing shows it.
struct Object {
	/// What it is.
	kind:   Kind,
	/// Its id.
	id:     ObjectId,
	/// Its `CREATE` statement.
	sql:    String,
	/// Its fields or columns: name, type (or order), definition, mark
	/// (`key`, `fk`).
	fields: Vec<(String, String, String, &'static str)>,
}

impl Object {
	/// Its key in folds and the selection.
	fn key(&self) -> String {
		object_key(self.kind, &self.id)
	}
}

/// An object's key.
fn object_key(kind: Kind, id: &ObjectId) -> String {
	format!("{}\u{1f}{}\u{1f}{}", id.schema, kind.code(), id.name)
}

/// A section's key.
fn section_key(schema: &str, kind: Kind) -> String {
	format!("{schema}\u{1f}#{}", kind.code())
}

/// The objects of `objects` (schema `schema`), by kind then name.
fn listed(owner: &Schema, schema: &str, objects: &Objects) -> Vec<Object> {
	let id = |name: &str| owner.object_id(schema, name);
	let mut out = Vec::new();
	for t in objects.tables.values() {
		let fields = t
			.fields
			.iter()
			.map(|f| {
				let mark = if t.is_pk(&f.name) {
					"key"
				} else if t.foreign_key_for(&f.name).is_some() {
					"fk"
				} else {
					""
				};
				(f.name.clone(), f.ty.clone(), f.sql_with("", " "), mark)
			})
			.collect();
		out.push(Object { kind: Kind::Table, id: id(&t.name), sql: t.original_sql.clone(), fields });
	}
	for i in objects.indices.values() {
		let fields = i
			.columns
			.iter()
			.map(|c| {
				let order = c.order.map_or_default(|o| o.as_str().to_owned());
				(c.name_or_expr.clone(), order, c.sql(), "")
			})
			.collect();
		out.push(Object { kind: Kind::Index, id: id(&i.name), sql: i.original_sql.clone(), fields });
	}
	for v in objects.views.values() {
		let fields = v
			.fields
			.iter()
			.map(|f| (f.name.clone(), f.ty.clone(), f.sql_with("", " "), ""))
			.collect();
		out.push(Object { kind: Kind::View, id: id(&v.name), sql: v.original_sql.clone(), fields });
	}
	for t in objects.triggers.values() {
		out.push(Object {
			kind:   Kind::Trigger,
			id:     id(&t.name),
			sql:    t.original_sql.clone(),
			fields: Vec::new(),
		});
	}
	out
}

/// Every schema's objects: `main` first, then `temp`, then attached ones
/// by name; `temp` only when it holds anything (DB4S's Temporary node).
fn every(schema: &Schema) -> Vec<(String, Vec<Object>)> {
	let mut names: Vec<&String> = schema.schemata.keys().collect();
	names.sort_by_key(|n| (n.as_str() != "main", n.as_str() != "temp", n.to_lowercase()));
	names
		.into_iter()
		.map(|n| (n.clone(), listed(schema, n, &schema.schemata[n])))
		.filter(|(n, objects)| n != "temp" || !objects.is_empty())
		.collect()
}

/// `sql` as the area shows it: on one line when the settings remove line
/// breaks.
fn shown_sql(sql: &str, one_line: bool) -> String {
	if one_line {
		sql.split_whitespace().collect::<Vec<_>>().join(" ")
	} else {
		sql.to_owned()
	}
}

/// Builds the visible tree entries for `schema`.
fn build_entries(
	schema: &Schema,
	listing: &Listing,
	one_line: bool,
	sheet: bool,
	counts: Option<&Counts>,
	files: &HashMap<String, String>,
) -> Vec<TreeEntry> {
	let schemata = every(schema);
	if schemata.iter().all(|(_, objects)| objects.is_empty()) {
		return vec![TreeEntry::Empty { sheet }];
	}
	let mut entries = Vec::new();
	for (name, objects) in &schemata {
		let nested = name != "main";
		if nested {
			let key = name.clone();
			let shut = listing.shut.contains(&key);
			let file = files.get(name).cloned().unwrap_or_default();
			entries.push(TreeEntry::Schema { key, name: name.clone(), file, shut, sheet });
			if shut {
				continue;
			}
		}
		for kind in Kind::ALL {
			let of_kind: Vec<&Object> = objects.iter().filter(|o| o.kind == kind).collect();
			let skey = section_key(name, kind);
			let shut = listing.shut.contains(&skey);
			entries.push(TreeEntry::Section {
				key: skey,
				kind,
				count: of_kind.len(),
				shut,
				nested,
				sheet,
			});
			if shut {
				continue;
			}
			for object in of_kind {
				let key = object.key();
				let open = listing.open.contains(&key);
				let foldable = !object.fields.is_empty();
				let count = match counts {
					Some(c) if object.kind.browsable() && object.id.schema == "main" => {
						match (c.by_name.get(&object.id.name), &c.error, !c.pending.is_empty()) {
							(Some(n), ..) => {
								CountBadge::Value(n.format_into(&mut std::fmt::NumBuffer::new()).to_owned())
							},
							(None, Some(e), _) => CountBadge::Error(e.clone()),
							(None, None, true) => CountBadge::Skeleton,
							_ => CountBadge::Off,
						}
					},
					_ => CountBadge::Off,
				};
				entries.push(TreeEntry::Object {
					key: key.clone(),
					kind: object.kind,
					id: object.id.clone(),
					sql_shown: shown_sql(&object.sql, one_line),
					sql: object.sql.clone(),
					foldable,
					open,
					nested,
					count,
					sheet,
				});
				if !open {
					continue;
				}
				for (i, (fname, ty, fsql, mark)) in object.fields.iter().enumerate() {
					// Index terms can repeat a column, e.g. with different
					// collations.
					let fkey = if object.kind == Kind::Index {
						format!("{key}\u{1f}{i}\u{1f}{fname}")
					} else {
						format!("{key}\u{1f}{fname}")
					};
					let mark = match *mark {
						"key" => FieldMark::Key,
						"fk" => FieldMark::ForeignKey,
						_ => FieldMark::None,
					};
					entries.push(TreeEntry::Field {
						key: fkey,
						kind: object.kind,
						id: object.id.clone(),
						name: fname.clone(),
						ty: ty.clone(),
						sql: fsql.clone(),
						mark,
						nested,
						sheet,
					});
				}
			}
		}
	}
	entries
}

/// Drops selected and current rows that no longer exist.
fn forget_missing_entries(listing: &mut Listing, entries: &[TreeEntry]) {
	let keys: HashSet<&str> = entries
		.iter()
		.filter_map(|e| match e {
			TreeEntry::Schema { key, .. }
			| TreeEntry::Object { key, .. }
			| TreeEntry::Field { key, .. } => Some(key.as_str()),
			TreeEntry::Empty { .. } | TreeEntry::Section { .. } => None,
		})
		.collect();
	listing.selection.retain(|k| keys.contains(k.as_str()));
}

fn current_item_in_entries(entries: &[TreeEntry], cursor: Option<&String>) -> Option<Item> {
	let key = cursor?;
	entries.iter().find_map(|e| match e {
		TreeEntry::Schema { key: k, name, .. } if k == key => Some(Item::Schema(name.clone())),
		TreeEntry::Object { key: k, kind, id, .. } if k == key => {
			Some(Item::Object(*kind, id.clone()))
		},
		TreeEntry::Field { key: k, kind, id, name, .. } if k == key => {
			Some(Item::Field(*kind, id.clone(), name.clone()))
		},
		_ => None,
	})
}

/// Marks the selected and current rows.
fn paint(ui: &mut Document, listing: &Listing) {
	let mut active = None;
	for (i, r) in listing.rows.iter().enumerate() {
		let id = format!("tree-{:?}-{i}", listing.list);
		ui.set_attr(r.node, "id", id.clone());
		if listing.selection.cursor() == Some(&r.key) {
			active = Some(id);
		}
		let sel = listing.selection.contains(&r.key);
		ui.toggle_class(r.node, "sel", sel);
		ui.toggle_class(r.node, "cur", listing.selection.cursor() == Some(&r.key));
		ui.set_attr(r.node, "aria-selected", if sel { "true" } else { "false" });
	}
	if let Some(id) = active {
		ui.set_attr(listing.list, "aria-activedescendant", id);
	} else {
		ui.remove_attr(listing.list, "aria-activedescendant");
	}
}

/// Block `id`'s listing (`sheet`: the Schema sheet's).
fn listing_mut(app: &mut Tern, id: u64, sheet: bool) -> Option<&mut Listing> {
	let view = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)?;
	Some(if sheet {
		&mut view.schema_tree.listing
	} else {
		&mut view.structure.listing
	})
}

/// Block `id`'s listing to read.
fn listing(app: &Tern, id: u64, sheet: bool) -> Option<&Listing> {
	let view = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)?;
	Some(if sheet {
		&view.schema_tree.listing
	} else {
		&view.structure.listing
	})
}

/// Repaints block `id`'s listing selection after a change.
fn repaint(app: &mut Tern, id: u64, sheet: bool) {
	let Tern { ui, stage, .. } = app;
	if let Some(view) = stage.registered_mut::<crate::view::sqlite::SqliteView>(id) {
		let listing = if sheet {
			&view.schema_tree.listing
		} else {
			&view.structure.listing
		};
		paint(ui, listing);
		if let Some(node) = listing.current().map(|r| r.node) {
			ui.scroll_into_view(node, stencil_ui::ScrollBlock::Nearest);
		}
	}
	app.render();
}

/// A press on row `key`: selects it (⌘ toggles, ⇧ extends), on its
/// chevron folds it; the secondary button opens its menu; a primary press
/// arms a drag.
#[expect(clippy::too_many_arguments, reason = "forwarded pointerdown fields from retained row")]
fn row_press(
	app: &mut Tern,
	id: u64,
	sheet: bool,
	key: &str,
	secondary: bool,
	chev: bool,
	sql: bool,
	mode: SelectMode,
	x: f32,
	y: f32,
) {
	let Some(listing) = listing_mut(app, id, sheet) else {
		return;
	};
	if secondary {
		if listing.selection.contains(key) {
			listing.selection.set_cursor(key.to_owned());
		} else {
			listing.select(key);
		}
	} else if mode == SelectMode::Toggle {
		listing.toggle(key);
	} else if mode == SelectMode::Extend {
		listing.extend(key);
	} else {
		let within = listing.selection.contains(key) && listing.selection.len() > 1;
		if within {
			listing.selection.set_cursor(key.to_owned());
		} else {
			listing.select(key);
		}
		listing.press = Some(Press {
			at: Vec2::new(x, y),
			sql,
			collapse: within.then(|| key.to_owned()),
			carried: Carried::Unasked,
		});
	}
	let list = listing.list;
	app.ui.focus(list);
	app.session.focus(id);
	if secondary {
		repaint(app, id, sheet);
		open_menu(app, id, sheet, x, y);
		return;
	}
	if chev {
		fold(app, id, sheet, key, None);
	} else {
		repaint(app, id, sheet);
	}
}

/// A press on a section's head folds it.
fn section_press_key(app: &mut Tern, id: u64, sheet: bool, key: &str) {
	if let Some(listing) = listing_mut(app, id, sheet) {
		if !listing.shut.remove(key) {
			listing.shut.insert(key.to_owned());
		}
		listing.folds += 1;
		let list = listing.list;
		app.ui.focus(list);
	}
	app.render();
}

/// Folds (`Some(false)`), unfolds (`Some(true)`) or toggles row `key`: an
/// object, or a schema node.
fn fold(app: &mut Tern, id: u64, sheet: bool, key: &str, open: Option<bool>) {
	let Some(listing) = listing_mut(app, id, sheet) else {
		return;
	};
	let Some(item) = listing
		.rows
		.iter()
		.find(|r| r.key == key)
		.map(|r| r.item.clone())
	else {
		return;
	};
	match item {
		Item::Schema(_) => {
			let now = !listing.shut.contains(key);
			if open.unwrap_or(!now) {
				listing.shut.remove(key);
			} else {
				listing.shut.insert(key.to_owned());
			}
		},
		Item::Object(kind, ref oid) | Item::Field(kind, ref oid, _) => {
			let object = object_key(kind, oid);
			let now = listing.open.contains(&object);
			if open.unwrap_or(!now) {
				listing.open.insert(object);
			} else {
				listing.open.remove(&object);
			}
		},
	}
	listing.folds += 1;
	app.render();
}

/// Keys in a listing: ↑↓ Home End move (⇧ extends), ← folds (or goes to
/// the object), → unfolds.
fn key_at(app: &mut Tern, id: u64, sheet: bool, key: Key, shift: bool, time: f64) {
	let Some(list) = listing(app, id, sheet) else {
		return;
	};
	let labels: Vec<_> = list.rows.iter().map(|r| r.item.spelled()).collect();
	let nodes: Vec<_> = list.rows.iter().map(|r| r.node).collect();
	let keys: Vec<_> = list.rows.iter().map(|r| r.key.clone()).collect();
	let list_node = list.list;
	let metadata: Vec<_> = nodes
		.iter()
		.map(|&node| {
			let expanded = app
				.ui
				.attr(node, "aria-expanded")
				.and_then(|v| v.text().map(|v| v == "true"));
			let depth = usize::from(app.ui.has_class(node, "nested"))
				+ usize::from(app.ui.has_class(node, "field"));
			(depth, expanded)
		})
		.collect();
	let stride = app.ui.zoom_of(list_node).window(24.0);
	let rows: Vec<_> = metadata
		.iter()
		.zip(&labels)
		.map(|(&(depth, expanded), label)| TreeNavRow {
			depth,
			has_children: expanded.is_some(),
			open: expanded == Some(true),
			label,
		})
		.collect();
	let driver = TreeDriver {
		root: list_node,
		scroller: list_node,
		stride,
		nodes: TreeNodes::Active(&nodes),
		keys: &keys,
		rows: &rows,
		mode: if shift {
			TreeSelectMode::Extend
		} else {
			TreeSelectMode::Replace
		},
	};
	let page = driver.page(&app.ui);
	let Tern { ui, stage, .. } = app;
	let Some(view) = stage.registered_mut::<crate::view::sqlite::SqliteView>(id) else {
		return;
	};
	let listing = if sheet {
		&mut view.schema_tree.listing
	} else {
		&mut view.structure.listing
	};
	let at = listing
		.selection
		.cursor()
		.and_then(|s| keys.iter().position(|key| key == s));
	let action = listing.nav.key(key, &rows, at, page, time);
	let action = driver.apply(ui, &mut listing.selection, action);
	match action {
		TreeNavAction::Move(_) => {
			for row in listing.rows.iter() {
				ui.toggle_class(row.node, "sel", listing.selection.contains(&row.key));
				ui.toggle_class(row.node, "cur", listing.selection.cursor() == Some(&row.key));
			}
			app.render();
		},
		TreeNavAction::Fold(open) => {
			let Some(key) = listing.current().map(|r| r.key.clone()) else {
				return;
			};
			fold(app, id, sheet, &key, Some(open));
		},
		TreeNavAction::Handled | TreeNavAction::Activate | TreeNavAction::Ignored => {},
	}
}

/// Which listing of block `id` an action acts on (`true`: the Schema
/// sheet's): the one with keyboard focus; from the palette, the area's
/// while it shows, else the sheet's while it shows. Unless `strict` (plain
/// keys: ⏎, ⌫, ⇧F10, which only a focused listing takes), the area's also
/// while it shows and focus is elsewhere in it, off any text field.
fn target_of(app: &Tern, view: &SqliteView, strict: bool) -> Option<bool> {
	let focused = app.ui.focused();
	let inside =
		|node: NodeId| focused.is_some_and(|f| f == node || app.ui.ancestors(f).any(|a| a == node));
	if inside(view.schema_tree.listing.list) {
		return Some(true);
	}
	if inside(view.structure.listing.list) {
		return Some(false);
	}
	let block = super::block_of(&app.session, view.id);
	let area = block.is_some_and(|b| b.area == Area::Structure);
	if crate::view::palette::is_open(app) {
		let sheet = block.is_some_and(|b| b.sheet == Some(crate::session::sqlite::Sheet::Schema));
		return if area {
			Some(false)
		} else {
			sheet.then_some(true)
		};
	}
	// Keys in the other sheets (Edit Cell, Plot) are theirs.
	if strict || view.in_sheet(&app.ui) {
		return None;
	}
	let typing = focused.is_some_and(|f| {
		app.ui
			.closest(f, "input,textarea,.cm-editor,.ed,.mdl-layer")
			.is_some()
	});
	(area && !typing).then_some(false)
}

/// [`target_of`] for actions with ⌘ keys.
fn target(app: &Tern, view: &SqliteView) -> Option<bool> {
	target_of(app, view, false)
}

/// The current row of the listing an action acts on.
fn current_of(app: &Tern, view: &SqliteView, strict: bool) -> Option<(bool, Item)> {
	let sheet = target_of(app, view, strict)?;
	let listing = if sheet {
		&view.schema_tree.listing
	} else {
		&view.structure.listing
	};
	listing.current().map(|r| (sheet, r.item.clone()))
}

/// Whether the Structure area's `chord` can run.
pub fn applies(app: &Tern, view: &SqliteView, chord: Chord) -> bool {
	if !view.is_open() {
		return false;
	}
	let area = super::block_of(&app.session, view.id).map(|b| b.area) == Some(Area::Structure);
	let strict = matches!(chord, Chord::Browse | Chord::Delete | Chord::Menu);
	let current = current_of(app, view, strict);
	let picked = target(app, view).is_some_and(|sheet| {
		!if sheet {
			&view.schema_tree.listing
		} else {
			&view.structure.listing
		}
		.selection
		.is_empty()
	});
	match chord {
		Chord::Refresh | Chord::RowCounts | Chord::UnfoldAll | Chord::FoldAll => {
			area && target(app, view).is_some()
		},
		Chord::Browse => current.is_some_and(|(_, item)| item.browsable().is_some()),
		Chord::Modify => {
			view.writable() && current.is_some_and(|(_, item)| matches!(item, Item::Object(..)))
		},
		Chord::Delete => {
			view.writable()
				&& current.is_some_and(|(_, item)| match item {
					Item::Schema(name) => name != "temp",
					Item::Object(..) => true,
					Item::Field(..) => false,
				})
		},
		Chord::CopyCreate | Chord::Menu => current.is_some(),
		Chord::CopyName | Chord::CopyDrop => picked,
	}
}

/// Runs the Structure area's `chord` in block `id`.
pub fn chord(app: &mut Tern, id: u64, chord: Chord) {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return;
	};
	let sheet = target(app, view).unwrap_or(false);
	match chord {
		Chord::Refresh => refresh(app, id),
		Chord::Browse => browse_current(app, id, sheet),
		Chord::Modify => modify(app, id, sheet),
		Chord::Delete => delete(app, id, sheet),
		Chord::CopyCreate => {
			copy_create(app, id, sheet);
		},
		Chord::CopyName => copy_names(app, id, sheet),
		Chord::CopyDrop => copy_drop(app, id, sheet),
		Chord::Menu => {
			let at = listing(app, id, sheet)
				.and_then(|l| l.current())
				.map(|r| r.node);
			if let Some(node) = at {
				let r = app.ui.rect(node).raw();
				let z = crate::view::zoom::factor(app);
				open_menu(app, id, sheet, r.x + 24.0 * z, r.max().y);
			}
		},
		Chord::RowCounts => toggle_counts(app, id),
		Chord::UnfoldAll => fold_all(app, id, true),
		Chord::FoldAll => fold_all(app, id, false),
	}
}

/// Unfolds every table, view and index of the area (`open`), or folds
/// them.
fn fold_all(app: &mut Tern, id: u64, open: bool) {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	else {
		return;
	};
	let keys: Vec<String> = every(&view.schema)
		.iter()
		.flat_map(|(_, objects)| objects)
		.filter(|o| !o.fields.is_empty())
		.map(Object::key)
		.collect();
	let listing = &mut view.structure.listing;
	if open {
		listing.open.extend(keys);
		listing.shut.clear();
	} else {
		listing.open.clear();
	}
	listing.folds += 1;
	app.render();
}

/// The current row of block `id`'s listing.
fn current_item(app: &Tern, id: u64, sheet: bool) -> Option<Item> {
	listing(app, id, sheet)?.current().map(|r| r.item.clone())
}

/// Refresh: reads the schema again (DB4S's F5 in the Structure tab).
pub fn refresh(app: &mut Tern, id: u64) {
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.filter(|v| v.is_open())
	{
		view.submit("", true, Op::Refresh { schema: true });
		view.structure.counts.at = None;
	}
	app.render();
}

/// Shows or hides the row counts.
fn toggle_counts(app: &mut Tern, id: u64) {
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	{
		let c = &mut view.structure.counts;
		c.on = !c.on;
		c.at = None;
		view.structure.facts += 1;
	}
	app.render();
}

/// Browse Table on the current row's table or view.
fn browse_current(app: &mut Tern, id: u64, sheet: bool) {
	if let Some(table) = current_item(app, id, sheet).and_then(|i| i.browsable().cloned()) {
		browse::show_table(app, id, &table);
	}
}

/// Create index: on the selected table when one is, else a blank Edit
/// Index.
fn create_index(app: &mut Tern, id: u64) {
	let table = current_item(app, id, false).and_then(|i| match i.object() {
		Some((Kind::Table, oid)) => Some(oid.clone()),
		_ => None,
	});
	match table {
		Some(table) => dialogs::create_index_on(app, id, table),
		None => dialogs::edit_index(app, id, None),
	}
}

/// Modify on the current row (DB4S `editObject`): Edit Table, Edit Index,
/// or a view's or trigger's SQL in a new Execute tab.
fn modify(app: &mut Tern, id: u64, sheet: bool) {
	let Some((kind, oid)) =
		current_item(app, id, sheet).and_then(|i| i.object().map(|(k, o)| (k, o.clone())))
	else {
		return;
	};
	modify_object(app, id, kind, &oid);
}

/// Modify object `oid` of `kind`.
pub(crate) fn modify_object(app: &mut Tern, id: u64, kind: Kind, oid: &ObjectId) {
	if oid.is_duckdb() {
		return;
	}
	match kind {
		Kind::Table => dialogs::edit_table(app, id, Some(oid.clone())),
		Kind::Index => dialogs::edit_index(app, id, Some(oid.clone())),
		Kind::View | Kind::Trigger => {
			let Some(sql) = object_sql(app, id, kind, oid) else {
				return;
			};
			let title = tr!(
				"sqlite.structure.edit_value_1_value_2",
				value_1 = stencil_i18n::Arg::display(&(kind.code())),
				value_2 = stencil_i18n::Arg::display(&(oid.name))
			);
			execute::open_sql(app, id, &title, edit_sql(kind, oid, &sql), false);
		},
	}
}

/// The stored `CREATE` statement of `oid`.
fn object_sql(app: &Tern, id: u64, kind: Kind, oid: &ObjectId) -> Option<String> {
	let view = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)?;
	let objects = view.schema.schemata.get(&oid.schema)?;
	let sql = match kind {
		Kind::Table => &objects.tables.get(&oid.name)?.original_sql,
		Kind::Index => &objects.indices.get(&oid.name)?.original_sql,
		Kind::View => &objects.views.get(&oid.name)?.original_sql,
		Kind::Trigger => &objects.triggers.get(&oid.name)?.original_sql,
	};
	Some(sql.clone())
}

/// Delete on the current row: asks about the object (or detaching the
/// database) first.
fn delete(app: &mut Tern, id: u64, sheet: bool) {
	match current_item(app, id, sheet) {
		Some(Item::Schema(name)) if name != "temp" => tools::detach(app, id, &name),
		Some(Item::Object(kind, oid)) => ask_delete(app, id, kind, &oid),
		_ => {},
	}
}

/// Asks before deleting `oid` (DB4S's question, the `DROP` it runs, No
/// the default).
pub fn ask_delete(app: &mut Tern, id: u64, kind: Kind, oid: &ObjectId) {
	if oid.is_duckdb() {
		return;
	}
	if !app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.is_some_and(SqliteView::writable)
	{
		return;
	}
	let consequence = match kind {
		Kind::Table => tr!("sqlite.structure.all_data_associated_with_the_table_will"),
		_ => std::borrow::Cow::Borrowed(""),
	};
	let drop = format!("DROP {} {};", kind.object_kind().keyword(), oid.qualified());
	let message = MessageBox {
		kind:     MessageKind::Warning,
		title:    Some(tr!(
			"sqlite.structure.delete_value_1_value_2",
			value_1 = stencil_i18n::Arg::display(&(kind.code())),
			value_2 = stencil_i18n::Arg::display(&(oid.name))
		)),
		message:  tr!(
			"sqlite.structure.are_you_sure_you_want_to_delete",
			value_1 = stencil_i18n::Arg::display(&(kind.code())),
			value_2 = stencil_i18n::Arg::display(&(oid.name))
		),
		detail:   Some(tr!(
			"sqlite.structure.consequence_undo_takes_it_back_until_you",
			consequence = stencil_i18n::Arg::display(&(consequence)),
			drop = stencil_i18n::Arg::display(&(drop))
		)),
		buttons:  vec![
			tr!("sqlite.structure.delete_value", value = stencil_i18n::Arg::display(&(kind.code()))),
			tr!("sqlite.structure.cancel").into_owned(),
		],
		default:  1,
		cancel:   Some(1),
		checkbox: None,
	};
	let oid = oid.clone();
	tools::confirm(app, message, move |app| drop_object(app, id, kind, &oid));
}

/// Deletes `oid` (the question was answered).
pub fn drop_object(app: &mut Tern, id: u64, kind: Kind, oid: &ObjectId) {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.filter(|v| v.writable())
	else {
		return;
	};
	let oid = oid.clone();
	tools::run(
		view,
		tr!(
			"sqlite.structure.deleted_value_1_value_2",
			value_1 = stencil_i18n::Arg::display(&(kind.code())),
			value_2 = stencil_i18n::Arg::display(&(oid.name))
		),
		tr!(
			"sqlite.structure.couldn_t_delete_the_value",
			value = stencil_i18n::Arg::display(&(kind.code()))
		),
		Reload::Schema,
		Op::Drop { kind: kind.object_kind(), id: oid },
		tools::Then::Nothing,
	);
	app.render();
}

/// Copies the current row's `CREATE` statement (DB4S Copy Create
/// statement); whether there was one.
fn copy_create(app: &mut Tern, id: u64, sheet: bool) -> bool {
	let Some(text) = listing(app, id, sheet)
		.and_then(|l| l.current())
		.map(|r| r.sql.clone())
	else {
		return false;
	};
	if text.is_empty() {
		return false;
	}
	app.ui.copy(text);
	stencil_kit::toast_level(
		&mut app.ui,
		ToastLevel::Success,
		&tr!("sqlite.structure.copied_the_create_statement"),
		"",
	);
	true
}

/// Copies the selected rows' names, one per line.
fn copy_names(app: &mut Tern, id: u64, sheet: bool) {
	let Some(names) = listing(app, id, sheet).map(|l| {
		l.picked()
			.iter()
			.map(|r| r.item.name().to_owned())
			.collect::<Vec<_>>()
	}) else {
		return;
	};
	if names.is_empty() {
		return;
	}
	app.ui.copy(names.join("\n"));
	let what = if names.len() == 1 {
		tr!("sqlite.structure.copied_the_name").into_owned()
	} else {
		tr!("sqlite.structure.copied_value_names", value = stencil_i18n::Arg::display(&(names.len())))
	};
	stencil_kit::toast_level(&mut app.ui, ToastLevel::Success, &what, "");
}

/// Copies the selection as a drop on the SQL editor would insert it (the
/// Schema sheet's Copy, DB4S `DbStructureModel::copy`).
fn copy_drop(app: &mut Tern, id: u64, sheet: bool) {
	let opts = app.session.settings.sqlite.drop;
	let Some(items) = listing(app, id, sheet).map(|l| {
		l.picked()
			.iter()
			.map(|r| r.item.clone())
			.collect::<Vec<_>>()
	}) else {
		return;
	};
	if items.is_empty() {
		return;
	}
	app.ui.copy(drop_text(&items, opts));
}

/// ⌘C in block `id`: the Schema sheet copies its selection as a drop
/// would insert it, the area the current `CREATE` statement; whether it
/// copied.
pub fn copy(app: &mut Tern, id: u64) -> bool {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return false;
	};
	match target(app, view) {
		Some(true) => {
			copy_drop(app, id, true);
			true
		},
		Some(false) => copy_create(app, id, false),
		None => false,
	}
}

/// Whether the Schema sheet's listing has keyboard focus in block `id`
/// (its ⌘C wins over the shown area's).
pub fn sheet_focused(app: &Tern, id: u64) -> bool {
	app.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.is_some_and(|view| target(app, view) == Some(true))
}

/// ⌘F in the area: the listing takes focus; whether it took the key.
pub fn find(app: &mut Tern, id: u64) -> bool {
	let Some(list) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.map(|v| v.structure.listing.list)
	else {
		return false;
	};
	app.ui.focus(list);
	true
}

/// The current row's menu at (`x`, `y`).
fn open_menu(app: &mut Tern, id: u64, sheet: bool, x: f32, y: f32) {
	let items = menu_items(app, id, sheet);
	if !items.is_empty() {
		menus::open_at(app, x, y, items);
	}
}

/// A menu row running structure `chord` in block `id`.
fn item(label: impl Into<String>, icon: Option<Icon>, chord: Option<Chord>) -> MenuItem {
	let mut item = MenuItem::new(label);
	if let Some(icon) = icon {
		item = item.lead(icon);
	}
	if let Some(chord) = chord {
		item = item.sub(crate::view::menus::chord(&keymap::shown_caps(&keymap::Action::Sqlite(
			SqliteChord::Structure(chord),
		))));
	}
	item
}

/// The context menu of the current row (DB4S's tree menu): what acts on
/// it (browse, modify, create an index; detach a schema), the copies (the
/// Schema sheet adds its drop-style copy and the Clipboard and drop
/// options), Export as CSV or JSON on one row, then Delete. What the
/// database can't do now (read-only, `temp`) is left out. An object's
/// rows name no noun; a field's name its table or view, which they act
/// on.
fn menu_items(app: &Tern, id: u64, sheet: bool) -> Vec<MenuItem> {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return Vec::new();
	};
	let writable = view.writable();
	let current = current_item(app, id, sheet);
	let mut acts = Vec::new();
	let mut delete = None;
	match &current {
		Some(Item::Schema(name)) => {
			if name != "temp" && view.is_open() {
				let n = name.clone();
				acts.push(
					item(tr!("sqlite.menus.detach"), Some(Icon::FolderMinus), Some(Chord::Delete))
						.on_click(move |doc: &mut Document| {
							let n = n.clone();
							crate::view::defer(doc, move |app| tools::detach(app, id, &n));
						}),
				);
			}
		},
		Some(Item::Object(kind, oid) | Item::Field(kind, oid, _)) => {
			let (kind, oid) = (*kind, oid.clone());
			let own = matches!(current, Some(Item::Object(..)));
			if kind.browsable() {
				let o = oid.clone();
				let label = if own {
					tr!("sqlite.phone_db.browse").into_owned()
				} else {
					tr!(
						"sqlite.structure.browse_value",
						value = stencil_i18n::Arg::display(&(kind.code()))
					)
				};
				acts.push(item(label, Some(Icon::Grid), Some(Chord::Browse)).on_click(
					move |doc: &mut Document| {
						let o = o.clone();
						crate::view::defer(doc, move |app| browse::show_table(app, id, &o));
					},
				));
			}
			if writable {
				let o = oid.clone();
				let modify = match (kind, own) {
					(Kind::View | Kind::Trigger, true) => tr!("sqlite.menus.edit_in_sql"),
					(Kind::Table | Kind::Index, true) => tr!("sqlite.menus.modify"),
					(Kind::Table, false) => tr!("sqlite.structure.modify_table"),
					(Kind::Index, false) => tr!("sqlite.structure.modify_index"),
					(Kind::View, false) => tr!("sqlite.structure.edit_view_in_sql"),
					(Kind::Trigger, false) => tr!("sqlite.structure.edit_trigger_in_sql"),
				};
				acts.push(item(modify, Some(Icon::Pen), Some(Chord::Modify)).on_click(
					move |doc: &mut Document| {
						let o = o.clone();
						crate::view::defer(doc, move |app| modify_object(app, id, kind, &o));
					},
				));
				if kind == Kind::Table {
					let o = oid.clone();
					let label = tr!("sqlite.structure.create_index_2");
					acts.push(item(label, Some(Icon::Key), None).on_click(move |doc: &mut Document| {
						let o = o.clone();
						crate::view::defer(doc, move |app| dialogs::create_index_on(app, id, o));
					}));
				}
				let label = if own {
					tr!("sqlite.menus.delete").into_owned()
				} else {
					tr!(
						"sqlite.structure.delete_value_2",
						value = stencil_i18n::Arg::display(&(kind.code()))
					)
				};
				delete = Some(
					item(label, Some(Icon::Trash), Some(Chord::Delete))
						.danger()
						.on_click(move |doc: &mut Document| {
							let o = oid.clone();
							crate::view::defer(doc, move |app| ask_delete(app, id, kind, &o));
						}),
				);
			}
		},
		None => {},
	}
	let mut copies = Vec::new();
	if current.is_some() {
		copies.push(
			// In the sheet ⌘C copies as a drop would (its own row).
			item(
				tr!("sqlite.structure.copy_create_statement"),
				Some(Icon::Copy),
				(!sheet).then_some(Chord::CopyCreate),
			)
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| {
					copy_create(app, id, sheet);
				});
			}),
		);
		copies.push(
			item(tr!("sqlite.structure.copy_name"), Some(Icon::Tag), Some(Chord::CopyName)).on_click(
				move |doc: &mut Document| {
					crate::view::defer(doc, move |app| copy_names(app, id, sheet));
				},
			),
		);
	}
	if sheet {
		// The sheet's copy says what it writes; copying just names is Copy
		// name's (⌘C still copies them qualified and quoted as set).
		let drop = app.session.settings.sqlite.drop;
		let label = if drop.select_query {
			Some(tr!("sqlite.menus.copy_select"))
		} else if drop.insert {
			Some(tr!("sqlite.menus.copy_insert"))
		} else {
			None
		};
		if let Some(label) = label.filter(|_| current.is_some()) {
			copies.push(item(label, Some(Icon::Clipboard), Some(Chord::CopyCreate)).on_click(
				move |doc: &mut Document| {
					crate::view::defer(doc, move |app| copy_drop(app, id, true));
				},
			));
		}
		copies.push(
			MenuItem::submenu(
				tr!("sqlite.structure.clipboard_and_drop_options"),
				tools::drop_items(app),
			)
			.lead(Icon::Sliders),
		);
	}
	let export: Vec<MenuItem> = current
		.as_ref()
		.and_then(Item::browsable)
		.map(|oid| {
			let button = |icon: Icon, title: Cow<'static, str>, kind: dialogs::DataKind| {
				let oid = oid.clone();
				RowButton {
					icon,
					title: title.into_owned(),
					on: false,
					run: Rc::new(move |app: &mut Tern| {
						dialogs::export_data(app, id, kind, vec![oid.clone()]);
					}),
				}
			};
			icon_row(tr!("sqlite.dialogs.export"), Icon::Download, vec![
				button(Icon::Table, tr!("sqlite.structure.export_as_csv_file"), dialogs::DataKind::Csv),
				button(
					Icon::Braces,
					tr!("sqlite.structure.export_as_json_file"),
					dialogs::DataKind::Json,
				),
			])
		})
		.into_iter()
		.collect();
	let mut items = Vec::new();
	for group in [acts, copies, export, delete.into_iter().collect()] {
		if group.is_empty() {
			continue;
		}
		if !items.is_empty() {
			items.push(MenuItem::separator());
		}
		items.extend(group);
	}
	items
}

/// Past the threshold, an armed press starts a drag of the selection:
/// names (or a `SELECT`/`INSERT`) from the name column, statements (and a
/// table's rows) from the Schema column.
fn drag_move_at(app: &mut Tern, id: u64, sheet: bool, x: f32, y: f32) {
	let Some(listing) = listing_mut(app, id, sheet) else {
		return;
	};
	let Some(press) = &listing.press else {
		return;
	};
	if Vec2::new(x, y).distance(press.at) < DRAG_THRESHOLD {
		return;
	}
	let sql = press.sql;
	let items: Vec<(Item, String)> = listing
		.picked()
		.iter()
		.map(|r| (r.item.clone(), r.sql.clone()))
		.collect();
	if items.is_empty() {
		listing.press = None;
		return;
	}
	let text = if sql && items.iter().any(|(i, _)| matches!(i, Item::Object(..))) {
		// The statements and rows come from the engine: the drag starts on a
		// move once they landed.
		let Some(text) = statements(app, id, sheet, &items) else {
			return;
		};
		text
	} else {
		let items: Vec<Item> = items.into_iter().map(|(i, _)| i).collect();
		drop_text(&items, app.session.settings.sqlite.drop)
	};
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	{
		let listing = if sheet {
			&mut view.schema_tree.listing
		} else {
			&mut view.structure.listing
		};
		listing.press = None;
		listing.dragging = true;
		for l in [view.structure.listing.list, view.schema_tree.listing.list] {
			if let Some(m) = app.ui.state_mut::<DropMeta>(l) {
				m.own = true;
			}
		}
	}
	app.ui
		.start_drag(DragData { text: Some(text), ..DragData::default() }, None, DragOps::COPY);
}

/// The statements a drag from the Schema column carries (DB4S's SQL-column
/// mime data): each object's `CREATE` statement, and after a table's its
/// rows as `INSERT`s, once the engine read them for the armed press (asked
/// for on the first call; `None` until they landed).
fn statements(app: &mut Tern, id: u64, sheet: bool, items: &[(Item, String)]) -> Option<String> {
	let objects: Vec<(String, Option<ObjectId>)> = items
		.iter()
		.filter_map(|(item, sql)| match item {
			Item::Object(kind, oid) => {
				Some((sql.clone(), (*kind == Kind::Table).then(|| oid.clone())))
			},
			_ => None,
		})
		.collect();
	let view = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)?;
	let SqliteView { db, structure, schema_tree, .. } = view;
	let listing = if sheet {
		&mut schema_tree.listing
	} else {
		&mut structure.listing
	};
	let press = listing.press.as_mut()?;
	match &press.carried {
		Carried::Ready(text) => Some(text.clone()),
		Carried::Asked(_) => None,
		Carried::Unasked => {
			let Some(db) = db else {
				return Some(String::new());
			};
			press.carried = Carried::Asked(db.submit(Op::Inserts { objects }));
			None
		},
	}
}

/// Runs dropped SQL `text` on block `id`.
fn run_dropped(app: &mut Tern, id: u64, text: String) {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.filter(|v| v.writable())
	else {
		return;
	};
	tools::run(
		view,
		tr!("sqlite.structure.ran_the_dropped_sql").into_owned(),
		tr!("sqlite.structure.couldn_t_run_the_dropped_sql").into_owned(),
		Reload::Schema,
		// A failing statement takes the ones before it back (DB4S rolls a
		// failed multi-statement run back); Undo takes the whole drop back.
		Op::Batch {
			sql:        text,
			mode:       stencil_db::sqlite::run::Batch::Revertible,
			undo_point: true,
		},
		tools::Then::Nothing,
	);
	app.render();
}

/// The area's `state`: the objects by kind, what is unfolded and selected,
/// the toolbar's labels and the row counts.
pub fn state(view: &SqliteView) -> serde_json::Value {
	let objects: Vec<serde_json::Value> = every(&view.schema)
		.iter()
		.flat_map(|(_, objects)| objects)
		.map(|o| {
			serde_json::json!({ "schema": o.id.schema, "kind": o.kind.code(), "name": o.id.name, "fields": o.fields.len() })
		})
		.collect();
	let listed = |l: &Listing| {
		let mut open: Vec<String> = l.open.iter().map(|k| k.replace('\u{1f}', ".")).collect();
		open.sort();
		let mut shut: Vec<String> = l.shut.iter().map(|k| k.replace('\u{1f}', ".")).collect();
		shut.sort();
		serde_json::json!({
			"open": open,
			"shut": shut,
			"selected": l.current().map(|r| r.item.spelled()),
			"picked": l.picked().iter().map(|r| r.item.spelled()).collect::<Vec<_>>(),
			"rows": l.rows.len(),
		})
	};
	let s = &view.structure;
	let mut counts: Vec<(&String, &u64)> = s.counts.by_name.iter().collect();
	counts.sort();
	serde_json::json!({
		"objects": objects,
		"area": listed(&s.listing),
		"sheet": listed(&view.schema_tree.listing),
		"open": listed(&s.listing)["open"],
		"selected": s.listing.current().map(|r| r.item.spelled()),
		"rows": s.listing.rows.len(),
		"counts": { "on": s.counts.on, "error": s.counts.error, "rows": counts.into_iter().map(|(k, v)| serde_json::json!([k, v])).collect::<Vec<_>>() },
		"files": s.files,
		"tools": tools::state(view),
	})
}

/// A `sqlite structure …` world command. `sheet` before a command aims it at
/// the Schema sheet's listing instead of the area's.
#[derive(Clone, Debug, PartialEq, Eq, Grammar)]
pub enum Script {
	/// Unfolds an object (any kind, `main` first) or a schema node.
	#[op("sqlite structure open {name}")]
	Open(String),
	/// Folds an object or a schema node.
	#[op("sqlite structure fold {name}")]
	Fold(String),
	/// Selects that row alone.
	///
	/// The row is `NAME` or `NAME/FIELD`.
	#[op("sqlite structure [sheet] select {name}")]
	Select {
		/// The Schema sheet's listing.
		sheet: bool,
		/// The row.
		name:  String,
	},
	/// Adds the row to the selection (⌘-press).
	///
	/// The row is `NAME` or `NAME/FIELD`.
	#[op("sqlite structure [sheet] pick {name}")]
	Pick {
		/// The Schema sheet's listing.
		sheet: bool,
		/// The row.
		name:  String,
	},
	/// Opens the current row's context menu.
	#[op("sqlite structure [sheet] menu")]
	Menu {
		/// The Schema sheet's listing.
		sheet: bool,
	},
	/// Drops text onto the listing (runs it).
	#[op("sqlite structure drop-sql {sql}")]
	DropSql(String),
	/// Runs an action as its keys would.
	#[op("sqlite structure [sheet] {chord}")]
	Chord {
		/// The Schema sheet's listing.
		sheet: bool,
		/// The action.
		chord: Chord,
	},
}

impl Script {
	/// Runs it on block `id`.
	#[cfg(native)]
	pub fn run(&self, app: &mut Tern, id: u64) -> Result<Settle<Tern>, CommandError> {
		let find = |app: &Tern, sheet: bool, name: &str| -> Result<String, CommandError> {
			let (object, field) = match name.split_once('/') {
				Some((o, f)) => (o, Some(f)),
				None => (name, None),
			};
			listing(app, id, sheet)
				.and_then(|l| {
					l.rows.iter().find(|r| match (&r.item, field) {
						(Item::Schema(s), None) => s == object,
						(Item::Object(_, oid), None) => oid.name == object || oid.to_string() == object,
						(Item::Field(_, oid, f), Some(want)) => {
							(oid.name == object || oid.to_string() == object) && f == want
						},
						_ => false,
					})
				})
				.map(|r| r.key.clone())
				.ok_or_else(|| {
					CommandError::Failed(tr!(
						"sqlite.structure.no_row_is_called_name_unfold_its",
						name = format!("{:?}", name)
					))
				})
		};
		match self {
			Self::Open(name) | Self::Fold(name) => {
				let key = find(app, false, name)?;
				fold(app, id, false, &key, Some(matches!(self, Self::Open(_))));
			},
			Self::Select { sheet, name } | Self::Pick { sheet, name } => {
				let key = find(app, *sheet, name)?;
				if let Some(l) = listing_mut(app, id, *sheet) {
					if matches!(self, Self::Pick { .. }) {
						l.toggle(&key);
					} else {
						l.select(&key);
					}
					let list = l.list;
					app.ui.focus(list);
				}
				repaint(app, id, *sheet);
			},
			Self::Menu { sheet } => {
				let node = listing(app, id, *sheet)
					.and_then(|l| l.current())
					.map(|r| r.node)
					.ok_or_else(|| {
						CommandError::Failed(tr!("sqlite.structure.nothing_is_selected").into_owned())
					})?;
				let r = app.ui.rect(node).raw();
				let z = crate::view::zoom::factor(app);
				open_menu(app, id, *sheet, r.x + 120.0 * z, r.max().y);
			},
			Self::Chord { sheet, chord } => {
				if *sheet && let Some(list) = listing(app, id, true).map(|l| l.list) {
					app.ui.focus(list);
				}
				let ready = app
					.stage
					.registered::<crate::view::sqlite::SqliteView>(id)
					.is_some_and(|v| applies(app, v, *chord));
				if !ready {
					return Err(CommandError::Failed(tr!(
						"sqlite.structure.value_can_t_run_now",
						value = stencil_i18n::Arg::display(&(chord.label()))
					)));
				}
				self::chord(app, id, *chord);
			},
			Self::DropSql(sql) => run_dropped(app, id, sql.clone()),
		}
		Ok(Settle::Until { done: super::settled, then: super::world::SETTLE_MS })
	}
}

#[cfg(test)]
mod tests {
	use stencil_db::sqlite::{ident::ObjectId, schema::Schema};

	use super::{Item, Kind, Script, drop_text, edit_sql, row_counts_sql};
	use crate::settings::sqlite::DropSettings;

	fn field(schema: &str, table: &str, name: &str) -> Item {
		Item::Field(Kind::Table, ObjectId::new(schema, table), name.into())
	}

	fn table(schema: &str, name: &str) -> Item {
		Item::Object(Kind::Table, ObjectId::new(schema, name))
	}

	const NAMES: DropSettings = DropSettings {
		select_query: false,
		insert:       false,
		qualified:    false,
		quoted:       true,
	};

	#[test]
	fn fields_of_one_table_drop_as_select_or_insert() {
		let items = [field("main", "t", "a"), field("main", "t", "b")];
		let select = DropSettings { select_query: true, ..NAMES };
		assert_eq!(drop_text(&items, select), "SELECT \"a\", \"b\" FROM \"t\";\n");
		let insert = DropSettings { insert: true, ..NAMES };
		assert_eq!(drop_text(&items, insert), "INSERT INTO \"t\" (\"a\", \"b\") VALUES (?a, ?b);\n");
		assert_eq!(drop_text(&items, NAMES), "\"a\", \"b\"");
	}

	#[test]
	fn a_table_drops_as_select_star_or_default_insert() {
		let items = [table("main", "t")];
		assert_eq!(
			drop_text(&items, DropSettings { select_query: true, ..NAMES }),
			"SELECT * FROM \"t\";"
		);
		assert_eq!(
			drop_text(&items, DropSettings { insert: true, ..NAMES }),
			"INSERT INTO \"t\" DEFAULT VALUES;\n"
		);
		assert_eq!(drop_text(&items, NAMES), "\"t\"");
	}

	#[test]
	fn qualified_names_prefix_attached_schemas_but_not_main() {
		let opts = DropSettings { qualified: true, quoted: false, ..NAMES };
		assert_eq!(
			drop_text(&[field("aux", "t", "a"), field("aux", "t", "b")], opts),
			"aux.t.a, aux.t.b"
		);
		assert_eq!(drop_text(&[field("main", "t", "a")], opts), "t.a");
		let select = DropSettings { select_query: true, ..opts };
		assert_eq!(drop_text(&[field("aux", "t", "a")], select), "SELECT aux.t.a FROM aux.t;\n");
	}

	#[test]
	fn fields_of_two_tables_or_mixed_kinds_drop_as_names() {
		let select = DropSettings { select_query: true, ..NAMES };
		assert_eq!(
			drop_text(&[field("main", "t", "a"), field("main", "u", "b")], select),
			"\"a\", \"b\""
		);
		assert_eq!(drop_text(&[table("main", "t"), field("main", "t", "a")], select), "\"t\".\"a\"");
		let view = Item::Object(Kind::View, ObjectId::main("v"));
		assert_eq!(drop_text(&[view], select), "\"v\"");
	}

	#[test]
	fn a_schema_and_a_table_compose_a_qualified_name() {
		let select = DropSettings { select_query: true, ..NAMES };
		assert_eq!(
			drop_text(&[Item::Schema("aux".into()), table("aux", "t")], select),
			"\"aux\".\"t\""
		);
	}

	#[test]
	fn row_counts_union_every_table_and_view_of_main() {
		assert_eq!(row_counts_sql(&Schema::new()), None);
		let mut c = stencil_db::sqlite::conn::Conn::new();
		c.open(
			stencil_db::sqlite::conn::Target::Memory,
			&stencil_db::sqlite::conn::OpenOptions::default(),
		)
		.unwrap();
		c.execute(
			"CREATE TABLE b(x); CREATE TABLE \"it's\"(y); CREATE VIEW v AS SELECT 1;",
			stencil_db::sqlite::conn::Source::User,
		)
		.unwrap();
		let sql = row_counts_sql(c.schema()).unwrap();
		assert_eq!(
			sql,
			"SELECT 'b' AS \"name\", 'table' AS \"type\", COUNT(*) AS \"rows\" FROM \"b\"\nUNION \
			 SELECT 'it''s' AS \"name\", 'table' AS \"type\", COUNT(*) AS \"rows\" FROM \
			 \"it's\"\nUNION SELECT 'v' AS \"name\", 'view' AS \"type\", COUNT(*) AS \"rows\" FROM \
			 \"v\""
		);
		let rows = c.fetch_all(&sql, None).unwrap();
		assert_eq!(rows.rows.len(), 3);
	}

	#[test]
	fn editing_a_view_drops_it_first_and_a_trigger_without_if_exists() {
		let id = ObjectId::main("v");
		assert_eq!(
			edit_sql(Kind::View, &id, "CREATE VIEW v AS SELECT 1"),
			"DROP VIEW IF EXISTS \"main\".\"v\";\nCREATE VIEW v AS SELECT 1;\n"
		);
		assert_eq!(
			edit_sql(
				Kind::Trigger,
				&ObjectId::main("t"),
				"CREATE TRIGGER t AFTER INSERT ON x BEGIN SELECT 1; END;"
			),
			"DROP TRIGGER \"main\".\"t\";\nCREATE TRIGGER t AFTER INSERT ON x BEGIN SELECT 1; END;\n"
		);
	}

	#[test]
	fn scripts_round_trip() {
		for text in [
			"sqlite structure open \"albums\"",
			"sqlite structure sheet select \"albums/title\"",
			"sqlite structure pick \"tracks\"",
			"sqlite structure sheet menu",
			"sqlite structure delete",
			"sqlite structure sheet copy-drop",
			"sqlite structure drop-sql \"CREATE TABLE x(a)\"",
			"sqlite structure counts",
			"sqlite structure sheet menu-key",
		] {
			let script: Script = text.parse().unwrap();
			assert_eq!(script.to_string().parse::<Script>(), Ok(script));
		}
	}
}
