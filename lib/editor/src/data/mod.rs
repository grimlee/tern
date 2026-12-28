//! Structured data in the file view (`.ed-data`): a data file's outline
//! ([`outline`]), a package manifest's form ([`form`]) and a lockfile's
//! package explorer ([`lock`]), over one parse of the document.
//!
//! Every edit is an [`stencil_data::Op`] turned into splices and applied
//! with [`crate::host::apply_edit`]: the text stays the source of truth, one
//! undo history serves every mode.
//!
//! The parse is cached by document version: text under [`SYNC_PARSE`]
//! parses on the UI thread as it is shown, bigger text off it (the outline
//! shows its loading state, or the last tree, until it lands). Event
//! handlers always get the tree of the current text ([`DataView::tree`]).

pub mod form;
pub mod just;
pub mod lock;
pub mod outline;
pub mod rules;
pub mod workflow;

use std::{
	path::{Path, PathBuf},
	rc::Rc,
	sync::Arc,
};

use flume::{Receiver, TryRecvError};
use stencil_code::{Document, Mode};
use stencil_data::{Format, Node, Seg, Tree, Value};
use stencil_textbuf::Rope;
use stencil_thread::Wake;
use stencil_ui::{NodeId as El, ui};

use crate::host::{PopupItem, with_state};

/// Text up to this many bytes parses on the UI thread.
pub const SYNC_PARSE: usize = 256 * 1024;

/// Keys the data view consumes before the host gets its shortcuts. Both
/// manifest forms own Add (a dependency or a workflow step); task lists
/// use the same mode but leave that chord alone.
pub fn reserves_key(kind: stencil_code::Kind, mode: Mode, press: &stencil_ui::KeyPress) -> bool {
	kind == stencil_code::Kind::Manifest && mode == Mode::Form && add_key(press.key, press.mods)
}

fn add_key(key: stencil_ui::Key, mods: stencil_ui::Modifiers) -> bool {
	mods.primary && key.lowercase() == stencil_ui::Key::Char('n')
}

/// Row shortcuts the host takes before the outline or rules view can run them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyClaims {
	outline:   RowClaims,
	rules:     RowClaims,
	copy_path: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RowClaims {
	fix:    bool,
	insert: bool,
}

impl KeyClaims {
	/// Probe the same primary-key gestures the rows handle. Outline rows have
	/// an edit context; rule rows do not, so the host may keep different keys.
	pub fn resolve(keeps: impl Fn(Mode, &stencil_ui::KeyPress) -> bool) -> Self {
		use stencil_ui::{Key, KeyPress, Modifiers, Physical};
		let primary = |key: Key, shift| {
			let (code, unshifted) = key.us_physical();
			KeyPress {
				key,
				mods: Modifiers { primary: true, shift, ..Default::default() },
				physical: Physical { code, unshifted },
			}
		};
		let rows = |mode| RowClaims {
			fix:    keeps(mode, &primary(Key::Char('.'), false)),
			insert: keeps(mode, &primary(Key::Enter, false)),
		};
		Self {
			outline:   rows(Mode::Outline),
			rules:     rows(Mode::Rules),
			copy_path: keeps(Mode::Outline, &primary(Key::Char('C'), true)),
		}
	}

	fn get(doc: &stencil_ui::Document, root: El) -> Self {
		doc.context::<crate::EditorPolicy>(root)
			.map_or_default(|p| p.data_keys)
	}
}

impl RowClaims {
	const fn fix_keys(self) -> &'static [&'static str] {
		if self.fix { &[] } else { &["cmd", "."] }
	}

	const fn insert_keys(self) -> &'static [&'static str] {
		if self.insert { &[] } else { &["cmd", "enter"] }
	}
}

/// What the data views may fetch and where they keep it
/// ([`crate::FileView::set_net`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Net {
	/// Registries and schema catalogs may be asked (off in headless
	/// sessions and when the user turned online lookups off).
	pub online: bool,
	/// The folder fetched schemas and registry answers are cached in
	/// (`None`: nothing is fetched, cached or not).
	pub cache:  Option<PathBuf>,
}

/// A package script's run as the host saw it
/// ([`crate::FileView::set_script`]); times in milliseconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScriptState {
	/// Not run here.
	Idle,
	/// Running in a pane since `since`.
	Running {
		/// When it started.
		since: f64,
	},
	/// Exited 0.
	Passed {
		/// How long the command ran.
		elapsed: f64,
	},
	/// Exited non-zero.
	Failed {
		/// How long the command ran.
		elapsed: f64,
	},
}

/// What the host measured or fetched for a file, pushed to its view
/// ([`crate::FileView::feed`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Feed {
	/// A rules file's census.
	Rules(stencil_data::rules::Facts),
	/// The answer to a rules view's "check a path".
	Verdict(stencil_data::rules::Verdict),
	/// A workflow's latest runs.
	Runs(stencil_data::workflow::Runs),
	/// An action repository's tags.
	Tags(stencil_data::workflow::Tags),
}

/// What [`DataView::show`] shows.
#[derive(Clone, Copy, Debug)]
pub struct Show<'a> {
	/// The file's path (its format and recipe come from its name).
	pub path: &'a str,
	/// Outline, Form or Packages.
	pub mode: Mode,
	/// The file as committed at `HEAD` (a lockfile's "Since HEAD").
	pub head: Option<&'a Rope>,
	/// What may be fetched.
	pub net:  &'a Net,
}

/// One parse: the text and its tree.
#[derive(Clone, Debug)]
pub struct Parsed {
	/// The document version parsed (`u64::MAX` for decoded bytes).
	pub version: u64,
	/// The text (empty for binary files: spans index their bytes).
	pub text:    Arc<str>,
	/// Its tree.
	pub tree:    Arc<Tree>,
}

impl Parsed {
	/// Parses `text` (document `version`) as `format`.
	fn new(format: Format, version: u64, text: Arc<str>) -> Self {
		let _span = tracing::debug_span!("data_parse", bytes = text.len(), ?format).entered();
		let tree = Arc::new(stencil_data::parse(format, &text));
		Self { version, text, tree }
	}

	/// Whether the text parsed without errors.
	pub fn good(&self) -> bool {
		self.tree.errors.is_empty()
	}
}

/// A mounted [`DataView`]: the `Copy` handle apps use to reach its state on
/// its `.ed-data` root node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DataHandle {
	root: El,
}

impl DataHandle {
	/// Mounts the data views under `parent`; `waker` wakes the window when
	/// background work finishes, and the host then calls [`DataView::refresh`].
	pub fn mount(doc: &mut stencil_ui::Document, parent: El, waker: &Wake) -> Self {
		DataView::mount(doc, parent, waker)
	}

	/// Wraps an already-mounted `.ed-data` root node as a [`DataHandle`].
	#[must_use]
	pub const fn from_root(root: El) -> Self {
		Self { root }
	}

	/// The `.ed-data` root element.
	#[must_use]
	pub const fn root(self) -> El {
		self.root
	}

	/// The data view, when mounted and not lent out.
	#[must_use]
	pub fn view(self, doc: &stencil_ui::Document) -> Option<&DataView> {
		doc.state::<DataView>(self.root)
	}

	/// Calls `f` with the UI document and data view; returns `None` when
	/// unmounted or already lent out.
	pub fn with<R>(
		self,
		doc: &mut stencil_ui::Document,
		f: impl FnOnce(&mut stencil_ui::Document, &mut DataView) -> R,
	) -> Option<R> {
		with_state(doc, self.root, f)
	}
}

/// The data views of one file block (see the module docs).
pub struct DataView {
	root:           El,
	waker:          Wake,
	/// The file's path and its format.
	path:           String,
	format:         Option<Format>,
	/// The mode shown.
	mode:           Option<Mode>,
	/// What may be fetched.
	net:            Net,
	/// The parse of the current version (or the newest one finished).
	parsed:         Option<Parsed>,
	/// The last parse without errors.
	good:           Option<Parsed>,
	/// An off-thread parse and the version it reads.
	parsing:        Option<(u64, Receiver<Parsed>)>,
	/// The document version last shown, and whether it is read-only.
	version:        Option<u64>,
	read_only:      bool,
	/// The version, mode and read-only state last shown ([`Self::show`]
	/// returns at once while they hold).
	last:           Option<(u64, Mode, bool)>,
	/// The bytes decoded (binary files), by identity.
	bytes:          Option<Arc<[u8]>>,
	/// The lockfile version last given to the explorer.
	lock_seen:      Option<u64>,
	/// The tree last given to the form.
	form_seen:      Option<u64>,
	/// The justfile version last given to the recipe list.
	just_seen:      Option<u64>,
	/// Script states, replayed into a form mounted later.
	scripts:        Vec<(String, ScriptState)>,
	outline:        Option<outline::OutlineHandle>,
	form:           Option<form::FormHandle>,
	lock:           Option<lock::LockHandle>,
	just:           Option<just::JustHandle>,
	rules:          Option<rules::RulesHandle>,
	workflow:       Option<workflow::WorkflowHandle>,
	/// The rules text version last given to the rules view.
	rules_seen:     Option<u64>,
	/// The tree last given to the workflow form.
	workflow_seen:  Option<u64>,
	/// The latest feed of each kind, replayed into views mounted later.
	feeds:          Vec<Feed>,
	/// A path queued by the form ("More fields") to reveal once the outline
	/// shows.
	pending_reveal: Option<Vec<Seg>>,
}

/// Which sub-view a mode shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sub {
	Outline,
	Form,
	Lock,
	Just,
	Rules,
	Workflow,
}

impl DataView {
	/// Mounts the data views under `parent`; `waker` wakes the window when
	/// background work (parses, schemas, registry answers) finishes, and the
	/// host then calls [`Self::refresh`].
	pub fn mount(ui: &mut stencil_ui::Document, parent: El, waker: &Wake) -> DataHandle {
		let root = ui!(retain ui, parent => <div class="ed-data"/>);
		let view = Self {
			root,
			waker: waker.clone(),
			path: String::new(),
			format: None,
			mode: None,
			net: Net::default(),
			parsed: None,
			good: None,
			parsing: None,
			version: None,
			read_only: false,
			last: None,
			bytes: None,
			lock_seen: None,
			form_seen: None,
			just_seen: None,
			scripts: Vec::new(),
			outline: None,
			form: None,
			lock: None,
			just: None,
			rules: None,
			workflow: None,
			rules_seen: None,
			workflow_seen: None,
			feeds: Vec::new(),
			pending_reveal: None,
		};
		ui.set_state(root, view);
		DataHandle { root }
	}

	/// The sub-view the shown mode uses.
	fn sub(&self) -> Sub {
		match self.mode {
			Some(Mode::Packages) => Sub::Lock,
			Some(Mode::Rules) => Sub::Rules,
			Some(Mode::Form) if is_just(&self.path) => Sub::Just,
			Some(Mode::Form) if is_workflow(&self.path) => Sub::Workflow,
			Some(Mode::Form) => Sub::Form,
			_ => Sub::Outline,
		}
	}

	/// The root element.
	pub const fn root(&self) -> El {
		self.root
	}

	/// The `Copy` handle for this view.
	#[must_use]
	pub const fn handle(&self) -> DataHandle {
		DataHandle { root: self.root }
	}

	/// Queues `path` to be revealed when the outline next shows.
	pub(crate) fn queue_reveal_path(&mut self, path: Vec<Seg>) {
		self.pending_reveal = Some(path);
	}

	/// Takes the path, mode and network of `show`; true when the path
	/// changed (everything parsed is dropped).
	fn take_show(&mut self, ui: &mut stencil_ui::Document, show: &Show<'_>) -> bool {
		let moved = self.path != show.path;
		if moved {
			show.path.clone_into(&mut self.path);
			self.format = Format::from_path(Path::new(show.path));
			self.parsed = None;
			self.good = None;
			self.parsing = None;
			self.bytes = None;
			self.version = None;
			self.lock_seen = None;
			self.form_seen = None;
			self.just_seen = None;
			self.rules_seen = None;
			self.workflow_seen = None;
			self.feeds.clear();
		}
		self.net = show.net.clone();
		if self.mode != Some(show.mode) {
			self.mode = Some(show.mode);
			self.toggle(ui);
		}
		moved
	}

	/// Shows the sub-view of the mode, steps the others aside.
	fn toggle(&mut self, ui: &mut stencil_ui::Document) {
		let sub = self.sub();
		if sub != Sub::Outline
			&& let Some(outline) = self.outline
		{
			outline.with(ui, |ui, o| o.dismiss_expanded(ui));
		}
		let roots = [
			(self.outline.map(outline::OutlineHandle::root), Sub::Outline),
			(self.form.map(form::FormHandle::root), Sub::Form),
			(self.lock.map(lock::LockHandle::root), Sub::Lock),
			(self.just.map(just::JustHandle::root), Sub::Just),
			(self.rules.map(rules::RulesHandle::root), Sub::Rules),
			(self.workflow.map(workflow::WorkflowHandle::root), Sub::Workflow),
		];
		for (root, of) in roots {
			if let Some(root) = root {
				ui.toggle_class(root, "ed-off", of != sub);
			}
		}
	}

	/// Shows `doc` as `show.mode`; cheap when nothing changed since the last
	/// call.
	pub fn show(&mut self, ui: &mut stencil_ui::Document, doc: &Document, show: &Show<'_>) {
		let key = (doc.version, show.mode, doc.meta.read_only.is_some());
		if self.last == Some(key) && self.path == show.path && self.net == *show.net {
			return;
		}
		self.last = Some(key);
		self.take_show(ui, show);
		self.read_only = doc.meta.read_only.is_some();
		match show.mode {
			Mode::Packages => {
				if self.lock.is_none() {
					let handle = lock::LockView::mount(ui, self.root, &self.waker);
					self.lock = Some(handle);
					self.lock_seen = None;
					self.toggle(ui);
				}
				if self.lock_seen != Some(doc.version) {
					self.lock_seen = Some(doc.version);
					let text = doc.text.text(0..doc.text.len());
					if let Some(lock) = self.lock {
						lock.with(ui, |ui, l| l.show(ui, &text, doc.version, show));
					}
				}
			},
			Mode::Rules => {
				if self.rules.is_none() {
					let handle = rules::RulesView::mount(ui, self.root, &self.waker);
					let feeds: Vec<Feed> = self
						.feeds
						.iter()
						.filter(|f| matches!(f, Feed::Rules(_) | Feed::Verdict(_)))
						.cloned()
						.collect();
					if !feeds.is_empty() {
						handle.with(ui, |ui, r| {
							for f in &feeds {
								r.feed(ui, f);
							}
						});
					}
					self.rules = Some(handle);
					self.rules_seen = None;
					self.toggle(ui);
				}
				if self.rules_seen != Some(doc.version) {
					self.rules_seen = Some(doc.version);
					let text = doc.text.text(0..doc.text.len());
					let read_only = self.read_only;
					if let Some(r) = self.rules {
						r.with(ui, |ui, r| {
							r.set_read_only(ui, read_only);
							r.show(ui, &text, doc.version, show);
						});
					}
				}
			},
			Mode::Form if is_workflow(&self.path) => {
				self.ensure(doc);
				if self.workflow.is_none() {
					let handle = workflow::WorkflowView::mount(ui, self.root, &self.waker);
					let feeds: Vec<Feed> = self
						.feeds
						.iter()
						.filter(|f| matches!(f, Feed::Runs(_) | Feed::Tags(_)))
						.cloned()
						.collect();
					if !feeds.is_empty() {
						handle.with(ui, |ui, w| {
							for f in &feeds {
								w.feed(ui, f);
							}
						});
					}
					self.workflow = Some(handle);
					self.workflow_seen = None;
					self.toggle(ui);
				}
				self.show_workflow(ui, show);
			},
			Mode::Form if is_just(&self.path) => {
				if self.just.is_none() {
					let handle = just::JustView::mount(ui, self.root, &self.waker);
					self.just = Some(handle);
					self.just_seen = None;
					let scripts = self.scripts.clone();
					if !scripts.is_empty() {
						handle.with(ui, |ui, j| {
							for (name, state) in &scripts {
								j.set_script(ui, name, *state);
							}
						});
					}
					self.toggle(ui);
				}
				if self.just_seen != Some(doc.version) {
					self.just_seen = Some(doc.version);
					let text = doc.text.text(0..doc.text.len());
					if let Some(j) = self.just {
						j.with(ui, |ui, j| j.show(ui, &text, doc.version, show));
					}
				}
			},
			Mode::Form => {
				self.ensure(doc);
				if self.form.is_none() {
					let handle = form::FormView::mount(ui, self.root, &self.waker);
					self.form = Some(handle);
					self.form_seen = None;
					let scripts = self.scripts.clone();
					if !scripts.is_empty() {
						handle.with(ui, |ui, f| {
							for (name, state) in &scripts {
								f.set_script(ui, name, *state);
							}
						});
					}
					self.toggle(ui);
				}
				self.show_form(ui, show);
			},
			_ => {
				if self.format.is_some() {
					self.ensure(doc);
				}
				self.version = Some(doc.version);
				self.show_outline(ui);
			},
		}
	}

	/// Hands the form the newest parse, once per version.
	fn show_form(&mut self, ui: &mut stencil_ui::Document, show: &Show<'_>) {
		let (Some(form), Some(p)) = (self.form, &self.parsed) else {
			return;
		};
		if self.form_seen == Some(p.version) {
			return;
		}
		self.form_seen = Some(p.version);
		let p = p.clone();
		form.with(ui, |ui, f| f.show(ui, &p.text, &p.tree, p.version, show));
	}

	/// Hands the workflow form the newest parse, once per version.
	fn show_workflow(&mut self, ui: &mut stencil_ui::Document, show: &Show<'_>) {
		let (Some(w), Some(p)) = (self.workflow, &self.parsed) else {
			return;
		};
		if self.workflow_seen == Some(p.version) {
			return;
		}
		self.workflow_seen = Some(p.version);
		let p = p.clone();
		w.with(ui, |ui, w| w.show(ui, &p.text, &p.tree, p.version, show));
	}

	/// Mounts the outline when needed and shows the parse.
	fn show_outline(&mut self, ui: &mut stencil_ui::Document) {
		if self.outline.is_none() {
			let handle = outline::OutlineView::mount(ui, self.root, &self.waker);
			self.outline = Some(handle);
			self.toggle(ui);
		}
		let current = self
			.parsed
			.as_ref()
			.filter(|p| Some(p.version) == self.version || p.version == u64::MAX)
			.or(self.parsed.as_ref())
			.cloned();
		let good = self.good.clone();
		let cx_path = self.path.clone();
		let cx_net = self.net.clone();
		let format = self.format;
		let read_only = self.read_only || self.bytes.is_some();
		let pending = self.parsing.is_some();
		let pending_reveal = self.pending_reveal.take();
		if let Some(o) = self.outline {
			o.with(ui, |ui, o| {
				let cx = outline::Context { path: &cx_path, net: &cx_net, format, read_only, pending };
				o.show(ui, current.as_ref(), good.as_ref(), &cx);
				if let Some(path) = pending_reveal {
					o.reveal_path(ui, &path);
				}
			});
		}
	}

	/// Parses the current version: at once when small, else off the UI
	/// thread (unless that parse is out already).
	fn ensure(&mut self, doc: &Document) {
		let version = doc.version;
		if self.parsed.as_ref().is_some_and(|p| p.version == version)
			|| self.parsing.as_ref().is_some_and(|(v, _)| *v == version)
		{
			return;
		}
		let Some(format) = self.format else {
			return;
		};
		if doc.text.len() <= SYNC_PARSE {
			let text: Arc<str> = Arc::from(doc.text.text(0..doc.text.len()));
			self.parsing = None;
			self.land(Parsed::new(format, version, text));
			return;
		}
		let rope = doc.text.clone();
		self.parsing = Some((
			version,
			background(&self.waker, move || {
				let text: Arc<str> = Arc::from(rope.text(0..rope.len()));
				Parsed::new(format, version, text)
			}),
		));
	}

	/// Takes a finished parse.
	fn land(&mut self, parsed: Parsed) {
		if parsed.good() {
			self.good = Some(parsed.clone());
		}
		self.parsed = Some(parsed);
	}

	/// Shows a binary file's `bytes` (`BSON`, `MessagePack`, `CBOR`) as a
	/// read-only outline.
	pub fn show_bytes(&mut self, ui: &mut stencil_ui::Document, bytes: &Arc<[u8]>, show: &Show<'_>) {
		self.take_show(ui, show);
		self.read_only = true;
		let same = self.bytes.as_ref().is_some_and(|b| Arc::ptr_eq(b, bytes));
		if !same {
			self.bytes = Some(Arc::clone(bytes));
			self.parsed = None;
			self.good = None;
			if let Some(format) = self.format {
				let bytes = Arc::clone(bytes);
				let decode = move || {
					let _span = tracing::debug_span!("data_decode", bytes = bytes.len()).entered();
					let tree = Arc::new(stencil_data::decode(format, &bytes));
					Parsed { version: u64::MAX, text: Arc::from(""), tree }
				};
				if self.bytes.as_ref().is_some_and(|b| b.len() <= SYNC_PARSE) {
					self.parsing = None;
					self.land(decode());
				} else {
					self.parsing = Some((u64::MAX, background(&self.waker, decode)));
				}
			}
		}
		self.version = Some(u64::MAX);
		self.show_outline(ui);
	}

	/// Applies finished background work; true when anything changed.
	pub fn refresh(&mut self, ui: &mut stencil_ui::Document) -> bool {
		let mut changed = false;
		if let Some((_, rx)) = &self.parsing {
			match rx.try_recv() {
				Ok(parsed) => {
					self.parsing = None;
					self.land(parsed);
					changed = true;
					let path = self.path.clone();
					let net = self.net.clone();
					let show = Show { path: &path, mode: Mode::Form, head: None, net: &net };
					match self.sub() {
						Sub::Form => self.show_form(ui, &show),
						Sub::Workflow => self.show_workflow(ui, &show),
						Sub::Outline => self.show_outline(ui),
						Sub::Lock | Sub::Just | Sub::Rules => {},
					}
				},
				Err(TryRecvError::Disconnected) => self.parsing = None,
				Err(TryRecvError::Empty) => {},
			}
		}
		if let Some(o) = self.outline {
			changed |= o.with(ui, |ui, o| o.refresh(ui)).unwrap_or(false);
		}
		if let Some(f) = self.form {
			changed |= f.with(ui, |ui, f| f.refresh(ui)).unwrap_or(false);
		}
		if let Some(l) = self.lock {
			changed |= l.with(ui, |ui, l| l.refresh(ui)).unwrap_or(false);
		}
		if let Some(w) = self.workflow {
			changed |= w.with(ui, |ui, w| w.refresh(ui)).unwrap_or(false);
		}
		if let Some(j) = self.just {
			changed |= j.with(ui, |ui, j| j.refresh(ui)).unwrap_or(false);
		}
		changed
	}

	/// Whether no background work is out (scenarios settle on it).
	pub fn settled(&self, ui: &stencil_ui::Document) -> bool {
		self.parsing.is_none()
			&& self.outline(ui).is_none_or(outline::OutlineView::settled)
			&& self.form(ui).is_none_or(form::FormView::settled)
			&& self.lock(ui).is_none_or(lock::LockView::settled)
			&& self.just(ui).is_none_or(just::JustView::settled)
			&& self
				.workflow(ui)
				.is_none_or(workflow::WorkflowView::settled)
	}

	/// Gives the shown view the keyboard.
	pub fn focus(&self, ui: &mut stencil_ui::Document) {
		match self.sub() {
			Sub::Just => {
				if let Some(j) = self.just {
					j.with(ui, |ui, j| j.focus(ui));
				}
			},
			Sub::Form => {
				if let Some(f) = self.form {
					f.with(ui, |ui, f| f.focus(ui));
				}
			},
			Sub::Lock => {
				if let Some(l) = self.lock {
					l.with(ui, |ui, l| l.focus(ui));
				}
			},
			Sub::Rules => {
				if let Some(r) = self.rules {
					r.with(ui, |ui, r| r.focus(ui));
				}
			},
			Sub::Workflow => {
				if let Some(w) = self.workflow {
					w.with(ui, |ui, w| w.focus(ui));
				}
			},
			Sub::Outline => {
				if let Some(o) = self.outline {
					o.with(ui, |ui, o| o.focus(ui));
				}
			},
		}
	}

	/// The tree of `doc`, parsed again when `doc` changed since the last
	/// parse: what event handlers compute edits on.
	pub fn tree(&mut self, doc: &Document) -> &Tree {
		let _ = self.current(doc);
		match &self.parsed {
			Some(p) => &p.tree,
			None => empty_tree(),
		}
	}

	/// The tree and text of `doc` (parsed now when stale).
	pub fn current(&mut self, doc: &Document) -> (Arc<Tree>, Arc<str>) {
		if self.bytes.is_none()
			&& self
				.parsed
				.as_ref()
				.is_none_or(|p| p.version != doc.version)
		{
			let format = self.format.unwrap_or(Format::Json);
			let text: Arc<str> = Arc::from(doc.text.text(0..doc.text.len()));
			if self
				.parsing
				.as_ref()
				.is_some_and(|(v, _)| *v == doc.version)
			{
				self.parsing = None;
			}
			self.land(Parsed::new(format, doc.version, text));
		}
		match &self.parsed {
			Some(p) => (Arc::clone(&p.tree), Arc::clone(&p.text)),
			None => (Arc::new(empty_tree().clone()), Arc::from("")),
		}
	}

	/// Shows the outline again from the current version of `doc` (after
	/// an edit, before the host's next show).
	pub(crate) fn resync(&mut self, ui: &mut stencil_ui::Document, doc: &Document) {
		if self.mode == Some(Mode::Outline) && self.format.is_some() && self.bytes.is_none() {
			self.ensure(doc);
			self.version = Some(doc.version);
			self.show_outline(ui);
		}
	}

	/// The selection's key path (`server`, `port`): the toolbar's crumbs
	/// after the file name. List items read `[i]`.
	pub fn crumbs(&self, ui: &stencil_ui::Document) -> Vec<String> {
		match self.sub() {
			Sub::Lock => self.lock(ui).map_or_default(lock::LockView::crumbs),
			Sub::Just => self.just(ui).map_or_default(just::JustView::crumbs),
			Sub::Rules => self.rules(ui).map_or_default(rules::RulesView::crumbs),
			Sub::Workflow => self
				.workflow(ui)
				.map_or_default(workflow::WorkflowView::crumbs),
			Sub::Form => self
				.form(ui)
				.and_then(form::FormView::selected)
				.map_or_default(|p| p.iter().map(crumb).collect()),
			Sub::Outline => self
				.outline(ui)
				.map_or_default(outline::OutlineView::crumbs),
		}
	}

	/// The selection's byte offset in the text (⌘E to Source lands there).
	pub fn offset(&self, ui: &stencil_ui::Document) -> Option<usize> {
		match self.sub() {
			Sub::Just => self.just(ui)?.offset(),
			Sub::Rules => self.rules(ui)?.offset(),
			Sub::Workflow => {
				let id = self.workflow(ui)?.selected()?;
				let p = self.parsed.as_ref()?;
				let node = p.tree.get(id)?;
				Some(
					node
						.key
						.as_ref()
						.filter(|k| !k.span.is_empty())
						.map_or(node.span.start, |k| k.span.start),
				)
			},
			Sub::Form => {
				let path = self.form(ui)?.selected()?;
				let p = self.parsed.as_ref()?;
				let id = p.tree.find(&path)?;
				let node = p.tree.node(id);
				Some(node.key.as_ref().map_or(node.span.start, |k| k.span.start))
			},
			Sub::Lock => None,
			Sub::Outline => self.outline(ui)?.offset(),
		}
	}

	/// Selects and scrolls to the entry at byte `offset` (⌘E from Source).
	pub fn reveal(&mut self, ui: &mut stencil_ui::Document, offset: usize) {
		match self.sub() {
			Sub::Just => {
				if let Some(j) = self.just {
					j.with(ui, |ui, j| j.reveal(ui, offset));
				}
			},
			Sub::Rules => {
				if let Some(r) = self.rules {
					r.with(ui, |ui, r| r.reveal(ui, offset));
				}
			},
			Sub::Workflow => {
				if let (Some(p), Some(w)) = (&self.parsed, self.workflow) {
					let id = p.tree.at(offset);
					w.with(ui, |ui, w| w.select(ui, id));
				}
			},
			Sub::Form => {
				let Some(p) = &self.parsed else {
					return;
				};
				let path = p.tree.path(p.tree.at(offset));
				if let Some(f) = self.form {
					f.with(ui, |ui, f| f.select(ui, &path));
				}
			},
			Sub::Lock => {},
			Sub::Outline => {
				if let Some(o) = self.outline {
					o.with(ui, |ui, o| o.reveal(ui, offset));
				}
			},
		}
	}

	/// Selects and scrolls to the entry at `path` (a crumb, a form's "More
	/// fields" row opening the outline).
	pub fn reveal_path(&mut self, ui: &mut stencil_ui::Document, path: &[Seg]) {
		match self.sub() {
			Sub::Form => {
				if let Some(f) = self.form {
					f.with(ui, |ui, f| f.select(ui, path));
				}
			},
			Sub::Workflow => {
				if let (Some(p), Some(w)) = (&self.parsed, self.workflow)
					&& let Some(id) = p.tree.find(path)
				{
					w.with(ui, |ui, w| w.select(ui, id));
				}
			},
			Sub::Outline => {
				if let Some(o) = self.outline {
					o.with(ui, |ui, o| o.reveal_path(ui, path));
				}
			},
			Sub::Just | Sub::Lock | Sub::Rules => {},
		}
	}

	/// Opens the shown view's filter (⌘F).
	pub fn open_find(&mut self, ui: &mut stencil_ui::Document) {
		match self.sub() {
			Sub::Lock => {
				if let Some(l) = self.lock {
					l.with(ui, |ui, l| l.open_find(ui));
				}
			},
			Sub::Just => {
				if let Some(j) = self.just {
					j.with(ui, |ui, j| j.open_find(ui));
				}
			},
			Sub::Rules => {
				if let Some(r) = self.rules {
					r.with(ui, |ui, r| r.open_find(ui));
				}
			},
			Sub::Form | Sub::Workflow => {},
			Sub::Outline => {
				if let Some(o) = self.outline {
					o.with(ui, |ui, o| o.open_find(ui));
				}
			},
		}
	}

	/// Applies what the host measured or fetched for this file (kept until
	/// the view that shows it mounts).
	pub fn feed(&mut self, ui: &mut stencil_ui::Document, feed: Feed) {
		match &feed {
			Feed::Rules(_) | Feed::Verdict(_) => {
				if let Some(r) = self.rules {
					r.with(ui, |ui, r| r.feed(ui, &feed));
				}
			},
			Feed::Runs(_) | Feed::Tags(_) => {
				if let Some(w) = self.workflow {
					w.with(ui, |ui, w| w.feed(ui, &feed));
				}
			},
		}
		let kind = std::mem::discriminant(&feed);
		self.feeds.retain(|f| std::mem::discriminant(f) != kind);
		self.feeds.push(feed);
	}

	/// Shows script `name`'s run state on the form.
	pub fn set_script(&mut self, ui: &mut stencil_ui::Document, name: &str, state: ScriptState) {
		match self.scripts.iter_mut().find(|(n, _)| n == name) {
			Some((_, s)) => *s = state,
			None => self.scripts.push((name.to_owned(), state)),
		}
		if let Some(f) = self.form {
			f.with(ui, |ui, f| f.set_script(ui, name, state));
		}
		if let Some(j) = self.just {
			j.with(ui, |ui, j| j.set_script(ui, name, state));
		}
	}

	/// The schema's label for the toolbar chip (`tsconfig schema`) and how
	/// many problems the document has against it; `None` without a schema.
	pub fn schema_chip(&self, ui: &stencil_ui::Document) -> Option<(String, usize)> {
		if self.mode.is_some_and(|m| m != Mode::Outline) {
			return None;
		}
		self.outline(ui)?.schema_chip()
	}

	/// The format the file is read as (`None`: not one the outline reads).
	pub const fn format(&self) -> Option<Format> {
		self.format
	}

	/// The outline handle, when mounted.
	pub const fn outline_handle(&self) -> Option<outline::OutlineHandle> {
		self.outline
	}

	/// The manifest form handle, when mounted.
	pub const fn form_handle(&self) -> Option<form::FormHandle> {
		self.form
	}

	/// The lockfile explorer handle, when mounted.
	pub const fn lock_handle(&self) -> Option<lock::LockHandle> {
		self.lock
	}

	/// The rules view handle, when mounted.
	pub const fn rules_handle(&self) -> Option<rules::RulesHandle> {
		self.rules
	}

	/// The workflow form handle, when mounted.
	pub const fn workflow_handle(&self) -> Option<workflow::WorkflowHandle> {
		self.workflow
	}

	/// The justfile recipe list handle, when mounted.
	pub const fn just_handle(&self) -> Option<just::JustHandle> {
		self.just
	}

	/// The outline, when mounted.
	pub fn outline<'a>(&self, ui: &'a stencil_ui::Document) -> Option<&'a outline::OutlineView> {
		self.outline?.view(ui)
	}

	/// Calls `f` with the mounted outline view.
	pub fn with_outline<R>(
		&self,
		ui: &mut stencil_ui::Document,
		f: impl FnOnce(&mut stencil_ui::Document, &mut outline::OutlineView) -> R,
	) -> Option<R> {
		self.outline?.with(ui, f)
	}

	/// The manifest form, when mounted.
	pub fn form<'a>(&self, ui: &'a stencil_ui::Document) -> Option<&'a form::FormView> {
		self.form?.view(ui)
	}

	/// Calls `f` with the mounted manifest form.
	pub fn with_form<R>(
		&self,
		ui: &mut stencil_ui::Document,
		f: impl FnOnce(&mut stencil_ui::Document, &mut form::FormView) -> R,
	) -> Option<R> {
		self.form?.with(ui, f)
	}

	/// The lockfile explorer, when mounted.
	pub fn lock<'a>(&self, ui: &'a stencil_ui::Document) -> Option<&'a lock::LockView> {
		self.lock?.view(ui)
	}

	/// Calls `f` with the mounted lockfile explorer.
	pub fn with_lock<R>(
		&self,
		ui: &mut stencil_ui::Document,
		f: impl FnOnce(&mut stencil_ui::Document, &mut lock::LockView) -> R,
	) -> Option<R> {
		self.lock?.with(ui, f)
	}

	/// ⌘L in Rules mode: gives the rules view's "check a path" field the
	/// keyboard; false when Rules mode isn't shown (the key keeps its usual
	/// meaning).
	pub fn focus_check(&self, ui: &mut stencil_ui::Document) -> bool {
		match (self.sub(), self.rules) {
			(Sub::Rules, Some(r)) => r.with(ui, |ui, r| r.focus_check(ui)).is_some(),
			_ => false,
		}
	}

	/// The rules view (ignore and attributes files), when mounted.
	pub fn rules<'a>(&self, ui: &'a stencil_ui::Document) -> Option<&'a rules::RulesView> {
		self.rules?.view(ui)
	}

	/// Calls `f` with the mounted rules view.
	pub fn with_rules<R>(
		&self,
		ui: &mut stencil_ui::Document,
		f: impl FnOnce(&mut stencil_ui::Document, &mut rules::RulesView) -> R,
	) -> Option<R> {
		self.rules?.with(ui, f)
	}

	/// The workflow form, when mounted.
	pub fn workflow<'a>(&self, ui: &'a stencil_ui::Document) -> Option<&'a workflow::WorkflowView> {
		self.workflow?.view(ui)
	}

	/// Calls `f` with the mounted workflow form.
	pub fn with_workflow<R>(
		&self,
		ui: &mut stencil_ui::Document,
		f: impl FnOnce(&mut stencil_ui::Document, &mut workflow::WorkflowView) -> R,
	) -> Option<R> {
		self.workflow?.with(ui, f)
	}

	/// A justfile's recipe list, when mounted.
	pub fn just<'a>(&self, ui: &'a stencil_ui::Document) -> Option<&'a just::JustView> {
		self.just?.view(ui)
	}

	/// Calls `f` with the mounted justfile recipe list.
	pub fn with_just<R>(
		&self,
		ui: &mut stencil_ui::Document,
		f: impl FnOnce(&mut stencil_ui::Document, &mut just::JustView) -> R,
	) -> Option<R> {
		self.just?.with(ui, f)
	}
}

/// Whether file `path` is a justfile (`justfile`, `.justfile`, `*.just`):
/// its Form mode is the recipe list.
pub fn is_just(path: &str) -> bool {
	let name = Path::new(path)
		.file_name()
		.and_then(|n| n.to_str())
		.unwrap_or("");
	let lower = name.to_ascii_lowercase();
	lower == "justfile"
		|| lower == ".justfile"
		|| Path::new(&lower).extension().is_some_and(|e| e == "just")
}

/// Whether file `path` is a GitHub Actions workflow
/// (`.github/workflows/*.yml`): its Form mode is the workflow form.
pub fn is_workflow(path: &str) -> bool {
	let p = Path::new(path);
	let ext = p
		.extension()
		.and_then(|e| e.to_str())
		.is_some_and(|e| e.eq_ignore_ascii_case("yml") || e.eq_ignore_ascii_case("yaml"));
	let dir = p.parent();
	let workflows = dir
		.and_then(Path::file_name)
		.is_some_and(|n| n == "workflows");
	let github = dir
		.and_then(Path::parent)
		.and_then(Path::file_name)
		.is_some_and(|n| n == ".github");
	ext && workflows && github
}

/// A crumb's label: a key, or `[i]` for a list item.
pub fn crumb(seg: &Seg) -> String {
	match seg {
		Seg::Key(k) => k.clone(),
		Seg::Index(i) => format!("[{i}]"),
	}
}

/// The tree of a file no format reads: an empty document.
fn empty_tree() -> &'static Tree {
	static EMPTY: std::sync::LazyLock<Tree> =
		std::sync::LazyLock::new(|| Tree::new(Format::Json, Node::new(Value::Null, 0..0)));
	&EMPTY
}

/// Reconciles `parent`'s children to the nodes produced by `build` using a
/// monotonic per-parent generation key, unmounting all prior children without
/// `clear_children`.
pub(super) fn replace_children(
	doc: &mut stencil_ui::Document,
	parent: El,
	build: impl FnOnce(&mut stencil_ui::Document, El),
) {
	#[derive(Clone, Copy, Default)]
	struct Gen(u64);
	#[derive(Clone, Copy, PartialEq, Eq, Hash)]
	struct Key(u64, usize);

	let prev = doc.children(parent).to_vec();
	let staging = doc.create(stencil_ui::Tag::Div);
	doc.append(parent, staging);
	build(doc, staging);
	let built = doc.children(staging).to_vec();
	let next_gen = doc.state::<Gen>(parent).map_or(0, |g| g.0).wrapping_add(1);
	doc.set_state(parent, Gen(next_gen));
	doc.reconcile_children(
		parent,
		built
			.into_iter()
			.enumerate()
			.map(|(i, n)| (parent, Key(next_gen, i), n)),
		|_doc, _parent, _key, &node| node,
		|_doc, _node, _key, _props| {},
	);
	doc.remove(staging);
	for child in prev {
		if doc.contains(child) && doc.parent(child) == Some(parent) && !doc.is_exiting(child) {
			doc.remove(child);
		}
	}
}

/// Builds a clickable [`PopupItem::Row`] with default optional fields.
pub(super) fn popup_row(
	label: impl Into<String>,
	on_click: impl Fn(&mut stencil_ui::Document) + 'static,
) -> PopupItem {
	PopupItem::Row {
		label:    label.into(),
		detail:   None,
		keys:     None,
		icon:     None,
		checked:  None,
		radio:    false,
		disabled: false,
		danger:   false,
		on_click: Rc::new(on_click),
	}
}

/// Runs `job` off the UI thread (inline on targets without threads) and
/// wakes `waker` when its answer is in the returned channel.
pub(crate) fn background<T: Send + 'static>(
	waker: &Wake,
	job: impl FnOnce() -> T + Send + 'static,
) -> Receiver<T> {
	let (tx, rx) = flume::bounded(1);
	let wake = waker.clone();
	let run = move || {
		let _ = tx.send(job());
		wake.wake();
	};
	#[cfg(native)]
	stencil_thread::pool(stencil_thread::Qos::Utility).spawn(run);
	#[cfg(not(native))]
	run();
	rx
}
