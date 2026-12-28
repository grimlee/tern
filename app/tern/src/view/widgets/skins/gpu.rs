//! The GPU widget in the bar: how busy the graphics processor is, from the
//! meters' samples (`feeds.vitals`), in five styles.
//!
//! - `memory` (the default): the percent and the memory the GPU has in use,
//!   telling it apart from the CPU's columns beside it.
//! - `history`: the last [`BARS`] samples as a tiny histogram, older bars
//!   fading, each tinted by its own level, then the percent: the trend and the
//!   figure at a glance, the GPU's bursty load being what a single number
//!   hides.
//! - `chip`: a GPU die whose core fills from the bottom as it gets busy, pins
//!   around it, then the percent.
//! - `graph` and `text`: the generic meter's line graph, and its figure.
//!
//! Without a reading (no sample yet, a system without GPU figures) every
//! style is the generic blank, which the bar hides.

use stencil_i18n::tr;
use stencil_ui::{
	InlineStyle, SvgElement, Tag,
	css::{Length, Property},
};

use super::{BYTES_MAX, Cx, Face, StyleDef, reading};
use crate::{
	view::{
		procs::units,
		widgets::{
			draw::{Glyph, Meter, Tree},
			tree::El,
		},
	},
	widgets::{Builtin, Style},
};

/// Its styles, the default first.
pub const STYLES: &[StyleDef] = &[
	StyleDef { word: "memory", label: "widgets.skins_gpu.with_memory" },
	StyleDef { word: "history", label: "widgets.skins_gpu.history" },
	StyleDef { word: "chip", label: "widgets.skins_gpu.chip" },
	Style::Graph.def(),
	Style::Text.def(),
];

/// The samples the history draws (every 2 s: the last 24 s).
const BARS: usize = 12;
/// The share past which a sample warns, and past which it alarms (the
/// meter's own levels for the GPU).
const LEVELS: (f32, f32) = (0.8, 0.95);
/// The chip's box, its die's inner core square (offset, side).
const CHIP: (f64, f64, f64) = (14.0, 4.5, 5.0);

/// What it shows in style `style` (a word of [`STYLES`]).
pub fn face(cx: &Cx<'_>, style: &str) -> Face {
	let generic = super::generic(cx, Builtin::Gpu, style);
	if matches!(style, "graph" | "text") {
		return generic;
	}
	let m = match generic {
		Face::Meter(m, _) => m,
		other => return other,
	};
	let memory = cx.app.widgets.feeds.latest().and_then(|v| v.gpu_memory);
	let mut title = tr!("widgets.skins_gpu.gpu_busy", value = stencil_i18n::Arg::display(&m.text));
	if let Some(memory) = memory {
		title.push_str(&tr!("widgets.skins_gpu.memory_in_use", size = units::size(memory)));
	}
	let els = match style {
		"chip" => vec![chip(m.value.unwrap_or(0.0)), value(&m.text)],
		"memory" => {
			let mut els = vec![icon(&m), value(&m.text)];
			if let Some(memory) = memory {
				let (n, unit) = super::bytes(memory);
				els.push(
					El::span("wg-gpu-mem")
						.kid(reading("wg-gpu-mem-n", n, BYTES_MAX))
						.kid(reading("wg-gpu-mem-u", unit, "MB")),
				);
			}
			els
		},
		_ => vec![icon(&m), history(&m.series), value(&m.text)],
	};
	Face::Tree(Tree { els, title, level: m.level, tone: None, click: None })
}

/// The meter's icon (the monitor).
fn icon(m: &Meter) -> El {
	El::icon(
		"wg-ico",
		m.icon
			.clone()
			.unwrap_or_else(|| Glyph::Icon(Builtin::Gpu.icon())),
	)
}

/// The percent, in the room of `100%`.
fn value(text: &str) -> El {
	reading("wg-gpu-v", text, "100%")
}

/// Whether sample `share` is past the warning (and not the alarm), and
/// whether it is past the alarm: its bar's `hot` and `max` classes.
fn level(share: f32) -> (bool, bool) {
	(share >= LEVELS.0 && share < LEVELS.1, share >= LEVELS.1)
}

/// The last [`BARS`] samples of `series` (0–1, oldest first) as bars, the
/// newest at the right; missing ones as dim stubs, so the shape never
/// changes.
fn history(series: &[f32]) -> El {
	let n = series.len().min(BARS);
	let recent = &series[series.len() - n..];
	El::span("wg-gpu-hist")
		.attr("aria-hidden", "true")
		.kids((0..BARS).map(|i| {
			let Some(&share) = (i + n).checked_sub(BARS).and_then(|k| recent.get(k)) else {
				return El::span("wg-gpu-b nil");
			};
			let share = share.clamp(0.0, 1.0);
			let (hot, max) = level(share);
			// Older samples fade: the newest whole, the oldest at 35%.
			#[expect(clippy::cast_precision_loss, reason = "a dozen bars")]
			let age = (BARS - 1 - i) as f32 / (BARS - 1) as f32;
			El::span("wg-gpu-b")
				.class_if("hot", hot)
				.class_if("max", max)
				.style(
					InlineStyle::new()
						.with(Property::Height, Length::Percent((share * 100.0).round_ties_even()))
						.with(Property::Opacity, super::quantize(1.0 - 0.65 * age, 100.0)),
				)
		}))
}

/// The die: a rounded square with two pins a side, its core (a faint well)
/// filling from the bottom by `share`.
fn chip(share: f32) -> El {
	let (side, at, core) = CHIP;
	let filled = f64::from(share.clamp(0.0, 1.0)) * core;
	let n = |v: f64| format!("{v:.2}");
	let pins = [5.5, 8.5].into_iter().flat_map(|p| {
		[
			(p, 0.5, p, 2.5),
			(p, side - 2.5, p, side - 0.5),
			(0.5, p, 2.5, p),
			(side - 2.5, p, side - 0.5, p),
		]
	});
	El::svg("wg-gpu-chip", side, side)
		.kid(El::new(Tag::SvgElement(SvgElement::G), "wg-gpu-pins").kids(pins.map(
			|(x1, y1, x2, y2)| {
				El::new(Tag::SvgElement(SvgElement::Line), "")
					.attr("x1", n(x1))
					.attr("y1", n(y1))
					.attr("x2", n(x2))
					.attr("y2", n(y2))
			},
		)))
		.kid(
			El::new(Tag::SvgElement(SvgElement::Rect), "wg-gpu-die")
				.attr("x", "2.5")
				.attr("y", "2.5")
				.attr("width", n(side - 5.0))
				.attr("height", n(side - 5.0))
				.attr("rx", "2"),
		)
		.kid(
			El::new(Tag::SvgElement(SvgElement::Rect), "wg-gpu-well")
				.attr("x", n(at))
				.attr("y", n(at))
				.attr("width", n(core))
				.attr("height", n(core))
				.attr("rx", "0.8"),
		)
		.kid(
			El::new(Tag::SvgElement(SvgElement::Rect), "wg-gpu-core")
				.attr("x", n(at))
				.attr("y", n(at + core - filled))
				.attr("width", n(core))
				.attr("height", n(filled))
				.attr("rx", "0.8"),
		)
}
