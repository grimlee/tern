//! The Properties sheet: `JupyterLab`'s property inspector for the selected
//! cells and the notebook.
//!
//! ```text
//! .nb-pane.nb-props
//!   .nb-pp-sec   Cell                       (or "3 cells selected")
//!     Type  Code          Id  a1b2c3d4
//!     Tags  [data ×] [summary ×]  [Add a tag]
//!     Raw format  [None ▾]                       (raw cells)
//!     Metadata    { … JSON editor … }  error     (one cell)
//!   .nb-pp-sec   Notebook
//!     Metadata    { … JSON editor … }  error
//! ```
//!
//! Tags, the raw format and cell metadata change the selected cells
//! through undoable cell operations; the notebook's metadata through an
//! undoable notebook operation. Both JSON editors apply when they lose
//! focus or on ⌘⏎, only while they hold a JSON object; otherwise the parse
//! error shows under them and the text stays for fixing. With several
//! cells selected the sheet shows their common kind and tags (adding or
//! removing a tag changes every one) and a note instead of the metadata.

use std::{cell::RefCell, rc::Rc};

use serde_json::{Map, Value};
use stencil_code::{CodeHandle, Document, Layout, WrapMode};
use stencil_i18n::tr;
use stencil_kit::{Chip, ChipAction, Select, SelectAction, SelectOption};
use stencil_notebook::{CellKind, media::RawFormat};
use stencil_ui::{Document as UiDoc, Key, NodeId, RetainedComponent, Tag, ui};

use super::{CODE_KEYS, NotebookView, model};
use crate::view::Tern;

/// The editor key of the cell metadata editor (cell keys never get here).
const CELL_KEY: u32 = CODE_KEYS - 1;

/// The editor key of the notebook metadata editor.
const NOTEBOOK_KEY: u32 = CODE_KEYS - 2;

/// The localized name of a raw-cell format.
fn raw_label(format: RawFormat) -> std::borrow::Cow<'static, str> {
	match format {
		RawFormat::Unspecified => tr!("blocks.notebook.none"),
		RawFormat::Latex => tr!("blocks.notebook.latex"),
		RawFormat::Rest => tr!("blocks.notebook.rest"),
		RawFormat::Html => tr!("blocks.notebook.html"),
		RawFormat::Markdown => tr!("blocks.notebook.markdown"),
		RawFormat::Python => tr!("blocks.notebook.python"),
		RawFormat::AsciiDoc => tr!("blocks.notebook.asciidoc"),
	}
}

/// Whether editor key `key` is one of the sheet's JSON editors.
pub const fn owns(key: u32) -> bool {
	key >= NOTEBOOK_KEY
}

/// Metadata JSON `text` as an object, or why not (serde's message, with
/// its line and column).
pub fn parse_metadata(text: &str) -> Result<Map<String, Value>, String> {
	if text.trim().is_empty() {
		return Ok(Map::new());
	}
	match serde_json::from_str::<Value>(text) {
		Ok(Value::Object(map)) => Ok(map),
		Ok(_) => Err(tr!("blocks.notebook.metadata_must_be_a_json_object", example = "{ … }")),
		Err(e) => Err(e.to_string()),
	}
}

/// `map` as the editors show it (two-space indents).
fn pretty(map: &Map<String, Value>) -> String {
	serde_json::to_string_pretty(map).unwrap_or_default()
}

/// Tags typed into the field: split at commas and spaces.
pub fn typed_tags(text: &str) -> Vec<String> {
	text
		.split([',', ' ', '\t'])
		.map(str::trim)
		.filter(|t| !t.is_empty())
		.map(str::to_owned)
		.collect()
}

/// What a JSON editor edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
	/// Cell `key`'s metadata.
	Cell(u32),
	/// The notebook's.
	Notebook,
}

/// A metadata JSON editor.
struct Editor {
	/// The editor.
	code:    CodeHandle,
	/// Its text.
	doc:     Rc<RefCell<Document>>,
	/// What it edits.
	target:  Option<Target>,
	/// The metadata its text was loaded from or last applied.
	applied: Map<String, Value>,
	/// The parse error of the last apply.
	error:   Option<String>,
	/// The block.
	block:   u64,
	/// Its editor key.
	key:     u32,
	/// Wakes the window when highlighting lands.
	waker:   stencil_thread::Wake,
}

impl Editor {
	/// A fresh code view over `code_doc` in `wrap`.
	fn view(
		doc: &mut UiDoc,
		wrap: NodeId,
		block: u64,
		key: u32,
		code_doc: &Rc<RefCell<Document>>,
	) -> CodeHandle {
		let code = CodeHandle::mount(doc, wrap, code_doc.clone(), Layout::Inline);
		let label = if key == CELL_KEY {
			tr!("blocks.notebook.cell_metadata")
		} else {
			tr!("blocks.notebook.notebook_metadata")
		};
		doc.set_attr(code.root(), "aria-label", label);
		{
			let text_doc = code_doc.borrow();
			code.with_view(doc, |ui, view| {
				view.set_font(ui, 12);
				view.set_line_height(ui, 1.45);
				view.set_tab_width(ui, &text_doc, 2);
				view.set_wrap(ui, &text_doc, WrapMode::Word);
				view.set_range(ui, &text_doc, 0..text_doc.text.len());
				view.show(ui, &text_doc);
			});
		}
		super::wire_code_editor(doc, code, block, key);
		code
	}

	/// Shows `text`: a new document (and its own undo history) in a new
	/// view.
	fn reload(&mut self, doc: &mut UiDoc, text: &str) {
		let wrap = doc
			.parent(self.code.root())
			.expect("mounted metadata editor");
		doc.remove(self.code.root());
		self.doc = Rc::new(RefCell::new(model::named_document("metadata.json", text, &self.waker)));
		self.code = Self::view(doc, wrap, self.block, self.key, &self.doc);
	}
}

/// What the pane displays.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PropertiesProps {
	/// Selected cells.
	count:    usize,
	/// Their common kind.
	kind:     Option<CellKind>,
	/// The active cell's id (one selected).
	id:       Option<String>,
	/// Their common tags.
	tags:     Vec<String>,
	/// The raw format.
	raw:      Raw,
	/// Cell metadata JSON error.
	cell_err: Option<String>,
	/// Notebook metadata JSON error.
	nb_err:   Option<String>,
}

/// The raw format row of the selection.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Raw {
	/// Not every selected cell is raw: no row.
	Off,
	/// Raw cells of different formats.
	Mixed,
	/// Their format ("" none).
	Format(String),
}

/// Editor mounts are returned only to the initial caller; subsequent patches
/// leave the embedded code views and their undo histories in place.
struct PropertiesMount<'a> {
	props:   PropertiesProps,
	editors: Option<&'a mut (NodeId, NodeId)>,
}

/// Actions emitted by [`PropertiesPane`].
#[derive(Clone, Debug)]
enum PropertiesAction {
	AddTags(Vec<String>),
	RemoveTag(String),
	RawFormat(String),
	Apply(u32),
	FocusCells,
}

/// Properties sheet pane.
struct PropertiesPane;

impl RetainedComponent for PropertiesPane {
	type Action = PropertiesAction;
	type Props<'a> = PropertiesMount<'a>;
	type State = Option<PropertiesProps>;

	fn mount(doc: &mut UiDoc, parent: NodeId, props: PropertiesMount<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Div);
		doc.append(parent, root);
		let mut state = None;
		Self::patch(doc, root, &mut state, props);
		(root, state)
	}

	fn patch(
		doc: &mut UiDoc,
		root: NodeId,
		state: &mut Self::State,
		PropertiesMount { props, editors }: PropertiesMount<'_>,
	) {
		if state.as_ref() == Some(&props) {
			return;
		}
		let cell_title = if props.count > 1 {
			tr!(
				"blocks.notebook.count_plural_one_cell_selected_other_cells_selected",
				count = props.count
			)
		} else {
			tr!("blocks.notebook.cell").into_owned()
		};
		let kind_text = match props.kind {
			Some(CellKind::Code) => tr!("blocks.notebook.code"),
			Some(CellKind::Markdown) => tr!("blocks.notebook.markdown"),
			Some(CellKind::Raw) => tr!("blocks.notebook.raw"),
			None => tr!("blocks.notebook.mixed"),
		};
		let mut sel = Select::default()
			.options(
				RawFormat::ALL
					.into_iter()
					.map(|format| SelectOption::new(format.key().to_owned(), raw_label(format)))
					.collect(),
			)
			.placeholder(tr!("blocks.notebook.mixed"))
			.label(tr!("blocks.notebook.raw_format"))
			.sm(true);
		if let Raw::Format(f) = &props.raw {
			sel = sel.value(f.clone());
		}
		let mut cell_wrap = NodeId::default();
		let mut nb_wrap = NodeId::default();
		let cell_id = props.id.as_deref().unwrap_or_default();
		ui!(patch doc, root =>
			<div class="nb-pane nb-props" role="region" aria-label={tr!("blocks.notebook.properties")}>
				<div class="nb-pp-sec">
					<div class="nb-pp-h">{cell_title}</div>
					<div class="nb-pp-row">
						<span class="nb-pp-l">{tr!("blocks.notebook.type")}</span>
						<span class="nb-pp-v">{kind_text}</span>
					</div>
					<div class="nb-pp-row" class:off={props.id.is_none()}>
						<span class="nb-pp-l">{tr!("blocks.notebook.id")}</span>
						<span class="nb-pp-v nb-pp-id" title={cell_id}>{cell_id}</span>
					</div>
					<div class="nb-pp-row top">
						<span class="nb-pp-l">{tr!("blocks.notebook.tags_2")}</span>
						<div class="nb-pp-tags">
							<span class="nb-pp-chips">
								for (i, tag) in props.tags.iter().enumerate(), key = (i, tag.clone()) {
									<Chip class:nb-pp-tag={true}
										data-tag={tag.as_str()}
										on:action={|doc, node, _: &ChipAction| {
											if let Some(tag) = doc.attr(node, "data-tag").and_then(|v| v.text().map(String::from)) {
												doc.emit(node, PropertiesAction::RemoveTag(tag));
											}
											true
										}}
										props={Chip::default()
											.class("nb-tag")
											.label(tag)
											.dismissable(tr!("blocks.notebook.remove_tag_tag", tag = stencil_i18n::Arg::display(&tag)))}/>
								}
							</span>
							<input class="nb-pp-tag-f" placeholder={tr!("blocks.notebook.add_a_tag")}
								aria-label={tr!("blocks.notebook.add_a_tag")}
								spellcheck="false" autocomplete="off"
								on:keydown={|doc, ev| {
									if ev.key == Some(Key::Enter) {
										ev.prevent();
										ev.stop();
										let tags = typed_tags(doc.input_value(ev.current));
										doc.set_input_value(ev.current, "");
										if !tags.is_empty() {
											doc.emit(ev.current, PropertiesAction::AddTags(tags));
										}
									} else if ev.key == Some(Key::Escape) {
										ev.prevent();
										ev.stop();
										doc.emit(ev.current, PropertiesAction::FocusCells);
									}
								}}/>
						</div>
					</div>
					<div class="nb-pp-row" class:off={props.raw == Raw::Off}>
						<span class="nb-pp-l">{tr!("blocks.notebook.raw_format")}</span>
						<span class="nb-pp-v">
							<Select
								on:action={|doc, node, act: &SelectAction| {
									let SelectAction::Change(mime) = act;
									doc.emit(node, PropertiesAction::RawFormat(mime.clone()));
									true
								}}
								props={sel}/>
						</span>
					</div>
					<div class="nb-pp-stack" class:off={props.count != 1}>
						<span class="nb-pp-l">{tr!("blocks.notebook.metadata")}</span>
						<span class="nb-pp-slot">
							<div class="nb-pp-jsonbox">
								<div ref={&mut cell_wrap} class="nb-pp-json"
									class:bad={props.cell_err.is_some()}
									on:focusout={PropertiesAction::Apply(CELL_KEY)}/>
								<div class="nb-pp-err" role="alert">{props.cell_err.as_deref().unwrap_or("")}</div>
							</div>
						</span>
					</div>
					<div class="nb-pp-note" class:off={props.count == 1}>{tr!("blocks.notebook.select_a_single_cell_to_edit_its_metadata")}</div>
				</div>
				<div class="nb-pp-sec">
					<div class="nb-pp-h">{tr!("blocks.notebook.notebook")}</div>
					<div class="nb-pp-stack">
						<span class="nb-pp-l">{tr!("blocks.notebook.metadata")}</span>
						<span class="nb-pp-slot">
							<div class="nb-pp-jsonbox">
								<div ref={&mut nb_wrap} class="nb-pp-json"
									class:bad={props.nb_err.is_some()}
									on:focusout={PropertiesAction::Apply(NOTEBOOK_KEY)}/>
								<div class="nb-pp-err" role="alert">{props.nb_err.as_deref().unwrap_or("")}</div>
							</div>
						</span>
					</div>
				</div>
			</div>
		);
		if let Some(editors) = editors {
			*editors = (cell_wrap, nb_wrap);
		}
		*state = Some(props);
	}
}

/// The mounted pane.
pub struct Pane {
	/// `.nb-props` (`PropertiesPane` root).
	pub root:  NodeId,
	/// The cell metadata editor.
	cell_json: Editor,
	/// The notebook metadata editor.
	nb_json:   Editor,
}

/// Mounts a JSON editor (key `key`) into `wrap`.
fn mount_editor(
	doc: &mut UiDoc,
	wrap: NodeId,
	id: u64,
	key: u32,
	waker: &stencil_thread::Wake,
) -> Editor {
	let text_doc = Rc::new(RefCell::new(model::named_document("metadata.json", "{}", waker)));
	let code = Editor::view(doc, wrap, id, key, &text_doc);
	Editor {
		code,
		doc: text_doc,
		target: None,
		applied: Map::new(),
		error: None,
		block: id,
		key,
		waker: waker.clone(),
	}
}

/// Mounts the pane into `parent`.
pub fn mount(doc: &mut UiDoc, parent: NodeId, id: u64, waker: &stencil_thread::Wake) -> Pane {
	let initial = PropertiesProps {
		count:    0,
		kind:     None,
		id:       None,
		tags:     Vec::new(),
		raw:      Raw::Off,
		cell_err: None,
		nb_err:   None,
	};
	let mut slots = (NodeId::default(), NodeId::default());
	let root = doc.mount_component::<PropertiesPane>(parent, PropertiesMount {
		props:   initial,
		editors: Some(&mut slots),
	});
	doc.on_action::<PropertiesAction>(root, move |doc, act| {
		let act = act.clone();
		crate::view::defer(doc, move |app| match act {
			PropertiesAction::AddTags(tags) => add_tags(app, id, &tags),
			PropertiesAction::RemoveTag(tag) => remove_tag(app, id, &tag),
			PropertiesAction::RawFormat(mime) => set_raw_format(app, id, &mime),
			PropertiesAction::Apply(key) => {
				apply(app, id, key);
				app.render();
			},
			PropertiesAction::FocusCells => {
				if let Some(scroll) = app
					.stage
					.registered::<crate::view::notebook::NotebookView>(id)
					.map(|v| v.scroll(&app.ui))
				{
					app.ui.focus(scroll);
				}
			},
		});
		true
	});
	let (cell_wrap, nb_wrap) = slots;
	let cell_json = mount_editor(doc, cell_wrap, id, CELL_KEY, waker);
	let nb_json = mount_editor(doc, nb_wrap, id, NOTEBOOK_KEY, waker);
	Pane { root, cell_json, nb_json }
}

/// Selection properties of `model`.
fn selection_props(
	model: &model::Model,
) -> (usize, Option<CellKind>, Option<String>, Vec<String>, Raw) {
	let cells = &model.cells[model.selected()];
	let kind = cells
		.first()
		.map(|c| c.kind)
		.filter(|k| cells.iter().all(|c| c.kind == *k));
	let mut tags = cells.first().map_or_default(model::Cell::tags);
	for c in cells.iter().skip(1) {
		let theirs = c.tags();
		tags.retain(|t| theirs.contains(t));
	}
	let raw = if kind == Some(CellKind::Raw) {
		let formats: Vec<String> = cells.iter().map(raw_format).collect();
		formats
			.first()
			.filter(|f| formats.iter().all(|x| x == *f))
			.map_or(Raw::Mixed, |f| Raw::Format(f.clone()))
	} else {
		Raw::Off
	};
	(cells.len(), kind, (cells.len() == 1).then(|| cells[0].id.clone()), tags, raw)
}

/// A raw cell's `raw_mimetype` ("" none).
fn raw_format(cell: &model::Cell) -> String {
	cell
		.metadata
		.get("raw_mimetype")
		.and_then(Value::as_str)
		.unwrap_or_default()
		.to_owned()
}

/// Brings the pane up to date with block `view`'s selection.
pub fn sync(doc: &mut UiDoc, pane: &mut Pane, view: &NotebookView) {
	let Some(model) = &view.model else {
		return;
	};
	let (count, kind, cell_id, tags, raw) = selection_props(model);
	let active = model.get(model.selection.active);
	let cell_target = (count == 1).then_some(active).flatten();
	if let Some(cell) = cell_target {
		load(doc, &mut pane.cell_json, Target::Cell(cell.key), &cell.metadata);
	}
	load(doc, &mut pane.nb_json, Target::Notebook, &model.metadata);
	doc.patch_component::<PropertiesPane>(pane.root, PropertiesMount {
		props:   PropertiesProps {
			count,
			kind,
			id: cell_id,
			tags,
			raw,
			cell_err: pane.cell_json.error.clone(),
			nb_err: pane.nb_json.error.clone(),
		},
		editors: None,
	});
}

/// Loads `metadata` into editor `e` when it edits something else now, or
/// its target changed elsewhere (an undo, a tag) while it holds no
/// unapplied error; never while focused.
fn load(doc: &mut UiDoc, e: &mut Editor, target: Target, metadata: &Map<String, Value>) {
	if e.code.view(doc).is_some_and(|v| v.focused(doc)) {
		return;
	}
	let moved = e.target != Some(target);
	if !moved && (e.applied == *metadata || e.error.is_some()) {
		return;
	}
	e.target = Some(target);
	e.applied.clone_from(metadata);
	e.error = None;
	let text = pretty(metadata);
	if e.doc.borrow().text != text.as_str() {
		e.reload(doc, &text);
	}
}

/// Applies editor `key`'s JSON of block `id` when it parses (an undoable
/// operation, dirtying the notebook), else shows why not.
fn apply(app: &mut Tern, id: u64, key: u32) {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	else {
		return;
	};
	let NotebookView { model: Some(model), sheets, .. } = view else {
		return;
	};
	let Some(pane) = sheets.properties.as_mut() else {
		return;
	};
	let e = if key == CELL_KEY {
		&mut pane.cell_json
	} else {
		&mut pane.nb_json
	};
	let text = e.doc.borrow().text.to_string();
	let map = match parse_metadata(&text) {
		Ok(map) => map,
		Err(err) => {
			e.error = Some(err);
			return;
		},
	};
	e.error = None;
	match e.target {
		Some(Target::Cell(cell)) => {
			if let Some(index) = model.index(cell)
				&& model.cells[index].metadata != map
			{
				model.rewrite(index..index + 1, |_, c| c.metadata.clone_from(&map));
			}
		},
		Some(Target::Notebook) => {
			model.set_metadata(map.clone());
		},
		None => return,
	}
	e.applied = map;
}

/// Whether one of block `id`'s JSON editors has focus (⌘⏎ applies).
pub fn json_focused(app: &Tern, id: u64) -> bool {
	app.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| v.sheets.properties.as_ref())
		.is_some_and(|p| {
			p.cell_json
				.code
				.view(&app.ui)
				.is_some_and(|v| v.focused(&app.ui))
				|| p
					.nb_json
					.code
					.view(&app.ui)
					.is_some_and(|v| v.focused(&app.ui))
		})
}

/// ⌘⏎ in a JSON editor of block `id`: applies it.
pub fn apply_focused(app: &mut Tern, id: u64) {
	let focused = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| v.sheets.properties.as_ref())
		.and_then(|p| {
			if p
				.cell_json
				.code
				.view(&app.ui)
				.is_some_and(|v| v.focused(&app.ui))
			{
				Some(CELL_KEY)
			} else if p
				.nb_json
				.code
				.view(&app.ui)
				.is_some_and(|v| v.focused(&app.ui))
			{
				Some(NOTEBOOK_KEY)
			} else {
				None
			}
		});
	if let Some(key) = focused {
		apply(app, id, key);
	}
}

impl Pane {
	/// Every frame: the JSON editors (highlighting, caret); whether frames
	/// are still needed.
	pub fn tick(&mut self, doc: &mut UiDoc, now: f64, window: bool) -> bool {
		let a = self.cell_json.code.tick(doc, now, window);
		let b = self.nb_json.code.tick(doc, now, window);
		a || b
	}

	/// The sheet scrolled: the editors fill what shows.
	pub fn page_scrolled(&mut self, doc: &mut UiDoc) {
		{
			let cell_doc = self.cell_json.doc.borrow();
			self
				.cell_json
				.code
				.with_view(doc, |ui, v| v.page_scrolled(ui, &cell_doc));
		}
		let nb_doc = self.nb_json.doc.borrow();
		self
			.nb_json
			.code
			.with_view(doc, |ui, v| v.page_scrolled(ui, &nb_doc));
	}
}

/// Changes the selected cells' metadata through `edit` (one undoable
/// operation).
fn edit_selected(app: &mut Tern, id: u64, edit: impl Fn(&mut Map<String, Value>)) {
	let Some(model) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| v.model.as_mut())
	else {
		return;
	};
	let range = model.selected();
	let changes = model.cells[range.clone()].iter().any(|c| {
		let mut m = c.metadata.clone();
		edit(&mut m);
		m != c.metadata
	});
	if changes {
		model.rewrite(range, |_, cell| edit(&mut cell.metadata));
	}
	app.render();
}

/// `tags` join every selected cell's (a tag it has stays once).
pub(super) fn add_tags(app: &mut Tern, id: u64, tags: &[String]) {
	if tags.is_empty() {
		return;
	}
	edit_selected(app, id, |meta| {
		let list = meta
			.entry("tags")
			.or_insert_with(|| Value::Array(Vec::new()));
		if !list.is_array() {
			*list = Value::Array(Vec::new());
		}
		if let Value::Array(list) = list {
			for tag in tags {
				if !list.iter().any(|t| t.as_str() == Some(tag)) {
					list.push(Value::String(tag.clone()));
				}
			}
		}
	});
}

/// A chip's ×: `tag` leaves every selected cell (an empty list goes).
pub(super) fn remove_tag(app: &mut Tern, id: u64, tag: &str) {
	edit_selected(app, id, |meta| {
		if let Some(Value::Array(list)) = meta.get_mut("tags") {
			list.retain(|t| t.as_str() != Some(tag));
			if list.is_empty() {
				meta.remove("tags");
			}
		}
	});
}

/// The raw format select: the selected raw cells' `raw_mimetype` ("" none).
fn set_raw_format(app: &mut Tern, id: u64, mime: &str) {
	edit_selected(app, id, |meta| {
		if mime.is_empty() {
			meta.remove("raw_mimetype");
		} else {
			meta.insert(String::from("raw_mimetype"), Value::String(mime.to_owned()));
		}
	});
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn metadata_must_be_a_json_object() {
		assert_eq!(parse_metadata("{\"a\": [1, 2]}").map(|m| m.len()), Ok(1));
		assert_eq!(parse_metadata("  \n").map(|m| m.len()), Ok(0), "empty text clears it");
		assert!(parse_metadata("[1]").is_err());
		let err = parse_metadata("{\n  \"a\": 1,\n}").expect_err("trailing comma");
		assert!(err.contains("line 3"), "{err}");
	}

	#[test]
	fn typed_tags_split_at_commas_and_spaces() {
		assert_eq!(typed_tags(" a, b  c,,"), ["a", "b", "c"]);
		assert!(typed_tags(" , ").is_empty());
	}
}
