//! Typed capability broker. A host grants named providers to exactly one
//! replica instance; the script reaches only those names, through opaque view
//! handles it cannot forge or share with another instance. Providers own their
//! data: a view answers its length, row identities and single records, so a
//! script pulls just the rows it shows.
//!
//! Nothing a package declares is trusted by itself: an instance reaches the
//! names [`authorize`] leaves of its entry's declaration after the user's
//! approval, through an [`Access`] lease bound to its plugin, entry, host
//! connection and pane. Native windows and the daemon's browser VMs build
//! the lease the same way; revoking it (unmount, reload, connection switch,
//! withdrawn approval) fails every later access and every open view.

use std::{
	cell::{Cell, RefCell},
	collections::{BTreeMap, HashMap},
	rc::{Rc, Weak},
};

use serde_json::Value as Json;
use stencil_ui::Document;

/// A host-owned, revisioned projection of a dataset in its display order.
pub trait View {
	/// Changes whenever length, order or any row's record changes.
	fn revision(&self) -> u64;
	/// Number of rows (for a grid, of items).
	fn len(&self) -> usize;
	/// Stable identity and content stamp of row `index < len`. The stamp changes
	/// when the row's record changes, so unchanged visible rows are not
	/// rendered again.
	fn key(&self, index: usize) -> (u64, u64);
	/// The record a script renders for row `index`. Asked only for rows that
	/// enter the visible window or whose stamp changed.
	fn row(&self, index: usize) -> Json;
	/// Current index of the row keyed `key`.
	fn index_of(&self, key: u64) -> Option<usize>;
}

/// A named, typed service a host grants one instance. Every entry point
/// names the caller's [`Access`]: a provider serves only `cx.host`'s
/// resources, and a write asks [`Access::write`] first.
pub trait Capability {
	/// A view over the provider's data with script parameters (sort, filter…).
	fn open(&self, cx: &Access, params: &Json) -> Result<Rc<dyn View>, String> {
		let _ = (cx, params);
		Err("capability has no views".into())
	}

	/// A pure, synchronous read.
	fn request(&self, cx: &Access, op: &str, args: &Json) -> Result<Json, String> {
		let _ = (cx, args);
		Err(format!("unknown request: {op}"))
	}

	/// An effect. Settle `reply` now or later (after a confirmation); its
	/// result reaches the script's `reply` hook after the current hook or on
	/// the provider's next [`Signal::publish`].
	fn call(&self, cx: &Access, op: &str, args: &Json, reply: Reply) {
		let _ = (cx, args);
		reply.settle(Err(format!("unknown call: {op}")));
	}

	/// Revision of the capability's own state, for `ui.cap.subscribe(name)`.
	fn revision(&self) -> u64 {
		0
	}

	/// Published by the provider after its producers land.
	fn signal(&self) -> &Signal;
}

/// A listener: a window instance patches `Some(document)` at once; a hosted
/// (daemon or browser-connection) VM has none and schedules its own turn.
pub type Wake = dyn Fn(Option<&mut Document>);

/// Change notification from a provider to every instance using it. Instances
/// listen weakly: an unmounted instance stops hearing without unregistering.
#[derive(Clone, Default)]
pub struct Signal(Rc<RefCell<Vec<Weak<Wake>>>>);
impl Signal {
	/// Let every live listener re-read revisions: window-side providers pass
	/// the document their instances draw into, daemon-side ones `None`. Call
	/// after the provider's own data landed, never from a timer.
	pub fn publish(&self, mut doc: Option<&mut Document>) {
		let live: Vec<Rc<Wake>> = {
			let mut list = self.0.borrow_mut();
			list.retain(|w| w.strong_count() > 0);
			list.iter().filter_map(Weak::upgrade).collect()
		};
		for wake in live {
			wake(doc.as_deref_mut());
		}
	}

	#[cfg(native)]
	pub(super) fn listen(&self, wake: &Rc<Wake>) {
		let mut list = self.0.borrow_mut();
		if !list
			.iter()
			.any(|w| w.upgrade().is_some_and(|w| Rc::ptr_eq(&w, wake)))
		{
			list.push(Rc::downgrade(wake));
		}
	}
}

/// Where settled replies wait until their caller's next turn.
pub type Inbox = Rc<RefCell<Vec<(u64, Result<Json, String>)>>>;

/// The pending answer to one `ui.cap.call`. Settling after the instance
/// unmounted does nothing.
pub struct Reply {
	ticket: u64,
	inbox:  Weak<RefCell<Vec<(u64, Result<Json, String>)>>>,
}
impl Reply {
	/// A reply that lands in `inbox` under `ticket`.
	pub fn new(ticket: u64, inbox: &Inbox) -> Self {
		Self { ticket, inbox: Rc::downgrade(inbox) }
	}

	/// Answer the call.
	pub fn settle(self, result: Result<Json, String>) {
		if let Some(inbox) = self.inbox.upgrade() {
			inbox.borrow_mut().push((self.ticket, result));
		}
	}
}

/// The providers Tern knows, one per resource. A declaration naming anything
/// else is ignored.
pub const PROVIDERS: &[&str] =
	&["board", "clipboard", "db", "files", "git", "lsp", "procs", "session", "settings", "tools"];

/// The settings a `settings` lease reads and, with `settings.write` and a
/// gesture, changes: the viewer's own appearance, nothing that reaches
/// processes, files or other plugins.
pub const SETTINGS: &[&str] =
	&["theme", "font_size", "ui_font_size", "font_family", "density", "layout", "language"];

/// Providers whose writes a package may ask for as `<name>.write`; the rest
/// only read (`clipboard` only writes, always under a gesture).
pub const WRITABLE: &[&str] = &["board", "files", "git", "settings", "tools"];

/// Capabilities that belong to a package's window entry (`tern.tools`) and
/// cannot be declared on a restricted `[ui.<name>]` entry.
pub const WINDOW_ONLY: &[&str] = &["tools"];

/// The user's approvals by [`approval_key`]: the capability names each UI
/// entry may reach. Host settings (`plugin_grants`) hold them.
pub type Approvals = BTreeMap<String, Vec<String>>;

/// The [`Approvals`] key of a package's entry: `<plugin>/<entry>` (a window
/// entry is `window`).
pub fn approval_key(plugin: &str, entry: &str) -> String {
	format!("{plugin}/{entry}")
}

/// Whether `name` is a capability Tern provides (`git`, `board.write`…).
pub fn known(name: &str) -> bool {
	match name.strip_suffix(".write") {
		Some(base) => WRITABLE.contains(&base),
		None => PROVIDERS.contains(&name),
	}
}

/// Whether `name` is valid only at top-level `capabilities` (a window entry),
/// not on a restricted `[ui.<name>]` bundle.
pub fn window_only(name: &str) -> bool {
	let base = name.strip_suffix(".write").unwrap_or(name);
	WINDOW_ONLY.contains(&base)
}

/// The names an entry may reach: what it declared, Tern provides and the
/// user approved for it. A write scope stands only beside its read scope.
/// Self-declaration alone grants nothing.
pub fn authorize(declared: &[String], approved: &[String]) -> Vec<String> {
	let ok =
		|n: &str| known(n) && declared.iter().any(|d| d == n) && approved.iter().any(|a| a == n);
	let mut names: Vec<String> = declared
		.iter()
		.filter(|n| ok(n) && n.strip_suffix(".write").is_none_or(ok))
		.cloned()
		.collect();
	names.sort();
	names.dedup();
	names
}

/// One instance's lease on its capabilities: whose it is, which connection
/// and pane it renders for, and the authorized names. Providers read it on
/// every access; [`Self::revoke`] ends it.
#[derive(Debug)]
pub struct Access {
	/// The package.
	pub plugin: String,
	/// Its UI entry (`window` for a window entry).
	pub entry:  String,
	/// The connection (host) the instance renders for. Providers serve this
	/// host's resources alone.
	pub host:   u64,
	/// The pane the instance is mounted for; `None` for window slots.
	pub pane:   Option<u64>,
	names:      Rc<[String]>,
	gesture:    Cell<bool>,
	live:       Cell<bool>,
}
impl Access {
	/// A live lease over `names` (already [`authorize`]d).
	pub fn new(
		plugin: impl Into<String>,
		entry: impl Into<String>,
		host: u64,
		pane: Option<u64>,
		names: Vec<String>,
	) -> Rc<Self> {
		Rc::new(Self {
			plugin: plugin.into(),
			entry: entry.into(),
			host,
			pane,
			names: names.into(),
			gesture: Cell::new(false),
			live: Cell::new(true),
		})
	}

	/// Whether the lease includes `name`.
	pub fn allows(&self, name: &str) -> bool {
		self.names.iter().any(|n| n == name)
	}

	/// The authorized names.
	pub fn names(&self) -> &[String] {
		&self.names
	}

	/// Whether the instance is handling a user's activation (a click, a key
	/// press, a submit) right now.
	pub fn gesture(&self) -> bool {
		self.gesture.get()
	}

	/// Whether the lease still holds.
	pub fn live(&self) -> bool {
		self.live.get()
	}

	/// End the lease: every later access and open view fails.
	pub fn revoke(&self) {
		self.live.set(false);
	}

	/// Whether the lease may reach a resource on connection `host`: only its
	/// own (a host's unleased use reaches any).
	pub fn same_host(&self, host: u64) -> Result<(), String> {
		if self.plugin.is_empty() || self.host == host {
			Ok(())
		} else {
			Err("resource is on another connection".into())
		}
	}

	/// Whether `provider` may write now: its `.write` scope approved and a
	/// user gesture in progress on a live lease.
	pub fn write(&self, provider: &str) -> Result<(), String> {
		if !self.live() {
			return Err("capability revoked".into());
		}
		if !self.allows(&format!("{provider}.write")) {
			return Err(format!("{provider}.write not granted"));
		}
		if !self.gesture() {
			return Err(format!("{provider} writes need a user gesture"));
		}
		Ok(())
	}

	/// Runs `f` as part of a user's activation: the replica runtime wraps a
	/// click's, key press's or submit's hook in it. Scripts cannot reach it.
	pub fn during_gesture<R>(&self, f: impl FnOnce() -> R) -> R {
		let before = self.gesture.replace(true);
		let r = f();
		self.gesture.set(before);
		r
	}
}

/// The access of a registry handle no lease scopes (a host's own use and its
/// tests): every grant, no writes.
fn unleased() -> Rc<Access> {
	thread_local!(static HOST: Rc<Access> = Access::new("", "", 0, None, Vec::new()));
	HOST.with(Rc::clone)
}

/// Named capabilities: an application's registry, or one instance's lease on
/// it ([`Self::lease`]). Grants and revocations apply to the next script
/// access.
#[derive(Clone, Default)]
pub struct Caps {
	map:    Rc<RefCell<HashMap<String, Rc<dyn Capability>>>>,
	/// The lease this handle reaches through; `None` reaches every grant.
	access: Option<Rc<Access>>,
}
impl Caps {
	/// Grant `cap` under `name`, replacing an earlier grant of that name.
	/// One provider per resource: a second grant replaces the first.
	pub fn grant(&self, name: impl Into<String>, cap: Rc<dyn Capability>) {
		self.map.borrow_mut().insert(name.into(), cap);
	}

	/// Withdraw `name`; open views of it fail on their next use.
	pub fn revoke(&self, name: &str) {
		self.map.borrow_mut().remove(name);
	}

	/// The registry seen through `access` only: its authorized provider
	/// names, while it is live. Later grants of those names show.
	pub fn lease(&self, access: Rc<Access>) -> Self {
		Self { map: self.map.clone(), access: Some(access) }
	}

	/// The lease this handle reaches through.
	pub fn access(&self) -> Rc<Access> {
		self.access.clone().unwrap_or_else(unleased)
	}

	/// The named capability, if granted, in scope and the lease is live.
	pub fn get(&self, name: &str) -> Result<Rc<dyn Capability>, String> {
		if let Some(access) = &self.access {
			if !access.live() {
				return Err(format!("capability revoked: {name}"));
			}
			if !access.allows(name) {
				return Err(format!("capability not granted: {name}"));
			}
		}
		self
			.map
			.borrow()
			.get(name)
			.cloned()
			.ok_or_else(|| format!("capability not granted: {name}"))
	}
}

/// Name-resolved host icon set (the app's generated `Icon::ALL`).
pub type Icons = fn(&str) -> Option<stencil_icons::AnyIcon>;

#[cfg(test)]
mod tests {
	use super::*;

	struct Echo(Signal);
	impl Capability for Echo {
		fn request(&self, cx: &Access, op: &str, _: &Json) -> Result<Json, String> {
			cx.write("board")?;
			Ok(Json::String(op.into()))
		}

		fn signal(&self) -> &Signal {
			&self.0
		}
	}

	fn names(v: &[&str]) -> Vec<String> {
		v.iter().map(|s| (*s).to_owned()).collect()
	}

	#[test]
	fn self_declared_names_grant_nothing_without_approval() {
		let declared = names(&["git", "board", "board.write", "net.raw", "files.write"]);
		assert!(authorize(&declared, &[]).is_empty());
		let approved = names(&["git", "board.write", "net.raw", "files.write", "db"]);
		// `board.write` stands only beside an approved `board`; unknown names
		// and undeclared approvals never pass.
		assert_eq!(authorize(&declared, &approved), names(&["git"]));
		let approved = names(&["git", "board", "board.write"]);
		assert_eq!(authorize(&declared, &approved), names(&["board", "board.write", "git"]));
		let tools_declared = names(&["tools", "tools.write"]);
		assert!(authorize(&tools_declared, &names(&["tools.write"])).is_empty());
		assert_eq!(authorize(&tools_declared, &names(&["tools"])), names(&["tools"]));
		assert_eq!(
			authorize(&tools_declared, &names(&["tools", "tools.write"])),
			names(&["tools", "tools.write"])
		);
	}

	#[test]
	fn revoked_lease_denies_every_name_and_writes_need_a_gesture() {
		let registry = Caps::default();
		registry.grant("board", Rc::new(Echo(Signal::default())));
		registry.grant("git", Rc::new(Echo(Signal::default())));
		let access = Access::new("p", "main", 7, Some(3), names(&["board", "board.write"]));
		let caps = registry.lease(access.clone());
		assert!(caps.get("git").is_err(), "an unapproved name is not reachable");
		let board = caps.get("board").unwrap();
		assert!(board.request(&access, "x", &Json::Null).is_err(), "no gesture, no write");
		access.during_gesture(|| assert!(board.request(&access, "x", &Json::Null).is_ok()));
		access.revoke();
		assert!(caps.get("board").is_err(), "revoked leases reach nothing");
		assert!(
			access
				.during_gesture(|| board.request(&access, "x", &Json::Null))
				.is_err()
		);
	}
}

/// Default resolver over the generic stencil glyphs.
pub fn stencil_icons(name: &str) -> Option<stencil_icons::AnyIcon> {
	let all = stencil_icons::Icon::ALL;
	all.binary_search_by(|i| i.name().cmp(name))
		.ok()
		.map(|i| all[i].any())
}

/// Everything a host hands one instance at mount: native leaves, capabilities
/// (leased, [`Caps::lease`]) and the icon names it may display.
#[derive(Default)]
pub struct Host {
	/// Native subtrees the instance may embed by token.
	pub leases: super::NativeLeases,
	/// Named capability grants.
	pub caps:   Caps,
	/// Icon names (`None`: the generic stencil glyphs).
	pub icons:  Option<Icons>,
	/// Light physical feedback as a gesture crosses a threshold (a swipe's
	/// reveal or commit point); hosts without an actuator leave it `None`.
	pub feel:   Option<Rc<dyn Fn()>>,
}
