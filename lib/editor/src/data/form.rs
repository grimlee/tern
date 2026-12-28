//! A package manifest as a form: `package.json` and `Cargo.toml`.
//!
//! The head names the package: its name, its version in a pill with a bump
//! menu, its description and chips for the facts people check (npm: private,
//! module type, package manager, engines; Cargo: edition, Rust version,
//! license — fields the workspace sets show its value behind a link that
//! opens the root manifest beside). Below, the left column holds the npm
//! scripts (run in a pane beside, their last run's state on the row) or the
//! Cargo features (what each turns on, and for the selected one which
//! crates it pulls in), then the top-level fields the form doesn't show,
//! which open the outline. The right column holds the dependencies, a tab
//! per table: the range as written, what the lockfile beside the manifest
//! locked (read off the UI thread, again whenever it changes on disk) and,
//! when the registry may be asked, the latest release. Ranges edit in a
//! version popover; rows move between tables, update or go from their
//! menu; ⌘N adds one.
//!
//! Every edit is an [`stencil_data::Op`] on the manifest's tree applied as
//! one undoable edit of the text: comments, order and formatting stay.

mod job;
pub(super) mod model;
pub(super) mod view;

use std::{
	path::{Path, PathBuf},
	rc::Rc,
	sync::Arc,
	time::{Duration, SystemTime},
};

use stencil_code::{Feel, Mode};
use stencil_data::{EditError, New, Op, Seg, Splice, Tree, net::Fetch};
use stencil_deps::{
	lock::Lock,
	npm,
	registry::{self, Hit, Info},
	semver::{self, Style, Version},
	workspace::Workspace,
};
use stencil_hash::{HashMap, HashSet};
use stencil_i18n::tr;
use stencil_textbuf::{ChangeSet, EditKind};
use stencil_thread::Wake;
use stencil_ui::{Document, Event, EventKind, Key, NodeId, ScrollBlock, TimerId, ui};

pub(super) use self::job::{Job, Poll};
use self::model::{Group, Manifest, Origin, Preview, Recipe, Row};
use super::{DataHandle, Net, ScriptState, Show, popup_row};
use crate::host::{EditorAction, FileHandle, PopupItem, apply_edit, open_popup, with_state};

/// How long registry answers stay fresh in the cache.
const REGISTRY_AGE: Duration = Duration::from_hours(1);
/// How many registry fetches run at once.
const FETCHES: usize = 6;
/// How often the lockfile's modification time is checked (ms).
const LOCK_POLL: f64 = 1500.0;
/// How long typing in "Add package…" rests before the registry is asked
/// (ms).
const SEARCH_DELAY: f64 = 220.0;

/// What the lockfile read found.
struct LockRead {
	/// The lockfile (`None`: there is none).
	path:  Option<PathBuf>,
	/// Its modification time when read.
	mtime: Option<SystemTime>,
	/// Its packages (`None`: it did not parse).
	lock:  Option<Lock>,
}

/// The workspace the package belongs to (or that its manifest declares).
struct Root {
	/// Its members and catalogs.
	ws:      Workspace,
	/// Cargo's `[workspace.package]`, as written: what inherited fields
	/// resolve to.
	package: Vec<(String, String)>,
}

/// A head chip.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Chip {
	/// npm `private`.
	Private,
	/// npm `type`.
	Module,
	/// npm `packageManager`.
	Manager,
	/// npm `engines`.
	Engines,
	/// Cargo `edition`.
	Edition,
	/// Cargo `rust-version`.
	Rust,
	/// Cargo `license`.
	License,
	/// The workspace a member belongs to: opens its root manifest.
	Root,
}

/// A focusable row or field of the form.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Sel {
	/// The package name.
	Name,
	/// The version pill.
	Version,
	/// The description.
	Description,
	/// A head chip.
	Chip(Chip),
	/// A script.
	Script(String),
	/// "Add script".
	AddScript,
	/// A Cargo feature.
	Feature(String),
	/// "Add feature".
	AddFeature,
	/// A "More fields" row (index into [`FormView::more`]).
	More(usize),
	/// "Add field".
	AddField,
	/// A workspace member, by folder relative to the root.
	Member(String),
	/// A dependency of a table.
	Dep(Group, String),
	/// "Add package…".
	AddDep,
}

/// What an open inline editor writes.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Target {
	/// The selection's own text (name, version, description, a chip, a
	/// script's command, a range).
	Field(Sel),
	/// A new script: name, then command.
	Script,
	/// A new feature.
	Feature,
	/// A new enable of a feature.
	Enable(String),
	/// A new top-level field.
	NewField,
	/// A new dependency.
	Dep,
}

/// An inline editor.
struct Editing {
	/// What it writes.
	target: Target,
	/// Its fields (two for a new script).
	inputs: Vec<NodeId>,
	/// Their text, kept across re-renders.
	texts:  Vec<String>,
	/// The field that had the keyboard.
	at:     usize,
}

/// A release the version popover offers.
#[derive(Clone, Debug)]
struct Choice {
	/// The version.
	version: Version,
	/// A dist-tag naming it (not `latest`).
	tag:     Option<String>,
	/// It is the latest release.
	latest:  bool,
	/// It is the version locked.
	locked:  bool,
	/// When it was published (Unix seconds).
	when:    Option<i64>,
}

/// The version popover under a range being edited.
struct Pop {
	/// The value as written before editing (`npm:react@^17`).
	written: String,
	/// Its range (or dist-tag) before editing.
	current: String,
	/// The style the segments show.
	style:   Style,
	/// The highlighted choice.
	pick:    Option<usize>,
	/// The releases offered.
	choices: Vec<Choice>,
	/// Older releases, offered in one line.
	older:   Vec<Version>,
	/// The field holds typed text: ⏎ writes it as typed.
	typed:   bool,
	/// The popover element.
	el:      Option<NodeId>,
}

/// A mounted [`FormView`]: the `Copy` handle apps use to reach its state
/// on its `.ed-df` root node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FormHandle {
	root: NodeId,
}

impl FormHandle {
	/// Wraps an already-mounted `.ed-df` root node as a [`FormHandle`].
	#[must_use]
	pub const fn from_root(root: NodeId) -> Self {
		Self { root }
	}

	/// The `.ed-df` root element.
	#[must_use]
	pub const fn root(self) -> NodeId {
		self.root
	}

	/// The manifest form view, when mounted and not lent out.
	#[must_use]
	pub fn view(self, doc: &Document) -> Option<&FormView> {
		doc.state::<FormView>(self.root)
	}

	/// Calls `f` with the UI document and manifest form view.
	pub fn with<R>(
		self,
		doc: &mut Document,
		f: impl FnOnce(&mut Document, &mut FormView) -> R,
	) -> Option<R> {
		with_state(doc, self.root, f)
	}
}

/// A manifest's form (see the module docs).
pub struct FormView {
	/// `.ed-df`.
	root:      NodeId,
	/// `.ed-df-head`.
	head:      NodeId,
	/// `.ed-df-side`.
	side:      NodeId,
	/// `.ed-df-main`.
	main:      NodeId,
	/// Wakes the window when background work answers.
	waker:     Wake,
	/// The document version shown.
	seen:      Option<u64>,
	/// The file's path.
	path:      String,
	/// Its folder.
	dir:       PathBuf,
	/// Which manifest.
	recipe:    Option<Recipe>,
	/// The manifest as read (`None`: it does not parse).
	manifest:  Option<Manifest>,
	/// Every dependency.
	rows:      Vec<Row>,
	/// The tabs with their counts.
	groups:    Vec<(Group, usize)>,
	/// The tab shown.
	group:     Option<Group>,
	/// "More fields": path, label, preview.
	more:      Vec<(Vec<Seg>, String, Preview)>,
	/// Dependencies whose range changed since `HEAD`.
	edited:    HashSet<(Group, String)>,
	/// What may be fetched.
	net:       Net,
	/// The lockfile's packages.
	lock:      Option<Lock>,
	/// The lockfile.
	lock_path: Option<PathBuf>,
	/// Its modification time when read.
	lock_time: Option<SystemTime>,
	/// The lockfile read out.
	lock_job:  Option<Job<LockRead>>,
	/// The lockfile was looked for in this folder.
	lock_dir:  Option<PathBuf>,
	/// When the lockfile's time was last checked (app clock).
	checked:   f64,
	/// The lock's entry for this package.
	owner:     Option<usize>,
	/// The workspace.
	ws:        Option<Root>,
	/// Its read, while out.
	ws_job:    Option<Job<Option<Root>>>,
	/// The workspace was looked for from this folder.
	ws_dir:    Option<PathBuf>,
	/// Registry answers by package (`None`: no answer).
	infos:     HashMap<String, Option<Arc<Info>>>,
	/// Registry fetches out.
	fetching:  Vec<(String, Job<Option<Info>>)>,
	/// Registry fetches waiting.
	queue:     Vec<String>,
	/// A registry search out: its query.
	search:    Option<(String, Job<Vec<Hit>>)>,
	/// The last search's hits.
	hits:      Vec<Hit>,
	/// The highlighted hit.
	hit:       Option<usize>,
	/// The selection.
	sel:       Option<Sel>,
	/// The focusable rows, in keyboard order.
	marks:     Vec<(Sel, NodeId)>,
	/// The inline editor.
	editing:   Option<Editing>,
	/// The version popover.
	pop:       Option<Pop>,
	/// Script runs by name.
	scripts:   HashMap<String, ScriptState>,
	/// Running scripts' start times and elapsed labels, bound at render.
	clocks:    Vec<(f64, NodeId)>,
	/// One timer for the next label change.
	timer:     Option<TimerId>,
}

impl FormView {
	/// Mounts the manifest form under `parent`; `waker` wakes the window
	/// when registry answers arrive.
	pub fn mount(doc: &mut Document, parent: NodeId, waker: &Wake) -> FormHandle {
		let (mut head, mut side, mut main) =
			(NodeId::default(), NodeId::default(), NodeId::default());
		let root = ui!(retain doc, parent =>
			<div class="ed-df" tabindex="0" role="form" aria-label={tr!("data_form.region")}>
				<div ref={&mut head} class="ed-df-head"/>
				<div class="ed-df-body">
					<div ref={&mut side} class="ed-df-side"/>
					<div ref={&mut main} class="ed-df-main"/>
				</div>
			</div>
		);
		doc.on(root, EventKind::KeyDown, move |doc, ev| key(doc, root, ev));
		let view = Self {
			root,
			head,
			side,
			main,
			waker: waker.clone(),
			seen: None,
			path: String::new(),
			dir: PathBuf::new(),
			recipe: None,
			manifest: None,
			rows: Vec::new(),
			groups: Vec::new(),
			group: None,
			more: Vec::new(),
			edited: HashSet::default(),
			net: Net::default(),
			lock: None,
			lock_path: None,
			lock_time: None,
			lock_job: None,
			lock_dir: None,
			checked: f64::NEG_INFINITY,
			owner: None,
			ws: None,
			ws_job: None,
			ws_dir: None,
			infos: HashMap::default(),
			fetching: Vec::new(),
			queue: Vec::new(),
			search: None,
			hits: Vec::new(),
			hit: None,
			sel: None,
			marks: Vec::new(),
			editing: None,
			pop: None,
			scripts: HashMap::default(),
			clocks: Vec::new(),
			timer: None,
		};
		doc.set_state(root, view);
		FormHandle { root }
	}

	/// The root element.
	pub const fn root(&self) -> NodeId {
		self.root
	}

	/// Shows the manifest `tree`, parsed from `text` at document `version`
	/// (`package.json` or `Cargo.toml`, by `show.path`); cheap when
	/// `version` is the one shown.
	pub fn show(
		&mut self,
		doc: &mut Document,
		text: &str,
		tree: &Tree,
		version: u64,
		show: &Show<'_>,
	) {
		if *show.net != self.net {
			self.net = show.net.clone();
			self.infos.retain(|_, info| info.is_some());
			self.ask_registry();
		}
		let lock_moved = self.lock_moved(doc.now);
		if self.seen == Some(version) && self.path == show.path {
			if lock_moved {
				// An install moves the lockfile and may move the members.
				self.read_lock();
				self.read_workspace();
			}
			return;
		}
		let _span = tracing::debug_span!("form_show", bytes = text.len()).entered();
		if self.path != show.path {
			show.path.clone_into(&mut self.path);
			self.dir = Path::new(show.path)
				.parent()
				.map_or_else(PathBuf::new, Path::to_path_buf);
			self.lock = None;
			self.lock_path = None;
			self.lock_dir = None;
			self.lock_job = None;
			self.owner = None;
			self.ws = None;
			self.ws_job = None;
			self.ws_dir = None;
			self.sel = None;
			self.editing = None;
			self.pop = None;
		}
		self.seen = Some(version);
		self.recipe = Recipe::of(show.path);
		self.manifest = self
			.recipe
			.filter(|_| tree.errors.is_empty())
			.and_then(|r| Manifest::parse(r, text));
		self.read_rows();
		self.more = self
			.recipe
			.map_or_else(Vec::new, |r| model::more(tree, r))
			.into_iter()
			.filter_map(|(path, label)| {
				let id = tree.find(&path)?;
				Some((path, label, model::preview(tree, text, id)))
			})
			.collect();
		self.edited = self.edited_since(show.head);
		if lock_moved || self.lock_dir.as_deref() != Some(self.dir.as_path()) {
			self.read_lock();
		} else {
			// The package may have been renamed.
			self.place_owner();
		}
		if lock_moved || self.ws_dir.as_deref() != Some(self.dir.as_path()) {
			self.read_workspace();
		}
		self.ask_registry();
		tracing::debug!(deps = self.rows.len(), recipe = ?self.recipe, "form read");
		self.render(doc);
	}

	/// The dependencies whose range differs from `head`'s (new ones
	/// included).
	fn edited_since(&self, head: Option<&stencil_textbuf::Rope>) -> HashSet<(Group, String)> {
		let (Some(recipe), Some(head)) = (self.recipe, head) else {
			return HashSet::default();
		};
		let Some(old) = Manifest::parse(recipe, &head.text(0..head.len())) else {
			return HashSet::default();
		};
		let old = model::rows(&old, None);
		self
			.rows
			.iter()
			.filter(|r| {
				!old
					.iter()
					.any(|o| o.group == r.group && o.name == r.name && o.req == r.req)
			})
			.map(|r| (r.group.clone(), r.name.clone()))
			.collect()
	}

	/// Whether the lockfile changed on disk since it was read (checked at
	/// most every [`LOCK_POLL`]).
	fn lock_moved(&mut self, now: f64) -> bool {
		if now - self.checked < LOCK_POLL || self.lock_job.is_some() {
			return false;
		}
		self.checked = now;
		let Some(path) = &self.lock_path else {
			return false;
		};
		let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
		mtime != self.lock_time
	}

	/// Reads the lockfile beside the manifest off the UI thread.
	fn read_lock(&mut self) {
		let Some(manifest) = self.manifest.clone() else {
			return;
		};
		let dir = self.dir.clone();
		self.lock_dir = Some(dir.clone());
		self.lock_job = Some(Job::spawn(&self.waker, move || {
			let path = model::find_lock(&manifest, &dir);
			let mut read = LockRead { path: path.clone(), mtime: None, lock: None };
			if let Some(path) = path {
				read.mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
				let name = path
					.file_name()
					.and_then(|n| n.to_str())
					.unwrap_or_default();
				read.lock = std::fs::read_to_string(&path).ok().and_then(|text| {
					Lock::parse(name, &text)
						.map_err(|e| tracing::debug!(%e, "lockfile unread"))
						.ok()
				});
			}
			read
		}));
	}

	/// Reads the workspace the package belongs to off the UI thread (and,
	/// for Cargo, the root's `[workspace.package]`).
	fn read_workspace(&mut self) {
		let Some(recipe) = self.recipe else { return };
		let dir = self.dir.clone();
		self.ws_dir = Some(dir.clone());
		self.ws_job = Some(Job::spawn(&self.waker, move || {
			let ws = match recipe {
				Recipe::Npm => Workspace::npm(&dir),
				Recipe::Cargo => Workspace::cargo(&dir),
			}?;
			// A Cargo workspace further up that doesn't count the package in.
			if ws.root != dir && ws.member_at(&dir).is_none() {
				return None;
			}
			let package = match recipe {
				Recipe::Cargo => std::fs::read_to_string(&ws.manifest)
					.ok()
					.and_then(|text| stencil_deps::cargo::Manifest::parse(&text).ok())
					.and_then(|m| m.workspace)
					.map_or_else(Vec::new, |w| w.package),
				Recipe::Npm => Vec::new(),
			};
			Some(Root { ws, package })
		}));
	}

	/// Reads the rows and tabs off the manifest, the workspace resolving
	/// catalogs and siblings.
	fn read_rows(&mut self) {
		let ws = self.ws.as_ref().map(|r| &r.ws);
		self.rows = self
			.manifest
			.as_ref()
			.map_or_else(Vec::new, |m| model::rows(m, ws));
		self.groups = self
			.recipe
			.map_or_else(Vec::new, |r| model::groups(r, &self.rows));
		if !self
			.groups
			.iter()
			.any(|(g, _)| Some(g) == self.group.as_ref())
		{
			self.group = self.groups.first().map(|(g, _)| g.clone());
		}
	}

	/// Fits the lock to the workspace when its root holds the lockfile,
	/// then finds this package's entry in it.
	fn fit_lock(&mut self) {
		if let (Some(lock), Some(root), Some(path)) = (&mut self.lock, &self.ws, &self.lock_path)
			&& path.parent() == Some(root.ws.root.as_path())
		{
			lock.fit(&root.ws);
		}
		self.place_owner();
	}

	/// Finds this package's entry in the lock.
	fn place_owner(&mut self) {
		self.owner = match (&self.lock, self.lock_path.as_deref().and_then(Path::parent)) {
			(Some(lock), Some(lock_dir)) => {
				let name = self.manifest.as_ref().and_then(Manifest::name);
				model::owner(lock, lock_dir, &self.dir, name)
			},
			_ => None,
		};
	}

	/// Queues registry fetches for the packages not asked yet.
	fn ask_registry(&mut self) {
		if self.net.cache.is_none() {
			return;
		}
		for r in &self.rows {
			if r.origin == Origin::Registry
				&& !self.infos.contains_key(&r.package)
				&& !self.queue.contains(&r.package)
				&& !self.fetching.iter().any(|(n, _)| *n == r.package)
			{
				self.queue.push(r.package.clone());
			}
		}
		self.pump();
	}

	/// Starts queued fetches while fewer than [`FETCHES`] are out.
	fn pump(&mut self) {
		let (Some(cache), Some(recipe)) = (self.net.cache.clone(), self.recipe) else {
			self.queue.clear();
			return;
		};
		while self.fetching.len() < FETCHES && !self.queue.is_empty() {
			let name = self.queue.remove(0);
			let (cache, online, eco, n) =
				(cache.clone(), self.net.online, recipe.ecosystem(), name.clone());
			let job = Job::spawn(&self.waker, move || {
				let fetch = Fetch { cache: &cache, max_age: REGISTRY_AGE, online };
				registry::info(eco, &n, fetch)
					.map_err(|e| tracing::debug!(%e, package = n.as_str(), "registry unanswered"))
					.ok()
			});
			self.fetching.push((name, job));
		}
	}

	/// Applies registry answers and lockfile reads; true when anything
	/// changed.
	pub fn refresh(&mut self, doc: &mut Document) -> bool {
		let changed =
			self.took_lock(doc.now) | self.took_workspace() | self.took_infos() | self.took_hits(doc);
		self.pump();
		if changed {
			self.render(doc);
		}
		changed
	}

	/// Applies a finished lockfile read.
	fn took_lock(&mut self, now: f64) -> bool {
		let Some(Poll::Done(read)) = self.lock_job.as_ref().map(Job::poll) else {
			return false;
		};
		self.lock_job = None;
		if let Some(read) = read {
			self.lock_path = read.path;
			self.lock_time = read.mtime;
			self.lock = read.lock;
		}
		self.fit_lock();
		self.checked = now;
		true
	}

	/// Applies the finished workspace root read.
	fn took_workspace(&mut self) -> bool {
		let Some(Poll::Done(ws)) = self.ws_job.as_ref().map(Job::poll) else {
			return false;
		};
		self.ws_job = None;
		self.ws = ws.flatten();
		self.read_rows();
		self.fit_lock();
		self.ask_registry();
		true
	}

	/// Applies registry answers.
	fn took_infos(&mut self) -> bool {
		let before = self.fetching.len();
		let mut i = 0;
		while i < self.fetching.len() {
			if let Poll::Done(info) = self.fetching[i].1.poll() {
				let (name, _) = self.fetching.remove(i);
				self.infos.insert(name, info.flatten().map(Arc::new));
			} else {
				i += 1;
			}
		}
		self.fetching.len() != before
	}

	/// Applies search hits for the query still typed.
	fn took_hits(&mut self, doc: &Document) -> bool {
		let Some(Poll::Done(hits)) = self.search.as_ref().map(|(_, job)| job.poll()) else {
			return false;
		};
		let Some((query, _)) = self.search.take() else {
			return false;
		};
		if self.editing_text(doc, 0).as_deref().map(str::trim) == Some(query.as_str()) {
			self.hits = hits.unwrap_or_default();
			self.hit = (!self.hits.is_empty()).then_some(0);
		}
		true
	}

	/// Whether no fetch is out.
	pub const fn settled(&self) -> bool {
		self.lock_job.is_none()
			&& self.ws_job.is_none()
			&& self.fetching.is_empty()
			&& self.queue.is_empty()
			&& self.search.is_none()
	}

	/// Gives the form the keyboard.
	pub fn focus(&self, doc: &mut Document) {
		match self.editing.as_ref().and_then(|e| e.inputs.get(e.at)) {
			Some(&input) => doc.focus(input),
			None => doc.focus(self.root),
		}
	}

	/// The selected field's path in the manifest (`dependencies`, `zod`).
	pub fn selected(&self) -> Option<Vec<Seg>> {
		self.path_of(self.sel.as_ref()?)
	}

	/// The path of `sel` in the manifest.
	fn path_of(&self, sel: &Sel) -> Option<Vec<Seg>> {
		let cargo = self.recipe == Some(Recipe::Cargo);
		let field = |name: &str| {
			if cargo {
				vec![Seg::key("package"), Seg::key(name)]
			} else {
				vec![Seg::key(name)]
			}
		};
		Some(match sel {
			Sel::Name => field("name"),
			Sel::Version => field("version"),
			Sel::Description => field("description"),
			Sel::Chip(chip) => field(match chip {
				Chip::Private => "private",
				Chip::Module => "type",
				Chip::Manager => "packageManager",
				Chip::Engines => "engines",
				Chip::Edition => "edition",
				Chip::Rust => "rust-version",
				Chip::License => "license",
				Chip::Root => return None,
			}),
			Sel::Script(name) => vec![Seg::key("scripts"), Seg::key(name.as_str())],
			Sel::Feature(name) => vec![Seg::key("features"), Seg::key(name.as_str())],
			Sel::More(i) => self.more.get(*i)?.0.clone(),
			Sel::Dep(group, name) => {
				let mut path = group.path();
				path.push(Seg::key(name.as_str()));
				path
			},
			Sel::AddScript | Sel::AddFeature | Sel::AddField | Sel::AddDep | Sel::Member(_) => {
				return None;
			},
		})
	}

	/// Selects the field at `path` when the form shows it.
	pub fn select(&mut self, doc: &mut Document, path: &[Seg]) {
		// The deepest shown field holding `path`, switching tabs for a
		// dependency of another table.
		let mut best: Option<(usize, Sel)> = None;
		let mut consider = |sel: Sel, at: Option<Vec<Seg>>| {
			if let Some(at) = at
				&& path.starts_with(&at)
				&& best.as_ref().is_none_or(|(n, _)| at.len() > *n)
			{
				best = Some((at.len(), sel));
			}
		};
		for (sel, _) in &self.marks {
			consider(sel.clone(), self.path_of(sel));
		}
		for r in &self.rows {
			let sel = Sel::Dep(r.group.clone(), r.name.clone());
			consider(sel.clone(), self.path_of(&sel));
		}
		let Some((_, sel)) = best else { return };
		if let Sel::Dep(group, _) = &sel
			&& self.group.as_ref() != Some(group)
		{
			self.group = Some(group.clone());
			self.sel = Some(sel);
			self.render(doc);
		} else {
			self.set_sel(doc, Some(sel));
		}
		self.reveal_sel(doc);
	}

	/// Shows script `name`'s run state.
	pub fn set_script(&mut self, doc: &mut Document, name: &str, state: ScriptState) {
		if self.scripts.get(name) == Some(&state) {
			return;
		}
		self.scripts.insert(name.to_owned(), state);
		if self.recipe == Some(Recipe::Npm) {
			self.render(doc);
		}
	}

	/// Only the elapsed labels change on a tick, not the manifest or its fields.
	fn tick(&mut self, doc: &mut Document) {
		if let Some(timer) = self.timer.take() {
			doc.cancel_timer_for(self.root, timer);
		}
		if self.clocks.is_empty() {
			return;
		}
		let mut delay = f64::INFINITY;
		for &(since, node) in &self.clocks {
			let elapsed = (doc.now - since).max(0.0);
			doc.set_text(node, &tr!("data_form.running", time = short(elapsed)));
			let unit = if elapsed < 60_000.0 { 1000.0 } else { 60_000.0 };
			delay = delay.min(unit - elapsed % unit);
		}
		let root = self.root;
		self.timer = Some(doc.after_for(root, delay, move |doc| {
			with(doc, root, |doc, f| {
				f.timer = None;
				f.tick(doc);
			});
		}));
	}

	/// Moves the selection to `sel`, marking its row.
	fn set_sel(&mut self, doc: &mut Document, sel: Option<Sel>) {
		if self.sel == sel {
			return;
		}
		let feature_change =
			matches!(self.sel, Some(Sel::Feature(_))) || matches!(sel, Some(Sel::Feature(_)));
		self.sel = sel;
		if feature_change {
			// The dependencies a feature turns on light up with it.
			self.render(doc);
		} else {
			self.paint_sel(doc);
		}
	}

	/// Marks the selected row.
	fn paint_sel(&self, doc: &mut Document) {
		for (sel, node) in &self.marks {
			doc.toggle_class(*node, "sel", Some(sel) == self.sel.as_ref());
		}
	}

	/// Scrolls the selected row into view.
	fn reveal_sel(&self, doc: &mut Document) {
		if let Some((_, node)) = self
			.marks
			.iter()
			.find(|(s, _)| Some(s) == self.sel.as_ref())
		{
			doc.scroll_into_view(*node, ScrollBlock::Nearest);
		}
	}

	/// The text of the inline editor's field `i`.
	fn editing_text(&self, doc: &Document, i: usize) -> Option<String> {
		let e = self.editing.as_ref()?;
		e.inputs.get(i).map(|&n| doc.input_value(n).to_owned())
	}

	/// The row of the selected dependency.
	fn row(&self, group: &Group, name: &str) -> Option<&Row> {
		self
			.rows
			.iter()
			.find(|r| &r.group == group && r.name == name)
	}

	/// The version locked for `row`.
	fn locked(&self, row: &Row) -> Option<&stencil_deps::lock::Package> {
		let lock = self.lock.as_ref()?;
		let range = row
			.range
			.as_deref()
			.and_then(|r| semver::Range::parse(r, self.recipe?.flavor()));
		model::locked(lock, self.owner, &model::lock_name(row), range.as_ref())
	}

	/// The registry's answer for `package`.
	fn info(&self, package: &str) -> Option<&Arc<Info>> {
		self.infos.get(package)?.as_ref()
	}

	/// The value a workspace-inherited `[package]` field takes.
	fn inherited(&self, key: &str) -> Option<&str> {
		self
			.ws
			.as_ref()?
			.package
			.iter()
			.find(|(k, _)| k == key)
			.map(|(_, v)| v.as_str())
	}

	/// The workspace, when this manifest declares it (its root).
	fn ws_root(&self) -> Option<&Workspace> {
		let ws = &self.ws.as_ref()?.ws;
		(ws.root == self.dir).then_some(ws)
	}

	/// The workspace, when this package is a member under its root.
	fn ws_member(&self) -> Option<&Workspace> {
		let ws = &self.ws.as_ref()?.ws;
		(ws.root != self.dir).then_some(ws)
	}

	/// The manifest a member's chip opens: the root's `package.json` when
	/// the root is a package, else the file declaring the workspace.
	fn root_manifest(ws: &Workspace) -> PathBuf {
		match ws.members.iter().find(|m| m.dir.is_empty()) {
			Some(root) => ws.manifest_of(root),
			None => ws.manifest.clone(),
		}
	}

	/// Opens the version popover for the range of `row`.
	fn open_pop(&mut self, group: &Group, name: &str) {
		let Some(row) = self.row(group, name) else {
			return;
		};
		let Some(recipe) = self.recipe else { return };
		let written = row.req.clone().unwrap_or_default();
		let current = row
			.range
			.clone()
			.or_else(|| model::tag(&written))
			.unwrap_or_default();
		let style = semver::Range::parse(&current, recipe.flavor())
			.map(|r| r.style())
			.filter(|s| *s != Style::Other)
			.unwrap_or(Style::Caret);
		let locked = self.locked(row).and_then(|p| Version::parse(&p.version));
		let info = self.info(&row.package).cloned();
		let mut choices = Vec::new();
		let mut older = Vec::new();
		let when = |v: &Version| {
			info
				.as_ref()
				.and_then(|i| i.releases.iter().find(|r| &r.version == v))
				.and_then(|r| r.published.map(|t| t.as_second()))
		};
		let latest = info
			.as_ref()
			.and_then(|i| i.latest())
			.map(|r| r.version.clone());
		if let Some(info) = &info {
			for (tag, v) in &info.tags {
				if tag == "latest" {
					continue;
				}
				let Some(v) = Version::parse(v) else { continue };
				if latest.as_ref().is_some_and(|l| v > *l)
					&& !choices.iter().any(|c: &Choice| c.version == v)
				{
					choices.push(Choice {
						when:    when(&v),
						version: v,
						tag:     Some(tag.clone()),
						latest:  false,
						locked:  false,
					});
				}
			}
			choices.sort_by(|a, b| b.version.cmp(&a.version));
		}
		if let Some(l) = &latest {
			choices.push(Choice {
				version: l.clone(),
				tag:     None,
				latest:  true,
				locked:  locked.as_ref() == Some(l),
				when:    when(l),
			});
		}
		if let Some(v) = &locked
			&& latest.as_ref() != Some(v)
		{
			choices.push(Choice {
				version: v.clone(),
				tag:     None,
				latest:  false,
				locked:  true,
				when:    when(v),
			});
		}
		if let Some(info) = &info {
			let below = locked.as_ref().or(latest.as_ref());
			older = info
				.releases
				.iter()
				.filter(|r| !r.withdrawn && !r.version.is_pre() && below.is_none_or(|b| r.version < *b))
				.take(3)
				.map(|r| r.version.clone())
				.collect();
		}
		let pick = choices.iter().position(|c| c.latest);
		self.pop =
			Some(Pop { written, current, style, pick, choices, older, typed: false, el: None });
	}

	/// What the popover's ⏎ writes: the typed text, or the highlighted
	/// release in the chosen style.
	fn pop_writes(&self, typed: &str) -> Option<String> {
		let pop = self.pop.as_ref()?;
		let flavor = self.recipe?.flavor();
		if pop.typed {
			return Some(typed.trim().to_owned());
		}
		let pick = pop
			.pick
			.and_then(|i| pop.choices.get(i))
			.map(|c| &c.version);
		let own = semver::Range::parse(&pop.current, flavor).map(|r| r.style());
		if pick.is_none() && own == Some(pop.style) {
			return Some(pop.written.clone());
		}
		Some(match model::rewrite(&pop.current, flavor, pick, pop.style) {
			Some(range) => model::with_range(self.recipe?, &pop.written, &range),
			None => pop.written.clone(),
		})
	}
}

/// The form mounted at `root`, if it shows one.
pub(super) fn with<R>(
	doc: &mut Document,
	root: NodeId,
	f: impl FnOnce(&mut Document, &mut FormView) -> R,
) -> Option<R> {
	with_state(doc, root, f)
}

/// Applies the splices `f` computes on `root`'s tree as one undoable
/// edit; false when nothing changed or the edit was refused.
pub(super) fn commit(
	doc: &mut Document,
	root: NodeId,
	f: impl FnOnce(&Tree, &str) -> Result<Vec<Splice>, EditError>,
) -> bool {
	let (Some(file_root), Some(data_root)) =
		(doc.closest(root, ".ed"), doc.closest(root, ".ed-data"))
	else {
		doc.emit(root, EditorAction::Feel(Feel::Error));
		return false;
	};
	let changes = FileHandle::from_root(file_root)
		.with(doc, |doc, _, text_doc| {
			let text_doc = text_doc?;
			if text_doc.read_only() {
				return None;
			}
			let len = text_doc.text.len();
			let text = text_doc.text.text(0..len);
			DataHandle::from_root(data_root)
				.with(doc, |_, data| {
					let tree = data.tree(text_doc);
					match f(tree, &text) {
						Ok(splices) if !splices.is_empty() => ChangeSet::from_edits(
							len,
							splices
								.into_iter()
								.map(|s| (s.range, Arc::<str>::from(s.text))),
						)
						.ok(),
						Ok(_) => None,
						Err(error) => {
							tracing::debug!(%error, "form edit refused");
							None
						},
					}
				})
				.flatten()
		})
		.flatten();
	let Some(changes) = changes else {
		doc.emit(root, EditorAction::Feel(Feel::Error));
		return false;
	};
	apply_edit(doc, file_root, changes, EditKind::Other);
	true
}

/// Sets the value at `path` to `value`, inserting it after the last of the
/// parent's `after` keys when it is missing.
fn set_value(
	doc: &mut Document,
	root: NodeId,
	path: Vec<Seg>,
	value: New<'_>,
	after: &[&str],
) -> bool {
	commit(doc, root, |tree, text| {
		if let Some(node) = tree.find(&path) {
			return stencil_data::edit(tree, text, &Op::Set { node, value });
		}
		let (key, parent_path) = path.split_last().ok_or(EditError::Missing)?;
		let key = key.to_string();
		let Some(parent) = tree.find(parent_path) else {
			let new = model::insert(tree, text, parent_path, &[], &key, value)?;
			return Ok(vec![model::splice(text, &new)]);
		};
		let children = &tree.node(parent).children;
		let index = children
			.iter()
			.rposition(|&c| tree.node(c).name().is_some_and(|n| after.contains(&n)))
			.map_or(children.len(), |i| i + 1);
		stencil_data::edit(tree, text, &Op::Insert { parent, index, key: Some(&key), value })
	})
}

/// Removes the entry at `path`.
fn remove(doc: &mut Document, root: NodeId, path: Vec<Seg>) -> bool {
	commit(doc, root, |tree, text| {
		let node = tree.find(&path).ok_or(EditError::Missing)?;
		stencil_data::edit(tree, text, &Op::Remove { node })
	})
}

/// Inserts `key` = `value` into the table at `table` (created when
/// missing), alphabetically when the table is sorted.
fn insert(
	doc: &mut Document,
	root: NodeId,
	table: Vec<Seg>,
	roots: &[&str],
	key: &str,
	value: New<'_>,
) -> bool {
	commit(doc, root, |tree, text| {
		let new = model::insert(tree, text, &table, roots, key, value)?;
		Ok(vec![model::splice(text, &new)])
	})
}

/// The form's keys (the inline editors handle their own).
fn key(doc: &mut Document, root: NodeId, ev: &mut Event) {
	let Some(key) = ev.key else { return };
	let mods = ev.mods;
	let handled = match key.lowercase() {
		Key::Up | Key::Down if !mods.primary && !mods.alt => {
			step(doc, root, if key == Key::Up { -1 } else { 1 });
			true
		},
		Key::Home | Key::End => {
			step(
				doc,
				root,
				if key == Key::Home {
					isize::MIN
				} else {
					isize::MAX
				},
			);
			true
		},
		Key::Left | Key::Right if !mods.primary => {
			switch_group(doc, root, if key == Key::Left { -1 } else { 1 })
		},
		Key::Enter if mods.primary => run_selected(doc, root),
		Key::Enter => {
			let sel = with(doc, root, |_, f| f.sel.clone()).flatten();
			sel.is_some_and(|sel| {
				activate(doc, root, &sel);
				true
			})
		},
		key if super::add_key(key, mods) => {
			add_dep(doc, root);
			true
		},
		Key::Backspace | Key::Delete if mods.primary => remove_selected(doc, root),
		Key::Space => {
			let sel = with(doc, root, |_, f| f.sel.clone()).flatten();
			match sel {
				Some(sel @ Sel::Chip(Chip::Private | Chip::Module)) => {
					activate(doc, root, &sel);
					true
				},
				_ => false,
			}
		},
		Key::Escape => with(doc, root, |doc, f| {
			let had = f.sel.is_some();
			f.set_sel(doc, None);
			had
		})
		.unwrap_or(false),
		_ => false,
	};
	if handled {
		ev.prevent();
		ev.stop();
	}
}

/// Moves the selection by `by` rows (`isize::MIN`/`MAX`: to the ends).
fn step(doc: &mut Document, root: NodeId, by: isize) {
	with(doc, root, |doc, f| {
		if f.marks.is_empty() {
			return;
		}
		let at = f
			.sel
			.as_ref()
			.and_then(|s| f.marks.iter().position(|(m, _)| m == s));
		let last = f.marks.len() as isize - 1;
		let next = match (at, by) {
			(_, isize::MIN) => 0,
			(_, isize::MAX) => last,
			(None, b) if b > 0 => 0,
			(None, _) => last,
			(Some(i), b) => (i as isize + b).clamp(0, last),
		};
		let sel = f.marks[next as usize].0.clone();
		f.set_sel(doc, Some(sel));
		f.reveal_sel(doc);
	});
	doc.emit(root, EditorAction::Feel(Feel::Selection));
}

/// Shows the next (`1`) or previous (`-1`) dependency table when a
/// dependency is selected.
fn switch_group(doc: &mut Document, root: NodeId, by: isize) -> bool {
	with(doc, root, |doc, f| {
		if !matches!(f.sel, Some(Sel::Dep(..) | Sel::AddDep)) || f.groups.len() < 2 {
			return false;
		}
		let at = f
			.groups
			.iter()
			.position(|(g, _)| Some(g) == f.group.as_ref())
			.unwrap_or(0);
		let next = (at as isize + by).rem_euclid(f.groups.len() as isize) as usize;
		let group = f.groups[next].0.clone();
		f.show_group(doc, group);
		true
	})
	.unwrap_or(false)
}

impl FormView {
	/// Shows dependency table `group`, selecting its first row.
	fn show_group(&mut self, doc: &mut Document, group: Group) {
		let first = self
			.rows
			.iter()
			.find(|r| r.group == group)
			.map(|r| Sel::Dep(group.clone(), r.name.clone()));
		self.group = Some(group);
		if matches!(self.sel, Some(Sel::Dep(..))) {
			self.sel = first.or(Some(Sel::AddDep));
		}
		self.editing = None;
		self.pop = None;
		self.render(doc);
	}
}

/// What ⏎ (or a click on its control) does on `sel`: what lives in another
/// manifest (a field or dependency the workspace sets, a catalog's range, a
/// member) opens it beside at its key.
fn activate(doc: &mut Document, root: NodeId, sel: &Sel) {
	let Some(beside) = with(doc, root, |_, f| f.beside(sel)) else {
		return;
	};
	if let Some((path, key)) = beside {
		doc.emit(root, EditorAction::OpenBeside { path, key });
		return;
	}
	match sel {
		Sel::Chip(Chip::Private) => toggle_private(doc, root),
		Sel::Chip(Chip::Module) => toggle_module(doc, root),
		Sel::Chip(Chip::Manager | Chip::Engines) | Sel::More(_) => open_outline(doc, root, sel),
		Sel::Chip(Chip::Edition) => edition_menu(doc, root),
		Sel::Feature(name) => edit(doc, root, Target::Enable(name.clone())),
		Sel::AddScript => edit(doc, root, Target::Script),
		Sel::AddFeature => edit(doc, root, Target::Feature),
		Sel::AddField => edit(doc, root, Target::NewField),
		Sel::AddDep => add_dep(doc, root),
		Sel::Member(_) | Sel::Chip(Chip::Root) => {},
		Sel::Dep(group, name) => {
			// Registry ranges edit in place; paths, git sources and the rest
			// in the outline.
			let text = with(doc, root, |_, f| {
				f.row(group, name).is_some_and(|r| {
					r.origin.registry() && (r.req.is_some() || f.recipe == Some(Recipe::Npm))
				})
			});
			if text == Some(true) {
				edit(doc, root, Target::Field(sel.clone()));
			} else {
				open_outline(doc, root, sel);
			}
		},
		_ => edit(doc, root, Target::Field(sel.clone())),
	}
}

impl FormView {
	/// Where `sel` lives when another manifest sets it (a field or
	/// dependency the workspace sets, a catalog's range, a sibling member,
	/// a member of this root): that file and the key there.
	fn beside(&self, sel: &Sel) -> Option<(PathBuf, Vec<String>)> {
		let root = self.ws.as_ref()?;
		let ws = &root.ws;
		match sel {
			Sel::Member(dir) => {
				let member = ws.members.iter().find(|m| m.dir == *dir)?;
				return Some((ws.manifest_of(member), Vec::new()));
			},
			Sel::Chip(Chip::Root) => {
				return self
					.ws_member()
					.map(|ws| (Self::root_manifest(ws), Vec::new()));
			},
			Sel::Dep(group, name) if self.recipe == Some(Recipe::Npm) => {
				let row = self.row(group, name)?;
				return match &row.origin {
					Origin::Catalog(catalog) => {
						let (c, _) = ws.catalog(catalog, &row.package)?;
						let mut key = c.key.clone();
						key.push(row.package.clone());
						Some((c.file.clone(), key))
					},
					Origin::Workspace => {
						let member = ws.member(&row.package)?;
						let key = member
							.version
							.iter()
							.map(|_| String::from("version"))
							.collect();
						Some((ws.manifest_of(member), key))
					},
					_ => None,
				};
			},
			_ => {},
		}
		let Some(Manifest::Cargo(m)) = &self.manifest else {
			return None;
		};
		let pkg = m.package.as_ref();
		let field = |key: &str| {
			Some((ws.manifest.clone(), vec!["workspace".into(), "package".into(), key.into()]))
		};
		let inherited = |f: Option<&stencil_deps::cargo::Field<String>>| {
			matches!(f, Some(stencil_deps::cargo::Field::Inherited))
		};
		match sel {
			Sel::Version if inherited(pkg.map(|p| &p.version)) => field("version"),
			Sel::Description if inherited(pkg.map(|p| &p.description)) => field("description"),
			Sel::Chip(Chip::Edition) if inherited(pkg.map(|p| &p.edition)) => field("edition"),
			Sel::Chip(Chip::Rust) if inherited(pkg.map(|p| &p.rust_version)) => field("rust-version"),
			Sel::Chip(Chip::License) if inherited(pkg.map(|p| &p.license)) => field("license"),
			Sel::Dep(group, name) => {
				let row = self.row(group, name)?;
				(row.origin == Origin::Workspace).then(|| {
					(ws.manifest.clone(), vec![
						"workspace".into(),
						"dependencies".into(),
						row.name.clone(),
					])
				})
			},
			_ => None,
		}
	}
}

/// Opens an inline editor for `target`.
fn edit(doc: &mut Document, root: NodeId, target: Target) {
	with(doc, root, |doc, f| {
		if let Target::Field(Sel::Dep(group, name)) = &target {
			f.open_pop(group, name);
		} else {
			f.pop = None;
		}
		if target == Target::Dep {
			f.hits.clear();
			f.hit = None;
		}
		if let Target::Enable(name) = &target {
			f.sel = Some(Sel::Feature(name.clone()));
		}
		f.editing = Some(Editing { target, inputs: Vec::new(), texts: Vec::new(), at: 0 });
		f.render(doc);
	});
}

/// Closes the inline editor without writing.
fn cancel(doc: &mut Document, root: NodeId) {
	with(doc, root, |doc, f| {
		f.editing = None;
		f.pop = None;
		f.search = None;
		f.render(doc);
		doc.focus(f.root);
	});
}

/// Writes the inline editor's text.
fn submit(doc: &mut Document, root: NodeId) {
	let Some((target, texts, recipe, writes, extra)) = with(doc, root, |doc, f| {
		let e = f.editing.as_ref()?;
		let texts: Vec<String> = e
			.inputs
			.iter()
			.map(|&n| doc.input_value(n).to_owned())
			.collect();
		let writes = f
			.pop
			.as_ref()
			.and_then(|_| f.pop_writes(texts.first().map_or("", String::as_str)));
		let extra = match &e.target {
			Target::Dep => f
				.hit
				.and_then(|i| f.hits.get(i))
				.map(|h| (h.name.clone(), h.version.clone())),
			_ => None,
		};
		Some((e.target.clone(), texts, f.recipe?, writes, extra))
	})
	.flatten() else {
		return;
	};
	let first = texts.first().map_or("", |t| t.trim());
	let cargo = recipe == Recipe::Cargo;
	let done = match &target {
		Target::Field(sel) => {
			let path = with(doc, root, |_, f| f.path_of(sel)).flatten();
			match (sel, path) {
				(Sel::Dep(group, name), Some(_)) => {
					let value = writes.unwrap_or_else(|| first.to_owned());
					set_range(doc, root, group, name, &value)
				},
				(Sel::Script(_), Some(path)) => set_value(doc, root, path, New::Str(first), &[]),
				(Sel::Name, Some(path)) if !first.is_empty() => {
					set_value(doc, root, path, New::Str(first), &[])
				},
				(Sel::Version, Some(path)) if !first.is_empty() => {
					set_value(doc, root, path, New::Str(first), &["name"])
				},
				(Sel::Description, Some(path)) => {
					if first.is_empty() {
						remove(doc, root, path)
					} else {
						set_value(doc, root, path, New::Str(first), &["name", "version"])
					}
				},
				(Sel::Chip(Chip::Rust | Chip::License), Some(path)) => {
					if first.is_empty() {
						remove(doc, root, path)
					} else {
						set_value(doc, root, path, New::Str(first), &["name", "version", "edition"])
					}
				},
				_ => false,
			}
		},
		Target::Script => {
			let command = texts.get(1).map_or("", |t| t.trim());
			!first.is_empty()
				&& insert(doc, root, vec![Seg::key("scripts")], &[], first, New::Str(command))
		},
		Target::Feature => {
			!first.is_empty()
				&& insert(doc, root, vec![Seg::key("features")], &["package"], first, New::List)
		},
		Target::Enable(name) => {
			!first.is_empty() && {
				let path = vec![Seg::key("features"), Seg::key(name.as_str())];
				commit(doc, root, |tree, text| {
					let parent = tree.find(&path).ok_or(EditError::Missing)?;
					let index = tree.node(parent).children.len();
					stencil_data::edit(tree, text, &Op::Insert {
						parent,
						index,
						key: None,
						value: New::Str(first),
					})
				})
			}
		},
		Target::NewField => {
			!first.is_empty() && set_value(doc, root, vec![Seg::key(first)], New::Str(""), &[]) && {
				open_path(doc, root, vec![Seg::key(first)]);
				true
			}
		},
		Target::Dep => {
			let (name, version) = match extra {
				Some((name, version)) => (name, Some(version)),
				None => (first.to_owned(), None),
			};
			!name.is_empty() && {
				let range = match (version.as_deref().and_then(Version::parse), cargo) {
					(Some(v), _) => model::fresh(&v, Style::Caret, recipe.flavor()),
					(None, false) => String::from("latest"),
					(None, true) => String::from("*"),
				};
				let group = with(doc, root, |_, f| f.group.clone()).flatten();
				group.is_some_and(|group| {
					let ok =
						insert(doc, root, group.path(), Group::roots(recipe), &name, New::Str(&range));
					if ok {
						with(doc, root, |_, f| f.sel = Some(Sel::Dep(group.clone(), name.clone())));
					}
					ok
				})
			}
		},
	};
	with(doc, root, |doc, f| {
		if let Target::Field(sel) = &target {
			f.sel = Some(sel.clone());
		}
		f.editing = None;
		f.pop = None;
		f.search = None;
		f.render(doc);
		doc.focus(f.root);
	});
	if done {
		doc.emit(root, EditorAction::Feel(Feel::Light));
	}
}

/// Writes `value` as dependency `name`'s range or requirement (a Cargo
/// table's `version`).
fn set_range(doc: &mut Document, root: NodeId, group: &Group, name: &str, value: &str) -> bool {
	let mut path = group.path();
	path.push(Seg::key(name));
	commit(doc, root, |tree, text| {
		let mut node = tree.find(&path).ok_or(EditError::Missing)?;
		if tree.node(node).value == stencil_data::Value::Map {
			match tree.child(node, "version") {
				Some(v) => node = v,
				None => {
					return stencil_data::edit(tree, text, &Op::Insert {
						parent: node,
						index:  0,
						key:    Some("version"),
						value:  New::Str(value),
					});
				},
			}
		}
		stencil_data::edit(tree, text, &Op::Set { node, value: New::Str(value) })
	})
}

/// Toggles npm `private`.
fn toggle_private(doc: &mut Document, root: NodeId) {
	let Some(private) = with(doc, root, |_, f| match &f.manifest {
		Some(Manifest::Npm(m)) => Some(m.private),
		_ => None,
	})
	.flatten() else {
		return;
	};
	set_value(doc, root, vec![Seg::key("private")], New::Bool(!private), &["version", "name"]);
	doc.emit(root, EditorAction::Feel(Feel::Selection));
}

/// Switches npm `type` between `module` and `commonjs`.
fn toggle_module(doc: &mut Document, root: NodeId) {
	let Some(esm) = with(doc, root, |_, f| match &f.manifest {
		Some(Manifest::Npm(m)) => Some(m.module.as_deref() == Some("module")),
		_ => None,
	})
	.flatten() else {
		return;
	};
	let value = if esm { "commonjs" } else { "module" };
	set_value(doc, root, vec![Seg::key("type")], New::Str(value), &["private", "version", "name"]);
	doc.emit(root, EditorAction::Feel(Feel::Selection));
}

/// The Cargo edition menu.
fn edition_menu(doc: &mut Document, root: NodeId) {
	let Some((invoker, current)) = with(doc, root, |_, f| {
		let node = f
			.marks
			.iter()
			.find(|(s, _)| *s == Sel::Chip(Chip::Edition))
			.map(|(_, n)| *n)?;
		let current = match &f.manifest {
			Some(Manifest::Cargo(m)) => match m.package.as_ref().map(|p| &p.edition) {
				Some(stencil_deps::cargo::Field::Set(e)) => Some(e.clone()),
				_ => None,
			},
			_ => None,
		};
		Some((node, current))
	})
	.flatten() else {
		return;
	};
	let items = ["2015", "2018", "2021", "2024"]
		.into_iter()
		.map(|e| PopupItem::Row {
			label:    e.to_owned(),
			detail:   (current.as_deref() == Some(e)).then(|| String::from("✓")),
			keys:     None,
			icon:     None,
			checked:  None,
			radio:    false,
			disabled: false,
			danger:   false,
			on_click: Rc::new(move |doc| {
				set_value(doc, root, vec![Seg::key("package"), Seg::key("edition")], New::Str(e), &[
					"version", "name",
				]);
			}),
		})
		.collect();
	popup(doc, root, invoker, items);
}

/// Opens `items` as a menu under `invoker`.
fn popup(doc: &mut Document, root: NodeId, invoker: NodeId, items: Vec<PopupItem>) {
	let rect = doc.rect(invoker).raw();
	doc.emit(root, EditorAction::Feel(Feel::Medium));
	open_popup(doc, root, rect.x, rect.y + rect.h + 4.0, Some(invoker), items);
}

/// The version pill's menu: the bumps, then Edit.
fn version_menu(doc: &mut Document, root: NodeId, invoker: NodeId) {
	let Some((path, version)) = with(doc, root, |_, f| {
		let version = match &f.manifest {
			Some(Manifest::Npm(m)) => m.version.clone(),
			Some(Manifest::Cargo(m)) => match m.package.as_ref().map(|p| &p.version) {
				Some(stencil_deps::cargo::Field::Set(v)) => Some(v.clone()),
				_ => None,
			},
			None => None,
		};
		Some((f.path_of(&Sel::Version)?, version.as_deref().and_then(Version::parse)))
	})
	.flatten() else {
		return;
	};
	let mut items = Vec::new();
	if let Some(version) = version {
		for (bump, key) in [
			(semver::Bump::Patch, "data_form.bump_patch"),
			(semver::Bump::Minor, "data_form.bump_minor"),
			(semver::Bump::Major, "data_form.bump_major"),
			(semver::Bump::Pre, "data_form.bump_pre"),
		] {
			let next = semver::bump(&version, bump).to_string();
			let path = path.clone();
			let shown = next.clone();
			items.push(PopupItem::Row {
				label:    tr!(key).into_owned(),
				detail:   Some(shown),
				keys:     None,
				icon:     None,
				checked:  None,
				radio:    false,
				disabled: false,
				danger:   false,
				on_click: Rc::new(move |doc| {
					set_value(doc, root, path.clone(), New::Str(&next), &["name"]);
				}),
			});
		}
		items.push(PopupItem::Separator);
	}
	items.push(popup_row(tr!("data_form.edit_version"), move |doc| {
		with(doc, root, |doc, f| f.set_sel(doc, Some(Sel::Version)));
		edit(doc, root, Target::Field(Sel::Version));
	}));
	popup(doc, root, invoker, items);
}

/// Switches to the outline at `sel`'s path.
fn open_outline(doc: &mut Document, root: NodeId, sel: &Sel) {
	if let Some(path) = with(doc, root, |_, f| f.path_of(sel)).flatten() {
		open_path(doc, root, path);
	}
}

/// Switches to the outline at `path`.
fn open_path(doc: &mut Document, root: NodeId, path: Vec<Seg>) {
	if let Some(data_root) = doc.closest(root, ".ed-data") {
		DataHandle::from_root(data_root).with(doc, |_, data| data.queue_reveal_path(path));
	}
	doc.emit(root, EditorAction::Mode(Mode::Outline));
}

/// Runs script `name` in a pane beside.
fn run_script(doc: &mut Document, root: NodeId, name: &str) {
	let Some((command, dir)) = with(doc, root, |_, f| match &f.manifest {
		Some(Manifest::Npm(m)) => Some((npm::Manager::detect(m, &f.dir).run(name), f.dir.clone())),
		_ => None,
	})
	.flatten() else {
		return;
	};
	tracing::debug!(script = name, command = command.as_str(), "script run");
	doc.emit(root, EditorAction::RunScript { script: name.to_owned(), command, cwd: dir });
	doc.emit(root, EditorAction::Feel(Feel::Light));
}

/// ⌘⏎: runs the selected script.
fn run_selected(doc: &mut Document, root: NodeId) -> bool {
	let sel = with(doc, root, |_, f| f.sel.clone()).flatten();
	if let Some(Sel::Script(name)) = sel {
		run_script(doc, root, &name);
		true
	} else {
		false
	}
}

/// Installs the dependencies with the package's manager.
fn install(doc: &mut Document, root: NodeId) {
	let Some((command, dir)) = with(doc, root, |_, f| match &f.manifest {
		Some(Manifest::Npm(m)) => {
			let dir = f
				.lock_path
				.as_deref()
				.and_then(Path::parent)
				.unwrap_or(&f.dir)
				.to_path_buf();
			Some((npm::Manager::detect(m, &f.dir).install(), dir))
		},
		_ => None,
	})
	.flatten() else {
		return;
	};
	doc.emit(root, EditorAction::RunCommand { command, cwd: dir });
	doc.emit(root, EditorAction::Feel(Feel::Light));
}

/// ⌘N: "Add package…" takes the keyboard.
fn add_dep(doc: &mut Document, root: NodeId) {
	if with(doc, root, |doc, f| f.set_sel(doc, Some(Sel::AddDep))).is_some() {
		edit(doc, root, Target::Dep);
	}
}

/// ⌘⌫: removes the selected dependency, script or feature.
fn remove_selected(doc: &mut Document, root: NodeId) -> bool {
	let Some(path) = with(doc, root, |_, f| match &f.sel {
		Some(sel @ (Sel::Dep(..) | Sel::Script(_) | Sel::Feature(_))) => f.path_of(sel),
		_ => None,
	})
	.flatten() else {
		return false;
	};
	remove(doc, root, path)
}

/// Updates dependency `name`'s range to allow the latest release.
fn bump_latest(doc: &mut Document, root: NodeId, group: &Group, name: &str) {
	let Some(value) = with(doc, root, |_, f| {
		let row = f.row(group, name)?;
		let latest = f.info(&row.package)?.latest()?.version.clone();
		let range = row.range.as_deref()?;
		let recipe = f.recipe?;
		let flavor = recipe.flavor();
		let style = semver::Range::parse(range, flavor).map_or(Style::Caret, |r| r.style());
		let range = model::rewrite(range, flavor, Some(&latest), style)?;
		Some(model::with_range(recipe, row.req.as_deref()?, &range))
	})
	.flatten() else {
		return;
	};
	set_range(doc, root, group, name, &value);
}

/// Moves dependency `name` from `from` to table `to`.
fn move_dep(doc: &mut Document, root: NodeId, from: &Group, name: &str, to: &Group) {
	let Some(recipe) = with(doc, root, |_, f| f.recipe).flatten() else {
		return;
	};
	let mut path = from.path();
	path.push(Seg::key(name));
	let to_path = to.path();
	let moved = commit(doc, root, |tree, text| {
		let node = tree.find(&path).ok_or(EditError::Missing)?;
		let new = model::move_entry(tree, text, node, &to_path, Group::roots(recipe))?;
		Ok(vec![model::splice(text, &new)])
	});
	if moved {
		let to = to.clone();
		let name = name.to_owned();
		with(doc, root, |_, f| {
			f.group = Some(to.clone());
			f.sel = Some(Sel::Dep(to, name));
		});
	}
}

/// A dependency row's ⋯ menu.
fn dep_menu(doc: &mut Document, root: NodeId, group: Group, name: String, invoker: NodeId) {
	let Some((recipe, groups, package, notes)) = with(doc, root, |_, f| {
		let row = f.row(&group, &name)?;
		let recipe = f.recipe?;
		let mut groups: Vec<Group> = match recipe {
			Recipe::Npm => npm::Group::ALL.into_iter().map(Group::Npm).collect(),
			Recipe::Cargo => [
				stencil_deps::cargo::DepKind::Normal,
				stencil_deps::cargo::DepKind::Dev,
				stencil_deps::cargo::DepKind::Build,
			]
			.into_iter()
			.map(|k| Group::Cargo(k, None))
			.collect(),
		};
		for (g, _) in &f.groups {
			if !groups.contains(g) {
				groups.push(g.clone());
			}
		}
		groups.retain(|g| *g != group);
		let version = f
			.locked(row)
			.and_then(|p| Version::parse(&p.version))
			.or_else(|| f.info(&row.package)?.latest().map(|r| r.version.clone()));
		let notes = version.and_then(|v| f.info(&row.package)?.notes(&v));
		// npm values that never reach the registry have no page there.
		let listed =
			recipe == Recipe::Cargo || matches!(row.origin, Origin::Registry | Origin::Catalog(_));
		Some((recipe, groups, listed.then(|| row.package.clone()), notes))
	})
	.flatten() else {
		return;
	};
	let moves: Vec<PopupItem> = groups
		.into_iter()
		.map(|to| {
			let (from, name) = (group.clone(), name.clone());
			popup_row(view::group_label(&to), move |doc| move_dep(doc, root, &from, &name, &to))
		})
		.collect();
	let mut items = vec![PopupItem::Submenu {
		label:    tr!("data_form.move_to").into_owned(),
		disabled: moves.is_empty(),
		items:    moves,
	}];
	if let Some(package) = package {
		let (registry, url) = match recipe {
			Recipe::Npm => ("npm", format!("https://www.npmjs.com/package/{package}")),
			Recipe::Cargo => ("crates.io", format!("https://crates.io/crates/{package}")),
		};
		items.push(popup_row(tr!("data_form.open_registry", registry = registry), move |doc| {
			doc.emit(root, EditorAction::OpenUrl(url.clone()));
		}));
	}
	if let Some(notes) = notes {
		items.push(popup_row(tr!("data_form.release_notes"), move |doc| {
			doc.emit(root, EditorAction::OpenUrl(notes.clone()));
		}));
	}
	items.push(PopupItem::Separator);
	let mut path = group.path();
	path.push(Seg::key(name.as_str()));
	items.push(PopupItem::Row {
		label:    tr!("data_form.remove").into_owned(),
		detail:   None,
		keys:     None,
		icon:     None,
		checked:  None,
		radio:    false,
		disabled: false,
		danger:   true,
		on_click: Rc::new(move |doc| {
			remove(doc, root, path.clone());
		}),
	});
	popup(doc, root, invoker, items);
}

/// A feature's enable chip's menu: remove it.
fn enable_menu(
	doc: &mut Document,
	root: NodeId,
	feature: String,
	index: usize,
	label: String,
	invoker: NodeId,
) {
	let path = vec![Seg::key("features"), Seg::key(feature.as_str()), Seg::Index(index)];
	let items = vec![PopupItem::Row {
		label:    tr!("data_form.remove_enable", enable = label.as_str()),
		detail:   None,
		keys:     None,
		icon:     None,
		checked:  None,
		radio:    false,
		disabled: false,
		danger:   true,
		on_click: Rc::new(move |doc| {
			remove(doc, root, path.clone());
		}),
	}];
	popup(doc, root, invoker, items);
}

/// The "Add package…" field changed: the registry is asked once typing
/// rests.
fn searched(doc: &mut Document, root: NodeId) {
	let Some(query) = with(doc, root, |doc, f| {
		f.hit = None;
		f.editing_text(doc, 0)
	})
	.flatten() else {
		return;
	};
	let query = query.trim().to_owned();
	doc.after_for(root, SEARCH_DELAY, move |doc| {
		with(doc, root, |doc, f| {
			let (Some(cache), Some(recipe)) = (f.net.cache.clone(), f.recipe) else {
				return;
			};
			if f.editing_text(doc, 0).as_deref().map(str::trim) != Some(query.as_str())
				|| query.is_empty()
			{
				return;
			}
			let (q, online, eco) = (query.clone(), f.net.online, recipe.ecosystem());
			let job = Job::spawn(&f.waker, move || {
				let fetch = Fetch { cache: &cache, max_age: REGISTRY_AGE, online };
				registry::search(eco, &q, fetch).unwrap_or_default()
			});
			f.search = Some((query.clone(), job));
		});
	});
}

/// Keys of an inline editor: ⏎ writes, Esc cancels; the version popover
/// cycles styles with ⇥ and walks releases with ↑↓; the search walks hits.
fn editor_key(doc: &mut Document, root: NodeId, field: usize, ev: &mut Event) {
	let Some(key) = ev.key else { return };
	let handled = match key {
		Key::Enter => {
			let two = with(doc, root, |_, f| {
				f.editing
					.as_ref()
					.is_some_and(|e| e.inputs.len() > field + 1)
			});
			if two == Some(true) {
				with(doc, root, |doc, f| {
					if let Some(e) = &mut f.editing {
						e.at = field + 1;
						doc.focus(e.inputs[field + 1]);
					}
				});
			} else {
				submit(doc, root);
			}
			true
		},
		Key::Escape => {
			cancel(doc, root);
			true
		},
		Key::Tab => with(doc, root, |doc, f| {
			if let Some(pop) = &mut f.pop {
				pop.style = if ev.mods.shift {
					model::cycle(model::cycle(pop.style))
				} else {
					model::cycle(pop.style)
				};
				f.render_pop(doc);
				true
			} else if let Some(e) = &mut f.editing
				&& e.inputs.len() > 1
			{
				e.at = (field + 1) % e.inputs.len();
				doc.focus(e.inputs[e.at]);
				true
			} else {
				false
			}
		})
		.unwrap_or(false),
		Key::Up | Key::Down => with(doc, root, |doc, f| {
			let down = key == Key::Down;
			if let Some(pop) = &mut f.pop {
				let n = pop.choices.len();
				if n == 0 {
					return false;
				}
				pop.pick = Some(match pop.pick {
					None => 0,
					Some(i) if down => (i + 1).min(n - 1),
					Some(i) => i.saturating_sub(1),
				});
				pop.typed = false;
				f.render_pop(doc);
				true
			} else if matches!(f.editing.as_ref().map(|e| &e.target), Some(Target::Dep))
				&& !f.hits.is_empty()
			{
				let n = f.hits.len();
				f.hit = Some(match f.hit {
					None => 0,
					Some(i) if down => (i + 1).min(n - 1),
					Some(i) => i.saturating_sub(1),
				});
				f.render(doc);
				true
			} else {
				false
			}
		})
		.unwrap_or(false),
		_ => false,
	};
	if handled {
		ev.prevent();
	}
	// The form's own keys never see an editor's.
	ev.stop();
}

/// An inline editor's text changed.
fn editor_input(doc: &mut Document, root: NodeId) {
	let target = with(doc, root, |doc, f| {
		if let Some(pop) = &mut f.pop {
			pop.typed = true;
			pop.pick = None;
			f.render_pop(doc);
		}
		f.editing.as_ref().map(|e| e.target.clone())
	})
	.flatten();
	if target == Some(Target::Dep) {
		searched(doc, root);
	}
}

/// Elapsed time as a row shows it: `12s`, `4m`, `2h`, `3d`.
fn short(ms: f64) -> String {
	let s = (ms.max(0.0) / 1000.0) as u64;
	if s < 60 {
		tr!("data_form.secs", n = s)
	} else if s < 3600 {
		tr!("data_form.mins", n = s / 60)
	} else if s < 86_400 {
		tr!("data_form.hours", n = s / 3600)
	} else {
		tr!("data_form.days", n = s / 86_400)
	}
}

/// When a release came out, as the popover says it: `today`, `3 days
/// ago`, `Apr 2024`.
fn age(published: i64) -> String {
	let now = web_time::SystemTime::now()
		.duration_since(web_time::UNIX_EPOCH)
		.map_or(0, |d| d.as_secs() as i64);
	let days = (now - published).max(0) / 86_400;
	if days == 0 {
		tr!("data_form.today").into_owned()
	} else if days < 45 {
		tr!("data_form.days_ago", n = days)
	} else {
		let (year, month) = model::year_month(published);
		let month = tr!(MONTHS[(month as usize).clamp(1, 12) - 1]);
		tr!("data_form.month_year", month = month, year = year)
	}
}

/// The month names' keys.
const MONTHS: [&str; 12] = [
	"data_form.month_1",
	"data_form.month_2",
	"data_form.month_3",
	"data_form.month_4",
	"data_form.month_5",
	"data_form.month_6",
	"data_form.month_7",
	"data_form.month_8",
	"data_form.month_9",
	"data_form.month_10",
	"data_form.month_11",
	"data_form.month_12",
];

/// The npm manager's name and version from `packageManager`
/// (`bun@1.2.4` → `bun 1.2.4`).
fn manager_label(pm: &str) -> String {
	let pm = pm.split('+').next().unwrap_or(pm);
	match pm.rsplit_once('@') {
		Some((name, version)) if !name.is_empty() => format!("{name} {version}"),
		_ => pm.to_owned(),
	}
}

/// An engine requirement in a chip (`node`, `>=20` → `node ≥ 20`).
fn engine_label(name: &str, range: &str) -> String {
	let range = range.trim();
	let range = if let Some(r) = range.strip_prefix(">=") {
		format!("≥ {}", r.trim())
	} else if let Some(r) = range.strip_prefix("<=") {
		format!("≤ {}", r.trim())
	} else {
		range.to_owned()
	};
	format!("{name} {range}")
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn running_script_ticks_and_keeps_its_duration_after_exit() {
		let mut doc = Document::new();
		let body = doc.body();
		let form = FormView::mount(&mut doc, body, &Wake::Noop);
		let start = doc.now;
		form.with(&mut doc, |doc, f| {
			f.recipe = Some(Recipe::Npm);
			f.manifest = Manifest::parse(Recipe::Npm, r#"{"scripts":{"build":"sleep 10"}}"#);
			f.set_script(doc, "build", ScriptState::Running { since: start });
		});
		doc.update(start + 1050.0);
		doc.run_callbacks();
		let label = |doc: &Document| doc.text_content(doc.query_all(".ed-df-state").unwrap()[0]);
		assert_eq!(label(&doc), tr!("data_form.running", time = short(1000.0)));
		form.with(&mut doc, |doc, f| {
			f.set_script(doc, "build", ScriptState::Passed { elapsed: 10_400.0 });
		});
		doc.update(start + 20_000.0);
		doc.run_callbacks();
		assert_eq!(label(&doc), tr!("data_form.passed", time = short(10_400.0)));
	}

	#[test]
	fn chip_labels_read_as_people_say_them() {
		assert_eq!(manager_label("bun@1.2.4"), "bun 1.2.4");
		assert_eq!(manager_label("pnpm@9.1.0+sha512.abc"), "pnpm 9.1.0");
		assert_eq!(engine_label("node", ">=20"), "node ≥ 20");
		assert_eq!(engine_label("node", "^18 || ^20"), "node ^18 || ^20");
	}
}
