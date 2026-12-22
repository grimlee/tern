//! Rendering of patch metadata shared by git views.

use stencil_diff::patch::{Diffstat, HunkHeader};

/// Whether zero-valued diffstat sides are displayed.
#[derive(Clone, Copy)]
pub(super) enum Zeros {
	/// Display both sides.
	Show,
	/// Omit sides whose count is zero.
	Omit,
}

/// Returns the added and removed diffstat strings (`"+N"`, `"-N"`), omitting
/// zeros when `zeros == Zeros::Omit`.
pub(super) fn diffstat_parts(stat: Diffstat, zeros: Zeros) -> (Option<String>, Option<String>) {
	let text = stat.to_string();
	let Some((added, removed)) = text.split_once(' ') else {
		return (None, None);
	};
	let add = (stat.added != 0 || matches!(zeros, Zeros::Show)).then(|| added.to_owned());
	let del = (stat.removed != 0 || matches!(zeros, Zeros::Show)).then(|| removed.to_owned());
	(add, del)
}

/// Splits a parsed header into its formatted ranges and section.
pub(in crate::view) fn hunk_header(header: &str) -> (String, &str) {
	let Some(mut parsed) = HunkHeader::parse(header) else {
		return (header.to_owned(), "");
	};
	let section = parsed.section.unwrap_or("");
	parsed.section = None;
	(parsed.to_string(), section)
}
