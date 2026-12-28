//! The Clock widget in the bar: the time, turning at each minute (the
//! feeds' timer), in the system's zone — or UTC in a headless run, whose
//! clock the harness pinned, so its shots match everywhere.
//!
//! - **Date** (the default): the weekday and day before the time (`Sun 27
//!   12:00`), as a Mac's menu bar tells it: the bar says nowhere else what day
//!   it is, for seven more characters.
//! - **Time**: the time alone (`12:00`), its colon a step dimmer.
//! - **12-hour**: `12:00 PM`, the meridiem small in sans.
//! - **Analog**: a 14px dial, its hands at the minute and the hour, its face
//!   shaded at night (20:00–6:00).
//! - **Day progress**: the time over a hairline track filled as far as the day
//!   has gone.
//!
//! The tooltip tells the time, the full date and, for the track, the share
//! of the day; the card (`cards::clock`) tells the rest. Every style keeps
//! one shape, so a minute's turn updates the text and hands in place.

use jiff::tz::TimeZone;
use stencil_i18n::tr;
use stencil_time::date;
use stencil_ui::{InlineStyle, SvgElement, Tag};

use super::{Cx, Face, StyleDef, reading};
use crate::view::widgets::{draw::Tree, tree::El};

/// Its styles, the default first.
pub const STYLES: &[StyleDef] = &[
	StyleDef { word: "date", label: "widgets.skins_clock.date" },
	StyleDef { word: "text", label: "widgets.skins_clock.time" },
	StyleDef { word: "twelve", label: "widgets.skins_clock.label_12_hour" },
	StyleDef { word: "analog", label: "widgets.skins_clock.analog" },
	StyleDef { word: "day", label: "widgets.skins_clock.day_progress" },
];

/// What it shows in style `style` (a word of [`STYLES`]).
pub fn face(cx: &Cx<'_>, style: &str) -> Face {
	let at = cx.now.to_zoned(zone());
	let (h, m) = (at.hour(), at.minute());
	let date = date::weekday_date_year(at.date());
	let time = format!("{h:02}:{m:02}");
	let (els, title) = match style {
		"text" => (vec![clock(&format!("{h:02}"), m, None)], format!("{time} · {date}")),
		"twelve" => {
			let (h12, meridiem) = twelve(h);
			let els = vec![clock(&h12.to_string(), m, Some(meridiem.as_ref()))];
			(els, format!("{h12}:{m:02} {meridiem} · {date}"))
		},
		"analog" => (vec![dial(h, m)], format!("{time} · {date}")),
		"day" => {
			let share = (f64::from(h) * 60.0 + f64::from(m)) / 1440.0;
			let el = El::span("wg-clock-day").kids([
				clock(&format!("{h:02}"), m, None),
				El::span("wg-clock-track").kid(
					El::span("wg-clock-gone")
						.style(InlineStyle::new().with_var("--v", super::quantize(share, 10_000.0))),
				),
			]);
			let title = tr!(
				"widgets.skins_clock.of_the_day_gone",
				time = stencil_i18n::Arg::display(&time),
				date = stencil_i18n::Arg::display(&date),
				value = format!("{:.0}", share * 100.0),
			);
			(vec![el], title)
		},
		_ => {
			let day = El::span("wg-clock-date").text(date::weekday_day(at.date()));
			(vec![day, clock(&format!("{h:02}"), m, None)], format!("{time} · {date}"))
		},
	};
	Face::Tree(Tree { els, title, level: None, tone: None, click: None })
}

/// The zone the clock tells: UTC in a headless run (its clock pinned), else
/// the system's.
fn zone() -> TimeZone {
	if stencil_time::clock::pinned().is_some() {
		TimeZone::UTC
	} else {
		TimeZone::system()
	}
}

/// Hour `h` (0–23) on a 12-hour clock, and its meridiem: 0 is `12 AM`, 12
/// is `12 PM`.
fn twelve(h: i8) -> (i8, std::borrow::Cow<'static, str>) {
	let h12 = if h % 12 == 0 { 12 } else { h % 12 };
	(
		h12,
		if h < 12 {
			tr!("widgets.skins_clock.am")
		} else {
			tr!("widgets.skins_clock.pm")
		},
	)
}

/// The time as hours `hours` (in the room of two digits: `9:05` lines up
/// with `12:05`), a dimmer colon and minute `m`, then `meridiem` small when
/// the clock tells twelve hours.
fn clock(hours: &str, m: i8, meridiem: Option<&str>) -> El {
	let digits = [
		reading("wg-clock-h", hours, "00"),
		El::span("wg-clock-c").text(":"),
		El::span("wg-clock-m").text(format!("{m:02}")),
	];
	let el = El::span("wg-clock-t").kids(digits);
	match meridiem {
		Some(meridiem) => el.kid(El::span("wg-clock-ap").text(meridiem)),
		None => el,
	}
}

/// The dial at `h`:`m`: its rim (shaded at night), the quarter ticks, the
/// hour and minute hands and the pin they turn on, in 16 units square.
fn dial(h: i8, m: i8) -> El {
	let minutes = f64::from(m);
	let night = !(6..20).contains(&h);
	let ticks = [0.0, 90.0, 180.0, 270.0].map(|deg| {
		let (x1, y1) = point(deg, 5.0);
		let (x2, y2) = point(deg, 5.9);
		El::new(Tag::SvgElement(SvgElement::Line), "wg-clock-tick")
			.attr("x1", x1)
			.attr("y1", y1)
			.attr("x2", x2)
			.attr("y2", y2)
	});
	El::svg("wg-clock-dial", 16.0, 16.0)
		.class_if("night", night)
		.kid(
			El::new(Tag::SvgElement(SvgElement::Circle), "wg-clock-rim")
				.attr("cx", "8")
				.attr("cy", "8")
				.attr("r", "7.1"),
		)
		.kids(ticks)
		.kid(hand("wg-clock-hh", f64::from(h % 12) * 30.0 + minutes * 0.5, 3.7))
		.kid(hand("wg-clock-mh", minutes * 6.0, 5.4))
		.kid(
			El::new(Tag::SvgElement(SvgElement::Circle), "wg-clock-pin")
				.attr("cx", "8")
				.attr("cy", "8")
				.attr("r", "1.1"),
		)
}

/// A hand of class `class` from the dial's center, `len` units long,
/// turned `deg` degrees clockwise from twelve.
fn hand(class: &str, deg: f64, len: f64) -> El {
	let (x, y) = point(deg, len);
	El::new(Tag::SvgElement(SvgElement::Line), class)
		.attr("x1", "8")
		.attr("y1", "8")
		.attr("x2", x)
		.attr("y2", y)
}

/// The point `r` units from the dial's center, `deg` degrees clockwise
/// from twelve, as attribute values.
fn point(deg: f64, r: f64) -> (String, String) {
	let (sin, cos) = deg.to_radians().sin_cos();
	(format!("{:.2}", 8.0 + r * sin), format!("{:.2}", 8.0 - r * cos))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn twelve_hours() {
		let (hour, period) = twelve(0);
		assert_eq!((hour, period.as_ref()), (12, "AM"));
		let (hour, period) = twelve(9);
		assert_eq!((hour, period.as_ref()), (9, "AM"));
		let (hour, period) = twelve(12);
		assert_eq!((hour, period.as_ref()), (12, "PM"));
		let (hour, period) = twelve(23);
		assert_eq!((hour, period.as_ref()), (11, "PM"));
	}
}
