//! The built-in agents' own release notes: which version is installed
//! ([`installed`]), and what its project published for it and the releases
//! before it ([`notes`]), grouped for a "What's New" card.
//!
//! A project publishes them as a `CHANGELOG.md` or as GitHub releases
//! ([`Source`]). What was downloaded is kept under `cache/news/` and read
//! again until a version newer than all in it is installed. The text is
//! remote and untrusted: it is only cut into Markdown pieces here, never
//! interpreted.

use std::{
	borrow::Cow,
	fmt::Write as _,
	fs,
	path::Path,
	process::Command,
	sync::{Arc, LazyLock},
	time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
pub use stencil_deps::semver::Version;

use crate::{
	Dirs,
	catalog::{Agent, Launch},
	registry,
};

/// How many releases [`notes`] covers when no earlier version is given: the
/// installed one and the four before it.
pub const RECENT: usize = 5;

/// The group of a flat list's items that start with none of [`KINDS`].
pub const OTHER: &str = "Other";

/// The words a flat list's items are grouped by.
const KINDS: [&str; 6] = ["Added", "Changed", "Improved", "Removed", "Deprecated", "Fixed"];

/// The largest download read.
const LIMIT: u64 = 8 * 1024 * 1024;

/// Releases per GitHub page. One of Codex's lists hundreds of assets, some
/// 330 KB of JSON, so larger pages pass [`LIMIT`] or time out at GitHub.
const PAGE: usize = 10;

/// The most GitHub pages read (100 releases).
const PAGES: usize = 10;

/// How long `--version` may take.
const VERSION_WAIT: Duration = Duration::from_secs(10);

/// The most `--version` may print.
const VERSION_LIMIT: usize = 64 * 1024;

/// Where a project publishes its release notes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
	/// A `CHANGELOG.md` with a `## <version>` section per release, at this
	/// URL.
	Changelog(&'static str),
	/// GitHub releases.
	Releases {
		/// The repository (`owner/name`).
		repo:   &'static str,
		/// What its release tags put before the version (`rust-v`).
		prefix: &'static str,
	},
}

/// Reads a URL's body; the error says why it couldn't.
pub type Fetch = Arc<dyn Fn(&str) -> Result<Vec<u8>, String> + Send + Sync>;

/// A [`Fetch`] over HTTP, without credentials, of at most 8 MiB a body.
pub fn http(user_agent: String) -> Fetch {
	let agent = LazyLock::new(move || registry::http_agent(&user_agent));
	Arc::new(move |url| registry::get(&agent, url, LIMIT))
}

/// The notes of some releases, merged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notes {
	/// The newest release among them.
	pub version:  Version,
	/// How many releases they cover.
	pub releases: usize,
	/// Their list items by kind; empty when no release has any.
	pub groups:   Vec<Group>,
	/// The notes as written (Markdown), when they have no list items.
	pub text:     String,
}

/// The items of one kind (`Added`, `Bug Fixes`), newest release first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
	/// The source's heading, else the items' leading word or [`OTHER`].
	pub name:  String,
	/// Markdown list items (`- …`, with the lines that belong to them).
	pub items: Vec<String>,
}

/// `text` as a version, its build metadata dropped (it doesn't order
/// releases).
pub fn version(text: &str) -> Option<Version> {
	let mut version = Version::parse(text)?;
	version.build.clear();
	Some(version)
}

/// The first version among the words of a CLI's `--version` output
/// (`codex-cli 0.179.0`).
fn version_in(output: &str) -> Option<Version> {
	output
		.split_whitespace()
		.find_map(|word| version(word.trim_matches(|c: char| !c.is_ascii_alphanumeric())))
}

/// The installed version of `agent` itself, not of its adapter: what a
/// native agent `reported` in `initialize`, else what its CLI prints for
/// `--version`. Blocks for up to 10 s.
pub fn installed(agent: &Agent, reported: &str) -> Option<Version> {
	// An adapter reports its own version.
	let reported = match agent.launch {
		Launch::Npm { .. } => None,
		Launch::Native { .. } | Launch::Command { .. } => version(reported),
	};
	reported.or_else(|| cli_version(agent.cli_path.as_deref()?, VERSION_WAIT))
}

/// The version `cli --version` prints within `wait`.
fn cli_version(cli: &Path, wait: Duration) -> Option<Version> {
	let mut command = Command::new(cli);
	command.arg("--version").env_remove("OSC7577_TOKEN");
	stencil_os::console::windowless(&mut command);
	match stencil_os::bounded::output(command, None, Instant::now() + wait, VERSION_LIMIT) {
		Ok(out) => version_in(&String::from_utf8_lossy(&out)),
		Err(error) => {
			tracing::debug!(cli = %cli.display(), ?error, "no version from the agent's CLI");
			None
		},
	}
}

/// The notes agent `id`'s `source` has for the releases above `seen` up to
/// `current`, or without `seen` for `current` and the releases before it
/// ([`RECENT`] in all); `None` when there are none.
///
/// Prereleases count only when `current` is one. A `current` its project
/// hasn't listed yet is left out: [`Notes::version`] is then an older one.
/// Downloads through `fetch` unless the cache reaches up to `current`; of
/// GitHub releases, then only the pages the range lacks. An error says why
/// that failed.
pub fn notes(
	id: &str,
	source: Source,
	dirs: &Dirs,
	current: &Version,
	seen: Option<&Version>,
	fetch: &Fetch,
) -> Result<Option<Notes>, String> {
	let path = dirs.cache.join("news").join(match source {
		Source::Changelog(_) => format!("{id}.md"),
		Source::Releases { .. } => format!("{id}.json"),
	});
	let mut known = Vec::new();
	if let Ok(cached) = fs::read(&path)
		&& let Ok(releases) = parse(source, &cached)
		// A newer one listed without `current` means its project skipped it.
		&& releases
			.iter()
			.any(|release| release.counts(current) && release.version >= *current)
	{
		if matches!(source, Source::Changelog(_)) || covers(&releases, current, seen) {
			return Ok(merge(&pick(&releases, current, seen)));
		}
		drop(releases);
		known = cached;
	}
	let bytes = match source {
		Source::Changelog(url) => fetch(url)?,
		Source::Releases { repo, .. } => pages(source, repo, current, seen, known, fetch)?,
	};
	let releases = parse(source, &bytes)?;
	if releases.is_empty() {
		return Err("no releases in the release notes".to_owned());
	}
	if let Err(error) = registry::write_atomic(&path, &bytes) {
		tracing::warn!(path = %path.display(), %error, "cannot cache the release notes");
	}
	Ok(merge(&pick(&releases, current, seen)))
}

/// What is read, and cached, of a GitHub release.
#[derive(Serialize, Deserialize)]
struct Published {
	tag_name:   String,
	#[serde(default)]
	draft:      bool,
	#[serde(default)]
	prerelease: bool,
	#[serde(default)]
	body:       Option<String>,
}

/// `repo`'s newest releases as JSON: those `known` (what this returned
/// before, or empty), then page after page until they cover what [`notes`]
/// was asked for ([`covers`]), at most [`PAGES`] in all.
fn pages(
	source: Source,
	repo: &str,
	current: &Version,
	seen: Option<&Version>,
	known: Vec<u8>,
	fetch: &Fetch,
) -> Result<Vec<u8>, String> {
	let mut all: Vec<Published> = if known.is_empty() {
		Vec::new()
	} else {
		serde_json::from_slice(&known).map_err(|e| e.to_string())?
	};
	let mut bytes = known;
	// Releases published since only push the known ones onto later pages, so
	// reading on repeats some and skips none.
	let read = all.len() / PAGE;
	all.truncate(read * PAGE);
	for page in read + 1..=PAGES {
		let url = format!("https://api.github.com/repos/{repo}/releases?per_page={PAGE}&page={page}");
		let mut list: Vec<Published> =
			serde_json::from_slice(&fetch(&url)?).map_err(|e| e.to_string())?;
		let last = list.len() < PAGE;
		all.append(&mut list);
		bytes = serde_json::to_vec(&all).map_err(|e| e.to_string())?;
		if last || covers(&parse(source, &bytes)?, current, seen) {
			break;
		}
	}
	Ok(bytes)
}

/// Whether `releases`, the newest ones, reach down to `seen` or hold every
/// patch release above it, or without it hold [`RECENT`] up to `current`.
fn covers(releases: &[Release<'_>], current: &Version, seen: Option<&Version>) -> bool {
	let Some(seen) = seen else {
		return pick(releases, current, None).len() == RECENT;
	};
	releases
		.iter()
		.any(|release| release.counts(current) && release.version <= *seen)
		|| patches(releases, current, seen)
}

/// Whether `current` is a later patch of `seen`'s minor version and
/// `releases` hold it and every patch between them.
fn patches(releases: &[Release<'_>], current: &Version, seen: &Version) -> bool {
	!current.is_pre()
		&& !seen.is_pre()
		&& (seen.major, seen.minor) == (current.major, current.minor)
		&& seen.patch < current.patch
		&& (seen.patch + 1..=current.patch).all(|patch| {
			releases.iter().any(|release| {
				let Version { major, minor, patch: listed, .. } = release.version;
				release.counts(current)
					&& (major, minor, listed) == (current.major, current.minor, patch)
			})
		})
}

/// One release as its source describes it.
#[derive(Debug)]
struct Release<'a> {
	version: Version,
	/// A prerelease or a draft.
	pre:     bool,
	/// Its notes, trimmed.
	body:    Cow<'a, str>,
}

impl Release<'_> {
	/// Whether it is one someone on `current` would have: a prerelease only
	/// counts for another.
	const fn counts(&self, current: &Version) -> bool {
		!self.pre || current.is_pre()
	}
}

/// The releases in `bytes`, as `source` publishes them.
fn parse(source: Source, bytes: &[u8]) -> Result<Vec<Release<'_>>, String> {
	match source {
		Source::Changelog(_) => Ok(match String::from_utf8_lossy(bytes) {
			Cow::Borrowed(text) => sections(text),
			Cow::Owned(text) => sections(&text)
				.into_iter()
				.map(|release| Release {
					body:    Cow::Owned(release.body.into_owned()),
					version: release.version,
					pre:     release.pre,
				})
				.collect(),
		}),
		Source::Releases { prefix, .. } => {
			let list: Vec<Published> = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
			Ok(list
				.into_iter()
				.filter_map(|release| {
					let version = version(release.tag_name.strip_prefix(prefix)?)?;
					Some(Release {
						pre: release.prerelease || release.draft || version.is_pre(),
						version,
						body: Cow::Owned(release.body.unwrap_or_default().trim().to_owned()),
					})
				})
				.collect())
		},
	}
}

/// The `## <version>` sections of a changelog; those of other headings
/// (`## Unreleased`) are left out.
fn sections(text: &str) -> Vec<Release<'_>> {
	let mut releases = Vec::new();
	let mut open: Option<(Version, usize)> = None;
	let mut close = |open: Option<(Version, usize)>, end: usize| {
		if let Some((version, start)) = open {
			let body = Cow::Borrowed(text[start..end].trim());
			releases.push(Release { pre: version.is_pre(), version, body });
		}
	};
	let mut at = 0;
	for line in text.split_inclusive('\n') {
		let start = at;
		at += line.len();
		if let Some(title) = line.trim_start().strip_prefix("## ")
			&& indent(line) < 4
		{
			close(open.take(), start);
			open = titled(title).map(|version| (version, at));
		}
	}
	close(open, text.len());
	releases
}

/// The version a release's heading starts with: `1.2.3`,
/// `[1.2.3] - 2026-01-02`, `[1.2.3](url) (2026-01-02)`.
fn titled(title: &str) -> Option<Version> {
	let title = title.trim_start().trim_start_matches('[');
	let end = title
		.find(|c: char| c.is_whitespace() || matches!(c, ']' | '(' | ':'))
		.unwrap_or(title.len());
	version(&title[..end])
}

/// The releases with notes above `seen` up to `current`, newest first;
/// without `seen`, the newest [`RECENT`] up to `current`.
fn pick<'r, 'a>(
	releases: &'r [Release<'a>],
	current: &Version,
	seen: Option<&Version>,
) -> Vec<&'r Release<'a>> {
	let mut picked: Vec<_> = releases
		.iter()
		.filter(|release| {
			release.counts(current)
				&& release.version <= *current
				&& seen.is_none_or(|seen| release.version > *seen)
				&& !release.body.is_empty()
		})
		.collect();
	picked.sort_by(|a, b| b.version.cmp(&a.version));
	picked.dedup_by(|a, b| a.version == b.version);
	if seen.is_none() {
		picked.truncate(RECENT);
	}
	picked
}

/// The notes of `releases` (newest first) as one.
fn merge(releases: &[&Release<'_>]) -> Option<Notes> {
	let newest = releases.first()?;
	let mut groups: Vec<Group> = Vec::new();
	let mut add = |heading: &str, item: String| {
		let name = if heading.is_empty() {
			kind(&item)
		} else {
			heading
		};
		match groups
			.iter_mut()
			.find(|group| group.name.eq_ignore_ascii_case(name))
		{
			Some(group) => group.items.push(item),
			None => groups.push(Group { name: name.to_owned(), items: vec![item] }),
		}
	};
	let parts: Vec<Vec<Part<'_>>> = releases
		.iter()
		.map(|release| parts(&release.body))
		.collect();
	let listed = |parts: &[Part<'_>]| parts.iter().any(|part| !part.items.is_empty());
	let mut text = String::new();
	if parts.iter().any(|parts| listed(parts)) {
		for parts in parts {
			// Beside lists, a release of prose alone lists its paragraphs.
			let prose = !listed(&parts);
			for part in parts {
				for item in part.items {
					add(part.heading, item);
				}
				if prose {
					for paragraph in part.prose {
						add(part.heading, format!("- {}", paragraph.replace('\n', "\n  ")));
					}
				}
			}
		}
	} else {
		for release in releases {
			if releases.len() > 1 {
				let _ = write!(text, "**v{}**\n\n", release.version);
			}
			text.push_str(&release.body);
			text.push_str("\n\n");
		}
		text.truncate(text.trim_end().len());
	}
	// Codex ends its notes with every merged pull request.
	if groups.len() > 1 {
		groups.retain(|group| !group.name.eq_ignore_ascii_case("changelog"));
	}
	groups.sort_by_key(|group| rank(&group.name));
	Some(Notes { version: newest.version.clone(), releases: releases.len(), groups, text })
}

/// Where a group goes: what may break first, fixes last.
fn rank(name: &str) -> u8 {
	match name.to_ascii_lowercase().as_str() {
		"breaking changes" => 0,
		"added" | "new features" => 1,
		"changed" => 2,
		"improved" => 3,
		"fixed" | "bug fixes" => 5,
		_ => 4,
	}
}

/// The group of a flat list's `item`: its leading word when that is one of
/// [`KINDS`].
fn kind(item: &str) -> &'static str {
	let text = item.trim_start_matches(|c: char| !c.is_alphanumeric());
	let end = text
		.find(|c: char| !c.is_alphanumeric())
		.unwrap_or(text.len());
	KINDS
		.into_iter()
		.find(|kind| kind.eq_ignore_ascii_case(&text[..end]))
		.unwrap_or(OTHER)
}

/// What stands under one heading of a release's notes.
#[derive(Default)]
struct Part<'a> {
	/// The heading; empty before the first.
	heading: &'a str,
	/// Its top-level list items.
	items:   Vec<String>,
	/// Its paragraphs outside lists.
	prose:   Vec<String>,
}

/// `body` cut at its headings: `#` to `###`, or in notes without those a
/// line of bold text alone. Deeper ones stay out of the way of the items
/// under them.
fn parts(body: &str) -> Vec<Part<'_>> {
	/// What an unindented line without a blank one before it continues.
	#[derive(PartialEq)]
	enum Open {
		Nothing,
		/// An item whose marker has this indent.
		Item(usize),
		Prose,
	}
	let hashed = body
		.lines()
		.any(|line| matches!(heading(line.trim()), Some((1..=3, _))));
	let mut parts = vec![Part::default()];
	let mut open = Open::Nothing;
	let mut blank = false;
	for line in body.lines() {
		let text = line.trim();
		if text.is_empty() {
			blank = true;
			continue;
		}
		let gap = std::mem::take(&mut blank);
		let part = parts.last_mut().expect("starts with one");
		if let Open::Item(at) = open
			&& indent(line) >= at + 2
			&& let Some(item) = part.items.last_mut()
		{
			item.push_str(if gap { "\n\n" } else { "\n" });
			item.push_str(line.trim_end());
		} else if let Some((level, name)) = heading(text) {
			open = Open::Nothing;
			if level <= 3 || (level == BOLD && !hashed) {
				parts.push(Part { heading: name, ..Part::default() });
			}
		} else if let Some(item) = bullet(text) {
			open = Open::Item(indent(line));
			part.items.push(format!("- {item}"));
		} else if matches!(open, Open::Item(_))
			&& !gap
			&& let Some(item) = part.items.last_mut()
		{
			item.push_str("\n  ");
			item.push_str(text);
		} else if open == Open::Prose
			&& !gap
			&& let Some(paragraph) = part.prose.last_mut()
		{
			paragraph.push('\n');
			paragraph.push_str(text);
		} else {
			open = Open::Prose;
			part.prose.push(text.to_owned());
		}
	}
	parts
}

/// The level [`heading`] gives a line of bold text.
const BOLD: usize = 7;

/// The level and text of a heading: `### Added`, or `**Added**` alone on its
/// line ([`BOLD`]).
fn heading(line: &str) -> Option<(usize, &str)> {
	let name = line.trim_start_matches('#');
	let level = line.len() - name.len();
	let (level, name) = if level == 0 {
		let name = line.strip_prefix("**")?.strip_suffix("**")?;
		(!name.contains("**")).then_some((BOLD, name))?
	} else {
		(level <= 6 && name.starts_with([' ', '\t']))
			.then_some((level, name.trim_end_matches('#')))?
	};
	let name = name.trim().trim_end_matches(':');
	(!name.is_empty()).then_some((level, name))
}

/// The text of the bullet item `line` starts.
fn bullet(line: &str) -> Option<&str> {
	let text = line.strip_prefix(['-', '*', '+'])?;
	text.starts_with([' ', '\t']).then(|| text.trim_start())
}

/// The columns before `line`'s text, a tab counting four.
fn indent(line: &str) -> usize {
	line
		.bytes()
		.map_while(|b| match b {
			b' ' => Some(1),
			b'\t' => Some(4),
			_ => None,
		})
		.sum()
}

#[cfg(test)]
mod tests {
	use std::sync::atomic::{AtomicUsize, Ordering};

	use super::*;
	use crate::catalog::BUILTINS;

	const CLAUDE: &str = "# Changelog\n\n## 2.1.355\n\n- Bug fixes and reliability \
	                      improvements\n\n## 2.1.354\n\n- Fixed a crash\n- Added `/fast`\n  with a \
	                      second line\n- Improved startup\n- Fixed a hang\n\n## 2.1.353\n\n- \
	                      Changed the default\n";
	const AGY: &str = "# Antigravity CLI Changelog\n<!-- lint -->\n\nThe terminal-first \
	                   surface.\n\n## 1.6.2\n\n- Removed the old flag.\n- Fixed the \
	                   hint.\n\n\u{20}## 1.6.1\n\n- Deprecated `--foo`.\n";
	const VIBE: &str = "# Changelog\n\nAll notable changes.\n\n## [Unreleased]\n\n### Added\n\n- \
	                    Soon\n\n## [3.2.7] - 2026-12-18\n\n### Added\n\n- One\n  - \
	                    nested\n\n\u{20}### Fixed\n\n- Two\n\n## \
	                    [3.2.6](https://example.com/v3.2.6) (2026-12-17)\n\n### Fixed\n\n- \
	                    Three\n\n### Added\n\n- Four\n";
	const CODEX: &str = r###"[
		{"tag_name": "rust-v0.180.0-alpha.1", "prerelease": true, "draft": false, "body": "Release 0.180.0-alpha.1", "assets": [{}]},
		{"tag_name": "rust-v0.179.0", "prerelease": false, "draft": false, "body": "## New Features\r\n\r\n- Sidebar (#1)\r\n\r\n## Bug Fixes\r\n\r\n- Approval (#2)\r\n\r\n## Chores\r\n\r\n- Ripgrep\r\n\r\n## Changelog\r\n\r\nFull Changelog: https://example.com\r\n\r\n- #1 Sidebar @me\r\n"},
		{"tag_name": "rust-v0.178.1", "prerelease": false, "draft": false, "body": "\n\n## Changelog\n\nFull Changelog: https://example.com/patch\n"},
		{"tag_name": "other-v9.9.9", "prerelease": false, "draft": false, "body": "- Not Codex"},
		{"tag_name": "rust-v0.178.0", "prerelease": false, "draft": false, "body": "## New Features\n\n- Goal"}
	]"###;
	const COPILOT: &str = r#"[
		{"tag_name": "v1.0.130-1", "prerelease": true, "draft": false, "body": "**Added**\n- Opus\n\n**Fixed**\n- Tokens"},
		{"tag_name": "v1.0.130", "prerelease": false, "draft": true, "body": "- Draft"},
		{"tag_name": "v1.0.129", "prerelease": false, "draft": false, "body": "2026-12-18\n\n- Save folder access\n- Fixed a leak"},
		{"tag_name": "v1.0.128", "prerelease": false, "draft": false, "body": null}
	]"#;

	fn source(id: &str) -> Source {
		BUILTINS.iter().find(|b| b.id == id).expect("built in").news
	}

	fn v(text: &str) -> Version {
		version(text).expect("a version")
	}

	/// The notes `text` holds for agent `id` above `seen` up to `current`.
	fn read(id: &str, text: &str, current: &str, seen: Option<&str>) -> Option<Notes> {
		let releases = parse(source(id), text.as_bytes()).expect("release notes");
		merge(&pick(&releases, &v(current), seen.map(v).as_ref()))
	}

	/// Each group's name and items.
	fn groups(notes: &Notes) -> Vec<(&str, Vec<&str>)> {
		notes
			.groups
			.iter()
			.map(|g| (g.name.as_str(), g.items.iter().map(String::as_str).collect()))
			.collect()
	}

	#[test]
	fn flat_lists_group_by_their_leading_word() {
		let notes = read("claude", CLAUDE, "2.1.355", Some("2.1.352")).unwrap();
		assert_eq!((notes.version.to_string().as_str(), notes.releases), ("2.1.355", 3));
		assert_eq!(groups(&notes), [
			("Added", vec!["- Added `/fast`\n  with a second line"]),
			("Changed", vec!["- Changed the default"]),
			("Improved", vec!["- Improved startup"]),
			("Other", vec!["- Bug fixes and reliability improvements"]),
			("Fixed", vec!["- Fixed a crash", "- Fixed a hang"]),
		]);
		let notes = read("agy", AGY, "1.6.2", Some("1.6.0")).unwrap();
		assert_eq!(groups(&notes), [
			("Removed", vec!["- Removed the old flag."]),
			("Deprecated", vec!["- Deprecated `--foo`."]),
			("Fixed", vec!["- Fixed the hint."]),
		]);
	}

	#[test]
	fn headings_group_and_merge_across_releases() {
		let notes = read("vibe", VIBE, "3.2.7", Some("3.2.5")).unwrap();
		assert_eq!(notes.releases, 2);
		assert_eq!(groups(&notes), [
			("Added", vec!["- One\n  - nested", "- Four"]),
			("Fixed", vec!["- Two", "- Three"]),
		]);
	}

	#[test]
	fn github_releases_read_their_bodies() {
		let notes = read("codex", CODEX, "0.179.0", Some("0.177.0")).unwrap();
		assert_eq!(notes.releases, 3);
		assert_eq!(groups(&notes), [
			("New Features", vec!["- Sidebar (#1)", "- Goal"]),
			("Chores", vec!["- Ripgrep"]),
			("Bug Fixes", vec!["- Approval (#2)"]),
		]);
		let notes = read("copilot", COPILOT, "1.0.129", None).unwrap();
		assert_eq!(notes.releases, 1);
		assert_eq!(groups(&notes), [
			("Other", vec!["- Save folder access"]),
			("Fixed", vec!["- Fixed a leak"]),
		]);
	}

	#[test]
	fn notes_without_lists_stay_as_written() {
		let notes = read("codex", CODEX, "0.178.1", Some("0.178.0")).unwrap();
		assert!(notes.groups.is_empty());
		assert_eq!(notes.text, "## Changelog\n\nFull Changelog: https://example.com/patch");
	}

	#[test]
	fn prereleases_show_only_to_a_prerelease() {
		assert!(read("codex", CODEX, "0.180.0", Some("0.179.0")).is_none());
		let notes = read("copilot", COPILOT, "1.0.130-1", Some("1.0.129")).unwrap();
		assert_eq!(notes.version, v("1.0.130-1"));
		assert_eq!(groups(&notes), [("Added", vec!["- Opus"]), ("Fixed", vec!["- Tokens"])]);
	}

	#[test]
	fn a_range_ends_at_the_installed_version() {
		let notes = read("claude", CLAUDE, "2.1.354", Some("2.1.353")).unwrap();
		assert_eq!((notes.version, notes.releases), (v("2.1.354"), 1));
		assert!(read("claude", CLAUDE, "2.1.354", Some("2.1.354")).is_none());
		assert!(read("claude", CLAUDE, "2.1.353", Some("2.1.355")).is_none());
	}

	#[test]
	fn versions_are_found_in_version_output() {
		assert_eq!(version_in("2.1.201 (Claude Code)\n"), Some(v("2.1.201")));
		assert_eq!(version_in("codex-cli 0.179.0\n"), Some(v("0.179.0")));
		assert_eq!(version_in("CLI (v1.0.130-2), node 22.1.0"), Some(v("1.0.130-2")));
		assert_eq!(version_in("usage: agent 1.2 [options]"), None);
	}

	#[cfg(unix)]
	#[test]
	fn a_cli_is_asked_for_its_version_and_not_waited_for_forever() {
		use std::os::unix::fs::PermissionsExt as _;
		let dir = tempfile::tempdir().unwrap();
		let cli = |name: &str, script: &str| {
			let path = dir.path().join(name);
			fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
			fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
			path
		};
		let answers = cli("answers", "[ \"$1\" = --version ] && echo 'codex-cli 0.179.0'");
		assert_eq!(cli_version(&answers, Duration::from_secs(10)), Some(v("0.179.0")));
		// An adapter's own version is never taken for its agent's.
		let inputs = crate::catalog::Inputs {
			path:     std::ffi::OsStr::new(""),
			dirs:     &dirs(dir.path()),
			registry: None,
			custom:   &[],
		};
		for mut agent in crate::catalog::detect(&inputs) {
			agent.cli_path = Some(answers.clone());
			let npm = matches!(agent.launch, Launch::Npm { .. });
			let version = if npm { "0.179.0" } else { "2.13.0" };
			assert_eq!(installed(&agent, "2.13.0"), Some(v(version)), "{}", agent.id);
			assert_eq!(installed(&agent, ""), Some(v("0.179.0")), "{}", agent.id);
		}
		let hangs = cli("hangs", "exec sleep 60");
		let start = Instant::now();
		assert_eq!(cli_version(&hangs, Duration::from_millis(100)), None);
		assert!(start.elapsed() < Duration::from_secs(30));
	}

	/// A cache in a temporary directory.
	fn dirs(root: &Path) -> Dirs {
		Dirs { agents: root.join("agents"), cache: root.join("cache") }
	}

	#[test]
	fn a_download_is_reused_until_it_lacks_the_installed_version() {
		let root = tempfile::tempdir().unwrap();
		let dirs = dirs(root.path());
		let calls = Arc::new(AtomicUsize::new(0));
		let fetch: Fetch = {
			let calls = Arc::clone(&calls);
			Arc::new(move |_| {
				calls.fetch_add(1, Ordering::Relaxed);
				Ok(CLAUDE.as_bytes().to_vec())
			})
		};
		let load = |current: &str| {
			notes("claude", source("claude"), &dirs, &v(current), None, &fetch)
				.unwrap()
				.unwrap()
				.releases
		};
		assert_eq!(load("2.1.355"), 3);
		assert_eq!(load("2.1.354"), 2);
		assert_eq!(calls.load(Ordering::Relaxed), 1);
		load("2.1.356");
		assert_eq!(calls.load(Ordering::Relaxed), 2);
	}

	#[test]
	fn a_skipped_version_is_not_downloaded_for_again() {
		let root = tempfile::tempdir().unwrap();
		let dirs = dirs(root.path());
		let calls = Arc::new(AtomicUsize::new(0));
		let fetch: Fetch = {
			let calls = Arc::clone(&calls);
			Arc::new(move |_| {
				calls.fetch_add(1, Ordering::Relaxed);
				Ok(b"## 2.1.355\n\n- Fixed a crash\n\n## 2.1.353\n\n- Older\n".to_vec())
			})
		};
		for _ in 0..2 {
			let seen = v("2.1.353");
			let notes =
				notes("claude", source("claude"), &dirs, &v("2.1.354"), Some(&seen), &fetch).unwrap();
			assert_eq!(notes, None);
			assert_eq!(calls.load(Ordering::Relaxed), 1);
		}
	}

	#[test]
	fn what_is_no_changelog_fails_and_is_not_cached() {
		let root = tempfile::tempdir().unwrap();
		let dirs = dirs(root.path());
		let fetch: Fetch = Arc::new(|_| Ok(b"<html>Sign in</html>".to_vec()));
		for id in ["agy", "codex"] {
			assert!(notes(id, source(id), &dirs, &v("1.0.0"), None, &fetch).is_err());
		}
		assert!(!dirs.cache.exists());
	}

	#[test]
	fn github_pages_are_read_until_the_range_is_covered() {
		let root = tempfile::tempdir().unwrap();
		let dirs = dirs(root.path());
		let calls = Arc::new(AtomicUsize::new(0));
		// Page n holds 0.<1000-10n+9>.0 down to 0.<1000-10n>.0.
		let fetch: Fetch = {
			let calls = Arc::clone(&calls);
			Arc::new(move |url| {
				calls.fetch_add(1, Ordering::Relaxed);
				let page: usize = url.rsplit_once("&page=").unwrap().1.parse().unwrap();
				let list: Vec<_> = (0..PAGE)
					.map(|i| {
						let minor = 1009 - 10 * page - i;
						serde_json::json!({"tag_name": format!("rust-v0.{minor}.0"), "body": "- x"})
					})
					.collect();
				Ok(serde_json::to_vec(&list).unwrap())
			})
		};
		let load = |current: &str, seen: Option<&str>| {
			let seen = seen.map(v);
			let _ = fs::remove_dir_all(&dirs.cache);
			calls.store(0, Ordering::Relaxed);
			let notes = notes("codex", source("codex"), &dirs, &v(current), seen.as_ref(), &fetch)
				.unwrap()
				.unwrap();
			(notes.releases, calls.load(Ordering::Relaxed))
		};
		assert_eq!(load("0.999.0", None), (5, 1));
		assert_eq!(load("0.999.0", Some("0.985.0")), (14, 2));
		// Nothing older than 100 releases is looked for.
		assert_eq!(load("0.999.0", Some("0.1.0")), (100, 10));
		// Of a range the cache ends inside, only the missing pages are read.
		assert_eq!(load("0.999.0", None), (5, 1));
		let again = |seen: &str| {
			calls.store(0, Ordering::Relaxed);
			let (current, seen) = (v("0.999.0"), v(seen));
			let notes = notes("codex", source("codex"), &dirs, &current, Some(&seen), &fetch)
				.unwrap()
				.unwrap();
			(notes.releases, calls.load(Ordering::Relaxed))
		};
		assert_eq!(again("0.985.0"), (14, 1));
		assert_eq!(again("0.985.0"), (14, 0));
		assert_eq!(again("0.1.0"), (100, 8));
		assert_eq!(again("0.1.0"), (100, 0));
	}

	#[test]
	fn no_page_is_read_past_the_last_patch_shown() {
		let root = tempfile::tempdir().unwrap();
		let dirs = dirs(root.path());
		let calls = Arc::new(AtomicUsize::new(0));
		// Page 1 holds 1.0.99 down to 1.0.90, page 2 1.0.89 down to 1.0.80.
		let fetch: Fetch = {
			let calls = Arc::clone(&calls);
			Arc::new(move |url| {
				calls.fetch_add(1, Ordering::Relaxed);
				let page: usize = url.rsplit_once("&page=").unwrap().1.parse().unwrap();
				let list: Vec<_> = (0..PAGE)
					.map(|i| {
						let patch = 109 - 10 * page - i;
						serde_json::json!({"tag_name": format!("v1.0.{patch}"), "body": "- x"})
					})
					.collect();
				Ok(serde_json::to_vec(&list).unwrap())
			})
		};
		for (seen, releases, pages) in [("1.0.89", 10, 1), ("1.0.88", 11, 2)] {
			let _ = fs::remove_dir_all(&dirs.cache);
			calls.store(0, Ordering::Relaxed);
			let (current, seen) = (v("1.0.99"), v(seen));
			let notes = notes("copilot", source("copilot"), &dirs, &current, Some(&seen), &fetch)
				.unwrap()
				.unwrap();
			assert_eq!((notes.releases, calls.load(Ordering::Relaxed)), (releases, pages));
		}
	}
}
