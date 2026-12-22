//! The editor through its public API on a headless stencil-ui document
//! with real layout: typing and input rules with their text edits, list
//! and quote keys, caret motion across atoms and blocks with a goal
//! column, task boxes, IME composition, paste, links, the slash trigger
//! and outside changes.

use std::fmt::Write as _;

use stencil_textbuf::EditKind;
use stencil_ui::{
	BeforeInput, Document, EditCommand, Key, KeyPress, Modifiers, NodeId, PointerButton, Tag,
	gfx::{Rect, Vec2},
};

use super::{Editor, EditorEvent, Output, Trigger, TriggerStart, find_trigger};
use crate::edit::{
	model::{Attrs, MarkType, NodeType},
	rules::MathInput,
	source,
	state::Selection,
	view::PlainViews,
};

/// The read-only renderer's sheets, which style the editor alike.
const KIT_SHEETS: [(&str, &str); 2] = [
	("doc.css", include_str!("../../../../theme-geist/styles/doc.css")),
	("markdown.css", include_str!("../../../../markdown-view/styles/markdown.css")),
];

/// An editor in a 600 × 800 px scroller.
struct T {
	/// The UI.
	ui: Document,
	/// The editor.
	ed: Editor,
}

/// An editor of `src`, laid out.
fn mount(src: &str) -> T {
	let mut ui = Document::new();
	for (name, css) in KIT_SHEETS {
		ui.add_sheet(name, css);
	}
	let errors = ui.add_sheet(
		"t.css",
		"html, body { margin: 0 } .scroll { width: 600px; height: 800px; overflow-y: auto } .md { \
		 margin-left: 40px }",
	);
	assert!(errors.is_empty(), "{errors:?}");
	ui.set_viewport(1280.0, 800.0, 1.0);
	let body = ui.body();
	let scroll = ui.create(Tag::Div);
	ui.add_class(scroll, "scroll");
	ui.append(body, scroll);
	let mut ed = Editor::mount(&mut ui, scroll, src, &mut PlainViews);
	ed.set_triggers(vec![Trigger {
		id:    "slash".into(),
		text:  "/".into(),
		start: TriggerStart::SpaceStart,
	}]);
	ui.update(0.0);
	T { ui, ed }
}

/// ⌘ on macOS, Ctrl elsewhere: hosts report both as `primary`.
fn mod_key() -> Modifiers {
	Modifiers { primary: true, ..Modifiers::default() }
}

/// Shift.
fn shift() -> Modifiers {
	Modifiers { shift: true, ..Modifiers::default() }
}

impl T {
	/// Present the input and run its post-layout scroll and IME work.
	fn frame(&mut self) {
		self.ui.begin_layout_batch();
		self.ui.update(self.ui.now);
		self.ui.finish_layout(|_| {});
	}

	/// Types `s` a character at a time.
	fn type_text(&mut self, s: &str) {
		for c in s.chars() {
			let input = BeforeInput::Insert(c.to_string());
			assert!(self.ed.before_input(&mut self.ui, &input, &mut PlainViews));
			self.frame();
		}
	}

	/// Runs editing command `c`.
	fn cmd(&mut self, c: EditCommand) -> bool {
		let handled = self
			.ed
			.before_input(&mut self.ui, &BeforeInput::Command(c), &mut PlainViews);
		self.frame();
		handled
	}

	/// Presses `key` as the platform delivers it: the key first, then (when
	/// unhandled) the text system's command for it.
	fn press(&mut self, key: Key, mods: Modifiers) -> bool {
		let press = KeyPress::new(key, mods);
		if self.ed.key_down(&mut self.ui, &press, &mut PlainViews) {
			self.frame();
			return true;
		}
		let extend = mods.shift;
		let c = match key {
			Key::Enter => EditCommand::InsertNewline,
			Key::Backspace => EditCommand::DeleteBackward,
			Key::Delete => EditCommand::DeleteForward,
			Key::Tab if !mods.shift => EditCommand::InsertTab,
			Key::Escape => EditCommand::Cancel,
			Key::Left => EditCommand::MoveLeft { extend },
			Key::Right => EditCommand::MoveRight { extend },
			Key::Up => EditCommand::MoveUp { extend },
			Key::Down => EditCommand::MoveDown { extend },
			_ => return false,
		};
		self.cmd(c)
	}

	/// Puts the selection at text offsets `anchor..head`.
	fn select(&mut self, anchor: usize, head: usize) {
		self
			.ed
			.select_offsets(&mut self.ui, anchor, head, &mut PlainViews);
		self.frame();
	}

	/// The selection.
	fn sel(&self) -> Selection {
		self.ed.state().selection
	}

	/// The document in the model's debug notation (`doc(paragraph("a"))`).
	fn shape(&self) -> String {
		format!("{:?}", self.ed.state().doc)
	}

	/// The changes queued since the last call.
	fn changes(&mut self) -> Vec<Output> {
		self
			.ed
			.take_events()
			.into_iter()
			.filter_map(|e| match e {
				EditorEvent::Changed(out) => Some(out),
				_ => None,
			})
			.collect()
	}

	/// The text reads back as the editor's document.
	fn assert_round_trips(&self) {
		let parsed = source::parse(self.ed.text()).doc;
		assert_eq!(format!("{parsed:?}"), self.shape(), "{:?}", self.ed.text());
	}

	/// A press of the primary button at (`x`, `y`).
	fn click(&mut self, x: f32, y: f32, clicks: u32, mods: Modifiers) -> bool {
		self.ui.update(0.0);
		let ed = &mut self.ed;
		let down =
			ed.pointer_down(&mut self.ui, x, y, PointerButton::Primary, clicks, mods, &mut PlainViews);
		ed.pointer_up();
		down
	}

	/// The first element under the editor with class `class`.
	fn find_class(&self, class: &str) -> Option<NodeId> {
		fn walk(ui: &Document, id: NodeId, class: &str) -> Option<NodeId> {
			if ui.node(id).tag().is_some() && ui.has_class(id, class) {
				return Some(id);
			}
			ui.children(id).iter().find_map(|&c| walk(ui, c, class))
		}
		walk(&self.ui, self.ed.root(), class)
	}

	/// The first element under the editor with tag `tag`.
	fn find_tag(&self, tag: Tag) -> Option<NodeId> {
		fn walk(ui: &Document, id: NodeId, tag: Tag) -> Option<NodeId> {
			if ui.node(id).tag() == Some(tag) {
				return Some(id);
			}
			ui.children(id).iter().find_map(|&c| walk(ui, c, tag))
		}
		walk(&self.ui, self.ed.root(), tag)
	}

	/// The center of element `id` (viewport px).
	fn center(&mut self, id: NodeId) -> Vec2 {
		self.ui.update(0.0);
		let r: Rect = self.ui.rect_now(id).raw();
		r.center()
	}
}

/// `before` with `out`'s edits applied.
fn applied(before: &str, out: &Output) -> String {
	let mut text = before.to_owned();
	for e in out.edits.iter().rev() {
		text.replace_range(e.range.clone(), &e.text);
	}
	text
}

#[test]
fn hash_space_makes_a_heading_and_backspace_gives_the_text_back() {
	let mut t = mount("");
	t.type_text("#");
	let typed = t.changes();
	assert_eq!(typed.len(), 1);
	assert_eq!(typed[0].kind, EditKind::Insert);
	assert_eq!(applied("", &typed[0]), "\\#");
	assert_eq!(t.ed.text(), "\\#");
	let paragraph_caret = t.ed.caret_rect(&t.ui).expect("a caret");

	t.type_text(" ");
	let outs = t.changes();
	assert_eq!(outs.len(), 2, "{outs:?}");
	assert_eq!(outs[0].kind, EditKind::Insert);
	assert!(!outs[0].break_group);
	assert_eq!(applied("\\#", &outs[0]), "\\# ");
	assert_eq!(outs[1].kind, EditKind::Other);
	assert!(outs[1].break_group, "the rule is its own history group");
	assert_eq!(applied("\\# ", &outs[1]), "# ");
	assert_eq!(outs[1].edits.len(), 1);
	assert_eq!(outs[1].edits[0].range, 0..1, "only the backslash goes");
	assert_eq!(t.ed.text(), "# ");
	assert_eq!(t.shape(), "doc(heading)");
	assert_eq!(t.sel(), Selection::cursor_at(1));
	let heading_caret = t.ed.caret_rect(&t.ui).expect("a caret");
	assert!(
		heading_caret.h > paragraph_caret.h + 4.0,
		"the empty heading's caret {heading_caret:?} is heading-tall (paragraph: \
		 {paragraph_caret:?})"
	);

	assert!(t.press(Key::Backspace, Modifiers::default()));
	let outs = t.changes();
	assert_eq!(outs.len(), 1, "{outs:?}");
	assert_eq!(outs[0].kind, EditKind::Delete);
	assert_eq!(applied("# ", &outs[0]), "\\# ");
	assert_eq!(t.ed.text(), "\\# ");
	assert_eq!(t.shape(), "doc(paragraph(\"# \"))");
	assert_eq!(t.sel(), Selection::cursor_at(3), "the caret is after the space");
	assert_eq!(t.ed.selection_offsets(), (3, 3));
	t.assert_round_trips();
}

#[test]
fn a_typed_task_list_continues_and_ends_with_enter() {
	let mut t = mount("");
	t.type_text("- [ ] task");
	assert_eq!(t.ed.text(), "- [ ] task");
	assert_eq!(t.shape(), "doc(bullet_list(list_item(paragraph(\"task\"))))");
	assert!(t.press(Key::Enter, Modifiers::default()));
	assert_eq!(t.shape(), "doc(bullet_list(list_item(paragraph(\"task\")), list_item(paragraph)))");
	let item = t.ed.state().doc.child(0).child(1).clone();
	assert_eq!(item.attrs().checked(), Some(false), "the new item is an open to-do");
	t.assert_round_trips();
	assert!(t.press(Key::Enter, Modifiers::default()));
	assert_eq!(t.shape(), "doc(bullet_list(list_item(paragraph(\"task\"))), paragraph)");
	assert!(t.ed.state().selection.cursor().is_some());
	t.assert_round_trips();
}

#[test]
fn tab_and_shift_tab_nest_and_lift_items() {
	let mut t = mount("- a\n- b\n");
	t.select(6, 6);
	assert!(t.press(Key::Tab, Modifiers::default()));
	assert_eq!(
		t.shape(),
		"doc(bullet_list(list_item(paragraph(\"a\"), bullet_list(list_item(paragraph(\"b\"))))))"
	);
	t.assert_round_trips();
	assert!(t.press(Key::Tab, shift()));
	assert_eq!(
		t.shape(),
		"doc(bullet_list(list_item(paragraph(\"a\")), list_item(paragraph(\"b\"))))"
	);
	assert_eq!(t.ed.text(), "- a\n- b\n");
}

#[test]
fn backspace_at_an_item_start_lifts_it() {
	let mut t = mount("- a\n- b\n");
	t.select(6, 6);
	assert!(t.press(Key::Backspace, Modifiers::default()));
	assert_eq!(t.shape(), "doc(bullet_list(list_item(paragraph(\"a\"))), paragraph(\"b\"))");
	t.assert_round_trips();
	let doc = t.ed.state().doc.clone();
	let b = doc.child(0).node_size() + 1;
	assert_eq!(t.sel(), Selection::cursor_at(b));
}

#[test]
fn enter_and_backspace_in_a_quote() {
	let mut t = mount("> a\n");
	t.select(3, 3);
	assert!(t.press(Key::Enter, Modifiers::default()));
	assert_eq!(t.shape(), "doc(blockquote(paragraph(\"a\"), paragraph))");
	t.assert_round_trips();
	assert!(t.press(Key::Enter, Modifiers::default()));
	assert_eq!(
		t.shape(),
		"doc(blockquote(paragraph(\"a\")), paragraph)",
		"Enter in an empty block lifts it"
	);
	t.assert_round_trips();
	assert!(t.press(Key::Backspace, Modifiers::default()));
	assert_eq!(t.shape(), "doc(blockquote(paragraph(\"a\")))");
	assert_eq!(t.sel(), Selection::cursor_at(3));
	assert_eq!(t.ed.text(), "> a\n");
}

#[test]
fn arrows_select_an_image_and_cross_blocks() {
	let mut t = mount("a![x](i.png)b\n\n---\n\nc\n");
	// doc(paragraph("a", image, "b"), horizontal_rule, paragraph("c"))
	t.ed.select_offsets(&mut t.ui, 1, 1, &mut PlainViews);
	assert_eq!(t.sel(), Selection::cursor_at(2));
	assert!(t.press(Key::Right, Modifiers::default()));
	assert_eq!(t.sel(), Selection::Node { from: 2, to: 3 }, "→ onto the image selects it");
	assert!(t.press(Key::Right, Modifiers::default()));
	assert_eq!(t.sel(), Selection::cursor_at(3));
	assert!(t.press(Key::Left, Modifiers::default()));
	assert_eq!(t.sel(), Selection::Node { from: 2, to: 3 });
	assert!(t.press(Key::Left, Modifiers::default()));
	assert_eq!(t.sel(), Selection::cursor_at(2));
	// Past the end of the paragraph: the divider is selected, then the
	// next paragraph's start.
	assert!(t.press(Key::Right, Modifiers::default()));
	assert!(t.press(Key::Right, Modifiers::default()));
	assert!(t.press(Key::Right, Modifiers::default()));
	assert_eq!(t.sel(), Selection::cursor_at(4));
	assert!(t.press(Key::Right, Modifiers::default()));
	assert_eq!(t.sel(), Selection::Node { from: 5, to: 6 }, "the divider");
	assert!(t.press(Key::Right, Modifiers::default()));
	assert_eq!(t.sel(), Selection::cursor_at(7), "the next paragraph's start");
	assert!(t.press(Key::Left, Modifiers::default()));
	assert_eq!(t.sel(), Selection::Node { from: 5, to: 6 });
	// ⇧→ extends over the image as one unit.
	t.ed.select_offsets(&mut t.ui, 1, 1, &mut PlainViews);
	assert!(t.press(Key::Right, shift()));
	assert_eq!(t.sel(), Selection::text(2, 3));
}

#[test]
fn arrows_move_between_paragraphs() {
	let mut t = mount("one\n\ntwo\n");
	t.select(3, 3);
	assert_eq!(t.sel(), Selection::cursor_at(4));
	assert!(t.press(Key::Right, Modifiers::default()));
	assert_eq!(t.sel(), Selection::cursor_at(6));
	assert!(t.press(Key::Left, Modifiers::default()));
	assert_eq!(t.sel(), Selection::cursor_at(4));
	assert!(t.press(Key::Down, Modifiers::default()));
	assert_eq!(
		t.sel(),
		Selection::cursor_at(9),
		"↓ from the end lands at the end of the shorter line"
	);
	assert!(t.press(Key::Up, Modifiers::default()));
	assert_eq!(t.sel(), Selection::cursor_at(4));
}

#[test]
fn up_and_down_keep_the_goal_column() {
	let mut t = mount("abcdefgh\n\nab\n\nabcdefgh\n");
	// Positions: p1 1..9, p2 11..13, p3 15..23.
	t.select(6, 6);
	assert_eq!(t.sel(), Selection::cursor_at(7));
	assert!(t.press(Key::Down, Modifiers::default()));
	assert_eq!(t.sel(), Selection::cursor_at(13), "past the short line's end");
	assert!(t.press(Key::Down, Modifiers::default()));
	assert_eq!(t.sel(), Selection::cursor_at(21), "back at column 6");
	assert!(t.press(Key::Up, Modifiers::default()));
	assert!(t.press(Key::Up, Modifiers::default()));
	assert_eq!(t.sel(), Selection::cursor_at(7));
	// Any other motion forgets the column.
	assert!(t.press(Key::Left, Modifiers::default()));
	assert!(t.press(Key::Down, Modifiers::default()));
	assert_eq!(t.sel(), Selection::cursor_at(13));
}

#[test]
fn line_and_word_motion_and_native_deletion() {
	let mut t = mount("hello big world\n");
	t.select(15, 15);
	assert!(t.cmd(EditCommand::MoveWordLeft { extend: false }));
	assert_eq!(t.sel(), Selection::cursor_at(11));
	assert!(t.cmd(EditCommand::MoveLineStart { extend: true }));
	assert_eq!(t.sel(), Selection::text(11, 1));
	assert!(t.cmd(EditCommand::MoveLineEnd { extend: false }));
	assert_eq!(t.sel(), Selection::cursor_at(16));
	assert!(t.cmd(EditCommand::DeleteWordBackward));
	assert_eq!(t.ed.text(), "hello big \n");
	assert!(t.cmd(EditCommand::DeleteBackward));
	assert_eq!(t.ed.text(), "hello big\n");
	let outs = t.changes();
	assert!(outs.iter().all(|o| o.kind == EditKind::Delete), "{outs:?}");
	assert!(t.cmd(EditCommand::DeleteToLineStart));
	assert_eq!(t.shape(), "doc(paragraph)");
	assert!(t.cmd(EditCommand::MoveDocEnd { extend: false }));
	assert_eq!(t.sel(), Selection::cursor_at(1));
}

#[test]
fn visual_lines_of_a_wrapped_paragraph() {
	let src = "word ".repeat(80);
	let mut t = mount(src.trim_end());
	let first = t.ed.caret_rect(&t.ui).expect("a caret");
	assert!(t.cmd(EditCommand::MoveLineEnd { extend: false }));
	let wrap = t.sel().head();
	assert!(wrap > 1 && wrap < 400, "the first line ends before the paragraph does: {wrap}");
	let end = t.ed.caret_rect(&t.ui).expect("a caret");
	assert_eq!(end.y, first.y, "the line's end draws on that line");
	assert!(end.x > first.x);
	assert!(t.cmd(EditCommand::MoveLineStart { extend: false }));
	assert_eq!(t.sel(), Selection::cursor_at(1));
	assert!(t.press(Key::Down, Modifiers::default()));
	let second = t.ed.caret_rect(&t.ui).expect("a caret");
	assert!(second.y > first.y, "↓ stays in the paragraph, a line down");
	assert!(t.cmd(EditCommand::MoveLineStart { extend: false }));
	assert_eq!(t.sel(), Selection::cursor_at(wrap), "the second line starts at the wrap");
	assert_eq!(t.ed.caret_rect(&t.ui).map(|r| r.y), Some(second.y));
	assert!(t.press(Key::Up, Modifiers::default()));
	assert_eq!(t.sel(), Selection::cursor_at(1));
}

#[test]
fn motion_scrolls_the_caret_into_view() {
	let src = (0..400).fold(String::new(), |mut s, i| {
		writeln!(s, "paragraph {i}\n").expect("writing to a string");
		s
	});
	let mut t = mount(&src);
	assert!(t.cmd(EditCommand::MoveDocEnd { extend: false }));
	let target = t.ed.scroll_target().expect("scrolled");
	let caret = t.ed.caret_rect(&t.ui).expect("laid out after scrolling");
	assert_eq!(target, caret);
	assert!(caret.y >= 0.0 && caret.bottom() <= 800.0, "{caret:?} is in the scroller");
	let end = t.sel().head();
	assert!(t.cmd(EditCommand::PageUp { extend: false }));
	let up = t.sel().head();
	assert!(up < end, "page up moves the caret up");
	let caret = t.ed.caret_rect(&t.ui).expect("laid out");
	assert!(caret.y >= 0.0 && caret.bottom() <= 800.0, "{caret:?} is in the scroller");
	assert!(t.cmd(EditCommand::MoveDocStart { extend: true }));
	assert_eq!(t.sel(), Selection::text(up, 1));
}

#[test]
fn typing_at_a_gap_cursor_makes_a_paragraph() {
	let mut t = mount("---\n");
	assert_eq!(t.shape(), "doc(horizontal_rule)");
	assert!(t.sel().is_node() || t.sel().is_gap(), "{:?}", t.sel());
	assert!(t.press(Key::Right, Modifiers::default()));
	assert_eq!(t.sel(), Selection::gap(1));
	t.type_text("x");
	assert_eq!(t.shape(), "doc(horizontal_rule, paragraph(\"x\"))");
	t.assert_round_trips();
}

#[test]
fn a_click_on_a_task_box_toggles_one_byte() {
	let mut t = mount("- [ ] task\n");
	let cb = t.find_class("cb").expect("a task box");
	let at = t.center(cb);
	assert!(t.click(at.x, at.y, 1, Modifiers::default()));
	let events = t.ed.take_events();
	let outs: Vec<&Output> = events
		.iter()
		.filter_map(|e| match e {
			EditorEvent::Changed(o) => Some(o),
			_ => None,
		})
		.collect();
	assert_eq!(outs.len(), 1, "{events:?}");
	assert_eq!(outs[0].edits.len(), 1);
	assert_eq!(outs[0].edits[0].range.len(), 1, "one byte: {:?}", outs[0].edits);
	assert_eq!(outs[0].edits[0].text, "x");
	assert!(events.contains(&EditorEvent::ToggleTask(1)), "{events:?}");
	assert_eq!(t.ed.text(), "- [x] task\n");
	let cb = t.find_class("cb").expect("a task box");
	let at = t.center(cb);
	assert!(t.click(at.x, at.y, 1, Modifiers::default()));
	assert_eq!(t.ed.text(), "- [ ] task\n");
}

#[test]
fn clicks_place_the_caret_select_words_and_blocks() {
	let mut t = mount("one two three\n\nnext\n");
	let p = t.find_tag(Tag::P).expect("a paragraph");
	t.ui.update(0.0);
	let r = t.ui.rect_now(p).raw();
	let caret = t.ed.coords_at_pos(&t.ui, 6, 1).expect("laid out");
	assert!(t.click(caret.x, caret.y + caret.h / 2.0, 1, Modifiers::default()));
	assert_eq!(t.sel(), Selection::cursor_at(6));
	assert!(t.click(caret.x, caret.y + caret.h / 2.0, 2, Modifiers::default()));
	assert_eq!(t.sel(), Selection::text(5, 8), "the word `two`");
	assert!(t.click(caret.x, caret.y + caret.h / 2.0, 3, Modifiers::default()));
	assert_eq!(t.sel(), Selection::text(1, 14), "the paragraph's whole text");
	let end = t.ed.coords_at_pos(&t.ui, 20, 1).expect("laid out");
	assert!(t.click(caret.x, caret.y + caret.h / 2.0, 1, Modifiers::default()));
	assert!(t.click(end.x, end.y + end.h / 2.0, 1, shift()));
	assert_eq!(t.sel(), Selection::text(6, 20), "⇧-click extends");
	// A press left of the column selects the block.
	assert!(t.click(r.x - 20.0, caret.y + caret.h / 2.0, 1, Modifiers::default()));
	assert_eq!(t.sel(), Selection::Node { from: 0, to: 15 });
}

#[test]
fn a_drag_selects() {
	let mut t = mount("one two three\n");
	let a = t.ed.coords_at_pos(&t.ui, 2, 1).expect("laid out");
	let b = t.ed.coords_at_pos(&t.ui, 9, 1).expect("laid out");
	t.ui.update(0.0);
	let ui = &mut t.ui;
	assert!(t.ed.pointer_down(
		ui,
		a.x,
		a.y + 2.0,
		PointerButton::Primary,
		1,
		Modifiers::default(),
		&mut PlainViews
	));
	assert!(t.ed.dragging());
	assert!(t.ed.pointer_move(ui, b.x, b.y + 2.0, &mut PlainViews));
	assert!(t.ed.pointer_up());
	assert_eq!(t.sel(), Selection::text(2, 9));
	assert_eq!(t.ed.copy_text().as_deref(), Some("ne two "));
}

#[test]
fn held_drag_tracks_math_fold() {
	for clicks in [1, 2] {
		let mut t = mount("alpha\n\n$$\nx^2\n$$\n\nomega\n");
		let closed_size = t.ed.state().doc.content().size();
		t.cmd(EditCommand::MoveDown { extend: false });
		assert_eq!(t.ed.state().doc.child(1).text_content(), "$$");

		// Press inside "omega" while math is expanded. The press moves
		// the selection outside math and folds it under the held pointer.
		let expanded_size = t.ed.state().doc.content().size();
		let a = t
			.ed
			.coords_at_pos(&t.ui, expanded_size - 3, 1)
			.expect("laid out");
		assert!(t.ed.pointer_down(
			&mut t.ui,
			a.x,
			a.y + a.h / 2.0,
			PointerButton::Primary,
			clicks,
			Modifiers::default(),
			&mut PlainViews,
		));
		assert_eq!(t.ed.state().doc.child(1).kind(), NodeType::MathBlock);
		t.frame();

		let b = t.ed.coords_at_pos(&t.ui, 2, 1).expect("laid out");
		assert!(
			t.ed
				.pointer_move(&mut t.ui, b.x, b.y + b.h / 2.0, &mut PlainViews)
		);
		let expected = if clicks == 1 {
			Selection::text(closed_size - 3, 2)
		} else {
			Selection::text(closed_size - 1, 1)
		};
		assert_eq!(t.sel(), expected);
		assert!(t.ed.pointer_up());
	}
}

#[test]
fn held_drag_tracks_external_refresh_of_open_math() {
	let mut t = mount("alpha\n\n$$\nabcdefghijklmn\n$$\n\nomega\n");
	t.cmd(EditCommand::MoveDown { extend: false });
	let a = t
		.ed
		.coords_at_pos(&t.ui, 17, 1)
		.expect("inside expanded TeX");
	assert!(t.ed.pointer_down(
		&mut t.ui,
		a.x,
		a.y + a.h / 2.0,
		PointerButton::Primary,
		1,
		Modifiers::default(),
		&mut PlainViews,
	));
	assert_eq!(t.sel(), Selection::cursor_at(17));

	// The refresh restores the atom before applying the external change.
	t.ed.read_text(
		&mut t.ui,
		&[(5..5, 1)],
		"alphas\n\n$$\nabcdefghijklmn\n$$\n\nomega\n",
		None,
		&mut PlainViews,
	);
	assert_eq!(t.ed.state().doc.child(1).kind(), NodeType::MathBlock);
	t.frame();

	let b = t.ed.coords_at_pos(&t.ui, 12, 1).expect("inside omega");
	assert!(
		t.ed
			.pointer_move(&mut t.ui, b.x, b.y + b.h / 2.0, &mut PlainViews)
	);
	assert_eq!(t.sel(), Selection::text(10, 12));
	assert!(t.ed.pointer_up());
}

/// Copy takes what the rendered document reads: a table's cells as
/// tab-separated rows (an escaped pipe as the pipe it shows), a code
/// block's text without its fences and list items under their drawn marker.
#[test]
fn copy_takes_tables_as_rows_of_cells_and_code_without_fences() {
	const SRC: &str =
		"- item\n\n| a | b |\n| --- | --- |\n| c \\| d | e |\n\n```tsx\nfunction()\n```\n";
	let mut t = mount(SRC);
	let at = |s: &str| SRC.find(s).expect("in the source");
	let mut copy = |from: usize, to: usize| {
		t.select(from, to);
		t.ed.copy_text()
	};
	assert_eq!(copy(at("item"), at("item") + 4).as_deref(), Some("item"));
	assert_eq!(copy(at("b |"), at("b |") + 1).as_deref(), Some("b"), "inside one cell");
	assert_eq!(copy(at("a |"), at("e |") + 1).as_deref(), Some("a\tb\nc | d\te"));
	let code = at("function");
	assert_eq!(copy(code, code + "function()".len()).as_deref(), Some("function()"));
	assert_eq!(
		copy(at("item"), code + "function()".len()).as_deref(),
		Some("• item\n\na\tb\nc | d\te\n\nfunction()"),
		"whole blocks are written as text too, never from their source"
	);
}

#[test]
fn composition_shows_preedit_then_commits_and_runs_rules() {
	let mut t = mount("");
	let compose = |t: &mut T, text: &str| {
		let input = BeforeInput::Preedit { text: text.to_owned(), cursor: None };
		assert!(t.ed.before_input(&mut t.ui, &input, &mut PlainViews));
	};
	compose(&mut t, "に");
	compose(&mut t, "にほ");
	assert_eq!(t.ed.text(), "", "the document holds no marked text");
	let preedit = t.ed.preedit().expect("composing");
	assert_eq!((preedit.text.as_str(), preedit.pos), ("にほ", 1));
	assert!(t.ed.caret_rect(&t.ui).is_some(), "the marked text shows at the caret");
	assert!(t.changes().is_empty());
	t.type_text("日本");
	assert!(t.ed.preedit().is_none());
	assert_eq!(t.ed.text(), "日本");
	// A composition ending in `# ` runs the heading rule at its end.
	let mut t = mount("");
	compose(&mut t, "# ");
	let commit = BeforeInput::Insert("# ".to_owned());
	assert!(t.ed.before_input(&mut t.ui, &commit, &mut PlainViews));
	assert_eq!(t.shape(), "doc(heading)");
	assert_eq!(t.ed.text(), "# ");
	// An empty preedit cancels.
	compose(&mut t, "x");
	compose(&mut t, "");
	assert!(t.ed.preedit().is_none());
	assert_eq!(t.shape(), "doc(heading)");
}

#[test]
fn a_command_run_while_composing_keeps_the_composition_at_the_caret() {
	let mut t = mount("one two three\n");
	t.select(13, 13);
	let input = BeforeInput::Preedit { text: "に".to_owned(), cursor: None };
	assert!(t.ed.before_input(&mut t.ui, &input, &mut PlainViews));
	assert!(t.cmd(EditCommand::DeleteToLineStart));
	let pos = t.ed.preedit().expect("still composing").pos;
	assert_eq!(pos, t.sel().head(), "the marked text moved with the caret");
	assert!(t.ed.coords_at_pos(&t.ui, pos, 1).is_some());
}

#[test]
fn paste_reads_markdown() {
	let mut t = mount("x\n");
	t.select(1, 1);
	let paste = |t: &mut T, text: &str| {
		let input = BeforeInput::Paste(text.to_owned());
		assert!(t.ed.before_input(&mut t.ui, &input, &mut PlainViews));
	};
	paste(&mut t, "**b** and - item");
	assert_eq!(t.shape(), "doc(paragraph(\"x\", strong(\"b\"), \" and - item\"))");
	let outs = t.changes();
	assert_eq!(outs.last().map(|o| o.kind), Some(EditKind::Paste));
	t.assert_round_trips();

	// Inline content pasted into a line keeps its edge spaces.
	let mut t = mount("Start here\n");
	t.select(5, 5);
	paste(&mut t, " **bold** and x");
	assert_eq!(t.ed.text(), "Start **bold** and x here\n");
	t.assert_round_trips();

	let mut t = mount("");
	paste(&mut t, "**b**\n\n- item");
	assert_eq!(
		t.shape(),
		"doc(paragraph(strong(\"b\")), bullet_list(list_item(paragraph(\"item\"))))"
	);
	t.assert_round_trips();

	// Inside code, plain text.
	let mut t = mount("```\nx\n```\n");
	t.ed.select_offsets(&mut t.ui, 5, 5, &mut PlainViews);
	paste(&mut t, "**b**");
	assert_eq!(t.shape(), "doc(code_block(\"x**b**\"))");
}

#[test]
fn mod_click_on_a_link_opens_it() {
	let mut t = mount("see [the site](https://example.com) now\n");
	let a = t.find_tag(Tag::A).expect("a link");
	let at = t.center(a);
	assert!(t.click(at.x, at.y, 1, mod_key()));
	let events = t.ed.take_events();
	assert!(
		events.contains(&EditorEvent::Open("https://example.com".to_owned(), false)),
		"{events:?}"
	);
	let beside = Modifiers { alt: true, ..mod_key() };
	assert!(t.click(at.x, at.y, 1, beside));
	let events = t.ed.take_events();
	assert!(
		events.contains(&EditorEvent::Open("https://example.com".to_owned(), true)),
		"{events:?}"
	);
	// A plain click places the caret.
	assert!(t.click(at.x, at.y, 1, Modifiers::default()));
	assert!(t.sel().cursor().is_some());
	assert!(t.ed.mark_attributes(MarkType::Link).is_some());
}

#[test]
fn read_text_after_an_undo_restores_tree_and_selection() {
	let mut t = mount("");
	t.type_text("# ");
	assert_eq!(t.ed.text(), "# ");
	t.ed.take_events();
	// The host's undo of the rule's group: `# ` → `\# `, caret after the
	// space.
	t.ed
		.read_text(&mut t.ui, &[(0..0, 1)], "\\# ", Some((3, 3)), &mut PlainViews);
	assert_eq!(t.ed.text(), "\\# ");
	assert_eq!(t.shape(), "doc(paragraph(\"# \"))");
	assert_eq!(t.sel(), Selection::cursor_at(3));
	let events = t.ed.take_events();
	assert!(events.iter().all(|e| !matches!(e, EditorEvent::Changed(_))), "{events:?}");
	assert!(events.contains(&EditorEvent::SelectionChanged));
	// And a change elsewhere maps the caret.
	let mut t = mount("one\n\ntwo\n");
	t.select(8, 8);
	assert_eq!(t.sel(), Selection::cursor_at(9));
	t.ed
		.read_text(&mut t.ui, &[(0..3, 5)], "three\n\ntwo\n", None, &mut PlainViews);
	assert_eq!(t.shape(), "doc(paragraph(\"three\"), paragraph(\"two\"))");
	assert_eq!(t.ed.selection_offsets(), (10, 10));
}

#[test]
fn registered_triggers_match_positions_and_longest_tokens() {
	let triggers = vec![
		Trigger { id: "wiki".into(), text: "[[".into(), start: TriggerStart::Anywhere },
		Trigger { id: "mention".into(), text: "@".into(), start: TriggerStart::WordStart },
		Trigger { id: "emoji".into(), text: ":".into(), start: TriggerStart::LineStart },
	];
	let t = mount("hello [[page");
	assert_eq!(
		find_trigger(&t.ed.state.doc, 13, &triggers),
		Some(("wiki".into(), 7..13, "page".into()))
	);
	let t = mount("a@name");
	assert_eq!(find_trigger(&t.ed.state.doc, 7, &triggers), None);
	let t = mount("a @name");
	assert_eq!(
		find_trigger(&t.ed.state.doc, 8, &triggers),
		Some(("mention".into(), 3..8, "name".into()))
	);
	let t = mount(":smile");
	assert_eq!(
		find_trigger(&t.ed.state.doc, 7, &triggers),
		Some(("emoji".into(), 1..7, "smile".into()))
	);
}

#[test]
fn space_trigger_checks_the_preceding_text_node() {
	let triggers =
		[Trigger { id: "slash".into(), text: "/".into(), start: TriggerStart::SpaceStart }];
	let t = mount("**a**/x");
	assert_eq!(find_trigger(&t.ed.state.doc, 4, &triggers), None);
	let t = mount("**a** /x");
	assert_eq!(
		find_trigger(&t.ed.state.doc, 5, &triggers),
		Some(("slash".into(), 3..5, "x".into()))
	);
}

#[test]
fn slash_opens_filters_and_exits() {
	let mut t = mount("");
	t.type_text("/");
	let event = |events: Vec<EditorEvent>, value: &str| {
		events
			.into_iter()
			.find_map(|e| match e {
				EditorEvent::Trigger { id, range, query } if id == "slash" && query == value => {
					Some(range)
				},
				_ => None,
			})
			.expect("slash trigger")
	};
	let first = event(t.ed.take_events(), "");
	assert_eq!(first.resolve(&t.ed), Some(1..2));
	t.type_text("he");
	assert_eq!(first.resolve(&t.ed), None, "a delayed menu choice no longer owns these bytes");
	let current = event(t.ed.take_events(), "he");
	assert_eq!(current.resolve(&t.ed), Some(1..4));
	assert!(t.press(Key::Escape, Modifiers::default()));
	assert!(
		t.ed
			.take_events()
			.contains(&EditorEvent::TriggerExit { id: "slash".into() })
	);
	t.type_text("a");
	assert!(
		!t.ed
			.take_events()
			.iter()
			.any(|e| matches!(e, EditorEvent::Trigger { .. })),
		"a dismissed trigger stays closed"
	);
	// After a word it does not open; after a space it does.
	let mut t = mount("");
	t.type_text("a/");
	assert!(
		!t.ed
			.take_events()
			.iter()
			.any(|e| matches!(e, EditorEvent::Trigger { .. }))
	);
	t.type_text(" /");
	let next = event(t.ed.take_events(), "");
	assert_eq!(next.resolve(&t.ed), Some(4..5));
	// Leaving the range exits.
	assert!(t.press(Key::Left, Modifiers::default()));
	assert!(t.press(Key::Left, Modifiers::default()));
	assert!(
		t.ed
			.take_events()
			.contains(&EditorEvent::TriggerExit { id: "slash".into() })
	);
}

#[test]
fn backspace_deletes_picked_blocks() {
	let mut t = mount("- a\n- b\n\nc\n\nd\n");
	// A press left of an item selects that item; ⌫ removes it.
	t.ui.update(0.0);
	let left = t.ui.rect_now(t.ed.root()).raw().x - 10.0;
	let at = t.ed.coords_at_pos(&t.ui, 8, 1).expect("laid out");
	assert!(t.click(left, at.y + at.h / 2.0, 1, Modifiers::default()));
	assert_eq!(t.sel(), Selection::Node { from: 6, to: 11 }, "the second item");
	assert!(t.press(Key::Backspace, Modifiers::default()));
	assert_eq!(t.ed.text(), "- a\n\nc\n\nd\n");
	t.assert_round_trips();
	// ⇧↓ grows it over whole blocks; the edit command deletes them all.
	let at = t.ed.coords_at_pos(&t.ui, 8, 1).expect("laid out");
	assert!(t.click(left, at.y + at.h / 2.0, 1, Modifiers::default()));
	assert!(t.press(Key::Down, shift()));
	assert!(t.cmd(EditCommand::DeleteBackward));
	assert_eq!(t.ed.text(), "- a\n");
	assert_eq!(t.changes().last().map(|o| o.kind), Some(EditKind::Delete));
	// A text selection inside one block deletes text as usual.
	let mut t = mount("abc\n");
	t.select(0, 3);
	assert!(t.press(Key::Backspace, Modifiers::default()));
	assert_eq!(t.shape(), "doc(paragraph)");
}

#[test]
fn bolding_words_before_other_marked_text() {
	// Tern's notes fixture: ⌘B over `fixture with` once panicked in the
	// view's incremental update (a destroyed description reused).
	let src = "A fixture with *every* x: **strong**, *emphasis*, y\n";
	let mut t = mount(src);
	t.select(2, 14);
	assert!(t.press(Key::Char('b'), mod_key()));
	assert_eq!(t.ed.text(), "A **fixture with** *every* x: **strong**, *emphasis*, y\n");
	t.assert_round_trips();
}

#[test]
fn chords_and_commands_run_through_the_editor() {
	let mut t = mount("word\n");
	t.select(0, 4);
	assert!(t.press(Key::Char('b'), mod_key()));
	assert_eq!(t.ed.text(), "**word**\n");
	assert!(
		t.ed
			.is_active(crate::edit::commands::core::Active::Mark(MarkType::Strong, None))
	);
	assert!(t.ed.run_chord(&mut t.ui, "italic", &mut PlainViews));
	assert_eq!(t.ed.text(), "***word***\n");
	assert!(t.ed.run_chord(&mut t.ui, "link", &mut PlainViews));
	assert!(
		t.ed
			.take_events()
			.contains(&EditorEvent::LinkCard { href: None })
	);
	let heading = crate::edit::commands::blocks::toggle_heading(2);
	assert!(t.ed.can(&heading));
	assert!(t.ed.run(&mut t.ui, heading, &mut PlainViews).is_some());
	assert_eq!(t.ed.text(), "## ***word***\n");
	assert_eq!(
		t.ed
			.node_attributes(NodeType::Heading)
			.and_then(|a| a.level()),
		Some(2)
	);
	t.ed.set_editable(&mut t.ui, false);
	t.type_text("x");
	assert_eq!(t.ed.text(), "## ***word***\n", "read-only text does not change");
}

#[test]
fn inline_math_converts_on_delimiter_closure_and_reveals_on_caret_reentry() {
	let math = MathInput { single_dollar: true, backslash_parens: true, ..MathInput::default() };
	for text in ["fix $O(n^2)$", r"fix \(O(n^2)\)"] {
		let mut t = mount("");
		t.ed.set_math_input(math);
		t.type_text(text);
		assert_eq!(t.ed.text(), "fix $O(n^2)$");
		assert_eq!(t.ed.state().doc.child(0).child(1).kind(), NodeType::InlineMath);
	}

	// Double `$$` stays text until closing `$$`.
	let mut t = mount("");
	t.type_text("fix $$O(n^2)$");
	assert!(
		t.ed
			.state()
			.doc
			.child(0)
			.content()
			.iter()
			.all(|n| n.kind() != NodeType::InlineMath),
		"must not convert before closing $$"
	);
	t.type_text("$");
	assert_eq!(t.ed.text(), "fix $O(n^2)$");
	assert!(
		t.ed
			.state()
			.doc
			.child(0)
			.content()
			.iter()
			.any(|n| n.kind() == NodeType::InlineMath),
		"converts immediately on $$ closure"
	);
	let _ = t.ed.take_events();

	// Moving caret back in reveals `$$O(n^2)$$` without emitting any text edit.
	t.cmd(EditCommand::MoveLeft { extend: false });
	assert_eq!(t.ed.state().doc.child(0).text_content(), "fix $$O(n^2)$$");
	assert!(
		!t.ed
			.take_events()
			.iter()
			.any(|e| matches!(e, EditorEvent::Changed(_))),
		"passing caret into math does not dirty the document"
	);

	// Moving caret back out without edits restores `InlineMath` cleanly.
	t.cmd(EditCommand::MoveRight { extend: false });
	t.cmd(EditCommand::MoveRight { extend: false });
	assert!(
		t.ed
			.state()
			.doc
			.child(0)
			.content()
			.iter()
			.any(|n| n.kind() == NodeType::InlineMath),
		"leaving math re-renders it"
	);
	assert!(
		!t.ed
			.take_events()
			.iter()
			.any(|e| matches!(e, EditorEvent::Changed(_))),
		"leaving unedited math emits no text edit"
	);

	// Moving caret back in, editing TeX, and leaving commits the updated
	// formula.
	t.cmd(EditCommand::MoveLeft { extend: false });
	t.type_text("+1");
	t.cmd(EditCommand::MoveRight { extend: false });
	t.cmd(EditCommand::MoveRight { extend: false });
	assert_eq!(t.ed.text(), "fix $O(n^2)+1$");
	assert!(
		t.ed
			.state()
			.doc
			.child(0)
			.content()
			.iter()
			.any(|n| n.kind() == NodeType::InlineMath)
	);
}

#[test]
fn escaped_literal_backtick_allows_math_while_code_span_stays_protected() {
	// A paragraph holding an escaped literal backtick (`\`` in Markdown)
	// does not disable the default `$$…$$` conversion later in it.
	let mut t = mount("\\`\n");
	t.cmd(EditCommand::MoveLineEnd { extend: false });
	t.type_text("$$x$$");
	assert_eq!(t.shape(), "doc(paragraph(\"`\", inline_math))");
	t.assert_round_trips();

	// A real code span still takes precedence over dollar math typed in it.
	let mut t = mount("");
	t.ed
		.set_math_input(MathInput { single_dollar: true, ..MathInput::default() });
	t.type_text("`$x$`");
	assert_eq!(t.shape(), "doc(paragraph(code(\"$x$\")))");
	t.assert_round_trips();
}

#[test]
fn math_block_reveals_on_caret_entry_and_folds_back_on_exit() {
	let src = "Top.\n\n$$\nx^2\n$$\n\nBottom.\n";
	let mut t = mount(src);
	assert_eq!(t.ed.state().doc.child(1).kind(), NodeType::MathBlock);
	let _ = t.ed.take_events();

	// Move down from "Top." into the MathBlock: unpacks to `$$` / `x^2` / `$$`
	// without dirtying.
	t.cmd(EditCommand::MoveDown { extend: false });
	assert_eq!(t.ed.state().doc.child(1).kind(), NodeType::Paragraph);
	assert_eq!(t.ed.state().doc.child(1).text_content(), "$$");
	assert_eq!(t.ed.state().doc.child(2).text_content(), "x^2");
	assert_eq!(t.ed.state().doc.child(3).text_content(), "$$");
	assert!(
		!t.ed
			.take_events()
			.iter()
			.any(|e| matches!(e, EditorEvent::Changed(_))),
		"entering math block does not dirty the document"
	);

	// Move back up out of the block without editing: folds back cleanly.
	t.cmd(EditCommand::MoveUp { extend: false });
	t.cmd(EditCommand::MoveUp { extend: false });
	assert_eq!(t.ed.state().doc.child(1).kind(), NodeType::MathBlock);
	assert_eq!(t.ed.text(), src);
	assert!(
		!t.ed
			.take_events()
			.iter()
			.any(|e| matches!(e, EditorEvent::Changed(_))),
		"leaving unedited math block emits no text edit"
	);

	// Enter again, edit `x^2` -> `x^2+y`, and move down out into "Bottom.".
	t.cmd(EditCommand::MoveDown { extend: false });
	t.cmd(EditCommand::MoveLineEnd { extend: false });
	t.type_text("+y");
	t.cmd(EditCommand::MoveDown { extend: false });
	t.cmd(EditCommand::MoveDown { extend: false });
	assert_eq!(t.ed.state().doc.child(1).kind(), NodeType::MathBlock);
	assert_eq!(t.ed.text(), "Top.\n\n$$\nx^2+y\n$$\n\nBottom.\n");
}

#[test]
fn standalone_display_converts_to_a_block_and_reenters() {
	let mut t = mount("");
	t.ed
		.set_math_input(MathInput { standalone_display: true, ..MathInput::default() });
	t.type_text("$$x^2$$");
	let doc = &t.ed.state().doc;
	assert_eq!(doc.child(0).kind(), NodeType::MathBlock);
	assert!(matches!(doc.child(0).attrs(), Attrs::Tex(tex) if &**tex == "x^2"));
	assert_eq!(doc.child_count(), 2);
	assert_eq!(doc.child(1).kind(), NodeType::Paragraph);
	assert_eq!(t.ed.state().selection, Selection::cursor_at(2), "caret after the block");
	assert!(t.ed.text().starts_with("$$\nx^2\n$$\n"));
	t.assert_round_trips();
	let _ = t.ed.take_events();

	// Moving up into the block unpacks it in place without dirtying.
	t.cmd(EditCommand::MoveUp { extend: false });
	assert_eq!(t.ed.state().doc.child(0).kind(), NodeType::Paragraph);
	assert_eq!(t.ed.state().doc.child(0).text_content(), "$$");
	assert_eq!(t.ed.state().doc.child(1).text_content(), "x^2");
	assert_eq!(t.ed.state().doc.child(2).text_content(), "$$");
	assert!(
		!t.ed
			.take_events()
			.iter()
			.any(|e| matches!(e, EditorEvent::Changed(_))),
		"reentering the block does not dirty the document"
	);

	// Edit the text body and move out to fold it back.
	t.type_text("+1");
	t.cmd(EditCommand::MoveDown { extend: false });
	t.cmd(EditCommand::MoveDown { extend: false });
	let doc = &t.ed.state().doc;
	assert_eq!(doc.child(0).kind(), NodeType::MathBlock);
	assert!(matches!(doc.child(0).attrs(), Attrs::Tex(tex) if &**tex == "x^2+1"));
	assert!(t.ed.text().starts_with("$$\nx^2+1\n$$\n"));
	t.assert_round_trips();
}

#[test]
fn disabled_math_input_keeps_typed_formulas_literal() {
	let off = MathInput {
		enabled:            false,
		single_dollar:      true,
		double_dollar:      true,
		backslash_parens:   true,
		backslash_brackets: true,
		standalone_display: true,
	};
	for text in ["$x$", "$$x$$", r"\(x\)", r"\[x\]"] {
		let mut t = mount("");
		t.ed.set_math_input(off);
		t.type_text(text);
		let doc = &t.ed.state().doc;
		assert_eq!(doc.child_count(), 1);
		assert_eq!(doc.child(0).kind(), NodeType::Paragraph, "{text} stays literal");
		assert_eq!(doc.child(0).text_content(), text);
		t.assert_round_trips();
	}
}

#[test]
fn existing_math_edits_regardless_of_input_switches() {
	let mut t = mount("fix $x^2$\n");
	assert_eq!(t.ed.state().doc.child(0).child(1).kind(), NodeType::InlineMath);
	t.ed
		.set_math_input(MathInput { enabled: false, ..MathInput::default() });
	t.select(9, 9);
	t.cmd(EditCommand::MoveLeft { extend: false });
	assert_eq!(t.ed.state().doc.child(0).text_content(), "fix $$x^2$$");
	t.type_text("+1");
	t.cmd(EditCommand::MoveRight { extend: false });
	t.cmd(EditCommand::MoveRight { extend: false });
	assert_eq!(t.ed.state().doc.child(0).child(1).kind(), NodeType::InlineMath);
	assert_eq!(t.ed.text(), "fix $x^2+1$\n");
	t.assert_round_trips();
}

#[test]
fn math_input_settings_apply_after_ime_composition() {
	let commit = |math: MathInput, text: &str| {
		let mut t = mount("");
		t.ed.set_math_input(math);
		let preedit = BeforeInput::Preedit { text: text.to_owned(), cursor: None };
		assert!(t.ed.before_input(&mut t.ui, &preedit, &mut PlainViews));
		let input = BeforeInput::Insert(text.to_owned());
		assert!(t.ed.before_input(&mut t.ui, &input, &mut PlainViews));
		t
	};
	let on = MathInput { single_dollar: true, ..MathInput::default() };
	let t = commit(on, "$x$");
	assert_eq!(t.ed.state().doc.child(0).child(0).kind(), NodeType::InlineMath);
	let off = MathInput { enabled: false, single_dollar: true, ..MathInput::default() };
	let t = commit(off, "$x$");
	assert_eq!(t.ed.state().doc.child(0).kind(), NodeType::Paragraph);
	assert_eq!(t.ed.state().doc.child(0).text_content(), "$x$");
}
