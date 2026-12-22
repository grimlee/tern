//! One-time codes (`docs/src/elements/input.md`).
//!
//! `otp` draws a short code one cell per character, in three looks
//! (`variant`): separate `cells` (the default), one `joined` field split by
//! hairlines, or digits over `underline`s with a quiet hint.
//!
//! DOM: `div.sf.sf-otp[data-variant=cells|joined|underline]
//! [data-state=error|success][.disabled][.full](role=group, aria-invalid,
//! aria-disabled) > [div.sf-otp-row > (div.sf-otp-group > span.sf-otp-cell
//! [.filled][.on](role=button, aria-label, aria-current) > (span.sf-otp-ch |
//! i.sf-otp-caret)…, span.sf-otp-sep(aria-hidden)…), div.sf-otp-hint]`; a
//! filled masked cell holds `i.sf-otp-dot` (`mask: true`) or the mask
//! character, the hint only when given.
//!
//! The program owns typing: keys go to it and it answers with `text` (and
//! `cursor` when the caret is not after the text). The active cell is
//! `cursor` clamped to the text (never past the first empty cell); at the
//! code's length there is none. A click on a cell (enabled, on a listening
//! surface) moves the caret there at once — a cell past the text takes the
//! first empty one — and sends `action` with `act: "focus"` and `value` that
//! index; the caret stays until the program changes `text` or `cursor`,
//! which win. Like `el` controls a cell never takes the keyboard focus.

use serde_json::{Value, json};
use stencil_i18n::tr;
use stencil_term::Node;
use stencil_ui::{Document, EventKind, NodeId, PointerButton, Tag};

use crate::{
	props::Props,
	view::{Cx, Mounted, Pass, State},
};

/// The code length when `length` is absent.
const LENGTH: usize = 6;
/// The longest code drawn.
const MAX_LENGTH: usize = 12;
/// The group size when `group` is absent.
const GROUP: usize = 3;

/// The look (`variant`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Variant {
	/// Separate cells (default).
	Cells,
	/// One field split by hairlines.
	Joined,
	/// Digits over underlines.
	Underline,
}

impl Variant {
	/// The `variant` prop; unknown names read as the default.
	fn from_props(p: Props<'_>) -> Self {
		match p.str("variant") {
			Some("joined") => Self::Joined,
			Some("underline") => Self::Underline,
			_ => Self::Cells,
		}
	}

	/// The `data-variant` value.
	const fn name(self) -> &'static str {
		match self {
			Self::Cells => "cells",
			Self::Joined => "joined",
			Self::Underline => "underline",
		}
	}
}

/// The code's shape and content, read from its props.
struct Code {
	/// Cells: `length` clamped to `1..=12`.
	length: usize,
	/// Cells per group: `group`, `0` (or one at least `length`) for none.
	group:  usize,
	/// The characters typed, at most `length`.
	chars:  Vec<char>,
	/// The active cell ([`active`] of the `cursor` prop).
	active: Option<usize>,
}

impl Code {
	/// Reads `length`, `group`, `text` and `cursor` from `p`.
	fn from_props(p: Props<'_>) -> Self {
		let length = p.count("length").unwrap_or(LENGTH).clamp(1, MAX_LENGTH);
		let group = p.count("group").unwrap_or(GROUP);
		let group = if group >= length { 0 } else { group };
		let chars: Vec<char> = p.str("text").unwrap_or("").chars().take(length).collect();
		let active = active(p.get("cursor"), chars.len(), length);
		Self { length, group, chars, active }
	}
}

/// The active cell for `cursor` over `filled` of `length` cells: the cursor
/// clamped to the first empty cell (`filled` when absent), none at the
/// code's length, for a negative cursor or `false`; any other value reads as
/// absent.
fn active(cursor: Option<&Value>, filled: usize, length: usize) -> Option<usize> {
	let at = match cursor {
		Some(Value::Bool(false)) => return None,
		Some(Value::Number(n)) => {
			let n = n.as_f64().filter(|n| n.is_finite())?;
			if n < 0.0 {
				return None;
			}
			#[expect(
				clippy::cast_possible_truncation,
				clippy::cast_sign_loss,
				reason = "non-negative, clamped below"
			)]
			let n = n.min(f64::from(u32::MAX)) as usize;
			n.min(filled)
		},
		_ => filled,
	};
	(at < length).then_some(at)
}

/// One drawn cell.
struct Cell {
	/// `span.sf-otp-cell`.
	el:    NodeId,
	/// What it shows: the character, the mask, or nothing.
	shows: Shows,
}

/// A cell's content as drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shows {
	/// Nothing yet (or the caret: [`Otp::active`]).
	Empty,
	/// The character itself (a mask character included).
	Char(char),
	/// The mask dot.
	Dot,
}

/// What an `otp` drew, for patches and its cells' clicks.
#[derive(Default)]
struct Otp {
	/// `div.sf-otp-row`.
	row:      Option<NodeId>,
	/// `div.sf-otp-hint`, while there is a hint.
	hint:     Option<NodeId>,
	/// `length` and `group` the cells were built for.
	shape:    (usize, usize),
	/// The cells, in order.
	cells:    Vec<Cell>,
	/// Characters typed.
	filled:   usize,
	/// The cell drawn active.
	active:   Option<usize>,
	/// The cell a click made active, until the program's `text` or `cursor`
	/// changes.
	local:    Option<usize>,
	/// The program's `text` and `cursor` last drawn.
	program:  Option<(Option<String>, Option<Value>)>,
	/// Whether clicks are refused (`disabled`).
	disabled: bool,
}

/// Builds or patches an `otp` node (see the module docs).
pub fn render(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, pass: Pass) {
	let p = Props(node.props());
	let code = Code::from_props(p);
	// `true`, or a reason string (as a button's).
	let disabled = match p.get("disabled") {
		Some(Value::Bool(on)) => *on,
		Some(Value::String(reason)) => !reason.is_empty(),
		_ => false,
	};
	let el = m.el;
	let ui = &mut *cx.ui;
	if pass.first {
		ui.set_attr(el, "role", "group");
		// The program receives the keys; cells only choose the insertion point.
		ui.on(el, EventKind::PointerDown, |_ui, ev| {
			if ev.button == PointerButton::Primary {
				ev.keep_focus();
			}
		});
	}
	ui.set_attr(el, "data-variant", Variant::from_props(p).name());
	match p.str("state").filter(|s| matches!(*s, "error" | "success")) {
		Some(state) => ui.set_attr(el, "data-state", state.to_owned()),
		None => ui.remove_attr(el, "data-state"),
	}
	let error = p.str("state") == Some("error");
	ui.set_attr(el, "aria-invalid", if error { "true" } else { "false" });
	ui.toggle_class(el, "disabled", disabled);
	ui.set_attr(el, "aria-disabled", if disabled { "true" } else { "false" });
	ui.toggle_class(el, "full", code.chars.len() == code.length);
	if p.str("aria").is_none() {
		ui.set_attr(el, "aria-label", tr!("otp.one_time_code"));
	}

	let st = m.state::<Otp>();
	st.disabled = disabled;
	let program = (p.str("text").map(str::to_owned), p.get("cursor").cloned());
	if st.program.as_ref() != Some(&program) {
		st.local = None;
		st.program = Some(program);
	}
	let shape = (code.length, code.group);
	if st.row.is_none() || st.shape != shape {
		build(cx, node.id(), el, m.state::<Otp>(), shape);
	}
	let ui = &mut *cx.ui;
	let st = m.state::<Otp>();
	if let Some(row) = st.row {
		ui.toggle_class(row, "sf-types", !disabled && cx.st.host.listens);
	}
	let mask = match p.get("mask") {
		Some(Value::Bool(true)) => Some(None),
		Some(Value::String(s)) => s.chars().next().map(Some),
		_ => None,
	};
	for (i, cell) in st.cells.iter_mut().enumerate() {
		let shows = match (code.chars.get(i), mask) {
			(None, _) => Shows::Empty,
			(Some(&c), None) | (Some(_), Some(Some(c))) => Shows::Char(c),
			(Some(_), Some(None)) => Shows::Dot,
		};
		if shows != cell.shows {
			cell.shows = shows;
			fill(ui, cell.el, shows);
		}
		let label = match shows {
			Shows::Empty => tr!("otp.character_empty", number = i + 1, length = code.length),
			Shows::Char(c) if mask.is_none() => {
				tr!("otp.character_visible", number = i + 1, length = code.length, c = c.to_string())
			},
			_ => tr!("otp.character_filled", number = i + 1, length = code.length),
		};
		ui.set_attr(cell.el, "aria-label", label);
		ui.toggle_class(cell.el, "filled", shows != Shows::Empty);
	}
	st.filled = code.chars.len();
	let active = if disabled {
		None
	} else {
		st.local.or(code.active)
	};
	show_active(ui, st, active);

	match (p.str("hint").filter(|h| !h.is_empty()), st.hint) {
		(Some(text), Some(hint)) => ui.set_text(hint, text),
		(Some(text), None) => {
			let hint = ui.create(Tag::Div);
			ui.add_class(hint, "sf-otp-hint");
			ui.set_text(hint, text);
			ui.append(el, hint);
			st.hint = Some(hint);
		},
		(None, Some(hint)) => {
			ui.remove(hint);
			st.hint = None;
		},
		(None, None) => {},
	}
}

/// (Re)builds `st`'s row of cells for `shape` (`length`, `group`) at the
/// start of `el`, each cell clickable.
fn build(cx: &mut Cx<'_>, id: &str, el: NodeId, st: &mut Otp, shape: (usize, usize)) {
	let ui = &mut *cx.ui;
	if let Some(row) = st.row.take() {
		ui.remove(row);
	}
	let row = ui.create(Tag::Div);
	ui.add_class(row, "sf-otp-row");
	let first = ui.children(el).first().copied();
	ui.insert_before(el, row, first);
	let (length, group) = shape;
	let mut cells = Vec::with_capacity(length);
	let mut box_ = None;
	for i in 0..length {
		if box_.is_none() || (group > 0 && i % group == 0) {
			if box_.is_some() {
				let sep = ui.create(Tag::Span);
				ui.add_class(sep, "sf-otp-sep");
				ui.set_attr(sep, "aria-hidden", "true");
				ui.append(row, sep);
			}
			let g = ui.create(Tag::Div);
			ui.add_class(g, "sf-otp-group");
			ui.append(row, g);
			box_ = Some(g);
		}
		let cell = ui.create(Tag::Span);
		ui.add_class(cell, "sf-otp-cell");
		ui.set_attr(cell, "role", "button");
		if let Some(g) = box_ {
			ui.append(g, cell);
		}
		cells.push(Cell { el: cell, shows: Shows::Empty });
	}
	for (i, cell) in cells.iter().enumerate() {
		let id = id.to_owned();
		cx.on(cell.el, EventKind::Click, move |st, ui, ev| {
			// A cell's click is the code's: never a row's around it.
			ev.stop();
			click(st, ui, &id, i);
		});
	}
	st.row = Some(row);
	st.shape = shape;
	st.cells = cells;
	st.active = None;
}

/// Draws `shows` into cell element `cell`.
fn fill(ui: &mut Document, cell: NodeId, shows: Shows) {
	for c in ui.children(cell).to_vec() {
		if ui.node(c).pseudo.is_none() {
			ui.remove(c);
		}
	}
	match shows {
		Shows::Empty => {},
		Shows::Char(c) => {
			let ch = ui.create(Tag::Span);
			ui.add_class(ch, "sf-otp-ch");
			ui.set_text(ch, c.encode_utf8(&mut [0; 4]));
			ui.append(cell, ch);
		},
		Shows::Dot => {
			let dot = ui.create(Tag::I);
			ui.add_class(dot, "sf-otp-dot");
			ui.append(cell, dot);
		},
	}
}

/// Makes cell `active` (or none) the drawn active cell: its `.on`, and the
/// caret while it is empty.
fn show_active(ui: &mut Document, st: &mut Otp, active: Option<usize>) {
	let active = active.filter(|&i| i < st.cells.len());
	if st.active == active && active.is_none_or(|i| caret_matches(ui, &st.cells[i])) {
		return;
	}
	if let Some(cell) = st.active.and_then(|i| st.cells.get(i)) {
		ui.remove_class(cell.el, "on");
		ui.remove_attr(cell.el, "aria-current");
		drop_caret(ui, cell.el);
	}
	if let Some(cell) = active.and_then(|i| st.cells.get(i)) {
		ui.add_class(cell.el, "on");
		ui.set_attr(cell.el, "aria-current", "true");
		drop_caret(ui, cell.el);
		if cell.shows == Shows::Empty {
			let caret = ui.create(Tag::I);
			ui.add_class(caret, "sf-otp-caret");
			ui.set_attr(caret, "aria-hidden", "true");
			ui.append(cell.el, caret);
		}
	}
	st.active = active;
}

/// Whether `cell` holds a caret exactly when it is empty.
fn caret_matches(ui: &Document, cell: &Cell) -> bool {
	let has = ui
		.children(cell.el)
		.iter()
		.any(|&c| ui.has_class(c, "sf-otp-caret"));
	has == (cell.shows == Shows::Empty)
}

/// Removes the caret from cell element `cell`.
fn drop_caret(ui: &mut Document, cell: NodeId) {
	let carets: Vec<NodeId> = ui
		.children(cell)
		.iter()
		.copied()
		.filter(|&c| ui.has_class(c, "sf-otp-caret"))
		.collect();
	for c in carets {
		ui.remove(c);
	}
}

/// A click on cell `i` of `otp` node `id`: when its surface listens and it
/// is enabled, the caret moves there (the first empty cell when `i` is past
/// the text) and `action` `focus` names that cell.
fn click(st: &mut State, ui: &mut Document, id: &str, i: usize) {
	if !st.host.listens {
		return;
	}
	let Some(otp) = st
		.nodes
		.get_mut(id)
		.and_then(|m| m.state.as_mut())
		.and_then(|s| s.downcast_mut::<Otp>())
	else {
		return;
	};
	if otp.disabled {
		return;
	}
	let at = i.min(otp.filled).min(otp.cells.len().saturating_sub(1));
	otp.local = Some(at);
	show_active(ui, otp, Some(at));
	st.dirty = true;
	st.event(json!({ "ev": "action", "id": id, "act": "focus", "value": at }));
}
