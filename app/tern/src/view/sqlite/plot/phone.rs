//! The Plot page on the phone (`styles/sqlite-phone-query.css`): the Plot
//! sheet as a full page over the table.
//!
//! ```text
//! .sqq-pl
//!   .sqq-head     Plot · 25 rows                              (⋯)
//!   .sqq-pl-chips X album ▾ · minutes · tracks Y2 · Reset zoom
//!   .sqq-pl-side  a label X plotted sideways: label, bar, value per row
//!   .sqq-pl-slot  a numeric X: the desktop chart (pinch zooms it)
//!   .sqq-seg      Bars · Line · Points · Stacked
//!   .bp           Load all · Copy · Save
//! ```
//!
//! Series are chips, the plotted ones first: a tap plots or drops the column
//! (a selection tick; the row scrolls back to its start), a long press moves
//! it to the other Y axis. Press and hold a row of the sideways chart for its
//! readout; sliding along snaps it from row to row with a selection tick
//! each. A pinch zooms a line or point chart, from the data's own span in to
//! a fiftieth of it, with a rigid tap at either limit; the Reset zoom chip is
//! its twin.

use stencil_db::sqlite::project::{LineStyle, PointShape};
use stencil_i18n::tr;
use stencil_kit::MenuItem;
use stencil_ui::{Document, NodeId, PointerButton, RetainedComponent, Tag, css::Length, ui};
use tern_icons::Icon;

use super::{
	PlotView, Toggle,
	chart::{self, ColumnType, YAxis, Zoom},
};
use crate::view::{
	Tern,
	block_pill::{self, Act, Pill},
	sqlite::phone_query::{self, HeadAction, PageHead},
	touch::{self, Haptic},
};

/// The chart type segment's choices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
	/// Bars side by side.
	#[default]
	Bars,
	/// Points joined by a line.
	Line,
	/// Points alone.
	Points,
	/// Bars stacked.
	Stacked,
}

impl Kind {
	/// Every kind, in the segment's order, with its label.
	const ALL: [(Self, &'static str, &'static str); 4] = [
		(Self::Bars, "Bars", "sqlite.plot_phone.kind_bars"),
		(Self::Line, "Line", "sqlite.plot_phone.kind_line"),
		(Self::Points, "Points", "sqlite.plot_phone.kind_points"),
		(Self::Stacked, "Stacked", "sqlite.plot_phone.kind_stacked"),
	];
}

/// The shared phone controls stay mounted when the plot changes type.
#[derive(Clone, Copy)]
pub(super) struct Page {
	pub(super) root: NodeId,
	pill:            Pill,
}

/// Interaction state specific to the phone.
#[derive(Default)]
pub(super) struct Phone {
	/// The chart type (a label X keeps it here; a numeric X maps it to the
	/// line style).
	pub kind: Kind,
	/// The row held for its readout.
	pub held: Option<usize>,
	/// The pinch presses against a zoom limit (its rigid tap played).
	at_limit: bool,
}

#[derive(Clone, Copy, Default)]
struct SideHolding(bool);

pub(super) fn mount(ui: &mut Document, parent: NodeId) -> Page {
	let root = ui.create(Tag::Div);
	ui.add_class(root, "sqq-pl");
	ui.append(parent, root);
	phone_query::pushable(ui, parent);
	Page { root, pill: block_pill::mount(ui, root) }
}

pub(super) fn wire(ui: &mut Document, page: Page, id: u64) {
	ui.on_action(page.root, move |doc, act: &PlotChipsAct| {
		let act = act.clone();
		crate::view::defer(doc, move |app| match act {
			PlotChipsAct::XMenu(anchor) => x_menu(app, id, anchor),
			PlotChipsAct::ToggleY(axis, name) => {
				touch::haptic(app, Haptic::Selection);
				super::toggle_y(app, id, axis, &name);
			},
			PlotChipsAct::YMenu { name, axis, x, y } => {
				touch::haptic(app, Haptic::Medium);
				let (n1, n2) = (name.clone(), name);
				let to = if axis == YAxis::Y2 {
					tr!("sqlite.plot_phone.move_to_y1")
				} else {
					tr!("sqlite.plot_phone.move_to_y2")
				};
				let other = if axis == YAxis::Y2 {
					YAxis::Y1
				} else {
					YAxis::Y2
				};
				let items = vec![MenuItem::new(to).on_click(move |doc: &mut Document| {
					let (n1, n2) = (n1.clone(), n2.clone());
					crate::view::defer(doc, move |app| {
						if on_axis(app, id, axis, &n1) {
							super::toggle_y(app, id, axis, &n1);
						}
						super::toggle_y(app, id, other, &n2);
					});
				})];
				crate::view::menus::open_at(app, x, y, items);
			},
			PlotChipsAct::ResetZoom => super::reset_view(app, id),
		});
		true
	});
	ui.on_action(page.root, move |doc, act: &PlotSegAct| {
		let PlotSegAct::Pick(kind) = *act;
		crate::view::defer(doc, move |app| set_kind(app, id, kind));
		true
	});
}

fn hold(doc: &mut Document, side: NodeId, id: u64, y: f32) {
	let row = row_at(doc, side, y);
	crate::view::defer(doc, move |app| set_held(app, id, row));
}

fn release(doc: &mut Document, side: NodeId, id: u64) {
	if doc.take_state::<SideHolding>(side).is_some() {
		doc.release_pointer_capture();
		crate::view::defer(doc, move |app| release_held(app, id));
	}
}

/// A numeric X places the same chart as desktop into this page. Its event
/// handlers, focus, SVG geometry and export target travel with it.
pub(super) fn sync(ui: &mut Document, plot: &PlotView, enabled: bool) {
	let pane = plot.parts(ui);
	let (page, chart) = (pane.page, pane.chart);
	let bars = plot.data.as_ref().is_some_and(chart::Data::bars);
	let now = segment(plot, bars);
	let locale = stencil_i18n::revision();
	let key = (
		enabled,
		plot.built_seq,
		plot.loaded,
		now,
		plot.phone.held,
		plot.zoom != Zoom::default(),
		locale,
	);
	ui.memo::<Page, _>(page.root, key, |ui, root| {
		if enabled {
			render_page(ui, root, page, chart, plot, now, bars);
		}
	});
	if !enabled {
		return;
	}
	let id = plot.id;
	let (loaded, total) = plot.loaded;
	let partial = total.is_some_and(|t| t > loaded);
	let drawn = plot.data.is_some();
	ui.memo::<Pill, _>(page.pill.root, (partial, drawn, locale), |ui, _| {
		block_pill::set(ui, page.pill, vec![
			Act::new(tr!("sqlite.plot_phone.load_all"))
				.icon(Icon::Download)
				.key("load-all")
				.off(!partial)
				.on_click(move |doc| crate::view::defer(doc, move |app| super::load_all(app, id))),
			Act::new(tr!("sqlite.plot_phone.copy"))
				.icon(Icon::Copy)
				.bare()
				.key("copy")
				.off(!drawn)
				.on_click(move |doc| crate::view::defer(doc, move |app| super::copy_image(app, id))),
			Act::new(tr!("sqlite.plot_phone.save"))
				.icon(Icon::Save)
				.key("save")
				.off(!drawn)
				.on_click(move |doc| crate::view::defer(doc, move |app| super::ask_save(app, id))),
		]);
	});
}

fn render_page(
	ui: &mut Document,
	root: NodeId,
	page: Page,
	chart: NodeId,
	plot: &PlotView,
	now: Kind,
	bars: bool,
) {
	let drawn = plot.data.is_some();
	let id = plot.id;
	let (side, readout) = sideways(plot, bars);
	let (loaded, total) = plot.loaded;
	let rows = match total {
		Some(t) if t > loaded => tr!(
			"sqlite.plot_phone.loaded_of_t_rows",
			loaded = stencil_i18n::Arg::display(&loaded),
			t = stencil_i18n::Arg::display(&t)
		),
		_ => tr!(
			"sqlite.plot_phone.loaded_row_value",
			loaded = stencil_i18n::Arg::display(&loaded),
			value = stencil_i18n::Arg::display(&(if loaded == 1 { "" } else { "s" }))
		),
	};
	let menu = tr!("sqlite.plot_phone.plot_options");
	let page_title = tr!("sqlite.plot.plot");
	ui!(patch ui, root =>
		<div class="sqq-pl" class:sideways={bars} class:numeric={!bars && drawn}>
			<PageHead title={page_title.as_ref()} sub={&rows} menu={&menu}
				on:action={move |doc, _, act: &HeadAction| {
					if let HeadAction::Menu(anchor) = *act {
						doc.emit(root, super::PlotAct::OptionsMenu(anchor));
					}
					true
				}}/>
			<PlotChips props={chips(plot)} memo={(plot.built_seq, plot.zoom != Zoom::default(), stencil_i18n::revision())}/>
			<PlotSide props={side}
				on:pointerdown={move |doc, ev| {
					if ev.button == PointerButton::Secondary {
						ev.prevent();
						ev.stop();
						doc.set_pointer_capture(ev.current);
						doc.set_state(ev.current, SideHolding(true));
						hold(doc, ev.current, id, ev.y);
					}
				}}
				on:pointermove={move |doc, ev| {
					if doc.state::<SideHolding>(ev.current).is_some_and(|h| h.0) {
						ev.prevent();
						hold(doc, ev.current, id, ev.y);
					}
				}}
				on:pointerup={move |doc, ev| release(doc, ev.current, id)}
				on:pointercancel={move |doc, ev| release(doc, ev.current, id)}/>
			<div class="sqq-pl-slot" on:magnify={move |doc, ev| {
				let scale = ev.scale;
				ev.prevent();
				if scale > 0.0 && (scale - 1.0).abs() > f32::EPSILON {
					crate::view::defer(doc, move |app| pinch_at(app, id, scale));
				}
			}}>
				{chart}
			</div>
			<PlotReadout props={readout}/>
			<PlotSeg props={now}/>
			{page.pill.root}
		</div>
	);
}

#[derive(Clone, PartialEq, Eq)]
struct PlotChipCol {
	index: Option<usize>,
	name:  String,
	axis:  YAxis,
	color: Option<String>,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct PlotChipsProps {
	x_label:    String,
	cols:       Vec<PlotChipCol>,
	reset_zoom: bool,
}

#[derive(Clone)]
enum PlotChipsAct {
	XMenu(NodeId),
	ToggleY(YAxis, String),
	YMenu { name: String, axis: YAxis, x: f32, y: f32 },
	ResetZoom,
}

struct PlotChips;

impl RetainedComponent for PlotChips {
	type Action = PlotChipsAct;
	type Props<'a> = PlotChipsProps;
	type State = PlotChipsProps;

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Div);
		doc.add_class(root, "sqq-pl-chips");
		doc.set_attr(root, "role", "toolbar");
		doc.set_attr(root, "aria-label", tr!("sqlite.plot_phone.axes_and_series"));
		doc.append(parent, root);
		(root, props)
	}

	fn patch(doc: &mut Document, root: NodeId, state: &mut Self::State, props: Self::Props<'_>) {
		// A tapped series moves to the start of the row. Reveal it there.
		let mut active = state
			.cols
			.iter()
			.filter(|c| c.color.is_some())
			.map(|c| c.index);
		if !active.by_ref().eq(
			props
				.cols
				.iter()
				.filter(|c| c.color.is_some())
				.map(|c| c.index),
		) {
			doc.scroll_to(root, 0.0, 0.0, stencil_ui::ScrollBehavior::Smooth);
		}
		*state = props;
	}

	fn render(doc: &mut Document, root: NodeId, p: &mut Self::State) {
		ui!(patch doc, root =>
			<div class="sqq-pl-chips" role="toolbar" aria-label={tr!("sqlite.plot_phone.axes_and_series")}>
				<button class="sqq-pchip x tp-press" type="button" data-key="x" aria-haspopup="menu"
					aria-label={tr!("sqlite.plot_phone.x_axis_x_label", x_label = stencil_i18n::Arg::display(&p.x_label))}
					on:click={move |doc, ev| doc.emit(root, PlotChipsAct::XMenu(ev.current))}>
					<span class="sqq-pchip-k">"X"</span><span>{p.x_label.clone()}</span><i:chev/>
				</button>
				for (col, axis, name) in p.cols.iter().map(|c| (c, c.axis, c.name.clone())), key = col.index {
					<button class="sqq-pchip tp-press" class:on={col.color.is_some()} type="button" role="switch"
						aria-checked={if col.color.is_some() { "true" } else { "false" }}
						data-key={format!("y-{}", col.name)}
						style:--c={col.color.as_deref()}
						on:click={PlotChipsAct::ToggleY(col.axis, col.name.clone())}
						on:pointerdown={move |doc, ev| {
							if ev.button == PointerButton::Secondary {
								ev.prevent();
								ev.stop();
								doc.emit(root, PlotChipsAct::YMenu { name: name.clone(), axis, x: ev.x, y: ev.y });
							}
						}}>
						<i class="sqq-pchip-dot" aria-hidden="true"/><span>{col.name.clone()}</span>
						if col.axis == YAxis::Y2 {
							<span class="sqq-pchip-y2">"Y2"</span>
						}
					</button>
				}
				if p.reset_zoom {
					<button class="sqq-pchip tp-press" type="button" data-key="reset-zoom"
						on:click={move |doc, _| doc.emit(root, PlotChipsAct::ResetZoom)}>
						<i:fit/>{tr!("sqlite.plot_phone.reset_zoom")}
					</button>
				}
			</div>
		);
	}
}

/// The X chip, a chip per numeric column (plotted ones first), and Reset
/// zoom while zoomed.
fn chips(plot: &PlotView) -> PlotChipsProps {
	let x = &plot.settings.x_axis;
	let x_label = if x.is_empty() {
		String::from("choose")
	} else {
		x.clone()
	};
	let active = |name: &str| {
		plot.settings.y1.get(name).is_some_and(|s| s.active)
			|| plot.settings.y2.get(name).is_some_and(|s| s.active)
	};
	let mut cols: Vec<_> = plot
		.columns
		.iter()
		.filter(|c| c.ty == ColumnType::Numeric && c.name != *x)
		.collect();
	cols.sort_by_key(|c| !active(&c.name));
	let col_props = cols
		.into_iter()
		.map(|col| {
			let y1 = plot.settings.y1.get(&col.name).filter(|s| s.active);
			let y2 = plot.settings.y2.get(&col.name).filter(|s| s.active);
			let on = y1.or(y2);
			let axis = if y2.is_some() { YAxis::Y2 } else { YAxis::Y1 };
			let color = on.map(|s| {
				if s.color.is_empty() {
					super::PALETTE[0].to_owned()
				} else {
					s.color.clone()
				}
			});
			PlotChipCol { index: col.index, name: col.name.clone(), axis, color }
		})
		.collect();
	PlotChipsProps { x_label, cols: col_props, reset_zoom: plot.zoom != Zoom::default() }
}

/// Whether column `name` plots on `axis` in block `id`.
fn on_axis(app: &Tern, id: u64, axis: YAxis, name: &str) -> bool {
	app.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.is_some_and(|v| {
			let map = if axis == YAxis::Y2 {
				&v.plot.settings.y2
			} else {
				&v.plot.settings.y1
			};
			map.get(name).is_some_and(|s| s.active)
		})
}

/// The X chip's menu: every column.
fn x_menu(app: &mut Tern, id: u64, anchor: NodeId) {
	let Some(plot) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.map(|v| &v.plot)
	else {
		return;
	};
	let items = plot
		.columns
		.iter()
		.map(|c| {
			let name = c.name.clone();
			MenuItem::new(c.name.clone())
				.checked(c.name == plot.settings.x_axis)
				.sub(c.ty.display_label())
				.on_click(move |doc: &mut Document| {
					let name = name.clone();
					crate::view::defer(doc, move |app| {
						touch::haptic(app, Haptic::Selection);
						if app
							.stage
							.registered::<crate::view::sqlite::SqliteView>(id)
							.is_none_or(|v| v.plot.settings.x_axis != name)
						{
							super::set_x(app, id, &name);
						}
					});
				})
		})
		.collect();
	crate::view::menus::toggle_below(app, anchor, items);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PlotSegAct {
	Pick(Kind),
}

struct PlotSeg;

impl RetainedComponent for PlotSeg {
	type Action = PlotSegAct;
	type Props<'a> = Kind;
	type State = Kind;

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Div);
		doc.add_class(root, "sqq-seg");
		doc.set_attr(root, "role", "radiogroup");
		doc.set_attr(root, "aria-label", tr!("sqlite.plot_phone.chart_type"));
		doc.append(parent, root);
		(root, props)
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut Self::State, props: Self::Props<'_>) {
		*state = props;
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut Self::State) {
		let now = *state;
		ui!(patch doc, root =>
			<div class="sqq-seg" role="radiogroup" aria-label={tr!("sqlite.plot_phone.chart_type")}>
				for (kind, label, label_key) in Kind::ALL, key = label {
					<button class="sqq-seg-b tp-press" class:on={kind == now} type="button" role="radio"
						aria-checked={if kind == now { "true" } else { "false" }}
						data-key={format!("kind-{}", label.to_lowercase())}
						on:click={move |doc, _| doc.emit(root, PlotSegAct::Pick(kind))}>{tr!(label_key)}</button>
				}
			</div>
		);
	}
}

/// The chart type segment.
fn segment(plot: &PlotView, bars: bool) -> Kind {
	if bars {
		if plot.settings.stacked_bars
			&& plot.phone.kind != Kind::Line
			&& plot.phone.kind != Kind::Points
		{
			Kind::Stacked
		} else {
			plot.phone.kind
		}
	} else {
		match plot.line {
			LineStyle::None => Kind::Points,
			LineStyle::Impulse => Kind::Bars,
			_ => Kind::Line,
		}
	}
}

/// A chart type chosen.
fn set_kind(app: &mut Tern, id: u64, kind: Kind) {
	touch::haptic(app, Haptic::Selection);
	let Some(plot) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.map(|v| &mut v.plot)
	else {
		return;
	};
	let bars = plot.data.as_ref().is_some_and(chart::Data::bars);
	plot.phone.kind = kind;
	plot.phone.held = None;
	if bars {
		super::set_toggle(app, id, Toggle::Stacked, Some(kind == Kind::Stacked));
		return;
	}
	match kind {
		Kind::Line => super::set_line(app, id, LineStyle::Line),
		Kind::Points => {
			super::set_line(app, id, LineStyle::None);
			super::set_shape(app, id, PointShape::Disc);
		},
		Kind::Bars | Kind::Stacked => super::set_line(app, id, LineStyle::Impulse),
	}
}

struct SideMark {
	series: (YAxis, usize),
	x:      Option<f32>,
	width:  Option<f32>,
}

fn percent(value: f32) -> Length {
	Length::Percent((value * 100.0).round_ties_even() / 100.0)
}

struct SideRowItem {
	idx:   usize,
	label: String,
	value: String,
	held:  bool,
	marks: Vec<SideMark>,
}

#[derive(Default)]
struct PlotSideProps {
	empty:     bool,
	kind:      Kind,
	y1_colors: Vec<String>,
	y2_colors: Vec<String>,
	rows:      Vec<SideRowItem>,
}

struct PlotSide;

impl RetainedComponent for PlotSide {
	type Action = std::convert::Infallible;
	type Props<'a> = PlotSideProps;
	type State = PlotSideProps;

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Div);
		doc.add_class(root, "sqq-pl-side");
		doc.set_attr(root, "role", "img");
		doc.set_attr(root, "aria-label", tr!("sqlite.plot_phone.plot"));
		doc.append(parent, root);
		(root, props)
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut Self::State, props: Self::Props<'_>) {
		*state = props;
	}

	fn render(doc: &mut Document, root: NodeId, p: &mut Self::State) {
		let y1_class = match p.kind {
			Kind::Points => "sqq-pl-pt",
			Kind::Line => "sqq-pl-pt line",
			Kind::Stacked => "sqq-pl-bar st",
			Kind::Bars => "sqq-pl-bar",
		};
		let grouped = p.kind == Kind::Bars;
		ui!(patch doc, root =>
			<div class="sqq-pl-side" role="img" aria-label={tr!("sqlite.plot_phone.plot")}>
				if p.empty {
					<p class="sqq-help">{tr!("sqlite.plot_phone.choose_a_series_to_plot")}</p>
				} else {
					for row in &p.rows, key = row.idx {
						<div class="sqq-pl-row" class:held={row.held}>
							<span class="sqq-pl-lb">{row.label.clone()}</span>
							<span class="sqq-pl-tr">
								for (mark, (axis, k)) in row.marks.iter().map(|m| (m, m.series)), key = mark.series {
									<i class={if axis == YAxis::Y1 { y1_class } else { "sqq-pl-pt y2" }}
										style:--c={if axis == YAxis::Y1 { &p.y1_colors[k] } else { &p.y2_colors[k] }}
										style:--x={mark.x.map(percent)} style:--w={mark.width.map(percent)}
										style:--k={(grouped && axis == YAxis::Y1).then_some(k)}
										style:--n={(grouped && axis == YAxis::Y1).then_some(p.y1_colors.len())}/>
								}
							</span>
							<span class="sqq-pl-v">{row.value.clone()}</span>
						</div>
					}
				}
			</div>
		);
	}
}

#[derive(Clone, Default, PartialEq, Eq)]
struct PlotReadoutProps {
	row:   Option<usize>,
	label: String,
	model: usize,
	line:  String,
}

struct PlotReadout;

impl RetainedComponent for PlotReadout {
	type Action = std::convert::Infallible;
	type Props<'a> = PlotReadoutProps;
	type State = PlotReadoutProps;

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Div);
		doc.add_class(root, "sqq-pl-rd");
		doc.set_attr(root, "role", "status");
		doc.set_attr(root, "hidden", "");
		doc.append(parent, root);
		(root, props)
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut Self::State, props: Self::Props<'_>) {
		*state = props;
	}

	fn render(doc: &mut Document, root: NodeId, p: &mut Self::State) {
		ui!(patch doc, root =>
			<div class="sqq-pl-rd" role="status" hidden={p.row.is_none()} style:--row={p.row}>
				if p.row.is_some() {
					<div class="sqq-pl-rt">
						<b>{p.label.clone()}</b>
						<span>{tr!("sqlite.plot_phone.row_model", model = stencil_i18n::Arg::display(&p.model))}</span>
					</div>
					<div class="sqq-pl-rv">{p.line.clone()}</div>
				}
			</div>
		);
	}
}

/// A label X plotted sideways: a row per label with its bars (or points)
/// and the first series' value.
fn sideways(plot: &PlotView, bars: bool) -> (PlotSideProps, PlotReadoutProps) {
	let Some(data) = plot.data.as_ref().filter(|_| bars) else {
		return Default::default();
	};
	if data.series.is_empty() {
		return (PlotSideProps { empty: true, ..Default::default() }, PlotReadoutProps::default());
	}
	let kind = if plot.settings.stacked_bars && plot.phone.kind == Kind::Bars {
		Kind::Stacked
	} else {
		plot.phone.kind
	};
	let y1: Vec<&chart::Series> = data.series.iter().filter(|s| s.axis == YAxis::Y1).collect();
	let y2: Vec<&chart::Series> = data.series.iter().filter(|s| s.axis == YAxis::Y2).collect();
	let max_of = |series: &[&chart::Series], stacked: bool| -> f64 {
		(0..data.x.len())
			.map(|r| {
				let vals = series.iter().map(|s| s.y[r]).filter(|v| v.is_finite());
				if stacked {
					vals.map(|v| v.max(0.0)).sum()
				} else {
					vals.fold(0.0, f64::max)
				}
			})
			.fold(0.0, f64::max)
	};
	let m1 = max_of(&y1, kind == Kind::Stacked).max(f64::MIN_POSITIVE);
	let m2 = max_of(&y2, false).max(f64::MIN_POSITIVE);
	let rows = data
		.labels
		.iter()
		.enumerate()
		.map(|(r, label)| {
			let mut marks = Vec::new();
			let mut start = 0.0;
			for (k, s) in y1.iter().enumerate() {
				let v = s.y[r];
				if !v.is_finite() {
					continue;
				}
				let w = (v.max(0.0) / m1 * 100.0) as f32;
				let (x, width) = match kind {
					Kind::Points | Kind::Line => (Some(w), None),
					Kind::Stacked => {
						let x = start;
						start += w;
						(Some(x), Some(w))
					},
					Kind::Bars => (None, Some(w)),
				};
				marks.push(SideMark { series: (YAxis::Y1, k), x, width });
			}
			for (k, s) in y2.iter().enumerate() {
				let v = s.y[r];
				if v.is_finite() {
					let x = (v.max(0.0) / m2 * 100.0) as f32;
					marks.push(SideMark { series: (YAxis::Y2, k), x: Some(x), width: None });
				}
			}
			SideRowItem {
				idx: plot.rows[r],
				label: label.clone(),
				value: data
					.series
					.first()
					.map_or_default(|s| chart::format_number(s.y[r], true, [0.0, m1])),
				held: plot.phone.held == Some(r),
				marks,
			}
		})
		.collect();
	let readout = match plot.phone.held.filter(|&r| r < data.labels.len()) {
		Some(r) => {
			let model = plot.rows.get(r).copied().unwrap_or(r) + 1;
			let line = data
				.series
				.iter()
				.map(|s| format!("{} {}", s.name, chart::format_number(s.y[r], true, [0.0, m1])))
				.collect::<Vec<_>>()
				.join(" · ");
			PlotReadoutProps { row: Some(r), label: data.labels[r].clone(), model, line }
		},
		None => PlotReadoutProps::default(),
	};
	let side = PlotSideProps {
		empty: false,
		kind,
		y1_colors: y1.iter().map(|s| s.color.clone()).collect(),
		y2_colors: y2.iter().map(|s| s.color.clone()).collect(),
		rows,
	};
	(side, readout)
}

/// Search the laid-out rows, snapping to the first or last at the edges.
fn row_at(doc: &mut Document, side: NodeId, y: f32) -> Option<usize> {
	let n = doc.component_state::<PlotSide>(side)?.rows.len();
	let (mut lo, mut hi) = (0, n.checked_sub(1)?);
	while lo < hi {
		let mid = (lo + hi) / 2;
		let row = doc.children(side)[mid];
		let rect = doc.rect(row).raw();
		if y < rect.y + rect.h {
			hi = mid;
		} else {
			lo = mid + 1;
		}
	}
	Some(lo)
}

/// The finger lifts: the readout goes.
fn release_held(app: &mut Tern, id: u64) {
	if app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.is_some_and(|v| v.plot.phone.held.is_some())
	{
		set_held(app, id, None);
	}
}

/// Holds `row` (a selection tick when it changes).
fn set_held(app: &mut Tern, id: u64, row: Option<usize>) {
	let Some(plot) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.map(|v| &mut v.plot)
	else {
		return;
	};
	if plot.phone.held == row {
		return;
	}
	plot.phone.held = row;
	if row.is_some() {
		touch::haptic(app, Haptic::Selection);
	}
	app.render();
}

/// Block `id` holds sideways row `row` (scenarios: `sqlite plot readout`).
pub fn readout(app: &mut Tern, id: u64, row: Option<usize>) {
	set_held(app, id, row);
}

/// A pinch on the numeric chart: it zooms about its center, within the
/// limits of [`super::pinch_zoom`]; reaching one plays the rigid tap once,
/// until the pinch moves off it.
fn pinch_at(app: &mut Tern, id: u64, scale: f32) {
	let limit = super::pinch_zoom(app, id, f64::from(1.0 / scale));
	let Some(phone) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.map(|v| &mut v.plot.phone)
	else {
		return;
	};
	let hit = limit && !phone.at_limit;
	phone.at_limit = limit;
	if hit {
		touch::haptic(app, Haptic::Rigid);
	}
	app.render();
}
