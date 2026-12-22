//! The [`Worker`]: one `git-worker` thread per repository on this machine.
//! Native only ([`crate::IN_PROCESS`]).

use std::{
	cmp::Reverse,
	collections::VecDeque,
	mem::Discriminant,
	path::{Path, PathBuf},
	sync::{
		Arc,
		atomic::{AtomicU64, Ordering},
	},
	time::{Duration, Instant, SystemTime},
};

use parking_lot::{Condvar, Mutex};
use stencil_files::watch::RepoWatch;
use stencil_hash::{HashMap, HashSet};
use stencil_thread::{Builder, Qos};

use super::{Engine, Event, Job, Peeked};
use crate::{
	Repo, ai, ai_stage, asset, cache, diff, model::DiffRequest, ops, ovnfs, read, redact, stream,
};

/// Commits in a file's history.
const FILE_HISTORY_LIMIT: usize = 2_000;

/// Patch bytes handed to AI prompts.
const PATCH_BYTES: usize = 120_000;

/// Results waiting for the UI, oldest first, with their tickets.
type Inbox = Arc<Mutex<VecDeque<(u64, Event)>>>;

/// Jobs waiting for the thread.
#[derive(Default)]
struct Pending {
	/// Queued jobs with their tickets, oldest first.
	jobs:   VecDeque<(u64, Job)>,
	/// One status read per dirty root, behind interactive work.
	linked: VecDeque<PathBuf>,
	/// The [`Worker`] was dropped: the thread exits.
	closed: bool,
}

impl Pending {
	/// Queues `job`, dropping queued older jobs it supersedes.
	fn push(&mut self, ticket: u64, job: Job) {
		if let Some(kind) = superseding(&job) {
			self
				.jobs
				.retain(|(_, queued)| superseding(queued) != Some(kind));
		}
		self.jobs.push_back((ticket, job));
	}

	/// The next job: the first [`Lane::Read`] queued before any
	/// [`Lane::Barrier`] (a diff waits for no refresh or snapshot), else the
	/// oldest. A run of queued refreshes comes out as one carrying the
	/// highest ticket, so the worker's own ([`OWN_TICKET`]) never stands in
	/// for one a view waits on.
	fn pop(&mut self) -> Option<(u64, Job)> {
		let read = self
			.jobs
			.iter()
			.take_while(|(_, job)| lane(job) != Lane::Barrier)
			.position(|(_, job)| lane(job) == Lane::Read);
		if let Some(at) = read {
			return self.jobs.remove(at);
		}
		let (mut ticket, job) = self.jobs.pop_front()?;
		if job == Job::Refresh {
			while let Some((next, _)) = self
				.jobs
				.pop_front_if(|(_, job)| matches!(job, Job::Refresh))
			{
				ticket = ticket.max(next);
			}
		}
		Some((ticket, job))
	}
}

/// The worker's own refreshes and linked counts have no waiting view.
const OWN_TICKET: u64 = 0;

/// How [`Pending::pop`] orders a job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lane {
	/// A read someone waits to see: runs before queued background jobs.
	Read,
	/// Whole-repository reads and work nobody watches finish: queue order.
	Background,
	/// Changes what later jobs read: nothing moves past it.
	Barrier,
}

/// `job`'s [`Lane`].
const fn lane(job: &Job) -> Lane {
	match job {
		Job::Detail { .. }
		| Job::Range { .. }
		| Job::Review(_)
		| Job::Diff(_)
		| Job::Peek(_)
		| Job::File(_)
		| Job::WholeSides(_)
		| Job::FileHistory { .. }
		| Job::HeadMessage
		| Job::Blob { .. } => Lane::Read,
		Job::Open
		| Job::Snapshot { .. }
		| Job::Refresh
		| Job::Patch { .. }
		| Job::RepoPrefs
		| Job::StageUnits { .. } => Lane::Background,
		Job::Op(_) | Job::Configure(_) => Lane::Barrier,
	}
}

/// The kind of a job only its newest queued instance matters for.
fn superseding(job: &Job) -> Option<Discriminant<Job>> {
	matches!(job, Job::Diff(_) | Job::Detail { .. } | Job::File(_) | Job::WholeSides(_))
		.then(|| std::mem::discriminant(job))
}

/// The job queue shared with the thread.
#[derive(Default)]
struct Queue {
	/// Pending jobs.
	pending: Mutex<Pending>,
	/// Signalled when a job is queued or the worker closes.
	ready:   Condvar,
}

/// Handle to one repository's git thread; dropping it stops the thread
/// after its current job.
pub struct Worker {
	/// Jobs for the thread.
	queue: Arc<Queue>,
	/// Events for the UI.
	inbox: Inbox,
	/// The last ticket handed out.
	next:  AtomicU64,
}

impl Worker {
	/// Spawns the thread for `repo`, its snapshots reading `limit` commits
	/// until a [`Job::Snapshot`] says otherwise ([`DEFAULT_LIMIT`] for a
	/// new view; a remote engine reopened after a reconnect keeps the
	/// history its view paged in); `wake` runs on the worker thread after
	/// each queued event.
	pub fn spawn(
		repo: Repo,
		cache_dir: Option<PathBuf>,
		limit: usize,
		wake: stencil_thread::Wake,
	) -> Self {
		let queue = Arc::new(Queue::default());
		let inbox = Inbox::default();
		let own = Arc::downgrade(&queue);
		let mut runner = Runner {
			repo,
			queue: Arc::clone(&queue),
			cache: cache_dir.map(cache::Writer::new),
			limit: limit.max(1),
			refs_sig: None,
			linked: HashMap::default(),
			scanned: Instant::now(),
			// A count that lands different reads the repository again.
			checkouts: ovnfs::Checkouts::background(move || {
				if let Some(queue) = own.upgrade() {
					queue.pending.lock().push(OWN_TICKET, Job::Refresh);
					queue.ready.notify_one();
				}
			}),
			inbox: Arc::clone(&inbox),
			wake,
		};
		Builder::new("git-worker", Qos::User)
			.spawn(move || {
				let _exit = ExitLog;
				tracing::debug!(root = %runner.repo.root.display(), "git worker started");
				runner.serve();
			})
			.expect("spawn the git-worker thread");
		Self { queue, inbox, next: AtomicU64::new(0) }
	}

	/// Queues `job`; returns its ticket (monotonic, per worker). Events carry
	/// their job's ticket.
	pub fn submit(&self, job: Job) -> u64 {
		let ticket = self.next.fetch_add(1, Ordering::Relaxed) + 1;
		self.submit_with(ticket, job);
		ticket
	}

	/// Queues `job` under `ticket`, which its events carry: the tickets of a
	/// remote host's engine ([`Engine`]) are numbered where it is used.
	pub fn submit_with(&self, ticket: u64, job: Job) {
		self.queue.pending.lock().push(ticket, job);
		self.queue.ready.notify_one();
	}

	/// Takes every queued event, oldest first.
	pub fn drain(&self) -> Vec<(u64, Event)> {
		self.inbox.lock().drain(..).collect()
	}
}

impl Engine for Worker {
	fn submit(&self, job: Job) -> u64 {
		Self::submit(self, job)
	}

	fn drain(&self) -> Vec<(u64, Event)> {
		Self::drain(self)
	}
}

/// Logs the worker thread's end: a stop when its [`Worker`] was dropped, an
/// error when a panic unwinds out of a job.
struct ExitLog;

impl Drop for ExitLog {
	fn drop(&mut self) {
		if std::thread::panicking() {
			tracing::error!("git worker died from a panic; the repository stops updating");
		} else {
			tracing::debug!("git worker stopped");
		}
	}
}

/// The name of `job`'s kind, for logs (its fields hold paths and ids).
const fn kind(job: &Job) -> &'static str {
	match job {
		Job::Open => "open",
		Job::Snapshot { .. } => "snapshot",
		Job::Refresh => "refresh",
		Job::Detail { .. } => "detail",
		Job::Range { .. } => "range",
		Job::Review(_) => "review",
		Job::Diff(_) => "diff",
		Job::Peek(_) => "peek",
		Job::File(_) => "file",
		Job::WholeSides(_) => "whole_sides",
		Job::FileHistory { .. } => "file_history",
		Job::Patch { .. } => "patch",
		Job::HeadMessage => "head_message",
		Job::RepoPrefs => "repo_prefs",
		Job::Op(_) => "op",
		Job::Configure(_) => "configure",
		Job::StageUnits { .. } => "stage_units",
		Job::Blob { .. } => "blob",
	}
}

impl Drop for Worker {
	fn drop(&mut self) {
		self.queue.pending.lock().closed = true;
		self.queue.ready.notify_one();
	}
}

/// The most linked worktrees watched and recounted every 30 s. A watch
/// holds a thread (on Linux an inotify instance too) and a count runs
/// `git status`, so a repository with hundreds of them (one per agent task)
/// would keep the machine busy; the rest are counted on a full read only.
pub const WATCHED_WORKTREES: usize = 16;

/// Last known count and its directory watch, kept across history reads.
#[derive(Default)]
struct Linked {
	changes: usize,
	/// Among the [`WATCHED_WORKTREES`] most recently active ([`activity`]).
	watched: bool,
	watch:   Option<RepoWatch>,
}

/// When the linked worktree at `root` last saw git activity: the newer of
/// its admin directory's `index` and `HEAD` (staging, commits, checkouts,
/// a shell prompt's `git status`). Counts here take no index lock, so they
/// move neither.
fn activity(root: &Path) -> Option<SystemTime> {
	let gitfile = std::fs::read_to_string(root.join(".git")).ok()?;
	let admin = root.join(gitfile.lines().next()?.strip_prefix("gitdir: ")?);
	["index", "HEAD"]
		.into_iter()
		.filter_map(|name| {
			std::fs::metadata(admin.join(name))
				.and_then(|m| m.modified())
				.ok()
		})
		.max()
}

/// Only an open without a cache needs an intermediate graph.
enum Paint {
	HistoryFirst,
	Complete,
}

/// The git thread's state.
struct Runner {
	/// The repository and call settings.
	repo:      Repo,
	/// The job queue (a newer diff cancels a streaming one).
	queue:     Arc<Queue>,
	/// Where snapshots are cached, if anywhere.
	cache:     Option<cache::Writer>,
	/// Commits per snapshot.
	limit:     usize,
	/// The refs digest of the last real snapshot.
	refs_sig:  Option<u64>,
	/// The counted linked worktrees of the last complete snapshot.
	linked:    HashMap<PathBuf, Linked>,
	/// Last sweep of the watched ones, for missed events and indexes
	/// outside their roots.
	scanned:   Instant,
	/// The repository's ovnfs checkouts as the last real snapshot read them.
	checkouts: ovnfs::Checkouts,
	/// Events for the UI.
	inbox:     Inbox,
	/// Tells the UI to drain.
	wake:      stencil_thread::Wake,
}

impl Runner {
	/// Count one tree at a time, yielding to new jobs between trees.
	fn serve(&mut self) {
		loop {
			let mut pending = self.queue.pending.lock();
			if pending.closed {
				return;
			}
			if let Some((ticket, job)) = pending.pop() {
				drop(pending);
				self.run(ticket, job);
			} else if let Some(path) = pending.linked.pop_front() {
				drop(pending);
				self.count(path);
			} else {
				self.queue.ready.wait(&mut pending);
			}
		}
	}

	fn count(&mut self, path: PathBuf) {
		let Some(tree) = self.linked.get_mut(&path) else {
			return;
		};
		if tree.watched && tree.watch.is_none() {
			let queue = Arc::downgrade(&self.queue);
			let root = path.clone();
			// Attach before reading: edits during status request one more pass.
			// The watch matches the OS's real paths; the listed root may not be
			// one.
			tree.watch = std::fs::canonicalize(&path)
				.and_then(|real| {
					RepoWatch::worktree(&real, Duration::from_millis(150), move || {
						if let Some(queue) = queue.upgrade() {
							let mut pending = queue.pending.lock();
							if !pending.linked.contains(&root) {
								pending.linked.push_back(root.clone());
								queue.ready.notify_one();
							}
						}
					})
				})
				.ok();
		}
		let changes = read::changes_in(&self.repo, &path);
		if changes != tree.changes {
			tree.changes = changes;
			self.emit(OWN_TICKET, Event::Worktree { path, changes });
		}
	}

	/// Watches the [`WATCHED_WORKTREES`] most recently active linked
	/// worktrees and drops the others' watches.
	fn rank(&mut self) {
		if self.linked.len() <= WATCHED_WORKTREES {
			for tree in self.linked.values_mut() {
				tree.watched = true;
			}
			return;
		}
		let mut order: Vec<(Option<SystemTime>, &PathBuf)> = self
			.linked
			.keys()
			.map(|path| (activity(path), path))
			.collect();
		order.sort_unstable_by_key(|&(time, _)| Reverse(time));
		let watched: HashSet<PathBuf> = order
			.into_iter()
			.take(WATCHED_WORKTREES)
			.map(|(_, path)| path.clone())
			.collect();
		for (path, tree) in &mut self.linked {
			tree.watched = watched.contains(path);
			if !tree.watched {
				tree.watch = None;
			}
		}
	}

	/// Queues a count of the watched linked worktrees, then (`all`) the rest.
	fn sweep(&mut self, all: bool) {
		self.scanned = Instant::now();
		let mut pending = self.queue.pending.lock();
		pending.linked.clear();
		let watched = self.linked.iter().filter(|(_, tree)| tree.watched);
		pending.linked.extend(watched.map(|(path, _)| path.clone()));
		if all {
			let rest = self.linked.iter().filter(|(_, tree)| !tree.watched);
			pending.linked.extend(rest.map(|(path, _)| path.clone()));
		}
	}

	/// Runs one job.
	fn run(&mut self, ticket: u64, job: Job) {
		let _span = tracing::debug_span!("git_job", kind = kind(&job), ticket).entered();
		if let Job::Op(op) = &job {
			tracing::debug!(kind = ops::kind(op), ticket, "git operation");
		} else {
			tracing::debug!(kind = kind(&job), ticket, "git job");
		}
		let repo = &self.repo;
		let event = match job {
			Job::Open => {
				let cached = self
					.cache
					.as_ref()
					.and_then(|cache| cache::load(cache.dir(), &repo.root));
				let paint = if let Some(cached) = cached {
					self.emit(ticket, Event::Snapshot(Box::new(cached)));
					Paint::Complete
				} else {
					Paint::HistoryFirst
				};
				return self.snapshot(ticket, paint);
			},
			Job::Snapshot { limit } => {
				self.limit = limit.max(1);
				return self.snapshot(ticket, Paint::Complete);
			},
			Job::Refresh => return self.refresh(ticket),
			Job::Op(op) => {
				let result = ops::execute(repo, &op).map_err(|error| error.to_string());
				self.emit(ticket, Event::Done { op, result });
				return self.refresh(ticket);
			},
			Job::Configure(config) => {
				self.repo.config = config;
				return;
			},
			Job::Detail { id, tree } => read::commit_detail(repo, &id, tree)
				.map(|detail| Event::Detail(Box::new(detail)))
				.map_err(|error| ("detail", error)),
			Job::Range { oldest, newest } => read::range_detail(repo, &oldest, &newest)
				.map(|range| Event::Range(Box::new(range)))
				.map_err(|error| ("range", error)),
			Job::Review(source) => read::review_detail(repo, source)
				.map(|review| Event::Review(Box::new(review)))
				.map_err(|error| ("review", error)),
			Job::Diff(request) => return self.diff(ticket, &request),
			Job::Peek(request) => diff::diff(repo, &request)
				.map(|doc| Event::Peek(Peeked::Doc(Box::new(doc))))
				.map_err(|error| ("peek", error)),
			Job::File(request) => diff::whole(repo, &request)
				.map(|doc| Event::File(Box::new(doc)))
				.map_err(|error| ("file", error)),
			Job::WholeSides(request) => diff::whole_sides(repo, &request)
				.map(|doc| Event::WholeSides(Box::new(doc)))
				.map_err(|error| ("whole sides", error)),
			Job::FileHistory { path } => read::file_history(repo, &path, FILE_HISTORY_LIMIT)
				.map(|commits| Event::FileHistory { path, commits })
				.map_err(|error| ("file history", error)),
			Job::Patch { scope, agents } => read::patch(repo, &scope, PATCH_BYTES)
				.map(|text| {
					// One byte over the prompt's limit, so the prompt marks the cut.
					let agents = agents
						.then(|| read::agents_md(repo, ai::MAX_AGENTS_MD + 1))
						.flatten();
					Event::Patch { scope, text, agents }
				})
				.map_err(|error| ("patch", error)),
			Job::HeadMessage => read::head_message(repo)
				.map(|(subject, body)| Event::HeadMessage { subject, body })
				.map_err(|error| ("head message", error)),
			Job::RepoPrefs => read::repo_prefs(repo)
				.map(Event::RepoPrefs)
				.map_err(|error| ("repository preferences", error)),
			Job::StageUnits { tracked, untracked } => {
				let units = ai_stage::read_units(repo, &tracked, &untracked);
				return self.emit(ticket, Event::StageUnits(units));
			},
			Job::Blob { spec } => {
				let blob = asset::blob(repo, &spec);
				return self.emit(ticket, Event::Blob { spec, blob });
			},
		};
		let event = event.unwrap_or_else(|(what, error)| Event::Failed {
			what:  what.into(),
			error: error.to_string(),
		});
		self.emit(ticket, event);
	}

	/// A cold open publishes one bounded graph before the status scans.
	/// Only the complete read advances the refresh signature and disk cache.
	fn snapshot(&mut self, ticket: u64, paint: Paint) {
		let graph = read::graph_in(&self.repo, self.limit, &mut self.checkouts);
		let result = graph.and_then(|mut read| {
			if matches!(paint, Paint::HistoryFirst) && !read.snapshot.commits.is_empty() {
				let preview = cache::trimmed(&read.snapshot);
				self.emit(ticket, Event::Snapshot(Box::new(preview)));
			}
			let count = std::mem::take(&mut read.count);
			read.finish().map(|snapshot| (snapshot, count))
		});
		let (mut snapshot, count) = match result {
			Ok(snapshot) => snapshot,
			Err(error) => {
				let error = error.to_string();
				return self.emit(ticket, Event::Failed { what: "snapshot".into(), error });
			},
		};
		let mut old = std::mem::take(&mut self.linked);
		for i in count {
			let tree = &mut snapshot.worktrees[i];
			let linked = old.remove(&tree.path).unwrap_or_default();
			tree.changes = linked.changes;
			self.linked.insert(tree.path.clone(), linked);
		}
		self.rank();
		self.sweep(true);
		self.refs_sig = Some(snapshot.refs_sig);
		if let Some(cache) = &self.cache {
			cache.store(&snapshot);
		}
		self.emit(ticket, Event::Snapshot(Box::new(snapshot)));
	}

	/// Status alone when neither a ref nor an ovnfs checkout moved since the
	/// last snapshot, else a new snapshot.
	fn refresh(&mut self, ticket: u64) {
		match read::refs_signature(&self.repo) {
			Ok(sig) if self.refs_sig == Some(sig) && !self.checkouts.moved(&self.repo) => {
				if !self.linked.is_empty()
					&& self.scanned.elapsed() >= Duration::from_secs(30)
					&& self.queue.pending.lock().linked.is_empty()
				{
					self.rank();
					self.sweep(false);
				}
				let event = match read::status(&self.repo) {
					Ok((working, operation)) => Event::Status { working, operation },
					Err(error) => Event::Failed { what: "status".into(), error: error.to_string() },
				};
				self.emit(ticket, event);
			},
			Ok(_) => self.snapshot(ticket, Paint::Complete),
			Err(error) => {
				self.emit(ticket, Event::Failed { what: "refresh".into(), error: error.to_string() });
			},
		}
	}

	/// Streams a diff: progress events, then the doc (nothing once a newer
	/// diff is queued or the worker closed).
	fn diff(&self, ticket: u64, request: &DiffRequest) {
		let queue = &self.queue;
		let superseded = || {
			let pending = queue.pending.lock();
			pending.closed
				|| pending
					.jobs
					.iter()
					.any(|(_, job)| matches!(job, Job::Diff(_)))
		};
		let mut progress = |update| self.emit(ticket, Event::DiffStream(Box::new(update)));
		let event = match stream::diff(&self.repo, request, &superseded, &mut progress) {
			Ok(Some(doc)) => Event::Diff(Box::new(doc)),
			Ok(None) => return,
			Err(error) => Event::Failed { what: "diff".into(), error: error.to_string() },
		};
		self.emit(ticket, event);
	}

	/// Queues `event` for the UI and wakes it.
	fn emit(&self, ticket: u64, event: Event) {
		match &event {
			Event::Failed { what, error } => {
				tracing::warn!(what = %what, ticket, error = %redact(error), "git read failed");
			},
			Event::Done { op, result: Err(error) } => {
				tracing::warn!(
					kind = ops::kind(op),
					ticket,
					error = %redact(error),
					"git operation failed"
				);
			},
			_ => {},
		}
		self.inbox.lock().push_back((ticket, event));
		self.wake.wake();
	}
}

#[cfg(test)]
mod tests {
	use std::{
		sync::atomic::AtomicUsize,
		time::{Duration, Instant},
	};

	use super::*;
	use crate::{
		model::Scope,
		ops::{Op, tests::TempRepo},
		worker::DEFAULT_LIMIT,
	};

	/// Drains `worker` until `done` accepts the events so far (10 s cap).
	fn drain_until(worker: &Worker, done: impl Fn(&[(u64, Event)]) -> bool) -> Vec<(u64, Event)> {
		let deadline = Instant::now() + Duration::from_secs(10);
		let mut events = Vec::new();
		while !done(&events) {
			assert!(Instant::now() < deadline, "timed out; got {events:?}");
			events.extend(worker.drain());
			std::thread::sleep(Duration::from_millis(5));
		}
		events
	}

	#[test]
	fn open_then_op_reports_snapshot_done_and_status() {
		let t = TempRepo::with_commit();
		t.write("b.txt", "b\n");
		let wakes = Arc::new(AtomicUsize::new(0));
		let counter = Arc::clone(&wakes);
		let worker = Worker::spawn(
			t.repo.clone(),
			None,
			DEFAULT_LIMIT,
			stencil_thread::Wake::new(move || {
				counter.fetch_add(1, Ordering::SeqCst);
			}),
		);
		let open = worker.submit(Job::Open);
		let stage = worker.submit(Job::Op(Op::Stage(vec![String::from("b.txt")])));
		assert!(stage > open);

		// Done, then the refresh's event, both under the op's ticket.
		let events = drain_until(&worker, |events| {
			events
				.iter()
				.any(|(t, e)| *t == stage && !matches!(e, Event::Done { .. }))
		});
		let mut snapshots = events.iter().filter_map(|(ticket, event)| match event {
			Event::Snapshot(snapshot) if *ticket == open => Some(snapshot),
			_ => None,
		});
		let preview = snapshots.next().expect("graph before status");
		let live = snapshots.next().expect("complete snapshot");
		assert!(preview.provisional && !live.provisional);
		assert_eq!(preview.commits[0].subject, "first");
		assert_eq!(preview.commits, live.commits);
		assert_eq!(preview.layout, live.layout);
		assert!(preview.working.files.is_empty());
		assert!(live.working.unstaged().any(|f| f.path == "b.txt"));
		let done = events.iter().find_map(|(ticket, event)| match event {
			Event::Done { op, result } if *ticket == stage => Some((op, result)),
			_ => None,
		});
		let (op, result) = done.expect("Done for the op");
		assert_eq!(*op, Op::Stage(vec![String::from("b.txt")]));
		assert!(result.is_ok(), "{result:?}");
		// The refresh after the op sees b.txt staged without re-reading history.
		let status = events.iter().rev().find_map(|(ticket, event)| match event {
			Event::Status { working, .. } if *ticket == stage => Some(working),
			_ => None,
		});
		assert!(status.is_some_and(|w| w.staged().any(|f| f.path == "b.txt")));
		assert!(wakes.load(Ordering::SeqCst) >= events.len());
	}

	#[test]
	fn failed_op_and_read_are_reported() {
		let t = TempRepo::with_commit();
		let worker = Worker::spawn(t.repo.clone(), None, DEFAULT_LIMIT, stencil_thread::Wake::Noop);
		let op = worker.submit(Job::Op(Op::DeleteBranches(vec![String::from("main")])));
		let detail = worker.submit(Job::Detail { id: String::from("0000000"), tree: false });
		let events = drain_until(&worker, |events| events.iter().any(|(t, _)| *t == detail));
		assert!(
			events
				.iter()
				.any(|(t, e)| *t == op && matches!(e, Event::Done { result: Err(_), .. }))
		);
		assert!(
			events.iter().any(
				|(t, e)| *t == detail && matches!(e, Event::Failed { what, .. } if what == "detail")
			)
		);
	}

	#[test]
	fn open_paints_the_cache_first() {
		let t = TempRepo::with_commit();
		let cache_dir = t.dir.join("cache");
		let first = Worker::spawn(
			t.repo.clone(),
			Some(cache_dir.clone()),
			DEFAULT_LIMIT,
			stencil_thread::Wake::Noop,
		);
		let open = first.submit(Job::Open);
		drain_until(&first, |events| {
			events
				.iter()
				.any(|(t, e)| *t == open && matches!(e, Event::Snapshot(s) if !s.provisional))
		});
		drop(first);
		// The cache is written off the git thread: wait for the file.
		let deadline = Instant::now() + Duration::from_secs(10);
		while cache::load(&cache_dir, &t.repo.root).is_none() {
			assert!(Instant::now() < deadline, "the cache was never written");
			std::thread::sleep(Duration::from_millis(5));
		}

		t.write("a.txt", "two\n");
		t.commit("second");
		let second =
			Worker::spawn(t.repo.clone(), Some(cache_dir), DEFAULT_LIMIT, stencil_thread::Wake::Noop);
		second.submit(Job::Open);
		let events = drain_until(&second, |events| {
			events
				.iter()
				.any(|(_, e)| matches!(e, Event::Snapshot(s) if !s.provisional))
		});
		let [(_, Event::Snapshot(cached)), (_, Event::Snapshot(live))] = &events[..] else {
			panic!("one cached preview, then live history: {events:?}");
		};
		assert!(cached.provisional && !live.provisional);
		assert_eq!(cached.commits[0].subject, "first");
		assert_eq!(live.commits[0].subject, "second");
	}

	#[test]
	fn reads_go_first_refreshes_coalesce_and_newer_reads_supersede() {
		let diff = |path: &str| {
			Job::Diff(DiffRequest {
				path:       path.to_owned(),
				old_path:   None,
				scope:      Scope::Unstaged,
				whitespace: Default::default(),
			})
		};
		let mut pending = Pending::default();
		pending.push(1, Job::Refresh);
		pending.push(2, Job::Refresh);
		pending.push(3, diff("a"));
		pending.push(4, Job::Detail { id: String::from("x"), tree: false });
		pending.push(5, Job::Refresh);
		pending.push(6, diff("b"));
		pending.push(7, Job::Refresh);

		// Diff 3 gave way to diff 6; the reads pass the refreshes, which then
		// neighbor and run once.
		assert_eq!(pending.pop(), Some((4, Job::Detail { id: String::from("x"), tree: false })));
		assert_eq!(pending.pop(), Some((6, diff("b"))));
		assert_eq!(pending.pop(), Some((7, Job::Refresh)));
		assert_eq!(pending.pop(), None);
	}

	#[test]
	fn reads_never_pass_a_mutation_and_merged_refreshes_keep_the_highest_ticket() {
		let diff = Job::Diff(DiffRequest {
			path:       String::from("a"),
			old_path:   None,
			scope:      Scope::Unstaged,
			whitespace: Default::default(),
		});
		let stage = Job::Op(Op::Stage(vec![String::from("a")]));
		let mut pending = Pending::default();
		pending.push(5, Job::Refresh);
		pending.push(6, stage.clone());
		pending.push(7, diff.clone());
		pending.push(8, Job::Refresh);
		pending.push(OWN_TICKET, Job::Refresh);

		assert_eq!(pending.pop(), Some((5, Job::Refresh)));
		assert_eq!(pending.pop(), Some((6, stage)));
		assert_eq!(pending.pop(), Some((7, diff)));
		assert_eq!(pending.pop(), Some((8, Job::Refresh)), "the view's refresh is answered");
		assert_eq!(pending.pop(), None);
	}
}
