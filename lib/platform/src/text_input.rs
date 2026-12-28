//! The focused text input as the host's text system sees it
//! ([`Host::set_text_input`](crate::Host::set_text_input)), and the text
//! fields handwriting may go to
//! ([`Event::FindTextFields`](crate::Event::FindTextFields)).
//!
//! Every host anchors input methods at the [`TextInput::caret`]. A host
//! whose text system reads and edits fields itself
//! ([`Host::reads_text_fields`](crate::Host::reads_text_fields): iOS and
//! Android, whose keyboards read the words around the caret to correct
//! them, and where Apple Pencil writes into fields, scratches words out and
//! circles them) also gets the focused field's value, selection and glyph
//! geometry ([`TextInput::field`]), and edits it back through
//! [`Event::SelectText`](crate::Event::SelectText) followed by
//! [`Event::Text`](crate::Event::Text).

use crate::Rect;

/// Text input is on: where the caret is and, on hosts that read fields, the
/// focused text field.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextInput {
	/// The caret, view points: where input methods anchor their candidates.
	pub caret:       Rect,
	/// The focused input's id (0 without one): it changes whenever focus
	/// moves to another input, so a host restarts its input method session
	/// there and a composition never commits into a different input.
	pub element:     u64,
	/// The text system may correct the words typed into the focused input
	/// (iOS autocorrection and its spell checking): it takes prose, as the
	/// HTML `spellcheck` state says. Hosts without such corrections ignore
	/// it.
	pub autocorrect: bool,
	/// The focused input takes a secret (a password): phone keyboards type
	/// it as one, suggesting and learning nothing (Android's password input
	/// type, iOS secure text entry). Other hosts ignore it.
	pub secret:      bool,
	/// The focused text field when the host reads fields: the text the app
	/// keeps for the focused input (a program's composer), else the focused
	/// field when it takes handwriting (an editable, visible field that is
	/// not a password). `None` for other elements whose app owns the text
	/// (a terminal's command line, a password), whose text system sees only
	/// what it types there itself (and compositions).
	pub field:       Option<TextField>,
}

/// A text field's value, selection and glyph geometry: what the text system
/// writes into and measures handwriting gestures against.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextField {
	/// The app's id for the field, as [`TextFieldFrame::id`] and
	/// [`Event::FocusTextField`](crate::Event::FocusTextField) name it.
	pub id:        u64,
	/// Publish composing revisions as edits instead of preedit.
	pub live:      bool,
	/// The field's box, view points: writing that starts inside it goes to
	/// it.
	pub frame:     Rect,
	/// The value.
	pub text:      String,
	/// The selection as `(anchor, focus)` byte offsets into `text` (equal
	/// for a caret).
	pub selection: (usize, usize),
	/// The value's visual lines in order; empty before layout and while an
	/// input method composes (the caret then stands for every position).
	pub lines:     Vec<TextLine>,
}

/// One visual line of a [`TextField`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextLine {
	/// The line's physical bounds in view points.
	pub rect:     Rect,
	/// Whether its character stops are on the vertical axis.
	pub vertical: bool,
	/// The byte offset and inline coordinate of each grapheme boundary.
	/// A line that ends in a line break ends before it.
	pub stops:    Vec<(usize, f64)>,
}

/// The system edit menu the app asks for over a text field or selected
/// text (iOS's `Host::show_edit_menu`): the items it offers, each of which
/// reaches the app as its [`Event::Command`](crate::Event::Command).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EditMenu {
	/// What the menu points at (the caret, the selection), view points: it
	/// shows beside it, never over it.
	pub rect:       Rect,
	/// Copy is offered.
	pub copy:       bool,
	/// Cut is offered.
	pub cut:        bool,
	/// Paste is offered (while the clipboard holds text).
	pub paste:      bool,
	/// Select All is offered.
	pub select_all: bool,
}

/// A text field that takes handwriting, as the app answers
/// [`Event::FindTextFields`](crate::Event::FindTextFields).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TextFieldFrame {
	/// The app's id for the field.
	pub id:    u64,
	/// Its box, view points.
	pub frame: Rect,
}
