//! A GitHub block's lists: a repository's pull requests and issues, and its
//! Actions runs.
//!
//! Pull requests and issues sit under a filter bar (the state switch with
//! its counts, GitHub's search terms) as two-line rows: the state glyph,
//! the title with its labels, who opened it and when; on the right the
//! checks, the review decision, linked pull requests, the milestone, the
//! assignees and the comment count. Runs have a workflows sidebar (a menu
//! in narrow panes), a status switch and branch and actor fields over rows
//! of outcome, title, workflow and trigger, branch and timing.
//!
//! Rows are links (`data-href`): a click opens the page in the block. With
//! the list focused ↑/↓, Home and End move a neutral selection plate, ⏎
//! opens the selected row and `/` goes to the search (a run list's branch
//! field). `Show more` asks GitHub for the next page and appends it.

use std::borrow::Cow;

use stencil_hash::{HashMap, HashSet};
use stencil_i18n::tr;
use stencil_kit::MenuItem;
use stencil_ui::{
	Document, Event, Key, NodeId, RetainedComponent, ScrollBehavior, ScrollBlock, Tag, ui,
};
use tern_icons::Icon;

use super::{FRESH_LIST, FRESH_LIVE, GitHubView, Tern, parts};
use crate::{
	github::{
		Fail, Query, Repo, RunFilter, State as Which, Target,
		model::{Found, Item, Outcome, PullStatus, Run, Runs, Workflow},
	},
	view::git::avatar::AuthorAvatar,
};

/// The lists' own state (`GitHubView::list`), kept per list the block
/// showed so Back finds one as it was: the pages asked past the first and
/// the selected row.
#[derive(Default)]
pub(super) struct State {
	/// Each list's pages and selection.
	marks: HashMap<Target, Mark>,
	/// The list drawn last: another one starts scrolled to its top.
	drawn: Option<Target>,
}

/// One list's pages and selection.
#[derive(Clone, Debug, Default)]
struct Mark {
	/// The cursors of the pull request or issue pages asked past the first.
	after: Vec<String>,
	/// How many pages of runs are asked past the first.
	more:  u32,
	/// The selected row: an item's number, a run's id.
	cur:   Option<u64>,
}

/// Draws list `target` into `host` for GitHub block `id`.
pub(super) fn sync(app: &mut Tern, id: u64, host: NodeId, target: &Target) {
	match target {
		Target::Pulls { repo, state, query } | Target::Issues { repo, state, query } => {
			items(app, id, host, target, repo, *state, query);
		},
		Target::Runs { repo, filter } => runs(app, id, host, target, repo, filter),
		_ => {},
	}
}

/// `target`'s mark, and whether `target` is not the list drawn last (which
/// it becomes).
fn arrive(app: &mut Tern, id: u64, target: &Target) -> (Mark, bool) {
	let Some(view) = app.stage.registered_mut::<GitHubView>(id) else {
		return (Mark::default(), false);
	};
	let fresh = view.list.drawn.as_ref() != Some(target);
	if fresh {
		view.list.drawn = Some(target.clone());
	}
	(view.list.marks.get(target).cloned().unwrap_or_default(), fresh)
}

/// Changes `target`'s mark in GitHub block `id`.
fn update(app: &mut Tern, id: u64, target: &Target, change: impl FnOnce(&mut Mark)) {
	if let Some(view) = app.stage.registered_mut::<GitHubView>(id) {
		change(view.list.marks.entry(target.clone()).or_default());
	}
}

/// After drawing a list: back at its top when it is another list than
/// before, and the list takes the keys when its pane is the focused one and
/// nothing inside the block holds them (the block itself, or nothing once
/// the page before went away).
fn settle(app: &mut Tern, id: u64, scroller: NodeId, fresh: bool) {
	if fresh {
		app.ui
			.scroll_to(scroller, 0.0, 0.0, ScrollBehavior::Instant);
	}
	let Some(root) = app.stage.registered_mut::<GitHubView>(id).map(|v| v.root) else {
		return;
	};
	let focused = app.ui.focused();
	if app.session.focused().is_some_and(|p| p.id == id)
		&& (focused.is_none() || focused == Some(root))
	{
		app.ui.focus(scroller);
	}
}

/// What ends a list after its rows.
#[derive(Clone)]
enum Tail {
	/// Nothing: every row is in.
	End,
	/// More rows GitHub has: the cursor or page number `Show more` asks.
	More(Option<String>, u32),
	/// A page being asked.
	Loading,
	/// A page that failed: `gh`'s message, and the query to ask again.
	Failed(String, Query),
}

/// What a failure says, for an inline error.
fn fail_text(fail: &Fail) -> String {
	match fail {
		Fail::Gh(why) => why.trim().to_owned(),
		Fail::NoGh => tr!("github.note.no_gh").into_owned(),
		Fail::SignedOut => tr!("github.note.signed_out").into_owned(),
		Fail::Unavailable => tr!("github.note.unavailable").into_owned(),
	}
}

/// How `query` ended up when it has no answer: being asked, or failed.
fn pending(app: &Tern, query: &Query) -> Tail {
	match app.github.slot(query).and_then(|s| s.fail.as_ref()) {
		Some(fail) => Tail::Failed(fail_text(fail), query.clone()),
		None => Tail::Loading,
	}
}

/// Asks `query` again (a Try again button).
fn retry(doc: &mut Document, query: &Query) {
	let query = query.clone();
	crate::view::defer(doc, move |app| {
		app.github.reload(&query);
		app.render();
	});
}

/// Shows `target` in GitHub block `id` (a filter's change).
fn go(doc: &mut Document, id: u64, target: Target) {
	crate::view::defer(doc, move |app| super::navigate(app, id, target));
}

/// A list's filter field: the search (a run list's branch), or a run
/// list's actor.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
	/// `.gl-q`.
	Search,
	/// `.gl-a`.
	Actor,
}

/// What a list's controls ask for.
#[derive(Clone)]
enum ListAction {
	/// Show this list (a state, status or workflow choice, Clear).
	Go(Target),
	/// Apply a field's text.
	Apply(Field, String),
	/// Open the workflow menu under this button.
	Flows(NodeId),
	/// Ask this failed query again.
	Retry(Query),
}

/// Receives list `target`'s actions on its root `root` in GitHub block
/// `id`.
fn receive(app: &mut Tern, id: u64, root: NodeId, target: &Target) {
	let target = target.clone();
	app.ui.on_action::<ListAction>(root, move |doc, action| {
		match action {
			ListAction::Go(to) => go(doc, id, to.clone()),
			ListAction::Apply(field, text) => go(doc, id, applied(&target, *field, text.clone())),
			ListAction::Flows(anchor) => {
				let (anchor, target) = (*anchor, target.clone());
				crate::view::defer(doc, move |app| workflow_menu(app, id, anchor, &target));
			},
			ListAction::Retry(query) => retry(doc, query),
		}
		true
	});
}

/// List `target` with `field`'s text `text`: a search's terms, a run
/// list's branch or actor.
fn applied(target: &Target, field: Field, text: String) -> Target {
	match (target, field) {
		(Target::Runs { .. }, Field::Search) => with_filter(target, |f| f.branch = text),
		(Target::Runs { .. }, Field::Actor) => with_filter(target, |f| f.actor = text),
		_ => with_query(target, text),
	}
}

// ---------- pull requests and issues

/// A pull request or issue row, ready to draw.
struct ItemRow {
	number:    u64,
	url:       String,
	icon:      Icon,
	tone:      &'static str,
	state:     String,
	title:     String,
	/// Name and CSS color of each label.
	labels:    Vec<(String, Option<String>)>,
	meta:      String,
	/// The date `meta`'s time is, for its tooltip.
	when:      String,
	/// The checks' glyph, tone and words.
	checks:    Option<(Icon, &'static str, String)>,
	/// The review decision's tone and words.
	review:    Option<(&'static str, String)>,
	linked:    u32,
	milestone: String,
	people:    Vec<AuthorAvatar>,
	/// Every assignee's login, for the stack's name.
	assigned:  String,
	comments:  u32,
}

/// Which of the right side's columns a list's rows use: a column none
/// uses goes, so the others line up without gaps.
#[derive(Clone, Copy)]
#[allow(clippy::struct_excessive_bools, reason = "one flag per column")]
struct Columns {
	checks:    bool,
	review:    bool,
	linked:    bool,
	milestone: bool,
	people:    bool,
	comments:  bool,
}

impl Columns {
	/// The columns `rows` use.
	fn of(rows: &[ItemRow]) -> Self {
		let any = |f: fn(&ItemRow) -> bool| rows.iter().any(f);
		Self {
			checks:    any(|r| r.checks.is_some()),
			review:    any(|r| r.review.is_some()),
			linked:    any(|r| r.linked > 0),
			milestone: any(|r| !r.milestone.is_empty()),
			people:    any(|r| !r.people.is_empty()),
			comments:  any(|r| r.comments > 0),
		}
	}
}

/// One choice of the state switch.
struct Choice {
	label:  String,
	count:  Option<u32>,
	on:     bool,
	target: Target,
}

/// Draws a pull request or issue list: `repo`'s ones in `state` matching
/// `query`.
#[allow(clippy::too_many_lines, reason = "one list's markup")]
fn items(
	app: &mut Tern,
	id: u64,
	host: NodeId,
	target: &Target,
	repo: &Repo,
	state: Which,
	query: &str,
) {
	let pulls = matches!(target, Target::Pulls { .. });
	let now = app.ui.now;
	let (mark, fresh) = arrive(app, id, target);
	let page = |after: Option<String>| Query::Search {
		repo: repo.clone(),
		pulls,
		state,
		query: query.to_owned(),
		after,
	};
	for cursor in &mark.after {
		app.github
			.want(&page(Some(cursor.clone())), now, FRESH_LIST);
	}
	let Some(first) = app.github.get::<Found>(&page(None)) else {
		return;
	};
	let (open, closed) = (first.open, first.closed);
	let mut seen = HashSet::default();
	let mut rows = Vec::new();
	let mut next = first.next.clone();
	let mut add = |app: &Tern, found: &[Item], rows: &mut Vec<ItemRow>| {
		for item in found {
			if seen.insert(item.number) {
				rows.push(item_row(app, item));
			}
		}
	};
	add(app, &first.items, &mut rows);
	let mut tail = Tail::End;
	for cursor in &mark.after {
		let q = page(Some(cursor.clone()));
		let Some(found) = app.github.get::<Found>(&q) else {
			tail = pending(app, &q);
			break;
		};
		add(app, &found.items, &mut rows);
		next.clone_from(&found.next);
	}
	if matches!(tail, Tail::End)
		&& let Some(cursor) = next.filter(|c| !mark.after.contains(c))
	{
		tail = Tail::More(Some(cursor), 0);
	}
	let choices = choices(target, repo, state, query, open, closed);
	let section = if pulls {
		tr!("github.section.pulls")
	} else {
		tr!("github.section.issues")
	};
	let placeholder = if pulls {
		tr!("github_list.search_pulls")
	} else {
		tr!("github_list.search_issues")
	};
	let (empty_icon, empty) = empty_words(pulls, state, query);
	let cur = mark.cur.filter(|n| rows.iter().any(|r| r.number == *n));
	let cols = Columns::of(&rows);
	let cleared = with_query(target, String::new());
	let bare = query.is_empty();
	let more_target = target.clone();
	let tail_do = tail.clone();
	let keys_target = target.clone();
	let (mut root, mut scroller) = (NodeId::default(), NodeId::default());
	ui!(retain &mut app.ui, host =>
		<div class="gl gl-items" ref={&mut root}>
			<div class="gl-bar">
				<div class="seg mode-seg sm gl-states" role="radiogroup"
					aria-label={tr!("github_list.states")}>
					for (i, c) in choices.iter().enumerate(), key = i {
						<button type="button" role="radio" class:on={c.on}
							aria-checked={if c.on { "true" } else { "false" }}
							on:click={ListAction::Go(c.target.clone())}>
							<span class="gl-sl">{c.label.clone()}</span>
							if let Some(n) = c.count {
								<span class="gl-n">{n.to_string()}</span>
							}
						</button>
					}
				</div>
				<label class="gl-search">
					<i:search/>
					<input class="gl-q" type="search" placeholder={placeholder.clone()}
						aria-label={placeholder.clone()} spellcheck="false" autocomplete="off"
						autocapitalize="off" value:sync={query}
						on:keydown={|doc: &mut Document, ev: &mut Event| field_keys(doc, ev, Field::Search)}/>
					<button class="icon-btn gl-clear" class:gone={bare} type="button"
						aria-label={tr!("github_list.clear_search")} title={tr!("github_list.clear_search")}
						on:click={ListAction::Go(cleared.clone())}><i:x/></button>
				</label>
			</div>
			<div class="gl-rows" ref={&mut scroller} tabindex="0" role="listbox" aria-label={section.clone()}
				on:keydown={move |doc: &mut Document, ev: &mut Event| list_keys(doc, ev, id, &keys_target)}>
				for row in &rows, key = row.number {
					<div class="gl-row gl-item" class:cur={cur == Some(row.number)} role="option"
						aria-selected={if cur == Some(row.number) { "true" } else { "false" }}
						data-key={row.number.to_string()} data-href={row.url.clone()}>
						<span class={format!("gh-tone gl-glyph {}", row.tone)} role="img"
							aria-label={row.state.clone()}><i:{row.icon}/></span>
						<div class="gl-main">
							<div class="gl-title">
								<span class="gl-t">{row.title.clone()}</span>
								for (name, color) in &row.labels, key = name.clone() {
									<span class="gh-label" style:--tc={color.as_ref()}>{name.clone()}</span>
								}
							</div>
							<div class="gl-meta" title={row.when.clone()}>{row.meta.clone()}</div>
						</div>
						<div class="gl-side">
							<span class="gl-c gl-checks" class:gone={!cols.checks}>
								if let Some((icon, tone, words)) = &row.checks {
									<span class={format!("gh-tone {tone}")} role="img"
										aria-label={words.clone()} title={words.clone()}><i:{*icon}/></span>
								}
							</span>
							<span class="gl-c gl-rv" class:gone={!cols.review}>
								if let Some((tone, words)) = &row.review {
									<span class={format!("gl-review {tone}")}>{words.clone()}</span>
								}
							</span>
							<span class="gl-c gl-linked" class:gone={!cols.linked}>
								if row.linked > 0 {
									<span class="gl-fact" aria-label={tr!("github_list.linked", count = row.linked)}>
										<i:pull-request/><span class="gh-num">{row.linked.to_string()}</span>
									</span>
								}
							</span>
							<span class="gl-c gl-milestone" class:gone={!cols.milestone}>
								if !row.milestone.is_empty() {
									<span class="gl-fact"><i:milestone/>
										<span class="gl-ms">{row.milestone.clone()}</span></span>
								}
							</span>
							<span class="gl-c gl-people" class:gone={!cols.people}
								aria-label={row.assigned.clone()}>
								for (i, av) in row.people.iter().enumerate(), key = i {
									<AuthorAvatar props={av.clone()}/>
								}
							</span>
							<span class="gl-c gl-comments" class:gone={!cols.comments}>
								if row.comments > 0 {
									<span class="gl-fact"
										aria-label={tr!("github_list.comments", count = row.comments)}>
										<i:message/><span class="gh-num">{row.comments.to_string()}</span>
									</span>
								}
							</span>
						</div>
					</div>
				}
				<TailView props={tail.show()} on:action={move |doc, _, _: &TailPress| {
					tail_press(doc, id, &more_target, &tail_do);
					true
				}}/>
				<div class="gl-empty" class:gone={!rows.is_empty() || !matches!(tail, Tail::End)}>
					<span class="gl-empty-ico" aria-hidden="true"><i:{empty_icon}/></span>
					<div class="gl-empty-t">{empty.clone()}</div>
					<button class="btn sm" class:gone={bare} type="button"
						on:click={ListAction::Go(cleared.clone())}>{tr!("github_list.clear_filters")}</button>
				</div>
			</div>
		</div>
	);
	receive(app, id, root, target);
	settle(app, id, scroller, fresh);
}

/// The state switch's choices for a list `target` of `repo`: Open and
/// Closed with their counts, then Merged (pull requests) and All.
fn choices(
	target: &Target,
	repo: &Repo,
	state: Which,
	query: &str,
	open: u32,
	closed: u32,
) -> Vec<Choice> {
	let pulls = matches!(target, Target::Pulls { .. });
	let mut states = vec![(Which::Open, Some(open)), (Which::Closed, Some(closed))];
	if pulls {
		states.push((Which::Merged, None));
	}
	states.push((Which::All, None));
	states
		.into_iter()
		.map(|(which, count)| {
			let label = match which {
				Which::Open => tr!("github_list.state.open"),
				Which::Closed => tr!("github_list.state.closed"),
				Which::Merged => tr!("github_list.state.merged"),
				Which::All => tr!("github_list.state.all"),
			};
			let target = if pulls {
				Target::Pulls { repo: repo.clone(), state: which, query: query.to_owned() }
			} else {
				Target::Issues { repo: repo.clone(), state: which, query: query.to_owned() }
			};
			Choice { label: label.into_owned(), count, on: which == state, target }
		})
		.collect()
}

/// List `target` with search terms `query`.
fn with_query(target: &Target, query: String) -> Target {
	let mut target = target.clone();
	if let Target::Pulls { query: q, .. } | Target::Issues { query: q, .. } = &mut target {
		*q = query;
	}
	target
}

/// The empty list's glyph and words.
fn empty_words(pulls: bool, state: Which, query: &str) -> (Icon, String) {
	let icon = if pulls {
		Icon::PullRequest
	} else {
		Icon::Issue
	};
	if !query.is_empty() {
		return (Icon::Search, tr!("github_list.empty.query").into_owned());
	}
	let words = match (pulls, state) {
		(true, Which::Open) => tr!("github_list.empty.pulls_open"),
		(true, Which::Closed) => tr!("github_list.empty.pulls_closed"),
		(true, Which::Merged) => tr!("github_list.empty.pulls_merged"),
		(true, Which::All) => tr!("github_list.empty.pulls"),
		(false, Which::Open) => tr!("github_list.empty.issues_open"),
		(false, Which::Closed | Which::Merged) => tr!("github_list.empty.issues_closed"),
		(false, Which::All) => tr!("github_list.empty.issues"),
	};
	(icon, words.into_owned())
}

/// `item` as its row draws it.
fn item_row(app: &Tern, item: &Item) -> ItemRow {
	let (icon, tone, state) = if item.pull {
		let status = item.pull_status();
		let (icon, tone) = parts::pull_glyph(status);
		(icon, tone, parts::pull_word(status))
	} else {
		let status = item.issue_status();
		let (icon, tone) = parts::issue_glyph(status);
		(icon, tone, parts::issue_word(status))
	};
	let (meta, when) = item_meta(item);
	let checks = item.checks.as_deref().map(|rollup| {
		let outcome = rollup_outcome(rollup);
		let (icon, tone) = parts::outcome_glyph(outcome);
		(icon, tone, tr!("github_list.checks", outcome = parts::outcome_word(outcome)))
	});
	let people = item
		.assignees
		.iter()
		.take(3)
		.map(|a| parts::avatar(app, &a.login, ""))
		.collect();
	let logins: Vec<&str> = item.assignees.iter().map(|a| a.login.as_str()).collect();
	ItemRow {
		number: item.number,
		url: item.url.clone(),
		icon,
		tone,
		state: state.into_owned(),
		title: item.title.clone(),
		labels: item
			.labels
			.iter()
			.map(|l| (l.name.clone(), parts::label_color(l)))
			.collect(),
		meta,
		when,
		checks,
		review: review(item),
		linked: if item.pull { 0 } else { item.linked },
		milestone: item.milestone.clone().unwrap_or_default(),
		people,
		assigned: if logins.is_empty() {
			String::new()
		} else {
			tr!("github_list.assigned", people = logins.join(", "))
		},
		comments: item.comments,
	}
}

/// An item's meta line (`#91 opened 2 hours ago by grace`, `#88 by ada was
/// merged yesterday`, `#60 by mira was closed 3 days ago`) and the date of
/// its time.
fn item_meta(item: &Item) -> (String, String) {
	let number = item.number.to_string();
	let author = item.author.as_ref().map_or("ghost", |a| a.login.as_str());
	let merged = item
		.pull
		.then_some(())
		.and(item.merged_at.as_deref())
		.filter(|_| item.pull_status() == PullStatus::Merged);
	let closed = item
		.closed_at
		.as_deref()
		.filter(|_| item.state.eq_ignore_ascii_case("closed"));
	if let Some(at) = merged {
		let ago = parts::ago(at);
		(
			tr!("github_list.meta.merged", number = number.as_str(), author = author, ago = ago),
			parts::date(at),
		)
	} else if let Some(at) = closed {
		let ago = parts::ago(at);
		(
			tr!("github_list.meta.closed", number = number.as_str(), author = author, ago = ago),
			parts::date(at),
		)
	} else {
		let ago = parts::ago(&item.created_at);
		(
			tr!("github_list.meta.opened", number = number.as_str(), author = author, ago = ago),
			parts::date(&item.created_at),
		)
	}
}

/// How a checks rollup's state (`SUCCESS`, `FAILURE`, `ERROR`, `PENDING`,
/// `EXPECTED`) draws.
fn rollup_outcome(state: &str) -> Outcome {
	match state.to_ascii_uppercase().as_str() {
		"SUCCESS" => Outcome::Success,
		"FAILURE" | "ERROR" => Outcome::Failure,
		_ => Outcome::Pending,
	}
}

/// An open pull request's review decision as its chip's tone and words.
fn review(item: &Item) -> Option<(&'static str, String)> {
	if !item.pull || item.pull_status() != PullStatus::Open {
		return None;
	}
	let (tone, words) = match item.review.as_str() {
		"APPROVED" => ("ok", tr!("github_list.review.approved")),
		"CHANGES_REQUESTED" => ("bad", tr!("github_list.review.changes")),
		"REVIEW_REQUIRED" => ("ask", tr!("github_list.review.required")),
		_ => return None,
	};
	Some((tone, words.into_owned()))
}

// ---------- Actions runs

/// A run row, ready to draw.
struct RunRow {
	id:      u64,
	url:     String,
	icon:    Icon,
	tone:    &'static str,
	outcome: String,
	title:   String,
	attempt: Option<String>,
	meta:    String,
	branch:  String,
	ago:     String,
	when:    String,
	took:    Option<String>,
}

/// One choice of the runs' status switch.
struct StatusChoice {
	label:  String,
	on:     bool,
	target: Target,
}

/// One row of the workflows sidebar (and its narrow menu).
struct WorkflowRow {
	name:   String,
	on:     bool,
	off:    bool,
	target: Target,
}

/// The run statuses the switch offers: GitHub's filter value and words.
fn statuses() -> [(&'static str, Cow<'static, str>); 4] {
	[
		("", tr!("github_list.status.all")),
		("in_progress", tr!("github_list.status.running")),
		("success", tr!("github_list.status.success")),
		("failure", tr!("github_list.status.failure")),
	]
}

/// Draws an Actions run list: `repo`'s runs `filter` picks.
#[allow(clippy::too_many_lines, reason = "one list's markup")]
fn runs(app: &mut Tern, id: u64, host: NodeId, target: &Target, repo: &Repo, filter: &RunFilter) {
	let now = app.ui.now;
	let (mark, fresh) = arrive(app, id, target);
	let page = |n: u32| Query::Runs(repo.clone(), filter.clone(), n);
	let flows_query = Query::Workflows(repo.clone());
	app.github.want(&flows_query, now, FRESH_LIST);
	for n in 2..=mark.more + 1 {
		app.github.want(&page(n), now, FRESH_LIST);
	}
	let Some(first) = app.github.get::<Runs>(&page(1)) else {
		return;
	};
	let total = first.total_count;
	let mut seen = HashSet::default();
	let mut rows = Vec::new();
	let mut live = false;
	let mut added = 0;
	let mut add = |runs: &[Run], rows: &mut Vec<RunRow>| {
		let mut added = 0;
		for run in runs {
			if seen.insert(run.id) {
				live |= !run.outcome().done();
				rows.push(run_row(run));
				added += 1;
			}
		}
		added
	};
	added += add(&first.workflow_runs, &mut rows);
	let mut tail = Tail::End;
	for n in 2..=mark.more + 1 {
		let q = page(n);
		let Some(more) = app.github.get::<Runs>(&q) else {
			tail = pending(app, &q);
			break;
		};
		added = add(&more.workflow_runs, &mut rows);
	}
	if matches!(tail, Tail::End) && added > 0 && rows.len() < total as usize {
		tail = Tail::More(None, mark.more + 2);
	}
	if live {
		for n in 1..=mark.more + 1 {
			app.github.want(&page(n), now, FRESH_LIVE);
		}
		super::again_in(app, id, FRESH_LIVE);
	}
	// The workflows: the sidebar's rows, or why they are not in.
	let flows = app.github.get::<Vec<Workflow>>(&flows_query);
	let nav = workflow_rows(target, filter, flows.map_or(&[], Vec::as_slice));
	let flows_tail = if flows.is_some() {
		Tail::End
	} else {
		pending(app, &flows_query)
	};
	let current = nav
		.iter()
		.find(|w| w.on)
		.map_or_else(|| filter.workflow.clone(), |w| w.name.clone());
	let status = statuses()
		.into_iter()
		.map(|(value, label)| StatusChoice {
			label:  label.into_owned(),
			on:     filter.status == value,
			target: with_filter(target, |f| value.clone_into(&mut f.status)),
		})
		.collect::<Vec<_>>();
	let filtered = !filter.query().is_empty();
	let empty = if filtered {
		tr!("github_list.empty.runs_query")
	} else {
		tr!("github_list.empty.runs")
	};
	let cleared = with_filter(target, |f| {
		*f = RunFilter { workflow: f.workflow.clone(), ..RunFilter::default() }
	});
	let cur = mark.cur.filter(|n| rows.iter().any(|r| r.id == *n));
	let more_target = target.clone();
	let keys_target = target.clone();
	let tail_do = tail.clone();
	let (mut root, mut scroller) = (NodeId::default(), NodeId::default());
	ui!(retain &mut app.ui, host =>
		<div class="gl gl-runs" ref={&mut root}>
			<nav class="gl-sidebar" aria-label={tr!("github_list.workflows")}>
				for (i, w) in nav.iter().enumerate(), key = i {
					<button class="gl-nav" class:on={w.on} class:off={w.off} type="button"
						aria-current={if w.on { "page" } else { "false" }}
						data-href={w.target.url()}>
						<span class="gl-nav-t">{w.name.clone()}</span>
					</button>
				}
				match &flows_tail {
					Tail::Loading => {
						<div class="gl-side-skel" aria-busy="true">
							for w in ["62%", "48%", "70%"], key = w {
								<span class="gl-skel-bar" style:--w={w}/>
							}
						</div>
					}
					Tail::Failed(why, q) => {
						<div class="gl-fail gl-side-fail" role="alert">
							<pre class="gl-err">{why.clone()}</pre>
							<button class="btn sm" type="button"
								on:click={ListAction::Retry(q.clone())}>{tr!("github_list.retry")}</button>
						</div>
					}
					_ => {}
				}
			</nav>
			<div class="gl-col">
				<div class="gl-bar">
					<button class="btn sm gl-flows" type="button" aria-haspopup="menu"
						on:click={|doc: &mut Document, ev: &mut Event| {
							doc.emit(ev.current, ListAction::Flows(ev.current));
						}}>
						<i:workflow/><span class="gl-flows-t">{current.clone()}</span><i:chev/>
					</button>
					<div class="seg mode-seg sm gl-states" role="radiogroup"
						aria-label={tr!("github_list.statuses")}>
						for (i, c) in status.iter().enumerate(), key = i {
							<button type="button" role="radio" class:on={c.on}
								aria-checked={if c.on { "true" } else { "false" }}
								on:click={ListAction::Go(c.target.clone())}><span class="gl-sl">{c.label.clone()}</span></button>
						}
					</div>
					<label class="gl-search gl-field">
						<i:branch/>
						<input class="gl-q" type="search" placeholder={tr!("github_list.branch")}
							aria-label={tr!("github_list.branch")} spellcheck="false" autocomplete="off"
							autocapitalize="off" value:sync={filter.branch.as_str()}
							on:keydown={|doc: &mut Document, ev: &mut Event| field_keys(doc, ev, Field::Search)}/>
					</label>
					<label class="gl-search gl-field">
						<i:user/>
						<input class="gl-a" type="search" placeholder={tr!("github_list.actor")}
							aria-label={tr!("github_list.actor")} spellcheck="false" autocomplete="off"
							autocapitalize="off" value:sync={filter.actor.as_str()}
							on:keydown={|doc: &mut Document, ev: &mut Event| field_keys(doc, ev, Field::Actor)}/>
					</label>
				</div>
				<div class="gl-rows" ref={&mut scroller} tabindex="0" role="listbox"
					aria-label={tr!("github.section.runs")}
					on:keydown={move |doc: &mut Document, ev: &mut Event| list_keys(doc, ev, id, &keys_target)}>
					for row in &rows, key = row.id {
						<div class="gl-row gl-run" class:cur={cur == Some(row.id)} role="option"
							aria-selected={if cur == Some(row.id) { "true" } else { "false" }}
							data-key={row.id.to_string()} data-href={row.url.clone()}>
							<span class={format!("gh-tone gl-glyph {}", row.tone)} role="img"
								aria-label={row.outcome.clone()}><i:{row.icon}/></span>
							<div class="gl-main">
								<div class="gl-title gl-line">
									<span class="gl-t">{row.title.clone()}</span>
									if let Some(attempt) = &row.attempt {
										<span class="gl-attempt">{attempt.clone()}</span>
									}
								</div>
								<div class="gl-meta">{row.meta.clone()}</div>
							</div>
							<div class="gl-side">
								<span class="gl-branch" class:gone={row.branch.is_empty()}
									title={row.branch.clone()}>{row.branch.clone()}</span>
								<div class="gl-when">
									<span class="gl-ago" title={row.when.clone()}>{row.ago.clone()}</span>
									if let Some(took) = &row.took {
										<span class="gl-took"><i:clock/>{took.clone()}</span>
									}
								</div>
							</div>
						</div>
					}
					<TailView props={tail.show()} on:action={move |doc, _, _: &TailPress| {
						tail_press(doc, id, &more_target, &tail_do);
						true
					}}/>
					<div class="gl-empty" class:gone={!rows.is_empty() || !matches!(tail, Tail::End)}>
						<span class="gl-empty-ico" aria-hidden="true"><i:workflow/></span>
						<div class="gl-empty-t">{empty.into_owned()}</div>
						<button class="btn sm" class:gone={!filtered} type="button"
							on:click={ListAction::Go(cleared.clone())}>{tr!("github_list.clear_filters")}</button>
					</div>
				</div>
			</div>
		</div>
	);
	receive(app, id, root, target);
	settle(app, id, scroller, fresh);
}

/// Run list `target` with its filter changed by `change`.
fn with_filter(target: &Target, change: impl FnOnce(&mut RunFilter)) -> Target {
	let mut target = target.clone();
	if let Target::Runs { filter, .. } = &mut target {
		change(filter);
	}
	target
}

/// `run` as its row draws it.
fn run_row(run: &Run) -> RunRow {
	let outcome = run.outcome();
	let (icon, tone) = parts::outcome_glyph(outcome);
	let start = run
		.run_started_at
		.as_deref()
		.or(Some(run.created_at.as_str()));
	let took = parts::took(start, outcome.done().then_some(run.updated_at.as_str()));
	RunRow {
		id: run.id,
		url: run.html_url.clone(),
		icon,
		tone,
		outcome: parts::outcome_word(outcome).into_owned(),
		title: run.display_title.clone(),
		attempt: (run.run_attempt > 1).then(|| tr!("github_list.run.attempt", n = run.run_attempt)),
		meta: run_meta(run),
		branch: run.head_branch.clone().unwrap_or_default(),
		ago: parts::ago(&run.created_at),
		when: parts::date(&run.created_at),
		took,
	}
}

/// A run's meta line: its workflow and number, then what triggered it
/// (`CI #1234: Pull request #91 by grace`, `Tern #880: Commit 3f2a1c9
/// pushed by ada`).
fn run_meta(run: &Run) -> String {
	let actor = run
		.triggering_actor
		.as_ref()
		.or(run.actor.as_ref())
		.map_or("ghost", |a| a.login.as_str());
	let trigger = match run.event.as_str() {
		"push" => {
			let sha = run.head_sha.get(..7).unwrap_or(&run.head_sha);
			tr!("github_list.run.push", sha = sha, actor = actor)
		},
		"pull_request" | "pull_request_target" => {
			if let Some(pull) = run.pull_requests.first() {
				tr!("github_list.run.pull", number = pull.number.to_string(), actor = actor)
			} else {
				tr!("github_list.run.pull_fork", actor = actor)
			}
		},
		"schedule" => tr!("github_list.run.schedule").into_owned(),
		"workflow_dispatch" => tr!("github_list.run.dispatch", actor = actor),
		other => tr!("github_list.run.other", event = sentence(other), actor = actor),
	};
	let workflow = run.name.as_deref().unwrap_or(&run.path);
	tr!(
		"github_list.run.meta",
		workflow = workflow,
		number = run.run_number.to_string(),
		trigger = trigger
	)
}

/// An event's name as words (`merge_group` → `Merge group`).
fn sentence(event: &str) -> String {
	let words = event.replace('_', " ");
	let mut chars = words.chars();
	chars
		.next()
		.map_or_default(|first| first.to_uppercase().chain(chars).collect())
}

/// Run list `target`'s workflow menu under `anchor` (the narrow pane's
/// sidebar): every row of the sidebar, the shown one checked.
fn workflow_menu(app: &mut Tern, id: u64, anchor: NodeId, target: &Target) {
	let Target::Runs { repo, filter } = target else {
		return;
	};
	let flows = app
		.github
		.get::<Vec<Workflow>>(&Query::Workflows(repo.clone()));
	let items = workflow_rows(target, filter, flows.map_or(&[], Vec::as_slice))
		.into_iter()
		.map(|row| {
			let to = row.target;
			let item = MenuItem::new(row.name).on_click(move |doc| go(doc, id, to.clone()));
			if row.on {
				item.lead(Icon::Check)
			} else {
				item.lead(Icon::Workflow)
			}
		})
		.collect();
	crate::view::menus::toggle_below(app, anchor, items);
}

/// The workflows sidebar's rows for run list `target` (showing `filter`):
/// All workflows, then each of `flows`.
fn workflow_rows(target: &Target, filter: &RunFilter, flows: &[Workflow]) -> Vec<WorkflowRow> {
	let mut rows = vec![WorkflowRow {
		name:   tr!("github_list.all_workflows").into_owned(),
		on:     filter.workflow.is_empty(),
		off:    false,
		target: with_filter(target, |f| f.workflow.clear()),
	}];
	for flow in flows {
		let file = flow.file().to_owned();
		rows.push(WorkflowRow {
			name:   flow.name.clone(),
			on:     filter.workflow == file || filter.workflow == flow.id.to_string(),
			off:    flow.state != "active",
			target: with_filter(target, |f| f.workflow = file),
		});
	}
	rows
}

// ---------- shared by both

/// What a list's end shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum TailShow {
	/// Nothing.
	#[default]
	End,
	/// `Show more`.
	More,
	/// Skeleton rows.
	Loading,
	/// A failure: `gh`'s message and Try again.
	Failed(String),
}

impl Tail {
	/// What it shows.
	fn show(&self) -> TailShow {
		match self {
			Self::End => TailShow::End,
			Self::More(..) => TailShow::More,
			Self::Loading => TailShow::Loading,
			Self::Failed(why, _) => TailShow::Failed(why.clone()),
		}
	}
}

/// A press on a list's end: `Show more` or Try again.
#[derive(Clone, Copy)]
struct TailPress;

/// The end of a list, after its rows: `Show more`, skeleton rows while a
/// page comes, or its failure with Try again.
struct TailView;

impl RetainedComponent for TailView {
	type Action = TailPress;
	type Props<'a> = TailShow;
	type State = TailShow;

	fn mount(doc: &mut Document, parent: NodeId, props: TailShow) -> (NodeId, TailShow) {
		let root = doc.create(Tag::Div);
		doc.add_class(root, "gl-tail");
		doc.append(parent, root);
		(root, props)
	}

	fn patch(_: &mut Document, _: NodeId, state: &mut TailShow, props: TailShow) {
		*state = props;
	}

	fn render(doc: &mut Document, root: NodeId, show: &mut TailShow) {
		let why = match show {
			TailShow::Failed(why) => why.clone(),
			_ => String::new(),
		};
		let (more, loading, failed) =
			(*show == TailShow::More, *show == TailShow::Loading, matches!(show, TailShow::Failed(_)));
		ui!(patch doc, root =>
			<div class="gl-tail-in">
				<button class="gl-more" class:gone={!more} type="button"
					on:click={TailPress}>{tr!("github_list.more")}</button>
				<div class="gl-skel" class:gone={!loading} aria-busy="true">
					for w in ["64%", "48%", "56%"], key = w {
						<div class="gl-skel-row">
							<span class="gl-skel-dot"/>
							<span class="gl-skel-bar" style:--w={w}/>
						</div>
					}
				</div>
				<div class="gl-fail" class:gone={!failed} role="alert">
					<pre class="gl-err">{why}</pre>
					<button class="btn sm" type="button" on:click={TailPress}>{tr!("github_list.retry")}</button>
				</div>
			</div>
		);
	}
}

/// What a press on list `target`'s end `tail` does: `Show more` asks the
/// next page, Try again asks the failed one again.
fn tail_press(doc: &mut Document, id: u64, target: &Target, tail: &Tail) {
	let target = target.clone();
	match tail {
		Tail::More(Some(cursor), _) => {
			let cursor = cursor.clone();
			crate::view::defer(doc, move |app| {
				update(app, id, &target, |m| m.after.push(cursor));
				app.render();
			});
		},
		Tail::More(None, page) => {
			let more = page.saturating_sub(1);
			crate::view::defer(doc, move |app| {
				update(app, id, &target, |m| m.more = more);
				app.render();
			});
		},
		Tail::Failed(_, query) => retry(doc, query),
		Tail::End | Tail::Loading => {},
	}
}

/// Filter field `field`'s keys: ⏎ applies its text, Escape empties it
/// (and shows the list without it) or, empty, gives the keys back to the
/// list.
fn field_keys(doc: &mut Document, ev: &mut Event, field: Field) {
	match ev.key {
		Some(Key::Enter) => {
			let text = doc.input_value(ev.target).trim().to_owned();
			ev.prevent();
			ev.stop();
			doc.emit(ev.current, ListAction::Apply(field, text));
		},
		Some(Key::Escape) => {
			ev.prevent();
			ev.stop();
			if doc.input_value(ev.target).is_empty() {
				if let Some(rows) = doc
					.closest(ev.target, ".gl")
					.and_then(|gl| doc.query_all_in(gl, ".gl-rows").ok()?.first().copied())
				{
					doc.focus(rows);
				}
				return;
			}
			doc.set_input_value(ev.target, "");
			doc.emit(ev.current, ListAction::Apply(field, String::new()));
		},
		_ => {},
	}
}

/// A list's keys: ↑/↓, Home and End move the selection, ⏎ opens it (⌥ as a
/// web page), `/` goes to the list's first field.
fn list_keys(doc: &mut Document, ev: &mut Event, id: u64, target: &Target) {
	let Some(key) = ev.key else {
		return;
	};
	let mods = ev.mods;
	if mods.primary || mods.secondary || mods.shift {
		return;
	}
	let list = ev.current;
	let rows: Vec<NodeId> = doc
		.children(list)
		.iter()
		.copied()
		.filter(|&n| doc.has_class(n, "gl-row"))
		.collect();
	let at = rows.iter().position(|&n| doc.has_class(n, "cur"));
	let last = rows.len().checked_sub(1);
	let next = match key {
		Key::Down => last.map(|last| at.map_or(0, |i| (i + 1).min(last))),
		Key::Up => last.map(|last| at.map_or(last, |i| i.saturating_sub(1))),
		Key::Home => last.map(|_| 0),
		Key::End => last,
		Key::Enter => {
			let url = at
				.and_then(|i| doc.attr(rows[i], "data-href"))
				.and_then(|v| v.text().map(Cow::into_owned));
			if let Some(url) = url {
				ev.prevent();
				ev.stop();
				crate::view::defer(doc, move |app| super::super::open_url(app, id, &url, mods));
			}
			return;
		},
		Key::Char('/') if !mods.alt => {
			let field = doc
				.closest(list, ".gl")
				.and_then(|gl| doc.query_all_in(gl, ".gl-q").ok()?.first().copied());
			if let Some(field) = field {
				ev.prevent();
				ev.stop();
				doc.focus(field);
			}
			return;
		},
		_ => return,
	};
	let Some(next) = next else {
		return;
	};
	ev.prevent();
	ev.stop();
	for (i, &row) in rows.iter().enumerate() {
		doc.toggle_class(row, "cur", i == next);
		doc.set_attr(row, "aria-selected", if i == next { "true" } else { "false" });
	}
	doc.scroll_into_view_within(rows[next], list, ScrollBlock::Nearest);
	let key = doc
		.attr(rows[next], "data-key")
		.and_then(|v| v.text().and_then(|t| t.parse::<u64>().ok()));
	let target = target.clone();
	crate::view::defer(doc, move |app| update(app, id, &target, |m| m.cur = key));
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn checks_rollups_read_in_any_case() {
		assert_eq!(rollup_outcome("SUCCESS"), Outcome::Success);
		assert_eq!(rollup_outcome("failure"), Outcome::Failure);
		// A status context that errored fails the rollup as a failed check does.
		assert_eq!(rollup_outcome("ERROR"), Outcome::Failure);
		// Required checks that have not reported yet are still to come.
		assert_eq!(rollup_outcome("EXPECTED"), Outcome::Pending);
		assert_eq!(rollup_outcome("PENDING"), Outcome::Pending);
	}

	#[test]
	fn a_run_lists_fields_apply_to_their_own_filter() {
		let repo = Repo::new("stencil-hq", "tern");
		let runs = Target::Runs {
			repo:   repo.clone(),
			filter: RunFilter { workflow: String::from("ci.yml"), ..RunFilter::default() },
		};
		let Target::Runs { filter, .. } = applied(&runs, Field::Search, String::from("main")) else {
			panic!("a run list stays one");
		};
		assert_eq!(
			(filter.branch.as_str(), filter.actor.as_str(), filter.workflow.as_str()),
			("main", "", "ci.yml")
		);
		let Target::Runs { filter, .. } = applied(&runs, Field::Actor, String::from("ada")) else {
			panic!("a run list stays one");
		};
		assert_eq!((filter.branch.as_str(), filter.actor.as_str()), ("", "ada"));
		let pulls = Target::Pulls { repo, state: Which::Closed, query: String::from("crash") };
		assert_eq!(applied(&pulls, Field::Search, String::from("label:bug")), Target::Pulls {
			repo:  Repo::new("stencil-hq", "tern"),
			state: Which::Closed,
			query: String::from("label:bug"),
		});
	}

	#[test]
	fn event_names_read_as_words() {
		assert_eq!(sentence("merge_group"), "Merge group");
		assert_eq!(sentence("release"), "Release");
		assert_eq!(sentence(""), "");
	}
}
