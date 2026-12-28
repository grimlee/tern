//! Git context menus, and the external-tool actions they offer.
//!
//! Menus: commit, branch, branch folder, tag, stash, file, ref drop and
//! picked diff rows, each about a repository ([`Origin`]); a file's and the
//! rows' end with the plugins' items (`tern.git`). Actions: copy,
//! reveal, open in the default app and the external editor (for a
//! repository on this machine, [`here`]), a shell block in the repository
//! and a remote's web page where web links open. The menus are
//! Tern's popovers ([`crate::view::menus`]): one is open at a time, and
//! input outside it or Escape closes it.

use std::{
	path::{Path, PathBuf},
	rc::Rc,
};

use stencil_git::{
	model::{Change, DiffRequest, Head, ResetMode, ReviewSource, Scope, Snapshot, WorktreeKind},
	notes::Level,
	ops::Op,
	repo::{OpenMode, RowAction, Selection},
};
use stencil_i18n::tr;
use stencil_kit::{MenuHandle, MenuItem};
#[cfg(desktop)]
use stencil_os::console::windowless;
use stencil_ui::NodeId;
use tern_icons::Icon;

use super::{Origin, dialog::Form};
use crate::{
	layout::Axis,
	plugins::{self, GitInput, GitSpot},
	view::Tern,
};

/// Opens `items` with the top-left corner at viewport (`x`, `y`), shifted
/// to stay on screen; replaces any open menu. `None` without items (the
/// open menu still closes).
pub fn open_at(app: &mut Tern, x: f32, y: f32, items: Vec<MenuItem>) -> Option<MenuHandle> {
	if items.is_empty() {
		crate::view::menus::close(app);
		return None;
	}
	let handle = crate::view::menus::open_at(app, x, y, items);
	skin(app, handle.root);
	Some(handle)
}

fn skin(app: &mut Tern, root: NodeId) {
	app.ui.add_class(root, "gb-menu");
	app.ui
		.attach_component_sheets(root, stencil_kit::POPUP_HOST, &[super::DIALOG]);
}

/// Opens `items` under toggle control `anchor`, left-aligned with it, or
/// closes them on its second click ([`crate::view::menus::toggle_at`]).
pub fn toggle_below(app: &mut Tern, anchor: NodeId, items: Vec<MenuItem>) {
	if items.is_empty() {
		crate::view::menus::close(app);
		return;
	}
	let r = app.ui.rect_now(anchor).raw();
	if let Some(handle) = crate::view::menus::toggle_at(app, anchor, r.x, r.y + r.h + 6.0, items) {
		skin(app, handle.root);
	}
}

/// Runs `op` in `origin`'s repository and re-renders.
fn run(app: &mut Tern, origin: &Origin, op: Op) {
	super::run(app, origin, op);
	app.render();
}

/// The checked-out branch name of `origin`'s repository (`None` when
/// detached or not open).
fn current(app: &Tern, origin: &Origin) -> Option<String> {
	app.session
		.repos
		.get(&origin.root)
		.and_then(|r| r.snap.head.branch().map(str::to_owned))
}

/// Opens a git block on `origin`'s repository unless the action came from
/// one: what follows shows in a block (the inspector, the diff surface).
fn reveal(app: &mut Tern, origin: &Origin) {
	if origin.block.is_none() {
		super::reveal(app, &origin.root);
	}
}

// ------------------------------------------------------------------ commit

/// The commit menu for `id`.
pub fn commit(app: &mut Tern, origin: &Origin, id: &str, x: f32, y: f32) {
	let Some(repo) = app.session.repos.get(&origin.root) else {
		return;
	};
	let is_head = repo.snap.head.oid() == Some(id);
	let subject = repo
		.snap
		.commits
		.iter()
		.find(|c| c.id == id)
		.map_or_default(|c| c.subject.clone());
	// The commits selected with it are reviewed as one change.
	let review = match &repo.sel {
		Selection::Commits { ids, .. } if ids.len() > 1 && ids.iter().any(|i| i == id) => {
			ReviewSource::Range { oldest: ids[ids.len() - 1].clone(), newest: ids[0].clone() }
		},
		_ => ReviewSource::Commit(id.to_owned()),
	};
	let review_label = match &review {
		ReviewSource::Range { .. } => tr!("git.menus.review_selected_commits").into_owned(),
		_ => tr!("git.menus.review").into_owned(),
	};
	let branch = current(app, origin).unwrap_or_else(|| String::from("HEAD"));
	let id = id.to_owned();
	let mut items = vec![
		MenuItem::new(review_label).lead(Icon::Diff).on_click({
			let o = origin.clone();
			move |doc| {
				let (o, review) = (o.clone(), review.clone());
				crate::view::defer(doc, move |app| super::review::open(app, &o.root, Some(review)));
			}
		}),
		item(&tr!("git.menus.explain_with_ai"), Icon::Sparkle, {
			let (o, id) = (origin.clone(), id.clone());
			move |app| {
				reveal(app, &o);
				app.session
					.repos
					.with(&o.root, |repo, _| repo.select_commit(&id, false, false));
				app.session.repos.ask_ai_commit(&o.root);
				app.render();
			}
		}),
		MenuItem::separator(),
	];
	// The checked-out commit has no Checkout.
	if !is_head {
		items.push(item(&tr!("git.menus.checkout"), Icon::Commit, {
			let (o, id) = (origin.clone(), id.clone());
			move |app| run(app, &o, Op::CheckoutDetached(id.clone()))
		}));
	}
	items.extend([
		item(&tr!("git.menus.create_branch_here"), Icon::Branch, {
			let (o, id) = (origin.clone(), id.clone());
			move |app| super::dialog::open(app, &o, Form::CreateBranch { at: Some(id.clone()) })
		}),
		item(&tr!("git.menus.create_tag_here"), Icon::Tag, {
			let (o, id) = (origin.clone(), id.clone());
			move |app| super::dialog::open(app, &o, Form::CreateTag { at: id.clone() })
		}),
		MenuItem::separator(),
	]);
	if is_head {
		let o = origin.clone();
		items.push(item(&tr!("git.menus.edit_message"), Icon::Pen, move |app| {
			let detail = app
				.session
				.repos
				.get(&o.root)
				.and_then(|r| r.detail.clone());
			let (summary, body) = detail.map_or_default(|d| (d.subject.clone(), d.body.clone()));
			super::dialog::open(app, &o, Form::EditMessage { summary, body });
		}));
	} else {
		// HEAD is already on its branch: no cherry-pick of it.
		items.push(item(&tr!("git.menus.cherry_pick"), Icon::Cherry, {
			let (o, id) = (origin.clone(), id.clone());
			move |app| run(app, &o, Op::CherryPick(id.clone()))
		}));
	}
	items.push(item(&tr!("git.menus.revert"), Icon::Revert, {
		let (o, id) = (origin.clone(), id.clone());
		move |app| run(app, &o, Op::Revert(id.clone()))
	}));
	// Reset's modes, past a soft reset to HEAD (which moves nothing).
	let mut modes = Vec::new();
	for mode in [ResetMode::Soft, ResetMode::Mixed, ResetMode::Hard] {
		let (label, note) = match mode {
			ResetMode::Soft if is_head => continue,
			ResetMode::Soft => (tr!("git.menus.reset_keep_all"), "soft"),
			ResetMode::Mixed => (tr!("git.menus.reset_keep_working_copy"), "mixed"),
			ResetMode::Hard => (tr!("git.menus.reset_discard_all"), "hard"),
		};
		let (o, to) = (origin.clone(), id.clone());
		let entry = MenuItem::new(label).sub(note).on_click(move |doc| {
			let (o, to) = (o.clone(), to.clone());
			crate::view::defer(doc, move |app| {
				let op = Op::Reset { to, mode };
				if mode == ResetMode::Hard {
					super::dialog::open(app, &o, Form::Confirm {
						title: tr!("git.menus.reset_hard").into_owned(),
						body: String::from(tr!("git.menus.every_uncommitted_change_in_the_working")),
						action: tr!("git.menus.reset_hard_2").into_owned(),
						danger: true,
						op,
					});
				} else {
					run(app, &o, op);
				}
			});
		});
		modes.push(if mode == ResetMode::Hard {
			entry.danger()
		} else {
			entry
		});
	}
	items.push(
		MenuItem::submenu(
			tr!("git.menus.reset_branch_here", branch = stencil_i18n::Arg::display(&branch)),
			modes,
		)
		.lead(Icon::Rewind),
	);
	let copies = vec![
		item(&tr!("git.menus.copy_sha"), Icon::Hash, {
			let id = id.clone();
			move |app| copy(app, &id)
		}),
		item(&tr!("git.menus.copy_message"), Icon::Message, {
			let o = origin.clone();
			move |app| {
				let detail = app
					.session
					.repos
					.get(&o.root)
					.and_then(|r| r.detail.clone());
				let text = detail.map_or_else(
					|| subject.clone(),
					|d| {
						if d.body.is_empty() {
							d.subject.clone()
						} else {
							format!("{}\n\n{}", d.subject, d.body)
						}
					},
				);
				copy(app, &text);
			}
		}),
	];
	items.extend([
		MenuItem::separator(),
		MenuItem::submenu(tr!("git.menus.copy"), copies).lead(Icon::Copy),
		item(&tr!("git.menus.save_as_patch"), Icon::Download, {
			let o = origin.clone();
			move |app| super::dialog::open(app, &o, Form::SavePatch { id: id.clone() })
		}),
	]);
	open_at(app, x, y, items);
}

// ---------------------------------------------------------------- branches

/// The branch menu for local branch `name`, or remote-tracking
/// `remote/name` when `remote` is set.
pub fn branch(app: &mut Tern, origin: &Origin, name: &str, remote: Option<&str>, x: f32, y: f32) {
	let Some(repo) = app.session.repos.get(&origin.root) else {
		return;
	};
	let snap = Rc::clone(&repo.snap);
	let current = snap.head.branch().map(str::to_owned);
	let here = current.as_deref() == Some(name) && remote.is_none();
	let cur = current.unwrap_or_else(|| String::from("HEAD"));
	let full = remote.map_or_else(|| name.to_owned(), |r| format!("{r}/{name}"));
	let tip = snap
		.branches
		.iter()
		.find(|b| b.name == name && b.remote.as_deref() == remote)
		.map(|b| b.target.clone());
	let mut items = Vec::new();
	let (o, f) = (origin.clone(), full.clone());
	items.push(item(&tr!("git.menus.review"), Icon::Diff, move |app| {
		let branch = ReviewSource::Branch { tip: f.clone(), base: None };
		super::review::open(app, &o.root, Some(branch));
	}));
	items.push(MenuItem::separator());
	if !here {
		let (o, f) = (origin.clone(), full.clone());
		items.push(item(&tr!("git.menus.checkout"), Icon::Check, move |app| {
			run(app, &o, Op::Checkout(f.clone()));
		}));
		// Merge, rebase and fast-forward show only where they would move
		// HEAD.
		let stand = tip
			.as_deref()
			.map_or(super::pages::Lineage::UNKNOWN, |t| super::pages::lineage(&snap, t));
		if !stand.merged {
			let (o, f) = (origin.clone(), full.clone());
			items.push(
				MenuItem::new(tr!(
					"git.menus.merge_full_into_cur",
					full = &full,
					cur = stencil_i18n::Arg::display(&cur)
				))
				.lead(Icon::Merge)
				.on_click(move |doc| {
					let (o, f) = (o.clone(), f.clone());
					crate::view::defer(doc, move |app| run(app, &o, Op::Merge(f)));
				}),
			);
			let (o, f) = (origin.clone(), full.clone());
			items.push(
				MenuItem::new(tr!(
					"git.menus.rebase_cur_onto_full",
					cur = stencil_i18n::Arg::display(&cur),
					full = &full
				))
				.lead(Icon::Rebase)
				.on_click(move |doc| {
					let (o, f) = (o.clone(), f.clone());
					crate::view::defer(doc, move |app| run(app, &o, Op::Rebase(f)));
				}),
			);
		}
		if stand.ahead {
			let (o, f) = (origin.clone(), full.clone());
			items.push(
				MenuItem::new(tr!(
					"git.menus.fast_forward_cur_to_full",
					cur = stencil_i18n::Arg::display(&cur),
					full = &full
				))
				.lead(Icon::Push)
				.on_click(move |doc| {
					let (o, f) = (o.clone(), f.clone());
					crate::view::defer(doc, move |app| run(app, &o, Op::FastForward(f)));
				}),
			);
		}
		items.push(MenuItem::separator());
	}
	if remote.is_none() {
		let (o, at) = (origin.clone(), tip);
		items.push(item(&tr!("git.menus.create_branch_here"), Icon::Branch, move |app| {
			super::dialog::open(app, &o, Form::CreateBranch { at: at.clone() });
		}));
		let (o, n) = (origin.clone(), name.to_owned());
		items.push(item(&tr!("git.menus.rename"), Icon::Pen, move |app| {
			super::dialog::open(app, &o, Form::RenameBranch { name: n.clone() });
		}));
	}
	items.push(item(&tr!("git.menus.copy_name"), Icon::Copy, move |app| copy(app, &full)));
	if remote.is_none() && !here {
		let (o, n) = (origin.clone(), name.to_owned());
		items.push(MenuItem::separator());
		items.push(
			item(&tr!("git.menus.delete_ellipsis"), Icon::Trash, move |app| {
				super::dialog::open(app, &o, Form::Confirm {
					title:  tr!("git.menus.delete_n", n = stencil_i18n::Arg::display(&n)),
					body:   tr!("git.menus.the_branch_reference_is_removed_undo").into_owned(),
					action: tr!("git.menus.delete").into_owned(),
					danger: true,
					op:     Op::DeleteBranches(vec![n.clone()]),
				});
			})
			.danger(),
		);
	} else if let Some(r) = remote {
		let (o, r, n) = (origin.clone(), r.to_owned(), name.to_owned());
		items.push(MenuItem::separator());
		items.push(
			item(&tr!("git.menus.delete_on_remote"), Icon::Trash, move |app| {
				super::dialog::open(app, &o, Form::Confirm {
					title:  tr!(
						"git.menus.delete_r_n",
						r = stencil_i18n::Arg::display(&r),
						n = stencil_i18n::Arg::display(&n)
					),
					body:   tr!(
						"git.menus.runs_git_push_r_delete_n",
						r = stencil_i18n::Arg::display(&r),
						n = stencil_i18n::Arg::display(&n)
					),
					action: tr!("git.menus.delete").into_owned(),
					danger: true,
					op:     Op::DeleteRemoteBranch { remote: r.clone(), name: n.clone() },
				});
			})
			.danger(),
		);
	}
	open_at(app, x, y, items);
}

/// The local branches under a branch folder, as its menu deletes them.
#[derive(Debug, Default, PartialEq, Eq)]
struct FolderBranches {
	/// Deletable: checked out in no worktree.
	free: Vec<String>,
	/// The deletable ones whose upstream is gone.
	gone: Vec<String>,
	/// Checked out here or in a linked worktree (git refuses to delete them).
	held: Vec<String>,
}

impl FolderBranches {
	/// The local branches of `snap` under folder `path` (`feature/ui`: every
	/// `feature/ui/…`, never `feature/uix`).
	fn of(snap: &Snapshot, path: &str) -> Self {
		let mut folder = Self::default();
		let under = snap.branches.iter().filter(|b| {
			b.remote.is_none()
				&& b
					.name
					.strip_prefix(path)
					.is_some_and(|rest| rest.starts_with('/'))
		});
		for b in under {
			// An ovnfs checkout's branch is its own repository's.
			let held = b.current
				|| snap.worktrees.iter().any(|w| {
					w.kind == WorktreeKind::Linked && w.branch.as_deref() == Some(b.name.as_str())
				});
			if held {
				folder.held.push(b.name.clone());
				continue;
			}
			if b.gone {
				folder.gone.push(b.name.clone());
			}
			folder.free.push(b.name.clone());
		}
		folder
	}
}

/// The menu for branch folder `path` (`feature/ui`) in the Refs tab: delete
/// every branch under it, or only those whose upstream is gone (the
/// checked-out ones stay); copy its prefix.
pub fn branch_folder(app: &mut Tern, origin: &Origin, path: &str, x: f32, y: f32) {
	let Some(folder) = app
		.session
		.repos
		.get(&origin.root)
		.map(|r| FolderBranches::of(&r.snap, path))
	else {
		return;
	};
	let prefix = format!("{path}/");
	let FolderBranches { free, gone, held } = folder;
	let p = prefix.clone();
	let mut items = vec![item(&tr!("git.menus.copy_prefix"), Icon::Copy, move |app| copy(app, &p))];
	// Nothing deletable (every branch under it checked out): no Delete.
	if !free.is_empty() {
		items.push(MenuItem::separator());
		if !gone.is_empty() && gone.len() < free.len() {
			let label = tr!("git.menus.delete_gone_count", count = gone.len());
			let (o, p, h) = (origin.clone(), prefix.clone(), held.clone());
			items.push(
				item(&label, Icon::Trash, move |app| {
					confirm_delete(app, &o, &p, &tr!("git.menus.gone_branches"), gone.clone(), &h);
				})
				.danger(),
			);
		}
		let label = tr!("git.menus.delete_count", count = free.len());
		let o = origin.clone();
		items.push(
			item(&label, Icon::Trash, move |app| {
				confirm_delete(app, &o, &prefix, &tr!("git.menus.branches"), free.clone(), &held);
			})
			.danger(),
		);
	}
	open_at(app, x, y, items);
}

/// Asks before deleting `names`, the `what` (`branches`, `gone branches`)
/// under `prefix`; the body also names the `held` ones that stay.
fn confirm_delete(
	app: &mut Tern,
	origin: &Origin,
	prefix: &str,
	what: &str,
	names: Vec<String>,
	held: &[String],
) {
	let (title, deleted) = match names.as_slice() {
		[one] => {
			(tr!("git.menus.delete_one", one = one), tr!("git.menus.one_removed_undo", name = one))
		},
		all => (
			tr!(
				"git.menus.delete_count_what_under_prefix",
				count = all.len(),
				what = what,
				prefix = prefix
			),
			tr!("git.menus.value_are_removed_undo_restores_them", value = names_line(all)),
		),
	};
	let kept = match held {
		[] => String::new(),
		[one] => tr!("git.menus.one_stays_it_is_checked_out", one = one),
		all => tr!("git.menus.value_stay_they_are_checked_out", value = names_line(all)),
	};
	super::dialog::open(app, origin, Form::Confirm {
		title,
		body: format!("{deleted}{kept}"),
		action: tr!("git.menus.delete").into_owned(),
		danger: true,
		op: Op::DeleteBranches(names),
	});
}

/// `a`, `a and b`, `a, b and c`, or the first three `and N more`.
fn names_line(names: &[String]) -> String {
	const SHOWN: usize = 3;
	match names {
		[] => String::new(),
		[one] => one.clone(),
		[init @ .., last] if names.len() <= SHOWN => {
			tr!("git.menus.value_and_last", value = init.join(", "), last = last)
		},
		_ => tr!(
			"git.menus.value_and_count_more",
			value = names[..SHOWN].join(", "),
			count = names.len() - SHOWN
		),
	}
}

/// The tag menu.
pub fn tag(app: &mut Tern, origin: &Origin, name: &str, x: f32, y: f32) {
	let Some(repo) = app.session.repos.get(&origin.root) else {
		return;
	};
	let snap = Rc::clone(&repo.snap);
	let target = snap
		.tags
		.iter()
		.find(|t| t.name == name)
		.map(|t| t.target.as_str());
	let n = name.to_owned();
	let mut items = Vec::new();
	// Checkout hides where HEAD is detached at the tag, Merge where HEAD
	// already holds it.
	let detached_here = matches!(&snap.head, Head::Detached { oid } if Some(oid.as_str()) == target);
	if !detached_here {
		items.push(item(&tr!("git.menus.checkout"), Icon::Tag, {
			let (o, n) = (origin.clone(), n.clone());
			move |app| run(app, &o, Op::CheckoutDetached(n.clone()))
		}));
	}
	if !target.is_some_and(|t| super::pages::lineage(&snap, t).merged) {
		items.push(item(&tr!("git.menus.merge_into_current_branch"), Icon::Merge, {
			let (o, n) = (origin.clone(), n.clone());
			move |app| run(app, &o, Op::Merge(n.clone()))
		}));
	}
	// One remote: Push to it; several: a Push to submenu of them.
	let several = snap.remotes.len() > 1;
	let pushes: Vec<MenuItem> = snap
		.remotes
		.iter()
		.map(|remote| {
			let label = if several {
				remote.name.clone()
			} else {
				tr!("git.menus.push_to_remote", remote = stencil_i18n::Arg::display(&remote.name))
			};
			let (o, remote, n) = (origin.clone(), remote.name.clone(), n.clone());
			item(&label, Icon::Push, move |app| {
				run(app, &o, Op::PushTag { remote: remote.clone(), name: n.clone() });
			})
		})
		.collect();
	if several {
		items.push(MenuItem::submenu(tr!("git.menus.push_to"), pushes).lead(Icon::Push));
	} else {
		items.extend(pushes);
	}
	if !items.is_empty() {
		items.push(MenuItem::separator());
	}
	let copied = n.clone();
	items.extend([
		item(&tr!("git.menus.copy_name"), Icon::Copy, move |app| copy(app, &copied)),
		MenuItem::separator(),
		item(&tr!("git.menus.delete_ellipsis"), Icon::Trash, {
			let o = origin.clone();
			move |app| {
				super::dialog::open(app, &o, Form::Confirm {
					title:  tr!("git.menus.delete_tag_n", n = stencil_i18n::Arg::display(&n)),
					body:   tr!("git.menus.only_the_local_tag_is_removed").into_owned(),
					action: tr!("git.menus.delete").into_owned(),
					danger: true,
					op:     Op::DeleteTag(n.clone()),
				});
			}
		})
		.danger(),
	]);
	open_at(app, x, y, items);
}

/// The stash menu for `stash@{index}`.
pub fn stash(app: &mut Tern, origin: &Origin, index: usize, x: f32, y: f32) {
	let items = vec![
		item(&tr!("git.menus.apply"), Icon::Download, {
			let o = origin.clone();
			move |app| run(app, &o, Op::StashApply(index))
		}),
		item(&tr!("git.menus.pop"), Icon::Rewind, {
			let o = origin.clone();
			move |app| run(app, &o, Op::StashPop(index))
		}),
		MenuItem::separator(),
		item(&tr!("git.menus.drop_ellipsis"), Icon::Trash, {
			let o = origin.clone();
			move |app| {
				super::dialog::open(app, &o, Form::Confirm {
					title:  tr!("git.menus.drop_stash_2", stash = format!("stash@{{{index}}}")),
					body:   tr!("git.menus.the_stashed_changes_are_deleted").into_owned(),
					action: tr!("git.menus.drop").into_owned(),
					danger: true,
					op:     Op::StashDrop(index),
				});
			}
		})
		.danger(),
	];
	open_at(app, x, y, items);
}

// ------------------------------------------------------------------- files

/// Which list a file row belongs to (the menu differs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileScope {
	/// Unstaged working-tree changes.
	Unstaged,
	/// Staged changes.
	Staged,
	/// A committed file (in a commit or range).
	Committed,
}

/// The file menu for `path`: the working tree's stage (or unstage), stash
/// and ignore; its history, editing and the apps here; its path; then
/// discard and delete; then the plugins' items.
pub fn file(app: &mut Tern, origin: &Origin, path: &str, scope: FileScope, x: f32, y: f32) {
	let p = path.to_owned();
	let wip = scope != FileScope::Committed;
	let mut items = Vec::new();
	match scope {
		FileScope::Unstaged => {
			items.push(item(&tr!("git.menus.stage"), Icon::Plus, {
				let (o, p) = (origin.clone(), p.clone());
				move |app| run(app, &o, Op::Stage(vec![p.clone()]))
			}));
		},
		FileScope::Staged => {
			items.push(item(&tr!("git.menus.unstage"), Icon::Minus, {
				let (o, p) = (origin.clone(), p.clone());
				move |app| run(app, &o, Op::Unstage(vec![p.clone()]))
			}));
		},
		FileScope::Committed => {},
	}
	if wip {
		items.push(item(&tr!("git.menus.stash"), Icon::Stash, {
			let (o, p) = (origin.clone(), p.clone());
			move |app| run(app, &o, Op::StashFile(p.clone()))
		}));
		items.extend(ignore_item(app, origin, &p));
		items.push(MenuItem::separator());
	}
	items.push(item(&tr!("git.menus.history"), Icon::History, {
		let (o, p) = (origin.clone(), p.clone());
		move |app| {
			let request = DiffRequest {
				path:       p.clone(),
				old_path:   None,
				scope:      Scope::Unstaged,
				whitespace: Default::default(),
			};
			reveal(app, &o);
			app.session
				.repos
				.with(&o.root, |repo, _| repo.open_file(request, OpenMode::History));
			app.render();
		}
	}));
	if wip && super::editor::can_edit(app, origin, &p) {
		let (o, p) = (origin.clone(), p.clone());
		items.push(
			MenuItem::new(tr!("git.menus.edit"))
				.lead(Icon::Pen)
				.on_click(move |doc| {
					let (o, p) = (o.clone(), p.clone());
					crate::view::defer(doc, move |app| super::editor::start(app, &o, &p));
				}),
		);
	}
	if here(origin) {
		this_machine_items(app, origin, &p, &mut items);
	}
	items.push(item(&tr!("git.menus.copy_path"), Icon::Copy, {
		// The path on its host (a remote host's is copied as text all the same).
		let abs = stencil_files::proto::join(&origin.root.root, p.as_bytes())
			.display()
			.to_string();
		move |app| copy(app, &abs)
	}));
	if wip {
		items.push(MenuItem::separator());
	}
	if scope == FileScope::Unstaged {
		items.push(
			item(&tr!("git.menus.discard_changes"), Icon::Revert, {
				let (o, p) = (origin.clone(), p.clone());
				move |app| {
					super::dialog::open(app, &o, Form::Confirm {
						title:  tr!(
							"git.menus.discard_changes_to_value",
							value = super::fmt::split_path(&p).1
						),
						body:   tr!("git.menus.the_file_returns_to_its_staged").into_owned(),
						action: tr!("git.menus.discard").into_owned(),
						danger: true,
						op:     Op::Discard(vec![p.clone()]),
					});
				}
			})
			.danger(),
		);
	}
	if wip {
		let o = origin.clone();
		items.push(
			item(&tr!("git.menus.delete_ellipsis"), Icon::Trash, move |app| {
				super::dialog::open(app, &o, Form::Confirm {
					title:  tr!("git.menus.delete_value", value = super::fmt::split_path(&p).1),
					body:   tr!("git.menus.the_file_is_removed_from_disk").into_owned(),
					action: tr!("git.menus.delete").into_owned(),
					danger: true,
					op:     Op::DeleteFile(p.clone()),
				});
			})
			.danger(),
		);
	}
	plugin_items(app, GitSpot::File, &mut items, || GitInput {
		path: Some(path.to_owned()),
		..origin.plugin_input(app)
	});
	open_at(app, x, y, items);
}

/// Adds the plugins' items at `spot` to a menu about `input`, after Tern's
/// own.
fn plugin_items(
	app: &Tern,
	spot: GitSpot,
	items: &mut Vec<MenuItem>,
	input: impl FnOnce() -> GitInput,
) {
	let entries = app.plugins.git_entries(spot);
	if entries.is_empty() {
		return;
	}
	let input = Rc::new(input());
	items.push(MenuItem::separator());
	items.extend(entries.iter().map(|b| {
		let icon = tern_surface::icons::named(&b.icon).unwrap_or(Icon::Puzzle);
		let (plugin, id, input) = (b.plugin.clone(), b.id.clone(), Rc::clone(&input));
		item(&b.title, icon, move |app| {
			plugins::git_entry(app, spot, &plugin, &id, &input);
		})
	}));
}

/// The file menu's Ignore for `p`: the file itself while untracked (a
/// tracked file stays tracked whatever `.gitignore` says) and every file of
/// its extension, a submenu when both apply.
fn ignore_item(app: &Tern, origin: &Origin, p: &str) -> Option<MenuItem> {
	let untracked = app.session.repos.get(&origin.root).is_some_and(|r| {
		r.snap
			.working
			.files
			.iter()
			.any(|f| f.path == p && f.unstaged == Some(Change::Untracked))
	});
	let ext = Path::new(p).extension().and_then(|e| e.to_str());
	let ignore = |label: &str, pattern: String| {
		let o = origin.clone();
		item(label, Icon::Eye, move |app| run(app, &o, Op::Ignore(pattern.clone())))
	};
	match (untracked, ext) {
		(true, Some(ext)) => Some(
			MenuItem::submenu(tr!("git.menus.ignore"), vec![
				ignore(super::fmt::split_path(p).1, p.to_owned()),
				ignore(&*tr!("git.menus.ignore_ext_files", ext = ext), format!("*.{ext}")),
			])
			.lead(Icon::Eye),
		),
		(true, None) => Some(ignore(&*tr!("git.menus.ignore"), p.to_owned())),
		(false, Some(ext)) => {
			Some(ignore(&*tr!("git.menus.ignore_all_ext_files", ext = ext), format!("*.{ext}")))
		},
		(false, None) => None,
	}
}

/// The menu for files `paths` picked together in a list of `scope`'s
/// changes: the working tree's stage (or unstage) for them all, their
/// paths to copy, then discard.
pub fn files(
	app: &mut Tern,
	origin: &Origin,
	paths: Vec<String>,
	scope: FileScope,
	x: f32,
	y: f32,
) {
	let count = paths.len();
	let mut items = Vec::new();
	match scope {
		FileScope::Unstaged => {
			items.push(item(&tr!("git.menus.stage_count_files", count = count), Icon::Plus, {
				let (o, p) = (origin.clone(), paths.clone());
				move |app| run(app, &o, Op::Stage(p.clone()))
			}));
		},
		FileScope::Staged => {
			items.push(item(&tr!("git.menus.unstage_count_files", count = count), Icon::Minus, {
				let (o, p) = (origin.clone(), paths.clone());
				move |app| run(app, &o, Op::Unstage(p.clone()))
			}));
		},
		FileScope::Committed => {},
	}
	// The paths on their host, a line each.
	let abs = paths
		.iter()
		.map(|p| {
			stencil_files::proto::join(&origin.root.root, p.as_bytes())
				.display()
				.to_string()
		})
		.collect::<Vec<_>>()
		.join("\n");
	items.push(item(&tr!("git.menus.copy_paths"), Icon::Copy, move |app| copy(app, &abs)));
	if scope == FileScope::Unstaged {
		let o = origin.clone();
		items.push(MenuItem::separator());
		items.push(
			item(&tr!("git.menus.discard_changes"), Icon::Revert, move |app| {
				super::changes::confirm_discard(app, &o, &paths);
			})
			.danger(),
		);
	}
	open_at(app, x, y, items);
}

/// The folder menu for `path` in a list of `scope`'s changes, `files` the
/// list's files under it: the working tree's stage, stash and ignore for
/// them all, a patch of the changes there; the folder's terminal, editor,
/// file manager, new file and path; then discard.
pub fn folder(
	app: &mut Tern,
	origin: &Origin,
	path: &str,
	files: Vec<String>,
	scope: Scope,
	x: f32,
	y: f32,
) {
	let p = path.to_owned();
	let wip = matches!(scope, Scope::Unstaged | Scope::Staged);
	let mut items = Vec::new();
	let mut discard = None;
	match scope {
		Scope::Unstaged => {
			items.push(item(&tr!("git.menus.stage"), Icon::Plus, {
				let (o, files) = (origin.clone(), files.clone());
				move |app| run(app, &o, Op::Stage(files.clone()))
			}));
			let o = origin.clone();
			discard = Some(
				item(&tr!("git.menus.discard_changes"), Icon::Revert, move |app| {
					super::changes::confirm_discard(app, &o, &files);
				})
				.danger(),
			);
		},
		Scope::Staged => {
			items.push(item(&tr!("git.menus.unstage"), Icon::Minus, {
				let o = origin.clone();
				move |app| run(app, &o, Op::Unstage(files.clone()))
			}));
		},
		Scope::Commit(_) | Scope::Range { .. } | Scope::Compare { .. } => {},
	}
	if wip {
		items.push(item(&tr!("git.menus.stash"), Icon::Stash, {
			let (o, p) = (origin.clone(), p.clone());
			move |app| run(app, &o, Op::StashFile(p.clone()))
		}));
		items.push(item(&tr!("git.menus.ignore"), Icon::Eye, {
			// Anchored: `/a/` ignores the root's `a`, not every `a` below it.
			let (o, pattern) = (origin.clone(), format!("/{p}/"));
			move |app| run(app, &o, Op::Ignore(pattern.clone()))
		}));
	}
	items.push(item(&tr!("git.menus.save_as_patch"), Icon::Download, {
		let (o, p) = (origin.clone(), p.clone());
		move |app| {
			let form = Form::SaveChanges { scope: scope.clone(), path: p.clone() };
			super::dialog::open(app, &o, form);
		}
	}));
	items.push(MenuItem::separator());
	if wip {
		items.push(item(&tr!("git.menus.open_terminal_here"), Icon::Terminal, {
			let (o, p) = (origin.clone(), p.clone());
			move |app| external_terminal(app, &o, Some(&p))
		}));
		if here(origin) {
			items.extend(editor_item(app, origin, &p));
			items.push(item(
				&stencil_platform::in_file_manager_label(&tr!("git.menus.open")),
				Icon::Folder,
				{
					let (o, p) = (origin.clone(), p.clone());
					move |app| open_default(app, &o, &p)
				},
			));
			items.push(item(&tr!("git.menus.new_file"), Icon::FilePlus, {
				let (o, p) = (origin.clone(), p.clone());
				move |app| new_file_in(app, &o, &p)
			}));
		}
	}
	items.push(item(&tr!("git.menus.copy_path"), Icon::Copy, {
		let abs = stencil_files::proto::join(&origin.root.root, p.as_bytes())
			.display()
			.to_string();
		move |app| copy(app, &abs)
	}));
	if let Some(discard) = discard {
		items.extend([MenuItem::separator(), discard]);
	}
	open_at(app, x, y, items);
}

/// Opens the palette on folder `dir` of `origin`'s repository, on this
/// machine ([`here`]), for the name of a new file there: the file it opens
/// is written on its first save.
fn new_file_in(app: &mut Tern, origin: &Origin, dir: &str) {
	let query = format!("{}/", absolute(origin, Some(dir)).display());
	crate::view::palette::open(app);
	crate::view::palette::set_query(app, &query);
}

/// "Open in" the external editor for `p` of `origin`'s repository, when
/// one is set (desktop).
fn editor_item(app: &Tern, origin: &Origin, p: &str) -> Option<MenuItem> {
	#[cfg(desktop)]
	{
		let editor = app.session.settings.git.external_editor.trim();
		if !editor.is_empty() {
			let label = editor.split_whitespace().next().unwrap_or("editor");
			let (o, p) = (origin.clone(), p.to_owned());
			return Some(
				MenuItem::new(tr!("git.menus.open_in_label", label = label))
					.lead(Icon::Code)
					.on_click(move |doc| {
						let (o, p) = (o.clone(), p.clone());
						crate::view::defer(doc, move |app| external_editor(app, &o, Some(&p)));
					}),
			);
		}
	}
	#[cfg(not(desktop))]
	let _ = (app, origin, p);
	None
}

/// The file menu's items for apps on this machine: the external editor,
/// the default app and the file manager.
fn this_machine_items(app: &Tern, origin: &Origin, p: &str, items: &mut Vec<MenuItem>) {
	items.extend(editor_item(app, origin, p));
	items.push(item(&tr!("git.menus.open_with_default_app"), Icon::Open, {
		let (o, p) = (origin.clone(), p.to_owned());
		move |app| open_default(app, &o, &p)
	}));
	items.push(item(
		&stencil_platform::in_file_manager_label(&tr!("git.menus.show")),
		Icon::Folder,
		{
			let (o, p) = (origin.clone(), p.to_owned());
			move |app| reveal_file(app, &o, &p)
		},
	));
}

// -------------------------------------------------------------------- drop

/// A dragged or targeted ref.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefTarget {
	/// Branch (local short or `remote/name`) or tag name.
	pub name: String,
	/// A tag.
	pub tag:  bool,
}

/// The menu for dropping ref `source` on ref `target`: merge (into the
/// checked-out target), rebase, fast-forward.
pub fn drop_ref(
	app: &mut Tern,
	origin: &Origin,
	source: &RefTarget,
	target: &RefTarget,
	x: f32,
	y: f32,
) {
	let Some(repo) = app.session.repos.get(&origin.root) else {
		return;
	};
	let head = match &repo.snap.head {
		Head::Branch { name, .. } => Some(name.clone()),
		Head::Detached { .. } => None,
	};
	let local = |r: &RefTarget| {
		!r.tag
			&& repo
				.snap
				.branches
				.iter()
				.any(|b| b.remote.is_none() && b.name == r.name)
	};
	let (target_local, source_local) = (local(target), local(source));
	let (s, t) = (source.name.clone(), target.name.clone());
	let mut items = Vec::new();
	if head.as_deref() == Some(t.as_str()) {
		let (o, s) = (origin.clone(), s.clone());
		items.push(
			MenuItem::new(tr!(
				"git.menus.merge_s_into_t",
				s = stencil_i18n::Arg::display(&s),
				t = stencil_i18n::Arg::display(&t)
			))
			.lead(Icon::Merge)
			.on_click(move |doc| {
				let (o, s) = (o.clone(), s.clone());
				crate::view::defer(doc, move |app| run(app, &o, Op::Merge(s)));
			}),
		);
	}
	if source_local {
		let (o, s, t) = (origin.clone(), s.clone(), t.clone());
		items.push(
			MenuItem::new(tr!(
				"git.menus.rebase_s_onto_t",
				s = stencil_i18n::Arg::display(&s),
				t = stencil_i18n::Arg::display(&t)
			))
			.lead(Icon::Rebase)
			.on_click(move |doc| {
				let (o, s, t) = (o.clone(), s.clone(), t.clone());
				crate::view::defer(doc, move |app| {
					run(app, &o, Op::RebaseOnto { source: s, target: t });
				});
			}),
		);
	}
	if target_local {
		let o = origin.clone();
		items.push(
			MenuItem::new(tr!(
				"git.menus.fast_forward_t_to_s",
				t = stencil_i18n::Arg::display(&t),
				s = stencil_i18n::Arg::display(&s)
			))
			.lead(Icon::Push)
			.on_click(move |doc| {
				let (o, s, t) = (o.clone(), s.clone(), t.clone());
				crate::view::defer(doc, move |app| {
					run(app, &o, Op::FastForwardTo { source: s, target: t });
				});
			}),
		);
	}
	if items.is_empty() {
		app.session.repos.notes.push(
			Level::Info,
			tr!("git.menus.nothing_to_do"),
			format!("{} → {}", source.name, target.name),
		);
		app.render();
		return;
	}
	open_at(app, x, y, items);
}

/// The menu for the rows picked in git block `id`'s diff: stage or
/// unstage, copy, then discard; then the plugins' items.
pub fn rows(app: &mut Tern, id: u64, x: f32, y: f32) {
	let Some(open) = super::repo(app, id).and_then(|r| r.open.as_ref()) else {
		return;
	};
	let path = open.request.path.clone();
	let lines = tr!("git.menus.count_plural_one_line_other_lines", count = open.rows.len());
	let mut items = Vec::new();
	let mut discard = None;
	match open.request.scope {
		Scope::Unstaged => {
			items.push(apply_item(
				id,
				tr!("git.menus.stage_lines", lines = &lines),
				Icon::Plus,
				RowAction::Stage,
			));
			discard = Some(
				apply_item(
					id,
					tr!("git.menus.discard_lines", lines = &lines),
					Icon::Revert,
					RowAction::Discard,
				)
				.danger(),
			);
		},
		Scope::Staged => {
			items.push(apply_item(
				id,
				tr!("git.menus.unstage_lines", lines = &lines),
				Icon::Minus,
				RowAction::Unstage,
			));
		},
		_ => {},
	}
	items.push(item(&tr!("git.menus.copy_lines"), Icon::Copy, move |app| {
		let text = super::diff::picked_text(app, id);
		copy(app, &text);
	}));
	if let Some(discard) = discard {
		items.extend([MenuItem::separator(), discard]);
	}
	if let (Some(origin), Some(lines)) = (Origin::block(app, id), super::diff::picked_lines(app, id))
	{
		plugin_items(app, GitSpot::Lines, &mut items, || GitInput {
			path: Some(path),
			lines: Some(lines),
			..origin.plugin_input(app)
		});
	}
	open_at(app, x, y, items);
}

/// A menu item applying `action` to the rows picked in git block `id`'s
/// diff (discard confirms).
fn apply_item(id: u64, label: String, icon: Icon, action: RowAction) -> MenuItem {
	MenuItem::new(label).lead(icon).on_click(move |doc| {
		crate::view::defer(doc, move |app| {
			if action == RowAction::Discard {
				if let Some(origin) = Origin::block(app, id) {
					super::dialog::open(app, &origin, Form::DiscardRows);
				}
				return;
			}
			super::with_repo(app, id, |repo, notes| repo.apply_rows(action, notes));
			app.render();
		});
	})
}

/// A labeled item with a leading icon.
fn item(label: &str, icon: Icon, f: impl Fn(&mut Tern) + 'static) -> MenuItem {
	let f = Rc::new(f);
	MenuItem::new(label).lead(icon).on_click(move |doc| {
		let f = Rc::clone(&f);
		crate::view::defer(doc, move |app| f(app));
	})
}

// ------------------------------------------------------------ externals

/// Copies `text` to the clipboard and says so.
pub fn copy(app: &mut Tern, text: &str) {
	app.ui.copy(text.to_owned());
	let shown: String = text.chars().take(48).collect();
	app.session
		.repos
		.notes
		.push(Level::Success, tr!("git.menus.copied"), shown);
	app.render();
}

/// Whether `origin`'s repository is on this machine, where its files open
/// in other apps here (the external editor, the default app, the file
/// manager); those actions show only then.
pub const fn here(origin: &Origin) -> bool {
	crate::session::hosts::on_this_machine(origin.root.host)
}

/// The absolute path of repository-relative `path` in `origin`'s
/// repository (the repository root when `None`); [`here`] holds.
fn absolute(origin: &Origin, path: Option<&str>) -> PathBuf {
	let root = &origin.root.root;
	path.map_or_else(|| root.clone(), |p| root.join(p))
}

/// Runs a user-configured command line (`code --wait`) with `arg`. The
/// window has no console, so on Windows the tool gets none: editors set
/// here are GUI programs, often behind a `.cmd` shim (`code`) whose
/// `cmd.exe` would otherwise flash a console window.
#[cfg(desktop)]
pub(crate) fn spawn_line(app: &mut Tern, line: &str, arg: &Path, what: &str) {
	let mut parts = line.split_whitespace();
	let Some(program) = parts.next() else {
		app.session.repos.notes.push(
			Level::Info,
			tr!("git.menus.no_what_configured", what = what),
			tr!("git.menus.set_one_in_preferences_git"),
		);
		app.render();
		return;
	};
	let mut command = std::process::Command::new(program);
	windowless(&mut command).args(parts).arg(arg);
	match command.spawn() {
		Ok(child) => {
			tracing::debug!(program, pid = child.id(), kind = what, "started an external tool");
		},
		Err(error) => {
			tracing::warn!(program, kind = what, error = %error, "cannot start an external tool");
			app.session.repos.notes.push(
				Level::Error,
				tr!("git.menus.could_not_open_the_what", what = what),
				error.to_string(),
			);
			app.render();
		},
	}
}

/// Opens `path` (or the repository) of `origin`'s repository, on this
/// machine ([`here`]), in the external editor.
#[cfg(desktop)]
pub fn external_editor(app: &mut Tern, origin: &Origin, path: Option<&str>) {
	let target = absolute(origin, path);
	let line = app.session.settings.git.external_editor.clone();
	spawn_line(app, &line, &target, &tr!("git.menus.editor"));
}

/// Opens a shell block in `path` (or the root) of `origin`'s repository
/// beside the focused pane (Open terminal here).
pub fn external_terminal(app: &mut Tern, origin: &Origin, path: Option<&str>) {
	app.session.split_in(Axis::Row, absolute(origin, path));
	app.render();
}

/// Opens `path` of `origin`'s repository, on this machine ([`here`]),
/// with the system's default application.
pub fn open_default(app: &mut Tern, origin: &Origin, path: &str) {
	app.system.open_path(absolute(origin, Some(path)));
}

/// Shows `path` of `origin`'s repository, on this machine ([`here`]), in
/// Finder / Explorer.
pub fn reveal_file(app: &mut Tern, origin: &Origin, path: &str) {
	app.system.reveal_path(absolute(origin, Some(path)));
}

/// Opens remote `name`'s web page where web links open (a browser block or
/// the default browser; nothing without one).
pub fn open_remote(app: &mut Tern, origin: &Origin, name: &str) {
	let page = app.session.repos.get(&origin.root).and_then(|r| {
		r.snap
			.remotes
			.iter()
			.find(|x| x.name == name)
			.and_then(|x| remote_page(&x.url))
	});
	if let Some(page) = page {
		crate::view::browser::open_link(app, &page);
	}
}

/// The web page of a git remote at `url`: `https://host/path` (`http://`
/// kept) without `.git`, for `http(s)://`, `ssh://`, `git://` and scp-like
/// (`git@host:path`) remotes; `None` for local paths and other schemes.
pub fn remote_page(url: &str) -> Option<String> {
	let url = url.trim();
	let (scheme, host, path) = match url.split_once("://") {
		Some((scheme @ ("https" | "http"), rest)) => {
			let (authority, path) = rest.split_once('/')?;
			let host = authority
				.rsplit_once('@')
				.map_or(authority, |(_, host)| host);
			(scheme, host, path)
		},
		Some(("ssh" | "git" | "git+ssh" | "ssh+git", rest)) => {
			let (authority, path) = rest.split_once('/')?;
			let host = authority
				.rsplit_once('@')
				.map_or(authority, |(_, host)| host);
			// The SSH port is no web server's.
			("https", host.split(':').next()?, path)
		},
		Some(_) => return None,
		None => {
			let (authority, path) = url.split_once(':')?;
			let remote = (authority.contains('.') || authority.contains('@'))
				&& !authority.contains(['/', '\\']);
			if !remote {
				return None;
			}
			(
				"https",
				authority
					.rsplit_once('@')
					.map_or(authority, |(_, host)| host),
				path,
			)
		},
	};
	let path = path.trim_matches('/');
	let path = path.strip_suffix(".git").unwrap_or(path);
	(!host.is_empty() && !path.is_empty()).then(|| format!("{scheme}://{host}/{path}"))
}

#[cfg(test)]
mod tests {
	use std::{
		path::Path,
		process::Command,
		time::{Duration, Instant},
	};

	use stencil_git::{
		model::{Branch, Worktree},
		repos::Place,
	};

	use super::*;
	use crate::{plugins::load_entry, session::Session, settings::Settings, view::git};

	/// Runs `git args` in `dir`.
	fn run_git(dir: &Path, args: &[&str]) {
		let out = Command::new("git")
			.args(args)
			.current_dir(dir)
			.output()
			.expect("git runs");
		assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
	}

	/// Polls background results until `done` holds.
	fn settle(app: &mut Tern, done: impl Fn(&Tern) -> bool) {
		let start = Instant::now();
		while !done(app) {
			assert!(start.elapsed() < Duration::from_secs(20), "timed out waiting for the worker");
			std::thread::sleep(Duration::from_millis(10));
			app.poll();
			app.render();
		}
	}

	/// The nodes matching `selector`, in document order.
	fn all(app: &Tern, selector: &str) -> Vec<NodeId> {
		app.ui.query_all(selector).expect("a selector")
	}

	/// Clicks the open menu's last item, which reads `label`.
	fn click_last(app: &mut Tern, label: &str) {
		let last = *all(app, ".gb-menu .mi").last().expect("an open menu");
		assert_eq!(app.ui.text_content(last), label);
		assert!(app.ui.click(last));
		app.drain_deferred();
	}

	/// What the plugin of the test below was last called with.
	fn heard(app: &Tern) -> &str {
		&app.plugins.git_entries(GitSpot::Toolbar)[0].title
	}

	/// Opens `path`'s unstaged diff in block `id` and picks every change of
	/// it, first to last.
	fn pick_all(app: &mut Tern, id: u64, path: &str) {
		let request = DiffRequest {
			path:       path.to_owned(),
			old_path:   None,
			scope:      Scope::Unstaged,
			whitespace: Default::default(),
		};
		git::with_repo(app, id, |repo, _| repo.open_file(request, OpenMode::Diff));
		app.render();
		let doc = |app: &Tern| git::repo(app, id)?.open.as_ref()?.doc.clone();
		settle(app, |app| doc(app).is_some_and(|d| d.request.path == path));
		let doc = doc(app).expect("a diff");
		let changed = |r: &stencil_git::model::DiffRow| {
			r.old.is_none() || r.new.is_none() || {
				r.old.as_ref().map(|l| &l.text) != r.new.as_ref().map(|l| &l.text)
			}
		};
		let rows = 1..doc.rows.len();
		let first = rows
			.clone()
			.find(|&i| changed(&doc.rows[i]))
			.expect("a change");
		let last = rows
			.rev()
			.find(|&i| changed(&doc.rows[i]))
			.expect("a change");
		git::with_repo(app, id, |repo, _| {
			repo.pick_row(first, false, false);
			repo.pick_row(last, true, false);
		});
		app.render();
	}

	#[cfg(desktop)]
	#[test]
	fn push_swaps_the_glyph_in_place_until_the_worker_answers() {
		use stencil_ui::css::{Property, PseudoElement};

		for (phone, selector, count_selector) in
			[(false, ".gb-tb.sy:last-child", ".gb-tb.sy .n"), (true, ".gp-push", ".gp-push .gp-c")]
		{
			let dir = tempfile::tempdir().expect("a directory");
			let work = stencil_git::fixture::repo(dir.path()).expect("orbit with a local origin");
			let mut app = Tern::new(Session::new(Settings::default(), work.clone(), true));
			app.session.set_wake(stencil_thread::Wake::Noop);
			if phone {
				app.ui.set_viewport(390.0, 844.0, 3.0);
				app.ui.set_reduced_motion(true);
				crate::view::phone::Script::Phone(None)
					.run(&mut app)
					.expect("phone");
			} else {
				app.ui.set_viewport(1440.0, 900.0, 1.0);
			}
			let id = app.session.open_git(Place::local(work));
			app.render();
			settle(&mut app, |app| git::repo(app, id).is_some_and(|r| r.ready));
			app.ui.update(1000.0);

			let push = all(&app, selector)[0];
			let glyph = all(&app, &format!("{selector} .ico"))[0];
			let spinner = |app: &Tern| {
				app.ui
					.node(push)
					.children
					.iter()
					.copied()
					.find(|&child| app.ui.node(child).pseudo == Some(PseudoElement::Before))
			};
			let count = |app: &Tern| {
				let n = all(app, count_selector)[0];
				assert!(app.ui.visible(n));
				assert_eq!(app.ui.text_content(n), "2");
				(app.ui.offset_in(n, app.ui.root()), app.ui.box_size(n))
			};
			assert!(app.ui.visible(glyph));
			assert!(spinner(&app).is_none());
			let slot = app.ui.box_size(glyph);
			let offset = app.ui.offset_in(glyph, push);
			let before = count(&app);

			// Only poll after inspecting the pending frame, even if the local push
			// already finished.
			assert!(app.ui.click(push));
			app.drain_deferred();
			app.render();
			app.ui.update(1100.0);
			let ring = spinner(&app).expect("busy Push shows a spinner");
			assert!(app.ui.visible(ring) && !app.ui.visible(glyph));
			assert_eq!(app.ui.box_size(ring), slot);
			assert_eq!(app.ui.offset_in(ring, push), offset);
			assert_eq!(count(&app), before);
			assert!(app.ui.client_size(ring).w < slot.w, "the ring has a border");
			let effects = app.ui.animations();
			if phone {
				assert!(
					!effects
						.iter()
						.any(|a| a.node == ring && a.properties.contains(&Property::Opacity))
				);
			} else {
				assert!(
					effects
						.iter()
						.any(|a| a.node == ring && a.properties.contains(&Property::Transform))
				);
			}

			settle(&mut app, |app| git::repo(app, id).is_some_and(|r| r.running.is_empty()));
			app.ui.update(1200.0);
			assert!(spinner(&app).is_none());
			assert!(app.ui.visible(glyph));
		}
	}

	/// A plugin's button ends the toolbar and its items end the menus of a
	/// changed file and of picked lines. A click hands it the repository, the
	/// file and the lines: on the new side when one is there, on the old side
	/// when all were removed. They go with the plugin.
	#[test]
	fn plugin_entries_follow_terns_and_hear_what_was_clicked() {
		let dir = tempfile::tempdir().expect("a directory");
		let work = dir.path().join("work");
		std::fs::create_dir(&work).expect("a folder");
		run_git(&work, &["init", "-q", "-b", "main"]);
		run_git(&work, &["config", "user.name", "Test"]);
		run_git(&work, &["config", "user.email", "test@example.com"]);
		run_git(&work, &["config", "commit.gpgsign", "false"]);
		std::fs::write(work.join("a.txt"), "1\n2\n3\n4\n").expect("write");
		std::fs::write(work.join("b.txt"), "1\n2\n3\n4\n").expect("write");
		run_git(&work, &["add", "-A"]);
		run_git(&work, &["commit", "-q", "-m", "first"]);
		std::fs::write(work.join("a.txt"), "1\ntwo\n3\n4\nfive\n").expect("write");
		std::fs::write(work.join("b.txt"), "1\n4\n").expect("write");

		let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, work.clone(), true));
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.ui.set_viewport(1440.0, 900.0, 1.0);
		let id = app.session.open_git(Place::local(work));
		app.render();
		settle(&mut app, |app| git::repo(app, id).is_some_and(|r| r.ready));
		let own = all(&app, ".gb-tools button").len();
		let origin = Origin::block(&app, id).expect("a repository");

		let entry = r#"
			local tern = require("tern")
			local function hear(what)
				return function(info, cx)
					assert(cx ~= nil)
					tern.git.button({ id = "say", title = table.concat({ what, tostring(info.pane), info.root,
						tostring(info.path), tostring(info.side), tostring(info.from), tostring(info.to) }, "|"),
						run = function() end })
				end
			end
			for _, name in { "button", "file_item", "line_item" } do
				local ok, err = pcall(tern.git[name], { id = "bad id", title = "x", run = hear("") })
				assert(not ok and string.find(tostring(err), "tern.git." .. name .. ": bad id", 1, true))
			end
			tern.git.button({ id = "say", title = "Say", run = hear("button") })
			tern.git.file_item({ id = "say", title = "File", run = hear("file") })
			tern.git.line_item({ id = "say", title = "Lines", run = hear("lines") })
		"#;
		load_entry(&mut app, dir.path(), "probe", entry);
		app.render();
		let buttons = all(&app, ".gb-tools button");
		assert_eq!(buttons.len(), own + 1);
		let button = *buttons.last().expect("the plugin's button");
		assert!(app.ui.has_class(button, "gb-plugin"));
		assert!(app.ui.click(button));
		app.drain_deferred();
		let root = origin.root.root.display().to_string();
		let pane = plugins::ops::lua_id(id);
		assert_eq!(heard(&app), format!("button|{pane}|{root}|nil|nil|nil|nil"));
		let shown = *all(&app, ".gb-plugin").last().expect("the button stays");
		assert_eq!(
			app.ui
				.attr(shown, "title")
				.and_then(|v| v.text())
				.as_deref(),
			Some(heard(&app)),
			"what the click registered shows at once"
		);

		file(&mut app, &origin, "a.txt", FileScope::Unstaged, 200.0, 200.0);
		click_last(&mut app, "File");
		assert_eq!(heard(&app), format!("file|{pane}|{root}|a.txt|nil|nil|nil"));
		let tab = Origin::repo(origin.root.clone());
		file(&mut app, &tab, "a.txt", FileScope::Unstaged, 200.0, 200.0);
		click_last(&mut app, "File");
		assert_eq!(heard(&app), format!("file|nil|{root}|a.txt|nil|nil|nil"));

		pick_all(&mut app, id, "a.txt");
		rows(&mut app, id, 200.0, 200.0);
		click_last(&mut app, "Lines");
		assert_eq!(heard(&app), format!("lines|{pane}|{root}|a.txt|new|2|5"));
		pick_all(&mut app, id, "b.txt");
		rows(&mut app, id, 200.0, 200.0);
		click_last(&mut app, "Lines");
		assert_eq!(heard(&app), format!("lines|{pane}|{root}|b.txt|old|2|3"));

		// An item clicked after its plugin went does nothing.
		rows(&mut app, id, 200.0, 200.0);
		let last = *all(&app, ".gb-menu .mi").last().expect("an open menu");
		load_entry(&mut app, dir.path(), "probe", "");
		app.ui.click(last);
		app.drain_deferred();
		app.render();
		assert!(all(&app, ".gb-plugin, .gb-plugins").is_empty());
		file(&mut app, &origin, "a.txt", FileScope::Unstaged, 200.0, 200.0);
		let last = *all(&app, ".gb-menu .mi").last().expect("an open menu");
		assert!(app.ui.text_content(last).starts_with("Delete"));
	}

	/// A branch tipped at a dummy commit.
	fn branch(name: &str, remote: Option<&str>, gone: bool, current: bool) -> Branch {
		Branch {
			name: name.to_owned(),
			remote: remote.map(str::to_owned),
			target: String::from("0123456789abcdef0123456789abcdef01234567"),
			upstream: None,
			ahead: 0,
			behind: 0,
			gone,
			current,
		}
	}

	#[test]
	fn folder_holds_only_its_deletable_locals() {
		let snap = Snapshot {
			branches: vec![
				branch("feature/ui/a", None, true, false),
				branch("feature/ui/deep/b", None, false, false),
				branch("feature/ui/here", None, false, true),
				branch("feature/ui/linked", None, true, false),
				branch("feature/uix", None, false, false),
				// Remote `feature`'s `ui/c`: remote-tracking names carry the
				// remote.
				branch("feature/ui/c", Some("feature"), false, false),
			],
			worktrees: vec![
				Worktree {
					name:    String::from("linked"),
					path:    "/tmp/linked".into(),
					branch:  Some(String::from("feature/ui/linked")),
					head:    None,
					changes: 0,
					locked:  false,
					kind:    WorktreeKind::Linked,
				},
				// A checkout on a branch of the same name holds nothing here.
				Worktree {
					name:    String::from("agent"),
					path:    "/tmp/agent".into(),
					branch:  Some(String::from("feature/ui/a")),
					head:    None,
					changes: 0,
					locked:  false,
					kind:    WorktreeKind::Checkout,
				},
			],
			..Snapshot::default()
		};
		let names = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
		assert_eq!(FolderBranches::of(&snap, "feature/ui"), FolderBranches {
			free: names(&["feature/ui/a", "feature/ui/deep/b"]),
			gone: names(&["feature/ui/a"]),
			held: names(&["feature/ui/here", "feature/ui/linked"]),
		});
	}

	#[test]
	fn remotes_map_to_their_web_pages() {
		let page = remote_page;
		assert_eq!(
			page("git@github.com:can1357/stencil.git").as_deref(),
			Some("https://github.com/can1357/stencil")
		);
		assert_eq!(
			page("https://github.com/can1357/stencil.git").as_deref(),
			Some("https://github.com/can1357/stencil")
		);
		assert_eq!(
			page("ssh://git@gitlab.example.com:2222/team/app.git").as_deref(),
			Some("https://gitlab.example.com/team/app")
		);
		assert_eq!(
			page("http://localhost:3000/me/repo").as_deref(),
			Some("http://localhost:3000/me/repo")
		);
		assert_eq!(page("/srv/git/repo.git"), None);
		assert_eq!(page("../other"), None);
		assert_eq!(page("C:\\repos\\x"), None);
		assert_eq!(page("file:///srv/repo"), None);
	}
}
