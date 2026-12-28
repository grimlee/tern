//! Board blocks: a Markdown task file — a repository's `TODO.md`, an Obsidian
//! Kanban board, any `.md` with `- [ ]` items — shown as a kanban board or a
//! todo list among the terminals.
//!
//! The file is the board (`stencil_board` has the format: `##` headings are
//! lanes, list items cards, `[x]` done), on the block's host. Filtering,
//! selection, cursor stepping, inline edits, details/notes/subtask formatting,
//! and command routing all live in `board.luau`, speaking over the unified
//! `board` capability ([`cap::BoardCap`] on desktop/iOS and
//! `caps::daemon::Board` on daemon hosts).

pub(crate) mod api;
mod cap;
mod io;
mod model;
mod view;
#[cfg(native)]
pub mod world;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use stencil_board::{Board, CardId, LaneId};
use stencil_i18n::tr;
use stencil_kit::{MenuItem, ToastLevel};
use stencil_ui::NodeId;
use tern_icons::Icon;

use self::model::Phase;
pub(crate) use self::model::set_wake;
pub use self::view::BoardView;
use super::{
	Tern,
	bundled::Bundle,
	file::{self, FileRef},
	guard,
	keymap::{self, BoardChord},
	menus,
	services::Capability,
	touch::{self, Haptic},
};
use crate::{
	files::wire::EntryKind,
	session::{
		Pane,
		board::View,
		file::Where,
		hosts::{self, HostId},
	},
};

/// The task files New board block looks for at a project's root, in order;
/// the first names the file a project without one gets.
const NEW_FILES: [&str; 5] = ["TODO.md", "todo.md", "TASKS.md", "Tasks.md", "tasks.md"];

/// The board's renderer, one bundle for every client and width.
pub static BOARD: Bundle = Bundle {
	name: "board",
	source: include_str!("board.luau"),
	#[cfg(native)]
	publications: &[
		("board", "ui"),
		("board", "haptic"),
		("board", "refocus"),
		("board", "reveal"),
		("board", "undo-toast"),
	],
	daemon: None,
};

/// The window's side of every board block: the models, New board block's
/// look for a project's task file on a host whose disk this window can't
/// read, and the closed files plugins change.
#[derive(Default)]
pub struct Boards {
	/// Every board block's model.
	pub(crate) models: model::Models,
	/// New board block's look under way.
	probe:             Option<Probe>,
	/// The last look's generation: a newer New board block replaces an
	/// older look.
	probes:            u64,
	/// Closed files retain model identities across API edits.
	#[cfg(desktop)]
	pub(crate) files:
		std::sync::Arc<parking_lot::Mutex<std::collections::HashMap<PathBuf, api::Closed>>>,
}

/// New board block on a host whose disk this window can't read: it asks the
/// host's hub, all at once, whether each folder above the pane's has a
/// `.git` (the deepest is the project's root), then which of [`NEW_FILES`]
/// the root holds, and opens the pick.
struct Probe {
	/// Which New board block it answers.
	generation: u64,
	/// The host looked on.
	host:       HostId,
	/// The folder looked from.
	dir:        PathBuf,
	/// Whether `.git` is under each of [`git_dirs`]'s folders (`None`: not
	/// answered yet).
	git:        Vec<Option<bool>>,
	/// The project's root, once every `.git` answered.
	root:       Option<PathBuf>,
	/// Whether each of [`NEW_FILES`] is a file under the root (`None`: not
	/// answered yet).
	files:      Vec<Option<bool>>,
}

/// Models live with the session's boards, including unmounted ones.
pub(super) fn sync_provider(app: &mut Tern) {
	if model::needed(app) {
		model::sync(app);
	}
}

pub(super) fn subscribe(app: &mut Tern, owner: NodeId) {
	app.subscribe(owner, &[Capability::Files], |app| {
		if model::needed(app) {
			model::poll(app);
		}
	});
}

const SHEET: stencil_ui::Sheet = stencil_ui::sheet!("../../../styles/board.css");

pub(super) static FACTORY: super::block::Factory = super::block::Factory {
	accepts: |_, pane| pane.board().is_some(),
	prepare: None,
	mount:   |mut cx| {
		cx.chrome(Icon::Kanban, "board");
		Box::new(BoardView::new(cx.pane.id, cx.slots.body))
	},
	sync:    Some(view::sync),
	detach:  Some(view::detach),
	focus:   Some(view::focus),
	fit:     None,
	head:    None,
	phone:   Some((phone_crumbs, phone_pop)),
};

/// The focused pane, when it is a board block.
pub fn focused(app: &Tern) -> Option<u64> {
	app.session
		.focused()
		.filter(|p| p.board().is_some())
		.map(|p| p.id)
}

/// Whether `chord`'s keys run it now: in the focused, read board block
/// while its cards (not a field) hold the keys.
///
/// Undo, redo and Esc apply only when there is something to undo, redo or
/// clear, so the keys they share reach what comes after them otherwise.
pub fn applies(app: &Tern, chord: BoardChord) -> bool {
	let Some(id) = focused(app) else {
		return false;
	};
	let Some(m) = app.boards.models.get(id) else {
		return false;
	};
	if m.phase != Phase::Ready {
		return false;
	}
	if !app
		.stage
		.registered::<BoardView>(id)
		.is_some_and(|view| view.cards_hold_keys(&app.ui))
	{
		return false;
	}
	match chord {
		BoardChord::Undo => m.history.can_undo() || m.mirror.can_undo,
		BoardChord::Redo => m.history.can_redo() || m.mirror.can_redo,
		BoardChord::Clear => {
			m.mirror.moving.is_some()
				|| m.mirror.details.is_some()
				|| !m.mirror.query.is_empty()
				|| m.mirror.cursor.is_some()
		},
		_ => true,
	}
}

/// Runs `chord` in the focused board block (keys, the palette, menus).
pub fn run_chord(app: &mut Tern, chord: BoardChord) {
	if let Some(id) = focused(app) {
		chord_in(app, id, chord);
	}
}

/// Runs `chord` in block `id` through `board.luau`'s keydown handler.
fn chord_in(app: &mut Tern, id: u64, chord: BoardChord) {
	if app.session.focus_id() != Some(id) {
		app.session.focus(id);
	}
	let _span = tracing::debug_span!("board_chord", id, chord = %chord.id()).entered();
	view::dispatch_event(
		app,
		id,
		"board",
		"keydown",
		&json!({ "cmd": "chord", "chord": chord.id() }).to_string(),
	);
	app.render();
}

/// The chords the palette lists while a board block has focus.
pub fn palette_chords(app: &Tern) -> Vec<BoardChord> {
	let Some(m) = focused(app).and_then(|id| app.boards.models.get(id)) else {
		return Vec::new();
	};
	if m.phase != Phase::Ready {
		return vec![BoardChord::OpenMarkdown];
	}
	BoardChord::ALL.to_vec()
}

/// A chord's tooltip: its label and keys (`New card below  N`).
fn chord_title(chord: BoardChord) -> String {
	let keys = keymap::shown_label(&keymap::Action::Board(chord));
	if keys.is_empty() {
		chord.label().into_owned()
	} else {
		format!("{}  {keys}", chord.label())
	}
}

/// The keycaps a menu row shows for `chord`.
fn chord_keys(chord: BoardChord) -> stencil_kit::MenuChild {
	crate::view::menus::chord(&keymap::shown_caps(&keymap::Action::Board(chord)))
}

/// A menu item running `chord` in block `id`.
fn chord_item(id: u64, chord: BoardChord, icon: Option<Icon>, disabled: bool) -> MenuItem {
	let mut item = MenuItem::new(chord.label())
		.sub(chord_keys(chord))
		.disabled(disabled)
		.on_click(move |doc| super::defer(doc, move |app| chord_in(app, id, chord)));
	if let Some(icon) = icon {
		item = item.lead(icon);
	}
	item
}

/// The pane menu's board rows for block `id` (a press off cards and lanes:
/// their own menus hold their actions): a new card, undo, the views.
pub fn pane_items(app: &Tern, id: u64) -> Vec<MenuItem> {
	let Some(m) = app.boards.models.get(id) else {
		return Vec::new();
	};
	if m.phase != Phase::Ready {
		return vec![
			chord_item(id, BoardChord::OpenMarkdown, Some(Icon::Markdown), false),
			MenuItem::separator(),
		];
	}
	let hide = app
		.session
		.pane(id)
		.and_then(Pane::board)
		.is_some_and(|b| b.hide_done);
	let mut new = chord_item(id, BoardChord::NewBelow, Some(Icon::Plus), false);
	new.label = tr!("blocks.board.new_card").into_owned();
	let mut items = vec![new];
	if m.history.can_undo() {
		items.push(chord_item(id, BoardChord::Undo, Some(Icon::Undo), false));
	}
	items.extend([
		MenuItem::separator(),
		chord_item(id, BoardChord::SwitchView, Some(Icon::List), false),
		chord_item(id, BoardChord::HideDone, None, false).checked(hide),
		MenuItem::separator(),
	]);
	items
}

/// The ⋯ menu's rows: the views, lanes, undo and the file.
fn more_items(app: &Tern, id: u64) -> Vec<MenuItem> {
	let m = app.boards.models.get(id);
	let ready = m.is_some_and(|m| m.phase == Phase::Ready);
	let undo = m.is_some_and(|m| m.history.can_undo());
	let redo = m.is_some_and(|m| m.history.can_redo());
	let block = app.session.pane(id).and_then(Pane::board).cloned();
	let hide = block.as_ref().is_some_and(|b| b.hide_done);
	let row =
		|chord: BoardChord, icon: Option<Icon>, enabled: bool| chord_item(id, chord, icon, !enabled);
	let mut items = vec![
		row(BoardChord::NewBelow, Some(Icon::Plus), ready),
		row(BoardChord::NewLane, Some(Icon::Columns), ready),
		MenuItem::separator(),
		row(BoardChord::Undo, Some(Icon::Undo), undo),
		row(BoardChord::Redo, Some(Icon::Redo), redo),
		MenuItem::separator(),
		MenuItem::new(BoardChord::HideDone.label())
			.sub(chord_keys(BoardChord::HideDone))
			.checked(hide)
			.on_click(move |doc| {
				super::defer(doc, move |app| chord_in(app, id, BoardChord::HideDone))
			}),
		row(BoardChord::SwitchView, Some(Icon::List), true),
		MenuItem::separator(),
		row(BoardChord::OpenMarkdown, Some(Icon::Markdown), true),
	];
	if let Some(path) = block.map(|b| b.path) {
		// Only a file on this machine shows in its file manager.
		let exists = m.is_some_and(|m| m.phase == Phase::Ready && !m.missing)
			&& hosts::on_this_machine(hosts::host_of(id));
		let reveal = path.clone();
		items.push(
			MenuItem::new(stencil_platform::reveal_label())
				.lead(Icon::Folder)
				.disabled(!exists)
				.on_click(move |doc| {
					let reveal = reveal.clone();
					super::defer(doc, move |app| app.system.reveal_path(reveal));
				}),
		);
		items.push(
			MenuItem::new(tr!("blocks.board.copy_path"))
				.lead(Icon::Copy)
				.on_click(move |doc| {
					let path = path.clone();
					super::defer(doc, move |app| {
						app.session.out.copy(path.to_string_lossy().into_owned());
						app.render();
					});
				}),
		);
	}
	items.push(MenuItem::separator());
	items.push(
		MenuItem::new(tr!("blocks.board.close_board"))
			.lead(Icon::X)
			.on_click(move |doc| {
				super::defer(doc, move |app| {
					guard::close(app, guard::Target::Pane(id));
				});
			}),
	);
	items
}

/// The ⋯ menu at (`x`, `y`).
fn more_menu(app: &mut Tern, id: u64, x: f32, y: f32) {
	let items = more_items(app, id);
	menus::open_at(app, x, y, items);
}

/// The pane menu at (`x`, `y`): a secondary press off cards, lanes and
/// fields.
fn pane_menu(app: &mut Tern, id: u64, x: f32, y: f32) {
	menus::pane_menu(app, id, stencil_termview::GridMenu { x, y, ..Default::default() });
}

/// Parses `"x,y"` CSS pixel point.
fn parse_point(value: &str) -> Option<(f32, f32)> {
	let (x, y) = value.split_once(',')?;
	let (x, y) = (x.trim().parse::<f32>().ok()?, y.trim().parse::<f32>().ok()?);
	(x.is_finite() && y.is_finite()).then_some((x, y))
}

/// Opens `card`'s context menu at (`x`, `y`).
pub(super) fn card_menu(app: &mut Tern, id: u64, card: CardId, x: f32, y: f32) {
	let Some(m) = app.boards.models.get(id) else {
		return;
	};
	let Some(done) = m.board.card(card).map(stencil_board::Card::done) else {
		return;
	};
	let here = m.board.find(card).map_or_default(|(l, _)| l);
	let untitled = tr!("blocks.board.tasks");
	// The other lanes: the card's own is where it already is.
	let lanes: Vec<MenuItem> = m
		.board
		.lanes
		.iter()
		.enumerate()
		.filter(|&(l, _)| l != here)
		.map(|(l, lane)| {
			MenuItem::new(
				lane
					.title
					.clone()
					.unwrap_or_else(|| untitled.clone().into_owned()),
			)
			.on_click(move |doc| {
				super::defer(doc, move |app| {
					view::dispatch_event(
						app,
						id,
						"board",
						"click",
						&json!({ "cmd": "move_to", "card": card.0, "lane": l, "slot": 0 }).to_string(),
					);
					app.render();
				});
			})
		})
		.collect();
	let run = |cmd: &'static str| {
		move |doc: &mut stencil_ui::Document| {
			super::defer(doc, move |app| {
				view::dispatch_event(
					app,
					id,
					"board",
					"click",
					&json!({ "cmd": cmd, "card": card.0 }).to_string(),
				);
				app.render();
			});
		}
	};
	let mut items = vec![
		MenuItem::new(tr!("blocks.board.edit_title"))
			.lead(Icon::Pen)
			.sub(chord_keys(BoardChord::Edit))
			.on_click(run("edit")),
		MenuItem::new(tr!("blocks.board.details"))
			.lead(Icon::Note)
			.sub(chord_keys(BoardChord::Details))
			.on_click(run("page")),
		MenuItem::new(if done {
			tr!("blocks.board.mark_open")
		} else {
			tr!("blocks.board.mark_done")
		})
		.lead(Icon::Check)
		.sub(chord_keys(BoardChord::Toggle))
		.on_click(run("toggle")),
	];
	if !lanes.is_empty() {
		items.push(menus::move_submenu(lanes));
	}
	items.extend([
		MenuItem::separator(),
		MenuItem::new(tr!("blocks.board.copy_as_markdown"))
			.lead(Icon::Copy)
			.on_click(move |doc| {
				super::defer(doc, move |app| {
					copy_card(app, id, card);
					app.render();
				});
			}),
		MenuItem::separator(),
		MenuItem::new(tr!("blocks.board.delete"))
			.lead(Icon::Trash)
			.danger()
			.sub(chord_keys(BoardChord::Delete))
			.on_click(run("delete")),
	]);
	touch::haptic(app, Haptic::Medium);
	menus::open_at(app, x, y, items);
}

/// Opens `lane`'s context menu at `at` (or anchored under the lane's ⋯ button).
pub(super) fn open_lane_menu(app: &mut Tern, id: u64, lane: usize, at: Option<(f32, f32)>) {
	let invoker = if at.is_none() {
		app.boards
			.models
			.get(id)
			.and_then(|m| m.board.lanes.get(lane))
			.and_then(|l| view::lane_button(app, id, l.id))
	} else {
		None
	};
	if invoker.is_some_and(|i| menus::untoggle(app, i)) {
		return;
	}
	let (x, y) = match (at, invoker) {
		(Some(pt), _) => pt,
		(None, Some(btn)) => {
			let r = app.ui.rect(btn).raw();
			(r.x, r.y + r.h + 4.0)
		},
		(None, None) => return,
	};
	let Some(m) = app.boards.models.get(id) else {
		return;
	};
	let Some(complete) = m.board.lanes.get(lane).map(|l| l.complete) else {
		return;
	};
	let lanes = m.board.lanes.len();
	let by_name = !complete && m.board.done_lane() == Some(lane);
	// The lane's chords act on it: its press made it the board's lane.
	let item = |chord: BoardChord, icon: Option<Icon>| chord_item(id, chord, icon, false);
	let mut moves = Vec::new();
	if lane > 0 {
		let mut left = item(BoardChord::MoveLaneLeft, Some(Icon::ArrowLeft));
		left.label = tr!("core.menus.left").into_owned();
		moves.push(left);
	}
	if lane + 1 < lanes {
		let mut right = item(BoardChord::MoveLaneRight, Some(Icon::ArrowRight));
		right.label = tr!("core.menus.right").into_owned();
		moves.push(right);
	}
	let mut rename = item(BoardChord::RenameLane, Some(Icon::Pen));
	rename.label = tr!("blocks.board.rename").into_owned();
	let mut items = vec![
		MenuItem::new(tr!("blocks.board.new_card"))
			.lead(Icon::Plus)
			.on_click(move |doc| {
				super::defer(doc, move |app| {
					view::dispatch_event(
						app,
						id,
						"board",
						"click",
						&json!({ "cmd": "add_card", "lane": lane, "top": true }).to_string(),
					);
					app.render();
				});
			}),
		item(BoardChord::NewLane, Some(Icon::Columns)),
		MenuItem::separator(),
		rename.on_click(move |doc| {
			super::defer(doc, move |app| {
				view::dispatch_event(
					app,
					id,
					"board",
					"click",
					&json!({ "cmd": "rename_lane", "lane": lane }).to_string(),
				);
				app.render();
			});
		}),
	];
	if !moves.is_empty() {
		items.push(menus::move_submenu(moves));
	}
	// A lane done by its name stays done: its toggle would change nothing.
	if !by_name {
		items.push(
			MenuItem::new(BoardChord::DoneLane.label())
				.checked(complete)
				.on_click(move |doc| {
					super::defer(doc, move |app| chord_in(app, id, BoardChord::DoneLane))
				}),
		);
	}
	items.extend([
		MenuItem::separator(),
		MenuItem::new(tr!("blocks.board.delete"))
			.lead(Icon::Trash)
			.danger()
			.sub(chord_keys(BoardChord::DeleteLane))
			.on_click(move |doc| {
				super::defer(doc, move |app| {
					view::dispatch_event(
						app,
						id,
						"board",
						"click",
						&json!({ "cmd": "delete_lane", "lane": lane }).to_string(),
					);
					app.render();
				});
			}),
	]);
	if let Some(invoker) = invoker.filter(|&i| app.ui.contains(i)) {
		menus::toggle_at(app, invoker, x, y, items);
	} else {
		menus::open_at(app, x, y, items);
	}
}

/// Opens subtask `n`'s menu at (`x`, `y`).
fn sub_menu(app: &mut Tern, id: u64, n: usize, count: usize, x: f32, y: f32) {
	if n >= count {
		return;
	}
	let shift = move |to: usize| {
		move |doc: &mut stencil_ui::Document| {
			super::defer(doc, move |app| {
				view::dispatch_event(
					app,
					id,
					"board",
					"click",
					&json!({ "cmd": "sub_move", "from": n, "to": to }).to_string(),
				);
				app.render();
			});
		}
	};
	// Only the ways the subtask can go: the first goes no higher.
	let mut moves = Vec::new();
	if n > 0 {
		moves.push(
			MenuItem::new(tr!("core.menus.up"))
				.lead(Icon::ArrowUp)
				.on_click(shift(n - 1)),
		);
	}
	if n + 1 < count {
		moves.push(
			MenuItem::new(tr!("core.menus.down"))
				.lead(Icon::ArrowDown)
				.on_click(shift(n + 1)),
		);
	}
	let mut items = Vec::new();
	if !moves.is_empty() {
		items.extend([menus::move_submenu(moves), MenuItem::separator()]);
	}
	items.push(
		MenuItem::new(tr!("blocks.board.delete"))
			.lead(Icon::Trash)
			.danger()
			.on_click(move |doc| {
				super::defer(doc, move |app| {
					let Some(card) = app.boards.models.get(id).and_then(|m| m.mirror.details) else {
						return;
					};
					view::dispatch_event(
						app,
						id,
						"board",
						"click",
						&json!({ "cmd": "sub_drop", "card": card.0, "index": n }).to_string(),
					);
					app.render();
				});
			}),
	);
	touch::haptic(app, Haptic::Medium);
	menus::open_at(app, x, y, items);
}

/// Handles one event or model publication from `board.luau`.
pub(super) fn handle_ui_event(app: &mut Tern, id: u64, op: &str, value: &str) {
	match op {
		"ui" => {
			if let Ok(v) = serde_json::from_str::<Value>(value)
				&& let Some(m) = app.boards.models.get_mut(id)
			{
				m.mirror.apply_json(&v);
				if m.stale && m.mirror.editing.is_none() {
					io::follow(app, id);
				}
			}
		},
		"scrolled" => view::follow_scroll(app, id),
		"act" => {
			view::dispatch_event(app, id, "board", "click", value);
			app.render();
		},
		"view" => {
			if let Some(view) = View::from_code(value) {
				app.session.set_board_view(id, view);
				app.render();
			}
		},
		"hide-done" => {
			app.session.set_board_hide_done(id, value == "1");
			app.render();
		},
		"jump" => {
			if let Ok(lane) = value.parse::<u64>()
				&& let Some(m) = app.boards.models.get_mut(id)
			{
				m.jump = Some(LaneId(lane));
				app.render();
			}
		},
		"reveal" => {
			if let Some(m) = app.boards.models.get_mut(id) {
				m.reveal = true;
				app.render();
			}
		},
		"refocus" => {
			if let Some(m) = app.boards.models.get_mut(id) {
				m.refocus = true;
				app.render();
			}
		},
		"retry" => {
			io::unbind(app, id);
			app.render();
		},
		"open-markdown" => {
			if let Some(path) = app
				.session
				.pane(id)
				.and_then(Pane::board)
				.map(|b| b.path.clone())
			{
				file::open(app, file::Open {
					file: FileRef { host: hosts::host_of(id), path },
					line: None,
					col:  None,
					how:  Where::Beside,
				});
			}
		},
		"more" => {
			if let Some((x, y)) = parse_point(value) {
				more_menu(app, id, x, y);
			}
		},
		"menu" => {
			if let Some((x, y)) = parse_point(value) {
				pane_menu(app, id, x, y);
			}
		},
		"card-menu" => {
			if let Ok(v) = serde_json::from_str::<Value>(value)
				&& let Some(card) = v.get("card").and_then(Value::as_u64).map(CardId)
				&& let Some((x, y)) = v.get("at").and_then(Value::as_str).and_then(parse_point)
			{
				card_menu(app, id, card, x, y);
			}
		},
		"lane-menu" => {
			if let Ok(v) = serde_json::from_str::<Value>(value)
				&& let Some(lane) = v
					.get("lane")
					.and_then(Value::as_u64)
					.and_then(|n| usize::try_from(n).ok())
			{
				let at = v.get("at").and_then(Value::as_str).and_then(parse_point);
				open_lane_menu(app, id, lane, at);
			}
		},
		"sub-menu" => {
			if let Ok(v) = serde_json::from_str::<Value>(value)
				&& let Some(index) = v
					.get("index")
					.and_then(Value::as_u64)
					.and_then(|n| usize::try_from(n).ok())
				&& let Some(count) = v
					.get("count")
					.and_then(Value::as_u64)
					.and_then(|n| usize::try_from(n).ok())
				&& let Some((x, y)) = v.get("at").and_then(Value::as_str).and_then(parse_point)
			{
				sub_menu(app, id, index, count, x, y);
			}
		},
		"haptic" => {
			let feel = match value {
				"success" => Haptic::Success,
				"medium" => Haptic::Medium,
				_ => Haptic::Selection,
			};
			touch::haptic(app, feel);
		},
		"undo-toast" => {
			if let Ok(v) = serde_json::from_str::<Value>(value) {
				let title = match v.get("kind").and_then(Value::as_str) {
					Some("lane") => tr!("blocks.board.deleted_lane"),
					Some("subtask") => tr!("blocks.board.deleted_subtask"),
					_ => tr!("blocks.board.deleted_card"),
				};
				let sub = v.get("sub").and_then(Value::as_str).unwrap_or("");
				stencil_kit::toast_action(
					&mut app.ui,
					ToastLevel::Info,
					&title,
					sub,
					&tr!("blocks.board.undo"),
					"",
					move |doc| super::defer(doc, move |app| chord_in(app, id, BoardChord::Undo)),
				);
			}
		},
		_ => tracing::debug!(id, op, "unknown board UI event"),
	}
}

/// Copies `card` as its Markdown line.
fn copy_card(app: &mut Tern, id: u64, card: CardId) -> bool {
	let Some(card) = app.boards.models.get(id).and_then(|m| m.board.card(card)) else {
		return false;
	};
	let mark = if card.done() { 'x' } else { ' ' };
	let line = format!("- [{mark}] {}", card.text);
	app.session.out.copy(line);
	true
}

/// Find on a focused board block: its filter takes the keys; whether one
/// had focus.
pub fn find(app: &mut Tern) -> bool {
	let Some(id) = focused(app) else {
		return false;
	};
	view::focus_filter(app, id);
	true
}

/// Copies block `id`'s selected card as its Markdown line; false when it
/// isn't a board block, has nothing selected or a field holds the keys.
pub fn copy(app: &mut Tern, id: u64) -> bool {
	if app
		.ui
		.focused()
		.is_some_and(|f| app.ui.closest(f, "input,textarea").is_some())
	{
		return false;
	}
	let Some(card) = app.boards.models.get(id).and_then(|m| m.mirror.cursor) else {
		return false;
	};
	let copied = copy_card(app, id, card);
	if copied {
		app.render();
	}
	copied
}

/// Where New board block looks for a `.git` from `dir`: under `dir` itself,
/// then under each folder above it.
fn git_paths(dir: &Path) -> Vec<PathBuf> {
	dir.ancestors()
		.filter(|a| !a.is_empty())
		.map(|a| under(a, ".git"))
		.collect()
}

/// `name` in folder `dir`, spelled as `dir`'s host does.
fn under(dir: &Path, name: &str) -> PathBuf {
	crate::pathlink::join(dir, Path::new(name))
}

/// The project's root for `dir`: the deepest folder whose `.git` is there
/// (`found[i]` answers [`git_paths`]'s `i`th), else `dir`.
fn root_of(dir: &Path, found: &[bool]) -> PathBuf {
	dir.ancestors()
		.filter(|a| !a.is_empty())
		.zip(found)
		.find(|&(_, &found)| found)
		.map_or_else(|| dir.to_path_buf(), |(a, _)| a.to_path_buf())
}

/// The task file New board block opens under `root`: the first of
/// [`NEW_FILES`] that is a file there (`files[i]` answers its `i`th), else
/// a new `TODO.md`.
fn pick(root: &Path, files: &[bool]) -> PathBuf {
	let name = NEW_FILES
		.iter()
		.zip(files)
		.find(|&(_, &file)| file)
		.map_or(NEW_FILES[0], |(name, _)| *name);
	under(root, name)
}

/// The file New board block opens on this machine from `dir` (the home
/// folder without one): the `TODO.md` (or `TASKS.md`, …) at the root of its
/// checkout, else in it; `TODO.md` there when none exists yet.
fn project_file(dir: Option<PathBuf>) -> PathBuf {
	let dir = dir.or_else(std::env::home_dir).unwrap_or_default();
	let found: Vec<bool> = git_paths(&dir).iter().map(|git| git.exists()).collect();
	let root = root_of(&dir, &found);
	let files: Vec<bool> = NEW_FILES
		.iter()
		.map(|name| under(&root, name).is_file())
		.collect();
	pick(&root, &files)
}

/// Opens a new board block for the focused pane's project.
///
/// The task file is on that pane's
/// host, in a board block beside it (the block already showing it takes
/// focus). A host whose disk this window can't read is asked through its
/// hub first ([`Probe`]): the block opens once it answered.
pub fn open(app: &mut Tern) {
	app.boards.probe = None;
	let focused = app
		.session
		.focused()
		.map(|p| (hosts::host_of(p.id), p.dir.path.clone()));
	let host = focused
		.as_ref()
		.map_or_else(|| app.session.current_host(), |(host, _)| *host);
	let dir = focused.map(|(_, cwd)| cwd);
	if hosts::on_this_machine(host) {
		let path = project_file(dir);
		open_path(app, &FileRef { host, path }, Where::Default);
		return;
	}
	// The hub expands `~` to its user's home.
	probe(app, host, dir.unwrap_or_else(|| PathBuf::from("~")));
}

/// Which stat a [`Probe`] asked answered.
#[derive(Clone, Copy, Debug)]
enum Answer {
	/// [`git_paths`]'s `i`th.
	Git(usize),
	/// [`NEW_FILES`]'s `i`th under the root.
	File(usize),
}

/// Starts New board block's look on `host` from `dir` ([`Probe`]), in place
/// of any look under way.
fn probe(app: &mut Tern, host: HostId, dir: PathBuf) {
	// A Windows client may hold a POSIX host's folder as `\home\me`.
	let dir = file::normalize(&dir);
	app.boards.probes += 1;
	let generation = app.boards.probes;
	let gits = git_paths(&dir);
	tracing::debug!(host, dir = %dir.display(), "board looks for the project's task file");
	app.boards.probe = Some(Probe {
		generation,
		host,
		dir,
		git: vec![None; gits.len()],
		root: None,
		files: vec![None; NEW_FILES.len()],
	});
	for (at, path) in gits.into_iter().enumerate() {
		file::stat(app, &FileRef { host, path }, move |app, stat| {
			probed(app, generation, Answer::Git(at), stat.is_ok());
		});
	}
	advance(app);
}

/// Takes an answer to look `generation` (a replaced look's goes), then moves
/// the look on. A failed stat counts as nothing there.
fn probed(app: &mut Tern, generation: u64, answer: Answer, found: bool) {
	let Some(probe) = app
		.boards
		.probe
		.as_mut()
		.filter(|p| p.generation == generation)
	else {
		return;
	};
	let slot = match answer {
		Answer::Git(at) => probe.git.get_mut(at),
		Answer::File(at) => probe.files.get_mut(at),
	};
	if let Some(slot) = slot {
		*slot = Some(found);
	}
	advance(app);
}

/// Moves the look under way on once a step's answers are all in: from the
/// `.git`s to the task files under the root, from those to the block.
fn advance(app: &mut Tern) {
	let Some(probe) = app.boards.probe.as_mut() else {
		return;
	};
	let Some(git) = probe.git.iter().copied().collect::<Option<Vec<bool>>>() else {
		return;
	};
	let Some(root) = probe.root.clone() else {
		let root = root_of(&probe.dir, &git);
		probe.root = Some(root.clone());
		let (host, generation) = (probe.host, probe.generation);
		for (at, name) in NEW_FILES.iter().enumerate() {
			file::stat(app, &FileRef { host, path: under(&root, name) }, move |app, stat| {
				let is_file = stat.is_ok_and(|s| s.kind == EntryKind::File);
				probed(app, generation, Answer::File(at), is_file);
			});
		}
		return;
	};
	let Some(files) = probe.files.iter().copied().collect::<Option<Vec<bool>>>() else {
		return;
	};
	let host = probe.host;
	app.boards.probe = None;
	open_path(app, &FileRef { host, path: pick(&root, &files) }, Where::Default);
}

/// Opens `file` in a board block on its host.
///
/// Placed as `how` says (a block
/// already showing it takes focus); returns the block, `None` when the host
/// isn't attached. A path on this machine opens canonical; another host's
/// hub keys its buffers by canonical path itself.
pub fn open_path(app: &mut Tern, file: &FileRef, how: Where) -> Option<u64> {
	let path = if hosts::on_this_machine(file.host) {
		std::fs::canonicalize(&file.path).unwrap_or_else(|_| file.path.clone())
	} else {
		file.path.clone()
	};
	tracing::debug!(host = file.host, "board block opening");
	let id = app.session.new_board(file.host, path, how);
	app.render();
	id
}

/// Open as board: the focused Markdown file block's file in a board block
/// beside it, on its host; whether one was focused.
pub fn open_focused_file(app: &mut Tern) -> bool {
	let Some(file) = markdown_file(app) else {
		return false;
	};
	open_path(app, &file, Where::Beside);
	true
}

/// The focused file block's Markdown file, on its host (Open as board's
/// subject).
pub fn markdown_file(app: &Tern) -> Option<FileRef> {
	let id = file::focused(app)?;
	let block = app.session.pane(id)?.file()?;
	let path = &block.file.path;
	// Another host's POSIX path has a root but no drive on Windows.
	let full = path.is_absolute() || (!hosts::on_this_machine(block.file.host) && path.has_root());
	(block.kind == stencil_code::Kind::Markdown && full).then(|| block.file.clone())
}

/// Open board…: asks which Markdown file on the focused pane's host.
pub fn open_dialog(app: &mut Tern) {
	io::open_dialog(app);
}

/// Reads one board's loaded lanes and cards without exposing its loading
/// template.
pub fn read(app: &Tern, id: u64, caps: &super::read::Caps) -> serde_json::Value {
	use serde_json::json;
	let Some(m) = app.boards.models.get(id) else {
		return json!({ "phase": "loading" });
	};
	let block = app.session.pane(id).and_then(Pane::board);
	let mut value = json!({
		"path": block.map(|b| b.path.to_string_lossy()),
		"view": block.map(|b| b.view.code()),
		"hide_done": block.is_some_and(|b| b.hide_done),
		"filter": super::read::prefix(&m.mirror.query, caps.chars),
		"phase": m.phase.code(),
	});
	if let Phase::Failed(message) = &m.phase {
		value["error"] = json!(super::read::prefix(message, caps.chars));
	}
	if m.phase != Phase::Ready {
		return value;
	}
	let model = read_model(&m.board, caps);
	for (key, field) in model.as_object().expect("board object") {
		value[key] = field.clone();
	}
	if let Some(lanes) = value["lanes"].as_array_mut() {
		for lane in lanes {
			let id = LaneId(lane["id"].as_u64().unwrap_or_default());
			lane["folded"] = json!(m.mirror.folded.contains(&id));
			if let Some(cards) = lane["cards"].as_array_mut() {
				for card in cards {
					card["cursor"] = json!(m.mirror.cursor == card["id"].as_u64().map(CardId));
				}
			}
		}
	}
	value
}

/// Reads the same bounded lanes and cards for mounted and closed board models.
pub(crate) fn read_model(board: &Board, caps: &super::read::Caps) -> serde_json::Value {
	use serde_json::json;
	let mut left = caps.rows;
	let from = caps
		.from
		.unwrap_or(1)
		.saturating_sub(1)
		.min(board.lanes.len());
	let lanes: Vec<_> = board
		.lanes
		.iter()
		.skip(from)
		.take(caps.rows)
		.map(|lane| {
			let cards: Vec<_> = lane
				.cards
				.iter()
				.take(left)
				.map(|card| {
					let meta = card.meta();
					json!({
						"id": card.id.0, "text": super::read::prefix(&card.text, caps.chars),
						"text_clipped": super::read::prefix(&card.text, caps.chars).len() < card.text.len(),
						"done": card.done(), "tags": meta.tags, "due": meta.due.map(|d| d.to_string()),
						"subtasks": card.subtasks().map(|(done, total)| json!({
							"done": done, "total": total,
						})),
						"cursor": false,
					})
				})
				.collect();
			left = left.saturating_sub(cards.len());
			json!({
				"id": lane.id.0,
				"title": lane.title.as_deref().map(|s| super::read::prefix(s, caps.chars)),
				"complete": lane.complete, "folded": false,
				"more": lane.cards.len().saturating_sub(cards.len()), "cards": cards,
			})
		})
		.collect();
	let (open, done) = board.counts();
	json!({
		"open": open, "done": done, "first": from + 1, "total": board.lanes.len(),
		"more": board.lanes.len().saturating_sub(from + lanes.len()), "lanes": lanes,
	})
}

/// Every board block's model for `state.board_blocks[]`: the file, view,
/// lanes and cards shown, the selection, filter, edit, details and history,
/// and whether a renderer shows it in this window.
pub fn state(app: &Tern) -> serde_json::Value {
	let mut models: Vec<&model::BoardModel> = app.boards.models.iter().collect();
	models.sort_by_key(|m| m.id);
	let blocks: Vec<serde_json::Value> = models
		.into_iter()
		.map(|m| {
			let block = app.session.pane(m.id).and_then(Pane::board);
			let lanes: Vec<serde_json::Value> = m
				.board
				.lanes
				.iter()
				.enumerate()
				.map(|(l, lane)| {
					let shown = m
						.mirror
						.shown_cards
						.get(l)
						.map_or(lane.cards.len(), Vec::len);
					let cards: Vec<serde_json::Value> = lane
						.cards
						.iter()
						.map(|c| serde_json::json!({ "id": c.id.0, "text": c.text, "done": c.done() }))
						.collect();
					serde_json::json!({
						"id": lane.id.0,
						"title": lane.title,
						"complete": lane.complete,
						"shown": shown,
						"folded": m.mirror.folded.contains(&lane.id),
						"cards": cards,
					})
				})
				.collect();
			let card = |id: Option<CardId>| id.and_then(|c| m.board.card(c)).map(|c| c.text.clone());
			let (open, done) = m.board.counts();
			serde_json::json!({
				"id": m.id,
				"path": block.map(|b| b.path.to_string_lossy().into_owned()),
				"view": block.map(|b| b.view.code()),
				"hide_done": block.is_some_and(|b| b.hide_done),
				"phase": m.phase.code(),
				"exists": m.phase == Phase::Ready && !m.missing,
				"done_lane": m.board.done_lane(),
				"open": open,
				"done": done,
				"lanes": lanes,
				"cursor": card(m.mirror.cursor),
				"lane": m.mirror.lane,
				"filter": m.mirror.query,
				"editing": m.mirror.editing,
				"draft": m.mirror.editing.as_ref().and_then(|_| m.mirror.draft.clone()),
				"details": card(m.mirror.details),
				"moving": card(m.mirror.moving),
				"can_undo": m.history.can_undo() || m.mirror.can_undo,
				"can_redo": m.history.can_redo() || m.mirror.can_redo,
				"revision": m.revision,
				"mounted": app.stage.registered::<BoardView>(m.id).is_some(),
			})
		})
		.collect();
	serde_json::Value::Array(blocks)
}

/// The phone's levels above where block `id` is
/// ([`super::phone_nav`]), root first; empty at its root: the card page
/// sits under the board (`["TODO.md"]`).
pub fn phone_crumbs(app: &Tern, id: u64) -> Vec<super::phone_nav::Crumb> {
	let open = crate::view::phone::on(app)
		&& app
			.boards
			.models
			.get(id)
			.is_some_and(|m| m.mirror.details.is_some());
	if !open {
		return Vec::new();
	}
	let label = app
		.session
		.pane(id)
		.and_then(Pane::board)
		.map_or_else(|| tr!("blocks.board.board").into_owned(), |b| b.name().to_owned());
	vec![super::phone_nav::Crumb { label }]
}

/// Goes up `levels` of block `id`'s [`phone_crumbs`]: the card page closes
/// (it leaves on its CSS exit).
pub fn phone_pop(app: &mut Tern, id: u64, levels: usize) {
	if levels > 0 {
		view::dispatch_event(
			app,
			id,
			"board",
			"click",
			&json!({ "cmd": "close_details" }).to_string(),
		);
		app.render();
	}
}

#[cfg(test)]
mod tests {
	use std::path::{Path, PathBuf};

	use super::{git_paths, pick, root_of};

	#[test]
	fn the_look_asks_for_git_from_the_folder_up_to_the_root() {
		assert_eq!(git_paths(Path::new("/home/me/src/app")), [
			PathBuf::from("/home/me/src/app/.git"),
			PathBuf::from("/home/me/src/.git"),
			PathBuf::from("/home/me/.git"),
			PathBuf::from("/home/.git"),
			PathBuf::from("/.git"),
		]);
		// A remote home the hub expands.
		assert_eq!(git_paths(Path::new("~")), [PathBuf::from("~/.git")]);
	}

	#[test]
	fn the_deepest_checkout_is_the_root_else_the_folder() {
		let dir = Path::new("/home/me/src/app/web");
		assert_eq!(root_of(dir, &[false, true, false, true, false]), Path::new("/home/me/src/app"));
		assert_eq!(root_of(dir, &[true, true, false, false, false]), dir);
		assert_eq!(root_of(dir, &[false; 5]), dir);
	}

	#[test]
	fn the_first_task_file_found_wins_else_a_new_todo() {
		let root = Path::new("/home/me/app");
		assert_eq!(
			pick(root, &[false, false, true, false, true]).as_os_str(),
			"/home/me/app/TASKS.md"
		);
		assert_eq!(
			pick(root, &[false, true, false, false, false]).as_os_str(),
			"/home/me/app/todo.md"
		);
		assert_eq!(pick(root, &[false; 5]).as_os_str(), "/home/me/app/TODO.md");
	}
}
