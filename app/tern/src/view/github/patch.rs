//! A changed file's diff in the Files changed tab: its lines as virtual rows
//! ([`Rows`], as in the git block) in the page's own scroller, its review
//! threads between them.
//!
//! Only the rows near the viewport are mounted, so a file of any length
//! opens at once; each thread is a row of its own height under the line it is
//! on. An outdated one, folded, sits where what is left of its code is
//! ([`model::relocate`]). Unchanged lines fold into gaps where the hunks'
//! headers tell of them. The first press on one asks the host for the file's
//! text ([`NeedsFile`]), which gives every gap its lines, shows what follows
//! the last hunk and lets highlighting read the whole file.

use std::{
	cell::{LazyCell, RefCell},
	collections::BTreeMap,
	ops::Range,
	rc::Rc,
};

use stencil_diff::layout::{self, Expand, STEP, Vis};
use stencil_git::{
	model::{DiffDoc, RowKind},
	repo::Lines,
};
use stencil_i18n::tr;
use stencil_kit::IconButton;
use stencil_markdown::Block;
use stencil_thread::Wake;
use stencil_ui::{
	Document, Event, EventKind, ItemSelection, NodeId, RetainedComponent, Tag, css::Length, ui,
};
use tern_icons::Icon;

use super::parts::{Prose, ProseProps};
use crate::{
	github::{Repo, diff::FileDiff},
	reviews::{Lines as Target, Side},
	settings::DEFAULT_FONT,
	view::{
		diff::{
			model,
			rows::{self, Hl, HlSource, Look, Rows, ScrollData},
		},
		git::avatar::AuthorAvatar,
		notebook::output::Images,
	},
};

/// The narrowest a file shows side by side (px).
const SPLIT_MIN: f32 = 720.0;
/// A thread's height until it is laid out, open and folded (px).
const THREAD_ESTIMATE: [f32; 2] = [96.0, 37.0];

/// A review comment as a thread shows it.
#[derive(Clone)]
pub(super) struct Note {
	/// Its id.
	pub id:     u64,
	/// Its author's login.
	pub login:  String,
	/// Its author's avatar.
	pub avatar: AuthorAvatar,
	/// Its Markdown.
	pub body:   String,
	/// `2 hours ago`.
	pub when:   String,
	/// The date and time, for the tooltip.
	pub date:   String,
	/// Its permalink.
	pub url:    String,
}

/// What a review thread is on.
#[derive(Clone, Hash)]
pub(super) enum Anchor {
	/// The whole file.
	File,
	/// Lines of the diff shown: their side, the first and the last.
	Lines(Side, u32, u32),
	/// Lines that changed since: the thread is outdated.
	Gone {
		/// Their side.
		side: Side,
		/// The number the last one had.
		line: u32,
		/// The code as it was, down to that line.
		code: Vec<String>,
	},
}

/// A review thread on a file.
#[derive(Clone)]
pub(super) struct Thread {
	/// What it is on.
	pub on:    Anchor,
	/// An outdated thread shows its comments (any other always does).
	pub open:  bool,
	/// Its comments, first the one that opened it.
	pub notes: Vec<Note>,
}

impl Thread {
	/// Its id: the comment's that opened it.
	pub(super) fn id(&self) -> u64 {
		self.notes[0].id
	}

	/// Whether its comments are folded away.
	const fn folded(&self) -> bool {
		matches!(self.on, Anchor::Gone { .. }) && !self.open
	}
}

/// What a thread's Markdown needs of its block.
#[derive(Clone)]
pub(super) struct Host {
	/// The repository its references name.
	pub repo:   Repo,
	/// The GitHub block.
	pub block:  u64,
	/// Loaded pictures.
	pub images: Images,
}

/// Draws thread `t`. One on several lines or the whole file is headed by
/// that; an outdated one folds behind a row with its author and first line.
pub(super) fn thread(ui: &mut Document, parent: NodeId, t: &Thread, host: &Host) -> NodeId {
	let head = match t.on {
		Anchor::File => Some(tr!("git.diff_sheets.whole_file").into_owned()),
		Anchor::Lines(_, start, end) if start != end => Some(Target::lines_label(start, end)),
		Anchor::Lines(..) | Anchor::Gone { .. } => None,
	};
	let outdated = matches!(t.on, Anchor::Gone { .. });
	let folded = t.folded();
	let (block, id, first) = (host.block, t.id(), &t.notes[0]);
	ui!(retain ui, parent =>
		<div class="ghf-thread" class:folded={folded}>
			if let Some(place) = head {
				<div class="ghf-thread-h">
					<i:message/>
					<span class="ghf-place">{place}</span>
				</div>
			}
			if outdated {
				<button class="ghf-old" type="button" aria-expanded={if folded { "false" } else { "true" }}
					on:click={move |doc: &mut Document, _: &mut Event| {
						crate::view::defer(doc, move |app| super::files::toggle_thread(app, block, id));
					}}>
					<i:chev/>
					if folded {
						<AuthorAvatar props={first.avatar.clone()}/>
						<span class="ghf-who">{first.login.as_str()}</span>
						<span class="ghf-excerpt">{excerpt(&first.body)}</span>
					}
					<span class="ghf-outdated">{tr!("github_tabs.files.outdated")}</span>
				</button>
			}
			if !folded {
				for n in &t.notes, key = n.id {
					<div class="ghf-note">
						<div class="ghf-note-h">
							<AuthorAvatar props={n.avatar.clone()}/>
							<span class="ghf-who">{n.login.as_str()}</span>
							<a class="ghf-when" data-href={n.url.clone()} title={n.date.as_str()}>{n.when.as_str()}</a>
						</div>
						<Prose props={ProseProps {
							source: &n.body,
							repo: &host.repo,
							block: host.block,
							images: &host.images,
						}}/>
					</div>
				}
			}
		</div>
	)
}

/// The first line of prose in Markdown `body`, as plain text.
fn excerpt(body: &str) -> String {
	let parsed = stencil_markdown::parse(body, &Default::default());
	parsed
		.blocks
		.iter()
		.find_map(|block| match block {
			Block::Paragraph(line) | Block::Heading { content: line, .. } => {
				Some(stencil_markdown::plain(line).trim().to_owned()).filter(|text| !text.is_empty())
			},
			_ => None,
		})
		.unwrap_or_default()
}

/// The component: one file's rows.
pub(super) struct Patch;

/// What a [`Patch`] shows.
#[derive(Clone, Copy)]
pub(super) struct PatchProps<'a> {
	/// The file and its diff.
	pub file:    &'a FileDiff,
	/// The file's text at the pull request's head, once fetched.
	pub whole:   Option<&'a str>,
	/// `whole` was asked for and has not failed.
	pub asked:   bool,
	/// Its threads on lines, there still or not.
	pub threads: &'a [Thread],
	/// What the threads' Markdown needs.
	pub host:    &'a Host,
	/// Side by side where it fits, else unified.
	pub split:   bool,
	/// Long lines wrap, else scroll sideways.
	pub wrap:    bool,
	/// The rows' width as far as known (px).
	pub width:   Option<f32>,
	/// The page's zoom: window px per px of the rows.
	pub zoom:    f32,
}

/// A press needs the file's text: [`PatchProps::whole`].
#[derive(Clone, Copy, Debug)]
pub(super) struct NeedsFile;

/// What a press reveals.
#[derive(Clone, Debug)]
enum Reveal {
	/// Part of the folded run of new lines.
	Gap(Range<u32>, Expand),
	/// The lines after the last hunk.
	Rest,
}

/// A mounted [`Patch`], shared with the callbacks of its rows.
pub(super) type Shared = Rc<RefCell<View>>;

/// One file's rows and what they were made from.
pub(super) struct View {
	root:     NodeId,
	space:    NodeId,
	rest:     NodeId,
	rows:     Rows,
	/// Highlighting with the whole file's context, until it is complete and
	/// takes over from the hunks'.
	next:     Option<Hl>,
	/// A callback is pulling highlighting.
	lighting: bool,
	path:     String,
	/// The diff shown ([`FileDiff::sum`]).
	sum:      u64,
	/// The file's text was read (it may not match the diff).
	read:     bool,
	/// The press waiting for the file's text.
	pressed:  Option<Reveal>,
	threads:  Vec<Thread>,
	host:     Host,
	split:    bool,
	width:    Option<f32>,
	zoom:     f32,
}

impl RetainedComponent for Patch {
	type Action = NeedsFile;
	type Props<'a> = PatchProps<'a>;
	type State = Shared;

	fn mount(doc: &mut Document, parent: NodeId, props: PatchProps<'_>) -> (NodeId, Shared) {
		let (mut space, mut rest) = (NodeId::default(), NodeId::default());
		let root = ui!(retain doc, parent =>
			<div class="ghf-rows">
				<div ref={&mut space} class="ghf-space"/>
				<div ref={&mut rest} class="kd-r gp ghf-rest">
					<span class="kd-gx">
						<IconButton class="kd-xb" icon={Icon::Chev}
							label={tr!("git.diff_body.expand_down_step_lines", step = STEP)}
							on:click={Reveal::Rest}/>
					</span>
				</div>
			</div>
		);
		let mut view = View {
			root,
			space,
			rest,
			rows: Rows::default(),
			next: None,
			lighting: false,
			path: String::new(),
			sum: 0,
			read: false,
			pressed: None,
			threads: Vec::new(),
			host: props.host.clone(),
			split: false,
			width: props.width,
			zoom: props.zoom,
		};
		view.rows.set_font(f32::from(DEFAULT_FONT));
		doc.style(root)
			.var("--kd-fs", Length::Px(f32::from(DEFAULT_FONT)))
			.var("--kd-rh", Length::Px(view.rows.rh));
		view.update(doc, props);
		let view = Rc::new(RefCell::new(view));
		install(doc, &view);
		(root, view)
	}

	fn patch(doc: &mut Document, _: NodeId, view: &mut Shared, props: PatchProps<'_>) {
		view.borrow_mut().update(doc, props);
	}
}

/// Wires the rows' demand, presses and sideways scrolling.
fn install(doc: &mut Document, view: &Shared) {
	let (root, space) = {
		let v = view.borrow();
		(v.root, v.space)
	};
	let shared = Rc::clone(view);
	doc.on_item_demand(space, move |doc, _| bind(doc, &shared));
	let shared = Rc::clone(view);
	doc.on_action::<rows::Action>(root, move |doc, action| {
		if let rows::Action::ExpandGap { revision, run, how } = action
			&& shared.borrow().rows.revision == *revision
		{
			press(doc, &shared, Reveal::Gap(run.clone(), *how));
		}
		true
	});
	let shared = Rc::clone(view);
	doc.on_action::<Reveal>(root, move |doc, reveal| {
		press(doc, &shared, reveal.clone());
		true
	});
	doc.on(root, EventKind::Wheel, move |doc, ev| rows::wheel(doc, space, ev));
}

/// Reveals what `reveal` names, now or once the file's text is there.
fn press(doc: &mut Document, view: &Shared, reveal: Reveal) {
	let mut v = view.borrow_mut();
	if v.rows.sides.is_some() {
		v.reveal(reveal);
		v.lay(doc);
		return;
	}
	let first = v.pressed.replace(reveal).is_none();
	let root = v.root;
	drop(v);
	if first {
		doc.toggle_class(root, "busy", true);
		doc.emit(root, NeedsFile);
	}
}

impl View {
	/// Takes `props` and lays the rows out for them.
	fn update(&mut self, doc: &mut Document, props: PatchProps<'_>) {
		let file = props.file;
		if self.rows.doc.is_none() || self.sum != file.sum {
			self.sum = file.sum;
			self.path.clone_from(&file.path);
			self.rows.doc.clone_from(&file.doc);
			self.rows.revision += 1;
			self.rows.sides = None;
			self.rows.reveal.clear();
			self.rows.regions = self.rows.doc().map_or_default(model::regions_between);
			self.rows.hl = None;
			self.next = None;
			self.read = false;
			self.pressed = None;
		}
		if let Some(text) = props.whole
			&& !self.read
		{
			self.read = true;
			self.read_whole(text);
			if let Some(reveal) = self.pressed.take() {
				self.reveal(reveal);
			}
		} else if !props.asked {
			self.pressed = None;
		}
		self.threads.clear();
		self.threads.extend_from_slice(props.threads);
		self.host.clone_from(props.host);
		self.split = props.split;
		self.rows.soft = props.wrap;
		self.zoom = props.zoom;
		self.lay(doc);
	}

	/// Gives the unchanged lines around the hunks their text, from the new
	/// side `text`. One the diff was not made from (the branch moved in
	/// between) leaves nothing to expand.
	fn read_whole(&mut self, text: &str) {
		let Some(doc) = self.rows.doc.clone() else {
			return;
		};
		let new: Vec<String> = text
			.lines()
			.map(|line| stencil_git::diff::expand_tabs(line).into_owned())
			.collect();
		let old = model::old_side(&doc, &new).filter(|old| {
			model::agrees(&doc, |i| old.get(i).map(String::as_str), |i| new.get(i).map(String::as_str))
		});
		let Some(old) = old else {
			tracing::debug!(path = %self.path, "the file differs from its diff: no context to expand");
			self.rows.regions.clear();
			return;
		};
		let len = |lines: &[String]| u32::try_from(lines.len()).unwrap_or(u32::MAX);
		self.rows.regions = model::regions(&doc, len(&old), len(&new));
		self.rows.sides = Some([Lines::from(old), Lines::from(new)]);
	}

	/// Reveals unchanged lines.
	fn reveal(&mut self, reveal: Reveal) {
		let hunks = self.rows.doc().map_or(0, |d| d.hunks.len());
		let (run, how) = match reveal {
			Reveal::Gap(run, how) => (run, how),
			Reveal::Rest => match self.rows.regions.last().filter(|r| r.hunk == hunks) {
				Some(rest) => (rest.lines(), Expand::Down),
				None => return,
			},
		};
		self.rows.reveal.expand(run, how);
	}

	/// The old and the new side's lines by number: all of them once the
	/// file's text was read, else those `file`'s hunks show.
	fn known<'a>(&'a self, file: &'a DiffDoc) -> [BTreeMap<u32, &'a str>; 2] {
		match &self.rows.sides {
			Some(sides) => sides.each_ref().map(|side| {
				let lines = side.chunks().iter().flat_map(|chunk| chunk.iter());
				(1..).zip(lines.map(String::as_str)).collect()
			}),
			None => model::known_lines(file),
		}
	}

	/// Whether lines may follow the last hunk that no gap row shows yet: git
	/// ends a hunk with three unchanged lines unless the file ends first.
	fn rest(&self) -> bool {
		!self.read
			&& self.rows.doc().is_some_and(|d| {
				d.rows.len() >= 3
					&& d.rows[d.rows.len() - 3..]
						.iter()
						.all(|r| r.kind == RowKind::Context)
			})
	}

	/// Whether the rows show side by side at the width they have.
	fn splits(&self) -> bool {
		self.split && self.width.is_none_or(|w| w >= SPLIT_MIN)
	}

	/// Lays the rows and the threads out and hands them to the container.
	fn lay(&mut self, doc: &mut Document) {
		self.rows.split = self.splits();
		self.rows.shape(None);
		if let Some(file) = self.rows.doc.clone() {
			let known = LazyCell::new(|| self.known(&file));
			let mut inserts: Vec<layout::Insert> = self
				.threads
				.iter()
				.enumerate()
				.filter_map(|(note, t)| {
					let (side, line) = match &t.on {
						Anchor::File => return None,
						&Anchor::Lines(side, _, end) => (side, end),
						Anchor::Gone { side, line, code } => {
							let known = &known[usize::from(*side == Side::New)];
							(*side, model::relocate(known, code, *line).unwrap_or(*line))
						},
					};
					let after = model::row_of(&file, &self.rows.layout, side, line);
					Some(layout::Insert { after, note, rows: 1 })
				})
				.collect();
			inserts.sort_by_key(|i| i.after);
			(self.rows.layout, self.rows.seg) =
				layout::annotate(&self.rows.layout, &self.rows.seg, &inserts);
		}
		doc.style(self.root)
			.var("--kd-gw", Length::Px(self.rows.gutter()));
		doc.toggle_class(self.root, "split", self.rows.split);
		doc.toggle_class(self.root, "soft", self.rows.soft);
		doc.toggle_class(self.root, "busy", self.pressed.is_some());
		doc.toggle_class(self.rest, "gone", !self.rest());
		let kx = if self.rows.soft {
			0.0
		} else {
			doc.state::<ScrollData>(self.root).map_or_default(|s| s.kx)
		};
		doc.set_state(self.root, ScrollData {
			pick: false,
			wrapped: self.rows.soft,
			wide: self.rows.wide,
			cw: self.rows.cw,
			pad: self.rows.pad,
			kx,
		});
		let key = |vis: &Vis| match *vis {
			Vis::Note { note, .. } => stencil_hash::hash(("thread", self.threads[note].id())),
			vis => stencil_hash::hash(vis),
		};
		let cols = self.cols();
		doc.sync_items(
			self.space,
			ItemSelection::Stored,
			self.rows.layout.vis.iter().map(|vis| (key(vis), 0)),
			|i, _| self.estimate(self.rows.layout.vis[i], cols),
		);
		// What a row shows changes without its key: a thread opened or edited,
		// lines wrapped.
		doc.refresh_item_demand(self.space);
	}

	/// The characters a line that wraps in its row has room for; `None` when
	/// lines do not wrap or the width is not known yet.
	fn cols(&self) -> Option<usize> {
		let width = self.width.filter(|_| self.rows.soft)?;
		let gutter = self.rows.gutter();
		let text = if self.rows.split {
			width / 2.0 - gutter
		} else {
			2.0f32.mul_add(-gutter, width)
		};
		// The sign (20) and the text's end padding (14).
		#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "at least 8")]
		let cols = ((text - 34.0) / self.rows.cw).floor().max(8.0) as usize;
		Some(cols)
	}

	/// How tall row `vis` stands in until it is laid out (window px).
	fn estimate(&self, vis: Vis, cols: Option<usize>) -> f32 {
		let rows = match (vis, cols, self.rows.doc()) {
			(Vis::Note { note, .. }, ..) => {
				return THREAD_ESTIMATE[usize::from(self.threads[note].folded())] * self.zoom;
			},
			(Vis::Line { .. } | Vis::Pair { .. }, Some(cols), Some(doc)) => {
				model::vis_rows(doc, vis, cols)
			},
			(Vis::Ctx { .. }, Some(cols), _) => self
				.rows
				.ctx_text(vis)
				.map_or(1, |[_, new]| model::wrap_rows(new, cols)),
			_ => 1,
		};
		rows as f32 * self.rows.rh * self.zoom
	}
}

/// Mounts the rows the viewport asks for, and gives copying the text of the
/// selected ones it does not mount.
fn bind(doc: &mut Document, view: &Shared) {
	light(doc, view);
	let v = view.borrow();
	let kx = doc.state::<ScrollData>(v.root).map_or_default(|s| s.kx);
	// Revealed lines light up only once the whole file is highlighted.
	let whole = v.rows.hl.as_ref().is_some_and(Hl::whole);
	doc.bind_item_rows(v.space, |ui, idx, _, old| {
		let slot = old.unwrap_or_else(|| ui.create(Tag::Div));
		let vis = v.rows.layout.vis[idx];
		if let Vis::Note { note, .. } = vis {
			ui!(patch ui, slot =>
				<div class="ghf-slot">
					{|ui, parent| thread(ui, parent, &v.threads[note], &v.host)}
				</div>
			);
			return slot;
		}
		let mut node = NodeId::default();
		ui!(patch ui, slot =>
			<div class="kd-slot">
				for () in [()], key = (v.rows.revision, vis, v.rows.split) {
					<div ref={&mut node} class="kd-r"/>
				}
			</div>
		);
		ui.memo::<Rows, _>(node, (v.rows.shape, whole, v.rows.lit(vis)), |ui, node| {
			v.rows
				.paint(ui, slot, node, idx, Look { kx, ..Look::default() });
		});
		slot
	});
	for i in doc.missing_item_texts(v.space) {
		let vis = v.rows.layout.vis[i];
		let text = match vis {
			Vis::Note { note, .. } if v.threads[note].folded() => None,
			Vis::Note { note, .. } => {
				let bodies: Vec<&str> = v.threads[note]
					.notes
					.iter()
					.map(|n| n.body.as_str())
					.collect();
				Some(bodies.join("\n"))
			},
			_ => v.rows.copied(vis),
		};
		match text {
			Some(text) => doc.set_item_text(v.space, i, text.into(), false),
			None => doc.exclude_item_from_copy(v.space, i),
		}
	}
	let space = v.space;
	let width = doc.client_size(space).w / v.zoom;
	if width <= 0.0 || v.width.is_some_and(|w| (w - width).abs() < 1.0) {
		return;
	}
	let (was, line) = (v.splits(), v.rows.rh * v.zoom);
	drop(v);
	let mut v = view.borrow_mut();
	v.width = Some(width);
	doc.constrain_items(space, width * v.zoom, line);
	if v.splits() != was || v.rows.soft {
		let view = Rc::clone(view);
		doc.after_for(space, 0.0, move |doc| view.borrow_mut().lay(doc));
	}
}

/// Starts highlighting what the rows show, once some are in view.
fn light(doc: &mut Document, view: &Shared) {
	let mut guard = view.borrow_mut();
	let v = &mut *guard;
	let Some(file) = v.rows.doc.clone() else {
		return;
	};
	let want = if v.rows.sides.is_some() {
		HlSource::Sides((v.rows.revision, 0))
	} else {
		HlSource::Hunks(v.rows.revision)
	};
	if [&v.rows.hl, &v.next]
		.into_iter()
		.flatten()
		.any(|hl| hl.source == want)
	{
		return;
	}
	let mut hl = Hl::start(&v.path, want, Wake::Noop);
	match &v.rows.sides {
		Some([old, new]) => hl.feed_sides(old, new),
		None => hl.feed_hunks(&file),
	}
	if v.rows.hl.is_some() {
		v.next = Some(hl);
	} else {
		v.rows.hl = Some(hl);
	}
	if !std::mem::replace(&mut v.lighting, true) {
		let space = v.space;
		drop(guard);
		pull(doc, space, Rc::clone(view));
	}
}

/// Pulls highlighting as it lands, once per frame, until it is complete.
fn pull(doc: &mut Document, space: NodeId, view: Shared) {
	doc.after_for(space, 0.0, move |doc| {
		let mut guard = view.borrow_mut();
		let v = &mut *guard;
		// Read before syncing: batches published before a `false` are pulled.
		let mut pending = false;
		let mut landed = false;
		if let Some(hl) = &mut v.rows.hl {
			pending |= hl.job.pending();
			landed |= hl.job.sync();
		}
		if let Some(next) = &mut v.next {
			let more = next.job.pending();
			next.job.sync();
			if more {
				pending = true;
			} else {
				v.rows.hl = v.next.take();
				landed = true;
			}
		}
		v.lighting = pending;
		drop(guard);
		if landed {
			doc.refresh_item_demand(space);
		}
		if pending {
			pull(doc, space, view);
		}
	});
}
