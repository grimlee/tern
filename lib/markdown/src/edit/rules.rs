//! Input rules: Markdown typed into the editor becomes structure (`# `
//! makes a heading, `**x**` bold `x`).
//!
//! A port of Tiptap's
//! `core/src/InputRule.ts` (`run`, `applyRule`, `createRuleTransaction`,
//! `matchesDocument`) and its rule builders (`core/src/inputRules/*`), with
//! the rules of Tiptap's extensions translated to hand-written matchers.
//!
//! When text is typed (or Enter pressed, or a composition ends), the text
//! before the caret in its textblock plus the typed text is offered to every
//! rule's [`InputRule::find`] in order. The first rule that matches what is
//! in the document and whose handler changes something wins: the host
//! applies [`RuleRun::typed`] (the typed text alone, its own undo step),
//! then [`RuleRun::rule`] (the conversion, which closes the history group
//! and records [`RuleUndo`] so Backspace right after,
//! [`core::undo_input_rule`], gives the typed text back).
//!
//! Rules never run in code nodes ([`NodeType::is_code`]) or next to text
//! with a code mark.

#[cfg(test)]
mod tests;

use std::{ops::Range, sync::Arc};

use crate::{
	Align, CalloutKind, Math, TagKind,
	edit::{
		commands::{Cx, core},
		model::{
			Attrs, Fence, Fragment, Image, Mark, MarkSet, MarkType, Node, NodeType, ResolvedPos,
		},
		state::{EditorState, RuleUndo, Selection, Transaction},
		transform::{Mappable, StepError, can_join, find_wrapping},
	},
	html_tag,
	math::closer_at,
	needs_closing, open_elements,
	tag::{self, HtmlBlock},
};

/// What a rule's finder matched at the end of the text before the caret
/// (Tiptap's `ExtendedRegExpMatchArray`).
///
/// Tiptap's regexes start with a lookbehind-like prefix (`(?:^|\s)`,
/// `` (^|[^`]) ``); the finders here check that prefix without including
/// it in [`Self::text`], so a match starts where the converted Markdown
/// starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleMatch {
	/// The full match (`match[0]`); it always ends where the text ends.
	pub text:   String,
	/// Where the match starts in the text before the caret (`match.index`).
	pub start:  usize,
	/// The capture groups: `groups[i]` is the regex's group `i + 1`
	/// (`None`: the group did not take part).
	pub groups: Vec<Option<String>>,
}

impl RuleMatch {
	/// A match of all of `text` with `groups`.
	fn whole(text: &str, groups: Vec<Option<String>>) -> Self {
		Self { text: text.to_owned(), start: 0, groups }
	}

	/// The text of capture group `i + 1`, if it took part.
	pub fn group(&self, i: usize) -> Option<&str> {
		self.groups.get(i).and_then(Option::as_deref)
	}
}

/// A rule's handler: changes the transaction to convert the match in
/// `range` (document positions of the match, the typed text included).
/// Returns false to decline (the transaction is then discarded).
pub type RuleHandler = fn(&mut Cx<'_>, Range<usize>, &RuleMatch) -> bool;

/// An input rule: a finder and a handler.
#[derive(Clone, Copy, Debug)]
pub struct InputRule {
	/// Matches the end of the text before the caret (typed text included).
	pub find:     fn(&str) -> Option<RuleMatch>,
	/// Converts the match.
	pub handler:  RuleHandler,
	/// Backspace right after the rule restores the typed text.
	pub undoable: bool,
	/// What this rule takes from [`MathInput`].
	math:         MathRule,
}

/// A rule that applied: the transactions the host applies, in order.
#[derive(Debug)]
pub struct RuleRun {
	/// The typed text alone (`None` for Enter and composition end, which
	/// insert nothing). Applied first, as its own change.
	pub typed: Option<Transaction>,
	/// The rule's conversion, on top of [`Self::typed`]: it closes the
	/// history group, is marked [`from_input_rule`], and carries the undo
	/// record when the rule is undoable.
	///
	/// [`from_input_rule`]: crate::edit::state::Meta::from_input_rule
	pub rule:  Transaction,
}

/// Which math delimiters typed in the editor become formulas.
///
/// The default reads only `$$…$$` (upstream behavior); the other
/// delimiters are opt-in. Formulas already in the document always edit
/// and round-trip as math regardless of these switches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MathInput {
	/// Master switch: when `false`, no math input rule runs.
	pub enabled:            bool,
	/// `$…$` inline math.
	pub single_dollar:      bool,
	/// `$$…$$` inline math and `$$` fence blocks.
	pub double_dollar:      bool,
	/// `\(…\)` inline math.
	pub backslash_parens:   bool,
	/// `\[…\]` math.
	pub backslash_brackets: bool,
	/// A whole-paragraph `$$…$$` or `\[…\]` becomes a `MathBlock` instead
	/// of inline math.
	pub standalone_display: bool,
}

impl Default for MathInput {
	fn default() -> Self {
		Self {
			enabled:            true,
			single_dollar:      false,
			double_dollar:      true,
			backslash_parens:   false,
			backslash_brackets: false,
			standalone_display: false,
		}
	}
}

/// Runs the input rules for `text` typed over `from..to` under `math`.
/// `None`: no rule applies; insert the text as usual.
///
/// The host must not call this while an IME composition is in progress;
/// [`handle_composition_end`] runs the rules when it ends.
pub fn handle_text_input(
	state: &EditorState,
	from: usize,
	to: usize,
	text: &str,
	math: MathInput,
) -> Option<RuleRun> {
	run(state, from, to, text, true, math)
}

/// Runs the input rules for Enter at the caret under `math` (the rules see
/// a typed `"\n"` that is not inserted). `Some`: the rule handled Enter.
pub fn handle_enter(state: &EditorState, math: MathInput) -> Option<RuleRun> {
	let pos = state.selection.cursor()?;
	run(state, pos, pos, "\n", false, math)
}

/// Runs the input rules at the caret under `math` after an IME composition
/// ended (the composed text is already in the document, the typed text is
/// empty).
pub fn handle_composition_end(state: &EditorState, math: MathInput) -> Option<RuleRun> {
	let pos = state.selection.cursor()?;
	run(state, pos, pos, "", false, math)
}

/// Every input rule, in the order they are tried.
pub fn rules() -> &'static [InputRule] {
	&RULES
}

/// The rules (grouped by extension; none of these overlap).
static RULES: [InputRule; 22] = [
	rule(find_heading, heading),
	rule(find_callout, callout),
	rule(find_callout_marker, callout_in_quote),
	rule(find_blockquote, blockquote),
	rule(find_bullet, bullet_list),
	rule(find_ordered, ordered_list),
	rule(find_task, task_item),
	rule(find_backtick_fence, code_block),
	rule(find_tilde_fence, code_block),
	math_rule(find_math_block, math_block, MathRule::Block),
	rule(find_horizontal_rule, horizontal_rule),
	rule(find_table_row, table),
	rule(find_image, image),
	rule(find_bold_star, strong),
	rule(find_bold_underscore, strong),
	rule(find_italic_star, em),
	rule(find_italic_underscore, em),
	rule(find_strike, strike),
	rule(find_code, code),
	math_rule(find_inline_math, inline_math, MathRule::Inline),
	rule(find_html, html),
	rule(find_close_tag, close_tag),
];

/// An undoable rule.
const fn rule(find: fn(&str) -> Option<RuleMatch>, handler: RuleHandler) -> InputRule {
	InputRule { find, handler, undoable: true, math: MathRule::Other }
}

/// An undoable math rule with its [`MathRule`] kind.
const fn math_rule(
	find: fn(&str) -> Option<RuleMatch>,
	handler: RuleHandler,
	math: MathRule,
) -> InputRule {
	InputRule { find, handler, undoable: true, math }
}

/// What a rule takes from [`MathInput`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MathRule {
	/// A non-math rule.
	Other,
	/// `$$` fence block creation (`math_block`).
	Block,
	/// Inline or standalone math (`inline_math`).
	Inline,
}

/// The shared part of every trigger. `insert`: the text is
/// typed (and inserted before the rule runs).
fn run(
	state: &EditorState,
	from: usize,
	to: usize,
	text: &str,
	insert: bool,
	math: MathInput,
) -> Option<RuleRun> {
	if from > to || to > state.doc.content().size() {
		return None;
	}
	let rf = state.doc.resolve(from);
	if rf.parent().kind().is_code() {
		return None;
	}
	let beside = rf.node_before().or_else(|| rf.node_after());
	if beside.is_some_and(|n| n.marks().iter().any(|m| m.kind.spec().code)) {
		return None;
	}
	let mut before = core::get_text_content_from_nodes(&rf);
	before.push_str(text);
	// The typed transaction and the state after it, made when a rule first
	// matches (Tiptap's `createRuleTransaction`).
	let mut input: Option<(Transaction, EditorState)> = None;
	for rule in rules() {
		let math_rule = rule.math;
		let found = match math_rule {
			MathRule::Inline if !math.enabled => None,
			MathRule::Inline => {
				let after = if ends_with_math_closer(&before) {
					let parent = rf.parent();
					let offset = to
						.saturating_sub(rf.start(rf.depth()))
						.min(parent.content().size());
					parent.text_between(offset, parent.content().size(), None, None)
				} else {
					String::new()
				};
				find_inline_math_with(&before, &after, math)
			},
			MathRule::Block if !(math.enabled && math.double_dollar) => None,
			_ => (rule.find)(&before),
		};
		let Some(m) = found else {
			continue;
		};
		if !matches_document(&rf, &m, text) {
			continue;
		}
		// Where the match starts in the document (Tiptap's `range.from`).
		let Some(start) = (from + text.len()).checked_sub(m.text.len()) else {
			continue;
		};
		let input_end = if insert { from + text.len() } else { to };
		let base = if insert {
			&input
				.get_or_insert_with(|| typed_state(state, from, to, text))
				.1
		} else {
			state
		};
		let mut tr = base.tr();
		let ok = {
			let mut cx = Cx { tr: &mut tr, dry: false, layout: None };
			match math_rule {
				MathRule::Inline => inline_math_with(&mut cx, start..input_end, &m, math),
				_ => (rule.handler)(&mut cx, start..input_end, &m),
			}
		};
		if !ok || tr.steps().is_empty() {
			continue;
		}
		tr.meta.close_history = true;
		tr.meta.from_input_rule = true;
		if rule.undoable {
			tr.meta.input_rule = Some(Arc::new(RuleUndo {
				transform: tr.transform().clone(),
				from,
				to: input_end,
				text: text.to_owned(),
			}));
		}
		tracing::trace!(from, to = input_end, text, "input rule applied");
		return Some(RuleRun { typed: input.map(|(t, _)| t), rule: tr });
	}
	None
}

/// The typed transaction and a fresh state after it, which the rule's
/// transaction starts from (Tiptap's `createRuleTransaction`).
fn typed_state(
	state: &EditorState,
	from: usize,
	to: usize,
	text: &str,
) -> (Transaction, EditorState) {
	let mut typed = state.tr();
	typed.insert_text(text, Some((from, to)));
	let mut input = EditorState::with_selection(typed.doc().clone(), typed.selection());
	input.stored_marks = typed.stored_marks().cloned();
	(typed, input)
}

/// Whether the part of `m` already in the document (all but the typed
/// `text`) is the text right before `rf` (inline atoms read as
/// placeholder text but take one position).
fn matches_document(rf: &ResolvedPos, m: &RuleMatch, text: &str) -> bool {
	let Some(len) = m.text.len().checked_sub(text.len()).filter(|&l| l > 0) else {
		return true;
	};
	let offset = rf.parent_offset();
	let Some(start) = offset.checked_sub(len) else {
		return false;
	};
	m.text
		.get(..len)
		.is_some_and(|want| rf.parent().text_between(start, offset, None, None) == want)
}

/// Runs `f` on the transaction, rolling it back unless `f` returns
/// `Ok(true)` (or always, when dry); a step error is logged and declines.
fn attempt(cx: &mut Cx<'_>, f: impl FnOnce(&mut Transaction) -> Result<bool, StepError>) -> bool {
	let cp = cx.tr.checkpoint();
	let ok = match f(cx.tr) {
		Ok(ok) => ok,
		Err(e) => {
			tracing::warn!("input rule step failed: {e}");
			false
		},
	};
	if !ok || cx.dry {
		cx.tr.rollback(cp);
	}
	ok
}

// ---------------------------------------------------------------------------
// Builders (Tiptap `core/src/inputRules/*`): the handler algorithms.

/// Turns the textblock of the match into `kind` with `attrs`, deleting the
/// match.
pub fn textblock_type_rule(
	cx: &mut Cx<'_>,
	range: Range<usize>,
	kind: NodeType,
	attrs: Option<Attrs>,
) -> bool {
	let doc = cx.doc();
	let rs = doc.resolve(range.start);
	let d = rs.depth();
	if d == 0
		|| !rs
			.node(d - 1)
			.can_replace_with(rs.index(d - 1), rs.index_after(d - 1), kind, None)
	{
		return false;
	}
	attempt(cx, |tr| {
		tr.delete(range.start, range.end)?
			.set_block_type(range.start, range.start, kind, attrs)?;
		Ok(true)
	})
}

/// Deletes the match and wraps its block in `kind` with `attrs`.
///
/// Whatever other wrappers that needs are added, then the result joins a
/// preceding node of the outermost wrapper's type when they can join and
/// `join` (default: always) agrees.
///
/// Tiptap compares the preceding node with the wrapped type itself; here
/// it is compared with the outermost wrapper, which is the same for
/// lists and quotes and lets a to-do item (a list item wrapped in a
/// bullet list) join the list before it.
pub fn wrapping_rule(
	cx: &mut Cx<'_>,
	range: Range<usize>,
	m: &RuleMatch,
	kind: NodeType,
	attrs: Option<Attrs>,
	join: Option<fn(&RuleMatch, &Node) -> bool>,
) -> bool {
	attempt(cx, |tr| {
		tr.delete(range.start, range.end)?;
		let rs = tr.doc().resolve(range.start);
		let Some(block) = rs.block_range(&rs, None) else {
			return Ok(false);
		};
		let Some(wrapping) = find_wrapping(&block, kind, attrs, None) else {
			return Ok(false);
		};
		tr.wrap(&block, &wrapping)?;
		let Some(at) = range.start.checked_sub(1) else {
			return Ok(true);
		};
		let outer = wrapping[0].0;
		let before = tr.doc().resolve(at).node_before();
		if let Some(before) = before
			&& before.kind() == outer
			&& can_join(tr.doc(), at)
			&& join.is_none_or(|p| p(m, &before))
		{
			tr.join(at, 1)?;
		}
		Ok(true)
	})
}

/// Marks the match's last capture group with `mark`, deleting the
/// delimiters around it. Declines when a mark
/// in the range excludes `mark`.
pub fn mark_rule(cx: &mut Cx<'_>, range: Range<usize>, m: &RuleMatch, mark: Mark) -> bool {
	let Some(capture) = m
		.groups
		.last()
		.and_then(Option::as_deref)
		.filter(|c| !c.is_empty())
	else {
		return false;
	};
	let full = m.text.as_str();
	let Some(found) = full.find(capture) else {
		return false;
	};
	let start_spaces = full.find(|c: char| !is_space(c)).unwrap_or(0);
	let text_start = range.start + found;
	let text_end = text_start + capture.len();
	let doc = cx.doc();
	let excluded = core::get_marks_between(range.start, range.end, &doc)
		.into_iter()
		.any(|(other, _, to)| {
			other.kind != mark.kind && other.kind.excludes(mark.kind) && to > text_start
		});
	if excluded {
		return false;
	}
	let kind = mark.kind;
	attempt(cx, |tr| {
		if text_end < range.end {
			tr.delete(text_end, range.end)?;
		}
		if text_start > range.start {
			tr.delete(range.start + start_spaces, text_start)?;
		}
		let mark_end = range.start + start_spaces + capture.len();
		tr.add_mark(range.start + start_spaces, mark_end, mark)?;
		tr.remove_stored_mark_type(kind);
		Ok(true)
	})
}

/// Inserts `node` for the match.
///
/// With a first capture group, `node` replaces that group's text; without,
/// a block `node` goes before the match's textblock (an inline one at the
/// match) and the match is deleted, leaving the caret after it.
///
/// Tiptap also re-inserts the match's last character in the first case:
/// that was for the old flow where the typed text was not in the document
/// yet. Here it always is (rules see the document after the typed
/// transaction), so re-inserting it would duplicate it.
pub fn node_rule(cx: &mut Cx<'_>, range: Range<usize>, m: &RuleMatch, node: Node) -> bool {
	attempt(cx, |tr| {
		let start = range.start;
		let mut end = range.end;
		if let Some(group) = m.group(0).filter(|g| !g.is_empty()) {
			let offset = m.text.rfind(group).unwrap_or(0);
			let mut match_start = start + offset;
			if match_start > end {
				match_start = end;
			} else {
				end = match_start + group.len();
			}
			tr.replace_with(match_start, end, Fragment::from_node(node))?;
		} else if !m.text.is_empty() {
			let insertion_start = if node.is_inline() {
				start
			} else {
				let Some(before) = start.checked_sub(1) else {
					return Ok(false);
				};
				before
			};
			tr.insert(insertion_start, Fragment::from_node(node))?;
			let (from, to) = (tr.mapping().map(start, 1), tr.mapping().map(end, 1));
			tr.delete(from, to)?;
		}
		tr.scroll_into_view();
		Ok(true)
	})
}

/// Replaces the match with `replace`: with a
/// first capture group, only that group's text is replaced (what follows
/// it in the match is kept).
pub fn text_rule(cx: &mut Cx<'_>, range: Range<usize>, m: &RuleMatch, replace: &str) -> bool {
	let mut insert = replace.to_owned();
	let mut start = range.start;
	let end = range.end;
	if let Some(group) = m.group(0).filter(|g| !g.is_empty()) {
		let offset = m.text.rfind(group).unwrap_or(0);
		insert.push_str(m.text.get(offset + group.len()..).unwrap_or_default());
		start += offset;
		if start > end {
			let cut = start - end;
			let kept = offset
				.checked_sub(cut)
				.and_then(|a| m.text.get(a..offset))
				.unwrap_or_default();
			insert.insert_str(0, kept);
			start = end;
		}
	}
	if cx.dry {
		return true;
	}
	cx.tr.insert_text(&insert, Some((start, end)));
	true
}

// ---------------------------------------------------------------------------
// Handlers.

/// `#`…`######` + space: a heading of that level (Tiptap
/// `extension-heading`).
fn heading(cx: &mut Cx<'_>, range: Range<usize>, m: &RuleMatch) -> bool {
	let level = m.group(0).map_or(1, |g| u8::try_from(g.len()).unwrap_or(6));
	textblock_type_rule(cx, range, NodeType::Heading, Some(Attrs::Heading { level, setext: false }))
}

/// `> ` : a quote (Tiptap `extension-blockquote`).
fn blockquote(cx: &mut Cx<'_>, range: Range<usize>, m: &RuleMatch) -> bool {
	wrapping_rule(cx, range, m, NodeType::Blockquote, None, None)
}

/// `> [!KIND] `: a callout of that kind (never joined with a callout
/// before it: each marker starts its own).
fn callout(cx: &mut Cx<'_>, range: Range<usize>, m: &RuleMatch) -> bool {
	let Some(kind) = m.group(0).and_then(callout_kind) else {
		return false;
	};
	wrapping_rule(cx, range, m, NodeType::Callout, Some(Attrs::Callout(kind)), Some(|_, _| false))
}

/// `[!KIND] ` at the start of a quote's first paragraph: the quote becomes
/// a callout of that kind.
fn callout_in_quote(cx: &mut Cx<'_>, range: Range<usize>, m: &RuleMatch) -> bool {
	let Some(kind) = m.group(0).and_then(callout_kind) else {
		return false;
	};
	let doc = cx.doc();
	let rs = doc.resolve(range.start);
	let d = rs.depth();
	if d < 2
		|| rs.node(d - 1).kind() != NodeType::Blockquote
		|| rs.index(d - 1) != 0
		|| range.start != rs.start(d)
	{
		return false;
	}
	let quote = rs.before(d - 1);
	attempt(cx, |tr| {
		tr.delete(range.start, range.end)?.set_node_markup(
			quote,
			Some(NodeType::Callout),
			Some(Attrs::Callout(kind)),
			None,
		)?;
		Ok(true)
	})
}

/// `-`/`+`/`*` + space: a bulleted list with that bullet (Tiptap
/// `extension-list` bullet list).
fn bullet_list(cx: &mut Cx<'_>, range: Range<usize>, m: &RuleMatch) -> bool {
	let bullet = m.group(0).and_then(|g| g.bytes().next()).unwrap_or(b'-');
	let attrs = Attrs::BulletList { bullet, tight: true };
	wrapping_rule(cx, range, m, NodeType::BulletList, Some(attrs), None)
}

/// `N.`/`N)` + space: a numbered list starting at N, joined with a list
/// before it that it continues (Tiptap `extension-list` ordered list).
fn ordered_list(cx: &mut Cx<'_>, range: Range<usize>, m: &RuleMatch) -> bool {
	let (Some(start), Some(delim)) = (ordered_start(m), ordered_delim(m)) else {
		return false;
	};
	let attrs = Attrs::OrderedList { start, delim, tight: true };
	wrapping_rule(cx, range, m, NodeType::OrderedList, Some(attrs), Some(ordered_join))
}

/// The number an ordered-list match starts at.
fn ordered_start(m: &RuleMatch) -> Option<u32> {
	m.group(0)?.parse().ok()
}

/// The delimiter of an ordered-list match.
fn ordered_delim(m: &RuleMatch) -> Option<u8> {
	m.group(1)?.bytes().next()
}

/// The ordered-list join predicate: the list before continues to this
/// number (`node.childCount + node.attrs.start == +match[1]`), and (in
/// place of Tiptap's list-type check) uses the same delimiter, since a
/// different delimiter starts a new Markdown list.
fn ordered_join(m: &RuleMatch, node: &Node) -> bool {
	let (Some(n), Some(d)) = (ordered_start(m), ordered_delim(m)) else {
		return false;
	};
	matches!(node.attrs(), Attrs::OrderedList { start, delim, .. }
		if *delim == d && node.child_count() as u64 + u64::from(*start) == u64::from(n))
}

/// `[ ] `/`[x] `: a to-do (Tiptap `extension-list` task item). At the start
/// of a list item's first paragraph the item gets the box; elsewhere the
/// block is wrapped in a bulleted list item with the box.
fn task_item(cx: &mut Cx<'_>, range: Range<usize>, m: &RuleMatch) -> bool {
	let checked = matches!(m.group(1), Some("x" | "X"));
	let attrs = Attrs::ListItem { checked: Some(checked) };
	let doc = cx.doc();
	let rs = doc.resolve(range.start);
	let d = rs.depth();
	if d >= 2
		&& rs.parent().kind() == NodeType::Paragraph
		&& rs.node(d - 1).kind() == NodeType::ListItem
		&& rs.index(d - 1) == 0
		&& range.start == rs.start(d)
	{
		let item = rs.before(d - 1);
		return attempt(cx, |tr| {
			tr.delete(range.start, range.end)?
				.set_node_attrs(item, attrs)?;
			Ok(true)
		});
	}
	wrapping_rule(cx, range, m, NodeType::ListItem, Some(attrs), None)
}

/// ```` ```lang ```` / `~~~lang` + space or Enter: a code block with that
/// info string (Tiptap `extension-code-block`).
fn code_block(cx: &mut Cx<'_>, range: Range<usize>, m: &RuleMatch) -> bool {
	let fence = if m.text.starts_with('~') {
		Fence::Tilde(3)
	} else {
		Fence::Backtick(3)
	};
	let info: Arc<str> = Arc::from(m.group(0).unwrap_or_default());
	textblock_type_rule(cx, range, NodeType::CodeBlock, Some(Attrs::Code { info, fence }))
}

/// Closing `$$` paragraph matching an earlier opening `$$` paragraph in the
/// same parent (with non-empty plain paragraphs between them): replaces the
/// span with a `MathBlock` and an empty paragraph after it for the caret.
fn math_block(cx: &mut Cx<'_>, range: Range<usize>, _: &RuleMatch) -> bool {
	let doc = cx.doc();
	let rs = doc.resolve(range.start);
	if !alone_in_paragraph(&rs, &range) {
		return false;
	}
	let d = rs.depth();
	let parent = rs.node(d - 1);
	let index = rs.index(d - 1);
	let mut open_idx = None;
	let mut lines = Vec::new();
	for j in (0..index).rev() {
		let child = parent.child(j);
		if child.kind() != NodeType::Paragraph || !child.content().iter().all(Node::is_text) {
			break;
		}
		let text = child.text_content();
		if is_dollar_fence(&text) {
			open_idx = Some(j);
			break;
		}
		if text.trim().is_empty() {
			break;
		}
		lines.push(text);
	}
	let Some(open_idx) = open_idx else {
		return false;
	};
	if lines.is_empty() {
		return false;
	}
	if !parent.can_replace_with(open_idx, index + 1, NodeType::MathBlock, None) {
		return false;
	}
	lines.reverse();
	let tex = lines.join("\n");
	let mut replace_from = rs.start(d - 1);
	for j in 0..open_idx {
		replace_from += parent.child(j).node_size();
	}
	let replace_to = rs.after(d);
	replace_with_math_block(cx, replace_from, replace_to, tex)
}

/// Replaces `replace_from..replace_to` with a `MathBlock` of `tex` and an
/// empty paragraph after it for the caret.
fn replace_with_math_block(
	cx: &mut Cx<'_>,
	replace_from: usize,
	replace_to: usize,
	tex: String,
) -> bool {
	let node = NodeType::MathBlock.create(
		Some(Attrs::Tex(Arc::from(tex))),
		Fragment::empty(),
		MarkSet::none(),
	);
	let next_para = NodeType::Paragraph.create(None, Fragment::empty(), MarkSet::none());
	attempt(cx, |tr| {
		tr.replace_with(replace_from, replace_to, Fragment::from_vec(vec![node, next_para]))?;
		// Caret inside the new paragraph after the math block.
		tr.set_selection(Selection::cursor_at(replace_from + 2));
		tr.scroll_into_view();
		Ok(true)
	})
}

/// `---`, `—-`, `___ `, `*** `: a divider written with that character
/// (Tiptap `extension-horizontal-rule`).
fn horizontal_rule(cx: &mut Cx<'_>, range: Range<usize>, m: &RuleMatch) -> bool {
	let ch = match m.text.as_bytes().first() {
		Some(b'_') => b'_',
		Some(b'*') => b'*',
		_ => b'-',
	};
	let node =
		NodeType::HorizontalRule.create(Some(Attrs::Rule(ch)), Fragment::empty(), MarkSet::none());
	node_rule(cx, range, m, node)
}

/// A paragraph that is a `| a | b |` row + Enter: a table with that header
/// row and one empty body row, the caret in the first body cell. Cells
/// keep their inline content (marks included).
fn table(cx: &mut Cx<'_>, range: Range<usize>, _: &RuleMatch) -> bool {
	let doc = cx.doc();
	let rs = doc.resolve(range.start);
	let d = rs.depth();
	let para = rs.parent();
	if d == 0
		|| para.kind() != NodeType::Paragraph
		|| range.start != rs.start(d)
		|| range.end != rs.end(d)
		|| !rs.node(d - 1).can_replace_with(
			rs.index(d - 1),
			rs.index_after(d - 1),
			NodeType::Table,
			None,
		) {
		return false;
	}
	// One byte per position: text bytes, and a non-space byte per leaf.
	let line = para.text_between(0, para.content().size(), None, Some("\0"));
	let Some(cells) = row_bounds(&line) else {
		return false;
	};
	let none = MarkSet::none;
	let header: Vec<Node> = cells
		.iter()
		.map(|c| NodeType::TableHeader.create(None, para.content().cut(c.start, c.end), none()))
		.collect();
	let body: Vec<Node> = cells
		.iter()
		.map(|_| NodeType::TableCell.create(None, Fragment::empty(), none()))
		.collect();
	let header = NodeType::TableRow.create(None, Fragment::from_vec(header), none());
	let body = NodeType::TableRow.create(None, Fragment::from_vec(body), none());
	// Table, body row and body cell openings.
	let caret_offset = 1 + header.node_size() + 2;
	let aligns: Arc<[Align]> = cells.iter().map(|_| Align::Left).collect();
	let table = NodeType::Table.create(
		Some(Attrs::Table(aligns)),
		Fragment::from_vec(vec![header, body]),
		none(),
	);
	let (from, to) = (rs.before(d), rs.after(d));
	attempt(cx, |tr| {
		tr.replace_with(from, to, Fragment::from_node(table))?;
		tr.set_selection(Selection::cursor_at(from + caret_offset));
		tr.scroll_into_view();
		Ok(true)
	})
}

/// `![alt](src "title")`: an image (Tiptap `extension-image`).
fn image(cx: &mut Cx<'_>, range: Range<usize>, m: &RuleMatch) -> bool {
	let img = Image {
		src:   m.group(2).unwrap_or_default().to_owned(),
		alt:   m.group(1).unwrap_or_default().to_owned(),
		title: m.group(3).map(str::to_owned),
		tag:   None,
	};
	let node =
		NodeType::Image.create(Some(Attrs::Image(Arc::new(img))), Fragment::empty(), MarkSet::none());
	node_rule(cx, range, m, node)
}

/// `**x**`/`__x__`: strong (Tiptap `extension-bold`).
fn strong(cx: &mut Cx<'_>, range: Range<usize>, m: &RuleMatch) -> bool {
	mark_rule(cx, range, m, Mark::new(MarkType::Strong))
}

/// `*x*`/`_x_`: emphasis (Tiptap `extension-italic`).
fn em(cx: &mut Cx<'_>, range: Range<usize>, m: &RuleMatch) -> bool {
	mark_rule(cx, range, m, Mark::new(MarkType::Em))
}

/// `~~x~~`: strikethrough (Tiptap `extension-strike`).
fn strike(cx: &mut Cx<'_>, range: Range<usize>, m: &RuleMatch) -> bool {
	mark_rule(cx, range, m, Mark::new(MarkType::Strike))
}

/// `` `x` ``: inline code (Tiptap `extension-code`).
fn code(cx: &mut Cx<'_>, range: Range<usize>, m: &RuleMatch) -> bool {
	mark_rule(cx, range, m, Mark::new(MarkType::Code))
}

/// Inline math replacing the match on delimiter closure.
fn inline_math(cx: &mut Cx<'_>, range: Range<usize>, m: &RuleMatch) -> bool {
	inline_math_with(cx, range, m, MathInput::default())
}

/// Inline math replacing the match on delimiter closure, or a `MathBlock`
/// when a whole-paragraph display span is configured standalone.
fn inline_math_with(cx: &mut Cx<'_>, range: Range<usize>, m: &RuleMatch, math: MathInput) -> bool {
	let Some(tex) = m.group(0) else {
		return false;
	};
	let display = m.text.starts_with("$$") || m.text.starts_with("\\[");
	if math.standalone_display && display {
		let doc = cx.doc();
		let rs = doc.resolve(range.start);
		if alone_in_paragraph(&rs, &range) {
			let d = rs.depth();
			let parent = rs.node(d - 1);
			let index = rs.index(d - 1);
			if parent.can_replace_with(index, index + 1, NodeType::MathBlock, None)
				&& replace_with_math_block(cx, rs.before(d), rs.after(d), tex.to_owned())
			{
				return true;
			}
		}
	}
	let node = NodeType::InlineMath.create(
		Some(Attrs::Tex(Arc::from(tex))),
		Fragment::empty(),
		MarkSet::none(),
	);
	attempt(cx, |tr| {
		tr.replace_with(range.start, range.end, Fragment::from_node(node))?;
		Ok(true)
	})
}

/// Raw HTML typed whole: HTML, drawn as the views draw it (its markup
/// colored). Typed alone in a paragraph where an HTML block starts, it is
/// that block (the parser reads the line back as one); an `<img>` tag in
/// prose is its image; else html-marked text.
///
/// The `>` of an opening tag also adds its closing tag after the caret,
/// unless one follows ([`needs_closing`] over the paragraph's inline HTML,
/// or over the HTML blocks around it): inline, the caret between the two,
/// typing plain text; as blocks, in an empty paragraph between them.
fn html(cx: &mut Cx<'_>, range: Range<usize>, m: &RuleMatch) -> bool {
	let raw = m.text.as_str();
	let doc = cx.doc();
	let rs = doc.resolve(range.start);
	let d = rs.depth();
	let tag = html_tag(raw);
	if alone_in_paragraph(&rs, &range) && HtmlBlock::start(raw).is_some() {
		return html_block(cx, &rs, range.clone(), raw, tag);
	}
	// An `<img>` tag in prose is its image (the parser reads it back as
	// one), written back as the tag.
	if let Some(img) = Image::from_tag(raw) {
		let node =
			NodeType::Image.create(Some(Attrs::Image(Arc::new(img))), Fragment::empty(), rs.marks());
		return attempt(cx, |tr| {
			tr.replace_with(range.start, range.end, Fragment::from_node(node))?;
			Ok(true)
		});
	}
	let block = rs.parent();
	let at = rs.start(d);
	let closing = tag.filter(|&(kind, name)| {
		let open = open_elements(inline_tags(block, 0..range.start - at), same_tag);
		kind == TagKind::Open
			&& needs_closing(&open, name, inline_tags(block, range.end - at..usize::MAX), same_tag)
	});
	let marks = rs.marks();
	attempt(cx, |tr| {
		tr.add_mark(range.start, range.end, html_mark())?;
		if let Some((_, name)) = closing {
			let close = Node::text_node(format!("</{name}>"), html_mark().add_to_set(&marks));
			tr.insert(range.end, Fragment::from_node(close))?;
		}
		tr.set_selection(Selection::cursor_at(range.end));
		tr.set_stored_marks(Some(marks.clone()));
		Ok(true)
	})
}

/// `</`: the closing tag of the innermost element still open before the
/// caret in its paragraph (inline HTML), or, typed alone in a paragraph,
/// before the paragraph (HTML blocks). When that element's closing tag is
/// the inline HTML right after the caret, the `</` is typed over it: it
/// goes and the caret moves past the closing tag.
fn close_tag(cx: &mut Cx<'_>, range: Range<usize>, _: &RuleMatch) -> bool {
	let doc = cx.doc();
	let rs = doc.resolve(range.start);
	let d = rs.depth();
	let block = rs.parent();
	let at = rs.start(d);
	let open = open_elements(inline_tags(block, 0..range.start - at), same_tag);
	if let Some((name, outer)) = open.split_last() {
		// The closing tag right after the caret: its length.
		let over = inline_tag_spans(block)
			.find(|(span, _)| span.start == range.end - at)
			.filter(|&(_, (kind, tag))| kind == TagKind::Close && same_tag(tag, name))
			.map(|(span, _)| span.len());
		if let Some(len) = over {
			return attempt(cx, |tr| {
				tr.delete(range.start, range.end)?;
				tr.set_selection(Selection::cursor_at(range.start + len));
				Ok(true)
			});
		}
		if !needs_closing(outer, name, inline_tags(block, range.end - at..usize::MAX), same_tag) {
			return false;
		}
		let close = format!("</{name}>");
		let marks = rs.marks();
		let node = Node::text_node(close.as_str(), html_mark().add_to_set(&marks));
		return attempt(cx, |tr| {
			tr.replace_with(range.start, range.end, Fragment::from_node(node))?;
			tr.set_selection(Selection::cursor_at(range.start + close.len()));
			tr.set_stored_marks(Some(marks.clone()));
			Ok(true)
		});
	}
	if !alone_in_paragraph(&rs, &range) {
		return false;
	}
	let parent = rs.node(d - 1);
	let index = rs.index(d - 1);
	let open = open_elements(block_tags(parent, 0..index), same_tag);
	let Some((name, outer)) = open.split_last() else {
		return false;
	};
	if !needs_closing(outer, name, block_tags(parent, index + 1..usize::MAX), same_tag) {
		return false;
	}
	let raw = format!("</{name}>");
	html_block(cx, &rs, range, &raw, html_tag(&raw))
}

/// Turns the paragraph at `rs` (holding only the match, `range`) into the
/// HTML block `raw`, closed after the paragraph when `tag` opens an element
/// that the blocks after it do not close; the caret stays in the (now
/// empty) paragraph.
fn html_block(
	cx: &mut Cx<'_>,
	rs: &ResolvedPos,
	range: Range<usize>,
	raw: &str,
	tag: Option<(TagKind, &str)>,
) -> bool {
	let d = rs.depth();
	let parent = rs.node(d - 1);
	let index = rs.index(d - 1);
	if !parent.can_replace_with(index, rs.index_after(d - 1), NodeType::HtmlBlock, None) {
		return false;
	}
	let closing = tag.filter(|&(kind, name)| {
		let open = open_elements(block_tags(parent, 0..index), same_tag);
		kind == TagKind::Open
			&& needs_closing(&open, name, block_tags(parent, index + 1..usize::MAX), same_tag)
	});
	let (before, after) = (rs.before(d), rs.after(d));
	attempt(cx, |tr| {
		tr.delete(range.start, range.end)?;
		tr.insert(before, Fragment::from_node(html_block_node(raw)))?;
		if let Some((_, name)) = closing {
			let end = tr.mapping().map(after, 1);
			tr.insert(end, Fragment::from_node(html_block_node(&format!("</{name}>"))))?;
		}
		let caret = tr.mapping().map(range.start, 1);
		tr.set_selection(Selection::cursor_at(caret));
		Ok(true)
	})
}

/// Whether the match `range` is all of the paragraph at `rs`.
fn alone_in_paragraph(rs: &ResolvedPos, range: &Range<usize>) -> bool {
	let d = rs.depth();
	d > 0
		&& rs.parent().kind() == NodeType::Paragraph
		&& range.start == rs.start(d)
		&& range.end == rs.end(d)
}

/// The tags of the inline HTML (html-marked text) in the content of `block`
/// starting within `offsets`.
fn inline_tags(block: &Node, offsets: Range<usize>) -> Vec<(TagKind, &str)> {
	inline_tag_spans(block)
		.filter(|(span, _)| offsets.contains(&span.start))
		.map(|(_, tag)| tag)
		.collect()
}

/// Each tag of the inline HTML in the content of `block`: its offsets in
/// the content and the tag. Adjacent tags share a text node.
fn inline_tag_spans(block: &Node) -> impl Iterator<Item = (Range<usize>, (TagKind, &str))> {
	block
		.content()
		.iter_offsets()
		.filter(|(n, ..)| n.marks().has(MarkType::Html))
		.filter_map(|(n, at, _)| Some((n.text()?, at)))
		.flat_map(|(raw, at)| {
			let mut i = 0;
			std::iter::from_fn(move || {
				while i < raw.len() {
					let from = i + raw[i..].find('<')?;
					let len = tag::tag_len(&raw[from..]).unwrap_or(1);
					i = from + len;
					if let Some(tag) = html_tag(&raw[from..from + len]) {
						return Some((at + from..at + from + len, tag));
					}
				}
				None
			})
		})
}

/// The tags of the HTML blocks among the children of `parent` within the
/// child indices `indices` (blocks of one lone tag; others hold no element
/// edge an editor can tell).
fn block_tags(parent: &Node, indices: Range<usize>) -> Vec<(TagKind, &str)> {
	parent
		.content()
		.iter()
		.enumerate()
		.filter(|&(i, n)| n.kind() == NodeType::HtmlBlock && indices.contains(&i))
		.filter_map(|(_, n)| html_tag(n.first_child()?.text()?.trim_end()))
		.collect()
}

/// Whether two tag names name the same HTML element (any case).
const fn same_tag(a: &str, b: &str) -> bool {
	a.eq_ignore_ascii_case(b)
}

/// The mark of inline HTML.
const fn html_mark() -> Mark {
	Mark::new(MarkType::Html)
}

/// An HTML block of `raw`.
fn html_block_node(raw: &str) -> Node {
	let text = Node::text_node(raw, MarkSet::none());
	NodeType::HtmlBlock.create(None, Fragment::from_node(text), MarkSet::none())
}

// ---------------------------------------------------------------------------
// Finders: hand-written regex equivalents. All are anchored at the end of
// the text (`$`); `^` is the start of the text before the caret.

/// JavaScript's `\s`.
const fn is_space(c: char) -> bool {
	c.is_whitespace() || c == '\u{feff}'
}

/// `text` without its last character, when that is `\s`.
fn strip_space(text: &str) -> Option<&str> {
	let (i, c) = text.char_indices().next_back()?;
	is_space(c).then(|| &text[..i])
}

/// `s` without leading `\s*`.
fn trim_space_start(s: &str) -> &str {
	s.trim_start_matches(is_space)
}

/// `^(#{1,6})\s$`.
fn find_heading(text: &str) -> Option<RuleMatch> {
	let hashes = strip_space(text)?;
	((1..=6).contains(&hashes.len()) && hashes.bytes().all(|b| b == b'#'))
		.then(|| RuleMatch::whole(text, vec![Some(hashes.to_owned())]))
}

/// `^\s*>\s$`.
fn find_blockquote(text: &str) -> Option<RuleMatch> {
	(trim_space_start(strip_space(text)?) == ">").then(|| RuleMatch::whole(text, Vec::new()))
}

/// The callout kind a marker name (`NOTE`, `tip`, …) names.
fn callout_kind(name: &str) -> Option<CalloutKind> {
	CalloutKind::from_name(name)
}

/// The kind name of a `[!KIND]` marker that is all of `s`.
fn callout_marker(s: &str) -> Option<&str> {
	let name = s.strip_circumfix("[!", ']')?;
	callout_kind(name).map(|_| name)
}

/// `^\s*>\s*\[!(KIND)\]\s$` (case-insensitive kind).
fn find_callout(text: &str) -> Option<RuleMatch> {
	let rest = trim_space_start(strip_space(text)?).strip_prefix('>')?;
	let name = callout_marker(trim_space_start(rest))?;
	Some(RuleMatch::whole(text, vec![Some(name.to_owned())]))
}

/// `^\[!(KIND)\]\s$` (case-insensitive kind).
fn find_callout_marker(text: &str) -> Option<RuleMatch> {
	let name = callout_marker(strip_space(text)?)?;
	Some(RuleMatch::whole(text, vec![Some(name.to_owned())]))
}

/// `^\s*([-+*])\s$`.
fn find_bullet(text: &str) -> Option<RuleMatch> {
	let bullet = trim_space_start(strip_space(text)?);
	matches!(bullet, "-" | "+" | "*").then(|| RuleMatch::whole(text, vec![Some(bullet.to_owned())]))
}

/// `^(\d+)([.)])\s$`.
fn find_ordered(text: &str) -> Option<RuleMatch> {
	let rest = strip_space(text)?;
	let digits = rest.strip_suffix(['.', ')'])?;
	if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
		return None;
	}
	let delim = &rest[digits.len()..];
	Some(RuleMatch::whole(text, vec![Some(digits.to_owned()), Some(delim.to_owned())]))
}

/// `^\s*(\[([( |xX])?\])\s$`.
fn find_task(text: &str) -> Option<RuleMatch> {
	let checkbox = trim_space_start(strip_space(text)?);
	let inner = checkbox.strip_circumfix('[', ']')?;
	if !matches!(inner, "" | "(" | " " | "x" | "X") {
		return None;
	}
	let mark = (!inner.is_empty()).then(|| inner.to_owned());
	Some(RuleMatch::whole(text, vec![Some(checkbox.to_owned()), mark]))
}

/// `^FENCE([a-z0-9+#-]+)?[\s\n]$`.
fn fenced(text: &str, fence: &str) -> Option<RuleMatch> {
	let lang = strip_space(text)?.strip_prefix(fence)?;
	let valid =
		|b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'+' | b'#' | b'-');
	if !lang.bytes().all(valid) {
		return None;
	}
	let lang = (!lang.is_empty()).then(|| lang.to_owned());
	Some(RuleMatch::whole(text, vec![lang]))
}

/// ```` ^```([a-z0-9+#-]+)?[\s\n]$ ````.
fn find_backtick_fence(text: &str) -> Option<RuleMatch> {
	fenced(text, "```")
}

/// `^~~~([a-z0-9+#-]+)?[\s\n]$`.
fn find_tilde_fence(text: &str) -> Option<RuleMatch> {
	fenced(text, "~~~")
}

/// Whether `text` is a `$$` fence line (up to three leading spaces, then `$$`).
fn is_dollar_fence(text: &str) -> bool {
	let rest = text.trim_start_matches(' ');
	text.len() - rest.len() <= 3 && rest == "$$"
}

/// `^\s{0,3}\$\$`: closing `$$` paragraph matching an earlier opening `$$`
/// paragraph (`math_block` declines when no opening `$$` precedes it).
fn find_math_block(text: &str) -> Option<RuleMatch> {
	is_dollar_fence(text).then(|| RuleMatch::whole(text, Vec::new()))
}

/// `^(?:---|—-|___\s|\*\*\*\s)$`.
fn find_horizontal_rule(text: &str) -> Option<RuleMatch> {
	let rule = matches!(text, "---" | "—-") || matches!(strip_space(text), Some("___" | "***"));
	rule.then(|| RuleMatch::whole(text, Vec::new()))
}

/// The trimmed cell ranges of a table row `| a | b |` (unescaped pipes
/// first and last), when it has a non-empty cell.
fn row_bounds(line: &str) -> Option<Vec<Range<usize>>> {
	let b = line.as_bytes();
	let mut pipes = Vec::new();
	let mut i = 0;
	while i < b.len() {
		match b[i] {
			b'\\' => i += 2,
			b'|' => {
				pipes.push(i);
				i += 1;
			},
			_ => i += 1,
		}
	}
	let lead = line.len() - line.trim_start().len();
	let end = line.trim_end().len();
	let (&first, &last) = (pipes.first()?, pipes.last()?);
	if pipes.len() < 2 || first != lead || last + 1 != end {
		return None;
	}
	let cells: Vec<Range<usize>> = pipes
		.array_windows()
		.map(|&[a, b]| {
			let seg = &line[a + 1..b];
			let s = a + 1 + (seg.len() - seg.trim_start().len());
			let e = (b - (seg.len() - seg.trim_end().len())).max(s);
			s..e
		})
		.collect();
	cells.iter().any(|c| !c.is_empty()).then_some(cells)
}

/// `^\s*\|(cell\|)+\s*\n$`: a table row the paragraph is made of, then
/// Enter. The groups are the trimmed cells.
fn find_table_row(text: &str) -> Option<RuleMatch> {
	let line = text.strip_suffix('\n')?;
	if line.contains('\n') {
		return None;
	}
	let cells = row_bounds(line)?;
	let groups = cells
		.into_iter()
		.map(|c| Some(line[c].to_owned()))
		.collect();
	Some(RuleMatch::whole(text, groups))
}

/// JavaScript's `.`: any character but a line terminator.
const fn is_line_char(c: char) -> bool {
	!matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// Tiptap's image rule,
/// `(?:^|\s)(!\[(.+|:?)]\((\S+)(?:(?:\s+)["'](\S+)["'])?\))$`, with the
/// regex's backtracking order: the leftmost start, then the longest alt.
fn find_image(text: &str) -> Option<RuleMatch> {
	if !text.ends_with(')') {
		return None;
	}
	for (i, _) in text.match_indices("![") {
		if text[..i].chars().next_back().is_some_and(|c| !is_space(c)) {
			continue;
		}
		let s = &text[i + 2..];
		// `.+` greedy (longest alt first), then `:?` (the empty alt is the
		// only one `.+` does not cover).
		let mut ends: Vec<usize> = s
			.match_indices("](")
			.map(|(j, _)| j)
			.filter(|&j| j > 0 && s[..j].chars().all(is_line_char))
			.collect();
		ends.reverse();
		ends.push(0);
		for j in ends {
			if !s[j..].starts_with("](") {
				continue;
			}
			if let Some((src, title)) = image_tail(&s[j + 2..]) {
				let full = text[i..].to_owned();
				let groups = vec![
					Some(full.clone()),
					Some(s[..j].to_owned()),
					Some(src.to_owned()),
					title.map(str::to_owned),
				];
				return Some(RuleMatch { text: full, start: i, groups });
			}
		}
	}
	None
}

/// `(\S+)(?:(?:\s+)["'](\S+)["'])?\)$`: the source and title.
fn image_tail(r: &str) -> Option<(&str, Option<&str>)> {
	let w = r.find(is_space).unwrap_or(r.len());
	if w == r.len() {
		let src = r.strip_suffix(')')?;
		return (!src.is_empty()).then_some((src, None));
	}
	let src = &r[..w];
	if src.is_empty() {
		return None;
	}
	let rest = trim_space_start(&r[w..]).strip_suffix(')')?;
	let title = rest.strip_circumfix(['"', '\''], ['"', '\''])?;
	(!title.is_empty() && !title.contains(is_space)).then_some((src, Some(title)))
}

/// Where a run of `delim` closes the text, with the content before it (a
/// run without `delim`'s character) and an opening `delim` before that
/// whose preceding character passes `open_ok` (the regexes' lookbehind
/// prefix). `blank_ok`: the content may be all whitespace (the
/// `(?!\s+delim)` lookahead absent). Returns the opener's offset and the
/// content.
fn delimited<'t>(
	text: &'t str,
	delim: &str,
	open_ok: fn(Option<char>) -> bool,
	blank_ok: bool,
) -> Option<(usize, &'t str)> {
	let ban = delim.chars().next()?;
	let body = text.strip_suffix(delim)?;
	let content_start = body.rfind(ban).map_or_default(|i| i + ban.len_utf8());
	let content = &body[content_start..];
	if content.is_empty() || !blank_ok && content.chars().all(is_space) {
		return None;
	}
	let open = content_start.checked_sub(delim.len())?;
	if body.get(open..content_start)? != delim || !open_ok(body[..open].chars().next_back()) {
		return None;
	}
	Some((open, content))
}

/// `(?:^|\s)`: start of text or whitespace before.
fn space_before(c: Option<char>) -> bool {
	c.is_none_or(is_space)
}

/// A mark rule's match: `(?:^|\s)(D(?!\s+D)([^D]+)D(?!\s+D))$`.
fn mark_match(text: &str, delim: &str) -> Option<RuleMatch> {
	let (open, content) = delimited(text, delim, space_before, false)?;
	let full = text[open..].to_owned();
	let groups = vec![Some(full.clone()), Some(content.to_owned())];
	Some(RuleMatch { text: full, start: open, groups })
}

/// `**x**` (Tiptap bold `starInputRegex`).
fn find_bold_star(text: &str) -> Option<RuleMatch> {
	mark_match(text, "**")
}

/// `__x__` (Tiptap bold `underscoreInputRegex`).
fn find_bold_underscore(text: &str) -> Option<RuleMatch> {
	mark_match(text, "__")
}

/// `*x*` (Tiptap italic `starInputRegex`).
fn find_italic_star(text: &str) -> Option<RuleMatch> {
	mark_match(text, "*")
}

/// `_x_` (Tiptap italic `underscoreInputRegex`).
fn find_italic_underscore(text: &str) -> Option<RuleMatch> {
	mark_match(text, "_")
}

/// `~~x~~` (Tiptap strike `inputRegex`).
fn find_strike(text: &str) -> Option<RuleMatch> {
	mark_match(text, "~~")
}

/// `` `([^`]+)`(?!`)$ `` with no backtick before the opener (Tiptap code
/// `inputRegexMatch`, which replaced the regex's `` (^|[^`]) `` prefix so
/// the preceding character is not part of the match). Group 1 is the
/// content.
fn find_code(text: &str) -> Option<RuleMatch> {
	let (open, content) = delimited(text, "`", |c| c != Some('`'), true)?;
	let groups = vec![Some(content.to_owned())];
	Some(RuleMatch { text: text[open..].to_owned(), start: open, groups })
}

/// A tag (`<name …>`, `</name>`) or a comment typed whole: it ends at the
/// text's end and starts at one of the last `<`s.
fn find_html(text: &str) -> Option<RuleMatch> {
	if !text.ends_with('>') {
		return None;
	}
	text.match_indices('<').rev().take(16).find_map(|(lt, _)| {
		let raw = &text[lt..];
		let whole = if raw.starts_with("<!--") {
			tag::comment_len(raw) == Some(raw.len())
		} else {
			tag::tag_len(raw) == Some(raw.len()) && !tag::reread_inline(tag::tag_name(raw))
		};
		whole.then(|| RuleMatch { text: raw.to_owned(), start: lt, groups: Vec::new() })
	})
}

/// `</` just typed.
fn find_close_tag(text: &str) -> Option<RuleMatch> {
	text.ends_with("</").then(|| RuleMatch {
		text:   "</".to_owned(),
		start:  text.len() - 2,
		groups: Vec::new(),
	})
}

/// Whether `text` ends with a delimiter closure that can trigger a math
/// input rule.
fn ends_with_math_closer(text: &str) -> bool {
	text.ends_with('$') || text.ends_with("\\)") || text.ends_with("\\]")
}

/// Offset past the closing run of `len` backticks matching an opener whose
/// body starts at `from`.
fn closing_backticks(s: &str, from: usize, len: usize) -> Option<usize> {
	let b = s.as_bytes();
	let mut i = from;
	while i < b.len() {
		if b[i] == b'`' {
			let run = b[i..].iter().take_while(|&&c| c == b'`').count();
			if run == len {
				return Some(i + run);
			}
			i += run;
		} else {
			i += 1;
		}
	}
	None
}

/// A math span closing the text under the default [`MathInput`] (only
/// `$$…$$`). Group 1 is the trimmed TeX.
fn find_inline_math(text: &str) -> Option<RuleMatch> {
	find_inline_math_with(text, "", MathInput::default())
}

/// A math span closing the text, using the Markdown parser's delimiter
/// grammar for the delimiters `math` enables. `after` is the document text
/// right after the caret (after the replaced selection), so the delimiter
/// checks see the closer's right-hand context. Group 1 is the trimmed TeX.
fn find_inline_math_with(text: &str, after: &str, math: MathInput) -> Option<RuleMatch> {
	if !math.enabled || !ends_with_math_closer(text) {
		return None;
	}
	let joined;
	let s: &str = if after.is_empty() {
		text
	} else {
		joined = format!("{text}{after}");
		&joined
	};
	let b = text.as_bytes();
	let mut i = 0;
	let mut tick_open = false;
	while i < b.len() {
		let (width, closer, double_dollar) = match b[i] {
			// The second dollar of an escaped pair is not an opener.
			b'$' if i == 0 || b[i - 1] != b'$' => {
				let double_dollar = b.get(i + 1) == Some(&b'$');
				let allowed = if double_dollar {
					math.double_dollar
				} else {
					math.single_dollar
				};
				if !allowed {
					// Skip both bytes of a disabled `$$`, never re-reading its
					// second dollar as a single opener.
					i += if double_dollar { 2 } else { 1 };
					continue;
				}
				if double_dollar {
					(2, "$$", true)
				} else {
					(1, "$", false)
				}
			},
			b'\\' if matches!(b.get(i + 1), Some(b'(' | b'[')) => {
				let (allowed, closer) = if b[i + 1] == b'(' {
					(math.backslash_parens, "\\)")
				} else {
					(math.backslash_brackets, "\\]")
				};
				if !allowed {
					i += 2;
					continue;
				}
				(2, closer, false)
			},
			b'\\' => {
				i += 2;
				continue;
			},
			b'`' => {
				let run = b[i..].iter().take_while(|&&c| c == b'`').count();
				if let Some(next) = closing_backticks(s, i + run, run) {
					i = next;
				} else {
					// An unmatched backtick may be a code span still being
					// typed: single-dollar and backslash math inside it stay
					// literal. A double-dollar span keeps the legacy behavior
					// after a literal backtick.
					tick_open = true;
					i += run;
				}
				continue;
			},
			_ => {
				i += 1;
				continue;
			},
		};
		if let Some(span) = Math::On.span(s, i) {
			if span.end == text.len() && !(tick_open && !double_dollar) {
				let tex = s[span.body.clone()].trim();
				if !tex.is_empty() {
					return Some(RuleMatch {
						text:   text[i..].to_owned(),
						start:  i,
						groups: vec![Some(tex.to_owned())],
					});
				}
			}
			i = span.end;
		} else if width == 1 {
			// A lone dollar may be ordinary prose or currency.
			i += 1;
		} else if let Some(close) = closer_at(s, closer, i + width) {
			// A refused span's closing delimiter is not a new opener.
			i = close + closer.len();
		} else {
			// An unfinished multi-character span takes precedence over
			// delimiters typed inside it until its closer arrives.
			return None;
		}
	}
	None
}
