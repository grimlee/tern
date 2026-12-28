//! File watches for the engine and for whole git worktrees.
//!
//! The platform's tree watch where it has one ([`stencil_os::watch`]:
//! macOS, Linux, Windows). Elsewhere (iOS) a watch never starts: the
//! [`crate::worker`] then reports the root as not live, and folders re-list
//! when expanded or refreshed.
//!
//! [`RepoWatch`] watches a whole git worktree for what can change its
//! `git status`: for a view of a repository with no Files tree listing it,
//! and on Linux for the Files engine, whose tree watch sees listed folders
//! only.

use std::{
	io,
	path::{Path, PathBuf},
	sync::{
		Arc, Weak,
		atomic::{AtomicBool, Ordering},
	},
	time::Duration,
};

use parking_lot::Mutex;
use stencil_hash::HashSet;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
pub use stencil_os::watch::{Event, TreeWatch, tree};
use stencil_vcs::git::{Excludes, GitRepo};

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
pub use self::none::{Event, TreeWatch, tree};
use crate::proto::{RelPath, join, rel_of};

/// Directories a [`RepoWatch`] adds at most where the OS watches one
/// directory at a time (inotify): past it the watch reports itself not live
/// and its owner polls, leaving the user's inotify watches to other
/// programs (8,192 was long the default per user).
const MAX_DIRS: usize = 8192;

/// A watch of a git worktree for what can change its `git status`.
///
/// Its `changed` runs on anything in the worktree git does not ignore, and
/// in the git directory on the index, `HEAD`, refs or a merge
/// ([`git_state_changed`]).
///
/// One OS watch covers the tree on macOS and Windows. With inotify (Linux)
/// every directory git does not ignore gets a shallow watch of its own,
/// with `.git` and `.git/refs/…`: all of them as it starts, then those
/// that appear as their parents report them, up
/// to [`MAX_DIRS`]. Ignore rules are read once, as it starts.
pub struct RepoWatch {
	/// The OS watch.
	tree: Arc<TreeWatch>,
	/// Coverage must be readable while the event thread walks a new subtree.
	over: Arc<AtomicBool>,
}

impl RepoWatch {
	/// Watches the worktree at `root`; `changed` runs on the watch's thread.
	/// Start on a worker: this resolves the root, reads ignore rules and
	/// installs every initial directory watch before returning.
	///
	/// # Errors
	/// When `root` cannot be resolved or watched, or its git directory is
	/// not `root/.git` (a linked worktree's or a submodule's lies elsewhere,
	/// where its index and refs move unseen).
	pub fn start(
		root: &Path,
		latency: Duration,
		changed: impl Fn() + Send + 'static,
	) -> io::Result<Self> {
		Self::start_except(root, latency, &[], changed)
	}

	/// Like `start`, ignoring writes under the folders `quiet` (relative to
	/// `root`).
	pub(super) fn start_except(
		root: &Path,
		latency: Duration,
		quiet: &[RelPath],
		changed: impl Fn() + Send + 'static,
	) -> io::Result<Self> {
		let root = std::fs::canonicalize(root)?;
		if !root.join(".git").is_dir() {
			return Err(io::Error::new(
				io::ErrorKind::Unsupported,
				"the git directory is outside the worktree",
			));
		}
		// Events name real paths, whatever link `root` was reached through.
		let quiet = quiet.iter().map(|rel| join(&root, rel)).collect();
		Self::listen(&root, latency, quiet, changed)
	}

	/// Watches a canonical worktree root even if its index lives elsewhere.
	/// The caller must check for changes outside this directory separately.
	pub fn worktree(
		root: &Path,
		latency: Duration,
		changed: impl Fn() + Send + 'static,
	) -> io::Result<Self> {
		Self::listen(root, latency, Vec::new(), changed)
	}

	fn listen(
		root: &Path,
		latency: Duration,
		quiet: Vec<PathBuf>,
		changed: impl Fn() + Send + 'static,
	) -> io::Result<Self> {
		let excludes = GitRepo::discover(root)
			.ok()
			.flatten()
			.and_then(|git| git.excludes().ok());
		let over = Arc::new(AtomicBool::new(false));
		let dirs = Arc::new(Mutex::new(Dirs {
			root: root.to_owned(),
			excludes,
			tree: Weak::new(),
			watched: HashSet::default(),
			over: Arc::clone(&over),
		}));
		let shared = Arc::clone(&dirs);
		let tree = Arc::new(tree(root, latency, move |events: Vec<Event>| {
			let mut dirs = shared.lock();
			let counted = events.iter().any(|event| {
				if let Event::Dir(path) | Event::File(path) | Event::Removed(path) = event
					&& quiet.iter().any(|q| path.starts_with(q))
				{
					return false;
				}
				dirs.counts(event)
			});
			if let Some(tree) = dirs.tree.upgrade() {
				for event in &events {
					dirs.follow(&tree, event);
				}
			}
			drop(dirs);
			if counted {
				changed();
			}
		})?);
		if !tree.recursive() {
			let mut dirs = dirs.lock();
			dirs.tree = Arc::downgrade(&tree);
			dirs.walk(&tree, root);
			tracing::debug!(
				dirs = dirs.watched.len(),
				over = over.load(Ordering::Relaxed),
				"repository watch listed"
			);
		}
		Ok(Self { tree, over })
	}

	/// Whether it sees every change: the OS reports the volume's changes and
	/// no directory was left unwatched.
	pub fn live(&self) -> bool {
		self.tree.live() && !self.over.load(Ordering::Relaxed)
	}
}

/// What a [`RepoWatch`] watches, shared by its threads.
struct Dirs {
	/// The worktree's real path.
	root:     PathBuf,
	/// Its ignore rules, read as the watch started.
	excludes: Option<Excludes>,
	/// The OS watch, where it watches one directory at a time (inotify);
	/// none where one watch covers the tree.
	tree:     Weak<TreeWatch>,
	/// The directories it watches (one directory at a time only).
	watched:  HashSet<PathBuf>,
	/// It would watch more than [`MAX_DIRS`]: some go unseen.
	over:     Arc<AtomicBool>,
}

impl Dirs {
	/// Whether `event` can change what `git status` reports.
	fn counts(&mut self, event: &Event) -> bool {
		let (Event::Dir(path) | Event::File(path) | Event::Removed(path)) = event else {
			// Changes were lost.
			return true;
		};
		// The root itself moved or went away.
		let Some(rel) = rel_of(&self.root, path) else {
			return true;
		};
		if rel == b".git" || rel.starts_with(b".git/") {
			return git_state_changed(&rel);
		}
		rel.is_empty()
			|| !self
				.excludes
				.as_mut()
				.is_some_and(|ex| ex.is_ignored(&rel, matches!(event, Event::Dir(_))))
	}

	/// Whether directory `rel` gets a watch of its own: what git does not
	/// ignore, and of the git directory itself and its refs.
	fn wanted(&mut self, rel: &[u8]) -> bool {
		if rel == b".git"
			|| rel == b".git/refs"
			|| rel.starts_with(b".git/refs/")
			|| rel == b".git/worktrees"
			|| rel.starts_with(b".git/worktrees/")
		{
			return true;
		}
		!rel.starts_with(b".git/")
			&& !self
				.excludes
				.as_mut()
				.is_some_and(|ex| ex.is_ignored(rel, true))
	}

	/// Keeps the watches in step with `event`: a directory whose entries
	/// changed watches those of its subdirectories that are new and forgets
	/// those gone; one whose changes were lost is listed again.
	fn follow(&mut self, tree: &TreeWatch, event: &Event) {
		match event {
			Event::Dir(dir) if self.watched.contains(dir) => {
				let children = self.subdirs(dir);
				let gone: Vec<PathBuf> = self
					.watched
					.iter()
					.filter(|known| known.parent() == Some(dir.as_path()) && !children.contains(known))
					.cloned()
					.collect();
				for child in gone {
					self.forget(&child);
				}
				for child in children {
					if !self.watched.contains(&child) {
						self.walk(tree, &child);
					}
				}
			},
			Event::Rescan(dir) => {
				self.forget(dir);
				if dir.starts_with(&self.root) {
					self.walk(tree, dir);
				}
			},
			_ => {},
		}
	}

	/// Forgets `dir` and the directories under it (the OS dropped their
	/// watches as they went).
	fn forget(&mut self, dir: &Path) {
		self.watched.retain(|known| !known.starts_with(dir));
	}

	/// Watches `dir` and the wanted directories under it, until
	/// [`MAX_DIRS`].
	fn walk(&mut self, tree: &TreeWatch, dir: &Path) {
		let mut stack = vec![dir.to_path_buf()];
		while let Some(dir) = stack.pop() {
			if self.watched.len() >= MAX_DIRS {
				if !self.over.swap(true, Ordering::Relaxed) {
					tracing::debug!(root = %self.root.display(), "repository too large to watch");
				}
				return;
			}
			tree.add(&dir);
			stack.extend(self.subdirs(&dir));
			self.watched.insert(dir);
		}
	}

	/// The wanted directories directly in `dir` (not through links).
	fn subdirs(&mut self, dir: &Path) -> Vec<PathBuf> {
		let Ok(entries) = std::fs::read_dir(dir) else {
			return Vec::new();
		};
		entries
			.flatten()
			.filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
			.map(|entry| entry.path())
			.filter(|path| rel_of(&self.root, path).is_some_and(|rel| self.wanted(&rel)))
			.collect()
	}
}

/// Whether a change at `rel` in `.git` (`.git` or `.git/…`, relative to the
/// worktree) can change what `git status` reports: the index, `HEAD`, refs,
/// a merge, or the exclude file; not objects, logs or hooks.
pub fn git_state_changed(rel: &[u8]) -> bool {
	let inner = rel.strip_prefix(b".git/").unwrap_or_default();
	inner.is_empty()
		|| inner == b"index"
		|| inner == b"HEAD"
		|| inner.starts_with(b"refs")
		|| inner == b"worktrees"
		|| inner.starts_with(b"worktrees/")
		|| inner == b"MERGE_HEAD"
		|| inner == b"info"
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
mod none {
	use std::{
		io,
		path::{Path, PathBuf},
		time::Duration,
	};

	/// One change a watch reports (as [`stencil_os::watch::Event`]).
	#[expect(dead_code, reason = "no watch exists to report one; the worker matches them")]
	#[derive(Clone, Debug, PartialEq, Eq, Hash)]
	pub enum Event {
		/// Entries directly inside this directory changed.
		Dir(PathBuf),
		/// This watched file changed.
		File(PathBuf),
		/// This watched file went away.
		Removed(PathBuf),
		/// Events were lost under this path.
		Rescan(PathBuf),
	}

	/// No watch can exist here.
	#[derive(Clone, Copy)]
	#[expect(
		clippy::empty_enums,
		reason = "uninhabited on purpose: no watch can be made on this platform, and `!` is unstable"
	)]
	pub enum TreeWatch {}

	impl TreeWatch {
		/// Unreachable: no watch exists.
		pub const fn recursive(self) -> bool {
			match self {}
		}

		/// Unreachable: no watch exists.
		pub const fn add(self, _dir: &Path) {
			match self {}
		}

		/// Unreachable: no watch exists.
		pub const fn remove(self, _dir: &Path) {
			match self {}
		}

		/// Unreachable: no watch exists.
		pub const fn live(self) -> bool {
			match self {}
		}
	}

	/// Always fails: this platform has no file watching.
	pub fn tree(
		_root: &Path,
		_latency: Duration,
		_sink: impl FnMut(Vec<Event>) + Send + 'static,
	) -> io::Result<TreeWatch> {
		Err(io::Error::new(io::ErrorKind::Unsupported, "no file watching on this platform"))
	}
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux", windows)))]
mod tests {
	use std::{io::Write as _, process::Command, sync::atomic::AtomicUsize, thread, time::Instant};

	use super::*;

	/// The latency of the watches under test.
	const LATENCY: Duration = Duration::from_millis(50);

	/// A repository at the real path of a temp dir, ignoring `target/`, with
	/// `src/a/b`, `target/debug` and one commit.
	fn repo() -> (tempfile::TempDir, PathBuf) {
		let dir = tempfile::tempdir().expect("a directory");
		let root = std::fs::canonicalize(dir.path()).expect("its real path");
		let git = |args: &[&str]| {
			let ok = Command::new("git")
				.args(args)
				.current_dir(&root)
				.output()
				.expect("git runs")
				.status
				.success();
			assert!(ok, "git {args:?}");
		};
		git(&["init", "-q"]);
		std::fs::write(root.join(".gitignore"), "target/\n").expect("the ignore file");
		std::fs::create_dir_all(root.join("src/a/b")).expect("folders");
		std::fs::create_dir_all(root.join("target/debug")).expect("an ignored folder");
		std::fs::write(root.join("src/a/b/x.rs"), "x").expect("a file");
		git(&["add", "-A"]);
		git(&["-c", "user.email=a@b", "-c", "user.name=a", "commit", "-qm", "init"]);
		(dir, root)
	}

	#[test]
	fn changes_count_unless_ignored_or_inside_git_objects() {
		let (_dir, root) = repo();
		let excludes = GitRepo::discover(&root)
			.expect("discovery")
			.expect("a repository")
			.excludes()
			.expect("its ignore rules");
		let mut dirs = Dirs {
			root:     root.clone(),
			excludes: Some(excludes),
			tree:     Weak::new(),
			watched:  HashSet::default(),
			over:     Arc::default(),
		};
		let mut counts = |event: Event| dirs.counts(&event);

		assert!(counts(Event::Dir(root.join("src"))));
		assert!(counts(Event::Dir(root.clone())), "the root's own entries");
		assert!(!counts(Event::Dir(root.join("target/debug"))), "an ignored folder");
		assert!(counts(Event::Dir(root.join(".git"))), "the index or HEAD");
		assert!(counts(Event::Dir(root.join(".git/refs/heads"))));
		assert!(counts(Event::Dir(root.join(".git/worktrees/linked"))));
		assert!(!counts(Event::Dir(root.join(".git/objects/ab"))), "objects alone move nothing");
		assert!(counts(Event::Rescan(root.join("src"))), "lost changes");
	}

	#[test]
	fn a_repository_watch_sees_edits_deep_and_in_new_folders_but_not_ignored_ones() {
		let (_dir, root) = repo();
		let changes = Arc::new(AtomicUsize::new(0));
		let seen = Arc::clone(&changes);
		let watch = RepoWatch::start(&root, LATENCY, move || {
			seen.fetch_add(1, Ordering::SeqCst);
		})
		.expect("a watch");
		// Let setup noise settle.
		thread::sleep(LATENCY * 8);
		let quiet = |what: &str| {
			let before = changes.load(Ordering::SeqCst);
			thread::sleep(LATENCY * 8);
			assert_eq!(changes.load(Ordering::SeqCst), before, "{what}");
		};
		let changed = |what: &str, before: usize| {
			let deadline = Instant::now() + Duration::from_secs(10);
			while changes.load(Ordering::SeqCst) == before {
				assert!(Instant::now() < deadline, "{what} went unseen");
				thread::sleep(Duration::from_millis(5));
			}
		};
		quiet("nothing changed");
		assert!(watch.live());

		let before = changes.load(Ordering::SeqCst);
		std::fs::OpenOptions::new()
			.append(true)
			.open(root.join("src/a/b/x.rs"))
			.and_then(|mut file| file.write_all(b"y"))
			.expect("an edit in place");
		changed("an edit three folders down", before);
		quiet("the edit was reported");

		// A folder made after the watch started is watched as it appears.
		std::fs::create_dir_all(root.join("src/new/deep")).expect("new folders");
		thread::sleep(LATENCY * 8);
		let before = changes.load(Ordering::SeqCst);
		std::fs::write(root.join("src/new/deep/y.rs"), "y").expect("a file in them");
		changed("a file in a folder made after the start", before);
		quiet("the new file was reported");

		std::fs::write(root.join("target/debug/out.o"), "o").expect("build output");
		std::fs::create_dir_all(root.join("target/debug/deps")).expect("an ignored folder");
		quiet("ignored build output");
	}

	#[cfg(target_os = "linux")]
	#[test]
	fn a_repository_with_more_folders_than_inotify_should_spend_is_not_live() {
		let (_dir, root) = repo();
		for at in 0..=MAX_DIRS {
			std::fs::create_dir_all(root.join(format!("many/{}/{at}", at / 100))).expect("a folder");
		}
		let watch = RepoWatch::start(&root, LATENCY, || {}).expect("a watch");
		assert!(!watch.live(), "still live past the folder budget");
	}
}
