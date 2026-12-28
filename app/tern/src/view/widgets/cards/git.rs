//! The Branch widget's card: where the focused pane's checkout stands, in
//! full, and the way into it.
//!
//! The bar says `⎇ main ●1 +2 ↑1`; the card says what that means and what
//! comes next:
//!
//! - the head: the branch (or the commit a detached `HEAD` is at, or the branch
//!   a rebase is replaying), the repository and the upstream it tracks, and a
//!   button that copies the branch's name;
//! - how far the branch is from its upstream (`2 to push · 1 to pull`, up to
//!   date, or never published);
//! - an operation git stopped in the middle of (a rebase's step, a merge), its
//!   conflicts and the command that goes on;
//! - the changes, as one bar split by kind in the house git colors (`!`
//!   conflicted `--bad`, `+` staged `--ok`, `●` modified `--warn`, `?`
//!   untracked `--t3`) and their counts, or a clean tree;
//! - the last commits: the newest with its author and age, then the ones before
//!   it, each marked when it is not pushed yet;
//! - a footer with the stashes, the last fetch and Open in git, which shows the
//!   checkout in a git block.
//!
//! The branch and counts are the bar's own ([`crate::gitinfo`]). The rest is
//! read off the UI thread while the card shows, on this machine only: one
//! `git log` (plus a `rev-list` for what is unpushed), and files in the git
//! directory for the stash reflog, `FETCH_HEAD` and the operation's
//! markers. A new summary (a commit, a checkout, a stash) reads it again; a
//! result wakes the window ([`super::super::feeds::Feeds::wake`]) and the
//! next [`Card::read`] takes it.

use std::path::PathBuf;

use jiff::Timestamp;
use stencil_i18n::tr;
use stencil_ui::{Document, NodeId, RetainedComponent, Tag, ui};
use tern_icons::Icon;

use super::{Card, Cx};
use crate::{gitinfo::Summary, view::commands::Command};

/// How many commits the card lists, the newest first.
const RECENT: usize = 4;

/// How long (ms) the copy button shows its check.
const COPIED_MS: f64 = 1400.0;

/// The Branch widget's card.
pub fn card() -> Box<dyn Card> {
	Box::new(Branch::default())
}

/// What a background read found beside the summary.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Details {
	/// The newest commits of `HEAD`, newest first.
	commits:   Vec<Commit>,
	/// Stash entries.
	stashes:   usize,
	/// The operation git stopped in.
	operation: Option<Operation>,
	/// When the repository last fetched (`FETCH_HEAD`'s time).
	fetched:   Option<Timestamp>,
}

/// A commit, as the card lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Commit {
	/// Its full id.
	id:      String,
	/// Its subject.
	subject: String,
	/// Its author's name.
	author:  String,
	/// Its author time.
	time:    Timestamp,
	/// On the branch but not on its upstream yet.
	local:   bool,
}

/// An operation git stopped in the middle of.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Operation {
	/// `rebase`, `merge`, `cherry-pick`, `revert` (its git subcommand).
	kind:   &'static str,
	/// A rebase's step and steps.
	step:   Option<(u32, u32)>,
	/// The branch a rebase replays.
	branch: Option<String>,
	/// A merge's message (`Merge branch 'x' into main`).
	what:   Option<String>,
}

/// A checkout change retires the previous reader. A summary change for
/// the same checkout keeps its history visible while refreshing it.
#[derive(Default)]
struct Branch {
	root:    Option<PathBuf>,
	here:    bool,
	summary: Option<Summary>,
	now:     Option<Timestamp>,
	/// The details read.
	details: Option<Details>,
	/// The read under way.
	pending: Option<flume::Receiver<Details>>,
}

impl Card for Branch {
	fn read(&mut self, cx: &Cx<'_>) -> bool {
		let summary = cx.facts.and_then(|f| f.git.as_ref());
		let place = summary.and_then(|_| crate::view::git::focused_root(cx.app));
		let here = place
			.as_ref()
			.is_some_and(|p| crate::session::hosts::on_this_machine(p.host));
		let root = place.map(|p| p.root);
		let moved = self.root != root || self.here != here;
		let refresh = moved || self.summary.as_ref() != summary;
		let mut changed = refresh;
		if moved || summary.is_none() {
			self.details = None;
			self.pending = None;
		}
		if let Some(rx) = &self.pending
			&& let Ok(details) = rx.try_recv()
		{
			self.details = Some(details);
			self.pending = None;
			changed = true;
		}
		if refresh {
			self.here = here;
			self.root = root;
			self.summary = summary.cloned();
			self.pending = match (&self.root, summary) {
				(Some(root), Some(summary)) if here => spawn(cx, root.clone(), summary.clone()),
				_ => None,
			};
		}
		if !changed
			&& let (Some(details), Some(now)) = (&self.details, self.now)
			&& now.as_second() != cx.now.as_second()
		{
			changed = details
				.commits
				.iter()
				.map(|c| c.time)
				.chain(details.fetched)
				.any(|time| age(now, time) != age(cx.now, time));
		}
		self.now = Some(cx.now);
		changed
	}

	#[cfg(native)]
	fn busy(&self) -> bool {
		self.pending.is_some()
	}

	fn paint(&mut self, doc: &mut Document, body: NodeId) {
		let (Some(s), Some(now)) = (&self.summary, self.now) else {
			return;
		};
		let details = self.details.as_ref();
		let operation = details.and_then(|d| d.operation.as_ref());
		let branch = s
			.branch
			.as_deref()
			.or_else(|| operation.and_then(|op| op.branch.as_deref()));
		let title = branch.unwrap_or_else(|| s.commit.as_deref().map_or("HEAD", short));
		let copy = s
			.branch
			.as_deref()
			.or(s.commit.as_deref())
			.unwrap_or_default();
		let repo = self
			.root
			.as_ref()
			.and_then(|r| r.file_name())
			.map(|n| n.to_string_lossy());
		let counts = [s.conflicted, s.staged, s.modified, s.untracked];
		let total: u32 = counts.iter().sum();
		let commits = details.map_or(&[][..], |d| d.commits.as_slice());
		let loading = self.here && details.is_none() && s.commit.is_some();
		ui!(patch doc, body =>
			<div>
				<div class="wgc-head wgc-git-head">
					<span class="wgc-ico" aria-hidden="true"><i:branch/></span>
					<div class="wgc-name">
						<span class="wgc-title wgc-git-br" class:det={branch.is_none()}>{title}</span>
						<span class="wgc-sub wgc-git-where">
							<span class="wgc-git-repo">{repo}</span>
							<span class="wgc-git-up" hidden={s.upstream.is_none()}>{s.upstream.as_deref()}</span>
						</span>
					</div>
					<div class="wgc-tools">
						if !copy.is_empty() {
							<CopyBranch props={copy}/>
						}
					</div>
				</div>
				<div class="wgc-git-sync">
					if s.upstream.is_none() {
						<span class="wgc-git-state quiet">
							<span class="wgc-git-state-ico" aria-hidden="true"><i:push/></span>
							<span>{tr!("widgets.cards_git.not_published_no_upstream_branch")}</span>
						</span>
					} else if s.ahead == 0 && s.behind == 0 {
						<span class="wgc-git-state ok">
							<span class="wgc-git-state-ico" aria-hidden="true"><i:check/></span>
							<span>{tr!("widgets.cards_git.up_to_date_with_its_upstream")}</span>
						</span>
					} else {
						if s.ahead > 0 {
							<span class="wgc-git-ab up">
								<span class="wgc-git-state-ico" aria-hidden="true"><i:push/></span>
								<span class="wgc-git-ab-n">{s.ahead}</span>
								<span class="wgc-git-ab-what">{tr!("widgets.cards_git.to_push")}</span>
							</span>
						}
						if s.behind > 0 {
							<span class="wgc-git-ab dn">
								<span class="wgc-git-state-ico" aria-hidden="true"><i:pull/></span>
								<span class="wgc-git-ab-n">{s.behind}</span>
								<span class="wgc-git-ab-what">{tr!("widgets.cards_git.to_pull")}</span>
							</span>
						}
					}
				</div>
				if let Some(op) = operation {
					<div class="wgc-git-op" class:bad={s.conflicted > 0}>
						<span class="wgc-git-op-ico" aria-hidden="true"><i:merge/></span>
						<div class="wgc-git-op-text">
							<span class="wgc-git-op-title">{op.title()}</span>
							<span class="wgc-git-op-detail">{op.detail(s.conflicted)}</span>
							<span class="wgc-git-op-hint">{op.hint(s.conflicted)}</span>
						</div>
					</div>
				}
				<div class="wgc-sec wgc-git-changes" memo={counts}>
					<div class="wgc-sh"><span>{tr!("widgets.cards_git.changes")}</span><span class="wgc-git-total">{paths(total)}</span></div>
					<div class="wgc-git-split" hidden={total == 0}>
						<div class="wgc-git-bar">
							for ((kind, _), clip) in KINDS.into_iter().zip(clips(counts, total)), key = kind {
								<span class={format!("wgc-git-seg {kind}")} hidden={clip.is_none()}
									style:--a={clip.map(|(a, _)| a)} style:--b={clip.map(|(_, b)| b)}/>
							}
						</div>
						<div class="wgc-git-legend">
							for ((kind, label), count) in KINDS.into_iter().zip(counts), key = kind {
								<span class={format!("wgc-git-count {kind}")} hidden={count == 0}>
									<span class="wgc-git-n">{count}</span><span class="wgc-git-what">{label}</span>
								</span>
							}
						</div>
					</div>
					<div class="wgc-git-clean" hidden={total != 0}>
						<span class="wgc-git-clean-ico" aria-hidden="true"><i:check/></span>
						<span>{tr!("widgets.cards_git.nothing_to_commit")}</span>
					</div>
				</div>
				<div class="wgc-sec wgc-git-log" hidden={commits.is_empty() && !loading && self.here}>
					<div class="wgc-sh"><span>{tr!("widgets.cards_git.recent_commits")}</span></div>
					<div class="wgc-git-list">
						if !self.here {
							<div class="wgc-git-none">{tr!("widgets.cards_git.history_reads_on_the_machine_it_is_on")}</div>
						} else if loading {
							for i in 0..RECENT, key = i {
								<div class="wgc-git-commit skel"><span class="wgc-git-bone"/></div>
							}
						} else if commits.is_empty() {
							<div class="wgc-git-none">{tr!("widgets.cards_git.no_commits_yet")}</div>
						} else {
							for (i, commit) in commits.iter().enumerate(), key = commit.id.clone() {
								<div style="display:contents">
									<div class="wgc-git-commit" class:local={commit.local} class:head={i == 0} title={commit.title()}>
										<span class="wgc-git-dot" aria-hidden="true"/>
										<span class="wgc-git-sha">{short(&commit.id)}</span>
										<span class="wgc-git-subj">{&commit.subject}</span>
										<span class="wgc-git-age" hidden={i == 0}>{ago(now, commit.time)}</span>
									</div>
									if i == 0 {
										<div class="wgc-git-by">{commit.by(now)}</div>
									}
								</div>
							}
						}
					</div>
				</div>
				<div class="wgc-foot">
					<span class="wgc-hint">{details.map(|d| d.hint(now))}</span>
					<button class="wgc-btn" title={Command::NewGitBlock.title()}
						on:click={|doc, _| crate::view::defer(doc, |app| {
							super::close(app);
							crate::view::git::open(app);
						})}><i:open/><span>{tr!("widgets.cards_git.open_in_git")}</span></button>
				</div>
			</div>
		);
	}
}

/// Starts reading the details of the checkout at `root` on a pool thread;
/// the receiver gets them, and the window wakes.
#[cfg(desktop)]
#[expect(
	clippy::unnecessary_wraps,
	reason = "builds without git (the other `spawn`) start no read: `None`"
)]
fn spawn(cx: &Cx<'_>, root: PathBuf, summary: Summary) -> Option<flume::Receiver<Details>> {
	let (tx, rx) = flume::bounded(1);
	let wake = cx.app.widgets.feeds.wake().clone();
	let config = cx.app.session.settings.git.git_config();
	stencil_thread::pool(stencil_thread::Qos::User).spawn(move || {
		let details = read::details(&root, config, &summary);
		if tx.send(details).is_ok() {
			wake.wake();
		}
	});
	Some(rx)
}

/// This build runs no git: the card shows the summary alone.
#[cfg(not(desktop))]
fn spawn(_: &Cx<'_>, _: PathBuf, _: Summary) -> Option<flume::Receiver<Details>> {
	None
}

fn short(id: &str) -> &str {
	&id[..id.floor_char_boundary(7)]
}

impl Operation {
	fn title(&self) -> String {
		let mut title = match self.kind {
			"rebase" => tr!("widgets.cards_git.rebasing").into_owned(),
			"merge" => tr!("widgets.cards_git.merging").into_owned(),
			"cherry-pick" => tr!("widgets.cards_git.cherry_picking").into_owned(),
			_ => tr!("widgets.cards_git.reverting").into_owned(),
		};
		if let Some((at, of)) = self.step {
			title.push_str(&tr!("widgets.cards_git.step", at = at, of = of));
		}
		title
	}

	fn detail(&self, conflicts: u32) -> String {
		match conflicts {
			0 => self
				.what
				.clone()
				.unwrap_or_else(|| tr!("widgets.cards_git.no_conflicts_left").into_owned()),
			1 => tr!("widgets.cards_git.label_1_conflict_to_resolve").into_owned(),
			n => tr!("widgets.cards_git.conflicts_to_resolve", n = stencil_i18n::Arg::display(&n)),
		}
	}

	fn hint(&self, conflicts: u32) -> String {
		if conflicts > 0 {
			tr!("widgets.cards_git.then_git_continue", value = stencil_i18n::Arg::display(&self.kind))
		} else {
			tr!("widgets.cards_git.git_continue", value = stencil_i18n::Arg::display(&self.kind))
		}
	}
}

impl Commit {
	fn title(&self) -> String {
		let when = stencil_time::date::stamp(self.time.to_zoned(zone()).datetime());
		format!("{}\n{} · {when}", self.id, self.author)
	}

	fn by(&self, now: Timestamp) -> String {
		let ago = ago(now, self.time);
		if ago == "now" {
			tr!("widgets.cards_git.just_now", value = stencil_i18n::Arg::display(&self.author))
		} else {
			tr!(
				"widgets.cards_git.ago",
				value = stencil_i18n::Arg::display(&self.author),
				ago = stencil_i18n::Arg::display(&ago),
			)
		}
	}
}

impl Details {
	fn hint(&self, now: Timestamp) -> String {
		let mut hint = match self.stashes {
			0 => String::new(),
			1 => tr!("widgets.cards_git.label_1_stash").into_owned(),
			s => tr!("widgets.cards_git.stashes", s = stencil_i18n::Arg::display(&s)),
		};
		if let Some(at) = self.fetched {
			if !hint.is_empty() {
				hint.push_str(" · ");
			}
			let fetched = match ago(now, at).as_str() {
				"now" => tr!("widgets.cards_git.fetched_just_now").into_owned(),
				ago => tr!("widgets.cards_git.fetched_ago", ago = stencil_i18n::Arg::display(&ago)),
			};
			hint.push_str(&fetched);
		}
		hint
	}
}

/// The zone times show in: UTC under the harness's pinned clock (shots
/// match everywhere), else the system's.
fn zone() -> jiff::tz::TimeZone {
	if stencil_time::clock::pinned().is_some() {
		jiff::tz::TimeZone::UTC
	} else {
		jiff::tz::TimeZone::system()
	}
}

/// Age changes only at a visible unit boundary, not on every bar sync.
fn age(now: Timestamp, at: Timestamp) -> (&'static str, i64) {
	let s = now.as_second().saturating_sub(at.as_second()).max(0);
	match s {
		0..60 => ("now", 0),
		60..3_600 => ("widgets.cards_git.m", s / 60),
		3_600..86_400 => ("widgets.cards_git.h", s / 3_600),
		86_400..1_209_600 => ("widgets.cards_git.d", s / 86_400),
		1_209_600..2_419_200 => ("widgets.cards_git.w", s / 604_800),
		2_419_200..31_536_000 => ("widgets.cards_git.mo", (s / 2_629_800).max(1)),
		_ => ("widgets.cards_git.y", s / 31_536_000),
	}
}

fn ago(now: Timestamp, at: Timestamp) -> String {
	match age(now, at) {
		("now", _) => String::from("now"),
		(key, n) => tr!(key, value = stencil_i18n::Arg::display(&n)),
	}
}

/// The counts' kinds in display order: class and label.
const KINDS: [(&str, &str); 4] =
	[("bad", "conflicted"), ("stg", "staged"), ("mod", "modified"), ("new", "untracked")];

fn paths(total: u32) -> String {
	match total {
		0 => tr!("widgets.cards_git.clean").into_owned(),
		1 => tr!("widgets.cards_git.label_1_path").into_owned(),
		t => tr!("widgets.cards_git.paths", t = stencil_i18n::Arg::display(&t)),
	}
}

/// Give each full-width segment its clipping interval so the bar animates
/// changes without moving its layout.
fn clips(counts: [u32; 4], total: u32) -> [Option<(f64, f64)>; 4] {
	let mut end = 0.0;
	let mut through = 0;
	counts.map(|count| {
		if count == 0 {
			return None;
		}
		let start = end;
		through += count;
		end = f64::from(through) / f64::from(total);
		Some((start, end))
	})
}

struct CopyBranch {
	text:   String,
	copied: bool,
}

#[derive(Clone, Copy)]
enum CopyAction {
	Copy,
	Reset,
}

impl RetainedComponent for CopyBranch {
	type Action = CopyAction;
	type Props<'a> = &'a str;
	type State = Self;

	fn mount(doc: &mut Document, parent: NodeId, text: &str) -> (NodeId, Self) {
		let button = doc.create(Tag::Button);
		doc.append(parent, button);
		(button, Self { text: text.to_owned(), copied: false })
	}

	fn patch(_: &mut Document, _: NodeId, state: &mut Self, text: &str) {
		if state.text != text {
			text.clone_into(&mut state.text);
			state.copied = false;
		}
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut Self) {
		ui!(patch doc, root =>
			<button class="wgc-act" title={tr!("widgets.cards_git.copy_branch_name")}
				aria-label={tr!("widgets.cards_git.copy_branch_name")} on:click={CopyAction::Copy}>
				<span class="wgc-git-glyph" class:done={state.copied}>
					<i:{if state.copied { Icon::Check } else { Icon::Copy }}/>
				</span>
			</button>
		);
	}

	fn action(doc: &mut Document, root: NodeId, state: &mut Self, action: &CopyAction) -> bool {
		state.copied = matches!(action, CopyAction::Copy);
		if state.copied {
			doc.copy(state.text.clone());
			doc.debounce(root, COPIED_MS, move |doc| {
				doc.emit(root, CopyAction::Reset);
			});
		}
		true
	}
}

/// The background read.
#[cfg(desktop)]
mod read {
	use std::{collections::HashSet, path::Path};

	use jiff::Timestamp;
	use stencil_git::{GitConfig, Repo};

	use super::{Commit, Details, Operation, RECENT, Summary};

	/// What the checkout at `root` shows beside `summary`. Whatever cannot
	/// be read is left out (logged).
	pub(super) fn details(root: &Path, config: GitConfig, summary: &Summary) -> Details {
		let _span = tracing::debug_span!("git_card", path = %root.display()).entered();
		let info = match stencil_vcs::git::discover_info(root) {
			Ok(Some(info)) => info,
			Ok(None) => return Details::default(),
			Err(error) => {
				tracing::debug!(error = %error, "cannot find the git directory");
				return Details::default();
			},
		};
		let repo = Repo { root: root.to_owned(), config };
		Details {
			commits:   if summary.commit.is_some() {
				commits(&repo, summary)
			} else {
				Vec::new()
			},
			stashes:   std::fs::read_to_string(info.common_dir.join("logs/refs/stash"))
				.map_or(0, |log| log.lines().filter(|l| !l.trim().is_empty()).count()),
			operation: operation(&info.git_dir),
			fetched:   std::fs::metadata(info.common_dir.join("FETCH_HEAD"))
				.and_then(|m| m.modified())
				.ok()
				.and_then(|t| Timestamp::try_from(t).ok()),
		}
	}

	/// The newest [`RECENT`] commits of `HEAD`, those its upstream lacks
	/// marked.
	fn commits(repo: &Repo, summary: &Summary) -> Vec<Commit> {
		let n = RECENT.to_string();
		let out = match repo.git(&[
			"log",
			"-z",
			"--no-show-signature",
			"--format=%H%x1f%s%x1f%an%x1f%at",
			"-n",
			&n,
			"HEAD",
			"--",
		]) {
			Ok(out) => out,
			Err(error) => {
				tracing::debug!(error = %error, "cannot read the recent commits");
				return Vec::new();
			},
		};
		let unpushed: HashSet<String> = if summary.upstream.is_some() && summary.ahead > 0 {
			repo
				.git(&["rev-list", "-n", "64", "@{upstream}..HEAD", "--"])
				.map_or_default(|out| out.lines().map(str::to_owned).collect())
		} else {
			HashSet::new()
		};
		out.split('\0')
			.filter_map(|record| {
				let mut f = record.trim_start_matches('\n').split('\x1f');
				let id = f.next()?.to_owned();
				let subject = f.next()?.to_owned();
				let author = f.next()?.to_owned();
				let time = Timestamp::from_second(f.next()?.trim().parse().ok()?).ok()?;
				let local = unpushed.contains(&id);
				(!id.is_empty()).then_some(Commit { id, subject, author, time, local })
			})
			.collect()
	}

	/// The operation git stopped in, from the markers in `git_dir`: a
	/// rebase's step and branch, a merge's message.
	fn operation(git_dir: &Path) -> Option<Operation> {
		let read = |name: &str| {
			std::fs::read_to_string(git_dir.join(name))
				.ok()
				.map(|s| s.trim().to_owned())
		};
		let has = |name: &str| git_dir.join(name).exists();
		let rebase = if has("rebase-merge") {
			Some(("rebase-merge/msgnum", "rebase-merge/end", "rebase-merge/head-name"))
		} else if has("rebase-apply") && !has("rebase-apply/applying") {
			Some(("rebase-apply/next", "rebase-apply/last", "rebase-apply/head-name"))
		} else {
			None
		};
		if let Some((at, of, head)) = rebase {
			let num = |name| read(name).and_then(|s| s.parse::<u32>().ok());
			return Some(Operation {
				kind:   "rebase",
				step:   num(at).zip(num(of)).filter(|&(a, o)| a > 0 && o > 0),
				branch: read(head).map(|h| h.strip_prefix("refs/heads/").unwrap_or(&h).to_owned()),
				what:   None,
			});
		}
		let kind = if has("MERGE_HEAD") {
			"merge"
		} else if has("CHERRY_PICK_HEAD") {
			"cherry-pick"
		} else if has("REVERT_HEAD") {
			"revert"
		} else {
			return None;
		};
		let what = (kind == "merge")
			.then(|| read("MERGE_MSG"))
			.flatten()
			.and_then(|m| m.lines().next().map(str::to_owned));
		Some(Operation { kind, step: None, branch: None, what })
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn ages_read_compactly() {
		let now = Timestamp::from_second(1_790_510_400).unwrap();
		let at = |s: i64| Timestamp::from_second(1_790_510_400 - s).unwrap();
		let cases = [
			(5, "now"),
			(300, "5m"),
			(7_200, "2h"),
			(3 * 86_400, "3d"),
			(20 * 86_400, "2w"),
			(90 * 86_400, "2mo"),
			(800 * 86_400, "2y"),
		];
		for (s, want) in cases {
			assert_eq!(ago(now, at(s)), want, "{s}s");
		}
	}
}
