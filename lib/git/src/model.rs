//! The repository as the UI sees it: plain data read by [`crate::read`],
//! diffed by [`crate::diff`] and mutated through [`crate::ops::Op`].
//!
//! Paths are repository-relative with `/` separators; object ids are full
//! 40-hex strings ([`Oid`]); times are Unix seconds.

use serde::{Deserialize, Serialize};
use stencil_i18n::tr;

/// A full hex object id.
pub type Oid = String;

/// Everything the graph, sidebar and status views show for one repository.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
	/// The worktree root.
	pub path:        std::path::PathBuf,
	/// The worktree directory name.
	pub name:        String,
	/// What `HEAD` points at.
	pub head:        Head,
	/// Local branches, then remote-tracking branches, each sorted by name.
	pub branches:    Vec<Branch>,
	/// Configured remotes, sorted by name.
	pub remotes:     Vec<Remote>,
	/// Tags, sorted by name.
	pub tags:        Vec<Tag>,
	/// Stash entries, newest (`stash@{0}`) first.
	pub stashes:     Vec<Stash>,
	/// The repository's other working trees: linked worktrees (not the one
	/// this snapshot reads), then its ovnfs checkouts by name.
	pub worktrees:   Vec<Worktree>,
	/// Submodules from `git submodule status`.
	pub submodules:  Vec<Submodule>,
	/// History in `--date-order` (children before parents), newest first.
	pub commits:     Vec<Commit>,
	/// Lanes for [`Self::commits`], row for row.
	pub layout:      crate::graph::Layout,
	/// Index and worktree status.
	pub working:     Working,
	/// The history walk stopped at `limit` with older commits left.
	pub has_more:    bool,
	/// The commit count the walk was asked for.
	pub limit:       usize,
	/// Digest of every ref and its upstream, `HEAD`, the stash and the
	/// worktree list: equal digests mean history is unchanged and only
	/// status needs re-reading.
	pub refs_sig:    u64,
	/// An operation git is in the middle of (merge, rebase, …).
	pub operation:   Option<Operation>,
	/// A cached or history-only preview. Status may be missing or stale;
	/// mutations wait for the complete snapshot.
	pub provisional: bool,
}

/// What `HEAD` points at.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Head {
	/// A local branch; `oid` is `None` while the branch is unborn (a fresh
	/// repository without commits).
	Branch {
		/// Short branch name (`main`).
		name: String,
		/// Its commit.
		oid:  Option<Oid>,
	},
	/// A detached commit.
	Detached {
		/// The commit.
		oid: Oid,
	},
}

impl Default for Head {
	fn default() -> Self {
		Self::Branch { name: String::from("main"), oid: None }
	}
}

impl Head {
	/// The commit `HEAD` resolves to, if any.
	pub fn oid(&self) -> Option<&str> {
		match self {
			Self::Branch { oid, .. } => oid.as_deref(),
			Self::Detached { oid } => Some(oid),
		}
	}

	/// The checked-out branch's short name (`None` when detached).
	pub fn branch(&self) -> Option<&str> {
		match self {
			Self::Branch { name, .. } => Some(name),
			Self::Detached { .. } => None,
		}
	}
}

/// A local or remote-tracking branch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Branch {
	/// Short name: `feature/x` locally, `origin/feature/x` for remotes.
	pub name:     String,
	/// The remote a remote-tracking branch belongs to (`None` for locals).
	pub remote:   Option<String>,
	/// The tip commit.
	pub target:   Oid,
	/// A local branch's upstream (`origin/main`), if configured.
	pub upstream: Option<String>,
	/// Commits on this branch not on its upstream.
	pub ahead:    u32,
	/// Commits on the upstream not on this branch.
	pub behind:   u32,
	/// The upstream is configured but no longer exists (`[gone]`).
	pub gone:     bool,
	/// Checked out in this worktree.
	pub current:  bool,
}

impl Branch {
	/// The name without the remote prefix (`origin/main` → `main`).
	pub fn short(&self) -> &str {
		match &self.remote {
			Some(remote) => self
				.name
				.strip_prefix(remote.as_str())
				.and_then(|rest| rest.strip_prefix('/'))
				.unwrap_or(&self.name),
			None => &self.name,
		}
	}
}

/// A configured remote.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remote {
	/// Its name (`origin`).
	pub name:     String,
	/// `remote.<name>.url`.
	pub url:      String,
	/// `remote.<name>.pushurl`, when it differs from the fetch URL.
	pub push_url: Option<String>,
}

/// A tag.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tag {
	/// Its name.
	pub name:      String,
	/// The commit it peels to.
	pub target:    Oid,
	/// An annotated tag object (else lightweight).
	pub annotated: bool,
	/// An annotated tag's message subject.
	pub subject:   Option<String>,
}

/// A stash entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stash {
	/// `N` in `stash@{N}`.
	pub index:   usize,
	/// Its message (`WIP on main: 1a2b3c4 subject`).
	pub message: String,
	/// The stash commit.
	pub target:  Oid,
	/// The commit it was taken on (its first parent).
	pub base:    Oid,
	/// When it was taken.
	pub time:    i64,
}

/// Another working tree of the repository: a linked worktree or an ovnfs
/// checkout ([`WorktreeKind`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Worktree {
	/// A linked worktree's directory name, with as many parent directories
	/// as tell it from the repository's other worktrees of that name
	/// (`.tree/pi`, `weft/pi`); a checkout's name in ovnfs.
	pub name:    String,
	/// Its root.
	pub path:    std::path::PathBuf,
	/// The branch checked out there (`None` when detached).
	pub branch:  Option<String>,
	/// Its `HEAD` commit; a checkout's only once the repository has that
	/// commit (a snapshot fetches it).
	pub head:    Option<Oid>,
	/// Changed paths there (its WIP row shows when non-zero); 0 until
	/// the first count arrives. A checkout's are
	/// among the paths it changed since it was opened, not the edits it
	/// started with.
	pub changes: usize,
	/// `git worktree lock`ed.
	pub locked:  bool,
	/// What it is.
	#[serde(default)]
	pub kind:    WorktreeKind,
}

/// What a [`Worktree`] is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorktreeKind {
	/// A `git worktree`: it shares the repository's refs and objects.
	#[default]
	Linked,
	/// An ovnfs checkout: a copy-on-write copy of the folder with a git
	/// directory of its own, so its branch and commits are not the
	/// repository's (`crate::ovnfs`).
	Checkout,
}

/// A submodule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Submodule {
	/// Path in the superproject.
	pub path:     String,
	/// The recorded or checked-out commit.
	pub oid:      Oid,
	/// State from `git submodule status`.
	pub state:    SubmoduleState,
	/// `git describe` of the checked-out commit, when known.
	pub describe: Option<String>,
}

/// A submodule's state (`git submodule status` prefix).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SubmoduleState {
	/// Checked out at the recorded commit (` `).
	Current,
	/// Not initialized (`-`).
	Uninitialized,
	/// Checked out at another commit (`+`).
	Modified,
	/// Merge conflicts (`U`).
	Conflicted,
}

/// A merge, rebase, cherry-pick or revert git stopped in the middle of.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Operation {
	/// Which operation.
	pub kind:      OperationKind,
	/// Unmerged paths.
	pub conflicts: Vec<String>,
}

/// The kind of an in-progress [`Operation`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OperationKind {
	/// `MERGE_HEAD` exists.
	Merge,
	/// `rebase-merge/` or `rebase-apply/` exists.
	Rebase,
	/// `CHERRY_PICK_HEAD` exists.
	CherryPick,
	/// `REVERT_HEAD` exists.
	Revert,
}

impl OperationKind {
	/// Git subcommand and machine-readable name (`cherry-pick`).
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Merge => "merge",
			Self::Rebase => "rebase",
			Self::CherryPick => "cherry-pick",
			Self::Revert => "revert",
		}
	}

	/// The localized label for display.
	pub fn label(self) -> std::borrow::Cow<'static, str> {
		tr!(match self {
			Self::Merge => "operation.merge",
			Self::Rebase => "operation.rebase",
			Self::CherryPick => "operation.cherry-pick",
			Self::Revert => "operation.revert",
		})
	}
}

/// One commit of the graph.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commit {
	/// Full id.
	pub id:      Oid,
	/// First line of the message.
	pub subject: String,
	/// First non-empty body line (shown dimmed after the subject).
	pub summary: String,
	/// Author name.
	pub author:  String,
	/// Author email.
	pub email:   String,
	/// Author time.
	pub time:    i64,
	/// Parent ids, first parent first.
	pub parents: Vec<Oid>,
	/// Branch, tag, worktree and detached-`HEAD` labels at this commit.
	pub refs:    Vec<RefLabel>,
	/// Not reachable from any remote-tracking branch (unpushed).
	pub local:   bool,
}

impl Commit {
	/// The 7-character abbreviation.
	pub fn short(&self) -> &str {
		short(&self.id)
	}
}

/// The 7-character abbreviation of `id`.
pub fn short(id: &str) -> &str {
	id.get(..7).unwrap_or(id)
}

/// A label on a commit row.
///
/// A local branch and the remote-tracking branches of the same short name
/// at the same commit collapse into one [`RefKind::Branch`] label listing
/// the remotes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefLabel {
	/// What it labels.
	pub kind:     RefKind,
	/// Short name (a branch without its remote prefix, a tag, a worktree).
	pub name:     String,
	/// A local branch of this name points here.
	pub local:    bool,
	/// Remotes whose `<remote>/<name>` points here.
	pub remotes:  Vec<String>,
	/// The checked-out branch (or the detached `HEAD` label).
	pub head:     bool,
	/// A [`RefKind::Worktree`] label of an ovnfs checkout
	/// ([`WorktreeKind::Checkout`]), not of a linked worktree.
	#[serde(default)]
	pub checkout: bool,
}

/// The kind of a [`RefLabel`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RefKind {
	/// Local and/or remote-tracking branches.
	Branch,
	/// A tag.
	Tag,
	/// The `HEAD` of a linked worktree or an ovnfs checkout.
	Worktree,
	/// A detached `HEAD`.
	Head,
}

/// How a path changed on one side of the status, or in a commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Change {
	/// New file.
	Added,
	/// Edited.
	Modified,
	/// Removed.
	Deleted,
	/// Moved (possibly edited); the old path is alongside.
	Renamed,
	/// Copied from another path.
	Copied,
	/// File type changed (file ↔ symlink ↔ submodule).
	TypeChanged,
	/// Unmerged.
	Conflicted,
	/// Not tracked (worktree side only).
	Untracked,
}

impl Change {
	/// The one-letter marker file rows show.
	pub const fn marker(self) -> &'static str {
		match self {
			Self::Added | Self::Untracked => "A",
			Self::Modified => "M",
			Self::Deleted => "D",
			Self::Renamed => "R",
			Self::Copied => "C",
			Self::TypeChanged => "T",
			Self::Conflicted => "!",
		}
	}

	/// Stable lowercase name for CSS classes and structured output (`added`, …).
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Added => "added",
			Self::Modified => "modified",
			Self::Deleted => "deleted",
			Self::Renamed => "renamed",
			Self::Copied => "copied",
			Self::TypeChanged => "typechange",
			Self::Conflicted => "conflicted",
			Self::Untracked => "untracked",
		}
	}

	/// The localized label for display.
	pub fn label(self) -> std::borrow::Cow<'static, str> {
		tr!(match self {
			Self::Added => "change.added",
			Self::Modified => "change.modified",
			Self::Deleted => "change.deleted",
			Self::Renamed => "change.renamed",
			Self::Copied => "change.copied",
			Self::TypeChanged => "change.type-changed",
			Self::Conflicted => "change.conflicted",
			Self::Untracked => "change.untracked",
		})
	}
}

/// One path of the status.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkingFile {
	/// Path.
	pub path:           String,
	/// The source of a rename or copy.
	pub old_path:       Option<String>,
	/// Index change against `HEAD`.
	pub staged:         Option<Change>,
	/// Worktree change against the index.
	pub unstaged:       Option<Change>,
	/// `(added, removed)` lines of the staged change (`None`: unchanged in
	/// the index, or binary).
	#[serde(default)]
	pub staged_stat:    Option<(u32, u32)>,
	/// `(added, removed)` lines of the unstaged change, including untracked
	/// text files. `None` when unchanged or a line count is unavailable.
	#[serde(default)]
	pub unstaged_stat:  Option<(u32, u32)>,
	/// How an unmerged path conflicts (`None` unless both sides are
	/// [`Change::Conflicted`]).
	#[serde(default)]
	pub conflict:       Option<Conflict>,
	/// What the staged change was read from (the `HEAD` and index objects,
	/// hashed): another stamp, another staged change. 0 unread (a host
	/// running an older Tern).
	#[serde(default)]
	pub staged_stamp:   u64,
	/// What the unstaged change was read from (the index object and the
	/// worktree file's size and modification time, hashed): another stamp,
	/// the file may have changed. 0 unread.
	#[serde(default)]
	pub unstaged_stamp: u64,
}

impl WorkingFile {
	/// The stamp of its change in `scope` ([`Self::staged_stamp`],
	/// [`Self::unstaged_stamp`]); 0 for a commit's or range's.
	pub const fn stamp(&self, scope: &Scope) -> u64 {
		match scope {
			Scope::Staged => self.staged_stamp,
			Scope::Unstaged => self.unstaged_stamp,
			Scope::Commit(_) | Scope::Range { .. } | Scope::Compare { .. } => 0,
		}
	}
}

/// How an unmerged path conflicts: the status `XY` pairs `DD AU UD UA DU AA
/// UU` (every other pair is an ordinary change).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Conflict {
	/// `DD`: deleted on both sides.
	BothDeleted,
	/// `AU`: added by us.
	AddedByUs,
	/// `UD`: deleted by them.
	DeletedByThem,
	/// `UA`: added by them.
	AddedByThem,
	/// `DU`: deleted by us.
	DeletedByUs,
	/// `AA`: added on both sides.
	BothAdded,
	/// `UU`: modified on both sides.
	BothModified,
}

impl Conflict {
	/// The conflict a status `XY` pair names, `None` for ordinary pairs.
	pub const fn from_xy(xy: &[u8]) -> Option<Self> {
		Some(match xy {
			b"DD" => Self::BothDeleted,
			b"AU" => Self::AddedByUs,
			b"UD" => Self::DeletedByThem,
			b"UA" => Self::AddedByThem,
			b"DU" => Self::DeletedByUs,
			b"AA" => Self::BothAdded,
			b"UU" => Self::BothModified,
			_ => return None,
		})
	}

	/// Lowercase description (`both modified`, …), as `git status` words it.
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::BothDeleted => "both deleted",
			Self::AddedByUs => "added by us",
			Self::DeletedByThem => "deleted by them",
			Self::AddedByThem => "added by them",
			Self::DeletedByUs => "deleted by us",
			Self::BothAdded => "both added",
			Self::BothModified => "both modified",
		}
	}
}

/// Index and worktree status.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Working {
	/// Changed paths, sorted by path.
	pub files: Vec<WorkingFile>,
}

impl Working {
	/// Paths with index changes.
	pub fn staged(&self) -> impl Iterator<Item = &WorkingFile> {
		self.files.iter().filter(|f| f.staged.is_some())
	}

	/// Paths with worktree changes.
	pub fn unstaged(&self) -> impl Iterator<Item = &WorkingFile> {
		self.files.iter().filter(|f| f.unstaged.is_some())
	}

	/// Whether anything changed (the graph shows a WIP row).
	pub const fn is_dirty(&self) -> bool {
		!self.files.is_empty()
	}
}

/// A path changed by a commit or range.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChange {
	/// Path (the new path of a rename).
	pub path:     String,
	/// The old path of a rename or copy.
	pub old_path: Option<String>,
	/// How it changed.
	pub change:   Change,
	/// Added lines (0 for binary files).
	pub adds:     u32,
	/// Removed lines (0 for binary files).
	pub dels:     u32,
	/// Binary content.
	pub binary:   bool,
	/// What the change is (its modes and blob ids, hashed): another stamp,
	/// another change. 0 unread.
	#[serde(default)]
	pub stamp:    u64,
}

/// A commit's full metadata and changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitDetail {
	/// Full id.
	pub id:              Oid,
	/// First message line.
	pub subject:         String,
	/// The rest of the message, trimmed.
	pub body:            String,
	/// Author name.
	pub author:          String,
	/// Author email.
	pub email:           String,
	/// Author time.
	pub time:            i64,
	/// Committer name.
	pub committer:       String,
	/// Committer email.
	pub committer_email: String,
	/// Commit time.
	pub commit_time:     i64,
	/// Parent ids.
	pub parents:         Vec<Oid>,
	/// Changes against the first parent (the empty tree for a root).
	pub files:           Vec<FileChange>,
	/// Every path in the commit's tree (requested with "View all files").
	pub tree:            Option<Vec<String>>,
	/// Conflict paths recorded in a merge commit's message.
	pub conflicts:       Vec<String>,
}

/// The combined change of an inclusive commit selection: `oldest^` (the
/// empty tree for a root) against `newest`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RangeDetail {
	/// The oldest selected commit.
	pub oldest: Oid,
	/// The newest selected commit.
	pub newest: Oid,
	/// Changed paths.
	pub files:  Vec<FileChange>,
}

/// What a review reads instead of the working tree.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ReviewSource {
	/// Branch (or any ref) `tip` against where it forked from `base`:
	/// their merge base against `tip`, as a pull request shows it. `base`
	/// `None`: the default branch (the `origin` remote's `HEAD`, else
	/// `main` or `master`), or the tip's upstream when it is that branch.
	Branch {
		/// The branch reviewed.
		tip:  String,
		/// The branch it is compared with.
		base: Option<String>,
	},
	/// One commit against its first parent.
	Commit(Oid),
	/// Commits `oldest` through `newest` as one change: `oldest^` against
	/// `newest`.
	Range {
		/// The oldest commit.
		oldest: Oid,
		/// The newest commit.
		newest: Oid,
	},
}

/// A review source as read: the scope its files' diffs open in and the
/// files.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewDetail {
	/// What was asked for.
	pub source:  ReviewSource,
	/// The trees its diffs compare.
	pub scope:   Scope,
	/// The branch a branch source was compared with (`origin/main`).
	pub base:    Option<String>,
	/// Commits in it.
	pub commits: u32,
	/// Changed paths.
	pub files:   Vec<FileChange>,
}

/// Which two trees a diff compares.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Scope {
	/// A commit against its first parent.
	Commit(Oid),
	/// `oldest^` against `newest`.
	Range {
		/// Oldest selected commit.
		oldest: Oid,
		/// Newest selected commit.
		newest: Oid,
	},
	/// `HEAD` against the index.
	Staged,
	/// The index against the worktree.
	Unstaged,
	/// `base` against `tip`: a branch's change since it forked (`base` is
	/// its merge base with the branch it is compared with).
	Compare {
		/// The base commit.
		base: Oid,
		/// The tip commit.
		tip:  Oid,
	},
}

/// A request for one file's diff.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DiffRequest {
	/// The path (new side).
	pub path:       String,
	/// The old path of a rename.
	pub old_path:   Option<String>,
	/// Which trees.
	pub scope:      Scope,
	/// How whitespace-only changes count.
	pub whitespace: Whitespace,
}

/// How a diff treats whitespace, cycled exact → ignore whitespace →
/// ignore formatting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Whitespace {
	/// Every byte counts.
	#[default]
	Exact,
	/// Lines are compared ignoring whitespace (`git diff -w`); rows no longer
	/// match git's view of the file, so nothing can be staged by hunk or line.
	IgnoreSpace,
	/// Exact alignment, but change blocks that only move whitespace around
	/// (indentation, line splits and joins, blank lines) or only touch import
	/// statements (Rust, TypeScript/JavaScript, Go) show as context.
	IgnoreFormatting,
}

impl Whitespace {
	/// The next mode in the cycle.
	#[must_use]
	pub const fn next(self) -> Self {
		match self {
			Self::Exact => Self::IgnoreSpace,
			Self::IgnoreSpace => Self::IgnoreFormatting,
			Self::IgnoreFormatting => Self::Exact,
		}
	}

	/// Extra `git diff` arguments for this mode.
	pub const fn diff_args(self) -> &'static [&'static str] {
		match self {
			Self::IgnoreSpace => &["--ignore-all-space"],
			Self::Exact | Self::IgnoreFormatting => &[],
		}
	}

	/// Whether rows stay 1:1 with git's diff (hunk and line staging work).
	pub const fn patchable(self) -> bool {
		!matches!(self, Self::IgnoreSpace)
	}

	/// A short label for toolbars (`Exact`, `Ignore whitespace`, …).
	pub fn label(self) -> std::borrow::Cow<'static, str> {
		tr!(match self {
			Self::Exact => "whitespace.exact",
			Self::IgnoreSpace => "whitespace.ignore-space",
			Self::IgnoreFormatting => "whitespace.ignore-formatting",
		})
	}
}

/// One file's diff, aligned for side-by-side display.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffDoc {
	/// What was asked for.
	pub request:   DiffRequest,
	/// Old side label (`a/path`, `HEAD`, `index`, a short id).
	pub old_label: String,
	/// New side label.
	pub new_label: String,
	/// Rows: `@@` separators, context, and changes paired old ↔ new.
	pub rows:      Vec<DiffRow>,
	/// Hunks in order.
	pub hunks:     Vec<Hunk>,
	/// Either side is binary (no rows).
	pub binary:    bool,
	/// Added lines.
	pub adds:      u32,
	/// Removed lines.
	pub dels:      u32,
	/// Rows are git's own diff, so hunks and lines can be staged from them
	/// (false under [`Whitespace::IgnoreSpace`] and for commit diffs).
	pub patchable: bool,
	/// The sides as media or placeholders when either is not diffable text
	/// (an image, a binary, too large, a missing LFS object).
	pub assets:    Option<Box<crate::asset::Assets>>,
}

/// One aligned row of a [`DiffDoc`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffRow {
	/// What the row shows.
	pub kind: RowKind,
	/// The old-side line (`None` on the added side of a pair, on `Hunk`
	/// rows and for pure additions).
	pub old:  Option<Line>,
	/// The new-side line.
	pub new:  Option<Line>,
}

/// The kind of a [`DiffRow`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RowKind {
	/// Unchanged on both sides.
	Context,
	/// A removed line paired with the added line replacing it.
	Changed,
	/// An added line with no counterpart.
	Added,
	/// A removed line with no counterpart.
	Deleted,
	/// A hunk separator (neither side has a line).
	Hunk,
}

/// One side's line in a [`DiffRow`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
	/// 1-based line number on its side.
	pub no:   u32,
	/// Text with tabs expanded to 4-column stops, without the newline.
	pub text: String,
	/// The changed byte range within `text` for paired lines (intraline).
	pub mark: Option<(usize, usize)>,
	/// The text with its tabs, as the patch has it, when `text` expanded
	/// any (`None`: `text` is the patch's).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub raw:  Option<Box<str>>,
}

impl Line {
	/// The line as the patch has it: tabs kept, no trailing CR.
	pub fn source(&self) -> &str {
		self.raw.as_deref().unwrap_or(&self.text)
	}
}

/// A hunk of a [`DiffDoc`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hunk {
	/// Index of its `RowKind::Hunk` row.
	pub row:       usize,
	/// The `@@ -a,b +c,d @@ context` line.
	pub header:    String,
	/// First old line.
	pub old_start: u32,
	/// Old line count.
	pub old_lines: u32,
	/// First new line.
	pub new_start: u32,
	/// New line count.
	pub new_lines: u32,
}

/// A changed row picked for line staging: the old and new line numbers
/// travel together so a replacement is never split.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LineSel {
	/// The removed line, if any.
	pub old: Option<u32>,
	/// The added line, if any.
	pub new: Option<u32>,
}

/// A revision of a file for the file view.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Rev {
	/// The worktree file.
	Worktree,
	/// The index entry.
	Index,
	/// A commit's tree.
	Commit(Oid),
}

/// A whole file at one revision, decoded for the code view.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDoc {
	/// Path.
	pub path:   String,
	/// Revision.
	pub rev:    Rev,
	/// The text (empty when binary).
	#[serde(with = "crate::wire::rope")]
	pub text:   stencil_textbuf::Rope,
	/// How it is stored: encoding, byte order mark, line endings.
	#[serde(with = "crate::wire::meta")]
	pub stored: stencil_textbuf::encoding::Meta,
	/// The decode replaced invalid bytes with U+FFFD.
	pub lossy:  bool,
	/// Its size in bytes.
	pub size:   u64,
	/// Binary content.
	pub binary: bool,
	/// The versions its changes show against.
	pub bases:  FileBases,
}

/// The stored versions a whole file's changes are shown against.
///
/// As the code view's git bases take them: the index first, then `HEAD`. A
/// worktree file gets both (its unstaged changes, else its staged ones);
/// an index or commit revision gets its diff's old side as both (the
/// parent's version, or `HEAD`'s for the index); a version that does not
/// exist there is empty (every line added).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileBases {
	/// Compared first (`None`: nothing to compare with).
	#[serde(with = "crate::wire::rope_opt")]
	pub index: Option<stencil_textbuf::Rope>,
	/// Compared when the text equals `index`.
	#[serde(with = "crate::wire::rope_opt")]
	pub head:  Option<stencil_textbuf::Rope>,
}

/// How `git pull` integrates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PullMode {
	/// Fetch every remote without integrating.
	FetchAll,
	/// `--ff`: fast-forward when possible, else merge.
	#[default]
	FastForward,
	/// `--ff-only`.
	FastForwardOnly,
	/// `--rebase`.
	Rebase,
}

impl PullMode {
	/// Every mode in menu order.
	pub const ALL: [Self; 4] =
		[Self::FetchAll, Self::FastForward, Self::FastForwardOnly, Self::Rebase];

	/// The menu label.
	pub fn label(self) -> std::borrow::Cow<'static, str> {
		tr!(match self {
			Self::FetchAll => "pull-mode.fetch-all",
			Self::FastForward => "pull-mode.fast-forward",
			Self::FastForwardOnly => "pull-mode.fast-forward-only",
			Self::Rebase => "pull-mode.rebase",
		})
	}
}

/// `git reset` modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResetMode {
	/// Move `HEAD` only.
	Soft,
	/// Move `HEAD` and reset the index.
	Mixed,
	/// Move `HEAD`, reset index and worktree.
	Hard,
}

impl ResetMode {
	/// The flag name (`soft`).
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Soft => "soft",
			Self::Mixed => "mixed",
			Self::Hard => "hard",
		}
	}
}

/// `git lfs` subcommands the toolbar offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LfsOp {
	/// `git lfs checkout`.
	Checkout,
	/// `git lfs pull`.
	Pull,
	/// `git lfs push --all <remote>`.
	Push,
	/// `git lfs prune`.
	Prune,
}

impl LfsOp {
	/// Every operation in menu order.
	pub const ALL: [Self; 4] = [Self::Checkout, Self::Pull, Self::Push, Self::Prune];

	/// The subcommand name.
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Checkout => "checkout",
			Self::Pull => "pull",
			Self::Push => "push",
			Self::Prune => "prune",
		}
	}
}

/// Repository preferences the settings pages show.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RepoPrefs {
	/// Patterns `.gitattributes` routes through `filter=lfs`.
	pub lfs_patterns:  Vec<String>,
	/// `git lfs install` has configured the LFS filter.
	pub lfs_installed: bool,
	/// Sparse-checkout paths, one per line (`None` when sparse checkout is
	/// disabled).
	pub sparse:        Option<String>,
}

/// One undoable change.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Record {
	/// `HEAD` (and its branch) moved.
	Head {
		/// Commit before.
		before: Oid,
		/// Commit after.
		after:  Oid,
		/// `soft`, `mixed` or `hard`.
		mode:   ResetMode,
		/// What moved it (`commit`, `merge`, …) for toasts.
		label:  String,
	},
	/// `HEAD` switched branches or detached.
	Checkout {
		/// Branch name or commit id before.
		previous: String,
		/// Branch name or commit id after.
		target:   String,
	},
	/// A branch was created (and checked out).
	BranchCreate {
		/// Its name.
		branch:   String,
		/// Its commit.
		target:   Oid,
		/// What was checked out before (branch name or commit id).
		previous: String,
	},
	/// Branches were deleted.
	BranchDelete {
		/// Each one's name and tip.
		branches:  Vec<(String, Oid)>,
		/// What those that tracked an upstream tracked, set again on undo
		/// (none in a record from an older Tern; an older one ignores them).
		#[serde(default, skip_serializing_if = "Vec::is_empty")]
		upstreams: Vec<Upstream>,
	},
	/// A branch was renamed.
	BranchRename {
		/// Old name.
		from: String,
		/// New name.
		to:   String,
	},
}

/// A local branch's upstream: its `branch.<name>.remote` and
/// `branch.<name>.merge`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Upstream {
	/// The branch.
	pub branch: String,
	/// Its remote (`origin`; `.` for a local branch).
	pub remote: String,
	/// The ref it merges there (`refs/heads/main`).
	pub merge:  String,
}

impl Record {
	/// Toast text for undoing (`Undid commit`).
	pub fn undo_label(&self) -> String {
		self.action_label(false)
	}

	/// Toast text for redoing (`Redid commit`).
	pub fn redo_label(&self) -> String {
		self.action_label(true)
	}

	fn action_label(&self, redo: bool) -> String {
		match self {
			Self::Head { label, .. } => {
				let name = match label.as_str() {
					"amend" => tr!("record.amend"),
					"commit" => tr!("record.commit"),
					"reword" => tr!("record.reword"),
					"fast-forward" => tr!("record.fast-forward"),
					"merge" => tr!("operation.merge"),
					"rebase" => tr!("operation.rebase"),
					"cherry-pick" => tr!("operation.cherry-pick"),
					"revert" => tr!("operation.revert"),
					"reset" => tr!("record.reset"),
					"pull" => tr!("record.pull"),
					other => std::borrow::Cow::Borrowed(other),
				};
				tr!("record.head", redo = redo, name = name)
			},
			Self::Checkout { target, .. } => {
				tr!("record.checkout", redo = redo, target = short(target))
			},
			Self::BranchCreate { branch, .. } => {
				tr!("record.create-branch", redo = redo, branch = branch)
			},
			Self::BranchDelete { branches, .. } => match branches.as_slice() {
				[(branch, _)] => tr!("record.delete-branch", redo = redo, branch = branch),
				all => tr!("record.delete-branches", redo = redo, count = all.len()),
			},
			Self::BranchRename { from, to } => {
				tr!("record.rename", redo = redo, from = from, to = to)
			},
		}
	}
}

/// One side of a streamed diff (`stream`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
	/// The original (base) text.
	Old,
	/// The updated (target) text.
	New,
}

/// Observable ingestion state of a streamed diff (`stream`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Progress {
	/// Complete old-side lines.
	pub old_lines:           usize,
	/// Complete new-side lines.
	pub new_lines:           usize,
	/// Leading complete lines equal on both sides.
	pub stable_common_lines: usize,
	/// The old side finished loading.
	pub old_done:            bool,
	/// The new side finished loading.
	pub new_done:            bool,
	/// Either side has a NUL in its first 8000 bytes.
	pub binary:              bool,
	/// Either side exceeds [`crate::asset::MAX_FILE_BYTES`].
	pub too_large:           bool,
}

impl Progress {
	/// Both sides finished loading.
	pub const fn done(&self) -> bool {
		self.old_done && self.new_done
	}
}

/// Lines that completed since the last update, as display text (decoded,
/// CR dropped, tabs expanded — the text of the final [`DiffDoc`]'s lines).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Update {
	/// Index of the first old line in `old_lines`.
	pub old_offset: usize,
	/// New complete old-side lines.
	pub old_lines:  Vec<String>,
	/// Index of the first new line in `new_lines`.
	pub new_offset: usize,
	/// New complete new-side lines.
	pub new_lines:  Vec<String>,
	/// State after these lines.
	pub progress:   Progress,
}

/// One tracked file's unstaged change, cut into hunks that can be staged
/// independently (AI staging judges each on its own).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileHunks {
	/// The file.
	pub path:    String,
	/// Git reported binary content: no hunks, staged whole.
	pub binary:  bool,
	/// The worktree deletes the file.
	pub deleted: bool,
	/// Its hunks in order.
	pub hunks:   Vec<HunkLines>,
}

/// One hunk of a [`FileHunks`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HunkLines {
	/// Its changed lines as picks for line staging.
	pub lines:  Vec<LineSel>,
	/// Its removed and added lines with their `-`/`+` prefixes (no
	/// context), decoded lossily.
	pub change: String,
}
