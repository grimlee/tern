//! `cx.layout:resize` moves a divider by the cells it asks for, however
//! deeply the split nests and however often a plugin calls it in a row.

use stencil_harness::{Session, Viewport};
use stencil_window::Json;
use tern::{layout::Axis, view::Tern};

/// Runs control line `line`; panics on an error.
fn run(session: &mut Session<Tern>, line: &str) -> Option<Json> {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"))
}

/// Pane `pane`'s grid width once the layout landed, in columns.
fn cols(session: &mut Session<Tern>, pane: u64) -> u64 {
	run(session, "wait 700");
	let state = run(session, "state").expect("pane sizes");
	state["panes"]
		.as_array()
		.expect("panes")
		.iter()
		.find(|p| p["id"] == pane)
		.expect("the pane")["cols"]
		.as_u64()
		.expect("cols")
}

#[test]
fn plugin_resize_moves_a_nested_divider_by_the_cells_asked() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = Session::<Tern>::new(Vec::new()).expect("a GPU and a boot");
	let viewport = Viewport { width: 1600.0, height: 800.0, scale: 2.0 };
	session
		.open("plugin-resize", dir.path().to_path_buf(), viewport, false, "")
		.expect("tern boots");
	// A | (B | C), C focused: C's divider is the inner split's, half the tab.
	for line in ["ready", "split right", "split right"] {
		run(&mut session, line);
	}
	let app = session.app();
	let pane = app.session.focus_id().expect("a focused pane");
	let tab = app.session.tab().expect("a tab");
	let span = tab
		.root
		.nearest_divider(pane, Axis::Row)
		.expect("a divider")
		.span();
	assert!(span < 0.75, "the divider is a nested split's (spans {span} of the tab)");
	let start = cols(&mut session, pane);

	run(&mut session, "carly lua \"assert(cx.layout:resize(cx.session:focused(), 'left', 8))\"");
	let once = cols(&mut session, pane);
	assert_eq!(once, start + 8, "one call of 8 widens the pane by 8 columns");

	// Two calls in one turn, before any frame resizes the grids, add up.
	run(
		&mut session,
		"carly lua \"local p = cx.session:focused(); cx.layout:resize(p, 'left', 4); \
		 cx.layout:resize(p, 'left', 4)\"",
	);
	assert_eq!(cols(&mut session, pane), once + 8, "two calls of 4 widen the pane by 8 columns");
}
