//! [`Vars`]: the custom properties in scope for an element.
//!
//! Most of a document's variables come from a few elements (`:root`, a
//! theme's scope) and the elements below them declare a handful each. A
//! map is a flat `base` shared by everything under the element that built
//! it plus a `delta`: what elements between there and here declared over
//! it. An element declaring a few variables then builds, checks, compares
//! and drops its map in time of the delta, not of every variable in scope;
//! a delta outgrowing half its base is folded into a new base
//! ([`Vars::with`]). An element whose map was such a base keeps it when it
//! rebuilds (a theme flip changing a few of `:root`'s variables): the maps
//! below still share it, and their checks stay in time of their deltas.
//!
//! Both tables file a name under one hash ([`hash`]), computed once per
//! lookup of both.

use std::{
	cell::RefCell,
	hash::{BuildHasher, Hash, Hasher},
	rc::{Rc, Weak},
};

use hashbrown::{HashTable, hash_table::Entry};
use stencil_hash::FixedState;

/// Names with what they hold, filed under [`hash`].
type Table<V> = HashTable<(Rc<str>, V)>;

/// A base: names with their text.
pub(super) type Flat = Table<Rc<str>>;

/// The hash every table here files `name` under.
fn hash(name: &str) -> u64 {
	FixedState::default().hash_one(name)
}

/// The filter bit of `name` among 64 ([`super::VarMask`]).
pub(super) fn bit(name: &str) -> u64 {
	let mut hasher = stencil_hash::hasher();
	name.hash(&mut hasher);
	1 << (hasher.finish() % 64)
}

/// Two bases and the [`bit`]s of the names they differ in.
type Pair = (Weak<Flat>, Weak<Flat>, u64);

thread_local! {
	/// Base pairs compared so far, newest last ([`base_bits`]).
	static BASE_BITS: RefCell<Vec<Pair>> = const { RefCell::new(Vec::new()) };
}

/// How many base pairs [`BASE_BITS`] keeps.
const BASE_PAIRS: usize = 8;

/// The [`bit`]s of the names bases `a` and `b` differ in, compared once
/// while both live: a flip of `:root`'s variables gives it a new base, and
/// every map below compares against the one before.
fn base_bits(a: &Rc<Flat>, b: &Rc<Flat>) -> u64 {
	let is = |weak: &Weak<Flat>, rc: &Rc<Flat>| std::ptr::eq(weak.as_ptr(), Rc::as_ptr(rc));
	BASE_BITS.with_borrow_mut(|pairs| {
		if let Some(&(.., bits)) = pairs
			.iter()
			.find(|(x, y, _)| (is(x, a) && is(y, b)) || (is(x, b) && is(y, a)))
		{
			return bits;
		}
		let mut bits = 0;
		for (name, value) in a.iter() {
			if find(b, hash(name), name).is_none_or(|(_, v)| v != value) {
				bits |= bit(name);
			}
		}
		for (name, _) in b.iter() {
			if find(a, hash(name), name).is_none() {
				bits |= bit(name);
			}
		}
		pairs.retain(|(x, y, _)| x.strong_count() > 0 && y.strong_count() > 0);
		if pairs.len() == BASE_PAIRS {
			pairs.remove(0);
		}
		pairs.push((Rc::downgrade(a), Rc::downgrade(b), bits));
		bits
	})
}

/// The entry of `table` for `name`, hashed `h`.
fn find<'t, V>(table: &'t Table<V>, h: u64, name: &str) -> Option<&'t (Rc<str>, V)> {
	table.find(h, |(n, _)| **n == *name)
}

/// Custom properties in scope for an element (`--name` → raw token text,
/// `var()` substituted), inherited by sharing.
///
/// `delta` holds no entry `base` already says ([`Vars::set`] keeps it so):
/// two maps over the same base are equal exactly when their deltas are, and
/// differ in the names their deltas differ in.
#[derive(Clone, Debug, Default)]
pub struct Vars {
	/// Shared by every map built over the element that flattened it.
	base:       Rc<Flat>,
	/// Over `base`: `Some` sets a name, `None` removes it (an `initial`
	/// or invalid declaration).
	delta:      Table<Option<Rc<str>>>,
	/// Names in scope.
	len:        usize,
	/// Bitmask of [`bit`] for every name present in `delta` (conservative
	/// superset: a bit may remain set if a delta entry is later removed, and
	/// clears when `delta` is empty or flattened).
	delta_bits: u64,
	/// The map as it would be had no confined rule
	/// ([`super::sheet::Rule::confined`]) declared a custom property, on the
	/// element or an ancestor; `None`: none did, so it is this map. A `url()`
	/// that a `var()` declaration resolves to under this map applies only if
	/// it resolves to it under that one too
	/// ([`super::sheet::confinement_allows`]).
	trusted:    Option<Rc<Self>>,
}

impl Vars {
	/// The raw text of `name` (`--accent` → `"#0af"`).
	pub fn get(&self, name: &str) -> Option<&Rc<str>> {
		self.at(hash(name), name)
	}

	/// The shared base table address (weakly holdable) and a conservative
	/// [`bit`] mask of every name overridden in `delta`. When a declaration
	/// reads no name whose bit is in `delta_bits` (and transitively none of
	/// its referenced values do), it resolves identically to any other `Vars`
	/// sharing `base` whose `delta_bits` also disjointly skips those reads.
	pub(super) fn base_weak(&self) -> (usize, Weak<Flat>, u64) {
		(Rc::as_ptr(&self.base).addr(), Rc::downgrade(&self.base), self.delta_bits)
	}

	/// Address of the shared base table and conservative [`bit`] mask of names
	/// overridden in `delta` (without touching `base`'s weak count).
	#[inline]
	pub(super) fn base_key(&self) -> (usize, u64) {
		(Rc::as_ptr(&self.base).addr(), self.delta_bits)
	}

	/// The map without what confined rules declared, when one declared a
	/// custom property in scope; `None`: none did, so it is this map.
	pub(crate) const fn trusted(&self) -> Option<&Rc<Self>> {
		self.trusted.as_ref()
	}

	/// Sets `trusted` as the map without what confined rules declared;
	/// `None`: no confined rule declared a custom property in scope.
	pub(super) fn set_trusted(&mut self, trusted: Option<Rc<Self>>) {
		self.trusted = trusted;
	}

	/// The map a `url()` is compared with: [`Self::trusted`], or this map
	/// where no confined rule declared a custom property.
	fn baseline(&self) -> &Self {
		self.trusted.as_deref().unwrap_or(self)
	}

	/// Whether `self` and `other` may differ in [`Self::baseline`] apart
	/// from their own values: one has a trusted map, and they do not share
	/// it. `false` for two maps outside any scoped sheet's variables.
	fn baselines_differ(&self, other: &Self) -> bool {
		match (&self.trusted, &other.trusted) {
			(None, None) => false,
			(Some(a), Some(b)) => !Rc::ptr_eq(a, b),
			_ => true,
		}
	}

	/// How many names are in scope.
	pub const fn len(&self) -> usize {
		self.len
	}

	/// Whether no name is in scope.
	pub const fn is_empty(&self) -> bool {
		self.len == 0
	}

	/// Every name in scope with its text, in no particular order.
	pub fn iter(&self) -> impl Iterator<Item = (&Rc<str>, &Rc<str>)> {
		let delta = &self.delta;
		let base = self
			.base
			.iter()
			.filter(move |(name, _)| delta.is_empty() || find(delta, hash(name), name).is_none())
			.map(|(name, value)| (name, value));
		let set = delta
			.iter()
			.filter_map(|(name, value)| Some((name, value.as_ref()?)));
		base.chain(set)
	}

	/// Every name in scope, in no particular order.
	pub fn keys(&self) -> impl Iterator<Item = &Rc<str>> {
		self.iter().map(|(name, _)| name)
	}

	/// This map with `own` declared over it (`None` removes a name), as an
	/// element declaring them inherits it; `old` is the element's map
	/// before, whose base it keeps rather than make a new one. A value
	/// already in scope keeps sharing its text.
	pub(super) fn with<'v>(
		&self,
		own: impl IntoIterator<Item = (&'v str, Option<&'v str>)>,
		old: Option<&Self>,
	) -> Self {
		let mut out = self.clone();
		for (name, value) in own {
			out.set(name, value);
		}
		if 2 * out.delta.len() <= out.base.len() {
			return out;
		}
		if let Some(old) = old
			&& !Rc::ptr_eq(&old.base, &self.base)
			&& let Some(kept) = out.over(&old.base)
		{
			return kept;
		}
		out.flatten();
		out
	}

	/// Whether this map is `parent.with(own)` (`own` naming each variable
	/// once), checked without building that: in time of the deltas when
	/// both share a base, else of every name in scope.
	pub(super) fn is_with<'a>(
		&self,
		parent: &Self,
		own: impl Iterator<Item = (&'a str, Option<&'a str>)> + Clone,
	) -> bool {
		let declared = |name: &str| own.clone().any(|(n, _)| n == name);
		if !Rc::ptr_eq(&self.base, &parent.base) {
			let mut len = parent.len;
			for (name, value) in own.clone() {
				let h = hash(name);
				if self.at(h, name).map(Rc::as_ref) != value {
					return false;
				}
				len = len + usize::from(value.is_some()) - usize::from(parent.at(h, name).is_some());
			}
			return self.len == len
				&& parent
					.iter()
					.all(|(name, value)| declared(name) || self.get(name) == Some(value));
		}
		// The delta `parent.with(own)` would have, entry by entry.
		let mut entries = 0;
		for (name, value) in own.clone() {
			let h = hash(name);
			match find(&self.delta, h, name) {
				None if self.base_says(h, name, value) => {},
				Some((_, have)) if have.as_deref() == value && !self.base_says(h, name, value) => {
					entries += 1;
				},
				_ => return false,
			}
		}
		for (name, value) in &parent.delta {
			if declared(name) {
				continue;
			}
			if find(&self.delta, hash(name), name).map(|(_, v)| v) != Some(value) {
				return false;
			}
			entries += 1;
		}
		entries == self.delta.len()
	}

	/// The [`bit`]s of the names whose values differ between `self` and
	/// `other` (in scope in one only included): in time of the deltas.
	/// Maps over two bases add what the bases differ in, compared once for
	/// every map over the same two ([`base_bits`]): a name a delta says
	/// alike in both may set its bit too.
	///
	/// A name also counts when its value differs only between the two maps
	/// without confined rules' declarations ([`Self::trusted`]): a scoped
	/// sheet overrides it, so its value here stays, but what reads it may be
	/// allowed another `url()`.
	pub(super) fn changed_bits(&self, other: &Self) -> u64 {
		let mut bits = self.value_bits(other);
		if self.baselines_differ(other) {
			bits |= self.baseline().value_bits(other.baseline());
		}
		bits
	}

	/// [`Self::changed_bits`] of the values in these two maps alone.
	fn value_bits(&self, other: &Self) -> u64 {
		let mut bits = 0;
		self.diff_deltas(other, |name| {
			bits |= bit(name);
			true
		});
		if !Rc::ptr_eq(&self.base, &other.base) {
			bits |= base_bits(&self.base, &other.base);
		}
		bits
	}

	/// Calls `f` with the names whose values differ between `self` and
	/// `other` while it returns `true`; whether it never returned `false`.
	fn diff(&self, other: &Self, mut f: impl FnMut(&str) -> bool) -> bool {
		self.diff_deltas(other, &mut f) && self.diff_bases(other, f)
	}

	/// [`Self::diff`] over the names either delta says.
	fn diff_deltas(&self, other: &Self, mut f: impl FnMut(&str) -> bool) -> bool {
		for (name, _) in &self.delta {
			let h = hash(name);
			if self.at(h, name) != other.at(h, name) && !f(name) {
				return false;
			}
		}
		for (name, _) in &other.delta {
			let h = hash(name);
			if find(&self.delta, h, name).is_none()
				&& self.at(h, name) != other.at(h, name)
				&& !f(name)
			{
				return false;
			}
		}
		true
	}

	/// [`Self::diff`] over the names no delta says: none when both share a
	/// base.
	fn diff_bases(&self, other: &Self, mut f: impl FnMut(&str) -> bool) -> bool {
		if Rc::ptr_eq(&self.base, &other.base) {
			return true;
		}
		let said = |h: u64, name: &str| {
			find(&self.delta, h, name).is_some() || find(&other.delta, h, name).is_some()
		};
		for (name, value) in self.base.iter() {
			let h = hash(name);
			if find(&other.base, h, name).is_none_or(|(_, v)| v != value) && !said(h, name) && !f(name)
			{
				return false;
			}
		}
		for (name, _) in other.base.iter() {
			let h = hash(name);
			if find(&self.base, h, name).is_none() && !said(h, name) && !f(name) {
				return false;
			}
		}
		true
	}

	/// The text of `name`, hashed `h`.
	fn at(&self, h: u64, name: &str) -> Option<&Rc<str>> {
		if !self.delta.is_empty()
			&& let Some((_, value)) = find(&self.delta, h, name)
		{
			return value.as_ref();
		}
		find(&self.base, h, name).map(|(_, value)| value)
	}

	/// Whether `base` holds `value` for `name` (hashed `h`), `None` as no
	/// entry: declaring it needs no delta entry.
	fn base_says(&self, h: u64, name: &str, value: Option<&str>) -> bool {
		match (value, find(&self.base, h, name)) {
			(Some(v), Some((_, b))) => **b == *v,
			(None, None) => true,
			_ => false,
		}
	}

	/// Declares `value` for `name` (`None` removes it), keeping `delta`
	/// free of what `base` says.
	fn set(&mut self, name: &str, value: Option<&str>) {
		let h = hash(name);
		let before = self.at(h, name).is_some();
		let named = |(n, _): &(Rc<str>, Option<Rc<str>>)| **n == *name;
		if self.base_says(h, name, value) {
			if let Ok(entry) = self.delta.find_entry(h, named) {
				entry.remove();
				if self.delta.is_empty() {
					self.delta_bits = 0;
				}
			}
		} else {
			self.delta_bits |= bit(name);
			match self.delta.find_mut(h, named) {
				Some((_, Some(slot))) if value == Some(&**slot) => {},
				Some((_, slot)) => *slot = value.map(Rc::from),
				None => {
					let key = find(&self.base, h, name)
						.map_or_else(|| Rc::from(name), |(key, _)| Rc::clone(key));
					self
						.delta
						.insert_unique(h, (key, value.map(Rc::from)), |(n, _)| hash(n));
				},
			}
		}
		self.len = self.len + usize::from(value.is_some()) - usize::from(before);
	}

	/// This map as a delta over `base`, unless that would outgrow half of it.
	fn over(&self, base: &Rc<Flat>) -> Option<Self> {
		let most = base.len() / 2;
		let mut delta = Table::default();
		let mut delta_bits = 0u64;
		let mut put = |name: &Rc<str>, h: u64, value: Option<&Rc<str>>| {
			delta_bits |= bit(name);
			delta.insert_unique(h, (Rc::clone(name), value.cloned()), |(n, _)| hash(n));
			delta.len() <= most
		};
		for (name, value) in self.iter() {
			let h = hash(name);
			if find(base, h, name).is_none_or(|(_, v)| v != value) && !put(name, h, Some(value)) {
				return None;
			}
		}
		for (name, _) in base.iter() {
			let h = hash(name);
			if self.at(h, name).is_none() && !put(name, h, None) {
				return None;
			}
		}
		Some(Self {
			base: Rc::clone(base),
			delta,
			len: self.len,
			delta_bits,
			trusted: self.trusted.clone(),
		})
	}

	/// Folds `delta` into a base of this map's own.
	fn flatten(&mut self) {
		let base = Rc::make_mut(&mut self.base);
		for (name, value) in self.delta.drain() {
			let h = hash(&name);
			match (value, base.entry(h, |(n, _)| *n == name, |(n, _)| hash(n))) {
				(Some(value), Entry::Occupied(mut e)) => e.get_mut().1 = value,
				(Some(value), Entry::Vacant(e)) => {
					e.insert((name, value));
				},
				(None, Entry::Occupied(e)) => {
					e.remove();
				},
				(None, Entry::Vacant(_)) => {},
			}
		}
		self.delta_bits = 0;
	}
}

impl PartialEq for Vars {
	/// Whether every name has the same value in both maps, and in their maps
	/// without confined rules' declarations ([`Self::trusted`]): what reads
	/// two equal maps resolves alike and is allowed the same `url()`s.
	fn eq(&self, other: &Self) -> bool {
		let same = |a: &Self, b: &Self| a.len == b.len && a.diff(b, |_| false);
		same(self, other)
			&& (!self.baselines_differ(other) || same(self.baseline(), other.baseline()))
	}
}

impl Eq for Vars {}

impl FromIterator<(Rc<str>, Rc<str>)> for Vars {
	fn from_iter<I: IntoIterator<Item = (Rc<str>, Rc<str>)>>(iter: I) -> Self {
		let mut base = Table::default();
		for (name, value) in iter {
			match base.entry(hash(&name), |(n, _)| *n == name, |(n, _)| hash(n)) {
				Entry::Occupied(mut e) => e.get_mut().1 = value,
				Entry::Vacant(e) => {
					e.insert((name, value));
				},
			}
		}
		Self {
			len:        base.len(),
			base:       Rc::new(base),
			delta:      Table::default(),
			delta_bits: 0,
			trusted:    None,
		}
	}
}

#[cfg(test)]
mod tests {
	use std::rc::Rc;

	use super::{Vars, bit};

	/// `pairs` as a flat map.
	fn flat(pairs: &[(&str, &str)]) -> Vars {
		pairs.iter().map(|&(n, v)| (n.into(), v.into())).collect()
	}

	/// Ten names, `--a` = `1` to `--j` = `10`.
	fn root() -> Vars {
		(1..=10)
			.map(|i| (format!("--{}", char::from(b'a' + i - 1)).into(), i.to_string().into()))
			.collect()
	}

	/// The names whose values differ between `a` and `b`, sorted.
	fn changed(a: &Vars, b: &Vars) -> Vec<String> {
		let mut out = Vec::new();
		a.diff(b, |name| {
			out.push(name.to_owned());
			true
		});
		out.sort();
		out
	}

	#[test]
	fn a_delta_reads_over_its_base_and_drops_what_the_base_says() {
		let root = root();
		let kid = root
			.with([("--a", Some("9")), ("--b", Some("2")), ("--c", None), ("--z", Some("0"))], None);
		assert_eq!(kid.get("--a").map(|v| &**v), Some("9"));
		assert_eq!(kid.get("--b").map(|v| &**v), Some("2"));
		assert_eq!(kid.get("--c"), None);
		assert_eq!(kid.get("--z").map(|v| &**v), Some("0"));
		assert_eq!(kid.len(), 10);
		assert_eq!(kid.iter().count(), 10);
		assert_eq!(changed(&kid, &root), ["--a", "--c", "--z"]);
		// Setting the base's value back leaves the base's map.
		let back = kid.with([("--a", Some("1")), ("--c", Some("3")), ("--z", None)], None);
		assert_eq!(back, root);
		assert!(changed(&back, &root).is_empty());
	}

	#[test]
	fn is_with_tells_a_map_from_its_parent_and_declarations() {
		let root = root();
		let parent = root.with([("--a", Some("9"))], None);
		let own = [("--b", Some("7")), ("--x", Some("1"))];
		let kid = parent.with(own, None);
		assert!(kid.is_with(&parent, own.into_iter()));
		// A value, a name or the parent's delta that differs.
		assert!(!kid.is_with(&parent, [("--b", Some("8")), ("--x", Some("1"))].into_iter()));
		assert!(!kid.is_with(&parent, std::iter::once(("--b", Some("7")))));
		assert!(!kid.is_with(&root, own.into_iter()));
		// A declaration the base's value already says.
		let same = parent.with([("--c", Some("3"))], None);
		assert!(same.is_with(&parent, std::iter::once(("--c", Some("3")))));
		assert!(!same.is_with(&parent, std::iter::once(("--c", None))));
	}

	#[test]
	fn a_rebuilt_base_keeps_its_place_under_a_few_changes() {
		let root = root();
		let none = Vars::default();
		let own: Vec<(String, String)> = root
			.iter()
			.map(|(n, v)| (n.to_string(), v.to_string()))
			.collect();
		let mut own: Vec<(&str, Option<&str>)> = own
			.iter()
			.map(|(n, v)| (n.as_str(), Some(v.as_str())))
			.collect();
		// A root element declaring them all folds them into a base.
		let first = none.with(own.iter().copied(), None);
		assert_eq!(first, root);
		let kid = first.with([("--k", Some("1"))], None);
		// Declared again with one changed, it keeps that base: the maps built
		// over it still compare by their deltas.
		let a = own.iter().position(|&(n, _)| n == "--a").expect("declared");
		own[a].1 = Some("99");
		let again = none.with(own.iter().copied(), Some(&first));
		assert!(Rc::ptr_eq(&again.base, &first.base));
		assert_eq!(again.get("--a").map(|v| &**v), Some("99"));
		assert_eq!(changed(&first, &again), ["--a"]);
		let kid_again = again.with([("--k", Some("1"))], Some(&kid));
		assert_eq!(changed(&kid, &kid_again), ["--a"]);
	}

	#[test]
	fn bits_over_two_bases_name_what_differs() {
		let a = self::root().with([("--x", Some("1"))], None);
		let mut names: Vec<(Rc<str>, Rc<str>)> = self::root()
			.iter()
			.map(|(n, v)| (Rc::clone(n), Rc::clone(v)))
			.collect();
		names.retain(|(n, _)| &**n != "--c");
		names.push(("--b".into(), "0".into()));
		let b = names
			.into_iter()
			.collect::<Vars>()
			.with([("--x", Some("2"))], None);
		let want = bit("--b") | bit("--c") | bit("--x");
		assert_eq!(a.changed_bits(&b), want);
		// Again, from the bases compared before.
		assert_eq!(b.changed_bits(&a), want);
		assert_eq!(a.changed_bits(&a.with([("--y", Some("1"))], None)), bit("--y"));
	}

	#[test]
	fn maps_over_other_bases_compare_by_their_names_and_values() {
		let root = flat(&[("--a", "1"), ("--b", "2")]);
		// Twice as many names as the base: folded into a base of its own.
		let wide = root.with([("--a", Some("5")), ("--c", Some("3")), ("--d", None)], None);
		let built = flat(&[("--a", "5"), ("--b", "2"), ("--c", "3")]);
		assert_eq!(wide, built);
		let own = [("--a", Some("5")), ("--c", Some("3")), ("--d", None)];
		assert!(wide.is_with(&root, own.into_iter()));
		assert_eq!(changed(&wide, &root), ["--a", "--c"]);
		assert_eq!(changed(&root, &wide), ["--a", "--c"]);
		assert_ne!(wide, root);
		// A delta over one base against a base saying the same, then one more.
		let over = self::root().with([("--a", Some("9"))], None);
		let mut names: Vec<(Rc<str>, Rc<str>)> = over
			.iter()
			.map(|(n, v)| (Rc::clone(n), Rc::clone(v)))
			.collect();
		assert_eq!(over, names.iter().cloned().collect::<Vars>());
		names.push(("--b".into(), "0".into()));
		assert_eq!(changed(&over, &names.into_iter().collect()), ["--b"]);
	}
}
