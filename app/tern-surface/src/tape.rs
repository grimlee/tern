//! omp's Work Tape (`omp.tape`, host feature `tray`): the fleet over time.
//!
//! omp opens it on `fleet.tape=on` (the tray's Tape button, `/hub`) as the one
//! child of a full-size modal overlay (`omp.overlay.tape`), and draws it in
//! no terminal. `omp.tape` (a `col`, props `start` and `now` in ms epoch,
//! `follow`) holds one `omp.tape.lane` per fleet item in the glance's order
//! (props `ref`, `name`, `kind` `agent`|`job`, `status` in the fleet's
//! grammar, optional `meta`), each holding its `omp.tape.span` rows (props
//! `t0`, `t1` (none while open), `state` `run`|`ok`|`err`, `label`, the
//! `tool` the call ran, an optional `target` `{kind: file|agent|job|url,
//! value, line?}`). A shell call's or job's span holds the `omp.tape.cmd`
//! leaves of the programs its run started, oldest first (props `t0`, `t1`,
//! `state`, `label` its source, `runs` when more than one): from two on, the
//! span breaks down into them ([`Span::breakdown`]). The Tape draws its
//! children itself ([`crate::kinds::Children::Own`]): they are data, none of
//! them is mounted.
//!
//! What it shows, top to bottom:
//! - a head: Work Tape, a LIVE badge while the cursor follows the live edge,
//!   Back to Glance; lanes, elapsed time and how many failed, Fit, the zoom (−,
//!   the time shown, +) and Follow live;
//! - the overview ([`overview`]): the whole axis as one density strip per kind
//!   of work ([`Cat`], by the span's `tool`; a job's life is Run), the window
//!   the tracks show framed on it, its legend beside it;
//! - the ruler: round steps of the time shown with minor marks between them,
//!   each fold's skipped time, the live edge, and the cursor's time while it is
//!   off the live edge;
//! - the lanes: a name column with the state's glyph and `meta` (else the
//!   lane's own duration), and a track where every span is a block from `t0` to
//!   `t1` (or to `now` while open) in its kind's color, red when it failed,
//!   striped while it runs, its label when it has room, a tick along its foot
//!   per command of its breakdown where that command ran;
//! - below them, the selected lane's steps as a list, the moment's row marked,
//!   each step that breaks down followed by its commands (state, source, runs,
//!   a bar where in the step it ran, how long it took), the one running at the
//!   cursor ([`running`]) marked; and the moment inspector: the span of the
//!   selected lane under the cursor ([`moment`]), its state, kind, label and
//!   times, its door ([`door`]) when it is about something else than its lane
//!   (a file, a link, another item), the lane's steps and where its time went
//!   by kind (time between calls being Thinking), Retry for a failed lane and
//!   the lane's own way in: Open agent thread, or Open job output;
//! - a foot: the cursor's time, whether it follows, the keys.
//!
//! Time maps to a virtual axis ([`axis`]): idle stretches long enough fold to
//! narrow hatched bridges labeled with the time they skip. The tracks show a
//! window of it ([`View`]): all of it until zoomed by a wheel or pinch over
//! the tracks or the overview (about the pointer), W/S or +/− (about the
//! cursor), or a span's double click or F (fitting it); 0 and Fit show all
//! of it again. A sideways wheel, Shift+wheel, A/D, a drag on a zoomed track
//! or on the overview's window pan; a drag beside the window, or across the
//! overview while it shows everything, frames a new one. A window reaching
//! the live edge moves with it. The cursor sits at the live edge
//! (following) until moved: a press or drag on the ruler, a click on a
//! track (a drag too while the whole axis shows) or on a step or command of
//! the list puts it there (a press on a lane selects it too), ←/→ step it
//! ([`View::step_ms`]), crossing a fold in one step, `,`/`.` to the lane's
//! previous or next span, Home goes to the start, End and Follow live back to
//! the live edge; reaching the live edge follows again. The window follows the
//! cursor when it leaves it. ↑/↓ move the lane selection ([`lane_step`]),
//! which rests on the first lane and keeps to its `ref` as lanes come and
//! go. The keyboard stays in the Tape while it shows: a press anywhere in it
//! keeps it there (passed on, the pane would hand it to the program under
//! the sheet), and the host gives it back from wherever else it went
//! ([`hold`]).
//!
//! What it sends, all on the `omp.tape` node: ↵ on a lane (or a double
//! click on its name, or Open thread) `tray.thread=<ref>` then
//! `fleet.tape=off`; Esc and Back `fleet.tape=off`; the door of an agent or
//! job target likewise `tray.thread=<value>` then `fleet.tape=off`, while a
//! file door asks the host to open the file ([`Output::Open`],
//! `path#L<line>`, resolved against the pane's cwd) and a link door its URL,
//! the Tape staying open; Retry `tray.retry=<ref>`.
//!
//! DOM: `div.sf-col.sf-tape[data-role=omp.tape][.follow][.zoomed][.drag]
//! [.empty]` holds, in order:
//! - `div.sf-tape-head`: `div.sf-tape-top` (`h1`, `span.sf-tape-live`,
//!   `button.sf-tape-back`), `div.sf-tape-sub` (`span.sf-tape-n`,
//!   `span.sf-tape-el`, `span.sf-tape-failed`, `div.sf-tape-controls` with
//!   `button.sf-tape-fit`, `div.sf-tape-zoom` (`button.sf-tape-zout`,
//!   `span.sf-tape-zv`, `button.sf-tape-zin`) and `button.sf-tape-follow`);
//! - `div.sf-tape-orow`: `div.sf-tape-legend` of `span.sf-tape-lg[data-cat]`
//!   and the painted `div.sf-tape-over`;
//! - `div.sf-tape-axis`: `span.sf-tape-axis-h` and `div.sf-tape-ticks` >
//!   `div.sf-tape-strip` of minor marks `i.sf-tape-mt`, labels
//!   `span.sf-tape-tick[.start][.fold][.now]` and the playhead
//!   `span.sf-tape-ph`;
//! - `div.sf-tape-body`: `div.sf-tape-grid[role=listbox]` holding
//!   `div.sf-tape-curbox` > `div.sf-tape-strip` (`i.sf-tape-gl`…,
//!   `i.sf-tape-fold`…, `i.sf-tape-edge`, `i.sf-tape-cur`) and the lanes, then
//!   `div.sf-tape-none`;
//! - a lane: `div.sf-tape-lane[role=option][data-status][data-kind]
//!   [aria-selected]` holding `div.sf-tape-label` (`div.sf-tape-name`,
//!   `div.sf-tape-meta`) and `div.sf-tape-track` > `div.sf-tape-strip` of
//!   `div.sf-tape-span[data-state][data-cat][.open][.at][.narrow][.tiny]` (its
//!   breakdown's `i.sf-tape-cmdtick[data-state][.alt]` among its glyph and
//!   label);
//! - `div.sf-tape-lower`: `div.sf-tape-log` (`div.sf-tape-log-head`,
//!   `div.sf-tape-calls[role=list]` of `div.sf-tape-call[data-state]
//!   [data-cat][.at]`, one that breaks down followed by
//!   `div.sf-tape-cmds[role=list]` of `div.sf-tape-cmd[data-state][.at]`: its
//!   glyph, `span.sf-tape-cmd-l`, `span.sf-tape-cmd-r`, `span.sf-tape-cmd-w` >
//!   `i.sf-tape-cmd-b`, `span.sf-tape-cmd-d`) and `aside.sf-tape-insp`:
//!   `div.sf-tape-insp-body` (the moment, the door `button.sf-tape-door`, the
//!   lane's `div.sf-tape-mix`) over `div.sf-tape-acts`;
//! - `div.sf-tape-foot`.
//!
//! Places are inline `left` and `width` percents, never custom properties,
//! which would reach the children of what declares them. A span's place,
//! like the ruler's marks, the gridlines, folds and cursor, is a share of a
//! reference length of the virtual axis (`Tape::uref`) inside a strip the
//! window moves and scales (one per lane, the ruler and the marks over the
//! lanes): they keep their style as the live edge advances, and a zoom or
//! pan restyles the strips alone.

mod axis;
mod overview;

use std::borrow::Cow;

use serde_json::json;
use stencil_i18n::tr;
use stencil_term::{Document, Kind, Node};
use stencil_ui::{
	Document as UiDocument, Event, EventKind, Key, NodeId, ScrollBlock, Tag,
	css::{Length, Property},
	gfx,
};
use tern_icons::Icon;

use self::{
	axis::{Axis, Ruler, Tick, TickKind, View, clock, duration},
	overview::{Grab, Mark, Overview},
};
use crate::{
	fleet::{self, Status},
	kinds::chips,
	props::Props,
	view::{Cx, FitWhen, Mounted, Output, Pass, State, place},
};

/// The Tape's role.
pub const ROLE: &str = "omp.tape";
/// A lane's role.
const LANE: &str = "omp.tape.lane";
/// A span's role.
const SPAN: &str = "omp.tape.span";
/// A command's role: a program a shell span's run started.
const CMD: &str = "omp.tape.cmd";
/// A span breaks down into its commands from this many: one command is the
/// span itself.
const BREAKDOWN_MIN: usize = 2;
/// Spans narrower than this (px) show their glyph alone.
const NARROW_W: f32 = 52.0;
/// Spans narrower than this (px) show their color alone.
const TINY_W: f32 = 20.0;
/// The axis' width (px) assumed before it is laid out.
const AXIS_W: f32 = 640.0;
/// How far (px) a drawn span's edge may lag its place: under it, the span
/// keeps its style ([`draw_rows`]).
const DRIFT_PX: f32 = 0.5;
/// How far (px) a press on a zoomed track moves before it pans instead of
/// placing the cursor, or one beside the overview's window frames a new one.
const DRAG_PX: f32 = 3.0;
/// The zoom per px of vertical wheel (above 1: out).
const WHEEL_ZOOM: f64 = 1.0015;
/// The zoom of W/S, +/− and the head's buttons.
const KEY_ZOOM: f64 = 1.3;
/// How much of the window A/D pan.
const KEY_PAN: f64 = 0.2;
/// How far the axis may outgrow (or shrink under) the reference length the
/// spans are placed against before they are placed anew.
const REF_SPREAD: f64 = 4.0;

/// Whether `node` is a Tape.
pub fn is_tape(node: &Node) -> bool {
	node.kind() == Kind::Col && Props(node.props()).str("role") == Some(ROLE)
}

/// How a span went.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SpanState {
	/// Under way.
	#[default]
	Run,
	/// Went well.
	Ok,
	/// Failed.
	Err,
}

impl SpanState {
	/// The wire value; anything unknown is under way.
	fn parse(s: Option<&str>) -> Self {
		match s {
			Some("ok") => Self::Ok,
			Some("err") => Self::Err,
			_ => Self::Run,
		}
	}

	/// The wire value (`data-state`).
	const fn name(self) -> &'static str {
		match self {
			Self::Run => "run",
			Self::Ok => "ok",
			Self::Err => "err",
		}
	}

	/// The fleet state it reads as.
	const fn status(self) -> Status {
		match self {
			Self::Run => Status::Running,
			Self::Ok => Status::Done,
			Self::Err => Status::Failed,
		}
	}
}

/// What kind of work a span was, by the tool it ran: its color.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Cat {
	/// Reading and searching files, code and the web.
	Explore,
	/// Changing files.
	Edit,
	/// Running commands and code; a job's life.
	Run,
	/// Starting or waiting on agents.
	Agent,
	/// Anything else: a result, a question, memory.
	#[default]
	Other,
}

impl Cat {
	/// Every kind, in the overview's strip order.
	const ALL: [Self; 5] = [Self::Explore, Self::Edit, Self::Run, Self::Agent, Self::Other];

	/// The kind of a span that ran `tool` (omp's tool names) in a lane of a
	/// `job` or an agent: a span without a tool in a job's lane is the job's
	/// life, in an agent's its result.
	fn of(tool: Option<&str>, job: bool) -> Self {
		match tool {
			Some(
				"read" | "grep" | "glob" | "find" | "lsp" | "ast_grep" | "web_search" | "fetch"
				| "browser" | "github" | "gitlab" | "recall",
			) => Self::Explore,
			Some("edit" | "write" | "ast_edit" | "notebook" | "memory_edit") => Self::Edit,
			Some("bash" | "eval" | "debug" | "python" | "ssh" | "security_scan") => Self::Run,
			Some("task" | "wait") => Self::Agent,
			Some(_) => Self::Other,
			None if job => Self::Run,
			None => Self::Other,
		}
	}

	/// Its place in [`Cat::ALL`].
	const fn index(self) -> usize {
		self as usize
	}

	/// Its wire-free name (`data-cat`).
	const fn name(self) -> &'static str {
		match self {
			Self::Explore => "explore",
			Self::Edit => "edit",
			Self::Run => "run",
			Self::Agent => "agent",
			Self::Other => "other",
		}
	}

	/// Its word.
	fn word(self) -> Cow<'static, str> {
		match self {
			Self::Explore => tr!("tape.cat_explore"),
			Self::Edit => tr!("tape.cat_edit"),
			Self::Run => tr!("tape.cat_run"),
			Self::Agent => tr!("tape.cat_agent"),
			Self::Other => tr!("tape.cat_other"),
		}
	}
}

/// What a span's target is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetKind {
	/// A file, relative to the pane's cwd or absolute.
	File,
	/// An agent, by its ref.
	Agent,
	/// A background job, by its ref.
	Job,
	/// A URL.
	Url,
}

/// What a span is about: its door.
#[derive(Clone, Debug, PartialEq)]
struct Target {
	/// What it is.
	kind:  TargetKind,
	/// The path, ref or URL.
	value: String,
	/// A file's line.
	line:  Option<u64>,
}

impl Target {
	/// Reads a span's `target`; `None` without a known kind and a value.
	fn parse(p: Props<'_>) -> Option<Self> {
		let kind = match p.str("kind")? {
			"file" => TargetKind::File,
			"agent" => TargetKind::Agent,
			"job" => TargetKind::Job,
			"url" => TargetKind::Url,
			_ => return None,
		};
		let value = p.str("value").filter(|v| !v.is_empty())?.to_owned();
		#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a line")]
		let line = p.num("line").filter(|l| *l >= 1.0).map(|l| l as u64);
		Some(Self { kind, value, line })
	}
}

/// One stretch of an item's work.
#[derive(Clone, Debug, PartialEq)]
struct Span {
	/// When it started (ms epoch).
	t0:     f64,
	/// When it ended; `None` while it is under way.
	t1:     Option<f64>,
	/// How it went.
	state:  SpanState,
	/// What it was, in a short sentence.
	label:  String,
	/// The tool it ran, when it was a call.
	tool:   Option<String>,
	/// What it was about.
	target: Option<Target>,
	/// The programs its shell run started, oldest first.
	cmds:   Vec<Cmd>,
}

impl Span {
	/// When it ends on an axis ending at `now`: an open span runs to it.
	fn end(&self, now: f64) -> f64 {
		self.t1.unwrap_or(now).max(self.t0)
	}

	/// The commands it breaks down into: none below [`BREAKDOWN_MIN`].
	fn breakdown(&self) -> &[Cmd] {
		if self.cmds.len() < BREAKDOWN_MIN {
			&[]
		} else {
			&self.cmds
		}
	}

	/// Its kind of work in a lane of a `job` or an agent.
	fn cat(&self, job: bool) -> Cat {
		Cat::of(self.tool.as_deref(), job)
	}
}

/// A program a shell span's run started (`omp.tape.cmd`).
#[derive(Clone, Debug, PartialEq)]
struct Cmd {
	/// When it began (ms epoch).
	t0:    f64,
	/// When it ended; `None` while it runs.
	t1:    Option<f64>,
	/// How it went.
	state: SpanState,
	/// Its source on one line.
	label: String,
	/// How many times it ran: a command run more than once spans their
	/// summed time, ending at its last run.
	runs:  u32,
}

impl Cmd {
	/// Reads an `omp.tape.cmd` row; `None` for another row or one without
	/// `t0`.
	fn parse(p: Props<'_>) -> Option<Self> {
		if p.str("role") != Some(CMD) {
			return None;
		}
		#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a count")]
		let runs = p.num("runs").filter(|r| *r >= 1.0).map_or(1, |r| r as u32);
		Some(Self {
			t0: p.num("t0")?,
			t1: p.num("t1"),
			state: SpanState::parse(p.str("state")),
			label: p.str("label").unwrap_or_default().to_owned(),
			runs,
		})
	}

	/// When it ends on an axis ending at `now`: a running one runs to it.
	fn end(&self, now: f64) -> f64 {
		self.t1.unwrap_or(now).max(self.t0)
	}
}

/// The command of `cmds` (oldest first) running at `at` on an axis ending
/// at `now`: the latest-started one covering it, the first of those that
/// started together.
fn running(cmds: &[Cmd], at: f64, now: f64) -> Option<usize> {
	let mut found: Option<usize> = None;
	for (i, c) in cmds.iter().enumerate() {
		if c.t0 <= at && at <= c.end(now) && found.is_none_or(|f| cmds[f].t0 < c.t0) {
			found = Some(i);
		}
	}
	found
}

/// One fleet item and its spans.
#[derive(Clone, Debug, Default, PartialEq)]
struct Lane {
	/// Its ref: what `tray.thread` names.
	r#ref:  String,
	/// Its name.
	name:   String,
	/// A background job (else an agent).
	job:    bool,
	/// Its state.
	status: Status,
	/// Its one-line facts (`6m 08s · $0.34`), when omp sends them.
	meta:   Option<String>,
	/// Its spans, oldest first.
	spans:  Vec<Span>,
}

impl Lane {
	/// Its first span's start and its last one's end, on an axis ending at
	/// `now`; `None` without spans.
	fn extent(&self, now: f64) -> Option<(f64, f64)> {
		let first = self.spans.iter().map(|s| s.t0).reduce(f64::min)?;
		let last = self.spans.iter().map(|s| s.end(now)).reduce(f64::max)?;
		Some((first, last))
	}
}

/// Where a lane's time went, for the inspector.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Mix {
	/// Its spans, and how many failed.
	steps:  usize,
	failed: usize,
	/// The share of its time each kind took ([`Cat::ALL`]'s order), then
	/// Thinking: an agent's time between its calls.
	share:  [f64; 6],
}

impl Mix {
	/// `lane`'s mix on an axis ending at `now`.
	fn of(lane: &Lane, now: f64) -> Self {
		let mut mix = Self {
			steps: lane.spans.len(),
			failed: lane
				.spans
				.iter()
				.filter(|s| s.state == SpanState::Err)
				.count(),
			..Self::default()
		};
		let mut took = [0.0; 6];
		for s in &lane.spans {
			took[s.cat(lane.job).index()] += s.end(now) - s.t0;
		}
		if !lane.job
			&& let Some((first, last)) = lane.extent(now)
		{
			// What no span covers: the agent thinking between its calls.
			let mut spans: Vec<(f64, f64)> = lane.spans.iter().map(|s| (s.t0, s.end(now))).collect();
			spans.sort_by(|a, b| a.0.total_cmp(&b.0));
			let (mut covered, mut at) = (0.0, first);
			for (a, b) in spans {
				let a = a.max(at);
				if b > a {
					covered += b - a;
					at = b;
				}
			}
			took[5] = (last - first - covered).max(0.0);
		}
		let total: f64 = took.iter().sum();
		if total > 0.0 {
			mix.share = took.map(|t| t / total);
		}
		mix
	}
}

/// Where a door goes.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Door {
	/// The host opens this path or URL ([`Output::Open`]).
	Open(String),
	/// omp unfolds this item's thread (`tray.thread`), closing the Tape.
	Thread(String),
}

/// The door of `span` in `lane`: its target, else the lane's own thread.
fn door(lane: &Lane, span: Option<&Span>) -> Door {
	let Some(t) = span.and_then(|s| s.target.as_ref()) else {
		return Door::Thread(lane.r#ref.clone());
	};
	match t.kind {
		TargetKind::File => Door::Open(match t.line {
			Some(line) => format!("{}#L{line}", t.value),
			None => t.value.clone(),
		}),
		TargetKind::Url => Door::Open(t.value.clone()),
		TargetKind::Agent | TargetKind::Job => Door::Thread(t.value.clone()),
	}
}

/// The lane selection `at` moved `dir` lanes of `n`, kept to them; the
/// first lane when none was selected.
fn lane_step(at: Option<usize>, dir: i32, n: usize) -> Option<usize> {
	let last = n.checked_sub(1)?;
	Some(match at {
		None => 0,
		Some(i) if dir < 0 => i.saturating_sub(dir.unsigned_abs() as usize),
		Some(i) => (i + dir.unsigned_abs() as usize).min(last),
	})
}

/// The span the inspector shows at `at` (axis ending at `now`): the
/// latest-started one covering `at`, else the last one that ended by then;
/// `None` before the lane's first span.
fn moment(spans: &[Span], at: f64, now: f64) -> Option<usize> {
	let mut covering: Option<usize> = None;
	let mut before: Option<usize> = None;
	for (i, s) in spans.iter().enumerate() {
		if s.t0 > at {
			continue;
		}
		if at <= s.end(now) {
			if covering.is_none_or(|c| spans[c].t0 <= s.t0) {
				covering = Some(i);
			}
		} else if before.is_none_or(|b| spans[b].end(now) <= s.end(now)) {
			before = Some(i);
		}
	}
	covering.or(before)
}

/// The span `,` (`dir` -1) or `.` (1) goes to from the moment `at` of `n`
/// spans: the one before or after it, the first one before any.
fn hop(at: Option<usize>, dir: i32, n: usize) -> Option<usize> {
	let last = n.checked_sub(1)?;
	match at {
		None => (dir > 0).then_some(0),
		Some(i) if dir < 0 => i.checked_sub(1),
		Some(i) => (i < last).then_some(i + 1),
	}
}

/// Reads the Tape's data: its axis (`start`, `now`), `follow` and lanes.
fn read(doc: &Document, node: &Node) -> (f64, f64, Option<bool>, Vec<Lane>) {
	let p = Props(node.props());
	let mut lanes = Vec::new();
	for id in node.children() {
		let Some(lane) = doc.get(id) else { continue };
		let lp = Props(lane.props());
		if lp.str("role") != Some(LANE) {
			continue;
		}
		let spans = lane
			.children()
			.iter()
			.filter_map(|id| doc.get(id))
			.filter_map(|s| {
				let sp = Props(s.props());
				if sp.str("role") != Some(SPAN) {
					return None;
				}
				Some(Span {
					t0:     sp.num("t0")?,
					t1:     sp.num("t1"),
					state:  SpanState::parse(sp.str("state")),
					label:  sp.str("label").unwrap_or_default().to_owned(),
					tool:   sp.str("tool").filter(|t| !t.is_empty()).map(str::to_owned),
					target: sp.obj("target").and_then(Target::parse),
					cmds:   s
						.children()
						.iter()
						.filter_map(|id| doc.get(id))
						.filter_map(|c| Cmd::parse(Props(c.props())))
						.collect(),
				})
			})
			.collect();
		let r#ref = lp.str("ref").unwrap_or(id).to_owned();
		lanes.push(Lane {
			name: lp.str("name").unwrap_or(&r#ref).to_owned(),
			r#ref,
			job: lp.str("kind") == Some("job"),
			status: Status::parse(lp.str("status").unwrap_or_default()),
			meta: lp.str("meta").filter(|m| !m.is_empty()).map(str::to_owned),
			spans,
		});
	}
	let spans = || lanes.iter().flat_map(|l| l.spans.iter());
	let now = p
		.num("now")
		.or_else(|| spans().map(|s| s.t1.unwrap_or(s.t0)).reduce(f64::max))
		.unwrap_or(0.0);
	let start = p
		.num("start")
		.or_else(|| spans().map(|s| s.t0).reduce(f64::min))
		.unwrap_or(now)
		.min(now);
	(start, now, p.bool("follow"), lanes)
}

/// A drawn span.
struct SpanEl {
	/// Its block.
	el:    NodeId,
	/// Its glyph and label.
	glyph: NodeId,
	label: NodeId,
	/// The span it shows, its `left` and `width` in its strip (percent) and
	/// whether it is the moment.
	shown: Option<(Span, f32, f32, bool)>,
	/// How much of it shows at its width ([`Fits`]).
	fits:  Fits,
	/// A tick along it per command of its breakdown, where the command ran.
	ticks: Vec<NodeId>,
}

/// How much of a span shows at its drawn width.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Fits {
	/// Its glyph and label.
	#[default]
	All,
	/// Its glyph alone (`.narrow`).
	Glyph,
	/// Its color alone (`.tiny`).
	Bare,
}

impl Fits {
	/// What a span `w` px wide shows.
	fn of(w: f32) -> Self {
		if w < TINY_W {
			Self::Bare
		} else if w < NARROW_W {
			Self::Glyph
		} else {
			Self::All
		}
	}
}

/// A drawn lane.
struct Row {
	/// Its ref.
	r#ref: String,
	/// Its row.
	el:    NodeId,
	/// Its name column's glyph, name and meta.
	glyph: NodeId,
	name:  NodeId,
	meta:  NodeId,
	/// The strip in its track the window moves, and its `left` and `width`
	/// as drawn (percent).
	strip: NodeId,
	place: (f32, f32),
	spans: Vec<SpanEl>,
	/// The lane it shows and whether it is selected.
	shown: Option<(Lane, bool)>,
	/// Its meta as drawn.
	facts: String,
}

/// A drawn step of the list.
struct Call {
	el:    NodeId,
	time:  NodeId,
	glyph: NodeId,
	label: NodeId,
	dur:   NodeId,
	/// The span, start and duration it shows.
	shown: Option<(Span, String, String)>,
	/// Its span's breakdown, listed under it.
	cmds:  Option<Cmds>,
}

/// A step's commands as drawn: a list after its row.
struct Cmds {
	el:   NodeId,
	rows: Vec<CmdRow>,
}

/// A drawn command of a step: its state, source, runs, where in the step
/// it ran and how long it took.
struct CmdRow {
	el:    NodeId,
	glyph: NodeId,
	label: NodeId,
	runs:  NodeId,
	bar:   NodeId,
	dur:   NodeId,
}

/// The selected lane's steps as drawn.
#[derive(Default)]
struct Log {
	/// The lane they are of.
	lane:  Option<String>,
	calls: Vec<Call>,
	/// The moment's step.
	at:    Option<usize>,
	/// The moment's command running at the cursor: its step and its place
	/// in the step's breakdown.
	cmd:   Option<(usize, usize)>,
}

/// The inspector's parts.
struct Insp {
	badge:  NodeId,
	cat:    NodeId,
	title:  NodeId,
	meta:   NodeId,
	door:   NodeId,
	d_icon: NodeId,
	d_val:  NodeId,
	d_sub:  NodeId,
	/// The lane's name and steps, its mix bar's segments and their key's
	/// items (Thinking last).
	lane:   NodeId,
	stats:  NodeId,
	segs:   [NodeId; 6],
	keys:   [NodeId; 6],
	retry:  NodeId,
	open:   NodeId,
	/// The door's icon drawn.
	icon:   Option<Icon>,
	/// The mix drawn.
	mix:    Option<(String, Mix)>,
}

/// The parts [`build`] makes.
struct Dom {
	live:    NodeId,
	n:       NodeId,
	elapsed: NodeId,
	failed:  NodeId,
	zout:    NodeId,
	zval:    NodeId,
	fit:     NodeId,
	follow:  NodeId,
	over:    NodeId,
	ticks:   NodeId,
	/// The ruler's strip, and the strip over the lanes.
	rstrip:  NodeId,
	cstrip:  NodeId,
	ph:      NodeId,
	grid:    NodeId,
	curbox:  NodeId,
	edge:    NodeId,
	cur:     NodeId,
	none:    NodeId,
	log_h:   NodeId,
	log_n:   NodeId,
	calls:   NodeId,
	time:    NodeId,
	mode:    NodeId,
	insp:    Insp,
}

/// The ruler's and the lanes' marks drawn, each element with what it shows
/// (places on the virtual axis), reused as they come and go ([`reuse`]).
#[derive(Default)]
struct Marks {
	/// The ruler they show.
	ruler:  Ruler,
	labels: Vec<(NodeId, Tick)>,
	minor:  Vec<(NodeId, f64)>,
	grid:   Vec<(NodeId, f64)>,
	folds:  Vec<(NodeId, (f64, f64))>,
	/// The strips' place, and the reference length they were placed
	/// against, as drawn.
	place:  (f32, f32),
	uref:   f64,
}

/// What a press took.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Drag {
	/// The cursor, along the ruler or a track while the whole axis shows.
	Scrub,
	/// A track while zoomed, pressed at `x0`: a click places the cursor,
	/// a drag pans (`last` its latest x).
	Track { x0: f32, last: f32, moved: bool },
	/// The overview's window, pressed at `x0`.
	Over { grab: Grab, x0: f32, moved: bool },
}

/// Where a pointer acts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
	/// The lanes.
	Grid,
	/// The ruler.
	Ruler,
	/// The overview.
	Over,
}

/// A drawn Tape.
#[derive(Default)]
pub struct Tape {
	/// The root element.
	root:   Option<NodeId>,
	dom:    Option<Dom>,
	/// The axis and lanes as last read.
	axis:   Axis,
	lanes:  Vec<Lane>,
	/// The selected lane's ref.
	sel:    Option<String>,
	/// The cursor's time; `None` follows the live edge.
	cursor: Option<f64>,
	/// The `follow` prop as last read.
	follow: Option<bool>,
	/// What the tracks show, and its window as last drawn.
	view:   View,
	win:    (f64, f64),
	/// The virtual length spans are placed against ([`REF_SPREAD`]).
	uref:   f64,
	/// A press under way.
	drag:   Option<Drag>,
	rows:   Vec<Row>,
	marks:  Marks,
	log:    Log,
	/// The axis' width as last laid out (px); 0 before.
	width:  f32,
	/// The keyboard came to it once it was laid out.
	keyed:  bool,
}

impl Tape {
	/// The selected lane's index: its ref's, else the first lane.
	fn sel_index(&self) -> Option<usize> {
		self
			.sel
			.as_ref()
			.and_then(|r| self.lanes.iter().position(|l| &l.r#ref == r))
			.or_else(|| (!self.lanes.is_empty()).then_some(0))
	}

	/// The selected lane.
	fn lane(&self) -> Option<&Lane> {
		self.sel_index().map(|i| &self.lanes[i])
	}

	/// The cursor's time.
	fn at(&self) -> f64 {
		self.cursor.unwrap_or(self.axis.now)
	}

	/// The moment's index in the selected lane.
	fn moment_index(&self) -> Option<usize> {
		moment(&self.lane()?.spans, self.at(), self.axis.now)
	}

	/// The span the inspector shows.
	fn moment(&self) -> Option<&Span> {
		let i = self.moment_index()?;
		self.lane().map(|l| &l.spans[i])
	}

	/// Selects lane `i`.
	fn select(&mut self, i: usize) {
		if let Some(l) = self.lanes.get(i) {
			self.sel = Some(l.r#ref.clone());
		}
	}

	/// Puts the cursor at `t` and the window over it.
	fn place(&mut self, t: f64) {
		self.cursor = self.axis.cursor_at(t);
		self.view = self.view.reveal(&self.axis, self.at());
	}

	/// The cursor's place along the window, in `0..=1` while it shows.
	fn cursor_x(&self) -> f64 {
		let (a, b) = self.win;
		if b <= a {
			1.0
		} else {
			(self.axis.u(self.at()) - a) / (b - a)
		}
	}

	/// Zoomed by `factor` about the cursor while it shows, else the middle.
	fn zoom_keyed(&mut self, factor: f64) {
		self.win = self.view.window(&self.axis);
		let x = self.cursor_x();
		let k = if (0.0..=1.0).contains(&x) { x } else { 0.5 };
		self.view = self.view.zoom(&self.axis, factor, k);
	}
}

/// The Tape `id`'s state, when drawn.
fn tape_mut<'s>(st: &'s mut State, id: &str) -> Option<&'s mut Tape> {
	st.nodes
		.get_mut(id)
		.and_then(|m| m.state.as_mut())
		.and_then(|s| s.downcast_mut::<Tape>())
}

/// Builds or patches the Tape (see the module docs).
pub fn render(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, pass: Pass) {
	let id = node.id().to_owned();
	if pass.first || m.get::<Tape>().is_none_or(|t| t.dom.is_none()) {
		let dom = build(cx, m.el, &id);
		let root = m.el;
		let t = m.state::<Tape>();
		*t = Tape { root: Some(root), dom: Some(dom), ..Tape::default() };
	}
	m.kids = Vec::new();
	// Fits its spans to their widths after each draw and as it resizes.
	m.fit = Some(FitWhen { box_size: true, resize: true, ..FitWhen::default() });
	cx.st.chrome.tape = Some(id);
	let (start, now, follow, lanes) = read(cx.doc(), node);
	let t = m.state::<Tape>();
	t.axis = Axis::new(start, now, &lanes);
	t.lanes = lanes;
	// omp asking to follow (again) brings the cursor to the live edge.
	if follow == Some(true) && t.follow != Some(true) {
		t.cursor = None;
		t.view = t.view.follow(&t.axis);
	}
	t.follow = follow;
	// A cursor the axis outgrew backwards (a new start) stays on it.
	if let Some(c) = t.cursor {
		t.cursor = t.axis.cursor_at(c);
	}
	draw(cx.ui, t);
}

/// After a draw, laid out: takes the keyboard once it shows, and draws
/// again for a new width (the ruler's labels, what each span's width holds:
/// [`Fits`]).
pub fn fit(cx: &mut Cx<'_>, _node: &Node, m: &mut Mounted) {
	let ui = &mut *cx.ui;
	let t = m.state::<Tape>();
	let Some((grid, ticks)) = t.dom.as_ref().map(|d| (d.grid, d.ticks)) else {
		return;
	};
	if !t.keyed && ui.is_attached(grid) {
		ui.focus(grid);
		t.keyed = true;
	}
	let w = ui.rect(ticks).raw().w;
	if w > 0.0 && (w - t.width).abs() >= 1.0 {
		t.width = w;
		draw(ui, t);
	}
}

/// Gives the keyboard to the view's Tape while one shows; whether one shows.
///
/// It shows in the view's layer (`st`'s third region) and keeps the keys
/// it holds already (its lanes, one of its buttons): whatever took them, a
/// press on the sheet's margin or a frame, must not leave its Esc and arrows
/// to the program under it.
pub fn hold(st: &State, ui: &mut UiDocument) -> bool {
	let Some(grid) = st
		.chrome
		.tape
		.as_deref()
		.and_then(|id| st.nodes.get(id))
		.and_then(|m| m.get::<Tape>())
		.and_then(|t| t.dom.as_ref())
		.map(|d| d.grid)
	else {
		return false;
	};
	let layer = st.regions[2];
	if !ui.is_attached(grid) || !ui.ancestors(grid).any(|a| a == layer) {
		return false;
	}
	if ui
		.focused()
		.is_none_or(|f| ui.closest(f, ".sf-tape").is_none())
	{
		ui.focus(grid);
	}
	true
}

/// Appends a `tag` with `class` to `parent`.
fn add(ui: &mut UiDocument, parent: NodeId, tag: Tag, class: &str) -> NodeId {
	let el = ui.create(tag);
	if !class.is_empty() {
		ui.add_class(el, class);
	}
	ui.append(parent, el);
	el
}

/// Appends a span of `text` with `class` to `parent`.
fn label(ui: &mut UiDocument, parent: NodeId, class: &str, text: &str) -> NodeId {
	let el = add(ui, parent, Tag::Span, class);
	ui.set_text(el, text);
	el
}

/// Appends a keycap.
fn kbd(ui: &mut UiDocument, parent: NodeId, key: &str) {
	let el = label(ui, parent, "kbd", key);
	ui.set_attr(el, "aria-hidden", "true");
}

/// Appends a swatch in the color of the kind its parent's `data-cat` names.
fn swatch(ui: &mut UiDocument, parent: NodeId) -> NodeId {
	let el = add(ui, parent, Tag::I, "sf-tape-sw");
	ui.set_attr(el, "aria-hidden", "true");
	el
}

/// A button with `class` and `text` in `parent`, titled `title`, doing what
/// [`press`] says for `what` when clicked.
fn button(
	cx: &mut Cx<'_>,
	parent: NodeId,
	class: &str,
	text: &str,
	title: Option<&str>,
	id: &str,
	what: Press,
) -> NodeId {
	let b = add(cx.ui, parent, Tag::Button, class);
	if !text.is_empty() {
		label(cx.ui, b, "t", text);
	}
	if let Some(title) = title {
		cx.ui.set_attr(b, "title", title.to_owned());
	}
	let key = id.to_owned();
	cx.on(b, EventKind::Click, move |st, ui, ev| {
		ev.stop();
		press(st, ui, &key, what, ev);
	});
	b
}

/// What a control of the Tape does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Press {
	/// Close it (Back, Esc).
	Close,
	/// Back to the live edge.
	Follow,
	/// The moment's door.
	Door,
	/// The selected lane's thread.
	Thread,
	/// Retry the selected lane.
	Retry,
	/// Show less time, about the cursor.
	ZoomIn,
	/// Show more time.
	ZoomOut,
	/// Show the whole axis.
	Fit,
	/// Fit the window to the moment.
	Focus,
}

/// Builds the Tape's parts and their handlers.
fn build(cx: &mut Cx<'_>, el: NodeId, id: &str) -> Dom {
	let ui = &mut *cx.ui;
	ui.add_class(el, "sf-tape");
	ui.add_class(el, "follow");
	ui.set_attr(el, "aria-label", tr!("tape.title"));
	let head = add(ui, el, Tag::Div, "sf-tape-head");
	let top = add(ui, head, Tag::Div, "sf-tape-top");
	let h1 = add(ui, top, Tag::H1, "sf-tape-title");
	ui.set_text(h1, &tr!("tape.title"));
	let live = label(ui, top, "sf-tape-live", "");
	ui.set_attr(live, "data-status", "running");
	let g = fleet::glyph(ui, live, Status::Running);
	ui.add_class(g, "sf-tape-glyph");
	label(ui, live, "", &tr!("tape.live"));
	add(ui, top, Tag::Span, "sf-tape-gap");
	let back = button(
		cx,
		top,
		"sf-tape-back",
		&tr!("tape.back"),
		Some(&tr!("tape.back_key")),
		id,
		Press::Close,
	);
	kbd(cx.ui, back, "Esc");
	let ui = &mut *cx.ui;
	let sub = add(ui, head, Tag::Div, "sf-tape-sub");
	let n = label(ui, sub, "sf-tape-n", "");
	let elapsed = label(ui, sub, "sf-tape-el", "");
	let failed = label(ui, sub, "sf-tape-failed", "");
	let controls = add(ui, sub, Tag::Div, "sf-tape-controls");
	// Fit comes and goes to the left so + stays under the pointer.
	let fit = button(
		cx,
		controls,
		"sf-tape-fit",
		&tr!("tape.fit"),
		Some(&tr!("tape.fit_key")),
		id,
		Press::Fit,
	);
	let zoom = add(cx.ui, controls, Tag::Div, "sf-tape-zoom");
	cx.ui.set_attr(zoom, "role", "group");
	cx.ui.set_attr(zoom, "aria-label", tr!("tape.zoom"));
	let zout =
		button(cx, zoom, "sf-tape-zout", "−", Some(&tr!("tape.zoom_out")), id, Press::ZoomOut);
	let zval = label(cx.ui, zoom, "sf-tape-zv", "");
	button(cx, zoom, "sf-tape-zin", "+", Some(&tr!("tape.zoom_in")), id, Press::ZoomIn);
	let follow = button(
		cx,
		controls,
		"sf-tape-follow",
		&tr!("tape.follow"),
		Some(&tr!("tape.follow_key")),
		id,
		Press::Follow,
	);

	// The overview, its legend in the name column's place.
	let ui = &mut *cx.ui;
	let orow = add(ui, el, Tag::Div, "sf-tape-orow");
	let legend = add(ui, orow, Tag::Div, "sf-tape-legend");
	ui.set_attr(legend, "aria-label", tr!("tape.legend"));
	for cat in Cat::ALL {
		let item = add(ui, legend, Tag::Span, "sf-tape-lg");
		ui.set_attr(item, "data-cat", cat.name());
		swatch(ui, item);
		label(ui, item, "", &cat.word());
	}
	let over = add(ui, orow, Tag::Div, "sf-tape-over");
	ui.set_attr(over, "role", "img");
	ui.set_attr(over, "aria-label", tr!("tape.overview"));
	ui.set_painted(over, Overview::default());

	let axis = add(ui, el, Tag::Div, "sf-tape-axis");
	label(ui, axis, "sf-tape-axis-h", &tr!("tape.axis"));
	let ticks = add(ui, axis, Tag::Div, "sf-tape-ticks");
	ui.set_attr(ticks, "role", "slider");
	ui.set_attr(ticks, "aria-label", tr!("tape.cursor_label"));
	let rstrip = add(ui, ticks, Tag::Div, "sf-tape-strip");
	ui.set_attr(rstrip, "aria-hidden", "true");
	let ph = label(ui, rstrip, "sf-tape-ph", "");

	let body = add(ui, el, Tag::Div, "sf-tape-body");
	let grid = add(ui, body, Tag::Div, "sf-tape-grid");
	ui.set_attr(grid, "role", "listbox");
	ui.set_attr(grid, "tabindex", "0");
	ui.set_attr(grid, "aria-label", tr!("tape.lanes_label"));
	let curbox = add(ui, grid, Tag::Div, "sf-tape-curbox");
	ui.set_attr(curbox, "aria-hidden", "true");
	let cstrip = add(ui, curbox, Tag::Div, "sf-tape-strip");
	// Gridlines and folds go in before these ([`draw_axis`]).
	let edge = add(ui, cstrip, Tag::I, "sf-tape-edge");
	let cur = add(ui, cstrip, Tag::I, "sf-tape-cur");
	let none = add(ui, body, Tag::Div, "sf-tape-none");
	ui.set_text(none, &tr!("tape.empty"));

	let lower = add(ui, el, Tag::Div, "sf-tape-lower");
	let log = add(ui, lower, Tag::Div, "sf-tape-log");
	let lhead = add(ui, log, Tag::Div, "sf-tape-log-head");
	let log_h = label(ui, lhead, "sf-tape-eyebrow", "");
	ui.set_attr(log_h, "role", "heading");
	add(ui, lhead, Tag::Span, "sf-tape-gap");
	let log_n = label(ui, lhead, "sf-tape-log-n", "");
	let calls = add(ui, log, Tag::Div, "sf-tape-calls");
	ui.set_attr(calls, "role", "list");

	let aside = add(ui, lower, Tag::Aside, "sf-tape-insp");
	// What it shows scrolls when it runs long; the lane's actions stay below it.
	let ibody = add(ui, aside, Tag::Div, "sf-tape-insp-body");
	let eyebrow = label(ui, ibody, "sf-tape-eyebrow", &tr!("tape.moment"));
	ui.set_attr(eyebrow, "role", "heading");
	let card = add(ui, ibody, Tag::Div, "sf-tape-moment");
	let chips_row = add(ui, card, Tag::Div, "sf-tape-chips");
	// The state's shape, then its word; the kind's swatch, then its word.
	let badge = add(ui, chips_row, Tag::Span, "sf-tape-badge");
	fleet::glyph(ui, badge, Status::Running);
	add(ui, badge, Tag::Span, "");
	let cat = add(ui, chips_row, Tag::Span, "sf-tape-cat");
	swatch(ui, cat);
	add(ui, cat, Tag::Span, "");
	let title = add(ui, card, Tag::H2, "sf-tape-insp-title");
	let meta = add(ui, card, Tag::Div, "sf-tape-insp-meta");
	let door = button(cx, ibody, "sf-tape-door", "", None, id, Press::Door);
	let ui = &mut *cx.ui;
	// The door's parts: its kind's icon, then what and where, then ↗.
	let d_icon = add(ui, door, Tag::Span, "sf-tape-door-ic");
	ui.set_attr(d_icon, "aria-hidden", "true");
	let words = add(ui, door, Tag::Span, "sf-tape-door-w");
	let d_val = add(ui, words, Tag::Span, "sf-tape-door-v");
	let d_sub = add(ui, words, Tag::Span, "sf-tape-door-s");
	let go = add(ui, door, Tag::Span, "sf-tape-door-go");
	ui.set_attr(go, "aria-hidden", "true");
	chips::append_icon(ui, go, Icon::Open);
	let lane = label(ui, ibody, "sf-tape-eyebrow", "");
	ui.set_attr(lane, "role", "heading");
	let stats = label(ui, ibody, "sf-tape-stats", "");
	let bar = add(ui, ibody, Tag::Div, "sf-tape-mix");
	ui.set_attr(bar, "aria-hidden", "true");
	let mkey = add(ui, ibody, Tag::Div, "sf-tape-mkey");
	let kinds = Cat::ALL.map(Cat::name);
	let names: [&str; 6] = [kinds[0], kinds[1], kinds[2], kinds[3], kinds[4], "think"];
	let segs = names.map(|name| {
		let s = add(ui, bar, Tag::I, "");
		ui.set_attr(s, "data-cat", name);
		s
	});
	let keys = names.map(|name| {
		let k = add(ui, mkey, Tag::Span, "sf-tape-lg");
		ui.set_attr(k, "data-cat", name);
		swatch(ui, k);
		add(ui, k, Tag::Span, "");
		k
	});
	let acts = add(ui, aside, Tag::Div, "sf-tape-acts");
	let retry = button(cx, acts, "sf-tape-retry", " ", None, id, Press::Retry);
	let open = button(cx, acts, "sf-tape-open", " ", None, id, Press::Thread);
	kbd(cx.ui, open, "↵");

	let ui = &mut *cx.ui;
	let foot = add(ui, el, Tag::Div, "sf-tape-foot");
	let time = add(ui, foot, Tag::Strong, "sf-tape-time");
	let mode = label(ui, foot, "sf-tape-mode", "");
	add(ui, foot, Tag::Span, "sf-tape-gap");
	let keys_el = add(ui, foot, Tag::Span, "sf-tape-keys");
	for (caps, what) in [
		(&["←", "→"][..], tr!("tape.key_step")),
		(&["↑", "↓"][..], tr!("tape.key_lane")),
		(&[",", "."][..], tr!("tape.key_hop")),
		(&["W", "S"][..], tr!("tape.key_zoom")),
		(&["A", "D"][..], tr!("tape.key_pan")),
		(&["F"][..], tr!("tape.key_focus")),
		(&["0"][..], tr!("tape.key_fit")),
		(&["↵"][..], tr!("tape.key_open")),
		(&["Esc"][..], tr!("tape.key_glance")),
	] {
		let k = add(ui, keys_el, Tag::Span, "sf-tape-key");
		for cap in caps {
			kbd(ui, k, cap);
		}
		label(ui, k, "", &what);
	}

	wire(cx, el, id, [grid, ticks, over, calls]);
	Dom {
		live,
		n,
		elapsed,
		failed,
		zout,
		zval,
		fit,
		follow,
		over,
		ticks,
		rstrip,
		cstrip,
		ph,
		grid,
		curbox,
		edge,
		cur,
		none,
		log_h,
		log_n,
		calls,
		time,
		mode,
		insp: Insp {
			badge,
			cat,
			title,
			meta,
			door,
			d_icon,
			d_val,
			d_sub,
			lane,
			stats,
			segs,
			keys,
			retry,
			open,
			icon: None,
			mix: None,
		},
	}
}

/// The Tape's handlers on its root `el`, lanes, ruler, overview and steps.
fn wire(cx: &mut Cx<'_>, el: NodeId, id: &str, [grid, ticks, over, calls]: [NodeId; 4]) {
	let key = id.to_owned();
	cx.on(el, EventKind::KeyDown, move |st, ui, ev| keydown(st, ui, &key, ev));
	// Every press stays in the Tape: the pane under it would hand the keys to
	// the program. A button still takes focus as pressed; anywhere else the
	// keys stay in the Tape, on its lanes unless they are in it already.
	let key = id.to_owned();
	cx.on(el, EventKind::PointerDown, move |st, ui, ev| {
		ev.stop();
		if ui.closest(ev.target, "button").is_some() {
			return;
		}
		ev.keep_focus();
		let inside = ui
			.focused()
			.is_some_and(|f| ui.closest(f, ".sf-tape").is_some());
		if !inside
			&& let Some(grid) = tape_mut(st, &key)
				.and_then(|t| t.dom.as_ref())
				.map(|d| d.grid)
		{
			ui.focus(grid);
		}
	});
	for (el, part) in [(grid, Part::Grid), (ticks, Part::Ruler), (over, Part::Over)] {
		let key = id.to_owned();
		cx.on(el, EventKind::PointerDown, move |st, ui, ev| down(st, ui, &key, ev, part));
		let key = id.to_owned();
		cx.on(el, EventKind::PointerMove, move |st, ui, ev| {
			if let Some(t) = tape_mut(st, &key) {
				moved(ui, t, ev.x);
			}
		});
		let key = id.to_owned();
		cx.on(el, EventKind::PointerUp, move |st, ui, _ev| {
			if let Some(t) = tape_mut(st, &key) {
				up(ui, t, true);
			}
		});
		for kind in [EventKind::PointerCancel, EventKind::LostPointerCapture] {
			let key = id.to_owned();
			cx.on(el, kind, move |st, ui, _ev| {
				if let Some(t) = tape_mut(st, &key) {
					up(ui, t, false);
				}
			});
		}
		if part != Part::Ruler {
			let key = id.to_owned();
			cx.on(el, EventKind::Wheel, move |st, ui, ev| wheel(st, ui, &key, ev, part));
			let key = id.to_owned();
			cx.on(el, EventKind::Magnify, move |st, ui, ev| wheel(st, ui, &key, ev, part));
		}
	}
	// A double click on a span fits the window to it; on a lane's name, its
	// thread opens.
	let key = id.to_owned();
	cx.on(grid, EventKind::DblClick, move |st, ui, ev| {
		let Some(t) = tape_mut(st, &key) else { return };
		if let Some(span) = ui.closest(ev.target, ".sf-tape-span") {
			ev.stop();
			let found = t
				.rows
				.iter()
				.enumerate()
				.find_map(|(i, r)| r.spans.iter().position(|s| s.el == span).map(|k| (i, k)));
			if let Some((i, k)) = found
				&& let Some(s) = t.lanes.get(i).and_then(|l| l.spans.get(k))
			{
				t.view = View::focus(&t.axis, s.t0, s.end(t.axis.now));
				draw(ui, t);
			}
		} else if ui.closest(ev.target, ".sf-tape-label").is_some() {
			ev.stop();
			press(st, ui, &key, Press::Thread, ev);
		}
	});
	let key = id.to_owned();
	cx.on(over, EventKind::DblClick, move |st, ui, ev| {
		ev.stop();
		press(st, ui, &key, Press::Fit, ev);
	});
	// A step of the list, or a command under it, puts the cursor at its
	// start; a double click fits the window to it.
	for (kind, focus) in [(EventKind::Click, false), (EventKind::DblClick, true)] {
		let key = id.to_owned();
		cx.on(calls, kind, move |st, ui, ev| {
			let Some(t) = tape_mut(st, &key) else { return };
			let hit = if let Some(row) = ui.closest(ev.target, ".sf-tape-cmd") {
				t.log.calls.iter().enumerate().find_map(|(k, c)| {
					let j = c.cmds.as_ref()?.rows.iter().position(|r| r.el == row)?;
					Some((k, Some(j)))
				})
			} else {
				ui.closest(ev.target, ".sf-tape-call")
					.and_then(|row| t.log.calls.iter().position(|c| c.el == row))
					.map(|k| (k, None))
			};
			let Some((k, j)) = hit else { return };
			let Some(span) = t.lane().and_then(|l| l.spans.get(k)) else {
				return;
			};
			let now = t.axis.now;
			let (t0, t1) = match j.and_then(|j| span.cmds.get(j)) {
				Some(c) => (c.t0, c.end(now)),
				None => (span.t0, span.end(now)),
			};
			ev.stop();
			if focus {
				t.view = View::focus(&t.axis, t0, t1);
			}
			t.place(t0);
			draw(ui, t);
		});
	}
}

/// A press on `part`: on the lanes it selects the lane under it, and on a
/// track places the cursor and scrubs (the whole axis showing) or readies a
/// click or a pan (zoomed); on the ruler it scrubs; on the overview it takes
/// what [`Grab::at`] says.
fn down(st: &mut State, ui: &mut UiDocument, id: &str, ev: &mut Event, part: Part) {
	let Some(t) = tape_mut(st, id) else { return };
	let Some(d) = t.dom.as_ref() else { return };
	let (grid, over) = (d.grid, d.over);
	if part == Part::Grid {
		let row = ui.closest(ev.target, ".sf-tape-lane");
		if let Some(i) = row.and_then(|r| t.rows.iter().position(|w| w.el == r)) {
			t.select(i);
		}
		if ui.closest(ev.target, ".sf-tape-track").is_none() {
			draw(ui, t);
			ui.focus(grid);
			return;
		}
	}
	if t.lanes.is_empty() {
		return;
	}
	ev.prevent();
	ui.focus(grid);
	ui.set_pointer_capture(ev.current);
	if let Some(root) = t.root {
		ui.add_class(root, "drag");
	}
	t.drag = Some(match part {
		Part::Grid if t.view.zoomed() => Drag::Track { x0: ev.x, last: ev.x, moved: false },
		Part::Grid | Part::Ruler => {
			scrub_to(ui, t, ev.x);
			Drag::Scrub
		},
		Part::Over => {
			let r = ui.rect(over).raw();
			let len = t.axis.ulen();
			let (a, b) = t.win;
			let xs = |u: f64| {
				#[expect(clippy::cast_possible_truncation, reason = "px")]
				let x = (u / len) as f32;
				x.mul_add(r.w, r.x)
			};
			let u = over_u(r, len, ev.x);
			Drag::Over {
				grab:  Grab::at(ev.x, u, (a, b), (xs(a), xs(b)), t.view.zoomed()),
				x0:    ev.x,
				moved: false,
			}
		},
	});
	draw(ui, t);
}

/// Where viewport `x` falls on the virtual axis `len` long that overview
/// rect `r` paints.
fn over_u(r: gfx::Rect, len: f64, x: f32) -> f64 {
	if r.w <= 0.0 {
		0.0
	} else {
		f64::from((x - r.x) / r.w) * len
	}
}

/// The pointer moving to viewport `x` during a press ([`Drag`]).
fn moved(ui: &mut UiDocument, t: &mut Tape, x: f32) {
	let Some(drag) = t.drag else { return };
	let Some((ticks, over)) = t.dom.as_ref().map(|d| (d.ticks, d.over)) else {
		return;
	};
	match drag {
		Drag::Scrub => scrub_to(ui, t, x),
		Drag::Track { x0, last, moved } => {
			let moved = moved || (x - x0).abs() > DRAG_PX;
			if moved {
				let w = ui.rect(ticks).raw().w;
				if w > 0.0 {
					t.view = t.view.pan(&t.axis, f64::from((last - x) / w));
				}
			}
			t.drag = Some(Drag::Track { x0, last: if moved { x } else { last }, moved });
		},
		Drag::Over { grab, x0, moved } => {
			let moved = moved || (x - x0).abs() > DRAG_PX;
			let u = over_u(ui.rect(over).raw(), t.axis.ulen(), x);
			if (moved || !matches!(grab, Grab::Make { .. }))
				&& let Some((a, b)) = grab.window(u)
			{
				t.view = View::of(&t.axis, a, b);
			}
			t.drag = Some(Drag::Over { grab, x0, moved });
		},
	}
	draw(ui, t);
}

/// The press ending: released (`done`) or taken away. A click on a zoomed
/// track places the cursor; one beside the overview's window centers the
/// window there.
fn up(ui: &mut UiDocument, t: &mut Tape, done: bool) {
	let Some(drag) = t.drag.take() else { return };
	if let Some(root) = t.root {
		ui.remove_class(root, "drag");
	}
	if done {
		match drag {
			Drag::Track { x0, moved: false, .. } => scrub_to(ui, t, x0),
			Drag::Over { grab: Grab::Make { anchor }, moved: false, .. } if t.view.zoomed() => {
				let (a, b) = t.win;
				let w = b - a;
				t.view = View::of(&t.axis, anchor - w / 2.0, anchor + w / 2.0);
			},
			_ => {},
		}
	}
	draw(ui, t);
}

/// Puts the cursor at viewport `x` over the ruler's window.
fn scrub_to(ui: &mut UiDocument, t: &mut Tape, x: f32) {
	let Some(d) = t.dom.as_ref() else { return };
	let r = ui.rect(d.ticks).raw();
	if r.w <= 0.0 {
		return;
	}
	let (a, b) = t.win;
	let u = f64::from((x - r.x) / r.w).mul_add(b - a, a);
	t.cursor = t.axis.cursor_at(t.axis.t_of(u));
}

/// A wheel or pinch over the tracks or the overview: sideways (or with
/// Shift) it pans, else it zooms about the pointer. Over the lanes' names
/// the wheel scrolls them as ever.
fn wheel(st: &mut State, ui: &mut UiDocument, id: &str, ev: &mut Event, part: Part) {
	let Some(t) = tape_mut(st, id) else { return };
	let Some((ticks, over)) = t.dom.as_ref().map(|d| (d.ticks, d.over)) else {
		return;
	};
	let r = ui.rect(if part == Part::Over { over } else { ticks }).raw();
	if t.lanes.is_empty() || r.w <= 0.0 || ev.x < r.x || ev.x > r.x + r.w {
		return;
	}
	let (a, b) = t.win;
	let len = t.axis.ulen();
	// The pointer's place along the window, and the window's share a px is.
	let (k, per_px) = if part == Part::Over {
		let u = over_u(r, len, ev.x);
		((u - a) / (b - a), len / f64::from(r.w) / (b - a))
	} else {
		(f64::from((ev.x - r.x) / r.w), 1.0 / f64::from(r.w))
	};
	if ev.kind == EventKind::Magnify {
		if ev.scale > 0.0 {
			t.view = t.view.zoom(&t.axis, 1.0 / f64::from(ev.scale), k);
		}
	} else {
		let (mut dx, mut dy) = (ev.delta.x, ev.delta.y);
		if ev.mods.shift && dx == 0.0 {
			(dx, dy) = (dy, 0.0);
		}
		if dx == 0.0 && dy == 0.0 {
			return;
		}
		if dx != 0.0 {
			t.view = t.view.pan(&t.axis, f64::from(dx) * per_px);
		}
		if dy != 0.0 {
			t.view = t.view.zoom(&t.axis, WHEEL_ZOOM.powf(f64::from(dy)), k);
		}
	}
	ev.prevent();
	ev.stop();
	draw(ui, t);
}

/// The Tape's keys (see the module docs).
fn keydown(st: &mut State, ui: &mut UiDocument, id: &str, ev: &mut Event) {
	let Some(k) = ev.key_press() else { return };
	if k.mods.primary || k.mods.secondary || k.mods.alt {
		return;
	}
	// Shift picks a character (`+`), nothing more.
	if k.mods.shift && !matches!(k.key, Key::Char(_)) {
		return;
	}
	// A focused button takes ↵ itself.
	if k.key == Key::Enter && ui.closest(ev.target, "button").is_some() {
		return;
	}
	let what = match k.key {
		Key::Escape => Some(Press::Close),
		Key::Enter => Some(Press::Thread),
		Key::Char('w' | 'W' | '=' | '+') => Some(Press::ZoomIn),
		Key::Char('s' | 'S' | '-') => Some(Press::ZoomOut),
		Key::Char('0') => Some(Press::Fit),
		Key::Char('f' | 'F') => Some(Press::Focus),
		Key::Left
		| Key::Right
		| Key::Up
		| Key::Down
		| Key::Home
		| Key::End
		| Key::Char('a' | 'A' | 'd' | 'D' | ',' | '.') => None,
		_ => return,
	};
	ev.prevent();
	ev.stop();
	if let Some(what) = what {
		press(st, ui, id, what, ev);
		return;
	}
	let Some(t) = tape_mut(st, id) else { return };
	match k.key {
		Key::Left | Key::Right => {
			let dir = if k.key == Key::Left { -1 } else { 1 };
			t.cursor = t.axis.step(t.cursor, dir, t.view.step_ms(&t.axis));
			t.view = t.view.reveal(&t.axis, t.at());
		},
		Key::Home => t.place(t.axis.start),
		Key::End => {
			t.cursor = None;
			t.view = t.view.follow(&t.axis);
		},
		Key::Char('a' | 'A') => t.view = t.view.pan(&t.axis, -KEY_PAN),
		Key::Char('d' | 'D') => t.view = t.view.pan(&t.axis, KEY_PAN),
		Key::Char(c @ (',' | '.')) => {
			let dir = if c == ',' { -1 } else { 1 };
			let to = t
				.lane()
				.and_then(|l| hop(t.moment_index(), dir, l.spans.len()).map(|i| l.spans[i].t0));
			if let Some(t0) = to {
				t.place(t0);
			}
		},
		_ => {
			let dir = if k.key == Key::Up { -1 } else { 1 };
			if let Some(i) = lane_step(t.sel_index(), dir, t.lanes.len()) {
				t.select(i);
				if let Some(row) = t.rows.get(i) {
					ui.scroll_into_view(row.el, ScrollBlock::Nearest);
				}
			}
		},
	}
	draw(ui, t);
}

/// Does what control `what` of the Tape `id` does.
fn press(st: &mut State, ui: &mut UiDocument, id: &str, what: Press, ev: &Event) {
	let Some(t) = tape_mut(st, id) else { return };
	let lane = t.lane().cloned();
	let act =
		|name: &str, value: String| json!({"ev": "action", "id": id, "act": name, "value": value});
	let close = act("fleet.tape", "off".to_owned());
	let mut out = Vec::new();
	match what {
		Press::Close => out.push(close),
		Press::Follow => {
			t.cursor = None;
			t.view = t.view.follow(&t.axis);
			draw(ui, t);
		},
		Press::ZoomIn | Press::ZoomOut => {
			t.zoom_keyed(if what == Press::ZoomIn {
				1.0 / KEY_ZOOM
			} else {
				KEY_ZOOM
			});
			draw(ui, t);
		},
		Press::Fit => {
			t.view = View::All;
			draw(ui, t);
		},
		Press::Focus => {
			if let Some((t0, t1)) = t.moment().map(|s| (s.t0, s.end(t.axis.now))) {
				t.view = View::focus(&t.axis, t0, t1);
				draw(ui, t);
			}
		},
		Press::Thread => {
			if let Some(l) = lane {
				out.extend([act("tray.thread", l.r#ref), close]);
			}
		},
		Press::Door => {
			let Some(l) = lane else { return };
			match door(&l, t.moment()) {
				Door::Open(target) => {
					st.out.push(Output::Open { target, mods: ev.mods });
					st.dirty = true;
				},
				Door::Thread(r) => out.extend([act("tray.thread", r), close]),
			}
		},
		Press::Retry => {
			if let Some(l) = lane {
				out.push(act("tray.retry", l.r#ref));
			}
		},
	}
	if !out.is_empty() {
		for ev in out {
			st.event(ev);
		}
		st.dirty = true;
	}
}

/// Sets `el`'s text when it changed.
fn set(ui: &mut UiDocument, el: NodeId, text: &str) {
	if ui.text_content(el) != text {
		ui.set_text(el, text);
	}
}

/// `x` (a fraction) as a percent length.
#[expect(clippy::cast_possible_truncation, reason = "a percent of a box")]
fn pct(x: f64) -> Length {
	Length::Percent((x * 100.0) as f32)
}

/// Draws the Tape's state: the head, overview, ruler, lanes, steps and
/// inspector.
fn draw(ui: &mut UiDocument, t: &mut Tape) {
	let (Some(root), Some(d)) = (t.root, t.dom.as_ref()) else {
		return;
	};
	let (cur, ph) = (d.cur, d.ph);
	let (start, len) = (t.axis.start, t.axis.len());
	let follow = t.cursor.is_none();
	let at = t.at();
	let sel = t.sel_index();
	if let Some(i) = sel {
		t.select(i);
	}
	let ulen = t.axis.ulen();
	if t.uref <= 0.0 || ulen > t.uref * REF_SPREAD || ulen * REF_SPREAD < t.uref {
		t.uref = ulen.max(1.0);
	}
	t.win = t.view.window(&t.axis);
	ui.toggle_class(root, "follow", follow);
	ui.toggle_class(root, "empty", t.lanes.is_empty());
	ui.toggle_class(root, "zoomed", t.view.zoomed());
	// Following, the cursor hides at the live edge, which moves every tick.
	if !follow {
		let x = t.axis.u(at) / t.uref;
		ui.style(cur).set(Property::Left, pct(x));
		ui.style(ph).set(Property::Left, pct(x));
		set(ui, ph, &clock(at - start, len));
	}
	// The strips' place in their boxes (percent): the window over the
	// reference length; an axis without length shows a ms.
	let (a, b) = t.win;
	let span = (b - a).max(1.0);
	#[expect(clippy::cast_possible_truncation, reason = "percents of a box")]
	let place_at = ((-a / span * 100.0) as f32, (t.uref / span * 100.0) as f32);
	draw_rows(ui, t, sel, at, place_at);
	draw_axis(ui, t, place_at);
	draw_over(ui, t);
	let Some(d) = t.dom.as_ref() else { return };
	// The head.
	set(ui, d.n, &tr!("tape.lanes", count = t.lanes.len()));
	set(ui, d.elapsed, &tr!("tape.elapsed", time = duration(len)));
	let failed = t
		.lanes
		.iter()
		.filter(|l| l.status == Status::Failed)
		.count();
	set(
		ui,
		d.failed,
		&if failed > 0 {
			tr!("tape.failed_count", count = failed)
		} else {
			String::new()
		},
	);
	ui.toggle_class(d.failed, "sf-hidden", failed == 0);
	ui.set_attr(d.live, "aria-hidden", if t.cursor.is_none() { "false" } else { "true" });
	ui.set_attr(d.follow, "aria-pressed", if t.cursor.is_none() { "true" } else { "false" });
	let zoomed = t.view.zoomed();
	let (a, b) = t.win;
	let shown = if zoomed {
		duration(t.axis.t_of(b) - t.axis.t_of(a))
	} else {
		tr!("tape.all").into_owned()
	};
	set(ui, d.zval, &shown);
	ui.toggle_class(d.zout, "off", !zoomed);
	ui.toggle_class(d.fit, "sf-hidden", !zoomed);
	// The foot.
	set(ui, d.time, &tr!("tape.cursor", time = clock(at - start, len)));
	set(
		ui,
		d.mode,
		&if t.cursor.is_none() {
			tr!("tape.following")
		} else {
			tr!("tape.scrubbed")
		},
	);
	ui.set_attr(d.ticks, "aria-valuetext", clock(at - start, len));
	draw_log(ui, t);
	draw_insp(ui, t);
}

/// Draws the ruler for the window at its laid-out width ([`Axis::ruler`]):
/// its labels, minor marks and gridlines, each fold's band over the lanes
/// and the live edge, all in strips placed like the lanes'.
fn draw_axis(ui: &mut UiDocument, t: &mut Tape, place_at: (f32, f32)) {
	let Some(d) = t.dom.as_ref() else { return };
	let (rstrip, cstrip, edge, ph) = (d.rstrip, d.cstrip, d.edge, d.ph);
	let w = if t.width > 0.0 { t.width } else { AXIS_W };
	let ruler = t.axis.ruler(w, t.win, t.cursor.map(|c| t.axis.u(c)));
	let (uref, ulen) = (t.uref, t.axis.ulen());
	// Places this close are one: what moved less than this stays put.
	let tol = uref * 1e-7;
	let near = move |a: f64, b: f64| (a - b).abs() <= tol;
	let m = &mut t.marks;
	// Spans placed anew against a new reference length: so are the marks.
	if m.uref != uref {
		m.ruler = Ruler::default();
		m.labels.iter_mut().for_each(|(_, t)| t.u = f64::NAN);
		m.minor
			.iter_mut()
			.chain(&mut m.grid)
			.for_each(|(_, u)| *u = f64::NAN);
		m.folds
			.iter_mut()
			.for_each(|(_, f)| *f = (f64::NAN, f64::NAN));
		m.uref = uref;
	}
	if m.place != place_at {
		for strip in [rstrip, cstrip] {
			ui.style(strip)
				.set(Property::Left, Length::Percent(place_at.0))
				.set(Property::Width, Length::Percent(place_at.1));
		}
		m.place = place_at;
	}
	if ruler != m.ruler {
		reuse(
			ui,
			&mut m.labels,
			&ruler.ticks,
			|a, b| near(a.u, b.u) && a.text == b.text && a.kind == b.kind,
			|ui| {
				let s = ui.create(Tag::Span);
				ui.add_class(s, "sf-tape-tick");
				ui.insert_before(rstrip, s, Some(ph));
				s
			},
			|ui, s, tick| {
				for (class, kind) in
					[("start", TickKind::Start), ("fold", TickKind::Fold), ("now", TickKind::Now)]
				{
					ui.toggle_class(s, class, tick.kind == kind);
				}
				set(ui, s, &tick.text);
				ui.style(s).set(Property::Left, pct(tick.u / uref));
			},
		);
		let line = |class: &'static str, parent: NodeId, before: NodeId| {
			move |ui: &mut UiDocument| {
				let el = ui.create(Tag::I);
				ui.add_class(el, class);
				ui.insert_before(parent, el, Some(before));
				el
			}
		};
		let at = |ui: &mut UiDocument, el: NodeId, u: &f64| {
			ui.style(el).set(Property::Left, pct(*u / uref));
		};
		let same = |a: &f64, b: &f64| near(*a, *b);
		reuse(ui, &mut m.minor, &ruler.minor, same, line("sf-tape-mt", rstrip, ph), at);
		reuse(ui, &mut m.grid, &ruler.grid, same, line("sf-tape-gl", cstrip, edge), at);
		m.ruler = ruler;
	}
	let folds: Vec<(f64, f64)> = t
		.axis
		.pieces
		.iter()
		.filter(|p| p.fold)
		.map(|p| (p.u0, p.u1))
		.collect();
	reuse(
		ui,
		&mut m.folds,
		&folds,
		|a, b| near(a.0, b.0) && near(a.1, b.1),
		|ui| {
			let band = ui.create(Tag::I);
			ui.add_class(band, "sf-tape-fold");
			ui.insert_before(cstrip, band, Some(edge));
			band
		},
		|ui, band, &(u0, u1)| {
			ui.style(band)
				.set(Property::Left, pct(u0 / uref))
				.set(Property::Width, pct((u1 - u0) / uref));
		},
	);
	ui.style(edge).set(Property::Left, pct(ulen / uref));
}

/// Shows each of `want` on an element of `els` (each kept with what it
/// shows): one already showing the same (`same`) is left alone, the rest
/// are reused or made (`make`) and set (`put`), and those left over go.
/// Marks keep their places as the window moves, so most stay alone.
fn reuse<T: Clone>(
	ui: &mut UiDocument,
	els: &mut Vec<(NodeId, T)>,
	want: &[T],
	same: impl Fn(&T, &T) -> bool,
	mut make: impl FnMut(&mut UiDocument) -> NodeId,
	mut put: impl FnMut(&mut UiDocument, NodeId, &T),
) {
	let mut old: Vec<Option<(NodeId, T)>> = std::mem::take(els).into_iter().map(Some).collect();
	let mut out: Vec<Option<(NodeId, T)>> = want
		.iter()
		.map(|w| {
			old.iter_mut()
				.find(|o| o.as_ref().is_some_and(|(_, v)| same(v, w)))
				.and_then(Option::take)
		})
		.collect();
	let mut spare = old.into_iter().flatten();
	for (slot, w) in out.iter_mut().zip(want) {
		if slot.is_none() {
			let el = spare.next().map_or_else(|| make(ui), |(el, _)| el);
			put(ui, el, w);
			*slot = Some((el, w.clone()));
		}
	}
	for (el, _) in spare {
		ui.remove(el);
	}
	els.extend(out.into_iter().flatten());
}

/// Hands the overview what it paints ([`Overview`]).
fn draw_over(ui: &mut UiDocument, t: &Tape) {
	let Some(over) = t.dom.as_ref().map(|d| d.over) else {
		return;
	};
	let (axis, now) = (&t.axis, t.axis.now);
	ui.update_painted::<Overview, _>(over, |o| {
		o.marks.clear();
		o.marks.extend(t.lanes.iter().flat_map(|l| {
			l.spans.iter().map(move |s| Mark {
				u0:  axis.u(s.t0),
				u1:  axis.u(s.end(now)),
				cat: s.cat(l.job),
				err: s.state == SpanState::Err,
			})
		}));
		o.folds.clear();
		o.folds
			.extend(axis.pieces.iter().filter(|p| p.fold).map(|p| (p.u0, p.u1)));
		o.len = axis.ulen();
		o.window = t.view.zoomed().then_some(t.win);
		o.cursor = t.cursor.map(|c| axis.u(c));
	});
}

/// Draws the lanes, reusing each ref's row.
fn draw_rows(ui: &mut UiDocument, t: &mut Tape, sel: Option<usize>, at: f64, place_at: (f32, f32)) {
	let Some(d) = t.dom.as_ref() else { return };
	let (grid, curbox, none) = (d.grid, d.curbox, d.none);
	let (start, now, len) = (t.axis.start, t.axis.now, t.axis.len());
	let (a, b) = t.win;
	let span_u = (b - a).max(1.0);
	let uref = t.uref;
	let width = if t.width > 0.0 { t.width } else { AXIS_W };
	// Px per percent of the strip; none before the axis is laid out, which
	// places every span anew.
	#[expect(clippy::cast_possible_truncation, reason = "px")]
	let ppp = (f64::from(t.width) * uref / span_u / 100.0) as f32;
	ui.toggle_class(none, "sf-hidden", !t.lanes.is_empty());
	let mut old = std::mem::take(&mut t.rows);
	let mut rows = Vec::with_capacity(t.lanes.len());
	for (i, lane) in t.lanes.iter().enumerate() {
		let mut row = match old.iter().position(|r| r.r#ref == lane.r#ref) {
			Some(k) => old.swap_remove(k),
			None => new_row(ui, &lane.r#ref),
		};
		let on = sel == Some(i);
		if row
			.shown
			.as_ref()
			.is_none_or(|(l, s)| l != lane || *s != on)
		{
			ui.set_attr(row.el, "data-status", lane.status.name());
			ui.set_attr(row.el, "data-kind", if lane.job { "job" } else { "agent" });
			ui.set_attr(row.el, "aria-selected", if on { "true" } else { "false" });
			ui.set_attr(
				row.el,
				"aria-label",
				tr!("tape.lane_label", name = lane.name.as_str(), status = lane.status.word()),
			);
			fleet::shape(ui, row.glyph, lane.status);
			set(ui, row.name, &lane.name);
			ui.set_attr(row.name, "title", lane.name.clone());
			row.shown = Some((lane.clone(), on));
		}
		// A lane without facts of its own shows how long it ran, which grows.
		let facts = lane
			.meta
			.clone()
			.or_else(|| lane.extent(now).map(|(a, b)| duration(b - a)))
			.unwrap_or_default();
		if facts != row.facts {
			set(ui, row.meta, &facts);
			row.facts = facts;
		}
		if row.place != place_at {
			ui.style(row.strip)
				.set(Property::Left, Length::Percent(place_at.0))
				.set(Property::Width, Length::Percent(place_at.1));
			row.place = place_at;
		}
		let mom = on.then(|| moment(&lane.spans, at, now)).flatten();
		for (k, span) in lane.spans.iter().enumerate() {
			if row.spans.len() <= k {
				let el = add(ui, row.strip, Tag::Div, "sf-tape-span");
				let glyph = fleet::glyph(ui, el, Status::Running);
				ui.add_class(glyph, "sf-tape-glyph");
				let label = add(ui, el, Tag::Span, "sf-tape-sl");
				row.spans.push(SpanEl {
					el,
					glyph,
					label,
					shown: None,
					fits: Fits::All,
					ticks: Vec::new(),
				});
			}
			let s = &mut row.spans[k];
			let (ua, ub) = (t.axis.u(span.t0), t.axis.u(span.end(now)));
			#[expect(clippy::cast_possible_truncation, reason = "a percent of the strip")]
			let (mut l, mut w) = ((ua / uref * 100.0) as f32, ((ub - ua) / uref * 100.0) as f32);
			let here = mom == Some(k);
			let fresh = s.shown.as_ref().is_none_or(|(sp, ..)| sp != span);
			// As the live edge advances an open span grows: one keeps its
			// place until it moved visibly, else every tick of a long
			// session restyles them all.
			let keep = !fresh
				&& s.shown.as_ref().is_some_and(|(_, sl, sw, _)| {
					ppp > 0.0 && (l - sl).abs() * ppp <= DRIFT_PX && (w - sw).abs() * ppp <= DRIFT_PX
				});
			if let Some((_, sl, sw, sh)) = &s.shown
				&& keep
			{
				(l, w) = (*sl, *sw);
				if *sh != here {
					ui.toggle_class(s.el, "at", here);
				}
			} else {
				if fresh {
					let cat = span.cat(lane.job);
					ui.set_attr(s.el, "data-state", span.state.name());
					ui.set_attr(s.el, "data-cat", cat.name());
					ui.toggle_class(s.el, "open", span.t1.is_none());
					fleet::shape(ui, s.glyph, span.state.status());
					set(ui, s.label, &span.label);
					let end = span
						.t1
						.map_or_else(|| tr!("tape.now_word").into_owned(), |e| clock(e - start, len));
					let took = span.t1.map(|e| format!(" · {}", duration(e - span.t0)));
					let mut title = format!(
						"{} · {} – {end}{} · {}",
						span.label,
						clock(span.t0 - start, len),
						took.unwrap_or_default(),
						cat.word(),
					);
					title.extend(
						span
							.breakdown()
							.iter()
							.map(|c| format!("\n{} · {}", c.label, cmd_took(c))),
					);
					ui.set_attr(s.el, "title", title);
				}
				ui.toggle_class(s.el, "at", here);
				ui.style(s.el)
					.set(Property::Left, Length::Percent(l))
					.set(Property::Width, Length::Percent(w));
				draw_ticks(ui, s, span, &t.axis, (ua, ub));
			}
			// Only a changed span is copied again.
			if !fresh && let Some(shown) = &mut s.shown {
				(shown.1, shown.2, shown.3) = (l, w, here);
			} else {
				s.shown = Some((span.clone(), l, w, here));
			}
			// What it holds at its drawn width, which zooming changes.
			#[expect(clippy::cast_possible_truncation, reason = "px")]
			let fits = Fits::of(((ub - ua) / span_u) as f32 * width);
			if fits != s.fits {
				ui.toggle_class(s.el, "narrow", fits == Fits::Glyph);
				ui.toggle_class(s.el, "tiny", fits == Fits::Bare);
				s.fits = fits;
			}
		}
		for s in row.spans.drain(lane.spans.len()..) {
			ui.remove(s.el);
		}
		rows.push(row);
	}
	for r in old {
		ui.remove(r.el);
	}
	// Rows already in place stay put: a moved row restarts its motion and
	// restyles anew.
	let els: Vec<NodeId> = std::iter::once(curbox)
		.chain(rows.iter().map(|r| r.el))
		.collect();
	place(ui, grid, &els);
	t.rows = rows;
}

/// Draws a tick along span `s` (at `ua..ub` on the virtual axis) per
/// command of `span`'s breakdown, from where the command began to where it
/// ended, as a share of the span.
fn draw_ticks(ui: &mut UiDocument, s: &mut SpanEl, span: &Span, axis: &Axis, (ua, ub): (f64, f64)) {
	let cmds = span.breakdown();
	while s.ticks.len() < cmds.len() {
		let tick = add(ui, s.el, Tag::I, "sf-tape-cmdtick");
		ui.toggle_class(tick, "alt", s.ticks.len() % 2 == 1);
		s.ticks.push(tick);
	}
	for tick in s.ticks.drain(cmds.len()..) {
		ui.remove(tick);
	}
	let su = (ub - ua).max(f64::EPSILON);
	for (c, &tick) in cmds.iter().zip(&s.ticks) {
		let (ca, cb) = (axis.u(c.t0), axis.u(c.end(axis.now)));
		#[expect(clippy::cast_possible_truncation, reason = "a percent of the span")]
		let (l, w) = (((ca - ua) / su * 100.0) as f32, ((cb - ca) / su * 100.0) as f32);
		ui.set_attr(tick, "data-state", c.state.name());
		ui.style(tick)
			.set(Property::Left, Length::Percent(l))
			.set(Property::Width, Length::Percent(w));
	}
}

/// How long command `c` took, or that it runs.
fn cmd_took(c: &Cmd) -> String {
	c.t1
		.map_or_else(|| Status::Running.word().into_owned(), |e| duration(e - c.t0))
}

/// A lane's row for `r`, empty.
fn new_row(ui: &mut UiDocument, r: &str) -> Row {
	let el = ui.create(Tag::Div);
	ui.add_class(el, "sf-tape-lane");
	ui.set_attr(el, "role", "option");
	ui.set_attr(el, "data-ref", r.to_owned());
	let lbl = add(ui, el, Tag::Div, "sf-tape-label");
	let head = add(ui, lbl, Tag::Div, "sf-tape-name");
	let glyph = fleet::glyph(ui, head, Status::Running);
	ui.add_class(glyph, "sf-tape-glyph");
	let name = add(ui, head, Tag::Span, "sf-tape-nm");
	let meta = add(ui, lbl, Tag::Div, "sf-tape-meta");
	let track = add(ui, el, Tag::Div, "sf-tape-track");
	let strip = add(ui, track, Tag::Div, "sf-tape-strip");
	Row {
		r#ref: r.to_owned(),
		el,
		glyph,
		name,
		meta,
		strip,
		place: (f32::NAN, f32::NAN),
		spans: Vec::new(),
		shown: None,
		facts: String::new(),
	}
}

/// Draws the selected lane's steps, the moment's marked and kept in sight.
fn draw_log(ui: &mut UiDocument, t: &mut Tape) {
	let Some(d) = t.dom.as_ref() else { return };
	let (calls, log_h, log_n) = (d.calls, d.log_h, d.log_n);
	let (start, now, len, at) = (t.axis.start, t.axis.now, t.axis.len(), t.at());
	let mom = t.moment_index();
	let Some(lane) = t.sel_index().map(|i| &t.lanes[i]) else {
		for c in t.log.calls.drain(..) {
			remove_call(ui, c);
		}
		set(ui, log_h, "");
		set(ui, log_n, "");
		t.log = Log::default();
		return;
	};
	set(ui, log_h, &tr!("tape.steps_of", name = lane.name.as_str()));
	set(ui, log_n, &tr!("tape.steps", count = lane.spans.len()));
	let log = &mut t.log;
	let new_lane = log.lane.as_deref() != Some(lane.r#ref.as_str());
	for (k, span) in lane.spans.iter().enumerate() {
		if log.calls.len() <= k {
			let el = add(ui, calls, Tag::Div, "sf-tape-call");
			ui.set_attr(el, "role", "listitem");
			let time = label(ui, el, "sf-tape-call-t", "");
			swatch(ui, el);
			let label_el = label(ui, el, "sf-tape-call-l", "");
			let glyph = fleet::glyph(ui, el, Status::Running);
			let dur = label(ui, el, "sf-tape-call-d", "");
			log.calls
				.push(Call { el, time, glyph, label: label_el, dur, shown: None, cmds: None });
		}
		let c = &mut log.calls[k];
		let time = clock(span.t0 - start, len);
		let took = span
			.t1
			.map_or_else(|| Status::Running.word().into_owned(), |e| duration(e - span.t0));
		let changed = c
			.shown
			.as_ref()
			.is_none_or(|(s, tm, tk)| s != span || *tm != time || *tk != took);
		if changed {
			ui.set_attr(c.el, "data-state", span.state.name());
			ui.set_attr(c.el, "data-cat", span.cat(lane.job).name());
			fleet::shape(ui, c.glyph, span.state.status());
			set(ui, c.time, &time);
			set(ui, c.label, &span.label);
			ui.set_attr(c.label, "title", span.label.clone());
			set(ui, c.dur, &took);
			c.shown = Some((span.clone(), time, took));
		}
		// An open step's commands are placed along a span that grows.
		if changed || span.t1.is_none() {
			draw_cmds(ui, calls, c, span, now);
		}
	}
	for c in log.calls.drain(lane.spans.len()..) {
		remove_call(ui, c);
	}
	if new_lane || log.at != mom {
		if let Some(c) = log.at.and_then(|i| log.calls.get(i)) {
			ui.remove_class(c.el, "at");
			ui.remove_attr(c.el, "aria-current");
		}
		if let Some(c) = mom.and_then(|i| log.calls.get(i)) {
			ui.add_class(c.el, "at");
			ui.set_attr(c.el, "aria-current", "true");
			ui.scroll_into_view_within(c.el, calls, ScrollBlock::Nearest);
		}
		log.at = mom;
		log.lane = Some(lane.r#ref.clone());
	}
	// The moment's command at the cursor, once it breaks down.
	let cmd = mom.and_then(|k| running(lane.spans[k].breakdown(), at, now).map(|j| (k, j)));
	let row =
		|log: &Log, (k, j): (usize, usize)| Some(log.calls.get(k)?.cmds.as_ref()?.rows.get(j)?.el);
	if new_lane || log.cmd != cmd {
		if let Some(el) = log.cmd.and_then(|was| row(log, was)) {
			ui.remove_class(el, "at");
			ui.remove_attr(el, "aria-current");
		}
		if let Some(el) = cmd.and_then(|now_at| row(log, now_at)) {
			ui.add_class(el, "at");
			ui.set_attr(el, "aria-current", "true");
			ui.scroll_into_view_within(el, calls, ScrollBlock::Nearest);
		}
		log.cmd = cmd;
	}
}

/// Removes step `c` from the list, with its commands.
fn remove_call(ui: &mut UiDocument, c: Call) {
	ui.remove(c.el);
	if let Some(x) = c.cmds {
		ui.remove(x.el);
	}
}

/// Draws `span`'s breakdown in a list after its step `c` (in `calls`), or
/// removes it once the span has none: each command's state, source, runs,
/// a bar where in the span it ran, and how long it took.
fn draw_cmds(ui: &mut UiDocument, calls: NodeId, c: &mut Call, span: &Span, now: f64) {
	let cmds = span.breakdown();
	if cmds.is_empty() {
		if let Some(x) = c.cmds.take() {
			ui.remove(x.el);
		}
		return;
	}
	let x = c.cmds.get_or_insert_with(|| {
		let el = ui.create(Tag::Div);
		ui.add_class(el, "sf-tape-cmds");
		ui.set_attr(el, "role", "list");
		let kids = ui.children(calls);
		let next = kids
			.iter()
			.position(|&e| e == c.el)
			.and_then(|i| kids.get(i + 1).copied());
		ui.insert_before(calls, el, next);
		Cmds { el, rows: Vec::new() }
	});
	let (t0, len) = (span.t0, (span.end(now) - span.t0).max(1.0));
	for (j, cmd) in cmds.iter().enumerate() {
		if x.rows.len() <= j {
			let el = add(ui, x.el, Tag::Div, "sf-tape-cmd");
			ui.set_attr(el, "role", "listitem");
			let glyph = fleet::glyph(ui, el, Status::Running);
			let label_el = label(ui, el, "sf-tape-cmd-l", "");
			let runs = label(ui, el, "sf-tape-cmd-r", "");
			let track = add(ui, el, Tag::Span, "sf-tape-cmd-w");
			ui.set_attr(track, "aria-hidden", "true");
			let bar = add(ui, track, Tag::I, "sf-tape-cmd-b");
			let dur = label(ui, el, "sf-tape-cmd-d", "");
			x.rows
				.push(CmdRow { el, glyph, label: label_el, runs, bar, dur });
		}
		let r = &x.rows[j];
		ui.set_attr(r.el, "data-state", cmd.state.name());
		fleet::shape(ui, r.glyph, cmd.state.status());
		set(ui, r.label, &cmd.label);
		ui.set_attr(r.label, "title", cmd.label.clone());
		ui.toggle_class(r.runs, "sf-hidden", cmd.runs < 2);
		set(ui, r.runs, &format!("×{}", cmd.runs));
		set(ui, r.dur, &cmd_took(cmd));
		#[expect(clippy::cast_possible_truncation, reason = "a percent of the span")]
		let (l, w) = (
			((cmd.t0 - t0) / len * 100.0).clamp(0.0, 100.0) as f32,
			((cmd.end(now) - cmd.t0) / len * 100.0) as f32,
		);
		ui.style(r.bar)
			.set(Property::Left, Length::Percent(l))
			.set(Property::Width, Length::Percent(w.min(100.0 - l)));
	}
	for r in x.rows.drain(cmds.len()..) {
		ui.remove(r.el);
	}
}

/// Draws the moment inspector for the selected lane at the cursor.
fn draw_insp(ui: &mut UiDocument, t: &mut Tape) {
	let lane = t.lane().cloned();
	let span = t.moment().cloned();
	let (start, now, len, at) = (t.axis.start, t.axis.now, t.axis.len(), t.at());
	let names: Vec<(String, String)> = t
		.lanes
		.iter()
		.map(|l| (l.r#ref.clone(), l.name.clone()))
		.collect();
	let Some(d) = t.dom.as_mut() else { return };
	let i = &mut d.insp;
	let Some(lane) = lane else {
		for el in [i.badge, i.cat, i.title, i.meta, i.door, i.retry, i.open] {
			ui.toggle_class(el, "sf-hidden", true);
		}
		return;
	};
	for el in [i.title, i.meta, i.open] {
		ui.toggle_class(el, "sf-hidden", false);
	}
	// The lane's own way in, named for what it opens.
	if let Some(&lbl) = ui.children(i.open).first() {
		set(
			ui,
			lbl,
			&if lane.job {
				tr!("tape.open_job")
			} else {
				tr!("tape.open_agent")
			},
		);
	}
	draw_mix(ui, i, &lane, now);
	if let Some(s) = &span {
		let st = s.state.status();
		let cat = s.cat(lane.job);
		ui.toggle_class(i.badge, "sf-hidden", false);
		ui.toggle_class(i.cat, "sf-hidden", false);
		ui.set_attr(i.badge, "data-status", st.name());
		if let [g, w] = ui.children(i.badge).to_vec()[..] {
			fleet::shape(ui, g, st);
			set(ui, w, &st.word());
		}
		ui.set_attr(i.cat, "data-cat", cat.name());
		if let Some(&w) = ui.children(i.cat).last() {
			let word = match &s.tool {
				Some(tool) => format!("{} · {tool}", cat.word()),
				None => cat.word().into_owned(),
			};
			set(ui, w, &word);
		}
		set(
			ui,
			i.title,
			if s.label.is_empty() {
				&lane.name
			} else {
				&s.label
			},
		);
		let end = s
			.t1
			.map_or_else(|| tr!("tape.now_word").into_owned(), |e| clock(e - start, len));
		set(
			ui,
			i.meta,
			&format!(
				"{} · {} → {end} · {}",
				lane.name,
				clock(s.t0 - start, len),
				duration(s.end(now) - s.t0)
			),
		);
	} else {
		ui.toggle_class(i.badge, "sf-hidden", true);
		ui.toggle_class(i.cat, "sf-hidden", true);
		set(ui, i.title, &tr!("tape.nothing", time = clock(at - start, len)));
		set(ui, i.meta, &lane.name);
	}
	// The door, unless it would open what the lane's own button does.
	let target = span
		.as_ref()
		.and_then(|s| s.target.as_ref())
		.filter(|tg| door_of(lane.r#ref.as_str(), tg));
	ui.toggle_class(i.door, "sf-hidden", target.is_none());
	let Some(tg) = target else {
		draw_retry(ui, i, &lane);
		return;
	};
	let (icon, value, sub, kind) = match tg.kind {
		TargetKind::File => (
			Icon::File,
			tg.value.clone(),
			tg.line.map_or_else(
				|| tr!("tape.door_file"),
				|line| Cow::Owned(tr!("tape.door_file_line", line = line)),
			),
			"file",
		),
		TargetKind::Url => (Icon::Link, tg.value.clone(), tr!("tape.door_url"), "url"),
		TargetKind::Agent | TargetKind::Job => {
			let job = tg.kind == TargetKind::Job;
			let name = names
				.iter()
				.find(|(r, _)| *r == tg.value)
				.map_or_else(|| tg.value.clone(), |(_, n)| n.clone());
			let (icon, sub) = thread_door(job);
			(icon, name, sub, if job { "job" } else { "agent" })
		},
	};
	if i.icon != Some(icon) {
		for c in ui.children(i.d_icon).to_vec() {
			ui.remove(c);
		}
		chips::append_icon(ui, i.d_icon, icon);
		i.icon = Some(icon);
	}
	ui.set_attr(i.door, "data-kind", kind);
	ui.set_attr(i.door, "title", value.clone());
	ui.toggle_class(i.d_val, "path", kind == "file");
	set(ui, i.d_val, &value);
	set(ui, i.d_sub, &sub);
	draw_retry(ui, i, &lane);
}

/// Draws where `lane`'s time went: its name, steps and failures, the mix
/// bar and its key ([`Mix`]).
fn draw_mix(ui: &mut UiDocument, i: &mut Insp, lane: &Lane, now: f64) {
	let mix = Mix::of(lane, now);
	if i
		.mix
		.as_ref()
		.is_some_and(|(r, m)| *r == lane.r#ref && *m == mix)
	{
		return;
	}
	set(ui, i.lane, &lane.name);
	let mut stats = tr!("tape.steps", count = mix.steps);
	if mix.failed > 0 {
		stats.push_str(" · ");
		stats.push_str(&tr!("tape.failed_count", count = mix.failed));
	}
	set(ui, i.stats, &stats);
	let words = Cat::ALL.map(Cat::word);
	for (k, share) in mix.share.into_iter().enumerate() {
		let shown = share >= 0.005;
		ui.toggle_class(i.segs[k], "sf-hidden", !shown);
		ui.toggle_class(i.keys[k], "sf-hidden", !shown);
		if !shown {
			continue;
		}
		ui.style(i.segs[k]).set(Property::Width, pct(share));
		let word = words
			.get(k)
			.cloned()
			.unwrap_or_else(|| tr!("tape.cat_think"));
		#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a percent")]
		let p = (share * 100.0).round() as u64;
		if let Some(&w) = ui.children(i.keys[k]).last() {
			set(ui, w, &tr!("tape.share", kind = word.as_ref(), pct = p));
		}
	}
	i.mix = Some((lane.r#ref.clone(), mix));
}

/// Whether target `tg` of a span in lane `lane` is a door of its own: not
/// the lane itself, which the lane's own button opens.
fn door_of(lane: &str, tg: &Target) -> bool {
	!matches!(tg.kind, TargetKind::Agent | TargetKind::Job) || tg.value != lane
}

/// Shows Retry (Re-run for a job) while `lane` failed.
fn draw_retry(ui: &mut UiDocument, i: &Insp, lane: &Lane) {
	let failed = lane.status == Status::Failed;
	ui.toggle_class(i.retry, "sf-hidden", !failed);
	if failed {
		let what = if lane.job {
			tr!("tape.rerun", name = lane.name.as_str())
		} else {
			tr!("tape.retry", name = lane.name.as_str())
		};
		if let Some(&lbl) = ui.children(i.retry).first() {
			set(ui, lbl, &what);
		}
	}
}

/// A thread door's icon and words: a job's output or an agent's thread.
fn thread_door(job: bool) -> (Icon, Cow<'static, str>) {
	if job {
		(Icon::Run, tr!("tape.door_job"))
	} else {
		(Icon::User, tr!("tape.door_agent"))
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A closed span from `t0` to `t1` s.
	fn span(t0: f64, t1: Option<f64>) -> Span {
		Span {
			t0:     t0 * 1000.0,
			t1:     t1.map(|t| t * 1000.0),
			state:  SpanState::Run,
			label:  String::new(),
			tool:   None,
			target: None,
			cmds:   Vec::new(),
		}
	}

	/// A command from `t0` to `t1` s.
	fn cmd(t0: f64, t1: Option<f64>) -> Cmd {
		Cmd {
			t0:    t0 * 1000.0,
			t1:    t1.map(|t| t * 1000.0),
			state: SpanState::Ok,
			label: String::new(),
			runs:  1,
		}
	}

	#[test]
	fn the_cursor_marks_the_command_running_then_and_one_command_is_no_breakdown() {
		// A pipeline's two stages started together, then a command running on.
		let cmds = [cmd(10.0, Some(20.0)), cmd(10.0, Some(15.0)), cmd(20.0, None)];
		let now = 60_000.0;
		assert_eq!(running(&cmds, 5_000.0, now), None);
		// Started together: the first of them.
		assert_eq!(running(&cmds, 12_000.0, now), Some(0));
		// Where one ends and the next begins: the one beginning.
		assert_eq!(running(&cmds, 20_000.0, now), Some(2));
		// A running one runs to the live edge, and no further.
		assert_eq!(running(&cmds, now, now), Some(2));
		assert_eq!(running(&cmds[..2], 30_000.0, now), None);
		let one = Span { cmds: vec![cmd(10.0, Some(20.0))], ..span(10.0, Some(20.0)) };
		assert!(one.breakdown().is_empty());
		let two = Span { cmds: cmds[..2].to_vec(), ..span(10.0, Some(20.0)) };
		assert_eq!(two.breakdown().len(), 2);
	}

	#[test]
	fn lane_selection_moves_one_lane_and_keeps_to_the_lanes() {
		assert_eq!(lane_step(None, 1, 3), Some(0));
		assert_eq!(lane_step(Some(0), 1, 3), Some(1));
		assert_eq!(lane_step(Some(2), 1, 3), Some(2));
		assert_eq!(lane_step(Some(1), -1, 3), Some(0));
		assert_eq!(lane_step(Some(0), -1, 3), Some(0));
		assert_eq!(lane_step(Some(0), 1, 0), None);
	}

	#[test]
	fn hops_go_span_to_span_within_the_lane() {
		assert_eq!(hop(None, 1, 3), Some(0));
		assert_eq!(hop(None, -1, 3), None);
		assert_eq!(hop(Some(1), -1, 3), Some(0));
		assert_eq!(hop(Some(0), -1, 3), None);
		assert_eq!(hop(Some(1), 1, 3), Some(2));
		assert_eq!(hop(Some(2), 1, 3), None);
		assert_eq!(hop(None, 1, 0), None);
	}

	#[test]
	fn the_moment_is_the_span_under_the_cursor_else_the_last_before_it() {
		let spans = [span(10.0, Some(40.0)), span(30.0, Some(60.0)), span(90.0, None)];
		let now = 120_000.0;
		assert_eq!(moment(&spans, 5_000.0, now), None);
		assert_eq!(moment(&spans, 20_000.0, now), Some(0));
		// Overlapping: the later start wins.
		assert_eq!(moment(&spans, 35_000.0, now), Some(1));
		// A gap shows what ended last.
		assert_eq!(moment(&spans, 75_000.0, now), Some(1));
		// The open span runs to the live edge.
		assert_eq!(moment(&spans, now, now), Some(2));
	}

	#[test]
	fn a_spans_kind_follows_its_tool_and_a_jobs_life_runs() {
		assert_eq!(Cat::of(Some("read"), false), Cat::Explore);
		assert_eq!(Cat::of(Some("edit"), false), Cat::Edit);
		assert_eq!(Cat::of(Some("bash"), false), Cat::Run);
		assert_eq!(Cat::of(Some("task"), false), Cat::Agent);
		assert_eq!(Cat::of(Some("mcp_linear_issue"), false), Cat::Other);
		// No tool: an agent's result, or a job's life.
		assert_eq!(Cat::of(None, false), Cat::Other);
		assert_eq!(Cat::of(None, true), Cat::Run);
	}

	#[test]
	fn a_lanes_mix_counts_thinking_between_calls() {
		let call = |t0: f64, t1: f64, tool: &str| Span {
			tool: Some(tool.into()),
			state: SpanState::Ok,
			..span(t0, Some(t1))
		};
		// 0–10 s reading, 20–40 s editing (overlapping a 30–40 s run), the
		// gap 10–20 s thinking.
		let lane = Lane {
			spans: vec![call(0.0, 10.0, "read"), call(20.0, 40.0, "edit"), Span {
				state: SpanState::Err,
				..call(30.0, 40.0, "bash")
			}],
			..Lane::default()
		};
		let mix = Mix::of(&lane, 50_000.0);
		assert_eq!((mix.steps, mix.failed), (3, 1));
		let [explore, edit, run, _, _, think] = mix.share;
		assert!((explore - 0.2).abs() < 1e-9 && (edit - 0.4).abs() < 1e-9);
		assert!((run - 0.2).abs() < 1e-9 && (think - 0.2).abs() < 1e-9);
		// A job does no thinking: its life is all its time.
		let job = Lane { job: true, spans: vec![span(0.0, Some(30.0))], ..Lane::default() };
		assert_eq!(Mix::of(&job, 50_000.0).share[Cat::Run.index()], 1.0);
	}

	#[test]
	fn doors_open_files_and_links_and_unfold_threads() {
		let lane = Lane { r#ref: "UxCharts".into(), ..Lane::default() };
		let with = |kind, value: &str, line| Span {
			target: Some(Target { kind, value: value.into(), line }),
			..span(0.0, None)
		};
		assert_eq!(
			door(&lane, Some(&with(TargetKind::File, "crates/cpu.rs", Some(652)))),
			Door::Open("crates/cpu.rs#L652".into()),
		);
		assert_eq!(
			door(&lane, Some(&with(TargetKind::File, "a.css", None))),
			Door::Open("a.css".into())
		);
		assert_eq!(
			door(&lane, Some(&with(TargetKind::Url, "https://ci/2817", None))),
			Door::Open("https://ci/2817".into()),
		);
		assert_eq!(
			door(&lane, Some(&with(TargetKind::Job, "bg_4", None))),
			Door::Thread("bg_4".into())
		);
		// No target, or no moment: the lane's own thread.
		assert_eq!(door(&lane, Some(&span(0.0, None))), Door::Thread("UxCharts".into()));
		assert_eq!(door(&lane, None), Door::Thread("UxCharts".into()));
	}
}
