//! What painting reads of a computed style, derived once per style: the
//! paint order's decisions (stacking contexts, layers, clips, scrollbars)
//! and whether a box paints anything of its own.
//!
//! [`Look::of_node`] reads the look cached in the node's [`NodePaint`]
//! while its computed style is still the one the look was derived from
//! (the cache holds that style, so its address cannot be reused), and
//! derives it afresh otherwise, memoized beside the cache for that newer
//! style until [`refresh`] brings the cache up to date.

use std::rc::Rc;

use super::{NodePaint, background, convert, functions::LayerShapeId, geometry};
use crate::{
	ComputedStyle, Document, Node, NodeId,
	css::{Image, Keyword, Property, Value},
	gfx,
};

/// The paint-relevant facts of one computed style.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Look {
	flags:           u32,
	/// `z-index` as an integer (`auto` is 0).
	pub z:           i32,
	/// CSS spatial effects require border-box coordinates.
	pub local_space: bool,
	/// The element extensions painting content ([`crate::extension`]), by
	/// [`crate::extension::ExtensionId::bit`].
	pub extensions:  u64,
	/// The element extensions transforming the box
	/// ([`crate::extension::ElementExtension::transform`]), by
	/// [`crate::extension::ExtensionId::bit`].
	pub transforms:  u64,
	/// The registered layer shape the element clips to: the first whose
	/// [`super::functions::LayerShape::has`] accepts the style.
	pub shape:       Option<LayerShapeId>,
	/// How far outside the border box outer box shadows and the outline may
	/// paint, CSS px rounded up (`u32::MAX` when unbounded).
	pub spill:       u32,
}

const _: () = assert!(std::mem::size_of::<Look>() == 32);

impl Look {
	const BACKGROUND: u32 = 1 << 25;
	const BASIC_CLIP: u32 = 1 << 15;
	const BLENDS: u32 = 1 << 22;
	const BORDER: u32 = 1 << 26;
	const CLIP_X: u32 = 1 << 10;
	const CLIP_Y: u32 = 1 << 11;
	const DECORATED: u32 = 1 << 18;
	const FADABLE: u32 = 1 << 5;
	const FILTER: u32 = 1 << 29;
	const FIXED: u32 = 1 << 8;
	const GRADIENT_RING: u32 = 1 << 24;
	const HIDDEN: u32 = 1 << 17;
	const ISOLATES: u32 = 1 << 23;
	const ITEMS_STACK: u32 = 1 << 3;
	const LAYER: u32 = 1 << 4;
	const MOVES: u32 = 1 << 31;
	const NONE: u32 = 1 << 0;
	const NO_SCROLLBAR: u32 = 1 << 14;
	const ORDER_MASK: u32 = !(Self::HIDDEN
		| Self::DECORATED
		| Self::OUTLINE
		| Self::ROUNDED
		| Self::BACKGROUND
		| Self::BORDER
		| Self::SHADOWS
		| Self::VIBRANT
		| Self::FILTER);
	const OUTLINE: u32 = 1 << 19;
	const PERSPECTIVE: u32 = 1 << 16;
	const POSITIONED: u32 = 1 << 7;
	const RESIZER: u32 = 1 << 30;
	const RIM: u32 = 1 << 21;
	const ROUNDED: u32 = 1 << 20;
	const SCROLL_X: u32 = 1 << 12;
	const SCROLL_Y: u32 = 1 << 13;
	const SHADOWS: u32 = 1 << 27;
	const STACKING: u32 = 1 << 1;
	const STICKY: u32 = 1 << 9;
	const TRANSFORM: u32 = 1 << 6;
	const VIBRANT: u32 = 1 << 28;
	const Z_SET: u32 = 1 << 2;

	#[inline]
	const fn has(self, bit: u32) -> bool {
		(self.flags & bit) != 0
	}

	/// `display: none`.
	#[inline]
	pub const fn none(self) -> bool {
		self.has(Self::NONE)
	}

	/// Establishes a stacking context by its own style. A flex or grid item
	/// with an integer `z-index` does too (see
	/// [`super::order::Plan::is_stacking_context`]).
	#[inline]
	pub const fn stacking(self) -> bool {
		self.has(Self::STACKING)
	}

	/// `z-index` is an integer (not `auto`).
	#[inline]
	pub const fn z_set(self) -> bool {
		self.has(Self::Z_SET)
	}

	/// A flex or grid container: its items with an integer `z-index`
	/// establish stacking contexts.
	#[inline]
	pub const fn items_stack(self) -> bool {
		self.has(Self::ITEMS_STACK)
	}

	/// Needs an offscreen layer for effects (transforms are decided
	/// separately), unless its opacity folds into its paint ([`Self::fadable`]).
	#[inline]
	pub const fn layer(self) -> bool {
		self.has(Self::LAYER)
	}

	/// This box mixes its pixels with the backdrop of its containing group.
	#[inline]
	pub const fn blends(self) -> bool {
		self.has(Self::BLENDS)
	}

	/// Its style can draw an opaque exclude mask as a decoration-only rim.
	pub const fn gradient_ring(self) -> bool {
		self.has(Self::GRADIENT_RING)
	}

	/// This box explicitly isolates descendant mix-blending.
	#[inline]
	pub const fn isolates(self) -> bool {
		self.has(Self::ISOLATES)
	}

	/// Opacity < 1 is its only layer effect and it paints at most a
	/// background color: while nothing inside it paints either, faded color
	/// equals the layer ([`super::order::folds`]).
	#[inline]
	pub const fn fadable(self) -> bool {
		self.has(Self::FADABLE)
	}

	/// Any of `translate`, `rotate`, `scale` or `transform` is set, or an
	/// element extension transforms the box.
	#[inline]
	pub const fn transform(self) -> bool {
		self.has(Self::TRANSFORM)
	}

	/// `will-change` of a transform promises motion: the box's layer keeps
	/// its own space even at a translation, so moving it changes the layer's
	/// transform, not its content, and its raster composites at the new
	/// position (`Emitter::raster`). Not with a mask, clip, shape or
	/// backdrop, whose coverage rasters keep the parent's grid.
	#[inline]
	pub const fn moves(self) -> bool {
		self.has(Self::MOVES)
	}

	/// `position` other than `static`.
	#[inline]
	pub const fn positioned(self) -> bool {
		self.has(Self::POSITIONED)
	}

	/// `position: fixed`.
	#[inline]
	pub const fn fixed(self) -> bool {
		self.has(Self::FIXED)
	}

	/// `position: sticky`.
	#[inline]
	pub const fn sticky(self) -> bool {
		self.has(Self::STICKY)
	}

	/// Overflow clipping per axis `[x, y]`.
	#[inline]
	pub const fn clip(self) -> [bool; 2] {
		[self.has(Self::CLIP_X), self.has(Self::CLIP_Y)]
	}

	/// Overflow clipping on both axes.
	#[inline]
	pub const fn clips_both(self) -> bool {
		(self.flags & (Self::CLIP_X | Self::CLIP_Y)) == (Self::CLIP_X | Self::CLIP_Y)
	}

	/// Scrollable axes `[x, y]`.
	#[inline]
	pub const fn scroll(self) -> [bool; 2] {
		[self.has(Self::SCROLL_X), self.has(Self::SCROLL_Y)]
	}

	/// Whether at least one axis scrolls.
	#[inline]
	pub const fn scrolls(self) -> bool {
		(self.flags & (Self::SCROLL_X | Self::SCROLL_Y)) != 0
	}

	/// `scrollbar-width: none`.
	#[inline]
	pub const fn no_scrollbar(self) -> bool {
		self.has(Self::NO_SCROLLBAR)
	}

	/// `clip-path` is a basic shape or geometry box used by the clip chain.
	#[inline]
	pub const fn basic_clip(self) -> bool {
		self.has(Self::BASIC_CLIP)
	}

	/// `visibility: hidden | collapse`.
	#[inline]
	pub const fn hidden(self) -> bool {
		self.has(Self::HIDDEN)
	}

	/// Paints a box shadow, background, gradient rim or border.
	#[inline]
	pub const fn decorated(self) -> bool {
		self.has(Self::DECORATED)
	}

	/// Paints an outline.
	#[inline]
	pub const fn outline(self) -> bool {
		self.has(Self::OUTLINE)
	}

	/// Some corner radius is not a literal zero.
	#[inline]
	pub const fn rounded(self) -> bool {
		self.has(Self::ROUNDED)
	}

	/// Paints a `-stencil-rim` over its content ([`convert::rim`]): the
	/// paint order gives it an item after its descendants.
	#[inline]
	pub const fn rim(self) -> bool {
		self.has(Self::RIM)
	}

	/// Shows a resizer (`resize` on a scroll container,
	/// [`convert::resize_axes`]): the paint order gives it an item after its
	/// descendants.
	#[inline]
	pub const fn resizer(self) -> bool {
		self.has(Self::RESIZER)
	}

	/// Paints a `background-color` or `background-image` layer.
	#[inline]
	pub const fn background(self) -> bool {
		self.has(Self::BACKGROUND)
	}

	/// Some border side is visible with a non-transparent color.
	#[inline]
	pub const fn border(self) -> bool {
		self.has(Self::BORDER)
	}

	/// Has at least one `box-shadow` entry.
	#[inline]
	pub const fn shadows(self) -> bool {
		self.has(Self::SHADOWS)
	}

	/// `-stencil-vibrancy` is `primary`, `secondary` or `tertiary`.
	#[inline]
	pub const fn vibrant(self) -> bool {
		self.has(Self::VIBRANT)
	}

	/// Has a non-empty `filter` list.
	#[inline]
	pub const fn filter(self) -> bool {
		self.has(Self::FILTER)
	}

	/// Applies a held value-slot decision across animated samples.
	#[inline]
	pub(super) const fn set_slotted(&mut self, force_transform: bool) {
		self.flags |= Self::STACKING | Self::LAYER;
		self.flags &= !Self::FADABLE;
		if force_transform {
			self.flags |= Self::TRANSFORM;
		}
	}

	/// Derives the look of `style`.
	pub fn of(style: &ComputedStyle) -> Self {
		let position = style.keyword(Property::Position);
		let z = match style.get(Property::ZIndex) {
			Value::Integer(z) => Some(*z),
			_ => None,
		};
		let positioned = !matches!(position, Some(Keyword::Static) | None);
		let fixed = position == Some(Keyword::Fixed);
		let sticky = position == Some(Keyword::Sticky);
		let transforms = crate::extension::Extensions::transforming(style);
		let transform = transforms != 0 || geometry::has_authored_transform(style);
		let clip_path = !style.is(Property::ClipPath, Keyword::None);
		let perspective = style.px_opt(Property::Perspective, 0.0).is_some();
		let translucent = convert::opacity(style) < 1.0;
		let mask = has_mask(style);
		let blend = convert::blend(style) != gfx::BlendMode::Normal;
		let isolate = style.is(Property::Isolation, Keyword::Isolate);
		let url_clip = matches!(style.get(Property::ClipPath), Value::Url(_));
		let shape_id = super::functions::shape_of(style);
		let shape = shape_id.is_some();
		// `will-change` of what composites in a layer, and of `filter`.
		let composites =
			convert::will_change(style, &["transform", "translate", "rotate", "scale", "opacity"]);
		let has_filter_list = !convert::filter_list(style, Property::Filter).is_empty();
		let stacking = (positioned && z.is_some())
			|| fixed
			|| sticky
			|| translucent
			|| transform
			|| has_filter_list
			|| !convert::filter_list(style, Property::BackdropFilter).is_empty()
			|| crate::sense::senses(style)
			|| mask
			|| shape
			|| blend
			|| isolate
			|| style.contains(Keyword::Paint)
			|| style.contains(Keyword::Layout)
			|| composites
			|| convert::will_change(style, &["filter"])
			|| clip_path
			|| perspective;
		let filters = convert::has_filters(style, Property::Filter);
		// A sensing element reads its backdrop as a layer, like a backdrop
		// filter ([`crate::sense`]).
		let backdrop =
			convert::has_filters(style, Property::BackdropFilter) || crate::sense::senses(style);
		let layer =
			shape || translucent || filters || backdrop || mask || url_clip || blend || composites;
		let local_space = super::filters::local_space(style, shape);
		let extensions = crate::extension::Extensions::painting(style);
		let outline_info = super::emit::outline(style);
		let outline = outline_info.is_some();
		let rim = convert::rim_image(style).is_some();
		let resizer = convert::resize_axes(style) != [false; 2];
		let shadows = convert::shadows(style);
		let has_border = bordered(style);
		let has_bg_image = super::has_background_image(style);
		let has_bg = has_bg_image || style.color(Property::BackgroundColor).a() > 0.0;
		let ring = mask
			&& !(shape || translucent || filters || backdrop || blend || composites || clip_path)
			&& extensions == 0
			&& !(outline || rim || resizer || has_border)
			&& shadows.is_empty()
			&& background::gradient_ring(style);
		let fadable = translucent
			&& !(shape || filters || backdrop || mask || blend || composites || clip_path)
			&& !(local_space || extensions != 0 || outline || rim || resizer)
			&& shadows.is_empty()
			&& !has_bg_image
			&& !background::clips_to_text(style)
			&& !has_border;
		let clip = convert::overflow_clip(style);
		let scroll = convert::overflow_scroll(style);
		let items_stack = matches!(
			style.keyword(Property::Display),
			Some(Keyword::Flex | Keyword::InlineFlex | Keyword::Grid | Keyword::InlineGrid)
		);
		let decorated = extensions != 0 || !shadows.is_empty() || has_bg || has_border;
		let mut flags = 0_u32;
		if convert::display_none(style) {
			flags |= Self::NONE;
		}
		if stacking {
			flags |= Self::STACKING;
		}
		if z.is_some() {
			flags |= Self::Z_SET;
		}
		if items_stack {
			flags |= Self::ITEMS_STACK;
		}
		if layer {
			flags |= Self::LAYER;
		}
		if blend {
			flags |= Self::BLENDS;
		}
		if isolate {
			flags |= Self::ISOLATES;
		}
		if fadable {
			flags |= Self::FADABLE;
		}
		if transform {
			flags |= Self::TRANSFORM;
		}
		if positioned {
			flags |= Self::POSITIONED;
		}
		if fixed {
			flags |= Self::FIXED;
		}
		if sticky {
			flags |= Self::STICKY;
		}
		if clip[0] {
			flags |= Self::CLIP_X;
		}
		if clip[1] {
			flags |= Self::CLIP_Y;
		}
		if scroll[0] {
			flags |= Self::SCROLL_X;
		}
		if scroll[1] {
			flags |= Self::SCROLL_Y;
		}
		if style.is(Property::ScrollbarWidth, Keyword::None) {
			flags |= Self::NO_SCROLLBAR;
		}
		if matches!(style.get(Property::ClipPath), Value::ClipPath(_)) {
			flags |= Self::BASIC_CLIP;
		}
		if perspective {
			flags |= Self::PERSPECTIVE;
		}
		if !(mask || url_clip || clip_path || shape || backdrop)
			&& convert::will_change(style, &["transform", "translate", "rotate", "scale"])
		{
			flags |= Self::MOVES;
		}
		if convert::hidden(style) {
			flags |= Self::HIDDEN;
		}
		if decorated {
			flags |= Self::DECORATED;
		}
		if outline {
			flags |= Self::OUTLINE;
		}
		if rounded(style) {
			flags |= Self::ROUNDED;
		}
		if rim {
			flags |= Self::RIM;
		}
		if resizer {
			flags |= Self::RESIZER;
		}
		if ring {
			flags |= Self::GRADIENT_RING;
		}
		if has_bg {
			flags |= Self::BACKGROUND;
		}
		if has_border {
			flags |= Self::BORDER;
		}
		if !shadows.is_empty() {
			flags |= Self::SHADOWS;
		}
		if matches!(
			style.keyword(Property::StencilVibrancy),
			Some(Keyword::Primary | Keyword::Secondary | Keyword::Tertiary)
		) {
			flags |= Self::VIBRANT;
		}
		if has_filter_list {
			flags |= Self::FILTER;
		}
		Self {
			flags,
			z: z.unwrap_or(0),
			local_space,
			extensions,
			transforms,
			shape: shape_id,
			spill: if extensions != 0 {
				u32::MAX
			} else {
				spill(style, shape, shadows, outline_info)
			},
		}
	}

	/// The part the paint order decides by ([`super::order`]), without what
	/// only painting a box reads: boxes whose looks have equal order parts
	/// are ordered alike.
	#[inline]
	pub const fn order(self) -> Self {
		Self { flags: self.flags & Self::ORDER_MASK, extensions: 0, shape: None, spill: 0, ..self }
	}

	/// The look of `n`'s computed style (see the [module](self) docs).
	#[inline]
	pub fn of_node(n: &Node) -> Self {
		if let Some(style) = &n.paint.style
			&& Rc::ptr_eq(style, &n.style.computed)
		{
			return n.paint.look;
		}
		Self::of_node_slow(n)
	}

	#[cold]
	#[inline(never)]
	fn of_node_slow(n: &Node) -> Self {
		if let Some(look) = Self::cached_memo(n) {
			return look;
		}
		let look = Self::of(&n.style.computed);
		let memo = (Rc::clone(&n.style.computed), look);
		if let Some(held) = n.paint.memo.get() {
			held.replace(memo);
		} else {
			let _ = n.paint.memo.set(Box::new(memo.into()));
		}
		look
	}

	/// The look cached for `n`'s computed style, if it is up to date.
	#[inline]
	pub fn cached(n: &Node) -> Option<Self> {
		if let Some(style) = &n.paint.style
			&& Rc::ptr_eq(style, &n.style.computed)
		{
			return Some(n.paint.look);
		}
		Self::cached_memo(n)
	}

	#[cold]
	#[inline(never)]
	fn cached_memo(n: &Node) -> Option<Self> {
		let held = n.paint.memo.get()?.borrow();
		Rc::ptr_eq(&held.0, &n.style.computed).then_some(held.1)
	}
}

/// Slots of [`Derived`]: a power of two.
const DERIVED_SLOTS: usize = 64;

/// Looks derived during one pass over many nodes ([`refresh`]), by computed
/// style. Identical elements share one computed style, so a mounted list
/// derives the look of each kind of row part once instead of once per
/// node. Direct-mapped by style address; each slot holds its style, so the
/// address cannot name another style while the pass lasts.
pub struct Derived {
	slots: [Option<(Rc<ComputedStyle>, Look)>; DERIVED_SLOTS],
}

impl Default for Derived {
	fn default() -> Self {
		Self { slots: std::array::from_fn(|_| None) }
	}
}

impl Derived {
	/// The look of `style`, derived unless a node with the same style asked
	/// before.
	fn of(&mut self, style: &Rc<ComputedStyle>) -> Look {
		// Fibonacci hashing of the address: the top bits mix all of it.
		let hash = (Rc::as_ptr(style) as usize as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
		let slot = &mut self.slots[(hash >> (64 - DERIVED_SLOTS.trailing_zeros())) as usize];
		if let Some((held, look)) = slot
			&& Rc::ptr_eq(held, style)
		{
			return *look;
		}
		let look = Look::of(style);
		*slot = Some((Rc::clone(style), look));
		look
	}
}

/// Brings the look cached in `n`'s [`NodePaint`] up to date with its
/// computed style: the one a read already memoized for that style
/// ([`Look::of_node`]), else one `derived` holds for it, else derived now.
/// Text nodes, which share their parent's style and paint through it, keep
/// none.
pub fn refresh(n: &mut Node, derived: &mut Derived) {
	if n.is_text() {
		return;
	}
	let NodePaint { style, look, native, memo, radii, gradients, .. } = &mut n.paint;
	if !style
		.as_ref()
		.is_some_and(|s| Rc::ptr_eq(s, &n.style.computed))
	{
		*look = memo
			.get_mut()
			.map(|slot| slot.get_mut())
			.filter(|(held, _)| Rc::ptr_eq(held, &n.style.computed))
			.map_or_else(|| derived.of(&n.style.computed), |held| held.1);
		if let Some(native) = native.get_mut() {
			native
				.get_mut()
				.refresh(&n.style.computed, look.shape.is_some());
		}
		*style = Some(Rc::clone(&n.style.computed));
		if let Some(radii) = radii.get_mut() {
			radii.set(None);
		}
		if let Some(gradients) = gradients.get_mut() {
			gradients.get_mut().clear();
		}
	}
	memo.take();
}

/// The border-box radii of `n` at `w`×`h` ([`convert::radii`]): none for
/// a box whose cached look is square, else cached in its [`NodePaint`] per
/// size while its computed style is the one its look was derived from
/// ([`refresh`] drops them with that style).
pub fn radii(n: &Node, w: f32, h: f32) -> gfx::Radii {
	let p = &n.paint;
	if !p
		.style
		.as_ref()
		.is_some_and(|style| Rc::ptr_eq(style, &n.style.computed))
	{
		return if Look::cached(n).is_none_or(|look| look.rounded()) {
			convert::radii(&n.style.computed, w, h)
		} else {
			gfx::Radii::ZERO
		};
	}
	if !p.look.rounded() {
		return gfx::Radii::ZERO;
	}
	let cached = p.radii.get_or_init(Box::default);
	if let Some((size, radii)) = cached.get()
		&& size == gfx::Size::new(w, h)
	{
		return radii;
	}
	let radii = convert::radii(&n.style.computed, w, h);
	cached.set(Some((gfx::Size::new(w, h), radii)));
	radii
}

/// Whether a child contributes a blend to its parent's paint group, stops
/// the search, or passes the answer through from its descendants.
pub(super) enum BlendReach {
	Here,
	None,
	Children,
}

pub(super) fn blend_reach(doc: &Document, node: NodeId) -> BlendReach {
	let n = doc.node(node);
	if n.is_text() {
		return BlendReach::None;
	}
	let look = Look::of_node(n);
	if look.none() {
		return BlendReach::None;
	}
	if !n.layout.has_box {
		return BlendReach::Children;
	}
	if look.blends() {
		return BlendReach::Here;
	}
	if super::order::box_children(doc, node).is_empty()
		|| look.isolates()
		|| look.local_space
		|| doc.anim.value_slots.forces_layer(node)
		|| (look.layer() && !super::order::folds(doc, node, n, &look))
		|| (look.transform()
			&& geometry::node_transform(doc, node)
				.is_some_and(|m| geometry::as_translation(&m).is_none()))
	{
		BlendReach::None
	} else {
		BlendReach::Children
	}
}

/// Whether any `mask-image` layer is set.
pub fn has_mask(style: &ComputedStyle) -> bool {
	matches!(style.get(Property::MaskImage), Value::Images(list) if list.iter().any(|i| *i != Image::None))
}

/// Whether some border side of `style` is visible with a color.
fn bordered(style: &ComputedStyle) -> bool {
	const SIDES: [(Property, Property); 4] = [
		(Property::BorderTopStyle, Property::BorderTopColor),
		(Property::BorderRightStyle, Property::BorderRightColor),
		(Property::BorderBottomStyle, Property::BorderBottomColor),
		(Property::BorderLeftStyle, Property::BorderLeftColor),
	];
	SIDES.iter().any(|&(sp, cp)| {
		!matches!(style.keyword(sp), Some(Keyword::None | Keyword::Hidden) | None)
			&& style.color(cp).a() > 0.0
	})
}

/// How far outside the border box the outer box shadows
/// ([`super::emit::paint_decorations`]) and the outline of `style` may
/// paint, in whole CSS px: each shadow's offset plus its blur's reach
/// (`1.5 × blur`, three sigmas) and spread, the outline's width and offset;
/// `shaped`: it takes a layer shape.
fn spill(
	style: &ComputedStyle,
	shaped: bool,
	shadows: &[crate::css::Shadow],
	outline: Option<(f32, f32, stencil_color::Rgba)>,
) -> u32 {
	// These declarations can place content arbitrarily far from the box.
	// Exact geometry is resolved by the emitter once layout dimensions exist.
	if shaped || super::filters::escapes(style) {
		return u32::MAX;
	}
	let mut spill = outline.map_or_default(|(outset, ..)| outset.max(0.0));
	for s in shadows.iter().filter(|s| !s.inset) {
		let s = convert::shadow(style, s);
		if s.color.a() > 0.0 {
			spill = spill
				.max(s.offset[0].abs().max(s.offset[1].abs()) + s.blur.mul_add(1.5, s.spread).max(0.0));
		}
	}
	if spill.is_finite() {
		spill.ceil() as u32
	} else {
		u32::MAX
	}
}

/// Whether some corner radius of `style` is not a literal zero (so
/// [`convert::radii`] may round a corner).
fn rounded(style: &ComputedStyle) -> bool {
	[
		Property::BorderTopLeftRadius,
		Property::BorderTopRightRadius,
		Property::BorderBottomRightRadius,
		Property::BorderBottomLeftRadius,
	]
	.into_iter()
	.any(|p| match style.get(p) {
		Value::Radius(rx, ry) => !rx.is_zero() || !ry.is_zero(),
		Value::Length(l) => !l.is_zero(),
		_ => false,
	})
}
