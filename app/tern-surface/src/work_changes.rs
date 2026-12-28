//! File changes recorded by the tools in one work fold. Never resolve a path:
//! it names the transcript's patch, not a file to reopen.

use std::{
	cmp::Ordering,
	collections::{BTreeMap, VecDeque},
	ops::Range,
};

use serde_json::Value;
use stencil_diff::patch::parse_patch;
use stencil_term::{Document, Kind, Node, surface::part};

use crate::{
	fold::Stat,
	kinds::diff::{self, Hunk, Op},
	props::Props,
	text,
};

/// The selected run's files, in path order.
#[derive(Default)]
pub struct Changes {
	pub files: Vec<ChangedFile>,
}

/// Counts and successive captured hunks for one path, in transcript order.
pub struct ChangedFile {
	pub path:    String,
	pub added:   u64,
	pub removed: u64,
	pub hunks:   Vec<Hunk>,
	/// Net operation the recorded patches show, never the live Git status:
	/// `Modified` unless a patch header or the tool shows the file created,
	/// deleted or renamed.
	pub change:  FileChange,
}

/// A file operation the inspector can label without consulting the checkout.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FileChange {
	Added,
	Deleted,
	Modified,
	Renamed,
}

impl FileChange {
	pub(crate) const fn badge(self) -> (&'static str, &'static str) {
		match self {
			Self::Added => ("added", "A"),
			Self::Deleted => ("deleted", "D"),
			Self::Modified => ("modified", "M"),
			Self::Renamed => ("renamed", "R"),
		}
	}

	/// The run's net operation when `next` follows `self` on one path: a file
	/// the run created stays added, one it deleted and wrote again was
	/// modified.
	const fn then(self, next: Self) -> Self {
		match (self, next) {
			(_, Self::Deleted) => Self::Deleted,
			(Self::Deleted, _) => Self::Modified,
			(Self::Added, _) => Self::Added,
			(Self::Renamed, _) | (_, Self::Renamed) => Self::Renamed,
			_ => Self::Modified,
		}
	}
}

/// One child of a directory in path order. A folder spans its descendant
/// files; `slash` is the end of its compacted name in the first path.
pub(crate) struct Branch {
	pub files: Range<usize>,
	pub slash: Option<usize>,
}

/// One visible directory or file in a limited preview.
pub struct TreeRow<'a> {
	pub name:  &'a str,
	pub depth: usize,
	pub file:  Option<&'a ChangedFile>,
}

impl Changes {
	/// Freeze the selected tool calls, retaining their recorded lines. Paths
	/// below `dir` (where the program works, absolute) read relative to it.
	pub(crate) fn capture<'a>(
		doc: &Document,
		ids: impl Iterator<Item = &'a str>,
		dir: &str,
	) -> Self {
		Self::collect(doc, ids, dir, true)
	}

	/// Its files as a tree lists them: every folder's subfolders before its
	/// loose files, each in name order.
	pub(crate) fn folders_first(mut self) -> Self {
		self.files.sort_by(|a, b| tree_order(&a.path, &b.path));
		self
	}

	/// The same paths and totals for a preview, without copying patch lines.
	pub(crate) fn summary<'a>(
		doc: &Document,
		ids: impl Iterator<Item = &'a str>,
		dir: &str,
	) -> Self {
		Self::collect(doc, ids, dir, false)
	}

	fn collect<'a>(
		doc: &Document,
		ids: impl Iterator<Item = &'a str>,
		dir: &str,
		full: bool,
	) -> Self {
		let mut capture = Capture { doc, dir, full, files: BTreeMap::new() };
		for node in ids.filter_map(|id| doc.get(id)) {
			if let Some(name) = tool(node) {
				capture.call(node, name);
			}
		}
		Self {
			files: capture
				.files
				.into_iter()
				.map(|(path, (s, hunks, change))| ChangedFile {
					path,
					added: s.added,
					removed: s.removed,
					hunks,
					change,
				})
				.collect(),
		}
	}

	/// The children of the directory `offset` bytes into the paths of
	/// `files`, a range in path or tree order ([`Self::folders_first`]).
	pub(crate) fn branches(
		&self,
		Range { mut start, end }: Range<usize>,
		offset: usize,
	) -> impl Iterator<Item = Branch> + '_ {
		std::iter::from_fn(move || {
			if start >= end {
				return None;
			}
			let first = start;
			let path = &self.files[first].path;
			let slash = path[offset..].find('/').map(|i| offset + i);
			let cut = if let Some(slash) = slash {
				let prefix = &path[..=slash];
				start += self.files[first..end].partition_point(|f| f.path.starts_with(prefix));
				// Every path in the sorted range shares the directories common
				// to its endpoints. Fold a single-child directory chain at once.
				let last = &self.files[start - 1].path;
				Some(
					path[slash..]
						.bytes()
						.zip(last[slash..].bytes())
						.take_while(|(a, b)| a == b)
						.enumerate()
						.filter_map(|(i, (a, _))| (a == b'/').then_some(slash + i))
						.last()
						.unwrap_or(slash),
				)
			} else {
				start += 1;
				None
			};
			Some(Branch { files: first..start, slash: cut })
		})
	}

	/// Spend the row budget breadth first, then present the admitted rows
	/// in tree order. A chain of directories with no branch takes one row.
	pub(crate) fn tree(&self, limit: usize) -> (Vec<TreeRow<'_>>, usize) {
		let mut rows = Vec::new();
		let mut omitted = self.files.len();
		let mut folders = VecDeque::from([(0..omitted, 0, 0)]);
		while let Some((files, offset, depth)) = folders.pop_front() {
			for Branch { files, slash } in self.branches(files, offset).take(limit - rows.len()) {
				let start = files.start;
				let file = &self.files[start];
				if let Some(cut) = slash {
					let name = if cut == offset {
						"/"
					} else {
						&file.path[offset..cut]
					};
					rows.push((start, TreeRow { name, depth, file: None }));
					folders.push_back((files, cut + 1, depth + 1));
				} else {
					rows.push((start, TreeRow { name: &file.path[offset..], depth, file: Some(file) }));
					omitted -= 1;
				}
			}
			if rows.len() == limit {
				break;
			}
		}
		rows.sort_unstable_by_key(|(at, row)| (*at, row.depth));
		(rows.into_iter().map(|(_, row)| row).collect(), omitted)
	}
}

/// Compares two paths as a tree lists them: folders before files.
fn tree_order(mut a: &str, mut b: &str) -> Ordering {
	loop {
		match (a.split_once('/'), b.split_once('/')) {
			(Some((x, below_a)), Some((y, below_b))) if x == y => (a, b) = (below_a, below_b),
			(Some((x, _)), Some((y, _))) => return x.cmp(y),
			(Some(_), None) => return Ordering::Less,
			(None, Some(_)) => return Ordering::Greater,
			(None, None) => return a.cmp(b),
		}
	}
}

/// A tool boundary, including the dialect's role-named tool cards. Other
/// fold members (thoughts, receipts, chat) cannot supply a patch.
fn tool(node: &Node) -> Option<&str> {
	match node.kind() {
		Kind::Tool => Some(
			Props(node.props())
				.str("name")
				.or_else(|| part::omp_tool(node))
				.unwrap_or_default(),
		),
		Kind::Card => part::omp_tool(node),
		_ => None,
	}
}

fn path_span(value: Option<&Value>) -> Option<&str> {
	value?.as_array()?.iter().find_map(|s| {
		s.get("s")?
			.as_str()?
			.split_whitespace()
			.any(|token| token == "path")
			.then(|| s.get("t")?.as_str())
			.flatten()
	})
}

fn target(p: Props<'_>) -> Option<&str> {
	if let Some(path) = p.str("path").filter(|p| !p.is_empty()) {
		return Some(path);
	}
	if p.str("targetKind").is_some_and(|kind| kind != "path") {
		return None;
	}
	p.str("target")
		.or_else(|| path_span(p.get("target")))
		.map(|s| text::split_line_suffix(s).0)
		.filter(|s| !s.is_empty())
		.or_else(|| p.str("href")?.strip_prefix("file://")?.split('#').next())
}

/// The source a write put down: the text of its one `code` node, an
/// after-image of the whole file (omp's says `N lines`, not `+N`). Several
/// code nodes don't say which is the file.
fn written<'d>(doc: &'d Document, node: &'d Node) -> Option<&'d str> {
	let mut codes = doc.children(node).filter(|k| k.kind() == Kind::Code);
	let source = Props(codes.next()?.props()).str("text")?;
	codes.next().is_none().then_some(source)
}

/// Every line of `source`, added.
fn put_down(source: &str) -> Stat {
	Stat { added: source.lines().count() as u64, removed: 0 }
}

/// What write `node` put down when its meta counts no lines (omp's `N
/// lines`), as its review records it. The fold's step and run stats count it
/// so the head's counter agrees with the review.
pub(crate) fn written_stat(doc: &Document, node: &Node) -> Option<Stat> {
	let p = Props(node.props());
	if tool(node) != Some("write") || failed(p) || target(p).is_none() {
		return None;
	}
	written(doc, node).map(put_down)
}

/// A call that errored or the turn cut changed nothing.
fn failed(p: Props<'_>) -> bool {
	matches!(p.str("status"), Some("error" | "cancelled"))
}

fn marked_stats<'a>(lines: impl Iterator<Item = &'a str>) -> Stat {
	let mut stat = Stat::default();
	for line in lines {
		match line.as_bytes().first() {
			Some(b'+') => stat.added += 1,
			Some(b'-') => stat.removed += 1,
			_ => {},
		}
	}
	stat
}

struct Capture<'a> {
	doc:   &'a Document,
	dir:   &'a str,
	full:  bool,
	files: BTreeMap<String, (Stat, Vec<Hunk>, FileChange)>,
}

/// `path` relative to `dir` when it lies below it, else as recorded (a
/// relative path is already relative to it).
fn relative<'p>(path: &'p str, dir: &str) -> &'p str {
	path
		.strip_prefix(dir)
		.and_then(|rest| rest.strip_prefix(['/', '\\']))
		.filter(|rest| !dir.is_empty() && !rest.is_empty())
		.unwrap_or(path)
}

impl Capture<'_> {
	/// Adds one patch of `path`, folding its operation into the file's
	/// ([`FileChange::then`]).
	fn record(
		&mut self,
		path: &str,
		stats: Stat,
		change: FileChange,
		hunks: impl FnOnce() -> Vec<Hunk>,
	) {
		let path = relative(path, self.dir);
		let entry = if let Some(entry) = self.files.get_mut(path) {
			entry.2 = entry.2.then(change);
			entry
		} else {
			self
				.files
				.entry(path.to_owned())
				.or_insert((Stat::default(), Vec::new(), change))
		};
		entry.0 = entry.0 + stats;
		if self.full {
			let owned = hunks();
			if entry.1.is_empty() {
				entry.1 = owned;
			} else {
				entry.1.extend(owned);
			}
		}
	}

	fn call(&mut self, node: &Node, name: &str) -> bool {
		let p = Props(node.props());
		let meta = p
			.arr("meta")
			.iter()
			.filter_map(Value::as_str)
			.fold(Stat::default(), |acc, s| acc + Stat::words(s));
		let patch_tool =
			matches!(name, "apply_patch" | "patch" | "ast_edit") || p.str("access") == Some("write");
		let changed = !failed(p)
			&& (matches!(name, "edit" | "write") || (patch_tool && meta != Stat::default()));
		// What the call's patches do without a header saying otherwise. omp's
		// edit, never translated, titles a call that creates its file `Create`;
		// Tern's own agent cards put a `/dev/null` header on the patch instead.
		let edit = changed.then(|| {
			if p.str("title") == Some("Create") {
				FileChange::Added
			} else {
				FileChange::Modified
			}
		});
		let path = edit.and_then(|_| target(p));
		let mut found = false;
		for kid in self.doc.children(node) {
			found |= self.body(kid, edit, path);
		}
		if !found
			&& let Some(path) = path
			&& let Some(edit) = edit
		{
			// A write that removed nothing put down a file that wasn't there;
			// its code is then the whole file. One that removed lines shows the
			// after-image, not the patch: only its stats count.
			let creates = name == "write" && meta.removed == 0;
			if creates && let Some(source) = written(self.doc, node) {
				let stats = if meta == Stat::default() {
					put_down(source)
				} else {
					meta
				};
				self.record(path, stats, FileChange::Added, || {
					vec![Hunk {
						old_start: 0,
						new_start: 1,
						head:      String::new(),
						lines:     source.lines().map(|s| (Op::Add, s.to_owned())).collect(),
					}]
				});
				return true;
			}
			if meta != Stat::default() {
				let change = if creates { FileChange::Added } else { edit };
				self.record(path, meta, change, Vec::new);
				return true;
			}
		}
		found
	}

	/// A tool's own body ends at a nested tool. Shell output, thoughts and
	/// arbitrary text/code never get interpreted as patch syntax. `edit` is the
	/// enclosing call's operation; `None` records nothing.
	fn body(&mut self, node: &Node, edit: Option<FileChange>, path: Option<&str>) -> bool {
		if let Some(name) = tool(node) {
			return self.call(node, name);
		}
		if part::chat(node).is_some() {
			return false;
		}
		let p = Props(node.props());
		if node.kind() == Kind::Diff {
			return edit.is_some_and(|edit| self.diff(p, edit, path));
		}
		let section = (edit.is_some() && node.kind() == Kind::Section)
			.then(|| path_span(p.get("head")))
			.flatten();
		let mut found = false;
		for kid in self.doc.children(node) {
			found |= self.body(kid, edit, section.or(path));
		}
		if !found
			&& let Some(path) = section
			&& let Some(edit) = edit
		{
			let meta = p
				.arr("head")
				.iter()
				.filter_map(|s| s.get("t")?.as_str())
				.filter(|s| *s != path)
				.fold(Stat::default(), |acc, s| acc + Stat::words(s));
			if meta != Stat::default() {
				self.record(path, meta, edit, Vec::new);
				return true;
			}
		}
		found
	}

	fn diff(&mut self, p: Props<'_>, edit: FileChange, inherited: Option<&str>) -> bool {
		let explicit = p.str("path").filter(|p| !p.is_empty());
		if let Some(hunks) = p.get("hunks").and_then(Value::as_array) {
			let Some(path) = explicit.or(inherited) else {
				return false;
			};
			let lines = hunks
				.iter()
				.filter_map(|h| h.get("lines")?.as_array())
				.flatten();
			let stats = marked_stats(lines.filter_map(Value::as_str));
			if stats == Stat::default() {
				return false;
			}
			self.record(path, stats, edit, || diff::from_hunks(hunks));
			return true;
		}
		let Some(text) = p.str("text") else {
			return false;
		};
		let files = parse_patch(text);
		let mut found = false;
		for file in &files {
			let header = file.path.as_deref().map(String::from_utf8_lossy);
			let path = (files.len() == 1)
				.then_some(explicit)
				.flatten()
				.or(header.as_deref())
				.or(inherited);
			let Some(path) = path else {
				continue;
			};
			let header = if file.creates() {
				Some(FileChange::Added)
			} else if file.deletes() {
				Some(FileChange::Deleted)
			} else if file.renames() {
				Some(FileChange::Renamed)
			} else {
				None
			};
			let change = header.unwrap_or(edit);
			let s = file.stats();
			if s.added != 0 || s.removed != 0 {
				self.record(
					path,
					Stat { added: s.added as u64, removed: s.removed as u64 },
					change,
					|| file.hunks.iter().map(diff::recorded_hunk).collect(),
				);
				found = true;
			} else if file.binary || header.is_some() {
				// The patch records the file but carries no changed text.
				self.record(path, Stat::default(), change, Vec::new);
				found = true;
			} else if file.path.is_none() && file.hunks.is_empty() && files.len() == 1 {
				// The diff kind also accepts a headerless body of marked lines.
				let lines = || {
					text
						.lines()
						.filter(|l| *l != "\\ No newline at end of file")
				};
				let s = marked_stats(lines());
				if s != Stat::default() && lines().all(|l| diff::classify(l).is_some()) {
					self.record(path, s, edit, || {
						vec![Hunk {
							old_start: 1,
							new_start: 1,
							head:      String::new(),
							lines:     lines()
								.filter_map(diff::classify)
								.map(|(op, s)| (op, s.to_owned()))
								.collect(),
						}]
					});
					found = true;
				}
			}
		}
		found
	}
}

#[cfg(test)]
mod tests {
	use serde_json::json;
	use stencil_term::{Config, Screen};

	use super::*;

	fn screen(children: Value) -> Screen {
		let mut screen = Screen::with_config(80, 24, Config { surfaces: true, ..Config::default() });
		let frame = json!({"sf":"s1", "s":1, "ops":[["add","main","s1",null,
			{"id":"main","k":"col","c":children}]]});
		screen.feed(
			format!("\x1b_tsp;o;{{\"id\":\"s1\",\"mode\":\"inline\"}}\x1b\\\x1b_tsp;f;{frame}\x1b\\")
				.as_bytes(),
		);
		screen
	}

	#[test]
	fn only_selected_calls_and_their_nested_edits_contribute_in_call_order() {
		let patch = "--- a/src/b.rs\n+++ b/src/b.rs\n@@ -8 +8 @@ change\n-second\n+last\n--- \
		             a/z.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-gone\n";
		let screen = screen(json!([
			{"id":"shell","k":"tool","p":{"name":"bash"},"c":[
				{"id":"stdout","k":"code","p":{"text":patch}},
				{"id":"edit","k":"card","p":{"role":"omp.tool.edit","targetKind":"text","target":"2 files","meta":["+2 -1"]},"c":[
					{"id":"sec","k":"section","p":{"head":[{"s":"path","t":"src/b.rs"},{"s":"muted","t":" +1 −1"}]},"c":[
						{"id":"diff","k":"diff","p":{"hunks":[{"oldStart":8,"newStart":8,"lines":["-first","+second"]}]}}]},
					{"id":"other","k":"diff","p":{"path":"a.txt","text":"+hello"}}]}]},
			{"id":"patch","k":"tool","p":{"name":"apply_patch","meta":["+1 −2"]},"c":[{"id":"raw","k":"diff","p":{"text":patch}}]},
			{"id":"read","k":"tool","p":{"name":"read"},"c":[{"id":"shown","k":"diff","p":{"text":patch}}]},
			{"id":"reply","k":"message","p":{"role":"omp.assistant"},"c":[{"id":"example","k":"diff","p":{"text":patch}}]},
			{"id":"outside","k":"tool","p":{"name":"edit","meta":["+100"],"target":"unselected"}}
		]));
		let doc = screen.surfaces().iter().next().unwrap().doc();
		let ids = ["shell", "read", "reply", "patch"];
		let changes = Changes::capture(doc, ids.into_iter(), "");
		let stats = |c: &Changes| {
			c.files
				.iter()
				.map(|f| (f.path.clone(), f.added, f.removed))
				.collect::<Vec<_>>()
		};
		assert_eq!(stats(&changes), [
			("a.txt".into(), 1, 0),
			("src/b.rs".into(), 2, 2),
			("z.txt".into(), 0, 1)
		]);
		assert_eq!(
			changes
				.files
				.iter()
				.map(|file| file.change)
				.collect::<Vec<_>>(),
			[FileChange::Modified, FileChange::Modified, FileChange::Deleted]
		);
		let hunks = &changes.files[1].hunks;
		assert_eq!(hunks.len(), 2);
		assert_eq!(hunks[0].new_start, 8);
		assert_eq!(hunks[0].lines[1], (Op::Add, "second".into()));
		assert_eq!(hunks[1].head, "change");
		assert_eq!(hunks[1].lines[0], (Op::Del, "second".into()));
		let summary = Changes::summary(doc, ids.into_iter(), "");
		assert_eq!(stats(&summary), stats(&changes));
		assert!(summary.files.iter().all(|f| f.hunks.is_empty()));
	}

	#[test]
	fn a_write_adds_its_code_as_the_file_unless_it_removed_lines() {
		let screen = screen(json!([
			{"id":"created","k":"tool","p":{"name":"write","target":"new.rs","meta":["+2"]},"c":[
				{"id":"s","k":"code","p":{"text":"a\nb"}}]},
			{"id":"overwrite","k":"tool","p":{"name":"write","target":"old.rs:32-33","meta":["+1 -2"]},"c":[
				{"id":"o","k":"code","p":{"text":"after"}}]},
			{"id":"omp","k":"tool","p":{"name":"write","target":"omp.rs","targetKind":"path","meta":["3 lines"]},"c":[
				{"id":"u","k":"code","p":{"text":"x\n\ny\n"}}]}
		]));
		let doc = screen.surfaces().iter().next().unwrap().doc();
		let changes = Changes::capture(doc, ["created", "overwrite", "omp"].into_iter(), "");
		let add = |lines: &[&str]| -> Vec<(Op, String)> {
			lines.iter().map(|l| (Op::Add, (*l).to_owned())).collect()
		};
		let files = changes
			.files
			.iter()
			.map(|f| {
				let lines = f
					.hunks
					.iter()
					.flat_map(|h| h.lines.clone())
					.collect::<Vec<_>>();
				(f.path.as_str(), f.added, f.removed, f.change, lines)
			})
			.collect::<Vec<_>>();
		assert_eq!(files, [
			("new.rs", 2, 0, FileChange::Added, add(&["a", "b"])),
			("old.rs", 1, 2, FileChange::Modified, vec![]),
			("omp.rs", 3, 0, FileChange::Added, add(&["x", "", "y"])),
		]);
	}

	#[test]
	fn each_file_shows_the_net_operation_of_its_patches() {
		let hunk = |lines: Value| json!({"hunks":[{"oldStart":1,"newStart":1,"lines":lines}]});
		let edit = |id: &str, title: &str, target: &str, lines: Value| {
			json!({"id":id,"k":"tool","p":{"name":"edit","title":title,"target":target},"c":[
				{"id":format!("{id}.d"),"k":"diff","p":hunk(lines)}]})
		};
		let patch = |id: &str, meta: &str, text: &str| {
			json!({"id":id,"k":"tool","p":{"name":"apply_patch","meta":[meta]},"c":[
				{"id":format!("{id}.d"),"k":"diff","p":{"text":text}}]})
		};
		let screen = screen(json!([
			edit("grow", "Edit", "grown.rs", json!(["+a"])),
			edit("change", "Edit", "kept.rs", json!(["-a", "+b"])),
			edit("append", "Edit", "kept.rs", json!(["+c"])),
			edit("create", "Create", "new.rs", json!(["+a"])),
			edit("revise", "Edit", "new.rs", json!(["-a", "+b"])),
			patch("delete", "−1", "--- a/gone.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n"),
			patch("restore", "+1", "--- /dev/null\n+++ b/gone.rs\n@@ -0,0 +1 @@\n+y\n"),
		]));
		let doc = screen.surfaces().iter().next().unwrap().doc();
		let ids = ["grow", "change", "append", "create", "revise", "delete", "restore"];
		let changes = Changes::capture(doc, ids.into_iter(), "");
		assert_eq!(
			changes
				.files
				.iter()
				.map(|f| (f.path.as_str(), f.change))
				.collect::<Vec<_>>(),
			[
				("gone.rs", FileChange::Modified),
				("grown.rs", FileChange::Modified),
				("kept.rs", FileChange::Modified),
				("new.rs", FileChange::Added),
			]
		);
	}

	#[test]
	fn paths_below_the_programs_directory_read_relative_to_it() {
		let edit = |id: &str, target: &str| {
			json!({"id":id,"k":"tool","p":{"name":"edit","target":target},"c":[
				{"id":format!("{id}.d"),"k":"diff","p":{"hunks":[{"oldStart":1,"newStart":1,"lines":["+a"]}]}}]})
		};
		let screen = screen(json!([
			edit("abs", "/work/tern/src/a.rs"),
			edit("rel", "src/a.rs"),
			edit("sibling", "/work/ternary/b.rs"),
			edit("outside", "/tmp/c.rs"),
			edit("itself", "/work/tern/"),
		]));
		let doc = screen.surfaces().iter().next().unwrap().doc();
		let ids = ["abs", "rel", "sibling", "outside", "itself"];
		let paths = |dir: &str| {
			Changes::capture(doc, ids.into_iter(), dir)
				.files
				.into_iter()
				.map(|f| (f.path, f.added))
				.collect::<Vec<_>>()
		};
		assert_eq!(paths("/work/tern"), [
			("/tmp/c.rs".into(), 1),
			("/work/tern/".into(), 1),
			("/work/ternary/b.rs".into(), 1),
			("src/a.rs".into(), 2),
		]);
		assert_eq!(paths("").len(), 5, "no directory: every path as recorded");
	}

	#[test]
	fn the_row_budget_reaches_shallow_files_before_descending() {
		let changes = Changes {
			files: ["a/b/c/deep/1", "a/b/c/shallow", "m", "z/last"]
				.map(|s| ChangedFile {
					path:    s.to_string(),
					added:   1,
					removed: 0,
					hunks:   vec![],
					change:  FileChange::Modified,
				})
				.into(),
		};
		let (rows, omitted) = changes.tree(6);
		assert_eq!(
			rows
				.iter()
				.map(|r| (r.name, r.depth, r.file.is_some()))
				.collect::<Vec<_>>(),
			[
				("a/b/c", 0, false),
				("deep", 1, false),
				("shallow", 1, true),
				("m", 0, true),
				("z", 0, false),
				("last", 1, true),
			]
		);
		assert_eq!(omitted, 1);
		let (rows, omitted) = changes.tree(0);
		assert!(rows.is_empty());
		assert_eq!(omitted, 4);
	}
}
