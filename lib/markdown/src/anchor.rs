//! Heading anchors as GitHub makes them, so a README's `[Setup](#setup-guide)`
//! links land where they do on GitHub.
//!
//! A heading's slug ([`slug`]; its parse's [`crate::Block::Heading`] `id`
//! keeps the prototype's) is its text lowercased, with everything but
//! letters, numbers, marks, `_`, `-` and spaces dropped and each space a `-`
//! (nothing trimmed or collapsed: `🚀 Rocket launch` is `-rocket-launch`).
//! A document's repeated slugs take `-1`, `-2`, … in document order
//! ([`Slugger`]). A link's fragment names one after [`fragment`]: `%XX`
//! decoded, lowercased, without the `user-content-` prefix GitHub gives the
//! ids it draws.

use std::collections::HashMap;

use stencil_encoding::percent;

use crate::{Block, Inline, Options, parse_mapped};

/// The GitHub slug of heading text `text`.
pub fn slug(text: &str) -> String {
	let mut out = String::with_capacity(text.len());
	for c in text.chars().flat_map(char::to_lowercase) {
		if c == ' ' {
			out.push('-');
		} else if c.is_alphanumeric() || matches!(c, '-' | '_') || is_mark(c) {
			out.push(c);
		}
	}
	out
}

/// Whether `c` is a combining mark (the blocks GitHub's slugger keeps as
/// part of the letter before it).
const fn is_mark(c: char) -> bool {
	matches!(
		c,
		'\u{0300}'..='\u{036F}'
			| '\u{1AB0}'..='\u{1AFF}'
			| '\u{1DC0}'..='\u{1DFF}'
			| '\u{20D0}'..='\u{20FF}'
			| '\u{FE20}'..='\u{FE2F}'
	)
}

/// The slug of a heading's inline `content`: the text it draws (code
/// spans' and links' text included; images, which draw no text, and raw
/// HTML tags left out), as [`slug`] makes it.
pub fn heading_slug(content: &[Inline<'_>]) -> String {
	let mut text = String::new();
	push_text(&mut text, content);
	slug(&text)
}

/// Appends the text `nodes` draw to `out`.
fn push_text(out: &mut String, nodes: &[Inline<'_>]) {
	for node in nodes {
		match node {
			Inline::Text(text) | Inline::Code { text, .. } => out.push_str(text),
			Inline::Math { tex, .. } => out.push_str(tex),
			Inline::Swatch { text, .. } => out.push_str(text),
			Inline::Pill { pill, .. } => out.push_str(pill.label()),
			Inline::Note { pill, content, .. } => {
				out.push_str(pill.label());
				push_text(out, content);
			},
			Inline::SoftBreak | Inline::Break => out.push(' '),
			Inline::Link { content, .. }
			| Inline::Strong(content)
			| Inline::Em(content)
			| Inline::Del(content) => push_text(out, content),
			Inline::Image { .. } | Inline::Html(_) => {},
		}
	}
}

/// A document's heading anchors in order: each slug unique, repeats
/// numbered as GitHub numbers them.
#[derive(Clone, Debug, Default)]
pub struct Slugger {
	/// How often each slug was given (`0`: once).
	seen: HashMap<String, u32>,
}

impl Slugger {
	/// The anchor of the next heading, whose slug is `slug`: `slug`
	/// itself the first time, then `slug-1`, `slug-2`, … (skipping any
	/// an earlier heading's text already makes).
	pub fn unique(&mut self, slug: &str) -> String {
		let mut anchor = slug.to_owned();
		while self.seen.contains_key(&anchor) {
			let n = self.seen.entry(slug.to_owned()).or_insert(0);
			*n += 1;
			anchor = format!("{slug}-{n}");
		}
		self.seen.insert(anchor.clone(), 0);
		anchor
	}
}

/// The anchor a link's `fragment` names (with or without its `#`): `%XX`
/// decoded, lowercased, without GitHub's `user-content-` prefix.
pub fn fragment(fragment: &str) -> String {
	let raw = fragment.strip_prefix('#').unwrap_or(fragment);
	let decoded = percent::decode_str_lossy(raw);
	let lower = decoded.to_lowercase();
	match lower.strip_prefix("user-content-") {
		Some(rest) => rest.to_owned(),
		None => lower,
	}
}

/// The headings of Markdown `src` with their anchors ([`Slugger`]) and the
/// byte offsets where they start, in document order (headings in lists,
/// quotes and every other container too).
pub fn headings(src: &str) -> Vec<(String, usize)> {
	let (doc, map) = parse_mapped(src, &Options::default(), &crate::Definitions::default());
	let mut slugs = Vec::new();
	collect(&doc.blocks, &mut slugs);
	let starts = map
		.blocks
		.iter()
		.filter(|b| matches!(b.kind, crate::BlockKind::Heading { .. }))
		.map(|b| b.span.start as usize);
	let mut slugger = Slugger::default();
	slugs
		.into_iter()
		.zip(starts)
		.map(|(slug, at)| (slugger.unique(&slug), at))
		.collect()
}

/// Appends the slugs of the headings in `blocks` (pre-order, as the
/// source map lists its blocks).
fn collect(blocks: &[Block<'_>], out: &mut Vec<String>) {
	for block in blocks {
		match block {
			Block::Heading { content, .. } => out.push(heading_slug(content)),
			other => other.for_each_nested(&mut |nested| collect(nested, out)),
		}
	}
}

#[cfg(test)]
mod tests {
	use super::{Slugger, fragment, headings, slug};

	#[test]
	fn slugs_and_repeats_follow_github() {
		assert_eq!(slug("Setup guide"), "setup-guide");
		assert_eq!(slug("Hello, World! (v2)"), "hello-world-v2");
		assert_eq!(slug("🚀 Rocket launch"), "-rocket-launch");
		assert_eq!(slug("Über  café_x"), "über--café_x");
		let mut s = Slugger::default();
		let got: Vec<_> = ["notes", "notes", "notes-1", "notes"]
			.iter()
			.map(|n| s.unique(n))
			.collect();
		assert_eq!(got, ["notes", "notes-1", "notes-1-1", "notes-2"]);
		assert_eq!(fragment("#user-content-Notes%2D1"), "notes-1");
	}

	#[test]
	fn headings_skip_code_and_number_repeats() {
		let src = "# Notes\n\n```sh\n# not a heading\n```\n\n- ## Notes\n";
		let found = headings(src);
		let slugs: Vec<_> = found.iter().map(|(s, _)| s.as_str()).collect();
		assert_eq!(slugs, ["notes", "notes-1"]);
		// Each offset falls on its heading's line.
		assert!(found[0].1 < 8 && found[1].1 >= 36);
	}
}
