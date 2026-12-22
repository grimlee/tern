use std::{fs, path::PathBuf, sync::Arc};

use super::{Parsed, Style, parse, write, write_blocks, write_slice};
use crate::{
	Align, CalloutKind,
	edit::{
		builder::{
			Built, a, blockquote, br, callout, code, doc_, em, h, h1, h2, hr, img_of, inline_math, li,
			math_block, ol, p, pre, pre_info, strike, strong, task, td, th, tr, ul,
		},
		model::{Attrs, Fence, Fragment, Node, NodeType, Slice},
	},
};

/// `node` and its descendants without sources.
fn strip_sources(node: &Node) -> Node {
	if node.is_text() {
		return node.clone();
	}
	let kids: Vec<Node> = node.content().iter().map(strip_sources).collect();
	Node::new(node.kind(), node.attrs().clone(), Fragment::from_vec(kids), node.marks().clone())
}

/// Top-level block `i` of `parsed` written alone (as the document's last
/// when it is).
fn write_alone(parsed: &Parsed, i: usize, out: &mut String) {
	let node = std::slice::from_ref(parsed.doc.child(i));
	if i + 1 == parsed.doc.child_count() {
		super::write::write_run_ending(None, node, &parsed.style, out);
	} else {
		write_blocks(node, &parsed.style, out);
	}
}

/// The document `parsed` written back block by block between its own
/// separators (what syncing an untouched document does).
fn reassemble(src: &str, parsed: &Parsed) -> String {
	let mut out = String::new();
	let mut at = 0;
	for (i, span) in parsed.blocks.iter().enumerate() {
		out.push_str(&src[at..span.start]);
		write_alone(parsed, i, &mut out);
		at = span.end;
	}
	out.push_str(&src[at..]);
	out
}

/// Every top-level block written alone equals its span.
fn blocks_match(src: &str, parsed: &Parsed) -> Result<(), String> {
	for (i, (node, span)) in parsed.doc.content().iter().zip(&parsed.blocks).enumerate() {
		let mut out = String::new();
		write_alone(parsed, i, &mut out);
		if out != src[span.clone()] {
			return Err(format!("block {node:?}\n  wrote {out:?}\n  was   {:?}", &src[span.clone()]));
		}
	}
	Ok(())
}

/// The document written without sources, then read back: the same tree.
fn fresh_roundtrip(parsed: &Parsed) -> Result<(), String> {
	let fresh = strip_sources(&parsed.doc);
	let text = write(&fresh, &parsed.style);
	let again = parse(&text).doc;
	if again == parsed.doc {
		Ok(())
	} else {
		Err(format!("wrote {text:?}\n  tree  {:?}\n  reads {again:?}", parsed.doc))
	}
}

/// The fixture sources (one per distinct `src`).
fn fixtures() -> Vec<(String, String)> {
	let dir = PathBuf::from("tests/fixtures");
	let mut out: Vec<(String, String)> = Vec::new();
	let mut names: Vec<PathBuf> = fs::read_dir(&dir)
		.expect("fixtures dir")
		.map(|e| e.expect("fixture entry").path())
		.collect();
	names.sort();
	for path in names {
		let text = fs::read_to_string(&path).expect("fixture");
		let v: serde_json::Value = serde_json::from_str(&text).expect("fixture json");
		let src = v["src"].as_str().expect("fixture src").to_owned();
		if !out.iter().any(|(_, s)| *s == src) {
			let name = path
				.file_name()
				.map_or_default(|n| n.to_string_lossy().into_owned());
			out.push((name, src));
		}
	}
	out
}

#[test]
fn fixtures_round_trip() {
	let mut failures = Vec::new();
	for (name, src) in fixtures() {
		let parsed = parse(&src);
		if let Err(e) = blocks_match(&src, &parsed) {
			failures.push(format!("{name}: source: {e}"));
		}
		if reassemble(&src, &parsed) != src {
			failures.push(format!("{name}: reassembled {:?}", reassemble(&src, &parsed)));
		}
		if let Err(e) = fresh_roundtrip(&parsed) {
			failures.push(format!("{name}: fresh: {e}"));
		}
	}
	assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

/// Parsing a document chunk by chunk ([`crate::chunks`], links resolving
/// against the whole document's definitions) gives what parsing it whole
/// does.
#[track_caller]
fn parts_match(name: &str, src: &str) {
	let whole = parse(src);
	let defs = crate::definitions(src);
	let mut starts: Vec<usize> = crate::chunks(src).into_iter().map(|r| r.start).collect();
	starts.retain(|&s| s > 0);
	starts.insert(0, 0);
	starts.push(src.len());
	starts.dedup();
	let (mut nodes, mut blocks) = (Vec::new(), Vec::new());
	for &[lo, hi] in starts.array_windows() {
		let (n, b) = super::parse::parse_part(&src[lo..hi], &defs, lo == 0, hi == src.len());
		nodes.extend(n);
		blocks.extend(b.into_iter().map(|r| r.start + lo..r.end + lo));
	}
	if nodes.is_empty() {
		return;
	}
	let kids: Vec<Node> = whole.doc.content().iter().cloned().collect();
	assert_eq!(nodes, kids, "{name}: nodes");
	assert_eq!(blocks, whole.blocks, "{name}: spans");
}

#[test]
fn regions_parse_as_the_whole_does() {
	for (name, src) in fixtures() {
		parts_match(&name, &src);
	}
	let examples: Vec<String> = serde_json::from_str(COMMONMARK).expect("examples json");
	for (i, src) in examples.iter().enumerate() {
		parts_match(&format!("#{}", i + 1), src);
	}
	parts_match("gaps", "a\n\n\n\nb\n\n\n");
}

/// Checks the anchors of `src` against its nodes: one per textblock in
/// pre-order, each pointing where that textblock comes from.
#[track_caller]
fn anchors_match(name: &str, src: &str) {
	use super::parse::{Anchor, parse_anchored};
	let (nodes, map, anchors) = parse_anchored(src, &crate::Definitions::default());
	let mut blocks = Vec::new();
	for node in &nodes {
		if node.is_textblock() {
			blocks.push(node.clone());
		}
		node.descendants(&mut |n, _, _, _| {
			if n.is_textblock() {
				blocks.push(n.clone());
			}
			true
		});
	}
	assert_eq!(anchors.len(), blocks.len(), "{name}: one anchor per textblock");
	for (node, anchor) in blocks.iter().zip(&anchors) {
		match anchor {
			Anchor::Leaf(i) => {
				let kind = &map.blocks[*i].kind;
				let ok = match node.kind() {
					NodeType::Paragraph => matches!(kind, crate::BlockKind::Paragraph),
					NodeType::Heading => matches!(kind, crate::BlockKind::Heading { .. }),
					NodeType::CodeBlock => {
						matches!(kind, crate::BlockKind::Code { .. } | crate::BlockKind::Mermaid)
					},
					// A block of `<img>` tags maps as the paragraph of images it
					// reads as.
					// A `:::` block or titled callout is the opaque block of its
					// source.
					NodeType::HtmlBlock => matches!(
						kind,
						crate::BlockKind::Html
							| crate::BlockKind::Paragraph
							| crate::BlockKind::Callout
							| crate::BlockKind::Details
							| crate::BlockKind::Tabs
							| crate::BlockKind::Columns
							| crate::BlockKind::Cards
							| crate::BlockKind::Steps
							| crate::BlockKind::Stats
							| crate::BlockKind::Tree
					),
					_ => false,
				};
				assert!(ok, "{name}: {node:?} anchored at {kind:?}");
			},
			Anchor::Cell(r) => {
				assert!(
					matches!(node.kind(), NodeType::TableCell | NodeType::TableHeader),
					"{name}: {node:?} anchored at a cell"
				);
				assert_eq!(node.source().map(|s| &**s), Some(&src[r.clone()]), "{name}: cell");
			},
			Anchor::Empty(at) => {
				assert!(
					node.kind() == NodeType::Paragraph && node.child_count() == 0,
					"{name}: {node:?} anchored as empty"
				);
				assert!(
					*at == src.len() || matches!(src.as_bytes()[*at], b'\n' | b'\r'),
					"{name}: empty paragraph's stop {at} ends no line"
				);
			},
		}
	}
}

#[test]
fn anchors_follow_the_textblocks() {
	for (name, src) in fixtures() {
		if super::parse::front_matter(&src).is_none() {
			anchors_match(&name, &src);
		}
	}
	let examples: Vec<String> = serde_json::from_str(COMMONMARK).expect("examples json");
	for (i, src) in examples.iter().enumerate() {
		anchors_match(&format!("#{}", i + 1), src);
	}
	for src in [
		"a\n\n\n\nb",
		"> a\n>\n>\n>\n> b",
		"> [!NOTE]",
		":::note Title\nx\n:::",
		"::::tabs\n:::tab A\na\n:::\n::::\n\nafter",
		"> [!tip] Title\n> body",
		"- \n  - x",
		"- [ ] ",
		"- a\n\n  \n\n- b",
		"- a\n\n  \n\n  \n\n- b\n  > \n- c",
		"| a | b |\n| - | - |\n| 1 |",
		"<img src=\"a.png\">\n<img src=b.png>\n\nand <img src=c.png> inline",
	] {
		anchors_match(src, src);
	}
	use super::parse::{Anchor, parse_anchored};
	let (_, _, anchors) = parse_anchored(
		"- a\n\n  \n\n- \n  > q\n\n| h | i |\n| - | - |\n| 1 |",
		&crate::Definitions::default(),
	);
	assert_eq!(anchors, [
		Anchor::Leaf(2),
		Anchor::Empty(7),
		Anchor::Empty(11),
		Anchor::Leaf(5),
		Anchor::Cell(21..22),
		Anchor::Cell(25..26),
		Anchor::Cell(41..42),
		Anchor::Cell(44..44),
	]);
}

/// The Markdown of every example of the CommonMark spec 0.31.2
/// (<https://spec.commonmark.org/0.31.2/>, CC BY-SA 4.0), in order.
const COMMONMARK: &str = include_str!("commonmark.json");

/// Examples whose tree has no Markdown that reads back as it: an indented
/// code block right after a list (indented, it would continue the list's
/// last item; it is written fenced).
const NOT_REPRESENTABLE: [usize; 2] = [259, 315];

#[test]
fn commonmark_examples_round_trip() {
	let examples: Vec<String> = serde_json::from_str(COMMONMARK).expect("examples json");
	let mut failures = Vec::new();
	for (i, src) in examples.iter().enumerate() {
		let n = i + 1;
		let parsed = parse(src);
		if let Err(e) = blocks_match(src, &parsed) {
			failures.push(format!("#{n} {src:?}: source: {e}"));
		}
		if reassemble(src, &parsed) != *src {
			failures.push(format!("#{n} {src:?}: reassembled {:?}", reassemble(src, &parsed)));
		}
		if NOT_REPRESENTABLE.contains(&n) {
			continue;
		}
		if let Err(e) = fresh_roundtrip(&parsed) {
			failures.push(format!("#{n} {src:?}: fresh: {e}"));
		}
	}
	assert!(failures.is_empty(), "{} failures\n{}", failures.len(), failures.join("\n\n"));
}

/// The conventions of a document without a final line ending.
fn style() -> Style {
	Style { final_eol: false, ..Style::default() }
}

/// `doc` written fresh (without sources).
fn md(doc: &Built) -> String {
	write(&strip_sources(doc.node()), &style())
}

/// `text` reads as `doc` and `doc` (fresh) writes as `text`
/// (prosemirror-markdown's `same`).
#[track_caller]
fn same(text: &str, doc: &Built) {
	assert_eq!(parse(text).doc, *doc.node(), "parsing {text:?}");
	assert_eq!(md(doc), text, "writing {:?}", doc.node());
}

/// `text` reads as a tree that writes back as `text`, with and without
/// sources.
#[track_caller]
fn stable(text: &str) {
	let parsed = parse(text);
	assert_eq!(write(&parsed.doc, &parsed.style), text, "with sources");
	assert_eq!(write(&strip_sources(&parsed.doc), &parsed.style), text, "fresh");
}

/// `text` reads as a tree that writes back as `text` while unchanged.
#[track_caller]
fn kept(text: &str) {
	let parsed = parse(text);
	assert_eq!(write(&parsed.doc, &parsed.style), text);
}

/// A bulleted list of `bullet`, tight or loose.
fn ul_of(bullet: u8, tight: bool, items: Vec<Built>) -> Built {
	crate::edit::builder::block(
		NodeType::BulletList,
		Some(Attrs::BulletList { bullet, tight }),
		items.into_iter().map(Into::into).collect(),
	)
}

/// A numbered list from `start`, tight or loose.
fn ol_of(start: u32, tight: bool, items: Vec<Built>) -> Built {
	crate::edit::builder::block(
		NodeType::OrderedList,
		Some(Attrs::OrderedList { start, delim: b'.', tight }),
		items.into_iter().map(Into::into).collect(),
	)
}

/// A table with column alignments `align`.
fn table_of(align: &[Align], rows: Vec<Built>) -> Built {
	crate::edit::builder::block(
		NodeType::Table,
		Some(Attrs::Table(Arc::from(align))),
		rows.into_iter().map(Into::into).collect(),
	)
}

// prosemirror-markdown's test-parse.ts, adapted to this schema and its
// conventions (`-` bullets, tight lists, empty first paragraphs in items).

/// `:::` blocks and titled callouts are opaque blocks of their source: they
/// write back byte for byte (fresh too), their text being that source.
#[test]
fn directive_blocks_are_their_source() {
	for text in [
		":::warning Breaking *change*\nbody\n\n```\n:::\n```\n:::",
		"::::tabs\n:::tab A\na\n:::\n:::tab\nb\n:::\n::::",
		":::details\nfolded\n:::\n\n:::column\nl\n:::\n\n:::column Right\nr\n:::",
		"> [!warning] Title\n> body",
		"para\n\n- item\n\n  :::note\n  in\n  :::",
	] {
		stable(text);
	}
	let parsed = parse(":::tip\nx\n:::");
	let block = parsed.doc.child(0);
	assert_eq!(block.kind(), NodeType::HtmlBlock);
	assert_eq!(block.text_content(), ":::tip\nx\n:::");
	// An untitled quote callout stays a callout node.
	assert_eq!(parse("> [!NOTE]\n> x").doc.child(0).kind(), NodeType::Callout);
}

#[test]
fn paragraphs_and_headings() {
	same("hello!", &doc_![p!["hello!"]]);
	same("# one\n\n## two\n\nthree", &doc_![h1!["one"], h2!["two"], p!["three"]]);
}

#[test]
fn blockquotes() {
	same("> once\n\n> > twice", &doc_![blockquote![p!["once"]], blockquote![blockquote![p![
		"twice"
	]]]]);
}

#[test]
fn bullet_lists() {
	same("- foo\n\n  - bar\n\n  - baz\n\n- quux", &doc_![ul_of(b'-', false, vec![
		li![p!["foo"], ul_of(b'-', false, vec![li![p!["bar"]], li![p!["baz"]]])],
		li![p!["quux"]],
	])]);
	same("- foo\n- bar", &doc_![ul![li![p!["foo"]], li![p!["bar"]]]]);
	same("* foo\n* bar", &doc_![ul_of(b'*', true, vec![li![p!["foo"]], li![p!["bar"]]])]);
}

#[test]
fn ordered_lists() {
	same("1. Hello\n\n2. Goodbye\n\n3. Nest\n\n   1. Hey\n\n   2. Aye", &doc_![ol_of(
		1,
		false,
		vec![li![p!["Hello"]], li![p!["Goodbye"]], li![
			p!["Nest"],
			ol_of(1, false, vec![li![p!["Hey"]], li![p!["Aye"]]])
		],]
	)]);
	same("3. Foo\n4. Bar", &doc_![ol_of(3, true, vec![li![p!["Foo"]], li![p!["Bar"]]])]);
	same("1. foo\n2. bar", &doc_![ol![li![p!["foo"]], li![p!["bar"]]]]);
}

#[test]
fn heading_in_a_list_item_goes_under_an_empty_first_paragraph() {
	assert_eq!(parse("- # Foo").doc, *doc_![ul![li![p![], h1!["Foo"]]]].node());
	same("- \n  # Foo", &doc_![ul![li![p![], h1!["Foo"]]]]);
}

#[test]
fn code_blocks() {
	same("Some code:\n\n```\nHere it is\n```\n\nPara", &doc_![
		p!["Some code:"],
		pre!["Here it is"],
		p!["Para"]
	]);
	same("foo\n\n```javascript\n1\n```", &doc_![p!["foo"], pre_info!["javascript"; "1"]]);
	let indented = crate::edit::builder::block(
		NodeType::CodeBlock,
		Some(Attrs::Code { info: Arc::from(""), fence: Fence::Indented }),
		vec!["Here it is".into()],
	);
	same("Some code:\n\n    Here it is\n\nPara", &doc_![p!["Some code:"], indented, p!["Para"]]);
	// The fence outgrows the backtick runs inside.
	let four = crate::edit::builder::block(
		NodeType::CodeBlock,
		Some(Attrs::Code { info: Arc::from(""), fence: Fence::Backtick(4) }),
		vec!["```\ncode\n```".into()],
	);
	same("````\n```\ncode\n```\n````", &doc_![four]);
	assert_eq!(md(&doc_![pre!["```\ncode\n```"]]), "````\n```\ncode\n```\n````");
	same("```\n1\n\n```", &doc_![pre!["1\n"]]);
	let tilde = crate::edit::builder::block(
		NodeType::CodeBlock,
		Some(Attrs::Code { info: Arc::from("js `x`"), fence: Fence::Tilde(3) }),
		vec!["ok".into()],
	);
	same("~~~js `x`\nok\n~~~", &doc_![tilde]);
}

#[test]
fn inline_marks() {
	same("Hello. Some *em* text, some **strong** text, and some `code`", &doc_![p![
		"Hello. Some ",
		em!["em"],
		" text, some ",
		strong!["strong"],
		" text, and some ",
		code!["code"]
	]]);
	same("This is **strong *emphasized text with `code` in* it**", &doc_![p!["This is ", strong![
		"strong ",
		em!["emphasized text with ", code!["code"], " in"],
		" it"
	]]]);
	same("**[link](foo) is bold**", &doc_![p![strong![a!["foo"; "link"], " is bold"]]]);
	same("[link *foo **bar** `#`*](foo)", &doc_![p![
		a!["foo"; "link ", em!["foo ", strong!["bar"], " ", code!["#"]]]
	]]);
	same("**`code` is bold**", &doc_![p![strong![code!["code"], " is bold"]]]);
	same("``` one backtick: ` two backticks: `` ```", &doc_![p![code![
		"one backtick: ` two backticks: ``"
	]]]);
	assert_eq!(md(&doc_![p!["Three spaces: ", code!["   "]]]), "Three spaces: `   `");
	same("~~gone~~ and ***both***", &doc_![p![strike!["gone"], " and ", strong![em!["both"]]]]);
	// Marks reaching further open outside.
	same("***foo** bar*", &doc_![p![em![strong!["foo"], " bar"]]]);
	same("foo`*`", &doc_![p!["foo", code!["*"]]]);
}

#[test]
fn a_node_with_fewer_marks_than_are_open() {
	// `c` keeps only the innermost of three open marks.
	let doc = doc_![p![strong!["a", em![strike!["b"]]], strike!["c"]]];
	let text = md(&doc);
	assert_eq!(parse(&text).doc, *doc.node(), "{text:?}");
	let doc = doc_![p![em!["a", strong!["b", strike!["c"]]], strike!["d"], "e"]];
	let text = md(&doc);
	assert_eq!(parse(&text).doc, *doc.node(), "{text:?}");
}

#[test]
fn hard_breaks_in_both_styles() {
	same("foo\\\nbar", &doc_![p!["foo", br(), "bar"]]);
	same("*foo\\\nbar*", &doc_![p![em!["foo", br(), "bar"]]]);
	let two = Style { hard_break: "  ", ..style() };
	let doc = doc_![p!["foo", br(), "bar"]];
	assert_eq!(write(&strip_sources(doc.node()), &two), "foo  \nbar");
	assert_eq!(parse("foo  \nbar").doc, *doc.node());
	// A break on an empty line is a backslash (spaces alone would be blank).
	let doc = doc_![p!["a", br(), br(), "b"]];
	assert_eq!(write(&strip_sources(doc.node()), &two), "a  \n\\\nb");
	assert_eq!(parse("a  \n\\\nb").doc, *doc.node());
	// Trailing breaks are dropped; a break closes the marks ending at it.
	assert_eq!(md(&doc_![p!["a", br(), br()]]), "a");
	assert_eq!(md(&doc_![p![strong!["foo ", br()], "bar"]]), "**foo** \\\nbar");
	assert_eq!(md(&doc_![p![strong!["foo", br()]]]), "**foo**");
	// The document's own style is scanned.
	assert_eq!(parse("a  \nb").style.hard_break, "  ");
	assert_eq!(parse("a\\\nb").style.hard_break, "\\");
}

#[test]
fn links_and_images() {
	same("My [link](foo) goes to foo", &doc_![p!["My ", a!["foo"; "link"], " goes to foo"]]);
	same("Link to <https://prosemirror.net>", &doc_![p![
		"Link to ",
		a!["https://prosemirror.net"; "https://prosemirror.net"]
	]]);
	same("[foo.html](foo.html)", &doc_![p![a!["foo.html"; "foo.html"]]]);
	let titled = crate::edit::builder::mark(
		crate::edit::model::Mark::link("x.html", Some("title \"quoted\"")),
		vec!["a".into()],
	);
	same("[a](x.html \"title \\\"quoted\\\"\")", &doc_![p![titled]]);
	same("[link](http://foo.com/a_b_c)", &doc_![p![a!["http://foo.com/a_b_c"; "link"]]]);
	same("Link to *<https://prosemirror.net>*", &doc_![p!["Link to ", em![
		a!["https://prosemirror.net"; "https://prosemirror.net"]
	]]]);
	same("Here's an image: ![x](img.png)", &doc_![p!["Here's an image: ", img_of("img.png", "x")]]);
	same("<https://example.com/_file/#~anchor>", &doc_![p![
		a!["https://example.com/_file/#~anchor"; "https://example.com/_file/#~anchor"]
	]]);
	assert_eq!(md(&doc_![p!["!", a!["foo"; "text"]]]), "\\![text](foo)");
	assert_eq!(md(&doc_![p![a!["foo):"; "link"]]]), "[link](foo\\):)");
	assert_eq!(md(&doc_![p![a!["(foo"; "link"]]]), "[link](\\(foo)");
	assert_eq!(md(&doc_![p![img_of("foo):", "x")]]), "![x](foo\\):)");
	same("[a](<b c>)", &doc_![p![a!["b c"; "a"]]]);
	// Brackets in link text are references (`\[` would open math).
	same("[a &#91;b\\] c](u)", &doc_![p![a!["u"; "a [b] c"]]]);
}

#[test]
fn rules() {
	same("one two\n\n---\n\nthree", &doc_![p!["one two"], hr(), p!["three"]]);
	let star = crate::edit::builder::leaf(NodeType::HorizontalRule, Some(Attrs::Rule(b'*')));
	same("***", &doc_![star]);
}

#[test]
fn whitespace_expels_from_emphasis() {
	assert_eq!(
		md(&doc_![p![
			"Some emphasized text with",
			strong![em!["  whitespace   "]],
			"surrounding the emphasis."
		]]),
		"Some emphasized text with  ***whitespace***   surrounding the emphasis."
	);
	assert_eq!(
		md(&doc_![p!["One", em![" two ", a!["foo"; "three"], " four "], "five"]]),
		"One *two [three](foo) four* five"
	);
	assert_eq!(
		md(&doc_![p!["Text with", em![" "], "an emphasized space"]]),
		"Text with an emphasized space"
	);
	assert_eq!(md(&doc_![p![strong!["text1\ntext2"]]]), "**text1\ntext2**");
}

#[test]
fn underscores() {
	same("abc_def", &doc_![p!["abc_def"]]);
	same("abc___def", &doc_![p!["abc___def"]]);
	same("\\_abc\\_", &doc_![p!["_abc_"]]);
	same("/\\_abc\\_)", &doc_![p!["/_abc_)"]]);
	// `_` delimiters fall back to `*` inside words.
	let under = Style { em: "_", strong: "__", ..style() };
	let doc = doc_![p!["a ", em!["b"], " c", strong!["d"], "e"]];
	let text = write(&strip_sources(doc.node()), &under);
	assert_eq!(text, "a _b_ c**d**e");
	assert_eq!(parse(&text).doc, *doc.node());
	assert_eq!(parse("_a_ __b__").style.em, "_");
	assert_eq!(parse("_a_ __b__").style.strong, "__");
}

#[test]
fn literal_block_syntax_is_escaped() {
	same("\\# x", &doc_![p!["# x"]]);
	same("\\### text", &doc_![p!["### text"]]);
	same("\\###", &doc_![p!["###"]]);
	same("#hashtag", &doc_![p!["#hashtag"]]);
	same("#######", &doc_![p!["#######"]]);
	same("#\u{3000}こんにちは", &doc_![p!["#\u{3000}こんにちは"]]);
	same("# 1. foo", &doc_![h1!["1. foo"]]);
	same("+++", &doc_![p!["+++"]]);
	same("1\\. x", &doc_![p!["1. x"]]);
	same("2\\) x", &doc_![p!["2) x"]]);
	same("1.2kg", &doc_![p!["1.2kg"]]);
	same("\\- x", &doc_![p!["- x"]]);
	same("\\+ x", &doc_![p!["+ x"]]);
	same("\\> x", &doc_![p!["> x"]]);
	same("\\---", &doc_![p!["---"]]);
	same("\\*\\*\\*", &doc_![p!["***"]]);
	same("\\__\\_", &doc_![p!["___"]]);
	same("\\`\\`\\` js", &doc_![p!["``` js"]]);
	same("\\~\\~\\~", &doc_![p!["~~~"]]);
	same("\\$\\$", &doc_![p!["$$"]]);
	same("\\$x$ costs \\$5", &doc_![p!["$x$ costs $5"]]);
	same("a \\<b c> \\&amp; c & d", &doc_![p!["a <b c> &amp; c & d"]]);
	same("\\\\begin{x}", &doc_![p!["\\begin{x}"]]);
	same("[ \\] x", &doc_![p!["[ ] x"]]);
	same("https\\://x.com www\\.y.com a\\@b.com", &doc_![p!["https://x.com www.y.com a@b.com"]]);
	same("&#32; lead", &doc_![p!["  lead"]]);
	same("* 1\\. hi\n\n* x", &doc_![ul_of(b'*', false, vec![li![p!["1. hi"]], li![p!["x"]]])]);
	same("123 [0. com](foo)\n\n123 [2. 2](foo)", &doc_![p!["123 ", a!["foo"; "0. com"]], p![
		"123 ",
		a!["foo"; "2. 2"]
	]]);
	// Line starts after soft breaks: a setext underline, a list, a heading.
	same("a\n\\===\nb\n\\- c\n\\# d", &doc_![p!["a\n===\nb\n- c\n# d"]]);
	// A literal task box or callout marker.
	same("- [ \\] x", &doc_![ul![li![p!["[ ] x"]]]]);
	same("> [!NOTE\\]", &doc_![blockquote![p!["[!NOTE]"]]]);
	// Line-ending spaces stay text; an empty line does not end the paragraph.
	same("a &#32;\nb", &doc_![p!["a  \nb"]]);
	same("a\n&#10;b", &doc_![p!["a\n\nb"]]);
}

#[test]
fn empty_paragraphs_at_the_top_level() {
	same("a\n\n\n\nb", &doc_![p!["a"], p![], p!["b"]]);
	same("a\n\n\n\n\nb", &doc_![p!["a"], p![], p![], p!["b"]]);
	same("\n\na", &doc_![p![], p!["a"]]);
	same("", &doc_![p![]]);
	assert_eq!(parse("a\n\n\nb").doc, *doc_![p!["a"], p!["b"]].node(), "two empty lines separate");
	// A trailing empty paragraph's line ends.
	assert_eq!(md(&doc_![p!["a"], p![]]), "a\n\n\n");
	assert_eq!(parse("a\n\n\n").doc, *doc_![p!["a"], p![]].node());
	let parsed = parse("a\n\n\n\nb");
	assert_eq!(parsed.blocks, [0..1, 3..3, 5..6]);
}

#[test]
fn empty_paragraphs_in_quotes_and_lists() {
	same("> ", &doc_![blockquote![p![]]]);
	same("> a\n>\n>\n>\n> b", &doc_![blockquote![p!["a"], p![], p!["b"]]]);
	same("> a\n>\n>", &doc_![blockquote![p!["a"], p![]]]);
	same("> \n>\n> a", &doc_![blockquote![p![], p!["a"]]]);
	same("> [!NOTE]", &doc_![callout![CalloutKind::Note; p![]]]);
	same("> [!TIP]\n>\n>\n>\n> a", &doc_![callout![CalloutKind::Tip; p![], p!["a"]]]);
	same("- ", &doc_![ul![li![p![]]]]);
	same("- [ ] ", &doc_![ul![task![false; p![]]]]);
	same("- \n  - x", &doc_![ul![li![p![], ul![li![p!["x"]]]]]]);
	same("- a\n\n  \n\n- b", &doc_![ul_of(b'-', false, vec![li![p!["a"], p![]], li![p!["b"]]])]);
	same("- a\n\n  \n\n  b", &doc_![ul_of(b'-', false, vec![li![p!["a"], p![], p!["b"]]])]);
}

#[test]
fn tight_and_loose_lists() {
	same("- a\n- b\n  - c\n- d", &doc_![ul![li![p!["a"]], li![p!["b"], ul![li![p!["c"]]]], li![
		p!["d"]
	]]]);
	same("- a\n\n- b", &doc_![ul_of(b'-', false, vec![li![p!["a"]], li![p!["b"]]])]);
	// Blocks that can interrupt a paragraph keep a tight item tight.
	same("- a\n  ```\n  x\n  ```\n- b", &doc_![ul![li![p!["a"], pre!["x"]], li![p!["b"]]]]);
	same("- a\n  > q\n  # h\n- b", &doc_![ul![li![p!["a"], blockquote![p!["q"]], h1!["h"]], li![
		p!["b"]
	]]]);
	// A quote under a quote would join it.
	let doc = doc_![ul![li![p!["a"], blockquote![p!["q"]], blockquote![p!["r"]]]]];
	assert_eq!(md(&doc), "- a\n  > q\n\n  > r");
	assert_eq!(parse(&md(&doc)).doc.child(0).child(0).child_count(), 3, "two quotes");
	// Two lists in a row take different markers.
	let doc = doc_![ul![li![p!["a"]]], ul![li![p!["b"]]]];
	assert_eq!(md(&doc), "- a\n\n* b");
	assert_eq!(parse("- a\n\n* b").doc.child_count(), 2);
	let doc = doc_![ul![li![p!["a"]]], p![], ul![li![p!["b"]]]];
	assert_eq!(md(&doc), "- a\n\n\n\n* b");
	let doc = doc_![blockquote![ol![li![p!["a"]]], ol![li![p!["b"]]]]];
	assert_eq!(md(&doc), "> 1. a\n>\n> 1) b");
	assert_eq!(parse("> 1. a\n>\n> 1) b").doc.child(0).child_count(), 2);
}

#[test]
fn nested_prefixes() {
	same("> - a\n>   b\n>   > c\n>   > d\n> - e", &doc_![blockquote![ul![
		li![p!["a\nb"], blockquote![p!["c\nd"]]],
		li![p!["e"]]
	]]]);
	let lead = doc_![ul![li![p![], blockquote![p!["a\nb"]]]]];
	assert_eq!(parse("- > a\n  > b").doc, *lead.node());
	same("- \n  > a\n  > b", &lead);
	same("> > a\n> >\n> > b", &doc_![blockquote![blockquote![p!["a"], p!["b"]]]]);
	same("1. a\n\n   ```\n   x\n\n   y\n   ```", &doc_![ol_of(1, false, vec![li![p!["a"], pre![
		"x\n\ny"
	]]])]);
}

#[test]
fn tasks_round_trip_exactly() {
	let src = "- [ ] open\n- plain\n  - [x] nested done\n  - nested plain\n- [x] done\n  1. [ ] \
	           numbered task";
	stable(src);
	let doc = parse(src).doc;
	assert_eq!(
		doc,
		*doc_![ul![
			task![false; p!["open"]],
			li![p!["plain"], ul![task![true; p!["nested done"]], li![p!["nested plain"]]]],
			task![true; p!["done"], ol![task![false; p!["numbered task"]]]],
		]]
		.node()
	);
	assert_eq!(parse("- [X] upper").doc, *doc_![ul![task![true; p!["upper"]]]].node());
}

#[test]
fn callouts_of_every_kind() {
	for (kind, name) in [
		(CalloutKind::Note, "NOTE"),
		(CalloutKind::Tip, "TIP"),
		(CalloutKind::Important, "IMPORTANT"),
		(CalloutKind::Warning, "WARNING"),
		(CalloutKind::Caution, "CAUTION"),
	] {
		same(&format!("> [!{name}]\n> body\n>\n> - item"), &doc_![
			callout![kind; p!["body"], ul![li![p!["item"]]]]
		]);
	}
}

#[test]
fn figure_fences_are_code_blocks_with_their_info() {
	for info in ["mermaid", "svg", "obj", "gltf"] {
		let text = format!("```{info}\nbody\n```");
		same(&text, &doc_![pre_info![info; "body"]]);
	}
}

#[test]
fn svg_end_tags_do_not_close_editor_fences() {
	for (body, closer) in
		[("<svg></svg>\n\nMore text", ""), ("<svg></svg>\n<!--\n```rust\n-->", "\n```")]
	{
		let text = format!("```svg\n{body}{closer}");
		let doc = parse(&text).doc;
		assert_eq!(doc.child_count(), 1);
		assert_eq!(doc.child(0).kind(), NodeType::CodeBlock);
		assert_eq!(doc.child(0).text_content(), body);
		kept(&text);
	}
}

#[test]
fn tables() {
	same(
		"| a | b | c |\n| --- | :---: | ---: |\n| 1 | **2** | `x\\|y` |\n| p\\|q |  | 3 |",
		&table_doc(),
	);
	// Cells keep edge spaces; hard breaks are `<br>`.
	same("| h |\n| --- |\n| &#32;x&#32; |\n| a<br>b |", &doc_![table_of(&[Align::Left], vec![
		tr![th!["h"]],
		tr![td![" x "]],
		tr![td!["a", br(), "b"]]
	])]);
	// Pipes in link targets and code stay inside their cell.
	let doc = doc_![table_of(&[Align::Left], vec![tr![th!["h"]], tr![td![a!["a|b"; "l"]]]])];
	assert_eq!(md(&doc), "| h |\n| --- |\n| [l](a\\|b) |");
	assert_eq!(parse(&md(&doc)).doc, *doc.node());
	// Padded source tables are kept while unchanged.
	kept("| Left   | Right |\n|:-------|------:|\n| a      |     b |");
}

/// A table with every alignment, marks and pipes.
fn table_doc() -> Built {
	doc_![table_of(&[Align::Left, Align::Center, Align::Right], vec![
		tr![th!["a"], th!["b"], th!["c"]],
		tr![td!["1"], td![strong!["2"]], td![code!["x|y"]]],
		tr![td!["p|q"], td![], td!["3"]],
	])]
}

#[test]
fn math_and_html() {
	same("$$\nx^2\n$$", &doc_![math_block("x^2")]);
	// An empty math block (as the editor inserts it), alone or nested.
	same("$$\n$$", &doc_![math_block("")]);
	same("> $$\n> $$", &doc_![blockquote![math_block("")]]);
	same("- \n  $$\n  $$", &doc_![ul![li![p![], math_block("")]]]);
	assert_eq!(md(&doc_![math_block("  ")]), "$$\n$$");
	// Literal `$$` lines stay a paragraph.
	same("\\$\\$\n\\$\\$", &doc_![p!["$$\n$$"]]);
	same("a $x$ b", &doc_![p!["a ", inline_math("x"), " b"]]);
	same("a \\(x \\) b", &doc_![p!["a ", inline_math("x "), " b"]]);
	// `$x${b}` would not close before the `{`.
	same("a \\(x\\){b}", &doc_![p!["a ", inline_math("x"), "{b}"]]);
	use crate::edit::builder::{html, html_block, img_tag};
	same("<div>\nhi\n</div>", &doc_![html_block("<div>\nhi\n</div>")]);
	// Inline HTML is html-marked text, written back as is.
	same("a <b x=\"*\">**c**", &doc_![p!["a ", html("<b x=\"*\">"), strong!["c"]]]);
	// A block of `<img>` tags stays the HTML it is written as; one in prose
	// is its image, written back as the tag.
	let tags = "<img src=\"a.png\" width=\"50%\">\n<IMG SRC=b.png />";
	same(tags, &doc_![html_block(tags)]);
	same("a <img src='c.png' height=40px> b", &doc_![p![
		"a ",
		img_tag("<img src='c.png' height=40px>"),
		" b"
	]]);
}

#[test]
fn front_matter() {
	let text = "---\ntitle: x\n---\n\n# T\n";
	let parsed = parse(text);
	assert_eq!(parsed.doc.child(0).kind(), NodeType::FrontMatter);
	assert_eq!(parsed.doc.child(0).text_content(), "title: x");
	assert_eq!(parsed.blocks[0], 0..16);
	stable(text);
	let dots = parse("---\n...\nx");
	assert_eq!(write(&dots.doc, &dots.style), "---\n...\n\nx");
}

#[test]
fn unchanged_sources_are_reused_under_new_prefixes() {
	let parsed = parse("Some *odd*   _style_\nacross lines");
	let para = parsed.doc.child(0).clone();
	let quoted =
		NodeType::Blockquote.create(None, Fragment::from_node(para.clone()), Default::default());
	let item = NodeType::ListItem.create(None, Fragment::from_node(para), Default::default());
	let list = NodeType::BulletList.create(None, Fragment::from_node(item), Default::default());
	let doc = NodeType::Doc.create(None, Fragment::from_vec(vec![quoted, list]), Default::default());
	assert_eq!(
		write(&doc, &style()),
		"> Some *odd*   _style_\n> across lines\n\n- Some *odd*   _style_\n  across lines"
	);
	// A source that would read as a task box there is written fresh.
	let box_like = parse("[ ] x").doc.child(0).clone();
	let item = NodeType::ListItem.create(None, Fragment::from_node(box_like), Default::default());
	let list = NodeType::BulletList.create(None, Fragment::from_node(item), Default::default());
	assert_eq!(write_blocks_of(&[list]), "- [ \\] x");
}

/// `nodes` as top-level blocks.
fn write_blocks_of(nodes: &[Node]) -> String {
	let mut out = String::new();
	write_blocks(nodes, &style(), &mut out);
	out
}

#[test]
fn crlf_documents() {
	let text = "# T\r\n\r\na\r\nb\r\n\r\n- x\r\n- y\r\n";
	let parsed = parse(text);
	assert_eq!(parsed.style.eol, "\r\n");
	stable(text);
}

#[test]
fn slices() {
	let doc = doc_![p!["a ", strong!["b"]], ul![li![p!["c"]]], table_of(&[], vec![tr![td!["d"]]])];
	let node = doc.node();
	let inline = Slice::new(node.child(0).content().clone(), 0, 0);
	assert_eq!(write_slice(&inline, &style()), "a **b**");
	let items = Slice::new(node.child(1).content().clone(), 0, 0);
	assert_eq!(write_slice(&items, &style()), "- c");
	let blocks = Slice::new(
		node
			.content()
			.cut(0, node.child(0).node_size() + node.child(1).node_size()),
		0,
		0,
	);
	assert_eq!(write_slice(&blocks, &style()), "a **b**\n\n- c");
	let cells = Slice::new(node.child(2).child(0).content().clone(), 0, 0);
	assert_eq!(write_slice(&cells, &style()), "| d |\n| --- |");
}

#[test]
fn headings() {
	same("Foo\n===", &doc_![crate::edit::builder::block(
		NodeType::Heading,
		Some(Attrs::Heading { level: 1, setext: true }),
		vec!["Foo".into()],
	)]);
	same("# ", &doc_![h1![]]);
	same("###### six", &doc_![h![6; "six"]]);
	assert_eq!(md(&doc_![h1!["a #"]]), "# a \\#");
	assert_eq!(parse("# a \\#").doc, *doc_![h1!["a #"]].node());
	// A heading with a line break needs setext (levels 1–2) or `<br>`.
	assert_eq!(md(&doc_![h2!["a", br(), "b"]]), "a\\\nb\n---");
	assert_eq!(md(&doc_![h![3; "a", br(), "b"]]), "### a<br>b");
	kept("#\tTab\n\n## closed ##");
	// An ATX heading's indentation is outside its span (kept as separator).
	let parsed = parse("   ### indented");
	assert_eq!(parsed.blocks.first(), Some(&(3..15)));
}

#[test]
fn runs_report_spans_and_the_list_to_alternate() {
	let doc = doc_![p!["a"], p![], ul![li![p!["b"]]]];
	let nodes: Vec<Node> = doc.node().content().iter().cloned().collect();
	let mut out = String::from("x");
	let (spans, list) = super::write::write_run(None, &nodes, &style(), &mut out);
	assert_eq!(out, "xa\n\n\n\n- b");
	assert_eq!(spans, [1..2, 4..4, 6..9]);
	assert_eq!(list, Some((NodeType::BulletList, b'-')));
	// After a list like it, a list takes the other marker.
	let prev = ul![li![p!["z"]]].node().clone();
	let mut out = String::new();
	let (_, list) = super::write::write_run(Some(&prev), &nodes[2..], &style(), &mut out);
	assert_eq!(out, "* b");
	assert_eq!(list, Some((NodeType::BulletList, b'*')));
}

#[test]
fn fences_closed_by_their_container_are_closed_where_moved() {
	// Lifted out of its quote, the fence must not run on into what follows.
	let parsed = parse("> ```ts\n> code\n\nafter");
	let code = parsed.doc.child(0).child(0).clone();
	let after = parsed.doc.child(1).clone();
	let doc = NodeType::Doc.create(None, Fragment::from_vec(vec![code, after]), Default::default());
	let text = write(&doc, &style());
	assert_eq!(text, "```ts\ncode\n```\n\nafter");
	assert_eq!(parse(&text).doc, doc);
	// Unclosed at the document's end it stays as written, until moved.
	kept("a\n\n```ts\ncode");
	let parsed = parse("```ts\ncode");
	let mut out = String::new();
	write_blocks(&[parsed.doc.child(0).clone()], &style(), &mut out);
	assert_eq!(out, "```ts\ncode\n```");
	// Indented code after a list is written fenced.
	let indented = parse("    x").doc.child(0).clone();
	let list = ul![li![p!["a"]]].node().clone();
	let mut out = String::new();
	write_blocks(&[list, indented], &style(), &mut out);
	assert_eq!(out, "- a\n\n```\nx\n```");
}

/// The swatches (prose and code) and severity pills the parser finds in
/// `src`, as their texts in document order.
fn parser_decor(src: &str) -> (Vec<String>, Vec<crate::Severity>) {
	use crate::{Block, Cell, Inline};
	fn inl(list: &[Inline], out: &mut Vec<String>) {
		for i in list {
			match i {
				Inline::Swatch { text, .. } => out.push((*text).to_owned()),
				Inline::Code { text, swatch: Some(_), .. } => out.push(format!("`{text}`")),
				Inline::Link { content, .. }
				| Inline::Strong(content)
				| Inline::Em(content)
				| Inline::Del(content) => inl(content, out),
				_ => {},
			}
		}
	}
	fn blk(list: &[Block], out: &mut (Vec<String>, Vec<crate::Severity>)) {
		for b in list {
			match b {
				Block::Paragraph(c) | Block::Heading { content: c, .. } => inl(c, &mut out.0),
				Block::Quote(bs) | Block::Callout { blocks: bs, .. } => blk(bs, out),
				Block::List { items, .. } => items.iter().for_each(|it| blk(&it.blocks, out)),
				Block::Table { head, rows, .. } => {
					for c in head {
						inl(c, &mut out.0);
					}
					for cell in rows.iter().flatten() {
						match cell {
							Cell::Inline(c) => inl(c, &mut out.0),
							Cell::Severity { level, .. } => out.1.push(*level),
						}
					}
				},
				_ => {},
			}
		}
	}
	let mut out = (Vec::new(), Vec::new());
	blk(&crate::parse(src, &super::OPTIONS).blocks, &mut out);
	out
}

/// The same, found by the view helpers over the editor tree.
fn tree_decor(doc: &Node) -> (Vec<String>, Vec<crate::Severity>) {
	let mut out = (Vec::new(), Vec::new());
	doc.descendants(&mut |n, _, _, _| {
		if let Some(s) = super::severity(n) {
			out.1.push(s);
		}
		if n.is_text() {
			if super::code_swatch_of(n).is_some() {
				out.0.push(format!("`{}`", n.text_str()));
			} else if !n.marks().has(crate::edit::MarkType::Code) {
				for (r, _) in super::swatches(n.text_str()) {
					out.0.push(n.text_str()[r].to_owned());
				}
			}
		}
		true
	});
	out
}

#[test]
fn swatches_and_severity_pills_are_found_as_the_parser_finds_them() {
	let text = "Color #ff0000 here, `#0f0`, not #123 nor a#fff nor \
	            #12345678-1234-1234-1234-123456789abc\n\n| Sev | x |\n| - | - |\n| high | **low** \
	            |\n| Medium | LOW |\n";
	let parsed = parse(text);
	assert_eq!(tree_decor(&parsed.doc), parser_decor(text));
	assert_eq!(tree_decor(&parsed.doc).0, ["#ff0000", "`#0f0`"]);
	// Written back (fresh or with sources) byte for byte.
	assert_eq!(write(&parsed.doc, &parsed.style), text);
	let fresh = write(&strip_sources(&parsed.doc), &parsed.style);
	assert_eq!(tree_decor(&parse(&fresh).doc), parser_decor(text));
	for (name, src) in fixtures() {
		assert_eq!(tree_decor(&parse(&src).doc), parser_decor(&src), "{name}");
	}
}

#[test]
fn wikilinks_need_both_bracket_pairs_and_a_target() {
	fn found(text: &str) -> Vec<(&str, &str)> {
		super::wikilinks(text)
			.into_iter()
			.map(|l| (&text[l.range], &text[l.target]))
			.collect()
	}
	assert_eq!(found("see [[Ideas]] and [[ notes/Plan | the plan ]]."), [
		("[[Ideas]]", "Ideas"),
		("[[ notes/Plan | the plan ]]", "notes/Plan"),
	]);
	assert_eq!(found("[[[nested]]]"), [("[[nested]]", "nested")]);
	assert!(found("[[open] and [[ ]] and [[|alias]] and [[two\nlines]]").is_empty());
	assert_eq!(found("[[é]][[b]]"), [("[[é]]", "é"), ("[[b]]", "b")]);
}
