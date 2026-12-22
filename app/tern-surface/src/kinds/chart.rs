//! `chart` (`docs/src/elements/motion.md`): series data drawn natively,
//! the usage heatmap and app dashboards.
//!
//! DOM:
//! - `div.sf-chart[data-kind][data-size](role=figure)`, the fill color in
//!   `--chart-c` (the `token` prop as a span of it draws).
//! - heatmap: `div.hm > [div.mls > span.ml (month labels, placed by `--at` =
//!   column index), div.grid > [div.rls > span.rl (row labels), div.wk (one per
//!   column, `--x` = its index for the column-staggered fade-in) >
//!   span.c[data-l=n|0..4] (titled with its tip)]]`: flex rows and columns, no
//!   grid placement.
//! - single linear bars/spark: `div.bars > [span.b (one per value: `--v` =
//!   where it sits in the domain, 0–1, titled, `data-tone` = its `tone`),
//!   span.mk (one per mark, a dashed line across at `--v`, titled,
//!   `data-tone`)]`. The domain ([`domain`]) runs from `min` (default 0) to
//!   `max` (default the largest value or mark).
//! - several or log bars: legend and axes as for lines, with `div.bars` in the
//!   plot. A category band holds one slot per series (one shared slot when
//!   stacked), with `span.b` from `--base` up by `--v` in each slot.
//! - `yLog` adds `div.ya > span.y` beside the plot, gridlines at its ticks.
//! - line/area: `[div.lg > span.lgi… > [i.dot, span.t]] (the legend, several
//!   series only), div.ln > [div.pc > [div.plot > [div.gl > i.g… (gridlines at
//!   `--g`), svg.sv > [defs > linearGradient.ag#ga<i> > stop.s0 + stop.s1,
//!   g.se… > [path.fa (the area), path.st (the line)]], span.end… (each series'
//!   last point at `--x`/`--v`), div.ov > [span.col… (a hover band per point,
//!   titled, from `--x0` to `--x1`, its point at `--px`) > [i.vl, i.pd…
//!   (`--v`)], span.mk… (over the bands)]]], div.xl > span.x[.s|.e]… (`--x`)],
//!   [div.sd > span.lv (the last value, at `--v`)]]`. Every series' parts carry
//!   its color in `--sc`. The domain is [`span`]'s.
//! - donut: `div.dn > [div.fig > [div.ring > [svg.dv[.rd] > [circle.tr,
//!   circle.sg… (titled, `--sc`)], div.ctr > span.tot], span.cap], div.leg >
//!   div.lr… (titled, `--sc`) > [i.dot, span.t, span.v]]`.
//! - scatter: `[div.sc > [div.ya (the y labels' column, `--plot-h` the plot's
//!   drawn height) > [span.yn (the y axis name), span.y… (`--v`)], div.pc >
//!   [div.plot > [div.gl > [i.gy… (`--v`), i.gx… (`--x`)], svg.sv > path.fl
//!   (the frontier), div.ov > span.pt… (a dot: `--x`/`--v` its place, `--r` its
//!   radius in px, `--sc` its group's color; titled, `data-item` = its `id`;
//!   `.fr` on the frontier, `.dim` off it, `.sel` the selected one), div.lb >
//!   span.pl… (a dot's label at `--lx`/`--ly` px, `.lf` left of its dot, `.hid`
//!   dropped for overlapping a kept one, `.sel`) > [span.tg[data-tone],
//!   span.lt]], div.xl > [span.xn (the x axis name), span.x… (`--x`)]]], div.lg
//!   (the groups) > span.lgi… > [i.dot, span.t]]`. Axes are [`Axis`]'s, the
//!   frontier [`frontier`]'s; [`fit`] draws the frontier in the plot's px,
//!   places the labels ([`callouts`]) and hides the ticks the axis names cover.
//! - `div.sum`: the summary line.
//!
//! A heatmap is rebuilt when its props change: it is small (a year is 371
//! cells) and changes rarely. Bars and sparks update in place, because live
//! series (a job's req/s) change every second: each bar keeps its element,
//! so only bars added since the last frame play the entrance, and the rest
//! ease to their new height. Lines, areas and donuts keep their drawn parts
//! too while the number of series (or segments) stays: their arrival plays
//! once. A line's coordinates are its box's px ([`fit`] rewrites them when
//! the box changes size), so strokes and dots stay round at any aspect.
//! A scatter keeps its dots, labels and legend chips by index (only added
//! ones play their arrival) and redraws its ticks and gridlines.

use std::fmt::Write as _;

use serde_json::{Value, json};
use stencil_kit::components::meter::{arcs, at, domain, nice_ticks, paths, place, span, ticks};
use stencil_math::{DVec2, Size};
use stencil_term::Node;
use stencil_ui::{Document, Event, EventKind, NodeId, SvgElement, Tag, css::Length};

use crate::{
	props::Props,
	text::{self, Span},
	tokens,
	view::{self, Cx, FitWhen, Mounted, Pass, State},
};

/// Removes non-pseudo children of `el` when switching chart shapes or kinds.
fn clear_el(ui: &mut Document, el: NodeId) {
	for c in ui.children(el).to_vec() {
		if ui.node(c).pseudo.is_none() {
			ui.remove(c);
		}
	}
}

/// Builds or rebuilds a chart.
pub fn render_chart(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, pass: Pass) {
	let el = m.el;
	if pass.first {
		// A scatter's dot with an `id` selects it; nothing else carries one.
		let id = node.id().to_owned();
		cx.on(el, EventKind::Click, move |st: &mut State, ui, e: &mut Event| {
			let item = ui
				.inclusive_ancestors(e.target)
				.take_while(|&n| n != el)
				.find_map(|n| {
					ui.attr(n, "data-item")
						.and_then(|v| v.text())
						.map(|v| v.into_owned())
				});
			let Some(item) = item else { return };
			e.stop();
			st.event(json!({ "ev": "select", "id": id, "item": item }));
		});
	}
	let p = Props(node.props());
	let ui = &mut *cx.ui;
	let kind: &'static str = match p.str("kind") {
		Some("bars") => "bars",
		Some("spark") => "spark",
		Some("line") => "line",
		Some("area") => "area",
		Some("donut") => "donut",
		Some("scatter") => "scatter",
		_ => "heatmap",
	};
	let size: &'static str = match p.str("size") {
		Some("sm") => "sm",
		Some("lg") => "lg",
		_ => "md",
	};
	ui.set_attr(el, "data-kind", kind);
	ui.set_attr(el, "data-size", p.str("size").unwrap_or("md").to_owned());
	ui.set_attr(el, "role", "figure");
	let color = match p.str("token") {
		None | Some("accent") => ACCENT,
		Some(token) => tokens::fill_color(token).unwrap_or("var(--accent)"),
	};
	ui.style(el).var("--chart-c", color);
	// The summary is drawn afresh under whatever the chart keeps.
	for child in ui.children(el).to_vec() {
		if ui.has_class(child, "sum") {
			ui.remove(child);
		}
	}
	match kind {
		"heatmap" => {
			*m.state::<Drawn>() = Drawn::None;
			// The grid keeps its cells ([`heatmap`]).
			let kept = ui
				.children(el)
				.first()
				.copied()
				.filter(|&first| ui.has_class(first, "hm"));
			if kept.is_none() {
				clear_el(ui, el);
			}
			heatmap(ui, el, kept, p);
		},
		"bars" if p.flag("yLog") || several(p) => columns(ui, el, m, p),
		"bars" | "spark" => {
			*m.state::<Drawn>() = Drawn::None;
			// Bars keep their box ([`bars`]).
			let kept = ui
				.children(el)
				.first()
				.copied()
				.filter(|&first| ui.has_class(first, "bars"));
			if kept.is_none() {
				clear_el(ui, el);
			}
			bars(ui, el, kept, p);
		},
		"line" | "area" => plot(ui, el, m, kind, p),
		"scatter" => scatter(ui, el, m, p),
		_ => donut(ui, el, m, size, p),
	}
	m.fit = matches!(kind, "line" | "area" | "scatter").then_some(FitWhen {
		resize: true,
		box_size: true,
		..FitWhen::default()
	});
	let summary = p.text("summary");
	if summary.is_empty() {
		ui.remove_attr(el, "aria-label");
	} else {
		ui.set_attr(el, "aria-label", text::plain(&summary));
		let sum = ui.create(Tag::Div);
		ui.add_class(sum, "sum");
		text::render(ui, sum, &summary);
		ui.append(el, sum);
	}
}

/// Redraws a line or area chart's lines, or a scatter's frontier and labels,
/// in its plot's px once layout has sized it (and again whenever that size
/// changes).
pub fn fit(cx: &mut Cx<'_>, m: &mut Mounted) {
	match m.state::<Drawn>() {
		Drawn::Plot(d) => fit_plot(&mut *cx.ui, d),
		Drawn::Scatter(d) => fit_scatter(&mut *cx.ui, d),
		Drawn::None | Drawn::Donut(_) | Drawn::Bars(_) => {},
	}
}

/// [`fit`] for a line or area chart.
fn fit_plot(ui: &mut Document, d: &mut Plot) {
	if !ui.contains(d.svg) {
		return;
	}
	// Window px; the drawing's user units are the svg's own CSS px.
	let zoom = ui.current_zoom(d.svg).max(f32::EPSILON);
	let s = ui.box_size(d.svg);
	let size = s / zoom;
	if size == d.size {
		return;
	}
	d.size = size;
	let (w, h) = (size.w, size.h);
	ui.set_attr(d.svg, "viewBox", format!("0 0 {w:.2} {h:.2}"));
	let (w, h) = (f64::from(w), f64::from(h));
	let base = (1.0 - d.base) * h;
	for (part, pts) in d.parts.iter().zip(&d.pts) {
		let (line, area) = paths(pts, w, h, base);
		ui.set_attr(part.stroke, "d", line);
		if let Some(fill) = part.fill {
			ui.set_attr(fill, "d", area);
		}
	}
}

/// The accent a chart draws in by default (omp's own when its theme sets one).
const ACCENT: &str = "var(--omp-accent, var(--accent))";

/// The colors series take in order when they name no `token`: the chart's
/// own, then the categorical palette `.sf-chart` defines.
const PALETTE: &[&str] = &[
	"var(--chart-c)",
	"var(--chart-2)",
	"var(--chart-3)",
	"var(--chart-4)",
	"var(--chart-5)",
	"var(--chart-6)",
	"var(--chart-7)",
	"var(--chart-8)",
	"var(--chart-9)",
	"var(--chart-10)",
];

/// Where the gridlines sit, 0 at the baseline to 1 at the top.
const GRID: [f64; 4] = [0.0, 1.0 / 3.0, 2.0 / 3.0, 1.0];

/// At most this many x labels show; more are thinned evenly.
const TICKS: usize = 8;

/// A donut's ring radius in its 100-unit box.
const RING: f64 = 40.0;

/// The gap between two donut segments, in hundredths of the ring.
const GAP: f64 = 1.2;

/// What a line, area, donut or scatter keeps between frames (bars keep their
/// box in the DOM, a heatmap nothing).
#[derive(Default)]
enum Drawn {
	#[default]
	None,
	Plot(Plot),
	Donut(Donut),
	Bars(Bars),
	Scatter(Scatter),
}

/// What a line or area chart is built for: another shape rebuilds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Shape {
	kind:   &'static str,
	series: usize,
	/// Several series (`values` arrays): a legend, no last-value label.
	multi:  bool,
	/// The last value is labelled beside the plot.
	label:  bool,
	log:    bool,
}

/// A drawn line or area chart.
struct Plot {
	shape: Shape,
	axis:  Option<LogGrid>,
	svg:   NodeId,
	/// Marks and hover bands, redrawn on every change.
	ov:    NodeId,
	/// X labels, redrawn on every change.
	xl:    NodeId,
	lv:    Option<NodeId>,
	parts: Vec<Part>,
	/// Each series' points: x and value, 0–1 (`None`: a gap).
	pts:   Vec<Vec<Option<DVec2>>>,
	/// Where zero sits, 0–1: what areas fill down to.
	base:  f64,
	/// The svg's size its paths were drawn for (CSS px); zero until [`fit`].
	size:  Size,
}

/// One series' elements.
struct Part {
	chip:   Option<[NodeId; 2]>,
	group:  NodeId,
	grad:   Option<NodeId>,
	fill:   Option<NodeId>,
	stroke: NodeId,
	end:    NodeId,
}

/// A drawn donut.
struct Donut {
	svg:  NodeId,
	segs: Vec<NodeId>,
	/// Legend rows: the row, its label, its value.
	rows: Vec<[NodeId; 3]>,
	tot:  NodeId,
	cap:  NodeId,
}

/// One series of a line or area chart.
struct Line<'a> {
	label:  &'a str,
	color:  &'static str,
	/// Each point's value (`None`: a gap in the line) and own tooltip.
	points: Vec<(Option<f64>, Option<&'a str>)>,
}

/// The intensity step of a 0–1 value: 0 for none, then four steps of the fill.
fn level(v: f64) -> u8 {
	match v {
		v if v <= 0.0 => 0,
		v if v <= 0.25 => 1,
		v if v <= 0.5 => 2,
		v if v <= 0.75 => 3,
		_ => 4,
	}
}

/// Appends a `span.<class>` with plain text.
fn label(ui: &mut Document, parent: NodeId, class: &str, content: &str) -> NodeId {
	let s = ui.create(Tag::Span);
	ui.add_class(s, class);
	text::render(ui, s, &[Span::plain(content)]);
	ui.append(parent, s);
	s
}

/// Appends a `<tag class>` to `parent`.
fn child(ui: &mut Document, parent: NodeId, tag: Tag, class: &str) -> NodeId {
	let c = ui.create(tag);
	ui.add_class(c, class);
	ui.append(parent, c);
	c
}

/// Draws the heatmap grid into `el`, on `kept` (the `div.hm` drawn last
/// time) when given: its month labels, row labels, week columns and their
/// cells each keep their element by place, so a cell under the pointer
/// keeps its tooltip as the values move.
fn heatmap(ui: &mut Document, el: NodeId, kept: Option<NodeId>, p: Props<'_>) {
	let cells = p.arr("cells");
	let tips = p.arr("tips");
	let rows = p.arr("rows");
	let ncols = cells
		.iter()
		.map(|r| r.as_array().map_or_default(Vec::len))
		.max()
		.unwrap_or(0);
	let hm = kept.unwrap_or_else(|| {
		let hm = child(ui, el, Tag::Div, "hm");
		child(ui, hm, Tag::Div, "mls");
		child(ui, hm, Tag::Div, "grid");
		hm
	});
	let &[mls, grid] = ui.children(hm) else {
		return;
	};
	let months = p
		.arr("cols")
		.iter()
		.filter_map(|col| Some((col.get("at")?.as_u64()?, col.get("label")?.as_str()?)));
	for (ml, (at, text)) in view::keyed_rows(ui, mls, months.enumerate(), mount_span("ml")) {
		text::render(ui, ml, &[Span::plain(text)]);
		ui.style(ml)
			.var("--at", u32::try_from(at).unwrap_or(u32::MAX));
	}
	// The row labels' lane (`None`) first, then a lane per week.
	let lanes = (0..=ncols).map(|i| (i.checked_sub(1), i.checked_sub(1)));
	let lanes = view::keyed_rows(ui, grid, lanes, |doc, x| {
		let lane = doc.create(Tag::Div);
		doc.add_class(lane, if x.is_some() { "wk" } else { "rls" });
		lane
	});
	for (lane, x) in lanes {
		let Some(x) = x else {
			let names =
				(0..cells.len()).map(|y| (y, rows.get(y).and_then(Value::as_str).unwrap_or("")));
			for (rl, name) in view::keyed_rows(ui, lane, names, mount_span("rl")) {
				text::render(ui, rl, &[Span::plain(name)]);
			}
			continue;
		};
		ui.style(lane).var("--x", x);
		let week = cells.iter().enumerate().map(|(y, row)| {
			let l = row
				.get(x)
				.and_then(Value::as_f64)
				.map_or_else(|| "n".to_owned(), |v| level(v).to_string());
			let tip = tips.get(y).and_then(|t| t.get(x)).and_then(Value::as_str);
			(y, (l, tip))
		});
		for (c, (l, tip)) in view::keyed_rows(ui, lane, week, mount_span("c")) {
			ui.set_attr(c, "data-l", l);
			set_title(ui, c, tip);
		}
	}
}

/// Mounts a keyed row as a `span.<class>` ([`view::keyed_rows`]).
fn mount_span<V>(class: &'static str) -> impl FnMut(&mut stencil_ui::Document, &V) -> NodeId {
	move |doc, _| {
		let s = doc.create(Tag::Span);
		doc.add_class(s, class);
		s
	}
}

/// The value of series item or mark `item`: its `value`, or the item itself
/// when it is a plain number (a table's spark cell sends bare values).
fn value_of(item: &Value) -> Option<f64> {
	item
		.as_f64()
		.or_else(|| item.get("value").and_then(Value::as_f64))
}

/// Item `item`'s own tooltip, its `title`.
fn title_of(item: &Value) -> Option<&str> {
	item.get("title").and_then(Value::as_str)
}

/// The color series `i` (`item`) draws in: its `token`, else the palette's.
fn color_of(item: &Value, i: usize) -> &'static str {
	match item.get("token").and_then(Value::as_str) {
		Some("accent") => ACCENT,
		token => token
			.and_then(tokens::fill_color)
			.unwrap_or(PALETTE[i % PALETTE.len()]),
	}
}

/// `v` short enough for a label: three significant digits or so, thousands
/// as `k`, millions `M`, billions `B`, a true minus sign.
fn compact(v: f64) -> String {
	let a = v.abs();
	let (n, suffix) = match a {
		a if a >= 1e9 => (v / 1e9, "B"),
		a if a >= 1e6 => (v / 1e6, "M"),
		a if a >= 1e3 => (v / 1e3, "k"),
		_ => (v, ""),
	};
	let digits = if n.abs() >= 100.0 {
		0
	} else if n.abs() >= 10.0 || !suffix.is_empty() {
		1
	} else {
		2
	};
	let mut s = format!("{n:.digits$}");
	if s.contains('.') {
		let keep = s.trim_end_matches('0').trim_end_matches('.').len();
		s.truncate(keep);
	}
	if s == "-0" {
		"0".clone_into(&mut s);
	}
	format!("{}{suffix}", s.replacen('-', "−", 1))
}

/// `v` ([`compact`]) with `unit`: a currency symbol (`$`, `€`, `£`, `¥`)
/// leads it (`$51.4`, `−$3`), `%`, `×` and `°` attach after it, words follow
/// a space.
fn with_unit(v: f64, unit: Option<&str>) -> String {
	unit_label(compact(v), unit)
}

/// Very small positive samples must not read as zero on a log axis.
fn plot_value(v: f64, unit: Option<&str>, log: bool) -> String {
	if log && v < 0.01 {
		unit_label(format!("{v:.2e}"), unit)
	} else {
		with_unit(v, unit)
	}
}

fn unit_label(n: String, unit: Option<&str>) -> String {
	match unit {
		None | Some("") => n,
		Some(u @ ("$" | "€" | "£" | "¥")) => match n.strip_prefix('−') {
			Some(abs) => format!("−{u}{abs}"),
			None => format!("{u}{n}"),
		},
		Some(u) if u.starts_with(['%', '×', '°']) => format!("{n}{u}"),
		Some(u) => format!("{n} {u}"),
	}
}

/// A plot's domain in drawing units. Zero is the baseline on a log scale,
/// never a sample. Transform the two bounds only once per frame.
#[derive(Clone, Copy)]
struct Scale {
	domain: Option<(f64, f64)>,
	log:    bool,
}

impl Scale {
	fn new(
		p: Props<'_>,
		axis: Option<LogGrid>,
		ui: &mut Document,
		values: impl Iterator<Item = f64>,
		bars: bool,
	) -> Self {
		let values = values.chain(p.arr("marks").iter().filter_map(value_of));
		let (min, max) = (p.num("min"), p.num("max"));
		let Some(axis) = axis else {
			let domain = if bars {
				domain(min, max, values)
			} else {
				span(min, max, values)
			};
			return Self { domain, log: false };
		};
		let min = min.filter(|v| *v > 0.0);
		let max = max.filter(|v| *v > 0.0);
		let bounds = min
			.zip(max)
			.or_else(|| {
				let (lo, hi) = Axis::bounds(values, true, Y_PAD)?;
				Some((min.unwrap_or(lo), max.unwrap_or(hi)))
			})
			.filter(|(lo, hi)| hi > lo && *lo > 0.0 && hi.is_finite());
		let scale = Self { domain: bounds.map(|(a, b)| (a.log10(), b.log10())), log: true };
		let ticks = bounds.map_or_else(Vec::new, |(a, b)| log_ticks(a, b, Y_TICKS));
		let unit = p.str("unit");
		let labels = view::keyed_rows(ui, axis.ya, ticks.into_iter().enumerate(), mount_span("y"));
		ui.toggle_class(axis.ya, "off", labels.is_empty());
		clear_el(ui, axis.gl);
		let baseline = child(ui, axis.gl, Tag::I, "g");
		ui.style(baseline).var("--g", 0.0);
		for (y, v) in labels {
			let pos = scale.place(v);
			ui.style(y).var("--v", pos);
			ui.set_text(y, &plot_value(v, unit, true));
			if pos > 0.0 {
				let g = child(ui, axis.gl, Tag::I, "g");
				ui.style(g).var("--g", pos);
			}
		}
		scale
	}

	fn place(self, v: f64) -> f64 {
		if self.log && v <= 0.0 {
			return 0.0;
		}
		place(if self.log { v.log10() } else { v }, self.domain)
	}

	fn includes(self, mark: &Value) -> bool {
		value_of(mark).is_some_and(|v| !self.log || v > 0.0)
	}
}

fn append_value(tip: &mut String, label: &str, value: &str) {
	if !tip.is_empty() {
		tip.push_str(" · ");
	}
	if !label.is_empty() {
		tip.push_str(label);
		tip.push(' ');
	}
	tip.push_str(value);
}

/// A plot of grouped or stacked bars. Each band owns its hover target,
/// even above short bars. Missing samples keep their series' horizontal slot.
struct Bars {
	chips:   Vec<[NodeId; 2]>,
	axis:    Option<LogGrid>,
	box_:    NodeId,
	xl:      NodeId,
	stacked: bool,
}

/// Stacks add in value units, not screen units. Return cumulative tops for
/// the domain too: the first segment must remain visible on a log scale.
fn bar_values(
	series: &[Line<'_>],
	j: usize,
	stacked: bool,
) -> impl Iterator<Item = (usize, f64, f64)> {
	let mut total = 0.0;
	series.iter().enumerate().filter_map(move |(i, s)| {
		let v = s.points.get(j)?.0?;
		total = if stacked { total + v.max(0.0) } else { v };
		Some((i, v, total))
	})
}

fn columns(ui: &mut Document, el: NodeId, m: &mut Mounted, p: Props<'_>) {
	let (series, multi) = lines(p);
	let log = p.flag("yLog");
	let stacked = multi && p.flag("stacked");
	let count = if multi { series.len() } else { 0 };
	let st = m.state::<Drawn>();
	if !matches!(st, Drawn::Bars(d) if d.chips.len() == count && d.stacked == stacked
		&& d.axis.is_some() == log && ui.contains(d.box_))
	{
		clear_el(ui, el);
		let mut chips = Vec::with_capacity(count);
		if multi {
			let lg = child(ui, el, Tag::Div, "lg");
			chips.extend((0..count).map(|_| chip(ui, lg)));
		}
		let (_, plot, xl, axis) = plot_frame(ui, el, log);
		let box_ = child(ui, plot, Tag::Div, "bars");
		*st = Drawn::Bars(Bars { chips, axis, box_, xl, stacked });
	}
	let Drawn::Bars(d) = st else { return };
	for (&[c, t], s) in d.chips.iter().zip(&series) {
		ui.style(c).var("--sc", s.color);
		ui.set_text(t, s.label);
	}
	let xs = x_labels(p, multi);
	let n = series
		.iter()
		.map(|s| s.points.len())
		.max()
		.unwrap_or_default();
	let values = (0..n).flat_map(|j| bar_values(&series, j, stacked).map(|(_, _, v)| v));
	let scale = Scale::new(p, d.axis, ui, values, true);
	let unit = p.str("unit");
	let first = ui.children(d.box_).is_empty();
	let bands = (0..n).map(|j| ((false, j), None));
	let marks = p
		.arr("marks")
		.iter()
		.filter(|m| scale.includes(m))
		.enumerate()
		.map(|(i, m)| ((true, i), Some(m)));
	let rows = view::keyed_rows(ui, d.box_, bands.chain(marks), |doc, mark| {
		let band = doc.create(Tag::Span);
		if mark.is_some() {
			doc.add_class(band, "mk");
		} else {
			doc.add_class(band, "band");
			for _ in 0..if stacked { 1 } else { series.len() } {
				child(doc, band, Tag::Span, "slot");
			}
		}
		band
	});
	for (j, (band, mark)) in rows.into_iter().enumerate() {
		if let Some(mark) = mark {
			draw_mark(ui, band, mark, scale);
			continue;
		}
		if first {
			ui.style(band).var("--x", j);
		}
		let mut tip = String::new();
		let mut top = None;
		let mut base = 0.0;
		let mut used = 0;
		for (i, v, total) in bar_values(&series, j, stacked) {
			let s = &series[i];
			let title = s.points[j].1;
			let slot = ui.children(band)[if stacked { 0 } else { i }];
			let end = scale.place(total);
			let b = ui
				.children(slot)
				.get(used)
				.copied()
				.unwrap_or_else(|| child(ui, slot, Tag::Span, "b"));
			ui.style(b)
				.var("--sc", s.color)
				.var("--base", base)
				.var("--v", end - base);
			if stacked {
				used += 1;
				ui.remove_class(b, "top");
				if end > base {
					top = Some(b);
				}
				base = end;
			} else {
				ui.add_class(b, "top");
			}
			if !multi {
				tone(ui, b, &p.arr("series")[j]);
			}
			if !multi && let Some(title) = title {
				tip.push_str(title);
			} else {
				if tip.is_empty() {
					tip.push_str(xs.get(j).copied().unwrap_or_default());
				}
				append_value(&mut tip, s.label, &plot_value(v, unit, log));
			}
		}
		if stacked {
			let slot = ui.children(band)[0];
			while let Some(&extra) = ui.children(slot).get(used) {
				ui.remove(extra);
			}
		} else {
			for (i, s) in series.iter().enumerate() {
				if s.points.get(j).is_none_or(|(v, _)| v.is_none()) {
					clear_el(ui, ui.children(band)[i]);
				}
			}
		}
		if let Some(b) = top {
			ui.add_class(b, "top");
		}
		if tip.is_empty() {
			ui.remove_attr(band, "title");
		} else {
			ui.set_attr(band, "title", tip);
		}
	}
	draw_labels(ui, d.xl, &xs[..xs.len().min(n)], n, true);
}

fn several(p: Props<'_>) -> bool {
	p.arr("series")
		.iter()
		.any(|s| s.get("values").is_some_and(Value::is_array))
}

/// A line, area or bar chart's series: one per `series` entry carrying a
/// `values` array (several), else one made of every entry. True for several.
fn lines(p: Props<'_>) -> (Vec<Line<'_>>, bool) {
	let items = p.arr("series");
	let log = p.flag("yLog");
	let point = |v| (value_of(v).filter(|n| !log || *n > 0.0), title_of(v));
	let multi = several(p);
	if !multi {
		let line = Line { label: "", color: PALETTE[0], points: items.iter().map(point).collect() };
		return (vec![line], false);
	}
	let lines = items
		.iter()
		.filter_map(|s| Some((s, s.get("values")?.as_array()?)))
		.enumerate()
		.map(|(i, (s, values))| Line {
			label:  s.get("label").and_then(Value::as_str).unwrap_or(""),
			color:  color_of(s, i),
			points: values.iter().map(point).collect(),
		})
		.collect();
	(lines, true)
}

/// The x labels of a line chart: `labels`, else (one series) its entries'
/// `label`s.
fn x_labels(p: Props<'_>, multi: bool) -> Vec<&str> {
	let labels = p.arr("labels");
	let source = if labels.is_empty() && !multi {
		p.arr("series")
	} else {
		labels
	};
	source
		.iter()
		.map(|l| {
			l.as_str()
				.or_else(|| l.get("label").and_then(Value::as_str))
				.unwrap_or("")
		})
		.collect()
}

/// Draws a line or area chart into `el`, keeping the parts drawn last time
/// when the shape is the same.
fn plot(ui: &mut Document, el: NodeId, m: &mut Mounted, kind: &'static str, p: Props<'_>) {
	let (series, multi) = lines(p);
	let n = series.iter().map(|s| s.points.len()).max().unwrap_or(0);
	let unit = p.str("unit");
	let log = p.flag("yLog");
	let last = series
		.first()
		.and_then(|s| s.points.iter().rev().find_map(|(v, _)| *v));
	// Several series never label their last value.
	let tag: Option<Vec<Span>> = match p.get("last") {
		Some(Value::Bool(false)) => None,
		Some(Value::String(_) | Value::Array(_)) => Some(p.text("last")),
		_ => last.map(|v| vec![Span::plain(&plot_value(v, unit, log))]),
	}
	.filter(|_| !multi);
	let shape = Shape { kind, series: series.len(), multi, label: tag.is_some(), log };
	let st = m.state::<Drawn>();
	if !matches!(st, Drawn::Plot(d) if d.shape == shape && ui.contains(d.svg)) {
		clear_el(ui, el);
		*st = Drawn::Plot(build_plot(ui, el, shape));
	}
	let Drawn::Plot(d) = st else {
		return;
	};
	let marks = p.arr("marks");
	let values = series
		.iter()
		.flat_map(|s| s.points.iter().filter_map(|(v, _)| *v));
	let scale = Scale::new(p, d.axis, ui, values, false);
	d.base = scale.place(0.0);
	d.size = Size::ZERO;
	d.pts.clear();
	for (s, part) in series.iter().zip(&d.parts) {
		for at_el in [Some(part.group), part.grad, Some(part.end)]
			.into_iter()
			.flatten()
			.chain(part.chip.map(|[c, _]| c))
		{
			ui.style(at_el).var("--sc", s.color);
		}
		if let Some([_, t]) = part.chip {
			ui.set_text(t, s.label);
		}
		let pts: Vec<Option<DVec2>> = s
			.points
			.iter()
			.enumerate()
			.map(|(i, (v, _))| v.map(|v| DVec2::new(at(i, n), scale.place(v))))
			.collect();
		match pts.iter().rev().find_map(|p| *p) {
			Some(p) => {
				ui.style(part.end).var("--x", p.x).var("--v", p.y);
				ui.remove_class(part.end, "off");
			},
			None => ui.add_class(part.end, "off"),
		}
		d.pts.push(pts);
	}
	if let (Some(lv), Some(spans)) = (d.lv, &tag) {
		text::render(ui, lv, spans);
		let v = d
			.pts
			.first()
			.and_then(|pts| pts.iter().rev().find_map(|p| *p));
		ui.style(lv).var("--v", v.map_or(0.0, |p| p.y));
	}
	// Hover bands, then the marks over them (their own tooltips), each by
	// place: a band keeps its element (and the pointer's tooltip on it) as
	// the series move on.
	let xs = x_labels(p, multi);
	let mut cols: Vec<((bool, usize), Over<'_>)> = Vec::with_capacity(n + marks.len());
	for j in 0..n {
		if series
			.iter()
			.all(|s| s.points.get(j).is_none_or(|(v, _)| v.is_none()))
		{
			continue;
		}
		let x = at(j, n);
		let x0 = if j == 0 {
			0.0
		} else {
			f64::midpoint(at(j - 1, n), x)
		};
		let x1 = if j + 1 >= n {
			1.0
		} else {
			f64::midpoint(x, at(j + 1, n))
		};
		let px = if x1 > x0 { (x - x0) / (x1 - x0) } else { 0.5 };
		let mut dots = Vec::with_capacity(series.len());
		let xl = xs.get(j).copied().unwrap_or("");
		let mut tip = String::new();
		if !multi && let Some(title) = series[0].points[j].1 {
			tip.push_str(title);
		} else {
			tip.push_str(xl);
		}
		for (s, pts) in series.iter().zip(&d.pts) {
			let Some((Some(v), _)) = s.points.get(j) else {
				continue;
			};
			dots.push((s.color, pts[j].map_or(0.0, |p| p.y)));
			if !multi && series[0].points[j].1.is_some() {
				continue;
			}
			append_value(&mut tip, s.label, &plot_value(*v, unit, log));
		}
		cols.push(((false, j), Over::Col(Col { x0, x1, px, tip, dots })));
	}
	let marks = marks
		.iter()
		.filter(|m| scale.includes(m))
		.enumerate()
		.map(|(i, m)| ((true, i), Over::Mark(m)));
	cols.extend(marks);
	let drawn = view::keyed_rows(ui, d.ov, cols, |doc, row| {
		let el = doc.create(Tag::Span);
		match *row {
			Over::Col(_) => {
				doc.add_class(el, "col");
				let vl = doc.create(Tag::I);
				doc.add_class(vl, "vl");
				doc.append(el, vl);
			},
			Over::Mark(_) => doc.add_class(el, "mk"),
			Over::Bar(..) => {},
		}
		el
	});
	for (el, row) in drawn {
		match row {
			Over::Col(col) => draw_col(ui, el, &col),
			Over::Mark(m) => draw_mark(ui, el, m, scale),
			Over::Bar(..) => {},
		}
	}
	let shown = draw_labels(ui, d.xl, &xs, n, false);
	if let Some(lv) = d.lv {
		ui.toggle_class(lv, "nx", !shown);
	}
}

/// Lines run from edge to edge; a bar label sits in its band's middle.
fn draw_labels(ui: &mut Document, xl: NodeId, xs: &[&str], n: usize, bands: bool) -> bool {
	let shown = ticks(xs, TICKS);
	let labels = shown.iter().map(|&i| {
		let x = if bands {
			at(2 * i + 1, 2 * n + 1)
		} else {
			at(i, n.max(xs.len()))
		};
		(i, (xs[i], x))
	});
	let drawn = view::keyed_rows(ui, xl, labels, mount_span("x"));
	for (s, (text, x)) in drawn {
		text::render(ui, s, &[Span::plain(text)]);
		ui.style(s).var("--x", x);
		ui.toggle_class(s, "s", x <= 0.0);
		ui.toggle_class(s, "e", x >= 1.0);
	}
	ui.toggle_class(xl, "off", shown.is_empty());
	!shown.is_empty()
}

fn chip(ui: &mut Document, lg: NodeId) -> [NodeId; 2] {
	let c = child(ui, lg, Tag::Span, "lgi");
	child(ui, c, Tag::I, "dot");
	[c, child(ui, c, Tag::Span, "t")]
}

/// Grid and tick labels for an opt-in log axis. Linear plots keep their fixed
/// grid.
#[derive(Clone, Copy)]
struct LogGrid {
	ya: NodeId,
	gl: NodeId,
}

fn plot_frame(
	ui: &mut Document,
	el: NodeId,
	log: bool,
) -> (NodeId, NodeId, NodeId, Option<LogGrid>) {
	let ln = child(ui, el, Tag::Div, "ln");
	let ya = log.then(|| child(ui, ln, Tag::Div, "ya"));
	let pc = child(ui, ln, Tag::Div, "pc");
	let plot = child(ui, pc, Tag::Div, "plot");
	let gl = child(ui, plot, Tag::Div, "gl");
	ui.set_attr(gl, "aria-hidden", "true");
	if !log {
		for g in GRID {
			let i = child(ui, gl, Tag::I, "g");
			ui.style(i).var("--g", g);
		}
	}
	let xl = child(ui, pc, Tag::Div, "xl");
	ui.set_attr(xl, "aria-hidden", "true");
	(ln, plot, xl, ya.map(|ya| LogGrid { ya, gl }))
}

/// Builds the parts of a line or area chart of `shape` into `el`.
fn build_plot(ui: &mut Document, el: NodeId, shape: Shape) -> Plot {
	let lg = shape.multi.then(|| child(ui, el, Tag::Div, "lg"));
	let (ln, plot, xl, axis) = plot_frame(ui, el, shape.log);
	let svg = child(ui, plot, Tag::Svg, "sv");
	ui.set_attr(svg, "aria-hidden", "true");
	ui.set_attr(svg, "preserveAspectRatio", "none");
	// A line's single series lies over a soft area; areas fill every series.
	let filled = shape.kind == "area" || !shape.multi;
	let defs = filled.then(|| child(ui, svg, Tag::SvgElement(SvgElement::Defs), "df"));
	let mut parts = Vec::with_capacity(shape.series);
	for i in 0..shape.series {
		let chip = lg.map(|lg| chip(ui, lg));
		let grad = defs.map(|defs| {
			let g = child(ui, defs, Tag::SvgElement(SvgElement::LinearGradient), "ag");
			ui.set_attr(g, "id", format!("ga{i}"));
			for (a, v) in [("x1", "0"), ("y1", "0"), ("x2", "0"), ("y2", "1")] {
				ui.set_attr(g, a, v);
			}
			for (class, offset) in [("s0", "0"), ("s1", "1")] {
				let s = child(ui, g, Tag::SvgElement(SvgElement::Stop), class);
				ui.set_attr(s, "offset", offset);
			}
			g
		});
		let group = child(ui, svg, Tag::SvgElement(SvgElement::G), "se");
		ui.style(group).var("--i", i);
		let fill = grad.map(|_| {
			let f = child(ui, group, Tag::SvgElement(SvgElement::Path), "fa");
			ui.set_attr(f, "fill", format!("url(#ga{i})"));
			f
		});
		let stroke = child(ui, group, Tag::SvgElement(SvgElement::Path), "st");
		ui.set_attr(stroke, "pathLength", "1");
		parts.push(Part { chip, group, grad, fill, stroke, end: svg });
	}
	for (i, part) in parts.iter_mut().enumerate() {
		part.end = child(ui, plot, Tag::Span, "end");
		ui.style(part.end).var("--i", i);
	}
	let ov = child(ui, plot, Tag::Div, "ov");
	let lv = shape.label.then(|| {
		let sd = child(ui, ln, Tag::Div, "sd");
		child(ui, sd, Tag::Span, "lv")
	});
	Plot {
		shape,
		axis,
		svg,
		ov,
		xl,
		lv,
		parts,
		pts: Vec::with_capacity(shape.series),
		base: 0.0,
		size: Size::ZERO,
	}
}

/// `share` (0–1) as a whole percentage, `<1%` for a sliver.
fn percent(share: f64) -> String {
	let p = share * 100.0;
	if p > 0.0 && p < 1.0 {
		"<1%".to_owned()
	} else {
		format!("{p:.0}%")
	}
}

/// Draws a donut into `el`, keeping the segments drawn last time when their
/// count is the same.
fn donut(ui: &mut Document, el: NodeId, m: &mut Mounted, size: &str, p: Props<'_>) {
	let items = p.arr("series");
	let st = m.state::<Drawn>();
	if !matches!(st, Drawn::Donut(d) if d.segs.len() == items.len() && ui.contains(d.svg)) {
		clear_el(ui, el);
		*st = Drawn::Donut(build_donut(ui, el, items.len()));
	}
	let Drawn::Donut(d) = st else {
		return;
	};
	let width = match size {
		"sm" => 14.0,
		"lg" => 10.0,
		_ => 12.0,
	};
	let unit = p.str("unit");
	let values: Vec<f64> = items
		.iter()
		.map(|s| value_of(s).filter(|v| v.is_finite()).unwrap_or(0.0))
		.collect();
	let total: f64 = values.iter().filter(|v| **v > 0.0).sum();
	let (arcs, round) = arcs(&values, width, RING, GAP);
	ui.toggle_class(d.svg, "rd", round);
	for (i, (item, &v)) in items.iter().zip(&values).enumerate() {
		let (seg, [row, t, val]) = (d.segs[i], d.rows[i]);
		let color = color_of(item, i);
		let name = item.get("label").and_then(Value::as_str).unwrap_or("");
		let tip = title_of(item).map_or_else(
			|| {
				let share = if total > 0.0 { v.max(0.0) / total } else { 0.0 };
				let figures = format!("{} · {}", with_unit(v, unit), percent(share));
				if name.is_empty() {
					figures
				} else {
					format!("{name} · {figures}")
				}
			},
			str::to_owned,
		);
		ui.style(seg).var("--sc", color).var("--i", i);
		ui.style(row).var("--sc", color).var("--i", i);
		ui.set_text(t, name);
		ui.set_text(val, &with_unit(v, unit));
		ui.set_attr(row, "title", tip.clone());
		ui.set_attr(seg, "title", tip);
		if let Some((dash, start)) = arcs[i] {
			ui.set_attr(seg, "stroke-dasharray", format!("{dash:.3} 100"));
			ui.set_attr(seg, "stroke-dashoffset", format!("{:.3}", -start));
			ui.set_attr(seg, "stroke-width", width);
			ui.remove_class(seg, "off");
		} else {
			ui.set_attr(seg, "stroke-dasharray", "0 100");
			ui.set_attr(seg, "stroke-width", "0");
			ui.add_class(seg, "off");
		}
	}
	let track = ui.children(d.svg).first().copied();
	if let Some(track) = track {
		ui.set_attr(track, "stroke-width", width);
	}
	let given = p.text("total");
	if text::plain(&given).is_empty() {
		text::render(ui, d.tot, &[Span::plain(&with_unit(total, unit))]);
	} else {
		text::render(ui, d.tot, &given);
	}
	let caption = p.text("caption");
	text::render(ui, d.cap, &caption);
	ui.toggle_class(d.cap, "off", text::plain(&caption).is_empty());
}

/// Builds a donut of `n` segments into `el`.
fn build_donut(ui: &mut Document, el: NodeId, n: usize) -> Donut {
	let dn = child(ui, el, Tag::Div, "dn");
	let fig = child(ui, dn, Tag::Div, "fig");
	let ring = child(ui, fig, Tag::Div, "ring");
	let svg = child(ui, ring, Tag::Svg, "dv");
	ui.set_attr(svg, "viewBox", "0 0 100 100");
	ui.set_attr(svg, "aria-hidden", "true");
	let circle = |ui: &mut Document, class: &str| {
		let c = child(ui, svg, Tag::SvgElement(SvgElement::Circle), class);
		for (a, v) in [("cx", 50.0), ("cy", 50.0), ("r", RING)] {
			ui.set_attr(c, a, v);
		}
		c
	};
	circle(ui, "tr");
	let segs = (0..n)
		.map(|_| {
			let c = circle(ui, "sg");
			ui.set_attr(c, "pathLength", "100");
			ui.set_attr(c, "transform", "rotate(-90 50 50)");
			c
		})
		.collect();
	let ctr = child(ui, ring, Tag::Div, "ctr");
	let tot = child(ui, ctr, Tag::Span, "tot");
	// Under the ring: a caption rarely fits the hole beside the total.
	let cap = child(ui, fig, Tag::Span, "cap");
	let leg = child(ui, dn, Tag::Div, "leg");
	let rows = (0..n)
		.map(|_| {
			let row = child(ui, leg, Tag::Div, "lr");
			let dot = child(ui, row, Tag::I, "dot");
			ui.set_attr(dot, "aria-hidden", "true");
			[row, child(ui, row, Tag::Span, "t"), child(ui, row, Tag::Span, "v")]
		})
		.collect();
	Donut { svg, segs, rows, tot, cap }
}

/// A scatter's dots' radius range (px): `size` grows the dot's area from the
/// first to the second.
const DOT: [f64; 2] = [3.0, 8.0];

/// The room between a dot and its label (px).
const LABEL_GAP: f64 = 4.0;

/// How far a scatter's x domain reaches past its smallest and largest value,
/// as a share of their span; the y domain leaves more above for the labels
/// and tags of the top dots.
const X_PAD: [f64; 2] = [0.06, 0.06];
const Y_PAD: [f64; 2] = [0.08, 0.14];

/// At most this many ticks on a scatter's x and y axes.
const X_TICKS: usize = 5;
const Y_TICKS: usize = 4;

/// The corner of a scatter better points lie toward (`frontier`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Corner {
	UpLeft,
	UpRight,
	DownLeft,
	DownRight,
}

impl Corner {
	fn parse(s: &str) -> Option<Self> {
		match s {
			"up-left" => Some(Self::UpLeft),
			"up-right" => Some(Self::UpRight),
			"down-left" => Some(Self::DownLeft),
			"down-right" => Some(Self::DownRight),
			_ => None,
		}
	}

	/// `p` turned so that larger is better on both axes.
	fn better(self, p: DVec2) -> DVec2 {
		match self {
			Self::UpLeft => DVec2::new(-p.x, p.y),
			Self::UpRight => p,
			Self::DownLeft => DVec2::new(-p.x, -p.y),
			Self::DownRight => DVec2::new(p.x, -p.y),
		}
	}
}

/// The points of `pts` no other point beats toward `corner`: none is at
/// least as good on both axes and strictly better on one (so equal points
/// are all on it). Their indices in x order (then y), the order the
/// frontier line runs through them.
fn frontier(pts: &[DVec2], corner: Corner) -> Vec<usize> {
	let good: Vec<DVec2> = pts.iter().map(|&p| corner.better(p)).collect();
	let mut on: Vec<usize> = (0..good.len())
		.filter(|&i| {
			let p = good[i];
			!good
				.iter()
				.any(|q| q.x >= p.x && q.y >= p.y && (q.x > p.x || q.y > p.y))
		})
		.collect();
	on.sort_by(|&i, &j| {
		pts[i]
			.x
			.total_cmp(&pts[j].x)
			.then(pts[i].y.total_cmp(&pts[j].y))
	});
	on
}

/// A scatter axis: the domain shown and the ticks on it.
#[derive(Clone, Debug, PartialEq)]
struct Axis {
	lo:    f64,
	hi:    f64,
	log:   bool,
	ticks: Vec<f64>,
}

impl Axis {
	/// The axis over `values` (non-finite ones, and on a log axis those not
	/// above zero, left out), reaching `pad` of their span (in log₁₀ on a
	/// log axis) past the smallest and the largest, with at most `max`
	/// ticks. One value alone sits in the middle of a span around it (half a
	/// decade each way on a log axis). `None` without a value.
	fn new(
		values: impl IntoIterator<Item = f64>,
		log: bool,
		pad: [f64; 2],
		max: usize,
	) -> Option<Self> {
		let (lo, hi) = Self::bounds(values, log, pad)?;
		let ticks = if log {
			log_ticks(lo, hi, max)
		} else {
			nice_ticks(lo, hi, max)
		};
		Some(Self { lo, hi, log, ticks })
	}

	fn bounds(
		values: impl IntoIterator<Item = f64>,
		log: bool,
		pad: [f64; 2],
	) -> Option<(f64, f64)> {
		let (lo, hi) = values
			.into_iter()
			.filter(|v| v.is_finite() && (!log || *v > 0.0))
			.fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| (lo.min(v), hi.max(v)));
		if lo > hi {
			return None;
		}
		let (mut a, mut b) = if log {
			(lo.log10(), hi.log10())
		} else {
			(lo, hi)
		};
		if b - a <= f64::EPSILON * a.abs().max(1.0) {
			let d = if log {
				0.5
			} else if a == 0.0 {
				1.0
			} else {
				a.abs() * 0.1
			};
			a -= d;
			b += d;
		}
		let s = b - a;
		a -= s * pad[0];
		b += s * pad[1];
		Some(if log {
			(10f64.powf(a).max(f64::from_bits(1)), 10f64.powf(b).min(f64::MAX))
		} else {
			(a, b)
		})
	}

	/// Where `v` sits along the axis, 0–1 (clamped).
	fn place(&self, v: f64) -> f64 {
		let t = if self.log {
			(v.log10() - self.lo.log10()) / (self.hi.log10() - self.lo.log10())
		} else {
			(v - self.lo) / (self.hi - self.lo)
		};
		if t.is_finite() {
			t.clamp(0.0, 1.0)
		} else {
			0.5
		}
	}
}

/// Ticks of a log axis from `lo` to `hi`: 1, 2 and 5 times the powers of
/// ten when at most `max` of them fall inside, else the powers of ten alone
/// (every other one, or fewer, past `max`). A span holding fewer than two
/// of either takes [`nice_ticks`].
fn log_ticks(lo: f64, hi: f64, max: usize) -> Vec<f64> {
	if !(lo > 0.0 && hi > lo && hi.is_finite()) {
		return Vec::new();
	}
	let max = max.max(2);
	let (a, b) = (lo.log10().floor() as i32, hi.log10().ceil() as i32);
	let inside = |v: &f64| *v >= lo * (1.0 - 1e-9) && *v <= hi * (1.0 + 1e-9);
	let steps: Vec<f64> = (a..=b)
		.flat_map(|e| [1.0, 2.0, 5.0].map(|m| m * 10f64.powi(e)))
		.filter(inside)
		.collect();
	if steps.len() < 2 {
		return nice_ticks(lo, hi, max)
			.into_iter()
			.filter(|v| *v > 0.0)
			.collect();
	}
	if steps.len() <= max {
		return steps;
	}
	let decades: Vec<f64> = (a..=b).map(|e| 10f64.powi(e)).filter(inside).collect();
	let thin = |ticks: Vec<f64>| -> Vec<f64> {
		let every = ticks.len().div_ceil(max).max(1);
		ticks.into_iter().step_by(every).collect()
	};
	if decades.len() < 2 {
		thin(steps)
	} else {
		thin(decades)
	}
}

/// The radius (px) of a dot of `size` among dots whose largest is `max`:
/// its area grows with `size / max`; no size draws the smallest.
fn radius(size: Option<f64>, max: f64) -> f64 {
	let t = match size {
		Some(s) if max > 0.0 => (s / max).clamp(0.0, 1.0),
		_ => 0.0,
	};
	let [lo, hi] = DOT;
	(lo * lo + t * (hi * hi - lo * lo)).sqrt()
}

/// A label to place beside its dot (plot px, y down).
#[derive(Clone, Copy, Debug)]
struct Callout {
	/// The dot's center and radius.
	at:   DVec2,
	r:    f64,
	/// The label's size, tag included.
	w:    f64,
	h:    f64,
	/// The height of its last line (the name), centered on the dot.
	line: f64,
	/// It stays when only dots are in its way (the selected and tagged
	/// points' labels).
	pin:  bool,
}

/// Places `items` in order (the first win) beside their dots in a plot
/// `width` wide: to the right, else the left, on a side inside the plot that
/// overlaps no label kept before and none of the `dots` (centers and radii:
/// the frontier's and the labelled ones) but its own; dropped (`None`) when
/// neither side is. A pinned label only drops for labels: it takes the
/// first side no label is on, the one inside the plot first. Each kept
/// label's top-left and whether it went left.
fn callouts(items: &[Callout], dots: &[(DVec2, f64)], width: f64) -> Vec<Option<(DVec2, bool)>> {
	const MARGIN: f64 = 1.0;
	let over = |[x0, y0, x1, y1]: [f64; 4], k: [f64; 4]| {
		x0 < k[2] + MARGIN && k[0] < x1 + MARGIN && y0 < k[3] + MARGIN && k[1] < y1 + MARGIN
	};
	let mut kept: Vec<[f64; 4]> = Vec::with_capacity(items.len());
	items
		.iter()
		.map(|c| {
			let top = c.at.y - c.h + c.line / 2.0;
			let right = c.at.x + c.r + LABEL_GAP;
			let left = c.at.x - c.r - LABEL_GAP - c.w;
			let mut sides = [(right, false), (left, true)];
			// A side inside the plot goes first; a stable sort keeps right first.
			sides.sort_by_key(|&(x, _)| x < 0.0 || x + c.w > width);
			let rect = |x: f64| [x, top, x + c.w, top + c.h];
			let inside = |x: f64| x >= 0.0 && x + c.w <= width;
			let free = |x: f64| !kept.iter().any(|&k| over(rect(x), k));
			let clear = |x: f64| {
				!dots.iter().any(|&(p, r)| {
					(p.x != c.at.x || p.y != c.at.y)
						&& over(rect(x), [p.x - r, p.y - r, p.x + r, p.y + r])
				})
			};
			let (x, lf) = sides
				.into_iter()
				.find(|&(x, _)| inside(x) && free(x) && clear(x))
				.or_else(|| sides.into_iter().find(|&(x, _)| c.pin && free(x)))?;
			kept.push(rect(x));
			Some((DVec2::new(x, top), lf))
		})
		.collect()
}

/// One drawn scatter point: its value and what it says.
struct Point<'a> {
	/// `x` and `y` as sent.
	at:    DVec2,
	size:  Option<f64>,
	id:    Option<&'a str>,
	label: &'a str,
	group: Option<&'a str>,
	tag:   Option<&'a str>,
	title: Option<&'a str>,
	/// The entry itself, for its `tone`.
	item:  &'a Value,
}

/// The points of `items` a scatter draws: those with a finite `x` and `y`
/// (and `x` above zero on a log x axis).
fn points(items: &[Value], x_log: bool) -> Vec<Point<'_>> {
	items
		.iter()
		.filter_map(|v| {
			let num = |k: &str| v.get(k).and_then(Value::as_f64).filter(|n| n.is_finite());
			let text = |k: &str| v.get(k).and_then(Value::as_str);
			let (x, y) = (num("x")?, num("y")?);
			if x_log && x <= 0.0 {
				return None;
			}
			Some(Point {
				at:    DVec2::new(x, y),
				size:  num("size").filter(|s| *s >= 0.0),
				id:    text("id"),
				label: text("label").unwrap_or(""),
				group: text("group").filter(|g| !g.is_empty()),
				tag:   text("tag").filter(|t| !t.is_empty()),
				title: text("title"),
				item:  v,
			})
		})
		.collect()
}

/// A drawn scatter.
struct Scatter {
	svg:      NodeId,
	/// The frontier's path.
	line:     NodeId,
	gl:       NodeId,
	ya:       NodeId,
	yn:       NodeId,
	ov:       NodeId,
	lb:       NodeId,
	xl:       NodeId,
	xn:       NodeId,
	lg:       NodeId,
	/// Each point's elements, kept by index.
	pts:      Vec<Dot>,
	/// Legend chips (the chip, its label), kept by index.
	chips:    Vec<[NodeId; 2]>,
	/// Tick labels and where they sit, 0–1, redrawn on every change.
	yt:       Vec<(NodeId, f64)>,
	xt:       Vec<(NodeId, f64)>,
	/// Each point's place (0–1 each way, y up) and radius (px).
	at:       Vec<(DVec2, f64)>,
	/// The frontier's points in the order its line runs.
	front:    Vec<usize>,
	/// The labelled points, the label kept first first, and how many lead
	/// it pinned ([`Callout::pin`]: the selected and tagged ones).
	labelled: Vec<usize>,
	pinned:   usize,
	/// The plot's size the frontier and labels were placed for (CSS px);
	/// zero until [`fit`].
	size:     Size,
}

/// A scatter point's elements.
struct Dot {
	/// The dot.
	el: NodeId,
	/// Its label: the box, the tag, the name.
	pl: NodeId,
	tg: NodeId,
	lt: NodeId,
}

/// Draws a scatter into `el`, keeping the dots, labels and legend chips
/// drawn last time by index.
fn scatter(ui: &mut Document, el: NodeId, m: &mut Mounted, p: Props<'_>) {
	let st = m.state::<Drawn>();
	if !matches!(st, Drawn::Scatter(d) if ui.contains(d.svg)) {
		clear_el(ui, el);
		*st = Drawn::Scatter(build_scatter(ui, el));
	}
	let Drawn::Scatter(d) = st else {
		return;
	};
	let x_log = p.flag("xLog");
	let pts = points(p.arr("points"), x_log);
	let (x_unit, y_unit) = (p.str("xUnit"), p.str("yUnit"));
	let xa = Axis::new(pts.iter().map(|q| q.at.x), x_log, X_PAD, X_TICKS);
	let ya = Axis::new(pts.iter().map(|q| q.at.y), false, Y_PAD, Y_TICKS);
	let raw: Vec<DVec2> = pts.iter().map(|q| q.at).collect();
	let corner = p.str("frontier").and_then(Corner::parse);
	let front = corner.map_or_else(Vec::new, |c| frontier(&raw, c));
	let mut on = vec![false; pts.len()];
	for &i in &front {
		on[i] = true;
	}
	let selected = p.str("selected");
	let max_size = pts.iter().filter_map(|q| q.size).fold(0.0, f64::max);
	let mut groups: Vec<&str> = Vec::new();
	for g in pts.iter().filter_map(|q| q.group) {
		if !groups.contains(&g) {
			groups.push(g);
		}
	}
	// Dots and labels, kept by index.
	let first_draw = d.pts.is_empty();
	while d.pts.len() > pts.len() {
		if let Some(gone) = d.pts.pop() {
			ui.remove(gone.el);
			ui.remove(gone.pl);
		}
	}
	while d.pts.len() < pts.len() {
		let i = d.pts.len();
		let dot = child(ui, d.ov, Tag::Span, "pt");
		ui.style(dot).var("--i", if first_draw { i } else { 0 });
		let pl = child(ui, d.lb, Tag::Span, "pl");
		ui.style(pl).var("--lx", 0.0).var("--ly", 0.0);
		let tg = child(ui, pl, Tag::Span, "tg");
		let lt = child(ui, pl, Tag::Span, "lt");
		d.pts.push(Dot { el: dot, pl, tg, lt });
	}
	d.at.clear();
	let mut labelled: Vec<(u8, f64, usize)> = Vec::new();
	for (i, (q, part)) in pts.iter().zip(&d.pts).enumerate() {
		let at = DVec2::new(
			xa.as_ref().map_or(0.5, |a| a.place(q.at.x)),
			ya.as_ref().map_or(0.5, |a| a.place(q.at.y)),
		);
		let r = radius(q.size, max_size);
		d.at.push((at, r));
		let color = q
			.group
			.and_then(|g| groups.iter().position(|&h| h == g))
			.map_or(PALETTE[0], |k| PALETTE[k % PALETTE.len()]);
		let sel = selected.is_some() && q.id == selected;
		ui.style(part.el)
			.var("--x", at.x)
			.var("--v", at.y)
			.var("--r", r)
			.var("--sc", color);
		ui.toggle_class(part.el, "fr", on[i]);
		ui.toggle_class(part.el, "dim", corner.is_some() && !on[i]);
		ui.toggle_class(part.el, "sel", sel);
		let tip = q.title.map_or_else(
			|| {
				let figures = format!("{} · {}", with_unit(q.at.x, x_unit), with_unit(q.at.y, y_unit));
				if q.label.is_empty() {
					figures
				} else {
					format!("{} · {figures}", q.label)
				}
			},
			str::to_owned,
		);
		ui.set_attr(part.el, "title", tip);
		match q.id {
			Some(id) => ui.set_attr(part.el, "data-item", id.to_owned()),
			None => ui.remove_attr(part.el, "data-item"),
		}
		// The label: shown beside a dot on the frontier, tagged or selected.
		let shown = (on[i] || q.tag.is_some() || sel) && (!q.label.is_empty() || q.tag.is_some());
		ui.toggle_class(part.pl, "off", !shown);
		ui.toggle_class(part.pl, "sel", sel);
		if !shown {
			continue;
		}
		// Hidden until [`fit`] places it.
		ui.add_class(part.pl, "hid");
		ui.set_text(part.lt, q.label);
		ui.toggle_class(part.lt, "off", q.label.is_empty());
		ui.set_text(part.tg, q.tag.unwrap_or(""));
		ui.toggle_class(part.tg, "off", q.tag.is_none());
		tone(ui, part.tg, q.item);
		let rank = if sel {
			0
		} else if q.tag.is_some() {
			1
		} else {
			2
		};
		labelled.push((rank, at.y, i));
	}
	// Selected, then tagged, then the rest of the frontier, from the top.
	labelled.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.total_cmp(&a.1)));
	d.pinned = labelled.iter().filter(|l| l.0 < 2).count();
	d.labelled = labelled.into_iter().map(|(_, _, i)| i).collect();
	d.front = front;
	d.size = Size::ZERO;
	// Axes: gridlines and tick labels at every tick, the axis names. Each
	// keeps its element by place as the ticks move.
	let places = |a: &Option<Axis>| {
		a.iter()
			.flat_map(|a| a.ticks.iter().map(move |&v| a.place(v)))
			.collect::<Vec<_>>()
	};
	let (gy, gx) = (places(&ya), places(&xa));
	let grid = gy
		.iter()
		.enumerate()
		.map(|(i, &at)| ((false, i), (false, at)))
		.chain(
			gx.iter()
				.enumerate()
				.map(|(i, &at)| ((true, i), (true, at))),
		);
	let drawn = view::keyed_rows(ui, d.gl, grid, |doc, &(x, _)| {
		let g = doc.create(Tag::I);
		doc.add_class(g, if x { "gx" } else { "gy" });
		g
	});
	for (g, (x, at)) in drawn {
		ui.style(g).var(if x { "--x" } else { "--v" }, at);
	}
	let labels = |a: &Option<Axis>, unit: Option<&str>| {
		a.iter()
			.flat_map(|a| {
				a.ticks
					.iter()
					.map(move |&v| (a.place(v), with_unit(v, unit)))
			})
			.collect::<Vec<_>>()
	};
	let kept = std::mem::take(&mut d.yt);
	d.yt = axis_labels(ui, (d.ya, "y", "--v"), kept, labels(&ya, y_unit));
	let kept = std::mem::take(&mut d.xt);
	d.xt = axis_labels(ui, (d.xl, "x", "--x"), kept, labels(&xa, x_unit));
	for (name, key) in [(d.yn, "yLabel"), (d.xn, "xLabel")] {
		let text = p.str(key).unwrap_or("");
		ui.set_text(name, text);
		ui.toggle_class(name, "off", text.is_empty());
	}
	// The legend: a chip per group.
	while d.chips.len() > groups.len() {
		if let Some([c, _]) = d.chips.pop() {
			ui.remove(c);
		}
	}
	while d.chips.len() < groups.len() {
		let c = child(ui, d.lg, Tag::Span, "lgi");
		child(ui, c, Tag::I, "dot");
		d.chips.push([c, child(ui, c, Tag::Span, "t")]);
	}
	for (k, (&[c, t], g)) in d.chips.iter().zip(&groups).enumerate() {
		ui.style(c).var("--sc", PALETTE[k % PALETTE.len()]);
		ui.set_text(t, g);
	}
	ui.toggle_class(d.lg, "off", groups.is_empty());
}

/// Builds the parts of a scatter into `el`.
fn build_scatter(ui: &mut Document, el: NodeId) -> Scatter {
	let sc = child(ui, el, Tag::Div, "sc");
	let ya = child(ui, sc, Tag::Div, "ya");
	ui.set_attr(ya, "aria-hidden", "true");
	let yn = child(ui, ya, Tag::Span, "yn");
	let pc = child(ui, sc, Tag::Div, "pc");
	let plot = child(ui, pc, Tag::Div, "plot");
	let gl = child(ui, plot, Tag::Div, "gl");
	ui.set_attr(gl, "aria-hidden", "true");
	let svg = child(ui, plot, Tag::Svg, "sv");
	ui.set_attr(svg, "aria-hidden", "true");
	ui.set_attr(svg, "preserveAspectRatio", "none");
	let line = child(ui, svg, Tag::SvgElement(SvgElement::Path), "fl");
	ui.set_attr(line, "pathLength", "1");
	let ov = child(ui, plot, Tag::Div, "ov");
	let lb = child(ui, plot, Tag::Div, "lb");
	ui.set_attr(lb, "aria-hidden", "true");
	let xl = child(ui, pc, Tag::Div, "xl");
	ui.set_attr(xl, "aria-hidden", "true");
	let xn = child(ui, xl, Tag::Span, "xn");
	let lg = child(ui, el, Tag::Div, "lg");
	Scatter {
		svg,
		line,
		gl,
		ya,
		yn,
		ov,
		lb,
		xl,
		xn,
		lg,
		pts: Vec::new(),
		chips: Vec::new(),
		yt: Vec::new(),
		xt: Vec::new(),
		at: Vec::new(),
		front: Vec::new(),
		labelled: Vec::new(),
		pinned: 0,
		size: Size::ZERO,
	}
}

/// [`fit`] for a scatter: the frontier through its points in the plot's px,
/// the labels beside their dots ([`callouts`]), and the ticks under the axis
/// names hidden.
fn fit_scatter(ui: &mut Document, d: &mut Scatter) {
	if !ui.contains(d.svg) {
		return;
	}
	// Window px; the drawing's user units are the svg's own CSS px.
	let zoom = ui.current_zoom(d.svg).max(f32::EPSILON);
	let size = ui.box_size(d.svg) / zoom;
	if size == d.size || size.w <= 0.0 || size.h <= 0.0 {
		return;
	}
	d.size = size;
	// The y labels sit by the plot's height as drawn: a host may flex it.
	ui.style(d.ya).var("--plot-h", Length::Px(size.h));
	let (w, h) = (f64::from(size.w), f64::from(size.h));
	ui.set_attr(d.svg, "viewBox", format!("0 0 {w:.2} {h:.2}"));
	let px = |at: DVec2| DVec2::new(at.x * w, (1.0 - at.y) * h);
	let mut line = String::new();
	if d.front.len() > 1 {
		for (k, &i) in d.front.iter().enumerate() {
			let q = px(d.at[i].0);
			let _ = write!(line, "{}{:.1} {:.1}", if k == 0 { 'M' } else { 'L' }, q.x, q.y);
		}
	}
	ui.set_attr(d.line, "d", line);
	let measure = |ui: &Document, n: NodeId| {
		let s = ui.box_size(n) / zoom;
		DVec2::new(f64::from(s.w), f64::from(s.h))
	};
	let items: Vec<Callout> = d
		.labelled
		.iter()
		.enumerate()
		.map(|(k, &i)| {
			let part = &d.pts[i];
			let (at, r) = d.at[i];
			let s = measure(ui, part.pl);
			let line = measure(ui, part.lt).y;
			Callout { at: px(at), r, w: s.x, h: s.y, line, pin: k < d.pinned }
		})
		.collect();
	// The dots labels keep off: the frontier's and the labelled ones.
	let dots: Vec<(DVec2, f64)> = d
		.front
		.iter()
		.chain(&d.labelled)
		.map(|&i| (px(d.at[i].0), d.at[i].1))
		.collect();
	for (&i, spot) in d.labelled.iter().zip(callouts(&items, &dots, w)) {
		let pl = d.pts[i].pl;
		match spot {
			Some((at, left)) => {
				ui.style(pl).var("--lx", at.x).var("--ly", at.y);
				ui.toggle_class(pl, "lf", left);
				ui.remove_class(pl, "hid");
			},
			None => ui.add_class(pl, "hid"),
		}
	}
	// The y name tops the y labels' column, the x name ends the x labels' row.
	let named = |ui: &Document, n: NodeId| !ui.has_class(n, "off");
	let top = if named(ui, d.yn) {
		measure(ui, d.yn).y + 2.0
	} else {
		0.0
	};
	for &(t, v) in &d.yt {
		let th = measure(ui, t).y;
		ui.toggle_class(t, "hid", (1.0 - v) * h - th / 2.0 < top);
	}
	let end = if named(ui, d.xn) {
		w - measure(ui, d.xn).x - 6.0
	} else {
		f64::INFINITY
	};
	for &(t, v) in &d.xt {
		let tw = measure(ui, t).x;
		ui.toggle_class(t, "hid", v * w + tw / 2.0 > end);
	}
}

/// Sets `el`'s `data-tone` to `item`'s `tone` when it names a known tone,
/// else clears it (a kept bar may have had one).
fn tone(ui: &mut Document, el: NodeId, item: &Value) {
	match item
		.get("tone")
		.and_then(Value::as_str)
		.filter(|t| tokens::TONES.contains(t))
	{
		Some(tone) => ui.set_attr(el, "data-tone", tone.to_owned()),
		None => ui.remove_attr(el, "data-tone"),
	}
}

/// A scatter axis's tick labels `ticks` (place, text) as `span.<class>`s
/// placed by `var` in `parent`, on the labels `kept` from the last draw by
/// place (the axis name beside them stays first): a kept one takes the new
/// text and place, the extra ones leave. Returns them with their places.
fn axis_labels(
	ui: &mut Document,
	(parent, class, var): (NodeId, &str, &str),
	kept: Vec<(NodeId, f64)>,
	ticks: Vec<(f64, String)>,
) -> Vec<(NodeId, f64)> {
	let mut out = Vec::with_capacity(ticks.len());
	for (i, (at, text)) in ticks.into_iter().enumerate() {
		let t = match kept.get(i) {
			Some(&(t, _)) => {
				text::render(ui, t, &[Span::plain(&text)]);
				t
			},
			None => label(ui, parent, class, &text),
		};
		ui.style(t).var(var, at);
		out.push((t, at));
	}
	for &(t, _) in kept.iter().skip(out.len()) {
		ui.remove(t);
	}
	out
}

/// Draws hover column `col` on its `span.col` (`i.vl`, then a `i.pd` per
/// series with a point there, matched by place).
fn draw_col(ui: &mut Document, el: NodeId, col: &Col) {
	ui.style(el)
		.var("--x0", col.x0)
		.var("--x1", col.x1)
		.var("--px", col.px);
	ui.set_attr(el, "title", col.tip.clone());
	let mut dots = ui.children(el).iter().skip(1).copied().collect::<Vec<_>>();
	for &extra in dots.iter().skip(col.dots.len()) {
		ui.remove(extra);
	}
	dots.truncate(col.dots.len());
	for (i, (color, v)) in col.dots.iter().enumerate() {
		let pd = match dots.get(i) {
			Some(&pd) => pd,
			None => child(ui, el, Tag::I, "pd"),
		};
		ui.style(pd).var("--sc", *color).var("--v", *v);
	}
}

/// Draws a bar series (`bars`) or a sparkline of thin bars (`spark`), and
/// the marks across it, into `kept` (the box drawn last time) when given.
/// Bars are matched by position: the first draw staggers every bar's
/// entrance by its index, a later one lets only the added bars enter, at
/// once.
fn bars(ui: &mut Document, el: NodeId, kept: Option<NodeId>, p: Props<'_>) {
	let box_ = kept.unwrap_or_else(|| {
		let box_ = ui.create(Tag::Div);
		ui.add_class(box_, "bars");
		ui.append(el, box_);
		box_
	});
	series(ui, box_, p.arr("series"), p.arr("marks"), (p.num("min"), p.num("max")));
}

/// Fills `div.bars` `box_` with a bar per `series` item (`{value, tone,
/// title|label}` or a bare number) and a line per mark, over the domain
/// `min`..`max` ([`domain`]): the chart kind's bars and sparks, and a
/// table's spark cells. Bars are matched by position (see [`bars`]).
pub(crate) fn series(
	ui: &mut Document,
	box_: NodeId,
	series: &[Value],
	marks: &[Value],
	(min, max): (Option<f64>, Option<f64>),
) {
	let domain = domain(min, max, series.iter().chain(marks).filter_map(value_of));
	let first_draw = ui.children(box_).is_empty();
	// Bars by place, then the marks by place: each keeps its element, and
	// only the bars added after the first draw enter, at once.
	let rows = series
		.iter()
		.enumerate()
		.map(|(i, s)| ((false, i), Over::Bar(i, s)))
		.chain(
			marks
				.iter()
				.filter(|m| value_of(m).is_some())
				.enumerate()
				.map(|(i, m)| ((true, i), Over::Mark(m))),
		);
	let drawn = view::keyed_rows(ui, box_, rows, |doc, row| {
		let el = doc.create(Tag::Span);
		match *row {
			Over::Bar(i, _) => {
				doc.add_class(el, "b");
				doc.style(el).var("--x", if first_draw { i } else { 0 });
			},
			Over::Mark(_) => doc.add_class(el, "mk"),
			Over::Col(_) => {},
		}
		el
	});
	for (el, row) in drawn {
		match row {
			Over::Bar(_, s) => {
				ui.style(el)
					.var("--v", place(value_of(s).unwrap_or(0.0), domain));
				tone(ui, el, s);
				let title = s
					.get("title")
					.and_then(Value::as_str)
					.or_else(|| s.get("label").and_then(Value::as_str));
				set_title(ui, el, title);
			},
			Over::Mark(m) => draw_mark(ui, el, m, Scale { domain, log: false }),
			Over::Col(_) => {},
		}
	}
}

/// What a chart's keyed box holds ([`view::keyed_rows`]): a bar of its
/// series, a hover column of the plot's overlay, a mark across either.
#[derive(Clone)]
enum Over<'a> {
	/// The `i`th bar and its item.
	Bar(usize, &'a Value),
	/// A hover column.
	Col(Col),
	/// A mark (`{value, tone, title}`).
	Mark(&'a Value),
}

/// A hover column of a line or area plot: its band, where its point sits in
/// it, its tooltip and each series' dot there (color, height).
#[derive(Clone)]
struct Col {
	x0:   f64,
	x1:   f64,
	px:   f64,
	tip:  String,
	dots: Vec<(&'static str, f64)>,
}

/// Sets `el`'s `title`, or removes it.
fn set_title(ui: &mut Document, el: NodeId, title: Option<&str>) {
	match title {
		Some(title) => ui.set_attr(el, "title", title.to_owned()),
		None => ui.remove_attr(el, "title"),
	}
}

/// Draws a mark on the same scale as its series.
fn draw_mark(ui: &mut Document, mk: NodeId, m: &Value, scale: Scale) {
	ui.style(mk)
		.var("--v", scale.place(value_of(m).unwrap_or_default()));
	tone(ui, mk, m);
	set_title(ui, mk, m.get("title").and_then(Value::as_str));
}

#[cfg(test)]
mod tests {
	use stencil_kit::components::meter::nice;
	use stencil_math::DVec2;

	use super::{
		Axis, Callout, Corner, GAP, RING, arcs, callouts, compact, domain, frontier, level,
		log_ticks, paths, place, span, ticks, with_unit,
	};

	#[test]
	fn the_domain_runs_from_zero_to_the_largest_value_or_mark() {
		assert_eq!(domain(None, None, [3.0, 8.0, 5.0]), Some((0.0, 8.0)));
		// A target above every value still fits under the top.
		assert_eq!(domain(None, None, [3.0, 8.0, 12.0]), Some((0.0, 12.0)));
		assert_eq!(place(6.0, Some((0.0, 12.0))), 0.5);
	}

	#[test]
	fn min_and_max_fix_the_domain_and_clamp_what_falls_outside() {
		let d = domain(Some(40.0), Some(50.0), [10.0, 99.0]);
		assert_eq!(d, Some((40.0, 50.0)));
		assert_eq!([39.0, 45.0, 51.0].map(|v| place(v, d)), [0.0, 0.5, 1.0]);
		// Only `min`: the top is still the largest value.
		assert_eq!(domain(Some(2.0), None, [4.0, 6.0]), Some((2.0, 6.0)));
	}

	#[test]
	fn degenerate_domains_draw_nothing_tall() {
		// Flat at zero, all negative, inverted bounds, no values at all.
		assert_eq!(domain(None, None, [0.0, 0.0]), None);
		assert_eq!(domain(None, None, [-3.0, -1.0]), None);
		assert_eq!(domain(Some(5.0), Some(5.0), [5.0]), None);
		assert_eq!(domain(Some(9.0), Some(1.0), [5.0]), None);
		assert_eq!(domain(None, None, []), None);
		assert_eq!(place(5.0, None), 0.0);
		// Non-finite bounds and values are ignored.
		let unbounded = domain(Some(f64::NAN), Some(f64::INFINITY), [f64::NAN, 2.0]);
		assert_eq!(unbounded, Some((0.0, 2.0)));
		assert_eq!(place(f64::NAN, Some((0.0, 2.0))), 0.0);
	}

	#[test]
	fn heatmap_levels_split_into_four_steps_above_zero() {
		// Senders quantize to quarters (level / 4): each quarter is its own step.
		assert_eq!([0.0, 0.25, 0.5, 0.75, 1.0].map(level), [0, 1, 2, 3, 4]);
		assert_eq!([0.1, 0.3, 0.6, 0.9].map(level), [1, 2, 3, 4]);
	}

	fn close(a: f64, b: f64) -> bool {
		(a - b).abs() < 1e-9 * b.abs().max(1.0)
	}

	#[test]
	fn a_line_domain_rounds_out_and_keeps_air_above_the_top() {
		// 182 → 200: the last point sits under the top, not on it.
		let d = span(None, None, [120.0, 182.0]).expect("a domain");
		assert!(close(d.0, 0.0) && close(d.1, 200.0), "{d:?}");
		// A value already round still gets air: 100 → 120.
		let d = span(None, None, [100.0]).expect("a domain");
		assert!(close(d.1, 120.0), "{d:?}");
		assert!(close(nice(0.9), 1.0) && close(nice(7.0), 8.0) && close(nice(9.6), 12.0));
		// Negative values pull the bottom below zero.
		let d = span(None, None, [-4.0, 10.0]).expect("a domain");
		assert!(close(d.0, -5.0) && close(d.1, 12.0), "{d:?}");
	}

	#[test]
	fn a_line_domain_takes_min_and_max_as_given_and_clamps() {
		let d = span(Some(100.0), Some(200.0), [50.0, 150.0, 250.0]);
		assert_eq!(d, Some((100.0, 200.0)));
		assert_eq!([50.0, 150.0, 250.0].map(|v| place(v, d)), [0.0, 0.5, 1.0]);
		// Only `min`: the top still rounds out above the values.
		let d = span(Some(150.0), None, [180.0]).expect("a domain");
		assert!(close(d.0, 150.0) && close(d.1, 200.0), "{d:?}");
		// Flat at zero, no values, inverted: every point on the baseline.
		assert_eq!(span(None, None, [0.0, 0.0]), None);
		assert_eq!(span(None, None, []), None);
		assert_eq!(span(Some(9.0), Some(1.0), [5.0]), None);
		assert_eq!(span(None, None, [f64::NAN, f64::INFINITY]), None);
	}

	#[test]
	fn lines_break_at_gaps_and_areas_close_on_the_baseline() {
		let d = stencil_math::dvec2;
		let pts = [Some(d(0.0, 0.0)), Some(d(0.5, 1.0)), None, Some(d(1.0, 0.5))];
		let (line, area) = paths(&pts, 100.0, 50.0, 50.0);
		assert_eq!(line, "M0.0 50.0L50.0 0.0M100.0 25.0h0.01");
		// The lone point after the gap is a dot: no area under it.
		assert_eq!(area, "M0.0 50.0L0.0 50.0L50.0 0.0L50.0 50.0Z");
		assert_eq!(paths(&[None, None], 10.0, 10.0, 10.0), (String::new(), String::new()));
	}

	#[test]
	fn x_labels_thin_evenly_and_skip_empty_ones() {
		assert_eq!(ticks(&["Mon", "", "Wed", "", "Fri"], 8), [0, 2, 4]);
		let many = ["a"; 30];
		assert_eq!(ticks(&many, 8), [0, 4, 8, 12, 16, 20, 24, 28]);
		assert!(ticks(&[], 8).is_empty());
	}

	#[test]
	fn values_print_short_with_their_unit() {
		assert_eq!(compact(1200.0), "1.2k");
		assert_eq!(compact(552.0), "552");
		assert_eq!(compact(12.34), "12.3");
		assert_eq!(compact(4.12345), "4.12");
		assert_eq!(compact(2_500_000.0), "2.5M");
		assert_eq!(compact(-0.001), "0");
		assert_eq!(compact(-42.0), "−42");
		assert_eq!(with_unit(182.0, Some("ms")), "182 ms");
		assert_eq!(with_unit(64.0, Some("%")), "64%");
	}

	fn pts(xy: &[(f64, f64)]) -> Vec<DVec2> {
		xy.iter().map(|&(x, y)| DVec2::new(x, y)).collect()
	}

	#[test]
	fn the_frontier_keeps_the_points_none_beats_toward_its_corner() {
		// (3,3) loses to (2,3) on x alone, (2,1) to (1,1): a tie on one axis
		// and a loss on the other is a loss.
		let p = pts(&[(1.0, 1.0), (2.0, 3.0), (3.0, 3.0), (4.0, 5.0), (2.0, 1.0)]);
		assert_eq!(frontier(&p, Corner::UpLeft), [0, 1, 3]);
		assert_eq!(frontier(&p, Corner::DownRight), [4, 2, 3]);
		assert_eq!(frontier(&p, Corner::UpRight), [3]);
		assert_eq!(frontier(&p, Corner::DownLeft), [0]);
		assert!(frontier(&[], Corner::UpLeft).is_empty());
	}

	#[test]
	fn equal_points_share_the_frontier() {
		// Neither of two equal points is strictly better: both stay on it.
		let p = pts(&[(1.0, 2.0), (2.0, 1.0), (1.0, 2.0)]);
		assert_eq!(frontier(&p, Corner::UpLeft), [0, 2]);
		// The same x: only the better y; the same y: only the better x.
		let p = pts(&[(1.0, 2.0), (1.0, 4.0), (3.0, 4.0)]);
		assert_eq!(frontier(&p, Corner::UpLeft), [1]);
		assert_eq!(frontier(&p, Corner::DownLeft), [0]);
		assert_eq!(frontier(&p, Corner::UpRight), [2]);
	}

	fn all_close(a: &[f64], b: &[f64]) -> bool {
		a.len() == b.len()
			&& a
				.iter()
				.zip(b)
				.all(|(x, y)| (x - y).abs() <= 1e-9 * y.abs().max(1.0))
	}

	#[test]
	fn log_ticks_step_1_2_5_or_by_decades() {
		let t = log_ticks(0.9, 6.0, 5);
		assert!(all_close(&t, &[1.0, 2.0, 5.0]), "{t:?}");
		// 1-2-5 would be eight ticks: decades instead.
		let t = log_ticks(0.08, 40.0, 5);
		assert!(all_close(&t, &[0.1, 1.0, 10.0]), "{t:?}");
		// Ten decades thin to every third.
		let t = log_ticks(1e-3, 1e6, 4);
		assert!(all_close(&t, &[1e-3, 1.0, 1e3, 1e6]), "{t:?}");
		// Inside one step: even ticks between.
		let t = log_ticks(1.25, 1.75, 4);
		assert!(all_close(&t, &[1.4, 1.6]), "{t:?}");
		// Not a log domain.
		assert!(log_ticks(0.0, 10.0, 5).is_empty());
		assert!(log_ticks(5.0, 5.0, 5).is_empty());
		assert!(log_ticks(10.0, 1.0, 5).is_empty());
	}

	#[test]
	fn a_log_axis_leaves_out_what_is_not_above_zero() {
		let a = Axis::new([0.0, -1.0, 10.0, 100.0, f64::NAN], true, [0.0, 0.0], 5).expect("an axis");
		assert!(close(a.lo, 10.0) && close(a.hi, 100.0), "{a:?}");
		assert!(close(a.place(10.0), 0.0) && close(a.place(31.622_776_6), 0.5));
		assert_eq!(a.place(1000.0), 1.0);
		assert_eq!(Axis::new([0.0, -3.0], true, [0.0, 0.0], 5), None);
		assert_eq!(Axis::new([], false, [0.0, 0.0], 5), None);
		// One value: half a decade each way, the value in the middle.
		let a = Axis::new([3.0], true, [0.0, 0.0], 5).expect("an axis");
		assert!(close(a.lo.log10(), 3f64.log10() - 0.5) && close(a.place(3.0), 0.5), "{a:?}");
	}

	#[test]
	fn a_linear_axis_pads_its_span_and_ticks_inside_it() {
		let a = Axis::new([0.0, 100.0], false, [0.1, 0.2], 4).expect("an axis");
		assert!(close(a.lo, -10.0) && close(a.hi, 120.0), "{a:?}");
		assert!(all_close(&a.ticks, &[0.0, 50.0, 100.0]), "{a:?}");
		// One value at zero still spans something.
		let a = Axis::new([0.0], false, [0.0, 0.0], 4).expect("an axis");
		assert!(close(a.lo, -1.0) && close(a.hi, 1.0), "{a:?}");
	}

	#[test]
	fn labels_flip_sides_and_drop_when_both_overlap() {
		let at = |x| Callout {
			at:   DVec2::new(x, 50.0),
			r:    4.0,
			w:    30.0,
			h:    14.0,
			line: 14.0,
			pin:  false,
		};
		let placed = callouts(&[at(50.0), at(50.0), at(50.0)], &[], 200.0);
		let [Some((a, false)), Some((b, true)), None] = placed[..] else {
			panic!("{placed:?}")
		};
		// Right of the dot past the gap, left of it the other way; the name
		// line centered on the dot.
		assert!(close(a.x, 58.0) && close(b.x, 12.0) && close(a.y, 43.0), "{placed:?}");
		// Near the right edge the left side goes first.
		assert!(matches!(callouts(&[at(190.0)], &[], 200.0)[..], [Some((_, true))]));
	}

	#[test]
	fn labels_keep_off_other_marked_dots_unless_pinned() {
		let c = Callout {
			at:   DVec2::new(50.0, 50.0),
			r:    4.0,
			w:    30.0,
			h:    14.0,
			line: 14.0,
			pin:  false,
		};
		// Its own dot is never in the way; another on the right sends it left.
		let own = (c.at, 4.0);
		let right = (DVec2::new(70.0, 50.0), 4.0);
		assert!(matches!(callouts(&[c], &[own, right], 200.0)[..], [Some((_, true))]));
		// Dots both ways: dropped, unless pinned, which takes the right anyway.
		let left = (DVec2::new(30.0, 50.0), 4.0);
		assert!(matches!(callouts(&[c], &[own, right, left], 200.0)[..], [None]));
		let pinned = Callout { pin: true, ..c };
		assert!(matches!(callouts(&[pinned], &[right, left], 200.0)[..], [Some((_, false))]));
	}

	#[test]
	fn donut_segments_share_the_ring_with_gaps() {
		let (a, round) = arcs(&[50.0, 0.0, 50.0, -3.0, f64::NAN], 12.0, RING, GAP);
		assert!(round, "two halves are long enough for round caps");
		assert_eq!([a[1], a[3], a[4]], [None, None, None]);
		let (Some((d0, s0)), Some((d2, s2))) = (a[0], a[2]) else {
			panic!("{a:?}")
		};
		// Each half keeps its gap and caps inside its 50 hundredths.
		assert!(close(d0, d2) && d0 < 50.0 - GAP, "{d0}");
		assert!(close(s0, (50.0 - d0) / 2.0) && close(s2, 50.0 + s0), "{s0} {s2}");
		// One segment is the whole ring; a sliver keeps the caps square.
		let (a, round) = arcs(&[7.0], 12.0, RING, GAP);
		assert_eq!((a, round), (vec![Some((100.0, 0.0))], false));
		let (_, round) = arcs(&[99.0, 1.0], 12.0, RING, GAP);
		assert!(!round);
		assert_eq!(arcs(&[0.0, 0.0], 12.0, RING, GAP), (vec![None, None], false));
	}
}
