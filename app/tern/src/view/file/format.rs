//! Formatting file blocks: Format Document (`⇧⌥F`), Format Selection, and
//! Format on Save (`files.format_on_save`).
//!
//! Runs the formatter on the host holding the file through the file hub
//! ([`client::Files::format`]), then applies the output as a minimal line-level
//! [`ChangeSet`] through [`stencil_code::apply_changes`] so cursors,
//! selections, folds, scroll anchor and undo history stay intact.

use std::ops::Range;

use super::*;

/// An in-flight format request for a file block.
pub(super) struct PendingFormat {
	/// Ticket returned by [`client::Files::format`].
	pub ticket:     u64,
	/// File block id.
	pub block:      u64,
	/// Open document id.
	pub doc:        u64,
	/// Document version when formatting started (stale responses are ignored).
	pub version:    u64,
	/// Byte range formatted (`None` for the whole document).
	pub selection:  Option<Range<usize>>,
	/// Save the file once formatting finishes (Format on Save).
	pub save_after: bool,
	/// Suppress "no formatter" toasts (used during Format on Save).
	pub quiet:      bool,
}

/// Formats the entire document of file block `id` (`⇧⌥F`).
pub fn format_document(app: &mut Tern, id: u64) {
	start(app, id, None, false, false);
}

/// Formats the primary selection of file block `id` (falls back to the whole
/// document if no text is selected).
pub fn format_selection(app: &mut Tern, id: u64) {
	let selection = code_handle(app, id)
		.and_then(|c| c.view(&app.ui))
		.map(|code| {
			let primary = code.selections().primary();
			primary.range()
		})
		.filter(|r| !r.is_empty());
	start(app, id, selection, false, false);
}

/// Starts formatting before saving when `files.format_on_save` is enabled.
///
/// Returns `true` when an async format request was started and will call
/// [`saves::save_now`] on completion; `false` means the caller should save
/// immediately.
pub(super) fn format_before_save(app: &mut Tern, id: u64) -> bool {
	if !app.session.settings.files.format_on_save {
		return false;
	}
	let Some(d) = app.files.doc_of_block(id) else {
		return false;
	};
	if d.file.is_note()
		|| d.file.path.as_os_str().is_empty()
		|| d.read_only.is_some()
		|| d.load != Load::Ready
	{
		return false;
	}
	let path_str = d.file.path.to_string_lossy();
	let has_override =
		crate::files::format::override_for_path(&path_str, &app.session.settings.files.formatters)
			.is_some();
	let known_lang = crate::files::format::language_id_for_path(&path_str).is_some();
	if !has_override && !known_lang {
		return false;
	}
	start(app, id, None, true, true)
}

fn start(
	app: &mut Tern,
	id: u64,
	selection: Option<Range<usize>>,
	save_after: bool,
	quiet: bool,
) -> bool {
	let Some((doc_id, host, path, text, version, read_only)) =
		app.files.doc_of_block(id).and_then(|d| {
			let t = d.text.as_ref()?.borrow();
			Some((
				d.id,
				d.file.host,
				d.file.path.clone(),
				t.text.to_string(),
				t.version,
				d.read_only.is_some(),
			))
		})
	else {
		return false;
	};
	if read_only {
		if !quiet {
			stencil_kit::toast_level(
				&mut app.ui,
				stencil_kit::ToastLevel::Info,
				&stencil_i18n::tr!("files_carly.editor.read_only"),
				"",
			);
		}
		return false;
	}
	let path_str = path.to_string_lossy();
	let command =
		crate::files::format::override_for_path(&path_str, &app.session.settings.files.formatters)
			.map(str::to_owned);
	let ticket = app
		.files
		.client
		.format(host, &path, text, selection.clone(), command);
	app.files.formats.push(PendingFormat {
		ticket,
		block: id,
		doc: doc_id,
		version,
		selection,
		save_after,
		quiet,
	});
	app.files.waker.wake();
	true
}

/// Applies the result of a [`client::Files::format`] request.
pub(super) fn formatted(
	app: &mut Tern,
	ticket: u64,
	text: Option<String>,
	formatter: String,
	error: Option<String>,
) -> bool {
	let Some(at) = app.files.formats.iter().position(|p| p.ticket == ticket) else {
		return false;
	};
	let pending = app.files.formats.remove(at);
	match (text, error) {
		(Some(output), None) => {
			let diff = app
				.files
				.doc(pending.doc)
				.and_then(|d| d.text.as_ref())
				.and_then(|t| {
					let doc = t.borrow();
					if doc.version != pending.version {
						return None;
					}
					let changes = match &pending.selection {
						Some(sel) => {
							crate::files::format::minimal_selection_diff(&doc.text, sel.clone(), &output)
						},
						None => crate::files::format::minimal_diff(&doc.text, &output),
					};
					Some(changes)
				});
			if let Some(changes) = diff
				&& !changes.is_empty()
				&& let Some(code) = code_handle(app, pending.block)
			{
				stencil_code::apply_changes(
					&mut app.ui,
					code.root(),
					changes,
					stencil_textbuf::EditKind::Replace,
				);
				if !pending.quiet && !pending.save_after {
					stencil_kit::toast(
						&mut app.ui,
						&stencil_i18n::tr!(
							"files_carly.editor.formatted",
							formatter = formatter.as_str()
						),
						"",
					);
				}
			}
		},
		(_, Some(err)) => {
			tracing::debug!(block = pending.block, error = %err, "format failed");
			if !pending.quiet {
				stencil_kit::toast_level(
					&mut app.ui,
					stencil_kit::ToastLevel::Warning,
					&stencil_i18n::tr!("files_carly.editor.format_failed"),
					&err,
				);
			}
		},
		(None, None) => {},
	}
	if pending.save_after {
		saves::save_now(app, pending.block);
	}
	true
}

/// Handles a hub failure for a pending format request.
pub(super) fn format_failed(app: &mut Tern, ticket: u64, error: &wire::Error) -> bool {
	let Some(at) = app.files.formats.iter().position(|p| p.ticket == ticket) else {
		return false;
	};
	let pending = app.files.formats.remove(at);
	if !pending.quiet {
		stencil_kit::toast_level(
			&mut app.ui,
			stencil_kit::ToastLevel::Warning,
			&stencil_i18n::tr!("files_carly.editor.format_failed"),
			&error.to_string(),
		);
	}
	if pending.save_after {
		saves::save_now(app, pending.block);
	}
	true
}
