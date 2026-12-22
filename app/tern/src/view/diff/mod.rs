//! Diffs as rows, shared by every surface that shows one: the git block's
//! ([`crate::view::git::diff`]) and a pull request's Files changed tab
//! ([`crate::view::github`]).
//!
//! - [`rows`]: one file's diff as visual rows, and how each is painted (styled
//!   by [`SHEET`]).
//! - [`model`]: which line every visual row shows, and the unchanged lines
//!   outside the hunks.
//!
//! How diffs show (side by side, wrapped) is one setting for all of them,
//! read and changed here.

pub mod model;
pub mod rows;

use stencil_ui::{Sheet, sheet};

use super::Tern;

/// The rows' look, on `.gb-surface` and `.ghf-rows`.
pub const SHEET: Sheet = sheet!("../../../styles/diff-rows.css");

/// Whether diffs wrap long lines: on the phone its own setting (on by
/// default), else the desktop's.
pub const fn wraps(app: &Tern) -> bool {
	let git = &app.session.settings.git;
	if crate::view::phone::on(app) {
		git.phone_diff_wrap
	} else {
		git.diff_wrap
	}
}

/// Whether diffs show side by side: on the phone its own setting (off by
/// default), else the desktop's.
pub const fn splits(app: &Tern) -> bool {
	let git = &app.session.settings.git;
	if crate::view::phone::on(app) {
		git.phone_diff_split
	} else {
		git.diff_split
	}
}

/// Shows diffs side by side (`split`) or unified, everywhere they show
/// (persisted).
pub fn set_split(app: &mut Tern, split: bool) {
	let phone = crate::view::phone::on(app);
	let git = &mut app.session.settings.git;
	let on = if phone {
		&mut git.phone_diff_split
	} else {
		&mut git.diff_split
	};
	if *on != split {
		*on = split;
		app.session.save_settings();
		app.render();
	}
}

/// Wraps long lines of diffs or not, everywhere they show (persisted).
pub fn toggle_wrap(app: &mut Tern) {
	let phone = crate::view::phone::on(app);
	let settings = &mut app.session.settings.git;
	let on = if phone {
		&mut settings.phone_diff_wrap
	} else {
		&mut settings.diff_wrap
	};
	*on = !*on;
	app.session.save_settings();
	app.render();
}
