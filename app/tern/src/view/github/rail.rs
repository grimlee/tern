//! The metadata rail beside a pull request's or issue's conversation:
//! Reviewers (pull requests), Assignees, Labels, Milestone, Projects and
//! Development. Someone with triage access edits Reviewers, Assignees and
//! Labels through each section's gear, a menu of the repository's
//! candidates with the current ones checked. In a narrow pane the rail
//! folds into a facts strip over the conversation (`github-pull.css`).

use std::borrow::Cow;

use stencil_i18n::tr;
use stencil_kit::{MenuChild, MenuItem};
use stencil_ui::{Document, Event as UiEvent, NodeId, ui};
use tern_icons::Icon;

use super::{Tern, parts};
use crate::{
	github::{
		Act, Query, Repo, Target,
		model::{
			Actor, Issue, Label, Milestone, ProjectItem, Pull, Reference, RepoInfo, Review,
			ReviewRequest,
		},
		query::Edit,
	},
	session::Pane,
	view::git::avatar::AuthorAvatar,
};

/// What the rail shows: [`sync`]'s input from the pull request and issue
/// pages.
pub(super) struct Facts<'a> {
	/// The repository.
	pub repo:        &'a Repo,
	/// The number.
	pub number:      u64,
	/// A pull request (it has reviewers).
	pub pull:        bool,
	/// Each reviewer's latest review.
	pub reviews:     &'a [Review],
	/// The reviewers asked for and not yet heard.
	pub requests:    &'a [ReviewRequest],
	/// The assignees.
	pub assignees:   &'a [Actor],
	/// The labels.
	pub labels:      &'a [Label],
	/// The milestone.
	pub milestone:   Option<&'a Milestone>,
	/// The projects it is on.
	pub projects:    &'a [ProjectItem],
	/// The issues it closes (a pull request) or the pull requests that
	/// close it (an issue).
	pub development: &'a [Reference],
}

/// What a section's gear edits.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pick {
	/// Reviewers.
	Reviewers,
	/// Assignees.
	Assignees,
	/// Labels.
	Labels,
}

/// One entry of a section.
enum Item {
	/// Someone: their disc and login, a review state glyph, or a pending
	/// dot for a reviewer asked and not yet heard.
	Person {
		avatar:  AuthorAvatar,
		login:   String,
		mark:    Option<(Icon, &'static str, Cow<'static, str>)>,
		pending: bool,
	},
	/// A label chip.
	Label(String, Option<String>),
	/// A milestone or project: a glyph, its title and a dim detail.
	Fact { icon: Icon, title: String, detail: String },
	/// A linked issue or pull request.
	Link { icon: Icon, text: String, href: String },
	/// Nothing set.
	None(Cow<'static, str>),
}

/// A section of the rail.
struct Section {
	/// Its key.
	key:   &'static str,
	/// Its title.
	title: Cow<'static, str>,
	/// What its gear edits, when the viewer may.
	gear:  Option<Pick>,
	/// Whether an edit of it is running.
	busy:  bool,
	/// Its entries.
	items: Vec<Item>,
	/// Its entries are chips that wrap.
	chips: bool,
}

/// A review state's glyph, tone and words.
fn review_mark(state: &str) -> Option<(Icon, &'static str, Cow<'static, str>)> {
	Some(match state.to_ascii_uppercase().as_str() {
		"APPROVED" => (Icon::Check, "ok", tr!("github_pull.rail.approved")),
		"CHANGES_REQUESTED" => (Icon::Diff, "bad", tr!("github_pull.rail.changes_requested")),
		"COMMENTED" => (Icon::Message, "", tr!("github_pull.rail.commented")),
		"DISMISSED" => (Icon::X, "off", tr!("github_pull.rail.dismissed")),
		_ => return None,
	})
}

/// Draws `facts` as GitHub block `id`'s rail into `host`.
pub(super) fn sync(app: &mut Tern, id: u64, host: NodeId, facts: &Facts<'_>) {
	let info = app.github.get::<RepoInfo>(&Query::Repo(facts.repo.clone()));
	let triage = info.is_some_and(RepoInfo::can_triage);
	let (repo, number) = (facts.repo, facts.number);
	let editing = |pick: Pick| {
		app.github.acting(|a| match a {
			Act::Edit { repo: r, number: n, edit, .. } if r == repo && *n == number => match edit {
				Edit::AddReviewer(_) | Edit::RemoveReviewer(_) => pick == Pick::Reviewers,
				Edit::AddAssignee(_) | Edit::RemoveAssignee(_) => pick == Pick::Assignees,
				Edit::AddLabel(_) | Edit::RemoveLabel(_) => pick == Pick::Labels,
				Edit::Title(_) => false,
			},
			_ => false,
		})
	};
	let mut sections = Vec::new();
	if facts.pull {
		let mut items: Vec<Item> = Vec::new();
		let asked = |login: &str| facts.requests.iter().any(|r| r.shown() == login);
		for review in facts.reviews {
			let login = review.author.as_ref().map_or("ghost", Actor::shown);
			if asked(login) {
				continue;
			}
			items.push(Item::Person {
				avatar:  parts::avatar(app, login, "sm"),
				login:   login.to_owned(),
				mark:    review_mark(&review.state),
				pending: false,
			});
		}
		for request in facts.requests {
			let login = request.shown();
			items.push(Item::Person {
				avatar:  parts::avatar(app, login, "sm"),
				login:   login.to_owned(),
				mark:    None,
				pending: true,
			});
		}
		if items.is_empty() {
			items.push(Item::None(tr!("github_pull.rail.no_reviewers")));
		}
		sections.push(Section {
			key: "reviewers",
			title: tr!("github_pull.rail.reviewers"),
			gear: triage.then_some(Pick::Reviewers),
			busy: editing(Pick::Reviewers),
			items,
			chips: false,
		});
	}
	let mut items: Vec<Item> = facts
		.assignees
		.iter()
		.map(|a| Item::Person {
			avatar:  parts::avatar(app, a.shown(), "sm"),
			login:   a.shown().to_owned(),
			mark:    None,
			pending: false,
		})
		.collect();
	if items.is_empty() {
		items.push(Item::None(tr!("github_pull.rail.no_one")));
	}
	sections.push(Section {
		key: "assignees",
		title: tr!("github_pull.rail.assignees"),
		gear: triage.then_some(Pick::Assignees),
		busy: editing(Pick::Assignees),
		items,
		chips: false,
	});
	let mut items: Vec<Item> = facts
		.labels
		.iter()
		.map(|l| Item::Label(l.name.clone(), parts::label_color(l)))
		.collect();
	let chips = !items.is_empty();
	if items.is_empty() {
		items.push(Item::None(tr!("github_pull.rail.no_labels")));
	}
	sections.push(Section {
		key: "labels",
		title: tr!("github_pull.rail.labels"),
		gear: triage.then_some(Pick::Labels),
		busy: editing(Pick::Labels),
		items,
		chips,
	});
	sections.push(Section {
		key:   "milestone",
		title: tr!("github_pull.rail.milestone"),
		gear:  None,
		busy:  false,
		items: vec![facts.milestone.map_or_else(
			|| Item::None(tr!("github_pull.rail.no_milestone")),
			|m| Item::Fact {
				icon:   Icon::Milestone,
				title:  m.title.clone(),
				detail: m.due.as_deref().map_or_default(|due| {
					tr!(
						"github_pull.rail.due",
						date = parts::date(due).split(" · ").next().unwrap_or_default()
					)
				}),
			},
		)],
		chips: false,
	});
	let mut items: Vec<Item> = facts
		.projects
		.iter()
		.map(|p| Item::Fact {
			icon:   Icon::Table,
			title:  p.title.clone(),
			detail: p.status.as_ref().map_or_default(|s| s.name.clone()),
		})
		.collect();
	if items.is_empty() {
		items.push(Item::None(tr!("github_pull.rail.no_projects")));
	}
	sections.push(Section {
		key: "projects",
		title: tr!("github_pull.rail.projects"),
		gear: None,
		busy: false,
		items,
		chips: false,
	});
	let mut items: Vec<Item> = facts
		.development
		.iter()
		.map(|r| {
			let slug = r
				.repository
				.as_ref()
				.and_then(|rr| {
					rr.name_with_owner.clone().or_else(|| {
						rr.owner
							.as_ref()
							.map(|o| format!("{}/{}", o.login, rr.name))
					})
				})
				.filter(|s| *s != repo.to_string());
			let text = slug.map_or_else(|| format!("#{}", r.number), |s| format!("{s}#{}", r.number));
			let icon = if facts.pull {
				Icon::Issue
			} else {
				Icon::PullRequest
			};
			Item::Link { icon, text, href: r.url.clone() }
		})
		.collect();
	if items.is_empty() {
		items.push(Item::None(if facts.pull {
			tr!("github_pull.rail.no_issues")
		} else {
			tr!("github_pull.rail.no_pulls")
		}));
	}
	sections.push(Section {
		key: "development",
		title: tr!("github_pull.rail.development"),
		gear: None,
		busy: false,
		items,
		chips: false,
	});
	ui!(retain &mut app.ui, host =>
		<aside class="gh-rail" aria-label={tr!("github_pull.rail.about")}>
			for (s, gear) in sections.iter().map(|s| (s, s.gear)), key = s.key {
				<section class="gh-rs" class:empty={matches!(s.items.as_slice(), [Item::None(_)])}>
					<header class="gh-rs-head">
						<span class="gh-rs-t">{s.title.clone()}</span>
						if let Some(pick) = gear {
							<button class="icon-btn gh-rs-gear" class:busy={s.busy} type="button"
								aria-label={tr!("github_pull.rail.edit", section = s.title.as_ref())}
								title={tr!("github_pull.rail.edit", section = s.title.as_ref())}
								on:click={move |doc: &mut Document, ev: &mut UiEvent| {
									let anchor = ev.current;
									crate::view::defer(doc, move |app| menu(app, id, anchor, pick));
								}}><i:gear/></button>
						}
					</header>
					<div class="gh-rs-body" class:chips={s.chips}>
						for (i, item) in s.items.iter().enumerate(), key = i {
							<div class="gh-rs-it">
							match item {
								Item::Person { avatar, login, mark, pending } => {
									<div class="gh-rs-person">
										<AuthorAvatar props={avatar.clone()}/>
										<span class="gh-rs-name">{login.clone()}</span>
										if let Some((icon, tone, word)) = mark {
											<span class={format!("gh-tone gh-rs-mark {tone}")} title={word.clone()}
												aria-label={word.clone()}><i:{*icon}/></span>
										}
										if *pending {
											<span class="gh-rs-pending" title={tr!("github_pull.rail.pending")}
												aria-label={tr!("github_pull.rail.pending")}/>
										}
									</div>
								},
								Item::Label(name, color) => {
									<span class="gh-label" style:--tc={color.as_deref()}>{name.clone()}</span>
								},
								Item::Fact { icon, title, detail } => {
									<div class="gh-rs-fact">
										<i:{*icon}/>
										<span class="gh-rs-name">{title.clone()}</span>
										<span class="gh-rs-dim">{detail.clone()}</span>
									</div>
								},
								Item::Link { icon, text, href } => {
									<div class="gh-rs-fact gh-rs-link" data-href={href.clone()}>
										<span class="gh-tone open"><i:{*icon}/></span>
										<span class="gh-rs-name">{text.clone()}</span>
									</div>
								},
								Item::None(text) => {
									<span class="gh-rs-none">{text.clone()}</span>
								},
							}
							</div>
						}
					</div>
				</section>
			}
		</aside>
	);
}

/// Who or what is on GitHub block `id`'s page for `pick` now (requested
/// reviewers, assignees, labels), with its repository, number and whether
/// it is a pull request.
fn current(app: &Tern, id: u64, pick: Pick) -> Option<(Repo, u64, bool, Vec<String>)> {
	let target = &app.session.pane(id).and_then(Pane::github)?.target;
	let names = |people: &[Actor]| people.iter().map(|a| a.login.clone()).collect::<Vec<_>>();
	let labels = |labels: &[Label]| labels.iter().map(|l| l.name.clone()).collect::<Vec<_>>();
	Some(match target {
		Target::Pull { repo, number, .. } => {
			let pull = app
				.github
				.get::<Pull>(&Query::Pull(repo.clone(), *number))?;
			let now = match pick {
				Pick::Reviewers => pull
					.review_requests
					.iter()
					.map(|r| r.shown().to_owned())
					.collect(),
				Pick::Assignees => names(&pull.assignees),
				Pick::Labels => labels(&pull.labels),
			};
			(repo.clone(), *number, true, now)
		},
		Target::Issue { repo, number } => {
			let issue = app
				.github
				.get::<Issue>(&Query::Issue(repo.clone(), *number))?;
			let now = match pick {
				Pick::Reviewers => Vec::new(),
				Pick::Assignees => names(&issue.assignees),
				Pick::Labels => labels(&issue.labels),
			};
			(repo.clone(), *number, false, now)
		},
		_ => return None,
	})
}

/// GitHub block `id`'s gear menu for `pick` under `anchor`: the
/// repository's candidates, those on the page checked; a pick adds or
/// removes one.
fn menu(app: &mut Tern, id: u64, anchor: NodeId, pick: Pick) {
	let Some((repo, number, pull, current)) = current(app, id, pick) else {
		return;
	};
	let repo = &repo;
	let current = current.as_slice();
	let Some(info) = app.github.get::<RepoInfo>(&Query::Repo(repo.clone())) else {
		return;
	};
	let edit = move |repo: Repo, edit: Edit| {
		move |doc: &mut Document| {
			let act = Act::Edit { repo: repo.clone(), number, pull, edit: edit.clone() };
			crate::view::defer(doc, move |app| super::act(app, act));
		}
	};
	let items: Vec<MenuItem> = match pick {
		Pick::Labels => info
			.labels
			.iter()
			.map(|label| {
				let on = current.contains(&label.name);
				let name = label.name.clone();
				let change = if on {
					Edit::RemoveLabel(name.clone())
				} else {
					Edit::AddLabel(name.clone())
				};
				let mut item = MenuItem::new(name)
					.checked(on)
					.on_click(edit(repo.clone(), change));
				if let Some(desc) = label.description.as_deref().filter(|d| !d.is_empty()) {
					item = item.title(desc.to_owned());
				}
				item.lead = Some(dot(parts::label_color(label)));
				item
			})
			.collect(),
		Pick::Assignees | Pick::Reviewers => info
			.people
			.iter()
			.filter(|p| pick == Pick::Assignees || p.login != info.viewer)
			.map(|person| {
				let login = person.login.clone();
				let on = current.contains(&login);
				let change = match (pick, on) {
					(Pick::Reviewers, true) => Edit::RemoveReviewer(login.clone()),
					(Pick::Reviewers, false) => Edit::AddReviewer(login.clone()),
					(_, true) => Edit::RemoveAssignee(login.clone()),
					(_, false) => Edit::AddAssignee(login.clone()),
				};
				let item = MenuItem::new(login)
					.checked(on)
					.lead(Icon::User)
					.on_click(edit(repo.clone(), change));
				match &person.name {
					Some(name) if !name.is_empty() => item.sub(name.clone()),
					_ => item,
				}
			})
			.collect(),
	};
	if items.is_empty() {
		return;
	}
	crate::view::menus::toggle_below(app, anchor, items);
}
/// A label's color dot for its menu row (the menu floats outside the
/// block's sheet, so the dot carries its own look).
fn dot(color: Option<String>) -> MenuChild {
	MenuChild::new(move |doc: &mut Document, slot: NodeId| {
		let fill = color.as_deref().unwrap_or("currentColor");
		ui!(retain doc, slot =>
			<span aria-hidden="true" style:display={Some("inline-block")} style:width={10.0} style:height={10.0}
				style:border-top-left-radius={5.0} style:border-top-right-radius={5.0}
				style:border-bottom-left-radius={5.0} style:border-bottom-right-radius={5.0}
				style:background-color={Some(fill)}/>
		);
	})
}
