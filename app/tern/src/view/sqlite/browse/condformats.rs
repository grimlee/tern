//! The Conditional Formats manager (DB4S `CondFormatManager`) and the
//! filter field's conditional-format actions.
//!
//! The manager edits one grid column's formats as a list: each row has
//! its condition (the filter grammar; empty matches every value), text and
//! background colors, font, size, bold/italic/underline, alignment and a
//! live sample, with move up/down and remove; Add appends a format with
//! the grid's look and the next serial background, Reset (after a
//! confirmation) empties the list. Nothing changes until Save.

use stencil_db::sqlite::format::{self, Align, CondFormat};
use stencil_i18n::tr;
use stencil_kit::{
	CheckAction, Checkbox, ColorWell, ColorWellAction, Dialog, DialogHandle, DialogSize,
	FieldAction, FontAction, FontField, NumberAction, NumberField, NumberRange, Select,
	SelectAction, SelectOption, Side, TextField, form,
};
use stencil_ui::{
	Document, InlineStyle, NodeId, RetainedComponent, Tag,
	css::{FontFamily, Keyword as K, Property as P, Value},
	ui,
};
use tern_icons::Icon;

use super::formats::{self as fmt, Defaults};
use crate::view::Tern;

/// The open manager.
pub struct Editor {
	/// Grid column.
	col:     usize,
	/// The formats being edited.
	formats: Vec<CondFormat>,
	/// The dialog.
	dialog:  DialogHandle,
	/// The `CondFormatList` root node.
	list:    NodeId,
	/// The reset confirmation, while open.
	confirm: Option<DialogHandle>,
}

impl Editor {
	/// The column it edits.
	pub const fn column(&self) -> usize {
		self.col
	}

	/// The formats as edited so far.
	pub fn formats(&self) -> &[CondFormat] {
		&self.formats
	}
}

/// The grid defaults for block views of `app`.
fn defaults(app: &Tern) -> Defaults {
	Defaults::of(&app.session.settings.sqlite, app.theme == stencil_kit::Theme::Dark)
}

/// Opens the manager on grid column `col` of block `id`'s current table
/// (DB4S `editCondFormats`).
pub fn open(app: &mut Tern, id: u64, col: usize) {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return;
	};
	let Some(table) = super::tab(view).map(|tab| tab.table.clone()) else {
		return;
	};
	let root = view.root;
	let name = super::filters::column_name(app, id, col).unwrap_or_else(|| String::from("rowid"));
	let formats = super::super::block_of(&app.session, id)
		.and_then(|b| b.project.settings(&table))
		.and_then(|s| s.cond_formats.get(&col).cloned())
		.unwrap_or_default();
	close(app, id);
	let dialog = Dialog::new(tr!(
		"sqlite.browse_condformats.conditional_formats_for_name",
		name = stencil_i18n::Arg::display(&(name))
	))
	.subtitle(tr!(
		"sqlite.browse_condformats.value_first_matching_format_wins",
		value = stencil_i18n::Arg::display(&(table.name))
	))
	.icon(tern_icons::Icon::Palette)
	.size(DialogSize::Lg)
	.primary(tr!("sqlite.browse_condformats.save"), move |doc: &mut Document| {
		crate::view::defer(doc, move |app| save(app, id));
	})
	.button(tr!("sqlite.browse_condformats.add_format"), Side::Lead, move |doc: &mut Document| {
		crate::view::defer(doc, move |app| add(app, id));
	})
	.button_titled(
		tr!("sqlite.browse_condformats.reset"),
		tr!("sqlite.browse_condformats.remove_every_format_of_this_column"),
		Side::Lead,
		move |doc: &mut Document| {
			crate::view::defer(doc, move |app| ask_reset(app, id));
		},
	)
	.cancel(tr!("sqlite.browse_condformats.cancel"))
	.on_close(move |doc: &mut Document| {
		crate::view::defer(doc, move |app| {
			if let Some(view) = app
				.stage
				.registered_mut::<crate::view::sqlite::SqliteView>(id)
			{
				view.browse.columns.condfmt = None;
			}
		});
	})
	.open(&mut app.ui, root);
	let ui = &mut app.ui;
	super::super::skin_dialog(ui, dialog);
	let grid_pt = f32::from(app.session.settings.sqlite.browse_font_size);
	let list = ui.mount_component::<CondFormatList>(dialog.body, CondListProps {
		formats: formats.clone(),
		grid_pt,
	});
	ui.on_action(list, move |doc, act: &CondAct| {
		let act = act.clone();
		crate::view::defer(doc, move |app| handle_action(app, id, &act));
		true
	});
	form::help(
		ui,
		dialog.body,
		&tr!("sqlite.browse_condformats.conditions_use_the_filter_grammar_5_null"),
	);
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	{
		view.browse.columns.condfmt = Some(Editor { col, formats, dialog, list, confirm: None });
	}
	if let Some(d) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.browse.columns.condfmt.as_ref())
		.map(|e| e.dialog)
	{
		d.focus_first(&mut app.ui);
	}
}

#[derive(Clone)]
enum CondAct {
	Filter(usize, String),
	Fg(usize, String),
	Bg(usize, String),
	Font(usize, String),
	Size(usize, f32),
	Bold(usize, bool),
	Italic(usize, bool),
	Underline(usize, bool),
	Align(usize, Align),
	Shift(usize, bool),
	Remove(usize),
}

fn handle_action(app: &mut Tern, id: u64, act: &CondAct) {
	match act {
		CondAct::Filter(i, v) => {
			let v = v.clone();
			set(app, id, *i, |f| f.filter = v);
		},
		CondAct::Fg(i, c) => {
			let c = c.clone();
			set(app, id, *i, |f| f.fg = c);
		},
		CondAct::Bg(i, c) => {
			let c = c.clone();
			set(app, id, *i, |f| f.bg = c);
		},
		CondAct::Font(i, v) => {
			let v = v.clone();
			set(app, id, *i, |f| f.font = v);
		},
		CondAct::Size(i, s) => {
			let s = *s;
			set(app, id, *i, |f| f.size = s);
		},
		CondAct::Bold(i, on) => {
			let on = *on;
			set(app, id, *i, |f| f.bold = on);
		},
		CondAct::Italic(i, on) => {
			let on = *on;
			set(app, id, *i, |f| f.italic = on);
		},
		CondAct::Underline(i, on) => {
			let on = *on;
			set(app, id, *i, |f| f.underline = on);
		},
		CondAct::Align(i, a) => {
			let a = *a;
			set(app, id, *i, |f| f.align = a);
		},
		CondAct::Shift(i, up) => shift(app, id, *i, *up),
		CondAct::Remove(i) => remove(app, id, *i),
	}
}

/// Closes the manager without saving.
pub fn close(app: &mut Tern, id: u64) {
	let Some(editor) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.browse.columns.condfmt.take())
	else {
		return;
	};
	if let Some(c) = editor.confirm {
		c.close(&mut app.ui);
	}
	editor.dialog.close(&mut app.ui);
}

/// Runs `f` on the open editor of block `id`.
fn edit(app: &mut Tern, id: u64, f: impl FnOnce(&mut Editor)) {
	if let Some(e) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.browse.columns.condfmt.as_mut())
	{
		f(e);
	}
}

/// Changes format `i` with `f` and refreshes the list.
fn set(app: &mut Tern, id: u64, i: usize, f: impl FnOnce(&mut CondFormat)) {
	let mut changed = false;
	edit(app, id, |e| {
		if let Some(format) = e.formats.get_mut(i) {
			f(format);
			changed = true;
		}
	});
	if changed {
		render(app, id);
	}
}

/// Patches the list from the current formats.
fn render(app: &mut Tern, id: u64) {
	let Some((list, formats)) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.browse.columns.condfmt.as_ref())
		.map(|e| (e.list, e.formats.clone()))
	else {
		return;
	};
	let grid_pt = f32::from(app.session.settings.sqlite.browse_font_size);
	app.ui
		.patch_component::<CondFormatList>(list, CondListProps { formats, grid_pt });
}

#[derive(Clone, Default)]
struct CondListProps {
	formats: Vec<CondFormat>,
	grid_pt: f32,
}

struct CondFormatList;

impl RetainedComponent for CondFormatList {
	type Action = std::convert::Infallible;
	type Props<'a> = CondListProps;
	type State = CondListProps;

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Div);
		doc.add_class(root, "sq-cf-list");
		doc.set_attr(root, "role", "list");
		doc.append(parent, root);
		(root, props)
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut Self::State, props: Self::Props<'_>) {
		*state = props;
	}

	fn render(doc: &mut Document, root: NodeId, p: &mut Self::State) {
		let n = p.formats.len();
		let grid_pt = p.grid_pt;
		ui!(patch doc, root =>
			<div class="sq-cf-list" role="list" aria-label={tr!("sqlite.browse_condformats.conditional_formats").into_owned()}>
				if p.formats.is_empty() {
					<div class="sq-cf-empty">
						<span class="sq-ring"><i:palette/></span>
						<div class="sq-empty-t">{tr!("sqlite.browse_condformats.no_conditional_formats")}</div>
						<div class="sq-empty-s">{tr!("sqlite.browse_condformats.add_one_to_color_the_cells_whose")}</div>
					</div>
				} else {
					for (i, f) in p.formats.iter().enumerate(), key = i {
						<CondFormatRow props={CondRowProps { index: i, count: n, format: f.clone(), grid_pt }}/>
					}
				}
			</div>
		);
	}
}

#[derive(Clone, Default)]
struct CondRowProps {
	index:   usize,
	count:   usize,
	format:  CondFormat,
	grid_pt: f32,
}

struct CondRowState {
	props:  CondRowProps,
	sample: NodeId,
}

struct CondFormatRow;

impl RetainedComponent for CondFormatRow {
	type Action = std::convert::Infallible;
	type Props<'a> = CondRowProps;
	type State = CondRowState;

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Div);
		doc.add_class(root, "sq-cf-row");
		doc.set_attr(root, "role", "listitem");
		doc.append(parent, root);
		(root, CondRowState { props, sample: NodeId::default() })
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut Self::State, props: Self::Props<'_>) {
		state.props = props;
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut Self::State) {
		let i = state.props.index;
		let n = state.props.count;
		let f = &state.props.format;
		let cond_field = TextField::<()>::default()
			.sm(true)
			.spellcheck(false)
			.value(f.filter.clone())
			.placeholder(tr!("sqlite.browse_condformats.any_value"))
			.label(tr!("sqlite.browse_condformats.condition"));
		let fg_well = ColorWell::<()>::default()
			.label(tr!("sqlite.browse_condformats.text_color"))
			.value(Some(f.fg.clone()));
		let bg_well = ColorWell::<()>::default()
			.label(tr!("sqlite.browse_condformats.background"))
			.value(Some(f.bg.clone()));
		let font_field = FontField::default()
			.sm(true)
			.label(tr!("sqlite.browse_condformats.font"))
			.placeholder(tr!("sqlite.browse_condformats.grid_font"))
			.value(f.font.clone());
		#[expect(clippy::cast_possible_truncation, reason = "point sizes are tiny")]
		let size_pt = if f.size > 0.0 {
			f.size
		} else {
			state.props.grid_pt
		}
		.round() as i64;
		let size_field = NumberField::<()>::default()
			.sm(true)
			.label(tr!("sqlite.browse_condformats.size"))
			.number(size_pt.max(1))
			.range(NumberRange { min: 1, max: 96, step: 1 })
			.unit("pt");
		let bold_cb = Checkbox::<()>::default()
			.label(tr!("files_carly.keymap_sqlite_browse.bold"))
			.checked(f.bold);
		let italic_cb = Checkbox::<()>::default()
			.label(tr!("files_carly.keymap_sqlite_browse.italic"))
			.checked(f.italic);
		let under_cb = Checkbox::<()>::default()
			.label(tr!("files_carly.keymap_sqlite_browse.underline"))
			.checked(f.underline);
		let align_opts: Vec<SelectOption<String>> = Align::ALL
			.iter()
			.enumerate()
			.map(|(idx, a)| SelectOption::new(idx.to_string(), a.label()))
			.collect();
		let align_idx = Align::ALL.iter().position(|&a| a == f.align).unwrap_or(0);
		let align_sel = Select::default()
			.sm(true)
			.label(tr!("sqlite.browse_condformats.alignment"))
			.options(align_opts)
			.value(align_idx.to_string());

		ui!(patch doc, root =>
			<div class="sq-cf-row" role="listitem">
				<span class="sq-cf-n">{format!("{}", i + 1)}</span>
				<span class="sq-cf-cond">
					<TextField props={cond_field}
						on:action={move |doc, node, act: &FieldAction| {
							if let FieldAction::Input(v) = act {
								doc.emit(node, CondAct::Filter(i, v.clone()));
							}
							true
						}}/>
				</span>
				<span ref={&mut state.sample} class="sq-cf-sample">{tr!("sqlite.browse_condformats.sample_123")}</span>
				<span class="sq-cf-colors">
					<ColorWell props={fg_well}
						on:action={move |doc, node, act: &ColorWellAction| {
							if let ColorWellAction::Change(Some(c)) = act {
								doc.emit(node, CondAct::Fg(i, c.clone()));
							}
							true
						}}/>
					<ColorWell props={bg_well}
						on:action={move |doc, node, act: &ColorWellAction| {
							if let ColorWellAction::Change(Some(c)) = act {
								doc.emit(node, CondAct::Bg(i, c.clone()));
							}
							true
						}}/>
				</span>
				<span class="sq-cf-font">
					<FontField props={font_field}
						on:action={move |doc, node, act: &FontAction| {
							let FontAction::Change(v) = act;
							doc.emit(node, CondAct::Font(i, v.trim().to_owned()));
							true
						}}/>
				</span>
				<span class="sq-cf-size">
					<NumberField props={size_field}
						on:action={move |doc, node, act: &NumberAction| {
							if let NumberAction::Int(v) = act {
								#[expect(clippy::cast_precision_loss, reason = "point sizes are tiny")]
								doc.emit(node, CondAct::Size(i, *v as f32));
							}
							true
						}}/>
				</span>
				<span class="sq-cf-styles">
					<Checkbox props={bold_cb}
						on:action={move |doc, node, act: &CheckAction| {
							let CheckAction::Changed(on) = act;
							doc.emit(node, CondAct::Bold(i, *on));
							true
						}}/>
					<Checkbox props={italic_cb}
						on:action={move |doc, node, act: &CheckAction| {
							let CheckAction::Changed(on) = act;
							doc.emit(node, CondAct::Italic(i, *on));
							true
						}}/>
					<Checkbox props={under_cb}
						on:action={move |doc, node, act: &CheckAction| {
							let CheckAction::Changed(on) = act;
							doc.emit(node, CondAct::Underline(i, *on));
							true
						}}/>
				</span>
				<span class="sq-cf-align">
					<Select props={align_sel}
						on:action={move |doc, node, act: &SelectAction| {
							let SelectAction::Change(v) = act;
							if let Ok(idx) = v.parse::<usize>()
								&& let Some(&a) = Align::ALL.get(idx)
							{
								doc.emit(node, CondAct::Align(i, a));
							}
							true
						}}/>
				</span>
				<span class="sq-cf-acts">
					<button class="icon-btn sq-hb"
						disabled={(i == 0).then_some("")}
						aria-label={tr!("sqlite.browse_condformats.move_up").into_owned()}
						title={tr!("sqlite.browse_condformats.move_up").into_owned()}
						on:click={CondAct::Shift(i, true)}><i:chev-up/></button>
					<button class="icon-btn sq-hb"
						disabled={(i + 1 == n).then_some("")}
						aria-label={tr!("sqlite.browse_condformats.move_down").into_owned()}
						title={tr!("sqlite.browse_condformats.move_down").into_owned()}
						on:click={CondAct::Shift(i, false)}><i:arrow-down/></button>
					<button class="icon-btn sq-hb danger"
						aria-label={tr!("sqlite.browse_condformats.remove_format").into_owned()}
						title={tr!("sqlite.browse_condformats.remove_format").into_owned()}
						on:click={CondAct::Remove(i)}><i:trash/></button>
				</span>
			</div>
		);

		paint_sample(doc, state.sample, &state.props.format);
	}
}

/// Shows format `f`'s look on its sample.
fn paint_sample(ui: &mut Document, node: NodeId, f: &CondFormat) {
	let mut style = InlineStyle::new();
	if !f.fg.is_empty() {
		style = style.with_text(P::Color, &f.fg);
	}
	if !f.bg.is_empty() {
		style = style.with_text(P::Background, &f.bg);
	}
	if !f.font.is_empty() {
		style = style.with(
			P::FontFamily,
			Value::FontFamilies([FontFamily::Named(f.font.replace('"', "").into())].into()),
		);
	}
	if f.size > 0.0 {
		style = style.with(P::FontSize, f.size * 4.0 / 3.0);
	}
	let align = match f.align {
		Align::Left | Align::Justify => K::Left,
		Align::Center => K::Center,
		Align::Right => K::Right,
	};
	let style = style
		.with(P::FontWeight, if f.bold { 600.0 } else { 400.0 })
		.with(P::FontStyle, if f.italic { K::Italic } else { K::Normal })
		.with_text(P::TextDecoration, if f.underline { "underline" } else { "none" })
		.with(P::TextAlign, align);
	// Inline declarations go through `set_style` (a `style` attribute is
	// not parsed into them).
	ui.set_style(node, style);
}

/// Presses the open manager's Add format (or, `primary`, Save) button
/// (scripts).
pub fn press(app: &mut Tern, id: u64, primary: bool) {
	if primary { save(app, id) } else { add(app, id) }
}

/// Add: a conditionless format with the grid's look and the next serial
/// background (DB4S `addNewItem`), at the end.
fn add(app: &mut Tern, id: u64) {
	let d = defaults(app);
	let align = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| Some((super::tab(v)?, v.browse.columns.condfmt.as_ref()?.col)))
		.map_or(Align::Left, |(tab, col)| fmt::natural_align(&tab, col));
	edit(app, id, |e| {
		let serial = e.formats.len();
		e.formats.push(fmt::from_filter("", &d, serial, align));
	});
	render(app, id);
}

/// Moves format `i` up or down one place.
fn shift(app: &mut Tern, id: u64, i: usize, up: bool) {
	edit(app, id, |e| {
		let j = if up {
			i.checked_sub(1)
		} else {
			Some(i + 1).filter(|&j| j < e.formats.len())
		};
		if let Some(j) = j {
			e.formats.swap(i, j);
		}
	});
	render(app, id);
}

/// Removes format `i`.
fn remove(app: &mut Tern, id: u64, i: usize) {
	edit(app, id, |e| {
		if i < e.formats.len() {
			e.formats.remove(i);
		}
	});
	render(app, id);
}

/// Reset: asks, then empties the list (DB4S's Reset button).
fn ask_reset(app: &mut Tern, id: u64) {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return;
	};
	let root = view.root;
	if view
		.browse
		.columns
		.condfmt
		.as_ref()
		.is_none_or(|e| e.formats.is_empty())
	{
		return;
	}
	let confirm =
		Dialog::new(tr!("sqlite.browse_condformats.clear_all_conditional_formats_of_this_column"))
			.size(DialogSize::Sm)
			.danger(true)
			.primary(tr!("sqlite.browse_condformats.clear_all"), move |doc: &mut Document| {
				crate::view::defer(doc, move |app| {
					let mut handle = None;
					edit(app, id, |e| {
						e.formats.clear();
						handle = e.confirm.take();
					});
					if let Some(h) = handle {
						h.close(&mut app.ui);
					}
					render(app, id);
				});
			})
			.on_close(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| edit(app, id, |e| e.confirm = None));
			})
			.body(|ui, body| {
				form::help(
					ui,
					body,
					&tr!("sqlite.browse_condformats.every_format_in_the_list_goes_nothing"),
				);
			})
			.open(&mut app.ui, root);
	edit(app, id, |e| e.confirm = Some(confirm));
}

/// Save: the list becomes the column's formats.
fn save(app: &mut Tern, id: u64) {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return;
	};
	let Some(table) = super::tab(view).map(|t| t.table.clone()) else {
		return;
	};
	let Some(editor) = view.browse.columns.condfmt.as_ref() else {
		return;
	};
	let (col, formats, dialog) = (editor.col, editor.formats.clone(), editor.dialog);
	let count = formats.len();
	app.session.update_sqlite_project(id, |p| {
		let s = p.settings_mut(&table);
		if formats.is_empty() {
			s.cond_formats.remove(&col);
		} else {
			s.cond_formats.insert(col, formats);
		}
	});
	dialog.close(&mut app.ui);
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	{
		view.browse.columns.condfmt = None;
	}
	super::requery(app, id);
	let detail = match count {
		0 => tr!("sqlite.browse_condformats.none_left").into_owned(),
		n => tr!("sqlite.browse_condformats.count_plural_one_format_other_formats", count = n),
	};
	stencil_kit::toast_level(
		&mut app.ui,
		stencil_kit::ToastLevel::Success,
		&tr!("sqlite.browse_condformats.saved_conditional_formats"),
		&detail,
	);
}

/// Use for Conditional Format (DB4S `addCondFormatFromFilter`): the
/// filter text of grid column `col` becomes a format of that column.
pub fn add_from_filter(app: &mut Tern, id: u64, col: usize, filter: &str) {
	let d = defaults(app);
	let escape = super::escape(&app.session.settings.sqlite);
	let Some((table, align)) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(super::tab)
		.map(|t| (t.table.clone(), fmt::natural_align(&t, col)))
	else {
		return;
	};
	app.session.update_sqlite_project(id, |p| {
		let s = p.settings_mut(&table);
		let serial = fmt::serial_count(s);
		format::add_to(
			s.cond_formats.entry(col).or_default(),
			fmt::from_filter(filter, &d, serial, align),
			escape,
		);
	});
	super::requery(app, id);
	stencil_kit::toast_level(
		&mut app.ui,
		stencil_kit::ToastLevel::Success,
		&tr!("sqlite.browse_condformats.added_a_conditional_format"),
		filter,
	);
}

/// Clear All Conditional Formats of grid column `col` (DB4S
/// `clearAllCondFormats`).
pub fn clear_column(app: &mut Tern, id: u64, col: usize) {
	let Some(table) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(super::tab)
		.map(|t| t.table.clone())
	else {
		return;
	};
	app.session.update_sqlite_project(id, |p| {
		p.settings_mut(&table).cond_formats.remove(&col);
	});
	super::requery(app, id);
	stencil_kit::toast_level(
		&mut app.ui,
		stencil_kit::ToastLevel::Success,
		&tr!("sqlite.browse_condformats.cleared_conditional_formats"),
		"",
	);
}
