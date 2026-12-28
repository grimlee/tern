//! Overlays (`docs/src/elements/chrome.md`): floating glass panels in the
//! `layer` region (completion popups, pickers, dialogs, sheets).
//!
//! The node's element covers the layer and lets the pointer through; inside
//! it an optional dim backdrop (`modal`: dims what is under it and takes the
//! pointer) and the glass card (the design system's glass recipe with rim
//! light, arriving with `popIn`). The card holds an optional title row
//! (`head` spans) and the body, the slot the view draws the children into.
//!
//! `anchor` places the card: `center` (default), `top` and `bottom` by CSS;
//! `{node, side}` beside that node's element and `{caret}` at an editor's
//! caret are placed by [`fit`] after every sync (the anchor may move),
//! flipping to the other side when that has more room and clamped inside
//! the layer ([`stencil_ui::placement::place`]). A caret-anchored card hides
//! while its pane or window is unfocused (`.sf-unfocused`, `.sf-blurred`; the
//! phone's strip stays): it serves the editor being typed in. `size` is
//! `sm`/`md`/`lg` widths or `full`, a sheet covering the layer.
//!
//! `side` docks the card to an edge of the layer instead (it wins over
//! `anchor`): `right` and `left` are full-height edge sheets, `bottom` a
//! drawer with rounded top corners and a grabber. `variant: "inset"` floats
//! either 8px off the edges, rounded, with the overlay's shadow (`edge`, the
//! default, sits flush). There `size` is `sm`/`md`/`lg` (the sheet's width,
//! the drawer's height) or a fraction of the layer in (0, 1], set on the
//! card as `--ov-size`. The card slides in from its edge.
//!
//! DOM: `div.sf-overlay.at-<anchor>.sz-<size>[.modal]` (docked:
//! `.at-side.side-<edge>[.inset]`, no `sz-` class for a fraction) `>
//! [div.sf-ov-dim, div.sf-ov-card(role=dialog,
//! aria-modal)[.above][.nohead][.foot] > [div.sf-ov-head > [span.sf-ov-ic,
//! span.sf-ov-title, span.sf-ov-meta, div.sf-ov-end], div.sf-ov-body,
//! div.sf-ov-foot]]`. The icon is the `icon` prop, else omp panel sheets'
//! (`role` `omp.overlay.<name>`, [`sheet_icon`]); `meta` spans follow the
//! title, dim. The children are the body's, except the `end` child (drawn at
//! the head's end) and the `foot` child (drawn in the footer bar under the
//! body).
//!
//! Modal panels with `lightDismiss`, including omp's read-only panels
//! ([`LIGHT_DISMISS`]), use the shared light-dismiss stack. Outside input
//! requests Escape from the program ([`Output::Escape`]).
//!
//! On a phone ([`crate::Env::phone`]) every card not anchored to a node or
//! caret is a bottom sheet ([`crate::kinds::phone_sheet`]): `.ph` on the
//! element (`.ph-lg` at the large detent), a grabber
//! (`div.sf-ov-grab`) first in the card, and for the read-only panels a
//! Done capsule (`button.sf-ov-done`) at the head's end. A caret-anchored
//! card (`/` and `@` suggestions) docks above the composer as a full-width
//! strip instead (`.ph-strip`).

use serde_json::Value;
use stencil_term::{Node, surface::Derived};
use stencil_ui::{
	Document, InlineStyle, NodeId, Tag,
	css::Length,
	gfx,
	placement::Side,
	top_layer::{Anchor as BoxAnchor, AnchorPlacement, AnchorSizing, LayerTier},
};
use tern_icons::Icon;

use crate::{
	icons,
	kinds::{chips, mention_phone, panels_phone, phone_sheet},
	props::Props,
	text::{self, Span},
	view::{Cx, FitWhen, Mounted, Output, Pass, State},
};

/// Roles of omp's read-only panel sheets, which a press outside their card
/// closes (sheets that ask or edit something keep to Escape and their
/// buttons, so a stray click loses nothing).
const LIGHT_DISMISS: [&str; 8] = [
	"omp.overlay.report",
	"omp.overlay.context",
	"omp.overlay.usage",
	"omp.overlay.sessionInfo",
	"omp.overlay.jobs",
	"omp.overlay.hotkeys",
	"omp.overlay.btwHistory",
	"omp.overlay.spotlight",
];

/// omp's interactive console: a black terminal floating over the live view.
/// It is modal for the program's keys only, so it neither dims nor holds
/// what is under it (a phone's is a sheet like any other).
const CONSOLE: &str = "omp.overlay.console";

/// The composer a caret-anchored strip docks above on a phone: the dock's
/// composer column (`composerPart: "composer"`, omp's editor column), or
/// omp's field.
const COMPOSER: &str = ".sf-col[data-composer-part='composer'], .sf-col[data-role='omp.field']";

/// Gap between an anchored card and its anchor, in px.
pub(crate) const GAP: f32 = 4.0;
/// Closest an anchored card comes to the layer's edges, in px.
pub(crate) const MARGIN: f32 = 8.0;
/// How far a caret-anchored card sits left of the caret, so its rows'
/// text lines up with the typed text (the card's inner padding), in px.
const CARET_INSET: f32 = 10.0;

/// Where an overlay goes.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Anchor {
	/// Centered in the layer.
	Center,
	/// Near the top.
	Top,
	/// Near the bottom.
	Bottom,
	/// Beside node `id`'s element, on `side` when it fits.
	Node {
		/// The node.
		id:   String,
		/// The preferred side.
		side: Side,
	},
	/// At the caret of editor `id`.
	Caret(String),
	/// Docked to an edge of the layer (`side`).
	Edge(Edge),
}

/// The layer edge a docked sheet or drawer sits on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edge {
	/// A full-height sheet on the left.
	Left,
	/// A full-height sheet on the right.
	Right,
	/// A drawer along the bottom.
	Bottom,
}

impl Edge {
	/// Parses the wire `side`; anything else docks nowhere.
	fn parse(side: Option<&str>) -> Option<Self> {
		match side? {
			"left" => Some(Self::Left),
			"right" => Some(Self::Right),
			"bottom" => Some(Self::Bottom),
			_ => None,
		}
	}

	/// The edge's class suffix.
	const fn class(self) -> &'static str {
		match self {
			Self::Left => "left",
			Self::Right => "right",
			Self::Bottom => "bottom",
		}
	}
}

impl Anchor {
	/// Parses the wire `side` (an edge wins) and `anchor`; anything unknown
	/// centers.
	fn parse(value: Option<&Value>, side: Option<&str>) -> Self {
		if let Some(edge) = Edge::parse(side) {
			return Self::Edge(edge);
		}
		match value {
			Some(Value::String(s)) if s == "top" => Self::Top,
			Some(Value::String(s)) if s == "bottom" => Self::Bottom,
			Some(Value::Object(o)) => {
				let p = Props(o);
				if let Some(id) = p.str("caret") {
					Self::Caret(id.to_owned())
				} else if let Some(id) = p.str("node") {
					Self::Node {
						id:   id.to_owned(),
						side: if p.str("side") == Some("above") {
							Side::Above
						} else {
							Side::Below
						},
					}
				} else {
					Self::Center
				}
			},
			_ => Self::Center,
		}
	}

	/// The anchor's class suffix.
	const fn class(&self) -> &'static str {
		match self {
			Self::Center => "center",
			Self::Top => "top",
			Self::Bottom => "bottom",
			Self::Node { .. } => "node",
			Self::Caret(_) => "caret",
			Self::Edge(_) => "side",
		}
	}
}

/// A drawn overlay.
#[derive(Default)]
struct Ov {
	/// Input enrollment is limited to the currently focused pane; other
	/// panes retain their existing local CSS presentation.
	presentation: Option<(LayerTier, bool)>,
	light:        bool,
	/// The backdrop (modal).
	dim:          Option<NodeId>,
	/// The glass card.
	card:         Option<NodeId>,
	/// The title row.
	head:         Option<NodeId>,
	/// The title row's role icon holder and title text.
	icon:         Option<NodeId>,
	title:        Option<NodeId>,
	/// The icon drawn.
	shown:        Option<Icon>,
	/// The `meta` holder, the `end` child's and the `foot` child's.
	meta:         Option<NodeId>,
	end:          Option<NodeId>,
	foot:         Option<NodeId>,
	/// Meta spans drawn.
	metas:        Vec<Span>,
	/// The body (children slot, scrolls).
	body:         Option<NodeId>,
	/// Head spans drawn.
	spans:        Vec<Span>,
	/// The anchor.
	anchor:       Option<Anchor>,
	/// Inline style set on the card: by [`fit`] for the anchored cards, a
	/// docked card's `--ov-size` fraction by [`draw`].
	style:        InlineStyle,
	/// The phone sheet's grabber and Done capsule, once drawn on a phone.
	phone:        Option<phone_sheet::Parts>,
	/// A phone suggestion strip's All commands row and Commands head.
	strip:        Option<phone_sheet::Strip>,
	/// A phone `@` strip's crumb and file peek ([`mention_phone`]).
	files:        Option<mention_phone::Parts>,
	/// An omp panel's phone parts ([`panels_phone`]).
	panel:        panels_phone::Panel,
	/// It floats over a live view ([`CONSOLE`]).
	floats:       bool,
	/// Props epoch last drawn.
	props:        Derived<()>,
}

/// The ids of `node`'s children drawn at the head's end and in the footer
/// (the `end` and `foot` props naming a child).
fn parts(node: &Node) -> (Option<&str>, Option<&str>) {
	let p = Props(node.props());
	let child = |prop: &str| {
		p.str(prop)
			.filter(|id| node.children().iter().any(|c| &**c == *id))
	};
	let end = child("end");
	(end, child("foot").filter(|id| end != Some(*id)))
}

/// The card of overlay `m` (its inside: a press elsewhere, as on the
/// backdrop, is outside it); `None` for other kinds.
pub(crate) fn card(m: &Mounted) -> Option<NodeId> {
	m.get::<Ov>()?.card
}

/// Whether overlay `m` covers the view: a modal or full one, except the
/// floating [`CONSOLE`].
pub(crate) fn covers(ui: &Document, m: &Mounted) -> bool {
	(ui.has_class(m.el, "modal") || ui.has_class(m.el, "sz-full"))
		&& !m.get::<Ov>().is_some_and(|o| o.floats)
}

/// Builds or patches an overlay and places its children.
pub fn render(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, pass: Pass) {
	let epoch = cx.doc().node_epoch(node);
	if pass.first || cx.st.look.force || m.get::<Ov>().is_none_or(|o| o.props.get(epoch).is_none()) {
		draw(cx, node, m, pass);
		m.state::<Ov>().props.set(epoch, ());
	}
	let Some(o) = m.get::<Ov>() else { return };
	let (Some(body), Some(end), Some(foot)) = (o.body, o.end, o.foot) else {
		return;
	};
	let (end_id, foot_id) = parts(node);
	let mut kids = Vec::new();
	kids.extend(cx.place_children(end, end_id.as_slice()));
	kids.extend(cx.place_children(foot, foot_id.as_slice()));
	let rest: Vec<&str> = node
		.children()
		.iter()
		.map(|id| &**id)
		.filter(|id| end_id != Some(*id) && foot_id != Some(*id))
		.collect();
	kids.extend(cx.place_children(body, &rest));
	m.kids = kids;
	if let Some(o) = m.get::<Ov>().filter(|o| o.phone.is_some() && cx.env.phone)
		&& let (Some(card), Some(head)) = (o.card, o.head)
	{
		panels_phone::render(cx, node, &o.panel.clone(), [m.el, card, head, body]);
	}
}

/// Builds or patches the overlay's own parts.
fn draw(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, pass: Pass) {
	let el = m.el;
	if pass.first {
		cx.on(el, stencil_ui::EventKind::Dismiss, move |st, _, ev| {
			if ev.target == el {
				ev.prevent();
				st.out.push(Output::Escape);
			}
		});
	}
	let ui = &mut *cx.ui;
	if pass.first || m.get::<Ov>().is_none_or(|o| o.card.is_none()) {
		let dim = ui.create(Tag::Div);
		ui.add_class(dim, "sf-ov-dim");
		ui.set_attr(dim, "aria-hidden", "true");
		let card = ui.create(Tag::Div);
		ui.add_class(card, "sf-ov-card");
		ui.add_class(card, "nohead");
		ui.set_attr(card, "role", "dialog");
		let head = ui.create(Tag::Div);
		ui.add_class(head, "sf-ov-head");
		// Hidden until `head` has spans (the first draw compares against none).
		ui.add_class(head, "sf-hidden");
		let icon = ui.create(Tag::Span);
		ui.add_class(icon, "sf-ov-ic");
		ui.add_class(icon, "sf-hidden");
		ui.set_attr(icon, "aria-hidden", "true");
		let title = ui.create(Tag::Span);
		ui.add_class(title, "sf-ov-title");
		let meta = ui.create(Tag::Span);
		ui.add_class(meta, "sf-ov-meta");
		ui.add_class(meta, "sf-hidden");
		let end = ui.create(Tag::Div);
		ui.add_class(end, "sf-ov-end");
		ui.add_class(end, "sf-hidden");
		ui.append(head, icon);
		ui.append(head, title);
		ui.append(head, meta);
		ui.append(head, end);
		let body = ui.create(Tag::Div);
		ui.add_class(body, "sf-ov-body");
		let foot = ui.create(Tag::Div);
		ui.add_class(foot, "sf-ov-foot");
		ui.add_class(foot, "sf-hidden");
		ui.append(card, head);
		ui.append(card, body);
		ui.append(card, foot);
		ui.append(el, dim);
		ui.append(el, card);
		m.slot = Some(body);
		m.fit = Some(FitWhen { always: true, ..FitWhen::default() });
		*m.state::<Ov>() = Ov {
			dim: Some(dim),
			card: Some(card),
			head: Some(head),
			icon: Some(icon),
			title: Some(title),
			meta: Some(meta),
			end: Some(end),
			foot: Some(foot),
			body: Some(body),
			..Ov::default()
		};
	}
	let ui = &mut *cx.ui;
	let p = Props(node.props());
	let anchor = Anchor::parse(p.get("anchor"), p.str("side"));
	let edge = match anchor {
		Anchor::Edge(edge) => Some(edge),
		_ => None,
	};
	let modal = p.flag("modal");
	let default_size = if matches!(anchor, Anchor::Caret(_) | Anchor::Node { .. }) {
		"sm"
	} else {
		"md"
	};
	// A docked card also takes a fraction of the layer; it has no `full`.
	let fraction = edge
		.and_then(|_| p.num("size"))
		.filter(|f| *f > 0.0 && *f <= 1.0);
	let size = p
		.str("size")
		.filter(|s| matches!(*s, "sm" | "md" | "lg") || (*s == "full" && edge.is_none()))
		.unwrap_or(default_size);
	let size = if fraction.is_some() { "" } else { size };
	let spans = p.text("head");
	let o = m.state::<Ov>();
	let (Some(dim), Some(card), Some(head)) = (o.dim, o.card, o.head) else {
		return;
	};
	for s in ["sm", "md", "lg", "full"] {
		ui.toggle_class(el, &format!("sz-{s}"), s == size);
	}
	for a in ["center", "top", "bottom", "node", "caret", "side"] {
		ui.toggle_class(el, &format!("at-{a}"), a == anchor.class());
	}
	for e in [Edge::Left, Edge::Right, Edge::Bottom] {
		ui.toggle_class(el, &format!("side-{}", e.class()), edge == Some(e));
	}
	ui.toggle_class(el, "inset", edge.is_some() && p.str("variant") == Some("inset"));
	ui.toggle_class(el, "modal", modal);
	let role = p.str("role").unwrap_or_default();
	let anchored = matches!(anchor, Anchor::Node { .. } | Anchor::Caret(_));
	let sheet = cx.env.phone && !anchored;
	o.floats = role == CONSOLE && !sheet;
	ui.toggle_class(dim, "sf-hidden", !modal || o.floats);
	ui.toggle_class(card, "tv-night", role == CONSOLE);
	// A read-only panel's phone sheet closes with Done at its head's end.
	let done = sheet && LIGHT_DISMISS.contains(&role);
	ui.toggle_class(el, "ph", sheet);
	let strip = cx.env.phone && matches!(anchor, Anchor::Caret(_));
	ui.toggle_class(el, "ph-strip", strip);
	// A suggestion continues the current input, including a slash command
	// that hands the keyboard straight to a searchable picker.
	ui.set_attr(el, "data-preserve-focus", strip);
	if !strip {
		ui.remove_class(el, "ph-all");
	}
	let large = (matches!(size, "lg" | "full") && !phone_sheet::MEDIUM.contains(&role))
		|| matches!(edge, Some(Edge::Left | Edge::Right))
		|| phone_sheet::LARGE.contains(&role);
	ui.toggle_class(el, "ph-lg", sheet && large);
	if sheet && o.phone.is_none() {
		o.phone = Some(phone_sheet::build(cx, el, card, head));
	}
	let ui = &mut *cx.ui;
	let o = m.state::<Ov>();
	if let Some(parts) = o.phone {
		parts.show(ui, sheet, done);
	}
	if strip {
		let (files, count) = phone_sheet::suggestions(cx.doc(), node);
		if o.strip.is_none() {
			o.strip = Some(phone_sheet::Strip::build(cx, el, card));
		}
		let ui = &mut *cx.ui;
		ui.toggle_class(el, "ph-files", files);
		if let Some(parts) = m.state::<Ov>().strip {
			parts.show(ui, !files, count);
		}
		if m.state::<Ov>().files.is_none() {
			let parts = mention_phone::Parts::build(cx, card);
			m.state::<Ov>().files = Some(parts);
		}
		if let (Some(parts), Anchor::Caret(caret)) = (m.state::<Ov>().files.clone(), &anchor) {
			parts.show(cx, node, caret, files);
		}
	} else if let Some(parts) = o.strip {
		parts.show(ui, false, 0);
	}
	let ui = &mut *cx.ui;
	let o = m.state::<Ov>();
	let dismiss = modal
		&& p
			.bool("lightDismiss")
			.unwrap_or_else(|| LIGHT_DISMISS.contains(&role));
	let was_light = std::mem::replace(&mut o.light, dismiss);
	if let Some((tier, true)) = o.presentation {
		if dismiss {
			ui.set_layer_light_boundary(el, card, None);
		} else if was_light {
			let layer = cx.st.regions[2];
			ui.hide_top_layer(el);
			ui.show_scoped_layer(el, layer, tier);
		}
	}
	if modal {
		ui.set_attr(card, "aria-modal", "true");
	} else {
		ui.remove_attr(card, "aria-modal");
	}
	if let Some(label) = p.str("aria") {
		ui.set_attr(card, "aria-label", label.to_owned());
	} else if text::plain(&spans).trim().is_empty() {
		ui.remove_attr(card, "aria-label");
	} else {
		ui.set_attr(card, "aria-label", text::plain(&spans));
	}
	// A sheet showing Done keeps its head: with no title sent, its accessible
	// name (`aria`) titles it.
	let spans = match p.str("aria") {
		Some(label) if done && text::plain(&spans).trim().is_empty() => vec![Span::plain(label)],
		_ => spans,
	};
	if o.spans != spans {
		if let Some(title) = o.title {
			text::render(ui, title, &spans);
		}
		o.spans = spans;
	}
	let metas = p.text("meta");
	if o.metas != metas
		&& let Some(holder) = o.meta
	{
		text::render(ui, holder, &metas);
		ui.toggle_class(holder, "sf-hidden", metas.is_empty());
		o.metas = metas;
	}
	let (end_id, foot_id) = parts(node);
	if let Some(end) = o.end {
		ui.toggle_class(end, "sf-hidden", end_id.is_none());
	}
	if let Some(foot) = o.foot {
		ui.toggle_class(foot, "sf-hidden", foot_id.is_none());
	}
	ui.toggle_class(card, "foot", foot_id.is_some());
	// `head: ""` or blank spans with no meta and no end child are no title:
	// no empty strip, unless it holds Done.
	let blank =
		text::plain(&o.spans).trim().is_empty() && o.metas.is_empty() && end_id.is_none() && !done;
	ui.toggle_class(head, "sf-hidden", blank);
	ui.toggle_class(card, "nohead", blank);
	let icon = p
		.str("icon")
		.and_then(icons::named)
		.or_else(|| sheet_icon(role));
	if (pass.first || o.shown != icon)
		&& let Some(holder) = o.icon
	{
		chips::set_icon(ui, holder, icon);
		ui.toggle_class(holder, "sf-hidden", icon.is_none());
		o.shown = icon;
	}
	if o.anchor.as_ref() != Some(&anchor) {
		ui.set_layer_anchor(card, None);
		// CSS places unanchored panels; clear the old dock or phone-strip size.
		if !o.style.is_empty() {
			ui.set_style(card, "");
			o.style = InlineStyle::new();
		}
		ui.remove_class(card, "above");
		ui.remove_class(card, "lost");
		o.anchor = Some(anchor);
	}
	// A docked card's fractional size; fit owns the style of the anchored ones.
	if edge.is_some() {
		let style = fraction.map_or_else(InlineStyle::new, |f| {
			// Whole tenths of a percent: `0.4` is `40%`, not `40.00000000000001%`.
			let share = (f * 1000.0).round() as f32 / 10.0;
			InlineStyle::new().with_var("--ov-size", Length::Percent(share))
		});
		if style != o.style {
			ui.set_style(card, style.clone());
			o.style = style;
		}
	}
}

/// The head icon of an omp panel sheet (`omp.overlay.<name>`).
fn sheet_icon(role: &str) -> Option<Icon> {
	let name = match role.strip_prefix("omp.overlay.")? {
		"usage" => "gauge",
		"hotkeys" => "keyboard",
		"login" => "key-round",
		"sessionInfo" => "info",
		"planReview" => "list-checks",
		"ask" => "message",
		"context" => "layers",
		_ => return None,
	};
	icons::named(name)
}

/// Target box in window px relative to the layer, shared by placement and
/// the host's room claim. The target usually belongs to a different region:
/// `offset_in(target, layer)` would walk all the way to the document root.
fn target_box(
	st: &State,
	ui: &Document,
	anchor: &Anchor,
	layer: NodeId,
) -> Option<(gfx::Rect, Side)> {
	let (target, side) = match anchor {
		Anchor::Node { id, side } => (st.nodes.get(id)?.el, *side),
		Anchor::Caret(id) => (st.nodes.get(id)?.caret?, Side::Below),
		_ => return None,
	};
	// `rect_now` also handles inline anchors (and returns an empty rect
	// for a detached or unlaid-out target). A thin caret can have no width.
	let rect = ui.rect_now(target).raw();
	if rect.w == 0.0 && rect.h == 0.0 {
		return None;
	}
	let mut origin = rect.origin() - ui.rect_now(layer).raw().origin();
	if matches!(anchor, Anchor::Caret(_)) {
		origin.x -= CARET_INSET * st.zoom;
	}
	Some((gfx::Rect::from_origin_size(origin, rect.size()), side))
}

/// The card with its body at the height its children occupy. A scroll
/// extent is at least the viewport, so using it here could keep a host
/// expanded after the contents shrink. A list's own scroll cap stays in
/// force: we want its visible rows, not its entire backing list.
fn card_height(ui: &Document, card: NodeId, body: NodeId, foot: Option<NodeId>) -> f32 {
	let b = ui.node(body).layout();
	let end = ui
		.children(body)
		.iter()
		.map(|&kid| ui.node(kid).layout())
		.filter(|k| k.has_box)
		.map(|k| k.y + k.height + k.margin.bottom)
		.fold(b.border.top + b.padding.top, f32::max);
	let below = foot
		.map(|id| ui.node(id).layout())
		.filter(|f| f.has_box)
		.map_or(b.margin.bottom, |f| f.y + f.height + f.margin.bottom - (b.y + b.height));
	let c = ui.node(card).layout();
	b.y + end + b.padding.bottom + b.border.bottom + below + c.padding.bottom + c.border.bottom
}

/// Room for the actual control, not the layer-covering overlay element.
/// A missing caret supplies no claim; it is not a full-pane sheet.
pub(crate) fn float(st: &State, ui: &Document, m: &Mounted, layer: NodeId) -> Option<crate::Float> {
	let o = m.get::<Ov>()?;
	let (card, body) = (o.card?, o.body?);
	let anchor = o.anchor.as_ref()?;
	if matches!(anchor, Anchor::Caret(_) | Anchor::Node { .. }) {
		let (rect, _) = target_box(st, ui, anchor, layer)?;
		let room = (GAP + MARGIN).mul_add(st.zoom, card_height(ui, card, body, o.foot));
		Some(crate::Float::Anchored { top: rect.y, bottom: rect.bottom(), room })
	} else if matches!(anchor, Anchor::Edge(_))
		|| ui.has_class(m.el, "sz-full")
		|| ui.has_class(m.el, "ph")
	{
		Some(crate::Float::Sheet)
	} else {
		// The panel needs the overlay's insets too (top and bottom differ
		// for cards aligned to an edge). Unlike the layer these don't grow.
		let height = card_height(ui, card, body, o.foot) + ui.node(m.el).layout().padding.vertical();
		Some(crate::Float::Panel { height })
	}
}

/// Places a node- or caret-anchored card beside its anchor (layout is up
/// to date); hides it while the anchor is not drawn.
pub fn fit(cx: &mut Cx<'_>, _node: &Node, m: &mut Mounted) {
	let el = m.el;
	let Some(o) = m.get::<Ov>() else { return };
	let (Some(card), Some(body)) = (o.card, o.body) else {
		return;
	};
	let ui = &mut *cx.ui;
	let layer = cx.st.regions[2];
	let tier = if ui.has_class(el, "modal") {
		LayerTier::Modal
	} else if matches!(o.anchor, Some(Anchor::Caret(_) | Anchor::Node { .. })) {
		LayerTier::Popover
	} else {
		LayerTier::Sheet
	};
	let wanted = (cx.env.visible && ui.is_attached(el))
		.then_some((tier, cx.env.focused && cx.env.window_focused));
	if o.presentation != wanted {
		if let Some((tier, active)) = wanted {
			ui.show_scoped_layer(el, layer, tier);
			if !active {
				ui.retire_top_layer(el);
			} else if o.light {
				ui.set_layer_light_boundary(el, card, None);
			}
		} else {
			ui.hide_top_layer(el);
		}
		m.state::<Ov>().presentation = wanted;
	}
	let o = m.get::<Ov>().expect("initialized overlay");
	let Some(anchor @ (Anchor::Node { .. } | Anchor::Caret(_))) = o.anchor.as_ref() else {
		return;
	};
	// On a phone the suggestions dock above the composer whether or not its
	// caret is drawn (a folded composer draws none).
	if ui.has_class(m.el, "ph-strip") {
		ui.set_layer_anchor(card, None);
		let edge = match &o.anchor {
			Some(Anchor::Caret(id)) => cx.st.nodes.get(id).map(|n| n.el),
			_ => None,
		}
		.filter(|&e| ui.contains(e) && ui.is_attached(e))
		.map(|e| ui.closest(e, COMPOSER).unwrap_or(e));
		ui.toggle_class(card, "lost", edge.is_none());
		let Some(edge) = edge else { return };
		let style = phone_sheet::strip_style(ui, layer, edge, card, body, cx.st.zoom);
		let o = m.state::<Ov>();
		if style != o.style {
			ui.set_style(card, style.clone());
			o.style = style;
		}
		return;
	}
	let target = match anchor {
		Anchor::Node { id, side } => cx.st.nodes.get(id).map(|m| (m.el, *side, false)),
		Anchor::Caret(id) => cx
			.st
			.nodes
			.get(id)
			.and_then(|m| m.caret)
			.map(|n| (n, Side::Below, true)),
		_ => unreachable!("only positional anchors reach placement"),
	}
	.filter(|&(target, ..)| ui.contains(target) && ui.is_attached(target) && ui.rendered(target));
	ui.toggle_class(card, "lost", target.is_none());
	let Some((node, prefer, caret)) = target else {
		ui.set_layer_anchor(card, None);
		return;
	};
	let anchor = if caret {
		BoxAnchor::Local {
			node,
			rect: stencil_ui::PxRect::new(gfx::Rect::from_origin_size(
				gfx::Vec2::ZERO,
				ui.box_size(node),
			)),
			offset: gfx::Vec2::new(-CARET_INSET, 0.0),
		}
	} else {
		BoxAnchor::Node(node)
	};
	ui.observe_layer_anchor(card, |doc, node, p| {
		doc.toggle_class(node, "above", p.side == Side::Above)
	});
	ui.set_layer_anchor_sizing(
		card,
		Some(AnchorPlacement { anchor, prefer, gap: GAP * cx.st.zoom, margin: MARGIN * cx.st.zoom }),
		AnchorSizing::Within(layer),
	);
}
