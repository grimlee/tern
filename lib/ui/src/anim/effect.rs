//! Keyframe effects: per-property keyframe tracks, playback state and
//! sampling into an overlay.

use std::rc::Rc;

use super::{
	AnimClass, AnimPlayState, FramePolicy, grid_after, grid_ceil, grid_floor,
	timing::{Direction, Fill, Timing},
};
use crate::{
	ComputedStyle,
	css::{self, Invalidation, Keyword, Property, TimingFunction, Value},
	style::{self, Vars},
};

/// One property-specific keyframe.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
	/// Offset in `0..=1`.
	pub offset: f64,
	/// The value; `None` is a neutral keyframe (the underlying value).
	pub value:  Option<Value>,
	/// Easing of the segment starting at this keyframe.
	pub easing: TimingFunction,
}

/// The keyframes of one longhand, sorted by offset, always starting at 0 and
/// ending at 1.
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
	/// The animated longhand.
	pub property: Property,
	/// Keyframes by offset (at least two).
	pub frames:   Vec<Frame>,
}

/// Who owns an effect; decides composite order and lifetime rules.
#[derive(Clone, Debug)]
pub enum Kind {
	/// A CSS transition on one property.
	Transition {
		/// The transitioned property.
		property:        Property,
		/// End value.
		end:             Value,
		/// Reversing-adjusted start value (CSS Transitions 1 §3).
		reversing_start: Value,
		/// Reversing shortening factor.
		shortening:      f64,
	},
	/// A CSS `@keyframes` animation.
	Css {
		/// `animation-name`.
		name:         css::CssText,
		/// Which occurrence of `name` in the `animation-name` list this is.
		occurrence:   usize,
		/// Position in the `animation-name` list (composite order).
		position:     usize,
		/// The default keyframe easing (`animation-timing-function`).
		easing:       TimingFunction,
		/// Keep finite runs at display rate even without recent input.
		display_rate: bool,
		/// The custom properties the keyframes were resolved against, when they
		/// contain `var()`.
		vars:         Option<Rc<Vars>>,
		/// The axes used to map flow-relative declarations onto physical tracks.
		axes:         Option<(Keyword, Keyword)>,
	},
	/// A WAAPI `animate()` animation.
	Waapi,
}

/// What drives a CSS animation on a scroll progress timeline
/// (`animation-timeline` other than `auto`) instead of time: the scroll
/// position of its source, mapped through its range onto the effect's
/// whole active interval ([`super::scroll_timeline`]).
#[derive(Clone, Debug, PartialEq)]
pub struct ScrollLink {
	/// The timeline (never [`css::Timeline::Auto`]).
	pub timeline: css::Timeline,
	/// `animation-range`: the scroll offsets of progress 0 and 1 (`None`:
	/// the scroll range's start or end).
	pub range:    [Option<css::Length>; 2],
	/// The local time (ms) the scroll position gives, `None` while the
	/// timeline is inactive (no scroll container, nothing to scroll): the
	/// effect then applies nothing.
	pub local:    Option<f64>,
	/// Latest input, which may wait for the owner's next grid tick.
	pub target:   Option<f64>,
}

/// A running (or filling) keyframe effect plus its animation's playback
/// state.
#[derive(Clone, Debug)]
pub struct Effect {
	/// Unique id (WAAPI [`super::AnimId`] value; creation order otherwise).
	pub id:         u64,
	/// Owner.
	pub kind:       Kind,
	/// Timing.
	pub timing:     Timing,
	/// Property tracks sorted by property.
	pub tracks:     Vec<Track>,
	/// Timeline time at which local time is 0.
	pub start:      f64,
	/// Frozen local time (paused or finished).
	pub hold:       Option<f64>,
	/// Paused (`pause()` / `animation-play-state: paused`).
	pub paused:     bool,
	/// The finish was processed (event sent, time frozen at the end).
	pub finished:   bool,
	/// Animation ticks left before the clock starts from `hold`
	/// ([`crate::Document::anim_defer_start`]); 0 once started.
	pub pending:    u8,
	/// Played or paused through the API ([`crate::Document::anim_pause`]
	/// and friends): `animation-play-state` no longer applies (CSS
	/// Animations 2 §"The `CSSAnimation` interface").
	pub controlled: bool,
	/// A CSS animation canceled through the API: it stays idle (neither
	/// sampled nor advancing) until its `animation-name` goes, or the API
	/// plays, pauses or seeks it again.
	pub canceled:   bool,
	/// The scroll progress timeline that drives it instead of time: time
	/// never advances it (it needs no frames), scrolling does.
	pub scroll:     Option<Box<ScrollLink>>,
	/// Its tracks and timing took reduced motion's form ([`reduce_timing`],
	/// [`reduce_tracks`]).
	pub reduced:    bool,
	/// Document time it was created at: a motion cap leaves it alone for
	/// its first [`super::MOTION_CAP_GRACE_MS`] ([`Self::cap_at`]).
	pub born:       f64,
}

impl Effect {
	/// A new effect starting at `now`.
	pub const fn new(id: u64, kind: Kind, timing: Timing, tracks: Vec<Track>, now: f64) -> Self {
		Self {
			id,
			kind,
			timing,
			tracks,
			start: now,
			hold: None,
			paused: false,
			finished: false,
			pending: 0,
			controlled: false,
			canceled: false,
			scroll: None,
			reduced: false,
			born: now,
		}
	}

	/// Puts a keyframe effect in reduced motion's form: its travel held
	/// still, its run capped, its bounce gone ([`reduce_timing`],
	/// [`reduce_tracks`]).
	pub fn reduce(&mut self) {
		reduce_timing(&mut self.timing);
		reduce_tracks(&mut self.tracks, &self.timing);
		self.reduced = true;
	}

	/// A CSS transition from `from` to `to`.
	#[allow(clippy::too_many_arguments, reason = "mirrors the spec's transition record fields")]
	pub fn transition(
		id: u64,
		now: f64,
		property: Property,
		from: Value,
		to: Value,
		reversing_start: Value,
		shortening: f64,
		settings: (f64, f64, TimingFunction),
	) -> Self {
		let (duration, delay, easing) = settings;
		let timing = Timing {
			duration: duration * shortening,
			delay: if delay < 0.0 {
				delay * shortening
			} else {
				delay
			},
			easing,
			// Transitions show their start value during the delay.
			fill: Fill::Backwards,
			iterations: 1.0,
			direction: Direction::Normal,
		};
		let frames =
			vec![Frame { offset: 0.0, value: Some(from), easing: TimingFunction::Linear }, Frame {
				offset: 1.0,
				value:  Some(to.clone()),
				easing: TimingFunction::Linear,
			}];
		let kind = Kind::Transition { property, end: to, reversing_start, shortening };
		Self::new(id, kind, timing, vec![Track { property, frames }], now)
	}

	/// Local time at timeline time `now`; a scroll-driven effect's is where
	/// its scroll position puts it (0 while its timeline is inactive).
	pub fn local(&self, now: f64) -> f64 {
		if let Some(link) = &self.scroll {
			return link.local.unwrap_or(0.0);
		}
		self.hold.unwrap_or(now - self.start)
	}

	/// The play state at `now`.
	pub fn play_state(&self, now: f64) -> AnimPlayState {
		if self.paused {
			AnimPlayState::Paused
		} else if self.finished || self.local(now) >= self.timing.end_time() {
			AnimPlayState::Finished
		} else {
			AnimPlayState::Running
		}
	}

	/// Current time at `now` (delay included): frozen while paused, clamped
	/// to the end once finished.
	pub fn current_time(&self, now: f64) -> f64 {
		let t = self.local(now);
		if self.paused {
			t
		} else {
			t.min(self.timing.end_time())
		}
	}

	/// Eased iteration progress at `now`, `None` when not in effect (or
	/// on an inactive scroll timeline).
	pub fn progress(&self, now: f64) -> Option<f64> {
		if let Some(link) = &self.scroll {
			return link.local.and_then(|local| self.timing.progress(local));
		}
		self.timing.progress(self.local(now))
	}

	/// Whether time still advances the effect (needs frames). Never for a
	/// scroll-driven effect: scrolling moves it.
	pub const fn running(&self) -> bool {
		!self.paused && !self.finished && !self.canceled && self.scroll.is_none()
	}

	/// What the effect animates: [`AnimClass::Repaint`] when every track only
	/// repaints ([`repaint_only`]).
	fn class(&self) -> AnimClass {
		if self.tracks.iter().all(|t| repaint_only(t.property)) {
			AnimClass::Repaint
		} else {
			AnimClass::Motion
		}
	}

	/// The rate (Hz) `policy` samples the effect at: its class's
	/// [`FramePolicy::pace`] for an endless effect, and for a finite one while
	/// the user gives no input ([`FramePolicy::interacting`]) unless opted
	/// into [`crate::Document::set_display_rate_animations`]: a value easing
	/// to what the app's data set (a meter's color as a sample comes in) is
	/// ambient, and sampled every frame a few of them keep a fast display at
	/// its full rate. `None`: every frame.
	fn pace_hz(&self, policy: FramePolicy, cap: u16) -> Option<f64> {
		let uncapped = if !self.timing.iterations.is_infinite()
			&& (policy.interacting || matches!(self.kind, Kind::Css { display_rate: true, .. }))
		{
			None
		} else {
			policy.hz(self.class())
		};
		if cap == 0 {
			uncapped
		} else {
			let cap = f64::from(cap);
			Some(uncapped.map_or(cap, |hz| hz.min(cap)))
		}
	}

	/// Timeline time the effect shows at the frame at `now` under `policy`:
	/// `now`, or for a paced effect ([`Self::pace_hz`]) the tick of its grid
	/// the frame falls in (a frame `DUE_SLACK_MS` early counts as on the
	/// next one), [`PAST_JUMP_MS`] past it so a `steps()` jump on the tick
	/// shows, and never before the effect's start.
	pub fn sample_time(&self, now: f64, policy: FramePolicy, cap: u16) -> f64 {
		let cap = self.cap_at(now, cap);
		match self.pace_hz(policy, cap) {
			// Leaving the grace never steps back past the frames it showed
			// (`born + MOTION_CAP_GRACE_MS` is at most `now` once capped).
			Some(hz) if cap != 0 => (grid_floor(now, hz) + PAST_JUMP_MS)
				.max(self.start)
				.max(self.born + super::MOTION_CAP_GRACE_MS),
			Some(hz) => (grid_floor(now, hz) + PAST_JUMP_MS).max(self.start),
			None => now,
		}
	}

	/// The subtree motion cap that applies to the effect at `now`: none
	/// while it is younger than [`super::MOTION_CAP_GRACE_MS`], so motion
	/// that just started (a fold, a glide, a state change, a loop coming
	/// into view) plays at the rate it would uncapped, and only motion that
	/// keeps going is paced.
	pub(super) fn cap_at(&self, now: f64, cap: u16) -> u16 {
		if cap != 0 && now - self.born < super::MOTION_CAP_GRACE_MS {
			0
		} else {
			cap
		}
	}

	/// Timeline time of the effect's next value change after `now` under
	/// `policy` ([`Self::change_after`]). A paced effect
	/// ([`Self::sample_time`]) changes at the first tick after the one `now`
	/// shows on which its sample can differ: the next tick while its value
	/// moves, the tick a plateau ends on (rounded up) while it holds still.
	pub fn next_change(&self, now: f64, policy: FramePolicy, cap: u16) -> f64 {
		let cap = self.cap_at(now, cap);
		if self.pending != 0 {
			return if cap == 0 {
				now
			} else {
				grid_after(now, f64::from(cap))
			};
		}
		let Some(hz) = self.pace_hz(policy, cap) else {
			return self.change_after(now);
		};
		let at = (grid_floor(now, hz) + PAST_JUMP_MS).max(self.start);
		let next = grid_after(now, hz);
		let change = self.change_after(at);
		if change <= at {
			return next;
		}
		// The first tick whose sample (`PAST_JUMP_MS` past it) reaches the
		// change, with the same slack for floating point.
		grid_ceil(change - PAST_JUMP_MS, hz).max(next)
	}

	/// Timeline time of the effect's next value change after `now`: until
	/// then every track holds still (the start delay, keyframe segments whose
	/// ends are equal, `steps()` plateaus, up to the iteration's end). At most
	/// `now` while some value changes continuously. The end of the active
	/// interval counts as a change: its finish is processed then.
	fn change_after(&self, now: f64) -> f64 {
		// A pending start counts animation ticks.
		if self.pending > 0 {
			return now;
		}
		let timing = &self.timing;
		let local = self.local(now);
		let end = timing.end_time();
		let start = timing.delay.min(end).max(0.0);
		if local < start {
			return now + (start - local);
		}
		if local >= end
			|| timing.duration <= 0.0
			|| !timing.duration.is_finite()
			|| timing.easing != TimingFunction::Linear
		{
			return now;
		}
		let overall = (local - timing.delay) / timing.duration;
		let iteration = overall.floor();
		let simple = overall - iteration;
		let odd = iteration.rem_euclid(2.0) == 1.0;
		let forwards = match timing.direction {
			Direction::Normal => true,
			Direction::Reverse => false,
			Direction::Alternate => !odd,
			Direction::AlternateReverse => odd,
		};
		let p = if forwards { simple } else { 1.0 - simple };
		// Simple progress left until something changes: the iteration's end
		// at most (the next one starts over).
		let mut remain = 1.0 - simple;
		let past = PAST_JUMP_MS / timing.duration;
		for track in &self.tracks {
			let bound = hold_until(&track.frames, p, forwards, past);
			let held = if forwards { bound - p } else { p - bound };
			if held <= 0.0 {
				return now;
			}
			remain = remain.min(held);
		}
		now + (remain * timing.duration).min(end - local)
	}

	/// Composite order: transitions, then CSS animations by list position, then
	/// WAAPI animations by creation.
	pub const fn order(&self) -> (u8, u64) {
		match self.kind {
			Kind::Transition { .. } => (0, self.id),
			Kind::Css { position, .. } => (1, position as u64),
			Kind::Waapi => (2, self.id),
		}
	}

	/// Holds the current local time until `ticks` animation ticks have
	/// passed, then runs on from it ([`Self::tick_pending`]).
	pub fn defer(&mut self, now: f64, ticks: u8) {
		if self.running() {
			self.hold = Some(self.local(now));
			self.pending = ticks;
		}
	}

	/// One animation tick at `now` for a deferred start: the last one starts
	/// the clock from the held time.
	pub fn tick_pending(&mut self, now: f64) {
		if self.pending == 0 {
			return;
		}
		self.pending -= 1;
		if self.pending == 0 {
			let held = self.hold.take().unwrap_or(0.0);
			self.start = now - held;
		}
	}

	/// Pauses at the current local time.
	pub fn pause(&mut self, now: f64) {
		if !self.paused {
			self.hold = Some(self.local(now));
			self.paused = true;
			self.pending = 0;
		}
	}

	/// Resumes a paused effect where it was paused.
	pub fn resume(&mut self, now: f64) {
		if self.paused {
			self.paused = false;
			if !self.finished {
				let held = self.hold.take().unwrap_or(0.0);
				self.start = now - held;
			}
		}
	}

	/// WAAPI `play()`: resumes, rewinding to 0 when at or past the end.
	pub fn play(&mut self, now: f64) {
		let mut t = self.local(now);
		if t < 0.0 || t >= self.timing.end_time() {
			t = 0.0;
		}
		self.start = now - t;
		self.hold = None;
		self.paused = false;
		self.finished = false;
		self.pending = 0;
	}

	/// Sets the local time, keeping the paused state.
	pub fn seek(&mut self, now: f64, t: f64) {
		if self.paused {
			self.hold = Some(t);
		} else {
			self.start = now - t;
			self.hold = None;
		}
		self.finished = false;
		self.pending = 0;
	}

	/// The value of the single-property effect (transitions) at `now`.
	pub fn current_value(&self, now: f64) -> Option<Value> {
		let track = self.tracks.first()?;
		let p = self.progress(now).unwrap_or_else(|| {
			if self.local(now) >= self.timing.end_time() {
				1.0
			} else {
				0.0
			}
		});
		let underlying = track.frames.iter().find_map(|f| f.value.as_ref())?;
		Some(sample_track(track, p, underlying, self.timing.duration))
	}
}

/// Samples a track at iteration progress `p` (Web Animations 1 §"The effect
/// value of a keyframe effect"); neutral keyframes take `underlying`.
pub fn sample_track(track: &Track, p: f64, underlying: &Value, duration_ms: f64) -> Value {
	let frames = &track.frames[..];
	let value = |f: &Frame| f.value.as_ref().unwrap_or(underlying).clone();
	if frames.len() < 2 {
		return frames.first().map_or_else(|| underlying.clone(), value);
	}
	let (a, b) = match segment(frames, p) {
		Ok(segment) => segment,
		Err(i) => return value(&frames[i]),
	};
	let (fa, fb) = (&frames[a], &frames[b]);
	let span = fb.offset - fa.offset;
	let local = if span > 0.0 {
		(p - fa.offset) / span
	} else {
		1.0
	};
	let eased = fa
		.easing
		.evaluate_in(local as f32, (span * duration_ms / 1000.0) as f32);
	if eased == 0.0 {
		return value(fa);
	}
	if eased == 1.0 {
		return value(fb);
	}
	let va = fa.value.as_ref().unwrap_or(underlying);
	let vb = fb.value.as_ref().unwrap_or(underlying);
	css::interpolate_property(track.property, va, vb, eased)
		.unwrap_or_else(|| if eased < 0.5 { va.clone() } else { vb.clone() })
}

/// The keyframe segment (its two keyframes' indices) `frames`, at least
/// two, are sampled in at iteration progress `p`; `Err` with the keyframe
/// whose value holds outright before the first or past the last offset.
fn segment(frames: &[Frame], p: f64) -> Result<(usize, usize), usize> {
	let n = frames.len();
	if p < 0.0 {
		if frames[1].offset == 0.0 {
			return Err(0);
		}
		Ok((0, 1))
	} else if p >= 1.0 {
		if frames[n - 2].offset == 1.0 {
			return Err(n - 1);
		}
		Ok((n - 2, n - 1))
	} else {
		let after = frames.partition_point(|f| f.offset <= p);
		let start = after.saturating_sub(1).min(n - 2);
		Ok((start, start + 1))
	}
}

/// How far past a `steps()` jump, ms, the frame showing it samples: `steps()`
/// evaluates in `f32`, which can still show the old step at the exact `f64`
/// jump, and that frame would then need another. Twice
/// [`super::DUE_SLACK_MS`], so a node refreshed that much early still shows
/// the new step.
pub(super) const PAST_JUMP_MS: f64 = 0.01;

/// The iteration progress up to which a track sampled at `p` keeps its value
/// while progress moves `forwards` (or back): the far end of a segment whose
/// keyframes are equal, or `past` (progress) beyond the next jump of a
/// `steps()` segment from the step the sample shows; `p` itself when the
/// value changes at once.
fn hold_until(frames: &[Frame], p: f64, forwards: bool, past: f64) -> f64 {
	if frames.len() < 2 {
		return if forwards { 1.0 } else { 0.0 };
	}
	let Ok((a, b)) = segment(frames, p) else {
		return p;
	};
	let (fa, fb) = (&frames[a], &frames[b]);
	if fa.value == fb.value {
		return if forwards { fb.offset } else { fa.offset };
	}
	let span = fb.offset - fa.offset;
	if let TimingFunction::Steps(count, _) = fa.easing
		&& span > 0.0
	{
		let steps = f64::from(count.max(1));
		// The step the sample shows, computed as `evaluate_steps` does.
		#[expect(
			clippy::cast_possible_truncation,
			clippy::cast_precision_loss,
			reason = "the sampler's own f32 progress; step counts far below 2^24"
		)]
		let shown = f64::from((((p - fa.offset) / span) as f32 * count.max(1) as f32).floor());
		return if forwards {
			((shown + 1.0) / steps)
				.mul_add(span, fa.offset + past)
				.min(fb.offset)
		} else {
			(shown / steps)
				.mul_add(span, fa.offset - past)
				.max(fa.offset)
		};
	}
	p
}

/// Samples `effects` (in composite order) at `now` into `out`, a
/// property-sorted overlay; neutral keyframes see `base` overridden by lower
/// effects.
///
/// CSS animations and `animate()` keyframes hold declared px, which the
/// element's zoom multiplies like the cascade's: they are sampled against the
/// unzoomed underlying value and the result is zoomed. Transitions run
/// between computed (already zoomed) values.
///
/// Each effect is sampled at its [`Effect::sample_time`] under `policy`.
pub fn sample(
	effects: &[Effect],
	base: &ComputedStyle,
	now: f64,
	policy: FramePolicy,
	cap: u16,
	out: &mut Vec<(Property, Value)>,
) {
	sample_with(effects, base, out, |effect| effect.progress(effect.sample_time(now, policy, cap)));
}

/// Samples a document seek before its running effects finish: each gets the
/// same local time, while paused and previously finished effects hold still.
pub fn sample_seek(
	effects: &[Effect],
	base: &ComputedStyle,
	now: f64,
	ms: f64,
	out: &mut Vec<(Property, Value)>,
) {
	sample_with(effects, base, out, |effect| {
		if effect.running() {
			effect.timing.progress(ms)
		} else {
			effect.progress(now)
		}
	});
}

fn sample_with(
	effects: &[Effect],
	base: &ComputedStyle,
	out: &mut Vec<(Property, Value)>,
	progress: impl Fn(&Effect) -> Option<f64>,
) {
	let zoom = base.zoom();
	for effect in effects.iter().filter(|e| !e.canceled) {
		let Some(p) = progress(effect) else {
			continue;
		};
		let declared = zoom != 1.0 && !matches!(effect.kind, Kind::Transition { .. });
		for track in &effect.tracks {
			let slot = out.binary_search_by_key(&track.property, |(q, _)| *q);
			let underlying = match slot {
				Ok(i) => &out[i].1,
				Err(_) => base.get(track.property),
			};
			let value = if declared {
				let mut underlying = underlying.clone();
				style::zoom_lengths(&mut underlying, zoom.recip());
				let mut value = sample_track(track, p, &underlying, effect.timing.duration);
				style::zoom_lengths(&mut value, zoom);
				value
			} else {
				sample_track(track, p, underlying, effect.timing.duration)
			};
			match slot {
				Ok(i) => out[i].1 = value,
				Err(i) => out.insert(i, (track.property, value)),
			}
		}
	}
}

/// Appends a keyframe to `property`'s track, creating the track.
pub fn push_frame(tracks: &mut Vec<Track>, property: Property, frame: Frame) {
	if let Some(track) = tracks.iter_mut().find(|t| t.property == property) {
		track.frames.push(frame);
	} else {
		// close_track supplies any missing endpoints, so even a lone
		// authored frame needs room for at least two samples.
		let mut frames = Vec::with_capacity(2);
		frames.push(frame);
		tracks.push(Track { property, frames });
	}
}

/// Sorts a track's keyframes stably by offset and adds neutral keyframes at 0
/// and 1 where missing.
pub fn close_track(track: &mut Track, easing: TimingFunction) {
	track.frames.sort_by(|a, b| a.offset.total_cmp(&b.offset));
	if track.frames.first().is_none_or(|f| f.offset > 0.0) {
		track
			.frames
			.insert(0, Frame { offset: 0.0, value: None, easing });
	}
	if track.frames.last().is_none_or(|f| f.offset < 1.0) {
		track
			.frames
			.push(Frame { offset: 1.0, value: None, easing });
	}
}

/// Whether keyframes may animate `property` (animation and transition
/// settings, `display` and `all` are ignored, as in CSS Animations 1).
pub const fn keyframe_property(property: Property) -> bool {
	use Property as P;
	!matches!(
		property,
		P::Display
			| P::All
			| P::Custom
			| P::TransitionProperty
			| P::TransitionDuration
			| P::TransitionTimingFunction
			| P::TransitionDelay
			| P::AnimationName
			| P::AnimationDuration
			| P::AnimationTimingFunction
			| P::AnimationDelay
			| P::AnimationIterationCount
			| P::AnimationDirection
			| P::AnimationFillMode
			| P::AnimationPlayState
			| P::AnimationTimeline
			| P::AnimationRange
			| P::ScrollTimelineName
			| P::ScrollTimelineAxis
			| P::TimelineScope
	)
}

/// Whether animating `property` only repaints the element in place: it moves
/// and resizes nothing (opacity, colors, shadows, filters, backgrounds, clip
/// and mask geometry, outlines, strokes; registered paint properties such as
/// `-stencil-time`). Read off the property table: paint invalidation, and of
/// the compositing properties opacity and filters; transforms and layout
/// properties count as motion. The frame policy samples endless effects of
/// only such properties at its repaint rate ([`FramePolicy::pace`]).
pub fn repaint_only(property: Property) -> bool {
	use Property as P;
	match property.invalidation() {
		Invalidation::None | Invalidation::Paint => true,
		Invalidation::Composite => matches!(property, P::Opacity | P::Filter | P::BackdropFilter),
		Invalidation::Layout => false,
	}
}

/// The longest a finite effect runs under reduced motion, ms: a short fade,
/// never zero.
pub const REDUCED_MS: f64 = 150.0;

/// Whether animating `property` makes something travel: move, turn, scale,
/// resize, or shift what it shows (`transform` and the individual transform
/// properties, the insets, sizes and their limits, margins and paddings,
/// `flex-basis`, the gaps and the grid's track lists, `clip-path`,
/// `background-position`, `scroll-padding-*`, a stroke's dashes (a ring or
/// a line drawing itself) and the registered `-stencil-shape`). Under
/// reduced motion these jump to where the motion ends ([`reduce_tracks`]);
/// fades of everything else still run.
pub fn travel(property: Property) -> bool {
	use Property as P;
	if property.is_registered() {
		return property.name() == "-stencil-shape";
	}
	matches!(
		property,
		P::Transform
			| P::Translate
			| P::Rotate
			| P::Scale
			| P::Top
			| P::Right
			| P::Bottom
			| P::Left
			| P::Width
			| P::Height
			| P::MinWidth
			| P::MinHeight
			| P::MaxWidth
			| P::MaxHeight
			| P::MarginTop
			| P::MarginRight
			| P::MarginBottom
			| P::MarginLeft
			| P::PaddingTop
			| P::PaddingRight
			| P::PaddingBottom
			| P::PaddingLeft
			| P::FlexBasis
			| P::RowGap
			| P::ColumnGap
			| P::GridTemplateColumns
			| P::GridTemplateRows
			| P::ClipPath
			| P::BackgroundPosition
			| P::ScrollPaddingTop
			| P::ScrollPaddingRight
			| P::ScrollPaddingBottom
			| P::ScrollPaddingLeft
			| P::StrokeDasharray
			| P::StrokeDashoffset
	)
}

/// `easing` without bounce: a spring that overshoots settles critically
/// damped instead; other functions are kept.
pub fn calm(easing: TimingFunction) -> TimingFunction {
	match easing {
		TimingFunction::Spring { duration, bounce } if bounce > 0.0 => {
			TimingFunction::Spring { duration, bounce: 0.0 }
		},
		other => other,
	}
}

/// Reduced motion's timing: a finite effect's active duration capped at
/// [`REDUCED_MS`] (its iterations share it), endless ones keeping their
/// pace (an ambient pulse must not strobe), and no bounce.
pub fn reduce_timing(timing: &mut Timing) {
	let active = timing.active_duration();
	if active.is_finite() && active > REDUCED_MS {
		timing.duration = REDUCED_MS / timing.iterations;
	}
	timing.easing = calm(timing.easing);
}

/// Reduced motion's tracks for an effect timed by `timing`: each travel
/// track ([`travel`]) holds the keyframe the effect rests on (where a finite
/// one ends, where an endless one starts), so nothing moves; every
/// keyframe's easing loses its bounce.
pub fn reduce_tracks(tracks: &mut [Track], timing: &Timing) {
	let at_end = rests_at_end(timing);
	for track in tracks {
		if travel(track.property) {
			let rest = if at_end {
				track.frames.last()
			} else {
				track.frames.first()
			};
			let value = rest.and_then(|f| f.value.clone());
			track.frames = vec![
				Frame { offset: 0.0, value: value.clone(), easing: TimingFunction::Linear },
				Frame { offset: 1.0, value, easing: TimingFunction::Linear },
			];
		} else {
			for frame in &mut track.frames {
				frame.easing = calm(frame.easing);
			}
		}
	}
}

/// Whether an effect timed by `timing` comes to rest on its last keyframe
/// (offset 1) rather than its first: where its last iteration ends for a
/// finite one (a fractional end rounds to the nearer keyframe), where its
/// first starts for an endless one.
fn rests_at_end(timing: &Timing) -> bool {
	let iterations = timing.iterations.max(0.0);
	let (iteration, progress) = if iterations.is_infinite() || iterations == 0.0 {
		(0.0, 0.0)
	} else {
		let last = iterations.ceil() - 1.0;
		let fraction = iterations - last;
		(last, fraction)
	};
	let odd = iteration.rem_euclid(2.0) == 1.0;
	let forwards = match timing.direction {
		Direction::Normal => true,
		Direction::Reverse => false,
		Direction::Alternate => !odd,
		Direction::AlternateReverse => odd,
	};
	let directed = if forwards { progress } else { 1.0 - progress };
	directed >= 0.5
}

/// Parses keyframe text for `property` (shorthands expand) after substituting
/// `var()` and picking `light-dark()` from the element's `style`. `None` too
/// when a scoped sheet gave it a `url()`: `confined` says whether the text
/// is a scoped sheet's own ([`crate::style::confinement_allows`]).
pub fn resolve(
	property: Property,
	text: &str,
	style: &ComputedStyle,
	confined: bool,
) -> Option<Vec<(Property, Value)>> {
	let under = |vars: &crate::style::Vars| {
		let lookup = |name: &str| vars.get(name).map(|v| String::from(&**v));
		css::resolve_unresolved(property, text, &lookup, style.scheme()).ok()
	};
	under(&style.vars).filter(|list| {
		crate::style::confinement_allows(confined, list, &style.vars, |trusted| under(trusted))
	})
}
