//! A pull request's Files changed tab: a bar (how many files and lines,
//! how many viewed, the file tree's toggle, wrapping, unified or side by
//! side), the changed files as a tree beside the diff, and the diff file by
//! file.
//!
//! The file list comes with the pull request (`pull.files`), so the tree
//! and each file's header show at once; the diff (`gh pr diff`) lands parsed
//! ([`FileDiff`]) and each open file shows as virtual rows ([`Patch`]), its
//! review threads under their lines: outdated ones too, folded, where their
//! code was. Threads on a whole file head its diff. Generated files start held
//! behind a Load diff button, and a file marked Viewed folds. How diffs show
//! (side by side, wrapped) is the setting the git block's have
//! ([`crate::view::diff`]).

use std::{
	collections::BTreeMap,
	hash::{Hash, Hasher},
	sync::Arc,
};

use stencil_hash::{HashMap, HashSet};
use stencil_i18n::tr;
use stencil_kit::{CheckAction, Checkbox, ToastLevel};
use stencil_ui::{Document, Event, NodeId, ScrollBlock, ui};
use tern_icons::Icon;

use super::{
	Tern, parts,
	patch::{Anchor, Host, NeedsFile, Note, Patch, PatchProps, Thread, thread},
};
use crate::{
	github::{
		Answer, Data, Fail, Query, Repo,
		diff::{Change, FileDiff},
		model::{self, ReviewComment},
	},
	reviews::Side,
	view::{diff, git::fmt, zoom},
};

/// The Files changed tab's own state.
#[derive(Default)]
pub(super) struct State {
	/// The files marked viewed, by path.
	viewed:    HashSet<String>,
	/// Files folded (`true`) or opened (`false`) by hand, by path.
	folds:     HashMap<String, bool>,
	/// The tree's folded directories, by path.
	shut_dirs: HashSet<String>,
	/// The tree shows where it would hide by default (in a narrow block),
	/// or hides where it would show.
	tree_flip: bool,
	/// The file last picked in the tree.
	picked:    Option<String>,
	/// The file texts ([`Query::File`]) diffs asked for.
	asked:     HashSet<Query>,
	/// The outdated threads opened by hand, by id.
	opened:    HashSet<u64>,
	/// The files' column, for the width a diff will have.
	column:    Option<NodeId>,
}

/// Whether `path` is a generated file GitHub does not render by default.
fn generated(path: &str) -> bool {
	let name = fmt::split_path(path).1;
	std::path::Path::new(name)
		.extension()
		.is_some_and(|e| e.eq_ignore_ascii_case("lock"))
		|| name.ends_with(".min.js")
		|| name.ends_with(".min.css")
		|| matches!(name, "package-lock.json" | "pnpm-lock.yaml" | "npm-shrinkwrap.json")
}

/// How a file's section shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Show {
	/// Folded: its header alone.
	Shut,
	/// Its diff held behind Load diff (a generated file's).
	Held,
	/// Its diff.
	Open,
}

/// How a file shows: as folded or opened by hand, else folded once
/// viewed, else held when `held`, else open.
const fn show(fold: Option<bool>, viewed: bool, held: bool) -> Show {
	match fold {
		Some(true) => Show::Shut,
		Some(false) => Show::Open,
		None if viewed => Show::Shut,
		None if held => Show::Held,
		None => Show::Open,
	}
}

/// A row of the file tree.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct TreeRow {
	/// Its key: the directory's path, or the file's.
	key:   String,
	/// How deep it sits.
	depth: u16,
	/// Its name: a directory's folded chain (`src/view`), a file's name.
	name:  String,
	/// The file's index in the list; `None` for a directory.
	file:  Option<usize>,
	/// A directory's children show.
	open:  bool,
}

/// A directory of the file tree as it is built.
#[derive(Default)]
struct Dir {
	/// Its directories, by name.
	dirs:  BTreeMap<String, Self>,
	/// Its files: their indexes in the list, with their names.
	files: Vec<(usize, String)>,
}

/// The file tree of `paths` as rows: directories first, each chain of
/// directories that hold one directory and no file folded into one row
/// (`app/tern/src`), the children of directories in `shut` left out.
fn tree<'a>(paths: impl Iterator<Item = &'a str>, shut: &HashSet<String>) -> Vec<TreeRow> {
	let mut root = Dir::default();
	for (i, path) in paths.enumerate() {
		let (dir, name) = fmt::split_path(path);
		let mut at = &mut root;
		for seg in dir.split('/').filter(|s| !s.is_empty()) {
			at = at.dirs.entry(seg.to_owned()).or_default();
		}
		at.files.push((i, name.to_owned()));
	}
	let mut rows = Vec::new();
	flatten(&root, "", 0, shut, &mut rows);
	rows
}

/// Appends `dir`'s rows (at `prefix`, `depth` deep) to `rows`.
fn flatten(dir: &Dir, prefix: &str, depth: u16, shut: &HashSet<String>, rows: &mut Vec<TreeRow>) {
	for (name, mut sub) in &dir.dirs {
		let mut name = name.clone();
		while sub.files.is_empty()
			&& sub.dirs.len() == 1
			&& let Some((next, inner)) = sub.dirs.iter().next()
		{
			name = format!("{name}/{next}");
			sub = inner;
		}
		let key = format!("{prefix}{name}/");
		let open = !shut.contains(&key);
		rows.push(TreeRow { key: key.clone(), depth, name, file: None, open });
		if open {
			flatten(sub, &key, depth + 1, shut, rows);
		}
	}
	for (i, name) in &dir.files {
		rows.push(TreeRow {
			key: format!("{prefix}{name}"),
			depth,
			name: name.clone(),
			file: Some(*i),
			open: false,
		});
	}
}

/// `comments` as threads by path: each opening comment with its replies.
fn threads(app: &Tern, comments: &[ReviewComment]) -> HashMap<String, Vec<Thread>> {
	let mut out: HashMap<String, Vec<Thread>> = HashMap::default();
	let mut root_of: HashMap<u64, (String, usize)> = HashMap::default();
	for c in comments {
		let login = c.user.as_ref().map_or_default(|u| u.login.clone());
		let note = Note {
			id: c.id,
			avatar: parts::avatar(app, &login, "sm"),
			login,
			body: c.body.clone(),
			when: parts::ago(&c.created_at),
			date: parts::date(&c.created_at),
			url: c.html_url.clone(),
		};
		let parent = c.in_reply_to_id.and_then(|r| root_of.get(&r).cloned());
		if let Some((path, at)) = parent {
			root_of.insert(c.id, (path.clone(), at));
			if let Some(thread) = out.get_mut(&path).and_then(|t| t.get_mut(at)) {
				thread.notes.push(note);
			}
			continue;
		}
		let list = out.entry(c.path.clone()).or_default();
		root_of.insert(c.id, (c.path.clone(), list.len()));
		list.push(Thread { on: anchor(c), open: false, notes: vec![note] });
	}
	out
}

/// What the thread `c` opened is on.
fn anchor(c: &ReviewComment) -> Anchor {
	let (side, sign) = if c.side.as_deref() == Some("LEFT") {
		(Side::Old, '-')
	} else {
		(Side::New, '+')
	};
	if let Some(end) = c.line {
		return Anchor::Lines(side, c.start_line.unwrap_or(end), end);
	}
	let Some(line) = c.original_line else {
		return Anchor::File;
	};
	let code = c
		.diff_hunk
		.lines()
		.skip(1)
		.filter_map(|l| l.strip_prefix([' ', sign]))
		.map(|l| stencil_git::diff::expand_tabs(l).into_owned())
		.collect();
	Anchor::Gone { side, line, code }
}

/// Folds or opens outdated thread `thread` of GitHub block `id`.
pub(super) fn toggle_thread(app: &mut Tern, id: u64, thread: u64) {
	edit(app, id, |st| {
		if !st.opened.remove(&thread) {
			st.opened.insert(thread);
		}
	});
}

/// A file's section as the tab draws it.
struct Section<'a> {
	/// Its index in the list.
	i:        usize,
	/// The file.
	file:     &'a FileDiff,
	/// How it shows.
	show:     Show,
	/// Marked viewed.
	viewed:   bool,
	/// What its body shows when open.
	body:     Body,
	/// The line an open body without hunks shows (`Binary file not shown`).
	quiet:    Option<String>,
	/// Its page on GitHub at the pull request's head.
	url:      String,
	/// Its review threads on lines of its diff, there still or not.
	inline:   Vec<Thread>,
	/// Those on the whole file; all of a file's without a diff.
	above:    Vec<Thread>,
	/// How many review comments it has.
	comments: usize,
	/// Its text at the pull request's head, once a press asked for it.
	whole:    Option<&'a str>,
	/// That text was asked for.
	asked:    bool,
	/// What its drawing depends on.
	memo:     u64,
}

/// What an open file's body shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Body {
	/// Skeleton rows: the diff is loading.
	Loading,
	/// Nothing: the diff failed (the bar says why).
	Failed,
	/// Its hunks.
	Hunks,
	/// A binary file.
	Binary,
	/// Only its mode changed.
	Mode,
	/// Moved without changes.
	Moved,
	/// No lines (an empty file, or a file the diff leaves out).
	Empty,
}

impl Body {
	/// What `file` shows, its diff `landed` or not, or `failed`.
	const fn of(file: &FileDiff, landed: bool, failed: bool) -> Self {
		if !landed {
			return if failed { Self::Failed } else { Self::Loading };
		}
		if file.doc.is_some() {
			Self::Hunks
		} else if file.binary {
			Self::Binary
		} else if file.modes.is_some() {
			Self::Mode
		} else if file.from.is_some() {
			Self::Moved
		} else {
			Self::Empty
		}
	}
}

/// Draws pull request `pull`'s Files changed tab into `host` for GitHub
/// block `id` (the pull request page calls it for its Files changed tab).
pub(super) fn sync(app: &mut Tern, id: u64, host: NodeId, repo: &Repo, pull: &model::Pull) {
	let now = app.ui.now;
	let diff_q = Query::Diff(repo.clone(), pull.number);
	let notes_q = Query::ReviewComments(repo.clone(), pull.number);
	app.github.want(&diff_q, now, super::FRESH_PAGE);
	app.github.want(&notes_q, now, super::FRESH_PAGE);
	let diff_slot = app.github.slot(&diff_q).cloned().unwrap_or_default();
	let notes_slot = app.github.slot(&notes_q).cloned().unwrap_or_default();
	let mut comments = app
		.github
		.get::<Vec<ReviewComment>>(&notes_q)
		.map_or_default(|list| threads(app, list));
	let texts = texts(app, id, repo, pull);
	let host_of = Host { repo: repo.clone(), block: id, images: app.notebooks.images.clone() };
	let (split, wrap, zoom) = (diff::splits(app), diff::wraps(app), zoom::factor(app));
	let Some(view) = app.stage.registered_mut::<super::GitHubView>(id) else {
		return;
	};
	let st = &mut view.files;
	let landed = diff_slot.data.as_deref().and_then(<Vec<FileDiff>>::of);
	let listed: Vec<FileDiff>;
	let files = if let Some(files) = landed {
		files
	} else {
		listed = pull
			.files
			.iter()
			.map(|f| FileDiff {
				path: f.path.clone(),
				change: Change::of(&f.change_type),
				adds: f.additions,
				dels: f.deletions,
				..FileDiff::default()
			})
			.collect();
		&listed
	};
	let failed = diff_slot.fail.filter(|_| landed.is_none());
	let viewed_n = files.iter().filter(|f| st.viewed.contains(&f.path)).count();
	let (tree_flip, picked) = (st.tree_flip, st.picked.clone());
	let rows = tree(files.iter().map(|f| f.path.as_str()), &st.shut_dirs);
	let tree_memo = stencil_hash::hash((&rows, &picked, viewed_n, landed.is_some()));
	let sections: Vec<Section<'_>> = files
		.iter()
		.enumerate()
		.map(|(i, file)| {
			let viewed = st.viewed.contains(&file.path);
			let show = show(st.folds.get(&file.path).copied(), viewed, generated(&file.path));
			let body = Body::of(file, landed.is_some(), failed.is_some());
			let mut threads = comments.remove(&file.path).unwrap_or_default();
			let count = threads.iter().map(|t| t.notes.len()).sum();
			let mut drawn = stencil_hash::hasher();
			for t in &mut threads {
				t.open = st.opened.contains(&t.id());
				(&t.on, t.open).hash(&mut drawn);
				for n in &t.notes {
					(n.id, &n.body, &n.when).hash(&mut drawn);
				}
			}
			let (inline, above): (Vec<Thread>, Vec<Thread>) = threads
				.into_iter()
				.partition(|t| body == Body::Hunks && !matches!(t.on, Anchor::File));
			let quiet = match body {
				Body::Binary => Some(tr!("github_tabs.files.binary").into_owned()),
				Body::Mode => file
					.modes
					.as_ref()
					.map(|(old, new)| tr!("github_tabs.files.mode", old = old, new = new)),
				Body::Moved => Some(tr!("github_tabs.files.moved").into_owned()),
				Body::Empty => Some(tr!("github_tabs.files.empty").into_owned()),
				Body::Loading | Body::Failed | Body::Hunks => None,
			};
			let asked = texts.get(&file.path);
			let whole = asked
				.and_then(|text| String::of(text.as_deref()?))
				.map(String::as_str);
			let asked = asked.is_some();
			Section {
				i,
				file,
				show,
				viewed,
				body,
				quiet,
				url: format!("https://github.com/{repo}/blob/{}/{}", pull.head_ref_oid, file.path),
				inline,
				above,
				comments: count,
				whole,
				asked,
				memo: stencil_hash::hash((
					(i, show, viewed, body, file.sum, file.adds, file.dels),
					(drawn.finish(), host_of.images.revision()),
					(whole.is_some(), asked, split, wrap, zoom.to_bits()),
				)),
			}
		})
		.collect();
	let entries_n = files.len();
	let (adds, dels) = files
		.iter()
		.fold((0u32, 0u32), |(a, d), f| (a + f.adds, d + f.dels));
	let fail_text = failed.as_ref().map(|f| match f {
		Fail::Gh(why) => why.trim().to_owned(),
		other => super::failure(other).0.into_owned(),
	});
	let notes_fail = notes_slot.fail.is_some() && notes_slot.data.is_none();
	// A diff fills its card, a 1px edge on either side.
	let width = st
		.column
		.filter(|&column| app.ui.contains(column))
		.map(|column| app.ui.client_size(column).w / zoom - 2.0)
		.filter(|&w| w > 0.0);
	let view_h = app
		.ui
		.closest(host, ".gh-pv-scroll")
		.or_else(|| app.ui.closest(host, ".gh-page"))
		.map(|n| app.ui.client_size(n).h)
		.filter(|h| *h > 0.0)
		.map(|h| format!("{h}px"));
	let mut column = None;
	let diff_q2 = diff_q.clone();
	ui!(retain &mut app.ui, host =>
		<div class="ghf" class:flip={tree_flip} style:--ghf-view-h={view_h.as_deref()}>
			<div class="ghf-bar">
				<button class="icon-btn ghf-tree-b" type="button"
					aria-label={tr!("github_tabs.files.tree")} title={tr!("github_tabs.files.tree")}
					on:click={move |doc: &mut Document, _: &mut Event| {
						crate::view::defer(doc, move |app| edit(app, id, |st| st.tree_flip = !st.tree_flip));
					}}><i:sidebar/></button>
				<span class="ghf-sum">
					<span class="ghf-sum-n">{tr!("github_tabs.files.changed", count = entries_n)}</span>
					<span class="ghf-n gh-num">
						<span class="add">{format!("+{adds}")}</span>
						<span class="del">{format!("\u{2212}{dels}")}</span>
					</span>
				</span>
				<span class="ghf-sp"/>
				<span class="ghf-note-fail" class:gone={!notes_fail}>
					<span>{tr!("github_tabs.files.comments_failed")}</span>
					<button class="btn sm quiet" type="button"
						on:click={move |doc: &mut Document, _: &mut Event| {
							let q = notes_q.clone();
							crate::view::defer(doc, move |app| {
								app.github.reload(&q);
								app.render();
							});
						}}>{tr!("github_tabs.files.retry")}</button>
				</span>
				<span class="ghf-viewed-n gh-num">
					{tr!("github_tabs.files.viewed_of", viewed = viewed_n, count = entries_n)}</span>
				<button class="icon-btn ghf-wrap" class:on={wrap} type="button"
					aria-pressed={if wrap { "true" } else { "false" }}
					aria-label={tr!("git.diff_head.wrap_long_lines")} title={tr!("git.diff_head.wrap_long_lines")}
					on:click={|doc: &mut Document, _: &mut Event| {
						crate::view::defer(doc, diff::toggle_wrap);
					}}><i:wrap/></button>
				<span class="ghf-lay" role="radiogroup" aria-label={tr!("github_tabs.files.layout")}>
					<button class="icon-btn" class:on={!split} type="button" role="radio"
						aria-checked={if split { "false" } else { "true" }}
						aria-label={tr!("github_tabs.files.unified")} title={tr!("github_tabs.files.unified")}
						on:click={|doc: &mut Document, _: &mut Event| {
							crate::view::defer(doc, |app| diff::set_split(app, false));
						}}><i:unified/></button>
					<button class="icon-btn" class:on={split} type="button" role="radio"
						aria-checked={if split { "true" } else { "false" }}
						aria-label={tr!("github_tabs.files.split")} title={tr!("github_tabs.files.split")}
						on:click={|doc: &mut Document, _: &mut Event| {
							crate::view::defer(doc, |app| diff::set_split(app, true));
						}}><i:split/></button>
				</span>
			</div>
			<div class="ghf-fail" class:gone={fail_text.is_none()} role="alert">
				<div class="ghf-fail-t">
					<i:warn/>
					<span>{tr!("github_tabs.files.diff_failed")}</span>
					<button class="btn sm" type="button"
						on:click={move |doc: &mut Document, _: &mut Event| {
							let q = diff_q2.clone();
							crate::view::defer(doc, move |app| {
								app.github.reload(&q);
								app.render();
							});
						}}>{tr!("github_tabs.files.retry")}</button>
				</div>
				<pre class="ghf-fail-err">{fail_text.unwrap_or_default()}</pre>
			</div>
			<div class="ghf-cols">
				<nav class="ghf-tree" role="tree" aria-label={tr!("github_tabs.files.tree")} memo={tree_memo}>
					for row in rows, key = row.key.clone() {
						<div class="ghf-node" class:dir={row.file.is_none()}
							class:shut={row.file.is_none() && !row.open}
							class:picked={row.file.is_some() && picked.as_deref() == Some(row.key.as_str())}
							class:viewed={row.file.is_some_and(|i| sections.get(i).is_some_and(|s| s.viewed))}
							role="treeitem" tabindex="-1"
							aria-expanded={row.file.is_none().then_some(if row.open { "true" } else { "false" })}
							style:--d={row.depth.to_string().as_str()}
							data-key={row.key.clone()}
							data-file={row.file.map(|i| i.to_string())}
							on:click={move |doc: &mut Document, ev: &mut Event| pick(doc, ev.current, id)}>
							for g in 0..row.depth, key = g {
								<i class="ghf-g" aria-hidden="true" style:--g={g.to_string().as_str()}/>
							}
							if row.file.is_none() {
								<span class="ghf-node-chev" aria-hidden="true"><i:chev/></span>
								<span class="ghf-node-ico" aria-hidden="true"><i:folder/></span>
								<span class="ghf-node-nm">{row.name.clone()}</span>
							}
							if let Some(s) = row.file.and_then(|i| sections.get(i)) {
								<span class={format!("ghf-chg {}", s.file.change.tone())} title={s.file.change.word()}>
									{s.file.change.letter()}</span>
								<span class="ghf-node-nm">{row.name.clone()}</span>
								{|ui, parent| counts(ui, parent, s.file)}
							}
						</div>
					}
				</nav>
				<div ref={&mut column} class="ghf-files">
					for s in sections, key = s.file.path.clone() {
						<section class="ghf-file" class:shut={s.show == Show::Shut}
							class:bare={s.show == Show::Open && s.body == Body::Failed && s.above.is_empty()} data-i={s.i.to_string()}
							data-path={s.file.path.clone()} memo={s.memo}>
							<i class="ghf-anchor" aria-hidden="true"/>
							<header class="ghf-fh">
								<button class="icon-btn ghf-fold" type="button"
									aria-expanded={if s.show == Show::Shut { "false" } else { "true" }}
									aria-label={tr!("github_tabs.files.fold")}
									on:click={move |doc: &mut Document, ev: &mut Event| {
										if let Some(path) = file_path(doc, ev.current) {
											crate::view::defer(doc, move |app| fold(app, id, path));
										}
									}}><i:chev/></button>
								{|ui, parent| path(ui, parent, s.file)}
								<span class={format!("ghf-chg {}", s.file.change.tone())} title={s.file.change.word()}>
									{s.file.change.letter()}</span>
								{|ui, parent| counts(ui, parent, s.file)}
								<span class="ghf-cmt gh-num" class:gone={s.comments == 0}
									title={tr!("github_tabs.files.comments", count = s.comments)}>
									<i:message/><span>{s.comments.to_string()}</span>
								</span>
								<span class="ghf-sp"/>
								<span class="ghf-viewed">
									<Checkbox props={Checkbox::<()>::default()
										.label(tr!("github_tabs.files.viewed"))
										.checked(s.viewed)}
										on:action={{
											let path = s.file.path.clone();
											move |doc: &mut Document, _: NodeId, act: &CheckAction| {
												let CheckAction::Changed(on) = *act;
												let path = path.clone();
												crate::view::defer(doc, move |app| set_viewed(app, id, path, on));
												true
											}
										}}/>
								</span>
								<button class="icon-btn ghf-act" type="button"
									aria-label={tr!("github_tabs.files.copy_path")}
									title={tr!("github_tabs.files.copy_path")}
									data-copy={s.file.path.clone()}
									on:click={|doc: &mut Document, ev: &mut Event| super::commits::copied(doc, ev.current)}>
									<i:copy/><i:check/></button>
								<button class="icon-btn ghf-act" type="button" data-href={s.url.clone()}
									aria-label={tr!("github_tabs.files.open")}
									title={tr!("github_tabs.files.open")}><i:open/></button>
							</header>
							<div class="ghf-body" class:gone={s.show == Show::Shut}>
								if s.show == Show::Held {
									<div class="ghf-held">
										<span class="ghf-held-t">{tr!("github_tabs.files.held_generated")}</span>
										<button class="btn sm" type="button"
											on:click={move |doc: &mut Document, ev: &mut Event| {
												if let Some(path) = file_path(doc, ev.current) {
													crate::view::defer(doc, move |app| edit(app, id, |st| {
														st.folds.insert(path, false);
													}));
												}
											}}>{tr!("github_tabs.files.load")}</button>
									</div>
								}
								if s.show == Show::Open {
									for t in &s.above, key = t.id() {
										<div>{|ui, parent| thread(ui, parent, t, &host_of)}</div>
									}
								}
								if s.show == Show::Open && s.body == Body::Hunks {
									<Patch props={PatchProps {
										file: s.file,
										whole: s.whole,
										asked: s.asked,
										threads: &s.inline,
										host: &host_of,
										split,
										wrap,
										width,
										zoom,
									}} on:action={{
										let query = text_query(repo, pull, &s.file.path);
										move |doc: &mut Document, _: NodeId, _: &NeedsFile| {
											let query = query.clone();
											crate::view::defer(doc, move |app| ask(app, id, query));
											true
										}
									}}/>
								}
								if s.show == Show::Open && s.body == Body::Loading {
									<div class="ghf-skel" aria-busy="true">
										for w in SKELETON, key = w {
											<span class="gh-skel-bar" style:--w={w}/>
										}
									</div>
								}
								if let (Show::Open, Some(quiet)) = (s.show, s.quiet.clone()) {
									<div class="ghf-quiet">{quiet}</div>
								}
							</div>
						</section>
					}
				</div>
			</div>
		</div>
	);
	if let Some(view) = app.stage.registered_mut::<super::GitHubView>(id) {
		view.files.column = column;
	}
}

/// `+12 −3`, a side without lines dim; nothing for a file without either.
fn counts(ui: &mut Document, parent: NodeId, file: &FileDiff) -> NodeId {
	ui!(retain ui, parent =>
		<span class="ghf-n gh-num" class:gone={file.adds == 0 && file.dels == 0}>
			<span class="add" class:zero={file.adds == 0}>{format!("+{}", file.adds)}</span>
			<span class="del" class:zero={file.dels == 0}>{format!("\u{2212}{}", file.dels)}</span>
		</span>
	)
}

/// Where `file` is, and was: `old/path.rs → dir/name.rs`.
fn path(ui: &mut Document, parent: NodeId, file: &FileDiff) -> NodeId {
	let (dir, name) = fmt::split_path(&file.path);
	let from = file.from.as_deref().unwrap_or_default();
	ui!(retain ui, parent =>
		<span class="ghf-path" title={file.path.as_str()}>
			<span class="ghf-from" class:gone={from.is_empty()}>{from}</span>
			<span class="ghf-arrow" class:gone={from.is_empty()} aria-hidden="true">"→"</span>
			<span class="ghf-dir" class:gone={dir.is_empty()}>{dir}</span>
			<span class="ghf-leaf">{name}</span>
		</span>
	)
}

/// The text of the file at `path` as `pull` leaves it.
fn text_query(repo: &Repo, pull: &model::Pull, path: &str) -> Query {
	Query::File { repo: repo.clone(), path: path.to_owned(), at: pull.head_ref_oid.clone() }
}

/// Fetches the file text `query` names for a diff of GitHub block `id`.
fn ask(app: &mut Tern, id: u64, query: Query) {
	if app.github.slot(&query).is_none_or(|s| s.data.is_none()) {
		app.github.reload(&query);
	}
	edit(app, id, |st| {
		st.asked.insert(query);
	});
}

/// The texts `pull`'s diffs in GitHub block `id` asked for, by path: `None`
/// until one lands. One that cannot be had says why in a toast and may be
/// asked for again.
fn texts(
	app: &mut Tern,
	id: u64,
	repo: &Repo,
	pull: &model::Pull,
) -> HashMap<String, Option<Arc<Data>>> {
	let Tern { ui, stage, github, .. } = app;
	let mut out = HashMap::default();
	let Some(view) = stage.registered_mut::<super::GitHubView>(id) else {
		return out;
	};
	view.files.asked.retain(|query| {
		let Query::File { repo: of, path, at } = query else {
			return false;
		};
		if of != repo || *at != pull.head_ref_oid {
			return true;
		}
		let slot = github.slot(query).cloned().unwrap_or_default();
		if let (None, false, Some(fail)) = (&slot.data, slot.busy, &slot.fail) {
			let why = match fail {
				Fail::Gh(why) => why.trim().to_owned(),
				other => super::failure(other).0.into_owned(),
			};
			let title = tr!("git.diff_body.couldn_t_load_this_file");
			stencil_kit::toast_level(ui, ToastLevel::Error, &title, &why);
			return false;
		}
		out.insert(path.clone(), slot.data);
		true
	});
	out
}

/// The skeleton rows' widths while the diff loads.
const SKELETON: [&str; 4] = ["64%", "48%", "71%", "39%"];

/// Changes GitHub block `id`'s Files changed state with `f`, then draws.
fn edit(app: &mut Tern, id: u64, f: impl FnOnce(&mut State)) {
	if let Some(v) = app.stage.registered_mut::<super::GitHubView>(id) {
		f(&mut v.files);
	}
	app.render();
}

/// Folds the file at `path`, or opens it when folded.
fn fold(app: &mut Tern, id: u64, path: String) {
	edit(app, id, |st| {
		let folded = match st.folds.get(&path) {
			Some(&folded) => folded,
			None => st.viewed.contains(&path),
		};
		st.folds.insert(path, !folded);
	});
}

/// Marks the file at `path` viewed (which folds it) or not.
fn set_viewed(app: &mut Tern, id: u64, path: String, viewed: bool) {
	edit(app, id, |st| {
		st.folds.remove(&path);
		if viewed {
			st.viewed.insert(path);
		} else {
			st.viewed.remove(&path);
		}
	});
}

/// The path of the file whose section holds `node`.
fn file_path(doc: &Document, node: NodeId) -> Option<String> {
	super::commits::data(doc, doc.closest(node, ".ghf-file")?, "data-path")
}

/// Tree row `row` picked: a directory folds or opens; a file's section
/// scrolls to the top of the tab and the row stays marked.
fn pick(doc: &mut Document, row: NodeId, id: u64) {
	let Some(key) = super::commits::data(doc, row, "data-key") else {
		return;
	};
	let file = super::commits::data(doc, row, "data-file").and_then(|i| i.parse::<usize>().ok());
	let Some(i) = file else {
		crate::view::defer(doc, move |app| {
			edit(app, id, |st| {
				if !st.shut_dirs.remove(&key) {
					st.shut_dirs.insert(key);
				}
			});
		});
		return;
	};
	// In a narrow block the tree is a drawer over the files: a pick closes it.
	let drawer = doc
		.closest(row, ".ghf-tree")
		.zip(doc.closest(row, ".ghf"))
		.is_some_and(|(tree, tab)| doc.client_size(tree).w > doc.client_size(tab).w * 0.6);
	let anchor = doc
		.closest(row, ".ghf")
		.and_then(|root| {
			doc.query_all_in(root, &format!(".ghf-file[data-i=\"{i}\"] > .ghf-anchor"))
				.ok()
		})
		.and_then(|found| found.first().copied());
	if let Some(anchor) = anchor
		&& !drawer
	{
		doc.scroll_into_view(anchor, ScrollBlock::Start);
	}
	crate::view::defer(doc, move |app| {
		edit(app, id, |st| {
			st.picked = Some(key);
			if drawer {
				st.tree_flip = false;
			}
		});
		// The drawer's room leaves the page once it closes: scroll after.
		if let Some(anchor) = anchor.filter(|_| drawer) {
			app.ui
				.after_for(anchor, 0.0, move |doc| doc.scroll_into_view(anchor, ScrollBlock::Start));
		}
	});
}

#[cfg(test)]
mod tests {
	use stencil_hash::HashSet;

	use super::{Show, generated, show, tree};

	#[test]
	fn lock_files_and_bundles_are_generated() {
		for path in ["Cargo.lock", "web/app.min.js", "a/package-lock.json"] {
			assert!(generated(path), "{path}");
		}
		for path in ["src/lock.rs", "web/app.js", "package.json"] {
			assert!(!generated(path), "{path}");
		}
	}

	#[test]
	fn a_hand_fold_outranks_viewed_and_held() {
		assert_eq!(show(None, false, false), Show::Open);
		assert_eq!(show(None, true, true), Show::Shut);
		assert_eq!(show(None, false, true), Show::Held);
		assert_eq!(show(Some(false), true, true), Show::Open);
		assert_eq!(show(Some(true), false, false), Show::Shut);
	}

	#[test]
	fn the_tree_folds_single_directory_chains() {
		let paths =
			["Cargo.lock", "app/tern/src/a.rs", "app/tern/src/view/b.rs", "lib/x/c.rs", "lib/y/d.rs"];
		let mut shut = HashSet::default();
		let rows = |shut: &HashSet<String>| -> Vec<(u16, String)> {
			tree(paths.into_iter(), shut)
				.into_iter()
				.map(|r| (r.depth, r.name))
				.collect()
		};
		let row = |d: u16, n: &str| (d, n.to_owned());
		assert_eq!(rows(&shut), [
			row(0, "app/tern/src"),
			row(1, "view"),
			row(2, "b.rs"),
			row(1, "a.rs"),
			row(0, "lib"),
			row(1, "x"),
			row(2, "c.rs"),
			row(1, "y"),
			row(2, "d.rs"),
			row(0, "Cargo.lock"),
		]);
		shut.insert("lib/".to_owned());
		assert_eq!(rows(&shut)[4..], [row(0, "lib"), row(0, "Cargo.lock")]);
	}
}
