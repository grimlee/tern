//! Plugins' notes over the text of panes' surfaces (`cx.session:annotate`):
//! kept on the pane ([`crate::session::PaneNotes`]), drawn by its surface
//! views ([`tern_surface::notes`]), and what the reader does to them handed
//! to the plugin that set them (its `annotation` handlers).
//!
//! They live in this window: they go with the pane, or when their plugin
//! reloads or turns off ([`forget`]), and never reach the program or its
//! transcript.

use tern_surface::notes::{Note, NoteAct};

use crate::view::Tern;

/// Sets `note` on pane `pane`, in place of its owner's note of the same
/// id; false when there is no such pane.
pub fn set(app: &mut Tern, pane: u64, note: Note) -> bool {
	let Some(p) = app.session.pane_mut(pane) else {
		return false;
	};
	p.notes.set(note);
	app.session.version += 1;
	true
}

/// Removes plugin `owner`'s note `id` from pane `pane`, or all of its notes
/// there with `None`; true when any went.
pub fn remove(app: &mut Tern, pane: u64, owner: &str, id: Option<&str>) -> bool {
	let gone = app
		.session
		.pane_mut(pane)
		.is_some_and(|p| p.notes.remove(owner, id));
	if gone {
		app.session.version += 1;
	}
	gone
}

/// Plugin `owner`'s notes on pane `pane`, in the order set.
pub fn of(app: &Tern, pane: u64, owner: &str) -> Vec<Note> {
	app.session.pane(pane).map_or_default(|p| {
		p.notes
			.list
			.iter()
			.filter(|n| n.owner == owner)
			.cloned()
			.collect()
	})
}

/// Removes every surface note and Git annotation of plugin `owner`.
pub fn forget(app: &mut Tern, owner: &str) {
	let mut gone = false;
	for pane in &mut app.session.panes {
		gone |= pane.notes.remove(owner, None);
		gone |= pane.git_annotations.remove(owner);
	}
	if gone {
		app.session.version += 1;
	}
}

/// The reader acted on plugin `owner`'s note `id` on pane `pane`: its
/// `annotation` handlers hear it.
pub fn event(app: &mut Tern, pane: u64, owner: &str, id: &str, act: NoteAct) {
	#[cfg(native)]
	super::window::annotation(app, owner, pane, id, act, None);
	#[cfg(not(native))]
	let _ = (app, pane, owner, id, act);
}

/// The reader clicked `owner`'s inline Git note.
pub fn git_event(app: &mut Tern, pane: u64, owner: &str, id: &str, path: &str) {
	#[cfg(native)]
	super::window::annotation(app, owner, pane, id, NoteAct::Click, Some(path));
	#[cfg(not(native))]
	let _ = (app, pane, owner, id, path);
}
