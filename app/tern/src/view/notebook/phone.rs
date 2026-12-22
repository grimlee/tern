//! A notebook on the phone (`styles/notebook-phone.css`): the desktop's
//! toolbar, gutter and side sheet give way to what a thumb reaches.
//!
//! ```text
//! .tn-nb [.nb-typing .lifting]
//!   .nb-pchips    (● Python 3.15.2)  (☰ Outline)  ({} Variables)
//!   .nb-scroll    prose in the Reader column; code cells as code cards
//!                 (.nb-ch: [12] · ≡ · Run · ⋯), outputs under them
//!   .nb-scrim     dims the page under a lifted cell and its menu
//!   .bp           the action pill: + Cell · ↑ · ↓ · Run (Interrupt)
//!   .nb-keys      while a code cell is edited: completion chips, then
//!                 Tab ( ) [ ] : = ' " and Run
//! ```
//!
//! - **Chips.** The kernel chip (its state as a dot) opens the kernel sheet:
//!   Interrupt, Restart…, Restart and run all…, Change kernel…, Shut down.
//!   Outline and Variables open the inspector sheet ([`inspector`]) on their
//!   pane: Outline · Variables · Cell in one segmented sheet, replacing the
//!   side sheet. A variable pushes its value inside the sheet (a frame as its
//!   table), evaluated by the kernel on its own ([`kernel::peek`]).
//! - **The action pill** ([`block_pill`]): + Cell (Code / Markdown below the
//!   selection), ↑ ↓ move the selected cell (the ≡ drag's twins,
//!   [`super::drag`]), and the white Run that runs the selection and selects
//!   the next cell; while anything runs it is Interrupt in the same slot. A
//!   long press on Run offers Run all, Run above, Run below and Restart and run
//!   all.
//! - **The cell menu** ([`cell_menu`]): a long press on a cell (or its ⋯) lifts
//!   it over a dimmed page and opens Run / Run above / Run below as tiles, then
//!   Insert, Turn into, Move up / down, Copy, Clear output, Tags… and Delete
//!   (with an Undo toast).
//! - **The code key row** rides the keyboard while a code cell is edited: the
//!   kernel's completions as chips (they ask while typing here), the keys
//!   Python needs that a phone keyboard hides, and Run.
//!
//! Haptics: impact light as a run starts, the error notification when one
//! fails, a selection tick per ↑ ↓ move and segment, impact medium as a
//! cell lifts for its menu, success when a restarted kernel is back.

use stencil_i18n::tr;
use stencil_kit::{MenuItem, Segmented, SegmentedAction, ToastLevel};
use stencil_notebook::{CellKind, kernel::RequestId};
use stencil_platform::Key;
use stencil_ui::{Document, InputEvent, NodeId, Physical, Tag, ui};
use tern_icons::Icon;

use super::{
	NotebookView, Phase, chord_in, contents, kernel,
	keymap_notebook::Chord,
	model::Run,
	ops::{self, Place},
	output::{self, OutputArea},
	properties, variables,
};
use crate::{
	session::notebook::Sheet,
	view::{
		Tern,
		block_pill::{self, Act},
		menus, phone,
		phone_sheet::{self, Detent, Row, Spec},
		touch::{self, Haptic},
	},
};

/// The most completions the key row shows.
const CHIPS: usize = 8;

/// The code key row's keys: what each shows, its name, what it types
/// (`None`: Tab, pressed as the key).
fn keys() -> [(&'static str, std::borrow::Cow<'static, str>, Option<char>); 9] {
	[
		("Tab", tr!("blocks.notebook.tab"), None),
		("(", tr!("blocks.notebook.left_parenthesis"), Some('(')),
		(")", tr!("blocks.notebook.right_parenthesis"), Some(')')),
		("[", tr!("blocks.notebook.left_bracket"), Some('[')),
		("]", tr!("blocks.notebook.right_bracket"), Some(']')),
		(":", tr!("blocks.notebook.colon"), Some(':')),
		("=", tr!("blocks.notebook.equals"), Some('=')),
		("'", tr!("blocks.notebook.quote"), Some('\'')),
		("\"", tr!("blocks.notebook.double_quote"), Some('"')),
	]
}

/// Actions emitted by the chip bar.
#[derive(Clone, Copy, Debug)]
enum ChipsAction {
	KernelSheet,
	Inspector(Pane),
}

/// The pane projects the same live kernel as its desktop toolbar.
pub(super) fn chips(doc: &mut Document, parent: NodeId, chip: kernel::Chip, label: &str) -> NodeId {
	let aria = tr!("blocks.notebook.kernel_label_state", label = label, state = state(chip));
	ui!(retain doc, parent =>
			<div class="nb-pchips" role="toolbar" aria-label={tr!("blocks.notebook.notebook")}>
				<button class="nb-pc nb-pc-k tp-press tp-btn" type="button"
					aria-haspopup="dialog"
					aria-label={aria}
					class:off={chip == kernel::Chip::NotStarted}
					class:starting={chip == kernel::Chip::Starting}
					class:idle={chip == kernel::Chip::Idle}
					class:busy={chip == kernel::Chip::Busy}
					class:dead={chip == kernel::Chip::Dead}
					on:click={ChipsAction::KernelSheet}>
					<span class="nb-pc-dot" aria-hidden="true"/>
					<span class="nb-pc-l">{label}</span>
				</button>
				<button class="nb-pc nb-pc-o tp-press tp-btn" type="button" aria-haspopup="dialog"
					on:click={ChipsAction::Inspector(Pane::Outline)}>
					<i:list/><span class="nb-pc-l">{tr!("blocks.notebook.outline")}</span>
				</button>
				<button class="nb-pc nb-pc-v tp-press tp-btn" type="button" aria-haspopup="dialog"
					on:click={ChipsAction::Inspector(Pane::Variables)}>
					<i:braces/><span class="nb-pc-l">{tr!("blocks.notebook.variables")}</span>
				</button>
			</div>
	)
}

#[derive(Clone, Copy, Debug)]
enum KeysAction {
	Pick(usize),
	Type(Option<char>),
	RunEdited,
}

/// A press on the key row leaves the editor focused: the keyboard stays.
fn key_row(doc: &mut Document, root: NodeId, typing: bool, matches: &[String]) {
	ui!(retain doc, root =>
			<div class="nb-keys" data-keyrow="" role="toolbar" aria-label={tr!("blocks.notebook.code_keys")}
				hidden={(!typing).then_some("")}
				class:cmp={!matches.is_empty()}
				on:pointerdown={|_doc, ev| ev.keep_focus()}>
				<div class="nb-kcmp" role="group" aria-label={tr!("blocks.notebook.completions")}>
					for (i, text) in matches.iter().enumerate(), key = (i, text.clone()) {
						<button class="nb-kc tp-press tp-btn" type="button"
							on:click={KeysAction::Pick(i)}>{text.as_str()}</button>
					}
				</div>
				<div class="nb-krow">
					<div class="nb-kscroll">
						for (i, (label, name, typed)) in keys().into_iter().enumerate(), key = i {
							<button class="nb-k tp-press tp-btn" type="button" aria-label={name}
								on:click={KeysAction::Type(typed)}>{label}</button>
						}
					</div>
					<button class="nb-k nb-k-run tp-press tp-btn" type="button"
						aria-label={tr!("blocks.notebook.run_cell")}
						on:click={KeysAction::RunEdited}><i:play/>{tr!("blocks.notebook.run")}</button>
				</div>
			</div>
	);
}

/// Inputs last pushed to the action pill (`block_pill::set`).
#[derive(Clone, Copy, PartialEq, Eq)]
struct PillState {
	view_ready: bool,
	ready:      bool,
	busy:       bool,
	first:      bool,
	last:       bool,
}

/// A notebook block's phone chrome (a field of [`NotebookView`]).
pub struct Phone {
	/// The action pill.
	pill:       block_pill::Pill,
	/// The cell lifted under its menu.
	lifted:     Option<u32>,
	/// Failed runs seen (the error haptic plays as the count grows).
	failures:   u64,
	/// A restart was asked from the kernel sheet: success plays once the
	/// kernel is back.
	restarting: bool,
	/// The open inspector sheet.
	inspector:  Option<Inspector>,
}

/// The inspector sheet's panes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
	/// The headings.
	Outline,
	/// The kernel's variables.
	Variables,
	/// The selected cell: kind, id, tags, metadata.
	Cell,
}

impl Pane {
	/// Its segment's value.
	const fn code(self) -> &'static str {
		match self {
			Self::Outline => "outline",
			Self::Variables => "variables",
			Self::Cell => "cell",
		}
	}

	/// The pane a segment value names.
	fn from_code(code: &str) -> Option<Self> {
		[Self::Outline, Self::Variables, Self::Cell]
			.into_iter()
			.find(|p| p.code() == code)
	}

	/// The pane standing for a desktop side sheet (`None`: Help, which the
	/// phone has no pane for).
	pub const fn of(sheet: Sheet) -> Option<Self> {
		match sheet {
			Sheet::Contents => Some(Self::Outline),
			Sheet::Properties => Some(Self::Cell),
			Sheet::Variables => Some(Self::Variables),
			Sheet::Help => None,
		}
	}
}

/// All actions are delivered through the current inspector page, including
/// those from rows retained across selection and kernel updates.
#[derive(Clone)]
enum InspectorAction {
	Switch(Pane),
	Refresh,
	Go(u32),
	Peek(String),
	AddTags(u32, Vec<String>),
	RemoveTag(u32, String),
}

fn inspector_head(doc: &mut Document, page: NodeId, pane: Pane) {
	ui!(retain doc, page =>
			<div class="nb-insp-head">
				<Segmented class:mode-seg={true}
					aria-label={tr!("blocks.notebook.inspector")}
					on:action={|doc, node, act: &SegmentedAction| {
						let SegmentedAction::Select(val) = act;
						if let Some(pane) = Pane::from_code(val) {
							doc.emit(node, InspectorAction::Switch(pane));
						}
						true
					}}
					props={Segmented::default()
						.options(vec![
							(Pane::Outline.code().to_owned(), tr!("blocks.notebook.outline").into_owned()),
							(Pane::Variables.code().to_owned(), tr!("blocks.notebook.variables").into_owned()),
							(Pane::Cell.code().to_owned(), tr!("blocks.notebook.cell").into_owned()),
						])
						.value(pane.code())}/>
				<button class="nb-insp-refresh tp-press tp-btn" type="button"
					hidden={(pane != Pane::Variables).then_some("")}
					aria-label={tr!("blocks.notebook.refresh_variables")}
					on:click={InspectorAction::Refresh}><i:refresh/></button>
			</div>
	);
}

/// The open inspector sheet.
struct Inspector {
	/// The pane showing.
	pane:    Pane,
	/// The sheet's independently mounted page.
	page:    NodeId,
	/// What the variables listing was last asked after
	/// ([`variables::stamp`]).
	asked:   Option<(Option<u32>, Option<u32>)>,
	/// The listing asked for.
	pending: Option<RequestId>,
	/// A variable's value pushed over the pane.
	value:   Option<OutputArea>,
}

/// The controls share the pane's lifetime; the inspector owns its page.
pub fn mount(doc: &mut Document, root: NodeId, id: u64) -> Phone {
	doc.on_action::<ChipsAction>(root, move |doc, act| {
		let act = *act;
		crate::view::defer(doc, move |app| match act {
			ChipsAction::KernelSheet => kernel_sheet(app, id),
			ChipsAction::Inspector(pane) => inspector(app, id, pane),
		});
		true
	});
	ui!(retain doc, root => <div class="nb-scrim" aria-hidden="true"/>);
	let pill = block_pill::mount(doc, root);
	doc.on_action::<KeysAction>(root, move |doc, act| {
		let act = *act;
		let focus = doc.focused();
		crate::view::defer(doc, move |app| {
			if app.ui.focused() != focus || !app.ui.contains(root) {
				return;
			}
			match act {
				KeysAction::Pick(i) => super::complete::pick(app, id, i),
				KeysAction::Type(ch) => key(app, ch),
				KeysAction::RunEdited => run_edited(app, id),
			}
		});
		true
	});
	Phone { pill, lifted: None, failures: 0, restarting: false, inspector: None }
}

impl Phone {
	/// A pushed variable may contain images, just like an inline result.
	pub(super) fn refresh_images(&mut self, doc: &mut Document) {
		if let Some(area) = self.inspector.as_mut().and_then(|ins| ins.value.as_mut()) {
			area.refresh_images(doc);
		}
	}

	/// The cell lifted under its menu.
	pub const fn lifted(&self) -> Option<u32> {
		self.lifted
	}
}

/// Brings block `id`'s phone chrome up to date: the chip, the pill, the key
/// row, the inspector sheet; plays the haptics of runs that ended.
pub fn sync(app: &mut Tern, id: u64) {
	if !phone::on(app) {
		return;
	}
	unlift(app, id);
	let mut feel = None;
	{
		let Tern { ui, stage, .. } = &mut *app;
		let Some(view) = stage.registered_mut::<crate::view::notebook::NotebookView>(id) else {
			return;
		};
		let editing = view.editing(ui);
		let model = view.model.as_ref();
		let selected = model.map(|m| m.selected());
		let count = model.map_or(0, |m| m.cells.len());
		let chip = view.kernel.chip_state();
		let view_ready = view.phase == Phase::Ready;
		let ready = view_ready && count > 0;
		let busy = view.busy();
		let first = selected.as_ref().is_none_or(|s| s.start == 0);
		let last = selected.as_ref().is_none_or(|s| s.end >= count);
		let typing = editing.is_some_and(|key| {
			model
				.and_then(|m| m.get(key))
				.is_some_and(|c| c.kind == CellKind::Code)
		});
		if view.phone.failures != view.kernel.failures {
			if view.kernel.failures > view.phone.failures {
				feel = Some(Haptic::Error);
			}
			view.phone.failures = view.kernel.failures;
		}
		if view.phone.restarting && chip == kernel::Chip::Idle {
			view.phone.restarting = false;
			feel = Some(Haptic::Success);
		}
		let state = PillState { view_ready, ready, busy, first, last };
		let pill = view.phone.pill;
		ui.memo::<PillState, _>(pill.root, state, |doc, _| sync_pill(doc, &pill, id, state));
		ui.toggle_class(view.root, "nb-typing", typing);
		key_row(ui, view.root, typing, &view.complete.matches(CHIPS));
	}
	sync_inspector(app, id);
	if let Some(h) = feel {
		touch::haptic(app, h);
	}
}

/// Updates the action pill's buttons.
fn sync_pill(doc: &mut Document, pill: &block_pill::Pill, id: u64, state: PillState) {
	let run = if state.busy {
		Act::new(tr!("blocks.notebook.interrupt"))
			.primary()
			.key("interrupt")
			.on_click(move |doc| {
				crate::view::defer(doc, move |app| chord_in(app, id, Chord::Interrupt))
			})
	} else {
		Act::new(tr!("blocks.notebook.run"))
			.icon(Icon::Play)
			.primary()
			.key("run")
			.off(!state.ready)
			.on_click(move |doc| crate::view::defer(doc, move |app| run_next(app, id)))
			.on_hold(move |doc| crate::view::defer(doc, move |app| run_menu(app, id)))
	};
	block_pill::set(doc, *pill, vec![
		Act::new(tr!("blocks.notebook.cell"))
			.icon(Icon::Plus)
			.key("cell")
			.off(!state.view_ready)
			.on_click(move |doc| crate::view::defer(doc, move |app| add_menu(app, id))),
		Act::new(tr!("blocks.notebook.move_cell_up"))
			.icon(Icon::ArrowUp)
			.bare()
			.key("up")
			.off(!state.ready || state.first)
			.on_click(move |doc| {
				crate::view::defer(doc, move |app| move_cell(app, id, Chord::MoveUp))
			}),
		Act::new(tr!("blocks.notebook.move_cell_down"))
			.icon(Icon::ArrowDown)
			.bare()
			.key("down")
			.off(!state.ready || state.last)
			.on_click(move |doc| {
				crate::view::defer(doc, move |app| move_cell(app, id, Chord::MoveDown))
			}),
		run,
	]);
}

/// What the kernel chip's state is called.
fn state(chip: kernel::Chip) -> std::borrow::Cow<'static, str> {
	match chip {
		kernel::Chip::NotStarted => tr!("blocks.notebook.not_started_starts_on_the_first_run_2"),
		kernel::Chip::Starting => tr!("blocks.notebook.starting_3"),
		kernel::Chip::Idle => tr!("blocks.notebook.idle_2"),
		kernel::Chip::Busy => tr!("blocks.notebook.busy_2"),
		kernel::Chip::Dead => tr!("blocks.notebook.dead_2"),
	}
}

/// The action pill's Run: runs the selection and selects the cell after
/// it (impact light as it starts).
fn run_next(app: &mut Tern, id: u64) {
	chord_in(app, id, Chord::RunSelectBelow);
	touch::haptic(app, Haptic::Light);
}

/// A card's Run: runs cell `key` alone (Stop while it runs or waits:
/// interrupts the kernel).
pub fn run_cell(app: &mut Tern, id: u64, key: u32) {
	let waiting = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| v.model.as_ref()?.get(key))
		.is_some_and(|c| c.run != Run::Idle);
	if waiting {
		chord_in(app, id, Chord::Interrupt);
		return;
	}
	select(app, id, key);
	chord_in(app, id, Chord::Run);
	touch::haptic(app, Haptic::Light);
}

/// The key row's Run: runs the edited cell; the keyboard goes down so its
/// output shows.
fn run_edited(app: &mut Tern, id: u64) {
	chord_in(app, id, Chord::Run);
	touch::haptic(app, Haptic::Light);
}

/// ↑ or ↓ in the pill: the selected cell moves (on snappy), a selection
/// tick.
fn move_cell(app: &mut Tern, id: u64, chord: Chord) {
	chord_in(app, id, chord);
	touch::haptic(app, Haptic::Selection);
}

/// Makes cell `key` of block `id` the selection.
fn select(app: &mut Tern, id: u64, key: u32) {
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
		&& let Some(model) = &mut view.model
		&& let Some(index) = model.index(key)
	{
		model.select(index);
	}
}

/// A key of the code key row: types its character into the edited cell, or
/// presses Tab (indent, or the kernel's completions after a word).
fn key(app: &mut Tern, typed: Option<char>) {
	if let Some(c) = typed {
		app.ui.handle_input(InputEvent::Text(c.to_string()));
	} else {
		let (code, unshifted) = Key::Tab.us_physical();
		let physical = Physical { code, unshifted };
		let mods = stencil_ui::Modifiers::default();
		app.ui
			.handle_input(InputEvent::KeyDown { key: Key::Tab, mods, repeat: false, physical });
		app.ui
			.handle_input(InputEvent::KeyUp { key: Key::Tab, mods, physical });
	}
}

/// The pill's action named `key` (its `data-key`), in block `id`.
fn pill_button(app: &Tern, id: u64, key: &str) -> Option<NodeId> {
	let pill = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)?
		.phone
		.pill
		.pill;
	app.ui.children(pill).iter().copied().find(|&b| {
		app.ui
			.attr(b, "data-key")
			.and_then(|v| v.text())
			.is_some_and(|v| v == key)
	})
}

/// Opens `items` over `anchor` (a control of the pill), its left edge (or
/// its right with `right`) on the anchor's.
fn menu_above(app: &mut Tern, anchor: Option<NodeId>, items: Vec<MenuItem>, right: bool) {
	let r = anchor.map_or_default(|a| app.ui.rect(a).raw());
	let menu = menus::open_at(app, r.x, r.y, items);
	app.ui
		.attach_component_sheets(menu.root, stencil_kit::POPUP_HOST, &[super::PHONE]);
	app.ui.add_class(menu.root, "nb-pmenu");
	let size = {
		app.ui.rect(menu.root).raw();
		app.ui.box_size(menu.root)
	};
	let x = if right { r.x + r.w - size.w } else { r.x };
	stencil_kit::place_at(&mut app.ui, menu.root, x.max(8.0), (r.y - size.h - 8.0).max(8.0));
}

/// + Cell: Code or Markdown, inserted below the selection.
fn add_menu(app: &mut Tern, id: u64) {
	let anchor = pill_button(app, id, "cell");
	let insert = move |kind: CellKind| {
		move |doc: &mut Document| {
			crate::view::defer(doc, move |app| {
				ops::insert(app, id, Place::Below, kind, false);
				app.render();
			});
		}
	};
	let items = vec![
		MenuItem::new(tr!("blocks.notebook.code"))
			.lead(Icon::Code)
			.on_click(insert(CellKind::Code)),
		MenuItem::new(tr!("blocks.notebook.markdown"))
			.lead(Icon::Markdown)
			.on_click(insert(CellKind::Markdown)),
	];
	menu_above(app, anchor, items, false);
}

/// A long press on Run: the other runs.
fn run_menu(app: &mut Tern, id: u64) {
	let anchor = pill_button(app, id, "run");
	touch::haptic(app, Haptic::Medium);
	let run = move |chord: Chord| {
		move |doc: &mut Document| {
			crate::view::defer(doc, move |app| {
				chord_in(app, id, chord);
				touch::haptic(app, Haptic::Light);
			});
		}
	};
	let items = vec![
		MenuItem::new(tr!("blocks.notebook.run_all"))
			.lead(Icon::Play)
			.on_click(run(Chord::RunAll)),
		MenuItem::new(tr!("blocks.notebook.run_above")).on_click(run(Chord::RunAbove)),
		MenuItem::new(tr!("blocks.notebook.run_below")).on_click(run(Chord::RunBelow)),
		MenuItem::separator(),
		MenuItem::new(tr!("blocks.notebook.restart_and_run_all"))
			.lead(Icon::FastForward)
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| restart(app, id, kernel::After::RunAll));
			}),
	];
	menu_above(app, anchor, items, true);
}

/// A long press at `target` (cell body or an output row): opens the enclosing
/// cell's menu when on a phone.
pub(super) fn held_at(app: &mut Tern, id: u64, target: NodeId) -> bool {
	if !phone::on(app) || app.ui.closest(target, "input,textarea").is_some() {
		return false;
	}
	let Some(cell) = app.ui.closest(target, ".nb-cell") else {
		return false;
	};
	// In the editor being edited a long press is the text's (selection).
	if app.ui.has_class(cell, "edit") && app.ui.closest(target, ".ed-code").is_some() {
		return false;
	}
	let Some(key) = super::cells::key(&app.ui, cell) else {
		return false;
	};
	cell_menu(app, id, key, true);
	true
}

/// Cell `key`'s menu: the cell becomes the selection and lifts over the
/// dimmed page (from a long press `held`, with an impact), its menu
/// beside it: the runs as tiles first, then the cell's operations.
pub fn cell_menu(app: &mut Tern, id: u64, key: u32, held: bool) {
	app.session.focus(id);
	select(app, id, key);
	// The press may have put the caret in the cell's editor: the menu
	// closes back to the cells, not to the keyboard.
	if let Some(scroll) = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.map(|v| v.scroll(&app.ui))
	{
		app.ui.focus(scroll);
	}
	app.render();
	let Some((root, cell, kind, prompt, at, count, outputs)) = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| {
			let cv = v.views.get(key)?;
			let model = v.model.as_ref()?;
			let c = model.get(key)?;
			let at = model.cells.position(key)?;
			Some((
				v.root,
				cv.root,
				c.kind,
				super::cells::prompt(c),
				at,
				model.cells.len(),
				!c.outputs.is_empty(),
			))
		})
	else {
		return;
	};
	if held {
		touch::haptic(app, Haptic::Medium);
	}
	app.ui.add_class(cell, "nb-lift");
	app.ui.add_class(root, "lifting");
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	{
		view.phone.lifted = Some(key);
	}
	#[derive(Clone, Copy)]
	struct CellTileAction(Chord);
	let ui = &mut app.ui;
	let tiles = ui.create(Tag::Span);
	ui.on_action::<CellTileAction>(tiles, move |doc, CellTileAction(chord)| {
		let chord = *chord;
		crate::view::defer(doc, move |app| {
			select(app, id, key);
			chord_in(app, id, chord);
			touch::haptic(app, Haptic::Light);
		});
		true
	});
	ui!(patch ui, tiles =>
		<span class="nb-tiles">
			<button class="nb-tile tp-press" type="button" role="menuitem"
				on:click={CellTileAction(Chord::Run)}>
				<i:play/><span class="nb-tile-l">{tr!("blocks.notebook.run")}</span>
			</button>
			<button class="nb-tile tp-press" type="button" role="menuitem"
				on:click={CellTileAction(Chord::RunAbove)}>
				<i:arrow-up/><span class="nb-tile-l">{tr!("blocks.notebook.run_above")}</span>
			</button>
			<button class="nb-tile tp-press" type="button" role="menuitem"
				on:click={CellTileAction(Chord::RunBelow)}>
				<i:arrow-down/><span class="nb-tile-l">{tr!("blocks.notebook.run_below")}</span>
			</button>
		</span>
	);
	let insert = move |kind: CellKind| {
		move |doc: &mut Document| {
			crate::view::defer(doc, move |app| {
				select(app, id, key);
				ops::insert(app, id, Place::Below, kind, false);
				app.render();
			});
		}
	};
	let act = move |chord: Chord| {
		move |doc: &mut Document| {
			crate::view::defer(doc, move |app| {
				select(app, id, key);
				chord_in(app, id, chord);
			});
		}
	};
	let (turn, into) = if kind == CellKind::Code {
		(tr!("blocks.notebook.turn_into_markdown"), Chord::ToMarkdown)
	} else {
		(tr!("blocks.notebook.turn_into_code"), Chord::ToCode)
	};
	let shift = move |chord: Chord| {
		move |doc: &mut Document| {
			crate::view::defer(doc, move |app| {
				select(app, id, key);
				move_cell(app, id, chord);
			});
		}
	};
	// Only the ways the cell can go: the first goes no higher.
	let mut moves = Vec::new();
	if at > 0 {
		moves.push(
			MenuItem::new(tr!("core.menus.up"))
				.lead(Icon::ArrowUp)
				.on_click(shift(Chord::MoveUp)),
		);
	}
	if at + 1 < count {
		moves.push(
			MenuItem::new(tr!("core.menus.down"))
				.lead(Icon::ArrowDown)
				.on_click(shift(Chord::MoveDown)),
		);
	}
	let mut items = vec![
		MenuItem::bare_row(tr!("blocks.notebook.run"), tiles),
		MenuItem::submenu(tr!("blocks.notebook.insert_below"), vec![
			MenuItem::new(tr!("blocks.notebook.code"))
				.lead(Icon::Code)
				.on_click(insert(CellKind::Code)),
			MenuItem::new(tr!("blocks.notebook.markdown"))
				.lead(Icon::Markdown)
				.on_click(insert(CellKind::Markdown)),
		]),
		MenuItem::new(turn)
			.lead(if kind == CellKind::Code {
				Icon::Markdown
			} else {
				Icon::Code
			})
			.on_click(act(into)),
	];
	if !moves.is_empty() {
		items.push(menus::move_submenu(moves));
	}
	items.extend([
		MenuItem::separator(),
		MenuItem::new(tr!("blocks.notebook.copy"))
			.lead(Icon::Copy)
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| {
					select(app, id, key);
					if ops::copy(app, id, false) {
						stencil_kit::toast_level(
							&mut app.ui,
							ToastLevel::Info,
							&tr!("blocks.notebook.copied_the_cell"),
							"",
						);
					}
				});
			}),
	]);
	// Clear output only where there is output to clear.
	if kind == CellKind::Code && outputs {
		items.push(
			MenuItem::new(tr!("blocks.notebook.clear_output"))
				.lead(Icon::Eraser)
				.on_click(act(Chord::ClearOutput)),
		);
	}
	let what = match kind {
		CellKind::Code => format!("cell {}", prompt.trim_end_matches(':')),
		CellKind::Markdown => tr!("blocks.notebook.markdown_cell").into_owned(),
		CellKind::Raw => tr!("blocks.notebook.raw_cell_2").into_owned(),
	};
	items.extend([
		MenuItem::new(tr!("blocks.notebook.tags"))
			.lead(Icon::Tag)
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| {
					select(app, id, key);
					inspector(app, id, Pane::Cell);
				});
			}),
		MenuItem::separator(),
		MenuItem::new(tr!("blocks.notebook.delete"))
			.lead(Icon::Trash)
			.danger()
			.on_click(move |doc: &mut Document| {
				let what = what.clone();
				crate::view::defer(doc, move |app| {
					select(app, id, key);
					chord_in(app, id, Chord::Delete);
					touch::haptic(app, Haptic::Light);
					phone_sheet::undo_toast(
						app,
						&tr!("blocks.notebook.deleted_what", what = stencil_i18n::Arg::display(&what)),
						move |app| {
							chord_in(app, id, Chord::Undo);
						},
					);
				});
			}),
	]);
	let mut r = app.ui.rect(cell).raw();
	let menu = menus::open_at(app, r.x + 16.0, r.y + r.h + 8.0, items);
	app.ui
		.attach_component_sheets(menu.root, stencil_kit::POPUP_HOST, &[super::PHONE]);
	app.ui.add_class(menu.root, "nb-cmenu");
	// Beside the cell: under it where it fits, else over it; where neither
	// fits the cell scrolls to the top first, then the menu goes under it
	// (or at the screen's foot over its lower part).
	let size = {
		app.ui.rect(menu.root).raw();
		app.ui.box_size(menu.root)
	};
	let vh = app.ui.viewport.h;
	if r.y + r.h + 8.0 + size.h > vh - 16.0 && r.y - 8.0 - size.h < 8.0 {
		app.ui
			.scroll_into_view(cell, stencil_ui::ScrollBlock::Start);
		r = app.ui.rect(cell).raw();
	}
	let y = if r.y + r.h + 8.0 + size.h <= vh - 16.0 {
		r.y + r.h + 8.0
	} else if r.y - 8.0 - size.h >= 8.0 {
		r.y - 8.0 - size.h
	} else {
		vh - 16.0 - size.h
	};
	stencil_kit::place_at(&mut app.ui, menu.root, r.x + 16.0, y.max(8.0));
}

/// Settles block `id`'s lifted cell back once its menu closed.
pub fn unlift(app: &mut Tern, id: u64) {
	if menus::is_open(app) {
		return;
	}
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	else {
		return;
	};
	let Some(key) = view.phone.lifted.take() else {
		return;
	};
	let root = view.root;
	let cell = view.views.get(key).map(|cv| cv.root);
	app.ui.remove_class(root, "lifting");
	if let Some(cell) = cell {
		app.ui.remove_class(cell, "nb-lift");
	}
}

/// Restarts block `id`'s kernel (asking first, as the settings say), then
/// `after`; success plays once it is back.
fn restart(app: &mut Tern, id: u64, after: kernel::After) {
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	{
		view.phone.restarting = view.kernel.started();
	}
	kernel::ask_restart(app, id, after);
	app.render();
}

// ------------------------------------------------------------------ kernel

/// The kernel chip's sheet: what the kernel is doing and what to do to it.
pub fn kernel_sheet(app: &mut Tern, id: u64) {
	let Some(view) = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
	else {
		return;
	};
	let (chip, label, _) = view.kernel.chip();
	let started = view.kernel.started();
	let busy = view.busy();
	let python = view
		.kernel
		.python
		.as_ref()
		.and_then(|p| p.file_name())
		.map_or_else(
			|| tr!("blocks.notebook.automatic").into_owned(),
			|n| n.to_string_lossy().into_owned(),
		);
	let sub = match chip {
		kernel::Chip::NotStarted => tr!("blocks.notebook.starts_on_the_first_run").into_owned(),
		kernel::Chip::Starting => tr!("blocks.notebook.starting").into_owned(),
		kernel::Chip::Idle => tr!("blocks.notebook.idle").into_owned(),
		kernel::Chip::Busy => tr!("blocks.notebook.busy").into_owned(),
		kernel::Chip::Dead => view
			.kernel
			.dead
			.clone()
			.unwrap_or_else(|| tr!("blocks.notebook.dead").into_owned()),
	};
	let spec = Spec::new(label)
		.sub(sub)
		.at(Detent::Medium)
		.class("nb-ksheet");
	phone_sheet::open(app, spec, move |app, parts| {
		let doc = &mut app.ui;
		let g = phone_sheet::group(doc, parts.page, &tr!("blocks.notebook.kernel"));
		Row::new(tr!("blocks.notebook.interrupt"))
			.icon(Icon::Stop)
			.key("interrupt")
			.disabled(!busy)
			.on_click(move |doc| {
				crate::view::defer(doc, move |app| {
					phone_sheet::close(app);
					chord_in(app, id, Chord::Interrupt);
				});
			})
			.mount(doc, g);
		Row::new(tr!("blocks.notebook.restart"))
			.icon(Icon::Repeat)
			.key("restart")
			.disabled(!started)
			.on_click(move |doc| {
				crate::view::defer(doc, move |app| {
					phone_sheet::close(app);
					restart(app, id, kernel::After::Nothing);
				});
			})
			.mount(doc, g);
		Row::new(tr!("blocks.notebook.restart_and_run_all"))
			.icon(Icon::FastForward)
			.key("restart-run")
			.on_click(move |doc| {
				crate::view::defer(doc, move |app| {
					phone_sheet::close(app);
					restart(app, id, kernel::After::RunAll);
				});
			})
			.mount(doc, g);
		let g = phone_sheet::group(doc, parts.page, &tr!("blocks.notebook.interpreter"));
		Row::new(tr!("blocks.notebook.change_kernel"))
			.icon(Icon::AppPython)
			.key("change")
			.value(python)
			.chevron()
			.on_click(move |doc| {
				crate::view::defer(doc, move |app| {
					phone_sheet::close(app);
					kernel::open_picker(app, id);
				});
			})
			.mount(doc, g);
		Row::new(tr!("blocks.notebook.shut_down"))
			.icon(Icon::Power)
			.key("shutdown")
			.destructive()
			.disabled(!started)
			.on_click(move |doc| {
				crate::view::defer(doc, move |app| {
					phone_sheet::close(app);
					chord_in(app, id, Chord::Shutdown);
				});
			})
			.mount(doc, g);
	});
}

// ------------------------------------------------------------------ inspector

/// Opens block `id`'s inspector sheet on `pane`: Outline · Variables ·
/// Cell, one sheet on demand in place of the desktop's side sheet.
pub fn inspector(app: &mut Tern, id: u64, pane: Pane) {
	if !phone::on(app) {
		return;
	}
	app.session.focus(id);
	let Some(view) = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
	else {
		return;
	};
	let name = app
		.session
		.pane(id)
		.and_then(crate::session::Pane::notebook)
		.map_or_default(|b| b.name().to_owned());
	let (_, label, _) = view.kernel.chip();
	let after = view
		.model
		.as_ref()
		.and_then(|m| m.cells.iter().filter_map(|c| c.count).max());
	let sub = match after {
		Some(n) => {
			tr!("blocks.notebook.label_after_n", label = stencil_i18n::Arg::display(&label), n = n)
		},
		None => label,
	};
	let spec = Spec::new(name)
		.sub(sub)
		.at(Detent::Medium)
		.class("nb-insp")
		.skins(&[super::OUTPUT, super::PHONE])
		.on_close(move |app| {
			if let Some(view) = app
				.stage
				.registered_mut::<crate::view::notebook::NotebookView>(id)
			{
				view.phone.inspector = None;
				view.kernel.peek = None;
			}
		});
	phone_sheet::open(app, spec, move |app, parts| {
		let page = parts.page;
		app.ui.on_action::<InspectorAction>(page, move |doc, act| {
			let act = act.clone();
			crate::view::defer(doc, move |app| {
				let Some(view) = app.stage.registered::<NotebookView>(id) else {
					return;
				};
				if view
					.phone
					.inspector
					.as_ref()
					.is_none_or(|ins| ins.page != page)
				{
					return;
				}
				let current = view.model.as_ref().map(|m| m.selection.active);
				match act {
					InspectorAction::Switch(pane) => switch(app, id, pane),
					InspectorAction::Refresh => refresh(app, id),
					InspectorAction::Go(cell) => {
						phone_sheet::close(app);
						contents::go(app, id, cell);
					},
					InspectorAction::Peek(name) => push_value(app, id, &name),
					InspectorAction::AddTags(key, tags) => {
						if current == Some(key) {
							properties::add_tags(app, id, &tags);
						}
					},
					InspectorAction::RemoveTag(key, tag) => {
						if current == Some(key) {
							properties::remove_tag(app, id, &tag);
						}
					},
				}
			});
			true
		});
		if let Some(view) = app.stage.registered_mut::<NotebookView>(id) {
			view.phone.inspector =
				Some(Inspector { pane, page, asked: None, pending: None, value: None });
		}
	});
	app.render();
}

/// The inspector's segment moved to `pane`.
fn switch(app: &mut Tern, id: u64, pane: Pane) {
	if let Some(ins) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| v.phone.inspector.as_mut())
	{
		ins.pane = pane;
	}
	touch::haptic(app, Haptic::Selection);
	app.render();
}

/// Refresh: asks the kernel for its variables again.
fn refresh(app: &mut Tern, id: u64) {
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
		&& let Some(kernel) = view.kernel.kernel_mut()
	{
		let request = kernel.variables();
		if let Some(ins) = &mut view.phone.inspector {
			ins.pending = Some(request);
		}
	}
	app.render();
}

/// Ask for variables on entry and after runs; patch the current page and
/// any pushed result as the kernel responds.
fn sync_inspector(app: &mut Tern, id: u64) {
	let Tern { ui, stage, session, notebooks, .. } = &mut *app;
	let Some(view) = stage.registered_mut::<crate::view::notebook::NotebookView>(id) else {
		return;
	};
	let Some(mut ins) = view.phone.inspector.take() else {
		return;
	};
	if !ui.contains(ins.page) {
		return;
	}
	inspector_head(ui, ins.page, ins.pane);
	if ins.pane == Pane::Variables
		&& let Some(now) = variables::stamp(view)
		&& ins.asked != Some(now)
	{
		ins.asked = Some(now);
		if let Some(kernel) = view.kernel.kernel_mut() {
			ins.pending = Some(kernel.variables());
		}
	}
	ui!(retain ui, ins.page =>
		<div class="nb-insp-body">
			if ins.pane == Pane::Outline {
				{|doc, parent| outline(doc, parent, view)}
			} else if ins.pane == Pane::Variables {
				{|doc, parent| listing(doc, parent, view)}
			} else {
				{|doc, parent| cell_details(doc, parent, view)}
			}
		</div>
	);
	if let Some(area) = &mut ins.value
		&& let Some(page) = ui.parent(area.root())
	{
		let peek = view.kernel.peek.as_ref();
		let status = match peek {
			None => tr!("blocks.notebook.the_kernel_isn_t_running_run_a_cell_first"),
			Some(p) if !p.done => tr!("blocks.notebook.evaluating"),
			Some(p) if p.outputs.items().is_empty() => tr!("blocks.notebook.it_shows_nothing"),
			Some(_) => std::borrow::Cow::Borrowed(""),
		};
		value_status(ui, page, &status);
		if let Some(p) = peek {
			#[cfg(desktop)]
			let runtime = crate::notebook::host::runtime_dir();
			#[cfg(not(desktop))]
			let runtime = std::path::PathBuf::new();
			let dir = session
				.pane(id)
				.and_then(crate::session::Pane::notebook)
				.and_then(|b| b.path.parent())
				.unwrap_or_else(|| std::path::Path::new(""));
			let mut cx = output::Context {
				block: id,
				dir,
				scroll: output::Scroll::Off,
				interactive_html: false,
				images: &notebooks.images,
				runtime: &runtime,
			};
			area.sync(ui, &p.outputs, &mut cx);
		}
	}
	view.phone.inspector = Some(ins);
}

/// Whether block `view`'s inspector sheet waits on the kernel: for the
/// variables listing it asked, or for the value it pushed (world commands
/// wait for both, [`super::settled`]).
pub fn waiting(view: &NotebookView) -> bool {
	let listing = view.phone.inspector.as_ref().is_some_and(|ins| {
		ins.pending.is_some_and(|r| {
			view.kernel.started()
				&& view
					.kernel
					.variables
					.as_ref()
					.is_none_or(|(got, _)| *got < r)
		})
	});
	listing || view.kernel.peek.as_ref().is_some_and(|p| !p.done)
}

fn outline(doc: &mut Document, parent: NodeId, view: &NotebookView) -> NodeId {
	let entries = view.model.as_ref().map_or_default(contents::model_entries);
	if entries.is_empty() {
		return empty(
			doc,
			parent,
			&tr!("blocks.notebook.no_headings"),
			&tr!("blocks.notebook.markdown_headings_list_here"),
		);
	}
	ui!(retain doc, parent =>
		<div class="ps-group" role="group" aria-label={tr!("blocks.notebook.outline")}>
			for entry in entries.iter().filter(|e| !e.hidden), key = (entry.cell, entry.heading.level, entry.number.clone()) {
				<button class="ps-row nb-ol" type="button" class:on={entry.current}
					data-depth={entry.depth.min(5).to_string()} on:click={InspectorAction::Go(entry.cell)}>
					<span class="ps-lbl">{entry.heading.text.as_str()}</span>
				</button>
			}
		</div>
	)
}

fn listing(doc: &mut Document, parent: NodeId, view: &NotebookView) -> NodeId {
	if !view.kernel.started() {
		return empty(
			doc,
			parent,
			&tr!("blocks.notebook.no_kernel_yet"),
			&tr!("blocks.notebook.run_a_cell_to_see_its_variables"),
		);
	}
	let Some((_, vars)) = view.kernel.variables.as_ref() else {
		return empty(doc, parent, &tr!("blocks.notebook.listing_the_variables"), "");
	};
	if vars.is_empty() {
		return empty(
			doc,
			parent,
			&tr!("blocks.notebook.no_variables"),
			&tr!("blocks.notebook.run_a_cell_that_defines_some"),
		);
	}
	ui!(retain doc, parent =>
		<div class="ps-group" role="group" aria-label={tr!("blocks.notebook.variables")}>
			for var in vars, key = var.name.clone() {
				<button class="ps-row nb-var" type="button" title={var.summary.as_str()} data-key={var.name.as_str()}
					on:click={InspectorAction::Peek(var.name.clone())}>
					<span class="ps-lbl">{var.name.as_str()}</span>
					<span class="ps-val">
						{var.kind.as_str()}
						if let Some(size) = &var.size {
							{format!(" · {size}")}
						}
					</span>
					<span class="ps-chev" aria-hidden="true"><i:chev-r/></span>
				</button>
			}
		</div>
	)
}

fn value_status(doc: &mut Document, page: NodeId, status: &str) {
	ui!(retain doc, page =>
		<p class="nb-val-s" role="status" hidden={status.is_empty().then_some("")}>{status}</p>
	);
}

/// Pushes variable `name`'s value over the Variables pane, asking the
/// kernel for it.
fn push_value(app: &mut Tern, id: u64, name: &str) {
	kernel::peek(app, id, name);
	phone_sheet::push(app, name, move |app, page| {
		let doc = &mut app.ui;
		doc.add_class(page, "nb-val");
		value_status(doc, page, "");
		let area = OutputArea::mount(doc, page, id, u32::MAX);
		if let Some(ins) = app
			.stage
			.registered_mut::<crate::view::notebook::NotebookView>(id)
			.and_then(|v| v.phone.inspector.as_mut())
		{
			ins.value = Some(area);
		}
	});
	phone_sheet::on_leave(app, move |app| {
		if let Some(view) = app
			.stage
			.registered_mut::<crate::view::notebook::NotebookView>(id)
		{
			view.kernel.peek = None;
			if let Some(ins) = &mut view.phone.inspector {
				ins.value = None;
			}
		}
	});
	app.render();
}

/// The field survives updates to the same cell, never a selection change.
fn cell_details(doc: &mut Document, parent: NodeId, view: &NotebookView) -> NodeId {
	let Some(cell) = view.model.as_ref().and_then(|m| m.get(m.selection.active)) else {
		return empty(doc, parent, &tr!("blocks.notebook.no_cell_selected"), "");
	};
	let key = cell.key;
	let kind = match cell.kind {
		CellKind::Code => tr!("blocks.notebook.code"),
		CellKind::Markdown => tr!("blocks.notebook.markdown"),
		CellKind::Raw => tr!("blocks.notebook.raw"),
	};
	ui!(retain doc, parent =>
		<div>
			<div class="ps-group" role="group" aria-label={tr!("blocks.notebook.cell")}>
				<button type="button" class="ps-row">
					<span class="ps-lbl">{tr!("blocks.notebook.type")}</span>
					<span class="ps-val">{kind}</span>
				</button>
				<button type="button" class="ps-row nb-id">
					<span class="ps-lbl">{tr!("blocks.notebook.id_2")}</span>
					<span class="ps-val">{cell.id.as_str()}</span>
				</button>
			</div>
			<h3 class="ps-section">{tr!("blocks.notebook.tags_2")}</h3>
			<div class="ps-group" role="group" aria-label={tr!("blocks.notebook.tags_2")}>
				for (i, tag) in cell.tags().into_iter().enumerate(), key = (i, tag.clone()) {
					<button class="ps-row nb-tag-row" type="button"
						on:click={InspectorAction::RemoveTag(key, tag.clone())}>
						<span class="ps-lbl">{tag.as_str()}</span>
						<span class="nb-tag-x" aria-label={tr!("blocks.notebook.remove")}><i:x/></span>
					</button>
				}
				for cell_key in std::iter::once(key), key = cell_key {
					<div class="ps-row ps-ctl">
						<i:tag/><span class="ps-lbl">{tr!("blocks.notebook.add")}</span>
						<input class="nb-tag-f" placeholder={tr!("blocks.notebook.tag_another")} autocomplete="off" spellcheck="false"
							aria-label={tr!("blocks.notebook.add_tags")} enterkeyhint="done"
							on:keydown={move |doc, ev| {
								if ev.key == Some(Key::Enter) {
									ev.prevent();
									ev.stop();
									let tags = properties::typed_tags(doc.input_value(ev.current));
									doc.set_input_value(ev.current, "");
									if !tags.is_empty() {
										doc.emit(ev.current, InspectorAction::AddTags(cell_key, tags));
									}
								}
							}}/>
					</div>
				}
			</div>
			if !cell.metadata.is_empty() {
				<h3 class="ps-section">{tr!("blocks.notebook.metadata")}</h3>
				<pre class="nb-meta-json">{serde_json::to_string_pretty(&cell.metadata).unwrap_or_default()}</pre>
			}
		</div>
	)
}

fn empty(doc: &mut Document, parent: NodeId, title: &str, line: &str) -> NodeId {
	ui!(retain doc, parent =>
		<div class="nb-insp-empty">
			<p class="nb-insp-et">{title}</p>
			<p class="nb-insp-es">{line}</p>
		</div>
	)
}
