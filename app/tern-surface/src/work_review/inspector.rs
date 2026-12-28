//! The review's file list, for an overview and to jump by. Paths are labels
//! from the frozen transcript; directory disclosure and reviewed marks live
//! only for this review.

use stencil_i18n::tr;
use stencil_ui::{Document, Key, NodeId, ScrollBlock, Tag, css::Property, ui};
use tern_icons::Icon;

use crate::{
	kinds::code,
	view::Cx,
	work_changes::{Branch, Changes},
};

/// Stable preorder index. The child range and name are slices of the source,
/// not a second copy of its paths. `end` skips a whole folded subtree.
struct Row {
	branch: Branch,
	offset: usize,
	parent: Option<usize>,
	depth:  usize,
	end:    usize,
	closed: bool,
}

struct Tree {
	rows:    Vec<Row>,
	leaves:  Vec<usize>, // file index -> row; also the full-path list
	visible: Vec<usize>,
}

impl Tree {
	fn new(changes: &Changes) -> Self {
		let mut model = Self {
			rows:    Vec::with_capacity(changes.files.len()),
			leaves:  vec![0; changes.files.len()],
			visible: Vec::new(),
		};
		let mut pending = Vec::new();
		let mut group = Some((0..changes.files.len(), 0, None, 0));
		loop {
			if let Some((files, offset, parent, depth)) = group.take() {
				// A stack rather than recursing on captured path depth.
				let start = pending.len();
				pending.extend(changes.branches(files, offset).map(|branch| Row {
					branch,
					offset,
					parent,
					depth,
					end: 0,
					closed: false,
				}));
				pending[start..].reverse();
			}
			let Some(mut row) = pending.pop() else { break };
			let id = model.rows.len();
			row.end = id + 1;
			if let Some(slash) = row.branch.slash {
				group = Some((row.branch.files.clone(), slash + 1, Some(id), row.depth + 1));
			} else {
				model.leaves[row.branch.files.start] = id;
			}
			model.rows.push(row);
		}
		for id in (0..model.rows.len()).rev() {
			if let Some(parent) = model.rows[id].parent {
				model.rows[parent].end = model.rows[parent].end.max(model.rows[id].end);
			}
		}
		model.visible.extend(0..model.rows.len());
		model
	}

	fn flatten(&mut self) {
		self.visible.clear();
		let mut id = 0;
		while let Some(row) = self.rows.get(id) {
			self.visible.push(id);
			id = if row.closed { row.end } else { id + 1 };
		}
	}

	fn unfold_to(&mut self, id: usize) -> bool {
		let mut next = self.rows[id].parent;
		let mut changed = false;
		while let Some(parent) = next {
			let row = &mut self.rows[parent];
			changed |= std::mem::take(&mut row.closed);
			next = row.parent;
		}
		changed
	}
}

/// What a click or a key in the list asks of the review.
pub(super) enum Pick {
	/// Go to this file.
	File(usize),
	/// Toggle this file's reviewed mark.
	Mark(usize),
}

pub(super) struct Inspector {
	pub(super) list: NodeId,
	items:           NodeId,
	modes:           [NodeId; 2],
	progress:        NodeId,
	progress_label:  NodeId,
	model:           Tree,
	tree:            bool,
	phone:           bool,
	cursor:          Option<usize>, // stable row id; a folder needn't replace the open file
	selected:        Option<usize>, // file index
	reviewed:        Vec<bool>,
	read:            usize,
}

impl Inspector {
	pub(super) fn new(cx: &mut Cx<'_>, side: NodeId, changes: &Changes) -> Self {
		let (added, removed) = changes
			.files
			.iter()
			.fold((0u128, 0u128), |(a, d), f| (a + u128::from(f.added), d + u128::from(f.removed)));
		let files = tr!("forms_phone.files");
		let n = changes.files.len();
		let (mut path, mut tree, mut progress, mut label, mut list, mut items) = (
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
		);
		ui!(retain cx.ui, side =>
			<div class="ki gr sf-wr-inspector">
				<div class="ki-head">
					<span class="gr-files">{files.clone()}<span class="gr-n sf-wr-count">{n.to_string()}</span></span>
					<div class="ki-seg compact" role="group" aria-label={tr!("work_inspector.layout")}>
						<button ref={&mut path} class="sf-wr-path-mode" aria-pressed="false" aria-label={tr!("work_inspector.paths")} title={tr!("work_inspector.paths")}><i:list/></button>
						<button ref={&mut tree} class="sf-wr-tree-mode on" aria-pressed="true" aria-label={tr!("work_inspector.tree")} title={tr!("work_inspector.tree")}><i:tree/></button>
					</div>
				</div>
				<div class="gr-sum">
					<div ref={&mut progress} class="gr-read"><i:check/><span ref={&mut label}>{tr!("work_inspector.progress", value = 0usize, value2 = n)}</span></div>
					<span class="ki-stat"><span class="a">{format!("+{added}")}</span><span class="d">{format!("−{removed}")}</span></span>
				</div>
				<div ref={&mut list} class="ki-list sf-wr-list" role="tree" tabindex="0" aria-label={files}>
					<div ref={&mut items} class="sf-wr-rows" role="presentation"/>
				</div>
			</div>
		);
		cx.st.track_items(items);
		let this = Self {
			list,
			items,
			modes: [path, tree],
			progress,
			progress_label: label,
			model: Tree::new(changes),
			tree: true,
			phone: cx.env.phone,
			cursor: None,
			selected: None,
			reviewed: vec![false; n],
			read: 0,
		};
		this.size(cx.ui);
		this
	}

	fn order(&self) -> &[usize] {
		if self.tree {
			&self.model.visible
		} else {
			&self.model.leaves
		}
	}

	fn index(&self, id: usize) -> Option<usize> {
		if self.tree {
			self.model.visible.binary_search(&id).ok()
		} else {
			let branch = &self.model.rows[id].branch;
			branch.slash.is_none().then_some(branch.files.start)
		}
	}

	fn size(&self, ui: &mut Document) {
		ui.set_uniform_items_css(
			self.items,
			stencil_ui::ItemSelection::Widget,
			self.order().len(),
			if self.phone { 48.0 } else { 24.0 },
		);
	}

	fn reset_window(&mut self, ui: &mut Document, changes: &Changes) {
		for i in ui.mounted_items(self.items) {
			if let Some(row) = ui.item_element(self.items, i) {
				ui.remove(row);
			}
		}
		ui.set_mounted_items(self.items, 0, &[]);
		self.fit(ui, changes, self.phone);
	}

	fn id_attr(&self, id: usize) -> String {
		format!("work-row-{:?}-{id}", self.items)
	}

	fn row_state(&self, ui: &mut Document, row: NodeId, id: usize) {
		let branch = &self.model.rows[id].branch;
		let selected = branch.slash.is_none() && self.selected == Some(branch.files.start);
		ui.toggle_class(row, "focus", self.cursor == Some(id));
		ui.toggle_class(row, "on", selected);
		ui.set_attr(row, "aria-selected", if selected { "true" } else { "false" });
	}

	fn sync_row(&self, ui: &mut Document, id: Option<usize>) {
		if let Some(id) = id
			&& let Some(i) = self.index(id)
			&& let Some(row) = ui.item_element(self.items, i)
		{
			self.row_state(ui, row, id);
		}
	}

	fn active_descendant(&self, ui: &mut Document) {
		if let Some(id) = self.cursor
			&& let Some(i) = self.index(id)
			&& ui.item_element(self.items, i).is_some()
		{
			ui.set_attr(self.list, "aria-activedescendant", self.id_attr(id));
		} else {
			ui.remove_attr(self.list, "aria-activedescendant");
		}
	}

	fn set_cursor(&mut self, ui: &mut Document, id: usize) {
		let old = self.cursor.replace(id);
		if old != self.cursor {
			self.sync_row(ui, old);
		}
		self.sync_row(ui, self.cursor);
		self.active_descendant(ui);
		if let Some(i) = self.index(id) {
			ui.reveal_item_within(self.items, i, self.list, ScrollBlock::Nearest);
		}
	}

	pub(super) fn select(&mut self, ui: &mut Document, changes: &Changes, file: usize) {
		let id = self.model.leaves[file];
		let old = self.selected.replace(file);
		if self.tree && self.model.unfold_to(id) {
			self.model.flatten();
			self.reset_window(ui, changes);
		} else if old != self.selected {
			self.sync_row(ui, old.map(|f| self.model.leaves[f]));
		}
		self.set_cursor(ui, id);
	}

	fn mount(&self, ui: &mut Document, changes: &Changes, i: usize) -> NodeId {
		let id = self.order()[i];
		let at = &self.model.rows[id];
		let branch = &at.branch;
		let f = &changes.files[branch.files.start];
		let row = ui.create(Tag::Div);
		ui.append(self.items, row);
		if let Some(slash) = branch.slash {
			let name = if slash == at.offset {
				"/"
			} else {
				&f.path[at.offset..slash]
			};
			ui!(patch ui, row =>
				<div class="ki-row ki-folder sf-wr-folder" class:closed={at.closed}
					title={f.path[..=slash].to_owned()} aria-expanded={if at.closed { "false" } else { "true" }}>
					<i:chev class="fchev"/><i:folder class="fic"/>
					<span class="ki-name">{name}</span><span class="ki-count">{branch.files.len().to_string()}</span>
				</div>
			);
		} else {
			let read = self.reviewed[branch.files.start];
			let (class, mark) = f.change.badge();
			ui!(patch ui, row =>
				<div class="ki-row ki-file sf-wr-file" class:read={read} title={f.path.clone()}
					aria-label={tr!("work_review.file_stat", path = &f.path, added = f.added, removed = f.removed)}>
					<span class="ki-st" class={class}>{mark}</span>
					<span class="ki-path">
						if !self.tree && at.offset > 0 { <span class="ki-dir">{&f.path[..at.offset]}</span> }
						<span class="ki-name">{&f.path[at.offset..]}</span>
					</span>
					<span class="ki-stat"><span class="a">{format!("+{}", f.added)}</span><span class="d">{format!("−{}", f.removed)}</span></span>
					<button class="gr-rv" class:on={read} tabindex="-1"
						aria-pressed={if read { "true" } else { "false" }}
						aria-label={tr!("work_inspector.reviewed")} title={tr!("work_inspector.reviewed_v")}><i:check/></button>
				</div>
			);
		}
		ui.set_attr(row, "id", self.id_attr(id));
		ui.set_attr(row, "role", if self.tree { "treeitem" } else { "option" });
		if self.tree {
			ui.set_attr(row, "aria-level", (at.depth + 1).to_string());
			ui.style(row)
				.set(Property::PaddingLeft, 10.0 + 14.0 * at.depth.min(12) as f32);
		}
		self.row_state(ui, row, id);
		row
	}

	pub(super) fn fit(&mut self, ui: &mut Document, changes: &Changes, phone: bool) {
		self.phone = phone;
		self.size(ui);
		let wanted = ui.wanted_items(self.items);
		let old = ui.mounted_items(self.items);
		if old == wanted {
			return;
		}
		let next: Vec<_> = wanted
			.clone()
			.map(|i| {
				ui.item_element(self.items, i)
					.unwrap_or_else(|| self.mount(ui, changes, i))
			})
			.collect();
		for i in old.filter(|i| !wanted.contains(i)) {
			if let Some(row) = ui.item_element(self.items, i) {
				ui.remove(row);
			}
		}
		code::place(ui, self.items, &next);
		ui.set_mounted_items(self.items, wanted.start, &next);
		self.active_descendant(ui);
	}

	/// The first file from `file` on that is not reviewed.
	pub(super) fn unread_from(&self, file: usize) -> Option<usize> {
		(file..self.reviewed.len()).find(|&i| !self.reviewed[i])
	}

	/// Toggles file `file`'s reviewed mark; whether it is reviewed now.
	pub(super) fn toggle_reviewed(&mut self, ui: &mut Document, file: usize) -> bool {
		let on = !self.reviewed[file];
		self.reviewed[file] = on;
		if on {
			self.read += 1;
		} else {
			self.read -= 1;
		}
		let total = self.reviewed.len();
		ui.set_text(
			self.progress_label,
			&tr!("work_inspector.progress", value = self.read, value2 = total),
		);
		ui.toggle_class(self.progress, "all", self.read == total);
		if let Some(i) = self.index(self.model.leaves[file])
			&& let Some(row) = ui.item_element(self.items, i)
		{
			ui.toggle_class(row, "read", on);
			if let Some(button) = ui
				.children(row)
				.iter()
				.copied()
				.find(|&el| ui.has_class(el, "gr-rv"))
			{
				ui.toggle_class(button, "on", on);
				ui.set_attr(button, "aria-pressed", if on { "true" } else { "false" });
			}
		}
		on
	}

	fn toggle_folder(&mut self, ui: &mut Document, changes: &Changes, id: usize) {
		self.model.rows[id].closed = !self.model.rows[id].closed;
		self.model.flatten();
		self.cursor = Some(id);
		self.reset_window(ui, changes);
		self.set_cursor(ui, id);
	}

	fn mode(&mut self, ui: &mut Document, changes: &Changes, tree: bool) {
		if self.tree == tree {
			return;
		}
		self.tree = tree;
		for (i, &button) in self.modes.iter().enumerate() {
			let on = (i == 1) == tree;
			ui.toggle_class(button, "on", on);
			ui.set_attr(button, "aria-pressed", if on { "true" } else { "false" });
		}
		ui.set_attr(self.list, "role", if tree { "tree" } else { "listbox" });
		self.cursor = self.selected.map(|f| self.model.leaves[f]);
		if tree && self.cursor.is_some_and(|id| self.model.unfold_to(id)) {
			self.model.flatten();
		}
		self.reset_window(ui, changes);
		if let Some(id) = self.cursor {
			self.set_cursor(ui, id);
		}
	}

	pub(super) fn click(
		&mut self,
		ui: &mut Document,
		changes: &Changes,
		target: NodeId,
	) -> Option<Pick> {
		let mode = ui
			.inclusive_ancestors(target)
			.find_map(|el| self.modes.iter().position(|&mode| mode == el));
		if let Some(mode) = mode {
			self.mode(ui, changes, mode == 1);
			return None;
		}
		let i = ui.item_index(self.items, target)?;
		let id = self.order()[i];
		ui.focus(self.list);
		let branch = &self.model.rows[id].branch;
		let file = branch.files.start;
		if branch.slash.is_some() {
			self.toggle_folder(ui, changes, id);
			return None;
		}
		let mark = ui
			.inclusive_ancestors(target)
			.any(|el| ui.has_class(el, "gr-rv"));
		Some(if mark {
			Pick::Mark(file)
		} else {
			Pick::File(file)
		})
	}

	/// The file the keyboard is on; `None` on a folder.
	pub(super) fn cursor_file(&self) -> Option<usize> {
		let branch = &self.model.rows[self.cursor?].branch;
		branch.slash.is_none().then_some(branch.files.start)
	}

	pub(super) fn key(&mut self, ui: &mut Document, changes: &Changes, key: &Key) -> Option<Pick> {
		let id = self.cursor?;
		let i = self.index(id)?;
		let order = self.order();
		let last = order.len() - 1;
		let row = &self.model.rows[id];
		let folder = row.branch.slash.is_some();
		let page = || ui.visible_items(self.items).len().saturating_sub(1).max(1);
		let next = match *key {
			Key::Up => order[i.saturating_sub(1)],
			Key::Down => order[(i + 1).min(last)],
			Key::Home => order[0],
			Key::End => order[last],
			Key::PageUp => order[i.saturating_sub(page())],
			Key::PageDown => order[i.saturating_add(page()).min(last)],
			Key::Left if folder && !row.closed => {
				self.toggle_folder(ui, changes, id);
				return None;
			},
			Key::Left if self.tree => row.parent?,
			Key::Right if folder && row.closed => {
				self.toggle_folder(ui, changes, id);
				return None;
			},
			Key::Right if folder => order[i + 1],
			Key::Enter | Key::Space if folder => {
				self.toggle_folder(ui, changes, id);
				return None;
			},
			Key::Char('v' | 'V') | Key::Space if !folder => {
				return Some(Pick::Mark(row.branch.files.start));
			},
			_ => return None,
		};
		let branch = &self.model.rows[next].branch;
		if branch.slash.is_none() && self.selected != Some(branch.files.start) {
			return Some(Pick::File(branch.files.start));
		}
		// Moving onto a folder (or back to the current file) only moves list
		// focus.
		self.set_cursor(ui, next);
		None
	}
}
