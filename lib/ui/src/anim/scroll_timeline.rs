//! Scroll-driven animations (Scroll-driven Animations 1): CSS animations
//! whose `animation-timeline` is a scroll progress timeline run at the local
//! time their source's scroll position gives them, not with time.
//!
//! - `scroll-timeline-name: --x` on a scroll container names a timeline that
//!   follows its scroll position along `scroll-timeline-axis` (`block`
//!   default), visible to the element and its descendants. `timeline-scope:
//!   --x` (or `all`) on an ancestor lets every element of that ancestor's
//!   subtree see the one a rendered descendant names; with several there, the
//!   name is inactive, as in CSS. An element's own or an ancestor's name wins
//!   over a scope further up.
//! - `scroll([nearest | root | self] [block | inline | x | y])` follows the
//!   nearest ancestor scroll container, the root's (`<html>`, else `<body>`) or
//!   the element's own.
//! - `animation-range` sets the scroll offsets of progress 0 and 1 (`normal`:
//!   the scroll range's ends; percentages of the scroll range).
//!
//! Progress maps onto the effect's whole active interval, delay included;
//! an animation without a duration (`0s`) runs over
//! [`super::keyframes::SCROLL_SPAN_MS`]. Outside the range the effect is
//! before or after its active interval, so `animation-fill-mode` decides
//! what shows (`both` holds the ends). A timeline whose source is not a
//! rendered scroll container, or has nothing to scroll along its axis, is
//! inactive: the effect applies nothing. `animation-play-state: paused`
//! holds the effect where the scroll had it.
//!
//! Time never advances these effects ([`super::effect::Effect::running`] is
//! false), so they ask for no frames and fire no `animationend`: a scroll
//! position changing while any runs makes the next frame flush
//! ([`scrolled`]), [`sync`] moves them after each layout of a flush, and the
//! flush restyles what moved in the same frame. Shots are deterministic: the
//! scroll position alone sets them.
//!
//! A view that scrolls by itself rather than through an element's scroll
//! offset (a terminal grid's scrollback) reports its position on an element
//! ([`Document::set_timeline_scroll`]); that element then is a scroll
//! container to timelines, at that position.

use smallvec::SmallVec;
use stencil_hash::HashMap;

use super::{Effect, NodeAnim, effect::ScrollLink, refresh, slots, timing::Timing};
use crate::{
	ComputedStyle, Document, NodeId,
	css::{CssText, Keyword, LengthContext, Property, ScrollAxis, Scroller, Timeline, Value},
	gfx::Vec2,
};

/// An effect id survives transitions starting or ending earlier in composite
/// order.
struct Target {
	node: NodeId,
	id:   u64,
	axis: usize,
}

#[derive(Default)]
struct Source {
	targets:  SmallVec<[Target; 1]>,
	layout:   u64,
	position: Option<(Vec2, Vec2)>,
}

/// Tree, style and layout notify us of *any* move, overflow or box change.
/// Only the paths and scroll containers read during resolution can affect it.
struct Dependency {
	parent:   Option<NodeId>,
	boxed:    bool,
	scroller: Option<bool>,
}

#[derive(Default)]
struct Plan {
	dependencies: HashMap<NodeId, Dependency>,
	/// Unresolved effects share the inactive (`None`) source.
	sources:      HashMap<Option<NodeId>, Source>,
	moved:        Vec<NodeId>,
}

impl Plan {
	fn holds(&self, doc: &Document) -> bool {
		self.dependencies.iter().all(|(&node, dep)| {
			doc.nodes.get(node).is_some_and(|n| {
				n.parent == dep.parent
					&& n.layout.has_box == dep.boxed
					&& dep.scroller.is_none_or(|was| was == scrolls(doc, node))
			})
		})
	}

	fn resolve(&mut self, doc: &Document) {
		self.dependencies.clear();
		self.sources.clear();
		let mut resolver = Resolver { doc, dependencies: &mut self.dependencies, scoped: None };
		for &node in doc.anim.scroll_cache.linked.keys() {
			for effect in doc.nodes[node].anim.effects() {
				let Some(link) = effect.scroll.as_deref().filter(|_| active(effect)) else {
					continue;
				};
				let (source, axis) = resolver
					.source(node, &link.timeline)
					.map_or((None, 0), |(src, axis)| (Some(src), axis));
				self
					.sources
					.entry(source)
					.or_default()
					.targets
					.push(Target { node, id: effect.id, axis });
			}
		}
	}
}

/// Active scroll-driven effects, indexed by node on mutation and by source
/// when sampling. The document's general mutation clock is not a timeline
/// input.
#[derive(Default)]
pub(super) struct Cache {
	linked:       HashMap<NodeId, SmallVec<[(u64, f64); 1]>>,
	/// Capped owners with an input waiting for the next tick.
	deferred:     HashMap<NodeId, f64>,
	next:         Option<f64>,
	plan:         Plan,
	resolve:      bool,
	check_tree:   bool,
	layout:       u64,
	scroll_epoch: u64,
	#[cfg(test)]
	sampled:      usize,
}

/// Paused and canceled effects hold their last local time until played again.
pub(super) fn active(effect: &Effect) -> bool {
	effect.scroll.is_some() && !effect.paused && !effect.canceled
}

impl Cache {
	/// Whether there are no active scroll-driven effects.
	pub(super) fn is_empty(&self) -> bool {
		self.linked.is_empty()
	}

	/// Records the effects that need sampling and the part of their timing
	/// that maps scroll progress to local time. Unlike `tracks_epoch`, neither
	/// changes on an unrelated restyle. Returns whether to request a flush.
	pub(super) fn track(&mut self, node: NodeId, anim: &NodeAnim) -> bool {
		if !anim.linked {
			self.forget(node);
			return false;
		}
		let links = anim
			.effects()
			.iter()
			.filter(|e| active(e))
			.map(|e| (e.id, span(&e.timing)));
		let saved = self.linked.entry(node).or_default();
		if saved.iter().copied().eq(links.clone()) {
			return false;
		}
		saved.clear();
		saved.extend(links);
		self.resolve = true;
		true
	}

	/// Drops a freed node or one whose last link stopped running.
	pub(super) fn forget(&mut self, node: NodeId) {
		self.linked.remove(&node);
		if !self.deferred.is_empty() && self.deferred.remove(&node) == self.next {
			self.update_next();
		}
		self.resolve = true;
		if self.linked.is_empty() {
			self.plan.sources.clear();
			self.plan.dependencies.clear();
		}
	}

	/// Earliest queued scroll sample, including a transition back to uncapped.
	pub(super) const fn next(&self) -> Option<f64> {
		self.next
	}

	/// Refreshes the deadline after one or more owners were re-paced.
	pub(super) fn update_next(&mut self) {
		self.next = self.deferred.values().copied().reduce(f64::min);
	}

	fn defer(&mut self, node: NodeId, at: f64) {
		let at = *self.deferred.entry(node).or_insert(at);
		self.next = Some(self.next.map_or(at, |next| next.min(at)));
	}

	/// Repace outstanding input with the owner's new cap. Returns whether
	/// the earliest queued scroll sample needs to be recomputed.
	pub(super) fn repace(&mut self, node: NodeId, at: f64) -> bool {
		if let Some(due) = self.deferred.get_mut(&node) {
			*due = at;
			return true;
		}
		false
	}

	/// Recheck the paths used to resolve sources after a tree or box change.
	pub(super) fn check_tree(&mut self) {
		self.check_tree = true;
	}

	/// A timeline declaration or a source's membership changed.
	pub(super) fn invalidate_resolution(&mut self) {
		self.resolve = true;
	}
}

/// Track declarations and changes to which timeline and range each active
/// animation uses. Effect membership, play state and timing are observed by
/// [`Cache::track`] after CSS and imperative updates alike.
pub(super) fn restyled(
	doc: &mut Document,
	node: NodeId,
	old: Option<&ComputedStyle>,
	style: &ComputedStyle,
) {
	let Some(n) = doc.nodes.get_mut(node) else {
		return;
	};
	let old = old.unwrap_or(&n.style.base);
	let changed = |p| old.get(p) != style.get(p);
	let names = matches!(style.get(Property::ScrollTimelineName), Value::Idents(_));
	let membership = n.anim.named != names;
	if membership {
		n.anim.named = names;
		if names {
			doc.anim.named.push(node);
		} else {
			doc.anim.named.retain(|&n| n != node);
		}
	}
	if membership
		|| (names && (changed(Property::ScrollTimelineName) || changed(Property::ScrollTimelineAxis)))
		|| changed(Property::TimelineScope)
		|| (n.anim.linked
			&& (changed(Property::AnimationName)
				|| changed(Property::AnimationTimeline)
				|| changed(Property::AnimationRange)))
	{
		doc.anim.scroll_cache.invalidate_resolution();
	}
}

/// A scroll position changed: while effects run on scroll timelines, the
/// next frame flushes to move them.
pub fn scrolled(doc: &mut Document) {
	if doc.anim.has_scroll_linked() {
		doc.anim.scroll_due = true;
	}
}

impl Document {
	/// Reports the scroll position of a view that scrolls by itself, not
	/// through an element's scroll offset (a terminal grid's scrollback,
	/// a canvas), on `node`: `(offset, max)` in CSS px per `[x, y]` axis
	/// (`max` 0 on an axis with nothing to scroll). Scroll timelines
	/// (`scroll-timeline-name` on `node`, `scroll()` below it) then follow
	/// it as they follow a scroll container's offset. `None` gives `node`
	/// back its own scroll offset. Cheap when unchanged; call it whenever
	/// the view moves or its content grows.
	pub fn set_timeline_scroll(
		&mut self,
		node: NodeId,
		scroll: Option<(crate::gfx::Vec2, crate::gfx::Vec2)>,
	) {
		if !self.contains(node) {
			return;
		}
		let old = match scroll {
			Some(position) => self.anim.sources.insert(node, position),
			None => self.anim.sources.remove(&node),
		};
		if old == scroll {
			return;
		}
		let cache = &mut self.anim.scroll_cache;
		if old.is_some() != scroll.is_some() {
			// A previously ineligible candidate may now win `scroll(nearest)`.
			if !cache.plan.dependencies.contains_key(&node) {
				return;
			}
			cache.invalidate_resolution();
		} else if !cache.plan.sources.contains_key(&Some(node)) {
			return;
		}
		scrolled(self);
	}
}

/// Moves every scroll-driven effect to the local time its timeline's scroll
/// position gives it, refreshing the overlays that changed (a paint-only
/// change repaints in place, others mark the node for restyle). Returns
/// whether any overlay changed. Reads current layout: the flush calls it
/// after each layout.
pub fn sync(doc: &mut Document) -> bool {
	let due = std::mem::take(&mut doc.anim.scroll_due);
	if !doc.anim.has_scroll_linked() {
		return false;
	}
	let layout = doc.layout_revision(doc.root());
	let cache = &doc.anim.scroll_cache;
	let resolve = cache.resolve || (cache.check_tree && !cache.plan.holds(doc));
	let scrolled = cache.scroll_epoch != doc.scroll_epoch;
	let now = doc.now;
	let sample_due = cache
		.next()
		.is_some_and(|at| at <= now + super::DUE_SLACK_MS);
	let cache = &mut doc.anim.scroll_cache;
	cache.check_tree = false;
	if !resolve && !due && !scrolled && !sample_due && cache.layout == layout {
		return false;
	}

	cache.layout = layout;
	cache.scroll_epoch = doc.scroll_epoch;
	cache.resolve = false;
	let mut plan = std::mem::take(&mut cache.plan);
	if resolve {
		plan.resolve(doc);
	}
	for (&source, input) in &mut plan.sources {
		let position = source.map(|src| {
			if let Some(&reported) = doc.anim.sources.get(&src) {
				return reported;
			}
			let revision = doc.layout_revision(src);
			let max = match input.position {
				Some((_, max)) if input.layout == revision => max,
				_ => {
					input.layout = revision;
					doc.max_scroll(src)
				},
			};
			(doc.nodes[src].scroll, max)
		});
		if !resolve && position == input.position {
			continue;
		}
		input.position = position;
		for &Target { node, id, axis } in &input.targets {
			#[cfg(test)]
			{
				doc.anim.scroll_cache.sampled += 1;
			}
			let anim = &mut doc.nodes[node].anim;
			let cap = anim.effective_cap;
			let effect = anim
				.effects_mut()
				.iter_mut()
				.find(|e| e.id == id)
				.expect("active scroll effect");
			let link = effect.scroll.as_deref_mut().expect("active scroll link");
			let local = position
				.and_then(|(offset, max)| local_time_at(offset[axis], max[axis], link, &effect.timing));
			link.target = local;
			if local != link.local {
				if cap == 0 {
					link.local = local;
					plan.moved.push(node);
				} else {
					let at = super::grid_after(now, f64::from(cap));
					doc.anim.scroll_cache.defer(node, at);
				}
			}
		}
	}

	if sample_due {
		let cache = &mut doc.anim.scroll_cache;
		let nodes = &mut doc.nodes;
		cache.deferred.retain(|&node, at| {
			if *at > now + super::DUE_SLACK_MS {
				return true;
			}
			let mut changed = false;
			for effect in nodes[node]
				.anim
				.effects_mut()
				.iter_mut()
				.filter(|e| active(e))
			{
				let link = effect.scroll.as_deref_mut().expect("active scroll link");
				changed |= link.local != link.target;
				link.local = link.target;
			}
			if changed {
				plan.moved.push(node);
			}
			false
		});
		cache.update_next();
	}

	// Several timelines may contribute to a single overlay.
	plan.moved.sort_unstable();
	plan.moved.dedup();
	let mut changed = false;
	for node in plan.moved.drain(..) {
		let result = refresh(&mut doc.nodes, &mut doc.anim, doc.now, node, None);
		changed |= result.changed;
		slots::refreshed(doc, node, result);
	}
	doc.anim.scroll_cache.plan = plan;
	changed
}

/// The local time (ms) `link` gives an effect with `timing` at scroll
/// position `(offset, max)`; `None` while the scroll range is empty.
fn local_time_at(offset: f32, max: f32, link: &ScrollLink, timing: &Timing) -> Option<f64> {
	if max <= 0.0 {
		return None;
	}
	let cx = LengthContext { percent_base: max, ..LengthContext::default() };
	let start = link.range[0].as_ref().map_or(0.0, |l| l.resolve(&cx));
	let end = link.range[1].as_ref().map_or(max, |l| l.resolve(&cx));
	Some(progress(offset, start, end) * span(timing))
}

/// Timeline progress at scroll `offset` through the range `start..end`: 0
/// at its start, 1 at its end, beyond them outside it. An empty (or
/// inverted) range puts offsets before its start before it and the rest
/// after it.
pub fn progress(offset: f32, start: f32, end: f32) -> f64 {
	let (offset, start, end) = (f64::from(offset), f64::from(start), f64::from(end));
	if end > start {
		(offset - start) / (end - start)
	} else if offset < start {
		f64::NEG_INFINITY
	} else {
		f64::INFINITY
	}
}

/// The local time (ms) progress 1 maps to: the end of the active interval,
/// or of the first iteration when the interval is endless or empty.
pub fn span(timing: &Timing) -> f64 {
	let end = timing.end_time();
	if end.is_finite() && end > 0.0 {
		end
	} else {
		timing.duration.max(0.0)
	}
}

type Resolved = (NodeId, usize);
type Scoped<'a> = HashMap<(NodeId, &'a str), Option<Resolved>>;

/// Resolution borrows the document's names only for the duration of a rebuild.
struct Resolver<'a> {
	doc:          &'a Document,
	dependencies: &'a mut HashMap<NodeId, Dependency>,
	scoped:       Option<Scoped<'a>>,
}

impl<'a> Resolver<'a> {
	fn watch(&mut self, node: NodeId) -> &mut Dependency {
		self.dependencies.entry(node).or_insert_with(|| {
			let n = self.doc.node(node);
			Dependency { parent: n.parent, boxed: n.layout.has_box, scroller: None }
		})
	}

	fn scrolls(&mut self, node: NodeId) -> bool {
		let doc = self.doc;
		*self
			.watch(node)
			.scroller
			.get_or_insert_with(|| scrolls(doc, node))
	}

	fn source(&mut self, node: NodeId, timeline: &'a Timeline) -> Option<Resolved> {
		let doc = self.doc;
		let (source, axis) = match timeline {
			Timeline::Auto | Timeline::None => return None,
			Timeline::Named(name) => self.named_source(node, name)?,
			Timeline::Scroll(scroller, axis) => {
				let source = match scroller {
					Scroller::Nearest => {
						self.watch(node);
						let source = doc
							.inclusive_ancestors(node)
							.skip(1)
							.find(|&n| self.scrolls(n))?;
						return Some((source, axis.index()));
					},
					Scroller::Root => {
						let root = doc.root();
						if self.scrolls(root) { root } else { doc.body() }
					},
					Scroller::Itself => node,
				};
				(source, axis.index())
			},
		};
		self.scrolls(source).then_some((source, axis))
	}

	fn named_source(&mut self, node: NodeId, name: &'a str) -> Option<Resolved> {
		let doc = self.doc;
		for at in doc.inclusive_ancestors(node) {
			self.watch(at);
			if doc.nodes[at].anim.named
				&& let Some((_, axis)) = names(doc, at).find(|&(n, _)| n == name)
			{
				return Some((at, axis));
			}
			if scopes(doc, at, name) {
				if self.scoped.is_none() {
					self.scoped = Some(self.index_scopes());
				}
				return self.scoped.as_ref()?.get(&(at, name)).copied().flatten();
			}
		}
		None
	}

	/// Index each rendered declaration up its ancestor chain once, rather
	/// than scanning every named node for every consumer of a scoped name.
	fn index_scopes(&mut self) -> Scoped<'a> {
		let doc = self.doc;
		let mut index = Scoped::default();
		for &node in &doc.anim.named {
			if !self.watch(node).boxed {
				continue;
			}
			for at in doc.inclusive_ancestors(node).skip(1) {
				self.watch(at);
				if doc
					.node(at)
					.style
					.computed
					.is(Property::TimelineScope, Keyword::None)
				{
					continue;
				}
				for (name, axis) in names(doc, node) {
					index
						.entry((at, name))
						.and_modify(|found| {
							if found.is_some_and(|(other, _)| other != node) {
								*found = None;
							}
						})
						.or_insert(Some((node, axis)));
				}
			}
		}
		index
	}
}

/// Timeline declarations with their corresponding (cyclic) axis.
fn names(doc: &Document, node: NodeId) -> impl Iterator<Item = (&str, usize)> {
	let style = &doc.node(node).style.computed;
	let names: &[CssText] = match style.get(Property::ScrollTimelineName) {
		Value::Idents(list) => list,
		_ => &[],
	};
	let axes = style.get(Property::ScrollTimelineAxis);
	names.iter().enumerate().map(move |(i, name)| {
		let axis = match axes {
			Value::Keywords(axes) if !axes.is_empty() => {
				ScrollAxis::from_keyword(axes[i % axes.len()])
			},
			_ => None,
		};
		(name.as_str(), axis.unwrap_or_default().index())
	})
}

/// Whether `node`'s `timeline-scope` hoists the timeline `name` from its
/// subtree.
fn scopes(doc: &Document, node: NodeId, name: &str) -> bool {
	match doc.node(node).style.computed.get(Property::TimelineScope) {
		Value::Keyword(Keyword::All) => true,
		Value::Idents(list) => list.iter().any(|n| n == name),
		_ => false,
	}
}

/// Whether `node` is a scroll container a timeline can follow: rendered,
/// with `overflow` other than `visible`/`clip` on an axis, or reporting a
/// scroll position of its own ([`Document::set_timeline_scroll`]).
fn scrolls(doc: &Document, node: NodeId) -> bool {
	doc.node(node).layout.has_box
		&& (doc.anim.sources.contains_key(&node)
			|| crate::input::scroll::programmatic_scroller(doc, node))
}

#[cfg(test)]
mod tests {
	use crate::{
		Document, NodeId, ScrollBehavior, Tag,
		css::{Property, Value},
	};

	fn opacity(doc: &Document, node: NodeId) -> Option<f32> {
		match doc.node(node).style.computed.get(Property::Opacity) {
			Value::Number(v) => Some(*v),
			_ => None,
		}
	}

	fn div(doc: &mut Document, parent: NodeId, class: &str) -> NodeId {
		let node = doc.create(Tag::Div);
		for c in class.split_whitespace() {
			doc.add_class(node, c);
		}
		doc.append(parent, node);
		node
	}

	#[test]
	fn unrelated_edits_skip_sampling_but_a_new_scroll_extent_moves_the_effect() {
		let mut doc = Document::new();
		#[expect(clippy::literal_string_with_formatting_args, reason = "CSS braces")]
		let errors = doc.add_sheet(
			"range.css",
			"html,body{margin:0}body{timeline-scope:--t}.s{height:100px;overflow:auto;\
			 scroll-timeline-name:--t}.c{height:300px}.c.tall{height:500px}@keyframes \
			 fade{from{opacity:0}to{opacity:1}}.bar{animation:fade linear \
			 both;animation-timeline:--t}.bar.ink{color:red}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		let body = doc.body();
		let s = div(&mut doc, body, "s");
		let content = div(&mut doc, s, "c");
		let bar = div(&mut doc, body, "bar");
		let label = div(&mut doc, body, "label");
		doc.set_text(label, "one");
		doc.update(0.0);
		doc.scroll_to(s, 0.0, 100.0, ScrollBehavior::Instant);
		doc.update(16.0);
		assert_eq!(opacity(&doc, bar), Some(0.5));

		let sampled = doc.anim.scroll_cache.sampled;
		doc.set_text(label, "a different label");
		doc.set_attr(label, "title", "updated");
		doc.add_class(bar, "ink");
		doc.update(32.0);
		div(&mut doc, label, "unrelated");
		doc.update(48.0);
		assert_eq!(doc.anim.scroll_cache.sampled, sampled);
		assert_eq!(opacity(&doc, bar), Some(0.5));

		doc.add_class(content, "tall");
		doc.update(64.0);
		assert_eq!(opacity(&doc, bar), Some(0.25));

		let id = super::super::AnimId(doc.nodes[bar].anim.effects()[0].id);
		doc.anim_pause(id);
		doc.scroll_to(s, 0.0, 200.0, ScrollBehavior::Instant);
		doc.update(80.0);
		assert_eq!(opacity(&doc, bar), Some(0.25));
		doc.anim_play(id);
		doc.update(96.0);
		assert_eq!(opacity(&doc, bar), Some(0.5));
	}

	#[test]
	fn scroll_timeline_cache_invalidates_when_nearer_ancestor_gains_name_or_node_moves() {
		let mut doc = Document::new();
		#[expect(clippy::literal_string_with_formatting_args, reason = "CSS braces")]
		let errors = doc.add_sheet(
			"cache.css",
			"html,body{margin:0}.s{height:100px;overflow-y:auto}.c{height:400px}.\
			 named{scroll-timeline-name:--t}@keyframes \
			 fade{from{opacity:0}to{opacity:1}}.bar{height:10px;animation:fade linear \
			 both;animation-timeline:--t;animation-range:0 100px}",
		);
		assert!(errors.is_empty(), "{errors:?}");

		let body = doc.body();
		// Outer scroller names `--t`; inner scroller sits inside it without
		// naming `--t` yet.
		let outer = div(&mut doc, body, "s named");
		let inner = div(&mut doc, outer, "s");
		let bar = div(&mut doc, inner, "bar");
		div(&mut doc, inner, "c");
		div(&mut doc, outer, "c");

		// A separate sibling scroller also naming `--t`, scrolled to 80px.
		let other = div(&mut doc, body, "s named");
		div(&mut doc, other, "c");

		doc.update(0.0);
		doc.scroll_to(outer, 0.0, 20.0, ScrollBehavior::Instant);
		doc.scroll_to(inner, 0.0, 60.0, ScrollBehavior::Instant);
		doc.scroll_to(other, 0.0, 80.0, ScrollBehavior::Instant);
		doc.update(16.0);
		assert!((opacity(&doc, bar).unwrap() - 0.2).abs() < 1e-3, "resolved to outer (20/100)");

		// (a) Nearer ancestor `inner` gains `scroll-timeline-name: --t`
		// (Invalidation::None).
		doc.add_class(inner, "named");
		doc.update(32.0);
		assert!(
			(opacity(&doc, bar).unwrap() - 0.6).abs() < 1e-3,
			"nearer ancestor gaining the timeline name must invalidate the cached source"
		);

		// (b) Moving `bar` under `other` (reparenting) must resolve to `other`
		// (80/100).
		doc.detach(bar);
		doc.append(other, bar);
		doc.update(48.0);
		assert!(
			(opacity(&doc, bar).unwrap() - 0.8).abs() < 1e-3,
			"moving the linked node under another named ancestor must resolve to the new source"
		);

		// Removing `other`'s timeline name must make `bar` inactive (base opacity
		// 1.0).
		doc.remove_class(other, "named");
		doc.update(64.0);
		assert!(
			(opacity(&doc, bar).unwrap() - 1.0).abs() < 1e-3,
			"removing the ancestor's timeline name must invalidate the cached source"
		);
	}
}
