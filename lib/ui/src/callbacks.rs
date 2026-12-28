//! Deferred document callbacks: node-owned timers and animation-finish
//! callbacks (`animation.onfinish`), both on document time.
//!
//! Callbacks receive the document mutably, like event handlers. They run in
//! [`Document::run_callbacks`], which the host calls once per frame after
//! [`crate::Document::update`].

use stencil_hash::HashMap;
use stencil_thread::Wake;

use crate::{Document, NodeId, SiteKey, anim::AnimId};

/// Handle returned by [`Document::after_for`]. Pass it with the same owner
/// to [`Document::cancel_timer_for`] to cancel the timer early.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TimerId(u64);

/// A boxed one-shot document callback.
type Callback = Box<dyn FnOnce(&mut Document)>;

/// A worker-result callback; `true` once handled.
type WorkCallback = Box<dyn FnMut(&mut Document) -> bool>;

/// A boxed callback taking a screenshot ([`Document::screenshot`]).
#[cfg(feature = "capture")]
type ShotCallback = Box<dyn FnOnce(&mut Document, crate::gfx::Image)>;

/// Document-only work, indexed by its owner's generational ID. Scheduler
/// snapshots contain only IDs, never callback captures that could outlive
/// an unmount in an earlier callback.
#[derive(Default)]
pub(crate) struct ScopedCallbacks {
	next:   u64,
	// A suspended document can resume with many due timers on one owner.
	// Dispatch in deadline order without searching that owner's list per ID.
	timers: HashMap<NodeId, HashMap<u64, (f64, Callback)>>,
	work:   HashMap<NodeId, Vec<(u64, WorkCallback)>>,
	/// Post-layout effects ([`Document::after_layout`]).
	layout: HashMap<NodeId, Vec<(u64, Callback)>>,
}

impl ScopedCallbacks {
	fn id(&mut self) -> u64 {
		let id = self.next;
		self.next += 1;
		id
	}

	pub(crate) fn remove(&mut self, node: NodeId) {
		if !self.timers.is_empty() {
			self.timers.remove(&node);
		}
		if !self.work.is_empty() {
			self.work.remove(&node);
		}
		if !self.layout.is_empty() {
			self.layout.remove(&node);
		}
	}

	fn due(&self) -> impl Iterator<Item = f64> + '_ {
		self
			.timers
			.values()
			.flat_map(|timers| timers.values().map(|(due, _)| *due))
	}

	fn take_timer(&mut self, owner: NodeId, id: u64) -> Option<Callback> {
		let timers = self.timers.get_mut(&owner)?;
		let (_, f) = timers.remove(&id)?;
		if timers.is_empty() {
			self.timers.remove(&owner);
		}
		Some(f)
	}
}

/// A node's pending debounced timers, one per site.
struct Debounces(smallvec::SmallVec<[(SiteKey, TimerId); 2]>);

impl Debounces {
	fn take(&mut self, site: SiteKey) -> Option<TimerId> {
		let at = self.0.iter().position(|(s, _)| *s == site)?;
		Some(self.0.swap_remove(at).1)
	}
}

impl Document {
	/// Restarts this call site's timer on `owner`, releasing any superseded
	/// callback: the type of the closure written there names the timer, so
	/// distinct calls on the same node are independent and no marker type is
	/// needed. (Not its source location: shipped builds redact those, which
	/// makes them all equal.) Calls that pass the same closure or function
	/// pointer type but want timers of their own name them with
	/// [`Self::debounce_at`].
	pub fn debounce<F: FnOnce(&mut Document) + 'static>(&mut self, owner: NodeId, ms: f64, f: F) {
		self.debounce_at(owner, SiteKey::of::<F>(), ms, f);
	}

	/// [`Self::debounce`] for the timer `site` names on `owner`. The site
	/// is free again as its callback starts, so the callback may restart
	/// it; removing `owner` cancels it with its captures.
	pub fn debounce_at(
		&mut self,
		owner: NodeId,
		site: SiteKey,
		ms: f64,
		f: impl FnOnce(&mut Document) + 'static,
	) {
		if !self.contains(owner) {
			return;
		}
		if let Some(old) = self
			.state_mut::<Debounces>(owner)
			.and_then(|d| d.take(site))
		{
			self.cancel_timer_for(owner, old);
		}
		let timer = self.after_for(owner, ms, move |doc| {
			if let Some(pending) = doc.state_mut::<Debounces>(owner) {
				pending.take(site);
			}
			f(doc);
		});
		if let Some(pending) = self.state_mut::<Debounces>(owner) {
			pending.0.push((site, timer));
		} else {
			self.set_state(owner, Debounces(smallvec::smallvec![(site, timer)]));
		}
	}

	/// Runs `f` once document time advances `ms` past now. Removing `owner`
	/// cancels the timer and releases its captures immediately.
	pub fn after_for(
		&mut self,
		owner: NodeId,
		ms: f64,
		f: impl FnOnce(&mut Document) + 'static,
	) -> TimerId {
		let id = self.states.tasks.id();
		if self.contains(owner) {
			self
				.states
				.tasks
				.timers
				.entry(owner)
				.or_default()
				.insert(id, (self.now + ms.max(0.), Box::new(f)));
		}
		TimerId(id)
	}

	/// Cancels a pending timer started by [`Self::after_for`] on `owner`.
	/// Does nothing if the owner differs or the timer already ran.
	pub fn cancel_timer_for(&mut self, owner: NodeId, timer: TimerId) {
		self.states.tasks.take_timer(owner, timer.0);
	}

	/// Polls worker results on driver wakes until `f` returns true. The
	/// worker may wake the host via [`Self::work_wake`]; its UI subscription is
	/// released even if the worker has not produced anything on unmount.
	pub fn after_work_for(&mut self, owner: NodeId, f: impl FnMut(&mut Document) -> bool + 'static) {
		if self.contains(owner) {
			let id = self.states.tasks.id();
			self
				.states
				.tasks
				.work
				.entry(owner)
				.or_default()
				.push((id, Box::new(f)));
		}
	}

	/// Delivers each message `rx` receives to `f` while `owner` lives:
	/// drained on the frame after a wake, so the producer calls the returned
	/// wake after sending. Unmounting `owner` drops the receiver; a
	/// disconnected channel ends the subscription after its last message.
	pub fn receive<T: 'static>(
		&mut self,
		owner: NodeId,
		rx: flume::Receiver<T>,
		mut f: impl FnMut(&mut Document, T) + 'static,
	) -> Wake {
		self.after_work_for(owner, move |doc| {
			loop {
				match rx.try_recv() {
					Ok(message) => f(doc, message),
					Err(flume::TryRecvError::Empty) => return false,
					Err(flume::TryRecvError::Disconnected) => return true,
				}
				if !doc.contains(owner) {
					return true;
				}
			}
		});
		self.work_wake()
	}

	/// Runs `f` once after the next layout, before that frame paints: for
	/// what needs final geometry (revealing, refocusing, measuring). It runs
	/// in [`Document::finish_layout`]; removing `owner` first cancels it.
	pub fn after_layout(&mut self, owner: NodeId, f: impl FnOnce(&mut Document) + 'static) {
		if !self.contains(owner) {
			return;
		}
		let id = self.states.tasks.id();
		self
			.states
			.tasks
			.layout
			.entry(owner)
			.or_default()
			.push((id, Box::new(f)));
		let now = self.now;
		self.wake_at(now);
	}

	/// Runs the post-layout effects registered before this call, in
	/// registration order; effects they register wait for the next layout.
	/// Returns whether any ran.
	pub(crate) fn run_layout_effects(&mut self) -> bool {
		if self.states.tasks.layout.is_empty() {
			return false;
		}
		let mut due: smallvec::SmallVec<[(u64, NodeId); 8]> = self
			.states
			.tasks
			.layout
			.iter()
			.flat_map(|(&owner, fs)| fs.iter().map(move |(id, _)| (*id, owner)))
			.collect();
		due.sort_unstable_by_key(|&(id, _)| id);
		for (id, owner) in due {
			// An earlier effect may have removed this owner, or this effect.
			let Some(fs) = self.states.tasks.layout.get_mut(&owner) else {
				continue;
			};
			let Some(i) = fs.iter().position(|(k, _)| *k == id) else {
				continue;
			};
			let (_, f) = fs.remove(i);
			if fs.is_empty() {
				self.states.tasks.layout.remove(&owner);
			}
			f(self);
		}
		true
	}

	fn run_scoped_work(&mut self) {
		if self.states.tasks.work.is_empty() {
			return;
		}
		let mut work: smallvec::SmallVec<[_; 8]> = self
			.states
			.tasks
			.work
			.iter()
			.flat_map(|(&owner, fs)| fs.iter().map(move |(id, _)| (owner, *id)))
			.collect();
		// Producers must settle before consumers even after a receiver was
		// reinserted or its owner moved between hash buckets.
		work.sort_unstable_by_key(|&(_, id)| id);
		for (owner, id) in work {
			let Some(fs) = self.states.tasks.work.get_mut(&owner) else {
				continue;
			};
			let Some(i) = fs.iter().position(|(k, _)| *k == id) else {
				continue;
			};
			let (_, mut f) = fs.swap_remove(i);
			if fs.is_empty() {
				self.states.tasks.work.remove(&owner);
			}
			if !f(self) && self.contains(owner) {
				self
					.states
					.tasks
					.work
					.entry(owner)
					.or_default()
					.push((id, f));
			}
		}
	}
}

/// Document-wide work, animation finish and capture callbacks.
#[derive(Default)]
pub(crate) struct Callbacks {
	/// Results to apply on a frame without scheduling frames while they run.
	work:     Vec<WorkCallback>,
	/// Incremental work and the last host refresh on which it ran.
	refresh:  Vec<(u64, WorkCallback)>,
	/// Callbacks waiting for WAAPI animations to finish.
	finish:   HashMap<AnimId, Vec<Callback>>,
	/// Changes waiting for an extension's frame capture
	/// ([`Document::after_capture`]).
	captured: Vec<Callback>,
	/// Callbacks waiting for a screenshot ([`Document::screenshot`]).
	#[cfg(feature = "capture")]
	shots:    Vec<ShotCallback>,
}

impl Document {
	/// Installs the driver's wake for callbacks that wait for worker results.
	pub fn set_work_wake(&mut self, wake: Wake) {
		self.work_wake.set(wake);
	}

	/// Wakes this document for a frame when work arrives from another thread.
	pub fn work_wake(&self) -> Wake {
		Wake::Later(self.work_wake.clone())
	}

	/// Tries `f` on frames until it returns `true`. The worker must wake
	/// the document when its result arrives; waiting alone requests no frames.
	pub fn after_work(&mut self, f: impl FnMut(&mut Document) -> bool + 'static) {
		self.callbacks.work.push(Box::new(f));
	}

	/// Runs `f` on every host refresh from the next one on until it returns
	/// `true`; frames keep coming while it runs.
	///
	/// The document's `requestAnimationFrame`: per-frame motion CSS cannot
	/// express (a counter following a progress bar) reads the frame's
	/// document time ([`Document::now`], ms since the first frame, the clock
	/// CSS animations run on) and writes the DOM, the frame's layout and
	/// paint seeing the writes; it returns `true` once the motion ends.
	/// Write it as a function of `doc.now`: it can run twice at one time.
	/// Unlike timers, it keeps running while the document timeline is
	/// frozen (`doc.now` then holds still); input and forced layout cannot
	/// spend the same refresh twice.
	pub fn on_refresh(&mut self, f: impl FnMut(&mut Document) -> bool + 'static) {
		let stamp = self.refresh_stamp();
		self.callbacks.refresh.push((stamp, Box::new(f)));
		let now = self.now;
		self.wake_at(now);
	}

	/// Whether paced item binding or an incremental callback needs another
	/// host refresh, even when the document's animation timeline is still.
	pub fn refresh_pending(&self) -> bool {
		self.item_frame_pending() || !self.callbacks.refresh.is_empty()
	}

	/// Runs `f` when the WAAPI animation `anim` finishes. Dropped if the
	/// animation is canceled instead.
	pub fn on_finish(&mut self, anim: AnimId, f: impl FnOnce(&mut Document) + 'static) {
		self
			.callbacks
			.finish
			.entry(anim)
			.or_default()
			.push(Box::new(f));
	}

	/// Document time (ms) of the earliest timer ([`Document::after_for`],
	/// [`Document::wake_at`]), paint or animation sample, the focused field's
	/// next caret blink, the tooltip delay
	/// ([`crate::input::InputState::tooltip_due`]), a held touch's long
	/// press ([`crate::input::InputState::long_press_due`]) and the end of a
	/// hover aim's patience ([`crate::input::InputState::aim_due`]).
	pub fn next_timer_due(&self) -> Option<f64> {
		self.timer_due_with(self.wake)
	}

	/// Earliest app or input deadline, excluding internal motion samples.
	pub fn next_app_timer_due(&self) -> Option<f64> {
		self.timer_due_with(self.app_wake())
	}

	fn timer_due_with(&self, wake: Option<f64>) -> Option<f64> {
		self
			.states
			.tasks
			.due()
			.chain(wake)
			.chain(crate::input::caret_due(self))
			.chain(self.input.tooltip_due())
			.chain(self.input.long_press_due())
			.chain(self.input.aim_due())
			.reduce(f64::min)
	}

	/// Runs `then` once no extension waits for a paint to capture the frame
	/// ([`crate::ElementExtension::capture_pending`]), in the first
	/// [`Document::run_callbacks`] after that paint: the change a screen
	/// transition requested just now uncovers.
	pub fn after_capture(&mut self, then: impl FnOnce(&mut Document) + 'static) {
		self.callbacks.captured.push(Box::new(then));
	}

	/// Takes a screenshot of the document as the next paint shows it, laid
	/// out by `compose` ([`crate::screenshot`];
	/// [`crate::screenshot::Capture::plain`] for the viewport alone), and
	/// runs `then` with it (in the following [`Document::run_callbacks`]).
	/// Native only: on the web `then` never runs.
	#[cfg(feature = "capture")]
	pub fn screenshot(
		&mut self,
		compose: impl FnOnce(crate::screenshot::Capture) -> crate::screenshot::Composed + 'static,
		then: impl FnOnce(&mut Document, crate::gfx::Image) + 'static,
	) {
		if cfg!(wasm) {
			return;
		}
		self.request_screenshot(compose);
		self.callbacks.shots.push(Box::new(then));
	}

	/// Whether a frame can deliver callbacks or queued input events now.
	pub fn frame_callbacks_pending(&self) -> bool {
		self.has_finished()
			|| self.item_frame_due()
			|| self
				.callbacks
				.refresh
				.iter()
				.any(|(at, _)| *at != self.refresh_stamp())
			|| !self.callbacks.captured.is_empty()
			|| self.shots_pending()
			|| self.snapshot_callbacks.pending()
			|| crate::input::callbacks_pending(self)
			|| self.states.tasks.due().any(|at| at <= self.now)
	}

	/// Whether any timer, finish, capture or screenshot callback is pending.
	pub fn has_callbacks(&self) -> bool {
		!self.states.tasks.timers.is_empty()
			|| !self.callbacks.refresh.is_empty()
			|| !self.callbacks.finish.is_empty()
			|| !self.callbacks.captured.is_empty()
			|| self.shots_pending()
			|| self.snapshot_callbacks.pending()
	}

	/// Whether a screenshot callback waits ([`Self::screenshot`]).
	#[cfg(feature = "capture")]
	const fn shots_pending(&self) -> bool {
		!self.callbacks.shots.is_empty()
	}

	/// Whether a screenshot callback waits: never without `capture`.
	#[cfg(not(feature = "capture"))]
	const fn shots_pending(&self) -> bool {
		false
	}

	/// Applies what workers delivered to the document's node-owned work
	/// ([`Document::after_work_for`], [`Document::receive`]) and delivers
	/// the actions it emitted. Advances no clock, timer, animation or paint,
	/// and leaves [`Document::after_work`] to frames, so a driver calls it on
	/// every wake, frames or not (a hidden macOS window gets none);
	/// [`Document::run_callbacks`] starts with it.
	pub fn drain_work(&mut self) {
		self.run_scoped_work();
		crate::component::deliver_actions(self);
	}

	/// Runs ready worker callbacks, finish callbacks and timers once per frame
	/// after `update`.
	///
	/// After workers, finish callbacks of animations that finished since the
	/// last call run, then every timer due at the current document time (in
	/// due order, ties in creation order), then the document's due input timer
	/// (a held touch's long press) and the events `update` queued (Scroll
	/// events of momentum, snap and smooth scrolls). Timers created by these
	/// callbacks run on a later call even when already due, like DOM tasks.
	/// Returns whether callbacks that request frames remain pending. Worker
	/// callbacks wait for a wake.
	pub fn run_callbacks(&mut self) -> bool {
		self.drain_work();
		if !self.callbacks.work.is_empty() {
			let mut work = std::mem::take(&mut self.callbacks.work);
			work.retain_mut(|f| !f(self));
			work.append(&mut self.callbacks.work);
			self.callbacks.work = work;
			crate::component::deliver_actions(self);
		}
		if !self.callbacks.refresh.is_empty() {
			let stamp = self.refresh_stamp();
			let mut refresh = std::mem::take(&mut self.callbacks.refresh);
			refresh.retain_mut(|(last, f)| {
				if *last == stamp {
					return true;
				}
				*last = stamp;
				!f(self)
			});
			refresh.append(&mut self.callbacks.refresh);
			self.callbacks.refresh = refresh;
		}
		let finished = self.take_finished();
		for anim in finished {
			let Some(list) = self.callbacks.finish.remove(&anim) else {
				continue;
			};
			for f in list {
				f(self);
			}
		}
		if !self.callbacks.finish.is_empty() {
			let mut finish = std::mem::take(&mut self.callbacks.finish);
			finish.retain(|anim, _| self.anim_state(*anim).is_some());
			for (anim, mut list) in self.callbacks.finish.drain() {
				finish.entry(anim).or_default().append(&mut list);
			}
			self.callbacks.finish = finish;
		}
		let mut due = smallvec::SmallVec::<[(f64, u64, NodeId); 8]>::new();
		for (&owner, timers) in &self.states.tasks.timers {
			for (&id, (at, _)) in timers {
				if *at <= self.now {
					due.push((*at, id, owner));
				}
			}
		}
		due.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
		for (_, id, owner) in due {
			// An earlier callback or action may have canceled this timer or
			// removed its owner.
			if let Some(f) = self.states.tasks.take_timer(owner, id) {
				f(self);
				crate::component::deliver_actions(self);
			}
		}
		if !crate::extension::capture_pending(self) {
			for f in std::mem::take(&mut self.callbacks.captured) {
				f(self);
			}
		}
		#[cfg(feature = "capture")]
		if let Some(image) = self.take_screenshot() {
			for f in std::mem::take(&mut self.callbacks.shots) {
				f(self, image.clone());
			}
		}
		crate::snapshot::run_callbacks(self);
		crate::input::run_due(self);
		self.settle_items();
		self.item_frame_pending() || self.has_callbacks()
	}
}
