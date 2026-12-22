//! `OpenDocument` Text (`.odt`, OASIS ODF) importer for the file view's
//! read-only Document mode ([`crate::DocxView`]).
//!
//! [`parse`] opens the package (a ZIP archive under [`Limits::DEFAULT`]),
//! reads `content.xml` and optional `styles.xml`, and emits clean escaped
//! Markdown into [`ImportedDoc::markdown`] with embedded pictures loaded into
//! [`ImportedDoc::media`]:
//!
//! - Headings: `text:h` (by `text:outline-level`, clamped to 1..=6) and
//!   paragraphs whose style (or `style:parent-style-name` ancestor) names a
//!   heading or title.
//! - Paragraphs and inline formatting: `text:p` and `text:span` with bold,
//!   italic, underline (`<u>…</u>`), strikethrough, inline monospace code, and
//!   hidden text (`text:display="none"`) resolved across `styles.xml` and
//!   `office:automatic-styles`, plus `text:line-break`, `text:tab`, and
//!   `text:s` (`text:c`).
//! - Lists: nested `text:list` / `text:list-item` using `text:list-style`
//!   definitions (`text:list-level-style-bullet` vs
//!   `text:list-level-style-number`, `text:start-value`,
//!   `text:continue-numbering`).
//! - Hyperlinks: `text:a` and `draw:a` (`xlink:href`).
//! - Tables: `table:table`, `table:table-header-rows`, `table:table-row`,
//!   `table:table-cell`, `table:covered-table-cell`, horizontal/vertical
//!   merges, and capped `table:number-columns-repeated` /
//!   `table:number-rows-repeated`.
//! - Pictures: `draw:frame` / `draw:image` (`xlink:href`) loaded from the ZIP
//!   archive into [`ImportedDoc::media`] with alt text from `svg:title`,
//!   `svg:desc`, or `draw:name`.

use std::{fmt::Write as _, path::Path, sync::Arc};

use quick_xml::{Reader, XmlVersion, events::Event};
use stencil_archive::{Limits, normalize_path, zip::Archive};
use stencil_filetype::FileType;
use stencil_hash::HashMap;
use stencil_markdown::{InlineMark, InlineMarks};

use crate::doc_import::{DocImporter, ImportedDoc};

/// ZIP local file header signature.
const ZIP: &[u8] = b"PK\x03\x04";
/// Most XML elements read from one part: past it the part is too large.
const MAX_ELEMENTS: usize = 4_000_000;
/// Deepest XML element nesting read from one part.
const MAX_DEPTH: usize = 512;
/// Deepest recursive walk across blocks, lists, and inline spans.
const MAX_WALK_DEPTH: usize = 128;
/// Longest `style:parent-style-name` chain followed (cycles stop here too).
const MAX_STYLE_DEPTH: usize = 16;
/// Maximum spaces emitted by a single `<text:s text:c="N"/>`.
const MAX_SPACES: usize = 256;
/// Maximum columns emitted per table row.
const MAX_TABLE_COLS: usize = 64;
/// Maximum rows emitted per table.
const MAX_TABLE_ROWS: usize = 4_096;
/// Maximum repetitions honored for a single `<table:table-row>`.
const MAX_ROW_REPEAT: usize = 64;
/// Maximum distinct embedded pictures loaded from one package.
const MAX_PICTURES: usize = 1_024;

/// Why an ODT document could not be read.
#[derive(Debug, thiserror::Error)]
pub enum OdtError {
	/// The file is not a ZIP package, or a part of it could not be read.
	#[error("{0}")]
	Package(#[from] stencil_archive::Error),
	/// The package holds no `content.xml`.
	#[error("{}", stencil_archive::Error::NotFound(String::from("content.xml")))]
	NoContent,
	/// A part's XML is malformed or exceeds parser limits.
	#[error("{}", stencil_i18n::tr!("data_docx.malformed_xml", detail = .0.as_str()))]
	Xml(String),
}

/// Checks whether `head` at `path` looks like an ODT ZIP package.
fn matches_odt(path: &Path, head: &[u8]) -> bool {
	head.starts_with(ZIP) && FileType::from_path(path) == Some(FileType::Odt)
}

/// The `OpenDocument` Text (`.odt`) importer registered in
/// [`crate::doc_import::IMPORTERS`].
pub const IMPORTER: DocImporter = DocImporter {
	kind:    FileType::Odt,
	matches: matches_odt,
	import:  |bytes| parse(bytes).map_err(|err| err.to_string()),
};

/// Reads the `OpenDocument` Text document `bytes` (an `.odt` file) into an
/// [`ImportedDoc`].
pub fn parse(bytes: &[u8]) -> Result<ImportedDoc, OdtError> {
	let _span = tracing::debug_span!("odt_parse", bytes = bytes.len()).entered();
	let archive = Archive::open_with_limits(bytes, Limits::DEFAULT)?;
	let content_entry = archive.find("content.xml").ok_or(OdtError::NoContent)?;
	let content_raw = archive.read_with_limits(content_entry, Limits::DEFAULT)?;
	let content = Tree::read(&content_raw)?;
	let styles_tree = part(&archive, "styles.xml");

	let mut fonts = FontFaces::default();
	let mut styles = Styles::default();
	let mut lists = ListStyles::default();
	if let Some(tree) = &styles_tree {
		fonts.read(tree);
		styles.read(tree, &fonts);
		lists.read(tree);
	}
	fonts.read(&content);
	styles.read(&content, &fonts);
	lists.read(&content);

	let cx = Cx { tree: &content, styles: &styles, lists: &lists };
	let mut writer = Writer::default();
	if let Some(body) = content.child(0, "body") {
		if let Some(text) = content.child(body, "text") {
			writer.blocks(&cx, text, 0);
		} else {
			writer.blocks(&cx, body, 0);
		}
	}
	writer.flush_code();

	let mut media = HashMap::default();
	for src in writer.pictures {
		let read = archive.find(&src).map(|entry| {
			archive
				.read_with_limits(entry, Limits::DEFAULT)
				.map(|raw| Arc::<[u8]>::from(raw.as_ref()))
		});
		match read {
			Some(Ok(data)) => {
				media.insert(src, data);
			},
			Some(Err(error)) => tracing::debug!(%src, %error, "cannot read an ODT picture"),
			None => tracing::debug!(%src, "an ODT picture is missing from its package"),
		}
	}

	let mut markdown = writer.out;
	if !markdown.is_empty() {
		markdown.push('\n');
	}
	Ok(ImportedDoc { markdown, media, toc: Vec::new(), attachments: Vec::new() })
}

/// Reads optional package part `path` as an XML [`Tree`]; returns `None` when
/// missing or unreadable.
fn part(archive: &Archive<'_>, path: &str) -> Option<Tree> {
	let entry = archive.find(path)?;
	let read = archive
		.read_with_limits(entry, Limits::DEFAULT)
		.map_err(OdtError::from)
		.and_then(|bytes| Tree::read(&bytes));
	match read {
		Ok(tree) => Some(tree),
		Err(error) => {
			tracing::debug!(path, %error, "cannot read an ODT part");
			None
		},
	}
}

// ---------------------------------------------------------------- XML tree

/// One element of an XML [`Tree`].
#[derive(Debug)]
struct El {
	/// Local tag name (`p` for `text:p`).
	tag:   Box<str>,
	/// Attributes by local name (`href` for `xlink:href`), values normalized.
	attrs: Vec<(Box<str>, Box<str>)>,
	/// Child elements and text in document order.
	kids:  Vec<Kid>,
}

/// One child node inside an XML [`El`].
#[derive(Debug)]
enum Kid {
	/// Child element index into [`Tree::els`].
	El(usize),
	/// Character data with entity references resolved.
	Text(String),
}

/// An XML document's elements in document order, root at index `0`.
#[derive(Debug)]
struct Tree {
	/// Every element in the part.
	els: Vec<El>,
}

impl Tree {
	/// Parses UTF-8 XML `bytes` (allowing a leading UTF-8 BOM) with element and
	/// nesting limits.
	fn read(bytes: &[u8]) -> Result<Self, OdtError> {
		let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
		let text = std::str::from_utf8(bytes)
			.map_err(|_| OdtError::Xml(stencil_i18n::tr!("data_docx.not_utf8").into_owned()))?;
		let mut reader = Reader::from_str(text);
		let mut els: Vec<El> = Vec::new();
		let mut open: Vec<usize> = Vec::new();
		loop {
			let event = reader
				.read_event()
				.map_err(|error| OdtError::Xml(error.to_string()))?;
			let (start, empty) = match &event {
				Event::Start(start) => (start, false),
				Event::Empty(start) => (start, true),
				Event::End(_) => {
					open.pop();
					continue;
				},
				Event::Text(text) => {
					push_text(&mut els, &open, &text.xml10_content());
					continue;
				},
				Event::CData(text) => {
					push_text(&mut els, &open, &text.xml10_content());
					continue;
				},
				Event::GeneralRef(reference) => {
					let resolved = match reference.resolve_char_ref() {
						Ok(Some(ch)) => Some(ch),
						Ok(None) => match reference.xml10_content().as_ref() {
							"amp" => Some('&'),
							"lt" => Some('<'),
							"gt" => Some('>'),
							"apos" => Some('\''),
							"quot" => Some('"'),
							_ => None,
						},
						Err(_) => None,
					};
					if let Some(ch) = resolved {
						push_text(&mut els, &open, ch.encode_utf8(&mut [0; 4]));
					}
					continue;
				},
				Event::Eof => break,
				_ => continue,
			};
			if els.len() >= MAX_ELEMENTS || open.len() >= MAX_DEPTH {
				return Err(OdtError::Xml(stencil_i18n::tr!("data_docx.part_too_large").into_owned()));
			}
			let tag = Box::from(start.local_name().as_ref());
			let attrs = start
				.attributes()
				.flatten()
				.map(|attr| {
					let key = Box::from(attr.key.local_name().as_ref());
					let value = attr
						.normalized_value(XmlVersion::Implicit1_0)
						.unwrap_or_else(|_| attr.value.clone());
					(key, Box::from(value.as_ref()))
				})
				.collect();
			let id = els.len();
			match open.last() {
				Some(&parent) => els[parent].kids.push(Kid::El(id)),
				None if id != 0 => continue,
				None => {},
			}
			els.push(El { tag, attrs, kids: Vec::new() });
			if !empty {
				open.push(id);
			}
		}
		if els.is_empty() {
			return Err(OdtError::Xml(stencil_i18n::tr!("data_docx.no_root").into_owned()));
		}
		Ok(Self { els })
	}

	/// Element `el`'s local tag name.
	fn tag(&self, el: usize) -> &str {
		&self.els[el].tag
	}

	/// Element `el`'s attribute `name` (by local name).
	fn attr(&self, el: usize, name: &str) -> Option<&str> {
		self.els[el]
			.attrs
			.iter()
			.find(|(key, _)| &**key == name)
			.map(|(_, value)| &**value)
	}

	/// Element `el`'s child elements.
	fn children(&self, el: usize) -> impl DoubleEndedIterator<Item = usize> + '_ {
		self.els[el].kids.iter().filter_map(|kid| match kid {
			Kid::El(id) => Some(*id),
			Kid::Text(_) => None,
		})
	}

	/// Element `el`'s first child element tagged `tag`.
	fn child(&self, el: usize, tag: &str) -> Option<usize> {
		self.children(el).find(|&kid| self.tag(kid) == tag)
	}

	/// All plain text directly or indirectly inside `el` (bounded by
	/// [`MAX_WALK_DEPTH`]).
	fn deep_text(&self, el: usize) -> String {
		let mut out = String::new();
		self.collect_text(el, &mut out, 0);
		out
	}

	/// Recursive helper for [`Self::deep_text`].
	fn collect_text(&self, el: usize, out: &mut String, depth: usize) {
		if depth >= MAX_WALK_DEPTH {
			return;
		}
		for kid in &self.els[el].kids {
			match kid {
				Kid::Text(text) => out.push_str(text),
				Kid::El(id) => self.collect_text(*id, out, depth + 1),
			}
		}
	}
}

/// Appends character data `text` to the currently open element, if any.
fn push_text(els: &mut [El], open: &[usize], text: &str) {
	let Some(&el) = open.last() else {
		return;
	};
	match els[el].kids.last_mut() {
		Some(Kid::Text(last)) => last.push_str(text),
		_ => els[el].kids.push(Kid::Text(text.to_owned())),
	}
}

// ------------------------------------------------------------------ styles

/// Declared font faces (`<office:font-face-decls>`): font name → monospace.
#[derive(Debug, Default)]
struct FontFaces(HashMap<String, bool>);

impl FontFaces {
	/// Collects `<style:font-face>` entries from `<office:font-face-decls>`.
	fn read(&mut self, tree: &Tree) {
		let Some(decls) = tree.child(0, "font-face-decls") else {
			return;
		};
		for el in tree
			.children(decls)
			.filter(|&id| tree.tag(id) == "font-face")
		{
			let Some(name) = tree.attr(el, "name") else {
				continue;
			};
			let mono = match tree.attr(el, "font-pitch") {
				Some(pitch) if pitch.eq_ignore_ascii_case("fixed") => true,
				Some(pitch) if pitch.eq_ignore_ascii_case("variable") => false,
				_ => {
					tree.attr(el, "font-family").is_some_and(is_monospace_font)
						|| is_monospace_font(name)
				},
			};
			self.0.insert(name.to_owned(), mono);
		}
	}
}

/// Active inline character formatting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Fmt {
	/// Bold.
	bold:      bool,
	/// Italic.
	italic:    bool,
	/// Underlined.
	underline: bool,
	/// Struck through.
	strike:    bool,
	/// Monospace / inline code.
	code:      bool,
	/// Hidden (`text:display="none"`).
	hidden:    bool,
}

impl Fmt {
	/// Overlays `over` on top of `self`.
	const fn apply(self, over: FmtOverride) -> Self {
		Self {
			bold:      match over.bold {
				Some(v) => v,
				None => self.bold,
			},
			italic:    match over.italic {
				Some(v) => v,
				None => self.italic,
			},
			underline: match over.underline {
				Some(v) => v,
				None => self.underline,
			},
			strike:    match over.strike {
				Some(v) => v,
				None => self.strike,
			},
			code:      match over.code {
				Some(v) => v,
				None => self.code,
			},
			hidden:    match over.hidden {
				Some(v) => v,
				None => self.hidden,
			},
		}
	}
}

/// Optional formatting overrides declared by a style.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct FmtOverride {
	/// Bold override.
	bold:      Option<bool>,
	/// Italic override.
	italic:    Option<bool>,
	/// Underline override.
	underline: Option<bool>,
	/// Strikethrough override.
	strike:    Option<bool>,
	/// Monospace override.
	code:      Option<bool>,
	/// Hidden override.
	hidden:    Option<bool>,
}

/// One `<style:style>` definition before parent inheritance.
#[derive(Clone, Debug, Default)]
struct Style {
	/// Display name (`style:display-name`), if given.
	display_name: String,
	/// Parent style name (`style:parent-style-name`).
	parent:       Option<String>,
	/// Associated list style (`style:list-style-name`).
	list:         Option<String>,
	/// Default outline level (`style:default-outline-level`, 1-based).
	outline:      Option<u8>,
	/// Text properties declared on this style.
	props:        FmtOverride,
}

/// Paragraph and text styles across `styles.xml` and `content.xml`.
#[derive(Debug, Default)]
struct Styles {
	/// `style:family="paragraph"` (and untyped) styles.
	para: HashMap<String, Style>,
	/// `style:family="text"` (and untyped) styles.
	text: HashMap<String, Style>,
}

impl Styles {
	/// Reads `<style:style>` definitions from `<office:styles>` and
	/// `<office:automatic-styles>`.
	fn read(&mut self, tree: &Tree, fonts: &FontFaces) {
		for container_tag in ["styles", "automatic-styles"] {
			let Some(container) = tree.child(0, container_tag) else {
				continue;
			};
			for el in tree
				.children(container)
				.filter(|&id| tree.tag(id) == "style")
			{
				let Some(name) = tree.attr(el, "name") else {
					continue;
				};
				let family = tree.attr(el, "family");
				if let Some(fam) = family
					&& fam != "paragraph"
					&& fam != "text"
				{
					continue;
				}
				let tp = tree.child(el, "text-properties");
				let style = Style {
					display_name: tree.attr(el, "display-name").unwrap_or_default().to_owned(),
					parent:       tree
						.attr(el, "parent-style-name")
						.filter(|s| !s.is_empty())
						.map(str::to_owned),
					list:         tree
						.attr(el, "list-style-name")
						.filter(|s| !s.is_empty())
						.map(str::to_owned),
					outline:      tree
						.attr(el, "default-outline-level")
						.and_then(|v| v.parse::<u8>().ok())
						.filter(|&level| level >= 1),
					props:        tp.map_or_default(|p| read_text_props(tree, p, fonts)),
				};
				match family {
					Some("paragraph") => {
						self.para.insert(name.to_owned(), style);
					},
					Some("text") => {
						self.text.insert(name.to_owned(), style);
					},
					_ => {
						self.para.insert(name.to_owned(), style.clone());
						self.text.insert(name.to_owned(), style);
					},
				}
			}
		}
	}

	/// Walks `name` and its `parent-style-name` ancestors (nearest first),
	/// capped at [`MAX_STYLE_DEPTH`].
	fn chain<'s>(
		&'s self,
		name: &'s str,
		is_text: bool,
	) -> impl Iterator<Item = (&'s str, &'s Style)> + 's {
		let (primary, fallback) = if is_text {
			(&self.text, &self.para)
		} else {
			(&self.para, &self.text)
		};
		let mut next = Some(name);
		std::iter::from_fn(move || {
			let id = next.take()?;
			let style = primary.get(id).or_else(|| fallback.get(id))?;
			next = style.parent.as_deref();
			Some((id, style))
		})
		.take(MAX_STYLE_DEPTH)
	}

	/// Resolved formatting overrides for a paragraph or text style.
	fn fmt(&self, name: &str, is_text: bool) -> FmtOverride {
		let mut out = FmtOverride::default();
		let mut found = false;
		let mut code_named = false;
		for (id, style) in self.chain(name, is_text) {
			found = true;
			out.bold = out.bold.or(style.props.bold);
			out.italic = out.italic.or(style.props.italic);
			out.underline = out.underline.or(style.props.underline);
			out.strike = out.strike.or(style.props.strike);
			out.code = out.code.or(style.props.code);
			out.hidden = out.hidden.or(style.props.hidden);
			if is_inline_code_style_name(id) || is_inline_code_style_name(&style.display_name) {
				code_named = true;
			}
		}
		if out.code.is_none() && (code_named || (!found && is_inline_code_style_name(name))) {
			out.code = Some(true);
		}
		if !found {
			let norm = normalized_style_name(name);
			if out.bold.is_none() && matches!(norm.as_str(), "strongemphasis" | "strong") {
				out.bold = Some(true);
			}
			if out.italic.is_none() && norm == "emphasis" {
				out.italic = Some(true);
			}
		}
		out
	}

	/// Heading level (1-based) implied by paragraph style `name`, if any.
	fn heading(&self, name: &str) -> Option<u8> {
		let mut found = false;
		for (id, style) in self.chain(name, false) {
			found = true;
			if let Some(level) = style.outline {
				return Some(level);
			}
			if let Some(level) = heading_named(&style.display_name).or_else(|| heading_named(id)) {
				return Some(level);
			}
		}
		if found {
			return None;
		}
		heading_named(name)
	}

	/// Associated `style:list-style-name` of paragraph style `name`.
	fn list_style<'a>(&'a self, name: &str) -> Option<&'a str> {
		let mut current = name;
		for _ in 0..MAX_STYLE_DEPTH {
			let Some(style) = self.para.get(current) else {
				break;
			};
			if let Some(list) = style.list.as_deref() {
				return Some(list);
			}
			let Some(parent) = style.parent.as_deref() else {
				break;
			};
			if parent == current {
				break;
			}
			current = parent;
		}
		None
	}

	/// Whether paragraph style `name` represents a blockquote.
	fn quote(&self, name: &str) -> bool {
		let mut found = false;
		for (id, style) in self.chain(name, false) {
			found = true;
			if is_quote_style_name(id) || is_quote_style_name(&style.display_name) {
				return true;
			}
		}
		!found && is_quote_style_name(name)
	}

	/// Whether paragraph style `name` represents a preformatted code block.
	fn preformatted(&self, name: &str) -> bool {
		let mut found = false;
		for (id, style) in self.chain(name, false) {
			found = true;
			if is_preformatted_style_name(id) || is_preformatted_style_name(&style.display_name) {
				return true;
			}
		}
		!found && is_preformatted_style_name(name)
	}
}

/// Parses formatting properties from a `<style:text-properties>` element.
fn read_text_props(tree: &Tree, el: usize, fonts: &FontFaces) -> FmtOverride {
	let bold = tree
		.attr(el, "font-weight")
		.or_else(|| tree.attr(el, "font-weight-asian"))
		.or_else(|| tree.attr(el, "font-weight-complex"))
		.and_then(parse_font_weight);
	let italic = tree
		.attr(el, "font-style")
		.or_else(|| tree.attr(el, "font-style-asian"))
		.or_else(|| tree.attr(el, "font-style-complex"))
		.and_then(parse_font_style);
	let underline = tree
		.attr(el, "text-underline-style")
		.or_else(|| tree.attr(el, "text-underline-type"))
		.map(|v| !v.eq_ignore_ascii_case("none"));
	let strike = tree
		.attr(el, "text-line-through-style")
		.or_else(|| tree.attr(el, "text-line-through-type"))
		.map(|v| !v.eq_ignore_ascii_case("none"));
	let code = match tree.attr(el, "font-pitch") {
		Some(pitch) if pitch.eq_ignore_ascii_case("fixed") => Some(true),
		Some(pitch) if pitch.eq_ignore_ascii_case("variable") => Some(false),
		_ => tree
			.attr(el, "font-name")
			.map(|font_name| {
				fonts
					.0
					.get(font_name)
					.copied()
					.unwrap_or_else(|| is_monospace_font(font_name))
			})
			.or_else(|| tree.attr(el, "font-family").map(is_monospace_font)),
	};
	let hidden = tree
		.attr(el, "display")
		.map(|v| v.eq_ignore_ascii_case("none"));
	FmtOverride { bold, italic, underline, strike, code, hidden }
}

/// Parses a `fo:font-weight` attribute value.
fn parse_font_weight(value: &str) -> Option<bool> {
	let v = value.trim();
	if v.eq_ignore_ascii_case("bold") || v.eq_ignore_ascii_case("bolder") {
		Some(true)
	} else if v.eq_ignore_ascii_case("normal") || v.eq_ignore_ascii_case("lighter") {
		Some(false)
	} else {
		v.parse::<u16>().ok().map(|weight| weight >= 600)
	}
}

/// Parses a `fo:font-style` attribute value.
fn parse_font_style(value: &str) -> Option<bool> {
	let v = value.trim();
	if v.eq_ignore_ascii_case("italic") || v.eq_ignore_ascii_case("oblique") {
		Some(true)
	} else if v.eq_ignore_ascii_case("normal") {
		Some(false)
	} else {
		None
	}
}

/// Decodes ODF's `_20_` space escape in a style name, lowercases, and removes
/// spaces/underscores for style-name matching.
fn normalized_style_name(name: &str) -> String {
	name
		.replace("_20_", " ")
		.chars()
		.filter(|ch| !ch.is_whitespace() && *ch != '_' && *ch != '-')
		.map(|ch| ch.to_ascii_lowercase())
		.collect()
}

/// Whether `name` looks like a heading or title style (`Heading_20_2`,
/// `Heading 2`, `Title`).
fn heading_named(name: &str) -> Option<u8> {
	if name.is_empty() {
		return None;
	}
	let decoded = name.replace("_20_", " ").to_ascii_lowercase();
	let trimmed = decoded.trim();
	if trimmed == "title" {
		return Some(1);
	}
	let level = trimmed.strip_prefix("heading")?.trim().parse::<u8>().ok()?;
	(1..=10).contains(&level).then_some(level)
}

/// Whether `name` names a blockquote paragraph style.
fn is_quote_style_name(name: &str) -> bool {
	if name.is_empty() {
		return false;
	}
	matches!(
		normalized_style_name(name).as_str(),
		"quotations" | "quotation" | "quote" | "blockquote" | "intensequote"
	)
}

/// Whether `name` names a preformatted code-block paragraph style.
fn is_preformatted_style_name(name: &str) -> bool {
	if name.is_empty() {
		return false;
	}
	matches!(normalized_style_name(name).as_str(), "preformattedtext" | "codeblock" | "sourcecode")
}

/// Whether `name` names an inline code character style.
fn is_inline_code_style_name(name: &str) -> bool {
	if name.is_empty() {
		return false;
	}
	matches!(
		normalized_style_name(name).as_str(),
		"sourcetext" | "teletype" | "code" | "inlinecode" | "verbatim" | "literal"
	)
}

/// Whether a font name or CSS-style font-family list names a monospace font.
fn is_monospace_font(name: &str) -> bool {
	const MONO_HINTS: &[&str] = &[
		"mono",
		"courier",
		"consolas",
		"menlo",
		"monaco",
		"inconsolata",
		"fira code",
		"firacode",
		"jetbrains",
		"source code",
		"cascadia",
		"lucida console",
		"andale",
		"hack",
		"iosevka",
		"teletype",
		"fixed",
		"terminal",
		"typewriter",
	];
	for part in name.split(',') {
		let cleaned = part.trim().trim_matches(['\'', '"']).to_ascii_lowercase();
		if MONO_HINTS.iter().any(|hint| cleaned.contains(hint)) {
			return true;
		}
	}
	false
}

/// One level of a `<text:list-style>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ListLevel {
	/// Numbered rather than bulleted.
	ordered: bool,
	/// First item's number (1 by default).
	start:   u32,
}

/// All `<text:list-style>` definitions: style name → (1-based level →
/// [`ListLevel`]).
#[derive(Debug, Default)]
struct ListStyles(HashMap<String, HashMap<u8, ListLevel>>);

impl ListStyles {
	/// Reads `<text:list-style>` definitions from `<office:styles>` and
	/// `<office:automatic-styles>`.
	fn read(&mut self, tree: &Tree) {
		for container_tag in ["styles", "automatic-styles"] {
			let Some(container) = tree.child(0, container_tag) else {
				continue;
			};
			for el in tree
				.children(container)
				.filter(|&id| tree.tag(id) == "list-style")
			{
				let Some(name) = tree.attr(el, "name") else {
					continue;
				};
				let mut levels = HashMap::default();
				for child in tree.children(el) {
					let Some(lvl) = tree.attr(child, "level").and_then(|v| v.parse::<u8>().ok()) else {
						continue;
					};
					let def = match tree.tag(child) {
						"list-level-style-bullet" | "list-level-style-image" => {
							ListLevel { ordered: false, start: 1 }
						},
						"list-level-style-number" => {
							let ordered = tree.attr(child, "num-format") != Some("");
							let start = tree
								.attr(child, "start-value")
								.and_then(|v| v.parse::<u32>().ok())
								.unwrap_or(1);
							ListLevel { ordered, start }
						},
						_ => continue,
					};
					levels.insert(lvl, def);
				}
				self.0.insert(name.to_owned(), levels);
			}
		}
	}

	/// Looks up level `depth` (1-based) of list style `name`, falling back to
	/// level 1 of the same style if `depth` is not explicitly defined.
	fn level(&self, name: &str, depth: u8) -> Option<ListLevel> {
		let levels = self.0.get(name)?;
		levels.get(&depth).or_else(|| levels.get(&1)).copied()
	}
}

// ------------------------------------------------------------------- writer

/// Shared read-only context for walking `content.xml`.
struct Cx<'a> {
	/// Parsed `content.xml`.
	tree:   &'a Tree,
	/// Combined paragraph and text styles.
	styles: &'a Styles,
	/// Combined list styles.
	lists:  &'a ListStyles,
}

/// One piece of inline content within a paragraph, heading, or table cell.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Piece {
	/// Text in one formatting, optionally inside a link.
	Text {
		/// Text content.
		text: String,
		/// Active formatting.
		fmt:  Fmt,
		/// Index into [`Inline::links`].
		link: Option<usize>,
	},
	/// Explicit non-collapsible spaces from `<text:s/>`.
	Spaces {
		/// Number of spaces (bounded by [`MAX_SPACES`]).
		count: usize,
		/// Index into [`Inline::links`].
		link:  Option<usize>,
	},
	/// Hard line break (`<text:line-break/>`).
	Break,
	/// Embedded picture (`<draw:frame>` / `<draw:image>`).
	Picture {
		/// Normalized path inside the ZIP archive.
		src:  String,
		/// Alt text.
		alt:  String,
		/// Index into [`Inline::links`], if wrapped in `<draw:a>` / `<text:a>`.
		link: Option<usize>,
	},
}

/// Inline content accumulated for one paragraph, heading, or cell paragraph.
#[derive(Debug, Default)]
struct Inline {
	/// Pieces in order.
	pieces: Vec<Piece>,
	/// Deduplicated link destinations.
	links:  Vec<String>,
}

impl Inline {
	/// Interns `url` into [`Self::links`] and returns its index.
	fn intern_link(&mut self, url: &str) -> usize {
		self.links.iter().position(|l| l == url).unwrap_or_else(|| {
			self.links.push(url.to_owned());
			self.links.len() - 1
		})
	}

	/// Appends `text` with `fmt` and optional `link`.
	fn text(&mut self, text: &str, fmt: Fmt, link: Option<&str>) {
		if text.is_empty() || fmt.hidden {
			return;
		}
		let link = link.map(|url| self.intern_link(url));
		if let Some(Piece::Text { text: last, fmt: f, link: l }) = self.pieces.last_mut()
			&& *f == fmt
			&& *l == link
		{
			last.push_str(text);
			return;
		}
		self
			.pieces
			.push(Piece::Text { text: text.to_owned(), fmt, link });
	}

	/// Appends `count` explicit spaces from `<text:s/>`.
	fn spaces(&mut self, count: usize, fmt: Fmt, link: Option<&str>) {
		if count == 0 || fmt.hidden {
			return;
		}
		let count = count.min(MAX_SPACES);
		if fmt.code {
			self.text(&" ".repeat(count), fmt, link);
			return;
		}
		let link = link.map(|url| self.intern_link(url));
		if let Some(Piece::Spaces { count: last, link: l }) = self.pieces.last_mut()
			&& *l == link
		{
			*last = last.saturating_add(count).min(MAX_SPACES);
			return;
		}
		self.pieces.push(Piece::Spaces { count, link });
	}

	/// Appends an embedded picture.
	fn picture(&mut self, src: String, alt: String, link: Option<&str>) {
		let link = link.map(|url| self.intern_link(url));
		self.pieces.push(Piece::Picture { src, alt, link });
	}

	/// Whether nothing visible is present.
	fn is_blank(&self) -> bool {
		self.pieces.iter().all(|piece| match piece {
			Piece::Text { text, .. } => text.trim().is_empty(),
			Piece::Spaces { .. } | Piece::Break => true,
			Piece::Picture { .. } => false,
		})
	}
}

/// Kind of block written last.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Last {
	/// Nothing written yet.
	#[default]
	None,
	/// A list item.
	Item,
	/// Any other block.
	Block,
}

/// Emits Markdown while walking `content.xml`.
#[derive(Debug, Default)]
struct Writer {
	/// Markdown accumulated so far.
	out:           String,
	/// Kind of last written block.
	last:          Last,
	/// Indentation widths of enclosing list items.
	list_indents:  Vec<usize>,
	/// Last counter per `(list_style, level)` for `text:continue-numbering`.
	list_counters: HashMap<(String, u8), u32>,
	/// Pending consecutive preformatted code lines.
	code_lines:    Vec<String>,
	/// Unique package picture paths referenced in order.
	pictures:      Vec<String>,
}

impl Writer {
	/// Writes all block children of `el`.
	fn blocks(&mut self, cx: &Cx<'_>, el: usize, walk_depth: usize) {
		if walk_depth >= MAX_WALK_DEPTH {
			return;
		}
		let tree = cx.tree;
		for kid in tree.children(el) {
			match tree.tag(kid) {
				"h" => self.heading(cx, kid, walk_depth + 1),
				"p" => self.paragraph(cx, kid, walk_depth + 1),
				"list" => self.list(cx, kid, None, 1, walk_depth + 1),
				"table" => self.table(cx, kid, walk_depth + 1),
				"section" | "index-body" => self.blocks(cx, kid, walk_depth + 1),
				"table-of-content" | "illustration-index" | "table-index" | "object-index"
				| "user-index" | "alphabetical-index" | "bibliography" => {
					if let Some(body) = tree.child(kid, "index-body") {
						self.blocks(cx, body, walk_depth + 1);
					}
				},
				"frame" => self.standalone_frame(cx, kid, None, walk_depth + 1),
				"a" => {
					let href = tree.attr(kid, "href").filter(|h| !h.is_empty());
					for inner in tree.children(kid) {
						if tree.tag(inner) == "frame" {
							self.standalone_frame(cx, inner, href, walk_depth + 1);
						}
					}
				},
				_ => {},
			}
		}
	}

	/// Writes a `<text:h>` heading.
	fn heading(&mut self, cx: &Cx<'_>, h: usize, walk_depth: usize) {
		let tree = cx.tree;
		let style = tree.attr(h, "style-name");
		let level = tree
			.attr(h, "outline-level")
			.and_then(|v| v.parse::<u8>().ok())
			.filter(|&n| n >= 1)
			.or_else(|| style.and_then(|s| cx.styles.heading(s)))
			.unwrap_or(1);
		let mut inline = Inline::default();
		// Headings keep explicit span formatting without duplicating
		// heading-style bold.
		self.inline_runs(cx, h, Fmt::default(), None, &mut inline, walk_depth);
		if inline.is_blank() {
			return;
		}
		self.flush_code();
		self.start(Last::Block);
		let hashes = "#".repeat(usize::from(level.clamp(1, 6)));
		let _ = write!(self.out, "{hashes} ");
		render(&mut self.out, &inline, " ", true);
	}

	/// Writes a `<text:p>` paragraph (or heading, quote, or preformatted block).
	fn paragraph(&mut self, cx: &Cx<'_>, p: usize, walk_depth: usize) {
		let tree = cx.tree;
		let style = tree.attr(p, "style-name");
		if style.is_some_and(|s| cx.styles.preformatted(s)) {
			let mut line = String::new();
			Self::preformatted_text(cx, p, &mut line, walk_depth);
			self.code_lines.push(line);
			return;
		}
		self.flush_code();
		if let Some(level) = style.and_then(|s| cx.styles.heading(s)) {
			let mut inline = Inline::default();
			self.inline_runs(cx, p, Fmt::default(), None, &mut inline, walk_depth);
			if inline.is_blank() {
				return;
			}
			self.start(Last::Block);
			let hashes = "#".repeat(usize::from(level.clamp(1, 6)));
			let _ = write!(self.out, "{hashes} ");
			render(&mut self.out, &inline, " ", true);
			return;
		}
		let base = style.map_or_default(|s| Fmt::default().apply(cx.styles.fmt(s, false)));
		let quote = style.is_some_and(|s| cx.styles.quote(s));
		let mut inline = Inline::default();
		self.inline_runs(cx, p, base, None, &mut inline, walk_depth);
		if inline.is_blank() {
			return;
		}
		self.start(Last::Block);
		if quote {
			self.out.push_str("> ");
			render(&mut self.out, &inline, "\\\n> ", true);
		} else {
			render(&mut self.out, &inline, "\\\n", true);
		}
	}

	/// Flushes any accumulated preformatted code block lines.
	fn flush_code(&mut self) {
		if self.code_lines.is_empty() {
			return;
		}
		let lines = std::mem::take(&mut self.code_lines);
		if lines.iter().all(|l| l.trim().is_empty()) {
			return;
		}
		let body = lines.join("\n");
		let fence_len = longest_backtick_run(&body).saturating_add(1).max(3);
		let fence = "`".repeat(fence_len);
		self.start(Last::Block);
		let _ = write!(self.out, "{fence}\n{body}\n{fence}");
	}

	/// Extracts verbatim text inside a preformatted paragraph.
	fn preformatted_text(cx: &Cx<'_>, el: usize, out: &mut String, walk_depth: usize) {
		if walk_depth >= MAX_WALK_DEPTH {
			return;
		}
		let tree = cx.tree;
		for kid in &tree.els[el].kids {
			match kid {
				Kid::Text(text) => out.push_str(text),
				Kid::El(id) => match tree.tag(*id) {
					"s" => {
						let count = space_count(tree, *id);
						for _ in 0..count {
							out.push(' ');
						}
					},
					"tab" => out.push('\t'),
					"line-break" => out.push('\n'),
					"note" | "annotation" | "ruby-text" => {},
					_ => Self::preformatted_text(cx, *id, out, walk_depth + 1),
				},
			}
		}
	}

	/// Writes a page-anchored `<draw:frame>` directly under a block container.
	fn standalone_frame(
		&mut self,
		cx: &Cx<'_>,
		frame: usize,
		link: Option<&str>,
		walk_depth: usize,
	) {
		if let Some((src, alt)) = self.extract_frame_image(cx, frame) {
			self.flush_code();
			let mut inline = Inline::default();
			inline.picture(src, alt, link);
			self.start(Last::Block);
			render(&mut self.out, &inline, "\\\n", true);
			return;
		}
		if let Some(tb) = cx.tree.child(frame, "text-box") {
			self.blocks(cx, tb, walk_depth + 1);
		}
	}

	/// Writes a `<text:list>` (possibly nested).
	fn list(
		&mut self,
		cx: &Cx<'_>,
		el: usize,
		inherited_style: Option<&str>,
		depth: u8,
		walk_depth: usize,
	) {
		if walk_depth >= MAX_WALK_DEPTH {
			return;
		}
		self.flush_code();
		let tree = cx.tree;
		let style_name = tree
			.attr(el, "style-name")
			.filter(|s| !s.is_empty())
			.or(inherited_style)
			.or_else(|| inferred_list_style(cx, el));
		let level = style_name
			.and_then(|s| cx.lists.level(s, depth))
			.unwrap_or(ListLevel { ordered: false, start: 1 });
		let continue_num = tree.attr(el, "continue-numbering") == Some("true");
		let key = (style_name.unwrap_or_default().to_owned(), depth);
		let mut counter = if continue_num {
			self.list_counters.get(&key).copied().unwrap_or(level.start)
		} else {
			level.start
		};

		for kid in tree.children(el) {
			match tree.tag(kid) {
				"list-item" => {
					if let Some(start) = tree
						.attr(kid, "start-value")
						.and_then(|v| v.parse::<u32>().ok())
					{
						counter = start;
					}
					let num = counter;
					counter = counter.saturating_add(1);
					self.list_item(cx, kid, style_name, depth, level.ordered, num, walk_depth + 1);
				},
				"list-header" => {
					self.blocks(cx, kid, walk_depth + 1);
				},
				_ => {},
			}
		}
		self.list_counters.insert(key, counter);
	}

	/// Writes one `<text:list-item>`.
	fn list_item(
		&mut self,
		cx: &Cx<'_>,
		item: usize,
		style_name: Option<&str>,
		depth: u8,
		ordered: bool,
		number: u32,
		walk_depth: usize,
	) {
		if walk_depth >= MAX_WALK_DEPTH {
			return;
		}
		let tree = cx.tree;
		let marker = if ordered {
			format!("{number}.")
		} else {
			String::from("-")
		};
		let indent_len: usize = self.list_indents.iter().sum();
		let mut pushed = false;
		let mut wrote_marker = false;

		for kid in tree.children(item) {
			match tree.tag(kid) {
				"p" | "h" => {
					let style = tree.attr(kid, "style-name");
					let base = if tree.tag(kid) == "h" {
						Fmt::default()
					} else {
						style.map_or_default(|s| Fmt::default().apply(cx.styles.fmt(s, false)))
					};
					let mut inline = Inline::default();
					self.inline_runs(cx, kid, base, None, &mut inline, walk_depth + 1);
					if inline.is_blank() {
						continue;
					}
					if wrote_marker {
						let content_len: usize = self.list_indents.iter().sum();
						let content = " ".repeat(content_len);
						self.out.push_str("\n\n");
						self.out.push_str(&content);
						render(&mut self.out, &inline, &format!("\\\n{content}"), true);
						self.last = Last::Item;
					} else {
						let indent = " ".repeat(indent_len);
						let marker_width = marker.len() + 1;
						let content = " ".repeat(indent_len + marker_width);
						self.start(Last::Item);
						let _ = write!(self.out, "{indent}{marker} ");
						render(&mut self.out, &inline, &format!("\\\n{content}"), true);
						if !pushed {
							self.list_indents.push(marker_width);
							pushed = true;
						}
						wrote_marker = true;
					}
				},
				"list" => {
					if !pushed {
						self.list_indents.push(2);
						pushed = true;
					}
					self.list(cx, kid, style_name, depth.saturating_add(1), walk_depth + 1);
				},
				"table" => self.table(cx, kid, walk_depth + 1),
				"section" => self.blocks(cx, kid, walk_depth + 1),
				_ => {},
			}
		}

		if pushed {
			self.list_indents.pop();
		}
	}

	/// Reads inline runs inside `el` (`text:p`, `text:h`, `text:span`,
	/// `text:a`, …) into `inline`.
	fn inline_runs(
		&mut self,
		cx: &Cx<'_>,
		el: usize,
		fmt: Fmt,
		link: Option<&str>,
		inline: &mut Inline,
		walk_depth: usize,
	) {
		if walk_depth >= MAX_WALK_DEPTH || fmt.hidden {
			return;
		}
		let tree = cx.tree;
		for kid in &tree.els[el].kids {
			match kid {
				Kid::Text(raw) => {
					let text = if fmt.code {
						clean(raw)
					} else {
						collapse_xml_ws(raw)
					};
					inline.text(&text, fmt, link);
				},
				Kid::El(id) => match tree.tag(*id) {
					"span" => {
						let next_fmt = tree
							.attr(*id, "style-name")
							.map_or(fmt, |s| fmt.apply(cx.styles.fmt(s, true)));
						self.inline_runs(cx, *id, next_fmt, link, inline, walk_depth + 1);
					},
					"a" => {
						let href = tree.attr(*id, "href").filter(|h| !h.is_empty());
						let next_fmt = tree
							.attr(*id, "style-name")
							.map_or(fmt, |s| fmt.apply(cx.styles.fmt(s, true)));
						self.inline_runs(cx, *id, next_fmt, href.or(link), inline, walk_depth + 1);
					},
					"s" => {
						inline.spaces(space_count(tree, *id), fmt, link);
					},
					"tab" => {
						inline.text(" ", fmt, link);
					},
					"line-break" => {
						inline.pieces.push(Piece::Break);
					},
					"frame" => {
						if let Some((src, alt)) = self.extract_frame_image(cx, *id) {
							inline.picture(src, alt, link);
						} else if let Some(tb) = tree.child(*id, "text-box") {
							let text = collapse_xml_ws(&tree.deep_text(tb));
							inline.text(&text, fmt, link);
						}
					},
					// Skip footnotes, annotations, ruby annotations, and empty
					// markers.
					"note" | "annotation" | "ruby-text" | "soft-page-break" | "bookmark"
					| "bookmark-start" | "bookmark-end" | "change" | "change-start" | "change-end" => {},
					// Inline fields and wrappers (e.g. `text:ruby`, `text:date`,
					// `text:page-number`, `text:meta`): walk their visible content.
					_ => {
						self.inline_runs(cx, *id, fmt, link, inline, walk_depth + 1);
					},
				},
			}
		}
	}

	/// Extracts an embedded picture `(src, alt)` from `<draw:frame>` if one is
	/// present, recording `src` in [`Self::pictures`].
	fn extract_frame_image(&mut self, cx: &Cx<'_>, frame: usize) -> Option<(String, String)> {
		let tree = cx.tree;
		let mut best: Option<String> = None;
		for child in tree.children(frame).filter(|&id| tree.tag(id) == "image") {
			let Some(href) = tree.attr(child, "href").filter(|h| !h.is_empty()) else {
				continue;
			};
			let Some(src) = package_media_path(href) else {
				continue;
			};
			if is_preferred_image(&src) {
				best = Some(src);
				break;
			}
			if best.is_none() {
				best = Some(src);
			}
		}
		let src = best?;
		let alt = [
			tree.child(frame, "title").map(|id| tree.deep_text(id)),
			tree.child(frame, "desc").map(|id| tree.deep_text(id)),
			tree.attr(frame, "name").map(str::to_owned),
		]
		.into_iter()
		.flatten()
		.find(|s| !s.trim().is_empty())
		.map_or_else(String::new, |s| clean(s.trim()));

		if !self.pictures.contains(&src) && self.pictures.len() < MAX_PICTURES {
			self.pictures.push(src.clone());
		}
		Some((src, alt))
	}

	/// Writes a `<table:table>` as a GFM table.
	fn table(&mut self, cx: &Cx<'_>, tbl: usize, walk_depth: usize) {
		self.flush_code();
		let tree = cx.tree;
		let mut row_els = Vec::new();
		collect_table_rows(tree, tbl, &mut row_els, 0);

		let mut rows: Vec<Vec<String>> = Vec::new();
		for tr in row_els {
			if rows.len() >= MAX_TABLE_ROWS {
				break;
			}
			let repeat = tree
				.attr(tr, "number-rows-repeated")
				.and_then(|v| v.parse::<usize>().ok())
				.unwrap_or(1);
			if repeat == 0 {
				continue;
			}
			let row = self.table_row(cx, tr, walk_depth + 1);
			let all_empty = row.iter().all(|c| c.is_empty());
			if all_empty && repeat > 1 {
				// Skip filler empty repeated rows (e.g. LibreOffice trailing
				// padding).
				continue;
			}
			let copies = repeat
				.min(MAX_ROW_REPEAT)
				.min(MAX_TABLE_ROWS.saturating_sub(rows.len()));
			if copies == 1 {
				rows.push(row);
			} else {
				for _ in 0..copies {
					rows.push(row.clone());
				}
			}
		}

		let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
		if columns == 0 {
			return;
		}
		self.start(Last::Block);
		for (i, row) in rows.iter().enumerate() {
			if i > 0 {
				self.out.push('\n');
			}
			self.out.push('|');
			for col in 0..columns {
				let text = row.get(col).map_or("", String::as_str);
				let _ = write!(self.out, " {text} |");
			}
			if i == 0 {
				self.out.push_str("\n|");
				for _ in 0..columns {
					self.out.push_str(" --- |");
				}
			}
		}
	}

	/// Builds the cells of one `<table:table-row>`.
	fn table_row(&mut self, cx: &Cx<'_>, tr: usize, walk_depth: usize) -> Vec<String> {
		let tree = cx.tree;
		let mut row: Vec<String> = Vec::new();
		let mut pending_covered: usize = 0;
		let mut deferred_empty: usize = 0;

		for kid in tree.children(tr) {
			if row.len() >= MAX_TABLE_COLS {
				break;
			}
			match tree.tag(kid) {
				"table-cell" => {
					flush_cells(&mut row, &mut pending_covered);
					let repeat = tree
						.attr(kid, "number-columns-repeated")
						.and_then(|v| v.parse::<usize>().ok())
						.unwrap_or(1);
					if repeat == 0 {
						continue;
					}
					let span = tree
						.attr(kid, "number-columns-spanned")
						.and_then(|v| v.parse::<usize>().ok())
						.unwrap_or(1)
						.clamp(1, MAX_TABLE_COLS);
					let text = self.table_cell(cx, kid, walk_depth + 1);
					if text.is_empty() && repeat > 1 && span == 1 {
						deferred_empty = deferred_empty.saturating_add(repeat).min(MAX_TABLE_COLS);
						continue;
					}
					flush_cells(&mut row, &mut deferred_empty);
					let remaining = MAX_TABLE_COLS.saturating_sub(row.len());
					let copies = repeat.min(remaining);
					for copy in 0..copies {
						if copy > 0 {
							flush_cells(&mut row, &mut pending_covered);
						}
						if row.len() >= MAX_TABLE_COLS {
							break;
						}
						row.push(text.clone());
						pending_covered = span.saturating_sub(1);
					}
				},
				"covered-table-cell" => {
					let repeat = tree
						.attr(kid, "number-columns-repeated")
						.and_then(|v| v.parse::<usize>().ok())
						.unwrap_or(1);
					if repeat == 0 {
						continue;
					}
					flush_cells(&mut row, &mut deferred_empty);
					let remaining = MAX_TABLE_COLS.saturating_sub(row.len());
					let count = repeat.min(remaining);
					row.extend(std::iter::repeat_n(String::new(), count));
					pending_covered = pending_covered.saturating_sub(count);
				},
				_ => {},
			}
		}
		flush_cells(&mut row, &mut pending_covered);
		row
	}

	/// Renders a `<table:table-cell>`'s paragraphs and headings on one line.
	fn table_cell(&mut self, cx: &Cx<'_>, cell: usize, walk_depth: usize) -> String {
		let tree = cx.tree;
		let mut parts = Vec::new();
		let mut stack = vec![(cell, 0usize)];
		let mut paragraphs = Vec::new();
		while let Some((el, depth)) = stack.pop() {
			if depth >= MAX_WALK_DEPTH {
				continue;
			}
			let tag = tree.tag(el);
			if tag == "p" || tag == "h" {
				paragraphs.push(el);
				continue;
			}
			if matches!(tag, "note" | "annotation") {
				continue;
			}
			for kid in tree.children(el).rev() {
				stack.push((kid, depth + 1));
			}
		}
		for p in paragraphs {
			let style = tree.attr(p, "style-name");
			let base = if tree.tag(p) == "h" {
				Fmt::default()
			} else {
				style.map_or_default(|s| Fmt::default().apply(cx.styles.fmt(s, false)))
			};
			let mut inline = Inline::default();
			self.inline_runs(cx, p, base, None, &mut inline, walk_depth + 1);
			if inline.is_blank() {
				continue;
			}
			let mut text = String::new();
			render(&mut text, &inline, " ", false);
			parts.push(text);
		}
		parts.join(" ")
	}

	/// Separates the upcoming block from the previous one: a single newline
	/// between list items, a blank line otherwise.
	fn start(&mut self, now: Last) {
		match (self.last, now) {
			(Last::None, _) => {},
			(Last::Item, Last::Item) => self.out.push('\n'),
			_ => self.out.push_str("\n\n"),
		}
		self.last = now;
	}
}

/// Pushes up to `*count` empty cells into `row` without exceeding
/// [`MAX_TABLE_COLS`], resetting `*count` to 0.
fn flush_cells(row: &mut Vec<String>, count: &mut usize) {
	if *count == 0 {
		return;
	}
	let add = (*count).min(MAX_TABLE_COLS.saturating_sub(row.len()));
	row.extend(std::iter::repeat_n(String::new(), add));
	*count = 0;
}

/// Collects `<table:table-row>` elements in document order through
/// `<table:table-header-rows>`, `<table:table-rows>`, and
/// `<table:table-row-group>`.
fn collect_table_rows(tree: &Tree, el: usize, out: &mut Vec<usize>, depth: usize) {
	if depth >= MAX_WALK_DEPTH || out.len() >= MAX_TABLE_ROWS {
		return;
	}
	for kid in tree.children(el) {
		if out.len() >= MAX_TABLE_ROWS {
			break;
		}
		match tree.tag(kid) {
			"table-row" => out.push(kid),
			"table-header-rows" | "table-rows" | "table-row-group" => {
				collect_table_rows(tree, kid, out, depth + 1);
			},
			_ => {},
		}
	}
}

/// Infers a list style from the first list item's paragraph style when
/// `<text:list>` omits `text:style-name`.
fn inferred_list_style<'a>(cx: &'a Cx<'_>, list: usize) -> Option<&'a str> {
	let tree = cx.tree;
	let item = tree.child(list, "list-item")?;
	let p = tree.child(item, "p")?;
	let p_style = tree.attr(p, "style-name")?;
	cx.styles.list_style(p_style)
}

/// Parses `text:c` on `<text:s/>` (defaults to `1`, capped at [`MAX_SPACES`]).
fn space_count(tree: &Tree, el: usize) -> usize {
	tree
		.attr(el, "c")
		.and_then(|v| v.parse::<usize>().ok())
		.unwrap_or(1)
		.min(MAX_SPACES)
}

/// Normalizes an internal archive media path from `xlink:href`; rejects
/// external URLs and path traversal (`..`).
fn package_media_path(href: &str) -> Option<String> {
	let trimmed = href.trim();
	if trimmed.is_empty() {
		return None;
	}
	// Reject scheme URLs like `http://`, `https://`, `data:`, `file:`.
	if let Some(colon) = trimmed.find(':') {
		let before = &trimmed[..colon];
		if !before.is_empty() && !before.contains(['/', '\\']) {
			return None;
		}
	}
	let norm = normalize_path(trimmed);
	if norm.is_empty()
		|| norm == ".."
		|| norm.starts_with("../")
		|| norm.contains(['<', '>', '\n', '\r'])
	{
		return None;
	}
	Some(norm)
}

/// Whether `path` has a raster/SVG image extension preferred over legacy
/// metafiles (`.svm`, `.wmf`, `.emf`).
fn is_preferred_image(path: &str) -> bool {
	FileType::from_path(Path::new(path)).is_some_and(stencil_image::is_picture_type)
}

/// Replaces control characters with spaces.
fn clean(text: &str) -> String {
	text
		.chars()
		.map(|ch| if ch.is_control() { ' ' } else { ch })
		.collect()
}

/// Collapses runs of ODF XML whitespace (` `, `\t`, `\r`, `\n`) into single
/// spaces and replaces other control characters with spaces.
fn collapse_xml_ws(text: &str) -> String {
	let mut out = String::with_capacity(text.len());
	let mut prev_ws = false;
	for ch in text.chars() {
		if matches!(ch, ' ' | '\t' | '\r' | '\n') || ch.is_control() {
			if !prev_ws {
				out.push(' ');
				prev_ws = true;
			}
		} else {
			out.push(ch);
			prev_ws = false;
		}
	}
	out
}

/// Longest contiguous run of backticks in `text`.
fn longest_backtick_run(text: &str) -> usize {
	let mut best = 0usize;
	let mut cur = 0usize;
	for byte in text.bytes() {
		if byte == b'`' {
			cur += 1;
			best = best.max(cur);
		} else {
			cur = 0;
		}
	}
	best
}

// ------------------------------------------------------------------ markdown

/// Ordering of non-code emphasis delimiters from outermost to innermost.
const MARK_ORDER: [InlineMark; 4] =
	[InlineMark::Underline, InlineMark::Strike, InlineMark::Bold, InlineMark::Italic];

/// Open emphasis stack and whitespace state while rendering an [`Inline`].
#[derive(Debug)]
struct Marks {
	/// Shared CommonMark flanking-aware delimiter stack.
	open:            InlineMarks,
	/// Pending collapsible single space from trailing text whitespace.
	pending:         bool,
	/// Pending explicit spaces from `<text:s/>`.
	explicit_spaces: usize,
	/// Whether nothing has been written on the current line yet.
	line_start:      bool,
}

impl Marks {
	/// Writes `text` in `fmt` (`in_link` suppresses `<u>`; `in_table` escapes
	/// `|` even inside code spans).
	fn text(&mut self, out: &mut String, text: &str, fmt: Fmt, in_link: bool, in_table: bool) {
		let inner = text.trim();
		if inner.is_empty() {
			self.pending |= !text.is_empty();
			return;
		}
		let needed: Vec<InlineMark> = [fmt.underline && !in_link, fmt.strike, fmt.bold, fmt.italic]
			.into_iter()
			.zip(MARK_ORDER)
			.filter_map(|(on, mark)| on.then_some(mark))
			.collect();
		self.open.close_unneeded(out, &needed);
		let lead = text.starts_with(char::is_whitespace);
		let spaces = usize::from(self.pending || lead) + self.explicit_spaces;
		if spaces > 0 && !self.line_start {
			for _ in 0..spaces.min(MAX_SPACES) {
				out.push(' ');
			}
		}
		self.pending = false;
		self.explicit_spaces = 0;
		self.open.open_needed(out, &needed);
		if fmt.code {
			write_code_span(out, inner, in_table);
		} else {
			let mut start = self.line_start && self.open.is_empty();
			escape(out, inner, &mut start);
		}
		self.open.settle(out);
		self.line_start = false;
		self.pending = text.ends_with(char::is_whitespace);
	}

	/// Closes every open delimiter.
	fn close(&mut self, out: &mut String) {
		self.open.close_all(out);
	}

	/// Settles closed emphasis delimiters against the text now in `out`.
	fn settle(&mut self, out: &mut String) {
		self.open.settle(out);
	}

	/// Emits any pending whitespace unless at the start of a line.
	fn flush(&mut self, out: &mut String) {
		let spaces = usize::from(self.pending) + self.explicit_spaces;
		if spaces > 0 && !self.line_start {
			for _ in 0..spaces.min(MAX_SPACES) {
				out.push(' ');
			}
		}
		self.pending = false;
		self.explicit_spaces = 0;
	}
}

/// Writes an inline CommonMark code span for `code`, escaping `|` when inside
/// a GFM table cell.
fn write_code_span(out: &mut String, code: &str, in_table: bool) {
	let escaped;
	let body = if in_table && code.contains('|') {
		escaped = code.replace('|', "\\|");
		escaped.as_str()
	} else {
		code
	};
	let ticks = longest_backtick_run(body) + 1;
	let pad = body.starts_with('`')
		|| body.ends_with('`')
		|| (body.starts_with(' ') && body.ends_with(' ') && body.chars().any(|c| c != ' '));
	for _ in 0..ticks {
		out.push('`');
	}
	if pad {
		out.push(' ');
	}
	out.push_str(body);
	if pad {
		out.push(' ');
	}
	for _ in 0..ticks {
		out.push('`');
	}
}

/// Renders `inline` to Markdown into `out`.
fn render(out: &mut String, inline: &Inline, brk: &str, block: bool) {
	let mut marks = Marks {
		open:            InlineMarks::default(),
		pending:         false,
		explicit_spaces: 0,
		line_start:      block,
	};
	let mut link: Option<usize> = None;
	let in_table = !block;
	for piece in trim(&inline.pieces) {
		let next = match &piece {
			Piece::Text { link, .. } | Piece::Spaces { link, .. } | Piece::Picture { link, .. } => {
				*link
			},
			Piece::Break => None,
		};
		if next != link {
			marks.close(out);
			if let Some(index) = link {
				let _ = write!(out, "]({})", destination(&inline.links[index]));
			}
			marks.flush(out);
			if next.is_some() {
				out.push('[');
				marks.line_start = false;
			}
			marks.settle(out);
			link = next;
		}
		match piece {
			Piece::Text { text, fmt, .. } => {
				marks.text(out, &text, fmt, link.is_some(), in_table);
			},
			Piece::Spaces { count, .. } => {
				marks.explicit_spaces = marks.explicit_spaces.saturating_add(count).min(MAX_SPACES);
			},
			Piece::Break => {
				marks.close(out);
				out.push_str(brk);
				marks.settle(out);
				marks.pending = false;
				marks.explicit_spaces = 0;
				marks.line_start = true;
			},
			Piece::Picture { src, alt, .. } => {
				marks.close(out);
				marks.flush(out);
				out.push_str("![");
				escape(out, &alt, &mut false);
				let _ = write!(out, "](<{src}>)");
				marks.settle(out);
				marks.line_start = false;
			},
		}
	}
	marks.close(out);
	if let Some(index) = link {
		let _ = write!(out, "]({})", destination(&inline.links[index]));
	}
	marks.settle(out);
}

/// Trims leading and trailing blank pieces and outer whitespace.
fn trim(pieces: &[Piece]) -> Vec<Piece> {
	let mut pieces = pieces.to_vec();
	let blank = |piece: &Piece| match piece {
		Piece::Break | Piece::Spaces { .. } => true,
		Piece::Text { text, .. } => text.trim().is_empty(),
		Piece::Picture { .. } => false,
	};
	while pieces.last().is_some_and(blank) {
		pieces.pop();
	}
	let lead = pieces.iter().take_while(|piece| blank(piece)).count();
	pieces.drain(..lead);
	if let Some(Piece::Text { text, .. }) = pieces.first_mut() {
		*text = text.trim_start().to_owned();
	}
	if let Some(Piece::Text { text, .. }) = pieces.last_mut() {
		*text = text.trim_end().to_owned();
	}
	pieces
}

/// Escapes characters that could parse as Markdown syntax.
fn escape(out: &mut String, text: &str, line_start: &mut bool) {
	let mut number_end = None;
	for (at, ch) in text.char_indices() {
		if std::mem::take(line_start) {
			match ch {
				'#' | '-' | '+' | '=' => out.push('\\'),
				'0'..='9' => {
					let digits = text[at..]
						.find(|c: char| !c.is_ascii_digit())
						.map_or(text.len(), |n| at + n);
					if matches!(text[digits..].chars().next(), Some('.' | ')')) {
						number_end = Some(digits);
					}
				},
				_ => {},
			}
		}
		if number_end == Some(at)
			|| matches!(
				ch,
				'\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '|' | '~' | '$' | '&' | '!'
			) {
			out.push('\\');
		}
		out.push(ch);
	}
}

/// Percent-encodes characters that cannot appear unescaped in a Markdown link
/// destination.
fn destination(url: &str) -> String {
	let mut out = String::with_capacity(url.len());
	for ch in url.chars() {
		match ch {
			' ' => out.push_str("%20"),
			'<' => out.push_str("%3C"),
			'>' => out.push_str("%3E"),
			'(' => out.push_str("%28"),
			')' => out.push_str("%29"),
			ch if ch.is_control() => {},
			ch => out.push(ch),
		}
	}
	out
}

#[cfg(test)]
mod tests {
	use stencil_archive::zip::Builder;
	use stencil_markdown::{Block, Math, Options};

	use super::*;

	/// Standard ODF XML namespace declarations for synthetic test documents.
	const NS: &str = concat!(
		r#"xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" "#,
		r#"xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" "#,
		r#"xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" "#,
		r#"xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" "#,
		r#"xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" "#,
		r#"xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0" "#,
		r#"xmlns:xlink="http://www.w3.org/1999/xlink" "#,
		r#"xmlns:svg="urn:oasis:names:tc:opendocument:xmlns:svg-compatible:1.0""#,
	);

	/// Builds a synthetic `.odt` ZIP archive with `content.xml` and optional
	/// extra entries (such as `styles.xml` and `Pictures/...`).
	fn build_odt(
		auto_styles: &str,
		font_decls: &str,
		body: &str,
		extra: &[(&str, &[u8])],
	) -> Vec<u8> {
		let content = format!(
			r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content {NS} office:version="1.2">
  <office:font-face-decls>{font_decls}</office:font-face-decls>
  <office:automatic-styles>{auto_styles}</office:automatic-styles>
  <office:body><office:text>{body}</office:text></office:body>
</office:document-content>"#,
		);
		let mut builder = Builder::new()
			.stored("mimetype", b"application/vnd.oasis.opendocument.text")
			.deflated("content.xml", content.as_bytes());
		for (name, data) in extra {
			builder = builder.deflated(name, data);
		}
		builder.finish(b"")
	}

	/// Wraps `<office:styles>` and `<office:font-face-decls>` in a `styles.xml`
	/// document.
	fn styles_xml(font_decls: &str, styles: &str, auto_styles: &str) -> Vec<u8> {
		format!(
			r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-styles {NS} office:version="1.2">
  <office:font-face-decls>{font_decls}</office:font-face-decls>
  <office:styles>{styles}</office:styles>
  <office:automatic-styles>{auto_styles}</office:automatic-styles>
</office:document-styles>"#,
		)
		.into_bytes()
	}

	#[test]
	fn headings_paragraphs_and_escaping() {
		let bytes = build_odt(
			"",
			"",
			r#"
			<text:h text:outline-level="1">Top Heading</text:h>
			<text:h text:outline-level="3">Sub Heading</text:h>
			<text:h text:outline-level="9">Deep Heading</text:h>
			<text:p>Simple paragraph.</text:p>
			<text:p># not a heading</text:p>
			<text:p>1. not a list</text:p>
			<text:p>*stars* and _under_ [x](y) &lt;b&gt;</text:p>
			"#,
			&[],
		);
		let doc = parse(&bytes).expect("odt parses");
		assert_eq!(
			doc.markdown,
			"# Top Heading\n\n### Sub Heading\n\n###### Deep Heading\n\nSimple paragraph.\n\n\\# not \
			 a heading\n\n1\\. not a list\n\n\\*stars\\* and \\_under\\_ \\[x\\](y) \\<b\\>\n"
		);
		let parsed =
			stencil_markdown::parse(&doc.markdown, &Options { math: Math::Off, ..Options::default() });
		assert_eq!(parsed.blocks.len(), 7);
		assert!(matches!(parsed.blocks[0], Block::Heading { level: 1, .. }));
		assert!(matches!(parsed.blocks[1], Block::Heading { level: 3, .. }));
		assert!(matches!(parsed.blocks[2], Block::Heading { level: 6, .. }));
		assert!(
			parsed.blocks[3..]
				.iter()
				.all(|b| matches!(b, Block::Paragraph(_)))
		);
	}

	#[test]
	fn formatting_via_automatic_and_named_styles_with_inheritance() {
		let styles = styles_xml(
			r#"<style:font-face style:name="JetBrains Mono" svg:font-family="'JetBrains Mono'" style:font-pitch="fixed"/>"#,
			r#"
			<style:style style:name="StrongBase" style:family="text">
				<style:text-properties fo:font-weight="bold"/>
			</style:style>
			<style:style style:name="StrongItalic" style:family="text" style:parent-style-name="StrongBase">
				<style:text-properties fo:font-style="italic"/>
			</style:style>
			<style:style style:name="CodeNamed" style:family="text">
				<style:text-properties style:font-name="JetBrains Mono"/>
			</style:style>
			<style:style style:name="Quotations" style:family="paragraph"/>
			<style:style style:name="Preformatted_20_Text" style:family="paragraph"/>
			<style:style style:name="CycleA" style:family="text" style:parent-style-name="CycleB">
				<style:text-properties fo:font-weight="bold"/>
			</style:style>
			<style:style style:name="CycleB" style:family="text" style:parent-style-name="CycleA"/>
			"#,
			"",
		);
		let auto = r#"
			<style:style style:name="T_unbold" style:family="text" style:parent-style-name="StrongItalic">
				<style:text-properties fo:font-weight="normal"/>
			</style:style>
			<style:style style:name="T_under" style:family="text">
				<style:text-properties style:text-underline-style="solid" style:text-underline-type="single"/>
			</style:style>
			<style:style style:name="T_strike" style:family="text">
				<style:text-properties style:text-line-through-style="solid"/>
			</style:style>
			<style:style style:name="T_mono" style:family="text">
				<style:text-properties style:font-pitch="fixed"/>
			</style:style>
			<style:style style:name="T_hidden" style:family="text">
				<style:text-properties text:display="none"/>
			</style:style>
		"#;
		let body = r#"
			<text:p>
				<text:span text:style-name="StrongBase">bold</text:span>,
				<text:span text:style-name="StrongItalic">both</text:span>,
				<text:span text:style-name="T_unbold">only italic</text:span>,
				<text:span text:style-name="T_under">underlined</text:span>,
				<text:span text:style-name="T_strike">struck</text:span>,
				<text:span text:style-name="CodeNamed">fn_a()</text:span>,
				<text:span text:style-name="T_mono">a`b</text:span>,
				<text:span text:style-name="CycleA">cyclic</text:span><text:span text:style-name="T_hidden">secret</text:span>.
			</text:p>
			<text:p text:style-name="Quotations">A quoted remark.</text:p>
			<text:p text:style-name="Preformatted_20_Text">let x = 1;</text:p>
			<text:p text:style-name="Preformatted_20_Text">let y = 2;</text:p>
		"#;
		let bytes = build_odt(auto, "", body, &[("styles.xml", &styles)]);
		let doc = parse(&bytes).expect("odt parses");
		assert_eq!(
			doc.markdown,
			"**bold**, ***both***, *only italic*, <u>underlined</u>, ~~struck~~, `fn_a()`, ``a`b``, \
			 **cyclic**.\n\n> A quoted remark.\n\n```\nlet x = 1;\nlet y = 2;\n```\n"
		);
	}

	#[test]
	fn ordered_and_unordered_nested_lists() {
		let styles = styles_xml(
			"",
			r#"
			<text:list-style style:name="Bullets">
				<text:list-level-style-bullet text:level="1" text:bullet-char="•"/>
				<text:list-level-style-number text:level="2" style:num-format="1" text:start-value="1"/>
			</text:list-style>
			<text:list-style style:name="Numbers">
				<text:list-level-style-number text:level="1" style:num-format="1" text:start-value="3"/>
				<text:list-level-style-bullet text:level="2" text:bullet-char="◦"/>
			</text:list-style>
			"#,
			"",
		);
		let body = r#"
			<text:list text:style-name="Bullets">
				<text:list-item>
					<text:p>Outer A</text:p>
					<text:list>
						<text:list-item><text:p>Sub 1</text:p></text:list-item>
						<text:list-item><text:p>Sub 2</text:p></text:list-item>
					</text:list>
				</text:list-item>
				<text:list-item><text:p>Outer B</text:p></text:list-item>
			</text:list>
			<text:p>Between lists.</text:p>
			<text:list text:style-name="Numbers">
				<text:list-item>
					<text:p>Third</text:p>
					<text:list>
						<text:list-item><text:p>Nested bullet</text:p></text:list-item>
					</text:list>
				</text:list-item>
				<text:list-item><text:p>Fourth</text:p></text:list-item>
			</text:list>
			<text:list text:style-name="Numbers" text:continue-numbering="true">
				<text:list-item><text:p>Fifth</text:p></text:list-item>
			</text:list>
		"#;
		let bytes = build_odt("", "", body, &[("styles.xml", &styles)]);
		let doc = parse(&bytes).expect("odt parses");
		assert_eq!(
			doc.markdown,
			"- Outer A\n  1. Sub 1\n  2. Sub 2\n- Outer B\n\nBetween lists.\n\n3. Third\n   - Nested \
			 bullet\n4. Fourth\n5. Fifth\n"
		);
		let parsed =
			stencil_markdown::parse(&doc.markdown, &Options { math: Math::Off, ..Options::default() });
		assert!(matches!(parsed.blocks[0], Block::List { start: None, .. }));
		assert!(matches!(parsed.blocks[1], Block::Paragraph(_)));
		assert!(matches!(parsed.blocks[2], Block::List { start: Some(3), .. }));
	}

	#[test]
	fn hyperlinks_and_line_breaks_tabs_spaces() {
		let auto = r#"
			<style:style style:name="LinkStyle" style:family="text">
				<style:text-properties style:text-underline-style="solid"/>
			</style:style>
			<style:style style:name="B" style:family="text">
				<style:text-properties fo:font-weight="bold"/>
			</style:style>
		"#;
		let body = r#"
			<text:p>See <text:a text:style-name="LinkStyle" xlink:href="https://example.com/a (1)">the <text:span text:style-name="B">docs</text:span></text:a>.</text:p>
			<text:p>Line one<text:line-break/>Line two</text:p>
			<text:p>Col1<text:tab/>Col2</text:p>
			<text:p>a<text:s text:c="3"/>b and c <text:s text:c="2"/>d and e<text:s/>f</text:p>
			<text:p>cap<text:s text:c="999999"/>end</text:p>
		"#;
		let bytes = build_odt(auto, "", body, &[]);
		let doc = parse(&bytes).expect("odt parses");
		assert!(
			doc.markdown
				.contains("See [the **docs**](https://example.com/a%20%281%29)."),
			"{}",
			doc.markdown
		);
		assert!(doc.markdown.contains("Line one\\\nLine two"), "{}", doc.markdown);
		assert!(doc.markdown.contains("Col1 Col2"), "{}", doc.markdown);
		assert!(doc.markdown.contains("a   b and c   d and e f"), "{}", doc.markdown);
		// Capped repeated spaces stay bounded at MAX_SPACES.
		let cap_line = doc.markdown.lines().last().expect("last line");
		assert!(cap_line.starts_with("cap"));
		assert!(cap_line.ends_with("end"));
		assert_eq!(cap_line.len(), "cap".len() + MAX_SPACES + "end".len());
	}

	#[test]
	fn tables_with_headers_merged_cells_and_capped_repeats() {
		let body = r#"
			<table:table table:name="Summary">
				<table:table-header-rows>
					<table:table-row>
						<table:table-cell><text:p>Region</text:p></table:table-cell>
						<table:table-cell><text:p>Q1</text:p></table:table-cell>
						<table:table-cell><text:p>Q2</text:p></table:table-cell>
					</table:table-row>
				</table:table-header-rows>
				<table:table-row>
					<table:table-cell table:number-columns-spanned="2"><text:p>Combined</text:p></table:table-cell>
					<table:covered-table-cell/>
					<table:table-cell><text:p>100</text:p></table:table-cell>
				</table:table-row>
				<table:table-row>
					<table:table-cell table:number-rows-spanned="2"><text:p>EMEA</text:p></table:table-cell>
					<table:table-cell><text:p>10</text:p></table:table-cell>
					<table:table-cell><text:p>20</text:p></table:table-cell>
					<table:table-cell table:number-columns-repeated="5000"/>
				</table:table-row>
				<table:table-row>
					<table:covered-table-cell/>
					<table:table-cell><text:p>15</text:p></table:table-cell>
					<table:table-cell><text:p>25</text:p></table:table-cell>
				</table:table-row>
				<table:table-row table:number-rows-repeated="1048576">
					<table:table-cell table:number-columns-repeated="1024"/>
				</table:table-row>
			</table:table>
		"#;
		let bytes = build_odt("", "", body, &[]);
		let doc = parse(&bytes).expect("odt parses");
		assert_eq!(
			doc.markdown,
			"| Region | Q1 | Q2 |\n\
			 | --- | --- | --- |\n\
			 | Combined |  | 100 |\n\
			 | EMEA | 10 | 20 |\n\
			 |  | 15 | 25 |\n"
		);
		let parsed =
			stencil_markdown::parse(&doc.markdown, &Options { math: Math::Off, ..Options::default() });
		assert_eq!(parsed.blocks.len(), 1);
		assert!(matches!(parsed.blocks[0], Block::Table { .. }));
	}

	#[test]
	fn table_repeat_columns_is_capped() {
		let body = r#"
			<table:table>
				<table:table-row>
					<table:table-cell table:number-columns-repeated="50000"><text:p>x</text:p></table:table-cell>
				</table:table-row>
			</table:table>
		"#;
		let bytes = build_odt("", "", body, &[]);
		let doc = parse(&bytes).expect("odt parses");
		let header = doc.markdown.lines().next().expect("header");
		assert_eq!(header.matches(" x ").count(), MAX_TABLE_COLS);
	}

	#[test]
	fn embedded_images_load_into_media() {
		let png = b"\x89PNG\r\n\x1a\nfake-png-bytes";
		let body = r#"
			<text:p>
				<draw:frame draw:name="FallbackName">
					<draw:image xlink:href="Pictures/chart.png"/>
					<svg:title>Revenue Chart</svg:title>
				</draw:frame>
			</text:p>
			<text:p>
				<draw:frame draw:name="MissingPic">
					<draw:image xlink:href="./Pictures/missing.png"/>
				</draw:frame>
			</text:p>
			<text:p>
				<draw:frame draw:name="Traversal">
					<draw:image xlink:href="../../etc/passwd"/>
				</draw:frame>
			</text:p>
		"#;
		let bytes = build_odt("", "", body, &[("Pictures/chart.png", png)]);
		let doc = parse(&bytes).expect("odt parses");
		assert_eq!(
			doc.markdown,
			"![Revenue Chart](<Pictures/chart.png>)\n\n![MissingPic](<Pictures/missing.png>)\n"
		);
		assert_eq!(doc.media.get("Pictures/chart.png").map(AsRef::as_ref), Some(png.as_slice()));
		assert!(!doc.media.contains_key("Pictures/missing.png"));
		assert!(!doc.media.contains_key("../../etc/passwd"));
	}

	#[test]
	fn rejects_corrupt_truncated_and_missing_content_without_panicking() {
		assert!(matches!(parse(b""), Err(OdtError::Package(_))));
		assert!(matches!(parse(b"not a zip at all"), Err(OdtError::Package(_))));

		let valid = build_odt("", "", "<text:p>Hello</text:p>", &[]);
		assert!(matches!(parse(&valid[..valid.len() / 2]), Err(OdtError::Package(_))));

		let no_content = Builder::new()
			.stored("mimetype", b"application/vnd.oasis.opendocument.text")
			.finish(b"");
		assert!(matches!(parse(&no_content), Err(OdtError::NoContent)));

		let bad_xml = Builder::new()
			.deflated("content.xml", b"<office:document-content><unclosed")
			.finish(b"");
		assert!(matches!(parse(&bad_xml), Err(OdtError::Xml(_))));

		let non_utf8 = Builder::new()
			.deflated("content.xml", &[0xff, 0xfe, 0x00, 0x01])
			.finish(b"");
		assert!(matches!(parse(&non_utf8), Err(OdtError::Xml(_))));

		// Excessive XML nesting depth is rejected cleanly.
		let mut nested = String::new();
		for _ in 0..=MAX_DEPTH {
			nested.push_str("<a>");
		}
		for _ in 0..=MAX_DEPTH {
			nested.push_str("</a>");
		}
		let too_deep = Builder::new()
			.deflated("content.xml", nested.as_bytes())
			.finish(b"");
		assert!(matches!(parse(&too_deep), Err(OdtError::Xml(_))));

		// Corrupt optional styles.xml does not break reading content.xml.
		let bad_styles =
			build_odt("", "", "<text:p>Still readable</text:p>", &[("styles.xml", b"<<<not xml")]);
		let doc = parse(&bad_styles).expect("corrupt styles.xml is tolerated");
		assert_eq!(doc.markdown, "Still readable\n");
	}

	#[test]
	fn importer_matches_and_dispatches_via_doc_import() {
		assert!((IMPORTER.matches)(Path::new("memo.odt"), b"PK\x03\x04rest"));
		assert!((IMPORTER.matches)(Path::new("MEMO.ODT"), b"PK\x03\x04rest"));
		assert!(!(IMPORTER.matches)(Path::new("memo.odt"), b"plain text"));
		assert!(!(IMPORTER.matches)(Path::new("archive.zip"), b"PK\x03\x04rest"));

		let bytes = build_odt("", "", "<text:h text:outline-level=\"1\">Hi</text:h>", &[]);
		let imported =
			crate::doc_import::import(Path::new("notes.odt"), &bytes).expect("doc_import dispatches");
		assert_eq!(imported.markdown, "# Hi\n");
	}

	#[test]
	fn cjk_punctuation_emphasis_folds_without_stray_delimiters() {
		use stencil_markdown::{Block, Inline, Options, markup};

		let auto = r#"
			<style:style style:name="T1" style:family="text">
				<style:text-properties fo:font-weight="bold"/>
			</style:style>
			<style:style style:name="T2" style:family="text">
				<style:text-properties fo:font-weight="bold" fo:font-style="italic"/>
			</style:style>
		"#;
		let body = concat!(
			r#"<text:p>请参见<text:span text:style-name="T1">《用户协议》</text:span>并确认</text:p>"#,
			r#"<text:p>中<text:span text:style-name="T2">《重点》</text:span>文</text:p>"#,
		);
		let bytes = build_odt(auto, "", body, &[]);
		let md = parse(&bytes).expect("odt parses").markdown;
		let doc = stencil_markdown::parse(&md, &Options::default());
		let fold_para = |idx: usize| -> Vec<Inline<'_>> {
			let Block::Paragraph(nodes) = &doc.blocks[idx] else {
				panic!("expected paragraph at {idx} in {md:?}");
			};
			markup::fold(nodes).unwrap_or_else(|| nodes.clone())
		};
		assert_eq!(
			fold_para(0),
			vec![
				Inline::Text("请参见".into()),
				Inline::Strong(vec![Inline::Text("《用户协议》".into())]),
				Inline::Text("并确认".into()),
			],
			"markdown was: {md:?}"
		);
		assert_eq!(
			fold_para(1),
			vec![
				Inline::Text("中".into()),
				Inline::Strong(vec![Inline::Em(vec![Inline::Text("《重点》".into())])]),
				Inline::Text("文".into()),
			],
			"markdown was: {md:?}"
		);
	}
}
