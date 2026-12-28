//! The HTML a README writes, read the way GitHub draws it.
//!
//! Centered logos
//! and badge rows (`<p align="center">`, `<div align="center">`), linked
//! images (`<a href><img></a>`), `<picture>`, sized `<img>`s, headings,
//! `<details>`, lists, tables, `<br>`, `<b>`, `<em>`, `<code>`, `<kbd>` and
//! the like, comments hidden.
//!
//! Only a known set of elements is read ([`ELEMENTS`]): HTML holding any
//! other tag (an agent prompt's `<instructions>`, `<script>`, `<svg>`)
//! stays its source, as the views show raw HTML. Inside an HTML block the
//! text is HTML's (entities decoded, whitespace collapsed), not Markdown, as
//! CommonMark reads it.
//!
//! - [`html_block`] reads an HTML block ([`Block::Html`]) into the [`Element`]s
//!   it draws. A block may close elements an earlier block opened and leave its
//!   own open for the blocks after it (a `<div align="center">` line, Markdown,
//!   then `</div>`): [`Markup`] counts those, so a view aligns the blocks
//!   between.
//! - [`fold`] reads the inline HTML of a paragraph's Markdown: the tags the
//!   parser left as [`Inline::Html`] pair up into links, emphasis and code
//!   around the Markdown between them.

use std::borrow::Cow;

use crate::{
	Align, Block, Cell, Inline, ListItem, inline,
	tag::{self, TagKind},
};

/// How an element draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
	/// A box of blocks (`div`, `center`, `section`, …).
	Div,
	/// `p`.
	Para,
	/// `h1`…`h6`.
	Heading(u8),
	/// `blockquote`.
	Quote,
	/// `ul` / `ol`.
	List { ordered: bool },
	/// `li`.
	Item,
	/// `table`.
	Table,
	/// `thead` / `tbody` / `tfoot`.
	Section,
	/// `tr`.
	Row,
	/// `td` / `th`.
	Cell { head: bool },
	/// `caption`.
	Caption,
	/// `pre`.
	Pre,
	/// `hr`.
	Rule,
	/// `details`.
	Details,
	/// `summary`.
	Summary,
	/// `a`.
	Link,
	/// `b` / `strong`.
	Strong,
	/// `i` / `em` / `cite` / `var` / `dfn`.
	Em,
	/// `s` / `del` / `strike`.
	Del,
	/// `code` / `kbd` / `samp` / `tt`.
	Code,
	/// `img`.
	Img,
	/// `picture`.
	Picture,
	/// `br`.
	Break,
	/// Elements drawing nothing of their own (`wbr`, a picture's `source`).
	Nothing,
	/// Inline elements drawing just their content (`span`, `sub`, `sup`, …).
	Plain,
}

impl Role {
	/// Whether it lays out as a block (closing an open `p`).
	const fn is_block(self) -> bool {
		matches!(
			self,
			Self::Div
				| Self::Para
				| Self::Heading(_)
				| Self::Quote
				| Self::List { .. }
				| Self::Item
				| Self::Table
				| Self::Section
				| Self::Row
				| Self::Cell { .. }
				| Self::Caption
				| Self::Pre
				| Self::Rule
				| Self::Details
				| Self::Summary
		)
	}

	/// Whether it takes no closing tag.
	const fn is_void(self) -> bool {
		matches!(self, Self::Img | Self::Break | Self::Rule | Self::Nothing)
	}
}

/// The elements read, by lowercase name.
const ELEMENTS: &[(&str, Role)] = &[
	("a", Role::Link),
	("abbr", Role::Plain),
	("address", Role::Div),
	("article", Role::Div),
	("aside", Role::Div),
	("b", Role::Strong),
	("big", Role::Plain),
	("blockquote", Role::Quote),
	("br", Role::Break),
	("caption", Role::Caption),
	("center", Role::Div),
	("cite", Role::Em),
	("code", Role::Code),
	("dd", Role::Div),
	("del", Role::Del),
	("details", Role::Details),
	("dfn", Role::Em),
	("div", Role::Div),
	("dl", Role::Div),
	("dt", Role::Div),
	("em", Role::Em),
	("figcaption", Role::Div),
	("figure", Role::Div),
	("font", Role::Plain),
	("footer", Role::Div),
	("h1", Role::Heading(1)),
	("h2", Role::Heading(2)),
	("h3", Role::Heading(3)),
	("h4", Role::Heading(4)),
	("h5", Role::Heading(5)),
	("h6", Role::Heading(6)),
	("header", Role::Div),
	("hgroup", Role::Div),
	("hr", Role::Rule),
	("i", Role::Em),
	("img", Role::Img),
	("ins", Role::Plain),
	("kbd", Role::Code),
	("li", Role::Item),
	("main", Role::Div),
	("mark", Role::Plain),
	("nav", Role::Div),
	("ol", Role::List { ordered: true }),
	("p", Role::Para),
	("picture", Role::Picture),
	("pre", Role::Pre),
	("q", Role::Plain),
	("s", Role::Del),
	("samp", Role::Code),
	("section", Role::Div),
	("small", Role::Plain),
	("source", Role::Nothing),
	("span", Role::Plain),
	("strike", Role::Del),
	("strong", Role::Strong),
	("sub", Role::Plain),
	("summary", Role::Summary),
	("sup", Role::Plain),
	("table", Role::Table),
	("tbody", Role::Section),
	("td", Role::Cell { head: false }),
	("tfoot", Role::Section),
	("th", Role::Cell { head: true }),
	("thead", Role::Section),
	("time", Role::Plain),
	("tr", Role::Row),
	("tt", Role::Code),
	("u", Role::Plain),
	("ul", Role::List { ordered: false }),
	("var", Role::Em),
	("wbr", Role::Nothing),
];

/// The role of element `name` (any case), when it is one read.
fn role(name: &str) -> Option<Role> {
	ELEMENTS
		.iter()
		.find(|(n, _)| n.eq_ignore_ascii_case(name))
		.map(|&(_, role)| role)
}

/// What an HTML block draws ([`html_block`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Element<'a> {
	/// A Markdown block the HTML writes: `<p>` a paragraph, `<h1>` a
	/// heading, `<hr>` a rule, `<pre>` code, `<blockquote>` a quote, `<ul>`
	/// / `<ol>` a list, `<table>` a table (whose `head` is empty when it
	/// has no header row).
	Block(Block<'a>),
	/// A box of elements (`<div>`, `<center>`, an aligned `<p>` or
	/// heading), aligned as its `align` attribute or `text-align` style
	/// says.
	Div {
		/// Its alignment, when it sets one.
		align:    Option<Align>,
		/// What it holds.
		children: Vec<Self>,
	},
	/// `<details>`: its summary line, then what it holds.
	Details {
		/// The `<summary>`'s content (empty without one).
		summary:  Vec<Inline<'a>>,
		/// Whether it starts open (its `open` attribute; GitHub's start
		/// closed). Its summary toggles it.
		open:     bool,
		/// The blocks after its block hold the rest of it, up to its
		/// `</details>` (GitHub's `<details><summary>…</summary>`, a blank
		/// line, Markdown, `</details>`): they fold with it.
		spans:    bool,
		/// What it holds.
		children: Vec<Self>,
	},
}

/// An element an HTML block leaves open for the blocks after it
/// ([`Markup::open`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Open {
	/// The alignment it sets.
	pub align:   Option<Align>,
	/// It is a `<details>` (drawn as an [`Element::Details`] whose `spans`
	/// is set): the blocks up to its closing tag fold with it.
	pub details: bool,
}

/// An HTML block as drawn ([`html_block`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Markup<'a> {
	/// Closing tags of elements an earlier block opened.
	pub closes:   usize,
	/// What the block draws.
	pub elements: Vec<Element<'a>>,
	/// The elements the block leaves open for the blocks after it,
	/// outermost first.
	pub open:     Vec<Open>,
}

impl Markup<'_> {
	/// Whether the block is whole: it closes every element it opens and
	/// none it did not.
	pub const fn is_whole(&self) -> bool {
		self.closes == 0 && self.open.is_empty()
	}
}

/// A parsed element.
struct El<'a> {
	/// Its role.
	role:     Role,
	/// Its open tag as written.
	tag:      &'a str,
	/// Its content.
	children: Vec<Node<'a>>,
}

/// A piece of parsed HTML.
enum Node<'a> {
	/// Text, entities decoded (whitespace as written).
	Text(Cow<'a, str>),
	/// An element.
	El(El<'a>),
}

/// HTML block `raw` as drawn, or `None` when it holds markup other than
/// the elements read and comments (it stays its source).
pub fn html_block(raw: &str) -> Option<Markup<'_>> {
	let mut root: Vec<Node<'_>> = Vec::new();
	let mut stack: Vec<El<'_>> = Vec::new();
	let mut closes = 0;
	let b = raw.as_bytes();
	let (mut text, mut at) = (0, 0);
	while let Some(i) = memchr::memchr(b'<', &b[at..]) {
		let lt = at + i;
		let rest = &raw[lt..];
		if let Some(len) = tag::comment_len(rest) {
			push_text(&mut root, &mut stack, &raw[text..lt]);
			at = lt + len;
			text = at;
			continue;
		}
		let Some(len) = tag::tag_len(rest) else {
			// A lone `<`: text. Declarations and the like are no README's.
			if rest.starts_with("<!") || rest.starts_with("<?") {
				return None;
			}
			at = lt + 1;
			continue;
		};
		push_text(&mut root, &mut stack, &raw[text..lt]);
		let markup = &rest[..len];
		let (kind, name) = tag::html_tag(markup)?;
		let role = role(name)?;
		match kind {
			TagKind::Close if role.is_void() => {},
			TagKind::Close => {
				if let Some(k) = stack.iter().rposition(|e| e.role == role) {
					close_to(&mut root, &mut stack, k);
				} else {
					// It closes an element of an earlier block (and
					// whatever this one left open inside it).
					close_to(&mut root, &mut stack, 0);
					closes += 1;
				}
			},
			TagKind::Open | TagKind::Empty => {
				implied_close(&mut root, &mut stack, role);
				let el = El { role, tag: markup, children: Vec::new() };
				if kind == TagKind::Empty || role.is_void() {
					push(&mut root, &mut stack, Node::El(el));
				} else {
					stack.push(el);
				}
			},
		}
		at = lt + len;
		text = at;
	}
	push_text(&mut root, &mut stack, &raw[text..]);
	let open = stack
		.iter()
		.map(|e| Open { align: align_of(e.tag), details: e.role == Role::Details })
		.collect();
	let left = !stack.is_empty();
	// What is left open draws what it holds so far.
	let mut open_details = Vec::new();
	while let Some(el) = stack.pop() {
		if el.role == Role::Details {
			open_details.push(el.tag);
		}
		push(&mut root, &mut stack, Node::El(el));
	}
	let mut elements = Vec::new();
	blocks(&root, &open_details, &mut elements);
	Some(Markup { closes, elements, open: if left { open } else { Vec::new() } })
}

/// Appends `node` to the innermost open element, or the root.
fn push<'a>(root: &mut Vec<Node<'a>>, stack: &mut [El<'a>], node: Node<'a>) {
	match stack.last_mut() {
		Some(el) => el.children.push(node),
		None => root.push(node),
	}
}

/// Appends text `s` (entities decoded) where [`push`] would.
fn push_text<'a>(root: &mut Vec<Node<'a>>, stack: &mut [El<'a>], s: &'a str) {
	if !s.is_empty() {
		push(root, stack, Node::Text(tag::decode(s)));
	}
}

/// Closes the open elements from `k` on (innermost first).
fn close_to<'a>(root: &mut Vec<Node<'a>>, stack: &mut Vec<El<'a>>, k: usize) {
	while stack.len() > k {
		let el = stack.pop().expect("longer than k");
		push(root, stack, Node::El(el));
	}
}

/// Closes what opening a `role` element ends, as HTML does: a block ends
/// an open `p`; an item, row, cell or table section ends the open one of
/// its kind (and what it holds) in the same list or table.
fn implied_close<'a>(root: &mut Vec<Node<'a>>, stack: &mut Vec<El<'a>>, role: Role) {
	if role.is_block()
		&& let Some(k) = stack.iter().rposition(|e| e.role == Role::Para)
		&& stack[k + 1..].iter().all(|e| !e.role.is_block())
	{
		close_to(root, stack, k);
	}
	let is_cell = |r: Role| matches!(r, Role::Cell { .. });
	match role {
		Role::Item => {
			close_inside(root, stack, |r| matches!(r, Role::List { .. }), |r| r == Role::Item);
		},
		Role::Row => close_inside(
			root,
			stack,
			|r| matches!(r, Role::Table | Role::Section),
			|r| r == Role::Row || is_cell(r),
		),
		Role::Cell { .. } => close_inside(
			root,
			stack,
			|r| matches!(r, Role::Row | Role::Table | Role::Section),
			is_cell,
		),
		Role::Section => close_inside(
			root,
			stack,
			|r| r == Role::Table,
			|r| matches!(r, Role::Section | Role::Row) || is_cell(r),
		),
		_ => {},
	}
}

/// Closes everything open inside the innermost open `container` element
/// (or the block) when a `sibling` element is among it.
fn close_inside<'a>(
	root: &mut Vec<Node<'a>>,
	stack: &mut Vec<El<'a>>,
	container: impl Fn(Role) -> bool,
	sibling: impl Fn(Role) -> bool,
) {
	let from = stack
		.iter()
		.rposition(|e| container(e.role))
		.map_or(0, |k| k + 1);
	if stack[from..].iter().any(|e| sibling(e.role)) {
		close_to(root, stack, from);
	}
}

/// The alignment element tag `tag` sets: its `align` attribute, else its
/// style's `text-align`; `center` for `<center>`.
fn align_of(tag: &str) -> Option<Align> {
	if tag::tag_name(tag).eq_ignore_ascii_case("center") {
		return Some(Align::Center);
	}
	let word = |s: &str| match s.trim().to_ascii_lowercase().as_str() {
		"center" | "middle" => Some(Align::Center),
		"right" | "end" => Some(Align::Right),
		"left" | "start" | "justify" => Some(Align::Left),
		_ => None,
	};
	if let Some(a) = tag::attr(tag, "align") {
		return word(&a);
	}
	let style = tag::attr(tag, "style")?;
	style.split(';').find_map(|decl| {
		let (prop, value) = decl.split_once(':')?;
		prop
			.trim()
			.eq_ignore_ascii_case("text-align")
			.then(|| word(value))
			.flatten()
	})
}

/// Appends the elements `nodes` draw: block children as their elements,
/// runs of inline content as paragraphs. `open_details`: the tags of the
/// `<details>` left open at the block's end.
fn blocks<'a>(nodes: &[Node<'a>], open_details: &[&'a str], out: &mut Vec<Element<'a>>) {
	let mut para: Vec<Inline<'a>> = Vec::new();
	for node in nodes {
		match node {
			Node::El(el) if el.role.is_block() => {
				flush(&mut para, out);
				block(el, open_details, out);
			},
			node => inline(node, &mut para),
		}
	}
	flush(&mut para, out);
}

/// Ends the paragraph `para` gathers: appended unless it draws nothing.
fn flush<'a>(para: &mut Vec<Inline<'a>>, out: &mut Vec<Element<'a>>) {
	let mut content = std::mem::take(para);
	tidy(&mut content);
	if !content.is_empty() {
		out.push(Element::Block(Block::Paragraph(content)));
	}
}

/// Appends the element(s) block element `el` draws.
fn block<'a>(el: &El<'a>, open_details: &[&'a str], out: &mut Vec<Element<'a>>) {
	let align = align_of(el.tag);
	let aligned = |e: Element<'a>| match align {
		Some(_) => Element::Div { align, children: vec![e] },
		None => e,
	};
	match el.role {
		Role::Para => {
			let content = inlines(&el.children);
			if !content.is_empty() {
				out.push(aligned(Element::Block(Block::Paragraph(content))));
			}
		},
		Role::Heading(level) => {
			let content = inlines(&el.children);
			let id = crate::block::slug(&content);
			out.push(aligned(Element::Block(Block::Heading { level, id, content })));
		},
		Role::Rule => out.push(Element::Block(Block::Rule)),
		Role::Pre => {
			let mut text = String::new();
			raw_text(&el.children, &mut text);
			let text = text.strip_prefix('\n').unwrap_or(&text);
			let text = text.strip_suffix('\n').unwrap_or(text).to_owned();
			out.push(Element::Block(Block::Code {
				lang:   "",
				text:   Cow::Owned(text),
				closed: true,
			}));
		},
		Role::Quote => {
			let mut inner = Vec::new();
			blocks(&el.children, open_details, &mut inner);
			out.push(Element::Block(Block::Quote(flat(inner))));
		},
		Role::List { ordered } => out.push(Element::Block(list(el, ordered, open_details))),
		Role::Table => {
			if let Some(table) = table(el) {
				out.push(aligned(Element::Block(table)));
			}
		},
		Role::Details => {
			let mut summary = Vec::new();
			let mut rest = Vec::new();
			for child in &el.children {
				match child {
					Node::El(s) if s.role == Role::Summary && summary.is_empty() => {
						summary = inlines(&s.children);
					},
					other => rest.push(other),
				}
			}
			let mut children = Vec::new();
			let mut para = Vec::new();
			for node in rest {
				match node {
					Node::El(e) if e.role.is_block() => {
						flush(&mut para, &mut children);
						block(e, open_details, &mut children);
					},
					node => inline(node, &mut para),
				}
			}
			flush(&mut para, &mut children);
			let spans = open_details.iter().any(|t| std::ptr::eq(*t, el.tag));
			let open = tag::attr(el.tag, "open").is_some();
			out.push(Element::Details { summary, open, spans, children });
		},
		Role::Summary => {
			let content = inlines(&el.children);
			if !content.is_empty() {
				out.push(Element::Block(Block::Paragraph(vec![Inline::Strong(content)])));
			}
		},
		// A box: an item, row, cell or caption outside its parent too.
		_ => {
			let mut children = Vec::new();
			blocks(&el.children, open_details, &mut children);
			if !children.is_empty() {
				out.push(Element::Div { align, children });
			}
		},
	}
}

/// `elements` as plain blocks (inside a list item or quote): boxes give
/// their blocks, unaligned; details their summary in bold, then theirs.
fn flat(elements: Vec<Element<'_>>) -> Vec<Block<'_>> {
	let mut out = Vec::new();
	for e in elements {
		match e {
			Element::Block(b) => out.push(b),
			Element::Div { children, .. } => out.extend(flat(children)),
			Element::Details { summary, children, .. } => {
				if !summary.is_empty() {
					out.push(Block::Paragraph(vec![Inline::Strong(summary)]));
				}
				out.extend(flat(children));
			},
		}
	}
	out
}

/// The list `el` (`<ul>` / `<ol>`) draws: each `<li>` an item (other
/// content its own item).
fn list<'a>(el: &El<'a>, ordered: bool, open_details: &[&'a str]) -> Block<'a> {
	let start = ordered.then(|| {
		tag::attr(el.tag, "start")
			.and_then(|s| s.trim().parse::<u64>().ok())
			.unwrap_or(1)
	});
	let mut items = Vec::new();
	for child in &el.children {
		let mut inner = Vec::new();
		match child {
			Node::Text(t) if t.trim_ascii().is_empty() => continue,
			Node::El(li) if li.role == Role::Item => blocks(&li.children, open_details, &mut inner),
			other => blocks(std::slice::from_ref(other), open_details, &mut inner),
		}
		items.push(ListItem { task: None, blocks: flat(inner) });
	}
	Block::List { start, tight: true, tasks: false, items }
}

/// The table `el` draws: a header row when the first row is in `<thead>`
/// or all `<th>`, every row as wide as the widest, each column aligned as
/// its first aligned cell; `None` without rows.
fn table<'a>(el: &El<'a>) -> Option<Block<'a>> {
	/// A row's cells: whether each is a `<th>`, its alignment and content.
	type Row<'s> = Vec<(bool, Option<Align>, Vec<Inline<'s>>)>;
	fn rows<'s>(nodes: &[Node<'s>], head: bool, out: &mut Vec<(bool, Row<'s>)>) {
		for node in nodes {
			let Node::El(el) = node else {
				continue;
			};
			match el.role {
				Role::Section => {
					let thead = tag::tag_name(el.tag).eq_ignore_ascii_case("thead");
					rows(&el.children, thead, out);
				},
				Role::Row => {
					let cells = el
						.children
						.iter()
						.filter_map(|c| match c {
							Node::El(cell) => match cell.role {
								Role::Cell { head } => {
									Some((head, align_of(cell.tag), cell_content(&cell.children)))
								},
								_ => None,
							},
							Node::Text(_) => None,
						})
						.collect();
					out.push((head, cells));
				},
				_ => {},
			}
		}
	}
	let mut all = Vec::new();
	rows(&el.children, false, &mut all);
	let width = all.iter().map(|(_, r)| r.len()).max().filter(|&w| w > 0)?;
	let mut align = vec![None; width];
	for (_, row) in &all {
		for (k, (_, a, _)) in row.iter().enumerate() {
			if align[k].is_none() {
				align[k] = *a;
			}
		}
	}
	let mut all = all.into_iter();
	let header = all
		.as_slice()
		.first()
		.is_some_and(|(thead, row)| *thead || row.iter().all(|(th, ..)| *th));
	let head = if header {
		let (_, row) = all.next().expect("first row");
		let mut cells: Vec<_> = row.into_iter().map(|(.., c)| c).collect();
		cells.resize_with(width, Vec::new);
		cells
	} else {
		Vec::new()
	};
	let rows = all
		.map(|(_, row)| {
			let mut cells: Vec<_> = row.into_iter().map(|(.., c)| Cell::Inline(c)).collect();
			cells.resize_with(width, || Cell::Inline(Vec::new()));
			cells
		})
		.collect();
	Some(Block::Table {
		align: align.into_iter().map(Option::unwrap_or_default).collect(),
		head,
		rows,
	})
}

/// A cell's content: its inline content, its blocks one per line.
fn cell_content<'a>(nodes: &[Node<'a>]) -> Vec<Inline<'a>> {
	let mut elements = Vec::new();
	blocks(nodes, &[], &mut elements);
	let mut out = Vec::new();
	for b in flat(elements) {
		if !out.is_empty() {
			out.push(Inline::Break);
		}
		match b {
			Block::Paragraph(content) | Block::Heading { content, .. } => out.extend(content),
			Block::Code { text, .. } => {
				out.push(Inline::Code { text, path: false, swatch: None });
			},
			_ => {},
		}
	}
	out
}

/// The inline content of `nodes`, tidied ([`tidy`]).
fn inlines<'a>(nodes: &[Node<'a>]) -> Vec<Inline<'a>> {
	let mut out = Vec::new();
	for node in nodes {
		inline(node, &mut out);
	}
	tidy(&mut out);
	out
}

/// Appends the inline content `node` draws (a block element inside
/// inline content draws its content).
fn inline<'a>(node: &Node<'a>, out: &mut Vec<Inline<'a>>) {
	let el = match node {
		Node::Text(t) => {
			out.push(Inline::Text(collapse(t.clone())));
			return;
		},
		Node::El(el) => el,
	};
	let children = || {
		let mut c = Vec::new();
		for n in &el.children {
			inline(n, &mut c);
		}
		c
	};
	match el.role {
		Role::Img => out.extend(image(el.tag)),
		Role::Break => out.push(Inline::Break),
		Role::Nothing => {},
		Role::Picture => {
			let has_img = el
				.children
				.iter()
				.any(|n| matches!(n, Node::El(e) if e.role == Role::Img));
			if has_img {
				out.extend(children());
			} else {
				// No fallback `<img>`: its first source's first candidate.
				let src = el.children.iter().find_map(|n| match n {
					Node::El(e) if tag::tag_name(e.tag).eq_ignore_ascii_case("source") => {
						tag::attr(e.tag, "srcset")
					},
					_ => None,
				});
				if let Some(src) = src
					&& let Some(first) = src
						.split(',')
						.next()
						.and_then(|c| c.split_whitespace().next())
				{
					out.push(Inline::Image {
						alt:   Cow::Borrowed(""),
						src:   Cow::Owned(first.to_owned()),
						title: None,
						size:  crate::ImageSize::default(),
						tag:   None,
					});
				}
			}
		},
		Role::Link => out.extend(link(target(el.tag), children())),
		Role::Strong => out.push(Inline::Strong(edges(children()))),
		Role::Em => out.push(Inline::Em(edges(children()))),
		Role::Del => out.push(Inline::Del(edges(children()))),
		Role::Code => {
			let mut text = String::new();
			raw_text(&el.children, &mut text);
			let text = collapse(Cow::Owned(text));
			out.push(Inline::Code { text, path: false, swatch: None });
		},
		Role::Plain => out.extend(children()),
		// A block element inside inline content: its content, on its own
		// line.
		_ => {
			let content = children();
			if !content.is_empty() {
				if !out.is_empty() {
					out.push(Inline::Break);
				}
				out.extend(content);
			}
		},
	}
}

/// The image `<img>` tag `tag` shows (none without a `src`).
fn image(tag: &str) -> Option<Inline<'_>> {
	let img = tag::img(tag)?;
	Some(Inline::Image {
		alt:   img.alt,
		src:   img.src,
		title: img.title,
		size:  img.size,
		tag:   Some(Cow::Borrowed(tag)),
	})
}

/// The target and title of `<a>` tag `tag`, when it has an `href` the
/// views follow.
fn target(tag: &str) -> Option<(Cow<'_, str>, Option<Cow<'_, str>>)> {
	let href = tag::attr(tag, "href")?;
	let trimmed = href.trim();
	if trimmed.is_empty() || !inline::allowed(trimmed) {
		return None;
	}
	let href = match href {
		Cow::Borrowed(h) => Cow::Borrowed(h.trim()),
		Cow::Owned(h) => Cow::Owned(h.trim().to_owned()),
	};
	Some((href, tag::attr(tag, "title")))
}

/// What an `<a>` with `target` ([`target`]) makes of `content`: a link
/// when it has one, else just `content`.
fn link<'a>(
	target: Option<(Cow<'a, str>, Option<Cow<'a, str>>)>,
	content: Vec<Inline<'a>>,
) -> Vec<Inline<'a>> {
	let content = edges(content);
	match target {
		Some((href, title)) => {
			let internal = crate::is_artifact_path(&href);
			vec![Inline::Link { content, href, title, internal }]
		},
		None => content,
	}
}

/// `content` without the blank text at its edges when it holds an image
/// (a linked badge's `<a>\n  <img>\n</a>` underlines no spaces).
fn edges(mut content: Vec<Inline<'_>>) -> Vec<Inline<'_>> {
	if content.iter().any(|n| matches!(n, Inline::Image { .. })) {
		while content
			.first()
			.is_some_and(|n| matches!(n, Inline::Text(t) if t.trim_ascii().is_empty()))
		{
			content.remove(0);
		}
		while content
			.last()
			.is_some_and(|n| matches!(n, Inline::Text(t) if t.trim_ascii().is_empty()))
		{
			content.pop();
		}
	}
	content
}

/// Appends the text of `nodes` as written (a `<pre>`'s, a `<code>`'s).
fn raw_text(nodes: &[Node<'_>], out: &mut String) {
	for node in nodes {
		match node {
			Node::Text(t) => out.push_str(t),
			Node::El(el) if el.role == Role::Break => out.push('\n'),
			Node::El(el) => raw_text(&el.children, out),
		}
	}
}

/// `s` with each run of whitespace one space, as HTML lays out text.
fn collapse(s: Cow<'_, str>) -> Cow<'_, str> {
	let b = s.as_bytes();
	let ragged = b.iter().enumerate().any(|(i, &c)| {
		matches!(c, b'\n' | b'\r' | b'\t' | b'\x0c') || (c == b' ' && b.get(i + 1) == Some(&b' '))
	});
	if !ragged {
		return s;
	}
	let mut out = String::with_capacity(s.len());
	let mut space = false;
	for c in s.chars() {
		if c.is_ascii_whitespace() {
			if !space {
				out.push(' ');
			}
			space = true;
		} else {
			out.push(c);
			space = false;
		}
	}
	Cow::Owned(out)
}

/// Drops the spaces at the edges of a line of inline content `nodes` (its
/// ends and around its breaks), as HTML does, and the text left empty.
fn tidy(nodes: &mut Vec<Inline<'_>>) {
	let n = nodes.len();
	for i in 0..n {
		let start = i == 0 || matches!(nodes[i - 1], Inline::Break);
		let end = i + 1 == n || matches!(nodes[i + 1], Inline::Break);
		if let Inline::Text(t) = &mut nodes[i] {
			trim(t, start, end);
		}
	}
	nodes.retain(|n| !matches!(n, Inline::Text(t) if t.is_empty()));
	while nodes.first().is_some_and(|n| matches!(n, Inline::Break)) {
		nodes.remove(0);
	}
	while nodes.last().is_some_and(|n| matches!(n, Inline::Break)) {
		nodes.pop();
	}
}

/// Trims spaces off the `start` and/or `end` of `t`.
fn trim(t: &mut Cow<'_, str>, start: bool, end: bool) {
	let s: &str = t;
	let mut range = 0..s.len();
	if start {
		range.start = s.len() - s.trim_ascii_start().len();
	}
	if end {
		range.end = s.trim_ascii_end().len().max(range.start);
	}
	if range == (0..s.len()) {
		return;
	}
	let trimmed = match &*t {
		Cow::Borrowed(b) => {
			let b: &str = b;
			Cow::Borrowed(&b[range])
		},
		Cow::Owned(o) => Cow::Owned(o[range].to_owned()),
	};
	*t = trimmed;
}

/// A paragraph's inline content with its inline HTML read.
///
/// An `<a href>`
/// and its `</a>` a link around what is between them, `<b>` … `</b>`
/// strong, `<kbd>` … `</kbd>` code, `<br>` a break, comments dropped (see
/// [`ELEMENTS`]); a tag of another element, or one left unpaired, stays raw
/// HTML. `None` when `nodes` hold no raw HTML.
pub fn fold<'a>(nodes: &[Inline<'a>]) -> Option<Vec<Inline<'a>>> {
	nodes.iter().any(holds_html).then(|| fold_list(nodes))
}

/// Whether `nodes` hold inline HTML and [`fold`] reads all of it: what a
/// view draws of them shows no raw HTML.
pub fn folds(nodes: &[Inline<'_>]) -> bool {
	fold(nodes).is_some_and(|folded| !folded.iter().any(holds_html))
}

/// Whether `node` is or holds raw HTML.
fn holds_html(node: &Inline<'_>) -> bool {
	match node {
		Inline::Html(_) => true,
		Inline::Strong(c)
		| Inline::Em(c)
		| Inline::Del(c)
		| Inline::Link { content: c, .. }
		| Inline::Note { content: c, .. } => c.iter().any(holds_html),
		_ => false,
	}
}

/// [`fold`] of one list of siblings (tags pair only among siblings).
fn fold_list<'a>(nodes: &[Inline<'a>]) -> Vec<Inline<'a>> {
	let mut out: Vec<Inline<'a>> = Vec::with_capacity(nodes.len());
	// Open tags: where each stands in `out` (as raw HTML until closed),
	// its role and the tag.
	let mut open: Vec<(usize, Role, Cow<'a, str>)> = Vec::new();
	for node in nodes {
		let raw = match node {
			Inline::Html(raw) => raw,
			Inline::Strong(c) => {
				out.push(Inline::Strong(fold_list(c)));
				continue;
			},
			Inline::Em(c) => {
				out.push(Inline::Em(fold_list(c)));
				continue;
			},
			Inline::Del(c) => {
				out.push(Inline::Del(fold_list(c)));
				continue;
			},
			Inline::Link { content, href, title, internal } => {
				out.push(Inline::Link {
					content:  fold_list(content),
					href:     href.clone(),
					title:    title.clone(),
					internal: *internal,
				});
				continue;
			},
			Inline::Note { pill, tag, content, closed } => {
				out.push(Inline::Note {
					pill:    *pill,
					tag:     tag.clone(),
					content: fold_list(content),
					closed:  *closed,
				});
				continue;
			},
			other => {
				out.push(other.clone());
				continue;
			},
		};
		if tag::comment_len(raw) == Some(raw.len()) {
			continue;
		}
		let Some((kind, role)) = tag::html_tag(raw).and_then(|(k, n)| Some((k, role(n)?))) else {
			out.push(node.clone());
			continue;
		};
		match (kind, role) {
			(TagKind::Close, r) if r.is_void() => {},
			(TagKind::Close, r) => {
				let Some(k) = open.iter().rposition(|(_, o, _)| *o == r) else {
					out.push(node.clone());
					continue;
				};
				let (at, _, tag) = open.swap_remove(k);
				// Tags opened inside it and still open stay raw HTML.
				open.truncate(k);
				let content = out.split_off(at + 1);
				out.pop();
				out.extend(element(r, tag, content));
			},
			(_, Role::Break) => out.push(Inline::Break),
			(_, Role::Nothing) => {},
			// An `<img>` with a `src` is an image already: this one has none.
			(_, Role::Img) => out.push(node.clone()),
			(TagKind::Empty, _) => {},
			(TagKind::Open, r) => {
				open.push((out.len(), r, raw.clone()));
				out.push(node.clone());
			},
		}
	}
	out
}

/// What inline element `role` opened by `tag` makes of `content`.
fn element<'a>(role: Role, tag: Cow<'a, str>, content: Vec<Inline<'a>>) -> Vec<Inline<'a>> {
	match role {
		Role::Link => {
			let target = match &tag {
				Cow::Borrowed(t) => target(t),
				// Not one slice of the source (its entities decoded).
				Cow::Owned(t) => target(t).map(|(href, title)| {
					(Cow::Owned(href.into_owned()), title.map(|t| Cow::Owned(t.into_owned())))
				}),
			};
			link(target, content)
		},
		Role::Strong => vec![Inline::Strong(edges(content))],
		Role::Em => vec![Inline::Em(edges(content))],
		Role::Del => vec![Inline::Del(edges(content))],
		Role::Code => {
			let mut text = String::new();
			plain(&content, &mut text);
			vec![Inline::Code { text: Cow::Owned(text), path: false, swatch: None }]
		},
		_ => content,
	}
}

/// Appends the text `nodes` draw (a code element's).
fn plain(nodes: &[Inline<'_>], out: &mut String) {
	for node in nodes {
		match node {
			// A code element shows the original brackets and case, not a pill.
			Inline::Text(t)
			| Inline::Code { text: t, .. }
			| Inline::Html(t)
			| Inline::Pill { text: t, .. } => out.push_str(t),
			Inline::Note { tag, content, closed, .. } => {
				out.push_str(tag);
				plain(content, out);
				if *closed {
					out.push(']');
				}
			},
			Inline::Swatch { text, .. } => out.push_str(text),
			Inline::Math { tex, .. } => out.push_str(tex),
			Inline::SoftBreak | Inline::Break => out.push(' '),
			Inline::Link { content, .. }
			| Inline::Strong(content)
			| Inline::Em(content)
			| Inline::Del(content) => plain(content, out),
			Inline::Image { alt, .. } => out.push_str(alt),
		}
	}
}

#[cfg(test)]
mod tests {
	use super::{Element, Open, fold, folds, html_block};
	use crate::{Align, Block, Inline, Options, parse};

	#[test]
	fn a_centered_readme_header_draws() {
		let raw = "<p align=\"center\">\n  <a href=\"https://x.test\"><img src=\"logo.png\" \
		           width=\"128\"></a>\n</p>";
		let m = html_block(raw).expect("read");
		assert!(m.is_whole());
		let [Element::Div { align: Some(Align::Center), children }] = &m.elements[..] else {
			panic!("{:?}", m.elements);
		};
		let [Element::Block(Block::Paragraph(p))] = &children[..] else {
			panic!("{children:?}");
		};
		let [Inline::Link { content, href, .. }] = &p[..] else {
			panic!("{p:?}");
		};
		assert_eq!(href, "https://x.test");
		assert!(matches!(&content[..], [Inline::Image { src, .. }] if src == "logo.png"));
	}

	#[test]
	fn unknown_tags_stay_source_and_wrappers_span_blocks() {
		assert!(html_block("<instructions>\nhi\n</instructions>").is_none());
		let open = html_block("<div align=\"center\">").expect("read");
		let center = Open { align: Some(Align::Center), details: false };
		assert_eq!((open.closes, open.open.as_slice()), (0, &[center][..]));
		assert!(open.elements.is_empty());
		let close = html_block("</div>").expect("read");
		assert_eq!((close.closes, close.open.len()), (1, 0));
		let details = html_block("<details>\n<summary>More</summary>").expect("read");
		assert!(matches!(&details.elements[..], [Element::Details { open: false, spans: true, .. }]));
		assert_eq!(details.open, [Open { align: None, details: true }]);
	}

	#[test]
	fn inline_tags_pair_around_markdown() {
		let doc = parse("<a href=\"#x\">**Go**</a> <kbd>⌘K</kbd> <!-- c -->", &Options::default());
		let [Block::Paragraph(p)] = &doc.blocks[..] else {
			panic!();
		};
		assert!(folds(p));
		let folded = fold(p).expect("has HTML");
		assert!(
			matches!(&folded[0], Inline::Link { content, .. } if matches!(&content[..], [Inline::Strong(_)]))
		);
		assert!(
			folded
				.iter()
				.any(|n| matches!(n, Inline::Code { text, .. } if text == "⌘K"))
		);
		let doc = parse("<x-tag>hi</x-tag>", &Options::default());
		let [Block::Paragraph(p)] = &doc.blocks[..] else {
			panic!();
		};
		assert!(!folds(p));
	}
}
