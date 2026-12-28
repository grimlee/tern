//! IDA Pro + Tern keyboard map for `DisasmBlock`.
//!
//! Delegates first to any open floating modal (`modals::handle_key`), respects
//! focused `<input>` / `<textarea>` elements, and binds full IDA Pro reverse-
//! engineering muscle memory across navigation, operand formatting, data
//! conversion, comments, decompiler, search, subviews, and workspace layout.

use stencil_disasm::{DisasmOp, ExportKind, FindNextKind, OperandRepr, SearchKind};
use stencil_ui::{Key, KeyPress};

use super::{ActiveModal, DisasmChord, PendingKind, graph, linear, modals};
use crate::{
	session::{
		Pane,
		disasm::{SideTab, StageSurface},
	},
	view::Tern,
};

// These Shift gestures are claimed at the pane root, before the global keymap.
const SHIFT_XREFS_TREE: Key = Key::Char('x');
const SHIFT_POSTERIOR_COMMENT: Key = Key::Char('i');
const SHIFT_EXPORT_FILE: Key = Key::Char('e');

pub(super) const SHIFT_GESTURES: [(Key, DisasmChord); 3] = [
	(SHIFT_XREFS_TREE, DisasmChord::XrefsTree),
	(SHIFT_POSTERIOR_COMMENT, DisasmChord::PosteriorComment),
	(SHIFT_EXPORT_FILE, DisasmChord::ExportFile),
];

/// Handles a key press inside disassembler block `id`.
///
/// Returns `true` when the key press was handled. [`claims`] decides the
/// same synchronously: keep the two tables in step.
pub fn handle_key(app: &mut Tern, id: u64, press: &KeyPress) -> bool {
	// 1. Active floating modal takes priority.
	if modals::handle_key(app, id, press) {
		return true;
	}
	if app
		.stage
		.registered::<crate::view::disasm::DisasmView>(id)
		.is_some_and(|v| !matches!(v.modal, ActiveModal::None))
	{
		return false;
	}

	let mods = press.mods;
	let key = press.latin_key().lowercase();
	let us = press.physical.us();
	let in_field = input_focused(app);

	// 2. Command/Primary shortcuts that work even from non-modal inputs.
	if mods.primary && !mods.alt && !mods.secondary {
		match key {
			Key::Char('s') if !mods.shift => {
				super::save_db(app, id);
				return true;
			},
			Key::Char('j') if !mods.shift => {
				super::toggle_drawer(app, id, None);
				return true;
			},
			Key::Char('f') if !mods.shift => {
				super::open_search_modal(app, id, SearchKind::Text);
				return true;
			},
			Key::Char('[') if !mods.shift => {
				return super::nav_back(app, id);
			},
			Key::Char(']') if !mods.shift => {
				return super::nav_forward(app, id);
			},
			Key::Char('z') if !in_field => {
				if mods.shift {
					super::redo(app, id);
				} else {
					super::undo(app, id);
				}
				return true;
			},
			_ => {},
		}
	}

	// Never hijack single-letter or navigation keys while typing in an
	// input/textarea.
	if in_field {
		return false;
	}

	let ea = current_ea(app, id);
	let func_ea = current_func_ea(app, id);
	let op_index = hovered_op_index(app, id);
	let backward = search_backward(app, id);

	// 3. Shift+Alt shortcuts (register def/use navigation).
	if mods.alt && mods.shift && !mods.primary && !mods.secondary {
		match key {
			Key::Up => {
				let reg = highlighted_reg(app, id).unwrap_or_default();
				super::find_reg_access(app, id, reg, true, true);
				return true;
			},
			Key::Down => {
				let reg = highlighted_reg(app, id).unwrap_or_default();
				super::find_reg_access(app, id, reg, false, false);
				return true;
			},
			_ => {},
		}
	}

	// 4. Alt/Option shortcuts (handle macOS Option-composed characters via
	//    physical US key).
	if mods.alt && !mods.primary && !mods.secondary && !mods.shift {
		match key {
			Key::Left => return super::nav_back(app, id),
			Key::Right => return super::nav_forward(app, id),
			Key::Up => {
				super::search_highlight(app, id, true);
				return true;
			},
			Key::Down => {
				super::search_highlight(app, id, false);
				return true;
			},
			Key::F(1) => {
				super::open_modal(app, id, ActiveModal::ManualOperand {
					ea,
					op_index,
					text: String::new(),
				});
				return true;
			},
			Key::F(7) => {
				super::open_modal(app, id, ActiveModal::RunScript { path: String::new() });
				return true;
			},
			_ => {},
		}
		if key == Key::Char('t') || us == Some('t') {
			super::open_search_modal(app, id, SearchKind::Text);
			return true;
		}
		if key == Key::Char('b') || us == Some('b') {
			super::open_search_modal(app, id, SearchKind::Bytes);
			return true;
		}
		if key == Key::Char('i') || us == Some('i') {
			super::open_search_modal(app, id, SearchKind::Immediate);
			return true;
		}
		if key == Key::Char('c') || us == Some('c') {
			super::find_next(app, id, FindNextKind::Code, backward);
			return true;
		}
		if key == Key::Char('d') || us == Some('d') {
			super::find_next(app, id, FindNextKind::Data, backward);
			return true;
		}
		if key == Key::Char('u') || us == Some('u') {
			super::find_next(app, id, FindNextKind::Unexplored, backward);
			return true;
		}
		if key == Key::Char('p') || us == Some('p') {
			super::open_edit_function_modal(app, id, func_ea.unwrap_or(ea));
			return true;
		}
		if key == Key::Char('q') || us == Some('q') {
			super::open_modal(app, id, ActiveModal::DeclareStruct {
				ea,
				query: String::new(),
				selected: 0,
			});
			return true;
		}
		if key == Key::Char('k') || us == Some('k') {
			super::open_stack_frame(app, id);
			return true;
		}
		if key == Key::Char('m') || us == Some('m') {
			open_bookmark_note(app, id, ea);
			return true;
		}
	}

	// 5. Control (`mods.secondary`) shortcuts.
	if mods.secondary && !mods.primary && !mods.alt && !mods.shift {
		match key {
			Key::Char('x') => {
				super::open_xrefs_modal(app, id, ea, true);
				return true;
			},
			Key::Char('k') => {
				super::open_stack_frame(app, id);
				return true;
			},
			Key::Char('m') => {
				super::open_modal(app, id, ActiveModal::JumpBookmark {
					query:    String::new(),
					selected: 0,
				});
				return true;
			},
			Key::Char('t') => {
				super::repeat_last_search(app, id, backward);
				return true;
			},
			Key::F(9) => {
				super::open_modal(app, id, ActiveModal::LoadHeader { path: String::new() });
				return true;
			},
			_ => {},
		}
	}

	// Only bare or Shift-modified shortcuts below.
	if mods.primary || mods.secondary || mods.alt {
		return false;
	}

	let surface = primary_surface(app, id);
	let in_graph = matches!(surface, StageSurface::Graph | StageSurface::CallGraph);
	let in_linear = surface == StageSurface::Linear;

	// 6. Shifted punctuation & function-key / IDA Shift shortcuts.
	if key == Key::Char(':') || (key == Key::Char(';') && mods.shift) {
		super::open_comment_modal(app, id, ea, "regular");
		return true;
	}
	if key == Key::Char('?') || (key == Key::Char('/') && mods.shift) {
		let expr = app
			.stage
			.registered::<crate::view::disasm::DisasmView>(id)
			.map(|v| v.calc_expr.clone())
			.unwrap_or_default();
		super::open_modal(app, id, ActiveModal::Calculator { expr });
		return true;
	}
	if key == Key::Char('*') || (key == Key::Char('8') && mods.shift) {
		super::open_modal(app, id, ActiveModal::MakeArray { ea, count_str: String::from("16") });
		return true;
	}
	if key == Key::Char('_') || (key == Key::Char('-') && mods.shift) {
		super::set_operand_repr(app, id, ea, OperandRepr::Negate);
		return true;
	}
	if key == Key::Char('~') || (key == Key::Char('`') && mods.shift) {
		super::set_operand_repr(app, id, ea, OperandRepr::Invert);
		return true;
	}

	if mods.shift {
		return match key {
			SHIFT_POSTERIOR_COMMENT => {
				super::open_comment_modal(app, id, ea, "posterior");
				true
			},
			SHIFT_XREFS_TREE => {
				super::open_xrefs_tree(app, id, ea, "to");
				true
			},
			SHIFT_EXPORT_FILE => {
				let path = super::default_export_path(app, id, ExportKind::C);
				super::open_modal(app, id, ActiveModal::ExportFile { kind: ExportKind::C, path });
				true
			},
			Key::F(1) => {
				super::set_side_tab(app, id, SideTab::Types);
				true
			},
			Key::F(3) => {
				super::set_side_tab(app, id, SideTab::Functions);
				true
			},
			Key::F(4) => {
				super::set_side_tab(app, id, SideTab::Names);
				true
			},
			Key::F(5) | Key::F(11) => {
				super::set_side_tab(app, id, SideTab::Libs);
				true
			},
			Key::F(7) => {
				super::set_side_tab(app, id, SideTab::Segments);
				true
			},
			Key::F(12) => {
				super::set_side_tab(app, id, SideTab::Strings);
				true
			},
			Key::Up if in_linear => {
				set_linear_anchor_if_unset(app, id, ea);
				linear::step_row(app, id, -1);
				true
			},
			Key::Down if in_linear => {
				set_linear_anchor_if_unset(app, id, ea);
				linear::step_row(app, id, 1);
				true
			},
			_ => false,
		};
	}

	// 7. Bare single-key IDA Pro shortcuts.
	match key {
		Key::Char(';') => {
			super::open_comment_modal(app, id, ea, "repeatable");
			true
		},
		Key::Char('i') => {
			super::open_comment_modal(app, id, ea, "anterior");
			true
		},
		Key::Char('\\') => {
			super::toggle_hide_casts(app, id);
			true
		},
		Key::Char('=') => {
			let fea = func_ea.unwrap_or(ea);
			let src_name = app
				.stage
				.registered::<crate::view::disasm::DisasmView>(id)
				.and_then(|v| {
					v.selected_lvar.clone().or_else(|| {
						v.pseudo
							.func
							.as_ref()
							.and_then(|f| f.lvars.first().map(|lv| lv.name.clone()))
					})
				})
				.unwrap_or_default();
			super::open_modal(app, id, ActiveModal::MapLvar { func_ea: fea, src_name, selected: 0 });
			true
		},
		Key::Space => {
			super::toggle_graph_mode(app, id);
			true
		},
		Key::Tab | Key::F(5) => {
			toggle_pseudocode_split(app, id);
			true
		},
		Key::Escape => super::nav_back(app, id),
		Key::Char('g') => {
			super::open_modal(app, id, ActiveModal::Jump { query: String::new(), selected: 0 });
			true
		},
		Key::Char('x') => {
			super::open_xrefs_modal(app, id, ea, false);
			true
		},
		Key::Char('n') => {
			super::open_rename_modal(app, id, ea);
			true
		},
		Key::Char('y') => {
			super::open_set_type_modal(app, id, ea);
			true
		},
		Key::Char('c') => {
			super::submit_op(app, id, DisasmOp::MakeCode { ea }, PendingKind::Mutation);
			true
		},
		Key::Char('d') => {
			super::make_data_cycle(app, id, ea);
			true
		},
		Key::Char('a') => {
			super::submit_op(app, id, DisasmOp::MakeString { ea }, PendingKind::Mutation);
			true
		},
		Key::Char('u') => {
			super::submit_op(app, id, DisasmOp::Undefine { ea }, PendingKind::Mutation);
			true
		},
		Key::Char('p') => {
			super::submit_op(app, id, DisasmOp::MakeFunction { ea }, PendingKind::Mutation);
			true
		},
		Key::Char('e') => {
			if let Some(fea) = func_ea {
				let end_ea = app
					.stage
					.registered::<crate::view::disasm::DisasmView>(id)
					.and_then(|v| v.linear.row(v.linear.selected_row))
					.filter(|r| r.ea == ea && r.size > 0)
					.map_or_else(|| ea.saturating_add(1), |r| ea.saturating_add(u64::from(r.size)));
				super::submit_op(
					app,
					id,
					DisasmOp::SetFuncEnd { ea: fea, end_ea },
					PendingKind::Mutation,
				);
			}
			true
		},
		Key::Char('v') => {
			let reg = highlighted_reg(app, id).unwrap_or_default();
			super::open_modal(app, id, ActiveModal::RenameRegister {
				func_ea: func_ea.unwrap_or(ea),
				reg,
				name: String::new(),
			});
			true
		},
		Key::Char('h') => {
			super::set_operand_repr(app, id, ea, OperandRepr::Hex);
			true
		},
		Key::Char('q') => {
			super::set_operand_repr(app, id, ea, OperandRepr::Decimal);
			true
		},
		Key::Char('b') => {
			super::set_operand_repr(app, id, ea, OperandRepr::Binary);
			true
		},
		Key::Char('r') => {
			super::set_operand_repr(app, id, ea, OperandRepr::Char);
			true
		},
		Key::Char('o') => {
			super::set_operand_repr(app, id, ea, OperandRepr::Offset);
			true
		},
		Key::Char('t') => {
			super::open_modal(app, id, ActiveModal::StructOffset {
				ea,
				op_index,
				query: String::new(),
				selected: 0,
				delta: 0,
			});
			true
		},
		Key::Char('k') => {
			super::set_operand_repr(app, id, ea, OperandRepr::StackVar);
			true
		},
		Key::Char('m') => {
			let has_hovered_op = app
				.stage
				.registered::<crate::view::disasm::DisasmView>(id)
				.is_some_and(|v| v.hovered_op_index.is_some());
			if has_hovered_op {
				super::open_modal(app, id, ActiveModal::EnumPicker {
					ea,
					op_index,
					query: String::new(),
					selected: 0,
				});
			} else {
				super::toggle_bookmark(app, id, ea);
			}
			true
		},
		Key::Char('[') => {
			super::toggle_sidebar(app, id);
			true
		},
		Key::Char(']') => {
			super::toggle_inspector(app, id);
			true
		},
		Key::Char('0') => {
			if in_graph {
				if let Some(view) = app
					.stage
					.registered_mut::<crate::view::disasm::DisasmView>(id)
				{
					graph::fit_graph(view);
				}
				app.render();
			} else {
				super::set_operand_repr(app, id, ea, OperandRepr::LeadingZeroes);
			}
			true
		},
		Key::Char('1') if in_graph => {
			if let Some(view) = app
				.stage
				.registered_mut::<crate::view::disasm::DisasmView>(id)
			{
				graph::zoom_100(view);
			}
			app.render();
			true
		},
		Key::Up if in_linear => {
			clear_linear_anchor(app, id);
			linear::step_row(app, id, -1);
			true
		},
		Key::Down if in_linear => {
			clear_linear_anchor(app, id);
			linear::step_row(app, id, 1);
			true
		},
		Key::PageUp if in_linear => {
			clear_linear_anchor(app, id);
			let step = linear_page_step(app, id);
			linear::step_row(app, id, -step);
			true
		},
		Key::PageDown if in_linear => {
			clear_linear_anchor(app, id);
			let step = linear_page_step(app, id);
			linear::step_row(app, id, step);
			true
		},
		Key::Enter if in_linear => follow_selected_linear_target(app, id),
		_ => false,
	}
}

/// The keys an open modal takes ([`modals::handle_key`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ModalKeys {
	None,
	/// ⏎ submits.
	Plain,
	/// ↑ ↓ move its list, ⏎ submits.
	List,
	/// A list whose ⇥ flips the direction.
	Xrefs,
	/// ⌘⏎ submits; ⏎ is a newline.
	LocalType,
	/// ⏎ (not ⇧⏎) or ⌘⏎ submits.
	Type,
	Calculator,
}

/// What [`claims`] needs from block `id`, provided at its root on every sync
/// so the keydown listener decides synchronously what [`handle_key`] will take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct KeyScope {
	modal:   ModalKeys,
	surface: StageSurface,
	back:    bool,
	forward: bool,
	/// ⏎ in Linear has a branch or operand target to follow.
	follow:  bool,
}

impl KeyScope {
	/// ⏎ has a selected Linear row's branch or operand target to follow.
	pub(super) const fn follows(&self) -> bool {
		self.follow
	}

	pub(super) fn of(view: &super::DisasmView, block: &crate::session::disasm::DisasmBlock) -> Self {
		let modal = match &view.modal {
			ActiveModal::None => ModalKeys::None,
			ActiveModal::Xrefs { .. } => ModalKeys::Xrefs,
			ActiveModal::Jump { .. }
			| ActiveModal::Search { .. }
			| ActiveModal::StructOffset { .. }
			| ActiveModal::DeclareStruct { .. }
			| ActiveModal::EnumPicker { .. }
			| ActiveModal::MapLvar { .. }
			| ActiveModal::JumpBookmark { .. } => ModalKeys::List,
			ActiveModal::SetType { is_local_type: true, .. } => ModalKeys::LocalType,
			ActiveModal::SetType { is_local_type: false, .. } => ModalKeys::Type,
			ActiveModal::Calculator { .. } => ModalKeys::Calculator,
			_ => ModalKeys::Plain,
		};
		let follow = view
			.linear
			.row(view.linear.selected_row)
			.is_some_and(|line| {
				line.branch_to.is_some() || line.tokens.iter().any(|t| t.target.is_some())
			});
		Self {
			modal,
			surface: block.primary_surface,
			back: !view.nav_back.is_empty(),
			forward: !view.nav_forward.is_empty(),
			follow,
		}
	}
}

/// Whether [`handle_key`] takes `press`, decided in the keydown listener so
/// it can claim the key before the field, the code view or the window does.
/// Mirrors [`handle_key`]'s table branch for branch.
pub(super) fn claims(scope: &KeyScope, press: &KeyPress, in_field: bool) -> bool {
	let mods = press.mods;
	let key = press.latin_key().lowercase();
	let us = press.physical.us();
	match scope.modal {
		ModalKeys::None => {},
		modal => {
			return match press.key {
				Key::Escape => true,
				Key::Up | Key::Down => matches!(modal, ModalKeys::List | ModalKeys::Xrefs),
				Key::Tab => modal == ModalKeys::Xrefs,
				Key::Enter => match modal {
					ModalKeys::LocalType => mods.primary,
					ModalKeys::Type => !mods.shift || mods.primary,
					_ => true,
				},
				_ => false,
			};
		},
	}
	if mods.primary && !mods.alt && !mods.secondary {
		match key {
			Key::Char('s' | 'j' | 'f') if !mods.shift => return true,
			Key::Char('[') if !mods.shift => return scope.back,
			Key::Char(']') if !mods.shift => return scope.forward,
			Key::Char('z') if !in_field => return true,
			_ => {},
		}
	}
	if in_field {
		return false;
	}
	if mods.alt
		&& mods.shift
		&& !mods.primary
		&& !mods.secondary
		&& matches!(key, Key::Up | Key::Down)
	{
		return true;
	}
	if mods.alt && !mods.primary && !mods.secondary && !mods.shift {
		match key {
			Key::Left => return scope.back,
			Key::Right => return scope.forward,
			Key::Up | Key::Down | Key::F(1 | 7) => return true,
			_ => {},
		}
		let letter = |c| key == Key::Char(c) || us == Some(c);
		if ['t', 'b', 'i', 'c', 'd', 'u', 'p', 'q', 'k', 'm']
			.into_iter()
			.any(letter)
		{
			return true;
		}
	}
	if mods.secondary
		&& !mods.primary
		&& !mods.alt
		&& !mods.shift
		&& matches!(key, Key::Char('x' | 'k' | 'm' | 't') | Key::F(9))
	{
		return true;
	}
	if mods.primary || mods.secondary || mods.alt {
		return false;
	}
	let in_graph = matches!(scope.surface, StageSurface::Graph | StageSurface::CallGraph);
	let in_linear = scope.surface == StageSurface::Linear;
	if matches!(key, Key::Char(':' | '?' | '*' | '_' | '~'))
		|| (mods.shift && matches!(key, Key::Char(';' | '/' | '8' | '-' | '`')))
	{
		return true;
	}
	if mods.shift {
		return match key {
			SHIFT_POSTERIOR_COMMENT
			| SHIFT_XREFS_TREE
			| SHIFT_EXPORT_FILE
			| Key::F(1 | 3 | 4 | 5 | 7 | 11 | 12) => true,
			Key::Up | Key::Down => in_linear,
			_ => false,
		};
	}
	match key {
		Key::Char(
			';' | 'i' | '\\' | '=' | 'g' | 'x' | 'n' | 'y' | 'c' | 'd' | 'a' | 'u' | 'p' | 'e' | 'v'
			| 'h' | 'q' | 'b' | 'r' | 'o' | 't' | 'k' | 'm' | '[' | ']' | '0',
		)
		| Key::Space
		| Key::Tab
		| Key::F(5) => true,
		Key::Escape => scope.back,
		Key::Char('1') => in_graph,
		Key::Up | Key::Down | Key::PageUp | Key::PageDown => in_linear,
		Key::Enter => in_linear && scope.follow,
		_ => false,
	}
}

/// Whether keyboard focus is currently inside a text input or editable field.
fn input_focused(app: &Tern) -> bool {
	app.ui.focused().is_some_and(|f| {
		app.ui
			.closest(f, "input,textarea,[contenteditable]")
			.is_some()
	})
}

/// Returns the current cursor EA for block `id`.
fn current_ea(app: &Tern, id: u64) -> u64 {
	app.stage
		.registered::<crate::view::disasm::DisasmView>(id)
		.map_or(0, |v| v.cursor_ea)
}

/// Returns the enclosing function EA for block `id`, if known.
fn current_func_ea(app: &Tern, id: u64) -> Option<u64> {
	app.stage
		.registered::<crate::view::disasm::DisasmView>(id)
		.and_then(|v| v.current_func_ea)
}

/// Returns the active operand index (falling back to 0).
fn hovered_op_index(app: &Tern, id: u64) -> u32 {
	u32::from(
		app.stage
			.registered::<crate::view::disasm::DisasmView>(id)
			.and_then(|v| v.hovered_op_index)
			.unwrap_or(0),
	)
}

/// Returns whether the last search direction was backward.
fn search_backward(app: &Tern, id: u64) -> bool {
	app.stage
		.registered::<crate::view::disasm::DisasmView>(id)
		.is_some_and(|v| v.search_backward)
}

/// Extracts the highlighted register name (when `highlight ==
/// Some("reg:...")`).
fn highlighted_reg(app: &Tern, id: u64) -> Option<String> {
	app.stage
		.registered::<crate::view::disasm::DisasmView>(id)
		.and_then(|v| {
			v.linear
				.highlight
				.as_deref()
				.and_then(|h| h.strip_prefix("reg:"))
				.map(str::to_owned)
		})
}

/// Returns the primary surface currently displayed in block `id`.
fn primary_surface(app: &Tern, id: u64) -> StageSurface {
	app.session
		.pane(id)
		.and_then(Pane::disasm)
		.map_or(StageSurface::Linear, |b| b.primary_surface)
}

/// Sets `linear_sel_anchor` if not already set (for `Shift+Up`/`Shift+Down`).
fn set_linear_anchor_if_unset(app: &mut Tern, id: u64, ea: u64) {
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::disasm::DisasmView>(id)
		&& view.linear_sel_anchor.is_none()
	{
		view.linear_sel_anchor = Some(ea);
	}
}

/// Clears `linear_sel_anchor` on non-shifted navigation.
fn clear_linear_anchor(app: &mut Tern, id: u64) {
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::disasm::DisasmView>(id)
	{
		view.linear_sel_anchor = None;
	}
}

/// Opens the Bookmark Note modal pre-populated with any existing note or
/// symbol name at `ea` (`Alt+M`).
fn open_bookmark_note(app: &mut Tern, id: u64, ea: u64) {
	let existing = app
		.session
		.pane(id)
		.and_then(Pane::disasm)
		.and_then(|b| {
			b.bookmarks
				.iter()
				.find(|m| m.ea == ea)
				.map(|m| m.note.clone())
		})
		.or_else(|| {
			app.stage
				.registered::<crate::view::disasm::DisasmView>(id)
				.and_then(|v| v.symbol_at(ea))
		})
		.unwrap_or_default();
	super::open_modal(app, id, ActiveModal::BookmarkNote { ea, note: existing });
}

/// Toggles or focuses the synchronized Pseudocode split (`Tab` / `F5`).
fn toggle_pseudocode_split(app: &mut Tern, id: u64) {
	let already_pseudo_split = app
		.session
		.pane(id)
		.and_then(Pane::disasm)
		.is_some_and(|b| b.split_open && b.split_surface == StageSurface::Pseudo);
	if already_pseudo_split {
		super::toggle_split(app, id);
	} else {
		super::set_split_surface(app, id, StageSurface::Pseudo);
		super::request_decompile_current(app, id, false);
	}
}

/// Computes the row jump distance for `PageUp` / `PageDown` in Linear mode.
fn linear_page_step(app: &Tern, id: u64) -> i64 {
	let Some(view) = app.stage.registered::<crate::view::disasm::DisasmView>(id) else {
		return 24;
	};
	let row_h = view.linear.row_height.max(12.0);
	let visible = (view.linear.viewport_h / row_h).floor();
	#[expect(clippy::cast_possible_truncation, reason = "visible viewport rows fit in i64")]
	let step = (visible as i64 - 2).max(12);
	step
}

/// Follows the selected linear row's branch or operand target address
/// (`Enter`).
fn follow_selected_linear_target(app: &mut Tern, id: u64) -> bool {
	let target = app
		.stage
		.registered::<crate::view::disasm::DisasmView>(id)
		.and_then(|v| {
			let line = v.linear.row(v.linear.selected_row)?;
			line
				.branch_to
				.or_else(|| line.tokens.iter().find_map(|t| t.target))
		});
	let Some(dst) = target else {
		return false;
	};
	super::jump_to(app, id, dst);
	true
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{
		plugins::PluginKeys,
		settings::{Binding, Settings},
		view::keymap::{self, Action},
	};

	#[test]
	fn local_shift_hints_survive_global_unbinds_and_sequence_prefixes() {
		let plugins = PluginKeys::default();
		let mut settings = Settings::default();
		settings
			.keybinds
			.insert("shift+x".into(), Binding::Many(Vec::new()));
		settings
			.keybinds
			.insert("shift+i>g".into(), Binding::One("palette".into()));
		settings.keybinds.insert(
			"shift+e>g".into(),
			Binding::One(Action::Disasm(DisasmChord::ExportFile).to_string()),
		);
		let errors = keymap::apply(&settings, &plugins);
		assert!(errors.is_empty(), "{errors:?}");
		let scope = KeyScope {
			modal:   ModalKeys::None,
			surface: StageSurface::Linear,
			back:    false,
			forward: false,
			follow:  false,
		};
		for (chord, spelling) in [
			(DisasmChord::XrefsTree, "shift+x"),
			(DisasmChord::PosteriorComment, "shift+i"),
			(DisasmChord::ExportFile, "shift+e"),
		] {
			let press = crate::view::keys::binding_press(&spelling.parse().unwrap());
			assert!(claims(&scope, &press, false));
			assert!(!claims(&scope, &press, true));
			assert_eq!(super::super::chord_label(chord), keymap::chord_label(spelling));
		}
		settings
			.keybinds
			.insert("f8".into(), Binding::One(Action::Disasm(DisasmChord::XrefsTree).to_string()));
		let errors = keymap::apply(&settings, &plugins);
		let rebound = super::super::chord_label(DisasmChord::XrefsTree);
		keymap::apply(&Settings::default(), &plugins);
		assert!(errors.is_empty(), "{errors:?}");
		assert_eq!(rebound, "F8");
	}
}
