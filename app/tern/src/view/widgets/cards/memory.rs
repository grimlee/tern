//! The Memory widget's card: how much of the meters' host's memory is in use,
//! what holds it and who. For a remote host every figure and app is that
//! host's (its daemon samples the processes).
//!
//! - The headline is the used memory against the installed (`25.9 GB of 36 GB`)
//!   and what is left; the head says the memory pressure where the OS tells it
//!   (macOS), the one figure that says whether memory is short.
//! - A segmented bar splits physical memory the way Activity Monitor does (app,
//!   wired, compressed, cached files; free is the empty track), with a legend
//!   of the amounts; elsewhere it is used against free.
//! - The last [`SPAN`] samples of the used share as a graph, its peak, and swap
//!   in use.
//! - The apps holding the most memory: processes summed per app bundle
//!   (Chrome's helpers count as Chrome) or per name, from a
//!   [`super::super::feeds::ProcFeed`] the card runs while it shows, waking the
//!   window ([`super::super::feeds::Feeds::wake`]) after each sample. Fixed
//!   data stands in for scenarios.
//! - Task manager opens a task-manager block sorted by memory.
//!
//! The meter history and the process totals arrive independently. Retain the
//! graph across process samples and the app rows across meter samples.

#[cfg(desktop)]
use std::collections::HashMap;
use std::rc::Rc;

use stencil_i18n::tr;
use stencil_math::{DSize, DVec2};
#[cfg(desktop)]
use stencil_procs::Proc;
use stencil_procs::{MemoryParts, Pressure};
use stencil_ui::{Document, NodeId, ui};
use tern_icons::Icon;

use super::{super::draw::SPAN, Card};
use crate::{
	session::procs::Column,
	view::{
		Tern,
		widgets::{
			draw::Face,
			face::{self, Cx},
		},
	},
	widgets::{Builtin, Style},
};

/// How many apps the card lists.
#[cfg(desktop)]
const TOP: usize = 5;
/// Seconds between the bar's samples (`feeds::EVERY`), for the graph's span.
const EVERY_S: usize = 2;
/// The graph's drawing box (px): the card's width less its padding.
const SPARK: DSize = DSize::new(296.0, 32.0);
/// The least share of installed memory the graph spans, top to bottom.
const SPARK_RANGE: f32 = 0.2;
/// Bytes in a GB, as the bar counts them.
const GB: u64 = 1 << 30;

/// The Memory widget's card.
pub fn card() -> Box<dyn Card> {
	Box::new(MemoryCard::default())
}

#[derive(Default)]
struct MemoryCard {
	now:     Option<Memory>,
	series:  Rc<[f32]>,
	apps:    Option<Rc<Apps>>,
	#[cfg(desktop)]
	monitor: Option<super::super::feeds::ProcFeed>,
	/// Process sample the app totals came from.
	#[cfg(desktop)]
	seq:     u64,
}

/// Memory figures from the meter's newest reading and its history.
#[derive(Clone, Copy, PartialEq)]
struct Memory {
	pressure: Option<Pressure>,
	used:     u64,
	total:    u64,
	parts:    Option<MemoryParts>,
	swap:     (u64, u64),
	level:    Option<&'static str>,
	peak:     u64,
}

/// The apps holding the most memory.
#[derive(PartialEq)]
enum Apps {
	/// The first process sample hasn't landed.
	#[cfg_attr(not(desktop), expect(dead_code, reason = "only the desktop sampler measures"))]
	Waiting,
	/// No processes to read (this platform, or the host's out of reach).
	Off,
	/// The biggest [`TOP`], and how many processes there are.
	Top(Vec<App>, usize),
}

/// One app: its processes' memory summed.
#[derive(Clone, Debug, PartialEq, Eq)]
struct App {
	/// Its bundle's or process's name.
	name:  String,
	/// How many processes it runs.
	count: usize,
	/// Their resident memory (`4.6 GB`).
	value: String,
	/// Its share of the biggest app's, in tenths of a percent.
	share: u16,
}

impl Card for MemoryCard {
	fn read(&mut self, cx: &Cx<'_>) -> bool {
		let feeds = &cx.app.widgets.feeds;
		let mut changed = self.series.iter().copied().ne(
			feeds
				.vitals
				.iter()
				.map(|v| share(v.memory_used, v.memory_total)),
		);
		let level = if changed {
			let (series, level) = match face::builtin(cx, Builtin::Memory, Style::Bar) {
				Face::Meter(m, _) => (m.series, m.level),
				_ => (Vec::new(), None),
			};
			self.series = series.into();
			level
		} else {
			self.now.and_then(|m| m.level)
		};
		let now = feeds.latest().map(|v| Memory {
			pressure: v.pressure,
			used: v.memory_used,
			total: v.memory_total,
			parts: v.memory_parts,
			swap: (v.swap_used, v.swap_total),
			level,
			peak: feeds
				.vitals
				.iter()
				.map(|s| s.memory_used)
				.max()
				.unwrap_or(v.memory_used),
		});
		changed |= self.now != now;
		self.now = now;
		let apps = if feeds.fixed() {
			#[cfg(desktop)]
			{
				self.monitor = None;
			}
			Some(fixture())
		} else {
			self.apps(cx)
		};
		if let Some(apps) = apps
			&& self.apps.as_deref() != Some(&apps)
		{
			self.apps = Some(Rc::new(apps));
			changed = true;
		}
		changed
	}

	fn paint(&mut self, doc: &mut Document, body: NodeId) {
		let pressure = self.now.and_then(|m| m.pressure).map(|p| match p {
			Pressure::Normal => ("normal", tr!("widgets.cards_memory.normal")),
			Pressure::Elevated => ("elevated", tr!("widgets.cards_memory.elevated")),
			Pressure::Critical => ("critical", tr!("widgets.cards_memory.critical")),
		});
		ui!(patch doc, body =>
			<div>
				<div class="wgc-head">
					<span class="wgc-ico" aria-hidden="true"><i:{Builtin::Memory.icon()}/></span>
					<span class="wgc-title">{tr!("widgets.cards_memory.memory")}</span>
					if let Some((attr, word)) = pressure {
						<span class="wgc-memory-press" data-p={attr} title={tr!(
							"widgets.cards_memory.memory_pressure",
							value = stencil_i18n::Arg::display(&(word.to_lowercase())),
						)}>
							<span class="wgc-memory-dot" aria-hidden="true"/>
							<span>{word}</span>
						</span>
					}
				</div>
				if let Some(m) = self.now {
					<div class="wgc-memory-main">
						{|doc, parent| hero(doc, parent, m)}
						<div class="wgc-memory-split" data-level={m.level} memo={(m.used, m.total, m.parts, m.level)}>
							<div class="wgc-memory-bar" aria-hidden="true">
								for (part, start, end) in segments(m), key = part {
									<span class="wgc-memory-seg" data-part={part} style:--a={start} style:--b={end}/>
								}
							</div>
							<div class="wgc-memory-keys">
								for (part, bytes) in parts(m), key = part {
									<div class="wgc-memory-key">
										<span class="wgc-memory-swatch" aria-hidden="true" data-part={part}/>
										<span class="wgc-memory-label">{label(part)}</span>
										<span class="wgc-memory-value">{size(bytes)}</span>
									</div>
								}
							</div>
						</div>
						<div class="wgc-sec">
							<div class="wgc-sh">
								<span>{tr!("widgets.cards_memory.last_s", value = stencil_i18n::Arg::display(&(self.series.len() * EVERY_S)))}</span>
								<span class="wgc-memory-peak">{tr!("widgets.cards_memory.peak", value = stencil_i18n::Arg::display(&(size(m.peak))))}</span>
							</div>
							{|doc, parent| spark(doc, parent, &self.series, m.level)}
							<div class="wgc-row" memo={m.swap}>
								<span class="wgc-k">{tr!("widgets.cards_memory.swap_used")}</span>
								<span class="wgc-v">{if m.swap.1 == 0 {
									tr!("widgets.cards_memory.not_in_use").into_owned()
								} else {
									tr!(
										"widgets.cards_memory.of",
										value1 = stencil_i18n::Arg::display(&(size(m.swap.0))),
										value2 = stencil_i18n::Arg::display(&(round(m.swap.1))),
									)
								}}</span>
							</div>
						</div>
						if let Some(apps) = &self.apps && !matches!(**apps, Apps::Off) {
							<div class="wgc-sec wgc-memory-apps" memo={Rc::clone(apps)}>
								<div class="wgc-sh">
									<span>{tr!("widgets.cards_memory.top_apps")}</span>
									<span class="wgc-memory-procs">
										if let Apps::Top(_, procs) = &**apps {
											{tr!("widgets.cards_memory.processes", procs = stencil_i18n::Arg::display(procs))}
										}
									</span>
								</div>
								if let Apps::Top(list, _) = &**apps {
									for app in list, key = app.name.clone() {
										<div class="wgc-row wgc-memory-app" title={app.title()}>
											<span class="wgc-memory-name">{&app.name}</span>
											<span class="wgc-memory-count">
												if app.count > 1 {
													{format!("×{}", app.count)}
												}
											</span>
											<span class="wgc-memory-gauge" aria-hidden="true">
												<span class="wgc-memory-fill" style:--v={f32::from(app.share.max(40)) / 1000.0}/>
											</span>
											<span class="wgc-v">{&app.value}</span>
										</div>
									}
								} else {
									<div class="wgc-row"><span class="wgc-k">{tr!("widgets.cards_memory.reading_processes")}</span></div>
								}
							</div>
						}
						<div class="wgc-foot">
							<span class="wgc-hint">{tr!("widgets.cards_memory.updated_every_2_s")}</span>
							if stencil_procs::SUPPORTED {
								<button class="wgc-btn" title={tr!("widgets.cards_memory.open_a_task_manager_sorted_by_memory")}
									on:click={|doc, ev| { ev.stop(); crate::view::defer(doc, task_manager); }}>
									<i:activity/><span>{tr!("widgets.cards_memory.task_manager")}</span>
								</button>
							}
						</div>
					</div>
				} else {
					<div class="wgc-empty">{tr!("widgets.cards_memory.waiting_for_the_first_reading")}</div>
				}
			</div>
		);
	}
}

impl MemoryCard {
	/// The apps from the process sampler, starting it on the first call;
	/// summed again only when a new sample landed.
	#[cfg(desktop)]
	fn apps(&mut self, cx: &Cx<'_>) -> Option<Apps> {
		use super::super::feeds::ProcFeed;
		if self.monitor.as_ref().is_none_or(|m| !m.follows(cx.app)) {
			self.seq = 0;
			self.monitor = ProcFeed::start(cx.app, std::time::Duration::from_secs(EVERY_S as u64));
		}
		let Some(monitor) = &self.monitor else {
			return Some(Apps::Off);
		};
		match monitor.latest() {
			Some(snap) if snap.seq != self.seq => {
				self.seq = snap.seq;
				Some(top(&snap.procs))
			},
			Some(_) => None,
			None => Some(Apps::Waiting),
		}
	}

	/// This platform samples no processes.
	#[cfg(not(desktop))]
	#[expect(
		clippy::unused_self,
		clippy::needless_pass_by_ref_mut,
		clippy::missing_const_for_fn,
		reason = "the desktop sampler's signature"
	)]
	fn apps(&mut self, _: &Cx<'_>) -> Option<Apps> {
		Some(Apps::Off)
	}
}

impl App {
	fn title(&self) -> String {
		let procs = if self.count == 1 {
			"process"
		} else {
			"processes"
		};
		tr!(
			"widgets.cards_memory.in",
			value1 = stencil_i18n::Arg::display(&self.name),
			value2 = stencil_i18n::Arg::display(&self.value),
			value3 = stencil_i18n::Arg::display(&self.count),
			procs = stencil_i18n::Arg::display(&procs),
		)
	}
}

fn hero(doc: &mut Document, parent: NodeId, m: Memory) -> NodeId {
	let (num, unit) = split(m.used);
	ui!(retain doc, parent =>
		<div class="wgc-hero">
			<span class="wgc-num">{num}</span>
			<span class="wgc-unit">{tr!(
				"widgets.cards_memory.of_2",
				unit = stencil_i18n::Arg::display(&unit),
				value = stencil_i18n::Arg::display(&(round(m.total))),
			)}</span>
			<span class="wgc-cap">{tr!(
				"widgets.cards_memory.available",
				value = stencil_i18n::Arg::display(&(size(m.total.saturating_sub(m.used)))),
			)}</span>
		</div>
	)
}

fn parts(m: Memory) -> impl Iterator<Item = (&'static str, u64)> {
	let parts = match m.parts {
		Some(p) => [
			Some(("app", p.app)),
			Some(("wired", p.wired)),
			Some(("compressed", p.compressed)),
			Some(("cached", p.cached)),
		],
		None => [Some(("used", m.used)), Some(("free", m.total.saturating_sub(m.used))), None, None],
	};
	parts.into_iter().flatten()
}

fn label(part: &'static str) -> std::borrow::Cow<'static, str> {
	match part {
		"app" => tr!("widgets.cards_memory.app"),
		"wired" => tr!("widgets.cards_memory.wired"),
		"compressed" => tr!("widgets.cards_memory.compressed"),
		"cached" => tr!("widgets.cards_memory.cached_files"),
		"used" => tr!("widgets.cards_memory.used"),
		_ => tr!("widgets.disk.free"),
	}
}

/// Each segment spans the bar; the clip tracks its share without relayout.
fn segments(m: Memory) -> impl Iterator<Item = (&'static str, f32, f32)> {
	parts(m)
		.filter(|(part, _)| *part != "free")
		.scan(0.0_f32, move |at, (part, bytes)| {
			let start = *at;
			*at = (start + f32::from(permille(bytes, m.total)) / 1000.0).min(1.0);
			Some((part, start, *at))
		})
}

/// Closes the card and opens a task-manager block sorted by memory.
fn task_manager(app: &mut Tern) {
	super::close(app);
	let id = app.session.new_procs();
	app.session.sort_procs(id, Column::Memory);
	app.render();
}

/// The graph's line and area paths for `series` (0–1, oldest first), its
/// newest sample on the right edge, [`SPAN`] samples across. The scale
/// fits the samples with some air, at least [`SPARK_RANGE`] tall, so a
/// slow climb shows.
fn spark(
	doc: &mut Document,
	parent: NodeId,
	series: &Rc<[f32]>,
	level: Option<&'static str>,
) -> NodeId {
	let root = ui!(retain doc, parent =>
		<svg class="wgc-spark wgc-memory-spark" viewBox={format!("0 0 {} {}", SPARK.w, SPARK.h)}
			preserveAspectRatio="none" aria-hidden="true" data-level={level}/>
	);
	struct Paths;
	doc.memo::<Paths, _>(root, Rc::clone(series), |doc, root| {
		let (line, area) = paths(series);
		ui!(patch doc, root =>
			<svg>
				<path d={area} fill="currentColor" fill-opacity="0.1" stroke="none"/>
				<path d={line} fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"/>
			</svg>
		);
	});
	root
}

fn paths(series: &[f32]) -> (String, String) {
	let DSize { w, h } = SPARK;
	let n = series.len().min(SPAN);
	let shown = &series[series.len() - n..];
	let (lo, hi) = scale(shown);
	let points: Vec<_> = shown
		.iter()
		.enumerate()
		.map(|(i, &share)| {
			let x = stencil_kit::meter::at(SPAN - n + i, SPAN);
			let v = ((share - lo) / (hi - lo)).clamp(0.0, 1.0);
			let y = (1.0 + f64::from(v) * (h - 2.0)) / h;
			Some(DVec2::new(x, y))
		})
		.collect();
	stencil_kit::meter::paths(&points, w, h, h)
}

/// The graph's scale (lowest and highest share) for `shares`: theirs with
/// a little air, widened about their middle to [`SPARK_RANGE`] and kept in
/// 0–1.
fn scale(shares: &[f32]) -> (f32, f32) {
	let min = shares.iter().copied().fold(1.0_f32, f32::min);
	let max = shares.iter().copied().fold(0.0_f32, f32::max);
	if min > max {
		return (0.0, 1.0);
	}
	let (mut lo, mut hi) = (min - 0.02, max + 0.02);
	if hi - lo < SPARK_RANGE {
		let mid = f32::midpoint(lo, hi);
		(lo, hi) = (mid - SPARK_RANGE / 2.0, mid + SPARK_RANGE / 2.0);
	}
	if lo < 0.0 {
		(lo, hi) = (0.0, hi - lo);
	}
	if hi > 1.0 {
		(lo, hi) = ((lo - (hi - 1.0)).max(0.0), 1.0);
	}
	(lo, hi)
}

/// The [`TOP`] apps by memory among `procs`.
#[cfg(desktop)]
fn top(procs: &[Proc]) -> Apps {
	let mut by: HashMap<&str, (usize, u64)> = HashMap::new();
	for p in procs {
		let entry = by.entry(app_name(p)).or_default();
		entry.0 += 1;
		entry.1 += p.memory;
	}
	let mut apps: Vec<(&str, usize, u64)> = by.into_iter().map(|(n, (c, b))| (n, c, b)).collect();
	apps.sort_unstable_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(b.0)));
	apps.truncate(TOP);
	Apps::Top(listed(&apps), procs.len())
}

/// The rows for `apps` (name, processes, bytes; biggest first), each
/// gauge a share of the biggest's.
fn listed(apps: &[(&str, usize, u64)]) -> Vec<App> {
	let most = apps.first().map_or(0, |a| a.2);
	apps
		.iter()
		.map(|&(name, count, bytes)| App {
			name: name.to_owned(),
			count,
			value: size(bytes),
			share: permille(bytes, most),
		})
		.collect()
}

/// What app process `p` belongs to: the outermost app bundle its
/// executable lies in (`Google Chrome` for every Chrome helper), else its
/// name.
#[cfg(desktop)]
fn app_name(p: &Proc) -> &str {
	p.exe
		.as_deref()
		.and_then(|exe| {
			exe.components()
				.find_map(|c| c.as_os_str().to_str()?.strip_suffix(".app"))
		})
		.filter(|name| !name.is_empty())
		.unwrap_or(&p.name)
}

/// The apps scenarios show (`widgets fixture`).
fn fixture() -> Apps {
	const MB: u64 = 1 << 20;
	let apps = [
		("Google Chrome", 31, 4 * GB + 620 * MB),
		("Xcode", 4, 2 * GB + 910 * MB),
		("rust-analyzer", 1, GB + 230 * MB),
		("Tern", 3, 860 * MB),
		("Slack", 6, 640 * MB),
	];
	Apps::Top(listed(&apps), 612)
}

/// `part` of `whole` (0 without a whole).
#[expect(clippy::cast_precision_loss, reason = "a share to draw")]
fn share(part: u64, whole: u64) -> f32 {
	if whole == 0 {
		0.0
	} else {
		part as f32 / whole as f32
	}
}

/// `part` of `whole` in tenths of a percent (0–1000).
#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to 0–1000")]
fn permille(part: u64, whole: u64) -> u16 {
	(share(part, whole) * 1000.0).round().clamp(0.0, 1000.0) as u16
}

/// `bytes` as a number and its unit: GB to one decimal from 1 GB, whole
/// MB below (`25.9`, `GB`; `812`, `MB`).
#[expect(clippy::cast_precision_loss, reason = "sizes shown to one decimal")]
fn split(bytes: u64) -> (String, &'static str) {
	if bytes >= GB {
		(format!("{:.1}", bytes as f64 / GB as f64), "GB")
	} else {
		(format!("{}", bytes >> 20), "MB")
	}
}

/// `bytes` written out (`4.6 GB`, `860 MB`).
fn size(bytes: u64) -> String {
	let (num, unit) = split(bytes);
	format!("{num} {unit}")
}

/// `bytes` written out without a needless decimal (`36 GB`, `2.5 GB`).
fn round(bytes: u64) -> String {
	let text = size(bytes);
	match text.split_once(".0 ") {
		Some((whole, unit)) => format!("{whole} {unit}"),
		None => text,
	}
}

#[cfg(test)]
mod tests {
	use std::path::PathBuf;

	use super::{GB, app_name, round, size};

	#[test]
	fn memory_sizes_keep_one_decimal_from_a_gb_and_drop_a_whole_ones() {
		assert_eq!(size(25 * GB + GB * 9 / 10), "25.9 GB");
		assert_eq!(size(860 << 20), "860 MB");
		assert_eq!(round(36 * GB), "36 GB");
		assert_eq!(round(GB * 5 / 2), "2.5 GB");
	}

	#[test]
	fn memory_apps_sum_under_their_outermost_bundle() {
		let proc = |exe: Option<&str>, name: &str| stencil_procs::Proc {
			pid:        1,
			parent:     None,
			name:       name.to_owned(),
			exe:        exe.map(PathBuf::from),
			cwd:        None,
			cmd:        Vec::new(),
			user:       None,
			state:      stencil_procs::State::Running,
			cpu:        0.0,
			memory:     0,
			gpu:        None,
			gpu_memory: None,
			disk_read:  0,
			disk_write: 0,
			threads:    None,
			started:    0,
			born:       0,
		};
		let helper = proc(
			Some(
				"/Applications/Google Chrome.app/Contents/Frameworks/Google Chrome \
				 Framework.framework/Helpers/Google Chrome Helper \
				 (Renderer).app/Contents/MacOS/Google Chrome Helper (Renderer)",
			),
			"Google Chrome Helper (Renderer)",
		);
		assert_eq!(app_name(&helper), "Google Chrome");
		assert_eq!(app_name(&proc(Some("/usr/bin/node"), "node")), "node");
		assert_eq!(app_name(&proc(None, "kernel_task")), "kernel_task");
	}
}
