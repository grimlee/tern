//! omp's Work Tape (`omp.tape`): what the keyboard and its doors send the
//! program, which moment the inspector shows as the cursor moves, and what
//! the live edge moving on redraws.

use std::{cell::Cell, rc::Rc};

use serde_json::{Value, json};
use stencil_ui::{EventKind, Key, NodeId};
use tern_surface::Output;

use crate::support::Pane;

/// Two minutes of fleet: `UxDialogs` editing since 0:40, `UxCharts` failing at
/// 1:00 on `cpu.rs:652` after editing until then, a running job.
fn pane() -> Pane {
	let span = |id: &str, t0: u64, t1: Option<u64>, state: &str, label: &str, target: Value| {
		let mut p = json!({"role": "omp.tape.span", "t0": t0, "state": state, "label": label});
		if let Some(t1) = t1 {
			p["t1"] = json!(t1);
		}
		if !target.is_null() {
			p["target"] = target;
		}
		json!({"id": id, "k": "row", "p": p})
	};
	let lane = |id: &str, name: &str, kind: &str, status: &str, spans: Vec<Value>| {
		json!({"id": id, "k": "col", "p": {"role": "omp.tape.lane", "ref": name, "name": name,
			"kind": kind, "status": status}, "c": spans})
	};
	let mut p = Pane::new();
	p.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col"}],
		["add", "layer", "s1", null, {"id": "layer", "k": "col", "c": [
			{"id": "ov", "k": "overlay", "p": {"role": "omp.overlay.tape", "size": "full", "modal": true}, "c": [
				{"id": "tape", "k": "col", "p": {"role": "omp.tape", "start": 0, "now": 120_000, "follow": true}, "c": [
					lane("l1", "UxDialogs", "agent", "running", vec![
						span("l1.0", 40_000, None, "run", "Edit dialog.css", Value::Null),
					]),
					lane("l2", "UxCharts", "agent", "failed", vec![
						span("l2.0", 10_000, Some(60_000), "ok", "Edit cpu.rs",
							json!({"kind": "file", "value": "crates/tern/src/view/charts/cpu.rs"})),
						span("l2.1", 60_000, Some(75_000), "err", "Error · cpu.rs:652",
							json!({"kind": "file", "value": "crates/tern/src/view/charts/cpu.rs", "line": 652})),
					]),
					lane("l3", "bg_7", "job", "running", vec![
						span("l3.0", 30_000, None, "run", "cargo build --release",
							json!({"kind": "job", "value": "bg_7"})),
					]),
				]},
			]},
		]}],
	]));
	p.sync();
	p
}

/// `act` with `value` on the Tape node, as sent.
fn act(act: &str, value: &str) -> Value {
	json!({"ev": "action", "id": "tape", "act": act, "value": value, "sf": "s1"})
}

/// Presses `key` at the focused element and syncs; returns what it handed
/// the host.
fn key(p: &mut Pane, key: Key) -> Vec<Output> {
	p.key(key);
	p.sync();
	p.view.take()
}

/// The text of the first element matching `sel`.
fn text(p: &Pane, sel: &str) -> String {
	let ui = &p.app.ui;
	ui.text_content(ui.query_all(sel).expect("selector")[0])
}

/// Clicks the moment's door; returns what it handed the host.
fn door(p: &mut Pane) -> Vec<Output> {
	let el = p.app.ui.query_all(".sf-tape-door").expect("selector")[0];
	p.click(el);
	p.sync();
	p.view.take()
}

#[test]
fn enter_unfolds_the_selected_lane_and_escape_closes() {
	let mut p = pane();
	// The selection rests on the first lane, the keyboard on the lanes.
	assert_eq!(key(&mut p, Key::Enter), vec![
		Output::Event(act("tray.thread", "UxDialogs")),
		Output::Event(act("fleet.tape", "off")),
	]);
	key(&mut p, Key::Down);
	key(&mut p, Key::Down);
	key(&mut p, Key::Down);
	// ↓ stops at the last lane.
	assert_eq!(key(&mut p, Key::Enter)[0], Output::Event(act("tray.thread", "bg_7")));
	assert_eq!(key(&mut p, Key::Escape), vec![Output::Event(act("fleet.tape", "off"))]);
}

#[test]
fn a_press_beside_its_controls_keeps_the_keys() {
	let mut p = pane();
	// The moment's title is no control: the press must not take the keys.
	let title = p.app.ui.query_all(".sf-tape-insp-title").expect("selector")[0];
	p.click(title);
	p.sync();
	assert_eq!(key(&mut p, Key::Escape), vec![Output::Event(act("fleet.tape", "off"))]);
}

#[test]
fn the_cursor_picks_the_moment_and_its_door() {
	let mut p = pane();
	key(&mut p, Key::Down);
	// At the live edge UxCharts' last span is its error, a door to its line.
	assert_eq!(text(&p, ".sf-tape-insp-title"), "Error · cpu.rs:652");
	assert_eq!(door(&mut p), vec![Output::Open {
		target: "crates/tern/src/view/charts/cpu.rs#L652".into(),
		mods:   Default::default(),
	}]);
	// Two steps back (1:00) is still the error's start; three (0:30) the edit.
	key(&mut p, Key::Left);
	key(&mut p, Key::Left);
	assert_eq!(text(&p, ".sf-tape-time"), "Time cursor · 01:00");
	key(&mut p, Key::Left);
	assert_eq!(text(&p, ".sf-tape-insp-title"), "Edit cpu.rs");
	assert_eq!(door(&mut p), vec![Output::Open {
		target: "crates/tern/src/view/charts/cpu.rs".into(),
		mods:   Default::default(),
	}]);
	// → back to the live edge follows it again.
	for _ in 0..3 {
		key(&mut p, Key::Right);
	}
	let root = p.el("tape").expect("drawn");
	assert!(p.app.ui.has_class(root, "follow"));
}

/// The elements matching `sel`.
fn all(p: &Pane, sel: &str) -> Vec<NodeId> {
	p.app.ui.query_all(sel).expect("selector")
}

#[test]
fn repeated_clicks_zoom_in_without_moving_the_pointer() {
	let mut p = pane();
	let plus = all(&p, ".sf-tape-zin")[0];
	let fit = all(&p, ".sf-tape-fit")[0];
	let whole = text(&p, ".sf-tape-zv");
	for width in [800.0, 375.0] {
		p.app.ui.set_viewport(width, 600.0, 1.0);
		p.sync();
		let at = p.middle(plus);
		for clicks in 1..=3 {
			let before = text(&p, ".sf-tape-zv");
			p.press(at, clicks);
			p.release(at);
			p.sync();
			let shown = text(&p, ".sf-tape-zv");
			assert_ne!(shown, before);
			assert_ne!(shown, whole);
			let center = p.middle(plus);
			assert!((center.x - at.x).abs() < 1.0 && (center.y - at.y).abs() < 1.0);
		}
		p.click(fit);
		p.sync();
		assert_eq!(text(&p, ".sf-tape-zv"), whole);
	}
}

#[test]
fn a_shell_step_breaks_down_into_its_programs_and_the_cursor_follows_them() {
	let cmd = |id: &str, t0: u64, t1: u64, state: &str, label: &str| json!({"id": id, "k": "row", "p": {"role": "omp.tape.cmd", "t0": t0, "t1": t1, "state": state, "label": label}});
	let mut p = Pane::new();
	p.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col"}],
		["add", "layer", "s1", null, {"id": "layer", "k": "col", "c": [
			{"id": "ov", "k": "overlay", "p": {"role": "omp.overlay.tape", "size": "full", "modal": true}, "c": [
				{"id": "tape", "k": "col", "p": {"role": "omp.tape", "start": 0, "now": 120_000, "follow": true}, "c": [
					{"id": "l1", "k": "col", "p": {"role": "omp.tape.lane", "ref": "UxPrefs", "name": "UxPrefs",
						"kind": "agent", "status": "failed"}, "c": [
						{"id": "s0", "k": "row", "p": {"role": "omp.tape.span", "t0": 10_000, "t1": 100_000,
							"state": "err", "label": "Bash cargo · tail · cargo", "tool": "bash"}, "c": [
							cmd("c0", 10_000, 50_000, "ok", "cargo build 2>&1"),
							cmd("c1", 10_000, 50_000, "ok", "tail -3"),
							cmd("c2", 50_000, 99_000, "err", "cargo test prefs"),
						]},
					]},
				]},
			]},
		]}],
	]));
	p.sync();
	let rows = all(&p, ".sf-tape-cmds > .sf-tape-cmd");
	let ui = &p.app.ui;
	let labels: Vec<String> = all(&p, ".sf-tape-cmd-l")
		.into_iter()
		.map(|el| ui.text_content(el))
		.collect();
	assert_eq!(labels, ["cargo build 2>&1", "tail -3", "cargo test prefs"]);
	let state = ui.attr(rows[2], "data-state").and_then(|v| v.text());
	assert_eq!(state.as_deref(), Some("err"));
	// The step's block ticks where each ran.
	let ticks = all(&p, ".sf-tape-span > .sf-tape-cmdtick");
	assert_eq!(ticks.len(), 3);
	// Past the step, nothing runs.
	assert!(all(&p, ".sf-tape-cmd.at").is_empty());

	// A command puts the cursor at its start, marking it: where one ends and
	// the next begins, the one beginning.
	p.click(rows[2]);
	p.sync();
	assert_eq!(text(&p, ".sf-tape-time"), "Time cursor · 00:50");
	assert_eq!(all(&p, ".sf-tape-cmd.at"), [rows[2]]);
	// Two that started together: the first.
	p.click(rows[1]);
	p.sync();
	assert_eq!(text(&p, ".sf-tape-time"), "Time cursor · 00:10");
	assert_eq!(all(&p, ".sf-tape-cmd.at"), [rows[0]]);
}

#[test]
fn a_job_opens_its_output_once_and_closes() {
	let mut p = pane();
	key(&mut p, Key::End);
	key(&mut p, Key::Down);
	key(&mut p, Key::Down);
	// Its span is about the job itself: no door beside the job's own button.
	let ui = &p.app.ui;
	let door = ui.query_all(".sf-tape-door").expect("selector")[0];
	assert!(ui.has_class(door, "sf-hidden"));
	assert_eq!(text(&p, ".sf-tape-open"), "Open job output↵");
	let open = p.app.ui.query_all(".sf-tape-open").expect("selector")[0];
	p.click(open);
	p.sync();
	let sent: Vec<Value> = p
		.view
		.take()
		.into_iter()
		.filter_map(|o| match o {
			Output::Event(ev) => Some(ev),
			_ => None,
		})
		.collect();
	assert_eq!(sent, vec![act("tray.thread", "bg_7"), act("fleet.tape", "off")]);
}

/// An hour (ms).
const HOUR: u64 = 3_600_000;

/// An hour of fleet: `n` agents working 40 s of every minute, the first still
/// at it in its last minute; the live edge at an hour.
fn hour(n: usize) -> Pane {
	let lanes: Vec<Value> = (0..n)
		.map(|l| {
			let spans: Vec<Value> = (0..60u64)
				.map(|s| {
					let t0 = s * 60_000;
					let mut p = json!({"role": "omp.tape.span", "t0": t0, "state": "ok",
						"label": format!("Step {s}")});
					if l == 0 && s == 59 {
						p["state"] = json!("run");
					} else {
						p["t1"] = json!(t0 + 40_000);
					}
					json!({"id": format!("l{l}.{s}"), "k": "row", "p": p})
				})
				.collect();
			let status = if l == 0 { "running" } else { "done" };
			json!({"id": format!("l{l}"), "k": "col", "p": {"role": "omp.tape.lane",
				"ref": format!("a{l}"), "name": format!("Agent{l}"), "kind": "agent",
				"status": status}, "c": spans})
		})
		.collect();
	let mut p = Pane::new();
	p.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col"}],
		["add", "layer", "s1", null, {"id": "layer", "k": "col", "c": [
			{"id": "ov", "k": "overlay", "p": {"role": "omp.overlay.tape", "size": "full", "modal": true}, "c": [
				{"id": "tape", "k": "col", "p": {"role": "omp.tape", "start": 0, "now": HOUR, "follow": true}, "c": lanes},
			]},
		]}],
	]));
	p.sync();
	p
}

/// Moves the live edge to `now` (ms) and syncs `ms` later, delivering the
/// frame's animation events; returns the elements the frame restyled.
fn tick(p: &mut Pane, now: u64, ms: f64) -> u64 {
	p.now += ms;
	p.frame(json!([["set", "tape", {"now": now}]]));
	p.app.ui.take_flush_times();
	p.sync();
	let restyled = p.app.ui.flush_times().restyled;
	p.app.ui.dispatch_pending();
	restyled
}

/// How far (px) span `el` sits from where `t0` belongs on an axis from 0 to
/// `now`, the whole axis showing.
fn misplaced(p: &mut Pane, el: NodeId, t0: u64, now: u64) -> f32 {
	let ui = &mut p.app.ui;
	let strip = ui.parent(el).expect("in its strip");
	let track = ui.parent(strip).expect("in its track");
	let track = ui.rect(track).raw();
	let x = ui.rect(el).raw().x - track.x;
	(x - track.w * (t0 as f32 / now as f32)).abs()
}

#[test]
fn a_ticking_live_edge_leaves_the_spans_alone() {
	let mut p = hour(8);
	let spans = p.app.ui.query_all(".sf-tape-span").expect("selector").len();
	let cancels = Rc::new(Cell::new(0));
	let root = p.el("tape").expect("drawn");
	let seen = Rc::clone(&cancels);
	p.app
		.ui
		.on(root, EventKind::AnimationCancel, move |_, _| seen.set(seen.get() + 1));
	for i in 1..=5 {
		// The live edge moves a fraction of a px: the clock and the axis'
		// labels follow, the 480 spans hold.
		let restyled = tick(&mut p, HOUR + i * 200, 200.0);
		assert!(restyled < spans as u64 / 10, "tick {i} restyled {restyled} of {spans} spans");
	}
	assert_eq!(cancels.get(), 0, "the open span and the running glyphs breathe on");
}

#[test]
fn spans_keep_up_with_the_growing_axis() {
	let mut p = hour(2);
	// Agent1's minute 30: half the axis.
	let el = p.app.ui.query_all(".sf-tape-span").expect("selector")[90];
	let t0 = 30 * 60_000;
	let mut now = HOUR;
	// Second by second, the span drifts by a few px in all.
	for _ in 0..50 {
		now += 1_000;
		tick(&mut p, now, 1_000.0);
	}
	let off = misplaced(&mut p, el, t0, now);
	assert!(off <= 0.51, "{off} px off after drifting");
	// The axis doubling takes it to a quarter at once.
	now = 2 * HOUR;
	tick(&mut p, now, 1_000.0);
	let off = misplaced(&mut p, el, t0, now);
	assert!(off <= 0.51, "{off} px off after a jump");
}
