//! The Settings screen while the focused tab runs on a remote host.
//!
//! Every row says which machine it applies on ([`crate::settings::side`]),
//! found by trying its control on a copy of the window's settings
//! ([`place`]): "At client" (the window's own, the default), "At host"
//! (the host's own, read and saved through its daemon:
//! [`Session::ask_host_prefs`]), or for a preference each machine keeps a
//! choice of the two, which picks whose value the row shows and edits.
//! Host rows wait, disabled, until the host said its settings, and stay so
//! on a host whose Tern is too old to say them.
//!
//! [`Session::ask_host_prefs`]: crate::session::Session::ask_host_prefs

use std::collections::HashMap;

use serde_json::Value;
use stencil_kit::prefs as kit;
use stencil_settings::Side;
use stencil_ui::{Document, NodeId, Tag, ui};

use super::{Tern, TernPrefsModel};
use crate::{
	session::hosts::HostId,
	settings::{Settings, side},
};

/// Which machine's settings a control edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum At {
	/// The window's own.
	Client,
	/// The focused tab's host's: a remote host's own (through its daemon),
	/// else the window's.
	Host,
}

/// The sheet's remote view state.
#[derive(Default)]
pub(super) struct Remote {
	/// For preferences each machine keeps, which one each row edits, by
	/// dotted key (unset: the client's).
	pub at:      HashMap<String, At>,
	/// The window's settings as a tree, while a page builds (what each
	/// control's trial is compared with).
	pub base:    Option<Value>,
	/// What a host control edits while the host's settings are unknown
	/// (its rows are disabled then).
	pub scratch: Settings,
}

/// The remote host the focused tab runs on.
pub(super) fn host(app: &Tern) -> Option<HostId> {
	let pane = app.session.focused()?;
	app.session.remote_host_of(pane.id).map(|h| h.id)
}

/// The remote view's rebuild key: the host, its settings' revision and the
/// rows' machine choices.
pub(super) type RowsKey = (HostId, u64, Vec<(String, At)>);

/// What the remote view's rows depend on, for the page's rebuild key: the
/// host, its settings' revision and the rows' machine choices.
pub(super) fn key(model: &TernPrefsModel) -> Option<RowsKey> {
	let host = model.remote_host?;
	let rev = model.host_prefs.as_ref().map_or(0, |(rev, _)| *rev);
	let mut at: Vec<_> = model
		.remote
		.at
		.iter()
		.map(|(k, &v)| (k.clone(), v))
		.collect();
	at.sort();
	Some((host, rev, at))
}

/// Forgets the base tree (the page rebuilt or closed).
pub(super) fn clearing(model: &mut TernPrefsModel) {
	model.remote.base = None;
}

/// Where the control in row slot `ctl` reads and writes ([`At`]), told by
/// what `probe` changes on a copy of the window's settings, its row marked
/// with the machine; the client's (unmarked) outside a remote view.
pub(super) fn place(
	doc: &mut Document,
	prefs: kit::Prefs,
	model: &mut TernPrefsModel,
	ctl: NodeId,
	probe: &dyn Fn(&mut Settings),
) -> At {
	if model.remote_host.is_none() {
		return At::Client;
	}
	let base = model
		.remote
		.base
		.get_or_insert_with(|| serde_json::to_value(&model.settings).unwrap_or_default())
		.clone();
	let mut tried = model.settings.clone();
	probe(&mut tried);
	let tried = serde_json::to_value(&tried).unwrap_or_default();
	let mut keys = Vec::new();
	changed(&base, &tried, &mut String::new(), &mut keys);
	let Some(first) = keys.first().cloned() else {
		return At::Client;
	};
	let side = keys
		.iter()
		.map(|key| side::of(key).unwrap_or(Side::VIEWER))
		.fold(side::of(&first).unwrap_or(Side::VIEWER), |a, b| a | b);
	mark(doc, prefs, model, ctl, &first, side)
}

/// Marks every row a page built without saying where it applies (its own
/// controls, which edit the window's settings) "At client", in a remote
/// view.
pub(super) fn mark_rest(doc: &mut Document, prefs: kit::Prefs, model: &mut TernPrefsModel) {
	if model.remote_host.is_none() {
		return;
	}
	let page = prefs.target(doc);
	let rows = doc.query_all_in(page, ".pf-row").unwrap_or_default();
	for row in rows {
		if let Some(&ctl) = doc.children(row).last() {
			mark(doc, prefs, model, ctl, "", Side::VIEWER);
		}
	}
}

/// [`place`] for a control the app builds itself, editing dotted `key`.
#[cfg(desktop)]
pub(super) fn place_key(
	doc: &mut Document,
	prefs: kit::Prefs,
	model: &mut TernPrefsModel,
	ctl: NodeId,
	key: &str,
) -> At {
	if model.remote_host.is_none() {
		return At::Client;
	}
	mark(doc, prefs, model, ctl, key, side::of(key).unwrap_or(Side::VIEWER))
}

/// The settings at `at`: the host's once it said them, else a scratch copy
/// (its rows are disabled).
pub(super) fn settings(model: &mut TernPrefsModel, at: At) -> &mut Settings {
	let host = match at {
		At::Client => None,
		At::Host => model.remote_host,
	};
	let Some(_) = host else {
		return &mut model.settings;
	};
	match model.host_prefs.as_mut().and_then(|(_, s)| s.as_mut()) {
		Some(settings) => settings,
		None => &mut model.remote.scratch,
	}
}

/// Marks the row of slot `ctl` (once) with the machine `side` applies on
/// and returns where it edits: a tag, or for a preference each machine
/// keeps a choice of the two for `key`. A host row is disabled until the
/// host's settings arrived (asked for here).
fn mark(
	doc: &mut Document,
	prefs: kit::Prefs,
	model: &mut TernPrefsModel,
	ctl: NodeId,
	key: &str,
	side: Side,
) -> At {
	let at = match (side.host(), side.viewer()) {
		(true, true) => model.remote.at.get(key).copied().unwrap_or(At::Client),
		(true, false) => At::Host,
		_ => At::Client,
	};
	let ready = at == At::Client || ready(doc, model);
	let Some(row) = doc
		.parent(ctl)
		.filter(|&row| !doc.has_class(row, "tn-at-marked"))
	else {
		return at;
	};
	doc.add_class(row, "tn-at-marked");
	doc.toggle_class(row, "tn-at-wait", !ready);
	doc.set_attr(row, "aria-disabled", (!ready).to_string());
	let Some(&lbl) = doc.children(row).first() else {
		return at;
	};
	if side.host() && side.viewer() {
		let key = key.to_owned();
		let seg = doc.create(Tag::Div);
		doc.append(lbl, seg);
		ui!(patch doc, seg =>
			<div class="tn-at pf-seg sm" role="radiogroup" aria-label={stencil_i18n::tr!("prefs.remote.applies_at")}/>
		);
		for (choice, name) in [
			(At::Host, stencil_i18n::tr!("prefs.remote.at_host")),
			(At::Client, stencil_i18n::tr!("prefs.remote.at_client")),
		] {
			let key = key.clone();
			let on = choice == at;
			let btn = doc.create(Tag::Button);
			doc.append(seg, btn);
			ui!(patch doc, btn =>
				<button class:on={on} role="radio" aria-checked={on.to_string()}
					on:click={move |doc, _| {
						super::with_model(doc, prefs, |m| {
							m.remote.at.insert(key.clone(), choice);
						});
						kit::refresh(doc, prefs);
						kit::sync(doc, prefs);
						crate::view::defer(doc, Tern::render);
					}}>{name}</button>
			);
		}
		stencil_kit::slide_thumb(doc, seg);
	} else {
		let name = if at == At::Host {
			stencil_i18n::tr!("prefs.remote.at_host")
		} else {
			stencil_i18n::tr!("prefs.remote.at_client")
		};
		let tag = doc.create(Tag::Div);
		doc.append(lbl, tag);
		ui!(patch doc, tag => <div class="tn-at"><span class="tn-at-tag">{name}</span></div>);
	}
	at
}

/// Leaves the row of slot `ctl` untagged by [`mark_rest`]: it shows a
/// host's state under a section naming that host and edits no setting.
pub(super) fn host_status(doc: &mut Document, ctl: NodeId) {
	if let Some(row) = doc.parent(ctl) {
		doc.add_class(row, "tn-at-marked");
	}
}

/// Whether the remote host's settings arrived, asking for them the first time.
fn ready(doc: &mut Document, model: &mut TernPrefsModel) -> bool {
	let Some(host) = model.remote_host else {
		return false;
	};
	if !model.host_prefs_asked {
		model.host_prefs_asked = true;
		crate::view::defer(doc, move |app| {
			if app.session.ask_host_prefs(host) {
				app.render();
			}
		});
	}
	model
		.host_prefs
		.as_ref()
		.is_some_and(|(_, settings)| settings.is_some())
}

/// The dotted leaf keys under `path` where `before` and `after` differ:
/// sections (objects whose fields have sides of their own) are walked.
fn changed(before: &Value, after: &Value, path: &mut String, out: &mut Vec<String>) {
	if before == after {
		return;
	}
	match (before, after) {
		(Value::Object(a), Value::Object(b)) if path.is_empty() || side::of(path).is_none() => {
			for (key, value) in b {
				let len = path.len();
				if !path.is_empty() {
					path.push('.');
				}
				path.push_str(key);
				changed(a.get(key).unwrap_or(&Value::Null), value, path, out);
				path.truncate(len);
			}
		},
		_ => out.push(path.clone()),
	}
}
