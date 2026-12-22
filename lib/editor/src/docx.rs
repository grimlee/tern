//! Word documents (`.docx`, Office Open XML `WordprocessingML`), read for the
//! file view's read-only Document mode ([`DocxView`]).
//!
//! [`parse`] opens the package (a ZIP archive: [`stencil_archive::zip`]),
//! follows its relationships to the main document part and writes its body
//! as Markdown for the read-only renderer (`stencil-markdown-view`), with
//! the pictures it shows read out of the package ([`Docx::media`]):
//!
//! - Headings: paragraphs whose style (or its `basedOn` ancestors) has an
//!   outline level, is named `heading N`, or is the Title style.
//! - Lists: numbered paragraphs (`w:numPr`, directly or through their style),
//!   bulleted or ordered as the numbering definition's level says, nested by
//!   level and numbered on from the level's start.
//! - Quotes: paragraphs styled `Quote` or `Intense Quote`.
//! - Runs: bold, italic and strikethrough (direct or from their character
//!   style), line breaks, tabs, hidden text left out; hyperlinks (external
//!   relationships and `HYPERLINK` fields).
//! - Tables: one Markdown table each, the first row its header; merged cells
//!   span their columns, a cell's paragraphs join with spaces.
//! - Pictures: `DrawingML` (`a:blip`) and VML (`v:imagedata`) images, named by
//!   their path in the package and described by their alt text.
//!
//! Tracked deletions, comments, footnotes, headers and footers are not
//! part of the body as it reads and are left out. Text is escaped so that
//! nothing in it reads as Markdown syntax.

#[cfg(test)]
mod tests;
mod view;

use std::{fmt::Write as _, sync::Arc};

use quick_xml::{Reader, XmlVersion, events::Event};
use stencil_archive::zip::Archive;
use stencil_hash::HashMap;
use stencil_markdown::{InlineMark, InlineMarks};
use stencil_mesh::resolve;
pub use view::DocxView;

/// Most elements read from one part: past it the part is too large to show.
const MAX_ELEMENTS: usize = 4_000_000;
/// Deepest element nesting read from one part.
const MAX_DEPTH: usize = 512;
/// Longest `basedOn` chain followed (cycles stop here too).
const MAX_STYLE_DEPTH: usize = 16;

/// The relationship type of a package's main document part.
const OFFICE_DOCUMENT: &str = "/officeDocument";

/// A Word document read as Markdown ([`parse`]).
#[derive(Clone, Debug, Default)]
pub struct Docx {
	/// The body as Markdown.
	pub markdown: String,
	/// The pictures it shows, by the source its Markdown names them with
	/// (their path in the package); one that could not be read is left out
	/// (the renderer shows its alt text).
	pub media:    HashMap<String, Arc<[u8]>>,
}

/// Why a document could not be read.
#[derive(Debug, thiserror::Error)]
pub enum DocxError {
	/// The file is no ZIP package, or a part of it could not be read.
	#[error("{0}")]
	Package(#[from] stencil_archive::Error),
	/// The package holds no main document part.
	#[error("{}", stencil_i18n::tr!("data_docx.no_document"))]
	NoDocument,
	/// A part's XML is malformed or too large: why.
	#[error("{}", stencil_i18n::tr!("data_docx.malformed_xml", detail = .0.as_str()))]
	Xml(String),
}

/// Reads the Word document `bytes` (a `.docx` file) as Markdown.
///
/// # Errors
///
/// [`DocxError`]: no ZIP package, no main document part, or its XML is
/// malformed. Missing styles, numbering or pictures only cost their
/// formatting.
pub fn parse(bytes: &[u8]) -> Result<Docx, DocxError> {
	let _span = tracing::debug_span!("docx_parse", bytes = bytes.len()).entered();
	let archive = Archive::open(bytes)?;
	let main = main_part(&archive);
	let entry = archive.find(&main).ok_or(DocxError::NoDocument)?;
	let document = Tree::read(&archive.read(entry)?)?;
	let dir = main.rsplit_once('/').map_or("", |(dir, _)| dir);
	let rels = Rels::read(&archive, &main);
	let styles = part(&archive, &rels.target_of("/styles", dir, "word/styles.xml"))
		.map_or_else(Styles::default, |tree| Styles::read(&tree));
	let numbering = part(&archive, &rels.target_of("/numbering", dir, "word/numbering.xml"))
		.map_or_else(Numbering::default, |tree| Numbering::read(&tree));
	let cx = Cx { tree: &document, rels: &rels, styles: &styles, numbering: &numbering, dir };
	let mut writer = Writer::default();
	if let Some(body) = document.child(0, "body") {
		writer.blocks(&cx, body);
	}
	let mut media = HashMap::default();
	for src in writer.pictures {
		let read = archive.find(&src).map(|entry| {
			archive
				.read(entry)
				.map(|bytes| Arc::<[u8]>::from(bytes.as_ref()))
		});
		match read {
			Some(Ok(bytes)) => {
				media.insert(src, bytes);
			},
			Some(Err(error)) => tracing::debug!(%src, %error, "cannot read a document picture"),
			None => tracing::debug!(%src, "a document picture is missing from its package"),
		}
	}
	let mut markdown = writer.out;
	if !markdown.is_empty() {
		markdown.push('\n');
	}
	Ok(Docx { markdown, media })
}

/// The main document part's path: the package relationship of type
/// `officeDocument`, else Word's usual `word/document.xml`.
fn main_part(archive: &Archive<'_>) -> String {
	part(archive, "_rels/.rels")
		.and_then(|tree| {
			tree.children(0).find_map(|el| {
				let ty = tree.attr(el, "Type")?;
				let target = tree.attr(el, "Target")?;
				ty.ends_with(OFFICE_DOCUMENT)
					.then(|| resolve("", target.trim_start_matches('/')))
			})
		})
		.unwrap_or_else(|| String::from("word/document.xml"))
}

/// Part `path` of the package as an element tree; `None` when it is missing
/// or does not read.
fn part(archive: &Archive<'_>, path: &str) -> Option<Tree> {
	let entry = archive.find(path)?;
	let read = archive
		.read(entry)
		.map_err(DocxError::from)
		.and_then(|bytes| Tree::read(&bytes));
	match read {
		Ok(tree) => Some(tree),
		Err(error) => {
			tracing::debug!(path, %error, "cannot read a document part");
			None
		},
	}
}

// ---------------------------------------------------------------- XML tree

/// One element of a [`Tree`].
#[derive(Debug)]
struct El {
	/// Its local name (`p` for `w:p`).
	tag:   Box<str>,
	/// Its attributes by local name (`val` for `w:val`), values unescaped.
	attrs: Vec<(Box<str>, Box<str>)>,
	/// Its content in order.
	kids:  Vec<Kid>,
}

/// A piece of an element's content.
#[derive(Debug)]
enum Kid {
	/// An element (an index into [`Tree::els`]).
	El(usize),
	/// Character data, references resolved.
	Text(String),
}

/// A part's elements, the root first.
#[derive(Debug)]
struct Tree {
	/// Every element, in document order.
	els: Vec<El>,
}

impl Tree {
	/// Reads part `bytes` (UTF-8, a byte order mark allowed).
	fn read(bytes: &[u8]) -> Result<Self, DocxError> {
		let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
		let text = std::str::from_utf8(bytes)
			.map_err(|_| DocxError::Xml(stencil_i18n::tr!("data_docx.not_utf8").into_owned()))?;
		let mut reader = Reader::from_str(text);
		let mut els: Vec<El> = Vec::new();
		let mut open: Vec<usize> = Vec::new();
		loop {
			let event = reader
				.read_event()
				.map_err(|error| DocxError::Xml(error.to_string()))?;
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
				return Err(DocxError::Xml(stencil_i18n::tr!("data_docx.part_too_large").into_owned()));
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
				// A second root is not part of the document.
				None if id != 0 => continue,
				None => {},
			}
			els.push(El { tag, attrs, kids: Vec::new() });
			if !empty {
				open.push(id);
			}
		}
		if els.is_empty() {
			return Err(DocxError::Xml(stencil_i18n::tr!("data_docx.no_root").into_owned()));
		}
		Ok(Self { els })
	}

	/// Element `el`'s tag.
	fn tag(&self, el: usize) -> &str {
		&self.els[el].tag
	}

	/// Element `el`'s attribute `name` (local name).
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

	/// The first element tagged `tag` at or below `el` (depth first).
	fn find(&self, el: usize, tag: &str) -> Option<usize> {
		if self.tag(el) == tag {
			return Some(el);
		}
		self.children(el).find_map(|kid| self.find(kid, tag))
	}

	/// The `val` attribute of `el`'s child `tag`.
	fn val(&self, el: usize, tag: &str) -> Option<&str> {
		self.child(el, tag).and_then(|kid| self.attr(kid, "val"))
	}

	/// Element `el`'s own character data.
	fn text(&self, el: usize) -> String {
		let mut out = String::new();
		for kid in &self.els[el].kids {
			if let Kid::Text(text) = kid {
				out.push_str(text);
			}
		}
		out
	}

	/// The on/off property `tag` of properties element `el` (`w:b`,
	/// `w:b w:val="0"`): `None` when it is not set.
	fn toggle(&self, el: usize, tag: &str) -> Option<bool> {
		let kid = self.child(el, tag)?;
		Some(!matches!(self.attr(kid, "val"), Some("0" | "false" | "off" | "none")))
	}
}

/// Appends character data `text` to the open element, if any.
fn push_text(els: &mut [El], open: &[usize], text: &str) {
	let Some(&el) = open.last() else {
		return;
	};
	match els[el].kids.last_mut() {
		Some(Kid::Text(last)) => last.push_str(text),
		_ => els[el].kids.push(Kid::Text(text.to_owned())),
	}
}

// ------------------------------------------------------------ package parts

/// A part's relationships: id → (type, target, external).
#[derive(Debug, Default)]
struct Rels(HashMap<String, (String, String, bool)>);

impl Rels {
	/// The relationships of part `path` (`word/document.xml` →
	/// `word/_rels/document.xml.rels`); none when they do not read.
	fn read(archive: &Archive<'_>, path: &str) -> Self {
		let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
		let rels = if dir.is_empty() {
			format!("_rels/{name}.rels")
		} else {
			format!("{dir}/_rels/{name}.rels")
		};
		let Some(tree) = part(archive, &rels) else {
			return Self::default();
		};
		Self(
			tree
				.children(0)
				.filter_map(|el| {
					let id = tree.attr(el, "Id")?.to_owned();
					let ty = tree.attr(el, "Type").unwrap_or_default().to_owned();
					let target = tree.attr(el, "Target")?.to_owned();
					let external = tree.attr(el, "TargetMode") == Some("External");
					Some((id, (ty, target, external)))
				})
				.collect(),
		)
	}

	/// The package path of internal relationship `id` from a part in `dir`.
	fn path(&self, id: &str, dir: &str) -> Option<String> {
		let (_, target, external) = self.0.get(id)?;
		(!external).then(|| package_path(dir, target))
	}

	/// The target of external relationship `id` (a hyperlink's address).
	fn external(&self, id: &str) -> Option<&str> {
		let (_, target, external) = self.0.get(id)?;
		external.then_some(target.as_str())
	}

	/// The package path of the first relationship whose type ends in `ty`
	/// from a part in `dir`, else `fallback`.
	fn target_of(&self, ty: &str, dir: &str, fallback: &str) -> String {
		self
			.0
			.values()
			.find(|(t, _, external)| !external && t.ends_with(ty))
			.map_or_else(|| fallback.to_owned(), |(_, target, _)| package_path(dir, target))
	}
}

/// Relationship `target` from a part in `dir` as a package path (an
/// absolute target starts at the package root).
fn package_path(dir: &str, target: &str) -> String {
	match target.strip_prefix('/') {
		Some(absolute) => resolve("", absolute),
		None => resolve(dir, target),
	}
}

/// Character formatting: what a run's properties set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Fmt {
	/// Bold.
	bold:   bool,
	/// Italic.
	italic: bool,
	/// Struck through (single or double).
	strike: bool,
}

/// A style's own definition (before its `basedOn` ancestors).
#[derive(Clone, Debug, Default)]
struct Style {
	/// Its name (`heading 1`, `Title`, `Quote`).
	name:     String,
	/// The style it is based on.
	based_on: Option<String>,
	/// Its outline level (0: a heading 1).
	outline:  Option<u8>,
	/// Its numbering: numbering id and level.
	num:      Option<(String, u8)>,
	/// Its bold, italic and strikethrough, where it sets them.
	bold:     Option<bool>,
	/// See `bold`.
	italic:   Option<bool>,
	/// See `bold`.
	strike:   Option<bool>,
}

/// The document's styles by id.
#[derive(Debug, Default)]
struct Styles(HashMap<String, Style>);

impl Styles {
	/// Reads `word/styles.xml`.
	fn read(tree: &Tree) -> Self {
		let mut styles = HashMap::default();
		for el in tree.children(0).filter(|&el| tree.tag(el) == "style") {
			let Some(id) = tree.attr(el, "styleId") else {
				continue;
			};
			let ppr = tree.child(el, "pPr");
			let rpr = tree.child(el, "rPr");
			let style = Style {
				name:     tree.val(el, "name").unwrap_or_default().to_owned(),
				based_on: tree.val(el, "basedOn").map(str::to_owned),
				outline:  ppr.and_then(|p| outline(tree, p)),
				num:      ppr.and_then(|p| numbering(tree, p)),
				bold:     rpr.and_then(|r| tree.toggle(r, "b")),
				italic:   rpr.and_then(|r| tree.toggle(r, "i")),
				strike:   rpr.and_then(|r| {
					tree
						.toggle(r, "strike")
						.or_else(|| tree.toggle(r, "dstrike"))
				}),
			};
			styles.insert(id.to_owned(), style);
		}
		Self(styles)
	}

	/// Style `id` and its `basedOn` ancestors, nearest first.
	fn chain<'s>(&'s self, id: &'s str) -> impl Iterator<Item = (&'s str, &'s Style)> + 's {
		let mut next = Some(id);
		std::iter::from_fn(move || {
			let id = next.take()?;
			let style = self.0.get(id)?;
			next = style.based_on.as_deref();
			Some((id, style))
		})
		.take(MAX_STYLE_DEPTH)
	}

	/// The heading level (1-based) paragraph style `id` gives: its outline
	/// level, `heading N` or Title by name; Word's own style ids when the
	/// document has no styles part.
	fn heading(&self, id: &str) -> Option<u8> {
		for (id, style) in self.chain(id) {
			if let Some(level) = style.outline {
				return Some(level + 1);
			}
			if let Some(level) = heading_named(&style.name).or_else(|| heading_named(id)) {
				return Some(level);
			}
		}
		if self.0.contains_key(id) {
			return None;
		}
		heading_named(id)
	}

	/// The numbering paragraph style `id` gives.
	fn num(&self, id: &str) -> Option<(String, u8)> {
		self.chain(id).find_map(|(_, style)| style.num.clone())
	}

	/// Whether paragraph style `id` is a quote.
	fn quote(&self, id: &str) -> bool {
		self.chain(id).any(|(id, style)| {
			let name = if style.name.is_empty() {
				id
			} else {
				&style.name
			};
			let name = name.to_ascii_lowercase().replace(' ', "");
			name == "quote" || name == "intensequote"
		})
	}

	/// The formatting character style `id` gives.
	fn fmt(&self, id: &str) -> Fmt {
		let mut fmt = (None, None, None);
		for (_, style) in self.chain(id) {
			fmt.0 = fmt.0.or(style.bold);
			fmt.1 = fmt.1.or(style.italic);
			fmt.2 = fmt.2.or(style.strike);
		}
		Fmt {
			bold:   fmt.0.unwrap_or(false),
			italic: fmt.1.unwrap_or(false),
			strike: fmt.2.unwrap_or(false),
		}
	}
}

/// The heading level a style name or id says (`heading 2`, `Heading2`,
/// `Title`).
fn heading_named(name: &str) -> Option<u8> {
	let lower = name.to_ascii_lowercase();
	if lower == "title" {
		return Some(1);
	}
	let level = lower.strip_prefix("heading")?.trim().parse::<u8>().ok()?;
	(1..=9).contains(&level).then_some(level)
}

/// Paragraph properties `ppr`'s outline level (9: body text).
fn outline(tree: &Tree, ppr: usize) -> Option<u8> {
	tree
		.val(ppr, "outlineLvl")
		.and_then(|v| v.parse::<u8>().ok())
		.filter(|&level| level < 9)
}

/// Paragraph properties `ppr`'s numbering: numbering id and level (`numId`
/// 0 takes numbering away: an empty id).
fn numbering(tree: &Tree, ppr: usize) -> Option<(String, u8)> {
	let num = tree.child(ppr, "numPr")?;
	let id = tree.val(num, "numId").unwrap_or_default();
	let level = tree
		.val(num, "ilvl")
		.and_then(|v| v.parse().ok())
		.unwrap_or(0);
	let id = if id == "0" { "" } else { id };
	Some((id.to_owned(), level))
}

/// A numbering level: ordered (a number format other than bullets) and
/// where it starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Level {
	/// Numbered rather than bulleted.
	ordered: bool,
	/// The first item's number.
	start:   u32,
}

/// The numbering definitions: numbering id → its levels.
#[derive(Debug, Default)]
struct Numbering(HashMap<String, HashMap<u8, Level>>);

impl Numbering {
	/// Reads `word/numbering.xml`.
	fn read(tree: &Tree) -> Self {
		let mut abstracts: HashMap<&str, HashMap<u8, Level>> = HashMap::default();
		for el in tree.children(0).filter(|&el| tree.tag(el) == "abstractNum") {
			let Some(id) = tree.attr(el, "abstractNumId") else {
				continue;
			};
			let levels = tree
				.children(el)
				.filter(|&lvl| tree.tag(lvl) == "lvl")
				.filter_map(|lvl| {
					let level = tree.attr(lvl, "ilvl")?.parse().ok()?;
					let format = tree.val(lvl, "numFmt").unwrap_or("decimal");
					if format == "none" {
						return None;
					}
					let start = tree
						.val(lvl, "start")
						.and_then(|v| v.parse().ok())
						.unwrap_or(1);
					Some((level, Level { ordered: format != "bullet", start }))
				})
				.collect();
			abstracts.insert(id, levels);
		}
		Self(
			tree
				.children(0)
				.filter(|&el| tree.tag(el) == "num")
				.filter_map(|el| {
					let id = tree.attr(el, "numId")?;
					let levels = abstracts.get(tree.val(el, "abstractNumId")?)?;
					Some((id.to_owned(), levels.clone()))
				})
				.collect(),
		)
	}

	/// Numbering `id`'s level `level`; `None`: no list (no such numbering,
	/// or a level without numbers).
	fn level(&self, id: &str, level: u8) -> Option<Level> {
		self.0.get(id)?.get(&level).copied()
	}
}

// ------------------------------------------------------------------- writer

/// What the main part's body is read with.
struct Cx<'a> {
	/// The main part.
	tree:      &'a Tree,
	/// Its relationships.
	rels:      &'a Rels,
	/// The styles.
	styles:    &'a Styles,
	/// The numbering definitions.
	numbering: &'a Numbering,
	/// The main part's folder (relationship targets resolve against it).
	dir:       &'a str,
}

/// A piece of a paragraph's content.
#[derive(Clone, Debug, PartialEq)]
enum Piece {
	/// Text in one formatting, in a link (an index into the paragraph's
	/// links) or not.
	Text {
		/// The text.
		text: String,
		/// Its formatting.
		fmt:  Fmt,
		/// Its link.
		link: Option<usize>,
	},
	/// A line break.
	Break,
	/// A picture: its package path and alt text.
	Picture {
		/// Its path in the package.
		src: String,
		/// Its alt text.
		alt: String,
	},
}

/// A field (`w:fldChar`) the runs are inside.
#[derive(Clone, Debug)]
enum Field {
	/// Its instruction is being read: the runs show nothing.
	Instruction(String),
	/// Its result is showing: the link it makes, if any.
	Result(Option<String>),
}

/// A paragraph's content as it is read.
#[derive(Debug, Default)]
struct Inline {
	/// Its pieces in order.
	pieces: Vec<Piece>,
	/// The addresses its links go to.
	links:  Vec<String>,
}

impl Inline {
	/// Appends `text` in `fmt`, linked to `link`.
	fn text(&mut self, text: &str, fmt: Fmt, link: Option<&str>) {
		if text.is_empty() {
			return;
		}
		let link = link.map(|url| {
			self.links.iter().position(|l| l == url).unwrap_or_else(|| {
				self.links.push(url.to_owned());
				self.links.len() - 1
			})
		});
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

	/// Whether it shows anything: text other than spaces, or a picture.
	fn is_blank(&self) -> bool {
		self.pieces.iter().all(|piece| match piece {
			Piece::Text { text, .. } => text.trim().is_empty(),
			Piece::Break => true,
			Piece::Picture { .. } => false,
		})
	}
}

/// What the last block written was.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Last {
	/// Nothing yet.
	#[default]
	None,
	/// A list item.
	Item,
	/// Anything else.
	Block,
}

/// Writes the body as Markdown.
#[derive(Debug, Default)]
struct Writer {
	/// The Markdown so far.
	out:      String,
	/// What the last block was.
	last:     Last,
	/// The open list's content indents, one per level.
	lists:    Vec<usize>,
	/// The next number of each numbering's level.
	counters: HashMap<(String, u8), u32>,
	/// The fields the runs are inside, innermost last.
	fields:   Vec<Field>,
	/// The pictures named, in order, each once.
	pictures: Vec<String>,
}

impl Writer {
	/// Writes the blocks in `el` (the body, a cell, a content control).
	fn blocks(&mut self, cx: &Cx<'_>, el: usize) {
		let tree = cx.tree;
		for kid in tree.children(el) {
			match tree.tag(kid) {
				"p" => self.paragraph(cx, kid),
				"tbl" => self.table(cx, kid),
				"sdt" => {
					if let Some(content) = tree.child(kid, "sdtContent") {
						self.blocks(cx, content);
					}
				},
				"customXml" | "ins" | "moveTo" => self.blocks(cx, kid),
				"AlternateContent" => {
					if let Some(choice) = tree.child(kid, "Choice") {
						self.blocks(cx, choice);
					}
				},
				_ => {},
			}
		}
	}

	/// Writes paragraph `p`: a heading, a list item, a quote or prose.
	fn paragraph(&mut self, cx: &Cx<'_>, p: usize) {
		let tree = cx.tree;
		let ppr = tree.child(p, "pPr");
		let style = ppr.and_then(|ppr| tree.val(ppr, "pStyle"));
		let heading = ppr
			.and_then(|ppr| outline(tree, ppr).map(|level| level + 1))
			.or_else(|| style.and_then(|s| cx.styles.heading(s)));
		let num = ppr
			.and_then(|ppr| numbering(tree, ppr))
			.or_else(|| style.and_then(|s| cx.styles.num(s)))
			.filter(|(id, _)| !id.is_empty());
		let level = num
			.as_ref()
			.and_then(|(id, level)| Some((id, *level, cx.numbering.level(id, *level)?)));
		let quote = style.is_some_and(|s| cx.styles.quote(s));
		let mut inline = Inline::default();
		self.runs(cx, p, &mut inline, None);
		if inline.is_blank() {
			return;
		}
		if let (None, Some((id, depth, level))) = (heading, level) {
			let number = self.number(id, depth, level);
			let marker = if level.ordered {
				format!("{number}.")
			} else {
				String::from("-")
			};
			let depth = usize::from(depth);
			while self.lists.len() < depth {
				self.lists.push(2);
			}
			self.lists.truncate(depth);
			let indent = " ".repeat(self.lists.iter().sum());
			self.lists.push(marker.len() + 1);
			let content = " ".repeat(self.lists.iter().sum());
			self.start(Last::Item);
			let _ = write!(self.out, "{indent}{marker} ");
			render(&mut self.out, &inline, &format!("\\\n{content}"), true);
			return;
		}
		self.lists.clear();
		self.start(Last::Block);
		if let Some(level) = heading {
			let hashes = "#".repeat(usize::from(level.min(6)));
			let _ = write!(self.out, "{hashes} ");
			render(&mut self.out, &inline, " ", true);
		} else if quote {
			self.out.push_str("> ");
			render(&mut self.out, &inline, "\\\n> ", true);
		} else {
			render(&mut self.out, &inline, "\\\n", true);
		}
	}

	/// The number of the next item of numbering `id` at `depth`, which
	/// restarts the deeper levels.
	fn number(&mut self, id: &str, depth: u8, level: Level) -> u32 {
		self.counters.retain(|(num, d), _| num != id || *d <= depth);
		let next = self
			.counters
			.entry((id.to_owned(), depth))
			.or_insert(level.start);
		let number = *next;
		*next += 1;
		number
	}

	/// Separates the block about to be written from the one before: a
	/// line break between items of a list, a blank line otherwise.
	fn start(&mut self, now: Last) {
		match (self.last, now) {
			(Last::None, _) => {},
			(Last::Item, Last::Item) => self.out.push('\n'),
			_ => self.out.push_str("\n\n"),
		}
		self.last = now;
	}

	/// Reads the runs in `el` (a paragraph, a hyperlink, a field) into
	/// `inline`, linked to `link`.
	fn runs(&mut self, cx: &Cx<'_>, el: usize, inline: &mut Inline, link: Option<&str>) {
		self.runs_with(cx, el, inline, link, Fmt::default());
	}

	/// Reads the runs in `el` into `inline`, inheriting `inherited` formatting
	/// as the base for nested runs (such as `<w:rubyBase>` inside a formatted
	/// `<w:r>`).
	fn runs_with(
		&mut self,
		cx: &Cx<'_>,
		el: usize,
		inline: &mut Inline,
		link: Option<&str>,
		inherited: Fmt,
	) {
		let tree = cx.tree;
		for kid in tree.children(el) {
			match tree.tag(kid) {
				"r" => self.run(cx, kid, inline, link, inherited),
				"hyperlink" => {
					let url = tree.attr(kid, "id").and_then(|id| cx.rels.external(id));
					self.runs_with(cx, kid, inline, url.or(link), inherited);
				},
				"fldSimple" => {
					let url = tree.attr(kid, "instr").and_then(hyperlink_field);
					self.runs_with(cx, kid, inline, url.as_deref().or(link), inherited);
				},
				"sdt" => {
					if let Some(content) = tree.child(kid, "sdtContent") {
						self.runs_with(cx, content, inline, link, inherited);
					}
				},
				"ins" | "moveTo" | "smartTag" | "customXml" | "dir" | "bdo" => {
					self.runs_with(cx, kid, inline, link, inherited);
				},
				"AlternateContent" => {
					if let Some(choice) = tree.child(kid, "Choice") {
						self.runs_with(cx, choice, inline, link, inherited);
					}
				},
				_ => {},
			}
		}
	}

	/// Reads run `r` into `inline`, inheriting `inherited` as its base
	/// formatting.
	fn run(
		&mut self,
		cx: &Cx<'_>,
		r: usize,
		inline: &mut Inline,
		link: Option<&str>,
		inherited: Fmt,
	) {
		let tree = cx.tree;
		let rpr = tree.child(r, "rPr");
		if rpr.and_then(|rpr| tree.toggle(rpr, "vanish")) == Some(true) {
			return;
		}
		let base = rpr
			.and_then(|rpr| tree.val(rpr, "rStyle"))
			.map(|s| cx.styles.fmt(s))
			.map_or(inherited, |s| Fmt {
				bold:   s.bold || inherited.bold,
				italic: s.italic || inherited.italic,
				strike: s.strike || inherited.strike,
			});
		let fmt = rpr.map_or(base, |rpr| Fmt {
			bold:   tree.toggle(rpr, "b").unwrap_or(base.bold),
			italic: tree.toggle(rpr, "i").unwrap_or(base.italic),
			strike: tree
				.toggle(rpr, "strike")
				.or_else(|| tree.toggle(rpr, "dstrike"))
				.unwrap_or(base.strike),
		});
		for kid in tree.children(r) {
			let tag = tree.tag(kid);
			match tag {
				"fldChar" => match tree.attr(kid, "fldCharType") {
					Some("begin") => self.fields.push(Field::Instruction(String::new())),
					Some("separate") => {
						if let Some(field) = self.fields.last_mut()
							&& let Field::Instruction(instruction) = field
						{
							*field = Field::Result(hyperlink_field(instruction));
						}
					},
					Some("end") => {
						self.fields.pop();
					},
					_ => {},
				},
				"instrText" => {
					if let Some(Field::Instruction(instruction)) = self.fields.last_mut() {
						instruction.push_str(&tree.text(kid));
					}
				},
				_ if matches!(self.fields.last(), Some(Field::Instruction(_))) => {},
				"t" => {
					let text = clean(&tree.text(kid));
					inline.text(&text, fmt, self.link().or(link));
				},
				"tab" | "ptab" => inline.text(" ", fmt, self.link().or(link)),
				"noBreakHyphen" => inline.text("-", fmt, self.link().or(link)),
				"br" if tree.attr(kid, "type").is_none_or(|t| t == "textWrapping") => {
					inline.pieces.push(Piece::Break);
				},
				"cr" => inline.pieces.push(Piece::Break),
				"sym" => {
					let ch = tree
						.attr(kid, "char")
						.and_then(|hex| u32::from_str_radix(hex, 16).ok())
						.and_then(char::from_u32)
						.filter(|ch| !is_private(*ch));
					if let Some(ch) = ch {
						inline.text(ch.encode_utf8(&mut [0; 4]), fmt, self.link().or(link));
					}
				},
				"ruby" => {
					// Keep base text in `<w:rubyBase>` and skip `<w:rt>` phonetic
					// annotations, matching ODT's `<text:ruby>` handling.
					if let Some(base) = tree.child(kid, "rubyBase") {
						self.runs_with(cx, base, inline, link, fmt);
					}
				},
				"drawing" => {
					let blip = tree.find(kid, "blip");
					let id = blip.and_then(|b| tree.attr(b, "embed").or_else(|| tree.attr(b, "link")));
					let doc_pr = tree.find(kid, "docPr");
					let alt = doc_pr
						.and_then(|d| {
							[tree.attr(d, "descr"), tree.attr(d, "title")]
								.into_iter()
								.flatten()
								.find(|a| !a.trim().is_empty())
						})
						.unwrap_or_default();
					self.picture(cx, id, alt, inline);
				},
				"pict" | "object" => {
					let data = tree.find(kid, "imagedata");
					let id = data.and_then(|d| tree.attr(d, "id"));
					let alt = tree
						.find(kid, "shape")
						.and_then(|s| tree.attr(s, "alt"))
						.unwrap_or_default();
					self.picture(cx, id, alt, inline);
				},
				"AlternateContent" => {
					// A run's alternative content holds runs' content: read
					// the first choice as a run of its own formatting.
					if let Some(choice) = tree.child(kid, "Choice") {
						for inner in tree.children(choice) {
							if tree.tag(inner) == "drawing" {
								let blip = tree.find(inner, "blip");
								let id = blip.and_then(|b| tree.attr(b, "embed"));
								self.picture(cx, id, "", inline);
							}
						}
					}
				},
				_ => {},
			}
		}
	}

	/// The link the innermost showing `HYPERLINK` field makes.
	fn link(&self) -> Option<&str> {
		self.fields.iter().rev().find_map(|field| match field {
			Field::Result(link) => link.as_deref(),
			Field::Instruction(_) => None,
		})
	}

	/// Adds the picture of relationship `id` with alt text `alt`.
	fn picture(&mut self, cx: &Cx<'_>, id: Option<&str>, alt: &str, inline: &mut Inline) {
		let Some(src) = id.and_then(|id| cx.rels.path(id, cx.dir)) else {
			return;
		};
		if !self.pictures.contains(&src) {
			self.pictures.push(src.clone());
		}
		inline.pieces.push(Piece::Picture { src, alt: clean(alt) });
	}

	/// Writes table `tbl` as a Markdown table, its first row the header.
	fn table(&mut self, cx: &Cx<'_>, tbl: usize) {
		let tree = cx.tree;
		let mut rows: Vec<Vec<String>> = Vec::new();
		for tr in rows_of(tree, tbl) {
			let mut row = Vec::new();
			for tc in cells_of(tree, tr) {
				let tcpr = tree.child(tc, "tcPr");
				let span = tcpr
					.and_then(|p| tree.val(p, "gridSpan"))
					.and_then(|v| v.parse::<usize>().ok())
					.unwrap_or(1)
					.clamp(1, 64);
				// The cells a vertical merge continues stay empty: the text is
				// in the first.
				let continued = tcpr
					.and_then(|p| tree.child(p, "vMerge"))
					.is_some_and(|m| tree.attr(m, "val").is_none_or(|v| v == "continue"));
				let text = if continued {
					String::new()
				} else {
					self.cell(cx, tc)
				};
				row.push(text);
				row.extend(std::iter::repeat_n(String::new(), span - 1));
			}
			rows.push(row);
		}
		let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
		if columns == 0 {
			return;
		}
		self.lists.clear();
		self.start(Last::Block);
		for (i, row) in rows.iter().enumerate() {
			if i > 0 {
				self.out.push('\n');
			}
			self.out.push('|');
			for column in 0..columns {
				let text = row.get(column).map_or("", String::as_str);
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

	/// Cell `tc`'s content on one line: its paragraphs (nested tables'
	/// too) joined with spaces.
	fn cell(&mut self, cx: &Cx<'_>, tc: usize) -> String {
		let tree = cx.tree;
		let mut parts = Vec::new();
		let mut stack = vec![tc];
		let mut paragraphs = Vec::new();
		// Paragraphs in document order, through nested tables and controls.
		while let Some(el) = stack.pop() {
			if tree.tag(el) == "p" {
				paragraphs.push(el);
				continue;
			}
			stack.extend(tree.children(el).rev());
		}
		for p in paragraphs {
			let mut inline = Inline::default();
			self.runs(cx, p, &mut inline, None);
			if inline.is_blank() {
				continue;
			}
			let mut text = String::new();
			render(&mut text, &inline, " ", false);
			parts.push(text);
		}
		parts.join(" ")
	}
}

/// Table `tbl`'s rows, through content controls.
fn rows_of(tree: &Tree, tbl: usize) -> Vec<usize> {
	let mut rows = Vec::new();
	for kid in tree.children(tbl) {
		match tree.tag(kid) {
			"tr" => rows.push(kid),
			"sdt" | "customXml" => {
				if let Some(content) = tree.child(kid, "sdtContent").or(Some(kid)) {
					rows.extend(tree.children(content).filter(|&r| tree.tag(r) == "tr"));
				}
			},
			_ => {},
		}
	}
	rows
}

/// Row `tr`'s cells, through content controls.
fn cells_of(tree: &Tree, tr: usize) -> Vec<usize> {
	let mut cells = Vec::new();
	for kid in tree.children(tr) {
		match tree.tag(kid) {
			"tc" => cells.push(kid),
			"sdt" | "customXml" => {
				if let Some(content) = tree.child(kid, "sdtContent").or(Some(kid)) {
					cells.extend(tree.children(content).filter(|&c| tree.tag(c) == "tc"));
				}
			},
			_ => {},
		}
	}
	cells
}

/// The address a `HYPERLINK "…"` field instruction links to (a `\l`
/// bookmark link has none).
fn hyperlink_field(instruction: &str) -> Option<String> {
	let rest = instruction.trim().strip_prefix("HYPERLINK")?.trim_start();
	if rest.starts_with("\\l") {
		return None;
	}
	let url = match rest.strip_prefix('"') {
		Some(quoted) => quoted.split('"').next()?,
		None => rest.split_whitespace().next()?,
	};
	(!url.is_empty()).then(|| url.to_owned())
}

/// Whether `ch` is in a private use area (symbol fonts' glyphs, which no
/// other font draws).
fn is_private(ch: char) -> bool {
	matches!(u32::from(ch), 0xe000..=0xf8ff | 0xf0000..=0x10ffff)
}

/// `text` with control characters (line feeds and tabs among them) as
/// spaces.
fn clean(text: &str) -> String {
	text
		.chars()
		.map(|ch| if ch.is_control() { ' ' } else { ch })
		.collect()
}

// ------------------------------------------------------------------ markdown

/// Strikethrough, bold and italic in the order they open.
const MARK_ORDER: [InlineMark; 3] = [InlineMark::Strike, InlineMark::Bold, InlineMark::Italic];

/// Emphasis as it is written: the delimiters open, outermost first, and
/// what waits between pieces.
#[derive(Debug)]
struct Marks {
	/// Shared CommonMark flanking-aware delimiter stack.
	open:       InlineMarks,
	/// The last text ended in whitespace, not yet written: it goes outside
	/// the delimiters that close before the next text.
	pending:    bool,
	/// Nothing is written on the line yet.
	line_start: bool,
}

impl Marks {
	/// Writes `text` in `fmt`: delimiters close and open only where the
	/// formatting changes, and always hug the text (emphasis needs it).
	fn text(&mut self, out: &mut String, text: &str, fmt: Fmt) {
		let inner = text.trim();
		if inner.is_empty() {
			self.pending |= !text.is_empty();
			return;
		}
		let needed: Vec<InlineMark> = [fmt.strike, fmt.bold, fmt.italic]
			.into_iter()
			.zip(MARK_ORDER)
			.filter_map(|(on, mark)| on.then_some(mark))
			.collect();
		self.open.close_unneeded(out, &needed);
		if (self.pending || text.starts_with(char::is_whitespace)) && !self.line_start {
			out.push(' ');
		}
		self.pending = false;
		self.open.open_needed(out, &needed);
		// After a delimiter the text no longer starts the line.
		let mut start = self.line_start && self.open.is_empty();
		escape(out, inner, &mut start);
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

	/// Writes the whitespace waiting, unless the line is empty.
	fn flush(&mut self, out: &mut String) {
		if self.pending && !self.line_start {
			out.push(' ');
		}
		self.pending = false;
	}
}

/// Writes `inline` as Markdown to `out`; a line break writes `brk`
/// (`"\\\n"` with the block's continuation prefix, or a space where no
/// break fits). `block`: it starts a block's line, where text that would
/// open another block is escaped (not in a table cell).
fn render(out: &mut String, inline: &Inline, brk: &str, block: bool) {
	let mut marks =
		Marks { open: InlineMarks::default(), pending: false, line_start: block };
	let mut link: Option<usize> = None;
	for piece in trim(&inline.pieces) {
		let next = match &piece {
			Piece::Text { link, .. } => *link,
			Piece::Break | Piece::Picture { .. } => None,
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
			Piece::Text { text, fmt, .. } => marks.text(out, &text, fmt),
			Piece::Break => {
				marks.close(out);
				out.push_str(brk);
				marks.settle(out);
				marks.pending = false;
				marks.line_start = true;
			},
			Piece::Picture { src, alt } => {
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

/// `pieces` without the breaks and whitespace at their start and end.
fn trim(pieces: &[Piece]) -> Vec<Piece> {
	let mut pieces = pieces.to_vec();
	let blank = |piece: &Piece| match piece {
		Piece::Break => true,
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

/// Writes `text` to `out` with every character that could read as Markdown
/// escaped; at a line's start (`line_start`) also those that would open a
/// block there (`#`, `-`, `+`, `=`, a number's `.` or `)`).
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

/// A link destination, with what cannot stand in one percent-encoded.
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
