//! A git block's toolbar, a row across the top of the block.
//!
//! It shows the checked-out branch (with ahead / behind; a click switches
//! branches),
//! the sync group (fetch, pull with its mode menu, push), undo / redo and
//! quick actions (new branch, stash, pop, more), as compact icon buttons in
//! `.gb-tools`. Fetch, pull and push spin while they run. The plugins'
//! buttons (`tern.git.button`) are a group of their own at the end.

use stencil_git::{
	model::{Head, LfsOp, PullMode, short},
	ops::Op,
	repo::{PendingKind, RepoSession},
};
use stencil_i18n::tr;
use stencil_kit::MenuItem;
use stencil_ui::{Document, NodeId, RetainedComponent, Tag, ui};
use tern_icons::Icon;

use super::{Origin, dialog::Form, menus};
use crate::{
	plugins::{self, GitSpot, PaneButton},
	view::Tern,
};

/// What the branch button and the counts show.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Tools {
	/// The repository Back returns to (its name).
	back:  Option<String>,
	/// HEAD's label and whether detached.
	head:  Option<(String, bool)>,
	/// Ahead / behind the upstream.
	ab:    (u32, u32),
	/// Only a complete snapshot allows repository actions.
	ready: bool,
	/// Whether fetch, pull and push are running.
	busy:  (bool, bool, bool),
	/// Undo / redo available.
	undo:  (bool, bool),
	/// The plugins' buttons.
	extra: Vec<PaneButton>,
}

/// Actions emitted by controls in [`ToolbarView`].
#[derive(Clone)]
enum ToolbarAction {
	Back,
	Branches,
	Fetch,
	Pull,
	PullMenu(NodeId),
	Push,
	Undo,
	Redo,
	NewBranch,
	Stash,
	PopStash,
	MoreMenu(NodeId),
	/// A plugin's button.
	Plugin {
		plugin: String,
		id:     String,
	},
}

/// Retained component for a git block's top toolbar.
struct ToolbarView;

impl RetainedComponent for ToolbarView {
	type Action = ToolbarAction;
	type Props<'a> = Tools;
	type State = Tools;

	fn mount(doc: &mut Document, parent: NodeId, props: Tools) -> (NodeId, Tools) {
		let root = doc.create(Tag::Div);
		doc.append(parent, root);
		stencil_kit::Toolbar::attach(doc, root);
		(root, props)
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut Tools, props: Tools) {
		*state = props;
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut Tools) {
		let has_repo = state.head.is_some();
		let (fetch, pull, push) = state.busy;
		let (ahead, behind) = state.ab;
		let detached = state.head.as_ref().is_some_and(|(_, d)| *d);
		let back_title = state
			.back
			.as_deref()
			.map(|name| tr!("git.toolbar.back_to_name", name = name));
		let undo_title = super::titled(&tr!("git.toolbar.undo"), crate::view::keymap::GitKey::Undo);
		let redo_title = super::titled(&tr!("git.toolbar.redo"), crate::view::keymap::GitKey::Redo);
		let branch_title =
			super::titled(&tr!("git.toolbar.new_branch"), crate::view::keymap::GitKey::NewBranch);
		ui!(patch doc, root =>
			<div class="gb-tb-root" style="display:contents">
				<button class="icon-btn gb-tb" class:gone={state.back.is_none()}
					aria-label={tr!("git.toolbar.back")} title={back_title}
					on:click={ToolbarAction::Back}><i:back/></button>
				<button class="gb-tb-branch" class:gone={!has_repo} class:detached={detached}
					disabled={!state.ready}
					title={tr!("git.toolbar.switch_branch")}
					on:click={ToolbarAction::Branches}>
					if let Some((head, _)) = &state.head {
						<i:branch/>
						<span class="nm">{head.clone()}</span>
						if state.ab != (0, 0) {
							<span class="ab">
								if ahead > 0 { <span>"↑"<b>{ahead}</b></span> }
								if behind > 0 { <span>"↓"<b>{behind}</b></span> }
							</span>
						}
					}
				</button>
				<div class="gb-grp" role="group" aria-label={tr!("git.toolbar.sync")}>
					<button class="icon-btn gb-tb sy" class:busy={fetch} disabled={!state.ready}
						aria-label={tr!("git.toolbar.fetch_all_remotes")}
						title={tr!("git.toolbar.fetch_all_remotes")}
						on:click={ToolbarAction::Fetch}><i:fetch/></button>
					<button class="icon-btn gb-tb sy" class:busy={pull} disabled={!state.ready}
						aria-label={tr!("git.toolbar.pull")} title={tr!("git.toolbar.pull")}
						on:click={ToolbarAction::Pull}>
						<i:pull/>
						if behind > 0 { <span class="n">{behind}</span> }
					</button>
					<button class="icon-btn gb-tb sy chev" disabled={!state.ready}
						aria-label={tr!("git.toolbar.pull_options")}
						title={tr!("git.toolbar.pull_options")}
						on:click={|doc: &mut Document, ev: &mut stencil_ui::Event| {
							doc.emit(ev.current, ToolbarAction::PullMenu(ev.current));
						}}><i:chev/></button>
					<button class="icon-btn gb-tb sy" class:busy={push} disabled={!state.ready}
						aria-label={tr!("git.toolbar.push")} title={tr!("git.toolbar.push")}
						on:click={ToolbarAction::Push}>
						<i:push/>
						if ahead > 0 { <span class="n">{ahead}</span> }
					</button>
				</div>
				<div class="gb-grp" role="group" aria-label={tr!("git.toolbar.history")}>
					<button class="icon-btn gb-tb" disabled={!state.undo.0}
						aria-label={tr!("git.toolbar.undo")} title={undo_title}
						on:click={ToolbarAction::Undo}><i:undo/></button>
					<button class="icon-btn gb-tb" disabled={!state.undo.1}
						aria-label={tr!("git.toolbar.redo")} title={redo_title}
						on:click={ToolbarAction::Redo}><i:redo/></button>
				</div>
				<div class="gb-grp" class:no-repo={!has_repo} role="group"
					aria-label={tr!("git.toolbar.actions")}>
					<button class="icon-btn gb-tb" disabled={!state.ready}
						aria-label={tr!("git.toolbar.new_branch")} title={branch_title}
						on:click={ToolbarAction::NewBranch}><i:branch/></button>
					<button class="icon-btn gb-tb" disabled={!state.ready}
						aria-label={tr!("git.toolbar.stash_changes")}
						title={tr!("git.toolbar.stash_changes")}
						on:click={ToolbarAction::Stash}><i:stash/></button>
					<button class="icon-btn gb-tb" disabled={!state.ready}
						aria-label={tr!("git.toolbar.pop_stash")}
						title={tr!("git.toolbar.pop_stash")}
						on:click={ToolbarAction::PopStash}><i:rewind/></button>
					<button class="icon-btn gb-tb" disabled={!state.ready}
						aria-label={tr!("git.toolbar.more_actions")}
						title={tr!("git.toolbar.more_actions")}
						on:click={|doc: &mut Document, ev: &mut stencil_ui::Event| {
							doc.emit(ev.current, ToolbarAction::MoreMenu(ev.current));
						}}><i:more/></button>
				</div>
				if has_repo && !state.extra.is_empty() {
					<div class="gb-grp gb-plugins" role="group" aria-label={tr!("prefs.plugins.plugins")}>
						for b in &state.extra, key = (b.plugin.clone(), b.id.clone()) {
							<button class="icon-btn gb-tb gb-plugin"
								data-plugin={b.plugin.as_str()} data-id={b.id.as_str()}
								aria-label={b.title.as_str()} title={b.title.as_str()}
								on:click={ToolbarAction::Plugin { plugin: b.plugin.clone(), id: b.id.clone() }}>
								<Icon props={tern_surface::icons::named(&b.icon).unwrap_or(Icon::Puzzle)}/>
							</button>
						}
					</div>
				}
			</div>
		);
	}
}

/// Runs `f` with git block `id`'s repository, from that block.
fn act(app: &mut Tern, id: u64, f: impl FnOnce(&mut Tern, &Origin)) {
	if let Some(origin) = Origin::block(app, id) {
		f(app, &origin);
	}
}

/// Handles a [`ToolbarAction`] for git block `id`.
fn on_action(app: &mut Tern, id: u64, action: &ToolbarAction) {
	match action {
		ToolbarAction::Back => super::back(app, id),
		ToolbarAction::Branches => act(app, id, super::palette::branches),
		ToolbarAction::Fetch => act(app, id, |app, origin| {
			app.session.repos.fetch(&origin.root);
			app.render();
		}),
		ToolbarAction::Pull => act(app, id, |app, origin| {
			app.session.repos.pull(&origin.root, None);
			app.render();
		}),
		ToolbarAction::PullMenu(anchor) => pull_menu(app, id, *anchor),
		ToolbarAction::Push => act(app, id, |app, origin| {
			super::run(app, origin, Op::Push { force: false });
			app.render();
		}),
		ToolbarAction::Undo => act(app, id, undo),
		ToolbarAction::Redo => act(app, id, redo),
		ToolbarAction::NewBranch => act(app, id, new_branch),
		ToolbarAction::Stash => act(app, id, |app, origin| {
			super::run(app, origin, Op::Stash(None));
			app.render();
		}),
		ToolbarAction::PopStash => act(app, id, |app, origin| {
			super::run(app, origin, Op::StashPop(0));
			app.render();
		}),
		ToolbarAction::MoreMenu(anchor) => more_menu(app, id, *anchor),
		ToolbarAction::Plugin { plugin, id: button } => act(app, id, |app, origin| {
			let git = origin.plugin_input(app);
			plugins::git_entry(app, GitSpot::Toolbar, plugin, button, &git);
		}),
	}
}

/// What git block `id`'s toolbar shows.
fn tools(app: &Tern, id: u64) -> Tools {
	let repo = super::repo(app, id);
	let head = repo.map(|r| match &r.snap.head {
		Head::Branch { name, .. } => (name.clone(), false),
		Head::Detached { oid } => (short(oid).to_owned(), true),
	});
	let ab = repo
		.and_then(|r| r.snap.branches.iter().find(|b| b.current))
		.map_or_default(|b| (b.ahead, b.behind));
	let busy = repo.map_or_default(sync_running);
	let undo = repo.map_or_default(|r| (!r.undo.is_empty(), !r.redo.is_empty()));
	let back = app
		.session
		.pane(id)
		.and_then(|p| p.git()?.back.last())
		.map(|root| {
			root
				.file_name()
				.map_or_else(|| root.display().to_string(), |n| n.to_string_lossy().into_owned())
		});
	let ready = repo.is_some_and(|r| r.ready);
	let extra = app.plugins.git_entries(GitSpot::Toolbar).to_vec();
	Tools { back, head, ab, ready, busy, undo, extra }
}

/// Whether this repository's fetch, pull and push controls are busy, in that
/// order.
pub(super) fn sync_running(repo: &RepoSession) -> (bool, bool, bool) {
	let (mut fetch, mut pull, mut push) = (false, false, false);
	for p in &repo.running {
		match repo.pending_kind(p.ticket) {
			Some(PendingKind::Fetch) => fetch = true,
			Some(PendingKind::Pull) => pull = true,
			Some(PendingKind::Push | PendingKind::PushTag | PendingKind::CommitAndPush) => {
				push = true;
			},
			_ => {},
		}
	}
	(fetch, pull, push)
}

/// Syncs git block `id`'s branch, counts and states.
pub(super) fn sync(app: &mut Tern, id: u64, host: NodeId) {
	let _span = tracing::trace_span!("git_toolbar_sync", id).entered();
	let next = tools(app, id);
	ui!(retain &mut app.ui, host =>
		<ToolbarView props={next} on:action={move |doc, _, action: &ToolbarAction| {
			let action = action.clone();
			crate::view::defer(doc, move |app| on_action(app, id, &action));
			true
		}}/>
	);
}

/// Undoes the newest recorded operation in `origin`'s repository.
pub fn undo(app: &mut Tern, origin: &Origin) {
	app.session
		.repos
		.with(&origin.root, |repo, notes| repo.undo(notes));
	app.render();
}

/// Redoes the newest undone operation in `origin`'s repository.
pub fn redo(app: &mut Tern, origin: &Origin) {
	app.session
		.repos
		.with(&origin.root, |repo, notes| repo.redo(notes));
	app.render();
}

/// Opens the new-branch form at `HEAD` (or the selected commit) of
/// `origin`'s repository.
pub fn new_branch(app: &mut Tern, origin: &Origin) {
	let Some(repo) = app.session.repos.get(&origin.root) else {
		return;
	};
	let at = repo.sel.commit().map(str::to_owned);
	super::dialog::open(app, origin, Form::CreateBranch { at });
}

/// Git block `id`'s pull-mode menu: pulls with the picked mode and
/// remembers it.
fn pull_menu(app: &mut Tern, id: u64, anchor: NodeId) {
	let Some(origin) = Origin::block(app, id) else {
		return;
	};
	let current = app.session.settings.git.pull_mode;
	let items = PullMode::ALL
		.into_iter()
		.map(|mode| {
			let origin = origin.clone();
			let item = MenuItem::new(mode.label()).on_click(move |doc| {
				let origin = origin.clone();
				crate::view::defer(doc, move |app| {
					app.session.settings.git.pull_mode = mode;
					app.session.save_settings();
					app.session.repos.pull(&origin.root, Some(mode));
					app.render();
				});
			});
			if mode == current {
				item.lead(Icon::Check)
			} else {
				item.lead(Icon::Pull)
			}
		})
		.collect();
	menus::toggle_below(app, anchor, items);
}

/// Git block `id`'s more actions: fetch, new branch, stash, add remote,
/// LFS operations, the repository in a terminal or an external editor, the
/// staged changes.
fn more_menu(app: &mut Tern, id: u64, anchor: NodeId) {
	let Some(origin) = Origin::block(app, id) else {
		return;
	};
	let o = origin.clone();
	let mut items = vec![
		MenuItem::new(tr!("git.toolbar.fetch_all_remotes"))
			.lead(Icon::Fetch)
			.on_click(move |doc| {
				let o = o.clone();
				crate::view::defer(doc, move |app| {
					app.session.repos.fetch(&o.root);
					app.render();
				});
			}),
	];
	let o = origin.clone();
	items.push(
		MenuItem::new(tr!("git.toolbar.create_branch"))
			.lead(Icon::Branch)
			.sub(crate::view::menus::chord(&crate::view::keymap::shown_caps(
				&crate::view::keymap::Action::Git(crate::view::keymap::GitKey::NewBranch),
			)))
			.on_click(move |doc| {
				let o = o.clone();
				crate::view::defer(doc, move |app| new_branch(app, &o));
			}),
	);
	let o = origin.clone();
	items.push(
		MenuItem::new(tr!("git.toolbar.stash_changes"))
			.lead(Icon::Stash)
			.on_click(move |doc| {
				let o = o.clone();
				crate::view::defer(doc, move |app| {
					super::run(app, &o, Op::Stash(None));
					app.render();
				});
			}),
	);
	let o = origin.clone();
	items.push(
		MenuItem::new(tr!("git.toolbar.add_remote"))
			.lead(Icon::Globe)
			.on_click(move |doc| {
				let o = o.clone();
				crate::view::defer(doc, move |app| super::dialog::open(app, &o, Form::AddRemote));
			}),
	);
	items.push(MenuItem::separator());
	for lfs in LfsOp::ALL {
		let o = origin.clone();
		items.push(
			MenuItem::new(format!("LFS {}", lfs.as_str()))
				.lead(Icon::Database)
				.on_click(move |doc| {
					let o = o.clone();
					crate::view::defer(doc, move |app| {
						super::run(app, &o, Op::Lfs(lfs));
						app.render();
					});
				}),
		);
	}
	items.push(MenuItem::separator());
	let o = origin.clone();
	items.push(
		MenuItem::new(tr!("git.toolbar.open_terminal_here"))
			.lead(Icon::Terminal)
			.on_click(move |doc| {
				let o = o.clone();
				crate::view::defer(doc, move |app| menus::external_terminal(app, &o, None));
			}),
	);
	#[cfg(desktop)]
	if menus::here(&origin) {
		let o = origin.clone();
		items.push(
			MenuItem::new(tr!("git.toolbar.open_in_external_editor"))
				.lead(Icon::Open)
				.on_click(move |doc| {
					let o = o.clone();
					crate::view::defer(doc, move |app| menus::external_editor(app, &o, None));
				}),
		);
	}
	let staged = app
		.session
		.repos
		.get(&origin.root)
		.is_some_and(|r| r.snap.working.staged().next().is_some());
	if staged {
		items.push(
			MenuItem::new(tr!("git.toolbar.view_staged_changes"))
				.lead(Icon::Diff)
				.on_click(move |doc| {
					let origin = origin.clone();
					crate::view::defer(doc, move |app| {
						app.session
							.repos
							.with(&origin.root, |repo, _| repo.select_wip());
						super::changes::show(app, &origin);
						app.render();
					});
				}),
		);
	}
	menus::toggle_below(app, anchor, items);
}
