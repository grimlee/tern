//! The focused text field as the Java input connection mirrors it: what the
//! native side last reported to Java, and its edits' UTF-16 offsets as byte
//! offsets into the field.
//!
//! Java numbers every edit it sends (`seq`) and predicts its result in its
//! own copy of the field. Each report echoes the last edit the app handled
//! in this generation (`ack`): Java keeps its copy while edits it sent are
//! newer than that, and otherwise takes the report, an outside change when
//! the text differs. So a report goes out whenever the field, its selection
//! or the acknowledged edit changes.

use crate::{TextField, input::utf16_to_byte};

/// The field state Java gets: `setTextField` arguments.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
	/// The input connection generation it belongs to.
	pub generation:  i64,
	/// The last edit handled in this generation (0: none).
	pub ack:         i64,
	/// The field (`None`: the focused input shows the keyboard no text).
	pub field:       Option<Mirror>,
	/// The field takes prose: the keyboard may suggest and autocorrect.
	pub autocorrect: bool,
	/// Publish composing revisions as edits instead of preedit.
	pub live:        bool,
}

/// A field's text with its selection in UTF-16 units, as Java strings
/// count.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mirror {
	/// The text.
	pub text:   String,
	/// Where the selection starts.
	pub anchor: usize,
	/// Where it ends (the caret).
	pub focus:  usize,
}

/// The field and acknowledged edit of the current generation, and whether
/// Java has yet to hear of them.
#[derive(Debug, Default)]
pub struct FieldSync {
	generation:  i64,
	ack:         i64,
	/// The text and its `(anchor, focus)` byte selection.
	field:       Option<(String, (usize, usize))>,
	autocorrect: bool,
	live:        bool,
	/// Something changed since the last [`FieldSync::report`].
	dirty:       bool,
}

impl FieldSync {
	/// A new input connection generation: no edit of it is handled yet.
	pub const fn restart(&mut self, generation: i64) {
		self.generation = generation;
		self.ack = 0;
		self.dirty = true;
	}

	/// The app is handling edit `seq` of the current generation; 0 numbers
	/// none (edit menu picks).
	pub const fn handling(&mut self, seq: i64) {
		if seq != 0 && seq != self.ack {
			self.ack = seq;
			self.dirty = true;
		}
	}

	/// The focused input's field and whether it takes prose; returns whether
	/// the field, its text or its selection changed.
	pub fn set_field(&mut self, field: Option<&TextField>, autocorrect: bool) -> bool {
		let same = match (&self.field, field) {
			(None, None) => true,
			(Some((text, selection)), Some(field)) => {
				*text == field.text && *selection == field.selection
			},
			_ => false,
		};
		if !same {
			self.field = field.map(|field| (field.text.clone(), field.selection));
			self.dirty = true;
		}
		let live = field.is_some_and(|field| field.live);
		if self.autocorrect != autocorrect || self.live != live {
			self.live = live;
			self.autocorrect = autocorrect;
			self.dirty = true;
		}
		!same
	}

	/// The field's byte range of an edit's UTF-16 `(anchor, focus)`, `None`
	/// without a field.
	pub fn select(&self, anchor: usize, focus: usize) -> Option<(usize, usize)> {
		let (text, _) = self.field.as_ref()?;
		Some((utf16_to_byte(text, anchor), utf16_to_byte(text, focus)))
	}

	/// The field has a non-empty selection, which an empty commit deletes.
	pub fn selected(&self) -> bool {
		self
			.field
			.as_ref()
			.is_some_and(|(_, (anchor, focus))| anchor != focus)
	}

	/// What Java has yet to hear, if anything changed since it last heard.
	pub fn report(&mut self) -> Option<Report> {
		if !std::mem::take(&mut self.dirty) {
			return None;
		}
		Some(Report {
			generation:  self.generation,
			ack:         self.ack,
			field:       self.field.as_ref().map(|(text, (anchor, focus))| Mirror {
				anchor: utf16_offset(text, *anchor),
				focus:  utf16_offset(text, *focus),
				text:   text.clone(),
			}),
			autocorrect: self.autocorrect,
			live:        self.live,
		})
	}
}

/// The UTF-16 offset of byte offset `byte` in `text`, floored to a
/// character boundary and clamped to its end.
fn utf16_offset(text: &str, byte: usize) -> usize {
	text[..text.floor_char_boundary(byte)]
		.chars()
		.map(char::len_utf16)
		.sum()
}

#[cfg(test)]
mod tests {
	use super::*;

	fn field(text: &str, selection: (usize, usize)) -> TextField {
		TextField { text: text.into(), selection, ..TextField::default() }
	}

	#[test]
	fn edit_offsets_become_field_bytes() {
		let mut sync = FieldSync::default();
		assert_eq!(sync.select(0, 1), None, "no field to select in");
		// "a😀b": 😀 is a surrogate pair (2 units) in 4 bytes.
		sync.set_field(Some(&field("a😀b", (0, 0))), false);
		assert_eq!(sync.select(1, 3), Some((1, 5)), "the emoji");
		assert_eq!(sync.select(4, 3), Some((6, 5)), "the direction holds");
		assert_eq!(sync.select(2, 2), Some((5, 5)), "inside the pair: after it");
		assert_eq!(sync.select(0, 99), Some((0, 6)), "clamped to the end");
	}

	#[test]
	fn reports_count_selections_in_utf16() {
		let mut sync = FieldSync::default();
		sync.set_field(Some(&field("é😀x", (6, 2))), true);
		let mirror = sync.report().and_then(|report| report.field);
		assert_eq!(mirror, Some(Mirror { text: "é😀x".into(), anchor: 3, focus: 1 }));
		sync.set_field(Some(&field("é😀x", (4, 99))), true);
		let mirror = sync.report().and_then(|report| report.field).unwrap();
		assert_eq!(
			(mirror.anchor, mirror.focus),
			(1, 4),
			"mid-character floors, past the end clamps"
		);
	}

	#[test]
	fn composition_policy_changes_without_moving_the_caret() {
		let mut sync = FieldSync::default();
		let mut input = field("@src", (4, 4));
		for live in [false, true, false] {
			input.live = live;
			sync.set_field(Some(&input), true);
			assert_eq!(sync.report().map(|report| report.live), Some(live));
			assert!(sync.report().is_none());
		}
	}

	#[test]
	fn a_handled_edit_reports_even_when_nothing_changed() {
		let mut sync = FieldSync::default();
		sync.restart(3);
		sync.set_field(Some(&field("ab", (2, 2))), false);
		let first = sync.report().unwrap();
		assert_eq!((first.generation, first.ack), (3, 0));
		assert_eq!(sync.report(), None, "nothing new");
		sync.set_field(Some(&field("ab", (2, 2))), false);
		assert_eq!(sync.report(), None, "the same field");

		sync.handling(7);
		assert_eq!(sync.report().map(|report| report.ack), Some(7), "Java may adopt its result");
		sync.handling(0);
		assert_eq!(sync.report(), None, "menu picks are no edits");

		sync.restart(4);
		let next = sync.report().unwrap();
		assert_eq!((next.generation, next.ack), (4, 0), "a new connection has handled nothing");
	}

	#[test]
	fn only_a_selection_is_deleted_by_an_empty_commit() {
		let mut sync = FieldSync::default();
		assert!(!sync.selected());
		sync.set_field(Some(&field("abc", (1, 1))), false);
		assert!(!sync.selected());
		sync.set_field(Some(&field("abc", (2, 1))), false);
		assert!(sync.selected());
	}
}
