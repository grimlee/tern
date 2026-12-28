//! `Element.animate()`-style animations with playback control.

use smallvec::SmallVec;

use super::{
	AnimControl, AnimId, AnimPlayState, Keyframe,
	effect::{
		Effect, Frame, Kind, Track, close_track, keyframe_property, push_frame, reduce_tracks,
		resolve,
	},
	next_id, refresh_with_clock,
	timing::Timing,
};
use crate::{
	ComputedStyle, Document, NodeId,
	css::{DeclValue, TimingFunction},
};

/// Animation ticks a deferred start waits ([`Document::anim_defer_start`]):
/// the frame drawing the change (it holds the first value), then the one
/// starting the clock. The second also holds it, but on a cheap frame.
const DEFER_TICKS: u8 = 2;

impl Document {
	/// Starts a WAAPI-style animation on `node` at the current time (the first
	/// frame already shows it). Keyframes without an offset are spaced evenly
	/// between their neighbors; a keyframe's easing applies to the segment
	/// that follows it; properties missing from the first or last keyframe
	/// animate from/to the underlying value. Bindings and authored `var()`
	/// references snapshot the node's style here. Composites above CSS
	/// transitions and animations and above earlier `animate()` calls.
	///
	/// Under reduced motion ([`Document::reduced_motion`]) it plays in reduced
	/// motion's form, as CSS animations do: travel holds the keyframe the
	/// effect rests on, a finite run lasts at most 150 ms, springs lose their
	/// bounce ([`super`]). Callers that already chose their reduced-motion
	/// form use [`Self::animate_exact`].
	pub fn animate(&mut self, node: NodeId, keyframes: Vec<Keyframe>, timing: Timing) -> AnimId {
		let reduce = self.reduced_motion;
		self.start_waapi(node, keyframes, timing, reduce)
	}

	/// [`Self::animate`] played exactly as given, reduced motion or not: for
	/// callers that check [`Document::reduced_motion`] and pick their own
	/// reduced form (kit motion's short fades, a spring settled at once).
	pub fn animate_exact(
		&mut self,
		node: NodeId,
		keyframes: Vec<Keyframe>,
		timing: Timing,
	) -> AnimId {
		self.start_waapi(node, keyframes, timing, false)
	}

	/// Starts a WAAPI animation, in reduced motion's form when `reduce`.
	fn start_waapi(
		&mut self,
		node: NodeId,
		keyframes: Vec<Keyframe>,
		timing: Timing,
		reduce: bool,
	) -> AnimId {
		crate::style::resolve_deferred(self, node);
		let id = AnimId(next_id(&mut self.anim.next_id));
		let Some(n) = self.nodes.get_mut(node) else {
			return id;
		};
		let tracks = tracks(keyframes, &n.style.base);
		let mut effect = Effect::new(id.0, Kind::Waapi, timing, tracks, self.now);
		if reduce {
			effect.reduce();
		}
		n.anim.play_mut().effects.push(effect);
		self.anim.waapi.insert(id, node);
		self.anim_sweep_ids();
		self.anim_refresh(node, false);
		id
	}

	/// Holds animation `id` where it is until the document has drawn a frame
	/// showing it, then runs it on from there (WAAPI's pending start: its
	/// clock starts on the frame after, the second animation tick). For a
	/// motion revealing a change that the next frame pays for (a relayout
	/// of what it uncovers): the motion starts once that frame is out
	/// instead of skipping the time it took. A pause, seek, play or finish
	/// ends the wait.
	///
	/// # Example
	///
	/// ```ignore
	/// let reveal = doc.animate(card, keyframes, timing);
	/// doc.anim_defer_start(reveal);
	/// ```
	pub fn anim_defer_start(&mut self, id: AnimId) {
		self.anim_control(id, |e, now| e.defer(now, DEFER_TICKS));
	}

	/// Swaps animation `id`'s keyframes for `keyframes`, read as
	/// [`Self::animate`] reads them (WAAPI `KeyframeEffect.setKeyframes()`).
	/// Its timing, current time, play state, a deferred start and its
	/// [`crate::Document::on_finish`] callbacks stay: a motion whose destination
	/// moved on the way goes on from where it is in its run, to the new one.
	pub fn anim_set_keyframes(&mut self, id: AnimId, keyframes: Vec<Keyframe>) {
		let Some(node) = self.anim_node(id) else {
			return;
		};
		crate::style::resolve_deferred(self, node);
		let Some(n) = self.nodes.get(node) else {
			return;
		};
		let mut tracks = tracks(keyframes, &n.style.base);
		self.anim_control(id, |e, _| {
			if e.reduced {
				reduce_tracks(&mut tracks, &e.timing);
			}
			e.tracks = tracks;
		});
	}

	/// Pauses an effect (a WAAPI or CSS animation, a CSS transition) at its
	/// current time. A CSS animation then ignores `animation-play-state`.
	pub fn anim_pause(&mut self, id: AnimId) {
		self.anim_control_all(&[(id, AnimControl::Pause)]);
	}

	/// Resumes a paused effect; a finished one (with fill) restarts from 0.
	/// A CSS animation then ignores `animation-play-state`.
	pub fn anim_play(&mut self, id: AnimId) {
		self.anim_control_all(&[(id, AnimControl::Play)]);
	}

	/// Sets an effect's current time in ms (delay included), keeping its
	/// paused state. Seeking to or past the end finishes it.
	pub fn anim_seek(&mut self, id: AnimId, ms: f64) {
		self.anim_control_all(&[(id, AnimControl::Seek(ms))]);
	}

	/// Removes an effect without finishing it (no finish notification). A
	/// canceled transition shows its end value at once; a canceled CSS
	/// animation stays idle until its `animation-name` changes.
	pub fn anim_cancel(&mut self, id: AnimId) {
		self.anim_control_all(&[(id, AnimControl::Cancel)]);
	}

	/// Jumps an animation to its end and finishes it (reported by
	/// [`Document::take_finished`]). Infinite animations cannot finish and are
	/// left unchanged, as `finish()` throws for them in the DOM.
	pub fn anim_finish(&mut self, id: AnimId) {
		self.anim_control(id, |e, now| {
			let end = e.timing.end_time();
			if end.is_finite() {
				e.paused = false;
				e.finished = false;
				e.hold = Some(end);
				e.pending = 0;
				e.start = now - end;
			}
		});
	}

	/// The play state, or `None` once the animation is gone (canceled,
	/// finished without fill, replaced by a later filling animation on the same
	/// properties, or its node was removed).
	pub fn anim_state(&self, id: AnimId) -> Option<AnimPlayState> {
		Some(self.anim_effect(id)?.play_state(self.now))
	}

	/// Current time in ms since the animation's start (delay included), frozen
	/// while paused and clamped to the end once finished.
	pub fn anim_current_time(&self, id: AnimId) -> Option<f64> {
		Some(self.anim_effect(id)?.current_time(self.now))
	}

	/// End time in ms: delay plus duration × iterations (infinite for infinite
	/// iterations).
	pub fn anim_duration(&self, id: AnimId) -> Option<f64> {
		self.anim_effect(id).map(|e| e.timing.end_time())
	}

	/// Whether an animation has finished and not yet been delivered.
	pub(crate) const fn has_finished(&self) -> bool {
		!self.anim.finished.is_empty()
	}

	/// Animations that finished since the last call, in finish order (for
	/// `onfinish`-style callbacks).
	pub fn take_finished(&mut self) -> Vec<AnimId> {
		std::mem::take(&mut self.anim.finished)
	}

	/// The live effect for `id` (not canceled).
	fn anim_effect(&self, id: AnimId) -> Option<&Effect> {
		let node = self.anim_node(id)?;
		self
			.nodes
			.get(node)?
			.anim
			.effects()
			.iter()
			.find(|e| e.id == id.0 && !e.canceled)
	}

	/// Applies `f` to the live effect `id`, then re-samples its node.
	fn anim_control(&mut self, id: AnimId, f: impl FnOnce(&mut Effect, f64)) {
		let Some(node) = self.anim_node(id) else {
			return;
		};
		let now = self.now;
		let Some(n) = self.nodes.get_mut(node) else {
			self.anim.waapi.remove(&id);
			return;
		};
		let Some(effect) = n
			.anim
			.effects_mut()
			.iter_mut()
			.find(|e| e.id == id.0 && !e.canceled)
		else {
			self.anim.waapi.remove(&id);
			return;
		};
		f(effect, now);
		self.anim_refresh(node, false);
	}

	/// Re-samples `node` at the current time and marks it when its overlay
	/// changed.
	pub(super) fn anim_refresh(&mut self, node: NodeId, exact: bool) {
		let changed =
			refresh_with_clock(&mut self.nodes, &mut self.anim, self.now, node, None, exact).changed;
		if changed {
			self.mark_animated(node);
		}
	}

	/// Drops id-map entries of removed nodes, amortized over insertions.
	fn anim_sweep_ids(&mut self) {
		if self.anim.waapi.len() <= self.anim.sweep_at {
			return;
		}
		let nodes = &self.nodes;
		self.anim.waapi.retain(|id, node| {
			nodes
				.get(*node)
				.is_some_and(|n| n.anim.effects().iter().any(|e| e.id == id.0))
		});
		self.anim.sweep_at = self.anim.waapi.len() * 2 + 64;
	}
}

/// Builds property tracks from WAAPI keyframes, computing missing offsets.
fn tracks(keyframes: Vec<Keyframe>, style: &ComputedStyle) -> Vec<Track> {
	let offsets = offsets(&keyframes);
	let mut tracks = Vec::new();
	for (keyframe, offset) in keyframes.into_iter().zip(offsets) {
		let easing = keyframe.easing.unwrap_or(TimingFunction::Linear);
		let mut accept = |property, value| {
			let longhand = style.physical_property(property);
			if keyframe_property(longhand) {
				push_frame(&mut tracks, longhand, Frame { offset, value: Some(value), easing });
			}
		};
		for decl in keyframe.props {
			match decl.value {
				DeclValue::Value(value) => accept(decl.property, value),
				DeclValue::Bound(binding) => {
					if let Some(value) = style.resolve_binding(&binding) {
						accept(decl.property, value);
					}
				},
				DeclValue::Unresolved(raw) => {
					// Set by the host's script: never a scoped sheet's own text.
					let resolved = resolve(decl.property, &raw, style, false);
					for (property, value) in resolved.unwrap_or_default() {
						accept(property, value);
					}
				},
				DeclValue::Custom { .. } => {},
			}
		}
	}
	for track in &mut tracks {
		close_track(track, TimingFunction::Linear);
	}
	tracks.sort_by_key(|t| t.property);
	tracks
}

/// Computed keyframe offsets (Web Animations 1 §"Calculating computed keyframe
/// offsets"): the first defaults to 0, the last to 1, and runs of missing
/// offsets are spaced evenly between their neighbors.
fn offsets(keyframes: &[Keyframe]) -> SmallVec<[f64; 4]> {
	let n = keyframes.len();
	let mut out = SmallVec::with_capacity(n);
	let Some(first) = keyframes.first() else {
		return out;
	};
	// A single unspecified keyframe is the *last* one.
	out.push(f64::from(first.offset.unwrap_or(if n == 1 { 1.0 } else { 0.0 })));
	let mut prev = 0;
	for (i, frame) in keyframes.iter().enumerate().skip(1) {
		if frame.offset.is_none() && i + 1 != n {
			continue;
		}
		let start = out[prev];
		let end = f64::from(frame.offset.unwrap_or(1.0));
		let gap = i - prev;
		for k in 1..gap {
			out.push(start + (end - start) * k as f64 / gap as f64);
		}
		out.push(end);
		prev = i;
	}
	out
}
