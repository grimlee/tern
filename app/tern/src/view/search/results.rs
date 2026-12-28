//! The project search's result set: the files a search streams in, the
//! rows they list (a file, then its matching lines) and the selection over
//! them, and the background highlighting of the lines that show.

use std::{borrow::Cow, cell::OnceCell, ops::Range, path::PathBuf};

use stencil_files::search::{File, Line, SearchOptions, preview_line_replacements};
use stencil_highlight::Token;
use stencil_i18n::tr;

use super::{
	Fields,
	light::{Landed, Light},
};

/// One file's matching lines.
pub(super) struct Group {
	/// Its path below the searched root, `/`-separated.
	pub path:      String,
	/// Its lines are folded away.
	pub collapsed: bool,
	/// How many matches its lines hold.
	pub matches:   usize,
	/// Its matching lines, in order.
	pub lines:     Vec<Line>,
	/// Its lines' highlighting, started once one of them shows.
	light:         OnceCell<Light>,
}

/// A row of the list. Rows, keys and the selection all index the same
/// list, rebuilt from a file on when one folds or loses lines.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum At {
	/// A file's head.
	File(usize),
	/// A matching line of a file.
	Hit { file: usize, line: usize },
}

/// A row's content, borrowed while the list binds it.
pub(super) enum Row<'a> {
	File(&'a Group),
	/// A matching line and its syntax tokens so far.
	Hit(&'a Line, &'a [(Token, Range<usize>)]),
}

/// The stream of the search under way, or of the last one.
#[derive(Default)]
pub(super) struct Results {
	/// The hub's ticket for the search.
	pub ticket:     Option<u64>,
	/// The search ended: every file was searched, a bound was reached, or
	/// it failed.
	pub done:       bool,
	/// The folder searched, as the hub names it.
	pub root:       Option<PathBuf>,
	/// The files with matches, in the order they came.
	pub files:      Vec<Group>,
	/// The rows, in order.
	pub index:      Vec<At>,
	/// The selected row.
	pub selected:   Option<usize>,
	/// How many matches the files hold.
	pub matches:    usize,
	/// A bound stopped the search: these are the first matches.
	pub capped:     bool,
	/// Why the search or a replace failed.
	pub error:      Option<String>,
	/// Replace All waits for its confirmation.
	pub confirming: bool,
}

impl Results {
	/// The ticket of the search while it streams.
	pub fn pending(&self) -> Option<u64> {
		self.ticket.filter(|_| !self.done)
	}

	/// Takes a streamed batch: the hub's name for the folder searched, more
	/// files, and whether the search ended (`capped`: at a bound).
	pub fn stream(&mut self, root: &str, files: &mut Vec<File>, done: bool, capped: bool) {
		self.root.get_or_insert_with(|| PathBuf::from(root));
		for file in files.drain(..) {
			self.push(file);
		}
		if done {
			self.done = true;
			self.capped = capped;
		}
	}

	/// Ends the stream, which takes no more files: its ticket, to end at
	/// the hub, while it streamed.
	pub fn cut(&mut self) -> Option<u64> {
		self.ticket.take_if(|_| !self.done)
	}

	/// Adds a streamed file; the first matching line takes the selection
	/// while nothing holds it, so ⏎ opens the top match.
	pub fn push(&mut self, file: File) {
		let matches = file
			.lines
			.iter()
			.map(|line| line.ranges.len().max(1))
			.sum::<usize>();
		self.matches += matches;
		let i = self.files.len();
		self.files.push(Group {
			path: file.path,
			collapsed: false,
			matches,
			lines: file.lines,
			light: OnceCell::new(),
		});
		let first = self.index.len();
		self.index_file(i);
		if self.selected.is_none() {
			self.selected =
				(first..self.index.len()).find(|&i| matches!(self.index[i], At::Hit { .. }));
		}
	}

	fn index_file(&mut self, file: usize) {
		self.index.push(At::File(file));
		let group = &self.files[file];
		if !group.collapsed {
			self
				.index
				.extend((0..group.lines.len()).map(|line| At::Hit { file, line }));
		}
	}

	/// Runs `edit` on file `file` and its successors (a fold, a dismissal),
	/// re-listing them. The selection keeps its row, or failing that its
	/// position.
	pub fn edit(&mut self, file: usize, edit: impl FnOnce(&mut Self)) {
		let selected = self.selected.map(|i| (self.key(i), i));
		let first = self
			.index
			.iter()
			.position(|&at| at == At::File(file))
			.expect("indexed file");
		edit(self);
		self.index.truncate(first);
		for i in file..self.files.len() {
			self.index_file(i);
		}
		self.selected = selected.and_then(|(key, i)| {
			self
				.find(key)
				.or_else(|| (!self.index.is_empty()).then(|| i.min(self.index.len() - 1)))
		});
	}

	/// Moves the selection a row down or up, staying at the ends; the first
	/// move from none selects the first row.
	pub fn step(&mut self, down: bool) {
		let last = self.index.len().checked_sub(1);
		self.selected = match self.selected {
			None => last.map(|_| 0),
			Some(i) if down => Some(last.map_or(i, |last| (i + 1).min(last))),
			Some(i) => Some(i.saturating_sub(1)),
		};
	}

	/// Row `index`'s identity: its file's path and, for a hit, its line
	/// number, which survive the rebuilds that shift indices.
	pub fn key(&self, index: usize) -> u64 {
		match self.index[index] {
			At::File(file) => stencil_hash::hash(("file", &self.files[file].path)),
			At::Hit { file, line } => {
				let group = &self.files[file];
				stencil_hash::hash(("hit", &group.path, group.lines[line].number))
			},
		}
	}

	/// The row with key `key`.
	pub fn find(&self, key: u64) -> Option<usize> {
		(0..self.index.len()).find(|&i| self.key(i) == key)
	}

	/// Row `index`'s content. A file's first hit to show starts highlighting
	/// its lines in the background, `landed` telling as their colors land
	/// ([`Self::sync`]); until then its hits are plain.
	pub fn row(&self, index: usize, landed: &Landed) -> Row<'_> {
		match self.index[index] {
			At::File(file) => Row::File(&self.files[file]),
			At::Hit { file, line } => {
				let group = &self.files[file];
				let hit = &group.lines[line];
				let light = group
					.light
					.get_or_init(|| Light::start(&group.path, &group.lines, landed));
				Row::Hit(hit, light.tokens(hit.number))
			},
		}
	}

	/// Pulls the highlighting that landed since the last call; whether any
	/// did.
	pub fn sync(&mut self) -> bool {
		Light::sync_all(self.files.iter_mut().filter_map(|g| g.light.get_mut()))
	}

	/// Every row's key and a hash of what it shows: a search's lines never
	/// change, so a hit redraws only for the selection, a replacement
	/// preview or its file's highlighting landing.
	pub fn items<'a>(&'a self, fields: &Fields) -> impl Iterator<Item = (u64, u64)> + 'a {
		let replace = fields.replace_open;
		let preview = replace.then(|| {
			stencil_hash::hash((
				&fields.query,
				&fields.replacement,
				fields.case_mode,
				fields.regex,
				fields.whole_word,
			))
		});
		let hit = stencil_hash::hash((self.ticket, preview));
		self.index.iter().enumerate().map(move |(i, at)| {
			let selected = self.selected == Some(i);
			let content = match *at {
				At::File(file) => {
					let group = &self.files[file];
					stencil_hash::hash((group.collapsed, group.matches, replace, selected))
				},
				At::Hit { file, .. } => {
					let landed = self.files[file].light.get().map(Light::landed);
					stencil_hash::hash((hit, selected, landed))
				},
			};
			(self.key(i), content)
		})
	}

	/// The status line: the error, the progress, or the tally.
	pub fn status(&self) -> String {
		if let Some(error) = &self.error {
			return error.clone();
		}
		if self.pending().is_some() && self.files.is_empty() {
			return tr!("core.search.searching").into_owned();
		}
		let tally = tr!("core.search.tally", count = self.matches, files = self.files.len());
		if self.pending().is_some() {
			tr!("core.search.progress", tally = tally)
		} else if self.capped {
			tr!("core.search.capped", tally = tally)
		} else {
			tally
		}
	}

	/// What Replace All asks before it replaces.
	pub fn question(&self) -> String {
		tr!("core.search.confirm", count = self.matches, files = self.files.len())
	}
}

/// A hit's text in runs, each with its class: matches marked, or while
/// Replace shows, each match struck through and followed by what replaces
/// it; the text between them in its `tokens`' `.tk-*` classes.
pub(super) fn snippet<'a>(
	line: &'a Line,
	tokens: &[(Token, Range<usize>)],
	fields: &Fields,
	preview: Option<&SearchOptions>,
) -> Vec<(&'static str, Cow<'a, str>)> {
	let text = line.text.as_str();
	let mut runs = Vec::new();
	let mut cursor = 0;
	let previews = preview.map_or_else(Vec::new, |options| {
		preview_line_replacements(text, &fields.query, &fields.replacement, options)
	});
	let span = |range: &std::ops::Range<u32>| {
		let s = (range.start as usize).min(text.len());
		(s, (range.end as usize).min(text.len()).max(s))
	};
	if previews.is_empty() {
		for range in &line.ranges {
			let (s, e) = span(range);
			plain(&mut runs, text, cursor, s, tokens);
			if e > s {
				runs.push(("ps-mark", Cow::Borrowed(&text[s..e])));
			}
			cursor = e;
		}
	} else {
		for (range, expanded) in previews {
			let (s, e) = span(&range);
			plain(&mut runs, text, cursor, s, tokens);
			runs.push(("ps-del", Cow::Borrowed(&text[s..e])));
			if !expanded.is_empty() {
				runs.push(("ps-ins", Cow::Owned(expanded)));
			}
			cursor = e;
		}
	}
	plain(&mut runs, text, cursor, text.len(), tokens);
	runs
}

/// The unmarked runs of `text` from `from` to `to`: each token's stretch
/// in its class, the rest plain.
fn plain<'a>(
	runs: &mut Vec<(&'static str, Cow<'a, str>)>,
	text: &'a str,
	from: usize,
	to: usize,
	tokens: &[(Token, Range<usize>)],
) {
	let mut at = from;
	for (token, range) in tokens.iter().filter(|(_, r)| r.end > from && r.start < to) {
		let (s, e) = (range.start.max(from), range.end.min(to));
		if s > at {
			runs.push(("", Cow::Borrowed(&text[at..s])));
		}
		runs.push((token.class(), Cow::Borrowed(&text[s..e])));
		at = e;
	}
	if to > at {
		runs.push(("", Cow::Borrowed(&text[at..to])));
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn file(path: &str, numbers: &[u32]) -> File {
		File {
			path:  path.into(),
			lines: numbers
				.iter()
				.map(|&number| Line {
					number,
					column: 1,
					text: String::from("needle"),
					ranges: vec![0..6],
					before: Vec::new(),
					after: Vec::new(),
				})
				.collect(),
		}
	}

	/// The first match is selected as it streams in, and a later file
	/// leaves the selection where it is.
	#[test]
	fn the_first_hit_takes_the_selection_once() {
		let mut results = Results::default();
		results.push(file("a.rs", &[3, 9]));
		assert_eq!(results.selected, Some(1));
		results.step(true);
		results.push(file("b.rs", &[1]));
		assert_eq!(results.selected, Some(2));
		assert_eq!(results.matches, 3);
	}

	/// Folding the selected file's lines away keeps the selection on its
	/// row; dismissing the selected line moves it to the row now there.
	#[test]
	fn edits_keep_the_selected_row_or_its_place() {
		let mut results = Results::default();
		results.push(file("a.rs", &[3, 9]));
		results.push(file("b.rs", &[1]));
		results.selected = Some(3);
		let key = results.key(3);
		results.edit(0, |r| r.files[0].collapsed = true);
		assert_eq!(results.index.len(), 3);
		assert_eq!(results.selected.map(|i| results.key(i)), Some(key));
		results.edit(1, |r| {
			r.files[1].lines.remove(0);
			r.files.remove(1);
		});
		assert_eq!(results.index.len(), 1);
		assert_eq!(results.selected, Some(0));
	}

	/// A match keeps its mark over a token running through it, and the
	/// token's stretches either side take the token's class.
	#[test]
	fn tokens_color_the_text_around_the_matches() {
		let mut line = file("a.rs", &[1]).lines.remove(0);
		line.text = String::from("let s = \"needle\";");
		line.ranges[0] = 9..15;
		let tokens = [(Token::Keyword, 0..3), (Token::String, 8..16)];
		let runs = snippet(&line, &tokens, &Fields::default(), None);
		let runs: Vec<_> = runs.iter().map(|(class, text)| (*class, &**text)).collect();
		assert_eq!(runs, [
			("tk-keyword", "let"),
			("", " s = "),
			("tk-string", "\""),
			("ps-mark", "needle"),
			("tk-string", "\""),
			("", ";"),
		]);
	}

	/// ↑ and ↓ stop at the ends instead of wrapping.
	#[test]
	fn steps_stop_at_the_ends() {
		let mut results = Results::default();
		results.step(true);
		assert_eq!(results.selected, None);
		results.push(file("a.rs", &[1]));
		results.step(false);
		results.step(false);
		assert_eq!(results.selected, Some(0));
		results.step(true);
		results.step(true);
		assert_eq!(results.selected, Some(1));
	}
}
