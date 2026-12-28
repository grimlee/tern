//! `cx.cap`: the window's native capabilities ([`Tern::capabilities`]) for a
//! window entry, reached only through the names its package declares. Views
//! are host-owned and independent of any mounted pane: a handle is opaque, a
//! page is pulled only when asked for, and a subscription settles on the next
//! published revision.

use std::rc::Rc;

use mlua::{AnyUserData, Lua, Table, UserData, UserDataMethods, Value};
use serde_json::Value as Json;
use tern_plugins::{
	api::json,
	replica::cap::{Access, Capability, Caps, Inbox, Reply, View, authorize},
	vm::Awaitable,
};

use super::{Shared, app_id, borrow};
use crate::view::Tern;

/// The capability names a package declared (`plugin.toml` `capabilities`).
pub(crate) struct Grants(pub Vec<String>);

pub(super) struct CapCx<'a> {
	pub app:    Shared<'a>,
	pub caller: Rc<crate::plugins::ops::Caller>,
}

/// An opaque view a window entry opened; it pins neither a pane nor its rows.
#[derive(Clone)]
struct Handle {
	cap:  String,
	view: Rc<dyn View>,
}
impl UserData for Handle {}

#[derive(Clone)]
enum Target {
	View(Handle),
	Cap(String),
}

fn runtime(e: String) -> mlua::Error {
	mlua::Error::runtime(e)
}

impl CapCx<'_> {
	/// What this caller may reach: Carly the whole registry, a package's
	/// window entry what the user approved of its declared names (approval
	/// key `<plugin>/window`), on this machine, for this call.
	fn caps(&self, lua: &Lua, app: &Tern) -> Caps {
		if self.caller.is_carly() {
			return app.capabilities.clone();
		}
		let declared = lua
			.app_data_ref::<Grants>()
			.map(|g| g.0.clone())
			.unwrap_or_default();
		let plugin = match self.caller.as_ref() {
			crate::plugins::ops::Caller::Plugin(id) => id.as_str(),
			_ => "",
		};
		let local = crate::session::hosts::LOCAL;
		let names = authorize(&declared, app.session.plugin_approvals(local, plugin, "window"));
		app.capabilities
			.lease(Access::new(plugin, "window", u64::from(local), None, names))
	}

	fn get(&self, lua: &Lua, name: &str) -> mlua::Result<(Caps, Rc<dyn Capability>)> {
		let app = borrow(&self.app)?;
		let caps = self.caps(lua, &app);
		let cap = caps.get(name).map_err(runtime)?;
		Ok((caps, cap))
	}
}

fn args(v: Option<Value>) -> mlua::Result<Json> {
	v.map_or(Ok(Json::Null), |v| json::to_json(&v))
}

/// One page of `view`: `{revision, len, rows = {{key=, record=}, …}}`,
/// one-based `from`, at most 128 rows.
fn page(lua: &Lua, view: &dyn View, range: Option<Table>) -> mlua::Result<Table> {
	let (mut from, mut rows) = (1usize, 25usize);
	if let Some(r) = range {
		from = r.get::<Option<usize>>("from")?.unwrap_or(1).max(1);
		rows = r.get::<Option<usize>>("rows")?.unwrap_or(25).clamp(1, 128);
	}
	let len = view.len();
	let out = lua.create_table_with_capacity(0, 3)?;
	out.set("revision", view.revision())?;
	out.set("len", len)?;
	let list = lua.create_table()?;
	for i in (from - 1).min(len)..(from - 1 + rows).min(len) {
		let row = lua.create_table_with_capacity(0, 2)?;
		row.set("key", view.key(i).0)?;
		row.set("record", json::from_json(lua, &view.row(i))?)?;
		list.raw_push(row)?;
	}
	out.set("rows", list)?;
	Ok(out)
}

impl UserData for CapCx<'_> {
	fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
		methods.add_method(
			"embed",
			|lua, cx, (name, recipient, token, source): (String, Value, String, i64)| {
				let crate::plugins::ops::Caller::Plugin(owner) = cx.caller.as_ref() else {
					return Err(mlua::Error::runtime(
						"native grants require the recipient's window plugin",
					));
				};
				let kind = crate::view::replica::Resource::named(&name).map_err(runtime)?;
				if !lua
					.app_data_ref::<Grants>()
					.is_some_and(|g| g.0.iter().any(|grant| grant == kind.permission()))
				{
					return Err(runtime(format!("capability permission denied: {}", kind.permission())));
				}
				let mut app = borrow(&cx.app)?;
				// A pane id names one of its panes; a string, one of its own
				// `tern.ui.mount` ids (a window slot or lens block, no pane).
				match recipient {
					Value::String(mount) => crate::view::replica::attach_mount_from_window(
						&mut app,
						owner,
						&mount.to_str()?,
						&token,
						kind,
						app_id(source),
					),
					Value::Integer(_) | Value::Number(_) => crate::view::replica::attach_from_window(
						&mut app,
						owner,
						app_id(lua.unpack::<i64>(recipient)?),
						&token,
						kind,
						app_id(source),
					),
					_ => Err("embed takes a pane id or a mount id".into()),
				}
				.map_err(runtime)
			},
		);
		methods.add_method("open", |lua, cx, (name, params): (String, Option<Value>)| {
			let (caps, cap) = cx.get(lua, &name)?;
			let view = cap.open(&caps.access(), &args(params)?).map_err(runtime)?;
			lua.create_userdata(Handle { cap: name, view })
		});
		methods.add_method("pull", |lua, cx, (h, range): (AnyUserData, Option<Table>)| {
			let h = h.borrow::<Handle>()?.clone();
			// A revoked or undeclared capability's views stop answering.
			cx.get(lua, &h.cap)?;
			page(lua, h.view.as_ref(), range)
		});
		methods.add_method("request", |lua, cx, (name, op, a): (String, String, Option<Value>)| {
			let (caps, cap) = cx.get(lua, &name)?;
			json::from_json(
				lua,
				&cap
					.request(&caps.access(), &op, &args(a)?)
					.map_err(runtime)?,
			)
		});
		methods.add_method("call", |lua, cx, (name, op, a): (String, String, Option<Value>)| {
			let (caps, cap) = cx.get(lua, &name)?;
			let a = args(a)?;
			let request = Awaitable::hold(lua, "capability call")?;
			let ticket = request.borrow::<Awaitable>()?.id;
			let inbox = {
				let mut app = borrow(&cx.app)?;
				app.subscriptions.calls.push((lua.clone(), ticket));
				app.subscriptions.inbox.clone()
			};
			cap.call(&caps.access(), &op, &a, Reply::new(ticket, &inbox));
			let mut app = borrow(&cx.app)?;
			settle_replies(&mut app);
			Ok(request)
		});
		methods.add_method("subscribe", |lua, cx, (target, since): (Value, u64)| {
			let target = match target {
				Value::String(s) => Target::Cap(s.to_str()?.to_string()),
				Value::UserData(h) => Target::View(h.borrow::<Handle>()?.clone()),
				_ => return Err(runtime("subscribe takes a view or a capability name".into())),
			};
			let name = match &target {
				Target::View(h) => h.cap.clone(),
				Target::Cap(n) => n.clone(),
			};
			let (caps, _) = cx.get(lua, &name)?;
			let mut app = borrow(&cx.app)?;
			if app
				.subscriptions
				.watches
				.iter()
				.filter(|w| w.lua.weak() == lua.weak())
				.count()
				>= 64
			{
				return Err(runtime("too many pending capability subscriptions".into()));
			}
			let request = Awaitable::hold(lua, "capability change")?;
			let ticket = request.borrow::<Awaitable>()?.id;
			app.subscriptions
				.watches
				.push(Watch { lua: lua.clone(), ticket, target, since, caps });
			publish(&mut app);
			Ok(request)
		});
	}
}

struct Watch {
	lua:    Lua,
	ticket: u64,
	target: Target,
	since:  u64,
	/// The subscriber's scope, re-checked at every publish.
	caps:   Caps,
}
impl Watch {
	fn revision(&self) -> Result<u64, String> {
		match &self.target {
			Target::View(h) => {
				self.caps.get(&h.cap)?;
				Ok(h.view.revision())
			},
			Target::Cap(name) => Ok(self.caps.get(name)?.revision()),
		}
	}
}

/// Window entries' pending subscriptions and calls.
#[derive(Default)]
pub(crate) struct Subscriptions {
	watches:  Vec<Watch>,
	calls:    Vec<(Lua, u64)>,
	inbox:    Inbox,
	occluded: bool,
}

/// Occlusion can lift without a provider publishing. A single visibility
/// edge releases the latest paused revision; ordinary animation frames don't
/// inspect subscriptions.
pub(crate) fn visibility(app: &mut Tern) {
	if !app.subscriptions.watches.is_empty() && app.subscriptions.occluded != app.ui.occluded() {
		publish(app);
	}
}

fn settle_replies(app: &mut Tern) {
	let replies = std::mem::take(&mut *app.subscriptions.inbox.borrow_mut());
	for (ticket, result) in replies {
		let Some(at) = app
			.subscriptions
			.calls
			.iter()
			.position(|(_, t)| *t == ticket)
		else {
			continue;
		};
		let (lua, ticket) = app.subscriptions.calls.swap_remove(at);
		let result = result.and_then(|v| json::from_json(&lua, &v).map_err(|e| e.to_string()));
		Awaitable::settle(&lua, ticket, result);
	}
}

/// Invoked after providers land (they call it with their own revision bump)
/// or pane visibility changes, never by a timer. While the window is hidden
/// changes coalesce to the latest revision.
pub(crate) fn publish(app: &mut Tern) {
	settle_replies(app);
	app.subscriptions.occluded = app.ui.occluded();
	let mut index = 0;
	while let Some(w) = app.subscriptions.watches.get(index) {
		let result = match w.revision() {
			Err(reason) => Err(reason),
			Ok(rev) if rev == w.since || app.ui.occluded() => {
				index += 1;
				continue;
			},
			Ok(rev) => Ok(Value::Number(rev as f64)),
		};
		let w = app.subscriptions.watches.swap_remove(index);
		Awaitable::settle(&w.lua, w.ticket, result);
	}
}

/// End a window entry's subscriptions and calls with its VM.
pub(crate) fn cancel(app: &mut Tern, lua: &Lua) {
	let mine = |l: &Lua| l.weak() == lua.weak();
	app.subscriptions.watches.retain(|w| {
		if !mine(&w.lua) {
			return true;
		}
		Awaitable::settle(&w.lua, w.ticket, Err("capability subscriber unloaded".into()));
		false
	});
	app.subscriptions.calls.retain(|(l, ticket)| {
		if !mine(l) {
			return true;
		}
		Awaitable::settle(l, *ticket, Err("capability caller unloaded".into()));
		false
	});
}

#[cfg(test)]
mod tests {
	use std::cell::{Cell, RefCell};

	use tern_plugins::replica::cap::Signal;

	use super::*;
	use crate::{
		plugins::{cx, ops::Caller},
		session::Session,
		settings::Settings,
	};

	/// A provider with its own rows, independent of any pane.
	#[derive(Default)]
	struct Rows {
		rows:     RefCell<Vec<u64>>,
		revision: Cell<u64>,
		signal:   Signal,
		calls:    RefCell<Vec<Reply>>,
	}
	struct Sorted(Rc<Rows>, bool);
	impl View for Sorted {
		fn revision(&self) -> u64 {
			self.0.revision.get()
		}

		fn len(&self) -> usize {
			self.0.rows.borrow().len()
		}

		fn key(&self, index: usize) -> (u64, u64) {
			let rows = self.0.rows.borrow();
			let k = if self.1 {
				rows[rows.len() - 1 - index]
			} else {
				rows[index]
			};
			(k, k)
		}

		fn row(&self, index: usize) -> Json {
			serde_json::json!({ "pid": self.key(index).0 })
		}

		fn index_of(&self, key: u64) -> Option<usize> {
			(0..self.len()).find(|&i| self.key(i).0 == key)
		}
	}
	struct Provider(Rc<Rows>);
	impl Capability for Provider {
		fn open(&self, _: &Access, params: &Json) -> Result<Rc<dyn View>, String> {
			Ok(Rc::new(Sorted(self.0.clone(), params["descending"] == true)))
		}

		fn call(&self, _: &Access, op: &str, _: &Json, reply: Reply) {
			if op == "kill" {
				self.0.calls.borrow_mut().push(reply);
			} else {
				reply.settle(Err(format!("unknown call: {op}")));
			}
		}

		fn revision(&self) -> u64 {
			self.0.revision.get()
		}

		fn signal(&self) -> &Signal {
			&self.0.signal
		}
	}

	#[test]
	fn declared_capabilities_page_subscribe_and_end_with_the_entry() {
		let vm = crate::plugins::test_vm("scope-test");
		let lua = vm.lua();
		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		let data = Rc::new(Rows { rows: RefCell::new((1..=1000).collect()), ..Rows::default() });
		app.capabilities
			.grant("procs", Rc::new(Provider(data.clone())));
		app.capabilities
			.grant("secrets", Rc::new(Provider(Rc::default())));
		let caller = Caller::Plugin("scope-test".into());
		let run = |app: &mut Tern, code: &str| {
			vm.call("cap", std::time::Duration::from_secs(10), |lua| {
				cx::scoped(lua, app, &caller, |cx| {
					lua.globals().set("cx", cx)?;
					lua.load(code).exec()
				})
			})
		};
		// Nothing is reachable before the package declares it.
		assert!(
			run(&mut app, "cx.cap:open('procs')")
				.unwrap_err()
				.message
				.contains("not granted")
		);
		lua.set_app_data(Grants(vec!["procs".into()]));
		// Declaring it is not enough: the user approves the window entry's names.
		assert!(
			run(&mut app, "cx.cap:open('procs')")
				.unwrap_err()
				.message
				.contains("not granted")
		);
		app.session
			.settings
			.plugin_grants
			.insert("scope-test/window".into(), vec!["procs".into(), "secrets".into()]);
		assert!(
			run(&mut app, "cx.cap:open('secrets')")
				.unwrap_err()
				.message
				.contains("not granted")
		);
		run(
			&mut app,
			"h=cx.cap:open('procs',{descending=true}); p=cx.cap:pull(h,{from=3,rows=2}); \
			 assert(p.len==1000 and #p.rows==2 and p.rows[1].record.pid==998); \
			 w=cx.cap:subscribe(h,p.revision); k=cx.cap:call('procs','kill',{pids={1}})",
		)
		.unwrap();
		let ticket = |name: &str| {
			lua.globals()
				.get::<AnyUserData>(name)
				.unwrap()
				.borrow::<Awaitable>()
				.unwrap()
				.id
		};
		let (watch, kill) = (ticket("w"), ticket("k"));
		assert!(vm.outcome(watch).is_none() && vm.outcome(kill).is_none());
		// A provider change settles the subscription on the next publish,
		// with no pane mounted anywhere.
		data.revision.set(1);
		data
			.calls
			.borrow_mut()
			.pop()
			.unwrap()
			.settle(Ok(serde_json::json!("done")));
		publish(&mut app);
		assert!(vm.outcome(watch).unwrap().is_ok());
		assert!(vm.outcome(kill).unwrap().is_ok());
		// Revoking the capability ends its views and pending subscriptions.
		run(&mut app, "w=cx.cap:subscribe(h,1)").unwrap();
		let watch = ticket("w");
		app.capabilities.revoke("procs");
		publish(&mut app);
		assert!(
			vm.outcome(watch)
				.unwrap()
				.unwrap_err()
				.contains("not granted")
		);
		assert!(
			run(&mut app, "cx.cap:pull(h)")
				.unwrap_err()
				.message
				.contains("not granted")
		);
		app.capabilities
			.grant("procs", Rc::new(Provider(data.clone())));
		run(&mut app, "w=cx.cap:subscribe('procs',1)").unwrap();
		let watch = ticket("w");
		cancel(&mut app, lua);
		assert!(vm.outcome(watch).unwrap().unwrap_err().contains("unloaded"));
	}

	#[test]
	fn two_vms_subscribe_and_cancelling_one_preserves_the_other() {
		use tern_plugins::vm::Vm;
		let vm_a = crate::plugins::test_vm("plugin-a");
		let vm_b = crate::plugins::test_vm("plugin-b");
		vm_a.lua().set_app_data(Grants(vec!["procs".into()]));
		vm_b.lua().set_app_data(Grants(vec!["procs".into()]));
		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		let data = Rc::new(Rows { rows: RefCell::new(vec![1]), ..Rows::default() });
		app.capabilities
			.grant("procs", Rc::new(Provider(data.clone())));
		app.session
			.settings
			.plugin_grants
			.insert("plugin-a/window".into(), vec!["procs".into()]);
		app.session
			.settings
			.plugin_grants
			.insert("plugin-b/window".into(), vec!["procs".into()]);
		let subscribe = |vm: &Vm, id: &str, app: &mut Tern| -> u64 {
			let caller = Caller::Plugin(id.into());
			vm.call("cap", std::time::Duration::from_secs(10), |lua| {
				cx::scoped(lua, app, &caller, |cx| {
					lua.globals().set("cx", cx)?;
					lua.load("w = cx.cap:subscribe('procs', 0)").exec()
				})
			})
			.unwrap();
			vm.lua()
				.globals()
				.get::<AnyUserData>("w")
				.unwrap()
				.borrow::<Awaitable>()
				.unwrap()
				.id
		};
		let watch_a = subscribe(&vm_a, "plugin-a", &mut app);
		let watch_b = subscribe(&vm_b, "plugin-b", &mut app);
		cancel(&mut app, vm_b.lua());
		assert!(
			vm_b
				.outcome(watch_b)
				.unwrap()
				.unwrap_err()
				.contains("unloaded")
		);
		assert!(vm_a.outcome(watch_a).is_none());
		data.revision.set(1);
		publish(&mut app);
		assert!(vm_a.outcome(watch_a).unwrap().is_ok());
	}
}
