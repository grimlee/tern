//! The Plugins page: the master switch, this machine's plugins (each with
//! its status and a switch), Reload, the plugins folder, Install… and the
//! remote hosts' plugins, read-only.

use stencil_kit::prefs::{actions, row, section, switch};
#[cfg(desktop)]
use stencil_ui::Event;
use stencil_ui::{Document, NodeId, Tag, ui};
use tern_icons::Icon;
use tern_plugins::catalog::{Entry, Status};

use super::{TernPrefsModel, kit};
#[cfg(native)]
use crate::view::Tern;
use crate::view::commands::Command;

/// An install running on its thread. Its editable source belongs to the page
/// model.
#[cfg(desktop)]
#[derive(Default)]
pub struct Install {
	/// The running install's outcome, once it ends.
	running: Option<flume::Receiver<Result<crate::plugins::cli::Added, String>>>,
}

#[cfg(desktop)]
impl Install {
	/// Whether an install is currently in flight.
	pub(super) fn busy(&self) -> bool {
		self.running.is_some()
	}
}

/// How bad `status` is: Ready < Disabled < Failed.
const fn rank(status: &Status) -> u8 {
	match status {
		Status::Ready => 0,
		Status::Disabled => 1,
		Status::Failed(_) => 2,
	}
}

/// This machine's plugins as both contexts see them: `host`'s catalog
/// entries and `window`'s by id, each with the worse status of the two and
/// the hooks either has paused, sorted by id.
pub(super) fn merge(host: &[Entry], window: &[Entry]) -> Vec<Entry> {
	let mut merged: Vec<Entry> = host.to_vec();
	for entry in window {
		match merged.iter_mut().find(|e| e.id == entry.id) {
			Some(have) => {
				if rank(&entry.status) > rank(&have.status) {
					have.status = entry.status.clone();
				}
				for hook in &entry.paused {
					if !have.paused.contains(hook) {
						have.paused.push(hook.clone());
					}
				}
			},
			None => merged.push(entry.clone()),
		}
	}
	merged.sort_by(|a, b| a.id.cmp(&b.id));
	merged
}

/// The badge's tone and text for `status`.
fn badge(status: &Status) -> (&'static str, String) {
	match status {
		Status::Ready => ("ok", stencil_i18n::tr!("prefs.plugins.ready").into_owned()),
		Status::Disabled => ("", stencil_i18n::tr!("prefs.plugins.off").into_owned()),
		Status::Failed(error) => (
			"bad",
			stencil_i18n::tr!(
				"prefs.plugins.failed_error",
				error = error.lines().next().unwrap_or_default()
			),
		),
	}
}

/// A plugin's row: name, `version · id`, status badge; `editable` adds
/// the switch that keeps it unloaded.
fn plugin_row(
	doc: &mut Document,
	prefs: kit::Prefs,
	model: &mut TernPrefsModel,
	sec: NodeId,
	entry: &Entry,
	editable: bool,
) {
	let hint = if entry.version.is_empty() {
		entry.id.clone()
	} else {
		format!("{} · {}", entry.version, entry.id)
	};
	let name = entry.localized_name();
	let ctl = row(doc, prefs, sec, name, &hint);
	let (tone, mut text) = badge(&entry.status);
	if entry.status == Status::Ready && !entry.paused.is_empty() {
		text =
			stencil_i18n::tr!("prefs.plugins.ready_paused_plugins", plugins = entry.paused.join(", "));
	}
	let b = doc.create(Tag::Span);
	doc.append(ctl, b);
	ui!(patch doc, b => <span class="tn-pf-badge">{text}</span>);
	if !tone.is_empty() {
		doc.add_class(b, tone);
	}
	if editable {
		super::off_switch(doc, prefs, model, ctl, name, entry.id.clone(), |s| {
			&mut s.plugins_disabled
		});
		grants(doc, prefs, model, sec, entry);
	} else {
		super::remote::host_status(doc, ctl);
	}
}

fn visible_grants(entry: &Entry) -> impl Iterator<Item = (&str, &String)> {
	let blocks = entry
		.ui
		.iter()
		.map(|b| (b.name.as_str(), &b.capabilities, false));
	let window = entry
		.window
		.then_some(("window", &entry.window_capabilities, true));
	blocks.chain(window).flat_map(|(part, caps, window)| {
		caps
			.iter()
			.filter(move |cap| match cap.as_str() {
				"lsp" => window && cfg!(desktop),
				_ => tern_plugins::replica::cap::known(cap),
			})
			.map(move |cap| (part, cap))
	})
}

/// A switch per capability each of `entry`'s UI entries (and its window
/// entry) declares: off until the user approves it, whatever the manifest
/// says. Approving `files.write` alone grants nothing without `files`.
fn grants(
	doc: &mut Document,
	prefs: kit::Prefs,
	model: &mut TernPrefsModel,
	sec: NodeId,
	entry: &Entry,
) {
	for (part, cap) in visible_grants(entry) {
		let label = format!("{} · {part} · {cap}", entry.localized_name());
		let hint = if cap == "lsp" {
			stencil_i18n::tr!("prefs.plugins.grant_lsp")
		} else if cap.strip_suffix(".write").is_some() || cap == "clipboard" {
			stencil_i18n::tr!("prefs.plugins.grant_write", part = part).into()
		} else {
			stencil_i18n::tr!("prefs.plugins.grant_read", part = part).into()
		};
		let ctl = row(doc, prefs, sec, &format!("{part}: {cap}"), &hint);
		let key = tern_plugins::replica::cap::approval_key(&entry.id, part);
		super::grant_switch(doc, prefs, model, ctl, &label, key, cap.clone());
	}
}

/// Builds the page.
pub fn build(doc: &mut Document, prefs: kit::Prefs, model: &mut TernPrefsModel) {
	let sec = section(doc, prefs, &stencil_i18n::tr!("prefs.plugins.plugins"));
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.plugins.load_plugins"),
		&stencil_i18n::tr!("prefs.plugins.plugins_in_the_plugins_folder_add_blocks"),
		|s| s.plugins,
		|s, v| s.plugins = v,
	);
	let entries = std::mem::take(&mut model.local_plugins);
	if entries.is_empty() {
		let empty = doc.create(Tag::Div);
		doc.append(sec, empty);
		ui!(patch doc, empty => <div class="pf-status"><i:info/><span>{stencil_i18n::tr!("prefs.plugins.no_plugins_installed")}</span></div>);
	}
	for entry in &entries {
		plugin_row(doc, prefs, model, sec, entry, true);
	}
	model.local_plugins = entries;
	folder(doc, prefs, model, sec);

	let remotes = std::mem::take(&mut model.remote_plugins);
	for (name, plugins) in &remotes {
		let sec = section(doc, prefs, name);
		for entry in plugins {
			plugin_row(doc, prefs, model, sec, entry, false);
		}
	}
	model.remote_plugins = remotes;
}

/// Reload, the plugins folder and Install… (iOS: where the folder is in
/// Files).
fn folder(doc: &mut Document, prefs: kit::Prefs, model: &TernPrefsModel, sec: NodeId) {
	let ctl = actions(
		doc,
		prefs,
		sec,
		&stencil_i18n::tr!("prefs.plugins.plugins_folder"),
		&stencil_i18n::tr!("prefs.plugins.reload_picks_up_plugins_added_removed_or"),
	);
	let btns = doc.create(Tag::Div);
	doc.append(ctl, btns);
	ui!(patch doc, btns =>
		<div class="pf-btns">
			<button class="btn sm" title={Command::ReloadPlugins.title()}
				on:click={|doc: &mut Document, _| crate::view::defer(doc, |app| Command::ReloadPlugins.run(app))}><i:rewind/>{stencil_i18n::tr!("prefs.plugins.reload")}</button>
		</div>
	);
	#[cfg(wasm)]
	let _ = btns;
	#[cfg(native)]
	{
		let open_btn = doc.create(Tag::Button);
		doc.append(btns, open_btn);
		ui!(patch doc, open_btn =>
			<button class="btn sm" on:click={|doc: &mut Document, _| crate::view::defer(doc, open_folder)}><i:open/>{stencil_i18n::tr!("prefs.plugins.open_plugins_folder")}</button>
		);
	}
	#[cfg(target_os = "ios")]
	{
		let status = doc.create(Tag::Div);
		doc.append(sec, status);
		ui!(patch doc, status =>
			<div class="pf-status"><i:info/><span>{stencil_i18n::tr!("prefs.plugins.add_plugins_in_the_files_app_on")}</span></div>
		);
	}
	#[cfg(target_os = "android")]
	{
		let status = doc.create(Tag::Div);
		doc.append(sec, status);
		ui!(patch doc, status =>
			<div class="pf-status"><i:info/><span>{stencil_i18n::tr!("prefs.plugins.add_plugins_to_tern_s_documents_plugins")}</span></div>
		);
	}
	#[cfg(desktop)]
	install_row(doc, prefs, model, sec);
	#[cfg(not(desktop))]
	let _ = model;
}

/// Opens the plugins folder, creating it first.
#[cfg(native)]
fn open_folder(app: &mut Tern) {
	match crate::plugins::dir() {
		Some(dir) => match std::fs::create_dir_all(&dir) {
			Ok(()) => app.system.open_path(dir),
			Err(error) => stencil_kit::toast_level(
				&mut app.ui,
				stencil_kit::ToastLevel::Error,
				&stencil_i18n::tr!("prefs.plugins.cannot_create_the_plugins_folder"),
				&error.to_string(),
			),
		},
		None => stencil_kit::toast_level(
			&mut app.ui,
			stencil_kit::ToastLevel::Info,
			&stencil_i18n::tr!("prefs.plugins.tern_keeps_no_plugins_here"),
			&stencil_i18n::tr!("prefs.plugins.there_is_no_config_folder_to_keep"),
		),
	}
}

/// The Install… row: a source (a directory or git URL) and its button.
#[cfg(desktop)]
fn install_row(doc: &mut Document, prefs: kit::Prefs, model: &TernPrefsModel, sec: NodeId) {
	let ctl = actions(
		doc,
		prefs,
		sec,
		&stencil_i18n::tr!("prefs.plugins.install"),
		&stencil_i18n::tr!("prefs.plugins.a_plugin_directory_or_a_git_url"),
	);
	let busy = model.install_busy;
	let mut input = NodeId::default();
	let mut go = NodeId::default();
	let wrap = doc.create(Tag::Div);
	doc.append(ctl, wrap);
	ui!(patch doc, wrap =>
		<div class="pf-btns">
			<input ref={&mut input} class="pf-in tn-pf-in" placeholder={stencil_i18n::tr!("prefs.plugins.src_plugin_or_github_com")}
				autocomplete="off" spellcheck="false" aria-label={stencil_i18n::tr!("prefs.plugins.plugin_to_install")}
				on:input={move |doc: &mut Document, ev: &mut Event| {
					let value = doc.input_value(ev.current).to_owned();
					super::with_model(doc, prefs, |m| m.install_source = value);
				}}/>
			<button ref={&mut go} class="btn sm" on:click={|doc: &mut Document, _| crate::view::defer(doc, install)}><i:plus/>{stencil_i18n::tr!("prefs.plugins.install_2")}</button>
		</div>
	);
	doc.set_input_value(input, &model.install_source);
	if busy {
		doc.set_attr(go, "disabled", "true");
	}
}

/// Installs the typed source on a thread; [`poll`] reports the outcome.
#[cfg(desktop)]
fn install(app: &mut Tern) {
	let source = app.prefs.model.borrow().install_source.trim().to_owned();
	if source.is_empty() || app.prefs.install.running.is_some() {
		return;
	}
	let (tx, rx) = flume::bounded(1);
	let wake = app.service_wake(crate::view::services::Capability::Prefs);
	let spawned = stencil_thread::Builder::new("tern-plugin-install", stencil_thread::Qos::User)
		.spawn(move || {
			let result = crate::plugins::cli::install(&source, false).map_err(|e| e.to_string());
			let _ = tx.send(result);
			wake.wake();
		});
	if let Err(error) = spawned {
		tracing::warn!(%error, "cannot start the plugin install");
		stencil_kit::toast_level(
			&mut app.ui,
			stencil_kit::ToastLevel::Error,
			&stencil_i18n::tr!("prefs.plugins.couldn_t_install_the_plugin"),
			&error.to_string(),
		);
		return;
	}
	app.prefs.install.running = Some(rx);
	super::refresh(app);
	app.render();
}

/// Reports a finished install as a toast, then reloads both contexts and
/// the page.
#[cfg(desktop)]
pub fn poll(app: &mut Tern) {
	let Some(rx) = &app.prefs.install.running else {
		return;
	};
	let result = match rx.try_recv() {
		Ok(result) => result,
		Err(flume::TryRecvError::Empty) => return,
		Err(_) => Err(stencil_i18n::tr!("prefs.plugins.the_install_stopped").into_owned()),
	};
	app.prefs.install.running = None;
	match result {
		Ok(added) => {
			app.prefs.model.borrow_mut().install_source.clear();
			let title = stencil_i18n::tr!(
				"prefs.plugins.installed_id_version",
				id = &added.id,
				version = added.version.clone()
			);
			match &added.warning {
				Some(warning) => {
					stencil_kit::toast_level(
						&mut app.ui,
						stencil_kit::ToastLevel::Info,
						&title,
						warning,
					);
				},
				None => stencil_kit::toast(&mut app.ui, &title, &added.dir.display().to_string()),
			}
			app.session.reload_plugins();
			crate::plugins::reload(app);
		},
		Err(error) => stencil_kit::toast_level(
			&mut app.ui,
			stencil_kit::ToastLevel::Error,
			&stencil_i18n::tr!("prefs.plugins.cannot_install_the_plugin"),
			&error,
		),
	}
	super::refresh(app);
	app.render();
}

#[cfg(test)]
mod tests {
	use super::*;

	fn entry(id: &str, status: Status) -> Entry {
		Entry { id: id.into(), name: id.into(), status, ..Entry::default() }
	}

	#[test]
	fn lsp_grants_are_only_offered_for_desktop_windows() {
		let mut plugin = entry("probe", Status::Ready);
		plugin.window = true;
		plugin.window_capabilities = vec!["lsp".into()];
		plugin.ui.push(tern_plugins::catalog::UiBundle {
			name: "review".into(),
			capabilities: vec!["lsp".into(), "git".into()],
			..Default::default()
		});
		let shown: Vec<_> = visible_grants(&plugin)
			.map(|(part, cap)| (part, cap.as_str()))
			.collect();
		if cfg!(desktop) {
			assert_eq!(shown, [("review", "git"), ("window", "lsp")]);
		} else {
			assert_eq!(shown, [("review", "git")]);
		}
	}

	#[test]
	fn remote_plugin_status_uses_the_host_heading_not_a_client_label() {
		use std::{cell::RefCell, rc::Rc};

		use kit::PrefsModel;

		let mut doc = Document::new();
		let body = doc.body();
		let model = Rc::new(RefCell::new(TernPrefsModel::default()));
		let opts = kit::Options { title: "Settings".into(), search: true, form: kit::Form::Sheet };
		let prefs = kit::Prefs::mount_model(&mut doc, body, opts, Rc::clone(&model));
		let mut model = model.borrow_mut();
		model.kit = prefs;
		model.remote_host = Some(1);
		let ssh = entry("ssh", Status::Ready);
		model.local_plugins.push(ssh.clone());
		model.remote_plugins.push(("server".into(), vec![ssh]));
		model.build(&mut doc, prefs, super::super::Page::Plugins);

		let badges = doc
			.query_all_in(prefs.target(&doc), ".tn-pf-badge")
			.unwrap();
		let [local, remote] = badges.as_slice() else {
			panic!("expected both plugin statuses")
		};
		let row = |badge| doc.parent(doc.parent(badge).unwrap()).unwrap();
		assert!(!doc.query_all_in(row(*local), ".tn-at").unwrap().is_empty());
		assert!(doc.query_all_in(row(*remote), ".tn-at").unwrap().is_empty());
	}

	#[test]
	fn merge_keeps_the_worse_status_and_both_sides() {
		let host = [entry("b", Status::Ready), entry("c", Status::Failed("host".into()))];
		let window = [
			entry("a", Status::Ready),
			entry("b", Status::Failed("window".into())),
			entry("c", Status::Disabled),
		];
		let merged = merge(&host, &window);
		let got: Vec<(&str, &Status)> = merged.iter().map(|e| (e.id.as_str(), &e.status)).collect();
		assert_eq!(got, [
			("a", &Status::Ready),
			("b", &Status::Failed("window".into())),
			("c", &Status::Failed("host".into())),
		]);
	}
}
