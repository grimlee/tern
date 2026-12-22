//! A job's log as a run page shows it under each open step: the lines `gh
//! run view --log --job` printed for the step, numbered, timestamps hidden
//! until asked for, ANSI colors in the theme's terminal palette, GitHub's
//! workflow commands drawn as what they mean (`##[group]` … `##[endgroup]`
//! fold into a titled group, `##[error]` and `##[warning]` lines stand out,
//! `[command]` lines are dim) and matches of the page's find marked.
//!
//! Logs run to hundreds of thousands of lines: each is shaped once when its
//! answer lands ([`Text`]) and a step draws through a `<VirtualList>`, which
//! mounts only the lines near the viewport.

use std::{borrow::Cow, ops::Range, rc::Rc, sync::Arc};

use stencil_i18n::tr;
use stencil_notebook::ansi::{self, Color};
use stencil_ui::{Document, Event, ItemSelection, NodeId, ui};
use tern_icons::Icon;

use crate::github::{
	model::JobLog,
	query::{Answer, Data},
};

/// What a log line is, by the workflow command it starts with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
	/// Program output.
	Plain,
	/// `##[group]Title`: opens a group, folded until opened.
	Group,
	/// `##[endgroup]`: closes one; never drawn.
	End,
	/// `##[error]`.
	Error,
	/// `##[warning]`.
	Warning,
	/// `##[notice]`.
	Notice,
	/// `##[debug]`.
	Debug,
	/// `[command]` or `##[command]`: a command the step ran.
	Command,
}

/// One line's shape: what it is and where its parts lie in the raw line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Line {
	/// What it is.
	pub kind:  Kind,
	/// The timestamp's byte length (0: none).
	pub stamp: u8,
	/// Where its text starts, past the timestamp and the command.
	pub text:  u32,
	/// A group's end: the index of the line that closes it (its
	/// `##[endgroup]`, the next group or the step's end); else 0.
	pub end:   u32,
}

/// The workflow commands a line may start with, and what each makes it.
const COMMANDS: [(&str, Kind); 8] = [
	("##[group]", Kind::Group),
	("##[endgroup]", Kind::End),
	("##[error]", Kind::Error),
	("##[warning]", Kind::Warning),
	("##[notice]", Kind::Notice),
	("##[debug]", Kind::Debug),
	("##[command]", Kind::Command),
	("[command]", Kind::Command),
];

/// The shape of raw log line `raw` (`2026-09-27T11:41:19.0003008Z text`):
/// its timestamp, the workflow command it starts with, where its text
/// starts.
pub(super) fn classify(raw: &str) -> Line {
	let stamp = stamp_len(raw);
	let mut at = if stamp > 0 {
		(stamp + 1).min(raw.len())
	} else {
		0
	};
	let mut kind = Kind::Plain;
	if let Some((marker, k)) = COMMANDS.iter().find(|(m, _)| raw[at..].starts_with(m)) {
		kind = *k;
		at += marker.len();
	}
	Line {
		kind,
		stamp: u8::try_from(stamp).unwrap_or_default(),
		text: u32::try_from(at).unwrap_or(u32::MAX),
		end: 0,
	}
}

/// The byte length of the ISO 8601 timestamp `raw` starts with
/// (`2026-09-27T11:41:19.0003008Z`), 0 when it starts with none.
fn stamp_len(raw: &str) -> usize {
	let token = raw.split(' ').next().unwrap_or_default();
	let b = token.as_bytes();
	let shaped = (20..=34).contains(&b.len())
		&& b[..4].iter().all(u8::is_ascii_digit)
		&& b[4] == b'-'
		&& b[10] == b'T'
		&& b.last() == Some(&b'Z');
	if shaped { b.len() } else { 0 }
}

/// Every line of a step's part shaped, each group's end found: a group
/// runs to its `##[endgroup]`, or to the next group (GitHub's groups do not
/// nest), or to the step's end.
pub(super) fn shape(lines: &[String]) -> Vec<Line> {
	let mut out: Vec<Line> = lines.iter().map(|l| classify(l)).collect();
	let mut open: Option<usize> = None;
	let total = u32::try_from(out.len()).unwrap_or(u32::MAX);
	for i in 0..out.len() {
		let here = u32::try_from(i).unwrap_or(u32::MAX);
		match out[i].kind {
			Kind::Group => {
				if let Some(g) = open.replace(i) {
					out[g].end = here;
				}
			},
			Kind::End => {
				if let Some(g) = open.take() {
					out[g].end = here;
				}
			},
			_ => {},
		}
	}
	if let Some(g) = open {
		out[g].end = total;
	}
	out
}

/// The lines a step's log draws, in order: every line but `##[endgroup]`s
/// and the inside of groups `open` says are folded.
pub(super) fn rows(lines: &[Line], open: impl Fn(u32) -> bool) -> Vec<u32> {
	let mut out = Vec::with_capacity(lines.len());
	let mut i = 0usize;
	while i < lines.len() {
		let here = u32::try_from(i).unwrap_or(u32::MAX);
		let line = lines[i];
		match line.kind {
			Kind::End => i += 1,
			Kind::Group => {
				out.push(here);
				i = if open(here) {
					i + 1
				} else {
					(line.end as usize).max(i + 1)
				};
			},
			_ => {
				out.push(here);
				i += 1;
			},
		}
	}
	out
}

/// The group line `line` is inside, by its title's line.
pub(super) fn group_of(lines: &[Line], line: u32) -> Option<u32> {
	let (g, shape) = lines
		.get(..line as usize)?
		.iter()
		.enumerate()
		.rev()
		.find(|(_, l)| matches!(l.kind, Kind::Group | Kind::End))?;
	(shape.kind == Kind::Group && shape.end > line).then(|| u32::try_from(g).unwrap_or_default())
}

/// `text` with the escapes `gh` spelled out (`^[[31m`: it prints ESC as
/// `^[`) made escapes again, for the ANSI parser.
fn unescape(text: &str) -> Cow<'_, str> {
	if !text.contains("^[[") {
		return Cow::Borrowed(text);
	}
	let mut out = String::with_capacity(text.len());
	let mut rest = text;
	while let Some(at) = rest.find("^[[") {
		let after = rest.as_bytes().get(at + 3).copied();
		out.push_str(&rest[..at]);
		// Only a control sequence's start: `^[[:alpha:]` stays text.
		if after.is_some_and(|b| b.is_ascii_digit() || matches!(b, b';' | b'm' | b'K' | b'?')) {
			out.push('\x1b');
		} else {
			out.push_str("^[");
		}
		rest = &rest[at + 2..];
	}
	out.push_str(rest);
	Cow::Owned(out)
}

/// Which of a log's step parts each of a job's steps shows: the first
/// unclaimed part of its exact name, else the next unclaimed part after the
/// previous step's (`gh` may name parts other than the steps).
pub(super) fn match_steps(steps: &[&str], parts: &[&str]) -> Vec<Option<usize>> {
	let mut claimed = vec![false; parts.len()];
	let mut found: Vec<Option<usize>> = steps
		.iter()
		.map(|step| {
			let at = (0..parts.len()).find(|&p| !claimed[p] && parts[p] == *step)?;
			claimed[at] = true;
			Some(at)
		})
		.collect();
	let mut next = 0;
	for slot in &mut found {
		match *slot {
			Some(at) => next = at + 1,
			None if next < parts.len() && !claimed[next] => {
				claimed[next] = true;
				*slot = Some(next);
				next += 1;
			},
			None => {},
		}
	}
	found
}

/// A job's log shaped for drawing: the answer it reads, kept alive, and
/// each step part's line shapes.
pub(super) struct Text {
	/// The answer (a [`Data::Log`]).
	data:      Arc<Data>,
	/// Each part's line shapes, by part.
	pub parts: Vec<Vec<Line>>,
	/// Tells this shaping from the one before (rows re-draw when it moves).
	pub era:   u64,
}

impl Text {
	/// Shapes the log in `data`, the `era`th shaping of the page.
	pub(super) fn new(data: Arc<Data>, era: u64) -> Option<Self> {
		let parts = JobLog::of(&data)?
			.steps
			.iter()
			.map(|s| shape(&s.lines))
			.collect();
		Some(Self { data, parts, era })
	}

	/// Whether it shapes the answer `data`.
	pub(super) fn reads(&self, data: &Arc<Data>) -> bool {
		Arc::ptr_eq(&self.data, data)
	}

	/// The log.
	pub(super) fn log(&self) -> &JobLog {
		JobLog::of(&self.data).expect("a log answer")
	}

	/// Part `part`'s line `line`, raw.
	pub(super) fn raw(&self, part: usize, line: usize) -> &str {
		self
			.log()
			.steps
			.get(part)
			.and_then(|s| s.lines.get(line))
			.map_or("", String::as_str)
	}

	/// Part `part`'s line `line`'s text, its timestamp and command cut off.
	pub(super) fn text(&self, part: usize, line: usize) -> &str {
		let raw = self.raw(part, line);
		let at = self.parts[part].get(line).map_or(0, |l| l.text as usize);
		raw.get(at..).unwrap_or_default()
	}

	/// Part `part`'s line `line`'s time of day (`11:41:19`), empty without
	/// a timestamp.
	pub(super) fn time(&self, part: usize, line: usize) -> &str {
		let len = self.parts[part]
			.get(line)
			.map_or(0, |l| usize::from(l.stamp));
		if len < 19 {
			return "";
		}
		self.raw(part, line).get(11..19).unwrap_or_default()
	}
}

/// What an open step's log area shows.
pub(super) enum Body {
	/// The job still runs: no log yet.
	Later,
	/// The log is being read.
	Loading,
	/// Reading it failed: `gh`'s message.
	Failed(String),
	/// The log has no part for this step.
	Empty,
	/// Its lines.
	Lines(Lines),
}

/// One step's lines as its log area draws them.
pub(super) struct Lines {
	/// The job's shaped log.
	pub text:   Rc<Text>,
	/// The step's part of it.
	pub part:   usize,
	/// The lines drawn ([`rows`]).
	pub rows:   Rc<Vec<u32>>,
	/// The groups opened, by their line.
	pub open:   Rc<Vec<u32>>,
	/// What the page's find looks for (lowercase; empty: nothing).
	pub find:   Rc<str>,
	/// The line the find is at, when in this part.
	pub at:     Option<u32>,
	/// Moves whenever any of the above does.
	pub rev:    u64,
	/// Folds or opens the group at a line.
	pub toggle: Toggle,
}

/// Folds or opens the group at a line of a document.
pub(super) type Toggle = Rc<dyn Fn(&mut Document, u32)>;

/// Draws `body` into `parent`; returns its root.
pub(super) fn body(
	doc: &mut Document,
	parent: NodeId,
	body: Body,
	retry: Rc<dyn Fn(&mut Document)>,
) -> NodeId {
	match body {
		Body::Later => ui!(retain doc, parent =>
			<div class="ghr-log-note"><i:clock/><span>{tr!("github_run.logs_later")}</span></div>
		),
		Body::Empty => ui!(retain doc, parent =>
			<div class="ghr-log-note"><span>{tr!("github_run.no_output")}</span></div>
		),
		Body::Loading => ui!(retain doc, parent =>
			<div class="ghr-log-skel" aria-busy="true" aria-label={tr!("github_run.reading_log")}>
				for (i, w) in SKELETON.iter().enumerate(), key = i {
					<div class="ghr-skel-ln"><span class="bar" style:--w={*w}/></div>
				}
			</div>
		),
		Body::Failed(why) => ui!(retain doc, parent =>
			<div class="ghr-log-fail" role="alert">
				<div class="ghr-log-fail-t">{tr!("github_run.log_failed")}</div>
				<pre class="ghr-err" class:gone={why.is_empty()}>{why}</pre>
				<button class="btn sm" type="button"
					on:click={move |doc: &mut Document, _: &mut Event| retry(doc)}>{tr!("github_run.retry")}</button>
			</div>
		),
		Body::Lines(lines) => draw(doc, parent, lines),
	}
}

/// The widths of a loading log's placeholder lines.
const SKELETON: [&str; 5] = ["64%", "48%", "71%", "39%", "56%"];

/// Draws a step's lines as a virtual list into `parent`.
fn draw(doc: &mut Document, parent: NodeId, lines: Lines) -> NodeId {
	let Lines { text, part, rows, open, find, at, rev, toggle } = lines;
	let shapes = Rc::clone(&text);
	let era = text.era;
	let marked = Rc::clone(&find);
	let nw = format!("{}ch", text.parts[part].len().to_string().len());
	ui!(retain doc, parent =>
		<div class="ghr-log" data-part={part.to_string()} style:--nw={nw.as_str()} memo={(era, rev)}>
			<VirtualList class="ghr-lines" selection={ItemSelection::Mount}
				rows={rows.iter().map(|&l| (u64::from(l), stamp(era, l, &open, &shapes, part, &marked, at)))}
				estimate={|_, _| LINE_PX}>
				|_index, key| match row(&text, part, key, &open, &find, at) {
					Row::Group { n, open: on, time, spans } => <div class="ghr-ln grp" class:open={on}
						role="button" aria-expanded={if on { "true" } else { "false" }}
						on:click={{
							let toggle = Rc::clone(&toggle);
							let line = u32::try_from(key).unwrap_or_default();
							move |doc: &mut Document, _: &mut Event| toggle(doc, line)
						}}>
						<span class="ghr-no">{n}</span>
						<span class="ghr-ts">{time}</span>
						<span class="ghr-tx"><span class="ghr-gchev" aria-hidden="true"><i:chev-r/></span>
							for (k, s) in spans.into_iter().enumerate(), key = k {
								<span class={s.class} style:--fg={s.fg}>{s.text}</span>
							}
						</span>
					</div>,
					Row::Line { n, class, time, prefix, spans } => <div class={class}>
						<span class="ghr-no">{n}</span>
						<span class="ghr-ts">{time}</span>
						<span class="ghr-tx">
							if let Some(p) = prefix {
								<span class="ghr-lvl">{p}</span>
							}
							for (k, s) in spans.into_iter().enumerate(), key = k {
								<span class={s.class} style:--fg={s.fg}>{s.text}</span>
							}
						</span>
					</div>,
				}
			</VirtualList>
		</div>
	)
}

/// A log line's estimated height (px) before it is measured: one line.
const LINE_PX: f32 = 18.0;

/// A line row's stamp: what it shows that may change while its key stays
/// (a new log, its group opening, a find mark on it).
fn stamp(
	era: u64,
	line: u32,
	open: &[u32],
	text: &Text,
	part: usize,
	find: &str,
	at: Option<u32>,
) -> u64 {
	let group = text.parts[part]
		.get(line as usize)
		.is_some_and(|l| l.kind == Kind::Group)
		&& open.contains(&line);
	let hit = contains(text.text(part, line as usize), find).then_some(find);
	if !group && hit.is_none() && at != Some(line) {
		return era;
	}
	stencil_hash::hash((era, group, hit, at == Some(line)))
}

/// Whether `text` holds `find` (lowercase), its ANSI escapes ignored.
pub(super) fn contains(text: &str, find: &str) -> bool {
	if find.is_empty() {
		return false;
	}
	let text = unescape(text);
	if text.contains('\x1b') {
		!matches(&ansi::strip(&text), find).is_empty()
	} else {
		!matches(&text, find).is_empty()
	}
}

/// One drawn piece of a line's text.
struct Piece {
	/// Its classes: SGR attributes (`b`, `d`, `i`, `u`), `hit`, `cur`.
	class: String,
	/// Its ANSI color, as CSS.
	fg:    Option<&'static str>,
	/// The text.
	text:  String,
}

/// A row of the list, made from its line.
enum Row {
	/// A group's title.
	Group {
		/// Its line's number.
		n:     u32,
		/// Whether it is open.
		open:  bool,
		/// Its time of day.
		time:  String,
		/// Its title.
		spans: Vec<Piece>,
	},
	/// Any other line.
	Line {
		/// Its line's number.
		n:      u32,
		/// The row's classes.
		class:  &'static str,
		/// Its time of day.
		time:   String,
		/// What a command line starts with (`Error:`).
		prefix: Option<String>,
		/// Its text.
		spans:  Vec<Piece>,
	},
}

/// Line `key` of `part` as a row.
fn row(text: &Text, part: usize, key: u64, open: &[u32], find: &str, at: Option<u32>) -> Row {
	let line = usize::try_from(key).unwrap_or_default();
	let here = u32::try_from(key).unwrap_or_default();
	let kind = text.parts[part].get(line).map_or(Kind::Plain, |l| l.kind);
	let n = here + 1;
	let time = text.time(part, line).to_owned();
	let spans = pieces(text.text(part, line), find, at == Some(here));
	let (class, prefix) = match kind {
		Kind::Group => return Row::Group { n, open: open.contains(&here), time, spans },
		Kind::Error => ("ghr-ln err", Some(tr!("github_run.log.error"))),
		Kind::Warning => ("ghr-ln warn", Some(tr!("github_run.log.warning"))),
		Kind::Notice => ("ghr-ln note", Some(tr!("github_run.log.notice"))),
		Kind::Debug => ("ghr-ln dbg", Some(tr!("github_run.log.debug"))),
		Kind::Command => ("ghr-ln cmd", None),
		Kind::Plain | Kind::End => ("ghr-ln", None),
	};
	Row::Line { n, class, time, prefix: prefix.map(|p| p.into_owned()), spans }
}

/// The 16 ANSI colors, from the theme's terminal palette.
const PALETTE: [&str; 16] = [
	"var(--ansi0)",
	"var(--ansi1)",
	"var(--ansi2)",
	"var(--ansi3)",
	"var(--ansi4)",
	"var(--ansi5)",
	"var(--ansi6)",
	"var(--ansi7)",
	"var(--ansi8)",
	"var(--ansi9)",
	"var(--ansi10)",
	"var(--ansi11)",
	"var(--ansi12)",
	"var(--ansi13)",
	"var(--ansi14)",
	"var(--ansi15)",
];

/// `raw`'s styled runs as pieces, `find`'s matches split out as `hit`s
/// (`cur` too when the find is at this line).
fn pieces(raw: &str, find: &str, current: bool) -> Vec<Piece> {
	let spans = ansi::parse(&unescape(raw));
	let plain: String = spans.iter().map(|s| s.text.as_str()).collect();
	let hits = matches(&plain, find);
	let mut out = Vec::with_capacity(spans.len() + hits.len() * 2);
	let mut start = 0;
	for span in &spans {
		let end = start + span.text.len();
		let mut class = String::new();
		for (on, c) in [
			(span.style.bold, "b "),
			(span.style.dim, "d "),
			(span.style.italic, "i "),
			(span.style.underline, "u "),
		] {
			if on {
				class.push_str(c);
			}
		}
		let fg = match span.style.fg {
			Some(Color::Indexed(i)) => PALETTE.get(usize::from(i)).copied(),
			_ => None,
		};
		let mut at = start;
		for hit in hits.iter().filter(|h| h.start < end && h.end > start) {
			let (a, b) = (hit.start.max(start), hit.end.min(end));
			if a > at {
				out.push(Piece {
					class: class.trim_end().to_owned(),
					fg,
					text: plain[at..a].to_owned(),
				});
			}
			let mark = if current { "hit cur" } else { "hit" };
			out.push(Piece { class: format!("{class}{mark}"), fg, text: plain[a..b].to_owned() });
			at = b;
		}
		if at < end {
			out.push(Piece {
				class: class.trim_end().to_owned(),
				fg,
				text: plain[at..end].to_owned(),
			});
		}
		start = end;
	}
	out
}

/// Where `find` (lowercase) occurs in `text`, case ignored, as byte ranges
/// of `text`.
fn matches(text: &str, find: &str) -> Vec<Range<usize>> {
	if find.is_empty() {
		return Vec::new();
	}
	// Lowercasing keeps byte offsets only for ASCII; other text matches as
	// written.
	if text.is_ascii() {
		let hay = text.to_ascii_lowercase();
		hay.match_indices(find)
			.map(|(at, m)| at..at + m.len())
			.collect()
	} else {
		text
			.match_indices(find)
			.map(|(at, m)| at..at + m.len())
			.collect()
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn shaped(lines: &[&str]) -> Vec<Line> {
		shape(&lines.iter().map(|l| (*l).to_owned()).collect::<Vec<_>>())
	}

	#[test]
	fn lines_read_as_github_draws_them() {
		let l =
			classify("2026-09-27T11:52:36.8925168Z ##[error]Process completed with exit code 100.");
		assert_eq!((l.kind, l.stamp), (Kind::Error, 28));
		let raw = "2026-09-27T11:52:36.8925168Z ##[error]Process completed with exit code 100.";
		assert_eq!(&raw[l.text as usize..], "Process completed with exit code 100.");
		assert_eq!(
			classify("2026-09-27T11:41:21.2033692Z [command]/usr/bin/git version").kind,
			Kind::Command
		);
		let bare = classify("##[group]Run cargo test");
		assert_eq!((bare.kind, bare.stamp, bare.text), (Kind::Group, 0, 9));
		// A line that merely mentions a command stays plain.
		assert_eq!(classify("2026-09-27T11:41:21.2Z echo ##[error]").kind, Kind::Plain);
	}

	#[test]
	fn groups_fold_to_their_titles() {
		let lines = shaped(&[
			"##[group]Run cargo test",
			"shell: bash",
			"##[endgroup]",
			"running 1 test",
			"##[group]Unclosed",
			"inside",
			"##[group]Next",
			"last",
		]);
		assert_eq!((lines[0].end, lines[4].end, lines[6].end), (2, 6, 8));
		assert_eq!(rows(&lines, |_| false), [0, 3, 4, 6]);
		assert_eq!(rows(&lines, |g| g == 0), [0, 1, 3, 4, 6]);
		assert_eq!(rows(&lines, |_| true), [0, 1, 3, 4, 5, 6, 7]);
	}

	#[test]
	fn steps_find_their_part_by_name_then_in_order() {
		let steps = [
			"Set up job",
			"Run actions/checkout@v4",
			"Test",
			"Post Run actions/checkout@v4",
			"Complete job",
		];
		let named = [
			"Set up job",
			"Run actions/checkout@v4",
			"Test",
			"Post Run actions/checkout@v4",
			"Complete job",
		];
		assert_eq!(match_steps(&steps, &named), [Some(0), Some(1), Some(2), Some(3), Some(4)]);
		// gh named a part other than its step: it goes to the step in its place.
		let renamed = [
			"Set up job",
			"Run actions/checkout@v4",
			"UNKNOWN STEP",
			"Post Run actions/checkout@v4",
			"Complete job",
		];
		assert_eq!(match_steps(&steps, &renamed), [Some(0), Some(1), Some(2), Some(3), Some(4)]);
		// A step that wrote nothing gets no part.
		let fewer = ["Set up job", "Test", "Complete job"];
		assert_eq!(match_steps(&steps, &fewer), [Some(0), None, Some(1), None, Some(2)]);
	}

	#[test]
	fn finds_split_styled_runs() {
		let found = pieces("\x1b[32;1m  PASS\x1b[0m icons::tests::viewbox", "pass ic", false);
		let texts: Vec<(&str, &str)> = found
			.iter()
			.map(|p| (p.text.as_str(), p.class.as_str()))
			.collect();
		assert_eq!(texts, [
			("  ", "b"),
			("PASS", "b hit"),
			(" ic", "hit"),
			("ons::tests::viewbox", "")
		]);
		assert_eq!(found[1].fg, Some("var(--ansi2)"));
		assert!(contains("\x1b[31mFAIL\x1b[0m [0.1s]", "fail ["));
	}

	#[test]
	fn spelled_out_escapes_style_but_brackets_stay() {
		let found = pieces("^[[1m^[[33mwarning^[[0m: grep ^[[:alpha:]]", "", false);
		let texts: Vec<&str> = found.iter().map(|p| p.text.as_str()).collect();
		assert_eq!(texts, ["warning", ": grep ^[[:alpha:]]"]);
		assert_eq!((found[0].class.as_str(), found[0].fg), ("b", Some("var(--ansi3)")));
	}

	#[test]
	fn a_line_knows_its_group() {
		let lines = shaped(&["##[group]A", "a", "##[endgroup]", "b", "##[group]C", "c"]);
		assert_eq!(
			(group_of(&lines, 1), group_of(&lines, 3), group_of(&lines, 5)),
			(Some(0), None, Some(4))
		);
		assert_eq!(group_of(&lines, 0), None);
	}
}
