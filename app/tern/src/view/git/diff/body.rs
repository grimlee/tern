//! The rows: a scroller over a uniform virtual container (`.kd-space`) whose
//! demand includes the viewport and any held rows. The slot belongs to the
//! document; its keyed row keeps its controls while cursor, picks and hits
//! move.
//!
//! What a row looks like is [`Rows`]' ([`crate::view::diff`], shared with pull
//! requests); this module picks what they show. While a diff streams
//! in, the new side shows as a provisional whole-file view, unless the same
//! file and trees showed a diff already (a reload, or another whitespace
//! mode): that one stays until the new one arrives. The whole file
//! itself (File mode) is the read-only code view
//! ([`crate::view::git::editor`]), shown in place of the rows. Long lines
//! scroll sideways together (a shared offset applied to every row's text)
//! while the gutters stay put — or, with wrap on, split into fixed-width
//! segments that each take a visual row. Media changes show their sides
//! ([`super::media`]) instead of rows. Presses on a gutter pick rows (Shift
//! extends, ⌘ toggles, dragging picks a range) for line staging in a
//! working-tree diff, and to copy or send to an agent anywhere; a
//! right-click on picked rows opens the rows menu. [`selected`] reads which
//! rows and sides the text selection covers.
//!
//! The unchanged lines outside the hunks fold into gap rows whose buttons
//! (and Z / ⇧Z around the current hunk) reveal them, read from the diff's
//! streamed sides (the worktree file, index or commit blobs, local or on a
//! remote host) once they agree with the diff; the revealed lines stay
//! while the same file and trees reload.
//!
//! A review (`git::review`) reads with a line cursor (`.kc`): one visual
//! row of the open file's diff that ↓ / ↑ move ([`move_cursor`]) and a
//! press puts under the pointer. A file it opens lands the cursor where the
//! review asks ([`land`], [`Land`]) once its diff shows; the cursor stays on
//! its row while the same file and side reload, and goes with them.

use std::{
	collections::{BTreeMap, BTreeSet},
	hash::{Hash, Hasher},
	rc::Rc,
	sync::Arc,
	time::Duration,
};

use stencil_diff::layout::{self, Expand, Layout, Region, Side, Vis};
use stencil_git::{
	model::{DiffDoc, FileDoc, Hunk, Line, Rev, Scope, short},
	repo::{Lines, Open, OpenMode, RowAction},
};
use stencil_i18n::tr;
use stencil_kit::MenuItem;
use stencil_math::Size;
use stencil_thread::Wake;
use stencil_ui::{
	Document, Event, ItemSelection, NodeId, PointerButton, ScrollBehavior, Tag, css::Length, ui,
};
use tern_icons::Icon;

use super::{comments, font, minimap, snippet::Picked, split, surface, surface_mut};
use crate::{
	reviews::{self, Comment, Lines as Target},
	view::{
		Tern,
		diff::{
			self, model,
			rows::{self, ADVANCE, Hl, HlSource, Look, Rows, Runs, ScrollData},
		},
		git::{self, Origin, dialog, editor, fmt, menus},
		touch::{self, Haptic},
	},
};

/// What the body shows.
#[derive(Clone, Debug)]
enum Show {
	/// Waiting for the worker.
	Loading,
	/// Loading failed.
	Error(String),
	/// Binary content: nothing to compare.
	Binary,
	/// Nothing to show: title and hint.
	Empty(std::borrow::Cow<'static, str>, std::borrow::Cow<'static, str>),
	/// A diff.
	Diff(Arc<DiffDoc>),
	/// A whole file.
	File(Rc<FileDoc>),
	/// The new side of the diff streaming in under this job ticket and run
	/// ([`stencil_git::repo::Sides::key`]; provisional whole-file view).
	Stream((u64, u32)),
	/// A media or binary change: its sides as previews and cards.
	Assets(Arc<DiffDoc>),
}

impl Show {
	/// A diff and a file are immutable revisions. Keep the actual source
	/// alive, not just its address (which a subsequent load could reuse).
	fn same_source(&self, other: &Self) -> bool {
		match (self, other) {
			(Self::Loading, Self::Loading) | (Self::Binary, Self::Binary) => true,
			(Self::Error(a), Self::Error(b)) => a == b,
			(Self::Empty(a, b), Self::Empty(c, d)) => a == c && b == d,
			(Self::Diff(a), Self::Diff(b)) | (Self::Assets(a), Self::Assets(b)) => Arc::ptr_eq(a, b),
			(Self::File(a), Self::File(b)) => Rc::ptr_eq(a, b),
			(Self::Stream(a), Self::Stream(b)) => a == b,
			_ => false,
		}
	}
}

/// The file and side a diff shows (`DiffRequest`'s path and scope): what a
/// line cursor and a landing belong to.
type Owner = (String, Scope);

/// Where a line cursor lands once its file's diff shows ([`land`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Land {
	/// The first row.
	Top,
	/// The last row.
	Bottom,
	/// The first changed line of hunk `.0` (clamped to the last).
	Change(usize),
	/// The first changed line of the last hunk.
	LastChange,
}

/// What a step of the line cursor did ([`move_cursor`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
	/// It moved (or, there being none, started on the first row in view).
	Moved,
	/// It would leave the rows (or the change shows none: media, binary,
	/// metadata only).
	Off,
	/// The diff is still loading.
	Waiting,
}

/// The line cursor: a visual row of one file's diff.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Cursor {
	/// The file and side it is in.
	owner: Owner,
	/// Its visual row.
	vis:   usize,
}

/// Row state.
#[derive(Default)]
pub struct Body {
	/// The loaded revision or provisional stream.
	source:      Option<Show>,
	/// Its rows.
	rows:        Rows,
	/// Measured width when wrapping code or comment text.
	width:       Option<u32>,
	/// Revision of the review comments placed in this layout.
	annotations: Option<u64>,
	/// The comments under the lines ([`Vis::Note`] rows), by note index.
	notes:       Vec<NoteRow>,
	/// A gutter drag: its anchor diff row and the row last reached.
	drag:        Option<(usize, usize)>,
	/// For which file unchanged lines are revealed around the hunks.
	fold:        Fold,
	/// The line cursor (a review's).
	cursor:      Option<Cursor>,
	/// Where the cursor lands once this file's diff shows.
	land:        Option<(Owner, Land)>,
}

/// A review's comment shown under its lines ([`Vis::Note`] rows): its
/// header row, then a row per line of its text.
#[derive(Clone, Debug)]
struct NoteRow {
	/// Its id ([`Comment::id`]).
	id:       u64,
	/// The lines it is on now ([`Comment::locate`]).
	lines:    (u32, u32),
	/// Its text, wrapped to the rows.
	text:     Vec<String>,
	/// When it was written (Unix seconds).
	at:       i64,
	/// Its line reads otherwise now and was not found nearby.
	outdated: bool,
}

/// Expanded context: the lines revealed around one file's hunks.
#[derive(Default)]
struct Fold {
	/// The file and trees they belong to (another one starts folded).
	owner:   Option<(String, Scope)>,
	/// A reveal changed the set of visual rows since layout.
	changed: bool,
}

impl Body {
	/// Row height (px).
	pub const fn row_height(&self) -> f32 {
		self.rows.rh
	}

	/// Changes when a different source is installed.
	pub(super) const fn revision(&self) -> u64 {
		self.rows.revision
	}

	/// Visual rows.
	pub const fn layout(&self) -> &Layout {
		&self.rows.layout
	}

	/// The diff shown.
	pub fn doc_ref(&self) -> Option<&DiffDoc> {
		self.rows.doc()
	}

	/// The lines comment `id` shows on, while it shows.
	pub(super) fn note_lines(&self, id: u64) -> Option<(u32, u32)> {
		self.notes.iter().find(|n| n.id == id).map(|n| n.lines)
	}
}

/// One pull and one typed action receiver for the lifetime of the surface.
/// Borrow the session once per demand, not once per row: picks and search
/// hits stay in the repository even for a selection spanning the whole file.
pub(super) fn install(ui: &mut Document, root: NodeId, space: NodeId, id: u64) {
	ui.set_uniform_items(space, ItemSelection::Widget, 0, 0.0);
	ui.on_item_demand(space, move |doc, space| {
		// A source-only refresh was already bound by sync. A new demand
		// needs the repository borrow after the current document pass.
		if !doc.items_pending(space) {
			return;
		}
		// The fill patches only the rows asked for.
		crate::view::defer_tracked(doc, move |app| {
			if app.ui.contains(space) && app.ui.items_pending(space) {
				fill(app, id);
			}
		});
	});
	ui.on_action::<rows::Action>(root, move |doc, action| {
		let action = action.clone();
		crate::view::defer(doc, move |app| match action {
			rows::Action::ExpandGap { revision, run, how } => {
				if surface(app, id).is_some_and(|d| d.body.rows.revision == revision) {
					expand_gap(app, id, run, how);
				}
			},
			rows::Action::ApplyHunk { revision, header, action } => {
				apply_hunk(app, id, revision, header, action);
			},
			rows::Action::Comment { shape, idx, old } => {
				if surface(app, id).is_some_and(|d| d.body.rows.shape == shape) {
					comments::on_row(app, id, idx, old);
				}
			},
		});
		true
	});
	ui.on_action::<RowsAction>(root, move |doc, action| {
		let action = action.clone();
		crate::view::defer(doc, move |app| match action {
			RowsAction::NoteMenu { comment, anchor } => note_menu(app, id, comment, anchor),
			RowsAction::OpenFile => {
				if let (Some(origin), Some(o)) = (Origin::block(app, id), super::open(app, id)) {
					let path = o.request.path.clone();
					menus::open_default(app, &origin, &path);
				}
			},
		});
		true
	});
}

/// A closed surface has no demand. The uniform model and its renderer
/// survive closing and reopening a file.
pub fn reset(app: &mut Tern, id: u64) {
	super::media::clear(app, id);
	super::rendered::reset(app, id);
	let Some((ui, diff)) = split(app, id) else {
		return;
	};
	let n = diff.n;
	let rows = Rows {
		revision: diff.body.rows.revision + 1,
		shape: diff.body.rows.shape + 1,
		..Rows::default()
	};
	diff.body = Body { rows, ..Body::default() };
	ui.set_uniform_items(n.space, ItemSelection::Widget, 0, 0.0);
	let _ = ui.take_state::<ScrollData>(n.scroll);
	minimap::clear(ui, diff);
	fill(app, id);
	state(app, id, None);
	cols(app, id);
}

/// What the surface's own controls ask, beside its rows' ([`rows::Action`]).
#[derive(Clone, Debug)]
enum RowsAction {
	/// Open the binary card in the default application.
	OpenFile,
	/// Open the saved comment's action menu under `anchor`.
	NoteMenu { comment: u64, anchor: NodeId },
}

fn note_menu(app: &mut Tern, id: u64, comment: u64, anchor: NodeId) {
	if !app.ui.contains(anchor) {
		return;
	}
	let run = |action: fn(&mut Tern, u64, u64)| {
		move |doc: &mut Document| crate::view::defer(doc, move |app| action(app, id, comment))
	};
	menus::toggle_below(app, anchor, vec![
		MenuItem::new(tr!("git.diff_body.ask_an_agent_about_it"))
			.lead(Icon::Sparkle)
			.on_click(run(comments::ask_comment)),
		MenuItem::new(tr!("git.diff_body.edit_comment"))
			.lead(Icon::Pen)
			.on_click(run(comments::edit)),
		MenuItem::separator(),
		MenuItem::new(tr!("git.diff_body.delete_comment"))
			.lead(Icon::Trash)
			.danger()
			.on_click(run(comments::delete)),
	]);
}

/// What block `id`'s open file's body shows.
fn show(app: &Tern, id: u64) -> Option<Show> {
	let open = super::open(app, id)?;
	if let Some(error) = &open.error {
		return Some(Show::Error(error.clone()));
	}
	// The phone has no column bar to say the changes are still loading, and
	// a provisional file there reads as one without changes: it keeps the
	// skeleton until the diff arrives.
	let phone = crate::view::phone::on(app);
	let pending = || {
		if phone {
			Show::Loading
		} else {
			streaming(open)
		}
	};
	let of_doc = |doc: &Arc<DiffDoc>| {
		if doc.assets.is_some() {
			Show::Assets(Arc::clone(doc))
		} else if doc.binary {
			Show::Binary
		} else if doc.rows.is_empty() {
			Show::Empty(
				tr!("git.diff_body.no_textual_changes"),
				tr!("git.diff_body.only_the_file_mode_or_metadata"),
			)
		} else {
			Show::Diff(Arc::clone(doc))
		}
	};
	Some(match open.mode {
		OpenMode::Diff => open.diff().map_or_else(pending, of_doc),
		OpenMode::File => open.file.as_ref().map_or(Show::Loading, |f| {
			if f.binary {
				Show::Binary
			} else if f.text.is_empty() {
				Show::Empty(
					tr!("git.diff_body.empty_file"),
					tr!("git.diff_body.this_revision_of_the_file_has"),
				)
			} else {
				Show::File(Rc::clone(f))
			}
		}),
		OpenMode::History => match (&open.history, &open.picked) {
			(Some(h), _) if h.is_empty() => Show::Empty(
				tr!("git.diff_body.no_history"),
				tr!("git.diff_body.no_commit_touches_this_file_yet"),
			),
			(Some(_), Some(commit)) => open
				.doc
				.as_ref()
				.filter(|d| {
					d.request.path == open.request.path
						&& d.request.scope == Scope::Commit(commit.clone())
				})
				.map_or_else(pending, of_doc),
			_ => Show::Loading,
		},
	})
}

/// While the open diff streams in: its new side so far (provisional file
/// view), else the skeleton (nothing yet, or binary / oversized content).
const fn streaming(open: &Open) -> Show {
	match &open.sides {
		Some(s) if !s.doc && !s.progress.binary && !s.progress.too_large && !s.new.is_empty() => {
			Show::Stream(s.key())
		},
		_ => Show::Loading,
	}
}

/// Block `id`'s open diff's whole sides (old, new) and the unchanged regions
/// they give `doc`: once they finished streaming for it and read as its
/// lines do.
fn whole_sides(app: &Tern, id: u64, doc: &DiffDoc) -> Option<([Lines; 2], Vec<Region>)> {
	let s = super::open(app, id)?.sides.as_ref()?;
	let p = s.progress;
	if !s.doc || !p.done() || p.binary || p.too_large {
		return None;
	}
	if !model::agrees(doc, |i| s.old.get(i), |i| s.new.get(i)) {
		tracing::debug!(path = %doc.request.path, "diff sides differ from the diff: no context to expand");
		return None;
	}
	let len = |lines: &Lines| u32::try_from(lines.len()).unwrap_or(u32::MAX);
	let regions = model::regions(doc, len(&s.old), len(&s.new));
	Some(([s.old.clone(), s.new.clone()], regions))
}

/// Whether block `id`'s body last showed decided content: not the loading
/// skeleton nor a diff still streaming in.
pub fn decided(app: &Tern, id: u64) -> bool {
	surface(app, id)
		.and_then(|d| d.body.source.as_ref())
		.is_some_and(|s| !matches!(s, Show::Loading | Show::Stream(_)))
}

/// Rebuilds block `id`'s rows when their content changed, then applies a
/// pending seek and fills the viewport.
pub fn sync(app: &mut Tern, id: u64) {
	let Some(show) = show(app, id) else {
		return;
	};
	let Some(open) = super::open(app, id) else {
		return;
	};
	let Some(diff) = surface(app, id) else {
		return;
	};
	let b = &diff.body;
	let n = diff.n;
	let changed_file = b
		.fold
		.owner
		.as_ref()
		.is_none_or(|(path, scope)| *path != open.request.path || *scope != open.request.scope);
	let content_changed = b.source.as_ref().is_none_or(|old| !old.same_source(&show));
	let is_diff = matches!(show, Show::Diff(_));
	let split_rows = is_diff && diff::splits(app);
	let wrap = is_diff && diff::wraps(app);
	let annotations = is_diff.then(|| annotations(app, id)).flatten();
	let width = (wrap || annotations.is_some()).then(|| wrap_width(app.ui.client_size(n.scroll)));
	let size = font(app);
	let pick = picks(open, crate::view::phone::on(app));
	let rebuilt = content_changed
		|| changed_file
		|| b.fold.changed
		|| b.rows.split != split_rows
		|| b.annotations != annotations
		|| b.width != width
		|| (b.rows.cols > 0) != wrap
		|| b.rows.cw != f32::from(size) * ADVANCE;
	if changed_file {
		let owner = (open.request.path.clone(), open.request.scope.clone());
		if let Some(diff) = surface_mut(app, id) {
			diff.body.fold = Fold { owner: Some(owner), ..Fold::default() };
			diff.body.rows.reveal.clear();
		}
	}
	if rebuilt {
		rebuild(app, id, &show, content_changed, width, annotations);
	}
	if let Show::Stream(_) = show {
		grow(app, id);
	}
	update_scroll(app, id, pick, content_changed);
	highlight(app, id, &show, content_changed);
	super::rendered::sync(app, id, matches!(show, Show::Diff(_)));
	if let Show::File(file) = &show {
		if rebuilt {
			// Release the old demand even if the scroller is now hidden.
			fill(app, id);
			editor::remark(app, id);
		}
		editor::show_file(app, id, file);
		// The code view keeps its own place.
		if let Some(open) = git::repo_mut(app, id).and_then(|r| r.open.as_mut()) {
			open.seek = None;
		}
		return;
	}
	if editor::shown(app, id) {
		editor::hide(app, id);
	}
	seek(app, id);
	land_now(app, id);
	fill(app, id);
	minimap::marks(app, id);
}

/// Comments are repository data and may change in a sibling review. Hash
/// the borrowed file subset, never a copy of the comment texts.
fn annotations(app: &Tern, id: u64) -> Option<u64> {
	if !git::review::is(app, id) {
		return None;
	}
	let view = git::view(app, id)?;
	let notes = app.session.reviews.get(&view.root)?;
	let source = git::review::notes_source(app, id);
	let path = &super::open(app, id)?.request.path;
	let mut comments = notes
		.on(&source, path)
		.filter(|c| c.lines.is_some())
		.peekable();
	comments.peek()?;
	let mut h = stencil_hash::hasher();
	for comment in comments {
		comment.hash(&mut h);
	}
	Some(h.finish())
}

/// File comments live above the body: a binary diff has no visual rows.
pub(super) fn file_notes(app: &mut Tern, id: u64) {
	let source = git::review::is(app, id).then(|| git::review::notes_source(app, id));
	let Tern { ui, stage, session, .. } = app;
	let Some(view) = stage.registered_mut::<git::GitView>(id) else {
		return;
	};
	let slot = super::child(ui, view.diff.n.root, "kd-file-notes");
	let notes = source.as_ref().and_then(|source| {
		let open = session.repos.get(&view.root)?.open.as_ref()?;
		let notes = session.reviews.get(&view.root)?;
		(open.mode == OpenMode::Diff).then(|| notes.on(source, &open.request.path))
	});
	let comments = notes.into_iter().flatten().filter(|c| c.lines.is_none());
	ui!(patch ui, slot =>
		<div class="kd-file-notes">
			for (comment, c) in comments.map(|c| (c.id, c)), key = comment {
				<div class="kd-file-note">
					<div class="kd-nh">
						<i:message class="kd-ni"/>
						<span class="kd-nw">{tr!("git.diff_sheets.whole_file")}</span>
						<span class="kd-nd">{fmt::short_date(c.at, fmt::now())}</span>
						<button class="icon-btn kd-nb" type="button" aria-haspopup="menu"
							aria-label={tr!("git.toolbar.more_actions")}
							title={tr!("git.toolbar.more_actions")}
							on:click={move |doc: &mut Document, ev: &mut Event| {
								doc.emit(ev.current, RowsAction::NoteMenu { comment, anchor: ev.current });
							}}><i:more/></button>
					</div>
					<div class="kd-file-text">{c.text.as_str()}</div>
				</div>
			}
		</div>
	);
}

/// The file and side block `id` has open.
fn owner(app: &Tern, id: u64) -> Option<Owner> {
	super::open(app, id).map(|o| (o.request.path.clone(), o.request.scope.clone()))
}

/// Lands block `id`'s line cursor at `land` once the open file's diff
/// shows (now, when it does): the review's way into a file, and to a
/// change in it.
pub fn land(app: &mut Tern, id: u64, land: Land) {
	let Some(owner) = owner(app, id) else {
		return;
	};
	if let Some(diff) = surface_mut(app, id) {
		diff.body.land = Some((owner, land));
	}
}

/// Whether a landing waits for block `id`'s open file.
pub fn landing(app: &Tern, id: u64) -> bool {
	let owner = owner(app, id);
	surface(app, id)
		.and_then(|d| d.body.land.as_ref())
		.is_some_and(|(o, _)| Some(o) == owner.as_ref())
}

/// Applies block `id`'s pending landing once the diff it waits for shows
/// (one for a file no longer open is dropped): the cursor goes to its row
/// and the rows scroll to it; a change becomes the current hunk.
fn land_now(app: &mut Tern, id: u64) {
	let owner = owner(app, id);
	let Some(b) = surface_mut(app, id).map(|d| &mut d.body) else {
		return;
	};
	let Some((who, land)) = b.land.clone() else {
		return;
	};
	if Some(&who) != owner.as_ref() {
		b.land = None;
		return;
	}
	let Some(hunks) = b
		.doc_ref()
		.filter(|d| d.request.path == who.0 && d.request.scope == who.1)
		.map(|d| d.hunks.len())
	else {
		return;
	};
	b.land = None;
	let len = b.rows.layout.len();
	if len == 0 {
		b.cursor = None;
		return;
	}
	let change = match land {
		Land::Change(h) => Some(h.min(hunks.saturating_sub(1))),
		Land::LastChange => Some(hunks.saturating_sub(1)),
		Land::Top | Land::Bottom => None,
	};
	let header = change.and_then(|h| {
		b.rows
			.layout
			.vis
			.iter()
			.position(|v| matches!(v, Vis::Hunk { hunk, .. } if *hunk == h))
	});
	let vis = match (land, header) {
		(Land::Bottom, _) => len - 1,
		(_, Some(header)) => first_change(b, header),
		_ => 0,
	};
	b.cursor = Some(Cursor { owner: who, vis });
	if let (Some(h), Some(_)) = (change, header)
		&& let Some(open) = git::repo_mut(app, id).and_then(|r| r.open.as_mut())
	{
		open.hunk = h;
	}
	match (land, header) {
		(Land::Top, _) => {
			if let Some(scroll) = surface(app, id).map(|d| d.n.scroll) {
				app.ui.scroll_to(scroll, 0.0, 0.0, ScrollBehavior::Instant);
			}
		},
		(_, Some(header)) => scroll_to_vis(app, id, header),
		_ => reveal(app, id, vis),
	}
}

/// The first changed row of the hunk whose header is visual row `header`
/// (the header itself when it shows none).
fn first_change(b: &Body, header: usize) -> usize {
	let Some(doc) = b.doc_ref() else {
		return header;
	};
	b.rows.layout.vis[header + 1..]
		.iter()
		.take_while(|v| !matches!(v, Vis::Hunk { .. }))
		.position(|v| v.row().is_some_and(|r| model::is_change(doc.rows[r].kind)))
		.map_or(header, |at| header + 1 + at)
}

/// Moves block `id`'s line cursor `delta` rows, keeping it in view; one
/// not on the open file starts on the first row in view instead. The hunk
/// it enters becomes the current one.
pub fn move_cursor(app: &mut Tern, id: u64, delta: isize) -> Step {
	let Some(owner) = owner(app, id) else {
		return Step::Waiting;
	};
	if !decided(app, id) {
		return Step::Waiting;
	}
	let Some(diff) = surface(app, id) else {
		return Step::Waiting;
	};
	let (scroll, b) = (diff.n.scroll, &diff.body);
	let len = b.rows.layout.len();
	if b.doc_ref().is_none() || len == 0 {
		return Step::Off;
	}
	let at = b
		.cursor
		.as_ref()
		.filter(|c| c.owner == owner)
		.map(|c| c.vis.min(len - 1));
	let vis = match at {
		Some(at) => match at.checked_add_signed(delta).filter(|&to| to < len) {
			Some(to) => to,
			None => return Step::Off,
		},
		None if b.rows.rh > 0.0 => {
			let top = app.ui.node(scroll).scroll[1] / b.rows.rh;
			#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a row index")]
			let row = top.max(0.0).ceil() as usize;
			row.min(len - 1)
		},
		None => 0,
	};
	let hunk = b.rows.layout.vis[..=vis]
		.iter()
		.rev()
		.find_map(|v| match v {
			Vis::Hunk { hunk, .. } => Some(*hunk),
			_ => None,
		});
	if let Some(diff) = surface_mut(app, id) {
		diff.body.cursor = Some(Cursor { owner, vis });
	}
	if let Some(h) = hunk
		&& let Some(open) = git::repo_mut(app, id).and_then(|r| r.open.as_mut())
	{
		open.hunk = h;
	}
	reveal(app, id, vis);
	Step::Moved
}

/// The hunk block `id`'s line cursor is in or past (`Some(None)`: above
/// the first); `None` without a cursor on the open file.
pub fn cursor_hunk(app: &Tern, id: u64) -> Option<Option<usize>> {
	let owner = owner(app, id)?;
	let b = &surface(app, id)?.body;
	let at = b.cursor.as_ref().filter(|c| c.owner == owner)?.vis;
	let vis = b.rows.layout.vis.get(..=at)?;
	Some(vis.iter().rev().find_map(|v| match v {
		Vis::Hunk { hunk, .. } => Some(*hunk),
		_ => None,
	}))
}

/// Scrolls block `id`'s rows the least that shows visual row `vis` with a
/// few rows around it.
fn reveal(app: &mut Tern, id: u64, vis: usize) {
	let Some(diff) = surface(app, id) else {
		return;
	};
	let (scroll, rh) = (diff.n.scroll, diff.body.rows.rh);
	app.ui.after_layout(scroll, move |doc| {
		if !doc.contains(scroll) || rh <= 0.0 {
			return;
		}
		let h = doc.rect_now(scroll).raw().h;
		let top = doc.node(scroll).scroll[1];
		let y = vis as f32 * rh;
		let margin = (rh * 3.0).min(h / 3.0);
		let to = if y < top + margin {
			(y - margin).max(0.0)
		} else if y + rh > top + h - margin {
			y + rh - h + margin
		} else {
			return;
		};
		doc.scroll_to(scroll, 0.0, to, ScrollBehavior::Instant);
	});
}

/// Pulls newly highlighted batches of block `id` and re-renders the rows
/// they light.
pub fn poll(app: &mut Tern, id: u64) {
	let landed = surface_mut(app, id)
		.and_then(|d| d.body.rows.hl.as_mut())
		.is_some_and(|h| h.job.sync());
	if landed {
		fill(app, id);
	}
}

/// Whether every row of block `id` in view has its syntax spans (or will
/// get none); `None` while no row shows.
pub fn lit(app: &Tern, id: u64) -> Option<bool> {
	let diff = surface(app, id)?;
	let space = diff.n.space;
	let band = app.ui.item_band(space, app.ui.mounted_items(space));
	let mut rows = band.indices().peekable();
	rows.peek()?;
	Some(rows.all(|i| {
		diff
			.body
			.rows
			.layout
			.vis
			.get(i)
			.is_some_and(|&v| diff.body.rows.lit(v) == (true, true))
	}))
}

/// Block `id`'s streaming diff gained lines: extends the provisional file
/// view.
fn grow(app: &mut Tern, id: u64) {
	let Tern { ui, stage, session, .. } = app;
	let Some(view) = stage.registered_mut::<git::GitView>(id) else {
		return;
	};
	let Some(new) = session
		.repos
		.get(&view.root)
		.and_then(|r| r.open.as_ref()?.sides.as_ref())
		.map(|s| &s.new)
	else {
		return;
	};
	let n = view.diff.n;
	let b = &mut view.diff.body;
	let Some(shown) = b.rows.stream.as_mut() else {
		return;
	};
	if new.len() <= shown.len() {
		return;
	}
	let wide = new.chunks()[shown.chunks().len()..]
		.iter()
		.flat_map(|chunk| chunk.iter())
		.map(String::len)
		.fold(b.rows.wide, usize::max);
	b.rows.wide = wide;
	b.rows
		.layout
		.vis
		.extend((shown.len()..new.len()).map(|line| Vis::File { line }));
	shown.clone_from(new);
	ui.style(n.root).var("--kd-gw", Length::Px(b.rows.gutter()));
	ui.set_uniform_items(n.space, ItemSelection::Widget, b.rows.layout.len(), b.rows.rh);
	cols(app, id);
	minimap::rebuild(app, id);
}

/// Starts (or keeps) the highlight job for what `show` shows in block `id`
/// and feeds it the streamed lines it lacks. A diff aligned from the
/// streamed sides keeps the job that highlighted them while streaming, so
/// its rows light up with whole-file context and without starting over.
fn highlight(app: &mut Tern, id: u64, show: &Show, content_changed: bool) {
	let Some(open) = super::open(app, id) else {
		return;
	};
	let sides = open.sides.as_ref().map(|s| (s.key(), s.doc));
	let Some(rows) = surface(app, id).map(|d| &d.body.rows) else {
		return;
	};
	let current = rows.hl.as_ref().map(|h| h.source);
	let want = if content_changed || current.is_none() {
		match show {
			Show::Stream(stream) => Some(HlSource::Sides(*stream)),
			Show::Diff(_) => Some(match sides {
				Some((stream, true)) => HlSource::Sides(stream),
				_ => HlSource::Hunks(rows.revision),
			}),
			_ => None,
		}
	} else {
		current
	};
	let Some(want) = want else {
		if let Some(diff) = surface_mut(app, id) {
			diff.body.rows.hl = None;
		}
		return;
	};
	if current != Some(want) {
		let wake = Wake::Later(app.session.repos.waker().clone());
		let mut hl = Hl::start(&open.request.path, want, wake);
		if let (HlSource::Hunks(_), Show::Diff(doc)) = (want, show) {
			hl.feed_hunks(doc);
		}
		if let Some(diff) = surface_mut(app, id) {
			diff.body.rows.hl = Some(hl);
		}
	}
	if let HlSource::Sides(stream) = want
		&& let Some(view) = app.stage.registered_mut::<git::GitView>(id)
		&& let Some(sides) = app
			.session
			.repos
			.get(&view.root)
			.and_then(|r| r.open.as_ref()?.sides.as_ref())
			.filter(|s| s.key() == stream)
		&& let Some(hl) = view.diff.body.rows.hl.as_mut()
	{
		hl.feed_sides(&sides.old, &sides.new);
	}
}

/// Recompute geometry on a new document, fold edit or measurement. Search,
/// cursor and pick changes never invalidate this potentially large layout.
fn rebuild(
	app: &mut Tern,
	id: u64,
	show: &Show,
	content_changed: bool,
	width: Option<u32>,
	annotations: Option<u64>,
) {
	let _span = tracing::trace_span!("diff_layout", id).entered();
	let context = match show {
		Show::Diff(doc) if content_changed => whole_sides(app, id, doc),
		_ => None,
	};
	if content_changed
		&& surface(app, id).is_some_and(|d| matches!(d.body.source, Some(Show::Assets(_))))
	{
		super::media::clear(app, id);
	}
	let font = f32::from(font(app));
	let split_rows = matches!(show, Show::Diff(_)) && diff::splits(app);
	let wrap = width.filter(|_| diff::wraps(app));
	let source = annotations.map(|_| git::review::notes_source(app, id));
	let Tern { ui, stage, session, .. } = app;
	let Some(view) = stage.registered_mut::<git::GitView>(id) else {
		return;
	};
	let n = view.diff.n;
	let b = &mut view.diff.body;
	let split_changed = b.rows.split != split_rows;
	b.rows.set_font(font);
	b.width = width;
	b.annotations = annotations;
	b.rows.split = split_rows;
	b.fold.changed = false;
	if content_changed {
		b.rows.revision += 1;
		b.source = Some(show.clone());
		b.rows.doc = match show {
			Show::Diff(doc) => Some(Arc::clone(doc)),
			_ => None,
		};
		b.drag = None;
		(b.rows.sides, b.rows.regions) =
			context.map_or_default(|(sides, regions)| (Some(sides), regions));
		b.rows.stream = None;
		b.rows.wide = 0;
		b.rows.layout = Layout::default();
		if let Show::Stream(_) = show
			&& let Some(lines) = session
				.repos
				.get(&view.root)
				.and_then(|r| r.open.as_ref()?.sides.as_ref())
				.map(|s| &s.new)
		{
			b.rows.layout = layout::file(lines.len());
			b.rows.wide = lines
				.chunks()
				.iter()
				.flat_map(|chunk| chunk.iter())
				.map(String::len)
				.max()
				.unwrap_or_default();
			b.rows.stream = Some(lines.clone());
		}
	}
	b.rows.shape(wrap);
	b.notes.clear();
	if let Show::Diff(doc) = show {
		if let (Some(source), Some(notes), Some(width)) =
			(source, session.reviews.get(&view.root), width)
		{
			place_notes(b, doc, notes.on(&source, &doc.request.path), width);
		}
	}
	let rows = b.rows.layout.len();
	ui.style(n.root)
		.var("--kd-fs", Length::Px(font))
		.var("--kd-rh", Length::Px(b.rows.rh))
		.var("--kd-gw", Length::Px(b.rows.gutter()));
	ui.set_uniform_items(n.space, ItemSelection::Widget, rows, b.rows.rh);
	let text = matches!(show, Show::Diff(_) | Show::File(_) | Show::Stream(_));
	let view = n.view(ui);
	ui.toggle_class(view, "st", !text);
	ui.toggle_class(view, "split", split_rows);
	ui.toggle_class(view, "file", matches!(show, Show::File(_) | Show::Stream(_)));
	ui.toggle_class(view, "whole", matches!(show, Show::File(_)));
	// The whole file shows the code view's own rail.
	ui.toggle_class(n.body(ui), "nomini", !text || matches!(show, Show::File(_)));
	if content_changed {
		state(app, id, Some(show));
	}
	if content_changed || split_changed {
		cols(app, id);
	}
	minimap::rebuild(app, id);
}

fn update_scroll(app: &mut Tern, id: u64, pick: bool, reset: bool) {
	let Some((ui, diff)) = split(app, id) else {
		return;
	};
	let n = diff.n;
	let rows = &diff.body.rows;
	let kx = if reset || rows.cols > 0 {
		0.0
	} else {
		ui.state::<ScrollData>(n.scroll).map_or_default(|s| s.kx)
	};
	ui.toggle_class(n.root, "wip", pick);
	ui.set_state(n.scroll, ScrollData {
		pick,
		wrapped: rows.cols > 0,
		wide: rows.wide,
		cw: rows.cw,
		pad: rows.pad,
		kx,
	});
}

/// The width (px) rows wrap to in a scroller of `size`.
#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a clamped px width")]
const fn wrap_width(size: Size) -> u32 {
	size.w.max(0.0).round() as u32
}

/// Puts `comments` under their lines ([`Vis::Note`] rows, [`NoteRow`]):
/// each under the last row showing a line up to the one it ends on now
/// ([`Target::locate`]; a folded gap holding it, when hidden), its text
/// wrapped to the available width.
fn place_notes<'a>(
	b: &mut Body,
	doc: &DiffDoc,
	comments: impl Iterator<Item = &'a Comment>,
	width: u32,
) {
	let known = model::known_lines(doc);
	let cols = note_cols(b, width, b.rows.split);
	let mut inserts = Vec::new();
	for c in comments {
		let Some(lines) = &c.lines else { continue };
		let now = lines.locate(|no| side_text(b.rows.sides.as_ref(), &known, lines.side, no));
		let (start, end) = now.unwrap_or((lines.start, lines.end));
		let after = model::row_of(doc, &b.rows.layout, lines.side, end);
		let text = model::wrap_note(&c.text, cols);
		let rows = u32::try_from(text.len() + 1).unwrap_or(u32::MAX);
		inserts.push(layout::Insert { after, note: b.notes.len(), rows });
		b.notes.push(NoteRow {
			id: c.id,
			lines: (start, end),
			text,
			at: c.at,
			outdated: now.is_none(),
		});
	}
	inserts.sort_by_key(|i| i.after);
	(b.rows.layout, b.rows.seg) = layout::annotate(&b.rows.layout, &b.rows.seg, &inserts);
}

/// The text of line `no` on `side`: from the whole `sides` once they
/// streamed in, else the diff's own lines (`known`, [`model::known_lines`]).
fn side_text<'a>(
	sides: Option<&'a [Lines; 2]>,
	known: &[BTreeMap<u32, &'a str>; 2],
	side: reviews::Side,
	no: u32,
) -> Option<&'a str> {
	let new = usize::from(side == reviews::Side::New);
	match sides {
		Some(sides) => sides[new].get((no as usize).checked_sub(1)?),
		None => known[new].get(&no).copied(),
	}
}

/// Characters per row of a comment's text in rows `width` px wide: its
/// card starts past the gutters and pads its text.
#[expect(
	clippy::cast_precision_loss,
	clippy::cast_possible_truncation,
	clippy::cast_sign_loss,
	reason = "px widths and a clamped column count"
)]
fn note_cols(b: &Body, width: u32, split: bool) -> usize {
	let gw = (b.rows.digits() as f32).mul_add(b.rows.cw, 14.0 * b.rows.pad);
	let gutters = if split { gw } else { gw * 2.0 };
	let left = 20.0f32.mul_add(b.rows.pad, gutters);
	let text = 40.0f32.mul_add(-b.rows.pad, width as f32 - left);
	(text / b.rows.cw.max(1.0)).floor().max(16.0) as usize
}

/// Block `id`'s loading skeleton, or the binary / error / empty card, or a
/// media change's sides.
fn state(app: &mut Tern, id: u64, show: Option<&Show>) {
	let Some(diff) = surface(app, id) else {
		return;
	};
	let n = diff.n;
	let revision = diff.body.rows.revision;
	let open_here = matches!(show, Some(Show::Binary))
		&& Origin::block(app, id).as_ref().is_some_and(menus::here);
	let mut media_host = None;
	let state = super::child(&app.ui, n.view(&app.ui), "kd-state");
	ui!(patch &mut app.ui, state =>
		<div>
		match show {
			Some(Show::Assets(_)) => {
				for _ in [()], key = revision {
					<div ref={&mut media_host} class="kd-media"/>
				}
			},
			Some(Show::Loading) => {
				<div class="kd-skel" aria-label={tr!("git.diff_body.loading")}>
					for (i, w) in
						[62.0, 38.0, 74.0, 55.0, 0.0, 46.0, 68.0, 30.0, 58.0, 0.0, 71.0, 44.0, 36.0, 63.0, 52.0]
							.into_iter()
							.enumerate(),
						key = i
					{
						<div class="kd-sk-r" style:animation-delay={Duration::from_millis(i as u64 * 40)}>
							<span class="g"/>
							<span class="b" style:width={Length::Percent(w)}/>
						</div>
					}
				</div>
			},
			Some(Show::Error(message)) => {
				<div class="kd-card err">
					<span class="kd-card-ic"><i:warn/></span>
					<div class="kd-card-t">{tr!("git.diff_body.couldn_t_load_this_file")}</div>
					<pre class="kd-card-m">{message}</pre>
				</div>
			},
			Some(Show::Binary) => {
				<div class="kd-card">
					<span class="kd-card-ic"><i:box/></span>
					<div class="kd-card-t">{tr!("git.diff_body.binary_file")}</div>
					<div class="kd-card-s">{tr!("git.diff_body.there_is_no_text_to_compare")}</div>
					if open_here {
						<button class="btn sm" on:click={RowsAction::OpenFile}>
							<i:open/>{tr!("git.diff_body.open_file")}
						</button>
					}
				</div>
			},
			Some(Show::Empty(title, hint)) => {
				<div class="kd-card">
					<span class="kd-card-ic"><i:check/></span>
					<div class="kd-card-t">{title.as_ref()}</div>
					<div class="kd-card-s">{hint.as_ref()}</div>
				</div>
			},
			_ => {},
		}
		</div>
	);
	if let (Some(Show::Assets(doc)), Some(host)) = (show, media_host)
		&& let Some(assets) = &doc.assets
	{
		let labels = (side_label(&doc.old_label), side_label(&doc.new_label));
		super::media::mount(app, id, host, assets, labels);
	}
}

/// Block `id`'s column header: old / new labels, or the file's revision.
fn cols(app: &mut Tern, id: u64) {
	let counts = editor::counts(app, id);
	let Some((ui, diff)) = split(app, id) else {
		return;
	};
	let Body { rows, source, .. } = &diff.body;
	let lines = rows.stream.as_ref().map_or_default(Lines::len);
	let cols = super::child(ui, diff.n.view(ui), "kd-cols");
	ui!(patch ui, cols =>
		<div>
		match source.as_ref() {
			Some(Show::Diff(doc)) if rows.split => {
				<div class="kd-w">
					<div class="kd-col o">
						<span class="pm">"−"</span>
						<span class="lb">{side_label(&doc.old_label)}</span>
						<span class="ct">{tr!("git.diff_body.count_plural_one_deletion_other_deletions", count = doc.dels as usize)}</span>
					</div>
					<div class="kd-col n">
						<span class="pm">"+"</span>
						<span class="lb">{side_label(&doc.new_label)}</span>
						<span class="ct">{tr!("git.diff_body.count_plural_one_addition_other_additions", count = doc.adds as usize)}</span>
					</div>
				</div>
			},
			Some(Show::Diff(doc)) => {
				<div class="kd-col u">
					<span class="lb o">{side_label(&doc.old_label)}</span>
					<i:chev-r/>
					<span class="lb n">{side_label(&doc.new_label)}</span>
					<span class="spacer"/>
					<span class="ct">{format!(
						"{} · {}",
						tr!("git.diff_body.count_plural_one_change_other_changes", count = doc.hunks.len()),
						tr!("git.diff_body.count_plural_one_row_other_rows", count = doc.rows.len())
					)}</span>
				</div>
			},
			Some(Show::File(file)) => {
				<div class="kd-col u">
					<span class="lb">{rev_label(file)}</span>
					<span class="spacer"/>
					<span class="ct">
						if let Some((lines, changes)) = counts {
							{tr!("git.diff_body.count_plural_one_line_other_lines", count = lines)}
							if changes > 0 {
								<span class="chg">{format!(
									" · {}",
									tr!("git.diff_body.count_plural_one_change_other_changes", count = changes)
								)}</span>
							}
						}
					</span>
				</div>
			},
			Some(Show::Stream(_)) => {
				<div class="kd-col u">
					<span class="lb">{tr!("git.diff_body.loading_changes")}</span>
					<span class="spacer"/>
					<span class="ct">{tr!("git.diff_body.count_plural_one_line_other_lines", count = lines)}</span>
				</div>
			},
			_ => {},
		}
		</div>
	);
}

/// The revision label of a whole-file header.
fn rev_label(file: &FileDoc) -> String {
	match &file.rev {
		Rev::Worktree => tr!("git.diff_body.working_tree").into_owned(),
		Rev::Index => tr!("git.diff_body.index").into_owned(),
		Rev::Commit(commit) => tr!("git.diff_body.at_value", value = short(commit)),
	}
}

/// A friendly name for a diff side label.
fn side_label(label: &str) -> String {
	match label {
		"index" => tr!("git.diff_body.index").into_owned(),
		"worktree" | "working tree" => tr!("git.diff_body.working_tree").into_owned(),
		"HEAD" => String::from("HEAD"),
		"/dev/null" => tr!("git.diff_body.nothing").into_owned(),
		other if other.len() >= 7 && other.bytes().all(|b| b.is_ascii_hexdigit()) => {
			short(other).to_owned()
		},
		other => other.to_owned(),
	}
}

/// Scrolls block `id` to the row the repository asked for, once the
/// content shows.
fn seek(app: &mut Tern, id: u64) {
	let Some(b) = surface(app, id).map(|d| &d.body) else {
		return;
	};
	// A provisional stream keeps the seek for the diff that follows.
	if b.rows.layout.is_empty() || b.rows.stream.is_some() {
		return;
	}
	let Some(row) = git::repo_mut(app, id)
		.and_then(|r| r.open.as_mut())
		.and_then(|o| o.seek.take())
	else {
		return;
	};
	let Some(b) = surface(app, id).map(|d| &d.body) else {
		return;
	};
	let vis = if b.doc_ref().is_some() {
		b.rows.layout.at(row)
	} else {
		0
	};
	scroll_to_vis(app, id, vis);
}

/// Shows block `id`'s whole file's line and change counts in the column
/// header. The counts land as the file's highlight progresses, so the cell's
/// text and change span are patched under the surviving nodes rather than
/// cleared and rebuilt each time.
pub fn file_counts(app: &mut Tern, id: u64) {
	if surface(app, id).is_some_and(|d| matches!(d.body.source, Some(Show::File(_)))) {
		cols(app, id);
	}
}

/// Scrolls block `id`'s visual row `vis` to a third of the viewport (the
/// top for the first rows), smoothly when near.
pub fn scroll_to_vis(app: &mut Tern, id: u64, vis: usize) {
	let Some(diff) = surface(app, id) else {
		return;
	};
	let (scroll, rh) = (diff.n.scroll, diff.body.rows.rh);
	app.ui.after_layout(scroll, move |doc| {
		if !doc.contains(scroll) || rh <= 0.0 {
			return;
		}
		let h = doc.rect_now(scroll).raw().h;
		let y = (vis as f32).mul_add(rh, -(h / 3.0)).max(0.0);
		let y = if vis < 4 { 0.0 } else { y };
		let top = doc.node(scroll).scroll[1];
		let behavior = if (y - top).abs() < h * 3.0 {
			ScrollBehavior::Smooth
		} else {
			ScrollBehavior::Instant
		};
		doc.scroll_to(scroll, 0.0, y, behavior);
	});
}

/// Block `id`'s scroller moved: moves the minimap's thumb.
pub fn scrolled(app: &mut Tern, id: u64) {
	if surface(app, id).is_none_or(|d| d.body.rows.rh <= 0.0) {
		return;
	}
	minimap::view(app, id);
	if crate::view::phone::on(app) {
		super::phone::sync_pin(app, id);
	}
}

/// A patchable working-tree diff picks lines. Elsewhere only the desktop
/// offers selection for Send Selection to Agent and Copy.
pub(super) fn picks(open: &Open, phone: bool) -> bool {
	open.mode == OpenMode::Diff
		&& match open.request.scope {
			Scope::Staged | Scope::Unstaged => open.doc.as_ref().is_none_or(|d| d.patchable),
			Scope::Commit(_) | Scope::Range { .. } | Scope::Compare { .. } => !phone,
		}
}

/// The diff rows of block `id` the document's text selection covers, each
/// with the sides it covers (a unified row its side, a split row the
/// halves); empty without a selection in its rows. Only the rows in view
/// hold text to select.
pub(super) fn selected(app: &Tern, id: u64) -> BTreeMap<usize, Picked> {
	let mut out = BTreeMap::new();
	let Some(diff) = surface(app, id) else {
		return out;
	};
	if diff.body.doc_ref().is_none() || app.ui.input().selection().is_none() {
		return out;
	}
	let space = diff.n.space;
	for idx in app
		.ui
		.item_band(space, app.ui.mounted_items(space))
		.indices()
	{
		let Some(slot) = app.ui.item_element(space, idx) else {
			continue;
		};
		let Some(runs) = app.ui.state::<Runs>(slot) else {
			continue;
		};
		let Some(&vis) = diff.body.rows.layout.vis.get(idx) else {
			continue;
		};
		let Some(row) = vis.row() else {
			continue;
		};
		let new = runs.new.is_some_and(|t| covered(&app.ui, t));
		let old = runs.old.is_some_and(|t| covered(&app.ui, t))
			|| (new && matches!(vis, Vis::Line { side: Side::Both, .. }));
		if old || new {
			let p: &mut Picked = out.entry(row).or_default();
			p.old |= old;
			p.new |= new;
		}
	}
	out
}

/// Whether the document selection covers any text under `node`.
fn covered(ui: &Document, node: NodeId) -> bool {
	ui.contains(node)
		&& (stencil_ui::input::selection_range(ui, node).is_some()
			|| ui.children(node).iter().any(|&child| covered(ui, child)))
}

/// The first hunk above the viewport (or the file's first), in the same
/// source revision as the mounted rows.
pub(super) fn top_hunk<'a>(ui: &Document, diff: &'a super::Diff) -> Option<(u64, &'a Hunk)> {
	let b = &diff.body;
	let doc = b.doc_ref()?;
	if b.rows.rh <= 0.0 || b.rows.layout.is_empty() || doc.hunks.is_empty() {
		return None;
	}
	let top = ui.node(diff.n.scroll).scroll[1];
	#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a row index")]
	let at = ((top / b.rows.rh).max(0.0) as usize).min(b.rows.layout.len() - 1);
	let hunk = doc
		.hunks
		.partition_point(|h| b.rows.layout.at(h.row) <= at)
		.saturating_sub(1);
	Some((b.rows.revision, doc.hunks.get(hunk)?))
}

/// Re-wraps block `id`'s rows when the scroller's width changed.
pub fn refit(app: &mut Tern, id: u64) {
	let Some(diff) = surface(app, id) else {
		return;
	};
	if diff
		.body
		.width
		.is_some_and(|w| w != wrap_width(app.ui.client_size(diff.n.scroll)))
	{
		sync(app, id);
	}
}

/// One binding pass borrows the open file and visits only rows requested
/// by the document (including held selection ends). The document releases
/// the other slots and owns their lifetime, including on an empty model.
fn fill(app: &mut Tern, id: u64) {
	let _span = tracing::trace_span!("diff_fill", id).entered();
	let review = git::review::is(app, id);
	let draft = comments::draft_lines(app, id);
	let Tern { ui, stage, session, .. } = app;
	let Some(view) = stage.registered::<git::GitView>(id) else {
		return;
	};
	let n = view.diff.n;
	let b = &view.diff.body;
	let open = session.repos.get(&view.root).and_then(|r| r.open.as_ref());
	let search = open.and_then(|o| o.search.as_ref());
	let cursor = b
		.cursor
		.as_ref()
		.filter(|c| open.is_some_and(|o| c.owner.0 == o.request.path && c.owner.1 == o.request.scope))
		.map(|c| c.vis);
	let scroll = ui
		.state::<ScrollData>(n.scroll)
		.copied()
		.unwrap_or_default();
	let mut pattern: Option<Rc<str>> = None;
	ui.bind_item_rows(n.space, |ui, idx, _, old| {
		let slot = old.unwrap_or_else(|| ui.create(Tag::Div));
		let vis = b.rows.layout.vis[idx];
		let row = vis.row();
		let change = row
			.zip(b.doc_ref())
			.is_some_and(|(r, doc)| model::is_change(doc.rows[r].kind));
		let picked = change && row.zip(open).is_some_and(|(r, o)| o.rows.contains(&r));
		let hit = row
			.zip(search)
			.filter(|(r, s)| s.hits.binary_search(r).is_ok());
		let current = hit.is_some_and(|(r, s)| s.hits.get(s.cur) == Some(&r))
			|| matches!(vis, Vis::Hunk { hunk, .. } if open.is_some_and(|o| o.hunk == hunk));
		let commenting = draft
			.zip(b.doc_ref())
			.is_some_and(|((side, start, end), doc)| model::on_lines(doc, vis, side, start, end));
		let seg = b.rows.seg.get(idx).copied().unwrap_or_default();
		let note = match vis {
			Vis::Note { note, .. } => Some(b.notes[note].id),
			_ => None,
		};
		let mut node = NodeId::default();
		ui!(patch ui, slot =>
			<div class="kd-slot">
				for _ in [()], key = (b.rows.revision, vis, seg, note, b.rows.split) {
					<div ref={&mut node} class="kd-r" class:wc={seg > 0}
						class:pickable={change} class:pk={picked} class:hit={hit.is_some()}
						class:cur={current} class:kc={cursor == Some(idx)} class:cm={commenting}/>
				}
			</div>
		);
		// Share the query only among actual hits in the demand. A change of
		// current hit, cursor or pick updates classes without touching text.
		let query = hit.map_or("", |(_, s)| s.query.as_str());
		let pattern =
			(!query.is_empty()).then(|| Rc::clone(pattern.get_or_insert_with(|| Rc::from(query))));
		let content = (b.rows.shape, b.rows.lit(vis), pattern, review, scroll.pick);
		ui.memo::<Rows, _>(node, content, |ui, node| {
			let look = Look { query, comments: review, stage: scroll.pick, kx: scroll.kx };
			b.rows.paint(ui, slot, node, idx, look);
			if let Vis::Note { note, line } = vis {
				note_row(ui, b, node, note, line);
			}
		});
		slot
	});
	scrolled(app, id);
}

/// Row `line` of comment `note` under its lines in review `id`: its
/// header (the lines, when, Ask agent, Edit and Delete), else a row of its
/// text.
fn note_row(ui: &mut Document, b: &Body, node: NodeId, note: usize, line: u32) {
	let Some(n) = b.notes.get(note) else {
		return;
	};
	ui.add_class(node, "nt");
	ui.toggle_class(node, "top", line == 0);
	ui.toggle_class(node, "end", line as usize == n.text.len());
	if line > 0 {
		let text = &n.text[line as usize - 1];
		ui!(patch ui, node =>
			<div>
				<span class="kd-w">
					<span class="kd-nl"/>
					<span class="kd-nc">
						<span class="kd-nt">{text}</span>
					</span>
				</span>
			</div>
		);
		return;
	}
	let (comment, outdated) = (n.id, n.outdated);
	let lines_lbl = Target::lines_label(n.lines.0, n.lines.1);
	let date_str = fmt::short_date(n.at, fmt::now());
	ui!(patch ui, node =>
		<div>
		<span class="kd-w">
			<span class="kd-nl"/>
			<span class="kd-nc">
				<span class="kd-nh">
					<i:message class="kd-ni"/>
					<span class="kd-nw">{lines_lbl}</span>
					if outdated {
						<span class="kd-no" title={tr!("git.diff_body.the_line_reads_otherwise_now")}>{tr!("git.diff_body.outdated")}</span>
					}
					<span class="kd-nd">{date_str}</span>
					<button class="icon-btn kd-nb" type="button" aria-haspopup="menu"
						aria-label={tr!("git.toolbar.more_actions")}
						title={tr!("git.toolbar.more_actions")}
						on:click={move |doc: &mut Document, ev: &mut Event| {
							doc.emit(ev.current, RowsAction::NoteMenu { comment, anchor: ev.current });
						}}><i:more/></button>
				</span>
			</span>
		</span>
		</div>
	);
}

// ---------------------------------------------------------------- input

/// The visual row of block `id` under viewport `y`.
fn row_at(app: &mut Tern, id: u64, y: f32) -> Option<usize> {
	let scroll = surface(app, id)?.n.scroll;
	let rect = app.ui.rect_now(scroll).raw();
	let top = app.ui.node(scroll).scroll[1];
	let b = &surface(app, id)?.body;
	if b.rows.rh <= 0.0 || b.rows.layout.is_empty() {
		return None;
	}
	let at = ((y - rect.y + top) / b.rows.rh).floor();
	(at >= 0.0).then(|| (at as usize).min(b.rows.layout.len() - 1))
}

/// The diff row of block `id` under viewport `y` and whether it is a
/// change.
fn diff_row_at(app: &mut Tern, id: u64, y: f32) -> Option<(usize, bool)> {
	let idx = row_at(app, id, y)?;
	let b = &surface(app, id)?.body;
	let row = b.rows.layout.vis[idx].row()?;
	let doc = b.doc_ref()?;
	Some((row, model::is_change(doc.rows[row].kind)))
}

/// A press in block `id`'s rows: gutter presses pick (and start a drag
/// pick), right-clicks open the rows menu, and a review line's comment
/// button opens its composer. The saved comment's menu handles its own click.
pub fn press(doc: &mut Document, id: u64, ev: &mut Event) {
	if doc.closest(ev.target, ".kd-nb").is_some() {
		return;
	}
	if ev.button == PointerButton::Primary && doc.closest(ev.target, ".kd-ca").is_some() {
		// Its typed click names the rendered side and row, not a later
		// interpretation of the original viewport coordinates.
		ev.prevent();
		ev.stop();
		return;
	}
	let primary = ev.button == PointerButton::Primary;
	let y = ev.y;
	let x = ev.x;
	let pick = doc.state::<ScrollData>(ev.current).is_some_and(|s| s.pick);
	if !pick {
		if primary {
			crate::view::defer(doc, move |app| follow_press(app, id, y));
		}
		return;
	}
	let context = ev.button == PointerButton::Secondary
		|| (primary && ev.mods.secondary && cfg!(target_os = "macos"));
	if context {
		let row_el = doc.closest(ev.target, ".kd-r");
		let on_pick = row_el.is_some_and(|r| doc.has_class(r, "pk") || doc.has_class(r, "pickable"));
		if on_pick {
			ev.stop();
			ev.prevent();
		}
		crate::view::defer(doc, move |app| {
			let Some((row, change)) = diff_row_at(app, id, y) else {
				return;
			};
			let picked = super::open(app, id).is_some_and(|o| o.rows.contains(&row));
			if !picked && change {
				git::with_repo(app, id, |repo, _| repo.pick_row(row, false, false));
				app.render();
			}
			if picked || change {
				menus::rows(app, id, x, y);
			}
		});
		return;
	}
	let on_gutter = primary && doc.closest(ev.target, ".kd-g,.kd-pm").is_some();
	if !on_gutter {
		if primary {
			crate::view::defer(doc, move |app| follow_press(app, id, y));
		}
		return;
	}
	ev.prevent();
	let extend = ev.mods.shift;
	let toggle = ev.mods.primary;
	let can_drag = !extend && !toggle && doc.closest(ev.target, ".kd-r.pickable").is_some();
	if can_drag {
		doc.set_pointer_capture(ev.current);
	}
	crate::view::defer(doc, move |app| {
		follow_press(app, id, y);
		let Some((row, change)) = diff_row_at(app, id, y) else {
			return;
		};
		if !change {
			return;
		}
		git::with_repo(app, id, |repo, _| repo.pick_row(row, extend, toggle));
		touch::haptic(app, Haptic::Selection);
		if !extend && !toggle {
			if let Some(diff) = surface_mut(app, id) {
				diff.body.drag = Some((row, row));
			}
		}
		app.render();
	});
}

/// The lines a comment in block `id` is on: with `at` (a line's comment
/// button: its visual row, and whether on a split row's old half) the
/// picked lines when its row is among them, else its own line; without,
/// the picked lines, else the line cursor's line. `None` while no diff
/// shows, or for rows without a line.
pub(super) fn comment_target(app: &Tern, id: u64, at: Option<(usize, bool)>) -> Option<Target> {
	let open = super::open(app, id)?;
	let b = &surface(app, id)?.body;
	let doc = b
		.doc_ref()
		.filter(|d| d.request.path == open.request.path && d.request.scope == open.request.scope)?;
	let picked = &open.rows;
	let (idx, old) = match at {
		Some((idx, old)) => {
			let row = b.rows.layout.vis.get(idx).copied().and_then(Vis::row);
			if row.is_some_and(|row| picked.contains(&row)) {
				return picked_target(doc, picked);
			}
			(idx, old)
		},
		None if !picked.is_empty() => return picked_target(doc, picked),
		None => {
			let owner = (open.request.path.clone(), open.request.scope.clone());
			(b.cursor.as_ref().filter(|c| c.owner == owner)?.vis, false)
		},
	};
	line_target(b, doc, *b.rows.layout.vis.get(idx)?, old)
}

/// The rows of the hunks of block `id`'s diff holding any of lines
/// `start..=end` on `side`, both sides of each: what an agent asked about
/// those lines reads. Empty for lines outside the hunks.
pub(super) fn hunk_rows(
	app: &Tern,
	id: u64,
	side: reviews::Side,
	start: u32,
	end: u32,
) -> BTreeMap<usize, Picked> {
	let mut out = BTreeMap::new();
	let Some(doc) = surface(app, id).and_then(|d| d.body.doc_ref()) else {
		return out;
	};
	let both = Picked { old: true, new: true };
	for hunk in &doc.hunks {
		let rows = model::hunk_rows(doc, hunk.row);
		let holds = rows.clone().any(|r| {
			let row = &doc.rows[r];
			let line = match side {
				reviews::Side::Old => row.old.as_ref(),
				reviews::Side::New => row.new.as_ref(),
			};
			line.is_some_and(|l| (start..=end).contains(&l.no))
		});
		if holds {
			out.extend(rows.map(|r| (r, both)));
		}
	}
	out
}

/// The lines diff rows `rows` of `doc` show: on the new side when any
/// shows one there, else on the old side.
fn picked_target(doc: &DiffDoc, rows: &BTreeSet<usize>) -> Option<Target> {
	// Diff rows are in line order on either side. Read the bounds rather
	// than collecting a second copy of a potentially file-sized selection.
	let on = |side: reviews::Side| {
		let mut lines = rows
			.iter()
			.filter_map(|&r| doc.rows.get(r))
			.filter_map(|r| match side {
				reviews::Side::New => r.new.as_ref(),
				reviews::Side::Old => r.old.as_ref(),
			});
		let first = lines.next()?;
		let last = lines.next_back().unwrap_or(first);
		Some(Target { side, start: first.no, end: last.no, quote: last.text.clone() })
	};
	on(reviews::Side::New).or_else(|| on(reviews::Side::Old))
}

/// The line visual row `vis` of `b` shows (a split row's old half's when
/// `old`, or when it has no new one).
fn line_target(b: &Body, doc: &DiffDoc, vis: Vis, old: bool) -> Option<Target> {
	let one =
		|side, line: &Line| Target { side, start: line.no, end: line.no, quote: line.text.clone() };
	match vis {
		Vis::Line { row, side } => {
			let r = doc.rows.get(row)?;
			if side == Side::Old {
				r.old.as_ref().map(|l| one(reviews::Side::Old, l))
			} else {
				r.new.as_ref().map(|l| one(reviews::Side::New, l))
			}
		},
		Vis::Pair { row } => {
			let r = doc.rows.get(row)?;
			match r.old.as_ref().filter(|_| old || r.new.is_none()) {
				Some(l) => Some(one(reviews::Side::Old, l)),
				None => r.new.as_ref().map(|l| one(reviews::Side::New, l)),
			}
		},
		Vis::Ctx { old: o, new: n } => {
			let [old_text, new_text] = b.rows.ctx_text(vis)?;
			let (side, no, text) = if old {
				(reviews::Side::Old, o, old_text)
			} else {
				(reviews::Side::New, n, new_text)
			};
			Some(Target { side, start: no, end: no, quote: text.to_owned() })
		},
		Vis::Hunk { .. } | Vis::File { .. } | Vis::Gap { .. } | Vis::Note { .. } => None,
	}
}

/// A primary press on block `id`'s rows takes a line cursor there with it
/// (a review's; rows without one have none to move).
fn follow_press(app: &mut Tern, id: u64, y: f32) {
	let Some(owner) = owner(app, id) else {
		return;
	};
	let reading = surface(app, id)
		.and_then(|d| d.body.cursor.as_ref())
		.is_some_and(|c| c.owner == owner);
	if !reading {
		return;
	}
	let Some(vis) = row_at(app, id, y) else {
		return;
	};
	if let Some(diff) = surface_mut(app, id) {
		diff.body.cursor = Some(Cursor { owner, vis });
	}
	app.render();
}

/// Extends block `id`'s gutter drag pick to the row under the pointer.
pub fn drag(doc: &mut Document, id: u64, ev: &Event) {
	if ev.target != ev.current || doc.input().pressed() != Some(PointerButton::Primary) {
		return;
	}
	let y = ev.y;
	crate::view::defer(doc, move |app| {
		let Some((anchor, last)) = surface(app, id).and_then(|d| d.body.drag) else {
			return;
		};
		let Some((row, _)) = diff_row_at(app, id, y) else {
			return;
		};
		if row == last {
			return;
		}
		if let Some(diff) = surface_mut(app, id) {
			diff.body.drag = Some((anchor, row));
		}
		git::with_repo(app, id, |repo, _| {
			repo.pick_row(anchor, false, false);
			repo.pick_row(row, true, false);
		});
		// A tick per line the finger crosses.
		touch::haptic(app, Haptic::Selection);
		app.render();
	});
}

/// Ends block `id`'s gutter drag.
pub fn release(doc: &mut Document, id: u64, _: &mut Event) {
	crate::view::defer(doc, move |app| {
		if let Some(diff) = surface_mut(app, id) {
			diff.body.drag = None;
		}
	});
}

/// Reveals what `how` names of block `id`'s folded run `run` (new lines).
pub(super) fn expand_gap(app: &mut Tern, id: u64, run: std::ops::Range<u32>, how: Expand) {
	if let Some(diff) = surface_mut(app, id)
		&& diff.body.rows.reveal.expand(run, how)
	{
		diff.body.fold.changed = true;
		app.render();
	}
}

/// Z: reveals [`STEP`] more unchanged lines above and below block
/// `id`'s current hunk.
pub fn expand_context(app: &mut Tern, id: u64) {
	let Some(hunk) = super::open(app, id).map(|o| o.hunk) else {
		return;
	};
	if let Some(b) = surface_mut(app, id).map(|d| &mut d.body)
		&& b.rows.reveal.around(&b.rows.regions, hunk)
	{
		b.fold.changed = true;
		app.render();
	}
}

/// ⇧Z: reveals every unchanged line of block `id`'s diff, or folds them all
/// away again once none is hidden.
pub fn toggle_all_context(app: &mut Tern, id: u64) {
	let changed = surface_mut(app, id).is_some_and(|d| {
		let b = &mut d.body;
		if b.rows.regions.is_empty() {
			return false;
		}
		if b.rows.reveal.hides(&b.rows.regions) {
			b.rows.reveal.all(&b.rows.regions);
		} else {
			b.rows.reveal.clear();
		}
		b.fold.changed = true;
		true
	});
	if changed {
		app.render();
	}
}

/// Picks the change rows of the hunk headed by diff row `header` of block
/// `id` and stages or unstages them, or asks to discard them.
fn apply_hunk(app: &mut Tern, id: u64, revision: u64, header: usize, action: RowAction) {
	let Some(b) = surface(app, id).map(|d| &d.body) else {
		return;
	};
	let Some(Show::Diff(doc)) = &b.source else {
		return;
	};
	// A deferred action must not stage the same numeric row of a new
	// document. Expanding gaps and wrapping never renumber source rows.
	if b.rows.revision != revision
		|| !super::open(app, id)
			.is_some_and(|o| o.mode == OpenMode::Diff && o.diff().is_some_and(|d| Arc::ptr_eq(d, doc)))
	{
		return;
	}
	let doc = Arc::clone(doc);
	let mut rows = model::hunk_rows(&doc, header)
		.filter(|&r| model::is_change(doc.rows[r].kind))
		.peekable();
	if rows.peek().is_none() {
		return;
	}
	git::with_repo(app, id, |repo, notes| {
		repo.clear_rows();
		for r in rows {
			repo.pick_row(r, false, true);
		}
		if action != RowAction::Discard {
			repo.apply_rows(action, notes);
		}
	});
	if action == RowAction::Discard {
		if crate::view::phone::on(app) {
			git::changes::confirm_rows(app, id);
		} else if let Some(origin) = Origin::block(app, id) {
			dialog::open(app, &origin, dialog::Form::DiscardRows);
		}
	} else if crate::view::phone::on(app) {
		touch::haptic(app, Haptic::Light);
	}
	app.render();
}
