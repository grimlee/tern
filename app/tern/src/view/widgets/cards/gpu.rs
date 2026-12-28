//! The GPU widget's card: the bar's one percentage opened up into what a
//! graphics processor's status menu tells. The GPU (the adapter Tern renders
//! with, and its cores where the system says), how busy it is now
//! with the last [`SPAN`] samples drawn under it (their average and peak),
//! the memory it holds, the renderer Tern draws with (warning when that is
//! the CPU), and which apps keep it busy, so the useful next step, the
//! task manager sorted by GPU, is one click away. Rendering settings sit
//! behind the gear.
//!
//! The device figures are the meters' samples (`feeds.vitals`). Which apps
//! use the GPU takes the process table, so the card runs its own
//! [`super::super::feeds::ProcFeed`] only while it shows (every [`EVERY`],
//! waking the window with the widgets' wake); `widgets fixture` shows fixed
//! apps and adapter instead ([`FIXTURE`], [`FIXTURE_ADAPTER`]), so its shots
//! are the same on every machine. Platforms without per-process GPU accounting
//! drop that section; without a device reading the card says so and keeps the
//! facts it has.
//!
//! For a remote host the device figures and apps are that host's; the head
//! names the host instead of an adapter, and the renderer, driver and
//! rendering-settings gear (this window's) are hidden.

use std::{collections::HashMap, rc::Rc};

use stencil_i18n::tr;
use stencil_math::{DSize, DVec2};
use stencil_ui::{Document, NodeId, gfx::GpuInfo, ui};
use tern_icons::Icon;

use super::{super::draw::SPAN, Card, Cx};
use crate::{
	session::procs::Column,
	view::{prefs, procs::units},
	widgets::{Builtin, Style},
};

/// How often the card samples the process table while it shows.
const EVERY: std::time::Duration = std::time::Duration::from_secs(2);
/// The most apps the card lists.
const TOP: usize = 5;
/// The chart's box (the card's width less its padding, by its height).
const CHART: DSize = DSize::new(272.0, 44.0);
/// Apps `widgets fixture` shows using the GPU: name and percent, `None`
/// naming Tern itself.
const FIXTURE: [(Option<&str>, f32); 4] =
	[(Some("WindowServer"), 14.2), (None, 6.8), (Some("Safari"), 3.1), (Some("Figma"), 1.4)];
/// The adapter `widgets fixture` shows (the fixture's meters have its 18 GPU
/// cores), whatever the machine shooting it renders with.
const FIXTURE_ADAPTER: (&str, &str) = ("Apple M3 Pro", "Metal");

/// The GPU widget's card.
pub fn card() -> Box<dyn Card> {
	Box::new(Gpu::default())
}

/// Device readings come from the bar. Process totals have their own sampler.
#[derive(Default)]
struct Gpu {
	model:   Option<Model>,
	#[cfg(desktop)]
	monitor: Option<super::super::feeds::ProcFeed>,
	#[cfg(desktop)]
	seq:     Option<u64>,
}

/// What the card shows.
#[derive(PartialEq)]
struct Model {
	/// The remote host the meters show, `None` for this machine.
	host:    Option<Rc<str>>,
	/// The adapter the window renders with, once the driver said (never for
	/// a remote host).
	adapter: Option<Rc<GpuInfo>>,
	/// The GPU's cores, where the system says.
	cores:   Option<u32>,
	/// How busy it is.
	load:    Load,
	/// The memory it has in use, where the system says.
	memory:  Option<u64>,
	/// Which apps keep it busy.
	apps:    Rc<Apps>,
}

/// How busy the GPU is.
#[derive(PartialEq)]
enum Load {
	/// No sample yet.
	Waiting,
	/// The system gives no device reading.
	Unknown,
	/// The latest reading and the recent ones.
	Known(Rc<Busy>),
}

/// The GPU's recent load.
#[derive(Clone, Debug, PartialEq)]
struct Busy {
	/// Percent now, whole.
	now:    u32,
	/// The samples' average, whole percent.
	avg:    u32,
	/// Their peak, whole percent.
	peak:   u32,
	/// `data-level` (`warn`, `bad`), as the bar's meter has it.
	level:  Option<&'static str>,
	/// Device history in percent, oldest first.
	series: Vec<f32>,
	/// How many seconds the samples span.
	span:   u64,
}

/// Which apps use the GPU.
#[derive(Clone, Debug, Default, PartialEq)]
enum Apps {
	/// The platform has no per-process GPU figures.
	#[default]
	Unknown,
	/// Sampling, no two samples to compare yet.
	#[cfg_attr(not(desktop), expect(dead_code, reason = "only the desktop sampler measures"))]
	Measuring,
	/// The busiest, most first (possibly none).
	Top(Vec<App>),
}

/// An app using the GPU (its processes of one name together).
#[derive(Clone, Debug, PartialEq, Eq)]
struct App {
	/// Its name.
	name:   String,
	/// Its share of the GPU in tenths of a percent.
	tenths: u32,
	/// It is Tern.
	me:     bool,
}

impl Card for Gpu {
	fn read(&mut self, cx: &Cx<'_>) -> bool {
		let feeds = &cx.app.widgets.feeds;
		let latest = feeds.latest();
		let host = super::super::feeds::remote(cx.app).map(|name| {
			self
				.model
				.as_ref()
				.and_then(|m| m.host.as_ref())
				.filter(|host| &***host == name)
				.map_or_else(|| Rc::from(name), Rc::clone)
		});
		let (apps, adapter) = if feeds.fixed() {
			#[cfg(desktop)]
			{
				self.monitor = None;
				self.seq = None;
			}
			let (name, backend) = FIXTURE_ADAPTER;
			let adapter = GpuInfo {
				name: name.to_owned(),
				backend,
				driver: String::new(),
				software: false,
				cpu: false,
				cpu_missing: false,
			};
			(Rc::new(fixture()), Some(Rc::new(adapter)))
		} else {
			let adapter = if host.is_some() {
				None
			} else {
				prefs::gpu(cx.app).map(|info| {
					self
						.model
						.as_ref()
						.and_then(|m| m.adapter.as_ref())
						.filter(|adapter| &***adapter == info)
						.map_or_else(|| Rc::new(info.clone()), Rc::clone)
				})
			};
			(self.apps(cx), adapter)
		};
		let load = match latest {
			None => Load::Waiting,
			Some(v) if v.gpu.is_none() => Load::Unknown,
			Some(_) => {
				let series = feeds
					.vitals
					.iter()
					.map(|s| s.gpu.unwrap_or_default().clamp(0.0, 100.0));
				if let Some(Load::Known(b)) = self.model.as_ref().map(|m| &m.load)
					&& b.series.iter().copied().eq(series.clone())
				{
					Load::Known(Rc::clone(b))
				} else {
					Load::Known(Rc::new(busy(cx, series.collect())))
				}
			},
		};
		let model = Model {
			host,
			adapter,
			cores: latest.and_then(|v| v.gpu_cores),
			load,
			memory: latest.and_then(|v| v.gpu_memory),
			apps,
		};
		if self.model.as_ref() == Some(&model) {
			return false;
		}
		self.model = Some(model);
		true
	}

	fn paint(&mut self, doc: &mut Document, body: NodeId) {
		let Some(m) = &self.model else { return };
		let sub = subtitle(m);
		let apps = &*m.apps;
		ui!(patch doc, body =>
			<div>
				<div class="wgc-head">
					<span class="wgc-ico" aria-hidden="true"><i:monitor/></span>
					<div class="wgc-name">
						<span class="wgc-title">{tr!("widgets.cards_gpu.gpu")}</span>
						if !sub.is_empty() {
							<span class="wgc-sub">{sub}</span>
						}
					</div>
					<div class="wgc-tools">
						if m.host.is_none() {
							<button class="wgc-act" aria-label={tr!("widgets.cards_gpu.rendering_settings")}
								title={tr!("widgets.cards_gpu.rendering_settings")} on:click={|doc, ev| {
									ev.stop();
									crate::view::defer(doc, |app| {
										super::close(app);
										prefs::open(app, Some(prefs::Page::Advanced));
									});
								}}><i:gear/></button>
						}
					</div>
				</div>
				if let Load::Known(b) = &m.load {
					<div class="wgc-hero" data-level={b.level} memo={(b.level, b.now, b.avg, b.peak)}>
						<span class="wgc-num">{b.now}</span>
						<span class="wgc-unit">"%"</span>
						<span class="wgc-cap wgc-gpu-stats">
							<span class="wgc-gpu-sk">{tr!("widgets.cards_gpu.avg")}</span>
							<span class="wgc-gpu-sv">{format!("{}%", b.avg)}</span>
							<span class="wgc-gpu-sk">{tr!("widgets.cards_gpu.peak")}</span>
							<span class="wgc-gpu-sv">{format!("{}%", b.peak)}</span>
						</span>
					</div>
					<div class="wgc-gpu-chart" data-level={b.level} memo={Rc::clone(b)}>
						{|doc, parent| spark(doc, parent, &b.series)}
						<div class="wgc-gpu-axis">
							<span>{tr!(
								"widgets.cards_gpu.s_ago",
								value = stencil_i18n::Arg::display(&(b.span.max(EVERY.as_secs()))),
							)}</span>
							<span>{tr!("widgets.cards_gpu.now")}</span>
						</div>
					</div>
				} else {
					<div class="wgc-empty">{if m.load == Load::Waiting {
						tr!("widgets.cards_gpu.waiting_for_the_first_reading")
					} else {
						tr!("widgets.cards_gpu.gpu_unavailable")
					}}</div>
				}
				<div class="wgc-sec wgc-gpu-facts">
					if let Some(bytes) = m.memory {
						<div class="wgc-row" memo={bytes}>
							<span class="wgc-k">{tr!("widgets.cards_gpu.memory_in_use")}</span>
							<span class="wgc-v">{units::size(bytes)}</span>
						</div>
					}
					if let Some(a) = &m.adapter {
						<div class={if a.software { "wgc-row wgc-gpu-cpu" } else { "wgc-row" }}>
							<span class="wgc-k">{tr!("widgets.cards_gpu.tern_renders_with")}</span>
							<span class="wgc-v">
								if a.software {
									{tr!("widgets.cards_gpu.cpu", value = stencil_i18n::Arg::display(&a.name))}
								} else {
									{a.backend}
								}
							</span>
						</div>
						if !a.driver.is_empty() {
							<div class="wgc-row">
								<span class="wgc-k">{tr!("widgets.cards_gpu.driver")}</span>
								<span class="wgc-v">{&a.driver}</span>
							</div>
						}
					}
				</div>
				if !matches!(apps, Apps::Unknown) {
					<div class="wgc-sec wgc-gpu-apps" memo={Rc::clone(&m.apps)}>
						<div class="wgc-sh">
							<span>{tr!("widgets.cards_gpu.using_the_gpu")}</span>
							<span class="wgc-gpu-shr">{tr!("widgets.cards_gpu.share_of_time")}</span>
						</div>
						<div class="wgc-gpu-list">
							if let Apps::Top(list) = apps && !list.is_empty() {
								for app in list, key = app.name.clone() {
									<div class={if app.me { "wgc-row wgc-gpu-app wgc-gpu-mine" } else { "wgc-row wgc-gpu-app" }}>
										<span class="wgc-k">
											{&app.name}
											if app.me {
												<span class="wgc-gpu-me">{tr!("widgets.cards_gpu.this_app")}</span>
											}
										</span>
										<span class="wgc-gpu-bar">
											<span class="wgc-fill" style:--v={f64::from(app.tenths) / 1000.0}/>
										</span>
										<span class="wgc-v">{format!("{}.{}%", app.tenths / 10, app.tenths % 10)}</span>
									</div>
								}
							} else {
								<div class="wgc-gpu-quiet">{if matches!(apps, Apps::Measuring) {
									tr!("widgets.cards_gpu.measuring")
								} else {
									tr!("widgets.cards_gpu.no_app_is_drawing_on_it_right_now")
								}}</div>
							}
						</div>
					</div>
				}
				<div class="wgc-foot">
					<span class="wgc-hint">{tr!(
						"widgets.cards_gpu.updated_every_s",
						value = stencil_i18n::Arg::display(&(EVERY.as_secs())),
					)}</span>
					<button class="wgc-btn" title={tr!("widgets.cards_gpu.open_a_task_manager_sorted_by_gpu")}
						on:click={|doc, ev| {
							ev.stop();
							crate::view::defer(doc, |app| {
								super::close(app);
								let id = app.session.new_procs();
								app.session.sort_procs(id, Column::Gpu);
								app.render();
							});
						}}>
						<i:activity/><span>{tr!("widgets.cards_gpu.task_manager")}</span>
					</button>
				</div>
			</div>
		);
	}
}

impl Gpu {
	/// Which apps use the GPU, from the card's sampler (started on the
	/// first read).
	#[cfg(desktop)]
	fn apps(&mut self, cx: &Cx<'_>) -> Rc<Apps> {
		use super::super::feeds::ProcFeed;
		if self.monitor.as_ref().is_none_or(|m| !m.follows(cx.app)) {
			self.monitor = ProcFeed::start(cx.app, EVERY);
			self.seq = None;
		}
		let Some(monitor) = &self.monitor else {
			return Rc::new(Apps::Unknown);
		};
		let Some(snapshot) = monitor.latest() else {
			self.seq = None;
			return Rc::new(Apps::Measuring);
		};
		if self.seq == Some(snapshot.seq)
			&& let Some(model) = &self.model
		{
			return Rc::clone(&model.apps);
		}
		self.seq = Some(snapshot.seq);
		if snapshot.procs.iter().all(|p| p.gpu.is_none()) {
			return Rc::new(Apps::Unknown);
		}
		// GPU time is measured between two samples: the first has none.
		if snapshot.seq < 2 {
			return Rc::new(Apps::Measuring);
		}
		let me = monitor.here().then(std::process::id);
		Rc::new(top(
			snapshot
				.procs
				.iter()
				.filter_map(|p| Some((p.name.as_str(), p.gpu?, Some(p.pid) == me))),
		))
	}

	/// This platform samples no processes.
	#[cfg(not(desktop))]
	#[expect(
		clippy::unused_self,
		clippy::needless_pass_by_ref_mut,
		reason = "the desktop sampler's signature"
	)]
	fn apps(&mut self, _: &Cx<'_>) -> Rc<Apps> {
		Rc::new(Apps::Unknown)
	}
}

/// The [`TOP`] apps by GPU share of `procs` (name, percent, is Tern),
/// processes of one name together, those under 0.1% left out.
fn top<'a>(procs: impl Iterator<Item = (&'a str, f32, bool)>) -> Apps {
	let mut apps: HashMap<&str, (f32, bool)> = HashMap::new();
	for (name, busy, me) in procs {
		let app = apps.entry(name).or_default();
		app.0 += busy;
		app.1 |= me;
	}
	let mut apps: Vec<App> = apps
		.into_iter()
		.filter_map(|(name, (busy, me))| {
			#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "0–100%")]
			let tenths = (busy.clamp(0.0, 100.0) * 10.0).round() as u32;
			(tenths > 0).then(|| App { name: name.to_owned(), tenths, me })
		})
		.collect();
	apps.sort_by(|a, b| b.tenths.cmp(&a.tenths).then_with(|| a.name.cmp(&b.name)));
	apps.truncate(TOP);
	Apps::Top(apps)
}

/// The apps `widgets fixture` shows.
fn fixture() -> Apps {
	top(
		FIXTURE
			.iter()
			.map(|&(name, busy)| (name.unwrap_or("Tern"), busy, name.is_none())),
	)
}

/// The device history in percent and its summary.
fn busy(cx: &Cx<'_>, series: Vec<f32>) -> Busy {
	#[expect(clippy::cast_precision_loss, reason = "at most SPAN samples")]
	let avg = series.iter().sum::<f32>() / series.len().max(1) as f32;
	let peak = series.iter().copied().fold(0.0, f32::max);
	let level = match super::super::face::builtin(cx, Builtin::Gpu, Style::Graph) {
		super::super::draw::Face::Meter(m, _) => m.level,
		_ => None,
	};
	#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "0–100%")]
	let whole = |v: f32| v.clamp(0.0, 100.0).round() as u32;
	Busy {
		now: whole(series.last().copied().unwrap_or_default()),
		avg: whole(avg),
		peak: whole(peak),
		level,
		span: (series.len().min(SPAN) as u64).saturating_sub(1) * EVERY.as_secs(),
		series,
	}
}

fn spark(doc: &mut Document, parent: NodeId, series: &[f32]) -> NodeId {
	let DSize { w, h } = CHART;
	let n = series.len().min(SPAN);
	let points: Vec<_> = series[series.len() - n..]
		.iter()
		.enumerate()
		.map(|(i, &v)| {
			let x = stencil_kit::meter::at(SPAN - n + i, SPAN);
			// A pixel off the floor and the ceiling, so the stroke shows whole.
			let y = (1.5 + f64::from(v / 100.0) * (h - 3.0)) / h;
			Some(DVec2::new(x, y))
		})
		.collect();
	let (line, area) = stencil_kit::meter::paths(&points, w, h, h);
	let last = points
		.last()
		.copied()
		.flatten()
		.map_or_else(|| DVec2::new(w, h), |p| DVec2::new(p.x * w, (1.0 - p.y) * h));
	let mid = format!("{:.1}", (h - 1.5) - 0.5 * (h - 3.0));
	let base = format!("{:.1}", h - 0.5);
	ui!(retain doc, parent =>
		<svg class="wgc-spark wgc-gpu-spark" viewBox={format!("0 0 {w} {h}")} aria-hidden="true">
			<line class="wgc-gpu-grid" x1="0" x2={format!("{w}")} y1={&mid} y2={mid} stroke="currentColor" stroke-width="1" stroke-dasharray="2 3"/>
			<line class="wgc-gpu-base" x1="0" x2={format!("{w}")} y1={&base} y2={base} stroke="currentColor" stroke-width="1"/>
			<path class="wgc-gpu-area" d={area} fill="currentColor" fill-opacity="0.14" stroke="none"/>
			<path class="wgc-gpu-line" d={line} fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>
			<circle class="wgc-gpu-dot" r="2.5" fill="currentColor" cx={format!("{:.1}", last.x.min(w - 3.0))} cy={format!("{:.1}", last.y)}/>
		</svg>
	)
}

/// The head's sub line: the GPU's name, its cores and API
/// (`Apple M3 Pro · 18-core GPU · Metal`); a CPU renderer is no GPU, so it
/// names none (the renderer's row warns). A remote host is named in the
/// adapter's place, and the gear (this window's settings) hides.
fn subtitle(m: &Model) -> String {
	let gpu = m.adapter.as_ref().filter(|a| !a.software);
	let mut sub = String::new();
	if let Some(host) = &m.host {
		sub.push_str(host);
	} else if let Some(a) = gpu.filter(|a| !a.name.is_empty()) {
		sub.push_str(&a.name);
	}
	if let Some(cores) = m.cores {
		if !sub.is_empty() {
			sub.push_str(" · ");
		}
		sub.push_str(&tr!("widgets.cards_gpu.cores", cores = cores));
	}
	if let Some(a) = gpu {
		if !sub.is_empty() {
			sub.push_str(" · ");
		}
		sub.push_str(a.backend);
	}
	sub
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn gpu_card_top_groups_names_and_drops_idle() {
		let Apps::Top(apps) = top(
			[
				("Safari", 1.0, false),
				("Tern", 2.04, true),
				("Safari", 1.5, false),
				("idle", 0.04, false),
			]
			.into_iter(),
		) else {
			panic!("top lists");
		};
		let got: Vec<_> = apps
			.iter()
			.map(|a| (a.name.as_str(), a.tenths, a.me))
			.collect();
		assert_eq!(got, [("Safari", 25, false), ("Tern", 20, true)]);
	}
}
