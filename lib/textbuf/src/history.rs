//! Linear undo history, grouped by typing runs, rebased over remote edits.
//!
//! The undo stack stores, per group, the change that *undoes* it (the
//! inverse, with the text the group removed) and the selections on either
//! side; the redo stack stores the change that redoes. Only one direction is
//! kept per group: undo computes the redo change by inverting against the
//! text at that moment, and redo the undo change likewise, so a group costs
//! the text it removed and nothing for the text it inserted.
//!
//! Grouping: consecutive [`EditKind::Insert`]s (or [`EditKind::Delete`]s)
//! join one group while each starts where the previous left the selections
//! and comes within 1 s of it. A caret jump, a kind change, an idle second,
//! any other kind or [`History::break_group`] closes the group. The open
//! group appends each keystroke's inverse to a list (no text copying) and
//! composes them when it closes.
//!
//! Caps: 10,000 groups or 64 MiB of stored text across both stacks; the
//! oldest groups go first, undo groups from the oldest, then redo groups from
//! the last to redo. The step just made, redone or undone is always kept, so
//! a huge reload stays undoable (and redoable once undone).
//!
//! Collaboration: each window undoes only its own edits. A remote or disk
//! change applied to the text is folded in with [`History::transform_all`],
//! which transforms every stored change (and its selections) over it,
//! newest first, so undo never clobbers others' text.

use std::collections::VecDeque;

use smallvec::SmallVec;

use crate::{
	change::{ChangeSet, EditKind, Side, Transaction},
	rope::Rope,
	selection::Selections,
};

/// Groups older than this many milliseconds apart do not coalesce.
pub const GROUP_IDLE_MS: f64 = 1000.0;

/// Default cap on undo groups.
pub const MAX_GROUPS: usize = 10_000;

/// Default cap on stored text bytes.
pub const MAX_BYTES: usize = 64 << 20;

/// One undo or redo step.
#[derive(Clone, Debug)]
struct Group {
	/// Changes to apply, in order (more than one only while the group is
	/// open: keystroke inverses, oldest first, applied newest first).
	parts: SmallVec<[ChangeSet; 1]>,
	/// Selections in the text the change applies to.
	from:  Selections,
	/// Selections after applying it.
	to:    Selections,
	/// How the group was made.
	kind:  EditKind,
	/// Time of its last edit.
	at_ms: f64,
	/// Stored text bytes.
	bytes: usize,
}

impl Group {
	/// Composes the parts into one change (newest part first).
	fn materialize(&mut self) {
		if self.parts.len() > 1 {
			let mut parts = std::mem::take(&mut self.parts).into_iter().rev();
			let first = parts.next().expect("parts");
			let change = parts.fold(first, |acc, p| acc.compose(&p));
			self.bytes = change.text_bytes();
			self.parts.push(change);
		}
	}

	/// The (materialized) change.
	fn change(&self) -> &ChangeSet {
		debug_assert_eq!(self.parts.len(), 1);
		&self.parts[0]
	}
}

/// Linear undo/redo history of one editor (window).
#[derive(Clone, Debug)]
pub struct History {
	/// Undo groups, oldest first.
	undo:       VecDeque<Group>,
	/// Redo groups, the next redo last.
	redo:       VecDeque<Group>,
	/// Whether the newest undo group still accepts keystrokes.
	open:       bool,
	/// Stored text across both stacks.
	bytes:      usize,
	/// Cap on undo groups.
	max_groups: usize,
	/// Cap on stored text bytes.
	max_bytes:  usize,
}

impl Default for History {
	fn default() -> Self {
		Self::new()
	}
}

impl History {
	/// An empty history with the default caps.
	#[must_use]
	pub fn new() -> Self {
		Self::with_limits(MAX_GROUPS, MAX_BYTES)
	}

	/// An empty history keeping at most `max_groups` groups and `max_bytes`
	/// of stored text.
	#[must_use]
	pub fn with_limits(max_groups: usize, max_bytes: usize) -> Self {
		Self {
			undo: VecDeque::new(),
			redo: VecDeque::new(),
			open: false,
			bytes: 0,
			max_groups: max_groups.max(1),
			max_bytes,
		}
	}

	/// Whether there is something to undo.
	#[must_use]
	pub const fn can_undo(&self) -> bool {
		!self.undo.is_empty()
	}

	/// Whether there is something to redo.
	#[must_use]
	pub const fn can_redo(&self) -> bool {
		!self.redo.is_empty()
	}

	/// Number of undo groups.
	#[must_use]
	pub const fn undo_len(&self) -> usize {
		self.undo.len()
	}

	/// Number of redo groups.
	#[must_use]
	pub const fn redo_len(&self) -> usize {
		self.redo.len()
	}

	/// Stored text bytes across both stacks.
	#[must_use]
	pub const fn bytes(&self) -> usize {
		self.bytes
	}

	/// Forgets everything.
	pub fn clear(&mut self) {
		self.undo.clear();
		self.redo.clear();
		self.open = false;
		self.bytes = 0;
	}

	/// Records `tx`, applied to `before` (the text it was made against).
	/// Empty changes (selection moves) and history's own undo/redo
	/// transactions are not recorded. Clears the redo stack.
	///
	/// # Panics
	///
	/// When `tx.changes` was not made against `before`.
	pub fn push(&mut self, tx: &Transaction, before: &Rope) {
		if tx.changes.is_empty() || matches!(tx.kind, EditKind::Undo | EditKind::Redo) {
			return;
		}
		let inverse = tx.changes.invert(before);
		let bytes = inverse.text_bytes();
		self.bytes -= self.redo.drain(..).map(|g| g.bytes).sum::<usize>();
		self.bytes += bytes;
		if self.open
			&& let Some(top) = self.undo.back_mut()
			&& top.kind == tx.kind
			&& tx.at_ms - top.at_ms <= GROUP_IDLE_MS
			&& top.from.same_ranges(&tx.before)
		{
			top.parts.push(inverse);
			top.from = tx.after.clone();
			top.at_ms = tx.at_ms;
			top.bytes += bytes;
		} else {
			self.break_group();
			self.undo.push_back(Group {
				parts: smallvec::smallvec![inverse],
				from: tx.after.clone(),
				to: tx.before.clone(),
				kind: tx.kind,
				at_ms: tx.at_ms,
				bytes,
			});
			self.open = tx.kind.coalesces();
		}
		self.trim(EditKind::Undo);
	}

	/// Closes the open group: the next edit starts a new one.
	pub fn break_group(&mut self) {
		if self.open
			&& let Some(top) = self.undo.back_mut()
		{
			let before = top.bytes;
			top.materialize();
			self.bytes = self.bytes - before + top.bytes;
		}
		self.open = false;
	}

	/// Drops the oldest groups beyond the caps: undo groups oldest first,
	/// then redo groups last-to-redo first. Keeps the step that just moved
	/// onto `grown` (the newest undo, or after an undo the next redo) even
	/// if it alone exceeds the byte cap.
	fn trim(&mut self, grown: EditKind) {
		let (keep_undo, keep_redo) = if grown == EditKind::Redo {
			(0, 1)
		} else {
			(1, 0)
		};
		while self.undo.len() > self.max_groups || self.bytes > self.max_bytes {
			let old = if self.undo.len() > keep_undo {
				self.undo.pop_front()
			} else if self.redo.len() > keep_redo {
				self.redo.pop_front()
			} else {
				break;
			};
			self.bytes -= old.expect("len > keep").bytes;
		}
	}

	/// Undoes the newest group on `text`; returns the applied transaction
	/// (kind [`EditKind::Undo`], selections to restore in `after`, `at_ms`
	/// of the group's last edit).
	pub fn undo(&mut self, text: &mut Rope) -> Option<Transaction> {
		self.break_group();
		let g = self.undo.pop_back()?;
		let (tx, reverse) = Self::step(text, &g, EditKind::Undo);
		self.bytes -= g.bytes;
		let g = Self::reversed(g, reverse);
		self.bytes += g.bytes;
		self.redo.push_back(g);
		self.trim(EditKind::Redo);
		Some(tx)
	}

	/// Redoes the last undone group on `text`; returns the applied
	/// transaction (kind [`EditKind::Redo`]).
	pub fn redo(&mut self, text: &mut Rope) -> Option<Transaction> {
		self.break_group();
		let g = self.redo.pop_back()?;
		let (tx, reverse) = Self::step(text, &g, EditKind::Redo);
		self.bytes -= g.bytes;
		let g = Self::reversed(g, reverse);
		self.bytes += g.bytes;
		self.undo.push_back(g);
		self.trim(EditKind::Undo);
		Some(tx)
	}

	/// Applies group `g` to `text` as a transaction of `kind`; returns it
	/// and the change that reverses it.
	fn step(text: &mut Rope, g: &Group, kind: EditKind) -> (Transaction, ChangeSet) {
		let changes = g.change().clone();
		let reverse = changes.invert(text);
		text.apply(&changes);
		let tx =
			Transaction { changes, before: g.from.clone(), after: g.to.clone(), kind, at_ms: g.at_ms };
		(tx, reverse)
	}

	/// The group that reverses `g`, holding `reverse`.
	fn reversed(g: Group, reverse: ChangeSet) -> Group {
		Group {
			bytes: reverse.text_bytes(),
			parts: smallvec::smallvec![reverse],
			from:  g.to,
			to:    g.from,
			kind:  g.kind,
			at_ms: g.at_ms,
		}
	}

	/// Rebases every stored change over `remote`, a change applied to the
	/// current text by someone else (another window, a reload): undo then
	/// reverts only this history's own edits, around the remote ones.
	/// Groups whose change vanishes (the remote change removed everything
	/// they touched) are dropped.
	pub fn transform_all(&mut self, remote: &ChangeSet) {
		if remote.is_empty() {
			return;
		}
		if let Some(top) = self.undo.back_mut() {
			top.materialize();
		}
		let mut bytes = 0;
		for stack in [&mut self.undo, &mut self.redo] {
			let mut r = remote.clone();
			for g in stack.iter_mut().rev() {
				g.from.map(&r);
				let c = g.change();
				let rebased = c.transform(&r, Side::Left);
				r = r.transform(c, Side::Right);
				g.to.map(&r);
				g.bytes = rebased.text_bytes();
				g.parts[0] = rebased;
				bytes += g.bytes;
			}
		}
		self.bytes = bytes;
		let top_before = self.undo.len();
		self.undo.retain(|g| !g.change().is_empty());
		self.redo.retain(|g| !g.change().is_empty());
		if self.undo.len() != top_before {
			self.open = false;
		}
	}
}

#[cfg(test)]
mod tests;
