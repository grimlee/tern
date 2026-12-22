//! Background syntax highlighting for progressively rendered views.
//!
//! A [`Job`] is fed with up to two streams of lines (a diff's old and new
//! side, or one file) and highlighted by a few jobs of the shared user pool
//! (`stencil_thread::pool`) draining one run queue every job shares, started
//! on demand and bounded by the available parallelism. A drainer runs one
//! batch of [`BATCH`] lines of a job (alternating between its streams),
//! publishes it
//! as one shared slice of per-line spans and wakes the window, then puts
//! the job back at the end of the run queue, so a huge file never starves a
//! small one. The view pulls what arrived with [`Job::sync`] and re-renders
//! only the rows that gained spans. In the browser the same queue and parser
//! run a line at a time in the shared animation-frame work budget.
//! Lines can keep arriving while it runs (a streaming diff), and dropping
//! the handle cancels it after the batch in progress. On native each job
//! is registered so offscreen captures can wait for it with [`super::settle`].
//!
//! A text that keeps changing while shown (a streamed file) highlights on
//! [`Job::resumable`] jobs: they save the parser state before every
//! [`CHECKPOINT`]th line and where each batch ends ([`Checkpoint`]), which the
//! view keeps across versions ([`Checkpoints`]), so the job for the next
//! version starts at the last checkpoint above its first changed line
//! instead of the first line.

#[cfg(native)]
use std::{cell::RefCell, sync::LazyLock};
use std::{
	collections::VecDeque,
	ops::Range,
	sync::{Arc, Weak},
};

#[cfg(native)]
use parking_lot::Condvar;
use parking_lot::Mutex;
#[cfg(native)]
use stencil_thread::Qos;
use stencil_thread::Wake;

use super::{Grammar, HighlightStream, Lang, Spans, syntax::current};

/// Lines highlighted per batch.
#[cfg(native)]
const BATCH: usize = 400;

/// Yield to other browser work after each line, including an expensive
/// first line that compiles a grammar's regexes.
#[cfg(wasm)]
const BATCH: usize = 1;

/// Streams per job: old and new side (a file uses the first).
const STREAMS: usize = 2;

/// Lines between the checkpoints a resumable job saves.
const CHECKPOINT: usize = 32;

/// Input for one stream.
#[derive(Clone, Debug)]
enum Piece {
	/// These lines of a text, continuing the stream.
	Lines(Arc<[String]>, Range<usize>),
	/// Borrowed line slices of one source snapshot; no per-line strings.
	Source(Arc<str>, Arc<[Range<usize>]>),
	/// A discontinuity (a hunk boundary): parser state starts over.
	Reset,
}

/// A part of a batch: some lines of a queued chunk, or a reset.
enum Part {
	/// `lines[range]`.
	Lines(Arc<[String]>, Range<usize>),
	/// A batch of source-backed lines.
	Source(Arc<str>, Arc<[Range<usize>]>, Range<usize>),
	/// Start over.
	Reset,
}

/// One published batch: the spans of lines `start..start + spans.len()`.
type Batch = (usize, Arc<[Spans]>);

/// One stream's queue and results.
#[derive(Default)]
struct Stream {
	/// Pieces not yet highlighted.
	queue: VecDeque<Piece>,
	/// Lines of the front piece already taken.
	taken: usize,
	/// Lines taken so far (the next batch's first line).
	next:  usize,
	/// Published batches, in line order.
	out:   Vec<Batch>,
	/// Checkpoints published and not yet pulled ([`Checkpoints::pull`]).
	marks: Vec<Checkpoint>,
}

impl Stream {
	/// Takes the next batch of at most [`BATCH`] lines (resets included);
	/// empty when nothing is queued.
	fn take(&mut self) -> (usize, Vec<Part>) {
		let start = self.next;
		let mut parts = Vec::new();
		let mut lines = 0;
		while lines < BATCH {
			let Some(front) = self.queue.front() else {
				break;
			};
			match front {
				Piece::Reset => {
					parts.push(Part::Reset);
					self.queue.pop_front();
					if cfg!(wasm) {
						break;
					}
				},
				Piece::Source(text, rows) => {
					let end = rows.len().min(self.taken + BATCH - lines);
					parts.push(Part::Source(Arc::clone(text), Arc::clone(rows), self.taken..end));
					lines += end - self.taken;
					if end == rows.len() {
						self.queue.pop_front();
						self.taken = 0;
					} else {
						self.taken = end;
					}
				},
				Piece::Lines(chunk, rows) => {
					let at = rows.start + self.taken;
					let end = rows.end.min(at + BATCH - lines);
					parts.push(Part::Lines(Arc::clone(chunk), at..end));
					lines += end - at;
					if end == rows.end {
						self.queue.pop_front();
						self.taken = 0;
					} else {
						self.taken = end - rows.start;
					}
				},
			}
		}
		self.next += lines;
		(start, parts)
	}
}

/// Most drainers, whatever the parallelism.
#[cfg(native)]
const DRAINERS: usize = 4;

/// The state shared with the drainers.
struct State {
	/// Both streams.
	streams:  [Stream; STREAMS],
	/// The handle dropped: the job stops.
	canceled: bool,
	/// Batches published since the view last synced.
	fresh:    bool,
	/// A drainer holds a taken batch it has not published yet.
	busy:     bool,
	/// The job is in the run queue or on a drainer; input pushed meanwhile
	/// needs no scheduling.
	queued:   bool,
	/// The job stopped (no grammar, canceled, or its batch panicked): queued
	/// input stays unhighlighted.
	exited:   bool,
}

impl State {
	/// Whether queued input still waits for spans.
	fn pending(&self) -> bool {
		!self.exited && (self.busy || self.has_input())
	}

	/// Whether any stream has input not yet taken.
	fn has_input(&self) -> bool {
		self.streams.iter().any(|s| !s.queue.is_empty())
	}

	/// Stops the job for good.
	const fn exit(&mut self) {
		self.exited = true;
		self.queued = false;
	}
}

/// What only the drainer running a job touches.
struct Engine {
	/// The grammar, resolved on the first batch.
	grammar: Grammar,
	/// The resolved grammar and each stream's parser state.
	parsers: Option<(Lang, [HighlightStream; STREAMS])>,
	/// Stream 0's parser state to start from, until the first batch.
	seed:    Option<HighlightStream>,
	/// Save checkpoints ([`Job::resumable`]).
	saving:  bool,
	/// The stream to try first next batch.
	turn:    usize,
}

/// The parser state before a line of a stream, saved by a
/// [`Job::resumable`]: a later job lexes on from it when only that line and
/// the ones after it changed.
#[derive(Clone)]
pub struct Checkpoint {
	/// The line it comes before.
	line:  usize,
	/// The parser state.
	state: Arc<Saved>,
}

impl Checkpoint {
	/// Saves `parser`'s state before line `line`.
	fn of(line: usize, parser: &HighlightStream) -> Self {
		Self { line, state: Arc::new(Saved(parser.clone())) }
	}

	/// The line it comes before.
	pub const fn line(&self) -> usize {
		self.line
	}
}

/// A parser state shared between threads.
struct Saved(HighlightStream);

#[expect(clippy::non_send_fields_in_send_ty, reason = "see the safety comment")]
// SAFETY: as for `Engine`, the state is `!Send`/`!Sync` only through the
// Oniguruma `Region` of a backreferencing context's captures: a plain heap
// block the value owns exclusively (cloning copies it), with no thread
// affinity and no interior mutability. A `Saved` is only read through `&`
// (cloned into a new job's parser), so moving and sharing it is sound.
#[cfg(native)]
unsafe impl Send for Saved {}
// SAFETY: see above; nothing mutates a `Saved` through a shared reference.
#[cfg(native)]
unsafe impl Sync for Saved {}

/// The [`Checkpoint`]s of stream 0 that a changing text keeps across its
/// versions' jobs: [`Self::rewind`] to its first changed line gives where
/// the next version's job resumes ([`Job::resumable`]).
#[derive(Clone, Default)]
pub struct Checkpoints(Vec<Checkpoint>);

impl Checkpoints {
	/// Takes the checkpoints `job` published on stream 0 since the last
	/// pull. Of those off the [`CHECKPOINT`] grid (where a batch ended) only
	/// the newest stays.
	pub fn pull(&mut self, job: &Job) {
		let published = std::mem::take(&mut job.shared.state.lock().streams[0].marks);
		for mark in published {
			let Some(last) = self.0.last() else {
				self.0.push(mark);
				continue;
			};
			if last.line >= mark.line {
				continue;
			}
			if !last.line.is_multiple_of(CHECKPOINT) {
				self.0.pop();
			}
			self.0.push(mark);
		}
	}

	/// Drops the checkpoints after line `line`, where the text changed; the
	/// last one left is where a job for the new text resumes.
	pub fn rewind(&mut self, line: usize) -> Option<&Checkpoint> {
		let kept = self.0.partition_point(|mark| mark.line <= line);
		self.0.truncate(kept);
		self.0.last()
	}
}

/// One batch's lexing of a stream: one spans entry per row, and with `save`
/// a checkpoint before every line at a multiple of [`CHECKPOINT`].
struct Lexer<'a> {
	/// The stream's parser.
	parser: &'a mut HighlightStream,
	/// The stream's line the next row is.
	at:     usize,
	/// Save checkpoints.
	save:   bool,
	/// Rows buffered for one push, each with its line break.
	text:   String,
	/// How many rows `text` holds.
	held:   usize,
	/// Spans of the rows lexed.
	spans:  Vec<Spans>,
	/// Checkpoints saved.
	marks:  Vec<Checkpoint>,
}

impl Lexer<'_> {
	/// Buffers the next row, saving a checkpoint before it on the grid.
	fn row(&mut self, row: &str) {
		#[cfg(wasm)]
		let row = super::web::line_prefix(row);
		if self.save && self.at > 0 && self.at.is_multiple_of(CHECKPOINT) {
			self.flush();
			self.marks.push(Checkpoint::of(self.at, self.parser));
		}
		self.text.push_str(row);
		self.text.push('\n');
		self.held += 1;
		self.at += 1;
	}

	/// Lexes the buffered rows: one entry per row even if a row held a stray
	/// break.
	fn flush(&mut self) {
		if self.held == 0 {
			return;
		}
		let mut got = self.parser.push(&self.text);
		got.resize_with(self.held, Vec::new);
		self.spans.extend(got);
		self.text.clear();
		self.held = 0;
	}
}

#[expect(clippy::non_send_fields_in_send_ty, reason = "see the safety comment")]
// SAFETY: the parsers' (and the seed's) syntect `ParseState`s are `!Send`
// only through the Oniguruma `Region` of a backreferencing context's
// captures: a plain heap block each state owns exclusively, with no thread
// affinity and no interior mutability (the tracker's checkpoints rely on the
// same). An engine sits behind its job's mutex, so the one drainer running
// the job moves it.
#[cfg(native)]
unsafe impl Send for Engine {}

/// A job as the UI thread and the drainers share it.
struct Shared {
	/// Queues and results.
	state:  Mutex<State>,
	/// Signaled when the job stops being [`State::pending`].
	#[cfg(native)]
	idle:   Condvar,
	/// Parser state; held by the one drainer running the job, never by the
	/// UI thread.
	engine: Mutex<Engine>,
	/// Woken after each published batch.
	wake:   Wake,
}

impl Shared {
	/// Blocks until no queued input waits for spans.
	#[cfg(native)]
	fn wait_idle(&self) {
		let mut state = self.state.lock();
		while state.pending() {
			self.idle.wait(&mut state);
		}
	}

	/// Highlights and publishes the job's next batch; whether it has more
	/// input (it stays queued and goes back to the run queue).
	fn step(&self) -> bool {
		let exit = |state: &mut State| {
			state.exit();
			#[cfg(native)]
			self.idle.notify_all();
			false
		};
		let mut engine = self.engine.lock();
		let Engine { grammar, parsers, seed, saving, turn } = &mut *engine;
		let (lang, parsers) = if let Some((lang, parsers)) = parsers {
			(&*lang, parsers)
		} else {
			// A seed lexes on with the set it was saved with: the job resolves
			// its grammar there too, so its states never mix sets.
			let set = seed
				.as_ref()
				.and_then(HighlightStream::grammars)
				.map_or_else(current, Arc::clone);
			let Some(lang) = grammar.resolve_in(&set) else {
				tracing::debug!(?grammar, "no grammar, the job leaves its lines plain");
				return exit(&mut self.state.lock());
			};
			let mut seed = seed.take();
			let streams = std::array::from_fn(|i| {
				(i == 0)
					.then(|| seed.take())
					.flatten()
					.unwrap_or_else(|| HighlightStream::new(Some(lang.clone())))
			});
			let (lang, parsers) = parsers.insert((lang, streams));
			(&*lang, parsers)
		};
		let (stream, start, parts, save_end) = {
			let mut state = self.state.lock();
			if state.canceled {
				return exit(&mut state);
			}
			// Alternate between the streams that have input.
			let ready = (0..STREAMS)
				.map(|i| (*turn + i) % STREAMS)
				.find(|&i| !state.streams[i].queue.is_empty());
			let Some(stream) = ready else {
				state.queued = false;
				#[cfg(native)]
				self.idle.notify_all();
				return false;
			};
			let (start, parts) = state.streams[stream].take();
			state.busy = true;
			(stream, start, parts, cfg!(native) || state.streams[stream].queue.is_empty())
		};
		*turn = (stream + 1) % STREAMS;
		let span = tracing::trace_span!(
			"highlight_batch",
			stream,
			start,
			lines = parts
				.iter()
				.map(|p| match p {
					Part::Lines(_, range) | Part::Source(_, _, range) => range.len(),
					Part::Reset => 0,
				})
				.sum::<usize>()
		)
		.entered();
		let save = *saving;
		let mut lex = Lexer {
			parser: &mut parsers[stream],
			at: start,
			save,
			text: String::new(),
			held: 0,
			spans: Vec::new(),
			marks: Vec::new(),
		};
		for part in parts {
			match part {
				Part::Reset => *lex.parser = HighlightStream::new(Some(lang.clone())),
				Part::Source(source, rows, range) => {
					for row in &rows[range] {
						lex.row(&source[row.clone()]);
					}
					lex.flush();
				},
				Part::Lines(chunk, range) => {
					for line in &chunk[range] {
						lex.row(line);
					}
					lex.flush();
				},
			}
		}
		let Lexer { at, spans, mut marks, .. } = lex;
		// Where the input ends for now: text appended there resumes here.
		if save && save_end && at > start {
			marks.push(Checkpoint::of(at, &parsers[stream]));
		}
		drop(span);
		drop(engine);
		// Built before taking the lock the UI thread queues input under.
		let batch: Option<Arc<[Spans]>> = (!spans.is_empty()).then(|| Arc::from(spans));
		let mut state = self.state.lock();
		state.busy = false;
		if state.canceled {
			return exit(&mut state);
		}
		let published = batch.is_some();
		if let Some(batch) = batch {
			state.streams[stream].out.push((start, batch));
			state.fresh = true;
		}
		state.streams[stream].marks.extend(marks);
		let more = state.has_input();
		state.queued = more;
		#[cfg(native)]
		if !more {
			self.idle.notify_all();
		}
		drop(state);
		if published {
			self.wake.wake();
		}
		more
	}
}

/// The run queue every job shares.
#[cfg(native)]
struct Queue {
	/// Jobs with input to highlight, each at most once, in turn order; a
	/// dropped job's entry is skipped.
	jobs:     VecDeque<Weak<Shared>>,
	/// Pool jobs draining the queue ([`drain`]).
	drainers: usize,
}

/// The run queue, empty until the first job has input.
#[cfg(native)]
static QUEUE: Mutex<Queue> = Mutex::new(Queue { jobs: VecDeque::new(), drainers: 0 });

/// Most drainers at once: half the cores, at least one and at most
/// [`DRAINERS`], so highlighting a huge file leaves the rest of the user
/// pool to other work.
#[cfg(native)]
static LIMIT: LazyLock<usize> = LazyLock::new(|| {
	std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).clamp(1, DRAINERS))
});

/// Puts a job that just got input at the end of the run queue, starting a
/// drainer in the user pool (the user is reading the lines) while there are
/// fewer than [`LIMIT`].
#[cfg(native)]
fn schedule(job: Weak<Shared>) {
	let mut queue = QUEUE.lock();
	queue.jobs.push_back(job);
	if queue.drainers >= *LIMIT {
		return;
	}
	queue.drainers += 1;
	drop(queue);
	stencil_thread::pool(Qos::User).spawn(drain);
}

/// Shares the browser's frame budget with every other highlighter.
#[cfg(wasm)]
fn schedule(job: Weak<Shared>) {
	super::web::schedule(move || job.upgrade().is_some_and(|job| job.step()));
}

/// A drainer: runs the queued jobs one batch at a time, round-robin, until
/// the queue is empty.
#[cfg(native)]
fn drain() {
	let _drainer = Drainer;
	// The job just run, while it has more input: back to the end of the
	// run queue, behind the jobs that waited meanwhile.
	let mut again: Option<Weak<Shared>> = None;
	loop {
		let job = {
			let mut queue = QUEUE.lock();
			queue.jobs.extend(again.take());
			let Some(job) = queue.jobs.pop_front() else {
				// Under the lock: a job scheduled from now on starts another.
				queue.drainers -= 1;
				return;
			};
			job
		};
		let Some(job) = job.upgrade() else {
			continue;
		};
		let _running = Running(&job);
		if job.step() {
			again = Some(Arc::downgrade(&job));
		}
	}
}

/// Hands an unwinding drainer's place to a new one while jobs wait, so
/// the queue keeps draining.
#[cfg(native)]
struct Drainer;

#[cfg(native)]
impl Drop for Drainer {
	fn drop(&mut self) {
		if !std::thread::panicking() {
			return;
		}
		let mut queue = QUEUE.lock();
		if queue.jobs.is_empty() {
			queue.drainers -= 1;
			return;
		}
		drop(queue);
		stencil_thread::pool(Qos::User).spawn(drain);
	}
}

/// Stops a job whose batch panicked, so nothing waits for it forever.
#[cfg(native)]
struct Running<'a>(&'a Shared);

#[cfg(native)]
impl Drop for Running<'_> {
	fn drop(&mut self) {
		if std::thread::panicking() {
			let mut state = self.0.state.lock();
			state.busy = false;
			state.exit();
			self.0.idle.notify_all();
		}
	}
}

#[cfg(native)]
thread_local! {
	/// The jobs started on this thread, for [`wait_all`].
	static JOBS: RefCell<Vec<Weak<Shared>>> = const { RefCell::new(Vec::new()) };
}

/// Blocks until every live job started on this thread has highlighted all
/// its queued input; whether any still has its [`Job`] handle (its owner has
/// spans to pull).
#[cfg(native)]
pub fn wait_all() -> bool {
	let jobs: Vec<Arc<Shared>> = JOBS.with_borrow_mut(|jobs| {
		jobs.retain(|job| job.strong_count() > 0);
		jobs.iter().filter_map(Weak::upgrade).collect()
	});
	let _span = tracing::trace_span!("settle_jobs", jobs = jobs.len()).entered();
	let mut held = false;
	for job in &jobs {
		job.wait_idle();
		held |= !job.state.lock().canceled;
	}
	held
}

/// A highlight job; dropping it cancels the job.
pub struct Job {
	/// Shared with the pool.
	shared: Arc<Shared>,
	/// Batches pulled by [`Self::sync`], per stream.
	seen:   [Vec<Batch>; STREAMS],
}

impl Job {
	/// Starts highlighting with `grammar` (resolved on a drainer); without a
	/// grammar nothing gets spans. `wake` is woken after each published batch.
	pub fn start(grammar: Grammar, wake: Wake) -> Self {
		Self::new(grammar, wake, None, false)
	}

	/// [`Self::start`] for a text that may change: the job saves
	/// [`Checkpoint`]s on its streams ([`Checkpoints::pull`]). With `from`
	/// (saved by an earlier job with the same grammar) stream 0 goes on from
	/// there: its first line pushed is line [`Checkpoint::line`], lexed from
	/// the state saved before it. The job then highlights with the grammar
	/// set `from` was saved with, even when a newer one was swapped in since
	/// (a resume never mixes states of two sets); a job without `from` takes
	/// the current set.
	pub fn resumable(grammar: Grammar, wake: Wake, from: Option<&Checkpoint>) -> Self {
		Self::new(grammar, wake, from, true)
	}

	/// A job, stream 0 from `from` on, saving checkpoints with `saving`.
	fn new(grammar: Grammar, wake: Wake, from: Option<&Checkpoint>, saving: bool) -> Self {
		let mut streams: [Stream; STREAMS] = Default::default();
		if let Some(from) = from {
			streams[0].next = from.line;
		}
		let shared = Arc::new(Shared {
			state: Mutex::new(State {
				streams,
				canceled: false,
				fresh: false,
				busy: false,
				queued: false,
				exited: false,
			}),
			#[cfg(native)]
			idle: Condvar::new(),
			engine: Mutex::new(Engine {
				grammar,
				parsers: None,
				seed: from.map(|from| from.state.0.clone()),
				saving,
				turn: 0,
			}),
			wake,
		});
		#[cfg(native)]
		JOBS.with_borrow_mut(|jobs| jobs.push(Arc::downgrade(&shared)));
		Self { shared, seen: Default::default() }
	}

	/// Whether queued input still waits for spans (`false` once everything
	/// pushed is published, or when there is no grammar). Batches published
	/// before a `false` answer are pulled by the next [`Self::sync`].
	pub fn pending(&self) -> bool {
		self.shared.state.lock().pending()
	}

	/// Queues `lines` on `stream`, continuing it.
	pub fn push(&self, stream: usize, lines: Arc<[String]>) {
		let rows = 0..lines.len();
		self.push_range(stream, lines, rows);
	}

	/// Queues lines `rows` of `lines` on `stream`, continuing it.
	pub fn push_range(&self, stream: usize, lines: Arc<[String]>, rows: Range<usize>) {
		if !rows.is_empty() {
			self.queue(stream, Piece::Lines(lines, rows));
		}
	}

	/// Queues source-backed lines without making one heap string per line.
	pub fn push_source(&self, stream: usize, source: Arc<str>, rows: Arc<[Range<usize>]>) {
		if !rows.is_empty() {
			self.queue(stream, Piece::Source(source, rows));
		}
	}

	/// Queues a discontinuity on `stream`: later lines parse from scratch.
	pub fn reset(&self, stream: usize) {
		self.queue(stream, Piece::Reset);
	}

	/// Queues one piece, handing the job to the run queue unless it is
	/// already there.
	fn queue(&self, stream: usize, piece: Piece) {
		let mut state = self.shared.state.lock();
		state.streams[stream].queue.push_back(piece);
		let schedule = !state.queued && !state.exited;
		state.queued |= schedule;
		drop(state);
		if schedule {
			self::schedule(Arc::downgrade(&self.shared));
		}
	}

	/// Pulls the batches published since the last call; whether any arrived.
	pub fn sync(&mut self) -> bool {
		let mut state = self.shared.state.lock();
		if !std::mem::take(&mut state.fresh) {
			return false;
		}
		for (seen, stream) in self.seen.iter_mut().zip(&state.streams) {
			seen.extend(stream.out[seen.len()..].iter().cloned());
		}
		true
	}

	/// The spans of line `line` of `stream`, once highlighted (as of the
	/// last [`Self::sync`]).
	pub fn spans(&self, stream: usize, line: usize) -> Option<&Spans> {
		let batches = &self.seen[stream];
		let at = batches
			.partition_point(|(start, _)| *start <= line)
			.checked_sub(1)?;
		let (start, spans) = &batches[at];
		spans.get(line - start)
	}
}

impl Drop for Job {
	fn drop(&mut self) {
		self.shared.state.lock().canceled = true;
	}
}

#[cfg(all(test, wasm))]
mod web_tests {
	use wasm_bindgen_test::wasm_bindgen_test;

	use super::*;
	use crate::{Token, web};

	fn token_at(spans: &Spans, row: &str, part: &str) -> Option<Token> {
		let byte = row.find(part).expect("token text");
		assert!(
			spans
				.iter()
				.all(|(_, r)| row.is_char_boundary(r.start) && row.is_char_boundary(r.end))
		);
		spans
			.iter()
			.find(|(_, r)| r.contains(&byte))
			.map(|(token, _)| *token)
	}

	#[wasm_bindgen_test]
	fn typescript_streams_preserve_context_until_a_reset() {
		let mut job = Job::start(Grammar::Path(String::from("src/one.ts")), Wake::Noop);
		let comment = "é🦀 still inside";
		let code = "const café = \"🍵\";";
		job.push(0, Arc::from([String::from("/* Open"), String::from(comment)]));
		job.reset(0);
		job.push(0, Arc::from([String::from(code)]));
		// The second diff side starts in code regardless of the first side's
		// comment.
		let source = Arc::from(format!("header\n{code}\nunrelated"));
		job.push_source(1, source, Arc::from([7..7 + code.len()]));

		web::drain();
		assert!(job.sync());
		assert_eq!(token_at(job.spans(0, 1).unwrap(), comment, "🦀"), Some(Token::Comment));
		for (stream, row) in [(0, 2), (1, 0)] {
			let spans = job.spans(stream, row).unwrap();
			assert_eq!(token_at(spans, code, "const"), Some(Token::Keyword));
			assert_eq!(token_at(spans, code, "🍵"), Some(Token::String));
		}
	}

	#[wasm_bindgen_test]
	fn rust_checkpoint_resumes_the_comment_state() {
		let grammar = Grammar::Name(String::from("rust"));
		let mut initial = Job::resumable(grammar.clone(), Wake::Noop, None);
		initial.push(0, Arc::from([String::from("let n = 2;"), String::from("/* Open")]));
		web::drain();
		assert!(initial.sync());
		let mut marks = Checkpoints::default();
		marks.pull(&initial);
		let mark = marks.rewind(2).unwrap();
		assert_eq!(mark.line(), 2);

		let in_comment = "é🦀 still inside";
		let after = "*/ let n = 7;";
		let mut resumed = Job::resumable(grammar, Wake::Noop, Some(mark));
		resumed.push(0, Arc::from([String::from(in_comment), String::from(after)]));
		web::drain();
		assert!(resumed.sync());
		assert_eq!(token_at(resumed.spans(0, 2).unwrap(), in_comment, "🦀"), Some(Token::Comment));
		assert_eq!(token_at(resumed.spans(0, 3).unwrap(), after, "let"), Some(Token::Keyword));
		assert_eq!(token_at(resumed.spans(0, 3).unwrap(), after, "7"), Some(Token::Number));
	}

	#[wasm_bindgen_test]
	fn an_unknown_grammar_leaves_the_job_plain() {
		let mut job = Job::start(Grammar::Name(String::from("not-a-language")), Wake::Noop);
		job.push(0, Arc::from([String::from("const n = 7;")]));
		web::drain();
		assert!(!job.pending());
		assert!(!job.sync());
		assert!(job.spans(0, 0).is_none());
	}
}

#[cfg(all(test, native))]
mod tests {
	use std::{
		sync::atomic::{AtomicUsize, Ordering},
		time::{Duration, Instant},
	};

	use super::*;
	use crate::{Token, lookup};

	/// Syncs `h` until `done` holds (10 s cap).
	fn until(h: &mut Job, done: impl Fn(&Job) -> bool) {
		let deadline = Instant::now() + Duration::from_secs(10);
		while !done(h) {
			assert!(Instant::now() < deadline, "timed out");
			h.sync();
			std::thread::sleep(Duration::from_millis(2));
		}
	}

	/// TypeScript lines with a template literal spanning batches.
	fn source(n: usize) -> Vec<String> {
		let mut lines: Vec<String> = (0..n)
			.map(|i| format!("const v{i}: number = {i}; // c"))
			.collect();
		lines[BATCH - 2] = String::from("const t = `open");
		lines[BATCH + 3] = String::from("close`;");
		lines
	}

	#[test]
	fn progressive_batches_match_one_pass() {
		let lines = source(3 * BATCH + 17);
		let want = one_pass(&lines);
		let mut h = Job::start(Grammar::Path(String::from("a.ts")), Wake::Noop);
		// Arriving in uneven chunks, as a streamed file does.
		for part in [&lines[..5], &lines[5..=BATCH], &lines[BATCH + 1..]] {
			h.push(1, Arc::from(part));
		}
		let last = lines.len() - 1;
		until(&mut h, |h| h.spans(1, last).is_some());
		for (i, want) in want.iter().enumerate() {
			assert_eq!(h.spans(1, i), Some(want), "line {i}");
		}
		assert!(h.spans(0, 0).is_none());
		assert!(h.spans(1, lines.len()).is_none());
	}

	#[test]
	fn source_backed_batches_keep_absolute_ranges_and_mixed_stream_context() {
		let lines = source(3 * BATCH + 17);
		let want = one_pass(&lines);
		let prefix = "not part of the code\n";
		let text: Arc<str> = Arc::from(format!("{prefix}{}\nnot code either", lines.join("\n")));
		let mut at = prefix.len();
		let rows: Vec<_> = lines
			.iter()
			.map(|line| {
				let row = at..at + line.len();
				at = row.end + 1;
				row
			})
			.collect();
		let mut h = Job::start(Grammar::Path(String::from("a.ts")), Wake::Noop);
		h.push_source(1, Arc::clone(&text), Arc::from(&rows[..5]));
		h.push(1, Arc::from(&lines[5..=BATCH]));
		h.push_source(1, text, Arc::from(&rows[BATCH + 1..]));
		until(&mut h, |h| h.spans(1, lines.len() - 1).is_some());
		for (i, want) in want.iter().enumerate() {
			assert_eq!(h.spans(1, i), Some(want), "source-backed line {i}");
		}
		assert!(h.spans(0, 0).is_none());
	}

	#[test]
	fn a_push_after_the_job_caught_up_continues_its_parse() {
		let lines = source(BATCH + 50);
		let want = one_pass(&lines);
		let text: Arc<str> = Arc::from(lines.join("\n"));
		let mut at = 0;
		let rows: Vec<_> = lines
			.iter()
			.map(|line| {
				let row = at..at + line.len();
				at = row.end + 1;
				row
			})
			.collect();
		// The template literal opens in the first push and closes in the second.
		let split = BATCH - 1;
		let mut h = Job::start(Grammar::Path(String::from("a.ts")), Wake::Noop);
		h.push_source(0, Arc::clone(&text), Arc::from(&rows[..split]));
		until(&mut h, |h| h.spans(0, split - 1).is_some());
		assert!(!h.pending());
		h.push_source(0, text, Arc::from(&rows[split..]));
		until(&mut h, |h| h.spans(0, lines.len() - 1).is_some());
		for (i, want) in want.iter().enumerate() {
			assert_eq!(h.spans(0, i), Some(want), "line {i}");
		}
	}

	#[test]
	fn a_resumed_job_lexes_from_the_checkpoint_above_the_change() {
		let grammar = || Grammar::Path(String::from("a.ts"));
		// A template literal open across the checkpoint at line CHECKPOINT: a
		// job resuming there from a fresh state would lex its inside as code.
		let mut lines: Vec<String> = (0..3 * CHECKPOINT)
			.map(|i| format!("const v{i}: number = {i};"))
			.collect();
		lines[CHECKPOINT - 2] = String::from("const t = `open");
		lines[CHECKPOINT + 8] = String::from("close`;");
		let mut first = Job::resumable(grammar(), Wake::Noop, None);
		first.push(0, Arc::from(lines.clone()));
		until(&mut first, |h| !h.pending());
		let mut marks = Checkpoints::default();
		marks.pull(&first);
		// Where the input ended: lines appended resume there.
		assert_eq!(marks.rewind(lines.len()).map(Checkpoint::line), Some(lines.len()));
		// An edit inside the literal, and a line appended.
		let changed = CHECKPOINT + 4;
		lines[changed] = String::from("still inside");
		lines.push(String::from("let tail = 1;"));
		let from = marks
			.rewind(changed)
			.expect("a checkpoint above the change");
		assert_eq!(from.line(), CHECKPOINT);
		let mut second = Job::resumable(grammar(), Wake::Noop, Some(from));
		second.push(0, Arc::from(&lines[CHECKPOINT..]));
		let last = lines.len() - 1;
		until(&mut second, |h| h.spans(0, last).is_some());
		assert!(second.spans(0, CHECKPOINT - 1).is_none(), "lexed above the checkpoint");
		let want = one_pass(&lines);
		for (line, want) in want.iter().enumerate().skip(CHECKPOINT) {
			assert_eq!(second.spans(0, line), Some(want), "line {line}");
		}
	}

	#[test]
	fn resets_start_the_parser_over() {
		let mut h = Job::start(Grammar::Name(String::from("rust")), Wake::Noop);
		h.push(0, Arc::from(vec![String::from("/* open")]));
		h.reset(0);
		h.push(0, Arc::from(vec![String::from("let x = 1;")]));
		until(&mut h, |h| h.spans(0, 1).is_some());
		let first = h.spans(0, 1).and_then(|s| s.first()).map(|s| s.0);
		assert_eq!(first, Some(Token::Keyword));
	}

	#[test]
	fn wait_all_returns_once_every_line_is_published() {
		let mut h = Job::start(Grammar::Name(String::from("ts")), Wake::Noop);
		let lines = source(2 * BATCH + 5);
		h.push(0, Arc::from(lines.clone()));
		wait_all();
		assert!(!h.pending());
		h.sync();
		assert!(h.spans(0, lines.len() - 1).is_some());
	}

	#[test]
	fn a_missing_grammar_is_never_pending() {
		let h = Job::start(Grammar::Name(String::from("no-such-language")), Wake::Noop);
		h.push(0, Arc::from(vec![String::from("x")]));
		wait_all();
		assert!(!h.pending());
	}

	/// TypeScript highlighting of `lines` in one pass.
	fn one_pass(lines: &[String]) -> Vec<Spans> {
		let mut whole = String::new();
		for l in lines {
			whole.push_str(l);
			whole.push('\n');
		}
		HighlightStream::new(lookup("ts")).push(&whole)
	}

	#[test]
	fn many_concurrent_jobs_complete_on_a_bounded_pool() {
		let lines: Arc<[String]> = Arc::from(source(BATCH + 10));
		let want = one_pass(&lines);
		let mut jobs: Vec<Job> = (0..64)
			.map(|i| {
				let h = Job::start(Grammar::Path(String::from("a.ts")), Wake::Noop);
				h.push(i % STREAMS, Arc::clone(&lines));
				h
			})
			.collect();
		wait_all();
		let drainers = QUEUE.lock().drainers;
		assert!(drainers <= *LIMIT, "{drainers} drainers");
		for (i, h) in jobs.iter_mut().enumerate() {
			assert!(!h.pending(), "job {i}");
			h.sync();
			for (line, want) in want.iter().enumerate() {
				assert_eq!(h.spans(i % STREAMS, line), Some(want), "job {i} line {line}");
			}
		}
	}

	#[test]
	fn a_small_job_finishes_before_huge_ones_saturating_the_pool() {
		let huge: Arc<[String]> = Arc::from(source(100 * BATCH));
		let jobs: Vec<Job> = (0..=*LIMIT)
			.map(|_| {
				let h = Job::start(Grammar::Path(String::from("a.ts")), Wake::Noop);
				h.push(0, Arc::clone(&huge));
				h
			})
			.collect();
		let mut small = Job::start(Grammar::Path(String::from("a.ts")), Wake::Noop);
		small.push(0, Arc::from(source(BATCH + 10)));
		until(&mut small, |h| !h.pending());
		for (i, h) in jobs.iter().enumerate() {
			assert!(h.pending(), "huge job {i} finished first");
		}
	}

	#[test]
	fn dropped_jobs_stop_consuming_the_pool() {
		let batches = Arc::new(AtomicUsize::new(0));
		let total = 200;
		let lines: Arc<[String]> = Arc::from(source(total * BATCH));
		let mut jobs: Vec<Job> = (0..=*LIMIT)
			.map(|_| {
				let counter = Arc::clone(&batches);
				let h = Job::start(
					Grammar::Path(String::from("a.ts")),
					Wake::new(move || {
						counter.fetch_add(1, Ordering::SeqCst);
					}),
				);
				h.push(0, Arc::clone(&lines));
				h
			})
			.collect();
		until(&mut jobs[0], |h| h.spans(0, 0).is_some());
		let weak: Vec<Weak<Shared>> = jobs.iter().map(|h| Arc::downgrade(&h.shared)).collect();
		drop(jobs);
		let deadline = Instant::now() + Duration::from_secs(10);
		while weak.iter().any(|w| w.strong_count() > 0) {
			assert!(Instant::now() < deadline, "a dropped job kept running");
			std::thread::sleep(Duration::from_millis(2));
		}
		let done = batches.load(Ordering::SeqCst);
		assert!(done < total, "all {done} batches ran");
		std::thread::sleep(Duration::from_millis(50));
		assert_eq!(batches.load(Ordering::SeqCst), done);
		// The pool is free for the next job.
		let h = Job::start(Grammar::Path(String::from("a.ts")), Wake::Noop);
		h.push(0, Arc::from(source(BATCH + 10)));
		wait_all();
		assert!(!h.pending());
	}
}
