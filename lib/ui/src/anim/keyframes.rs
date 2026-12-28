//! CSS Animations 1: `animation-*` lists → running `@keyframes` effects.
//!
//! Under reduced motion an animation on the document timeline takes reduced
//! motion's form ([`Effect::reduce`]): its travel holds the keyframe it rests
//! on, a finite run lasts at most [`super::effect::REDUCED_MS`], springs
//! lose their bounce. Scroll-driven animations (`animation-timeline` other
//! than `auto`) follow the user's own scrolling and are left as they are.

use std::rc::Rc;

use super::{
	AnimState, FramePolicy, NodeAnim,
	effect::{
		Effect, Frame, Kind, ScrollLink, Track, close_track, keyframe_property, push_frame,
		reduce_timing, resolve,
	},
	next_id,
	timing::{Direction, Fill, Timing, secs_to_ms},
};
use crate::{
	ComputedStyle, NodeId,
	css::{DeclValue, Keyword, Length, Property, Timeline, TimingFunction, Value},
	style::SheetKeyframes,
};

/// The iteration duration (ms) a scroll-driven animation with no duration
/// (`0s`) runs over: scroll progress maps onto the active interval
/// proportionally, so any length gives the same result.
pub const SCROLL_SPAN_MS: f64 = 1000.0;

/// The scroll link `animation-timeline` entry `timeline` with
/// `animation-range` entry `range` gives an animation; `None` for `auto`
/// (the document timeline).
fn scroll_link(
	timeline: Option<&Timeline>,
	range: Option<&[Option<Length>; 2]>,
) -> Option<ScrollLink> {
	match timeline {
		None | Some(Timeline::Auto) => None,
		Some(timeline) => Some(ScrollLink {
			timeline: timeline.clone(),
			range:    range.cloned().unwrap_or_default(),
			local:    None,
			target:   None,
		}),
	}
}

/// Gives `effect` the scroll `link` (or the document timeline for `None`).
/// A changed timeline or range keeps the effect's last scroll time until
/// [`super::scroll_timeline::sync`] moves it; leaving a scroll timeline, the
/// effect runs on from where the scroll had it.
fn relink(effect: &mut Effect, link: Option<ScrollLink>, now: f64) {
	let Some(new) = link else {
		if let Some(old) = effect.scroll.take() {
			effect.seek(now, old.local.unwrap_or(0.0));
		}
		return;
	};
	if let Some(old) = effect.scroll.as_deref_mut() {
		old.timeline = new.timeline;
		old.range = new.range;
	} else {
		effect.scroll = Some(Box::new(new));
	}
}

/// `list[i]`, repeating the list to cover `i`; `None` for an empty list.
fn nth<T>(list: &[T], i: usize) -> Option<&T> {
	(!list.is_empty()).then(|| &list[i % list.len()])
}

/// `list[i]`, repeating the list to cover `i`.
fn cycle<T: Clone>(list: &[T], i: usize, default: T) -> T {
	if list.is_empty() {
		default
	} else {
		list[i % list.len()].clone()
	}
}

/// The value of a list-valued longhand as a slice.
macro_rules! list {
	($style:expr, $p:ident, $variant:ident) => {
		match $style.get(Property::$p) {
			Value::$variant(v) => &v[..],
			_ => &[],
		}
	};
}

/// Whether every CSS animation of `anim` runs with the delay `style`'s
/// `animation-delay` gives it, or `delay` (ms) when that replaces them all
/// ([`update`]).
pub fn timed_with(anim: &NodeAnim, style: &ComputedStyle, delay: Option<f64>) -> bool {
	let delays = list!(style, AnimationDelay, Times);
	anim.effects().iter().all(|e| match e.kind {
		Kind::Css { position, .. } => {
			e.timing.delay == delay.unwrap_or_else(|| secs_to_ms(cycle(delays, position, 0.0)))
		},
		_ => true,
	})
}

/// Whether the style names no animation.
pub fn no_animations(style: &ComputedStyle) -> bool {
	list!(style, AnimationName, AnimationNames)
		.iter()
		.all(Option::is_none)
}

/// Synchronizes the element's CSS animations with `new`'s `animation-*`
/// lists: animations are matched by name (and occurrence among equal names);
/// matched ones keep running with updated timing and play state, new names
/// start at `now` (endless ones on the policy's beat before it, as resumed
/// ones continue: [`FramePolicy::beat`]), and dropped names are canceled.
/// `delay` (ms), an ancestor's [`crate::Document::retime_subtree`] delay,
/// replaces every entry of `animation-delay`. Dropped running animations
/// are recorded as canceled on `node`. `reduced`: the document prefers
/// reduced motion (see the [module](self) docs).
#[allow(clippy::too_many_arguments, reason = "split borrows of the document")]
pub fn update<'k>(
	anim: &mut NodeAnim,
	state: &mut AnimState,
	node: NodeId,
	now: f64,
	new: &ComputedStyle,
	delay: Option<f64>,
	reduced: bool,
	keyframes: impl Fn(&str) -> Option<&'k SheetKeyframes>,
) {
	let names = list!(new, AnimationName, AnimationNames);
	let has_css = anim
		.effects()
		.iter()
		.any(|e| matches!(e.kind, Kind::Css { .. }));
	if !has_css && names.iter().all(Option::is_none) {
		return;
	}
	let durations = list!(new, AnimationDuration, Times);
	let delays = list!(new, AnimationDelay, Times);
	let easings = list!(new, AnimationTimingFunction, Timings);
	let counts = list!(new, AnimationIterationCount, IterationCounts);
	let directions = list!(new, AnimationDirection, Keywords);
	let fills = list!(new, AnimationFillMode, Keywords);
	let states = list!(new, AnimationPlayState, Keywords);
	let timelines = list!(new, AnimationTimeline, Timelines);
	let ranges = list!(new, AnimationRange, Ranges);

	let mut previous: Vec<Effect> = anim.held_effects().map_or_else(Vec::new, |effects| {
		effects
			.extract_if(.., |e| matches!(e.kind, Kind::Css { .. }))
			.collect()
	});

	for (position, name) in names.iter().enumerate() {
		let Some(name) = name else {
			continue;
		};
		let occurrence = names[..position]
			.iter()
			.filter(|n| n.as_deref() == Some(name.as_str()))
			.count();
		let link = scroll_link(nth(timelines, position), nth(ranges, position));
		let duration = secs_to_ms(cycle(durations, position, 0.0));
		let reduce = reduced && link.is_none();
		let mut timing = Timing {
			duration:   if link.is_some() && duration <= 0.0 {
				SCROLL_SPAN_MS
			} else {
				duration
			},
			delay:      delay.unwrap_or_else(|| secs_to_ms(cycle(delays, position, 0.0))),
			easing:     TimingFunction::Linear,
			fill:       match cycle(fills, position, Keyword::None) {
				Keyword::Forwards => Fill::Forwards,
				Keyword::Backwards => Fill::Backwards,
				Keyword::Both => Fill::Both,
				_ => Fill::None,
			},
			iterations: f64::from(cycle(counts, position, 1.0)),
			direction:  match cycle(directions, position, Keyword::Normal) {
				Keyword::Reverse => Direction::Reverse,
				Keyword::Alternate => Direction::Alternate,
				Keyword::AlternateReverse => Direction::AlternateReverse,
				_ => Direction::Normal,
			},
		};
		if reduce {
			reduce_timing(&mut timing);
		}
		let easing = cycle(easings, position, TimingFunction::EASE);
		let paused = cycle(states, position, Keyword::Running) == Keyword::Paused;

		let matched = previous.iter().position(
			|e| matches!(&e.kind, Kind::Css { name: n, occurrence: o, .. } if n == name && *o == occurrence),
		);
		if let Some(j) = matched {
			let mut effect = previous.swap_remove(j);
			let Kind::Css { position: at, easing: old_easing, vars, axes, .. } = &mut effect.kind
			else {
				unreachable!("matched a CSS animation");
			};
			*at = position;
			let stale_vars = vars
				.as_ref()
				.is_some_and(|v| !Rc::ptr_eq(v, &new.vars) && **v != *new.vars);
			// Reduced tracks hold the keyframe the timing rests on: rebuilt when
			// either changes.
			let reform = effect.reduced != reduce || (reduce && effect.timing != timing);
			let stale_axes = axes.is_some_and(|a| a != new.writing_axes());
			if (*old_easing != easing || stale_vars || stale_axes || reform)
				&& let Some(kf) = keyframes(name)
			{
				let (tracks, uses_vars, logical) = tracks(kf, new, easing);
				*old_easing = easing;
				*vars = uses_vars.then(|| Rc::clone(&new.vars));
				*axes = logical.then(|| new.writing_axes());
				effect.tracks = tracks;
				effect.reduced = false;
			}
			// A finished animation's frozen time is the old timing's end: retimed,
			// it goes back to the timeline (held there while paused), else a
			// pause across the change would hold it at the old end for good.
			if effect.timing != timing {
				let old = effect.timing;
				if one_pass(old)
					&& one_pass(timing)
					&& matches!(
						(old.direction, timing.direction),
						(Direction::Normal, Direction::Reverse) | (Direction::Reverse, Direction::Normal)
					)
					&& state.reversible.contains(&name.as_str())
				{
					let elapsed = (effect.local(now) / old.duration).clamp(0.0, 1.0);
					effect.seek(now, (1.0 - elapsed) * timing.duration);
				}
				effect.timing = timing;
				if effect.finished {
					effect.finished = false;
					effect.hold = effect.paused.then_some(now - effect.start);
				}
			}
			if reduce && !effect.reduced {
				effect.reduce();
			}
			// The API's play state wins over `animation-play-state`.
			if !effect.controlled {
				if paused {
					effect.pause(now);
				} else if effect.paused {
					effect.resume(now);
					effect.start = on_beat(effect.start, &effect.timing, state.policy);
				}
			}
			relink(&mut effect, link, now);
			anim.play_mut().effects.push(effect);
		} else if let Some(kf) = keyframes(name) {
			let (tracks, uses_vars, logical) = tracks(kf, new, easing);
			let kind = Kind::Css {
				name: name.clone(),
				occurrence,
				position,
				easing,
				display_rate: state.display_rate.contains(&name.as_str()),
				vars: uses_vars.then(|| Rc::clone(&new.vars)),
				axes: logical.then(|| new.writing_axes()),
			};
			let start = on_beat(now, &timing, state.policy);
			let mut effect = Effect::new(next_id(&mut state.next_id), kind, timing, tracks, start);
			if reduce {
				effect.reduce();
			}
			let scrolls = link.is_some();
			effect.scroll = link.map(Box::new);
			if !scrolls
				&& timing.direction == Direction::Reverse
				&& one_pass(timing)
				&& state.reversible.contains(&name.as_str())
			{
				// Open and closed before the first paint: there was no arrival
				// to reverse. Don't flash the fully-open surface on dismissal.
				effect.seek(now, timing.duration);
			}
			if paused {
				effect.pause(now);
			}
			anim.play_mut().effects.push(effect);
		}
	}
	for gone in &previous {
		state.motion.canceled(node, gone);
	}
}

/// The undelayed, single traversal used by a reversible animation.
fn one_pass(timing: Timing) -> bool {
	timing.iterations == 1.0 && timing.duration > 0.0 && timing.delay == 0.0
}

/// `start` moved back onto `policy`'s beat ([`FramePolicy::beat_floor`])
/// when `timing` repeats forever; finite animations keep their exact start.
fn on_beat(start: f64, timing: &Timing, policy: FramePolicy) -> f64 {
	if timing.iterations.is_infinite() {
		policy.beat_floor(start)
	} else {
		start
	}
}

/// Builds per-property tracks from a `@keyframes` rule, resolving `var()` and
/// `light-dark()` against the element's `style`; `default` is the animation's
/// timing function. Returns the tracks and whether any declaration needed
/// value resolution or flow-relative property mapping.
pub fn tracks(
	keyframes: &SheetKeyframes,
	style: &ComputedStyle,
	default: TimingFunction,
) -> (Vec<Track>, bool, bool) {
	let mut tracks: Vec<Track> = Vec::new();
	let mut uses_vars = false;
	let mut logical = false;
	let mut decls: Vec<(Property, Value)> = Vec::new();
	for frame in &keyframes.block.frames {
		decls.clear();
		let mut easing = default;
		let mut accept = |property: Property, value: Value| {
			logical |= property.is_logical();
			let property = style.physical_property(property);
			if property == Property::AnimationTimingFunction {
				if let Value::Timings(list) = &value
					&& let Some(&first) = list.first()
				{
					easing = first;
				}
			} else if keyframe_property(property) && !matches!(value, Value::Wide(_)) {
				decls.push((property, value));
			}
		};
		for decl in &frame.declarations {
			match &decl.value {
				DeclValue::Value(value) => accept(decl.property, value.clone()),
				DeclValue::Bound(binding) => {
					uses_vars = true;
					if let Some(value) = style.resolve_binding(binding) {
						accept(decl.property, value);
					}
				},
				DeclValue::Unresolved(raw) => {
					uses_vars = true;
					// A scoped sheet's `var()` may have assembled a `url()`.
					let resolved = resolve(decl.property, raw, style, keyframes.confined);
					for (property, value) in resolved.unwrap_or_default() {
						accept(property, value);
					}
				},
				DeclValue::Custom { .. } => {},
			}
		}
		for &offset in &frame.offsets {
			for (property, value) in &decls {
				push_frame(&mut tracks, *property, Frame {
					offset: f64::from(offset),
					value: Some(value.clone()),
					easing,
				});
			}
		}
	}
	for track in &mut tracks {
		track.frames.sort_by(|a, b| a.offset.total_cmp(&b.offset));
		// Equal offsets: the keyframe later in source order wins.
		track.frames.reverse();
		track
			.frames
			.dedup_by(|later, kept| later.offset == kept.offset);
		track.frames.reverse();
		close_track(track, default);
	}
	tracks.sort_by_key(|t| t.property);
	(tracks, uses_vars, logical)
}
