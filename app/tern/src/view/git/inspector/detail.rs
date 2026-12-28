//! One commit (or stash entry) and ranges of commits.
//!
//! Commit: the message in a resizable box (drag the grip under it; double
//! click resets; "Show more" expands a long body), author and committer,
//! parents as jump chips, merge conflicts, the AI panel (explanation or a
//! proposed message, applied with a reword when the commit is `HEAD`), and
//! the files with the Path / Tree and All files toggles. Stash entries add
//! Apply / Pop / Drop. Range: the selected commits and their combined
//! files.

use std::rc::Rc;

use stencil_git::{
	model::{Commit, CommitDetail, Oid, RangeDetail, RefKind, RefLabel, Snapshot, Stash, short},
	ops::Op,
	repo::{AiAsk, AiPanel, AiState, RepoSession},
};
use stencil_hash::HashSet;
use stencil_i18n::tr;
use stencil_markdown_view::{MarkdownAction, MarkdownView};
use stencil_ui::{
	Document, Event, NodeId, Tag,
	css::{Keyword as K, Property as P},
	ui,
};
use tern_icons::Icon;

use super::{
	super::changes::{
		self,
		files::{self, Entry, ListKind, Sheet},
	},
	HeadActions, Same,
};
use crate::view::{
	Tern,
	git::{
		self, Origin,
		avatar::AuthorAvatar,
		code,
		dialog::{self, Form},
		fmt, menus, ref_label,
	},
};

/// Actions emitted by detail sections, headers, and phone pills.
#[derive(Clone)]
enum DetailAction {
	AskAiCommit(u64),
	JumpTo(u64, Oid),
	Copy(String),
	Run(Origin, Op),
	PhoneApplyStash(Origin, usize),
	PhonePopStash(u64, Origin, usize),
	PhoneDropStash(u64, usize),
	PhoneRunSuccess(Origin, Op),
	PhoneMore(u64, Oid, NodeId),
	PhoneCopySha(NodeId, String),
	PushCommit(u64, Oid),
	OpenDialog(Origin, Form),
	ToggleMore(u64, NodeId, NodeId),
	/// Shows the next page of ref pills in block `id`'s message section.
	MoreRefs(u64, NodeId),
	DismissAi(u64),
	ToggleAllFiles(u64),
	RangeCommitClick(u64, Oid),
}

/// A successful copy lasts for this SHA row's lifetime or until the timer
/// fires.
struct Copied;

pub(super) fn on_detail_action(doc: &mut Document, node: NodeId) {
	doc.on_action::<DetailAction>(node, |doc, act| {
		let act = act.clone();
		crate::view::defer(doc, move |app| {
			handle_action(app, &act);
		});
		true
	});
}

fn handle_action(app: &mut Tern, act: &DetailAction) -> bool {
	match act {
		DetailAction::AskAiCommit(id) => {
			if let Some(root) = git::root(app, *id) {
				app.session.repos.ask_ai_commit(&root);
			}
			app.render();
		},
		DetailAction::JumpTo(id, commit) => {
			git::with_repo(app, *id, |repo, _| {
				repo.close_file();
				repo.jump(commit);
			});
			app.render();
		},
		DetailAction::Copy(text) => menus::copy(app, text),
		DetailAction::Run(origin, op) => {
			git::run(app, origin, op.clone());
			app.render();
		},
		DetailAction::PhoneApplyStash(origin, index) => {
			git::run(app, origin, Op::StashApply(*index));
			crate::view::touch::haptic(app, crate::view::touch::Haptic::Success);
			app.render();
		},
		DetailAction::PhonePopStash(id, origin, index) => {
			git::run(app, origin, Op::StashPop(*index));
			crate::view::touch::haptic(app, crate::view::touch::Haptic::Success);
			git::phone_pop(app, *id, 1);
		},
		DetailAction::PhoneDropStash(id, index) => git::pages::drop_stash(app, *id, *index),
		DetailAction::PhoneRunSuccess(origin, op) => {
			git::run(app, origin, op.clone());
			crate::view::touch::haptic(app, crate::view::touch::Haptic::Success);
			app.render();
		},
		DetailAction::PhoneMore(id, commit, btn) => {
			let rect = app.ui.rect_now(*btn).raw();
			let groups = git::pages::commit_actions(app, *id, commit);
			git::pages::menu(app, git::pages::Anchor::Above(rect), None, groups);
		},
		DetailAction::PhoneCopySha(button, sha) => {
			menus::copy(app, sha);
			crate::view::touch::haptic(app, crate::view::touch::Haptic::Success);
			let doc = &mut app.ui;
			let button = *button;
			if doc.contains(button) {
				doc.set_state(button, Copied);
				copy_glyph(doc, button);
				doc.debounce(button, 1500.0, move |doc| {
					let _ = doc.take_state::<Copied>(button);
					copy_glyph(doc, button);
				});
			}
		},
		DetailAction::PushCommit(id, to) => git::pages::push_commit(app, *id, to),
		DetailAction::OpenDialog(origin, form) => dialog::open(app, origin, form.clone()),
		DetailAction::MoreRefs(id, sec) => more_refs(app, *id, *sec),
		DetailAction::ToggleMore(id, body, more) => {
			if let Some(m) = msg(app, *id) {
				m.open = !m.open;
				if m.open {
					m.height = None;
				}
			}
			sync_message(app, *id, *body, *more);
		},
		DetailAction::DismissAi(id) => {
			git::with_repo(app, *id, |repo, _| repo.dismiss_ai());
			app.render();
		},
		DetailAction::ToggleAllFiles(id) => {
			git::with_repo(app, *id, |repo, _| repo.toggle_all_files());
			app.render();
		},
		DetailAction::RangeCommitClick(id, commit) => {
			// On the phone the commit's page pushes over the range's.
			if crate::view::phone::on(app) {
				git::pages::push_commit(app, *id, commit);
				return true;
			}
			git::with_repo(app, *id, |repo, _| repo.select_commit(commit, false, false));
			app.render();
		},
	}
	true
}

/// Shortest message box when dragged (px).
const MSG_MIN: f32 = 36.0;
/// Tallest message box when dragged (px).
const MSG_MAX: f32 = 900.0;

/// The commit message box's user-selected size and current gesture.
#[derive(Debug, Default)]
pub struct MessageBox {
	/// Height set by dragging the grip (kept across commits).
	height: Option<f32>,
	/// Expanded to the full body.
	open:   bool,
	/// Grip drag: pointer y, box height (px at the sheet's zoom) and the
	/// zoom at press.
	drag:   Option<(f32, f32, stencil_ui::Zoom)>,
	/// Ref pill pages past the first opened, and the commit they are of.
	refs:   Option<(Oid, usize)>,
}

/// Ref pills the message shows before its `+N more` pill; each click on it
/// shows [`git::refs::PAGE`] more.
const REF_PILLS: usize = 24;

/// The ref pills of `refs` shown with `pages` pages past the first opened,
/// in pill order, and how many the `+N more` pill stands for.
fn pill_refs(refs: &[RefLabel], pages: usize) -> (Vec<&RefLabel>, usize) {
	let shown: Vec<&RefLabel> = ordered_refs(refs)
		.take(REF_PILLS + pages * git::refs::PAGE)
		.collect();
	let hidden = refs.len() - shown.len();
	(shown, hidden)
}

/// Pill order: `HEAD`, local branches, worktrees, tags, then remote
/// branches.
const fn ref_rank(label: &RefLabel) -> u8 {
	if label.head {
		return 0;
	}
	match label.kind {
		RefKind::Head => 0,
		RefKind::Branch if label.local => 1,
		RefKind::Worktree => 2,
		RefKind::Tag => 3,
		RefKind::Branch => 4,
	}
}

/// `refs` in pill order ([`ref_rank`], then as listed), lazily: taking the
/// first few reads every ref a few times and copies none.
fn ordered_refs(refs: &[RefLabel]) -> impl Iterator<Item = &RefLabel> {
	(0..=4).flat_map(move |rank| refs.iter().filter(move |r| ref_rank(r) == rank))
}

/// Shows the next page of ref pills in block `id`'s message section `sec`.
fn more_refs(app: &mut Tern, id: u64, sec: NodeId) {
	let Some(view) = git::view_mut(app, id) else {
		return;
	};
	let phone = view.inspector.phone;
	let shown = view.inspector.shown.take();
	if let Some(super::Frame::Commit(c)) = &shown {
		let m = &mut view.inspector.msg;
		m.refs = Some(match m.refs.take() {
			Some((oid, pages)) if oid == c.id => (oid, pages + 1),
			_ => (c.id.clone(), 1),
		});
		if let Some(origin) = Origin::block(app, id) {
			let detail = c.detail.as_ref().map(|d| d.0.as_ref());
			mount_message(app, id, sec, c, detail, &origin, phone);
		}
	}
	if let Some(view) = git::view_mut(app, id) {
		view.inspector.shown = shown;
	}
}

impl MessageBox {
	/// Keep the user's height but start a new message collapsed.
	pub const fn reset(&mut self) {
		self.open = false;
		self.drag = None;
	}
}

/// Block `id`'s message box.
fn msg(app: &mut Tern, id: u64) -> Option<&mut MessageBox> {
	git::view_mut(app, id).map(|v| &mut v.inspector.msg)
}

/// What a commit frame shows.
#[derive(Clone, Debug, PartialEq)]
pub struct CommitFrame {
	/// The commit.
	pub id: Oid,
	/// Its detail, once loaded.
	detail: Option<Same<CommitDetail>>,
	/// Its graph row (refs, unpushed), when loaded.
	commit: Option<Row>,
	/// The stash entry it is.
	stash:  Option<Stash>,
	/// It is `HEAD`.
	head:   bool,
	/// The AI panel about it.
	ai:     Option<AiPanel>,
	/// Files as a tree.
	tree:   bool,
	/// "All files".
	all:    bool,
}

/// A graph row read through the shared snapshot, so a frame build copies no
/// ref list.
#[derive(Clone)]
struct Row {
	/// The snapshot holding the row.
	snap: Rc<Snapshot>,
	/// The row's index in `snap.commits`.
	i:    usize,
}

impl std::ops::Deref for Row {
	type Target = Commit;

	fn deref(&self) -> &Commit {
		&self.snap.commits[self.i]
	}
}

/// Equal when it is the same snapshot's row; only a new snapshot compares
/// the rows themselves (refs included), once per refresh.
impl PartialEq for Row {
	fn eq(&self, other: &Self) -> bool {
		(Rc::ptr_eq(&self.snap, &other.snap) && self.i == other.i) || **self == **other
	}
}

impl std::fmt::Debug for Row {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "Row({}, {} refs)", self.id, self.refs.len())
	}
}

/// The frame for commit `id`.
pub fn frame(repo: &RepoSession, id: &str, tree: bool) -> CommitFrame {
	CommitFrame {
		id: id.to_owned(),
		detail: repo
			.detail
			.as_ref()
			.filter(|d| d.id == id)
			.map(|d| Same(Rc::clone(d))),
		commit: repo
			.snap
			.commits
			.iter()
			.position(|c| c.id == id)
			.map(|i| Row { snap: Rc::clone(&repo.snap), i }),
		stash: repo.snap.stashes.iter().find(|s| s.target == id).cloned(),
		head: repo.snap.head.oid() == Some(id),
		ai: repo
			.ai
			.clone()
			.filter(|a| a.commit.as_deref() == Some(id) && a.task != AiAsk::Compose),
		tree,
		all: repo.all_files,
	}
}

/// Commit and stash pages share the message, people, conflicts and files.
/// The phone puts the explanation inside the message and actions in a pill.
pub fn mount(app: &mut Tern, id: u64, c: &CommitFrame, pill: Option<NodeId>) {
	let (Some(origin), Some(scroll)) =
		(Origin::block(app, id), git::view(app, id).map(|v| v.inspector.panel.lists.scroll))
	else {
		return;
	};
	let phone = pill.is_some();
	let tag = match &c.stash {
		Some(s) => format!("stash@{{{}}}", s.index),
		None => short(&c.id).to_owned(),
	};
	if phone {
		super::mount_phone_head(app, id, &tag, c.stash.is_none() && c.commit.is_some());
	} else {
		let (icon, label) = match &c.stash {
			Some(_) => (Icon::Stash, tr!("git.inspector_detail.stash")),
			None => (Icon::Commit, tr!("git.inspector_detail.commit")),
		};
		let acts = super::mount_head(app, id, icon, &label, &tag, HeadActions::Commit);
		mount_head_actions(app, id, acts, c);
	}

	let detail = c.detail.as_ref().map(|d| d.0.as_ref());
	let has_people = detail.is_some() || c.commit.is_some();
	let conflicts = detail.map_or(&[][..], |d| d.conflicts.as_slice());
	let mut specs = vec![("commit_msg", Tag::Section)];
	if has_people {
		specs.push(("commit_people", Tag::Section));
	}
	if detail.is_some() {
		specs.push((if phone { "pcommit_meta" } else { "commit_meta" }, Tag::Section));
	}
	if !conflicts.is_empty() {
		specs.push(("commit_conf", Tag::Section));
	}
	if !phone && c.ai.is_some() {
		specs.push(("commit_ai", Tag::Section));
	}
	if detail.is_some() {
		specs.push(("commit_fhead", Tag::Section));
		specs.push(("commit_list", Tag::Div));
	} else {
		specs.push(("commit_skel", Tag::Section));
	}
	let slots = changes::reconcile_slots(&mut app.ui, scroll, &specs);
	let mut slots = slots.into_iter();
	let mut next = || slots.next().expect("commit section");
	mount_message(app, id, next(), c, detail, &origin, phone);
	if let Some(d) = detail {
		mount_people(app, next(), &d.author, &d.email, d.time, Some(d));
		if phone {
			mount_phone_meta(app, id, next(), d, c.stash.is_some());
		} else {
			mount_meta(app, id, next(), d, c.stash.is_some());
		}
	} else if let Some(commit) = &c.commit {
		mount_people(app, next(), &commit.author, &commit.email, commit.time, None);
	}
	if !conflicts.is_empty() {
		mount_conflicts(app, next(), conflicts);
	}
	if !phone && let Some(ai) = &c.ai {
		mount_ai(app, id, next(), ai, c.head);
	}
	if let Some(d) = detail {
		let mut entries: Vec<Entry> = d.files.iter().map(Entry::committed).collect();
		if !phone
			&& c.all
			&& let Some(tree) = &d.tree
		{
			let changed: HashSet<&str> = d.files.iter().map(|f| f.path.as_str()).collect();
			entries.extend(
				tree
					.iter()
					.filter(|p| !changed.contains(p.as_str()))
					.map(|p| Entry::unchanged(p)),
			);
		}
		let all = (!phone).then_some((c.all, c.all && d.tree.is_none()));
		mount_files_head(app, id, next(), &entries, d.files.len(), all);
		files::mount(app, Sheet::Block(id), next(), ListKind::Commit(c.id.clone()), entries);
	} else {
		mount_skeleton(app, next());
	}
	if let Some(pill) = pill {
		mount_pill(&mut app.ui, id, pill, c, detail, origin);
	}
}

fn mount_message(
	app: &mut Tern,
	id: u64,
	sec: NodeId,
	c: &CommitFrame,
	detail: Option<&CommitDetail>,
	origin: &Origin,
	phone: bool,
) {
	let (subject, body) = match (detail, &c.commit, &c.stash) {
		(Some(d), ..) => (d.subject.as_str(), d.body.as_str()),
		(None, Some(commit), _) => (commit.subject.as_str(), commit.summary.as_str()),
		(None, None, Some(s)) => (s.message.as_str(), ""),
		(None, None, None) => ("", ""),
	};
	let subject = if phone && c.stash.is_some() {
		subject
			.split_once(": ")
			.filter(|(lead, _)| lead.starts_with("On ") || lead.starts_with("WIP on "))
			.map_or(subject, |(_, s)| s)
	} else {
		subject
	};
	let refs = c.commit.as_ref().map_or(&[][..], |c| c.refs.as_slice());
	let pages = msg(app, id)
		.and_then(|m| m.refs.as_ref())
		.filter(|(oid, _)| *oid == c.id)
		.map_or(0, |(_, pages)| *pages);
	let (shown, hidden) = pill_refs(refs, pages);
	let pills: Vec<_> = shown
		.into_iter()
		.map(|r| ref_label::describe(r, ref_label::Style::Inspector))
		.collect();
	let stash_on = c.stash.as_ref().filter(|_| phone).and_then(|stash| {
		stash
			.message
			.strip_prefix("WIP on ")
			.or_else(|| stash.message.strip_prefix("On "))
			.and_then(|r| r.split_once(": "))
			.map(|(b, _)| format!("on {b}"))
	});
	let stash_index = c.stash.as_ref().filter(|_| !phone).map(|s| s.index);
	let local = c.commit.as_ref().is_some_and(|c| c.local);
	let loading = c.ai.as_ref().is_some_and(|a| a.state == AiState::Loading);
	let has_body = !body.trim().is_empty();
	let mut subject_node = NodeId::default();
	let mut body_node = NodeId::default();
	let mut more = NodeId::default();
	let mut ai_slot = None;
	let dragging = msg(app, id).is_some_and(|m| m.drag.is_some());
	ui!(patch &mut app.ui, sec =>
		<section class="ki-sec ki-msg" class:gp-cmsg={phone}>
			if !refs.is_empty() || stash_on.is_some() || (phone && local) {
				<div class="ki-refs">
					for (base, kind_cls, text, icon) in pills, key = (kind_cls, text.clone()) {
						<span class={format!("{base} {kind_cls}")}>
							<i:{icon}/>
							<span>{text}</span>
						</span>
					}
					if hidden > 0 {
						<button class="ki-ref more" on:click={DetailAction::MoreRefs(id, sec)}>
							<span>{git::refs::more_label(hidden)}</span>
						</button>
					}
					if let Some(on) = stash_on {
						<span class="gp-np st">{on}</span>
					}
					if phone && local {
						<span class="gp-np"><i:push/>{tr!("git.inspector_detail.not_pushed")}</span>
					}
				</div>
			}
			if let Some(index) = stash_index {
				<div class="ki-stash-acts">
					<button class="btn sm tint" title={tr!("git.inspector_detail.apply_the_stash_keeping_it")}
						on:click={DetailAction::Run(origin.clone(), Op::StashApply(index))}>
						<i:download/>{tr!("git.inspector_detail.apply")}
					</button>
					<button class="btn sm tint" title={tr!("git.inspector_detail.apply_the_stash_and_drop_it")}
						on:click={DetailAction::Run(origin.clone(), Op::StashPop(index))}>
						<i:rewind/>{tr!("git.inspector_detail.pop")}
					</button>
					<button class="btn sm bad" title={tr!("git.inspector_detail.delete_the_stash")}
						on:click={DetailAction::OpenDialog(origin.clone(), Form::Confirm {
							title:  tr!("git.inspector_detail.drop_stash", stash = format!("stash@{{{index}}}")),
							body:   tr!("git.inspector_detail.the_stashed_changes_are_deleted").into_owned(),
							action: tr!("git.inspector_detail.drop_2").into_owned(),
							danger: true,
							op:     Op::StashDrop(index),
						})}>
						<i:trash/>{tr!("git.inspector_detail.drop")}
					</button>
				</div>
			}
			<h2 ref={&mut subject_node} class="ki-subject"/>
			if !phone && local {
				<div class="ki-local"><i:push/>{tr!("git.inspector_detail.not_pushed_yet")}</div>
			}
			if has_body {
				<div class="ki-bodybox">
					<pre ref={&mut body_node} class="ki-body"/>
					<div class="ki-msg-foot">
						<button ref={&mut more} class="ki-more" on:click={move |doc: &mut Document, ev| {
							doc.emit(ev.current, DetailAction::ToggleMore(id, body_node, ev.current));
						}}/>
						<div class="ki-grip" class:dragging={dragging}
							title={tr!("git.inspector_detail.drag_to_resize_double_click_to")}
							on:pointerdown={move |doc, ev| start_drag(doc, ev, id, body_node)}
							on:pointermove={move |doc, ev| drag(doc, ev, id, body_node, more)}
							on:pointerup={move |doc, ev| end_drag(doc, ev, id)}
							on:dblclick={move |doc, _| reset_size(doc, id, body_node, more)}>
							<i/>
						</div>
					</div>
				</div>
			}
			if phone && c.stash.is_none() {
				<button class="gp-explain tp-press" class:busy={loading} on:click={DetailAction::AskAiCommit(id)}>
					<i:sparkle/>
					<span>{if loading { tr!("git.inspector_detail.explaining") } else { tr!("git.inspector_detail.explain_with_ai") }}</span>
				</button>
				if c.ai.is_some() && !loading {
					<section ref={&mut ai_slot} class="ki-sec ki-ai"/>
				}
			}
		</section>
	);
	code::set_text(&mut app.ui, subject_node, subject);
	if has_body {
		code::set_text(&mut app.ui, body_node, body.trim_end());
		sync_message(app, id, body_node, more);
	} else if let Some(m) = msg(app, id) {
		m.reset();
	}
	if let (Some(ai_node), Some(ai)) = (ai_slot, &c.ai) {
		mount_ai(app, id, ai_node, ai, c.head);
	}
}

/// Phone toolbar: stash actions, or commit actions appropriate to its push
/// state.
fn mount_pill(
	doc: &mut Document,
	id: u64,
	pill: NodeId,
	c: &CommitFrame,
	detail: Option<&CommitDetail>,
	origin: Origin,
) {
	let local = c.commit.as_ref().is_some_and(|c| c.local);
	let more_commit = c.id.clone();
	ui!(patch doc, pill =>
		<div class="gp-pill gp-cpill" class:gp-tools={c.stash.is_none()} role="toolbar"
			aria-label={tr!("git.inspector_detail.value_actions", value = short(&c.id))}>
			if let Some(stash) = &c.stash {
				<button class="gp-b tp-press tp-btn"
					on:click={DetailAction::PhoneApplyStash(origin.clone(), stash.index)}>
					<i:download/>{tr!("git.inspector_detail.apply")}
				</button>
				<button class="gp-b gp-prim tp-press tp-btn"
					on:click={DetailAction::PhonePopStash(id, origin, stash.index)}>
					<i:rewind/>{tr!("git.inspector_detail.pop")}
				</button>
				<button class="gp-b gp-bad tp-press tp-btn"
					on:click={DetailAction::PhoneDropStash(id, stash.index)}>
					{tr!("git.inspector_detail.drop")}
				</button>
			} else {
				if !c.head {
					<button class="gp-b tp-press tp-btn"
						on:click={DetailAction::PhoneRunSuccess(origin.clone(), Op::CheckoutDetached(c.id.clone()))}>
						<i:commit/><span>{tr!("git.inspector_detail.checkout")}</span>
					</button>
				}
				<button class="gp-b tp-press tp-btn"
					on:click={DetailAction::OpenDialog(origin.clone(), Form::CreateBranch { at: Some(c.id.clone()) })}>
					<i:branch/><span>{tr!("git.inspector_detail.branch")}</span>
				</button>
				if c.head && local {
					<button class="gp-b tp-press tp-btn"
						on:click={DetailAction::OpenDialog(origin.clone(), Form::CreateTag { at: c.id.clone() })}>
						<i:tag/><span>{tr!("git.inspector_detail.tag")}</span>
					</button>
					<button class="gp-b tp-press tp-btn"
						on:click={DetailAction::OpenDialog(origin, Form::EditMessage {
							summary: detail.map_or_default(|d| d.subject.clone()),
							body: detail.map_or_default(|d| d.body.clone()),
						})}>
						<i:pen/><span>{tr!("git.inspector_detail.reword")}</span>
					</button>
				} else if !c.head {
					<button class="gp-b tp-press tp-btn"
						on:click={DetailAction::PhoneRunSuccess(origin, Op::CherryPick(c.id.clone()))}>
						<i:cherry/><span>{tr!("git.inspector_detail.cherry_pick")}</span>
					</button>
				}
				<button class="gp-b gp-dots tp-press tp-btn"
					aria-label={tr!("git.inspector_detail.more_actions")}
					title={tr!("git.inspector_detail.more_actions")}
					on:click={move |doc: &mut Document, ev| {
						doc.emit(ev.current, DetailAction::PhoneMore(id, more_commit.clone(), ev.current));
					}}>
					<i:more/>
				</button>
			}
		</div>
	);
}

fn copy_glyph(doc: &mut Document, button: NodeId) {
	let done = doc.state::<Copied>(button).is_some();
	ui!(retain doc, button =>
		<span class="gp-kvi" class:done={done}>
			<i:{if done { Icon::Check } else { Icon::Copy }}/>
		</span>
	);
}

/// The phone's card of the SHA (a tap copies it, its glyph drawing a check)
/// and the parents (or a stash's base): a tap pushes one's page.
fn mount_phone_meta(app: &mut Tern, id: u64, sec: NodeId, d: &CommitDetail, stash: bool) {
	let key = if stash {
		tr!("git.inspector_detail.base")
	} else {
		tr!("git.inspector_detail.parent")
	};
	let repo = git::root(app, id).and_then(|root| app.session.repos.get(&root));
	let rows = parents(d, stash).iter().map(|p| {
		let subject = repo
			.and_then(|r| r.snap.commits.iter().find(|c| c.id == *p))
			.map_or("", |c| c.subject.as_str());
		(p, subject)
	});
	// Key the copy row by SHA so switching commits also retires its feedback
	// timer.
	let mut copy = NodeId::default();
	ui!(patch &mut app.ui, sec =>
		<section class="ki-sec gp-kv">
			for sha in std::iter::once(d.id.clone()), key = sha.clone() {
				<button ref={&mut copy} class="gp-kvr tp-press" aria-label={tr!("git.inspector_detail.copy_sha")}
					on:click={move |doc: &mut Document, ev| {
						doc.emit(ev.current, DetailAction::PhoneCopySha(ev.current, sha.clone()));
					}}>
					<span class="k">{tr!("git.inspector_detail.sha")}</span>
					<span class="v">{&d.id}</span>
				</button>
			}
			for (p, subject) in rows, key = p.clone() {
				<button class="gp-kvr tp-press" title={tr!("git.inspector_detail.open_p", p = p)}
					on:click={DetailAction::PushCommit(id, p.clone())}>
					<span class="k">{key.as_ref()}</span>
					<span class="v"><b>{short(p)}</b><code::Subject props={("s", subject)}/></span>
					<span class="gp-kvi"><i:chev-r/></span>
				</button>
			}
		</section>
	);
	copy_glyph(&mut app.ui, copy);
}

fn parents(d: &CommitDetail, stash: bool) -> &[Oid] {
	if stash {
		&d.parents[..d.parents.len().min(1)]
	} else {
		&d.parents
	}
}

/// The header's AI, jump-to-graph and copy actions.
fn mount_head_actions(app: &mut Tern, id: u64, acts: NodeId, c: &CommitFrame) {
	let loading = c.ai.as_ref().is_some_and(|a| a.state == AiState::Loading);
	let local = c.commit.as_ref().is_some_and(|c| c.local);
	let ai_title = if local {
		tr!("git.inspector_detail.improve_this_message_with_ai")
	} else {
		tr!("git.inspector_detail.explain_this_commit_with_ai")
	};
	let show_jump = c.stash.is_none() && c.commit.is_some();
	ui!(patch &mut app.ui, acts =>
		<div class="ki-hacts">
			<button class="icon-btn ki-ai-btn" class:busy={loading} title={ai_title.as_ref()}
				aria-label={ai_title.as_ref()} on:click={DetailAction::AskAiCommit(id)}>
				<i:sparkle/>
				if loading { <span class="ki-spin"/> }
			</button>
			if show_jump {
				<button class="icon-btn" title={tr!("git.inspector_detail.show_in_graph")}
					aria-label={tr!("git.inspector_detail.show_in_graph")}
					on:click={DetailAction::JumpTo(id, c.id.clone())}>
					<i:commit/>
				</button>
			}
			<button class="icon-btn" title={tr!("git.inspector_detail.copy_commit_sha")}
				aria-label={tr!("git.inspector_detail.copy_commit_sha")}
				on:click={DetailAction::Copy(c.id.clone())}>
				<i:copy/>
			</button>
		</div>
	);
}

fn start_drag(doc: &mut Document, ev: &mut Event, id: u64, body: NodeId) {
	let y0 = ev.y;
	let target = ev.current;
	ev.prevent();
	doc.set_pointer_capture(target);
	doc.add_class(target, "dragging");
	crate::view::defer(doc, move |app| {
		// Heights are px at the sheet's zoom, the pointer moves in window px.
		let z = app.ui.zoom_of(body);
		let h = z.local(app.ui.rect_now(body).raw().h);
		if let Some(m) = msg(app, id) {
			m.drag = Some((y0, h, z));
			m.open = false;
		}
	});
}

fn drag(doc: &mut Document, ev: &Event, id: u64, body: NodeId, more: NodeId) {
	let y = ev.y;
	crate::view::defer(doc, move |app| {
		let Some(m) = msg(app, id) else {
			return;
		};
		let Some((y0, h0, z)) = m.drag else {
			return;
		};
		m.height = Some((h0 + z.local(y - y0)).clamp(MSG_MIN, MSG_MAX).round());
		sync_message(app, id, body, more);
	});
}

fn end_drag(doc: &mut Document, ev: &Event, id: u64) {
	let target = ev.current;
	crate::view::defer(doc, move |app| {
		if msg(app, id).and_then(|m| m.drag.take()).is_some() {
			app.ui.remove_class(target, "dragging");
			files::refill(app, Sheet::Block(id));
		}
	});
}

fn reset_size(doc: &mut Document, id: u64, body: NodeId, more: NodeId) {
	crate::view::defer(doc, move |app| {
		if let Some(m) = msg(app, id) {
			m.height = None;
			m.open = false;
		}
		sync_message(app, id, body, more);
	});
}

/// Stored on the commit message body so the overflow observer is registered
/// once per mounted `<pre>` instead of re-registered on every sync or drag.
#[derive(Clone, Copy)]
struct MessageOverflow {
	more: NodeId,
	open: bool,
}

/// Apply the chosen height and refresh overflow when text or available width
/// changes.
fn sync_message(app: &mut Tern, id: u64, body: NodeId, more: NodeId) {
	let Some(m) = git::view(app, id).map(|v| &v.inspector.msg) else {
		return;
	};
	let (open, height) = (m.open, m.height);
	let ui = &mut app.ui;
	match (open, height) {
		(true, _) => {
			ui.style(body)
				.set(P::MaxHeight, K::None)
				.set(P::Height, K::Auto);
		},
		(false, Some(h)) => {
			ui.style(body).set(P::MaxHeight, K::None).set(P::Height, h);
		},
		(false, None) => {
			ui.style(body).clear(P::MaxHeight).clear(P::Height);
		},
	}
	let label = if open {
		tr!("git.inspector_detail.show_less")
	} else {
		tr!("git.inspector_detail.show_more")
	};
	ui!(patch ui, more =>
		<button class="ki-more" aria-expanded={if open { "true" } else { "false" }}>{label}</button>
	);
	let fresh = ui.state::<MessageOverflow>(body).is_none();
	ui.set_state(body, MessageOverflow { more, open });
	if fresh {
		ui.observe_size(body, |doc, body, _| {
			let Some(&MessageOverflow { more, open }) = doc.state::<MessageOverflow>(body) else {
				return;
			};
			let overflow = doc.max_scroll(body)[1] > 0.5;
			doc.toggle_class(body, "cut", !open && overflow);
			doc.toggle_class(more, "show", open || overflow);
		});
	} else {
		ui.renotify_size(body);
	}
}

/// Keep the same author row as a graph summary acquires its full detail.
fn mount_people(
	app: &mut Tern,
	sec: NodeId,
	author: &str,
	email: &str,
	time: i64,
	detail: Option<&CommitDetail>,
) {
	app.git.avatars.request(&app.session.repos, email);
	let committer = detail.filter(|d| d.committer != author || d.committer_email != email);
	if let Some(d) = committer {
		app.git
			.avatars
			.request(&app.session.repos, &d.committer_email);
	}
	let images = app.git.avatars.images();
	let when = tr!(
		"git.inspector_detail.value_value2_ago",
		value = fmt::date(time),
		value2 = stencil_time::ago(fmt::now(), time, stencil_time::Format::COMPACT)
	);
	ui!(patch &mut app.ui, sec =>
		<section class="ki-sec ki-people">
			<div class="ki-person">
				<AuthorAvatar name={author} email={email} class="lg" images={images.clone()}/>
				<div class="who">
					<div class="nm"><b>{author}</b><span class="em">{email}</span></div>
					<div class="when" title={fmt::date(time)}>{when}</div>
				</div>
			</div>
			if let Some(d) = committer {
				<div class="ki-committer">
					<span class="k">{tr!("git.inspector_detail.committed_by")}</span>
					<AuthorAvatar name={d.committer.clone()} email={d.committer_email.clone()} class="sm" images={images}/>
					<span class="v" title={format!("{} <{}>", d.committer, d.committer_email)}>
						<b>{&d.committer}</b>{format!(" · {}", fmt::date(d.commit_time))}
					</span>
				</div>
			} else if let Some(d) = detail.filter(|d| d.commit_time != time) {
				<div class="ki-committer">
					<span class="k">{tr!("git.inspector_detail.committed")}</span>
					<span class="v">{fmt::date(d.commit_time)}</span>
				</div>
			}
		</section>
	);
}

/// The SHA and parents.
fn mount_meta(app: &mut Tern, id: u64, sec: NodeId, d: &CommitDetail, stash: bool) {
	let shown = parents(d, stash);
	let parent_label = if stash {
		tr!("git.inspector_detail.base")
	} else if d.parents.len() > 1 {
		tr!("git.inspector_detail.parents")
	} else {
		tr!("git.inspector_detail.parent")
	};
	ui!(patch &mut app.ui, sec =>
		<section class="ki-sec ki-meta">
			<div class="ki-kv">
				<span class="k">{tr!("git.inspector_detail.sha")}</span>
				<span class="v sha">{&d.id}</span>
				<button class="ki-mini" title={tr!("git.inspector_detail.copy_sha")}
					aria-label={tr!("git.inspector_detail.copy_sha")}
					on:click={DetailAction::Copy(d.id.clone())}>
					<i:copy/>
				</button>
			</div>
			<div class="ki-kv">
				<span class="k">{parent_label}</span>
				<span class="v chips">
					if shown.is_empty() {
						<span class="ki-none">{tr!("git.inspector_detail.none_root_commit")}</span>
					} else {
						for p in shown, key = p.clone() {
							<button class="ki-sha" title={tr!("git.inspector_detail.jump_to_p", p = p)}
								on:click={DetailAction::JumpTo(id, p.clone())}>
								<i:commit/>{short(p)}
							</button>
						}
					}
				</span>
			</div>
		</section>
	);
}

/// A merge's conflicted paths.
fn mount_conflicts(app: &mut Tern, sec: NodeId, conflicts: &[String]) {
	ui!(patch &mut app.ui, sec =>
		<section class="ki-sec ki-conf">
			<div class="ttl"><i:warn/>{tr!("git.inspector_detail.conflicts_resolved_in_merge", count = conflicts.len())}</div>
			<ul>
				for path in conflicts, key = path.clone() {
					<li>{path}</li>
				}
			</ul>
		</section>
	);
}

/// The AI panel: spinner, explanation, proposed message or error.
fn mount_ai(app: &mut Tern, id: u64, sec: NodeId, ai: &AiPanel, head: bool) {
	let title = match ai.task {
		AiAsk::Explain => tr!("git.inspector_detail.explanation"),
		AiAsk::Recompose | AiAsk::Compose => tr!("git.inspector_detail.suggested_message"),
	};
	let origin = if head { Origin::block(app, id) } else { None };
	ui!(patch &mut app.ui, sec =>
		<section class="ki-sec ki-ai">
			<div class="ki-ai-head">
				<i:sparkle/><span class="ttl">{title}</span>
				if let AiState::Text(text) = &ai.state {
					<button class="ki-mini" title={tr!("git.inspector_detail.copy_explanation_as_markdown")}
						aria-label={tr!("git.inspector_detail.copy_explanation")}
						on:click={DetailAction::Copy(text.clone())}><i:copy/></button>
				}
				<button class="ki-mini" title={tr!("git.inspector_detail.dismiss")}
					aria-label={tr!("git.inspector_detail.dismiss")}
					on:click={DetailAction::DismissAi(id)}><i:x/></button>
			</div>
			<div class="ki-ai-body">
				match &ai.state {
					AiState::Loading => {
						<div class="ki-ai-wait">
							<div class="row"><span class="ki-spin"/>{tr!("git.inspector_detail.reading_the_change")}</div>
							<i class="bar w1"/><i class="bar w2"/><i class="bar w3"/>
						</div>
					},
					AiState::Text(text) => {
						<MarkdownView
							props={MarkdownView::default().source(text.as_str())}
							on:action={move |doc, node, act: &MarkdownAction| {
								if let MarkdownAction::Copy(code) = act {
									doc.emit(node, DetailAction::Copy(code.clone()));
									return true;
								}
								false
							}}/>
					},
					AiState::Message { summary, body } => {
						<div class="ki-ai-msg">
							<div class="sum">{summary}</div>
							if !body.trim().is_empty() { <pre class="bd">{body}</pre> }
							<div class="acts">
								if let Some(o) = origin {
									<button class="btn sm accent" title={tr!("git.inspector_detail.reword_head_with_this_message")}
										on:click={DetailAction::Run(o, Op::Reword {
											summary: summary.clone(), body: body.clone(),
										})}>
										<i:check/>{tr!("git.inspector_detail.apply")}
									</button>
								}
								<button class="btn sm" on:click={DetailAction::Copy(if body.trim().is_empty() {
									summary.clone()
								} else {
									format!("{summary}\n\n{body}")
								})}>
									<i:copy/>{tr!("git.inspector_detail.copy")}
								</button>
								if !head {
									<span class="note">{tr!("git.inspector_detail.only_head_can_be_reworded_here")}</span>
								}
							</div>
						</div>
					},
					AiState::Failed(error) => {
						<div class="ki-ai-err"><i:warn/><span>{error}</span></div>
					},
				}
			</div>
		</section>
	);
}

/// The files header: title and count, the list toggles, then the counts
/// by change kind. `all` is the All files toggle state and whether the tree
/// is still loading (`None`: no toggle).
fn mount_files_head(
	app: &mut Tern,
	id: u64,
	sec: NodeId,
	entries: &[Entry],
	changed: usize,
	all: Option<(bool, bool)>,
) {
	let mut mode_slot = NodeId::default();
	let mut counts = NodeId::default();
	ui!(patch &mut app.ui, sec =>
		<section class="ki-sec ki-fsec">
			<div class="ki-fhead">
				<span class="ki-ftitle">{tr!("git.inspector_detail.files")}</span>
				<span class="ki-fn">{changed.to_string()}</span>
				<span class="grow"/>
				<span class="ki-ftools">
					if let Some((on, loading)) = all {
						<button class="ki-toggle" class:on={on}
							title={tr!("git.inspector_detail.show_every_file_of_the_commit")}
							on:click={DetailAction::ToggleAllFiles(id)}>
							<span class="ki-cb" class:on={on}><i:check/></span>{tr!("git.inspector_detail.all_files")}
							if loading { <span class="ki-spin"/> }
						</button>
					}
					<span ref={&mut mode_slot}/>
				</span>
			</div>
			<div ref={&mut counts} class="ki-counts"/>
		</section>
	);
	files::mount_mode(app, mode_slot, false);
	files::mount_counts(app, counts, entries, None);
}

/// Placeholder rows while the detail loads.
fn mount_skeleton(app: &mut Tern, sec: NodeId) {
	ui!(patch &mut app.ui, sec =>
		<section class="ki-sec ki-skel">
			<i class="bar w2"/><i class="bar w1"/><i class="bar w3"/><i class="bar w2"/>
		</section>
	);
}

// ------------------------------------------------------------------ range

/// What a range frame shows.
#[derive(Clone, Debug, PartialEq)]
pub struct RangeFrame {
	/// Selected ids, newest first.
	pub ids: Vec<Oid>,
	/// The combined detail, once loaded.
	range:   Option<Same<RangeDetail>>,
	/// The selected commits' graph rows.
	commits: Vec<Commit>,
	/// Files as a tree.
	tree:    bool,
}

/// The frame for the selected `ids`.
pub fn range_frame(repo: &RepoSession, ids: &[Oid], tree: bool) -> RangeFrame {
	let newest = ids.first().map(String::as_str);
	let oldest = ids.last().map(String::as_str);
	RangeFrame {
		ids: ids.to_vec(),
		range: repo
			.range
			.as_ref()
			.filter(|r| Some(r.newest.as_str()) == newest && Some(r.oldest.as_str()) == oldest)
			.map(|r| Same(Rc::clone(r))),
		commits: ids
			.iter()
			.filter_map(|id| repo.snap.commits.iter().find(|c| &c.id == id).cloned())
			.collect(),
		tree,
	}
}

/// Mounts a range's header and body into block `id`'s inspector.
pub fn mount_range(app: &mut Tern, id: u64, f: &RangeFrame) {
	let Some(scroll) = git::view(app, id).map(|v| v.inspector.panel.lists.scroll) else {
		return;
	};
	let n = f.ids.len();
	let (newest, oldest) = (f.ids[0].clone(), f.ids[n - 1].clone());
	let span = format!("{}..{}", short(&oldest), short(&newest));
	super::mount_head(
		app,
		id,
		Icon::Layers,
		&tr!("git.inspector_detail.n_commits", n = n),
		&span,
		HeadActions::Range,
	);
	let authors: HashSet<&str> = f.commits.iter().map(|c| c.email.as_str()).collect();
	let (first, last) = (
		f.commits.iter().map(|c| c.time).min().unwrap_or_default(),
		f.commits.iter().map(|c| c.time).max().unwrap_or_default(),
	);
	let now = fmt::now();
	let when = if fmt::short_date(first, now) == fmt::short_date(last, now) {
		fmt::short_date(first, now)
	} else {
		format!("{} – {}", fmt::short_date(first, now), fmt::short_date(last, now))
	};
	for c in &f.commits {
		app.git.avatars.request(&app.session.repos, &c.email);
	}
	let images = app.git.avatars.images();
	let mut specs = vec![("range_msg", Tag::Section)];
	if f.range.is_some() {
		specs.push(("range_fhead", Tag::Section));
		specs.push(("range_list", Tag::Div));
	} else {
		specs.push(("range_skel", Tag::Section));
	}
	let slots = changes::reconcile_slots(&mut app.ui, scroll, &specs);
	let range_sec = slots[0];
	ui!(patch &mut app.ui, range_sec =>
		<section class="ki-sec ki-msg ki-range">
			<h2 class="ki-subject">{tr!("git.inspector_detail.n_commits_selected", n = n)}</h2>
			<div class="ki-range-meta">
				<span>{span}</span>
				<span class="dot">"·"</span>
				<span>{tr!("git.inspector_detail.count_plural_one_author_other_authors", count = authors.len())}</span>
				<span class="dot">"·"</span>
				<span>{when}</span>
			</div>
			<div class="ki-commits">
				for c in &f.commits, key = c.id.clone() {
					<button class="ki-crow" title={c.subject.as_str()}
						on:click={DetailAction::RangeCommitClick(id, c.id.clone())}>
						<AuthorAvatar name={c.author.as_str()} email={c.email.as_str()} class="sm" images={images.clone()}/>
						<code::Subject props={("s", c.subject.as_str())}/>
						<span class="h">{short(&c.id)}</span>
					</button>
				}
			</div>
		</section>
	);
	match &f.range {
		Some(range) => {
			let entries: Vec<Entry> = range.0.files.iter().map(Entry::committed).collect();
			mount_files_head(app, id, slots[1], &entries, entries.len(), None);
			files::mount(app, Sheet::Block(id), slots[2], ListKind::Range { oldest, newest }, entries);
		},
		None => mount_skeleton(app, slots[1]),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn label(kind: RefKind, name: &str, local: bool, head: bool) -> RefLabel {
		RefLabel {
			kind,
			name: name.to_owned(),
			local,
			remotes: if local {
				Vec::new()
			} else {
				vec![String::from("origin")]
			},
			head,
			checkout: false,
		}
	}

	#[test]
	fn ref_pills_put_head_then_locals_tags_and_remotes() {
		let refs = [
			label(RefKind::Branch, "r1", false, false),
			label(RefKind::Tag, "v1", false, false),
			label(RefKind::Branch, "dev", true, false),
			label(RefKind::Branch, "r2", false, false),
			label(RefKind::Branch, "main", true, true),
			label(RefKind::Tag, "v2", false, false),
		];
		let names: Vec<&str> = ordered_refs(&refs).map(|r| r.name.as_str()).collect();
		assert_eq!(names, ["main", "dev", "v1", "v2", "r1", "r2"]);
	}

	#[test]
	fn ref_pills_stop_at_the_page() {
		let page = REF_PILLS + git::refs::PAGE;
		let refs: Vec<RefLabel> = (0..=page)
			.map(|i| label(RefKind::Tag, &format!("v{i}"), false, false))
			.collect();
		let count = |refs: &[RefLabel], pages| {
			let (shown, hidden) = pill_refs(refs, pages);
			(shown.len(), hidden)
		};
		assert_eq!(count(&refs[..REF_PILLS], 0), (REF_PILLS, 0), "exactly a page: no more pill");
		assert_eq!(count(&refs[..=REF_PILLS], 0), (REF_PILLS, 1));
		assert_eq!(count(&refs, 1), (page, 1));
		let (shown, hidden) = pill_refs(&refs, 2);
		assert_eq!(hidden, 0);
		assert_eq!(
			shown.last().map(|r| r.name.clone()),
			Some(format!("v{page}")),
			"in listing order"
		);
	}

	/// A refresh that adds a tag to the selected commit yields an unequal row,
	/// while the same snapshot's row stays equal without comparing refs.
	#[test]
	fn row_notices_ref_change() {
		let commit = |refs| Commit {
			id: "a".repeat(40),
			subject: String::new(),
			summary: String::new(),
			author: String::new(),
			email: String::new(),
			time: 0,
			parents: Vec::new(),
			refs,
			local: false,
		};
		let snap = |refs| Rc::new(Snapshot { commits: vec![commit(refs)], ..Snapshot::default() });
		let old = Row { snap: snap(Vec::new()), i: 0 };
		assert!(old == old.clone());
		assert!(old == Row { snap: snap(Vec::new()), i: 0 });
		let tagged = Row { snap: snap(vec![label(RefKind::Tag, "v1", true, false)]), i: 0 };
		assert!(old != tagged);
	}
}
