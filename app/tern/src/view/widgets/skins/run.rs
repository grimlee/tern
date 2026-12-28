//! The Last command widget in the bar: what the focused shell runs, or how
//! its last command ended, in three styles.
//!
//! - Command (the default): a status mark (a pulsing live dot while it runs,
//!   then a check, a cross or a dash for one someone stopped), the command line
//!   (it morphs into the next), a failed command's exit code and how long it
//!   took; while it runs, the progress it reports.
//! - History: the pane's last [`SLOTS`] commands as a strip of bars, oldest
//!   first, each colored by how it ended and as tall as it took long (on a log
//!   scale), the running one pulsing at the end; then the last duration.
//! - Status: the mark alone, with a failed command's exit code: the narrowest
//!   answer to "did it work".
//!
//! Every style keeps one shape while its state does (marks and bars are
//! recolored and resized, not remounted), so colors ease. A block that is not
//! a terminal (an image's pixel readout) and a shell that ran nothing yet
//! show the generic face (the readout; blank, so hidden).
//!
//! Look: `styles/skins/run.css`.

use std::time::Duration;

use stencil_i18n::tr;
use stencil_term::ProgressState;
use stencil_ui::{InlineStyle, SvgElement, Tag};

use super::{Cx, Face, StyleDef};
use crate::{
	session::{Pane, duration},
	view::widgets::{draw::Tree, tree::El},
	widgets::Builtin,
};

/// Its styles, the default first.
pub const STYLES: &[StyleDef] = &[
	StyleDef { word: "command", label: "widgets.skins_run.command" },
	StyleDef { word: "history", label: "widgets.skins_run.history" },
	StyleDef { word: "status", label: "widgets.skins_run.status" },
];

/// How many commands the History strip shows.
const SLOTS: usize = 8;
/// The History strip's height (user units, px): the tallest bar.
const STRIP_H: f64 = 12.0;
/// A History bar's width and the step between bars.
const BAR_W: f64 = 3.0;
/// The step from one History bar to the next.
const BAR_STEP: f64 = 5.0;
/// The History strip's width: [`SLOTS`] (8) bars, [`BAR_STEP`] apart.
const STRIP_W: f64 = 7.0 * BAR_STEP + BAR_W;

/// What it shows in style `style` (a word of [`STYLES`]).
pub fn face(cx: &Cx<'_>, style: &str) -> Face {
	let Some(state) = read(cx) else {
		// Not a shell, or nothing ran yet: the readout, or blank.
		return super::generic(cx, Builtin::Run, "text");
	};
	let els = match style {
		"history" => history(&state),
		"status" => status(&state),
		_ => command(&state, cx.facts.is_some_and(|f| f.run.snap)),
	};
	Face::Tree(Tree { els, title: title(&state), ..Tree::default() })
}

/// How a command ended, as the widget colors it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
	/// It succeeded.
	Ok,
	/// Someone stopped it (^C, a hangup, a closed pipe, SIGTERM).
	Warn,
	/// It failed or crashed.
	Bad,
}

impl End {
	/// How a command that exited with `status` ended.
	const fn of(status: i32) -> Self {
		match status {
			0 => Self::Ok,
			129 | 130 | 131 | 141 | 143 => Self::Warn,
			_ => Self::Bad,
		}
	}

	/// Its class (`ok`, `warn`, `bad`).
	const fn class(self) -> &'static str {
		match self {
			Self::Ok => "ok",
			Self::Warn => "warn",
			Self::Bad => "bad",
		}
	}

	/// Its glyph in a 12-unit mark: a check, a dash, a cross.
	const fn path(self) -> &'static str {
		match self {
			Self::Ok => "M3.4 6.3 5.3 8.1 8.7 4.1",
			Self::Warn => "M3.8 6h4.4",
			Self::Bad => "M4.2 4.2 7.8 7.8M7.8 4.2 4.2 7.8",
		}
	}

	/// How the tooltip says it.
	fn word(self) -> std::borrow::Cow<'static, str> {
		match self {
			Self::Ok => tr!("widgets.skins_run.succeeded"),
			Self::Warn => tr!("widgets.skins_run.was_stopped"),
			Self::Bad => tr!("widgets.skins_run.failed"),
		}
	}
}

/// A command that ended.
struct Done {
	/// Its command line.
	line:   String,
	/// Its exit status.
	status: i32,
	/// How long it ran.
	took:   Duration,
}

/// What the widget reads from the focused shell.
struct State {
	/// The running command: its line (empty when the shell sent none), its
	/// program works, the progress it reports (0–100).
	running: Option<(String, bool, Option<u8>)>,
	/// The finished commands, newest first.
	done:    Vec<Done>,
}

/// The focused shell's commands; `None` for a block that is not a terminal
/// or a shell that ran nothing yet.
fn read(cx: &Cx<'_>) -> Option<State> {
	let pane: &Pane = cx.facts.and_then(|f| cx.app.session.pane(f.pane))?;
	pane.term.as_ref()?;
	let mut done: Vec<Done> = pane
		.commands
		.ran
		.iter()
		.take(SLOTS)
		.map(|r| Done { line: r.line.trim().to_owned(), status: r.status, took: r.took })
		.collect();
	// A last command set outside the shell's reports.
	if done.is_empty()
		&& let Some(last) = &pane.commands.last
	{
		done.push(Done {
			line:   last.line.trim().to_owned(),
			status: last.status,
			took:   last.took,
		});
	}
	let running = pane.commands.running.as_ref().map(|r| {
		let progress = match pane.progress() {
			Some((ProgressState::Set | ProgressState::Error | ProgressState::Paused, pct)) => {
				Some(pct.min(100))
			},
			_ => None,
		};
		(r.line.trim().to_owned(), pane.busy(), progress)
	});
	(running.is_some() || !done.is_empty()).then_some(State { running, done })
}

/// The status mark: a disc tinted by how it ended, its glyph, and the live
/// dot (shown while a command runs and works). One shape in every state.
fn mark(state: &State) -> El {
	let (class, glyph) = match (&state.running, state.done.first()) {
		(Some((_, busy, _)), _) => (if *busy { "live" } else { "rest" }, ""),
		(None, Some(d)) => {
			let end = End::of(d.status);
			(end.class(), end.path())
		},
		(None, None) => ("rest", ""),
	};
	El::svg(format!("wg-run-mark {class}"), 12.0, 12.0).kids([
		El::new(Tag::SvgElement(SvgElement::Circle), "wg-run-disc")
			.attr("cx", "6")
			.attr("cy", "6")
			.attr("r", "6"),
		El::new(Tag::SvgElement(SvgElement::Path), "wg-run-glyph").attr("d", glyph),
		El::new(Tag::SvgElement(SvgElement::Circle), "wg-run-dot")
			.attr("cx", "6")
			.attr("cy", "6")
			.attr("r", "2.75"),
	])
}

/// A failed or stopped command's exit code (empty, hidden, otherwise).
fn code(state: &State) -> El {
	let code = match (&state.running, state.done.first()) {
		(None, Some(d)) if d.status != 0 => d.status.to_string(),
		_ => String::new(),
	};
	let end = state.done.first().map_or(End::Ok, |d| End::of(d.status));
	El::span(format!("wg-run-code {}", end.class()))
		.class_if("none", code.is_empty())
		.text(code)
}

/// Command: the mark, the command line, the exit code, then how long it
/// took or, running, the progress it reports. `snap`: the line shows at once
/// (a command starting, another pane) rather than morphing.
fn command(state: &State, snap: bool) -> Vec<El> {
	let (line, took, progress) = match (&state.running, state.done.first()) {
		(Some((line, _, progress)), _) => (line.clone(), String::new(), *progress),
		(None, Some(d)) => (d.line.clone(), duration(d.took), None),
		(None, None) => (String::new(), String::new(), None),
	};
	let line = if line.is_empty() {
		tr!("widgets.skins_run.command_fallback").into_owned()
	} else {
		line
	};
	let pct = progress.unwrap_or(0);
	vec![
		mark(state),
		El::span("wg-run-say")
			.class_if("snap", snap)
			.class_if("now", state.running.is_some())
			.text(line),
		code(state),
		El::span("wg-run-took")
			.class_if("none", took.is_empty())
			.text(took),
		El::span("wg-run-prog")
			.class_if("none", progress.is_none())
			.kid(
				El::span("wg-run-pfill")
					.style(InlineStyle::new().with_var("--v", f32::from(pct) / 100.0)),
			),
	]
}

/// History: a strip of [`SLOTS`] bars, oldest first (the running command
/// last), then the newest duration.
fn history(state: &State) -> Vec<El> {
	// Newest first: the running command, then those that ended.
	let mut slots: Vec<(&'static str, f64)> = Vec::with_capacity(SLOTS);
	if state.running.is_some() {
		slots.push(("run", STRIP_H));
	}
	for d in &state.done {
		if slots.len() == SLOTS {
			break;
		}
		slots.push((End::of(d.status).class(), height(d.took)));
	}
	let bars = (0..SLOTS).map(|i| {
		// Slot `i` from the left; the newest sits on the right.
		let (class, h) = slots.get(SLOTS - 1 - i).copied().unwrap_or(("empty", 2.0));
		let x = f64::from(u8::try_from(i).unwrap_or(u8::MAX)) * BAR_STEP;
		El::new(Tag::SvgElement(SvgElement::Rect), format!("wg-run-bar {class}"))
			.attr("x", format!("{x}"))
			.attr("y", format!("{:.1}", STRIP_H - h))
			.attr("width", format!("{BAR_W}"))
			.attr("height", format!("{h:.1}"))
			.attr("rx", "1.5")
	});
	let took = match (&state.running, state.done.first()) {
		(Some(_), _) => String::new(),
		(None, Some(d)) => duration(d.took),
		(None, None) => String::new(),
	};
	vec![
		El::svg("wg-run-strip", STRIP_W, STRIP_H).kids(bars),
		El::span("wg-run-took")
			.class_if("none", took.is_empty())
			.text(took),
	]
}

/// Status: the mark and a failed command's exit code.
fn status(state: &State) -> Vec<El> {
	vec![mark(state), code(state)]
}

/// A History bar's height for a command that took `took`: 3 units for 10ms
/// or less up to the strip's height at ten minutes, on a log scale.
fn height(took: Duration) -> f64 {
	let ms = (took.as_secs_f64() * 1_000.0).max(10.0);
	let share = ((ms.log10() - 1.0) / (600_000f64.log10() - 1.0)).clamp(0.0, 1.0);
	share.mul_add(STRIP_H - 3.0, 3.0)
}

/// The tooltip: what runs or how the last command ended, then the commands
/// before it.
fn title(state: &State) -> String {
	let mut lines = Vec::with_capacity(SLOTS + 1);
	match &state.running {
		Some((line, busy, progress)) => {
			let what = if line.is_empty() {
				tr!("widgets.skins_run.a_command")
			} else {
				std::borrow::Cow::Borrowed(line.as_str())
			};
			let how = match (progress, busy) {
				(Some(pct), _) => {
					tr!("widgets.skins_run.runs_done", pct = stencil_i18n::Arg::display(&pct))
				},
				(None, true) => tr!("widgets.skins_run.runs").into_owned(),
				(None, false) => tr!("widgets.skins_run.runs_waiting").into_owned(),
			};
			lines.push(format!("{what} {how}"));
		},
		None => {
			if let Some(d) = state.done.first() {
				lines.push(done_line(d));
			}
		},
	}
	let skip = usize::from(state.running.is_none());
	let earlier: Vec<String> = state.done.iter().skip(skip).map(done_line).collect();
	if !earlier.is_empty() {
		lines.push(String::from(tr!("widgets.skins_run.before")));
		lines.extend(earlier);
	}
	lines.join("\n")
}

/// A finished command as the tooltip says it: `make test failed (exit 2)
/// after 1.2s`.
fn done_line(d: &Done) -> String {
	let what = if d.line.is_empty() {
		tr!("widgets.skins_run.a_command")
	} else {
		std::borrow::Cow::Borrowed(d.line.as_str())
	};
	let end = End::of(d.status);
	let code = if d.status == 0 {
		String::new()
	} else {
		tr!("widgets.skins_run.exit", value = stencil_i18n::Arg::display(&d.status))
	};
	tr!(
		"widgets.skins_run.after",
		what = stencil_i18n::Arg::display(&what),
		value1 = stencil_i18n::Arg::display(&(end.word())),
		code = stencil_i18n::Arg::display(&code),
		value2 = stencil_i18n::Arg::display(&(duration(d.took))),
	)
}
