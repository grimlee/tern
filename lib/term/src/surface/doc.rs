//! A surface document: the node tree one TSP surface describes, and the op
//! applier that edits it.
//!
//! Ops are validated and applied one by one, with exactly the semantics (and
//! the error messages) of omp's reference applier
//! (`packages/tui/src/native/apply.ts`); the conformance fixtures under
//! `tests/fixtures/tsp` pin the two together. A rejected op is reported and
//! skipped without affecting the rest of its frame. `settle` is recorded as a
//! hint and never restricts later ops.
//!
//! Every change stamps the nodes it touches from one document-wide counter:
//! a node's own stamp when its props, text or child list changed, its
//! subtree stamp on the node and every ancestor for any change at or below
//! it. The stamps never leave the crate bare: a renderer reads them as
//! [`Document::node_epoch`] and [`Document::subtree_epoch`], which carry the
//! document instance, and orders them only through [`EpochId`].
//!
//! A node's `hovercard` prop (a node tree without ids, the floating card a
//! renderer shows while the pointer rests on the node) stays a prop as sent,
//! so snapshots carry it unchanged, and is also materialized as the node's
//! **card** ([`Node::card`]): nodes with ids derived from their place in the
//! tree, kept apart from the program's (ops never address them, they are in
//! no child list) but found by [`Document::get`] and
//! [`Document::children`] like any other, their parent the host. Each `set`
//! of the prop derives the card again; a card node equal to the one before
//! keeps its stamps, so a renderer redraws only what changed.
//!
//! Parts of a node carry cards the same way: `folds[i].hovercard` of a
//! `code` node and `marks[i].hovercard` of an `md` node are materialized as
//! **part cards** ([`Node::part_card`]), ids `{host}::{part}::hovercard`
//! and below, at most `MAX_PART_CARDS` per node, derived again on every
//! `set` of the part array like the node's own card.

use std::{
	collections::{HashMap, HashSet},
	num::NonZeroU64,
	sync::{
		Arc,
		atomic::{AtomicU64, Ordering},
	},
};

use serde_json::{Map, Value};
use xutf::Text as _;

use super::part;

/// Most nodes a surface holds; further `add`s are rejected
/// (`docs/src/protocol/operations.md`, limits).
pub(crate) const MAX_NODES: usize = 200_000;
/// Deepest a node may sit below the root.
pub(crate) const MAX_DEPTH: usize = 64;
/// Retention weight of a node besides its id and props: the map entry, the
/// struct and the view state a renderer keeps for it.
const NODE_OVERHEAD: usize = 160;
/// The prop holding a node's card tree (see the module docs).
const CARD: &str = "hovercard";
/// Most nodes one card materializes; the rest of its tree is left out.
const MAX_CARD_NODES: usize = 4096;
/// The `code` prop whose entries may carry part cards (see the module docs).
const FOLDS: &str = "folds";
/// The `md` prop whose entries may carry part cards (see the module docs).
const MARKS: &str = "marks";
/// Most part cards one node materializes; later parts' cards are left out.
const MAX_PART_CARDS: usize = 256;

/// Declares [`Kind`] with its wire names.
macro_rules! kinds {
	($($variant:ident = $name:literal: $doc:literal,)*) => {
		/// A component kind of the TSP v1 vocabulary (`TSP_KINDS`).
		#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
		pub enum Kind {
			$(#[doc = $doc] $variant,)*
		}

		impl Kind {
			/// Every kind, in vocabulary order (the `hello` reply lists them).
			pub const ALL: &'static [Self] = &[$(Self::$variant,)*];

			/// The kind's wire name (`"card"`).
			#[must_use]
			pub const fn as_str(self) -> &'static str {
				match self {
					$(Self::$variant => $name,)*
				}
			}

			/// The kind a wire name names, if it is in the vocabulary.
			#[must_use]
			pub fn parse(name: &str) -> Option<Self> {
				match name {
					$($name => Some(Self::$variant),)*
					_ => None,
				}
			}
		}
	};
}

kinds! {
	Col = "col": "Vertical stack.",
	Row = "row": "Horizontal flex.",
	Card = "card": "A rounded card with a header and a body.",
	Section = "section": "A lighter disclosure group with no ring.",
	Rule = "rule": "A divider hairline.",
	Spacer = "spacer": "Vertical space.",
	Text = "text": "Styled, wrapped, truncated text.",
	Md = "md": "Markdown.",
	Code = "code": "A highlighted code block.",
	Diff = "diff": "A unified or split diff.",
	Ansi = "ansi": "A mini terminal fed raw bytes.",
	Math = "math": "TeX math.",
	Image = "image": "An image from a blob.",
	Media = "media": "A file by path (`rev`: a git object), shown by the host's media viewer.",
	Web = "web": "A live web page by address, in an inline web view.",
	Kv = "kv": "An aligned key/value list.",
	Stats = "stats": "A well of stat tiles: label, value, sub line.",
	Table = "table": "A table.",
	Tree = "tree": "A disclosure tree.",
	Json = "json": "A JSON value as a folding tree: small containers on one row, larger ones as previews.",
	Badge = "badge": "A pill chip.",
	Kbd = "kbd": "Keycaps.",
	Icon = "icon": "A named icon.",
	Spinner = "spinner": "An activity indicator.",
	Shimmer = "shimmer": "A shimmering label.",
	Elapsed = "elapsed": "A live timer.",
	Progress = "progress": "A progress bar.",
	Rate = "rate": "A number easing between updates.",
	List = "list": "A selectable list.",
	Item = "item": "One list row.",
	Tabs = "tabs": "A tab strip.",
	Editor = "editor": "A multi-line input.",
	Input = "input": "A single-line input.",
	Button = "button": "A button: label, icon, keycaps, variant and size.",
	Status = "status": "A status bar strip.",
	Seg = "seg": "A status bar segment.",
	Overlay = "overlay": "A floating overlay under `layer`.",
	Toast = "toast": "A transient notice.",
	Rows = "rows": "Pre-rendered ANSI rows (migration fallback).",
	Picker = "picker": "A data-first picker sheet; children are the preview.",
	Prefs = "prefs": "A data-first settings window.",
	Tool = "tool": "One tool call: a data head, one frame, a flattened body.",
	Checklist = "checklist": "A todo list: full, dock HUD or reminder.",
	Agent = "agent": "One subagent row with live status and stats.",
	Chart = "chart": "Series data: a heatmap, bars or a sparkline.",
	Meter = "meter": "A value as a bar, ring or block grid (context %, usage).",
	Block = "block": "A shell command's output: its `native` lens view and its `raw` ANSI bytes.",
	Effort = "effort": "A thinking-effort glyph: a filling ring, a fireball at `max`, infinity at `persistent`.",
	Select = "select": "A value picked from a menu: a field or a quiet trigger, optionally searchable.",
	Switch = "switch": "An on/off switch.",
	Slider = "slider": "A value, or a range, dragged along a track.",
	Field = "field": "A labelled form row: label, control, help or error.",
	Otp = "otp": "A one-time code, one cell per character.",
	Buttons = "buttons": "Buttons drawn as one group: joined, split or a toolbar.",
	Avatar = "avatar": "A person, bot or org: initials, an icon or a picture.",
	Avatars = "avatars": "Avatars stacked, with an overflow count.",
	Breadcrumb = "breadcrumb": "A trail of places, the last one current.",
	Pager = "pager": "Pagination: a range with arrows, page numbers or a show-more row.",
	Empty = "empty": "An empty state: icon, title, a line and an action.",
	Skeleton = "skeleton": "Placeholder shapes while content loads.",
	Calendar = "calendar": "A month grid or a week strip of days to pick from.",
	Date = "date": "A date field that opens a calendar.",
	Menu = "menu": "A button that opens a menu of commands.",
	Menubar = "menubar": "A strip of menus.",
	Nav = "nav": "Navigation links, some opening a panel.",
	Split = "split": "Panes the user resizes by dragging between them.",
	Scroll = "scroll": "A scrolling container, optionally pinned to its end.",
	Carousel = "carousel": "Slides shown one at a time.",
	Message = "message": "One chat message: author, body, reactions and actions.",
	Attachment = "attachment": "A file attached to a message, with its upload state.",
	Trace = "trace": "An agent's steps: thoughts, commands and sources, each opening in place.",
	Stacktrace = "stacktrace": "An error and its stack frames.",
	Shell = "shell": "A shell command with its live execution trace: statements reflowed, each with its state, exit and duration.",
	Suggestions = "suggestions": "Suggested prompts, sent with one click.",
	Questions = "questions": "A questionnaire: questions with choices, answered in steps.",
	Doc = "doc": "A rich Markdown document the user reads, selects, edits in place and comments on.",
	El = "el": "A generic HTML-subset element (`tag`, `class`, `attrs`, `text`, children).",
}

impl Kind {
	/// Whether the `text` and `splice` ops address this kind's primary text
	/// (the `text` prop; `TSP_TEXT_KINDS`).
	#[must_use]
	pub const fn has_text(self) -> bool {
		matches!(
			self,
			Self::Text
				| Self::Md
				| Self::Code
				| Self::Ansi
				| Self::Math
				| Self::Editor
				| Self::Input
				| Self::Shimmer
				| Self::Doc
				| Self::El
		)
	}

	/// Whether the surface clock advances this kind's own `age` prop
	/// ([`Node::age_at`]): an `elapsed`, a `tool` and a lens `block`. An
	/// `agent` clocks the ages nested in [`AGENT_AGES`] instead.
	const fn clocks_age(self) -> bool {
		matches!(self, Self::Elapsed | Self::Tool | Self::Block)
	}
}

/// The object props of an `agent` whose nested `age` the surface clock
/// advances ([`Node::nested_age_at`]).
const AGENT_AGES: [&str; 3] = ["stats", "tool", "retry"];

/// One node of a surface document.
#[derive(Clone, Debug)]
pub struct Node {
	/// Program-chosen id, unique in the surface.
	id:       Arc<str>,
	/// Component kind.
	kind:     Kind,
	/// Props, never holding `null`.
	props:    Map<String, Value>,
	/// The role and chat classifications derived from the current props.
	chat:     part::ChatProps,
	/// Child ids in order.
	children: Vec<Arc<str>>,
	/// Parent id (`None` for the root).
	parent:   Option<Arc<str>>,
	/// Stamp at which the node was added.
	born:     u64,
	/// Stamp of the last change to this node's own state.
	version:  u64,
	/// Stamp of the last change at or below this node.
	subtree:  u64,
	/// Whether a `settle` hint arrived with no later op on the subtree.
	settled:  bool,
	/// Surface clock (ms) when the `age` prop last arrived.
	received: u64,
	/// Surface clock (ms) when its props last arrived ([`Node::arrived`]).
	arrived:  u64,
	/// Surface clock (ms) when each object prop's nested `age` (an `agent`'s
	/// `stats.age`) last changed, by prop key; one entry per object prop
	/// holding a numeric `age`.
	nested:   Vec<(String, u64)>,
	/// Retention weight of the node's own state (id, props, overhead).
	weight:   usize,
	/// The root of the card its `hovercard` prop describes, if any.
	card:     Option<Arc<str>>,
	/// The roots of its parts' cards, by part (see the module docs).
	parts:    Vec<(Box<str>, Arc<str>)>,
	/// A node of a card, not of the program's tree.
	shadow:   bool,
}

impl Node {
	/// The node's id.
	#[must_use]
	pub fn id(&self) -> &str {
		&self.id
	}

	/// The component kind.
	#[must_use]
	pub const fn kind(&self) -> Kind {
		self.kind
	}

	/// Every prop (`null` never appears: it deletes).
	#[must_use]
	pub const fn props(&self) -> &Map<String, Value> {
		&self.props
	}

	/// One prop.
	#[must_use]
	pub fn prop(&self, key: &str) -> Option<&Value> {
		self.props.get(key)
	}

	/// The `role` prop when it is a string.
	#[must_use]
	pub fn role(&self) -> Option<&str> {
		self.chat.role()
	}

	/// The cached classifications used by the capability-part queries.
	pub(super) const fn chat_props(&self) -> &part::ChatProps {
		&self.chat
	}

	/// Whether the node has a blocking overlay role, regardless of visibility.
	fn blocking_overlay(&self) -> bool {
		self.role().is_some_and(part::blocking_overlay_role)
	}

	/// The primary text (the `text` prop when it is a string, else empty).
	#[must_use]
	pub fn text(&self) -> &str {
		self
			.props
			.get("text")
			.and_then(Value::as_str)
			.unwrap_or_default()
	}

	/// Child ids, in order.
	#[must_use]
	pub fn children(&self) -> &[Arc<str>] {
		&self.children
	}

	/// The parent's id (`None` for the root).
	#[must_use]
	pub fn parent(&self) -> Option<&str> {
		self.parent.as_deref()
	}

	/// The id of the root of the node's card (its `hovercard` tree, see
	/// the module docs), while it has one.
	#[must_use]
	pub fn card(&self) -> Option<&str> {
		self.card.as_deref()
	}

	/// The id of the root of the card of the node's part `part` (`folds.2`
	/// for the third of a `code` node's folds, see the module docs), while
	/// it has one.
	#[must_use]
	pub fn part_card(&self, part: &str) -> Option<&str> {
		self
			.parts
			.iter()
			.find(|(p, _)| **p == *part)
			.map(|(_, root)| &**root)
	}

	/// Whether the node belongs to a card (see the module docs), not to the
	/// program's tree.
	#[must_use]
	pub const fn is_card(&self) -> bool {
		self.shadow
	}

	/// Stamp of the last change to the node's own props, text or child list,
	/// within its document instance only: renderers read
	/// [`Document::node_epoch`].
	#[cfg(test)]
	#[must_use]
	pub(crate) const fn version(&self) -> u64 {
		self.version
	}

	/// Stamp of the last change at or below the node (child list changes
	/// included); never older than its own stamp. Renderers read
	/// [`Document::subtree_epoch`].
	#[cfg(test)]
	#[must_use]
	pub(crate) const fn subtree(&self) -> u64 {
		self.subtree
	}

	/// Whether the program hinted the subtree won't change soon (`settle`)
	/// and no op touched it since.
	#[must_use]
	pub const fn settled(&self) -> bool {
		self.settled
	}

	/// Surface clock (ms) when its props last arrived: the node added, or a
	/// `set`, `text` or `splice` op on it (a move or a `settle` hint is
	/// not news). A transient notice (a `toast`) is about that moment.
	#[must_use]
	pub const fn arrived(&self) -> u64 {
		self.arrived
	}

	/// The `age` prop (milliseconds already elapsed when it was sent,
	/// negative for a countdown) advanced by the surface clock time since it
	/// arrived; `None` without a numeric `age`. A countdown's age passes zero
	/// when it ends and keeps growing.
	#[must_use]
	pub fn age_at(&self, now_ms: u64) -> Option<i64> {
		let age = self.props.get("age").and_then(Value::as_f64)?;
		Some(advance(age, self.received, now_ms))
	}

	/// The `age` inside object prop `key` (an `agent`'s `stats.age`,
	/// `tool.age`, `retry.age`) advanced by the surface clock time since that
	/// age last changed: resending the object with the same `age` (to update
	/// another field) keeps the count running. `None` without a numeric
	/// `age` there.
	#[must_use]
	pub fn nested_age_at(&self, key: &str, now_ms: u64) -> Option<i64> {
		let age = self.props.get(key)?.get("age")?.as_f64()?;
		let received = self
			.nested
			.iter()
			.find(|(k, _)| k == key)
			.map_or(now_ms, |(_, at)| *at);
		Some(advance(age, received, now_ms))
	}

	/// A clocked age as a snapshot carries it at surface clock `now`: the
	/// node's own `age` (`key` `None`) or the one in object prop `key`,
	/// advanced, a countdown that ended staying one (at most -1) instead of
	/// replaying as a count-up. `None` without a numeric age there.
	fn snapshot_age(&self, key: Option<&str>, now: u64) -> Option<i64> {
		let (sent, age) = match key {
			None => (self.props.get("age")?.as_f64()?, self.age_at(now)?),
			Some(key) => (self.props.get(key)?.get("age")?.as_f64()?, self.nested_age_at(key, now)?),
		};
		Some(if sent < 0.0 { age.min(-1) } else { age })
	}

	/// Records that prop `key` was just set (`old` its previous value) or
	/// deleted at surface clock `now`: `age` re-anchors on every arrival, an
	/// object prop's nested `age` only when its value changes.
	fn stamp(&mut self, key: &str, old: Option<&Value>, now: u64) {
		if key == "age" {
			self.received = now;
			return;
		}
		let nested_age = |v: Option<&Value>| v.and_then(|v| v.get("age")).and_then(Value::as_f64);
		let new = nested_age(self.props.get(key));
		match (new, self.nested.iter().position(|(k, _)| k == key)) {
			(None, Some(i)) => {
				self.nested.swap_remove(i);
			},
			(Some(_), Some(i)) if new != nested_age(old) => self.nested[i].1 = now,
			(Some(_), None) => self.nested.push((key.to_owned(), now)),
			_ => {},
		}
	}
}

/// Age `age` (ms, as sent) advanced from surface clock `received` to `now`.
fn advance(age: f64, received: u64, now: u64) -> i64 {
	// `as` saturates (NaN to 0); JSON numbers are finite.
	#[expect(clippy::cast_possible_truncation, reason = "rounded, saturating")]
	let age = age.round() as i64;
	age.saturating_add(i64::try_from(now.saturating_sub(received)).unwrap_or(i64::MAX))
}

/// Where a `reveal` op asks to scroll a node.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RevealAt {
	/// The node's top at the viewport's top.
	Start,
	/// The node's bottom at the viewport's bottom.
	End,
	/// The least scrolling that shows the node.
	#[default]
	Nearest,
}

/// The latest `reveal` request of a surface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reveal {
	/// Increases with every request, so a renderer compares instead of
	/// draining.
	pub serial: u64,
	/// The node to show.
	pub id:     String,
	/// Where to put it.
	pub at:     RevealAt,
}

/// How far a `scroll` op moves the scroller holding a node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScrollBy {
	/// One line up.
	LineUp,
	/// One line down.
	LineDown,
	/// A viewport up, less a line of overlap.
	PageUp,
	/// A viewport down, less a line of overlap.
	PageDown,
	/// To the top.
	Start,
	/// To the bottom (a following `ansi` block follows again).
	End,
}

/// The latest `scroll` request of a surface: the program's keyboard
/// scrolling (PgUp/PgDn/End) of a node's scroller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScrollRequest {
	/// Increases with every request, so a renderer compares instead of
	/// draining.
	pub serial: u64,
	/// A node at or inside the scroller to move.
	pub id:     String,
	/// How far.
	pub by:     ScrollBy,
	/// Requests in a row with this `id` and `by` (key repeat), ending at
	/// `serial`: a renderer that last handled serial `s` moves
	/// `min(serial - s, steps)` times.
	pub steps:  u64,
}

/// A node index by id. Views look up every child of the nodes they list on
/// every streamed frame, so ids hash with foldhash rather than `SipHash`.
type Index = HashMap<Arc<str>, Node, foldhash::fast::RandomState>;

/// Process-local identity of one independently mutable document. Never sent
/// to the program or persisted: replay of the same snapshot is a new instance.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub struct InstanceUid(NonZeroU64);

impl InstanceUid {
	/// Allocates an identity that has never been used in this process.
	#[must_use]
	pub fn fresh() -> Self {
		static NEXT: AtomicU64 = AtomicU64::new(1);
		let id = NEXT
			.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
			.expect("document instance ids exhausted");
		Self(NonZeroU64::new(id).expect("document instance id is nonzero"))
	}
}

/// A copied document can be edited independently, even to the same sequence.
#[derive(Debug)]
struct Instance(InstanceUid);

impl Clone for Instance {
	fn clone(&self) -> Self {
		Self(InstanceUid::fresh())
	}
}

/// A cache key for a document revision. Sequences are ordered only within
/// one instance; equality and hashing always include the instance. The
/// sequence itself never leaves the crate: readers order revisions with
/// [`EpochId::newer_than`] and [`EpochId::baseline`], and key `u64` caches
/// with [`EpochId::stamp`].
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub struct EpochId {
	instance: InstanceUid,
	seq:      u64,
}

impl EpochId {
	/// The instance whose revision this is.
	#[must_use]
	pub const fn instance(self) -> InstanceUid {
		self.instance
	}

	/// A revision of `instance` at `seq`.
	#[must_use]
	pub const fn new(instance: InstanceUid, seq: u64) -> Self {
		Self { instance, seq }
	}

	/// The next revision of the same instance (a renderer's own model taking
	/// a new input). `None` once the sequence is exhausted.
	#[must_use]
	pub const fn next(self) -> Option<Self> {
		match self.seq.checked_add(1) {
			Some(seq) => Some(Self { instance: self.instance, seq }),
			None => None,
		}
	}

	/// Whether this revision is newer than `seen`, what a reader derived its
	/// state from. Revisions of different instances have no order: one of
	/// another instance (a restored snapshot or a replay, at the same
	/// sequence or not) was never seen, so it is newer; so is anything when
	/// nothing was seen.
	#[must_use]
	pub fn newer_than(self, seen: Option<Self>) -> bool {
		seen.is_none_or(|seen| seen.instance != self.instance || self.seq > seen.seq)
	}

	/// `seen` when it is a revision of this instance, which an incremental
	/// reader may continue from ([`EpochId::newer_than`]); `None` (read
	/// everything) for another instance's or none.
	#[must_use]
	pub fn baseline(self, seen: Option<Self>) -> Option<Self> {
		seen.filter(|seen| seen.instance == self.instance)
	}

	/// An equality-only `u64` stamp for caches keyed by one (the engine's
	/// item stamps): equal revisions stamp alike, and a revision of another
	/// instance at the same sequence stamps differently (up to a 64-bit hash
	/// collision). Carries no order.
	#[must_use]
	pub fn stamp(self) -> u64 {
		use std::hash::BuildHasher as _;
		foldhash::fast::FixedState::default().hash_one((self.instance.0.get(), self.seq))
	}
}

/// Data computed from exactly one revision. Reading the data requires the
/// caller's current epoch; stale indices cannot escape on a cache hit.
#[derive(Debug)]
pub struct Derived<C>(Option<(EpochId, C)>);

impl<C> Default for Derived<C> {
	fn default() -> Self {
		Self(None)
	}
}

impl<C> Derived<C> {
	/// The cached value only if it describes this revision.
	pub fn get(&self, epoch: EpochId) -> Option<&C> {
		self
			.0
			.as_ref()
			.and_then(|(at, value)| (*at == epoch).then_some(value))
	}

	/// Stores a newly computed value.
	pub fn set(&mut self, epoch: EpochId, value: C) {
		self.0 = Some((epoch, value));
	}

	/// Computes at most once per revision. The expired allocation can be
	/// reused by the producer but never read as current by a consumer.
	pub fn update(&mut self, epoch: EpochId, build: impl FnOnce(Option<C>) -> C) -> &mut C {
		if self.get(epoch).is_none() {
			let old = self.0.take().and_then(|(previous, value)| {
				(previous.instance() == epoch.instance()).then_some(value)
			});
			self.set(epoch, build(old));
		}
		&mut self.0.as_mut().expect("cached this epoch").1
	}

	/// Invalidates a dependency not carried by the document (e.g. geometry).
	pub fn clear(&mut self) {
		self.0 = None;
	}
}

/// A surface document: the root (id = the surface's wire id, kind `col`)
/// plus an id index.
#[derive(Clone, Debug)]
pub struct Document {
	instance:  Instance,
	/// The root's id.
	root:      Arc<str>,
	/// Every node by id.
	nodes:     Index,
	/// Program nodes with a blocking overlay role, whether shown or hidden.
	overlays:  HashSet<Arc<str>, foldhash::fast::RandomState>,
	/// Model chips, independently of visibility and tree order.
	models:    HashSet<Arc<str>, foldhash::fast::RandomState>,
	/// Every card node by id (see the module docs).
	cards:     Index,
	/// The focused node.
	focus:     Option<Arc<str>>,
	/// How many `focus` ops left no field focused ([`Document::unfocused`]).
	unfocused: u64,
	/// Whether a `suspend` op is in force.
	suspended: bool,
	/// The stamp counter.
	stamp:     u64,
	/// Stamp of the last change anywhere (focus included).
	version:   u64,
	/// Snapshot provenance boundary; not an identity or a cache key.
	restored:  u64,
	/// Nodes with `settled` set.
	settled:   usize,
	/// Sum of the nodes' retention weights.
	weight:    usize,
	/// The latest reveal request.
	reveal:    Option<Reveal>,
	/// The latest scroll request.
	scroll:    Option<ScrollRequest>,
}

impl Document {
	/// An empty document for surface `id`.
	pub(crate) fn new(id: &str) -> Self {
		let root: Arc<str> = Arc::from(id);
		let mut node = Node {
			id:       Arc::clone(&root),
			kind:     Kind::Col,
			props:    Map::new(),
			chat:     part::ChatProps::default(),
			children: Vec::new(),
			parent:   None,
			born:     1,
			version:  1,
			subtree:  1,
			settled:  false,
			received: 0,
			arrived:  0,
			nested:   Vec::new(),
			weight:   0,
			card:     None,
			parts:    Vec::new(),
			shadow:   false,
		};
		node.weight = weight_of(&node);
		let weight = node.weight;
		let mut nodes = Index::default();
		nodes.insert(Arc::clone(&root), node);
		Self {
			instance: Instance(InstanceUid::fresh()),
			root,
			nodes,
			overlays: HashSet::default(),
			models: HashSet::default(),
			cards: Index::default(),
			focus: None,
			unfocused: 0,
			suspended: false,
			stamp: 1,
			version: 1,
			restored: 0,
			settled: 0,
			weight,
			reveal: None,
			scroll: None,
		}
	}

	/// The root node.
	#[must_use]
	pub fn root(&self) -> &Node {
		&self.nodes[&self.root]
	}

	/// A node by id: one of the program's, else a card's ([`Node::card`],
	/// [`Node::part_card`]).
	#[must_use]
	pub fn get(&self, id: &str) -> Option<&Node> {
		self.nodes.get(id).or_else(|| self.cards.get(id))
	}

	/// The children of `node`, in order.
	pub fn children<'a>(&'a self, node: &'a Node) -> impl Iterator<Item = &'a Node> + 'a {
		let index = if node.shadow {
			&self.cards
		} else {
			&self.nodes
		};
		node.children.iter().filter_map(|id| index.get(id))
	}

	/// Whether a question or permission overlay is shown in the program's
	/// tree. Starting from the indexed roles, only those nodes and their
	/// ancestors need a visibility check, regardless of transcript edits.
	#[must_use]
	pub fn has_blocking_overlay(&self) -> bool {
		self.overlays.iter().any(|id| self.shown(id))
	}

	fn shown(&self, id: &str) -> bool {
		let mut node = &self.nodes[id];
		loop {
			if node.prop("hidden").and_then(Value::as_bool) == Some(true) {
				return false;
			}
			let Some(parent) = &node.parent else {
				return true;
			};
			node = &self.nodes[parent];
		}
	}

	/// The first shown model chip in document order. Agent lists ask this
	/// of every chat, including those with a long transcript before the dock.
	#[must_use]
	pub fn chat_model(&self) -> Option<&Node> {
		let mut shown = self.models.iter().filter(|id| self.shown(id));
		let first = shown.next()?;
		let Some(second) = shown.next() else {
			return Some(&self.nodes[first]);
		};
		// With several chips, follow only branches leading to a shown chip.
		// A move changes the order without changing any of their props.
		let mut paths: HashSet<&str, foldhash::fast::RandomState> = HashSet::default();
		for id in [first, second].into_iter().chain(shown) {
			let mut node = &self.nodes[id];
			while let Some(parent) = &node.parent {
				if !paths.insert(node.id()) {
					break;
				}
				node = &self.nodes[parent];
			}
		}
		let mut node = self.root();
		while !self.models.contains(&node.id) {
			node = self
				.children(node)
				.find(|child| paths.contains(child.id()))?;
		}
		Some(node)
	}

	/// The node that owns the caret and IME, if any.
	#[must_use]
	pub fn focus(&self) -> Option<&str> {
		self.focus.as_deref()
	}

	/// How many `focus` ops left no `editor`, `input` or `otp` focused (`null`,
	/// or a node of another kind), unchanged focus included: each one ends the
	/// user's typing, so a host lowers a touch keyboard the program's field
	/// raised. Increases with every such op, so a host compares instead of
	/// draining.
	#[must_use]
	pub const fn unfocused(&self) -> u64 {
		self.unfocused
	}

	/// Whether a `suspend` op is in force.
	#[must_use]
	pub const fn suspended(&self) -> bool {
		self.suspended
	}

	/// Nodes, the root included.
	#[must_use]
	pub fn len(&self) -> usize {
		self.nodes.len()
	}

	/// Whether the document holds only its root.
	#[must_use]
	pub fn is_empty(&self) -> bool {
		self.nodes.len() == 1
	}

	/// Current revision, including the process-local identity of the source.
	#[must_use]
	pub const fn epoch(&self) -> EpochId {
		EpochId::new(self.instance.0, self.version)
	}

	/// Cache key for this node's own properties, text and child list.
	#[must_use]
	pub const fn node_epoch(&self, node: &Node) -> EpochId {
		EpochId::new(self.instance.0, node.version)
	}

	/// Revision the node was added in, even after its content changes.
	#[must_use]
	pub const fn birth_epoch(&self, node: &Node) -> EpochId {
		EpochId::new(self.instance.0, node.born)
	}

	/// Cache key for the node and every descendant.
	#[must_use]
	pub const fn subtree_epoch(&self, node: &Node) -> EpochId {
		EpochId::new(self.instance.0, node.subtree)
	}

	/// Whether this node's current state came from a restored snapshot,
	/// rather than arriving as the host watched. A transient notice in it
	/// (a `toast`) is old news until the program changes it.
	#[must_use]
	pub const fn from_snapshot(&self, node: &Node) -> bool {
		node.version <= self.restored
	}

	/// Records the snapshot provenance of the just-replayed nodes.
	pub(crate) const fn mark_restored(&mut self) {
		self.restored = self.version;
	}

	/// The latest `reveal` request.
	#[must_use]
	pub const fn reveal(&self) -> Option<&Reveal> {
		self.reveal.as_ref()
	}

	/// The latest `scroll` request.
	#[must_use]
	pub const fn scroll(&self) -> Option<&ScrollRequest> {
		self.scroll.as_ref()
	}

	/// The primary text of node `id`, a card node included.
	#[must_use]
	pub fn node_text(&self, id: &str) -> Option<&str> {
		self.get(id)?.props.get("text")?.as_str()
	}

	/// The text of the `main` region in document order, one line per leaf
	/// that has any (its primary `text`, else its `spans`' text), for find
	/// and copy.
	#[must_use]
	pub fn text(&self) -> String {
		let mut out = String::new();
		if let Some(main) = self.nodes.get("main") {
			self.collect_text(main, &mut out);
		}
		out
	}

	/// Appends the text of `node`'s subtree to `out`.
	fn collect_text(&self, node: &Node, out: &mut String) {
		let before = out.len();
		if let Some(text) = node.props.get("text").and_then(Value::as_str) {
			out.push_str(text);
		} else if let Some(spans) = node.props.get("spans").and_then(Value::as_array) {
			for span in spans {
				if let Some(t) = span.get("t").and_then(Value::as_str) {
					out.push_str(t);
				}
			}
		}
		if out.len() > before && !out.ends_with('\n') {
			out.push('\n');
		}
		for child in self.children(node) {
			self.collect_text(child, out);
		}
	}

	/// The whole document (root included) in wire form, the reference
	/// applier's `snapshot()`: `{id, k, p?, c?}` with empty props and
	/// children left out.
	#[must_use]
	pub fn to_wire(&self) -> Value {
		self.export(self.root())
	}

	/// One subtree in wire form, `None` for an unknown id.
	#[must_use]
	pub fn subtree_wire(&self, id: &str) -> Option<Value> {
		self.nodes.get(id).map(|node| self.export(node))
	}

	/// One subtree in wire form with its clocked ages advanced to `now`,
	/// `None` for an unknown id.
	#[must_use]
	pub fn subtree_wire_at(&self, id: &str, now: u64) -> Option<Value> {
		let node = self.nodes.get(id)?;
		let mut written = Written::new(self.subtree_epoch(node));
		self.write_subtree(node, &mut written);
		let mut out = Vec::with_capacity(written.text.len());
		self.emit(&written, now, &mut out);
		serde_json::from_slice(&out).ok()
	}

	/// `node` and its subtree in wire form.
	fn export(&self, node: &Node) -> Value {
		let mut out = Map::new();
		out.insert("id".into(), Value::String(node.id.to_string()));
		out.insert("k".into(), Value::String(node.kind.as_str().into()));
		if !node.props.is_empty() {
			out.insert("p".into(), Value::Object(node.props.clone()));
		}
		if !node.children.is_empty() {
			out.insert(
				"c".into(),
				self
					.children(node)
					.map(|child| self.export(child))
					.collect(),
			);
		}
		Value::Object(out)
	}

	/// Writes `node`'s subtree in wire form (what [`Document::subtree_wire`]
	/// gives, serialized) to `out` for a snapshot, its clocked ages
	/// advanced to surface clock `now` ([`Node::snapshot_age`]). Each
	/// child's subtree is copied from `memo` when its stamp has not moved
	/// since `memo` took it there: a snapshot of a long transcript
	/// serializes only the blocks that changed since the last one.
	pub(crate) fn write_wire(&self, node: &Node, now: u64, memo: &mut WireMemo, out: &mut Vec<u8>) {
		let mut head = Written::new(self.subtree_epoch(node));
		write_head(node, &mut head);
		self.emit(&head, now, out);
		if !node.children.is_empty() {
			out.extend_from_slice(b",\"c\":[");
			for (i, child) in self.children(node).enumerate() {
				if i > 0 {
					out.push(b',');
				}
				let written = match memo.last.remove(&*child.id) {
					Some(written) if written.subtree == self.subtree_epoch(child) => written,
					_ => {
						let mut written = Written::new(self.subtree_epoch(child));
						self.write_subtree(child, &mut written);
						written
					},
				};
				self.emit(&written, now, out);
				memo.fresh.insert(Arc::clone(&child.id), written);
			}
			out.push(b']');
		}
		out.push(b'}');
	}

	/// Serializes `node` and its subtree into `w`.
	fn write_subtree(&self, node: &Node, w: &mut Written) {
		write_head(node, w);
		if !node.children.is_empty() {
			w.text.extend_from_slice(b",\"c\":[");
			for (i, child) in self.children(node).enumerate() {
				if i > 0 {
					w.text.push(b',');
				}
				self.write_subtree(child, w);
			}
			w.text.push(b']');
		}
		w.text.push(b'}');
	}

	/// Appends `w`'s text to `out` with its clocked ages filled in at
	/// surface clock `now`.
	fn emit(&self, w: &Written, now: u64, out: &mut Vec<u8>) {
		let mut from = 0;
		for hole in &w.ages {
			out.extend_from_slice(&w.text[from..hole.at]);
			let age = self
				.nodes
				.get(&hole.node)
				.and_then(|node| node.snapshot_age(hole.key, now));
			debug_assert!(age.is_some(), "a written subtree keeps its clocked ages");
			let age = age.unwrap_or_default();
			out.extend_from_slice(age.format_into(&mut std::fmt::NumBuffer::new()).as_bytes());
			from = hole.at;
		}
		out.extend_from_slice(&w.text[from..]);
	}

	/// Ids of settled nodes in document order (for snapshots).
	pub(crate) fn settled_ids(&self) -> Vec<Arc<str>> {
		let mut out = Vec::new();
		if self.settled > 0 {
			self.walk(self.root(), &mut |node| {
				if node.settled {
					out.push(Arc::clone(&node.id));
				}
			});
		}
		out
	}

	/// Calls `f` on `node` and its subtree in document order.
	pub(crate) fn walk<'a>(&'a self, node: &'a Node, f: &mut impl FnMut(&'a Node)) {
		f(node);
		for child in self.children(node) {
			self.walk(child, f);
		}
	}

	/// Every node, cards' included, in no particular order.
	pub(crate) fn nodes(&self) -> impl Iterator<Item = &Node> {
		self.nodes.values().chain(self.cards.values())
	}

	/// Moves every arrival time `delta` ms later (the host clock's epoch was
	/// set after they arrived).
	pub(crate) fn rebase_clock(&mut self, delta: u64) {
		for node in self.nodes.values_mut().chain(self.cards.values_mut()) {
			node.received = node.received.saturating_add(delta);
			node.arrived = node.arrived.saturating_add(delta);
			for (_, at) in &mut node.nested {
				*at = at.saturating_add(delta);
			}
		}
	}

	/// The retention weight of the whole document.
	pub(crate) const fn weight(&self) -> usize {
		self.weight
	}

	/// Panics unless the index, the parent links, the child lists and the
	/// running counters agree.
	#[cfg(test)]
	pub(crate) fn check(&self) {
		let mut reached = 0;
		self.walk(self.root(), &mut |node| {
			reached += 1;
			for child in &node.children {
				assert_eq!(self.nodes[child].parent.as_deref(), Some(node.id()), "parent of {child}");
			}
			assert!(node.subtree >= node.version, "{} stamps", node.id);
			assert_eq!(self.overlays.contains(&node.id), node.blocking_overlay());
			assert_eq!(self.models.contains(&node.id), part::model(node));
		});
		assert_eq!(reached, self.nodes.len(), "every node is reachable from the root");
		assert!(self.overlays.iter().all(|id| self.nodes.contains_key(id)));
		assert!(self.models.iter().all(|id| self.nodes.contains_key(id)));
		let mut carded = 0;
		for host in self.nodes.values() {
			assert!(host.card.is_none() || host.props.contains_key(CARD), "{} card", host.id);
			let wired: Vec<String> = part_cards(host.kind, &host.props).map(|(p, _)| p).collect();
			for (part, _) in &host.parts {
				assert!(wired.iter().any(|w| **w == **part), "{} part {part} has a card", host.id);
			}
			let roots = host
				.card
				.iter()
				.chain(host.parts.iter().map(|(_, root)| root));
			for root in roots {
				let root = &self.cards[root];
				assert_eq!(root.parent.as_deref(), Some(host.id()), "parent of card {}", root.id);
				self.walk(root, &mut |node| {
					carded += 1;
					assert!(
						node.shadow && node.card.is_none() && node.parts.is_empty(),
						"{} is a plain card node",
						node.id
					);
					for child in &node.children {
						assert_eq!(self.cards[child].parent.as_deref(), Some(node.id()));
					}
					assert!(node.subtree >= node.version, "{} stamps", node.id);
					assert!(host.subtree >= node.subtree, "{} stamped after its host", node.id);
				});
			}
		}
		assert_eq!(carded, self.cards.len(), "every card node is reachable from its host");
		assert_eq!(
			self.weight,
			self
				.nodes
				.values()
				.chain(self.cards.values())
				.map(|n| n.weight)
				.sum::<usize>()
		);
		assert_eq!(self.settled, self.nodes.values().filter(|n| n.settled).count());
		if let Some(focus) = &self.focus {
			assert!(self.nodes.contains_key(focus), "focus {focus} exists");
		}
	}

	/// `x keep:true`: drops the live-only regions (`dock`, `layer`) and the
	/// focus; `main` stays.
	pub(crate) fn close(&mut self) {
		for region in ["dock", "layer"] {
			let is_region = self
				.nodes
				.get(region)
				.is_some_and(|n| n.parent.as_deref() == Some(&*self.root));
			if is_region {
				let root = Arc::clone(&self.root);
				self.detach(region, &root);
				self.unregister(region);
				self.touch(&root);
			}
		}
		if self.focus.take().is_some() {
			self.bump_doc();
		}
	}

	/// Hibernation: drops `layer` and any toast or overlay elsewhere outside
	/// `main` (none would ever be answered), the pending `reveal` and
	/// `scroll` requests and the suspension. Unlike [`Document::close`],
	/// `main`, `dock` and the focus stay: the pane keeps showing its
	/// transcript and its composer, editable locally.
	pub(crate) fn hibernate(&mut self) {
		let root = Arc::clone(&self.root);
		let mut doomed: Vec<(Arc<str>, Arc<str>)> = Vec::new();
		for region in self.root().children() {
			if &**region == "layer" {
				doomed.push((Arc::clone(region), Arc::clone(&root)));
			} else if &**region != "main" {
				self.transients(&self.nodes[region], &mut doomed);
			}
		}
		for (id, parent) in &doomed {
			self.detach(id, parent);
			self.unregister(id);
			self.touch(parent);
		}
		self.reveal = None;
		self.scroll = None;
		self.suspended = false;
		self.bump_doc();
	}

	/// The toasts and overlays (by kind or blocking role) in `node`'s
	/// subtree, outermost only, with their parents.
	fn transients(&self, node: &Node, out: &mut Vec<(Arc<str>, Arc<str>)>) {
		for child in self.children(node) {
			if matches!(child.kind, Kind::Toast | Kind::Overlay) || child.blocking_overlay() {
				out.push((Arc::clone(&child.id), Arc::clone(&node.id)));
			} else {
				self.transients(child, out);
			}
		}
	}

	/// Evicts the oldest child of `main` while it is settled (retention),
	/// returning its id, or `None` when it is not. Retention trims the
	/// transcript from its top only: a child newer than one still unsettled
	/// stays, so blocks still being built never cost the latest messages.
	pub(crate) fn evict_settled(&mut self) -> Option<Arc<str>> {
		let main = self.nodes.get("main")?;
		let victim = main
			.children
			.first()
			.filter(|id| self.nodes.get(*id).is_some_and(|n| n.settled))
			.cloned()?;
		let main_id = Arc::clone(&main.id);
		self.detach(&victim, &main_id);
		self.unregister(&victim);
		self.touch(&main_id);
		Some(victim)
	}

	/// Applies a frame's ops one by one; returns the rejected ones as
	/// `(op index, message)`. `now` is the surface clock (for `age` props).
	pub(crate) fn apply_frame(&mut self, ops: &[Value], now: u64) -> Vec<(usize, String)> {
		let mut errors = Vec::new();
		for (i, op) in ops.iter().enumerate() {
			if let Err(msg) = self.apply(op, now) {
				errors.push((i, msg));
			}
		}
		errors
	}

	/// Applies one op.
	fn apply(&mut self, op: &Value, now: u64) -> Result<(), String> {
		let args: &[Value] = op.as_array().map_or_default(Vec::as_slice);
		let arg = |i: usize| args.get(i);
		let name = match op {
			Value::Array(items) => items.first().and_then(Value::as_str),
			_ => None,
		};
		match name {
			Some("add") => self.op_add(arg(1), arg(2), arg(3), arg(4), now),
			Some("set") => {
				let id = self.node_id(arg(1))?;
				let Some(props) = arg(2).and_then(Value::as_object) else {
					return Err("set props must be an object".to_owned());
				};
				let node = self.nodes.get_mut(&id).expect("looked up");
				let mut chat_changed = false;
				for (key, value) in props {
					let old = if value.is_null() {
						node.props.shift_remove(key)
					} else {
						node.props.insert(key.clone(), value.clone())
					};
					node.stamp(key, old.as_ref(), now);
					node.arrived = now;
					chat_changed = chat_changed || part::ChatProps::changed(key, old.as_ref(), value);
					if key == "role" {
						let blocks = |v: Option<&Value>| {
							v.and_then(Value::as_str)
								.is_some_and(part::blocking_overlay_role)
						};
						match (blocks(old.as_ref()), blocks(Some(value))) {
							(false, true) => {
								self.overlays.insert(Arc::clone(&id));
							},
							(true, false) => {
								self.overlays.remove(&id);
							},
							_ => {},
						}
					}
				}
				if chat_changed {
					node.chat.refresh(&node.props);
				}
				if props.contains_key("role") || props.contains_key("composerPart") {
					if part::model(node) {
						self.models.insert(Arc::clone(&id));
					} else {
						self.models.remove(&id);
					}
				}
				self.reweigh(&id);
				self.unsettle(&id);
				self.touch(&id);
				let kind = self.nodes[&id].kind;
				if props.keys().any(|key| derives_cards(kind, key)) {
					self.sync_card(&id, self.stamp, now);
				}
				Ok(())
			},
			Some("text") => {
				let id = self.text_node(arg(1))?;
				let Some(text) = arg(3).and_then(Value::as_str) else {
					return Err("text must be a string".to_owned());
				};
				let node = self.nodes.get_mut(&id).expect("looked up");
				match arg(2).and_then(Value::as_str) {
					Some("append") => match node.props.get_mut("text") {
						Some(Value::String(current)) => current.push_str(text),
						_ => {
							node.props.insert("text".into(), Value::String(text.into()));
						},
					},
					Some("replace") => {
						node.props.insert("text".into(), Value::String(text.into()));
					},
					_ => {
						return Err(format!("unknown text mode {mode}", mode = js_str(arg(2))));
					},
				}
				node.arrived = now;
				self.reweigh(&id);
				self.unsettle(&id);
				self.touch(&id);
				Ok(())
			},
			Some("splice") => {
				let id = self.text_node(arg(1))?;
				let node = self.nodes.get_mut(&id).expect("looked up");
				let current = node
					.props
					.get("text")
					.and_then(Value::as_str)
					.unwrap_or_default();
				let units = current.encode_utf16().count();
				let (at, del) = (js_int(arg(2)), js_int(arg(3)));
				let range = match (at, del) {
					(Some(at), Some(del))
						if at >= 0
							&& del >= 0
							&& at
								.checked_add(del)
								.is_some_and(|end| end <= i64::try_from(units).unwrap_or(i64::MAX)) =>
					{
						usize::try_from(at).ok().zip(usize::try_from(del).ok())
					},
					_ => None,
				};
				let Some((at, del)) = range else {
					return Err(format!(
						"splice range {}+{} outside text of length {units}",
						js_str(arg(2)),
						js_str(arg(3))
					));
				};
				let (Some(start), Some(end)) =
					(utf16_to_byte(current, at), utf16_to_byte(current, at + del))
				else {
					return Err(format!("splice range {at}+{del} splits a surrogate pair"));
				};
				let insert = js_str(arg(4));
				let mut next = String::with_capacity(current.len() - (end - start) + insert.len());
				next.push_str(&current[..start]);
				next.push_str(&insert);
				next.push_str(&current[end..]);
				node.props.insert("text".into(), Value::String(next));
				node.arrived = now;
				self.reweigh(&id);
				self.unsettle(&id);
				self.touch(&id);
				Ok(())
			},
			Some("move") => self.op_move(arg(1), arg(2), arg(3)),
			Some("del") => {
				let id = self.node_id(arg(1))?;
				if id == self.root {
					return Err("cannot delete the root".to_owned());
				}
				let parent = self.nodes[&id].parent.clone().expect("not the root");
				self.detach(&id, &parent);
				self.unregister(&id);
				self.unsettle(&parent);
				self.touch(&parent);
				Ok(())
			},
			Some("settle") => {
				let id = self.node_id(arg(1))?;
				let node = self.nodes.get_mut(&id).expect("looked up");
				if !node.settled {
					node.settled = true;
					self.settled += 1;
				}
				self.touch(&id);
				Ok(())
			},
			Some("focus") => {
				let target = arg(1);
				let focus = if target.is_some_and(Value::is_null) {
					None
				} else {
					Some(self.node_id(target)?)
				};
				let field = focus.as_ref().is_some_and(|id| {
					matches!(self.nodes[id].kind, Kind::Editor | Kind::Input | Kind::Otp)
				});
				if !field {
					self.unfocused += 1;
				}
				if focus != self.focus || !field {
					self.focus = focus;
					self.bump_doc();
				}
				Ok(())
			},
			Some("reveal") => {
				let id = self.node_id(arg(1))?;
				let at = match arg(2).and_then(Value::as_str) {
					Some("start") => RevealAt::Start,
					Some("end") => RevealAt::End,
					_ => RevealAt::Nearest,
				};
				let serial = self.reveal.as_ref().map_or(1, |r| r.serial + 1);
				self.reveal = Some(Reveal { serial, id: id.to_string(), at });
				self.bump_doc();
				Ok(())
			},
			Some("scroll") => {
				let id = self.node_id(arg(1))?;
				let by = match arg(2).and_then(Value::as_str) {
					Some("line-up") => ScrollBy::LineUp,
					Some("line-down") => ScrollBy::LineDown,
					Some("page-up") => ScrollBy::PageUp,
					Some("page-down") => ScrollBy::PageDown,
					Some("start") => ScrollBy::Start,
					Some("end") => ScrollBy::End,
					_ => {
						return Err(format!("unknown scroll amount {amount}", amount = js_str(arg(2))));
					},
				};
				let (serial, steps) = match &self.scroll {
					Some(s) if s.by == by && *s.id == *id => (s.serial + 1, s.steps + 1),
					Some(s) => (s.serial + 1, 1),
					None => (1, 1),
				};
				self.scroll = Some(ScrollRequest { serial, id: id.to_string(), by, steps });
				self.bump_doc();
				Ok(())
			},
			Some("suspend") => {
				self.suspended = true;
				self.bump_doc();
				Ok(())
			},
			Some("resume") => {
				self.suspended = false;
				self.bump_doc();
				Ok(())
			},
			_ => {
				let first = match op {
					Value::Array(items) => js_str(items.first()),
					Value::String(s) => s
						.chars()
						.next()
						.map_or_else(|| "undefined".into(), String::from),
					_ => "undefined".into(),
				};
				Err(format!("unknown op {first}"))
			},
		}
	}

	/// `["add", id, parent, before, node]`.
	fn op_add(
		&mut self,
		id: Option<&Value>,
		parent: Option<&Value>,
		before: Option<&Value>,
		wire: Option<&Value>,
		now: u64,
	) -> Result<(), String> {
		let wire_id = wire.and_then(Value::as_object).and_then(|o| o.get("id"));
		if !js_strict_eq(wire_id, id) {
			return Err(format!(
				"add id {id} does not match node id {node}",
				id = js_str(id),
				node = js_str(wire_id)
			));
		}
		let parent = self.node_id(parent)?;
		let index = self.insert_index(&parent, before)?;
		let depth = self.depth(&parent) + 1;
		let mut built = Vec::new();
		let mut seen = std::collections::HashSet::new();
		let wire = wire.unwrap_or(&Value::Null);
		self.build(wire, &parent, depth, &mut seen, &mut built, now)?;
		let top = Arc::clone(&built[0].id);
		let hosts: Vec<Arc<str>> = built
			.iter()
			.filter(|node| node.props.keys().any(|key| derives_cards(node.kind, key)))
			.map(|node| Arc::clone(&node.id))
			.collect();
		self
			.nodes
			.get_mut(&parent)
			.expect("looked up")
			.children
			.insert(index, Arc::clone(&top));
		let stamp = self.next_stamp();
		for mut node in built {
			node.born = stamp;
			node.version = stamp;
			node.subtree = stamp;
			self.weight += node.weight;
			if node.blocking_overlay() {
				self.overlays.insert(Arc::clone(&node.id));
			}
			if part::model(&node) {
				self.models.insert(Arc::clone(&node.id));
			}
			self.nodes.insert(Arc::clone(&node.id), node);
		}
		for host in &hosts {
			self.sync_card(host, stamp, now);
		}
		self.unsettle(&parent);
		self.touch(&parent);
		Ok(())
	}

	/// `["move", id, parent, before]`.
	fn op_move(
		&mut self,
		id: Option<&Value>,
		parent: Option<&Value>,
		before: Option<&Value>,
	) -> Result<(), String> {
		let node = self.node_id(id)?;
		if node == self.root {
			return Err("cannot move the root".to_owned());
		}
		let target = self.node_id(parent)?;
		let mut at = Some(Arc::clone(&target));
		while let Some(current) = at.take() {
			if current == node {
				return Err(format!("cannot move {id} into its own subtree", id = js_str(id)));
			}
			at.clone_from(&self.nodes[&current].parent);
		}
		if js_strict_eq(before, id) {
			return Err("move before itself".to_owned());
		}
		if !before.is_some_and(Value::is_null) {
			let sibling_parent = before
				.and_then(Value::as_str)
				.and_then(|b| self.nodes.get(b))
				.and_then(|n| n.parent.as_deref());
			if sibling_parent != Some(&*target) {
				return Err(format!(
					"{before} is not a child of {parent}",
					before = js_str(before),
					parent = js_str(parent)
				));
			}
		}
		if self.depth(&target) + 1 + self.height(&node, MAX_DEPTH) > MAX_DEPTH {
			return Err(format!(
				"move of {node} exceeds the depth limit ({MAX_DEPTH})",
				node = node.as_ref()
			));
		}
		let old = self.nodes[&node].parent.clone().expect("not the root");
		self.detach(&node, &old);
		let index = self.insert_index(&target, before).expect("validated above");
		self
			.nodes
			.get_mut(&target)
			.expect("looked up")
			.children
			.insert(index, Arc::clone(&node));
		self.nodes.get_mut(&node).expect("looked up").parent = Some(Arc::clone(&target));
		self.unsettle(&old);
		self.unsettle(&node);
		self.touch(&old);
		self.touch(&target);
		self.touch(&node);
		Ok(())
	}

	/// Validates the wire subtree `wire` and appends its nodes (parents
	/// first) to `out`; nothing is registered.
	fn build(
		&self,
		wire: &Value,
		parent: &Arc<str>,
		depth: usize,
		seen: &mut std::collections::HashSet<Arc<str>>,
		out: &mut Vec<Node>,
		now: u64,
	) -> Result<(), String> {
		let object = wire.as_object();
		let field = |key: &str| object.and_then(|o| o.get(key));
		let id = match field("id") {
			Some(Value::String(id)) if !id.is_empty() => id.as_str(),
			_ => return Err("node without id".to_owned()),
		};
		let Some(kind) = field("k").and_then(Value::as_str).and_then(Kind::parse) else {
			return Err(format!("unknown kind {kind}", kind = js_str(field("k"))));
		};
		if self.nodes.contains_key(id) || seen.contains(id) {
			return Err(format!("duplicate id {id}"));
		}
		if self.nodes.len() + out.len() >= MAX_NODES {
			return Err(format!("surface node limit ({MAX_NODES}) reached"));
		}
		if depth > MAX_DEPTH {
			return Err(format!("{id} exceeds the depth limit ({MAX_DEPTH})"));
		}
		let id: Arc<str> = Arc::from(id);
		seen.insert(Arc::clone(&id));
		let mut props = Map::new();
		if let Some(Value::Object(p)) = field("p") {
			for (key, value) in p {
				if !value.is_null() {
					props.insert(key.clone(), value.clone());
				}
			}
		}
		let nested = props
			.iter()
			.filter(|(_, v)| v.get("age").is_some_and(Value::is_number))
			.map(|(k, _)| (k.clone(), now))
			.collect();
		let slot = out.len();
		let node = out.push_mut(Node {
			id: Arc::clone(&id),
			kind,
			chat: part::ChatProps::from_props(&props),
			props,
			children: Vec::new(),
			parent: Some(Arc::clone(parent)),
			born: 0,
			version: 0,
			subtree: 0,
			settled: false,
			received: now,
			arrived: now,
			nested,
			weight: 0,
			card: None,
			parts: Vec::new(),
			shadow: false,
		});
		node.weight = weight_of(node);
		match field("c") {
			None | Some(Value::Null | Value::Bool(false)) => {},
			Some(Value::Array(children)) => {
				for child in children {
					let child_slot = out.len();
					self.build(child, &id, depth + 1, seen, out, now)?;
					let child_id = Arc::clone(&out[child_slot].id);
					out[slot].children.push(child_id);
				}
			},
			Some(Value::String(s)) if s.is_empty() => {},
			Some(Value::Number(n)) if n.as_f64() == Some(0.0) => {},
			Some(_) => return Err("node without id".to_owned()),
		}
		Ok(())
	}

	/// Derives node `host`'s card and its parts' cards from its props as
	/// they are now (see the module docs), replacing the ones before. A
	/// card node equal to the one before under its id (kind, props and
	/// children) is kept with its stamps and clocks; the others get `stamp`,
	/// as does every node above a change.
	fn sync_card(&mut self, host: &Arc<str>, stamp: u64, now: u64) {
		let mut old = HashMap::new();
		let node = self.nodes.get_mut(host).expect("looked up");
		let (card, parts) = (node.card.take(), std::mem::take(&mut node.parts));
		for root in card.iter().chain(parts.iter().map(|(_, root)| root)) {
			self.take_card(root, &mut old);
		}
		let depth = self.depth(host) + 1;
		let node = &self.nodes[host];
		let mut built = Vec::new();
		let card = node.props.get(CARD).and_then(|wire| {
			let id = card_id(host, None);
			let at = built.len();
			card_nodes(wire, host, Arc::clone(&id), depth, now, &mut built);
			(built.len() > at).then_some(id)
		});
		let mut parts = Vec::new();
		for (part, wire) in part_cards(node.kind, &node.props) {
			let id = card_id(host, Some(&part));
			let at = built.len();
			card_nodes(wire, host, Arc::clone(&id), depth, now, &mut built);
			if built.len() > at {
				parts.push((part.into_boxed_str(), id));
			}
		}
		// Children follow their parent in `built` (each tree after the one
		// before): backwards, every child is stamped before its parent looks
		// at it.
		let mut stamped: HashMap<Arc<str>, u64> = HashMap::with_capacity(built.len());
		for node in built.iter_mut().rev() {
			let kept = old.get(&node.id).is_some_and(|o: &Node| {
				o.kind == node.kind && o.props == node.props && o.children == node.children
			});
			if kept {
				*node = old.remove(&node.id).expect("looked up");
			} else {
				node.born = stamp;
				node.version = stamp;
			}
			if !kept || node.children.iter().any(|c| stamped.get(c) == Some(&stamp)) {
				node.subtree = stamp;
			}
			stamped.insert(Arc::clone(&node.id), node.subtree);
		}
		for node in built {
			self.weight += node.weight;
			self.cards.insert(Arc::clone(&node.id), node);
		}
		let node = self.nodes.get_mut(host).expect("looked up");
		node.card = card;
		node.parts = parts;
	}

	/// Takes card node `id` and its subtree out of the index into `out`.
	fn take_card(&mut self, id: &str, out: &mut HashMap<Arc<str>, Node>) {
		let Some((key, node)) = self.cards.remove_entry(id) else {
			return;
		};
		self.weight -= node.weight;
		for child in &node.children {
			self.take_card(child, out);
		}
		out.insert(key, node);
	}

	/// The id of the node an op names, or the reference applier's
	/// `unknown id` error.
	fn node_id(&self, id: Option<&Value>) -> Result<Arc<str>, String> {
		id.and_then(Value::as_str)
			.and_then(|id| self.nodes.get_key_value(id))
			.map(|(key, _)| Arc::clone(key))
			.ok_or_else(|| format!("unknown id {id}", id = js_str(id)))
	}

	/// [`Document::node_id`] for a node with primary text.
	fn text_node(&self, id: Option<&Value>) -> Result<Arc<str>, String> {
		let key = self.node_id(id)?;
		let kind = self.nodes[&key].kind;
		if !kind.has_text() {
			return Err(format!(
				"{key} ({kind}) has no primary text",
				key = key.as_ref(),
				kind = kind.as_str()
			));
		}
		Ok(key)
	}

	/// Where a child inserted before `before` goes in `parent`.
	fn insert_index(&self, parent: &Arc<str>, before: Option<&Value>) -> Result<usize, String> {
		if before.is_some_and(Value::is_null) {
			return Ok(self.nodes[parent].children.len());
		}
		let sibling = before
			.and_then(Value::as_str)
			.and_then(|b| self.nodes.get(b));
		match sibling {
			Some(sibling) if sibling.parent.as_deref() == Some(&**parent) => Ok(self.nodes[parent]
				.children
				.iter()
				.position(|c| *c == sibling.id)
				.expect("a child of its parent")),
			_ => Err(format!(
				"{before} is not a child of {parent}",
				before = js_str(before),
				parent = parent.as_ref()
			)),
		}
	}

	/// How far below the root `id` sits (the root is 0).
	fn depth(&self, id: &str) -> usize {
		let mut depth = 0;
		let mut at = self.nodes.get(id).and_then(|n| n.parent.clone());
		while let Some(parent) = at {
			depth += 1;
			at = self.nodes.get(&parent).and_then(|n| n.parent.clone());
		}
		depth
	}

	/// Levels in `id`'s subtree (1 for a leaf), counting no further than
	/// `limit + 1`.
	fn height(&self, id: &str, limit: usize) -> usize {
		let Some(node) = self.nodes.get(id) else {
			return 0;
		};
		if limit == 0 {
			return 1;
		}
		1 + node
			.children
			.iter()
			.map(|c| self.height(c, limit - 1))
			.max()
			.unwrap_or(0)
	}

	/// Takes `id` out of `parent`'s child list.
	fn detach(&mut self, id: &str, parent: &str) {
		if let Some(parent) = self.nodes.get_mut(parent)
			&& let Some(at) = parent.children.iter().position(|c| &**c == id)
		{
			parent.children.remove(at);
		}
	}

	/// Drops `id` and its subtree from the index (settle hints and focus
	/// with them).
	fn unregister(&mut self, id: &str) {
		let Some(node) = self.nodes.remove(id) else {
			return;
		};
		self.weight -= node.weight;
		if !self.overlays.is_empty() && node.blocking_overlay() {
			self.overlays.remove(id);
		}
		if !self.models.is_empty() {
			self.models.remove(id);
		}
		if node.settled {
			self.settled -= 1;
		}
		if self.focus.as_deref() == Some(id) {
			self.focus = None;
		}
		for root in node
			.card
			.iter()
			.chain(node.parts.iter().map(|(_, root)| root))
		{
			self.take_card(root, &mut HashMap::new());
		}
		for child in &node.children {
			self.unregister(child);
		}
	}

	/// Clears the settle hint of `id` and every ancestor.
	fn unsettle(&mut self, id: &str) {
		if self.settled == 0 {
			return;
		}
		let mut at: Option<Arc<str>> = self.nodes.get_key_value(id).map(|(k, _)| Arc::clone(k));
		while let Some(current) = at.take() {
			let node = self.nodes.get_mut(&current).expect("an indexed ancestor");
			if node.settled {
				node.settled = false;
				self.settled -= 1;
			}
			at.clone_from(&node.parent);
		}
	}

	/// Stamps `id`'s version and the subtree stamp of it and its ancestors.
	fn touch(&mut self, id: &str) {
		let stamp = self.next_stamp();
		self.version = stamp;
		let Some(node) = self.nodes.get_mut(id) else {
			return;
		};
		node.version = stamp;
		node.subtree = stamp;
		let mut at = node.parent.clone();
		while let Some(current) = at.take() {
			let node = self.nodes.get_mut(&current).expect("an indexed ancestor");
			node.subtree = stamp;
			at.clone_from(&node.parent);
		}
	}

	const fn next_stamp(&mut self) -> u64 {
		self.stamp = self
			.stamp
			.checked_add(1)
			.expect("document revisions exhausted");
		self.stamp
	}

	/// Stamps the document for a change outside the nodes (focus, reveal,
	/// suspension, paging).
	pub(crate) const fn bump_doc(&mut self) {
		self.version = self.next_stamp();
	}

	/// Recomputes `id`'s retention weight after its props changed.
	fn reweigh(&mut self, id: &str) {
		let node = self.nodes.get_mut(id).expect("looked up");
		let weight = weight_of(node);
		self.weight = self.weight - node.weight + weight;
		node.weight = weight;
	}
}

/// What the last snapshot serialized of a document's blocks (the children
/// of its root's children: `main`'s transcript blocks, the dock's rows) by
/// id, for the next one to copy those whose stamps have not moved
/// ([`Document::write_wire`]). Holds about as many bytes as their JSON.
#[derive(Default)]
pub(crate) struct WireMemo {
	/// Written by the snapshot in progress.
	fresh: HashMap<Arc<str>, Written>,
	/// Written by the last one: what the one in progress does not take
	/// again is gone from the document.
	last:  HashMap<Arc<str>, Written>,
}

impl WireMemo {
	/// Ends a snapshot: the blocks it did not write are dropped.
	pub(crate) fn finish(&mut self) {
		self.last = std::mem::take(&mut self.fresh);
	}
}

/// A subtree serialized for a snapshot: its wire JSON without the values of
/// its clocked ages, which depend on when the snapshot is taken.
struct Written {
	/// The subtree's stamp when serialized.
	subtree: EpochId,
	/// The JSON, each age's value left out.
	text:    Vec<u8>,
	/// The ages left out, in text order.
	ages:    Vec<Hole>,
}

impl Written {
	/// Nothing written yet of this subtree.
	const fn new(subtree: EpochId) -> Self {
		Self { subtree, text: Vec::new(), ages: Vec::new() }
	}
}

/// A clocked age a [`Written`] subtree leaves out.
struct Hole {
	/// Where its value goes in the text.
	at:   usize,
	/// The node holding it.
	node: Arc<str>,
	/// The object prop holding it ([`AGENT_AGES`]); `None`: the node's own
	/// `age`.
	key:  Option<&'static str>,
}

/// Writes `node`'s wire object up to its children into `w`:
/// `{"id":…,"k":…,"p":{…}` (props left out when empty), its clocked ages as
/// holes. A stopped `elapsed` shows `stopped` whatever its age, so its age
/// goes as sent: the snapshot stays the same bytes while the clock runs.
fn write_head(node: &Node, w: &mut Written) {
	w.text.extend_from_slice(b"{\"id\":");
	write_str(&mut w.text, &node.id);
	w.text.extend_from_slice(b",\"k\":");
	write_str(&mut w.text, node.kind.as_str());
	if node.props.is_empty() {
		return;
	}
	w.text.extend_from_slice(b",\"p\":{");
	let stopped =
		node.kind == Kind::Elapsed && node.props.get("stopped").is_some_and(Value::is_number);
	for (i, (key, value)) in node.props.iter().enumerate() {
		if i > 0 {
			w.text.push(b',');
		}
		write_str(&mut w.text, key);
		w.text.push(b':');
		let nested = (node.kind == Kind::Agent)
			.then(|| AGENT_AGES.into_iter().find(|k| *k == key.as_str()))
			.flatten()
			.zip(value.as_object())
			.filter(|(_, inner)| inner.get("age").is_some_and(Value::is_number));
		if key == "age" && node.kind.clocks_age() && !stopped && value.is_number() {
			w.ages
				.push(Hole { at: w.text.len(), node: Arc::clone(&node.id), key: None });
		} else if let Some((key, inner)) = nested {
			w.text.push(b'{');
			for (j, (k, v)) in inner.iter().enumerate() {
				if j > 0 {
					w.text.push(b',');
				}
				write_str(&mut w.text, k);
				w.text.push(b':');
				if k == "age" {
					w.ages.push(Hole {
						at:   w.text.len(),
						node: Arc::clone(&node.id),
						key:  Some(key),
					});
				} else {
					write_json(&mut w.text, v);
				}
			}
			w.text.push(b'}');
		} else {
			write_json(&mut w.text, value);
		}
	}
	w.text.push(b'}');
}

/// The id of the root of node `host`'s card, or of its part `part`'s
/// (`src::folds.0::hovercard`); its descendants' ids add `/<index>` for
/// each step down (`pill::hovercard/0/2`).
fn card_id(host: &str, part: Option<&str>) -> Arc<str> {
	match part {
		Some(part) => Arc::from(format!("{host}::{part}::{CARD}")),
		None => Arc::from(format!("{host}::{CARD}")),
	}
}

/// Whether a `set` of prop `key` on a node of kind `kind` may change its
/// cards (see the module docs).
fn derives_cards(kind: Kind, key: &str) -> bool {
	if key == CARD {
		return true;
	}
	part_array(kind) == Some(key)
}

/// The parts of a node of kind `kind` with props `props` that carry a card
/// tree, with the tree: `folds.{i}` for code or `marks.{i}` for markdown,
/// the first [`MAX_PART_CARDS`] entries with a `hovercard`.
fn part_cards(kind: Kind, props: &Map<String, Value>) -> impl Iterator<Item = (String, &Value)> {
	part_array(kind)
		.and_then(|key| Some((key, props.get(key)?.as_array()?)))
		.into_iter()
		.flat_map(|(key, items)| {
			items.iter().enumerate().filter_map(move |(i, item)| {
				let card = item.get(CARD).filter(|card| !card.is_null())?;
				Some((format!("{key}.{i}"), card))
			})
		})
		.take(MAX_PART_CARDS)
}

const fn part_array(kind: Kind) -> Option<&'static str> {
	match kind {
		Kind::Code => Some(FOLDS),
		Kind::Md => Some(MARKS),
		_ => None,
	}
}

/// Appends card tree `wire` (`{k, p?, c?}`; `id` and `key` are ignored)
/// as node `id` under `parent`, its descendants after it, to `out`. What
/// is no node (no known kind, not an object), too deep or past
/// [`MAX_CARD_NODES`] is left out with its subtree; a left-out child keeps
/// its index in its siblings' ids.
fn card_nodes(
	wire: &Value,
	parent: &Arc<str>,
	id: Arc<str>,
	depth: usize,
	now: u64,
	out: &mut Vec<Node>,
) {
	if depth > MAX_DEPTH || out.len() >= MAX_CARD_NODES {
		return;
	}
	let Some(object) = wire.as_object() else {
		return;
	};
	let Some(kind) = object
		.get("k")
		.and_then(Value::as_str)
		.and_then(Kind::parse)
	else {
		return;
	};
	let props: Map<String, Value> = match object.get("p") {
		Some(Value::Object(p)) => p
			.iter()
			.filter(|(_, v)| !v.is_null())
			.map(|(k, v)| (k.clone(), v.clone()))
			.collect(),
		_ => Map::new(),
	};
	let nested = props
		.iter()
		.filter(|(_, v)| v.get("age").is_some_and(Value::is_number))
		.map(|(k, _)| (k.clone(), now))
		.collect();
	let slot = out.len();
	let node = out.push_mut(Node {
		id: Arc::clone(&id),
		kind,
		chat: part::ChatProps::from_props(&props),
		props,
		children: Vec::new(),
		parent: Some(Arc::clone(parent)),
		born: 0,
		version: 0,
		subtree: 0,
		settled: false,
		received: now,
		arrived: now,
		nested,
		weight: 0,
		card: None,
		parts: Vec::new(),
		shadow: true,
	});
	node.weight = weight_of(node);
	let Some(Value::Array(children)) = object.get("c") else {
		return;
	};
	for (i, child) in children.iter().enumerate() {
		let child_id: Arc<str> = Arc::from(format!("{id}/{i}"));
		let at = out.len();
		card_nodes(child, &id, Arc::clone(&child_id), depth + 1, now, out);
		if out.len() > at {
			out[slot].children.push(child_id);
		}
	}
}

/// Appends `value` as JSON.
fn write_json(out: &mut Vec<u8>, value: &Value) {
	serde_json::to_writer(out, value).expect("JSON values serialize into memory");
}

/// Appends `s` as a JSON string.
fn write_str(out: &mut Vec<u8>, s: &str) {
	serde_json::to_writer(out, s).expect("strings serialize into memory");
}

/// The retention weight of a node's own state.
fn weight_of(node: &Node) -> usize {
	NODE_OVERHEAD
		+ node.id.len()
		+ node.role().map_or(0, str::len)
		+ node
			.props
			.iter()
			.map(|(k, v)| k.len() + value_weight(v))
			.sum::<usize>()
}

/// Bytes a JSON value takes, roughly.
fn value_weight(value: &Value) -> usize {
	match value {
		Value::Null | Value::Bool(_) | Value::Number(_) => 16,
		Value::String(s) => 24 + s.len(),
		Value::Array(items) => 24 + items.iter().map(value_weight).sum::<usize>(),
		Value::Object(map) => {
			48 + map
				.iter()
				.map(|(k, v)| 24 + k.len() + value_weight(v))
				.sum::<usize>()
		},
	}
}

/// The byte offset of UTF-16 offset `units` in `text`, `None` inside a
/// surrogate pair or past the end: there the offset rounds down to where the
/// unit before it does, which never happens on a boundary.
fn utf16_to_byte(text: &str, units: usize) -> Option<usize> {
	let at = text.unit_offset::<u16>(units);
	(units == 0 || text.unit_offset::<u16>(units - 1) != at).then_some(at)
}

/// JavaScript's `String(value)` for a JSON value, `"undefined"` for a
/// missing one: the reference applier interpolates op arguments this way.
pub(crate) fn js_str(value: Option<&Value>) -> String {
	match value {
		None => "undefined".into(),
		Some(Value::Null) => "null".into(),
		Some(Value::Bool(b)) => b.to_string(),
		Some(Value::Number(n)) => js_number(n),
		Some(Value::String(s)) => s.clone(),
		Some(Value::Array(items)) => items
			.iter()
			.map(|item| {
				if item.is_null() {
					String::new()
				} else {
					js_str(Some(item))
				}
			})
			.collect::<Vec<_>>()
			.join(","),
		Some(Value::Object(_)) => "[object Object]".into(),
	}
}

/// A JSON number as JavaScript prints it (`5`, not `5.0`).
fn js_number(n: &serde_json::Number) -> String {
	if let Some(i) = n.as_i64() {
		return i.to_string();
	}
	if let Some(u) = n.as_u64() {
		return u.to_string();
	}
	let f = n.as_f64().unwrap_or(f64::NAN);
	if f.fract() == 0.0 && f.abs() < 1e21 {
		format!("{f:.0}")
	} else {
		f.to_string()
	}
}

/// A JSON number that is an integer (`Number.isInteger`), as `i64`.
fn js_int(value: Option<&Value>) -> Option<i64> {
	let n = value?.as_number()?;
	if let Some(i) = n.as_i64() {
		return Some(i);
	}
	let f = n.as_f64()?;
	if f.fract() != 0.0 || !f.is_finite() {
		return None;
	}
	// Out-of-range integers can't address any text: saturate.
	#[allow(clippy::cast_possible_truncation, reason = "integral, saturating")]
	Some(f as i64)
}

/// JavaScript's `===` between two JSON values (objects and arrays are
/// never equal, having no shared identity).
fn js_strict_eq(a: Option<&Value>, b: Option<&Value>) -> bool {
	match (a, b) {
		(None, None) => true,
		(Some(Value::Null), Some(Value::Null)) => true,
		(Some(Value::Bool(a)), Some(Value::Bool(b))) => a == b,
		(Some(Value::Number(a)), Some(Value::Number(b))) => a.as_f64() == b.as_f64(),
		(Some(Value::String(a)), Some(Value::String(b))) => a == b,
		_ => false,
	}
}
