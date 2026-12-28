//! The CPU widget's card: how busy this machine's processor is and who keeps
//! it busy, which the widget's one figure can't say.
//!
//! - The head names the chip (`Apple M3 Pro`); the hero is the use now with the
//!   load average beside it, over the last [`SPAN`] samples as a graph the
//!   card's width (a dashed line at their average), its peak and average under
//!   it.
//! - Cores: one column per logical core, filled as it is busy, the chip's
//!   performance and efficiency cores counted (macOS) or its physical ones.
//! - Top processes: the [`TOP`] busiest, with their app icons, what they run
//!   (the first argument that isn't a flag: `build`, `vite.js`) and their share
//!   of one core, as process monitors print it.
//! - The foot: the machine's uptime and a button opening a task-manager block
//!   (the full table, to quit what runs away).
//!
//! The use and its history are the bar's meters' ([`super::super::feeds`]);
//! cores, processes and uptime come from a process sampler
//! on the meters' host ([`super::super::feeds::ProcFeed`]) the card runs only
//! while it shows, first a second apart (a process's share needs two
//! samples), then every two seconds. For a remote host everything comes from
//! it and the head names the host instead of this machine's chip. Under
//! `widgets fixture` it samples nothing and shows fixed data.
//!
//! DOM (`.wgc[data-widget=cpu]`): `.wgc-head` (`.wgc-cpu-chip`), `.wgc-hero`,
//! `.wgc-cpu-chart` (`svg.wgc-spark`, `.wgc-cpu-axis`),
//! `.wgc-sec.wgc-cpu-cores` (`.wgc-cpu-bars > .wgc-cpu-core > .wgc-cpu-cf`),
//! `.wgc-sec.wgc-cpu-top` (`.wgc-row.wgc-cpu-pr` rows), `.wgc-foot`
//! (`.wgc-hint.wgc-cpu-up`, `button.wgc-btn`). Styles: `styles/cards/cpu.css`.

use std::sync::LazyLock;
#[cfg(desktop)]
use std::time::Duration;

use stencil_i18n::tr;
use stencil_math::{DSize, DVec2};
#[cfg(desktop)]
use stencil_procs::{Proc, Snapshot};
use stencil_ui::{
	Document, NodeId,
	css::{Length, Property},
	ui,
};
use tern_icons::Icon;

#[cfg(desktop)]
use super::super::feeds::ProcFeed;
use super::{
	super::{
		draw::{Face, SPAN},
		face::{self, Cx},
	},
	Card, Tern,
};
use crate::{
	program::Program,
	view::procs::units,
	widgets::{Builtin, Style},
};

/// How many of the busiest processes the card lists.
#[cfg(desktop)]
const TOP: usize = 5;
/// Seconds between the meters' samples (the feeds' interval): what the
/// graph's [`SPAN`] covers.
const STEP_SECS: usize = 2;
/// The graph's box (px): the card's width inside its padding, and its
/// height.
const CHART: DSize = DSize::new(272.0, 44.0);
/// A core's share (0–100) past which its column warns, and past which it
/// alarms (the meter's levels).
const LEVELS: (u8, u8) = (80, 95);

/// The CPU widget's card.
pub fn card() -> Box<dyn Card> {
	Box::new(CpuCard::default())
}

/// The process sampler the card runs.
#[cfg(desktop)]
struct Sampler {
	/// The sampler, on the meters' host.
	feed:   ProcFeed,
	/// It was told its steady interval (after the first useful sample).
	steady: bool,
	/// It was told to pause (the window out of sight).
	paused: bool,
	/// The snapshot last read.
	seen:   u64,
}

/// The meter history and the independent process stream on the same host.
#[derive(Default)]
struct CpuCard {
	#[cfg(desktop)]
	sampler: Option<Sampler>,
	/// `data-level` of the use now.
	level:   Option<&'static str>,
	/// Recent use (0–1, oldest first).
	series:  std::rc::Rc<[f32]>,
	/// The 1, 5 and 15-minute load averages.
	load:    Option<[f64; 3]>,
	/// Logical cores.
	cores:   usize,
	/// The processor.
	chip:    Option<std::borrow::Cow<'static, Chip>>,
	/// What the process sampler took.
	procs:   Procs,
}

/// What the process sampler took.
#[derive(Clone, Debug, Default, PartialEq)]
enum Procs {
	/// This platform can't sample processes.
	Unsupported,
	/// No useful sample yet.
	#[default]
	Reading,
	/// A sample's figures.
	Sampled(Sample),
}

/// A process sample's figures, as the card prints them.
#[derive(Clone, Debug, Default, PartialEq)]
struct Sample {
	/// Each logical core's use (0–100).
	cores:  Vec<u8>,
	/// The busiest processes, busiest first.
	top:    Vec<Top>,
	/// The machine's uptime (`3d 4h`); empty when unknown.
	uptime: String,
}

/// One of the busiest processes.
#[derive(Clone, Debug, PartialEq)]
struct Top {
	/// Stable across changes in rank.
	process: stencil_procs::Identity,
	/// Its app icon.
	icon:    Icon,
	/// Its name.
	name:    String,
	/// What it runs: its first argument that isn't a flag, a path down to
	/// its file name; may be empty.
	what:    String,
	/// Its share of one core (`182.4`).
	share:   String,
}

/// The processor: its name and how its cores divide.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Chip {
	/// Its name (`Apple M3 Pro`); empty when unknown.
	brand:    String,
	/// How its cores divide (`6 performance · 6 efficiency`, `8 physical`);
	/// empty when it tells nothing more than their count.
	kinds:    String,
	/// Physical core count, when it differs from the logical count.
	physical: Option<usize>,
}

impl Card for CpuCard {
	fn read(&mut self, cx: &Cx<'_>) -> bool {
		use std::borrow::Cow;

		let feeds = &cx.app.widgets.feeds;
		let latest = feeds.latest();
		let cores = latest.map_or(0, |v| v.cores);
		let load = latest.and_then(|v| v.load);
		let chip = if feeds.fixed() {
			Cow::Owned(Chip {
				brand:    tr!("widgets.cards_cpu.apple_m3_pro").into_owned(),
				kinds:    tr!("widgets.cards_cpu.label_6_performance_6_efficiency").into_owned(),
				physical: None,
			})
		} else if let Some(host) = super::super::feeds::remote(cx.app) {
			Cow::Owned(Chip { brand: host.to_owned(), ..Chip::default() })
		} else {
			Cow::Borrowed(&*CHIP)
		};
		let mut changed =
			self.cores != cores || self.load != load || self.chip.as_ref() != Some(&chip);
		self.cores = cores;
		self.load = load;
		self.chip = Some(chip);
		if self
			.series
			.iter()
			.copied()
			.ne(feeds.vitals.iter().map(|s| s.cpu / 100.0))
		{
			let (series, level) = match face::builtin(cx, Builtin::Cpu, Style::Graph) {
				Face::Meter(m, _) => (m.series, m.level),
				_ => (Vec::new(), None),
			};
			self.series = series.into();
			self.level = level;
			changed = true;
		}
		let procs = if feeds.fixed() {
			#[cfg(desktop)]
			retire(self.sampler.take());
			changed.then(|| {
				Procs::Sampled(fixture(cores, self.series.last().copied().unwrap_or_default()))
			})
		} else {
			self.sample(cx.app)
		};
		if let Some(procs) = procs {
			changed |= self.procs != procs;
			self.procs = procs;
		}
		changed
	}

	fn paint(&mut self, doc: &mut Document, body: NodeId) {
		let Some(chip) = self.chip.as_deref() else {
			return;
		};
		let now = self.series.last();
		let loaded = now.is_some() && self.load.is_some();
		let sample = match &self.procs {
			Procs::Sampled(sample) => Some(sample),
			Procs::Unsupported | Procs::Reading => None,
		};
		let columns = sample.map_or(self.cores, |s| s.cores.len());
		let shares = (0..columns).map(|i| (i, sample.map_or(0, |s| s.cores[i])));
		let top = sample.map_or(&[][..], |s| s.top.as_slice());
		let up = sample.map_or("", |s| s.uptime.as_str());
		ui!(patch doc, body =>
			<div>
				<div class="wgc-head">
					<span class="wgc-ico" aria-hidden="true"><i:{Builtin::Cpu.icon()}/></span>
					<span class="wgc-title">{tr!("widgets.cards_cpu.cpu")}</span>
					<span class="wgc-cpu-chip">{&chip.brand}</span>
				</div>
				<div class="wgc-hero" memo={(now.copied(), self.load)}>
					<span class="wgc-num">{now.map_or_else(|| "–".to_owned(), |v| format!("{:.0}", v * 100.0))}</span>
					<span class="wgc-unit">{if now.is_some() { "%" } else { "" }}</span>
					<span class="wgc-cap" title={loaded.then(|| tr!("widgets.cards_cpu.load_average_over_1_5_and_15_minutes"))}>
						if loaded {
							<span class="wgc-cpu-ll">{tr!("widgets.cards_cpu.load")}</span>
						}
						<span>{match (now, self.load) {
							(None, _) => tr!("widgets.cards_cpu.measuring").into_owned(),
							(Some(_), Some([one, five, fifteen])) => format!("{one:.2} {five:.2} {fifteen:.2}"),
							(Some(_), None) => String::new(),
						}}</span>
					</span>
				</div>
				<div class="wgc-cpu-chart" data-level={self.level} memo={(self.series.clone(), self.level)}>
					{|doc, parent| spark(doc, parent, &self.series)}
					<div class="wgc-cpu-axis">
						<span>{tr!("widgets.cards_cpu.last_s", value = stencil_i18n::Arg::display(&(SPAN * STEP_SECS)))}</span>
						if !self.series.is_empty() {
							<span class="wgc-cpu-stats">
								<span class="wgc-cpu-sk">{tr!("widgets.cards_cpu.avg")}</span>
								<span class="wgc-cpu-sv">{format!("{:.0}%", mean(&self.series) * 100.0)}</span>
								<span class="wgc-cpu-sk">{tr!("widgets.cards_cpu.peak")}</span>
								<span class="wgc-cpu-sv">{format!("{:.0}%", self.series.iter().copied().fold(0.0, f32::max) * 100.0)}</span>
							</span>
						}
					</div>
				</div>
				<div class="wgc-sec wgc-cpu-cores">
					<div class="wgc-sh">
						<span>{match self.cores {
							0 => tr!("widgets.skins_load.cores").into_owned(),
							1 => tr!("widgets.cards_cpu.label_1_core").into_owned(),
							n => tr!("widgets.cards_cpu.cores", n = stencil_i18n::Arg::display(&n)),
						}}</span>
						<span class="wgc-cpu-kinds">{if let Some(n) = chip.physical {
							tr!("widgets.cards_cpu.physical_cores", n = n).into()
						} else {
							std::borrow::Cow::Borrowed(chip.kinds.as_str())
						}}</span>
					</div>
					<div class={if columns > 24 { "wgc-cpu-bars many" } else { "wgc-cpu-bars" }} aria-hidden="true">
						for (core, v) in shares, key = core {
							<span class="wgc-cpu-core" memo={v}>
								<span class="wgc-cpu-cf" style:height={Length::Percent(f32::from(v))} data-level={match v {
									v if v >= LEVELS.1 => Some("bad"),
									v if v >= LEVELS.0 => Some("warn"),
									_ => None,
								}}/>
							</span>
						}
					</div>
				</div>
				if !matches!(self.procs, Procs::Unsupported) {
					<div class="wgc-sec wgc-cpu-top">
						<div class="wgc-sh">
							<span>{tr!("widgets.cards_cpu.top_processes")}</span>
							<span class="wgc-cpu-col">{tr!("widgets.cards_cpu.cpu_2")}</span>
						</div>
						<div class="wgc-cpu-list">
							for t in top, key = t.process {
								<div class="wgc-row wgc-cpu-pr">
									<span class="wgc-cpu-pi" aria-hidden="true" memo={t.icon}>
										{|doc, parent| {
											let icon = ui!(retain doc, parent => <i:{t.icon}/>);
											doc.style(icon).clear(Property::Width).clear(Property::Height);
											icon
										}}
									</span>
									<span class="wgc-cpu-pn">{&t.name}</span>
									<span class="wgc-cpu-pa">{&t.what}</span>
									<span class="wgc-v">{&t.share}</span>
								</div>
							}
						</div>
						if top.is_empty() {
							<div class="wgc-cpu-note">{if sample.is_some() {
								tr!("widgets.cards_cpu.nothing_is_busy")
							} else {
								tr!("widgets.cards_cpu.reading_processes")
							}}</div>
						}
					</div>
				}
				<div class="wgc-foot">
					<span class="wgc-hint wgc-cpu-up">
						if !up.is_empty() {
							{tr!("widgets.cards_cpu.up", up = stencil_i18n::Arg::display(&up))}
						}
					</span>
					<button class="wgc-btn" title={tr!("widgets.cards_cpu.new_task_manager_block")}
						on:click={|doc, ev| {
							ev.stop();
							crate::view::defer(doc, |app| {
								super::close(app);
								crate::view::procs::open(app);
							});
						}}>
						<i:activity/>
						<span>{tr!("widgets.cards_cpu.task_manager")}</span>
					</button>
				</div>
			</div>
		);
	}
}

impl CpuCard {
	/// Takes the process sampler's newest sample on the meters' host,
	/// starting it first (again when the host changed); it pauses while the
	/// window is out of sight.
	#[cfg(desktop)]
	fn sample(&mut self, app: &Tern) -> Option<Procs> {
		let hidden = app.ui.occluded();
		if self.sampler.as_ref().is_some_and(|s| !s.feed.follows(app)) {
			retire(self.sampler.take());
		}
		if self.sampler.is_none() {
			let Some(feed) = ProcFeed::start(app, Duration::from_secs(1)) else {
				return Some(Procs::Unsupported);
			};
			self.sampler = Some(Sampler { feed, steady: false, paused: false, seen: 0 });
		}
		let sampler = self.sampler.as_mut()?;
		if sampler.paused != hidden {
			sampler.paused = hidden;
			sampler.feed.set_paused(hidden);
		}
		let Some(snap) = sampler.feed.latest() else {
			return (sampler.seen == 0).then_some(Procs::Reading);
		};
		// The first sample measures no process yet.
		if snap.seq < 2 {
			return Some(Procs::Reading);
		}
		if !sampler.steady {
			sampler
				.feed
				.set_interval(Duration::from_secs(STEP_SECS as u64));
			sampler.steady = true;
		}
		if snap.seq == sampler.seen {
			return None;
		}
		sampler.seen = snap.seq;
		Some(Procs::Sampled(sampled(&snap)))
	}

	/// This platform samples no processes.
	#[cfg(not(desktop))]
	#[expect(
		clippy::unused_self,
		clippy::needless_pass_by_ref_mut,
		clippy::missing_const_for_fn,
		reason = "the desktop sampler's signature"
	)]
	fn sample(&mut self, _app: &Tern) -> Option<Procs> {
		Some(Procs::Unsupported)
	}
}

/// Stops the card's sampler off the window's thread: stopping waits for a
/// sample under way, which takes a while on a busy machine.
#[cfg(desktop)]
fn retire(sampler: Option<Sampler>) {
	if let Some(sampler) = sampler {
		stencil_thread::pool(stencil_thread::Qos::Utility).spawn(move || drop(sampler));
	}
}

#[cfg(desktop)]
impl Drop for CpuCard {
	fn drop(&mut self) {
		retire(self.sampler.take());
	}
}

/// What snapshot `snap` tells: the cores' use, the busiest processes and
/// the uptime.
#[cfg(desktop)]
fn sampled(snap: &Snapshot) -> Sample {
	let mut busy: Vec<&Proc> = snap.procs.iter().filter(|p| p.cpu > 0.0).collect();
	let by_share = |a: &&Proc, b: &&Proc| b.cpu.total_cmp(&a.cpu).then(a.pid.cmp(&b.pid));
	if busy.len() > TOP {
		busy.select_nth_unstable_by(TOP - 1, by_share);
		busy.truncate(TOP);
	}
	busy.sort_unstable_by(by_share);
	Sample {
		cores:  snap.totals.cores.iter().map(|&c| whole(c)).collect(),
		top:    busy
			.into_iter()
			.map(|p| Top {
				process: stencil_procs::Identity::of(p),
				icon:    Program::of_process(&p.name, &p.cmd).icon(),
				name:    p.name.clone(),
				what:    what(&p.cmd),
				share:   units::share(p.cpu),
			})
			.collect(),
		uptime: uptime(snap.totals.uptime),
	}
}

/// What a command line runs: its first argument past the program that
/// isn't a flag or a bare number, a path down to its file name (`build`,
/// `vite.js`); empty without one.
#[cfg(desktop)]
fn what(cmd: &[String]) -> String {
	cmd.iter()
		.skip(1)
		.find(|a| !a.starts_with('-') && a.chars().any(char::is_alphabetic))
		.map_or_default(|a| a.trim_end_matches('/').rsplit('/').next().unwrap_or(a))
		.to_owned()
}

/// `secs` of uptime, its two largest units (`3d 4h`, `5h 12m`, `12m`);
/// empty when unknown (0).
fn uptime(secs: u64) -> String {
	let (d, h, m) = (secs / 86_400, secs / 3600 % 24, secs / 60 % 60);
	match (d, h) {
		_ if secs == 0 => String::new(),
		(0, 0) => tr!("widgets.cards_cpu.m", m = stencil_i18n::Arg::display(&m)),
		(0, _) => tr!(
			"widgets.cards_cpu.h_m",
			h = stencil_i18n::Arg::display(&h),
			m = stencil_i18n::Arg::display(&m),
		),
		_ => tr!(
			"widgets.cards_cpu.d_h",
			d = stencil_i18n::Arg::display(&d),
			h = stencil_i18n::Arg::display(&h),
		),
	}
}

/// A share in percent, rounded to a whole one (0–100).
const fn whole(percent: f32) -> u8 {
	#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to 0–100")]
	let p = percent.clamp(0.0, 100.0).round() as u8;
	p
}

/// The fixed sample `widgets fixture` shows: `cores` columns around the
/// use now (`now`, 0–1), the performance cores busier, and a build at work.
fn fixture(cores: usize, now: f32) -> Sample {
	const WEIGHTS: [f32; 12] = [1.9, 1.6, 1.75, 1.3, 1.45, 1.1, 0.45, 0.3, 0.5, 0.25, 0.35, 0.2];
	let top = |pid, icon: &str, name: &str, what: &str, share: f32| Top {
		process: stencil_procs::Identity { pid, born: 0 },
		icon:    Program::of_process(icon, &[]).icon(),
		name:    name.to_owned(),
		what:    what.to_owned(),
		share:   units::share(share),
	};
	Sample {
		cores:  (0..cores)
			.map(|i| whole(now * 100.0 * WEIGHTS[i % WEIGHTS.len()]))
			.collect(),
		top:    vec![
			top(1, "cargo", "cargo", "build", 284.6),
			top(2, "rustc", "rustc", "tern", 96.2),
			top(3, "claude", "node", "claude", 31.4),
			top(4, "tern", "tern", "", 12.8),
			top(5, "WindowServer", "WindowServer", "", 7.9),
		],
		uptime: uptime(3 * 86_400 + 4 * 3600 + 17 * 60),
	}
}

/// This machine's processor, read once.
static CHIP: LazyLock<Chip> = LazyLock::new(read_chip);

/// Reads the processor's name and how its cores divide.
#[cfg(desktop)]
fn read_chip() -> Chip {
	#[cfg(target_os = "macos")]
	use std::fmt::Write as _;

	use sysinfo::{CpuRefreshKind, RefreshKind, System};

	let sys = System::new_with_specifics(RefreshKind::nothing().with_cpu(CpuRefreshKind::nothing()));
	let (brand, logical) = sys.as_ref().map_or_else(
		|_| (String::new(), 0),
		|s| {
			let brand = s.cpus().first().map(|c| c.brand().trim().to_owned());
			(brand.unwrap_or_default(), s.cpus().len())
		},
	);
	#[cfg(target_os = "macos")]
	let kinds = {
		let mut kinds = String::new();
		for (level, count) in perf_levels() {
			if !kinds.is_empty() {
				kinds.push_str(" · ");
			}
			let _ = write!(kinds, "{count} {}", level.to_lowercase());
		}
		kinds
	};
	#[cfg(not(target_os = "macos"))]
	let kinds = String::new();
	let physical = kinds
		.is_empty()
		.then(|| System::physical_core_count().ok())
		.flatten()
		.filter(|&count| count != logical);
	Chip { brand, kinds, physical }
}

/// Nothing to read here.
#[cfg(not(desktop))]
fn read_chip() -> Chip {
	Chip::default()
}

/// The chip's core kinds and their logical counts (`Performance`, 6),
/// from `hw.perflevelN`; empty on a processor of one kind.
#[cfg(target_os = "macos")]
fn perf_levels() -> Vec<(String, u32)> {
	let levels = sysctl_u32("hw.nperflevels").unwrap_or(0);
	if levels < 2 {
		return Vec::new();
	}
	(0..levels)
		.filter_map(|i| {
			let name = sysctl_string(&tr!(
				"widgets.cards_cpu.hw_perflevel_name",
				i = stencil_i18n::Arg::display(&i),
			))?;
			let count = sysctl_u32(&tr!(
				"widgets.cards_cpu.hw_perflevel_logicalcpu",
				i = stencil_i18n::Arg::display(&i),
			))?;
			Some((name, count))
		})
		.collect()
}

/// A 32-bit integer `sysctl` value by name.
#[cfg(target_os = "macos")]
fn sysctl_u32(name: &str) -> Option<u32> {
	let name = std::ffi::CString::new(name).ok()?;
	let mut value: u32 = 0;
	let mut len = size_of::<u32>();
	// SAFETY: `name` is NUL-terminated, `value` is a writable u32 and `len`
	// its size; sysctl writes at most `len` bytes and stores the length.
	let rc = unsafe {
		libc::sysctlbyname(
			name.as_ptr(),
			(&raw mut value).cast(),
			&raw mut len,
			std::ptr::null_mut(),
			0,
		)
	};
	(rc == 0 && len == size_of::<u32>()).then_some(value)
}

/// A string `sysctl` value by name.
#[cfg(target_os = "macos")]
fn sysctl_string(name: &str) -> Option<String> {
	let name = std::ffi::CString::new(name).ok()?;
	let mut buf = [0u8; 64];
	let mut len = buf.len();
	// SAFETY: `name` is NUL-terminated, `buf` is writable for `len` bytes;
	// sysctl writes at most `len` bytes and stores the length.
	let rc = unsafe {
		libc::sysctlbyname(
			name.as_ptr(),
			buf.as_mut_ptr().cast(),
			&raw mut len,
			std::ptr::null_mut(),
			0,
		)
	};
	if rc != 0 {
		return None;
	}
	let text = buf.get(..len)?;
	let text = text.split(|&b| b == 0).next().unwrap_or(text);
	Some(String::from_utf8_lossy(text).into_owned())
}

#[expect(clippy::cast_precision_loss, reason = "at most SPAN samples")]
fn mean(series: &[f32]) -> f32 {
	series.iter().sum::<f32>() / series.len() as f32
}

/// The newest sample sits on the right edge, [`SPAN`] samples across.
fn spark(doc: &mut Document, parent: NodeId, series: &[f32]) -> NodeId {
	let DSize { w, h } = CHART;
	let n = series.len().min(SPAN);
	let recent = &series[series.len() - n..];
	let y = |share: f32| (1.0 + f64::from(share.clamp(0.0, 1.0)) * (h - 2.0)) / h;
	let points: Vec<_> = recent
		.iter()
		.enumerate()
		.map(|(i, &share)| Some(DVec2::new(stencil_kit::meter::at(SPAN - n + i, SPAN), y(share))))
		.collect();
	let (line, area) = stencil_kit::meter::paths(&points, w, h, h);
	ui!(retain doc, parent =>
		<svg class="wgc-spark" viewBox={format!("0 0 {w} {h}")} aria-hidden="true">
			<path class="wgc-cpu-area" d={area} fill="currentColor" fill-opacity="0.14" stroke="none"/>
			<path d={line} fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"/>
		</svg>
	)
}

#[cfg(test)]
mod tests {
	use super::{uptime, what};

	#[test]
	fn a_command_names_its_first_argument_that_is_not_a_flag() {
		let cmd = |args: &[&str]| args.iter().map(|&a| a.to_owned()).collect::<Vec<_>>();
		assert_eq!(what(&cmd(&["cargo", "build", "-p", "x"])), "build");
		assert_eq!(what(&cmd(&["node", "--inspect", "/a/b/vite.js", "dev"])), "vite.js");
		assert_eq!(what(&cmd(&["Helper", "--type=gpu"])), "");
		assert_eq!(what(&cmd(&["WebProcess", "5"])), "");
		assert_eq!(what(&[]), "");
	}

	#[test]
	fn uptime_keeps_its_two_largest_units() {
		assert_eq!(uptime(0), "");
		assert_eq!(uptime(59 * 60), "59m");
		assert_eq!(uptime(5 * 3600 + 12 * 60), "5h 12m");
		assert_eq!(uptime(3 * 86_400 + 4 * 3600 + 17 * 60), "3d 4h");
	}
}
