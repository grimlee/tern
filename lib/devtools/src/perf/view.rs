//! The Performance panel.
//!
//! ```text
//! ┌ toolbar: ● record  ⌫ clear │ ▶ trace  ~/…/trace.json  ⌕ ↗ ── status ┐
//! │ 60 fps  4.2 ms/frame  3 over budget         33 ms ┐                  │
//! │ ▁▂▁▃█▁▁▂▁▁▁ stacked bars (last 240 frames)  16.7 ┄┤  legend          │
//! │ monitor: frame rate · CPU · restyles · layouts · nodes · animating    │
//! │ summary (after a recording): phases p50/p95/max · why · worst frames  │
//! │ frames table (virtualized)                                            │
//! └───────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! The chart and the sparklines are painters: one element each, redrawn
//! from shared data without touching the DOM. ⌘E starts and stops a
//! recording, ⇧⌘E clears.

use std::{
	cell::{Cell, RefCell},
	rc::Rc,
};

use stencil_i18n::tr;
use stencil_icons::Icon;
use stencil_kit::{meter, rows::VirtualList};
use stencil_ui::{
	Document, Event, EventKind, Key, NodeId, PaintCx, Painted, Tag, VarColor,
	color::Rgba,
	css::{Length, Property},
	gfx::{Dash, Paint, Radii, Rect, Vec2},
	ui,
};

use super::{BUDGET, CHART, MONITOR, Metric, Phase, Request, Why, count};
use crate::{
	FrameStats,
	link::{Request as Top, Shared, Tab},
	view::{Effect, FrontState, Hosts, with_front},
};

/// Height of a frames-table row, in px.
const ROW: f32 = 20.0;
/// Chart scales in ms: the first one above the tallest bar wins.
const SCALES: [f64; 7] = [33.4, 50.0, 100.0, 200.0, 500.0, 1000.0, 5000.0];
/// The chart's colors, in [`Phase::ALL`] order.
const PHASE_VARS: [&str; 7] = [
	"--perf-input",
	"--perf-tick",
	"--perf-style",
	"--perf-layout",
	"--perf-paint",
	"--perf-render",
	"--perf-gpu",
];
/// Where Perfetto's trace viewer lives.
const PERFETTO: &str = "https://ui.perfetto.dev";

/// What the chart painter draws.
#[derive(Default)]
struct Chart {
	/// Each frame's phases, oldest first.
	bars:   Vec<[f32; 7]>,
	/// Ms at the chart's top.
	scale:  f32,
	/// Phase colors.
	colors: [VarColor; 7],
	/// The budget line's color.
	budget: VarColor,
}

/// What one sparkline painter draws.
#[derive(Default)]
struct Spark {
	/// Samples, oldest first.
	values: Vec<f32>,
	/// The value at the top (at least the largest sample).
	top:    f32,
	/// The line's color.
	color:  VarColor,
}

/// One performance-monitor card.
struct Card {
	/// The current value.
	value: NodeId,
	/// The sparkline element.
	spark: NodeId,
	/// Its data.
	data:  Rc<RefCell<Spark>>,
}

/// A frames-table row's cells and what they show.
pub struct Cells {
	/// The cells, one per column.
	spans:    [NodeId; 12],
	/// The row shown, with the recording it came from.
	shown:    Option<(usize, u64)>,
	/// It shows as selected.
	selected: bool,
}

/// The shared frames-table column declarations.
fn frame_labels() -> [std::borrow::Cow<'static, str>; 12] {
	[
		"#".into(),
		tr!("perf.at"),
		tr!("perf.total"),
		tr!("perf.input"),
		tr!("perf.tick"),
		tr!("perf.style"),
		tr!("perf.layout"),
		tr!("perf.paint"),
		tr!("perf.render"),
		tr!("perf.gpu"),
		tr!("perf.restyled_laid_out"),
		tr!("perf.why"),
	]
}

fn frame_columns<'a>(
	labels: &'a [std::borrow::Cow<'static, str>; 12],
) -> [stencil_kit::table::Column<'a>; 12] {
	std::array::from_fn(|i| stencil_kit::table::Column {
		label:    &labels[i],
		class:    "perf-c",
		width:    None,
		grow:     0.0,
		align:    stencil_kit::table::Align::Start,
		sortable: false,
	})
}

/// Builds a row's cells.
fn create_row(
	ui: &mut Document,
	node: NodeId,
	columns: &[stencil_kit::table::ColumnGeometry],
) -> Cells {
	ui.add_class(node, "perf-row");
	stencil_kit::table::row(ui, node);
	let cells = std::array::from_fn(|index| {
		let cell = el(ui, node, Tag::Span, "perf-c");
		stencil_kit::table::cell(ui, cell, columns[index]);
		cell
	});
	Cells { spans: cells, shown: None, selected: false }
}

/// Shared `(take, selected)` state for virtual frame rows.
#[derive(Clone, Default)]
struct FrameSelection(Rc<Cell<(u64, Option<usize>)>>);

/// Shows recorded frame `row` in `node`.
fn fill_row(ui: &mut Document, node: NodeId, slot: &mut Cells, row: usize) {
	let Some(link) = ui.state::<Shared>(ui.root()).cloned() else {
		return;
	};
	let (take, selected_row) = ui
		.state::<FrameSelection>(ui.root())
		.map_or((0, None), |s| s.0.get());
	let link = link.borrow();
	let recorded: &[FrameStats] = &link.model.perf.recorded;
	let selected = selected_row == Some(row);
	if slot.selected != selected {
		slot.selected = selected;
		ui.toggle_class(node, "on", selected);
		ui.set_attr(node, "aria-selected", if selected { "true" } else { "false" });
	}
	if slot.shown == Some((row, take)) {
		return;
	}
	slot.shown = Some((row, take));
	let Some(f) = recorded.get(row) else {
		return;
	};
	let start = recorded.first().map_or_default(|f| f.at);
	let total = super::cost(f);
	ui.toggle_class(node, "over", total > BUDGET);
	let texts = [
		(row + 1).to_string(),
		tr!("perf.value_seconds", value = format!("{:.3}", (f.at - start) / 1000.0)),
		ms(total),
		ms(f.input),
		ms(Phase::Tick.of(f)),
		ms(f.style),
		ms(f.layout),
		ms(f.paint),
		ms(f.render),
		f.gpu.map_or_else(|| "—".to_owned(), ms),
		tr!(
			"perf.restyled_laid_out_values",
			restyled = count(f.restyled),
			laid_out = count(f.laid_out)
		),
		Why::label(f),
	];
	for (cell, text) in slot.spans.iter().zip(texts) {
		ui.set_text(*cell, &text);
	}
}

/// The recorded frames' table.
struct Frames {
	/// The table section.
	root:     NodeId,
	/// Its rows.
	list:     VirtualList,
	/// The selected frame.
	selected: Option<usize>,
	/// Which recording the table shows (bumped per recording).
	take:     u64,
	/// The recording's length when last shown.
	len:      usize,
	/// The recording shown: its length and first frame's time.
	shown:    Option<(usize, u64)>,
	/// Shared row-render state on the document root.
	state:    FrameSelection,
}

/// The summary section's elements.
struct SummaryView {
	/// The section.
	root:   NodeId,
	/// The totals line.
	totals: NodeId,
	/// p50 / p95 / max cells: the total first, then each phase.
	stats:  Vec<[NodeId; 3]>,
	/// Why-chips' counts: input, animation, tick, wake, other.
	why:    [NodeId; 5],
	/// The worst frames' list.
	worst:  NodeId,
}

#[derive(Clone, Copy, Debug)]
struct SelectFrame(usize);

/// The mounted Performance panel.
pub struct Panel {
	/// Its root element.
	pub root:    NodeId,
	/// The record button.
	record:      NodeId,
	/// The trace button.
	trace:       NodeId,
	/// The trace button's label.
	trace_label: NodeId,
	/// The saved trace's line.
	saved:       NodeId,
	/// Its path.
	saved_path:  NodeId,
	/// Its size.
	saved_size:  NodeId,
	/// The trace's error line.
	error:       NodeId,
	/// The toolbar's status.
	status:      NodeId,
	/// Headline numbers: FPS, ms per frame, over budget.
	head:        [NodeId; 3],
	/// The chart element.
	chart:       NodeId,
	/// Its data.
	chart_data:  Rc<RefCell<Chart>>,
	/// The scale's top label.
	axis_top:    NodeId,
	/// The budget line's label.
	axis_budget: NodeId,
	/// Each phase's latest ms in the legend.
	legend:      Vec<NodeId>,
	/// Performance-monitor cards.
	cards:       Vec<Card>,
	/// The recording's summary.
	summary:     SummaryView,
	/// The recorded frames.
	frames:      Frames,
	/// The model version last rendered.
	seen:        u64,
	/// The trace path the saved line shows.
	saved_shown: Option<std::path::PathBuf>,
}

impl Panel {
	/// Mounts the panel into its host.
	pub fn mount(ui: &mut Document, hosts: &Hosts) -> Self {
		let host = hosts.panel(Tab::Performance);
		let reveal_trace = stencil_platform::in_file_manager_label(&tr!("perf.reveal_trace"));
		let [
			mut record,
			mut trace,
			mut trace_label,
			mut saved,
			mut saved_path,
			mut saved_size,
			mut error,
			mut status,
			mut fps,
			mut frame_ms,
			mut dropped,
			mut legend_el,
			mut chart,
			mut axis_top,
			mut axis_budget,
			mut monitor,
			mut summary,
			mut totals,
			mut stats_el,
			mut why_el,
			mut worst,
			mut frames,
			mut head,
			mut scroller,
		] = [NodeId::default(); 24];
		let root = ui!(retain ui, host =>
			<div class="dt-perf">
				<div class="dt-toolbar perf-bar" role="toolbar" aria-label={tr!("perf.performance")}>
					<button ref={&mut record} class="dt-tool perf-rec" title={tr!("perf.record_e", shortcut = stencil_kit::primary_chord("E"))} aria-label={tr!("perf.record")}
						aria-pressed="false"
						on:click={|doc, _| with_front(doc, |_, dt| toggle_recording(dt))}><i:record/></button>
					<button class="dt-tool" title={tr!("perf.clear_e", shortcut = stencil_kit::named_chord(&["shift", "cmd", "e"]))} aria-label={tr!("perf.clear")}
						on:click={|doc, _| with_front(doc, |_, dt| dt.send(Top::Perf(Request::Clear)))}><i:trash/></button>
					<span class="dt-sep" aria-hidden="true"/>
					<button ref={&mut trace} class="perf-trace" aria-pressed="false"
						title={tr!("perf.record_a_perfetto_trace_of_every_thread_of_the_process")}
						on:click={|doc, _| with_front(doc, |_, dt| {
							let on = dt.model().perf.trace.recording.is_none();
							dt.send(Top::Perf(Request::Trace(on)));
						})}><i:activity/><span ref={&mut trace_label}>{tr!("perf.start_trace")}</span></button>
					<span ref={&mut saved} class="perf-saved" hidden="true">
						<span ref={&mut saved_path} class="perf-path"/>
						<span ref={&mut saved_size} class="perf-size"/>
						<button class="dt-tool sm" title={reveal_trace.clone()} aria-label={reveal_trace}
							on:click={|doc, _| with_front(doc, |_, dt| reveal(dt))}><i:folder-open/></button>
						<button class="dt-tool sm" title={tr!("perf.open_ui_perfetto_dev")} aria-label={tr!("perf.open_ui_perfetto_dev")}
							on:click={|doc, _| with_front(doc, |_, dt| dt.effect(Effect::Open(PERFETTO.to_owned())))}><i:globe/></button>
					</span>
					<span ref={&mut error} class="perf-error" hidden="true"/>
					<span class="dt-fill"/>
					<span ref={&mut status} class="perf-status" role="status"/>
				</div>
				<div class="perf-body">
					<section class="perf-live" aria-label={tr!("perf.frames")}>
						<div class="perf-head">
							<span class="perf-big"><b ref={&mut fps}>"0"</b>{tr!("perf.fps")}</span>
							<span class="perf-big"><b ref={&mut frame_ms}>"0"</b>{tr!("perf.ms_frame")}</span>
							<span class="perf-big"><b ref={&mut dropped}>"0"</b>{tr!("perf.over_budget")}</span>
							<span class="dt-fill"/>
							<div ref={&mut legend_el} class="perf-legend"/>
						</div>
						<div class="perf-plot">
							<div ref={&mut chart} class="perf-chart" role="img"
								aria-label={tr!("perf.frame_times_of_the_last_240_frames_stacked_by_phase")}/>
							<span ref={&mut axis_top} class="perf-axis top">{tr!("perf.33_ms")}</span>
							<span ref={&mut axis_budget} class="perf-axis budget">"16.7"</span>
						</div>
					</section>
					<section ref={&mut monitor} class="perf-monitor" aria-label={tr!("perf.performance_monitor")}/>
					<section ref={&mut summary} class="perf-summary" aria-label={tr!("perf.recording_summary")} hidden="true">
						<div ref={&mut totals} class="perf-totals"/>
						<div class="perf-cols">
							<div ref={&mut stats_el} class="perf-stats" role="grid" aria-label={tr!("perf.phases")}>
								<div class="perf-sr head" role="row">
									<span role="columnheader">{tr!("perf.phase")}</span>
									<span role="columnheader">"p50"</span>
									<span role="columnheader">"p95"</span>
									<span role="columnheader">{tr!("perf.max")}</span>
								</div>
							</div>
							<div class="perf-side">
								<h3 class="perf-h">{tr!("perf.why_frames_ran")}</h3>
								<div ref={&mut why_el} class="perf-why"/>
								<h3 class="perf-h">{tr!("perf.slowest_frames")}</h3>
								<div ref={&mut worst} class="perf-worst" role="list"/>
							</div>
						</div>
					</section>
					<section ref={&mut frames} class="perf-frames" aria-label={tr!("perf.recorded_frames")} hidden="true">
						<div ref={&mut head} class="perf-row head"/>
						<div ref={&mut scroller} class="perf-scroll" role="grid" aria-label={tr!("perf.frames")} tabindex="0"/>
					</section>
				</div>
			</div>
		);
		ui.on(root, EventKind::KeyDown, |doc, ev| {
			with_front(doc, |doc, dt| key(doc, dt, ev));
		});

		let chart_data = Rc::new(RefCell::new(Chart { scale: 33.4, ..Chart::default() }));
		ui.set_painted(chart, ChartPainted(Rc::clone(&chart_data)));
		let legend = Phase::ALL
			.iter()
			.map(|phase| {
				let item = el(ui, legend_el, Tag::Span, "perf-key");
				ui.set_attr(item, "data-phase", phase.key());
				el(ui, item, Tag::Span, "perf-sw");
				text(ui, item, "perf-kl", &phase.label());
				text(ui, item, "perf-kv", "0")
			})
			.collect();
		let cards = Metric::ALL
			.iter()
			.map(|metric| {
				let card = el(ui, monitor, Tag::Div, "perf-m");
				ui.set_attr(card, "data-m", metric.key());
				let top = el(ui, card, Tag::Div, "perf-mt");
				el(ui, top, Tag::Span, "perf-sw");
				text(ui, top, "perf-ml", &metric.label());
				let value = text(ui, top, "perf-mv", "—");
				let spark = el(ui, card, Tag::Div, "perf-spark");
				ui.set_attr(spark, "role", "img");
				ui.set_attr(spark, "aria-label", tr!("perf.monitor_chart", metric = metric.label()));
				let data = Rc::new(RefCell::new(Spark::default()));
				ui.set_painted(spark, SparkPainted(Rc::clone(&data)));
				Card { value, spark, data }
			})
			.collect();
		let mut stats = Vec::new();
		for (i, label) in std::iter::once(tr!("perf.total"))
			.chain(Phase::ALL.iter().map(|p| p.label()))
			.enumerate()
		{
			let row = el(ui, stats_el, Tag::Div, "perf-sr");
			ui.set_attr(row, "role", "row");
			let name = el(ui, row, Tag::Span, "perf-sn");
			ui.set_attr(name, "role", "rowheader");
			if i > 0 {
				ui.set_attr(row, "data-phase", Phase::ALL[i - 1].key());
				el(ui, name, Tag::Span, "perf-sw");
			}
			ui.append_text(name, &label);
			let cells = std::array::from_fn(|_| {
				let cell = el(ui, row, Tag::Span, "perf-sv");
				ui.set_attr(cell, "role", "gridcell");
				cell
			});
			stats.push(cells);
		}
		let why = [
			tr!("perf.input"),
			tr!("perf.animation"),
			tr!("perf.tick"),
			tr!("perf.wake"),
			tr!("perf.other"),
		]
		.map(|label| {
			let chip = el(ui, why_el, Tag::Span, "perf-chip");
			ui.append_text(chip, &label);
			text(ui, chip, "perf-chip-n", "0")
		});
		let labels = frame_labels();
		let columns = frame_columns(&labels);
		let (_, list) = stencil_kit::Table::mount_cached(
			ui,
			head,
			scroller,
			&columns,
			ROW,
			"dt-rows",
			"tree-row",
			create_row,
			fill_row,
			|_, _, _| {},
		);
		let frame_state = FrameSelection::default();
		ui.set_state(ui.root(), frame_state.clone());
		ui.on(scroller, EventKind::Click, |doc, ev| {
			let target = ev.target;
			with_front(doc, |doc, dt| {
				let row = dt.panels.perf.frames.list.row_at(doc, target);
				if let Some(row) = row {
					select_frame(doc, dt, row, false);
				}
			});
		});
		ui.on_action(worst, |doc, action: &SelectFrame| {
			let row = action.0;
			with_front(doc, |doc, dt| select_frame(doc, dt, row, true));
			true
		});
		Self {
			root,
			record,
			trace,
			trace_label,
			saved,
			saved_path,
			saved_size,
			error,
			status,
			head: [fps, frame_ms, dropped],
			chart,
			chart_data,
			axis_top,
			axis_budget,
			legend,
			cards,
			summary: SummaryView { root: summary, totals, stats, why, worst },
			frames: Frames {
				root: frames,
				list,
				selected: None,
				take: 0,
				len: 0,
				shown: None,
				state: frame_state,
			},
			seen: u64::MAX,
			saved_shown: None,
		}
	}

	/// Renders what the agent published.
	pub(crate) fn render(ui: &mut Document, dt: &mut FrontState) {
		if dt.view().tab != Tab::Performance {
			return;
		}
		let version = dt.model().perf.version;
		if dt.panels.perf.seen == version {
			return;
		}
		dt.panels.perf.seen = version;
		let link = Rc::clone(&dt.link);
		let link = link.borrow();
		let model = &link.model.perf;
		let p = &mut dt.panels.perf;
		let take = p.frames.take;
		p.toolbar(ui, model);
		p.live(ui, model);
		p.monitor(ui, model);
		p.summary(ui, model);
		p.frames.state.0.set((p.frames.take, p.frames.selected));
		let refill = p.frames.take != take;
		drop(link);
		if refill {
			dt.panels.perf.frames.list.refill(ui, fill_row);
		}
	}

	/// The toolbar: recording and trace state.
	fn toolbar(&mut self, ui: &mut Document, model: &super::Model) {
		let recording = model.recording.is_some();
		ui.toggle_class(self.record, "on", recording);
		ui.set_attr(self.record, "aria-pressed", if recording { "true" } else { "false" });
		let status = model
			.recording
			.map_or_default(|n| tr!("perf.recording", frames = count(n)));
		ui.set_text(self.status, &status);
		ui.toggle_class(self.status, "on", recording);
		let tracing = model.trace.recording.is_some();
		ui.toggle_class(self.trace, "on", tracing);
		ui.set_attr(self.trace, "aria-pressed", if tracing { "true" } else { "false" });
		ui.set_text(
			self.trace_label,
			&if tracing {
				tr!("perf.stop_trace")
			} else {
				tr!("perf.start_trace")
			},
		);
		let saved = model.trace.saved.as_ref().filter(|_| !tracing);
		set_hidden(ui, self.saved, saved.is_none());
		if let Some(saved) = saved
			&& self.saved_shown.as_ref() != Some(&saved.path)
		{
			self.saved_shown = Some(saved.path.clone());
			let name = saved
				.path
				.file_name()
				.map_or_else(|| saved.path.display().to_string(), |n| n.to_string_lossy().into_owned());
			ui.set_text(self.saved_path, &name);
			ui.set_attr(self.saved_path, "title", saved.path.display().to_string());
			let size = tr!("perf.saved_size", size = bytes(saved.bytes), events = count(saved.events));
			ui.set_text(self.saved_size, &size);
		}
		let error = model.trace.error.as_deref();
		set_hidden(ui, self.error, error.is_none());
		ui.set_text(self.error, error.unwrap_or(""));
	}

	/// The headline numbers, the chart and the legend.
	fn live(&self, ui: &mut Document, model: &super::Model) {
		ui.set_text(self.head[0], &format!("{:.0}", model.fps));
		ui.set_text(self.head[1], &ms(model.frame_ms));
		ui.set_text(self.head[2], &count(model.dropped));
		ui.toggle_class(self.head[2], "bad", model.dropped > 0);
		let tallest = model
			.chart
			.iter()
			.map(|bar| bar.iter().map(|v| f64::from(*v)).sum::<f64>())
			.fold(0.0, f64::max);
		let scale = SCALES
			.iter()
			.copied()
			.find(|s| *s >= tallest)
			.unwrap_or(SCALES[SCALES.len() - 1]);
		{
			let mut chart = self.chart_data.borrow_mut();
			chart.bars.clear();
			chart.bars.extend_from_slice(&model.chart);
			#[expect(clippy::cast_possible_truncation, reason = "a scale needs no f64 precision")]
			let scale = scale as f32;
			chart.scale = scale;
		}
		ui.mark_paint(self.chart);
		ui.set_text(self.axis_top, &tr!("perf.value_ms", value = format!("{scale:.0}")));
		let budget = (1.0 - BUDGET / scale) * 100.0;
		ui.style(self.axis_budget)
			.set(Property::Top, Length::Percent(((budget * 100.0).round() / 100.0) as f32));
		let last = model.chart.last().copied().unwrap_or_default();
		for (node, v) in self.legend.iter().zip(last) {
			ui.set_text(*node, &ms(f64::from(v)));
		}
	}

	/// The performance monitor's cards.
	fn monitor(&self, ui: &mut Document, model: &super::Model) {
		for ((card, metric), series) in self.cards.iter().zip(Metric::ALL).zip(&model.monitor) {
			let value = series
				.last()
				.map_or_else(|| "—".to_owned(), |v| metric.format(*v));
			ui.set_text(card.value, &value);
			{
				let mut spark = card.data.borrow_mut();
				spark.values.clear();
				spark.values.extend_from_slice(series);
				let floor = if metric == Metric::Fps { 60.0 } else { 1.0 };
				spark.top = series.iter().copied().fold(floor, f32::max) * 1.15;
			}
			ui.mark_paint(card.spark);
		}
	}

	/// The recording's summary and the frames table's length.
	fn summary(&mut self, ui: &mut Document, model: &super::Model) {
		let s = &self.summary;
		let Some(summary) = model.summary.as_ref() else {
			set_hidden(ui, s.root, true);
			set_hidden(ui, self.frames.root, true);
			if self.frames.shown.take().is_some() {
				ui.reconcile_children(
					s.worst,
					std::iter::empty::<(NodeId, usize, ())>(),
					|_, _, _, _| unreachable!(),
					|_, _, _, _| {},
				);
				self.frames.len = 0;
				self.frames.selected = None;
				self.frames.list.set_len(ui, 0);
			}
			return;
		};
		set_hidden(ui, s.root, false);
		set_hidden(ui, self.frames.root, model.recorded.is_empty());
		let summary_key = if summary.truncated {
			"perf.summary_truncated"
		} else {
			"perf.summary"
		};
		let totals = tr!(
			summary_key,
			frames = count(summary.frames),
			seconds = format!("{:.2}", summary.span / 1000.0),
			fps = format!("{:.1}", summary.fps),
			dropped = count(summary.dropped),
			restyled = count(summary.restyled),
			laid_out = count(summary.laid_out),
		);
		ui.set_text(s.totals, &totals);
		for (cells, stat) in s
			.stats
			.iter()
			.zip(std::iter::once(&summary.total).chain(&summary.phases))
		{
			for (cell, v) in cells.iter().zip([stat.p50, stat.p95, stat.max]) {
				ui.set_text(*cell, &ms(v));
			}
			ui.toggle_class(cells[1], "bad", stat.p95 > BUDGET);
		}
		let why = summary.why;
		for (node, n) in s
			.why
			.iter()
			.zip([why.input, why.animation, why.tick, why.wake, why.other])
		{
			ui.set_text(*node, &count(n));
		}
		let worst = s.worst;
		let first = model.recorded.first().map_or_default(|f| f.at);
		let shown = Some((model.recorded.len(), first.to_bits()));
		if self.frames.shown != shown {
			self.frames.shown = shown;
			let total_max = summary.total.max.max(0.001);
			let rows: Vec<_> = summary
				.worst
				.iter()
				.filter_map(|&i| model.recorded.get(i).map(|f| (worst, i, f)))
				.collect();
			ui.reconcile_children(
				worst,
				rows,
				|doc, parent, &i, f| {
					let item = el(doc, parent, Tag::Button, "perf-w");
					doc.set_attr(item, "role", "listitem");
					doc.set_attr(item, "data-frame", i.to_string());
					let label = tr!(
						"perf.worst_frame",
						number = i + 1,
						seconds = format!("{:.3}", (f.at - first) / 1000.0),
						duration = ms(super::cost(f)),
						reason = Why::label(f)
					);
					doc.set_attr(item, "aria-label", label.clone());
					doc.set_attr(item, "title", label);
					text(doc, item, "perf-wn", &tr!("perf.frame_number", number = i + 1));
					let bar = el(doc, item, Tag::Span, "perf-wb");
					doc.style(bar)
						.set(Property::Width, frame_width(super::cost(f), total_max));
					text(doc, item, "perf-wv", &tr!("perf.value_ms", value = ms(super::cost(f))));
					doc.on_event(item, EventKind::Click, move |doc, _| {
						doc.emit(item, SelectFrame(i));
					});
					item
				},
				|doc, item, &i, f| {
					let label = tr!(
						"perf.worst_frame",
						number = i + 1,
						seconds = format!("{:.3}", (f.at - first) / 1000.0),
						duration = ms(super::cost(f)),
						reason = Why::label(f)
					);
					doc.set_attr(item, "aria-label", label.clone());
					doc.set_attr(item, "title", label);
					let children = doc.children(item).to_vec();
					if let Some(&wn) = children.first() {
						doc.set_text(wn, &tr!("perf.frame_number", number = i + 1));
					}
					if let Some(&bar) = children.get(1) {
						doc.style(bar)
							.set(Property::Width, frame_width(super::cost(f), total_max));
					}
					if let Some(&wv) = children.get(2) {
						doc.set_text(wv, &tr!("perf.value_ms", value = ms(super::cost(f))));
					}
				},
			);
			self.frames.take += 1;
			self.frames.len = model.recorded.len();
			self.frames.selected = None;
			self.frames.list.set_len(ui, model.recorded.len());
		}
	}
}

/// Starts or stops the recording (the record button, ⌘E).
fn toggle_recording(dt: &mut FrontState) {
	let on = dt.model().perf.recording.is_none();
	dt.send(Top::Perf(Request::Record(on)));
}

/// Reveals the saved trace in Finder / Explorer.
fn reveal(dt: &mut FrontState) {
	let path = dt.model().perf.trace.saved.as_ref().map(|s| s.path.clone());
	if let Some(path) = path {
		dt.effect(Effect::Reveal(path));
	}
}

/// The panel's keys: ⌘E records, ⇧⌘E clears, ↑↓ move through frames.
fn key(ui: &mut Document, dt: &mut FrontState, ev: &mut Event) {
	let Some(key) = ev.key else {
		return;
	};
	let cmd = ev.mods.primary;
	let handled = match key {
		Key::Char(c) if cmd && c.eq_ignore_ascii_case(&'e') => {
			if ev.mods.shift {
				dt.send(Top::Perf(Request::Clear));
			} else {
				toggle_recording(dt);
			}
			true
		},
		Key::Down | Key::Up if ui.closest(ev.target, ".perf-scroll").is_some() => {
			let len = dt.panels.perf.frames.len;
			let at = dt.panels.perf.frames.selected;
			let next = match (key, at) {
				(_, None) => 0,
				(Key::Down, Some(i)) => (i + 1).min(len.saturating_sub(1)),
				(_, Some(i)) => i.saturating_sub(1),
			};
			if len > 0 {
				select_frame(ui, dt, next, true);
			}
			true
		},
		_ => false,
	};
	if handled {
		ev.prevent();
		ev.stop();
	}
}

/// Selects recorded frame `row`, scrolling it into view when `scroll`.
fn select_frame(ui: &mut Document, dt: &mut FrontState, row: usize, scroll: bool) {
	dt.panels.perf.frames.selected = Some(row);
	dt.panels
		.perf
		.frames
		.state
		.0
		.set((dt.panels.perf.frames.take, Some(row)));
	if scroll {
		dt.panels
			.perf
			.frames
			.list
			.reveal(ui, row, stencil_ui::ScrollBlock::Center);
	}
	dt.panels.perf.frames.list.refill(ui, fill_row);
}

/// The chart's painted content: stacked bars right-aligned (newest at the
/// right), the 60 Hz budget as a dashed line (above the box when off scale).
struct ChartPainted(Rc<RefCell<Chart>>);

impl Painted for ChartPainted {
	fn ink(
		&self,
		_border_box: stencil_ui::PxRect<stencil_ui::LocalPx>,
	) -> Option<stencil_ui::PxRect<stencil_ui::LocalPx>> {
		None
	}

	fn paint(&mut self, cx: &mut PaintCx<'_>) {
		let mut chart = self.0.borrow_mut();
		let chart = &mut *chart;
		for (color, var) in chart.colors.iter_mut().zip(PHASE_VARS) {
			color.sync(cx.style, var);
		}
		chart.budget.sync(cx.style, "--perf-budget");
		let r = cx.content.raw();
		if r.w <= 0.0 || r.h <= 0.0 || chart.scale <= 0.0 {
			return;
		}
		let slot = meter::slot_width(r.w, CHART);
		let gap = if slot >= 3.0 { 1.0 } else { 0.0 };
		let px = r.h / chart.scale;
		let fallback = Rgba::new(0.5, 0.5, 0.5, 1.0);
		let paints: [Paint; 7] = std::array::from_fn(|i| Paint::Solid(chart.colors[i].get(fallback)));
		for (i, bar) in chart.bars.iter().enumerate() {
			let x = meter::right_aligned(r.right(), slot, chart.bars.len(), i);
			let mut y = r.bottom();
			for (v, paint) in bar.iter().zip(&paints) {
				let h = meter::segment_height(*v, px, y - r.y);
				if h <= 0.0 {
					continue;
				}
				cx.scene
					.fill(Rect::new(x, y - h, (slot - gap).max(0.5), h), Radii::all(0.0), paint);
				y -= h;
			}
		}
		#[expect(clippy::cast_possible_truncation, reason = "a ms value needs no f64 precision")]
		let y = (BUDGET as f32).mul_add(-px, r.bottom()).round() + 0.5;
		let dash = Dash { pattern: vec![3.0, 3.0], offset: 0.0 };
		let paint = Paint::Solid(chart.budget.get(fallback));
		cx.scene.stroke(
			&[Vec2::new(r.x, y), Vec2::new(r.right(), y)],
			1.0,
			&paint,
			Some(dash),
			false,
		);
	}
}

/// A sparkline's painted content: the samples as a line, newest at the
/// right edge (its stroke reaching past the box).
struct SparkPainted(Rc<RefCell<Spark>>);

impl Painted for SparkPainted {
	fn ink(
		&self,
		_border_box: stencil_ui::PxRect<stencil_ui::LocalPx>,
	) -> Option<stencil_ui::PxRect<stencil_ui::LocalPx>> {
		None
	}

	fn paint(&mut self, cx: &mut PaintCx<'_>) {
		let mut spark = self.0.borrow_mut();
		spark.color.sync(cx.style, "--perf-line");
		let r = cx.content.raw();
		if spark.values.len() < 2 || r.w <= 0.0 || r.h <= 0.0 || spark.top <= 0.0 {
			return;
		}
		let step = meter::slot_width(r.w, MONITOR - 1);
		let inner = r.h - 2.0;
		let points: Vec<Vec2> = spark
			.values
			.iter()
			.enumerate()
			.map(|(i, v)| {
				let x = meter::right_aligned(r.right(), step, spark.values.len() - 1, i);
				Vec2::new(x, r.bottom() - 1.0 - meter::fraction(*v, spark.top) * inner)
			})
			.collect();
		let color = spark.color.get(Rgba::new(0.2, 0.5, 1.0, 1.0));
		let area = Paint::Solid(color.with_alpha(color.a() * 0.12));
		for &[a, b] in points.array_windows() {
			let top = a[1].min(b[1]);
			cx.scene
				.fill(Rect::new(a[0], top, b[0] - a[0], r.bottom() - top), Radii::all(0.0), &area);
		}
		cx.scene
			.stroke(&points, 1.25, &Paint::Solid(color), None, false);
	}
}

/// A `tag.class` element appended to `parent`.
pub(crate) fn el(ui: &mut stencil_ui::Document, parent: NodeId, tag: Tag, class: &str) -> NodeId {
	let node = ui.create(tag);
	if !class.is_empty() {
		ui.add_class(node, class);
	}
	ui.append(parent, node);
	node
}

/// A `span.class` holding `text`, appended to `parent`.
pub(crate) fn text(
	ui: &mut stencil_ui::Document,
	parent: NodeId,
	class: &str,
	text: &str,
) -> NodeId {
	let node = el(ui, parent, Tag::Span, class);
	ui.append_text(node, text);
	node
}

/// Sets or removes `hidden`.
pub(crate) fn set_hidden(ui: &mut stencil_ui::Document, node: NodeId, hidden: bool) {
	if hidden {
		ui.set_attr(node, "hidden", true);
	} else {
		ui.remove_attr(node, "hidden");
	}
}

fn frame_width(cost: f64, total_max: f64) -> Length {
	let width = (cost / total_max * 100.0).clamp(2.0, 100.0);
	Length::Percent((width * 10.0).round_ties_even() as f32 / 10.0)
}

/// Ms with precision for their size (`0.42`, `4.2`, `42`).
pub(crate) fn ms(v: f64) -> String {
	if v >= 100.0 {
		format!("{v:.0}")
	} else if v >= 10.0 {
		format!("{v:.1}")
	} else {
		format!("{v:.2}")
	}
}

/// A byte count (`512 B`, `12.3 KB`, `4.1 MB`).
pub(crate) fn bytes(n: u64) -> String {
	#[expect(clippy::cast_precision_loss, reason = "a display value")]
	let v = n as f64;
	if v >= 1024.0 * 1024.0 * 1024.0 {
		tr!("perf.bytes_gb", size = format!("{:.2}", v / (1024.0 * 1024.0 * 1024.0)))
	} else if v >= 1024.0 * 1024.0 {
		tr!("perf.bytes_mb", size = format!("{:.1}", v / (1024.0 * 1024.0)))
	} else if v >= 1024.0 {
		tr!("perf.bytes_kb", size = format!("{:.1}", v / 1024.0))
	} else {
		tr!("perf.bytes_b", size = n)
	}
}
