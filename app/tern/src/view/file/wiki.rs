//! Wikilinks in rendered Markdown: the notes `[[` lists, and what a
//! `[[name]]` opens.
//!
//! When the palette opens in a file block, the Markdown files under the
//! block's checkout (else its folder; a note's, its pane's folder) are
//! walked on the block's host ([`crate::browse::Source::walk`]: git's
//! excludes, bounded) and handed to the editor as they arrive, relative to
//! the document's folder, nearest first. A walk of the same folder serves
//! the next `[[` at once for [`FRESH_MS`].
//!
//! ⌘-clicking `[[name]]` (a click while read-only) opens `name.md` beside
//! the document when it exists, else the nearest note in its vault or
//! checkout, walking even without a prior completion. When there is no match it
//! offers to create it beside the document: Create opens it as a new file
//! and saves it at once, so it exists on disk. `[[name#Heading]]` scrolls
//! to the heading, `[[#Heading]]` in the document itself.

use stencil_kit::{Dialog, DialogHandle};
use tern_icons::Icon;

use super::*;

/// How long a finished walk answers the next `[[` without walking again
/// (ms).
const FRESH_MS: f64 = 10_000.0;

/// The wikilinks' state ([`Files::wiki`]).
#[derive(Default)]
pub(super) struct Wiki {
	/// The last walk for notes.
	walk:     Option<Walk>,
	/// The create question on screen.
	asking:   Option<DialogHandle>,
	/// Files a Create opened, saved once they load.
	creating: Vec<FileRef>,
}

/// An unresolved click. Wait for the complete walk before ranking matches.
struct Link {
	file:    FileRef,
	name:    String,
	heading: Option<String>,
	beside:  bool,
}

/// A walk for the Markdown files under a folder.
struct Walk {
	/// The host walked.
	host:    HostId,
	/// The document folder whose vault or checkout was discovered.
	dir:     PathBuf,
	/// Click waiting on this walk, if any.
	link:    Option<Link>,
	/// The folder walked.
	root:    PathBuf,
	/// The walk.
	listing: crate::browse::Listing,
	/// The Markdown files it found so far (absolute).
	found:   Vec<PathBuf>,
	/// It ended.
	done:    bool,
	/// When it started (`ui.now`).
	started: f64,
	/// The block whose palette asked last: it gets every batch.
	block:   u64,
}

/// Whether `path` names a Markdown file.
fn is_markdown(path: &Path) -> bool {
	path
		.extension()
		.and_then(|e| e.to_str())
		.is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
}

/// The host and folder block `id`'s links resolve from: its file's folder,
/// or a note's pane's.
fn base(app: &Tern, id: u64) -> Option<(HostId, PathBuf)> {
	let pane = app.session.pane(id)?;
	let block = pane.file()?;
	let dir = if block.is_note() {
		pane.dir.path.clone()
	} else {
		block.file.dir()
	};
	(!dir.as_os_str().is_empty()).then_some((block.file.host, dir))
}

/// Block `id`'s wikilink palette opened: hands it the notes found under
/// its folder, walking for them unless a walk of it is fresh.
pub(super) fn notes(app: &mut Tern, id: u64) {
	let Some((host, dir)) = base(app, id) else {
		send(app, id, Rc::from(Vec::<String>::new()));
		return;
	};
	search(app, id, host, dir, None);
}

fn search(app: &mut Tern, id: u64, host: HostId, dir: PathBuf, link: Option<Link>) {
	let now = app.ui.now;
	if let Some(walk) = app.files.wiki.walk.as_mut().filter(|w| {
		w.host == host
			&& w.dir == dir
			&& (w.link.is_none() || w.block == id)
			&& (!w.done || now - w.started < FRESH_MS)
	}) {
		walk.block = id;
		if link.is_some() {
			walk.link = link;
		}
		if walk.done || !walk.found.is_empty() {
			answer(app, id);
		}
		return;
	}
	discover(app, id, host, dir.clone(), dir, ".obsidian", link);
}

/// Probe on the document's host, not the client's filesystem. A worktree
/// may have a `.git` file rather than a directory.
fn discover(
	app: &mut Tern,
	id: u64,
	host: HostId,
	dir: PathBuf,
	root: PathBuf,
	marker: &'static str,
	link: Option<Link>,
) {
	let file = FileRef { host, path: root.join(marker) };
	stat(app, &file, move |app, result| {
		if !base(app, id).is_some_and(|(h, d)| h == host && d == dir) {
			return;
		}
		if let Err(error) = &result
			&& !matches!(error, wire::Error::NotFound)
		{
			stencil_kit::toast(
				&mut app.ui,
				&stencil_i18n::tr!("files_carly.editor.wiki_links"),
				&error.to_string(),
			);
		} else if result.is_ok() {
			start(app, id, host, dir, root, link);
		} else if marker == ".obsidian" {
			discover(app, id, host, dir, root, ".git", link);
		} else if let Some(parent) = root.parent().filter(|p| p.parent().is_some()) {
			discover(app, id, host, dir, parent.to_owned(), ".obsidian", link);
		} else {
			start(app, id, host, dir.clone(), dir, link);
		}
	});
}

fn start(app: &mut Tern, id: u64, host: HostId, dir: PathBuf, root: PathBuf, link: Option<Link>) {
	let _span = tracing::debug_span!("wiki_walk", root = %root.display()).entered();
	let now = app.ui.now;
	let listing = app
		.session
		.source_of(id)
		.walk(&root, false, app.service_wake(Capability::Files));
	app.files.wiki.walk = Some(Walk {
		host,
		dir,
		root,
		listing,
		found: Vec::new(),
		done: false,
		started: now,
		block: id,
		link,
	});
}

/// Takes what the walk found since; the block that asked gets the notes.
pub(super) fn poll(app: &mut Tern) {
	let Some(walk) = app.files.wiki.walk.as_mut().filter(|w| !w.done) else {
		return;
	};
	let (entries, done) = walk.listing.drain();
	if entries.is_empty() && !done {
		return;
	}
	let root = &walk.root;
	walk.found.extend(
		entries
			.into_iter()
			.filter(|e| !e.dir)
			.map(|e| root.join(&e.rel))
			.filter(|p| is_markdown(p)),
	);
	walk.done = done;
	if done && let Some(error) = walk.listing.error() {
		app.files.wiki.walk = None;
		stencil_kit::toast(&mut app.ui, &stencil_i18n::tr!("files_carly.editor.wiki_links"), &error);
		return;
	}
	let block = walk.block;
	answer(app, block);
}

/// Hands block `id` the notes found but its own, relative to its folder,
/// nearest first.
fn answer(app: &mut Tern, id: u64) {
	let (Some((host, dir)), Some(walk)) = (base(app, id), app.files.wiki.walk.as_mut()) else {
		return;
	};
	if host != walk.host || dir != walk.dir {
		return;
	}
	if walk.link.is_some() {
		if walk.done
			&& let Some(link) = walk.link.take()
		{
			if let Some(path) = pick(&walk.found, &dir, &walk.root, &link.name) {
				go(app, id, &path, link.heading, link.beside);
			} else {
				ask(app, id, link.file, link.beside);
			}
		}
		return;
	}
	let own = app
		.session
		.pane(id)
		.and_then(Pane::file)
		.map(|b| &b.file.path);
	let mut notes: Vec<String> = walk
		.found
		.iter()
		.filter(|p| Some(*p) != own)
		.filter_map(|p| relative_link(&dir, p))
		.collect();
	notes.sort_by_key(|p| p.matches('/').count());
	send(app, id, notes.into());
}

/// Gives block `id`'s rendered Markdown `notes`.
fn send(app: &mut Tern, id: u64, notes: Rc<[String]>) {
	let Some(handle) = file_handle(app, id) else {
		return;
	};
	handle.with_view(&mut app.ui, |ui, view| {
		if let Some(md) = view.markdown() {
			md.with_view(ui, |ui, md| md.set_wiki_notes(ui, notes));
		}
	});
}

/// `[[target]]` was opened in block `id` (`beside`: ⌥ held).
pub(super) fn open(app: &mut Tern, id: u64, target: &str, beside: bool) {
	let (name, heading) = target
		.split_once('#')
		.map_or((target, None), |(name, heading)| (name, Some(heading.trim())));
	// Obsidian names the heading by its text; a block scrolls to its anchor.
	let heading = heading
		.filter(|h| !h.is_empty())
		.map(stencil_markdown::anchor::slug);
	let name = name.trim();
	if name.is_empty() {
		// `[[#Heading]]`: this document's heading.
		if let Some(heading) = heading
			&& let Some(block) = app.session.pane_mut(id).and_then(Pane::file_mut)
		{
			block.heading = Some(heading);
			app.render();
		}
		return;
	}
	let Some((host, dir)) = base(app, id) else {
		return;
	};
	let written = if is_markdown(Path::new(name)) {
		name.to_owned()
	} else {
		format!("{name}.md")
	};
	let path = paths::linked_path(host, &dir, &written);
	let file = FileRef { host, path };
	stat(app, &file.clone(), move |app, stat| {
		if !base(app, id).is_some_and(|(h, d)| h == host && d == dir) {
			return;
		}
		if matches!(stat, Err(wire::Error::NotFound)) {
			search(app, id, host, dir, Some(Link { file, name: written, heading, beside }));
		} else {
			go(app, id, &file.path, heading, beside);
		}
	});
}

/// After the document-relative stat, a qualified path names a note from
/// the root. Rank bare names by directory hops, breaking ties by path.
fn pick(found: &[PathBuf], dir: &Path, root: &Path, name: &str) -> Option<PathBuf> {
	let name = Path::new(name);
	let stem = name.file_stem()?;
	let qualified = name.components().count() > 1;
	let depth = dir.components().count();
	let parent = name.parent();
	found
		.iter()
		.filter(|path| {
			path.file_stem() == Some(stem)
				&& (!qualified || path.strip_prefix(root).ok().and_then(Path::parent) == parent)
		})
		.min_by_key(|path| {
			let common = dir
				.components()
				.zip(path.components())
				.take_while(|(a, b)| a == b)
				.count();
			(depth + path.components().count() - 2 * common, *path)
		})
		.cloned()
}

#[test]
fn wiki_matches_from_the_document_then_the_vault() {
	let root = Path::new("/vault");
	let dir = Path::new("/vault/sub/deep");
	let files = ["/vault/b.md", "/vault/sub/b.md", "/vault/sub/c.md", "/vault/other/sub/c.md"]
		.map(PathBuf::from);
	assert_eq!(pick(&files, dir, root, "b.md"), Some(files[1].clone()));
	assert_eq!(pick(&files, dir, root, "sub/c.md"), Some(files[2].clone()));
	assert_eq!(pick(&files, root, root, "c.md"), Some(files[2].clone()));
	assert_eq!(pick(&files, dir, root, "missing/c.md"), None);
}

/// Opens `path` from block `id` as its links open (in place, `beside`
/// with ⌥; always beside a note, which a file would replace), at `heading`.
fn go(app: &mut Tern, id: u64, path: &Path, heading: Option<String>, beside: bool) {
	let beside = beside
		|| app
			.session
			.pane(id)
			.and_then(Pane::file)
			.is_some_and(|b| b.is_note());
	let target = OpenTarget::Path {
		path:     path.to_string_lossy().into_owned(),
		line:     None,
		col:      None,
		fragment: heading,
	};
	let mods = Modifiers { alt: beside, ..Modifiers::default() };
	super::code_host::open(app, id, &target, mods);
}

/// Offers to create `file`, which a wikilink in block `id` names, in an
/// alert over the panel: Create (⏎) or Cancel (Esc).
fn ask(app: &mut Tern, id: u64, file: FileRef, beside: bool) {
	if let Some(open) = app.files.wiki.asking.take() {
		open.close(&mut app.ui);
	}
	let title = stencil_i18n::tr!("files_carly.file_wiki.create_title", name = file.name());
	let folder = crate::session::display_path(&file.dir());
	let detail = stencil_i18n::tr!("files_carly.file_wiki.create_detail", folder = folder.as_str());
	let panel = app.regions.panel;
	let handle = Dialog::new(title)
		.alert()
		.icon(Icon::FilePlus)
		.subtitle(detail)
		.primary(stencil_i18n::tr!("files_carly.file_wiki.create"), move |doc| {
			let file = file.clone();
			crate::view::defer(doc, move |app| {
				if let Some(open) = app.files.wiki.asking.take() {
					open.close(&mut app.ui);
				}
				app.files.wiki.creating.push(file.clone());
				go(app, id, &file.path, None, beside);
			});
		})
		.on_close(|doc| crate::view::defer(doc, |app| app.files.wiki.asking = None))
		.open(&mut app.ui, panel);
	app.files.wiki.asking = Some(handle);
}

/// Document `doc` loaded: a note a Create opened is saved at once, so it
/// exists on disk.
pub(super) fn loaded(app: &mut Tern, doc: u64, now: f64) {
	let Files { docs, doc_index, wiki, client, .. } = &mut app.files;
	let Some(d) = doc_index.get(&doc).copied().and_then(|i| docs.get_mut(i)) else {
		return;
	};
	let Some(at) = wiki.creating.iter().position(|f| *f == d.file) else {
		return;
	};
	wiki.creating.swap_remove(at);
	if !d.new_file {
		return;
	}
	d.saving = Some(now);
	d.savers.push_back(None);
	d.save_failed = None;
	let over = d.over.take();
	client.save(doc, None, over);
}
