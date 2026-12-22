//! UTF-8 byte offset ↔ LSP UTF-16 `(line, character)` conversion over
//! [`stencil_textbuf::Rope`], plus incremental `ChangeSet` → LSP change events
//! and LSP `TextEdit` → `ChangeSet` conversion.

use std::{ops::Range as ByteRange, sync::Arc};

use stencil_textbuf::{ChangeSet, Rope};

use crate::types::{Position, Range, TextDocumentContentChangeEvent, TextEdit};

/// Converts a UTF-8 byte offset in `rope` into an LSP UTF-16 [`Position`].
///
/// Out-of-bounds offsets are clamped to `rope.len()`.
#[must_use]
pub fn byte_to_position(rope: &Rope, byte: usize) -> Position {
	let clamped = rope.floor_char(byte.min(rope.len()));
	let line = rope.byte_to_line(clamped);
	let line_start = rope.line_to_byte(line);
	let utf16_col = rope.byte_to_utf16(clamped) - rope.byte_to_utf16(line_start);
	Position::new(line as u32, utf16_col as u32)
}

/// Converts an LSP UTF-16 [`Position`] into a UTF-8 byte offset in `rope`.
///
/// Out-of-bounds lines clamp to the end of `rope`, and columns past the line
/// content clamp to the end of the line (before its line break).
#[must_use]
pub fn position_to_byte(rope: &Rope, pos: Position) -> usize {
	let line = pos.line as usize;
	if line >= rope.len_lines() {
		return rope.len();
	}
	let range = rope.line_range(line);
	// A column inside a surrogate pair rounds down to its char's start
	// (`Rope::utf16_to_byte`). A column past the line's content resolves to a
	// byte at or after `range.end`, so it clamps to the line's end.
	let unit = rope
		.byte_to_utf16(range.start)
		.saturating_add(pos.character as usize);
	rope.utf16_to_byte(unit).min(range.end)
}

/// Converts a UTF-8 byte range into an LSP [`Range`].
#[must_use]
pub fn byte_range_to_lsp(rope: &Rope, range: ByteRange<usize>) -> Range {
	Range::new(byte_to_position(rope, range.start), byte_to_position(rope, range.end))
}

/// Converts an LSP [`Range`] into a UTF-8 byte range in `rope`.
#[must_use]
pub fn lsp_range_to_byte(rope: &Rope, range: Range) -> ByteRange<usize> {
	let start = position_to_byte(rope, range.start);
	let end = position_to_byte(rope, range.end).max(start);
	start..end
}

/// Converts a [`ChangeSet`] applied to `before` into incremental LSP
/// [`TextDocumentContentChangeEvent`]s.
///
/// LSP applies content changes sequentially in array order. Because a
/// `ChangeSet`'s edits are sorted and non-overlapping against `before`,
/// emitting them in **reverse** document order means each edit's range in
/// `before` stays valid without shifting earlier coordinates!
#[must_use]
pub fn changeset_to_lsp_changes(
	before: &Rope,
	changes: &ChangeSet,
) -> Vec<TextDocumentContentChangeEvent> {
	changes
		.edits()
		.iter()
		.rev()
		.map(|edit| TextDocumentContentChangeEvent {
			range: Some(byte_range_to_lsp(before, edit.range.clone())),
			text:  edit.text.to_string(),
		})
		.collect()
}

/// Converts a slice of LSP [`TextEdit`]s (all measured against `rope`) into a
/// canonical [`ChangeSet`].
///
/// Overlapping edits are deduplicated conservatively (keeping the earlier edit
/// when sorted by start offset) so the returned `ChangeSet` is always valid
/// against `rope`.
#[must_use]
pub fn text_edits_to_changeset(rope: &Rope, edits: &[TextEdit]) -> ChangeSet {
	let mut converted: Vec<(usize, usize, String)> = edits
		.iter()
		.map(|e| {
			let r = lsp_range_to_byte(rope, e.range);
			(r.start, r.end, e.new_text.clone())
		})
		.collect();
	// Sort by start offset, preserving relative order for insertions at the same
	// point.
	converted.sort_by_key(|(start, end, _)| (*start, *end));
	let mut non_overlapping: Vec<(ByteRange<usize>, Arc<str>)> = Vec::with_capacity(converted.len());
	let mut cursor = 0usize;
	for (start, end, text) in converted {
		if start < cursor {
			continue;
		}
		if let Some(last) = non_overlapping.last_mut()
			&& last.0.end == start
		{
			// Merge touching edits into one canonical edit.
			last.0.end = end;
			let mut merged = String::with_capacity(last.1.len() + text.len());
			merged.push_str(&last.1);
			merged.push_str(&text);
			last.1 = merged.into();
			cursor = end;
			continue;
		}
		cursor = end;
		non_overlapping.push((start..end, text.into()));
	}
	ChangeSet::from_edits(rope.len(), non_overlapping).unwrap_or_else(|_| ChangeSet::new(rope.len()))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn utf16_positions_with_ascii_bmp_and_emoji() {
		// "a" (1 utf16) + "é" (1 utf16, 2 utf8) + "🦀" (2 utf16, 4 utf8) + "z" (1
		// utf16)
		let text = "aé🦀z\nsecond 漢字 line\r\nthird";
		let rope = Rope::from(text);

		// Line 0
		assert_eq!(byte_to_position(&rope, 0), Position::new(0, 0));
		assert_eq!(byte_to_position(&rope, 1), Position::new(0, 1)); // after 'a'
		assert_eq!(byte_to_position(&rope, 3), Position::new(0, 2)); // after 'é'
		assert_eq!(byte_to_position(&rope, 7), Position::new(0, 4)); // after '🦀' (2 UTF-16 units)
		assert_eq!(byte_to_position(&rope, 8), Position::new(0, 5)); // after 'z'

		assert_eq!(position_to_byte(&rope, Position::new(0, 0)), 0);
		assert_eq!(position_to_byte(&rope, Position::new(0, 1)), 1);
		assert_eq!(position_to_byte(&rope, Position::new(0, 2)), 3);
		assert_eq!(position_to_byte(&rope, Position::new(0, 3)), 3); // mid-surrogate snaps to start
		assert_eq!(position_to_byte(&rope, Position::new(0, 4)), 7);
		assert_eq!(position_to_byte(&rope, Position::new(0, 5)), 8);
		assert_eq!(position_to_byte(&rope, Position::new(0, 99)), 8); // clamps to line end

		// Line 1 with CRLF
		let line1_start = "aé🦀z\n".len();
		assert_eq!(position_to_byte(&rope, Position::new(1, 0)), line1_start);
		let after_kanji = line1_start + "second 漢字".len();
		assert_eq!(byte_to_position(&rope, after_kanji), Position::new(1, 9));
		assert_eq!(position_to_byte(&rope, Position::new(1, 9)), after_kanji);

		// Line 2
		let line2_start = "aé🦀z\nsecond 漢字 line\r\n".len();
		assert_eq!(position_to_byte(&rope, Position::new(2, 0)), line2_start);
		assert_eq!(position_to_byte(&rope, Position::new(10, 0)), rope.len());
	}

	#[test]
	fn positions_on_a_line_spanning_rope_leaves_match_a_char_scan() {
		// Long enough to span many rope leaves, with 1-, 2-, 3- and 4-byte chars.
		let long = "aé漢🦀".repeat(2000);
		let text = format!("first\n{long}\r\nlast");
		let rope = Rope::from(text.as_str());
		let start = "first\n".len();
		let mut col = 0u32;
		for (at, ch) in long.char_indices() {
			let byte = start + at;
			assert_eq!(byte_to_position(&rope, byte), Position::new(1, col));
			assert_eq!(position_to_byte(&rope, Position::new(1, col)), byte);
			if ch.len_utf16() == 2 {
				// Inside the surrogate pair: snaps to the char's start.
				assert_eq!(position_to_byte(&rope, Position::new(1, col + 1)), byte);
			}
			col += ch.len_utf16() as u32;
		}
		let end = start + long.len();
		assert_eq!(byte_to_position(&rope, end), Position::new(1, col));
		assert_eq!(position_to_byte(&rope, Position::new(1, col)), end);
		assert_eq!(position_to_byte(&rope, Position::new(1, u32::MAX)), end);
	}

	#[test]
	fn changeset_to_incremental_lsp_and_back() {
		let before = Rope::from("fn foo() {\n    let x = 1;\n    let y = 2;\n}\n");
		let edits = vec![(3..6, Arc::from("bar_baz")), (23..24, Arc::from("42"))];
		let cs = ChangeSet::from_edits(before.len(), edits).unwrap();
		let mut expected = before.clone();
		cs.apply(&mut expected);

		let lsp_changes = changeset_to_lsp_changes(&before, &cs);
		assert_eq!(lsp_changes.len(), 2);

		// Simulate an LSP server applying each change event sequentially!
		let mut server_doc = before;
		for ev in lsp_changes {
			let r = lsp_range_to_byte(&server_doc, ev.range.unwrap());
			let step = ChangeSet::from_edits(server_doc.len(), vec![(r, Arc::from(ev.text))]).unwrap();
			step.apply(&mut server_doc);
		}
		assert_eq!(server_doc.to_string(), expected.to_string());
	}

	#[test]
	fn text_edits_convert_to_valid_changeset() {
		let rope = Rope::from("alpha\nbeta\ngamma\n");
		let edits = vec![
			TextEdit {
				range:    Range::new(Position::new(2, 0), Position::new(2, 5)),
				new_text: "GAMMA".into(),
			},
			TextEdit {
				range:    Range::new(Position::new(0, 0), Position::new(0, 5)),
				new_text: "ALPHA".into(),
			},
		];
		let cs = text_edits_to_changeset(&rope, &edits);
		let mut after = rope;
		cs.apply(&mut after);
		assert_eq!(after.to_string(), "ALPHA\nbeta\nGAMMA\n");
	}
}
