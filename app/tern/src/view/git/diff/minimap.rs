//! The minimap: the rail beside the rows ([`stencil_kit::rail`]) and the
//! diff's only scrollbar (the rows' scroller hides its own). It maps the
//! whole diff onto its height: the change bands, named after their hunk and
//! lit with the current one, the find hits with the current one lit, and the
//! viewport as its thumb. A press on a band makes its hunk current and
//! scrolls there, on a hit makes it the current hit; the thumb drags the
//! rows; a press on the bare track scrubs, centering the rows on the row
//! under the pointer as it moves and making the hunk there current. The
//! whole file (File mode) hides it: the code view shows its own rail.

use std::rc::Rc;

use stencil_diff::layout::Vis;
use stencil_i18n::tr;
use stencil_kit::rail::{self, Drag, Hit, Mark, Tone};
use stencil_ui::{Document, Event, NodeId, PointerButton, ScrollBehavior};

use super::{Diff, nodes, surface, surface_mut};
use crate::view::{
	Tern,
	diff::model::{self, Band},
	git,
};

/// What the rail's change bands stand for (its painter holds the rest).
#[derive(Default)]
pub struct Mini {
	/// The change runs over the visual rows, in mark order.
	runs: Vec<Run>,
}

/// One run of equal change rows.
struct Run {
	/// First visual row.
	first: usize,
	/// Visual rows.
	rows:  usize,
	/// What changed.
	band:  Band,
	/// The hunk it belongs to.
	hunk:  usize,
	/// Its tooltip: the hunk's place among the file's.
	label: Rc<str>,
}

/// Installs the rail on block `id`'s minimap.
pub fn install(app: &mut Tern, id: u64) {
	if let Some(n) = nodes(app, id) {
		rail::install(&mut app.ui, n.mini, Some(&tr!("git.diff_minimap.changes_click_to_jump")));
	}
}

/// Empties block `id`'s rail (nothing open).
pub fn clear(ui: &mut Document, diff: &mut Diff) {
	diff.mini = Mini::default();
	rail::set_marks(ui, diff.n.mini, []);
	rail::set_view(ui, diff.n.mini, 0.0, 0.0, 0.0);
}

/// Recomputes block `id`'s change runs for new rows, then its marks and
/// viewport.
pub fn rebuild(app: &mut Tern, id: u64) {
	let Some(diff) = surface(app, id) else {
		return;
	};
	let b = &diff.body;
	let layout = b.layout();
	let runs = b.doc_ref().map_or_default(|doc| {
		let starts: Vec<usize> = doc.hunks.iter().map(|h| layout.at(h.row)).collect();
		let n = starts.len();
		let labels: Vec<Rc<str>> = (1..=n)
			.map(|k| Rc::from(tr!("git.diff_minimap.change_k_of_n", k = k, n = n)))
			.collect();
		model::bands(layout.len(), |i| model::band(doc, layout.vis[i]))
			.into_iter()
			.filter_map(|(first, rows, band)| {
				let hunk = starts.partition_point(|&s| s <= first).saturating_sub(1);
				let label = Rc::clone(labels.get(hunk)?);
				Some(Run { first, rows, band, hunk, label })
			})
			.collect()
	});
	if let Some(diff) = surface_mut(app, id) {
		diff.mini.runs = runs;
	}
	marks(app, id);
	view(app, id);
}

/// Brings block `id`'s marks up to date: the bands lit with the current
/// hunk, and the find hits with the current one.
pub fn marks(app: &mut Tern, id: u64) {
	let Some(root) = git::root(app, id) else {
		return;
	};
	let Tern { ui, session, stage, .. } = app;
	let Some(open) = session.repos.get(&root).and_then(|r| r.open.as_ref()) else {
		return;
	};
	let Some(diff) = stage
		.registered::<crate::view::git::GitView>(id)
		.map(|g| &g.diff)
	else {
		return;
	};
	let layout = diff.body.layout();
	let bands = diff.mini.runs.iter().map(|r| {
		let tone = match r.band {
			Band::Added => Tone::Added,
			Band::Deleted => Tone::Deleted,
			Band::Changed => Tone::Changed,
		};
		Mark::new(r.first as f64, r.rows as f64, tone)
			.lit(r.hunk == open.hunk)
			.label(Rc::clone(&r.label))
	});
	let hits = open.search.iter().flat_map(|s| {
		s.hits
			.iter()
			.enumerate()
			.map(move |(i, &row)| Mark::new(layout.at(row) as f64, 0.0, Tone::Found).lit(i == s.cur))
	});
	rail::set_marks(ui, diff.n.mini, bands.chain(hits));
}

/// Moves block `id`'s thumb to where its rows are scrolled (in visual
/// rows).
pub fn view(app: &mut Tern, id: u64) {
	let Some(diff) = surface(app, id) else {
		return;
	};
	let (n, rh, total) = (diff.n, diff.body.row_height(), diff.body.layout().len());
	if rh <= 0.0 {
		return;
	}
	let h = app.ui.rect_now(n.scroll).raw().h;
	let top = app.ui.node(n.scroll).scroll[1];
	rail::set_view(&mut app.ui, n.mini, f64::from(h / rh), total as f64, f64::from(top / rh));
}

/// A press on block `id`'s rail (`mini`): jumps to a mark, grabs the thumb, or
/// starts scrubbing the track.
pub fn press(doc: &mut Document, id: u64, mini: NodeId, ev: &mut Event) {
	if ev.button != PointerButton::Primary {
		return;
	}
	ev.prevent();
	let hit = rail::press(doc, mini, ev);
	crate::view::defer(doc, move |app| match hit {
		Some(Hit::Mark(i)) => jump(app, id, i),
		Some(Hit::Track(at)) => scrub(app, id, at, ScrollBehavior::Smooth),
		Some(Hit::Thumb) | None => {},
	});
}

/// The pointer moved over block `id`'s rail (`mini`): drags what the press
/// holds, else follows it over the marks.
pub fn drag(doc: &mut Document, id: u64, mini: NodeId, ev: &Event) {
	if !rail::held(doc, mini) {
		rail::hover(doc, mini, Some(ev.y));
		return;
	}
	let drag = rail::drag(doc, mini, ev);
	crate::view::defer(doc, move |app| {
		let Some(n) = nodes(app, id) else {
			return;
		};
		match drag {
			Some(Drag::Thumb(top)) => {
				let rh = surface(app, id).map_or(0.0, |d| d.body.row_height());
				#[expect(clippy::cast_possible_truncation, reason = "a scroll offset in px")]
				let y = (top * f64::from(rh)) as f32;
				app.ui.scroll_to(n.scroll, 0.0, y, ScrollBehavior::Instant);
			},
			Some(Drag::Track(at)) => scrub(app, id, at, ScrollBehavior::Instant),
			None => {},
		}
	});
}

/// Ends the press on block `id`'s rail (`mini`): a click on a band or hit
/// under the thumb jumps to it.
pub fn release(doc: &mut Document, id: u64, mini: NodeId) {
	if let Some(i) = rail::release(doc, mini) {
		crate::view::defer(doc, move |app| jump(app, id, i));
	}
}

/// The pointer left block `id`'s rail (`mini`).
pub fn leave(doc: &mut Document, mini: NodeId) {
	rail::hover(doc, mini, None);
}

/// Goes to mark `i` of block `id`'s rail: a band's hunk, or a find hit.
fn jump(app: &mut Tern, id: u64, i: usize) {
	let Some(runs) = surface(app, id).map(|d| &d.mini.runs) else {
		return;
	};
	if let Some(hunk) = runs.get(i).map(|r| r.hunk) {
		git::with_repo(app, id, |repo, _| repo.go_hunk(hunk));
	} else {
		let hit = i - runs.len();
		git::with_repo(app, id, |repo, _| repo.go_diff_hit(hit));
	}
	app.render();
}

/// Centers block `id`'s rows on visual row `at` and makes the hunk there
/// current.
fn scrub(app: &mut Tern, id: u64, at: f64, behavior: ScrollBehavior) {
	let Some(n) = nodes(app, id) else {
		return;
	};
	let Some(b) = surface(app, id).map(|d| &d.body) else {
		return;
	};
	let total = b.layout().len();
	if total == 0 {
		return;
	}
	#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a clamped row")]
	let vis = (at.max(0.0) as usize).min(total - 1);
	let row = match b.layout().vis[vis] {
		Vis::File { .. } => None,
		v => v.row(),
	};
	let hunk = row.and_then(|row| {
		b.doc_ref()
			.map(|d| d.hunks.iter().rposition(|h| h.row <= row).unwrap_or(0))
	});
	let rh = b.row_height();
	if let Some(hunk) = hunk
		&& let Some(open) = git::repo_mut(app, id).and_then(|r| r.open.as_mut())
		&& open.hunk != hunk
	{
		open.hunk = hunk;
		app.render();
	}
	let h = app.ui.rect_now(n.scroll).raw().h;
	let top = (vis as f32).mul_add(rh, -(h / 2.0)).max(0.0);
	app.ui.scroll_to(n.scroll, 0.0, top, behavior);
}
