//! The SQLite phone sheets ([`crate::view::phone_sheet`]):
//!
//! - **Cell editor** (Large): the Edit Cell pane moved into the sheet under a
//!   type segment (Text · Number · JSON · Binary · Image, preselected by the
//!   value), NULL · Wrap · File… · **Apply** on the bar over the keyboard.
//!   Closing with an unapplied edit asks once, naming the column.
//! - **Filter**: column chips, the operator segment (the filter grammar as
//!   buttons), a typed value, a quiet "Also color matching rows" switch and the
//!   primary pill naming the count it will show ("Show 20 rows").
//! - **Columns**: a switch per column, and the pinned column's.
//! - **Go to row**: a row number (the index chip's tap).

use stencil_db::sqlite::{
	Class, Value,
	ops::{Op, Reply},
};
use stencil_i18n::tr;
use stencil_kit::{Segmented, SegmentedAction};
use stencil_ui::{Document, NodeId, ui};
use tern_icons::Icon;

use super::super::{
	browse::{self, columns, condformats, filters},
	cell::{self, CellRef, Mode, Toggle},
};
use crate::{
	session::{Pane, sqlite::Sheet},
	view::{
		Tern,
		phone_sheet::{self, Detent, Dismiss, Row, Spec},
		touch::{self, Haptic},
	},
};

/// The phone sheets a block has open.
#[derive(Default)]
pub struct Sheets {
	/// The cell editor's cell and its line, while it shows.
	pub cell: Option<(CellRef, String)>,
}

/// A draft owned by the sheet page, including its in-flight count.
struct Filter {
	/// The grid column.
	col:   usize,
	/// The operator.
	op:    FilterOp,
	/// Also color matching rows.
	color: bool,
	/// The value being edited.
	value: String,
	/// Bumped by every change: a stale count is dropped.
	seq:   u32,
}

// --------------------------------------------------------------- cell editor

/// The type segment's choices, as Edit Cell modes.
const TYPES: [(&str, &str); 5] = [
	("text", "sqlite.cell.text"),
	("number", "sqlite.phone_sheets.number"),
	("json", "sqlite.cell.json"),
	("binary", "sqlite.cell.binary"),
	("image", "sqlite.cell.image"),
];

/// The segment's choice for `mode` and the edited `value`.
const fn type_of(mode: Mode, value: &Value) -> &'static str {
	match mode {
		Mode::Json => "json",
		Mode::Binary => "binary",
		Mode::Image | Mode::Svg => "image",
		_ if matches!(value, Value::Integer(_) | Value::Real(_)) => "number",
		_ => "text",
	}
}

/// Opens the cell editor sheet on `cell`, titled by its column over `sub`.
pub fn open_cell(app: &mut Tern, id: u64, cell: CellRef, sub: String) {
	let name = cell.name.clone();
	let value = cell.value.clone();
	cell::follow(app, id, Some(cell.clone()));
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	else {
		return;
	};
	view.phone.sheets.cell = Some((cell, sub.clone()));
	let root = view.cell.root;
	let wrap = app.session.settings.sqlite.editor_word_wrap;
	let spec = Spec::new(name)
		.skins(super::super::PHONE_SKINS)
		.sub(sub)
		.dismiss(Dismiss::Done)
		.large_only()
		.class("sqp-cellsheet")
		.on_close(move |app| cell_closed(app, id));
	phone_sheet::open(app, spec, move |app, parts| {
		let ui = &mut app.ui;
		// Edit Cell's pane loads now that it shows.
		ui.add_class(root, "on");
		let mode = app
			.stage
			.registered::<crate::view::sqlite::SqliteView>(id)
			.map_or(Mode::Text, |v| v.cell.mode());
		let seg = Segmented::<()>::default()
			.class("mode-seg sqp-types")
			.options(
				TYPES
					.iter()
					.map(|(v, key)| ((*v).to_owned(), tr!(*key).into_owned()))
					.collect(),
			)
			.value(type_of(mode, &value));
		ui!(patch ui, parts.page =>
			<div class="ps-page">
				<Segmented props={seg} aria-label={tr!("sqlite.phone_sheets.type")}
					on:action={move |doc, _, act: &SegmentedAction| {
						let SegmentedAction::Select(v) = act;
						let v = v.clone();
						crate::view::defer(doc, move |app| set_type(app, id, &v));
						true
					}}/>
				{root}
			</div>
		);
		cell_bar(ui, parts.foot, id, wrap);
	});
	app.render();
	cell::focus_editor(app, id);
}

fn cell_bar(ui: &mut Document, foot: NodeId, id: u64, wrap: bool) {
	ui!(retain ui, foot =>
		<div class="sqp-acc" data-keyrow="" role="toolbar" aria-label={tr!("sqlite.phone_sheets.cell")}>
			<button class="sqp-acc-b tp-press tp-btn" type="button"
				on:click={move |doc, _| crate::view::defer(doc, move |app| cell::set_null(app, id))}>
				<i:slash-circle/><span>"NULL"</span>
			</button>
			<button class="sqp-acc-b tp-press tp-btn" type="button" class:on={wrap}
				aria-pressed={if wrap { "true" } else { "false" }}
				on:click={move |doc, _| {
					crate::view::defer(doc, move |app| {
						cell::toggle(app, id, Toggle::Wrap);
						cell_bar(&mut app.ui, foot, id, app.session.settings.sqlite.editor_word_wrap);
					});
				}}>
				<i:corner-down-right/><span>{tr!("sqlite.phone_sheets.wrap")}</span>
			</button>
			<button class="sqp-acc-b tp-press tp-btn" type="button"
				on:click={move |doc, _| crate::view::defer(doc, move |app| cell::ask_import(app, id, false))}>
				<i:download/><span>{tr!("sqlite.phone_sheets.file")}</span>
			</button>
			<span class="sqp-sp"/>
			<button class="sqp-acc-go tp-press tp-btn" type="button"
				on:click={move |doc, _| crate::view::defer(doc, move |app| apply_cell(app, id))}>
				{tr!("sqlite.phone_sheets.apply")}
			</button>
		</div>
	);
}

/// A type segment: the editor's mode (Number edits as text, which the
/// column's affinity stores as a number).
fn set_type(app: &mut Tern, id: u64, code: &str) {
	let mode = match code {
		"json" => Mode::Json,
		"binary" => Mode::Binary,
		"image" => Mode::Image,
		_ => Mode::Text,
	};
	touch::haptic(app, Haptic::Selection);
	cell::set_mode(app, id, mode);
}

/// Apply on the bar: the value goes to the cell (pending until Write) and
/// the sheet drops.
fn apply_cell(app: &mut Tern, id: u64) {
	cell::apply(app, id);
	if app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.is_some_and(|v| !v.cell.pending())
	{
		touch::haptic(app, Haptic::Light);
		phone_sheet::close(app);
	}
}

/// The cell editor sheet closed: Edit Cell's pane goes home; an
/// unapplied edit asks once whether to discard it.
fn cell_closed(app: &mut Tern, id: u64) {
	let desk = app
		.session
		.pane(id)
		.and_then(Pane::sqlite)
		.is_some_and(|b| b.sheet == Some(Sheet::Cell));
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	else {
		return;
	};
	let open = view.phone.sheets.cell.take();
	let (root, home) = (view.cell.root, view.pane(&app.ui).sheet_body);
	let pending = view.cell.pending();
	app.ui.append(home, root);
	if !desk {
		app.ui.remove_class(root, "on");
	}
	let Some((cell, sub)) = open.filter(|_| pending) else {
		app.render();
		return;
	};
	let question = tr!(
		"sqlite.phone_sheets.discard_your_edit_to_value",
		value = stencil_i18n::Arg::display(&(cell.name))
	);
	let message = stencil_window::system::MessageBox {
		kind:     stencil_window::system::MessageKind::Question,
		title:    Some(question.clone()),
		message:  question,
		detail:   Some(tr!("sqlite.phone_sheets.the_new_value_wasn_t_applied_to").into_owned()),
		buttons:  vec![
			tr!("sqlite.phone_sheets.discard").into_owned(),
			tr!("sqlite.phone_sheets.keep_editing").into_owned(),
		],
		default:  1,
		cancel:   Some(1),
		checkbox: None,
	};
	super::super::message_box_then(app, message, move |app, result| {
		if matches!(result, stencil_window::system::DialogResult::Message { button: 0, .. }) {
			cell::discard(app, id);
		} else {
			open_cell(app, id, cell, sub);
		}
	});
}

// --------------------------------------------------------------------- filter

/// An operator of the filter grammar, as the segment offers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterOp {
	/// `=x`.
	Eq,
	/// `<>x`.
	Ne,
	/// `<x`.
	Lt,
	/// `<=x`.
	Le,
	/// `>x`.
	Gt,
	/// `>=x`.
	Ge,
	/// `x`: containing (`x~y` a range).
	Like,
	/// `/x/`.
	Re,
}

impl FilterOp {
	/// Every operator, in the segment's order.
	const ALL: [Self; 8] =
		[Self::Eq, Self::Ne, Self::Lt, Self::Le, Self::Gt, Self::Ge, Self::Like, Self::Re];

	/// Its segment and chip symbol.
	pub const fn symbol(self) -> &'static str {
		match self {
			Self::Eq => "=",
			Self::Ne => "≠",
			Self::Lt => "<",
			Self::Le => "≤",
			Self::Gt => ">",
			Self::Ge => "≥",
			Self::Like => "~",
			Self::Re => "/re/",
		}
	}

	/// Its segment value.
	const fn code(self) -> &'static str {
		match self {
			Self::Eq => "eq",
			Self::Ne => "ne",
			Self::Lt => "lt",
			Self::Le => "le",
			Self::Gt => "gt",
			Self::Ge => "ge",
			Self::Like => "like",
			Self::Re => "re",
		}
	}

	/// The filter text for `value`.
	fn text(self, value: &str) -> String {
		if value.is_empty() {
			return String::new();
		}
		match self {
			Self::Eq => format!("={value}"),
			Self::Ne => format!("<>{value}"),
			Self::Lt => format!("<{value}"),
			Self::Le => format!("<={value}"),
			Self::Gt => format!(">{value}"),
			Self::Ge => format!(">={value}"),
			Self::Like => value.to_owned(),
			Self::Re => format!("/{value}/"),
		}
	}
}

/// A filter text's operator and value (`<=4` → `≤`, `4`).
pub fn split_filter(text: &str) -> (FilterOp, &str) {
	for (prefix, op) in [
		("<>", FilterOp::Ne),
		("<=", FilterOp::Le),
		(">=", FilterOp::Ge),
		("<", FilterOp::Lt),
		(">", FilterOp::Gt),
		("=", FilterOp::Eq),
	] {
		if let Some(rest) = text.strip_prefix(prefix) {
			return (op, rest);
		}
	}
	if text.len() >= 2 && text.starts_with('/') && text.ends_with('/') {
		return (FilterOp::Re, &text[1..text.len() - 1]);
	}
	(FilterOp::Like, text)
}

/// Opens the filter sheet on grid column `col` (the pinned one when
/// `None`), starting from `text` (else the column's filter).
pub fn open_filter(app: &mut Tern, id: u64, col: Option<usize>, text: Option<String>) {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return;
	};
	let Some(tab) = view.browse.tab() else {
		return;
	};
	let col = col
		.or_else(|| super::pinned(&tab.meta))
		.unwrap_or(1)
		.clamp(1, tab.meta.columns.len().max(1));
	let rows = view
		.structure
		.row_count(&tab.table.name)
		.map_or_default(|n| format!(" · {} rows", browse::thousands(n as usize)));
	let sub = format!("{}{rows}", tab.table.name);
	drop(tab);
	let text = text
		.or_else(|| super::row::filter_text(app, id, col))
		.unwrap_or_default();
	let title = if text.is_empty() {
		tr!("sqlite.phone_sheets.new_filter")
	} else {
		tr!("sqlite.phone_sheets.filter")
	};
	let (op, value) = split_filter(&text);
	let (op, value) = (op, value.to_owned());
	let spec = Spec::new(title)
		.skins(super::super::PHONE_SKINS)
		.sub(sub)
		.dismiss(Dismiss::Done)
		.at(Detent::Medium)
		.class("sqp-filtersheet");
	phone_sheet::open(app, spec, move |app, parts| {
		let (page, foot) = (parts.page, parts.foot);
		let draft = Filter { col, op, color: false, value, seq: 0 };
		let Some(group) = filter_form(app, id, page, foot, &draft) else {
			return;
		};
		let ui = &mut app.ui;
		ui.set_state(page, draft);
		Row::new(tr!("sqlite.phone_sheets.also_color_matching_rows"))
			.switch(false, move |doc, on| {
				if let Some(draft) = doc.state_mut::<Filter>(page) {
					draft.color = on;
				}
			})
			.mount(ui, group);
		ui.on_action(page, move |doc, change: &FilterChange| {
			let change = *change;
			crate::view::defer(doc, move |app| {
				let Some(mut draft) = app.ui.take_state::<Filter>(page) else {
					return;
				};
				match change {
					FilterChange::Column(col) => draft.col = col,
					FilterChange::Operator(op) => draft.op = op,
				}
				touch::haptic(app, Haptic::Selection);
				filter_form(app, id, page, foot, &draft);
				app.ui.set_state(page, draft);
				recount(app, id, page, foot);
			});
			true
		});
		phone_sheet::on_leave(app, move |app| {
			app.ui.take_state::<Filter>(page);
		});
		recount(app, id, page, foot);
	});
}

#[derive(Clone, Copy)]
enum FilterChange {
	Column(usize),
	Operator(FilterOp),
}

/// The column and condition share one form. Changing a column updates the
/// keyboard hint without replacing the input or its current selection.
fn filter_form(
	app: &mut Tern,
	id: u64,
	page: NodeId,
	foot: NodeId,
	draft: &Filter,
) -> Option<NodeId> {
	let view = app.stage.registered::<super::super::SqliteView>(id)?;
	let tab = view.browse.tab()?;
	let ty = view
		.schema
		.table(&tab.table)
		.and_then(|t| t.fields.get(draft.col - 1))
		.map_or_default(|fd| fd.ty.to_uppercase());
	let numeric = tab
		.meta
		.columns
		.get(draft.col - 1)
		.is_some_and(|c| matches!(c.affinity, Some(Class::Integer | Class::Real)));
	let seg = Segmented::<()>::default()
		.class("mode-seg sqp-ops")
		.options(
			FilterOp::ALL
				.iter()
				.map(|o| (o.code().to_owned(), o.symbol().to_owned()))
				.collect(),
		)
		.value(draft.op.code());
	let mut group = NodeId::default();
	let ui = &mut app.ui;
	ui!(patch ui, page =>
		<div class="ps-page">
			<h3 class="ps-section">{tr!("sqlite.phone_sheets.column")}</h3>
			<div class="sqp-cchips" role="radiogroup" data-preserve-focus="" aria-label={tr!("sqlite.phone_sheets.column")}>
				for (i, column) in tab.meta.columns.iter().enumerate(), key = column.name.clone() {
					<button class="sqp-cchip tp-press tp-btn" class:on={i + 1 == draft.col} type="button" role="radio"
						aria-checked={if i + 1 == draft.col { "true" } else { "false" }}
						on:click={FilterChange::Column(i + 1)}>{column.name.as_str()}</button>
				}
			</div>
			<h3 class="ps-section">{tr!("sqlite.phone_sheets.condition")}</h3>
			<Segmented props={seg} data-preserve-focus="" aria-label={tr!("sqlite.phone_sheets.condition")}
				on:action={move |doc, _, act: &SegmentedAction| {
					let SegmentedAction::Select(value) = act;
					if let Some(&op) = FilterOp::ALL.iter().find(|op| op.code() == value.as_str()) {
						doc.emit(page, FilterChange::Operator(op));
					}
					true
				}}/>
			<div class="sqp-vhead">
				<h3 class="ps-section">{tr!("sqlite.phone_sheets.value")}</h3>
				<span class="sqp-vty">{ty}</span>
			</div>
			<input class="sqp-vin" type="text" spellcheck="false" autocapitalize="off"
				inputmode={if numeric { "decimal" } else { "text" }} aria-label={tr!("sqlite.phone_sheets.value")}
				value:sync={draft.value}
				on:input={move |doc, ev| {
					let value = doc.input_value(ev.current).to_owned();
					if let Some(draft) = doc.state_mut::<Filter>(page) {
						draft.value = value;
						crate::view::defer(doc, move |app| recount(app, id, page, foot));
					}
				}}/>
			<div ref={&mut group} class="ps-group" role="group" aria-label={tr!("sqlite.phone_sheets.options")}/>
		</div>
	);
	Some(group)
}

fn filter_primary(ui: &mut Document, foot: NodeId, id: u64, page: NodeId, count: Option<i64>) {
	let label = match count {
		Some(1) => tr!("sqlite.phone_sheets.show_1_row").into_owned(),
		Some(n) => tr!(
			"sqlite.phone_sheets.show_value_rows",
			value = stencil_i18n::Arg::display(&browse::thousands(usize::try_from(n).unwrap_or(0)))
		),
		None => tr!("sqlite.phone_sheets.show_rows").into_owned(),
	};
	ui!(retain ui, foot =>
		<button class="ps-primary" type="button"
			on:click={move |doc, _| crate::view::defer(doc, move |app| apply_filter(app, id, page))}>
			{label}
		</button>
	);
}

/// The page lifetime rejects replies from a previous sheet. The sequence
/// rejects out-of-order replies within this one.
fn recount(app: &mut Tern, id: u64, page: NodeId, foot: NodeId) {
	let Some(f) = app.ui.state_mut::<Filter>(page) else {
		return;
	};
	f.seq = f.seq.wrapping_add(1);
	let (seq, col, text) = (f.seq, f.col, f.op.text(f.value.trim()));
	filter_primary(&mut app.ui, foot, id, page, None);
	let escape = browse::escape(&app.session.settings.sqlite);
	let Some(view) = app.stage.registered_mut::<super::super::SqliteView>(id) else {
		return;
	};
	let Some(tab) = view.browse.tab() else {
		return;
	};
	let Some(name) = tab.query.columns.get(col - 1) else {
		return;
	};
	let mut query = tab.query.clone();
	query.set_filter(name, &text, escape);
	drop(tab);
	let sql = query.count_sql();
	columns::submit(view, Op::Value { sql }, move |app: &mut Tern, reply: Reply| {
		if app.ui.state::<Filter>(page).is_none_or(|f| f.seq != seq) {
			return;
		}
		if let Reply::Value(Ok(Value::Integer(n))) = reply {
			filter_primary(&mut app.ui, foot, id, page, Some(n));
			app.render();
		}
	});
	app.render();
}

/// The primary pill: the filter lands as a chip (and, asked, as a
/// conditional format), the sheet drops.
fn apply_filter(app: &mut Tern, id: u64, page: NodeId) {
	let Some(f) = app.ui.state::<Filter>(page) else {
		return;
	};
	let (col, text, color) = (f.col, f.op.text(f.value.trim()), f.color);
	phone_sheet::close(app);
	// Back on the grid, where the chip shows.
	while app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.is_some_and(|v| !v.phone.rows.is_empty())
	{
		super::phone_pop(app, id, 1);
	}
	filters::set_filter(app, id, col, &text);
	if color && !text.is_empty() {
		condformats::add_from_filter(app, id, col, &text);
	}
	touch::haptic(app, Haptic::Light);
	app.render();
}

// -------------------------------------------------------------------- columns

/// The Columns sheet: which columns the grid shows.
pub fn open_columns(app: &mut Tern, id: u64) {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return;
	};
	let Some(tab) = view.browse.tab() else {
		return;
	};
	let table = tab.table.clone();
	let pin = super::pinned(&tab.meta);
	let pinned = pin.is_some() && !view.phone.lead_shown.contains(&table);
	let cols: Vec<(usize, String, bool)> = tab
		.meta
		.columns
		.iter()
		.enumerate()
		.map(|(i, c)| {
			let hidden = tab.settings.hidden_columns.get(&(i as i32 + 1)) == Some(&true);
			(i + 1, c.name.clone(), !hidden)
		})
		.collect();
	drop(tab);
	let spec = Spec::new(tr!("sqlite.phone_sheets.columns"))
		.skins(super::super::PHONE_SKINS)
		.sub(table.name.clone())
		.dismiss(Dismiss::Done)
		.at(Detent::Medium);
	phone_sheet::open(app, spec, move |app, parts| {
		let ui = &mut app.ui;
		if let Some(p) = pin {
			let name = cols.get(p - 1).map_or_default(|c| c.1.clone());
			let group = phone_sheet::group(ui, parts.page, &tr!("sqlite.phone_sheets.pinned"));
			let t = table.clone();
			Row::new(tr!(
				"sqlite.phone_sheets.pin_name_first",
				name = stencil_i18n::Arg::display(&(name))
			))
			.switch(pinned, move |doc, on| {
				let t = t.clone();
				crate::view::defer(doc, move |app| set_pinned(app, id, &t, on));
			})
			.mount(ui, group);
		}
		phone_sheet::section(ui, parts.page, &tr!("sqlite.phone_sheets.shown"));
		let group = phone_sheet::group(ui, parts.page, &tr!("sqlite.phone_sheets.shown"));
		for (col, name, shown) in cols {
			let lead = pinned && pin.is_some_and(|p| col < p);
			let t = table.clone();
			Row::new(name)
				.switch(shown && !lead, move |doc, on| {
					let t = t.clone();
					crate::view::defer(doc, move |app| show_column(app, id, &t, col, on, lead));
				})
				.mount(ui, group);
		}
	});
}

/// The pinned-column switch: the columns before it show again, or hide.
fn set_pinned(app: &mut Tern, id: u64, table: &stencil_db::sqlite::ObjectId, on: bool) {
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	{
		view.phone.lead_shown.retain(|t| t != table);
		if !on {
			view.phone.lead_shown.push(table.clone());
		}
	}
	touch::haptic(app, Haptic::Selection);
	app.render();
}

/// A column's switch: it shows or hides (a column before the pinned one
/// shows by unpinning).
fn show_column(
	app: &mut Tern,
	id: u64,
	table: &stencil_db::sqlite::ObjectId,
	col: usize,
	on: bool,
	lead: bool,
) {
	if lead && on {
		set_pinned(app, id, table, false);
	}
	let Ok(c) = i32::try_from(col) else {
		return;
	};
	app.session.update_sqlite_project(id, |p| {
		p.settings_mut(table).hidden_columns.insert(c, !on);
	});
	touch::haptic(app, Haptic::Selection);
	app.render();
}

// ------------------------------------------------------------------ go to row

/// Go to row (the index chip's tap): a row number, then the grid there.
pub fn open_goto(app: &mut Tern, id: u64) {
	let rows = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.browse.tab())
		.map_or(0, |t| t.model.rows());
	let mut field = None;
	let spec = Spec::new(tr!("sqlite.phone_sheets.go_to_row"))
		.skins(super::super::PHONE_SKINS)
		.sub(format!("1 – {}", browse::thousands(rows)))
		.dismiss(Dismiss::Cancel)
		.at(Detent::Medium);
	phone_sheet::open(app, spec, |app, parts| {
		let ui = &mut app.ui;
		let input = ui!(retain ui, parts.page =>
			<input class="sqp-vin" type="text" inputmode="numeric" aria-label={tr!("sqlite.phone_sheets.row_number")}/>
		);
		field = Some(input);
		phone_sheet::primary(ui, parts.foot, &tr!("sqlite.phone_sheets.go"), move |doc| {
			let text = doc.input_value(input).trim().replace(',', "");
			let Ok(n) = text.parse::<usize>() else {
				return;
			};
			crate::view::defer(doc, move |app| {
				phone_sheet::close(app);
				goto(app, id, n.saturating_sub(1));
			});
		});
	});
	if let Some(field) = field {
		app.ui.focus(field);
	}
}

/// Scrolls the grid to row `row` and selects it.
fn goto(app: &mut Tern, id: u64, row: usize) {
	browse::with_current(app, id, |grid, ui, model| {
		let rows = model.rows();
		if rows == 0 {
			return;
		}
		let p = stencil_kit::grid::Pos::new(row.min(rows - 1), grid.current().map_or(1, |p| p.col));
		grid.select(ui, p, stencil_kit::SelectMode::Replace);
		grid.scroll_to(ui, model, p, true);
	});
	touch::haptic(app, Haptic::Selection);
	app.render();
}
