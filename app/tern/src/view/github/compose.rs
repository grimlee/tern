//! The comment composer at the end of a conversation: a borderless paper
//! form (the text grows from 3 to 12 lines) over one action row: close or
//! reopen (and a pull request's Approve and Request changes) on the left,
//! Comment ⌘⏎ on the right. The draft lives in the page's state per number
//! and clears only once the comment landed and the timeline came back with
//! it; a failed send keeps it.

use stencil_hash::HashMap;
use stencil_i18n::tr;
use stencil_kit::{MenuItem, SubmitPolicy, TextArea, TextAreaAction};
use stencil_ui::{Document, Event as UiEvent, EventKind, Key, NodeId, ui};
use tern_icons::Icon;

use super::{GitHubView, Tern, parts};
use crate::github::{
	Act, Query, Repo,
	query::{CloseReason, Verdict},
};

/// A page's comment drafts, by number: kept in its state across visits.
#[derive(Default)]
pub(super) struct Drafts {
	/// Each number's draft.
	drafts: HashMap<u64, Draft>,
	/// The text field whose ⌘⏎ is bound.
	bound:  Option<NodeId>,
}

/// One number's draft.
#[derive(Default)]
struct Draft {
	/// The text.
	text:  String,
	/// Bumped when the text clears, so the field starts afresh.
	stamp: u64,
	/// The comment sent from it and when the timeline it should land in
	/// was last answered then (app time, ms), until it landed.
	sent:  Option<(Act, Option<f64>)>,
}

/// What a composer is for: [`sync`]'s input from the pull request and
/// issue pages.
pub(super) struct Composer<'a> {
	/// The repository.
	pub repo:   &'a Repo,
	/// The number.
	pub number: u64,
	/// A pull request (else an issue).
	pub pull:   bool,
	/// It is open (Close shows, else Reopen).
	pub open:   bool,
	/// The viewer may close and reopen it.
	pub triage: bool,
	/// The viewer may review it (a pull request someone else opened).
	pub review: bool,
	/// The viewer's login, for their disc.
	pub viewer: &'a str,
}

/// Where a page keeps its drafts in the block's view.
pub(super) type Pick = fn(&mut GitHubView) -> &mut Drafts;

/// What an action-row button sends.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Send {
	/// The text as a comment.
	Comment,
	/// An approving review, the text its summary.
	Approve,
	/// A review requesting changes, the text its summary.
	RequestChanges,
	/// The text as a comment (if any), then close for a reason.
	Close(Option<CloseReason>),
	/// The text as a comment (if any), then reopen.
	Reopen,
}

/// Draws composer `c` of GitHub block `id` into `host`; `pick` finds the
/// page's drafts.
pub(super) fn sync(app: &mut Tern, id: u64, host: NodeId, c: &Composer<'_>, pick: Pick) {
	let number = c.number;
	settle(app, id, c, pick);
	let Some(view) = app.stage.registered_mut::<GitHubView>(id) else {
		return;
	};
	let draft = pick(view).drafts.entry(number).or_default();
	let (text, stamp) = (draft.text.clone(), draft.stamp);
	let sending = draft.sent.is_some();
	let empty = text.trim().is_empty();
	let repo = c.repo;
	let acting = |want: fn(&Act) -> bool| {
		app.github
			.acting(|a| a.repo() == repo && a.number() == Some(number) && want(a))
	};
	let reviewing = |v: Verdict| {
		app.github.acting(|a| matches!(a, Act::Review { repo: r, number: n, verdict, .. } if r == repo && *n == number && *verdict == v))
	};
	let approving = reviewing(Verdict::Approve);
	let requesting = reviewing(Verdict::RequestChanges);
	let closing = acting(|a| matches!(a, Act::SetOpen { .. }));
	let avatar = parts::avatar(app, c.viewer, "lg");
	let (pull, open) = (c.pull, c.open);
	let close_label = if !empty {
		tr!("github_pull.compose.close_with_comment")
	} else if pull {
		tr!("github_pull.compose.close_pull")
	} else {
		tr!("github_pull.compose.close_issue")
	};
	let reopen_label = if pull {
		tr!("github_pull.compose.reopen_pull")
	} else {
		tr!("github_pull.compose.reopen_issue")
	};
	let keycap = crate::view::keymap::chord_label("cmd+enter");
	let mut field = None;
	ui!(retain &mut app.ui, host =>
		<div class="gh-tl-item gh-cmp-item">
			<span class="gh-tl-gut"><crate::view::git::avatar::AuthorAvatar props={avatar}/></span>
			<div class="gh-cmp">
				<TextArea ref={&mut field} class="gh-cmp-frame"
					on:action={move |doc, _, act: &TextAreaAction| {
						let TextAreaAction::Input(text) = act;
						let text = text.clone();
						crate::view::defer(doc, move |app| typed(app, id, pick, number, text));
						true
					}}
					props={TextArea::default()
						.value(text.as_str())
						.key(stamp)
						.label(tr!("github_pull.compose.label"))
						.placeholder(tr!("github_pull.compose.placeholder"))
						.min_rows(3)
						.max_rows(12)
						.submit_policy(SubmitPolicy::Never)}/>
				<div class="gh-cmp-act">
					if c.triage && open && pull {
						<button class="gh-cmp-t" class:busy={closing} type="button" disabled={closing}
							on:click={move |doc: &mut Document, _: &mut UiEvent| {
								crate::view::defer(doc, move |app| send(app, id, pick, number, Send::Close(None)));
							}}><span class="gh-spin"/><span class="gh-lbl">{close_label.clone()}</span></button>
					}
					if c.triage && open && !pull {
						<div class="gh-cmp-split">
							<button class="gh-cmp-t" class:busy={closing} type="button" disabled={closing}
								on:click={move |doc: &mut Document, _: &mut UiEvent| {
									crate::view::defer(doc, move |app| {
										send(app, id, pick, number, Send::Close(Some(CloseReason::Completed)));
									});
								}}><span class="gh-spin"/><span class="gh-lbl">{close_label.clone()}</span></button>
							<button class="gh-cmp-t gh-cmp-chev" type="button" disabled={closing}
								aria-label={tr!("github_pull.compose.close_options")}
								title={tr!("github_pull.compose.close_options")}
								on:click={move |doc: &mut Document, ev: &mut UiEvent| {
									let anchor = ev.current;
									crate::view::defer(doc, move |app| close_menu(app, id, pick, number, anchor));
								}}><i:chev/></button>
						</div>
					}
					if c.triage && !open {
						<button class="gh-cmp-t" class:busy={closing} type="button" disabled={closing}
							on:click={move |doc: &mut Document, _: &mut UiEvent| {
								crate::view::defer(doc, move |app| send(app, id, pick, number, Send::Reopen));
							}}><span class="gh-spin"/><span class="gh-lbl">{reopen_label}</span></button>
					}
					if c.review && open {
						<button class="gh-cmp-t ok" class:busy={approving} type="button" disabled={approving}
							on:click={move |doc: &mut Document, _: &mut UiEvent| {
								crate::view::defer(doc, move |app| send(app, id, pick, number, Send::Approve));
							}}><span class="gh-spin"/><span class="gh-lbl">{tr!("github_pull.compose.approve")}</span></button>
						<button class="gh-cmp-t bad" class:busy={requesting} type="button" disabled={empty || requesting}
							title={empty.then(|| tr!("github_pull.compose.request_changes_needs_text").into_owned())}
							on:click={move |doc: &mut Document, _: &mut UiEvent| {
								crate::view::defer(doc, move |app| send(app, id, pick, number, Send::RequestChanges));
							}}><span class="gh-spin"/><span class="gh-lbl">{tr!("github_pull.compose.request_changes")}</span></button>
					}
					<span class="gh-cmp-sp"/>
					<button class="btn sm gh-cmp-go" class:busy={sending} type="button" disabled={empty || sending}
						on:click={move |doc: &mut Document, _: &mut UiEvent| {
							crate::view::defer(doc, move |app| send(app, id, pick, number, Send::Comment));
						}}>
						<span class="gh-spin"/>
						<span class="gh-lbl">{tr!("github_pull.compose.comment")}</span>
						<span class="kbd gh-lbl">{keycap}</span>
					</button>
				</div>
			</div>
		</div>
	);
	bind(app, id, pick, number, field);
}

/// Binds ⌘⏎ (Ctrl+Enter on PCs) in the composer's text to Comment, once
/// per mounted field.
fn bind(app: &mut Tern, id: u64, pick: Pick, number: u64, field: Option<NodeId>) {
	let Some(input) = field
		.and_then(|f| app.ui.component_state::<TextArea>(f))
		.map(|s| s.area().input)
	else {
		return;
	};
	let Some(view) = app.stage.registered_mut::<GitHubView>(id) else {
		return;
	};
	let drafts = pick(view);
	if drafts.bound == Some(input) {
		return;
	}
	drafts.bound = Some(input);
	app.ui.add_class(input, "gh-cmp-in");
	app.ui.on(input, EventKind::KeyDown, move |doc, ev| {
		if ev.key != Some(Key::Enter) || !(ev.mods.primary || ev.mods.secondary) {
			return;
		}
		ev.prevent();
		ev.stop();
		crate::view::defer(doc, move |app| {
			let number = match app
				.session
				.pane(id)
				.and_then(crate::session::Pane::github)
				.map(|b| &b.target)
			{
				Some(
					crate::github::Target::Pull { number, .. }
					| crate::github::Target::Issue { number, .. },
				) => *number,
				_ => number,
			};
			send(app, id, pick, number, Send::Comment);
		});
	});
}

/// Keeps number `c.number`'s draft text as typed; draws again when the
/// text turns empty or not (the buttons it enables).
fn typed(app: &mut Tern, id: u64, pick: Pick, number: u64, text: String) {
	let Some(view) = app.stage.registered_mut::<GitHubView>(id) else {
		return;
	};
	let draft = pick(view).drafts.entry(number).or_default();
	let was = draft.text.trim().is_empty();
	let now = text.trim().is_empty();
	draft.text = text;
	if was != now {
		app.render();
	}
}

/// What became of a sent comment: once its change is no longer running,
/// a timeline answered again since (or being asked again) means it landed
/// (the text clears once the timeline is back); otherwise it failed and
/// the text stays for another try.
fn settle(app: &mut Tern, id: u64, c: &Composer<'_>, pick: Pick) {
	let timeline = Query::Timeline(c.repo.clone(), c.number);
	let slot = app.github.slot(&timeline).map(|s| (s.at, s.busy));
	let Some(view) = app.stage.registered_mut::<GitHubView>(id) else {
		return;
	};
	let Some(draft) = pick(view).drafts.get_mut(&c.number) else {
		return;
	};
	let Some((act, before)) = &draft.sent else {
		return;
	};
	if app.github.acting(|a| a == act) {
		return;
	}
	match slot {
		Some((None, true)) => {},
		Some((Some(back), _)) if Some(back) != *before => {
			draft.sent = None;
			draft.text.clear();
			draft.stamp += 1;
		},
		_ => draft.sent = None,
	}
}

/// Sends what `how` says for number `number` from its draft.
fn send(app: &mut Tern, id: u64, pick: Pick, number: u64, how: Send) {
	let Some(target) = app
		.session
		.pane(id)
		.and_then(crate::session::Pane::github)
		.map(|b| b.target.clone())
	else {
		return;
	};
	let repo = target.repo().clone();
	let pull = target.page() == crate::github::Page::Pull;
	let before = app
		.github
		.slot(&Query::Timeline(repo.clone(), number))
		.and_then(|s| s.at);
	let Some(view) = app.stage.registered_mut::<GitHubView>(id) else {
		return;
	};
	let draft = pick(view).drafts.entry(number).or_default();
	let body = draft.text.trim().to_owned();
	let has_text = !body.is_empty();
	let comment = (!body.is_empty()).then(|| Act::Comment {
		repo: repo.clone(),
		number,
		pull,
		body: body.clone(),
	});
	let mut acts = Vec::new();
	match how {
		Send::Comment => acts.extend(comment),
		Send::Approve => acts.push(Act::Review { repo, number, verdict: Verdict::Approve, body }),
		Send::RequestChanges if !body.is_empty() => {
			acts.push(Act::Review { repo, number, verdict: Verdict::RequestChanges, body });
		},
		Send::RequestChanges => {},
		Send::Close(reason) => {
			acts.extend(comment);
			acts.push(Act::SetOpen { repo, number, pull, open: false, reason });
		},
		Send::Reopen => {
			acts.extend(comment);
			acts.push(Act::SetOpen { repo, number, pull, open: true, reason: None });
		},
	}
	let Some(first) = acts.first() else {
		return;
	};
	if draft.sent.is_some() {
		return;
	}
	if matches!(first, Act::Comment { .. } | Act::Review { .. }) && has_text {
		draft.sent = Some((first.clone(), before));
	}
	for act in acts {
		super::act(app, act);
	}
}

/// An issue's Close ⌄ menu under `anchor`: close as completed or as not
/// planned.
fn close_menu(app: &mut Tern, id: u64, pick: Pick, number: u64, anchor: NodeId) {
	let item = |label, reason| {
		MenuItem::new(label).on_click(move |doc: &mut Document| {
			crate::view::defer(doc, move |app| send(app, id, pick, number, Send::Close(Some(reason))));
		})
	};
	let items = vec![
		item(tr!("github_pull.compose.close_completed"), CloseReason::Completed)
			.lead(Icon::IssueClosed),
		item(tr!("github_pull.compose.close_not_planned"), CloseReason::NotPlanned)
			.lead(Icon::IssueSkip),
	];
	crate::view::menus::toggle_below(app, anchor, items);
}
