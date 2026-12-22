//! Box geometry shared by painting, hit testing and node rects
//! (`Document::rect_now`): local transforms (with `transform-origin`), parent
//! perspective, the box-to-parent matrix chain, projection and rounded-rect
//! containment.

use stencil_math::{Mat2, Mat4, Vec2, Vec3, Vec4};

use crate::{
	ComputedStyle, Document, Node, NodeId,
	css::{self, Property, Value},
	gfx, layout,
};

/// Translation matrix in the z = 0 plane.
pub const fn translate(x: f32, y: f32) -> Mat4 {
	Mat4::from_translation(Vec3::new(x, y, 0.0))
}

/// Resolves a CSS position against the supplied axes, defaulting to their
/// center. Object positioning can pass negative spare space for a crop.
pub fn origin(style: &ComputedStyle, p: Property, w: f32, h: f32) -> Vec2 {
	match style.get(p) {
		Value::Position(pos) => {
			Vec2::new(pos.x.resolve(&style.length_context(w)), pos.y.resolve(&style.length_context(h)))
		},
		_ => Vec2::new(w * 0.5, h * 0.5),
	}
}

/// The transform properties in CSS Transforms 2 application order.
const TRANSFORM_PROPERTIES: [Property; 4] =
	[Property::Translate, Property::Rotate, Property::Scale, Property::Transform];

/// Whether any of `translate`, `rotate`, `scale` or `transform` is not
/// `none`, or an element extension transforms the box
/// ([`crate::extension::ExtensionDesc::transforms`]).
pub fn has_transform(style: &ComputedStyle) -> bool {
	has_authored_transform(style) || crate::extension::Extensions::transforming(style) != 0
}

/// Whether any of `translate`, `rotate`, `scale` or `transform` is not
/// `none`.
pub fn has_authored_transform(style: &ComputedStyle) -> bool {
	TRANSFORM_PROPERTIES
		.iter()
		.any(|&p| matches!(style.get(p), Value::Transforms(t) if !t.is_empty()))
}

/// The transform reference box of an element with a layout box, in local
/// border-box coordinates. SVG-only keywords map to their CSS box counterparts.
pub fn transform_box(node: &Node, style: &ComputedStyle) -> gfx::Rect {
	use css::Keyword as K;
	let l = &node.layout;
	let border = gfx::Rect::new(0.0, 0.0, l.width, l.height);
	if matches!(style.get(Property::TransformBox), Value::Keyword(K::ContentBox | K::FillBox)) {
		BoxGeom::inset(BoxGeom::inset(border, l.border), l.padding)
	} else {
		border
	}
}

/// An element's transform origin in its local border-box coordinates.
pub fn box_transform_origin(node: &Node, style: &ComputedStyle) -> Vec2 {
	let reference = transform_box(node, style);
	reference.origin() + origin(style, Property::TransformOrigin, reference.w, reference.h)
}

/// The element's transform about its `transform-origin`, in its border-box
/// space: `T(origin) · translate · rotate · scale · transform · T(-origin)`
/// (CSS Transforms 2 §6); `None` when all four properties are `none`.
pub fn transform(style: &ComputedStyle, reference: impl FnOnce() -> gfx::Rect) -> Option<Mat4> {
	if !has_authored_transform(style) {
		return None;
	}
	let reference = reference();
	let cx = style.length_context(0.0);
	let m = TRANSFORM_PROPERTIES
		.iter()
		.fold(Mat4::IDENTITY, |m, &p| match style.get(p) {
			Value::Transforms(list) if !list.is_empty() => {
				m * css::transform_matrix(list, &cx, reference.w, reference.h)
			},
			_ => m,
		});
	if m == Mat4::IDENTITY {
		return None;
	}
	let o = reference.origin() + origin(style, Property::TransformOrigin, reference.w, reference.h);
	Some(translate(o.x, o.y) * m * translate(-o.x, -o.y))
}

/// The node's authored transform composed after the transforms of the
/// element extensions transforming it. A box an extension transforms keeps a
/// transform space even at rest, matching ordinary CSS transforms' stacking
/// and containing-block rules.
pub fn node_transform(doc: &Document, node: NodeId) -> Option<Mat4> {
	if let Some(transform) = doc.anim.value_slots.transform(node, doc.layout.pass()) {
		return transform;
	}
	let n = doc.node(node);
	let style = &n.style.computed;
	let authored = transform(style, || transform_box(n, style));
	let set = super::look::Look::of_node(n).transforms;
	if set == 0 {
		return authored;
	}
	let origin = box_transform_origin(n, style);
	Some(
		crate::extension::transform(doc, node, origin, set).unwrap_or(Mat4::IDENTITY)
			* authored.unwrap_or(Mat4::IDENTITY),
	)
}

/// The perspective a box applies to its transformed children, in its own
/// border-box space; `None` for `perspective: none`.
pub fn perspective(style: &ComputedStyle, w: f32, h: f32) -> Option<Mat4> {
	let d = style.px_opt(Property::Perspective, 0.0)?;
	let d = d.max(1.0);
	let o = origin(style, Property::PerspectiveOrigin, w, h);
	let mut p = Mat4::IDENTITY;
	p.z_axis.w = -1.0 / d;
	Some(translate(o.x, o.y) * p * translate(-o.x, -o.y))
}

/// The pure 2D translation of `m`, if it is one.
pub fn as_translation(m: &Mat4) -> Option<Vec2> {
	(m.x_axis == Vec4::X && m.y_axis == Vec4::Y && m.z_axis == Vec4::Z && m.w_axis.w == 1.0)
		.then_some(Vec2::new(m.w_axis.x, m.w_axis.y))
}

/// Whether `style` makes a scroll container (`overflow` other than `visible`
/// / `clip` on either axis), the box `position: sticky` sticks to.
pub(super) fn is_scroll_container(style: &ComputedStyle) -> bool {
	[Property::OverflowX, Property::OverflowY]
		.into_iter()
		.any(|p| {
			matches!(
				style.keyword(p),
				Some(css::Keyword::Hidden | css::Keyword::Auto | css::Keyword::Scroll)
			)
		})
}

/// The nearest layout ancestor whose scrollport constrains a sticky box.
/// Also used when recording the paint geometry's document dependencies.
pub(super) fn sticky_scroller(doc: &Document, node: NodeId) -> Option<NodeId> {
	let mut at = layout::layout_parent(doc, node);
	while let Some(s) = at {
		let n = doc.node(s);
		if n.layout.has_box && is_scroll_container(&n.style.computed) {
			return Some(s);
		}
		at = layout::layout_parent(doc, s);
	}
	None
}

/// The `position: sticky` offset of `node` (zero for other boxes), CSS
/// Positioned Layout 3 §3.4 as Blink computes it: the border box is shifted
/// to stay inside the nearest ancestor scroll container's scrollport inset
/// by `top` / `right` / `bottom` / `left`, but never out of its containing
/// block's content box (less the box's own margins). Without a scroll
/// container ancestor the box does not move.
pub fn sticky_offset(doc: &Document, node: NodeId) -> Vec2 {
	let n = doc.node(node);
	let style = &n.style.computed;
	if !style.is(Property::Position, css::Keyword::Sticky) {
		return Vec2::ZERO;
	}
	let Some(parent) = layout::layout_parent(doc, node) else {
		return Vec2::ZERO;
	};
	let Some(scroller) = sticky_scroller(doc, node) else {
		return Vec2::ZERO;
	};
	let sl = &doc.node(scroller).layout;
	let client = doc.client_size(scroller);
	let client = [client.w, client.h];
	// Whole device px like the painted offset it is placed against, so a
	// stuck box holds still while the scroller pans by fractions of a pixel.
	let scroll = doc.node(scroller).scroll.map(|v| snap(v, doc.scale));
	// Rects in the scroll container's padding-box content space (scrolled
	// content coordinates).
	let border = Vec2::new(sl.border.left, sl.border.top);
	let at = doc.offset_in(node, scroller);
	let pos = at - border;
	let l = &n.layout;
	let size = [l.width, l.height];
	let pl = &doc.node(parent).layout;
	let parent_at = doc.offset_in(parent, scroller);
	let cb_width = pl.width - pl.border.horizontal() - pl.padding.horizontal();
	let margin = |p: Property| style.px(p, cb_width);
	let cb_start = [
		parent_at[0] - border[0] + pl.border.left + pl.padding.left + margin(Property::MarginLeft),
		parent_at[1] - border[1] + pl.border.top + pl.padding.top + margin(Property::MarginTop),
	];
	let cb_end = [
		parent_at[0] - border[0] + pl.width
			- pl.border.right
			- pl.padding.right
			- margin(Property::MarginRight),
		parent_at[1] - border[1] + pl.height
			- pl.border.bottom
			- pl.padding.bottom
			- margin(Property::MarginBottom),
	];
	let insets = [(Property::Left, Property::Right), (Property::Top, Property::Bottom)];
	std::array::from_fn::<f32, 2, _>(|axis| {
		let (start_p, end_p) = insets[axis];
		let mut offset = 0.0_f32;
		if let Some(start) = style.px_opt(start_p, client[axis]) {
			let view_start = scroll[axis] + start;
			if pos[axis] < view_start {
				let room = (cb_end[axis] - (pos[axis] + size[axis])).max(0.0);
				offset = (view_start - pos[axis]).min(room);
			}
		}
		if let Some(end) = style.px_opt(end_p, client[axis]) {
			let view_end = scroll[axis] + client[axis] - end;
			let bottom = pos[axis] + offset + size[axis];
			if bottom > view_end {
				let room = (pos[axis] - cb_start[axis]).max(0.0);
				offset -= (bottom - view_end).min(room + offset);
			}
		}
		offset
	})
	.into()
}

/// Matrix from `node`'s border-box space to its layout parent's border-box
/// space: position, the parent's scroll offset, the node's transform and the
/// parent's perspective. Also returns the layout parent.
pub fn to_parent(doc: &Document, node: NodeId) -> (Option<NodeId>, Mat4) {
	to_parent_in(doc, node, false, true)
}

/// Matrix from `node`'s border-box space to its layout parent's content
/// space (the parent's border-box space before its painted scroll offset
/// shifts it): [`to_parent`] without the parent's scroll, so the matrix
/// stays put while the parent scrolls. A `position: fixed` box, which the
/// parent's scroll does not move, sits at that offset in it. Also returns
/// the layout parent.
pub fn to_parent_content(doc: &Document, node: NodeId) -> (Option<NodeId>, Mat4) {
	to_parent_in(doc, node, true, true)
}

/// [`to_parent`] (`content`: [`to_parent_content`]; `own`: with the node's
/// own transform).
fn to_parent_in(doc: &Document, node: NodeId, content: bool, own: bool) -> (Option<NodeId>, Mat4) {
	let n = doc.node(node);
	let l = &n.layout;
	let parent = layout::layout_parent(doc, node);
	let fixed =
		n.style.computed.is(Property::Position, css::Keyword::Fixed) || doc.has_layer_anchor(node);
	let painted = parent.map_or_default(|p| doc.node(p).painted_scroll(doc.scale));
	let scroll = match (content, fixed) {
		(false, false) => painted,
		(true, true) => -painted,
		_ => Vec2::splat(0.0),
	};
	let sticky = sticky_offset(doc, node);
	let mut m = translate(l.x + sticky[0] - scroll[0], l.y + sticky[1] - scroll[1]);
	if let Some(t) = node_transform(doc, node).filter(|_| own) {
		m *= t;
		if let Some(p) = parent.filter(|_| !doc.layer_root(node)) {
			let pl = &doc.node(p).layout;
			if let Some(persp) = perspective(&doc.node(p).style.computed, pl.width, pl.height) {
				m = persp * m;
			}
		}
	}
	if doc.layer_root(node)
		&& let Some(p) = parent
	{
		if doc.layer_owner(node) == Some(p) {
			return (parent, m);
		}
		let from = to_viewport(doc, p);
		let origin = project(&from, 0.0, 0.0).unwrap_or_default();
		if let Some(owner) = doc.layer_owner(node) {
			let local = unproject(&to_viewport(doc, owner), origin.x, origin.y).unwrap_or_default();
			return (Some(owner), translate(local.x, local.y) * m);
		}
		return (None, translate(origin.x, origin.y) * m);
	}
	(parent, m)
}

/// Matrix from `node`'s border-box space to viewport CSS px.
pub fn to_viewport(doc: &Document, node: NodeId) -> Mat4 {
	let (at, m) = to_parent(doc, node);
	up_to_viewport(doc, at, m)
}

/// [`to_viewport`] without `node`'s own transform: where its laid-out box
/// stands, its ancestors' transforms and scrolling still applied.
pub fn layout_to_viewport(doc: &Document, node: NodeId) -> Mat4 {
	let (at, m) = to_parent_in(doc, node, false, false);
	up_to_viewport(doc, at, m)
}

/// `m`, a matrix into `at`'s border-box space, carried on to viewport CSS
/// px through `at` and its layout ancestors.
fn up_to_viewport(doc: &Document, mut at: Option<NodeId>, mut m: Mat4) -> Mat4 {
	while let Some(p) = at {
		let (next, pm) = to_parent(doc, p);
		m = pm * m;
		at = next;
	}
	m
}

/// Projects local point `(x, y, 0)` through `m`; `None` behind the viewer.
pub fn project(m: &Mat4, x: f32, y: f32) -> Option<Vec2> {
	let h = *m * Vec4::new(x, y, 0.0, 1.0);
	(h.w > 1e-6).then(|| h.project().truncate())
}

/// The local point on the z = 0 plane that `m` maps to `(x, y)`; `None` when
/// the plane is edge-on or the point lies behind the viewer.
pub fn unproject(m: &Mat4, x: f32, y: f32) -> Option<Vec2> {
	if let Some(t) = as_translation(m) {
		return Some(Vec2::new(x, y) - t);
	}
	let r0 = m.row(0);
	let r1 = m.row(1);
	let r3 = m.row(3);
	let a = r0 - r3 * x;
	let b = r1 - r3 * y;
	let det = Mat2::from_cols(Vec2::new(a.x, a.y), Vec2::new(b.x, b.y)).determinant();
	if det.abs() < 1e-12 {
		return None;
	}
	let u = Mat2::from_cols(Vec2::new(a.y, b.y), Vec2::new(a.w, b.w)).determinant() / det;
	let v = Mat2::from_cols(Vec2::new(a.w, b.w), Vec2::new(a.x, b.x)).determinant() / det;
	let w = r3.dot(Vec4::new(u, v, 0.0, 1.0));
	(w > 1e-6).then_some(Vec2::new(u, v))
}

/// Axis-aligned bounds of `r` mapped through `m` (corners behind the viewer
/// are dropped).
pub fn map_rect(m: &Mat4, r: &gfx::Rect) -> gfx::Rect {
	if let Some(t) = as_translation(m) {
		return r.translate(t.x, t.y);
	}
	let mut out: Option<gfx::Rect> = None;
	for c in r.corners() {
		if let Some(p) = project(m, c.x, c.y) {
			let pr = gfx::Rect::from_origin_size(p, gfx::Size::ZERO);
			out = Some(out.map_or(pr, |o| o.union(&pr)));
		}
	}
	out.unwrap_or_default()
}

/// Whether `(x, y)` lies inside the rounded rect.
pub fn contains_rounded(r: &gfx::Rect, radii: &gfx::Radii, x: f32, y: f32) -> bool {
	let p = Vec2::new(x, y);
	if !r.contains(p) {
		return false;
	}
	let e = radii.drawn_exponent();
	let inside = |c: Vec2, radius: gfx::Vec2| {
		let u = ((p - c) / radius).abs();
		if e <= 2.0 {
			u.length_squared() <= 1.0
		} else {
			u.x.powf(e) + u.y.powf(e) <= 1.0
		}
	};
	let (tlx, tly) = (radii.tl.x, radii.tl.y);
	let (trx, try_) = (radii.tr.x, radii.tr.y);
	let (brx, bry) = (radii.br.x, radii.br.y);
	let (blx, bly) = (radii.bl.x, radii.bl.y);
	if tlx > 0.0 && tly > 0.0 && x < r.x + tlx && y < r.y + tly {
		return inside(r.origin() + radii.tl, radii.tl);
	}
	if trx > 0.0 && try_ > 0.0 && x > r.right() - trx && y < r.y + try_ {
		return inside(Vec2::new(r.right() - trx, r.y + try_), radii.tr);
	}
	if brx > 0.0 && bry > 0.0 && x > r.right() - brx && y > r.bottom() - bry {
		return inside(r.max() - radii.br, radii.br);
	}
	if blx > 0.0 && bly > 0.0 && x < r.x + blx && y > r.bottom() - bly {
		return inside(Vec2::new(r.x + blx, r.bottom() - bly), radii.bl);
	}
	true
}

/// Rounds CSS px coordinate `v` to whole device pixels (`scale` of them per
/// CSS px), half up: Blink lays out in device pixels (zoom-for-DSF) and
/// snaps there. The value is first quantized to Blink's `LayoutUnit` (1/64
/// device pixel) so an f32 sum that lands a hair under `.5` (775.4999…)
/// rounds like the exact layout value.
pub fn snap(v: f32, scale: f32) -> f32 {
	((v * scale * 64.0).round() / 64.0 + 0.5).floor() / scale
}

/// Rounds `v` to whole device pixels measured from `origin` (see [`snap`]):
/// Blink snaps in the local space of the nearest transform node, whose
/// origin may itself sit at a fractional (unrounded) translation.
pub fn snap_from(v: f32, origin: f32, scale: f32) -> f32 {
	snap(v - origin, scale) + origin
}

/// Pixel-snaps a box like Blink's `ToPixelSnappedRect`: each edge rounds to
/// whole device pixels (half up) from the snapping origin `at` (see
/// [`snap_from`]). An odd-sized box centered in an even-sized one (13 px in
/// 26) lies on a half CSS px, a whole device pixel at 2x, and stays there.
pub fn snap_rect(r: gfx::Rect, at: Vec2, scale: f32) -> gfx::Rect {
	let (x, y) = (snap_from(r.x, at.x, scale), snap_from(r.y, at.y, scale));
	let (rr, b) = (snap_from(r.x + r.w, at.x, scale), snap_from(r.y + r.h, at.y, scale));
	gfx::Rect::new(x, y, (rr - x).max(0.0), (b - y).max(0.0))
}

/// CSS px in a node's own paint space: what [`crate::PaintCx`] hands a
/// painter and the scene it records into measures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalPx {}
/// CSS px of the window (viewport), after every transform: what
/// [`crate::Document::rect`] measures and native views are placed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowPx {}
/// Texels of a raster at its density.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DevicePx {}

/// A rectangle in the space `U`. It stays there until it is explicitly
/// projected ([`Self::project`]) or rasterized ([`Self::cover`]); a
/// recording command takes the plain rectangle ([`Self::raw`]) only in the
/// space the scene records in, [`LocalPx`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PxRect<U>(gfx::Rect, std::marker::PhantomData<U>);

impl<U> PxRect<U> {
	/// `rect` taken as measured in `U`.
	#[inline]
	pub const fn new(rect: gfx::Rect) -> Self {
		Self(rect, std::marker::PhantomData)
	}

	/// The rectangle, leaving the space it was measured in.
	#[inline]
	pub const fn raw(self) -> gfx::Rect
	where
		U: Copy,
	{
		self.0
	}

	/// The same rectangle moved by `offset` in its own space.
	#[inline]
	#[must_use]
	pub fn translate(self, offset: Vec2) -> Self {
		Self::new(self.0 + offset)
	}

	/// What the rectangles of one space share.
	#[inline]
	#[must_use]
	pub fn intersect(&self, other: &Self) -> Self {
		Self::new(self.0.intersect(&other.0))
	}
}

impl PxRect<LocalPx> {
	/// Projected through the node's paint space into the window.
	pub fn project(self, to_window: &Mat4) -> PxRect<WindowPx> {
		PxRect::new(map_rect(to_window, &self.0))
	}

	/// Smallest whole-texel rectangle covering this recording.
	pub fn cover(self, density: f32) -> PxRect<DevicePx> {
		let lo = (self.0.origin() * density).floor();
		let hi = (self.0.max() * density).ceil();
		PxRect::new(gfx::Rect::new(lo.x, lo.y, hi.x - lo.x, hi.y - lo.y))
	}
}

impl PxRect<DevicePx> {
	/// The texels back in local px at `density`.
	pub fn at_density(self, density: f32) -> PxRect<LocalPx> {
		let r = self.0;
		PxRect::new(gfx::Rect::new(r.x / density, r.y / density, r.w / density, r.h / density))
	}
}

/// The border edges resolved once by the order, in the item's local space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SnappedBox(PxRect<LocalPx>);

impl SnappedBox {
	pub(super) const EMPTY: Self = Self(PxRect::new(gfx::Rect::ZERO));

	pub(super) fn of(n: &Node, origin: Vec2, snap: Vec2, device: f32) -> Self {
		let r = gfx::Rect::from_origin_size(origin, gfx::Size::new(n.layout.width, n.layout.height));
		Self(PxRect::new(snap_rect(r, snap, device)))
	}

	pub(super) const fn local(self) -> PxRect<LocalPx> {
		self.0
	}

	pub(super) fn translated(self, offset: Vec2) -> Self {
		Self(self.0.translate(offset))
	}

	pub(super) fn geometry(self, doc: &Document, node: NodeId) -> BoxGeom {
		BoxGeom::from_border(doc, node, self.0.raw())
	}
}

/// The top and bottom of `n`'s own line boxes from its border-box top, when
/// its `text-box-trim` cut them; `None` for untrimmed text, no text, or a
/// box that scrolls along the block axis.
///
/// What the trim cuts off (ascenders above the cap height, descenders
/// below the baseline) is still the lines' ink, not overflow: a box that
/// trims its text and clips (`overflow: hidden` for `text-overflow`)
/// clips at its untrimmed lines, drawing the text as it would unclipped.
/// The spec counts that ink as overflow (css-inline-3 §6.2, open in
/// CSSWG #12308); a scroller keeps it, its lines moving under the edge.
fn trimmed_lines(n: &Node) -> Option<(f32, f32)> {
	let style = &n.style.computed;
	if crate::style::text_box_trim(style, true, true) == crate::text::TextBoxTrim::default()
		|| super::convert::overflow_scroll(style)[1]
	{
		return None;
	}
	let l = &n.layout;
	let ifcs = || l.inline.as_deref().into_iter().chain(&l.anonymous);
	let top = ifcs().find_map(|i| Some(i.origin.y + i.paragraph.lines.first()?.y))?;
	let bottom = ifcs().rev().find_map(|i| {
		i.paragraph
			.lines
			.last()
			.map(|last| i.origin.y + last.y + last.height)
	})?;
	Some((top, bottom))
}

/// Box edges of a laid-out element at `origin`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoxGeom {
	/// Border box.
	pub border:  gfx::Rect,
	/// Border-box radii.
	pub radii:   gfx::Radii,
	/// Border widths (top, right, bottom, left).
	pub widths:  gfx::Insets,
	/// Padding (top, right, bottom, left).
	pub padding: gfx::Insets,
	/// The top and bottom (from the border box's top) of the box's own
	/// line boxes, when `text-box-trim` cut them to its content box
	/// ([`trimmed_lines`]).
	pub lines:   Option<(f32, f32)>,
}

impl BoxGeom {
	/// The geometry of `node` with its border box at `origin`, pixel-snapped
	/// to whole device pixels (`scale` per CSS px) from snapping origin `at`
	/// like Blink paints boxes.
	pub fn of(doc: &Document, node: NodeId, origin: Vec2, at: Vec2, scale: f32) -> Self {
		SnappedBox::of(doc.node(node), origin, at, scale).geometry(doc, node)
	}

	fn from_border(doc: &Document, node: NodeId, border: gfx::Rect) -> Self {
		let n = doc.node(node);
		let l = &n.layout;
		let set = super::look::Look::of_node(n).transforms;
		let radii = if set != 0
			&& let Some(r) = crate::extension::local_radii(doc, node, set)
		{
			r.clamped(&border)
		} else {
			super::look::radii(n, border.w, border.h)
		};
		Self { border, radii, widths: l.border, padding: l.padding, lines: trimmed_lines(n) }
	}

	/// Rect inset by per-side amounts.
	fn inset(r: gfx::Rect, i: gfx::Insets) -> gfx::Rect {
		gfx::Rect::new(
			r.x + i.left,
			r.y + i.top,
			(r.w - i.left - i.right).max(0.0),
			(r.h - i.top - i.bottom).max(0.0),
		)
	}

	/// Padding box.
	pub fn padding_box(&self) -> gfx::Rect {
		Self::inset(self.border, self.widths)
	}

	/// Content box.
	pub fn content_box(&self) -> gfx::Rect {
		Self::inset(self.padding_box(), self.padding)
	}

	/// Padding-box radii.
	pub fn padding_radii(&self) -> gfx::Radii {
		self.radii.inset(self.widths)
	}

	/// Content-box radii.
	pub fn content_radii(&self) -> gfx::Radii {
		let t = self.widths.top + self.padding.top;
		let r = self.widths.right + self.padding.right;
		let b = self.widths.bottom + self.padding.bottom;
		let l = self.widths.left + self.padding.left;
		self.radii.inset(gfx::Insets::new(t, r, b, l))
	}

	/// The box and radii for a `*-clip` / `*-origin` keyword.
	pub fn area(&self, k: css::Keyword) -> (gfx::Rect, gfx::Radii) {
		match k {
			css::Keyword::PaddingBox => (self.padding_box(), self.padding_radii()),
			css::Keyword::ContentBox => (self.content_box(), self.content_radii()),
			_ => (self.border, self.radii),
		}
	}

	/// The overflow clip rect: the padding box, unbounded along axes that do
	/// not clip (reaching `FAR` past the box on both sides, wherever the box
	/// sits: content a million px down a long scrollback still shows), and
	/// along the block axis at least the box's own trimmed line boxes
	/// ([`Self::lines`]).
	pub fn overflow_clip(&self, axes: [bool; 2]) -> (gfx::Rect, gfx::Radii) {
		const FAR: f32 = 1.0e6;
		let pb = self.padding_box();
		let mut r = pb;
		if !axes[0] {
			r.x = pb.x - FAR;
			r.w = pb.w + 2.0 * FAR;
		}
		if !axes[1] {
			r.y = pb.y - FAR;
			r.h = pb.h + 2.0 * FAR;
		} else if let Some((top, bottom)) = self.lines {
			let (y0, y1) = ((self.border.y + top).min(r.y), (self.border.y + bottom).max(r.bottom()));
			r.y = y0;
			r.h = y1 - y0;
		}
		let radii = if axes[0] && axes[1] {
			self.padding_radii()
		} else {
			gfx::Radii::ZERO
		};
		(r, radii)
	}
}

/// A resolved basic clip in local paint coordinates.
#[derive(Clone, Debug)]
pub enum ResolvedClip {
	/// Analytic box clip.
	Rounded(gfx::Rect, gfx::Radii),
	/// Retained vector clip and its winding rule.
	Path(gfx::Path, gfx::FillRule),
}

impl PartialEq for ResolvedClip {
	fn eq(&self, other: &Self) -> bool {
		match (self, other) {
			(Self::Rounded(a, ar), Self::Rounded(b, br)) => a == b && ar == br,
			(Self::Path(a, ar), Self::Path(b, br)) => ar == br && (a == b || a.segs() == b.segs()),
			_ => false,
		}
	}
}

impl ResolvedClip {
	pub fn bounds(&self) -> gfx::Rect {
		match self {
			Self::Rounded(rect, _) => *rect,
			Self::Path(path, _) => path.bounds(),
		}
	}

	pub fn contains(&self, p: Vec2) -> bool {
		match self {
			Self::Rounded(rect, radii) => {
				rect.w > 0.0 && rect.h > 0.0 && contains_rounded(rect, radii, p.x, p.y)
			},
			Self::Path(path, rule) => {
				let bounds = path.bounds();
				if p.x < bounds.x || p.y < bounds.y || p.x > bounds.right() || p.y > bounds.bottom() {
					return false;
				}
				let lines = path.slot(|| {
					let mut lines = stencil_path::Polylines::default();
					path.flatten(0.05, &mut lines);
					lines
				});
				lines.contains(p, *rule == gfx::FillRule::EvenOdd)
			},
		}
	}

	pub const fn rounded(&self) -> Option<(gfx::Rect, gfx::Radii)> {
		match self {
			Self::Rounded(rect, radii) => Some((*rect, *radii)),
			Self::Path(..) => None,
		}
	}
}

pub fn clip_path(
	style: &ComputedStyle,
	box_geom: &BoxGeom,
	margin: gfx::Insets,
) -> Option<ResolvedClip> {
	use css::{BasicClipGeometry as G, ClipBox as B};

	let Value::ClipPath(clip) = style.get(Property::ClipPath) else {
		return None;
	};
	let (rect, radii) = match clip.reference {
		B::Border | B::Stroke | B::View => (box_geom.border, box_geom.radii),
		B::Padding => box_geom.area(css::Keyword::PaddingBox),
		B::Content | B::Fill => box_geom.area(css::Keyword::ContentBox),
		B::Margin => {
			let b = box_geom.border;
			let rect = gfx::Rect::new(
				b.x - margin.left,
				b.y - margin.top,
				(b.w + margin.horizontal()).max(0.0),
				(b.h + margin.vertical()).max(0.0),
			);
			(rect, box_geom.radii.spread_edges(margin).clamped(&rect))
		},
	};
	let Some(shape) = &clip.shape else {
		return Some(ResolvedClip::Rounded(rect, radii));
	};
	Some(match shape.resolve(rect, style.length_context(0.0)) {
		G::Path(path, rule) => ResolvedClip::Path(path, rule),
		G::Empty => ResolvedClip::Rounded(gfx::Rect::ZERO, gfx::Radii::ZERO),
		G::Inset(rect, [tl, tr, br, bl]) => {
			let radii = gfx::Radii { tl, tr, br, bl, exponent: 2.0 };
			let radii = if radii.is_zero() {
				gfx::Radii::ZERO
			} else {
				super::convert::corner_shape(style, radii.clamped(&rect), rect.size())
			};
			ResolvedClip::Rounded(rect, radii)
		},
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn unproject_inverts_perspective_projection() {
		let mut p = Mat4::IDENTITY;
		p.z_axis.w = -1.0 / 500.0;
		let m = translate(100.0, 50.0) * p * Mat4::from_rotation_y(0.6) * translate(-40.0, -30.0);
		let q = project(&m, 13.0, 27.0).unwrap();
		let back = unproject(&m, q.x, q.y).unwrap();
		assert!((back.x - 13.0).abs() < 1e-3 && (back.y - 27.0).abs() < 1e-3, "{back:?}");
	}

	#[test]
	fn zero_and_subpixel_perspective_project_at_one_pixel() {
		let mut style = ComputedStyle::initial();
		assert!(perspective(&style, 100.0, 50.0).is_none());
		let child = Mat4::from_translation(Vec3::new(0.0, 0.0, 0.5));
		for depth in ["0px", "0.5px"] {
			style.set(Property::Perspective, css::parse_value(Property::Perspective, depth).unwrap());
			let m = perspective(&style, 100.0, 50.0).unwrap() * child;
			assert_eq!(project(&m, 60.0, 25.0), Some(Vec2::new(70.0, 25.0)));
		}
	}

	#[test]
	fn individual_transforms_compose_before_transform_about_the_origin() {
		let mut style = ComputedStyle::initial();
		let reference = || gfx::Rect::new(0.0, 0.0, 100.0, 50.0);
		assert!(transform(&style, reference).is_none() && !has_transform(&style));
		let set = |style: &mut ComputedStyle, p: Property, v: &str| {
			style.set(p, css::parse_value(p, v).unwrap());
		};
		set(&mut style, Property::Scale, "2");
		assert!(has_transform(&style));
		// Scale about the default 50% 50% origin: the center stays put.
		let m = transform(&style, reference).unwrap();
		assert_eq!(project(&m, 50.0, 25.0), Some(Vec2::new(50.0, 25.0)));
		assert_eq!(project(&m, 0.0, 0.0), Some(Vec2::new(-50.0, -25.0)));

		// translate · rotate · scale · transform: translate is not scaled,
		// `transform` is.
		set(&mut style, Property::Translate, "10px");
		set(&mut style, Property::Transform, "translateX(5px)");
		set(&mut style, Property::TransformOrigin, "0 0");
		let m = transform(&style, reference).unwrap();
		assert_eq!(project(&m, 0.0, 0.0), Some(Vec2::new(20.0, 0.0)));
		set(&mut style, Property::Rotate, "90deg");
		let m = transform(&style, reference).unwrap();
		let p = project(&m, 1.0, 0.0).unwrap();
		assert!((p - Vec2::new(10.0, 12.0)).length() < 1e-4, "{p:?}");
	}

	#[test]
	fn clip_path_inset_round_resolves_and_constrains_radii() {
		let mut style = ComputedStyle::initial();
		let clip = |s: &str| css::parse_value(Property::ClipPath, s).unwrap();
		let resolved = |style: &ComputedStyle, border| {
			let b = BoxGeom {
				border,
				radii: gfx::Radii::ZERO,
				widths: gfx::Insets::ZERO,
				padding: gfx::Insets::ZERO,
				lines: None,
			};
			clip_path(style, &b, gfx::Insets::ZERO)
				.unwrap()
				.rounded()
				.unwrap()
		};
		style.set(Property::ClipPath, clip("inset(0px 12px round 29px)"));
		let (rect, radii) = resolved(&style, gfx::Rect::new(10.0, 20.0, 300.0, 58.0));
		assert_eq!(rect, gfx::Rect::new(22.0, 20.0, 276.0, 58.0));
		assert_eq!(radii, gfx::Radii::all(29.0));

		// Radius percentages use the reference box; overlapping radii scale down
		// to fit the inset rect.
		style.set(Property::ClipPath, clip("inset(0 0 50% 0 round 50%)"));
		let (rect, radii) = resolved(&style, gfx::Rect::new(0.0, 0.0, 100.0, 40.0));
		assert_eq!(rect, gfx::Rect::new(0.0, 0.0, 100.0, 20.0));
		assert_eq!(radii.tl, Vec2::new(50.0 * 0.5, 20.0 * 0.5));

		style.set(Property::ClipPath, clip("inset(4px)"));
		assert_eq!(resolved(&style, gfx::Rect::new(0.0, 0.0, 50.0, 50.0)).1, gfx::Radii::ZERO);
	}

	#[test]
	fn ellipse_percentages_use_the_selected_box_and_edge_offsets() {
		let mut style = ComputedStyle::initial();
		style.set(
			Property::ClipPath,
			css::parse_value(
				Property::ClipPath,
				"ellipse(25% 25% at right 10px bottom 5px) content-box",
			)
			.unwrap(),
		);
		let bbox = BoxGeom {
			border:  gfx::Rect::new(0.0, 0.0, 140.0, 80.0),
			radii:   gfx::Radii::ZERO,
			widths:  gfx::Insets::splat(5.0),
			padding: gfx::Insets::splat(15.0),
			lines:   None,
		};
		let clip = clip_path(&style, &bbox, gfx::Insets::ZERO).unwrap();
		// 100×40 content box, center (110,55), radii (25,10).
		assert!(clip.contains(Vec2::new(87.0, 55.0)));
		assert!(!clip.contains(Vec2::new(82.0, 55.0)));
		assert!(!clip.contains(Vec2::new(110.0, 44.0)));
	}

	#[test]
	fn local_rects_cross_to_device_texels_and_window_px_explicitly() {
		let local = PxRect::<LocalPx>::new(gfx::Rect::new(0.25, 1.5, 10.0, 3.2));
		let texels = local.cover(2.0);
		assert_eq!(texels.raw(), gfx::Rect::new(0.0, 3.0, 21.0, 7.0), "whole texels covering it");
		let back = texels.at_density(2.0);
		assert_eq!(back.raw(), gfx::Rect::new(0.0, 1.5, 10.5, 3.5));
		assert!(back.raw().contains_rect(&local.raw()));
		// A zero-size rect covers no texel; a non-finite one stays non-finite
		// so the retained canvas that takes it is refused.
		let empty = PxRect::<LocalPx>::new(gfx::Rect::new(3.0, 3.0, 0.0, 0.0)).cover(2.0);
		assert_eq!(empty.raw().size(), gfx::Size::new(0.0, 0.0));
		let nan = PxRect::<LocalPx>::new(gfx::Rect::new(0.0, 0.0, f32::NAN, 1.0)).cover(2.0);
		assert!(!nan.raw().w.is_finite());
		let inf = PxRect::<LocalPx>::new(gfx::Rect::new(0.0, 0.0, f32::INFINITY, 1.0)).cover(2.0);
		assert!(!inf.raw().w.is_finite());
		// Projection is the only way into window px.
		let window = local
			.translate(Vec2::new(1.0, 1.0))
			.project(&translate(10.0, 20.0));
		assert_eq!(window.raw(), gfx::Rect::new(11.25, 22.5, 10.0, 3.2));
		// Edges are exact; extents are differences of edges (f32 rounding).
		let shared = local
			.intersect(&PxRect::new(gfx::Rect::new(5.0, 0.0, 100.0, 100.0)))
			.raw();
		let want = gfx::Rect::new(5.0, 1.5, 5.25, 3.2);
		assert!(
			[shared.x - want.x, shared.y - want.y, shared.w - want.w, shared.h - want.h]
				.iter()
				.all(|d| d.abs() < 1e-4),
			"{shared:?}"
		);
	}

	#[test]
	fn boxes_snap_edges_to_whole_device_pixels_half_up() {
		let r = gfx::Rect::new(1267.25, 604.5, 10.5, 20.0);
		assert_eq!(snap_rect(r, Vec2::ZERO, 1.0), gfx::Rect::new(1267.0, 605.0, 11.0, 20.0));
		assert_eq!(snap_rect(r, Vec2::ZERO, 2.0), gfx::Rect::new(1267.5, 604.5, 10.5, 20.0));
		// 13 px centered in a 26 px chip: a half CSS px is a whole device
		// pixel at 2x, where the box stays centered.
		let icon = gfx::Rect::new(220.0, 762.5, 13.0, 13.0);
		assert_eq!(snap_rect(icon, Vec2::ZERO, 2.0), icon);
		assert_eq!(snap_rect(icon, Vec2::ZERO, 1.0).y, 763.0);
		// An f32 sum a hair under a LayoutUnit half still rounds up.
		assert_eq!(snap(775.499_9, 1.0), 776.0);
		assert_eq!(snap(775.249_9, 2.0), 775.5);
		// Under a translate(0.3px, 0.6px) the edges keep the fractional origin.
		let r = snap_rect(gfx::Rect::new(10.55, 20.6, 5.0, 5.0), Vec2::new(0.3, 0.6), 2.0);
		assert!((r.x - 10.8).abs() < 1e-4 && (r.y - 20.6).abs() < 1e-4, "{r:?}");
	}

	#[test]
	fn rounded_containment_excludes_corners() {
		let r = gfx::Rect::new(0.0, 0.0, 100.0, 100.0);
		let radii = gfx::Radii::all(50.0);
		assert!(contains_rounded(&r, &radii, 50.0, 50.0));
		assert!(!contains_rounded(&r, &radii, 3.0, 3.0));
		assert!(contains_rounded(&r, &gfx::Radii::ZERO, 3.0, 3.0));
	}

	#[test]
	fn content_box_transforms_apply_to_layout_box_geometry_and_hits() {
		let mut doc = Document::new();
		doc.set_viewport(320.0, 200.0, 1.0);
		let body = doc.body();
		doc.set_style(body, "margin:0");
		let _ = doc.add_sheet("box.css", "@keyframes box { to { transform-box: border-box } }");
		let node = doc.create(crate::Tag::Div);
		doc.append(body, node);
		doc.set_style(
			node,
			"position:absolute; left:40px; top:40px; width:80px; height:40px; border:5px solid; \
			 padding:5px 15px; transform-origin:0 0; transform-box:content-box; \
			 transform:translateX(50%) scale(2); animation:box 1s linear both",
		);
		doc.update(0.0);
		assert_eq!(doc.rect(node).raw(), gfx::Rect::new(60.0, 30.0, 240.0, 120.0));
		assert_eq!(doc.hit_test(61.0, 31.0), Some(node));
		assert_ne!(doc.hit_test(59.0, 31.0), Some(node));
		doc.update(750.0);
		assert_eq!(doc.rect(node).raw(), gfx::Rect::new(100.0, 40.0, 240.0, 120.0));
		assert_ne!(doc.hit_test(61.0, 41.0), Some(node));
		assert_eq!(doc.hit_test(101.0, 41.0), Some(node));
	}

	#[test]
	fn sticky_sticks_within_scrollport_and_containing_block() {
		let mut doc = Document::new();
		let _ = doc.add_sheet(
			"t.css",
			"body{margin:0}
			.sc{height:100px;overflow:auto;border-top:3px solid}
			.sec{height:150px;padding-top:4px}
			.head{position:sticky;top:10px;height:20px}
			.tail{height:300px}",
		);
		let body = doc.body();
		let sc = doc.create(crate::Tag::Div);
		doc.add_class(sc, "sc");
		doc.append(body, sc);
		let sec = doc.create(crate::Tag::Section);
		doc.add_class(sec, "sec");
		doc.append(sc, sec);
		let head = doc.create(crate::Tag::Div);
		doc.add_class(head, "head");
		doc.append(sec, head);
		let tail = doc.create(crate::Tag::Div);
		doc.add_class(tail, "tail");
		doc.append(sc, tail);
		doc.update(0.0);
		// Not scrolled: the normal position (4px) is above the 10px inset line.
		assert_eq!(sticky_offset(&doc, head), Vec2::new(0.0, 6.0));
		assert_eq!(doc.rect(head).raw().y, 3.0 + 10.0);
		doc.set_scroll(sc, 0.0, 50.0);
		assert_eq!(sticky_offset(&doc, head), Vec2::new(0.0, 56.0));
		assert_eq!(doc.rect(head).raw().y, 3.0 + 10.0, "stays 10px below the scrollport top");
		// The section's content box ends at 154; the head (20px) stops at 134.
		doc.set_scroll(sc, 0.0, 140.0);
		assert_eq!(sticky_offset(&doc, head), Vec2::new(0.0, 130.0));
		assert_eq!(doc.rect(head).raw().y, 3.0 + 134.0 - 140.0);
		// Other boxes do not move.
		assert_eq!(sticky_offset(&doc, sec), Vec2::ZERO);
	}
}
