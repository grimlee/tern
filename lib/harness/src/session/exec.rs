//! Scenario commands (`exec`, `op`) and control-protocol lines.

use super::*;

impl<A: Harness> Session<A> {
	/// Runs one scenario command. Output commands return a JSON result.
	///
	/// # Errors
	/// The command failed or is unsupported.
	pub fn exec(&mut self, cmd: &Command<A::World>) -> Result<Option<Value>, ExecError> {
		let result = match cmd {
			Command::Op(op) => self.op(op).map_err(ExecError::Failed),
			Command::Extension { set, line } => {
				self.extension_command(set, line).map_err(ExecError::Failed)
			},
			Command::World(world) => self.world(world),
		};
		// A recording that failed during the command fails it.
		if self
			.profile
			.recording
			.as_ref()
			.is_some_and(Recording::failed)
			&& let Some(Err(message)) = self.stop_recording()
		{
			return Err(ExecError::Failed(message));
		}
		result
	}

	/// Runs one harness command.
	pub(super) fn op(&mut self, op: &Op) -> Result<Option<Value>, String> {
		if op.is_input() {
			self.dismiss_popup();
		}
		match op {
			Op::Size { w, h, scale } => {
				let scale = scale.unwrap_or(self.docs[self.target].slot.viewport.scale);
				self.set_viewport(self.target, Viewport { width: *w, height: *h, scale });
				self.advance(RESIZE_MS);
			},
			Op::Wait(ms) => {
				self.advance(*ms);
			},
			Op::EstimateFrameCosts => {
				if !self.profile.shot_costs && self.profile.perf.is_none() {
					self.app.doc().take_flush_times();
				}
				self.profile.shot_costs = true;
			},
			Op::Move { x, y } => self.move_to(platform::Vec2::new(*x, *y), MOVE_STEPS, self.held()),
			Op::Down(at) | Op::Up(at) => {
				let mods = self.held();
				if let Some(at) = at {
					self.move_to(*at, 1, mods);
				}
				let p = self.docs[self.target].slot.pointer;
				let (x, y) = (p.x, p.y);
				let (button, pointer) = (PointerButton::Primary, Pointer::MOUSE);
				self.input(if matches!(op, Op::Down(_)) {
					InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods }
				} else {
					InputEvent::PointerUp { x, y, button, pointer, mods }
				});
				self.frame();
			},
			Op::Click { target, clicks, opts } => {
				let at = match target {
					ClickTarget::At(at) => *at,
					ClickTarget::Selector(selector) => {
						dump::center_of(self.target().inspect_document(), selector)?
					},
				};
				let mods = synth::with_held(opts.mods, self.held());
				self.move_to(at, 1, mods);
				let (x, y) = (at.x, at.y);
				let button = match opts.button {
					ClickButton::Left => PointerButton::Primary,
					ClickButton::Right => PointerButton::Secondary,
					ClickButton::Middle => PointerButton::Auxiliary,
				};
				let pointer = Pointer::MOUSE;
				for n in 1..=*clicks {
					self.input(InputEvent::PointerDown { x, y, button, clicks: n, pointer, mods });
					self.input(InputEvent::PointerUp { x, y, button, pointer, mods });
				}
				self.frame();
			},
			Op::Hover(selector) => {
				let at = dump::center_of(self.target().inspect_document(), selector)?;
				self.move_to(at, 1, self.held());
			},
			Op::Wheel { dx, dy, opts } => {
				let p = self.docs[self.target].slot.pointer;
				let (x, y) = (p.x, p.y);
				let mods = synth::with_held(opts.mods, self.held());
				self.input(InputEvent::PointerMove { x, y, pointer: Pointer::MOUSE, mods });
				self.input(InputEvent::Wheel {
					x,
					y,
					dx: *dx,
					dy: *dy,
					precise: !opts.lines,
					phase: opts.phase,
					momentum: opts.momentum,
					mods,
				});
				self.frame();
			},
			Op::Pinch { at, scale, steps } => {
				let pos = self.move_to_point(*at);
				self.play(synth::pinch(pos, f64::from(*scale), *steps));
			},
			Op::Rotate { at, degrees, steps } => {
				let pos = self.move_to_point(*at);
				self.play(synth::rotate(pos, f64::from(*degrees), *steps));
			},
			Op::SmartMagnify(at) => {
				let pos = self.move_to_point(*at);
				self.play(vec![(0, platform::Event::SmartMagnify { pos })]);
			},
			Op::Swipe { direction, at, discrete } => {
				let at = at.unwrap_or(self.docs[self.target].slot.pointer);
				let pos = self.move_to_point(at);
				let width = f64::from(self.docs[self.target].slot.viewport.width);
				self.play(if *discrete {
					vec![(0, platform::Event::Swipe { pos, direction: *direction })]
				} else {
					synth::swipe(pos, *direction, width)
				});
			},
			Op::FingerSwipe { direction, at, to, hold } => {
				let at = at.unwrap_or(self.docs[self.target].slot.pointer);
				let pos = self.move_to_point(at);
				let distance = self.target().doc().host_config().tuning.swipe.distance;
				self.play(synth::finger_swipe(pos, *direction, *to, distance, *hold));
			},
			Op::ForceClick(target) => {
				let at = match target {
					ClickTarget::At(at) => *at,
					ClickTarget::Selector(selector) => {
						dump::center_of(self.target().inspect_document(), selector)?
					},
				};
				let pos = self.move_to_point(at);
				self.play(synth::force_click(pos));
			},
			Op::Touch { id, action } => {
				let script = self.docs[self.target].slot.touches.run(*id, *action)?;
				self.play(script);
			},
			Op::Key(combo) => {
				let (key, mods) = synth::combo(combo)?;
				self.press(key, mods, None, None);
				self.frame();
			},
			Op::KeyDown(combo) | Op::KeyUp(combo) => {
				let held = &mut self.docs[self.target].slot.held;
				let event = synth::key_event(combo, matches!(op, Op::KeyDown(_)), held)?;
				self.platform(event);
				self.frame();
			},
			Op::Type(text) => {
				for ch in text.chars() {
					let (key, mods) = synth::typed_key(ch);
					self.press(key, mods, Some(ch), None);
				}
				self.frame();
			},
			Op::Preedit(text) => {
				let end = text.len();
				self.platform(platform::Event::Preedit {
					text:   text.clone(),
					cursor: Some((end, end)),
				});
				self.frame();
			},
			Op::Commit { text, key: None } => {
				self.platform(platform::Event::Text(text.clone()));
				self.frame();
			},
			Op::Commit { text, key: Some(combo) } => {
				let (key, mods) = synth::combo(combo)?;
				self.press(key, mods, None, Some(text));
				self.frame();
			},
			Op::SelectText { anchor, focus } => {
				self.platform(platform::Event::SelectText { anchor: *anchor, focus: *focus });
				self.frame();
			},
			Op::WindowFocus(on) => {
				if self.target == 0 {
					self.media.system.focused = *on;
				}
				// An extension holds the main document's focus where it set it.
				if self.target != 0 || self.media.emulated.focused.is_none() {
					self.target().window_focus(*on);
					self.platform(platform::Event::WindowFocus(*on));
				}
				self.frame();
			},
			Op::Appearance(dark) => self.set_media(|m| m.dark = *dark),
			Op::Locale(tag) => {
				let locale = scenario::locale_override(tag).map_err(|err| err.to_string())?;
				stencil_i18n::set_harness_locale(locale);
				for hosted in &mut self.docs {
					hosted.pane.get(&mut self.app).locale_changed();
					hosted.slot.frame_state.invalidate();
				}
				self.pacing.wants = true;
				self.frame();
			},
			Op::ReduceMotion(on) => self.set_media(|m| m.reduce_motion = *on),
			Op::Battery(on) => {
				self.media.battery = *on;
				self.apply_pace();
				self.pacing.wants = true;
				self.frame();
			},
			#[cfg(feature = "reduce-transparency")]
			Op::ReduceTransparency(on) => self.set_media(|m| m.reduce_transparency = *on),
			Op::IncreaseContrast(on) => self.set_media(|m| m.increase_contrast = *on),
			Op::DifferentiateWithoutColor(on) => {
				self.set_media(|m| m.differentiate_without_color = *on);
			},
			Op::FreezeAnims => {
				self.clock.frozen = true;
				self.apply_pace();
			},
			Op::Thaw => self.thaw(),
			Op::MotionAt(ms) => {
				self.clock.frozen = true;
				self.apply_pace();
				self.poll_wakes();
				// The app's own motion (driven from its tick on the document
				// clock) and its timers reach `ms` past what set them off; the
				// clock only moves forward.
				let ahead = self.clock.trigger + ms - self.clock.doc_now;
				if ahead > 0.0 {
					self.advance_held(ahead);
				}
				for i in 0..self.docs.len() {
					if self.docs[i].parked {
						continue;
					}
					self.pane(i).doc().seek_animations(*ms);
				}
				self.pacing.wants = true;
				self.frame();
			},
			Op::Advance(ms) => {
				self.clock.frozen = true;
				self.apply_pace();
				self.poll_wakes();
				self.advance_held(*ms);
			},
			Op::Shot(name) => return self.shot(name).map(Some),
			Op::Compare { name, reference } => return self.compare(name, reference).map(Some),
			Op::Boxes(selector) => return self.layout(selector.as_deref()).map(Some),
			Op::Record(cmd) => return self.record(cmd),
			Op::Target(name) => {
				self.target = self.shown(name).ok_or_else(|| {
					stencil_i18n::tr!("session.doc_not_found", name = name, documents = self.names(),)
				})?;
			},
			Op::Menu(id) => {
				tracing::debug!(%id, "menu action");
				let pane = self.target();
				match pane.menus().and_then(|menus| menus.find(id)) {
					Some(true) => {
						if let Some(menus) = pane.menus() {
							menus.forget_popup();
						}
						pane.menu_action(id);
						popup_closed(pane);
					},
					Some(false) => {
						self.dismiss_popup();
						self.target().menu_action(id);
					},
					None => return Err(stencil_i18n::tr!("control.menu_item_missing", id = id)),
				}
				self.pacing.wants = true;
				self.frame();
			},
			Op::MenuClose => {
				if !self.dismiss_popup() {
					return Err(stencil_i18n::tr!("control.close_menu_missing").into_owned());
				}
			},
			Op::A11y { action, selector, data } => {
				let request =
					dump::a11y_request(self.target().inspect_document(), selector, *action, data)?;
				let performed = self.a11y(&request);
				self.frame();
				if !performed {
					return Err(stencil_i18n::tr!(
						"control.a11y_not_performed",
						command = op.to_string(),
					));
				}
			},
			Op::Drop { target, data, op, hold } => {
				return self.drop_at(target, data, *op, *hold).map(Some);
			},
			Op::DragEnd(op) => {
				if self.target().doc().input().drag_out().is_none() {
					return Err(stencil_i18n::tr!("control.no_drag").into_owned());
				}
				// The release the system's drag loop swallowed, as the hosts
				// deliver it.
				let pane = self.target();
				if let Some(release) = swallowed_release(pane.doc()) {
					pane.input(release);
				}
				self.platform(platform::Event::DragEnded(*op));
				self.frame();
			},
			Op::Clipboard(fill) => self.host.clipboard = fill.data()?,
		}
		Ok(None)
	}

	/// `drop`: a system drag carrying `written` (its files as the app hands
	/// them out: [`scenario::World::dropped_file`]) enters the target document
	/// at `target`, moves over it and drops with the operation it chose (the
	/// result, `{"at":[x,y],"op":…}`; `hold`: stays over it, `"held":true`);
	/// fails when it was rejected (the drag then leaves).
	pub(super) fn drop_at(
		&mut self,
		target: &ClickTarget,
		written: &platform::DragData,
		only: Option<platform::DropOp>,
		hold: bool,
	) -> Result<Value, String> {
		let mut carried = written.clone();
		for file in &mut carried.files {
			*file = <A::World as scenario::World>::dropped_file(&mut self.app, file);
		}
		let data = &carried;
		let at = match target {
			ClickTarget::At(at) => *at,
			ClickTarget::Selector(selector) => {
				dump::center_of(self.target().inspect_document(), selector)?
			},
		};
		let pos = at;
		for event in synth::drag_in(pos, data, only) {
			self.platform(event);
		}
		let answer = self.target().doc().input().drop_operation();
		let Some(op) = answer else {
			self.platform(platform::Event::DragLeave);
			self.frame();
			return Err(synth::drop_rejected(pos));
		};
		if hold {
			self.frame();
			return Ok(json!({ "at": at.to_array(), "op": scenario::drop_op_name(op), "held": true }));
		}
		self.platform(platform::Event::Drop { pos, data: data.clone(), op });
		self.frame();
		Ok(json!({ "at": at.to_array(), "op": scenario::drop_op_name(op) }))
	}

	/// Dismisses the target document's open context menu (then updates);
	/// returns whether one was open.
	pub(super) fn dismiss_popup(&mut self) -> bool {
		let pane = self.target();
		if !pane.menus().is_some_and(Menus::forget_popup) {
			return false;
		}
		popup_closed(pane);
		self.pacing.wants = true;
		self.frame();
		true
	}

	/// Runs one control-protocol line (a [`Control`] command or a scenario,
	/// extension or world line: the set its first word belongs to reads
	/// it). Returns the reply result and whether it was `quit`.
	pub fn control(&mut self, line: &str) -> (Result<Option<Value>, String>, bool) {
		let head = line.split_whitespace().next().unwrap_or("");
		let _span = tracing::trace_span!("control", head).entered();
		// The command keeps its own time; animations it starts run on after.
		self.pacing.idle_at = None;
		self.pacing.idle_more = true;
		// Bare `a11y` inspects; with arguments it is the scenario command.
		let control = match self.commands.owner(head) {
			Some(Owner::Control | Owner::Scenario) => Control::parse(line),
			_ => None,
		};
		let Some(control) = control else {
			let result = match scenario::parse_line::<A::World>(&self.commands, line) {
				Ok(None) => Ok(None),
				Ok(Some(cmd)) => self.exec(&cmd).map_err(|e| e.to_string()),
				Err(msg) => Err(msg),
			};
			return (result, false);
		};
		let control = match control {
			Ok(control) => control,
			Err(msg) => return (Err(msg), false),
		};
		let result = match control {
			Control::Dump(selector) => {
				let scenario = self.scene.name.clone();
				dump::dump_json(
					self.target().inspect_document(),
					A::NAME,
					&scenario,
					selector.as_deref(),
				)
				.map(Some)
			},
			Control::Tree(selector) => {
				dump::tree_json(self.target().inspect_document(), selector.as_deref()).map(Some)
			},
			Control::Pick(at) => {
				Ok(Some(dump::pick_json(self.target().inspect_document(), at.x, at.y)))
			},
			Control::State => Ok(Some(self.app.state())),
			Control::Stats => Ok(Some(self.stats())),
			Control::Layers => {
				// Headless frames paint only while timed: bring the display list up
				// to date as the window's next paint would.
				let (pane, slot, gpu) = self.parts(self.target);
				if pane.doc().needs_paint() {
					pane.doc().scene(gpu, &mut slot.renderer);
				}
				Ok(Some(control::layers_json(pane.doc())))
			},
			Control::A11y => {
				let (pane, slot, _) = self.parts(self.target);
				Ok(Some(control::a11y_json(pane.inspect_document(), Some(slot.title.as_str()))))
			},
			Control::Menus => Ok(Some(
				self
					.target()
					.menus()
					.map_or_else(no_menus_json, |menus| menus.json()),
			)),
			Control::Css(cmd) => {
				let result = control::css_json(self.target().doc(), &cmd);
				if result.is_ok() {
					self.frame();
				}
				result.map(Some)
			},
			Control::Perf(PerfCmd::Summary) => self
				.profile
				.perf
				.as_ref()
				.map(Perf::summary)
				.map(Some)
				.ok_or_else(|| stencil_i18n::tr!("control.perf_off").into_owned()),
			Control::Perf(PerfCmd::Mark) => match &mut self.profile.perf {
				Some(perf) => {
					perf.mark();
					Ok(None)
				},
				None => Err(stencil_i18n::tr!("control.perf_off").into_owned()),
			},
			Control::Perf(PerfCmd::Since) => self
				.profile
				.perf
				.as_ref()
				.ok_or_else(|| stencil_i18n::tr!("control.perf_off").into_owned())
				.and_then(Perf::since)
				.map(Some),
			Control::Perf(cmd) => {
				match cmd {
					PerfCmd::On | PerfCmd::Off => self.set_perf(cmd == PerfCmd::On),
					_ => {
						if let Some(perf) = &mut self.profile.perf {
							perf.reset();
						}
					},
				}
				Ok(None)
			},
			Control::Resize(size) => {
				let scale = self.docs[self.target].slot.viewport.scale;
				self.set_viewport(self.target, Viewport { width: size.w, height: size.h, scale });
				self.frame();
				Ok(None)
			},
			Control::Trace(cmd) => control::trace_json(&cmd),
			Control::Quit => return (Ok(None), true),
		};
		(result, false)
	}

	/// `stats`: clocks, frame count, the target document's size, viewport,
	/// pointer, cursor, what keeps frames coming, its drag out of the window,
	/// phase timings, its renderer's GPU memory and what its extensions add
	/// (`stencil-webview`'s web views,
	/// [`Extension::stats`](stencil_window::Extension::stats)).
	pub(super) fn stats(&mut self) -> Value {
		let gpu = {
			let (pane, slot, gpu) = self.parts(self.target);
			control::gpu_json(gpu, &slot.renderer, pane.doc())
		};
		let slot = &self.docs[self.target].slot;
		let (name, viewport, pointer) = (slot.name, slot.viewport, slot.pointer);
		let frozen = self.clock.frozen || (self.target == 0 && self.clock.main.frozen());
		let (now, doc_now, frames, timings) =
			(self.clock.now, self.time_of(self.target), self.clock.frames, self.profile.timings);
		let target = self.target();
		let next = target.next_timer_due();
		let doc = target.doc();
		let mut stats = json!({
			"target": name,
			"now": now,
			"docNow": doc_now,
			"frozen": frozen,
			"frames": frames,
			"nodes": doc.nodes.len(),
			"images": doc.images.len(),
			"viewport": [viewport.width, viewport.height, viewport.scale],
			"pointer": pointer.to_array(),
			"cursor": doc.input().cursor().to_string(),
			"animating": control::animating_json(doc, next, doc_now),
			"drag": control::drag_json(doc),
			"ms": { "update": timings.update, "render": timings.render },
			"gpu": gpu,
		});
		if let Value::Object(map) = &mut stats {
			let (pane, slot, _) = self.parts(self.target);
			slot.extensions.stats(pane.doc(), map);
		}
		stats
	}
}
