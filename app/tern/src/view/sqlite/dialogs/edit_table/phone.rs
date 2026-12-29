//! Modify table / Create table on the phone (`styles/sqlite-phone-query.css`):
//! the dialog's card fills the block as a page and its desktop body hides;
//! this module draws the pages from the same model.
//!
//! ```text
//! table page    Columns · Keys · Options; column rows with flag chips
//!   column page name, type chips, constraints as switches, default, check
//!     FK page   table chips, column chips, ON DELETE / ON UPDATE, a line
//!               saying what it means
//! ```
//!
//! Columns push their page; Edit order shows ≡ handles: drag one to move its
//! column (it lifts with a medium tap, ticks at each slot it passes and
//! lands with a light one), with up/down twins (the long-press menu has
//! Move up / Move down / Remove). A swipe left on
//! a column (or Remove) takes it out with Undo in the page: nothing is
//! written until Save, which for an existing table first shows the rebuild
//! ("Rebuilds albums: 25 rows copied").

use stencil_db::sqlite::{
	ops::{Op, Reply},
	schema::{Conflict, Constraint},
};
use stencil_i18n::tr;
use stencil_kit::MenuItem;
use stencil_ui::{
	Document, EventKind, NodeId, PointerButton, RetainedComponent, Tag,
	css::{Property as P, Transform},
	ui,
};
use tern_icons::Icon;

use super::{EditTable, Flag, Model, Move, Tab, Text};
use crate::view::{
	Tern,
	block_pill::{self, Act, Pill},
	phone_sheet::{self, Detent, Dismiss, Spec},
	sqlite::phone_query,
	touch::{self, Haptic},
};

/// SQLite's five type affinities, as the column page's chips.
const AFFINITIES: [&str; 5] = ["INTEGER", "TEXT", "REAL", "BLOB", "NUMERIC"];
/// The ON DELETE / ON UPDATE actions a foreign key page offers.
const ACTIONS: [&str; 5] = ["NO ACTION", "CASCADE", "SET NULL", "SET DEFAULT", "RESTRICT"];
/// How far left a column row travels before it shows Remove (px).
const SWIPE: f32 = 56.0;

/// The table page's segment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Seg {
	/// The columns.
	#[default]
	Columns,
	/// Primary, unique and foreign keys, checks.
	Keys,
	/// Name, WITHOUT ROWID, STRICT, ON CONFLICT.
	Options,
}

/// The pages' state, beside the dialog's.
#[derive(Default)]
pub struct Ph {
	/// The page root (`.sqq-et-ph`), once mounted.
	pub root:   Option<NodeId>,
	/// The action pill.
	pill:       Option<Pill>,
	/// The segment shown.
	pub seg:    Seg,
	/// The column whose page shows.
	pub col:    Option<usize>,
	/// Its foreign key page shows.
	pub fk:     bool,
	/// Edit order: ≡ handles.
	pub order:  bool,
	/// The SQL preview is open.
	pub sql:    bool,
	/// The table page the pages were opened from (its Back level).
	pub from:   Option<String>,
	/// A removed column, until Undo or the next change: the model before
	/// and its name.
	pub undo:   Option<(Box<Model>, String)>,
	/// The column row swiped open.
	pub swiped: Option<usize>,
	/// A swipe under way: the row, where it started.
	swipe:      Option<(usize, f32, f32)>,
	/// Edit order: a column held by its ≡ handle.
	drag:       Option<ColDrag>,
}

/// A column dragged by its ≡ handle in Edit order: it follows the finger,
/// the rows it passes slide out of its way, and it lands on release.
struct ColDrag {
	/// The column held.
	from: usize,
	/// Where it would land.
	at:   usize,
	/// The finger's y as it lifted.
	y0:   f32,
	/// The column rows, in order.
	rows: Vec<NodeId>,
	/// The room one row takes (px).
	room: f32,
}

/// Mounts the pages in `d`'s card (the phone).
pub fn mount(ui: &mut Document, d: &mut EditTable, from: Option<String>) {
	let id = d.id;
	ui.add_class(d.handle.layer, "sqq-et-layer");
	ui.add_class(d.handle.card, "sqq-et");
	let root = ui.mount_component::<PhoneEditTable>(d.handle.card, PhoneEtProps::default());
	ui.on_action(root, move |doc, act: &PhoneEtAct| {
		let act = act.clone();
		crate::view::defer(doc, move |app| handle_action(app, id, act));
		true
	});
	phone_query::push_in(ui, root);
	let pill = block_pill::mount(ui, d.handle.card);
	d.ph.root = Some(root);
	d.ph.pill = Some(pill);
	d.ph.from = from;
}

/// The Back levels above where the pages are, the database first.
pub fn levels(db: String, d: &EditTable) -> Vec<String> {
	let mut out = vec![db];
	if let Some(t) = &d.ph.from {
		out.push(t.clone());
	}
	if let Some(i) = d.ph.col {
		out.push(page_title(d));
		if d.ph.fk {
			out.push(
				d.model
					.table
					.fields
					.get(i)
					.map_or_default(|f| f.name.clone()),
			);
		}
	}
	out
}

/// The table page's Back label: "Modify albums" or
/// `tr!("sqlite.dialogs_edit_table_phone.create_table`").
fn page_title(d: &EditTable) -> String {
	if d.model.new {
		tr!("sqlite.dialogs_edit_table_phone.create_table").into_owned()
	} else {
		tr!(
			"sqlite.dialogs_edit_table_phone.modify_value",
			value = stencil_i18n::Arg::display(&(d.model.table.name))
		)
	}
}

/// Up one page; false at the table page (Back cancels the dialog then).
pub fn pop(app: &mut Tern, id: u64) -> bool {
	let mut popped = false;
	super::super::with::<EditTable, _>(app, id, |ui, d| {
		if d.ph.fk {
			d.ph.fk = false;
			popped = true;
		} else if d.ph.col.is_some() {
			d.ph.col = None;
			popped = true;
		}
		if popped {
			render(ui, id, d);
		}
	});
	popped
}

/// Applies `f` to the pages' state and draws them again.
fn ph(app: &mut Tern, id: u64, f: impl FnOnce(&mut EditTable)) {
	super::super::with::<EditTable, _>(app, id, |ui, d| {
		f(d);
		render(ui, id, d);
	});
	app.render();
}

/// Draws the page that shows.
pub fn render(ui: &mut Document, id: u64, d: &EditTable) {
	let Some(root) = d.ph.root else {
		return;
	};
	let props = PhoneEtProps::from_dialog(d);
	ui.patch_component::<PhoneEditTable>(root, props);
	if let Some(pill) = d.ph.pill {
		let acts = if d.ph.col.is_some() {
			Vec::new()
		} else {
			let label = if d.model.new {
				tr!("sqlite.dialogs_edit_table_phone.create")
			} else {
				tr!("sqlite.dialogs_edit_table_phone.save")
			};
			vec![
				Act::new(tr!("sqlite.dialogs_edit_table_phone.sql"))
					.icon(tern_icons::Icon::Code)
					.key("sql")
					.on_click(move |doc| {
						crate::view::defer(doc, move |app| ph(app, id, |d| d.ph.sql = !d.ph.sql));
					}),
				Act::new(label)
					.primary()
					.key("save")
					.off(!d.model.valid())
					.on_click(move |doc| crate::view::defer(doc, move |app| ask_save(app, id))),
			]
		};
		block_pill::set(ui, pill, acts);
		ui.toggle_class(pill.root, "off", d.ph.col.is_some());
	}
}

#[derive(Clone, PartialEq, Eq)]
struct PhoneColItem {
	name:          String,
	ty:            String,
	line:          String,
	pk:            bool,
	ai:            bool,
	fk:            bool,
	nn:            bool,
	unique:        bool,
	default_shown: String,
	check_expr:    String,
	fk_target:     Option<(String, String, String)>,
}

#[derive(Clone, PartialEq, Eq)]
struct PhoneConstraintItem {
	kind:  usize,
	row:   usize,
	ci:    usize,
	label: String,
	sql:   String,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct PhoneEtProps {
	new:           bool,
	valid:         bool,
	table_name:    String,
	without_rowid: bool,
	strict:        bool,
	pk_conflict:   Option<Conflict>,
	sql_text:      String,
	notice:        Option<String>,
	seg:           Seg,
	col:           Option<usize>,
	fk:            bool,
	order:         bool,
	sql:           bool,
	swiped:        Option<usize>,
	undo_name:     Option<String>,
	fields:        Vec<PhoneColItem>,
	constraints:   [Vec<PhoneConstraintItem>; 3],
	tables:        Vec<(String, Vec<String>)>,
}

impl PhoneEtProps {
	fn from_dialog(d: &EditTable) -> Self {
		let m = &d.model;
		let fields = m
			.table
			.fields
			.iter()
			.enumerate()
			.map(|(i, f)| {
				let mut line = f.ty.clone();
				if let Some(fk) = m.table.foreign_key_for(&f.name) {
					let col = fk.target_columns.first().cloned().unwrap_or_default();
					line = format!("{line} → {}.{col}", fk.table);
				}
				if let Some(def) = f.default_value() {
					line = tr!(
						"sqlite.dialogs_edit_table_phone.line_default_def",
						line = stencil_i18n::Arg::display(&line),
						def = stencil_i18n::Arg::display(&def)
					);
				}
				let fk_rec = m.table.foreign_key_for(&f.name);
				let fk_target = fk_rec.map(|fk| {
					let col = fk.target_columns.first().cloned().unwrap_or_default();
					(fk.table.clone(), col, fk.clauses.clone())
				});
				PhoneColItem {
					name: f.name.clone(),
					ty: f.ty.clone(),
					line,
					pk: m.flag(i, Flag::PrimaryKey),
					ai: m.flag(i, Flag::AutoIncrement),
					fk: fk_rec.is_some(),
					nn: m.flag(i, Flag::NotNull),
					unique: m.flag(i, Flag::Unique),
					default_shown: f.default_value().map_or_default(super::default_shown),
					check_expr: f.check_expr().unwrap_or_default().to_owned(),
					fk_target,
				}
			})
			.collect();
		let mut constraints: [Vec<PhoneConstraintItem>; 3] = Default::default();
		for (kind, slot) in constraints.iter_mut().enumerate() {
			for (row, ci) in m.of_kind(kind).into_iter().enumerate() {
				let Some(c) = m.table.constraints.get(ci) else {
					continue;
				};
				let label = match c {
					Constraint::PrimaryKey(_) => {
						tr!("sqlite.dialogs_edit_table_phone.primary_key").into_owned()
					},
					Constraint::Unique(_) => tr!("sqlite.dialogs_edit_table_phone.unique").into_owned(),
					Constraint::ForeignKey(fk) => format!("→ {}", fk.table),
					Constraint::Check(_) => tr!("sqlite.dialogs_edit_table_phone.check").into_owned(),
				};
				slot.push(PhoneConstraintItem { kind, row, ci, label, sql: c.sql() });
			}
		}
		let tables = if d.ph.fk {
			super::editor_tables(d)
		} else {
			Vec::new()
		};
		Self {
			new: m.new,
			valid: m.valid(),
			table_name: m.table.name.clone(),
			without_rowid: m.table.without_rowid,
			strict: m.table.strict,
			pk_conflict: m.table.primary_key().and_then(|pk| pk.conflict),
			sql_text: m.sql(),
			notice: d.notice.clone(),
			seg: d.ph.seg,
			col: d.ph.col.filter(|&i| i < m.table.fields.len()),
			fk: d.ph.fk,
			order: d.ph.order,
			sql: d.ph.sql,
			swiped: d.ph.swiped,
			undo_name: d.ph.undo.as_ref().map(|(_, n)| n.clone()),
			fields,
			constraints,
			tables,
		}
	}
}

#[derive(Clone)]
enum PhoneEtAct {
	SetSeg(Seg),
	ToggleOrder,
	MoveField(usize, Move),
	RemoveField(usize),
	Undo,
	AddColumn,
	GripDown { row: usize, grip: NodeId, y: f32 },
	GripMove(f32),
	GripUp,
	RowMenu { row: usize, x: f32, y: f32 },
	RowDown { row: usize, x: f32, y: f32 },
	RowMove { row: usize, main: NodeId, x: f32, y: f32 },
	RowUp,
	RowClick(usize),
	OpenConstraint { kind: usize, ci: usize, anchor: NodeId },
	RemoveConstraint { kind: usize, row: usize },
	AddKey(bool),
	AddFk,
	AddCheck,
	SetTableName(String),
	SetWithoutRowid(bool),
	SetStrict(bool),
	SetConflict(Option<Conflict>),
	CommitColText(usize, Text, String),
	SetColFlag(usize, Flag, bool),
	OpenFkPage,
	SetColFk(usize, Option<(String, String, String)>),
}

struct PhoneEditState {
	props: PhoneEtProps,
	dirty: bool,
}

impl PhoneColItem {
	fn types(&self) -> impl Iterator<Item = &str> {
		let custom =
			!self.ty.is_empty() && !AFFINITIES.iter().any(|t| t.eq_ignore_ascii_case(&self.ty));
		AFFINITIES
			.into_iter()
			.chain(custom.then_some(self.ty.as_str()))
	}
}

struct PhoneEditTable;

impl RetainedComponent for PhoneEditTable {
	type Action = PhoneEtAct;
	type Props<'a> = PhoneEtProps;
	type State = PhoneEditState;

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Div);
		doc.add_class(root, "sqq-et-ph");
		doc.append(parent, root);
		(root, PhoneEditState { props, dirty: true })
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
		let push_col = p.col.is_some() && !p.fk;
		let push_fk = p.col.is_some() && p.fk;
		let n = p.fields.len();
		let order = p.order;
		let field = p.col.map(|i| (i, &p.fields[i]));
		let (cur_table, cur_col, clauses) = field
			.and_then(|(_, f)| f.fk_target.as_ref())
			.map(|(table, col, clauses)| (table.as_str(), col.as_str(), clauses.as_str()))
			.unwrap_or_default();
		ui!(patch doc, root =>
			<div class="sqq-et-ph">
				if let Some((i, f)) = field {
					if p.fk {
						<div class="sqq-et-page" class:sqq-push={push_fk}>
							<div class="sqq-head">
								<span class="sqq-hb-w lead"/>
								<div class="sqq-ht-w">
									<div class="sqq-ht" role="heading" aria-level="2">{tr!("sqlite.dialogs_edit_table_phone.foreign_key")}</div>
									<div class="sqq-hs">{f.name.clone()}</div>
								</div>
								<span class="sqq-hb-w"/>
							</div>
							<div class="sqq-et-body">
								<h3 class="sqq-gt">{tr!("sqlite.dialogs_edit_table_phone.table")}</h3>
								<div class="sqq-chips" role="radiogroup" aria-label={tr!("sqlite.dialogs_edit_table_phone.table")}>
									for (t, _) in &p.tables, key = t.clone() {
										<button class="sqq-tchip tp-press" class:on={t == cur_table} type="button" role="radio"
											aria-checked={if t == cur_table { "true" } else { "false" }}
											on:click={PhoneEtAct::SetColFk(i, Some((t.clone(), String::new(), clauses.to_owned())))}>{t}</button>
									}
								</div>
								if let Some((_, cols)) = p.tables.iter().find(|(t, _)| t == cur_table) {
									<h3 class="sqq-gt">{tr!("sqlite.dialogs_edit_table_phone.column")}</h3>
									<div class="sqq-chips" role="radiogroup" aria-label={tr!("sqlite.dialogs_edit_table_phone.column")}>
										for c in cols, key = c.clone() {
											<button class="sqq-tchip tp-press" class:on={c == cur_col} type="button" role="radio"
												aria-checked={if c == cur_col { "true" } else { "false" }}
												on:click={PhoneEtAct::SetColFk(i, Some((cur_table.to_owned(), c.clone(), clauses.to_owned())))}>{c}</button>
										}
									</div>
									for (what, other, now, keep) in [("DELETE", "UPDATE"), ("UPDATE", "DELETE")]
										.map(|(what, other)| (what, other, action(clauses, what), action(clauses, other))), key = what {
										<div style="display:contents">
											<h3 class="sqq-gt">{tr!("sqlite.dialogs_edit_table_phone.on_value", value = what.to_lowercase())}</h3>
											<div class="sqq-chips" role="radiogroup">
												for (a, table, column) in ACTIONS.into_iter().map(|a| (a, cur_table.to_owned(), cur_col.to_owned())), key = a {
													<button class="sqq-tchip tp-press" class:on={a == now} type="button" role="radio"
														aria-checked={if a == now { "true" } else { "false" }}
														on:click={move |doc, _| {
															let mut parts = Vec::new();
															for (w, v) in [(what, a), (other, keep)] {
																if v != "NO ACTION" {
																	parts.push(tr!("sqlite.dialogs_edit_table_phone.on_w_v", w = w, v = v));
																}
															}
															doc.emit(root, PhoneEtAct::SetColFk(i, Some((table.clone(), column.clone(), parts.join(" ")))));
														}}>{a}</button>
												}
											</div>
										</div>
									}
									<p class="sqq-help" role="status">{meaning(&p.table_name, cur_table, clauses)}</p>
									<div class="sqq-g">
										<button class="sqq-row bad tp-press" type="button"
											on:click={move |doc, _| doc.emit(root, PhoneEtAct::SetColFk(i, None))}>
											<span class="sqq-row-l">{tr!("sqlite.dialogs_edit_table_phone.remove_foreign_key")}</span>
										</button>
									</div>
								}
							</div>
						</div>
					} else {
						<div class="sqq-et-page" class:sqq-push={push_col}>
							<div class="sqq-head">
								<span class="sqq-hb-w lead"/>
								<div class="sqq-ht-w">
									<div class="sqq-ht" role="heading" aria-level="2">{f.name.clone()}</div>
									<div class="sqq-hs">{tr!(
										"sqlite.dialogs_edit_table_phone.column_value_of_n",
										value = stencil_i18n::Arg::display(&(i + 1)),
										n = stencil_i18n::Arg::display(&n)
									)}</div>
								</div>
								<span class="sqq-hb-w"/>
							</div>
							<div class="sqq-et-body">
								<h3 class="sqq-gt">{tr!("sqlite.dialogs_edit_table_phone.name")}</h3>
								<PhoneTextInput props={PhoneInputProps {
									value: f.name.clone(),
									aria_label: tr!("sqlite.dialogs_edit_table_phone.column_name").into_owned(),
									data_key: String::from("column-name"),
									..PhoneInputProps::default()
								}} on:action={move |doc, _, act: &PhoneInputAct| {
									let PhoneInputAct::Blur(v) = act;
									doc.emit(root, PhoneEtAct::CommitColText(i, Text::Name, v.trim().to_owned()));
									true
								}}/>
								<h3 class="sqq-gt">{tr!("sqlite.dialogs_edit_table_phone.type")}</h3>
								<div class="sqq-chips" role="radiogroup" aria-label={tr!("sqlite.dialogs_edit_table_phone.type")}>
									for (t, on) in f.types().map(|t| (t, t.eq_ignore_ascii_case(&f.ty))), key = t.to_owned() {
										<button class="sqq-tchip tp-press" class:on={on} type="button" role="radio"
											aria-checked={if on { "true" } else { "false" }} data-key={format!("type-{}", t.to_lowercase())}
											on:click={PhoneEtAct::CommitColText(i, Text::Type, t.to_owned())}>{t}</button>
									}
								</div>
								<h3 class="sqq-gt">{tr!("sqlite.dialogs_edit_table_phone.constraints")}</h3>
								<div class="sqq-g" role="group" aria-label={tr!("sqlite.dialogs_edit_table_phone.constraints")}>
									<button class="sqq-row tp-press" type="button" role="switch"
										aria-checked={if f.nn { "true" } else { "false" }} data-key="sw-not-null"
										on:click={PhoneEtAct::SetColFlag(i, Flag::NotNull, !f.nn)}>
										<span class="sqq-col-l">
											<span class="sqq-row-l">{tr!("sqlite.dialogs_edit_table_phone.not_null")}</span>
											<span class="sqq-row-s">{tr!("sqlite.dialogs_edit_table_phone.every_row_needs_a_value")}</span>
										</span>
										<span class="sqq-sw" class:on={f.nn} aria-hidden="true"><i/></span>
									</button>
									<button class="sqq-row tp-press" type="button" role="switch"
										aria-checked={if f.pk { "true" } else { "false" }} data-key="sw-primary-key"
										on:click={PhoneEtAct::SetColFlag(i, Flag::PrimaryKey, !f.pk)}>
										<span class="sqq-col-l">
											<span class="sqq-row-l">{tr!("sqlite.dialogs_edit_table_phone.primary_key")}</span>
											<span class="sqq-row-s">{tr!("sqlite.dialogs_edit_table_phone.identifies_each_row")}</span>
										</span>
										<span class="sqq-sw" class:on={f.pk} aria-hidden="true"><i/></span>
									</button>
									<button class="sqq-row tp-press" type="button" role="switch"
										aria-checked={if f.unique { "true" } else { "false" }} data-key="sw-unique"
										on:click={PhoneEtAct::SetColFlag(i, Flag::Unique, !f.unique)}>
										<span class="sqq-col-l">
											<span class="sqq-row-l">{tr!("sqlite.dialogs_edit_table_phone.unique")}</span>
											<span class="sqq-row-s">{tr!("sqlite.dialogs_edit_table_phone.no_two_rows_share_a_value")}</span>
										</span>
										<span class="sqq-sw" class:on={f.unique} aria-hidden="true"><i/></span>
									</button>
									if f.pk {
										<button class="sqq-row tp-press" type="button" role="switch"
											aria-checked={if f.ai { "true" } else { "false" }} data-key="sw-autoincrement"
											on:click={PhoneEtAct::SetColFlag(i, Flag::AutoIncrement, !f.ai)}>
											<span class="sqq-col-l">
												<span class="sqq-row-l">{tr!("sqlite.dialogs_edit_table_phone.autoincrement")}</span>
												<span class="sqq-row-s">{tr!("sqlite.dialogs_edit_table_phone.new_rows_count_up_ids_never_reused")}</span>
											</span>
											<span class="sqq-sw" class:on={f.ai} aria-hidden="true"><i/></span>
										</button>
									}
								</div>
								<div class="sqq-g" role="group" aria-label={tr!("sqlite.dialogs_edit_table_phone.values")}>
									<label class="sqq-row sqq-trow">
										<span class="sqq-row-l">{tr!("sqlite.dialogs_edit_table.default")}</span>
										<PhoneTextInput props={PhoneInputProps {
											value: f.default_shown.clone(),
											placeholder: tr!("sqlite.dialogs_edit_table_phone.none").into_owned(),
											aria_label: tr!("sqlite.dialogs_edit_table.default").into_owned(),
											tin: true,
											..PhoneInputProps::default()
										}} on:action={move |doc, _, act: &PhoneInputAct| {
											let PhoneInputAct::Blur(v) = act;
											doc.emit(root, PhoneEtAct::CommitColText(i, Text::Default, v.clone()));
											true
										}}/>
									</label>
									<label class="sqq-row sqq-trow">
										<span class="sqq-row-l">{tr!("sqlite.dialogs_edit_table_phone.check")}</span>
										<PhoneTextInput props={PhoneInputProps {
											value: f.check_expr.clone(),
											placeholder: tr!("sqlite.dialogs_edit_table_phone.none").into_owned(),
											aria_label: tr!("sqlite.dialogs_edit_table_phone.check").into_owned(),
											tin: true,
											..PhoneInputProps::default()
										}} on:action={move |doc, _, act: &PhoneInputAct| {
											let PhoneInputAct::Blur(v) = act;
											doc.emit(root, PhoneEtAct::CommitColText(i, Text::Check, v.clone()));
											true
										}}/>
									</label>
								</div>
								<h3 class="sqq-gt">{tr!("sqlite.dialogs_edit_table_phone.foreign_key")}</h3>
								<div class="sqq-g" role="group" aria-label={tr!("sqlite.dialogs_edit_table_phone.foreign_key")}>
									<button class="sqq-row tp-press" type="button" data-key="fk"
										on:click={move |doc, _| doc.emit(root, PhoneEtAct::OpenFkPage)}>
										<span class="sqq-col-l">
											<span class="sqq-row-l">{if f.fk_target.is_some() {
												format!("{cur_table}.{cur_col}")
											} else {
												tr!("sqlite.dialogs_edit_table_phone.none_2").into_owned()
											}}</span>
											<span class="sqq-row-s mono">{if f.fk_target.is_some() {
												std::borrow::Cow::Borrowed(clauses)
											} else {
												tr!("sqlite.dialogs_edit_table_phone.points_at_another_table_s_row")
											}}</span>
										</span>
										<span class="sqq-chev" aria-hidden="true"><i:chev-r/></span>
									</button>
								</div>
								if let Some((t, _, cl)) = &f.fk_target {
									<p class="sqq-help">{meaning(&p.table_name, t, cl)}</p>
								}
								<div class="sqq-g" role="group" aria-label={tr!("sqlite.dialogs_edit_table_phone.remove")}>
									<button class="sqq-row bad tp-press" type="button" data-key="remove-column"
										on:click={move |doc, _| doc.emit(root, PhoneEtAct::RemoveField(i))}>
										<span class="sqq-row-l">{tr!("sqlite.dialogs_edit_table_phone.remove_column")}</span>
									</button>
								</div>
							</div>
						</div>
					}
				} else {
					<div class="sqq-head">
						<span class="sqq-hb-w lead"/>
						<div class="sqq-ht-w">
							<div class="sqq-ht" role="heading" aria-level="2">{if p.table_name.is_empty() {
								tr!("sqlite.dialogs_edit_table_phone.new_table")
							} else {
								std::borrow::Cow::Borrowed(p.table_name.as_str())
							}}</div>
							<div class="sqq-hs">{if p.new {
								tr!("sqlite.dialogs_edit_table_phone.create_table")
							} else {
								tr!("sqlite.dialogs_edit_table_phone.modify_table")
							}}</div>
						</div>
						<span class="sqq-hb-w"/>
					</div>
					<div class="sqq-seg" role="tablist" aria-label={tr!("sqlite.dialogs_edit_table_phone.table")}>
						for (s, label) in [
							(Seg::Columns, tr!("sqlite.dialogs_edit_table_phone.columns")),
							(Seg::Keys, tr!("sqlite.dialogs_edit_table_phone.keys")),
							(Seg::Options, tr!("sqlite.dialogs_edit_table_phone.options")),
						], key = s {
							<button class="sqq-seg-b tp-press" class:on={p.seg == s} type="button" role="tab"
								aria-selected={if p.seg == s { "true" } else { "false" }} data-key={format!("seg-{}", label.to_lowercase())}
								on:click={move |doc, _| doc.emit(root, PhoneEtAct::SetSeg(s))}>{label}</button>
						}
					</div>
					<div class="sqq-et-body">
						match p.seg {
							Seg::Columns => {
								<div class="sqq-et-bar">
									<span class="sqq-et-count">{tr!("sqlite.dialogs_edit_table_phone.n_column_value", n = stencil_i18n::Arg::display(&n), value = stencil_i18n::Arg::display(&(if n == 1 { "" } else { "s" })))}</span>
									<button class="sqq-link tp-press" type="button" data-key="edit-order"
										on:click={move |doc, _| doc.emit(root, PhoneEtAct::ToggleOrder)}>
										{if p.order { tr!("sqlite.dialogs_edit_table_phone.done") } else { tr!("sqlite.dialogs_edit_table_phone.edit_order") }}
									</button>
								</div>
								<div class="sqq-g" role="list" aria-label={tr!("sqlite.dialogs_edit_table_phone.columns")}>
									for (i, f) in p.fields.iter().enumerate(), key = (i, f.name.clone()) {
										<div class="sqq-col" class:swiped={p.swiped == Some(i)} role="listitem" data-key={format!("col-{}", f.name)}>
											<div class="sqq-col-main tp-press" role="button" tabindex="0"
												aria-label={format!("{} {}", f.name, f.ty)}
												on:pointerdown={move |doc, ev| {
													if ev.button == PointerButton::Secondary {
														ev.prevent();
														ev.stop();
														doc.emit(root, PhoneEtAct::RowMenu { row: i, x: ev.x, y: ev.y });
													} else {
														doc.emit(root, PhoneEtAct::RowDown { row: i, x: ev.x, y: ev.y });
													}
												}}
												on:pointermove={move |doc, ev| {
													doc.emit(root, PhoneEtAct::RowMove { row: i, main: ev.current, x: ev.x, y: ev.y });
												}}
												on:pointerup={move |doc, _| doc.emit(root, PhoneEtAct::RowUp)}
												on:click={move |doc, _| doc.emit(root, PhoneEtAct::RowClick(i))}>
												<span class="sqq-grip" aria-hidden="true" hidden={(!order).then_some("")}
													on:pointerdown={move |doc, ev| {
														if order && ev.button == PointerButton::Primary {
															ev.stop();
															ev.prevent();
															doc.emit(root, PhoneEtAct::GripDown { row: i, grip: ev.current, y: ev.y });
														}
													}}
													on:pointermove={move |doc, ev| {
														if order {
															ev.prevent();
															doc.emit(root, PhoneEtAct::GripMove(ev.y));
														}
													}}
													on:pointerup={move |doc, _| {
														if order {
															doc.emit(root, PhoneEtAct::GripUp);
														}
													}}><i:grip/></span>
												<span class="sqq-col-l">
													<span class="sqq-col-n">{f.name.clone()}</span>
													<span class="sqq-col-t">{f.line.clone()}</span>
												</span>
												<span class="sqq-flags">
													if f.pk { <span class="sqq-flag warn">"PK"</span> }
													if f.ai { <span class="sqq-flag warn">"AI"</span> }
													if f.fk { <span class="sqq-flag acc">"FK"</span> }
													if f.nn { <span class="sqq-flag dim">"NN"</span> }
													if f.unique { <span class="sqq-flag dim">"U"</span> }
												</span>
												<span class="sqq-col-tr">
													if p.order {
														<button class="sqq-hb tp-press tp-btn" type="button"
															aria-label={format!("{} {}", tr!("sqlite.dialogs_edit_table_phone.move_up"), f.name)}
															on:click={move |doc, ev| {
																ev.stop();
																doc.emit(root, PhoneEtAct::MoveField(i, Move::Up));
															}}><i:chev-up/></button>
														<button class="sqq-hb tp-press tp-btn" type="button"
															aria-label={format!("{} {}", tr!("sqlite.dialogs_edit_table_phone.move_down"), f.name)}
															on:click={move |doc, ev| {
																ev.stop();
																doc.emit(root, PhoneEtAct::MoveField(i, Move::Down));
															}}><i:chev/></button>
													} else {
														<span class="sqq-chev" aria-hidden="true"><i:chev-r/></span>
													}
												</span>
											</div>
											<button class="sqq-col-rm" type="button" data-key="remove"
												on:click={move |doc, _| doc.emit(root, PhoneEtAct::RemoveField(i))}><i:trash/>{tr!("sqlite.dialogs_edit_table_phone.remove")}</button>
										</div>
									}
									<button class="sqq-add tp-press" type="button" data-key="add-column"
										on:click={move |doc, _| doc.emit(root, PhoneEtAct::AddColumn)}><i:plus/>{tr!("sqlite.dialogs_edit_table_phone.add_column")}</button>
								</div>
								if let Some(name) = &p.undo_name {
									<div class="sqq-undo" role="status">
										<span>{tr!("sqlite.dialogs_edit_table_phone.removed_name", name = stencil_i18n::Arg::display(name))}</span>
										<button class="sqq-link tp-press" type="button" data-key="undo"
											on:click={move |doc, _| doc.emit(root, PhoneEtAct::Undo)}>{tr!("sqlite.dialogs_edit_table_phone.undo")}</button>
									</div>
								}
							},
							Seg::Keys => {
								for (kind, title) in [
									tr!("sqlite.dialogs_edit_table_phone.keys"),
									tr!("sqlite.dialogs_edit_table_phone.foreign_keys"),
									tr!("sqlite.dialogs_edit_table_phone.checks"),
								].into_iter().enumerate(), key = kind {
									<div style="display:contents">
									<h3 class="sqq-gt">{&*title}</h3>
									<div class="sqq-g" role="list" aria-label={&*title}>
										for (c, row, ci) in p.constraints[kind].iter().map(|c| (c, c.row, c.ci)), key = row {
											<div class="sqq-key" role="listitem">
												<button class="sqq-key-main tp-press" type="button"
													on:click={move |doc, ev| doc.emit(root, PhoneEtAct::OpenConstraint { kind, ci, anchor: ev.current })}>
													<span class="sqq-col-l">
														<span class="sqq-col-n">{c.label.clone()}</span>
														<span class="sqq-col-t">{c.sql.clone()}</span>
													</span>
												</button>
												<button class="sqq-hb tp-press tp-btn" type="button"
													aria-label={tr!("sqlite.dialogs_edit_table_phone.remove_title", title = stencil_i18n::Arg::display(&title))}
													on:click={move |doc, _| doc.emit(root, PhoneEtAct::RemoveConstraint { kind, row })}><i:minus/></button>
											</div>
										}
										if kind == 0 {
											<button class="sqq-add tp-press" type="button"
												on:click={move |doc, _| doc.emit(root, PhoneEtAct::AddKey(true))}><i:plus/>{tr!("sqlite.dialogs_edit_table_phone.primary_key")}</button>
											<button class="sqq-add tp-press" type="button"
												on:click={move |doc, _| doc.emit(root, PhoneEtAct::AddKey(false))}><i:plus/>{tr!("sqlite.dialogs_edit_table_phone.unique_key")}</button>
										} else if kind == 1 {
											<button class="sqq-add tp-press" type="button"
												on:click={move |doc, _| doc.emit(root, PhoneEtAct::AddFk)}><i:plus/>{tr!("sqlite.dialogs_edit_table_phone.foreign_key")}</button>
										} else {
											<button class="sqq-add tp-press" type="button"
												on:click={move |doc, _| doc.emit(root, PhoneEtAct::AddCheck)}><i:plus/>{tr!("sqlite.dialogs_edit_table_phone.check")}</button>
										}
									</div>
									</div>
								}
							},
							Seg::Options => {
								<h3 class="sqq-gt">{tr!("sqlite.dialogs_edit_table_phone.name")}</h3>
								<PhoneTextInput props={PhoneInputProps {
									value: p.table_name.clone(),
									placeholder: tr!("sqlite.dialogs_edit_table_phone.table_name_2").into_owned(),
									aria_label: tr!("sqlite.dialogs_edit_table_phone.table_name").into_owned(),
									data_key: String::from("table-name"),
									tin: false,
								}} on:action={move |doc, _, act: &PhoneInputAct| {
									let PhoneInputAct::Blur(v) = act;
									doc.emit(root, PhoneEtAct::SetTableName(v.trim().to_owned()));
									true
								}}/>
								<h3 class="sqq-gt">{tr!("sqlite.dialogs_edit_table_phone.options")}</h3>
								<div class="sqq-g" role="group" aria-label={tr!("sqlite.dialogs_edit_table_phone.options")}>
									<button class="sqq-row tp-press" type="button" role="switch"
										aria-checked={if p.without_rowid { "true" } else { "false" }} data-key="sw-without-rowid"
										on:click={PhoneEtAct::SetWithoutRowid(!p.without_rowid)}>
										<span class="sqq-col-l">
											<span class="sqq-row-l">{tr!("sqlite.dialogs_edit_table_phone.without_rowid")}</span>
											<span class="sqq-row-s">{tr!("sqlite.dialogs_edit_table_phone.the_primary_key_is_the_storage_key")}</span>
										</span>
										<span class="sqq-sw" class:on={p.without_rowid} aria-hidden="true"><i/></span>
									</button>
									<button class="sqq-row tp-press" type="button" role="switch"
										aria-checked={if p.strict { "true" } else { "false" }} data-key="sw-strict"
										on:click={PhoneEtAct::SetStrict(!p.strict)}>
										<span class="sqq-col-l">
											<span class="sqq-row-l">{tr!("sqlite.dialogs_edit_table_phone.strict")}</span>
											<span class="sqq-row-s">{tr!("sqlite.dialogs_edit_table_phone.values_must_match_the_column_types")}</span>
										</span>
										<span class="sqq-sw" class:on={p.strict} aria-hidden="true"><i/></span>
									</button>
								</div>
								<h3 class="sqq-gt">{tr!("sqlite.dialogs_edit_table_phone.on_conflict")}</h3>
								<div class="sqq-chips" role="radiogroup" aria-label={tr!("sqlite.dialogs_edit_table_phone.on_conflict")}>
									for c in std::iter::once(None).chain(Conflict::ALL.iter().copied().map(Some)), key = c.map_or("def", Conflict::as_str) {
										<button class="sqq-tchip tp-press" class:on={c == p.pk_conflict} type="button" role="radio"
											aria-checked={if c == p.pk_conflict { "true" } else { "false" }}
											on:click={PhoneEtAct::SetConflict(c)}>{c.map_or_else(|| tr!("sqlite.dialogs_edit_table.default"), |choice| std::borrow::Cow::Borrowed(choice.as_str()))}</button>
									}
								</div>
								<p class="sqq-help">{tr!("sqlite.dialogs_edit_table_phone.the_primary_key_s_on_conflict_what")}</p>
							},
						}
						if p.sql {
							<pre class="sqq-et-sql" aria-label={tr!("sqlite.dialogs_edit_table_phone.create_statement")}>{p.sql_text.clone()}</pre>
						}
					</div>
				}
				if let Some(n) = &p.notice {
					<div class="sqq-et-note" role="alert">{n.clone()}</div>
				}
			</div>
		);
	}
}

#[derive(Clone, Default, PartialEq, Eq)]
struct PhoneInputProps {
	value:       String,
	placeholder: String,
	aria_label:  String,
	data_key:    String,
	tin:         bool,
}

#[derive(Clone)]
enum PhoneInputAct {
	Blur(String),
}

struct PhoneInputState {
	props: PhoneInputProps,
	dirty: bool,
}

struct PhoneTextInput;

impl RetainedComponent for PhoneTextInput {
	type Action = PhoneInputAct;
	type Props<'a> = PhoneInputProps;
	type State = PhoneInputState;

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let input = doc.create(Tag::Input);
		doc.add_class(input, if props.tin { "sqq-tin" } else { "sqq-field" });
		doc.set_attr(input, "type", "text");
		doc.set_attr(input, "autocapitalize", "off");
		if !props.placeholder.is_empty() {
			doc.set_attr(input, "placeholder", props.placeholder.clone());
		}
		if !props.aria_label.is_empty() {
			doc.set_attr(input, "aria-label", props.aria_label.clone());
		}
		if !props.data_key.is_empty() {
			doc.set_attr(input, "data-key", props.data_key.clone());
		}
		doc.set_input_value(input, &props.value);
		doc.append(parent, input);
		doc.bind_event::<Self, _>(input, EventKind::Blur, move |doc, _| {
			let v = doc.input_value(input).to_owned();
			doc.emit(input, PhoneInputAct::Blur(v));
		});
		(input, PhoneInputState { props, dirty: false })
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
		doc.toggle_class(root, "sqq-tin", p.tin);
		doc.toggle_class(root, "sqq-field", !p.tin);
		if p.placeholder.is_empty() {
			doc.remove_attr(root, "placeholder");
		} else {
			doc.set_attr(root, "placeholder", p.placeholder.clone());
		}
		if p.aria_label.is_empty() {
			doc.remove_attr(root, "aria-label");
		} else {
			doc.set_attr(root, "aria-label", p.aria_label.clone());
		}
		if p.data_key.is_empty() {
			doc.remove_attr(root, "data-key");
		} else {
			doc.set_attr(root, "data-key", p.data_key.clone());
		}
		if doc.focused() != Some(root) && doc.input_value(root) != p.value {
			doc.set_input_value(root, &p.value);
		}
	}
}

/// Handles actions emitted by [`PhoneEditTable`].
fn handle_action(app: &mut Tern, id: u64, act: PhoneEtAct) {
	match act {
		PhoneEtAct::SetSeg(s) => {
			touch::haptic(app, Haptic::Selection);
			ph(app, id, |d| {
				d.ph.seg = s;
				d.tab = if s == Seg::Keys {
					Tab::Constraints
				} else {
					Tab::Fields
				};
			});
		},
		PhoneEtAct::ToggleOrder => ph(app, id, |d| d.ph.order = !d.ph.order),
		PhoneEtAct::MoveField(i, to) => move_field(app, id, i, to),
		PhoneEtAct::RemoveField(i) => remove(app, id, i),
		PhoneEtAct::Undo => undo(app, id),
		PhoneEtAct::AddColumn => add_column(app, id),
		PhoneEtAct::GripDown { row, grip, y } => grip_down(app, id, row, grip, y),
		PhoneEtAct::GripMove(y) => grip_move(app, id, y),
		PhoneEtAct::GripUp => grip_up(app, id),
		PhoneEtAct::RowMenu { row, x, y } => {
			touch::haptic(app, Haptic::Medium);
			column_menu(app, id, row, x, y);
		},
		PhoneEtAct::RowDown { row, x, y } => {
			super::super::with::<EditTable, _>(app, id, |_, d| d.ph.swipe = Some((row, x, y)));
		},
		PhoneEtAct::RowMove { row, main, x, y } => row_move(app, id, row, main, x, y),
		PhoneEtAct::RowUp => row_up(app, id),
		PhoneEtAct::RowClick(i) => {
			let Some((swiped, order)) =
				super::super::get::<EditTable>(app, id).map(|d| (d.ph.swiped, d.ph.order))
			else {
				return;
			};
			if swiped.is_some() {
				ph(app, id, |d| d.ph.swiped = None);
			} else if !order {
				ph(app, id, |d| {
					d.ph.col = Some(i);
					d.selected = Some(i);
				});
			}
		},
		PhoneEtAct::OpenConstraint { kind, ci, anchor } => match kind {
			0 => super::open_columns(app, id, super::Target::Columns(ci), anchor),
			1 => super::open_fk_target(app, id, ci, anchor),
			_ => {},
		},
		PhoneEtAct::RemoveConstraint { kind, row } => {
			super::super::with::<EditTable, _>(app, id, |_, d| d.chosen[kind] = Some(row));
			super::remove_chosen(app, id, kind);
		},
		PhoneEtAct::AddKey(pk) => super::add_key(app, id, pk),
		PhoneEtAct::AddFk => super::add_fk(app, id),
		PhoneEtAct::AddCheck => super::add_check(app, id),
		PhoneEtAct::SetTableName(v) => {
			super::set_table_name(app, id, &v);
			app.render();
		},
		PhoneEtAct::SetWithoutRowid(on) => {
			touch::haptic(app, Haptic::Selection);
			super::update(app, id, move |d| d.model.set_without_rowid(on));
		},
		PhoneEtAct::SetStrict(on) => {
			touch::haptic(app, Haptic::Selection);
			super::update(app, id, move |d| {
				d.model.set_strict(on);
				Ok(())
			});
		},
		PhoneEtAct::SetConflict(c) => {
			touch::haptic(app, Haptic::Selection);
			super::update(app, id, move |d| d.model.set_conflict(c));
		},
		PhoneEtAct::CommitColText(i, what, v) => commit(app, id, i, what, &v),
		PhoneEtAct::SetColFlag(i, flag, on) => {
			touch::haptic(app, Haptic::Selection);
			super::set_flag(app, id, i, flag, on);
		},
		PhoneEtAct::OpenFkPage => ph(app, id, |d| d.ph.fk = true),
		PhoneEtAct::SetColFk(i, target) => {
			touch::haptic(app, Haptic::Selection);
			super::update(app, id, move |d| {
				d.model.set_field_fk(i, target);
				Ok(())
			});
		},
	}
}

/// The ≡ handle let go: the column lands where it was dragged.
fn grip_up(app: &mut Tern, id: u64) {
	let drag = super::super::with::<EditTable, _>(app, id, |_, d| d.ph.drag.take()).flatten();
	let Some(drag) = drag else {
		return;
	};
	app.ui.release_pointer_capture();
	for &row in &drag.rows {
		app.ui.style(row).clear(P::Transform);
		app.ui.remove_class(row, "lifted");
	}
	if let Some(list) = drag.rows.first().and_then(|&r| app.ui.parent(r)) {
		app.ui.remove_class(list, "reordering");
	}
	let (from, at) = (drag.from, drag.at);
	if from == at {
		return;
	}
	touch::haptic(app, Haptic::Light);
	super::update(app, id, move |d| {
		let mut k = from;
		while k != at {
			k = d
				.model
				.move_field(k, if at > k { Move::Down } else { Move::Up });
		}
		d.selected = Some(at);
		d.ph.undo = None;
		Ok(())
	});
}

/// The finger moves on a column row: left past [`SWIPE`] it shows Remove.
fn row_move(app: &mut Tern, id: u64, i: usize, main: NodeId, x: f32, y: f32) {
	let Some((row, x0, y0)) = super::super::get::<EditTable>(app, id).and_then(|d| d.ph.swipe)
	else {
		return;
	};
	if row != i {
		return;
	}
	let (dx, dy) = (x - x0, y - y0);
	if dx.abs() > 10.0 && dx.abs() > dy.abs() * 1.5 {
		app.ui.set_pointer_capture(main);
	}
	if dx < -SWIPE && dx.abs() > dy.abs() * 1.5 {
		ph(app, id, |d| {
			d.ph.swipe = None;
			d.ph.swiped = Some(i);
		});
		touch::haptic(app, Haptic::Light);
	}
}

/// The ≡ handle of column `i` pressed (Edit order): the row lifts.
fn grip_down(app: &mut Tern, id: u64, i: usize, grip: NodeId, y0: f32) {
	let ui = &mut app.ui;
	let Some(list) = ui.ancestors(grip).find(|&n| ui.has_class(n, "sqq-g")) else {
		return;
	};
	let rows: Vec<NodeId> = ui
		.children(list)
		.iter()
		.copied()
		.filter(|&n| ui.has_class(n, "sqq-col"))
		.collect();
	let Some(&row) = rows.get(i) else {
		return;
	};
	let room = match rows.get(1) {
		Some(&next) => ui.rect(next).raw().y - ui.rect(rows[0]).raw().y,
		None => ui.rect(row).raw().h,
	};
	ui.set_pointer_capture(grip);
	ui.add_class(list, "reordering");
	ui.add_class(row, "lifted");
	super::super::with::<EditTable, _>(app, id, |_, d| {
		d.ph.swipe = None;
		d.ph.drag = Some(ColDrag { from: i, at: i, y0, rows, room });
	});
	touch::haptic(app, Haptic::Medium);
}

/// The held column follows the finger; the rows between its slot and the
/// one under the finger slide out of its way (a selection tick each time
/// that slot changes).
fn grip_move(app: &mut Tern, id: u64, y: f32) {
	let mut ticked = false;
	super::super::with::<EditTable, _>(app, id, |ui, d| {
		let Some(drag) = d.ph.drag.as_mut() else {
			return;
		};
		let me = drag.rows[drag.from];
		let zoom = ui.current_zoom(me).max(0.01);
		let dy = y - drag.y0;
		ui.style(me)
			.set(P::Transform, Transform::translate_y(dy / zoom));
		let last = drag.rows.len().saturating_sub(1) as f32;
		let at = (drag.from as f32 + (dy / drag.room.max(1.0)).round()).clamp(0.0, last) as usize;
		if at == drag.at {
			return;
		}
		drag.at = at;
		ticked = true;
		for (j, &row) in drag.rows.iter().enumerate() {
			if j == drag.from {
				continue;
			}
			let offset = if drag.from < j && j <= at {
				-drag.room
			} else if at <= j && j < drag.from {
				drag.room
			} else {
				0.0
			};
			ui.style(row)
				.set(P::Transform, Transform::translate_y(offset / zoom));
		}
	});
	if ticked {
		touch::haptic(app, Haptic::Selection);
	}
}
/// The finger lifts.
fn row_up(app: &mut Tern, id: u64) {
	app.ui.release_pointer_capture();
	super::super::with::<EditTable, _>(app, id, |_, d| d.ph.swipe = None);
}

/// A column's long-press menu: Edit, Move (up and down on one row, where
/// it can go), Remove.
fn column_menu(app: &mut Tern, id: u64, i: usize, x: f32, y: f32) {
	use crate::view::menus::{RowButton, icon_row};

	let n = super::super::get::<EditTable>(app, id).map_or(0, |d| d.model.table.fields.len());
	let mut items =
		vec![MenuItem::new(tr!("sqlite.phone_row.edit")).on_click(move |doc: &mut Document| {
			crate::view::defer(doc, move |app| {
				ph(app, id, |d| {
					d.ph.col = Some(i);
					d.selected = Some(i);
				});
			});
		})];
	let step = |icon: Icon, title: std::borrow::Cow<'static, str>, to: Move| RowButton {
		icon,
		title: title.into_owned(),
		on: false,
		run: std::rc::Rc::new(move |app: &mut Tern| move_field(app, id, i, to)),
	};
	let mut moves = Vec::new();
	if i > 0 {
		moves.push(step(Icon::ArrowUp, tr!("sqlite.dialogs_edit_table_phone.move_up"), Move::Up));
	}
	if i + 1 < n {
		moves.push(step(
			Icon::ArrowDown,
			tr!("sqlite.dialogs_edit_table_phone.move_down"),
			Move::Down,
		));
	}
	if !moves.is_empty() {
		items.push(icon_row(tr!("core.menus.move"), Icon::Grip, moves));
	}
	items.extend([
		MenuItem::separator(),
		MenuItem::new(tr!("sqlite.dialogs_edit_table_phone.remove"))
			.danger()
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| remove(app, id, i));
			}),
	]);
	crate::view::menus::open_at(app, x, y, items);
}

/// Moves column `i` (Edit order's arrows, the menu).
fn move_field(app: &mut Tern, id: u64, i: usize, to: Move) {
	touch::haptic(app, Haptic::Light);
	super::update(app, id, move |d| {
		d.selected = Some(d.model.move_field(i, to));
		d.ph.undo = None;
		Ok(())
	});
}

/// Removes column `i`, keeping the model before for Undo.
fn remove(app: &mut Tern, id: u64, i: usize) {
	touch::haptic(app, Haptic::Light);
	super::update(app, id, move |d| {
		let name = d
			.model
			.table
			.fields
			.get(i)
			.map_or_default(|f| f.name.clone());
		let before = Box::new(d.model.clone());
		d.model.remove_field(i);
		d.ph.undo = Some((before, name));
		d.ph.swiped = None;
		d.ph.col = None;
		d.selected = None;
		Ok(())
	});
}

/// Undo in the page: the removed column comes back.
fn undo(app: &mut Tern, id: u64) {
	touch::haptic(app, Haptic::Selection);
	super::update(app, id, |d| {
		if let Some((model, _)) = d.ph.undo.take() {
			d.model = *model;
		}
		Ok(())
	});
}

/// + Add column: a new column, its page pushed.
fn add_column(app: &mut Tern, id: u64) {
	super::update(app, id, |d| {
		let ty = d.default_type.clone();
		let i = d.model.add_field(&ty);
		d.selected = Some(i);
		d.ph.col = Some(i);
		d.ph.undo = None;
		Ok(())
	});
}

/// A text of column `i` committed: applied, or the rule's message shows.
fn commit(app: &mut Tern, id: u64, i: usize, what: Text, value: &str) {
	let value = value.to_owned();
	let same = super::super::get::<EditTable>(app, id)
		.and_then(|d| d.model.table.fields.get(i))
		.is_some_and(|f| match what {
			Text::Name => f.name == value,
			Text::Type => f.ty == value,
			Text::Default => f.default_value().map_or_default(super::default_shown) == value,
			Text::Check => f.check_expr().unwrap_or_default() == value,
			Text::Collation => f.collation().unwrap_or_default() == value,
		});
	if same {
		return;
	}
	super::update(app, id, move |d| d.model.set_text(i, what, &value).map(|_| ()));
}

/// The action foreign key `clauses` take `ON <what>` (`NO ACTION` without
/// one).
fn action(clauses: &str, what: &str) -> &'static str {
	let up = clauses.to_uppercase();
	let key =
		tr!("sqlite.dialogs_edit_table_phone.on_what", what = stencil_i18n::Arg::display(&(what)));
	up.find(&key)
		.map(|at| &up[at + key.len()..])
		.and_then(|rest| ACTIONS.iter().find(|a| rest.starts_with(**a)).copied())
		.unwrap_or("NO ACTION")
}

/// What a foreign key from `table` to `parent` does, in a line.
fn meaning(table: &str, parent: &str, clauses: &str) -> String {
	let rows = capitalized(table);
	match action(clauses, "DELETE") {
		"CASCADE" => tr!(
			"sqlite.dialogs_edit_table_phone.rows_rows_are_deleted_with_their_parent",
			rows = stencil_i18n::Arg::display(&(rows)),
			parent = stencil_i18n::Arg::display(&(parent))
		),
		"SET NULL" => {
			tr!(
				"sqlite.dialogs_edit_table_phone.deleting_a_parent_row_leaves_its_table",
				parent = stencil_i18n::Arg::display(&(parent)),
				table = stencil_i18n::Arg::display(&(table))
			)
		},
		"SET DEFAULT" => {
			tr!(
				"sqlite.dialogs_edit_table_phone.deleting_a_parent_row_sets_its_table",
				parent = stencil_i18n::Arg::display(&(parent)),
				table = stencil_i18n::Arg::display(&(table))
			)
		},
		"RESTRICT" => tr!(
			"sqlite.dialogs_edit_table_phone.a_parent_row_can_t_be_deleted",
			parent = stencil_i18n::Arg::display(&(parent)),
			table = stencil_i18n::Arg::display(&(table))
		),
		_ => tr!(
			"sqlite.dialogs_edit_table_phone.deleting_a_parent_row_that_table_rows",
			parent = stencil_i18n::Arg::display(&(parent)),
			table = stencil_i18n::Arg::display(&(table))
		),
	}
}

/// `s` with its first letter upper case.
fn capitalized(s: &str) -> String {
	let mut c = s.chars();
	c.next()
		.map_or_default(|f| f.to_uppercase().chain(c).collect())
}

/// Save / Create: an existing table first shows its rebuild with the rows
/// it copies, then saves.
fn ask_save(app: &mut Tern, id: u64) {
	let Some(d) = super::super::get::<EditTable>(app, id) else {
		return;
	};
	let Some(original) = d.original.clone() else {
		super::accept(app, id);
		return;
	};
	let sql = format!("SELECT * FROM {}", original.sql());
	let count_sql = Some(format!("SELECT count(*) FROM {}", original.sql()));
	let op =
		Op::Count { snapshot: None, model: u32::MAX, generation: 0, sql, count_sql, whole: None };
	super::super::query(app, id, op, move |app: &mut Tern, id: u64, reply| {
		let rows = match reply {
			Reply::Counted(Ok(n)) => Some(n),
			_ => None,
		};
		confirm_rebuild(app, id, &original.name, rows);
	});
}

/// The rebuild plan: what Save does to the table, then Save.
fn confirm_rebuild(app: &mut Tern, id: u64, table: &str, rows: Option<u64>) {
	let Some(d) = super::super::get::<EditTable>(app, id) else {
		return;
	};
	let copied = match rows {
		Some(1) => tr!("sqlite.dialogs_edit_table_phone.1_row_copied").into_owned(),
		Some(n) => {
			tr!("sqlite.dialogs_edit_table_phone.n_rows_copied", n = stencil_i18n::Arg::display(&n))
		},
		None => tr!("sqlite.dialogs_edit_table_phone.its_rows_copied").into_owned(),
	};
	let sql = d.model.sql();
	let title = tr!(
		"sqlite.dialogs_edit_table_phone.rebuilds_table_copied",
		table = stencil_i18n::Arg::display(&(table)),
		copied = stencil_i18n::Arg::display(&(copied))
	);
	phone_sheet::open(
		app,
		Spec::new(tr!("sqlite.dialogs_edit_table_phone.save_table"))
			.skins(crate::view::sqlite::PHONE_SKINS)
			.sub(title.clone())
			.dismiss(Dismiss::Cancel)
			.at(Detent::Medium)
			.class("sqq-plan"),
		move |app, parts| {
			let ui = &mut app.ui;
			let note = ui.create(Tag::P);
			ui.append(parts.page, note);
			ui!(patch ui, note =>
				<p class="sqq-note" role="status">{tr!("sqlite.dialogs_edit_table_phone.title_sqlite_recreates_the_table_with_the", title = stencil_i18n::Arg::display(&title))}</p>
			);
			let pre = ui.create(Tag::Pre);
			ui.append(parts.page, pre);
			ui!(patch ui, pre => <pre class="sqq-et-sql">{sql}</pre>);
			phone_sheet::primary(
				ui,
				parts.foot,
				&tr!("sqlite.dialogs_edit_table_phone.save"),
				move |doc| {
					crate::view::defer(doc, move |app| {
						phone_sheet::close(app);
						super::accept(app, id);
					});
				},
			);
		},
	);
}
