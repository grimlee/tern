//! What GitHub says about pull requests, issues and Actions runs, as `gh`
//! prints it.
//!
//! `gh pr view --json` and `gh issue view --json` (camelCase),
//! the REST API through `gh api` (`snake_case`: timelines, review comments,
//! runs, jobs), and the lists [`super::query`] builds from GraphQL
//! searches.
//!
//! Every field GitHub may leave out or send as `null` is optional or
//! defaults, so an answer from an older or newer `gh` still reads.
//! States and conclusions stay GitHub's words (`OPEN`, `in_progress`); the
//! views read them through [`PullStatus`], [`IssueStatus`] and [`Outcome`].

use std::fmt::Write as _;

use serde::{Deserialize, Deserializer};

/// `null` as the type's default (`gh` writes `null` for an empty body).
fn nullable<'de, D: Deserializer<'de>, T: Default + Deserialize<'de>>(d: D) -> Result<T, D::Error> {
	Option::<T>::deserialize(d).map(Option::unwrap_or_default)
}

/// Someone on GitHub: a user, a bot or an app.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Actor {
	/// Their login (`octocat`; `dependabot[bot]`).
	#[serde(deserialize_with = "nullable")]
	pub login:  String,
	/// Their profile name, when GitHub gave it.
	pub name:   Option<String>,
	/// Their avatar's address, when GitHub gave it.
	#[serde(alias = "avatarUrl", alias = "avatar_url")]
	pub avatar: Option<String>,
	/// `gh`'s word that it is a bot.
	pub is_bot: bool,
	/// The REST API's account type (`User`, `Bot`, `Organization`).
	#[serde(rename = "type")]
	pub kind:   Option<String>,
}

impl Actor {
	/// Whether it is a bot or an app.
	pub fn bot(&self) -> bool {
		self.is_bot || self.kind.as_deref() == Some("Bot") || self.login.ends_with("[bot]")
	}

	/// The login as GitHub shows it: `ghost` for a deleted account.
	pub fn shown(&self) -> &str {
		if self.login.is_empty() {
			"ghost"
		} else {
			&self.login
		}
	}
}

/// A repository as the signed-in user sees it: what they may do there and
/// what its pickers offer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepoInfo {
	/// The signed-in user's login.
	pub viewer:                 String,
	/// Their permission: `ADMIN`, `MAINTAIN`, `WRITE`, `TRIAGE`, `READ`
	/// (empty when GitHub did not say).
	pub permission:             String,
	/// Pull requests may merge with a merge commit.
	pub merge_commit:           bool,
	/// … squashed.
	pub squash:                 bool,
	/// … rebased.
	pub rebase:                 bool,
	/// Merged branches are deleted.
	pub delete_branch_on_merge: bool,
	/// It is private.
	pub private:                bool,
	/// Its description.
	pub description:            String,
	/// Its default branch.
	pub default_branch:         String,
	/// Its labels, for the label picker.
	pub labels:                 Vec<Label>,
	/// Who can be assigned or asked to review.
	pub people:                 Vec<Actor>,
}

impl RepoInfo {
	/// Whether the user may merge, close, label and assign (write access).
	pub fn can_write(&self) -> bool {
		matches!(self.permission.as_str(), "ADMIN" | "MAINTAIN" | "WRITE")
	}

	/// Whether the user may close, label and assign (triage access).
	pub fn can_triage(&self) -> bool {
		self.can_write() || self.permission == "TRIAGE"
	}
}

/// A label.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Label {
	/// Its name.
	pub name:        String,
	/// Its color: six hex digits, no `#` (`d73a4a`).
	#[serde(deserialize_with = "nullable")]
	pub color:       String,
	/// What it is for.
	pub description: Option<String>,
}

/// A milestone.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Milestone {
	/// Its title.
	pub title:       String,
	/// Its number in the repository.
	pub number:      u64,
	/// When it is due (ISO 8601).
	#[serde(alias = "dueOn", alias = "due_on")]
	pub due:         Option<String>,
	/// What it is for.
	pub description: Option<String>,
}

/// One kind of reaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Reaction {
	/// 👍
	ThumbsUp,
	/// 👎
	ThumbsDown,
	/// 😄
	Laugh,
	/// 🎉
	Hooray,
	/// 😕
	Confused,
	/// ❤️
	Heart,
	/// 🚀
	Rocket,
	/// 👀
	Eyes,
}

impl Reaction {
	/// Every kind, in the order GitHub shows them.
	pub const ALL: [Self; 8] = [
		Self::ThumbsUp,
		Self::ThumbsDown,
		Self::Laugh,
		Self::Hooray,
		Self::Confused,
		Self::Heart,
		Self::Rocket,
		Self::Eyes,
	];

	/// Its emoji.
	pub const fn emoji(self) -> &'static str {
		match self {
			Self::ThumbsUp => "👍",
			Self::ThumbsDown => "👎",
			Self::Laugh => "😄",
			Self::Hooray => "🎉",
			Self::Confused => "😕",
			Self::Heart => "❤️",
			Self::Rocket => "🚀",
			Self::Eyes => "👀",
		}
	}

	/// The kind GraphQL's `content` names (`THUMBS_UP`).
	fn of_content(content: &str) -> Option<Self> {
		Some(match content {
			"THUMBS_UP" => Self::ThumbsUp,
			"THUMBS_DOWN" => Self::ThumbsDown,
			"LAUGH" => Self::Laugh,
			"HOORAY" => Self::Hooray,
			"CONFUSED" => Self::Confused,
			"HEART" => Self::Heart,
			"ROCKET" => Self::Rocket,
			"EYES" => Self::Eyes,
			_ => return None,
		})
	}
}

/// Reactions and how many of each, in [`Reaction::ALL`]'s order, only the
/// kinds someone chose.
pub type Reactions = Vec<(Reaction, u32)>;

/// One kind of reaction as `gh` prints it (`reactionGroups`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct ReactionGroup {
	/// Its kind (`THUMBS_UP`).
	pub content: String,
	/// Who chose it.
	pub users:   Count,
}

/// A GraphQL connection's size (`{ "totalCount": 3 }`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Count {
	/// How many.
	pub total_count: u32,
}

/// `gh`'s reaction groups as [`Reactions`].
pub fn reactions(groups: &[ReactionGroup]) -> Reactions {
	Reaction::ALL
		.into_iter()
		.filter_map(|kind| {
			let n = groups
				.iter()
				.filter(|g| Reaction::of_content(&g.content) == Some(kind))
				.map(|g| g.users.total_count)
				.sum::<u32>();
			(n > 0).then_some((kind, n))
		})
		.collect()
}

/// Reactions as the REST API counts them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct RestReactions {
	/// 👍
	#[serde(rename = "+1")]
	pub up:       u32,
	/// 👎
	#[serde(rename = "-1")]
	pub down:     u32,
	/// 😄
	pub laugh:    u32,
	/// 🎉
	pub hooray:   u32,
	/// 😕
	pub confused: u32,
	/// ❤️
	pub heart:    u32,
	/// 🚀
	pub rocket:   u32,
	/// 👀
	pub eyes:     u32,
}

impl RestReactions {
	/// As [`Reactions`].
	pub fn list(&self) -> Reactions {
		[
			(Reaction::ThumbsUp, self.up),
			(Reaction::ThumbsDown, self.down),
			(Reaction::Laugh, self.laugh),
			(Reaction::Hooray, self.hooray),
			(Reaction::Confused, self.confused),
			(Reaction::Heart, self.heart),
			(Reaction::Rocket, self.rocket),
			(Reaction::Eyes, self.eyes),
		]
		.into_iter()
		.filter(|&(_, n)| n > 0)
		.collect()
	}
}

/// How a check, job, step or run came out, as the views draw it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Outcome {
	/// Queued, waiting or running.
	Pending,
	/// Passed.
	Success,
	/// Failed, errored or timed out.
	Failure,
	/// Cancelled.
	Cancelled,
	/// Skipped.
	Skipped,
	/// Neutral or stale.
	Neutral,
	/// Waiting on someone's approval (a fork's first workflow run).
	ActionRequired,
}

impl Outcome {
	/// The outcome of GitHub's `status` and `conclusion` in either API's
	/// spelling (`IN_PROGRESS`, `in_progress`), or a commit status's
	/// `state` (`SUCCESS`, `PENDING`, `ERROR`) given as the status.
	pub fn of(status: &str, conclusion: &str) -> Self {
		let conclusion = conclusion.to_ascii_lowercase();
		match status.to_ascii_lowercase().as_str() {
			"completed" | "" => {},
			"success" => return Self::Success,
			"failure" | "error" => return Self::Failure,
			_ => return Self::Pending,
		}
		match conclusion.as_str() {
			"success" => Self::Success,
			"failure" | "timed_out" | "startup_failure" => Self::Failure,
			"cancelled" => Self::Cancelled,
			"skipped" => Self::Skipped,
			"action_required" => Self::ActionRequired,
			"" => Self::Pending,
			_ => Self::Neutral,
		}
	}

	/// Whether it is done.
	pub const fn done(self) -> bool {
		!matches!(self, Self::Pending)
	}
}

/// A pull request's state as its header shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PullStatus {
	/// Open and ready for review.
	Open,
	/// Open as a draft.
	Draft,
	/// Merged.
	Merged,
	/// Closed without merging.
	Closed,
}

impl PullStatus {
	/// From GitHub's `state` (`OPEN`, `CLOSED`, `MERGED`, any case) and
	/// draft flag.
	pub fn of(state: &str, draft: bool) -> Self {
		match state.to_ascii_uppercase().as_str() {
			"MERGED" => Self::Merged,
			"CLOSED" => Self::Closed,
			_ if draft => Self::Draft,
			_ => Self::Open,
		}
	}
}

/// An issue's state as its header shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IssueStatus {
	/// Open.
	Open,
	/// Closed as completed.
	Completed,
	/// Closed as not planned.
	NotPlanned,
}

impl IssueStatus {
	/// From GitHub's `state` and `stateReason`, any case.
	pub const fn of(state: &str, reason: &str) -> Self {
		if !state.eq_ignore_ascii_case("closed") {
			return Self::Open;
		}
		if reason.eq_ignore_ascii_case("not_planned") {
			Self::NotPlanned
		} else {
			Self::Completed
		}
	}
}

/// A reviewer someone asked for: a user or a team.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct ReviewRequest {
	/// A user's login.
	pub login: Option<String>,
	/// A team's name.
	pub name:  Option<String>,
	/// A team's slug.
	pub slug:  Option<String>,
}

impl ReviewRequest {
	/// The login, or the team's name.
	pub fn shown(&self) -> &str {
		self
			.login
			.as_deref()
			.or(self.name.as_deref())
			.or(self.slug.as_deref())
			.unwrap_or_default()
	}
}

/// A pull request's issue, or an issue's pull request, by reference.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Reference {
	/// Its number.
	pub number:     u64,
	/// Its page.
	pub url:        String,
	/// Its repository, when `gh` named it.
	pub repository: Option<RepoRef>,
}

/// A repository by owner and name, as GraphQL nests it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RepoRef {
	/// Its name.
	pub name:            String,
	/// Its owner.
	pub owner:           Option<Actor>,
	/// `owner/name`, when given.
	pub name_with_owner: Option<String>,
}

/// A card of a project (GitHub Projects) the pull request or issue is on.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct ProjectItem {
	/// The project's title.
	pub title:  String,
	/// The card's status column.
	pub status: Option<ProjectStatus>,
}

/// A project card's status.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct ProjectStatus {
	/// The column's name (`In progress`).
	pub name: String,
}

/// A comment on an issue or a pull request's conversation.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Comment {
	/// Its node id.
	pub id:                    String,
	/// Who wrote it.
	pub author:                Option<Actor>,
	/// Their role in the repository (`MEMBER`, `CONTRIBUTOR`, `NONE`).
	pub author_association:    String,
	/// Its Markdown.
	#[serde(deserialize_with = "nullable")]
	pub body:                  String,
	/// When it was written.
	pub created_at:            String,
	/// Its permalink.
	pub url:                   String,
	/// Whether it was edited.
	pub includes_created_edit: bool,
	/// Whether a maintainer hid it.
	pub is_minimized:          bool,
	/// Why (`off-topic`, `spam`, `outdated`).
	#[serde(deserialize_with = "nullable")]
	pub minimized_reason:      String,
	/// Its reactions.
	pub reaction_groups:       Vec<ReactionGroup>,
}

/// A review of a pull request, as `gh pr view` lists them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Review {
	/// Its node id.
	pub id:                 String,
	/// Who reviewed.
	pub author:             Option<Actor>,
	/// Their role in the repository.
	pub author_association: String,
	/// Its summary's Markdown.
	#[serde(deserialize_with = "nullable")]
	pub body:               String,
	/// When it was submitted.
	pub submitted_at:       Option<String>,
	/// `APPROVED`, `CHANGES_REQUESTED`, `COMMENTED`, `DISMISSED` or
	/// `PENDING`.
	pub state:              String,
	/// The commit it reviewed.
	pub commit:             Option<Oid>,
	/// Its reactions.
	pub reaction_groups:    Vec<ReactionGroup>,
}

/// A commit by id (`{ "oid": "…" }`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Oid {
	/// Its hash.
	pub oid: String,
}

/// A commit of a pull request.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Commit {
	/// Its hash.
	pub oid:              String,
	/// Its message's first line.
	pub message_headline: String,
	/// The rest of its message.
	pub message_body:     String,
	/// When it was written.
	pub authored_date:    String,
	/// When it was committed.
	pub committed_date:   String,
	/// Its authors.
	pub authors:          Vec<CommitAuthor>,
}

/// An author of a commit.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct CommitAuthor {
	/// Their GitHub login, when the email is a GitHub account's.
	#[serde(deserialize_with = "nullable")]
	pub login: String,
	/// Their name.
	pub name:  String,
	/// Their email.
	pub email: String,
}

/// A file a pull request changes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FileChange {
	/// Its path.
	pub path:        String,
	/// Lines added.
	pub additions:   u32,
	/// Lines removed.
	pub deletions:   u32,
	/// `ADDED`, `MODIFIED`, `DELETED`, `RENAMED`, `COPIED` or `CHANGED`.
	pub change_type: String,
}

/// One entry of a pull request's checks (`statusCheckRollup`): a check run
/// (an Actions job or an app's check) or a commit status.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Check {
	/// `CheckRun` or `StatusContext`.
	#[serde(rename = "__typename")]
	pub kind:          String,
	/// A check run's name (an Actions job's).
	#[serde(deserialize_with = "nullable")]
	pub name:          String,
	/// A check run's workflow, for Actions jobs.
	#[serde(deserialize_with = "nullable")]
	pub workflow_name: String,
	/// A check run's status (`COMPLETED`, `IN_PROGRESS`, `QUEUED`).
	#[serde(deserialize_with = "nullable")]
	pub status:        String,
	/// A check run's conclusion (`SUCCESS`, `FAILURE`, `SKIPPED`, …).
	#[serde(deserialize_with = "nullable")]
	pub conclusion:    String,
	/// When it started.
	pub started_at:    Option<String>,
	/// When it finished.
	pub completed_at:  Option<String>,
	/// A check run's page (an Actions job's run page).
	pub details_url:   Option<String>,
	/// A commit status's context.
	#[serde(deserialize_with = "nullable")]
	pub context:       String,
	/// A commit status's state (`SUCCESS`, `PENDING`, `FAILURE`, `ERROR`).
	#[serde(deserialize_with = "nullable")]
	pub state:         String,
	/// A commit status's page.
	pub target_url:    Option<String>,
	/// A commit status's description.
	pub description:   Option<String>,
}

impl Check {
	/// How it came out.
	pub fn outcome(&self) -> Outcome {
		if self.kind == "StatusContext" {
			Outcome::of(&self.state, "")
		} else {
			Outcome::of(&self.status, &self.conclusion)
		}
	}

	/// Its name as GitHub lists it: `Workflow / job` for Actions jobs.
	pub fn label(&self) -> String {
		if self.kind == "StatusContext" {
			return self.context.clone();
		}
		if self.workflow_name.is_empty() {
			self.name.clone()
		} else {
			format!("{} / {}", self.workflow_name, self.name)
		}
	}

	/// Its page.
	pub fn link(&self) -> Option<&str> {
		self
			.details_url
			.as_deref()
			.or(self.target_url.as_deref())
			.filter(|u| !u.is_empty())
	}
}

/// How many checks came out each way, for the merge box and list rows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
	/// Passed.
	pub success: u32,
	/// Failed or cancelled.
	pub failure: u32,
	/// Still running or queued.
	pub pending: u32,
	/// Skipped or neutral.
	pub skipped: u32,
}

impl Tally {
	/// The tally of `checks`.
	pub fn of(checks: &[Check]) -> Self {
		let mut tally = Self::default();
		for check in checks {
			match check.outcome() {
				Outcome::Success => tally.success += 1,
				Outcome::Failure | Outcome::Cancelled | Outcome::ActionRequired => tally.failure += 1,
				Outcome::Pending => tally.pending += 1,
				Outcome::Skipped | Outcome::Neutral => tally.skipped += 1,
			}
		}
		tally
	}

	/// How many there are.
	pub const fn total(self) -> u32 {
		self.success + self.failure + self.pending + self.skipped
	}

	/// The whole: failing once any failed, pending while any runs, else
	/// passing (`None` without checks).
	pub const fn outcome(self) -> Option<Outcome> {
		if self.total() == 0 {
			None
		} else if self.failure > 0 {
			Some(Outcome::Failure)
		} else if self.pending > 0 {
			Some(Outcome::Pending)
		} else {
			Some(Outcome::Success)
		}
	}
}

/// The fork a pull request comes from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HeadRepo {
	/// Its name.
	pub name:            String,
	/// `owner/name`.
	pub name_with_owner: String,
}

/// Auto-merge, once someone enabled it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AutoMerge {
	/// Who enabled it.
	pub enabled_by:   Option<Actor>,
	/// How it will merge (`MERGE`, `SQUASH`, `REBASE`).
	pub merge_method: String,
}

/// A pull request: `gh pr view --json` with [`super::query::PULL_FIELDS`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Pull {
	/// Its number.
	pub number: u64,
	/// Its title.
	pub title: String,
	/// `OPEN`, `CLOSED` or `MERGED`.
	pub state: String,
	/// Whether it is a draft.
	pub is_draft: bool,
	/// Who opened it.
	pub author: Option<Actor>,
	/// The branch it merges into.
	pub base_ref_name: String,
	/// The branch it merges.
	pub head_ref_name: String,
	/// The branch's tip.
	pub head_ref_oid: String,
	/// The fork's owner, for a pull request from a fork.
	pub head_repository_owner: Option<Actor>,
	/// The fork.
	pub head_repository: Option<HeadRepo>,
	/// Whether it comes from a fork.
	pub is_cross_repository: bool,
	/// Whether it can merge: `CLEAN`, `BLOCKED`, `BEHIND`, `DIRTY`,
	/// `UNSTABLE`, `HAS_HOOKS`, `DRAFT` or `UNKNOWN`.
	#[serde(deserialize_with = "nullable")]
	pub merge_state_status: String,
	/// `MERGEABLE`, `CONFLICTING` or `UNKNOWN`.
	#[serde(deserialize_with = "nullable")]
	pub mergeable: String,
	/// `APPROVED`, `CHANGES_REQUESTED`, `REVIEW_REQUIRED` or empty.
	#[serde(deserialize_with = "nullable")]
	pub review_decision: String,
	/// When it was opened.
	pub created_at: String,
	/// When it last changed.
	pub updated_at: String,
	/// When it was closed.
	pub closed_at: Option<String>,
	/// When it was merged.
	pub merged_at: Option<String>,
	/// Who merged it.
	pub merged_by: Option<Actor>,
	/// Its labels.
	pub labels: Vec<Label>,
	/// Its assignees.
	pub assignees: Vec<Actor>,
	/// The reviewers asked for and not yet heard.
	pub review_requests: Vec<ReviewRequest>,
	/// Its milestone.
	pub milestone: Option<Milestone>,
	/// Its page.
	pub url: String,
	/// Its description's Markdown.
	#[serde(deserialize_with = "nullable")]
	pub body: String,
	/// Lines added.
	pub additions: u32,
	/// Lines removed.
	pub deletions: u32,
	/// Files changed.
	pub changed_files: u32,
	/// The files it changes.
	pub files: Vec<FileChange>,
	/// Its commits, oldest first.
	pub commits: Vec<Commit>,
	/// Its conversation's comments.
	pub comments: Vec<Comment>,
	/// Its reviews, oldest first.
	pub reviews: Vec<Review>,
	/// Each reviewer's latest review.
	pub latest_reviews: Vec<Review>,
	/// The checks on its head commit.
	pub status_check_rollup: Vec<Check>,
	/// The issues merging it closes.
	pub closing_issues_references: Vec<Reference>,
	/// Its reactions.
	pub reaction_groups: Vec<ReactionGroup>,
	/// Auto-merge, when enabled.
	pub auto_merge_request: Option<AutoMerge>,
	/// The projects it is on.
	pub project_items: Vec<ProjectItem>,
	/// Whether maintainers may push to its branch.
	pub maintainer_can_modify: bool,
}

impl Pull {
	/// Its state as the header shows it.
	pub fn status(&self) -> PullStatus {
		PullStatus::of(&self.state, self.is_draft)
	}

	/// The branch it merges, as GitHub names a fork's: `owner:branch`.
	pub fn head_label(&self) -> String {
		match &self.head_repository_owner {
			Some(owner) if self.is_cross_repository => {
				format!("{}:{}", owner.login, self.head_ref_name)
			},
			_ => self.head_ref_name.clone(),
		}
	}
}

/// An issue: `gh issue view --json` with [`super::query::ISSUE_FIELDS`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Issue {
	/// Its number.
	pub number: u64,
	/// Its title.
	pub title: String,
	/// `OPEN` or `CLOSED`.
	pub state: String,
	/// Why it closed or reopened (`COMPLETED`, `NOT_PLANNED`, `REOPENED`).
	#[serde(deserialize_with = "nullable")]
	pub state_reason: String,
	/// Who opened it.
	pub author: Option<Actor>,
	/// When it was opened.
	pub created_at: String,
	/// When it last changed.
	pub updated_at: String,
	/// When it was closed.
	pub closed_at: Option<String>,
	/// Its labels.
	pub labels: Vec<Label>,
	/// Its assignees.
	pub assignees: Vec<Actor>,
	/// Its milestone.
	pub milestone: Option<Milestone>,
	/// Its page (a pull request's, when the number is one).
	pub url: String,
	/// Its description's Markdown.
	#[serde(deserialize_with = "nullable")]
	pub body: String,
	/// Its comments.
	pub comments: Vec<Comment>,
	/// Its reactions.
	pub reaction_groups: Vec<ReactionGroup>,
	/// The pull requests that close it once merged.
	pub closed_by_pull_requests_references: Vec<Reference>,
	/// Whether it is pinned to the repository's issues.
	pub is_pinned: bool,
	/// The projects it is on.
	pub project_items: Vec<ProjectItem>,
}

impl Issue {
	/// Its state as the header shows it.
	pub fn status(&self) -> IssueStatus {
		IssueStatus::of(&self.state, &self.state_reason)
	}

	/// Whether the number is a pull request's (GitHub answers an issue
	/// lookup of one with its page).
	pub fn is_pull(&self) -> bool {
		self.url.contains("/pull/")
	}
}

/// A team, as the REST timeline names a requested one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Team {
	/// Its name.
	pub name: String,
	/// Its slug.
	pub slug: String,
}

/// A title change.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Rename {
	/// The old title.
	pub from: String,
	/// The new one.
	pub to:   String,
}

/// A git identity with a date (a commit's author or committer).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct GitPerson {
	/// Their name.
	pub name:  String,
	/// Their email.
	pub email: String,
	/// When.
	pub date:  Option<String>,
}

/// Where a cross-reference came from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct EventSource {
	/// The issue or pull request that mentioned this one.
	pub issue: Option<SourceIssue>,
}

/// The issue or pull request of a cross-reference.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct SourceIssue {
	/// Its number.
	pub number:       u64,
	/// Its title.
	pub title:        String,
	/// Its page.
	pub html_url:     String,
	/// `open` or `closed`.
	pub state:        String,
	/// Present when it is a pull request.
	pub pull_request: Option<serde_json::Value>,
	/// Its repository.
	pub repository:   Option<FullName>,
}

/// A repository as the REST API names it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct FullName {
	/// `owner/name`.
	pub full_name: String,
}

/// A dismissed review, as its `review_dismissed` event tells it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Dismissal {
	/// The review's state before (`approved`, `changes_requested`).
	pub state:             String,
	/// Why.
	pub dismissal_message: Option<String>,
}

/// One entry of an issue's or pull request's timeline (REST
/// `issues/N/timeline`): a comment, a review, a commit or an event.
///
/// One struct for every kind: `event` says which (`commented`,
/// `reviewed`, `committed`, `labeled`, `assigned`, `review_requested`,
/// `closed`, `reopened`, `merged`, `renamed`, `cross-referenced`,
/// `head_ref_force_pushed`, `ready_for_review`, `convert_to_draft`,
/// `milestoned`, …) and the fields it fills.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Event {
	/// What happened.
	#[serde(deserialize_with = "nullable")]
	pub event:              String,
	/// A comment's or review's id.
	pub id:                 Option<u64>,
	/// Who did it (events).
	pub actor:              Option<Actor>,
	/// Who wrote it (comments, reviews).
	pub user:               Option<Actor>,
	/// When (events, comments).
	pub created_at:         Option<String>,
	/// When a review was submitted.
	pub submitted_at:       Option<String>,
	/// When a comment last changed (a later time than `created_at`: it
	/// was edited).
	pub updated_at:         Option<String>,
	/// A comment's or review's Markdown.
	pub body:               Option<String>,
	/// A review's state (`approved`, `changes_requested`, `commented`,
	/// `dismissed`).
	pub state:              Option<String>,
	/// Why it closed (`completed`, `not_planned`).
	pub state_reason:       Option<String>,
	/// A comment's or review's permalink.
	pub html_url:           Option<String>,
	/// The author's role in the repository.
	pub author_association: Option<String>,
	/// The label added or removed.
	pub label:              Option<Label>,
	/// Who was assigned or unassigned.
	pub assignee:           Option<Actor>,
	/// Who was asked to review.
	pub requested_reviewer: Option<Actor>,
	/// The team asked to review.
	pub requested_team:     Option<Team>,
	/// The title change.
	pub rename:             Option<Rename>,
	/// The milestone set or cleared.
	pub milestone:          Option<Milestone>,
	/// Where a cross-reference came from.
	pub source:             Option<EventSource>,
	/// The commit an event names (a merge's, a reference's, a review's).
	pub commit_id:          Option<String>,
	/// A pushed commit's hash.
	pub sha:                Option<String>,
	/// A pushed commit's message.
	pub message:            Option<String>,
	/// A pushed commit's author.
	pub author:             Option<GitPerson>,
	/// A comment's reactions.
	pub reactions:          Option<RestReactions>,
	/// A dismissed review.
	pub dismissed_review:   Option<Dismissal>,
	/// Why the conversation was locked.
	pub lock_reason:        Option<String>,
}

impl Event {
	/// Who did it: the actor, the author, else the commit's author's name.
	pub fn who(&self) -> String {
		self
			.actor
			.as_ref()
			.or(self.user.as_ref())
			.map(|a| a.shown().to_owned())
			.or_else(|| self.author.as_ref().map(|a| a.name.clone()))
			.unwrap_or_default()
	}

	/// When it happened.
	pub fn when(&self) -> Option<&str> {
		self
			.created_at
			.as_deref()
			.or(self.submitted_at.as_deref())
			.or_else(|| self.author.as_ref()?.date.as_deref())
	}
}

/// A comment on a line or file of a pull request's diff (REST
/// `pulls/N/comments`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct ReviewComment {
	/// Its id.
	pub id:                     u64,
	/// The review it belongs to.
	pub pull_request_review_id: Option<u64>,
	/// The comment it answers, in a thread.
	pub in_reply_to_id:         Option<u64>,
	/// Who wrote it.
	pub user:                   Option<Actor>,
	/// Its Markdown.
	#[serde(deserialize_with = "nullable")]
	pub body:                   String,
	/// The file.
	pub path:                   String,
	/// Its last line in the current diff; `None` once outdated.
	pub line:                   Option<u32>,
	/// Its last line in the diff it was written on.
	pub original_line:          Option<u32>,
	/// Its first line, for a comment on several.
	pub start_line:             Option<u32>,
	/// Its first line in the diff it was written on.
	pub original_start_line:    Option<u32>,
	/// `RIGHT` (new lines) or `LEFT` (removed ones).
	pub side:                   Option<String>,
	/// The diff around its lines, ending at its last.
	#[serde(deserialize_with = "nullable")]
	pub diff_hunk:              String,
	/// When it was written.
	#[serde(deserialize_with = "nullable")]
	pub created_at:             String,
	/// Its permalink.
	#[serde(deserialize_with = "nullable")]
	pub html_url:               String,
	/// The author's role in the repository.
	#[serde(deserialize_with = "nullable")]
	pub author_association:     String,
	/// Its reactions.
	pub reactions:              Option<RestReactions>,
	/// `line` or `file`.
	pub subject_type:           Option<String>,
}

impl ReviewComment {
	/// Whether the lines it was on are gone from the current diff.
	pub const fn outdated(&self) -> bool {
		self.line.is_none() && self.original_line.is_some()
	}

	/// Where it sits: `path:12` or `path:10-12`.
	pub fn place(&self) -> String {
		let end = self.line.or(self.original_line);
		let start = self.start_line.or(self.original_start_line);
		let mut out = self.path.clone();
		match (start, end) {
			(Some(start), Some(end)) if start != end => {
				let _ = write!(out, ":{start}-{end}");
			},
			(_, Some(end)) => {
				let _ = write!(out, ":{end}");
			},
			_ => {},
		}
		out
	}
}

/// What a list shows: one item.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Item {
	/// It is a pull request (else an issue).
	pub pull:       bool,
	/// Its number.
	pub number:     u64,
	/// Its title.
	pub title:      String,
	/// Its page.
	pub url:        String,
	/// `OPEN`, `CLOSED` or `MERGED`.
	pub state:      String,
	/// An issue's close reason (`COMPLETED`, `NOT_PLANNED`).
	pub reason:     String,
	/// A draft pull request.
	pub draft:      bool,
	/// Who opened it.
	pub author:     Option<Actor>,
	/// When it was opened.
	pub created_at: String,
	/// When it last changed.
	pub updated_at: String,
	/// When it was closed.
	pub closed_at:  Option<String>,
	/// When it was merged.
	pub merged_at:  Option<String>,
	/// Its labels.
	pub labels:     Vec<Label>,
	/// Its assignees.
	pub assignees:  Vec<Actor>,
	/// How many comments its conversation has.
	pub comments:   u32,
	/// A pull request's review decision (`APPROVED`, `CHANGES_REQUESTED`,
	/// `REVIEW_REQUIRED`, empty).
	pub review:     String,
	/// A pull request's checks: their rollup's state (`SUCCESS`,
	/// `FAILURE`, `PENDING`, `ERROR`, `EXPECTED`).
	pub checks:     Option<String>,
	/// A pull request's branch.
	pub head:       String,
	/// The branch it merges into.
	pub base:       String,
	/// Its milestone's title.
	pub milestone:  Option<String>,
	/// An issue's pull requests that close it.
	pub linked:     u32,
}

impl Item {
	/// Its pull request state (pull requests only).
	pub fn pull_status(&self) -> PullStatus {
		PullStatus::of(&self.state, self.draft)
	}

	/// Its issue state (issues only).
	pub fn issue_status(&self) -> IssueStatus {
		IssueStatus::of(&self.state, &self.reason)
	}
}

/// One page of a list: its items, how many match each state and where the
/// next page starts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
	/// The items, in GitHub's order.
	pub items:  Vec<Item>,
	/// How many match the search.
	pub total:  u32,
	/// How many open ones match the search's other terms.
	pub open:   u32,
	/// How many closed ones do.
	pub closed: u32,
	/// The cursor of the page after this one; `None` at the end.
	pub next:   Option<String>,
}

/// A commit as a run's head names it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct HeadCommit {
	/// Its message.
	pub message: String,
	/// Its author.
	pub author:  Option<GitPerson>,
}

/// A pull request a run is for, by number.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct PullNumber {
	/// Its number.
	pub number: u64,
}

/// An Actions workflow run (REST `actions/runs`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Run {
	/// Its id.
	pub id:               u64,
	/// Its workflow's name.
	pub name:             Option<String>,
	/// Its title: the commit's or pull request's.
	#[serde(deserialize_with = "nullable")]
	pub display_title:    String,
	/// Its number among its workflow's runs.
	pub run_number:       u64,
	/// Which attempt this is.
	pub run_attempt:      u32,
	/// What triggered it (`push`, `pull_request`, `schedule`, …).
	#[serde(deserialize_with = "nullable")]
	pub event:            String,
	/// `queued`, `in_progress`, `completed`, `waiting`, …
	#[serde(deserialize_with = "nullable")]
	pub status:           String,
	/// `success`, `failure`, `cancelled`, … once completed.
	#[serde(deserialize_with = "nullable")]
	pub conclusion:       String,
	/// The branch.
	pub head_branch:      Option<String>,
	/// The commit.
	#[serde(deserialize_with = "nullable")]
	pub head_sha:         String,
	/// The workflow file (`.github/workflows/ci.yml`).
	#[serde(deserialize_with = "nullable")]
	pub path:             String,
	/// Its workflow's id.
	pub workflow_id:      u64,
	/// Who triggered it first.
	pub actor:            Option<Actor>,
	/// Who triggered this attempt.
	pub triggering_actor: Option<Actor>,
	/// When it was created.
	#[serde(deserialize_with = "nullable")]
	pub created_at:       String,
	/// When it last changed.
	#[serde(deserialize_with = "nullable")]
	pub updated_at:       String,
	/// When this attempt started.
	pub run_started_at:   Option<String>,
	/// Its page.
	#[serde(deserialize_with = "nullable")]
	pub html_url:         String,
	/// The commit it ran on.
	pub head_commit:      Option<HeadCommit>,
	/// The pull requests it ran for.
	#[serde(deserialize_with = "nullable")]
	pub pull_requests:    Vec<PullNumber>,
	/// The repository its commit is in (a fork's, for a fork's pull
	/// request).
	pub head_repository:  Option<FullName>,
}

impl Run {
	/// How it came out.
	pub fn outcome(&self) -> Outcome {
		Outcome::of(&self.status, &self.conclusion)
	}
}

/// One page of runs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Runs {
	/// How many runs match.
	pub total_count:   u32,
	/// These runs, newest first.
	pub workflow_runs: Vec<Run>,
}

/// A workflow of a repository.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Workflow {
	/// Its id.
	pub id:    u64,
	/// Its name.
	pub name:  String,
	/// Its file (`.github/workflows/ci.yml`).
	pub path:  String,
	/// `active`, `disabled_manually`, …
	pub state: String,
}

impl Workflow {
	/// Its file's name (`ci.yml`), how a run filter names it.
	pub fn file(&self) -> &str {
		self.path.rsplit('/').next().unwrap_or(&self.path)
	}
}

/// A step of a job.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Step {
	/// Its name.
	pub name:         String,
	/// `queued`, `in_progress` or `completed`.
	pub status:       String,
	/// How it came out, once completed.
	#[serde(deserialize_with = "nullable")]
	pub conclusion:   String,
	/// Its number in the job, from 1.
	pub number:       u32,
	/// When it started.
	pub started_at:   Option<String>,
	/// When it finished.
	pub completed_at: Option<String>,
}

impl Step {
	/// How it came out.
	pub fn outcome(&self) -> Outcome {
		Outcome::of(&self.status, &self.conclusion)
	}
}

/// A job of a run.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Job {
	/// Its id.
	pub id:           u64,
	/// Its run.
	pub run_id:       u64,
	/// Its name.
	pub name:         String,
	/// `queued`, `in_progress`, `completed`, `waiting`, …
	pub status:       String,
	/// How it came out, once completed.
	#[serde(deserialize_with = "nullable")]
	pub conclusion:   String,
	/// When it started.
	pub started_at:   Option<String>,
	/// When it finished.
	pub completed_at: Option<String>,
	/// Its page.
	pub html_url:     Option<String>,
	/// The runner it ran on.
	pub runner_name:  Option<String>,
	/// The labels its runner was picked by.
	#[serde(deserialize_with = "nullable")]
	pub labels:       Vec<String>,
	/// Its steps.
	#[serde(deserialize_with = "nullable")]
	pub steps:        Vec<Step>,
}

impl Job {
	/// How it came out.
	pub fn outcome(&self) -> Outcome {
		Outcome::of(&self.status, &self.conclusion)
	}
}

/// An artifact a run uploaded.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Artifact {
	/// Its id.
	pub id:            u64,
	/// Its name.
	pub name:          String,
	/// Its size.
	pub size_in_bytes: u64,
	/// Whether it expired (no longer downloads).
	pub expired:       bool,
	/// When it was uploaded.
	pub created_at:    Option<String>,
	/// When it expires.
	pub expires_at:    Option<String>,
}

/// An annotation a job left: an error, warning or notice on a file's lines.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Annotation {
	/// The file (empty when on none).
	pub path:             String,
	/// Its first line.
	pub start_line:       u32,
	/// Its last line.
	pub end_line:         u32,
	/// `failure`, `warning` or `notice`.
	pub annotation_level: String,
	/// What it says.
	pub message:          String,
	/// Its title.
	pub title:            Option<String>,
}

/// A run with its jobs, artifacts and its finished jobs' annotations.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunDetail {
	/// The run.
	pub run:         Run,
	/// Its jobs, in order.
	pub jobs:        Vec<Job>,
	/// What it uploaded.
	pub artifacts:   Vec<Artifact>,
	/// The annotations, by the job that left them.
	pub annotations: Vec<(u64, Annotation)>,
}

/// One step's part of a job's log.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StepLog {
	/// The step's name as the log names it (`Run cargo test`).
	pub name:  String,
	/// Its lines: each `2026-12-20T17:55:17.0169596Z text`, the timestamp
	/// kept for the view to show or drop.
	pub lines: Vec<String>,
}

/// A job's log, split by step.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JobLog {
	/// Each step's lines, in order.
	pub steps: Vec<StepLog>,
}

impl JobLog {
	/// The log `gh run view --log --job` prints: a line per log line,
	/// `job<TAB>step<TAB>line`, steps in order.
	pub fn parse(text: &str) -> Self {
		let mut steps: Vec<StepLog> = Vec::new();
		for line in text.lines() {
			let mut parts = line.splitn(3, '\t');
			let (Some(_job), Some(step), Some(rest)) = (parts.next(), parts.next(), parts.next())
			else {
				continue;
			};
			let rest = rest.trim_start_matches('\u{feff}');
			match steps.last_mut() {
				Some(last) if last.name == step => last.lines.push(rest.to_owned()),
				_ => steps.push(StepLog { name: step.to_owned(), lines: vec![rest.to_owned()] }),
			}
		}
		Self { steps }
	}
}

/// Seconds since the Unix epoch of ISO 8601 time `iso`
/// (`2026-12-20T17:55:17Z`, fractions and `±hh:mm` offsets allowed).
pub fn epoch(iso: &str) -> Option<i64> {
	let iso = iso.trim();
	let (date, time) = iso.split_once(['T', ' '])?;
	let mut date = date.splitn(3, '-');
	let year: i64 = date.next()?.parse().ok()?;
	let month: u32 = date.next()?.parse().ok()?;
	let day: u32 = date.next()?.parse().ok()?;
	if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
		return None;
	}
	let (clock, offset) = match time.find(['Z', 'z', '+', '-']) {
		Some(at) => time.split_at(at),
		None => (time, ""),
	};
	let mut clock = clock.splitn(3, ':');
	let hour: i64 = clock.next()?.parse().ok()?;
	let minute: i64 = clock.next()?.parse().ok()?;
	let second: i64 = clock
		.next()
		.map_or(Some(0), |s| s.split('.').next()?.parse().ok())?;
	let offset = match offset.as_bytes().first() {
		None | Some(b'Z' | b'z') => 0,
		Some(&sign) => {
			let (h, m) = offset[1..]
				.split_once(':')
				.unwrap_or_else(|| (&offset[1..], "0"));
			let secs = h.parse::<i64>().ok()? * 3600 + m.parse::<i64>().ok()? * 60;
			if sign == b'-' { -secs } else { secs }
		},
	};
	let days = stencil_kit::components::meter::days_from_civil(year, month, day);
	Some(days * 86_400 + hour * 3600 + minute * 60 + second - offset)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn times_read_in_every_spelling_github_uses() {
		assert_eq!(epoch("1970-01-01T00:00:00Z"), Some(0));
		assert_eq!(epoch("2026-12-20T17:55:17Z"), Some(1_797_789_317));
		assert_eq!(epoch("2026-12-20T17:55:17.0169596Z"), Some(1_797_789_317));
		assert_eq!(epoch("2026-12-20T18:55:17+01:00"), Some(1_797_789_317));
		assert_eq!(epoch("2026-12-20T12:55:17-05:00"), Some(1_797_789_317));
		assert_eq!(epoch("2026-13-20T17:55:17Z"), None);
		assert_eq!(epoch("yesterday"), None);
	}

	#[test]
	fn outcomes_read_both_apis_and_commit_statuses() {
		assert_eq!(Outcome::of("COMPLETED", "SUCCESS"), Outcome::Success);
		assert_eq!(Outcome::of("completed", "timed_out"), Outcome::Failure);
		assert_eq!(Outcome::of("in_progress", ""), Outcome::Pending);
		assert_eq!(Outcome::of("QUEUED", ""), Outcome::Pending);
		assert_eq!(Outcome::of("completed", "action_required"), Outcome::ActionRequired);
		assert_eq!(Outcome::of("completed", "stale"), Outcome::Neutral);
		// A commit status's state stands in for the status.
		assert_eq!(Outcome::of("ERROR", ""), Outcome::Failure);
		assert_eq!(Outcome::of("PENDING", ""), Outcome::Pending);
		assert_eq!(Outcome::of("SUCCESS", ""), Outcome::Success);
	}

	#[test]
	fn a_tally_fails_on_any_failure_and_waits_on_any_pending() {
		let check = |status: &str, conclusion: &str| Check {
			kind: String::from("CheckRun"),
			status: status.to_owned(),
			conclusion: conclusion.to_owned(),
			..Check::default()
		};
		let passing = [check("COMPLETED", "SUCCESS"), check("COMPLETED", "SKIPPED")];
		assert_eq!(Tally::of(&passing).outcome(), Some(Outcome::Success));
		let running = [check("COMPLETED", "SUCCESS"), check("IN_PROGRESS", "")];
		assert_eq!(Tally::of(&running).outcome(), Some(Outcome::Pending));
		let failing = [check("IN_PROGRESS", ""), check("COMPLETED", "CANCELLED")];
		assert_eq!(Tally::of(&failing).outcome(), Some(Outcome::Failure));
		assert_eq!(Tally::of(&[]).outcome(), None);
	}

	#[test]
	fn job_logs_split_at_step_changes() {
		let text = "build\tSet up job\t\u{feff}2026-12-20T17:55:17.01Z Runner 2.338\nbuild\tSet up \
		            job\t2026-12-20T17:55:17.02Z Image ubuntu\nbuild\tRun cargo \
		            test\t2026-12-20T17:55:18.00Z test ok\nnot a log line\n";
		let log = JobLog::parse(text);
		assert_eq!(log.steps.len(), 2);
		assert_eq!(log.steps[0].name, "Set up job");
		assert_eq!(log.steps[0].lines, [
			"2026-12-20T17:55:17.01Z Runner 2.338",
			"2026-12-20T17:55:17.02Z Image ubuntu"
		]);
		assert_eq!(log.steps[1].lines, ["2026-12-20T17:55:18.00Z test ok"]);
	}

	#[test]
	fn review_comments_name_their_lines() {
		let comment = ReviewComment {
			path: String::from("src/a.rs"),
			line: Some(12),
			start_line: Some(10),
			..ReviewComment::default()
		};
		assert_eq!(comment.place(), "src/a.rs:10-12");
		assert!(!comment.outdated());
		let gone = ReviewComment {
			path: String::from("src/a.rs"),
			original_line: Some(4),
			..ReviewComment::default()
		};
		assert_eq!(gone.place(), "src/a.rs:4");
		assert!(gone.outdated());
	}

	#[test]
	fn a_pull_request_reads_from_gh_with_nulls() {
		let json = r#"{"number":91,"title":"feat: icons","state":"OPEN","isDraft":false,
			"author":{"login":"ada","is_bot":false,"name":"Ada"},"mergedBy":null,
			"milestone":null,"body":null,"reviewDecision":"","autoMergeRequest":null,
			"statusCheckRollup":[{"__typename":"StatusContext","context":"ci/lint","state":"ERROR",
			"targetUrl":"https://ci.example/1"}],
			"reactionGroups":[{"content":"EYES","users":{"totalCount":2}}],
			"headRepositoryOwner":{"login":"ada"},"isCrossRepository":true,"headRefName":"icons"}"#;
		let pull: Pull = serde_json::from_str(json).expect("reads");
		assert_eq!(pull.status(), PullStatus::Open);
		assert_eq!(pull.body, "");
		assert_eq!(pull.head_label(), "ada:icons");
		assert_eq!(pull.status_check_rollup[0].outcome(), Outcome::Failure);
		assert_eq!(pull.status_check_rollup[0].link(), Some("https://ci.example/1"));
		assert_eq!(reactions(&pull.reaction_groups), [(Reaction::Eyes, 2)]);
	}
}
