//! History mode's commit list: the commits touching the file, newest
//! first, virtualized like the rows; picking one shows its change.

use std::{rc::Rc, time::Duration};

use stencil_git::{
	model::{Commit, short},
	repo::OpenMode,
};
use stencil_ui::{Document, Items, NodeId, ScrollBehavior, Tag, css::Length, ui};

use super::{nodes, open, split, surface};
use crate::view::{
	Tern,
	git::{self, avatar::AuthorAvatar, code, fmt},
};

#[derive(Clone)]
struct PickHistoryCommit(u64, String);

/// The virtual rows and their callbacks belong to one commit list. Replacing
/// its source retires that slot, including any rows held outside the window.
fn patch_list(doc: &mut Document, scroll: NodeId, shown: Shown) -> Option<NodeId> {
	let source = match shown {
		Shown::List(key) => Some(key),
		Shown::Skeleton | Shown::Nothing => None,
	};
	let mut list = None;
	ui!(patch doc, scroll =>
		<div class="kd-hscr">
			for key in source.into_iter(), key = key {
				<div ref={&mut list} class="kd-hlist"/>
			}
			if shown == Shown::Skeleton {
				<div class="kd-hlist">
					for i in 0..8_u16, key = i {
						<div class="kd-hr sk" style:animation-delay={Duration::from_millis(u64::from(i) * 60)}>
							<span class="av"/>
							<span class="l">
								<span style:width={Length::Percent(f32::from(50 + (i * 17) % 40))}/>
								<span/>
							</span>
						</div>
					}
				</div>
			}
		</div>
	);
	list
}

/// Height of one commit row (px).
const ROW_H: f32 = 48.0;

/// What the history list shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Shown {
	/// Nothing built yet.
	#[default]
	Nothing,
	/// The loading skeleton.
	Skeleton,
	/// This commit list (by pointer).
	List(usize),
}

/// History list state.
#[derive(Default)]
pub struct History {
	/// What the list shows.
	shown:   Shown,
	/// The virtual list while commits are available.
	list:    Option<NodeId>,
	/// The commits.
	commits: Option<Rc<Vec<Commit>>>,
	/// The list is showing (History mode).
	on:      bool,
	/// The picked commit the mounted rows show.
	picked:  Option<String>,
}

/// Hides block `id`'s list and drops its rows.
pub fn reset(app: &mut Tern, id: u64) {
	let Some((ui, diff)) = split(app, id) else {
		return;
	};
	diff.history = History::default();
	ui.remove_class(diff.n.body(ui), "hist");
	let list = diff.n.history(ui);
	patch_list(ui, list, Shown::Nothing);
}

/// Shows block `id`'s list in History mode and rebuilds it when the
/// commits changed.
pub fn sync(app: &mut Tern, id: u64) {
	let Some(n) = nodes(app, id) else {
		return;
	};
	let (on, commits, picked) = open(app, id)
		.map_or_default(|o| (o.mode == OpenMode::History, o.history.clone(), o.picked.clone()));
	let Some((ui, diff)) = split(app, id) else {
		return;
	};
	let h = &mut diff.history;
	if on != h.on {
		h.on = on;
		ui.toggle_class(n.body(ui), "hist", on);
	}
	if !on {
		return;
	}
	let key = commits
		.as_ref()
		.map_or(Shown::Skeleton, |c| Shown::List(Rc::as_ptr(c).addr()));
	if h.shown != key {
		h.shown = key;
		h.commits.clone_from(&commits);
		h.picked.clone_from(&picked);
		let scroller = n.history(ui);
		h.list = patch_list(ui, scroller, key);
		let (Some(list), Some(commits)) = (h.list, &commits) else {
			return;
		};
		ui.on_action::<PickHistoryCommit>(list, |doc, act| {
			let id = act.0;
			let commit = act.1.clone();
			crate::view::defer(doc, move |app| {
				git::with_repo(app, id, |repo, _| repo.pick_history(&commit));
				app.render();
			});
			true
		});
		ui.style(list).var("--kd-hrow", Length::Px(ROW_H));
		ui.set_uniform_items_css(list, stencil_ui::ItemSelection::Widget, commits.len(), ROW_H);
		ui.set_items(list, Items {
			mount:   Box::new(move |doc, i| mount_row(doc, id, i)),
			unmount: Box::new(|doc, _, el| doc.remove(el)),
		});
		ui.scroll_to(scroller, 0.0, 0.0, ScrollBehavior::Instant);
	} else if h.picked != picked {
		h.picked.clone_from(&picked);
		let (Some(list), Some(commits)) = (h.list, &h.commits) else {
			return;
		};
		for i in ui.mounted_items(list).chain(ui.held_items(list)) {
			let (Some(el), Some(c)) = (ui.item_element(list, i), commits.get(i)) else {
				continue;
			};
			if let Some(&button) = ui.children(el).first() {
				ui.toggle_class(button, "on", picked.as_deref() == Some(c.id.as_str()));
			}
		}
	}
}

/// Keeps block `id`'s row stride in step with the list's zoom.
pub fn refit(app: &mut Tern, id: u64) {
	let Some(diff) = surface(app, id) else {
		return;
	};
	if diff.history.on
		&& let (Some(list), Some(commits)) = (diff.history.list, &diff.history.commits)
	{
		let len = commits.len();
		app.ui
			.set_uniform_items_css(list, stencil_ui::ItemSelection::Widget, len, ROW_H);
	}
}

/// Builds the (detached) row slot of commit `idx` in block `id`'s list and
/// fills it asynchronously with repository/avatar state.
fn mount_row(doc: &mut Document, id: u64, idx: usize) -> NodeId {
	let node = doc.create(Tag::Div);
	doc.add_class(node, "kd-hs");
	crate::view::defer(doc, move |app| {
		if app.ui.contains(node) {
			fill_row(app, id, node, idx);
		}
	});
	node
}

/// Fills commit row `idx` of block `id`'s list inside `node`.
fn fill_row(app: &mut Tern, id: u64, node: NodeId, idx: usize) {
	let Some(h) = surface(app, id).map(|d| &d.history) else {
		return;
	};
	let commits = h.commits.clone();
	let Some(c) = commits.as_ref().and_then(|l| l.get(idx)) else {
		return;
	};
	let on = h.picked.as_deref() == Some(c.id.as_str());
	let now = fmt::now();
	app.git.avatars.request(&app.session.repos, &c.email);
	let images = app.git.avatars.images();
	let title = format!("{}\n{} · {}", c.subject, c.author, fmt::date(c.time));
	ui!(patch &mut app.ui, node =>
		<div class="kd-hs">
			<button class="kd-hr" class:on={on} title={title}
				on:click={PickHistoryCommit(id, c.id.clone())}>
				<span class="kd-hr-av">
					<AuthorAvatar name={&c.author} email={&c.email} class="sm" images={images}/>
				</span>
				<span class="kd-hr-t">
					<code::Subject props={("s", c.subject.as_str())}/>
					<span class="m">{&c.author}<span class="dot">"·"</span>{fmt::short_date(c.time, now)}</span>
				</span>
				<span class="kd-hr-sha">{short(&c.id)}</span>
			</button>
		</div>
	);
}
