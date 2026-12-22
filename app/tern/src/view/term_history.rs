//! Command history on the phone: Tern's own block log and the History
//! sheet over it (`.ta-hist`, `styles/term-actions.css`).
//!
//! Every command a shell reports finished (OSC 133;D, the session's
//! `command_finished` event) goes into the log with where it ran (host and
//! directory), its exit status and when ([`events`]). The sheet ([`open`]:
//! hold ↑ on the key row; Command History… in the Terminal Actions sheet)
//! lists it newest first, scoped to the focused pane's folder first, with
//! Everywhere a tap away, and a search field that filters as you type. Each
//! row shows the command (mono), a ⊗ chip with a failed command's status or
//! a check for a clean exit, and its age.
//!
//! A tap only stages the command on the prompt (the line is replaced, not
//! run); running it takes a deliberate swipe or menu choice: swipe a row
//! left to reveal Insert and Run (a full swipe past [`COMMIT`] of the row
//! inserts, with a rigid impact as it crosses), or hold it for a menu with
//! Insert, Run, Copy and Delete.

use std::{
	path::PathBuf,
	rc::Rc,
	time::{Duration, Instant},
};

use serde_json::{Value, json};
use stencil_i18n::tr;
use stencil_kit::MenuItem;
use stencil_math::Vec2;
use stencil_ui::{
	Document, Event, NodeId, PointerButton, Tag,
	css::{Property as P, Transform},
	ui,
};
use tern_icons::Icon;

use super::{
	Tern, menus, phone, phone_sheet,
	touch::{self, Haptic},
};
use crate::session::hosts::{HostId, host_of};

/// How many commands the log keeps.
const MAX: usize = 1000;
/// How far a row travels across before it swipes rather than scrolls (px).
const SLOP: f32 = 8.0;
/// A row swiped past this share of its width inserts on release.
const COMMIT: f32 = 0.6;
/// The revealed Insert and Run buttons' width together (px).
const ACTIONS_W: f32 = 168.0;
/// Readline's end of line then kill to its start: clears the prompt's line
/// before a staged command (zsh's ZLE and bash's readline alike).
const CLEAR_LINE: &[u8] = b"\x05\x15";

/// A finished command in the log.
#[derive(Clone, Debug)]
struct Entry {
	/// The command line.
	line:   String,
	/// The host it ran on.
	host:   HostId,
	/// The directory it ran in.
	dir:    PathBuf,
	/// Its exit status.
	status: i32,
	/// When it finished.
	at:     Instant,
}

/// The log and the open History sheet (a field of the app).
#[derive(Default)]
pub struct History {
	/// The commands, oldest first; a command run again in the same place
	/// moves to the end.
	log:   Vec<Entry>,
	/// The open sheet's page.
	sheet: Option<Sheet>,
}

/// The History page as it shows.
struct Sheet {
	/// The pane its commands go to.
	pane:  u64,
	/// The pane's place: host and directory.
	place: (HostId, PathBuf),
	/// Everywhere rather than this folder.
	all:   bool,
	/// The search field.
	query: NodeId,
	/// The scope buttons: this folder, Everywhere.
	scope: [NodeId; 2],
	/// The list of rows.
	list:  NodeId,
}

/// Touch swipe state stored on [`Sheet::list`].
#[derive(Default)]
struct DragState {
	/// The row a finger swipes.
	swipe: Option<Swipe>,
	/// The row left swiped open (its face).
	open:  Option<NodeId>,
	/// The last lift ended a swipe: the click it makes is not a tap.
	swept: bool,
}

/// A finger on a row's face.
#[derive(Clone, Copy, Debug)]
struct Swipe {
	/// The face.
	face:    NodeId,
	/// Where it landed.
	start:   Vec2,
	/// How far the face sat when it landed (0 or −[`ACTIONS_W`]).
	from:    f32,
	/// The face's offset now.
	at:      f32,
	/// It moved across past [`SLOP`]: a swipe.
	swiping: bool,
	/// It is past [`COMMIT`].
	commit:  bool,
	/// The row's width.
	width:   f32,
}

/// Logs the commands among the session's `events` that finished.
pub fn events(app: &mut Tern, events: &[crate::plugins::Event]) {
	for event in events {
		let crate::plugins::Event::CommandFinished { pane, line, status, .. } = event else {
			continue;
		};
		let line = line.trim();
		if line.is_empty() {
			continue;
		}
		let Some(dir) = app.session.pane(*pane).map(|p| p.dir.path.clone()) else {
			continue;
		};
		record(&mut app.history.log, Entry {
			line: line.to_owned(),
			host: host_of(*pane),
			dir,
			status: *status,
			at: Instant::now(),
		});
	}
}

/// Adds `entry` to `log`, dropping the same command run earlier in the same
/// place and the oldest past [`MAX`].
fn record(log: &mut Vec<Entry>, entry: Entry) {
	log.retain(|e| !(e.line == entry.line && e.host == entry.host && e.dir == entry.dir));
	log.push(entry);
	if log.len() > MAX {
		log.drain(..log.len() - MAX);
	}
}

/// How many distinct commands the log holds.
pub fn count(app: &Tern) -> usize {
	let mut lines: Vec<&str> = app.history.log.iter().map(|e| e.line.as_str()).collect();
	lines.sort_unstable();
	lines.dedup();
	lines.len()
}

/// Opens the History sheet over the focused shell pane (phone only; the
/// hold that opens it plays its impact).
pub fn open(app: &mut Tern) {
	let Some(pane) = shell_pane(app) else {
		return;
	};
	let spec = phone_sheet::Spec::new(tr!("stage.term_history.history"))
		.at(phone_sheet::Detent::Medium)
		.class("ta-hist")
		.on_close(|app: &mut Tern| app.history.sheet = None);
	phone_sheet::open(app, spec, move |app, parts| build(app, parts.page, pane));
}

/// Pushes the History page onto the open sheet (from the Terminal Actions
/// sheet), its commands going to pane `pane`.
pub fn push(app: &mut Tern, pane: u64) {
	phone_sheet::push(app, tr!("stage.term_history.history"), move |app, page| {
		app.ui.add_class(page, "ta-hist");
		build(app, page, pane);
	});
	phone_sheet::on_leave(app, |app: &mut Tern| app.history.sheet = None);
}

/// The focused pane when it is a shell on the phone shell.
fn shell_pane(app: &Tern) -> Option<u64> {
	if !phone::on(app) {
		return None;
	}
	let pane = app.session.focused()?;
	pane.term.is_some().then_some(pane.id)
}

/// Fills `page` with the search field, the scope switch and the list.
fn build(app: &mut Tern, page: NodeId, pane: u64) {
	let place = app
		.session
		.pane(pane)
		.map_or_default(|p| (host_of(pane), p.dir.path.clone()));
	let here = folder_label(app, pane);
	let ui = &mut app.ui;
	let (mut query, mut here_b, mut all_b) =
		(NodeId::default(), NodeId::default(), NodeId::default());
	ui!(retain ui, page =>
		<div class="ta-hhead">
			<label class="ta-hsearch">
				<i:search/>
				<input ref={&mut query} class="ta-hq" type="search" placeholder={tr!("stage.term_history.search_commands")}
					aria-label={tr!("stage.term_history.search_commands")} spellcheck="false" autocapitalize="off"
					autocomplete="off" on:input={|doc, _| super::defer(doc, fill)}/>
			</label>
			<div class="ta-hscope" role="tablist" data-preserve-focus="" aria-label={tr!("stage.term_history.where")}>
				<button ref={&mut here_b} class="ta-hseg tp-press" type="button" role="tab"
					aria-selected="true" title={here.clone()}
					on:click={|doc, _| super::defer(doc, |app| set_scope(app, false))}>{here}</button>
				<button ref={&mut all_b} class="ta-hseg tp-press" type="button" role="tab"
					aria-selected="false"
					on:click={|doc, _| super::defer(doc, |app| set_scope(app, true))}>{tr!("stage.term_history.everywhere")}</button>
			</div>
		</div>
	);
	let list = ui.create(Tag::Div);
	ui.append(page, list);
	app.history.sheet = Some(Sheet { pane, place, all: false, query, scope: [here_b, all_b], list });
	fill(app);
}

/// The pane's folder as the scope switch names it: `~/…/termview`.
pub fn folder_label(app: &Tern, pane: u64) -> String {
	let path = app
		.session
		.pane(pane)
		.map_or_default(|p| app.session.place(p).path);
	short_folder(&path)
}

/// `path` (`~`-abbreviated) with everything between its root and its leaf
/// folded into `…`: `~/…/termview`, `/…/log`; short paths stay.
fn short_folder(path: &str) -> String {
	let parts: Vec<&str> = path.split('/').collect();
	if parts.len() <= 3 {
		return path.to_owned();
	}
	let (first, leaf) = (parts[0], parts[parts.len() - 1]);
	format!("{first}/…/{leaf}")
}

/// Switches between this folder (`all` false) and Everywhere.
fn set_scope(app: &mut Tern, all: bool) {
	let Some(s) = app.history.sheet.as_mut() else {
		return;
	};
	if s.all == all {
		return;
	}
	s.all = all;
	let scope = s.scope;
	for (i, node) in scope.into_iter().enumerate() {
		let on = (i == 1) == all;
		app.ui
			.set_attr(node, "aria-selected", if on { "true" } else { "false" });
	}
	touch::haptic(app, Haptic::Selection);
	fill(app);
}

/// The rows the sheet shows: newest first, one per command, in scope and
/// matching the query (case-insensitive substring).
fn shown(app: &Tern) -> Vec<usize> {
	let Some(s) = &app.history.sheet else {
		return Vec::new();
	};
	let query = app.ui.input_value(s.query).trim().to_lowercase();
	let mut seen: Vec<&str> = Vec::new();
	let mut rows = Vec::new();
	for (i, e) in app.history.log.iter().enumerate().rev() {
		let here = e.host == s.place.0 && e.dir == s.place.1;
		if (!s.all && !here) || seen.contains(&e.line.as_str()) {
			continue;
		}
		if !query.is_empty() && !e.line.to_lowercase().contains(&query) {
			continue;
		}
		seen.push(&e.line);
		rows.push(i);
	}
	rows
}

/// Keep matching commands by line (unique in `shown`), grouped by day.
fn fill(app: &mut Tern) {
	let rows = shown(app);
	let Some(s) = &app.history.sheet else {
		return;
	};
	let (list, all) = (s.list, s.all);
	let now = Instant::now();
	let log = &app.history.log;
	let day = |i: usize| day_of(now.saturating_duration_since(log[i].at));
	let sections = rows
		.chunk_by(|&a, &b| day(a) == day(b))
		.map(|group| (day(group[0]), group));
	let command = |&i: &usize| {
		let e = &log[i];
		let line: Rc<str> = Rc::from(e.line.as_str());
		(e, Rc::clone(&line), Rc::clone(&line), Rc::clone(&line), line)
	};
	let ui = &mut app.ui;
	// A new search or scope closes a revealed row, even when it survives.
	if let Some(drag) = ui.take_state::<DragState>(list) {
		if let Some(swipe) = drag.swipe {
			ui.remove_class(swipe.face, "ta-drag");
			ui.remove_class(swipe.face, "ta-commit");
			ui.style(swipe.face).clear(P::Transform);
		}
		if let Some(face) = drag.open {
			ui.style(face).clear(P::Transform);
		}
	}
	ui.set_state(list, DragState::default());
	ui!(patch ui, list =>
		<div class="ta-hlist" role="list">
			if rows.is_empty() {
				<p class="ta-hempty">{if all {
					tr!("stage.term_history.no_commands_yet")
				} else {
					tr!("stage.term_history.nothing_run_in_this_folder_yet")
				}}</p>
			}
			for (heading, group) in sections, key = heading.clone() {
				<div role="presentation">
					<h3 class="ta-hday">{&*heading}</h3>
					for (e, ins, run, menu, tap) in group.iter().map(command), key = Rc::clone(&tap) {
						<div class="ta-hrow" role="listitem">
							<div class="ta-hacts" aria-hidden="true">
								<button class="ta-hins" type="button" tabindex="-1"
									on:click={move |doc, _| {
										let ins = Rc::clone(&ins);
										super::defer(doc, move |app| stage(app, &ins, false));
									}}>{tr!("stage.term_history.insert")}</button>
								<button class="ta-hrun" type="button" tabindex="-1"
									on:click={move |doc, _| {
										let run = Rc::clone(&run);
										super::defer(doc, move |app| stage(app, &run, true));
									}}>{tr!("stage.term_history.run")}</button>
							</div>
							<button class="ta-hface tp-press" type="button" title={e.line.as_str()}
								on:click={move |doc, _| tapped(doc, list, &tap)}
								on:pointerdown={move |doc, ev| down(doc, list, ev, &menu)}
								on:pointermove={move |doc, ev| moved(doc, list, ev)}
								on:pointerup={move |doc, ev| up(doc, list, ev)}
								on:pointercancel={move |doc, ev| cancelled(doc, list, ev)}>
								<span class="ta-hcmd">{e.line.as_str()}</span>
								if e.status == 0 {
									<span class="ta-hmark ok" aria-label={tr!("stage.term_history.succeeded")}><i:check/></span>
								} else {
									<span class="ta-hmark bad" aria-label={tr!("stage.term_history.exited", e_status = e.status)}>
										<i:x-circle/><span>{e.status.to_string()}</span>
									</span>
								}
								<span class="ta-hage">{age(now.saturating_duration_since(e.at))}</span>
							</button>
						</div>
					}
				</div>
			}
		</div>
	);
}

/// A row's day heading for a command finished `ago`.
fn day_of(ago: Duration) -> std::borrow::Cow<'static, str> {
	const DAY: u64 = 24 * 60 * 60;
	match ago.as_secs() {
		s if s < DAY => tr!("stage.term_history.today"),
		s if s < 2 * DAY => tr!("stage.term_history.yesterday"),
		_ => tr!("stage.term_history.earlier"),
	}
}

/// How long ago, compactly: `now`, `2 m`, `5 h`, `3 d`.
fn age(ago: Duration) -> String {
	let s = ago.as_secs();
	match s {
		0..60 => String::from("now"),
		60..3600 => format!("{} m", s / 60),
		3600..86_400 => format!("{} h", s / 3600),
		_ => format!("{} d", s / 86_400),
	}
}

/// A tap on a row: closes a row swiped open, else stages the command.
fn tapped(doc: &mut Document, list: NodeId, line: &str) {
	let Some(drag) = doc.state_mut::<DragState>(list) else {
		return;
	};
	if std::mem::take(&mut drag.swept) {
		return;
	}
	if let Some(face) = drag.open.take() {
		doc.style(face).clear(P::Transform);
		return;
	}
	let line = line.to_owned();
	super::defer(doc, move |app| stage(app, &line, false));
}

/// Puts `line` on the prompt of the sheet's pane in place of what was typed
/// there, and with `run` presses Return; the sheet closes.
fn stage(app: &mut Tern, line: &str, run: bool) {
	let Some(pane) = app.history.sheet.as_ref().map(|s| s.pane) else {
		return;
	};
	phone_sheet::close(app);
	let mut bytes = CLEAR_LINE.to_vec();
	bytes.extend_from_slice(line.as_bytes());
	if run {
		bytes.push(b'\r');
	}
	if let Some(term) = app.session.pane_mut(pane).and_then(|p| p.term.as_mut()) {
		term.write(&bytes);
	}
	touch::haptic(app, Haptic::Light);
	app.render();
}

/// A press on a row's face: a finger may swipe it; a secondary press (a
/// long press, a right click) opens its menu.
fn down(doc: &mut Document, list: NodeId, ev: &mut Event, line: &str) {
	if ev.button == PointerButton::Secondary {
		ev.prevent();
		ev.stop();
		let line = line.to_owned();
		let (x, y) = (ev.x, ev.y);
		super::defer(doc, move |app| row_menu(app, line, x, y));
		return;
	}
	if ev.button != PointerButton::Primary {
		return;
	}
	let face = ev.current;
	let (x, y) = (ev.x, ev.y);
	let width = doc.rect(face).raw().w;
	let Some(drag) = doc.state_mut::<DragState>(list) else {
		return;
	};
	let from = if drag.open == Some(face) {
		-ACTIONS_W
	} else {
		0.0
	};
	drag.swept = false;
	drag.swipe = Some(Swipe {
		face,
		start: Vec2::new(x, y),
		from,
		at: from,
		swiping: false,
		commit: false,
		width,
	});
}

/// The finger moves on a row's face: past [`SLOP`] across (more than
/// down), the face follows it 1:1, rubber-banding past its open place.
fn moved(doc: &mut Document, list: NodeId, ev: &mut Event) {
	let (x, y, current) = (ev.x, ev.y, ev.current);
	let Some(mut w) = doc.state_mut::<DragState>(list).and_then(|d| d.swipe) else {
		return;
	};
	let d = Vec2::new(x, y) - w.start;
	let started = if !w.swiping {
		if d.x.abs() < SLOP || d.x.abs() < d.y.abs() {
			return;
		}
		w.swiping = true;
		true
	} else {
		false
	};
	ev.prevent();
	ev.stop();
	if started {
		if let Some(other) = doc.state_mut::<DragState>(list).and_then(|d| {
			let old = d.open.filter(|&o| o != w.face);
			if old.is_some() {
				d.open = None;
			}
			old
		}) {
			doc.style(other).clear(P::Transform);
		}
		doc.set_pointer_capture(current);
		doc.add_class(w.face, "ta-drag");
	}
	let raw = (w.from + d.x).min(0.0);
	w.at = if raw > 0.0 { raw.sqrt() } else { raw };
	let commit = -w.at > w.width * COMMIT;
	let crossed = commit != w.commit;
	w.commit = commit;
	if let Some(drag) = doc.state_mut::<DragState>(list) {
		drag.swipe = Some(w);
	}
	doc.style(w.face)
		.set(P::Transform, Transform::translate_x(w.at));
	doc.toggle_class(w.face, "ta-commit", commit);
	if crossed && commit {
		super::defer(doc, |app| touch::haptic(app, Haptic::Rigid));
	}
}

/// The finger lifts: past [`COMMIT`] the command is inserted; past half
/// the actions the row stays open on them; else it slides back.
fn up(doc: &mut Document, list: NodeId, ev: &mut Event) {
	let Some(w) = doc
		.state_mut::<DragState>(list)
		.and_then(|d| d.swipe.take())
	else {
		return;
	};
	if !w.swiping {
		return;
	}
	ev.prevent();
	ev.stop();
	doc.remove_class(w.face, "ta-drag");
	doc.remove_class(w.face, "ta-commit");
	if let Some(drag) = doc.state_mut::<DragState>(list) {
		drag.swept = true;
	}
	if w.commit {
		let line = doc
			.attr(w.face, "title")
			.and_then(|v| v.text().map(|t| t.into_owned()))
			.unwrap_or_default();
		super::defer(doc, move |app| stage(app, &line, false));
		return;
	}
	let open = -w.at > ACTIONS_W / 2.0;
	if let Some(drag) = doc.state_mut::<DragState>(list) {
		if open {
			drag.open = Some(w.face);
		} else if drag.open == Some(w.face) {
			drag.open = None;
		}
	}
	if open {
		doc.style(w.face)
			.set(P::Transform, Transform::translate_x(-ACTIONS_W));
	} else {
		doc.style(w.face).clear(P::Transform);
	}
}

/// The system took the finger: the row slides back where it was.
fn cancelled(doc: &mut Document, list: NodeId, _: &mut Event) {
	let Some(w) = doc
		.state_mut::<DragState>(list)
		.and_then(|d| d.swipe.take())
	else {
		return;
	};
	doc.remove_class(w.face, "ta-drag");
	doc.remove_class(w.face, "ta-commit");
	if w.from == 0.0 {
		doc.style(w.face).clear(P::Transform);
	} else {
		doc.style(w.face)
			.set(P::Transform, Transform::translate_x(w.from));
	}
}

/// A row's menu at (`x`, `y`): Insert, Run, Copy, Delete.
fn row_menu(app: &mut Tern, line: String, x: f32, y: f32) {
	touch::haptic(app, Haptic::Medium);
	let (ins, run, copy, del) = (line.clone(), line.clone(), line.clone(), line);
	let items = vec![
		MenuItem::new(tr!("stage.term_history.insert"))
			.lead(Icon::PathInsert)
			.on_click(move |doc| {
				let ins = ins.clone();
				super::defer(doc, move |app| stage(app, &ins, false));
			}),
		MenuItem::new(tr!("stage.term_history.run"))
			.lead(Icon::Terminal)
			.on_click(move |doc| {
				let run = run.clone();
				super::defer(doc, move |app| stage(app, &run, true));
			}),
		MenuItem::new(tr!("stage.term_history.copy"))
			.lead(Icon::Copy)
			.on_click(move |doc| {
				doc.copy(copy.clone());
				super::defer(doc, |app| touch::haptic(app, Haptic::Success));
			}),
		MenuItem::separator(),
		MenuItem::new(tr!("stage.term_history.delete"))
			.lead(Icon::Trash)
			.danger()
			.on_click(move |doc| {
				let del = del.clone();
				super::defer(doc, move |app| forget(app, &del));
			}),
	];
	menus::open_at(app, x, y, items);
}

/// Drops every run of `line` from the log.
fn forget(app: &mut Tern, line: &str) {
	app.history.log.retain(|e| e.line != line);
	fill(app);
}

/// The log and the sheet (automation state).
pub fn state(app: &Tern) -> Value {
	let rows: Vec<&str> = shown(app)
		.into_iter()
		.map(|i| app.history.log[i].line.as_str())
		.collect();
	json!({
		"logged": app.history.log.len(),
		"open": app.history.sheet.is_some(),
		"everywhere": app.history.sheet.as_ref().is_some_and(|s| s.all),
		"rows": rows,
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	fn entry(line: &str, dir: &str) -> Entry {
		Entry {
			line:   line.into(),
			host:   0,
			dir:    dir.into(),
			status: 0,
			at:     Instant::now(),
		}
	}

	#[test]
	fn a_command_run_again_in_the_same_place_moves_to_the_end() {
		let mut log = Vec::new();
		record(&mut log, entry("ls", "/a"));
		record(&mut log, entry("make", "/a"));
		record(&mut log, entry("ls", "/b"));
		record(&mut log, entry("ls", "/a"));
		let lines: Vec<(&str, &str)> = log
			.iter()
			.map(|e| (e.line.as_str(), e.dir.to_str().unwrap_or_default()))
			.collect();
		assert_eq!(lines, [("make", "/a"), ("ls", "/b"), ("ls", "/a")]);
	}

	#[test]
	fn the_log_keeps_the_newest() {
		let mut log = Vec::new();
		for i in 0..=MAX {
			record(&mut log, entry(&i.to_string(), "/"));
		}
		assert_eq!(log.len(), MAX);
		assert_eq!(log[0].line, "1");
	}

	#[test]
	fn folders_fold_between_root_and_leaf() {
		assert_eq!(short_folder("~/work/stencil/crates/termview"), "~/…/termview");
		assert_eq!(short_folder("~/work"), "~/work");
		assert_eq!(short_folder("/etc"), "/etc");
		assert_eq!(short_folder("/var/log/nginx"), "/…/nginx");
	}

	#[test]
	fn ages_read_compactly() {
		assert_eq!(age(Duration::from_secs(5)), "now");
		assert_eq!(age(Duration::from_secs(150)), "2 m");
		assert_eq!(age(Duration::from_hours(5)), "5 h");
		assert_eq!(age(Duration::from_hours(72)), "3 d");
	}
}
