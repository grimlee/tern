//! Commit peek: a glass card anchored under a git block's graph row.
//!
//! It shows the commit's author, date, subject, first body line, refs and
//! full SHA. A force click on the row (or one of its ref chips) opens it,
//! and so does Space on the selected commit; Esc, Space again or a press
//! outside closes it. One peek is open in the window at a time.
//!
//! On the phone a long press on a row lifts the peek over the commit's
//! grouped actions instead ([`open_phone`]); tapping it opens the commit.

use stencil_i18n::tr;
use stencil_ui::{Document, EventKind, NodeId, Tag, css::Property as P, top_layer::LayerTier, ui};
use tern_icons::Icon;

use super::{avatar::AuthorAvatar, code, fmt, ref_label};
use crate::view::Tern;

/// Gap between the card and the viewport edge (px).
const EDGE: f32 = 8.0;
/// Gap between the card and its row (px).
const GAP: f32 = 4.0;

/// The open peek.
#[derive(Clone, Copy, Debug, Default)]
pub struct PeekView {
	/// The `.pop.gb-peek` card.
	pop: Option<NodeId>,
}

/// Opens the peek for commit `commit` of git block `id` under `row`, its
/// left edge near viewport `x`; false when the commit is not loaded.
///
/// Replaces any open peek or menu. Input outside it closes it via the top
/// layer light-dismiss policy.
pub fn open(app: &mut Tern, id: u64, commit: &str, row: NodeId, x: f32) -> bool {
	let _span = tracing::trace_span!("git_peek", id).entered();
	let Some(c) =
		super::repo(app, id).and_then(|r| r.snap.commits.iter().find(|c| c.id == commit).cloned())
	else {
		return false;
	};
	close(app);
	crate::view::menus::close(app);
	app.git.avatars.request(&app.session.repos, &c.email);
	let images = app.git.avatars.images();
	let body = app.ui.body();
	let pop = app.ui.create(Tag::Div);
	app.ui.append(body, pop);
	let mut subject = NodeId::default();
	let mut summary = NodeId::default();
	ui!(patch &mut app.ui, pop =>
		<layer class="pop gb-peek" role="dialog" tier={LayerTier::Popover} dismiss={None}
			aria-label={tr!("git.peek.commit_value", value = c.short())}>
			<div class="kpk-head">
				<span class="kpk-av">
					<AuthorAvatar name={c.author.clone()} email={c.email.clone()} class="lg" images={images}/>
				</span>
				<div class="kpk-who">
					<span class="nm">{c.author.clone()}</span>
					<span class="em">{c.email.clone()}</span>
				</div>
				<span class="kpk-date">{fmt::date(c.time)}</span>
			</div>
			<div ref={&mut subject} class="kpk-subj"/>
			if !c.summary.is_empty() {
				<div ref={&mut summary} class="kpk-sum"/>
			}
			if !c.refs.is_empty() {
				<div class="kpk-refs">
					for (i, (base, kind, text, icon)) in c.refs.iter()
						.map(|label| ref_label::describe(label, ref_label::Style::Peek)).enumerate(), key = i {
						<span class={format!("{base} {kind}")}><i:{icon}/><span class="nm">{text}</span></span>
					}
				</div>
			}
			<div class="kpk-foot">
				<span class="kpk-sha">{c.id.clone()}</span>
				if c.local {
					<span class="kpk-local">{tr!("git.peek.not_pushed")}</span>
				}
			</div>
		</layer>
	);
	code::set_text(&mut app.ui, subject, &c.subject);
	if !c.summary.is_empty() {
		code::set_text(&mut app.ui, summary, &c.summary);
	}
	app.ui
		.attach_component_sheets(pop, "tn-git-peek", &[super::GRAPH, super::CODE]);
	app.git.peek.pop = Some(pop);
	app.ui.on_layer_dismiss(pop, |doc| {
		crate::view::defer(doc, |app| {
			close(app);
		});
	});
	app.ui.after_layout(pop, move |doc| {
		place(doc, pop, row, x);
	});
	true
}

/// The phone's long press on commit `commit` of git block `id` (its row `row`
/// lifts).
///
/// It shows the peek card (author, date, subject, refs, push state and
/// the full SHA) over the commit's grouped actions
/// ([`super::pages::commit_actions`]). Tapping the card opens the commit's
/// page; the copy glyph copies the SHA.
pub fn open_phone(app: &mut Tern, id: u64, commit: &str, row: NodeId) {
	let Some(c) =
		super::repo(app, id).and_then(|r| r.snap.commits.iter().find(|c| c.id == commit).cloned())
	else {
		return;
	};
	close(app);
	app.ui.add_class(row, "gp-lift");
	let groups = super::pages::commit_actions(app, id, commit);
	let card: super::pages::Card = Box::new(move |app: &mut Tern, stack: NodeId| {
		app.git.avatars.request(&app.session.repos, &c.email);
		let images = app.git.avatars.images();
		let card_node = app.ui.create(Tag::Div);
		app.ui.append(stack, card_node);
		let mut copy_btn = None;
		let mut subject = NodeId::default();
		ui!(patch &mut app.ui, card_node =>
			<div class="gp-peek tp-press" role="button" tabindex="0"
				aria-label={tr!("git.peek.open_commit_value", value = c.short())}>
				<div class="kpk-head">
					<span class="kpk-av">
						<AuthorAvatar name={c.author.clone()} email={c.email.clone()} class="lg" images={images}/>
					</span>
					<div class="kpk-who">
						<span class="nm">{c.author.clone()}</span>
						<span class="em">{c.email.clone()}</span>
					</div>
					<span class="kpk-date">{fmt::short_date(c.time, fmt::now())}</span>
				</div>
				<div ref={&mut subject} class="kpk-subj"/>
				if !c.refs.is_empty() || c.local {
					<div class="kpk-refs">
						for (i, (base, kind, text, icon)) in c.refs.iter()
							.map(|label| ref_label::describe(label, ref_label::Style::Peek)).enumerate(), key = i {
							<span class={format!("{base} {kind}")}><i:{icon}/><span class="nm">{text}</span></span>
						}
						if c.local {
							<span class="kpk-local"><i:push/>{tr!("git.peek.not_pushed")}</span>
						}
					</div>
				}
				<div class="kpk-foot">
					<span class="kpk-sha">{c.id.clone()}</span>
					<button ref={&mut copy_btn} class="gp-copy-sha" aria-label={tr!("git.peek.copy_sha")} title={tr!("git.peek.copy_sha")}><i:copy/></button>
				</div>
			</div>
		);
		code::set_text(&mut app.ui, subject, &c.subject);
		let sha = c.id.clone();
		if let Some(copy) = copy_btn {
			app.ui.on(copy, EventKind::Click, move |doc, ev| {
				ev.stop();
				let sha = sha.clone();
				crate::view::defer(doc, move |app| {
					super::menus::copy(app, &sha);
					crate::view::touch::haptic(app, crate::view::touch::Haptic::Success);
				});
			});
		}
		let to = c.id.clone();
		app.ui.on(card_node, EventKind::Click, move |doc, _| {
			let to = to.clone();
			crate::view::defer(doc, move |app| {
				super::pages::close_layer(app);
				super::with_repo(app, id, |repo, _| repo.select_commit(&to, false, false));
				app.render();
			});
		});
	});
	crate::view::touch::haptic(app, crate::view::touch::Haptic::Medium);
	super::pages::menu(app, super::pages::Anchor::Peek, Some(card), groups);
	// The row settles back once the menu is up (it lifted under the finger).
	app.ui
		.after_for(row, 250.0, move |doc| doc.remove_class(row, "gp-lift"));
}

/// Positions `pop` under `row` (above it when there is no room below),
/// starting at `x`, kept on screen. Runs after layout via
/// [`Document::after_layout`].
fn place(doc: &mut Document, pop: NodeId, row: NodeId, x: f32) {
	if !doc.contains(pop) || !doc.contains(row) {
		return;
	}
	let anchor = doc.rect_now(row).raw();
	let size = doc.box_size(pop);
	let (w, h) = (size.w, size.h);
	let (vw, vh) = (doc.viewport.w, doc.viewport.h);
	let left = (x - 24.0).min(vw - w - EDGE).max(EDGE);
	let below = anchor.y + anchor.h + GAP;
	let top = if below + h > vh - EDGE {
		(anchor.y - GAP - h).max(EDGE)
	} else {
		below
	};
	doc.toggle_class(pop, "above", top < anchor.y);
	// Window px, in the card's zoomed px (`--tn-zoom`).
	let z = doc.zoom_of(pop);
	doc.style(pop)
		.set(P::Left, z.local(left))
		.set(P::Top, z.local(top));
}

/// Closes the peek; returns whether it was open.
pub fn close(app: &mut Tern) -> bool {
	match app.git.peek.pop.take() {
		Some(pop) if app.ui.contains(pop) => {
			app.ui.hide_top_layer(pop);
			app.ui.remove(pop);
			true
		},
		_ => false,
	}
}

/// The open peek.
pub const fn root(app: &Tern) -> Option<NodeId> {
	app.git.peek.pop
}
