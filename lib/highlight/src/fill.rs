//! Background highlighting for mounted code lines. [`Fill`] retains the
//! visible spans across edits and remounts; [`fill`] is the one-shot form.
//! [`settle`] lets offscreen captures wait for pending spans to land, and
//! native [`refresh`] re-highlights live fills and trackers after a grammar
//! set swap.

#[cfg(native)]
use std::rc::Weak;
use std::{cell::RefCell, ops::Range, rc::Rc, sync::Arc};

use stencil_ui::{Document, NodeId, Tag};

use super::{Grammar, Job, Spans, Token};
#[cfg(native)]
use super::{job, syntax::generation, tracker};

/// The text a [`Fill`] highlights and the elements drawing it. Whole lines
/// with an element each convert into one.
#[derive(Clone, Debug, Default)]
pub struct Excerpt {
	/// Its lines.
	pub lines:  Vec<String>,
	/// The lines the text breaks off before, ascending: each lexes from
	/// scratch, as a diff's hunks do.
	pub breaks: Vec<usize>,
	/// The elements drawing its lines: a line may have several, or none.
	pub parts:  Vec<Part>,
}

/// An element drawing part of one line of an [`Excerpt`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
	/// The element; its children are the drawn text alone.
	pub node:  NodeId,
	/// The line's index in [`Excerpt::lines`].
	pub line:  usize,
	/// The bytes of the line it draws.
	pub range: Range<usize>,
}

impl From<Vec<(NodeId, String)>> for Excerpt {
	fn from(lines: Vec<(NodeId, String)>) -> Self {
		let (parts, lines) = lines
			.into_iter()
			.enumerate()
			.map(|(line, (node, text))| (Part { node, line, range: 0..text.len() }, text))
			.unzip();
		Self { lines, breaks: Vec::new(), parts }
	}
}

/// Retained highlighting for a code block whose text or mounted rows change.
/// Unchanged text keeps its colors while new spans are computed off-thread.
#[derive(Default)]
pub struct Fill {
	state: Rc<RefCell<State>>,
}

impl Fill {
	/// Highlights `text`, restoring cached colors immediately. Each element
	/// already shows its plain text; removed ones are skipped. Changing the
	/// grammar discards the cache.
	pub fn set(&mut self, doc: &mut Document, grammar: Grammar, text: impl Into<Excerpt>) {
		let Excerpt { lines, breaks, mut parts } = text.into();
		// Spans land line by line.
		parts.sort_by_key(|part| part.line);
		let mut state = self.state.borrow_mut();
		let s = &mut *state;
		let same_grammar = s.grammar.as_ref() == Some(&grammar);
		let changed = !same_grammar || *s.lines != *lines || s.breaks != breaks;
		if changed {
			s.job = None;
			s.finished = false;
			if !same_grammar {
				s.spans.clear();
			}
			s.spans.resize_with(lines.len(), Vec::new);
			for (i, (spans, text)) in s.spans.iter_mut().zip(&lines).enumerate() {
				let old = s.lines.get(i);
				if old == Some(text) {
					continue;
				}
				// Only the unchanged prefix has meaningful old byte ranges.
				let prefix = old.map_or(0, |old| {
					old.chars()
						.zip(text.chars())
						.take_while(|(a, b)| a == b)
						.map(|(ch, _)| ch.len_utf8())
						.sum()
				});
				spans.retain(|(_, range)| range.end <= prefix);
			}
		}
		for (i, part) in parts.iter().enumerate() {
			let text = &lines[part.line];
			let same_text = !changed || s.lines.get(part.line) == Some(text);
			if !same_grammar || !same_text || s.parts.get(i) != Some(part) {
				apply(doc, part, text, &s.spans[part.line]);
			}
		}
		s.parts = parts;
		if changed {
			s.lines = lines.into();
			s.breaks = breaks;
			s.grammar = Some(grammar.clone());
		}
		if s.job.is_none() && !s.finished && !s.lines.is_empty() {
			start(doc, &self.state, s, grammar);
		}
	}
}

/// Starts the job highlighting `s`'s lines with `grammar` (`state` is `s`'s
/// cell), replacing any job running; their colors stay until new ones land.
fn start(doc: &mut Document, state: &Rc<RefCell<State>>, s: &mut State, grammar: Grammar) {
	#[cfg(native)]
	{
		s.generation = generation();
		if !s.listed {
			s.listed = true;
			FILLS.with_borrow_mut(|fills| {
				fills.retain(|f| f.strong_count() > 0);
				fills.push(Rc::downgrade(state));
			});
		}
	}
	let job = Job::start(grammar, stencil_thread::Wake::Noop);
	let mut at = 0;
	for &line in &s.breaks {
		job.push_range(0, Arc::clone(&s.lines), at..line);
		job.reset(0);
		at = line;
	}
	job.push_range(0, Arc::clone(&s.lines), at..s.lines.len());
	s.job = Some(job);
	s.finished = false;
	s.next = 0;
	s.epoch = s.epoch.wrapping_add(1);
	schedule(doc, Rc::clone(state), s.epoch);
}

#[cfg(native)]
thread_local! {
	/// The fills that started a job on this thread, for [`refresh`].
	static FILLS: RefCell<Vec<Weak<RefCell<State>>>> = const { RefCell::new(Vec::new()) };
}

/// Re-highlights this thread's live [`super::Tracker`]s and [`Fill`]s
/// whose grammar resolved against an older grammar set.
///
/// A set is older than the current one when [`super::user_syntaxes`]
/// swapped another in since: each re-resolves its [`Grammar`] against the
/// current set and lexes again, keeping its current spans until the
/// replacements land (no flash, as [`super::Tracker::set_grammar`] does).
/// Ones already on the current set are untouched. Call on the UI thread
/// after [`super::generation`] moved. Jobs a view runs directly ([`Job`])
/// keep their spans until the view's next job.
#[cfg(native)]
pub fn refresh(doc: &mut Document) {
	let _span = tracing::debug_span!("refresh_highlights").entered();
	tracker::refresh();
	let now = generation();
	let fills: Vec<Rc<RefCell<State>>> = FILLS.with_borrow_mut(|fills| {
		fills.retain(|f| f.strong_count() > 0);
		fills.iter().filter_map(Weak::upgrade).collect()
	});
	for state in fills {
		let mut s = state.borrow_mut();
		if s.generation == now || s.lines.is_empty() {
			continue;
		}
		if let Some(grammar) = s.grammar.clone() {
			start(doc, &state, &mut s, grammar);
		}
	}
}

/// Highlights mounted plain `lines` in the background (one-shot [`Fill`]).
/// Lines share parser state, so multiline constructs color correctly.
/// Removed elements are skipped.
///
/// # Example
/// ```ignore
/// let line = ui!(retain doc, pre => <code>{text.clone()}</code>);
/// highlight::fill(doc, Grammar::Path(path), vec![(line, text)]);
/// ```
pub fn fill(doc: &mut Document, grammar: Grammar, lines: Vec<(NodeId, String)>) {
	Fill::default().set(doc, grammar, lines);
}

/// Waits for this thread's highlight jobs; whether owners still need to
/// apply spans. Run the document's due callbacks once when this is `true`.
#[cfg(native)]
pub fn settle() -> bool {
	job::wait_all()
}

/// Browser work is driven by animation frames, not blocking captures.
#[cfg(wasm)]
pub const fn settle() -> bool {
	false
}

/// Waits until this thread's trackers have their viewport's lines exact.
///
/// Whether a view still has to pull them ([`Tracker`](super::Tracker)s). The
/// views sync in their frame: tick and update the document, then call again
/// until this is `false` (a sync can ask for lines the worker passed
/// unpublished).
#[cfg(native)]
pub fn settle_trackers() -> bool {
	super::tracker::settle()
}

/// Browser work is driven by animation frames, not blocking captures.
#[cfg(wasm)]
pub const fn settle_trackers() -> bool {
	false
}

/// Current source, its cached colors and the job replacing them.
#[derive(Default)]
struct State {
	grammar:    Option<Grammar>,
	/// The elements drawing `lines`, in line order.
	parts:      Vec<Part>,
	lines:      Arc<[String]>,
	/// The lines the lexer starts over before.
	breaks:     Vec<usize>,
	spans:      Vec<Spans>,
	job:        Option<Job>,
	next:       usize,
	epoch:      u64,
	finished:   bool,
	/// The grammar set [`generation`] when the last job started.
	#[cfg(native)]
	generation: u64,
	/// Registered for [`refresh`].
	#[cfg(native)]
	listed:     bool,
}

/// Polls only the generation this callback was scheduled for.
fn schedule(doc: &mut Document, state: Rc<RefCell<State>>, epoch: u64) {
	let owner = doc.root();
	doc.after_for(owner, 0.0, move |doc: &mut Document| {
		if step(doc, &mut state.borrow_mut(), epoch) {
			schedule(doc, state, epoch);
		}
	});
}

/// Applies new colors without repainting unchanged spans; drops finished
/// jobs and jobs whose targets disappeared.
fn step(doc: &mut Document, s: &mut State, epoch: u64) -> bool {
	if s.epoch != epoch {
		return false;
	}
	let Some(job) = s.job.as_mut() else {
		return false;
	};
	let _span = tracing::trace_span!("fill_step", lines = s.lines.len()).entered();
	// Read before syncing: batches published before a `false` are pulled.
	let pending = job.pending();
	job.sync();
	let mut at = s.parts.partition_point(|part| part.line < s.next);
	while let Some(spans) = job.spans(0, s.next) {
		let changed = s.spans[s.next] != *spans;
		while let Some(part) = s.parts.get(at).filter(|part| part.line == s.next) {
			if changed {
				apply(doc, part, &s.lines[s.next], spans);
			}
			at += 1;
		}
		if changed {
			s.spans[s.next].clone_from(spans);
		}
		s.next += 1;
	}
	s.finished = !pending || s.next == s.lines.len();
	if s.finished || !s.parts[at..].iter().any(|part| doc.contains(part.node)) {
		s.job = None;
		return false;
	}
	true
}

/// Replaces `part`'s text with plain and token runs of its `line`, including
/// a return to plain text when a grammar or an earlier line changed its
/// syntax context.
///
/// The runs reconcile by position and token class: an unchanged run keeps its
/// text node or `<span>`, a run whose text changed is patched in place, and
/// one that appears, disappears or changes class is (re)mounted. The plain
/// text a node was mounted with before its first reconciliation is dropped,
/// so no child of the line outlives the runs.
fn apply(doc: &mut Document, part: &Part, line: &str, spans: &Spans) {
	let node = part.node;
	if !doc.contains(node) {
		return;
	}
	let mut count = 0;
	let rows = runs(line, part.range.clone(), spans).map(|run| {
		let key = RunKey(count, run.token());
		count += 1;
		(node, key, run)
	});
	doc.reconcile_children(
		node,
		rows,
		|doc, _, _, run| run.mount(doc),
		|doc, child, _, run| run.patch(doc, child),
	);
	// Managed runs precede any unkeyed text the line was mounted with.
	// Leave generated ::before and ::after content alone.
	let end = doc.patch_cursor(node) + count;
	while let Some(&child) = doc.children(node).get(end)
		&& doc.node(child).pseudo.is_none()
	{
		doc.remove(child);
	}
}

/// The child runs of bytes `drawn` of `line`, in order: the plain text
/// between tokens and each token's run over its byte range, cut to `drawn`.
fn runs<'a>(line: &'a str, drawn: Range<usize>, spans: &Spans) -> impl Iterator<Item = Run<'a>> {
	let first = spans.partition_point(|(_, range)| range.end <= drawn.start);
	let mut spans = spans[first..]
		.iter()
		.take_while(move |(_, range)| range.start < drawn.end)
		.peekable();
	let mut at = drawn.start;
	std::iter::from_fn(move || {
		let start = spans
			.peek()
			.map_or(drawn.end, |(_, range)| range.start.max(drawn.start));
		if at < start {
			let plain = &line[at..start];
			at = start;
			return Some(Run::Plain(plain));
		}
		let (token, range) = spans.next()?;
		at = range.end.min(drawn.end);
		Some(Run::Token(*token, &line[start..at]))
	})
}

/// A run's reconciliation key: its position and, for a token run, its class,
/// so a run that changes kind or class remounts while its text is patched.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct RunKey(usize, Option<Token>);

/// One child run of a highlighted line.
#[derive(Clone, Copy)]
enum Run<'a> {
	/// Plain text, a bare text node.
	Plain(&'a str),
	/// A token's text, a `<span>` carrying the token's class.
	Token(Token, &'a str),
}

impl<'a> Run<'a> {
	/// The token this run paints, `None` for plain text.
	fn token(self) -> Option<Token> {
		match self {
			Self::Plain(_) => None,
			Self::Token(token, _) => Some(token),
		}
	}

	/// The run's text.
	fn text(self) -> &'a str {
		match self {
			Self::Plain(text) | Self::Token(_, text) => text,
		}
	}

	/// Mounts the run: a text node, or a `<span>` with its class around one.
	fn mount(self, doc: &mut Document) -> NodeId {
		match self {
			Self::Plain(text) => doc.create_text(text),
			Self::Token(token, text) => {
				let span = doc.create(Tag::Span);
				doc.add_class(span, token.class());
				doc.append_text(span, text);
				span
			},
		}
	}

	/// Patches a mounted run's text in place; its class is part of its key.
	fn patch(self, doc: &mut Document, child: NodeId) {
		doc.set_text(child, self.text());
	}
}
