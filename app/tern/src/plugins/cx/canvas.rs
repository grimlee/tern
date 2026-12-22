//! Window-authored native canvases, shared by plugins and Carly.

use std::rc::Rc;

use mlua::{Lua, LuaSerdeExt, Table, UserData, UserDataMethods};
use serde_json::{Value, json};
use tern_plugins::{
	block::{
		canvas::{self, Canvas, Change},
		input::{Decoder, Input},
	},
	catalog::CANVAS,
};

use super::{Caller, SessionCx, Shared, app_id, borrow, lua_id};
use crate::session::Session;

/// The scoped owner of a canvas operation.
pub(super) struct CanvasCx<'a> {
	/// The scoped window.
	pub(super) app:    Shared<'a>,
	/// The caller whose identity owns updates.
	pub(super) caller: Rc<Caller>,
}

fn owner(caller: &Caller) -> &str {
	match caller {
		Caller::Plugin(id) => id,
		Caller::Carly { .. } => "carly",
	}
}

/// Fields `cx.canvas:open` accepts.
const OPEN_FIELDS: &[&str] =
	&["title", "about", "view", "md", "dock", "how", "focus", "target", "dir", "ratio"];
/// Fields `cx.canvas:set` accepts.
const SET_FIELDS: &[&str] = &["title", "about", "view", "md", "dock", "set"];

fn change(lua: &Lua, spec: Table, caller: &Caller, fields: &[&str]) -> mlua::Result<Change> {
	let mut value: Value = lua.from_value(mlua::Value::Table(spec))?;
	let object = value.as_object_mut().ok_or_else(|| {
		mlua::Error::runtime(
			stencil_i18n::tr!("cli.plugins_cx_canvas.canvas_specification_must_be_a_table_of")
				.into_owned(),
		)
	})?;
	if let Some(key) = object
		.keys()
		.filter(|key| !fields.contains(&key.as_str()))
		.min()
	{
		return Err(mlua::Error::runtime(stencil_i18n::tr!(
			"cli.plugins_cx_canvas.canvas_change_has_no_field",
			key = stencil_i18n::Arg::display(&key),
			value_2 = stencil_i18n::Arg::display(&(fields.join(", "))),
		)));
	}
	object.insert(String::from("owner"), Value::String(owner(caller).to_owned()));
	Change::from_value(&value).map_err(mlua::Error::runtime)
}

impl UserData for CanvasCx<'_> {
	fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
		methods.add_method("open", |lua, cx, spec: Table| {
			let focus = spec.get::<Option<bool>>("focus")?.unwrap_or(true);
			let how = spec.get::<Option<String>>("how")?;
			let placement = super::layout_ext::Placement::parse(Some(&spec))?;
			let update = change(lua, spec, &cx.caller, OPEN_FIELDS)?;
			let envelope = canvas::envelope(&update);
			Canvas::default()
				.apply(update)
				.map_err(mlua::Error::runtime)?;
			let mut app = borrow(&cx.app)?;
			let before = app.session.focus_id();
			crate::plugins::ops::layout::begin(&mut app, &cx.caller);
			let shown = super::layout_ext::Shown::capture(&app.session);
			let how =
				super::super::how(how.as_deref().unwrap_or("beside"), before).ok_or_else(|| {
					mlua::Error::runtime(
						stencil_i18n::tr!("cli.plugins_cx_canvas.unknown_canvas_placement").into_owned(),
					)
				})?;
			let how = placement.place(&app.session, how)?;
			let host = app.session.current_host();

			let Some(pane) = app
				.session
				.new_plugin_block(host, CANVAS, Vec::new(), None, how)
			else {
				return Ok((
					None,
					Some(
						stencil_i18n::tr!("cli.plugins_cx_canvas.this_host_s_tern_has_no_canvas")
							.into_owned(),
					),
				));
			};
			placement.size(&mut app, pane, how);
			if !focus {
				shown.restore(&mut app.session);
			}
			app.session.write_canvas(pane, envelope);
			Ok((Some(lua_id(pane)), None::<String>))
		});
		methods.add_method("set", |lua, cx, (pane, spec): (i64, Table)| {
			let pane = app_id(pane);
			if spec.is_empty() {
				return Err(mlua::Error::runtime(
					stencil_i18n::tr!("cli.plugins_cx_canvas.canvas_change_is_empty_give_title_about")
						.into_owned(),
				));
			}
			let mut update = change(lua, spec, &cx.caller, SET_FIELDS)?;
			let mut app = borrow(&cx.app)?;
			let mut current = get(&app.session, pane).ok_or_else(|| {
				let whiteboard = app.session.pane(pane).and_then(|p| p.canvas()).is_some();
				mlua::Error::runtime(if whiteboard {
					"pane is a whiteboard (canvas block): edit it with cx.whiteboard"
				} else {
					"pane is not a canvas"
				})
			})?;
			if matches!(cx.caller.as_ref(), Caller::Carly { .. }) {
				update.owner.clone_from(&current.owner);
			} else if current.owner != owner(&cx.caller) {
				return Err(mlua::Error::runtime(
					stencil_i18n::tr!("cli.plugins_cx_canvas.only_the_canvas_owner_may_set_it")
						.into_owned(),
				));
			}
			current
				.apply(update.clone())
				.map_err(mlua::Error::runtime)?;
			app.session.write_canvas(pane, canvas::envelope(&update));
			Ok(())
		});
		methods.add_method("reveal", |_, cx, (pane, target): (i64, Table)| {
			let pane = app_id(pane);
			let fragment = reveal_target(&target)?;
			let mut app = borrow(&cx.app)?;
			if get(&app.session, pane).is_none() {
				return Err(mlua::Error::runtime(
					stencil_i18n::tr!("cli.plugins_cx_canvas.pane_is_not_a_canvas").into_owned(),
				));
			}
			if crate::view::reveal_heading(&mut app, pane, &fragment) {
				Ok((true, None))
			} else {
				Ok((
					false,
					Some(stencil_i18n::tr!(
						"cli.plugins_cx_canvas.the_canvas_shows_no_heading",
						fragment = stencil_i18n::Arg::display(&fragment),
					)),
				))
			}
		});
		methods.add_method("get", |lua, cx, pane: i64| {
			let app = borrow(&cx.app)?;
			get(&app.session, app_id(pane))
				.map(|c| info(lua, app_id(pane), c, Content::Full))
				.transpose()
		});
		methods.add_method("list", |lua, cx, ()| {
			let app = borrow(&cx.app)?;
			let out = lua.create_table()?;
			for (pane, c) in list(&app.session) {
				out.push(info(lua, pane, c, Content::Metadata)?)?;
			}
			Ok(out)
		});
	}
}

/// The link fragment `cx.canvas:reveal`'s `target` names: its `anchor`
/// (`setup-guide`, `#setup-guide`, as a link writes it), or the GitHub
/// anchor of its `heading` text (`Setup guide`).
fn reveal_target(target: &Table) -> mlua::Result<String> {
	for pair in target.clone().pairs::<String, mlua::Value>() {
		let (key, _) = pair?;
		if !matches!(key.as_str(), "heading" | "anchor") {
			return Err(mlua::Error::runtime(stencil_i18n::tr!(
				"cli.plugins_cx_canvas.canvas_reveal_has_no_field_heading_anchor",
				key = stencil_i18n::Arg::display(&key),
			)));
		}
	}
	match (target.get::<Option<String>>("heading")?, target.get::<Option<String>>("anchor")?) {
		(Some(heading), None) => Ok(stencil_markdown::anchor::slug(heading.trim())),
		(None, Some(anchor)) if !anchor.trim_start_matches('#').is_empty() => Ok(anchor),
		_ => Err(mlua::Error::runtime(
			stencil_i18n::tr!("cli.plugins_cx_canvas.canvas_reveal_takes_a_heading_or_an")
				.into_owned(),
		)),
	}
}

#[derive(Clone, Copy)]
enum Content {
	Full,
	Metadata,
}

fn info(lua: &Lua, pane: u64, c: Canvas, content: Content) -> mlua::Result<Table> {
	let out = lua.create_table()?;
	out.set("pane", lua_id(pane))?;
	out.set("owner", c.owner)?;
	out.set("title", c.title)?;
	out.set("about", c.about)?;
	if matches!(content, Content::Full) {
		if let Some(view) = c.view {
			out.set("view", lua.to_value(&view)?)?;
		}
		if let Some(dock) = c.dock {
			out.set("dock", lua.to_value(&dock)?)?;
		}
	}
	Ok(out)
}

/// Reconstructs a canvas from this window's replica and queued changes.
pub fn get(session: &Session, pane: u64) -> Option<Canvas> {
	read(session, pane, Content::Full)
}

/// Reads canvas metadata without copying its rendered content.
pub fn metadata(session: &Session, pane: u64) -> Option<Canvas> {
	read(session, pane, Content::Metadata)
}

fn read(session: &Session, pane: u64, content: Content) -> Option<Canvas> {
	let p = session.pane(pane)?;
	if p.plugin.as_ref()?.kind != CANVAS {
		return None;
	}
	let mut state = p.term.as_ref().and_then(|term| {
		let sf = term
			.screen()
			.surfaces()
			.iter()
			.find(|sf| sf.role() == Some("plugin.tern.canvas"))?;
		let doc = sf.doc();
		let main = doc.get("main")?;
		let metadata = doc.get(main.children().first()?.as_ref())?;
		let mut value: Value = serde_json::from_str(metadata.text()).ok()?;
		if matches!(content, Content::Full) {
			value["view"] = main
				.children()
				.get(1)
				.and_then(|id| doc.subtree_wire(id))
				.map_or(Value::Null, node);
			value["dock"] = doc
				.get("dock")
				.and_then(|n| n.children().first())
				.and_then(|id| doc.subtree_wire(id))
				.map_or(Value::Null, node);
		}
		Canvas::from_state(&value).ok()
	});
	let mut decoder = Decoder::default();
	for bytes in session.queued_canvas(pane) {
		for input in decoder.feed(bytes) {
			if let Input::Canvas(value) = input {
				let update = match content {
					Content::Full => Change::from_value(&value).ok()?,
					Content::Metadata => Change {
						owner: value.get("owner")?.as_str()?.to_owned(),
						title: value
							.get("title")
							.and_then(Value::as_str)
							.map(str::to_owned),
						about: value
							.get("about")
							.and_then(Value::as_str)
							.map(str::to_owned),
						..Change::default()
					},
				};
				let c = state.get_or_insert_with(|| Canvas {
					owner: update.owner.clone(),
					title: stencil_i18n::tr!("cli.plugins_cx_canvas.canvas").into_owned(),
					about: String::new(),
					view:  None,
					dock:  None,
				});
				c.apply(update).ok()?;
			}
		}
	}
	state
}

fn node(mut wire: Value) -> Value {
	if let Some(object) = wire.as_object_mut() {
		object.remove("id");
	}
	if let Some(children) = wire.get_mut("c").and_then(Value::as_array_mut) {
		for child in children {
			*child = node(std::mem::take(child));
		}
	}
	wire
}

fn list(session: &Session) -> Vec<(u64, Canvas)> {
	session
		.panes
		.iter()
		.filter_map(|p| metadata(session, p.id).map(|c| (p.id, c)))
		.collect()
}

/// Registers native and Ready host block discovery on the session context.
pub(super) fn session_methods<'a, M: UserDataMethods<SessionCx<'a>>>(methods: &mut M) {
	methods.add_method("block_types", |lua, cx, ()| {
		let app = borrow(&cx.app)?;
		let out = lua.create_table()?;
		let host_id = app.session.current_host();
		if app
			.session
			.plugin_pane(host_id, CANVAS, Vec::new())
			.is_some()
		{
			out.push(lua.to_value(&json!({
				"kind": CANVAS, "title": "Canvas", "icon": "sparkle", "palette": false,
				"fullscreen": false,
			}))?)?;
		}
		if let Some(host) = app.session.host(app.session.current_host()) {
			for entry in host.plugins.catalog.ready() {
				for block in &entry.blocks {
					out.push(lua.to_value(&json!({"kind": format!("{}.{}", entry.id, block.id),
						"title": block.localized_title(),
						"icon": tern_surface::icons::named(&block.icon).map_or("puzzle", |i| i.name()),
						"palette": block.palette, "fullscreen": block.fullscreen}))?)?;
				}
			}
		}
		Ok(out)
	});
}

#[cfg(test)]
mod tests {
	use std::path::PathBuf;

	use super::*;
	use crate::{settings::Settings, view::file::Where};

	#[test]
	fn queued_canvas_is_readable_before_its_transport_starts() {
		let mut s = Session::new(Settings::default(), PathBuf::from("/tmp"), true);
		let pane = s
			.new_plugin_block(crate::session::hosts::LOCAL, CANVAS, Vec::new(), None, Where::Beside)
			.unwrap();
		let change = Change::from_value(&json!({
			"owner": "hello", "title": "CI", "about": "Retry checks the build",
			"view": {"k": "col", "c": [{"k": "text", "p": {"key": "status", "text": "failing"}}]},
		}))
		.unwrap();
		s.write_canvas(pane, canvas::envelope(&change));
		let current = get(&s, pane).unwrap();
		assert_eq!(
			(current.owner.as_str(), current.about.as_str()),
			("hello", "Retry checks the build"),
		);
		let update = Change::from_value(&json!({
			"owner": "hello", "set": {"status": {"k": "text", "p": {"text": "passing"}}},
		}))
		.unwrap();
		s.write_canvas(pane, canvas::envelope(&update));
		assert_eq!(get(&s, pane).unwrap().view.unwrap()["c"][0]["p"]["text"], "passing");
	}

	#[cfg(desktop)]
	#[test]
	fn carly_can_open_and_focus_more_than_three_canvases() {
		let s = Session::new(Settings::default(), PathBuf::from("/tmp"), true);
		let mut app = crate::view::Tern::new(s);
		let lua = Lua::new();
		let existing = app
			.session
			.new_plugin_block(crate::session::hosts::LOCAL, CANVAS, Vec::new(), None, Where::Beside)
			.unwrap();
		app.session.write_canvas(
			existing,
			canvas::envelope(
				&Change::from_value(&json!({
					"owner": "hello", "title": "Plugin canvas",
					"view": {"k": "text", "p": {"text": "Original"}},
				}))
				.unwrap(),
			),
		);
		let caller = Caller::Carly {
			origin: tern_carly::Origin::Task(tern_carly::schedule::TaskId(0)),
			turn:   1,
		};
		super::super::scoped(&lua, &mut app, &caller, |cx| {
			lua.globals().set("cx", cx)?;
			lua.load(
				"
				for i=1,5 do
					local pane, err = cx.canvas:open({title='Canvas '..i})
					assert(pane, err)
					assert(cx.session:focused() == pane)
					cx.canvas:set(pane, {about='Updated'})
				end
				assert(#cx.canvas:list() == 6)
				local other
				for _, canvas in cx.canvas:list() do
					if canvas.owner == 'hello' then other = canvas.pane end
				end
				assert(other)
				cx.canvas:set(other, {title='Updated by Carly', view={k='text', p={text='Carly changed'}}})
				local changed = cx.canvas:get(other)
				assert(changed.owner == 'hello' and changed.title == 'Updated by Carly')
			",
			)
			.exec()
		})
		.expect("Carly canvases");
	}

	#[test]
	fn canvas_methods_reject_unknown_and_empty_changes() {
		let s = Session::new(Settings::default(), PathBuf::from("/tmp"), true);
		let mut app = crate::view::Tern::new(s);
		let lua = Lua::new();
		let caller = Caller::Carly {
			origin: tern_carly::Origin::Task(tern_carly::schedule::TaskId(0)),
			turn:   1,
		};
		super::super::scoped(&lua, &mut app, &caller, |cx| {
			lua.globals().set("cx", cx)?;
			lua.load(
				"
				local terminal = cx.session:focused()
				local pane = assert(cx.canvas:open({title='Checked'}))
				local ok, err = pcall(function() cx.canvas:set(pane, {bogus = 1}) end)
				assert(not ok and tostring(err):find('bogus'), tostring(err))
				assert(not pcall(function() cx.canvas:set(pane, {}) end))
				cx.canvas:set(pane, {title = 'x'})
				assert(not pcall(function() cx.canvas:open({title = 'T', bogus = true}) end))
				-- A heading or an anchor, on a canvas; one it doesn't show is
				-- no error, only false and why.
				assert(not pcall(function() cx.canvas:reveal(pane, {}) end))
				assert(not pcall(function() cx.canvas:reveal(pane, {heading = 'A', anchor = 'a'}) end))
				assert(not pcall(function() cx.canvas:reveal(pane, {line = 3}) end))
				assert(not pcall(function() cx.canvas:reveal(terminal, {anchor = 'a'}) end))
				local shown, why = cx.canvas:reveal(pane, {heading = 'Setup guide'})
				assert(shown == false and why:find('#setup-guide', 1, true), tostring(why))
			",
			)
			.exec()
		})
		.expect("canvas validation");
	}

	/// Runs Carly's `lua` tool with `code` to its answer.
	#[cfg(desktop)]
	fn carly_lua(app: &mut crate::view::Tern, code: &str) {
		use crate::view::carly::{lua, tools::Outcome};

		let call = tern_carly::Call {
			id:     String::from("canvas-event"),
			name:   String::from("lua"),
			origin: tern_carly::Origin::User,
			args:   json!({ "code": code }),
		};
		// A hang guard: a loaded run can take seconds.
		let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
		let mut outcome = lua::run(app, &call);
		let answer = loop {
			assert!(std::time::Instant::now() < deadline, "the Lua call settles");
			match outcome {
				Outcome::Now(answer) => break answer,
				Outcome::Wait(mut pending) => {
					app.poll();
					if let Some(answer) = pending.step(app, std::time::Instant::now()) {
						break answer;
					}
					outcome = Outcome::Wait(pending);
					std::thread::sleep(std::time::Duration::from_millis(1));
				},
			}
		};
		assert!(!answer.error, "{}", answer.text);
	}

	#[cfg(desktop)]
	#[test]
	fn session_events_reach_canvas_handlers_as_clicks() {
		let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
		let mut app = crate::view::Tern::new(Session::new(settings, std::env::temp_dir(), true));
		app.session.set_wake(stencil_thread::Wake::Noop);
		carly_lua(
			&mut app,
			r"
			tern.carly.on_canvas(function(ev, cx)
				local heard = ev.act .. ' from ' .. ev.node .. ': ' .. ev.text
				local status = tern.ui.node('text', {key = 'status', text = heard})
				cx.canvas:set(ev.pane, {set = {status = status}})
				return true
			end)
			local pane = assert(cx.canvas:open {
				title = 'CI',
				view = tern.ui.col({
					tern.ui.node('text', {key = 'status', text = 'failing'}),
					tern.ui.node('badge', {key = 'retry', text = 'Retry',
						actions = {click = 'retry'}}),
				}),
			})
			-- Sent before the canvas has even reached the pane, naming the
			-- badge by the id its click would carry.
			cx.session:event(pane, {ev = 'action', id = 'main.1.retry', act = 'retry'})
			assert(not pcall(function() cx.session:event(pane, {ev = 'toggle', id = 'retry'}) end))
			",
		);
		let pane = app
			.session
			.panes
			.iter()
			.find(|p| p.plugin.as_ref().is_some_and(|p| p.kind == CANVAS))
			.expect("Lua opened a canvas")
			.id;
		let status = |app: &crate::view::Tern| {
			get(&app.session, pane)
				.and_then(|c| c.view)
				.map(|v| v["c"][0]["p"]["text"].clone())
		};
		let heard = |app: &mut crate::view::Tern, want: &str| {
			let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
			while status(&*app) != Some(json!(want)) {
				assert!(
					std::time::Instant::now() < deadline,
					"the canvas handler hears {want:?}, not {:?}",
					status(&*app),
				);
				app.poll();
				std::thread::sleep(std::time::Duration::from_millis(1));
			}
		};
		heard(&mut app, "retry from main.1.retry: Retry");
		// An action sent right after an update reads the updated node.
		carly_lua(
			&mut app,
			r"
			local pane
			for _, canvas in cx.canvas:list() do
				if canvas.title == 'CI' then pane = canvas.pane end
			end
			cx.canvas:set(pane, {set = {retry = tern.ui.node('badge', {key = 'retry',
				text = 'Retry now', actions = {click = 'retry'}})}})
			cx.session:event(pane, {ev = 'action', id = 'main.1.retry', act = 'retry'})
			",
		);
		heard(&mut app, "retry from main.1.retry: Retry now");
	}

	#[test]
	fn a_ratio_opens_the_block_at_its_share_from_the_first_layout() {
		let s = Session::new(Settings::default(), PathBuf::from("/tmp"), true);
		let mut app = crate::view::Tern::new(s);
		let terminal = app.session.focus_id().unwrap();
		let lua = Lua::new();
		let caller = Caller::Carly {
			origin: tern_carly::Origin::Task(tern_carly::schedule::TaskId(0)),
			turn:   1,
		};
		let (sidebar, below) = super::super::scoped(&lua, &mut app, &caller, |cx| {
			lua.globals().set("cx", cx)?;
			lua.load(
				"
				local function raises(spec, want)
					local ok, err = pcall(function() cx.canvas:open(spec) end)
					assert(not ok and tostring(err):find(want, 1, true), tostring(err))
				end
				raises({title = 'T', ratio = 0}, 'ratio')
				raises({title = 'T', ratio = 1}, 'ratio')
				raises({title = 'T', dir = 'sideways'}, 'direction')
				raises({title = 'T', how = 'tab', dir = 'left'}, 'target and dir')
				raises({title = 'T', target = 999999}, 'no pane')
				local terminal = cx.session:focused()
				local sidebar = assert(cx.canvas:open({
					title = 'Outline', md = 'x', focus = false,
					target = terminal, dir = 'left', ratio = 0.25,
				}))
				assert(cx.session:focused() == terminal)
				local below = assert(cx:new_block('tern.canvas', nil, 'below',
					{focus = false, ratio = 0.3}))
				return sidebar, below
			",
			)
			.eval::<(i64, i64)>()
		})
		.expect("placed canvases");
		let (sidebar, below) = (app_id(sidebar), app_id(below));
		assert_eq!(app.session.focus_id(), Some(terminal), "focus stays put");
		let at = app.session.tab_of(sidebar).unwrap();
		let (rects, _) = app.session.tabs[at].root.layout(crate::layout::FULL);
		let rect = |id: u64| rects.iter().find(|(p, _)| *p == id).unwrap().1;
		let near = |a: f32, b: f32| (a - b).abs() < 1e-4;
		// The sidebar takes the left quarter, the terminal and the block
		// below it share the rest: the block 30% of the terminal's column.
		let (s, t, b) = (rect(sidebar), rect(terminal), rect(below));
		assert!(near(s.x, 0.0) && near(s.w, 0.25), "{s:?}");
		assert!(near(t.x, 0.25) && near(t.w, 0.75), "{t:?}");
		assert!(near(b.h, 0.3) && near(b.y, 0.7) && near(b.x, 0.25), "{b:?}");
	}

	#[test]
	fn ordinary_panes_are_not_canvases() {
		let s = Session::new(Settings::default(), PathBuf::from("/tmp"), true);
		assert!(get(&s, s.focus_id().unwrap()).is_none());
	}
}
