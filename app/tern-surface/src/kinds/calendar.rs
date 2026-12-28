//! Calendars (`docs/src/elements/input.md`): `calendar` and `date`.
//!
//! `calendar` is a month grid
//! (`variant: "month"`) or a presets column beside a week strip
//! (`variant: "week"`); `date` is a field that opens a month calendar in
//! a popover under it.
//!
//! DOM, month: `div.sf.sf-calendar[data-variant=month] > div.sf-cal-month >
//! [div.sf-cal-head > (span.sf-cal-title, span.sf-cal-nav >
//! button.sf-cal-step[data-nav=-1|1]×2), div.sf-cal-wds > span.sf-cal-wd×7,
//! div.sf-cal-days(role=grid) > (span.sf-cal-pad…, span.sf-cal-day×N),
//! div.sf-cal-note]`. Week: `div.sf.sf-calendar[data-variant=week] >
//! [div.sf-cal-presets(role=listbox) > button.sf-cal-preset(role=option)…,
//! div.sf-cal-week > (div.sf-cal-title, div.sf-cal-wds, div.sf-cal-days,
//! div.sf-cal-note)]`. Date: `div.sf.sf-date[.open] > [button.sf-date-box >
//! (span.sf-date-val[.ph], svg.sf-date-ic), div.sf-date-pop(role=dialog) >
//! div.sf-cal-month]`. A day is `span.sf-cal-day[data-day=YYYY-MM-DD]
//! (role=gridcell) > [span.n, i.dot]` with `.l`/`.r` at a row's ends,
//! `.today`, `.wkend`, `.off` (outside `min`/`max`), `.cur` (the program's
//! keyboard cursor) and the selection's `.sel` (one day), `.from`, `.to`,
//! `.in`, `.pre` (the hovered end of a range being picked; the days carry
//! `.previewing` then).
//!
//! Pointer acts locally (`el` controls' model): a pick, a preset, a month
//! step and the popover's opening show at once and stay until the program
//! changes the matching prop (`value`, `preset`, `month`, `open`) from what
//! was last drawn. A range takes two picks in either order; the first only
//! shows (and previews the band under the pointer), the second sends
//! `change` with `[from, to]` in order. Days outside `min`/`max` refuse
//! picks. A surface that does not listen still steps months (a view, like
//! scrolling) but picks nothing and opens nothing.

use jiff::{
	ToSpan,
	civil::{Date, Weekday},
};
use serde_json::{Value, json};
use stencil_i18n::tr;
use stencil_term::{Kind, Node};
use stencil_time::date;
use stencil_ui::{
	Document, Event, EventKind, NodeId, PointerButton, Tag,
	top_layer::{InputTrap, LayerTier},
};
use tern_icons::Icon;

use crate::{
	kinds::chips,
	props::Props,
	view::{self, Cx, Mounted, Pass, State},
};

fn weekday_letter(day: Weekday) -> std::borrow::Cow<'static, str> {
	match day {
		Weekday::Monday => tr!("calendar.weekday_letter_monday"),
		Weekday::Tuesday => tr!("calendar.weekday_letter_tuesday"),
		Weekday::Wednesday => tr!("calendar.weekday_letter_wednesday"),
		Weekday::Thursday => tr!("calendar.weekday_letter_thursday"),
		Weekday::Friday => tr!("calendar.weekday_letter_friday"),
		Weekday::Saturday => tr!("calendar.weekday_letter_saturday"),
		Weekday::Sunday => tr!("calendar.weekday_letter_sunday"),
	}
}

/// A selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sel {
	/// One day.
	Day(Date),
	/// A range, in order (`from == to` for one day).
	Span(Date, Date),
	/// A range waiting for its second end.
	From(Date),
}

/// The props the drawing and the handlers read.
#[derive(Clone, Default)]
struct Cfg {
	/// A `date` field.
	field:       bool,
	/// `variant: "week"` (a calendar).
	week:        bool,
	/// `range`.
	range:       bool,
	/// `today`, else the system date.
	today:       Date,
	/// `min`.
	min:         Option<Date>,
	/// `max`.
	max:         Option<Date>,
	/// `weekStart: "sun"`.
	sunday:      bool,
	/// `marks`: days with a dot, and its tone.
	marks:       Vec<(Date, Option<String>)>,
	/// `cursor`: the program's keyboard day.
	cursor:      Option<Date>,
	/// `presets`: ids and labels.
	presets:     Vec<(String, String)>,
	/// `note`.
	note:        Option<String>,
	/// `placeholder`.
	placeholder: String,
}

impl Cfg {
	/// Reads `node`'s props.
	fn read(node: &Node) -> Self {
		let p = Props(node.props());
		let field = node.kind() == Kind::Date;
		let range = p.flag("range");
		Self {
			field,
			week: !field && p.str("variant") == Some("week"),
			range,
			today: day(p.get("today")).unwrap_or_else(|| jiff::Zoned::now().date()),
			min: day(p.get("min")),
			max: day(p.get("max")),
			sunday: p.str("weekStart") == Some("sun"),
			marks: p
				.arr("marks")
				.iter()
				.filter_map(|v| match v {
					Value::String(s) => Some((s.parse().ok()?, None)),
					Value::Object(o) => Some((
						day(o.get("date"))?,
						o.get("tone").and_then(Value::as_str).map(str::to_owned),
					)),
					_ => None,
				})
				.collect(),
			cursor: day(p.get("cursor")),
			presets: p
				.arr("presets")
				.iter()
				.filter_map(|v| {
					let id = v.get("id")?.as_str()?;
					let label = v.get("label").and_then(Value::as_str).unwrap_or(id);
					Some((id.to_owned(), label.to_owned()))
				})
				.collect(),
			note: p.str("note").filter(|s| !s.is_empty()).map(str::to_owned),
			placeholder: p.str("placeholder").map_or_else(
				|| {
					if range {
						tr!("calendar.pick_dates")
					} else {
						tr!("calendar.pick_a_date")
					}
					.into_owned()
				},
				str::to_owned,
			),
		}
	}

	/// Whether day `d` is outside `min`/`max`.
	fn off(&self, d: Date) -> bool {
		self.min.is_some_and(|m| d < m) || self.max.is_some_and(|m| d > m)
	}
}

/// The elements a calendar keeps.
#[derive(Clone, Copy)]
struct Parts {
	/// The node's element.
	root:    NodeId,
	/// The month title, or the week's range.
	title:   NodeId,
	/// The previous and next month buttons (month grids).
	nav:     Option<(NodeId, NodeId)>,
	/// The weekday letters.
	wds:     NodeId,
	/// The day cells.
	days:    NodeId,
	/// The note under the days.
	note:    NodeId,
	/// The presets column (week).
	presets: Option<NodeId>,
	/// A date field's box, value and popover.
	field:   Option<(NodeId, NodeId, NodeId)>,
}

/// A calendar's state: the program's props as last drawn and the user's
/// local choices over them.
#[derive(Default)]
struct Cal {
	/// What is built, and as a week strip or not.
	parts:     Option<(Parts, bool)>,
	/// The props.
	cfg:       Cfg,
	/// The `value` prop as last drawn.
	value:     Value,
	/// The `month` prop as last drawn.
	month:     Option<String>,
	/// The `preset` prop as last drawn.
	preset:    Option<String>,
	/// The `open` prop as last drawn.
	open:      bool,
	/// The program's selection.
	sel:       Option<Sel>,
	/// The user's pick, until the program changes `value`.
	local:     Option<Sel>,
	/// The month the user stepped to (its first day), until the program
	/// changes `month` or `value`.
	nav:       Option<Date>,
	/// The preset the user chose (`""`: none), until the program changes
	/// `preset`.
	chosen:    Option<String>,
	/// The user's open or close, until the program changes `open`.
	opened:    Option<bool>,
	/// The day under the pointer while a range waits for its end.
	hover:     Option<Date>,
	/// The drawn day cells.
	cells:     Vec<(NodeId, Date)>,
	/// Generation counter for `build`.
	build_seq: u64,
	/// Date field popover with a `Dismiss` listener installed.
	pop_bound: Option<NodeId>,
}

impl Cal {
	/// The selection shown: the user's, else the program's.
	fn shown(&self) -> Option<Sel> {
		self.local.or(self.sel)
	}

	/// Whether a date field's popover shows.
	fn is_open(&self) -> bool {
		self.opened.unwrap_or(self.open)
	}

	/// The program's anchor day: the start of its selection, else today.
	const fn anchor(&self, end: bool) -> Date {
		match self.sel {
			Some(Sel::Day(d) | Sel::From(d)) => d,
			Some(Sel::Span(a, b)) => {
				if end {
					b
				} else {
					a
				}
			},
			None => self.cfg.today,
		}
	}

	/// The first day of the month a month grid shows.
	fn first(&self) -> Date {
		self
			.nav
			.or_else(|| self.month.as_deref().and_then(month))
			.unwrap_or_else(|| self.anchor(false))
			.first_of_month()
	}

	/// The active preset id.
	fn active(&self) -> Option<&str> {
		self.chosen.as_deref().or(self.preset.as_deref())
	}

	/// Picks day `d` as a click does; returns the `change` value when the
	/// pick completes a selection.
	fn pick(&mut self, d: Date) -> Option<Value> {
		self.hover = None;
		if !self.cfg.range {
			self.local = Some(Sel::Day(d));
			return Some(json!(d.to_string()));
		}
		if let Some(Sel::From(p)) = self.shown() {
			let (a, b) = (p.min(d), p.max(d));
			self.local = Some(Sel::Span(a, b));
			return Some(json!([a.to_string(), b.to_string()]));
		}
		self.local = Some(Sel::From(d));
		None
	}
}

/// A `"YYYY-MM-DD"` prop.
fn day(v: Option<&Value>) -> Option<Date> {
	v?.as_str()?.parse().ok()
}

/// The first day of month `"YYYY-MM"`.
fn month(s: &str) -> Option<Date> {
	format!("{s}-01").parse().ok()
}

/// The `value` prop as a selection.
fn selection(v: &Value, range: bool) -> Option<Sel> {
	let (a, b) = match v {
		Value::String(s) => {
			let d = s.parse().ok()?;
			(d, Some(d))
		},
		Value::Array(a) => (day(a.first())?, day(a.get(1))),
		_ => return None,
	};
	Some(match (range, b) {
		(false, _) => Sel::Day(a),
		(true, Some(b)) => Sel::Span(a.min(b), a.max(b)),
		(true, None) => Sel::From(a),
	})
}

/// `"Oct 30"`.
fn short(d: Date) -> String {
	tr!("calendar.short_date", month = date::month_short(d), day = d.day())
}

/// `"Oct 30, 2026"`.
fn long(d: Date) -> String {
	tr!(
		"calendar.long_date",
		month = date::month_short(d),
		day = d.day(),
		year = d.strftime("%Y").to_string()
	)
}

/// Range `a`–`b` in words: `"Oct 24 – 30"`, `"Sep 28 – Oct 4"`, the year
/// after it when `year`, both years when they differ.
fn span_text(a: Date, b: Date, year: bool) -> String {
	if a == b {
		return if year { long(a) } else { short(a) };
	}
	if a.year() != b.year() {
		return tr!("calendar.between_dates", start = long(a), end = long(b));
	}
	let end = if a.month() == b.month() {
		b.day().to_string()
	} else {
		short(b)
	};
	let tail = if year {
		tr!("calendar.year_suffix", year = b.year())
	} else {
		String::new()
	};
	tr!("calendar.date_span", start = short(a), end = end, year = tail)
}

/// Weekday `w`'s index in a Monday-first week.
fn wd_index(w: Weekday) -> usize {
	usize::try_from(w.to_monday_zero_offset()).unwrap_or(0)
}

/// Builds or patches a `calendar` or `date` node (see the module docs).
pub fn render(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, pass: Pass) {
	let el = m.el;
	if pass.first {
		// Pointer-only: a press leaves focus (and the keys) with the program.
		cx.on(el, EventKind::PointerDown, |_: &mut State, _ui, ev| {
			if ev.button == PointerButton::Primary {
				ev.keep_focus();
			}
		});
		let id = node.id().to_owned();
		cx.on(el, EventKind::Click, move |st: &mut State, ui, ev| click(st, ui, ev, &id, el));
		let id = node.id().to_owned();
		cx.on(el, EventKind::PointerMove, move |st: &mut State, ui, ev| {
			hover(st, ui, &id, el, Some(ev.target));
		});
		let id = node.id().to_owned();
		cx.on(el, EventKind::PointerLeave, move |st: &mut State, ui, _ev| {
			hover(st, ui, &id, el, None);
		});
	}
	let p = Props(node.props());
	let cfg = Cfg::read(node);
	let value = p.get("value").cloned().unwrap_or(Value::Null);
	let month = p.str("month").map(str::to_owned);
	let preset = p.str("preset").map(str::to_owned);
	let open = p.flag("open");
	let cal = m.state::<Cal>();
	// A prop the program changed wins over the user's local choice.
	if value != cal.value {
		cal.local = None;
		cal.nav = None;
		cal.hover = None;
	}
	if month != cal.month {
		cal.nav = None;
	}
	if preset != cal.preset {
		cal.chosen = None;
	}
	if open != cal.open {
		cal.opened = None;
	}
	cal.sel = selection(&value, cfg.range);
	cal.value = value;
	cal.month = month;
	cal.preset = preset;
	cal.open = open;
	cal.cfg = cfg;
	build(cx.ui, el, cal);
	draw(cx.ui, cal);
	let pop_open = cal.cfg.field && cal.is_open() && cx.st.host.listens;
	let field = cal.parts.and_then(|(parts, _)| parts.field);
	if let Some((bx, _, pop)) = field {
		if cal.pop_bound != Some(pop) {
			cal.pop_bound = Some(pop);
			let id = node.id().to_owned();
			cx.on(pop, EventKind::Dismiss, move |st: &mut State, ui, ev| {
				if ev.target != pop {
					return;
				}
				ev.prevent();
				ui.hide_top_layer(pop);
				let Some(cal) = st.nodes.get_mut(&id).map(|m| m.state::<Cal>()) else {
					return;
				};
				if !cal.is_open() {
					return;
				}
				cal.opened = Some(false);
				mark(ui, cal);
				st.event(json!({ "ev": "toggle", "id": id, "collapsed": true }));
			});
		}
		if pop_open {
			present_pop(cx.ui, pop, bx);
		} else {
			cx.ui.hide_top_layer(pop);
		}
	}
}

/// (Re)builds the frame for the calendar's variant when it is not built.
fn build(ui: &mut Document, root: NodeId, cal: &mut Cal) {
	let week = cal.cfg.week;
	if cal.parts.is_some_and(|(_, w)| w == week) {
		return;
	}
	cal.build_seq = cal.build_seq.wrapping_add(1);
	let seq = cal.build_seq;
	cal.cells.clear();
	let field = cal.cfg.field;
	ui.set_attr(root, "data-variant", if week { "week" } else { "month" });
	let mut box_val = None;
	let mut presets = None;
	let mut children = Vec::with_capacity(2);
	let host = if field {
		let bx = ui.create(Tag::Button);
		ui.add_class(bx, "sf-date-box");
		ui.set_attr(bx, "data-box", "1");
		ui.set_attr(bx, "aria-haspopup", "dialog");
		let val = el(ui, bx, Tag::Span, "sf-date-val");
		icon(ui, bx);
		let pop = ui.create(Tag::Div);
		ui.add_class(pop, "sf-date-pop");
		ui.set_attr(pop, "role", "dialog");
		ui.set_attr(pop, "aria-label", tr!("calendar.choose_a_date"));
		box_val = Some((bx, val, pop));
		children.extend([bx, pop]);
		el(ui, pop, Tag::Div, "sf-cal-month")
	} else if week {
		let list = ui.create(Tag::Div);
		ui.add_class(list, "sf-cal-presets");
		ui.set_attr(list, "role", "listbox");
		ui.set_attr(list, "aria-label", tr!("calendar.ranges"));
		presets = Some(list);
		let week_el = ui.create(Tag::Div);
		ui.add_class(week_el, "sf-cal-week");
		children.extend([list, week_el]);
		week_el
	} else {
		let month_el = ui.create(Tag::Div);
		ui.add_class(month_el, "sf-cal-month");
		children.push(month_el);
		month_el
	};
	let (title, nav) = if week {
		(el(ui, host, Tag::Div, "sf-cal-title"), None)
	} else {
		let head = el(ui, host, Tag::Div, "sf-cal-head");
		let title = el(ui, head, Tag::Span, "sf-cal-title");
		let steps = el(ui, head, Tag::Span, "sf-cal-nav");
		let step = |ui: &mut Document, dir: &str, label: &str| {
			let b = el(ui, steps, Tag::Button, "sf-cal-step");
			ui.set_attr(b, "data-nav", dir.to_owned());
			ui.set_attr(b, "aria-label", label.to_owned());
			ui.set_attr(b, "title", label.to_owned());
			chips::append_icon(ui, b, Icon::ChevR);
			b
		};
		let prev = step(ui, "-1", &tr!("calendar.previous_month"));
		let next = step(ui, "1", &tr!("calendar.next_month"));
		(title, Some((prev, next)))
	};
	let wds = el(ui, host, Tag::Div, "sf-cal-wds");
	ui.set_attr(wds, "aria-hidden", "true");
	let days = el(ui, host, Tag::Div, "sf-cal-days");
	ui.set_attr(days, "role", "grid");
	let note = el(ui, host, Tag::Div, "sf-cal-note");
	#[derive(Clone, Copy, PartialEq, Eq, Hash)]
	struct CalChild(u64, usize);
	ui.reconcile_children(
		root,
		children
			.into_iter()
			.enumerate()
			.map(|(i, c)| (root, CalChild(seq, i), c)),
		|doc, parent, _, &child| {
			doc.append(parent, child);
			child
		},
		|_, _, _, _| {},
	);
	cal.parts = Some((Parts { root, title, nav, wds, days, note, presets, field: box_val }, week));
}

/// Draws the days the calendar shows, then its selection ([`mark`]).
fn draw(ui: &mut Document, cal: &mut Cal) {
	let Some((parts, _)) = cal.parts else {
		return;
	};
	let cfg = cal.cfg.clone();
	let mut lead = 0;
	let days: Vec<Date> = if cfg.week {
		// The seven days ending on the program's range end (or day, or today).
		let end = cal.anchor(true);
		(0..7_i64)
			.map(|i| end.saturating_add((i - 6).days()))
			.collect()
	} else {
		let first = cal.first();
		lead = if cfg.sunday {
			usize::try_from(first.weekday().to_sunday_zero_offset()).unwrap_or(0)
		} else {
			wd_index(first.weekday())
		};
		let title = date::month_year(first);
		ui.set_text(parts.title, &title);
		ui.set_attr(parts.days, "aria-label", title);
		if let Some((prev, next)) = parts.nav {
			let before = cfg.min.is_some_and(|m| m >= first);
			let after = cfg.max.is_some_and(|m| m <= first.last_of_month());
			for (b, off) in [(prev, before), (next, after)] {
				ui.toggle_class(b, "off", off);
				ui.set_attr(b, "aria-disabled", if off { "true" } else { "false" });
			}
		}
		(0..i64::from(first.days_in_month()))
			.map(|i| first.saturating_add(i.days()))
			.collect()
	};
	// Weekday letters: the strip's own days, else the week from its start.
	let letters: Vec<Weekday> = if cfg.week {
		days.iter().map(|d| d.weekday()).collect()
	} else {
		let start = if cfg.sunday {
			Weekday::Sunday
		} else {
			Weekday::Monday
		};
		start.cycle_forward().take(7).collect()
	};
	// By place: a letter keeps its element as the week turns.
	let letters = view::keyed_rows(ui, parts.wds, letters.into_iter().enumerate(), |doc, _| {
		let wd = doc.create(Tag::Span);
		doc.add_class(wd, "sf-cal-wd");
		wd
	});
	for (wd, day) in letters {
		ui.set_text(wd, &weekday_letter(day));
		ui.set_attr(wd, "title", date::weekday(day));
	}
	// The month's lead pads by place, then the days by date: a day kept
	// (the same month drawn again: new marks, a moved cursor) keeps its
	// cell, its focus and hover with it.
	let cells = (0..lead)
		.map(|i| ((None, i), None))
		.chain(days.iter().map(|&d| ((Some(d), 0), Some(d))));
	let cells = view::keyed_rows(ui, parts.days, cells, |doc, day| {
		let c = doc.create(Tag::Span);
		let Some(d) = *day else {
			doc.add_class(c, "sf-cal-pad");
			doc.set_attr(c, "aria-hidden", "true");
			return c;
		};
		doc.add_class(c, "sf-cal-day");
		doc.set_attr(c, "role", "gridcell");
		doc.set_attr(c, "data-day", d.to_string());
		doc.set_attr(
			c,
			"aria-label",
			tr!(
				"calendar.day_label",
				weekday = date::weekday(d.weekday()),
				month = date::month_of(d),
				day = d.day(),
				year = d.strftime("%Y").to_string()
			),
		);
		let n = doc.create(Tag::Span);
		doc.add_class(n, "n");
		doc.append_text(n, &d.day().to_string());
		doc.append(c, n);
		c
	});
	cal.cells.clear();
	for (c, d) in cells {
		let Some(d) = d else { continue };
		let col = if cfg.week {
			days.iter().position(|&x| x == d).unwrap_or(0)
		} else if cfg.sunday {
			usize::try_from(d.weekday().to_sunday_zero_offset()).unwrap_or(0)
		} else {
			wd_index(d.weekday())
		};
		ui.toggle_class(c, "l", col == 0);
		ui.toggle_class(c, "r", col == 6);
		ui.toggle_class(c, "wkend", matches!(d.weekday(), Weekday::Saturday | Weekday::Sunday));
		let today = d == cfg.today;
		ui.toggle_class(c, "today", today);
		if today {
			ui.set_attr(c, "aria-current", "date");
		} else {
			ui.remove_attr(c, "aria-current");
		}
		let off = cfg.off(d);
		ui.toggle_class(c, "off", off);
		if off {
			ui.set_attr(c, "aria-disabled", "true");
		} else {
			ui.remove_attr(c, "aria-disabled");
		}
		ui.toggle_class(c, "cur", cfg.cursor == Some(d));
		// Its mark's dot, after the number.
		let dot = ui.children(c).get(1).copied();
		match (cfg.marks.iter().find(|(m, _)| *m == d), dot) {
			(Some((_, tone)), dot) => {
				let dot = dot.unwrap_or_else(|| {
					let dot = el(ui, c, Tag::I, "dot");
					ui.set_attr(dot, "aria-hidden", "true");
					dot
				});
				match tone {
					Some(tone) => ui.set_attr(dot, "data-tone", tone.clone()),
					None => ui.remove_attr(dot, "data-tone"),
				}
			},
			(None, Some(dot)) => ui.remove(dot),
			(None, None) => {},
		}
		cal.cells.push((c, d));
	}
	if let Some(note) = &cfg.note {
		ui.set_text(parts.note, note);
		ui.remove_attr(parts.note, "hidden");
	} else {
		ui.set_text(parts.note, "");
		ui.set_attr(parts.note, "hidden", true);
	}
	if let Some(list) = parts.presets {
		// By id: a preset keeps its button (its focus with it).
		let presets = cfg
			.presets
			.iter()
			.map(|(id, label)| (id.clone(), (id, label)));
		let presets = view::keyed_rows(ui, list, presets, |doc, _| {
			let b = doc.create(Tag::Button);
			doc.add_class(b, "sf-cal-preset");
			doc.set_attr(b, "role", "option");
			b
		});
		for (b, (id, label)) in presets {
			ui.set_attr(b, "data-preset", id.clone());
			ui.set_text(b, label);
		}
		ui.toggle_class(parts.root, "bare", cfg.presets.is_empty());
	}
	mark(ui, cal);
}

/// Draws the selection, the range preview, the active preset, a date
/// field's value and whether its popover shows.
fn mark(ui: &mut Document, cal: &Cal) {
	let Some((parts, _)) = cal.parts else {
		return;
	};
	let shown = cal.shown();
	// The band: one day, a range, or a range previewed to the hovered day.
	let (band, pre) = match shown {
		Some(Sel::Day(d)) => (Some((d, d)), None),
		Some(Sel::Span(a, b)) => (Some((a, b)), None),
		Some(Sel::From(p)) => match cal.hover.filter(|&h| h != p && !cal.cfg.off(h)) {
			Some(h) => (Some((p.min(h), p.max(h))), Some(h)),
			None => (Some((p, p)), None),
		},
		None => (None, None),
	};
	ui.toggle_class(parts.days, "previewing", pre.is_some());
	for &(c, d) in &cal.cells {
		let (sel, from, to, inside) = band.map_or((false, false, false, false), |(a, b)| {
			let one = a == b;
			(one && d == a, !one && d == a, !one && d == b, a < d && d < b)
		});
		ui.toggle_class(c, "sel", sel);
		ui.toggle_class(c, "from", from);
		ui.toggle_class(c, "to", to);
		ui.toggle_class(c, "in", inside);
		ui.toggle_class(c, "pre", pre == Some(d));
		let on = (sel || from || to || inside) && pre.is_none();
		ui.set_attr(c, "aria-selected", if on { "true" } else { "false" });
	}
	if cal.cfg.week {
		let (a, b) = match shown {
			Some(Sel::Day(d) | Sel::From(d)) => (d, d),
			Some(Sel::Span(a, b)) => (a, b),
			None => {
				let end = cal.anchor(true);
				(end.saturating_add((-6_i64).days()), end)
			},
		};
		ui.set_text(parts.title, &span_text(a, b, false));
	}
	if let Some(list) = parts.presets {
		let active = cal.active();
		for b in ui.children(list).to_vec() {
			let on = ui
				.attr(b, "data-preset")
				.and_then(|v| v.text())
				.is_some_and(|v| Some(v.as_ref()) == active);
			ui.toggle_class(b, "on", on);
			ui.set_attr(b, "aria-selected", if on { "true" } else { "false" });
		}
	}
	if let Some((bx, val, _)) = parts.field {
		let text = match shown {
			Some(Sel::Day(d)) => Some(long(d)),
			Some(Sel::Span(a, b)) => Some(span_text(a, b, true)),
			Some(Sel::From(a)) => Some(format!("{} – …", short(a))),
			None => None,
		};
		ui.toggle_class(val, "ph", text.is_none());
		ui.set_text(val, text.as_deref().unwrap_or(&cal.cfg.placeholder));
		let open = cal.is_open();
		ui.toggle_class(parts.root, "open", open);
		ui.set_attr(bx, "aria-expanded", if open { "true" } else { "false" });
	}
}

/// A click in calendar `id` (element `root`): a day, a month step, a
/// preset or a date field's box.
fn click(st: &mut State, ui: &mut Document, ev: &mut Event, id: &str, root: NodeId) {
	const HITS: [&str; 4] = ["data-day", "data-nav", "data-preset", "data-box"];
	let hit = ui
		.inclusive_ancestors(ev.target)
		.take_while(|&n| n != root)
		.find_map(|n| {
			HITS.iter().find_map(|&a| {
				let v = ui.attr(n, a)?.text()?.into_owned();
				Some((a, v))
			})
		});
	let Some((what, v)) = hit else {
		return;
	};
	ev.stop();
	let listens = st.host.listens;
	let Some(cal) = st.nodes.get_mut(id).map(|m| m.state::<Cal>()) else {
		return;
	};
	let mut events = Vec::new();
	match what {
		"data-nav" => {
			let Some((parts, _)) = cal.parts else {
				return;
			};
			let Some((prev, next)) = parts.nav else {
				return;
			};
			let back = v == "-1";
			if ui.has_class(if back { prev } else { next }, "off") {
				return;
			}
			let step = if back { -1_i64 } else { 1 };
			let to = cal.first().saturating_add(step.months());
			cal.nav = Some(to);
			cal.hover = None;
			draw(ui, cal);
			if listens {
				events.push(json!({
					"ev": "action", "id": id, "act": "month", "value": to.strftime("%Y-%m").to_string(),
				}));
			}
		},
		"data-day" if listens => {
			let Ok(d) = v.parse::<Date>() else {
				return;
			};
			if cal.cfg.off(d) {
				return;
			}
			let done = cal.pick(d);
			if cal.cfg.week {
				// A pick of days is no preset.
				cal.chosen = Some(String::new());
			}
			if let Some(value) = done {
				events.push(json!({ "ev": "change", "id": id, "value": value }));
				if cal.cfg.field && cal.is_open() {
					cal.opened = Some(false);
					if let Some((parts, _)) = cal.parts
						&& let Some((_, _, pop)) = parts.field
					{
						ui.hide_top_layer(pop);
					}
					events.push(json!({ "ev": "toggle", "id": id, "collapsed": true }));
				}
			}
			mark(ui, cal);
		},
		"data-preset" if listens => {
			cal.chosen = Some(v.clone());
			mark(ui, cal);
			events.push(json!({ "ev": "select", "id": id, "item": v }));
		},
		"data-box" if listens => {
			let open = !cal.is_open();
			cal.opened = Some(open);
			if open {
				// Opening shows the selection's month.
				cal.nav = None;
				cal.hover = None;
				draw(ui, cal);
				if let Some((parts, _)) = cal.parts
					&& let Some((bx, _, pop)) = parts.field
				{
					present_pop(ui, pop, bx);
				}
			} else {
				if let Some((parts, _)) = cal.parts
					&& let Some((_, _, pop)) = parts.field
				{
					ui.hide_top_layer(pop);
				}
				mark(ui, cal);
			}
			events.push(json!({ "ev": "toggle", "id": id, "collapsed": !open }));
		},
		_ => {},
	}
	for e in events {
		st.event(e);
	}
}

/// The pointer over calendar `id` at `target` (`None`: it left): previews
/// a range waiting for its end up to the day under it.
fn hover(st: &mut State, ui: &mut Document, id: &str, root: NodeId, target: Option<NodeId>) {
	if !st.host.listens {
		return;
	}
	let Some(cal) = st.nodes.get_mut(id).map(|m| m.state::<Cal>()) else {
		return;
	};
	if !matches!(cal.shown(), Some(Sel::From(_))) {
		if cal.hover.take().is_some() {
			mark(ui, cal);
		}
		return;
	}
	let day = target.and_then(|t| {
		ui.inclusive_ancestors(t)
			.take_while(|&n| n != root)
			.find_map(|n| ui.attr(n, "data-day")?.text()?.parse::<Date>().ok())
	});
	if day != cal.hover {
		cal.hover = day;
		mark(ui, cal);
	}
}

/// Presents date field popover `pop` in the top layer with light dismiss
/// excluding its invoking box `bx`.
fn present_pop(ui: &mut Document, pop: NodeId, bx: NodeId) {
	ui.show_top_layer(pop, LayerTier::Popover, InputTrap::None);
	ui.set_layer_light_dismiss(pop, Some(bx));
}

/// Appends a `<tag class=class>` to `parent`.
fn el(ui: &mut Document, parent: NodeId, tag: Tag, class: &str) -> NodeId {
	let e = ui.create(tag);
	ui.add_class(e, class);
	ui.append(parent, e);
	e
}

/// Appends the calendar icon to a date field's box.
fn icon(ui: &mut Document, parent: NodeId) {
	let svg = chips::append_icon(ui, parent, Icon::Calendar);
	ui.add_class(svg, "sf-date-ic");
}
