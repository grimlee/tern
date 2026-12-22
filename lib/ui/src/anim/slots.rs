//! Animated value slots: a running animation of only `opacity` or transforms
//! updates the renderer's slot for its layer instead of restyling, laying
//! out and re-emitting the document ([`crate::paint`] keeps the recorded
//! scene, [`gfx::Renderer::set_slot`] composites the new value).
//!
//! A node holds a slot only while it is queued in [`super::AnimState`]'s
//! running list and [`qualifies`]. While it does, the paint order treats it
//! as a stacking context with a layer of its own (a transform slot also has
//! a space), whatever the animated values are, so a tick never changes the
//! order's structure. A tick replaces the node's computed style with the
//! value a restyle would compute ([`crate::style::slot_restyle`]) and marks
//! nothing dirty; the paint stage pushes the values to the renderer.
use std::rc::Rc;

use smallvec::SmallVec;
use stencil_hash::HashMap;
use stencil_math::Vec2;

use super::{Refresh, effect::Kind};
use crate::{
	ComputedStyle, Dirty, Document, NodeId,
	css::{self, Keyword, Property, TimingFunction, Unit, Value},
	gfx, layout, paint, style,
};

/// Which of a slot's values an animation drives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Drives {
	/// `opacity`.
	pub(crate) opacity:   bool,
	/// `transform`, `translate`, `rotate` or `scale`.
	pub(crate) transform: bool,
}

/// One node's slot.
pub struct ValueSlot {
	/// The renderer's slot.
	pub(crate) id:        gfx::SlotId,
	/// What the animations drive.
	pub(crate) drives:    Drives,
	/// The value last given to the renderer.
	pub(crate) pushed:    Option<gfx::SlotValue>,
	/// Where the node's ink may move without a full emit: the ink of its ink
	/// parent at the last full emit ([`paint::slot_contained`]).
	pub(crate) allowance: Option<gfx::Rect>,
	/// Inputs that made this node eligible for its slot.
	eligibility:          SlotKey,
	/// Layout pass and sampled transform in the node's border-box space.
	transform:            Option<(u64, Option<stencil_math::Mat4>)>,
	/// Motion class with a whole-run containment proof.
	motion:               Option<Envelope>,
	/// The last attempted proof against the exact emitted allowance.
	proof:                Option<Proof>,
}

/// The document's value slots.
#[derive(Default)]
pub struct ValueSlots {
	/// Slot per animated node.
	slots:               HashMap<NodeId, ValueSlot>,
	/// Slots released since the last push: the renderer forgets them.
	pub(crate) released: Vec<gfx::SlotId>,
	/// Some slot's value may differ from the renderer's.
	pub(crate) dirty:    bool,
	/// Reference renders: no node qualifies.
	#[cfg(test)]
	pub(crate) off:      bool,
	/// Ticks that fell back to measuring the current transformed ink.
	#[cfg(test)]
	containment_checks:  usize,
}

impl ValueSlots {
	/// `node`'s slot.
	pub(crate) fn get(&self, node: NodeId) -> Option<&ValueSlot> {
		self.slots.get(&node)
	}

	/// The held transform when it was sampled for the current layout.
	#[expect(
		clippy::option_option,
		reason = "`None`: not sampled for this pass; `Some(None)`: sampled as no transform"
	)]
	pub(crate) fn transform(&self, node: NodeId, pass: u64) -> Option<Option<stencil_math::Mat4>> {
		let (at, transform) = self.get(node)?.transform?;
		(at == pass).then_some(transform)
	}

	/// A restyle published new base or animated values outside the slot tick.
	pub(crate) fn invalidate_transform(&mut self, node: NodeId) {
		if let Some(slot) = self.slots.get_mut(&node) {
			slot.transform = None;
			slot.proof = None;
		}
	}

	/// Every slot.
	pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = (NodeId, &mut ValueSlot)> {
		self.slots.iter_mut().map(|(&node, slot)| (node, slot))
	}

	/// The nodes whose slots drive a transform.
	pub(crate) fn transformed(&self) -> impl Iterator<Item = NodeId> + '_ {
		self
			.slots
			.iter()
			.filter(|(_, slot)| slot.drives.transform)
			.map(|(&node, _)| node)
	}

	/// Records where `node`'s ink may move before the next full emit.
	pub(crate) fn allow(&mut self, node: NodeId, allowance: Option<gfx::Rect>) {
		if let Some(slot) = self.slots.get_mut(&node) {
			slot.allowance = allowance;
			slot.proof = None;
		}
	}

	/// Whether no node holds a slot.
	pub(crate) fn is_empty(&self) -> bool {
		self.slots.is_empty()
	}

	/// Whether `node` holds a slot: its layer stays whatever its values are.
	pub(crate) fn forces_layer(&self, node: NodeId) -> bool {
		!self.slots.is_empty() && self.slots.contains_key(&node)
	}

	/// Whether `node`'s slot drives its transform: it keeps a space.
	pub(crate) fn forces_space(&self, node: NodeId) -> bool {
		!self.slots.is_empty() && self.slots.get(&node).is_some_and(|s| s.drives.transform)
	}

	/// Gives `node` a slot of its own.
	fn create(
		&mut self,
		node: NodeId,
		drives: Drives,
		eligibility: SlotKey,
		motion: Option<Envelope>,
	) {
		self.slots.insert(node, ValueSlot {
			id: gfx::SlotId::next(),
			drives,
			pushed: None,
			allowance: None,
			eligibility,
			transform: None,
			motion,
			proof: None,
		});
		self.dirty = true;
	}

	/// Takes `node`'s slot away; the renderer forgets it at the next push.
	pub(crate) fn release(&mut self, node: NodeId) {
		if !self.slots.is_empty()
			&& let Some(slot) = self.slots.remove(&node)
		{
			self.released.push(slot.id);
		}
	}

	/// [`Self::release`] for a freed node.
	pub(crate) fn forget(&mut self, node: NodeId) {
		self.release(node);
	}

	/// Whether the paint stage has something to push.
	pub(crate) const fn pending(&self) -> bool {
		self.dirty || !self.released.is_empty()
	}
}

/// The properties a slot animates, by what they drive.
const OPACITY: [Property; 1] = [Property::Opacity];
/// The transform longhands.
const TRANSFORMS: [Property; 4] =
	[Property::Transform, Property::Translate, Property::Rotate, Property::Scale];
/// All longhands that can use renderer slots.
const SLOT_PROPERTIES: [Property; 5] =
	[Property::Opacity, Property::Transform, Property::Translate, Property::Rotate, Property::Scale];

/// The primitives whose interpolated image is bounded by their keyframes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Primitive {
	Turn,
	Scale,
	Translate,
}

/// A fixed-center rotation/shrink or the hull of a translation track.
#[derive(Clone, Copy)]
enum Envelope {
	Disc,
	Translation { min: Vec2, max: Vec2 },
}

/// Successful or failed containment, cached until the layout or ink changes.
struct Proof {
	layout: u64,
	ink:    u64,
	bounds: Option<gfx::Rect>,
	hit:    bool,
}

impl Envelope {
	/// Recognizes one independent, nonovershooting transform track. Other
	/// compositions still use the exact per-tick containment check.
	fn of(doc: &Document, node: NodeId) -> Option<Self> {
		let n = doc.node(node);
		let base = &n.style.base;
		if base.zoom() != 1.0
			|| matches!(base.keyword(Property::Position), Some(Keyword::Sticky | Keyword::Fixed))
		{
			return None;
		}
		let mut tracks = n
			.anim
			.effects()
			.iter()
			.flat_map(|e| e.tracks.iter().map(move |t| (e.timing.easing, t)))
			.filter(|(_, t)| TRANSFORMS.contains(&t.property));
		let (easing, track) = tracks.next()?;
		if tracks.next().is_some()
			|| !bounded_easing(easing)
			|| TRANSFORMS
				.iter()
				.any(|&p| p != track.property && !none_transform(base.get(p)))
		{
			return None;
		}
		let cx = base.length_context(0.0);
		let (w, h) = (n.layout.width, n.layout.height);
		let mut kind = None;
		// The base (including no transform) can hold between active intervals.
		let mut min = Vec2::ZERO;
		let mut max = Vec2::ZERO;
		let values = std::iter::once(base.get(track.property))
			.chain(track.frames.iter().filter_map(|f| f.value.as_ref()));
		for value in values {
			if none_transform(value) {
				continue;
			}
			let Value::Transforms(list) = value else {
				return None;
			};
			let ty = if list.as_rotate_z().is_some_and(|angle| angle.abs() < 1e6) {
				Primitive::Turn
			} else if list
				.as_scale()
				.is_some_and(|s| s.z == 1.0 && s.x.abs() <= 1.0 && s.y.abs() <= 1.0)
			{
				Primitive::Scale
			} else if let Some(([Unit::Px | Unit::Percent, Unit::Px | Unit::Percent, _], p)) =
				list.as_translation()
				&& p.z == 0.0
				&& p.x.abs() < 1e6
				&& p.y.abs() < 1e6
			{
				let m = css::transform_matrix(list, &cx, w, h);
				let v = Vec2::new(m.w_axis.x, m.w_axis.y);
				if !v.is_finite() {
					return None;
				}
				min = min.min(v);
				max = max.max(v);
				Primitive::Translate
			} else {
				return None;
			};
			if kind.replace(ty).is_some_and(|old| old != ty) {
				return None;
			}
		}
		if track.frames.iter().any(|f| !bounded_easing(f.easing)) {
			return None;
		}
		match kind? {
			Primitive::Turn | Primitive::Scale => Some(Self::Disc),
			Primitive::Translate => Some(Self::Translation { min, max }),
		}
	}

	/// Proves all sampled ink stays in the exact allowance from the last
	/// scene emission, which may be smaller than the ink parent's extent.
	fn prove(self, doc: &Document, node: NodeId, allowance: gfx::Rect) -> Option<gfx::Rect> {
		let n = doc.node(node);
		let parent = layout::layout_parent(doc, node)?;
		if doc.ancestors(node).find(|&p| doc.node(p).layout.has_box) != Some(parent)
			|| crate::extension::affects_subtree(doc, node)
			|| doc
				.anim
				.value_slots
				.transformed()
				.any(|c| c != node && doc.ancestors(c).any(|p| p == node))
		{
			return None;
		}
		let scroll = doc.node(parent).painted_scroll(doc.scale);
		let at = [n.layout.x - scroll[0], n.layout.y - scroll[1]];
		let ink = paint::emit::ink(doc, node);
		let bounds = match self {
			Self::Disc => {
				let o = paint::geometry::box_transform_origin(n, &n.style.computed);
				let x = (ink.x - o.x).abs().max((ink.right() - o.x).abs());
				let y = (ink.y - o.y).abs().max((ink.bottom() - o.y).abs());
				let r = x.hypot(y);
				let center = Vec2::from(at) + o;
				gfx::Rect::from_origin_size(center - Vec2::splat(r), gfx::Size::new(2.0 * r, 2.0 * r))
			},
			Self::Translation { min, max } => {
				let at = Vec2::from(at);
				(ink + at + min).union(&(ink + at + max))
			},
		};
		// A finite margin covers floating-point interpolation and projection
		// at ordinary CSS coordinates; huge coordinates retain the fallback.
		let edge = bounds
			.right()
			.abs()
			.max(bounds.bottom().abs())
			.max(bounds.x.abs())
			.max(bounds.y.abs());
		let bounds = bounds.outset(1.0 / 64.0 + edge * 16.0 * f32::EPSILON);
		(edge < 1e6
			&& bounds.x >= allowance.x
			&& bounds.y >= allowance.y
			&& bounds.right() <= allowance.right()
			&& bounds.bottom() <= allowance.bottom())
		.then_some(bounds)
	}
}

const fn none_transform(value: &Value) -> bool {
	matches!(value, Value::Keyword(Keyword::None))
		|| matches!(value, Value::Transforms(list) if list.is_empty())
}

fn bounded_easing(easing: TimingFunction) -> bool {
	match easing {
		TimingFunction::Linear | TimingFunction::Steps(..) => true,
		TimingFunction::CubicBezier(_, a, _, b) => {
			(0.0..=1.0).contains(&a) && (0.0..=1.0).contains(&b)
		},
		TimingFunction::Spring { .. } => false,
	}
}

/// Inputs to the transform policy other than the current interpolated value.
struct SlotKey {
	base:        Rc<ComputedStyle>,
	effects:     SmallVec<[u64; 4]>,
	tracks:      u64,
	box_size:    gfx::Size,
	parent:      Option<NodeId>,
	environment: u64,
	layout:      u64,
}

impl SlotKey {
	fn of(doc: &Document, node: NodeId) -> Self {
		let n = doc.node(node);
		let parent = layout::layout_parent(doc, node);
		Self {
			base: Rc::clone(&n.style.base),
			effects: n.anim.effects().iter().map(|effect| effect.id).collect(),
			tracks: n.anim.tracks_epoch,
			box_size: doc.box_size(node),
			parent,
			environment: doc.paint.slot_environment_epoch,
			layout: doc.layout.pass(),
		}
	}

	fn holds(&self, doc: &Document, node: NodeId) -> bool {
		let n = doc.node(node);
		let parent = layout::layout_parent(doc, node);
		!doc.needs_flush()
			&& n.layout.has_box
			&& n.tracked == 0
			&& Rc::ptr_eq(&self.base, &n.style.base)
			&& self.box_size == doc.box_size(node)
			&& self.parent == parent
			&& !slot_disabled(doc)
			&& !style::slot_inherited(doc, &SLOT_PROPERTIES)
			&& crate::extension::Extensions::painting(&n.style.computed) == 0
			&& crate::extension::Extensions::transforming(&n.style.computed) == 0
			&& self.environment == doc.paint.slot_environment_epoch
			&& self.layout == doc.layout.pass()
			&& self.tracks == n.anim.tracks_epoch
			&& self
				.effects
				.iter()
				.copied()
				.eq(n.anim.effects().iter().map(|effect| effect.id))
	}
}

const fn slot_disabled(doc: &Document) -> bool {
	#[cfg(test)]
	{
		doc.anim.value_slots.off
	}
	#[cfg(not(test))]
	{
		let _ = doc;
		false
	}
}

/// Which values a slot of `node` would drive, when it may hold one.
pub fn qualifies(doc: &Document, node: NodeId) -> Option<Drives> {
	if slot_disabled(doc) || style::slot_inherited(doc, &SLOT_PROPERTIES) {
		return None;
	}
	let n = doc.nodes.get(node)?;
	if n.tag().is_none()
		|| !n.layout.has_box
		|| n.tracked != 0
		|| node == doc.root()
		|| node == doc.body()
		|| doc.is_svg_content(node)
	{
		return None;
	}
	let style = &n.style.computed;
	if crate::extension::Extensions::painting(style) != 0
		|| crate::extension::Extensions::transforming(style) != 0
	{
		return None;
	}
	let mut drives = Drives::default();
	for effect in n.anim.effects() {
		for track in &effect.tracks {
			if OPACITY.contains(&track.property) {
				drives.opacity = true;
			} else if TRANSFORMS.contains(&track.property) {
				drives.transform = true;
			} else {
				return None;
			}
		}
		// A transition names its property even before it has a track.
		if let Kind::Transition { property, .. } = &effect.kind
			&& !OPACITY.contains(property)
			&& !TRANSFORMS.contains(property)
		{
			return None;
		}
	}
	if drives == Drives::default() {
		return None;
	}
	if drives.transform && !transform_slot_ok(doc, node) {
		return None;
	}
	Some(drives)
}

/// Whether a transform animation of `node` may run in a slot: no perspective
/// above it and no value that magnifies (its layer would raster again at
/// every scale). The containment check on each tick also guards any
/// enclosing recording window ([`crate::paint::slot_contained`]).
fn transform_slot_ok(doc: &Document, node: NodeId) -> bool {
	let n = &doc.nodes[node];
	if let Some(parent) = crate::layout::layout_parent(doc, node) {
		let p = &doc.nodes[parent];
		if paint::geometry::perspective(&p.style.computed, p.layout.width, p.layout.height).is_some()
		{
			return false;
		}
	}
	// The root's own slot would put it in a layer and replace its window
	// with a recording of the whole box. Descendant slots keep the window.
	if doc.paint.windowed(node) {
		return false;
	}
	let (w, h) = (n.layout.width, n.layout.height);
	let base = &n.style.base;
	let cx = base.length_context(0.0);
	let rect = gfx::Rect::new(0.0, 0.0, w, h);
	let fine = |value: &Value| match value {
		Value::Transforms(list) if !list.is_empty() => {
			let m = css::transform_matrix(list, &cx, w, h);
			gfx::transform_scale(&m, &rect) <= 1.0 + 1e-3
		},
		_ => true,
	};
	TRANSFORMS.iter().all(|&p| {
		fine(base.get(p))
			&& n
				.anim
				.effects()
				.iter()
				.flat_map(|e| &e.tracks)
				.filter(|t| t.property == p)
				.all(|t| t.frames.iter().all(|f| f.value.as_ref().is_none_or(fine)))
	})
}

/// Applies the result of refreshing a running `node`: a slot tick, a slot
/// change, or the restyle path of [`Document::mark_animated`].
pub(super) fn refreshed(doc: &mut Document, node: NodeId, result: Refresh) {
	if result.running
		&& let Some(slot) = doc.anim.value_slots.get(node)
		&& slot.eligibility.holds(doc, node)
	{
		if result.changed {
			slot_tick(doc, node, slot.drives);
		}
		return;
	}
	let held = doc.anim.value_slots.get(node).map(|s| s.drives);
	let want = if result.running {
		qualifies(doc, node)
	} else {
		None
	};
	match (held, want) {
		(None, None) => {
			if result.changed && !style::repaint_overlay(doc, node) {
				doc.mark_animated(node);
			}
		},
		(Some(held), Some(want)) if held == want => {
			let eligibility = SlotKey::of(doc, node);
			let motion = want.transform.then(|| Envelope::of(doc, node)).flatten();
			let slot = doc
				.anim
				.value_slots
				.slots
				.get_mut(&node)
				.expect("held slot");
			slot.eligibility = eligibility;
			slot.motion = motion;
			slot.proof = None;
			slot_tick(doc, node, want);
		},
		(held, Some(want)) => {
			if held.is_some() {
				doc.anim.value_slots.release(node);
			}
			let eligibility = SlotKey::of(doc, node);
			let motion = want.transform.then(|| Envelope::of(doc, node)).flatten();
			doc.anim.value_slots.create(node, want, eligibility, motion);
			reorder(doc, node);
			slot_tick(doc, node, want);
		},
		(Some(_), None) => {
			doc.anim.value_slots.release(node);
			reorder(doc, node);
			doc.mark_animated(node);
		},
	}
}

/// Makes the paint order and the recordings holding `node` see that it gained
/// or lost its slot (the same flags [`Document::set_recording`] raises).
fn reorder(doc: &mut Document, node: NodeId) {
	doc.changed(node);
	doc.flag_paint(node, Dirty::PAINT | Dirty::CONTENT);
	doc.input.moved(node);
}

/// Publishes a slot's sampled value, flagging paint only when transformed
/// ink escapes the allowance measured by the last emit.
fn slot_tick(doc: &mut Document, node: NodeId, drives: Drives) {
	let layer = |doc: &Document| {
		let style = &doc.node(node).style.computed;
		matches!(style.keyword(Property::Position), Some(Keyword::Absolute | Keyword::Fixed))
			|| paint::geometry::has_transform(style)
	};
	let old_layer = drives.transform && layer(doc);
	let proof = if drives.transform {
		proved_ink(doc, node)
	} else {
		None
	};
	let tracks_hover = drives.transform && doc.input.tracks_hover();
	let envelope = if tracks_hover {
		proof.filter(|(_, hit)| *hit).and_then(|(bounds, _)| {
			let parent = layout::layout_parent(doc, node)?;
			paint::map_hover_bounds(doc, parent, &bounds)
		})
	} else {
		None
	};
	let old_hit = if tracks_hover && envelope.is_none() {
		paint::hover_bounds(doc, node)
	} else {
		None
	};
	paint::retick_slot_style(doc, node);
	if drives.transform {
		let n = doc.node(node);
		let transforms = crate::extension::Extensions::transforming(&n.style.computed);
		let pass = doc.layout.pass();
		let value = (transforms == 0).then(|| {
			let style = &n.style.computed;
			(pass, paint::geometry::transform(style, || paint::geometry::transform_box(n, style)))
		});
		let slot = doc
			.anim
			.value_slots
			.slots
			.get_mut(&node)
			.expect("live slot");
		slot.transform = value;
		if transforms != 0 {
			slot.proof = None;
		}
		paint::slot_moved(doc, node);
		let bounds = envelope.or_else(|| {
			let old = old_hit?;
			Some(old.union(&paint::hover_bounds(doc, node)?))
		});
		doc.input
			.moved_within(node, if transforms == 0 { bounds } else { None });
		if old_layer != layer(doc) {
			doc.changed(node);
		}
		if proof.is_none() || transforms != 0 {
			#[cfg(test)]
			{
				doc.anim.value_slots.containment_checks += 1;
			}
			if !paint::slot_contained(doc, node) {
				doc.flag_paint(node, Dirty::PAINT | Dirty::CONTENT);
			}
		}
	}
	doc.anim.value_slots.dirty = true;
}

/// The proven motion envelope (and whether it also bounds hit testing).
fn proved_ink(doc: &mut Document, node: NodeId) -> Option<(gfx::Rect, bool)> {
	let slot = doc.anim.value_slots.get(node)?;
	let (motion, allowance) = slot.motion.zip(slot.allowance)?;
	let layout = doc.layout.pass();
	let ink = doc.paint.slot_ink_epoch;
	if let Some(proof) = &slot.proof
		&& proof.layout == layout
		&& (proof.ink == ink || proof.bounds.is_none())
	{
		return proof.bounds.map(|bounds| (bounds, proof.hit));
	}
	let bounds = motion.prove(doc, node, allowance);
	let hit = bounds.is_some() && paint::hit_ink_covers_subtree(doc, node);
	doc.anim.value_slots.slots.get_mut(&node)?.proof = Some(Proof { layout, ink, bounds, hit });
	bounds.map(|bounds| (bounds, hit))
}

/// Releases the slots of nodes that no longer run (hidden, disconnected or
/// paused ones never reach [`refreshed`] again), re-listing them for the
/// order.
pub(super) fn sweep(doc: &mut Document) {
	if doc.anim.value_slots.is_empty() {
		return;
	}
	let gone: SmallVec<[NodeId; 8]> = doc
		.anim
		.value_slots
		.slots
		.keys()
		.copied()
		.filter(|&node| doc.nodes.get(node).is_none_or(|n| !n.anim.queued))
		.collect();
	for node in gone {
		doc.anim.value_slots.release(node);
		if doc.nodes.get(node).is_some() {
			reorder(doc, node);
			doc.mark_animated(node);
		}
	}
}

#[cfg(test)]
mod tests {
	use std::rc::Rc;

	use crate::{
		Document, NodeId, Tag,
		anim::{Keyframe, timing::Timing},
		css::Property as P,
	};

	/// A bordered box pulsing its opacity, with a text child.
	const SHEET: &str = "body{margin:0}
		.box{position:absolute;left:10px;top:10px;width:40px;height:40px;border:2px solid #013;
			background:#03f;animation:p 1000ms linear infinite}
		@keyframes p{from{opacity:.2}to{opacity:.9}}";

	/// A document of `sheet` holding one `.box` with the text "x" below
	/// `body`, laid out.
	fn page(sheet: &str) -> (Document, NodeId) {
		let mut doc = Document::new();
		let errors = doc.add_sheet("t.css", sheet);
		assert!(errors.is_empty(), "{errors:?}");
		doc.set_viewport(300.0, 200.0, 1.0);
		let node = doc.create(Tag::Div);
		doc.add_class(node, "box");
		doc.append_text(node, "x");
		let body = doc.body();
		doc.append(body, node);
		(doc, node)
	}

	/// The node's computed opacity.
	fn opacity(doc: &Document, node: NodeId) -> f32 {
		doc.node(node)
			.style
			.computed
			.number(P::Opacity)
			.unwrap_or(1.0)
	}

	/// Whether `node` holds a slot.
	fn slotted(doc: &Document, node: NodeId) -> bool {
		doc.anim.value_slots.get(node).is_some()
	}

	/// A running opacity animation updates the computed style of its node
	/// and the text below it without a restyle or layout.
	#[test]
	fn opacity_ticks_skip_the_style_stage() {
		let (mut doc, node) = page(SHEET);
		doc.update(0.0);
		doc.update(16.0);
		assert!(slotted(&doc, node), "the pulse runs in a slot");
		doc.take_flush_times();
		for t in [32.0, 48.0, 400.0] {
			doc.update(t);
			assert_eq!(doc.take_flush_times().flushes, 0, "t={t}");
			assert!(!doc.styles.dirty);
			let want = 0.2 + 0.7 * (t as f32) / 1000.0;
			assert!((opacity(&doc, node) - want).abs() < 0.02, "t={t}: {}", opacity(&doc, node));
			assert!(doc.needs_paint(), "t={t}");
			let text = doc.children(node)[0];
			assert!(
				Rc::ptr_eq(&doc.node(text).style.computed, &doc.node(node).style.computed),
				"the text shares the element's style"
			);
		}
	}

	/// Non-inherited paint values are published without walking styles.
	#[test]
	fn background_position_ticks_skip_the_style_stage() {
		let (mut doc, node) = page(
			"body{margin:0}
			.box{width:40px;height:40px;animation:p 1000ms linear infinite}
			@keyframes p{from{background-position:0px 0px}to{background-position:20px 0px}}",
		);
		doc.update(0.0);
		let before = doc
			.node(node)
			.style
			.computed
			.get(P::BackgroundPosition)
			.clone();
		let generation = doc.generation();
		doc.take_flush_times();
		doc.update(100.0);
		let counts = doc.take_flush_times();
		assert_eq!((counts.restyled, counts.laid_out, counts.flushes), (0, 0, 0));
		assert!(!slotted(&doc, node), "the background does not have a renderer slot");
		assert_ne!(doc.node(node).style.computed.get(P::BackgroundPosition), &before);
		assert!(doc.generation() > generation, "the normal paint generation still advances");
	}

	/// A visible animated descendant does not rescan an unrelated hidden pane.
	#[test]
	fn deferred_parking_skips_unchanged_candidate_lists() {
		let (mut doc, _) = page(
			".box{animation:p 1s linear infinite}
			.hidden{display:none}
			@keyframes p{from{color:red}to{color:blue}}",
		);
		let pane = doc.create(Tag::Div);
		doc.add_class(pane, "hidden");
		doc.append(doc.body(), pane);
		doc.set_retention(pane, crate::Retention {
			styling: crate::retention::Styling::Deferred,
			..crate::Retention::NONE
		});
		doc.update(0.0);
		let scans = doc.anim.hide_scans;
		assert!(scans > 0, "the initial hidden boundary was considered");
		for t in [100.0, 200.0, 300.0] {
			doc.update(t);
			assert!(doc.take_flush_times().flushes > 0, "inherited color still restyles");
			assert_eq!(doc.anim.hide_scans, scans);
		}
	}

	/// Inherited values still need to reach the descendants.
	#[test]
	fn effects_on_inherited_properties_restyle() {
		let (mut doc, node) = page(
			"body{margin:0}
			.box{position:absolute;left:10px;top:10px;width:40px;height:40px;
				animation:p 1000ms linear infinite}
			@keyframes p{from{color:#f00}to{color:#00f}}",
		);
		doc.update(0.0);
		doc.update(16.0);
		assert!(!slotted(&doc, node));
		doc.take_flush_times();
		for t in [32.0, 48.0] {
			doc.update(t);
			assert_eq!(doc.take_flush_times().flushes, 1, "t={t}");
		}
	}

	/// A rotation or translation needs no ink measurement after its
	/// envelope is known to fit exactly what the earlier emit allowed.
	#[test]
	fn transform_slot_proof_uses_the_emitted_allowance() {
		for transform in ["rotate(360deg)", "translateX(100px)"] {
			let (mut doc, node) = page(&format!(
				"body{{position:relative;margin:0;width:300px;height:200px}}
				.box{{position:absolute;left:30px;top:30px;width:20px;height:20px;
					animation:p 1000ms linear infinite}}
				@keyframes p{{to{{transform:{transform}}}}}",
			));
			doc.update(0.0);
			doc.update(16.0);
			assert!(slotted(&doc, node));
			doc.anim
				.value_slots
				.allow(node, Some(crate::gfx::Rect::new(0.0, 0.0, 40.0, 40.0)));
			let fallback = doc.anim.value_slots.containment_checks;
			doc.update(50.0);
			assert_eq!(doc.anim.value_slots.containment_checks, fallback + 1);
			doc.anim
				.value_slots
				.allow(node, Some(crate::gfx::Rect::new(0.0, 0.0, 300.0, 200.0)));
			let fallback = doc.anim.value_slots.containment_checks;
			let snapshot = Rc::as_ptr(&doc.node(node).style.computed);
			for t in [250.0, 500.0, 750.0] {
				doc.update(t);
				assert_eq!(doc.anim.value_slots.containment_checks, fallback);
				assert_eq!(Rc::as_ptr(&doc.node(node).style.computed), snapshot);
				assert!(crate::paint::slot_contained(&doc, node), "t={t} {transform}");
			}
			doc.anim
				.value_slots
				.allow(node, Some(crate::gfx::Rect::new(0.0, 0.0, 40.0, 40.0)));
			doc.update(850.0);
			assert_eq!(doc.anim.value_slots.containment_checks, fallback + 1);
		}
	}

	/// A transition's slot ends with it, leaving the final value.
	#[test]
	fn slots_end_with_their_effect() {
		let (mut doc, node) = page(
			"body{margin:0}
			.box{position:absolute;left:10px;top:10px;width:40px;height:40px;background:#03f;
				transition:opacity 100ms linear}
			.dim{opacity:.1}",
		);
		doc.update(0.0);
		doc.add_class(node, "dim");
		doc.update(10.0);
		doc.update(50.0);
		assert!(slotted(&doc, node), "a running transition has a slot");
		assert!(doc.anim.value_slots.forces_layer(node));
		doc.update(300.0);
		assert!(!slotted(&doc, node));
		assert_eq!(doc.anim.value_slots.released.len(), 1);
		assert!((opacity(&doc, node) - 0.1).abs() < 1e-3);
		assert!(!doc.anim.value_slots.forces_layer(node));
	}

	/// A paused animation holds its value and gives its slot back.
	#[test]
	fn paused_effects_release_their_slot() {
		let (mut doc, node) = page("body{margin:0}.box{width:40px;height:40px;background:#03f}");
		doc.update(0.0);
		let frame = |value: f32| Keyframe::new().set(P::Opacity, value);
		let id = doc.animate(node, vec![frame(0.0), frame(1.0)], Timing {
			duration: 1000.0,
			..Timing::default()
		});
		doc.update(16.0);
		doc.update(32.0);
		assert!(slotted(&doc, node));
		doc.anim_pause(id);
		doc.update(48.0);
		assert!(!slotted(&doc, node));
	}

	/// A removed node frees its slot.
	#[test]
	fn removing_a_node_frees_its_slot() {
		let (mut doc, node) = page(SHEET);
		doc.update(0.0);
		doc.update(16.0);
		doc.update(32.0);
		assert!(slotted(&doc, node));
		doc.remove(node);
		assert!(!slotted(&doc, node));
		assert_eq!(doc.anim.value_slots.released.len(), 1);
		doc.update(48.0);
	}

	/// A running transform moves hit testing with it, without a restyle.
	#[test]
	fn hit_tests_follow_slotted_transforms() {
		let (mut doc, node) = page(
			"body{margin:0}
			.box{position:absolute;left:0;top:0;width:20px;height:20px;background:#f00;
				animation:s 1000ms linear infinite}
			@keyframes s{to{transform:translateX(200px)}}",
		);
		doc.update(0.0);
		doc.update(16.0);
		doc.update(500.0);
		assert!(slotted(&doc, node));
		doc.take_flush_times();
		doc.update(500.0);
		doc.update(516.0);
		assert_eq!(doc.take_flush_times().flushes, 0);
		let x = 100.0 + 200.0 * 16.0 / 1000.0;
		assert_eq!(doc.hit_test(x + 10.0, 10.0), Some(node));
		assert_ne!(doc.hit_test(5.0, 10.0), Some(node));
	}

	/// Magnifying transforms and transforms under a perspective restyle.
	#[test]
	fn magnifying_or_perspective_transforms_restyle() {
		let (mut doc, node) = page(
			"body{margin:0}
			.box{position:absolute;left:0;top:0;width:20px;height:20px;background:#f00;
				animation:s 1000ms linear infinite}
			@keyframes s{from{transform:scale(1)}to{transform:scale(1.5)}}",
		);
		doc.update(0.0);
		doc.update(16.0);
		doc.update(32.0);
		assert!(!slotted(&doc, node), "scale(1.5) magnifies");
		let (mut doc, node) = page(
			"body{margin:0}
			.holder{position:relative;perspective:100px}
			.box{position:absolute;left:0;top:0;width:20px;height:20px;background:#f00;
				animation:s 1000ms linear infinite}
			@keyframes s{to{transform:rotate(90deg)}}",
		);
		let holder = doc.create(Tag::Div);
		doc.add_class(holder, "holder");
		let body = doc.body();
		doc.append(body, holder);
		doc.append(holder, node);
		doc.update(0.0);
		doc.update(16.0);
		doc.update(32.0);
		assert!(!slotted(&doc, node), "a perspective parent");
	}
}
