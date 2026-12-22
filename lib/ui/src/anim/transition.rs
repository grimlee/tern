//! CSS Transitions 1 §3 (with Blink's reversing shortening): starting,
//! retargeting and canceling transitions on a style change.
//!
//! Under reduced motion a change of a travel property
//! ([`super::effect::travel`]) starts no transition (its new value applies
//! at once, and one already running toward an older value is canceled), and
//! the others run at most [`super::effect::REDUCED_MS`] without bounce.

use super::{
	FramePolicy, Motion, NodeAnim,
	effect::{Effect, Kind, reduce_timing, travel},
	next_id,
	timing::secs_to_ms,
};
use crate::{
	ComputedStyle, NodeId,
	css::{self, Property, TimingFunction, TransitionTarget, Value},
};

/// The element's `transition-*` lists (durations and delays in seconds).
pub struct Settings<'a> {
	style:     &'a ComputedStyle,
	/// `transition-property`.
	targets:   &'a [TransitionTarget],
	/// `transition-duration`.
	durations: &'a [f32],
	/// `transition-delay`.
	delays:    &'a [f32],
	/// `transition-timing-function`.
	easings:   &'a [TimingFunction],
}

/// `list[i]`, repeating the list to cover `i`.
const fn cycle<T: Copy>(list: &[T], i: usize, default: T) -> T {
	if list.is_empty() {
		default
	} else {
		list[i % list.len()]
	}
}

impl<'a> Settings<'a> {
	/// Reads the lists from a computed style.
	pub fn new(style: &'a ComputedStyle) -> Self {
		let times = move |p: Property| -> &'a [f32] {
			match style.get(p) {
				Value::Times(t) => &t[..],
				_ => &[],
			}
		};
		Self {
			style,
			targets: match style.get(Property::TransitionProperty) {
				Value::TransitionProperties(t) => &t[..],
				_ => &[],
			},
			durations: times(Property::TransitionDuration),
			delays: times(Property::TransitionDelay),
			easings: match style.get(Property::TransitionTimingFunction) {
				Value::Timings(t) => &t[..],
				_ => &[],
			},
		}
	}

	/// `(duration ms, delay ms, easing)` of list item `i`.
	fn at(&self, i: usize) -> (f64, f64, TimingFunction) {
		(
			secs_to_ms(cycle(self.durations, i, 0.0)),
			secs_to_ms(cycle(self.delays, i, 0.0)),
			cycle(self.easings, i, TimingFunction::EASE),
		)
	}

	/// Whether any item has a positive combined duration.
	pub fn any_positive(&self) -> bool {
		(0..self.targets.len()).any(|i| {
			let (duration, delay, _) = self.at(i);
			!matches!(self.targets[i], TransitionTarget::None | TransitionTarget::Unknown(_))
				&& duration.max(0.0) + delay > 0.0
		})
	}

	/// The settings of the last item covering `property`.
	fn matching(&self, property: Property) -> Option<(f64, f64, TimingFunction)> {
		self
			.targets
			.iter()
			.rposition(|t| covers(t, property, self.style))
			.map(|i| self.at(i))
	}
}

/// Whether a `transition-property` item covers longhand `property`.
fn covers(target: &TransitionTarget, property: Property, style: &ComputedStyle) -> bool {
	match target {
		TransitionTarget::All => property.animatable(),
		TransitionTarget::Property(p) => {
			style.physical_property(*p) == property
				|| p
					.longhands()
					.iter()
					.any(|&p| style.physical_property(p) == property)
		},
		TransitionTarget::None | TransitionTarget::Unknown(_) => false,
	}
}

/// Whether two values of `property` can transition.
fn transitionable(property: Property, a: &Value, b: &Value) -> bool {
	css::interpolate_property(property, a, b, 0.5).is_some()
}

/// Longhand bitset over [`Property::index`].
struct Seen([u64; Property::LONGHAND_CAPACITY / 64]);

impl Seen {
	/// Marks `p`; returns whether it was already marked.
	const fn insert(&mut self, p: Property) -> bool {
		let i = p.index();
		let (word, bit) = (i / 64, 1_u64 << (i % 64));
		let had = self.0[word] & bit != 0;
		self.0[word] |= bit;
		had
	}
}

/// Applies a style change `old` → `new` to `node`'s transitions, recording
/// the ones it completes or cancels in `motion`; `reduced`: the document
/// prefers reduced motion (see the [module](self) docs).
#[allow(clippy::too_many_arguments, reason = "split borrows of the animation state")]
pub fn update(
	anim: &mut NodeAnim,
	counter: &mut u64,
	motion: &mut Motion,
	node: NodeId,
	now: f64,
	old: &ComputedStyle,
	new: &ComputedStyle,
	settings: &Settings<'_>,
	reduced: bool,
	policy: FramePolicy,
) {
	let cap = anim.effective_cap;
	let sample = |effect: &Effect| {
		if cap == 0 {
			now
		} else {
			effect.sample_time(now, policy, cap)
		}
	};
	let reduce = |mut effect: Effect| {
		if reduced {
			reduce_timing(&mut effect.timing);
		}
		effect
	};
	let mut seen = Seen([0; Property::LONGHAND_CAPACITY / 64]);

	if let Some(effects) = anim.held_effects() {
		// Completed transitions no longer count as running.
		effects.retain(|e| {
			let keep =
				!matches!(e.kind, Kind::Transition { .. }) || e.local(sample(e)) < e.timing.end_time();
			if !keep {
				motion.ended(node, e);
			}
			keep
		});

		// Running transitions: keep, retarget, reverse or cancel.
		let mut i = 0;
		while i < effects.len() {
			let effect = &effects[i];
			let Kind::Transition { property, ref end, ref reversing_start, shortening } = effect.kind
			else {
				i += 1;
				continue;
			};
			seen.insert(property);
			let after = new.get(property);
			let Some((duration, delay, easing)) = settings.matching(property) else {
				let gone = effects.remove(i);
				motion.canceled(node, &gone);
				continue;
			};
			if end == after {
				i += 1;
				continue;
			}
			let sampled = sample(effect);
			let current = effect
				.current_value(sampled)
				.unwrap_or_else(|| old.get(property).clone());
			if current == *after
				|| (reduced && travel(property))
				|| !transitionable(property, &current, after)
				|| duration.max(0.0) + delay <= 0.0
			{
				let gone = effects.remove(i);
				motion.canceled(node, &gone);
				continue;
			}
			let replacement = reduce(if reversing_start == after {
				let output = effect.progress(sampled).unwrap_or(0.0);
				let factor = (output * shortening + (1.0 - shortening))
					.abs()
					.clamp(0.0, 1.0);
				Effect::transition(
					next_id(counter),
					now,
					property,
					current,
					after.clone(),
					end.clone(),
					factor,
					(duration, delay, easing),
				)
			} else {
				Effect::transition(
					next_id(counter),
					now,
					property,
					current.clone(),
					after.clone(),
					current,
					1.0,
					(duration, delay, easing),
				)
			});
			let replaced = std::mem::replace(&mut effects[i], replacement);
			motion.canceled(node, &replaced);
			i += 1;
		}
	}

	// Changed covered properties without a running transition. Store effects
	// on canonical longhands, including when a shorthand names logical ones.
	let mut consider = |p: Property, anim: &mut NodeAnim| {
		let p = new.physical_property(p);
		if !p.animatable() || seen.insert(p) {
			return;
		}
		let (before, after) = (old.get(p), new.get(p));
		if before == after {
			return;
		}
		let Some((duration, delay, easing)) = settings.matching(p) else {
			return;
		};
		if duration.max(0.0) + delay <= 0.0
			|| (reduced && travel(p))
			|| !transitionable(p, before, after)
		{
			return;
		}
		anim.play_mut().effects.push(reduce(Effect::transition(
			next_id(counter),
			now,
			p,
			before.clone(),
			after.clone(),
			before.clone(),
			1.0,
			(duration, delay, easing),
		)));
	};
	for target in settings.targets {
		match target {
			TransitionTarget::All => {
				for &p in Property::all_longhands() {
					if !p.is_logical() {
						consider(p, anim);
					}
				}
			},
			TransitionTarget::Property(q) if q.is_shorthand() => {
				for &p in q.longhands() {
					consider(p, anim);
				}
			},
			TransitionTarget::Property(q) => consider(*q, anim),
			TransitionTarget::None | TransitionTarget::Unknown(_) => {},
		}
	}
}
