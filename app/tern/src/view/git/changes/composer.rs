//! The commit composer docked under the working-tree lists: a borderless
//! summary (with its 72-character count) and description, then one action
//! row — the ✦ Write it glyph (compose with AI), the Amend glyph toggle, and
//! the Commit button with its "Commit and push" menu (⌘⏎ commits from either
//! field, ⇧⌘⏎ commits and pushes; the keys live in its tooltip). An empty
//! form's Commit writes the message first and stands without its menu, there
//! being nothing to commit yet. The summary is one line: a long one ends in
//! an ellipsis at rest and scrolls sideways under the caret while focused.
//! The description grows with its text to ten lines and scrolls past that.
//! When the form keeps Commit off, the note under the fields says why:
//! nothing staged in a changed tree, or no summary. A running Write it
//! spins on the control that started it, never on both: Commit when it
//! generates an empty form's message, else Write it.
//!
//! The fields share a draft across sheets. Prefill, AI and commit completion
//! start a new draft; ordinary model echoes leave the field's edit state alone.
//!
//! On the phone (git-changes-11, 12) it rests folded into a pill at the
//! foot of the Changes page, as omp's chat composer does: the draft's
//! summary (or "Commit summary…"), ✦ and the white Commit N, under a meter
//! line naming what is staged and what Amend would rewrite. A tap spreads it
//! over the keyboard into the card (summary with its count, description,
//! the ✦ Write it glyph, named Rewrite once there is a message, the Amend
//! glyph toggle, and the split Commit N | ⌄ with Commit and push); ⌄ or a
//! tap on the list folds it back, the draft kept. A commit folds it, and its
//! toast offers Push.

use stencil_git::{
	ops::Op,
	repo::{AiAsk, AiState, PendingKind, RepoSession},
};
use stencil_i18n::tr;
use stencil_kit::{FieldAction, MenuItem, SubmitPolicy, TextArea, TextAreaAction, TextField};
use stencil_ui::{Document, EventKind, Key, NodeId, Tag, ui};
use tern_icons::Icon;

use super::files::Sheet;
use crate::view::{
	Tern,
	git::{self, menus},
	keymap,
	touch::{self, Haptic},
};

/// The conventional subject length limit.
const LIMIT: usize = 72;

/// Actions emitted by the composer's controls onto its root node.
#[derive(Clone)]
enum ComposerAction {
	Summary(Sheet, String),
	Body(Sheet, String),
	DismissAi(Sheet),
	AskAi(Sheet),
	ToggleAmend(Sheet),
	Commit(Sheet),
	Options(Sheet, NodeId),
	Spread(Sheet, bool),
	PhoneGo(Sheet),
}

struct ScrollFoldSite;

/// Interaction state owned by the mounted composer, never the draft.
struct Editing {
	/// Focus target for the sheet's commit shortcut.
	summary:    NodeId,
	/// The phone pill's disclosure; desktop has no pill.
	spread:     Option<bool>,
	/// The empty form's Commit started Write it.
	by_commit:  bool,
	/// A running phone commit owes a completion toast.
	committing: bool,
}

pub(super) fn summary(app: &Tern, sheet: Sheet) -> Option<NodeId> {
	let root = sheet.panel(app)?.composer?;
	Some(app.ui.state::<Editing>(root)?.summary)
}

fn on_composer_action(doc: &mut Document, node: NodeId) {
	doc.on_action::<ComposerAction>(node, |doc, act| {
		let act = act.clone();
		crate::view::defer(doc, move |app| {
			handle_action(app, &act);
		});
		true
	});
}

fn handle_action(app: &mut Tern, act: &ComposerAction) -> bool {
	match act {
		ComposerAction::Summary(sheet, text) => typed_summary(app, *sheet, text),
		ComposerAction::Body(sheet, text) => {
			if let Some(origin) = sheet.origin(app) {
				app.session
					.repos
					.with(&origin.root, |repo, _| repo.set_body(text));
			}
			sync_every(app);
		},
		ComposerAction::DismissAi(sheet) => {
			if let Some(origin) = sheet.origin(app) {
				app.session
					.repos
					.with(&origin.root, |repo, _| repo.dismiss_ai());
			}
			app.render();
		},
		ComposerAction::AskAi(sheet) => {
			if let Some(origin) = sheet.origin(app) {
				app.session.repos.ask_ai_compose(&origin.root);
			}
			app.render();
		},
		ComposerAction::ToggleAmend(sheet) => {
			if let Some(origin) = sheet.origin(app) {
				app.session
					.repos
					.with(&origin.root, |repo, _| repo.toggle_amend());
			}
			app.render();
		},
		ComposerAction::Commit(sheet) => commit(app, *sheet, false),
		ComposerAction::Options(sheet, anchor) => options(app, *sheet, *anchor),
		ComposerAction::Spread(sheet, open) => spread(app, *sheet, *open),
		ComposerAction::PhoneGo(sheet) => {
			let ready = sheet
				.repo(app)
				.is_some_and(|r| r.composer.amend || !r.composer.summary.trim().is_empty());
			if ready {
				commit(app, *sheet, false);
			} else {
				spread(app, *sheet, true);
			}
		},
	}
	true
}

/// Removes `sheet`'s composer (it shows another repository: the next sync
/// mounts a fresh one filled from it).
pub fn unmount(app: &mut Tern, sheet: Sheet) {
	if let Some(root) = sheet.panel_mut(app).and_then(|p| p.composer.take()) {
		app.ui.remove(root);
	}
}

/// Mounts, updates or removes `sheet`'s composer with its working-tree
/// frame.
pub fn sync(app: &mut Tern, sheet: Sheet) {
	if !super::shows_wip(app, sheet) {
		unmount(app, sheet);
		return;
	}
	let Some(place) = sheet.root(app) else {
		return;
	};
	let phone = crate::view::phone::on(app);
	let Some(panel) = sheet.panel(app) else {
		return;
	};
	let (foot, scroll) = (panel.foot, panel.lists.scroll);
	let mut mounted = panel.composer;
	if let Some(root) = mounted
		&& app
			.ui
			.state::<Editing>(root)
			.is_some_and(|e| e.spread.is_some() != phone)
	{
		unmount(app, sheet);
		mounted = None;
	}
	let Some(repo) = app.session.repos.get(&place) else {
		return;
	};
	let doc = &mut app.ui;
	let root = mounted.unwrap_or_else(|| {
		let root = doc.create(Tag::Div);
		doc.append(foot, root);
		on_composer_action(doc, root);
		if phone {
			on_composer_action(doc, scroll);
			doc.bind_event::<ScrollFoldSite, _>(scroll, EventKind::PointerDown, move |doc, _| {
				doc.emit(scroll, ComposerAction::Spread(sheet, false))
			});
		}
		root
	});
	let busy = repo.running.iter().any(|p| {
		matches!(repo.pending_kind(p.ticket), Some(PendingKind::Commit | PendingKind::CommitAndPush))
	});
	let ai = compose_task(repo);
	let mut finished = false;
	let (spread, by_commit) = if let Some(edit) = doc.state_mut::<Editing>(root) {
		edit.by_commit &= matches!(ai, Some(AiState::Loading));
		finished = edit.committing && !busy;
		edit.committing = phone && busy;
		(edit.spread, edit.by_commit)
	} else {
		(phone.then_some(false), false)
	};
	let revision = (repo.version, repo.composer.stamp, spread, by_commit, stencil_i18n::revision());
	doc.memo::<Editing, _>(root, revision, |doc, root| {
		let (sum_node, body_node) = patch(doc, sheet, root, repo, spread, busy, by_commit);
		if mounted.is_none() {
			let summary = bind_fields(doc, sheet, sum_node, body_node);
			doc.set_state(root, Editing { summary, spread, by_commit, committing: phone && busy });
		}
	});
	if mounted.is_none() {
		sheet
			.panel_mut(app)
			.expect("mounted composer panel")
			.composer = Some(root);
	}
	if finished {
		committed(app, sheet);
	}
}

/// A commit (or amend) ran on the phone: on success, the composer folds and
/// the plain "Committed abc1234" note becomes a toast offering Push; a
/// failure keeps the draft (its error toast says why).
fn committed(app: &mut Tern, sheet: Sheet) {
	let Some(place) = sheet.origin(app).map(|origin| origin.root) else {
		return;
	};
	let Some(commit) = app.session.out.take_commit_toast(&place) else {
		touch::haptic(app, Haptic::Error);
		return;
	};
	touch::haptic(app, Haptic::Success);
	spread(app, sheet, false);
	let Some(repo) = sheet.repo(app) else {
		return;
	};
	let branch = repo.snap.head.branch().unwrap_or("HEAD").to_owned();
	let verb = if commit.amend {
		tr!("git.changes_composer.amended")
	} else {
		tr!("git.changes_composer.committed")
	};
	let title = if commit.push == Some(true) {
		tr!("git.changes_composer.verb_and_pushed_to_branch", verb = &verb, branch = &branch)
	} else {
		tr!("git.changes_composer.verb_to_branch", verb = &verb, branch = &branch)
	};
	let sha = stencil_git::model::short(&commit.id);
	let subject = repo
		.snap
		.commits
		.first()
		.filter(|c| c.id == commit.id)
		.map_or("", |c| c.summary.as_str());
	let sub = format!("{sha} {subject}").trim().to_owned();
	if commit.push.is_some() {
		stencil_kit::toast_level(&mut app.ui, stencil_kit::ToastLevel::Success, &title, &sub);
		return;
	}
	stencil_kit::toast_action(
		&mut app.ui,
		stencil_kit::ToastLevel::Success,
		&title,
		&sub,
		&tr!("git.changes_composer.push"),
		"",
		move |doc| {
			crate::view::defer(doc, move |app| {
				if let Some(origin) = sheet.origin(app) {
					git::run(app, &origin, Op::Push { force: false });
				}
				touch::haptic(app, Haptic::Light);
				app.render();
			});
		},
	);
}

/// Spreads (`open`) or folds `sheet`'s phone composer; spreading focuses
/// the summary, the draft staying either way.
pub fn spread(app: &mut Tern, sheet: Sheet, open: bool) {
	let Some(root) = sheet.panel(app).and_then(|p| p.composer) else {
		return;
	};
	let Some(edit) = app.ui.state_mut::<Editing>(root) else {
		return;
	};
	if edit.spread != Some(!open) {
		return;
	}
	edit.spread = Some(open);
	let summary = edit.summary;
	sync(app, sheet);
	if open {
		app.ui.focus(summary);
	} else if app
		.ui
		.focused()
		.is_some_and(|f| app.ui.ancestors(f).any(|a| a == root))
	{
		app.ui.blur();
	}
}

/// Syncs every sheet's composer, so the others on the repository show what
/// was just typed in one.
fn sync_every(app: &mut Tern) {
	let blocks = git::mounted(app).into_iter().map(Sheet::Block);
	for sheet in blocks.chain([Sheet::Changes]) {
		sync(app, sheet);
	}
}

fn compose_task(repo: &RepoSession) -> Option<&AiState> {
	repo
		.ai
		.as_ref()
		.filter(|a| a.task == AiAsk::Compose)
		.map(|a| &a.state)
}

/// Patch directly from the repository. Neither the message nor the working
/// tree is copied into a second view model.
fn patch(
	doc: &mut Document,
	sheet: Sheet,
	root: NodeId,
	repo: &RepoSession,
	spread: Option<bool>,
	busy: bool,
	by_commit: bool,
) -> (NodeId, NodeId) {
	let task = compose_task(repo);
	let c = &repo.composer;
	let phone = spread.is_some();
	let summary = c.summary.trim();
	let len = c.summary.trim_end().chars().count();
	let staged = repo.snap.working.staged().count();
	let dirty = repo.snap.working.is_dirty();
	let generate = empty_form(repo) && dirty;
	let ai = matches!(task, Some(AiState::Loading));
	let error = match task {
		Some(AiState::Failed(e)) => Some(e.as_str()),
		_ => None,
	};
	let ai_label = if phone && !summary.is_empty() {
		tr!("git.changes_composer.rewrite")
	} else {
		tr!("git.changes_composer.write_it")
	};
	let label = if busy {
		tr!("git.changes_composer.committing").into_owned()
	} else if by_commit {
		tr!("git.changes_composer.writing_message").into_owned()
	} else if generate {
		tr!("git.changes_composer.commit").into_owned()
	} else if c.amend {
		String::from(if phone {
			tr!("git.changes_composer.amend")
		} else {
			tr!("git.changes_composer.amend_commit")
		})
	} else if staged == 0 {
		tr!("git.changes_composer.nothing_to_commit").into_owned()
	} else if phone {
		tr!("git.changes_composer.commit_value", value = staged)
	} else {
		tr!("git.changes_composer.commit_count", count = staged)
	};
	let can = repo.can_commit() || generate;
	let off = !can || busy || ai;
	let ai_off = ai || (!generate && staged == 0 && !c.amend);
	let why = if can || busy || ai {
		None
	} else if !c.amend && staged == 0 {
		dirty.then(|| tr!("git.changes_composer.stage_changes_to_commit_them"))
	} else {
		Some(tr!("git.changes_composer.add_a_summary_to_commit"))
	};
	let show_note = error.is_some() || why.is_some() || len > LIMIT;

	let phone_meter = phone.then(|| {
		let staged_text = if staged == 0 {
			tr!("git.changes_composer.nothing_staged").into_owned()
		} else {
			let (added, removed) = repo
				.snap
				.working
				.files
				.iter()
				.filter_map(|f| f.staged_stat)
				.fold((0, 0), |(a, d), (fa, fd)| (a + fa, d + fd));
			tr!(
				"git.changes_composer.value_staged_value2_value3",
				value = staged,
				value2 = added,
				value3 = removed
			)
		};
		let pushed = c.amend
			&& repo
				.snap
				.branches
				.iter()
				.any(|b| b.current && b.upstream.is_some() && b.ahead == 0);
		let amend = match (repo.snap.head.oid(), c.amend) {
			(Some(id), true) => {
				let sha = stencil_git::model::short(id);
				if pushed {
					tr!("git.changes_composer.amending_sha_pushed_needs_a_force", sha = sha)
				} else {
					tr!("git.changes_composer.amending_sha_not_pushed_yet", sha = sha)
				}
			},
			_ => tr!("git.changes_composer.amend_off").into_owned(),
		};
		let pill_text = if summary.is_empty() {
			tr!("git.changes_composer.commit_summary")
		} else {
			std::borrow::Cow::Borrowed(summary)
		};
		let pill_label = if busy {
			tr!("git.changes_composer.committing").into_owned()
		} else if ai {
			tr!("git.changes_composer.writing").into_owned()
		} else if c.amend {
			tr!("git.changes_composer.amend").into_owned()
		} else if generate {
			tr!("git.changes_composer.commit").into_owned()
		} else {
			tr!("git.changes_composer.commit_value", value = staged)
		};
		(staged_text, amend, pushed, pill_text, pill_label)
	});

	let mut sum_node = NodeId::default();
	let mut body_node = NodeId::default();

	ui!(patch doc, root =>
		<div class="ki-composer" class:kp-cm={phone} class:fold={spread == Some(false)}>
		if let Some((staged_txt, amend_txt, pushed, pill_text, pill_label)) = phone_meter {
			<div class="kp-cm-meter" aria-hidden="true">
				<span class="st" class:on={staged > 0}>{staged_txt}</span>
				<span class="am" class:on={c.amend} class:warn={pushed}>{amend_txt}</span>
			</div>
			<div class="kp-cm-pill">
				<button class="kp-cm-open" aria-label={tr!("git.changes_composer.write_the_commit_message")}
					on:click={ComposerAction::Spread(sheet, true)}>
					<span class="kp-cm-text" class:ph={summary.is_empty()}>{pill_text}</span>
				</button>
				<button class="kp-cm-ai tp-press tp-btn"
					title={tr!("git.changes_composer.write_the_message_from_the_staged")}
					aria-label={tr!("git.changes_composer.write_the_message_with_ai")}
					on:click={ComposerAction::AskAi(sheet)}><i:sparkle/></button>
				<button class="kp-cm-go tp-press tp-btn" class:busy={busy || ai} disabled={off}
					on:click={ComposerAction::PhoneGo(sheet)}>
					<span class="ki-spin"/><span>{pill_label}</span>
				</button>
			</div>
			<div class="kp-cm-top">
				<span class="t">{tr!("git.changes_composer.commit")}</span>
				<button class="kp-cm-fold tp-press tp-btn"
					title={tr!("git.changes_composer.fold_the_draft_stays")}
					aria-label={tr!("git.changes_composer.fold_the_composer")}
					on:click={ComposerAction::Spread(sheet, false)}><i:chev/></button>
			</div>
		}
		<div class="ki-cm-sum">
			<TextField ref={&mut sum_node} class="ki-sum-frame"
				on:action={move |doc, node, act: &FieldAction| match act {
					FieldAction::Input(text) => doc.emit(node, ComposerAction::Summary(sheet, text.clone())),
					FieldAction::Submit(_) | FieldAction::Escape => false,
				}}
				props={TextField::default()
					.value(c.summary.as_str())
					.key(c.stamp)
					.placeholder(tr!("git.changes_composer.summary"))
					.label(tr!("git.changes_composer.commit_summary_2"))}/>
			<span class="ki-count72" class:warn={len > LIMIT} class:zero={len == 0}
				title={tr!("git.changes_composer.summary_length_72_is_the_convention")}>{len}</span>
		</div>
		<TextArea ref={&mut body_node} class="ki-desc-frame"
			on:action={move |doc, node, act: &TextAreaAction| {
				let TextAreaAction::Input(text) = act;
				doc.emit(node, ComposerAction::Body(sheet, text.clone()))
			}}
			props={TextArea::default()
				.value(c.body.as_str())
				.key(c.stamp)
				.placeholder(tr!("git.changes_composer.why_this_change"))
				.label(tr!("git.changes_composer.commit_description"))
				.spellcheck(false)
				.min_rows(2)
				.max_rows(10)
				.submit_policy(SubmitPolicy::Never)}/>
		<div class="ki-cm-note" class:show={show_note} class:err={error.is_some()}>
			if let Some(error) = error {
				<span class="t"><i:warn/>{error}</span>
				<button class="ki-mini" title={tr!("git.changes_composer.dismiss")}
					aria-label={tr!("git.changes_composer.dismiss")}
					on:click={ComposerAction::DismissAi(sheet)}><i:x/></button>
			} else if let Some(why) = why {
				<span class="t">{why}</span>
			} else if len > LIMIT {
				<span class="t warn">{tr!("git.changes_composer.summary_is_value_characters_over_limit", value = len - LIMIT, limit = LIMIT)}</span>
			}
		</div>
		<div class="ki-cm-act">
			<button class="ki-cm-t ai" class:busy={ai && !by_commit} disabled={ai_off}
				title={tr!("git.changes_composer.write_the_message_from_the_staged")}
				aria-label={ai_label}
				on:click={ComposerAction::AskAi(sheet)}>
				<i:sparkle/><span class="ki-spin"/>
			</button>
			<button class="ki-cm-t amend" class:on={c.amend} role="switch" data-preserve-focus=""
				aria-checked={if c.amend { "true" } else { "false" }}
				title={tr!("git.changes_composer.amend_the_last_commit_its_message")}
				aria-label={tr!("git.changes_composer.amend")}
				on:click={ComposerAction::ToggleAmend(sheet)}>
				<i:amend/>
			</button>
			<div class="ki-split">
				<button class="btn sm ki-commit" class:busy={busy || by_commit} disabled={off}
					title={commit_title()}
					on:click={ComposerAction::Commit(sheet)}>
					<span class="ki-spin"/><span>{label}</span>
				</button>
				<button class="btn sm ki-chev" hidden={generate} disabled={off}
					title={tr!("git.changes_composer.commit_options")}
					aria-label={tr!("git.changes_composer.commit_options")}
					on:click={move |doc: &mut Document, ev| doc.emit(ev.current, ComposerAction::Options(sheet, ev.current))}>
					<i:chev/>
				</button>
			</div>
		</div>
		</div>
	);
	(sum_node, body_node)
}

/// Bind the two native editor inputs once. Enter targets the description
/// directly; only the summary is a focus destination outside the composer.
fn bind_fields(doc: &mut Document, sheet: Sheet, sum_node: NodeId, body_node: NodeId) -> NodeId {
	let summary = doc
		.component_state::<TextField>(sum_node)
		.expect("mounted composer summary")
		.field()
		.input;
	let body = doc
		.component_state::<TextArea>(body_node)
		.expect("mounted composer body")
		.area()
		.input;
	doc.add_class(summary, "ki-summary");
	doc.add_class(body, "ki-desc");
	for node in [summary, body] {
		doc.on(node, EventKind::KeyDown, move |doc, ev| {
			if ev.key != Some(Key::Enter) {
				return;
			}
			let cmd = ev.mods.primary || ev.mods.secondary;
			let shift = ev.mods.shift;
			if cmd || node == summary {
				ev.prevent();
				ev.stop();
				if cmd {
					crate::view::defer(doc, move |app| commit(app, sheet, shift));
				} else {
					doc.focus(body);
				}
			}
		});
	}
	summary
}

/// The commit button's title: its field keys ([`key`]) for the keyboard in
/// effect.
fn commit_title() -> String {
	let commit = keymap::chord_label("cmd+enter");
	let push = keymap::chord_label("shift+cmd+enter");
	tr!("git.changes_composer.commit_commit_commit_and_push_push", commit = &commit, push = &push)
}

/// The summary typed into `sheet`'s composer (one line: the field takes a
/// pasted line break as a space).
fn typed_summary(app: &mut Tern, sheet: Sheet, text: &str) {
	if let Some(origin) = sheet.origin(app) {
		app.session
			.repos
			.with(&origin.root, |repo, _| repo.set_summary(text));
	}
	sync_every(app);
}

/// Commits (and pushes when `push`); an empty form instead generates the
/// message (`omp git`'s empty commit form).
fn commit(app: &mut Tern, sheet: Sheet, push: bool) {
	let Some(origin) = sheet.origin(app) else {
		return;
	};
	if app.session.repos.get(&origin.root).is_some_and(empty_form) {
		app.session.repos.ask_ai_compose(&origin.root);
		if let Some(root) = sheet.panel(app).and_then(|p| p.composer)
			&& let Some(edit) = app.ui.state_mut::<Editing>(root)
		{
			edit.by_commit = true;
		}
	} else {
		app.session
			.repos
			.with(&origin.root, |repo, notes| repo.commit(push, notes));
	}
	app.render();
}

/// Whether the composer is empty (no summary, no body, not amending).
fn empty_form(repo: &RepoSession) -> bool {
	let c = &repo.composer;
	!c.amend && c.summary.trim().is_empty() && c.body.trim().is_empty()
}

/// The Commit button's options menu.
fn options(app: &mut Tern, sheet: Sheet, anchor: NodeId) {
	let can = sheet.repo(app).is_some_and(RepoSession::can_commit);
	if !can {
		return;
	}
	let items = vec![
		MenuItem::new(tr!("git.changes_composer.commit_and_push"))
			.lead(Icon::Push)
			.on_click(move |doc| crate::view::defer(doc, move |app| commit(app, sheet, true))),
		MenuItem::new(tr!("git.changes_composer.commit"))
			.lead(Icon::Check)
			.on_click(move |doc| crate::view::defer(doc, move |app| commit(app, sheet, false))),
	];
	menus::toggle_below(app, anchor, items);
}
