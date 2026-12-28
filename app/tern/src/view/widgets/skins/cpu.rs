//! The CPU widget in the bar: how busy the processor is now, and lately.
//!
//! - `bars` (Histogram, the default): the CPU icon, the last [`BARS`] samples
//!   (≈ 24 s) as columns, older ones fainter, a sample past the warn or bad
//!   level tinted so a spike stays visible as it moves left, then the use now.
//!   Columns read at 12 px where a hairline graph blurs, and they move as each
//!   sample lands: the meter Activity Monitor puts in the Dock.
//! - `graph` (Graph): the last [`SPAN`] samples as a sparkline over a soft
//!   area, a dot on the newest, then the use now.
//! - `heat` (Heat): the icon and the use now on a chip whose tint deepens in
//!   five steps as the processor fills (warn and bad past their levels).
//! - `bar`, `ring`, `text`: the generic meter.
//!
//! Every style's tooltip adds the history's peak and average and the load
//! averages. The use is the widget's meter ([`super::generic`]): its value,
//! history, level and text, so every style agrees with the card.
//!
//! Styles: `styles/skins/cpu.css`.

use stencil_i18n::tr;
use stencil_math::{DSize, DVec2};
use stencil_ui::{
	InlineStyle, SvgElement, Tag,
	css::{Length, Property},
};

use super::{
	super::{
		draw::{Glyph, Meter, SPAN, Tree},
		tree::El,
	},
	Cx, Face, StyleDef, reading,
};
use crate::widgets::{Builtin, Style};

/// Its styles, the default first.
pub const STYLES: &[StyleDef] = &[
	StyleDef { word: "bars", label: "widgets.skins_cpu.histogram" },
	Style::Graph.def(),
	StyleDef { word: "heat", label: "widgets.skins_cpu.heat" },
	Style::Bar.def(),
	Style::Ring.def(),
	Style::Text.def(),
];

/// Columns the histogram shows: the newest samples.
const BARS: usize = 12;
/// Seconds between samples (the meters' interval).
const STEP_SECS: usize = 2;
/// The share past which a sample's column warns, and past which it alarms
/// (the meter's levels).
const LEVELS: (f32, f32) = (0.8, 0.95);
/// The sparkline's width and height in user units (its CSS px), not
/// counting [`DOT_ROOM`].
const GRAPH: DSize = DSize::new(40.0, 12.0);
/// Room right of the sparkline for that dot.
const DOT_ROOM: f64 = 2.0;

/// What it shows in style `style` (a word of [`STYLES`]).
pub fn face(cx: &Cx<'_>, style: &str) -> Face {
	let face = super::generic(cx, Builtin::Cpu, style);
	// Nothing sampled yet: the generic blank.
	let Face::Meter(mut meter, generic) = face else {
		return face;
	};
	meter.title = title(cx, &meter);
	let els = match style {
		"bars" => bars(&meter),
		"graph" => graph(&meter),
		"heat" => heat(&meter),
		_ => return Face::Meter(meter, generic),
	};
	Face::Tree(Tree { els, title: meter.title, level: meter.level, tone: None, click: None })
}

/// The tooltip: the meter's (`CPU 36% across 12 cores`), then the
/// history's peak and average and the load averages.
fn title(cx: &Cx<'_>, m: &Meter) -> String {
	let mut title = m.title.clone();
	if let Some((mean, peak)) = stats(&m.series) {
		let secs = m.series.len().min(SPAN) * STEP_SECS;
		let locale = stencil_i18n::active_locale();
		title.push_str(&tr!(
			"widgets.skins_cpu.peak_and_average",
			peak = stencil_i18n::format_percent(&locale, f64::from(peak), Some(0)),
			mean = stencil_i18n::format_percent(&locale, f64::from(mean), Some(0)),
			secs = secs,
		));
	}
	if let Some([one, five, fifteen]) = cx.app.widgets.feeds.latest().and_then(|v| v.load) {
		title.push_str(&tr!(
			"widgets.skins_cpu.load",
			one = format!("{one:.2}"),
			five = format!("{five:.2}"),
			fifteen = format!("{fifteen:.2}")
		));
	}
	title
}

/// The average and peak (0–1) of the last [`SPAN`] samples of `series`;
/// none without samples.
fn stats(series: &[f32]) -> Option<(f32, f32)> {
	let recent = &series[series.len() - series.len().min(SPAN)..];
	if recent.is_empty() {
		return None;
	}
	#[expect(clippy::cast_precision_loss, reason = "at most SPAN samples")]
	let mean = recent.iter().sum::<f32>() / recent.len() as f32;
	let peak = recent.iter().copied().fold(0.0, f32::max);
	Some((mean, peak))
}

/// The widget's icon.
fn icon(m: &Meter) -> El {
	let glyph = m.icon.clone().unwrap_or(Glyph::Icon(Builtin::Cpu.icon()));
	El::icon("wg-ico", glyph)
}

/// The use now, its width steady from `0%` to `100%`.
fn value(m: &Meter) -> El {
	reading("wg-cpu-v", m.text.clone(), "100%")
}

/// The histogram: icon, [`BARS`] columns (always as many, the ones before
/// the first sample empty, so the shape stays and the columns move in
/// place), the use now.
fn bars(m: &Meter) -> Vec<El> {
	let n = m.series.len().min(BARS);
	let recent = &m.series[m.series.len() - n..];
	let columns = (0..BARS).map(|i| {
		let share = i
			.checked_sub(BARS - n)
			.and_then(|j| recent.get(j))
			.map(|v| v.clamp(0.0, 1.0));
		let pct = share.map_or(0.0, |v| (v * 100.0).round_ties_even());
		El::span("wg-cpu-col")
			.class_if("none", share.is_none())
			.class_if("now", i == BARS - 1)
			.class_if("warn", share.is_some_and(|v| v >= LEVELS.0 && v < LEVELS.1))
			.class_if("bad", share.is_some_and(|v| v >= LEVELS.1))
			.kid(
				El::span("wg-cpu-cf")
					.style(InlineStyle::new().with(Property::Height, Length::Percent(pct))),
			)
	});
	vec![
		icon(m),
		El::span("wg-cpu-bars")
			.attr("aria-hidden", "true")
			.kids(columns),
		value(m),
	]
}

/// The sparkline: icon, line over its area with a dot on the newest
/// sample, the use now.
fn graph(m: &Meter) -> Vec<El> {
	let DSize { w, h } = GRAPH;
	let n = m.series.len().min(SPAN);
	let recent = &m.series[m.series.len() - n..];
	// 2 units of room above and below, for the dot.
	let y = |share: f32| (2.0 + f64::from(share.clamp(0.0, 1.0)) * (h - 4.0)) / h;
	let points: Vec<_> = recent
		.iter()
		.enumerate()
		.map(|(i, &share)| Some(DVec2::new(stencil_kit::meter::at(SPAN - n + i, SPAN), y(share))))
		.collect();
	let (line, area) = stencil_kit::meter::paths(&points, w, h, h);
	let dot_y = recent.last().map_or(h - 2.0, |&v| (1.0 - y(v)) * h);
	let spark = El::svg("wg-cpu-spark", w + DOT_ROOM, h)
		.kid(
			El::new(Tag::SvgElement(SvgElement::Path), "wg-cpu-area")
				.attr("d", area)
				.attr("fill", "currentColor")
				.attr("fill-opacity", "0.16")
				.attr("stroke", "none"),
		)
		.kid(
			El::new(Tag::SvgElement(SvgElement::Path), "wg-cpu-line")
				.attr("d", line)
				.attr("fill", "none")
				.attr("stroke", "currentColor")
				.attr("stroke-width", "1.2")
				.attr("stroke-linecap", "round")
				.attr("stroke-linejoin", "round"),
		)
		.kid(
			El::new(Tag::SvgElement(SvgElement::Circle), "wg-cpu-dot")
				.attr("cx", format!("{w:.1}"))
				.attr("cy", format!("{dot_y:.1}"))
				.attr("r", "1.6")
				.attr("fill", "currentColor"),
		);
	vec![icon(m), spark, value(m)]
}

/// The heat chip: icon and the use now on a tint of five steps
/// (`data-heat` 0–4).
fn heat(m: &Meter) -> Vec<El> {
	let share = m.value.unwrap_or(0.0).clamp(0.0, 1.0);
	#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "0–4")]
	let step = ((share * 5.0).floor() as u8).min(4);
	vec![
		El::span("wg-cpu-heat")
			.attr("data-heat", step.to_string())
			.kid(icon(m))
			.kid(value(m)),
	]
}

#[cfg(test)]
mod tests {
	use super::{BARS, Meter, bars, stats};

	#[test]
	fn the_histogram_keeps_its_columns_before_the_history_fills() {
		let few = Meter { series: vec![0.1, 0.9], text: String::from("90%"), ..Meter::default() };
		let full = Meter { series: vec![0.5; 40], text: String::from("50%"), ..Meter::default() };
		// Icon, columns, value: one shape however many samples there are.
		assert_eq!(bars(&few).len(), 3);
		assert_eq!(format!("{:?}", bars(&few)[1]).matches("wg-cpu-col").count(), BARS);
		assert_eq!(
			format!("{:?}", bars(&full)[1])
				.matches("wg-cpu-col")
				.count(),
			BARS
		);
		assert!(format!("{:?}", bars(&few)[1]).contains("wg-cpu-col now warn"));
	}

	#[test]
	fn stats_take_the_mean_and_peak() {
		assert_eq!(stats(&[]), None);
		assert_eq!(stats(&[0.25, 0.75]), Some((0.5, 0.75)));
	}
}
