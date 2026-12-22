//! The prompt editor's state machine (Hermes `composer.ts`). Tern draws the
//! `editor` node, its caret and its selection; the text, keys, undo history,
//! kill ring, prompt history and pasted images live here. Offsets are UTF-16
//! code units, as TSP's `cursor` and `edit` events count them.

use std::{
	collections::VecDeque,
	path::{Path, PathBuf},
	time::{Duration, Instant},
};

use stencil_filetype::{Class, FileType};
use stencil_textbuf::segment::{
	self, next_grapheme, prev_grapheme, word_left as prev_word, word_right as next_word,
};
use tern_sdk::{Key, wire::Edit};

use crate::history::{Browse, Dir, History};

/// Typing within this window joins one undo step.
const UNDO_MERGE: Duration = Duration::from_millis(800);
/// The undo steps kept.
const UNDO_LIMIT: usize = 200;

/// An image or media file attached to the next prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Attachment {
	Image {
		/// The encoded image.
		data:    Vec<u8>,
		/// Its MIME type (`image/png`).
		mime:    String,
		/// Its thumbnail in Tern, uploaded once on paste and kept while queued or
		/// restored.
		preview: Option<Preview>,
	},
	Media {
		path: PathBuf,
		kind: FileType,
	},
}

/// The attachment chip kind for audio, video and PDF files.
pub const fn media_kind(kind: FileType) -> Option<&'static str> {
	match kind.class() {
		Class::Audio => Some("audio"),
		Class::Video => Some("video"),
		_ if matches!(kind, FileType::Pdf) => Some("pdf"),
		_ => None,
	}
}

/// A pasted image as Tern holds it for the composer's chip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preview {
	/// The blob id Tern draws (and zooms) it from.
	pub blob: String,
	/// Its size in pixels, when its header says.
	pub size: Option<(u32, u32)>,
}

impl Attachment {
	/// `data` of type `mime`, not yet previewed.
	pub const fn new(data: Vec<u8>, mime: String) -> Self {
		Self::Image { data, mime, preview: None }
	}

	/// Attaches an existing audio, video or PDF file by absolute path.
	pub fn media(path: &Path) -> Option<Self> {
		let kind = FileType::from_path(path)?;
		media_kind(kind)?;
		(path.is_absolute() && path.is_file()).then(|| Self::Media { path: path.to_owned(), kind })
	}

	/// Uploads the image to Tern for its chip; the bytes the agent gets stay
	/// as pasted. An upload that fails leaves the plain pill.
	pub fn upload_preview(&mut self, upload: impl FnOnce(Vec<u8>, &str) -> Option<String>) {
		if let Self::Image { data, mime, preview } = self
			&& let Some(blob) = upload(data.clone(), mime)
		{
			let size = stencil_image::info(data).ok().map(|i| (i.width, i.height));
			*preview = Some(Preview { blob, size });
		}
	}
}

/// What a key asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyResult {
	/// The key isn't the composer's.
	Ignored,
	/// The composer used it.
	Handled,
	/// Enter: send the draft.
	Submit,
}

/// The text and caret an undo step restores.
#[derive(Clone, Debug)]
struct Snapshot {
	text:   String,
	cursor: usize,
}

/// The prompt editor: text, caret, undo/redo, prompt history, kill ring and
/// attachments, driven by keys and Tern's native edits.
#[derive(Debug)]
pub struct Composer {
	/// The draft.
	pub text:    String,
	/// The caret, in UTF-16 units.
	pub cursor:  usize,
	/// The caret's byte offset used by editing operations.
	byte_cursor: usize,
	/// Bumped on every change, so the app knows to render.
	pub rev:     u64,
	undo:        VecDeque<Snapshot>,
	redo:        Vec<Snapshot>,
	/// When the last mergeable edit happened; `None` ends the typing burst.
	last_edit:   Option<Instant>,
	/// The kill ring's one entry (`ctrl+y` yanks it).
	kill:        String,
	/// The history entry shown while browsing it.
	browse:      Browse,
	history:     History,
	attachments: Vec<(u64, Attachment)>,
}

impl Composer {
	/// An empty composer browsing `history`.
	pub const fn new(history: History) -> Self {
		Self {
			text: String::new(),
			cursor: 0,
			byte_cursor: 0,
			rev: 0,
			undo: VecDeque::new(),
			redo: Vec::new(),
			last_edit: None,
			kill: String::new(),
			browse: Browse::new(),
			history,
			attachments: Vec::new(),
		}
	}

	/// Replaces the draft (one undo step), the caret at `cursor` or the end.
	pub fn set(&mut self, text: impl Into<String>, cursor: Option<usize>) {
		self.record(false);
		self.text = text.into();
		let end = len16(&self.text);
		self.place(byte_of(&self.text, cursor.unwrap_or(end)));
		self.changed();
	}

	/// Clears the draft after a submit, remembering it in the prompt history.
	pub fn take(&mut self) -> String {
		let text = std::mem::take(&mut self.text);
		self.history.push(&text);
		self.undo.clear();
		self.redo.clear();
		self.last_edit = None;
		self.browse.reset();
		self.cursor = 0;
		self.byte_cursor = 0;
		self.changed();
		text
	}

	/// Types `s` at the caret; consecutive typing merges into one undo step.
	pub fn insert(&mut self, s: &str) {
		self.record(true);
		let at = self.at();
		self.text.insert_str(at, s);
		self.place(at + s.len());
		self.changed();
	}

	/// Replaces UTF-16 `[from, to)` with `s` as its own undo step, the caret
	/// after it: completions and pastes.
	pub fn splice(&mut self, from: usize, to: usize, s: &str) {
		self.replace(from, to, s, from + len16(s), false);
	}

	/// A TSP `edit` event from Tern's native editing; ignored when the text
	/// changed since Tern saw it (`len` differs).
	pub fn edit(&mut self, edit: &Edit) {
		if edit.len != len16(&self.text) {
			return;
		}
		if edit.from == edit.to && edit.text.is_empty() {
			self.place(byte_of(&self.text, edit.cursor));
			self.changed();
			return;
		}
		// Native typing arrives one character per edit: those join the typing
		// burst like keys do.
		let mut chars = edit.text.chars();
		let typed =
			edit.from == edit.to && chars.next().is_some_and(|c| c != '\n') && chars.next().is_none();
		self.replace(edit.from, edit.to, &edit.text, edit.cursor, typed);
	}

	/// Restores the text before the last undo step.
	pub fn undo(&mut self) {
		let Some(prev) = self.undo.pop_back() else {
			return;
		};
		let now = Snapshot {
			text:   std::mem::replace(&mut self.text, prev.text),
			cursor: self.byte_cursor,
		};
		self.redo.push(now);
		self.place(prev.cursor);
		self.last_edit = None;
		self.changed();
	}

	/// Reapplies the last undone step.
	pub fn redo(&mut self) {
		let Some(next) = self.redo.pop() else {
			return;
		};
		let now = Snapshot {
			text:   std::mem::replace(&mut self.text, next.text),
			cursor: self.byte_cursor,
		};
		self.undo.push_back(now);
		self.place(next.cursor);
		self.last_edit = None;
		self.changed();
	}

	/// Handles one editing key: readline motions and kills, history on ↑/↓
	/// at the first/last line, undo/redo, pastes and typing.
	pub fn key(&mut self, key: &Key) -> KeyResult {
		let Key { alt, ctrl, meta, shift, .. } = *key;
		let name = key.name.as_str();
		let at = self.at();
		let text = self.text.as_str();
		if name == "paste" {
			// One undo step of its own, never merged with the typing around it.
			let s = key
				.text
				.as_deref()
				.unwrap_or_default()
				.replace("\r\n", "\n")
				.replace('\r', "\n");
			self.splice(self.cursor, self.cursor, &s);
			return KeyResult::Handled;
		}
		// Ctrl+J is a line feed, as in Claude Code's prompt.
		if name == "enter" || key.is("ctrl+j") {
			if shift || alt || name == "j" {
				self.insert("\n");
				return KeyResult::Handled;
			}
			if text[..at].ends_with('\\') {
				self.splice(self.cursor - 1, self.cursor, "\n");
				return KeyResult::Handled;
			}
			return KeyResult::Submit;
		}
		// Ctrl+_ undoes too, as readline and Claude Code have it.
		if key.is("ctrl+_") {
			self.undo();
			return KeyResult::Handled;
		}
		if (ctrl || meta) && name == "z" {
			if shift {
				self.redo();
			} else {
				self.undo();
			}
			return KeyResult::Handled;
		}
		if ctrl && !meta && !alt {
			match name {
				"a" => self.move_to(line_start(text, at)),
				"e" => self.move_to(line_end(text, at)),
				"b" => self.move_to(prev_grapheme(text, at)),
				"f" => self.move_to(next_grapheme(text, at)),
				"d" => self.remove(at, next_grapheme(text, at)),
				"k" => {
					// At a line's end, kill the newline itself (readline joins the
					// lines).
					let end = line_end(text, at);
					let to = if end == at {
						next_grapheme(text, end)
					} else {
						end
					};
					self.cut(at, to);
				},
				"u" => self.cut(line_start(text, at), at),
				"w" | "backspace" => self.cut(prev_word(text, at), at),
				"y" => {
					if !self.kill.is_empty() {
						let kill = self.kill.clone();
						self.splice(self.cursor, self.cursor, &kill);
					}
				},
				"delete" => self.cut(at, next_word(text, at)),
				"home" => self.move_to(0),
				"end" => self.move_to(text.len()),
				"left" => self.move_to(prev_word(text, at)),
				"right" => self.move_to(next_word(text, at)),
				_ => return KeyResult::Ignored,
			}
			return KeyResult::Handled;
		}
		// Readline's Meta word keys (Alt+B/F/D), as terminals send them.
		if alt && !ctrl && !meta && matches!(name, "b" | "f" | "d") {
			match name {
				"b" => self.move_to(prev_word(text, at)),
				"f" => self.move_to(next_word(text, at)),
				_ => self.cut(at, next_word(text, at)),
			}
			return KeyResult::Handled;
		}
		match name {
			"backspace" if meta => self.cut(line_start(text, at), at),
			"backspace" => {
				let from = if alt {
					prev_word(text, at)
				} else {
					prev_grapheme(text, at)
				};
				self.remove(from, at);
			},
			"delete" => {
				let to = if alt {
					next_word(text, at)
				} else {
					next_grapheme(text, at)
				};
				self.remove(at, to);
			},
			"left" => self.move_to(if meta {
				line_start(text, at)
			} else if alt {
				prev_word(text, at)
			} else {
				prev_grapheme(text, at)
			}),
			"right" => self.move_to(if meta {
				line_end(text, at)
			} else if alt {
				next_word(text, at)
			} else {
				next_grapheme(text, at)
			}),
			"home" => self.move_to(line_start(text, at)),
			"end" => self.move_to(line_end(text, at)),
			"up" if meta => self.move_to(0),
			"up" => self.vertical(Dir::Up),
			"down" if meta => self.move_to(text.len()),
			"down" => self.vertical(Dir::Down),
			_ => match key.text.as_deref() {
				Some(s) if !ctrl && !meta => self.insert(s),
				_ => return KeyResult::Ignored,
			},
		}
		KeyResult::Handled
	}

	/// The prompts sent before, oldest first.
	pub fn history(&self) -> &[String] {
		self.history.items()
	}

	/// Applies a native edit, turning dropped media paths into removable chips.
	pub fn edit_draft(&mut self, edit: &Edit) {
		if edit.text.len() > 1
			&& edit.len == len16(&self.text)
			&& self.attach_paths_at(&edit.text, edit.from, edit.to)
		{
			return;
		}
		self.edit(edit);
	}

	/// Attaches pasted media and inserts other paths at the caret.
	pub fn attach_paths(&mut self, text: &str) -> bool {
		self.attach_paths_at(text, self.cursor, self.cursor)
	}

	fn attach_paths_at(&mut self, text: &str, from: usize, to: usize) -> bool {
		let Some((files, rest)) = crate::prompt::media_paths(text) else {
			return false;
		};
		for file in files {
			self.attach(file);
		}
		if from != to || !rest.is_empty() {
			self.splice(from, to, &rest);
		}
		true
	}

	/// Adds a pasted image or media file to the draft.
	pub fn attach(&mut self, attachment: Attachment) {
		if matches!(attachment, Attachment::Media { .. })
			&& self.attachments.iter().any(|(_, a)| *a == attachment)
		{
			return;
		}
		self.attachments.push((self.rev, attachment));
		self.changed();
	}

	/// Removes the attachment identified by its chip's key.
	pub fn detach(&mut self, key: u64) {
		if let Some(index) = self.attachments.iter().position(|(id, _)| *id == key) {
			self.attachments.remove(index);
			self.changed();
		}
	}

	/// The attachments in order, keyed by the revision at which each was added.
	pub fn attachments(&self) -> &[(u64, Attachment)] {
		&self.attachments
	}

	/// Hands the attachments to a prompt, clearing them.
	pub fn take_attachments(&mut self) -> Vec<Attachment> {
		if self.attachments.is_empty() {
			return Vec::new();
		}
		self.changed();
		self.attachments.drain(..).map(|(_, file)| file).collect()
	}

	/// The caret's byte offset.
	const fn at(&self) -> usize {
		self.byte_cursor
	}

	/// Puts the caret at byte offset `byte`.
	fn place(&mut self, byte: usize) {
		self.byte_cursor = byte;
		self.cursor = len16(&self.text[..byte]);
	}

	/// Replaces UTF-16 `[from, to)` with `s`, the caret at UTF-16 `cursor`.
	fn replace(&mut self, from: usize, to: usize, s: &str, cursor: usize, merge: bool) {
		self.record(merge);
		let from = byte_of(&self.text, from);
		let to = byte_of(&self.text, to).max(from);
		self.text.replace_range(from..to, s);
		self.place(byte_of(&self.text, cursor));
		self.changed();
	}

	/// Moves the caret to line `dir`, or past the first/last line into the
	/// prompt history, falling back to the text's start or end when history
	/// does not step.
	fn vertical(&mut self, dir: Dir) {
		let text = self.text.as_str();
		let at = self.at();
		let start = line_start(text, at);
		let end = line_end(text, at);
		let edge = match dir {
			Dir::Up => start == 0,
			Dir::Down => end == text.len(),
		};
		if edge {
			if !self.browse_history(dir) {
				let to = match dir {
					Dir::Up => 0,
					Dir::Down => self.text.len(),
				};
				self.move_to(to);
			}
			return;
		}
		let col = len16(&text[start..at]);
		let target = match dir {
			Dir::Up => line_start(text, prev_grapheme(text, start)),
			Dir::Down => next_grapheme(text, end),
		};
		let line = &text[target..line_end(text, target)];
		// The same UTF-16 column can fall inside a wider grapheme (an emoji) on
		// the target line.
		let to = target + segment::snap(line, byte_of(line, col));
		self.move_to(to);
	}

	/// Steps through the prompt history; stepping past the newest entry
	/// restores the unsent draft. Returns whether history stepped.
	fn browse_history(&mut self, dir: Dir) -> bool {
		let Some(text) = self.browse.step(&self.history, &self.text, dir) else {
			return false;
		};
		self.text = text;
		self.place(self.text.len());
		self.changed();
		true
	}

	/// Moves the caret to byte offset `to`, ending the typing burst.
	fn move_to(&mut self, to: usize) {
		if to != self.at() {
			self.place(to.min(self.text.len()));
			self.last_edit = None;
			self.changed();
		}
	}

	/// Deletes bytes `[from, to)` as part of the typing burst.
	fn remove(&mut self, from: usize, to: usize) {
		if from == to {
			return;
		}
		self.record(true);
		self.text.replace_range(from..to, "");
		self.place(from);
		self.changed();
	}

	/// Deletes bytes `[from, to)` into the kill ring, as its own undo step.
	fn cut(&mut self, from: usize, to: usize) {
		if from >= to {
			return;
		}
		self.kill = self.text[from..to].to_owned();
		self.record(false);
		self.text.replace_range(from..to, "");
		self.place(from);
		self.changed();
	}

	/// Saves an undo step; a typing burst (`merge`) within
	/// [`UNDO_MERGE`] of the last one joins it.
	fn record(&mut self, merge: bool) {
		let now = Instant::now();
		let burst = self
			.last_edit
			.is_some_and(|last| now.duration_since(last) <= UNDO_MERGE);
		if !merge || !burst || self.undo.is_empty() {
			self
				.undo
				.push_back(Snapshot { text: self.text.clone(), cursor: self.byte_cursor });
			if self.undo.len() > UNDO_LIMIT {
				self.undo.pop_front();
			}
		}
		self.last_edit = merge.then_some(now);
		self.redo.clear();
		self.browse.reset();
	}

	/// Marks a change for the next render.
	const fn changed(&mut self) {
		self.rev += 1;
	}
}

/// `text`'s length in UTF-16 units.
fn len16(text: &str) -> usize {
	text.chars().map(char::len_utf16).sum()
}

/// The byte offset of UTF-16 offset `at` in `text`: clamped to its end, and
/// back to the character's start inside a surrogate pair.
fn byte_of(text: &str, at: usize) -> usize {
	let mut units = 0;
	for (i, c) in text.char_indices() {
		let next = units + c.len_utf16();
		if next > at {
			return i;
		}
		units = next;
	}
	text.len()
}

/// The start of the line holding byte offset `at`.
fn line_start(text: &str, at: usize) -> usize {
	segment::line_at(text, at).0
}

/// The end of the line holding byte offset `at` (its newline).
fn line_end(text: &str, at: usize) -> usize {
	segment::line_at(text, at).1
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn mixed_drop_keeps_other_paths_in_the_edited_range() {
		let dir = tempfile::tempdir().unwrap();
		let pdf = dir.path().join("brief.pdf");
		let notes = dir.path().join("my notes.txt");
		std::fs::write(&pdf, b"%PDF").unwrap();
		std::fs::write(&notes, b"notes").unwrap();
		let text = format!("'{}'", notes.display());
		let mut composer = Composer::new(History::default());
		composer.set("see this.", None);
		composer.edit_draft(&Edit {
			text: format!("{text} '{}'", pdf.display()),
			from: 4,
			to: 8,
			len: 9,
			..Edit::default()
		});
		assert_eq!(composer.text, format!("see {text}."));
		assert!(
			matches!(composer.attachments(), [(_, Attachment::Media { path, .. })] if *path == pdf)
		);
	}

	fn key(name: &str) -> Key {
		Key::named(name)
	}

	fn typed(c: &mut Composer, text: &str) {
		for ch in text.chars() {
			c.key(&Key { text: Some(ch.to_string()), ..Key::named(ch.to_string()) });
		}
	}

	fn history(items: &[&str]) -> History {
		let mut history = History::default();
		for item in items {
			history.push(item);
		}
		history
	}

	#[test]
	fn ignores_an_edit_whose_len_is_stale() {
		let mut c = Composer::new(History::default());
		c.set("hello", None);
		let mut edit =
			Edit { from: 0, to: 0, text: "X".into(), cursor: 1, len: 4, ..Edit::default() };
		c.edit(&edit);
		assert_eq!(c.text, "hello");
		edit.len = 5;
		c.edit(&edit);
		assert_eq!(c.text, "Xhello");
		assert_eq!(c.cursor, 1);
	}

	#[test]
	fn a_typing_burst_is_one_undo_step_until_the_window_passes() {
		let mut c = Composer::new(History::default());
		typed(&mut c, "abc");
		// Two seconds pass before the next keys.
		c.last_edit = c
			.last_edit
			.and_then(|t| t.checked_sub(Duration::from_secs(2)));
		typed(&mut c, "de");
		c.undo();
		assert_eq!(c.text, "abc");
		c.undo();
		assert_eq!(c.text, "");
		c.redo();
		assert_eq!(c.text, "abc");
	}

	#[test]
	fn ctrl_j_breaks_the_line_and_ctrl_underscore_undoes_as_in_claude_code() {
		let ctrl = |name: &str| Key { ctrl: true, ..Key::named(name) };
		let mut c = Composer::new(History::default());
		typed(&mut c, "one");
		assert_eq!(c.key(&ctrl("j")), KeyResult::Handled, "Ctrl+J doesn't send");
		typed(&mut c, "two");
		assert_eq!(c.text, "one\ntwo");
		assert_eq!(c.key(&ctrl("enter")), KeyResult::Submit);
		c.set("", None);
		c.key(&ctrl("_"));
		assert_eq!(c.text, "one\ntwo", "a cleared draft comes back");
	}

	#[test]
	fn history_browse_restores_the_unsent_draft() {
		let mut c = Composer::new(history(&["first", "second"]));
		typed(&mut c, "draft");
		c.key(&key("up"));
		assert_eq!(c.text, "second");
		c.key(&key("up"));
		assert_eq!(c.text, "first");
		c.key(&key("down"));
		c.key(&key("down"));
		assert_eq!(c.text, "draft");
		assert_eq!(c.take(), "draft");
		c.key(&key("up"));
		assert_eq!(c.text, "draft", "a sent prompt joins the history");
	}

	#[test]
	fn unicode_motion_and_undo_keep_wire_cursor_in_sync() {
		let mut c = Composer::new(History::default());
		c.set("a👩‍💻b", None);
		c.key(&key("left"));
		c.key(&key("backspace"));
		assert_eq!(c.text, "ab");
		assert_eq!(c.cursor, 1);
		c.undo();
		assert_eq!(c.text, "a👩‍💻b");
		assert_eq!(c.cursor, 6);
		c.redo();
		assert_eq!(c.cursor, 1);
	}

	#[test]
	fn moves_between_lines_before_reaching_history() {
		let mut c = Composer::new(history(&["old"]));
		c.set("one\ntwo", None);
		c.key(&key("up"));
		assert_eq!(c.text, "one\ntwo");
		assert_eq!(c.cursor, 3);
	}

	#[test]
	fn down_on_last_line_moves_to_end_when_not_browsing_history() {
		let mut c = Composer::new(history(&["old"]));
		c.set("first line\nsecond line", Some(14));
		c.key(&key("down"));
		assert_eq!(c.text, "first line\nsecond line");
		assert_eq!(c.cursor, len16("first line\nsecond line"));
	}

	#[test]
	fn up_on_first_line_moves_to_start_when_history_cannot_step() {
		let mut c = Composer::new(History::default());
		c.set("first line\nsecond line", Some(5));
		c.key(&key("up"));
		assert_eq!(c.cursor, 0);

		let mut c = Composer::new(history(&["oldest"]));
		c.key(&key("up"));
		assert_eq!(c.text, "oldest");
		assert_eq!(c.cursor, 6);
		c.key(&key("up"));
		assert_eq!(c.text, "oldest");
		assert_eq!(c.cursor, 0);
	}

	#[test]
	fn editing_a_recalled_prompt_ends_history_browsing() {
		let mut c = Composer::new(history(&["old"]));
		typed(&mut c, "draft");
		c.key(&key("up"));
		assert_eq!(c.text, "old");
		typed(&mut c, " edited");
		c.key(&key("left"));
		c.key(&key("left"));
		c.key(&key("down"));
		assert_eq!(c.text, "old edited");
		assert_eq!(c.cursor, len16("old edited"));
	}
}
