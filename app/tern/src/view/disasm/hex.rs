//! Synchronized Hex View surface for Tern's `DisasmBlock`.
//!
//! Renders a configurable 8 / 16 / 32-bytes-per-row hex + ASCII dump in
//! `--mono` with 1 / 2 / 4 / 8-byte word grouping, little/big-endian display,
//! live `F2` inline hex nibble editing, arrow-key byte navigation, patched-byte
//! highlights, and VA / file-offset display modes.

use std::{fmt::Write as _, rc::Rc};

use stencil_disasm::{BytesChunk, DisasmOp, PatchedByte, SegmentInfo};
use stencil_hash::HashMap;
use stencil_kit::{MenuItem, ToastLevel};
use stencil_ui::{
	Document, EventKind, Key, NodeId, PointerButton, RetainedComponent, ScrollBlock, Tag, ui,
};
use tern_icons::Icon;

use super::{ActiveModal, BackendPhase, DisasmView, HexState, PendingKind};
use crate::{
	session::{
		Pane,
		disasm::{DisasmBlock, StageSurface},
	},
	view::{Tern, menus as view_menus},
};

/// Size of each fetched hex memory window in bytes.
const CHUNK_SIZE: u32 = 2048;
/// Byte step when paging up or down on wheel scroll (half-window overlap).
const CHUNK_STEP: u64 = 1024;
/// Maximum hex rows mounted in the DOM at once (keeps rendering 120fps smooth).
const MAX_RENDERED_ROWS: usize = 64;
/// Distance from top/bottom scroll edge (px) that triggers adjacent chunk
/// loading.
const EDGE_THRESHOLD_PX: f32 = 48.0;
/// Maximum bytes prefilled into the Patch Bytes modal from a selection.
const MAX_PATCH_PREFILL: usize = 16;

#[derive(Clone)]
enum HexAct {
	SurfacePicker(NodeId),
	ToggleMode,
	CycleCols,
	CycleGroup,
	ToggleEndian,
	ToggleEdit,
	OpenPatch,
	CloseSplit,
	ByteClick { ea: u64, extend: bool },
	ByteContext { ea: u64, x: f32, y: f32 },
}

#[derive(Clone)]
struct HexByteCell {
	offset:  usize,
	ea:      Option<u64>,
	text:    String,
	empty:   bool,
	zero:    bool,
	cur:     bool,
	sel:     bool,
	patched: bool,
	editing: bool,
	title:   Option<String>,
}

#[derive(Clone)]
struct HexWordData {
	key:     usize,
	mid_gap: bool,
	grouped: bool,
	cells:   Vec<HexByteCell>,
}

impl HexWordData {
	/// The middle gap is a sibling, not another cell in the endian group.
	fn parts(&self) -> impl Iterator<Item = (bool, &Self, Option<&HexByteCell>, Option<u64>)> {
		let single = (!self.grouped).then(|| &self.cells[0]);
		self
			.mid_gap
			.then_some((true, self, None, None))
			.into_iter()
			.chain(std::iter::once((false, self, single, single.and_then(|c| c.ea))))
	}
}

fn byte_click(doc: &mut Document, ev: &mut stencil_ui::Event, ea: Option<u64>) {
	if let Some(ea) = ea {
		ev.stop();
		doc.emit(ev.current, HexAct::ByteClick { ea, extend: ev.mods.shift });
	}
}

fn byte_context(doc: &mut Document, ev: &mut stencil_ui::Event, ea: Option<u64>) {
	if ev.button == PointerButton::Secondary
		&& let Some(ea) = ea
	{
		ev.stop();
		ev.prevent();
		doc.emit(ev.current, HexAct::ByteContext { ea, x: ev.x, y: ev.y });
	}
}

#[derive(Clone)]
struct HexAsciiCell {
	offset:  usize,
	ea:      Option<u64>,
	text:    String,
	empty:   bool,
	print:   bool,
	cur:     bool,
	sel:     bool,
	patched: bool,
	editing: bool,
	title:   Option<String>,
}

#[derive(Clone)]
struct HexRowData {
	ea:         u64,
	addr_label: String,
	is_cur:     bool,
	words:      Vec<HexWordData>,
	ascii:      Vec<HexAsciiCell>,
}

#[derive(Clone, Default)]
struct HexProps {
	in_split:     bool,
	readout:      String,
	file_offsets: bool,
	cols:         usize,
	group:        usize,
	big_endian:   bool,
	editing:      bool,
	addr_hdr:     &'static str,
	hex_hdr:      String,
	rows:         Rc<Vec<HexRowData>>,
	cursor_seq:   u64,
}

struct HexPaneState {
	props:           HexProps,
	body:            NodeId,
	last_cursor_seq: u64,
}

struct HexPane;

impl RetainedComponent for HexPane {
	type Action = std::convert::Infallible;
	type Props<'a> = HexProps;
	type State = HexPaneState;

	fn mount(doc: &mut Document, parent: NodeId, props: HexProps) -> (NodeId, HexPaneState) {
		let root = doc.create(Tag::Div);
		doc.append(parent, root);
		(root, HexPaneState { props, body: NodeId::default(), last_cursor_seq: 0 })
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut HexPaneState, props: HexProps) {
		state.props = props;
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut HexPaneState) {
		let p = &state.props;
		let body_ref = &mut state.body;
		let grouped = p.group > 1;
		let byte_padding = grouped.then_some(0);
		let ascii_width = (p.cols != 16).then_some(p.cols as f32 * 8.5 + 16.0);

		ui!(patch doc, root =>
			<div class="da-hex" class:is-editing={p.editing} tabindex="0" aria-label="Hex View">
				<header class="da-hex-head" role="toolbar" aria-label="Hex view controls">
					<button
						class="da-pane-title da-pane-switcher"
						aria-haspopup="menu"
						title={stencil_i18n::tr!("disasm.switch_surface_in_this_pane")}
						on:pointerdown={|doc, ev| {
							if ev.button == PointerButton::Primary {
								ev.stop();
								ev.prevent();
								doc.emit(ev.current, HexAct::SurfacePicker(ev.current));
							}
						}}
					>
						<span class="da-pane-title-lbl">{"Hex"}</span>
						<span class="da-pane-chev" aria-hidden="true">{"▾"}</span>
					</button>
					<span class="da-hex-readout">{p.readout.clone()}</span>
					<span class="da-hex-spacer"/>
					<button
						class="btn sm quiet da-pane-act da-pane-toggle da-hex-mode"
						class:on={p.file_offsets}
						aria-pressed={if p.file_offsets { "true" } else { "false" }}
						title="Toggle between virtual addresses and file offsets"
						on:click={HexAct::ToggleMode}
					>{if p.file_offsets { "Off" } else { "VA" }}</button>
					<button
						class="btn sm quiet da-pane-act"
						title="Cycle bytes per row (8B / 16B / 32B)"
						on:click={HexAct::CycleCols}
					>{format!("{}B", p.cols.max(8))}</button>
					<button
						class="btn sm quiet da-pane-act da-pane-toggle"
						class:on={grouped}
						title="Cycle byte grouping (1 / 2 / 4 / 8-byte words; keys 1/2/4/8)"
						on:click={HexAct::CycleGroup}
					>{format!("×{}", p.group.max(1))}</button>
					<button
						class="btn sm quiet da-pane-act da-pane-toggle"
						class:hidden={!grouped}
						class:on={p.big_endian}
						aria-pressed={if p.big_endian { "true" } else { "false" }}
						title="Toggle little-endian / big-endian word display"
						on:click={HexAct::ToggleEndian}
					>{if p.big_endian { "BE" } else { "LE" }}</button>
					<button
						class="btn sm quiet da-pane-act da-pane-toggle"
						class:on={p.editing}
						aria-pressed={if p.editing { "true" } else { "false" }}
						title="Toggle live inline hex editing (F2)"
						on:click={HexAct::ToggleEdit}
					>{"F2"}</button>
					<button
						class="btn sm quiet da-pane-act da-hex-patch"
						title="Patch bytes at the current address"
						on:click={HexAct::OpenPatch}
					>{"Patch"}</button>
					<button
						class="btn sm quiet da-pane-act da-pane-close"
						class:hidden={!p.in_split}
						aria-label={stencil_i18n::tr!("disasm.close_split_view")}
						title={stencil_i18n::tr!("disasm.close_split_view")}
						on:click={HexAct::CloseSplit}
					><i:x/></button>
				</header>
				<div class="da-hex-cols" aria-hidden="true">
					<span class="da-hex-col-addr">{p.addr_hdr}</span>
					<span class="da-hex-col-hex">{p.hex_hdr.clone()}</span>
					<span class="da-hex-col-ascii" style:width={ascii_width}>{"ASCII"}</span>
				</div>
				<div ref={body_ref} class="da-hex-body">
					if p.rows.is_empty() {
						<div class="da-hex-empty">{"No bytes loaded at this address"}</div>
					} else {
						for row in p.rows.iter(), key = row.ea {
							<div class="da-hex-row" class:is-cur-row={row.is_cur}>
								<span class="da-hex-addr">{row.addr_label.clone()}</span>
								<span class="da-hex-bytes">
									for (gap, word, single, ea) in row.words.iter().flat_map(HexWordData::parts), key = (word.key, gap) {
										<span class={if gap { "da-hex-gap" } else if word.grouped { "da-hex-word" } else { "da-hex-b da-hex-byte" }}
											class:is-empty={single.is_some_and(|c| c.empty)}
											class:is-zero={single.is_some_and(|c| c.zero)}
											class:is-cur={single.is_some_and(|c| c.cur)}
											class:is-sel={single.is_some_and(|c| c.sel)}
											class:is-patched={single.is_some_and(|c| c.patched)}
											class:is-editing={single.is_some_and(|c| c.editing)}
											title={single.and_then(|c| c.title.clone())}
											on:click={move |doc, ev| byte_click(doc, ev, ea)}
											on:pointerdown={move |doc, ev| byte_context(doc, ev, ea)}>
											if let Some(cell) = single {
												{cell.text.clone()}
											} else if !gap {
												for (cell, byte) in word.cells.iter().map(|c| (c, c.ea)), key = cell.offset {
													<span class="da-hex-b da-hex-byte" class:is-empty={cell.empty}
														class:is-zero={cell.zero} class:is-cur={cell.cur}
														class:is-sel={cell.sel} class:is-patched={cell.patched}
														class:is-editing={cell.editing}
														style:padding-left={byte_padding} style:padding-right={byte_padding}
														title={cell.title.clone()}
														on:click={move |doc, ev| byte_click(doc, ev, byte)}
														on:pointerdown={move |doc, ev| byte_context(doc, ev, byte)}>
														{cell.text.clone()}
													</span>
												}
											}
										</span>
									}
								</span>
								<span class="da-hex-ascii" style:width={ascii_width}>
									<span class="da-hex-pipe">{"|"}</span>
									for (cell, ea) in row.ascii.iter().map(|c| (c, c.ea)), key = cell.offset {
										<span class="da-hex-ch" class:is-empty={cell.empty}
											class:is-printable={cell.print} class:is-nonprint={!cell.empty && !cell.print}
											class:is-cur={cell.cur} class:is-sel={cell.sel}
											class:is-patched={cell.patched} class:is-editing={cell.editing}
											title={cell.title.clone()}
											on:click={move |doc, ev| byte_click(doc, ev, ea)}
											on:pointerdown={move |doc, ev| byte_context(doc, ev, ea)}>
											{cell.text.clone()}
										</span>
									}
									<span class="da-hex-pipe">{"|"}</span>
								</span>
							</div>
						}
					}
				</div>
			</div>
		);

		if p.cursor_seq != state.last_cursor_seq {
			state.last_cursor_seq = p.cursor_seq;
			let body = state.body;
			doc.after_layout(body, move |doc| {
				if let Some(row_node) = doc
					.children(body)
					.iter()
					.copied()
					.find(|&n| doc.has_class(n, "is-cur-row"))
				{
					doc.scroll_into_view_within(row_node, body, ScrollBlock::Nearest);
				}
			});
		}
	}
}

/// Mounts the synchronized hex view surface under `parent`.
pub fn mount(ui: &mut Document, parent: NodeId, id: u64, state: &mut HexState) {
	let root = ui.mount_component::<HexPane>(parent, HexProps::default());
	let body = ui
		.component_state::<HexPane>(root)
		.expect("mounted hex pane")
		.body;

	state.root = Some(root);

	ui.on_action::<HexAct>(root, move |doc, act| {
		let act = act.clone();
		crate::view::defer(doc, move |app| match act {
			HexAct::SurfacePicker(btn) => {
				let rect = app.ui.rect(btn).raw();
				open_surface_picker(app, id, rect.x, rect.y + rect.h);
			},
			HexAct::ToggleMode => {
				if let Some(view) = app
					.stage
					.registered_mut::<crate::view::disasm::DisasmView>(id)
				{
					view.hex.file_offsets = !view.hex.file_offsets;
					view.hex.rev = view.hex.rev.wrapping_add(1);
				}
				app.render();
			},
			HexAct::CycleCols => {
				if let Some(view) = app
					.stage
					.registered_mut::<crate::view::disasm::DisasmView>(id)
				{
					view.hex_cols = match effective_cols(view.hex_cols) {
						8 => 16,
						16 => 32,
						_ => 8,
					};
					view.hex.rev = view.hex.rev.wrapping_add(1);
				}
				app.render();
			},
			HexAct::CycleGroup => {
				if let Some(view) = app
					.stage
					.registered_mut::<crate::view::disasm::DisasmView>(id)
				{
					view.hex_group = match effective_group(view.hex_group, effective_cols(view.hex_cols))
					{
						1 => 2,
						2 => 4,
						4 => 8,
						_ => 1,
					};
					view.hex.rev = view.hex.rev.wrapping_add(1);
				}
				app.render();
			},
			HexAct::ToggleEndian => {
				if let Some(view) = app
					.stage
					.registered_mut::<crate::view::disasm::DisasmView>(id)
				{
					view.hex_big_endian = !view.hex_big_endian;
					view.hex.rev = view.hex.rev.wrapping_add(1);
				}
				app.render();
			},
			HexAct::ToggleEdit => toggle_hex_editing(app, id),
			HexAct::OpenPatch => {
				let (ea, hex_input) = app
					.stage
					.registered::<crate::view::disasm::DisasmView>(id)
					.map_or((0, String::new()), |v| (v.cursor_ea, prefill_patch_hex(v)));
				super::open_modal(app, id, ActiveModal::PatchBytes { ea, hex_input });
			},
			HexAct::CloseSplit => super::close_split(app, id),
			HexAct::ByteClick { ea, extend } => handle_byte_click(app, id, ea, extend),
			HexAct::ByteContext { ea, x, y } => handle_byte_context(app, id, ea, x, y),
		});
		true
	});

	// Keyboard navigation, grouping shortcuts (1/2/4/8), and F2 live hex
	// editing.
	ui.on(root, EventKind::KeyDown, move |doc, ev| {
		let Some(key_ev) = ev.as_key() else {
			return;
		};
		let mods = key_ev.mods;
		if mods.primary || mods.alt || mods.secondary {
			return;
		}
		let key = key_ev.key.lowercase();
		let editing = doc
			.component_state::<HexPane>(root)
			.is_some_and(|s| s.props.editing);
		let consumed = (!mods.shift && key == Key::F(2))
			|| (key == Key::Escape && editing)
			|| matches!(key, Key::Left | Key::Right | Key::Up | Key::Down)
			|| (editing
				&& (key == Key::Backspace || matches!(key, Key::Char(ch) if ch.is_ascii_hexdigit())))
			|| (!editing && !mods.shift && matches!(key, Key::Char('1' | '2' | '4' | '8')));
		if consumed {
			ev.stop();
			ev.prevent();
			crate::view::defer(doc, move |app| {
				on_hex_key(app, id, key, mods);
			});
		}
	});

	// Auto-fetch previous/next 2048-byte chunk when wheel scrolling reaches the
	// edges.
	ui.on(body, EventKind::Wheel, move |doc, ev| {
		let dy = ev.delta.y;
		if dy.abs() <= f32::EPSILON {
			return;
		}
		crate::view::defer(doc, move |app| on_body_wheel(app, id, dy));
	});
}

/// Synchronizes the hex view header, byte rows, ASCII gutter, and selection
/// state.
pub fn sync(ui: &mut Document, view: &mut DisasmView, block: &DisasmBlock) {
	let Some(root) = view.hex.root else {
		return;
	};

	// In static mode, keep the byte window centered around cursor_ea if it moved
	// outside.
	if view.phase != BackendPhase::Ready && view.cursor_ea != 0 {
		let end_ea = view
			.hex
			.chunk
			.ea
			.saturating_add(view.hex.chunk.bytes.len() as u64);
		let outside = view.hex.chunk.bytes.is_empty()
			|| view.cursor_ea < view.hex.chunk.ea
			|| view.cursor_ea >= end_ea;
		if outside && let Some(chunk) = slice_static_chunk(view, view.cursor_ea & !0xff, CHUNK_SIZE) {
			view.hex.base_ea = chunk.ea;
			view.hex.chunk = chunk;
			view.hex.rev = view.hex.rev.wrapping_add(1);
		}
	}

	let cols = effective_cols(view.hex_cols);
	let group = effective_group(view.hex_group, cols);
	let big_endian = view.hex_big_endian;
	let editing = view.hex_editing;

	if view.hex.last_chunk_ea != view.hex.chunk.ea {
		view.hex.last_chunk_ea = view.hex.chunk.ea;
		view.hex.last_requested_ea = None;
	}
	if view.cursor_ea != view.hex.last_cursor_ea {
		view.hex.last_cursor_ea = view.cursor_ea;
		view.hex.cursor_seq = view.hex.cursor_seq.wrapping_add(1);
	}

	let in_split = block.split_open
		&& (block.primary_surface == StageSurface::Hex || block.split_surface == StageSurface::Hex);
	let rows = Rc::new(build_hex_rows(view, cols, group, big_endian));

	ui.patch_component::<HexPane>(root, HexProps {
		in_split,
		readout: format_readout(view),
		file_offsets: view.hex.file_offsets,
		cols,
		group,
		big_endian,
		editing,
		addr_hdr: if view.hex.file_offsets {
			"File Offset"
		} else {
			"Address"
		},
		hex_hdr: format_hex_col_header(cols, group, big_endian),
		rows,
		cursor_seq: view.hex.cursor_seq,
	});
}

// ---------------------------------------------------------------------------
// Keyboard navigation & F2 inline hex nibble editing
// ---------------------------------------------------------------------------

fn open_surface_picker(app: &mut Tern, id: u64, x: f32, y: f32) {
	let in_split_slot = app
		.session
		.pane(id)
		.and_then(Pane::disasm)
		.is_some_and(|b| b.split_open && b.split_surface == StageSurface::Hex);
	let items: Vec<MenuItem> = StageSurface::ALL
		.into_iter()
		.map(|surface| {
			let is_cur = surface == StageSurface::Hex;
			let mut item = MenuItem::new(surface.label()).checked(is_cur);
			item = item.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| {
					if in_split_slot {
						super::set_split_surface(app, id, surface);
					} else {
						super::set_primary_surface(app, id, surface);
					}
				});
			});
			item
		})
		.collect();
	view_menus::open_at(app, x, y, items);
}

fn toggle_hex_editing(app: &mut Tern, id: u64) {
	let (now_editing, focus_node) = if let Some(view) = app
		.stage
		.registered_mut::<crate::view::disasm::DisasmView>(id)
	{
		view.hex_editing = !view.hex_editing;
		view.hex_edit_nibble = None;
		view.hex.rev = view.hex.rev.wrapping_add(1);
		(view.hex_editing, view.hex.root.unwrap_or(view.root))
	} else {
		return;
	};
	app.ui.focus(focus_node);
	if now_editing {
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Info,
			"Hex Edit Mode (F2)",
			"Type hex digits (0-9, A-F) to patch · Esc to exit",
		);
	}
	app.render();
}

fn on_hex_key(app: &mut Tern, id: u64, key: Key, mods: stencil_ui::Modifiers) -> bool {
	if app
		.stage
		.registered::<crate::view::disasm::DisasmView>(id)
		.is_some_and(|v| !matches!(v.modal, ActiveModal::None))
	{
		return false;
	}
	if mods.primary || mods.alt || mods.secondary {
		return false;
	}

	let Some((editing, cols, cursor_ea, min_ea, max_ea)) = app
		.stage
		.registered::<crate::view::disasm::DisasmView>(id)
		.map(|v| {
			(
				v.hex_editing,
				effective_cols(v.hex_cols) as u64,
				v.cursor_ea,
				v.meta.min_ea,
				v.meta.max_ea,
			)
		})
	else {
		return false;
	};

	// F2 toggles live hex editing mode.
	if !mods.shift && key == Key::F(2) {
		toggle_hex_editing(app, id);
		return true;
	}

	// Escape cancels active hex edit mode (otherwise bubbles to nav_back).
	if key == Key::Escape {
		if editing {
			if let Some(view) = app
				.stage
				.registered_mut::<crate::view::disasm::DisasmView>(id)
			{
				view.hex_editing = false;
				view.hex_edit_nibble = None;
				view.hex.rev = view.hex.rev.wrapping_add(1);
			}
			app.render();
			return true;
		}
		return false;
	}

	// Arrow navigation across bytes and rows.
	let step: Option<i64> = match key {
		Key::Left => Some(-1),
		Key::Right => Some(1),
		Key::Up => Some(-(cols as i64)),
		Key::Down => Some(cols as i64),
		_ => None,
	};
	if let Some(delta) = step {
		let next_ea = step_ea(cursor_ea, delta, min_ea, max_ea);
		if let Some(view) = app
			.stage
			.registered_mut::<crate::view::disasm::DisasmView>(id)
		{
			view.hex_edit_nibble = None;
			if mods.shift {
				let anchor = view
					.hex
					.selection
					.map_or(cursor_ea, |(s, e)| if cursor_ea == s { e } else { s });
				view.hex.selection = Some((anchor.min(next_ea), anchor.max(next_ea)));
			} else {
				view.hex.selection = Some((next_ea, next_ea));
			}
			view.hex.rev = view.hex.rev.wrapping_add(1);
		}
		super::sync_ea(app, id, next_ea);
		return true;
	}

	// Live nibble editing when hex_editing is active.
	if editing {
		if key == Key::Backspace {
			let cleared = app
				.stage
				.registered_mut::<crate::view::disasm::DisasmView>(id)
				.is_some_and(|v| v.hex_edit_nibble.take().is_some());
			if cleared {
				if let Some(view) = app
					.stage
					.registered_mut::<crate::view::disasm::DisasmView>(id)
				{
					view.hex.rev = view.hex.rev.wrapping_add(1);
				}
				app.render();
			}
			return true;
		}
		if let Key::Char(ch) = key
			&& let Some(nibble) = ch.to_digit(16).map(|d| d as u8)
		{
			handle_hex_nibble(app, id, nibble);
			return true;
		}
		return false;
	}

	// Grouping hotkeys 1 / 2 / 4 / 8 when not editing.
	if !mods.shift {
		let new_group = match key {
			Key::Char('1') => Some(1u8),
			Key::Char('2') => Some(2u8),
			Key::Char('4') => Some(4u8),
			Key::Char('8') => Some(8u8),
			_ => None,
		};
		if let Some(g) = new_group {
			if let Some(view) = app
				.stage
				.registered_mut::<crate::view::disasm::DisasmView>(id)
			{
				view.hex_group = g;
				view.hex.rev = view.hex.rev.wrapping_add(1);
			}
			app.render();
			return true;
		}
	}

	false
}

fn handle_hex_nibble(app: &mut Tern, id: u64, nibble: u8) {
	let commit = {
		let Some(view) = app
			.stage
			.registered_mut::<crate::view::disasm::DisasmView>(id)
		else {
			return;
		};
		if view.cursor_ea == 0 {
			return;
		}
		if let Some(hi) = view.hex_edit_nibble.take() {
			let byte = (hi << 4) | (nibble & 0x0f);
			let ea = view.cursor_ea;
			// Optimistically update the displayed chunk for instant visual
			// feedback.
			if let Some(off) = ea.checked_sub(view.hex.chunk.ea)
				&& let Ok(idx) = usize::try_from(off)
				&& let Some(slot) = view.hex.chunk.bytes.get_mut(idx)
			{
				*slot = byte;
			}
			let next_ea = step_ea(ea, 1, view.meta.min_ea, view.meta.max_ea);
			view.hex.selection = Some((next_ea, next_ea));
			view.hex.rev = view.hex.rev.wrapping_add(1);
			Some((ea, byte, next_ea))
		} else {
			view.hex_edit_nibble = Some(nibble & 0x0f);
			view.hex.rev = view.hex.rev.wrapping_add(1);
			None
		}
	};

	if let Some((ea, byte, next_ea)) = commit {
		super::submit_op(
			app,
			id,
			DisasmOp::PatchBytes { ea, bytes: vec![byte] },
			PendingKind::Mutation,
		);
		super::sync_ea(app, id, next_ea);
	} else {
		app.render();
	}
}

fn step_ea(cur: u64, delta: i64, min_ea: u64, max_ea: u64) -> u64 {
	let mut next = if delta >= 0 {
		cur.saturating_add(delta as u64)
	} else {
		cur.saturating_sub(delta.unsigned_abs())
	};
	if min_ea != 0 && next < min_ea {
		next = min_ea;
	}
	if max_ea > 0 && next >= max_ea {
		next = max_ea.saturating_sub(1);
	}
	next
}

// ---------------------------------------------------------------------------
// Wheel paging & static-mode slicing
// ---------------------------------------------------------------------------

fn on_body_wheel(app: &mut Tern, id: u64, delta_y: f32) {
	let Some((body, chunk_ea, chunk_len, min_ea, max_ea, is_ready)) = app
		.stage
		.registered::<crate::view::disasm::DisasmView>(id)
		.and_then(|v| {
			Some((
				app.ui.component_state::<HexPane>(v.hex.root?)?.body,
				v.hex.chunk.ea,
				v.hex.chunk.bytes.len() as u64,
				v.meta.min_ea,
				v.meta.max_ea,
				v.phase == BackendPhase::Ready,
			))
		})
	else {
		return;
	};

	let scroll_y = app.ui.node(body).scroll.y;
	let client_h = app.ui.client_size(body).h;
	let scroll_h = app.ui.scroll_size(body).h;
	let max_scroll = (scroll_h - client_h).max(0.0);

	let target_ea = if delta_y < 0.0 && scroll_y <= EDGE_THRESHOLD_PX {
		let floor_ea = min_ea & !0xf;
		let prev = chunk_ea.saturating_sub(CHUNK_STEP).max(floor_ea) & !0xf;
		(prev < chunk_ea).then_some(prev)
	} else if delta_y > 0.0 && scroll_y >= max_scroll - EDGE_THRESHOLD_PX {
		let next = chunk_ea.saturating_add(CHUNK_STEP) & !0xf;
		let within_bounds = max_ea == 0 || next < max_ea;
		(chunk_len > 0 && next > chunk_ea && within_bounds).then_some(next)
	} else {
		None
	};

	let Some(next_ea) = target_ea else {
		return;
	};

	if is_ready {
		let already_requested = app
			.stage
			.registered::<crate::view::disasm::DisasmView>(id)
			.is_some_and(|v| v.hex.last_requested_ea == Some(next_ea));
		if already_requested {
			return;
		}
		if let Some(view) = app
			.stage
			.registered_mut::<crate::view::disasm::DisasmView>(id)
		{
			view.hex.last_requested_ea = Some(next_ea);
		}
		super::submit_op(
			app,
			id,
			DisasmOp::ReadBytes { ea: next_ea, size: CHUNK_SIZE },
			PendingKind::HexBytes { ea: next_ea },
		);
	} else if let Some(view) = app
		.stage
		.registered_mut::<crate::view::disasm::DisasmView>(id)
		&& let Some(chunk) = slice_static_chunk(view, next_ea, CHUNK_SIZE)
		&& chunk.ea != view.hex.chunk.ea
	{
		let stepped_down = chunk.ea > view.hex.chunk.ea;
		view.hex.base_ea = chunk.ea;
		view.hex.chunk = chunk;
		view.hex.rev = view.hex.rev.wrapping_add(1);
		// Keep visual continuity across the half-window slide.
		let half_h = (scroll_h * 0.5).max(0.0);
		let new_scroll = if stepped_down {
			(scroll_y - half_h).max(0.0)
		} else {
			scroll_y + half_h
		};
		app.ui.set_scroll(body, 0.0, new_scroll);
		app.render();
	}
}

/// Slices a virtual-address window directly from `view.raw_bytes` in static
/// mode.
fn slice_static_chunk(view: &DisasmView, req_ea: u64, size: u32) -> Option<BytesChunk> {
	let raw = view.raw_bytes.as_deref()?;
	if raw.is_empty() {
		return None;
	}
	let aligned_ea = req_ea & !0xf;
	let file_off = ea_to_file_offset(aligned_ea, &view.sidebar.segments, view.meta.base_ea)
		.unwrap_or_else(|| aligned_ea.saturating_sub(view.meta.base_ea));
	let start = usize::try_from(file_off).ok()?;
	if start >= raw.len() {
		return None;
	}
	let end = start.saturating_add(size as usize).min(raw.len());
	Some(BytesChunk {
		ea:          aligned_ea,
		bytes:       raw[start..end].to_vec(),
		file_offset: Some(file_off),
	})
}

// ---------------------------------------------------------------------------
// Hex + ASCII row rendering
// ---------------------------------------------------------------------------

fn build_hex_rows(
	view: &DisasmView,
	cols: usize,
	group: usize,
	big_endian: bool,
) -> Vec<HexRowData> {
	let chunk = &view.hex.chunk;
	if chunk.bytes.is_empty() {
		return Vec::new();
	}

	let patches: HashMap<u64, &PatchedByte> =
		view.drawer.patches.iter().map(|p| (p.ea, p)).collect();

	let row_stride = cols as u64;
	let chunk_start = chunk.ea;
	let chunk_end = chunk_start.saturating_add(chunk.bytes.len() as u64);
	let avail_first = (chunk_start / row_stride) * row_stride;
	let avail_last = (chunk_end.saturating_sub(1) / row_stride) * row_stride;

	let cursor_ea = view.cursor_ea;
	let sel = view.hex.selection;
	let bitness = view.meta.bitness;
	let file_offsets = view.hex.file_offsets;
	let editing = view.hex_editing;
	let edit_nibble = view.hex_edit_nibble;

	let total_rows = ((avail_last - avail_first) / row_stride) as usize + 1;
	let (first_row_ea, last_row_ea) = if total_rows <= MAX_RENDERED_ROWS {
		(avail_first, avail_last)
	} else if cursor_ea >= chunk_start && cursor_ea < chunk_end {
		let cur_row = (cursor_ea / row_stride) * row_stride;
		let half = (MAX_RENDERED_ROWS / 2) as u64;
		let max_start = avail_last.saturating_sub((MAX_RENDERED_ROWS as u64 - 1) * row_stride);
		let start = cur_row
			.saturating_sub(half * row_stride)
			.max(avail_first)
			.min(max_start);
		let end = start
			.saturating_add((MAX_RENDERED_ROWS as u64 - 1) * row_stride)
			.min(avail_last);
		(start, end)
	} else {
		let end = avail_first
			.saturating_add((MAX_RENDERED_ROWS as u64 - 1) * row_stride)
			.min(avail_last);
		(avail_first, end)
	};

	let mid_col = cols / 2;
	let mut out = Vec::with_capacity(MAX_RENDERED_ROWS);
	let mut row_ea = first_row_ea;

	loop {
		let row_end = row_ea.saturating_add(row_stride);
		let is_cur = cursor_ea >= row_ea && cursor_ea < row_end;
		let addr_label = format_row_label(view, row_ea, file_offsets, bitness);

		let mut words = Vec::with_capacity(cols / group + 1);
		for g_start in (0..cols).step_by(group) {
			let mid_gap = g_start == mid_col && cols >= 8;
			let mut cells = Vec::with_capacity(group);
			for step in 0..group {
				let offset = if group > 1 && !big_endian {
					g_start + (group - 1 - step)
				} else {
					g_start + step
				};
				let byte_ea = row_ea.saturating_add(offset as u64);
				let byte = if byte_ea >= chunk_start && byte_ea < chunk_end {
					chunk.bytes.get((byte_ea - chunk_start) as usize).copied()
				} else {
					None
				};
				if let Some(b) = byte {
					let patch = patches.get(&byte_ea).copied();
					let is_byte_cur = byte_ea == cursor_ea;
					let is_sel = sel.is_some_and(|(s, e)| byte_ea >= s && byte_ea <= e);
					let is_editing_cur = is_byte_cur && editing;
					let hex_text = if is_editing_cur && let Some(hi) = edit_nibble {
						format!("{hi:x}_")
					} else {
						format!("{b:02x}")
					};
					let title = patch.map(|p| {
						format!(
							"Patched @ {}: 0x{:02x} → 0x{:02x}",
							view.fmt_ea(byte_ea),
							p.original,
							p.patched
						)
					});
					cells.push(HexByteCell {
						offset,
						ea: Some(byte_ea),
						text: hex_text,
						empty: false,
						zero: b == 0,
						cur: is_byte_cur,
						sel: is_sel,
						patched: patch.is_some(),
						editing: is_editing_cur,
						title,
					});
				} else {
					cells.push(HexByteCell {
						offset,
						ea: None,
						text: String::from("  "),
						empty: true,
						zero: false,
						cur: false,
						sel: false,
						patched: false,
						editing: false,
						title: None,
					});
				}
			}
			words.push(HexWordData { key: g_start, mid_gap, grouped: group > 1, cells });
		}

		let mut ascii = Vec::with_capacity(cols);
		for col in 0..cols {
			let byte_ea = row_ea.saturating_add(col as u64);
			let byte = if byte_ea >= chunk_start && byte_ea < chunk_end {
				chunk.bytes.get((byte_ea - chunk_start) as usize).copied()
			} else {
				None
			};
			if let Some(b) = byte {
				let patch = patches.get(&byte_ea).copied();
				let print = (0x20..=0x7e).contains(&b);
				let is_byte_cur = byte_ea == cursor_ea;
				let is_sel = sel.is_some_and(|(s, e)| byte_ea >= s && byte_ea <= e);
				let title = patch.map(|p| {
					format!(
						"Patched @ {}: 0x{:02x} → 0x{:02x}",
						view.fmt_ea(byte_ea),
						p.original,
						p.patched
					)
				});
				ascii.push(HexAsciiCell {
					offset: col,
					ea: Some(byte_ea),
					text: if print {
						String::from(b as char)
					} else {
						String::from(".")
					},
					empty: false,
					print,
					cur: is_byte_cur,
					sel: is_sel,
					patched: patch.is_some(),
					editing: is_byte_cur && editing,
					title,
				});
			} else {
				ascii.push(HexAsciiCell {
					offset:  col,
					ea:      None,
					text:    String::from(" "),
					empty:   true,
					print:   false,
					cur:     false,
					sel:     false,
					patched: false,
					editing: false,
					title:   None,
				});
			}
		}

		out.push(HexRowData { ea: row_ea, addr_label, is_cur, words, ascii });

		if row_ea >= last_row_ea {
			break;
		}
		match row_ea.checked_add(row_stride) {
			Some(next) => row_ea = next,
			None => break,
		}
	}

	out
}

fn handle_byte_click(app: &mut Tern, id: u64, byte_ea: u64, extend: bool) {
	let anchor = app
		.stage
		.registered::<crate::view::disasm::DisasmView>(id)
		.map_or(0, |v| v.cursor_ea);
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::disasm::DisasmView>(id)
	{
		view.hex_edit_nibble = None;
		if extend && anchor != 0 {
			view.hex.selection = Some((anchor.min(byte_ea), anchor.max(byte_ea)));
		} else {
			view.hex.selection = Some((byte_ea, byte_ea));
		}
		view.hex.rev = view.hex.rev.wrapping_add(1);
		let focus_node = view.hex.root.unwrap_or(view.root);
		app.ui.focus(focus_node);
	}
	if extend {
		app.render();
	} else {
		super::sync_ea(app, id, byte_ea);
	}
}

fn handle_byte_context(app: &mut Tern, id: u64, byte_ea: u64, x: f32, y: f32) {
	let mut moved_cursor = false;
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::disasm::DisasmView>(id)
	{
		view.hex_edit_nibble = None;
		let in_sel = view
			.hex
			.selection
			.is_some_and(|(s, e)| byte_ea >= s && byte_ea <= e);
		if !in_sel {
			view.hex.selection = Some((byte_ea, byte_ea));
			view.hex.rev = view.hex.rev.wrapping_add(1);
			moved_cursor = true;
		}
		let focus_node = view.hex.root.unwrap_or(view.root);
		app.ui.focus(focus_node);
	}
	if moved_cursor {
		super::sync_ea(app, id, byte_ea);
	}
	let (hex_sel, ascii_sel) = app
		.stage
		.registered::<crate::view::disasm::DisasmView>(id)
		.map_or_else(|| (String::new(), String::new()), |v| selection_strings(v, byte_ea));
	super::menus::hex_byte(app, id, x, y, byte_ea, &hex_sel, &ascii_sel);
}

// ---------------------------------------------------------------------------
// Formatting, offset mapping & patch prefill helpers
// ---------------------------------------------------------------------------

const fn effective_cols(raw: u8) -> usize {
	match raw {
		8 => 8,
		32 => 32,
		_ => 16,
	}
}

const fn effective_group(raw: u8, cols: usize) -> usize {
	let g = match raw {
		2 => 2,
		4 => 4,
		8 => 8,
		_ => 1,
	};
	if g > cols { cols } else { g }
}

fn format_hex_col_header(cols: usize, group: usize, big_endian: bool) -> String {
	let mid = cols / 2;
	let mut out = String::new();
	for g_start in (0..cols).step_by(group) {
		if g_start > 0 {
			out.push(' ');
		}
		if g_start == mid && cols >= 8 {
			out.push(' ');
		}
		for step in 0..group {
			let off = if group > 1 && !big_endian {
				g_start + (group - 1 - step)
			} else {
				g_start + step
			};
			let _ = write!(out, "{off:02x}");
		}
	}
	out
}

fn selection_strings(view: &DisasmView, fallback_ea: u64) -> (String, String) {
	let (start, count) = match view.hex.selection {
		Some((s, e)) if e >= s => {
			let len = e.saturating_sub(s).saturating_add(1).min(256) as usize;
			(s, len)
		},
		_ => (fallback_ea, 1),
	};
	let mut hex_out = String::new();
	let mut asc_out = String::new();
	for i in 0..count {
		let Some(b) = byte_at(&view.hex.chunk, start.saturating_add(i as u64)) else {
			break;
		};
		if !hex_out.is_empty() {
			hex_out.push(' ');
		}
		let _ = write!(hex_out, "{b:02x}");
		if (0x20..=0x7e).contains(&b) {
			asc_out.push(b as char);
		} else {
			asc_out.push('.');
		}
	}
	(hex_out, asc_out)
}

fn format_row_label(view: &DisasmView, row_ea: u64, file_offsets: bool, bitness: u32) -> String {
	if file_offsets {
		let off = row_file_offset(view, row_ea);
		match off {
			Some(fo) if fo <= u64::from(u32::MAX) => format!("{fo:08x}"),
			Some(fo) => format!("{fo:012x}"),
			None => String::from("--------"),
		}
	} else if bitness > 0 && bitness <= 32 {
		format!("{row_ea:08x}")
	} else {
		format!("{row_ea:016x}")
	}
}

fn format_readout(view: &DisasmView) -> String {
	let ea = view.cursor_ea;
	let mut out = if view.hex.file_offsets {
		match row_file_offset(view, ea) {
			Some(fo) => format!("off 0x{fo:x}  ({})", view.fmt_ea(ea)),
			None => format!("unmapped  ({})", view.fmt_ea(ea)),
		}
	} else {
		view.fmt_ea(ea)
	};

	if view.hex_editing {
		if let Some(hi) = view.hex_edit_nibble {
			let _ = write!(out, "  ·  EDIT [{hi:x}_]");
		} else {
			out.push_str("  ·  EDIT");
		}
	} else if let Some((s, e)) = view.hex.selection
		&& e > s
	{
		let len = e.saturating_sub(s).saturating_add(1);
		let _ = write!(out, "  ·  {}..{} ({len} B)", view.fmt_ea(s), view.fmt_ea(e));
	} else if let Some(b) = byte_at(&view.hex.chunk, ea) {
		let _ = write!(out, "  ·  0x{b:02x} ({b})");
	}

	out
}

fn prefill_patch_hex(view: &DisasmView) -> String {
	let (start, count) = match view.hex.selection {
		Some((s, e)) if e >= s => {
			let len = e
				.saturating_sub(s)
				.saturating_add(1)
				.min(MAX_PATCH_PREFILL as u64) as usize;
			(s, len)
		},
		_ => (view.cursor_ea, 1),
	};
	let mut out = String::new();
	for i in 0..count {
		let Some(b) = byte_at(&view.hex.chunk, start.saturating_add(i as u64)) else {
			break;
		};
		if !out.is_empty() {
			out.push(' ');
		}
		let _ = write!(out, "{b:02x}");
	}
	out
}

fn byte_at(chunk: &BytesChunk, ea: u64) -> Option<u8> {
	let off = ea.checked_sub(chunk.ea)?;
	let idx = usize::try_from(off).ok()?;
	chunk.bytes.get(idx).copied()
}

fn row_file_offset(view: &DisasmView, ea: u64) -> Option<u64> {
	if let Some(chunk_fo) = view.hex.chunk.file_offset
		&& ea >= view.hex.chunk.ea
		&& ea
			< view
				.hex
				.chunk
				.ea
				.saturating_add(view.hex.chunk.bytes.len() as u64)
	{
		return chunk_fo.checked_add(ea - view.hex.chunk.ea);
	}
	ea_to_file_offset(ea, &view.sidebar.segments, view.meta.base_ea)
}

fn ea_to_file_offset(ea: u64, segments: &[SegmentInfo], base_ea: u64) -> Option<u64> {
	for seg in segments {
		if ea >= seg.start_ea && ea < seg.end_ea {
			return seg
				.file_offset
				.and_then(|fo| fo.checked_add(ea - seg.start_ea));
		}
	}
	ea.checked_sub(base_ea)
}
