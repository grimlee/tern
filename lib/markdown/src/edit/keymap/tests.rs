//! Keymap tests: chord names, the default bindings' behavior (the
//! core keymap and extension shortcuts), chord ids and the editing-command
//! table.

use stencil_ui::{EditCommand, Key, KeyPress, Modifiers, Shortcut};

use super::{ChordAction, Keymap, chord_action, edit_command_key, parse_chord, wrap_selection};
use crate::{
	CalloutKind,
	edit::{
		builder::{
			Built, blockquote, br, callout, code, doc_, em, h1, h2, hr, li, p, pre, strong, table,
			task, td, th, tr as row, ul,
		},
		commands::{Dir, Layout},
		model::{Attrs, Node},
		rules,
		state::{EditorState, Selection},
	},
};

/// `<a>`/`<b>` as a text selection in inline content, else a node
/// selection; the document start without tags.
fn sel_for(doc: &Built) -> Selection {
	let d = doc.node();
	match doc.try_tag("a") {
		Some(a) if d.resolve(a).parent().inline_content() => {
			Selection::text(a, doc.try_tag("b").unwrap_or(a))
		},
		Some(a) => Selection::node(d, a),
		None => Selection::at_start(d),
	}
}

fn state(doc: &Built) -> EditorState {
	EditorState::with_selection(doc.node().clone(), sel_for(doc))
}

/// Presses `key` (a key name) with the macOS keymap; the next
/// state, or `None` when nothing handled it.
fn press(s: &EditorState, key: &str) -> Option<EditorState> {
	Keymap::new(true)
		.handle_name(s, key, None)
		.map(|tr| s.apply(tr))
}

/// Presses `key` and checks the document (and the caret at `want`'s `<a>`
/// when tagged).
fn check(doc: &Built, key: &str, want: &Built) {
	let next = press(&state(doc), key).unwrap_or_else(|| panic!("{key} did nothing"));
	assert_eq!(next.doc, *want.node(), "{key}");
	if let Some(a) = want.try_tag("a") {
		assert_eq!(next.selection.head(), a, "{key}: caret");
	}
}

/// Types `text` at the selection, running input rules like the view.
fn type_text(s: &EditorState, text: &str) -> EditorState {
	let mut s = s.clone();
	for ch in text.chars() {
		let t = ch.to_string();
		let (from, to) = (s.selection.from(), s.selection.to());
		s = if let Some(run) = rules::handle_text_input(&s, from, to, &t, rules::MathInput::default())
		{
			let after = run.typed.map_or_else(|| s.clone(), |typed| s.apply(typed));
			after.apply(run.rule)
		} else {
			let mut tr = s.tr();
			tr.insert_text(&t, Some((from, to)));
			s.apply(tr)
		};
	}
	s
}

// ---- chord names ----

#[test]
fn parses_key_names() {
	let meta = Modifiers { primary: true, ..Modifiers::default() };
	let ctrl = Modifiers { secondary: true, ..Modifiers::default() };
	let b = |mods| Ok(Shortcut { key: Key::Char('b'), mods });
	// `Mod` is the command key hosts report as primary: ⌘, or a PC's Ctrl,
	// where `Cmd` is the Super key.
	assert_eq!(parse_chord("Mod-b", true), b(meta));
	assert_eq!(parse_chord("Mod-b", false), b(meta));
	assert_eq!(parse_chord("Ctrl-b", true), b(ctrl));
	assert_eq!(parse_chord("Ctrl-b", false), b(meta));
	assert_eq!(parse_chord("Cmd-b", false), b(ctrl));
	assert_eq!(parse_chord("Mod-B", true), parse_chord("Mod-b", true));
	assert_eq!(
		parse_chord("Mod-Shift-z", true),
		Ok(Shortcut { key: Key::Char('z'), mods: Modifiers { shift: true, ..meta } })
	);
	assert_eq!(
		parse_chord("Alt-ArrowUp", true),
		Ok(Shortcut { key: Key::Up, mods: Modifiers { alt: true, ..Modifiers::default() } })
	);
	assert_eq!(
		parse_chord("Backspace", true),
		Ok(Shortcut { key: Key::Backspace, mods: Modifiers::default() })
	);
	assert_eq!(
		parse_chord("Ctrl-Alt-Backspace", true),
		Ok(Shortcut { key: Key::Backspace, mods: Modifiers { alt: true, ..ctrl } })
	);
	assert_eq!(parse_chord("Mod--", true), Ok(Shortcut { key: Key::Char('-'), mods: meta }));
	assert_eq!(parse_chord("Space", true).map(|c| c.key), Ok(Key::Space));
	assert!(parse_chord("Hyper-x", true).is_err());
	assert!(parse_chord("Mod-Return", true).is_err());
	assert!(parse_chord("Mod-", true).is_err());
}

#[test]
fn handles_key_presses_through_their_chords() {
	let s = state(&doc_![p!["<a>ab<b>"]]);
	let km = Keymap::new(true);
	let meta = Modifiers { primary: true, ..Modifiers::default() };
	let tr = km
		.handle(&s, &KeyPress::new(Key::Char('b'), meta), None)
		.expect("⌘B is bound");
	assert_eq!(s.apply(tr).doc, *doc_![p![strong!["ab"]]].node());
	assert!(
		km.handle(&s, &KeyPress::new(Key::Char('k'), meta), None)
			.is_none()
	);
	// ⌘B on a PC is Ctrl+B, which hosts report as primary too; Super+B is
	// not bound.
	let pc = Keymap::new(false);
	assert!(
		pc.handle(&s, &KeyPress::new(Key::Char('b'), meta), None)
			.is_some()
	);
	let sup = Modifiers { secondary: true, ..Modifiers::default() };
	assert!(
		pc.handle(&s, &KeyPress::new(Key::Char('b'), sup), None)
			.is_none()
	);
}

// ---- required behavior ----

#[test]
fn backspace_at_the_start_of_a_heading_makes_it_text_then_joins() {
	let first = press(&state(&doc_![p!["a"], h1!["<a>b"]]), "Backspace").expect("to text");
	assert_eq!(first.doc, *doc_![p!["a"], p!["b"]].node());
	assert_eq!(first.selection, Selection::cursor_at(4));
	let second = press(&first, "Backspace").expect("joins");
	assert_eq!(second.doc, *doc_![p!["ab"]].node());
	assert_eq!(second.selection, Selection::cursor_at(2));
}

#[test]
fn backspace_in_an_empty_first_heading_clears_it() {
	check(&doc_![h1!["<a>"], p!["x"]], "Backspace", &doc_![p!["<a>"], p!["x"]]);
}

#[test]
fn backspace_at_the_start_of_a_document_heading_with_text_makes_it_text() {
	check(&doc_![h2!["<a>Head"]], "Backspace", &doc_![p!["<a>Head"]]);
	// Then nothing is left to do at the document's start.
	let text = press(&state(&doc_![h2!["<a>Head"]]), "Backspace").expect("to text");
	assert!(press(&text, "Backspace").is_none());
}

#[test]
fn backspace_at_a_heading_start_inside_a_quote_makes_it_text_first() {
	check(&doc_![blockquote![p!["a"], h1!["<a>b"]]], "Backspace", &doc_![blockquote![p!["a"], p![
		"<a>b"
	]]]);
}

#[test]
fn backspace_inside_a_heading_deletes_normally() {
	assert!(press(&state(&doc_![h1!["a<a>b"]]), "Backspace").is_none());
}

#[test]
fn backspace_right_after_list_and_quote_rules_restores_the_text() {
	for (typed, want) in [("- ", "- "), ("> ", "> ")] {
		let s = type_text(&state(&doc_![p!["<a>"]]), typed);
		let undone = press(&s, "Backspace").expect("undoes the rule");
		assert_eq!(undone.doc, *doc_![p![want]].node(), "{typed:?}");
	}
}

#[test]
fn enter_in_an_empty_list_item_lifts_it() {
	check(&doc_![ul![li![p!["a"]], li![p!["<a>"]]]], "Enter", &doc_![ul![li![p!["a"]]], p!["<a>"]]);
}

#[test]
fn enter_in_an_empty_nested_item_outdents_it() {
	check(&doc_![ul![li![p!["a"], ul![li![p!["<a>"]]]]]], "Enter", &doc_![ul![li![p!["a"]], li![
		p!["<a>"]
	]]]);
}

#[test]
fn enter_splits_a_list_item() {
	check(&doc_![ul![li![p!["a<a>b"]]]], "Enter", &doc_![ul![li![p!["a"]], li![p!["<a>b"]]]]);
}

#[test]
fn tab_and_shift_tab_sink_and_lift_list_items() {
	let flat = doc_![ul![li![p!["a"]], li![p!["<a>b"]]]];
	let nested = doc_![ul![li![p!["a"], ul![li![p!["<a>b"]]]]]];
	check(&flat, "Tab", &nested);
	check(&nested, "Shift-Tab", &flat);
}

#[test]
fn backspace_at_the_start_of_a_quote_lifts_its_first_paragraph() {
	check(&doc_![p!["x"], blockquote![p!["<a>a"], p!["b"]]], "Backspace", &doc_![
		p!["x"],
		p!["<a>a"],
		blockquote![p!["b"]]
	]);
	check(&doc_![blockquote![p!["<a>a"]]], "Backspace", &doc_![p!["<a>a"]]);
}

#[test]
fn backspace_at_a_later_quote_paragraph_splits_the_quote() {
	check(&doc_![blockquote![p!["a"], p!["<a>b"], p!["c"]]], "Backspace", &doc_![
		blockquote![p!["a"]],
		p!["<a>b"],
		blockquote![p!["c"]]
	]);
}

#[test]
fn select_all_then_backspace_leaves_one_empty_paragraph() {
	let s = state(&doc_![h1!["Title"], blockquote![p!["a"]], ul![li![p!["b"]]], hr()]);
	let all = press(&s, "Mod-a").expect("select all");
	assert!(all.selection.is_all());
	let cleared = press(&all, "Backspace").expect("deletes");
	assert_eq!(cleared.doc, *doc_![p![]].node());
	assert_eq!(cleared.selection, Selection::cursor_at(1));
}

#[test]
fn text_selection_of_everything_then_backspace_clears_the_heading() {
	let s = state(&doc_![h1!["<a>Title"], p!["x<b>"]]);
	let cleared = press(&s, "Backspace").expect("deletes");
	assert_eq!(cleared.doc, *doc_![p![]].node());
}

#[test]
fn backspace_right_after_a_heading_rule_restores_the_text() {
	let s = state(&doc_![p!["<a>"]]);
	let typed = type_text(&s, "# ");
	assert_eq!(typed.doc, *doc_![h1![]].node());
	let undone = press(&typed, "Backspace").expect("undoes the rule");
	assert_eq!(undone.doc, *doc_![p!["# "]].node());
	assert_eq!(undone.selection, Selection::cursor_at(3));
	// The record is spent: a second Backspace is a plain character delete,
	// which no command handles (the view deletes natively).
	assert!(undone.rule_undo.is_none());
	assert!(press(&undone, "Backspace").is_none());
}

#[test]
fn typing_after_a_rule_drops_its_undo() {
	let typed = type_text(&state(&doc_![p!["<a>"]]), "# ab");
	assert_eq!(typed.doc, *doc_![h1!["ab"]].node());
	assert!(typed.rule_undo.is_none());
	assert!(press(&typed, "Backspace").is_none());
}

// ---- other default bindings ----

#[test]
fn mod_alt_digits_toggle_headings_and_paragraphs() {
	check(&doc_![p!["<a>a"]], "Mod-Alt-2", &doc_![h2!["a"]]);
	check(&doc_![h2!["<a>a"]], "Mod-Alt-2", &doc_![p!["a"]]);
	check(&doc_![h1!["<a>a"]], "Mod-Alt-0", &doc_![p!["a"]]);
}

#[test]
fn shift_enter_inserts_a_hard_break() {
	check(&doc_![p!["a<a>b"]], "Shift-Enter", &doc_![p!["a", br(), "b"]]);
}

#[test]
fn enter_in_a_code_block_inserts_a_newline() {
	check(&doc_![pre!["a<a>b"]], "Enter", &doc_![pre!["a\nb"]]);
}

#[test]
fn enter_splits_a_paragraph_and_lifts_an_empty_quote_paragraph() {
	check(&doc_![p!["a<a>b"]], "Enter", &doc_![p!["a"], p!["<a>b"]]);
	check(&doc_![blockquote![p!["a"], p!["<a>"]]], "Enter", &doc_![blockquote![p!["a"]], p!["<a>"]]);
}

#[test]
fn mark_shortcuts_toggle_marks() {
	check(&doc_![p!["<a>ab<b>"]], "Mod-i", &doc_![p![em!["ab"]]]);
	check(&doc_![p!["<a>ab<b>"]], "Mod-e", &doc_![p![code!["ab"]]]);
	check(&doc_![p!["<a>ab<b>"]], "Mod-Shift-x", &doc_![p![crate::edit::builder::strike!["ab"]]]);
	check(&doc_![p!["<a>ab<b>"]], "Mod-Shift-s", &doc_![p![crate::edit::builder::strike!["ab"]]]);
}

#[test]
fn list_shortcuts_toggle_lists() {
	check(&doc_![p!["<a>a"]], "Mod-Shift-8", &doc_![ul![li![p!["a"]]]]);
	check(&doc_![ul![li![p!["<a>a"]]]], "Mod-Shift-8", &doc_![p!["a"]]);
	check(&doc_![p!["<a>a"]], "Mod-Shift-9", &doc_![ul![task!(false; p!["a"])]]);
	check(&doc_![p!["<a>a"]], "Mod-Shift-b", &doc_![blockquote![p!["a"]]]);
}

#[test]
fn alt_arrows_move_blocks() {
	check(&doc_![p!["a"], p!["<a>b"]], "Alt-ArrowUp", &doc_![p!["b"], p!["a"]]);
	check(&doc_![p!["<a>a"], p!["b"]], "Alt-ArrowDown", &doc_![p!["b"], p!["a"]]);
}

#[test]
fn tab_moves_between_table_cells() {
	let d = doc_![table![row![th!["<a>a"], th!["b"]], row![td!["c"], td!["d"]]]];
	let next = press(&state(&d), "Tab").expect("next cell");
	assert_eq!(next.doc, *d.node());
	let cell_b = next.selection.rfrom(&next.doc);
	assert_eq!(cell_b.parent().text_content(), "b");
}

#[test]
fn backspace_and_delete_remove_empty_rows_never_cells() {
	check(
		&doc_![table![row![th!["a"], th!["b"]], row![td!["c"], td!["d"]], row![td!["<a>"], td![]]]],
		"Backspace",
		&doc_![table![row![th!["a"], th!["b"]], row![td!["c<a>"], td!["d"]]]],
	);
	// An empty cell in a row with text stays: its row's other cells would
	// shift under other headers.
	let s = state(&doc_![table![row![th!["a"], th!["b"]], row![td!["<a>"], td!["d"]]]]);
	assert!(press(&s, "Delete").is_none());
	assert!(press(&s, "Backspace").is_none());
}

#[test]
fn arrow_right_at_the_end_of_code_leaves_the_mark() {
	let s = state(&doc_![p!["a", code!["b<a>"]]]);
	let next = press(&s, "ArrowRight").expect("exits");
	// No space typed outside the mark: the caret stays, what is typed next
	// is not code.
	assert_eq!(next.doc, s.doc);
	assert_eq!(next.selection, Selection::cursor_at(3));
	assert_eq!(type_text(&next, "c").doc, *doc_![p!["a", code!["b"], "c"]].node());
	// Out of the mark, the next press is the view's (it moves on).
	assert!(press(&next, "ArrowRight").is_none());
}

/// A rendered Markdown block writes every change to its file, so an arrow
/// key, which only moves, must leave the document as it is: Tiptap's ways
/// out of a code block at the document's end or start (a new paragraph)
/// and out of inline code at a textblock's end (a space) marked a file
/// changed the user had only read.
#[test]
fn arrow_keys_never_edit_the_document() {
	let docs = [
		doc_![p!["a"], pre!["code"]],
		doc_![pre!["code"], p!["a"]],
		doc_![pre!["one\ntwo"]],
		doc_![p!["a"], blockquote![pre!["code"]]],
		doc_![p!["run ", code!["build"]], p!["b"]],
		doc_![ul![li![p!["a ", code!["b"]]]]],
		doc_![p!["a"], hr(), table![row![td!["c"]]]],
	];
	let km = Keymap::new(true);
	let layouts: [Option<&dyn Layout>; 2] = [None, Some(&AtEdges)];
	for (i, doc) in docs.iter().enumerate() {
		let d = doc.node();
		for pos in 0..=d.content().size() {
			if !d.resolve(pos).parent().inline_content() {
				continue;
			}
			for key in ["ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight"] {
				for layout in layouts {
					// Twice: a press can leave state (stored marks, a gap
					// cursor) the next one starts from.
					let mut s = EditorState::with_selection(d.clone(), Selection::cursor_at(pos));
					for _ in 0..2 {
						let Some(tr) = km.handle_name(&s, key, layout) else {
							break;
						};
						s = s.apply(tr);
						assert_eq!(s.doc, *d, "{key} from {pos} in document {i} edited it");
					}
				}
			}
		}
	}
}

/// A layout where every caret is at the end of its textblock.
struct AtEdges;

impl Layout for AtEdges {
	fn end_of_textblock(&self, _: &Node, _: Selection, _: Dir) -> bool {
		true
	}
}

#[test]
fn arrows_reach_gap_cursors_beside_leaf_blocks() {
	let s = state(&doc_![p!["a<a>"], hr(), hr()]);
	let km = Keymap::new(true);
	// Down from the paragraph's last line: the rule is selectable, so no
	// gap cursor there (the view node-selects it).
	assert!(km.handle_name(&s, "ArrowDown", Some(&AtEdges)).is_none());
	let between = EditorState::with_selection(s.doc, Selection::Node { from: 3, to: 4 });
	let tr = km
		.handle_name(&between, "ArrowRight", Some(&AtEdges))
		.expect("gap after the rule");
	assert_eq!(tr.selection(), Selection::gap(4));
}

#[test]
fn delete_joins_forward_and_removes_empty_blocks() {
	check(&doc_![p!["a<a>"], p!["b"]], "Delete", &doc_![p!["a<a>b"]]);
	check(&doc_![p!["<a>"], h1!["b"]], "Delete", &doc_![h1!["b"]]);
}

#[test]
fn callouts_lift_like_quotes() {
	check(&doc_![callout!(CalloutKind::Warning; p!["<a>a"])], "Backspace", &doc_![p!["<a>a"]]);
}

// ---- chord ids and editing commands ----

#[test]
fn chord_ids_name_commands() {
	for id in [
		"bold",
		"italic",
		"strikethrough",
		"move_block_up",
		"move_block_down",
		"duplicate_block",
		"outdent",
		"hard_break",
		"extend_blocks_up",
		"extend_blocks_down",
	] {
		assert!(matches!(chord_action(id), Some(ChordAction::Run(_))), "{id}");
	}
	assert!(matches!(chord_action("link"), Some(ChordAction::LinkCard)));
	assert!(chord_action("palette").is_none());
	let Some(ChordAction::Run(dup)) = chord_action("duplicate_block") else {
		unreachable!("checked above");
	};
	let s = state(&doc_![p!["<a>a"]]);
	let tr = crate::edit::commands::run(&s, |cx| dup(cx), None).expect("duplicates");
	assert_eq!(s.apply(tr).doc, *doc_![p!["a"], p!["a"]].node());
}

#[test]
fn edit_commands_press_key_names() {
	assert_eq!(edit_command_key(EditCommand::DeleteBackward, true), Some("Backspace"));
	assert_eq!(edit_command_key(EditCommand::DeleteWordBackward, true), Some("Alt-Backspace"));
	assert_eq!(edit_command_key(EditCommand::DeleteWordBackward, false), Some("Ctrl-Backspace"));
	assert_eq!(edit_command_key(EditCommand::DeleteToLineStart, true), Some("Mod-Backspace"));
	assert_eq!(edit_command_key(EditCommand::InsertNewline, true), Some("Enter"));
	assert_eq!(edit_command_key(EditCommand::InsertTab, true), Some("Tab"));
	assert_eq!(edit_command_key(EditCommand::SelectAll, true), Some("Mod-a"));
	assert_eq!(edit_command_key(EditCommand::MoveDocEnd { extend: false }, true), None);
	assert_eq!(edit_command_key(EditCommand::Paste, true), None);
	// Every name the table gives parses.
	for cmd in [
		EditCommand::DeleteBackward,
		EditCommand::DeleteForward,
		EditCommand::DeleteWordBackward,
		EditCommand::DeleteWordForward,
		EditCommand::DeleteToLineStart,
		EditCommand::DeleteToLineEnd,
		EditCommand::InsertNewline,
		EditCommand::InsertTab,
		EditCommand::SelectAll,
		EditCommand::Cancel,
		EditCommand::MoveUp { extend: true },
	] {
		for mac in [true, false] {
			let name = edit_command_key(cmd, mac).expect("named");
			assert!(parse_chord(name, mac).is_ok(), "{name}");
		}
	}
}

#[test]
fn mark_characters_wrap_a_selection() {
	let s = state(&doc_![p!["a<a>bc<b>d"]]);
	let tr = wrap_selection(&s, "*").expect("wraps");
	assert_eq!(s.apply(tr).doc, *doc_![p!["a", em!["bc"], "d"]].node());
	let tr = wrap_selection(&s, "`").expect("wraps");
	assert_eq!(s.apply(tr).doc, *doc_![p!["a", code!["bc"], "d"]].node());
	assert!(wrap_selection(&s, "x").is_none());
	assert!(wrap_selection(&state(&doc_![p!["a<a>b"]]), "*").is_none());
	assert!(wrap_selection(&state(&doc_![pre!["a<a>b<b>c"]]), "*").is_none());
}

#[test]
fn toggle_task_flips_the_box_in_one_attr_step() {
	let d = doc_![ul![task!(false; p!["<a>a"])]];
	let s = state(&d);
	let tr = crate::edit::commands::run(&s, crate::edit::commands::list::toggle_task(1), None)
		.expect("toggles");
	assert_eq!(tr.steps().len(), 1);
	let next = s.apply(tr);
	assert_eq!(next.doc.child(0).child(0).attrs(), &Attrs::ListItem { checked: Some(true) });
}
