//! The diff page's sheets on the phone ([`crate::view::phone_sheet`]).
//!
//! - [`view_sheet`] (git-changes-09): Diff | Whole file | History, whitespace
//!   (Exact | Ignore space | Ignore format), Wrap long lines, One change at a
//!   time and Side by side (the phone's own wrap and split), then the file's
//!   actions: Find in diff, Edit file, Stash file and Copy path. Every change
//!   applies live under the sheet.
//! - [`files_sheet`] (git-changes-08): the top bar's file name opens every
//!   changed file, Unstaged | Staged with a filter; the open one is marked, a
//!   tap opens another.

use std::{cell::Cell, rc::Rc};

use stencil_git::{
	model::{DiffRequest, Scope, Whitespace},
	ops::Op,
	repo::OpenMode,
};
use stencil_i18n::tr;
use stencil_kit::{Segmented, SegmentedAction};
use stencil_ui::{Document, NodeId, ui};
use tern_icons::Icon;

use super::{head, open};
use crate::view::{
	Tern, diff,
	git::{self, Origin, editor, fmt, menus},
	phone_sheet::{self, Detent, Row, Spec},
	touch::{self, Haptic},
};

#[derive(Clone)]
struct PickFile {
	id:    u64,
	path:  String,
	scope: Scope,
}

/// A segmented control in a sheet row labelled `label`: `options` (value,
/// label), `value` selected, `f` runs with the new value and a tick.
fn segment(
	ui: &mut Document,
	group: NodeId,
	label: &str,
	options: &[(&'static str, std::borrow::Cow<'static, str>)],
	value: &'static str,
	f: impl Fn(&mut Tern, &str) + 'static,
) {
	let row = phone_sheet::control_row(ui, group, label, None);
	let mut props = Segmented::default();
	for (v, l) in options {
		props = props.option(*v, l.as_ref());
	}
	let props = props.value(value);
	let seg = ui.mount_component::<Segmented>(row, props);
	ui.add_class(seg, "kp-seg");
	ui.add_class(seg, "mode-seg");
	ui.set_attr(seg, "aria-label", label.to_owned());
	let f = Rc::new(f);
	ui.on_action::<SegmentedAction>(seg, move |doc, SegmentedAction::Select(v)| {
		let v = v.clone();
		let f = Rc::clone(&f);
		crate::view::defer(doc, move |app| {
			touch::haptic(app, Haptic::Selection);
			f(app, &v);
		});
		true
	});
}

/// The View sheet of block `id`'s diff.
pub fn view_sheet(app: &mut Tern, id: u64) {
	let Some((path, mode, home)) =
		open(app, id).map(|o| (o.request.path.clone(), o.mode, o.home.clone()))
	else {
		return;
	};
	let origin = Origin::block(app, id);
	let wip = matches!(home, Scope::Staged | Scope::Unstaged);
	let can_edit = home == Scope::Unstaged
		&& origin
			.as_ref()
			.is_some_and(|o| editor::can_edit(app, o, &path));
	let settings = &app.session.settings.git;
	let ws = settings.diff_whitespace;
	let (wrap, split) = (diff::wraps(app), diff::splits(app));
	// A picture changed on both sides: Side by side turns the before/after
	// slider off instead.
	let pictures = super::media::compares(app, id);
	let split = if pictures {
		settings.diff_image_split
	} else {
		split
	};
	let markdown = super::rendered::offered(app, id).then(|| super::rendered::on(app));
	let spec = Spec::new(tr!("git.diff_sheets.view"))
		.skins(super::super::PHONE_SKINS)
		.sub(fmt::split_path(&path).1.to_owned())
		.at(Detent::Medium);
	phone_sheet::open(app, spec, move |app, parts| {
		let ui = &mut app.ui;
		let group = phone_sheet::group(ui, parts.page, &tr!("git.diff_sheets.show"));
		let shown = match mode {
			OpenMode::Diff => "diff",
			OpenMode::File => "file",
			OpenMode::History => "history",
		};
		segment(
			ui,
			group,
			&tr!("git.diff_sheets.show"),
			&[
				("diff", tr!("git.diff_sheets.diff")),
				("file", tr!("git.diff_sheets.whole_file")),
				("history", tr!("git.diff_sheets.history")),
			],
			shown,
			move |app, v| {
				let mode = match v {
					"file" => OpenMode::File,
					"history" => OpenMode::History,
					_ => OpenMode::Diff,
				};
				head::set_mode(app, id, mode);
			},
		);
		let shown = match ws {
			Whitespace::Exact => "exact",
			Whitespace::IgnoreSpace => "space",
			Whitespace::IgnoreFormatting => "format",
		};
		segment(
			ui,
			group,
			&tr!("git.diff_sheets.whitespace"),
			&[
				("exact", tr!("git.diff_sheets.exact")),
				("space", tr!("git.diff_sheets.ignore_space")),
				("format", tr!("git.diff_sheets.ignore_format")),
			],
			shown,
			move |app, v| {
				app.session.settings.git.diff_whitespace = match v {
					"space" => Whitespace::IgnoreSpace,
					"format" => Whitespace::IgnoreFormatting,
					_ => Whitespace::Exact,
				};
				app.session.save_settings();
				app.render();
			},
		);
		let group = phone_sheet::group(ui, parts.page, &tr!("git.diff_sheets.layout"));
		Row::new(tr!("git.diff_sheets.wrap_long_lines"))
			.switch(wrap, move |doc, _| {
				crate::view::defer(doc, diff::toggle_wrap);
			})
			.mount(ui, group);
		Row::new(tr!("git.diff_sheets.side_by_side"))
			.switch(split, move |doc, on| {
				crate::view::defer(doc, move |app| {
					if pictures {
						head::set_image_split(app, id, on);
					} else {
						diff::set_split(app, on);
					}
				});
			})
			.mount(ui, group);
		if let Some(rendered) = markdown {
			Row::new(tr!("git.diff_sheets.rendered_markdown"))
				.key("rendered")
				.switch(rendered, move |doc, on| {
					crate::view::defer(doc, move |app| super::rendered::set(app, on));
				})
				.mount(ui, group);
		}
		let group = phone_sheet::group(ui, parts.page, &tr!("git.diff_sheets.file"));
		Row::new(tr!("git.diff_sheets.find_in_diff"))
			.icon(Icon::Search)
			.on_click(move |doc| {
				crate::view::defer(doc, move |app| {
					phone_sheet::close(app);
					super::open_search(app, id);
				});
			})
			.mount(ui, group);
		if let (true, Some(o)) = (can_edit, origin.clone()) {
			let p = path.clone();
			Row::new(tr!("git.diff_sheets.edit_file"))
				.icon(Icon::Pen)
				.on_click(move |doc| {
					let o = o.clone();
					let p = p.clone();
					crate::view::defer(doc, move |app| {
						phone_sheet::close(app);
						editor::start(app, &o, &p);
					});
				})
				.mount(ui, group);
		}
		if let (true, Some(o)) = (wip, origin.clone()) {
			let p = path.clone();
			Row::new(tr!("git.diff_sheets.stash_file"))
				.icon(Icon::Stash)
				.on_click(move |doc| {
					let o = o.clone();
					let p = p.clone();
					crate::view::defer(doc, move |app| {
						phone_sheet::close(app);
						git::run(app, &o, Op::StashFile(p));
						app.render();
					});
				})
				.mount(ui, group);
		}
		if let Some(o) = origin {
			let abs = stencil_files::proto::join(&o.root.root, path.as_bytes())
				.display()
				.to_string();
			Row::new(tr!("git.diff_sheets.copy_file_path"))
				.icon(Icon::Copy)
				.on_click(move |doc| {
					let abs = abs.clone();
					crate::view::defer(doc, move |app| {
						phone_sheet::close(app);
						menus::copy(app, &abs);
					});
				})
				.mount(ui, group);
		}
	});
}

/// The changed-files sheet of block `id`'s working-tree diff.
pub fn files_sheet(app: &mut Tern, id: u64) {
	let Some(staged) = open(app, id).map(|o| o.request.scope == Scope::Staged) else {
		return;
	};
	let n = git::repo(app, id).map_or_default(|r| r.snap.working.files.len());
	let spec = Spec::new(tr!("git.diff_sheets.changed_files"))
		.skins(super::super::PHONE_SKINS)
		.sub(tr!("git.diff_sheets.count_plural_one_file_other_files", count = n))
		.at(Detent::Large);
	phone_sheet::open(app, spec, move |app, parts| {
		let side = Rc::new(Cell::new(staged));
		let ui = &mut app.ui;
		let mut input = NodeId::default();
		let mut seg = NodeId::default();
		let mut list = NodeId::default();
		let seg_props = Segmented::default()
			.option("unstaged", tr!("git.diff_sheets.unstaged"))
			.option("staged", tr!("git.diff_sheets.staged"))
			.value(if staged { "staged" } else { "unstaged" });
		ui!(retain ui, parts.page =>
			<div class="kp-fs">
				<label class="kp-filter">
					<i:search/>
					<input ref={&mut input} type="search"
						placeholder={tr!("git.diff_sheets.filter_changed_files")}
						aria-label={tr!("git.diff_sheets.filter_changed_files")}
						spellcheck="false" autocomplete="off"/>
				</label>
				<div class="kp-fs-seg">
					<Segmented ref={&mut seg} props={seg_props} class="kp-seg mode-seg"
						aria-label={tr!("git.diff_sheets.side")}/>
				</div>
				<div ref={&mut list} class="kp-fs-list"/>
			</div>
		);
		let s = Rc::clone(&side);
		ui.on_action::<SegmentedAction>(seg, move |doc, SegmentedAction::Select(v)| {
			let staged = v == "staged";
			s.set(staged);
			crate::view::defer(doc, move |app| {
				touch::haptic(app, Haptic::Selection);
				fill(app, id, list, staged, input);
			});
			true
		});
		ui.on(input, stencil_ui::EventKind::Input, move |doc, _| {
			let staged = side.get();
			crate::view::defer(doc, move |app| fill(app, id, list, staged, input));
		});
		ui.on_action::<PickFile>(list, move |doc, act| {
			let act = act.clone();
			crate::view::defer(doc, move |app| {
				if !phone_sheet::is_open(app) || !app.ui.contains(list) {
					return;
				}
				phone_sheet::close(app);
				touch::haptic(app, Haptic::Selection);
				let request = DiffRequest {
					path:       act.path,
					old_path:   None,
					scope:      act.scope,
					whitespace: Default::default(),
				};
				git::with_repo(app, act.id, |repo, _| repo.open_file(request, OpenMode::Diff));
				app.render();
			});
			true
		});
		fill(app, id, list, staged, input);
	});
}

/// Lists the files of block `id`'s working tree on one side (`staged`)
/// whose paths hold the filter in `input`, into `list`.
fn fill(app: &mut Tern, id: u64, list: NodeId, staged: bool, input: NodeId) {
	if !phone_sheet::is_open(app) || !app.ui.contains(list) {
		return;
	}
	let Some(root) = git::root(app, id) else {
		return;
	};
	let Some(repo) = app.session.repos.get(&root) else {
		return;
	};
	let query = app.ui.input_value(input).trim().to_lowercase();
	let current = repo.open.as_ref().map(|o| &o.request);
	let mut files: Vec<_> = repo
		.snap
		.working
		.files
		.iter()
		.filter_map(|f| {
			let (change, stat) = if staged {
				(f.staged, f.staged_stat)
			} else {
				(f.unstaged, f.unstaged_stat)
			};
			change?;
			(query.is_empty() || f.path.to_lowercase().contains(&query))
				.then_some((f.path.as_str(), stat))
		})
		.collect();
	files.sort_unstable();
	let scope = if staged {
		Scope::Staged
	} else {
		Scope::Unstaged
	};
	let rows = files.iter().map(|&(path, stat)| {
		let (dir, name) = fmt::split_path(path);
		let on = current.is_some_and(|req| req.path == path && req.scope == scope);
		let value = match stat {
			Some((a, d)) if dir.is_empty() => format!("+{a} −{d}"),
			Some((a, d)) => format!("{dir} · +{a} −{d}"),
			None => dir.to_owned(),
		};
		let pick = PickFile { id, path: path.to_owned(), scope: scope.clone() };
		(pick, name, on, value)
	});
	ui!(patch &mut app.ui, list =>
		<div class="kp-fs-list">
			if files.is_empty() {
				<p class="kp-fs-none">{tr!("git.diff_sheets.no_files")}</p>
			} else {
				<div class="ps-group" role="group" aria-label={tr!("git.diff_sheets.files")}>
					for (pick, name, on, value) in rows, key = pick.path.clone() {
						<button class="ps-row tall" class:kp-cur={on} type="button" on:click={pick}>
							if on { <i:check aria-hidden="true"/> }
							<span class="ps-lbl">{name}</span>
							if !value.is_empty() { <span class="ps-val">{value}</span> }
						</button>
					}
				</div>
			}
		</div>
	);
}
