//! Links to files.
//!
//! A link whose target is a path (a Markdown link or an `href` span naming a
//! path or a `file://` URL, its `#L12` position aside; [`target`]) asks the
//! host what is there ([`Output::StatFile`], answered by
//! [`crate::View::file_stat`]). One to a file or a folder wears its icon
//! before its text, as the Files pane draws it: `.sf-file` or `.sf-dir` >
//! `i.sf-file-ic > svg.ico` first. A generic file or folder icon before the
//! link ([`mark_entry`]) then gives way to it. Resting on a file's link
//! previews its lines in a hover card ([`crate::hovercard`]): the first
//! [`LINES`], or those around its line, read through the host
//! ([`Output::ReadFile`], at most [`HEAD_BYTES`]; [`head`]).
//!
//! A partial path the host does not find (`view/peek.rs`, written short
//! for a path the agent read in full) leads to the path in the history that
//! it ends: the last link in the document naming one, else a path the host
//! found for another link ([`alias`]). The link then opens, previews and
//! wears the icon of that file, as if written in full.
//!
//! Links reach the view that holds them as they are drawn: the `href` spans
//! [`crate::text`] draws and the links of `md` chunks are noted in their
//! document ([`note`], [`note_links`]), and each view takes its own after
//! its sync and fit ([`sweep`]). A view asks about each path once and keeps
//! the texts of its last [`KEEP`] previews.
//!
//! [`Output::StatFile`]: crate::Output::StatFile
//! [`Output::ReadFile`]: crate::Output::ReadFile

use std::{borrow::Cow, rc::Rc};

use serde_json::Value;
use stencil_hash::HashMap;
use stencil_icons::Entry;
use stencil_term::Document;
use stencil_ui::{Document as UiDocument, NodeId, Tag};
use tern_icons::Icon;

use crate::{
	kinds::chips,
	view::{Cx, FileKind, ReadId, State},
};

/// Most bytes a preview reads of a file.
pub const HEAD_BYTES: u64 = 256 << 10;
/// Lines a preview shows.
pub const LINES: usize = 12;
/// Lines a preview shows before the linked one.
const BEFORE: u32 = 3;
/// Most characters of a line a preview keeps (the card clips long lines).
const LINE_CHARS: usize = 240;
/// Texts read for previews a view keeps.
const KEEP: usize = 8;

/// Links drawn since their views last swept ([`note`]).
#[derive(Default)]
struct Noted(Vec<NodeId>);

/// Notes link `el` for its view's next [`sweep`].
pub(crate) fn note(ui: &mut UiDocument, el: NodeId) {
	ui.ext::<Noted>().0.push(el);
}

/// Notes the Markdown links (`a[href]`) under `root`, a chunk just drawn,
/// but those the program claims (`a[data-claimed]`), which name no file.
pub(crate) fn note_links(ui: &mut UiDocument, root: NodeId) {
	let mut stack = vec![root];
	let mut links = Vec::new();
	while let Some(n) = stack.pop() {
		if ui.node(n).tag() == Some(Tag::A)
			&& ui.attr(n, "href").is_some()
			&& ui.attr(n, "data-claimed").is_none()
		{
			links.push(n);
		}
		stack.extend_from_slice(ui.children(n));
	}
	if !links.is_empty() {
		ui.ext::<Noted>().0.extend(links);
	}
}

/// The target of link `el`: an `a`'s `href`, an `href` span's
/// (`.sf-link`) `data-href`.
pub(crate) fn href(ui: &UiDocument, el: NodeId) -> Option<Cow<'_, str>> {
	let attr = if ui.node(el).tag() == Some(Tag::A) {
		"href"
	} else if ui.has_class(el, "sf-link") {
		"data-href"
	} else {
		return None;
	};
	ui.attr(el, attr)?.text()
}

/// Whether link target `href` names a path ([`target`]).
pub(crate) fn names_path(href: &str) -> bool {
	let path = href.split('#').next().unwrap_or(href);
	!path.is_empty() && (path.starts_with("file:") || !scheme(path))
}

/// Link target `href` as the host is asked about it: the path (a
/// `file://` URL as written, any other path percent-decoded) and the line
/// its `#L12` position names. `None` for an address (`https:`, `mailto:`),
/// an in-page `#anchor` or nothing.
pub(crate) fn target(href: &str) -> Option<(String, Option<u32>)> {
	if !names_path(href) {
		return None;
	}
	let (path, fragment) = href
		.split_once('#')
		.map_or((href, None), |(path, fragment)| (path, Some(fragment)));
	let path = if path.starts_with("file:") {
		path.to_owned()
	} else {
		stencil_encoding::percent::decode_str_lossy(path).into_owned()
	};
	let line = fragment
		.and_then(|f| f.strip_prefix('L'))
		.and_then(|f| {
			f[..f.find(|c: char| !c.is_ascii_digit()).unwrap_or(f.len())]
				.parse()
				.ok()
		})
		.filter(|&line| line > 0);
	Some((path, line))
}

/// Link or image target `href` against directory `base` (an `md` node's
/// `cwd`): a relative path joined to it, `./` dropped; `None` for an
/// address, a `file://` URL, an in-page `#anchor` and a rooted path (`/`,
/// `~`, `\`, a Windows drive), which stay as written.
pub(crate) fn rebased(href: &str, base: &str) -> Option<String> {
	let bytes = href.as_bytes();
	let drive = bytes.len() > 1 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
	if !names_path(href) || href.starts_with("file:") || href.starts_with(['/', '~', '\\']) || drive
	{
		return None;
	}
	let rel = href.strip_prefix("./").unwrap_or(href);
	Some(format!("{}/{rel}", base.trim_end_matches(['/', '\\'])))
}

/// Joins the relative path links under `root` (`a[href]`, `href` spans
/// `.sf-link[data-href]`) to directory `base` ([`rebased`]), so opening,
/// [`sweep`]'s icons and previews read them from there; their text stays as
/// written. A link the program claims (`a[data-claimed]`) stays as written: a
/// scheme with a `.` (`com.example:open`) reads as a relative path here.
pub(crate) fn rebase_links(ui: &mut UiDocument, root: NodeId, base: &str) {
	let mut stack = vec![root];
	while let Some(n) = stack.pop() {
		let attr = if ui.attr(n, "data-claimed").is_some() {
			None
		} else if ui.node(n).tag() == Some(Tag::A) {
			Some("href")
		} else if ui.has_class(n, "sf-link") {
			Some("data-href")
		} else {
			None
		};
		if let Some(attr) = attr
			&& let Some(joined) = ui
				.attr(n, attr)
				.and_then(|v| v.text())
				.and_then(|href| rebased(&href, base))
		{
			ui.set_attr(n, attr, joined);
		}
		stack.extend_from_slice(ui.children(n));
	}
}

/// Whether `text` starts with a URL scheme (`https:`, `mailto:`), which a
/// Windows drive (`C:`) or a path does not.
fn scheme(text: &str) -> bool {
	text.split_once(':').is_some_and(|(scheme, _)| {
		scheme.len() > 1
			&& scheme.starts_with(|c: char| c.is_ascii_alphabetic())
			&& scheme
				.chars()
				.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-'))
	})
}

/// Path `path` (a [`target`]) as a person reads it: a `file://` URL's path
/// decoded, without the URL's host.
pub(crate) fn readable(path: &str) -> Cow<'_, str> {
	let Some(rest) = path.strip_prefix("file://") else {
		return Cow::Borrowed(path);
	};
	// `file://host/path` names `/path` on that host.
	let rest = if rest.starts_with('/') {
		rest
	} else {
		rest.find('/').map_or("", |i| &rest[i..])
	};
	stencil_encoding::percent::decode_str_lossy(rest)
}

/// The icon of what is at `path` (a [`target`]), as the Files pane draws
/// it; `None` for nothing there.
pub(crate) fn icon(path: &str, kind: FileKind) -> Option<Icon> {
	let entry = match kind {
		FileKind::File => Entry::File { exec: false },
		FileKind::Dir => Entry::Folder { open: false },
		FileKind::Missing => return None,
	};
	let path = readable(path);
	let path = path.trim_end_matches(['/', '\\']);
	let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
	Some(Icon::from(stencil_icons::Icon::for_entry(name, entry)))
}

/// Marks icon holder `el` `.sf-entry-icon` while it shows a generic file or
/// folder icon: the stylesheet hides it once the link beside it (in its row,
/// list item, tree row or table cell) wears the icon of what it names.
/// Other icons, such as a status, stay.
pub(crate) fn mark_entry(ui: &mut UiDocument, el: NodeId, icon: Option<Icon>) {
	ui.toggle_class(el, "sf-entry-icon", matches!(icon, Some(Icon::File | Icon::Folder)));
}

/// What a view knows of the paths its links name (see the module docs).
#[derive(Default)]
pub(crate) struct Files {
	/// Each path asked about: what it is, `None` until the host answers.
	kinds:    HashMap<String, Option<FileKind>>,
	/// Stats under way: the path each asks about.
	stats:    HashMap<ReadId, String>,
	/// Links waiting for their path's answer.
	waiting:  Vec<(NodeId, String)>,
	/// Answers came since the waiting links were looked at.
	answered: bool,
	/// The texts read for previews, by path, the newest last.
	heads:    Vec<(String, Head)>,
	/// The paths the document's links name, in its order, and the node
	/// count they were read at ([`alias`]).
	known:    Option<(usize, Vec<String>)>,
}

/// A preview's text ([`head`]).
#[derive(Clone)]
pub(crate) enum Head {
	/// The host reads it.
	Reading(ReadId),
	/// What it read.
	Text(Rc<str>),
	/// The file could not be read.
	Unreadable,
}

impl Files {
	/// Takes stat `id`'s answer ([`crate::View::file_stat`]).
	pub(crate) fn answer(&mut self, id: ReadId, kind: FileKind) {
		if let Some(path) = self.stats.remove(&id) {
			self.kinds.insert(path, Some(kind));
			self.answered = true;
		}
	}
}

/// Asks about the links noted in this view since the last sweep and gives
/// those whose answers came their icon; true when the DOM changed.
pub(crate) fn sweep(cx: &mut Cx<'_>) -> bool {
	let doc = cx.doc();
	let mut changed = false;
	// Looked at before it is taken: taking it marks the document changed.
	if cx.ui.ext_ref::<Noted>().is_some_and(|n| !n.0.is_empty()) {
		let noted = std::mem::take(&mut cx.ui.ext::<Noted>().0);
		let mut others = Vec::new();
		for el in noted {
			if !cx.ui.contains(el) {
				continue;
			}
			if cx
				.ui
				.inclusive_ancestors(el)
				.any(|a| cx.st.regions.contains(&a))
			{
				if let Some((path, _)) = href(cx.ui, el).and_then(|href| target(&href)) {
					changed |= resolve(cx.ui, cx.st, doc, el, path);
				}
			} else if cx.ui.is_attached(el) {
				// Another view's: its own sweep takes it.
				others.push(el);
			}
		}
		if !others.is_empty() {
			cx.ui.ext::<Noted>().0.extend(others);
		}
	}
	if std::mem::take(&mut cx.st.resources.files.answered) {
		for (el, path) in std::mem::take(&mut cx.st.resources.files.waiting) {
			if cx.ui.contains(el) {
				changed |= resolve(cx.ui, cx.st, doc, el, path);
			}
		}
	}
	changed
}

/// Gives link `el` the icon of what `path` is: at once when the host
/// answered, else once it does (asked the first time). A partial path the
/// host does not find is looked up in the history ([`alias`]), and the link
/// leads to the path found there. True when it drew an icon.
fn resolve(ui: &mut UiDocument, st: &mut State, doc: &Document, el: NodeId, path: String) -> bool {
	let kind = if let Some(kind) = st.resources.files.kinds.get(&path) {
		*kind
	} else {
		let id = st.stat_file(&path);
		let files = &mut st.resources.files;
		files.stats.insert(id, path.clone());
		files.kinds.insert(path.clone(), None);
		None
	};
	match kind {
		None => {
			st.resources.files.waiting.push((el, path));
			false
		},
		// A longer path each time: the lookup ends.
		Some(FileKind::Missing) => alias(&mut st.resources.files, doc, &path)
			.is_some_and(|found| resolve(ui, st, doc, el, found)),
		Some(kind) => decorate(ui, el, &path, kind),
	}
}

/// Whether `path` (a [`target`]) may be the end of a longer one: relative,
/// not to the working directory on purpose (`./`, `../`), a folder in it.
fn partial(path: &str) -> bool {
	!path.starts_with(['/', '\\', '~'])
		&& !path.starts_with("./")
		&& !path.starts_with("../")
		&& !path.starts_with("file:")
		&& !path
			.get(1..3)
			.is_some_and(|drive| drive == ":\\" || drive == ":/")
		&& path.contains(['/', '\\'])
}

/// Whether `full` ends in path `part` at a separator.
fn ends_in(full: &str, part: &str) -> bool {
	full.len() > part.len()
		&& full.ends_with(part)
		&& full[..full.len() - part.len()].ends_with(['/', '\\'])
}

/// The path that partial path `path` ([`partial`]) is the end of, as the
/// history names it: the last link in the document whose path ends in it,
/// else a path the host found for another link. `None` when none does.
fn alias(files: &mut Files, doc: &Document, path: &str) -> Option<String> {
	if !partial(path) {
		return None;
	}
	// Read again only as nodes come: a reply streaming in names no new link
	// of a node's own.
	if files
		.known
		.as_ref()
		.is_none_or(|(len, _)| *len != doc.len())
	{
		files.known = Some((doc.len(), named(doc)));
	}
	let known = files
		.known
		.as_ref()
		.map_or(&[][..], |(_, paths)| paths.as_slice());
	let ends = |candidate: &&String| ends_in(&readable(candidate), path);
	known.iter().rev().find(ends).cloned().or_else(|| {
		files
			.kinds
			.iter()
			.filter(|(_, kind)| matches!(kind, Some(FileKind::File | FileKind::Dir)))
			.map(|(candidate, _)| candidate)
			.find(ends)
			.cloned()
	})
}

/// The paths the links of `doc`'s nodes name (any `href` or `path` in their
/// props), as [`target`]s, in document order.
fn named(doc: &Document) -> Vec<String> {
	/// Gathers the paths of prop `key`'s `value` and of what it holds.
	fn gather(key: &str, value: &Value, out: &mut Vec<String>) {
		match value {
			Value::String(href) if key == "href" || key == "path" => {
				out.extend(target(href).map(|(path, _)| path));
			},
			Value::Object(map) => map.iter().for_each(|(key, value)| gather(key, value, out)),
			Value::Array(items) => items.iter().for_each(|item| gather(key, item, out)),
			_ => {},
		}
	}
	let mut out = Vec::new();
	let mut stack = vec![doc.root()];
	while let Some(node) = stack.pop() {
		for (key, value) in node.props() {
			gather(key, value, &mut out);
		}
		stack.extend(node.children().iter().rev().filter_map(|id| doc.get(id)));
	}
	out
}

/// `path` (a [`target`]) as a link's target: a bare path's `%` and `#`
/// escaped, as [`target`] reads them back.
fn href_of(path: &str) -> Cow<'_, str> {
	if path.starts_with("file:") || !path.contains(['%', '#']) {
		return Cow::Borrowed(path);
	}
	Cow::Owned(path.replace('%', "%25").replace('#', "%23"))
}

/// Points link `el` at `path`, its `#L12` position kept, when it led to
/// another (a partial path found in the history, [`alias`]).
fn retarget(ui: &mut UiDocument, el: NodeId, path: &str) {
	let Some(href) = href(ui, el).map(Cow::into_owned) else {
		return;
	};
	if target(&href).is_some_and(|(own, _)| own == path) {
		return;
	}
	let fragment = href.find('#').map_or("", |at| &href[at..]);
	let to = format!("{}{fragment}", href_of(path));
	if ui.node(el).tag() == Some(Tag::A) {
		ui.set_attr(el, "title", to.clone());
		ui.set_attr(el, "href", to);
	} else {
		ui.set_attr(el, "title", crate::text::link_title(&to));
		ui.set_attr(el, "data-href", to);
	}
}

/// Puts the icon of what `path` is ([`icon`]) first in link `el`, once;
/// true when it drew one.
fn decorate(ui: &mut UiDocument, el: NodeId, path: &str, kind: FileKind) -> bool {
	let Some(glyph) = icon(path, kind) else {
		return false;
	};
	retarget(ui, el, path);
	let first = ui.children(el).first().copied();
	if first.is_some_and(|c| ui.has_class(c, "sf-file-ic")) {
		return false;
	}
	ui.add_class(
		el,
		if kind == FileKind::Dir {
			"sf-dir"
		} else {
			"sf-file"
		},
	);
	let ic = ui.create(Tag::I);
	ui.add_class(ic, "sf-file-ic");
	ui.insert_before(el, ic, first);
	chips::append_icon(ui, ic, glyph);
	true
}

/// The text a preview of `path` shows, asked of the host the first time
/// ([`HEAD_BYTES`] of it).
pub(crate) fn head(st: &mut State, path: &str) -> Head {
	let at = st.resources.files.heads.iter().position(|(p, _)| p == path);
	let head = match at {
		Some(at) => st.resources.files.heads.remove(at).1,
		None => Head::Reading(st.read_file(path, Some(HEAD_BYTES))),
	};
	let head = match head {
		Head::Reading(id) => match st.take_read(id) {
			Some(Ok(text)) => Head::Text(Rc::from(text)),
			Some(Err(_)) => Head::Unreadable,
			None => Head::Reading(id),
		},
		known => known,
	};
	let shown = head.clone();
	let heads = &mut st.resources.files.heads;
	heads.push((path.to_owned(), head));
	if heads.len() > KEEP
		&& let (_, Head::Reading(id)) = heads.remove(0)
	{
		// Its text, if it came, is nobody's now.
		st.take_read(id);
	}
	shown
}

/// The lines a preview of `text` shows: [`LINES`] from a few before `line`,
/// else from the first, and the first one's number. `None` for binary text
/// or no lines there.
pub(crate) fn excerpt(text: &str, line: Option<u32>) -> Option<(u32, Vec<String>)> {
	if text.contains('\0') {
		return None;
	}
	let first = line.map_or(1, |line| line.saturating_sub(BEFORE).max(1));
	let lines: Vec<String> = text
		.lines()
		.skip(first as usize - 1)
		.take(LINES)
		.map(|line| line.chars().take(LINE_CHARS).collect())
		.collect();
	(!lines.is_empty()).then_some((first, lines))
}

#[cfg(test)]
mod tests {
	use std::fmt::Write as _;

	use super::*;

	#[test]
	fn targets_are_paths_and_file_urls_with_their_line() {
		assert_eq!(target("src/a.rs#L12C4"), Some(("src/a.rs".into(), Some(12))));
		assert_eq!(target("src/100%25.md#L10-L20"), Some(("src/100%.md".into(), Some(10))));
		assert_eq!(
			target("file:///tmp/a%20b.rs"),
			Some(("file:///tmp/a%20b.rs".into(), None)),
			"a URL as written: the host reads it"
		);
		assert_eq!(target(r"C:\x\a.rs"), Some((r"C:\x\a.rs".into(), None)), "a drive is no scheme");
		assert_eq!(target("https://x.dev/a.rs"), None);
		assert_eq!(target("mailto:me@x.dev"), None);
		assert_eq!(target("#usage"), None);
		assert_eq!(target("a.rs#L0"), Some(("a.rs".into(), None)));
	}

	#[test]
	fn a_relative_path_joins_the_md_nodes_folder_and_the_rest_stay() {
		assert_eq!(rebased("docs/a.md:12", "/repo/"), Some("/repo/docs/a.md:12".into()));
		assert_eq!(rebased("./img/x.png", "/repo"), Some("/repo/img/x.png".into()));
		assert_eq!(rebased("../b.md#L3", "~/work"), Some("~/work/../b.md#L3".into()));
		for kept in
			["/abs/a.md", "~/a.md", r"C:\x\a.md", r"\\srv\a.md", "file:///a.md", "https://x.dev/a.png"]
		{
			assert_eq!(rebased(kept, "/repo"), None, "{kept}");
		}
		assert_eq!(rebased("data:image/png;base64,AA", "/repo"), None);
		assert_eq!(rebased("#usage", "/repo"), None);
	}

	#[test]
	fn a_partial_path_ends_a_longer_one_at_a_separator() {
		assert!(partial("view/peek.rs"));
		assert!(!partial("peek.rs"), "a bare name");
		assert!(!partial("./view/peek.rs"));
		assert!(!partial("/work/view/peek.rs"));
		assert!(!partial(r"C:\view\peek.rs"));
		assert!(!partial("file:///view/peek.rs"));
		assert!(ends_in("/work/crates/x/src/view/peek.rs", "view/peek.rs"));
		assert!(!ends_in("/work/crates/x/src/preview/peek.rs", "view/peek.rs"));
		assert!(!ends_in("view/peek.rs", "view/peek.rs"), "itself");
	}

	#[test]
	fn a_file_url_reads_as_its_decoded_path_without_its_host() {
		assert_eq!(readable("file:///tmp/a%20b.rs"), "/tmp/a b.rs");
		assert_eq!(readable("file://mac/Users/me/a.rs"), "/Users/me/a.rs");
		assert_eq!(readable("src/a.rs"), "src/a.rs");
	}

	#[test]
	fn an_excerpt_starts_a_few_lines_before_the_linked_one() {
		let text = (1..=40).fold(String::new(), |mut text, n| {
			let _ = write!(text, "line {n}\r\n");
			text
		});
		let (first, lines) = excerpt(&text, Some(20)).expect("lines");
		assert_eq!(first, 17);
		assert_eq!(lines.len(), LINES);
		assert_eq!(lines[3], "line 20");
		assert_eq!(excerpt(&text, Some(2)).map(|(first, _)| first), Some(1));
		let (first, lines) = excerpt(&text, Some(39)).expect("the end");
		assert_eq!((first, lines.len()), (36, 5));
		assert_eq!(excerpt(&text, Some(60)), None, "past its end");
		assert_eq!(excerpt("a\0b", None), None, "binary");
	}
}
