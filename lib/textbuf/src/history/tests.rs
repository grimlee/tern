use super::*;
use crate::{
	selection::Selection,
	testutil::{Rng, random_changes},
};

/// Applies and records a single-caret edit replacing `range` with `text`.
fn edit(
	h: &mut History,
	rope: &mut Rope,
	sel: &mut Selections,
	range: std::ops::Range<usize>,
	text: &str,
	kind: EditKind,
	at_ms: f64,
) {
	let changes = ChangeSet::replace(rope.len(), range.clone(), text);
	let after = Selections::caret(range.start + text.len());
	let tx = Transaction { changes, before: sel.clone(), after: after.clone(), kind, at_ms };
	let before = rope.snapshot();
	tx.changes.apply(rope);
	h.push(&tx, &before);
	*sel = after;
}

#[test]
fn undo_bounds_redo_text_and_keeps_the_next_steps() {
	let mut h = History::with_limits(10, 4);
	let mut rope = Rope::from("");
	let mut sel = Selections::caret(0);
	for s in ["aa", "bb", "cc"] {
		let at = rope.len();
		edit(&mut h, &mut rope, &mut sel, at..at, s, EditKind::Paste, 0.0);
	}
	for _ in 0..3 {
		h.undo(&mut rope).unwrap();
	}
	assert!(rope.is_empty());
	assert_eq!(h.bytes(), 4);
	h.redo(&mut rope).unwrap();
	assert_eq!(rope, "aa");
	h.redo(&mut rope).unwrap();
	assert_eq!(rope, "aabb");
	assert!(!h.can_redo());
}

#[test]
fn undo_over_the_cap_drops_old_undo_groups_before_newer_redos() {
	let mut h = History::with_limits(10, 10);
	let mut rope = Rope::from("oldold");
	let mut sel = Selections::caret(0);
	edit(&mut h, &mut rope, &mut sel, 0..6, "", EditKind::Delete, 0.0);
	edit(&mut h, &mut rope, &mut sel, 0..0, "aaaa", EditKind::Paste, 1.0);
	edit(&mut h, &mut rope, &mut sel, 4..4, "bbbb", EditKind::Paste, 2.0);
	h.undo(&mut rope).unwrap();
	h.undo(&mut rope).unwrap();
	assert!(rope.is_empty());
	assert!(!h.can_undo(), "the old delete goes before the newer pastes' redos");
	assert_eq!(h.bytes(), 8);
	h.redo(&mut rope).unwrap();
	h.redo(&mut rope).unwrap();
	assert_eq!(rope, "aaaabbbb");
}

#[test]
fn oversized_redo_remains_replayable_across_the_shared_limit() {
	let mut h = History::with_limits(10, 3);
	let mut rope = Rope::from("old");
	let mut sel = Selections::caret(0);
	edit(&mut h, &mut rope, &mut sel, 0..3, "", EditKind::Delete, 0.0);
	edit(&mut h, &mut rope, &mut sel, 0..0, "large", EditKind::Paste, 1.0);
	h.undo(&mut rope).unwrap();
	assert!(rope.is_empty());
	assert!(!h.can_undo());
	assert_eq!(h.bytes(), 5);
	h.redo(&mut rope).unwrap();
	assert_eq!(rope, "large");
	assert_eq!(h.bytes(), 0);
}

#[test]
fn typing_runs_group_until_idle_jump_or_kind_change() {
	let mut h = History::new();
	let mut rope = Rope::from("");
	let mut sel = Selections::caret(0);
	for (i, c) in "hello".chars().enumerate() {
		let at = rope.len();
		edit(&mut h, &mut rope, &mut sel, at..at, &c.to_string(), EditKind::Insert, i as f64 * 100.0);
	}
	assert_eq!(h.undo_len(), 1, "one run");
	// Idle for over a second: a new group.
	edit(&mut h, &mut rope, &mut sel, 5..5, " world", EditKind::Insert, 2000.0);
	assert_eq!(h.undo_len(), 2);
	// A kind change: new group.
	edit(&mut h, &mut rope, &mut sel, 10..11, "", EditKind::Delete, 2100.0);
	assert_eq!(h.undo_len(), 3);
	// A caret jump: new group even for the same kind.
	sel = Selections::caret(0);
	edit(&mut h, &mut rope, &mut sel, 0..0, ">", EditKind::Insert, 2200.0);
	assert_eq!(h.undo_len(), 4);
	// Paste never coalesces.
	edit(&mut h, &mut rope, &mut sel, 1..1, "a", EditKind::Paste, 2300.0);
	edit(&mut h, &mut rope, &mut sel, 2..2, "b", EditKind::Paste, 2301.0);
	assert_eq!(h.undo_len(), 6);
	assert_eq!(rope, ">abhello worl");

	let tx = h.undo(&mut rope).unwrap();
	assert_eq!(tx.kind, EditKind::Undo);
	assert_eq!(tx.after, Selections::caret(2), "selections before the paste come back");
	for _ in 0..3 {
		h.undo(&mut rope);
	}
	assert_eq!(rope, "hello world");
	h.undo(&mut rope);
	assert_eq!(rope, "hello");
	let tx = h.undo(&mut rope).unwrap();
	assert!(rope.is_empty());
	assert_eq!(tx.after, Selections::caret(0));
	assert!(h.undo(&mut rope).is_none());
	while h.redo(&mut rope).is_some() {}
	assert_eq!(rope, ">abhello worl");
	// A new edit clears redo.
	h.undo(&mut rope);
	edit(&mut h, &mut rope, &mut sel, 0..0, "x", EditKind::Other, 3000.0);
	assert!(!h.can_redo());
}

#[test]
fn random_undo_redo_round_trips() {
	let mut rng = Rng::new(31);
	for _ in 0..200 {
		let mut h = History::new();
		let original = rng.text_below(200);
		let mut rope = Rope::from(original.as_str());
		let mut states = vec![original];
		for step in 0..20 {
			let s = String::from(&rope);
			let changes = random_changes(&s, &mut rng);
			let tx = Transaction {
				changes,
				before: Selections::caret(0),
				after: Selections::caret(0),
				kind: EditKind::Replace,
				at_ms: step as f64,
			};
			let before = rope.snapshot();
			tx.changes.apply(&mut rope);
			h.push(&tx, &before);
			if !tx.changes.is_empty() {
				states.push(String::from(&rope));
			}
		}
		for state in states.iter().rev().skip(1) {
			h.undo(&mut rope).unwrap();
			assert_eq!(rope, **state);
		}
		assert!(h.undo(&mut rope).is_none());
		for state in states.iter().skip(1) {
			h.redo(&mut rope).unwrap();
			assert_eq!(rope, **state);
		}
	}
}

#[test]
fn caps_drop_the_oldest_groups() {
	let mut h = History::with_limits(3, usize::MAX);
	let mut rope = Rope::new();
	let mut sel = Selections::caret(0);
	for i in 0..5 {
		let at = rope.len();
		edit(&mut h, &mut rope, &mut sel, at..at, "ab", EditKind::Paste, i as f64);
	}
	assert_eq!(h.undo_len(), 3);
	while h.undo(&mut rope).is_some() {}
	assert_eq!(rope, "abab", "only the newest three groups undo");

	let mut h = History::with_limits(100, 10);
	let mut rope = Rope::from("0123456789abcdef");
	let mut sel = Selections::caret(0);
	edit(&mut h, &mut rope, &mut sel, 0..4, "", EditKind::Delete, 0.0);
	edit(&mut h, &mut rope, &mut sel, 0..4, "", EditKind::Delete, 5000.0);
	edit(&mut h, &mut rope, &mut sel, 0..4, "", EditKind::Delete, 9000.0);
	assert_eq!(h.bytes(), 8, "12 bytes of removed text is over the cap");
	assert_eq!(h.undo_len(), 2);
	// A single group over the cap is still kept.
	let mut h = History::with_limits(100, 2);
	let all = 0..rope.len();
	edit(&mut h, &mut rope, &mut sel, all, "", EditKind::Other, 0.0);
	assert_eq!(h.undo_len(), 1);
}

#[test]
fn undo_reverts_only_local_edits_around_remote_inserts() {
	let mut rng = Rng::new(41);
	for _ in 0..300 {
		let original = rng.text_below(60);
		let mut rope = Rope::from(original.as_str());
		let mut h = History::new();
		let mut sel = Selections::caret(0);
		let mut markers = 0;
		for step in 0..12 {
			if rng.one_in(3) {
				markers += 1;
				// Someone else inserts a marker the local alphabet never has.
				let s = String::from(&rope);
				let at = rng.boundary(&s);
				let remote = ChangeSet::insert(s.len(), at, "§");
				remote.apply(&mut rope);
				sel.map(&remote);
				h.transform_all(&remote);
			} else {
				let s = String::from(&rope);
				let r = rng.range(&s);
				let text = rng.text_below(4);
				let kind = if text.is_empty() {
					EditKind::Delete
				} else {
					EditKind::Insert
				};
				sel = Selections::single(Selection::caret(r.start));
				edit(&mut h, &mut rope, &mut sel, r, &text, kind, step as f64 * 10.0);
			}
		}
		while h.undo(&mut rope).is_some() {}
		let text = String::from(&rope);
		assert_eq!(text.replace('§', ""), original, "remote text survives, local text is reverted");
		assert_eq!(text.matches('§').count(), markers);
	}
}
