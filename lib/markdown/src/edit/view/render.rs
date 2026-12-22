//! How nodes and marks draw: the host's node views ([`NodeViews`]) and the
//! default DOM, the read-only renderer's (`stencil-kit`'s Markdown
//! builder) so `markdown.css` styles the editor exactly as it styles a
//! rendered document.

use std::{ops::Range, rc::Rc};

use stencil_ui::{Document, NodeId, Tag};

use crate::edit::model::{Attrs, Mark, MarkAttrs, MarkType, Node, NodeType};

/// A node drawn by the host ([`NodeViews::render`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeView {
	/// The element drawing the node.
	pub dom:         NodeId,
	/// Where the node's children draw, inside `dom`. `None` makes the node
	/// one unit: the view draws its content itself (a typeset formula, a
	/// diagram), and positions inside it map to its edges.
	pub content_dom: Option<NodeId>,
}

/// A highlighted range of a code block's text ([`NodeViews::highlights`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Highlight {
	/// Byte range in the block's text.
	pub range: Range<usize>,
	/// The class of the `span` drawing it.
	pub class: Rc<str>,
}

/// What the host draws itself: whatever needs `stencil-kit`.
///
/// Math typesetting, diagrams and SVG or model figures, images, code
/// highlighting, icons and the task box's toggle. Every method has a
/// default, so `PlainViews` draws everything the plain way.
pub trait NodeViews {
	/// Draws `node` (detached; the view inserts it), or `None` for the
	/// default DOM. Text is never offered.
	fn render(&mut self, ui: &mut Document, node: &Node) -> Option<NodeView> {
		let _ = (ui, node);
		None
	}

	/// Brings `view` (made by [`Self::render`] for a node of the same type)
	/// up to date with `node`; false draws it again. Its children, when it
	/// has a content element, update after it.
	fn update(&mut self, ui: &mut Document, view: &NodeView, node: &Node) -> bool {
		let _ = (ui, view, node);
		false
	}

	/// Whether [`Self::render`] would draw `node` itself, for a node the
	/// host asks about again: the view drew it the default way and its
	/// content changed, and a node of the same markup would otherwise
	/// keep its default DOM and never reach [`Self::render`]. Only hosts
	/// that claim a node by its content (an HTML block of pictures) need
	/// it; the default (never) leaves default DOM as it is. Cheap: it is
	/// asked for every changed default-drawn node.
	fn claims(&mut self, node: &Node) -> bool {
		let _ = node;
		false
	}

	/// The host's additions to `node`'s default DOM `dom`, just drawn (a
	/// callout's icon, a task box's toggle, a code block's copy button).
	/// Elements it adds must stay outside the node's content element.
	fn decorate(&mut self, ui: &mut Document, node: &Node, dom: NodeId) {
		let _ = (ui, node, dom);
	}

	/// The highlighting of code block `node`'s text (sorted, disjoint);
	/// asked whenever the block draws. Highlights arriving later redraw it
	/// with `DocView::redraw`.
	fn highlights(&mut self, node: &Node) -> Vec<Highlight> {
		let _ = node;
		Vec::new()
	}

	/// `dom`, drawn by [`Self::render`], left the document view (its
	/// element is removed by the view).
	fn destroy(&mut self, ui: &mut Document, dom: NodeId) {
		let _ = (ui, dom);
	}
}

/// Node views drawing everything the default way (formulas and HTML as
/// their source, images as their label, code unhighlighted).
#[derive(Clone, Copy, Debug, Default)]
pub struct PlainViews;

impl NodeViews for PlainViews {}

/// The text a text node of a textblock draws: its bytes, a soft line break
/// (`\n` outside code) drawn as a space so offsets match one for one.
pub(super) fn display_text(text: &str, code: bool) -> std::borrow::Cow<'_, str> {
	if code || !text.contains('\n') {
		std::borrow::Cow::Borrowed(text)
	} else {
		std::borrow::Cow::Owned(text.replace('\n', " "))
	}
}

/// The text of the trailing hack: a zero-width space, which gives an empty
/// line a line box in its block's font.
pub(super) const HACK_TEXT: &str = "\u{200b}";

/// An element of `tag` with `classes`.
fn el(ui: &mut Document, tag: Tag, classes: &[&str]) -> NodeId {
	let node = ui.create(tag);
	for class in classes {
		ui.add_class(node, class);
	}
	node
}

/// A child element of `parent`.
fn child(ui: &mut Document, parent: NodeId, tag: Tag, classes: &[&str]) -> NodeId {
	let node = el(ui, tag, classes);
	ui.append(parent, node);
	node
}

/// The default DOM of `node` (not text): its element and content element.
pub(super) fn node_dom(ui: &mut Document, node: &Node) -> (NodeId, Option<NodeId>) {
	let attrs = node.attrs();
	match node.kind() {
		NodeType::Doc => {
			let dom = el(ui, Tag::Div, &["md"]);
			(dom, Some(dom))
		},
		NodeType::Paragraph => same(el(ui, Tag::P, &[])),
		NodeType::Heading => {
			let (tag, class): (Tag, &[&str]) = match attrs.level().unwrap_or(1) {
				1 => (Tag::H1, &[]),
				2 => (Tag::H2, &[]),
				3 => (Tag::H3, &[]),
				4 => (Tag::H4, &[]),
				5 => (Tag::H4, &["h5"]),
				_ => (Tag::H4, &["h6"]),
			};
			same(el(ui, tag, class))
		},
		NodeType::Blockquote => same(el(ui, Tag::Blockquote, &[])),
		NodeType::Callout => {
			let kind = match attrs {
				Attrs::Callout(kind) => kind.class(),
				_ => "note",
			};
			let dom = el(ui, Tag::Div, &["callout", kind]);
			let icon = child(ui, dom, Tag::Span, &["co-ic"]);
			ui.set_attr(icon, "aria-hidden", "true");
			let body = child(ui, dom, Tag::Div, &["co-body"]);
			(dom, Some(body))
		},
		NodeType::CodeBlock => {
			let dom = el(ui, Tag::Div, &["code"]);
			let head = child(ui, dom, Tag::Div, &["code-head"]);
			let label = child(ui, head, Tag::Span, &[]);
			let lang = attrs.language().unwrap_or("").to_ascii_lowercase();
			ui.append_text(label, &lang);
			let pre = child(ui, dom, Tag::Pre, &[]);
			let code = child(ui, pre, Tag::Code, &[]);
			(dom, Some(code))
		},
		NodeType::FrontMatter => {
			let dom = el(ui, Tag::Div, &["code", "meta"]);
			ui.set_attr(dom, "aria-label", stencil_i18n::tr!("view.front_matter"));
			let pre = child(ui, dom, Tag::Pre, &[]);
			let code = child(ui, pre, Tag::Code, &[]);
			(dom, Some(code))
		},
		NodeType::MathBlock => {
			let dom = el(ui, Tag::Div, &["math-display"]);
			let code = child(ui, dom, Tag::Code, &[]);
			ui.append_text(code, source(attrs));
			(dom, None)
		},
		NodeType::HtmlBlock => same(el(ui, Tag::Div, &["md-html"])),
		NodeType::HorizontalRule => (el(ui, Tag::Hr, &[]), None),
		NodeType::BulletList => same(el(ui, Tag::Ul, &[])),
		NodeType::OrderedList => {
			let dom = el(ui, Tag::Ol, &[]);
			if let Attrs::OrderedList { start, .. } = attrs
				&& *start != 1
			{
				ui.set_attr(dom, "start", start.to_string());
			}
			same(dom)
		},
		NodeType::ListItem => {
			let checked = attrs.checked();
			let classes: &[&str] = match checked {
				Some(true) => &["task", "done"],
				Some(false) => &["task"],
				None => &[],
			};
			let dom = el(ui, Tag::Li, classes);
			if let Some(done) = checked {
				let cb = child(ui, dom, Tag::Span, if done { &["cb", "on"] } else { &["cb"] });
				ui.set_attr(cb, "role", "checkbox");
				ui.set_attr(cb, "aria-checked", if done { "true" } else { "false" });
			}
			let t = child(ui, dom, Tag::Span, &["li-t"]);
			(dom, Some(t))
		},
		NodeType::Table => {
			let dom = el(ui, Tag::Div, &["tbl"]);
			let table = child(ui, dom, Tag::Table, &[]);
			child(ui, table, Tag::Thead, &[]);
			child(ui, table, Tag::Tbody, &[]);
			(dom, Some(table))
		},
		NodeType::TableRow => same(el(ui, Tag::Tr, &[])),
		NodeType::TableHeader => same(el(ui, Tag::Th, &[])),
		NodeType::TableCell => same(el(ui, Tag::Td, &[])),
		NodeType::HardBreak => {
			let dom = el(ui, Tag::Span, &["br"]);
			ui.set_attr(dom, "aria-hidden", "true");
			(dom, None)
		},
		NodeType::Image => {
			let dom = el(ui, Tag::Span, &["md-img"]);
			let (alt, src, title) = match attrs {
				Attrs::Image(img) => (img.alt.as_str(), img.src.as_str(), img.title.as_deref()),
				_ => ("", "", None),
			};
			let name = if alt.is_empty() { file_name(src) } else { alt };
			ui.set_attr(dom, "role", "img");
			ui.set_attr(dom, "aria-label", name.to_owned());
			ui.set_attr(dom, "title", title.unwrap_or(src).to_owned());
			let label = child(ui, dom, Tag::Span, &["md-img-alt"]);
			ui.append_text(label, name);
			(dom, None)
		},
		NodeType::InlineMath => {
			let dom = el(ui, Tag::Span, &["math"]);
			ui.append_text(dom, source(attrs));
			(dom, None)
		},
		NodeType::Text => {
			let dom = ui.create_text(node.text_str());
			(dom, None)
		},
	}
}

/// An element that is its own content element.
const fn same(dom: NodeId) -> (NodeId, Option<NodeId>) {
	(dom, Some(dom))
}

/// The source text of math.
fn source(attrs: &Attrs) -> &str {
	match attrs {
		Attrs::Tex(s) => s,
		_ => "",
	}
}

/// The last path segment of `src`.
fn file_name(src: &str) -> &str {
	src.rsplit(['/', '\\']).next().unwrap_or(src)
}

/// The element of `mark` (its own content element).
pub(super) fn mark_dom(ui: &mut Document, mark: &Mark) -> NodeId {
	match (&mark.kind, &mark.attrs) {
		(MarkType::Link, MarkAttrs::Link { href, title }) => {
			let a = el(ui, Tag::A, &[]);
			ui.set_attr(a, "href", href.to_string());
			if let Some(title) = title {
				ui.set_attr(a, "title", title.to_string());
			}
			a
		},
		(MarkType::Link, _) => el(ui, Tag::A, &[]),
		(MarkType::Strong, _) => el(ui, Tag::Strong, &[]),
		(MarkType::Em, _) => el(ui, Tag::Em, &[]),
		(MarkType::Strike, _) => el(ui, Tag::Del, &[]),
		(MarkType::Code, _) => el(ui, Tag::Code, &[]),
		(MarkType::Html, _) => el(ui, Tag::Span, &["md-ihtml"]),
		(MarkType::Math, _) => el(ui, Tag::Span, &["md-math-src"]),
	}
}
