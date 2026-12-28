//! The Clock widget's card: local time to the second, a calendar and
//! copyable timestamps. Only a visible, unpinned clock asks for ticks.

use std::rc::Rc;

use jiff::{Timestamp, ToSpan, Zoned, civil::Date, tz::TimeZone};
use stencil_i18n::tr;
use stencil_time::date;
use stencil_ui::{Document, NodeId, ui};
use tern_icons::Icon;

use super::Card;
use crate::{view::widgets::face::Cx, widgets::Builtin};

/// Keep the calendar the same height when stepping months.
const WEEKS: i64 = 6;
const COPIED_MS: f64 = 1600.0;
/// How far (months) the calendar steps from this month either way.
const MONTHS: i32 = 1200;

#[derive(Default)]
struct Clock {
	now: Option<Timestamp>,
}

/// Interaction state belongs to this opening of the card.
struct Calendar {
	today:  Date,
	months: i32,
	copied: Option<Rc<str>>,
}

#[derive(Clone, Copy)]
enum ClockAction {
	Step(Option<i32>),
	Day(Date),
	Iso,
	Utc,
	Unix,
}

/// The Clock widget's card.
pub fn card() -> Box<dyn Card> {
	Box::new(Clock::default())
}

/// As in the bar, an instant pinned by the harness is shown in UTC.
fn zone() -> TimeZone {
	if stencil_time::clock::pinned().is_some() {
		TimeZone::UTC
	} else {
		TimeZone::system()
	}
}

fn offset(seconds: i32) -> String {
	if seconds == 0 {
		return String::from("UTC");
	}
	let sign = if seconds < 0 { '−' } else { '+' };
	let (h, m) = (seconds.unsigned_abs() / 3600, seconds.unsigned_abs() % 3600 / 60);
	if m == 0 {
		format!("UTC{sign}{h}")
	} else {
		format!("UTC{sign}{h}:{m:02}")
	}
}

fn iso(at: &Zoned) -> String {
	if at.offset().seconds() == 0 {
		at.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()
	} else {
		at.strftime("%Y-%m-%dT%H:%M:%S%:z").to_string()
	}
}

fn utc_time(now: Timestamp, today: Date) -> String {
	let utc = now.to_zoned(TimeZone::UTC);
	let time = utc.strftime("%H:%M:%S").to_string();
	match (utc.date() - today).get_days() {
		0 => time,
		d if d > 0 => tr!(
			"widgets.cards_clock.d_2",
			time = stencil_i18n::Arg::display(&time),
			d = stencil_i18n::Arg::display(&d),
		),
		d => tr!(
			"widgets.cards_clock.d",
			time = stencil_i18n::Arg::display(&time),
			value = stencil_i18n::Arg::display(&(d.unsigned_abs())),
		),
	}
}

impl Card for Clock {
	fn read(&mut self, cx: &Cx<'_>) -> bool {
		if self
			.now
			.is_some_and(|now| now.as_second() == cx.now.as_second())
		{
			return false;
		}
		self.now = Some(cx.now);
		true
	}

	fn paint(&mut self, doc: &mut Document, body: NodeId) {
		let Some(now) = self.now else { return };
		let local = now.to_zoned(zone());
		let today = local.date();
		if let Some(cal) = doc.state_mut::<Calendar>(body) {
			cal.today = today;
		} else {
			doc.set_state(body, Calendar { today, months: 0, copied: None });
			doc.on_action::<ClockAction>(body, move |doc, &action| {
				act(doc, body, action);
				true
			});
		}
		let seconds = local.offset().seconds();
		let abbr = local.strftime("%Z").to_string();
		let off = offset(seconds);
		let name = match local.time_zone().iana_name() {
			Some(name) => std::borrow::Cow::Borrowed(name),
			None => tr!("widgets.cards_clock.local_time"),
		};
		let offset = if abbr.is_empty() || abbr == off || name == "UTC" {
			off
		} else {
			format!("{abbr} · {off}")
		};
		ui!(retain doc, body =>
			<div class="wgc-head" memo={(today, stencil_i18n::revision())}>
				<span class="wgc-ico" aria-hidden="true"><i:{Builtin::Clock.icon()}/></span>
				<span class="wgc-title">{date::weekday_date(today)}</span>
				<span class="wgc-meta">{tr!("widgets.cards_clock.week", value = stencil_i18n::Arg::display(&(today.iso_week_date().week())),)}</span>
			</div>
		);
		ui!(retain doc, body =>
			<div class="wgc-hero wgc-clock-hero">
				<span class="wgc-clock-time">
					<span class="wgc-num" memo={(local.hour(), local.minute())}>{local.strftime("%H:%M").to_string()}</span>
					<span class="wgc-clock-sec">{local.strftime(":%S").to_string()}</span>
				</span>
				<span class="wgc-clock-zone">
					<span class="wgc-clock-off">{offset}</span>
					<span class="wgc-clock-name">{if name == "UTC" { tr!("widgets.cards_clock.coordinated_universal_time") } else { name }}</span>
				</span>
			</div>
		);
		calendar(doc, body);
		ui!(retain doc, body =>
			<div class="wgc-sec wgc-clock-forms">
				<div class="wgc-row wgc-clock-row" role="button" title={tr!("widgets.cards_clock.copy_iso_8601")} on:click={ClockAction::Iso}>
					<span class="wgc-k">{tr!("widgets.cards_clock.iso_8601")}</span>
					<span class="wgc-v">{iso(&local)}</span>
					<span class="wgc-clock-cp" aria-hidden="true"><i:copy/></span>
				</div>
				<div class="wgc-row wgc-clock-row" role="button" hidden={seconds == 0} title={tr!("widgets.cards_clock.copy_utc_as_iso_8601")} on:click={ClockAction::Utc}>
					<span class="wgc-k">{tr!("widgets.cards_clock.utc")}</span>
					<span class="wgc-v">{(seconds != 0).then(|| utc_time(now, today))}</span>
					<span class="wgc-clock-cp" aria-hidden="true"><i:copy/></span>
				</div>
				<div class="wgc-row wgc-clock-row" role="button" title={tr!("widgets.cards_clock.copy_unix_seconds")} on:click={ClockAction::Unix}>
					<span class="wgc-k">{tr!("widgets.cards_clock.unix")}</span>
					<span class="wgc-v">{now.as_second()}</span>
					<span class="wgc-clock-cp" aria-hidden="true"><i:copy/></span>
				</div>
			</div>
		);
		foot(doc, body);
		if stencil_time::clock::pinned().is_none() {
			let into = 1000 - stencil_time::clock::now().subsec_millisecond();
			doc.debounce(body, f64::from(into) + 4.0, |doc| {
				crate::view::defer(doc, |app| {
					if super::shown(app) == Some(Builtin::Clock.id()) {
						crate::view::widgets::sync(app);
					}
				});
			});
		}
	}
}

fn act(doc: &mut Document, body: NodeId, action: ClockAction) {
	let text = match action {
		ClockAction::Step(by) => {
			let Some(cal) = doc.state_mut::<Calendar>(body) else {
				return;
			};
			cal.months = by.map_or(0, |by| (cal.months + by).clamp(-MONTHS, MONTHS));
			calendar(doc, body);
			return;
		},
		ClockAction::Day(date) => date.to_string(),
		ClockAction::Iso => iso(&stencil_time::clock::now().to_zoned(zone())),
		ClockAction::Utc => iso(&stencil_time::clock::now().to_zoned(TimeZone::UTC)),
		ClockAction::Unix => stencil_time::clock::now().as_second().to_string(),
	};
	let Some(cal) = doc.state_mut::<Calendar>(body) else {
		return;
	};
	cal.copied = Some(Rc::from(text.as_str()));
	doc.copy(text);
	crate::view::defer(doc, |app| {
		crate::view::touch::haptic(app, crate::view::touch::Haptic::Selection)
	});
	foot(doc, body);
	doc.debounce(body, COPIED_MS, move |doc| {
		if let Some(cal) = doc.state_mut::<Calendar>(body) {
			cal.copied = None;
			foot(doc, body);
		}
	});
}

fn foot(doc: &mut Document, body: NodeId) {
	let Some(cal) = doc.state::<Calendar>(body) else {
		return;
	};
	let (today, copied) = (cal.today, cal.copied.clone());
	ui!(retain doc, body =>
		<div class="wgc-foot wgc-clock-foot" memo={(today, copied.clone(), stencil_i18n::revision())}>
			<span class="wgc-clock-ok" hidden={copied.is_none()} aria-hidden="true"><i:check/></span>
			<span class="wgc-clock-note" class:copied={copied.is_some()}>{if copied.is_some() {
				tr!("widgets.cards_clock.copied").into_owned()
			} else {
				let day = today.day_of_year();
				let of = today.days_in_year();
				let left = of - day;
				tr!("widgets.cards_clock.day_of_left_plural_one_day_other_days_left_this_year", day = day, of = of, left = left,)
			}}</span>
			<span class="wgc-clock-copied" hidden={copied.is_none()}>{copied.as_deref()}</span>
		</div>
	);
}

fn calendar(doc: &mut Document, body: NodeId) {
	let Some(cal) = doc.state::<Calendar>(body) else {
		return;
	};
	let today = cal.today;
	let this = today.first_of_month();
	let month = this.checked_add(cal.months.months()).unwrap_or(this);
	ui!(retain doc, body =>
		<div class="wgc-sec wgc-clock-cal" memo={(month, today, stencil_i18n::revision())}>
			<div class="wgc-sh">
				<span class="wgc-clock-month">{date::month_year(month)}</span>
				<span class="wgc-tools">
					<button class="wgc-act" title={tr!("widgets.cards_clock.previous_month")} aria-label={tr!("widgets.cards_clock.previous_month")} on:click={ClockAction::Step(Some(-1))}><i:back/></button>
					<button class="wgc-act wgc-clock-here" class:away={month != this} title={tr!("widgets.cards_clock.this_month")} aria-label={tr!("widgets.cards_clock.this_month")} on:click={ClockAction::Step(None)}>
						<span class="wgc-clock-dot"/>
					</button>
					<button class="wgc-act wgc-clock-next" title={tr!("widgets.cards_clock.next_month")} aria-label={tr!("widgets.cards_clock.next_month")} on:click={ClockAction::Step(Some(1))}><i:chev-r/></button>
				</span>
			</div>
			{|doc, parent| grid(doc, parent, month, today)}
		</div>
	);
}

/// A boxless week keeps the number and seven buttons in the same CSS
/// grid. Weeks shared by consecutive months keep their day buttons.
fn grid(doc: &mut Document, parent: NodeId, month: Date, today: Date) -> NodeId {
	let names = [
		tr!("widgets.cards_clock.mo"),
		tr!("widgets.cards_clock.tu"),
		tr!("widgets.cards_clock.we"),
		tr!("widgets.cards_clock.th"),
		tr!("widgets.cards_clock.fr"),
		tr!("widgets.cards_clock.sa"),
		tr!("widgets.cards_clock.su"),
	];
	let back = i64::from(month.weekday().to_monday_zero_offset());
	let first = month.checked_sub(back.days()).unwrap_or(month);
	let weeks = (0..WEEKS).filter_map(|i| first.checked_add((i * 7).days()).ok());
	ui!(retain doc, parent =>
		<div class="wgc-clock-grid" role="grid">
			<span class="wgc-clock-wk wgc-clock-wd" aria-hidden="true"/>
			for (day, name) in names.into_iter().enumerate(), key = day {
				<span class="wgc-clock-wd" role="columnheader">{name}</span>
			}
			for monday in weeks, key = monday {
				<div style="display:contents" role="row">
					<span class="wgc-clock-wk" aria-hidden="true">{monday.iso_week_date().week()}</span>
					for day in (0_i64..7).filter_map(|i| monday.checked_add(i.days()).ok()), key = day {
						<button class="wgc-clock-day" role="gridcell" class:weekend={day.weekday().to_monday_zero_offset() >= 5}
							class:out={day.first_of_month() != month} class:today={day == today}
							aria-label={date::weekday_date_year(day)} aria-current={if day == today { "date" } else { "false" }}
							on:click={ClockAction::Day(day)}>{day.day()}</button>
					}
				</div>
			}
		</div>
	)
}
