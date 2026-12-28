//! The Network widget in the bar: this machine's traffic, from the meters'
//! samples (`net_rx`, `net_tx`), in four styles.
//!
//! - **Mirror** (`graph`, the default): the meters' window as a mirrored graph,
//!   received above the axis and sent below on one scale, then the total speed
//!   now. The shape of the traffic and its size in the room of one number; the
//!   card has the rest.
//! - **Speeds** (`text`): download and upload now, each behind its arrow, the
//!   arrow lighting with the traffic it carries; figures in fixed columns, so
//!   the bar holds still as they change.
//! - **Activity** (`activity`): the menu bar's two stacked arrows, each lit by
//!   its direction's traffic, then the total speed.
//! - **Bars** (`bars`): the last [`BARS`] samples as mirrored columns, no text:
//!   the narrowest, for a full bar.
//!
//! Every style draws the same elements on every sample (fixed counts of
//! points and columns), so the bar updates in place. Nothing sampled yet,
//! the widget is blank.

use stencil_i18n::tr;
use stencil_math::{DSize, DVec2};
use stencil_procs::Vitals;
use stencil_ui::{SvgElement, Tag};
use tern_icons::Icon;

use super::{
	super::{
		draw::{Glyph, SPAN, Tree},
		tree::El,
	},
	BYTES_MAX, Cx, Face, StyleDef, reading,
};
use crate::widgets::Builtin;

/// Its styles, the default first.
pub const STYLES: &[StyleDef] = &[
	StyleDef { word: "graph", label: "widgets.skins_network.mirror" },
	StyleDef { word: "text", label: "widgets.skins_network.speeds" },
	StyleDef { word: "activity", label: "widgets.skins_network.activity" },
	StyleDef { word: "bars", label: "widgets.skins_network.bars" },
];

/// The mirrored graph's box (user units = px).
const GRAPH: DSize = DSize::new(40.0, 16.0);
/// How many samples the Bars style shows.
const BARS: usize = 12;
/// The Bars style's box: [`BARS`] 2-unit columns, one every 3 units.
const COLUMNS: DSize = DSize::new(35.0, 16.0);
/// The least a scale reads (bytes/s), so an idle line stays low.
const FLOOR: u64 = 64 << 10;
/// From this speed (bytes/s) a direction counts as carrying traffic.
const ON: u64 = 4 << 10;
/// From this speed (bytes/s) a direction counts as busy.
const BUSY: u64 = 256 << 10;

/// What it shows in style `style` (a word of [`STYLES`]).
pub fn face(cx: &Cx<'_>, style: &str) -> Face {
	let history = &cx.app.widgets.feeds.vitals;
	let Some(now) = history.back() else {
		return Face::Blank(Builtin::Network.name().to_owned());
	};
	let els = match style {
		"text" => speeds(now),
		"activity" => activity(now),
		"bars" => bars(history),
		_ => mirror(history, now),
	};
	Face::Tree(Tree { els, title: title(history, now), ..Tree::default() })
}

/// Mirror: the mirrored graph of the window, then the total speed.
fn mirror(history: &std::collections::VecDeque<Vitals>, now: &Vitals) -> Vec<El> {
	let DSize { w, h } = GRAPH;
	let mid = h / 2.0;
	let top = scale(history);
	let n = history.len().min(SPAN);
	let recent = || history.iter().skip(history.len() - n);
	let half = |of: fn(&Vitals) -> u64, sign: f64| {
		let pts: Vec<Option<DVec2>> = recent()
			.enumerate()
			.map(|(i, s)| {
				let x = stencil_kit::meter::at(SPAN - n + i, SPAN);
				let y = sign.mul_add(share(of(s), top).mul_add(mid - 1.5, 0.5), mid);
				Some(DVec2::new(x, 1.0 - y / h))
			})
			.collect();
		let (line, area) = stencil_kit::meter::paths(&pts, w, h, mid);
		let tip = pts
			.last()
			.copied()
			.flatten()
			.unwrap_or(DVec2::new(1.0, 0.5));
		(line, area, (tip.x * w, (1.0 - tip.y) * h))
	};
	let (rx_line, rx_area, tip) = half(|s| s.net_rx, -1.0);
	let (tx_line, tx_area, _) = half(|s| s.net_tx, 1.0);
	let svg = El::svg("wg-network-mirror", w, h)
		.kid(
			El::new(Tag::SvgElement(SvgElement::Line), "wg-network-axis")
				.attr("x1", "0")
				.attr("x2", format!("{w}"))
				.attr("y1", format!("{mid}"))
				.attr("y2", format!("{mid}"))
				.attr("stroke", "currentColor")
				.attr("stroke-width", "1"),
		)
		.kid(wave("wg-network-rx", rx_area, rx_line, 0.2))
		.kid(wave("wg-network-tx", tx_area, tx_line, 0.16))
		.kid(
			El::new(Tag::SvgElement(SvgElement::Circle), "wg-network-tip")
				.attr("cx", format!("{:.1}", tip.0))
				.attr("cy", format!("{:.1}", tip.1))
				.attr("r", "1.4")
				.attr("fill", "currentColor"),
		);
	vec![svg, speed("wg-network-total", total(now))]
}

/// One half of the mirrored graph: its area under its line, in a group
/// of classes `class`.
fn wave(class: &str, area: String, line: String, fill: f64) -> El {
	El::new(Tag::SvgElement(SvgElement::G), class)
		.kid(
			El::new(Tag::SvgElement(SvgElement::Path), "wg-network-area")
				.attr("d", area)
				.attr("fill", "currentColor")
				.attr("fill-opacity", format!("{fill}"))
				.attr("stroke", "none"),
		)
		.kid(
			El::new(Tag::SvgElement(SvgElement::Path), "wg-network-line")
				.attr("d", line)
				.attr("fill", "none")
				.attr("stroke", "currentColor")
				.attr("stroke-width", "1.1")
				.attr("stroke-linecap", "round")
				.attr("stroke-linejoin", "round"),
		)
}

/// Speeds: download and upload, each behind its arrow lit by its traffic.
fn speeds(now: &Vitals) -> Vec<El> {
	let dir = |class: &str, icon: Icon, rate: u64| {
		El::span(format!("wg-network-dir {class}"))
			.attr("data-act", act(rate))
			.kid(El::icon("wg-network-arrow", Glyph::Icon(icon)))
			.kid(speed("wg-network-speed", rate))
	};
	vec![dir("rx", Icon::ArrowDown, now.net_rx), dir("tx", Icon::ArrowUp, now.net_tx)]
}

/// Activity: the two stacked arrows, each lit by its direction, then the
/// total speed.
fn activity(now: &Vitals) -> Vec<El> {
	let arrow = |class: &str, d: &str, rate: u64| {
		El::new(Tag::SvgElement(SvgElement::Path), format!("wg-network-tri {class}"))
			.attr("d", d)
			.attr("data-act", act(rate))
			.attr("fill", "currentColor")
	};
	let svg = El::svg("wg-network-arrows", 8.0, 14.0)
		.kid(arrow("tx", "M4 1.2 7.4 5.6H.6Z", now.net_tx))
		.kid(arrow("rx", "M.6 8.4h6.8L4 12.8Z", now.net_rx));
	vec![svg, speed("wg-network-total", total(now))]
}

/// Bars: the last [`BARS`] samples as columns, received up from the axis
/// and sent down, on one scale.
fn bars(history: &std::collections::VecDeque<Vitals>) -> Vec<El> {
	let h = COLUMNS.h;
	let mid = h / 2.0;
	let top = scale(history);
	let pad = BARS.saturating_sub(history.len());
	let recent: Vec<Option<&Vitals>> = std::iter::repeat_n(None, pad)
		.chain(
			history
				.iter()
				.skip(history.len().saturating_sub(BARS))
				.map(Some),
		)
		.collect();
	let column = |class: &str, x: f64, rate: Option<u64>, up: bool| {
		// A stub keeps the rhythm where nothing moved.
		let len = rate.map_or(0.0, |r| share(r, top).mul_add(mid - 1.5, 0.6));
		let y = if up { mid - 0.5 - len } else { mid + 0.5 };
		El::new(Tag::SvgElement(SvgElement::Rect), class)
			.attr("x", format!("{x}"))
			.attr("y", format!("{y:.2}"))
			.attr("width", "2")
			.attr("height", format!("{len:.2}"))
			.attr("rx", "0.6")
			.attr("fill", "currentColor")
	};
	#[expect(clippy::cast_precision_loss, reason = "a column's place")]
	let x = |i: usize| i as f64 * 3.0;
	let rx = El::new(Tag::SvgElement(SvgElement::G), "wg-network-rx").kids(
		recent
			.iter()
			.enumerate()
			.map(|(i, s)| column("wg-network-col", x(i), s.map(|s| s.net_rx), true)),
	);
	let tx = El::new(Tag::SvgElement(SvgElement::G), "wg-network-tx").kids(
		recent
			.iter()
			.enumerate()
			.map(|(i, s)| column("wg-network-col", x(i), s.map(|s| s.net_tx), false)),
	);
	vec![
		El::svg("wg-network-bars", COLUMNS.w, COLUMNS.h)
			.kid(rx)
			.kid(tx),
	]
}

/// A speed as its figure and unit in a span of classes `class`: `742`
/// `KB/s`, each in the room of its widest.
fn speed(class: &str, rate: u64) -> El {
	let (n, unit) = figure(rate);
	El::span(class)
		.kid(reading("wg-network-n", n, BYTES_MAX))
		.kid(reading("wg-network-u", unit, "MB/s"))
}

/// The tooltip: the speeds now, and the window's peaks.
fn title(history: &std::collections::VecDeque<Vitals>, now: &Vitals) -> String {
	let mut title = tr!(
		"widgets.skins_network.network_down_up",
		value1 = stencil_i18n::Arg::display(&(rate(now.net_rx))),
		value2 = stencil_i18n::Arg::display(&(rate(now.net_tx))),
	);
	let peak_rx = history.iter().map(|s| s.net_rx).max().unwrap_or(0);
	let peak_tx = history.iter().map(|s| s.net_tx).max().unwrap_or(0);
	let secs = history.len() as u64 * super::super::feeds::EVERY.as_secs();
	title.push_str(&tr!(
		"widgets.skins_network.peak",
		down = rate(peak_rx),
		up = rate(peak_tx),
		secs = secs
	));
	title
}

/// How much traffic `rate` is, for an arrow: `idle`, `on` or `busy`.
const fn act(rate: u64) -> &'static str {
	if rate >= BUSY {
		"busy"
	} else if rate >= ON {
		"on"
	} else {
		"idle"
	}
}

/// Received and sent together now.
const fn total(now: &Vitals) -> u64 {
	now.net_rx.saturating_add(now.net_tx)
}

/// `rate` as a share (0–1) of scale `top`.
fn share(rate: u64, top: u64) -> f64 {
	#[expect(clippy::cast_precision_loss, reason = "a graph's share")]
	let share = rate as f64 / top.max(1) as f64;
	share.min(1.0)
}

/// The scale the window's busiest direction sets: a round binary amount at
/// or above it, and never below [`FLOOR`].
#[expect(
	clippy::cast_precision_loss,
	clippy::cast_possible_truncation,
	clippy::cast_sign_loss,
	reason = "a positive graph scale"
)]
fn scale(history: &std::collections::VecDeque<Vitals>) -> u64 {
	let peak = history
		.iter()
		.map(|s| s.net_rx.max(s.net_tx))
		.max()
		.unwrap_or(0)
		.max(FLOOR);
	let mut unit = 1u64;
	while peak / unit >= 1024 {
		unit <<= 10;
	}
	let nice = stencil_kit::meter::nice(peak as f64 / unit as f64);
	(nice * unit as f64).ceil() as u64
}

/// A speed as a figure of at most three characters and its unit: `1.2`
/// `MB/s` (idle: `0` `B/s`).
fn figure(rate: u64) -> (String, &'static str) {
	let (n, unit) = super::bytes(rate);
	let unit = match unit {
		"KB" => "KB/s",
		"MB" => "MB/s",
		"GB" => "GB/s",
		"TB" => "TB/s",
		_ => "B/s",
	};
	(n, unit)
}

/// A speed as text: `1.2 MB/s`.
fn rate(bytes: u64) -> String {
	let (n, unit) = figure(bytes);
	format!("{n} {unit}")
}
