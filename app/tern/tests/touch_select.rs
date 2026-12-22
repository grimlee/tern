//! Which controls a finger reaches and who receives the next keystroke.
//! A terminal selection stays put with the keyboard down; a text field
//! keeps its input through a scope change and a keyboard resize.
//!
//! Replay marked output from the top row so the finger lands on the same
//! text regardless of the machine's shell, prompt and startup notices.

use serde_json::json;
use stencil_harness::{Session, Viewport};
use stencil_window::Json;
use tern::view::Tern;

/// Runs control line `line`; panics on an error.
fn run(session: &mut Session<Tern>, line: &str) -> Option<Json> {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"))
}

/// Feed a completed command's output without waiting for a shell prompt or
/// a directory refresh. OSC 133 keeps the block boundaries selectable.
fn output(dir: &tempfile::TempDir, text: &str) -> String {
	let path = dir.path().join("output.txt");
	let block = format!("\\e[2J\\e[H\\e]133;C\\a{text}\\e]133;D;0\\a");
	std::fs::write(&path, block).expect("write terminal output");
	format!("feed {:?}", path.to_str().expect("test path"))
}

/// A menu mounted above the visible grid can exist without being tappable.
fn assert_tappable(session: &mut Session<Tern>, selector: &str) {
	let ui = &session.app().ui;
	let buttons = ui.query_all(selector).expect("selector");
	let &[button] = buttons.as_slice() else {
		panic!("expected one {selector}, got {}", buttons.len());
	};
	let at = ui.rect_now(button).raw().center();
	assert!(
		ui.hit_test(at.x, at.y)
			.is_some_and(|hit| ui.inclusive_ancestors(hit).any(|el| el == button)),
		"{selector} is not tappable at {at:?}"
	);
}

#[test]
fn a_long_press_selection_in_a_phone_terminal_keeps_the_keyboard_down() {
	let dir = tempfile::tempdir().expect("fixtures and shots");
	let here = env!("CARGO_MANIFEST_DIR");
	let args = vec![String::from("--dir"), String::from(here)];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	let viewport = Viewport { width: 390.0, height: 844.0, scale: 3.0 };
	session
		.open("touch-select", dir.path().to_path_buf(), viewport, false, "")
		.expect("tern boots");
	// The finger holds `error` on the top row, off the path link below.
	let feed = output(
		&dir,
		"error[E0425]: cannot find value `total` in this scope\n --> src/main.rs:12:5\n",
	);
	for line in [
		"phone",
		"home-indicator 34",
		&feed,
		r#"expect "error[E0425]""#,
		"wait 300",
		"touch down 1 40 70",
		"wait 600",
		"touch up 1 40 70",
		"wait 300",
	] {
		run(&mut session, line);
	}
	assert!(session.app().ui.query_all(".ph-typing").unwrap().is_empty(), "the keyboard stays down");
	assert_tappable(&mut session, ".ts-block");
}

#[test]
fn a_tablet_long_press_selects_shell_output_in_the_desktop_layout() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = Session::<Tern>::new(Vec::new()).expect("a GPU and a boot");
	let viewport = Viewport { width: 1180.0, height: 820.0, scale: 2.0 };
	session
		.open("tablet-select", dir.path().to_path_buf(), viewport, false, "")
		.expect("tern boots");
	let feed = output(&dir, &"selectable output\n".repeat(10));
	for line in [
		"phone",
		"layout tiles",
		&feed,
		r#"expect "selectable output""#,
		"wait 300",
		"touch down 1 50 120",
		"wait 600",
		"touch up 1 50 120",
		"wait 300",
	] {
		run(&mut session, line);
	}
	assert_tappable(&mut session, ".ts-copy");
}

fn phone(dir: &tempfile::TempDir) -> Session<Tern> {
	let args = vec![String::from("--dir"), dir.path().to_string_lossy().into_owned()];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	let viewport = Viewport { width: 390.0, height: 844.0, scale: 3.0 };
	session
		.open("phone-input", dir.path().to_path_buf(), viewport, false, "")
		.expect("tern boots");
	run(&mut session, "phone");
	run(&mut session, "ready");
	session
}

fn tap(session: &mut Session<Tern>, selector: &str) {
	let ui = &session.app().ui;
	let node = ui.query_all(selector).unwrap()[0];
	let at = ui.rect_now(node).raw().center();
	tap_at(session, at.x, at.y);
}

fn tap_at(session: &mut Session<Tern>, x: f32, y: f32) {
	run(session, &format!("touch tap 1 {x} {y}"));
	run(session, "wait 300");
}

fn value(session: &mut Session<Tern>, selector: &str) -> String {
	let ui = &session.app().ui;
	ui.input_value(ui.query_all(selector).unwrap()[0])
		.to_owned()
}

fn keyboard_up(session: &mut Session<Tern>) {
	run(session, "home-indicator 0");
	run(session, "size 390 470 3");
	run(session, "wait 700");
}

fn typing(session: &mut Session<Tern>) -> bool {
	let ui = &session.app().ui;
	ui.focused()
		.is_some_and(|node| ui.has_class(node, "tv-input"))
}

#[test]
fn a_tap_on_interactive_console_output_keeps_the_keyboard_input_focused() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	run(&mut session, r#"surface-play "goldens/fixtures/omp-console-minimized.jsonl" until 1"#);
	run(&mut session, "wait 700");
	tap(&mut session, "[data-id='con.screen']");
	assert!(typing(&mut session));
}

/// Play through `frame` and return the command for continuing the recording.
fn play_picker(session: &mut Session<Tern>, name: &str, frame: u32) -> String {
	let play = format!(r#"surface-play "goldens/fixtures/omp-picker-{name}.jsonl""#);
	run(session, &format!("{play} until s:1#{frame}"));
	run(session, "wait 900");
	play
}

#[test]
fn a_slash_command_hands_the_keyboard_to_search_but_not_to_a_choice_list() {
	for (name, before, open, search) in [("sessions", 10, 12, true), ("copy", 69, 70, false)] {
		let dir = tempfile::tempdir().expect("shots");
		let mut session = phone(&dir);
		let play = play_picker(&mut session, name, before);
		tap(&mut session, "[data-role='omp.editor']");
		assert!(typing(&mut session), "{name}: typing the command");
		tap(&mut session, ".ph-strip .sf-item");
		assert!(typing(&mut session), "{name}: picking a suggestion");
		run(&mut session, &format!("{play} from s:1#{before} until s:1#{open}"));
		run(&mut session, "wait 700");
		assert_eq!(typing(&mut session), search, "{name}: keyboard after the command");
	}
}

#[test]
fn a_picker_opened_for_browsing_takes_typing_on_the_first_search_tap() {
	for (name, frame) in [("switch", 4), ("sessions", 12), ("models-search", 16)] {
		let dir = tempfile::tempdir().expect("shots");
		let mut session = phone(&dir);
		play_picker(&mut session, name, frame);
		assert!(!typing(&mut session), "{name}: opening alone must not summon the keyboard");
		tap(&mut session, ".pk-search");
		assert!(typing(&mut session), "{name}: the search has the keyboard");
		keyboard_up(&mut session);
		assert_tappable(&mut session, ".pk-search");
		assert!(typing(&mut session), "{name}: still typing after the keyboard rose");
		if name == "models-search" {
			tap(&mut session, ".pk-segb");
			assert!(typing(&mut session), "changing the scope keeps the keyboard");
			// Replacing the recorded query asks the program to clear its
			// search before forwarding the text, not edit the composer.
			run(&mut session, "key Meta+a");
			run(&mut session, r#"commit "opus""#);
			let state = run(&mut session, "state").unwrap();
			let events = state["focused"]["surface_events"].as_array().unwrap();
			assert!(events.iter().any(|e| e["act"] == "clear"), "{events:?}");
		}
	}
}

#[test]
fn tablet_picker_search_takes_a_tap_above_the_text() {
	for (name, frame) in [("switch", 4), ("sessions", 12)] {
		let dir = tempfile::tempdir().expect("shots");
		let mut session = phone(&dir);
		run(&mut session, "size 1024 768 2");
		run(&mut session, "layout tiles");
		play_picker(&mut session, name, frame);
		let ui = &session.app().ui;
		let field = ui.query_all(".pk-search").unwrap()[0];
		let at = ui.rect_now(field).raw().center();
		run(&mut session, &format!("touch tap 1 {} {}", at.x, at.y - 20.0));
		assert!(typing(&mut session), "{name}: the top of the search row types");
	}
}

#[test]
fn a_tap_below_the_tablet_grip_reaches_the_terminal() {
	let dir = tempfile::tempdir().unwrap();
	let mut session = phone(&dir);
	run(&mut session, "size 1280 800 2");
	run(&mut session, "layout rail");
	run(&mut session, "wait 500");
	let ui = &session.app().ui;
	let grip = ui.rect_now(ui.query_all(".tn-grip").unwrap()[0]).raw();
	tap_at(&mut session, grip.center().x, grip.bottom() + 16.0);
	assert!(typing(&mut session), "the drag target stole a tap on the terminal");
	tap(&mut session, ".tn-grip");
	assert_eq!(run(&mut session, "state").unwrap()["menu"], true);
}

#[test]
fn native_surface_fields_and_program_owned_codes_receive_their_own_input() {
	let dir = tempfile::tempdir().unwrap();
	let mut session = phone(&dir);
	let path = dir.path().join("fields.jsonl");
	let open = json!({"t": 0, "dir": "out", "verb": "o", "body": {"id": "s:1", "mode": "inline"}});
	let frame = json!({"t": 1, "dir": "out", "verb": "f", "body": {"sf": "s:1", "s": 1, "ops": [
		["add", "dock", "s:1", null, {"id": "dock", "k": "col", "c": [
			{"id": "name", "k": "el", "p": {"tag": "input", "placeholder": "Name"}},
			{"id": "note", "k": "el", "p": {"tag": "textarea", "placeholder": "Notes"}},
			{"id": "locked", "k": "otp", "p": {"disabled": true}},
			{"id": "code", "k": "otp", "p": {"text": ""}},
			{"id": "done", "k": "button", "p": {"text": "Done", "actions": {"click": "finish"}}}
		]}]
	]}});
	std::fs::write(&path, format!("{open}\n{frame}\n")).unwrap();
	run(&mut session, &format!("surface-play {path:?} until 1"));
	run(&mut session, "wait 700");
	tap(&mut session, "[data-id='locked'] .sf-otp-cell:nth-child(2)");
	assert!(!typing(&mut session));
	tap(&mut session, "[data-id='code'] .sf-otp-cell:nth-child(2)");
	assert!(typing(&mut session), "the code takes program input");
	for field in ["input.sf-el", "textarea.sf-el"] {
		tap(&mut session, field);
		run(&mut session, r#"commit "local""#);
		assert_eq!(value(&mut session, field), "local", "{field} lost typing to the terminal");
	}

	// Briefly focusing the grid on press would move Done by a whole
	// accessory row and make the finger miss it on release.
	let ui = &session.app().ui;
	let done = ui.query_all("[data-id='done']").unwrap()[0];
	let at = ui.rect_now(done).raw().center();
	run(&mut session, &format!("touch down 1 {} {}", at.x, at.y));
	run(&mut session, "wait 100");
	assert!(!typing(&mut session));
	run(&mut session, &format!("touch up 1 {} {}", at.x, at.y));
	run(&mut session, "wait 300");
	let state = run(&mut session, "state").unwrap();
	let events = state["focused"]["surface_events"].as_array().unwrap();
	assert!(events.iter().any(|e| e["act"] == "finish"), "{events:?}");
}

#[test]
fn mentions_keep_typing_through_a_scope_change_and_insertion() {
	let dir = tempfile::tempdir().unwrap();
	let mut session = phone(&dir);
	let play = r#"surface-play "goldens/fixtures/phone-omp-mention-bar.jsonl""#;
	run(&mut session, &format!("{play} until 1"));
	run(&mut session, "wait 600");
	tap(&mut session, "[data-role='omp.editor']");
	keyboard_up(&mut session);
	run(&mut session, &format!("{play} from 1 until 2"));
	run(&mut session, "wait 900");
	tap(&mut session, ".pk-sb:not(.off)");
	run(&mut session, &format!("{play} from 2 until 3"));
	run(&mut session, "wait 700");
	assert!(typing(&mut session), "switching scopes folded the composer");
	tap(&mut session, ".pk-row.sel");
	let state = run(&mut session, "state").unwrap();
	let events = state["focused"]["surface_events"].as_array().unwrap();
	assert!(events.iter().any(|e| e["act"] == "scope"));
	assert!(events.iter().any(|e| e["ev"] == "activate"));
	assert!(typing(&mut session), "inserting a mention ended typing");
}

#[test]
fn search_decoration_and_scope_taps_keep_the_query_editable() {
	let dir = tempfile::tempdir().unwrap();
	std::fs::create_dir(dir.path().join("src")).expect("create nested folder for search scope");
	let mut session = phone(&dir);
	run(&mut session, "files page src");
	run(&mut session, "wait 600");
	tap(&mut session, ".fb-spill");
	keyboard_up(&mut session);
	run(&mut session, r#"commit "r""#);
	// The folder scope sits between the root and ignored scopes.
	let here = ".fb-chip:nth-child(2):not(:last-child)";
	tap(&mut session, here);
	let ui = &session.app().ui;
	assert_eq!(ui.query_all(".fb-chip[aria-checked='true']").unwrap(), ui.query_all(here).unwrap());
	run(&mut session, r#"commit "s""#);
	assert_eq!(value(&mut session, ".fb-sin"), "rs");
	tap(&mut session, ".fb-spill .ico");
	run(&mut session, r#"commit "t""#);
	assert_eq!(value(&mut session, ".fb-sin"), "rst");
}

#[test]
fn a_phone_editor_key_is_not_a_parked_terminal() {
	let dir = tempfile::tempdir().unwrap();
	let mut session = phone(&dir);
	run(&mut session, "file scratch sample.rs");
	run(&mut session, "file goto 26");
	keyboard_up(&mut session);
	tap_at(&mut session, 220.0, 200.0);
	let before = run(&mut session, "state").unwrap();
	let ui = &session.app().ui;
	let key = ui
		.query_all(".ed-key")
		.unwrap()
		.into_iter()
		.find(|&key| ui.text_content(key) == ")")
		.expect("closing parenthesis");
	let at = ui.rect_now(key).raw().center();
	tap_at(&mut session, at.x, at.y);
	let after = run(&mut session, "state").unwrap();
	assert_eq!(after["focused"]["id"], before["focused"]["id"]);
	assert_ne!(after["file_blocks"][0]["caret"], before["file_blocks"][0]["caret"]);
}

#[test]
fn a_phone_filter_owns_its_whole_row_and_stays_above_the_sheet_footer() {
	let dir = tempfile::tempdir().unwrap();
	let mut session = phone(&dir);
	run(&mut session, "sqlite fixture sample");
	run(&mut session, "wait 700");
	tap(&mut session, ".sqp-filter input");
	run(&mut session, r#"commit "tr""#);
	assert_eq!(value(&mut session, ".sqp-filter input"), "tr", "pane grip stole the press");
	run(&mut session, "sqlite phone table tracks");
	run(&mut session, "sqlite phone filter album_id");
	run(&mut session, "wait 700");
	tap(&mut session, ".sqp-vin");
	run(&mut session, r#"commit "1""#);
	keyboard_up(&mut session);
	assert_tappable(&mut session, ".sqp-vin");
	let ui = &session.app().ui;
	let rect = |sel| ui.rect_now(ui.query_all(sel).unwrap()[0]).raw();
	let field = rect(".sqp-vin");
	let foot = rect(".ps-sheet > .ps-foot");
	assert!(field.y >= 0.0 && field.bottom() <= foot.y, "field {field:?}, footer {foot:?}");
	tap(&mut session, ".sqp-cchip:nth-child(3)");
	run(&mut session, r#"commit "2""#);
	assert_eq!(value(&mut session, ".sqp-vin"), "12");
}

#[test]
fn the_drawer_reveals_a_session_that_moved_to_the_top() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = Session::<Tern>::new(Vec::new()).expect("a GPU and a boot");
	let viewport = Viewport { width: 390.0, height: 550.0, scale: 2.0 };
	session
		.open("drawer", dir.path().to_path_buf(), viewport, false, "")
		.expect("tern boots");
	run(&mut session, "phone");
	run(&mut session, "ready");
	for i in 1..=6 {
		run(&mut session, &format!("session new project{i}"));
		run(&mut session, "ready");
	}
	run(&mut session, "click .ph-menu");
	run(&mut session, "wait 600");
	let ui = &mut session.app().ui;
	let last = *ui.query_all(".dw-space .dw-tab").unwrap().last().unwrap();
	let nav = ui.get_element_by_id("tn-dw-nav").unwrap();
	assert!(ui.rect_now(last).raw().bottom() > ui.rect_now(nav).raw().bottom());
	ui.scroll_into_view(last, stencil_ui::ScrollBlock::Nearest);
	let at = ui.rect(last).raw().center();
	run(&mut session, &format!("click {} {}", at.x, at.y));
	run(&mut session, "wait 600");
	run(&mut session, "click .ph-menu");
	run(&mut session, "wait 600");
	let ui = &session.app().ui;
	let visible = ui.rect_now(nav).raw();
	for selector in [".dw-space.on .dw-sh", ".dw-tab.on"] {
		let row = ui.rect_now(ui.query_all(selector).unwrap()[0]).raw();
		assert!(row.y >= visible.y && row.bottom() <= visible.bottom(), "{selector} off screen");
	}
}
