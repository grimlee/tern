//! The file views' host policy and action dispatch (`EditorPolicy` /
//! `EditorAction` / `FileHandle` for file blocks).

use std::{cell::RefCell, path::PathBuf, rc::Rc, sync::Arc};

use stencil_editor::{
	EditorAction, EditorData, EditorPolicy, FileView, VideoFocus, VideoHandle, VideoView,
};

use super::*;

/// Shared mutable slot for a block's open [`Document`], lent synchronously to
/// `FileHandle` and any child `CodeHandle` / `MarkdownHandle` it mounts.
#[derive(Default)]
pub(in crate::view) struct SharedEditorSource(pub(super) RefCell<Option<Rc<RefCell<Document>>>>);

impl EditorData for SharedEditorSource {
	fn with_doc(&self, f: &mut dyn FnMut(Option<&mut Document>)) -> bool {
		let Ok(slot) = self.0.try_borrow() else {
			return false;
		};
		let Some(doc) = slot.as_ref() else {
			f(None);
			return true;
		};
		let Ok(mut doc) = doc.try_borrow_mut() else {
			return false;
		};
		f(Some(&mut doc));
		true
	}
}

/// Synced base directory on a file view's root for [`EditorPolicy::link_path`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct FileLinkBase(pub(super) Option<PathBuf>);

/// Temporarily holds a pasted image on the file view's root across
/// `handle_input(InputEvent::Paste)` so [`EditorPolicy::paste_image`] can claim
/// it synchronously and defer disk save + insertion.
pub(super) struct PendingPastedImage(pub(super) stencil_window::Image);

/// Attaches the code policy and both action dispatchers to this editor.
pub(super) fn wire(doc: &mut stencil_ui::Document, root: NodeId, id: u64) {
	super::code_host::wire(doc, root, id, 0);
	doc.on_action::<EditorAction>(root, move |doc, action| {
		let action = action.clone();
		crate::view::defer(doc, move |app| {
			if file_handle(app, id) == Some(FileHandle::from_root(root)) {
				dispatch(app, id, action);
			}
		});
		true
	});
}

/// Returns the [`EditorPolicy`] provided at file block `id`'s view root.
pub(in crate::view) fn policy(id: u64, waker: stencil_thread::Wake) -> EditorPolicy {
	EditorPolicy {
		views_diagrams: true,
		opens_disassembler: true,
		adds_languages: cfg!(native),
		mode_keys: mode_keys(),
		markdown_chord: crate::view::keys::markdown_chord,
		waker: Some(Rc::new(move |_, _| waker.clone())),
		open_value_editor: Some(Rc::new(move |doc, _, value| {
			crate::view::defer(doc, move |app| {
				crate::view::draft::open_value(app, id, value);
			});
			true
		})),
		history: Some(Rc::new(move |doc, _, forward| {
			crate::view::defer(doc, move |app| {
				history(app, id, forward);
			});
			true
		})),
		video_focus: Some(VideoFocus {
			large:  false,
			toggle: Rc::new(move |doc, _| {
				crate::view::defer(doc, move |app| full_screen(app, id));
				true
			}),
		}),
		paste_image: Some(Rc::new(move |doc, root| {
			// The callback comes from the nested Markdown editor, while
			// the clipboard payload belongs to its enclosing file view.
			let owner = doc
				.inclusive_ancestors(root)
				.find(|&node| doc.state::<PendingPastedImage>(node).is_some());
			let Some(PendingPastedImage(image)) = owner.and_then(|n| doc.take_state(n)) else {
				return false;
			};
			crate::view::defer(doc, move |app| {
				paste_image_with(app, id, &image);
			});
			true
		})),
		link_path: Some(Rc::new(|doc, root, path| {
			let base = doc.context::<FileLinkBase>(root)?;
			let dir = base.0.as_deref()?;
			relative_link(dir, path)
		})),
		wiki_links: true,
		..EditorPolicy::default()
	}
}

/// Opens file block `id`'s video large in the lightbox, going on from where
/// it is and pausing it here (the player's full-screen button and `f`).
fn full_screen(app: &mut Tern, id: u64) {
	let Some(root) = file_handle(app, id)
		.and_then(|f| f.view(&app.ui))
		.and_then(FileView::video_root)
	else {
		return;
	};
	let video = VideoHandle::from_root(root);
	let Some(from) = video.get(&app.ui).and_then(VideoView::handoff) else {
		return;
	};
	let name = if id == crate::view::quicklook::BLOCK {
		crate::view::quicklook::file(app).map(|f| f.name().to_owned())
	} else {
		app.session
			.pane(id)
			.and_then(Pane::file)
			.map(|b| b.file.name().to_owned())
	};
	video.with(&mut app.ui, |_, v| v.pause());
	crate::view::lightbox::open_video(app, from, name.unwrap_or_default(), video);
}

/// Dispatches one [`EditorAction`] emitted from file block `id`'s view.
pub(in crate::view) fn dispatch(app: &mut Tern, id: u64, action: EditorAction) {
	match action {
		EditorAction::Save(req) => save(app, id, req),
		EditorAction::Mode(m) => mode(app, id, m),
		EditorAction::File(what) => self::action(app, id, what),
		EditorAction::Edited(tx) => super::code_host::edited(app, id, &tx),
		EditorAction::SelectionChanged => super::code_host::selection_changed(app, id),
		EditorAction::Open { target, mods } => super::code_host::open(app, id, &target, mods),
		EditorAction::OpenWiki { target, beside } => super::wiki::open(app, id, &target, beside),
		EditorAction::WikiNotes => super::wiki::notes(app, id),
		EditorAction::Menu { x, y, at } => menu(app, id, x, y, &at),
		EditorAction::Feel(f) => super::code_host::feel(app, f),
		EditorAction::Undoable(what) => super::code_host::undoable(app, id, 0, what),
		EditorAction::CopyText(text) => super::actions::copy_text(app, &text),
		EditorAction::CopyImage(data) => copy_image(app, id, data),
		EditorAction::Asset(path) => asset(app, id, &path),
		EditorAction::ViewDiagram(source) => view_diagram(app, id, &source),
		EditorAction::AddLanguage => add_language(app, id),
		EditorAction::Record(record) => self::record(app, id, record),
		EditorAction::Crumb { at, node } => crumb(app, id, at, node),
		EditorAction::Activate => activate(app, id),
		EditorAction::FocusLeft => focus_left(app, id),
		EditorAction::RequestPaste => request_paste(app, id),
		EditorAction::OpenAttachment { name, bytes } => open_attachment(app, id, &name, bytes),
		EditorAction::RunScript { script, command, cwd } => {
			run_script(app, id, &script, &command, &cwd)
		},
		EditorAction::RunCommand { command, cwd } => run_command(app, id, &command, &cwd),
		EditorAction::OpenBeside { path, key } => open_beside(app, id, &path, &key),
		EditorAction::OpenUrl(url) => open_url(app, &url),
		EditorAction::CheckPath(rel) => check_path(app, id, &rel),
		EditorAction::ActionTags(repo) => action_tags(app, id, &repo),
		EditorAction::GitOp(op) => git_op(app, id, op),
	}
}

/// Opens the Custom Syntax Highlighting guide in the browser.
pub(in crate::view) fn add_language(app: &mut Tern, _id: u64) {
	app.system
		.open_url(crate::view::commands::SYNTAXES_GUIDE_URL);
}

/// Saves file block `id` (or asks for a path on Save As).
pub(in crate::view) fn save(app: &mut Tern, id: u64, req: SaveRequest) {
	let Some(block) = app.session.pane(id).and_then(Pane::file) else {
		return;
	};
	let Some(doc) = app.files.doc_of_block(id).map(|d| d.id) else {
		return;
	};
	if req.ask
		|| req.as_path.is_none()
			&& app
				.files
				.doc_mut(doc)
				.is_some_and(|d| d.new_file && d.file.path.is_empty())
	{
		if crate::session::hosts::on_this_machine(block.file.host) {
			let dialog = SaveDialog {
				title:       Some(
					stencil_i18n::tr!("files_carly.file_editor_host.save_as").into_owned(),
				),
				message:     None,
				button:      Some(stencil_i18n::tr!("files_carly.file_editor_host.save").into_owned()),
				directory:   Some(if block.is_note() {
					crate::session::home_dir()
				} else {
					block.file.dir()
				}),
				name:        Some(if block.is_note() {
					note_file_name(block.name())
				} else {
					block.file.name().to_owned()
				}),
				filters:     Vec::new(),
				show_hidden: false,
			};
			app.files.asking.push(id);
			app.system
				.save_dialog_then(dialog, move |app: &mut Tern, result| {
					answer(app, Ask::SaveAs(id), &result);
				});
		} else if let Some(handle) = file_handle(app, id) {
			// No native dialog browses another host: the location
			// field takes the new path.
			handle.with_view(&mut app.ui, |ui, view| view.focus_location(ui));
		}
		return;
	}
	let now = app.ui.now;
	let over = app.files.doc_mut(doc).and_then(|d| {
		d.saving = Some(now);
		d.savers.push_back(None);
		d.save_failed = None;
		d.over.take()
	});
	app.files.client.save(doc, req.as_path, over);
}

/// Switches file block `id` to `mode` (or opens its table on desktop/phone).
pub(in crate::view) fn mode(app: &mut Tern, id: u64, mode: Mode) {
	if mode == Mode::Table {
		if crate::view::phone::on(app)
			&& !app
				.session
				.pane(id)
				.and_then(Pane::file)
				.is_some_and(|b| stencil_db::format::JSONL.names(&b.file.path))
		{
			record::table_mode(app, id);
		} else {
			show_table(app, id);
		}
		return;
	}
	bind::choose_mode(app, id, false);
	app.session.set_file_mode(id, mode);
	app.render();
}

/// Mode toggle shortcut shown in tooltips.
pub(in crate::view) fn mode_keys() -> String {
	crate::view::keymap::shown_label(&crate::view::keymap::Action::Run(
		crate::view::commands::Command::ToggleSource,
	))
}

/// Runs file action `what` on file block `id`.
pub(in crate::view) fn action(app: &mut Tern, id: u64, what: FileAction) {
	super::actions::action(app, id, what);
}

/// Returns the window's background worker waker for file views.
pub(in crate::view) fn waker(app: &Tern) -> stencil_thread::Wake {
	app.service_wake(Capability::Files)
}

/// Resolves and fetches asset `path` for file block `id`.
pub(in crate::view) fn asset(app: &mut Tern, id: u64, path: &str) {
	// A web image downloads, whichever host the file is on.
	if web::is_web(path) {
		web::start(app, id, path);
		return;
	}
	// A `data:` URI carries its bytes.
	if stencil_encoding::data_url::strip_scheme(path).is_some() {
		let bytes = stencil_encoding::data_url::DataUrl::parse_with_legacy_base64(path)
			.ok_or_else(|| String::from("a data: URI without a payload"))
			.and_then(|data| data.decode().map_err(|error| error.to_string()))
			.map(|bytes| Arc::from(bytes.as_ref()));
		answer_asset(app, id, path, bytes);
		return;
	}
	let quick;
	let base = if id == crate::view::quicklook::BLOCK {
		quick = crate::view::quicklook::file(app);
		quick.as_ref()
	} else {
		app.session.pane(id).and_then(Pane::file).map(|b| &b.file)
	};
	let Some(base) = base else { return };
	let file = FileRef { host: base.host, path: asset_path(base, path) };
	fetch_asset(app, id, &file, path);
}

/// Opens mermaid diagram `source` in the lightbox.
pub(in crate::view) fn view_diagram(app: &mut Tern, _id: u64, source: &str) {
	crate::view::lightbox::open_diagram(app, source);
}

/// Saves pasted `image` beside file block `id` and inserts its Markdown image
/// link.
pub(super) fn paste_image_with(app: &mut Tern, id: u64, image: &stencil_window::Image) -> bool {
	#[cfg(native)]
	{
		let Some(name) = save_pasted(app, id, image) else {
			stencil_kit::toast(
				&mut app.ui,
				&stencil_i18n::tr!("files_carly.file_editor_host.the_pasted_image_can_t_be_saved_here"),
				"",
			);
			return false;
		};
		let txs = file_handle(app, id)
			.and_then(|handle| {
				handle.with(&mut app.ui, |ui, view, doc| {
					let doc = doc?;
					let md = view.markdown()?;
					md.with_view(ui, |ui, md| md.insert_image(ui, doc, &name))
				})
			})
			.flatten()
			.unwrap_or_default();
		for tx in &txs {
			super::code_host::edited(app, id, tx);
		}
		if !txs.is_empty() {
			super::code_host::selection_changed(app, id);
		}
		true
	}
	#[cfg(wasm)]
	{
		let _ = (app, id, image);
		false
	}
}

/// Opens the phone record sheet for row `record` of file block `id`.
pub(in crate::view) fn record(app: &mut Tern, id: u64, record: usize) {
	record::open(app, id, record);
}

/// Opens the breadcrumb menu for `at` / `crumb` on file block `id`.
pub(in crate::view) fn crumb(app: &mut Tern, id: u64, at: Crumb, crumb: NodeId) {
	crate::view::crumbs::open(app, id, at, crumb);
}

/// Steps backward or forward through file block `id`'s shown file history.
pub(in crate::view) fn history(app: &mut Tern, id: u64, forward: bool) -> bool {
	let went = app.session.file_history(id, forward);
	if went {
		app.render();
	}
	went
}

/// Auto-save on focus change: focus went somewhere outside block `id`.
pub(in crate::view) fn focus_left(app: &mut Tern, id: u64) {
	phone::keyboard_moved(app);
	if app.session.settings.files.auto_save != AutoSave::OnFocusChange
		|| file_handle(app, id)
			.and_then(|h| h.view(&app.ui))
			.is_some_and(|v| v.contains_focus(&app.ui))
	{
		return;
	}
	if let Some(doc) = app.files.doc_of_block(id).map(|d| d.id) {
		auto_save(app, doc);
	}
}

/// Updates phone keyboard state after file block `id` activates.
pub(in crate::view) fn activate(app: &mut Tern, _id: u64) {
	phone::keyboard_moved(app);
}

/// Copies `data` onto the system clipboard.
pub(in crate::view) fn copy_image(app: &mut Tern, _id: u64, data: stencil_window::ClipboardData) {
	app.system.set_clipboard(data);
}

fn run_script(app: &mut Tern, id: u64, script: &str, command: &str, cwd: &Path) {
	super::data::run_script(app, id, script, command, cwd);
}

fn run_command(app: &mut Tern, id: u64, command: &str, cwd: &Path) {
	super::data::run_command(app, id, command, cwd);
}

fn open_beside(app: &mut Tern, id: u64, path: &Path, key: &[String]) {
	super::data::open_beside(app, id, path, key);
}

fn check_path(app: &mut Tern, id: u64, rel: &str) {
	super::gitfiles::check_path(app, id, rel);
}

fn action_tags(app: &mut Tern, id: u64, repo: &str) {
	super::gitfiles::action_tags(app, id, repo);
}

fn git_op(app: &mut Tern, id: u64, op: stencil_editor::GitOp) {
	super::gitfiles::git_op(app, id, op);
}

fn open_url(app: &mut Tern, url: &str) {
	let focus = app.session.focus_id().unwrap_or_default();
	if !crate::view::github::route(app, focus, url) {
		app.system.open_url(url.to_owned());
	}
}

fn request_paste(app: &mut Tern, _id: u64) {
	// The window reads the clipboard and pastes into the focused view.
	app.input.paste = Some(crate::view::Paste::Text);
}

fn open_attachment(app: &mut Tern, id: u64, name: &str, bytes: Arc<[u8]>) {
	#[cfg(native)]
	{
		let safe_name = Path::new(name)
			.file_name()
			.and_then(|n| n.to_str())
			.filter(|n| !n.is_empty() && *n != "." && *n != "..")
			.unwrap_or("attachment");
		match LocalCopy::write(id, std::ffi::OsStr::new(safe_name), &bytes) {
			Ok(copy) => {
				let path = copy.path().to_path_buf();
				app.files.attachments.push(copy);
				open_from(app, Open::new(FileRef::local(path), Where::Tab), plugins::Origin::Link);
			},
			Err(error) => {
				tracing::warn!(id, name, %error, "cannot write document attachment");
			},
		}
	}
	#[cfg(wasm)]
	{
		let _ = (app, id, name, bytes);
	}
}
