//! Calendar dates in the interface language.
//!
//! `strftime` names weekdays and months in English whatever the language is;
//! text people read takes its names, order and punctuation from here instead.
//!
//! ```
//! use jiff::civil::date;
//! use stencil_i18n::{Locale, with_locale};
//! use stencil_time::date::{month_year, weekday_date, weekday_day};
//!
//! let day = date(2026, 12, 22);
//! with_locale(Locale::parse("it").unwrap(), || {
//! 	assert_eq!(weekday_day(day), "mar 22");
//! 	assert_eq!(weekday_date(day), "martedì, 22 dicembre");
//! 	assert_eq!(month_year(day), "dicembre 2026");
//! });
//! ```

use std::borrow::Cow;

use jiff::civil::{Date, DateTime, Weekday};
use stencil_i18n::{Arg, tr};

/// A weekday's full name, as `Tuesday`.
pub fn weekday(day: Weekday) -> Cow<'static, str> {
	match day {
		Weekday::Monday => tr!("date.weekday.monday"),
		Weekday::Tuesday => tr!("date.weekday.tuesday"),
		Weekday::Wednesday => tr!("date.weekday.wednesday"),
		Weekday::Thursday => tr!("date.weekday.thursday"),
		Weekday::Friday => tr!("date.weekday.friday"),
		Weekday::Saturday => tr!("date.weekday.saturday"),
		Weekday::Sunday => tr!("date.weekday.sunday"),
	}
}

/// A weekday's short name, as `Tue`.
fn weekday_short(day: Weekday) -> Cow<'static, str> {
	match day {
		Weekday::Monday => tr!("date.weekday_short.monday"),
		Weekday::Tuesday => tr!("date.weekday_short.tuesday"),
		Weekday::Wednesday => tr!("date.weekday_short.wednesday"),
		Weekday::Thursday => tr!("date.weekday_short.thursday"),
		Weekday::Friday => tr!("date.weekday_short.friday"),
		Weekday::Saturday => tr!("date.weekday_short.saturday"),
		Weekday::Sunday => tr!("date.weekday_short.sunday"),
	}
}

/// The full name of `date`'s month standing without a day, as `December`.
fn month(date: Date) -> Cow<'static, str> {
	match date.month() {
		1 => tr!("date.month.january"),
		2 => tr!("date.month.february"),
		3 => tr!("date.month.march"),
		4 => tr!("date.month.april"),
		5 => tr!("date.month.may"),
		6 => tr!("date.month.june"),
		7 => tr!("date.month.july"),
		8 => tr!("date.month.august"),
		9 => tr!("date.month.september"),
		10 => tr!("date.month.october"),
		11 => tr!("date.month.november"),
		_ => tr!("date.month.december"),
	}
}

/// The full name of `date`'s month beside its day, which many languages
/// inflect: Russian `Декабрь` is `22 декабря`.
pub fn month_of(date: Date) -> Cow<'static, str> {
	match date.month() {
		1 => tr!("date.month_of.january"),
		2 => tr!("date.month_of.february"),
		3 => tr!("date.month_of.march"),
		4 => tr!("date.month_of.april"),
		5 => tr!("date.month_of.may"),
		6 => tr!("date.month_of.june"),
		7 => tr!("date.month_of.july"),
		8 => tr!("date.month_of.august"),
		9 => tr!("date.month_of.september"),
		10 => tr!("date.month_of.october"),
		11 => tr!("date.month_of.november"),
		_ => tr!("date.month_of.december"),
	}
}

/// The short name of `date`'s month beside its day, as `Dec`.
pub fn month_short(date: Date) -> Cow<'static, str> {
	match date.month() {
		1 => tr!("date.month_short.january"),
		2 => tr!("date.month_short.february"),
		3 => tr!("date.month_short.march"),
		4 => tr!("date.month_short.april"),
		5 => tr!("date.month_short.may"),
		6 => tr!("date.month_short.june"),
		7 => tr!("date.month_short.july"),
		8 => tr!("date.month_short.august"),
		9 => tr!("date.month_short.september"),
		10 => tr!("date.month_short.october"),
		11 => tr!("date.month_short.november"),
		_ => tr!("date.month_short.december"),
	}
}

/// A calendar page's title, as `December 2026`.
pub fn month_year(date: Date) -> String {
	tr!("date.month_year", month = month(date), year = Arg::display(&date.year()))
}

/// The shortest date that names its weekday, as `Tue 22`.
pub fn weekday_day(date: Date) -> String {
	tr!("date.weekday_day", weekday = weekday_short(date.weekday()), day = date.day())
}

/// A date within the current year, as `Tuesday, 22 December`.
pub fn weekday_date(date: Date) -> String {
	tr!(
		"date.weekday_date",
		weekday = weekday(date.weekday()),
		month = month_of(date),
		day = date.day()
	)
}

/// A date in full, as `Tuesday 22 December 2026`.
pub fn weekday_date_year(date: Date) -> String {
	tr!(
		"date.weekday_date_year",
		weekday = weekday(date.weekday()),
		month = month_of(date),
		day = date.day(),
		year = Arg::display(&date.year())
	)
}

/// A moment to the minute, as `Tue 22 Dec 2026, 14:05`.
pub fn stamp(at: DateTime) -> String {
	let date = at.date();
	tr!(
		"date.stamp",
		weekday = weekday_short(date.weekday()),
		month = month_short(date),
		day = date.day(),
		year = Arg::display(&date.year()),
		time = Arg::display(&at.strftime("%H:%M"))
	)
}

#[cfg(test)]
mod tests {
	use jiff::{ToSpan, civil::date};
	use stencil_i18n::{Locale, with_locale};

	use super::*;
	use crate::i18n::CATALOG;

	fn forms(tag: &str) -> [String; 5] {
		let at = date(2026, 12, 22).at(14, 5, 0, 0);
		with_locale(Locale::parse(tag).unwrap(), || {
			[
				weekday_day(at.date()),
				weekday_date(at.date()),
				weekday_date_year(at.date()),
				month_year(at.date()),
				stamp(at),
			]
		})
	}

	#[test]
	fn follows_each_language_s_names_and_order() {
		assert_eq!(forms("en"), [
			"Tue 22",
			"Tuesday, 22 December",
			"Tuesday 22 December 2026",
			"December 2026",
			"Tue 22 Dec 2026, 14:05",
		]);
		assert_eq!(forms("it"), [
			"mar 22",
			"martedì, 22 dicembre",
			"martedì 22 dicembre 2026",
			"dicembre 2026",
			"mar 22 dic 2026, 14:05",
		]);
		assert_eq!(forms("ja"), [
			"22日(火)",
			"12月22日(火曜日)",
			"2026年12月22日(火曜日)",
			"2026年12月",
			"2026年12月22日(火) 14:05",
		]);
	}

	#[test]
	fn months_inflect_beside_a_day_only() {
		let [_, dated, _, page, _] = forms("ru");
		assert_eq!((dated.as_str(), page.as_str()), ("Вторник, 22 декабря", "Декабрь 2026"));
		let [_, dated, _, page, _] = forms("pl");
		assert_eq!((dated.as_str(), page.as_str()), ("wtorek, 22 grudnia", "grudzień 2026"));
	}

	/// A name filed under the wrong day or month, or missing (so shown in
	/// English), repeats or drops one of the year's names.
	#[test]
	fn every_language_tells_every_day_and_month_apart() {
		let start = date(2026, 1, 5);
		let days = || (0..7_i64).map(move |i| start.saturating_add(i.days()));
		let months = || (0..12_i64).map(move |i| start.saturating_add(i.months()));
		for locale in CATALOG.locales() {
			let tag = locale.tag().to_owned();
			with_locale(locale, || {
				let distinct = |names: &mut dyn Iterator<Item = String>| {
					names.collect::<std::collections::BTreeSet<_>>().len()
				};
				assert_eq!(
					distinct(&mut days().map(|d| weekday(d.weekday()).into_owned())),
					7,
					"{tag}"
				);
				assert_eq!(
					distinct(&mut days().map(|d| weekday_short(d.weekday()).into_owned())),
					7,
					"{tag}"
				);
				for name in [month, month_of, month_short] {
					assert_eq!(distinct(&mut months().map(|d| name(d).into_owned())), 12, "{tag}");
				}
				for date in days().chain(months()) {
					let (day, year) = (date.day().to_string(), date.year().to_string());
					assert!(weekday_day(date).contains(&day), "{tag}");
					assert!(weekday_date(date).contains(&*month_of(date)), "{tag}");
					assert!(weekday_date_year(date).contains(&year), "{tag}");
					assert!(stamp(date.at(9, 5, 0, 0)).ends_with("09:05"), "{tag}");
				}
			});
		}
	}
}
