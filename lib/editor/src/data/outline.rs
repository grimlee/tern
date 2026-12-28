//! The outline: any structured data file as rows of keys and values,
//! edited in place.
//!
//! DOM: `.ed-dt` (the keyboard's home, an edit context for type-to-edit,
//! Copy and Paste) holding the filter bar `.ed-dt-find`, the broken-source
//! ribbon `.ed-dt-ribbon`, the state card `.ed-dt-card` (not a format the
//! outline reads, the first parse failing, loading), the scroller
//! `.ed-dt-scroll` with the rows (`.ed-dt-rows`, an engine virtual
//! container of pooled 26px `.ed-dt-row`s), the inline editor
//! `.ed-dt-edit` and its popover `.ed-dt-pop` (enum choices, schema
//! options), a host editor for long strings, and the foot line `.ed-dt-foot`
//! (the selection's schema description, an edit's error, else the keys).
//!
//! The rows come from [`model::flatten`]; every edit is a
//! [`ops::Step`] carried out by [`handlers`] through
//! [`crate::host::apply_edit`], so ⌘Z undoes it in any mode.

pub mod extends;
mod handlers;
pub mod model;
pub mod ops;
pub mod schema;

use std::{borrow::Cow, rc::Rc, sync::Arc};

use serde_json::Value as Json;
use stencil_data::{Format, NodeId, Seg, Tree, Value, schema::Type};
use stencil_i18n::tr;
use stencil_icons::{Icon, IconHandle};
use stencil_textbuf::{
	Rope,
	encoding::{EolCounts, Meta},
};
use stencil_thread::Wake;
use stencil_ui::{
	Document, EditContext, Items, NodeId as El, ScrollBlock, Tag, css::Property as P, ui,
};

pub use self::handlers::save_value;
use self::{
	extends::Extends,
	model::{Folds, Kind, ROW, Row, Rows, SegRef, step},
	schema::SchemaState,
};
use super::{KeyClaims, Net, Parsed, replace_children};
use crate::host::{EditorPolicy, with_state};

/// A structured string handed to the host's editor without a backing file.
pub struct ValueDraft {
	/// The localized title of the value editor.
	pub title:     Cow<'static, str>,
	/// The key path shown in the editor's location.
	pub path:      String,
	/// Decoded string contents, not source syntax.
	pub text:      Rope,
	/// The original string's line endings, used by Return.
	pub stored:    Meta,
	/// The initial caret's byte offset.
	pub caret:     usize,
	/// Why the value can be viewed but not changed.
	pub read_only: Option<String>,
}

/// The rows' inset from the scroller's sides (CSS px; the sheet's).
const INSET: f32 = 6.0;
/// A row's left padding before its first level (CSS px; the sheet's).
const PAD_LEFT: f32 = 8.0;
/// The chevron's box and the gap after it (CSS px; the sheet's).
const TWISTY: f32 = 20.0;
/// The widest outline string preview, in monospace characters.
const PREVIEW_COLS: usize = 48;
/// A short string chip takes less room than a scalar row.
const CHIP_PREVIEW_COLS: usize = 24;

/// What [`OutlineView::show`] shows besides the parse.
#[derive(Clone, Copy, Debug)]
pub struct Context<'a> {
	/// The file's path.
	pub path:      &'a str,
	/// What may be fetched.
	pub net:       &'a Net,
	/// Its format (`None`: not one the outline reads).
	pub format:    Option<Format>,
	/// Nothing may be edited (a read-only document, a binary file).
	pub read_only: bool,
	/// A parse of a newer version is out.
	pub pending:   bool,
}

/// Which state the outline is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
	/// Not mounted with anything yet.
	None,
	/// Not a format the outline reads.
	Quiet,
	/// Waiting for the first parse.
	Loading,
	/// The text does not parse and never did here.
	Failed,
	/// Rows.
	Rows,
}

/// What an inline edit changes; paths resolve against the tree the edit
/// commits on.
#[derive(Clone, Debug, PartialEq)]
enum Target {
	/// A scalar's value.
	Value(Vec<Seg>),
	/// A member's key (F2).
	Key(Vec<Seg>),
	/// A new member's key; then its value.
	NewKey {
		/// The map.
		parent: Vec<Seg>,
		/// Where.
		index:  usize,
		/// What its neighbours hold.
		like:   Like,
	},
	/// A new member's or item's value.
	NewValue {
		/// The container.
		parent: Vec<Seg>,
		/// Where.
		index:  usize,
		/// The member's key (maps).
		key:    Option<String>,
		/// What its neighbours hold.
		like:   Option<Value>,
	},
	/// A grid cell.
	Cell {
		/// The record.
		item:   Vec<Seg>,
		/// The column.
		column: usize,
	},
	/// A chip (`None`: a new one at the end).
	Chip {
		/// The list.
		list:  Vec<Seg>,
		/// Which chip.
		index: Option<usize>,
	},
	/// The comment above an entry.
	Comment(Vec<Seg>),
	/// An inherited option (writes an override).
	Inherited(usize),
	/// A schema property to add to a map (the popover lists them).
	AddOption(Vec<Seg>),
}

/// What a new entry's neighbours hold.
#[derive(Clone, Debug, PartialEq)]
enum Like {
	/// Scalars like this one (or nothing known).
	Scalar(Option<Value>),
	/// Maps.
	Map,
	/// Lists.
	List,
}

/// How an edit starts: directly in the row if it fits, or from the disclosure.
#[derive(Clone, Copy)]
enum EditStart<'a> {
	Entry(Option<&'a str>),
	Expand,
}

/// An edit in the row or in the host's expanded editor.
struct Editing {
	/// What it changes.
	target:   Target,
	/// The row it sits on.
	row:      usize,
	/// The value it replaces (type kept on commit).
	was:      Option<Value>,
	/// The types the schema allows.
	types:    Vec<Type>,
	/// The initial inline text, before filtering the picker.
	initial:  String,
	/// The string before an expanded edit, for a no-op save.
	expanded: Option<Rope>,
}

/// A popover row: an enum choice or a schema property.
#[derive(Clone, Debug)]
struct PopItem {
	/// What it reads.
	label:  String,
	/// A dim note after it (a property's description).
	detail: Option<String>,
	/// It is the value now (checked).
	on:     bool,
	/// What choosing it writes.
	value:  PopValue,
}

/// What a popover row writes.
#[derive(Clone, Debug)]
enum PopValue {
	/// The value itself.
	Json(Json),
	/// A new member with this key.
	Property(String),
}

/// A row dragged by its grip.
#[derive(Clone, Copy, Debug)]
struct Drag {
	/// The row.
	row:    usize,
	/// Where it would land (a row index and whether below its middle).
	target: Option<(usize, bool)>,
}

/// A mounted [`OutlineView`]: the `Copy` handle apps use to reach its
/// state on its `.ed-dt` root node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OutlineHandle {
	root: El,
}

impl OutlineHandle {
	/// Wraps an already-mounted `.ed-dt` root node as an [`OutlineHandle`].
	#[must_use]
	pub const fn from_root(root: El) -> Self {
		Self { root }
	}

	/// The `.ed-dt` root element.
	#[must_use]
	pub const fn root(self) -> El {
		self.root
	}

	/// The outline view, when mounted and not lent out.
	#[must_use]
	pub fn view(self, doc: &Document) -> Option<&OutlineView> {
		doc.state::<OutlineView>(self.root)
	}

	/// Calls `f` with the UI document and outline view.
	pub fn with<R>(
		self,
		doc: &mut Document,
		f: impl FnOnce(&mut Document, &mut OutlineView) -> R,
	) -> Option<R> {
		with_state(doc, self.root, f)
	}
}

/// A data file's outline (see the module docs).
pub struct OutlineView {
	root:       El,
	find:       El,
	find_in:    El,
	find_n:     El,
	find_x:     El,
	ribbon:     El,
	ribbon_t:   El,
	ribbon_s:   El,
	/// The rows show what was read before the error (no version parsed).
	partial:    bool,
	ribbon_go:  El,
	card:       El,
	card_t:     El,
	card_msg:   El,
	card_go:    El,
	scroll:     El,
	list:       El,
	edit:       El,
	edit_in:    El,
	edit_hint:  El,
	edit_err:   El,
	pop:        El,
	pop_list:   El,
	pop_desc:   El,
	pop_link:   El,
	drop:       El,
	foot_t:     El,
	foot_keys:  El,
	insert_tip: String,
	fix_hint:   String,
	/// Spare row elements.
	pool:       Vec<El>,
	/// Rows mounted now, with their elements.
	mounted:    Vec<(usize, El)>,
	state:      State,
	/// The parse the rows come from.
	shown:      Option<Parsed>,
	/// The current text's first syntax error (byte offset, line, message)
	/// while it does not parse.
	error:      Option<(usize, usize, String)>,
	format:     Option<Format>,
	read_only:  bool,
	path:       String,
	net:        Net,
	rows:       Rows,
	folds:      Folds,
	/// The filter, lower case.
	query:      String,
	sel:        Option<usize>,
	/// The selected row's key: the selection follows it through edits.
	sel_hash:   Option<u64>,
	editing:    Option<Editing>,
	/// An edit to start once the rows show the next version (⇥ after a
	/// commit, a new record's first cell).
	pending:    Option<Target>,
	pop_items:  Vec<PopItem>,
	/// The popover rows shown (indices into `pop_items`).
	pop_shown:  Vec<usize>,
	pop_sel:    Option<usize>,
	/// An edit's error, shown in the foot until the selection moves.
	status:     Option<String>,
	schema:     SchemaState,
	extends:    Extends,
	drag:       Option<Drag>,
	/// Where the inline editor starts (CSS px from the scroller's left).
	edit_x:     f32,
}

impl OutlineView {
	/// Mounts the outline under `parent`; `waker` wakes the window when
	/// schemas and base configs arrive.
	pub fn mount(doc: &mut Document, parent: El, waker: &Wake) -> OutlineHandle {
		let [
			mut find,
			mut find_in,
			mut find_n,
			mut find_x,
			mut ribbon,
			mut ribbon_b,
			mut ribbon_t,
			mut ribbon_s,
			mut ribbon_go,
			mut card,
			mut card_t,
			mut card_msg,
			mut card_go,
			mut scroll,
			mut list,
			mut edit,
			mut edit_in,
			mut edit_hint,
			mut edit_pk,
			mut edit_err,
			mut pop,
			mut pop_list,
			mut pop_desc,
			mut pop_link,
			mut drop,
			mut foot_t,
			mut foot_keys,
		] = [El::default(); 27];
		let root = ui!(retain doc, parent =>
			<div class="ed-dt" tabindex="0" role="tree" aria-label={tr!("data_outline.region")}>
				<div ref={&mut find} class="ed-dt-find" hidden>
					<input ref={&mut find_in} class="ed-dt-find-in" type="search" autocomplete="off"
						spellcheck="false" placeholder={tr!("data_outline.filter_placeholder")}
						aria-label={tr!("data_outline.filter_label")}/>
					<span ref={&mut find_n} class="ed-dt-find-n" aria-live="polite"/>
					<button ref={&mut find_x} class="ed-dt-find-x" type="button" aria-label={tr!("data_outline.filter_close")}/>
				</div>
				<div ref={&mut ribbon} class="ed-dt-ribbon" role="alert" hidden>
					<div ref={&mut ribbon_b} class="ed-dt-ribbon-b">
						<span ref={&mut ribbon_t} class="ed-dt-ribbon-t"/>
						<span ref={&mut ribbon_s} class="ed-dt-ribbon-s"/>
						<button ref={&mut ribbon_go} class="ed-dt-go" type="button"/>
					</div>
				</div>
				<div ref={&mut card} class="ed-dt-card" hidden>
					<span ref={&mut card_t} class="ed-dt-card-t"/>
					<span ref={&mut card_msg} class="ed-dt-card-m"/>
					<button ref={&mut card_go} class="btn sm ed-dt-card-go" type="button"/>
				</div>
				<div ref={&mut scroll} class="ed-dt-scroll">
					<div ref={&mut list} class="ed-dt-rows" role="group"/>
					<div ref={&mut edit} class="ed-dt-edit" hidden>
						<input ref={&mut edit_in} class="ed-dt-in" type="text" autocomplete="off" spellcheck="false"
							aria-label={tr!("data_outline.edit_label")}/>
						<span ref={&mut edit_hint} class="ed-dt-hint"/>
						<span ref={&mut edit_pk} class="ed-dt-pk"/>
						<span ref={&mut edit_err} class="ed-dt-err"/>
					</div>
					<div ref={&mut pop} class="ed-dt-pop" role="listbox" hidden>
						<div ref={&mut pop_list} class="ed-dt-pop-l"/>
						<div ref={&mut pop_desc} class="ed-dt-pop-d"/>
						<button ref={&mut pop_link} class="ed-dt-pop-a" type="button" hidden>
							{tr!("data_outline.reference")}
						</button>
					</div>
					<div ref={&mut drop} class="ed-dt-drop" hidden/>
				</div>
				<div class="ed-dt-foot">
					<span ref={&mut foot_t} class="ed-dt-foot-t" hidden/>
					<span ref={&mut foot_keys} class="ed-dt-keys"/>
				</div>
			</div>
		);
		let search = IconHandle::mount(Icon::Search, doc, find).root;
		doc.insert_before(find, search, Some(find_in));
		IconHandle::mount(Icon::X, doc, find_x);
		let warn = IconHandle::mount(Icon::Warn, doc, ribbon).root;
		doc.insert_before(ribbon, warn, Some(ribbon_b));
		IconHandle::mount(Icon::Chev, doc, edit_pk);
		IconHandle::mount(Icon::ArrowDiag, doc, pop_link);
		legend(doc, foot_keys);
		doc.set_edit_context(root, Some(EditContext { multiline: false, read_only: false }));
		handlers::wire(doc, &handlers::Nodes {
			root,
			list,
			find_in,
			find_x,
			edit_in,
			pop,
			pop_link,
			ribbon_go,
			card_go,
		});
		doc.set_items(list, Items {
			mount:   Box::new(move |doc, i| handlers::mount_row(doc, root, i)),
			unmount: Box::new(move |doc, i, el| handlers::unmount_row(doc, root, i, el)),
		});
		let keys = KeyClaims::get(doc, root).outline;
		let view = Self {
			root,
			insert_tip: insert_tip(keys),
			fix_hint: fix_hint(keys),
			find,
			find_in,
			find_n,
			find_x,
			ribbon,
			ribbon_t,
			ribbon_s,
			partial: false,
			ribbon_go,
			card,
			card_t,
			card_msg,
			card_go,
			scroll,
			list,
			edit,
			edit_in,
			edit_hint,
			edit_err,
			pop,
			pop_list,
			pop_desc,
			pop_link,
			drop,
			foot_t,
			foot_keys,
			pool: Vec::new(),
			mounted: Vec::new(),
			state: State::None,
			shown: None,
			error: None,
			format: None,
			read_only: false,
			path: String::new(),
			net: Net::default(),
			rows: Rows::default(),
			folds: Folds::default(),
			query: String::new(),
			sel: None,
			sel_hash: None,
			editing: None,
			pending: None,
			pop_items: Vec::new(),
			pop_shown: Vec::new(),
			pop_sel: None,
			status: None,
			schema: SchemaState::new(waker.clone()),
			extends: Extends::new(waker.clone()),
			drag: None,
			edit_x: 0.0,
		};
		doc.set_state(root, view);
		OutlineHandle { root }
	}

	/// The root element.
	pub const fn root(&self) -> El {
		self.root
	}

	/// Shows `current` (the newest parse; `None` while the first one is
	/// out), falling back to `good` (the last one without errors) while
	/// the text does not parse; cheap when nothing changed.
	pub fn show(
		&mut self,
		doc: &mut Document,
		current: Option<&Parsed>,
		good: Option<&Parsed>,
		cx: &Context<'_>,
	) {
		let moved = self.path != cx.path;
		if moved {
			self.dismiss_expanded(doc);
			cx.path.clone_into(&mut self.path);
			self.folds = Folds::default();
			self.sel = None;
			self.sel_hash = None;
		}
		if moved || self.format != cx.format {
			self.query.clear();
			doc.set_input_value(self.find_in, "");
			doc.set_text(self.find_n, "");
			let records = cx.format == Some(Format::Jsonl);
			let hint = tr!("data_outline.filter_placeholder");
			doc.set_attr(
				self.find_in,
				"placeholder",
				if records {
					format!("{hint} · .level=error · jq: .event")
				} else {
					hint.into_owned()
				},
			);
			doc.set_attr(self.find, "hidden", !records);
			doc.set_attr(self.find_x, "hidden", records);
			doc.set_attr(
				self.find_x,
				"aria-label",
				if records {
					tr!("field.clear")
				} else {
					tr!("data_outline.filter_close")
				},
			);
		}
		self.format = cx.format;
		let net_changed = self.net != *cx.net;
		self.net = cx.net.clone();
		let read_only = cx.read_only;
		if cx.format.is_none() {
			self.set_state(doc, State::Quiet);
			return;
		}
		let Some(current) = current else {
			if self.shown.is_none() {
				self.set_state(doc, State::Loading);
			}
			return;
		};
		let error = current.tree.errors.first().map(|e| {
			let at = e.span.start.min(current.text.len());
			let line = current
				.text
				.get(..at)
				.map_or(0, |s| s.matches('\n').count())
				+ 1;
			(at, line, e.message.clone())
		});
		// Broken text shows the last good tree, else what was read before
		// the error; the card only when nothing was.
		let source = match error {
			Some(_) => good.or_else(|| (!current.tree.root().children.is_empty()).then_some(current)),
			None => Some(current),
		};
		let partial = error.is_some() && good.is_none();
		let Some(source) = source else {
			self.error = error;
			self.shown = None;
			self.set_state(doc, State::Failed);
			return;
		};
		let same_tree = self
			.shown
			.as_ref()
			.is_some_and(|s| Arc::ptr_eq(&s.tree, &source.tree));
		if same_tree
			&& self.error == error
			&& self.read_only == read_only
			&& self.state == State::Rows
			&& !net_changed
		{
			return;
		}
		self.read_only = read_only;
		self.error = error;
		self.partial = partial;
		if !same_tree || net_changed {
			self.shown = Some(source.clone());
			if self.error.is_none() && !source.text.is_empty() {
				self
					.schema
					.update(&source.tree, &source.text, &self.path, &self.net);
				self.extends.update(&source.tree, &self.path);
			}
		}
		self.set_state(doc, State::Rows);
		self.ribbon(doc);
		self.relayout(doc);
		if let Some(target) = self.pending.take() {
			self.begin(doc, target, None);
		}
	}

	/// Switches the card, ribbon and rows for `state`.
	fn set_state(&mut self, doc: &mut Document, state: State) {
		let changed = self.state != state;
		self.state = state;
		let card = matches!(state, State::Quiet | State::Failed);
		doc.set_attr(self.card, "hidden", !card);
		doc.toggle_class(self.root, "quiet", state == State::Quiet);
		doc.toggle_class(self.root, "failed", state == State::Failed);
		doc.toggle_class(self.root, "loading", state == State::Loading);
		doc.toggle_class(self.scroll, "ed-off", card);
		if state != State::Rows {
			doc.set_attr(self.ribbon, "hidden", true);
			self.close_edit(doc);
		}
		match state {
			State::Quiet if changed => {
				doc.set_text(self.card_t, &tr!("data_outline.not_a_format"));
				doc.set_text(self.card_msg, &tr!("data_outline.not_a_format_hint"));
				doc.remove_class(self.card_msg, "mono");
				doc.set_attr(self.card_go, "hidden", true);
			},
			State::Failed => {
				let (line, msg) = self
					.error
					.as_ref()
					.map_or((1, String::new()), |(_, l, m)| (*l, m.clone()));
				doc.set_text(self.card_t, &tr!("data_outline.broken_card"));
				doc.set_text(
					self.card_msg,
					&tr!("data_outline.broken_title", line = line, message = msg),
				);
				doc.add_class(self.card_msg, "mono");
				doc.set_text(self.card_go, &tr!("data_outline.broken_go", line = line));
				doc.remove_attr(self.card_go, "hidden");
			},
			State::Loading if changed => {
				self.rows = Rows::default();
				self.skeleton(doc);
			},
			_ => {},
		}
	}

	/// Loading: a few skeleton rows.
	fn skeleton(&self, doc: &mut Document) {
		doc.set_uniform_items_css(self.list, stencil_ui::ItemSelection::Widget, 0, ROW);
		let sk = doc
			.children(self.scroll)
			.iter()
			.copied()
			.find(|&c| doc.has_class(c, "ed-dt-sk"));
		if sk.is_some() {
			return;
		}
		let r = doc.create(Tag::Div);
		doc.append(self.scroll, r);
		ui!(patch doc, r => <div class="ed-dt-sk" aria-label={tr!("data_outline.loading")}/>);
		for (i, w) in [38, 62, 54, 70, 46, 58, 40].into_iter().enumerate() {
			let row = doc.create(Tag::Div);
			doc.append(r, row);
			ui!(patch doc, row => <div class="ed-dt-skr"><span class="ed-dt-skb"/></div>);
			doc.style(row).var("--d", (i % 3).min(1 + i % 2));
			if let Some(&b) = doc.children(row).first() {
				doc.style(b).var("--w", w);
			}
		}
	}

	/// The broken-source ribbon and the rows' read-only look.
	fn ribbon(&self, doc: &mut Document) {
		let broken = self.error.is_some();
		doc.set_attr(self.ribbon, "hidden", !broken);
		doc.toggle_class(self.root, "broken", broken);
		doc.toggle_class(self.root, "ro", self.read_only || broken);
		if let Some(sk) = doc
			.children(self.scroll)
			.iter()
			.copied()
			.find(|&c| doc.has_class(c, "ed-dt-sk"))
		{
			doc.remove(sk);
		}
		let kept = if self.partial {
			tr!("data_outline.broken_partial")
		} else {
			tr!("data_outline.broken_kept")
		};
		doc.set_text(self.ribbon_s, &kept);
		if let Some((_, line, msg)) = &self.error {
			doc.set_text(
				self.ribbon_t,
				&tr!("data_outline.broken_title", line = *line, message = msg.as_str()),
			);
			doc.set_text(self.ribbon_go, &tr!("data_outline.broken_go", line = *line));
		}
	}

	/// Flattens the shown tree again and refills the mounted rows,
	/// keeping the selection on its key.
	fn relayout(&mut self, doc: &mut Document) {
		let Some(shown) = &self.shown else {
			return;
		};
		let _span = tracing::debug_span!("outline_rows", nodes = shown.tree.len()).entered();
		let tree = Arc::clone(&shown.tree);
		let text = (!shown.text.is_empty()).then(|| Arc::clone(&shown.text));
		let inherited_at = step(model::ROOT_HASH, SegRef::Key("compilerOptions"));
		let extras = model::Extras {
			options:   self
				.schema
				.checked()
				.map(|c| &c.options)
				.filter(|_| !self.read_only),
			inherited: (!self.extends.keys().is_empty()).then(|| (inherited_at, self.extends.keys())),
		};
		self.rows = model::flatten(&tree, text.as_deref(), &self.folds, &self.query, extras);
		doc.style(self.list).var("--vx", self.rows.values);
		if tree.format == Format::Jsonl {
			doc.style(self.list)
				.var("--record-vx", record_value_x(&tree));
		}
		let n = self.rows.rows.len();
		self.sel = self
			.sel_hash
			.and_then(|h| self.rows.rows.iter().position(|r| r.hash == h))
			.or_else(|| self.sel.map(|s| s.min(n.saturating_sub(1))))
			.or_else(|| self.rows.rows.iter().position(model::selectable))
			.filter(|&s| s < n);
		self.sel = self.sel.map(|s| self.selectable_near(s));
		self.sel_hash = self.sel.map(|s| self.rows.rows[s].hash);
		doc.set_uniform_items_css(self.list, stencil_ui::ItemSelection::Widget, n, ROW);
		let mounted = std::mem::take(&mut self.mounted);
		for &(i, el) in &mounted {
			if i < n {
				self.fill(doc, el, i);
			}
		}
		self.mounted = mounted;
		let invalid = self.rows.error.is_some();
		doc.set_attr(self.find_in, "aria-invalid", if invalid { "true" } else { "false" });
		doc.toggle_class(self.find_n, "invalid", invalid);
		if let Some(error) = self.rows.error.take() {
			doc.set_text(self.find_n, &error);
			doc.set_attr(self.find_n, "title", error);
		} else if !self.query.is_empty() {
			doc.set_text(self.find_n, &tr!("data_outline.filter_count", count = self.rows.hits));
		} else if tree.format == Format::Jsonl {
			doc.set_text(self.find_n, &tr!("data_outline.items", count = tree.root().children.len()));
		}
		if !invalid {
			doc.remove_attr(self.find_n, "title");
		}
		doc.set_attr(self.find_x, "hidden", tree.format == Format::Jsonl && self.query.is_empty());
		self.foot(doc);
	}

	/// The nearest selectable row at or after `i` (else before it).
	fn selectable_near(&self, i: usize) -> usize {
		let rows = &self.rows.rows;
		(i..rows.len())
			.find(|&k| model::selectable(&rows[k]))
			.or_else(|| (0..i).rev().find(|&k| model::selectable(&rows[k])))
			.unwrap_or(i)
	}

	/// A row element: a pooled one or a new one, filled with row `i`.
	fn row_el(&mut self, doc: &mut Document, i: usize) -> El {
		let el = self
			.pool
			.pop()
			.unwrap_or_else(|| new_row(doc, &self.insert_tip));
		self.mounted.push((i, el));
		self.fill(doc, el, i);
		el
	}

	/// Takes row `i`'s element back into the pool.
	fn release(&mut self, i: usize, el: El) {
		self.mounted.retain(|&(k, e)| !(k == i && e == el));
		self.pool.push(el);
	}

	/// The shown tree and its text (`None` for binary files).
	fn tree(&self) -> Option<(&Tree, Option<&str>)> {
		let s = self.shown.as_ref()?;
		Some((&s.tree, (!s.text.is_empty()).then_some(&*s.text)))
	}

	/// The marker comments show with.
	fn marker(&self) -> &'static str {
		self.format.and_then(Format::comment).unwrap_or("//")
	}

	/// Fills row element `el` with row `i`.
	fn fill(&self, doc: &mut Document, el: El, i: usize) {
		let Some(&row) = self.rows.rows.get(i) else {
			doc.set_attr(el, "hidden", true);
			return;
		};
		let Some((tree, text)) = self.tree() else {
			return;
		};
		doc.remove_attr(el, "hidden");
		let part = |doc: &Document, class: &str| {
			doc.children(el)
				.iter()
				.copied()
				.find(|&c| doc.has_class(c, class))
				.unwrap_or(el)
		};
		let [tw, k, v, x] =
			[part(doc, "ed-dt-tw"), part(doc, "ed-dt-k"), part(doc, "ed-dt-v"), part(doc, "ed-dt-x")];
		doc.style(el).var("--d", usize::from(row.depth));
		if let Kind::GridHead { list } | Kind::GridRow { list, .. } | Kind::GridAdd { list } =
			row.kind
			&& let Some(grid) = self.rows.grids.get(&list)
		{
			doc.style(el).var("--gw", grid.widths.iter().sum::<f32>());
		}
		doc.set_attr(el, "data-row", i as f64);
		let mut class = String::from("ed-dt-row");
		let on = self.sel == Some(i);
		if on {
			class.push_str(" on");
		}
		if row.hit {
			class.push_str(" dt-hit");
		}
		replace_children(doc, k, |_, _| {});
		replace_children(doc, v, |_, _| {});
		replace_children(doc, x, |_, _| {});
		match row.kind {
			Kind::Comment { node, line } => {
				class.push_str(" dt-c");
				let text = tree
					.node(node)
					.comments
					.before
					.get(line as usize)
					.map_or("", |c| c.text.as_str());
				doc.set_text(k, &format!("{} {text}", self.marker()));
			},
			Kind::Entry { node } => {
				self.fill_entry(doc, &mut class, row, [tw, k, v, x], tree, text, node);
			},
			Kind::GridHead { list } => {
				class.push_str(" dt-g dt-gh");
				if let Some(grid) = self.rows.grids.get(&list) {
					for (name, &w) in grid.columns.iter().zip(&grid.widths) {
						let c = span(doc, v, "gc");
						doc.style(c).set(P::Width, w);
						doc.set_text(c, name);
					}
				}
			},
			Kind::GridRow { list, item } => {
				class.push_str(" dt-g dt-gr");
				if let Some(grid) = self.rows.grids.get(&list) {
					for (col, (name, &w)) in grid.columns.iter().zip(&grid.widths).enumerate() {
						let c = span(doc, v, "gc");
						doc.style(c).set(P::Width, w);
						doc.set_attr(c, "data-act", "cell");
						doc.set_attr(c, "data-n", col as f64);
						if let Some(cell) = tree.child(item, name) {
							if let Value::Bool(b) = tree.node(cell).value {
								let cb = span(doc, c, if b { "cb on" } else { "cb" });
								doc.set_attr(cb, "data-act", "cell");
								doc.set_attr(cb, "data-n", col as f64);
								doc.set_attr(cb, "role", "checkbox");
								doc.set_attr(cb, "aria-checked", if b { "true" } else { "false" });
								if b {
									IconHandle::mount(Icon::Check, doc, cb);
								}
							} else if let Value::Str(value) = &tree.node(cell).value {
								string_preview(doc, c, value, "", model::GRID_PREVIEW_COLS, col);
							} else {
								let s = span(doc, c, value_class(&tree.node(cell).value));
								doc.set_text(s, &model::literal(tree, text, cell));
							}
						}
					}
				}
			},
			Kind::GridAdd { .. } => {
				class.push_str(" dt-g dt-ga");
				let b = span(doc, v, "gadd");
				doc.set_attr(b, "data-act", "new-row");
				IconHandle::mount(Icon::Plus, doc, b);
				let t = span(doc, b, "");
				doc.set_text(t, &tr!("data_outline.new_row"));
			},
			Kind::AddOption { count, .. } => {
				class.push_str(" dt-opt");
				let b = span(doc, k, "addopt");
				IconHandle::mount(Icon::Plus, doc, b);
				let t = span(doc, b, "");
				doc.set_text(t, &tr!("data_outline.add_option"));
				let m = span(doc, v, "more");
				doc.set_text(m, &tr!("data_outline.add_option_more", count = count));
			},
			Kind::Inherited { index } => {
				class.push_str(" dt-inh dt-note");
				if let Some(o) = self.extends.get(index as usize) {
					doc.set_text(k, &o.key);
					if let Value::Str(value) = &o.value {
						string_preview(doc, v, value, "", model::GRID_PREVIEW_COLS, 0);
					} else {
						let s = span(doc, v, value_class(&o.value));
						doc.set_text(s, &o.literal);
					}
					let a = span(doc, x, "base");
					doc.set_attr(a, "data-act", "base");
					let name = o.from.file_name().and_then(|n| n.to_str()).unwrap_or("");
					doc.set_attr(a, "title", tr!("data_outline.inherited_from", name = name));
					IconHandle::mount(Icon::Link, doc, a);
					let t = span(doc, a, "");
					doc.set_text(t, name);
				}
			},
		}
		doc.set_attr(el, "aria-selected", if on { "true" } else { "false" });
		for c in ROW_STATES {
			doc.toggle_class(el, c, class.split(' ').any(|t| t == c));
		}
		if doc.has_class(el, "dt-ctr") {
			let expanded = !doc.has_class(el, "dt-shut");
			doc.set_attr(el, "aria-expanded", if expanded { "true" } else { "false" });
		} else {
			doc.remove_attr(el, "aria-expanded");
		}
	}

	/// Fills an entry row: chevron, key, value, note.
	#[expect(clippy::too_many_arguments, reason = "the row's parts and what fills them")]
	fn fill_entry(
		&self,
		doc: &mut Document,
		class: &mut String,
		row: Row,
		[tw, k, v, x]: [El; 4],
		tree: &Tree,
		text: Option<&str>,
		id: NodeId,
	) {
		let node = tree.node(id);
		let shape = node.value.is_container().then(|| model::shape(tree, id));
		let foldable =
			matches!(shape, Some(model::Shape::Map | model::Shape::List | model::Shape::Grid(_)));
		let open =
			foldable && (self.unfold_matches() || self.folds.open(row.hash, row.depth as usize, tree));
		let record = tree.format == Format::Jsonl && node.parent == Some(NodeId::ROOT);
		if record {
			class.push_str(" dt-record");
		}
		if foldable {
			class.push_str(if open { " dt-ctr" } else { " dt-ctr dt-shut" });
		}
		doc.toggle_class(tw, "none", !foldable);
		// The key: a member's name, an item's index.
		let projected = row.hit && !record && tree.format == Format::Jsonl;
		let key: Cow<'_, str> = match node.name() {
			_ if projected => model::dotted(&tree.path(id)).into(),
			Some(name) => name.into(),
			None if id == NodeId::ROOT => "".into(),
			None => {
				let parent = node.parent.unwrap_or(NodeId::ROOT);
				let i = tree.child_index(parent, id).unwrap_or(0);
				class.push_str(" dt-idx");
				i.to_string().into()
			},
		};
		let q = if row.hit
			&& (tree.format != Format::Jsonl
				|| (model::jq_program(&self.query).is_none()
					&& model::field_filter(&self.query).is_none()))
		{
			&*self.query
		} else {
			""
		};
		marked(doc, k, &key, q);
		if key.len() <= 96 && !key.contains(['\n', '\r']) {
			doc.set_attr(k, "title", key.into_owned());
		} else {
			doc.remove_attr(k, "title");
		}
		let mut key_fix = None;
		let mut value_bad = None;
		for p in self.schema.problems(row.hash) {
			if p.key {
				class.push_str(" dt-kbad");
				if let Some(stencil_data::schema::Fix::Rename(to)) = &p.fix {
					key_fix = Some(to.clone());
				}
			} else if value_bad.is_none() {
				value_bad = Some(p.severity);
			}
		}
		match value_bad {
			Some(stencil_data::schema::Severity::Error) => class.push_str(" dt-vbad"),
			Some(stencil_data::schema::Severity::Warning) => class.push_str(" dt-vwarn"),
			None => {},
		}
		match shape {
			None => self.scalar(doc, v, tree, text, id, q),
			Some(_) if record && let Some(src) = text => {
				record_preview(doc, v, tree, src, id, q);
			},
			Some(model::Shape::Chips) => {
				for (n, &c) in node.children.iter().enumerate() {
					let chip = span(doc, v, "chip");
					doc.set_attr(chip, "data-act", "chip");
					doc.set_attr(chip, "data-n", n as f64);
					if let Value::Str(value) = &tree.node(c).value {
						string_preview(doc, chip, value, q, CHIP_PREVIEW_COLS, n);
					} else {
						marked(doc, chip, &model::literal(tree, text, c), q);
					}
				}
				if !self.read_only && self.error.is_none() {
					let add = span(doc, v, "chip add");
					doc.set_attr(add, "data-act", "add-chip");
					doc.set_attr(add, "title", tr!("data_outline.add_item"));
					IconHandle::mount(Icon::Plus, doc, add);
				}
			},
			Some(model::Shape::Grid(_)) if open => {
				let c = span(doc, v, "dtc");
				doc.set_text(c, &tr!("data_outline.items", count = node.children.len()));
			},
			Some(_) if !open => {
				let p = span(doc, v, "pv");
				doc.set_text(p, &model::preview(tree, id));
			},
			Some(_) => {},
		}
		if key_fix.is_some() || node.comments.after.is_some() {
			class.push_str(" dt-note");
		}
		if let Some(to) = key_fix {
			let chip = span(doc, x, "fix");
			doc.set_attr(chip, "data-act", "fix");
			let t = tr!("data_outline.did_you_mean", name = "\u{1}");
			let (a, b) = t.split_once('\u{1}').unwrap_or((t.as_str(), ""));
			let s = span(doc, chip, "");
			doc.set_text(s, a);
			let code = span(doc, chip, "code");
			doc.set_text(code, &to);
			let s = span(doc, chip, "");
			doc.set_text(s, b);
			if !self.read_only && self.error.is_none() {
				let hint = span(doc, x, "fixk");
				doc.set_text(hint, &self.fix_hint);
			}
		} else if let Some(after) = &node.comments.after {
			let c = span(doc, x, "ac");
			doc.set_text(c, &format!("{} {}", self.marker(), after.text));
		}
	}

	/// A scalar's value: typed by look.
	fn scalar(
		&self,
		doc: &mut Document,
		v: El,
		tree: &Tree,
		text: Option<&str>,
		id: NodeId,
		q: &str,
	) {
		let node = tree.node(id);
		match &node.value {
			Value::Bool(b) => {
				let sw = span(doc, v, if *b { "sw on" } else { "sw" });
				doc.set_attr(sw, "data-act", "switch");
				doc.set_attr(sw, "role", "switch");
				doc.set_attr(sw, "aria-checked", if *b { "true" } else { "false" });
				span(doc, sw, "knob");
				let l = span(doc, v, "b");
				doc.set_text(l, &model::literal(tree, text, id));
			},
			Value::Str(s) if s.is_empty() => {
				let e = span(doc, v, "s empty");
				doc.set_text(e, "\"\"");
			},
			Value::Str(s) if self.is_extends(tree, id) => {
				let a = span(doc, v, "lnk");
				doc.set_attr(a, "data-act", "extends");
				let t = span(doc, a, "");
				doc.set_text(t, s);
				IconHandle::mount(Icon::ArrowDiag, doc, a);
			},
			Value::Bytes(b) => {
				let tag = span(doc, v, "tag");
				doc.set_text(tag, &tr!("data_outline.bytes", count = b.len()));
				let h = span(doc, v, "o");
				doc.set_text(h, &model::literal(tree, text, id));
			},
			Value::Other { tag, text: t } => {
				let chip = span(doc, v, "tag");
				doc.set_text(chip, tag);
				let o = span(doc, v, "o");
				marked(doc, o, t, q);
			},
			Value::Str(value) => string_preview(doc, v, value, q, PREVIEW_COLS, 0),
			value => {
				let s = span(doc, v, value_class(value));
				marked(doc, s, first_line(&model::literal(tree, text, id)), q);
			},
		}
	}

	/// Whether `id` is a TypeScript config's `extends` entry (a link).
	fn is_extends(&self, tree: &Tree, id: NodeId) -> bool {
		if !Extends::applies(&self.path) {
			return false;
		}
		let node = tree.node(id);
		match node.parent {
			Some(NodeId::ROOT) => node.name() == Some("extends"),
			Some(p) => {
				tree.node(p).name() == Some("extends") && tree.node(p).parent == Some(NodeId::ROOT)
			},
			None => false,
		}
	}

	/// Moves the selection to row `i` (marking the mounted rows), scrolling
	/// it into view when `reveal`.
	fn select(&mut self, doc: &mut Document, i: Option<usize>, reveal: bool) {
		let i = i.filter(|&i| i < self.rows.rows.len());
		if self.sel != i {
			for &(k, el) in &self.mounted {
				if Some(k) == self.sel || Some(k) == i {
					doc.toggle_class(el, "on", Some(k) == i);
					doc.set_attr(el, "aria-selected", if Some(k) == i { "true" } else { "false" });
				}
			}
			self.sel = i;
			self.sel_hash = i.map(|i| self.rows.rows[i].hash);
			self.status = None;
		}
		if reveal && let Some(i) = i {
			doc.reveal_item(self.list, i, ScrollBlock::Nearest);
		}
		self.foot(doc);
	}

	/// The insert button survives recycling, unlike a row's fix hint.
	pub(crate) fn refresh_keys(&mut self, doc: &mut Document) {
		replace_children(doc, self.foot_keys, legend);
		let keys = KeyClaims::get(doc, self.root).outline;
		let tip = insert_tip(keys);
		if self.insert_tip != tip {
			self.insert_tip = tip;
			for &row in self.mounted.iter().map(|(_, el)| el).chain(&self.pool) {
				for button in doc.query_all_in(row, "[data-act=ins]").unwrap() {
					doc.patch_attr(button, "title", self.insert_tip.as_str());
				}
			}
		}
		let hint = fix_hint(keys);
		if self.fix_hint != hint {
			self.fix_hint = hint;
			for el in doc.query_all_in(self.list, ".fixk").unwrap() {
				doc.set_text(el, &self.fix_hint);
			}
		}
	}

	/// The foot line: an edit's error, the selection's problem or schema
	/// description, else the keys.
	fn foot(&self, doc: &mut Document) {
		let (text, tone) = if let Some(status) = &self.status {
			(Some(status.clone()), "err")
		} else if self.error.is_some() {
			(Some(tr!("data_outline.read_only_broken").into_owned()), "")
		} else if let Some(row) = self.sel.and_then(|s| self.rows.rows.get(s)).copied() {
			let problem = self
				.schema
				.problems(row.hash)
				.find(|p| !p.key || p.fix.is_none());
			match problem {
				Some(p) => (
					Some(p.message.clone()),
					if p.severity == stencil_data::schema::Severity::Error {
						"err"
					} else {
						"warn"
					},
				),
				None => (self.description(&row), ""),
			}
		} else {
			(None, "")
		};
		let text = text.or_else(|| {
			self
				.read_only
				.then(|| match self.format.filter(|f| f.is_binary()) {
					Some(f) => tr!("data_outline.read_only_format", format = f.name()),
					None => tr!("data_outline.read_only").into_owned(),
				})
		});
		doc.set_attr(self.foot_t, "hidden", text.is_none());
		doc.set_attr(self.foot_keys, "hidden", text.is_some() || self.read_only);
		doc.toggle_class(self.foot_t, "err", tone == "err");
		doc.toggle_class(self.foot_t, "warn", tone == "warn");
		if let Some(text) = text {
			doc.set_text(self.foot_t, &text);
		}
	}

	/// The schema's description of `row`'s value.
	fn description(&self, row: &Row) -> Option<String> {
		if !self.schema.active() {
			return None;
		}
		let path = self.row_path(row)?;
		self
			.schema
			.describe(&path)
			.and_then(|i| i.description.or(i.title))
	}

	/// The path of the value `row` stands for.
	fn row_path(&self, row: &Row) -> Option<Vec<Seg>> {
		let (tree, _) = self.tree()?;
		match row.kind {
			Kind::Inherited { index } => {
				let o = self.extends.get(index as usize)?;
				Some(vec![Seg::key("compilerOptions"), Seg::key(o.key.clone())])
			},
			_ => Some(tree.path(model::node_of(row)?)),
		}
	}

	/// Applies finished background work; true when anything changed.
	pub fn refresh(&mut self, doc: &mut Document) -> bool {
		let schema = self.schema.poll();
		let extends = self.extends.poll();
		if (schema || extends) && self.state == State::Rows {
			self.relayout(doc);
		}
		schema || extends
	}

	/// Whether no background work is out.
	pub const fn settled(&self) -> bool {
		self.schema.settled() && self.extends.settled()
	}

	/// Gives the outline the keyboard.
	pub fn focus(&self, doc: &mut Document) {
		doc.focus(if self.editing.as_ref().is_some_and(|e| e.expanded.is_none()) {
			self.edit_in
		} else {
			self.root
		});
	}

	/// Whether the host's expanded editor still owns this value edit.
	pub fn has_expanded(&self) -> bool {
		self.editing.as_ref().is_some_and(|e| e.expanded.is_some())
	}

	/// The selection's key path (`server`, `port`; list items `[i]`).
	pub fn crumbs(&self) -> Vec<String> {
		self
			.sel
			.and_then(|s| self.rows.rows.get(s))
			.and_then(|r| self.row_path(r))
			.map_or_default(|p| p.iter().map(super::crumb).collect())
	}

	/// The selection's byte offset in the text (the error's while the text
	/// does not parse).
	pub fn offset(&self) -> Option<usize> {
		if let Some((at, ..)) = &self.error {
			return Some(*at);
		}
		let (tree, _) = self.tree()?;
		let row = self.rows.rows.get(self.sel?)?;
		let id = match row.kind {
			Kind::Inherited { .. } => tree.child(NodeId::ROOT, "compilerOptions")?,
			_ => model::node_of(row)?,
		};
		let node = tree.node(id);
		Some(
			node
				.key
				.as_ref()
				.filter(|k| !k.span.is_empty())
				.map_or(node.span.start, |k| k.span.start),
		)
	}

	/// Selects and scrolls to the entry at byte `offset`.
	pub fn reveal(&mut self, doc: &mut Document, offset: usize) {
		let Some((tree, _)) = self.tree() else {
			return;
		};
		let path = tree.path(tree.at(offset));
		self.reveal_path(doc, &path);
	}

	/// Selects and scrolls to the entry at `path`, unfolding its
	/// containers.
	pub fn reveal_path(&mut self, doc: &mut Document, path: &[Seg]) {
		let Some(shown) = &self.shown else {
			return;
		};
		let tree = &shown.tree;
		let mut at = path.len();
		while at > 0 && tree.find(&path[..at]).is_none() {
			at -= 1;
		}
		let path = &path[..at];
		let mut hash = model::ROOT_HASH;
		for (depth, seg) in path.iter().enumerate().take(path.len().saturating_sub(1)) {
			hash = step(hash, seg.into());
			self.folds.set(hash, depth, tree, true);
		}
		self.sel_hash = Some(model::path_hash(path));
		self.relayout(doc);
		let sel = self.sel;
		self.select(doc, sel, true);
	}

	/// Tree search reveals matching descendants; a record filter leaves
	/// disclosure alone.
	fn unfold_matches(&self) -> bool {
		!self.query.is_empty() && self.format != Some(Format::Jsonl)
	}

	/// Opens the filter (⌘F).
	pub fn open_find(&mut self, doc: &mut Document) {
		doc.remove_attr(self.find, "hidden");
		doc.add_class(self.root, "finding");
		doc.focus(self.find_in);
		doc.select_input(self.find_in);
	}

	/// The schema's toolbar chip: its label and the problem count.
	pub fn schema_chip(&self) -> Option<(String, usize)> {
		self.schema.chip()
	}

	/// Discards a draft when the outline is replaced or hidden.
	pub fn dismiss_expanded(&mut self, doc: &mut Document) {
		if self.has_expanded() {
			self.close_edit(doc);
		}
	}

	/// Hides the editor and its popover.
	fn close_edit(&mut self, doc: &mut Document) {
		self.editing = None;
		doc.set_attr(self.edit, "hidden", true);
		doc.remove_class(self.root, "editing");
		self.close_pop(doc);
	}

	/// Hides the popover.
	fn close_pop(&mut self, doc: &mut Document) {
		self.pop_items.clear();
		self.pop_shown.clear();
		self.pop_sel = None;
		doc.set_attr(self.pop, "hidden", true);
	}

	/// Starts editing `target` (`typed`: what type-to-edit typed, replacing the
	/// value).
	fn begin(&mut self, doc: &mut Document, target: Target, typed: Option<&str>) {
		self.edit_target(doc, target, EditStart::Entry(typed));
	}

	/// Opens a string from its preview, even if the file is read-only.
	fn edit_target(&mut self, doc: &mut Document, target: Target, start: EditStart<'_>) {
		let view = matches!(start, EditStart::Expand);
		let editable = !self.read_only && self.error.is_none();
		if (!editable && !view) || self.has_expanded() {
			return;
		}
		let Some((tree, text)) = self.tree() else {
			return;
		};
		let node_at = |p: &[Seg]| tree.find(p);
		// The row the editor sits on, the text it starts with, what it
		// replaces, and the column it starts at (CSS px).
		let key_x = |depth: u16| INSET + PAD_LEFT + f32::from(depth) * model::INDENT + TWISTY;
		let value_x = INSET + self.rows.values;
		let (row, initial, was, x, path_for_schema): (
			usize,
			String,
			Option<&Value>,
			f32,
			Option<Vec<Seg>>,
		) = match &target {
			Target::Value(p) => {
				let Some(id) = node_at(p) else { return };
				let Some(r) = model::row_of(&self.rows.rows, id) else {
					return;
				};
				(
					r,
					model::edit_text(tree, text, id),
					Some(&tree.node(id).value),
					if tree.format == Format::Jsonl && p.len() == 1 {
						INSET + record_value_x(tree)
					} else {
						value_x
					},
					Some(p.clone()),
				)
			},
			Target::Key(p) => {
				let Some(id) = node_at(p) else { return };
				let Some(r) = model::row_of(&self.rows.rows, id) else {
					return;
				};
				let name = tree.node(id).name().unwrap_or("").to_owned();
				(r, name, None, key_x(self.rows.rows[r].depth), None)
			},
			Target::NewKey { parent, index, .. } | Target::NewValue { parent, index, .. } => {
				let Some(pid) = node_at(parent) else { return };
				let kids = &tree.node(pid).children;
				let anchor = if *index > 0 {
					kids.get(index - 1).copied()
				} else {
					None
				};
				let r = anchor
					.and_then(|a| self.row_after(tree, a))
					.or_else(|| model::row_of(&self.rows.rows, pid))
					.unwrap_or(0);
				let depth = self.rows.rows.get(r).map_or(0, |row| row.depth);
				let x = if matches!(target, Target::NewKey { .. }) {
					key_x(depth)
				} else {
					value_x
				};
				let like = match &target {
					Target::NewValue { like, .. } => like.as_ref(),
					_ => None,
				};
				let mut sp = parent.clone();
				if let Target::NewValue { key: Some(k), .. } = &target {
					sp.push(Seg::key(k.clone()));
				}
				(r, String::new(), like, x, matches!(target, Target::NewValue { .. }).then_some(sp))
			},
			Target::Cell { item, column } => {
				let Some(id) = node_at(item) else { return };
				let Some(r) = model::row_of(&self.rows.rows, id) else {
					return;
				};
				let Some(Kind::GridRow { list, .. }) = self.rows.rows.get(r).map(|r| r.kind) else {
					return;
				};
				let Some(grid) = self.rows.grids.get(&list) else {
					return;
				};
				let x = key_x(self.rows.rows[r].depth) + grid.widths[..*column].iter().sum::<f32>();
				let cell = grid.columns.get(*column).and_then(|c| tree.child(id, c));
				let mut p = item.clone();
				p.push(Seg::key(grid.columns.get(*column).cloned().unwrap_or_default()));
				(
					r,
					cell.map_or_default(|c| model::edit_text(tree, text, c)),
					cell.map(|c| &tree.node(c).value),
					x,
					Some(p),
				)
			},
			Target::Chip { list, index } => {
				let Some(id) = node_at(list) else { return };
				let Some(r) = model::row_of(&self.rows.rows, id) else {
					return;
				};
				let chip = index.and_then(|n| tree.node(id).children.get(n).copied());
				let like = chip.or_else(|| tree.node(id).children.first().copied());
				(
					r,
					chip.map_or_default(|c| model::edit_text(tree, text, c)),
					like.map(|c| &tree.node(c).value),
					value_x,
					None,
				)
			},
			Target::Comment(p) => {
				let Some(id) = node_at(p) else { return };
				let Some(r) = model::row_of(&self.rows.rows, id) else {
					return;
				};
				let lines: Vec<&str> = tree
					.node(id)
					.comments
					.before
					.iter()
					.map(|c| c.text.as_str())
					.collect();
				(r, lines.join(" "), None, value_x, None)
			},
			Target::Inherited(k) => {
				let Some(r) = self
					.rows
					.rows
					.iter()
					.position(|row| row.kind == Kind::Inherited { index: *k as u32 })
				else {
					return;
				};
				let Some(o) = self.extends.get(*k) else {
					return;
				};
				let initial = match &o.value {
					Value::Str(s) => s.clone(),
					_ => o.literal.clone(),
				};
				(
					r,
					initial,
					Some(&o.value),
					value_x,
					Some(vec![Seg::key("compilerOptions"), Seg::key(o.key.clone())]),
				)
			},
			Target::AddOption(p) => {
				let Some(id) = node_at(p) else { return };
				let Some(r) = self
					.rows
					.rows
					.iter()
					.position(|row| matches!(row.kind, Kind::AddOption { map, .. } if map == id))
				else {
					return;
				};
				(r, String::new(), None, key_x(self.rows.rows[r].depth), None)
			},
		};
		let typed = match start {
			EditStart::Entry(typed) => typed,
			EditStart::Expand => None,
		};
		let cols = match &target {
			Target::Cell { .. } | Target::Inherited(_) => model::GRID_PREVIEW_COLS,
			Target::Chip { .. } => CHIP_PREVIEW_COLS,
			_ => PREVIEW_COLS,
		};
		let expand = |s: &str| model::preview_span(s, cols).0 < s.len() || s.contains(['\n', '\r']);
		if matches!(was, Some(Value::Str(_)))
			&& (view || expand(&initial) || typed.is_some_and(expand))
		{
			let path = path_for_schema.unwrap_or_else(|| match &target {
				Target::Chip { list, index } => {
					let mut path = list.clone();
					if let Some(n) = index {
						path.push(Seg::Index(*n));
					}
					path
				},
				_ => Vec::new(),
			});
			self.begin_expanded(doc, target, row, initial, typed, model::dotted(&path));
			return;
		}
		if view {
			return;
		}
		let was = was.cloned();
		let info = path_for_schema
			.as_deref()
			.and_then(|p| self.schema.describe(p));
		let types = info.as_ref().map_or_default(|i| i.types.clone());
		let hint = match &target {
			Target::Key(_) | Target::NewKey { .. } | Target::AddOption(_) => {
				tr!("data_outline.hint_key")
			},
			Target::Comment(_) => tr!("data_outline.hint_comment"),
			_ => hint_label(model::hint(was.as_ref(), &types)),
		};
		// The popover: enum choices, or the schema's unset properties.
		let mut items = Vec::new();
		if let Some(info) = &info {
			let current = match (&target, &was) {
				(Target::Value(p), _) => tree.find(p).map(|id| tree.to_json(id)),
				_ => None,
			};
			for c in &info.choices {
				let label = match c {
					Json::String(s) => s.clone(),
					other => other.to_string(),
				};
				items.push(PopItem {
					label,
					detail: None,
					on: current.as_ref() == Some(c),
					value: PopValue::Json(c.clone()),
				});
			}
		}
		if let Target::AddOption(p) = &target
			&& let Some(id) = node_at(p)
			&& let Some(info) = self.schema.describe(p)
		{
			for prop in info.properties {
				if tree.child(id, &prop.name).is_none() {
					let detail = prop
						.description
						.as_deref()
						.map(|d| first_sentence(d).to_owned());
					items.push(PopItem {
						label: prop.name.clone(),
						detail,
						on: false,
						value: PopValue::Property(prop.name),
					});
				}
			}
		}
		let initial = typed.map_or(initial, str::to_owned);
		self.editing =
			Some(Editing { target, row, was, types, initial: initial.clone(), expanded: None });
		self.edit_x = x;
		doc.style(self.edit).var("--i", row);
		doc.style(self.edit).var("--x", x);
		doc.remove_attr(self.edit, "hidden");
		doc.add_class(self.root, "editing");
		doc.toggle_class(
			self.edit,
			"pick",
			!items.is_empty()
				&& matches!(self.editing.as_ref().map(|e| &e.target), Some(Target::Value(_))),
		);
		doc.set_text(self.edit_hint, &hint);
		doc.set_text(self.edit_err, "");
		doc.remove_class(self.edit, "bad");
		doc.set_input_value(self.edit_in, &initial);
		let placeholder = match self.editing.as_ref().map(|e| &e.target) {
			Some(Target::AddOption(_)) => tr!("data_outline.add_option"),
			Some(Target::NewKey { .. }) => tr!("data_outline.key_placeholder"),
			_ => "".into(),
		};
		doc.set_attr(self.edit_in, "placeholder", placeholder);
		doc.focus(self.edit_in);
		if typed.is_none() {
			doc.select_input(self.edit_in);
		}
		let sel = Some(row);
		self.select(doc, sel, true);
		self.pop_items = items;
		self.pop_link_info(
			doc,
			info.as_ref().and_then(|i| i.link.clone()),
			info.and_then(|i| i.description),
		);
		self.filter_pop(doc, &initial);
	}

	/// Hands the string to the host's file editor without changing the row.
	fn begin_expanded(
		&mut self,
		doc: &mut Document,
		target: Target,
		row: usize,
		initial: String,
		typed: Option<&str>,
		path: String,
	) {
		if self.editing.is_some() {
			self.close_edit(doc);
		}
		self.select(doc, Some(row), true);
		doc.focus(self.root);

		let original = Rope::from(initial.as_str());
		let text = typed.map_or_else(|| original.clone(), Rope::from);
		let endings = EolCounts::of(&original);
		let stored = Meta { eol: endings.eol(), newline: endings.dominant(), ..Meta::default() };
		let read_only = if self.error.is_some() {
			Some(tr!("data_outline.read_only_broken").into_owned())
		} else {
			self
				.read_only
				.then(|| tr!("data_outline.read_only").into_owned())
		};
		let title = if read_only.is_some() {
			tr!("data_outline.edit_label")
		} else {
			tr!("data_outline.menu_edit")
		};
		let draft =
			ValueDraft { title, path, caret: typed.map_or(0, str::len), text, stored, read_only };
		self.editing = Some(Editing {
			target,
			row,
			was: None,
			types: Vec::new(),
			initial: String::new(),
			expanded: Some(original),
		});
		let root = self.root;
		doc.after_for(root, 0.0, move |doc| {
			if outline(doc, root, |_, o| o.has_expanded()) == Some(true) {
				let open = doc
					.context::<EditorPolicy>(root)
					.and_then(|p| p.open_value_editor.as_ref().map(Rc::clone));
				if !open.is_some_and(|f| f(doc, root, draft)) {
					handlers::cancel_edit(doc, root);
				}
			}
		});
	}

	/// The first row after `id`'s subtree (where a sibling inserted after
	/// it shows).
	fn row_after(&self, tree: &Tree, id: NodeId) -> Option<usize> {
		let r = model::row_of(&self.rows.rows, id)?;
		let depth = self.rows.rows[r].depth;
		let mut k = r + 1;
		while k < self.rows.rows.len() && self.rows.rows[k].depth > depth {
			k += 1;
		}
		let _ = tree;
		Some(k.min(self.rows.rows.len().saturating_sub(1)).max(r))
	}

	/// The popover's description footer and link.
	fn pop_link_info(&self, doc: &mut Document, link: Option<String>, desc: Option<String>) {
		doc.set_attr(self.pop_link, "hidden", link.is_none());
		if let Some(link) = link {
			doc.set_attr(self.pop_link, "data-url", link);
		}
		doc.set_attr(self.pop_desc, "hidden", desc.is_none());
		doc.set_text(self.pop_desc, desc.as_deref().unwrap_or(""));
	}

	/// Shows the popover rows matching the editor's `input`.
	fn filter_pop(&mut self, doc: &mut Document, input: &str) {
		if self.pop_items.is_empty() {
			doc.set_attr(self.pop, "hidden", true);
			return;
		}
		let untouched = self.editing.as_ref().is_some_and(|e| e.initial == input);
		let q = input.trim().to_lowercase();
		let mut scratch = String::new();
		self.pop_shown = (0..self.pop_items.len())
			.filter(|&i| {
				untouched
					|| q.is_empty()
					|| model::contains_ci(&self.pop_items[i].label, &q, &mut scratch)
			})
			.collect();
		self.pop_sel = self
			.pop_shown
			.iter()
			.position(|&i| self.pop_items[i].on)
			.or_else(|| (!untouched && !q.is_empty() && !self.pop_shown.is_empty()).then_some(0))
			.or_else(|| {
				matches!(self.editing.as_ref().map(|e| &e.target), Some(Target::AddOption(_)))
					.then_some(0)
			})
			.filter(|_| !self.pop_shown.is_empty());
		ui!(patch doc, self.pop_list =>
			<div class="ed-dt-pop-l">
				for (n, &i) in self.pop_shown.iter().enumerate(), key = i {
					<div class="ed-dt-pi" class:on={self.pop_sel == Some(n)} role="option" data-n={n as f64}>
						<span class="pl">{&self.pop_items[i].label}</span>
						if let Some(d) = &self.pop_items[i].detail { <span class="pd">{d}</span> }
						if self.pop_items[i].on { <span class="pc"><i:check/></span> }
					</div>
				}
			</div>
		);
		let Some(e) = &self.editing else {
			return;
		};
		doc.style(self.pop).var("--i", e.row);
		doc.style(self.pop).var("--x", self.edit_x);
		doc.set_attr(self.pop, "hidden", self.pop_shown.is_empty());
		if let Some(n) = self.pop_sel
			&& let Some(&el) = doc
				.children(self.pop_list)
				.iter()
				.filter(|&&c| doc.has_class(c, "ed-dt-pi"))
				.nth(n)
		{
			doc.scroll_into_view(el, ScrollBlock::Center);
		}
	}

	/// Moves the popover's highlight by `by`.
	fn pop_step(&mut self, doc: &mut Document, by: isize) -> bool {
		let n = self.pop_shown.len();
		if n == 0 {
			return false;
		}
		let next = match self.pop_sel {
			Some(s) => (s as isize + by).rem_euclid(n as isize) as usize,
			None if by > 0 => 0,
			None => n - 1,
		};
		self.pop_sel = Some(next);
		let rows: Vec<El> = doc
			.children(self.pop_list)
			.iter()
			.copied()
			.filter(|&c| doc.has_class(c, "ed-dt-pi"))
			.collect();
		for (k, &el) in rows.iter().enumerate() {
			doc.toggle_class(el, "on", k == next);
		}
		if let Some(&el) = rows.get(next) {
			doc.scroll_into_view(el, ScrollBlock::Nearest);
		}
		true
	}
}

/// The state classes a row's fill sets or clears.
const ROW_STATES: [&str; 17] = [
	"on",
	"dt-hit",
	"dt-c",
	"dt-ctr",
	"dt-shut",
	"dt-idx",
	"dt-kbad",
	"dt-vbad",
	"dt-vwarn",
	"dt-g",
	"dt-gh",
	"dt-gr",
	"dt-ga",
	"dt-opt",
	"dt-inh",
	"dt-note",
	"dt-record",
];

fn insert_tip(keys: super::RowClaims) -> String {
	crate::file::shortcut_title(
		&tr!("data_outline.insert_tip"),
		&stencil_kit::named_chord(keys.insert_keys()),
	)
}

fn fix_hint(keys: super::RowClaims) -> String {
	if keys.fix {
		tr!("data_outline.menu_fix").into_owned()
	} else {
		tr!("data_outline.fixes", keys = stencil_kit::named_chord(keys.fix_keys()))
	}
}

/// A new pooled row element: grip, chevron, key, value, note and the
/// hover actions.
fn new_row(doc: &mut Document, insert_tip: &str) -> El {
	let row = doc.create(Tag::Div);
	let (mut grip, mut tw, mut ins, mut more) =
		(El::default(), El::default(), El::default(), El::default());
	ui!(patch doc, row =>
		<div class="ed-dt-row" role="treeitem">
			<span ref={&mut grip} class="ed-dt-grip" data-act="grip" title={tr!("data_outline.grip")}/>
			<span ref={&mut tw} class="ed-dt-tw" data-act="tw"/>
			<span class="ed-dt-k"/>
			<span class="ed-dt-v"/>
			<span class="ed-dt-x"/>
			<span class="ed-dt-acts">
				<span ref={&mut ins} class="ed-dt-act" data-act="ins" role="button" title={insert_tip}/>
				<span ref={&mut more} class="ed-dt-act" data-act="more" role="button" title={tr!("data_outline.more")}/>
			</span>
		</div>
	);
	IconHandle::mount(Icon::Grip, doc, grip);
	IconHandle::mount(Icon::Chev, doc, tw);
	IconHandle::mount(Icon::Plus, doc, ins);
	IconHandle::mount(Icon::More, doc, more);
	row
}

/// Appends a `<span class=class>` to `parent`.
fn span(doc: &mut Document, parent: El, class: &str) -> El {
	let s = doc.create(Tag::Span);
	if !class.is_empty() {
		for c in class.split(' ') {
			doc.add_class(s, c);
		}
	}
	doc.append(parent, s);
	s
}

/// Sets `el`'s text to `text`, the first match of `query` (lower case;
/// empty: none) in a `<mark>`.
fn marked(doc: &mut Document, el: El, text: &str, query: &str) {
	match model::find_ci(text, query) {
		Some(r) => {
			replace_children(doc, el, |doc, host| {
				doc.append_text(host, &text[..r.start]);
				let m = doc.create(Tag::Mark);
				doc.set_text(m, &text[r.clone()]);
				doc.append(host, m);
				doc.append_text(host, &text[r.end..]);
			});
		},
		None => doc.set_text(el, text),
	}
}

/// The compact record gutter reserves enough digits for the last index.
fn record_value_x(tree: &Tree) -> f32 {
	let digits = tree
		.root()
		.children
		.len()
		.saturating_sub(1)
		.checked_ilog10()
		.unwrap_or(0)
		+ 1;
	48.0 + digits as f32 * 8.0
}

/// A bounded slice of the original JSON, with its top-level keys picked out.
fn record_preview(doc: &mut Document, parent: El, tree: &Tree, src: &str, id: NodeId, query: &str) {
	let node = tree.node(id);
	let preview = span(doc, parent, "record-json");
	let start = node.span.start;
	let end = src.floor_char_boundary(node.span.end.min(start.saturating_add(384)));
	let mut at = start;
	for &child in &node.children {
		let Some(key) = &tree.node(child).key else {
			break;
		};
		if key.span.start >= end {
			break;
		}
		append_record_text(doc, preview, &src[at..key.span.start], query);
		let key_end = key.span.end.min(end);
		let label = span(doc, preview, "tk-property");
		marked(doc, label, &src[key.span.start..key_end], query);
		at = key_end;
	}
	append_record_text(doc, preview, &src[at..end], query);
	if end < node.span.end {
		doc.append_text(preview, "…");
	}
}

/// Appends a preview run, leaving ordinary text unwrapped unless highlighting a
/// filter.
fn append_record_text(doc: &mut Document, parent: El, text: &str, query: &str) {
	if query.is_empty() {
		doc.append_text(parent, text);
	} else {
		let run = span(doc, parent, "");
		marked(doc, run, text, query);
	}
}

/// One line of a string, with a disclosure for the bytes left out of the
/// preview.
fn string_preview(
	doc: &mut Document,
	parent: El,
	value: &str,
	query: &str,
	cols: usize,
	index: usize,
) {
	let preview = span(doc, parent, "ed-dt-preview");
	let text = span(doc, preview, "s");
	let (mut line, hidden) = preview_line(value, cols);
	if !line.contains(['\r', '\n']) {
		marked(doc, text, line, query);
	} else {
		while let Some((before, after)) = line.split_once(['\n', '\r']) {
			if !before.is_empty() {
				let run = span(doc, text, "");
				marked(doc, run, before, query);
			}
			let mark = span(doc, text, "ed-dt-break");
			doc.set_text(mark, "\u{2009}↵\u{2009}");
			line = if line.as_bytes()[before.len()] == b'\r' {
				after.strip_prefix('\n').unwrap_or(after)
			} else {
				after
			};
		}
		if !line.is_empty() {
			let run = span(doc, text, "");
			marked(doc, run, line, query);
		}
	}
	if hidden != 0 {
		let more = doc.create(Tag::Button);
		doc.add_class(more, "ed-dt-reveal");
		doc.set_attr(more, "type", "button");
		doc.set_attr(more, "data-act", "preview");
		doc.set_attr(more, "data-n", index as f64);
		doc.set_text(more, &tr!("data_outline.more_bytes", size = hidden));
		doc.append(preview, more);
	}
}

/// The bounded, visible prefix and the exact number of bytes omitted by the
/// cap.
fn preview_line(value: &str, cols: usize) -> (&str, usize) {
	let (end, _) = model::preview_span(value, cols);
	// Leave room in the preview's width for the trailing disclosure.
	let end = if end < value.len() {
		model::preview_span(value, cols - 12).0
	} else {
		end
	};
	(&value[..end], value.len() - end)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn insert_tooltip_tracks_host_claims_on_visible_and_recycled_rows() {
		let mut doc = Document::new();
		let parent = doc.body();
		let outline = OutlineView::mount(&mut doc, parent, &Wake::Noop);
		let parsed = Parsed::new(Format::Json, 1, r#"{"a":1,"b":2}"#.into());
		let title = |doc: &Document, row| {
			let insert = doc.query_all_in(row, "[data-act=ins]").unwrap()[0];
			doc.attr(insert, "title")
				.unwrap()
				.text()
				.unwrap()
				.into_owned()
		};
		outline.with(&mut doc, |doc, view| {
			view.show(doc, Some(&parsed), None, &Context {
				path:      "data.json",
				net:       &Net::default(),
				format:    Some(Format::Json),
				read_only: false,
				pending:   false,
			});
			let first = view.row_el(doc, 0);
			let second = view.row_el(doc, 1);
			let bound = title(doc, first);
			assert!(bound.ends_with(&stencil_kit::primary_chord("Enter")));
			view.release(1, second);
			doc.provide(parent, EditorPolicy {
				data_keys: crate::data::KeyClaims::resolve(|_, press| {
					press.key == stencil_ui::Key::Enter
				}),
				..EditorPolicy::default()
			});
			view.refresh_keys(doc);
			let recycled = view.row_el(doc, 1);
			for row in [first, recycled] {
				assert_eq!(title(doc, row), tr!("data_outline.insert_tip"));
			}
			doc.provide(parent, EditorPolicy::default());
			view.refresh_keys(doc);
			assert_eq!(title(doc, first), bound);
		});
	}

	#[test]
	fn preview_reserves_room_for_spaced_breaks_and_counts_hidden_utf8_bytes() {
		let tail = "next line that does not fit";
		for sep in ["\r\n", "\n", "\r"] {
			let value = format!("é界{sep}{tail}");
			assert_eq!(preview_line(&value, 17), (&value[..value.len() - tail.len()], tail.len()));
			assert_eq!(preview_line(&value, 16), ("é界", tail.len() + sep.len()));
		}
	}
}

/// A scalar value's class (its token color).
const fn value_class(value: &Value) -> &'static str {
	match value {
		Value::Str(_) => "s",
		Value::Int(_) | Value::Float(_) | Value::Number(_) => "n",
		Value::Bool(_) => "b",
		Value::Null => "nl",
		Value::Date(_) => "dtd",
		_ => "o",
	}
}

/// A value's first line, for one row.
fn first_line(s: &str) -> &str {
	s.split(['\n', '\r']).next().unwrap_or(s)
}

/// A description's first sentence (popover rows).
fn first_sentence(s: &str) -> &str {
	let s = first_line(s);
	match s.find(". ") {
		Some(i) if i > 12 => &s[..=i],
		_ => s,
	}
}

/// The editor's type hint, translated.
fn hint_label(hint: &str) -> std::borrow::Cow<'static, str> {
	match hint {
		"string" => tr!("data_outline.hint_string"),
		"integer" => tr!("data_outline.hint_integer"),
		"number" => tr!("data_outline.hint_number"),
		"boolean" => tr!("data_outline.hint_boolean"),
		"null" => tr!("data_outline.hint_null"),
		"date" => tr!("data_outline.hint_date"),
		"object" => tr!("data_outline.hint_object"),
		"array" => tr!("data_outline.hint_array"),
		_ => tr!("data_outline.hint_value"),
	}
}

/// The foot's key legend: the keys nobody guesses.
fn legend(doc: &mut Document, foot: El) {
	for (keys, label) in [
		(stencil_kit::keycap("enter"), tr!("data_outline.legend_edit")),
		(stencil_kit::keycap("tab"), tr!("data_outline.legend_next")),
		(stencil_kit::primary_chord("↑↓"), tr!("data_outline.legend_reorder")),
		(stencil_kit::primary_chord("D"), tr!("data_outline.legend_duplicate")),
		(stencil_kit::named_chord(&["alt", "enter"]), tr!("data_outline.legend_comment")),
		(
			stencil_kit::named_chord(handlers::copy_path_keys(doc, foot)),
			tr!("data_outline.legend_copy_path"),
		),
		(crate::host::policy_mode_keys(doc, foot).to_owned(), tr!("data_outline.legend_source")),
	] {
		if keys.is_empty() {
			continue;
		}
		let k = doc.create(Tag::Span);
		doc.append(foot, k);
		ui!(patch doc, k => <span class="ed-dt-key"><span class="kc">{keys}</span><span>{label}</span></span>);
	}
}

/// Calls `f` with the UI document and the outline mounted at `root`.
fn outline<R>(
	doc: &mut Document,
	root: El,
	f: impl FnOnce(&mut Document, &mut OutlineView) -> R,
) -> Option<R> {
	with_state(doc, root, f)
}
