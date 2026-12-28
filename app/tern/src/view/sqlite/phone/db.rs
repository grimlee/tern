//! The database page (the phone's Structure area): a filter field, the
//! tables with their row counts and columns, the views, then the indices,
//! triggers and attached databases. A table or view pushes its grid; a
//! table swipes left to Export and Drop (the long-press menu holds both);
//! the pill holds ⋯ (the database sheet), New and **Run SQL**.

use stencil_db::sqlite::{ObjectId, schema::Objects};
use stencil_i18n::tr;
use stencil_kit::MenuItem;
use stencil_math::Vec2;
use stencil_ui::{
	Document, EventKind, NodeId, PointerButton, RetainedComponent, Tag,
	css::{Property as P, Transform},
	ui,
};
use tern_icons::Icon;

use super::super::{SqliteView, dialogs, phone_query, structure, tools};
use crate::view::{
	Tern,
	block_pill::{self, Act, Pill},
	menus,
	touch::{self, Haptic},
};

/// How wide the revealed swipe actions are (two 72px buttons).
const ACTIONS_W: f32 = 144.0;
/// How far a finger must move sideways before the row follows it (px).
const SLOP: f32 = 8.0;
/// Past this share of the row's width a released swipe commits Drop.
const FULL: f32 = 0.7;

/// The database page.
pub struct DbPage {
	/// The filter field.
	filter:   NodeId,
	/// The sections (`DbList` component root).
	list:     NodeId,
	/// Its action pill.
	pub pill: Pill,
	/// The row whose swipe actions show (its key).
	open:     Option<String>,
	/// A swipe in progress.
	swipe:    Option<Swipe>,
	/// A swipe just ended: its click opens nothing.
	swiped:   bool,
}

/// A finger on a table row.
struct Swipe {
	/// The row's key.
	key:      String,
	/// The row's face (what moves).
	face:     NodeId,
	/// Where the press was.
	at:       Vec2,
	/// The face's offset at the press (open rows start at −144).
	base:     f32,
	/// The offset now.
	dx:       f32,
	/// The row follows the finger (past the slop, sideways).
	tracking: bool,
	/// The reveal threshold was crossed (its impact played).
	revealed: bool,
	/// The full-swipe threshold was crossed.
	full:     bool,
	/// The row's width.
	width:    f32,
}

/// Mounts block `id`'s database page into the Structure area `parent`.
pub fn mount(ui: &mut Document, parent: NodeId, id: u64) -> DbPage {
	let root = ui.create(Tag::Div);
	ui.append(parent, root);
	let (mut filter, mut list_slot) = (NodeId::default(), NodeId::default());
	ui!(patch ui, root =>
		<div class="sqp-page sqp-db" aria-label={tr!("sqlite.phone_db.database")}>
			<div class="sqp-scroll">
				<label class="sqp-filter">
					<i:search/>
					<input ref={&mut filter} type="search" spellcheck="false" aria-label={tr!("sqlite.phone_db.filter_objects")}/>
				</label>
				<div ref={&mut list_slot}/>
			</div>
		</div>
	);
	ui.on(filter, EventKind::Input, move |doc, _| crate::view::defer(doc, Tern::render));
	let list = ui.mount_component::<DbList>(list_slot, DbListProps::default());
	ui.on_action(list, move |doc, act: &DbListAct| {
		let act = act.clone();
		crate::view::defer(doc, move |app| match act {
			DbListAct::Tap(o) => tapped(app, id, &o),
			DbListAct::Menu { obj, x, y } => {
				super::lifted(app);
				menu(app, id, &obj, x, y);
			},
			DbListAct::Press { key, face, x, y } => press(app, id, &key, face, x, y),
			DbListAct::Drag { x, y } => drag(app, id, x, y),
			DbListAct::Release => release(app, id),
			DbListAct::Export(oid) => {
				close_swipe(app, id);
				export(app, id, &oid);
			},
			DbListAct::Drop(oid) => {
				close_swipe(app, id);
				ask_drop(app, id, &oid);
			},
			DbListAct::ClearSwiped => {
				if let Some(view) = app
					.stage
					.registered_mut::<crate::view::sqlite::SqliteView>(id)
				{
					view.phone.db.swiped = false;
				}
			},
		});
		true
	});
	let pill = block_pill::mount(ui, root);
	block_pill::set(ui, pill, vec![
		Act::new(tr!("sqlite.phone_db.more"))
			.icon(Icon::More)
			.bare()
			.key("more")
			.on_click(move |doc| {
				crate::view::defer(doc, move |app| phone_query::open_db_sheet(app, id));
			}),
		Act::new(tr!("sqlite.phone_db.new"))
			.icon(Icon::Plus)
			.key("new")
			.on_click(move |doc| crate::view::defer(doc, move |app| new_menu(app, id))),
		Act::new(tr!("sqlite.phone_db.run_sql"))
			.icon(Icon::Code)
			.primary()
			.key("sql")
			.on_click(move |doc| crate::view::defer(doc, move |app| phone_query::open_sql(app, id))),
	]);
	DbPage { filter, list, pill, open: None, swipe: None, swiped: false }
}

/// New in the pill: Create table… or Create index….
fn new_menu(app: &mut Tern, id: u64) {
	let Some(pill) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.map(|v| v.phone.db.pill)
	else {
		return;
	};
	let writable = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.is_some_and(SqliteView::writable);
	let r = app.ui.rect(pill.pill).raw();
	let items = vec![
		MenuItem::new(tr!("sqlite.phone_db.create_table"))
			.lead(Icon::Table)
			.disabled(!writable)
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| phone_query::open_schema(app, id, None));
			}),
		MenuItem::new(tr!("sqlite.phone_db.create_index"))
			.lead(Icon::Key)
			.disabled(!writable)
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| dialogs::edit_index(app, id, None));
			}),
	];
	menus::open_at(app, r.x + 8.0, r.y - 96.0, items);
}

/// Brings the page up to date with the schema, the row counts and the
/// filter.
pub fn sync(ui: &mut Document, view: &mut SqliteView) {
	let filter = ui.input_value(view.phone.db.filter).trim().to_lowercase();
	let key = (view.schema_seq, view.structure.facts(), filter.clone(), view.writable());
	if ui
		.component_state::<DbList>(view.phone.db.list)
		.is_some_and(|s| s.0.key == key)
	{
		return;
	}
	let list = view.phone.db.list;
	let main = view.schema.schemata.get("main");
	let total: usize = view
		.schema
		.schemata
		.values()
		.map(|o| o.tables.len() + o.views.len() + o.indices.len() + o.triggers.len())
		.sum();
	ui.set_attr(
		view.phone.db.filter,
		"placeholder",
		tr!("sqlite.phone_db.filter_total_objects", total = stencil_i18n::Arg::display(&total)),
	);
	let hit = |name: &str| filter.is_empty() || name.to_lowercase().contains(&filter);
	let empty = Objects::default();
	let objects = main.unwrap_or(&empty);
	let mut sections = Vec::new();
	let tables: Vec<_> = objects.tables.values().filter(|t| hit(&t.name)).collect();
	if !tables.is_empty() {
		sections.push(DbSection {
			label: "Tables",
			rows:  tables
				.into_iter()
				.map(|t| {
					let cols: Vec<&str> = t.fields.iter().map(|f| f.name.as_str()).collect();
					let count = view.structure.row_count(&t.name);
					DbRowItem::new(
						Obj::Table(view.schema.object_id("main", &t.name)),
						cols.join(" · "),
						count,
					)
				})
				.collect(),
		});
	}
	let views: Vec<_> = objects.views.values().filter(|v| hit(&v.name)).collect();
	if !views.is_empty() {
		sections.push(DbSection {
			label: "Views",
			rows:  views
				.into_iter()
				.map(|v| {
					let cols: Vec<&str> = v.fields.iter().map(|f| f.name.as_str()).collect();
					let count = view.structure.row_count(&v.name);
					DbRowItem::new(
						Obj::View(view.schema.object_id("main", &v.name)),
						cols.join(" · "),
						count,
					)
				})
				.collect(),
		});
	}
	let indices: Vec<_> = objects.indices.values().filter(|i| hit(&i.name)).collect();
	if !indices.is_empty() {
		sections.push(DbSection {
			label: "Indices",
			rows:  indices
				.into_iter()
				.map(|i| {
					let cols: Vec<&str> = i.columns.iter().map(|c| c.name_or_expr.as_str()).collect();
					let meta = format!("{} · {}", i.table, cols.join(", "));
					DbRowItem::new(Obj::Index(view.schema.object_id("main", &i.name)), meta, None)
				})
				.collect(),
		});
	}
	let triggers: Vec<_> = objects.triggers.values().filter(|t| hit(&t.name)).collect();
	if !triggers.is_empty() {
		sections.push(DbSection {
			label: "Triggers",
			rows:  triggers
				.into_iter()
				.map(|t| {
					DbRowItem::new(
						Obj::Trigger(view.schema.object_id("main", &t.name)),
						t.table.clone(),
						None,
					)
				})
				.collect(),
		});
	}
	let attached: Vec<&String> = view
		.schema
		.schemata
		.keys()
		.filter(|s| *s != "main" && *s != "temp" && hit(s))
		.collect();
	if !attached.is_empty() {
		sections.push(DbSection {
			label: "Attached",
			rows:  attached
				.into_iter()
				.map(|schema| {
					let file = view
						.structure
						.files()
						.get(schema)
						.cloned()
						.unwrap_or_default();
					DbRowItem::new(Obj::Schema(schema.clone()), file, None)
				})
				.collect(),
		});
	}
	view.phone.db.open = None;
	ui.patch_component::<DbList>(list, DbListProps { key, sections });
}

#[derive(Clone, PartialEq)]
struct DbRowItem {
	key:        String,
	obj:        Obj,
	name:       String,
	detail:     String,
	count_text: Option<String>,
	aria_label: String,
}

impl DbRowItem {
	fn new(obj: Obj, detail: String, count: Option<u64>) -> Self {
		let key = obj.key();
		let name = obj.name().to_owned();
		let count_text =
			count.map(|n| super::super::browse::thousands(usize::try_from(n).unwrap_or(usize::MAX)));
		let aria_label = match count {
			Some(n) => format!("{name}, {n} rows"),
			None => name.clone(),
		};
		Self { key, obj, name, detail, count_text, aria_label }
	}
}

#[derive(Clone, PartialEq)]
struct DbSection {
	label: &'static str,
	rows:  Vec<DbRowItem>,
}

#[derive(Clone, Default, PartialEq)]
struct DbListProps {
	key:      (u64, u64, String, bool),
	sections: Vec<DbSection>,
}

#[derive(Clone)]
enum DbListAct {
	Tap(Obj),
	Menu { obj: Obj, x: f32, y: f32 },
	Press { key: String, face: NodeId, x: f32, y: f32 },
	Drag { x: f32, y: f32 },
	Release,
	Export(ObjectId),
	Drop(ObjectId),
	ClearSwiped,
}

struct DbList;

impl RetainedComponent for DbList {
	type Action = DbListAct;
	type Props<'a> = DbListProps;
	type State = (DbListProps, bool);

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Div);
		doc.add_class(root, "sqp-list");
		doc.append(parent, root);
		(root, (props, true))
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut Self::State, props: Self::Props<'_>) {
		if state.0 != props {
			state.0 = props;
			state.1 = true;
		}
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut Self::State) {
		if !state.1 {
			return;
		}
		state.1 = false;
		let p = &state.0;
		ui!(patch doc, root =>
			<div class="sqp-list">
				if p.sections.is_empty() {
					<div class="sqp-none">{tr!("sqlite.phone_db.no_objects_match")}</div>
				} else {
					for sec in &p.sections, key = sec.label {
						<section class="sqp-sec" aria-label={sec.label}>
							<div class="sqp-sec-h">{sec.label}<span class="n">{sec.rows.len().to_string()}</span></div>
							<div class="sqp-group" role="list">
								for row in &sec.rows, key = row.key.clone() {
									<ObjectRow props={row.clone()} on:action={move |doc, _, act: &DbListAct| {
										doc.emit(root, act.clone());
										true
									}}/>
								}
							</div>
						</section>
					}
				}
			</div>
		);
	}
}

struct ObjectRowState {
	props: DbRowItem,
	face:  NodeId,
}

struct ObjectRow;

impl RetainedComponent for ObjectRow {
	type Action = DbListAct;
	type Props<'a> = DbRowItem;
	type State = ObjectRowState;

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Div);
		doc.add_class(root, "sqp-obj");
		doc.set_attr(root, "role", "listitem");
		doc.append(parent, root);
		(root, ObjectRowState { props, face: NodeId::default() })
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut Self::State, props: Self::Props<'_>) {
		state.props = props;
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut Self::State) {
		let r = &state.props;
		let opens = matches!(r.obj, Obj::Table(_) | Obj::View(_));
		let icon = r.obj.icon();
		let obj_tap = r.obj.clone();
		let obj_down = r.obj.clone();
		let key_down = r.key.clone();
		ui!(patch doc, root =>
			<div class="sqp-obj" class:sys={r.name.starts_with("sqlite_")} role="listitem" data-key={r.key.as_str()}>
				if let Obj::Table(oid) = &r.obj {
					<div class="sqp-swacts" aria-hidden="true">
						<button class="sqp-swact exp" type="button" tabindex="-1"
							on:click={DbListAct::Export(oid.clone())}><i:share/><span>{tr!("sqlite.phone_db.export")}</span></button>
						<button class="sqp-swact drop" type="button" tabindex="-1"
							on:click={DbListAct::Drop(oid.clone())}><i:trash/><span>{tr!("sqlite.phone_db.drop")}</span></button>
					</div>
				}
				<div ref={&mut state.face} class="sqp-face tp-press" role="button" tabindex="0" aria-label={r.aria_label.as_str()}
					on:click={move |doc, _| doc.emit(root, DbListAct::Tap(obj_tap.clone()))}
					on:pointerdown={move |doc, ev| {
						if ev.button == PointerButton::Secondary {
							ev.prevent();
							ev.stop();
							doc.emit(root, DbListAct::Menu { obj: obj_down.clone(), x: ev.x, y: ev.y });
						} else if matches!(obj_down, Obj::Table(_)) {
							doc.emit(root, DbListAct::Press { key: key_down.clone(), face: ev.current, x: ev.x, y: ev.y });
						}
					}}
					on:pointermove={move |doc, ev| doc.emit(root, DbListAct::Drag { x: ev.x, y: ev.y })}
					on:pointerup={move |doc, _| doc.emit(root, DbListAct::Release)}
					on:pointercancel={move |doc, _| doc.emit(root, DbListAct::Release)}>
					<span class="sqp-tile"><i:{icon} aria-hidden="true"/></span>
					<span class="sqp-txt">
						<span class="sqp-name">{r.name.as_str()}</span>
						if !r.detail.is_empty() {
							<span class="sqp-meta">{r.detail.as_str()}</span>
						}
					</span>
					if let Some(count_text) = &r.count_text {
						<span class="sqp-count">{count_text}</span>
					}
					if opens {
						<span class="sqp-chev"><i:chev-r/></span>
					}
				</div>
			</div>
		);
	}
}

/// What a row of the page is.
#[derive(Clone, Debug, PartialEq)]
enum Obj {
	/// A table (pushes its grid; swipes to Export and Drop).
	Table(ObjectId),
	/// A view (pushes its grid).
	View(ObjectId),
	/// An index.
	Index(ObjectId),
	/// A trigger.
	Trigger(ObjectId),
	/// An attached database's schema.
	Schema(String),
}

impl Obj {
	/// Its key (`data-key`): `table:tracks`, `view:…`, …
	fn key(&self) -> String {
		match self {
			Self::Table(o) => format!("table:{}", o.name),
			Self::View(o) => format!("view:{}", o.name),
			Self::Index(o) => format!("index:{}", o.name),
			Self::Trigger(o) => format!("trigger:{}", o.name),
			Self::Schema(s) => format!("schema:{s}"),
		}
	}

	/// What it is called.
	fn name(&self) -> &str {
		match self {
			Self::Table(o) | Self::View(o) | Self::Index(o) | Self::Trigger(o) => &o.name,
			Self::Schema(s) => s,
		}
	}

	/// Its glyph.
	const fn icon(&self) -> Icon {
		match self {
			Self::Table(_) => Icon::Table,
			Self::View(_) => Icon::Eye,
			Self::Index(_) => Icon::Key,
			Self::Trigger(_) => Icon::Bolt,
			Self::Schema(_) => Icon::Database,
		}
	}

	/// Its structure kind.
	const fn kind(&self) -> Option<(structure::Kind, &ObjectId)> {
		match self {
			Self::Table(o) => Some((structure::Kind::Table, o)),
			Self::View(o) => Some((structure::Kind::View, o)),
			Self::Index(o) => Some((structure::Kind::Index, o)),
			Self::Trigger(o) => Some((structure::Kind::Trigger, o)),
			Self::Schema(_) => None,
		}
	}
}

/// A tap on a row: closes an open swipe, else pushes a table's or view's
/// grid (an index, trigger or database opens its menu).
fn tapped(app: &mut Tern, id: u64, obj: &Obj) {
	let Some(page) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.map(|v| &mut v.phone.db)
	else {
		return;
	};
	if std::mem::take(&mut page.swiped) {
		return;
	}
	if page.open.is_some() {
		close_swipe(app, id);
		return;
	}
	match obj {
		Obj::Table(oid) | Obj::View(oid) => super::open_table(app, id, oid),
		other => {
			let face = app
				.stage
				.registered::<crate::view::sqlite::SqliteView>(id)
				.and_then(|v| row_face(&app.ui, v, &other.key()));
			let (x, y) = face.map_or((24.0, 200.0), |f| {
				let r = app.ui.rect(f).raw();
				(r.x + 16.0, r.max().y)
			});
			menu(app, id, other, x, y);
		},
	}
}

/// The face of the row keyed `key`.
fn row_face(ui: &Document, view: &SqliteView, key: &str) -> Option<NodeId> {
	for &sec in ui.children(view.phone.db.list) {
		for &child in ui.children(sec) {
			if ui.has_class(child, "sqp-group") {
				for &row in ui.children(child) {
					if ui.attr(row, "data-key").and_then(|v| v.text()).as_deref() == Some(key) {
						return ui.component_state::<ObjectRow>(row).map(|s| s.face);
					}
				}
			}
		}
	}
	None
}

/// A press on a table row: a swipe may start.
fn press(app: &mut Tern, id: u64, key: &str, face: NodeId, x: f32, y: f32) {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	else {
		return;
	};
	let page = &mut view.phone.db;
	let base = if page.open.as_deref() == Some(key) {
		-ACTIONS_W
	} else {
		0.0
	};
	let width = app.ui.rect(face).raw().w.max(1.0);
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	else {
		return;
	};
	view.phone.db.swipe = Some(Swipe {
		key: key.to_owned(),
		face,
		at: Vec2::new(x, y),
		base,
		dx: base,
		tracking: false,
		revealed: base != 0.0,
		full: false,
		width,
	});
}

/// The finger moves: past the slop sideways the row follows it 1:1, the
/// actions showing under it (a light impact as they're revealed, a medium
/// one past the full swipe).
fn drag(app: &mut Tern, id: u64, x: f32, y: f32) {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	else {
		return;
	};
	let Some(s) = view.phone.db.swipe.as_mut() else {
		return;
	};
	let d = Vec2::new(x, y) - s.at;
	if !s.tracking {
		if d.x.abs() < SLOP || d.x.abs() < d.y.abs() {
			return;
		}
		s.tracking = true;
	}
	s.dx = (s.base + d.x).clamp(-s.width, 0.0);
	let face = s.face;
	let at = s.dx;
	let reveal = at <= -ACTIONS_W * 0.5;
	let full = at <= -s.width * FULL;
	let mut feel = None;
	if reveal != s.revealed {
		s.revealed = reveal;
		if reveal {
			feel = Some(Haptic::Light);
		}
	}
	if full != s.full {
		s.full = full;
		if full {
			feel = Some(Haptic::Medium);
		}
	}
	let ui = &mut app.ui;
	ui.add_class(face, "dragging");
	ui.remove_class(face, "settle");
	ui.style(face).set(P::Transform, Transform::translate_x(at));
	if let Some(feel) = feel {
		touch::haptic(app, feel);
	}
}

/// The finger lifts: a full swipe drops the table (asking first); past
/// half the actions they stay open; else the row springs back.
fn release(app: &mut Tern, id: u64) {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	else {
		return;
	};
	let Some(s) = view.phone.db.swipe.take() else {
		return;
	};
	if !s.tracking {
		return;
	}
	view.phone.db.swiped = true;
	let open = s.revealed && !s.full;
	view.phone.db.open = open.then(|| s.key.clone());
	let ui = &mut app.ui;
	ui.remove_class(s.face, "dragging");
	ui.add_class(s.face, "settle");
	ui.style(s.face)
		.set(P::Transform, Transform::translate_x(if open { -ACTIONS_W } else { 0.0 }));
	// The click a mouse release makes comes after this; a finger's swipe
	// clicks nothing.
	let list = view.phone.db.list;
	app.ui.after_for(list, 0.0, move |doc| {
		doc.emit(list, DbListAct::ClearSwiped);
	});
	if s.full
		&& let Some(name) = s.key.strip_prefix("table:")
	{
		ask_drop(app, id, &ObjectId::main(name));
	}
}

/// Closes the row whose swipe actions show.
fn close_swipe(app: &mut Tern, id: u64) {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	else {
		return;
	};
	let Some(key) = view.phone.db.open.take() else {
		return;
	};
	if let Some(face) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| row_face(&app.ui, v, &key))
	{
		app.ui.add_class(face, "settle");
		app.ui
			.style(face)
			.set(P::Transform, Transform::translate_x(0.0));
	}
}

/// Opens row `key`'s swipe actions, as a finger would (scenarios).
#[cfg(native)]
pub fn reveal(app: &mut Tern, id: u64, table: &str) -> bool {
	let key = format!("table:{table}");
	let Some(face) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| row_face(&app.ui, v, &key))
	else {
		return false;
	};
	close_swipe(app, id);
	app.ui.add_class(face, "settle");
	app.ui
		.style(face)
		.set(P::Transform, Transform::translate_x(-ACTIONS_W));
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	{
		view.phone.db.open = Some(key);
	}
	true
}

/// Opens object `name`'s long-press menu under its row (scenarios).
#[cfg(native)]
pub fn menu_of(app: &mut Tern, id: u64, name: &str) -> bool {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return false;
	};
	let main = view.schema.schemata.get("main");
	let obj = main.and_then(|o| {
		if o.tables.contains_key(name) {
			Some(Obj::Table(view.schema.object_id("main", name)))
		} else if o.views.contains_key(name) {
			Some(Obj::View(view.schema.object_id("main", name)))
		} else if o.indices.contains_key(name) {
			Some(Obj::Index(view.schema.object_id("main", name)))
		} else if o.triggers.contains_key(name) {
			Some(Obj::Trigger(view.schema.object_id("main", name)))
		} else {
			None
		}
	});
	let Some(obj) = obj else {
		return false;
	};
	let Some(face) = row_face(&app.ui, view, &obj.key()) else {
		return false;
	};
	let r = app.ui.rect(face).raw();
	menu(app, id, &obj, r.x + 24.0, r.center().y);
	true
}

/// The row's long-press menu: everything the desktop's structure menu,
/// toolbar and shortcuts did for it, the swipe actions among them; Drop
/// last. What a read-only database can't do is left out, and rows name
/// no noun: the menu is the object's own.
fn menu(app: &mut Tern, id: u64, obj: &Obj, x: f32, y: f32) {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return;
	};
	let writable = view.writable();
	let mut items = Vec::new();
	match obj {
		Obj::Table(oid) | Obj::View(oid) => {
			let o = oid.clone();
			items.push(
				MenuItem::new(tr!("sqlite.phone_db.browse"))
					.lead(Icon::Table)
					.on_click(move |doc: &mut Document| {
						let o = o.clone();
						crate::view::defer(doc, move |app| super::open_table(app, id, &o));
					}),
			);
		},
		_ => {},
	}
	match obj {
		Obj::Table(oid) if writable => {
			let (a, b) = (oid.clone(), oid.clone());
			items.push(
				MenuItem::new(tr!("sqlite.menus.modify"))
					.lead(Icon::Pen)
					.on_click(move |doc: &mut Document| {
						let a = a.clone();
						crate::view::defer(doc, move |app| phone_query::open_schema(app, id, Some(a)));
					}),
			);
			items.push(
				MenuItem::new(tr!("sqlite.phone_db.create_index"))
					.lead(Icon::Key)
					.on_click(move |doc: &mut Document| {
						let b = b.clone();
						crate::view::defer(doc, move |app| dialogs::create_index_on(app, id, b));
					}),
			);
		},
		Obj::Table(_) => {},
		Obj::Index(oid) | Obj::View(oid) | Obj::Trigger(oid) if writable => {
			if let Some((kind, _)) = obj.kind() {
				let o = oid.clone();
				let label = match kind {
					structure::Kind::View | structure::Kind::Trigger => {
						tr!("sqlite.menus.edit_in_sql")
					},
					_ => tr!("sqlite.menus.modify"),
				};
				items.push(
					MenuItem::new(label)
						.lead(Icon::Pen)
						.on_click(move |doc: &mut Document| {
							let o = o.clone();
							crate::view::defer(doc, move |app| {
								structure::modify_object(app, id, kind, &o);
							});
						}),
				);
			}
		},
		Obj::Index(_) | Obj::View(_) | Obj::Trigger(_) => {},
		Obj::Schema(name) => {
			items.extend(tools::detach_item(app, id).map(|i| i.title(name.clone())));
		},
	}
	if let Some((kind, oid)) = obj.kind() {
		if !items.is_empty() {
			items.push(MenuItem::separator());
		}
		let sql = create_sql(view, kind, oid);
		if !sql.is_empty() {
			items.push(
				MenuItem::new(tr!("sqlite.phone_db.copy_create_statement"))
					.lead(Icon::Copy)
					.on_click(move |doc: &mut Document| {
						doc.copy(sql.clone());
						stencil_kit::toast_level(
							doc,
							stencil_kit::ToastLevel::Success,
							&tr!("sqlite.phone_db.copied_the_create_statement"),
							"",
						);
					}),
			);
		}
		let name = oid.name.clone();
		items.push(
			MenuItem::new(tr!("sqlite.phone_db.copy_name"))
				.lead(Icon::Clipboard)
				.on_click(move |doc: &mut Document| {
					doc.copy(name.clone());
				}),
		);
	}
	if let Obj::Table(oid) | Obj::View(oid) = obj {
		let o = oid.clone();
		items.push(
			MenuItem::new(tr!("sqlite.phone_db.export_csv_json"))
				.lead(Icon::Share)
				.on_click(move |doc: &mut Document| {
					let o = o.clone();
					crate::view::defer(doc, move |app| export(app, id, &o));
				}),
		);
	}
	if let Some((kind, oid)) = obj.kind().filter(|_| writable) {
		let o = oid.clone();
		items.push(MenuItem::separator());
		items.push(
			MenuItem::new(tr!("sqlite.menus.drop"))
				.lead(Icon::Trash)
				.danger()
				.on_click(move |doc: &mut Document| {
					let o = o.clone();
					crate::view::defer(doc, move |app| {
						if kind == structure::Kind::Table {
							ask_drop(app, id, &o);
						} else {
							structure::ask_delete(app, id, kind, &o);
						}
					});
				}),
		);
	}
	if !items.is_empty() {
		menus::open_at(app, x, y, items);
	}
}

/// `oid`'s stored `CREATE` statement.
fn create_sql(view: &SqliteView, kind: structure::Kind, oid: &ObjectId) -> String {
	let Some(o) = view.schema.schemata.get(&oid.schema) else {
		return String::new();
	};
	let sql = match kind {
		structure::Kind::Table => o.tables.get(&oid.name).map(|t| &t.original_sql),
		structure::Kind::Index => o.indices.get(&oid.name).map(|i| &i.original_sql),
		structure::Kind::View => o.views.get(&oid.name).map(|v| &v.original_sql),
		structure::Kind::Trigger => o.triggers.get(&oid.name).map(|t| &t.original_sql),
	};
	sql.cloned().unwrap_or_default()
}

/// Export (the swipe action): the table's data as CSV or JSON.
fn export(app: &mut Tern, id: u64, oid: &ObjectId) {
	dialogs::export_data(app, id, dialogs::DataKind::Csv, vec![oid.clone()]);
}

/// Drop (the swipe action): asks with the exact scope ("Drop table
/// invoices (60 rows) from main?"); nothing is written until Write.
fn ask_drop(app: &mut Tern, id: u64, oid: &ObjectId) {
	let Some(view) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.filter(|v| v.writable())
	else {
		return;
	};
	let rows = view
		.structure
		.row_count(&oid.name)
		.map_or_default(|n| format!(" ({n} rows)"));
	let question = tr!(
		"sqlite.phone_db.drop_table_value_1_rows_from_value",
		value_1 = stencil_i18n::Arg::display(&(oid.name)),
		rows = stencil_i18n::Arg::display(&(rows)),
		value_2 = stencil_i18n::Arg::display(&(oid.schema))
	);
	let message = stencil_window::system::MessageBox {
		kind:     stencil_window::system::MessageKind::Warning,
		title:    Some(question.clone()),
		message:  question,
		detail:   Some(tr!("sqlite.phone_db.undo_takes_it_back_until_you_write").into_owned()),
		buttons:  vec![
			tr!("sqlite.phone_db.drop_table").into_owned(),
			tr!("sqlite.phone_db.cancel").into_owned(),
		],
		default:  1,
		cancel:   Some(1),
		checkbox: None,
	};
	let oid = oid.clone();
	tools::confirm(app, message, move |app| {
		structure::drop_object(app, id, structure::Kind::Table, &oid);
		if let Some(view) = app
			.stage
			.registered_mut::<crate::view::sqlite::SqliteView>(id)
		{
			super::noted_change(
				view,
				&oid,
				tr!("sqlite.phone_db.dropped_value", value = stencil_i18n::Arg::display(&(oid.name))),
			);
		}
	});
}
