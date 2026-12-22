//! The scope bar (`search: "bar"`): the search as a pill of its own beside
//! an anchored sheet, on its anchor's side, and the scopes after it as round
//! buttons, every scope but the active one, starting with the one after it.
//! The active scope's icon leads the pill and its hue rings it. While a
//! query is typed the pill is the text field: it takes the whole bar and
//! the bubbles wait inside it, as the scopes are picked before typing; a
//! query longer than the pill keeps its end in sight.
//!
//! The pill and the bubbles are one liquid body: a `-stencil-shape` smooth
//! union the fit lays out (the pill takes the room the bubbles leave; the
//! bubbles that do not fit are cut from the row's end) and moves on springs
//! when the scope changes ([`Bar::flow`]). The bubble of the scope that
//! became active flows into the pill's end, the others close up, and the
//! scope it replaced buds off the row's end. A bubble with farther to go
//! than its neighbour's place does not cross the others: it goes where it
//! is and buds where it lands. The ring is the outline
//! (`-stencil-shape-stroke`) of the pill and the incoming bubble, so it
//! follows the neck between them, and its hue wipes in from that neck. A
//! scope changed mid-flight retargets the springs where they are.
//!
//! The body is glass: its face is the backdrop toned by a color matrix
//! (`omp-pickers.css`), not paint, so nothing may lie under it but the page.
//! Its shadow is cast by a filled copy of the union (`.pk-sb-cast`) inside a
//! layer clipped to a wide band outside the contour (`.pk-sb-shade`), which
//! keeps the shadow and drops the fill, as `box-shadow` paints only outside
//! its box; its contact line is a 1px band outside the contour
//! (`.pk-sb-edge`). Both follow the necks with the rest.
//!
//! Without `-stencil-shape` (no `stencil_effects::Effects` in the app) the
//! parts are plain boxes (`.plain`) that switch at once.
//!
//! The pill completes the query with the selected item ([`Bar::complete`]),
//! in the search line so it shares the query's font and baseline: what
//! accepting it adds, dim after the query, else its label after a gap;
//! its icon, dim, in place of the search glyph (the active scope's stays);
//! and its fact in place of the active scope's count. The completion fades
//! in when the item changes (`.new`), not as typing extends the query over
//! it.
//!
//! DOM: `div.pk-sbar[.plain][.scoped][.ghosted][data-icon] >
//! [span.pk-sb-body, span.pk-sb-shade > span.pk-sb-cast, span.pk-sb-edge,
//! span.pk-sb-rim, span.pk-sb-ring, div.pk-sb-pill[.face-a|.face-b] >
//! [button.pk-sb-lead, div.pk-search > […, span.pk-sb-gh[.label][.new]],
//! span.pk-sb-n],
//! div.pk-sb-pill.pk-sb-hot(aria-hidden) > [span.pk-sb-lead, span.pk-sb-gap,
//! span.pk-sb-n], div.pk-sb-row(role=tablist) >
//! button.pk-sb[.off](role=tab)…]`.

use std::{fmt, sync::Arc};

use stencil_effects::shape::{self, RoundRect, ShapeUnion};
use stencil_i18n::tr;
use stencil_kit::motion::{Spring, clip_frame, timing};
use stencil_ui::{
	anim::{AnimId, Fill, Keyframe},
	color::Rgba,
	css::{
		self, ColorStop, Image, Length, LinearDirection, LinearGradient, TimingFunction, Transform,
		physics::SpringParams,
	},
	gfx::Rect,
};

use super::*;

/// The bar's height (px), a bubble's diameter, and the gap between it and
/// the sheet, as `omp-pickers.css` sizes them (`--pk-sbar`).
const HEIGHT: f32 = 34.0;
const SHEET_GAP: f32 = 6.0;
/// The bar's height on a phone (`.pk-tap`): bubbles a finger hits.
const TAP_HEIGHT: f32 = 40.0;

/// How far the bar lifts its sheet off the anchor: its height and the gap
/// (`tap`: on a phone, [`TAP_HEIGHT`]).
pub(super) const fn lift(tap: bool) -> f32 {
	(if tap { TAP_HEIGHT } else { HEIGHT }) + SHEET_GAP
}
/// Gap (px) between the pill and the first bubble and between bubbles.
const GAP: f64 = 6.0;
/// The least width (px) the pill keeps: bubbles that would take more are
/// cut from the row's end.
const PILL_MIN: f64 = 132.0;
/// [`PILL_MIN`] on a phone (`.pk-tap`), whose pill shows the selected item
/// at the phone's text size.
const TAP_PILL_MIN: f64 = 220.0;
/// The size (a share of a bubble) of a blob waiting inside the pill's end:
/// the active scope's and the cut ones'. Small enough to lie more than the
/// body's smoothness inside the pill's edge, which then never swells
/// around it.
const PARKED: f64 = 0.45;
/// The body's smoothness in full flow, as a share of a bubble's diameter:
/// bubbles a [`GAP`] apart keep their shape, one closing in necks.
const GOO: f64 = 0.24;
/// How long (s) a blob flowing into the pill keeps its size: it goes in
/// whole, the pill swelling over it, rather than as a shrinking tip.
const GULP_S: f64 = 0.09;
/// Slots a blob slides at most; farther, it buds where it lands instead.
const FAR: f64 = 1.5;
/// How much later (s) each bubble down the row follows the one before it.
const FOLLOW_S: f64 = 0.016;
/// The flow's spring: its perceptual duration (s) and the bubbles' bounce.
const FLOW_S: f64 = 0.4;
const BOUNCE: f64 = 0.15;
/// Keyframes per second of a flow, and the longest one sampled (s).
const SAMPLE_HZ: f64 = 60.0;
const MAX_S: f64 = 1.6;
/// How long (s) the ring's new hue takes from the neck to the pill's far
/// end, how long to cover the incoming bubble, and how soft its front is
/// (px).
const WIPE_S: f64 = 0.3;
const COVER_S: f64 = 0.12;
const FEATHER: f64 = 28.0;

/// One scope's button on the bar.
struct Scope {
	id:     String,
	button: NodeId,
	/// Its drawn icon, which leads the pill while the scope is active.
	icon:   Option<Icon>,
	/// Its count, which the pill says while the scope is active.
	count:  Option<u64>,
	/// Its plain label.
	label:  String,
	/// Its tooltip: the label and the count.
	tip:    String,
	/// Its entry as drawn: an equal one is not drawn again.
	drawn:  Option<serde_json::Map<String, Value>>,
}

/// A scope's blob in the liquid body: its center along the bar (px) and
/// its size as a share of a bubble's.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Blob {
	x: Spring,
	s: Spring,
}

/// The body in motion: the pill's width (px) and every scope's blob.
#[derive(Clone, Debug, Default, PartialEq)]
struct Body {
	pill:  Spring,
	blobs: Vec<Blob>,
}

/// Where the body rests in a bar `w` wide and `d` tall (px).
#[derive(Clone, Debug, PartialEq)]
struct Rest {
	w:     f64,
	d:     f64,
	/// The pill's width.
	pill:  f64,
	/// Each scope's center and whether it shows as a bubble; the others
	/// wait inside the pill's end.
	blobs: Vec<(f64, bool)>,
}

impl Rest {
	/// Where the body rests in a bar `w` by `d` px with `n` scopes, `active`
	/// one of them: the bubbles after the pill in the scopes' order from the
	/// one after the active scope, wrapping, as many as leave the pill
	/// `pill_min`; the pill takes the room they leave. While a query is
	/// typed (`typing`) that is all of it: no bubble shows.
	fn of(n: usize, active: Option<usize>, w: f64, d: f64, typing: bool, pill_min: f64) -> Self {
		let order: Vec<usize> = match active {
			Some(a) => (1..n).map(|k| (a + k) % n).collect(),
			None => (0..n).collect(),
		};
		let slot = d + GAP;
		#[expect(
			clippy::cast_possible_truncation,
			clippy::cast_sign_loss,
			reason = "a small nonnegative count"
		)]
		let room = ((w - pill_min) / slot).floor().max(0.0) as usize;
		let shown = if typing { 0 } else { order.len().min(room) };
		#[expect(clippy::cast_precision_loss, reason = "a small count")]
		let pill = (w - shown as f64 * slot).max(0.0);
		let mut blobs = vec![(pill - d / 2.0, false); n];
		for (i, &j) in order.iter().take(shown).enumerate() {
			#[expect(clippy::cast_precision_loss, reason = "a small index")]
			let x = pill + GAP + i as f64 * slot + d / 2.0;
			blobs[j] = (x, true);
		}
		Self { w, d, pill, blobs }
	}

	/// The body settled here.
	fn body(&self) -> Body {
		Body {
			pill:  Spring::at(self.pill),
			blobs: self
				.blobs
				.iter()
				.map(|&(x, shown)| Blob {
					x: Spring::at(x),
					s: Spring::at(if shown { 1.0 } else { PARKED }),
				})
				.collect(),
		}
	}

	/// The body before it opens: every blob inside the pill's end.
	fn folded(&self) -> Body {
		let end = Blob { x: Spring::at(self.pill - self.d / 2.0), s: Spring::at(PARKED) };
		Body { pill: Spring::at(self.pill), blobs: vec![end; self.blobs.len()] }
	}
}

/// Where a blob is bound in a flow: its center and size there, and how long
/// (s) it waits before it sets off.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Goal {
	x:      f64,
	s:      f64,
	delay:  f64,
	/// How much longer (s) its size waits than its center.
	linger: f64,
}

/// Plans the flow of `body` to `to`: each blob's [`Goal`]. A blob slides to
/// its place, the bubbles down the row [`FOLLOW_S`] after one another. One
/// with more than [`FAR`] slots to go does not cross the row: bound for the
/// row it is moved under the bubble before its place (inside the pill's end,
/// for the first) and buds from there, or, where the pill lies over its
/// place (drawing back from a typed query), buds at its place as the pill
/// uncovers it; bound for the pill it shrinks away where it is.
fn plan(body: &mut Body, to: &Rest) -> Vec<Goal> {
	let slot = to.d + GAP;
	let far = |from: f64, x: f64| (from - x).abs() > FAR * slot;
	let mut goals: Vec<Goal> = body
		.blobs
		.iter()
		.zip(&to.blobs)
		.map(|(b, &(x, _))| {
			if far(b.x.x, x) {
				Goal { x: b.x.x, s: 0.0, delay: 0.0, linger: 0.0 }
			} else {
				Goal { x, s: PARKED, delay: 0.0, linger: GULP_S }
			}
		})
		.collect();
	let mut row: Vec<usize> = (0..to.blobs.len()).filter(|&j| to.blobs[j].1).collect();
	row.sort_by(|&a, &b| to.blobs[a].0.total_cmp(&to.blobs[b].0));
	for (i, &j) in row.iter().enumerate() {
		let x = to.blobs[j].0;
		if far(body.blobs[j].x.x, x) {
			let covered = x + to.d / 2.0 <= body.pill.x;
			let from = match i.checked_sub(1) {
				_ if covered => x,
				Some(before) => body.blobs[row[before]].x.x,
				None => body.pill.x - to.d / 2.0,
			};
			body.blobs[j] = Blob { x: Spring::at(from), s: Spring::at(PARKED) };
		}
		#[expect(clippy::cast_precision_loss, reason = "a small index")]
		let delay = FOLLOW_S * (i + 1) as f64;
		goals[j] = Goal { x, s: 1.0, delay, linger: 0.0 };
	}
	goals
}

/// A flow under way: its animations and the body at each keyframe, which a
/// scope changed mid-flight starts from.
struct Motion {
	anims:  Vec<AnimId>,
	bodies: Vec<Body>,
}

/// What the bar shows of its item ([`Bar::complete`]).
pub(super) struct Shown {
	/// The item's id, if any: a new one fades its completion in.
	pub(super) id:    Option<String>,
	pub(super) ghost: Ghost,
	/// Its icon, in place of the search glyph.
	pub(super) icon:  Option<Icon>,
	/// Its last text fact, in place of the active scope's count.
	pub(super) fact:  Option<String>,
}

/// How the pill completes the query with its item ([`Shown::ghost`]).
pub(super) enum Ghost {
	/// No item is selected.
	None,
	/// What accepting it adds after the query (`completion`), dim after it.
	Rest(String),
	/// It does not extend the query: its label, dim after a gap.
	Label(String),
}

/// The scope bar's parts and motion ([`PickerState::bar`]).
pub(super) struct Bar {
	root:     NodeId,
	/// The layers wearing the whole body's union: its face, its shadow's
	/// clip and caster, its contact line and its rim.
	whole:    [NodeId; 5],
	/// The active scope's ring: the pill and the incoming bubble.
	ring:     NodeId,
	pill:     NodeId,
	/// The pill's leading icon: the active scope's, else the search glyph.
	lead:     NodeId,
	/// The selected item's fact, else the active scope's count, at the
	/// pill's end.
	count:    NodeId,
	/// The active scope's count.
	scope_n:  String,
	/// The selected item's fact, shown in the count's place.
	fact:     Option<String>,
	/// The selected item's icon, shown in the search glyph's place.
	item_ic:  Option<Icon>,
	/// The id of the item the bar shows.
	item:     Option<String>,
	/// The pill's active face (`aria-hidden`, laid over the pill): the
	/// active scope's icon and count in its hue, revealed by the ring's
	/// moving hue as the scope changes ([`Bar::flow`]) rather than faded.
	hot:      NodeId,
	/// The hot face's icon and count.
	hot_ic:   NodeId,
	hot_n:    NodeId,
	/// The picker's search line, once the pill took it in ([`Bar::adopt`]).
	search:   Option<NodeId>,
	row:      NodeId,
	scopes:   Vec<Scope>,
	active:   Option<usize>,
	/// A query is typed: the pill takes the whole bar ([`Bar::type_in`]).
	typing:   bool,
	/// `-stencil-shape`, where the app registered it.
	shape:    Option<P>,
	/// What the last fit laid out.
	rest:     Option<Rest>,
	/// The body as it settled last (while no [`Motion`] runs: as it is).
	settled:  Body,
	/// The scopes or the active one changed since the last fit.
	moved:    bool,
	motion:   Option<Motion>,
	/// Which of the pill face's two dissolves ran last.
	face:     bool,
	/// Where the bar was last put ([`Bar::moor`]).
	moored:   Option<Rise>,
	/// The least width the pill keeps ([`PILL_MIN`], [`TAP_PILL_MIN`]).
	pill_min: f64,
}

/// Builds the bar's fixed parts under picker element `root` (`tap`: on a
/// phone).
pub(super) fn build(ui: &mut Document, root: NodeId, tap: bool) -> Bar {
	let bar = el(ui, root, Tag::Div, "pk-sbar");
	let layer = |ui: &mut Document, class: &str| {
		let e = el(ui, bar, Tag::Span, class);
		ui.set_attr(e, "aria-hidden", "true");
		e
	};
	let body = layer(ui, "pk-sb-body");
	let shade = layer(ui, "pk-sb-shade");
	let cast = el(ui, shade, Tag::Span, "pk-sb-cast");
	let edge = layer(ui, "pk-sb-edge");
	let rim = layer(ui, "pk-sb-rim");
	let ring = layer(ui, "pk-sb-ring");
	let pill = el(ui, bar, Tag::Div, "pk-sb-pill sf-types");
	let lead = el(ui, pill, Tag::Button, "pk-sb-lead");
	ui.set_attr(lead, "data-preserve-focus", true);
	let count = el(ui, pill, Tag::Span, "pk-sb-n");
	// The active face over the pill: the same box and parts, the search's
	// room a spacer.
	let hot = el(ui, bar, Tag::Div, "pk-sb-pill pk-sb-hot");
	ui.set_attr(hot, "aria-hidden", "true");
	let hot_ic = el(ui, hot, Tag::Span, "pk-sb-lead");
	el(ui, hot, Tag::Span, "pk-sb-gap");
	let hot_n = el(ui, hot, Tag::Span, "pk-sb-n");
	let row = el(ui, bar, Tag::Div, "pk-sb-row");
	ui.set_attr(row, "data-preserve-focus", true);
	ui.set_attr(row, "role", "tablist");
	ui.set_attr(row, "aria-label", tr!("picker_bar.scopes"));
	let shape = shape::registered_property();
	ui.toggle_class(bar, "plain", shape.is_none());
	Bar {
		root: bar,
		whole: [body, shade, cast, edge, rim],
		ring,
		pill,
		lead,
		count,
		scope_n: String::new(),
		fact: None,
		item_ic: None,
		item: None,
		hot,
		hot_ic,
		hot_n,
		search: None,
		row,
		scopes: Vec::new(),
		active: None,
		typing: false,
		shape,
		rest: None,
		settled: Body::default(),
		moved: false,
		motion: None,
		face: false,
		moored: None,
		pill_min: if tap { TAP_PILL_MIN } else { PILL_MIN },
	}
}

impl Bar {
	/// Puts the bar by the sheet's rise `rise`: at its left edge, as wide,
	/// on the edge the sheet then clears. True when that moved it.
	pub(super) fn moor(&mut self, ui: &mut Document, rise: Option<Rise>) -> bool {
		if rise == self.moored {
			return false;
		}
		self.moored = rise;
		if let Some(r) = rise {
			ui.style(self.root)
				.var("--pk-left", Length::Px(r.left))
				.var("--pk-w", Length::Px(r.width))
				.var("--pk-edge", Length::Px(r.edge));
		}
		true
	}

	/// Puts the picker's search line `search` in the pill, between its lead
	/// and its count.
	pub(super) fn adopt(&mut self, ui: &mut Document, search: NodeId) {
		ui.insert_before(self.pill, search, Some(self.count));
		self.search = Some(search);
	}

	/// Completes the query with the bar's item at the end of the search line
	/// and shows its icon and fact ([`Shown`]); its completion fades in when
	/// the item changed. Call again whenever the search line was redrawn.
	pub(super) fn complete(&mut self, ui: &mut Document, shown: Shown) {
		let Shown { id, ghost, icon, fact } = shown;
		let new = self.item.is_some() && id != self.item;
		self.item = id;
		let (text, label) = match ghost {
			Ghost::None => (String::new(), false),
			Ghost::Rest(rest) => (rest, false),
			Ghost::Label(label) => (label, true),
		};
		ui.toggle_class(self.root, "ghosted", !text.is_empty());
		if let Some(search) = self.search {
			let old = ui
				.children(search)
				.iter()
				.copied()
				.find(|&c| ui.has_class(c, "pk-sb-gh"));
			if let Some(old) = old {
				ui.remove(old);
			}
			if !text.is_empty() {
				let gh = text_el(ui, search, "pk-sb-gh", &text);
				ui.toggle_class(gh, "label", label);
				ui.toggle_class(gh, "new", new);
			}
		}
		self.fact = fact;
		self.show_n(ui);
		self.item_ic = icon;
		self.show_lead(ui);
	}

	/// The pill's leading icon: the active scope's, else the selected item's,
	/// else the search glyph.
	fn show_lead(&self, ui: &mut Document) {
		let scope = self.active.and_then(|i| self.scopes[i].icon);
		chips::set_icon(ui, self.lead, Some(scope.or(self.item_ic).unwrap_or(Icon::Search)));
	}

	/// Shows the selected item's fact at the pill's end, else the active
	/// scope's count.
	fn show_n(&self, ui: &mut Document) {
		let n = self.fact.as_deref().unwrap_or(&self.scope_n);
		if ui.text_content(self.count) != n {
			ui.set_text(self.count, n);
			ui.set_text(self.hot_n, n);
		}
	}

	/// Whether a query is typed (`typing`): the pill then takes the whole
	/// bar, the bubbles flowing into it, and gives it back when the query
	/// empties.
	pub(super) const fn type_in(&mut self, typing: bool) {
		self.moved |= typing != self.typing;
		self.typing = typing;
	}

	/// Draws `scopes` and the `active` one: a button per scope (its icon,
	/// else its label's initial; its `dot`; its label and count as tooltip),
	/// the active one's icon and count in the pill, its hue on the bar.
	pub(super) fn draw(&mut self, ui: &mut Document, scopes: &[Value], active: Option<&str>) {
		let scopes: Vec<Props<'_>> = scopes
			.iter()
			.filter_map(|s| s.as_object().map(Props))
			.filter(|s| s.str("id").is_some())
			.collect();
		let ids = scopes.iter().filter_map(|s| s.str("id"));
		if !ids.eq(self.scopes.iter().map(|s| s.id.as_str())) {
			self.rebuild(ui, &scopes);
		}
		for (scope, s) in self.scopes.iter_mut().zip(&scopes) {
			if scope.drawn.as_ref() == Some(s.0) {
				continue;
			}
			scope.drawn = Some(s.0.clone());
			let label = text::plain(&s.text("label"));
			let icon = s.str("icon").and_then(icons::named);
			let count = s.count("count").map(|n| n as u64);
			let b = scope.button;
			let dot = tone(s.get("dot"));
			let parts = std::iter::once(("glyph", icon)).chain(dot.as_ref().map(|_| ("dot", None)));
			let rows = view::keyed_rows(
				ui,
				b,
				parts.map(|(kind, glyph)| ((kind, glyph.is_some()), (kind, glyph))),
				|doc, &(kind, glyph)| {
					if let Some(ic) = glyph {
						chips::append_icon(doc, b, ic)
					} else {
						el(doc, b, Tag::Span, if kind == "dot" { "pk-dot" } else { "pk-sb-l" })
					}
				},
			);
			for (node, (kind, glyph)) in rows {
				if let Some(ic) = glyph {
					chips::patch_icon_node(ui, node, ic);
				} else if kind == "dot" {
					if let Some(tone) = &dot {
						ui.set_attr(node, "data-tone", tone.clone());
					}
				} else {
					ui.set_text(node, &label.chars().take(1).collect::<String>());
				}
			}
			set_attr_opt(ui, b, "data-icon", icon.map(Icon::name));
			ui.set_attr(b, "aria-label", label.clone());
			let n = count.map_or_default(|n| format!("  {}", thousands(n)));
			let tip = format!("{label}{n}");
			ui.set_attr(b, "title", tip.clone());
			(scope.icon, scope.count, scope.label, scope.tip) = (icon, count, label, tip);
		}
		let at = active.and_then(|a| self.scopes.iter().position(|s| s.id == a));
		if at != self.active {
			// The ring's new hue wipes over the one it had.
			let was = self
				.active
				.and_then(|_| ui.node(self.root).style().computed.var_color("--pk-ring"))
				.unwrap_or(Rgba::TRANSPARENT);
			ui.style(self.ring).var("--pk-was", was);
			self.active = at;
			self.moved = true;
			// The pill's face dissolves to the new scope's.
			self.face = !self.face;
			ui.toggle_class(self.pill, "face-a", self.face);
			ui.toggle_class(self.pill, "face-b", !self.face);
			// The hot face's count waits for the absorbed bubble's glyph too.
			ui.toggle_class(self.hot, "face-a", self.face);
			ui.toggle_class(self.hot, "face-b", !self.face);
		}
		let cur = at.map(|i| &self.scopes[i]);
		ui.toggle_class(self.root, "scoped", cur.is_some());
		set_attr_opt(ui, self.root, "data-icon", cur.and_then(|s| s.icon).map(Icon::name));
		self.show_lead(ui);
		// The lead gives the active scope up, as its bubble took it.
		set_attr_opt(ui, self.lead, "data-pk", cur.map(|_| "scope"));
		set_attr_opt(ui, self.lead, "data-v", cur.map(|s| s.id.as_str()));
		set_attr_opt(ui, self.lead, "aria-label", cur.map(|s| s.label.as_str()));
		set_attr_opt(ui, self.lead, "aria-pressed", cur.map(|_| "true"));
		set_attr_opt(ui, self.lead, "aria-hidden", cur.is_none().then_some("true"));
		set_attr_opt(ui, self.lead, "title", cur.map(|s| s.tip.as_str()));
		self.scope_n = cur.and_then(|s| s.count).map_or_default(thousands);
		self.show_n(ui);
		chips::set_icon(ui, self.hot_ic, cur.and_then(|s| s.icon));
		for (i, scope) in self.scopes.iter().enumerate() {
			let on = Some(i) == at;
			ui.set_attr(scope.button, "aria-selected", if on { "true" } else { "false" });
		}
	}

	/// Replaces the buttons with one per entry of `scopes`. A scope that
	/// stays keeps its blob where it is; a new one starts inside the pill's
	/// end.
	fn rebuild(&mut self, ui: &mut Document, scopes: &[Props<'_>]) {
		let body = self.now(ui);
		self.stop(ui);
		let d = self
			.rest
			.as_ref()
			.map_or_else(|| f64::from(HEIGHT), |r| r.d);
		let end = Blob { x: Spring::at(body.pill.x - d / 2.0), s: Spring::at(PARKED) };
		let active = self.active.map(|i| self.scopes[i].id.clone());
		let old = std::mem::take(&mut self.scopes);
		let mut blobs = Vec::with_capacity(scopes.len());
		let ids = scopes
			.iter()
			.filter_map(|s| s.str("id"))
			.map(|id| (id.to_owned(), id));
		let buttons = view::keyed_rows(ui, self.row, ids, |ui, &id| {
			let b = ui.create(Tag::Button);
			for c in ["pk-sb", "off"] {
				ui.add_class(b, c);
			}
			ui.set_attr(b, "role", "tab");
			ui.set_attr(b, "data-pk", "scope");
			ui.set_attr(b, "data-v", id.to_owned());
			b
		});
		for (b, id) in buttons {
			let was = old.iter().position(|o| o.id == id);
			blobs.push(was.and_then(|i| body.blobs.get(i)).copied().unwrap_or(end));
			self.scopes.push(Scope {
				id:     id.to_owned(),
				button: b,
				icon:   None,
				count:  None,
				label:  String::new(),
				tip:    String::new(),
				drawn:  None,
			});
		}
		self.active = active.and_then(|a| self.scopes.iter().position(|s| s.id == a));
		self.settled = Body { pill: body.pill, blobs };
		self.moved = true;
	}

	/// The body as it is now: mid-flight at the running flow's keyframe,
	/// else settled.
	fn now(&self, ui: &Document) -> Body {
		let flying = self.motion.as_ref().and_then(|m| {
			let ms = ui.anim_current_time(*m.anims.first()?)?;
			#[expect(
				clippy::cast_possible_truncation,
				clippy::cast_sign_loss,
				reason = "a keyframe index"
			)]
			let at = (ms.max(0.0) / 1000.0 * SAMPLE_HZ) as usize;
			m.bodies
				.get(at.min(m.bodies.len().saturating_sub(1)))
				.cloned()
		});
		flying.unwrap_or_else(|| self.settled.clone())
	}

	/// Ends the running flow where it is.
	fn stop(&mut self, ui: &mut Document) {
		for anim in self.motion.take().into_iter().flat_map(|m| m.anims) {
			ui.anim_cancel(anim);
		}
	}

	/// Writes the resting look of `rest`: the pill's width, each button's
	/// place (`.off` while its scope waits in the pill), and the body's
	/// layers' and the ring's shapes.
	fn place(&self, ui: &mut Document, rest: &Rest) {
		ui.style(self.pill).set(P::Width, rest.pill);
		ui.style(self.hot).set(P::Width, rest.pill);
		for (scope, &(x, shown)) in self.scopes.iter().zip(&rest.blobs) {
			let b = scope.button;
			ui.style(b)
				.set(P::Width, rest.d)
				.set(P::Left, x - rest.d / 2.0);
			ui.toggle_class(b, "off", !shown);
			set_attr_opt(ui, b, "aria-hidden", (!shown).then_some("true"));
			set_attr_opt(ui, b, "tabindex", (!shown).then_some("-1"));
		}
		let Some(shape) = self.shape else { return };
		let body = rest.body();
		let whole = RestShape(rects(rest.d, body.pill.x, body.blobs.iter()).collect());
		for layer in self.whole {
			ui.style(layer).bind(shape, whole.clone());
		}
		let ring = RestShape(rects(rest.d, body.pill.x, self.ringed(&body)).collect());
		ui.style(self.ring).bind(shape, ring);
	}

	/// The blob the ring runs around with the pill: the active scope's.
	fn ringed<'a>(&self, body: &'a Body) -> impl ExactSizeIterator<Item = &'a Blob> + use<'a> {
		// Without one the pill stands in twice: the shape keeps its topology.
		self.active.and_then(|a| body.blobs.get(a)).into_iter()
	}

	/// Flows the body from where it is to `to` on springs ([`plan`]), as
	/// keyframes of the shapes and the buttons.
	fn flow(&mut self, ui: &mut Document, to: &Rest) {
		let Some(shape) = self.shape else { return };
		let mut body = self.now(ui);
		self.stop(ui);
		body
			.blobs
			.resize(to.blobs.len(), to.folded().blobs.first().copied().unwrap_or_default());
		let goals = plan(&mut body, to);

		let lively = SpringParams::from_duration(FLOW_S, BOUNCE);
		let calm = SpringParams::from_duration(FLOW_S, 0.0);
		let dt = 1.0 / SAMPLE_HZ;
		let start = body.pill.x;
		let mut bodies = Vec::new();
		let mut t = 0.0_f64;
		while t < MAX_S && !(t > 0.1 && at_rest(&body, to.pill, &goals, t)) {
			bodies.push(body.clone());
			body.pill.step(to.pill, calm.k, calm.c, dt);
			for (b, goal) in body.blobs.iter_mut().zip(&goals) {
				let since = t + dt - goal.delay;
				b.x.step(goal.x, lively.k, lively.c, since.clamp(0.0, dt));
				b.s.step(goal.s, calm.k, calm.c, (since - goal.linger).clamp(0.0, dt));
			}
			t += dt;
		}
		// The last keyframe is the goals themselves; the resting look
		// ([`Bar::place`]) takes over as the animations end.
		bodies.push(Body {
			pill:  Spring::at(to.pill),
			blobs: goals
				.iter()
				.map(|goal| Blob { x: Spring::at(goal.x), s: Spring::at(goal.s) })
				.collect(),
		});

		// Fit runs after layout. Snapshot the bar's shared corner and the
		// ring's hues once for this flow, not once per spring sample.
		let radius = ui
			.node(self.root)
			.style()
			.base
			.var_length("--pk-sb-r")
			.unwrap_or(CAPSULE);
		let hues = self.active.and_then(|_| {
			let style = &ui.node(self.ring).style().base;
			Some((
				style.var_color("--pk-was").unwrap_or(Rgba::TRANSPARENT),
				style.var_color("--pk-ring")?,
			))
		});
		let mut whole = Vec::with_capacity(bodies.len());
		let mut ring = Vec::with_capacity(bodies.len());
		let mut hot = Vec::with_capacity(if self.active.is_some() {
			bodies.len()
		} else {
			0
		});
		// The hot face's box at rest (placed before the flow) and its corner.
		#[expect(clippy::cast_possible_truncation, reason = "px on a bar")]
		let (face, round) = (Rect::new(0.0, 0.0, to.pill as f32, to.d as f32), (to.d / 2.0) as f32);
		let mut buttons: Vec<Vec<Keyframe>> = (0..goals.len())
			.map(|_| Vec::with_capacity(bodies.len()))
			.collect();
		#[expect(clippy::cast_precision_loss, reason = "a keyframe index")]
		for (i, body) in bodies.iter().enumerate() {
			let t = i as f64 * dt;
			// The body is liquid for as long as something has a way to go.
			let astir = body
				.blobs
				.iter()
				.zip(&goals)
				.map(|(b, goal)| {
					((b.x.x - goal.x).abs() / (to.d / 2.0)).max((b.s.x - goal.s).abs() * 2.0)
				})
				.fold((body.pill.x - to.pill).abs() / (to.d / 2.0), f64::max)
				.min(1.0);
			let k = GOO * to.d * (1.0 - (1.0 - astir).powi(2));
			let parts = rects(to.d, body.pill.x, body.blobs.iter());
			whole.push(Keyframe::new().set(shape, union(k, parts, &radius)));
			let parts = rects(to.d, body.pill.x, self.ringed(body));
			let mut frame = Keyframe::new().set(shape, union(k, parts, &radius));
			if self.active.is_some() {
				// The new hue spreads from where the pill ended: left over
				// the pill's old one, right over the incoming bubble.
				let over = ease((t - dt) / WIPE_S);
				let cover = ease(t / COVER_S);
				let old = start * (1.0 - over) - FEATHER * over;
				let new = old + FEATHER;
				let end = (start + (to.w + FEATHER - start) * cover).max(new);
				// The active face shows where the new hue lies.
				#[expect(clippy::cast_possible_truncation, reason = "px on a bar")]
				let shown = Rect::new(new as f32, 0.0, (end - new).max(0.0) as f32, to.d as f32);
				hot.push(clip_frame(face, shown, round));
				frame = frame.set(P::BackgroundColor, Rgba::TRANSPARENT);
				if let Some((was, now)) = hues {
					let stop = |color, at: f64| ColorStop { color, position: Some(Length::from(at)) };
					let gradient = Image::Linear(LinearGradient {
						direction:     LinearDirection::Angle(90.0),
						interpolation: css::GradientInterpolation::Srgb,
						repeating:     false,
						stops:         [
							stop(was, old),
							stop(now, new),
							stop(now, end),
							stop(Rgba::TRANSPARENT, end + FEATHER),
						]
						.into(),
					});
					frame = frame.set(P::BackgroundImage, css::Value::Images([gradient].into()));
				}
			}
			ring.push(frame);
			for ((frames, b), &(x, _)) in buttons.iter_mut().zip(&body.blobs).zip(&to.blobs) {
				// A button shows as far as its blob has cleared the pill and
				// grown: none flies over the pill's face or its neighbour's.
				let clear = ((b.x.x - body.pill.x) / (GAP + to.d / 2.0)).clamp(0.0, 1.0);
				let grown = ((b.s.x - PARKED) / (1.0 - PARKED)).clamp(0.0, 1.0);
				frames.push(
					Keyframe::new()
						.set(P::Transform, [
							Transform::translate_x(b.x.x - x),
							Transform::scale(b.s.x.clamp(0.0, 1.25) as f32),
						])
						.set(P::Opacity, clear * grown),
				);
			}
		}
		#[expect(clippy::cast_precision_loss, reason = "a keyframe count")]
		let ms = (bodies.len() - 1) as f64 * dt * 1000.0;
		let run = || timing(ms, TimingFunction::Linear, Fill::None);
		let mut anims = Vec::with_capacity(self.whole.len() + 2 + buttons.len());
		let [layers @ .., last] = self.whole;
		for layer in layers {
			anims.push(ui.animate(layer, whole.clone(), run()));
		}
		anims.push(ui.animate(last, whole, run()));
		anims.push(ui.animate(self.ring, ring, run()));
		if !hot.is_empty() {
			anims.push(ui.animate(self.hot, hot, run()));
		}
		for (scope, frames) in self.scopes.iter().zip(buttons) {
			anims.push(ui.animate(scope.button, frames, run()));
		}
		self.motion = Some(Motion { anims, bodies });
	}
}

/// Lays bar `bar` out in its box (`zoom`: the region's) and moves its body
/// there: flowing when it opens and when the scopes or the active one
/// changed, at once when only its box did.
pub(super) fn fit(ui: &mut Document, bar: &mut Bar, zoom: f32) {
	let size = ui.box_size(bar.root);
	let (w, d) = (f64::from(size.w / zoom), f64::from(size.h / zoom));
	if w <= 0.0 || d <= 0.0 {
		return;
	}
	// A query longer than the pill shows its end, where it is typed.
	if let Some(search) = bar.search {
		let over = ui.scroll_size(search).w - ui.client_size(search).w;
		ui.set_scroll(search, over.max(0.0), 0.0);
	}
	let rest = Rest::of(bar.scopes.len(), bar.active, w, d, bar.typing, bar.pill_min);
	let moved = std::mem::take(&mut bar.moved);
	if !moved && bar.rest.as_ref() == Some(&rest) {
		return;
	}
	let opens = bar.rest.is_none();
	let resized = bar
		.rest
		.as_ref()
		.is_some_and(|r| (r.w - w).abs() > 0.01 || (r.d - d).abs() > 0.01);
	let still = resized || !(opens || moved);
	bar.place(ui, &rest);
	if opens {
		bar.settled = rest.folded();
	}
	if still {
		bar.stop(ui);
	} else {
		bar.flow(ui, &rest);
	}
	bar.settled = rest.body();
	bar.rest = Some(rest);
}

/// Whether `body` is where `goals` and the pill's width `pill` put it, and
/// every delayed blob has set off (`t` s in).
fn at_rest(body: &Body, pill: f64, goals: &[Goal], t: f64) -> bool {
	let calm = |s: Spring, to: f64, slack: f64| (s.x - to).abs() < slack && s.v.abs() < slack * 40.0;
	calm(body.pill, pill, 0.05)
		&& body.blobs.iter().zip(goals).all(|(b, goal)| {
			t >= goal.delay + goal.linger && calm(b.x, goal.x, 0.05) && calm(b.s, goal.s, 0.002)
		})
}

/// Smoothstep of `t` clamped to 0–1.
fn ease(t: f64) -> f64 {
	let t = t.clamp(0.0, 1.0);
	t * t * (3.0 - 2.0 * t)
}

/// The pill and its bubbles in a bar `d` px tall. An empty row keeps
/// one parked bubble, so the ring always has two contours to interpolate.
fn rects<'a>(
	d: f64,
	pill: f64,
	blobs: impl ExactSizeIterator<Item = &'a Blob>,
) -> impl Iterator<Item = [Length; 4]> {
	let bubble =
		move |x: f64, size: f64| [x - size / 2.0, (d - size) / 2.0, size, size].map(Length::from);
	let parked = (blobs.len() == 0).then(|| bubble(pill - d / 2.0, d * PARKED));
	let face = [Length::ZERO, Length::ZERO, Length::from(pill.max(0.0)), Length::Percent(100.0)];
	std::iter::once(face)
		.chain(blobs.map(move |b| bubble(b.x.x, d * b.s.x.clamp(0.0, 1.25))))
		.chain(parked)
}

/// The body's `-stencil-shape`, `k` px smooth.
fn union(k: f64, parts: impl Iterator<Item = [Length; 4]>, radius: &Length) -> ShapeUnion {
	ShapeUnion {
		smoothness: Length::from(k),
		shapes:     parts
			.map(|rect| RoundRect::new(rect, radius.clone()))
			.collect(),
	}
}

const CAPSULE: Length = Length::Percent(50.0);

/// At rest a theme can change the sheet's corner without a new fit.
/// The five layers share the same rectangles.
#[derive(Clone, Debug, PartialEq)]
struct RestShape(Arc<[[Length; 4]]>);

impl css::Binding for RestShape {
	fn resolve(&self, vars: &mut dyn css::Variables) -> Option<css::Value> {
		let radius = vars.length("--pk-sb-r").unwrap_or(CAPSULE);
		Some(union(0.0, self.0.iter().cloned(), &radius).into())
	}
}

impl fmt::Display for RestShape {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("shape-union(0px")?;
		for [x, y, w, h] in self.0.iter() {
			write!(f, ", round-rect({x} {y} {w} {h} / var(--pk-sb-r, 50%))")?;
		}
		f.write_str(")")
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	const D: f64 = 34.0;
	const SLOT: f64 = D + GAP;

	/// The scopes shown as bubbles in `rest`, left to right.
	fn row(rest: &Rest) -> Vec<usize> {
		let mut shown: Vec<usize> = (0..rest.blobs.len()).filter(|&j| rest.blobs[j].1).collect();
		shown.sort_by(|&a, &b| rest.blobs[a].0.total_cmp(&rest.blobs[b].0));
		shown
	}

	#[test]
	fn the_row_starts_after_the_active_scope_and_wraps() {
		assert_eq!(row(&Rest::of(5, None, 600.0, D, false, PILL_MIN)), [0, 1, 2, 3, 4]);
		let rest = Rest::of(5, Some(2), 600.0, D, false, PILL_MIN);
		assert_eq!(row(&rest), [3, 4, 0, 1]);
		// The active scope waits inside the pill's end, and the pill takes
		// the room its bubble gave up.
		assert_eq!(rest.blobs[2], (rest.pill - D / 2.0, false));
		assert_eq!(rest.pill, 600.0 - 4.0 * SLOT);
		assert_eq!(rest.blobs[3].0, rest.pill + GAP + D / 2.0);
	}

	#[test]
	fn bubbles_that_would_starve_the_pill_are_cut_from_the_rows_end() {
		// Nine bubbles want 360px beside a pill of at least 132.
		let rest = Rest::of(9, None, 400.0, D, false, PILL_MIN);
		assert_eq!(row(&rest), [0, 1, 2, 3, 4, 5]);
		assert_eq!(rest.pill, 400.0 - 6.0 * SLOT);
		// However few fit, the scope after the active one leads them.
		assert_eq!(row(&Rest::of(9, Some(7), 220.0, D, false, PILL_MIN)), [8, 0]);
		let none = Rest::of(9, Some(7), 150.0, D, false, PILL_MIN);
		assert!(row(&none).is_empty());
		assert_eq!(none.pill, 150.0);
	}

	#[test]
	fn the_next_scope_flows_into_the_pill_and_the_old_one_buds_off_the_rows_end() {
		let from = Rest::of(4, Some(0), 600.0, D, false, PILL_MIN);
		let to = Rest::of(4, Some(1), 600.0, D, false, PILL_MIN);
		let mut body = from.body();
		let goals = plan(&mut body, &to);
		// The pill's neighbour slides into its end from where it is.
		assert_eq!(body.blobs[1].x.x, from.blobs[1].0);
		assert_eq!((goals[1].x, goals[1].s, goals[1].delay), (to.pill - D / 2.0, PARKED, 0.0));
		// The rest close up a slot each, one after another.
		for j in [2, 3] {
			assert_eq!(body.blobs[j].x.x, from.blobs[j].0);
			assert_eq!((goals[j].x, goals[j].s), (from.blobs[j].0 - SLOT, 1.0));
		}
		assert!(0.0 < goals[2].delay && goals[2].delay < goals[3].delay);
		// The old scope does not cross the row from the pill: it buds from
		// under the last bubble, which is leaving the place it is bound for.
		assert_eq!((body.blobs[0].x.x, body.blobs[0].s.x), (from.blobs[3].0, PARKED));
		assert_eq!((goals[0].x, goals[0].s), (from.blobs[3].0, 1.0));
		assert!(goals[0].delay > goals[3].delay);
	}

	#[test]
	fn a_scope_far_down_the_row_goes_where_it_is_as_the_old_one_leaves_the_pill() {
		// Back a scope: the row's last bubble becomes active, three slots
		// from the pill.
		let from = Rest::of(4, Some(1), 600.0, D, false, PILL_MIN);
		let to = Rest::of(4, Some(0), 600.0, D, false, PILL_MIN);
		let mut body = from.body();
		let goals = plan(&mut body, &to);
		assert_eq!((goals[0].x, goals[0].s), (from.blobs[0].0, 0.0));
		// The scope it replaces is one slot from its place: it slides out
		// of the pill's end.
		assert_eq!(body.blobs[1], from.body().blobs[1]);
		assert_eq!((goals[1].x, goals[1].s), (to.pill + GAP + D / 2.0, 1.0));
	}

	#[test]
	fn an_opening_bar_pours_its_bubbles_out_of_the_pills_end() {
		let to = Rest::of(4, None, 600.0, D, false, PILL_MIN);
		let mut body = to.folded();
		let goals = plan(&mut body, &to);
		let end = to.pill - D / 2.0;
		for (j, (blob, goal)) in body.blobs.iter().zip(&goals).enumerate() {
			assert_eq!((blob.x.x, blob.s.x), (end, PARKED), "bubble {j} starts in the pill");
			assert_eq!((goal.x, goal.s), (to.blobs[j].0, 1.0));
		}
		assert!(goals.is_sorted_by(|a, b| a.delay < b.delay));
	}

	#[test]
	fn a_typed_query_takes_the_whole_bar_and_gives_the_bubbles_back_in_place() {
		let scopes = Rest::of(4, Some(1), 600.0, D, false, PILL_MIN);
		let typed = Rest::of(4, Some(1), 600.0, D, true, PILL_MIN);
		assert!(row(&typed).is_empty());
		assert_eq!(typed.pill, 600.0);
		// Typing: the pill reaches over the row. A bubble far from its new
		// end goes where it is; the ones by the end slide under it.
		let mut body = scopes.body();
		let goals = plan(&mut body, &typed);
		let end = 600.0 - D / 2.0;
		assert_eq!((goals[2].x, goals[2].s), (scopes.blobs[2].0, 0.0));
		assert_eq!((goals[3].x, goals[3].s), (end, PARKED));
		assert_eq!((goals[0].x, goals[0].s), (end, PARKED));
		// The query emptied: the pill lies over the places it gives back, so
		// a bubble far from the end buds at its own as the pill uncovers it.
		let mut body = typed.body();
		let goals = plan(&mut body, &scopes);
		assert_eq!((body.blobs[2].x.x, body.blobs[2].s.x), (scopes.blobs[2].0, PARKED));
		assert_eq!((goals[2].x, goals[2].s), (scopes.blobs[2].0, 1.0));
		assert_eq!(body.blobs[3].x.x, end, "the last ones slide out of the pill's end");
		assert_eq!((goals[3].x, goals[3].s), (scopes.blobs[3].0, 1.0));
	}
}
