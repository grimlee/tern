//! The Files block's stage: List rows, Grid tile rows, Miller column rows and
//! the Gallery strip (a filmstrip, or rows of items once dragged taller),
//! drawn declaratively through retained `<VirtualList>`
//! components so a folder of any size mounts only what shows while keeping row
//! identity, focus, scroll offsets and hover intact.

use std::{
	hash::{Hash, Hasher},
	path::{Path, PathBuf},
	rc::Rc,
};

use stencil_files::model::Load;
use stencil_i18n::tr;
use stencil_ui::{
	Document, Event, EventKind, ItemSelection, Key, Modifiers, NodeId, PointerButton, PointerType,
	RetainedComponent, ScrollBlock, Tag, css::Length, ui,
};
use tern_icons::Icon;

use super::{
	ExplorerView,
	model::{EntryItem, format_mtime, format_size, git_badge, group_entries, sort_entries},
	thumbs::ThumbSlot,
	views::{self, DetailAct, Divider, Grip, PaneAct},
};
use crate::{
	session::{
		explorer::{ExplorerBlock, MAX_STRIP_ROWS, SortKey, ViewMode},
		hosts::HostId,
	},
	view::Tern,
};

/// Heights of a List row and of a group header, in the sheet's px
/// (`.ex-row`, `.ex-group-head`).
const ROW_H: f32 = 28.0;
const GROUP_H: f32 = 30.0;
/// Grid: the gap between tiles and the scroller's side padding
/// (`.ex-grid-row`, `.ex-grid-scroll`).
const TILE_GAP: f32 = 8.0;
const GRID_PAD: f32 = 24.0;
/// Pitch of Miller rows and of filmstrip items (`.ex-col-row`,
/// `.ex-strip-item`).
const COLUMN_ROW: f32 = 27.0;
const STRIP_ITEM: f32 = 86.0;
/// Pitch of a wrapped strip's rows (`.ex-strip-row`), and what the strip
/// adds around them (`.ex-gal-strip` padding).
const STRIP_ROW: f32 = 82.0;
const STRIP_FRAME: f32 = 10.0;
/// The strip's side padding and the gap between a wrapped row's items.
const STRIP_PAD: f32 = 24.0;
const STRIP_GAP: f32 = 8.0;

/// What the stage builders read.
pub(super) struct Cx<'a> {
	pub(super) host:     HostId,
	pub(super) block:    &'a ExplorerBlock,
	/// Paths cut to the clipboard, drawn dimmed.
	pub(super) cut:      &'a [PathBuf],
	pub(super) now_secs: i64,
}

/// Typed actions emitted by stage items and headers up to the pane root.
#[derive(Clone)]
pub(super) enum StageAct {
	ItemPress { idx: usize, entry: EntryItem, press: Press },
	ColumnPress { last: Option<usize>, entry: EntryItem, press: Press },
	BackgroundMenu { x: f32, y: f32 },
	ToggleSort(SortKey),
}

/// A press on an item, as its listener saw it ([`Press::of`]).
#[derive(Clone, Copy, Debug)]
pub(super) struct Press {
	pub(super) button: PointerButton,
	pub(super) clicks: u32,
	pub(super) mods:   Modifiers,
	/// A finger's: it arms no drag.
	pub(super) touch:  bool,
	pub(super) x:      f32,
	pub(super) y:      f32,
}

impl Press {
	/// `ev` as an item's press, `None` when it isn't one. A finger's primary
	/// press is its tap (`Click`), so a swipe that starts on an item scrolls
	/// the view instead of selecting, opening or dragging the item; every
	/// other press is its `PointerDown`.
	fn of(ev: &Event) -> Option<Self> {
		let touch = ev.pointer.kind == PointerType::Touch;
		let tap = touch && ev.button == PointerButton::Primary;
		(tap == (ev.kind == EventKind::Click)).then_some(Self {
			button: ev.button,
			clicks: ev.clicks,
			mods: ev.mods,
			touch,
			x: ev.x,
			y: ev.y,
		})
	}
}

/// Actions emitted by [`RenameField`].
#[derive(Clone)]
pub(super) enum RenameAct {
	Commit(PathBuf, String),
	Cancel,
	ClearFocusNeed,
	Blur(PathBuf, String),
}

/// What the stage shows in place of entries.
#[derive(Clone, Hash, PartialEq, Eq)]
pub(super) enum Card {
	Loading,
	Failed(String),
	Empty(String, String),
}

/// Bookkeeping kept on [`ExplorerView`] for row-of-tiles keyboard stepping
/// and stage layout.
#[derive(Default)]
pub(super) struct Stage {
	/// Layout lines of the current List, Grid or wrapped Gallery strip.
	lines:            Vec<LineSpan>,
	/// The line showing each index into `visible`.
	line_of:          Vec<usize>,
	/// The stage's width in the sheet's px, as last laid out.
	pub(super) width: f32,
	/// Tiles per row of the Grid or the wrapped Gallery strip as laid out; 0
	/// when entries don't lay out in rows of tiles.
	pub(super) cols:  usize,
}

#[derive(Clone, Copy)]
enum LineSpan {
	Group,
	Row,
	Tiles { at: usize, len: usize },
}

impl Stage {
	/// The index into `visible` one Grid row down (or up) from `cursor`, in
	/// the same column or the row's last; across group headers, `None` past
	/// the first and last rows.
	pub(super) fn grid_step(&self, cursor: usize, down: bool) -> Option<usize> {
		let line = *self.line_of.get(cursor)?;
		let LineSpan::Tiles { at, .. } = *self.lines.get(line)? else {
			return None;
		};
		let tiles = |line: &LineSpan| match *line {
			LineSpan::Tiles { at, len } => Some((at, len)),
			LineSpan::Group | LineSpan::Row => None,
		};
		let (next, len) = if down {
			self.lines.get(line + 1..)?.iter().find_map(tiles)
		} else {
			self.lines[..line].iter().rev().find_map(tiles)
		}?;
		Some(next + (cursor - at).min(len - 1))
	}

	/// Whether entries lay out in rows of tiles (the Grid, the wrapped Gallery
	/// strip), which Up and Down step through.
	pub(super) const fn tiled(&self) -> bool {
		self.cols != 0
	}

	/// Records the stage's laid-out `width` (the sheet's px); whether its rows
	/// of tiles now fit a different number per row.
	pub(super) fn set_width(&mut self, block: &ExplorerBlock, width: f32) -> bool {
		self.width = width;
		self.tiled()
			&& tile_cols(block.mode, block.grid_size, block.strip_rows, width) != Some(self.cols)
	}
}

/// Tiles per row a stage `width` (the sheet's px) wide fits in `mode`: the
/// Grid's at least `grid_size` px wide, or the Gallery strip's once it wraps
/// (`strip_rows` > 1); `None` when entries don't lay out in rows of tiles.
fn tile_cols(mode: ViewMode, grid_size: u16, strip_rows: u8, width: f32) -> Option<usize> {
	match mode {
		ViewMode::Grid => Some(grid_cols(width, grid_size)),
		ViewMode::Gallery if strip_rows > 1 => Some(
			((width - STRIP_PAD + STRIP_GAP) / STRIP_ITEM)
				.floor()
				.max(1.0) as usize,
		),
		ViewMode::Gallery | ViewMode::List | ViewMode::Columns => None,
	}
}

/// Height of a Gallery strip `rows` tall, in the sheet's px.
pub(super) fn strip_height(rows: u8) -> f32 {
	STRIP_FRAME + STRIP_ROW * f32::from(rows)
}

/// The whole rows a Gallery strip dragged to `height` (the sheet's px)
/// shows, from one to [`MAX_STRIP_ROWS`].
pub(super) fn strip_rows_at(height: f32) -> u8 {
	((height - STRIP_FRAME) / STRIP_ROW)
		.round()
		.clamp(1.0, f32::from(MAX_STRIP_ROWS)) as u8
}

/// Grid tiles per row in a stage `width` (the sheet's px) wide, for tiles
/// at least `tile` px wide.
pub(super) fn grid_cols(width: f32, tile: u16) -> usize {
	let tile = f32::from(tile) + TILE_GAP;
	((width - GRID_PAD + TILE_GAP) / tile).floor().max(1.0) as usize
}

/// Height of a Grid tile's art for tiles `tile` px wide (`--ex-art-h`).
fn art_h(tile: u16) -> f32 {
	((f32::from(tile) - 12.0) * 0.75).round()
}

/// Pitch of a Grid tile row: the tile (padding, art, name, size; see
/// `.ex-tile`) and the gap under it.
fn tile_row_h(tile: u16) -> f32 {
	art_h(tile) + 57.0 + TILE_GAP
}

/// The card the stage shows instead of entries, if any.
pub(super) fn card(view: &ExplorerView, block: &ExplorerBlock, rec: bool) -> Option<Card> {
	if let Some(error) = &view.error {
		return Some(Card::Failed(error.clone()));
	}
	if !view.visible.is_empty() {
		return None;
	}
	if matches!(view.load, Load::Unloaded | Load::Loading) {
		return Some(Card::Loading);
	}
	Some(if rec {
		Card::Empty(
			tr!("files_carly.explorer.no_matching_files").into_owned(),
			tr!("files_carly.explorer.try_a_shorter_search_query_or_clear_the_filter").into_owned(),
		)
	} else if block.mode == ViewMode::Columns {
		return None;
	} else if !view.filter.is_empty() {
		Card::Empty(
			tr!("files_carly.explorer.no_matching_items").into_owned(),
			tr!("files_carly.explorer.nothing_in_this_folder_matches_your_filter").into_owned(),
		)
	} else {
		Card::Empty(
			tr!("files_carly.explorer.this_folder_is_empty").into_owned(),
			tr!("files_carly.explorer.create_a_new_folder_or_file_from_the_toolbar_or_context_menu")
				.into_owned(),
		)
	})
}

/// Metadata shown under the Miller preview column.
#[derive(Clone, PartialEq)]
pub(super) struct ColMetaProps {
	pub(super) title: Option<(String, String, bool)>,
}

/// Header + optional folder placeholder shown in Gallery mode.
#[derive(Clone, PartialEq)]
pub(super) struct GalHeadProps {
	pub(super) item: Option<GalHeadItem>,
}

#[derive(Clone, PartialEq)]
pub(super) struct GalHeadItem {
	pub(super) icon:    Icon,
	pub(super) name:    String,
	pub(super) summary: String,
	pub(super) is_dir:  bool,
}

#[derive(Clone, PartialEq)]
pub(super) struct GalFolderProps {
	pub(super) icon: Icon,
	pub(super) name: String,
	pub(super) sub:  String,
}

#[derive(Clone)]
pub(super) struct RenameData {
	pub(super) path:        PathBuf,
	pub(super) name:        String,
	pub(super) stem_len:    Option<usize>,
	pub(super) needs_focus: bool,
}

#[derive(Clone)]
pub(super) struct RowData {
	pub(super) idx:     usize,
	pub(super) entry:   EntryItem,
	pub(super) date:    String,
	pub(super) size:    String,
	pub(super) rel_dir: Option<String>,
	pub(super) cut:     bool,
	pub(super) sel:     bool,
	pub(super) cur:     bool,
	pub(super) rename:  Option<RenameData>,
}

#[derive(Clone)]
pub(super) struct TileData {
	pub(super) key:    u64,
	pub(super) idx:    usize,
	pub(super) entry:  EntryItem,
	pub(super) sub:    String,
	pub(super) cut:    bool,
	pub(super) sel:    bool,
	pub(super) cur:    bool,
	pub(super) rename: Option<RenameData>,
}

#[derive(Clone)]
pub(super) struct LineEntry {
	pub(super) key:    u64,
	pub(super) stamp:  u64,
	pub(super) height: f32,
	pub(super) kind:   LineKind,
}

#[derive(Clone)]
pub(super) enum LineKind {
	Group { title: String, count: usize },
	Row(RowData),
	Tiles(Vec<TileData>),
}

#[derive(Clone)]
pub(super) struct StripItemData {
	pub(super) key:   u64,
	pub(super) stamp: u64,
	pub(super) idx:   usize,
	pub(super) entry: EntryItem,
	pub(super) cut:   bool,
	pub(super) sel:   bool,
	pub(super) cur:   bool,
}

#[derive(Clone, Default)]
pub(super) struct StageData {
	pub(super) lines:      Vec<LineEntry>,
	pub(super) strip:      Vec<StripItemData>,
	/// The wrapped strip's rows (key, stamp), each `StageProps::cols` items
	/// of `strip`; empty while the strip is a filmstrip.
	pub(super) strip_rows: Vec<(u64, u64)>,
}

#[derive(Clone)]
pub(super) struct ColRowData {
	pub(super) key:   u64,
	pub(super) stamp: u64,
	pub(super) entry: EntryItem,
	pub(super) last:  Option<usize>,
	pub(super) anc:   bool,
	pub(super) cut:   bool,
	pub(super) sel:   bool,
	pub(super) cur:   bool,
}

#[derive(Clone)]
pub(super) struct ColumnProps {
	pub(super) key:       u64,
	/// The folder the column lists.
	pub(super) dir:       PathBuf,
	pub(super) rows:      Rc<Vec<ColRowData>>,
	pub(super) pin_at:    Option<usize>,
	pub(super) reveal_at: Option<usize>,
	pub(super) ancestor:  bool,
	pub(super) zoom:      f32,
}

#[derive(Clone)]
pub(super) struct StageProps {
	/// The folder the stage shows (searches under, in a recursive search).
	pub(super) dir:              PathBuf,
	pub(super) card:             Option<Card>,
	pub(super) mode:             ViewMode,
	pub(super) rec:              bool,
	pub(super) sort:             SortKey,
	pub(super) descending:       bool,
	pub(super) grid_size:        u16,
	pub(super) cols:             usize,
	pub(super) zoom:             f32,
	pub(super) data:             Rc<StageData>,
	pub(super) columns:          Vec<ColumnProps>,
	pub(super) col_meta:         Option<ColMetaProps>,
	pub(super) show_col_preview: bool,
	pub(super) gal_head:         Option<GalHeadProps>,
	pub(super) gal_folder:       Option<GalFolderProps>,
	pub(super) strip_rows:       u8,
	pub(super) pin_at:           Option<usize>,
	pub(super) reveal_at:        Option<usize>,
}

impl StageProps {
	/// Tiles per row a stage `width` (the sheet's px) wide fits, `None` when
	/// what it shows doesn't lay out in rows of tiles.
	fn tile_cols(&self, width: f32) -> Option<usize> {
		if self.rec || self.card.is_some() {
			return None;
		}
		tile_cols(self.mode, self.grid_size, self.strip_rows, width)
	}

	pub(super) fn preview_mode(&self) -> Option<ViewMode> {
		if self.rec || self.card.is_some() {
			return None;
		}
		match self.mode {
			ViewMode::Columns => Some(ViewMode::Columns),
			ViewMode::Gallery if self.gal_folder.is_none() => Some(ViewMode::Gallery),
			_ => None,
		}
	}
}

impl Default for StageProps {
	fn default() -> Self {
		Self {
			dir:              PathBuf::new(),
			card:             Some(Card::Loading),
			mode:             ViewMode::List,
			rec:              false,
			sort:             SortKey::Name,
			descending:       false,
			grid_size:        96,
			cols:             1,
			zoom:             1.0,
			data:             Rc::new(StageData::default()),
			columns:          Vec::new(),
			col_meta:         None,
			show_col_preview: false,
			gal_head:         None,
			gal_folder:       None,
			strip_rows:       1,
			pin_at:           None,
			reveal_at:        None,
		}
	}
}

/// Builds [`StageProps`] from the current [`ExplorerView`] state and updates
/// [`ExplorerView::stage`] layout tracking (`lines`, `line_of`, `cols`).
pub(super) fn build_stage_props(
	view: &mut ExplorerView,
	cx: &Cx,
	zoom: f32,
	card: Option<Card>,
	col_meta: Option<ColMetaProps>,
	(show_col_preview, gal_head, gal_folder): (bool, Option<GalHeadProps>, Option<GalFolderProps>),
) -> StageProps {
	let block = cx.block;
	let rec = view.recursive_search && !view.filter.is_empty();
	let grid = block.mode == ViewMode::Grid && !rec;
	let cols = if card.is_none() && !rec {
		tile_cols(block.mode, block.grid_size, block.strip_rows, view.stage.width).unwrap_or(0)
	} else {
		0
	};
	if cols != 0 && view.stage.cols != 0 && view.stage.cols != cols {
		view.scroll_cursor_into_view = true;
	}
	view.stage.cols = cols;

	let rename_path = view.renaming.as_deref();
	let rename_focus = view.rename_needs_focus;
	let rename_for = |entry: &EntryItem| -> Option<RenameData> {
		let target = rename_path?;
		if target != entry.path {
			return None;
		}
		let stem_len = (!entry.is_dir())
			.then(|| Path::file_stem(&entry.path))
			.flatten()
			.map(|s| s.to_string_lossy().chars().count());
		Some(RenameData {
			path: entry.path.clone(),
			name: entry.name.clone(),
			stem_len,
			needs_focus: rename_focus,
		})
	};

	let mut data = StageData::default();
	let mut columns = Vec::new();
	let mut line_of = Vec::new();
	let mut spans = Vec::new();

	if card.is_none() {
		if rec || block.mode == ViewMode::List || grid {
			let cols = cols.max(1);
			let groups = if rec {
				vec![super::model::EntryGroup {
					title:   String::new(),
					indices: (0..view.visible.len()).collect(),
				}]
			} else {
				group_entries(&view.visible, block.group, cx.now_secs)
			};
			line_of = vec![0; view.visible.len()];
			let tile_h = tile_row_h(block.grid_size);
			for group in groups {
				if !group.title.is_empty() {
					let key = stencil_hash::hash(("group", &group.title));
					let count = group.indices.len();
					let stamp = stencil_hash::hash((&group.title, count));
					spans.push(LineSpan::Group);
					data.lines.push(LineEntry {
						key,
						stamp,
						height: GROUP_H,
						kind: LineKind::Group { title: group.title, count },
					});
				}
				if grid {
					for chunk in group.indices.chunks(cols) {
						let at = chunk[0];
						for &i in chunk {
							line_of[i] = spans.len();
						}
						spans.push(LineSpan::Tiles { at, len: chunk.len() });
						let key = stencil_hash::hash((
							"tiles",
							&view.visible[at].path,
							chunk.len(),
							block.grid_size,
						));
						let mut hasher = stencil_hash::hasher();
						let mut tiles = Vec::with_capacity(chunk.len());
						for &idx in chunk {
							let entry = &view.visible[idx];
							let cut = cx.cut.contains(&entry.path);
							let sel = view.selected.contains(&entry.path);
							let cur = view.cursor == Some(idx);
							let rename = rename_for(entry);
							let sub = if entry.is_dir() {
								tr!("files_carly.files_phone_acts.folder").into_owned()
							} else if entry.has_meta {
								format_size(entry.size)
							} else {
								entry.display_kind().into_owned()
							};
							entry_stamp(entry).hash(&mut hasher);
							(cx.host, idx, cut, sel, cur, rename.is_some()).hash(&mut hasher);
							tiles.push(TileData {
								key: stencil_hash::hash(&entry.path),
								idx,
								entry: entry.clone(),
								sub,
								cut,
								sel,
								cur,
								rename,
							});
						}
						data.lines.push(LineEntry {
							key,
							stamp: hasher.finish(),
							height: tile_h,
							kind: LineKind::Tiles(tiles),
						});
					}
				} else {
					for idx in group.indices {
						line_of[idx] = spans.len();
						spans.push(LineSpan::Row);
						let entry = &view.visible[idx];
						let cut = cx.cut.contains(&entry.path);
						let sel = view.selected.contains(&entry.path);
						let cur = view.cursor == Some(idx);
						let rename = rename_for(entry);
						let rel_dir = rec
							.then(|| String::from_utf8_lossy(&entry.rel).into_owned())
							.and_then(|r| r.rsplit_once('/').map(|(d, _)| format!("{d}/")));
						let date = format_mtime(entry.mtime, entry.has_meta, cx.now_secs);
						let size = if entry.is_dir() || !entry.has_meta {
							String::from("—")
						} else {
							format_size(entry.size)
						};
						let key = stencil_hash::hash(&entry.path);
						let stamp = stencil_hash::hash((
							entry_stamp(entry),
							cut,
							sel,
							cur,
							rename.is_some(),
							&date,
							&rel_dir,
						));
						data.lines.push(LineEntry {
							key,
							stamp,
							height: ROW_H,
							kind: LineKind::Row(RowData {
								idx,
								entry: entry.clone(),
								date,
								size,
								rel_dir,
								cut,
								sel,
								cur,
								rename,
							}),
						});
					}
				}
			}
		} else if block.mode == ViewMode::Columns {
			let chain = view.backend.column_chain();
			let last = chain.len().saturating_sub(1);
			for (c, (dir, rel, active)) in chain.into_iter().enumerate() {
				let col_key = stencil_hash::hash((c, &rel));
				let (rows_vec, reveal_at) = if c == last {
					let rows_vec: Vec<ColRowData> = view
						.visible
						.iter()
						.enumerate()
						.map(|(idx, entry)| {
							let cut = cx.cut.contains(&entry.path);
							let sel = view.selected.contains(&entry.path);
							let cur = view.cursor == Some(idx);
							let key = stencil_hash::hash(&entry.path);
							let stamp = stencil_hash::hash((entry_stamp(entry), cut, sel, cur, false));
							ColRowData {
								key,
								stamp,
								entry: entry.clone(),
								last: Some(idx),
								anc: false,
								cut,
								sel,
								cur,
							}
						})
						.collect();
					(rows_vec, None)
				} else {
					let (_, _, mut items) =
						view
							.backend
							.entries_in(&rel, block.show_hidden, block.show_ignored);
					sort_entries(&mut items, block.sort, block.descending, block.folders_first);
					let reveal_at = items
						.iter()
						.position(|e| active.as_deref() == Some(e.raw.as_slice()));
					let rows_vec: Vec<ColRowData> = items
						.into_iter()
						.map(|entry| {
							let anc = active.as_deref() == Some(entry.raw.as_slice());
							let cut = cx.cut.contains(&entry.path);
							let key = stencil_hash::hash(&entry.path);
							let stamp = stencil_hash::hash((entry_stamp(&entry), cut, false, false, anc));
							ColRowData { key, stamp, entry, last: None, anc, cut, sel: false, cur: false }
						})
						.collect();
					(rows_vec, reveal_at)
				};
				columns.push(ColumnProps {
					key: col_key,
					dir,
					rows: Rc::new(rows_vec),
					pin_at: None,
					reveal_at,
					ancestor: c != last,
					zoom,
				});
			}
		} else {
			data.strip = view
				.visible
				.iter()
				.enumerate()
				.map(|(idx, entry)| {
					let cut = cx.cut.contains(&entry.path);
					let sel = view.selected.contains(&entry.path);
					let cur = view.cursor == Some(idx);
					let key = stencil_hash::hash(&entry.path);
					let stamp = stencil_hash::hash((entry_stamp(entry), cx.host, idx, cut, sel, cur));
					StripItemData { key, stamp, idx, entry: entry.clone(), cut, sel, cur }
				})
				.collect();
			if cols != 0 {
				line_of = (0..data.strip.len()).map(|idx| idx / cols).collect();
				for (row, items) in data.strip.chunks(cols).enumerate() {
					spans.push(LineSpan::Tiles { at: row * cols, len: items.len() });
					let key = stencil_hash::hash(("strip", items[0].key, items.len()));
					let mut hasher = stencil_hash::hasher();
					for item in items {
						item.stamp.hash(&mut hasher);
					}
					data.strip_rows.push((key, hasher.finish()));
				}
			}
		}
	}

	view.stage.lines = spans;
	view.stage.line_of = line_of;

	// Pin and scroll tracking for List / Grid / Gallery / active Miller column.
	let item_pos = |idx: usize| -> Option<usize> {
		if rec || block.mode == ViewMode::List || cols != 0 {
			view.stage.line_of.get(idx).copied()
		} else {
			Some(idx)
		}
	};
	let renamed = view
		.renaming
		.as_deref()
		.and_then(|p| view.visible.iter().position(|e| e.path == p))
		.and_then(item_pos);
	let reveal_at = if renamed.is_some() && view.rename_needs_focus {
		renamed
	} else if std::mem::take(&mut view.scroll_cursor_into_view) {
		view.cursor.and_then(item_pos)
	} else {
		None
	};

	if block.mode == ViewMode::Columns
		&& !rec
		&& let Some(last_col) = columns.last_mut()
	{
		last_col.pin_at = renamed;
		last_col.reveal_at = reveal_at;
	}

	StageProps {
		dir: block.dir.clone(),
		card,
		mode: block.mode,
		rec,
		sort: block.sort,
		descending: block.descending,
		grid_size: block.grid_size,
		cols: cols.max(1),
		zoom,
		data: Rc::new(data),
		columns,
		col_meta,
		show_col_preview,
		gal_head,
		gal_folder,
		strip_rows: block.strip_rows,
		pin_at: renamed,
		reveal_at,
	}
}

fn entry_stamp(e: &EntryItem) -> u64 {
	stencil_hash::hash((
		(&e.path, e.size, e.mtime, e.mode, e.has_meta),
		(e.status, e.kind_label, stencil_i18n::revision()),
		(e.is_ignored(), e.is_hidden(), e.is_link()),
	))
}

/// Inline rename `<input>` inside List rows and Grid tiles.
struct RenameField;

impl RenameField {
	fn focus(doc: &mut Document, root: NodeId) {
		doc.after_layout(root, move |doc| {
			let Some(props) = doc.component_state::<Self>(root).filter(|p| p.needs_focus) else {
				return;
			};
			let stem = props.stem_len;
			doc.focus(root);
			match stem {
				Some(end) => doc.select_input_range(root, 0, end),
				None => doc.select_input(root),
			}
			doc.emit(root, RenameAct::ClearFocusNeed);
		});
	}
}

impl RetainedComponent for RenameField {
	type Action = std::convert::Infallible;
	type Props<'a> = RenameData;
	type State = RenameData;

	fn mount(doc: &mut Document, parent: NodeId, props: RenameData) -> (NodeId, RenameData) {
		let root = ui!(retain doc, parent =>
			<input class="ex-ren" type="text"
				on:pointerdown={|_, ev| ev.stop()}
				on:keydown={|doc, ev| {
					match ev.key {
						Some(Key::Enter) => {
							ev.prevent();
							ev.stop();
							if let Some(path) = doc.component_state::<RenameField>(ev.current).map(|s| s.path.clone()) {
								let val = doc.input_value(ev.current).to_owned();
								doc.emit(ev.current, RenameAct::Commit(path, val));
							}
						},
						Some(Key::Escape) => {
							ev.prevent();
							ev.stop();
							doc.emit(ev.current, RenameAct::Cancel);
						},
						_ => {},
					}
				}}
				on:blur={|doc, ev| {
					if let Some(path) = doc.component_state::<RenameField>(ev.current).map(|s| s.path.clone()) {
						let val = doc.input_value(ev.current).to_owned();
						doc.emit(ev.current, RenameAct::Blur(path, val));
					}
				}}/>
		);
		doc.set_input_value(root, &props.name);
		if props.needs_focus {
			Self::focus(doc, root);
		}
		(root, props)
	}

	fn patch(doc: &mut Document, root: NodeId, state: &mut RenameData, props: RenameData) {
		let changed = state.path != props.path;
		if changed {
			doc.set_input_value(root, &props.name);
		}
		if props.needs_focus && (changed || !state.needs_focus) {
			Self::focus(doc, root);
		}
		*state = props;
	}
}

/// One Grid tile, mounted declaratively inside a `<div class="ex-grid-row">`.
struct TileCard;

impl RetainedComponent for TileCard {
	type Action = std::convert::Infallible;
	type Props<'a> = TileData;
	type State = TileData;

	fn mount(doc: &mut Document, parent: NodeId, props: TileData) -> (NodeId, TileData) {
		let root = doc.create(Tag::Div);
		doc.append(parent, root);
		(root, props)
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut TileData, props: TileData) {
		*state = props;
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut TileData) {
		let entry = &state.entry;
		ui!(patch doc, root =>
			<div class="ex-tile" class:cut={state.cut} class:ign={entry.is_ignored()}
				class:hid={entry.is_hidden()} class:sel={state.sel} class:cur={state.cur}
				role="option" aria-selected={if state.sel { "true" } else { "false" }}
				title={entry.name.clone()}
				on:pointerdown={|doc, ev| {
					ev.stop();
					Self::press(doc, ev);
				}}
				on:click={|doc, ev| Self::press(doc, ev)}>
				<div class="ex-tile-art">
					<span class="ex-tile-ico" aria-hidden="true"><i:{entry.icon}/></span>
					if entry.is_thumbnailable() {
						<ThumbSlot props={(entry, false)}/>
					}
					if let Some((letter, tone)) = git_badge(entry.status) {
						<span class={format!("ex-tile-git {tone}")}>{letter}</span>
					}
				</div>
				<div class="ex-tile-lbl">
					if let Some(ref ren) = state.rename {
						<RenameField props={ren.clone()}/>
					} else {
						<span class="ex-tile-name">{entry.name.clone()}</span>
					}
				</div>
				<div class="ex-tile-sub">{state.sub.clone()}</div>
			</div>
		);
	}
}

impl TileCard {
	/// Emits [`StageAct::ItemPress`] when `ev` is the tile's [`Press`].
	fn press(doc: &mut Document, ev: &Event) {
		if let Some(press) = Press::of(ev)
			&& let Some(st) = doc.component_state::<Self>(ev.current)
		{
			let act = StageAct::ItemPress { idx: st.idx, entry: st.entry.clone(), press };
			doc.emit(ev.current, act);
		}
	}
}

/// One Gallery strip item, in a filmstrip cell or a wrapped row.
struct StripCard;

impl RetainedComponent for StripCard {
	type Action = std::convert::Infallible;
	type Props<'a> = StripItemData;
	type State = StripItemData;

	fn mount(doc: &mut Document, parent: NodeId, props: StripItemData) -> (NodeId, StripItemData) {
		let root = doc.create(Tag::Div);
		doc.append(parent, root);
		(root, props)
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut StripItemData, props: StripItemData) {
		*state = props;
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut StripItemData) {
		let entry = &state.entry;
		ui!(patch doc, root =>
			<div class="ex-strip-item" class:cut={state.cut} class:sel={state.sel} class:cur={state.cur}
				role="option" aria-selected={if state.sel { "true" } else { "false" }}
				title={entry.name.clone()}
				on:pointerdown={|doc, ev| {
					ev.stop();
					Self::press(doc, ev);
				}}
				on:click={|doc, ev| Self::press(doc, ev)}>
				<div class="ex-strip-art">
					<span class="ex-strip-ico" aria-hidden="true"><i:{entry.icon}/></span>
					if entry.is_thumbnailable() {
						<ThumbSlot props={(entry, true)}/>
					}
				</div>
				<div class="ex-strip-lbl">{entry.name.clone()}</div>
			</div>
		);
	}
}

impl StripCard {
	/// Emits [`StageAct::ItemPress`] when `ev` is the item's [`Press`].
	fn press(doc: &mut Document, ev: &Event) {
		if let Some(press) = Press::of(ev)
			&& let Some(st) = doc.component_state::<Self>(ev.current)
		{
			let act = StageAct::ItemPress { idx: st.idx, entry: st.entry.clone(), press };
			doc.emit(ev.current, act);
		}
	}
}

/// One Miller column (`<div class="ex-col">`) containing a virtualized listbox.
struct ColumnPane;

impl ColumnPane {
	/// Emits [`StageAct::ColumnPress`] when `ev` is the press of the row at
	/// `index`.
	fn press(doc: &mut Document, ev: &Event, index: usize) {
		let Some(press) = Press::of(ev) else {
			return;
		};
		let Some(col) = doc
			.inclusive_ancestors(ev.current)
			.find_map(|n| doc.component_state::<Self>(n))
		else {
			return;
		};
		if let Some(r) = col.rows.get(index) {
			let act = StageAct::ColumnPress { last: r.last, entry: r.entry.clone(), press };
			doc.emit(ev.current, act);
		}
	}
}

fn reveal(doc: &mut Document, list: NodeId, at: usize) {
	doc.after_layout(list, move |doc| doc.reveal_item(list, at, ScrollBlock::Nearest));
}

impl RetainedComponent for ColumnPane {
	type Action = std::convert::Infallible;
	type Props<'a> = ColumnProps;
	type State = ColumnProps;

	fn mount(doc: &mut Document, parent: NodeId, props: ColumnProps) -> (NodeId, ColumnProps) {
		let root = doc.create(Tag::Div);
		doc.append(parent, root);
		(root, props)
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut ColumnProps, props: ColumnProps) {
		*state = props;
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut ColumnProps) {
		let zoom = state.zoom;
		let rows = Rc::clone(&state.rows);
		let row_data = Rc::clone(&rows);
		let mut list = None;
		ui!(patch doc, root =>
			<div class="ex-col">
				<VirtualList ref={&mut list} class="ex-col-rows" role="listbox"
					selection={ItemSelection::Widget}
					rows={rows.iter().map(|r| (r.key, r.stamp))}
					estimate={move |_, _| zoom * COLUMN_ROW}>
					|index, _key| <div class="ex-col-row"
						class:anc={row_data[index].anc}
						class:cut={row_data[index].cut}
						class:ign={row_data[index].entry.is_ignored()}
						class:sel={row_data[index].sel}
						class:cur={row_data[index].cur}
						role="option"
						aria-selected={if row_data[index].sel { "true" } else { "false" }}
						on:pointerdown={move |doc, ev| {
							ev.stop();
							Self::press(doc, ev, index);
						}}
						on:click={move |doc, ev| Self::press(doc, ev, index)}>
						<span class="ex-row-ico" aria-hidden="true"><i:{row_data[index].entry.icon}/></span>
						<span class="ex-col-name">{row_data[index].entry.name.clone()}</span>
						if row_data[index].entry.is_dir() {
							<span class="ex-col-chev" aria-hidden="true"><i:chev-r/></span>
						} else if let Some((letter, tone)) = git_badge(row_data[index].entry.status) {
							<span class={format!("ex-git-b {tone}")}>{letter}</span>
						}
					</div>
				</VirtualList>
			</div>
		);
		if let Some(list) = list {
			doc.pin_item(list, state.pin_at);
			// A user may scroll an ancestor independently. Only reveal it
			// again when its active child changes.
			let ancestor = state.ancestor.then_some(state.reveal_at).flatten();
			doc.memo::<ColumnPane, _>(list, ancestor, |doc, list| {
				if let Some(at) = ancestor {
					reveal(doc, list, at);
				}
			});
			if !state.ancestor
				&& let Some(at) = state.reveal_at.take()
			{
				reveal(doc, list, at);
			}
		}
	}
}

/// Retained Files stage (`.ex-stage`).
pub(super) struct StagePane;

impl StagePane {
	/// Emits [`StageAct::ItemPress`] when `ev` is the press of the list row at
	/// line `index`.
	fn press(doc: &mut Document, ev: &Event, index: usize) {
		let Some(press) = Press::of(ev) else {
			return;
		};
		let Some(st) = doc
			.inclusive_ancestors(ev.current)
			.find_map(|n| doc.component_state::<Self>(n))
		else {
			return;
		};
		if let Some(LineKind::Row(r)) = st.data.lines.get(index).map(|l| &l.kind) {
			let act = StageAct::ItemPress { idx: r.idx, entry: r.entry.clone(), press };
			doc.emit(ev.current, act);
		}
	}
}

impl RetainedComponent for StagePane {
	type Action = std::convert::Infallible;
	type Props<'a> = StageProps;
	type State = StageProps;

	fn mount(doc: &mut Document, parent: NodeId, props: StageProps) -> (NodeId, StageProps) {
		let root = doc.create(Tag::Div);
		doc.append(parent, root);
		doc.observe_size(root, |doc, node, size| {
			let should_emit = doc.component_state::<StagePane>(node).is_some_and(|st| {
				st.tile_cols(size.w / st.zoom.max(0.5))
					.is_some_and(|cols| cols != st.cols)
			});
			if should_emit {
				doc.emit(node, PaneAct::FitWidth(size.w));
			}
		});
		(root, props)
	}

	fn slot(doc: &Document, root: NodeId, props: &StageProps) -> NodeId {
		let path = match props.preview_mode() {
			Some(ViewMode::Columns) => ["ex-columns", "ex-col-pv", "ex-col-pv-view"],
			Some(ViewMode::Gallery) => ["ex-gal", "ex-gal-stage", "ex-gal-view"],
			_ => return root,
		};
		views::part(doc, root, &path).unwrap_or(root)
	}

	fn patch(doc: &mut Document, root: NodeId, state: &mut StageProps, props: StageProps) {
		// Entering rows of tiles: measure the width they wrap at again.
		let tiled = |p: &StageProps| p.tile_cols(0.0).is_some();
		let entering = tiled(&props) && (!tiled(state) || state.mode != props.mode);
		*state = props;
		if entering {
			doc.renotify_size(root);
		}
	}

	fn render(doc: &mut Document, root: NodeId, props: &mut StageProps) {
		let zoom = props.zoom;
		let list_data = Rc::clone(&props.data);
		let list_rows = Rc::clone(&props.data);
		let list_est = Rc::clone(&props.data);
		let strip_data = Rc::clone(&props.data);
		let strip_rows = Rc::clone(&props.data);
		let wrapped = !props.data.strip_rows.is_empty();
		let cols = props.cols;
		let mut list = None;

		ui!(patch doc, root =>
			<div class="ex-stage">
				if let Some(ref card) = props.card {
					match card {
						Card::Loading => <div class="ex-skel-wrap">
							for i in 0..8usize, key = i {
								<div class="ex-skel-row">
									<span class="ex-skel-bar" style:width={Length::Percent(28.0 + ((i * 19) % 34) as f32)}/>
								</div>
							}
						</div>,
						Card::Failed(error) => <div class="ex-state">
							<span class="ex-state-ico" aria-hidden="true"><i:warn/></span>
							<div class="ex-state-title">{tr!("files_carly.explorer.cannot_open_folder")}</div>
							<div class="ex-state-sub">{error.clone()}</div>
						</div>,
						Card::Empty(title, detail) => <div class="ex-state">
							<span class="ex-state-ico" aria-hidden="true"><i:folder/></span>
							<div class="ex-state-title">{title.as_str()}</div>
							<div class="ex-state-sub">{detail.as_str()}</div>
						</div>,
					}
				} else if props.rec || props.mode == ViewMode::List {
					<div class="ex-list-wrap">
						<div class="ex-cols-head" role="row">
							for (key, label, col_cls) in [
								(SortKey::Name, SortKey::Name.label(), "ex-ch-name"),
								(SortKey::Modified, SortKey::Modified.label(), "ex-ch-date"),
								(SortKey::Size, SortKey::Size.label(), "ex-ch-size"),
								(SortKey::Kind, SortKey::Kind.label(), "ex-ch-kind"),
							], key = key {
								<button class={format!("ex-ch {col_cls}")} class:on={props.sort == key} type="button"
									on:click={StageAct::ToggleSort(key)}>
									<span class="ex-ch-lbl">{format!("{label}{}", match (props.sort == key, props.descending) {
										(false, _) => "",
										(true, false) => " ↑",
										(true, true) => " ↓",
									})}</span>
								</button>
							}
						</div>
						<div class="ex-list-body"
							on:pointerdown={|doc, ev| {
								if ev.button == PointerButton::Secondary {
									ev.stop();
									doc.emit(ev.current, StageAct::BackgroundMenu { x: ev.x, y: ev.y });
								}
							}}>
							<VirtualList ref={&mut list} class="ex-lines" role="listbox" aria-multiselectable="true"
								selection={ItemSelection::Widget}
								rows={list_rows.lines.iter().map(|l| (l.key, l.stamp))}
								estimate={move |i, _| list_est.lines[i].height * zoom}>
								|index, _key| match list_data.lines[index].kind {
									LineKind::Group { ref title, count } => <div class="ex-group-head">
										<span class="ex-group-lbl">{title.clone()}</span>
										<span class="ex-group-cnt">{count.to_string()}</span>
									</div>,
									LineKind::Row(ref r) => <div class="ex-row"
										class:cut={r.cut} class:ign={r.entry.is_ignored()}
										class:hid={r.entry.is_hidden()} class:sel={r.sel} class:cur={r.cur}
										role="option" aria-selected={if r.sel { "true" } else { "false" }}
										on:pointerdown={move |doc, ev| {
											ev.stop();
											Self::press(doc, ev, index);
										}}
										on:click={move |doc, ev| Self::press(doc, ev, index)}>
										<div class="ex-c-name">
											<span class="ex-row-ico" aria-hidden="true"><i:{r.entry.icon}/></span>
											if let Some(ref ren) = r.rename {
												<RenameField props={ren.clone()}/>
											} else {
												if let Some(ref dir) = r.rel_dir {
													<span class="ex-row-name" title={r.entry.path.display().to_string()}>
														<span class="ex-rel-dir">{dir.clone()}</span>{r.entry.name.clone()}
													</span>
												} else {
													<span class="ex-row-name">{r.entry.name.clone()}</span>
												}
												if r.entry.is_link() {
													<span class="ex-link-tag" title={tr!("files_carly.explorer.symbolic_link")}>"↗"</span>
												}
												if let Some((letter, tone)) = git_badge(r.entry.status) {
													<span class={format!("ex-git-b {tone}")}>{letter}</span>
												}
											}
										</div>
										<div class="ex-c-date">{r.date.clone()}</div>
										<div class="ex-c-size">{r.size.clone()}</div>
										<div class="ex-c-kind">{r.entry.display_kind()}</div>
									</div>,
									LineKind::Tiles(ref tiles) => <div class="ex-grid-row">
										for tile in tiles.iter(), key = tile.key {
											<TileCard props={tile.clone()}/>
										}
									</div>,
								}
							</VirtualList>
						</div>
					</div>
				} else {
					match props.mode {
						ViewMode::Grid => <div class="ex-grid-scroll"
							style:--ex-cols={props.cols} style:--ex-art-h={Length::Px(art_h(props.grid_size))}
							on:pointerdown={|doc, ev| {
								if ev.button == PointerButton::Secondary {
									ev.stop();
									doc.emit(ev.current, StageAct::BackgroundMenu { x: ev.x, y: ev.y });
								}
							}}>
							<VirtualList ref={&mut list} class="ex-lines" role="listbox" aria-multiselectable="true"
								selection={ItemSelection::Widget}
								rows={list_rows.lines.iter().map(|l| (l.key, l.stamp))}
								estimate={move |i, _| list_est.lines[i].height * zoom}>
								|index, _key| match list_data.lines[index].kind {
									LineKind::Group { ref title, count } => <div class="ex-group-head">
										<span class="ex-group-lbl">{title.clone()}</span>
										<span class="ex-group-cnt">{count.to_string()}</span>
									</div>,
									LineKind::Tiles(ref tiles) => <div class="ex-grid-row">
										for tile in tiles.iter(), key = tile.key {
											<TileCard props={tile.clone()}/>
										}
									</div>,
									LineKind::Row(ref r) => <div class="ex-row">
										<div class="ex-c-name">{r.entry.name.clone()}</div>
									</div>,
								}
							</VirtualList>
						</div>,
						ViewMode::Columns => <div class="ex-columns">
							for col in props.columns.iter(), key = col.key {
								<ColumnPane props={col.clone()}/>
							}
							<div class="ex-col-pv">
								<div class="ex-col-pv-view" class:off={!props.show_col_preview}/>
								<div class="ex-col-pv-meta">
									if let Some(ref meta) = props.col_meta {
										if let Some((ref title, ref sub, is_dir)) = meta.title {
											<div class="ex-meta-title" title={title.clone()}>{title.clone()}</div>
											<div class="ex-meta-sub">{sub.clone()}</div>
											<div class="ex-meta-actions">
												<button class="btn sm accent" type="button"
													on:click={|doc, ev| {
														doc.emit(ev.current, DetailAct::Open { beside: false, alt: ev.mods.alt });
													}}>
													{if is_dir { tr!("files_carly.explorer.open_folder") } else { tr!("files_carly.files_menu.open") }}
												</button>
											</div>
										} else {
											<div class="ex-meta-sub">{tr!("files_carly.explorer.select_a_file_to_preview")}</div>
										}
									}
								</div>
							</div>
						</div>,
						ViewMode::Gallery | ViewMode::List => <div class="ex-gal">
							<div class="ex-gal-head">
								if let Some(ref head) = props.gal_head
									&& let Some(ref item) = head.item
								{
									<span class="ex-row-ico" aria-hidden="true"><i:{item.icon}/></span>
									<span class="ex-gal-name" title={item.name.clone()}>{item.name.clone()}</span>
									<span class="ex-gal-meta">{item.summary.clone()}</span>
									<span class="ex-spacer"/>
									<button class="btn sm" type="button" title={tr!("files_carly.explorer.full_pane_preview_shortcut")}
										on:click={DetailAct::ToggleQuickLook}>{tr!("files_carly.explorer.expand")}</button>
									<button class="btn sm" type="button" title={tr!("files_carly.explorer.open_beside")}
										on:click={DetailAct::Open { beside: true, alt: false }}>{tr!("files_carly.explorer.beside")}</button>
									<button class="btn sm accent" type="button" title={tr!("files_carly.explorer.open_shortcut", shortcut = stencil_kit::named_chord(&["enter"]))}
										on:click={DetailAct::Open { beside: false, alt: false }}>
										{if item.is_dir { tr!("files_carly.explorer.open_folder") } else { tr!("files_carly.files_menu.open") }}
									</button>
								}
							</div>
							<div class="ex-gal-stage">
								if let Some(ref fc) = props.gal_folder {
									<div class="ex-gal-folder">
										<span class="ex-gal-folder-ico" aria-hidden="true"><i:{fc.icon}/></span>
										<div class="ex-gal-folder-name">{fc.name.clone()}</div>
										<div class="ex-gal-folder-sub">{fc.sub.clone()}</div>
									</div>
								} else {
									<div class="ex-gal-view" style="flex:1;min-height:0;display:flex;flex-direction:column;overflow:hidden"/>
								}
							</div>
							<Divider props={Grip::Strip}/>
							<div class="ex-gal-strip" class:wrap={wrapped} style:height={strip_height(props.strip_rows)}>
								if wrapped {
									<VirtualList ref={&mut list} class="ex-strip-rows" role="listbox"
										aria-multiselectable="true"
										selection={ItemSelection::Widget}
										rows={strip_rows.strip_rows.iter().copied()}
										estimate={move |_, _| STRIP_ROW * zoom}>
										|index, _key| <div class="ex-strip-row">
											for item in strip_data.strip[index * cols..].iter().take(cols), key = item.key {
												<StripCard props={item.clone()}/>
											}
										</div>
									</VirtualList>
								} else {
									<VirtualList ref={&mut list} class="ex-strip-items" role="listbox"
										aria-multiselectable="true"
										selection={ItemSelection::Widget}
										rows={strip_rows.strip.iter().map(|s| (s.key, s.stamp))}
										estimate={move |_, _| STRIP_ITEM * zoom}>
										|index, _key| <div class="ex-strip-cell">
											<StripCard props={strip_data.strip[index].clone()}/>
										</div>
									</VirtualList>
								}
							</div>
						</div>,
					}
				}
			</div>
		);

		if let Some(list) = list {
			doc.pin_item(list, props.pin_at);
			if let Some(at) = props.reveal_at.take() {
				reveal(doc, list, at);
			}
		}
	}
}

/// Selects item `idx`: alone, toggled into the selection (`toggle`), or as
/// the range from the anchor (`range`).
pub(super) fn select_index(app: &mut Tern, pane_id: u64, idx: usize, toggle: bool, range: bool) {
	if let Some(view) = app.stage.registered_mut::<ExplorerView>(pane_id) {
		let Some(path) = view.visible.get(idx).map(|e| e.path.clone()) else {
			return;
		};
		if range {
			let anchor = view.anchor.unwrap_or(view.cursor.unwrap_or(idx));
			view.anchor = Some(anchor);
			view.selected.clear();
			let (lo, hi) = if anchor <= idx {
				(anchor, idx)
			} else {
				(idx, anchor)
			};
			for e in view.visible.iter().take(hi + 1).skip(lo) {
				view.selected.insert(e.path.clone());
			}
		} else if toggle {
			if !view.selected.remove(&path) {
				view.selected.insert(path);
			}
			view.anchor = Some(idx);
		} else {
			view.selected.clear();
			view.selected.insert(path);
			view.anchor = Some(idx);
		}
		view.cursor = Some(idx);
	}
	app.session.focus(pane_id);
	super::focus_content(app, pane_id);
	app.render();
}

/// Selects item `idx` for its context menu unless it is already selected.
pub(super) fn select_on_context(app: &mut Tern, pane_id: u64, idx: usize, path: &Path) {
	if let Some(view) = app.stage.registered_mut::<ExplorerView>(pane_id)
		&& !view.selected.contains(path)
	{
		view.selected.clear();
		view.selected.insert(path.to_path_buf());
		view.cursor = Some(idx);
		view.anchor = Some(idx);
	}
	app.session.focus(pane_id);
	app.render();
}

/// Where a drop on the stage lands ([`drop_target`]).
#[derive(Clone)]
pub(super) struct DropTarget {
	/// The folder that receives it.
	pub(super) dir:    PathBuf,
	/// The element that lights up meanwhile.
	pub(super) node:   NodeId,
	/// Whether that is a folder's item, which opens when a drag rests on it.
	pub(super) folder: bool,
}

/// Where a drop on element `node` lands: a folder's item takes it into that
/// folder, a Miller column into the folder it lists, and the rest of the
/// stage into the folder it shows; `None` outside the stage.
pub(super) fn drop_target(doc: &Document, node: NodeId) -> Option<DropTarget> {
	let mut in_item = false;
	for n in doc.inclusive_ancestors(node) {
		if !in_item && let Some(entry) = item_entry(doc, n) {
			if entry.is_dir() {
				return Some(DropTarget { dir: entry.path.clone(), node: n, folder: true });
			}
			in_item = true;
		}
		if let Some(col) = doc.component_state::<ColumnPane>(n) {
			return Some(DropTarget { dir: col.dir.clone(), node: n, folder: false });
		}
		if let Some(stage) = doc.component_state::<StagePane>(n) {
			return Some(DropTarget { dir: stage.dir.clone(), node: n, folder: false });
		}
	}
	None
}

/// The entry stage element `n` shows when it is an item: a List or Miller
/// row, a Grid tile or a Gallery strip item.
fn item_entry(doc: &Document, n: NodeId) -> Option<&EntryItem> {
	if let Some(tile) = doc.component_state::<TileCard>(n) {
		return Some(&tile.entry);
	}
	if let Some(item) = doc.component_state::<StripCard>(n) {
		return Some(&item.entry);
	}
	let row = |list: &str| {
		let list = doc.ancestors(n).find(|&a| doc.has_class(a, list))?;
		Some((list, doc.item_index(list, n)?))
	};
	if doc.has_class(n, "ex-row") {
		let (list, i) = row("ex-lines")?;
		let stage = doc
			.ancestors(list)
			.find_map(|a| doc.component_state::<StagePane>(a))?;
		return match &stage.data.lines.get(i)?.kind {
			LineKind::Row(r) => Some(&r.entry),
			LineKind::Group { .. } | LineKind::Tiles(_) => None,
		};
	}
	if doc.has_class(n, "ex-col-row") {
		let (list, i) = row("ex-col-rows")?;
		let col = doc
			.ancestors(list)
			.find_map(|a| doc.component_state::<ColumnPane>(a))?;
		return col.rows.get(i).map(|r| &r.entry);
	}
	None
}
