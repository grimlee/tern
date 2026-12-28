//! Keyed list selection ([`Selection`]), how a click combines with a
//! selection ([`SelectMode`]: a list's or a grid's) and type-to-select
//! ([`TypeAhead`]), for lists whose rows an engine virtual container mounts
//! (`stencil_ui::Document::set_uniform_items`).
//!
//! A list's row press picks through both, so every list answers ⇧ and ⌘
//! (Ctrl) the same way:
//!
//! ```ignore
//! selection.click(key, &order, SelectMode::of(ev.mods));
//! ```

use std::{borrow::Borrow, collections::HashSet, convert::Infallible, hash::Hash};

use stencil_ui::{Document, Modifiers, NodeId, RetainedComponent, Sheet, Tag, sheet};

/// The `data-component` identity of a [`SelectionHost`] list root.
pub const SELECTION_HOST: &str = "selection";

/// The [`SelectionHost`] component sheet (`:host`).
pub const SELECTION_SHEET: Sheet = sheet!("kit-selection.css", "../../styles/selection.css");

/// Retained host wrapper for selectable list containers styled via
/// [`SELECTION_SHEET`].
pub struct SelectionHost;

impl RetainedComponent for SelectionHost {
	type Action = Infallible;
	type Props<'a> = ();
	type State = ();

	const SHEET: Option<(&'static str, &'static Sheet)> = Some((SELECTION_HOST, &SELECTION_SHEET));

	fn mount(doc: &mut Document, parent: NodeId, _: ()) -> (NodeId, ()) {
		let root = doc.create(Tag::Div);
		doc.append(parent, root);
		(root, ())
	}

	fn patch(_: &mut Document, _: NodeId, _: &mut (), _: ()) {}
}

/// Type-ahead reset after the last key, in ms.
pub const TYPE_AHEAD_MS: f64 = 800.0;

/// How a click combines with a selection: a list's ([`Selection::click`])
/// or a grid's cells.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SelectMode {
	/// Replace it (plain click).
	#[default]
	Replace,
	/// Extend the range from the anchor (⇧).
	Extend,
	/// Add or remove (⌘, Ctrl on PCs).
	Toggle,
}

impl SelectMode {
	/// The mode a pointer press with `mods` asks for (⇧ extends, the
	/// primary or secondary key toggles; ⇧ wins).
	pub const fn of(mods: Modifiers) -> Self {
		if mods.shift {
			Self::Extend
		} else if mods.primary || mods.secondary {
			Self::Toggle
		} else {
			Self::Replace
		}
	}
}

/// Selection by stable key, independent of row insertion and reordering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection<K: Eq + Hash + Clone> {
	cursor: Option<K>,
	anchor: Option<K>,
	picked: HashSet<K>,
}

impl<K: Eq + Hash + Clone> Default for Selection<K> {
	fn default() -> Self {
		Self::new()
	}
}

impl<K: Eq + Hash + Clone> Selection<K> {
	/// Creates an empty selection.
	pub fn new() -> Self {
		Self { cursor: None, anchor: None, picked: HashSet::new() }
	}

	/// Returns the focused key.
	pub const fn cursor(&self) -> Option<&K> {
		self.cursor.as_ref()
	}

	/// Returns the range anchor.
	pub const fn anchor(&self) -> Option<&K> {
		self.anchor.as_ref()
	}

	/// Moves the cursor without changing the selected keys or anchor.
	pub fn set_cursor(&mut self, key: K) {
		self.cursor = Some(key);
	}

	/// Selects only this key and makes it the cursor and anchor.
	pub fn select_only(&mut self, key: K) {
		self.picked.clear();
		self.picked.insert(key.clone());
		self.anchor = Some(key.clone());
		self.cursor = Some(key);
	}

	/// Toggles a key and makes it the cursor and anchor.
	pub fn toggle(&mut self, key: K) {
		if !self.picked.remove(&key) {
			self.picked.insert(key.clone());
		}
		self.anchor = Some(key.clone());
		self.cursor = Some(key);
	}

	/// Replaces the selection with the inclusive range in `order`.
	pub fn extend_to(&mut self, key: K, order: &[K]) {
		let Some(to) = order.iter().position(|k| k == &key) else {
			return;
		};
		let from = if let Some(from) = self
			.anchor
			.as_ref()
			.and_then(|anchor| order.iter().position(|k| k == anchor))
		{
			from
		} else {
			self.anchor = Some(key.clone());
			to
		};
		self.picked.clear();
		self
			.picked
			.extend(order[from.min(to)..=from.max(to)].iter().cloned());
		self.cursor = Some(key);
	}

	/// Applies a click on `key` as `mode` asks: selects it alone, extends
	/// the range from the anchor to it in `order` ([`Self::extend_to`]), or
	/// toggles it. The cursor moves to `key`.
	pub fn click(&mut self, key: K, order: &[K], mode: SelectMode) {
		match mode {
			SelectMode::Replace => self.select_only(key),
			SelectMode::Extend => self.extend_to(key, order),
			SelectMode::Toggle => self.toggle(key),
		}
	}

	/// Selects every key in the supplied order.
	pub fn select_all(&mut self, order: &[K]) {
		self.picked.clear();
		self.picked.extend(order.iter().cloned());
	}

	/// Selects only the cursor, or clears the selection without a cursor.
	pub fn clear_to_cursor(&mut self) {
		self.picked.clear();
		if let Some(key) = &self.cursor {
			self.picked.insert(key.clone());
		}
		self.anchor = self.cursor.clone();
	}

	/// Replaces the selected keys, cursor and anchor.
	pub fn reset(
		&mut self,
		keys: impl IntoIterator<Item = K>,
		cursor: Option<K>,
		anchor: Option<K>,
	) {
		self.picked = keys.into_iter().collect();
		self.cursor = cursor;
		self.anchor = anchor;
	}

	/// Removes all keys, including cursor and anchor.
	pub fn clear(&mut self) {
		self.picked.clear();
		self.cursor = None;
		self.anchor = None;
	}

	/// Reports whether a key is selected.
	pub fn contains<Q: Eq + Hash + ?Sized>(&self, key: &Q) -> bool
	where
		K: Borrow<Q>,
	{
		self.picked.contains(key)
	}

	/// Iterates selected keys in unspecified order.
	pub fn iter(&self) -> impl Iterator<Item = &K> {
		self.picked.iter()
	}

	/// Iterates selected keys in `order`, omitting keys absent from it.
	pub fn iter_ordered<'a>(&'a self, order: &'a [K]) -> impl Iterator<Item = &'a K> + 'a {
		order.iter().filter(|key| self.picked.contains(*key))
	}

	/// Returns the number of selected keys.
	pub fn len(&self) -> usize {
		self.picked.len()
	}

	/// Reports whether there are no selected keys.
	pub fn is_empty(&self) -> bool {
		self.picked.is_empty()
	}

	/// Removes deleted keys and moves a deleted cursor or anchor to `previous`.
	pub fn splice(&mut self, removed: &[K], previous: Option<K>) {
		for key in removed {
			self.picked.remove(key);
		}
		if self
			.cursor
			.as_ref()
			.is_some_and(|key| removed.contains(key))
		{
			self.cursor = previous.clone();
		}
		if self
			.anchor
			.as_ref()
			.is_some_and(|key| removed.contains(key))
		{
			self.anchor = previous;
		}
	}

	/// Drops keys that no longer exist, including a missing cursor or anchor.
	pub fn retain(&mut self, mut keep: impl FnMut(&K) -> bool) {
		self.picked.retain(&mut keep);
		if self.cursor.as_ref().is_some_and(|key| !keep(key)) {
			self.cursor = None;
		}
		if self.anchor.as_ref().is_some_and(|key| !keep(key)) {
			self.anchor = None;
		}
	}
}

/// Type-to-select: typed characters collect in a buffer that resets
/// [`TYPE_AHEAD_MS`] after the last one.
///
/// Times are document ms (`Document::now`); the caller wakes itself at
/// [`TypeAhead::deadline`] (`Document::wake_at`) to [`TypeAhead::expire`] it.
#[derive(Clone, Debug, Default)]
pub struct TypeAhead {
	/// The typed characters, as typed.
	buffer:   String,
	/// When the buffer resets.
	deadline: Option<f64>,
}

impl TypeAhead {
	/// An empty buffer.
	pub const fn new() -> Self {
		Self { buffer: String::new(), deadline: None }
	}

	/// Appends `ch` typed at `now` (starting over when the last key is older
	/// than [`TYPE_AHEAD_MS`]); returns the buffer.
	pub fn push(&mut self, ch: char, now: f64) -> &str {
		self.expire(now);
		self.buffer.push(ch);
		self.deadline = Some(now + TYPE_AHEAD_MS);
		&self.buffer
	}

	/// The buffer.
	pub fn buffer(&self) -> &str {
		&self.buffer
	}

	/// When the buffer resets (none while empty).
	pub const fn deadline(&self) -> Option<f64> {
		self.deadline
	}

	/// Clears the buffer once `now` reaches the deadline; returns whether it
	/// did.
	pub fn expire(&mut self, now: f64) -> bool {
		if self.deadline.is_some_and(|at| now >= at) {
			self.clear();
			return true;
		}
		false
	}

	/// Empties the buffer.
	pub fn clear(&mut self) {
		self.buffer.clear();
		self.deadline = None;
	}

	/// Whether the buffer is one character, possibly repeated (`c`, `ccc`):
	/// each press moves on to the next row starting with it.
	pub fn is_cycle(&self) -> bool {
		let mut chars = self.buffer.chars();
		chars.next().is_some_and(|c| {
			chars.all(|d| stencil_i18n::search_lowercase(d).eq(stencil_i18n::search_lowercase(c)))
		})
	}

	/// The next of `rows` rows whose name (`name_of(row)`) starts with the
	/// buffer, case-insensitively, searching from `from` and wrapping (Finder
	/// semantics): a cycling buffer ([`TypeAhead::is_cycle`]) matches its one
	/// character and starts after `from`, others start at `from` itself.
	pub fn find<'n>(
		&self,
		rows: usize,
		from: usize,
		mut name_of: impl FnMut(usize) -> &'n str,
	) -> Option<usize> {
		let first = self.buffer.chars().next()?;
		let cycle = self.is_cycle();
		let prefix = if cycle {
			&self.buffer[..first.len_utf8()]
		} else {
			self.buffer.as_str()
		};
		if rows == 0 {
			return None;
		}
		let from = if from < rows { from } else { 0 };
		let skip = usize::from(cycle);
		(0..rows)
			.map(|k| (from + skip + k) % rows)
			.find(|&row| starts_with_folded(name_of(row), prefix))
	}
}

/// Whether `name` starts with `prefix`, comparing lowercase forms.
fn starts_with_folded(name: &str, prefix: &str) -> bool {
	let mut name = name.chars().flat_map(stencil_i18n::search_lowercase);
	prefix
		.chars()
		.flat_map(stencil_i18n::search_lowercase)
		.all(|p| name.next() == Some(p))
}

#[cfg(test)]
mod tests {
	use super::{Selection, TypeAhead};

	#[test]
	fn keyed_range_survives_reordering() {
		let mut s = Selection::new();
		let keys = ["a", "b", "c"];
		s.select_only("a");
		s.extend_to("c", &keys);
		assert_eq!(s.len(), 3);
		s.extend_to("b", &["c", "a", "b"]);
		assert!(s.contains(&"a") && s.contains(&"b") && !s.contains(&"c"));
		s.retain(|k| *k != "a");
		assert_eq!(s.anchor(), None);
		assert_eq!(s.cursor(), Some(&"b"));
	}

	#[test]
	fn stale_anchor_is_repaired_and_selection_iterates_in_order() {
		let mut s = Selection::new();
		s.select_only("removed");
		s.extend_to("b", &["a", "b", "c"]);
		assert_eq!(s.anchor(), Some(&"b"));
		s.extend_to("c", &["a", "b", "c"]);
		assert_eq!(
			s.iter_ordered(&["c", "a", "b"])
				.copied()
				.collect::<Vec<_>>(),
			vec!["c", "b"]
		);
		assert_eq!(s.iter_ordered(&["b"]).copied().collect::<Vec<_>>(), vec!["b"]);

		s.retain(|key| *key != "b");
		assert_eq!(s.anchor(), None);
		s.extend_to("a", &["a", "c"]);
		assert_eq!(s.anchor(), Some(&"a"));
		assert_eq!(s.iter_ordered(&["a", "c"]).copied().collect::<Vec<_>>(), vec!["a"]);
	}

	#[test]
	fn turkish_type_ahead_cycles_and_matches_prefixes() {
		stencil_i18n::with_locale(stencil_i18n::Locale::parse("tr").unwrap(), || {
			let names = ["İzmir", "Ankara", "Işık"];
			let mut typed = TypeAhead::new();
			typed.push('ı', 0.0);
			assert_eq!(typed.find(names.len(), 0, |i| names[i]), Some(2));
			typed.push('ş', 50.0);
			assert_eq!(typed.find(names.len(), 0, |i| names[i]), Some(2));
			typed.push('i', 2000.0);
			typed.push('İ', 2010.0);
			assert_eq!(typed.find(names.len(), 2, |i| names[i]), Some(0));
		});
	}

	#[test]
	fn type_ahead_cycles_repeated_chars_and_resets() {
		let names = ["Cargo.toml", "crates", "docs", "cc.rs", "Cleanup"];
		let name = |row: usize| names[row];
		let mut t = TypeAhead::new();
		t.push('c', 0.0);
		assert_eq!(t.find(5, 0, name), Some(1), "one char starts after the cursor");
		t.push('c', 100.0);
		assert!(t.is_cycle());
		assert_eq!(t.find(5, 1, name), Some(3));
		t.push('C', 200.0);
		assert_eq!(t.find(5, 3, name), Some(4), "case folds");
		assert_eq!(t.find(5, 4, name), Some(0), "wraps");
		assert_eq!(t.deadline(), Some(1000.0));
		assert!(!t.expire(999.0));
		t.push('r', 900.0);
		assert_eq!(t.buffer(), "ccCr");
		assert!(!t.is_cycle());
		assert_eq!(t.find(5, 0, name), None);
		t.push('c', 2000.0);
		t.push('r', 2100.0);
		assert_eq!(t.buffer(), "cr", "a pause starts over");
		assert_eq!(t.find(5, 1, name), Some(1), "multi-char matches include the cursor");
		assert!(t.expire(2900.0));
		assert_eq!(t.find(5, 0, name), None, "empty finds nothing");
	}
}
