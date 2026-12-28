//! The SQL page on the phone (`styles/sqlite-phone-query.css`): the Execute
//! area as a pushed page.
//!
//! ```text
//! .sq-area.sq-execute
//!   .sqq-head     SQL · main                       (log) (⋯)
//!   .sq-x-bar     the query tabs as chips, + (long-press: rename, close)
//!   .sq-x-frame   the editor; .sqq-err: SQLite's message after a failure
//!   .sqq-res      the results sheet: grabber, rows · tab, Export, Close
//!   .sqq-keys     completion chips and the SQL key row with Run (typing)
//!   .bp           the action pill: Run SQL, Stop while it runs
//! ```
//!
//! While the editor has the keyboard, completions sit as chips over the
//! SQL key row (`* , ( ) ' ; = .`), Run at its end (a long press runs the
//! current statement); otherwise the pill offers Run SQL (the same long
//! press). Stop takes Run's slot while statements run, the time they have
//! run so far ticking beside it (`0:07`). Run drops the
//! keyboard; the rows rise in the results sheet at its Medium detent, a drag
//! on its head moves it 1:1 and lands it on Medium or the peek bar (or
//! closes it) by where it went and how fast; a tap on the peek bar raises
//! it. A failed run keeps the sheet down and shows SQLite's message under
//! the editor. Haptics: light as a run starts, the error notification when
//! it fails, light at each detent the sheet reaches.

use stencil_db::sqlite::run::Scope;
use stencil_i18n::tr;
use stencil_kit::motion::fling::{VelocityTracker, project};
use stencil_ui::{Document, Event, NodeId, PointerButton, css::Length, ui};
use tern_icons::Icon;

use super::{complete, results::Results, run, tabs};
use crate::view::{
	Tern,
	block_pill::{self, Act, Pill},
	sqlite::{
		SqliteView,
		phone_query::{self, HeadAction, PageHead},
	},
	touch::{self, Haptic},
};

/// The SQL key row's keys.
const KEYS: [&str; 8] = ["*", ",", "(", ")", "'", ";", "=", "."];
/// The most completion chips shown.
const CHIPS: usize = 12;
/// The results sheet's peek bar (px).
const PEEK: f32 = 56.0;
/// Room under the peek bar for the action pill (px; `--bp-clear` in
/// `block-pill.css`).
const CLEAR: f32 = 84.0;
/// How far below the peek bar a released sheet closes (px).
const CLOSE: f32 = 48.0;
/// How far a press on the sheet's head travels before it drags (px).
const SLOP: f32 = 6.0;

/// Where the results sheet rests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Detent {
	/// Out of sight.
	#[default]
	Down,
	/// A bar over the action pill: the rows' count.
	Peek,
	/// Over the lower half of the page, the statement in sight above it.
	Medium,
}

/// A drag of the results sheet under way.
struct Drag {
	/// The press's y.
	y0:      f32,
	/// The sheet's offset under Medium when it started (px).
	at:      f32,
	/// The sheet's height.
	h:       f32,
	/// Its offset now.
	now:     f32,
	/// It moved past a tap.
	moved:   bool,
	/// The finger's speed.
	tracker: VelocityTracker,
}

/// Actions shared by the results sheet and the keyboard accessory.
#[derive(Clone)]
enum PhoneExecAct {
	SaveMenu(NodeId),
	SetDetent(Detent),
	AcceptChip(usize),
	InsertKey(&'static str),
	Run(Scope),
}

/// The SQL page's phone state.
pub struct Phone {
	/// The action pill.
	pill:       Pill,
	/// Where the results sheet rests.
	pub detent: Detent,
	/// Document time when execution started, in milliseconds.
	started:    Option<f64>,
}

fn header(ui: &mut Document, root: NodeId, id: u64, sub: &str) {
	let menu_label = tr!("sqlite.execute.sql_menu");
	let head = ui!(retain ui, root =>
		<PageHead title="SQL" sub={sub} log menu={menu_label.as_ref()}
			on:action={move |doc, _, action: &HeadAction| {
				let action = *action;
				crate::view::defer(doc, move |app| match action {
					HeadAction::Log => phone_query::open_log(app, id),
					HeadAction::Menu(anchor) => super::more_menu_at(app, id, anchor),
				});
				true
			}}/>
	);
	let first = ui.children(root).first().copied();
	if first != Some(head) {
		ui.insert_before(root, head, first);
	}
}

fn error_banner(ui: &mut Document, frame: NodeId, error: Option<&str>) {
	ui!(retain ui, frame =>
		<div class="sqq-err" role="alert" hidden={error.is_none()}>
			<span class="sqq-err-ic" aria-hidden="true"><i:warn/></span>
			<pre class="sqq-err-t">{error.unwrap_or_default().trim_end()}</pre>
		</div>
	);
}

/// Return the sheet and the live slot that the desktop results pane moves into.
fn results_sheet(
	ui: &mut Document,
	root: NodeId,
	detent: Detent,
	title: &str,
	sub: &str,
) -> (NodeId, NodeId) {
	let mut sheet = NodeId::default();
	let mut body = NodeId::default();
	ui!(retain ui, root =>
		<section ref={&mut sheet} class="sqq-res" aria-label={tr!("sqlite.execute_phone.results")}
			class:down={detent == Detent::Down} class:peek={detent == Detent::Peek}
			class:medium={detent == Detent::Medium}>
			<div class="sqq-res-head"
				on:pointerdown={move |doc, ev| grab_down_at(doc, sheet, detent, ev)}
				on:pointermove={move |doc, ev| grab_move_at(doc, sheet, ev)}
				on:pointerup={move |doc, ev| {
					if let Some(next) = grab_up_at(doc, sheet, detent, ev) {
						doc.emit(sheet, PhoneExecAct::SetDetent(next));
					}
				}}
				on:pointercancel={move |doc, _| grab_cancel_at(doc, sheet)}>
				<span class="sqq-grab" aria-hidden="true"/>
				<div class="sqq-res-tw">
					<div class="sqq-res-t">{title}</div>
					<div class="sqq-res-s">{sub}</div>
				</div>
				<button class="sqq-hb tp-press tp-btn" type="button"
					aria-label={tr!("sqlite.execute_phone.export_results")}
					on:pointerdown={|_, ev| ev.stop()}
					on:click={|doc, ev| doc.emit(ev.current, PhoneExecAct::SaveMenu(ev.current))}><i:share/></button>
				<button class="sqq-res-x tp-press tp-btn" type="button"
					on:pointerdown={|_, ev| ev.stop()}
					on:click={PhoneExecAct::SetDetent(Detent::Down)}>{tr!("sqlite.execute_phone.close")}</button>
			</div>
			<div ref={&mut body} class="sqq-res-body"/>
		</section>
	);
	(sheet, body)
}

fn keys(ui: &mut Document, root: NodeId, completion: Option<&complete::Completion>, running: bool) {
	let hits = completion.map_or(&[][..], |c| c.hits.as_slice());
	let run_label = if running {
		tr!("sqlite.execute_phone.stop")
	} else {
		tr!("sqlite.execute_phone.run")
	};
	let run_aria = if running {
		tr!("sqlite.execute_phone.stop")
	} else {
		tr!("sqlite.execute_phone.run_all")
	};
	ui!(retain ui, root =>
		<div class="sqq-keys" class:cmp={completion.is_some()} data-keyrow="" role="toolbar"
			aria-label={tr!("sqlite.execute_phone.sql_keys")}>
			<div class="sqq-cmp" role="listbox" aria-label={tr!("sqlite.execute_phone.completions")}>
				for (i, hit) in hits.iter().take(CHIPS).enumerate(), key = (hit.kind.code(), hit.label.clone()) {
					<button class="sqq-chip tp-press tp-btn" class:best={i == 0} type="button"
						role="option" aria-selected={if i == 0 { "true" } else { "false" }}
						on:pointerdown={|_, ev| ev.keep_focus()}
						on:click={PhoneExecAct::AcceptChip(i)}>{hit.label.as_str()}</button>
				}
			</div>
			<div class="sqq-krow">
				for &k in &KEYS, key = k {
					<button class="sqq-k tp-press tp-btn" type="button"
						aria-label={tr!("sqlite.execute_phone.type_key", key = stencil_i18n::Arg::display(&k))}
						on:pointerdown={|_, ev| ev.keep_focus()}
						on:click={PhoneExecAct::InsertKey(k)}>{k}</button>
				}
				<button class="sqq-krun tp-press tp-btn" class:stop={running}
					type="button" data-key="run-key" aria-label={run_aria}
					on:pointerdown={|doc, ev| {
						ev.keep_focus();
						if ev.button == PointerButton::Secondary {
							ev.prevent();
							ev.stop();
							doc.emit(ev.current, PhoneExecAct::Run(Scope::Line));
						}
					}}
					on:click={PhoneExecAct::Run(Scope::All)}>
					<i:play/><span class="sqq-krun-l">{run_label}</span>
				</button>
			</div>
		</div>
	);
}

/// Mounts block `id`'s SQL page parts into the area's `root`.
pub fn mount(ui: &mut Document, root: NodeId, frame: NodeId, id: u64) -> Phone {
	phone_query::pushable(ui, root);
	header(ui, root, id, "main");
	error_banner(ui, frame, None);
	let (sheet, _) = results_sheet(ui, root, Detent::Down, "", "");
	ui.style(sheet).var("--sqq-peek", Length::Px(PEEK));
	keys(ui, root, None, false);
	ui.on_action(root, move |doc, act: &PhoneExecAct| {
		let act = act.clone();
		crate::view::defer(doc, move |app| match act {
			PhoneExecAct::SaveMenu(anchor) => {
				let items = super::results::save_items(app, id, false);
				crate::view::menus::toggle_below(app, anchor, items);
			},
			PhoneExecAct::SetDetent(next) => {
				if app
					.stage
					.registered::<SqliteView>(id)
					.is_some_and(|v| v.execute.phone.detent == next)
				{
					// A drag may return to its starting detent.
					app.render();
				} else {
					set_detent(app, id, next);
				}
			},
			PhoneExecAct::AcceptChip(idx) => complete::accept(app, id, Some(idx)),
			PhoneExecAct::InsertKey(k) => tabs::insert_text(app, id, k),
			PhoneExecAct::Run(scope) => run_sql(app, id, scope),
		});
		true
	});
	Phone { pill: block_pill::mount(ui, root), detent: Detent::Down, started: None }
}

/// Brings the page's phone parts up to date (`in_editor`: the editor has
/// the keyboard).
pub fn sync(ui: &mut Document, view: &mut SqliteView, in_editor: bool) {
	let id = view.id;
	let x = &mut view.execute;
	let Some(tab) = x.tabs.get(x.current) else {
		return;
	};
	let frame = x.parts(ui).frame;
	let running = x.running.is_some();
	let detent = x.phone.detent;
	let rows = super::results::count_text(&tab.results.borrow());
	let title = if rows.is_empty() {
		tr!("sqlite.execute_phone.no_rows").into_owned()
	} else {
		rows
	};
	let sub = tr!("sqlite.execute_phone.main_value", value = stencil_i18n::Arg::display(&tab.title));
	header(ui, x.root, id, &sub);
	error_banner(ui, frame, tab.message.error.then_some(tab.message.text.as_str()));
	let (_, body) = results_sheet(ui, x.root, detent, &title, &tab.title);
	if ui.parent(x.res.root) != Some(body) {
		ui.append(body, x.res.root);
	}
	keys(ui, x.root, x.completion.as_ref(), running);
	ui.toggle_class(x.root, "typing", in_editor);
	ui.toggle_class(x.root, "res-medium", detent == Detent::Medium);
	let p = &mut x.phone;
	p.started = running.then_some(p.started.unwrap_or(ui.now));
	let elapsed = p.started.map(|start| (ui.now - start).max(0.0));
	let seconds = elapsed.map(|ms| (ms / 1000.0) as u64);
	ui.memo::<Phone, _>(p.pill.root, (p.started, seconds, stencil_i18n::revision()), |ui, owner| {
		let acts = if let (Some(ms), Some(secs)) = (elapsed, seconds) {
			ui.debounce(owner, 1000.0 - ms % 1000.0, |doc| crate::view::defer(doc, Tern::render));
			vec![
				Act::timer(
					format!("{}:{:02}", secs / 60, secs % 60),
					"sqq-elapsed",
					tr!(
						"sqlite.execute_phone.running_for_secs_seconds",
						secs = stencil_i18n::Arg::display(&secs)
					),
				),
				Act::new(tr!("sqlite.execute_phone.stop"))
					.icon(Icon::Stop)
					.primary()
					.key("stop")
					.on_click(move |doc| crate::view::defer(doc, move |app| run::stop(app, id))),
			]
		} else {
			vec![
				Act::new(tr!("sqlite.execute_phone.run_sql"))
					.icon(Icon::Play)
					.primary()
					.key("run")
					.on_click(move |doc| {
						crate::view::defer(doc, move |app| run_sql(app, id, Scope::All));
					})
					.on_hold(move |doc| {
						crate::view::defer(doc, move |app| run_sql(app, id, Scope::Line));
					}),
			]
		};
		block_pill::set(ui, p.pill, acts);
	});
}

/// Off the phone: the results pane goes back under the editor.
pub fn unsync(ui: &mut Document, x: &mut super::ExecuteView) {
	if ui.parent(x.res.root) != Some(x.lower.first) {
		ui.append(x.lower.first, x.res.root);
	}
}

/// Run on the key row or in the pill: Stop while statements run, else runs
/// `scope` (the keyboard goes down; the rows rise in the sheet).
fn run_sql(app: &mut Tern, id: u64, scope: Scope) {
	if app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.is_some_and(|v| v.execute.running.is_some())
	{
		run::stop(app, id);
		return;
	}
	let typing = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.is_some_and(|v| super::editor_focused(app, v));
	if typing {
		app.ui.blur();
	}
	run::execute(app, id, scope);
}

/// A run started (phone only): the light tap of its start.
pub fn started(app: &mut Tern) {
	touch::haptic(app, Haptic::Light);
}

/// Block `id`'s run ended (phone only): rows rise in the sheet at Medium; a
/// failure keeps it down, plays the error notification and leaves SQLite's
/// message under the editor.
pub fn ended(app: &mut Tern, id: u64, failed: bool) {
	let Some(x) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.map(|v| &mut v.execute)
	else {
		return;
	};
	x.phone.started = None;
	let rows = x
		.tabs
		.get(x.current)
		.is_some_and(|t| !matches!(*t.results.borrow(), Results::None));
	if failed {
		x.phone.detent = Detent::Down;
		touch::haptic(app, Haptic::Error);
	} else if rows {
		x.phone.detent = Detent::Medium;
	}
}

/// Moves block `id`'s results sheet to `detent` on a smooth spring.
pub fn set_detent(app: &mut Tern, id: u64, detent: Detent) {
	let Some(x) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.map(|v| &mut v.execute)
	else {
		return;
	};
	if x.phone.detent == detent {
		return;
	}
	x.phone.detent = detent;
	if detent != Detent::Down {
		touch::haptic(app, Haptic::Light);
	}
	app.render();
}

/// The sheet's offsets under Medium for height `h`: the peek bar's and
/// where it is out of sight.
fn offsets(h: f32) -> (f32, f32) {
	let peek = (h - PEEK - CLEAR).max(0.0);
	(peek, h + 24.0)
}

/// A press on the sheet's head: it may drag the sheet.
fn grab_down_at(doc: &mut Document, sheet: NodeId, detent: Detent, ev: &Event) {
	if ev.button != PointerButton::Primary {
		return;
	}
	let h = doc.rect(sheet).raw().h;
	let (peek, down) = offsets(h);
	let at = match detent {
		Detent::Medium => 0.0,
		Detent::Peek => peek,
		Detent::Down => down,
	};
	let mut tracker = VelocityTracker::default();
	tracker.add(ev.time, f64::from(ev.x), f64::from(ev.y));
	doc.set_pointer_capture(ev.current);
	doc.set_state(sheet, Some(Drag { y0: ev.y, at, h, now: at, moved: false, tracker }));
}

/// The finger moves: past the slop the sheet follows it 1:1, rubber-banding
/// above Medium.
fn grab_move_at(doc: &mut Document, sheet: NodeId, ev: &mut Event) {
	let Some(Some(d)) = doc.state_mut::<Option<Drag>>(sheet) else {
		return;
	};
	d.tracker.add(ev.time, f64::from(ev.x), f64::from(ev.y));
	let dy = ev.y - d.y0;
	if !d.moved && dy.abs() < SLOP {
		return;
	}
	d.moved = true;
	let raw = d.at + dy;
	d.now = if raw < 0.0 { -(-raw).sqrt() * 4.0 } else { raw };
	let now = (d.now * 10.0).round_ties_even() / 10.0;
	doc.add_class(sheet, "drag");
	doc.style(sheet).var("--sqq-y", Length::Px(now));
	ev.prevent();
}

/// The finger lifts: a tap on the peek bar raises the sheet; a drag lands
/// on the detent its throw reaches, or closes the sheet below the peek bar.
fn grab_up_at(doc: &mut Document, sheet: NodeId, detent: Detent, ev: &Event) -> Option<Detent> {
	doc.release_pointer_capture();
	let d = doc.state_mut::<Option<Drag>>(sheet)?.take()?;
	doc.remove_class(sheet, "drag");
	if !d.moved {
		return (detent == Detent::Peek).then_some(Detent::Medium);
	}
	let v = d.tracker.velocity(ev.time).y;
	let to = project(f64::from(d.now), v) as f32;
	let (peek, _) = offsets(d.h);
	Some(if to > peek + CLOSE {
		Detent::Down
	} else if to > peek / 2.0 {
		Detent::Peek
	} else {
		Detent::Medium
	})
}

/// The system took the pointer: the sheet goes back to its detent.
fn grab_cancel_at(doc: &mut Document, sheet: NodeId) {
	if let Some(drag) = doc.state_mut::<Option<Drag>>(sheet)
		&& drag.take().is_some()
	{
		doc.remove_class(sheet, "drag");
	}
}
