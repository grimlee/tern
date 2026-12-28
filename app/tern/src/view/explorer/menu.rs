//! Context menus and toolbar dropdown menus for the Files (Explorer) block.

use std::rc::Rc;

use stencil_i18n::tr;
use stencil_kit::MenuItem;
use stencil_ui::{Document, NodeId};
use tern_icons::Icon;

use super::{input, model::EntryItem, ops};
use crate::{
	session::{
		explorer::{GroupBy, SortKey},
		file::{FileRef, Where},
		hosts,
	},
	view::{Tern, keymap, menus},
};

/// Shows the context menu for a clicked entry (or current multi-selection),
/// in groups: open (one entry's), its paths and places, edit, then Move to
/// Trash.
pub fn show_entry_menu(app: &mut Tern, pane_id: u64, entry: EntryItem, x: f32, y: f32) {
	let host = hosts::host_of(pane_id);
	let local = hosts::on_this_machine(host);
	let selected = ops::selected_paths(app, pane_id);
	let multi = selected.len() > 1;
	let path = entry.path.clone();
	let is_dir = entry.is_dir();
	let can_paste = app
		.explorer
		.clipboard
		.as_ref()
		.is_some_and(|c| c.host == host && !c.paths.is_empty());

	let mut open: Vec<MenuItem> = Vec::new();
	if !multi {
		let p = path.clone();
		let e = entry.clone();
		if is_dir {
			open.push(
				MenuItem::new(stencil_i18n::tr!("files_carly.files_menu.open"))
					.lead(Icon::FolderOpen)
					.on_click(move |doc: &mut Document| {
						let p = p.clone();
						crate::view::defer(doc, move |app| ops::navigate(app, pane_id, p));
					}),
			);
			let p_tab = path.clone();
			open.push(
				MenuItem::new(tr!("files_carly.explorer.open_in_new_files_block"))
					.lead(Icon::Split)
					.on_click(move |doc: &mut Document| {
						let p_tab = p_tab.clone();
						crate::view::defer(doc, move |app| {
							app.session.new_explorer(host, p_tab, Where::Beside);
							app.render();
						});
					}),
			);
			let p_term = path.clone();
			open.push(
				MenuItem::new(tr!("files_carly.file_context_menu.terminal_here"))
					.lead(Icon::Terminal)
					.on_click(move |doc: &mut Document| {
						let p_term = p_term.clone();
						crate::view::defer(doc, move |app| {
							ops::open_terminal_here(app, pane_id, p_term);
						});
					}),
			);
		} else {
			open.push(
				MenuItem::new(tr!("files_carly.files_menu.open"))
					.lead(Icon::Open)
					.keys(&stencil_kit::named_chord(&["enter"]))
					.on_click(move |doc: &mut Document| {
						let e = e.clone();
						crate::view::defer(doc, move |app| {
							ops::activate_entry(app, pane_id, &e, false);
						});
					}),
			);
			let (p_beside, p_tab) = (path.clone(), path.clone());
			open.push(menus::icon_row(
				stencil_i18n::tr!("files_carly.files_menu.open_in"),
				Icon::Columns,
				vec![
					menus::RowButton {
						icon:  Icon::Split,
						title: tr!(
							"files_carly.explorer.open_beside_key",
							shortcut = stencil_kit::named_chord(&["alt", "enter"]),
						),
						on:    false,
						run:   Rc::new(move |app: &mut Tern| {
							ops::open_file(app, host, p_beside.clone(), Where::Beside);
						}),
					},
					menus::RowButton {
						icon:  Icon::Plus,
						title: tr!("files_carly.files_menu.open_in_new_tab").into_owned(),
						on:    false,
						run:   Rc::new(move |app: &mut Tern| {
							ops::open_file(app, host, p_tab.clone(), Where::Tab);
						}),
					},
				],
			));
			open.push(
				MenuItem::new(tr!("files_carly.explorer.quick_look"))
					.lead(Icon::Eye)
					.keys("Space")
					.on_click(move |doc: &mut Document| {
						crate::view::defer(doc, move |app| super::toggle_quicklook(app, pane_id));
					}),
			);
			let outside = local.then(|| {
				let p_def = path.clone();
				MenuItem::new(stencil_i18n::tr!("files_carly.file_context_menu.default_app"))
					.lead(Icon::ArrowDiag)
					.on_click(move |doc: &mut Document| {
						let p_def = p_def.clone();
						crate::view::defer(doc, move |app| {
							ops::open_in_default_app(app, host, &p_def);
						});
					})
			});
			let file = FileRef { host, path: path.clone() };
			open.extend(crate::view::file::open_with_menu(app, &file, outside));
		}
	}

	let cp_paths = if multi {
		selected.clone()
	} else {
		vec![path.clone()]
	};
	let mut places = vec![
		MenuItem::new(tr!("files_carly.file_context_menu.copy_path"))
			.lead(Icon::Link)
			.on_click(move |doc: &mut Document| {
				let cp_paths = cp_paths.clone();
				crate::view::defer(doc, move |app| {
					ops::copy_paths_to_clipboard(app, pane_id, cp_paths);
				});
			}),
	];
	if local && !multi {
		let p_rev = path.clone();
		places.push(
			MenuItem::new(stencil_platform::reveal_label())
				.lead(Icon::FolderGo)
				.on_click(move |doc: &mut Document| {
					let p_rev = p_rev.clone();
					crate::view::defer(doc, move |app| ops::reveal_in_os(app, host, &p_rev));
				}),
		);
	}

	let mut edit: Vec<MenuItem> = Vec::new();
	if !multi {
		let p_ren = path.clone();
		edit.push(
			MenuItem::new(tr!("files_carly.files_phone_acts.rename"))
				.lead(Icon::Pen)
				.keys("F2")
				.on_click(move |doc: &mut Document| {
					let p_ren = p_ren.clone();
					crate::view::defer(doc, move |app| ops::start_rename(app, pane_id, Some(p_ren)));
				}),
		);
	}
	edit.extend([
		MenuItem::new(tr!("files_carly.files_menu.duplicate"))
			.lead(Icon::Stack)
			.sub(menus::spelled("cmd+d"))
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| ops::duplicate_selected(app, pane_id));
			}),
		MenuItem::new(if multi {
			tr!("files_carly.explorer.cut_items", count = selected.len())
		} else {
			tr!("files_carly.files_menu.cut").into_owned()
		})
		.lead(Icon::Scissors)
		.sub(menus::spelled("cmd+x"))
		.on_click(move |doc: &mut Document| {
			crate::view::defer(doc, move |app| ops::cut_selected(app, pane_id));
		}),
		MenuItem::new(if multi {
			tr!("files_carly.explorer.copy_items", count = selected.len())
		} else {
			tr!("files_carly.files_menu.copy").into_owned()
		})
		.lead(Icon::Copy)
		.sub(menus::spelled("cmd+c"))
		.on_click(move |doc: &mut Document| {
			crate::view::defer(doc, move |app| ops::copy_selected(app, pane_id));
		}),
	]);
	if is_dir && !multi && can_paste {
		let into = path.clone();
		edit.push(
			MenuItem::new(tr!("files_carly.explorer.paste_into_folder"))
				.lead(Icon::Clipboard)
				.on_click(move |doc: &mut Document| {
					let into = into.clone();
					crate::view::defer(doc, move |app| ops::paste_into(app, pane_id, Some(into)));
				}),
		);
	}

	let trash = vec![
		MenuItem::new(if multi {
			tr!("files_carly.explorer.trash_items", count = selected.len())
		} else {
			tr!("files_carly.files_menu.move_to_trash").into_owned()
		})
		.lead(Icon::Trash)
		.sub(menus::spelled(input::trash_key()))
		.danger()
		.on_click(move |doc: &mut Document| {
			crate::view::defer(doc, move |app| ops::trash_selected(app, pane_id));
		}),
	];

	let items = crate::view::file::groups([open, places, edit, trash]);
	menus::open_at(app, x, y, items);
}

/// Shows the context menu when right-clicking empty space in the folder
/// view (the shown folder's): new entries and paste, undo and redo, a shell
/// and the folder's places, Refresh.
pub fn show_background_menu(app: &mut Tern, pane_id: u64, x: f32, y: f32) {
	let host = hosts::host_of(pane_id);
	let local = hosts::on_this_machine(host);
	let dir = app
		.session
		.pane(pane_id)
		.and_then(|p| p.explorer())
		.map(|b| b.dir.clone())
		.unwrap_or_default();
	let repo = app
		.stage
		.registered::<crate::view::explorer::ExplorerView>(pane_id)
		.and_then(|v| v.backend.repo.clone());
	let can_paste = app
		.explorer
		.clipboard
		.as_ref()
		.is_some_and(|c| c.host == host && !c.paths.is_empty());
	let can_undo = app
		.stage
		.registered::<crate::view::explorer::ExplorerView>(pane_id)
		.is_some_and(|v| v.backend.can_undo());
	let can_redo = app
		.stage
		.registered::<crate::view::explorer::ExplorerView>(pane_id)
		.is_some_and(|v| v.backend.can_redo());

	let mut make = vec![menus::icon_row(
		stencil_i18n::tr!("files_carly.file_context_menu.new"),
		Icon::Plus,
		vec![
			menus::RowButton {
				icon:  Icon::FilePlus,
				title: tr!("files_carly.files_menu.new_file").into_owned(),
				on:    false,
				run:   Rc::new(move |app: &mut Tern| ops::create_new(app, pane_id, false)),
			},
			menus::RowButton {
				icon:  Icon::FolderPlus,
				title: tr!(
					"files_carly.explorer.new_folder_key",
					shortcut = keymap::chord_label("shift+cmd+n"),
				),
				on:    false,
				run:   Rc::new(move |app: &mut Tern| ops::create_new(app, pane_id, true)),
			},
		],
	)];
	if can_paste {
		make.push(
			MenuItem::new(tr!("files_carly.files_menu.paste"))
				.lead(Icon::Clipboard)
				.sub(menus::spelled("cmd+v"))
				.on_click(move |doc: &mut Document| {
					crate::view::defer(doc, move |app| ops::paste_into(app, pane_id, None));
				}),
		);
	}

	let mut history: Vec<MenuItem> = Vec::new();
	if can_undo {
		history.push(
			MenuItem::new(tr!("files_carly.files_ops.undo"))
				.lead(Icon::Undo)
				.sub(menus::spelled("cmd+z"))
				.on_click(move |doc: &mut Document| {
					crate::view::defer(doc, move |app| ops::undo(app, pane_id));
				}),
		);
	}
	if can_redo {
		history.push(
			MenuItem::new(tr!("files_carly.file_phone.redo"))
				.lead(Icon::Redo)
				.sub(menus::spelled("shift+cmd+z"))
				.on_click(move |doc: &mut Document| {
					crate::view::defer(doc, move |app| ops::redo(app, pane_id));
				}),
		);
	}

	let d_term = dir.clone();
	let mut places = vec![
		MenuItem::new(tr!("files_carly.file_context_menu.terminal_here"))
			.lead(Icon::Terminal)
			.on_click(move |doc: &mut Document| {
				let d_term = d_term.clone();
				crate::view::defer(doc, move |app| {
					ops::open_terminal_here(app, pane_id, d_term);
				});
			}),
	];
	if let Some(repo) = repo {
		places.push(
			MenuItem::new(tr!("files_carly.explorer.open_git_block"))
				.lead(Icon::Branch)
				.on_click(move |doc: &mut Document| {
					let repo = repo.clone();
					crate::view::defer(doc, move |app| ops::open_git_block(app, pane_id, repo));
				}),
		);
	}
	let d_cp = dir.clone();
	places.push(
		MenuItem::new(tr!("files_carly.file_context_menu.copy_path"))
			.lead(Icon::Link)
			.on_click(move |doc: &mut Document| {
				let d_cp = d_cp.clone();
				crate::view::defer(doc, move |app| {
					ops::copy_paths_to_clipboard(app, pane_id, vec![d_cp]);
				});
			}),
	);
	if local {
		let d_rev = dir.clone();
		places.push(
			MenuItem::new(stencil_platform::reveal_label())
				.lead(Icon::FolderGo)
				.on_click(move |doc: &mut Document| {
					let d_rev = d_rev.clone();
					crate::view::defer(doc, move |app| ops::reveal_in_os(app, host, &d_rev));
				}),
		);
	}
	let refresh = vec![
		MenuItem::new(tr!("files_carly.explorer.refresh"))
			.lead(Icon::Refresh)
			.sub(menus::spelled("cmd+r"))
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| {
					if let Some(view) = app
						.stage
						.registered_mut::<crate::view::explorer::ExplorerView>(pane_id)
					{
						view.backend.refresh();
					}
					app.render();
				});
			}),
	];

	let items = crate::view::file::groups([make, history, places, refresh]);
	menus::open_at(app, x, y, items);
}

/// Shows the Sort & Group dropdown menu anchored below `button`.
pub fn show_sort_menu(app: &mut Tern, pane_id: u64, button: NodeId) {
	let Some(block) = app
		.session
		.pane(pane_id)
		.and_then(|p| p.explorer())
		.cloned()
	else {
		return;
	};
	let mut items: Vec<MenuItem> = Vec::new();
	items.push(MenuItem::section(tr!("files_carly.files_menu.sort_by")));
	for key in SortKey::ALL {
		let checked = block.sort == key;
		let label = if checked {
			if block.descending {
				format!("{}  ↓", key.label())
			} else {
				format!("{}  ↑", key.label())
			}
		} else {
			key.label().into_owned()
		};
		items.push(
			MenuItem::new(label)
				.radio(checked)
				.on_click(move |doc: &mut Document| {
					crate::view::defer(doc, move |app| {
						app.session.update_explorer(pane_id, |b| b.toggle_sort(key));
						app.render();
					});
				}),
		);
	}

	items.push(MenuItem::separator());
	items.push(
		MenuItem::new(tr!("files_carly.explorer.keep_folders_on_top"))
			.checked(block.folders_first)
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| {
					app.session
						.update_explorer(pane_id, |b| b.folders_first = !b.folders_first);
					app.render();
				});
			}),
	);
	items.push(
		MenuItem::new(tr!("files_carly.files_menu.show_ignored_files"))
			.checked(block.show_ignored)
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| {
					app.session
						.update_explorer(pane_id, |b| b.show_ignored = !b.show_ignored);
					app.render();
				});
			}),
	);

	items.push(MenuItem::separator());
	items.push(MenuItem::section(tr!("files_carly.explorer.group_by")));
	for group in GroupBy::ALL {
		items.push(
			MenuItem::new(group.label())
				.radio(block.group == group)
				.on_click(move |doc: &mut Document| {
					crate::view::defer(doc, move |app| {
						app.session.update_explorer(pane_id, |b| b.group = group);
						app.render();
					});
				}),
		);
	}

	menus::toggle_below(app, button, items);
}
