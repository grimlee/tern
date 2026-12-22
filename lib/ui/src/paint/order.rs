//! Painting order: flattens the laid-out tree into a list of paint items in
//! CSS 2.1 Appendix E order, with per-item geometry (origin in the current
//! layer space, clip chain, coordinate space).
//!
//! Stacking contexts paint their root box, then child contexts with negative
//! `z-index`, then in-flow non-positioned descendants in tree order (each box
//! atomically: decorations, inline content, then its own in-flow children),
//! then positioned descendants with `z-index: auto` and contexts with
//! `z-index: 0` in tree order, then positive `z-index` contexts. Transforms
//! that are not pure translations open a new coordinate space; translations
//! fold into origins.
//!
//! A scroll container's overlay scrollbar paints over everything it
//! scrolls, as in browsers: after its in-flow descendants, or, when it is
//! no stacking context, right after the last of its positioned and stacked
//! descendants that paint later (`z-index` ≥ 0). A box's `-stencil-rim`
//! paints there too, under its scrollbar ([`Item::Over`]).
//!
//! Items point into a geometry arena. [`Plan::build`] records every
//! geometry computation and its inputs, so [`Plan::replay`] can redo only
//! changed computations and their users without re-deciding the order:
//! scrolling, resizing and moving boxes changes where boxes, sticky boxes,
//! clips and transformed spaces are, not what paints in what order, as long
//! as no node reads differently to the order ([`Plan::holds_or_affected`]).
//! A box a scroll container's offset moves wholly outside its clip, whose
//! subtree paints in its run alone, is held back unplaced ([`Plan::hold`])
//! and parked away from the scroller's offset ([`Plan::park`]) until what
//! the scroller shows reaches it ([`Plan::wake`]) or its subtree changes
//! ([`Plan::touch`]); painting and hit testing pass held boxes over, reading
//! only what of a scroller's run may show ([`Plan::shown_run`]).
//!
//! When the DOM changes or a node reads differently, [`Plan::patch`] walks
//! again only the subtrees that changed and the boxes and stacking contexts
//! on the paths to them. Every node keeps its arena entries across walks
//! ([`Slots`]), and the last order remembers where each box's items, steps
//! and deferred list entries were ([`Rec`]), so the walk copies those of
//! every unchanged stacking context and box it meets. Copied steps are not
//! run as they are copied: once the walk is done, the steps reading a changed
//! node or an entry the walk rewrote to another value run again with their
//! users, as in [`Plan::replay`].

use std::{
	cell::RefCell,
	cmp::Reverse,
	collections::{BTreeMap, BinaryHeap},
	sync::atomic::{AtomicU64, Ordering},
};

use slotmap::{Key as _, SecondaryMap};
use smallvec::SmallVec;
use stencil_hash::HashSet;
use stencil_math::{Mat4, Vec2};

use super::{
	geometry,
	look::{self, BlendReach, Look},
};
use crate::{Document, Node, NodeId, gfx, layout};

/// "No clip" sentinel for clip chains.
pub const NO_CLIP: u32 = u32::MAX;

/// "None" sentinel for arena slots ([`Slots`]) and [`Rec::by_node`].
const NONE: u32 = u32::MAX;

/// Child list changes [`Plan::patch`] takes one by one; past them it walks
/// everything again ([`Plan::rewalk`]).
const MAX_MOVES: usize = 4096;

/// Arena entries no item or step uses that [`Plan::patch`] tolerates beyond
/// as many as are in use before it sheds them ([`Plan::repack`]).
const GARBAGE_SLACK: usize = 1024;

/// One clip in a chain (shape in its space, then the parent's clip).
#[derive(Clone, Debug, PartialEq)]
pub struct Clip {
	/// Clip shape in `space` coordinates.
	pub shape:    geometry::ResolvedClip,
	/// Applied by the owning layer instead of the scene clip stack.
	pub on_layer: bool,
	/// Enclosing clip ([`NO_CLIP`] at the top).
	pub parent:   u32,
	/// Coordinate space of `rect`.
	pub space:    u32,
}

/// A coordinate space (the viewport, or a transformed layer's local space).
/// `parent` is an arena index, only meaningful within its plan
/// ([`Plan::same`] compares through the arena correspondence).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Space {
	/// Local to viewport CSS px.
	pub to_viewport: Mat4,
	/// Local to the enclosing space: the transform of the layer that opens
	/// it (identity for the viewport).
	pub transform:   Mat4,
	/// Element owning this raster space; the window has none.
	owner:           Option<NodeId>,
	parent:          u32,
}

impl Space {
	/// The viewport (also what a new space holds until its transform is
	/// applied).
	const VIEWPORT: Self = Self {
		to_viewport: Mat4::IDENTITY,
		transform:   Mat4::IDENTITY,
		owner:       None,
		parent:      0,
	};

	/// The grid a native surface in this space will land on, even if it
	/// asks before the first scene has been emitted. Reuse an emitted grid
	/// when current; otherwise resolve each enclosing space in order, as
	/// `Emitter::raster` does (not the stretch of the final projected AABB).
	fn density(self, doc: &Document, plan: &Plan) -> (f32, bool) {
		let Some(owner) = self.owner else {
			return (doc.scale, false);
		};
		let enclosing = plan.spaces[self.parent as usize];
		if doc.anim.value_slots.forces_space(owner) {
			return enclosing.density(doc, plan);
		}
		let last = doc
			.paint
			.caches
			.raster
			.get(&owner)
			.filter(|r| r.screen.is_some() && r.device == doc.scale);
		if let Some(r) = last
			&& r.screen == Some(self.to_viewport)
		{
			return (r.scale, r.moving);
		}
		let (parent, parent_moving) = enclosing.density(doc, plan);
		let sampled = Sampling::of(
			parent,
			doc.scale,
			&self.transform,
			&plan.layer_box(owner).border.local().raw(),
			self.to_viewport,
			last,
		);
		(sampled.density, sampled.moving || parent_moving)
	}
}

/// Where a box paints: border-box origin in `space`, active clip chain.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geo {
	/// Border-box top-left in `space` coordinates.
	pub origin:        Vec2,
	/// Border edges on this space's snapping grid.
	pub(super) border: geometry::SnappedBox,
	/// Innermost clip.
	pub clip:          u32,
	/// Coordinate space.
	pub space:         u32,
	/// Snapping origin in `space` (the nearest transform node's local origin,
	/// possibly at a fractional translation): box edges and baselines round
	/// to whole device pixels from here.
	pub snap:          Vec2,
}

/// The density decision for a compositing space. Paint publishes it with
/// the chosen texel phase; a native slot asking before paint gets the same
/// decision from the ordered transform.
pub(super) struct Sampling {
	pub(super) density:     f32,
	pub(super) ideal:       f32,
	pub(super) moving:      bool,
	pub(super) translation: Vec2,
}

impl Sampling {
	pub(super) fn of(
		parent: f32,
		device: f32,
		transform: &Mat4,
		bounds: &gfx::Rect,
		screen: Mat4,
		previous: Option<&super::Raster>,
	) -> Self {
		let stretch = gfx::raster_stretch(transform, bounds);
		let ideal = parent * stretch;
		let translation = screen.w_axis.project().truncate();
		let moving = previous.is_some_and(|r| r.moved(ideal, translation));
		let density = if stretch == 1.0 {
			parent
		} else {
			gfx::raster_scale(ideal, device, previous.map(|r| r.scale), !moving)
		};
		Self { density, ideal, moving, translation }
	}
}

/// How a native raster in a paint item is sampled and composited.
#[derive(Clone, Copy, Debug)]
pub(super) struct RasterSpec {
	pub(super) density:         f32,
	pub(super) moving:          bool,
	pub(super) effective_alpha: f32,
	pub(super) visible:         bool,
}

impl RasterSpec {
	pub(super) fn of(doc: &Document, plan: &Plan, node: NodeId, geo: Geo) -> Self {
		use crate::css::Property as P;
		let space = plan.spaces[geo.space as usize];
		let (density, mut moving) = space.density(doc, plan);
		let animating = !doc.anim.running().is_empty();
		let effective_alpha = Self::alpha(doc, node);
		if animating && !moving {
			moving = doc.paint_ancestors(node).any(|id| {
				let anim = &doc.node(id).anim;
				!anim.is_empty()
					&& [P::Transform, P::Translate, P::Rotate, P::Scale, P::Zoom]
						.iter()
						.any(|&p| anim.running_source(p).is_some())
			});
		}
		let visible = effective_alpha > 0.0 && !Look::of_node(doc.node(node)).hidden();
		Self { density, moving, effective_alpha, visible }
	}

	pub(super) fn alpha(doc: &Document, node: NodeId) -> f32 {
		doc.paint_ancestors(node)
			.map(|id| super::convert::opacity(&doc.node(id).style.computed))
			.product()
	}

	pub(super) fn shows(doc: &Document, node: NodeId) -> bool {
		!Look::of_node(doc.node(node)).hidden() && Self::alpha(doc, node) > 0.0
	}
}

/// One paint step. Geometry is an index into [`Plan::geos`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
	/// Opens a layer for stacking context `node` (effects and/or a transform).
	Push {
		/// The context root.
		node:  NodeId,
		/// Outer geometry (clip applies to the composited layer).
		geo:   u32,
		/// The space the layer opens when its transform is more than a
		/// translation; the layer transform is that space's
		/// [`Space::transform`] and the node's box is at its local origin.
		space: Option<u32>,
	},
	/// Closes the innermost layer.
	Pop,
	/// A box: shadows, backgrounds, borders, painted and inline
	/// content.
	Box {
		/// The element.
		node: NodeId,
		/// Geometry.
		geo:  u32,
		/// How many items right after this one paint the box's in-flow
		/// descendants and scrollbars, all in its coordinate space (its
		/// positioned descendants and stacking contexts paint elsewhere, and
		/// so does its scrollbar when it paints over them): skipping them with
		/// it skips the box's subtree there. `0` for a stacking context's
		/// root.
		run:  u32,
		/// A stacking context's root whose opacity folds into its background
		/// color instead of a layer of its own ([`folds`]).
		fold: bool,
	},
	/// What paints over a box's descendants (see the module docs): its
	/// `-stencil-rim`, then its overlay scrollbar when it scrolls.
	Over {
		/// The box (rimmed or a scroll container).
		node: NodeId,
		/// Geometry of the container's own box.
		geo:  u32,
	},
}

/// What a hit test may meet of a box and its run ([`Item::Box`]), measured
/// from the box's origin: no point outside it hits the box, its inline
/// content or a box of its run ([`super::hit`] works it out and passes over
/// the whole run for such a point).
///
/// [`Plan`] keeps it per box until something it was worked out from changes:
/// a walk reads the box afresh (its children, its role or what the order
/// reads of it changed; the boxes above it are walked then too), or the box
/// or a node below it is among the changed nodes of [`Plan::replay`] or
/// [`Plan::patch`] (its layout, inline content, scroll offset or style
/// changed). A box moving with everything in its run keeps it: scrolling
/// drops only the scroll container's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Extent {
	/// The bounds from the origin of the box's geometry ([`Geo::origin`]);
	/// infinite where nothing bounds it.
	pub rect: Span,
	/// The geometry the box's origin is placed from ([`Plan::base`]): its
	/// run parent's bounds hold it only while that is the run parent's own.
	pub base: Option<u32>,
}

/// A bounding box of two opposite corners (`lo`, `hi`) from a box's origin;
/// infinite where nothing bounds it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Span {
	/// The top-left corner.
	pub lo: Vec2,
	/// The bottom-right corner.
	pub hi: Vec2,
}

/// What a stacking context's transform made of it when the order was built.
#[derive(Clone, Copy, Debug)]
enum Outcome {
	/// A pure translation, folded into the origin and snapping origin of
	/// geometry `.0`.
	Folded(u32),
	/// A transform that opens space `.0`.
	Space(u32),
}

/// Inputs to [`Plan::matrix`] for a transformed stacking context.
#[derive(Clone, Copy, Debug)]
struct Transform {
	/// The context root.
	node:        NodeId,
	/// The context's outer geometry.
	outer:       u32,
	/// The element's own transform ([`geometry::transform`]).
	local:       Mat4,
	/// Typed effects keep border-box-local coordinates even for translations.
	force_space: bool,
	/// The layout parent's perspective in its own border-box space, with the
	/// parent and its geometry.
	persp:       Option<(NodeId, u32, Mat4)>,
}

impl Transform {
	/// A windowed recording can reflow against a fixed edge. Carry the
	/// placement remainder into the resized axis so its contents and the
	/// compensating move round together. A scroll alone must keep the
	/// recorded grid: it moves all the rows as one, without repainting.
	fn local_origin(&self, doc: &Document, records: bool, residual: Vec2) -> Vec2 {
		if !records {
			return residual;
		}
		let fragments = doc.paint.fragments.borrow();
		let state = &fragments[&self.node];
		if !state.windowed {
			return Vec2::ZERO;
		}
		if state
			.env
			.is_none_or(|env| env.device != doc.scale.to_bits())
		{
			return residual;
		}
		let last = state.recorded_box;
		let layout = &doc.node(self.node).layout;
		Vec2::new(
			if layout.width == last.w {
				last.x
			} else {
				residual.x
			},
			if layout.height == last.h {
				last.y
			} else {
				residual.y
			},
		)
	}

	/// Recomputes `local` and `persp` from the boxes' current sizes. `false`
	/// when either is gone (an identity transform).
	fn refresh(&mut self, doc: &Document, records: bool) -> bool {
		let look = Look::of_node(doc.node(self.node));
		self.force_space = local_effects(doc, self.node, &look, records);
		let Some(local) = geometry::node_transform(doc, self.node)
			.or_else(|| self.force_space.then_some(Mat4::IDENTITY))
		else {
			return false;
		};
		self.local = local;
		if let Some((parent, _, p)) = &mut self.persp {
			let pn = doc.node(*parent);
			let Some(persp) =
				geometry::perspective(&pn.style.computed, pn.layout.width, pn.layout.height)
			else {
				return false;
			};
			*p = persp;
		}
		true
	}
}

/// One geometry computation or order check of [`Plan::build`]. Kept in the
/// order it ran (every input before its users), so [`Plan::replay`] can
/// update affected steps in dependency order.
#[derive(Clone, Copy, Debug)]
enum Step {
	/// The origin of box `node` in geometry `geo`: `base`'s origin (its
	/// layout parent's, or its walk parent's before that is placed) plus the
	/// box's layout position and sticky offset (when `sticky`), less the
	/// painted scroll offset of `scroll`. A `base` in another space (the
	/// viewport a `position: fixed` box is laid out in, seen from inside a
	/// fragment root or transform) maps into `geo`'s through the viewport.
	/// The snapping origin follows walk parent `parent`.
	Place {
		node:   NodeId,
		geo:    u32,
		base:   u32,
		parent: u32,
		scroll: Option<NodeId>,
		sticky: bool,
	},
	/// The transform `transforms[transform]` of a context, into `outcome`.
	Transform { transform: u32, outcome: Outcome },
	/// Clip `clip` of box `node` at geometry `geo`: its overflow clip along
	/// `axes`, or its `clip-path` without.
	Clip { node: NodeId, clip: u32, geo: u32, axes: Option<[bool; 2]> },
	/// Geometry `geo` takes the origin and snapping origin of `from` (the same
	/// box inside its `clip-path`).
	Follow { geo: u32, from: u32 },
	/// Transformed context `node` has no transform at its size (an identity:
	/// no layer, no space); fits while that holds.
	Untransformed { node: NodeId },
	/// Scroll container `node` shows its overlay scrollbar item (`shown`) or
	/// not; fits while [`wants_scrollbar`] agrees.
	Scrollbar { node: NodeId, shown: bool },
}

/// What the order read of one walked node's own state: while every changed
/// node reads the same, the order holds and only its geometry needs redoing
/// ([`Plan::holds_or_affected`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Sig {
	/// The order's part of the node's look ([`Look::order`]).
	look:             Look,
	/// Whether it generates a box.
	has_box:          bool,
	/// Whether `content-visibility` skips its contents: the walk passes
	/// them by ([`box_children`]).
	skipped:          bool,
	/// Its layout parent ([`layout::layout_parent`]).
	parent:           Option<NodeId>,
	/// Whether `::-webkit-scrollbar { display: none }` hides its scrollbar.
	hide_scrollbar:   bool,
	/// Whether sticky descendants can select this box as their scrollport.
	scroll_container: bool,
	/// Effects open a space without a transform. Transform steps check
	/// the space requirement themselves when there is one.
	effects:          bool,
	/// A descendant needs this group's backdrop, requiring isolation or
	/// preventing a fragment recording (even on a folded transform).
	blends:           bool,
	/// Paints a known opaque exclude mask as a decoration-only rim.
	ring:             bool,
	/// Its opacity folds into its background color ([`folds`]).
	fold:             bool,
	/// A value slot animates it: it keeps its own layer ([`slotted`]).
	slotted:          bool,
}

impl Sig {
	/// What the order reads of `node` (`n`, whose style looks like `look`).
	fn new(doc: &Document, node: NodeId, n: &Node, look: Look, blends: &Blends) -> Self {
		let fragment = doc.paint.is_fragment(node);
		let descendant_blends = (fragment || look.isolates()) && blends.descendants(doc, node);
		let records = fragment && !descendant_blends;
		let slotted = slotted(doc, node);
		let transform_slot = doc.anim.value_slots.forces_space(node);
		let mut order = look.order();
		if slotted {
			// A held slot keeps these decisions across animated samples.
			order.set_slotted(transform_slot);
		}
		Self {
			look: order,
			has_box: n.layout.has_box,
			skipped: n.layout.skipped(),
			parent: layout::layout_parent(doc, node),
			hide_scrollbar: n.style.pseudo.hide_scrollbar,
			// Hidden and clip share Look's clip/scroll bits, but only hidden
			// is a sticky scrollport. A change must patch and reindex the
			// descendant dependencies, not merely replay their old inputs.
			scroll_container: geometry::is_scroll_container(&n.style.computed),
			effects: !order.transform() && local_effects(doc, node, &look, records),
			blends: descendant_blends,
			ring: super::background::ring_width(doc, node, look).is_some(),
			fold: folds(doc, node, n, &look),
			slotted,
		}
	}

	/// What the order reads of `node` now.
	fn of(doc: &Document, node: NodeId, blends: &Blends) -> Self {
		let n = doc.node(node);
		Self::new(doc, node, n, Look::of_node(n), blends)
	}
}

/// A positioned box, stacking context or rim/scrollbar a walk deferred to its
/// context's lists, in walk (tree) order: what copying a box's part
/// re-lists.
#[derive(Clone, Copy, Debug)]
struct Esc {
	/// The box, context root, or rimmed box or scroll container.
	node: NodeId,
	/// Its `z-index` among the lists ([`Entry::z`]).
	z:    i32,
	/// What it paints.
	kind: Deferred,
}

/// What a deferred [`Esc`] paints.
#[derive(Clone, Copy, Debug)]
enum Deferred {
	/// A stacking context ([`Entry::Context`]).
	Context,
	/// A positioned `z-index: auto` box ([`Entry::Positioned`]).
	Positioned,
	/// A box's rim and overlay scrollbar ([`Entry::Over`]).
	Over,
}

/// The arena entries a node's walk fills ([`NONE`] for those it never
/// needed). A node keeps them across [`Plan::patch`] walks, which rewrite
/// them in place, so the copied items and steps of other nodes keep naming
/// the right geometry and clips; each role has its own entry, so a node that
/// changes roles keeps the old entry until the node is freed.
#[derive(Clone, Copy, Debug)]
struct Slots {
	/// The geometry of its box ([`Plan::place`]).
	place:      u32,
	/// The clip of its children ([`Plan::child_clip`]).
	clip:       u32,
	/// Clip confining an embedded document's scoped presentation roots.
	scope_clip: u32,
	/// Its transform, in [`Plan::transforms`].
	transform:  u32,
	/// The geometry its translation folds into.
	folded:     u32,
	/// The space its transform opens.
	space:      u32,
	/// Its geometry at the local origin of `space`.
	local:      u32,
	/// Its `clip-path` clip.
	basic:      u32,
	/// Its geometry inside the basic clip.
	inner:      u32,
}

impl Slots {
	/// No entries yet.
	const EMPTY: Self = Self {
		place:      NONE,
		clip:       NONE,
		scope_clip: NONE,
		transform:  NONE,
		folded:     NONE,
		space:      NONE,
		local:      NONE,
		basic:      NONE,
		inner:      NONE,
	};
}

/// What the walks recorded of one node: its [`Sig`] and [`Slots`], and
/// where the last order holds its part, for [`Plan::patch`] to copy it or to
/// find its children's parts.
///
/// Offsets count from where the enclosing part starts, so they survive
/// copying that part elsewhere: a stacking context's own items, steps and
/// deferred entries and a positioned box's items from the first item, step
/// and entry of the enclosing context; any other box's items from its run
/// parent's (the box item of the in-flow parent box or positioned box whose
/// run holds it, or the context's first in-flow item); a box's steps (from
/// its [`Step::Place`]) and deferred entries (its own first, when deferred)
/// from its walk parent's first (a box's, or the context's).
#[derive(Clone, Copy, Debug)]
struct Rec {
	/// What the order read of it.
	sig:       Sig,
	/// Its arena entries.
	slots:     Slots,
	/// The geometry its descendants position against (the content side of
	/// its box); [`NONE`] without a box.
	by_node:   u32,
	/// Offset of its first item: a context's first, a box's box item.
	items:     u32,
	/// For a context, the enclosing context that its item offset counts
	/// from. Copying a whole context leaves its descendants' offsets valid.
	enclosing: Option<NodeId>,
	/// Its items: a context's, or a box's box item with its run.
	len:       u32,
	/// Offset of its first step.
	steps:     u32,
	/// Its steps: a context's own (the walk of its subtree included), or a
	/// box's from its `Place` through the walk of its subtree.
	walked:    u32,
	/// Offset of its first deferred entry ([`Plan::escapes`]).
	esc:       u32,
	/// Its deferred entries: a context's own (nested contexts' included), or
	/// those of a box's walk.
	escaped:   u32,
	/// A context's offset of its first in-flow item, from its first item.
	flow:      u32,
	/// Arena entries its part uses, for garbage accounting.
	live:      u32,
	/// Whether the last walk to reach it made it a box with a part of its
	/// own (in flow, or positioned with `z-index: auto`) rather than a
	/// stacking context: [`Plan::collect`] copies the part of one that
	/// reads the same without reading the node again.
	boxed:     bool,
}

impl Rec {
	/// A node not walked before, reading like `sig`.
	const fn new(sig: Sig) -> Self {
		Self {
			sig,
			slots: Slots::EMPTY,
			by_node: NONE,
			items: 0,
			enclosing: None,
			len: 0,
			steps: 0,
			walked: 0,
			esc: 0,
			escaped: 0,
			flow: 0,
			live: 0,
			boxed: false,
		}
	}
}

/// A child list change since the order was last brought up to date.
#[derive(Clone, Copy, Debug)]
enum Moved {
	/// An element joined a child list: [`Plan::patch`] walks its subtree
	/// afresh.
	Joined(NodeId),
	/// An element left the child list of this node: [`Plan::patch`] walks
	/// its children again.
	Left { parent: NodeId, child: NodeId },
}

/// A deferred member of a stacking context's lists.
#[derive(Debug)]
enum Entry {
	/// A child stacking context, painted by [`Plan::context`] (reusing its
	/// part of the last order when `reuse`).
	Context { node: NodeId, geo: u32, z: i32, reuse: bool },
	/// Positioned `z-index: auto` box `node` with its in-flow descendants.
	Positioned { node: NodeId, items: Vec<Item> },
	/// Unchanged positioned `z-index: auto` box `node`, whose `len` items
	/// the last order holds from `from`: emitted from there.
	Reused { node: NodeId, from: u32, len: u32 },
	/// The rim and overlay scrollbar of box `node` (geometry `geo`, no
	/// stacking context), listed right after its last descendant entry of
	/// `z-index` ≥ 0, at the highest `z` among them.
	Over { node: NodeId, geo: u32, z: i32 },
}

impl Entry {
	/// Where it sorts among its list (`0` for a positioned box).
	const fn z(&self) -> i32 {
		match *self {
			Self::Context { z, .. } | Self::Over { z, .. } => z,
			Self::Positioned { .. } | Self::Reused { .. } => 0,
		}
	}
}

/// Where in-flow items of the current walk go.
#[derive(Clone, Copy, Debug)]
enum Target {
	/// The context's own in-flow list.
	Flow,
	/// The items of `zero[index]` (a positioned box).
	Positioned(usize),
}

/// Where the walk of a box's children starts: the base their [`Rec`]
/// offsets count from.
#[derive(Clone, Copy, Debug)]
struct Base {
	/// Index in the walk target of the run parent's box item (`0` for a
	/// context's in-flow list).
	at:   u32,
	/// Index of the walk parent's first step.
	step: u32,
	/// Index of the walk parent's first deferred entry.
	esc:  u32,
	/// The same three as absolute indices into the last order's items,
	/// steps and deferred entries, while the children may reuse their parts
	/// of it.
	old:  Option<[u32; 3]>,
}

/// Where the stacking context being walked starts: the base the [`Rec`]
/// offsets of its positioned boxes and child contexts count from.
#[derive(Clone, Copy, Debug, Default)]
struct Ctx {
	/// The context root (`None` outside the root context).
	node:  Option<NodeId>,
	/// Index of its first item.
	items: u32,
	/// Index of its first step.
	steps: u32,
	/// Index of its first deferred entry.
	esc:   u32,
	/// The same three in the last order, while its descendants may reuse
	/// their parts of it.
	old:   Option<[u32; 3]>,
}

/// Lists of one stacking context.
#[derive(Debug, Default)]
struct Lists {
	neg:  Vec<Entry>,
	flow: Vec<Item>,
	zero: Vec<Entry>,
	pos:  Vec<Entry>,
}

impl Lists {
	/// Lists `entry`, a context with `z-index` `z` or a positioned box.
	fn list(&mut self, z: i32, entry: Entry) {
		match z {
			..0 => self.neg.push(entry),
			0 => self.zero.push(entry),
			_ => self.pos.push(entry),
		}
	}
}

/// Values by node. The map allocates on its first insert, so an empty
/// [`Plan`] (what `mem::take` leaves behind while a reused one is out) costs
/// nothing.
struct NodeMap<T>(Option<SecondaryMap<NodeId, T>>);

impl<T> Default for NodeMap<T> {
	fn default() -> Self {
		Self(None)
	}
}

impl<T> NodeMap<T> {
	/// The value recorded for `node`.
	fn get(&self, node: NodeId) -> Option<&T> {
		self.0.as_ref()?.get(node)
	}

	/// The value recorded for `node`, to change.
	fn get_mut(&mut self, node: NodeId) -> Option<&mut T> {
		self.0.as_mut()?.get_mut(node)
	}

	/// Records `value` for `node`.
	fn insert(&mut self, node: NodeId, value: T) {
		self.0.get_or_insert_default().insert(node, value);
	}

	/// Every node with its value.
	fn iter(&self) -> impl Iterator<Item = (NodeId, &T)> {
		self.0.iter().flat_map(|map| map.iter())
	}

	/// Every value, to change.
	fn values_mut(&mut self) -> impl Iterator<Item = &mut T> {
		self.0.iter_mut().flat_map(|map| map.values_mut())
	}

	/// Forgets `node`'s value and returns it.
	fn remove(&mut self, node: NodeId) -> Option<T> {
		self.0.as_mut()?.remove(node)
	}

	/// Whether no node has a value.
	fn is_empty(&self) -> bool {
		self.0.as_ref().is_none_or(|map| map.is_empty())
	}

	/// Forgets every node, keeping the capacity.
	fn clear(&mut self) {
		if let Some(map) = &mut self.0 {
			map.clear();
		}
	}
}

/// One user of a document node, geometry or coordinate space, linked from
/// the input's head in [`Dependencies`].
#[derive(Clone, Copy, Debug)]
struct User {
	step: u32,
	next: u32,
}

/// A stable step ID's last position and number of input links. It is live
/// only while [`Dependencies::ids`] names it back at that position.
#[derive(Clone, Copy)]
struct StepLocation {
	at:    u32,
	links: u32,
}

/// Scheduled steps the queue of [`Dependencies`] holds before a sweep may
/// take over.
const SWEEP_MIN: usize = 64;

/// The share of all steps (one in this many) that must be scheduled for a
/// sweep over them to cost less than queueing each: a queued step costs a
/// heap push and pop, tens of times a swept step's stamp read.
const SWEEP_SHARE: usize = 64;

/// Reverse dependencies. A patch relinks only new steps; a full walk or
/// compaction discards the index. Replay visits inputs' users in step order.
#[derive(Default)]
struct Dependencies {
	/// The users of each document node, with the index generation they were
	/// linked at: a head of an earlier index is none.
	nodes:       NodeMap<(u32, u32)>,
	indexed:     u32,
	geos:        Vec<u32>,
	spaces:      Vec<u32>,
	users:       Vec<User>,
	/// Stable IDs in execution order. Copying steps rebases their IDs,
	/// leaving their reverse links in place.
	ids:         Vec<u32>,
	old_ids:     Vec<u32>,
	locations:   Vec<StepLocation>,
	/// New step ranges between copies, to be linked after the walk.
	unlinked:    Vec<std::ops::Range<usize>>,
	/// Steps that place a box across spaces, including any retired IDs
	/// still in the index. Slot-only painting needs replay if any are live.
	cross_space: Vec<u32>,
	/// Counts kept links during a walk so retired links can be compacted.
	live_links:  usize,
	/// A step enters `ready` at most once per replay, without clearing a
	/// plan-sized bitmap each time.
	scheduled:   Vec<u32>,
	epoch:       u32,
	/// Step indices are topological: the smallest ready step runs first.
	ready:       BinaryHeap<Reverse<u32>>,
	/// Steps scheduled and not run yet.
	pending:     u32,
	/// Once many steps are scheduled (a scrolled or moved subtree), the
	/// step the rest are found from by walking `scheduled`, in place of
	/// `ready`.
	sweep:       Option<u32>,
	/// By step ID, the scroller whose user list leaves out the held `Place`
	/// step ([`Plan::park`]), null for every other step, and the link a
	/// scheduling of that list since unlinked ([`NONE`] while it holds it),
	/// linked back on unparking.
	parked:      Vec<(NodeId, u32)>,
}

impl Dependencies {
	/// Starts collecting reused IDs and ranges of fresh steps.
	fn walk(&mut self, reuse: bool) {
		std::mem::swap(&mut self.ids, &mut self.old_ids);
		self.ids.clear();
		self.unlinked.clear();
		self.live_links = 0;
		if !reuse {
			self.reset_index();
		}
	}

	/// Forgets the links and IDs, keeping the allocated buffers.
	fn reset_index(&mut self) {
		self.indexed = self.indexed.wrapping_add(1);
		if self.indexed == 0 {
			self.nodes.clear();
			self.indexed = 1;
		}
		self.users.clear();
		self.geos.clear();
		self.spaces.clear();
		self.locations.clear();
		self.cross_space.clear();
		self.ids.clear();
		self.unlinked.clear();
		self.live_links = 0;
		self.parked.clear();
	}

	/// Reserves IDs for steps the current walk did not copy.
	fn fresh_to(&mut self, end: usize) {
		let start = self.ids.len();
		if start != end {
			self.unlinked.push(start..end);
			self.ids.resize(end, NONE);
		}
	}

	/// Appends and rebases a copied range, without relinking its inputs.
	fn copy(&mut self, at: usize, from: u32, len: u32) {
		self.fresh_to(at);
		let ids = &self.old_ids[from as usize..(from + len) as usize];
		self.ids.extend_from_slice(ids);
		for (at, &id) in (at..).zip(ids) {
			let location = &mut self.locations[id as usize];
			location.at = index(at);
			self.live_links += location.links as usize;
		}
	}

	/// Whether `id` is a currently live step, and its topological index.
	fn position(&self, id: u32) -> Option<u32> {
		let at = self.locations[id as usize].at;
		(self.ids.get(at as usize) == Some(&id)).then_some(at)
	}

	/// Links `step` to the list starting at `head`.
	fn link(users: &mut Vec<User>, head: &mut u32, step: u32) {
		users.push(User { step, next: *head });
		*head = index(users.len() - 1);
	}

	/// Records a document input.
	fn node(&mut self, node: NodeId, step: u32) {
		let indexed = self.indexed;
		if let Some((at, head)) = self.nodes.get_mut(node) {
			if *at != indexed {
				*at = indexed;
				*head = NONE;
			}
			Self::link(&mut self.users, head, step);
		} else {
			let mut head = NONE;
			Self::link(&mut self.users, &mut head, step);
			self.nodes.insert(node, (indexed, head));
		}
	}

	/// The head of the users of document node `node` ([`NONE`] without any).
	fn of_node(&self, node: NodeId) -> u32 {
		match self.nodes.get(node) {
			Some(&(at, head)) if at == self.indexed => head,
			_ => NONE,
		}
	}

	/// Records a geometry input.
	fn geo(&mut self, geo: u32, step: u32) {
		Self::link(&mut self.users, &mut self.geos[geo as usize], step);
	}

	/// Records a coordinate-space input.
	fn space(&mut self, space: u32, step: u32) {
		Self::link(&mut self.users, &mut self.spaces[space as usize], step);
	}

	/// Starts a sparse update, retaining its queue and all index storage.
	fn begin(&mut self) {
		self.ready.clear();
		self.pending = 0;
		self.sweep = None;
		self.epoch = self.epoch.wrapping_add(1);
		if self.epoch == 0 {
			self.scheduled.fill(0);
			self.epoch = 1;
		}
	}

	/// Queues the users of an input once each.
	fn schedule(&mut self, head: u32) {
		self.schedule_in(head, None);
	}

	/// Queues the users of document node `node` once each, leaving out (for
	/// good) the steps parked away from it ([`Plan::park`]).
	fn schedule_node(&mut self, node: NodeId) {
		self.schedule_in(self.of_node(node), Some(node));
	}

	/// Queues the users in the list from `head`, the list of node `parker`
	/// when given (whose parked users it unlinks).
	fn schedule_in(&mut self, mut head: u32, parker: Option<NodeId>) {
		let mut last = head;
		while head != NONE {
			let link = head;
			let user = self.users[link as usize];
			head = user.next;
			let live = self.position(user.step);
			let parked = live.is_some()
				&& parker.is_some()
				&& self
					.parked
					.get(user.step as usize)
					.is_some_and(|&(by, _)| Some(by) == parker);
			let Some(at) = live.filter(|_| !parked) else {
				// Only live IDs can be copied into the next walk. Splice out
				// retired links so later replays need not scan them again,
				// keeping the stored head as an anchor even if it retired.
				// Parked links go the same way, kept for unparking.
				if last != link {
					self.users[last as usize].next = head;
					if parked {
						self.parked[user.step as usize].1 = link;
					}
				}
				continue;
			};
			last = link;
			self.queue(at);
		}
		if self.sweep.is_none()
			&& self.ready.len() > SWEEP_MIN
			&& self.ready.len() * SWEEP_SHARE > self.scheduled.len()
		{
			// Every queued step is stamped in `scheduled`, and those that
			// ran come before the first of them.
			self.sweep = self.ready.peek().map(|&Reverse(at)| at);
			self.ready.clear();
		}
	}

	/// Queues the step at `at` once.
	fn queue(&mut self, at: u32) {
		let scheduled = &mut self.scheduled[at as usize];
		if *scheduled != self.epoch {
			*scheduled = self.epoch;
			self.pending += 1;
			match &mut self.sweep {
				// Before any step ran, an input may schedule steps ahead
				// of the first so far; a running step's users come after
				// it.
				Some(from) => *from = (*from).min(at),
				None => self.ready.push(Reverse(at)),
			}
		}
	}

	/// Leaves held `Place` step `id` out of the user list of `scroller`, its
	/// scroll input, from that list's next scheduling on.
	fn park(&mut self, id: u32, scroller: NodeId) {
		let at = id as usize;
		if at >= self.parked.len() {
			self.parked.resize(at + 1, (NodeId::default(), NONE));
		}
		self.parked[at] = (scroller, NONE);
	}

	/// The scroller `id` is parked away from, if any.
	fn parked_by(&self, id: u32) -> Option<NodeId> {
		self
			.parked
			.get(id as usize)
			.map(|&(by, _)| by)
			.filter(|n| !n.is_null())
	}

	/// Links parked step `id` back into the user list of its scroller,
	/// unless that list still holds it.
	fn unpark(&mut self, id: u32) {
		let Some(&(scroller, link)) = self.parked.get(id as usize) else {
			return;
		};
		if scroller.is_null() {
			return;
		}
		self.parked[id as usize] = (NodeId::default(), NONE);
		if link == NONE {
			return;
		}
		// The unlinked entry goes back at the head of the list.
		let indexed = self.indexed;
		match self.nodes.get_mut(scroller) {
			Some((at, head)) if *at == indexed => {
				self.users[link as usize].next = *head;
				*head = link;
			},
			_ => self.node(scroller, id),
		}
	}

	/// Takes the scheduled step that comes first in dependency order.
	fn next(&mut self) -> Option<u32> {
		let at = match self.sweep {
			None => self.ready.pop()?.0,
			Some(from) => {
				if self.pending == 0 {
					return None;
				}
				let ahead = self.scheduled[from as usize..]
					.iter()
					.position(|&at| at == self.epoch)?;
				let at = from + index(ahead);
				self.sweep = Some(at + 1);
				at
			},
		};
		self.pending -= 1;
		Some(at)
	}
}

/// Changed nodes [`Plan::touch`] leaves unstamped at most.
const MAX_UNTOUCHED: usize = 4096;

/// How far past a scroller's clip a box must lie to be held back
/// ([`Plan::hold`]): more than the emitter's culling slack and the pixel
/// snapping of its edges at device scale `scale`.
fn hold_slack(scale: f32) -> f32 {
	4.0 + 4.0 / scale.max(0.25)
}

/// A scroller's parked boxes ([`Plan::park`]), by the top of their spans;
/// entries no longer parked go when [`Plan::wake`] meets them, or all at
/// once past twice as many as `live`.
#[derive(Default)]
struct Parked {
	/// The bottom of each span, by its top ([`ordered`]) and step ID.
	boxes:   BTreeMap<(i32, u32), f32>,
	/// At least the length of every span in `boxes`.
	longest: f32,
	/// How many of `boxes` are still parked.
	live:    usize,
}

/// The top-level entries of a scroller's run that may show
/// ([`Plan::shown_run`]), for the order whose items are `items` (a
/// [`Plan::items_id`]) and its box item at `at`.
#[derive(Default)]
struct ShownRun {
	items:   u64,
	at:      usize,
	/// Whether every top-level box is laid out in the scroller: otherwise
	/// nothing is indexed.
	indexed: bool,
	/// `[item, len]` of each top-level entry but the held boxes, in order.
	shown:   Vec<[u32; 2]>,
	/// Every top-level box with its entry, by node.
	boxes:   Vec<(NodeId, [u32; 2])>,
}

/// `v` as an integer in the same total order ([`f32::total_cmp`]).
const fn ordered(v: f32) -> i32 {
	let bits = v.to_bits().cast_signed();
	bits ^ ((bits >> 31).cast_unsigned() >> 1).cast_signed()
}

/// The inverse of [`ordered`].
const fn from_ordered(key: i32) -> f32 {
	f32::from_bits((key ^ ((key >> 31).cast_unsigned() >> 1).cast_signed()).cast_unsigned())
}

/// What boxes placed from geometry `key[0]` inside clip `key[1]` (both in
/// space `key[2]`) and scrolled by `scroller` show through ([`Plan::hold`]).
#[derive(Clone, Copy)]
struct Shown {
	key:      [u32; 3],
	scroller: NodeId,
	/// The clip's bounds; `None` when it lies in another space.
	view:     Option<gfx::Rect>,
	/// Where the base's origin lies, less the scroller's offset.
	top:      f32,
}

/// Groups reached by a blending descendant, independently of retention.
#[derive(Default)]
struct Blends {
	ancestors: HashSet<NodeId>,
	previous:  HashSet<NodeId>,
}

impl Blends {
	fn descendants(&self, doc: &Document, node: NodeId) -> bool {
		!doc.paint.blending.is_empty() && self.ancestors.contains(&node)
	}

	fn rebuild(&mut self, doc: &Document) {
		self.ancestors.clear();
		'blend: for &node in &doc.paint.blending {
			if !doc.contains(node) || !matches!(look::blend_reach(doc, node), BlendReach::Here) {
				continue;
			}
			// A detached or hidden subtree can still have boxes from an earlier
			// layout. Check the path even above the first isolating group.
			let mut at = node;
			while at != doc.root() {
				let Some(parent) = doc.parent(at) else {
					continue 'blend;
				};
				if self.ancestors.contains(&parent) {
					break;
				}
				if box_children(doc, parent).is_empty() || Look::of_node(doc.node(parent)).none() {
					continue 'blend;
				}
				at = parent;
			}
			// Include the first boundary itself: it sees this blend, but its
			// parent doesn't. A blending boundary contributes in its own turn.
			// Boxless `display: contents` ancestors pass their children through.
			for parent in doc.ancestors(node) {
				if !self.ancestors.insert(parent)
					|| !matches!(look::blend_reach(doc, parent), BlendReach::Children)
				{
					break;
				}
			}
		}
	}
}

/// Slots available to new nodes, by the arena they index.
#[derive(Default)]
struct Vacant {
	geos:       Vec<u32>,
	clips:      Vec<u32>,
	spaces:     Vec<u32>,
	transforms: Vec<u32>,
}

/// The flattened paint order with its geometry, clip and space arenas.
/// Reused across builds.
#[derive(Default)]
pub struct Plan {
	/// Paint items in order.
	pub items:           Vec<Item>,
	/// Names [`Plan::items`]: every walk takes a fresh value, unique across
	/// plans, so equal values mean equal items (`0`: never walked, empty).
	pub items_id:        u64,
	/// Geometry arena.
	pub geos:            Vec<Geo>,
	/// Clip arena.
	pub clips:           Vec<Clip>,
	/// Space arena (`0` is the viewport).
	pub spaces:          Vec<Space>,
	/// How the arenas were computed and which geometry-dependent decisions
	/// the order made, in order ([`Plan::replay`]).
	steps:               Vec<Step>,
	/// Reverse input dependencies for sparse geometry updates.
	dependencies:        Dependencies,
	/// Inputs of [`Step::Transform`].
	transforms:          Vec<Transform>,
	/// Arena indices returned by destroyed nodes. A virtual list can turn
	/// over its entire window without forcing an unrelated full walk.
	vacant:              Vacant,
	/// What the walks recorded of each node.
	recs:                NodeMap<Rec>,
	blends:              Blends,
	/// What hit tests worked out of the boxes they met ([`Extent`]).
	extents:             RefCell<NodeMap<Extent>>,
	/// By scroller, what of its run may show ([`Plan::shown_run`]).
	shown_runs:          RefCell<NodeMap<ShownRun>>,
	/// Every positioned box and stacking context the walk deferred, in walk
	/// order: each box's and context's are a run of it ([`Rec::esc`]).
	escapes:             Vec<Esc>,
	/// The last order's items, steps and deferred entries while a walk
	/// builds the next (recycled buffers otherwise).
	old_items:           Vec<Item>,
	old_steps:           Vec<Step>,
	old_escapes:         Vec<Esc>,
	/// The viewport's top layer roots the last walk ordered, whose parts of
	/// [`Plan::old_items`] a patch may copy ([`Plan::presented`]), and the
	/// ones the current walk orders.
	old_presented:       Vec<NodeId>,
	presented:           Vec<NodeId>,
	/// Child list changes since the order was last brought up to date.
	moves:               Vec<Moved>,
	/// More than [`MAX_MOVES`] came: the next patch walks everything again.
	overflowed:          bool,
	/// Boxes whose placed geometry changed since [`Plan::take_shifted`] last
	/// took them, and whether an order was built afresh since (every box may
	/// have moved then).
	shifted:             Vec<NodeId>,
	rebuilt:             bool,
	/// Scratch of [`Plan::repack`]: where every box was placed (origin and
	/// snapping origin).
	placed:              Vec<(NodeId, Vec2, Vec2)>,
	/// Nodes whose geometry-dependent decision the last [`Plan::replay`] or
	/// walk found no longer fitting (a walk that found any is void).
	misfits:             Vec<NodeId>,
	/// Boxes whose `Place` step a replay left unrun ([`Plan::is_held`]),
	/// with the vertical extent each and its run paint over, from its
	/// base's origin before its scroller's offset: a box scrolled out of
	/// view is placed again only once it may show, so scrolling costs what
	/// shows, not the whole scrolled content ([`Plan::hold`]).
	held:                NodeMap<[f32; 2]>,
	/// The geometry entries of the boxes in [`Plan::held`], one bit each.
	held_geos:           Vec<u64>,
	/// Held boxes to place again ([`Plan::touch`], [`Plan::release`]).
	unheld:              Vec<NodeId>,
	/// Scratch of [`Plan::wake`].
	unheld_keys:         Vec<(i32, u32)>,
	/// A release runs: nothing is held back.
	releasing:           bool,
	/// The nodes changed since the last update and their ancestors, by
	/// [`Plan::touch`] stamp: their ink bounds may be stale.
	touched:             NodeMap<u32>,
	/// The current [`Plan::touch`] stamp.
	touch:               u32,
	/// The nodes [`Plan::touch`] has yet to stamp.
	untouched:           Vec<NodeId>,
	/// What [`Plan::hold`] last read of a scroller, for its other boxes in
	/// the same [`Plan::propagate`] (which runs a scroller's steps before
	/// those of the boxes it scrolls).
	shown:               Option<Shown>,
	/// By scroller, the held boxes its offset changes no longer schedule
	/// ([`Plan::park`]), as of dependency index `parked_index`.
	parked:              NodeMap<Parked>,
	parked_index:        u32,
	/// Geometry and space entries the current walk rewrote, with what they
	/// held before: copied steps reading one that now holds another value
	/// run again after the walk ([`Plan::settle`]).
	prior_geos:          Vec<(u32, Geo)>,
	prior_spaces:        Vec<(u32, Space)>,
	/// [`Plan::patch`] marks by node: `(epoch, fresh)`, walked afresh when
	/// `fresh`, otherwise on the path to a change.
	marks:               NodeMap<(u32, bool)>,
	/// The current marking ([`Plan::patch`] runs).
	epoch:               u32,
	/// The stacking context being walked.
	ctx:                 Ctx,
	/// Arena entries the last walk used (the rest is garbage).
	live:                u32,
	/// Recycled lists.
	lists:               Vec<Lists>,
	/// Recycled item vectors.
	vecs:                Vec<Vec<Item>>,
	/// [`Plan::build`] and [`Plan::refresh`] runs, for tests pinning when an
	/// order is reused.
	#[cfg(test)]
	pub(crate) builds:   usize,
	/// [`Plan::patch`] runs that kept the order they left (walked or found
	/// standing), for the same tests.
	#[cfg(test)]
	pub(crate) patches:  usize,
	/// Boxes the last walk walked and parts it copied, for tests pinning
	/// how much a patch reuses.
	#[cfg(test)]
	pub(crate) visits:   [usize; 2],
	/// Geometry steps the last replay executed.
	#[cfg(test)]
	pub(crate) replayed: usize,
	/// Steps linked into the dependency index on the last walk.
	#[cfg(test)]
	indexed:             usize,
}

/// [`Plan::is_stacking_context`] given whether `node` needs its own space for
/// effects ([`local_effects`]).
fn stacks(doc: &Document, node: NodeId, look: &Look, effects: bool) -> bool {
	look.stacking()
		|| doc.layer_root(node)
		|| doc.owns_layers(node)
		|| effects
		|| slotted(doc, node)
		|| (look.z_set()
			&& doc
				.parent(node)
				.is_some_and(|p| Look::of_node(doc.node(p)).items_stack()))
}

/// CSS spatial effects operate in a node's border-box coordinate
/// space, as do a fragment root's recording
/// ([`crate::retention::Recording::Fragment`]) and a box promising motion
/// ([`Look::moves`]).
fn local_effects(doc: &Document, node: NodeId, look: &Look, records: bool) -> bool {
	look.local_space || look.moves() || doc.anim.value_slots.forces_space(node) || records
}

/// Whether a value slot animates `node` ([`crate::anim`]): it stacks and keeps
/// a layer of its own, whatever its current opacity or transform, so the
/// order does not change as the animated values pass `1` or `none`.
fn slotted(doc: &Document, node: NodeId) -> bool {
	doc.anim.value_slots.forces_layer(node)
}

/// Whether `node` (`n`, looking like `look`) folds its opacity into its
/// background color instead of compositing a layer: opacity is its only
/// layer effect, its style paints nothing but that color
/// ([`Look::fadable`]) and nothing else paints in it (no children, painted
/// content, inline content, list marker, scrollbar or local effects), so
/// the faded color is exactly what the layer would composite. The root and
/// the body, whose backgrounds may paint the canvas, keep their layers.
pub fn folds(doc: &Document, node: NodeId, n: &Node, look: &Look) -> bool {
	look.fadable()
		&& node != doc.root()
		&& node != doc.body()
		&& doc.children(node).is_empty()
		&& n.painted.is_none()
		&& n.layout.inline.is_none()
		&& n.layout.anonymous.is_empty()
		&& n.layout.symbol.is_none()
		&& !scrollable(n, look)
		&& !slotted(doc, node)
		&& !local_effects(doc, node, look, doc.paint.is_fragment(node))
}

/// Children that may generate paint items: none for `svg`, whose content its
/// box paints ([`super::svg`]), nor for a box whose contents
/// `content-visibility` skips.
pub fn box_children(doc: &Document, node: NodeId) -> &[NodeId] {
	let n = doc.node(node);
	if n.tag() == Some(crate::Tag::Svg) || n.layout.skipped() {
		&[]
	} else {
		doc.children(node)
	}
}

/// Whether box `n`, whose style looks like `look`, may show an overlay
/// scrollbar: it scrolls along an axis and its scrollbars are not hidden.
pub(super) fn scrollable(n: &Node, look: &Look) -> bool {
	!n.style.pseudo.hide_scrollbar && !look.no_scrollbar() && look.scrolls()
}

/// Whether the overlay scrollbar item of scrollable box `n` is needed: it
/// overflows along an axis it scrolls.
pub(super) fn wants_scrollbar(n: &Node, look: &Look) -> bool {
	let [sx, sy] = look.scroll();
	let l = &n.layout;
	let cw = l.width - l.border.horizontal();
	let ch = l.height - l.border.vertical();
	(sy && l.scroll_height > ch + 0.5) || (sx && l.scroll_width > cw + 0.5)
}

/// `len` as an arena index or offset.
fn index(len: usize) -> u32 {
	u32::try_from(len).expect("paint order arenas fit u32 indices")
}

impl Plan {
	/// Rebuilds the paint order for `doc` from scratch.
	pub fn build(&mut self, doc: &Document) {
		let _span = tracing::trace_span!("order_build").entered();
		#[cfg(test)]
		{
			self.builds += 1;
		}
		self.reset();
		self.blends.rebuild(doc);
		self.shifted.clear();
		self.rebuilt = true;
		self.walk(doc, false);
	}

	/// A current order for `doc` without [`Self::build`] when one was built
	/// before: everything is walked afresh, as by `build`, but into the
	/// arenas as they are, every node keeping its entries, so only the
	/// boxes placed differently than before count as shifted
	/// ([`Self::take_shifted`]) and no order counts as built afresh.
	/// [`Self::items_id`] is renewed as by every walk. An empty plan (never
	/// built, or the one `mem::take` leaves) is built.
	///
	/// Takes no list of changed nodes and needs no key: it reads nothing the
	/// last walk decided, so it is right whatever changed since, with style
	/// or layout work pending too (the order is then that of the layout as
	/// it stands, as `build`'s would be). The caller guarantees what it
	/// guarantees `build`: `self` is empty or was last brought up to date
	/// for this same `doc`, every node under the root is live, and while
	/// style or layout is pending the result is not kept as up to date at a
	/// key. The child list changes noted so far are consumed.
	pub fn refresh(&mut self, doc: &Document) {
		if self.geos.is_empty() || self.spaces.is_empty() {
			self.build(doc);
			return;
		}
		let _span = tracing::trace_span!("order_refresh").entered();
		#[cfg(test)]
		{
			self.builds += 1;
		}
		self.blends.rebuild(doc);
		if self.littered() {
			self.repack(doc);
		} else {
			self.rewalk(doc);
		}
	}

	/// After a large subtree was destroyed, even a repack would retain the
	/// old buffers and per-node maps. A node can own four geometry entries
	/// ([`Slots`]); allow a doubling of capacity and ordinary list churn.
	pub(super) const fn oversized(&self, nodes: usize) -> bool {
		self.geos.capacity() / 8 > nodes + GARBAGE_SLACK
	}

	/// Whether the arenas hold more entries no node uses than a walk in
	/// place should leave ([`GARBAGE_SLACK`]).
	const fn littered(&self) -> bool {
		let arenas = self.geos.len() + self.clips.len() + self.spaces.len() + self.transforms.len();
		arenas > 2 * self.live as usize + GARBAGE_SLACK
	}

	/// Empties the arenas and forgets what the walks recorded, for a walk
	/// that fills them anew.
	fn reset(&mut self) {
		self.geos.clear();
		self.clips.clear();
		self.spaces.clear();
		self.transforms.clear();
		self.vacant = Vacant::default();
		self.recs.clear();
		self.extents.get_mut().clear();
		self.held.clear();
		self.held_geos.clear();
		// The viewport's origin (the root's base) and space.
		self.geos.push(Geo {
			origin: Vec2::ZERO,
			border: geometry::SnappedBox::EMPTY,
			clip:   NO_CLIP,
			space:  0,
			snap:   Vec2::ZERO,
		});
		self.spaces.push(Space::VIEWPORT);
	}

	/// Walks the whole document afresh into the arenas as they are: every
	/// node keeps its entries ([`Slots`]), so, unlike after
	/// [`Plan::build`], only the boxes that moved count as shifted
	/// ([`Plan::take_shifted`]). Nothing is copied, so no decision can
	/// misfit. No box counts as placed until the walk places it, as after
	/// [`Plan::reset`]: a box whose layout parent the walk has yet to reach
	/// (or no longer reaches: pending layout may name a node that left) is
	/// placed from its walk parent, as [`Plan::build`] places it.
	fn rewalk(&mut self, doc: &Document) {
		for rec in self.recs.values_mut() {
			rec.by_node = NONE;
		}
		// Every box is placed by the walk.
		self.held.clear();
		self.held_geos.clear();
		self.walk(doc, false);
		self.prior_geos.clear();
		self.prior_spaces.clear();
	}

	/// Walks the whole document afresh into emptied arenas, leaving behind
	/// the entries no node uses any more. Unlike after [`Plan::build`], the
	/// boxes count as shifted ([`Plan::take_shifted`]) only where they are
	/// placed differently than before.
	fn repack(&mut self, doc: &Document) {
		let mut placed = std::mem::take(&mut self.placed);
		placed.clear();
		placed.extend(self.recs.iter().filter_map(|(node, rec)| {
			let g = self.geos.get(rec.slots.place as usize)?;
			Some((node, g.origin, g.snap))
		}));
		// Every box is placed anew: what the walk reports of that is noise.
		let shifted = std::mem::take(&mut self.shifted);
		self.reset();
		self.rewalk(doc);
		self.shifted = shifted;
		for &(node, origin, snap) in &placed {
			let now = self
				.recs
				.get(node)
				.and_then(|rec| self.geos.get(rec.slots.place as usize));
			if now.is_some_and(|g| g.origin != origin || g.snap != snap) {
				self.shifted.push(node);
			}
		}
		self.placed = placed;
	}

	/// A destroyed node can't be copied into the next order. Its entries
	/// stay intact until that walk, where new steps can overwrite them.
	/// A detach alone isn't enough: a reparented node keeps its slots.
	pub(super) fn forget(&mut self, node: NodeId) {
		let Some(rec) = self.recs.remove(node) else {
			return;
		};
		let slots = rec.slots;
		if slots.place != NONE {
			self.mark_held(slots.place, false);
			self.held.remove(node);
		}
		let vacant = &mut self.vacant;
		for geo in [slots.place, slots.folded, slots.local, slots.inner] {
			if geo != NONE {
				vacant.geos.push(geo);
			}
		}
		for clip in [slots.clip, slots.scope_clip, slots.basic] {
			if clip != NONE {
				vacant.clips.push(clip);
			}
		}
		if slots.space != NONE {
			vacant.spaces.push(slots.space);
		}
		if slots.transform != NONE {
			vacant.transforms.push(slots.transform);
		}
	}

	/// Notes that element `child` joined a child list since the order was
	/// last brought up to date.
	pub fn joined(&mut self, parent: NodeId, child: NodeId) {
		// The same element reinserted under its own parent keeps its
		// geometry inputs and relative paint slots. Walking the parent
		// already restores sibling order; changed descendants and stacking
		// decisions have their own marks. A walk between the two clears the log.
		if !matches!(
			self.moves.last(),
			Some(Moved::Left { parent: from, child: el }) if *from == parent && *el == child
		) {
			self.moved(Moved::Joined(child));
		}
	}

	/// Notes that an element left the child list of `parent` since the order
	/// was last brought up to date.
	pub fn left(&mut self, parent: NodeId, child: NodeId) {
		self.moved(Moved::Left { parent, child });
	}

	/// How many items stacking context `node`'s part of the order spans from
	/// its first (its [`Item::Push`] when layered), as the last walk left it.
	pub fn span(&self, node: NodeId) -> Option<u32> {
		self.recs.get(node).map(|rec| rec.len)
	}

	/// Whether `node` is a fragment root whose recording preserves the
	/// backdrop of each blend inside it. Not part of [`Sig`]: a node with a
	/// transform can keep its order when its recording changes.
	pub(super) fn records_subtree(&self, doc: &Document, node: NodeId) -> bool {
		doc.paint.is_fragment(node) && !self.blends.descendants(doc, node)
	}

	/// Whether `node` paints in its own stacking context, outside the
	/// enclosing in-flow run.
	pub(super) fn is_stacking_context(&self, doc: &Document, node: NodeId, look: &Look) -> bool {
		stacks(doc, node, look, local_effects(doc, node, look, self.records_subtree(doc, node)))
	}

	/// Finds the start of `node`'s current layer from its context offsets,
	/// without scanning paint items or rebasing every copied layer.
	pub(super) fn push(&self, node: NodeId) -> Option<usize> {
		let mut rec = self.recs.get(node)?;
		let mut at = rec.items as usize;
		while let Some(enclosing) = rec.enclosing {
			// Records below hidden or removed subtrees may be left behind.
			// In a live chain every non-root context follows its parent box.
			if rec.items == 0 || at >= self.items.len() {
				return None;
			}
			rec = self.recs.get(enclosing)?;
			at += rec.items as usize;
		}
		matches!(self.items.get(at), Some(Item::Push { node: n, .. }) if *n == node).then_some(at)
	}

	/// Whether applying a slot transform can move boxes in their local
	/// drawing space, rather than just move whole layers on the screen.
	pub(super) fn has_cross_space_placement(&self) -> bool {
		let d = &self.dependencies;
		d.cross_space.iter().any(|&id| d.position(id).is_some())
	}

	/// The renderer's local layer transform. With slot replay deferred,
	/// compose the new sample at the last emitted origin. The caller
	/// guarantees that no placement depends on a changing space. `scale`:
	/// device pixels per CSS px.
	pub(super) fn slot_transform(
		&self,
		node: NodeId,
		n: &Node,
		deferred: bool,
		scale: f32,
	) -> Option<Mat4> {
		let Item::Push { space: Some(space), .. } = self.items[self.push(node)?] else {
			return None;
		};
		if !deferred {
			return Some(self.spaces[space as usize].transform);
		}
		let rec = self.recs.get(node)?;
		let mut t = self.transforms[rec.slots.transform as usize];
		// Animation slots exclude extension transforms. Perspective, if
		// present in the plan, shares the unchanged layout basis.
		let style = &n.style.computed;
		t.local =
			geometry::transform(style, || geometry::transform_box(n, style)).unwrap_or(Mat4::IDENTITY);
		Some(self.matrix(&t, scale).0)
	}

	/// What a hit test last worked out of box `node` and its run, while it
	/// holds ([`Extent`]).
	pub(super) fn extent(&self, node: NodeId) -> Option<Extent> {
		self.extents.borrow().get(node).copied()
	}

	/// Keeps `extent`, which a hit test worked out of box `node` and its
	/// run from the extents of the boxes in that run, until it no longer
	/// holds ([`Extent`]).
	pub(super) fn set_extent(&self, node: NodeId, extent: Extent) {
		self.extents.borrow_mut().insert(node, extent);
	}

	/// The geometry the origin of box `node` is placed from when that is its
	/// layout parent's ([`Plan::place`]); `None` when it is its walk
	/// parent's, whichever box that is.
	pub(super) fn base(&self, doc: &Document, node: NodeId) -> Option<u32> {
		layout::layout_parent(doc, node).and_then(|p| self.by_node(p))
	}

	/// Drops the extents `node`'s own state went into ([`Extent`]): its
	/// box's, and those of the boxes above it, whose runs may hold it. A box
	/// without one ends the climb: an extent is worked out from those of
	/// every box in its run, so no box above whose run holds this one has
	/// one either.
	fn unbound(&mut self, doc: &Document, node: NodeId) {
		let extents = self.extents.get_mut();
		if extents.is_empty() || !doc.contains(node) {
			return;
		}
		let mut at = Some(node);
		while let Some(n) = at {
			let boxed = self.recs.get(n).is_some_and(|rec| rec.by_node != NONE);
			if boxed && extents.remove(n).is_none() {
				return;
			}
			at = doc.parent(n);
		}
	}

	/// Hands `f` every box whose placement in its space changed since the
	/// last call while the order kept its arenas: what a fragment
	/// ([`crate::retention::Recording::Fragment`]) recorded of such a box
	/// inside it is stale, though nothing repainted (a sticky box held
	/// against a scrollport outside, as the fragment moves). `false`, calling
	/// nothing, when an
	/// order was built afresh since: every box may have moved.
	pub fn take_shifted(&mut self, f: impl FnMut(NodeId)) -> bool {
		if std::mem::take(&mut self.rebuilt) {
			self.shifted.clear();
			return false;
		}
		self.shifted.drain(..).for_each(f);
		true
	}

	/// Notes child list change `m`.
	fn moved(&mut self, m: Moved) {
		if self.moves.len() < MAX_MOVES {
			self.moves.push(m);
		} else {
			self.overflowed = true;
		}
	}

	/// Whether every element kept its element children since the order was
	/// last brought up to date (text nodes may have come and gone).
	pub const fn same_tree(&self) -> bool {
		self.moves.is_empty() && !self.overflowed
	}

	/// Whether `self` and `other` paint alike: the same items over the same
	/// geometry, clips and spaces, wherever in the arenas they are (each
	/// entry of one corresponding to one of the other).
	#[cfg(test)]
	pub(crate) fn same(&self, other: &Self) -> bool {
		/// Correspondences between the arena entries of two plans.
		struct Iso {
			geos:   Vec<[u32; 2]>,
			clips:  Vec<[u32; 2]>,
			spaces: Vec<[u32; 2]>,
		}

		impl Iso {
			/// No correspondences yet between the arenas of `a` and `b`.
			fn new(a: &Plan, b: &Plan) -> Self {
				let n = |x: usize, y: usize| vec![[NONE; 2]; x.max(y)];
				Self {
					geos:   n(a.geos.len(), b.geos.len()),
					clips:  n(a.clips.len(), b.clips.len()),
					spaces: n(a.spaces.len(), b.spaces.len()),
				}
			}
		}

		/// Pairs `a` with `b` in `pairs` (`[0]` by `a`, `[1]` by `b`):
		/// whether neither was paired with another, and whether they are a
		/// new pair (to compare).
		fn link(pairs: &mut [[u32; 2]], a: u32, b: u32) -> (bool, bool) {
			let (fa, bb) = (pairs[a as usize][0], pairs[b as usize][1]);
			if fa == NONE && bb == NONE {
				pairs[a as usize][0] = b;
				pairs[b as usize][1] = a;
				return (true, true);
			}
			(fa == b && bb == a, false)
		}

		/// Whether space `a` of `x` corresponds to space `b` of `y`.
		fn space(iso: &mut Iso, x: &Plan, y: &Plan, a: u32, b: u32) -> bool {
			match link(&mut iso.spaces, a, b) {
				(true, true) => {
					// `parent` indexes each plan's own arena: compare the
					// enclosing spaces they name, not the slots.
					let (sa, sb) = (x.spaces[a as usize], y.spaces[b as usize]);
					sa.to_viewport == sb.to_viewport
						&& sa.transform == sb.transform
						&& sa.owner == sb.owner
						&& (sa.owner.is_none() || space(iso, x, y, sa.parent, sb.parent))
				},
				(ok, _) => ok,
			}
		}

		/// Whether clip chain `a` of `x` corresponds to chain `b` of `y`.
		fn clip(iso: &mut Iso, x: &Plan, y: &Plan, a: u32, b: u32) -> bool {
			if a == NO_CLIP || b == NO_CLIP {
				return a == b;
			}
			match link(&mut iso.clips, a, b) {
				(true, true) => {
					let (ca, cb) = (&x.clips[a as usize], &y.clips[b as usize]);
					ca.shape == cb.shape
						&& ca.on_layer == cb.on_layer
						&& space(iso, x, y, ca.space, cb.space)
						&& clip(iso, x, y, ca.parent, cb.parent)
				},
				(ok, _) => ok,
			}
		}

		/// Whether geometry `a` of `x` corresponds to geometry `b` of `y`.
		fn geo(iso: &mut Iso, x: &Plan, y: &Plan, a: u32, b: u32) -> bool {
			match link(&mut iso.geos, a, b) {
				(true, true) => {
					let (ga, gb) = (x.geos[a as usize], y.geos[b as usize]);
					ga.origin == gb.origin
						&& ga.border == gb.border
						&& ga.snap == gb.snap
						&& space(iso, x, y, ga.space, gb.space)
						&& clip(iso, x, y, ga.clip, gb.clip)
				},
				(ok, _) => ok,
			}
		}

		let mut iso = Iso::new(self, other);
		// A held box and its run are where they were placed last: only the
		// items themselves must match.
		let mut held_to = 0;
		self.items.len() == other.items.len()
			&& self
				.items
				.iter()
				.zip(&other.items)
				.enumerate()
				.all(|(at, (&a, &b))| match (a, b) {
					(
						Item::Box { node: na, geo: ga, run: ra, fold: fa },
						Item::Box { node: nb, run: rb, fold: fb, .. },
					) if at < held_to || self.is_held(ga) => {
						held_to = held_to.max(at + 1 + ra as usize);
						na == nb && ra == rb && fa == fb
					},
					(Item::Over { node: na, geo: ga }, Item::Over { node: nb, .. })
						if at < held_to || self.is_held(ga) =>
					{
						na == nb
					},
					(
						Item::Push { node: na, geo: ga, space: sa },
						Item::Push { node: nb, geo: gb, space: sb },
					) => {
						na == nb
							&& geo(&mut iso, self, other, ga, gb)
							&& match (sa, sb) {
								(Some(sa), Some(sb)) => space(&mut iso, self, other, sa, sb),
								(sa, sb) => sa.is_none() && sb.is_none(),
							}
					},
					(Item::Pop, Item::Pop) => true,
					(
						Item::Box { node: na, geo: ga, run: ra, fold: fa },
						Item::Box { node: nb, geo: gb, run: rb, fold: fb },
					) => na == nb && ra == rb && fa == fb && geo(&mut iso, self, other, ga, gb),
					(Item::Over { node: na, geo: ga }, Item::Over { node: nb, geo: gb }) => {
						na == nb && geo(&mut iso, self, other, ga, gb)
					},
					_ => false,
				})
	}

	/// Whether the order still holds for `doc` when every node whose own
	/// state may have changed since it was built is among `changed` and the
	/// DOM is unchanged ([`Plan::same_tree`]): each changed node the order
	/// walked still reads the same ([`Sig`]). Nodes it did not walk (inside
	/// `display: none` or `svg` content) cannot change it while the walked
	/// ancestor that cut them off reads the same. The already-computed
	/// `affected` blend ancestors are returned on mismatch so a fallthrough
	/// [`Plan::patch_with_affected`] does not re-run `invalidate_blends` a
	/// second time.
	pub(crate) fn holds_or_affected(
		&mut self,
		doc: &Document,
		changed: &[NodeId],
	) -> Result<(), SmallVec<[NodeId; 8]>> {
		let affected = self.invalidate_blends(doc);
		let ok = changed
			.iter()
			.copied()
			.chain(affected.iter().copied())
			.all(|node| {
				self
					.recs
					.get(node)
					.is_none_or(|rec| !doc.contains(node) || rec.sig == Sig::of(doc, node, &self.blends))
			});
		if ok { Ok(()) } else { Err(affected) }
	}

	/// Recheck isolation and recording decisions only where a blend started
	/// or stopped reaching the group, even if the group itself never changed.
	fn invalidate_blends(&mut self, doc: &Document) -> SmallVec<[NodeId; 8]> {
		let blends = &mut self.blends;
		if doc.paint.blending.is_empty() && blends.ancestors.is_empty() {
			return SmallVec::new();
		}
		std::mem::swap(&mut blends.previous, &mut blends.ancestors);
		blends.rebuild(doc);
		blends
			.previous
			.symmetric_difference(&blends.ancestors)
			.copied()
			.filter(|&node| {
				self.recs.get(node).is_some_and(|r| {
					r.sig.blends || r.sig.look.isolates() || doc.paint.is_fragment(node)
				})
			})
			.collect()
	}

	/// Brings geometry up to date by running only steps reading `changed`
	/// document nodes, then users of geometry or spaces whose values changed.
	/// Every changed layout, style or scroll input must be listed. Steps run
	/// once, in the last walk's dependency order; untouched branches retain
	/// their arenas in place, without scanning or copying the step list.
	///
	/// `false` when a geometry-dependent order decision changed (transform
	/// kind or scrollbar presence): [`Plan::patch`] must walk its decider.
	pub fn replay(&mut self, doc: &Document, changed: impl IntoIterator<Item = NodeId>) -> bool {
		let _span = tracing::trace_span!("order_replay").entered();
		self.misfits.clear();
		self.dependencies.begin();
		#[cfg(test)]
		{
			self.replayed = 0;
		}
		for node in changed {
			self.dependencies.schedule_node(node);
			self.unbound(doc, node);
		}
		self.propagate(doc);
		self.misfits.is_empty()
	}

	/// Brings the steps a [`Plan::patch`] walk copied without running them up
	/// to date: those reading a node among `changed` (every node whose own
	/// state may have changed since the last update) or a geometry or space
	/// entry the walk rewrote to another value, then their users. Steps the
	/// walk ran itself read only entries it ran before (their boxes'
	/// ancestors are walked too), so running them again is harmless.
	/// A decision no longer fitting lists its decider in [`Plan::misfits`].
	fn settle(&mut self, doc: &Document, changed: &[NodeId]) {
		self.dependencies.begin();
		for &node in changed {
			self.dependencies.schedule_node(node);
			self.unbound(doc, node);
		}
		for &(geo, prior) in &self.prior_geos {
			if self.geos[geo as usize] != prior {
				self
					.dependencies
					.schedule(self.dependencies.geos[geo as usize]);
			}
		}
		for &(space, prior) in &self.prior_spaces {
			if self.spaces[space as usize] != prior {
				self
					.dependencies
					.schedule(self.dependencies.spaces[space as usize]);
			}
		}
		self.prior_geos.clear();
		self.prior_spaces.clear();
		self.propagate(doc);
	}

	/// Runs the scheduled steps in dependency order, scheduling the users of
	/// every geometry or space whose value changed; a step no longer fitting
	/// lists its decider in [`Plan::misfits`].
	fn propagate(&mut self, doc: &Document) {
		self.shown = None;
		while let Some(at) = self.dependencies.next() {
			let step = self.steps[at as usize];
			// Painted from its scroller too: no wrapper's filter or layer
			// between them reaches past the clip.
			if let Step::Place { node, geo, base, parent, scroll: Some(scroller), sticky: false } =
				step
				&& parent == base
				&& !self.releasing
				&& self.hold(doc, node, geo, base, scroller)
			{
				self.park(at, node, geo, base, scroller);
				continue;
			}
			if let Step::Place { scroll: Some(_), .. } = step {
				// It runs: back in its scroller's user list.
				self.unpark(self.dependencies.ids[at as usize]);
			}
			#[cfg(test)]
			{
				self.replayed += 1;
			}
			let output = match step {
				Step::Place { geo, .. } | Step::Follow { geo, .. } => Some(geo),
				Step::Transform { outcome: Outcome::Folded(geo), .. } => Some(geo),
				Step::Transform { transform, outcome: Outcome::Space(_) } => self
					.recs
					.get(self.transforms[transform as usize].node)
					.map(|r| r.slots.local),
				_ => None,
			};
			// A leaf still needs its new geometry, but with no steps
			// reading it there is nothing to schedule if it changed.
			let output = output.filter(|&geo| self.dependencies.geos[geo as usize] != NONE);
			let old_geo = output.map(|geo| self.geos[geo as usize]);
			let space = match step {
				Step::Transform { outcome: Outcome::Space(space), .. } => Some(space),
				_ => None,
			};
			let old_space = space.map(|space| self.spaces[space as usize]);
			if !self.run(doc, step) {
				let node = self.decider(step);
				self.misfits.push(node);
			}
			if let Some(geo) = output
				&& old_geo != Some(self.geos[geo as usize])
			{
				self
					.dependencies
					.schedule(self.dependencies.geos[geo as usize]);
			}
			if let Some(space) = space
				&& old_space != Some(self.spaces[space as usize])
			{
				self
					.dependencies
					.schedule(self.dependencies.spaces[space as usize]);
			}
			// What a scroller shows moved or changed: its parked boxes that
			// may show now run again.
			if let Step::Clip { node, clip, axes: Some(_), .. } = step {
				self.wake(doc, node, clip);
			}
		}
	}

	/// Holds back the `Place` step of box `node` at geometry `geo`, placed
	/// from `base` less the scroll offset of `scroller`, when the box would
	/// land wholly outside its innermost clip: then it and its run (its
	/// [`emit::flow_extent`](super::emit::flow_extent) bounds them) paint
	/// nothing, as painting would cull them. Only a box whose subtree paints
	/// in its run alone qualifies (no positioned box or stacking context
	/// below it, so every geometry placed from it is its run's), and that is
	/// none itself, nor one with a change at or below it since the last
	/// update ([`Plan::touch`]). Its descendants keep the geometry placed
	/// from where it was ([`Geo::held`]); the step runs again when it is
	/// scheduled (its own inputs or its scroller's changed) and the box
	/// would show, or when its subtree changes. Like culling, this is what
	/// Chromium's cull rect does for content scrolled out of view.
	fn hold(&mut self, doc: &Document, node: NodeId, geo: u32, base: u32, scroller: NodeId) -> bool {
		let g = self.geos[geo as usize];
		if g.clip == NO_CLIP {
			return false;
		}
		self.stamp_untouched(doc);
		if self.touched.get(node) == Some(&self.touch) {
			return false;
		}
		// Only a box directly in its scroller's content, outside the
		// scroller's own overflow clip as painted to the scene (not one a
		// layer applies to its output, whose filters reach past it), with no
		// separately presented layer anywhere that may be placed from it.
		let own = self
			.recs
			.get(scroller)
			.map(|rec| (rec.by_node, rec.slots.clip));
		// At unit scale only: a scaled space rasters (and culls) its layer
		// at another density, with more slack than [`hold_slack`].
		let unit = |m: &Mat4| {
			(m.x_axis.truncate().length() - 1.0).abs() < 1e-5
				&& (m.y_axis.truncate().length() - 1.0).abs() < 1e-5
		};
		if own != Some((base, g.clip))
			|| self.clips[g.clip as usize].on_layer
			|| !unit(&self.spaces[g.space as usize].to_viewport)
			|| !doc.layers.entries.is_empty()
			|| crate::extension::affects_subtree(doc, node)
		{
			return false;
		}
		let key = [base, g.clip, g.space];
		let shown = match self.shown {
			Some(shown) if shown.key == key && shown.scroller == scroller => shown,
			_ => {
				let clip = &self.clips[g.clip as usize];
				let shown = Shown {
					key,
					scroller,
					// The clip in another space bounds nothing here.
					view: (clip.space == g.space).then(|| clip.shape.bounds()),
					top: self.origin_in(base, g.space).y
						- doc.node(scroller).painted_scroll(doc.scale)[1],
				};
				self.shown = Some(shown);
				shown
			},
		};
		let Some(view) = shown.view.map(|v| v.outset(hold_slack(doc.scale))) else {
			return false;
		};
		// Held already, nothing at or below it changed since (it would be
		// touched): its walk and extent read as when it was held.
		let held = self.is_held(geo);
		let span = match self.held.get(node) {
			Some(&span) if held => span,
			_ => {
				let Some(rec) = self.recs.get(node) else {
					return false;
				};
				// A positioned box's own deferred entry is the first of its
				// walk's.
				if !rec.boxed
					|| rec.by_node != geo
					|| rec.escaped != u32::from(rec.sig.look.positioned())
				{
					return false;
				}
				let Some([top, bottom]) = super::emit::flow_extent(doc, self, node) else {
					return false;
				};
				let y = doc.node(node).layout.y;
				[y + top, y + bottom]
			},
		};
		let y = shown.top;
		if !(y + span[1] < view.y || view.bottom() < y + span[0]) {
			return false;
		}
		if !held {
			self.mark_held(geo, true);
			self.flip_shown(scroller, node, true);
			self.held.insert(node, span);
		}
		true
	}

	/// Whether the box placed at geometry `geo` is held back
	/// ([`Plan::hold`]): it lies wholly outside its innermost clip, so its
	/// geometry is where it was last placed, and what positions against it
	/// is placed from there. Nothing of its run shows; readers pass it over.
	pub(super) fn is_held(&self, geo: u32) -> bool {
		self
			.held_geos
			.get(geo as usize / 64)
			.is_some_and(|word| word & 1 << (geo % 64) != 0)
	}

	/// Sets whether geometry `geo` is held back ([`Plan::is_held`]); returns
	/// whether it was.
	fn mark_held(&mut self, geo: u32, held: bool) -> bool {
		let (word, bit) = (geo as usize / 64, 1 << (geo % 64));
		if word >= self.held_geos.len() {
			if !held {
				return false;
			}
			self.held_geos.resize(word + 1, 0);
		}
		let was = self.held_geos[word] & bit != 0;
		if held {
			self.held_geos[word] |= bit;
		} else {
			self.held_geos[word] &= !bit;
		}
		was
	}

	/// Parks held `Place` step `at` of box `node` (at geometry `geo`, placed
	/// from `base`) away from its scroller: offset changes of `scroller`
	/// no longer schedule it; [`Plan::wake`] does once it may show. Only a
	/// box positioned in the scroller's content and inside its overflow
	/// clip, as every box [`Plan::wake`] measures against them.
	fn park(&mut self, at: u32, node: NodeId, geo: u32, base: u32, scroller: NodeId) {
		let id = self.dependencies.ids[at as usize];
		if self.dependencies.parked_by(id).is_some() {
			return;
		}
		let Some(&span) = self.held.get(node) else {
			return;
		};
		let g = self.geos[geo as usize];
		let own = self
			.recs
			.get(scroller)
			.map(|rec| (rec.by_node, rec.slots.clip));
		if own != Some((base, g.clip)) || self.geos[base as usize].space != g.space {
			return;
		}
		self.sync_parked();
		self.dependencies.park(id, scroller);
		if self.parked.get(scroller).is_none() {
			self.parked.insert(scroller, Parked::default());
		}
		let parked = self.parked.get_mut(scroller).expect("inserted");
		parked.longest = parked.longest.max(span[1] - span[0]);
		parked.boxes.insert((ordered(span[0]), id), span[1]);
		parked.live += 1;
	}

	/// Notes in the [`ShownRun`] of `owner`, if one is up to date, that its
	/// box `node` was held back (`held`) or placed again.
	fn flip_shown(&mut self, owner: NodeId, node: NodeId, held: bool) {
		let items = self.items_id;
		let runs = self.shown_runs.get_mut();
		let Some(run) = runs.get_mut(owner).filter(|run| run.items == items) else {
			return;
		};
		let Ok(at) = run.boxes.binary_search_by_key(&node, |&(n, _)| n) else {
			return;
		};
		let entry = run.boxes[at].1;
		match run.shown.binary_search_by_key(&entry[0], |e| e[0]) {
			Ok(at) if held => {
				run.shown.remove(at);
			},
			Err(at) if !held => run.shown.insert(at, entry),
			_ => {},
		}
	}

	/// The top-level entries (`[item, len]`: a box with its run, a layered
	/// context, a scrollbar) of the run of box item `at` that may show, in
	/// order, leaving out held boxes ([`Plan::is_held`]): for a scroller
	/// with parked boxes ([`Plan::park`]), whose run is mostly those.
	/// `None` otherwise: every entry of the run is read.
	pub(super) fn shown_run(&self, doc: &Document, at: usize) -> Option<SmallVec<[[u32; 2]; 32]>> {
		let Item::Box { node, run, .. } = self.items[at] else {
			return None;
		};
		if run == 0
			|| self.parked_index != self.dependencies.indexed
			|| self.parked.get(node).is_none_or(|parked| parked.live == 0)
		{
			return None;
		}
		let mut runs = self.shown_runs.borrow_mut();
		if runs
			.get(node)
			.is_none_or(|r| r.items != self.items_id || r.at != at)
		{
			runs.insert(node, self.index_run(doc, node, at, run));
		}
		let run = runs.get(node)?;
		run.indexed.then(|| run.shown.iter().copied().collect())
	}

	/// Indexes the run of box item `at` of `node`, `run` items long
	/// ([`Plan::shown_run`]): only when every box at its top level is laid
	/// out in `node`, as the boxes [`Plan::hold`] holds back are.
	fn index_run(&self, doc: &Document, node: NodeId, at: usize, run: u32) -> ShownRun {
		let mut built = ShownRun { items: self.items_id, at, indexed: true, ..ShownRun::default() };
		let (mut item, end) = (at + 1, at + 1 + run as usize);
		while item < end {
			let len = match self.items[item] {
				// A layered context goes whole, as hit tests step over it.
				Item::Push { node, .. } => self
					.span(node)
					.filter(|&len| {
						let last = item + len as usize - 1;
						len >= 2 && last < end && matches!(self.items[last], Item::Pop)
					})
					.unwrap_or(1),
				Item::Box { node: child, geo, run, .. } => {
					if layout::layout_parent(doc, child) != Some(node) {
						built.indexed = false;
						break;
					}
					let entry = [index(item), run + 1];
					built.boxes.push((child, entry));
					if self.is_held(geo) {
						item += entry[1] as usize;
						continue;
					}
					run + 1
				},
				Item::Pop | Item::Over { .. } => 1,
			};
			built.shown.push([index(item), len]);
			item += len as usize;
		}
		built.boxes.sort_unstable_by_key(|&(n, _)| n);
		built
	}

	/// Links step `id` back into its scroller's user list when parked.
	fn unpark(&mut self, id: u32) {
		if let Some(scroller) = self.dependencies.parked_by(id) {
			self.dependencies.unpark(id);
			if let Some(parked) = self.parked.get_mut(scroller) {
				parked.live = parked.live.saturating_sub(1);
			}
		}
	}

	/// Forgets the parked boxes when the dependency index was built anew
	/// (its step IDs are not the parked ones; every step is linked again).
	fn sync_parked(&mut self) {
		if self.parked_index != self.dependencies.indexed {
			self.parked.clear();
			self.parked_index = self.dependencies.indexed;
		}
	}

	/// Queues the parked boxes of `scroller` that may show through its
	/// overflow clip `clip` now ([`Plan::hold`] holds the rest again).
	fn wake(&mut self, doc: &Document, scroller: NodeId, clip: u32) {
		self.sync_parked();
		let Some(mut parked) = self.parked.remove(scroller) else {
			return;
		};
		let Some(base) = self.by_node(scroller) else {
			return;
		};
		let space = self.geos[base as usize].space;
		let c = &self.clips[clip as usize];
		let top = self.origin_in(base, space).y - doc.node(scroller).painted_scroll(doc.scale)[1];
		// The spans that reach into the clip; all of them when it lies in
		// another space.
		let [lo, hi] = if c.space == space {
			let view = c.shape.bounds().outset(hold_slack(doc.scale));
			[view.y - top, view.bottom() - top]
		} else {
			[f32::NEG_INFINITY, f32::INFINITY]
		};
		let d = &self.dependencies;
		if parked.boxes.len() > 2 * parked.live + 64 {
			parked
				.boxes
				.retain(|&(_, id), _| d.parked_by(id) == Some(scroller) && d.position(id).is_some());
			parked.longest = parked
				.boxes
				.iter()
				.map(|(&(top, _), &bottom)| bottom - from_ordered(top))
				.fold(0.0, f32::max);
		}
		// A span reaching `lo` starts at most the longest span before it.
		let range = (ordered(lo - parked.longest), 0)..=(ordered(hi), u32::MAX);
		let mut gone = std::mem::take(&mut self.unheld_keys);
		gone.clear();
		for (&key, &bottom) in parked.boxes.range(range) {
			let id = key.1;
			match self.dependencies.position(id) {
				Some(_) if self.dependencies.parked_by(id) != Some(scroller) => gone.push(key),
				Some(at) if bottom >= lo => {
					self.dependencies.unpark(id);
					parked.live = parked.live.saturating_sub(1);
					self.dependencies.queue(at);
					gone.push(key);
				},
				Some(_) => {},
				None => gone.push(key),
			}
		}
		for key in &gone {
			parked.boxes.remove(key);
		}
		self.unheld_keys = gone;
		self.parked.insert(scroller, parked);
	}

	/// Stamps the nodes among `changed` (every node changed since the last
	/// update) and their ancestors, before the order is brought up to date:
	/// the ink bounds of a box with a change at or below it are cached by a
	/// paint generation its pending repaint has yet to move on, so it is
	/// not held back now, and a held one is placed again after
	/// ([`Plan::release`]). The stamps hold until a paint has moved the
	/// generations on (`inked`): an earlier update (a hit test) consumes the
	/// changed nodes before their repaint.
	pub(super) fn touch(&mut self, doc: &Document, changed: &[NodeId], inked: bool) {
		if inked {
			self.untouched.clear();
			self.touch = self.touch.wrapping_add(1);
			if self.touch == 0 {
				self.touched.clear();
				self.touch = 1;
			}
		}
		if changed.is_empty() {
			return;
		}
		if self.held.is_empty() {
			// Nothing to release: stamped only once a box may be held.
			self.untouched.extend_from_slice(changed);
			// Repeated changes without a paint or a hold stamp once past a
			// bound (stamping a stamped node stops at once).
			if self.untouched.len() > MAX_UNTOUCHED {
				self.stamp_untouched(doc);
			}
		} else {
			self.stamp_untouched(doc);
			self.stamp(doc, changed);
		}
	}

	/// Stamps the nodes [`Plan::touch`] left for the first box
	/// [`Plan::hold`] considers.
	fn stamp_untouched(&mut self, doc: &Document) {
		if !self.untouched.is_empty() {
			let untouched = std::mem::take(&mut self.untouched);
			self.stamp(doc, &untouched);
			self.untouched = untouched;
			self.untouched.clear();
		}
	}

	/// Stamps `changed` and their ancestors as touched ([`Plan::touch`]),
	/// listing the held ones to release.
	fn stamp(&mut self, doc: &Document, changed: &[NodeId]) {
		let stamp = self.touch;
		for &node in changed {
			let mut at = Some(node).filter(|&n| doc.contains(n));
			while let Some(n) = at {
				if self.touched.get(n) == Some(&stamp) {
					break;
				}
				self.touched.insert(n, stamp);
				if self.held.get(n).is_some() {
					self.unheld.push(n);
				}
				at = doc.parent(n);
			}
		}
	}

	/// Places every held box ([`Plan::hold`]) and what positions against
	/// it, for readers that need every box where it is. `false` when a
	/// decision no longer fits ([`Plan::misfits`]).
	pub(super) fn release_held(&mut self, doc: &Document) -> bool {
		// Rebuilt when next read rather than updated box by box.
		self.shown_runs.get_mut().clear();
		self.unheld.extend(self.held.iter().map(|(node, _)| node));
		self.release(doc)
	}

	/// Places the held boxes listed in [`Plan::unheld`] and what positions
	/// against them. `false` when a decision no longer fits
	/// ([`Plan::misfits`]).
	pub(super) fn release(&mut self, doc: &Document) -> bool {
		if self.unheld.is_empty() {
			return true;
		}
		let unheld = std::mem::take(&mut self.unheld);
		let mut any = false;
		for &node in &unheld {
			self.held.remove(node);
			let Some(geo) = self.recs.get(node).map(|rec| rec.slots.place) else {
				continue;
			};
			if !self.mark_held(geo, false) || !doc.contains(node) {
				continue;
			}
			if let Some(owner) = layout::layout_parent(doc, node) {
				self.flip_shown(owner, node, false);
			}
			if !any {
				any = true;
				self.misfits.clear();
				self.dependencies.begin();
			}
			// Unflagged, its step runs; what positions against it runs
			// again where it lands elsewhere.
			self.dependencies.schedule_node(node);
			self.unbound_above(doc, node);
		}
		self.unheld = unheld;
		self.unheld.clear();
		if any {
			self.releasing = true;
			self.propagate(doc);
			self.releasing = false;
		}
		self.misfits.is_empty()
	}

	/// Drops the extents of the boxes above held box `node`, which hit
	/// tests work out without it ([`Plan::unbound`]).
	fn unbound_above(&mut self, doc: &Document, node: NodeId) {
		if let Some(parent) = doc.parent(node) {
			self.unbound(doc, parent);
		}
	}

	/// Whether replay holds back some box's placement ([`Plan::hold`]).
	pub(super) fn holds(&self) -> bool {
		!self.held.is_empty()
	}

	/// Links the steps the current walk did not copy. Retired IDs may still
	/// occur in input lists; compact when they outnumber the kept links or
	/// steps (plus slack for small plans).
	fn index_steps(&mut self, doc: &Document) {
		let d = &mut self.dependencies;
		if d.users.len() > 2 * d.live_links + GARBAGE_SLACK
			|| d.locations.len() > 2 * self.steps.len() + GARBAGE_SLACK
		{
			d.reset_index();
		}
		d.fresh_to(self.steps.len());
		d.geos.resize(self.geos.len(), NONE);
		d.spaces.resize(self.spaces.len(), NONE);
		d.scheduled.resize(self.steps.len(), 0);
		let mut unlinked = std::mem::take(&mut d.unlinked);
		#[cfg(test)]
		{
			self.indexed = unlinked.iter().map(|range| range.len()).sum();
		}
		#[expect(
			clippy::iter_with_drain,
			reason = "the drained buffer is put back afterwards to keep its capacity"
		)]
		for at in unlinked.drain(..).flatten() {
			let id = index(d.locations.len());
			d.ids[at] = id;
			let before = d.users.len();
			match self.steps[at] {
				Step::Place { node, geo, base, parent, scroll, sticky } => {
					d.node(node, id);
					d.geo(base, id);
					if parent != base {
						d.geo(parent, id);
					}
					let [from, to] = [base, geo].map(|g| self.geos[g as usize].space);
					if from != to {
						d.space(from, id);
						d.space(to, id);
						d.cross_space.push(id);
					}
					if let Some(scroll) = scroll {
						d.node(scroll, id);
					}
					if sticky {
						// sticky_offset reads the containing block and every
						// layout position up to the nearest scrollport, even
						// when those boxes' paint origins did not change.
						let scroller = geometry::sticky_scroller(doc, node);
						let mut ancestor = layout::layout_parent(doc, node);
						while let Some(parent) = ancestor {
							if Some(parent) != scroll {
								d.node(parent, id);
							}
							if Some(parent) == scroller {
								break;
							}
							ancestor = layout::layout_parent(doc, parent);
						}
					}
				},
				Step::Transform { transform, .. } => {
					let t = self.transforms[transform as usize];
					d.node(t.node, id);
					d.geo(t.outer, id);
					d.space(self.geos[t.outer as usize].space, id);
					if let Some((node, geo, _)) = t.persp {
						d.node(node, id);
						d.geo(geo, id);
					}
				},
				Step::Clip { node, geo, .. } => {
					d.node(node, id);
					d.geo(geo, id);
				},
				Step::Follow { from, .. } => d.geo(from, id),
				Step::Untransformed { node } | Step::Scrollbar { node, .. } => d.node(node, id),
			}
			let links = d.users.len() - before;
			d.locations
				.push(StepLocation { at: index(at), links: index(links) });
		}
		d.unlinked = unlinked;
	}

	/// The node whose decision fallible `step` checks.
	fn decider(&self, step: Step) -> NodeId {
		match step {
			Step::Transform { transform, .. } => self.transforms[transform as usize].node,
			Step::Place { node, .. }
			| Step::Clip { node, .. }
			| Step::Untransformed { node }
			| Step::Scrollbar { node, .. } => node,
			Step::Follow { .. } => unreachable!("following never misfits"),
		}
	}

	/// Computes what `step` produces from the document and the results of the
	/// steps before it. `false` when the result no longer fits the order.
	fn run(&mut self, doc: &Document, step: Step) -> bool {
		match step {
			Step::Place { node, geo, base, parent, scroll: scroller, sticky } => {
				let l = &doc.node(node).layout;
				let base = self.origin_in(base, self.geos[geo as usize].space);
				let scroll = scroller.map_or_default(|p| doc.node(p).painted_scroll(doc.scale));
				let sticky = if sticky {
					geometry::sticky_offset(doc, node)
				} else {
					Vec2::ZERO
				};
				let snap = self.geos[parent as usize].snap;
				let released = self.mark_held(geo, false);
				let g = &mut self.geos[geo as usize];
				let origin = base + Vec2::new(l.x, l.y) + sticky - scroll;
				g.border = geometry::SnappedBox::of(doc.node(node), origin, snap, doc.scale);
				if g.origin != origin || g.snap != snap {
					g.origin = origin;
					g.snap = snap;
					self.shifted.push(node);
				}
				if released {
					self.held.remove(node);
					self.unbound_above(doc, node);
					if let Some(scroller) = scroller {
						self.flip_shown(scroller, node, false);
					}
				}
				true
			},
			Step::Transform { transform, outcome } => {
				let records = self.records_subtree(doc, self.transforms[transform as usize].node);
				let t = &mut self.transforms[transform as usize];
				if !t.refresh(doc, records) {
					return false;
				}
				let t = *t;
				let (matrix, residual) = self.matrix(&t, doc.scale);
				if !self.apply(&t, outcome, matrix, residual) {
					return false;
				}
				let geo = match outcome {
					Outcome::Space(_) => {
						let local = self
							.recs
							.get(t.node)
							.expect("transformed context")
							.slots
							.local;
						self.geos[local as usize].origin = t.local_origin(doc, records, residual);
						local
					},
					Outcome::Folded(geo) => geo,
				};
				let g = &mut self.geos[geo as usize];
				g.border = geometry::SnappedBox::of(doc.node(t.node), g.origin, g.snap, doc.scale);
				true
			},
			Step::Clip { node, clip, geo, axes } => {
				let Some(shape) = clip_shape(doc, node, self.geos[geo as usize], axes) else {
					return false;
				};
				let c = &mut self.clips[clip as usize];
				if c.shape != shape {
					c.shape = shape;
				}
				true
			},
			Step::Follow { geo, from } => {
				let from = self.geos[from as usize];
				let g = &mut self.geos[geo as usize];
				g.origin = from.origin;
				g.snap = from.snap;
				g.border = from.border;
				true
			},
			Step::Untransformed { node } => {
				let look = Look::of_node(doc.node(node));
				!local_effects(doc, node, &look, self.records_subtree(doc, node))
					&& geometry::node_transform(doc, node).is_none()
			},
			Step::Scrollbar { node, shown } => {
				let n = doc.node(node);
				wants_scrollbar(n, &Look::of_node(n)) == shown
			},
		}
	}

	/// The origin of geometry `geo` in space `space`, mapped through the
	/// viewport when `geo` lies in another; as it is where `space` cannot
	/// show it (edge-on or behind the viewer).
	fn origin_in(&self, geo: u32, space: u32) -> Vec2 {
		let g = self.geos[geo as usize];
		if g.space == space {
			return g.origin;
		}
		let to_viewport = |s: u32| self.spaces[s as usize].to_viewport;
		geometry::project(&to_viewport(g.space), g.origin.x, g.origin.y)
			.and_then(|v| geometry::unproject(&to_viewport(space), v.x, v.y))
			.unwrap_or(g.origin)
	}

	/// Records infallible `step` and runs it.
	fn record(&mut self, doc: &Document, step: Step) {
		self.steps.push(step);
		let fits = self.run(doc, step);
		debug_assert!(fits, "{step:?} fits the order it is recorded for");
	}

	/// Appends the `len` steps of the last order from `from` (a reused
	/// part's), left for [`Plan::settle`] to run where their inputs changed.
	fn copy_steps(&mut self, from: u32, len: u32) {
		self.dependencies.copy(self.steps.len(), from, len);
		self
			.steps
			.extend_from_slice(&self.old_steps[from as usize..(from + len) as usize]);
	}

	/// Fills arena entry `slot` of `arena` with `value` (adding the entry
	/// first when `slot` names none) and returns its index.
	fn fill<T>(
		arena: &mut Vec<T>,
		vacant: &mut Vec<u32>,
		live: &mut u32,
		slot: &mut u32,
		value: T,
	) -> u32 {
		*live += 1;
		if *slot == NONE {
			let Some(reused) = vacant.pop() else {
				*slot = index(arena.len());
				arena.push(value);
				return *slot;
			};
			*slot = reused;
		}
		arena[*slot as usize] = value;
		*slot
	}

	/// Fills geometry slot `slot` with `geo`, noting what an existing entry
	/// held for [`Plan::settle`].
	fn geo_in(&mut self, slot: &mut u32, geo: Geo) -> u32 {
		if *slot != NONE {
			self.prior_geos.push((*slot, self.geos[*slot as usize]));
			// Placed by the walk, no longer held.
			self.mark_held(*slot, false);
		}
		Self::fill(&mut self.geos, &mut self.vacant.geos, &mut self.live, slot, geo)
	}

	/// The clip chain for the children of `node` (looking like `look`) at
	/// geometry `geo`: its own chain plus its overflow clip, in `slots`.
	fn child_clip(
		&mut self,
		doc: &Document,
		node: NodeId,
		look: &Look,
		geo: u32,
		slots: &mut Slots,
	) -> u32 {
		let g = self.geos[geo as usize];
		let axes = look.clip();
		if !axes[0] && !axes[1] {
			return g.clip;
		}
		self.clip_axes(doc, node, geo, &mut slots.clip, axes)
	}

	fn clip_axes(
		&mut self,
		doc: &Document,
		node: NodeId,
		geo: u32,
		slot: &mut u32,
		axes: [bool; 2],
	) -> u32 {
		let g = self.geos[geo as usize];
		let empty = Clip {
			shape:    geometry::ResolvedClip::Rounded(gfx::Rect::default(), gfx::Radii::ZERO),
			on_layer: false,
			parent:   g.clip,
			space:    g.space,
		};
		let clip = Self::fill(&mut self.clips, &mut self.vacant.clips, &mut self.live, slot, empty);
		self.record(doc, Step::Clip { node, clip, geo, axes: Some(axes) });
		clip
	}

	/// The layer owner's box in the space its contents paint in.
	pub(super) fn layer_box(&self, node: NodeId) -> &Geo {
		&self.geos[self.by_node(node).expect("layer owns a box") as usize]
	}

	/// The geometry descendants of `node` position against, when it has a
	/// box placed by the walk.
	fn by_node(&self, node: NodeId) -> Option<u32> {
		self
			.recs
			.get(node)
			.map(|r| r.by_node)
			.filter(|&g| g != NONE)
	}

	/// The geometry of box `node` (looking like `look`) in `slots`, walked
	/// from the box with geometry `parent` inside clip chain `clip`: its
	/// origin from its layout parent's geometry (when placed yet; `parent`'s
	/// otherwise). Layout parents are ancestors, so the walk placed every
	/// one it reaches before.
	fn place(
		&mut self,
		doc: &Document,
		node: NodeId,
		look: &Look,
		parent: u32,
		clip: u32,
		slots: &mut Slots,
	) -> u32 {
		let placed = layout::layout_parent(doc, node).and_then(|p| Some((p, self.by_node(p)?)));
		let (base, scroll) = match placed {
			Some((p, g)) => (g, (!look.fixed() && !doc.has_layer_anchor(node)).then_some(p)),
			None => (parent, None),
		};
		let sticky = look.sticky();
		let space = self.geos[parent as usize].space;
		// Placed where it was, if anywhere: a walk reports a box as shifted
		// only when it moved ([`Plan::take_shifted`]).
		let [origin, snap] = if slots.place == NONE {
			[Vec2::ZERO; 2]
		} else {
			let g = self.geos[slots.place as usize];
			[g.origin, g.snap]
		};
		let unplaced = Geo { origin, border: geometry::SnappedBox::EMPTY, clip, space, snap };
		let geo = self.geo_in(&mut slots.place, unplaced);
		self.record(doc, Step::Place { node, geo, base, parent, scroll, sticky });
		geo
	}

	/// Local-to-parent matrix and the subpixel paint offset inside it.
	fn matrix(&self, t: &Transform, scale: f32) -> (Mat4, Vec2) {
		// The parent's perspective, in this box's outer space.
		let persp = t.persp.map_or(Mat4::IDENTITY, |(_, parent, p)| {
			let o = self.geos[parent as usize].origin;
			let to = geometry::translate(o.x, o.y);
			to * p * to.inverse()
		});
		// Round the layer's placement, not the layout of its contents.
		// Otherwise a horizontal glide can change the row a baseline rounds to.
		let outer = self.geos[t.outer as usize];
		let snapped = Vec2::new(
			geometry::snap_from(outer.origin.x, outer.snap.x, scale),
			geometry::snap_from(outer.origin.y, outer.snap.y, scale),
		);
		let m = persp * geometry::translate(snapped.x, snapped.y) * t.local;
		// As in Blink's CanPropagateSubpixelAccumulation, only pass the
		// fraction through on axes that won't rotate or scale it.
		let mut residual = outer.origin - snapped;
		if residual != Vec2::ZERO {
			let Some((sx, sy, ..)) = gfx::axis_aligned(&m) else {
				return (m, Vec2::ZERO);
			};
			if sx != 1.0 {
				residual.x = 0.0;
			}
			if sy != 1.0 {
				residual.y = 0.0;
			}
		}
		(m, residual)
	}

	/// Applies `matrix` to `outcome`, returning `false` if the order no
	/// longer fits the transform.
	fn apply(&mut self, t: &Transform, outcome: Outcome, matrix: Mat4, residual: Vec2) -> bool {
		match (outcome, geometry::as_translation(&matrix)) {
			(Outcome::Folded(geo), Some(offset)) if !t.force_space => {
				let g = &mut self.geos[geo as usize];
				// Equivalent to a layer with its box at `residual` and grid
				// at zero, translated as a whole by the authored transform.
				g.origin = offset + residual;
				g.snap = offset;
			},
			(Outcome::Space(space), translation) if t.force_space || translation.is_none() => {
				let parent = self.geos[t.outer as usize].space;
				let to_viewport = self.spaces[parent as usize].to_viewport * matrix;
				self.spaces[space as usize] =
					Space { to_viewport, transform: matrix, owner: Some(t.node), parent };
			},
			_ => return false,
		}
		true
	}

	/// Brings the order up to date with `doc` after the child list changes
	/// noted since it was last brought up to date ([`Plan::joined`],
	/// [`Plan::left`]) and changes to the nodes among `changed` (every node
	/// whose own state may have changed since). Walks again the subtrees of
	/// joined elements, of nodes that read differently to the order ([`Sig`])
	/// and of nodes whose geometry-dependent decision [`Plan::replay`] found
	/// no longer fitting, and the boxes and contexts on the paths to them;
	/// everything else keeps its items and steps, rerun for the current
	/// layout; a reused decision that no longer fits walks its node again.
	/// When no change is to a node the walk reaches (all of them below
	/// `display: none` or `svg` content, in detached trees, or to nodes that
	/// read the same), nothing is walked: the order stands and its geometry
	/// is replayed.
	/// Never rebuilds ([`Plan::build`] alone makes every box count as
	/// shifted): after more child list changes than it takes one by one, or
	/// when a reused decision keeps misfitting, it walks everything again in
	/// place ([`Plan::rewalk`]); when the arenas hold too much garbage, into
	/// emptied arenas ([`Plan::repack`]).
	pub fn patch(&mut self, doc: &Document, changed: &[NodeId]) {
		self.patch_inner(doc, changed, None);
	}

	pub(crate) fn patch_with_affected(
		&mut self,
		doc: &Document,
		changed: &[NodeId],
		affected: SmallVec<[NodeId; 8]>,
	) {
		self.patch_inner(doc, changed, Some(affected));
	}

	fn patch_inner(
		&mut self,
		doc: &Document,
		changed: &[NodeId],
		pre_affected: Option<SmallVec<[NodeId; 8]>>,
	) {
		let _span = tracing::trace_span!("order_patch").entered();
		let affected = pre_affected.unwrap_or_else(|| self.invalidate_blends(doc));
		if self.littered() || self.overflowed {
			if self.littered() {
				self.repack(doc);
			} else {
				self.rewalk(doc);
			}
			#[cfg(test)]
			{
				self.patches += 1;
			}
			return;
		}
		self.epoch = self.epoch.wrapping_add(1);
		let moves = std::mem::take(&mut self.moves);
		for &m in &moves {
			match m {
				Moved::Joined(child) => self.mark(doc, child, true),
				Moved::Left { parent, .. } => {
					if self.descended(doc, parent) {
						self.mark(doc, parent, false);
					}
				},
			}
		}
		self.moves = moves;
		self.mark_misfits(doc);
		for node in changed.iter().copied().chain(affected) {
			if doc.contains(node)
				&& self
					.recs
					.get(node)
					.is_some_and(|rec| rec.sig != Sig::of(doc, node, &self.blends))
			{
				self.mark(doc, node, true);
			}
		}
		if self.mark_of(doc.root()).is_none() {
			// No mark led up to the root: the walk would copy the whole
			// order.
			self.moves.clear();
			if self.replay(doc, changed.iter().copied()) {
				#[cfg(test)]
				{
					self.patches += 1;
					self.visits = [0; 2];
				}
				return;
			}
			self.mark_misfits(doc);
		}
		self.walk(doc, true);
		self.settle(doc, changed);
		// A copied decision no longer fitting voids the walk: walk it again
		// from what it made, its decider marked too. Each round marks more,
		// so this ends; a few rounds suffice in practice.
		for _ in 0..4 {
			if self.misfits.is_empty() {
				#[cfg(test)]
				{
					self.patches += 1;
				}
				return;
			}
			self.mark_misfits(doc);
			self.walk(doc, true);
			self.settle(doc, changed);
		}
		if !self.misfits.is_empty() {
			self.rewalk(doc);
			#[cfg(test)]
			{
				self.patches += 1;
			}
		}
	}

	/// Marks the nodes in [`Plan::misfits`] for walking afresh.
	fn mark_misfits(&mut self, doc: &Document) {
		let misfits = std::mem::take(&mut self.misfits);
		for &node in &misfits {
			self.mark(doc, node, true);
		}
		self.misfits = misfits;
	}

	/// Marks live `node` for the next walk: its subtree to walk afresh when
	/// `fresh`, otherwise itself to walk again; its ancestors as paths to it.
	fn mark(&mut self, doc: &Document, node: NodeId, fresh: bool) {
		if !doc.contains(node) {
			return;
		}
		let epoch = self.epoch;
		if let Some((at, was)) = self.marks.get(node).copied()
			&& at == epoch
		{
			// Its ancestors are marked already.
			if fresh && !was {
				self.marks.insert(node, (epoch, true));
			}
			return;
		}
		self.marks.insert(node, (epoch, fresh));
		let mut at = doc.parent(node);
		while let Some(p) = at {
			if self.marks.get(p).is_some_and(|&(e, _)| e == epoch) {
				break;
			}
			// The walk stops at `p`: nothing below it is ordered, and a
			// path to it would lead nowhere.
			if !self.descended(doc, p) {
				break;
			}
			self.marks.insert(p, (epoch, false));
			at = doc.parent(p);
		}
	}

	/// Whether the last walk went on from live `node` to its children: it
	/// reached the node, which was neither `display: none` nor an `svg` box
	/// (whose content its box paints). While such a node reads the same
	/// ([`Sig`]; [`Plan::patch`] walks afresh the ones that do not), changes
	/// below it change nothing of the order. A node no walk reached is
	/// either below one of those or joined since, with a mark of its own.
	/// A box whose contents `content-visibility` skips counts as walked
	/// into: whether it has children decides how it paints ([`folds`]).
	fn descended(&self, doc: &Document, node: NodeId) -> bool {
		doc.contains(node)
			&& self.recs.get(node).is_some_and(|rec| {
				!rec.sig.look.none()
					&& (!rec.sig.has_box || doc.node(node).tag() != Some(crate::Tag::Svg))
			})
	}

	/// How the current [`Plan::patch`] marked `node`: `Some(true)` to walk
	/// afresh, `Some(false)` on a path to a change.
	fn mark_of(&self, node: NodeId) -> Option<bool> {
		self
			.marks
			.get(node)
			.filter(|&&(e, _)| e == self.epoch)
			.map(|&(_, fresh)| fresh)
	}

	/// Walks `doc` into a new order, reusing the parts of the last one that
	/// [`Plan::patch`] did not mark when `reuse`. A full build clears the
	/// arenas first.
	fn walk(&mut self, doc: &Document, reuse: bool) {
		/// The last [`Plan::items_id`] a walk took.
		static WALKS: AtomicU64 = AtomicU64::new(0);
		self.items_id = WALKS.fetch_add(1, Ordering::Relaxed) + 1;
		std::mem::swap(&mut self.items, &mut self.old_items);
		std::mem::swap(&mut self.steps, &mut self.old_steps);
		std::mem::swap(&mut self.escapes, &mut self.old_escapes);
		std::mem::swap(&mut self.presented, &mut self.old_presented);
		self.presented.clear();
		self.items.clear();
		self.steps.clear();
		self.dependencies.walk(reuse);
		self.escapes.clear();
		self.moves.clear();
		self.overflowed = false;
		self.misfits.clear();
		self.prior_geos.clear();
		self.prior_spaces.clear();
		#[cfg(test)]
		{
			self.visits = [0; 2];
		}
		// The viewport's geometry and space.
		self.live = 2;
		let root = doc.root();
		let n = doc.node(root);
		let look = Look::of_node(n);
		let sig = Sig::new(doc, root, n, look, &self.blends);
		let prev = self.recs.get(root).copied();
		let reuse = reuse && prev.is_some() && self.mark_of(root) != Some(true);
		let mut rec = prev.unwrap_or_else(|| Rec::new(sig));
		rec.sig = sig;
		if look.none() {
			rec.by_node = NONE;
			self.recs.insert(root, rec);
			self.index_steps(doc);
			return;
		}
		self.ctx = Ctx { old: reuse.then_some([0; 3]), ..Ctx::default() };
		let geo = self.place(doc, root, &look, 0, NO_CLIP, &mut rec.slots);
		self.recs.insert(root, rec);
		self.context(doc, root, geo, reuse);
		// The viewport's top layers are separate roots, not children of the
		// CSS root's span (including when that span is a retained layer).
		self.presented(doc, None, 0, NO_CLIP, reuse);
		self.index_steps(doc);
	}

	/// Orders the top layers `owner` scopes (`None`: the viewport's) in
	/// geometry `parent` and clip `clip`. A viewport layer the last walk
	/// ordered too copies its part of the last order while unmarked, as a
	/// child context does, when `reuse`; its offsets count from the start of
	/// the order then. One it did not order (hidden, or under `display:
	/// none` since) holds offsets of an older order and is walked afresh.
	fn presented(
		&mut self,
		doc: &Document,
		owner: Option<NodeId>,
		parent: u32,
		clip: u32,
		reuse: bool,
	) {
		for entry in &doc.layers.entries {
			if entry.owner != owner {
				continue;
			}
			let root = entry.root;
			let n = doc.node(root);
			if !n.layout.has_box
				|| !doc.is_attached(root)
				|| doc
					.ancestors(root)
					.any(|p| Look::of_node(doc.node(p)).none())
			{
				continue;
			}
			let look = Look::of_node(n);
			if look.none() {
				continue;
			}
			let sig = Sig::new(doc, root, n, look, &self.blends);
			let prev = self.recs.get(root).copied();
			let mut r = prev.unwrap_or_else(|| Rec::new(sig));
			r.sig = sig;
			let outer = self.place(doc, root, &look, parent, clip, &mut r.slots);
			self.recs.insert(root, r);
			let reuse = owner.is_none()
				&& reuse
				&& self.old_presented.contains(&root)
				&& prev.is_some_and(|rec| rec.sig.effects == sig.effects)
				&& self.mark_of(root) != Some(true);
			self.context(doc, root, outer, reuse);
			if owner.is_none() {
				self.presented.push(root);
			}
		}
	}

	/// Emits stacking context `node` whose untransformed geometry is `outer`,
	/// copying its part of the last order when `reuse` and it is unmarked.
	fn context(&mut self, doc: &Document, node: NodeId, outer: u32, reuse: bool) {
		let mut rec = *self
			.recs
			.get(node)
			.expect("the walk recorded the context it placed");
		let items = index(self.items.len());
		let steps = index(self.steps.len());
		let esc = index(self.escapes.len());
		let old = if reuse {
			self
				.ctx
				.old
				.map(|[i, s, e]| [i + rec.items, s + rec.steps, e + rec.esc])
		} else {
			None
		};
		let at = [items - self.ctx.items, steps - self.ctx.steps, esc - self.ctx.esc];
		rec.enclosing = self.ctx.node;
		if let Some([oi, os, oe]) = old
			&& self.mark_of(node).is_none()
		{
			self
				.items
				.extend_from_slice(&self.old_items[oi as usize..(oi + rec.len) as usize]);
			self
				.escapes
				.extend_from_slice(&self.old_escapes[oe as usize..(oe + rec.escaped) as usize]);
			self.copy_steps(os, rec.walked);
			self.live += rec.live;
			[rec.items, rec.steps, rec.esc] = at;
			self.recs.insert(node, rec);
			#[cfg(test)]
			{
				self.visits[1] += 1;
			}
			return;
		}
		#[cfg(test)]
		{
			self.visits[0] += 1;
		}
		let live = self.live;
		// Read afresh: what a hit test worked out of its root box goes.
		self.extents.get_mut().remove(node);
		let n = doc.node(node);
		let look = Look::of_node(n);
		let mut geo = outer;
		let mut space = None;
		let records = self.records_subtree(doc, node);
		let force_space = local_effects(doc, node, &look, records);
		let local = if look.transform() || force_space {
			let local =
				geometry::node_transform(doc, node).or_else(|| force_space.then_some(Mat4::IDENTITY));
			if local.is_none() {
				self.steps.push(Step::Untransformed { node });
			}
			local
		} else {
			None
		};
		let mut local_origin = Vec2::ZERO;
		if let Some(local) = local {
			let persp = layout::layout_parent(doc, node)
				.filter(|_| !doc.layer_root(node))
				.and_then(|parent| {
					let pg = self.by_node(parent)?;
					let pn = doc.node(parent);
					geometry::perspective(&pn.style.computed, pn.layout.width, pn.layout.height)
						.map(|p| (parent, pg, p))
				});
			let t = Transform { node, outer, local, force_space, persp };
			let slot = &mut rec.slots.transform;
			let transform =
				Self::fill(&mut self.transforms, &mut self.vacant.transforms, &mut self.live, slot, t);
			let (matrix, residual) = self.matrix(&t, doc.scale);
			let outcome = if !force_space && geometry::as_translation(&matrix).is_some() {
				let g = self.geos[outer as usize];
				geo = self.geo_in(&mut rec.slots.folded, g);
				Outcome::Folded(geo)
			} else {
				let slot = &mut rec.slots.space;
				if *slot != NONE {
					self.prior_spaces.push((*slot, self.spaces[*slot as usize]));
				}
				let s = Self::fill(
					&mut self.spaces,
					&mut self.vacant.spaces,
					&mut self.live,
					slot,
					Space::VIEWPORT,
				);
				space = Some(s);
				local_origin = t.local_origin(doc, records, residual);
				Outcome::Space(s)
			};
			self.steps.push(Step::Transform { transform, outcome });
			self.apply(&t, outcome, matrix, residual);
			if let Outcome::Folded(geo) = outcome {
				let g = &mut self.geos[geo as usize];
				g.border = geometry::SnappedBox::of(n, g.origin, g.snap, doc.scale);
			}
		}
		let fold = space.is_none() && folds(doc, node, n, &look);
		let layered = space.is_some()
			|| (look.isolates() && rec.sig.blends)
			|| ((look.layer() && !rec.sig.ring || slotted(doc, node)) && !fold);
		if layered {
			self.items.push(Item::Push { node, geo, space });
		}
		if let Some(space) = space {
			let clip = self.geos[geo as usize].clip;
			let border = geometry::SnappedBox::of(n, local_origin, Vec2::ZERO, doc.scale);
			let local = Geo { origin: local_origin, border, clip, space, snap: Vec2::ZERO };
			geo = self.geo_in(&mut rec.slots.local, local);
		}
		let g = self.geos[geo as usize];
		if look.basic_clip()
			&& let Some(shape) = clip_shape(doc, node, g, None)
		{
			let shape = Clip { shape, on_layer: layered, parent: g.clip, space: g.space };
			let clip = Self::fill(
				&mut self.clips,
				&mut self.vacant.clips,
				&mut self.live,
				&mut rec.slots.basic,
				shape,
			);
			self.steps.push(Step::Clip { node, clip, geo, axes: None });
			let inner = self.geo_in(&mut rec.slots.inner, Geo { clip, ..g });
			self.steps.push(Step::Follow { geo: inner, from: geo });
			geo = inner;
		}
		// Descendants reuse their parts while they position against the same
		// geometry (in the same space and clip).
		let old = old.filter(|_| rec.by_node == geo);
		let flow = old.map(|[i, s, e]| [i + rec.flow, s, e]);
		rec.by_node = geo;
		self.recs.insert(node, rec);
		let outside =
			std::mem::replace(&mut self.ctx, Ctx { node: Some(node), items, steps, esc, old });
		self.items.push(Item::Box { node, geo, run: 0, fold });

		let mut lists = self.lists.pop().unwrap_or_default();
		let clip = self.child_clip(doc, node, &look, geo, &mut rec.slots);
		let base = Base { at: 0, step: steps, esc, old: flow };
		for &c in box_children(doc, node) {
			self.collect(doc, c, geo, clip, &mut lists, Target::Flow, base);
		}
		lists.neg.sort_by_key(Entry::z);
		lists.pos.sort_by_key(Entry::z);
		self.emit(doc, &mut lists.neg);
		rec.flow = index(self.items.len()) - items;
		self.items.append(&mut lists.flow);
		self.emit(doc, &mut lists.zero);
		self.emit(doc, &mut lists.pos);
		self.lists.push(lists);
		if doc.owns_layers(node) {
			let scoped = self.clip_axes(doc, node, geo, &mut rec.slots.scope_clip, [true, true]);
			self.presented(doc, Some(node), geo, scoped, false);
		}
		if self.over(node, n, &look) {
			self.items.push(Item::Over { node, geo });
		}
		if layered {
			self.items.push(Item::Pop);
		}
		self.ctx = outside;
		[rec.items, rec.steps, rec.esc] = at;
		rec.len = index(self.items.len()) - items;
		rec.walked = index(self.steps.len()) - steps;
		rec.escaped = index(self.escapes.len()) - esc;
		rec.live = self.live - live;
		self.recs.insert(node, rec);
	}

	/// Whether box `node` (`n`, looking like `look`) takes an [`Item::Over`]:
	/// it has a rim or a resizer, or shows an overlay scrollbar.
	fn over(&mut self, node: NodeId, n: &Node, look: &Look) -> bool {
		// Always ask, so the scrollbar decision is recorded.
		self.scrollbar(node, n, look) || look.rim() || look.resizer()
	}

	/// Whether box `node` (`n`, looking like `look`) shows an overlay
	/// scrollbar, recording the decision for [`Plan::replay`] when it
	/// depends on its overflow.
	fn scrollbar(&mut self, node: NodeId, n: &Node, look: &Look) -> bool {
		if !scrollable(n, look) {
			return false;
		}
		let shown = wants_scrollbar(n, look);
		self.steps.push(Step::Scrollbar { node, shown });
		shown
	}

	/// Emits and drains deferred entries.
	fn emit(&mut self, doc: &Document, entries: &mut Vec<Entry>) {
		for entry in entries.drain(..) {
			match entry {
				Entry::Context { node, geo, reuse, .. } => self.context(doc, node, geo, reuse),
				Entry::Positioned { node, mut items } => {
					self.emitted(node);
					self.items.append(&mut items);
					self.vecs.push(items);
				},
				Entry::Reused { node, from, len } => {
					self.emitted(node);
					self
						.items
						.extend_from_slice(&self.old_items[from as usize..(from + len) as usize]);
				},
				Entry::Over { node, geo, .. } => self.items.push(Item::Over { node, geo }),
			}
		}
	}

	/// Records where the items of positioned box `node`, emitted next, start
	/// in the context being emitted ([`Rec::items`]).
	fn emitted(&mut self, node: NodeId) {
		let at = index(self.items.len()) - self.ctx.items;
		if let Some(rec) = self.recs.get_mut(node) {
			rec.items = at;
		}
	}

	/// Paints the rim, overlay scrollbar and resizer of box `node` (geometry
	/// `geo`, no stacking context), whose walk deferred the entries from `from`
	/// on: right after the last of them that paints over its in-flow content
	/// (`z-index` ≥ 0), or else at the end of its run in `target`.
	fn bar(&mut self, lists: &mut Lists, target: Target, node: NodeId, geo: u32, from: u32) {
		let over = self.escapes[from as usize..]
			.iter()
			.map(|e| e.z)
			.filter(|&z| z >= 0)
			.max();
		match over {
			// Stable sorting keeps it after the entries of the same `z` listed
			// before it, its descendants among them.
			Some(z) => {
				self.escapes.push(Esc { node, z, kind: Deferred::Over });
				lists.list(z, Entry::Over { node, geo, z });
			},
			None => Self::target(lists, target).push(Item::Over { node, geo }),
		}
	}

	/// The in-flow items of `target`.
	fn target(lists: &mut Lists, target: Target) -> &mut Vec<Item> {
		match target {
			Target::Flow => &mut lists.flow,
			Target::Positioned(i) => match &mut lists.zero[i] {
				Entry::Positioned { items, .. } => items,
				Entry::Context { .. } | Entry::Over { .. } | Entry::Reused { .. } => {
					unreachable!("a positioned target names a walked positioned entry")
				},
			},
		}
	}

	/// Walks `node` (a descendant of the current stacking context) from the
	/// box with geometry `parent`, inside that box's child clip `clip`, its
	/// [`Rec`] offsets counting from `base`.
	fn collect(
		&mut self,
		doc: &Document,
		node: NodeId,
		parent: u32,
		clip: u32,
		lists: &mut Lists,
		target: Target,
		base: Base,
	) {
		if doc.layer_root(node) {
			return;
		}
		let mark = self.mark_of(node);
		// An unmarked box in a reused part reads as it did ([`Plan::patch`]
		// marks every node that reads differently) and its walk parent,
		// reusing its own part, stacks its children as before: its part is
		// copied without reading the document.
		if mark.is_none()
			&& let Some(prev) = self.recs.get(node).copied()
			&& prev.boxed
			&& let Some(old) = self.old_part(&prev, base)
		{
			self.copy_box(node, prev, old, lists, target, base);
			return;
		}
		let n = doc.node(node);
		if n.is_text() {
			return;
		}
		// Read afresh, as the boxes above it are: what a hit test worked
		// out of it goes ([`Extent`]).
		self.extents.get_mut().remove(node);
		let look = Look::of_node(n);
		let sig = Sig::new(doc, node, n, look, &self.blends);
		let prev = self.recs.get(node).copied();
		// The last order's part of the node is where `base` says (the node
		// kept its place in the tree and reads the same).
		let reuse = base.old.is_some()
			&& prev.is_some_and(|rec| rec.sig.effects == sig.effects)
			&& mark != Some(true);
		let mut rec = prev.unwrap_or_else(|| Rec::new(sig));
		rec.sig = sig;
		rec.boxed = false;
		rec.enclosing = None;
		if look.none() {
			rec.by_node = NONE;
			self.recs.insert(node, rec);
			return;
		}
		if !n.layout.has_box {
			rec.by_node = NONE;
			self.recs.insert(node, rec);
			let base = if reuse {
				base
			} else {
				Base { old: None, ..base }
			};
			for &c in doc.children(node) {
				self.collect(doc, c, parent, clip, lists, target, base);
			}
			return;
		}
		if stacks(doc, node, &look, sig.effects) {
			let geo = self.place(doc, node, &look, parent, clip, &mut rec.slots);
			self.recs.insert(node, rec);
			let z = look.z;
			self.escapes.push(Esc { node, z, kind: Deferred::Context });
			lists.list(z, Entry::Context { node, geo, z, reuse });
			return;
		}
		let old = if reuse {
			self.old_part(&rec, base)
		} else {
			None
		};
		if let Some(part) = old
			&& mark.is_none()
		{
			self.copy_box(node, rec, part, lists, target, base);
			return;
		}
		#[cfg(test)]
		{
			self.visits[0] += 1;
		}
		let live = self.live;
		let step = index(self.steps.len());
		let esc = index(self.escapes.len());
		let geo = self.place(doc, node, &look, parent, clip, &mut rec.slots);
		rec.by_node = geo;
		rec.boxed = true;
		self.recs.insert(node, rec);
		let target = if look.positioned() {
			self
				.escapes
				.push(Esc { node, z: 0, kind: Deferred::Positioned });
			let mut items = self.vecs.pop().unwrap_or_default();
			items.clear();
			lists.zero.push(Entry::Positioned { node, items });
			Target::Positioned(lists.zero.len() - 1)
		} else {
			target
		};
		let at = index(Self::target(lists, target).len());
		Self::target(lists, target).push(Item::Box { node, geo, run: 0, fold: false });
		let clip = self.child_clip(doc, node, &look, geo, &mut rec.slots);
		let children = Base { at, step, esc, old };
		let inner = index(self.escapes.len());
		for &c in box_children(doc, node) {
			self.collect(doc, c, geo, clip, lists, target, children);
		}
		if self.over(node, n, &look) {
			self.bar(lists, target, node, geo, inner);
		}
		let items = Self::target(lists, target);
		let len = index(items.len());
		if let Item::Box { run, .. } = &mut items[at as usize] {
			*run = len - at - 1;
		}
		// A positioned box's offset is its entry's, set when emitted.
		if !look.positioned() {
			rec.items = at - base.at;
		}
		rec.len = len - at;
		rec.steps = step - base.step;
		rec.walked = index(self.steps.len()) - step;
		rec.esc = esc - base.esc;
		rec.escaped = index(self.escapes.len()) - esc;
		rec.live = self.live - live;
		self.recs.insert(node, rec);
	}

	/// Where the last order holds the part of box `rec` walked from `base`:
	/// its first item, step and deferred entry. `None` when the parts it
	/// would be found from are not reused.
	fn old_part(&self, rec: &Rec, base: Base) -> Option<[u32; 3]> {
		let [bi, bs, be] = base.old?;
		let items = if rec.sig.look.positioned() {
			self.ctx.old?[0]
		} else {
			bi
		};
		Some([items + rec.items, bs + rec.steps, be + rec.esc])
	}

	/// Copies the part of unchanged box `node` (recorded as `rec`), which the
	/// last order holds at `old` ([`Plan::old_part`]): its items (a
	/// positioned box's go with its deferred entry), its deferred entries
	/// and its steps.
	fn copy_box(
		&mut self,
		node: NodeId,
		mut rec: Rec,
		[oi, os, oe]: [u32; 3],
		lists: &mut Lists,
		target: Target,
		base: Base,
	) {
		if !rec.sig.look.positioned() {
			let items = Self::target(lists, target);
			rec.items = index(items.len()) - base.at;
			items.extend_from_slice(&self.old_items[oi as usize..(oi + rec.len) as usize]);
		}
		rec.steps = index(self.steps.len()) - base.step;
		rec.esc = index(self.escapes.len()) - base.esc;
		rec.boxed = true;
		self.recs.insert(node, rec);
		self.relist(lists, oe, rec.escaped);
		self.copy_steps(os, rec.walked);
		self.live += rec.live;
		#[cfg(test)]
		{
			self.visits[1] += 1;
		}
	}

	/// Lists again the `len` deferred entries of the last order from `from`
	/// (copying each positioned box's items), and keeps them for the next
	/// patch: the deferred part of a copied box, all unchanged.
	fn relist(&mut self, lists: &mut Lists, from: u32, len: u32) {
		let Some([items, ..]) = self.ctx.old else {
			unreachable!("copied boxes are in a context reusing its part")
		};
		for at in from..from + len {
			let esc = self.old_escapes[at as usize];
			self.escapes.push(esc);
			let rec = self.recs.get(esc.node).expect("deferred nodes were walked");
			let (node, geo, z) = (esc.node, rec.slots.place, esc.z);
			match esc.kind {
				Deferred::Context => lists.list(z, Entry::Context { node, geo, z, reuse: true }),
				Deferred::Over => lists.list(z, Entry::Over { node, geo, z }),
				Deferred::Positioned => {
					let from = items + rec.items;
					lists.zero.push(Entry::Reused { node, from, len: rec.len });
				},
			}
		}
	}
}

/// The clip of box `node` at geometry `geo`: its overflow clip along `axes`,
/// or without axes its `clip-path` (`None` when it has none).
fn clip_shape(
	doc: &Document,
	node: NodeId,
	geo: Geo,
	axes: Option<[bool; 2]>,
) -> Option<geometry::ResolvedClip> {
	let b = geo.border.geometry(doc, node);
	if let Some(axes) = axes {
		let (rect, radii) = b.overflow_clip(axes);
		Some(geometry::ResolvedClip::Rounded(rect, radii))
	} else {
		let n = doc.node(node);
		geometry::clip_path(&n.style.computed, &b, n.layout.margin)
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{Tag, css::Property as P};

	/// Nodes of `Box` items in paint order.
	fn boxes(plan: &Plan) -> Vec<NodeId> {
		plan
			.items
			.iter()
			.filter_map(|i| match i {
				Item::Box { node, .. } => Some(*node),
				_ => None,
			})
			.collect()
	}

	#[test]
	fn perspective_stage_paints_atomically_between_positioned_siblings() {
		let mut doc = Document::new();
		let _ = doc.add_sheet(
			"t.css",
			"body{margin:0}
			.cluster{position:absolute;width:400px;height:300px}
			.rails{position:absolute;inset:0;width:100%;height:100%;opacity:.5}
			.stage{position:absolute;inset:0}
			.sheet{position:absolute;left:50px;top:50px;width:100px;height:100px;transform:rotateY(10deg);\
			 background:#fff}
			.threads{position:absolute;inset:0;z-index:300}",
		);
		let body = doc.body();
		let cluster = doc.create(Tag::Div);
		doc.add_class(cluster, "cluster");
		doc.append(body, cluster);
		let rails = doc.create(Tag::Div);
		doc.add_class(rails, "rails");
		let stage = doc.create(Tag::Div);
		doc.add_class(stage, "stage");
		doc.style(stage).set(P::Perspective, 1150.0);
		let threads = doc.create(Tag::Div);
		doc.add_class(threads, "threads");
		for n in [rails, stage, threads] {
			doc.append(cluster, n);
		}
		let mut sheets = Vec::new();
		for z in [160, 100, 130] {
			let s = doc.create(Tag::Section);
			doc.add_class(s, "sheet");
			doc.style(s).set(P::ZIndex, z);
			doc.append(stage, s);
			sheets.push(s);
		}
		doc.update(0.0);
		let mut plan = Plan::default();
		plan.build(&doc);
		let order = boxes(&plan);
		let at = |n: NodeId| order.iter().position(|&o| o == n).unwrap();
		assert!(at(rails) < at(stage), "rails before stage");
		assert!(
			at(stage) < at(sheets[1])
				&& at(sheets[1]) < at(sheets[2])
				&& at(sheets[2]) < at(sheets[0])
		);
		assert!(at(sheets[0]) < at(threads), "sheets stay inside the stage context");
	}

	/// The document's cached order, brought up to date: asserts it paints
	/// like a fresh build and returns its build and patch counts and what its
	/// last walk walked and copied.
	fn cached(doc: &Document) -> ([usize; 2], [usize; 2]) {
		let _ = crate::paint::hit_test(doc, 1.0, 1.0);
		let plan = doc.paint.order.plan.borrow();
		let mut fresh = Plan::default();
		fresh.build(doc);
		assert!(plan.same(&fresh), "the cached paint order differs from a fresh one");
		for (at, item) in plan.items.iter().enumerate() {
			if let Item::Push { node, .. } = *item {
				assert_eq!(plan.push(node), Some(at), "cached layer offset for {node:?}");
			}
		}
		([plan.builds, plan.patches], plan.visits)
	}

	/// Replacing rows as a list scrolls should never make a frame walk the
	/// whole page. Hit testing should still agree with a fresh walk.
	#[test]
	fn replacing_clipped_rows_keeps_the_rest_of_the_page_cached() {
		let mut doc = Document::new();
		let body = doc.body();
		let list = doc.create(Tag::Div);
		doc.append(body, list);
		for _ in 0..128 {
			let keep = doc.create(Tag::Div);
			doc.append(body, keep);
		}
		let mut rows = Vec::new();
		for frame in 0..32 {
			for row in rows.drain(..) {
				doc.remove(row);
			}
			for _ in 0..16 {
				let row = doc.create(Tag::Div);
				doc.set_style(row, "height:12px;width:120px;overflow:hidden;transform:rotate(1deg)");
				let cell = doc.create(Tag::Div);
				doc.set_style(cell, "height:18px;transform:translateX(6px)");
				doc.append(row, cell);
				doc.append(list, row);
				rows.push(row);
			}
			doc.update(f64::from(frame));
			let (_, [walked, _]) = cached(&doc);
			if frame > 0 {
				assert!(walked < 128, "frame {frame} walked unrelated boxes ({walked})");
			}
		}
		same_geometry_and_hits(&doc);
	}

	#[test]
	fn reordered_siblings_keep_their_layers_and_pick_up_nested_changes() {
		let mut doc = Document::new();
		let body = doc.body();
		let [a, b] = [0, 1].map(|_| {
			let row = doc.create(Tag::Div);
			let inner = doc.create(Tag::Div);
			doc.set_style(inner, "opacity:0.6;height:20px");
			doc.append(row, inner);
			doc.append(body, row);
			row
		});
		doc.update(0.0);
		cached(&doc);
		let child = doc.children(a)[0];
		doc.append(body, a);
		doc.update(1.0);
		cached(&doc);
		let painted = boxes(&doc.paint.order.plan.borrow());
		assert!(
			painted.iter().position(|&n| n == b).unwrap()
				< painted.iter().position(|&n| n == child).unwrap()
		);
		doc.insert_before(body, a, Some(b));
		doc.set_style(child, "transform:rotate(8deg);height:32px");
		doc.update(2.0);
		cached(&doc);
		doc.append(b, child);
		doc.update(3.0);
		cached(&doc);
	}

	/// A change outside a shown top layer copies the layer's part of the
	/// order instead of walking it again; a layer shown again, or under a
	/// box rendered again, after a patch that left it out is walked afresh.
	/// Every patch orders like a fresh build.
	#[test]
	fn patches_copy_unchanged_top_layers() {
		use crate::top_layer::{InputTrap, LayerTier};
		let mut doc = Document::new();
		let errors = doc.add_sheet(
			"t.css",
			"body{margin:0}
			.layer{position:absolute;left:10px;top:10px;width:120px;height:90px;background:#fff}
			.ctx{position:relative;z-index:1;width:40px;height:10px;opacity:.9}
			.tint{background:#f00}
			.gone{display:none}
			.row{height:10px}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		let body = doc.body();
		let wrap = doc.create(Tag::Div);
		doc.append(body, wrap);
		let layer = doc.create(Tag::Div);
		doc.add_class(layer, "layer");
		doc.append(wrap, layer);
		let mut inner = Vec::new();
		for _ in 0..3 {
			let ctx = doc.create(Tag::Div);
			doc.add_class(ctx, "ctx");
			doc.append(layer, ctx);
			inner.push(ctx);
		}
		doc.show_top_layer(layer, LayerTier::Modal, InputTrap::Modal);
		let mut t = 0.0;
		let mut step = |doc: &mut Document| {
			t += 16.0;
			doc.update(t);
			cached(doc)
		};
		step(&mut doc);
		let row = |doc: &mut Document| {
			let row = doc.create(Tag::Div);
			doc.add_class(row, "row");
			let body = doc.body();
			doc.append(body, row);
		};
		row(&mut doc);
		let (_, [walked, copied]) = step(&mut doc);
		assert!(walked < 4, "the layer's four contexts are copied, not walked ({walked} walked)");
		assert!(copied >= 1, "the layer is copied");
		// Inside the layer.
		doc.add_class(inner[1], "tint");
		step(&mut doc);
		doc.remove(inner[2]);
		step(&mut doc);
		// Left out by a patch, then shown again with offsets of an older order.
		doc.hide_top_layer(layer);
		step(&mut doc);
		row(&mut doc);
		step(&mut doc);
		doc.show_top_layer(layer, LayerTier::Modal, InputTrap::Modal);
		step(&mut doc);
		row(&mut doc);
		step(&mut doc);
		doc.add_class(wrap, "gone");
		step(&mut doc);
		doc.remove_class(inner[1], "tint");
		row(&mut doc);
		step(&mut doc);
		doc.remove_class(wrap, "gone");
		step(&mut doc);
		row(&mut doc);
		step(&mut doc);
	}

	/// Changing a viewport top layer's own clip (`overflow: hidden`) marks
	/// the layer for a fresh subtree walk: unmarked children inside it must
	/// adopt the new clip rather than copy stale items from `old_items`.
	#[test]
	fn a_top_layer_whose_own_clip_changes_walks_its_children_afresh() {
		use crate::top_layer::{InputTrap, LayerTier};
		let mut doc = Document::new();
		let errors = doc.add_sheet(
			"t.css",
			"body{margin:0}
			.layer{position:absolute;left:10px;top:10px;width:120px;height:90px;background:#fff}
			.clip{overflow:hidden}
			.ctx{position:relative;z-index:1;width:40px;height:10px;opacity:.9}
			.row{height:10px}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		let body = doc.body();
		let layer = doc.create(Tag::Div);
		doc.add_class(layer, "layer");
		doc.append(body, layer);
		for _ in 0..3 {
			let ctx = doc.create(Tag::Div);
			doc.add_class(ctx, "ctx");
			doc.append(layer, ctx);
		}
		doc.show_top_layer(layer, LayerTier::Modal, InputTrap::Modal);
		let mut t = 0.0;
		let mut step = |doc: &mut Document| {
			t += 16.0;
			doc.update(t);
			cached(doc)
		};
		step(&mut doc);
		// Turning overflow clipping on and off changes `child_clip` without
		// changing `rec.by_node == geo`; unmarked children must re-walk.
		doc.add_class(layer, "clip");
		step(&mut doc);
		doc.remove_class(layer, "clip");
		step(&mut doc);
		// An unrelated change outside still copies the settled top layer.
		let row = doc.create(Tag::Div);
		doc.add_class(row, "row");
		doc.append(body, row);
		let (_, [walked, copied]) = step(&mut doc);
		assert!(walked < 4, "unchanged top layer still copies ({walked} walked)");
		assert!(copied >= 1, "the top layer is copied");
	}

	/// Compares the actual property trees used by rendering and hit testing
	/// with a rebuild, including points on either side of fractional edges.
	fn same_geometry_and_hits(doc: &Document) {
		let plan = crate::paint::plan(doc);
		let mut fresh = Plan::default();
		fresh.build(doc);
		assert!(plan.same(&fresh), "incremental geometry differs from rebuilding");
		for y in (0..240).step_by(7) {
			for x in (0..280).step_by(9) {
				let (x, y) = (x as f32 + 0.25, y as f32 + 0.5);
				assert_eq!(
					crate::paint::hit::hit_in(doc, &plan, x, y),
					crate::paint::hit::hit_in(doc, &fresh, x, y),
					"hit at ({x}, {y})",
				);
			}
		}
	}

	/// Recording an already local-space context does not change its order;
	/// a folded or identity transform still needs a space when recorded.
	#[test]
	fn fragment_changes_replay_while_the_transform_keeps_its_space() {
		use crate::retention::Recording;

		let mut doc = Document::new();
		let body = doc.body();
		let node = doc.create(Tag::Div);
		doc.append(body, node);
		doc.style(node).text(P::Transform, "rotate(15deg)");
		doc.update(0.0);
		let (initial, _) = cached(&doc);
		let order = |doc: &Document| doc.paint.order.plan.borrow().items_id;
		let items = order(&doc);
		for recording in [Recording::Fragment, Recording::Inline] {
			doc.set_recording(node, recording);
			assert_eq!(cached(&doc).0, initial, "{recording:?} replays");
			assert_eq!(order(&doc), items);
		}
		for transform in ["translateX(4px)", "translateX(0px)"] {
			doc.style(node).text(P::Transform, transform);
			doc.update(1.0);
			cached(&doc);
			for recording in [Recording::Fragment, Recording::Inline] {
				let before = order(&doc);
				doc.set_recording(node, recording);
				cached(&doc);
				assert_ne!(order(&doc), before, "{transform}: {recording:?} changes space");
			}
		}
	}

	#[test]
	fn sparse_layout_and_scroll_replay_only_their_geometry_users() {
		let mut doc = Document::new();
		let errors = doc.add_sheet(
			"t.css",
			"body{margin:0}
			.island{position:absolute;left:0;top:0;width:100px;height:80px;overflow:auto}
			.content{height:160px}
			.leaf{height:20px}
			.moving{position:absolute;left:2px;top:3px;width:20px;height:20px}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		let el = |doc: &mut Document, parent: NodeId, class: &str| {
			let n = doc.create(Tag::Div);
			doc.add_class(n, class);
			doc.append(parent, n);
			n
		};
		let body = doc.body();
		let mut islands = Vec::new();
		let mut moving = Vec::new();
		for i in 0..200 {
			let island = el(&mut doc, body, "island");
			doc.style(island).set(P::Left, (i * 110) as f32);
			let content = el(&mut doc, island, "content");
			el(&mut doc, content, "leaf");
			el(&mut doc, content, "leaf");
			moving.push(el(&mut doc, island, "moving"));
			islands.push(island);
		}
		doc.update(0.0);
		let (initial, _) = cached(&doc);
		let items_id = doc.paint.order.plan.borrow().items_id;
		assert!(doc.paint.order.plan.borrow().steps.len() > 1000);

		doc.style(moving[0]).set(P::Left, 9.5);
		doc.update(1.0);
		assert_eq!(cached(&doc).0, initial);
		assert!(doc.paint.order.plan.borrow().replayed <= 3, "only the moved box");
		same_geometry_and_hits(&doc);

		// Queries consume order changes independently of the display list's
		// still-flagged paint nodes. Repeated scrolls must not replay old work.
		for (i, scroll) in [20.5, 40.25, 3.75].into_iter().enumerate() {
			doc.set_scroll(islands[0], 0.0, scroll);
			doc.update(2.0 + i as f64);
			assert_eq!(cached(&doc).0, initial);
			let plan = doc.paint.order.plan.borrow();
			assert!(plan.replayed <= 12, "scroll ran {} steps", plan.replayed);
			assert_eq!(plan.items_id, items_id, "geometry does not rewrite paint order");
			drop(plan);
			assert!(doc.paint.order.changed.borrow().is_empty(), "queries drain order inputs");
			same_geometry_and_hits(&doc);
		}

		// A paint-only change leaves its origins equal; it must not fan out
		// into descendants just because the container was listed.
		doc.style(islands[0]).text(P::BackgroundColor, "#123");
		doc.update(6.0);
		assert_eq!(cached(&doc).0, initial);
		assert!(doc.paint.order.plan.borrow().replayed <= 5);
	}

	#[test]
	fn sticky_scrollport_changes_reindex_dependencies_before_sparse_resize() {
		let mut doc = Document::new();
		let errors = doc.add_sheet(
			"sticky-scrollport.css",
			"body{margin:0}
			.outer{position:absolute;left:0;top:0;width:100px;height:100px;overflow:auto}
			.inner{display:flex;flex-direction:column;height:300px;overflow:hidden}
			.spacer{height:150px;flex-shrink:0}
			.sticky{position:sticky;bottom:0;height:20px;flex-shrink:0;width:100px}
			.unrelated{position:absolute;left:200px;top:0;width:10px;height:10px}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		doc.set_viewport(300.0, 300.0, 1.0);
		let el = |doc: &mut Document, parent: NodeId, class: &str| {
			let n = doc.create(Tag::Div);
			doc.add_class(n, class);
			doc.append(parent, n);
			n
		};
		let body = doc.body();
		let outer = el(&mut doc, body, "outer");
		let inner = el(&mut doc, outer, "inner");
		// Use a preceding nonshrinking sibling: a margin on sticky itself
		// also changes its containing-block clamp and hides this failure.
		el(&mut doc, inner, "spacer");
		let sticky = el(&mut doc, inner, "sticky");
		for _ in 0..100 {
			el(&mut doc, body, "unrelated");
		}
		doc.update(0.0);
		let (initial, _) = cached(&doc);
		assert_eq!(doc.rect(sticky).raw().y, 150.0);

		// Neither Look's clip nor scroll bits changes here. Sticky must
		// switch from the inner hidden scrollport to the outer auto one.
		doc.style(inner).text(P::Overflow, "clip");
		doc.update(1.0);
		let (switched, _) = cached(&doc);
		assert_eq!(switched[0], initial[0], "changing scrollport does not rebuild");
		assert!(switched[1] > initial[1], "scrollport identity invalidates dependencies");
		assert_eq!(doc.rect(sticky).raw().y, 80.0);
		assert_eq!(crate::paint::hit_test(&doc, 10.0, 85.0), Some(sticky));

		// The origins of both ancestors stay put; only the new scrollport's
		// height changes, so geometry propagation alone cannot notify sticky.
		doc.style(outer).set(P::Height, 120.0);
		doc.update(2.0);
		assert_eq!(doc.rect(sticky).raw().y, 100.0);
		assert_ne!(crate::paint::hit_test(&doc, 10.0, 85.0), Some(sticky));
		assert_eq!(crate::paint::hit_test(&doc, 10.0, 105.0), Some(sticky));
		assert_eq!(cached(&doc).0, switched, "resize reuses the patched order");
		assert!(doc.paint.order.plan.borrow().replayed <= 12, "resize stays sparse");
		same_geometry_and_hits(&doc);

		for (i, scroll) in [40.0, 90.0, 0.0].into_iter().enumerate() {
			doc.set_scroll(outer, 0.0, scroll);
			doc.update(3.0 + i as f64);
			assert_eq!(cached(&doc).0, switched, "scroll only replays geometry");
			assert!(doc.paint.order.plan.borrow().replayed <= 12, "scroll stays sparse");
			same_geometry_and_hits(&doc);
		}

		// Repeat the scrollport switch inside a nontranslation paint space.
		doc.style(outer).text(P::Transform, "rotate(4deg)");
		doc.style(inner).text(P::Overflow, "hidden");
		doc.update(6.0);
		same_geometry_and_hits(&doc);
		doc.style(inner).text(P::Overflow, "clip");
		doc.update(7.0);
		let (transformed, _) = cached(&doc);
		doc.style(outer).set(P::Height, 140.0);
		doc.update(8.0);
		assert_eq!(cached(&doc).0, transformed);
		same_geometry_and_hits(&doc);
		doc.set_scroll(outer, 0.0, 50.0);
		doc.update(9.0);
		assert_eq!(cached(&doc).0, transformed);
		same_geometry_and_hits(&doc);
	}

	#[test]
	fn replay_tracks_sticky_perspective_nested_spaces_clips_and_snap() {
		let mut doc = Document::new();
		let errors = doc.add_sheet(
			"t.css",
			"body{margin:0}
			.port{position:absolute;left:7.25px;top:9.5px;width:220px;height:160px;overflow:auto;border:1px \
			 solid;border-radius:8px;transform:translate(.25px,.5px)}
			.stage{position:relative;width:180px;height:450px;perspective:500px}
			.holder{position:relative;width:160px;height:110px}
			.sticky{position:sticky;top:2.5px;bottom:5px;width:90px;height:30px}
			.rot{position:relative;left:13.25px;width:80px;height:80px;overflow:hidden;transform:\
			 rotateY(8deg);clip-path:inset(3% round 4px)}
			.nested{position:absolute;left:9.25px;top:10.5px;width:40px;height:25px;transform:rotate(3deg)}
			.fold{width:70px;height:30px;transform:translate(4.25px,2.5px)}
			.fixed{position:fixed;left:3px;top:4px;width:12px;height:12px}
			.zero{width:30px;height:20px;transform:translateX(0%)}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		let el = |doc: &mut Document, parent: NodeId, class: &str| {
			let n = doc.create(Tag::Div);
			doc.add_class(n, class);
			doc.append(parent, n);
			n
		};
		let body = doc.body();
		let port = el(&mut doc, body, "port");
		let stage = el(&mut doc, port, "stage");
		let holder = el(&mut doc, stage, "holder");
		let sticky = el(&mut doc, holder, "sticky");
		let rot = el(&mut doc, stage, "rot");
		el(&mut doc, rot, "nested");
		let fold = el(&mut doc, stage, "fold");
		el(&mut doc, stage, "fixed");
		let zero = el(&mut doc, stage, "zero");
		doc.update(0.0);
		same_geometry_and_hits(&doc);

		for (i, top) in [25.5, 90.25, 260.0, 2.0].into_iter().enumerate() {
			doc.set_scroll(port, 0.0, top);
			doc.update(1.0 + i as f64);
			same_geometry_and_hits(&doc);
		}
		// Overscroll changes painted placement but not sticky's in-range
		// scroll input.
		doc.node_mut(port).input.overscroll = Vec2::new(0.0, 4.75);
		doc.mark_scrolled(port);
		same_geometry_and_hits(&doc);

		// A containing block's size constrains sticky even when its origin
		// stays the same. Perspective also reads its parent's dimensions.
		doc.set_scroll(port, 0.0, 90.25);
		let sticky_before = crate::paint::hit::client_rect(&doc, sticky);
		doc.style(holder).set(P::Height, 60.0);
		doc.style(stage).set(P::Height, 260.0);
		doc.style(stage).set(P::Width, 200.0);
		doc.update(6.0);
		same_geometry_and_hits(&doc);
		assert_ne!(
			crate::paint::hit::client_rect(&doc, sticky).y,
			sticky_before.y,
			"resizing only the containing block changes sticky's clamp",
		);
		doc.style(stage).text(P::PerspectiveOrigin, "20% 70%");
		doc.style(rot).set(P::Width, 100.0);
		doc.style(rot).text(P::ClipPath, "inset(10% round 6px)");
		doc.update(7.0);
		same_geometry_and_hits(&doc);
		// Moving the outer space must refresh nested spaces even though
		// their local origins and transforms remain identical.
		doc.style(port).text(P::Transform, "rotate(4deg)");
		doc.update(8.0);
		same_geometry_and_hits(&doc);
		doc.style(port).text(P::Transform, "rotate(9deg)");
		doc.update(9.0);
		same_geometry_and_hits(&doc);
		doc.style(port).text(P::Zoom, "1.25");
		doc.update(10.0);
		same_geometry_and_hits(&doc);
		doc.style(fold).text(P::Transform, "rotate(2deg)");
		doc.style(zero).text(P::Transform, "translateX(10%)");
		doc.update(11.0);
		same_geometry_and_hits(&doc);
		doc.style(fold)
			.text(P::Transform, "translate(4.25px,2.5px)");
		doc.style(zero).text(P::Transform, "translateX(0%)");
		doc.update(12.0);
		same_geometry_and_hits(&doc);
	}

	#[test]
	fn changed_scroll_extent_reconsiders_scrollbars_without_resizing_the_port() {
		let mut doc = Document::new();
		let errors = doc.add_sheet(
			"t.css",
			"body{margin:0}
			.port{position:absolute;width:160px;height:100px;overflow:auto}
			.content{height:20px}
			.hide::-webkit-scrollbar{display:none}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		let body = doc.body();
		let port = doc.create(Tag::Div);
		doc.add_class(port, "port");
		doc.append(body, port);
		let content = doc.create(Tag::Div);
		doc.add_class(content, "content");
		doc.append(port, content);
		doc.update(0.0);
		cached(&doc);
		let size = [doc.node(port).layout.width, doc.node(port).layout.height];
		let shown = |doc: &Document| {
			crate::paint::plan(doc)
				.items
				.iter()
				.any(|item| matches!(item, Item::Over { node, .. } if *node == port))
		};
		assert!(!shown(&doc));

		doc.style(content).set(P::Height, 240.0);
		doc.update(1.0);
		assert_eq!([doc.node(port).layout.width, doc.node(port).layout.height], size);
		assert!(shown(&doc), "overflow alone introduces the scrollbar");
		same_geometry_and_hits(&doc);
		// The host computed style is unchanged by this pseudo-only rule.
		doc.toggle_class(port, "hide", true);
		doc.update(2.0);
		assert!(!shown(&doc), "the scrollbar pseudo style hides its item");
		same_geometry_and_hits(&doc);
		doc.toggle_class(port, "hide", false);
		doc.update(3.0);
		assert!(shown(&doc), "removing the pseudo-only class restores its item");
		same_geometry_and_hits(&doc);
		doc.set_scroll(port, 0.0, 120.0);
		same_geometry_and_hits(&doc);
		doc.style(content).set(P::Height, 20.0);
		doc.update(4.0);
		assert!(!shown(&doc), "shrinking content removes the scrollbar");
		assert_eq!(doc.node(port).scroll[1], 0.0, "scroll is clamped");
		same_geometry_and_hits(&doc);
	}

	/// A slow pan moves a scroller's children together: rows at fractional
	/// layout offsets keep their snapped spacing at every 0.3 px step instead
	/// of each crossing its own rounding threshold on another frame.
	#[test]
	fn slow_scrolling_moves_siblings_together() {
		let mut doc = Document::new();
		let errors = doc.add_sheet(
			"t.css",
			"body{margin:0}
			.port{position:absolute;left:0;top:0;width:120px;height:100px;overflow:auto}
			.row{height:10.3px}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		let body = doc.body();
		let port = doc.create(Tag::Div);
		doc.add_class(port, "port");
		doc.append(body, port);
		let rows: Vec<NodeId> = (0..40)
			.map(|_| {
				let row = doc.create(Tag::Div);
				doc.add_class(row, "row");
				doc.append(port, row);
				row
			})
			.collect();
		doc.update(0.0);
		let tops = |doc: &Document| -> Vec<f32> {
			let plan = crate::paint::settled_plan(doc);
			rows
				.iter()
				.map(|&row| {
					let g = plan.geos[plan.recs.get(row).expect("placed").slots.place as usize];
					geometry::BoxGeom::of(doc, row, g.origin, g.snap, doc.scale)
						.border
						.y
				})
				.collect()
		};
		let gaps = |tops: &[f32]| -> Vec<f32> { tops.windows(2).map(|w| w[1] - w[0]).collect() };
		let first = tops(&doc);
		let spacing = gaps(&first);
		for step in 1..=20 {
			let y = 0.3 * step as f32;
			doc.set_scroll(port, 0.0, y);
			doc.update(step as f64);
			let now = tops(&doc);
			assert_eq!(gaps(&now), spacing, "spacing at scroll {y}");
			assert_eq!(now[0], first[0] - geometry::snap(y, doc.scale), "whole px at scroll {y}");
			assert_eq!(doc.node(port).scroll[1], y, "the offset stays fractional");
			same_geometry_and_hits(&doc);
		}
	}

	/// An overlay scrollbar paints over what scrolls under it. Positioned
	/// and stacked descendants paint after a scroller's in-flow content, so a
	/// scroller that is no stacking context paints its bar after the last of
	/// them; a later positioned sibling still paints over it.
	#[test]
	fn overlay_scrollbars_paint_over_positioned_descendants() {
		let mut doc = Document::new();
		let errors = doc.add_sheet(
			"t.css",
			"body{margin:0}
			.port{height:100px;overflow:auto}
			.port.rel{position:relative}
			.line{height:80px}
			.card{position:relative}
			.lift{z-index:2}
			.after{position:relative;height:10px}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		let el = |doc: &mut Document, parent: NodeId, classes: &[&str]| {
			let n = doc.create(Tag::Div);
			for class in classes {
				doc.add_class(n, class);
			}
			doc.append(parent, n);
			n
		};
		let body = doc.body();
		let port = el(&mut doc, body, &["port"]);
		let cards = [0, 1].map(|_| el(&mut doc, port, &["line", "card"]));
		let after = el(&mut doc, body, &["after"]);
		// Where the box (or, with `bar`, the scrollbar) of `node` paints.
		let at = |doc: &Document, node: NodeId, bar: bool| {
			crate::paint::plan(doc)
				.items
				.iter()
				.position(|item| match *item {
					Item::Box { node: n, .. } => !bar && n == node,
					Item::Over { node: n, .. } => bar && n == node,
					_ => false,
				})
				.expect("it paints")
		};
		doc.update(0.0);
		cached(&doc);
		assert!(at(&doc, port, true) > at(&doc, cards[1], false), "over the positioned cards");
		assert!(at(&doc, port, true) < at(&doc, after, false), "under a later sibling");

		// A stacked card with a positive z-index paints after every `auto` one.
		doc.toggle_class(cards[0], "lift", true);
		doc.update(1.0);
		cached(&doc);
		assert!(at(&doc, port, true) > at(&doc, cards[0], false), "over the lifted card");
		assert!(at(&doc, port, true) > at(&doc, after, false), "after what the card lifts past");

		// A positioned scroller paints its bar past its descendants as well.
		doc.toggle_class(port, "rel", true);
		doc.update(2.0);
		cached(&doc);
		assert!(at(&doc, port, true) > at(&doc, cards[0], false), "positioned scroller");

		// With in-flow content only, the bar ends the scroller's own run.
		doc.toggle_class(cards[0], "lift", false);
		for card in cards {
			doc.toggle_class(card, "card", false);
		}
		doc.update(3.0);
		cached(&doc);
		assert_eq!(at(&doc, port, true), at(&doc, cards[1], false) + 1, "right after its content");
		same_geometry_and_hits(&doc);
	}

	/// A transcript streaming in: appending cards (positioned boxes, some
	/// stacking contexts) to a long scrolling list walks the paths to the
	/// change and copies every other card and the rest of the page.
	#[test]
	fn appending_to_a_long_list_walks_only_the_path_to_it() {
		let mut doc = Document::new();
		let _ = doc.add_sheet(
			"t.css",
			"body{margin:0;font:14px/18px sans-serif}
			.side{position:absolute;left:0;top:0;width:100px;bottom:0;overflow:hidden}
			.log{position:absolute;left:100px;right:0;top:0;bottom:0;overflow:auto}
			.card{position:relative;margin:4px;border-radius:6px;background:#eee}
			.card.fade{opacity:.5}
			.tools{position:absolute;right:4px;top:4px;width:10px;height:10px;z-index:1}
			.line{height:18px}",
		);
		let body = doc.body();
		let el = |doc: &mut Document, parent: NodeId, class: &str| {
			let n = doc.create(Tag::Div);
			doc.add_class(n, class);
			doc.append(parent, n);
			n
		};
		let side = el(&mut doc, body, "side");
		for i in 0..20 {
			let line = el(&mut doc, side, "line");
			doc.append_text(line, &format!("item {i}"));
		}
		let log = el(&mut doc, body, "log");
		let card = |doc: &mut Document, i: usize| {
			let c = el(doc, log, "card");
			if i.is_multiple_of(7) {
				doc.add_class(c, "fade");
			}
			if i.is_multiple_of(5) {
				el(doc, c, "tools");
			}
			for j in 0..3 {
				let line = el(doc, c, "line");
				doc.append_text(line, &format!("card {i} line {j}"));
			}
			c
		};
		for i in 0..150 {
			card(&mut doc, i);
		}
		doc.update(0.0);
		let (built, _) = cached(&doc);
		for i in 150..160 {
			let c = card(&mut doc, i);
			doc.update(f64::from(i as u32));
			let (now, [walked, copied]) = cached(&doc);
			assert_eq!(now, [built[0], now[1]], "card {i}: no rebuild");
			assert!(walked <= 8, "card {i}: walked {walked} boxes");
			assert!(copied >= 150, "card {i}: copied only {copied} parts");
			let linked = doc.paint.order.plan.borrow().indexed;
			assert!(linked <= 48, "card {i}: linked {linked} steps, not the reused ones");
			// Streaming text into it changes no decision: the order replays.
			let line = *doc.children(c).last().unwrap();
			doc.set_text(line, "streamed text");
			doc.update(f64::from(i as u32) + 0.5);
			assert_eq!(cached(&doc).0, now, "card {i}: text replays");
		}
		// Removing a card and moving another walk only their paths too.
		let cards: Vec<_> = doc.children(log).to_vec();
		doc.remove(cards[40]);
		doc.insert_before(log, cards[100], Some(cards[3]));
		doc.update(200.0);
		let (_, [walked, _]) = cached(&doc);
		assert!(walked <= 8, "walked {walked} boxes");
		doc.set_scroll(log, 0.0, 200.0);
		same_geometry_and_hits(&doc);
	}

	/// Random DOM, class, `z-index` and `position` changes to a tree of
	/// stacking contexts, positioned boxes, clips, `display: contents` and
	/// `display: none` keep the cached order equal to a fresh one, patched
	/// rather than rebuilt.
	#[test]
	fn patched_orders_match_fresh_ones() {
		/// A deterministic xorshift generator.
		struct Rng(u64);

		impl Rng {
			fn below(&mut self, n: usize) -> usize {
				self.0 ^= self.0 << 13;
				self.0 ^= self.0 >> 7;
				self.0 ^= self.0 << 17;
				(self.0 % n as u64) as usize
			}
		}

		const CLASSES: [&str; 14] = [
			"rel", "abs", "op", "turn", "slide", "clip", "scroll", "none", "contents", "flex",
			"fixed", "sticky", "cp", "tall",
		];
		const Z: [&str; 5] = ["auto", "-1", "0", "2", "5"];
		let mut doc = Document::new();
		let _ = doc.add_sheet(
			"t.css",
			"body{margin:0}
			div{min-height:6px;padding:1px}
			.rel{position:relative}
			.abs{position:absolute;left:3px;top:5px;width:40px;height:30px}
			.op{opacity:.5}
			.turn{transform:rotate(7deg)}
			.slide{transform:translate(4px,2.5px)}
			.clip{overflow:hidden;height:40px}
			.scroll{overflow:auto;height:50px}
			.none{display:none}
			.contents{display:contents}
			.flex{display:flex}
			.fixed{position:fixed;right:2px;bottom:2px;width:20px;height:20px}
			.sticky{position:sticky;top:0}
			.cp{clip-path:inset(2px round 3px)}
			.tall{height:120px}",
		);
		let body = doc.body();
		let mut nodes = vec![body];
		let mut rng = Rng(0x2545_f491_4f6c_dd1d);
		let add = |doc: &mut Document, nodes: &mut Vec<NodeId>, rng: &mut Rng| {
			let parent = nodes[rng.below(nodes.len())];
			let n = doc.create(Tag::Div);
			for _ in 0..rng.below(3) {
				doc.add_class(n, CLASSES[rng.below(CLASSES.len())]);
			}
			let siblings = doc.children(parent);
			let before = (!siblings.is_empty() && rng.below(2) == 0)
				.then(|| siblings[rng.below(siblings.len())]);
			doc.insert_before(parent, n, before);
			if rng.below(3) == 0 {
				doc.append_text(n, "text");
			}
			nodes.push(n);
		};
		for _ in 0..60 {
			add(&mut doc, &mut nodes, &mut rng);
		}
		doc.update(0.0);
		let (start, _) = cached(&doc);
		for step in 0..600 {
			nodes.retain(|&n| doc.contains(n));
			let pick = |rng: &mut Rng| nodes[1 + rng.below(nodes.len() - 1)];
			match rng.below(7) {
				0 | 1 => add(&mut doc, &mut nodes, &mut rng),
				2 if nodes.len() > 20 => doc.remove(pick(&mut rng)),
				3 => {
					let (n, to) = (pick(&mut rng), nodes[rng.below(nodes.len())]);
					if !doc.inclusive_ancestors(to).any(|a| a == n) {
						doc.append(to, n);
					}
				},
				4 => {
					let n = pick(&mut rng);
					let class = CLASSES[rng.below(CLASSES.len())];
					let on = !doc.has_class(n, class);
					doc.toggle_class(n, class, on);
				},
				5 => {
					doc.style(pick(&mut rng))
						.text(P::ZIndex, Z[rng.below(Z.len())]);
				},
				_ => {
					let scrollers: Vec<_> = nodes
						.iter()
						.copied()
						.filter(|&n| doc.has_class(n, "scroll"))
						.collect();
					if let Some(&s) = scrollers.get(rng.below(scrollers.len().max(1))) {
						doc.set_scroll(s, 0.0, rng.below(80) as f32);
					}
				},
			}
			doc.update(f64::from(step));
			cached(&doc);
		}
		let (end, _) = cached(&doc);
		assert!(end[0] - start[0] <= 10, "rebuilt {} times", end[0] - start[0]);
		assert!(end[1] - start[1] >= 300, "patched only {} times", end[1] - start[1]);
	}

	/// Elements joining, leaving and restacking where no walk goes (below
	/// `display: none`, in a detached tree) leave the order standing: the
	/// patch walks nothing and the items keep their name. Shown again, what
	/// joined meanwhile is ordered.
	#[test]
	#[expect(
		clippy::literal_string_with_formatting_args,
		reason = "CSS braces, not format arguments"
	)]
	fn changes_out_of_the_walks_reach_walk_nothing() {
		let mut doc = Document::new();
		let _ = doc.add_sheet(
			"t.css",
			"body{margin:0}
			.box{height:20px}
			.gone{display:none}
			.top{position:relative;z-index:1;height:10px}",
		);
		let el = |doc: &mut Document, parent: NodeId, class: &str| {
			let n = doc.create(Tag::Div);
			doc.add_class(n, class);
			doc.append(parent, n);
			n
		};
		let body = doc.body();
		let shown = el(&mut doc, body, "box");
		for _ in 0..3 {
			el(&mut doc, shown, "box");
		}
		let gone = el(&mut doc, body, "gone");
		let inner = el(&mut doc, gone, "box");
		doc.update(0.0);
		let (start, _) = cached(&doc);
		let items_id = doc.paint.order.plan.borrow().items_id;
		let stands = |doc: &Document, what: &str| {
			let (now, visits) = cached(doc);
			assert_eq!(now[0], start[0], "{what}: no rebuild");
			assert_eq!(visits, [0, 0], "{what}: nothing walked");
			assert_eq!(doc.paint.order.plan.borrow().items_id, items_id, "{what}: the same items");
		};

		let late = el(&mut doc, inner, "top");
		doc.update(1.0);
		stands(&doc, "joined below display: none");
		doc.style(late).set(P::ZIndex, 5);
		doc.update(2.0);
		stands(&doc, "restacked below display: none");
		doc.remove(late);
		doc.update(3.0);
		stands(&doc, "left below display: none");
		let late = el(&mut doc, inner, "top");
		let loose = doc.create(Tag::Div);
		let leaf = doc.create(Tag::Div);
		doc.append(loose, leaf);
		doc.update(4.0);
		stands(&doc, "joined a detached tree");

		doc.remove_class(gone, "gone");
		doc.update(5.0);
		let (now, [walked, _]) = cached(&doc);
		assert_eq!(now[0], start[0], "shown: no rebuild");
		assert!(walked >= 3, "shown: walked {walked} boxes");
		let order = boxes(&doc.paint.order.plan.borrow());
		let at = |n: NodeId| order.iter().position(|&o| o == n).unwrap();
		assert!(at(shown) < at(inner) && at(inner) < at(late), "{order:?}");
	}

	/// [`Plan::refresh`] leaves the order a fresh build leaves, whatever
	/// changed since the last walk and with layout pending too, but counts
	/// as shifted only the boxes that moved; an empty plan is built.
	#[test]
	#[expect(
		clippy::literal_string_with_formatting_args,
		reason = "CSS braces, not format arguments"
	)]
	fn refresh_orders_like_a_build_and_shifts_only_moved_boxes() {
		/// Asserts `plan` paints like an order built afresh for `doc`.
		fn fresh(doc: &Document, plan: &Plan, what: &str) {
			let mut fresh = Plan::default();
			fresh.build(doc);
			assert!(plan.same(&fresh), "{what}: the refreshed order differs from a fresh one");
		}

		let mut doc = Document::new();
		let _ = doc.add_sheet(
			"t.css",
			"body{margin:0}
			.keep{height:10px}
			.clip{overflow:hidden}
			.op{opacity:.5}
			.turn{transform:rotate(5deg)}
			.abs{position:absolute;left:5px;top:300px;width:20px;height:20px}",
		);
		let el = |doc: &mut Document, parent: NodeId, class: &str| {
			let n = doc.create(Tag::Div);
			doc.add_class(n, class);
			doc.append(parent, n);
			n
		};
		let body = doc.body();
		let mut keeps = Vec::new();
		for class in ["keep", "keep clip", "keep op", "keep turn", "keep"] {
			let keep = doc.create(Tag::Div);
			for c in class.split(' ') {
				doc.add_class(keep, c);
			}
			doc.append(body, keep);
			el(&mut doc, keep, "keep");
			keeps.push(keep);
		}
		let mover = el(&mut doc, body, "abs");
		doc.flush();
		let mut plan = Plan::default();
		plan.build(&doc);
		assert!(!plan.take_shifted(|_| {}), "built afresh: every box may have moved");
		let shifted = |plan: &mut Plan, what: &str| {
			let mut shifted = Vec::new();
			assert!(plan.take_shifted(|n| shifted.push(n)), "{what}: nothing was built afresh");
			shifted
		};

		// Nothing changed: the same order under a new name, no box shifted.
		let items_id = plan.items_id;
		plan.refresh(&doc);
		fresh(&doc, &plan, "unchanged");
		assert_ne!(plan.items_id, items_id, "a walk renews the items' name");
		assert!(shifted(&mut plan, "unchanged").is_empty(), "no box moved");

		// Boxes joined, left, restacked and moved, none of it noted.
		doc.style(mover).set(P::Left, 50.0);
		let child = doc.children(keeps[0])[0];
		doc.remove(child);
		el(&mut doc, keeps[4], "abs");
		doc.add_class(keeps[0], "op");
		doc.remove_class(keeps[2], "op");
		doc.flush();
		plan.refresh(&doc);
		fresh(&doc, &plan, "changed");
		let moved = shifted(&mut plan, "changed");
		assert!(moved.contains(&mover), "the moved box shifted");
		assert!(keeps.iter().all(|k| !moved.contains(k)), "a box that stayed shifted: {moved:?}");

		// Pending layout: the order of the layout as it stands, as a build's.
		doc.style(mover).set(P::Left, 80.0);
		doc.append(keeps[1], keeps[3]);
		el(&mut doc, body, "keep");
		plan.refresh(&doc);
		fresh(&doc, &plan, "pending layout");
		doc.flush();
		plan.refresh(&doc);
		fresh(&doc, &plan, "flushed");
		assert!(shifted(&mut plan, "flushed").contains(&mover));

		// An empty plan has nothing to walk in place.
		let mut empty = Plan::default();
		empty.refresh(&doc);
		fresh(&doc, &empty, "empty");
		assert!(!empty.take_shifted(|_| {}), "built afresh");
	}

	/// A patch never rebuilds: past the child list changes it takes one by
	/// one it walks everything again in place, and it sheds the entries of
	/// boxes that came and went by walking into emptied arenas. Either way
	/// the order equals a fresh one and only boxes that moved count as
	/// shifted.
	#[test]
	#[expect(
		clippy::literal_string_with_formatting_args,
		reason = "CSS braces, not format arguments"
	)]
	fn patches_past_their_limits_leave_unmoved_boxes_unshifted() {
		/// Adds `count` boxes to `pool` and patches `plan`, then removes them
		/// and patches again; `kept` are the nodes that stay.
		fn churn(doc: &mut Document, plan: &mut Plan, kept: &[NodeId], pool: NodeId, count: usize) {
			let added: Vec<NodeId> = (0..count)
				.map(|_| {
					let n = doc.create(Tag::Div);
					doc.append(pool, n);
					plan.joined(pool, n);
					n
				})
				.collect();
			doc.flush();
			let mut changed = kept.to_vec();
			changed.extend(&added);
			plan.patch(doc, &changed);
			for &n in &added {
				doc.remove(n);
				plan.left(pool, n);
			}
			doc.flush();
			plan.patch(doc, kept);
			let mut fresh = Plan::default();
			fresh.build(doc);
			assert!(plan.same(&fresh), "the patched order differs from a fresh one");
		}

		let mut doc = Document::new();
		let _ = doc.add_sheet("t.css", "body{margin:0}.keep{height:10px}.pool div{height:2px}");
		let body = doc.body();
		let mut kept = vec![doc.root(), body];
		for _ in 0..20 {
			let keep = doc.create(Tag::Div);
			doc.add_class(keep, "keep");
			doc.append(body, keep);
			kept.push(keep);
		}
		let pool = doc.create(Tag::Div);
		doc.add_class(pool, "pool");
		doc.append(body, pool);
		kept.push(pool);
		doc.flush();
		let mut plan = Plan::default();
		plan.build(&doc);
		assert!(!plan.take_shifted(|_| {}), "built afresh: every box may have moved");
		let unmoved = |plan: &mut Plan, what: &str| {
			let mut shifted = Vec::new();
			assert!(plan.take_shifted(|n| shifted.push(n)), "{what}: not rebuilt");
			assert!(kept.iter().all(|k| !shifted.contains(k)), "{what}: a box that stayed shifted");
		};

		// Each round leaves the entries of 600 boxes behind.
		for _ in 0..3 {
			churn(&mut doc, &mut plan, &kept, pool, 600);
		}
		assert_eq!(plan.builds, 1);
		assert!(plan.geos.len() < 1000, "repacked: {} geometries", plan.geos.len());
		unmoved(&mut plan, "repacked");

		churn(&mut doc, &mut plan, &kept, pool, MAX_MOVES + 100);
		assert_eq!(plan.builds, 1);
		unmoved(&mut plan, "walked again in place");
	}

	/// Scrolling a long list first schedules the placement of every row: a
	/// sweep over the scheduled ones runs each once, in order, holding back
	/// (and parking) the rows outside the list with their cells; later
	/// scrolls schedule only the rows that may show. Every row that shows
	/// has the geometry of a fresh build.
	#[test]
	fn scrolling_a_long_list_sweeps_its_steps_once_each() {
		let mut doc = Document::new();
		let _ = doc.add_sheet(
			"t.css",
			"body{margin:0}
			.list{position:absolute;left:0;top:0;width:200px;height:200px;overflow:auto}
			.row{height:20px}
			.cell{height:10px;overflow:hidden}",
		);
		let el = |doc: &mut Document, parent: NodeId, class: &str| {
			let n = doc.create(Tag::Div);
			doc.add_class(n, class);
			doc.append(parent, n);
			n
		};
		let body = doc.body();
		let list = el(&mut doc, body, "list");
		for _ in 0..300 {
			let row = el(&mut doc, list, "row");
			el(&mut doc, row, "cell");
		}
		let Ok(gpu) = gfx::Gpu::new() else {
			return;
		};
		let mut renderer = gfx::Renderer::new(&gpu);
		doc.update(0.0);
		let (initial, _) = cached(&doc);
		let steps = doc.paint.order.plan.borrow().steps.len();
		for (i, top) in [333.0, 40.5, 1200.0].into_iter().enumerate() {
			// A paint takes the changed rows: their ink is current.
			doc.scene(&gpu, &mut renderer);
			doc.set_scroll(list, 0.0, top);
			doc.update(1.0 + i as f64);
			assert_eq!(cached(&doc).0, initial, "scrolling replays");
			let plan = doc.paint.order.plan.borrow();
			assert_eq!(
				plan.dependencies.sweep.is_some(),
				i == 0,
				"the first scroll schedules every row: swept; the rows it holds are parked"
			);
			assert!(plan.replayed <= 60, "scroll ran {} of {steps} steps", plan.replayed);
		}
		// The few steps reading one changed row go through the queue again.
		let row = doc.children(list)[7];
		doc.style(row).text(P::BackgroundColor, "#123");
		doc.update(9.0);
		assert_eq!(cached(&doc).0, initial);
		let plan = doc.paint.order.plan.borrow();
		assert!(plan.dependencies.sweep.is_none() && plan.replayed <= 8, "ran {}", plan.replayed);
	}

	#[test]
	fn a_decoration_only_exclude_ring_needs_no_mask_layer() {
		let mut doc = Document::new();
		let errors = doc.add_sheet(
			"t.css",
			"body{margin:0}.panel{position:relative;width:48px;height:48px}
			.panel::after{content:'';position:absolute;inset:0;padding:2px;border-radius:8px;
				background:linear-gradient(#fff,#ddd);
				mask:linear-gradient(#000 0 0) content-box exclude,linear-gradient(#000 0 0)}
			.panel.labeled::after{content:'Label'}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		let panel = doc.create(Tag::Div);
		doc.add_class(panel, "panel");
		doc.append(doc.body(), panel);
		doc.update(0.0);
		let pseudo = doc.children(panel)[0];
		let mut plan = Plan::default();
		plan.build(&doc);
		assert!(plan.push(pseudo).is_none(), "a decoration-only rim draws inline");
		doc.add_class(panel, "labeled");
		doc.update(1.0);
		plan.refresh(&doc);
		assert!(plan.push(pseudo).is_some(), "text must go through the full mask");
	}

	fn blend_tree() -> (Document, [NodeId; 3]) {
		let mut doc = Document::new();
		let errors = doc.add_sheet(
			"t.css",
			"body{margin:0}.scope{isolation:isolate}.translated{transform:translateX(1px)}
			.layered{transform:rotate(5deg)}.blend{mix-blend-mode:multiply;height:32px}
			.contents{display:contents}.hidden{display:none}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		let scope = doc.create(Tag::Div);
		let holder = doc.create(Tag::Div);
		let blend = doc.create(Tag::Div);
		doc.add_class(scope, "scope");
		doc.append(doc.body(), scope);
		doc.append(scope, holder);
		doc.append(holder, blend);
		(doc, [scope, holder, blend])
	}

	#[test]
	fn adding_and_removing_a_blend_updates_the_nearest_isolation_group() {
		let (mut doc, [scope, holder, blend]) = blend_tree();
		let mut plan = Plan::default();
		doc.update(0.0);
		plan.build(&doc);
		assert!(plan.push(scope).is_none());
		doc.add_class(blend, "blend");
		doc.update(1.0);
		plan.patch(&doc, &[blend]);
		assert!(plan.push(scope).is_some(), "a normal parent passes the blend through");
		doc.add_class(holder, "scope");
		doc.update(2.0);
		plan.patch(&doc, &[holder]);
		assert!(plan.push(holder).is_some());
		assert!(plan.push(scope).is_none(), "the inner group isolates its own blend");
		doc.remove_class(blend, "blend");
		doc.update(3.0);
		plan.patch(&doc, &[blend]);
		assert!(plan.push(holder).is_none());
	}

	#[test]
	fn a_boxless_parent_passes_blends_through_unless_hidden() {
		let (mut doc, [scope, holder, blend]) = blend_tree();
		doc.add_class(holder, "scope");
		doc.add_class(holder, "contents");
		doc.add_class(blend, "blend");
		doc.update(0.0);
		let mut plan = Plan::default();
		plan.build(&doc);
		assert!(plan.push(scope).is_some(), "display: contents has no isolating box");
		assert!(!boxes(&plan).contains(&holder));
		doc.add_class(holder, "hidden");
		doc.update(1.0);
		plan.patch(&doc, &[holder]);
		assert!(plan.push(scope).is_none());
		assert!(!boxes(&plan).contains(&blend));
		doc.remove_class(holder, "hidden");
		doc.update(2.0);
		plan.patch(&doc, &[holder]);
		assert!(plan.push(scope).is_some());
	}

	#[test]
	fn nested_blends_need_both_the_inner_and_outer_backdrops() {
		use crate::retention::Recording;

		let (mut doc, [scope, holder, blend]) = blend_tree();
		doc.add_class(holder, "blend");
		doc.add_class(blend, "blend");
		doc.set_recording(holder, Recording::Fragment);
		doc.update(0.0);
		let mut plan = Plan::default();
		plan.build(&doc);
		assert!(plan.push(scope).is_some());
		assert!(!plan.records_subtree(&doc, holder), "the inner blend needs the holder");
		doc.remove_class(blend, "blend");
		doc.update(1.0);
		plan.patch(&doc, &[blend]);
		assert!(plan.records_subtree(&doc, holder), "its own blend does not prevent recording");
		assert!(plan.push(scope).is_some(), "the holder still blends into the scope");
	}

	#[test]
	fn descendant_blend_boundary_changes_patch_the_isolating_ancestor() {
		let (mut doc, [scope, holder, blend]) = blend_tree();
		doc.add_class(holder, "translated");
		doc.add_class(blend, "blend");
		doc.update(0.0);
		let mut plan = Plan::default();
		plan.build(&doc);
		assert!(plan.push(scope).is_some(), "a folded translation does not isolate a blend");
		doc.add_class(holder, "layered");
		doc.update(1.0);
		plan.patch(&doc, &[holder]);
		assert!(plan.push(scope).is_none(), "the transformed layer now isolates the blend");
		doc.remove_class(holder, "layered");
		doc.update(2.0);
		plan.patch(&doc, &[holder]);
		assert!(plan.push(scope).is_some(), "the ancestor isolates the blend again");
	}

	#[test]
	fn isolation_paints_negative_z_children_between_background_and_content() {
		let mut doc = Document::new();
		let _ = doc.add_sheet(
			"t.css",
			"body{margin:0}
			.shell{position:relative;width:100px;height:100px;background:#123}
			.shell.iso{isolation:isolate}
			.shell::after{content:'';position:absolute;inset:-4px;z-index:-1;background:#456}
			.content{height:20px;background:#789}",
		);
		let body = doc.body();
		let shell = doc.create(Tag::Div);
		doc.add_class(shell, "shell");
		doc.append(body, shell);
		let content = doc.create(Tag::Div);
		doc.add_class(content, "content");
		doc.append(shell, content);
		doc.update(0.0);
		let after = *doc.node(shell).children.last().unwrap();
		assert!(doc.node(after).pseudo.is_some(), "::after is generated");
		let order = |doc: &Document| {
			let mut plan = Plan::default();
			plan.build(doc);
			let order = boxes(&plan);
			let at = |n: NodeId| order.iter().position(|&o| o == n).unwrap();
			(at(shell), at(after), at(content))
		};
		// Without a stacking context the ::after escapes below the shell.
		let (shell_at, after_at, _) = order(&doc);
		assert!(after_at < shell_at);
		doc.add_class(shell, "iso");
		doc.update(1.0);
		let (shell_at, after_at, content_at) = order(&doc);
		assert!(shell_at < after_at && after_at < content_at, "{shell_at} {after_at} {content_at}");
	}
}
