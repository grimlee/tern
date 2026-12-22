//! Window-owned awaitables: operations whose result comes from the window
//! later (terminal output, a host connecting, a git job, a kernel run), each
//! held by the Lua VM that asked and settled when its check answers.
//!
//! A domain registers one with [`hold`] and a [`Check`]; [`poll`] runs every
//! check each window poll (and on a short timer while any is pending) and
//! settles finished ones into their VM. [`cancel`] fails a VM's pending ones
//! when its state resets.

use std::time::{Duration, Instant};

use mlua::{AnyUserData, Lua};
use serde_json::Value as Json;
use tern_plugins::{api::json::from_json, vm::Awaitable};

use crate::view::Tern;
#[cfg(desktop)]
use crate::view::carly::tools;

/// Asks whether a window operation finished: `Some` with its result once it
/// has one (it is not asked again), `None` while it still runs.
pub type Check = Box<dyn FnMut(&mut Tern, Instant) -> Option<Result<Json, String>>>;

/// How often pending operations are looked at between window polls.
const TICK: Duration = Duration::from_millis(16);

/// A window operation whose result belongs to a particular Lua VM.
pub struct Pending {
	/// The VM holding the awaitable.
	lua:      Lua,
	/// The awaitable's id in that VM.
	id:       u64,
	/// Asks whether it finished.
	check:    Check,
	/// When it fails as timed out if `check` hasn't answered (`None`: never,
	/// e.g. a kernel run the user can interrupt).
	deadline: Option<Instant>,
	/// What it is (`settle`, `host`), for the timeout message.
	kind:     &'static str,
}

/// Returns an awaitable of `kind` in `lua` that `check` settles, or that
/// fails as timed out at `deadline`.
pub fn hold(
	lua: &Lua,
	app: &mut Tern,
	kind: &'static str,
	deadline: Option<Instant>,
	check: impl FnMut(&mut Tern, Instant) -> Option<Result<Json, String>> + 'static,
) -> mlua::Result<AnyUserData> {
	let data = Awaitable::hold(lua, kind)?;
	let id = data.borrow::<Awaitable>()?.id;
	// Start this operation immediately, not every outstanding operation
	// again for each item in a batch.
	let mut pending = Pending { lua: lua.clone(), id, check: Box::new(check), deadline, kind };
	let now = Instant::now();
	if !pending.settled(app, now) {
		let due = pending.due(now);
		app.carly.pending.push(pending);
		schedule(app, now, due);
	}
	Ok(data)
}

/// Registers a terminal settle using the same OSC 133 wait as `send_input`:
/// the screen's last lines once the command finished or `ms` passed.
#[cfg(desktop)]
pub fn settle(lua: &Lua, app: &mut Tern, pane: u64, ms: u64) -> mlua::Result<AnyUserData> {
	let wait = tools::settle(app, pane, ms).map_err(mlua::Error::runtime)?;
	// `finish` answers at its own deadline; the slack only catches a gone
	// window.
	let deadline = Some(tools::deadline(&wait) + Duration::from_secs(1));
	hold(lua, app, "settle", deadline, move |app, now| {
		tools::finish(app, &wait, now).map(|answer| {
			if answer.error {
				Err(answer.text)
			} else {
				Ok(Json::String(answer.text))
			}
		})
	})
}

/// Fails every operation held by `lua` (its conversation is being reset).
pub fn cancel(app: &mut Tern, lua: &Lua) {
	super::cx::cap::cancel(app, lua);
	super::window::carly::cancel(app, lua, None);
	crate::view::automation::cancel(app, lua);
	let pending = std::mem::take(&mut app.carly.pending);
	for pending in pending {
		if pending.lua.current_thread() == lua.current_thread() {
			Awaitable::settle(
				&pending.lua,
				pending.id,
				Err(stencil_i18n::tr!("cli.plugins_pending.lua_state_reset").into_owned()),
			);
		} else {
			app.carly.pending.push(pending);
		}
	}
}

impl Pending {
	fn due(&self, now: Instant) -> Instant {
		self.deadline.map_or(now + TICK, |at| at.min(now + TICK))
	}

	fn settled(&mut self, app: &mut Tern, now: Instant) -> bool {
		let result = match (self.check)(app, now) {
			Some(result) => result,
			None if self.deadline.is_some_and(|at| now >= at) => Err(stencil_i18n::tr!(
				"cli.plugins_pending.timed_out",
				value_1 = stencil_i18n::Arg::display(&self.kind),
			)),
			None => return false,
		};
		// A top-level null is "nothing" (`nil`); nested nulls keep
		// `tern.json.null`.
		let value = result.and_then(|json| match json {
			Json::Null => Ok(mlua::Value::Nil),
			json => from_json(&self.lua, &json).map_err(|e| e.to_string()),
		});
		Awaitable::settle(&self.lua, self.id, value);
		true
	}
}

/// Settles finished or timed-out operations into their VM and schedules the
/// next look while any remain.
pub fn poll(app: &mut Tern) {
	poll_at(app, Instant::now());
}

/// [`poll`] as of `now`.
pub fn poll_at(app: &mut Tern, now: Instant) {
	let mut pending = std::mem::take(&mut app.carly.pending);
	pending.retain_mut(|p| !p.settled(app, now));
	pending.append(&mut app.carly.pending);
	app.carly.pending = pending;
	if let Some(due) = app.carly.pending.iter().map(|p| p.due(now)).min() {
		schedule(app, now, due);
	} else {
		app.carly.pending_timer = None;
	}
}

fn schedule(app: &mut Tern, now: Instant, due: Instant) {
	if app.carly.pending_timer.is_some_and(|timer| timer <= due) {
		return;
	}
	app.carly.pending_timer = Some(due);
	let owner = app.ui.root();
	let ms = due.saturating_duration_since(now).as_secs_f64() * 1000.0 + 1.0;
	app.ui.debounce(owner, ms, move |doc| {
		crate::view::defer_tracked(doc, move |app| {
			if app.carly.pending_timer == Some(due) {
				app.carly.pending_timer = None;
				app.poll();
			}
		});
	});
}
