//! Differential tests against the prototype's JS renderer (fixtures from
//! `tools/oracle/markdown/gen.ts`): the parsed tree serialized the way the
//! prototype writes HTML must equal its output. Code blocks are plain on both
//! sides (views highlight them with syntect; the generator records the
//! page's blocks unhighlighted).

use std::{fmt::Write as _, fs, path::PathBuf};

use serde_json::Value;
use stencil_markdown::{
	Align, Block, CalloutKind, Cell, Document, Inline, ListItem, Options, location, mermaid_kind,
	parse,
};

/// The prototype's `IC.info` icon body.
const ICON_INFO: &str = r#"<circle cx="8" cy="8" r="6.25"/><path d="M8 7.25v3.75M8 4.9v.1"/>"#;
/// The prototype's `IC.warn` icon body.
const ICON_WARN: &str = r#"<path d="M8 2.25 14.25 13H1.75z"/><path d="M8 6.5v3M8 11.25v.1"/>"#;
/// The prototype's `IC.check` icon body.
const ICON_CHECK: &str = r#"<path d="m3.5 8.5 3 3 6-7"/>"#;
/// The prototype's `IC.diagram` icon body.
const ICON_DIAGRAM: &str = r#"<rect x="1.75" y="2" width="5.5" height="3.75" rx="1"/><rect x="8.75" y="10.25" width="5.5" height="3.75" rx="1"/><path d="M4.5 5.75V12.1h4.25"/>"#;
/// The prototype's `IC.open` icon body.
const ICON_OPEN: &str = r#"<path d="M6 3.25h6.75V10M12.5 3.5l-9 9"/>"#;

/// The fixture directory.
fn fixtures() -> PathBuf {
	PathBuf::from("tests/fixtures")
}

/// A string field of a fixture object.
fn field<'a>(v: &'a Value, key: &str) -> &'a str {
	v[key]
		.as_str()
		.unwrap_or_else(|| panic!("fixture field {key} is not a string"))
}

/// Serializes `doc` the way the prototype's `renderMarkdown(src).html` does
/// for the constructs it knows.
fn to_html(doc: &Document) -> String {
	let mut out = String::new();
	blocks(&mut out, &doc.blocks);
	out
}

/// Blocks joined with `\n`.
fn blocks(out: &mut String, list: &[Block]) {
	for (i, b) in list.iter().enumerate() {
		if i > 0 {
			out.push('\n');
		}
		block(out, b);
	}
}

/// The prototype's `icon(name, cls)`.
fn icon(out: &mut String, body: &str, class: &str) {
	let _ =
		write!(out, r#"<svg class="{class}" viewBox="0 0 16 16" aria-hidden="true">{body}</svg>"#);
}

/// One block.
fn block(out: &mut String, b: &Block) {
	match b {
		Block::Heading { level, id, content } => {
			let _ = write!(out, r#"<h{level} id="h-{id}">"#);
			inlines(out, content);
			let _ = write!(out, "</h{level}>");
		},
		Block::Paragraph(content) => {
			out.push_str("<p>");
			inlines(out, content);
			out.push_str("</p>");
		},
		Block::List { start, tight, tasks, items } => list(out, *start, *tight, *tasks, items),
		Block::Callout { kind, title, blocks: body } => {
			let _ = write!(out, r#"<div class="callout {}">"#, kind.class());
			let svg = if matches!(kind, CalloutKind::Warning | CalloutKind::Caution) {
				ICON_WARN
			} else {
				ICON_INFO
			};
			icon(out, svg, "ico co-ic");
			// Its title line (`tools/oracle/markdown/spec.ts`): the title, else
			// the label.
			out.push_str(r#"<div class="co-body"><div class="co-title">"#);
			if title.is_empty() {
				esc(out, &kind.label());
			} else {
				inlines(out, title);
			}
			out.push_str("</div>");
			blocks(out, body);
			out.push_str("</div></div>");
		},
		// The prototype has no folds or groups (no fixture holds one).
		Block::Details { blocks: body, .. } => blocks(out, body),
		Block::Steps { .. } | Block::Stats { .. } | Block::Tree { .. } => {
			b.for_each_nested(&mut |nested| blocks(out, nested));
		},
		Block::Diff { text, .. } => {
			out.push_str(r#"<div class="code"><div class="code-head"><span>diff"#);
			out.push_str(
				r#"</span><button class="btn sm quiet code-copy">Copy</button></div><pre><code>"#,
			);
			esc(out, text);
			out.push_str("</code></pre></div>");
		},
		Block::Tabs(panes) | Block::Columns(panes) | Block::Cards(panes) => {
			for pane in panes {
				blocks(out, &pane.blocks);
			}
		},
		Block::Quote(body) => {
			out.push_str("<blockquote>");
			blocks(out, body);
			out.push_str("</blockquote>");
		},
		Block::Table { align, head, rows } => {
			out.push_str(r#"<div class="tbl"><table><thead><tr>"#);
			for (k, c) in head.iter().enumerate() {
				cell_open(out, "th", align[k]);
				inlines(out, c);
				out.push_str("</th>");
			}
			out.push_str("</tr></thead><tbody>");
			for row in rows {
				out.push_str("<tr>");
				for (k, c) in row.iter().enumerate() {
					cell_open(out, "td", align[k]);
					match c {
						Cell::Inline(content) => inlines(out, content),
						Cell::Severity { level, text } => {
							let _ = write!(out, r#"<span class="sev {}"><i></i>"#, level.class());
							esc(out, text);
							out.push_str("</span>");
						},
					}
					out.push_str("</td>");
				}
				out.push_str("</tr>");
			}
			out.push_str("</tbody></table></div>");
		},
		Block::Svg { source, .. } => {
			out.push_str(r#"<div class="code"><div class="code-head"><span>svg"#);
			out.push_str(
				r#"</span><button class="btn sm quiet code-copy">Copy</button></div><pre><code>"#,
			);
			esc(out, source);
			out.push_str("</code></pre></div>");
		},
		Block::Code { lang, text, .. } => {
			let lang = lang.to_lowercase();
			out.push_str(r#"<div class="code"><div class="code-head"><span>"#);
			esc(out, if lang.is_empty() { "text" } else { &lang });
			out.push_str(
				r#"</span><button class="btn sm quiet code-copy">Copy</button></div><pre><code>"#,
			);
			esc(out, text);
			out.push_str("</code></pre></div>");
		},
		Block::Mermaid { index, source, .. } => {
			let _ = write!(out, r#"<figure class="mfig" data-m="{index}"><div class="mfig-head">"#);
			icon(out, ICON_DIAGRAM, "ico");
			out.push_str("<span>mermaid · ");
			esc(out, mermaid_kind(source));
			out.push_str(
				r#"</span><span class="grow"></span><button class="btn sm quiet mfig-open">"#,
			);
			icon(out, ICON_OPEN, "ico");
			out.push_str(r#"Open</button></div><div class="mfig-body mmd"></div></figure>"#);
		},
		Block::Math { tex } => {
			out.push_str(r#"<div class="math">"#);
			esc(out, tex);
			out.push_str("</div>");
		},
		Block::Html(raw) => {
			out.push_str(r#"<pre class="html">"#);
			esc(out, raw);
			out.push_str("</pre>");
		},
		Block::Rule => out.push_str("<hr>"),
	}
}

/// `<th>` / `<td>` with the column's alignment style.
fn cell_open(out: &mut String, tag: &str, align: Align) {
	match align {
		Align::Center => {
			let _ = write!(out, r#"<{tag} style="text-align:center">"#);
		},
		Align::Right => {
			let _ = write!(out, r#"<{tag} style="text-align:right">"#);
		},
		Align::Left => {
			let _ = write!(out, "<{tag}>");
		},
	}
}

/// The prototype's `renderList` output for one list: a tight item's first
/// paragraph renders inline inside `span.li-t`, every other block after it.
fn list(out: &mut String, start: Option<u64>, tight: bool, tasks: bool, items: &[ListItem]) {
	let tag = if start.is_some() { "ol" } else { "ul" };
	let _ = write!(out, "<{tag}");
	if let Some(n) = start.filter(|&n| n != 1) {
		let _ = write!(out, r#" start="{n}""#);
	}
	let _ = write!(out, "{}>", if tasks { r#" class="tasks""# } else { "" });
	for item in items {
		match item.task {
			Some(true) => {
				out.push_str(r#"<li class="task done"><span class="cb on">"#);
				icon(out, ICON_CHECK, "ico");
				out.push_str("</span>");
			},
			Some(false) => out.push_str(r#"<li class="task"><span class="cb"></span>"#),
			None => out.push_str("<li>"),
		}
		out.push_str(r#"<span class="li-t">"#);
		let rest = match item.blocks.split_first() {
			Some((Block::Paragraph(content), rest)) if tight => {
				inlines(out, content);
				rest
			},
			_ => &item.blocks[..],
		};
		for child in rest {
			block(out, child);
		}
		out.push_str("</span></li>");
	}
	let _ = write!(out, "</{tag}>");
}

/// Inline nodes.
fn inlines(out: &mut String, nodes: &[Inline]) {
	for n in nodes {
		match n {
			Inline::Text(t) => esc(out, t),
			Inline::SoftBreak => out.push(' '),
			Inline::Break => out.push_str("<br>"),
			Inline::Code { text, path: true, .. } => {
				// A reference draws as a chip: a location as `.md-loc` with its
				// `#L…` target, a tab stop and the file glyph; an artifact path as
				// `ref` with the path itself (markdown-view's `loc_chip`).
				match location(text) {
					Some(loc) => {
						out.push_str(r#"<code class="md-loc ref" data-go=""#);
						esc(out, &loc.href(text));
						out.push_str(r#"" tabindex="0"><svg class="ico md-loc-ic"></svg>"#);
					},
					None => {
						out.push_str(r#"<code class="ref" data-go=""#);
						esc(out, text);
						out.push_str(r#"">"#);
					},
				}
				esc(out, text);
				out.push_str("</code>");
			},
			Inline::Code { text, path: false, .. } => {
				out.push_str("<code>");
				esc(out, text);
				out.push_str("</code>");
			},
			Inline::Swatch { text, .. } => esc(out, text),
			Inline::Pill { text, .. } => esc(out, text),
			Inline::Note { tag, content, closed, .. } => {
				esc(out, tag);
				inlines(out, content);
				if *closed {
					out.push(']');
				}
			},
			Inline::Link { content, href, internal: true, .. } => {
				out.push_str(r#"<span class="ilink" data-go=""#);
				esc(out, href);
				out.push_str(r#"">"#);
				inlines(out, content);
				out.push_str("</span>");
			},
			Inline::Link { content, href, internal: false, .. } => {
				out.push_str(r#"<a href=""#);
				esc(out, href);
				out.push_str(r#"" target="_blank" rel="noreferrer">"#);
				inlines(out, content);
				out.push_str("</a>");
			},
			Inline::Image { alt, src, .. } => {
				out.push_str(r#"<img alt=""#);
				esc(out, alt);
				out.push_str(r#"" src=""#);
				esc(out, src);
				out.push_str(r#"">"#);
			},
			Inline::Strong(c) => wrap(out, "strong", c),
			Inline::Em(c) => wrap(out, "em", c),
			Inline::Del(c) => wrap(out, "del", c),
			Inline::Math { tex, .. } => {
				out.push_str(r#"<span class="math">"#);
				esc(out, tex);
				out.push_str("</span>");
			},
			Inline::Html(raw) => esc(out, raw),
		}
	}
}

/// `<tag>children</tag>`.
fn wrap(out: &mut String, tag: &str, children: &[Inline]) {
	let _ = write!(out, "<{tag}>");
	inlines(out, children);
	let _ = write!(out, "</{tag}>");
}

/// The prototype's `esc()`.
fn esc(out: &mut String, s: &str) {
	for c in s.chars() {
		match c {
			'&' => out.push_str("&amp;"),
			'<' => out.push_str("&lt;"),
			'>' => out.push_str("&gt;"),
			'"' => out.push_str("&quot;"),
			'\'' => out.push_str("&#39;"),
			_ => out.push(c),
		}
	}
}

/// Plain text of a heading's content.
fn plain(out: &mut String, nodes: &[Inline]) {
	for n in nodes {
		match n {
			Inline::Text(t) | Inline::Code { text: t, .. } => out.push_str(t),
			Inline::Swatch { text, .. } => out.push_str(text),
			Inline::Link { content, .. }
			| Inline::Strong(content)
			| Inline::Em(content)
			| Inline::Del(content) => plain(out, content),
			_ => {},
		}
	}
}

/// Sources of the mermaid figures the prototype collects: the document's
/// own (quote and callout bodies are separate documents there).
fn mermaid_sources<'a>(list: &'a [Block], out: &mut Vec<&'a str>) {
	for b in list {
		match b {
			Block::Mermaid { source, .. } => out.push(source),
			Block::List { items, .. } => {
				for item in items {
					mermaid_sources(&item.blocks, out);
				}
			},
			_ => {},
		}
	}
}

/// The rendered tree equals the JS `renderMarkdown(src).html` for every
/// fixture, and the mermaid sources and level-2 outline match `mermaid` /
/// `heads`.
#[test]
fn render_matches_js() {
	let mut paths: Vec<PathBuf> = fs::read_dir(fixtures())
		.expect("fixtures dir (run `bun tools/oracle/markdown/gen.ts`)")
		.map(|e| e.expect("dir entry").path())
		.filter(|p| p.extension().is_some_and(|e| e == "json"))
		.collect();
	paths.sort();
	assert!(!paths.is_empty(), "no markdown fixtures");

	let mut failures = String::new();
	for path in &paths {
		let name = path
			.file_stem()
			.and_then(|s| s.to_str())
			.unwrap_or_default();
		let fx: Value = serde_json::from_str(&fs::read_to_string(path).expect("read fixture"))
			.expect("fixture JSON");
		let opts =
			Options { skip_title: fx["skipTitle"].as_bool().unwrap_or(false), ..Options::default() };
		let doc = parse(field(&fx, "src"), &opts);

		let html = to_html(&doc);
		let want = field(&fx, "html");
		if html != want {
			let at = html
				.bytes()
				.zip(want.bytes())
				.take_while(|(a, b)| a == b)
				.count();
			let lo = at.saturating_sub(60);
			let _ = writeln!(
				failures,
				"{name}: html differs at byte {at}\n  rust: {:?}\n  js:   {:?}",
				html.get(lo..(at + 80).min(html.len())).unwrap_or(&html),
				want.get(lo..(at + 80).min(want.len())).unwrap_or(want),
			);
		}

		let want_mermaid: Vec<&str> = fx["mermaid"]
			.as_array()
			.expect("mermaid array")
			.iter()
			.filter_map(Value::as_str)
			.collect();
		let mut ours = Vec::new();
		mermaid_sources(&doc.blocks, &mut ours);
		if ours != want_mermaid {
			let _ = writeln!(failures, "{name}: mermaid sources differ");
		}

		let heads: Vec<(String, String)> = fx["heads"]
			.as_array()
			.expect("heads array")
			.iter()
			.map(|h| (field(h, "id").to_owned(), field(h, "text").to_owned()))
			.collect();
		let ours: Vec<(String, String)> = doc
			.blocks
			.iter()
			.filter_map(|b| match b {
				Block::Heading { level: 2, id, content } => {
					let mut text = String::new();
					plain(&mut text, content);
					Some((id.clone(), text))
				},
				_ => None,
			})
			.collect();
		if ours != heads {
			let _ = writeln!(failures, "{name}: outline differs\n  rust: {ours:?}\n  js:   {heads:?}");
		}
	}
	assert!(failures.is_empty(), "{} fixtures, mismatches:\n{failures}", paths.len());
}
