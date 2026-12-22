//! Pieces every GitHub page draws the same way: times, states, labels,
//! avatars and Markdown bodies.

use std::{borrow::Cow, convert::Infallible, path::PathBuf};

use stencil_i18n::tr;
use stencil_markdown_view::{MarkdownHandle, MarkdownView};
use stencil_ui::{Document, NodeId, RetainedComponent, Tag};
use tern_icons::Icon;

use crate::{
	github::{
		Repo,
		model::{IssueStatus, Label, Outcome, PullStatus, epoch},
	},
	view::{Tern, git::fmt, notebook::output::Images},
};

/// How long ago ISO 8601 time `iso` was, in prose (`2 hours ago`); empty
/// when it does not read.
pub(super) fn ago(iso: &str) -> String {
	epoch(iso).map_or_default(|at| stencil_time::ago(fmt::now(), at, stencil_time::Format::PROSE))
}

/// `iso` as a date and time (`Mar 4, 2026 · 14:07`), for tooltips; empty
/// when it does not read.
pub(super) fn date(iso: &str) -> String {
	epoch(iso).map_or_default(fmt::date)
}

/// How long something ran from `start` to `end` (to now while it runs):
/// `45s`, `3m 12s`, `1h 4m`; `None` before it started.
pub(super) fn took(start: Option<&str>, end: Option<&str>) -> Option<String> {
	let start = epoch(start?)?;
	let end = end.and_then(epoch).unwrap_or_else(fmt::now);
	let secs = end.saturating_sub(start).max(0);
	Some(match secs {
		0..60 => format!("{secs}s"),
		60..3600 => format!("{}m {}s", secs / 60, secs % 60),
		_ => format!("{}h {}m", secs / 3600, secs % 3600 / 60),
	})
}

/// A pull request state's glyph and tone class (`open`, `draft`,
/// `merged`, `closed`: `.gh-tone.*` in `github.css`).
pub(super) const fn pull_glyph(status: PullStatus) -> (Icon, &'static str) {
	match status {
		PullStatus::Open => (Icon::PullRequest, "open"),
		PullStatus::Draft => (Icon::PullRequestDraft, "draft"),
		PullStatus::Merged => (Icon::Merge, "merged"),
		PullStatus::Closed => (Icon::PullRequestClosed, "closed"),
	}
}

/// A pull request state's word (`Open`, `Draft`, `Merged`, `Closed`).
pub(super) fn pull_word(status: PullStatus) -> Cow<'static, str> {
	match status {
		PullStatus::Open => tr!("github.state.open"),
		PullStatus::Draft => tr!("github.state.draft"),
		PullStatus::Merged => tr!("github.state.merged"),
		PullStatus::Closed => tr!("github.state.closed"),
	}
}

/// An issue state's glyph and tone class (`open`, `done`, `skip`).
pub(super) const fn issue_glyph(status: IssueStatus) -> (Icon, &'static str) {
	match status {
		IssueStatus::Open => (Icon::Issue, "open"),
		IssueStatus::Completed => (Icon::IssueClosed, "done"),
		IssueStatus::NotPlanned => (Icon::IssueSkip, "skip"),
	}
}

/// An issue state's word (`Open`, `Closed`, `Not planned`).
pub(super) fn issue_word(status: IssueStatus) -> Cow<'static, str> {
	match status {
		IssueStatus::Open => tr!("github.state.open"),
		IssueStatus::Completed => tr!("github.state.closed"),
		IssueStatus::NotPlanned => tr!("github.state.not_planned"),
	}
}

/// An outcome's glyph and tone class (`ok`, `bad`, `run`, `off`, `ask`).
pub(super) const fn outcome_glyph(outcome: Outcome) -> (Icon, &'static str) {
	match outcome {
		Outcome::Success => (Icon::IssueClosed, "ok"),
		Outcome::Failure => (Icon::XCircle, "bad"),
		Outcome::Pending => (Icon::CircleDashed, "run"),
		Outcome::Cancelled => (Icon::CircleStop, "off"),
		Outcome::Skipped => (Icon::IssueSkip, "off"),
		Outcome::Neutral => (Icon::CircleDashed, "off"),
		Outcome::ActionRequired => (Icon::Warn, "ask"),
	}
}

/// An outcome's word (`Succeeded`, `Failed`, `In progress`, …).
pub(super) fn outcome_word(outcome: Outcome) -> Cow<'static, str> {
	match outcome {
		Outcome::Success => tr!("github.outcome.success"),
		Outcome::Failure => tr!("github.outcome.failure"),
		Outcome::Pending => tr!("github.outcome.pending"),
		Outcome::Cancelled => tr!("github.outcome.cancelled"),
		Outcome::Skipped => tr!("github.outcome.skipped"),
		Outcome::Neutral => tr!("github.outcome.neutral"),
		Outcome::ActionRequired => tr!("github.outcome.action_required"),
	}
}

/// A label's color as CSS (`#d73a4a`) for its chip's `--tc`; `None` when
/// GitHub's color is not six hex digits.
pub(super) fn label_color(label: &Label) -> Option<String> {
	let hex = label.color.trim_start_matches('#');
	(hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then(|| format!("#{hex}"))
}

/// The address a login's avatar resolves through (`login@users.noreply…`:
/// the git block's avatar cache fetches GitHub's picture for it).
pub(super) fn avatar_email(login: &str) -> String {
	format!("{login}@users.noreply.github.com")
}

/// Asks the avatar cache for `login`'s picture, and the props of a disc
/// showing it with `class` (`gh-av` sizes it; add `sm` or `lg`). Only
/// answers from GitHub itself fetch pictures: a fixture's people are
/// nobody's, and their discs keep their initials.
pub(super) fn avatar(
	app: &Tern,
	login: &str,
	class: &str,
) -> crate::view::git::avatar::AuthorAvatar {
	let email = avatar_email(login);
	if *app.github.source() == crate::github::Source::Gh {
		app.git.avatars.request(&app.session.repos, &email);
	}
	crate::view::git::avatar::AuthorAvatar::default()
		.name(login)
		.email(email)
		.class(format!("gh-av {class}"))
		.images(app.git.avatars.images())
}

/// `hunks` of the file at `path` as a Markdown diff fence, drawn in the
/// file's language; its backticks outnumber any run in the diff, so no line
/// of it closes the fence.
pub(super) fn diff_fence(path: &str, hunks: &str) -> String {
	let mut longest = 0;
	let mut run = 0;
	for b in hunks.bytes() {
		run = if b == b'`' { run + 1 } else { 0 };
		longest = longest.max(run);
	}
	let ticks = "`".repeat((longest + 1).max(3));
	let end = if hunks.ends_with('\n') { "" } else { "\n" };
	format!("{ticks}diff\n+++ b/{path}\n{hunks}{end}{ticks}\n")
}

/// What a [`Prose`] draws: a Markdown body of repository `repo`, for
/// GitHub block `block`.
#[derive(Clone)]
pub(super) struct ProseProps<'a> {
	/// The Markdown.
	pub source: &'a str,
	/// The repository its `#123` references name.
	pub repo:   &'a Repo,
	/// The block, for its pictures.
	pub block:  u64,
	/// The window's picture cache.
	pub images: &'a Images,
}

/// A Markdown body (a description, a comment, a review): GitHub's
/// Markdown drawn natively, its pictures through the window's cache, its
/// `#123`, `owner/repo#123` and `@login` references linked as GitHub links
/// them. Links open through the block ([`super::links`]).
pub(super) struct Prose;

/// A mounted [`Prose`]: its Markdown and the picture revision it showed.
pub(super) struct ProseState {
	handle: MarkdownHandle,
	images: u64,
}

impl RetainedComponent for Prose {
	type Action = Infallible;
	type Props<'a> = ProseProps<'a>;
	type State = ProseState;

	fn mount(doc: &mut Document, parent: NodeId, props: ProseProps<'_>) -> (NodeId, ProseState) {
		let repo = props.repo.clone();
		let view = crate::view::lightbox::hooked(
			MarkdownView::default()
				.source(props.source)
				.on_prose(move |doc, el, text| autolink(doc, el, text, &repo)),
		);
		let handle = props
			.images
			.wire(view, props.block, PathBuf::new(), None)
			.mount(doc, parent);
		doc.add_class(handle.root, "gh-prose");
		let root = handle.root;
		(root, ProseState { handle, images: props.images.revision() })
	}

	fn patch(doc: &mut Document, _: NodeId, state: &mut ProseState, props: ProseProps<'_>) {
		if state.handle.source() != props.source {
			state.handle.set_source(doc, props.source);
		}
		let revision = props.images.revision();
		if state.images != revision {
			state.images = revision;
			state.handle.refresh_images(doc);
		}
	}
}

/// Appends prose `text` to `el`, its references to GitHub as links:
/// `#123` (in `repo`), `owner/name#123` and `@login`.
fn autolink(doc: &mut Document, el: NodeId, text: &str, repo: &Repo) {
	let mut plain = 0;
	for (start, end, href) in references(text, repo) {
		if start > plain {
			doc.append_text(el, &text[plain..start]);
		}
		let link = doc.create(Tag::A);
		doc.set_attr(link, "href", href);
		doc.add_class(link, "gh-ref");
		doc.append(el, link);
		doc.append_text(link, &text[start..end]);
		plain = end;
	}
	if plain < text.len() {
		doc.append_text(el, &text[plain..]);
	}
}

/// The GitHub references in `text`: each one's byte range and address.
fn references(text: &str, repo: &Repo) -> Vec<(usize, usize, String)> {
	let bytes = text.as_bytes();
	let mut out = Vec::new();
	let mut i = 0;
	while i < bytes.len() {
		let starts_word = i == 0 || !slug_byte(bytes[i - 1]);
		match bytes[i] {
			b'#' if starts_word || slug_before(text, i).is_some() => {
				let digits = bytes[i + 1..]
					.iter()
					.take_while(|b| b.is_ascii_digit())
					.count();
				let end = i + 1 + digits;
				if digits > 0
					&& bytes
						.get(end)
						.is_none_or(|&b| !slug_byte(b) || b == b'.' || b == b'/')
				{
					let (start, slug) = match slug_before(text, i) {
						Some(start) => (start, text[start..i].to_owned()),
						None => (i, repo.to_string()),
					};
					out.push((
						start,
						end,
						format!("https://github.com/{slug}/issues/{}", &text[i + 1..end]),
					));
					i = end;
					continue;
				}
			},
			b'@' if starts_word => {
				let len = bytes[i + 1..]
					.iter()
					.take_while(|&&b| b.is_ascii_alphanumeric() || b == b'-')
					.count();
				let end = i + 1 + len;
				if len > 0
					&& bytes[i + 1] != b'-'
					&& bytes.get(end).is_none_or(|&b| b != b'@' && b != b'.')
				{
					out.push((i, end, format!("https://github.com/{}", &text[i + 1..end])));
					i = end;
					continue;
				}
			},
			_ => {},
		}
		i += 1;
	}
	out
}

/// Whether byte `b` can be part of an `owner/name` slug. Never true for a
/// byte of a multi-byte character, so the byte after one that is not is
/// always a char boundary.
const fn slug_byte(b: u8) -> bool {
	b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/')
}

/// Where an `owner/name` written right before byte `hash` starts, when one
/// is.
fn slug_before(text: &str, hash: usize) -> Option<usize> {
	let head = &text[..hash];
	let start = head
		.bytes()
		.rposition(|b| !slug_byte(b))
		.map_or(0, |at| at + 1);
	let slug = &head[start..];
	Repo::parse(slug)
		.filter(|r| r.to_string() == slug)
		.map(|_| start)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn references_link_as_github_links_them() {
		let repo = Repo::new("stencil-hq", "tern");
		let found = references("Closes #78, see ada/fork#3 and @octo-cat; not a#1 or me@x.io", &repo);
		let found: Vec<(&str, &str)> = found
			.iter()
			.map(|(s, e, href)| {
				(&"Closes #78, see ada/fork#3 and @octo-cat; not a#1 or me@x.io"[*s..*e], href.as_str())
			})
			.collect();
		assert_eq!(found, [
			("#78", "https://github.com/stencil-hq/tern/issues/78"),
			("ada/fork#3", "https://github.com/ada/fork/issues/3"),
			("@octo-cat", "https://github.com/octo-cat"),
		]);
	}

	#[test]
	fn references_after_multibyte_text_link_without_splitting_it() {
		let repo = Repo::new("stencil-hq", "tern");
		let text = format!("{}：#12，见 ada/fork#3、修复：x#1", "中".repeat(42));
		let found: Vec<(&str, String)> = references(&text, &repo)
			.into_iter()
			.map(|(s, e, href)| (&text[s..e], href))
			.collect();
		assert_eq!(found, [
			("#12", "https://github.com/stencil-hq/tern/issues/12".to_owned()),
			("ada/fork#3", "https://github.com/ada/fork/issues/3".to_owned()),
		]);
	}

	#[test]
	fn durations_read_as_github_writes_them() {
		assert_eq!(
			took(Some("2026-01-01T00:00:00Z"), Some("2026-01-01T00:00:45Z")).as_deref(),
			Some("45s")
		);
		assert_eq!(
			took(Some("2026-01-01T00:00:00Z"), Some("2026-01-01T00:03:12Z")).as_deref(),
			Some("3m 12s")
		);
		assert_eq!(
			took(Some("2026-01-01T00:00:00Z"), Some("2026-01-01T01:04:00Z")).as_deref(),
			Some("1h 4m")
		);
		assert_eq!(took(None, Some("2026-01-01T01:04:00Z")), None);
	}
}
