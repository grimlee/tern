//! Input rule tests: Tiptap's `core/src/InputRule.test.ts` and extension
//! finder tests, plus every Markdown shortcut the editor supports, typed
//! character by character.

use std::sync::Arc;

use super::*;
use crate::edit::{
	builder::{
		Built, block, blockquote, callout, code, doc_, em, h, h1, html as ih, html_block as hb, img,
		img_of, img_tag, inline_math, leaf, li, math_block, ol, p, pre, pre_info, strike, strong,
		task, td, th, tr, ul,
	},
	commands::{self, core},
};

/// A state for `doc`: the caret at `<a>`, else at the end.
fn state(doc: &Built) -> EditorState {
	let sel = doc
		.try_tag("a")
		.map_or_else(|| Selection::at_end(doc.node()), Selection::cursor_at);
	EditorState::with_selection(doc.node().clone(), sel)
}

/// Types `s` as one text input at the selection, as the view does: a rule
/// run (typed text, then the rule) or plain insertion. Returns the new
/// state and whether a rule ran.
fn input(state: &EditorState, s: &str) -> (EditorState, bool) {
	input_with(state, s, MathInput::default())
}

/// [`input`] with math input settings `math`.
fn input_with(state: &EditorState, s: &str, math: MathInput) -> (EditorState, bool) {
	let (from, to) = (state.selection.from(), state.selection.to());
	if let Some(run) = handle_text_input(state, from, to, s, math) {
		let typed = run.typed.expect("typed text has a transaction");
		return (state.apply(typed).apply(run.rule), true);
	}
	let mut tr = state.tr();
	tr.insert_text(s, Some((from, to)));
	(state.apply(tr), false)
}

/// Types `text` character by character.
fn type_text(state: EditorState, text: &str) -> EditorState {
	type_text_with(state, text, MathInput::default())
}

/// [`type_text`] with math input settings `math`.
fn type_text_with(mut state: EditorState, text: &str, math: MathInput) -> EditorState {
	for c in text.chars() {
		state = input_with(&state, c.encode_utf8(&mut [0; 4]), math).0;
	}
	state
}

/// Presses Enter, which a rule must handle.
fn enter(state: &EditorState) -> EditorState {
	enter_with(state, MathInput::default())
}

/// [`enter`] with math input settings `math`.
fn enter_with(state: &EditorState, math: MathInput) -> EditorState {
	let run = handle_enter(state, math).expect("a rule handles Enter");
	assert!(run.typed.is_none(), "Enter inserts nothing");
	state.apply(run.rule)
}

/// Asserts `state` shows `want` (and its `<a>` caret, when tagged).
fn assert_state(state: &EditorState, want: &Built) {
	assert_eq!(state.doc, *want.node());
	if let Some(a) = want.try_tag("a") {
		assert_eq!(state.selection, Selection::cursor_at(a), "caret in {:?}", state.doc);
	}
}

/// Types `text` into `doc` and checks the result is `want`.
fn check(doc: &Built, text: &str, want: &Built) -> EditorState {
	check_with(doc, text, want, MathInput::default())
}

/// [`check`] with math input settings `math`.
fn check_with(doc: &Built, text: &str, want: &Built, math: MathInput) -> EditorState {
	let s = type_text_with(state(doc), text, math);
	assert_state(&s, want);
	s
}

/// Undoes the last input rule (Backspace right after it).
fn undo(state: &EditorState) -> EditorState {
	let tr = commands::run(state, core::undo_input_rule, None).expect("an input rule to undo");
	state.apply(tr)
}

/// A bulleted list with `bullet`.
fn ul_of(bullet: u8, items: Vec<Built>) -> Built {
	let attrs = Attrs::BulletList { bullet, tight: true };
	block(NodeType::BulletList, Some(attrs), items.into_iter().map(Into::into).collect())
}

/// A numbered list starting at `start` with `delim`.
fn ol_of(start: u32, delim: u8, items: Vec<Built>) -> Built {
	let attrs = Attrs::OrderedList { start, delim, tight: true };
	block(NodeType::OrderedList, Some(attrs), items.into_iter().map(Into::into).collect())
}

/// A code block with `info` and `fence`, holding `text`.
fn pre_of(info: &str, fence: Fence, text: &str) -> Built {
	let attrs = Attrs::Code { info: info.into(), fence };
	block(NodeType::CodeBlock, Some(attrs), vec![text.into()])
}

/// A divider written with `ch`.
fn hr_of(ch: u8) -> Built {
	leaf(NodeType::HorizontalRule, Some(Attrs::Rule(ch)))
}

/// A table with `cols` unaligned columns.
fn table_of(cols: usize, rows: Vec<Built>) -> Built {
	let aligns: Arc<[Align]> = std::iter::repeat_n(Align::Left, cols).collect();
	block(NodeType::Table, Some(Attrs::Table(aligns)), rows.into_iter().map(Into::into).collect())
}

/// Every callout kind with its marker name.
const KINDS: [(CalloutKind, &str); 5] = [
	(CalloutKind::Note, "NOTE"),
	(CalloutKind::Tip, "TIP"),
	(CalloutKind::Important, "IMPORTANT"),
	(CalloutKind::Warning, "WARNING"),
	(CalloutKind::Caution, "CAUTION"),
];

// ---------------------------------------------------------------------------
// The rule flow.

#[test]
fn heading_rule_then_undo_restores_the_typed_text() {
	let s = check(&doc_![p!["<a>"]], "# ", &doc_![h1!["<a>"]]);
	assert!(s.rule_undo.is_some());
	let s = undo(&s);
	assert_eq!(s.doc, *doc_![p!["# "]].node());
	assert_eq!(s.selection, Selection::cursor_at(3));
}

#[test]
fn rule_transaction_carries_history_and_undo_meta() {
	let st = state(&doc_![p!["#<a>"]]);
	let run =
		handle_text_input(&st, 2, 2, " ", MathInput::default()).expect("the heading rule applies");
	let typed = run.typed.as_ref().expect("typed text");
	assert_eq!(*typed.doc(), *doc_![p!["# "]].node());
	assert!(typed.meta.input_rule.is_none() && !typed.meta.from_input_rule);
	assert_eq!(*run.rule.before(), *typed.doc());
	assert_eq!(*run.rule.doc(), *doc_![h1![]].node());
	assert!(run.rule.meta.close_history);
	assert!(run.rule.meta.from_input_rule);
	let record = run.rule.meta.input_rule.as_ref().expect("an undo record");
	assert_eq!((record.from, record.to, record.text.as_str()), (2, 3, " "));
	assert_eq!(record.transform.steps().len(), run.rule.steps().len());
}

#[test]
fn no_match_runs_nothing() {
	let st = state(&doc_![p!["ab<a>"]]);
	assert!(handle_text_input(&st, 3, 3, "c", MathInput::default()).is_none());
	assert!(handle_enter(&st, MathInput::default()).is_none());
	assert!(handle_composition_end(&st, MathInput::default()).is_none());
}

#[test]
fn composition_end_runs_rules_on_the_composed_text() {
	let st = state(&doc_![p!["**a**<a>"]]);
	let run = handle_composition_end(&st, MathInput::default()).expect("the bold rule applies");
	assert!(run.typed.is_none());
	let record = run.rule.meta.input_rule.as_ref().expect("undoable");
	assert_eq!((record.from, record.to, record.text.as_str()), (6, 6, ""));
	assert_eq!(st.apply(run.rule).doc, *doc_![p![strong!["a"]]].node());
}

#[test]
fn no_rules_in_code_blocks() {
	let st = state(&doc_![pre!["<a>"]]);
	let (st, ran) = input(&st, "#");
	assert!(!ran);
	let (st, ran) = input(&st, " ");
	assert!(!ran);
	assert_eq!(st.doc, *doc_![pre!["# "]].node());
	check(&doc_![pre!["<a>"]], "**a**", &doc_![pre!["**a**<a>"]]);
	check(&doc_![pre!["<a>"]], "```rust ", &doc_![pre!["```rust <a>"]]);
}

#[test]
fn no_rules_next_to_code_marks() {
	let st = state(&doc_![p![code!["a<a>"]]]);
	let st = type_text(st, "*b");
	let (st, ran) = input(&st, "*");
	assert!(!ran);
	assert_eq!(st.doc, *doc_![p![code!["a*b*"]]].node());
}

// ---------------------------------------------------------------------------
// Tiptap `core/src/InputRule.test.ts`: matches spanning inline atoms.

#[test]
fn match_spanning_an_inline_atom_does_not_apply() {
	for doc in [
		doc_![p!["`a", img()]],
		doc_![p!["`a", img(), img(), img()]],
		doc_![p!["hello world `a", img()]],
		doc_![p!["hello `a", inline_math("m")]],
	] {
		let st = state(&doc);
		let at = st.selection.head();
		assert!(
			handle_text_input(&st, at, at, "`", MathInput::default()).is_none(),
			"{:?}",
			doc.node()
		);
	}
}

#[test]
fn match_spanning_an_inline_atom_leaves_text_alone() {
	let (st, ran) = input(&state(&doc_![p!["hello world `a", img()]]), "`");
	assert!(!ran);
	assert_eq!(st.doc, *doc_![p!["hello world `a", img(), "`"]].node());
}

#[test]
fn rules_still_apply_to_plain_text() {
	check(&doc_![p!["some `code"]], "`", &doc_![p!["some ", code!["code<a>"]]]);
}

#[test]
fn rules_apply_when_an_atom_precedes_the_match() {
	check(&doc_![p![img(), "x `code"]], "`", &doc_![p![img(), "x ", code!["code<a>"]]]);
}

// ---------------------------------------------------------------------------
// Blocks.

#[test]
fn every_heading_level() {
	for level in 1..=6u8 {
		let hashes = "#".repeat(usize::from(level));
		check(&doc_![p!["<a>"]], &format!("{hashes} "), &doc_![h!(level; "<a>")]);
	}
	check(&doc_![p!["<a>"]], "####### ", &doc_![p!["####### <a>"]]);
	check(&doc_![p!["x<a>"]], "# ", &doc_![p!["x# <a>"]]);
}

#[test]
fn heading_not_where_it_cannot_go() {
	check(&doc_![ul![li![p!["<a>"]]]], "# ", &doc_![ul![li![p!["# <a>"]]]]);
}

#[test]
fn bullets_record_their_character() {
	for bullet in *b"-*+" {
		let want = doc_![ul_of(bullet, vec![li![p!["<a>"]]])];
		check(&doc_![p!["<a>"]], &format!("{} ", char::from(bullet)), &want);
	}
	check(&doc_![p!["<a>"]], "  - ", &doc_![ul![li![p!["<a>"]]]]);
}

#[test]
fn bullet_joins_the_list_before() {
	check(&doc_![ul![li![p!["a"]]], p!["<a>"]], "- ", &doc_![ul![li![p!["a"]], li![p!["<a>"]]]]);
}

#[test]
fn numbered_lists() {
	check(&doc_![p!["<a>"]], "1. ", &doc_![ol![li![p!["<a>"]]]]);
	check(&doc_![p!["<a>"]], "1) ", &doc_![ol_of(1, b')', vec![li![p!["<a>"]]])]);
	check(&doc_![p!["<a>"]], "3. ", &doc_![ol_of(3, b'.', vec![li![p!["<a>"]]])]);
	check(&doc_![p!["<a>"]], "1.", &doc_![p!["1.<a>"]]);
}

#[test]
fn numbered_list_joins_only_the_list_it_continues() {
	check(&doc_![ol![li![p!["a"]]], p!["<a>"]], "2. ", &doc_![ol![li![p!["a"]], li![p!["<a>"]]]]);
	check(&doc_![ol![li![p!["a"]]], p!["<a>"]], "5. ", &doc_![
		ol![li![p!["a"]]],
		ol_of(5, b'.', vec![li![p!["<a>"]]])
	]);
	check(&doc_![ol![li![p!["a"]]], p!["<a>"]], "2) ", &doc_![
		ol![li![p!["a"]]],
		ol_of(2, b')', vec![li![p!["<a>"]]])
	]);
}

#[test]
fn quote() {
	check(&doc_![p!["<a>"]], "> ", &doc_![blockquote![p!["<a>"]]]);
	check(&doc_![p!["<a>"]], " > ", &doc_![blockquote![p!["<a>"]]]);
}

#[test]
fn every_callout() {
	for (kind, name) in KINDS {
		let want = doc_![callout!(kind; p!["<a>"])];
		check(&doc_![p!["<a>"]], &format!("> [!{name}] "), &want);
		check(&doc_![p!["<a>"]], &format!("> [!{}] ", name.to_lowercase()), &want);
		check(&doc_![p!["<a>"]], &format!(">[!{name}] "), &want);
	}
}

#[test]
fn callout_marker_in_a_quote() {
	check(&doc_![blockquote![p!["<a>"], p!["b"]]], "[!warning] ", &doc_![
		callout!(CalloutKind::Warning; p!["<a>"], p!["b"])
	]);
	// Only at the start of the quote's first paragraph.
	check(&doc_![blockquote![p!["a"], p!["<a>"]]], "[!NOTE] ", &doc_![blockquote![p!["a"], p![
		"[!NOTE] <a>"
	]]]);
	check(&doc_![p!["<a>"]], "[!NOTE] ", &doc_![p!["[!NOTE] <a>"]]);
	check(&doc_![p!["<a>"]], "> [!OTHER] ", &doc_![blockquote![p!["[!OTHER] <a>"]]]);
}

#[test]
fn warning_callout_then_undo() {
	let s =
		check(&doc_![p!["<a>"]], "> [!WARNING] ", &doc_![callout!(CalloutKind::Warning; p!["<a>"])]);
	let s = undo(&s);
	assert_eq!(s.doc, *doc_![blockquote![p!["[!WARNING] "]]].node());
}

#[test]
fn todo_items() {
	check(&doc_![p!["<a>"]], "- [ ] ", &doc_![ul![task!(false; p!["<a>"])]]);
	check(&doc_![p!["<a>"]], "- [x] ", &doc_![ul![task!(true; p!["<a>"])]]);
	check(&doc_![p!["<a>"]], "[ ] ", &doc_![ul![task!(false; p!["<a>"])]]);
	check(&doc_![p!["<a>"]], "[X] ", &doc_![ul![task!(true; p!["<a>"])]]);
	check(&doc_![p!["<a>"]], "[] ", &doc_![ul![task!(false; p!["<a>"])]]);
}

#[test]
fn checkbox_in_a_list_item_sets_its_box() {
	check(&doc_![ul![li![p!["<a>"]]]], "[x] ", &doc_![ul![task!(true; p!["<a>"])]]);
	check(&doc_![ol![li![p!["<a>"]]]], "[ ] ", &doc_![ol![task!(false; p!["<a>"])]]);
	check(&doc_![ul![task!(false; p!["<a>"])]], "[x] ", &doc_![ul![task!(true; p!["<a>"])]]);
}

#[test]
fn todo_joins_the_list_before() {
	check(&doc_![ul![task!(false; p!["a"])], p!["<a>"]], "[ ] ", &doc_![ul![
		task!(false; p!["a"]),
		task!(false; p!["<a>"])
	]]);
}

#[test]
fn todo_undo_restores_the_checkbox_text() {
	let s = check(&doc_![p!["<a>"]], "- [ ] ", &doc_![ul![task!(false; p!["<a>"])]]);
	let s = undo(&s);
	assert_eq!(s.doc, *doc_![ul![li![p!["[ ] "]]]].node());
}

#[test]
fn code_block_on_enter() {
	let s = type_text(state(&doc_![p!["<a>"]]), "```rust");
	assert_state(&s, &doc_![p!["```rust<a>"]]);
	assert_state(&enter(&s), &doc_![pre_info!("rust"; "<a>")]);
}

#[test]
fn code_block_on_space() {
	check(&doc_![p!["<a>"]], "``` ", &doc_![pre_info!(""; "<a>")]);
	check(&doc_![p!["<a>"]], "```c++ ", &doc_![pre_info!("c++"; "<a>")]);
	check(&doc_![p!["<a>"]], "```Rust ", &doc_![p!["```Rust <a>"]]);
}

#[test]
fn tilde_code_block() {
	check(&doc_![p!["<a>"]], "~~~ ", &doc_![pre_of("", Fence::Tilde(3), "<a>")]);
	let s = type_text(state(&doc_![p!["<a>"]]), "~~~py");
	assert_state(&enter(&s), &doc_![pre_of("py", Fence::Tilde(3), "<a>")]);
}

#[test]
fn math_block_rule() {
	// Opening `$$` + space or Enter stays plain text until closed.
	let s = type_text(state(&doc_![p!["<a>"]]), "$$");
	assert!(
		handle_enter(&s, MathInput::default()).is_none(),
		"opening $$ + Enter does not convert prematurely"
	);
	check(&doc_![p!["<a>"]], "$$ ", &doc_![p!["$$ <a>"]]);
	// Closing `$$` paragraph matching an earlier `$$` paragraph converts on
	// closure.
	let s = check(&doc_![p!["$$"], p!["x^2"], p!["y^2"], p!["<a>"]], "$$", &doc_![
		math_block("x^2\ny^2"),
		p!["<a>"]
	]);
	// Backspace right after undoes the conversion back to the typed text.
	let s = undo(&s);
	assert_eq!(s.doc, *doc_![p!["$$"], p!["x^2"], p!["y^2"], p!["$$"]].node());
	// Empty `$$` followed by `$$` does not convert.
	check(&doc_![p!["$$"], p!["<a>"]], "$$", &doc_![p!["$$"], p!["$$<a>"]]);
}

#[test]
fn dividers() {
	check(&doc_![p!["<a>"]], "---", &doc_![hr_of(b'-'), p!["<a>"]]);
	check(&doc_![p!["<a>"]], "—-", &doc_![hr_of(b'-'), p!["<a>"]]);
	check(&doc_![p!["<a>"]], "*** ", &doc_![hr_of(b'*'), p!["<a>"]]);
	check(&doc_![p!["<a>"]], "___ ", &doc_![hr_of(b'_'), p!["<a>"]]);
	check(&doc_![p!["a"], p!["<a>"]], "---", &doc_![p!["a"], hr_of(b'-'), p!["<a>"]]);
}

#[test]
fn table_from_a_row() {
	let s = state(&doc_![p!["| a | b |<a>"]]);
	let want = doc_![table_of(2, vec![tr![th!["a"], th!["b"]], tr![td!["<a>"], td![]]])];
	assert_state(&enter(&s), &want);
}

#[test]
fn table_keeps_cell_marks() {
	let s = state(&doc_![p!["|", strong!["a"], "|  b |<a>"]]);
	let want = doc_![table_of(2, vec![tr![th![strong!["a"]], th!["b"]], tr![td!["<a>"], td![]]])];
	assert_state(&enter(&s), &want);
}

#[test]
fn not_a_table_row() {
	for doc in [doc_![p!["| a | b<a>"]], doc_![p!["a | b |<a>"]], doc_![p!["| |<a>"]], doc_![p![
		"| a |<a>b"
	]]] {
		assert!(handle_enter(&state(&doc), MathInput::default()).is_none(), "{:?}", doc.node());
	}
}

#[test]
fn images() {
	let titled = leaf(
		NodeType::Image,
		Some(Attrs::Image(Arc::new(Image {
			src:   "src.png".into(),
			alt:   "alt".into(),
			title: Some("Title".into()),
			tag:   None,
		}))),
	);
	check(&doc_![p!["<a>"]], "![alt](src.png \"Title\")", &doc_![p![titled, "<a>"]]);
	check(&doc_![p!["<a>"]], "![a](b.png)", &doc_![p![img_of("b.png", "a"), "<a>"]]);
	check(&doc_![p!["x <a>"]], "![a](b.png)", &doc_![p!["x ", img_of("b.png", "a"), "<a>"]]);
	check(&doc_![p!["x<a>"]], "![a](b.png)", &doc_![p!["x![a](b.png)<a>"]]);
}

// ---------------------------------------------------------------------------
// Marks.

#[test]
fn bold() {
	check(&doc_![p!["<a>"]], "**a**", &doc_![p![strong!["a<a>"]]]);
	check(&doc_![p!["<a>"]], "__a__", &doc_![p![strong!["a<a>"]]]);
	check(&doc_![p!["say <a>"]], "**it**", &doc_![p!["say ", strong!["it<a>"]]]);
	check(&doc_![p!["a<a>"]], "**b**", &doc_![p!["a**b**<a>"]]);
}

#[test]
fn bold_does_not_continue_after_the_rule() {
	check(&doc_![p!["<a>"]], "**a**b", &doc_![p![strong!["a"], "b<a>"]]);
}

#[test]
fn bold_then_undo() {
	let s = check(&doc_![p!["<a>"]], "**a**", &doc_![p![strong!["a<a>"]]]);
	let s = undo(&s);
	assert_eq!(s.doc, *doc_![p!["**a**"]].node());
}

#[test]
fn italic_strike_code() {
	check(&doc_![p!["<a>"]], "*x*", &doc_![p![em!["x<a>"]]]);
	check(&doc_![p!["<a>"]], "_x_", &doc_![p![em!["x<a>"]]]);
	check(&doc_![p!["<a>"]], "~~x~~", &doc_![p![strike!["x<a>"]]]);
	check(&doc_![p!["<a>"]], "`x`", &doc_![p![code!["x<a>"]]]);
	check(&doc_![p!["<a>"]], "a`x`", &doc_![p!["a", code!["x<a>"]]]);
	check(&doc_![p!["<a>"]], "snake_case_", &doc_![p!["snake_case_<a>"]]);
	check(&doc_![p!["a<a>"]], " * *", &doc_![p!["a * *<a>"]]);
}

#[test]
fn inline_math_rule() {
	let math = MathInput {
		single_dollar: true,
		double_dollar: true,
		backslash_parens: true,
		backslash_brackets: true,
		..MathInput::default()
	};
	check_with(&doc_![p!["<a>"]], "$$x$$", &doc_![p![inline_math("x"), "<a>"]], math);
	check_with(&doc_![p!["<a>"]], "a $$x^2$$", &doc_![p!["a ", inline_math("x^2"), "<a>"]], math);
	check_with(
		&doc_![p!["<a>"]],
		"a $$ O(n^2) $$",
		&doc_![p!["a ", inline_math("O(n^2)"), "<a>"]],
		math,
	);
	check_with(&doc_![p!["<a>"]], "$x$", &doc_![p![inline_math("x"), "<a>"]], math);
	check_with(
		&doc_![p!["<a>"]],
		r"a \(\frac{1}{2}\)",
		&doc_![p!["a ", inline_math(r"\frac{1}{2}"), "<a>"]],
		math,
	);
	check_with(&doc_![p!["<a>"]], r"a \[x^2\]", &doc_![p!["a ", inline_math("x^2"), "<a>"]], math);
	check_with(
		&doc_![p!["<a>"]],
		"$x_i$ + $y_i$",
		&doc_![p![inline_math("x_i"), " + ", inline_math("y_i"), "<a>"]],
		math,
	);
	// Unclosed and escaped delimiters and ordinary prices stay literal.
	check_with(&doc_![p!["<a>"]], "$$x$", &doc_![p!["$$x$<a>"]], math);
	check_with(&doc_![p!["<a>"]], "$5 and $", &doc_![p!["$5 and $<a>"]], math);
	check_with(&doc_![p!["<a>"]], "\\$$x$$", &doc_![p!["\\$$x$$<a>"]], math);
	check_with(&doc_![p!["<a>"]], "$5 and $10", &doc_![p!["$5 and $10<a>"]], math);
	check_with(&doc_![p!["<a>"]], r"\$x$", &doc_![p![r"\$x$<a>"]], math);
	check_with(&doc_![p!["<a>"]], r"\\(x\)", &doc_![p![r"\\(x\)<a>"]], math);
	check_with(&doc_![p!["<a>"]], r"\( \)", &doc_![p![r"\( \)<a>"]], math);
	check_with(&doc_![p!["<a>"]], "`$x$`", &doc_![p![code!["$x$"], "<a>"]], math);
}

#[test]
fn literal_backtick_and_code_spans_around_inline_math() {
	// A literal backtick already in the paragraph (an escaped `\`` in the
	// source) does not disable the default `$$…$$` conversion.
	check(&doc_![p!["`<a>"]], "$$x$$", &doc_![p!["`", inline_math("x"), "<a>"]]);
	// Math after a closed code span still converts.
	let math = MathInput::default();
	let m = find_inline_math_with("`$$x$$` $$y$$", "", math).expect("math after the code span");
	assert_eq!((m.start, m.text.as_str()), (8, "$$y$$"));
	// A code span still takes precedence over math inside it while typing.
	let single = MathInput { single_dollar: true, ..MathInput::default() };
	assert!(find_inline_math_with("`$x$", "", single).is_none());
}

#[test]
fn mixed_delimiters_keep_the_outer_double_dollar_formula() {
	let math = MathInput { single_dollar: true, backslash_parens: true, ..MathInput::default() };
	check_with(
		&doc_![p!["<a>"]],
		r"$$\text{for $x$}$$",
		&doc_![p![inline_math(r"\text{for $x$}"), "<a>"]],
		math,
	);
	check_with(
		&doc_![p!["<a>"]],
		r"Price $5, \(x\)",
		&doc_![p!["Price $5, ", inline_math("x"), "<a>"]],
		math,
	);
	check_with(
		&doc_![p!["<a>"]],
		"$$so on$$ and $x$",
		&doc_![p!["$$so on$$ and ", inline_math("x"), "<a>"]],
		math,
	);
	check(&doc_![p!["<a>"]], "$$so on$$ and $$x$$", &doc_![p![
		"$$so on$$ and ",
		inline_math("x"),
		"<a>"
	]]);
}

#[test]
fn single_dollar_closer_checks_the_right_hand_context() {
	let single = MathInput { single_dollar: true, ..MathInput::default() };
	// Typing `$` before `10` in `$5-10` must not turn `$5-$` into math.
	check_with(&doc_![p!["$5-<a>10"]], "$", &doc_![p!["$5-$<a>10"]], single);
	// The right context follows the replaced selection (`to`), not its start.
	let doc = doc_![p!["$5-XX10"]];
	let st = EditorState::with_selection(doc.node().clone(), Selection::text(4, 6));
	let s = input_with(&st, "$", single).0;
	assert_eq!(s.doc, *doc_![p!["$5-$10"]].node());
}

#[test]
fn math_input_defaults_and_mixed_variants() {
	let default = MathInput::default();
	assert_eq!(default, MathInput {
		enabled:            true,
		single_dollar:      false,
		double_dollar:      true,
		backslash_parens:   false,
		backslash_brackets: false,
		standalone_display: false,
	});
	// Default: only `$$…$$` converts.
	check(&doc_![p!["<a>"]], "$$x$$", &doc_![p![inline_math("x"), "<a>"]]);
	check(&doc_![p!["<a>"]], "$x$", &doc_![p!["$x$<a>"]]);
	check(&doc_![p!["<a>"]], r"\(x\)", &doc_![p![r"\(x\)<a>"]]);
	check(&doc_![p!["<a>"]], r"\[x\]", &doc_![p![r"\[x\]<a>"]]);

	// Single dollars on, double off: `$$…$$` stays literal instead of
	// being read as two single spans.
	let single = MathInput { single_dollar: true, double_dollar: false, ..MathInput::default() };
	check_with(&doc_![p!["<a>"]], "$x$", &doc_![p![inline_math("x"), "<a>"]], single);
	check_with(&doc_![p!["<a>"]], "$$x$$", &doc_![p!["$$x$$<a>"]], single);
	check_with(&doc_![p!["<a>"]], "$$x$", &doc_![p!["$$x$<a>"]], single);
	check_with(
		&doc_![p!["$$"], p!["x^2"], p!["<a>"]],
		"$$",
		&doc_![p!["$$"], p!["x^2"], p!["$$<a>"]],
		single,
	);

	// The backslash delimiters are independent.
	let parens = MathInput { backslash_parens: true, ..MathInput::default() };
	check_with(&doc_![p!["<a>"]], r"\(x\)", &doc_![p![inline_math("x"), "<a>"]], parens);
	check_with(&doc_![p!["<a>"]], r"\[x\]", &doc_![p![r"\[x\]<a>"]], parens);
	let brackets = MathInput { backslash_brackets: true, ..MathInput::default() };
	check_with(&doc_![p!["<a>"]], r"\[x\]", &doc_![p![inline_math("x"), "<a>"]], brackets);
	check_with(&doc_![p!["<a>"]], r"\(x\)", &doc_![p![r"\(x\)<a>"]], brackets);
}

#[test]
fn disabled_math_input_gates_all_math_rules() {
	let off = MathInput {
		enabled:            false,
		single_dollar:      true,
		double_dollar:      true,
		backslash_parens:   true,
		backslash_brackets: true,
		standalone_display: true,
	};
	check_with(&doc_![p!["<a>"]], "$$x$$", &doc_![p!["$$x$$<a>"]], off);
	check_with(&doc_![p!["<a>"]], "$x$", &doc_![p!["$x$<a>"]], off);
	check_with(&doc_![p!["<a>"]], r"\(x\)", &doc_![p![r"\(x\)<a>"]], off);
	check_with(&doc_![p!["<a>"]], r"\[x\]", &doc_![p![r"\[x\]<a>"]], off);
	check_with(
		&doc_![p!["$$"], p!["x^2"], p!["<a>"]],
		"$$",
		&doc_![p!["$$"], p!["x^2"], p!["$$<a>"]],
		off,
	);
	assert!(handle_enter(&state(&doc_![p!["$$"], p!["x^2"], p!["<a>"]]), off).is_none());
}

#[test]
fn standalone_display_math_becomes_a_block() {
	let math =
		MathInput { backslash_brackets: true, standalone_display: true, ..MathInput::default() };
	// A whole-paragraph display span becomes a MathBlock, caret after it.
	let s = check_with(&doc_![p!["<a>"]], "$$x^2$$", &doc_![math_block("x^2"), p!["<a>"]], math);
	assert_eq!(undo(&s).doc, *doc_![p!["$$x^2$$"]].node());
	check_with(&doc_![p!["<a>"]], r"\[y^2\]", &doc_![math_block("y^2"), p!["<a>"]], math);
	// Inside prose it stays inline.
	check_with(&doc_![p!["<a>"]], "a $$x^2$$", &doc_![p!["a ", inline_math("x^2"), "<a>"]], math);
	check_with(&doc_![p!["<a>"]], r"a \[y^2\]", &doc_![p!["a ", inline_math("y^2"), "<a>"]], math);
	// Without standalone_display the whole span stays inline.
	check_with(&doc_![p!["<a>"]], "$$x^2$$", &doc_![p![inline_math("x^2"), "<a>"]], MathInput {
		backslash_brackets: true,
		..MathInput::default()
	});
	// The `$$` block rule is independent of standalone_display and gated by
	// `double_dollar`.
	let no_double =
		MathInput { double_dollar: false, standalone_display: true, ..MathInput::default() };
	check_with(
		&doc_![p!["$$"], p!["x^2"], p!["<a>"]],
		"$$",
		&doc_![p!["$$"], p!["x^2"], p!["$$<a>"]],
		no_double,
	);
}

#[test]
fn typed_tags_become_html_and_close() {
	// The `>` of an opening tag adds its closing tag, the caret between.
	let s =
		check(&doc_![p!["<a>"]], "hello <hi>", &doc_![p!["hello ", ih("<hi>"), "<a>", ih("</hi>")]]);
	// `</` before that closing tag types over it.
	check(&doc_![p!["<a>"]], "hello <hi>x</", &doc_![p![
		"hello ",
		ih("<hi>"),
		"x",
		ih("</hi>"),
		"<a>"
	]]);
	assert_state(&type_text(s, " </"), &doc_![p!["hello ", ih("<hi>"), " ", ih("</hi>"), "<a>"]]);
	// `</` completes the closing tag of the element still open.
	check(&doc_![p!["a ", ih("<b>"), "x<a>"]], "</", &doc_![p![
		"a ",
		ih("<b>"),
		"x",
		ih("</b>"),
		"<a>"
	]]);
	check(&doc_![p!["x<a>"]], "</", &doc_![p!["x</<a>"]]);
	// Closing tags, void elements, comments and tags already closed add none.
	check(&doc_![p!["a <a>"]], "<img src=x>", &doc_![p!["a ", img_tag("<img src=x>"), "<a>"]]);
	check(&doc_![p!["a <a>"]], "<!-- c -->", &doc_![p!["a ", ih("<!-- c -->"), "<a>"]]);
	check(&doc_![p!["a <a>", ih("</b>")]], "<b>", &doc_![p!["a ", ih("<b>"), "<a>", ih("</b>")]]);
	// What the parser reads as something else stays text.
	check(&doc_![p!["a <a>"]], "<br/>", &doc_![p!["a <br/><a>"]]);
}

#[test]
fn a_tag_alone_in_a_paragraph_is_an_html_block() {
	// Its closing block follows, the caret in the paragraph between.
	check(&doc_![p!["<a>"]], "<done>", &doc_![hb("<done>"), p!["<a>"], hb("</done>")]);
	check(&doc_![p!["<a>"], hb("</done>")], "<done>", &doc_![
		hb("<done>"),
		p!["<a>"],
		hb("</done>")
	]);
	check(&doc_![hb("<done>"), p!["x"], p!["<a>"]], "</", &doc_![
		hb("<done>"),
		p!["x"],
		hb("</done>"),
		p!["<a>"]
	]);
}

// ---------------------------------------------------------------------------
// Finders (Tiptap's extension regex tests).

#[test]
fn bold_finders() {
	assert!(find_bold_star("**Test**").is_some());
	assert!(find_bold_underscore("__Test__").is_some());
	let m = find_bold_star("a **b**").expect("match");
	assert_eq!((m.text.as_str(), m.start, m.group(1)), ("**b**", 2, Some("b")));
	assert!(find_bold_star("** **").is_none());
	assert!(find_bold_star("***b**").is_none());
}

#[test]
fn code_finder() {
	let m = find_code("`code`").expect("match");
	assert_eq!((m.text.as_str(), m.start, m.group(0)), ("`code`", 0, Some("code")));
	let m = find_code("a`code`").expect("match");
	assert_eq!((m.text.as_str(), m.start), ("`code`", 1));
	assert_eq!(find_code(" `code`").map(|m| m.start), Some(1));
	assert_eq!(find_code("hello`code`").map(|m| m.start), Some(5));
	assert!(find_code("``code`").is_none());
	assert!(find_code("``").is_none());
	assert!(find_code("`code").is_none());
	assert!(find_code("code").is_none());
	let m = find_code("`first` middle `second`").expect("match");
	assert_eq!((m.text.as_str(), m.group(0)), ("`second`", Some("second")));
}

#[test]
fn image_finder() {
	let m = find_image("![a](b.png \"t\")").expect("match");
	assert_eq!(m.groups, vec![
		Some("![a](b.png \"t\")".to_owned()),
		Some("a".to_owned()),
		Some("b.png".to_owned()),
		Some("t".to_owned()),
	]);
	let m = find_image("x ![](b)").expect("match");
	assert_eq!((m.start, m.group(1), m.group(2), m.group(3)), (2, Some(""), Some("b"), None));
	let m = find_image("![a](b) ![c](d)").expect("match");
	assert_eq!((m.start, m.group(1), m.group(2)), (0, Some("a](b) ![c"), Some("d")));
	assert!(find_image("x![a](b)").is_none());
	assert!(find_image("![a](b c)").is_none());
	assert!(find_image("![a]()").is_none());
}

#[test]
fn block_finders() {
	assert_eq!(find_heading("### ").and_then(|m| m.group(0).map(str::len)), Some(3));
	assert!(find_heading("#").is_none());
	assert!(find_heading(" # ").is_none());
	assert_eq!(
		find_ordered("12) ").map(|m| m.groups),
		Some(vec![Some("12".into()), Some(")".into())])
	);
	assert!(find_ordered(". ").is_none());
	assert_eq!(find_task("[ ] ").and_then(|m| m.group(1).map(str::to_owned)), Some(" ".into()));
	assert!(find_task("[y] ").is_none());
	assert_eq!(
		find_backtick_fence("```rust\n").and_then(|m| m.group(0).map(str::to_owned)),
		Some("rust".into())
	);
	assert!(find_horizontal_rule("--").is_none());
	assert!(find_horizontal_rule("*** ").is_some());
	assert!(find_horizontal_rule("***").is_none());
	assert_eq!(row_bounds("| a | \\| |"), Some(vec![2..3, 6..8]));
}
