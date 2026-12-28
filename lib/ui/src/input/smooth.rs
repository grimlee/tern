//! Smooth scrolling: offset animations driven by the document clock, used by
//! programmatic scrolls with `scroll-behavior: smooth` and by scroll-snap
//! settles after a user scroll. Curves follow Chrome's
//! `cc::ScrollOffsetAnimationCurve`.

use super::{EventKind, dispatch::queue};
use crate::{
	Document, NodeId,
	css::TimingFunction,
	gfx,
	scroll_glide::{self, FRAMES_PER_SECOND},
};

/// Snap settles use Chrome's `kInverseDelta` curve (its animated user scrolls):
/// 12 frames up to this distance…
const SNAP_RAMP_START_PX: f64 = 120.0;
/// …ramping down to 6 frames from this distance on…
const SNAP_RAMP_END_PX: f64 = 480.0;
/// …(shortest, frames)…
const SNAP_MIN_FRAMES: f64 = 6.0;
/// …(longest, frames)…
const SNAP_MAX_FRAMES: f64 = 12.0;
/// …eased `ease-in-out`.
const SNAP_EASE: TimingFunction = TimingFunction::EASE_IN_OUT;

/// Which curve an animation follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Curve {
	/// A script-requested smooth scroll (`scrollTo({behavior: "smooth"})`):
	/// Chrome's desktop `kDeltaBased` curve ([`scroll_glide::duration`],
	/// [`scroll_glide::EASE`]), which views scrolling themselves glide on too.
	Programmatic,
	/// Settling onto a snap position after a user scroll: 100–200 ms, shorter
	/// for longer distances.
	Snap,
}

impl Curve {
	/// Duration in ms for a move of `delta` (the larger axis counts, as in
	/// Chrome's `MaximumDimension`).
	fn duration(self, delta: gfx::Vec2) -> f64 {
		let distance = f64::from(delta.abs().max_element());
		match self {
			Self::Programmatic => scroll_glide::duration(distance),
			Self::Snap => {
				let slope =
					(SNAP_MIN_FRAMES - SNAP_MAX_FRAMES) / (SNAP_RAMP_END_PX - SNAP_RAMP_START_PX);
				let frames = (SNAP_MAX_FRAMES + (distance - SNAP_RAMP_START_PX) * slope)
					.clamp(SNAP_MIN_FRAMES, SNAP_MAX_FRAMES);
				frames * 1000.0 / FRAMES_PER_SECOND
			},
		}
	}

	/// The easing of this curve.
	const fn easing(self) -> TimingFunction {
		match self {
			Self::Programmatic => scroll_glide::EASE,
			Self::Snap => SNAP_EASE,
		}
	}
}

/// A running smooth scroll of one container.
#[derive(Clone, Copy, Debug)]
pub(super) struct Animation {
	/// The scroll container.
	node:  NodeId,
	/// Final offset `[left, top]`.
	to:    gfx::Vec2,
	/// Timing.
	curve: Curve,
	/// Start time, start offset and duration (ms), fixed on the first tick.
	run:   Option<(f64, gfx::Vec2, f64)>,
	/// Its ends followed a changed item model and may lie past the limit of
	/// the layout to come ([`relimit`]).
	loose: bool,
}

/// Starts animating `node`'s scroll offset to `to` from wherever it is at the
/// next tick, replacing a running animation of `node`.
pub(super) fn start(doc: &mut Document, node: NodeId, to: gfx::Vec2, curve: Curve) {
	cancel(doc, node);
	doc.input
		.smooth
		.push(Animation { node, to, curve, run: None, loose: false });
}

/// The target offset of `node`'s running smooth scroll, if any.
pub(super) fn target(doc: &Document, node: NodeId) -> Option<gfx::Vec2> {
	doc.input
		.smooth
		.iter()
		.find(|a| a.node == node)
		.map(|a| a.to)
}

/// Follows moved content without canceling the running scroll.
pub(super) fn shift_ends(
	doc: &mut Document,
	node: NodeId,
	delta: gfx::Vec2,
	target_delta: gfx::Vec2,
) {
	let current = doc.node(node).scroll;
	let now = doc.now;
	for anim in doc.input.smooth.iter_mut().filter(|a| a.node == node) {
		let mut to = anim.to + target_delta;
		for axis in 0..2 {
			if !to[axis].is_finite() {
				to[axis] = anim.to[axis];
			}
		}
		let moved = to - anim.to;
		anim.to = to;
		if let Some((start, from, duration)) = &mut anim.run {
			if delta == moved {
				*from += delta;
			} else {
				// The endpoints moved independently: continue from what's
				// visible now, with the time left on the original scroll.
				*from = current;
				*duration = (*start + *duration - now).max(0.0);
				*start = now;
			}
		}
	}
}

/// Has the next tick bring the ends of `node`'s running smooth scroll within
/// its limit, after its item model changed along with them.
pub(super) fn relimit(doc: &mut Document, node: NodeId) {
	for anim in doc.input.smooth.iter_mut().filter(|a| a.node == node) {
		anim.loose = true;
	}
}

/// Stops `node`'s running smooth scroll (if any) where it is.
pub(super) fn cancel(doc: &mut Document, node: NodeId) {
	doc.input.smooth.retain(|a| a.node != node);
	doc.input.cancel_wheel(node);
}

/// Advances running smooth scrolls to `doc.now`, queueing a Scroll event for
/// each container that moved. Returns whether any is still running.
pub(super) fn tick(doc: &mut Document) -> bool {
	if doc.input.smooth.is_empty() {
		return false;
	}
	// Ends that followed a changed item model are limited by its new extent,
	// not the one last laid out. No other scroll needs a layout here.
	if doc.needs_flush() && doc.input.smooth.iter().any(|a| a.loose) {
		doc.flush();
	}
	let now = doc.now;
	let mut running = std::mem::take(&mut doc.input.smooth);
	running.retain(|anim| {
		if !doc.contains(anim.node) {
			return false;
		}
		if std::mem::take(&mut anim.loose) {
			let max = doc.max_scroll(anim.node);
			anim.to = anim.to.clamp(gfx::Vec2::ZERO, max);
			if let Some((_, from, _)) = &mut anim.run {
				*from = from.clamp(gfx::Vec2::ZERO, max);
			}
		}
		let current = doc.node(anim.node).scroll;
		let to = anim.to;
		let (start, from, duration) = *anim
			.run
			.get_or_insert_with(|| (now, current, anim.curve.duration(to - current)));
		let t = if duration > 0.0 {
			(now - start) / duration
		} else {
			1.0
		};
		let (next, done) = if t >= 1.0 {
			(to, true)
		} else {
			let p = anim.curve.easing().evaluate(t.max(0.0) as f32);
			(from.lerp(to, p), false)
		};
		if next != current {
			doc.set_scroll(anim.node, next.x, next.y);
			queue(doc, EventKind::Scroll, anim.node);
			if anim.curve == Curve::Snap {
				// A settle is part of the user's scroll: keep the overlay
				// scrollbar showing.
				doc.node_mut(anim.node).input.last_scroll = now;
				if !doc.input.scrolling.contains(&anim.node) {
					doc.input.scrolling.push(anim.node);
				}
			}
		}
		!done
	});
	// Scroll handlers do not run here, so nothing can have started a new
	// animation meanwhile; the taken list is the whole state.
	doc.input.smooth = running;
	!doc.input.smooth.is_empty()
}
