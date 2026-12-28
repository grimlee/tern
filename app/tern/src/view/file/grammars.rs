//! On-demand Tree-sitter WebAssembly grammar caching and background downloads
//! from `stencil-hq/wasm-grammars`.

use super::*;

/// Result of a background WebAssembly grammar download.
#[cfg(native)]
pub(super) struct DownloadDone {
	lang:     stencil_ast::Lang,
	result:   Result<PathBuf, String>,
	explicit: bool,
}

/// Window-side tracker for on-demand Tree-sitter WASM grammar downloads.
#[derive(Default)]
pub(super) struct GrammarDownloads {
	#[cfg(native)]
	dir_set:   bool,
	#[cfg(native)]
	attempted: stencil_hash::HashSet<stencil_ast::Lang>,
	#[cfg(native)]
	tx:        Option<flume::Sender<DownloadDone>>,
	#[cfg(native)]
	rx:        Option<flume::Receiver<DownloadDone>>,
}

/// Ensures `stencil_ast`'s cache directory points at `<cache>/grammars`.
#[cfg_attr(not(native), allow(dead_code))]
pub(super) fn ensure_dir(files: &mut Files) {
	#[cfg(native)]
	{
		if files.grammars.dir_set {
			return;
		}
		files.grammars.dir_set = true;
		if let Some(dir) = stencil_os::user::Env::current()
			.cache_dir("Tern")
			.map(|d| d.join("grammars"))
		{
			stencil_ast::set_grammar_dir(dir);
		}
	}
	#[cfg(wasm)]
	{
		let _ = files;
	}
}

/// Automatically downloads missing WebAssembly grammars for open documents when
/// online lookups are enabled (`settings.files.online`) and the session is not
/// ephemeral/headless.
pub(super) fn maybe_auto_download(app: &mut Tern) {
	#[cfg(desktop)]
	{
		ensure_dir(&mut app.files);
		if !app.session.settings.files.online || app.session.ephemeral() {
			return;
		}
		let missing: Vec<stencil_ast::Lang> = app
			.files
			.docs
			.iter()
			.filter_map(|d| d.text.as_ref())
			.filter_map(|t| t.borrow().ast_missing_wasm_lang())
			.collect();
		for lang in missing {
			if app.files.grammars.attempted.insert(lang) {
				start_download(app, lang, false);
			}
		}
	}
	#[cfg(not(desktop))]
	{
		let _ = app;
	}
}

/// Explicitly downloads (or retries downloading) the Tree-sitter WebAssembly
/// grammar for the focused file block.
pub(super) fn download_for_focused(app: &mut Tern, id: u64) {
	#[cfg(desktop)]
	{
		ensure_dir(&mut app.files);
		let lang = app
			.files
			.doc_of_block(id)
			.and_then(|d| d.text.as_ref())
			.and_then(|t| t.borrow().ast_lang());
		let Some(lang) = lang else {
			stencil_kit::toast_level(
				&mut app.ui,
				stencil_kit::ToastLevel::Info,
				&stencil_i18n::tr!("files_carly.editor.no_grammar"),
				"",
			);
			return;
		};
		if lang.is_builtin() {
			stencil_kit::toast_level(
				&mut app.ui,
				stencil_kit::ToastLevel::Info,
				&stencil_i18n::tr!(
					"files_carly.editor.grammar_builtin",
					language = lang.canonical_name()
				),
				"",
			);
			return;
		}
		if lang.is_available() {
			if let Some(doc) = app.files.doc_of_block(id).and_then(|d| d.text.clone()) {
				doc.borrow_mut().ast_reload_grammar();
			}
			stencil_kit::toast_level(
				&mut app.ui,
				stencil_kit::ToastLevel::Info,
				&stencil_i18n::tr!(
					"files_carly.editor.grammar_installed",
					language = lang.canonical_name()
				),
				"",
			);
			return;
		}
		stencil_kit::toast_level(
			&mut app.ui,
			stencil_kit::ToastLevel::Info,
			&stencil_i18n::tr!(
				"files_carly.editor.grammar_download",
				language = lang.canonical_name()
			),
			"stencil-hq/wasm-grammars",
		);
		app.files.grammars.attempted.insert(lang);
		start_download(app, lang, true);
	}
	#[cfg(not(desktop))]
	{
		let _ = (app, id);
	}
}

#[cfg(desktop)]
fn start_download(app: &mut Tern, lang: stencil_ast::Lang, explicit: bool) {
	let tx = if let Some(tx) = &app.files.grammars.tx {
		tx.clone()
	} else {
		let (tx, rx) = flume::unbounded();
		app.files.grammars.tx = Some(tx.clone());
		app.files.grammars.rx = Some(rx);
		tx
	};
	let waker = app.files.waker.clone();
	stencil_ast::download_grammar_async(lang, explicit, move |res| {
		let _ = tx.send(DownloadDone { lang, result: res.map_err(|e| e.to_string()), explicit });
		waker.wake();
	});
}

/// Drains finished background grammar downloads, reloading open documents of
/// that language and showing a toast for explicit user downloads.
pub(super) fn poll(app: &mut Tern) -> bool {
	#[cfg(native)]
	{
		let Some(rx) = &app.files.grammars.rx else {
			return false;
		};
		let mut done = Vec::new();
		while let Ok(item) = rx.try_recv() {
			done.push(item);
		}
		if done.is_empty() {
			return false;
		}
		for item in done {
			match item.result {
				Ok(_) => {
					for doc in &app.files.docs {
						if let Some(text) = &doc.text {
							let mut doc = text.borrow_mut();
							if doc.ast_lang() == Some(item.lang) {
								doc.ast_reload_grammar();
							}
						}
					}
					if item.explicit {
						stencil_kit::toast_level(
							&mut app.ui,
							stencil_kit::ToastLevel::Info,
							&stencil_i18n::tr!(
								"files_carly.editor.grammar_install_ok",
								language = item.lang.canonical_name()
							),
							"",
						);
					}
				},
				Err(err) => {
					tracing::warn!(
						language = item.lang.canonical_name(),
						%err,
						"tree-sitter wasm grammar download failed"
					);
					if item.explicit {
						stencil_kit::toast_level(
							&mut app.ui,
							stencil_kit::ToastLevel::Error,
							&stencil_i18n::tr!(
								"files_carly.editor.grammar_install_failed",
								language = item.lang.canonical_name()
							),
							&err,
						);
					}
				},
			}
		}
		true
	}
	#[cfg(wasm)]
	{
		let _ = app;
		false
	}
}
