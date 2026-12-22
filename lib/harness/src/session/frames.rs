//! World commands, waits, the virtual clock, frames and recording.

use super::*;

impl<A: Harness> Session<A> {
	/// Runs a world command and its settle; what it answers
	/// ([`crate::scenario::World::answer`]).
	pub(super) fn world(&mut self, world: &A::World) -> Result<Option<Value>, ExecError> {
		self.clock.trigger = self.clock.doc_now;
		loop {
			// Counted as input: the UI actions these hooks stand for are.
			let (start, cpu) = (Instant::now(), perf::thread_cpu_ms());
			let settle = world.run(&mut self.app)?;
			let answer = world.answer(&self.app);
			self.docs[0].slot.frame_state.invalidate();
			if self.profile.perf.is_some() {
				self.pacing.input_ms += ms_since(start);
				self.pacing.input_cpu += perf::thread_cpu_ms() - cpu;
			}
			self.pacing.wants = true;
			match settle {
				Settle::After(ms) => {
					if ms > 0.0 {
						self.advance(ms);
					} else {
						self.frame();
					}
					return Ok(answer);
				},
				Settle::Until { done, then } => {
					self.wait_for(|app| Awaiting::work(done(app)))?;
					self.advance(then);
					return Ok(answer);
				},
				Settle::Await { on, then } => {
					self.wait_for(on)?;
					self.advance(then);
					return Ok(answer);
				},
				Settle::Retry(ready) => self.wait_for(|app| Awaiting::work(ready(app)))?,
			}
		}
	}

	/// Waits until `on` answers [`Awaiting::Nothing`]. Background work is
	/// waited for in real time with virtual time standing still, a frame
	/// drawn after each result and every [`WORK_POLL`] besides: how long the
	/// work takes never shows. Only while a recording films the wait does
	/// virtual time follow the wall clock, to show the work at its real pace.
	/// The app's own clock ([`Awaiting::Clock`]) runs a frame at a time.
	pub(super) fn wait_for(&mut self, on: impl Fn(&A) -> Awaiting) -> Result<(), String> {
		let start = Instant::now();
		let mut last = start;
		// The first frame comes at once: what the command changed is laid out
		// before the work it set off answers (a new pane's shell is told its
		// size before it prints its first prompt).
		let mut first = true;
		loop {
			// Late dispatch, extension sampling and recording all borrow the
			// document again after layout. Give the app its resources back
			// before a predicate inspects it, even on a skipped frame.
			stencil_window::Doc::document_frame_done(&mut self.app);
			let step = match on(&self.app) {
				Awaiting::Nothing => return Ok(()),
				Awaiting::Clock => FRAME_MS,
				Awaiting::Work => {
					if !std::mem::take(&mut first) && self.wake.rx.recv_timeout(WORK_POLL).is_ok() {
						self.refresh();
					}
					if self.profile.recording.is_some() {
						ms_since(last).max(FRAME_MS)
					} else {
						0.0
					}
				},
			};
			if start.elapsed() > A::TIMEOUT {
				return Err(stencil_i18n::tr!("control.timeout", seconds = A::TIMEOUT.as_secs()));
			}
			last = Instant::now();
			self.advance(step);
		}
	}

	/// Applies pending wakes to every document.
	pub(super) fn poll_wakes(&mut self) {
		if self.wake.rx.try_recv().is_ok() {
			self.refresh();
		}
	}

	/// Between `serve`'s commands, as a window between inputs: virtual time
	/// follows the wall clock whenever something happens, background results
	/// (a pane's output, a finished fetch) are applied as they arrive,
	/// animations they start run on and timers fire when due. A shell waiting
	/// for the terminal's answer gets it while no command runs. Quiet
	/// stretches pass in one step, without frames.
	pub fn idle(&mut self) {
		let now = Instant::now();
		let at = *self.pacing.idle_at.get_or_insert(now);
		let elapsed = (now - at).as_secs_f64() * 1000.0;
		let mut woke = false;
		while self.wake.rx.try_recv().is_ok() {
			woke = true;
		}
		let due = self
			.app
			.next_timer_due()
			.is_some_and(|due| due <= self.clock.main.at(self.clock.doc_now + elapsed));
		if !woke && !due && !self.pacing.idle_more {
			return;
		}
		self.pacing.idle_at = Some(now);
		if woke {
			self.refresh();
		}
		let quiet = elapsed - FRAME_MS;
		if !self.pacing.idle_more && quiet > 0.0 {
			self.clock.now += quiet;
			stencil_time::clock::set_virtual(self.clock.now);
			if !self.clock.frozen {
				self.clock.doc_now += quiet;
			}
		}
		self.pacing.idle_more = self.advance(if self.pacing.idle_more {
			elapsed
		} else {
			FRAME_MS
		});
	}

	/// Refreshes every document.
	pub(super) fn refresh(&mut self) {
		while self.wake.rx.try_recv().is_ok() {}
		if let Some(perf) = &mut self.profile.perf {
			perf.woke();
		}
		for i in 0..self.docs.len() {
			if self.docs[i].parked {
				continue;
			}
			self.docs[i].slot.frame_state.invalidate();
			self.pane(i).refresh();
		}
		self.pacing.wants = true;
		self.deliver_queued();
	}

	/// Ends a turn that ran app code, as a window's turns end: delivers the
	/// events stencil-ui queued in every document (Focus, Blur, Input,
	/// Scroll, …) that nothing delivered yet. Input handling and a frame's
	/// update deliver what they queue; wakes, menu and system hooks and app
	/// code after the update do not. Without this, a later input's handlers
	/// would run before the events an earlier turn queued, and a stale Focus
	/// would reach its handlers after focus moved on. Returns whether a
	/// handler ran (the window then draws another frame).
	pub(super) fn deliver_queued(&mut self) -> bool {
		let mut ran = false;
		for i in 0..self.docs.len() {
			if self.docs[i].parked {
				continue;
			}
			if self.pane(i).dispatch_pending() {
				self.docs[i].slot.frame_state.invalidate();
				ran = true;
			}
		}
		self.pacing.wants |= ran;
		ran
	}

	/// Resumes the document timeline after `freeze-anims`.
	pub fn thaw(&mut self) {
		self.clock.frozen = false;
		self.apply_pace();
	}

	/// Advances virtual time by `ms` in 120 Hz frames (at least one frame),
	/// shortened to land on each frame a recording is due. Returns whether
	/// the last frame animated.
	pub(super) fn advance(&mut self, ms: f64) -> bool {
		let target = self.clock.now + ms.max(0.0);
		loop {
			let mut next = (self.clock.now + FRAME_MS).min(target);
			if let Some(due) = self.profile.recording.as_ref().and_then(Recording::due)
				&& due > self.clock.now
			{
				next = next.min(due);
			}
			#[cfg(desktop)]
			if let Some(take) = &self.profile.take {
				next = next.min(take.due().max(self.clock.now));
			}
			if !self.clock.frozen || self.clock.holding {
				self.clock.doc_now += next - self.clock.now;
			}
			self.clock.now = next;
			stencil_time::clock::set_virtual(self.clock.now);
			self.apply_pace();
			self.poll_wakes();
			let more = if self.profile.perf.is_some() {
				self.timed_frame();
				self.deliver_queued();
				self.pacing.wants
			} else {
				// Without profiling the extensions see the update alone.
				let report = !self.docs[0].slot.extensions.is_empty();
				let start = (report && !self.profile.shot_costs).then(Instant::now);
				let (more, ticking) = self.update_frame(true);
				if report {
					let doc = self.app.doc();
					let why = perf::Why::of(doc, ticking, more);
					let sample = if let Some(start) = start {
						perf::Sample { update: ms_since(start), why, ..perf::Sample::default() }
					} else {
						// Keep the chart and recording populated by the real document
						// work, but model its cost instead of sampling the host
						// clock.
						let mut sample = perf::Sample { why, ..perf::Sample::default() };
						sample.flushed(doc.take_flush_times());
						sample.style = f64::from(sample.restyled) * 0.01;
						sample.layout = f64::from(sample.laid_out) * 0.01;
						sample.update = 0.08 + sample.style + sample.layout;
						sample.thread = sample.update;
						sample
					};
					self.frame_extensions(&sample, None);
				}
				more
			};
			let mut more = self.finish_clock_work(more);
			while stencil_ui::headless::settle(stencil_ui::headless::Phase::Frame) {
				// The result may beat the wake that follows it. Force the timed
				// update to deliver its callbacks without advancing app time.
				for doc in &mut self.docs {
					doc.slot.frame_state.invalidate();
				}
				self.pacing.wants = true;
				more = if self.profile.perf.is_some() {
					self.timed_frame();
					self.deliver_queued();
					self.pacing.wants
				} else {
					self.update_frame(true).0
				};
			}
			self.film();
			#[cfg(desktop)]
			if self.profile.take.is_some() {
				self.sample_take();
			}
			if self.clock.now >= target {
				return more;
			}
		}
	}

	/// Advances the app clock, the document clocks and their timers by `ms`
	/// under the stopped timeline (`advance`, `motion-at`): the app ticks and
	/// its timers fire as time passes while every document's style motion
	/// holds still ([`Self::doc_time`]).
	pub(super) fn advance_held(&mut self, ms: f64) -> bool {
		self.clock.holding = true;
		let more = self.advance(ms);
		self.clock.holding = false;
		more
	}

	/// Before a `shot` while the timeline runs: lets the motion under way
	/// finish, as a wait for background work lets the work finish. Virtual
	/// time advances a display frame at a time (at least one, as a window
	/// draws after input) while any of these holds:
	/// - a document has a finite CSS transition or CSS or WAAPI animation
	///   ([`stencil_ui::Document::finishing_motion`]: kit `glide`, the
	///   `.closing` exits of `motion::leave`) that ends within [`SETTLE_MS`] of
	///   the shot; one under way at the shot that ends later (a hint fading in
	///   after seconds) is shot as it stands;
	/// - an app timer comes due within [`SETTLE_TIMER_MS`] after the motion
	///   waited for ends, or after the settle began: the timer ending an exit. A
	///   periodic timer re-arming later is not chased;
	/// - the main document's tick asks for more frames (the app's own motion),
	///   an element extension is in motion (an island morph:
	///   [`stencil_ui::Document::extension_motion`]) or a painter asked for the
	///   next frame in the last paint ([`stencil_ui::PaintCx::request_frame`]: a
	///   figure's pen), for at most [`SETTLE_TICK_MS`]; an endless one (a
	///   spinner asking every frame) costs that bound.
	///
	/// Each settle frame paints and renders the documents that need it, as
	/// a window's frames do: motion that starts from what a frame drew (an
	/// island budding out of the composer it stands on) starts then, not at
	/// the shot.
	///
	/// Endless animations don't hold it. Motion that starts while it settles
	/// and runs past [`SETTLE_MS`] (one effect starting another) is warned of
	/// and shot as it stands. A stopped timeline (`freeze-anims`,
	/// `motion-at`) shoots the exact frame it holds.
	pub(super) fn settle_motion(&mut self) {
		if self.clock.frozen || (self.target == 0 && self.clock.main.frozen()) {
			return;
		}
		let mut settle = Settling {
			deadlines: (0..self.docs.len())
				.map(|i| self.time_of(i) + SETTLE_MS)
				.collect(),
			ends:      (0..self.docs.len()).map(|i| self.time_of(i)).collect(),
			long:      Vec::new(),
			first:     true,
		};
		let start = self.clock.now;
		self.paint_shown();
		self.advance(FRAME_MS);
		loop {
			self.paint_shown();
			let waited = self.clock.now - start;
			let moving = self.motion_under_way(&mut settle);
			let busy = !moving.motion.is_empty()
				|| moving.timer
				|| (moving.ticking && waited < SETTLE_TICK_MS);
			if !busy || waited >= SETTLE_MS {
				tracing::debug!(
					waited_ms = waited,
					ticking = %moving.why.join(", "),
					timer = moving.timer,
					"shot: settled"
				);
				if !moving.late.is_empty() {
					tracing::warn!(
						waited_ms = waited,
						moving = %moving.late.join(", "),
						"shot: motion did not settle; shot as it stands"
					);
				}
				return;
			}
			self.advance(FRAME_MS);
		}
	}

	/// Paints and renders (offscreen, nothing read back) every shown
	/// document that needs it, as a window's frame draws it, for
	/// [`Self::settle_motion`]: what a frame's paint or render feeds back
	/// (a backdrop sense restyling, a bridge host appearing) lands while it
	/// settles, as in a window, not only once the shot renders.
	fn paint_shown(&mut self) {
		for i in 0..self.docs.len() {
			if self.docs[i].parked {
				continue;
			}
			let (pane, slot, gpu) = self.parts(i);
			if !pane.doc().needs_paint() {
				continue;
			}
			let Viewport { width, height, scale } = slot.viewport;
			let (w, h) = ((width * scale).round() as u32, (height * scale).round() as u32);
			let clear = stencil_window::clear_color(pane.background(), slot.transparent);
			slot.renderer.set_options(gpu, &pane.render_options());
			let (scene, glyphs) = pane.doc().frame(gpu, &mut slot.renderer);
			slot
				.renderer
				.render_offscreen(gpu, scene, glyphs, w, h, scale, clear);
		}
	}

	/// What keeps [`Self::settle_motion`] going.
	fn motion_under_way(&mut self, settle: &mut Settling) -> Moving {
		let mut moving = Moving { ticking: self.pacing.ticking, ..Moving::default() };
		if moving.ticking {
			moving.why.push("the app's tick");
		}
		let first = std::mem::take(&mut settle.first);
		for i in 0..self.docs.len() {
			if self.docs[i].parked {
				continue;
			}
			let now = self.time_of(i);
			if settle.ends.len() <= i {
				// Opened while settling.
				settle.ends.resize(i + 1, now);
				settle.deadlines.resize(i + 1, now + SETTLE_MS);
			}
			let pane = self.pane(i);
			let doc = pane.doc();
			// An element extension in motion, or a painter that asked for the
			// next frame in the paint just drawn (a pen drawing a figure on).
			if doc.extension_motion() {
				moving.ticking = true;
				moving.why.push("an element extension");
			}
			if doc.paint().animating {
				moving.ticking = true;
				moving.why.push("a painter");
			}
			for (node, end) in doc.finishing_motion() {
				let name = || {
					stencil_i18n::tr!(
						"session.running_motion",
						node = dump::paths(doc, node).0,
						milliseconds = format!("{:.0}", end - now),
					)
				};
				if end <= settle.deadlines[i] {
					settle.ends[i] = settle.ends[i].max(end);
					moving.motion.push(name());
				} else if first {
					settle.long.push((i, node));
				} else if !settle.long.contains(&(i, node)) {
					moving.late.push(name());
				}
			}
			moving.timer |= pane
				.next_app_timer_due()
				.is_some_and(|due| due > now && due <= settle.ends[i] + SETTLE_TIMER_MS);
		}
		moving
	}

	/// [`Self::time_of`] document `i` for its next update. While the clock
	/// moves under the stopped timeline ([`Clock::holding`]) the document
	/// first holds its running effects where they are over the step
	/// ([`stencil_ui::Document::hold_animations`]).
	fn doc_time(&mut self, i: usize) -> f64 {
		let now = self.time_of(i);
		if self.clock.holding {
			let doc = self.pane(i).doc();
			let step = now - doc.now;
			doc.hold_animations(step);
		}
		now
	}

	/// Holds virtual time still after a frame while work its coming due
	/// started runs off the app's UI thread
	/// ([`Doc::clock_work`](stencil_window::Doc::clock_work): a plugin's
	/// timer on its worker): waits for wakes in real time, applying each and
	/// drawing a frame, as a wait for background work does, so what the work
	/// shows lands at the time it came due. Gives up with a warning after
	/// [`Harness::TIMEOUT`]. Returns whether the last frame animated (`more`
	/// when none was drawn).
	pub(super) fn finish_clock_work(&mut self, mut more: bool) -> bool {
		let start = Instant::now();
		while Pane::clock_work(&mut self.app) {
			if start.elapsed() > A::TIMEOUT {
				tracing::warn!(
					timeout_s = A::TIMEOUT.as_secs(),
					"work the clock started did not finish; time moves on"
				);
				break;
			}
			if self.wake.rx.recv_timeout(WORK_POLL).is_ok() {
				self.refresh();
			}
			more = self.frame();
		}
		more
	}

	/// Captures the recording's frame when it is due. Past a stretch that
	/// passed without frames (`serve`'s quiet time) it takes one and goes on
	/// from there, so the video skips the stretch.
	pub(super) fn film(&mut self) {
		let Some(rec) = &mut self.profile.recording else {
			return;
		};
		if rec.due().is_none_or(|due| self.clock.now < due) {
			return;
		}
		let shown = |hosted: &Hosted<A>| !hosted.parked && hosted.slot.name == rec.doc;
		let Some(i) = self.docs.iter().position(shown) else {
			rec.fail(stencil_i18n::tr!("record.document_closed", document = rec.doc));
			return;
		};
		let now = self.clock.now;
		let (pane, slot, gpu) = self.parts(i);
		let image = capture(pane, gpu, &mut slot.renderer, slot.transparent, now, Caret::Shown);
		if let Some(rec) = &mut self.profile.recording {
			rec.push(image, now);
		}
	}

	/// `record start|speed|stop`.
	pub(super) fn record(&mut self, cmd: &Record) -> Result<Option<Value>, String> {
		match cmd {
			Record::Start { name, fps, speed } => {
				if let Some(rec) = &self.profile.recording {
					return Err(stencil_i18n::tr!("record.already_recording", name = &rec.name));
				}
				self.frame();
				let name = format!("{name}{}", self.scene.suffix);
				let path = self.scene.out_dir.join(format!("{name}.mp4"));
				let (now, doc) = (self.clock.now, self.docs[self.target].slot.name);
				let (pane, slot, gpu) = self.parts(self.target);
				let first = capture(pane, gpu, &mut slot.renderer, slot.transparent, now, Caret::Shown);
				let rec = Recording::start(name, doc, path, *fps, *speed, first, now)?;
				outln!("{}", stencil_i18n::tr!("record.started", name = &rec.name));
				let reply = json!({ "video": rec.path() });
				self.profile.recording = Some(rec);
				Ok(Some(reply))
			},
			Record::Speed(speed) => {
				let rec = self
					.profile
					.recording
					.as_mut()
					.ok_or_else(|| stencil_i18n::tr!("record.not_recording").into_owned())?;
				rec.set_speed(*speed);
				Ok(None)
			},
			Record::Stop => self
				.stop_recording()
				.unwrap_or_else(|| Err(stencil_i18n::tr!("record.not_recording").into_owned()))
				.map(Some),
		}
	}

	/// Ends the running recording, waiting for its file: what `record stop`
	/// replies, `None` when nothing records.
	pub fn stop_recording(&mut self) -> Option<Result<Value, String>> {
		let rec = self.profile.recording.take()?;
		let name = &rec.name.clone();
		let done = rec.finish();
		if let Ok(video) = &done {
			let seconds = video["seconds"].as_f64().unwrap_or_default();
			outln!(
				"{}",
				stencil_i18n::tr!(
					"record.finished",
					name = name,
					frames = video["frames"].to_string(),
					encoded = video["encoded"].to_string(),
					seconds = format!("{seconds:.2}"),
				),
			);
		}
		Some(done)
	}

	/// Forces every document up to date after input or a scenario command,
	/// without an app tick or counting a display frame in the FPS meter.
	pub(super) fn frame(&mut self) -> bool {
		let mut more = self.update_frame(false).0;
		while stencil_ui::headless::settle(stencil_ui::headless::Phase::Frame) {
			more = self.update_frame(false).0;
		}
		more
	}

	/// Updates every document at the current time, ticking on display
	/// frames. Returns whether another frame is needed and whether a tick
	/// requested one.
	pub(super) fn update_frame(&mut self, display: bool) -> (bool, bool) {
		self.poll_wakes();
		self.settle_menus();
		let (start, cpu) = (Instant::now(), perf::thread_cpu_ms());
		let mut more = false;
		let mut ticking = false;
		// Serving may close what the extensions opened, or open more.
		let mut i = 0;
		while i < self.docs.len() {
			if self.docs[i].parked {
				i += 1;
				continue;
			}
			let now = self.doc_time(i);
			let tick = display.then(|| self.tick_pane(i, now));
			let asked = tick.as_ref().is_some_and(|tick| tick.ticking);
			if display && i == 0 {
				self.pacing.ticking = asked;
			}
			ticking |= asked;
			more |= self.update_pane(i, now, false, tick);
			// What the extensions serve (the devtools agent's requests and
			// overlay) applies before the frame shows.
			if i == 0 && self.serve_extensions() {
				more |= self.update_pane(0, now, false, None);
			}
			i += 1;
		}
		self.profile.timings.update = ms_since(start);
		self.clock.frames += 1;
		if self.profile.perf.is_some() {
			// Outside a display frame: the window pays this while handling input.
			self.pacing.input_ms += self.profile.timings.update;
			self.pacing.input_cpu += perf::thread_cpu_ms() - cpu;
		}
		(self.deliver_queued() || more, ticking)
	}

	/// One display frame of the main document with timing: tick and update,
	/// then, when the window would draw it, paint and an offscreen render of
	/// the window's frame (companions update untimed).
	pub(super) fn timed_frame(&mut self) {
		let _frame = tracing::trace_span!("frame").entered();
		self.settle_menus();
		for i in 1..self.docs.len() {
			if self.docs[i].parked {
				continue;
			}
			let now = self.doc_time(i);
			let tick = self.tick_pane(i, now);
			self.update_pane(i, now, false, Some(tick));
		}
		let main_now = self.doc_time(0);
		let timer_due = self.app.next_timer_due().is_some_and(|due| due <= main_now);
		let draw = self.pacing.wants || timer_due;
		// Thread CPU clock minus the input's share, so the difference at the
		// end includes it.
		let cpu = perf::thread_cpu_ms() - std::mem::take(&mut self.pacing.input_cpu);
		let mut sample = perf::Sample {
			input: std::mem::take(&mut self.pacing.input_ms),
			..perf::Sample::default()
		};
		// Style and layout forced by input since the last frame stay in
		// `flush_times` and count toward this frame, as in the window.
		let start = Instant::now();
		// A tick asking for frames draws them, as in the window.
		let span = tracing::trace_span!("tick").entered();
		let tick = self.tick_pane(0, main_now);
		let ticking = tick.ticking;
		self.pacing.ticking = ticking;
		drop(span);
		sample.tick = ms_since(start);
		let start = Instant::now();
		let span = tracing::trace_span!("update").entered();
		let more = self.update_pane(0, main_now, true, Some(tick));
		let more = (self.serve_extensions() && self.update_pane(0, main_now, true, None)) || more;
		drop(span);
		self.clock.frames += 1;
		sample.update = ms_since(start);
		sample.flushed(self.app.doc().take_flush_times());
		// The elements behind the counts (`STENCIL_PERF_NODES`), from here
		// on for the next frame too.
		let trace = if self.profile.perf.as_ref().is_some_and(Perf::traces_nodes) {
			let doc = self.app.doc();
			let trace = doc.take_work_trace();
			if trace.is_none() {
				doc.set_work_trace(true);
			}
			trace
		} else {
			None
		};
		self.pacing.wants = more;
		// Fragment recordings the update asked for paint with this frame, as
		// in the window (which paints whenever its document needs it).
		let draw = draw || self.app.doc().fragment_record_pending();
		// The window keeps presenting its last frame while nothing changed.
		if !draw || !self.app.doc().needs_paint() {
			if let Some(perf) = &mut self.profile.perf {
				perf.idle(more, None);
			}
			return;
		}
		let slot = &mut self.docs[0].slot;
		let Viewport { width, height, scale } = slot.viewport;
		let (w, h) = ((width * scale).round() as u32, (height * scale).round() as u32);
		let clear = stencil_window::clear_color(Pane::background(&mut self.app), slot.transparent);
		slot
			.renderer
			.set_options(&self.gpu, &Pane::render_options(&mut self.app));
		let start = Instant::now();
		let doc = self.app.doc();
		let span = tracing::trace_span!("paint").entered();
		let (scene, glyphs) = doc.frame(&self.gpu, &mut slot.renderer);
		drop(span);
		sample.paint = ms_since(start);
		let span = tracing::trace_span!("render").entered();
		slot
			.renderer
			.render_offscreen(&self.gpu, scene, glyphs, w, h, scale, clear);
		drop(span);
		sample.painted(self.app.doc().take_paint_counts());
		sample.gfx = slot.renderer.frame_timings();
		sample.thread = perf::thread_cpu_ms() - cpu;
		sample.why = perf::Why::of(self.app.doc(), ticking, more);
		// Untimed: the next frame starts on an idle GPU (the window has the
		// swapchain's back-pressure instead), and this frame's GPU time is in.
		self.gpu.wait_idle();
		slot.renderer.poll_gpu_timing();
		let gpu = slot.renderer.take_gpu_times();
		self.frame_extensions(&sample, gpu.last().copied());
		if let Some(perf) = &mut self.profile.perf {
			if let Some(trace) = trace {
				perf.nodes(work_json(self.app.doc(), &trace));
			}
			perf.record(sample, &gpu, None, more);
		}
	}
}

/// [`Session::settle_motion`]'s state, per document.
struct Settling {
	/// Motion ending past this document time is not waited for.
	deadlines: Vec<f64>,
	/// The latest end of the motion waited for (the settle's start at
	/// first): a timer due shortly after it ends that motion.
	ends:      Vec<f64>,
	/// Motion under way at the shot that ends past its deadline, shot as it
	/// stands without a warning.
	long:      Vec<(usize, NodeId)>,
	/// No look taken yet.
	first:     bool,
}

/// What [`Session::motion_under_way`] found.
#[derive(Default)]
struct Moving {
	/// Finite motion waited for.
	motion:  Vec<String>,
	/// Finite motion that started while settling and ends past its deadline.
	late:    Vec<String>,
	/// An app timer comes due shortly after the motion waited for.
	timer:   bool,
	/// The main document's tick asks for frames, an element extension is in
	/// motion, or a painter asked for the next frame.
	ticking: bool,
	/// Which of those (for the log).
	why:     Vec<&'static str>,
}
