//! Profile blocks: a process's sampled call stacks as a flame graph among
//! the terminals.
//!
//! The platform's profiler samples them ([`crate::profiling`]:
//! `sample` on macOS, `perf` on Linux, a `DbgHelp` sampler on Windows).
//!
//! A task-manager block's row menu (Profile, or the palette's Profile
//! process) opens a block beside it that records the selected process for
//! up to [`SECONDS`]: a dial counts the time, Stop ends early and keeps what
//! was sampled. The block lives on the process's host. This machine's
//! processes record in this window ([`Profiles`]); another host's in that
//! host's session daemon (a profile session, [`ProfileSession`]), which
//! every window showing the block follows, so any of them may stop it and
//! the recording outlives link drops and tab reloads. The block says when
//! it ends ([`Take`]), so every window reads the file then: through the file
//! hub of the block's host ([`crate::files`], this machine's too), parsing
//! each piece as it arrives ([`profile::Parser`]).
//!
//! The graph ([`flame`]) is an icicle of the call tree, callers above their
//! callees, each box as wide as its share of the samples, siblings heaviest
//! first. Samples that caught a thread parked in a blocking wait are hidden
//! unless Show idle is on, so the graph is what ran. Top down or bottom up
//! (the innermost functions first, their callers under them); one thread or
//! all of them. The functions sheet lists every function by self time (or
//! total); picking one lights its every call in the graph. The search
//! lights matching functions and says what share of the samples they take.
//!
//! | keys (the graph focused) | action |
//! |---|---|
//! | ← → | the previous, next box on the row |
//! | ↑ ↓ | the caller, the heaviest callee |
//! | ⏎, double click | zoom into the selected box |
//! | Esc | the picked function, the search, one zoom level, the selection, in that order |
//! | 0 | the whole profile |
//! | i | top down ⇄ bottom up |
//! | / ⌘F | the search |
//! | ⌘C | copy the selected function's name |
//!
//! Scrolling moves through the rows and, zoomed in, sideways; ⌘ or a pinch
//! zooms around the pointer. The secondary button on a box opens its menu.

mod flame;
mod functions;
mod input;
mod phone;
pub mod world;

use std::{borrow::Cow, cell::RefCell, path::PathBuf, rc::Rc};

use stencil_hash::HashMap;
use stencil_i18n::tr;
use stencil_kit::{
	Breadcrumbs, BreadcrumbsAction, FieldAction, FieldHandle, Kbds, SearchField, Segmented,
	SegmentedAction, Switch, SwitchAction, Table, ToastLevel,
	table::{SortDirection, TableAction},
};
use stencil_ui::{
	Document, ItemSelection, NodeId, RetainedComponent, Sheet, Tag, TimerId,
	css::{Length, Property as P},
	sheet, ui,
};
use tern_icons::Icon;

pub use self::world::Script;
use self::{flame::Flame, functions::Sort, input::HoverCard};
use super::{ShellMode, Tern, services::Capability};
use crate::{
	daemon::{
		client::{Client, ProfileSession},
		profile::{Key, ProfileReply, Progress, Recorded},
	},
	files::wire,
	profiling::{self as profile, Function, Label, Profile, Shape, Tree},
	session::{
		Pane, Session,
		file::{FileRef, Open, Where},
		hosts,
		profiler::{ProfileBlock, Take},
	},
};

const PROFILER: Sheet = sheet!("../../../styles/profiler.css");
const PROFILER_PHONE: Sheet = sheet!("../../../styles/profiler-phone.css");

/// The default duration of a process recording (s).
pub const SECONDS: u32 = 20;
/// The largest profile file a block reads (bytes): a larger one fails before
/// any of it is parsed.
pub const MAX_PROFILE_BYTES: u64 = 256 << 20;
/// How often the recording dials tick, and a read waiting for its host's
/// hub looks again (ms).
const TICK_MS: f64 = 100.0;
/// The hover card's offset from the pointer (px).
const TIP_GAP: f32 = 14.0;
/// How long past its end a recording another window runs may still be
/// going (ms); later, that window went away with it.
const STALE_MS: u64 = 60_000;
/// The dial's ring circumference (its `r` is 40).
const RING: f32 = 251.327;

/// The window's recordings and file reads, shared by its profile blocks.
#[derive(Default)]
pub struct Profiles {
	/// The recordings this window runs (this machine's processes).
	#[cfg(native)]
	live:    live::Live,
	/// Hosts' recordings followed, by block.
	hosted:  HashMap<u64, Hosted>,
	/// Files being read through their host's hub, by block.
	reads:   HashMap<u64, Read>,
	/// One stage-owned tick for recording dials and reads awaiting a host.
	timer:   Option<TimerId>,
	/// The task-manager block each block was recorded from (the phone's
	/// Back goes there).
	origins: HashMap<u64, u64>,
}

impl Profiles {
	/// Hands the recordings the window's wake (`Doc::waker`); a host's
	/// replies wake the window through its connection.
	#[cfg_attr(
		wasm,
		allow(clippy::needless_pass_by_ref_mut, reason = "the desktop build keeps the wake")
	)]
	pub fn set_wake(&mut self, wake: stencil_thread::Wake) {
		#[cfg(native)]
		self.live.set_wake(wake);
		#[cfg(wasm)]
		drop(wake);
	}
}

/// A host's recording this window follows ([`ProfileSession`]).
struct Hosted {
	/// The session with the host's daemon.
	session:  ProfileSession,
	/// The recording.
	key:      Key,
	/// The last progress and `ui.now` when it came (the dial extrapolates).
	progress: Option<(Progress, f64)>,
	/// The host doesn't know it (its Tern stopped before it finished).
	unknown:  bool,
}

impl Hosted {
	/// Following `key` through `session`; nothing heard yet.
	const fn new(session: ProfileSession, key: Key) -> Self {
		Self { session, key, progress: None, unknown: false }
	}
}

/// Why a host can't record for this window.
enum Unhosted {
	/// It runs an older Tern: what to tell the user.
	TooOld(super::hosts::TooOld),
	/// It can't be reached: its name.
	Unreachable(String),
}

/// Host `host`'s connection, when it records profiles.
fn reach(app: &Tern, host: hosts::HostId) -> Result<&crate::daemon::client::Client, Unhosted> {
	let name = || {
		app.session.host(host).map_or_else(
			|| tr!("widgets.profiler.the_host"),
			|h| std::borrow::Cow::Borrowed(h.name.as_str()),
		)
	};
	match app.session.screen_client(host) {
		Some(client) if client.runs_profiles() => Ok(client),
		Some(_) => Err(Unhosted::TooOld(super::hosts::too_old(
			&name(),
			&tr!("widgets.profiler.profile_its_processes_here"),
		))),
		None => Err(Unhosted::Unreachable(name().into_owned())),
	}
}

/// A profile file being read through its host's hub ([`piece`]).
struct Read {
	/// The read's ticket (`file::read_profile`).
	ticket: u64,
	/// The file, on the block's host.
	path:   PathBuf,
	/// What was read so far.
	parser: profile::Parser,
}

/// Now, in Unix ms.
fn now_ms() -> u64 {
	web_time::SystemTime::now()
		.duration_since(web_time::UNIX_EPOCH)
		.map_or_default(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// This machine's processes' recordings, run in the window (a browser tab
/// has no machine of its own: its host's daemon records).
#[cfg(native)]
mod live {
	use std::{path::PathBuf, time::Duration};

	use stencil_hash::HashMap;
	use stencil_thread::Wake;

	use crate::profiling::{Error, Phase, Profile, Recording};

	/// What a recording this window runs is doing.
	#[derive(Clone, Copy, Debug, PartialEq, Eq)]
	pub enum Local {
		/// Sampling: for this long so far, of at most this long; stopping
		/// early once asked.
		Sampling {
			/// Time since it started.
			elapsed:  Duration,
			/// Stop was asked.
			stopping: bool,
		},
		/// Sampling is over; the profiler names frames.
		Reading,
	}

	/// One recording and how long it sampled, by the window's clock
	/// (`ui.now`, ms): a headless run's clock is the scenario's, so the dial
	/// and the time sampled read the same in every run.
	struct Rec {
		/// The recording.
		recording: Recording,
		/// When it started (ms).
		started:   f64,
		/// How long it sampled, once it stopped sampling.
		sampled:   Option<Duration>,
	}

	impl Rec {
		/// How long it has sampled at `now` (ms), at most its duration.
		fn elapsed(&self, now: f64) -> Duration {
			Duration::from_secs_f64((now - self.started).max(0.0) / 1000.0)
				.min(self.recording.duration())
		}
	}

	/// The recordings this window runs, by block.
	#[derive(Default)]
	pub struct Live {
		/// The window's wake.
		wake: Wake,
		/// The recordings.
		recs: HashMap<u64, Rec>,
	}

	impl Live {
		/// Keeps the window's wake.
		pub fn set_wake(&mut self, wake: Wake) {
			self.wake = wake;
		}

		/// The wake (a no-op before the window gives one).
		fn wake(&self) -> Wake {
			self.wake.clone()
		}

		/// Starts recording `pid` for block `id` into `path` for up to
		/// `duration` at `now` (ms); one already running for it is let go.
		pub fn start(&mut self, id: u64, pid: u32, path: PathBuf, duration: Duration, now: f64) {
			let recording = Recording::start(pid, duration, path, self.wake());
			self
				.recs
				.insert(id, Rec { recording, started: now, sampled: None });
		}

		/// Asks block `id`'s recording to stop sampling; whether it runs.
		pub fn stop(&self, id: u64) -> bool {
			self.recs.get(&id).is_some_and(|r| {
				r.recording.stop();
				true
			})
		}

		/// Lets block `id`'s recording go (its file goes with it).
		pub fn cancel(&mut self, id: u64) {
			self.recs.remove(&id);
		}

		/// What block `id`'s recording is doing at `now` (ms), if this
		/// window runs one.
		pub fn state(&self, id: u64, now: f64) -> Option<Local> {
			let rec = self.recs.get(&id)?;
			Some(match rec.recording.phase() {
				Phase::Sampling => {
					Local::Sampling { elapsed: rec.elapsed(now), stopping: rec.recording.stopped() }
				},
				Phase::Symbolicating | Phase::Done => Local::Reading,
			})
		}

		/// Takes the recordings that ended by `now` (ms): block, profile (or
		/// why none) and how long they sampled (ms). Notes when the others
		/// stopped sampling.
		pub fn finished(&mut self, now: f64) -> Vec<(u64, Result<Profile, Error>, u64)> {
			let mut done = Vec::new();
			for rec in self.recs.values_mut() {
				if rec.sampled.is_none() && rec.recording.phase() != Phase::Sampling {
					rec.sampled = Some(rec.elapsed(now));
				}
			}
			self.recs.retain(|&id, rec| {
				let Some(result) = rec.recording.take() else {
					return true;
				};
				let sampled = rec.sampled.unwrap_or_else(|| rec.elapsed(now));
				let ms = u64::try_from(sampled.as_millis()).unwrap_or(u64::MAX);
				done.push((id, result, ms));
				false
			});
			done
		}
	}
}

/// What a block's view shows.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Show {
	/// Nothing yet.
	Blank,
	/// This window, or the host's daemon it follows, samples the process.
	Sampling,
	/// Sampling is over: frames are being named, or the file read.
	Reading,
	/// Another window samples it.
	Elsewhere,
	/// The window that sampled it went away before it finished (or, its
	/// host's name, the host's Tern stopped).
	Interrupted(Option<String>),
	/// Recording or reading failed: what happened and the details.
	Failed(String, String),
	/// The flame graph.
	Ready,
}

/// The recording dial's view model.
#[derive(Clone, Default, PartialEq, Eq)]
struct DialProps {
	clock:      String,
	dashoffset: String,
	sub:        String,
	seconds:    u32,
	process:    String,
	here:       bool,
}

/// Desktop details and phone readout of the same selected box.
struct FootProps {
	node:  u32,
	from:  String,
	name:  String,
	facts: String,
	share: String,
	aria:  String,
}

/// Actions emitted by [`ProfilerPane`].
#[derive(Clone, Copy)]
enum ProfilerAction {
	ThreadMenu(NodeId),
	SetInverted(bool),
	SetIdle(bool),
	Again,
	OpenReport,
	ToggleSide,
	ZoomCrumb(usize),
	ZoomSelected,
	Copy,
	Stop,
	Cancel,
	PhoneFit,
	PhoneMore(NodeId),
}

/// Inputs behind the pane's formatted labels. Building a new tree and
/// filtering or sorting its functions all advance the row epoch.
#[derive(Default, PartialEq, Eq)]
struct Labels {
	locale:   u64,
	epoch:    u64,
	duration: u64,
	focus:    u32,
	selected: Option<u32>,
	picked:   Option<u32>,
	thread:   Option<u32>,
}

/// Inputs patched into [`ProfilerPane`].
#[derive(Default)]
struct PaneProps {
	id:          u64,
	labels:      Labels,
	keymap:      super::keymap::Revision,
	zoom:        f32,
	process:     String,
	pid:         u32,
	inverted:    bool,
	show_idle:   bool,
	side_open:   bool,
	show:        Show,
	dial:        Option<DialProps>,
	facts:       String,
	facts_title: String,
	thread_name: String,
	searching:   bool,
	count:       String,
	crumbs:      Vec<stencil_kit::Breadcrumb>,
	crumb_nodes: Vec<u32>,
	hint:        Cow<'static, str>,
	foot:        Option<FootProps>,
	side_len:    usize,
	/// Esc on the graph has something to undo (a pick, the search, a zoom
	/// or a selection); otherwise it goes on to the window.
	escapes:     bool,
	sort:        Sort,
	can_again:   bool,
	phone:       phone::Header,
}

impl Default for Show {
	fn default() -> Self {
		Self::Blank
	}
}

/// The handles needed outside the template for focus, painting and virtual
/// rows.
struct Bindings {
	field:  FieldHandle,
	canvas: NodeId,
	tip:    NodeId,
	table:  Table,
}

struct PaneState {
	props:    PaneProps,
	bindings: Option<Bindings>,
}

impl PaneState {
	fn bindings(&self) -> &Bindings {
		self.bindings.as_ref().expect("rendered profile pane")
	}
}

/// Retained DOM component for a profile block.
struct ProfilerPane;

impl RetainedComponent for ProfilerPane {
	type Action = ProfilerAction;
	type Props<'a> = PaneProps;
	type State = PaneState;

	const SHEET: Option<(&'static str, &'static Sheet)> = Some(("tn-profiler", &PROFILER));
	const SKINS: &'static [Sheet] = &[PROFILER_PHONE];

	fn mount(doc: &mut Document, parent: NodeId, props: PaneProps) -> (NodeId, PaneState) {
		let root = doc.create(Tag::Div);
		doc.append(parent, root);
		(root, PaneState { props, bindings: None })
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut PaneState, props: PaneProps) {
		state.props = props;
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut PaneState) {
		let p = &state.props;
		let id = p.id;
		let ready = p.show == Show::Ready;
		let phone = doc
			.use_context::<ShellMode>(root)
			.is_some_and(|mode| mode.phone);
		let foot = p.foot.as_ref();
		let copy_keys = foot.map_or_default(|_| super::commands::Command::Copy.keys());
		let copy_name = tr!("widgets.profiler_input.copy_name");
		let copy_title = if copy_keys.is_empty() {
			copy_name
		} else {
			Cow::Owned(format!("{copy_name}  {}", super::keymap::label(&copy_keys)))
		};
		let aria = tr!("widgets.profiler.flame_graph");
		let (mut canvas, mut tip, mut find, mut table_slot) = (None, None, None, None);
		ui!(patch doc, root =>
			<div class="tn-prof"
				class:no-side={!p.side_open}
				class:ready={ready}
				class:noted={!ready}
				role="region" aria-label={tr!("widgets.profiler.profile")}
				on:pointerdown={move |doc, ev| input::pane_press(doc, id, ev)}>
				<div class="fl-ph">
					<span class="fl-ph-sp"/>
					<div class="fl-ph-t">
						<span class="fl-ph-n">{p.phone.title.as_str()}</span>
						<span class="fl-ph-s">{p.phone.sub.as_str()}</span>
					</div>
					<button class="fl-ph-fit tp-press tp-btn" type="button"
						on:click={ProfilerAction::PhoneFit}>
						{tr!("widgets.profiler_phone.fit_100")}
					</button>
					<button class="fl-ph-more tp-press tp-btn" type="button"
						aria-label={tr!("widgets.profiler_phone.more")}
						on:click={|doc, ev| doc.emit(ev.current, ProfilerAction::PhoneMore(ev.current))}>
						<i:more/>
					</button>
				</div>
				<div class="fl-bar">
					<span class="fl-id">
						<span class="fl-glyph" aria-hidden="true"><i:flame/></span>
						<span class="fl-name">{p.process.as_str()}</span>
						<span class="fl-pid">{if p.pid == 0 { String::new() } else { p.pid.to_string() }}</span>
					</span>
					<span class="fl-facts" title={p.facts_title.as_str()}>{p.facts.as_str()}</span>
					<span class="fl-sp"/>
					<button class="btn sm quiet fl-threads" aria-haspopup="menu"
						title={tr!("widgets.profiler.thread")}
						on:click={|doc, ev| doc.emit(ev.current, ProfilerAction::ThreadMenu(ev.current))}>
						{p.thread_name.as_str()}
					</button>
					<Segmented class="fl-modes mode-seg" aria-label={tr!("widgets.profiler.call_tree")}
						on:action={|doc, node, act: &SegmentedAction| {
							let SegmentedAction::Select(val) = act;
							doc.emit(node, ProfilerAction::SetInverted(val == "up"));
							true
						}}
						props={Segmented::default()
							.option("down", tr!("widgets.profiler.top_down"))
							.option("up", tr!("widgets.profiler.bottom_up"))
							.value(if p.inverted { "up" } else { "down" })}/>
					<Switch class="fl-idle"
						on:action={|doc, node, act: &SwitchAction| {
							let SwitchAction::Changed(idle) = *act;
							doc.emit(node, ProfilerAction::SetIdle(idle));
							true
						}}
						props={Switch::default()
							.label(tr!("widgets.profiler.idle"))
							.title(tr!("widgets.profiler.show_wait_samples"))
							.checked(p.show_idle)}/>
					<SearchField ref={&mut find} class="fl-find" class:on={p.searching}
						on:keydown={move |doc, ev| input::search_key_doc(doc, id, root, ev)}
						on:action={move |doc, _, act: &FieldAction| match act {
							FieldAction::Input(text) => {
								let query = text.trim().to_lowercase();
								super::defer(doc, move |app| input::set_query(app, id, query));
								true
							},
							_ => false,
						}}
						props={SearchField::default().host_escape(true).status("")}/>
					<button class="icon-btn fl-again"
						hidden={p.pid == 0}
						title={tr!("widgets.profiler.profile_again")}
						aria-label={tr!("widgets.profiler.profile_again")}
						on:click={ProfilerAction::Again}><i:repeat/></button>
					<button class="icon-btn fl-report"
						title={tr!("widgets.profiler.open_the_profiler_s_report")}
						aria-label={tr!("widgets.profiler.open_the_report")}
						on:click={ProfilerAction::OpenReport}><i:doc/></button>
					<button class="icon-btn fl-side-btn" class:on={p.side_open}
						title={tr!("widgets.profiler.functions")}
						aria-label={tr!("widgets.profiler.functions")}
						on:click={ProfilerAction::ToggleSide}><i:dock-right/></button>
				</div>
				<div class="fl-main">
					<div class="fl-graph">
						<div class="fl-crumbs" role="navigation" aria-label={tr!("widgets.profiler.zoom")}>
							<Breadcrumbs
								on:action={|doc, node, act: &BreadcrumbsAction| {
									let BreadcrumbsAction::Select(index) = act;
									doc.emit(node, ProfilerAction::ZoomCrumb(*index));
									true
								}}
								props={Breadcrumbs::default()
									.items(p.crumbs.clone())
									.max(6)
									.separator("›")
									.label(tr!("widgets.profiler.zoom"))}/>
							<span class="fl-hint">{p.hint.clone()}</span>
						</div>
						<div ref={&mut canvas} class="fl-canvas" tabindex="0" role="img"
							aria-label={foot.map_or(aria.as_ref(), |f| f.aria.as_str())}
							on:keydown={move |doc, ev| input::graph_key_doc(doc, id, root, ev)}
							on:pointerdown={move |doc, ev| input::graph_press_doc(doc, id, root, ev)}
							on:pointermove={move |doc, ev| {
								let (x, y) = (ev.x, ev.y);
								super::defer(doc, move |app| input::hover_at(app, id, x, y));
							}}
							on:pointerleave={move |doc, _| {
								super::defer(doc, move |app| input::graph_leave(app, id));
							}}
							on:click={move |doc, ev| {
								let (x, y) = (ev.x, ev.y);
								super::defer(doc, move |app| phone::tap_at(app, id, x, y));
							}}
							on:dblclick={move |doc, ev| {
								let (x, y) = (ev.x, ev.y);
								super::defer(doc, move |app| input::graph_double_at(app, id, x, y));
							}}
							on:wheel={move |doc, ev| input::graph_wheel_doc(doc, id, root, ev)}
							on:magnify={move |doc, ev| input::graph_pinch_doc(doc, id, root, ev)}/>
						<HoverCard ref={&mut tip} props={ready}/>
					</div>
					<div class="fl-side">
						<div class="fl-side-head">
							<span class="fl-side-t">{tr!("widgets.profiler.functions")}</span>
							<span class="fl-side-n">{stencil_code::find::thousands(p.side_len)}</span>
						</div>
						<div ref={&mut table_slot} style="display:contents"/>
					</div>
				</div>
				<div class="fl-foot" class:on={foot.is_some()}>
					<span class="fl-from" class:none={foot.is_none_or(|f| f.from.is_empty())}>
						{foot.map_or("", |f| f.from.as_str())}
					</span>
					<div class="fl-fmain">
						<div class="fl-fname" title={foot.map_or("", |f| f.name.as_str())}>
							{foot.map_or("", |f| f.name.as_str())}
						</div>
						<div class="fl-ffacts">{foot.map_or("", |f| f.facts.as_str())}</div>
					</div>
					<button class="btn sm quiet" title={tr!("widgets.profiler.zoom_into_it", shortcut = stencil_kit::named_chord(&["enter"]))}
						on:click={ProfilerAction::ZoomSelected}>
						{tr!("widgets.profiler.zoom")}<Kbds named_keys={&["enter"]}/>
					</button>
					<button class="btn sm quiet" title={copy_title}
						on:click={ProfilerAction::Copy}>
						{tr!("widgets.profiler.copy")}
						if !copy_keys.is_empty() { <Kbds keys={&copy_keys}/> }
					</button>
				</div>
				<div class="fl-ph-foot">
					<div class="fl-ph-hint" hidden={foot.is_some()}>
						{tr!("widgets.profiler_phone.pinch_to_zoom_tap_any_bar_to_inspect")}
					</div>
					for readout in p.foot.iter(), key = readout.node {
						<div class="fl-ph-read" role="status" aria-live="polite">
							<div class="fl-ph-sym">{readout.name.as_str()}</div>
							<div class="fl-ph-meta">
								<span class="fl-ph-share">{readout.share.as_str()}</span>
								<span class="fl-ph-from">{readout.from.as_str()}</span>
							</div>
							<div class="fl-ph-acts">
								<button class="fl-ph-btn tp-press tp-btn" type="button"
									on:click={ProfilerAction::ZoomSelected}>
									<i:zoom-in/><span>{tr!("widgets.profiler_phone.zoom_subtree")}</span>
								</button>
								<button class="fl-ph-btn tp-press tp-btn" type="button"
									on:click={ProfilerAction::Copy}>
									<i:copy/><span>{tr!("widgets.profiler_phone.copy_symbol")}</span>
								</button>
							</div>
						</div>
					}
				</div>
				<div class="fl-state">
					match &p.show {
						Show::Ready => {},
						Show::Blank | Show::Reading => {
							<div class="fl-card">
								<span class="fl-ring"><i:flame/></span>
								<div class="fl-card-t">{tr!("widgets.profiler.reading_symbols")}</div>
								<div class="fl-card-s">{tr!(
									"widgets.profiler.naming_the_frames_sampled_from_and_building_the_call_tr",
									process = stencil_i18n::Arg::display(&p.process),
								)}</div>
								<div class="fl-skel" aria-hidden="true"><i/><i/><i/></div>
							</div>
						},
						Show::Sampling | Show::Elsewhere => {
							if let Some(dial) = &p.dial {
								<div class="fl-card rec">
									<div class="fl-dial">
										<svg class="fl-dial-svg" viewBox="0 0 100 100" aria-hidden="true">
											<circle class="fl-dial-track" cx="50" cy="50" r="40" fill="none" stroke-width="5"/>
											<circle class="fl-dial-ring" cx="50" cy="50" r="40" fill="none" stroke-width="5"
												stroke-linecap="round"
												stroke-dasharray={format!("{RING}")}
												stroke-dashoffset={dial.dashoffset.as_str()}
												transform="rotate(-90 50 50)"/>
										</svg>
										<div class="fl-dial-c">
											<span class="fl-dial-t">{dial.clock.as_str()}</span>
											<span class="fl-dial-of">{tr!(
												"widgets.profiler.of",
												value = stencil_i18n::Arg::display(&(clock(u64::from(dial.seconds) * 1000))),
											)}</span>
										</div>
									</div>
									<div class="fl-card-t">
										<span class="fl-live" aria-hidden="true"/>
										{tr!(
											"widgets.profiler.profiling",
											process = stencil_i18n::Arg::display(&dial.process),
										)}
									</div>
									<div class="fl-card-s">{dial.sub.as_str()}</div>
									<div class="fl-card-acts">
										if dial.here {
											<button class="btn sm" title={tr!("widgets.profiler.stop_and_show_the_profile", shortcut = stencil_kit::named_chord(&["enter"]))}
												on:click={ProfilerAction::Stop}>
												{tr!("widgets.profiler.stop")}<Kbds named_keys={&["enter"]}/>
											</button>
											<button class="btn sm quiet" title={tr!("widgets.profiler.cancel_and_close_the_block_esc")}
												on:click={ProfilerAction::Cancel}>
												{tr!("widgets.profiler.cancel")}<Kbds keys={&["esc"]}/>
											</button>
										}
									</div>
								</div>
							}
						},
						Show::Interrupted(host) => {
							<div class="fl-card">
								<span class="fl-ring"><i:flame/></span>
								<div class="fl-card-t">{tr!("widgets.profiler.the_recording_was_interrupted")}</div>
								<div class="fl-card-s">{host.as_ref().map_or_else(
									|| tr!(
										"widgets.profiler.the_window_profiling_closed_before_it_finished",
										process = stencil_i18n::Arg::display(&p.process),
									),
									|host| tr!(
										"widgets.profiler.s_tern_stopped_before_the_recording_finished",
										host = stencil_i18n::Arg::display(host),
									),
								)}</div>
								<div class="fl-card-acts">
									if p.pid != 0 && p.can_again {
										<button class="btn sm" on:click={ProfilerAction::Again}>
											<i:repeat/>{tr!("widgets.profiler.profile_again")}
										</button>
									}
								</div>
							</div>
						},
						Show::Failed(title, detail) => {
							<div class="fl-card">
								<span class="fl-ring bad"><i:flame/></span>
								<div class="fl-card-t">{title.as_str()}</div>
								<div class="fl-card-err">{detail.as_str()}</div>
								<div class="fl-card-acts">
									if p.pid != 0 && p.can_again {
										<button class="btn sm" on:click={ProfilerAction::Again}>
											<i:repeat/>{tr!("widgets.profiler.profile_again")}
										</button>
									}
								</div>
							</div>
						},
					}
				</div>
			</div>
		);

		let labels = [
			tr!("widgets.profiler_functions.self"),
			tr!("widgets.profiler_functions.total"),
			tr!("widgets.profiler_functions.function"),
		];
		let bindings = state.bindings.get_or_insert_with(|| {
			let canvas = canvas.expect("flame canvas");
			doc.set_painted(canvas, flame::Canvas(Rc::default()));
			Bindings {
				field: doc
					.component_state::<SearchField>(find.expect("profile search"))
					.expect("mounted search field")
					.field(),
				canvas,
				tip: tip.expect("flame hover card"),
				table: mount_table(doc, table_slot.expect("functions slot"), id, root, &labels),
			}
		});
		// Phone rows follow the shell even when the profile and font size did not
		// change.
		let zoom = p.zoom * if phone { phone::ROWS } else { 1.0 };
		let resized = {
			let canvas = doc
				.painted::<flame::Canvas>(bindings.canvas)
				.expect("flame painter");
			let mut flame = canvas.0.borrow_mut();
			std::mem::replace(&mut flame.zoom, zoom) != zoom
		};
		if resized {
			doc.mark_paint(bindings.canvas);
		}
		bindings.field.set_status(doc, &p.count);
		doc.set_attr(bindings.field.input, "placeholder", tr!("widgets.profiler.search"));
		doc.set_attr(bindings.field.input, "aria-label", tr!("widgets.profiler.search_functions"));
		let table = &bindings.table;
		doc.set_attr(table.root, "aria-label", tr!("widgets.profiler.functions"));
		for (&header, label) in table.headers.iter().zip(labels) {
			doc.set_text(doc.children(header)[0], &label);
		}
		table.set_sort(doc, Some((usize::from(p.sort != Sort::Own), SortDirection::Descending)));
	}

	fn action(
		doc: &mut Document,
		root: NodeId,
		state: &mut PaneState,
		action: &ProfilerAction,
	) -> bool {
		let id = state.props.id;
		let action = *action;
		super::defer(doc, move |app| match action {
			ProfilerAction::ThreadMenu(anchor) => input::thread_menu(app, id, anchor),
			ProfilerAction::SetInverted(inverted) => {
				app.session.set_profile_inverted(id, inverted);
				app.render();
			},
			ProfilerAction::SetIdle(idle) => {
				app.session.set_profile_show_idle(id, idle);
				app.render();
			},
			ProfilerAction::Again => again(app, id),
			ProfilerAction::OpenReport => open_report(app, id),
			ProfilerAction::ToggleSide => input::toggle_side(app, id),
			ProfilerAction::ZoomCrumb(index) => {
				if let Some(node) = app
					.ui
					.component_state::<ProfilerPane>(root)
					.and_then(|s| s.props.crumb_nodes.get(index).copied())
				{
					input::zoom(app, id, node);
				}
			},
			ProfilerAction::ZoomSelected => input::zoom_selected(app, id),
			ProfilerAction::Copy if super::phone::on(app) => phone::copy(app, id),
			ProfilerAction::Copy => {
				copy(app, id);
			},
			ProfilerAction::Stop => stop(app, id),
			ProfilerAction::Cancel => cancel(app, id),
			ProfilerAction::PhoneFit => phone::fit(app, id),
			ProfilerAction::PhoneMore(anchor) => phone::more(app, id, anchor),
		});
		true
	}
}

/// The kit owns the grid's column geometry, sort state and virtual body.
fn mount_table(
	doc: &mut Document,
	slot: NodeId,
	id: u64,
	root: NodeId,
	labels: &[Cow<'static, str>; 3],
) -> Table {
	let head = ui!(retain doc, slot => <div class="fl-heads"/>);
	let list = ui!(retain doc, slot =>
		<div class="fl-list" tabindex="0"
			on:keydown={move |doc, ev| input::list_key_doc(doc, id, root, ev)}
			on:pointerdown={move |doc, ev| {
				if !input::secondary(ev) {
					let target = ev.target;
					super::defer(doc, move |app| input::list_press_at(app, id, target));
				}
			}}/>
	);
	let table =
		Table::mount_pull(doc, head, list, &functions::columns(labels), stencil_kit::TREE_ROW);
	doc.add_class(table.root, "fl-table");
	doc.on_action::<TableAction>(table.root, move |doc, action| {
		match *action {
			TableAction::Sort(col, _) => {
				let sort = if col == 0 { Sort::Own } else { Sort::Total };
				super::defer(doc, move |app| input::sort(app, id, sort));
			},
			TableAction::Activate(row) => {
				super::defer(doc, move |app| input::list_double_at(app, id, row));
			},
			TableAction::Menu(..) => return false,
		}
		true
	});
	table
}

/// One profile block's mounted view.
pub struct ProfilerView {
	/// The block.
	id:        u64,
	/// `.tn-prof` ([`ProfilerPane`] root).
	root:      NodeId,
	/// What the painter draws.
	flame:     Rc<RefCell<Flame>>,
	/// The profile shown.
	profile:   Option<Rc<Profile>>,
	/// The file it was read from.
	source:    Option<PathBuf>,
	/// Why the file couldn't be read.
	error:     Option<(PathBuf, profile::Error)>,
	/// The shape the tree was built in.
	shape:     Option<Shape>,
	/// The tree drawn.
	tree:      Option<Rc<Tree>>,
	/// Every function the tree shows.
	functions: Rc<Vec<Function>>,
	/// The sheet's rows: indices into `functions`.
	rows:      Rc<Vec<usize>>,
	/// What the sheet sorts by.
	sort:      Sort,
	/// The search, lowercase.
	query:     String,
	/// Samples covered by the highlighted branches, without double-counting
	/// recursion.
	matched:   u64,
	/// The function picked in the sheet (its frame).
	picked:    Option<u32>,
	/// The sheet's keyboard cursor.
	cursor:    Option<usize>,
	/// The thread shown alone.
	thread:    Option<u32>,
	/// The functions sheet is open.
	side_open: bool,
	/// What shows.
	show:      Show,
	/// Bumped whenever the rows' contents change.
	epoch:     u64,
}

impl ProfilerView {
	/// A different take has its own frame, thread and function indices.
	fn clear_profile(&mut self) {
		self.profile = None;
		self.source = None;
		self.error = None;
		self.tree = None;
		self.shape = None;
		self.thread = None;
		self.picked = None;
		self.cursor = None;
		self.matched = 0;
		self.epoch += 1;
		self.functions = Rc::default();
		self.rows = Rc::default();
		self.flame.borrow_mut().clear();
	}

	fn bindings<'a>(&self, ui: &'a Document) -> &'a Bindings {
		ui.component_state::<ProfilerPane>(self.root)
			.expect("mounted profile pane")
			.bindings()
	}

	fn canvas(&self, ui: &Document) -> NodeId {
		self.bindings(ui).canvas
	}

	/// Whether keyboard focus is inside the block.
	pub fn holds_focus(&self, ui: &Document) -> bool {
		ui.focused()
			.is_some_and(|f| f == self.root || ui.ancestors(f).any(|a| a == self.root))
	}

	/// Gives the graph keyboard focus.
	pub fn focus(&self, ui: &mut Document) {
		ui.focus(self.canvas(ui));
	}

	/// The samples the tree shows.
	fn whole(&self) -> u64 {
		self.tree.as_ref().map_or_default(|t| t.nodes[0].total)
	}

	/// The name of what node `node` stands for.
	fn label(&self, node: u32) -> String {
		let (Some(profile), Some(tree)) = (&self.profile, &self.tree) else {
			return String::new();
		};
		match tree.nodes.get(node as usize).map(|n| n.label) {
			Some(Label::Frame(f)) => profile.frames[f as usize].name.clone(),
			Some(Label::Thread(t)) => profile.threads[t as usize].clone(),
			Some(Label::Root) | None => self.root_name(),
		}
	}

	/// What the root stands for: every thread, or the one shown.
	fn root_name(&self) -> String {
		match (self.thread, &self.profile) {
			(Some(t), Some(p)) => p.threads[t as usize].clone(),
			_ => tr!("widgets.profiler.all_threads").into_owned(),
		}
	}

	/// The heaviest node standing for frame `frame`, one inside the zoom
	/// first.
	fn heaviest(&self, frame: u32) -> Option<u32> {
		let tree = self.tree.as_ref()?;
		let focus = self.flame.borrow().focus;
		let inside = |mut at: u32| loop {
			if at == focus {
				return true;
			}
			if at == 0 {
				return false;
			}
			at = tree.nodes[at as usize].parent;
		};
		let at = tree
			.nodes
			.iter()
			.enumerate()
			.filter(|(_, n)| n.label == Label::Frame(frame))
			.max_by_key(|&(i, n)| {
				let id = u32::try_from(i).unwrap_or(u32::MAX);
				(inside(id), n.total, std::cmp::Reverse(i))
			})?
			.0;
		u32::try_from(at).ok()
	}
}

/// Mounts profile block `id`'s view into its pane body.
fn mount(ui: &mut Document, body: NodeId, id: u64, block: &ProfileBlock) -> ProfilerView {
	let initial = PaneProps {
		id,
		zoom: 1.0,
		process: block.process.clone(),
		pid: block.pid,
		inverted: block.inverted,
		show_idle: block.show_idle,
		side_open: true,
		can_again: !hosts::on_this_machine(hosts::host_of(id)) || profile::SUPPORTED,
		hint: tr!("widgets.profiler.click_a_box_to_select_it_double_click_to_zoom"),
		..PaneProps::default()
	};
	let root = ui.mount_component::<ProfilerPane>(body, initial);
	let pane = ui
		.component_state::<ProfilerPane>(root)
		.expect("mounted profile pane");
	let canvas = ui
		.painted::<flame::Canvas>(pane.bindings().canvas)
		.expect("flame painter");
	let flame = Rc::clone(&canvas.0);
	ProfilerView {
		id,
		root,
		flame,
		profile: None,
		source: None,
		error: None,
		shape: None,
		tree: None,
		functions: Rc::default(),
		rows: Rc::default(),
		sort: Sort::Own,
		query: String::new(),
		matched: 0,
		picked: None,
		cursor: None,
		thread: None,
		side_open: true,
		show: Show::Blank,
		epoch: 0,
	}
}

/// The task-manager block focused now, which a profile opened next was
/// recorded from.
pub(in crate::view) fn origin(app: &Tern) -> Option<u64> {
	app.session
		.focus_id()
		.filter(|&f| app.session.pane(f).and_then(Pane::procs).is_some())
}

/// Remembers that profile block `id` was opened from task-manager block
/// `origin`.
pub(in crate::view) fn remember(app: &mut Tern, origin: Option<u64>, id: u64) {
	if let Some(origin) = origin {
		app.profiles.origins.insert(id, origin);
	}
}

/// Profiles process `pid` (`process` its name) on host `host`: a profile
/// block beside the focused pane there records it for up to [`SECONDS`].
pub fn record(app: &mut Tern, host: hosts::HostId, pid: u32, process: &str) {
	if let Err(error) = record_for(app, host, pid, process, SECONDS) {
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Error,
			&tr!("widgets.profiler.couldn_t_profile"),
			&error,
		);
	}
}

/// Opens a profile block on `host` recording its process `pid`.
///
/// It records for `seconds`: in this window on this machine, else through the
/// host's daemon (a host running an older Tern gets the block in its too-old
/// state); returns its pane.
pub fn record_for(
	app: &mut Tern,
	host: hosts::HostId,
	pid: u32,
	process: &str,
	seconds: u32,
) -> Result<u64, String> {
	let since = now_ms();
	let from = origin(app);
	tracing::debug!(host, pid, "profile recording");
	#[cfg(native)]
	if hosts::on_this_machine(host) {
		let path = crate::daemon::profile::profile_path(process, pid, since).ok_or_else(|| {
			tr!("widgets.profiler.tern_has_no_cache_folder_to_keep_the_profile_in").into_owned()
		})?;
		let block =
			ProfileBlock::recording(path.clone(), process.to_owned(), pid, since, seconds, false);
		let id = app.session.new_profile(host, block);
		remember(app, from, id);
		let duration = std::time::Duration::from_secs(u64::from(seconds));
		app.profiles.live.start(id, pid, path, duration, app.ui.now);
		app.render();
		return Ok(id);
	}
	let session = match reach(app, host) {
		Ok(client) => client.profile_session(),
		Err(Unhosted::Unreachable(name)) => {
			return Err(tr!(
				"widgets.profiler.can_t_be_reached",
				name = stencil_i18n::Arg::display(&name),
			));
		},
		Err(Unhosted::TooOld(old)) => {
			let mut block =
				ProfileBlock::recording(PathBuf::new(), process.to_owned(), pid, since, seconds, false);
			block.take = Take::Failed { title: old.title, detail: old.detail };
			let id = app.session.new_profile(host, block);
			remember(app, from, id);
			app.render();
			return Ok(id);
		},
	};
	// The host names the file once it starts.
	let block =
		ProfileBlock::recording(PathBuf::new(), process.to_owned(), pid, since, seconds, true);
	let id = app.session.new_profile(host, block);
	remember(app, from, id);
	let key = Key { block: id, since };
	session.record(key, pid, process.to_owned(), seconds, None);
	app.profiles.hosted.insert(id, Hosted::new(session, key));
	app.render();
	Ok(id)
}

/// Records block `id`'s process again into a new file (the old one goes).
pub fn again(app: &mut Tern, id: u64) {
	let Some(block) = app.session.pane(id).and_then(Pane::profile).cloned() else {
		return;
	};
	if block.pid == 0 {
		return;
	}
	let host = hosts::host_of(id);
	let since = now_ms();
	let (path, hosted) = if hosts::on_this_machine(host) {
		#[cfg(wasm)]
		return;
		#[cfg(native)]
		{
			let Some(path) = crate::daemon::profile::profile_path(&block.process, block.pid, since)
			else {
				return;
			};
			app.profiles.live.start(
				id,
				block.pid,
				path.clone(),
				std::time::Duration::from_secs(u64::from(SECONDS)),
				app.ui.now,
			);
			crate::daemon::profile::forget(&block.path);
			(path, false)
		}
	} else {
		let session = match reach(app, host) {
			Ok(client) => client.profile_session(),
			Err(Unhosted::Unreachable(name)) => {
				let why =
					tr!("widgets.profiler.can_t_be_reached", name = stencil_i18n::Arg::display(&name));
				stencil_kit::toast_level(
					&mut app.ui,
					ToastLevel::Error,
					&tr!("widgets.profiler.couldn_t_profile"),
					&why,
				);
				return;
			},
			Err(Unhosted::TooOld(old)) => {
				app.session
					.set_profile_take(id, Take::Failed { title: old.title, detail: old.detail });
				app.render();
				return;
			},
		};
		// The host removes the old file, when it recorded it.
		let key = Key { block: id, since };
		let forget = (!block.path.is_empty()).then(|| block.path.to_string_lossy().into_owned());
		session.record(key, block.pid, block.process, SECONDS, forget);
		app.profiles.hosted.insert(id, Hosted::new(session, key));
		(PathBuf::new(), true)
	};
	app.profiles.reads.remove(&id);
	app.session
		.rerecord_profile(id, path, Take::Recording { since, secs: SECONDS, hosted });
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::profiler::ProfilerView>(id)
	{
		view.clear_profile();
	}
	app.render();
}

/// Ends block `id`'s recording now (this window's or its host's, whichever
/// window started it); what was sampled is kept.
pub fn stop(app: &mut Tern, id: u64) {
	if let Some(hosted) = app.profiles.hosted.get(&id) {
		hosted.session.stop();
		app.render();
	} else {
		#[cfg(native)]
		if app.profiles.live.stop(id) {
			app.render();
		}
	}
}

/// Gives up block `id`'s recording and closes the block.
fn cancel(app: &mut Tern, id: u64) {
	if let Some(hosted) = app.profiles.hosted.remove(&id) {
		hosted.session.cancel();
	}
	#[cfg(native)]
	app.profiles.live.cancel(id);
	super::guard::close(app, super::guard::Target::Pane(id));
}

/// Opens block `id`'s file (the profiler's report) in a file block, from
/// the block's host.
fn open_report(app: &mut Tern, id: u64) {
	let Some(path) = app
		.session
		.pane(id)
		.and_then(Pane::profile)
		.map(|b| b.path.clone())
	else {
		return;
	};
	let file = FileRef { host: hosts::host_of(id), path };
	// A generated HTML report is a page, not another recording. Other
	// profile formats show their source without recursively reopening them.
	if matches!(
		stencil_filetype::FileType::from_path(&file.path),
		Some(stencil_filetype::FileType::Html | stencil_filetype::FileType::Xhtml)
	) {
		super::file::open_from(app, Open::new(file, Where::Tab), crate::plugins::Origin::System);
	} else {
		super::file::open_source(app, Open::new(file, Where::Tab));
	}
	app.render();
}

/// Opens a profile beside the focused pane on its host.
pub fn open_path(app: &mut Tern, file: FileRef) -> u64 {
	open_file(app, file, Where::Beside).expect("profile host is attached")
}

/// Opens a profile on its host at the requested placement.
pub fn open_file(app: &mut Tern, file: FileRef, how: Where) -> Option<u64> {
	let block = ProfileBlock::recorded(file.path);
	let from = origin(app);
	let id = app.session.place_profile(file.host, block, how)?;
	remember(app, from, id);
	app.render();
	Some(id)
}

/// Whether the focused pane is a profile block.
pub fn focused(app: &Tern) -> bool {
	app.session.focused().is_some_and(|p| p.profile().is_some())
}

pub(in crate::view) fn install(app: &mut Tern) {
	app.subscribe(app.stage.root(), &[Capability::Profiles, Capability::Files], poll);
}

/// Takes recordings that ended since the last sync (the wake) and what
/// hosts said of theirs, and brings the blocks up to date.
pub fn poll(app: &mut Tern) {
	#[cfg(native)]
	let here = poll_here(app);
	#[cfg(wasm)]
	let here = false;
	if poll_hosted(app) || here {
		app.render();
	}
}

/// Applies what hosts said of the recordings this window follows; whether
/// anything came.
fn poll_hosted(app: &mut Tern) -> bool {
	let mut changed = false;
	for (&id, hosted) in &mut app.profiles.hosted {
		let news = hosted.session.take_news();
		let key = hosted.key;
		if news.is_empty() {
			continue;
		}
		changed = true;
		// News of a recording the block no longer shows (another window
		// recorded it again) is stale.
		let current = matches!(
			app.session.pane(id).and_then(Pane::profile).map(|b| &b.take),
			Some(Take::Recording { since, hosted: true, .. }) if *since == key.since
		);
		if !current {
			continue;
		}
		for reply in news {
			match reply {
				ProfileReply::Started { path } => app.session.set_profile_path(id, PathBuf::from(path)),
				ProfileReply::Progress(progress) => {
					hosted.progress = Some((progress, app.ui.now));
				},
				ProfileReply::Done(Ok(Recorded { path, ms })) => {
					app.session.set_profile_path(id, PathBuf::from(path));
					app.session.set_profile_take(id, Take::Recorded { ms });
				},
				ProfileReply::Done(Err(failure)) => {
					let take = Take::Failed { title: failure.title, detail: failure.detail };
					app.session.set_profile_take(id, take);
				},
				ProfileReply::Unknown => hosted.unknown = true,
				ProfileReply::Refused(why) => {
					let take = Take::Failed {
						title:  tr!("widgets.profiler.couldn_t_profile").into_owned(),
						detail: why,
					};
					app.session.set_profile_take(id, take);
				},
			}
		}
	}
	// Recordings that ended (or blocks that went) are followed no more.
	let Tern { session, profiles, .. } = app;
	profiles.hosted.retain(|&id, hosted| {
		matches!(
			session.pane(id).and_then(Pane::profile).map(|b| &b.take),
			Some(Take::Recording { since, hosted: true, .. }) if *since == hosted.key.since
		)
	});
	changed
}

/// Takes the recordings this window ran that ended; whether the blocks
/// changed.
#[cfg(native)]
fn poll_here(app: &mut Tern) -> bool {
	let mut changed = false;
	for (id, result, ms) in app.profiles.live.finished(app.ui.now) {
		changed = true;
		match result {
			Ok(profile) => {
				let path = app
					.session
					.pane(id)
					.and_then(Pane::profile)
					.map(|b| b.path.clone());
				if let (Some(view), Some(path)) = (
					app.stage
						.registered_mut::<crate::view::profiler::ProfilerView>(id),
					path,
				) {
					view.profile = Some(Rc::new(profile));
					view.source = Some(path);
					view.error = None;
					view.shape = None;
				}
				app.session.set_profile_take(id, Take::Recorded { ms });
			},
			Err(err) => {
				let take =
					Take::Failed { title: err.title().to_owned(), detail: err.detail().to_owned() };
				app.session.set_profile_take(id, take);
			},
		}
	}
	// A recording that stopped sampling shows it at once.
	let reading = app
		.stage
		.registered_views::<crate::view::profiler::ProfilerView>()
		.any(|v| {
			v.show == Show::Sampling
				&& matches!(app.profiles.live.state(v.id, app.ui.now), Some(live::Local::Reading))
		});
	changed || reading
}

/// A piece of block `block`'s profile file came: read `ticket`'s `bytes` of
/// a file `size` bytes long (`last`: the read is done). A stale ticket (the
/// block recorded again since) is dropped. Whether the block's view changed.
pub(super) fn piece(
	app: &mut Tern,
	block: u64,
	ticket: u64,
	bytes: &[u8],
	size: u64,
	last: bool,
) -> bool {
	let Some(read) = app
		.profiles
		.reads
		.get_mut(&block)
		.filter(|r| r.ticket == ticket)
	else {
		return false;
	};
	let fed = if size > MAX_PROFILE_BYTES {
		Err(profile::Error::Unreadable(tr!(
			"widgets.profiler.the_profile_is_too_large_to_show_mib_at_most_mib",
			value1 = stencil_i18n::Arg::display(&(size >> 20)),
			value2 = stencil_i18n::Arg::display(&(MAX_PROFILE_BYTES >> 20)),
		)))
	} else {
		read.parser.feed(bytes)
	};
	if fed.is_ok() && !last {
		return false;
	}
	let Some(Read { path, parser, .. }) = app.profiles.reads.remove(&block) else {
		return false;
	};
	let read = fed.and_then(|()| parser.finish());
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::profiler::ProfilerView>(block)
	{
		match read {
			Ok(profile) => {
				view.profile = Some(Rc::new(profile));
				view.source = Some(path);
				view.error = None;
				view.shape = None;
			},
			Err(err) => view.error = Some((path, err)),
		}
	}
	true
}

/// Block `block`'s profile file couldn't be read (`ticket`'s read failed
/// with `error`): its view says why.
pub(super) fn unread(app: &mut Tern, block: u64, ticket: u64, error: &wire::Error) {
	if app
		.profiles
		.reads
		.get(&block)
		.is_none_or(|r| r.ticket != ticket)
	{
		return;
	}
	let Some(read) = app.profiles.reads.remove(&block) else {
		return;
	};
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::profiler::ProfilerView>(block)
	{
		let why = profile::Error::Unreadable(format!("{}: {error}", read.path.display()));
		view.error = Some((read.path, why));
	}
}

/// The profile block's stage registration: its views sync together while one
/// is mounted, sharing the window's reads and tick ([`Profiles`]).
pub(in crate::view) static FACTORY: super::block::Factory = super::block::Factory {
	accepts: |_, pane| pane.profile().is_some(),
	prepare: None,
	mount:   |mut cx| {
		cx.chrome(Icon::Flame, "profile");
		let block = cx.pane.profile().expect("a profile block");
		Box::new(mount(cx.ui, cx.slots.body, cx.pane.id, block))
	},
	sync:    None,
	detach:  None,
	focus:   Some(|app, id| {
		super::block::take_keys(app, id, ProfilerView::holds_focus, ProfilerView::focus);
	}),
	fit:     None,
	head:    None,
	phone:   None,
};

/// Brings every profile block's view up to date with its block, the
/// window's recordings and what was read.
pub(in crate::view) fn sync_provider(app: &mut Tern) {
	let owner = app.stage.root();
	let zoom = super::zoom::factor(app);
	let Tern { ui, stage, profiles, session, .. } = app;
	let mut views = stage.registered_views_mut::<ProfilerView>().peekable();
	if views.peek().is_none() {
		if let Some(timer) = profiles.timer.take() {
			ui.cancel_timer_for(owner, timer);
		}
		return;
	}
	let _span = tracing::trace_span!("profiler_sync").entered();
	let mut ticking = false;
	// Only starting a file read needs the whole window. Borrow mounted
	// views and blocks directly; queue just the reads that need starting.
	let mut reads = Vec::new();
	for view in views {
		let id = view.id;
		let Some(block) = session.pane(id).and_then(Pane::profile) else {
			continue;
		};
		if let Take::Recording { since, hosted: true, .. } = block.take {
			follow(session, profiles, id, since);
		}
		let recorded = matches!(block.take, Take::Recorded { .. });
		let stale = |path: &PathBuf| !recorded || *path != block.path;
		if view.source.as_ref().is_some_and(stale)
			|| view.error.as_ref().is_some_and(|(path, _)| stale(path))
		{
			view.clear_profile();
		}
		if profiles.reads.get(&id).is_some_and(|r| stale(&r.path)) {
			profiles.reads.remove(&id);
		}
		view.show = show_of(session, profiles, view, block, ui.now);
		if recorded && view.show == Show::Reading && !profiles.reads.contains_key(&id) {
			reads.push((id, FileRef { host: hosts::host_of(id), path: block.path.clone() }));
		}
		ticking |= matches!(view.show, Show::Sampling | Show::Elsewhere);
		sync_view(ui, view, block, profiles, zoom);
	}
	for (id, file) in reads {
		match super::file::read_profile(app, id, &file) {
			Some(ticket) => {
				let read = Read { ticket, path: file.path, parser: profile::Parser::new() };
				app.profiles.reads.insert(id, read);
			},
			None => ticking = true,
		}
	}
	if ticking {
		app.profiles.timer.get_or_insert_with(|| {
			app.ui.after_for(owner, TICK_MS, |doc| {
				// The provider patches its own panes: no full presentation.
				super::defer_tracked(doc, |app| {
					app.profiles.timer = None;
					sync_provider(app);
				});
			})
		});
	} else if let Some(timer) = app.profiles.timer.take() {
		app.ui.cancel_timer_for(owner, timer);
	}
}

/// Moves every recording session followed on `host` to its new connection
/// `client` ([`crate::view::reconnect`]).
pub(crate) fn reattach(app: &mut Tern, host: hosts::HostId, client: &Client) {
	for (&id, hosted) in &mut app.profiles.hosted {
		if hosts::host_of(id) == host {
			hosted.session.reattach(client);
		}
	}
}

/// Follows block `id`'s recording on its host (started at `since`): a
/// session watching it ([`reattach`] carries it over when the window
/// redials). Out of reach, what was heard stays; a host running
/// an older Tern is followed no more ([`show_of`] says so).
fn follow(session: &Session, profiles: &mut Profiles, id: u64, since: u64) {
	let host = hosts::host_of(id);
	let Some(client) = session.screen_client(host) else {
		return;
	};
	if !client.runs_profiles() {
		profiles.hosted.remove(&id);
		return;
	}
	let key = Key { block: id, since };
	match profiles.hosted.get_mut(&id) {
		Some(hosted) if hosted.key == key => {},
		_ => {
			tracing::debug!(host, block = id, "following a host's profile recording");
			let session = client.profile_session();
			session.watch(key);
			profiles.hosted.insert(id, Hosted::new(session, key));
		},
	}
}

/// What `view` should show of its block and the current recording.
fn show_of(
	session: &Session,
	profiles: &Profiles,
	view: &ProfilerView,
	block: &ProfileBlock,
	#[cfg_attr(wasm, allow(unused_variables, reason = "only local recordings use the UI clock"))]
	now: f64,
) -> Show {
	match &block.take {
		Take::Failed { title, detail } => Show::Failed(title.clone(), detail.clone()),
		Take::Recording { hosted: true, .. } => hosted_show(session, profiles, view.id),
		Take::Recording { since, secs, .. } => {
			#[cfg(native)]
			match profiles.live.state(view.id, now) {
				Some(live::Local::Sampling { .. }) => return Show::Sampling,
				Some(live::Local::Reading) => return Show::Reading,
				None => {},
			}
			let end = since.saturating_add(u64::from(*secs) * 1000 + STALE_MS);
			if now_ms() > end {
				Show::Interrupted(None)
			} else {
				Show::Elsewhere
			}
		},
		Take::Recorded { .. } => {
			if let Some((_, err)) = &view.error {
				return Show::Failed(err.title().to_owned(), err.detail().to_owned());
			}
			if view.profile.is_some() {
				Show::Ready
			} else {
				Show::Reading
			}
		},
	}
}

/// What block `id`'s view shows of the recording its host's daemon runs:
/// sampling (Stop and Cancel in every window) until the host says it reads,
/// interrupted when the host doesn't know it, the too-old state when the
/// host's Tern can't record.
fn hosted_show(session: &Session, profiles: &Profiles, id: u64) -> Show {
	let host = hosts::host_of(id);
	let name = || {
		session
			.host(host)
			.map_or_else(|| tr!("widgets.profiler.the_host").into_owned(), |h| h.name.clone())
	};
	if session
		.screen_client(host)
		.is_some_and(|c| !c.runs_profiles())
	{
		let old = super::hosts::too_old(&name(), &tr!("widgets.profiler.profile_its_processes_here"));
		return Show::Failed(old.title, old.detail);
	}
	match profiles.hosted.get(&id) {
		Some(hosted) if hosted.unknown => Show::Interrupted(Some(name())),
		Some(Hosted { progress: Some((Progress::Reading, _)), .. }) => Show::Reading,
		_ => Show::Sampling,
	}
}

/// Brings `view` up to date: the bar, the state card or the graph, the
/// sheet and the foot.
fn sync_view(
	ui: &mut Document,
	view: &mut ProfilerView,
	block: &ProfileBlock,
	profiles: &Profiles,
	zoom: f32,
) {
	let dial = match view.show {
		Show::Sampling | Show::Elsewhere => dial_props(ui.now, view, block, profiles),
		Show::Ready => {
			// Zooms and reveals before the first paint scroll against the
			// laid-out size.
			let size = ui.client_size(view.canvas(ui));
			if size.w > 0.0 && size.h > 0.0 {
				view.flame.borrow_mut().size = size;
			}
			let shape = Shape {
				thread:    view.thread,
				hide_idle: !block.show_idle,
				inverted:  block.inverted,
			};
			if view.shape != Some(shape) {
				build(ui, view, shape);
			}
			None
		},
		_ => None,
	};
	let (focus, selected) = {
		let flame = view.flame.borrow();
		(flame.focus, flame.selected)
	};
	let labels = Labels {
		locale: stencil_i18n::revision(),
		epoch: view.epoch,
		duration: match block.take {
			Take::Recorded { ms } => ms,
			_ => 0,
		},
		focus,
		selected,
		picked: view.picked,
		thread: view.thread,
	};
	let old = &ui
		.component_state::<ProfilerPane>(view.root)
		.expect("mounted profile pane")
		.props;
	let searching = !view.query.is_empty();
	let keymap = super::keymap::revision();
	if old.labels == labels
		&& old.keymap == keymap
		&& old.show == view.show
		&& old.zoom == zoom
		&& old.process == block.process
		&& old.pid == block.pid
		&& old.inverted == block.inverted
		&& old.show_idle == block.show_idle
		&& old.side_open == view.side_open
		&& old.sort == view.sort
		&& old.searching == searching
		&& old.dial == dial
	{
		return;
	}
	let (crumbs, crumb_nodes, hint) = crumbs(view, focus);
	let (facts, facts_title, count) = facts_of(view, block);
	let props = PaneProps {
		id: view.id,
		labels,
		keymap,
		zoom,
		process: block.process.clone(),
		pid: block.pid,
		inverted: block.inverted,
		show_idle: block.show_idle,
		side_open: view.side_open,
		show: view.show.clone(),
		dial,
		facts,
		facts_title,
		thread_name: view.root_name(),
		searching,
		count,
		crumbs,
		crumb_nodes,
		hint,
		foot: foot(view, selected),
		side_len: view.rows.len(),
		escapes: view.tree.is_some()
			&& (view.picked.is_some() || !view.query.is_empty() || focus != 0 || selected.is_some()),
		sort: view.sort,
		can_again: !hosts::on_this_machine(hosts::host_of(view.id)) || profile::SUPPORTED,
		phone: phone::head(view, block),
	};
	ui.patch_component::<ProfilerPane>(view.root, props);
}

/// Builds the tree and the function table of `view`'s profile in `shape`,
/// keeping the zoom and the selection where the same calls still are.
fn build(ui: &mut Document, view: &mut ProfilerView, shape: Shape) {
	let Some(profile) = view.profile.clone() else {
		return;
	};
	let _span = tracing::debug_span!("profile_build", stacks = profile.stacks.len()).entered();
	let same_way = view.shape.is_some_and(|s| s.inverted == shape.inverted) && view.tree.is_some();
	let (focus, selected) = match (&view.tree, same_way) {
		(Some(old), true) => {
			let f = view.flame.borrow();
			(old.labels(f.focus), f.selected.map(|s| old.labels(s)))
		},
		_ => (Vec::new(), None),
	};
	let tree = Rc::new(profile.tree(shape));
	let fresh = view.shape.is_none() && view.tree.is_none();
	view.shape = Some(shape);
	view.tree = Some(Rc::clone(&tree));
	view.functions = Rc::new(profile.functions(shape));
	{
		let mut flame = view.flame.borrow_mut();
		if flame.hover.is_some() {
			let tip = view.bindings(ui).tip;
			input::hide_tip(ui, tip);
		}
		flame.set(Rc::clone(&profile), Rc::clone(&tree), !same_way);
		if same_way {
			let found = |labels: &[Label]| {
				let at = tree.find(labels);
				(tree.labels(at) == labels).then_some(at)
			};
			let focus = found(&focus).unwrap_or(0);
			flame.selected = selected.as_deref().and_then(found);
			flame.zoom_to(focus, ui.now);
		}
	}
	if fresh {
		view.picked = None;
	}
	if view
		.picked
		.is_some_and(|p| !view.functions.iter().any(|f| f.frame == p))
	{
		view.picked = None;
	}
	arrange(ui, view);
	light(view);
	ui.mark_paint(view.canvas(ui));
}

/// Sorts and filters the sheet's rows and refills them.
fn arrange(ui: &mut Document, view: &mut ProfilerView) {
	let Some(profile) = &view.profile else {
		return;
	};
	view.rows = Rc::new(functions::arrange(profile, &view.functions, view.sort, &view.query));
	view.cursor = view
		.picked
		.and_then(|p| view.rows.iter().position(|&i| view.functions[i].frame == p));
	view.epoch += 1;
	refill(ui, view);
}

/// Pull model for the functions sheet's `<VirtualList>`.
struct FunctionRows {
	profile:   Rc<Profile>,
	functions: Rc<Vec<Function>>,
	rows:      Rc<Vec<usize>>,
	whole:     u64,
	picked:    Option<u32>,
	cursor:    Option<usize>,
	epoch:     u64,
}

impl FunctionRows {
	fn item(&self, index: usize) -> (u64, u64) {
		let at = self.rows[index];
		let f = self.functions[at];
		let picked = self.picked == Some(f.frame);
		let cursor = self.cursor == Some(index);
		(u64::from(f.frame), stencil_hash::hash((self.epoch, at, picked, cursor)))
	}

	fn row_class(&self, index: usize) -> String {
		let at = self.rows[index];
		let f = self.functions[at];
		let picked = self.picked == Some(f.frame);
		let cursor = self.cursor == Some(index);
		let idle = self.profile.frames[f.frame as usize].idle;
		let mut class = String::from("tree-row fl-row");
		if picked {
			class.push_str(" on");
		}
		if cursor {
			class.push_str(" cur");
		}
		if idle {
			class.push_str(" idle");
		}
		class
	}

	fn selected_attr(&self, index: usize) -> &'static str {
		let f = self.functions[self.rows[index]];
		if self.picked == Some(f.frame) {
			"true"
		} else {
			"false"
		}
	}

	fn title(&self, index: usize) -> &str {
		let f = self.functions[self.rows[index]];
		self.profile.frames[f.frame as usize].name.as_str()
	}

	#[expect(clippy::cast_possible_truncation, reason = "a percentage")]
	fn own_percent(&self, index: usize) -> f32 {
		let f = self.functions[self.rows[index]];
		functions::percent(f.own, self.whole) as f32
	}

	fn own_text(&self, index: usize) -> String {
		let f = self.functions[self.rows[index]];
		functions::share(f.own, self.whole)
	}

	fn total_text(&self, index: usize) -> String {
		let f = self.functions[self.rows[index]];
		functions::share(f.total, self.whole)
	}

	fn name(&self, index: usize) -> String {
		let f = self.functions[self.rows[index]];
		let name = &self.profile.frames[f.frame as usize].name;
		profile::compact(&profile::short(name)).into_owned()
	}

	fn from(&self, index: usize) -> &str {
		let f = self.functions[self.rows[index]];
		self.profile.module(f.frame).unwrap_or_default()
	}
}

/// Sets the sheet's row count and cursor pin and patches its `<VirtualList>`.
fn refill(ui: &mut Document, view: &mut ProfilerView) {
	let Some(profile) = view.profile.clone() else {
		return;
	};
	let data = FunctionRows {
		profile,
		functions: Rc::clone(&view.functions),
		rows: Rc::clone(&view.rows),
		whole: view.whole(),
		picked: view.picked,
		cursor: view.cursor,
		epoch: view.epoch,
	};
	let table = view.bindings(ui).table.body;
	ui!(patch ui, table =>
		<VirtualList selection={ItemSelection::Widget}
			rows={(0..data.rows.len()).map(|i| data.item(i))}
			estimate={|_, _| stencil_kit::TREE_ROW}>
			|index, _key| <div class={data.row_class(index)} role="row" part="row"
				aria-selected={data.selected_attr(index)}
				title={data.title(index)}>
				<span class="fl-c own" part="cell" role="gridcell" style:--p={Length::Percent(data.own_percent(index))}>
					<span part="bar" aria-hidden="true"/>
					{data.own_text(index)}
				</span>
				<span class="fl-c total" part="cell" role="gridcell">
					{data.total_text(index)}
				</span>
				<span class="lbl" part="label" role="gridcell">
					<span class="fl-fn" part="function">{data.name(index)}</span>
					<span class="fl-fm" part="module">{data.from(index)}</span>
				</span>
			</div>
		</VirtualList>
	);
	ui.pin_item(table, view.cursor);
}

/// Lights the frames the picked function or the search names; the rest of
/// the graph fades.
fn light(view: &mut ProfilerView) {
	let Some(profile) = &view.profile else {
		return;
	};
	let lit: Option<Vec<bool>> = if let Some(picked) = view.picked {
		let mut lit = vec![false; profile.frames.len()];
		lit[picked as usize] = true;
		Some(lit)
	} else if view.query.is_empty() {
		None
	} else {
		Some(
			profile
				.frames
				.iter()
				.map(|f| f.name.to_lowercase().contains(&view.query))
				.collect(),
		)
	};
	view.matched = match (&view.tree, &lit) {
		(Some(tree), Some(lit)) if !view.query.is_empty() => lit_samples(tree, lit),
		_ => 0,
	};
	view.flame.borrow_mut().lit = lit.map(Rc::new);
}

/// The samples under the topmost nodes `lit` lights.
fn lit_samples(tree: &Tree, lit: &[bool]) -> u64 {
	let mut sum = 0;
	let mut stack = vec![0u32];
	while let Some(at) = stack.pop() {
		let node = &tree.nodes[at as usize];
		if let Label::Frame(f) = node.label
			&& lit.get(f as usize).copied().unwrap_or(false)
		{
			sum += node.total;
			continue;
		}
		stack.extend(node.children.iter().copied());
	}
	sum
}

/// The bar's facts (`facts`, `title`) and search count.
fn facts_of(view: &ProfilerView, block: &ProfileBlock) -> (String, String, String) {
	let (Some(profile), Some(tree)) = (&view.profile, &view.tree) else {
		return (String::new(), String::new(), String::new());
	};
	let weight = functions::weight(tree.nodes[0].total, profile.meta.time_weighted);
	let mut facts = vec![if profile.meta.time_weighted {
		tr!("widgets.profiler.sampled", weight = stencil_i18n::Arg::display(&weight))
	} else {
		tr!("widgets.profiler.samples", weight = stencil_i18n::Arg::display(&weight))
	}];
	let ms = match block.take {
		Take::Recorded { ms } if ms > 0 => ms,
		_ => profile.meta.duration_ms,
	};
	if ms > 0 {
		#[expect(clippy::cast_precision_loss, reason = "seconds to one decimal")]
		let secs = ms as f64 / 1000.0;
		facts.push(tr!("widgets.profiler.s", secs = format!("{:.1}", secs)));
	}
	let every = profile.meta.interval_us;
	if every > 0 {
		facts.push(if every.is_multiple_of(1000) {
			tr!("widgets.profiler.every_ms_2", value = stencil_i18n::Arg::display(&(every / 1000)))
		} else {
			#[expect(clippy::cast_precision_loss, reason = "a sampling interval")]
			let ms = every as f64 / 1000.0;
			tr!("widgets.profiler.every_ms", ms = format!("{:.2}", ms))
		});
	}
	if tree.hidden > 0 {
		facts.push(tr!(
			"widgets.profiler.idle_hidden",
			value = stencil_i18n::Arg::display(
				&(functions::share(tree.hidden, tree.hidden + tree.nodes[0].total))
			),
		));
	}
	let title = profile
		.meta
		.path
		.clone()
		.unwrap_or_else(|| profile.meta.process.clone());
	let count = if view.query.is_empty() {
		String::new()
	} else {
		functions::share(view.matched, tree.nodes[0].total)
	};
	(facts.join(" · "), title, count)
}

/// The zoom's breadcrumbs and the call each item targets.
fn crumbs(
	view: &ProfilerView,
	focus: u32,
) -> (Vec<stencil_kit::Breadcrumb>, Vec<u32>, Cow<'static, str>) {
	let path = view
		.tree
		.as_ref()
		.map_or_else(Vec::new, |tree| tree.path(focus));
	let items = path
		.iter()
		.map(|&node| stencil_kit::Breadcrumb {
			label:      if node == 0 {
				view.root_name()
			} else {
				profile::compact(&profile::short(&view.label(node))).into_owned()
			},
			selectable: true,
			current:    node == focus,
			arrive:     false,
		})
		.collect();
	let hint = if focus == 0 {
		tr!("widgets.profiler.click_a_box_to_select_it_double_click_to_zoom")
	} else {
		tr!("widgets.profiler.esc_zooms_out_0_shows_everything")
	};
	(items, path, hint)
}

/// The selected box's details: its function, binary and shares.
fn foot(view: &ProfilerView, selected: Option<u32>) -> Option<FootProps> {
	let (profile, tree) = (view.profile.as_ref()?, view.tree.as_ref()?);
	let selected = selected?;
	let node = tree.nodes.get(selected as usize)?;
	let whole = tree.nodes[0].total;
	let name = view.label(selected);
	let from = match node.label {
		Label::Frame(f) => profile.module(f).unwrap_or("").to_owned(),
		Label::Thread(_) => tr!("widgets.profiler.thread").into_owned(),
		Label::Root => String::new(),
	};
	let total = functions::share(node.total, whole);
	let weight = functions::weight(node.total, profile.meta.time_weighted);
	let mut facts = vec![
		tr!(
			"widgets.profiler.total_2",
			value1 = stencil_i18n::Arg::display(&total),
			value2 = stencil_i18n::Arg::display(&weight),
		),
		tr!(
			"widgets.profiler.self_2",
			value1 = stencil_i18n::Arg::display(&(functions::share(node.own, whole))),
			value2 =
				stencil_i18n::Arg::display(&(functions::weight(node.own, profile.meta.time_weighted))),
		),
	];
	if let Label::Frame(f) = node.label {
		let calls = tree
			.nodes
			.iter()
			.filter(|n| n.label == Label::Frame(f))
			.count();
		if calls > 1
			&& let Some(func) = view.functions.iter().find(|x| x.frame == f)
		{
			facts.push(tr!(
				"widgets.profiler.in_places",
				value = stencil_i18n::Arg::display(&(functions::share(func.total, whole))),
				calls = stencil_i18n::Arg::display(&calls),
			));
		}
	}
	let aria = tr!(
		"widgets.profiler.flame_graph_selected",
		value1 = stencil_i18n::Arg::display(&(profile::short(&name))),
		value2 = stencil_i18n::Arg::display(&total),
	);
	let share = tr!(
		"widgets.profiler_phone.of_total",
		value1 = stencil_i18n::Arg::display(&total),
		value2 = stencil_i18n::Arg::display(&weight),
	);
	Some(FootProps { node: selected, from, name, facts: facts.join("   "), share, aria })
}

/// `ms` as a clock (`0:07`, `1:20`).
fn clock(ms: u64) -> String {
	let secs = ms / 1000;
	format!("{}:{:02}", secs / 60, secs % 60)
}

/// The recording dial's view model: the time sampled and the ring's progress.
fn dial_props(
	now: f64,
	view: &ProfilerView,
	block: &ProfileBlock,
	profiles: &Profiles,
) -> Option<DialProps> {
	let Take::Recording { since, secs, hosted } = block.take else {
		return None;
	};
	let cap = u64::from(secs) * 1000;
	let (ms, stopping) = if hosted {
		// The host's time sampled, run on by this window's clock since it
		// came: no clock across machines.
		match profiles.hosted.get(&view.id).and_then(|h| h.progress) {
			Some((Progress::Sampling { elapsed_ms, stopping }, at)) => {
				#[expect(
					clippy::cast_possible_truncation,
					clippy::cast_sign_loss,
					reason = "a non-negative span of ms"
				)]
				let since_heard = (now - at).max(0.0) as u64;
				(elapsed_ms.saturating_add(since_heard), stopping)
			},
			_ => (0, false),
		}
	} else {
		sampled_here(profiles, view.id, now)
			.unwrap_or_else(|| (now_ms().saturating_sub(since), false))
	};
	let ms = ms.min(cap);
	#[expect(clippy::cast_precision_loss, reason = "a share of the dial")]
	let done = ms as f32 / cap.max(1) as f32;
	let sub = if stopping {
		tr!("widgets.profiler.stopping").into_owned()
	} else if view.show == Show::Elsewhere {
		tr!("widgets.profiler.another_window_is_recording_it").into_owned()
	} else {
		tr!(
			"widgets.profiler.pid_every_thread_every_1_ms",
			value = stencil_i18n::Arg::display(&block.pid),
		)
	};
	Some(DialProps {
		clock: clock(ms),
		dashoffset: format!("{:.2}", RING * (1.0 - done)),
		sub,
		seconds: secs,
		process: block.process.clone(),
		here: view.show == Show::Sampling,
	})
}

/// The time block `id`'s recording in this window sampled (ms) and whether
/// it stops, while it samples.
#[cfg(native)]
fn sampled_here(profiles: &Profiles, id: u64, now: f64) -> Option<(u64, bool)> {
	match profiles.live.state(id, now) {
		Some(live::Local::Sampling { elapsed, stopping }) => {
			Some((u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX), stopping))
		},
		_ => None,
	}
}

/// Nothing samples in a browser tab's window.
#[cfg(wasm)]
const fn sampled_here(_profiles: &Profiles, _id: u64, _now: f64) -> Option<(u64, bool)> {
	None
}

/// Moves absolutely positioned `node` to (`left`, `top`) window px from its
/// containing block (written over its zoom).
fn place_doc(doc: &mut Document, node: NodeId, left: f32, top: f32) {
	let z = doc.zoom_of(node).at_least(0.01);
	doc.style(node)
		.set(P::Left, Length::Px(z.local(left)))
		.set(P::Top, Length::Px(z.local(top)));
}

/// Gives the focused profile block's search keyboard focus (⌘F); whether
/// one was focused.
pub fn focus_filter(app: &mut Tern) -> bool {
	let Some(id) = app.session.focus_id().filter(|_| focused(app)) else {
		return false;
	};
	let Some(view) = app.stage.registered::<ProfilerView>(id) else {
		return false;
	};
	app.ui.focus(view.bindings(&app.ui).field.input);
	true
}

/// Copies the selected box's function name in block `id`; false when it
/// has none selected or the search holds the keys.
pub fn copy(app: &mut Tern, id: u64) -> bool {
	let Some(view) = app
		.stage
		.registered::<crate::view::profiler::ProfilerView>(id)
	else {
		return false;
	};
	if app.ui.focused() == Some(view.bindings(&app.ui).field.input) {
		return false;
	}
	let Some(selected) = view.flame.borrow().selected else {
		return false;
	};
	let name = view.label(selected);
	if name.is_empty() {
		return false;
	}
	app.ui.copy(name);
	true
}

/// Reads the current profile's function sheet, including its unloaded state.
pub fn read(app: &Tern, id: u64, caps: &super::read::Caps) -> serde_json::Value {
	use serde_json::json;
	let Some(v) = app
		.stage
		.registered::<crate::view::profiler::ProfilerView>(id)
	else {
		return json!({ "show": "blank", "functions": [] });
	};
	let block = app.session.pane(id).and_then(Pane::profile);
	let flame = v.flame.borrow();
	let from = caps.from.unwrap_or(1).saturating_sub(1).min(v.rows.len());
	let functions: Vec<_> = v
		.rows
		.iter()
		.skip(from)
		.take(caps.rows)
		.filter_map(|&at| {
			let f = v.functions.get(at)?;
			let name = v
				.profile
				.as_ref()?
				.frames
				.get(f.frame as usize)?
				.name
				.as_str();
			Some(json!({
				"name": super::read::prefix(name, caps.chars), "self": f.own, "total": f.total,
				"name_clipped": super::read::prefix(name, caps.chars).len() < name.len(),
			}))
		})
		.collect();
	json!({
		"process": block.map(|b| super::read::prefix(&b.process, caps.chars)),
		"pid": block.map(|b| b.pid),
		"take": block.map(|b| &b.take), "samples": v.whole(),
		"weight_unit": if v.profile.as_ref().is_some_and(|p| p.meta.time_weighted) { "microseconds" } else { "samples" },
		"show": match &v.show {
			Show::Blank => "blank", Show::Sampling => "sampling", Show::Reading => "reading",
			Show::Elsewhere => "elsewhere", Show::Interrupted(_) => "interrupted",
			Show::Failed(..) => "failed", Show::Ready => "ready",
		},
		"error": match &v.show {
			Show::Failed(title, detail) => Some(json!({
				"title": super::read::prefix(title, caps.chars),
				"detail": super::read::prefix(detail, caps.chars),
			})),
			_ => None,
		},
		"focus": (flame.focus != 0).then(|| v.label(flame.focus)),
		"thread": v.thread.and_then(|t| v.profile.as_ref()?.threads.get(t as usize)),
		"query": super::read::prefix(&v.query, caps.chars),
		"functions": functions, "first": from + 1,
		"total": v.rows.len(), "more": v.rows.len().saturating_sub(from + functions.len()),
	})
}

/// Every profile block's view for `state.profile_blocks[]`: what it shows,
/// the tree's size, zoom, selection, search and the sheet.
pub fn state(app: &Tern) -> serde_json::Value {
	let blocks: Vec<serde_json::Value> = app
		.stage
		.registered_views::<crate::view::profiler::ProfilerView>()
		.map(|v| {
			let block = app.session.pane(v.id).and_then(Pane::profile);
			let f = v.flame.borrow();
			let name = |node: Option<u32>| node.map(|n| v.label(n));
			let show = match &v.show {
				Show::Blank => "blank",
				Show::Sampling => "sampling",
				Show::Reading => "reading",
				Show::Elsewhere => "elsewhere",
				Show::Interrupted(_) => "interrupted",
				Show::Failed(..) => "failed",
				Show::Ready => "ready",
			};
			serde_json::json!({
				"id": v.id,
				"process": block.map(|b| b.process.clone()),
				"pid": block.map(|b| b.pid),
				"show": show,
				"inverted": block.is_some_and(|b| b.inverted),
				"show_idle": block.is_some_and(|b| b.show_idle),
				"samples": v.whole(),
				"weight_unit": if v.profile.as_ref().is_some_and(|p| p.meta.time_weighted) { "microseconds" } else { "samples" },
				"hidden": v.tree.as_ref().map(|t| t.hidden),
				"nodes": v.tree.as_ref().map(|t| t.nodes.len()),
				"depth": v.tree.as_ref().map(|t| t.depth),
				"threads": v.profile.as_ref().map(|p| p.threads.len()),
				"thread": v.thread.and_then(|t| v.profile.as_ref().map(|p| p.threads[t as usize].clone())),
				"span": f.shown(),
				"focus": (f.focus != 0).then(|| v.label(f.focus)),
				"selected": name(f.selected),
				"picked": v.picked.and_then(|p| v.profile.as_ref().map(|pr| pr.frames[p as usize].name.clone())),
				"query": v.query,
				"functions": v.rows.len(),
				"sort": v.sort.to_string(),
				"side": v.side_open,
			})
		})
		.collect();
	serde_json::json!({ "blocks": blocks })
}

/// The phone's levels above where block `id` is
/// ([`super::phone_nav`]), root first; empty at its root.
pub fn phone_crumbs(app: &Tern, id: u64) -> Vec<super::phone_nav::Crumb> {
	phone::crumbs(app, id)
}

/// Goes up `levels` of block `id`'s [`phone_crumbs`].
pub fn phone_pop(app: &mut Tern, id: u64, levels: usize) {
	if levels > 0 {
		phone::pop(app, id, levels);
	}
}
