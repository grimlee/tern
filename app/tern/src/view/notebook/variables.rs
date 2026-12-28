//! The Variables sheet: the kernel's user namespace as a table (name, type,
//! size or shape, value summary), like `JupyterLab`'s variable inspector.
//!
//! ```text
//! .nb-pane.nb-vars
//!   .nb-pane-head    Variables  7                       [⟳]
//!   input.nb-vars-filter  Filter
//!   .nb-vars-table
//!     .nb-vars-row.head   Name  Type  Size  Value
//!     .nb-vars-row        df    DataFrame  4×3  city population …
//!   .nb-pane-empty   Run a cell to see its variables
//! ```
//!
//! The listing is asked for when the sheet opens and after every finished
//! run while it shows (a kernel restart counts). A row's context menu
//! copies its name or value, or inspects it in the Help sheet.
//!
//! Keyboard: ↓ in the filter goes to the rows (one Tab stop); ↑↓ Home End
//! `PgUp` `PgDn` move between them, ↑ on the first goes back to the filter, ⏎
//! or Space opens the row's menu.

use std::{
	cell::{Cell, RefCell},
	rc::Rc,
};

use stencil_i18n::tr;
use stencil_kit::{
	Empty, EmptyKind, EmptySkin, FieldAction, MenuItem, SearchField, Table,
	table::{self, Align, Column},
};
use stencil_notebook::kernel::Variable;
use stencil_ui::{
	Document, Event, EventKind, Items, Key, NodeId, PointerButton, RetainedComponent, ScrollBlock,
	Tag, ui,
};
use tern_icons::Icon;

use super::{NotebookView, model::Run, sheets};
use crate::view::{
	Tern,
	keymap::NotebookChord,
	menus,
	touch::{self, Haptic},
};

/// The longest value summary a cell shows (the full text is its title).
const SUMMARY_CHARS: usize = 160;

/// What [`VariablesPane`] renders.
#[derive(Clone, PartialEq, Eq)]
struct VariablesProps {
	id:          u64,
	count_text:  String,
	none:        bool,
	empty_title: String,
	empty_body:  String,
}

/// Retained state of [`VariablesPane`].
struct VariablesState {
	nav:   Rc<NavState>,
	props: VariablesProps,
}

/// Action emitted by [`VariablesPane`].
#[derive(Clone, Copy, Debug)]
enum VariablesAction {
	Refresh,
}

/// Variables sheet pane.
struct VariablesPane;

impl RetainedComponent for VariablesPane {
	type Action = VariablesAction;
	type Props<'a> = VariablesProps;
	type State = VariablesState;

	fn mount(doc: &mut Document, parent: NodeId, props: VariablesProps) -> (NodeId, VariablesState) {
		let root = doc.create(Tag::Div);
		doc.append(parent, root);
		let (head, scroller) = Self::render(doc, root, &props);
		let nav = mount_table(doc, head, scroller, props.id);
		(root, VariablesState { nav, props })
	}

	fn patch(doc: &mut Document, root: NodeId, state: &mut VariablesState, props: VariablesProps) {
		if state.props != props {
			Self::render(doc, root, &props);
			state.props = props;
		}
	}
}

impl VariablesPane {
	fn render(doc: &mut Document, root: NodeId, props: &VariablesProps) -> (NodeId, NodeId) {
		let mut head = NodeId::default();
		let mut scroller = NodeId::default();
		ui!(patch doc, root =>
			<div class="nb-pane nb-vars" class:none={props.none}
				role="region" aria-label={tr!("blocks.notebook.variables")}>
				<div class="nb-pane-head">
					<span class="nb-pane-n">{props.count_text.as_str()}</span>
					<span class="nb-sp"/>
					<button class="icon-btn nb-hb"
						aria-label={tr!("blocks.notebook.refresh_variables")}
						title={tr!("blocks.notebook.refresh_variables")}
						on:click={VariablesAction::Refresh}><i:repeat/></button>
				</div>
				<div class="nb-vars-table">
					<div ref={&mut head} class="nb-vars-row head"/>
					<div ref={&mut scroller} class="nb-vars-scroll"
						aria-label={tr!("blocks.notebook.variables")}/>
				</div>
				<Empty icon={Icon::Braces}
					title={props.empty_title.as_str()}
					body={props.empty_body.as_str()}
					kind={EmptyKind::Empty}
					skin={EmptySkin {
						root: "nb-pane-empty",
						icon: "nb-pane-ring",
						title: "nb-pane-empty-t",
						body: "nb-pane-empty-s",
						..Default::default()
					}}/>
			</div>
		);
		(head, scroller)
	}
}

/// The mounted pane.
pub struct Pane {
	/// `.nb-vars` (`VariablesPane` root).
	pub root:   NodeId,
	/// What the kernel was last asked after: its process and the latest
	/// execution count.
	asked:      Option<(Option<u32>, Option<u32>)>,
	/// The listing request and filter last fed to the virtual table.
	last_query: Option<(Option<u64>, String, bool)>,
	/// The listing asked for and not answered yet.
	pending:    Option<u64>,
}

impl Pane {
	/// Whether a listing asked for hasn't landed (world commands wait for
	/// it).
	pub fn waiting(&self, view: &NotebookView) -> bool {
		self.pending.is_some_and(|r| {
			view.kernel.started()
				&& view
					.kernel
					.variables
					.as_ref()
					.is_none_or(|(got, _)| *got < r)
		})
	}
}

/// Shared keyboard navigation state for [`mount`] and virtual row callbacks.
struct NavState {
	rows:          RefCell<Vec<Variable>>,
	cursor:        Cell<usize>,
	focus_pending: Cell<bool>,
	filter:        Cell<NodeId>,
	table:         Cell<NodeId>,
	scroller:      NodeId,
}

/// Mounts the pane into `parent`.
pub fn mount(doc: &mut Document, parent: NodeId, id: u64) -> Pane {
	let root = doc.mount_component::<VariablesPane>(parent, VariablesProps {
		id,
		count_text: String::new(),
		none: true,
		empty_title: String::from(" "),
		empty_body: String::from(" "),
	});
	doc.on_action::<VariablesAction>(root, move |doc, act| {
		let act = *act;
		crate::view::defer(doc, move |app| match act {
			VariablesAction::Refresh => refresh(app, id),
		});
		true
	});
	Pane { root, asked: None, last_query: None, pending: None }
}

fn mount_table(doc: &mut Document, head: NodeId, scroller: NodeId, id: u64) -> Rc<NavState> {
	let nav = Rc::new(NavState {
		rows: RefCell::default(),
		cursor: Cell::new(0),
		focus_pending: Cell::new(false),
		filter: Cell::new(NodeId::default()),
		table: Cell::new(NodeId::default()),
		scroller,
	});
	let mount_nav = Rc::clone(&nav);
	let columns = [
		Column {
			label:    &tr!("blocks.notebook.name"),
			class:    "",
			width:    None,
			grow:     1.1,
			align:    Align::Start,
			sortable: false,
		},
		Column {
			label:    &tr!("blocks.notebook.type"),
			class:    "",
			width:    None,
			grow:     1.0,
			align:    Align::Start,
			sortable: false,
		},
		Column {
			label:    &tr!("blocks.notebook.size"),
			class:    "",
			width:    None,
			grow:     0.7,
			align:    Align::Start,
			sortable: false,
		},
		Column {
			label:    &tr!("blocks.notebook.value"),
			class:    "",
			width:    None,
			grow:     2.0,
			align:    Align::Start,
			sortable: false,
		},
	];
	let geometry: Vec<_> = columns.iter().map(Column::geometry).collect();
	let table = Table::mount(
		doc,
		head,
		scroller,
		&columns,
		26.0,
		Items {
			mount:   Box::new(move |doc: &mut Document, index| {
				let key_nav = Rc::clone(&mount_nav);
				let press_nav = Rc::clone(&mount_nav);
				let focus_nav = Rc::clone(&mount_nav);
				let row = doc.create(Tag::Div);
				let rows = mount_nav.rows.borrow();
				fill_row(doc, row, &rows[index], index == mount_nav.cursor.get());
				doc.on(row, EventKind::Focus, move |_, _| {
					focus_nav.cursor.set(index);
				});
				doc.on(row, EventKind::PointerDown, move |doc, ev| {
					if let Some(v) = press_nav.rows.borrow().get(index) {
						row_press(doc, id, &v.name, &v.summary, ev);
					}
				});
				doc.on(row, EventKind::KeyDown, move |doc, ev| {
					let found = key_nav
						.rows
						.borrow()
						.get(index)
						.map(|v| (v.name.clone(), v.summary.clone()));
					if let Some((name, summary)) = found {
						row_key(doc, id, &key_nav, &name, &summary, ev);
					}
				});
				table::row(doc, row);
				let cells = doc.children(row).to_vec();
				for (cell, geometry) in cells.iter().zip(&geometry) {
					table::cell(doc, *cell, *geometry);
				}
				if index == mount_nav.cursor.get() && mount_nav.focus_pending.replace(false) {
					stencil_kit::focus::focus(doc, row);
				}
				row
			}),
			unmount: Box::new(|doc: &mut Document, _, node| doc.remove(node)),
		},
		|_, _, _| {},
	);
	nav.table.set(table.body);
	let slot = table.filter_slot(doc).expect("table filter slot");
	doc.add_class(slot, "nb-vars-find");
	let filter = SearchField::<()>::default()
		.label(tr!("blocks.notebook.filter_variables"))
		.render(doc, slot);
	doc.on_action::<FieldAction>(filter.root, move |doc, act| {
		if matches!(act, FieldAction::Input(_)) {
			crate::view::defer(doc, |app| app.render());
		}
		true
	});
	nav.filter.set(filter.input);
	doc.add_class(filter.input, "nb-vars-filter");
	let filter_nav = Rc::clone(&nav);
	doc.on(filter.input, EventKind::KeyDown, move |doc, ev| filter_key(doc, &filter_nav, ev));
	nav
}

/// Whether `v` passes filter `text` (name or type, any case).
pub fn passes(v: &Variable, text: &str) -> bool {
	let text = text.trim().to_lowercase();
	text.is_empty() || v.name.to_lowercase().contains(&text) || v.kind.to_lowercase().contains(&text)
}

/// `text` cut to `max` characters with an ellipsis.
fn truncate(text: &str, max: usize) -> String {
	let flat: String = text
		.chars()
		.map(|c| if c == '\n' { ' ' } else { c })
		.collect();
	if flat.chars().count() <= max {
		return flat;
	}
	let mut out: String = flat.chars().take(max).collect();
	out.push('…');
	out
}

/// Asks block `id`'s kernel for its variables now.
fn refresh(app: &mut Tern, id: u64) {
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
		&& let Some(kernel) = view.kernel.kernel_mut()
	{
		let request = kernel.variables();
		if let Some(pane) = &mut view.sheets.variables {
			pane.pending = Some(request);
		}
	}
	app.render();
}

/// What the listing follows: the kernel process and the latest count;
/// `None` while it isn't running or something runs.
pub(super) fn stamp(view: &NotebookView) -> Option<(Option<u32>, Option<u32>)> {
	let model = view.model.as_ref()?;
	if view.busy() || model.cells.iter().any(|c| c.run != Run::Idle) {
		return None;
	}
	let pid = view.kernel.info.as_ref().map(|i| i.pid)?;
	Some((Some(pid), model.cells.iter().filter_map(|c| c.count).max()))
}

/// Brings the pane up to date (`opened`: the sheet just showed): asks for
/// the listing on opening and after runs, then draws it.
pub fn sync(doc: &mut Document, pane: &mut Pane, view: &mut NotebookView, opened: bool) {
	if let Some(now) = stamp(view)
		&& (opened || pane.asked != Some(now))
	{
		pane.asked = Some(now);
		if let Some(kernel) = view.kernel.kernel_mut() {
			pane.pending = Some(kernel.variables());
		}
	}
	let started = view.kernel.kernel_mut().is_some();
	let state = doc
		.component_state::<VariablesPane>(pane.root)
		.expect("mounted variables");
	let nav = Rc::clone(&state.nav);
	let table = nav.table.get();
	let filter = doc.input_value(nav.filter.get());
	let listing = view.kernel.variables.as_ref();
	let request = listing.map(|(r, _)| *r);
	if pane
		.last_query
		.as_ref()
		.is_some_and(|(r, text, running)| *r == request && text == filter && *running == started)
	{
		return;
	}
	pane.last_query = Some((request, filter.to_owned(), started));
	// Restore focus by domain identity, only if it belonged to this table.
	let was = doc
		.focused()
		.and_then(|row| doc.item_index(table, row))
		.and_then(|index| nav.rows.borrow().get(index).map(|v| v.name.clone()));
	let mut refocus = None;
	let vars: Vec<Variable> =
		listing.map_or_default(|(_, v)| v.iter().filter(|v| passes(v, filter)).cloned().collect());
	let total = listing.map_or_default(|(_, v)| v.len());
	let count_text = if total == 0 {
		String::new()
	} else {
		tr!("blocks.notebook.count_plural_one_variable_other_variables", count = total)
	};
	let (empty_title, empty_body) = if !started {
		(tr!("blocks.notebook.no_kernel_yet"), tr!("blocks.notebook.run_a_cell_to_see_its_variables"))
	} else if listing.is_none() {
		(tr!("blocks.notebook.loading_variables"), std::borrow::Cow::Borrowed(""))
	} else if total == 0 {
		(
			tr!("blocks.notebook.no_variables_yet"),
			tr!("blocks.notebook.run_a_cell_to_see_its_variables"),
		)
	} else if vars.is_empty() {
		(
			tr!("blocks.notebook.no_matches"),
			tr!("blocks.notebook.no_variable_s_name_or_type_has_that_text"),
		)
	} else {
		(std::borrow::Cow::Borrowed(""), std::borrow::Cow::Borrowed(""))
	};
	doc.patch_component::<VariablesPane>(pane.root, VariablesProps {
		id: view.id,
		count_text,
		none: vars.is_empty(),
		empty_title: empty_title.into_owned(),
		empty_body: empty_body.into_owned(),
	});
	*nav.rows.borrow_mut() = vars;
	let rows = nav.rows.borrow();
	let cursor = was
		.as_deref()
		.and_then(|name| rows.iter().position(|v| v.name == name))
		.unwrap_or_else(|| nav.cursor.get().min(rows.len().saturating_sub(1)));
	nav.cursor.set(cursor);
	doc.set_uniform_items_css(table, stencil_ui::ItemSelection::Widget, rows.len(), 26.0);
	for node in doc.children(table).to_vec() {
		if let Some(index) = doc.item_index(table, node)
			&& let Some(v) = rows.get(index)
		{
			fill_row(doc, node, v, index == cursor);
			if was.as_deref() == Some(v.name.as_str()) {
				refocus = Some(node);
			}
		}
	}
	if rows.is_empty() {
		if was.is_some() {
			doc.focus(nav.filter.get());
		}
		return;
	}
	let selected = doc.item_element(table, cursor);
	sheets::rove_to(doc, table, ROW, selected);
	match (refocus, was) {
		(Some(row), _) => sheets::focus_row(doc, table, ROW, row),
		// The focused variable is gone: the first row takes focus.
		(None, Some(_)) => {
			if let Some(&row) = doc
				.children(table)
				.iter()
				.find(|&&n| doc.has_class(n, ROW) && !doc.has_class(n, "head"))
			{
				sheets::focus_row(doc, table, ROW, row);
			}
		},
		(None, None) => {},
	}
}

/// Updates a mounted row after the listing or filter changes.
fn fill_row(doc: &mut Document, row: NodeId, v: &Variable, selected: bool) {
	ui!(patch doc, row =>
		<div class="nb-vars-row" data-name={v.name.as_str()} tabindex={if selected { "0" } else { "-1" }}>
			<span class="nb-vars-n" title={v.name.as_str()}>{v.name.as_str()}</span>
			<span class="nb-vars-k" title={v.kind.as_str()}>{v.kind.as_str()}</span>
			<span class="nb-vars-s">{v.size.as_deref().unwrap_or("—")}</span>
			<span class="nb-vars-v" title={v.summary.as_str()}>{truncate(&v.summary, SUMMARY_CHARS)}</span>
		</div>
	);
}

/// A variable row's class.
const ROW: &str = "nb-vars-row";

/// ↓ in the filter: focus goes to the first row.
fn filter_key(doc: &mut Document, nav: &NavState, ev: &mut Event) {
	let m = ev.mods;
	if ev.key != Some(Key::Down) || m.primary || m.secondary || m.alt || m.shift {
		return;
	}
	move_cursor(doc, nav, ev, true);
}

/// Keys on a variable's row: ↑↓ Home End `PgUp` `PgDn` move (↑ on the first
/// row: the filter), ⏎ or Space opens its menu.
fn row_key(doc: &mut Document, id: u64, nav: &NavState, name: &str, value: &str, ev: &mut Event) {
	let m = ev.mods;
	if m.primary || m.secondary || m.alt || m.shift {
		return;
	}
	match ev.key {
		Some(Key::Up) if nav.cursor.get() == 0 => {
			ev.prevent();
			ev.stop();
			stencil_kit::focus::focus(doc, nav.filter.get());
		},
		Some(Key::Enter | Key::Space) => {
			ev.prevent();
			ev.stop();
			let r = doc.rect(ev.current).raw();
			let name = name.to_owned();
			let value = value.to_owned();
			crate::view::defer(doc, move |app| {
				row_menu(app, id, &name, &value, r.x + 12.0, r.y + r.h);
			});
		},
		_ => {
			move_cursor(doc, nav, ev, false);
		},
	}
}

/// Moves by model index, revealing and focusing rows even outside the viewport.
fn move_cursor(doc: &mut Document, nav: &NavState, ev: &mut Event, from_filter: bool) {
	let len = nav.rows.borrow().len();
	if len == 0 {
		return;
	}
	let current = nav.cursor.get().min(len - 1);
	let Some(mut next) = stencil_kit::list_jump(ev, current, len, stencil_kit::ListboxQuery::Empty)
	else {
		return;
	};
	let page = (doc.client_size(nav.scroller).h / doc.zoom_of(nav.scroller).window(26.0))
		.ceil()
		.max(1.0) as usize;
	next = match ev.key {
		Some(Key::PageUp) => current.saturating_sub(page),
		Some(Key::PageDown) => current.saturating_add(page).min(len - 1),
		Some(Key::Down) if from_filter => current,
		Some(Key::Down) if current + 1 == len => current,
		_ => next,
	};
	nav.cursor.set(next);
	nav.focus_pending.set(true);
	let table = nav.table.get();
	ev.prevent();
	ev.stop();
	doc.pin_item(table, Some(next));
	doc.reveal_item(table, next, ScrollBlock::Nearest);
	for node in doc.children(table).to_vec() {
		let selected = doc.item_index(table, node) == Some(next);
		doc.set_attr(node, "tabindex", if selected { "0" } else { "-1" });
		if selected {
			nav.focus_pending.set(false);
			stencil_kit::focus::focus(doc, node);
		}
	}
}

/// A press on a variable's row: the secondary button opens its menu (Copy
/// name, Copy value, Inspect).
fn row_press(doc: &mut Document, id: u64, name: &str, value: &str, ev: &mut Event) {
	let secondary =
		ev.button == PointerButton::Secondary || (cfg!(target_os = "macos") && ev.mods.secondary);
	if !secondary {
		return;
	}
	ev.prevent();
	ev.stop();
	let (x, y) = (ev.x, ev.y);
	let name = name.to_owned();
	let value = value.to_owned();
	crate::view::defer(doc, move |app| {
		touch::haptic(app, Haptic::Medium);
		row_menu(app, id, &name, &value, x, y);
	});
}

/// A variable's context menu at (`x`, `y`).
fn row_menu(app: &mut Tern, id: u64, name: &str, value: &str, x: f32, y: f32) {
	let copy = |label: std::borrow::Cow<'static, str>, text: String| {
		MenuItem::new(label).on_click(move |doc: &mut Document| {
			let text = text.clone();
			crate::view::defer(doc, move |app| {
				app.system.set_clipboard(stencil_window::ClipboardData {
					text: Some(text),
					..stencil_window::ClipboardData::default()
				});
			});
		})
	};
	let inspect = name.to_owned();
	let items = vec![
		copy(tr!("blocks.notebook.copy_name"), name.to_owned()),
		copy(tr!("blocks.notebook.copy_value"), value.to_owned()),
		MenuItem::separator(),
		MenuItem::new(tr!("blocks.notebook.inspect"))
			.sub(super::chord_sub(NotebookChord::Inspect))
			.on_click(move |doc: &mut Document| {
				let inspect = inspect.clone();
				crate::view::defer(doc, move |app| {
					super::help::inspect(app, id, &inspect);
				});
			}),
	];
	menus::open_at(app, x, y, items);
}

#[cfg(test)]
mod tests {
	use super::*;

	fn var(name: &str, kind: &str) -> Variable {
		Variable {
			name:    name.to_owned(),
			kind:    kind.to_owned(),
			size:    None,
			summary: String::new(),
		}
	}

	#[test]
	fn the_filter_matches_names_and_types_in_any_case() {
		let df = var("sales_df", "DataFrame");
		assert!(passes(&df, ""));
		assert!(passes(&df, "SALES"));
		assert!(passes(&df, "frame"));
		assert!(!passes(&df, "int"));
		assert_eq!(truncate("ab\ncdef", 4), "ab c…");
	}
}
