//! Every effect on the document, for inspection (the devtools' Animations
//! drawer): [`Document::animations`] lists CSS transitions, `@keyframes`
//! animations and `animate()` animations alike, and
//! [`Document::anim_control_all`] pauses, plays, seeks or cancels any of
//! them by id. While [`Document::anim_retain_finished`] is on, finished
//! transitions stay listed and a control brings one back, as an inspector
//! replays a hover's transition after it ended.

use stencil_hash::HashMap;

use super::{
	AnimId,
	effect::{Effect, Kind},
};
#[cfg(feature = "inspect")]
use super::{AnimPlayState, Timing};
#[cfg(feature = "inspect")]
use crate::css::{Property, TimingFunction};
use crate::{Document, NodeId};

/// What started an effect.
#[cfg(feature = "inspect")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnimKind {
	/// A CSS transition.
	Transition {
		/// The transitioned property.
		property: Property,
	},
	/// A CSS `@keyframes` animation.
	Css {
		/// Its `animation-name`.
		name: String,
	},
	/// An [`Document::animate`] animation.
	Waapi,
}

/// One effect as [`Document::animations`] lists it.
#[cfg(feature = "inspect")]
#[derive(Clone, Debug, PartialEq)]
pub struct AnimInfo {
	/// Its id: every control method takes it, whatever the kind.
	pub id:         AnimId,
	/// The animated element.
	pub node:       NodeId,
	/// What started it.
	pub kind:       AnimKind,
	/// Timeline time (ms) at which its local time was 0 when its clock last
	/// started (a resume or seek moves it).
	pub start:      f64,
	/// Delay, duration, iterations, direction and fill (ms).
	pub timing:     Timing,
	/// Its easing as authored: the transition's or animation's timing
	/// function (a CSS animation's default keyframe easing), WAAPI's effect
	/// easing.
	pub easing:     TimingFunction,
	/// Current time in ms (delay included): frozen while paused, clamped to
	/// the end once finished.
	pub current:    f64,
	/// Eased iteration progress, `None` outside the active interval without
	/// fill.
	pub progress:   Option<f64>,
	/// Running, paused or finished.
	pub state:      AnimPlayState,
	/// The animated longhands, sorted.
	pub properties: Vec<Property>,
}

#[cfg(feature = "inspect")]
impl AnimInfo {
	/// Local time (ms) at which it ends: delay plus every iteration
	/// (infinite for infinite iterations).
	pub fn end(&self) -> f64 {
		self.timing.end_time()
	}
}

/// What [`Document::anim_control_all`] does to one effect.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AnimControl {
	/// Pause at the current time ([`Document::anim_pause`]).
	Pause,
	/// Resume; at or past the end, restart from 0 ([`Document::anim_play`]).
	Play,
	/// Set the current time in ms, delay included, keeping the paused state
	/// ([`Document::anim_seek`]).
	Seek(f64),
	/// Remove without finishing ([`Document::anim_cancel`]).
	Cancel,
}

impl Document {
	/// Keeps finished CSS transitions (the latest 512) for
	/// [`Document::animations`] and the controls while `on`; off drops
	/// them. Kept transitions apply no value until a control brings them
	/// back.
	#[cfg(feature = "inspect")]
	pub fn anim_retain_finished(&mut self, on: bool) {
		match (on, &self.anim.retired) {
			(true, None) => self.anim.retired = Some(std::collections::VecDeque::new()),
			(false, Some(_)) => self.anim.retired = None,
			_ => {},
		}
	}

	/// Every effect on elements attached to the document — running, paused
	/// or filling, and finished transitions while
	/// [`Document::anim_retain_finished`] is on — ordered by start time,
	/// then id. Canceled CSS animations are left out.
	#[cfg(feature = "inspect")]
	pub fn animations(&self) -> Vec<AnimInfo> {
		let now = self.now;
		let mut out = Vec::new();
		for (node, effect) in self.anim.retired.iter().flatten() {
			if self.nodes.contains_key(*node) && self.is_attached(*node) {
				out.push(info(effect, *node, now));
			}
		}
		for &node in &self.anim.effect_nodes {
			let Some(n) = self.nodes.get(node) else {
				continue;
			};
			if n.anim.effects().iter().all(|e| e.canceled) || !self.is_attached(node) {
				continue;
			}
			let live = n.anim.effects().iter().filter(|e| !e.canceled);
			out.extend(live.map(|e| info(e, node, now)));
		}
		out.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.id.cmp(&b.id)));
		out
	}

	/// Applies each control to its effect, whatever its kind (a WAAPI or
	/// CSS animation, a CSS transition), then re-samples the touched
	/// elements once. Ids no longer alive are skipped. Playing or pausing a
	/// CSS animation makes it ignore `animation-play-state` from then on;
	/// any control but [`AnimControl::Cancel`] brings a canceled one back,
	/// or a kept finished transition.
	pub fn anim_control_all(&mut self, controls: &[(AnimId, AnimControl)]) {
		let mut owners = self.anim_owners(controls);
		let now = self.now;
		let mut touched = Vec::new();
		for &(id, control) in controls {
			let owner = self
				.anim
				.waapi
				.get(&id)
				.or_else(|| owners.get(&id))
				.copied();
			let Some(node) = owner.or_else(|| self.anim_revive(id, control)) else {
				continue;
			};
			// A later control in the batch finds a revived transition here.
			owners.insert(id, node);
			let Some(at) = self
				.nodes
				.get(node)
				.and_then(|n| n.anim.effects().iter().position(|e| e.id == id.0))
			else {
				self.anim.waapi.remove(&id);
				continue;
			};
			let Some(effects) = self.nodes[node].anim.held_effects() else {
				continue;
			};
			let effect = &mut effects[at];
			match control {
				AnimControl::Pause => take_control(effect, now).pause(now),
				AnimControl::Play => take_control(effect, now).play(now),
				AnimControl::Seek(ms) => take_control(effect, now).seek(now, ms),
				AnimControl::Cancel => match effect.kind {
					Kind::Css { .. } => {
						self.anim.motion.canceled(node, effect);
						effect.canceled = true;
						effect.controlled = true;
					},
					Kind::Transition { .. } => {
						let gone = effects.remove(at);
						self.anim.motion.canceled(node, &gone);
					},
					Kind::Waapi => {
						effects.remove(at);
						self.anim.waapi.remove(&id);
					},
				},
			}
			touched.push(node);
		}
		touched.sort_unstable();
		touched.dedup();
		for node in touched {
			self.anim_refresh(node, true);
		}
	}

	/// Puts kept finished transition `id` back on its element for
	/// `control` (a cancel just forgets it); returns the element.
	fn anim_revive(&mut self, id: AnimId, control: AnimControl) -> Option<NodeId> {
		let retired = self.anim.retired.as_mut()?;
		let at = retired.iter().position(|(_, e)| e.id == id.0)?;
		let (node, effect) = retired.remove(at)?;
		if control == AnimControl::Cancel {
			return None;
		}
		let effects = &mut self.nodes.get_mut(node)?.anim.play_mut().effects;
		effects.push(effect);
		effects.sort_by_key(Effect::order);
		Some(node)
	}

	/// The element holding effect `id`, canceled CSS animations included.
	pub(super) fn anim_node(&self, id: AnimId) -> Option<NodeId> {
		if let Some(&node) = self.anim.waapi.get(&id) {
			return Some(node);
		}
		self.anim.effect_nodes.iter().copied().find(|&node| {
			self
				.nodes
				.get(node)
				.is_some_and(|n| n.anim.effects().iter().any(|e| e.id == id.0))
		})
	}

	/// The elements holding the CSS effects among `controls` (WAAPI ones
	/// are in [`super::AnimState::waapi`]), found in one pass over the
	/// elements with effects.
	fn anim_owners(&self, controls: &[(AnimId, AnimControl)]) -> HashMap<AnimId, NodeId> {
		let mut owners = HashMap::default();
		if controls
			.iter()
			.all(|(id, _)| self.anim.waapi.contains_key(id))
		{
			return owners;
		}
		for &node in &self.anim.effect_nodes {
			let Some(n) = self.nodes.get(node) else {
				continue;
			};
			for e in n
				.anim
				.effects()
				.iter()
				.filter(|e| !matches!(e.kind, Kind::Waapi))
			{
				owners.insert(AnimId(e.id), node);
			}
		}
		owners
	}
}

/// Marks `effect` as controlled through the API, bringing a canceled CSS
/// animation back at local time 0 first.
fn take_control(effect: &mut Effect, now: f64) -> &mut Effect {
	if std::mem::take(&mut effect.canceled) {
		effect.start = now;
		effect.hold = None;
		effect.paused = false;
		effect.finished = false;
		effect.pending = 0;
	}
	effect.controlled = true;
	effect
}

/// `effect` on `node` as [`Document::animations`] lists it.
#[cfg(feature = "inspect")]
fn info(effect: &Effect, node: NodeId, now: f64) -> AnimInfo {
	let (kind, easing) = match &effect.kind {
		Kind::Transition { property, .. } => {
			(AnimKind::Transition { property: *property }, effect.timing.easing)
		},
		Kind::Css { name, easing, .. } => (AnimKind::Css { name: name.as_str().to_owned() }, *easing),
		Kind::Waapi => (AnimKind::Waapi, effect.timing.easing),
	};
	AnimInfo {
		id: AnimId(effect.id),
		node,
		kind,
		start: effect.start,
		timing: effect.timing,
		easing,
		current: effect.current_time(now),
		progress: effect.progress(now),
		state: effect.play_state(now),
		properties: effect.tracks.iter().map(|t| t.property).collect(),
	}
}
