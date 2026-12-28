//! The outline's event handlers: keys, pointer, the inline editor, the
//! filter, the context menu, and the edits they make.
//!
//! | Keys | Does |
//! |---|---|
//! | ↑ ↓, Home End, Page Up/Down | move the selection |
//! | ← → | fold / go to the parent; unfold / go to the first child |
//! | ⏎ | edit the value (toggles a boolean, opens the enum picker) |
//! | typing | starts editing the value with what was typed |
//! | ⇥ ⇧⇥ (editing) | commit and edit the next / previous value |
//! | Esc (editing) | cancel |
//! | ⌘⏎ (multiline editor) | save; plain ⏎ inserts a line break |
//! | F2 | rename the key |
//! | ⌘↑ ⌘↓ | move the entry among its siblings |
//! | ⌘D | duplicate |
//! | ⌫ | delete |
//! | ⌥⏎ | edit the comment above |
//! | ⌘⏎ | insert a sibling after (shape from its siblings) |
//! | ⇧⌘C | copy the path |
//! | ⌘C / ⌘V | copy the value as JSON / paste JSON as a value or sibling |
//! | ⌘. | apply the schema's fix |
//! | ⇧F10, the menu key | the context menu |

use std::{rc::Rc, sync::Arc};

use serde_json::{Map as JsonMap, Value as Json};
use stencil_code::{CodePolicy, Mode};
use stencil_data::{Format, NodeId, Seg, Tree, Value, schema::Fix};
use stencil_i18n::tr;
use stencil_textbuf::{ChangeSet, EditKind, Rope};
use stencil_ui::{
	BeforeInput, Document, EditCommand, Event, EventKind, Key, NodeId as El, PointerButton, Tag,
};

use super::{
	Drag, EditStart, Editing, Like, OutlineView, PopValue, Target,
	model::{self, Kind, Row, Typed},
	ops::{self, Step, Val},
	outline,
};
use crate::{
	data::DataHandle,
	host::{EditorAction, FileHandle, PopupItem, apply_edit, open_popup},
};

/// Edits to make and the path to select after them.
type Edit = (Vec<Step>, Option<Vec<Seg>>);

/// A row's action part: its `data-act` and `data-n`.
type Part = (String, usize);

/// The elements handlers are wired to.
pub(super) struct Nodes {
	pub root:      El,
	pub list:      El,
	pub find_in:   El,
	pub find_x:    El,
	pub edit_in:   El,
	pub pop:       El,
	pub pop_link:  El,
	pub ribbon_go: El,
	pub card_go:   El,
}

/// Wires the outline's listeners (one set per element; rows delegate to
/// the list).
pub(super) fn wire(doc: &mut Document, n: &Nodes) {
	let root = n.root;
	doc.on(n.root, EventKind::KeyDown, move |doc, ev| keydown(doc, root, ev));
	doc.on(n.root, EventKind::BeforeInput, move |doc, ev| before_input(doc, root, ev));
	doc.on(n.root, EventKind::PointerUp, move |doc, ev| drag_end(doc, root, ev));
	doc.on(n.list, EventKind::PointerDown, move |doc, ev| pointer_down(doc, root, ev));
	doc.on(n.list, EventKind::Click, move |doc, ev| click(doc, root, ev));
	doc.on(n.list, EventKind::DblClick, move |doc, ev| double(doc, root, ev));
	doc.on(n.list, EventKind::PointerMove, move |doc, ev| drag_move(doc, root, ev));
	doc.on(n.find_in, EventKind::Input, move |doc, _| filtered(doc, root));
	doc.on(n.find_in, EventKind::KeyDown, move |doc, ev| find_key(doc, root, ev));
	doc.on(n.find_x, EventKind::Click, move |doc, _| close_find(doc, root));
	doc.on(n.edit_in, EventKind::KeyDown, move |doc, ev| edit_key(doc, root, ev));
	doc.on(n.edit_in, EventKind::Input, move |doc, _| edit_input(doc, root));
	doc.on(n.edit_in, EventKind::Blur, move |doc, _| {
		if outline(doc, root, |_, o| o.editing.as_ref().is_some_and(|e| e.expanded.is_none()))
			== Some(true)
		{
			commit(doc, root, None, false);
		}
	});
	doc.on(n.pop, EventKind::PointerDown, move |doc, ev| pop_press(doc, root, ev));
	doc.on(n.pop_link, EventKind::Click, move |doc, ev| {
		let url = doc
			.attr(ev.current, "data-url")
			.and_then(|v| v.text().map(|t| t.into_owned()));
		if let Some(url) = url {
			doc.emit(root, EditorAction::OpenUrl(url));
		}
	});
	doc.on(n.ribbon_go, EventKind::Click, move |doc, _| go_error(doc, root));
	doc.on(n.card_go, EventKind::Click, move |doc, _| go_error(doc, root));
}

/// Mounts row `i` (the virtual container's builder).
pub(super) fn mount_row(doc: &mut Document, root: El, i: usize) -> El {
	outline(doc, root, |doc, o| o.row_el(doc, i)).unwrap_or_else(|| doc.create(Tag::Div))
}

/// Takes row `i`'s element back (the virtual container's releaser).
pub(super) fn unmount_row(doc: &mut Document, root: El, i: usize, el: El) {
	if outline(doc, root, |_, o| o.release(i, el)).is_none() {
		doc.remove(el);
	}
}

/// What a key or menu item does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Act {
	Step(isize),
	First,
	Last,
	Left,
	Right,
	Activate,
	Rename,
	Insert,
	Duplicate,
	MoveBy(isize),
	Delete,
	Comment,
	CopyPath,
	CopyValue,
	Fix,
	Find,
	Escape,
	Menu,
}

/// Keys on the rows (see the module docs).
fn keydown(doc: &mut Document, root: El, ev: &mut Event) {
	if ev.target != ev.current {
		return;
	}
	let Some(press) = ev.key_press() else {
		return;
	};
	let keeps = doc
		.context::<CodePolicy>(root)
		.and_then(|p| p.keeps.as_ref().map(Rc::clone));
	if keeps.is_some_and(|f| f(doc, root, &press)) {
		return;
	}
	let m = press.mods;
	let (cmd, shift, alt) = (m.primary, m.shift, m.alt);
	let act = match press.key.lowercase() {
		Key::Up if cmd => Act::MoveBy(-1),
		Key::Down if cmd => Act::MoveBy(1),
		Key::Up => Act::Step(-1),
		Key::Down => Act::Step(1),
		Key::PageUp => Act::Step(-12),
		Key::PageDown => Act::Step(12),
		Key::Home => Act::First,
		Key::End => Act::Last,
		Key::Left if !cmd => Act::Left,
		Key::Right if !cmd => Act::Right,
		Key::Enter if cmd => Act::Insert,
		Key::Enter if alt => Act::Comment,
		Key::Enter if !shift => Act::Activate,
		Key::Space if !cmd => Act::Activate,
		Key::F(2) => Act::Rename,
		Key::F(10) if shift => Act::Menu,
		Key::Other(stencil_ui::Code::ContextMenu) => Act::Menu,
		Key::Char('d') if cmd && !shift && !alt => Act::Duplicate,
		Key::Char('c') if cmd && shift && !alt => Act::CopyPath,
		Key::Char('.') if cmd => Act::Fix,
		Key::Char('f') if cmd && !shift && !alt => Act::Find,
		Key::Backspace | Key::Delete if !cmd => Act::Delete,
		Key::Escape => Act::Escape,
		_ => return,
	};
	if act == Act::Escape
		&& outline(doc, root, |_, o| !o.query.is_empty() || o.drag.is_some()) != Some(true)
	{
		return;
	}
	ev.prevent();
	ev.stop();
	act_on(doc, root, act);
}

/// Typed text, Copy and Paste on the rows.
fn before_input(doc: &mut Document, root: El, ev: &mut Event) {
	if ev.target != ev.current {
		return;
	}
	let Some(input) = ev.before_input.clone() else {
		return;
	};
	match input {
		BeforeInput::Insert(text) => {
			ev.prevent();
			if text.chars().any(|c| !c.is_control()) && text != " " {
				type_to_edit(doc, root, &text);
			}
		},
		BeforeInput::Paste(text) => {
			ev.prevent();
			paste(doc, root, &text);
		},
		BeforeInput::Command(EditCommand::Copy) => {
			ev.prevent();
			act_on(doc, root, Act::CopyValue);
		},
		BeforeInput::Command(EditCommand::Cut) => {
			ev.prevent();
			act_on(doc, root, Act::CopyValue);
			act_on(doc, root, Act::Delete);
		},
		BeforeInput::Command(EditCommand::SelectAll) | BeforeInput::Preedit { .. } => ev.prevent(),
		_ => {},
	}
}

/// The selected row.
fn selected(o: &OutlineView) -> Option<(usize, Row)> {
	let i = o.sel?;
	Some((i, *o.rows.rows.get(i)?))
}

/// Path, parent path and index among the parent's children of `id`.
fn place(tree: &Tree, id: NodeId) -> Option<(Vec<Seg>, Vec<Seg>, usize)> {
	let parent = tree.node(id).parent?;
	let index = tree.node(parent).children.iter().position(|&c| c == id)?;
	Some((tree.path(id), tree.path(parent), index))
}

/// Carries out `act` on the selection.
pub(super) fn act_on(doc: &mut Document, root: El, act: Act) {
	let mut edit: Option<Edit> = None;
	let mut after: Option<Target> = None;
	let handled = outline(doc, root, |doc, o| {
		let Some(shown) = o.shown.clone() else {
			return false;
		};
		let tree = &*shown.tree;
		let sel = selected(o);
		let node = sel.and_then(|(_, r)| match r.kind {
			Kind::Entry { node } if node != NodeId::ROOT => Some(node),
			Kind::GridRow { item, .. } => Some(item),
			_ => None,
		});
		let editable = !o.read_only && o.error.is_none();
		match act {
			Act::Step(by) => {
				let n = o.rows.rows.len();
				if n == 0 {
					return false;
				}
				let from = sel.map_or(if by > 0 { -1 } else { n as isize }, |(i, _)| i as isize);
				let mut to = (from + by).clamp(0, n as isize - 1) as usize;
				let dir = by.signum();
				while !model::selectable(&o.rows.rows[to]) {
					let next = to as isize + dir;
					if next < 0 || next >= n as isize {
						to = o.selectable_near(to);
						break;
					}
					to = next as usize;
				}
				o.select(doc, Some(to), true);
			},
			Act::First => {
				let to = o.rows.rows.iter().position(model::selectable);
				o.select(doc, to, true);
			},
			Act::Last => {
				let to = o.rows.rows.iter().rposition(model::selectable);
				o.select(doc, to, true);
			},
			Act::Left | Act::Right => {
				let Some((i, row)) = sel else {
					return false;
				};
				let foldable = matches!(row.kind, Kind::Entry { node } if tree.node(node).value.is_container()
					&& model::shape(tree, node) != model::Shape::Chips);
				let open =
					foldable && (o.unfold_matches() || o.folds.open(row.hash, row.depth as usize, tree));
				match act {
					Act::Left if open && !o.unfold_matches() => {
						o.folds.set(row.hash, row.depth as usize, tree, false);
						o.relayout(doc);
					},
					Act::Left => {
						let parent = (0..i).rev().find(|&k| {
							o.rows.rows[k].depth < row.depth && model::selectable(&o.rows.rows[k])
						});
						if parent.is_some() {
							o.select(doc, parent, true);
						}
					},
					Act::Right if foldable && !open => {
						o.folds.set(row.hash, row.depth as usize, tree, true);
						o.relayout(doc);
					},
					_ => {
						if open
							&& let Some(next) = o.rows.rows.get(i + 1)
							&& next.depth > row.depth
						{
							let to = o.selectable_near(i + 1);
							o.select(doc, Some(to), true);
						}
					},
				}
			},
			Act::Activate => {
				let Some((i, row)) = sel else {
					return false;
				};
				match row.kind {
					Kind::Entry { node } => match &tree.node(node).value {
						Value::Bool(b) if editable => {
							edit = Some((
								vec![Step::Set {
									at:    tree.path(node),
									value: Val::Typed(Typed::Bool(!b)),
								}],
								Some(tree.path(node)),
							));
						},
						v if v.is_container() => {
							if model::shape(tree, node) == model::Shape::Chips {
								o.begin(doc, Target::Chip { list: tree.path(node), index: None }, None);
							} else if !o.unfold_matches() {
								let open = o.folds.open(row.hash, row.depth as usize, tree);
								o.folds.set(row.hash, row.depth as usize, tree, !open);
								o.relayout(doc);
							}
						},
						_ => o.begin(doc, Target::Value(tree.path(node)), None),
					},
					Kind::GridRow { item, .. } => {
						o.begin(doc, Target::Cell { item: tree.path(item), column: 0 }, None);
					},
					Kind::GridAdd { list } if editable => {
						let (steps, select, then) = new_record(tree, list);
						edit = Some((steps, select));
						after = then;
					},
					Kind::AddOption { map, .. } => o.begin(doc, Target::AddOption(tree.path(map)), None),
					Kind::Inherited { index } => o.begin(doc, Target::Inherited(index as usize), None),
					_ => {},
				}
				let _ = i;
			},
			Act::Rename => {
				if let Some(n) = node
					&& tree.node(n).key.is_some()
				{
					o.begin(doc, Target::Key(tree.path(n)), None);
				}
			},
			Act::Insert if editable => {
				let (steps, then) = insert_after(o, tree);
				if let Some(t) = then {
					o.begin(doc, t, None);
				}
				if let Some(steps) = steps {
					edit = Some(steps);
				}
			},
			Act::Duplicate if editable => {
				if let Some(n) = node
					&& let Some((_, parent, k)) = place(tree, n)
				{
					let value = Val::Json(tree.to_json(n));
					let pid = tree.node(n).parent.unwrap_or(NodeId::ROOT);
					let key = tree
						.node(n)
						.name()
						.map(|name| model::copy_key(name, &|k: &str| tree.child(pid, k).is_some()));
					let mut select = parent.clone();
					select.push(key.clone().map_or(Seg::Index(k + 1), Seg::Key));
					edit = Some((vec![Step::Insert { parent, index: k + 1, key, value }], Some(select)));
				}
			},
			Act::MoveBy(by) if editable => {
				if let Some(n) = node
					&& let Some((path, parent, k)) = place(tree, n)
				{
					let len = tree
						.node(tree.node(n).parent.unwrap_or(NodeId::ROOT))
						.children
						.len();
					let to = if by < 0 {
						k.checked_sub(1)
					} else {
						(k + 1 < len).then_some(k + 2)
					};
					if let Some(index) = to {
						let mut select = parent;
						select.push(match tree.node(n).name() {
							Some(name) => Seg::key(name),
							None => Seg::Index(if by < 0 { k - 1 } else { k + 1 }),
						});
						edit = Some((vec![Step::Move { at: path, index }], Some(select)));
					}
				}
			},
			Act::Delete if editable => {
				if let Some(n) = node {
					o.sel_hash = None;
					edit = Some((vec![Step::Remove { at: tree.path(n) }], None));
				}
			},
			Act::Comment if editable => {
				if let Some(n) = node {
					o.begin(doc, Target::Comment(tree.path(n)), None);
				}
			},
			Act::CopyPath => {
				if let Some(path) = sel.and_then(|(_, r)| o.row_path(&r)) {
					doc.copy(model::dotted(&path));
				}
			},
			Act::CopyValue => {
				let value = match sel.map(|(_, r)| r.kind) {
					Some(Kind::Inherited { index }) => {
						o.extends.get(index as usize).map(|i| match &i.value {
							Value::Str(s) => Json::String(s.clone()),
							_ => serde_json::from_str(&i.literal).unwrap_or(Json::Null),
						})
					},
					Some(Kind::Entry { node } | Kind::GridRow { item: node, .. }) => {
						Some(tree.to_json(node))
					},
					_ => None,
				};
				if let Some(v) = value {
					let text = if v.is_object() || v.is_array() {
						serde_json::to_string_pretty(&v).unwrap_or_default()
					} else {
						v.to_string()
					};
					doc.copy(text);
				}
			},
			Act::Fix if editable => {
				if let Some((_, row)) = sel
					&& let Some(n) = model::node_of(&row)
				{
					let fix = o.schema.problems(row.hash).find_map(|p| p.fix.clone());
					match fix {
						Some(Fix::Rename(to)) => {
							let path = tree.path(n);
							let mut select = path.clone();
							select.pop();
							select.push(Seg::key(to.clone()));
							edit = Some((vec![Step::Rename { at: path, key: to }], Some(select)));
						},
						Some(Fix::Value(v)) => {
							edit = Some((
								vec![Step::Set { at: tree.path(n), value: Val::Json(v) }],
								Some(tree.path(n)),
							));
						},
						None => {},
					}
				}
			},
			Act::Find => o.open_find(doc),
			Act::Escape => {
				if o.drag.take().is_some() {
					doc.remove_class(o.root, "dragging");
					doc.set_attr(o.drop, "hidden", true);
				} else {
					close_find_in(doc, o);
				}
			},
			Act::Menu => {},
			Act::Insert | Act::Duplicate | Act::MoveBy(_) | Act::Delete | Act::Comment | Act::Fix => {
			},
		}
		true
	});
	if handled != Some(true) {
		return;
	}
	if act == Act::Menu {
		let at = outline(doc, root, |doc, o| {
			let i = o.sel?;
			let el = o.mounted.iter().find(|(k, _)| *k == i).map(|&(_, e)| e)?;
			let r = doc.rect(el).raw();
			Some((r.x + 40.0, r.y + r.h, el))
		})
		.flatten();
		if let Some((x, y, el)) = at {
			menu(doc, root, x, y, el);
		}
		return;
	}
	if let Some((steps, select)) = edit {
		let _ = apply(doc, root, &steps, select);
		if let Some(t) = after {
			outline(doc, root, |doc, o| {
				o.pending = Some(t.clone());
				if o
					.shown
					.as_ref()
					.is_some_and(|s| s.tree.find(target_path(&t)).is_some())
				{
					o.pending = None;
					o.begin(doc, t, None);
				}
			});
		}
	}
	doc.emit(root, EditorAction::SelectionChanged);
}

/// The path a target's row is found by.
fn target_path(t: &Target) -> &[Seg] {
	match t {
		Target::Value(p) | Target::Key(p) | Target::Comment(p) | Target::AddOption(p) => p,
		Target::Cell { item, .. } => item,
		Target::Chip { list, .. } => list,
		Target::NewKey { parent, .. } | Target::NewValue { parent, .. } => parent,
		Target::Inherited(_) => &[],
	}
}

/// ⌘⏎: a sibling after the selection, shaped like it (steps to apply,
/// or an edit to start for its key or value).
fn insert_after(o: &OutlineView, tree: &Tree) -> (Option<Edit>, Option<Target>) {
	let row = selected(o).map(|(_, r)| r);
	let (parent, index, like_node) = match row.map(|r| r.kind) {
		Some(Kind::Entry { node }) if node != NodeId::ROOT => {
			let p = tree.node(node).parent.unwrap_or(NodeId::ROOT);
			let k = tree
				.node(p)
				.children
				.iter()
				.position(|&c| c == node)
				.unwrap_or(0);
			(p, k + 1, Some(node))
		},
		Some(Kind::GridRow { list, item }) => {
			let k = tree
				.node(list)
				.children
				.iter()
				.position(|&c| c == item)
				.unwrap_or(0);
			let (steps, select, then) = new_record_at(tree, list, k + 1);
			let _ = then;
			return (Some((steps, select)), None);
		},
		Some(Kind::GridAdd { list } | Kind::GridHead { list }) => {
			let (steps, select, _) = new_record(tree, list);
			return (Some((steps, select)), None);
		},
		Some(Kind::AddOption { map, .. }) => return (None, Some(Target::AddOption(tree.path(map)))),
		Some(Kind::Inherited { index }) => return (None, Some(Target::Inherited(index as usize))),
		_ => {
			let root = tree.root();
			if !root.value.is_container() {
				return (None, None);
			}
			(NodeId::ROOT, root.children.len(), root.children.last().copied())
		},
	};
	let like = match like_node.map(|n| &tree.node(n).value) {
		Some(Value::Map) => Like::Map,
		Some(Value::List) => Like::List,
		other => Like::Scalar(other.cloned()),
	};
	let parent_path = tree.path(parent);
	if tree.node(parent).value == Value::Map {
		return (None, Some(Target::NewKey { parent: parent_path, index, like }));
	}
	let mut select = parent_path.clone();
	select.push(Seg::Index(index));
	match like {
		Like::Map => {
			let value = like_node.map_or(Val::Map, |n| template(tree, n).map_or(Val::Map, Val::Json));
			(
				Some((
					vec![Step::Insert { parent: parent_path, index, key: None, value }],
					Some(select),
				)),
				None,
			)
		},
		Like::List => (
			Some((
				vec![Step::Insert { parent: parent_path, index, key: None, value: Val::List }],
				Some(select),
			)),
			None,
		),
		Like::Scalar(like) => {
			(None, Some(Target::NewValue { parent: parent_path, index, key: None, like }))
		},
	}
}

/// An empty record shaped like map `like` when it holds scalars only
/// (a grid's new row): strings empty, numbers 0, booleans false.
fn template(tree: &Tree, like: NodeId) -> Option<Json> {
	let node = tree.node(like);
	if node.children.is_empty()
		|| node
			.children
			.iter()
			.any(|&c| tree.node(c).value.is_container())
	{
		return None;
	}
	let mut map = JsonMap::new();
	for &c in &node.children {
		let value = match tree.node(c).value {
			Value::Int(_) => Json::from(0),
			Value::Float(_) | Value::Number(_) => Json::from(0.0),
			Value::Bool(_) => Json::Bool(false),
			Value::Null => Json::Null,
			_ => Json::String(String::new()),
		};
		map.insert(tree.node(c).name().unwrap_or_default().to_owned(), value);
	}
	Some(Json::Object(map))
}

/// A new record at the end of grid `list`, then its first cell's edit.
fn new_record(tree: &Tree, list: NodeId) -> (Vec<Step>, Option<Vec<Seg>>, Option<Target>) {
	new_record_at(tree, list, tree.node(list).children.len())
}

/// A new record at `index` of grid `list`, then its first cell's edit.
fn new_record_at(
	tree: &Tree,
	list: NodeId,
	index: usize,
) -> (Vec<Step>, Option<Vec<Seg>>, Option<Target>) {
	let like = tree.node(list).children.first().copied();
	let value = like
		.and_then(|n| template(tree, n))
		.map_or(Val::Map, Val::Json);
	let parent = tree.path(list);
	let mut item = parent.clone();
	item.push(Seg::Index(index));
	let then = Target::Cell { item: item.clone(), column: 0 };
	(vec![Step::Insert { parent, index, key: None, value }], Some(item), Some(then))
}

/// Returns the outline's current tree and text from its backing document,
/// falling back to the shown snapshot when mounted standalone.
fn current_tree_text(doc: &mut Document, root: El) -> Option<(Arc<Tree>, Arc<str>)> {
	if let (Some(file_root), Some(data_root)) =
		(doc.closest(root, ".ed"), doc.closest(root, ".ed-data"))
		&& let Some(res) = FileHandle::from_root(file_root)
			.with(doc, |doc, _, text_doc| {
				let text_doc = text_doc?;
				DataHandle::from_root(data_root).with(doc, |_, data| data.current(text_doc))
			})
			.flatten()
	{
		return Some(res);
	}
	outline(doc, root, |_, o| {
		let s = o.shown.as_ref()?;
		Some((Arc::clone(&s.tree), Arc::clone(&s.text)))
	})
	.flatten()
}

/// Applies `steps` to `root`'s text as one undoable edit, selecting
/// `select` after; an error shows in the foot. True when the text
/// changed.
fn apply(
	doc: &mut Document,
	root: El,
	steps: &[Step],
	select: Option<Vec<Seg>>,
) -> Result<bool, String> {
	let (Some(file_root), Some(data_root)) =
		(doc.closest(root, ".ed"), doc.closest(root, ".ed-data"))
	else {
		return Ok(false);
	};
	let prep = FileHandle::from_root(file_root)
		.with(doc, |doc, _, text_doc| {
			let text_doc = text_doc?;
			let len = text_doc.text.len();
			let read_only = text_doc.meta.read_only.clone();
			let (tree, text) =
				DataHandle::from_root(data_root).with(doc, |_, data| data.current(text_doc))?;
			let result = match &read_only {
				Some(reason) => Err(reason.clone()),
				None => ops::run(&tree, &text, steps).map_err(|e| e.to_string()),
			};
			outline(doc, root, |doc, o| match result {
				Err(msg) => {
					tracing::debug!(%msg, "outline edit refused");
					o.status = Some(msg.clone());
					o.foot(doc);
					Err(msg)
				},
				Ok(splices) => {
					if let Some(path) = &select {
						o.sel_hash = Some(model::path_hash(path));
					}
					Ok((len, splices))
				},
			})
		})
		.flatten();
	let (len, splices) = match prep {
		None => return Ok(false),
		Some(Err(msg)) => return Err(msg),
		Some(Ok(v)) => v,
	};
	if splices.is_empty() {
		return Ok(false);
	}
	let edits = splices
		.into_iter()
		.map(|s| (s.range, Arc::<str>::from(s.text)));
	let changes = match ChangeSet::from_edits(len, edits) {
		Ok(c) => c,
		Err(error) => {
			tracing::warn!(?error, "outline splices out of order");
			return Err(error.to_string());
		},
	};
	tracing::debug!(steps = steps.len(), "outline edit");
	apply_edit(doc, file_root, changes, EditKind::Other);
	FileHandle::from_root(file_root).with(doc, |doc, _, text_doc| {
		if let Some(text_doc) = text_doc {
			DataHandle::from_root(data_root).with(doc, |doc, data| data.resync(doc, text_doc));
		}
	});
	Ok(true)
}

/// Typing on a row starts editing its value with what was typed.
fn type_to_edit(doc: &mut Document, root: El, typed: &str) {
	outline(doc, root, |doc, o| {
		let Some(shown) = o.shown.clone() else {
			return;
		};
		let tree = &*shown.tree;
		let target = match selected(o).map(|(_, r)| r.kind) {
			Some(Kind::Entry { node }) => match &tree.node(node).value {
				Value::Map | Value::List if model::shape(tree, node) == model::Shape::Chips => {
					Target::Chip { list: tree.path(node), index: None }
				},
				v if v.is_container() => return,
				_ => Target::Value(tree.path(node)),
			},
			Some(Kind::GridRow { item, .. }) => Target::Cell { item: tree.path(item), column: 0 },
			Some(Kind::Inherited { index }) => Target::Inherited(index as usize),
			Some(Kind::AddOption { map, .. }) => Target::AddOption(tree.path(map)),
			_ => return,
		};
		o.begin(doc, target, Some(typed));
	});
}

/// ⌘V: pasted JSON (else text as a string) as the selected value, or as
/// siblings after it (a list item; an object's members beside a member).
fn paste(doc: &mut Document, root: El, text: &str) {
	let plan = outline(doc, root, |_, o| {
		if o.read_only || o.error.is_some() {
			return None;
		}
		let shown = o.shown.clone()?;
		let tree = &*shown.tree;
		let json = serde_json::from_str::<Json>(text.trim())
			.unwrap_or_else(|_| Json::String(text.trim_end_matches(['\n', '\r']).to_owned()));
		let (parent, index, member) = match selected(o).map(|(_, r)| r.kind) {
			Some(Kind::Entry { node } | Kind::GridRow { item: node, .. }) if node != NodeId::ROOT => {
				let p = tree.node(node).parent.unwrap_or(NodeId::ROOT);
				let k = tree
					.node(p)
					.children
					.iter()
					.position(|&c| c == node)
					.unwrap_or(0);
				(p, k + 1, Some(node))
			},
			_ => (NodeId::ROOT, tree.root().children.len(), None),
		};
		let ppath = tree.path(parent);
		match (&tree.node(parent).value, json) {
			(Value::List, json) => {
				let mut select = ppath.clone();
				select.push(Seg::Index(index));
				Some((
					vec![Step::Insert { parent: ppath, index, key: None, value: Val::Json(json) }],
					Some(select),
				))
			},
			(Value::Map, Json::Object(members)) => {
				let mut steps = Vec::new();
				let mut at = index;
				let mut first = None;
				for (key, value) in members {
					let mut path = ppath.clone();
					path.push(Seg::key(key.clone()));
					first.get_or_insert_with(|| path.clone());
					if tree.child(parent, &key).is_some() {
						steps.push(Step::Set { at: path, value: Val::Json(value) });
					} else {
						steps.push(Step::Insert {
							parent: ppath.clone(),
							index:  at,
							key:    Some(key),
							value:  Val::Json(value),
						});
						at += 1;
					}
				}
				Some((steps, first))
			},
			(Value::Map, json) => member.map(|m| {
				(vec![Step::Set { at: tree.path(m), value: Val::Json(json) }], Some(tree.path(m)))
			}),
			_ => None,
		}
	})
	.flatten();
	if let Some((steps, select)) = plan {
		let _ = apply(doc, root, &steps, select);
	}
}

/// Finds the row and the action part under event target `target`.
fn hit(doc: &Document, target: El) -> Option<(El, usize, Option<Part>)> {
	let mut act = None;
	for el in doc.inclusive_ancestors(target) {
		if act.is_none()
			&& let Some(a) = doc
				.attr(el, "data-act")
				.and_then(|v| v.text().map(|t| t.into_owned()))
		{
			let n = match doc.attr(el, "data-n") {
				Some(stencil_ui::AttrValue::Num(n)) => *n as usize,
				_ => 0,
			};
			act = Some((a, n));
		}
		if doc.has_class(el, "ed-dt-row") {
			let i = match doc.attr(el, "data-row") {
				Some(stencil_ui::AttrValue::Num(n)) => *n as usize,
				_ => return None,
			};
			return Some((el, i, act));
		}
	}
	None
}

/// A press on a row selects it (the secondary button opens the menu, the
/// grip starts a drag).
fn pointer_down(doc: &mut Document, root: El, ev: &mut Event) {
	let Some(menu_at) = outline(doc, root, |doc, o| {
		let (el, i, act) = hit(doc, ev.target)?;
		let row = o.rows.rows.get(i).copied()?;
		if model::selectable(&row) {
			o.select(doc, Some(i), false);
		}
		if o.editing.is_none() {
			doc.focus(o.root);
		}
		if ev.button == PointerButton::Secondary {
			ev.prevent();
			Some(Some((ev.x, ev.y, el)))
		} else {
			if act.as_ref().is_some_and(|(a, _)| a == "grip") && !o.read_only && o.error.is_none() {
				ev.prevent();
				o.drag = Some(Drag { row: i, target: None });
				doc.add_class(o.root, "dragging");
			}
			Some(None)
		}
	})
	.flatten() else {
		return;
	};
	doc.emit(root, EditorAction::SelectionChanged);
	if let Some((x, y, el)) = menu_at {
		menu(doc, root, x, y, el);
	}
}

/// A click on a row's part: chevron, switch, chip, cell, actions, links.
fn click(doc: &mut Document, root: El, ev: &Event) {
	enum Then {
		Act(Act),
		Edit(Vec<Step>, Option<Vec<Seg>>),
		Menu(f32, f32, El),
		Beside(std::path::PathBuf, Vec<String>),
		None,
	}
	let Some(then) = outline(doc, root, |doc, o| {
		let (el, i, act) = hit(doc, ev.target)?;
		let row = o.rows.rows.get(i).copied()?;
		let shown = o.shown.clone()?;
		let tree = &*shown.tree;
		let editable = !o.read_only && o.error.is_none();
		let act = act.as_ref().map(|(a, n)| (a.as_str(), *n));
		Some(match (act, row.kind) {
			(Some(("tw", _)), Kind::Entry { .. }) if !o.unfold_matches() => {
				let open = o.folds.open(row.hash, row.depth as usize, tree);
				o.folds.set(row.hash, row.depth as usize, tree, !open);
				o.relayout(doc);
				Then::None
			},
			(Some(("switch", _)), Kind::Entry { node }) if editable => match tree.node(node).value {
				Value::Bool(b) => Then::Edit(
					vec![Step::Set { at: tree.path(node), value: Val::Typed(Typed::Bool(!b)) }],
					Some(tree.path(node)),
				),
				_ => Then::None,
			},
			(Some(("preview", n)), kind) => {
				let target = match kind {
					Kind::Entry { node } if tree.node(node).value.is_container() => {
						Target::Chip { list: tree.path(node), index: Some(n) }
					},
					Kind::Entry { node } => Target::Value(tree.path(node)),
					Kind::GridRow { item, .. } => Target::Cell { item: tree.path(item), column: n },
					Kind::Inherited { index } => Target::Inherited(index as usize),
					_ => return None,
				};
				o.edit_target(doc, target, EditStart::Expand);
				Then::None
			},
			(Some(("chip", n)), Kind::Entry { node }) => {
				o.begin(doc, Target::Chip { list: tree.path(node), index: Some(n) }, None);
				Then::None
			},
			(Some(("add-chip", _)), Kind::Entry { node }) => {
				o.begin(doc, Target::Chip { list: tree.path(node), index: None }, None);
				Then::None
			},
			(Some(("cell", col)), Kind::GridRow { list, item }) => {
				let column = o
					.rows
					.grids
					.get(&list)
					.and_then(|g| g.columns.get(col))
					.cloned();
				let cell = column.as_deref().and_then(|c| tree.child(item, c));
				match cell.map(|c| &tree.node(c).value) {
					Some(Value::Bool(b)) if editable => Then::Edit(
						vec![Step::Set {
							at:    tree.path(cell.unwrap_or(item)),
							value: Val::Typed(Typed::Bool(!b)),
						}],
						Some(tree.path(item)),
					),
					_ => {
						o.begin(doc, Target::Cell { item: tree.path(item), column: col }, None);
						Then::None
					},
				}
			},
			(_, Kind::GridAdd { list }) if editable => {
				let (steps, select, then) = new_record(tree, list);
				o.pending = then;
				Then::Edit(steps, select)
			},
			(Some(("ins", _)), _) => Then::Act(Act::Insert),
			(Some(("more", _)), _) => {
				let r = doc.rect(ev.target).raw();
				Then::Menu(r.x, r.y + r.h + 4.0, el)
			},
			(Some(("fix", _)), _) => Then::Act(Act::Fix),
			(Some(("extends", _)), Kind::Entry { node }) => match &tree.node(node).value {
				Value::Str(spec) => {
					let dir = std::path::Path::new(&o.path)
						.parent()
						.unwrap_or_else(|| std::path::Path::new(""));
					super::Extends::target(dir, spec).map_or(Then::None, |p| Then::Beside(p, Vec::new()))
				},
				_ => Then::None,
			},
			(Some(("base", _)), Kind::Inherited { index }) => {
				o.extends.get(index as usize).map_or(Then::None, |i| {
					Then::Beside(i.from.clone(), vec!["compilerOptions".to_owned(), i.key.clone()])
				})
			},
			(_, Kind::AddOption { map, .. }) => {
				o.begin(doc, Target::AddOption(tree.path(map)), None);
				Then::None
			},
			_ => Then::None,
		})
	})
	.flatten() else {
		return;
	};
	match then {
		Then::Act(a) => act_on(doc, root, a),
		Then::Edit(steps, select) => {
			let _ = apply(doc, root, &steps, select);
			outline(doc, root, |doc, o| {
				if let Some(t) = o.pending.take() {
					o.begin(doc, t, None);
				}
			});
		},
		Then::Menu(x, y, el) => menu(doc, root, x, y, el),
		Then::Beside(path, key) => {
			doc.emit(root, EditorAction::OpenBeside { path, key });
		},
		Then::None => {},
	}
}

/// A double click edits the value (the key on the key).
fn double(doc: &mut Document, root: El, ev: &Event) {
	if ev.button != PointerButton::Primary {
		return;
	}
	if hit(doc, ev.target).is_some_and(|(_, _, a)| a.is_some()) {
		return;
	}
	if outline(doc, root, |_, _| ()).is_none() {
		return;
	}
	let on_key = doc
		.inclusive_ancestors(ev.target)
		.any(|e| doc.has_class(e, "ed-dt-k"));
	act_on(doc, root, if on_key { Act::Rename } else { Act::Activate });
}

/// Where a dragged row would land under viewport `y`: a row index and
/// whether below its middle.
fn drop_at(doc: &mut Document, o: &OutlineView, y: f32) -> Option<(usize, bool)> {
	let top = doc.rect(o.list).raw().y;
	let stride = doc.zoom_of(o.list).window(model::ROW);
	let at = ((y - top) / stride).max(0.0);
	let i = (at as usize).min(o.rows.rows.len().checked_sub(1)?);
	Some((i, at.fract() > 0.5))
}

/// The sibling index a drag of row `from` onto `(to, below)` moves to.
fn drop_index(
	o: &OutlineView,
	from: usize,
	(to, below): (usize, bool),
) -> Option<(Vec<Seg>, usize)> {
	let tree = &o.shown.as_ref()?.tree;
	let node = model::node_of(o.rows.rows.get(from)?)?;
	let other = model::node_of(o.rows.rows.get(to)?)?;
	let parent = tree.node(node).parent?;
	if tree.node(other).parent != Some(parent)
		|| !matches!(o.rows.rows[to].kind, Kind::Entry { .. } | Kind::GridRow { .. })
	{
		return None;
	}
	let kids = &tree.node(parent).children;
	let k = kids.iter().position(|&c| c == node)?;
	let m = kids.iter().position(|&c| c == other)? + usize::from(below);
	(m != k && m != k + 1).then(|| (tree.path(node), m))
}

/// A dragged row follows the pointer: the drop line shows where it lands.
fn drag_move(doc: &mut Document, root: El, ev: &Event) {
	outline(doc, root, |doc, o| {
		let Some(drag) = o.drag else {
			return;
		};
		let target = drop_at(doc, o, ev.y);
		let valid = target.filter(|&t| drop_index(o, drag.row, t).is_some());
		o.drag = Some(Drag { target: valid, ..drag });
		match valid {
			Some((i, below)) => {
				doc.style(o.drop).var("--i", i + usize::from(below));
				doc.style(o.drop)
					.var("--d", usize::from(o.rows.rows[drag.row].depth));
				doc.remove_attr(o.drop, "hidden");
			},
			None => doc.set_attr(o.drop, "hidden", true),
		}
	});
}

/// The drag ends: the row moves where the line showed.
fn drag_end(doc: &mut Document, root: El, _ev: &mut Event) {
	let step = outline(doc, root, |doc, o| {
		let drag = o.drag.take()?;
		doc.remove_class(o.root, "dragging");
		doc.set_attr(o.drop, "hidden", true);
		drag.target.and_then(|t| drop_index(o, drag.row, t))
	})
	.flatten();
	if let Some((at, index)) = step {
		let _ = apply(doc, root, &[Step::Move { at, index }], None);
		doc.emit(root, EditorAction::SelectionChanged);
	}
}

/// The outline yields to any host action, not only the editor's Copy.
pub(super) fn copy_path_keys(doc: &Document, node: El) -> &'static [&'static str] {
	if super::KeyClaims::get(doc, node).copy_path {
		&[]
	} else {
		&["shift", "cmd", "c"]
	}
}

/// The context menu of the selected row at viewport (`x`, `y`).
fn menu(doc: &mut Document, root: El, x: f32, y: f32, invoker: El) {
	let Some((editable, fix, has_key, has_node, can_comment, can_copy_value)) =
		outline(doc, root, |_, o| {
			let (_, row) = selected(o)?;
			let shown = o.shown.clone()?;
			let tree = &*shown.tree;
			let editable = !o.read_only && o.error.is_none();
			let node = match row.kind {
				Kind::Entry { node } if node != NodeId::ROOT => Some(node),
				Kind::GridRow { item, .. } => Some(item),
				_ => None,
			};
			let fix = o.schema.problems(row.hash).any(|p| p.fix.is_some());
			let has_key = node.is_some_and(|n| tree.node(n).key.is_some());
			let can_comment = o.format.and_then(Format::comment).is_some();
			let can_copy_value = node.is_some() || matches!(row.kind, Kind::Inherited { .. });
			Some((editable, fix, has_key, node.is_some(), can_comment, can_copy_value))
		})
		.flatten()
	else {
		return;
	};
	let item = |label: std::borrow::Cow<'static, str>, keys: &[&str], act: Act, danger: bool| {
		PopupItem::Row {
			label: label.into_owned(),
			detail: None,
			keys: (!keys.is_empty()).then(|| stencil_kit::named_chord(keys)),
			icon: None,
			checked: None,
			radio: false,
			disabled: false,
			danger,
			on_click: Rc::new(move |doc| act_on(doc, root, act)),
		}
	};
	let mut items = Vec::new();
	let keys = super::KeyClaims::get(doc, root).outline;
	if editable && fix {
		items.push(item(tr!("data_outline.menu_fix"), keys.fix_keys(), Act::Fix, false));
		items.push(PopupItem::Separator);
	}
	if editable {
		items.push(item(tr!("data_outline.menu_edit"), &["enter"], Act::Activate, false));
		if has_key {
			items.push(item(tr!("data_outline.menu_rename"), &["F2"], Act::Rename, false));
		}
		items.push(item(tr!("data_outline.menu_insert"), keys.insert_keys(), Act::Insert, false));
		if has_node {
			items.push(item(tr!("data_outline.menu_duplicate"), &["cmd", "d"], Act::Duplicate, false));
			items.push(item(tr!("data_outline.menu_move_up"), &["cmd", "up"], Act::MoveBy(-1), false));
			items.push(item(
				tr!("data_outline.menu_move_down"),
				&["cmd", "down"],
				Act::MoveBy(1),
				false,
			));
			if can_comment {
				items.push(item(
					tr!("data_outline.menu_comment"),
					&["alt", "enter"],
					Act::Comment,
					false,
				));
			}
		}
		items.push(PopupItem::Separator);
	}
	items.push(item(
		tr!("data_outline.menu_copy_path"),
		copy_path_keys(doc, root),
		Act::CopyPath,
		false,
	));
	if can_copy_value {
		items.push(item(tr!("data_outline.menu_copy_value"), &["cmd", "c"], Act::CopyValue, false));
	}
	if editable {
		items.push(PopupItem::Row {
			label:    tr!("data_outline.menu_paste").into_owned(),
			detail:   None,
			keys:     Some(stencil_kit::primary_chord("V")),
			icon:     None,
			checked:  None,
			radio:    false,
			disabled: false,
			danger:   false,
			on_click: Rc::new(move |doc| {
				doc.emit(root, EditorAction::RequestPaste);
			}),
		});
		if has_node {
			items.push(PopupItem::Separator);
			items.push(item(tr!("data_outline.menu_delete"), &["backspace"], Act::Delete, true));
		}
	}
	open_popup(doc, root, x, y, Some(invoker), items);
}

/// The filter changed: the rows follow.
fn filtered(doc: &mut Document, root: El) {
	outline(doc, root, |doc, o| {
		let input = doc.input_value(o.find_in).trim();
		let q = if o.format == Some(Format::Jsonl)
			&& (model::jq_program(input).is_some() || model::field_filter(input).is_some())
		{
			input.to_owned()
		} else {
			input.to_lowercase()
		};
		if q == o.query {
			return;
		}
		o.query = q;
		if o.query.is_empty() {
			doc.set_text(o.find_n, "");
		}
		o.sel_hash = None;
		o.sel = None;
		o.relayout(doc);
		let first = o
			.rows
			.rows
			.iter()
			.position(|r| r.hit)
			.or_else(|| o.rows.rows.iter().position(model::selectable));
		o.select(doc, first, true);
	});
}

/// Keys in the filter: Esc closes it, ⏎ and ↓ go to the rows.
fn find_key(doc: &mut Document, root: El, ev: &mut Event) {
	let Some(press) = ev.key_press() else {
		return;
	};
	match press.key {
		Key::Escape => {
			ev.prevent();
			ev.stop();
			close_find(doc, root);
		},
		Key::Enter | Key::Down => {
			ev.prevent();
			ev.stop();
			outline(doc, root, |doc, o| {
				doc.focus(o.root);
			});
		},
		_ => ev.stop(),
	}
}

/// Closes the filter, showing every row again.
fn close_find(doc: &mut Document, root: El) {
	outline(doc, root, close_find_in);
}

/// See [`close_find`].
fn close_find_in(doc: &mut Document, o: &mut OutlineView) {
	doc.set_attr(o.find, "hidden", o.format != Some(Format::Jsonl));
	doc.remove_class(o.root, "finding");
	doc.set_input_value(o.find_in, "");
	if o.format != Some(Format::Jsonl) {
		doc.set_text(o.find_n, "");
	}
	if !o.query.is_empty() {
		o.query.clear();
		o.relayout(doc);
		let sel = o.sel;
		o.select(doc, sel, true);
	}
	doc.focus(o.root);
}

/// The broken-source ribbon's Go to line: Source, at the error.
fn go_error(doc: &mut Document, root: El) {
	if outline(doc, root, |_, o| o.error.is_some()) == Some(true) {
		doc.emit(root, EditorAction::Mode(Mode::Source));
	}
}

/// Keys in the inline editor.
fn edit_key(doc: &mut Document, root: El, ev: &mut Event) {
	let Some(press) = ev.key_press() else {
		return;
	};
	ev.stop();
	match press.key {
		Key::Enter if !press.mods.primary && !press.mods.alt => {
			ev.prevent();
			commit(doc, root, None, true);
		},
		Key::Escape => {
			ev.prevent();
			cancel_edit(doc, root);
		},
		Key::Tab => {
			ev.prevent();
			commit(doc, root, Some(!press.mods.shift), false);
		},
		Key::Up | Key::Down => {
			if outline(doc, root, |doc, o| o.pop_step(doc, if press.key == Key::Up { -1 } else { 1 }))
				== Some(true)
			{
				ev.prevent();
			}
		},
		_ => {},
	}
}

/// Discards the current field edit and returns focus to the outline.
pub(super) fn cancel_edit(doc: &mut Document, root: El) {
	outline(doc, root, |doc, o| {
		o.close_edit(doc);
		doc.focus(o.root);
	});
}

/// The inline editor's text changed: the popover filters, a literal is
/// checked.
fn edit_input(doc: &mut Document, root: El) {
	let current = current_tree_text(doc, root);
	outline(doc, root, |doc, o| {
		let input = doc.input_value(o.edit_in).to_owned();
		o.filter_pop(doc, &input);
		let Some(ed) = &o.editing else {
			return;
		};
		let Some(format) = o.format else {
			return;
		};
		let mut error = None;
		if let Target::Value(path) = &ed.target
			&& let Typed::Literal(lit) = model::convert(&input, ed.was.as_ref(), format, &ed.types)
			&& let Some((tree, text)) = &current
		{
			let step = Step::Set { at: path.clone(), value: Val::Typed(Typed::Literal(lit)) };
			if let Err(e) = ops::run(tree, text, &[step]) {
				error = Some(e.to_string());
			}
		}
		doc.toggle_class(o.edit, "bad", error.is_some());
		doc.set_text(o.edit_err, error.as_deref().unwrap_or(""));
	});
}

/// A press on a popover row chooses it (the editor keeps the keyboard).
fn pop_press(doc: &mut Document, root: El, ev: &mut Event) {
	ev.prevent();
	ev.stop();
	let ok = outline(doc, root, |doc, o| {
		let row = doc
			.inclusive_ancestors(ev.target)
			.find(|&e| doc.has_class(e, "ed-dt-pi"));
		let n = row.and_then(|r| match doc.attr(r, "data-n") {
			Some(stencil_ui::AttrValue::Num(n)) => Some(*n as usize),
			_ => None,
		})?;
		o.pop_sel = Some(n);
		Some(())
	})
	.flatten();
	if ok.is_some() {
		commit(doc, root, None, true);
	}
}

/// What committing the inline editor does.
enum Plan {
	/// Nothing changed.
	Nothing,
	/// Make these edits, select this path.
	Steps(Vec<Step>, Option<Vec<Seg>>),
	/// Go on editing this (a new member's value after its key).
	Next(Target),
}

/// Commits the inline editor (`pick`: take the popover's highlighted row);
/// `advance` then edits the next (`true`) or previous value.
fn commit(doc: &mut Document, root: El, advance: Option<bool>, pick: bool) {
	let current = current_tree_text(doc, root);
	let Some((plan, target, input, next)) = outline(doc, root, |doc, o| {
		let (tree, text) = current?;
		let ed = o.editing.as_ref()?;
		let input = doc.input_value(o.edit_in).to_owned();
		let picked = pick
			.then(|| {
				o.pop_sel
					.and_then(|s| o.pop_shown.get(s))
					.and_then(|&i| o.pop_items.get(i))
			})
			.flatten()
			.map(|p| p.value.clone());
		let next = advance.and_then(|forward| next_target(o, ed, forward));
		let plan = plan(o, &tree, &text, ed, &input, picked);
		let target = ed.target.clone();
		o.close_edit(doc);
		doc.focus(o.root);
		Some((plan, target, input, next))
	})
	.flatten() else {
		return;
	};
	let reopen = |doc: &mut Document, msg: Option<String>| {
		outline(doc, root, |doc, o| {
			o.begin(doc, target.clone(), Some(&input));
			if let Some(msg) = msg {
				doc.add_class(o.edit, "bad");
				doc.set_text(o.edit_err, &msg);
			}
		});
	};
	match plan {
		Plan::Nothing => {
			if let Some(t) = next {
				outline(doc, root, |doc, o| o.begin(doc, t, None));
			}
		},
		Plan::Next(t) => {
			outline(doc, root, |doc, o| o.begin(doc, t, None));
		},
		Plan::Steps(steps, select) => {
			outline(doc, root, |_, o| o.pending.clone_from(&next));
			match apply(doc, root, &steps, select) {
				Ok(true) => {},
				Ok(false) => {
					outline(doc, root, |doc, o| {
						if let Some(t) = o.pending.take() {
							o.begin(doc, t, None);
						}
					});
				},
				Err(msg) => {
					outline(doc, root, |_, o| o.pending = None);
					reopen(doc, Some(msg));
				},
			}
		},
	}
	doc.emit(root, EditorAction::SelectionChanged);
}

/// Finds the `.ed-dt` outline element at or beneath `root`.
fn outline_root(doc: &Document, root: El) -> Option<El> {
	if doc.state::<OutlineView>(root).is_some() {
		return Some(root);
	}
	for &child in doc.children(root) {
		if let Some(found) = outline_root(doc, child) {
			return Some(found);
		}
	}
	None
}

/// Applies the host editor's draft as one undoable outline edit.
///
/// # Errors
/// Returns the source-format or read-only error if the value cannot be saved.
pub fn save_value(doc: &mut Document, root: El, input: &Rope) -> Result<(), String> {
	let Some(root) = outline_root(doc, root) else {
		return Ok(());
	};
	let Some((tree, text)) = current_tree_text(doc, root) else {
		return Ok(());
	};
	let Some(plan) = outline(doc, root, |_, o| {
		let ed = o.editing.as_ref()?;
		let original = ed.expanded.as_ref()?;
		if input == original {
			return None;
		}
		Some(plan(o, &tree, &text, ed, &input.to_string(), None))
	})
	.flatten() else {
		return Ok(());
	};
	if let Plan::Steps(steps, select) = plan {
		apply(doc, root, &steps, select)?;
		doc.emit(root, EditorAction::SelectionChanged);
	}
	Ok(())
}

/// What committing `ed` with `input` (or a popover `picked` row) does.
fn plan(
	o: &OutlineView,
	tree: &Tree,
	text: &str,
	ed: &Editing,
	input: &str,
	picked: Option<PopValue>,
) -> Plan {
	let Some(format) = o.format else {
		return Plan::Nothing;
	};
	let typed = |was: Option<&Value>| {
		if ed.expanded.is_some() {
			Typed::Str(input.to_owned())
		} else {
			model::convert(input, was, format, &ed.types)
		}
	};
	let as_val = |was: Option<&Value>| match &picked {
		Some(PopValue::Json(j)) => Val::Json(j.clone()),
		_ => Val::Typed(typed(was)),
	};
	match &ed.target {
		Target::Value(path) => {
			let Some(id) = tree.find(path) else {
				return Plan::Nothing;
			};
			let unchanged = picked.is_none() && input == model::edit_text(tree, Some(text), id);
			if unchanged {
				return Plan::Nothing;
			}
			let value = as_val(Some(&tree.node(id).value));
			if let Val::Json(j) = &value
				&& tree.to_json(id) == *j
			{
				return Plan::Nothing;
			}
			Plan::Steps(vec![Step::Set { at: path.clone(), value }], Some(path.clone()))
		},
		Target::Key(path) => {
			let Some(id) = tree.find(path) else {
				return Plan::Nothing;
			};
			if input.is_empty() || tree.node(id).name() == Some(input) {
				return Plan::Nothing;
			}
			let mut select = path.clone();
			select.pop();
			select.push(Seg::key(input));
			Plan::Steps(vec![Step::Rename { at: path.clone(), key: input.to_owned() }], Some(select))
		},
		Target::NewKey { parent, index, like } => {
			let key = input.trim();
			if key.is_empty() {
				return Plan::Nothing;
			}
			let mut select = parent.clone();
			select.push(Seg::key(key));
			let value = match like {
				Like::Map => Val::Map,
				Like::List => Val::List,
				Like::Scalar(like) => {
					return Plan::Next(Target::NewValue {
						parent: parent.clone(),
						index:  *index,
						key:    Some(key.to_owned()),
						like:   like.clone(),
					});
				},
			};
			Plan::Steps(
				vec![Step::Insert {
					parent: parent.clone(),
					index: *index,
					key: Some(key.to_owned()),
					value,
				}],
				Some(select),
			)
		},
		Target::NewValue { parent, index, key, like } => {
			let mut select = parent.clone();
			select.push(key.clone().map_or(Seg::Index(*index), Seg::Key));
			let value = as_val(like.as_ref());
			Plan::Steps(
				vec![Step::Insert { parent: parent.clone(), index: *index, key: key.clone(), value }],
				Some(select),
			)
		},
		Target::Cell { item, column } => {
			let Some(id) = tree.find(item) else {
				return Plan::Nothing;
			};
			let list = tree.node(id).parent.unwrap_or(NodeId::ROOT);
			let Some(name) = model::grid_columns(tree, list).and_then(|c| c.get(*column).cloned())
			else {
				return Plan::Nothing;
			};
			match tree.child(id, &name) {
				Some(cell) => {
					if input == model::edit_text(tree, Some(text), cell) {
						return Plan::Nothing;
					}
					let mut at = item.clone();
					at.push(Seg::key(name));
					Plan::Steps(
						vec![Step::Set { at, value: as_val(Some(&tree.node(cell).value)) }],
						Some(item.clone()),
					)
				},
				None if input.is_empty() => Plan::Nothing,
				None => {
					let index = tree.node(id).children.len();
					Plan::Steps(
						vec![Step::Insert {
							parent: item.clone(),
							index,
							key: Some(name),
							value: as_val(None),
						}],
						Some(item.clone()),
					)
				},
			}
		},
		Target::Chip { list, index } => {
			let Some(id) = tree.find(list) else {
				return Plan::Nothing;
			};
			match index.and_then(|n| tree.node(id).children.get(n).copied().map(|c| (n, c))) {
				Some((n, chip)) => {
					let mut at = list.clone();
					at.push(Seg::Index(n));
					if input.is_empty() {
						return Plan::Steps(vec![Step::Remove { at }], Some(list.clone()));
					}
					if input == model::edit_text(tree, Some(text), chip) {
						return Plan::Nothing;
					}
					Plan::Steps(
						vec![Step::Set { at, value: as_val(Some(&tree.node(chip).value)) }],
						Some(list.clone()),
					)
				},
				None if input.is_empty() => Plan::Nothing,
				None => {
					let like = tree
						.node(id)
						.children
						.first()
						.map(|&c| tree.node(c).value.clone());
					let index = tree.node(id).children.len();
					Plan::Steps(
						vec![Step::Insert {
							parent: list.clone(),
							index,
							key: None,
							value: as_val(like.as_ref()),
						}],
						Some(list.clone()),
					)
				},
			}
		},
		Target::Comment(path) => {
			let Some(id) = tree.find(path) else {
				return Plan::Nothing;
			};
			let old: Vec<&str> = tree
				.node(id)
				.comments
				.before
				.iter()
				.map(|c| c.text.as_str())
				.collect();
			if old.join(" ") == input {
				return Plan::Nothing;
			}
			let text = (!input.trim().is_empty()).then(|| input.to_owned());
			Plan::Steps(vec![Step::Comment { at: path.clone(), text }], Some(path.clone()))
		},
		Target::Inherited(k) => {
			let Some(opt) = o.extends.get(*k) else {
				return Plan::Nothing;
			};
			let initial = match &opt.value {
				Value::Str(s) => s.clone(),
				_ => opt.literal.clone(),
			};
			if picked.is_none() && input == initial {
				return Plan::Nothing;
			}
			let value = as_val(Some(&opt.value));
			let parent = vec![Seg::key("compilerOptions")];
			let Some(map) = tree.find(&parent) else {
				return Plan::Nothing;
			};
			let mut select = parent.clone();
			select.push(Seg::key(opt.key.clone()));
			let index = tree.node(map).children.len();
			Plan::Steps(
				vec![Step::Insert { parent, index, key: Some(opt.key.clone()), value }],
				Some(select),
			)
		},
		Target::AddOption(path) => {
			let Some(map) = tree.find(path) else {
				return Plan::Nothing;
			};
			let index = tree.node(map).children.len();
			let key = match picked {
				Some(PopValue::Property(name)) => name,
				_ if input.trim().is_empty() => return Plan::Nothing,
				_ => input.trim().to_owned(),
			};
			if tree.child(map, &key).is_some() {
				let mut at = path.clone();
				at.push(Seg::key(key));
				return Plan::Next(Target::Value(at));
			}
			let mut at = path.clone();
			at.push(Seg::key(key.clone()));
			let info = o.schema.describe(&at);
			let value = info.as_ref().and_then(|i| {
				i.default
					.clone()
					.or_else(|| i.choices.first().cloned())
					.or_else(|| {
						use stencil_data::schema::Type;
						i.types.iter().find(|&&t| t != Type::Null).map(|t| match t {
							Type::String => Json::String(String::new()),
							Type::Integer | Type::Number => Json::from(0),
							Type::Boolean => Json::Bool(false),
							Type::Object => Json::Object(JsonMap::new()),
							Type::Array => Json::Array(Vec::new()),
							Type::Null => Json::Null,
						})
					})
			});
			match value {
				Some(v) => Plan::Steps(
					vec![Step::Insert {
						parent: path.clone(),
						index,
						key: Some(key),
						value: Val::Json(v),
					}],
					Some(at),
				),
				None => Plan::Next(Target::NewValue {
					parent: path.clone(),
					index,
					key: Some(key),
					like: None,
				}),
			}
		},
	}
}

/// The value ⇥ (or ⇧⇥) moves to from the edit `ed`: the next cell of a
/// record, else the next row with a value.
fn next_target(o: &OutlineView, ed: &Editing, forward: bool) -> Option<Target> {
	let tree = &*o.shown.as_ref()?.tree;
	if let Target::Cell { item, column } = &ed.target {
		let cols = tree
			.find(item)
			.and_then(|id| tree.node(id).parent)
			.and_then(|l| o.rows.grids.get(&l))
			.map_or(0, |g| g.columns.len());
		if forward && column + 1 < cols {
			return Some(Target::Cell { item: item.clone(), column: column + 1 });
		}
		if !forward && *column > 0 {
			return Some(Target::Cell { item: item.clone(), column: column - 1 });
		}
	}
	let n = o.rows.rows.len();
	let mut i = ed.row as isize;
	loop {
		i += if forward { 1 } else { -1 };
		if i < 0 || i >= n as isize {
			return None;
		}
		let row = o.rows.rows[i as usize];
		match row.kind {
			Kind::Entry { node } if !tree.node(node).value.is_container() => {
				return Some(Target::Value(tree.path(node)));
			},
			Kind::GridRow { list, item } => {
				let last = o
					.rows
					.grids
					.get(&list)
					.map_or(0, |g| g.columns.len().saturating_sub(1));
				return Some(Target::Cell {
					item:   tree.path(item),
					column: if forward { 0 } else { last },
				});
			},
			Kind::Inherited { index } => return Some(Target::Inherited(index as usize)),
			_ => {},
		}
	}
}
