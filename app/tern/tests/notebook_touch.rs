//! The keyboard and the notebook's own keys both take room from the page.
//! A cell can be taller than what's left: check the caret, not the cell.

use stencil_code::CodeHandle;
use stencil_harness::{Session, Viewport};
use stencil_ui::{NodeId, gfx};
use tern::view::Tern;

fn run(session: &mut Session<Tern>, line: &str) {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"));
}

fn tap(session: &mut Session<Tern>, node: NodeId) {
	let at = session.app().ui.rect_now(node).raw().center();
	run(session, &format!("touch tap 1 {} {}", at.x, at.y));
	run(session, "wait 300");
}

fn caret(session: &mut Session<Tern>, code: CodeHandle) -> gfx::Rect {
	let ui = &mut session.app().ui;
	assert_eq!(ui.focused(), Some(code.root()));
	assert!(!ui.query_all("#panel.ph-typing").unwrap().is_empty(), "keyboard engaged");
	code
		.with(ui, |ui, view, doc| view.caret_box(ui, doc).unwrap())
		.unwrap()
}

fn assert_visible(session: &mut Session<Tern>, code: CodeHandle) {
	let rect = caret(session, code);
	let ui = &session.app().ui;
	let page = ui.rect_now(ui.query_all(".nb-scroll").unwrap()[0]).raw();
	let keys = ui.rect_now(ui.query_all(".nb-keys").unwrap()[0]).raw();
	assert!(
		keys.h > 0.0 && rect.y >= page.y && rect.bottom() <= keys.y,
		"{rect:?}, {page:?}, {keys:?}"
	);
	let at = rect.center();
	assert!(
		ui.hit_test(at.x, at.y)
			.is_some_and(|hit| ui.inclusive_ancestors(hit).any(|n| n == code.root())),
		"caret covered at {rect:?}"
	);
}

#[test]
fn a_phone_notebook_reveals_the_caret_above_the_keys_without_fighting_scroll() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = Session::<Tern>::new(Vec::new()).expect("a GPU and a boot");
	let viewport = Viewport { width: 390.0, height: 844.0, scale: 2.0 };
	session
		.open("notebook-touch", dir.path().to_path_buf(), viewport, false, "")
		.expect("tern boots");
	for line in ["phone", "home-indicator 34", "ready", "notebook fixture tour", "wait 650"] {
		run(&mut session, line);
	}
	let code = CodeHandle::from_root(session.app().ui.query_all(".nb-scroll .ed-code").unwrap()[0]);
	tap(&mut session, code.root());
	run(&mut session, "home-indicator 0");
	run(&mut session, "size 390 420 2");
	run(&mut session, "wait 1000");
	assert_visible(&mut session, code);

	let head = code.view(&session.app().ui).unwrap().primary_head();
	let paren = session.app().ui.query_all(".nb-kscroll .nb-k").unwrap()[1];
	tap(&mut session, paren);
	assert_visible(&mut session, code);
	assert_eq!(code.view(&session.app().ui).unwrap().primary_head(), head + 1);

	run(&mut session, &format!("commit {:?}", "value\n".repeat(26)));
	run(&mut session, "wait 300");
	assert_visible(&mut session, code);
	let ui = &session.app().ui;
	let page = ui.query_all(".nb-scroll").unwrap()[0];
	assert!(ui.box_size(code.root()).h > ui.box_size(page).h, "cell taller than the page");
	run(&mut session, "size 390 342 2");
	run(&mut session, "wait 500");
	assert_visible(&mut session, code);

	run(&mut session, "hover .nb-scroll");
	run(&mut session, "wheel 0 -140");
	run(&mut session, "wait 700");
	let scrolled = caret(&mut session, code);
	assert!(scrolled.y > session.app().ui.rect_now(page).raw().bottom(), "scrolling away sticks");
	run(&mut session, r#"commit "x""#);
	run(&mut session, "wait 300");
	assert_visible(&mut session, code);
}
