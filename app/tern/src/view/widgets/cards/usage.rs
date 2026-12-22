//! The usage card (`usage:<provider>`): everything omp says about one AI
//! provider's limits, so the widget's few numbers can stay short.
//!
//! - The head: the provider's logo and name, how many accounts it pools and how
//!   many are spent (one account: who it is and its plan), how old the report
//!   is, and the refresh button (spinning while omp answers), which replaces
//!   the widget's own.
//! - Pooled: each window (`5h`, `7d`, a meter such as `Fable`) with its time to
//!   the next reset and the share of every account's limit spent, its bar
//!   carrying one quiet mark: the share of the account that resets first, what
//!   the pool gets back next.
//! - Accounts (two or more): one row per account, its email's local part over
//!   its `@domain`, then a cell per window: label, share (tinted as it fills,
//!   red when spent), a thin meter and the time to its reset; the cell that
//!   stops the account first is set off on a soft tint.
//! - Other accounts: those without a window of the widget (extra usage only),
//!   and those omp has no usage for or signed out, one line each.
//!
//! It reads the report the widget's feed already keeps
//! (`app.widgets.feeds.usage`) and runs nothing itself. A sync that brings
//! neither a new report nor a new countdown value needs no formatting.

use std::fmt::Write as _;

use jiff::Timestamp;
use stencil_i18n::tr;
use stencil_ui::{Document, NodeId, ui};
use tern_icons::Icon;

use super::{super::draw::FittedIcon, Card, Cx};
use crate::usage::{Account, Amount, Cell, Provider, Quiet, Window, left};

/// Provider `provider`'s usage widget's card.
pub fn card(provider: &str) -> Box<dyn Card> {
	let name = tr!("widgets.cards_usage.provider", id = stencil_i18n::Arg::display(&provider),);
	Box::new(UsageCard {
		id: provider.to_owned(),
		icon: tern_surface::icons::named(&name),
		..UsageCard::default()
	})
}

/// The share past which a window warns.
const WARN: f32 = 0.75;

/// Only the requested provider is retained, not every provider's report.
#[derive(Default)]
struct UsageCard {
	id:        String,
	icon:      Option<Icon>,
	provider:  Option<Provider>,
	report:    bool,
	generated: Option<Timestamp>,
	busy:      bool,
	failed:    Option<String>,
	now:       Option<Timestamp>,
}

/// The card's body.
enum Body {
	/// omp has not answered yet.
	Loading,
	/// Nothing to show: what to say, and omp's own words if it failed.
	Empty(String, Option<String>),
	/// The provider's usage.
	Usage(Usage),
}

/// A provider's usage, ready to draw.
struct Usage {
	/// The pooled section's heading.
	heading:  String,
	/// Each window, pooled.
	windows:  Vec<Win>,
	/// The account rows' column labels (`5h`, `Fab`): one per cell of every
	/// row.
	columns:  Vec<String>,
	/// The accounts with a headline window (none for a single account).
	accounts: Vec<Row>,
	/// The other accounts.
	others:   Vec<Other>,
}

/// One pooled window.
struct Win {
	/// `5h`, `Fable`.
	name:   String,
	/// Time to its next reset (`1h21m`), empty without one.
	reset:  String,
	/// A single account's amount (`412 of 1,500 requests`), else empty.
	amount: String,
	/// `69%`.
	pct:    String,
	/// The share spent, 0–1.
	used:   f32,
	/// `data-level`.
	level:  &'static str,
	/// The share of the account that resets first (pooled windows only),
	/// for the bar's one mark.
	mark:   Option<f32>,
	/// The tooltip.
	title:  String,
}

/// One account's row.
struct Row {
	/// Its email's local part (or its whole name).
	local:  String,
	/// `@domain`, or empty.
	domain: String,
	/// A cell per headline window; `None` where it has no limit.
	cells:  Vec<Option<CellView>>,
	/// The tooltip.
	title:  String,
}

/// One account's cell in one window.
struct CellView {
	/// `13%`.
	pct:   String,
	/// The share spent, 0–1.
	used:  f32,
	/// `data-level`.
	level: &'static str,
	/// Time to its reset, or `—`.
	reset: String,
	/// It is the window that stops the account first.
	bind:  bool,
}

/// One of the other accounts' lines.
struct Other {
	/// Its email's local part (or what it is).
	local:  String,
	/// `@domain`, or empty.
	domain: String,
	/// What it has instead (`$1,009 of $10,000 extra`, `Signed out`).
	note:   String,
	/// `data-tone` of the note: `warn` when signed out.
	tone:   Option<&'static str>,
	/// The tooltip.
	title:  String,
}

/// `left` drops minutes above a day and distinguishes `<1m` from `now`.
fn reset_bucket(at: Timestamp, now: Timestamp) -> i64 {
	let secs = at.duration_since(now).as_secs();
	match secs {
		..=0 => -1,
		1..86_400 => secs / 60,
		_ => secs / 3_600 * 60,
	}
}

impl UsageCard {
	fn time_changed(&self, was: Timestamp, now: Timestamp) -> bool {
		if now == was {
			return false;
		}
		if !self.busy
			&& let Some(at) = self.generated
		{
			let age = |now: Timestamp| match now.duration_since(at).as_secs().max(0) {
				s @ 0..3_600 => s / 60,
				s @ 3_600..86_400 => s / 3_600 * 60,
				s => s / 86_400 * 1440,
			};
			if age(was) != age(now) {
				return true;
			}
		}
		self.provider.as_ref().is_some_and(|p| {
			let windows = p.windows.iter().filter_map(|w| w.resets);
			let cells = p
				.accounts
				.iter()
				.flat_map(|a| a.cells.iter().flatten())
				.filter_map(|c| c.resets);
			windows
				.chain(cells)
				.any(|at| reset_bucket(at, was) != reset_bucket(at, now))
		})
	}
}

#[derive(Clone, Copy)]
struct Refresh;

impl Card for UsageCard {
	fn read(&mut self, cx: &Cx<'_>) -> bool {
		let feeds = &cx.app.widgets.feeds;
		let report = feeds.usage.as_ref();
		let provider = report.and_then(|r| r.provider(&self.id));
		// A held reading (`Provider::held`) is as old as when omp read it.
		let generated = provider
			.and_then(|p| p.held)
			.or_else(|| report.and_then(|r| r.generated));
		let busy = feeds.fetching();
		let mut changed =
			self.busy != busy || self.report != report.is_some() || self.generated != generated;
		if self.provider.as_ref() != provider {
			self.provider = provider.cloned();
			changed = true;
		}
		if self.failed != feeds.failed {
			self.failed.clone_from(&feeds.failed);
			changed = true;
		}
		if !changed && self.now.is_some_and(|was| !self.time_changed(was, cx.now)) {
			return false;
		}
		self.report = report.is_some();
		self.generated = generated;
		self.busy = busy;
		self.now = Some(cx.now);
		true
	}

	fn paint(&mut self, doc: &mut Document, body: NodeId) {
		let Some(now) = self.now else { return };
		let title = self.provider.as_ref().map_or_else(
			|| {
				std::borrow::Cow::Owned(tr!(
					"widgets.mod.usage_2",
					id = stencil_i18n::Arg::display(&self.id)
				))
			},
			|p| std::borrow::Cow::Borrowed(p.name.as_str()),
		);
		let when = if self.busy {
			tr!("widgets.cards_usage.updating").into_owned()
		} else {
			self.generated.map_or_default(|at| ago(at, now))
		};
		let (content, sub) = match (self.report, self.provider.as_ref()) {
			(false, _) => match self.failed.as_deref() {
				Some(why) if why.contains("isn't installed") => {
					let say = tr!("widgets.cards_usage.usage_comes_from_omp_which_isn_t_installed_here")
						.into_owned();
					(Body::Empty(say, None), String::new())
				},
				Some(why) => {
					let say = tr!("widgets.cards_usage.omp_didn_t_report_usage_refresh_to_ask_again")
						.into_owned();
					(Body::Empty(say, Some(why.to_owned())), String::new())
				},
				None => (Body::Loading, String::new()),
			},
			(true, None) => {
				let say = tr!(
					"widgets.cards_usage.no_account_reports_limits_to_omp",
					title = stencil_i18n::Arg::display(&title),
				);
				(Body::Empty(say, None), String::new())
			},
			(true, Some(p)) => usage(p, now),
		};
		let failed = self.failed.as_deref().filter(|_| self.report);
		doc.memo::<Refresh, _>(body, (), |doc, body| {
			doc.on_action::<Refresh>(body, |doc, _| {
				crate::view::defer(doc, |app| {
					super::super::act(app, &super::super::draw::Act::Refresh)
				});
				true
			});
		});
		ui!(patch doc, body =>
			<div>
				<div class="wgc-head">
					<span class="wgc-ico" aria-hidden="true">if let Some(icon) = self.icon { <FittedIcon props={icon.any()}/> }</span>
					<div class="wgc-name">
						<span class="wgc-title">{title}</span>
						<span class="wgc-sub" class:none={sub.is_empty()}>{sub}</span>
					</div>
					<span class="wgc-meta wgc-usage-when">{when}</span>
					<div class="wgc-tools">
						<button class="wgc-act wgc-usage-refresh" class:busy={self.busy}
							aria-label={tr!("widgets.cards_usage.refresh_usage")} title={tr!("widgets.cards_usage.ask_omp_for_usage_again")}
							on:click={|doc, ev| { ev.stop(); doc.emit(ev.current, Refresh); }}><i:refresh/></button>
					</div>
				</div>
				{|doc, parent| sections(doc, parent, &content)}
				<div class="wgc-foot wgc-usage-failed" hidden={failed.is_none()}>
					{failed.map(|why| tr!("widgets.cards_usage.last_refresh_failed", why = stencil_i18n::Arg::display(&why),))}
				</div>
			</div>
		);
	}
}

/// Provider `p`'s usage at `now`, and what the head says under its name.
fn usage(p: &Provider, now: Timestamp) -> (Body, String) {
	let columns = p.columns();
	let has_column = |a: &Account| {
		columns
			.iter()
			.any(|&i| a.cells.get(i).is_some_and(Option::is_some))
	};
	let counted: Vec<&Account> = p.accounts.iter().filter(|a| has_column(a)).collect();
	let many = counted.len() > 1;
	let single = (!many).then(|| counted.first().copied()).flatten();
	let mut order = columns.clone();
	order.extend((0..p.windows.len()).filter(|i| !columns.contains(i)));
	let windows = order
		.iter()
		.map(|&i| {
			let w = &p.windows[i];
			let name = window_name(p, w, false);
			let reset = w.resets.map_or_default(|at| left(at, now));
			let cells: Vec<&Cell> = p
				.accounts
				.iter()
				.filter_map(|a| a.cells.get(i)?.as_ref())
				.collect();
			let mark = many
				.then(|| {
					cells
						.iter()
						.filter(|c| c.resets.is_some())
						.min_by_key(|c| c.resets)
						.map(|c| c.used)
				})
				.flatten();
			let amount = single
				.and_then(|a| a.cells.get(i)?.as_ref()?.amount.as_ref())
				.map_or_default(amount);
			let spent = cells.iter().filter(|c| c.exhausted).count();
			let share = pct(w.used, w.used >= 1.0);
			// The window's label only where the name doesn't already say the
			// window.
			let mut title = if name == w.label || w.model.is_some() {
				tr!(
					"widgets.cards_usage.used_2",
					name = stencil_i18n::Arg::display(&name),
					value = stencil_i18n::Arg::display(&share),
				)
			} else {
				tr!(
					"widgets.cards_usage.used",
					name = stencil_i18n::Arg::display(&name),
					value1 = stencil_i18n::Arg::display(&w.label),
					value2 = stencil_i18n::Arg::display(&share),
				)
			};
			if w.accounts > 1 {
				let _ = write!(title, " across {} accounts", w.accounts);
				if spent > 0 {
					let _ = write!(title, ", {spent} spent");
				}
			}
			if w.resets.is_some() {
				let _ = write!(title, " · next reset in {reset}");
			}
			Win {
				name,
				reset,
				amount,
				pct: share,
				used: w.used,
				level: level(w.used, false),
				mark,
				title,
			}
		})
		.collect();
	let (labels, accounts) = if many {
		let labels: Vec<String> = columns
			.iter()
			.map(|&i| window_name(p, &p.windows[i], true))
			.collect();
		let rows = counted
			.iter()
			.enumerate()
			.map(|(n, a)| row(a, n, &columns, &labels, now))
			.collect();
		(labels, rows)
	} else {
		(Vec::new(), Vec::new())
	};
	let mut others: Vec<Other> = p
		.accounts
		.iter()
		.enumerate()
		.filter(|(_, a)| !has_column(a))
		.map(|(n, a)| other(p, a, n))
		.collect();
	others.extend(p.quiet.iter().map(quiet));
	let spent = counted.iter().filter(|a| a.exhausted(&columns)).count();
	let sub = match single {
		Some(a) => [a.who.clone(), a.plan.clone()]
			.into_iter()
			.flatten()
			.collect::<Vec<_>>()
			.join(" · "),
		None if many => {
			let mut sub = tr!(
				"widgets.cards_usage.accounts_2",
				value = stencil_i18n::Arg::display(&(counted.len())),
			);
			if spent > 0 {
				let _ = write!(sub, " · {spent} spent");
			}
			sub
		},
		None => String::new(),
	};
	let heading = if many {
		tr!(
			"widgets.cards_usage.pooled_across_accounts",
			value = stencil_i18n::Arg::display(&(counted.len())),
		)
	} else {
		String::from("Limits")
	};
	(Body::Usage(Usage { heading, windows, columns: labels, accounts, others }), sub)
}

/// Account `a` (the `n`th) as a row of cells for windows `columns`, named
/// `labels`.
fn row(a: &Account, n: usize, columns: &[usize], labels: &[String], now: Timestamp) -> Row {
	let (local, domain) = who(a.who.as_deref(), n);
	let bind = a.binding(columns);
	let mut title = a.who.clone().unwrap_or_else(|| {
		tr!("widgets.cards_usage.account", value = stencil_i18n::Arg::display(&(n + 1)),)
	});
	if let Some(plan) = &a.plan {
		let _ = write!(title, " · {plan}");
	}
	let cells = columns
		.iter()
		.zip(labels)
		.map(|(&i, label)| {
			let c = a.cells.get(i)?.as_ref()?;
			let reset = c
				.resets
				.map_or_else(|| String::from("—"), |at| left(at, now));
			let pct = pct(c.used, c.exhausted);
			let _ = write!(title, " · {label} {pct}");
			if c.resets.is_some() {
				let _ = write!(title, " (resets in {reset})");
			}
			Some(CellView {
				pct,
				used: c.used,
				level: level(c.used, c.exhausted),
				reset,
				bind: bind == Some(i),
			})
		})
		.collect();
	Row { local, domain, cells, title }
}

/// What the card calls window `w` of provider `p`: omp's untimed `extra`
/// window is `Extra usage` (`short`: `Extra`), the rest as
/// [`Provider::window_name`] says.
fn window_name(p: &Provider, w: &Window, short: bool) -> String {
	if w.duration.is_none() && w.meter.is_none() && w.label.eq_ignore_ascii_case("extra") {
		if short {
			tr!("widgets.cards_usage.extra")
		} else {
			tr!("widgets.cards_usage.extra_usage")
		}
		.into_owned()
	} else {
		p.window_name(w, short)
	}
}

/// Account `a` (the `n`th) of provider `p`, which has no headline window:
/// what it has instead.
fn other(p: &Provider, a: &Account, n: usize) -> Other {
	let (local, domain) = who(a.who.as_deref(), n);
	let have: Vec<String> = p
		.windows
		.iter()
		.zip(&a.cells)
		.filter_map(|(w, c)| {
			let c = c.as_ref()?;
			let name = window_name(p, w, false).to_lowercase();
			Some(match &c.amount {
				Some(spent) => format!("{} {name}", amount(spent)),
				None => format!("{} {name}", pct(c.used, c.exhausted)),
			})
		})
		.collect();
	let note = if have.is_empty() {
		tr!("widgets.cards_usage.no_usage").into_owned()
	} else {
		have.join(" · ")
	};
	let title = format!(
		"{}: {note}",
		a.who
			.as_deref()
			.map_or_else(|| tr!("widgets.cards_usage.this_account"), std::borrow::Cow::Borrowed)
	);
	Other { local, domain, note, tone: None, title }
}

/// A quiet account's line.
fn quiet(q: &Quiet) -> Other {
	let (local, domain) = match &q.who {
		Some(who) => who_parts(who),
		None if q.key => (tr!("widgets.cards_usage.api_key").into_owned(), String::new()),
		None => (tr!("widgets.cards_usage.an_account").into_owned(), String::new()),
	};
	let name = q.who.clone().unwrap_or_else(|| local.clone());
	match &q.disabled {
		Some(why) => Other {
			local,
			domain,
			note: tr!("widgets.cards_usage.signed_out").into_owned(),
			tone: Some("warn"),
			title: tr!(
				"widgets.cards_usage.omp_stopped_using_it_log_in_again_with_omp",
				name = stencil_i18n::Arg::display(&name),
				why = stencil_i18n::Arg::display(&why),
			),
		},
		None => Other {
			local,
			domain,
			note: tr!("widgets.cards_usage.no_usage").into_owned(),
			tone: None,
			title: tr!(
				"widgets.cards_usage.omp_has_no_usage_to_show_for_it",
				name = stencil_i18n::Arg::display(&name),
			),
		},
	}
}

/// An account's name split for its row: the local part and `@domain` of an
/// email, a login whole, else `Account n`.
fn who(who: Option<&str>, n: usize) -> (String, String) {
	who.map_or_else(
		|| {
			(
				tr!("widgets.cards_usage.account", value = stencil_i18n::Arg::display(&(n + 1)),),
				String::new(),
			)
		},
		who_parts,
	)
}

/// `who` as its local part and `@domain` (a login: whole, no domain).
fn who_parts(who: &str) -> (String, String) {
	match who.split_once('@') {
		Some((local, domain)) if !local.is_empty() => (local.to_owned(), format!("@{domain}")),
		_ => (who.to_owned(), String::new()),
	}
}

/// `data-level` for a share: `bad` when spent, `warn` from [`WARN`], else
/// `ok`.
fn level(used: f32, exhausted: bool) -> &'static str {
	if exhausted || used >= 1.0 {
		"bad"
	} else if used >= WARN {
		"warn"
	} else {
		"ok"
	}
}

/// A share as a whole percentage; one not spent never reads `100%`.
fn pct(used: f32, exhausted: bool) -> String {
	let whole = (used.clamp(0.0, 1.0) * 100.0).round();
	let whole = if exhausted {
		whole
	} else if used > 0.0 {
		whole.clamp(1.0, 99.0)
	} else {
		0.0
	};
	format!("{whole:.0}%")
}

/// An amount as people say it: `$1,009 of $10,000`, `412 of 1,500
/// requests`.
fn amount(a: &Amount) -> String {
	match a.unit.as_deref() {
		Some("usd") => tr!(
			"widgets.cards_usage.of_3",
			value1 = stencil_i18n::Arg::display(&(grouped(a.used))),
			value2 = stencil_i18n::Arg::display(&(grouped(a.limit))),
		),
		Some(unit) => tr!(
			"widgets.cards_usage.of_2",
			value1 = stencil_i18n::Arg::display(&(grouped(a.used))),
			value2 = stencil_i18n::Arg::display(&(grouped(a.limit))),
			unit = stencil_i18n::Arg::display(&unit),
		),
		None => tr!(
			"widgets.cards_usage.of",
			value1 = stencil_i18n::Arg::display(&(grouped(a.used))),
			value2 = stencil_i18n::Arg::display(&(grouped(a.limit))),
		),
	}
}

/// `n` rounded to a whole number, its thousands grouped (`10,000`).
fn grouped(n: f64) -> String {
	#[expect(clippy::cast_possible_truncation, reason = "amounts are far below i64's range")]
	let whole = n.round() as i64;
	let digits = whole.unsigned_abs().to_string();
	let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
	if whole < 0 {
		out.push('-');
	}
	for (i, d) in digits.chars().enumerate() {
		if i > 0 && (digits.len() - i) % 3 == 0 {
			out.push(',');
		}
		out.push(d);
	}
	out
}

/// How long ago `at` was from `now`: `Updated just now`, `Updated 2m ago`.
fn ago(at: Timestamp, now: Timestamp) -> String {
	let secs = now.duration_since(at).as_secs().max(0);
	match secs {
		0..60 => tr!("widgets.cards_usage.updated_just_now").into_owned(),
		60..3_600 => {
			tr!("widgets.cards_usage.updated_m_ago", value = stencil_i18n::Arg::display(&(secs / 60)),)
		},
		3_600..86_400 => tr!(
			"widgets.cards_usage.updated_h_ago",
			value = stencil_i18n::Arg::display(&(secs / 3_600)),
		),
		_ => tr!(
			"widgets.cards_usage.updated_d_ago",
			value = stencil_i18n::Arg::display(&(secs / 86_400)),
		),
	}
}

/// omp can report two accounts with the same login, or two windows
/// with the same display name. Only those ties need an ordinal.
fn key<T>(items: &[T], index: usize, name: impl Fn(&T) -> (&str, &str)) -> (String, String, usize) {
	let id = name(&items[index]);
	let occurrence = items[..index]
		.iter()
		.filter(|item| name(item) == id)
		.count();
	(id.0.to_owned(), id.1.to_owned(), occurrence)
}

fn sections(doc: &mut Document, parent: NodeId, body: &Body) -> NodeId {
	ui!(retain doc, parent =>
		<div class="wgc-usage-main">
			match body {
				Body::Loading => {
					<div class="wgc-usage-loading">
						<div class="wgc-usage-skel"/>
						<div class="wgc-usage-skel short"/>
						<span class="wgc-usage-say">{tr!("widgets.cards_usage.asking_omp_for_usage")}</span>
					</div>
				},
				Body::Empty(say, why) => {
					<div class="wgc-empty wgc-usage-empty">
						<span>{say.as_str()}</span>
						if let Some(why) = why { <span class="wgc-usage-why">{why.as_str()}</span> }
					</div>
				},
				Body::Usage(u) => {
					<div class="wgc-sec wgc-usage-pool">
						<div class="wgc-sh"><span>{u.heading.as_str()}</span></div>
						for (i, w) in u.windows.iter().enumerate(), key = key(&u.windows, i, |w| (&w.name, "")) {
							<div class="wgc-usage-win" title={&w.title} data-level={w.level}>
								<div class="wgc-usage-wl">
									<span class="wgc-usage-wn">{w.name.as_str()}</span>
									<span class="wgc-usage-wr" class:none={w.reset.is_empty()}>{w.reset.as_str()}</span>
									<span class="wgc-usage-wa" class:none={w.amount.is_empty()}>{w.amount.as_str()}</span>
									<span class="wgc-usage-wp">{w.pct.as_str()}</span>
								</div>
								<div class="wgc-usage-track">
									<div class="wgc-usage-fill" style:--v={w.used.clamp(0.0, 1.0)}/>
									if let Some(mark) = w.mark {
										<span class="wgc-usage-tick" style:--v={mark.clamp(0.0, 1.0)}/>
									}
								</div>
							</div>
						}
					</div>
					if !u.accounts.is_empty() {
						<div class="wgc-sec wgc-usage-accts">
							<div class="wgc-sh"><span>{tr!("widgets.cards_usage.accounts")}</span></div>
							for (i, a) in u.accounts.iter().enumerate(), key = key(&u.accounts, i, |a| (&a.local, &a.domain)) {
								<div class="wgc-usage-acct" title={&a.title}>
									<div class="wgc-usage-who">
										<span class="wgc-usage-local">{a.local.as_str()}</span>
										<span class="wgc-usage-dom">{a.domain.as_str()}</span>
									</div>
									for (col, (label, cell)) in u.columns.iter().zip(&a.cells).enumerate(), key = key(&u.windows, col, |w| (&w.name, "")) {
										<div class="wgc-usage-cell" class:none={cell.is_none()} aria-hidden={cell.is_none().then_some("true")}
											data-level={cell.as_ref().map(|c| c.level)} class:bind={cell.as_ref().is_some_and(|c| c.bind)}>
											<div class="wgc-usage-cl">
												<span class="wgc-usage-clab">{label.as_str()}</span>
												<span class="wgc-usage-cp">{cell.as_ref().map(|c| c.pct.as_str())}</span>
											</div>
											if let Some(c) = cell {
												<div class="wgc-meter"><div class="wgc-fill" style:--v={c.used.clamp(0.0, 1.0)}/></div>
												<span class="wgc-usage-cr">{c.reset.as_str()}</span>
											} else {
												<span>"—"</span>
											}
										</div>
									}
								</div>
							}
						</div>
					}
					if !u.others.is_empty() {
						<div class="wgc-sec wgc-usage-others">
							<div class="wgc-sh"><span>{tr!("widgets.cards_usage.other_accounts")}</span></div>
							for (i, o) in u.others.iter().enumerate(), key = key(&u.others, i, |o| (&o.local, &o.domain)) {
								<div class="wgc-usage-other" title={&o.title}>
									<span class="wgc-usage-who">
										<span class="wgc-usage-local">{o.local.as_str()}</span>
										<span class="wgc-usage-dom">{o.domain.as_str()}</span>
									</span>
									<span class="wgc-usage-note" data-tone={o.tone}>{o.note.as_str()}</span>
								</div>
							}
						</div>
					}
				},
			}
		</div>
	)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn shares_never_read_spent_until_they_are() {
		assert_eq!(pct(0.0, false), "0%");
		assert_eq!(pct(0.001, false), "1%");
		assert_eq!(pct(0.996, false), "99%");
		assert_eq!(pct(0.97, true), "97%");
		assert_eq!(pct(1.0, true), "100%");
	}

	#[test]
	fn amounts_group_thousands_and_name_their_unit() {
		let a =
			|used, limit, unit: Option<&str>| Amount { used, limit, unit: unit.map(str::to_owned) };
		assert_eq!(amount(&a(1009.45, 10_000.0, Some("usd"))), "$1,009 of $10,000");
		assert_eq!(amount(&a(412.0, 1500.0, Some("requests"))), "412 of 1,500 requests");
		assert_eq!(amount(&a(0.0, 2_500_000.0, None)), "0 of 2,500,000");
	}
}
