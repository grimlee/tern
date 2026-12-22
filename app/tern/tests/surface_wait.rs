//! A program mounts its status line in one frame and finishes saving in
//! another.

use serde_json::json;
use stencil_harness::{Session, Viewport};
use tern::view::Tern;

#[test]
fn a_scenario_can_wait_for_a_mounted_node_then_its_dock_text() {
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("save.jsonl");
	let open = json!({"t":0,"dir":"out","verb":"o","body":{"id":"s1","mode":"inline"}});
	let mounted = json!({"t":1000,"dir":"out","verb":"f","body":{"sf":"s1","s":1,"ops":[
		["add","dock","s1",null,{"id":"dock","k":"col","c":[
			{"id":"status","k":"text","p":{"text":"Saving"}}
		]}]
	]}});
	let saved = json!({"t":2000,"dir":"out","verb":"f","body":{"sf":"s1","s":2,"ops":[
		["set","status",{"text":"Saved"}]
	]}});
	std::fs::write(&path, format!("{open}\n{mounted}\n{saved}\n")).unwrap();
	let mut session = Session::<Tern>::new(Vec::new()).unwrap();
	let size = Viewport { width: 800.0, height: 600.0, scale: 1.0 };
	session
		.open("surface-wait", dir.path().to_owned(), size, false, "")
		.unwrap();
	session.control("ready").0.unwrap();
	// A parse error, not a timeout, just as when inspecting the tree.
	let bad = session.control("expect-node [").0.unwrap_err();
	assert_eq!(bad, session.control("tree [").0.unwrap_err());

	session.control("split right").0.unwrap();
	session
		.control(&format!("surface-play {path:?} paced"))
		.0
		.unwrap();
	// A selector still sees the recording after focus moves away.
	session.control("focus left").0.unwrap();
	let selector = ".sf-dock [data-id='status']";
	let status = |session: &mut Session<Tern>| {
		let ui = &session.app().ui;
		ui.query_all(selector)
			.unwrap()
			.first()
			.map(|&node| ui.text_content(node))
	};
	assert_eq!(status(&mut session), None);
	session
		.control(&format!("expect-node {selector:?}"))
		.0
		.unwrap();
	assert_eq!(status(&mut session).as_deref(), Some("Saving"));
	session.control("focus right").0.unwrap();
	session.control("plugins expect Saved").0.unwrap();
	assert_eq!(status(&mut session).as_deref(), Some("Saved"));
}
