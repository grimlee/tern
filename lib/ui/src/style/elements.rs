//! The elements by the classes and attribute values they carry.
//!
//! When a feature an ancestor compound tests changes on an element, the
//! descendants its active subjects select re-match
//! ([`super::matching::ActiveSubject`]). Nearly every subject names a class or
//! an attribute value few elements carry: looking those up costs what they
//! number, where testing each element below the change costs what the document
//! holds. Moving focus between two long chats activates a hundred subjects
//! that select a few parts of their composers.

use stencil_hash::HashMap;

use super::{MatchSig, value_hash};
use crate::{
	Atom, NodeId, Nodes,
	css::{AttrOp, AttrSelector},
};

/// The fewest entries a list holds before growing drops its stale ones.
const COMPACT_AT: usize = 32;

/// Elements by class and by tested attribute value, as of their last match
/// ([`MatchSig`]). One whose features changed since is marked and re-matches
/// by itself, so a lookup need not know the new ones.
#[derive(Debug, Default)]
pub(super) struct ElementIndex {
	classes: HashMap<Atom, Carriers>,
	/// By name (`id` included), with an entry for each one selectors test.
	attrs:   HashMap<Atom, Values>,
	/// The most nodes the document held since the index was last built.
	peak:    usize,
}

/// The elements that carried one feature. Until the list next grows past its
/// bound it may repeat an element and hold ones freed or without the feature
/// by now: whoever reads it tests each.
#[derive(Debug, Default)]
struct Carriers {
	elements: Vec<NodeId>,
	bound:    usize,
}

impl Carriers {
	/// Adds `node`, first dropping what `carries` rejects when the list has
	/// doubled since it last did.
	fn push(&mut self, node: NodeId, carries: impl Fn(NodeId) -> bool) {
		if self.elements.len() >= self.bound.max(COMPACT_AT) {
			self.elements.sort_unstable();
			self.elements.dedup();
			self.elements.retain(|&e| carries(e));
			self.bound = 2 * self.elements.len();
		}
		self.elements.push(node);
	}
}

/// The elements carrying one attribute, by its value.
#[derive(Debug, Default)]
struct Values {
	by_value: HashMap<Box<str>, Carriers>,
	bound:    usize,
}

impl Values {
	/// Adds `node` under `value`, first dropping the values no element
	/// carries any more when their number has doubled since it last did (a
	/// counter's attribute takes ever new ones).
	fn push(&mut self, node: NodeId, value: &str, carries: impl Fn(NodeId, u64) -> bool) {
		if !self.by_value.contains_key(value) {
			if self.by_value.len() >= self.bound.max(COMPACT_AT) {
				self.by_value.retain(|value, carriers| {
					let hash = value_hash(value);
					carriers.elements.retain(|&e| carries(e, hash));
					!carriers.elements.is_empty()
				});
				self.bound = 2 * self.by_value.len();
			}
			self.by_value.insert(value.into(), Carriers::default());
		}
		if let Some(carriers) = self.by_value.get_mut(value) {
			let hash = value_hash(value);
			carriers.push(node, |e| carries(e, hash));
		}
	}
}

impl ElementIndex {
	/// Builds the index again when selectors test other attributes than it
	/// holds (`tested`), or when the document lost half its nodes and with
	/// them left the lists full of freed ones.
	pub fn sync<'a>(&mut self, nodes: &mut Nodes, tested: impl ExactSizeIterator<Item = &'a Atom>) {
		self.peak = self.peak.max(nodes.len());
		if self.attrs.len() == tested.len() && nodes.len() >= self.peak / 2 {
			return;
		}
		*self = Self {
			classes: HashMap::default(),
			attrs:   tested.map(|&name| (name, Values::default())).collect(),
			peak:    nodes.len(),
		};
		// The text of a value replaced since the last match is gone: with it
		// out of the signature, the match its mark leads to files the element
		// even when the value is back by then.
		for (_, n) in nodes.iter_mut() {
			if let Some(cache) = n.style.cache.held_mut()
				&& !cache.sig.attrs.is_empty()
			{
				let now = MatchSig::attributes(&n.attrs);
				cache.sig.attrs.retain(|entry| now.contains(entry));
			}
		}
		let nothing = MatchSig::default();
		for (node, n) in nodes.iter() {
			if n.is_text() {
				continue;
			}
			let sig = &n.style.cache.sig;
			self.file(nodes, node, &nothing, &sig.classes, &sig.attrs);
		}
	}

	/// Files `node` under the `classes` and `attrs` it matches with from now
	/// on and did not at its last match, `sig`.
	pub fn file(
		&mut self,
		nodes: &Nodes,
		node: NodeId,
		sig: &MatchSig,
		classes: &[Atom],
		attrs: &[(Atom, u64)],
	) {
		for class in classes.iter().filter(|c| !sig.classes.contains(c)) {
			self
				.classes
				.entry(*class)
				.or_default()
				.push(node, |e| signed(nodes, e, |sig| sig.classes.contains(class)));
		}
		for entry in attrs.iter().filter(|a| !sig.attrs.contains(a)) {
			let name = entry.0;
			if let Some(values) = self.attrs.get_mut(&name)
				&& let Some(value) = nodes[node].attr(name).and_then(|v| v.text())
			{
				values.push(node, &value, |e, hash| {
					signed(nodes, e, |sig| sig.attrs.contains(&(name, hash)))
				});
			}
		}
	}

	/// The elements that may carry `class`.
	pub fn class(&self, class: Atom) -> &[NodeId] {
		self
			.classes
			.get(&class)
			.map_or_default(|c| c.elements.as_slice())
	}

	/// The elements whose attribute `name` may be `value`; `None` when the
	/// index does not hold the attribute.
	pub fn value(&self, name: Atom, value: &str) -> Option<&[NodeId]> {
		let values = self.attrs.get(&name)?;
		Some(
			values
				.by_value
				.get(value)
				.map_or_default(|c| c.elements.as_slice()),
		)
	}

	/// Adds to `out` the lists of the elements whose attribute `name` may
	/// satisfy `selector`, one per value; false when the index does not hold
	/// the attribute.
	pub fn values<'a>(
		&'a self,
		name: Atom,
		selector: &AttrSelector,
		out: &mut impl Extend<&'a [NodeId]>,
	) -> bool {
		if selector.op == AttrOp::Equals && !selector.case_insensitive {
			let list = self.value(name, &selector.value);
			out.extend(list);
			return list.is_some();
		}
		let Some(values) = self.attrs.get(&name) else {
			return false;
		};
		out.extend(
			values
				.by_value
				.iter()
				.filter(|(value, _)| selector.matches(Some(value)))
				.map(|(_, c)| c.elements.as_slice()),
		);
		true
	}
}

/// Whether `test` holds of what live element `node` last matched with.
fn signed(nodes: &Nodes, node: NodeId, test: impl FnOnce(&MatchSig) -> bool) -> bool {
	nodes.get(node).is_some_and(|n| test(&n.style.cache.sig))
}
