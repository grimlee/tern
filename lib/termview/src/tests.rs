use std::sync::Arc;

use parking_lot::Mutex;
use stencil_math::Vec2;
use stencil_ui::{Key, Tag};

use super::{
	fit::grid_size, pointer::grab_hover, typing::commits_as_paste, wheel::in_dock_scroller, *,
};

fn empty_source() -> TermSource {
	Rc::new(RefCell::new(None::<Terminal>))
}

#[test]
fn stylesheet_parses() {
	<stencil_kit::Kit as stencil_ui::Plugin>::register();
	let (_, errors) = stencil_ui::css::parse_stylesheet(SHEET.css, SHEET.name);
	assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn the_back_pill_names_the_live_turn_only_while_the_program_works() {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	<stencil_kit::Kit as stencil_ui::Plugin>::register();
	let mut doc = Document::new();
	doc.add_compiled(&SHEET);
	let body = doc.body();
	let handle = GridHandle::mount(&mut doc, body, empty_source());
	let key = SurfaceId::new(1).unwrap();
	handle.with_grid(&mut doc, |grid, doc| {
		grid.block(doc, key);
		let mark = |top| Mark { top, reply: None, label: Rc::from("prompt") };
		grid.set_marks(key, vec![mark(0.0), mark(40.0)]);
		grid.set_live(doc, true);
		assert!(doc.has_class(grid.root(), "live"));
		assert_eq!(doc.text_content(grid.pill.turn), "turn 2");
		grid.set_live(doc, false);
		assert!(!doc.has_class(grid.root(), "live"));
	});
}

#[test]
fn minimap_and_thumb_reset_when_overflow_ends_or_alt_screen_starts() {
	for alternate in [false, true] {
		<stencil_effects::Effects as stencil_ui::Plugin>::register();
		<stencil_kit::Kit as stencil_ui::Plugin>::register();
		let mut doc = Document::new();
		doc.add_compiled(&SHEET);
		doc.set_viewport(800.0, 600.0, 1.0);
		let body = doc.body();
		let mut grid = Grid::mount(&mut doc, body);
		doc.set_style(grid.root(), "width:800px;height:600px");
		let mut screen = stencil_term::Screen::new(80, 24);
		let key = SurfaceId::new(1).unwrap();
		grid.block(&mut doc, key);
		grid.set_marks(key, vec![Mark { top: 20.0, reply: None, label: Rc::from("prompt") }]);
		grid.surfaces.anchors.push((0, key));
		grid.view.layout = Layout::new(20.0, 0, 24, &[Span { row: 0, rows: 1, h: 1200.0 }], &[]);
		grid.view.view_h = 600.0;
		doc.update(0.0);
		grid.show_bar(&mut doc);
		grid.sync_bar(&mut doc, &screen, None);
		let geometry = |doc: &Document, grid: &Grid| {
			overview::geometry(doc, grid.track.bar).expect("the bar is a rail")
		};
		let shown = geometry(&doc, &grid);
		assert_eq!(grid.track.tick_at.len(), 1);
		assert_eq!(shown.marks.len(), 1);
		assert!(shown.thumb.is_some());
		if alternate {
			screen.feed(b"\x1b[?1049h");
		} else {
			grid.view.layout = Layout::new(20.0, 0, 24, &[], &[]);
		}
		grid.sync_bar(&mut doc, &screen, None);
		assert!(grid.track.tick_at.is_empty());
		assert_eq!(geometry(&doc, &grid), overview::Geometry::default());
		assert_eq!(grid.track.bar_until, 0.0);
		assert!(!doc.has_class(grid.track.bar, "has"));
		assert!(!doc.has_class(grid.track.bar, "marked"));
		assert!(!doc.has_class(grid.track.bar, "on"));
		doc.update(doc.now);
		assert_eq!(
			doc.node(grid.track.bar)
				.style()
				.computed
				.keyword(P::Visibility),
			Some(stencil_ui::css::Keyword::Hidden)
		);
		// Returning to overflow rebuilds live marks and thumb geometry.
		if alternate {
			screen.feed(b"\x1b[?1049l");
		}
		grid.view.layout = Layout::new(20.0, 0, 24, &[Span { row: 0, rows: 1, h: 1200.0 }], &[]);
		grid.sync_bar(&mut doc, &screen, None);
		assert_eq!(grid.track.tick_at.len(), 1);
		assert_eq!(geometry(&doc, &grid), shown);
	}
}

/// A program served nowhere: the test hands the terminal its output.
struct Silent;

impl stencil_term::Link for Silent {
	fn write(&mut self, _bytes: &[u8]) {}

	fn resize(&mut self, _cols: u16, _rows: u16, _width: u16, _height: u16) {}

	fn paste(&mut self, _text: &str, _flavors: Vec<(String, Vec<u8>)>) {}

	fn exit_status(&mut self) -> Option<i32> {
		None
	}

	fn clear(&mut self) {}
}

#[test]
fn a_bar_stays_live_through_its_command_and_the_next_prompt_supersedes_it_in_one_draw() {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	<stencil_kit::Kit as stencil_ui::Plugin>::register();
	let mut doc = Document::new();
	doc.add_compiled(&SHEET);
	doc.set_viewport(800.0, 600.0, 1.0);
	let body = doc.body();
	let mut grid = Grid::mount(&mut doc, body);
	doc.set_style(grid.root(), "width:800px;height:600px");
	grid.adopt_cell(&mut doc, Cell(Metrics { font: 13, w: 8.0, h: 17.0, advance: 8.0 }));
	let inbox = stencil_term::Inbox::new();
	let mut term = Terminal::remote(stencil_term::Screen::new(80, 24), Silent, &inbox);
	// A shell's prompt: the bar first, then the marks around two blank
	// columns.
	let prompt = |bar: &str| format!("\x1b_npp;p;{bar}\x1b\\\x1b]133;A\x07  \x1b]133;B\x07");
	let native =
		|dir: &str| format!(r#"{{"v":1,"left":[{{"k":"dir","t":[{{"t":"{dir}","s":"anchor"}}]}}]}}"#);
	// A transient p10k bar: styled, its prompt `❯ `.
	let transient = r#"{"v":1,"ephemeral":true,"styled":{"left":["three"],"input":"❯ "}}"#;
	// Each shown native bar's directory and whether it is drawn past.
	let shown = |doc: &mut Document, grid: &mut Grid, term: &mut Terminal| {
		term.pump();
		grid.draw(doc, term);
		doc.update(0.0);
		let mut bars: Vec<(String, bool)> = doc
			.query_all(".tv-pb:not(.gone)")
			.expect("selector")
			.into_iter()
			.map(|el| (doc.text_content(el), doc.has_class(el, "past")))
			.collect();
		bars.sort();
		bars
	};
	let at = |dir: &str, past: bool| (dir.to_owned(), past);
	inbox.push(prompt(&native("one")).as_bytes());
	assert_eq!(shown(&mut doc, &mut grid, &mut term), [at("one", false)]);
	// Enter: the command runs and prints under the bar, which looks the same.
	inbox.push(b"ls\r\n\x1b]133;C\x07out\r\n");
	assert_eq!(shown(&mut doc, &mut grid, &mut term), [at("one", false)]);
	// The next prompt: the earlier bar turns past in the same draw.
	inbox.push(b"\x1b]133;D;0\x07");
	inbox.push(prompt(&native("two")).as_bytes());
	assert_eq!(shown(&mut doc, &mut grid, &mut term), [at("one", true), at("two", false)]);
	// A transient bar collapses when superseded: no gap, its prompt kept.
	inbox.push(format!("pwd\r\n\x1b]133;C\x07/\r\n{}", prompt(transient)).as_bytes());
	shown(&mut doc, &mut grid, &mut term);
	let row = term.screen().cursor().expect("a cursor").0;
	let gap = grid.view.layout.gap(i64::from(row));
	inbox.push(format!("pwd\r\n\x1b]133;C\x07/\r\n{}", prompt(&native("four"))).as_bytes());
	assert_eq!(shown(&mut doc, &mut grid, &mut term), [
		at("four", false),
		at("one", true),
		at("two", true)
	]);
	assert!(gap > 0.0, "the live transient bar had a gap");
	assert_eq!(grid.view.layout.gap(i64::from(row)), 0.0, "the collapsed one has none");
	let cells = doc.painted::<Cells>(grid.drawn.rows_el).expect("the cells");
	let runs = cells.frame.rows[usize::from(row)]
		.runs
		.as_deref()
		.expect("drawn");
	let text: String = runs.iter().map(|r| r.text.as_str()).collect();
	assert!(text.starts_with("❯ pwd"), "{text:?}");
	drop(cells);
	// Enter on the empty prompt: the draw after the shell's newline shows
	// the next prompt's bar on the new row already, and the bar above it
	// past; the real prompt then only refreshes it (no frame without a
	// live bar, no shift).
	term.write(b"\r");
	inbox.push(b"\r\n");
	assert_eq!(shown(&mut doc, &mut grid, &mut term), [
		at("four", false),
		at("four", true),
		at("one", true),
		at("two", true)
	]);
	let row = term.screen().cursor().expect("a cursor").0;
	let gap = grid.view.layout.gap(i64::from(row));
	assert!(gap > 0.0, "the predicted bar has its gap");
	// The caret is where the next prompt's input starts already, not at
	// the row's start where the shell's newline left the cursor.
	let caret = |grid: &Grid| grid.cursor.caret.as_ref().and_then(|c| c.at);
	assert_eq!(caret(&grid), Some((row, 2)));
	inbox.push(prompt(&native("four")).as_bytes());
	assert_eq!(shown(&mut doc, &mut grid, &mut term), [
		at("four", false),
		at("four", true),
		at("one", true),
		at("two", true)
	]);
	assert_eq!(term.screen().cursor().expect("a cursor").0, row);
	assert_eq!(grid.view.layout.gap(i64::from(row)), gap, "nothing moved");
	assert_eq!(caret(&grid), Some((row, 2)), "the caret didn't move");
}

#[test]
fn a_shaped_bar_draws_its_blocks_as_shapes_without_powerline_glyphs() {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	<stencil_kit::Kit as stencil_ui::Plugin>::register();
	let mut doc = Document::new();
	doc.add_compiled(&SHEET);
	doc.set_viewport(800.0, 600.0, 1.0);
	let body = doc.body();
	let mut grid = Grid::mount(&mut doc, body);
	doc.set_style(grid.root(), "width:800px;height:600px");
	grid.adopt_cell(&mut doc, Cell(Metrics { font: 13, w: 8.0, h: 17.0, advance: 8.0 }));
	let inbox = stencil_term::Inbox::new();
	let mut term = Terminal::remote(stencil_term::Screen::new(80, 24), Silent, &inbox);
	let bar = r#"{"v":1,"shaped":{"input":"❯ ","left":[{"bg":"236","text":"\u001b[38;5;31m ~/w "},{"bg":"236","text":" main "}],"right":[{"bg":"1","text":" ✘ "}]}}"#;
	inbox.push(format!("\x1b_npp;p;{bar}\x1b\\\x1b]133;A\x07  \x1b]133;B\x07").as_bytes());
	term.pump();
	grid.draw(&mut doc, &mut term);
	doc.update(0.0);
	assert!(
		doc.query_all(".tv-pb:not(.gone)")
			.expect("selector")
			.is_empty(),
		"no chips"
	);
	let cells = doc.painted::<Cells>(grid.drawn.rows_el).expect("the cells");
	let row = cells
		.frame
		.rows
		.iter()
		.find(|row| !row.plates().strips.is_empty())
		.expect("a row with the bar's blocks");
	assert_eq!(row.plates().strips.len(), 2, "both sides");
	let runs = row.runs.as_deref().expect("drawn");
	let text: String = runs.iter().map(|r| r.text.as_str()).collect();
	assert!(text.contains("~/w") && text.contains("main") && text.contains('✘'), "{text:?}");
	assert!(
		!text.chars().any(|c| ('\u{e0a0}'..='\u{e0d7}').contains(&c)),
		"no powerline glyphs: {text:?}"
	);
	let dir = runs
		.iter()
		.find(|r| r.text.contains('~'))
		.expect("the directory");
	let indexed = stencil_term::Color::Indexed;
	assert_eq!((dir.pen.fg, dir.pen.bg), (indexed(31), indexed(236)));
	// A payload without a shape of its own draws Rounded.
	assert_eq!(row.plates().form, stencil_term::PromptShape::Rounded.form());
}

#[test]
fn prompt_jumps_move_a_smooth_view_to_the_marks_and_hold_there() {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	<stencil_kit::Kit as stencil_ui::Plugin>::register();
	let mut doc = Document::new();
	doc.add_compiled(&SHEET);
	doc.set_viewport(800.0, 600.0, 1.0);
	let body = doc.body();
	let mut grid = Grid::mount(&mut doc, body);
	doc.set_style(grid.root(), "width:800px;height:600px");
	grid.set_options(&mut doc, Options { smooth_scroll: true, ..Options::default() });
	grid.adopt_cell(&mut doc, Cell(Metrics { font: 13, w: 8.0, h: 17.0, advance: 8.0 }));
	let inbox = stencil_term::Inbox::new();
	let mut term = Terminal::remote(stencil_term::Screen::new(80, 24), Silent, &inbox);
	// Tern's native prompt: a bar above each prompt, so the view lays
	// its rows out in segments around the bars' gaps.
	let bar = r#"{"v":1,"left":[{"k":"dir","t":[{"t":"~","s":"anchor"}]}]}"#;
	let prompt = format!("\x1b_npp;p;{bar}\x1b\\\x1b]133;A\x07$ \x1b]133;B\x07");
	for n in 0..3 {
		inbox.push(format!("{prompt}cmd{n}\r\n\x1b]133;C\x07").as_bytes());
		for i in 0..30 {
			inbox.push(format!("out{n}-{i}\r\n").as_bytes());
		}
		inbox.push(b"\x1b]133;D;0\x07");
	}
	inbox.push(prompt.as_bytes());
	let frame = |doc: &mut Document, grid: &mut Grid, term: &mut Terminal| {
		term.pump();
		grid.draw(doc, term);
		doc.update(0.0);
		grid.draw(doc, term);
	};
	frame(&mut doc, &mut grid, &mut term);
	assert!(grid.view.pixels, "a smooth view");
	assert!(grid.view.layout.segmented(), "laid out around the bars");
	let top = |term: &Terminal| -> String {
		term
			.screen()
			.runs(0)
			.into_iter()
			.map(|run| run.text)
			.collect()
	};
	assert_eq!(term.screen().display_offset(), 0);
	let jumps = [(-1, "$ cmd2"), (-1, "$ cmd1"), (-1, "$ cmd0"), (1, "$ cmd1"), (-1, "$ cmd0")];
	for (delta, want) in jumps {
		assert!(grid.scroll_to_prompt(&mut doc, &mut term, delta));
		// The next frames keep the view on the prompt.
		frame(&mut doc, &mut grid, &mut term);
		frame(&mut doc, &mut grid, &mut term);
		assert_eq!(top(&term), want, "after {delta}");
	}
	assert!(!grid.scroll_to_prompt(&mut doc, &mut term, -1), "no prompt above the first");
}

/// A flick moves the view on every frame, by that frame's own time. A
/// display refreshes a hair faster than a 120 Hz timer comes due (a
/// phone's every 8.327 ms), which left a timer-stepped coast still on
/// every other frame.
#[test]
fn a_flick_coasts_on_every_frame_of_a_display_a_hair_faster_than_120_hz() {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	<stencil_kit::Kit as stencil_ui::Plugin>::register();
	let mut doc = Document::new();
	doc.add_compiled(&SHEET);
	doc.set_viewport(800.0, 600.0, 1.0);
	let body = doc.body();
	let mut grid = Grid::mount(&mut doc, body);
	doc.set_style(grid.root(), "width:800px;height:600px");
	grid.set_options(&mut doc, Options { smooth_scroll: true, ..Options::default() });
	grid.adopt_cell(&mut doc, Cell(Metrics { font: 13, w: 8.0, h: 17.0, advance: 8.0 }));
	let inbox = stencil_term::Inbox::new();
	let mut term = Terminal::remote(stencil_term::Screen::new(80, 24), Silent, &inbox);
	for i in 0..200 {
		inbox.push(format!("line {i}\r\n").as_bytes());
	}
	term.pump();
	grid.draw(&mut doc, &mut term);
	doc.update(0.0);
	grid.draw(&mut doc, &mut term);
	let mut lift = Event::new(EventKind::PointerUp, grid.root);
	lift.momentum = ScrollPhase::Changed;
	// Toward the history, as a finger flicking down throws it.
	grid.fingers.coast = Some(Coast { speed: -2.0, last: doc.now, lift });
	let (mut at, mut now) = (grid.view.scroll, doc.now);
	for frame in 0..24 {
		now += 8.327;
		doc.set_time(now);
		assert!(grid.tick(&mut doc, Some(&mut term), true), "frame {frame}: it asks for the next");
		assert!(
			grid.view.scroll < at,
			"frame {frame} moved the view: {} from {at}",
			grid.view.scroll
		);
		at = grid.view.scroll;
	}
}

/// A tap on the back pill while a flick still coasts toward the history
/// (a phone's "Latest" right after a fling) ends at the live end: the flick
/// stops instead of scrolling on and dropping the glide back.
#[test]
fn back_to_the_end_stops_a_coasting_flick() {
	for glide in [true, false] {
		<stencil_effects::Effects as stencil_ui::Plugin>::register();
		<stencil_kit::Kit as stencil_ui::Plugin>::register();
		let mut doc = Document::new();
		doc.add_compiled(&SHEET);
		doc.set_viewport(800.0, 600.0, 1.0);
		let body = doc.body();
		let mut grid = Grid::mount(&mut doc, body);
		doc.set_style(grid.root(), "width:800px;height:600px");
		grid.set_options(&mut doc, Options { smooth_scroll: true, ..Options::default() });
		grid.adopt_cell(&mut doc, Cell(Metrics { font: 13, w: 8.0, h: 17.0, advance: 8.0 }));
		let inbox = stencil_term::Inbox::new();
		let mut term = Terminal::remote(stencil_term::Screen::new(80, 24), Silent, &inbox);
		// Prompt bars lay the view out in segments, as a chat's is: the tap
		// glides there.
		let bar = r#"{"v":1,"left":[{"k":"dir","t":[{"t":"~","s":"anchor"}]}]}"#;
		let prompt = format!("\x1b_npp;p;{bar}\x1b\\\x1b]133;A\x07$ \x1b]133;B\x07");
		for n in 0..6 {
			inbox.push(format!("{prompt}cmd{n}\r\n\x1b]133;C\x07").as_bytes());
			for i in 0..30 {
				inbox.push(format!("out{n}-{i}\r\n").as_bytes());
			}
			inbox.push(b"\x1b]133;D;0\x07");
		}
		inbox.push(prompt.as_bytes());
		term.pump();
		grid.draw(&mut doc, &mut term);
		doc.update(0.0);
		grid.draw(&mut doc, &mut term);
		assert!(grid.view.layout.segmented(), "laid out around the bars");
		assert!(grid.follows(), "starts at the live end");
		let mut now = doc.now;
		let mut frames = |doc: &mut Document, grid: &mut Grid, term: &mut Terminal, n: usize| {
			for _ in 0..n {
				now += 8.327;
				doc.set_time(now);
				grid.tick(doc, Some(term), true);
			}
		};
		let mut lift = Event::new(EventKind::PointerUp, grid.root);
		lift.momentum = ScrollPhase::Changed;
		grid.fingers.coast = Some(Coast { speed: -2.0, last: doc.now, lift });
		frames(&mut doc, &mut grid, &mut term, 12);
		assert!(!grid.follows(), "the flick scrolled back");
		assert!(grid.fingers.coast.is_some(), "and coasts on");
		if glide {
			grid.glide_to_end(&mut doc, &mut term);
		} else {
			grid.scroll_to_end(&mut doc, &mut term);
		}
		frames(&mut doc, &mut grid, &mut term, 240);
		assert!(grid.fingers.coast.is_none(), "glide {glide}: the flick stopped");
		assert!(grid.follows(), "glide {glide}: back at the live end");
		assert_eq!(term.screen().display_offset(), 0, "glide {glide}");
	}
}

#[test]
fn typing_into_a_field_in_the_content_keeps_the_view_where_it_is() {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	<stencil_kit::Kit as stencil_ui::Plugin>::register();
	let mut doc = Document::new();
	doc.add_compiled(&SHEET);
	doc.set_viewport(800.0, 600.0, 1.0);
	let body = doc.body();
	let mut grid = Grid::mount(&mut doc, body);
	doc.set_style(grid.root(), "width:800px;height:600px");
	grid.set_options(&mut doc, Options { smooth_scroll: true, ..Options::default() });
	grid.adopt_cell(&mut doc, Cell(Metrics { font: 13, w: 8.0, h: 17.0, advance: 8.0 }));
	let inbox = stencil_term::Inbox::new();
	let mut term = Terminal::remote(stencil_term::Screen::new(80, 24), Silent, &inbox);
	let bar = r#"{"v":1,"left":[{"k":"dir","t":[{"t":"~","s":"anchor"}]}]}"#;
	let prompt = format!("\x1b_npp;p;{bar}\x1b\\\x1b]133;A\x07$ \x1b]133;B\x07");
	for n in 0..3 {
		inbox.push(format!("{prompt}cmd{n}\r\n\x1b]133;C\x07").as_bytes());
		for i in 0..30 {
			inbox.push(format!("out{n}-{i}\r\n").as_bytes());
		}
		inbox.push(b"\x1b]133;D;0\x07");
	}
	inbox.push(prompt.as_bytes());
	let frame = |doc: &mut Document, grid: &mut Grid, term: &mut Terminal| {
		term.pump();
		grid.draw(doc, term);
		doc.update(0.0);
		grid.draw(doc, term);
	};
	frame(&mut doc, &mut grid, &mut term);
	assert!(grid.view.layout.segmented(), "laid out around the bars");
	assert!(grid.scroll_to_prompt(&mut doc, &mut term, -1));
	frame(&mut doc, &mut grid, &mut term);
	frame(&mut doc, &mut grid, &mut term);
	let back = term.screen().display_offset();
	assert!(back > 0, "scrolled back");
	// A focused surface editor outside the dock has the keys (a field
	// in a block): what is typed into it leaves the view where it is.
	let field = grid.root();
	grid.set_caret(&mut doc, Some(field));
	grid.type_bytes(&mut doc, &mut term, b"1");
	frame(&mut doc, &mut grid, &mut term);
	frame(&mut doc, &mut grid, &mut term);
	assert_eq!(term.screen().display_offset(), back, "the view stayed");
	// At the terminal cursor typing follows the live end.
	grid.set_caret(&mut doc, None);
	grid.type_bytes(&mut doc, &mut term, b"2");
	frame(&mut doc, &mut grid, &mut term);
	assert_eq!(term.screen().display_offset(), 0, "back at the live end");
}

/// The composer's caret glides as a stand-in over the dock, unless the
/// host draws it (its editor `.hosted`, `UIKit`'s caret on iPhone and iPad):
/// Tern then shows no caret of its own beside the host's.
#[test]
fn a_hosted_composer_caret_glides_no_stand_in() {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	<stencil_kit::Kit as stencil_ui::Plugin>::register();
	let mut doc = Document::new();
	doc.add_compiled(&SHEET);
	doc.set_viewport(800.0, 600.0, 1.0);
	let body = doc.body();
	let mut grid = Grid::mount(&mut doc, body);
	doc.set_style(grid.root(), "width:800px;height:600px");
	let composer = CursorStyle { glide_ms: 150, ..CursorStyle::PLAIN };
	grid.set_options(&mut doc, Options { composer, ..Options::default() });
	grid.adopt_cell(&mut doc, Cell(Metrics { font: 13, w: 8.0, h: 17.0, advance: 8.0 }));
	let editor = doc.create(Tag::Div);
	doc.add_class(editor, "sf-editor");
	doc.append(grid.dock(), editor);
	let caret = doc.create(Tag::Span);
	doc.add_class(caret, "sf-caret");
	doc.append(editor, caret);
	grid.focus(&mut doc);
	let mut now = 0.0;
	// The caret moves 40 px along its line: whether Tern glides a stand-in.
	let mut glides = |doc: &mut Document, grid: &mut Grid, hosted: bool| {
		doc.toggle_class(editor, "hosted", hosted);
		for left in [0, 40] {
			now += 100.0;
			doc.set_style(
				caret,
				format!("display:inline-block;width:2px;height:17px;margin-left:{left}px"),
			);
			doc.update(now);
			grid.set_caret(doc, Some(caret));
			grid.tick(doc, None, true);
		}
		doc.has_class(caret, "tv-gliding")
	};
	assert!(glides(&mut doc, &mut grid, false), "Tern's caret glides");
	assert!(!glides(&mut doc, &mut grid, true), "the host's caret stands alone");
}

/// The field corrects words at a surface field's caret only (the composer,
/// or a field in the transcript such as omp's ask card), and not at all with
/// autocorrect off, which applies at once to the caret it is at.
#[test]
fn the_composer_spellchecks_unless_autocorrect_is_off() {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	<stencil_kit::Kit as stencil_ui::Plugin>::register();
	let mut doc = Document::new();
	doc.add_compiled(&SHEET);
	doc.set_viewport(800.0, 600.0, 1.0);
	let body = doc.body();
	let mut grid = Grid::mount(&mut doc, body);
	doc.set_style(grid.root(), "width:800px;height:600px");
	grid.adopt_cell(&mut doc, Cell(Metrics { font: 13, w: 8.0, h: 17.0, advance: 8.0 }));
	let caret = doc.create(Tag::Span);
	doc.append(grid.dock(), caret);
	let input = grid.input();
	assert!(!doc.spellchecks(input), "the cells take commands");
	grid.set_caret(&mut doc, Some(caret));
	assert!(doc.spellchecks(input), "the composer takes prose");
	grid.set_options(&mut doc, Options { autocorrect: false, ..Options::default() });
	assert!(!doc.spellchecks(input), "turned off where the caret is");
	grid.set_caret(&mut doc, None);
	grid.set_caret(&mut doc, Some(caret));
	assert!(!doc.spellchecks(input), "and stays off at the composer");
	grid.set_options(&mut doc, Options::default());
	assert!(doc.spellchecks(input), "back on at once");
	grid.set_caret(&mut doc, None);
	assert!(!doc.spellchecks(input), "off at the cells");
	// A field outside the dock takes prose too, and owns the host's text
	// input as the composer does: dictation in an ask card's answer used to
	// see a terminal's input, committed and cleared word by word.
	let card = doc.create(Tag::Span);
	doc.append(grid.root(), card);
	grid.set_caret(&mut doc, Some(card));
	assert!(grid.at_surface_field() && !grid.at_composer());
	assert!(doc.spellchecks(input), "a transcript field takes prose");
	grid.set_caret(&mut doc, None);
	assert!(!grid.at_surface_field() && !doc.spellchecks(input));
}

#[test]
fn the_input_field_follows_the_cursor() {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	<stencil_kit::Kit as stencil_ui::Plugin>::register();
	let mut doc = Document::new();
	doc.add_compiled(&SHEET);
	doc.set_viewport(800.0, 600.0, 1.0);
	let body = doc.body();
	let mut grid = Grid::mount(&mut doc, body);
	doc.set_style(grid.root(), "width:800px;height:600px");
	grid.adopt_cell(&mut doc, Cell(Metrics { font: 13, w: 8.0, h: 17.0, advance: 8.0 }));
	let inbox = stencil_term::Inbox::new();
	let mut term = Terminal::remote(stencil_term::Screen::new(80, 24), Silent, &inbox);
	inbox.push(b"$ ");
	doc.update(0.0);
	grid.focus(&mut doc);
	term.pump();
	grid.draw(&mut doc, &mut term);
	let before = doc.rect(grid.typing.input).raw();
	inbox.push(b"ls");
	term.pump();
	grid.draw(&mut doc, &mut term);
	let after = doc.rect(grid.typing.input).raw();
	assert_eq!([after.x - before.x, after.y - before.y], [16.0, 0.0], "two cells right");
	// Drawn again where it is, the field is left alone.
	let generation = doc.generation();
	grid.place_input(&mut doc);
	assert_eq!(doc.generation(), generation, "nothing marked");
}

#[test]
fn the_cursor_stops_blinking_once_idle_until_typing_or_focus() {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	<stencil_kit::Kit as stencil_ui::Plugin>::register();
	let mut doc = Document::new();
	doc.add_compiled(&SHEET);
	doc.set_viewport(800.0, 600.0, 1.0);
	let body = doc.body();
	let mut grid = Grid::mount(&mut doc, body);
	doc.set_style(grid.root(), "width:800px;height:600px");
	grid.adopt_cell(&mut doc, Cell(Metrics { font: 13, w: 8.0, h: 17.0, advance: 8.0 }));
	let inbox = stencil_term::Inbox::new();
	let mut term = Terminal::remote(stencil_term::Screen::new(80, 24), Silent, &inbox);
	inbox.push(b"$ ");
	doc.update(0.0);
	grid.focus(&mut doc);
	term.pump();
	grid.draw(&mut doc, &mut term);
	let tick = |doc: &mut Document, grid: &mut Grid, term: &mut Terminal, now: f64, window| {
		doc.update(now);
		grid.tick(doc, Some(term), window);
	};
	// The first focused tick restarts the blink (focus gained): at 0, as the
	// focus did.
	tick(&mut doc, &mut grid, &mut term, 0.0, true);
	tick(&mut doc, &mut grid, &mut term, BLINK_MS + 10.0, true);
	assert!(doc.has_class(grid.cursor.el, "off"), "it blinks");
	let past = 21.0 * BLINK_MS + 10.0; // an odd phase starting past the timeout
	tick(&mut doc, &mut grid, &mut term, past, true);
	assert!(!doc.has_class(grid.cursor.el, "off"), "idle, it holds on");
	assert!(doc.has_class(grid.root, "caret-idle"));
	assert!(
		doc.next_timer_due()
			.is_none_or(|due| due >= past + 2.0 * BLINK_MS),
		"and wakes nothing"
	);
	grid.type_bytes(&mut doc, &mut term, b"x");
	assert!(!doc.has_class(grid.root, "caret-idle"), "typing wakes it");
	tick(&mut doc, &mut grid, &mut term, past + BLINK_MS + 10.0, true);
	assert!(doc.has_class(grid.cursor.el, "off"), "and it blinks again");
	// Away from the window past the timeout, then back: it blinks from the
	// refocus.
	tick(&mut doc, &mut grid, &mut term, past + 2.0 * BLINK_MS, false);
	let back = past + 30_000.0;
	tick(&mut doc, &mut grid, &mut term, back, true);
	tick(&mut doc, &mut grid, &mut term, back + BLINK_MS + 10.0, true);
	assert!(doc.has_class(grid.cursor.el, "off"), "the window back, it blinks again");
}

#[test]
fn pointer_option_picks_the_cells_cursor_and_links_keep_the_hand() {
	use stencil_ui::css::Keyword;
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	<stencil_kit::Kit as stencil_ui::Plugin>::register();
	let mut doc = Document::new();
	doc.add_compiled(&SHEET);
	doc.set_viewport(800.0, 600.0, 1.0);
	let body = doc.body();
	let mut grid = Grid::mount(&mut doc, body);
	let cursor = |doc: &mut Document, grid: &Grid| {
		doc.update(doc.now);
		let of = |n: NodeId| doc.node(n).style().computed.keyword(P::Cursor);
		let (root, rows) = (of(grid.root), of(grid.drawn.rows_el));
		assert_eq!(root, rows, "the cells take the grid's pointer");
		root
	};
	assert_eq!(cursor(&mut doc, &grid), Some(Keyword::Text), "the I-beam by default");
	let arrow = Options { pointer: Pointer::Arrow, ..Options::default() };
	grid.set_options(&mut doc, arrow);
	assert_eq!(cursor(&mut doc, &grid), Some(Keyword::Default), "the arrow on a mounted grid");
	doc.toggle_class(grid.root, "url", true);
	assert_eq!(cursor(&mut doc, &grid), Some(Keyword::Pointer), "a link shows the hand");
	doc.toggle_class(grid.root, "url", false);
	grid.set_options(&mut doc, Options::default());
	assert_eq!(cursor(&mut doc, &grid), Some(Keyword::Text), "back to the I-beam");
}

#[test]
fn mouse_tracking_shows_the_arrow_until_shift_bypasses_it() {
	use stencil_ui::css::Keyword;
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	<stencil_kit::Kit as stencil_ui::Plugin>::register();
	let mut doc = Document::new();
	doc.add_compiled(&SHEET);
	doc.set_viewport(800.0, 600.0, 1.0);
	let body = doc.body();
	let mut grid = Grid::mount(&mut doc, body);
	let inbox = stencil_term::Inbox::new();
	let mut term = Terminal::remote(stencil_term::Screen::new(80, 24), Silent, &inbox);
	let mut cursor = |grid: &mut Grid, term: &Terminal, shift: bool| {
		let mut ev = Event::new(EventKind::PointerMove, grid.root);
		ev.mods.shift = shift;
		grab_hover(&mut doc, grid, term, &ev);
		doc.update(doc.now);
		doc.node(grid.drawn.rows_el)
			.style()
			.computed
			.keyword(P::Cursor)
	};
	assert_eq!(cursor(&mut grid, &term, false), Some(Keyword::Text), "no tracking: I-beam");
	for mode in ["1000", "1002", "1003"] {
		inbox.push(format!("\x1b[?{mode}h").as_bytes());
		term.pump();
		assert_eq!(cursor(&mut grid, &term, false), Some(Keyword::Default), "{mode}: arrow");
		assert_eq!(cursor(&mut grid, &term, true), Some(Keyword::Text), "{mode}: ⇧ selects");
		inbox.push(format!("\x1b[?{mode}l").as_bytes());
		term.pump();
		assert_eq!(cursor(&mut grid, &term, false), Some(Keyword::Text), "{mode} off: I-beam");
	}
}

#[test]
fn dock_wheel_goes_to_a_scrollable_popover_only() {
	use stencil_ui::Tag;
	let mut doc = Document::new();
	let css =
		".pop{height:50px;overflow-y:auto}.i{height:100px}.short{height:200px;overflow-y:auto}";
	assert!(doc.add_sheet("t.css", css).is_empty());
	let body = doc.body();
	let dock = doc.create(Tag::Div);
	doc.add_class(dock, "tv-dock");
	doc.append(body, dock);
	let add = |doc: &mut Document, parent: NodeId, class: &str| {
		let n = doc.create(Tag::Div);
		doc.add_class(n, class);
		doc.append(parent, n);
		n
	};
	let pop = add(&mut doc, dock, "pop");
	let item = add(&mut doc, pop, "i");
	let chip = add(&mut doc, dock, "chip");
	// Scrollable, but with nothing to scroll: the wheel stays the terminal's.
	let short = add(&mut doc, dock, "short");
	let line = add(&mut doc, short, "i");
	let outside = add(&mut doc, body, "i");
	doc.update(0.0);
	assert!(in_dock_scroller(&doc, item));
	assert!(!in_dock_scroller(&doc, chip));
	assert!(!in_dock_scroller(&doc, line));
	assert!(!in_dock_scroller(&doc, outside));
}

#[test]
fn grid_size_fits_whole_cells_inside_the_padding() {
	let m = Metrics { font: 12, w: 7.5, h: 17.0, advance: 7.5 };
	let pad = Vec2::new(14.0, 8.0);
	let (w, h) = (2.0f32.mul_add(pad.x, 7.5 * 80.0 + 3.0), 2.0f32.mul_add(pad.y, 17.0 * 24.0));
	assert_eq!(grid_size(w, h, m, pad), Some((80, 24)));
	assert_eq!(grid_size(0.0, h, m, pad), None);
	assert_eq!(grid_size(10.0, 10.0, m, pad), Some((2, 1)));
	// Less padding fits more.
	assert_eq!(grid_size(w, h, m, Vec2::new(10.0, 4.0)), Some((81, 24)));
}

#[test]
fn committed_words_are_typed_and_only_line_breaks_paste() {
	// An input method's word, CJK text or a dictated sentence is typing,
	// in order with the keys after it.
	assert!(!commits_as_paste("this"));
	assert!(!commits_as_paste("你好"));
	assert!(!commits_as_paste("hello there, world"));
	assert!(!commits_as_paste("\n"), "one key is typed as it is");
	assert!(commits_as_paste("ls\nrm -rf x"));
	assert!(commits_as_paste("a\tb"));
}

/// A program that records the input reaching it.
struct Recorder(Arc<Mutex<Vec<u8>>>);

impl stencil_term::Link for Recorder {
	fn write(&mut self, bytes: &[u8]) {
		self.0.lock().extend_from_slice(bytes);
	}

	fn resize(&mut self, _cols: u16, _rows: u16, _width: u16, _height: u16) {}

	fn paste(&mut self, _text: &str, _flavors: Vec<(String, Vec<u8>)>) {}

	fn exit_status(&mut self) -> Option<i32> {
		None
	}

	fn clear(&mut self) {}
}

#[test]
fn extended_function_keys_reach_the_program() {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	<stencil_kit::Kit as stencil_ui::Plugin>::register();
	let mut doc = Document::new();
	let body = doc.body();
	let sent = Arc::new(Mutex::new(Vec::new()));
	let screen = stencil_term::Screen::new(80, 24);
	let inbox = stencil_term::Inbox::new();
	let term = Rc::new(RefCell::new(Terminal::remote(screen, Recorder(sent.clone()), &inbox)));
	let handle = GridHandle::mount(&mut doc, body, term.clone());
	handle.with_grid(&mut doc, |grid, doc| {
		grid.set_options(doc, Options { keyboard: Keyboard::Linux, ..Options::default() });
	});
	let input = handle.get(&doc).unwrap().input();
	let mut key = |code: stencil_ui::Code, mods| {
		let mut ev = Event::new(EventKind::KeyDown, input);
		ev.key = Some(Key::from(code));
		ev.mods = mods;
		keydown(&mut doc, handle.root(), &mut ev);
	};
	let none = Modifiers::default();
	let super_key = Modifiers { secondary: true, ..none };
	key(stencil_ui::Code::F13, none);
	key(stencil_ui::Code::F20, Modifiers { primary: true, ..none });
	key(stencil_ui::Code::F13, super_key);
	assert_eq!(sent.lock().as_slice(), b"\x1b[57376u\x1b[57383;5u");
	term.borrow_mut().screen_mut().feed(b"\x1b[>1u");
	key(stencil_ui::Code::F13, super_key);
	assert!(sent.lock().ends_with(b"\x1b[57376;9u"));
}

/// A Hangul input method ends its composition on ⌃A, then passes the key on
/// as `moveToBeginningOfParagraph:`: the program gets the syllable, then ^A.
/// A ⌃ chord it keeps (a Japanese input method's ⌃K to katakana) sends
/// nothing.
#[test]
fn a_control_chord_ending_a_composition_reaches_the_program_after_it() {
	use stencil_ui::{EditCommand, InputEvent, Physical};
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	<stencil_kit::Kit as stencil_ui::Plugin>::register();
	let mut doc = Document::new();
	let body = doc.body();
	let sent = Arc::new(Mutex::new(Vec::new()));
	let screen = stencil_term::Screen::new(80, 24);
	let inbox = stencil_term::Inbox::new();
	let term = Rc::new(RefCell::new(Terminal::remote(screen, Recorder(sent.clone()), &inbox)));
	let handle = GridHandle::mount(&mut doc, body, term);
	handle.with_grid(&mut doc, |grid, doc| {
		grid.set_options(doc, Options { keyboard: Keyboard::Apple, ..Options::default() });
	});
	let input = handle.get(&doc).unwrap().input();
	doc.focus(input);
	let ctrl = Modifiers { secondary: true, ..Modifiers::default() };
	let down =
		|key| InputEvent::KeyDown { key, mods: ctrl, repeat: false, physical: Physical::default() };
	let preedit = |text: &str| InputEvent::Preedit { text: text.into(), cursor: None };

	doc.handle_input(preedit("한"));
	assert!(!doc.handle_input(down(Key::Char('a'))), "the input method has it first");
	doc.handle_input(preedit(""));
	doc.handle_input(InputEvent::Text("한".into()));
	assert!(doc.handle_input(InputEvent::Command(EditCommand::MoveLineStart { extend: false })));
	assert_eq!(sent.lock().as_slice(), "한\x01".as_bytes());

	sent.lock().clear();
	doc.handle_input(preedit("か"));
	doc.handle_input(down(Key::Char('k')));
	doc.handle_input(preedit("カ"));
	assert!(sent.lock().is_empty(), "the composition goes on");
}

#[test]
fn shift_arrows_select_at_the_shell_but_reach_raw_programs_unmodified() {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	<stencil_kit::Kit as stencil_ui::Plugin>::register();
	let mut doc = Document::new();
	let body = doc.body();
	let sent = Arc::new(Mutex::new(Vec::new()));
	doc.add_compiled(&SHEET);
	doc.set_viewport(800.0, 600.0, 1.0);
	let mut screen = stencil_term::Screen::new(80, 24);
	screen.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07abc");
	let inbox = stencil_term::Inbox::new();
	let term = Rc::new(RefCell::new(Terminal::remote(screen, Recorder(sent.clone()), &inbox)));
	let handle = GridHandle::mount(&mut doc, body, term.clone());
	let root = handle.root();
	doc.set_style(root, "width:800px;height:600px");
	doc.update(0.0);
	handle.with_grid(&mut doc, |grid, doc| {
		grid.adopt_cell(doc, Cell(Metrics { font: 13, w: 8.0, h: 17.0, advance: 8.0 }));
		grid.draw(doc, &mut term.borrow_mut());
	});
	doc.update(0.0);
	let at = handle
		.with_grid(&mut doc, |grid, doc| grid.cell_rect(doc, 0, 3, 1).unwrap().center())
		.unwrap();
	let mut click = Event::new(EventKind::PointerDown, root);
	click.button = PointerButton::Primary;
	click.clicks = 1;
	click.x = at.x;
	click.y = at.y;
	pointerdown(&mut doc, root, &mut click);
	pointerup(&mut doc, root, &click);
	assert_eq!(sent.lock().as_slice(), b"\x1b[D\x1b[D");
	sent.lock().clear();
	let input = handle.get(&doc).unwrap().input();
	let mut shift = |key| {
		let mut ev = Event::new(EventKind::KeyDown, input);
		ev.key = Some(key);
		ev.mods.shift = true;
		keydown(&mut doc, handle.root(), &mut ev);
	};
	shift(Key::Left);
	shift(Key::Left);
	assert_eq!(term.borrow().screen().selection_text().as_deref(), Some("bc"));
	shift(Key::Right);
	assert_eq!(term.borrow().screen().selection_text().as_deref(), Some("c"));
	assert_eq!(sent.lock().as_slice(), b"\x1b[D\x1b[D\x1b[C");
	term.borrow_mut().screen_mut().feed(b"\r\n\x1b]133;C\x07");
	sent.lock().clear();
	shift(Key::Left);
	shift(Key::Right);
	assert_eq!(sent.lock().as_slice(), b"\x1b[1;2D\x1b[1;2C");
}

#[test]
fn windows_right_click_requests_clipboard_even_when_a_cli_tracks_mouse() {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	<stencil_kit::Kit as stencil_ui::Plugin>::register();
	let mut doc = Document::new();
	doc.add_compiled(&SHEET);
	doc.set_viewport(800.0, 600.0, 1.0);
	let body = doc.body();
	let inbox = stencil_term::Inbox::new();
	let term =
		Rc::new(RefCell::new(Terminal::remote(stencil_term::Screen::new(80, 24), Silent, &inbox)));
	let handle = GridHandle::mount(&mut doc, body, term.clone());
	let root = handle.root();
	doc.set_style(root, "width:800px;height:600px");
	handle.with_grid(&mut doc, |grid, doc| {
		grid.set_options(doc, Options { keyboard: Keyboard::Windows, ..Options::default() });
		grid.adopt_cell(doc, Cell(Metrics { font: 13, w: 8.0, h: 17.0, advance: 8.0 }));
	});
	doc.update(0.0);
	let actions = Rc::new(RefCell::new(Vec::new()));
	let out = actions.clone();
	doc.on_action::<TermAction>(root, move |_, action| {
		out.borrow_mut().push(match action {
			TermAction::RequestPaste => "paste",
			TermAction::Menu(_) => "menu",
			_ => return false,
		});
		true
	});
	let mut ev = Event::new(EventKind::PointerDown, root);
	ev.button = PointerButton::Secondary;
	ev.x = 50.0;
	ev.y = 50.0;
	pointerdown(&mut doc, root, &mut ev);
	term.borrow_mut().screen_mut().feed(b"\x1b[?1000h");
	pointerdown(&mut doc, root, &mut ev);
	ev.mods.shift = true;
	pointerdown(&mut doc, root, &mut ev);
	doc.drain_work();
	assert_eq!(&*actions.borrow(), &["paste", "paste", "menu"]);
}

/// What a test policy holds back from its program.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Holds {
	/// Nothing: input goes.
	Nothing,
	/// Every input (an agent starting).
	All,
	/// A Return (a composer that takes no submission yet).
	Return,
}

/// Typing a host holds waits in the grid, drawn at the cursor (⌫ erasing,
/// Return starting the line over), with all typed after it, and reaches the
/// program in typing order as the host lets each go: a Return after the
/// text before it. Ctrl+C discards held typing; Ctrl+D goes after it.
#[test]
fn held_typing_draws_at_the_cursor_and_reaches_the_program_in_order() {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	<stencil_kit::Kit as stencil_ui::Plugin>::register();
	let mut doc = Document::new();
	doc.add_compiled(&SHEET);
	doc.set_viewport(800.0, 600.0, 1.0);
	let body = doc.body();
	let sent = Arc::new(Mutex::new(Vec::new()));
	let screen = stencil_term::Screen::new(80, 24);
	let inbox = stencil_term::Inbox::new();
	let term = Terminal::remote(screen, Recorder(Arc::clone(&sent)), &inbox);
	let source: TermSource = Rc::new(RefCell::new(term));
	let handle = GridHandle::mount(&mut doc, body, source);
	let root = handle.root();
	doc.set_style(root, "width:800px;height:600px");
	handle.with_grid(&mut doc, |grid, doc| {
		grid.set_options(doc, Options { keyboard: Keyboard::Apple, ..Options::default() });
		grid.adopt_cell(doc, Cell(Metrics { font: 13, w: 8.0, h: 17.0, advance: 8.0 }));
	});
	let holds = Rc::new(std::cell::Cell::new(Holds::All));
	let holds_hook = Rc::clone(&holds);
	doc.provide(root, TermPolicy {
		holds: Some(Rc::new(move |_, _, input| match holds_hook.get() {
			Holds::Nothing => false,
			Holds::All => true,
			Holds::Return => matches!(input, Sending::Key(TermKey::Enter, ..)),
		})),
		..TermPolicy::default()
	});
	let input = handle.get(&doc).expect("mounted").input();
	doc.focus(input);
	let key = |doc: &mut Document, key: Key, mods: Modifiers| {
		let mut ev = Event::new(EventKind::KeyDown, input);
		ev.key = Some(key);
		ev.mods = mods;
		keydown(doc, root, &mut ev);
	};
	let text = |doc: &mut Document, text: &str| {
		doc.set_input_value(input, text);
		let ev = Event::new(EventKind::Input, input);
		super::typing::input(doc, root, &ev);
	};
	// The row drawn over the cursor's.
	let drawn = |doc: &mut Document| {
		doc.update(0.0);
		handle
			.with(doc, |grid, doc, term| {
				grid.draw(doc, term.expect("term"));
				let cells = doc.painted::<Cells>(grid.drawn.rows_el).expect("the cells");
				cells.frame.composed.map_or_default(|at| {
					let runs = cells.frame.rows[at].runs.as_deref().unwrap_or_default();
					runs.iter().map(|r| r.text.as_str()).collect::<String>()
				})
			})
			.expect("connected")
	};
	let none = Modifiers::default();
	text(&mut doc, "fix it");
	key(&mut doc, Key::Backspace, none);
	text(&mut doc, "t!");
	assert_eq!(drawn(&mut doc), "fix it!");
	key(&mut doc, Key::Enter, none);
	text(&mut doc, "and");
	assert_eq!(drawn(&mut doc), "and", "a Return starts the line over");
	assert!(sent.lock().is_empty(), "nothing reached the program");
	// The program draws, its composer takes no Return yet: the text before
	// the Return goes, the Return and all after it wait.
	holds.set(Holds::Return);
	release_ready(&mut doc, root);
	assert_eq!(sent.lock().as_slice(), b"fix it\x7ft!");
	text(&mut doc, " more");
	assert_eq!(sent.lock().as_slice(), b"fix it\x7ft!", "behind the Return");
	holds.set(Holds::Nothing);
	release_ready(&mut doc, root);
	assert_eq!(sent.lock().as_slice(), b"fix it\x7ft!\rand more");
	assert!(!handle.get(&doc).expect("mounted").holds());
	assert_eq!(drawn(&mut doc), "");
	let ctrl = Modifiers { secondary: true, ..none };
	// Ctrl+C discards held typing, as at a prompt.
	holds.set(Holds::All);
	text(&mut doc, "oops");
	key(&mut doc, Key::Char('c'), ctrl);
	assert!(!handle.get(&doc).expect("mounted").holds());
	assert!(sent.lock().ends_with(b"and more"), "nothing more went");
	// Ctrl+D goes at once, after what was held.
	text(&mut doc, "x");
	key(&mut doc, Key::Char('d'), ctrl);
	assert!(sent.lock().ends_with(b"x\x04"));
	assert!(!handle.get(&doc).expect("mounted").holds());
}

/// A pane read inside a flow surface's block: the block's view lays out
/// a column of children (`heights`, as styled), a keyed list as a
/// transcript's view mounts its blocks.
struct Reader {
	ui:       Document,
	handle:   GridHandle,
	key:      SurfaceId,
	column:   NodeId,
	children: Vec<NodeId>,
	heights:  Vec<f32>,
}

impl Reader {
	/// Twenty 100 px children, read from 1000 px down the block: the
	/// top of child 10, as the user scrolled there.
	fn new() -> Self {
		Self::with_output(b"$ tool\r\n\x1b_tsp;o;{\"id\":\"s1\",\"mode\":\"flow\"}\x1b\\")
	}

	fn with_output(output: &[u8]) -> Self {
		<stencil_effects::Effects as stencil_ui::Plugin>::register();
		<stencil_kit::Kit as stencil_ui::Plugin>::register();
		let mut ui = Document::new();
		ui.add_compiled(&SHEET);
		ui.set_viewport(800.0, 600.0, 1.0);
		let body = ui.body();
		let config = stencil_term::Config { surfaces: true, ..stencil_term::Config::default() };
		let mut screen = stencil_term::Screen::with_config(80, 24, config);
		screen.feed(output);
		let anchors = screen.anchors();
		assert_eq!(anchors.len(), 1, "the surface's anchor row");
		let key = anchors[0].1;
		let term = Terminal::remote(screen, Silent, &stencil_term::Inbox::new());
		let handle = GridHandle::mount(&mut ui, body, Rc::new(RefCell::new(term)));
		ui.set_style(handle.root(), "width:800px;height:600px");
		let block = handle
			.with_grid(&mut ui, |grid, ui| grid.block(ui, key))
			.expect("mounted");
		let column = ui.create(stencil_ui::Tag::Div);
		ui.set_style(column, "display:flex;flex-direction:column");
		ui.append(block, column);
		let children = (0..20)
			.map(|_| {
				let el = ui.create(stencil_ui::Tag::Div);
				ui.append(column, el);
				el
			})
			.collect();
		ui.sync_items(column, stencil_ui::ItemSelection::Widget, (0..20).map(|k| (k, 0)), |_, _| {
			100.0
		});
		let mut reader = Self { ui, handle, key, column, children, heights: Vec::new() };
		reader.style(|_| 100.0);
		reader.mount();
		reader.settle();
		assert!(reader.grid().view.pos.follow, "a surface first shown follows its end");
		handle
			.with(&mut reader.ui, |grid, ui, term| {
				let to = grid.block_y(key).expect("the block laid out") + 1000.0;
				grid.scroll_to(ui, term.expect("terminal"), to);
			})
			.expect("mounted");
		reader.settle();
		assert!(!reader.grid().view.pos.follow);
		assert_eq!(reader.read(), 1000.0);
		assert_eq!(reader.held(), 1000.0);
		reader
	}

	/// Styles child `i` `h(i)` px tall.
	fn style(&mut self, h: impl Fn(usize) -> f32) {
		self.heights = (0..self.children.len()).map(h).collect();
		for (&el, px) in self.children.iter().zip(&self.heights) {
			self.ui.set_style(el, format!("height:{px}px;flex:none"));
		}
	}

	/// Reports every child mounted, as the view does after a sync.
	fn mount(&mut self) {
		self.ui.set_mounted_items(self.column, 0, &self.children);
	}

	fn grid(&self) -> &Grid {
		self.handle.get(&self.ui).expect("mounted")
	}

	/// Fit after layout and draw when the host would, including when a
	/// held line moves without changing the block's height.
	fn settle(&mut self) {
		let handle = self.handle;
		for _ in 0..4 {
			self.ui.begin_layout_batch();
			self.ui.update(self.ui.now);
			self.ui.finish_layout(|ui| {
				handle
					.with(ui, |grid, ui, term| {
						let term = term.expect("terminal");
						let fit = grid.fit(ui, term);
						if let Some(resize) = fit.resize {
							resize.apply(term);
						}
						if fit.draw || !grid.laid_out(ui) {
							grid.draw(ui, term);
						}
					})
					.expect("mounted");
			});
			if self.grid().laid_out(&self.ui) {
				return;
			}
		}
		panic!("the grid never laid out");
	}

	/// How far down the block the view's top is (px).
	fn read(&self) -> f32 {
		self.grid().block_view(self.key).expect("the block shown").0
	}

	/// The line the reading position is held on, in the block (px).
	fn held(&self) -> f32 {
		let hold = self.grid().view.spot.expect("held in the block");
		self.ui.scroll_anchor(hold.el).expect("the engine holds it")
	}
}

#[test]
fn an_inline_transcript_scrolls_even_when_the_console_tracks_the_mouse() {
	let mut r = Reader::with_output(b"\x1b[?9001h\x1b[?1003;1006h\x1b_tsp;o;{\"id\":\"s1\"}\x1b\\");
	for (dy, expected) in [(-120.0, 880.0), (120.0, 1000.0)] {
		r.handle
			.with(&mut r.ui, |grid, ui, term| {
				let term = term.expect("terminal");
				assert!(term.screen().mouse_reporting());
				grid.options.smooth_scroll = false;
				let ev = Event::new(EventKind::Wheel, grid.root());
				wheel::scroll_by(ui, grid, term, &ev, dy, false);
			})
			.expect("mounted");
		r.settle();
		assert_eq!(r.read(), expected);
	}
}

#[test]
fn a_block_shrinking_for_a_moment_clamps_the_view_and_gives_back_the_content_read() {
	let mut r = Reader::new();
	// The children below the one read collapse: the content ends above
	// where the view was read.
	r.style(|i| if i > 10 { 10.0 } else { 100.0 });
	r.settle();
	let max = r.grid().view.layout.max_scroll(r.grid().view.view_h);
	assert_eq!(r.grid().view.scroll, max, "clamped to the content's end");
	assert!(r.read() < 1000.0);
	assert!(!r.grid().view.pos.follow, "a clamp is no reason to follow the end");
	assert_eq!(r.held(), 1000.0, "the hold stays on what was read");
	r.settle();
	assert_eq!(r.held(), 1000.0);
	assert!(!r.grid().view.pos.follow);
	// The children grow back: on the content read, not at the end the
	// view was clamped to.
	r.style(|_| 100.0);
	r.settle();
	assert_eq!(r.read(), 1000.0);
	assert!(!r.grid().view.pos.follow);
	assert_eq!(r.held(), 1000.0);
}

#[test]
fn the_reading_position_holds_through_content_settling_and_children_remounting() {
	let mut r = Reader::new();
	// A child above settles taller: the view stays on child 10.
	r.style(|i| if i == 5 { 300.0 } else { 100.0 });
	for _ in 0..3 {
		r.settle();
		assert_eq!(r.read(), 1200.0, "on child 10, moved down with it");
	}
	// The view remounts child 10 (a new element) while child 4 settles
	// shorter: still on child 10.
	let read = r.children[10];
	let remounted = r.ui.create(stencil_ui::Tag::Div);
	r.ui
		.insert_before(r.column, remounted, Some(r.children[11]));
	r.ui.remove(read);
	r.children[10] = remounted;
	r.style(|i| match i {
		4 => 50.0,
		5 => 300.0,
		_ => 100.0,
	});
	r.mount();
	r.settle();
	assert_eq!(r.read(), 1150.0);
	assert!(!r.grid().view.pos.follow);
}

#[test]
fn another_document_in_the_block_starts_at_its_end() {
	let mut r = Reader::new();
	// The view shows another list in its place: every child it held
	// went.
	r.ui.sync_items(
		r.column,
		stencil_ui::ItemSelection::Widget,
		(100..120).map(|k| (k, 0)),
		|_, _| 100.0,
	);
	for el in std::mem::take(&mut r.children) {
		r.ui.remove(el);
	}
	r.children = (0..20)
		.map(|_| {
			let el = r.ui.create(stencil_ui::Tag::Div);
			r.ui.append(r.column, el);
			el
		})
		.collect();
	r.style(|_| 100.0);
	r.mount();
	r.settle();
	assert!(r.grid().view.pos.follow, "tail-locked, as a document first shown");
}

#[test]
fn a_scaled_grid_maps_the_pointer_to_the_cell_it_shows() {
	use stencil_ui::css::Keyword;
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	<stencil_kit::Kit as stencil_ui::Plugin>::register();
	let mut ui = Document::new();
	ui.add_compiled(&SHEET);
	ui.set_viewport(800.0, 600.0, 1.0);
	let body = ui.body();
	// A host that shows its grid at half size, as a zoomed-out canvas does.
	let host = ui.create(Tag::Div);
	ui.append(body, host);
	ui.set_style(
		host,
		InlineStyle::new()
			.with(P::Position, Keyword::Absolute)
			.with(P::Left, 40.0)
			.with(P::Top, 20.0)
			.with(P::Width, 640.0)
			.with(P::Height, 400.0)
			.with(P::Transform, Transform::scale(0.5)),
	);
	let mut grid = Grid::mount(&mut ui, host);
	let inbox = stencil_term::Inbox::new();
	let term = Terminal::remote(stencil_term::Screen::new(80, 24), Silent, &inbox);
	// The cell as a fit measures it.
	let m = Metrics { font: grid.sizing.font, w: 8.0, h: 16.0, advance: 8.0 };
	grid.sizing.metrics = Some(m);
	ui.update_painted::<Cells, _>(grid.drawn.rows_el, |cells| cells.frame.metrics = Some(m));
	let origin = ui.rect(grid.drawn.rows_el).raw();
	// The middle of cell (3, 10) where it shows: half its laid-out offset.
	let at = Vec2::new(origin.x + 10.5 * m.w * 0.5, origin.y + 3.5 * m.h * 0.5);
	let cell = grid
		.cell_at(&mut ui, &term, at.x, at.y)
		.map(|(cell, _)| cell);
	assert_eq!(cell, Some((3, 10)));
	let shown = grid.cell_rect(&mut ui, 3, 10, 1).expect("a measured cell");
	assert!((shown.center() - at).length() < 0.01, "the cell shows under the pointer: {shown:?}");
	assert!((shown.w - m.w * 0.5).abs() < 0.01, "at half its width: {shown:?}");
	// A completion belongs to this grid, but paints beyond its clipped pane,
	// at the projected cell rather than its unscaled layout coordinates.
	use stencil_ui::top_layer::{Anchor, AnchorPlacement, InputTrap, LayerTier};
	let (source, rect) = grid.cell_anchor(&ui, 3, 10, 1).unwrap();
	let pop = ui.create(Tag::Div);
	ui.append(host, pop);
	ui.set_style(pop, "width:40px;height:20px");
	ui.show_top_layer(pop, LayerTier::Popover, InputTrap::None);
	ui.set_layer_anchor(
		pop,
		Some(AnchorPlacement {
			anchor: Anchor::Local { node: source, rect, offset: Vec2::ZERO },
			prefer: stencil_ui::placement::Side::Below,
			gap:    4.0,
			margin: 0.0,
		}),
	);
	ui.update(1.0);
	let box_ = ui.rect_now(pop).raw();
	assert!((box_.x - shown.x).abs() < 1.0 && (box_.y - shown.bottom() - 4.0).abs() < 1.0);
	assert_eq!(ui.hit_test(box_.center().x, box_.center().y), Some(pop));
}

#[test]
fn drawing_while_unboxed_keeps_dock_styles_and_reading_hold_until_laid_out() {
	let mut r = Reader::new();
	let handle = r.handle;
	let dock = r.grid().dock();
	let head = r.ui.create(Tag::Div);
	r.ui.set_style(head, "height:40px;flex:none");
	let floor = r.ui.create(Tag::Div);
	r.ui.set_style(floor, "height:80px;flex:none");
	r.ui.append(dock, head);
	r.ui.append(dock, floor);
	handle
		.with_grid(&mut r.ui, |grid, _| {
			grid.set_underlap(Some(24.0));
			grid.set_floor(Some(floor));
		})
		.expect("mounted");
	r.settle();
	r.ui.now += 500.0;
	handle
		.with(&mut r.ui, |grid, ui, term| {
			grid.tick(ui, term, true);
		})
		.expect("mounted");
	let docked_before = r.grid().dock.docked.expect("docked");
	assert!(docked_before.floor >= 39.5, "dock floor measured: {docked_before:?}");
	assert!(!r.grid().dock.rise.live, "scroll-edge rise settled before hiding");

	// Hide the pane (as a hidden tab's `.off` does) so `layout().has_box`
	// clears.
	r.ui
		.set_style(handle.root(), "display:none;width:800px;height:600px");
	r.ui.update(r.ui.now + 16.0);
	assert!(!r.ui.node(handle.root()).layout().has_box);

	// Returning tab removes `display:none` and draws before layout runs.
	r.ui.set_style(handle.root(), "width:800px;height:600px");
	handle
		.with(&mut r.ui, |grid, ui, term| {
			grid.draw(ui, term.expect("terminal"));
		})
		.expect("mounted");
	assert_eq!(
		r.grid().dock.docked,
		Some(docked_before),
		"unboxed pre-layout draw must not clobber dock geometry"
	);
	assert!(!r.grid().dock.rise.live, "unboxed pre-layout draw must not restart rise");
	assert!(!r.grid().view.pos.follow, "unboxed pre-layout draw must keep reading hold");
	assert!(!r.grid().laid_out(&r.ui), "unboxed draw must stay stale until laid out");

	// Post-layout settle restores the exact geometry and reading position.
	r.settle();
	assert!(r.grid().laid_out(&r.ui));
	assert_eq!(r.grid().dock.docked, Some(docked_before));
	assert!(!r.grid().view.pos.follow);
	assert_eq!(r.held(), 1000.0);
}

#[test]
fn conpty_multi_row_block_spans_scrollback_and_keeps_tail_visible() {
	use stencil_term::{Invocation, Lens, LensValue, Lenses, OutputLine, SurfaceEnv};

	struct KeepLens;
	impl Lens for KeepLens {
		fn id(&self) -> &'static str {
			"test.keep"
		}

		fn keeps(&self) -> bool {
			true
		}

		fn line(&mut self, _: &OutputLine) {}

		fn finish(&mut self, _: i32) {}

		fn view(&mut self) -> Option<LensValue> {
			None
		}
	}

	struct KeepLenses;
	impl Lenses for KeepLenses {
		fn open(&self, _: &Invocation<'_>) -> Option<Box<dyn Lens>> {
			Some(Box::new(KeepLens))
		}
	}

	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	<stencil_kit::Kit as stencil_ui::Plugin>::register();
	let mut ui = Document::new();
	ui.add_compiled(&SHEET);
	ui.set_viewport(800.0, 600.0, 1.0);
	let body = ui.body();

	let config = stencil_term::Config {
		scrollback_lines: 200,
		surfaces: true,
		lenses: Some(Arc::new(KeepLenses)),
		..stencil_term::Config::default()
	};
	let mut screen = stencil_term::Screen::with_config(80, 24, config);
	screen.set_surface_env(SurfaceEnv { enabled: true, lenses: true, ..SurfaceEnv::default() });
	screen.feed(b"\x1b[?9001hTOP_PROMPT\r\n");
	screen.feed(b"\x1b]133;C;cmdline=ls\x07");
	for i in 0..50 {
		screen.feed(format!("line-{i:02}\r\n").as_bytes());
	}
	screen.feed(b"\x1b]133;D;0\x07\x1b]133;A\x07$ hit_here");

	let anchors = screen.anchors();
	assert_eq!(anchors.len(), 1, "expected single ConPTY lens anchor");
	let (anchor_row, key) = anchors[0];
	let covered = screen
		.surfaces()
		.get(key)
		.expect("surface present")
		.covered_rows();
	assert!(covered >= 50, "expected >= 50 covered rows, got {covered}");
	let bottom_row = screen.cursor_cell_range().0;
	assert!(bottom_row - anchor_row > 24, "block must span more than one 24-row viewport");

	let term = Rc::new(RefCell::new(Terminal::remote(screen, Silent, &stencil_term::Inbox::new())));
	let handle = GridHandle::mount(&mut ui, body, term.clone());
	ui.set_style(handle.root(), "width:800px;height:600px");
	let child = handle
		.with_grid(&mut ui, |grid, ui| {
			grid.adopt_cell(ui, Cell(Metrics { font: 13, w: 8.0, h: 17.0, advance: 8.0 }));
			let block = grid.block(ui, key);
			let child = ui.create(Tag::Div);
			ui.set_style(child, "height:60px;flex:none");
			ui.append(block, child);
			child
		})
		.expect("mounted");

	let settle_layout = |ui: &mut Document| {
		for _ in 0..4 {
			ui.begin_layout_batch();
			ui.update(ui.now);
			ui.finish_layout(|ui| {
				handle
					.with(ui, |grid, ui, term| {
						let term = term.expect("terminal");
						let fit = grid.fit(ui, term);
						if fit.draw || !grid.laid_out(ui) {
							grid.draw(ui, term);
						}
					})
					.expect("mounted");
			});
			if handle.get(ui).is_some_and(|g| g.laid_out(ui)) {
				return;
			}
		}
		panic!("grid never settled");
	};

	settle_layout(&mut ui);
	handle
		.with(&mut ui, |grid, ui, term| {
			let to = grid.view.layout.top(anchor_row - 1);
			grid.scroll_to(ui, term.expect("terminal"), to);
		})
		.expect("mounted");
	settle_layout(&mut ui);

	// 1) Visible drawn.ranges includes TOP_PROMPT, the block anchor, and the
	//    bottom prompt,
	// skipping every covered trailing row in (anchor_row + 1)..bottom_row.
	// 2) The bottom prompt renders at its slot and carries the cursor caret.
	// 3) Search hit highlight, hit_rect, and pointer range_at all resolve to
	//    bottom_row.
	let (hit_center, slot) = handle
		.with(&mut ui, |grid, ui, term| {
			let term = term.expect("terminal");
			assert!(grid.drawn.ranges.contains(&(anchor_row - 1)));
			assert!(grid.drawn.ranges.contains(&anchor_row));
			assert!(grid.drawn.ranges.contains(&bottom_row));
			for hidden in (anchor_row + 1)..bottom_row {
				assert!(
					!grid.drawn.ranges.contains(&hidden),
					"covered trailing row {hidden} must not be drawn"
				);
			}

			let slot = grid
				.slot_of(bottom_row)
				.expect("bottom_row mapped to a slot");
			{
				let cells = ui
					.painted::<Cells>(grid.drawn.rows_el)
					.expect("painted cells");
				let row_text: String = cells.frame.rows[usize::from(slot)]
					.runs
					.as_deref()
					.expect("slot runs")
					.iter()
					.map(|run| run.text.as_str())
					.collect();
				assert!(row_text.contains("$ hit_here"), "unexpected slot text: {row_text:?}");
			}
			assert_eq!(
				grid
					.cursor
					.caret
					.as_ref()
					.and_then(|c| c.at)
					.map(|(r, _)| r),
				Some(slot),
				"cursor caret must sit on bottom_row slot"
			);

			grid.set_hit(ui, term, Some((bottom_row, 2, 8)));
			let cells = ui
				.painted::<Cells>(grid.drawn.rows_el)
				.expect("painted cells");
			assert_eq!(cells.frame.hit, Some((slot, 2, 8)));
			drop(cells);

			let rect = grid.hit_rect(ui).expect("hit_rect present");
			let center = (rect.x + rect.w * 0.5, rect.y + rect.h * 0.5);
			let ((hit_row, hit_col), _) = grid
				.range_at(ui, term, center.0, center.1)
				.expect("range_at hits bottom_row");
			assert_eq!(hit_row, bottom_row);
			assert!((2..10).contains(&hit_col), "expected col inside 'hit_here', got {hit_col}");
			(center, slot)
		})
		.expect("mounted");

	// Re-verify hit_center from outside and range selection on bottom_row.
	let _ = (hit_center, slot);
	term
		.borrow_mut()
		.screen_mut()
		.select_range((bottom_row, 2), (bottom_row, 9));
	assert_eq!(term.borrow().screen().selection_text().as_deref(), Some("hit_here"));

	// 5) Expand the block taller than the viewport so scroll > 0 is valid, then
	//    scroll
	// into the middle of the multi-row block and confirm it settles past covered
	// trailing rows without falling into any hidden row or snapping back.
	ui.set_style(child, "height:620px;flex:none");
	settle_layout(&mut ui);
	handle
		.with(&mut ui, |grid, ui, term| {
			let term = term.expect("terminal");
			let mid = grid.tail() - 5.0;
			assert!(mid > grid.view.layout.top(anchor_row));
			grid.scroll_to(ui, term, mid);
			grid.draw(ui, term);
			assert!(!grid.view.pos.follow);
			assert_eq!(grid.view.layout.at(grid.view.scroll).0, anchor_row);
			assert_eq!(term.screen().display_offset(), 0);
			assert_eq!(grid.view.pos.lead, anchor_row);
			assert!(grid.drawn.ranges.contains(&anchor_row));
			assert!(grid.drawn.ranges.contains(&bottom_row));
			for hidden in (anchor_row + 1)..bottom_row {
				assert!(!grid.drawn.ranges.contains(&hidden));
			}
		})
		.expect("mounted");
}
