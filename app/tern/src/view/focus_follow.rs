//! Focus follows mouse ([`Settings::focus_follows_mouse`]): moving the mouse
//! over a pane focuses the pane, without a click.
//!
//! Only a real mouse move changes the focus. A pane that opens or slides under
//! a resting pointer does not take the focus from the keyboard.
//!
//! [`Settings::focus_follows_mouse`]: crate::settings::Settings::focus_follows_mouse

use std::cell::Cell;

use stencil_ui::{EventKind, NodeId, PointerType, gfx::Vec2};

use super::{Tern, files, stage};

/// Mounts the listener that focuses the pane under a moving mouse.
///
/// Call once per window, after the stage is mounted.
///
/// # Arguments
///
/// * `app` - The window to mount the listener in.
pub fn mount(app: &mut Tern) {
	let body = app.ui.body();
	let last_position = Cell::new(None);
	app.ui
		.on_capture_event(body, EventKind::PointerMove, move |doc, ev| {
			// Windows repeats the last move while the pointer rests, e.g. when
			// typing hides the cursor.
			let position = Vec2::new(ev.x, ev.y);
			let repeated = last_position.replace(Some(position)) == Some(position);
			// Pressure means a held button: a selection, a resize or a drag.
			if repeated || ev.pointer.kind == PointerType::Touch || ev.pointer.pressure > 0.0 {
				return;
			}
			if let Some(pane_root) = doc.closest(ev.target, ".tn-pane") {
				super::defer_tracked(doc, move |app| follow(app, pane_root));
			}
		});
}

/// Focuses the pane under the mouse, unless something else needs the keyboard.
///
/// # Arguments
///
/// * `app` - The window the mouse moved in.
/// * `pane_root` - The root node of the pane under the mouse.
fn follow(app: &mut Tern, pane_root: NodeId) {
	let session = &app.session;
	if !session.settings.focus_follows_mouse
		|| !session.window_focused
		|| !session.summoned().is_empty()
		|| session.glimpse().is_some()
		|| stage::overlay_holds_keys(app)
		|| typing_outside_panes(app)
	{
		return;
	}
	let Some(pane) = session
		.visible()
		.into_iter()
		.find(|&id| app.stage.pane_root(id) == Some(pane_root))
	else {
		return;
	};
	// Focusing a Workplane sheet raises the sheet over its neighbors, and
	// focusing a stashed PiP brings the PiP back. Both wait for a click.
	let stashed = session.pip(pane).is_some_and(|pip| pip.stashed.is_some());
	if stashed || session.workplane_of(pane).is_some() {
		return;
	}

	// The file tree and the Agent Inspector keep the keyboard through a
	// render until blurred.
	let leaves_column = files::has_focus(app) || super::inspector_dock::has_focus(app);
	if leaves_column {
		app.ui.blur();
	}
	if app.session.focus_id() != Some(pane) {
		app.session.focus(pane);
		app.render();
	}
	if leaves_column {
		stage::focus_grid(app);
	}
}

/// Whether a text field outside the panes has keyboard focus, e.g. a tab being
/// renamed or the filter of the Files pane.
///
/// # Arguments
///
/// * `app` - The window to check.
fn typing_outside_panes(app: &Tern) -> bool {
	app.ui.focused().is_some_and(|focused_node| {
		app.ui.closest(focused_node, "input,textarea").is_some()
			&& app.ui.closest(focused_node, ".tn-pane").is_none()
	})
}

#[cfg(test)]
mod tests {
	use stencil_ui::{InputEvent, Modifiers, Pointer, PointerButton};

	use super::*;
	use crate::{layout::Axis, session::Session, settings::Settings, view::palette};

	/// Opens a window with two panes side by side.
	///
	/// # Arguments
	///
	/// * `focus_follows_mouse` - The value of the setting under test.
	///
	/// # Returns
	///
	/// The window, the unfocused left pane and the focused right pane.
	fn split_window(focus_follows_mouse: bool) -> (Tern, u64, u64) {
		let settings =
			Settings { shell: String::from("/bin/sh"), focus_follows_mouse, ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		app.render();
		let left_pane = app.session.focus_id().expect("the first pane");
		app.session.split(Axis::Row);
		let right_pane = app.session.focus_id().expect("the split's pane");
		assert_ne!(left_pane, right_pane, "the split focuses its new pane");
		app.render();
		// The second frame lands well past the split's animation.
		for now in [0.0, 2000.0, 4000.0] {
			app.ui.update(now);
			app.drain_deferred();
		}
		(app, left_pane, right_pane)
	}

	/// The center of a pane in viewport px.
	fn pane_center(app: &mut Tern, pane: u64) -> Vec2 {
		let pane_root = app.stage.pane_root(pane).expect("the pane is mounted");
		app.ui.rect(pane_root).raw().center()
	}

	/// Moves the mouse to a position and runs the work the move queued.
	fn move_mouse(app: &mut Tern, position: Vec2) {
		app.ui.handle_input(InputEvent::PointerMove {
			x:       position.x,
			y:       position.y,
			pointer: Pointer::MOUSE,
			mods:    Modifiers::default(),
		});
		app.drain_deferred();
	}

	#[test]
	fn moving_the_mouse_over_a_pane_focuses_it_only_with_the_setting_on() {
		for enabled in [true, false] {
			let (mut app, left_pane, right_pane) = split_window(enabled);
			let left_center = pane_center(&mut app, left_pane);
			move_mouse(&mut app, left_center);
			let expected_pane = if enabled { left_pane } else { right_pane };
			assert_eq!(app.session.focus_id(), Some(expected_pane), "setting on: {enabled}");
		}
	}

	#[test]
	fn the_pane_under_the_mouse_takes_the_keys() {
		let (mut app, left_pane, _) = split_window(true);
		let left_center = pane_center(&mut app, left_pane);
		move_mouse(&mut app, left_center);
		let Tern { ui, stage, .. } = &mut app;
		assert!(
			stage
				.grid(ui, left_pane)
				.is_some_and(|grid| grid.focused(ui))
		);
	}

	#[test]
	fn a_resting_mouse_leaves_focus_moved_by_keyboard_alone() {
		let (mut app, left_pane, right_pane) = split_window(true);
		let left_center = pane_center(&mut app, left_pane);
		move_mouse(&mut app, left_center);
		app.session.focus(right_pane);
		app.render();
		move_mouse(&mut app, left_center);
		assert_eq!(app.session.focus_id(), Some(right_pane), "a repeated move is no move");
		move_mouse(&mut app, Vec2::new(left_center.x + 2.0, left_center.y));
		assert_eq!(app.session.focus_id(), Some(left_pane), "a real move takes the focus back");
	}

	#[test]
	fn dragging_out_of_a_pane_keeps_its_focus() {
		let (mut app, left_pane, right_pane) = split_window(true);
		let (left_center, right_center) =
			(pane_center(&mut app, left_pane), pane_center(&mut app, right_pane));
		let (button, pointer, mods) = (PointerButton::Primary, Pointer::MOUSE, Modifiers::default());
		app.ui.handle_input(InputEvent::PointerDown {
			x: right_center.x,
			y: right_center.y,
			button,
			clicks: 1,
			pointer,
			mods,
		});
		app.drain_deferred();
		move_mouse(&mut app, left_center);
		assert_eq!(app.session.focus_id(), Some(right_pane), "the drag holds the focus");
		app.ui.handle_input(InputEvent::PointerUp {
			x: left_center.x,
			y: left_center.y,
			button,
			pointer,
			mods,
		});
		app.drain_deferred();
		move_mouse(&mut app, Vec2::new(left_center.x + 2.0, left_center.y));
		assert_eq!(app.session.focus_id(), Some(left_pane), "the next move follows again");
	}

	#[test]
	fn an_open_palette_or_an_inactive_window_keeps_the_focus() {
		let (mut app, left_pane, right_pane) = split_window(true);
		let left_root = app.stage.pane_root(left_pane).expect("the pane is mounted");
		app.session.window_focused = false;
		follow(&mut app, left_root);
		assert_eq!(app.session.focus_id(), Some(right_pane), "the window is inactive");
		app.session.window_focused = true;
		palette::open(&mut app);
		follow(&mut app, left_root);
		assert_eq!(app.session.focus_id(), Some(right_pane), "the palette is open");
	}
}
