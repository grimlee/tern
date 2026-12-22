//! Automatic math input follows a setting changed in Settings while a
//! Markdown file is already open: the next delimiter closure uses it.

use std::fs;

use stencil_harness::{Session, Viewport};
use stencil_window::Json;
use tern::view::Tern;

/// Runs control line `line`; panics on an error.
fn run(session: &mut Session<Tern>, line: &str) -> Option<Json> {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"))
}

/// Number of typeset inline math spans in the open Markdown file.
fn math_spans(session: &mut Session<Tern>) -> usize {
	session
		.app()
		.ui
		.query_all(".md .math")
		.expect("the markdown math selector")
		.len()
}

#[test]
fn changed_math_setting_applies_to_the_next_delimiter_closure_in_an_open_editor() {
	let dir = tempfile::tempdir().expect("a scratch directory");
	let path = dir.path().join("notes.md");
	fs::write(&path, "First\n\nThird\n\nFifth\n").expect("write the markdown file");
	let mut session = Session::<Tern>::new(Vec::new()).expect("a GPU and a boot");
	let viewport = Viewport { width: 1280.0, height: 800.0, scale: 1.0 };
	session
		.open("math-input", dir.path().to_path_buf(), viewport, false, "")
		.expect("tern boots");
	let open = format!("file open {:?} split", path.to_string_lossy());
	for line in ["ready", &open, "file goto 1:99", r#"type "$$x$$""#, "wait 100"] {
		run(&mut session, line);
	}
	assert_eq!(math_spans(&mut session), 1, "double-dollar input converts by default");
	run(&mut session, "file goto 3:99");
	run(&mut session, r#"type "$y$""#);
	run(&mut session, "wait 100");
	assert_eq!(math_spans(&mut session), 1, "single-dollar input is off by default");
	let block = session.app().session.focus_id().expect("the file block");
	assert!(!session.app().session.settings.files.math_single_dollar);

	for line in [
		"prefs files",
		"wait 100",
		r#"click "[aria-label='Single dollar math']""#,
		"wait 100",
		"prefs close",
		"wait 100",
	] {
		run(&mut session, line);
	}
	assert!(
		session.app().session.settings.files.math_single_dollar,
		"the switch set the preference"
	);
	assert_eq!(session.app().session.focus_id(), Some(block), "the same file block stays open");

	for line in ["file goto 5:99", r#"type "$z$""#, "wait 100"] {
		run(&mut session, line);
	}
	assert_eq!(
		math_spans(&mut session),
		2,
		"the next delimiter closure in the open editor uses the changed setting"
	);
}
