//! HTML recognition: the raw-tag and comment scanner shared by inline HTML and
//! HTML block condition 7, the CommonMark HTML-block start and end
//! conditions, and the `<img>` tags that are images ([`img`]).

use std::borrow::Cow;

use crate::{ImageSize, Length, LengthUnit, entity};

/// Block-level tag names of HTML block condition 6.
const BLOCK_TAGS: &[&str] = &[
	"address",
	"article",
	"aside",
	"base",
	"basefont",
	"blockquote",
	"body",
	"caption",
	"center",
	"col",
	"colgroup",
	"dd",
	"details",
	"dialog",
	"dir",
	"div",
	"dl",
	"dt",
	"fieldset",
	"figcaption",
	"figure",
	"footer",
	"form",
	"frame",
	"frameset",
	"h1",
	"h2",
	"h3",
	"h4",
	"h5",
	"h6",
	"head",
	"header",
	"hr",
	"html",
	"iframe",
	"legend",
	"li",
	"link",
	"main",
	"menu",
	"menuitem",
	"nav",
	"noframes",
	"ol",
	"optgroup",
	"option",
	"p",
	"param",
	"search",
	"section",
	"summary",
	"table",
	"tbody",
	"td",
	"tfoot",
	"th",
	"thead",
	"title",
	"tr",
	"track",
	"ul",
];

/// Raw-text tag names of HTML block condition 1.
const RAW_TAGS: &[&str] = &["pre", "script", "style", "textarea"];

/// Length of the HTML comment at the start of `s` (`<!--` … `-->`).
pub fn comment_len(s: &str) -> Option<usize> {
	let body = s.strip_prefix("<!--")?;
	body.find("-->").map(|end| 4 + end + 3)
}

/// Length of the tag name after `<` or `</` at `s[at..]`: an ASCII letter,
/// then letters, digits, `-` and `_` (CommonMark has no `_`; agent prompts
/// name their tags `<rules_for_every_agent>`).
fn name_len(s: &[u8], at: usize) -> usize {
	match s.get(at) {
		Some(c) if c.is_ascii_alphabetic() => {
			1 + s[at + 1..]
				.iter()
				.take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
				.count()
		},
		_ => 0,
	}
}

/// Whether `line` (the text after its indentation) starts with markup: a
/// tag or closing tag (possibly continuing on later lines), a comment, a
/// declaration or a processing instruction.
fn starts_markup(line: &str) -> bool {
	let b = line.as_bytes();
	b.first() == Some(&b'<')
		&& b
			.get(1)
			.is_some_and(|c| c.is_ascii_alphabetic() || matches!(c, b'/' | b'!' | b'?'))
}

/// Length of the open or closing tag at the start of `s`: `<` or `</`, a tag
/// name followed by whitespace, `>` or `/>`, then everything up to the first
/// `>` outside a quoted attribute value (the tag may span lines).
pub fn tag_len(s: &str) -> Option<usize> {
	let b = s.as_bytes();
	if b.first() != Some(&b'<') {
		return None;
	}
	let start = if b.get(1) == Some(&b'/') { 2 } else { 1 };
	let name = name_len(b, start);
	if name == 0 {
		return None;
	}
	match b.get(start + name) {
		Some(c) if c.is_ascii_whitespace() || *c == b'>' => {},
		Some(b'/') if b.get(start + name + 1) == Some(&b'>') => {},
		_ => return None,
	}
	let mut quote = None;
	for (i, &c) in b.iter().enumerate().skip(1) {
		match quote {
			Some(q) if c == q => quote = None,
			Some(_) => {},
			None if c == b'"' || c == b'\'' => quote = Some(c),
			None if c == b'>' => return Some(i + 1),
			None => {},
		}
	}
	None
}

/// What an `<img>` tag shows ([`img`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Img<'a> {
	/// `src`, entities decoded (never empty).
	pub src:   Cow<'a, str>,
	/// `alt`, entities decoded (empty when missing).
	pub alt:   Cow<'a, str>,
	/// `title`, entities decoded.
	pub title: Option<Cow<'a, str>>,
	/// `width` / `height`, when valid CSS lengths ([`length`]).
	pub size:  ImageSize,
}

impl Img<'_> {
	/// The image owning its strings.
	pub fn into_owned(self) -> Img<'static> {
		Img {
			src:   Cow::Owned(self.src.into_owned()),
			alt:   Cow::Owned(self.alt.into_owned()),
			title: self.title.map(|t| Cow::Owned(t.into_owned())),
			size:  self.size,
		}
	}
}

/// The image of `tag` (one whole tag [`tag_len`] accepted) when it is an
/// `<img>` open tag with a non-empty `src`.
///
/// Attribute names are ASCII-case-insensitive and the first of a name wins
/// (as in HTML); values are double-quoted, single-quoted or unquoted, with
/// their character references decoded. Attributes other than `src`, `alt`,
/// `title`, `width` and `height` are ignored, as are sizes [`length`]
/// rejects.
pub fn img(tag: &str) -> Option<Img<'_>> {
	/// The attributes read, in the order of `values`.
	const NAMES: [&str; 5] = ["src", "alt", "title", "width", "height"];
	if is_closing(tag) || !tag_name(tag).eq_ignore_ascii_case("img") {
		return None;
	}
	let body = &tag[1 + "img".len()..tag.len() - 1];
	let body = body.strip_suffix('/').unwrap_or(body);
	let mut values = [None; NAMES.len()];
	for (name, value) in attributes(body) {
		if let Some(i) = NAMES.iter().position(|n| n.eq_ignore_ascii_case(name)) {
			values[i].get_or_insert(value);
		}
	}
	let [src, alt, title, width, height] = values;
	let src = decode(src?.trim_ascii());
	if src.is_empty() {
		return None;
	}
	Some(Img {
		src,
		alt: alt.map_or_else(Default::default, decode),
		title: title.map(decode),
		size: ImageSize {
			width:  width.and_then(|w| length(&decode(w))),
			height: height.and_then(|h| length(&decode(h))),
		},
	})
}

/// The attributes of a tag's `body` (after its name, before its `>` and any
/// self-closing `/`): each name and raw value (empty when it has none).
fn attributes(body: &str) -> impl Iterator<Item = (&str, &str)> {
	/// The first offset from `i` on that is not whitespace.
	fn skip_space(b: &[u8], mut i: usize) -> usize {
		while b.get(i).is_some_and(u8::is_ascii_whitespace) {
			i += 1;
		}
		i
	}
	let b = body.as_bytes();
	let mut at = 0;
	std::iter::from_fn(move || {
		at = skip_space(b, at);
		while b.get(at) == Some(&b'/') {
			at = skip_space(b, at + 1);
		}
		if at >= b.len() {
			return None;
		}
		let start = at;
		at += 1;
		while b
			.get(at)
			.is_some_and(|&c| !c.is_ascii_whitespace() && !matches!(c, b'=' | b'/'))
		{
			at += 1;
		}
		let name = &body[start..at];
		let eq = skip_space(b, at);
		if b.get(eq) != Some(&b'=') {
			return Some((name, ""));
		}
		at = skip_space(b, eq + 1);
		let value = if let Some(&q @ (b'"' | b'\'')) = b.get(at) {
			let end = memchr::memchr(q, &b[at + 1..]).map_or(b.len(), |n| at + 1 + n);
			let value = &body[at + 1..end];
			at = (end + 1).min(b.len());
			value
		} else {
			let start = at;
			while b.get(at).is_some_and(|c| !c.is_ascii_whitespace()) {
				at += 1;
			}
			&body[start..at]
		};
		Some((name, value))
	})
}

/// The value of attribute `name` (ASCII-case-insensitive, the first of
/// that name) of `tag` (one whole open tag [`tag_len`] accepted), its
/// character references decoded; empty for an attribute without a value.
pub fn attr<'t>(tag: &'t str, name: &str) -> Option<Cow<'t, str>> {
	let start = 1 + name_len(tag.as_bytes(), 1);
	let body = tag.get(start..tag.len().saturating_sub(1))?;
	let body = body.strip_suffix('/').unwrap_or(body);
	attributes(body)
		.find(|(n, _)| n.eq_ignore_ascii_case(name))
		.map(|(_, value)| decode(value))
}

/// `s` with its character references decoded (borrowed when it has none).
pub fn decode(s: &str) -> Cow<'_, str> {
	if !s.contains('&') {
		return Cow::Borrowed(s);
	}
	let mut out = String::with_capacity(s.len());
	let mut rest = s;
	while let Some(i) = rest.find('&') {
		out.push_str(&rest[..i]);
		if let Some((text, len)) = entity::decode(&rest[i..]) {
			out.push_str(&text);
			rest = &rest[i + len..];
		} else {
			out.push('&');
			rest = &rest[i + 1..];
		}
	}
	out.push_str(rest);
	Cow::Owned(out)
}

/// The CSS length `value` writes, surrounding whitespace aside: a number of
/// digits with at most one `.`, then no unit (px), `px`, `%`, `vw`, `vh`,
/// `ch` or `em` in any case. `None` for anything else (signs, exponents,
/// `auto`, other units).
pub fn length(value: &str) -> Option<Length> {
	let v = value.trim_ascii();
	let digits = v
		.bytes()
		.take_while(|&c| c.is_ascii_digit() || c == b'.')
		.count();
	let (number, suffix) = v.split_at(digits);
	if !number.bytes().any(|c| c.is_ascii_digit()) {
		return None;
	}
	let value: f32 = number.parse().ok()?;
	if !value.is_finite() {
		return None;
	}
	let unit = [
		("", LengthUnit::Px),
		("px", LengthUnit::Px),
		("%", LengthUnit::Percent),
		("vw", LengthUnit::Vw),
		("vh", LengthUnit::Vh),
		("ch", LengthUnit::Ch),
		("em", LengthUnit::Em),
	]
	.into_iter()
	.find_map(|(name, unit)| suffix.eq_ignore_ascii_case(name).then_some(unit))?;
	Some(Length { value, unit })
}

/// Whether `text` (an HTML block's) is one or more `<img>` tags with a
/// `src` ([`img`]) and nothing but whitespace around them.
pub fn only_images(text: &str) -> bool {
	let mut rest = text.trim_ascii_start();
	if rest.is_empty() {
		return false;
	}
	while !rest.is_empty() {
		let Some(len) = tag_len(rest) else {
			return false;
		};
		if img(&rest[..len]).is_none() {
			return false;
		}
		rest = rest[len..].trim_ascii_start();
	}
	true
}

/// Whether the inline parser reads tag `name` as something other than raw
/// HTML (`<br>` a hard break, `<span>` and `<text>` nothing, `<code>` a code
/// span): such a tag on its own line stays in its paragraph, and typed, it
/// stays text.
pub fn reread_inline(name: &str) -> bool {
	["br", "span", "text", "code"]
		.iter()
		.any(|t| t.eq_ignore_ascii_case(name))
}

/// The name of a tag [`tag_len`] accepted, as written.
pub fn tag_name(tag: &str) -> &str {
	let start = if tag.starts_with("</") { 2 } else { 1 };
	&tag[start..start + name_len(tag.as_bytes(), start)]
}

/// Whether a tag [`tag_len`] accepted is a closing tag.
pub fn is_closing(tag: &str) -> bool {
	tag.starts_with("</")
}

/// Whether a tag [`tag_len`] accepted is self-closing (`… />`).
pub fn is_self_closing(tag: &str) -> bool {
	tag[..tag.len() - 1].trim_end().ends_with('/')
}

/// How an HTML block ends (CommonMark start conditions 1 to 7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HtmlBlock {
	/// `<pre`, `<script`, `<style`, `<textarea`: ends at a line containing
	/// the matching end tag.
	Raw,
	/// `<!--`: ends at a line containing `-->`.
	Comment,
	/// `<?`: ends at a line containing `?>`.
	Instruction,
	/// `<!` + letter: ends at a line containing `>`.
	Declaration,
	/// `<![CDATA[`: ends at a line containing `]]>`.
	Cdata,
	/// A block-level tag (condition 6): ends at a blank line.
	Block,
	/// A lone complete tag (condition 7): ends at a blank line or before
	/// Markdown ([`Self::ends_before`]). Unlike CommonMark, it interrupts a
	/// paragraph: a tag on its own line under text (an agent prompt's
	/// `</done>`) stays on its own line, as raw HTML shows as its source.
	Tag,
}

impl HtmlBlock {
	/// The block starting at `line` (the text after the indentation), if any.
	pub fn start(line: &str) -> Option<Self> {
		let b = line.as_bytes();
		if b.first() != Some(&b'<') {
			return None;
		}
		if line.starts_with("<!--") {
			return Some(Self::Comment);
		}
		if line.starts_with("<?") {
			return Some(Self::Instruction);
		}
		if line.starts_with("<![CDATA[") {
			return Some(Self::Cdata);
		}
		if b.get(1) == Some(&b'!') && b.get(2).is_some_and(u8::is_ascii_alphabetic) {
			return Some(Self::Declaration);
		}
		let closing = b.get(1) == Some(&b'/');
		let start = if closing { 2 } else { 1 };
		let name = &line[start..start + name_len(b, start)];
		if name.is_empty() {
			return None;
		}
		let after = &b[start + name.len()..];
		let delimited = matches!(after.first(), None | Some(b' ' | b'\t' | b'>'));
		if !closing && delimited && RAW_TAGS.iter().any(|t| t.eq_ignore_ascii_case(name)) {
			return Some(Self::Raw);
		}
		if (delimited || after.starts_with(b"/>"))
			&& BLOCK_TAGS.iter().any(|t| t.eq_ignore_ascii_case(name))
		{
			return Some(Self::Block);
		}
		let tag = tag_len(line)?;
		(!RAW_TAGS.iter().any(|t| t.eq_ignore_ascii_case(name)) && line[tag..].trim().is_empty())
			.then_some(Self::Tag)
	}

	/// Whether `line` ends a block of this kind (blank-line kinds end
	/// before the blank line instead, see [`Self::ends_at_blank`]).
	pub fn ends_at(self, line: &str) -> bool {
		match self {
			Self::Raw => line.match_indices("</").any(|(i, _)| {
				let rest = &line.as_bytes()[i + 2..];
				RAW_TAGS.iter().any(|t| {
					rest.len() > t.len()
						&& rest[..t.len()].eq_ignore_ascii_case(t.as_bytes())
						&& rest[t.len()] == b'>'
				})
			}),
			Self::Comment => line.contains("-->"),
			Self::Instruction => line.contains("?>"),
			Self::Declaration => line.contains('>'),
			Self::Cdata => line.contains("]]>"),
			Self::Block | Self::Tag => false,
		}
	}

	/// Whether a blank line ends (and is not part of) the block.
	pub const fn ends_at_blank(self) -> bool {
		matches!(self, Self::Block | Self::Tag)
	}

	/// Whether the non-blank `line` (the text after `indent` columns), coming
	/// after the block's line `last`, is Markdown again and ends the block
	/// before it.
	///
	/// A lone tag that is no HTML block element (`<instructions>`, `<done>`)
	/// wraps Markdown, as agent prompts write it: the block ends at the first
	/// line after a finished tag (`last` ends in `>`) that is neither markup
	/// nor indented 4+ columns. CommonMark keeps that Markdown in the block
	/// as literal HTML up to the next blank line; HTML block elements
	/// (`<div>`, `<details>`) still do.
	pub fn ends_before(self, last: &str, line: &str, indent: usize) -> bool {
		self == Self::Tag && indent < 4 && last.trim_end().ends_with('>') && !starts_markup(line)
	}
}

/// HTML's void elements: they take no closing tag.
const VOID: &[&str] = &[
	"area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
	"track", "wbr",
];

/// What a tag does to the elements open around it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TagKind {
	/// `<name …>`: opens one.
	Open,
	/// `</name>`: closes one.
	Close,
	/// `<name … />` or a void element (`<br>`): opens nothing.
	Empty,
}

/// Whether `name` is one of HTML's void elements (`br`, `img`, …), which
/// take no closing tag; any case.
pub fn is_void(name: &str) -> bool {
	VOID.iter().any(|v| v.eq_ignore_ascii_case(name))
}

/// The kind and name of `raw` when it is one whole tag, as HTML reads it
/// (void elements open nothing); `None` for anything else (comments, text,
/// a tag with more after it).
pub fn html_tag(raw: &str) -> Option<(TagKind, &str)> {
	if tag_len(raw) != Some(raw.len()) {
		return None;
	}
	let name = tag_name(raw);
	let kind = if is_closing(raw) {
		TagKind::Close
	} else if is_self_closing(raw) || is_void(name) {
		TagKind::Empty
	} else {
		TagKind::Open
	};
	Some((kind, name))
}

/// The elements open after `tags` (kinds and names in order), outermost
/// first: a closing tag closes the innermost open element `same` names
/// alike, and every element opened inside it.
///
/// With [`needs_closing`], what editors close typed tags by.
pub fn open_elements<'a>(
	tags: impl IntoIterator<Item = (TagKind, &'a str)>,
	same: impl Fn(&str, &str) -> bool,
) -> Vec<&'a str> {
	let mut stack = Vec::new();
	for (kind, name) in tags {
		match kind {
			TagKind::Open => stack.push(name),
			TagKind::Close => {
				if let Some(i) = stack.iter().rposition(|n| same(n, name)) {
					stack.truncate(i);
				}
			},
			TagKind::Empty => {},
		}
	}
	stack
}

/// Whether element `name`, opened inside the elements `open`
/// ([`open_elements`], outermost first) and followed by the tags `after`,
/// still lacks its closing tag.
///
/// It does when the closing tags of its name that follow at its level,
/// before one of another name ends the element around them, number fewer
/// than it and the elements of its name it directly sits in.
pub fn needs_closing<'a>(
	open: &[&str],
	name: &str,
	after: impl IntoIterator<Item = (TagKind, &'a str)>,
	same: impl Fn(&str, &str) -> bool,
) -> bool {
	let nested = open.iter().rev().take_while(|n| same(n, name)).count();
	let mut stack = Vec::new();
	let mut closes = 0;
	for (kind, tag) in after {
		match kind {
			TagKind::Open => stack.push(tag),
			TagKind::Empty => {},
			TagKind::Close => {
				if let Some(i) = stack.iter().rposition(|n| same(n, tag)) {
					stack.truncate(i);
					continue;
				}
				// It closes an element opened before `after`.
				stack.clear();
				if !same(tag, name) {
					break;
				}
				closes += 1;
				if closes > nested {
					return false;
				}
			},
		}
	}
	true
}

/// What a piece of raw HTML is, as the views color it ([`html_tokens`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HtmlToken {
	/// Text between tags, and the spaces between a tag's attributes.
	Text,
	/// `<`, `</`, `>`, `/>` and an attribute's `=`.
	Punct,
	/// A tag name.
	Name,
	/// An attribute name.
	Attr,
	/// An attribute value, quotes included.
	Value,
	/// A comment, declaration, processing instruction or CDATA section.
	Comment,
}

impl HtmlToken {
	/// The `.tk-*` class of stencil-highlight's sheet the views color it with;
	/// `None` for text, which keeps the prose color.
	pub const fn class(self) -> Option<&'static str> {
		match self {
			Self::Text => None,
			Self::Punct => Some("tk-punct"),
			Self::Name => Some("tk-tag"),
			Self::Attr => Some("tk-property"),
			Self::Value => Some("tk-string"),
			Self::Comment => Some("tk-comment"),
		}
	}
}

/// Splits raw HTML ([`crate::Block::Html`], [`crate::Inline::Html`]) into
/// the pieces the views color.
///
/// Each piece goes to `emit` in order; together they are all of `raw`. Tags
/// split into punctuation, name, attributes and values; comments,
/// declarations, processing instructions and CDATA stay whole (to the end
/// of `raw` when unterminated); the rest is text.
pub fn html_tokens<'s>(raw: &'s str, mut emit: impl FnMut(HtmlToken, &'s str)) {
	let b = raw.as_bytes();
	let (mut text, mut at) = (0, 0);
	while let Some(i) = memchr::memchr(b'<', &b[at..]) {
		let lt = at + i;
		let rest = &raw[lt..];
		let special = special_len(rest);
		let Some(len) = special.or_else(|| tag_len(rest)) else {
			at = lt + 1;
			continue;
		};
		if text < lt {
			emit(HtmlToken::Text, &raw[text..lt]);
		}
		if special.is_some() {
			emit(HtmlToken::Comment, &rest[..len]);
		} else {
			tag_tokens(&rest[..len], &mut emit);
		}
		at = lt + len;
		text = at;
	}
	if text < raw.len() {
		emit(HtmlToken::Text, &raw[text..]);
	}
}

/// Bytes through the outer SVG and its XML epilogue. Nested viewports,
/// quoted attributes, comments and CDATA cannot end the drawing early.
pub fn svg_end(src: &str) -> Option<usize> {
	let mut rest = src;
	let mut depth = 0;
	loop {
		let lt = rest.find('<')?;
		if depth == 0 && !rest[..lt].trim().is_empty() {
			return None;
		}
		rest = &rest[lt..];
		if let Some(len) = special_len(rest) {
			rest = &rest[len..];
			continue;
		}
		let (tag, tail) = rest.split_at(tag_len(rest)?);
		rest = tail;
		if tag_name(tag) != "svg" {
			if depth == 0 {
				return None;
			}
			continue;
		}
		if is_closing(tag) {
			if depth == 0 {
				return None;
			}
			depth -= 1;
		} else if !is_self_closing(tag) {
			depth += 1;
		}
		if depth == 0 {
			loop {
				let next = rest.trim_start();
				if !next.starts_with("<!--") && !next.starts_with("<?") {
					// More XML (e.g. a sibling drawing) belongs to the same
					// fence. A trailing `<` may still become a tag as it streams.
					if next == "<" || starts_markup(next) {
						return None;
					}
					return Some(src.len() - rest.len());
				}
				rest = &next[special_len(next)?..];
			}
		}
	}
}

/// Length of the comment, CDATA section, processing instruction or
/// declaration at the start of `s`: to its terminator, or all of `s`.
fn special_len(s: &str) -> Option<usize> {
	let (open, close) = [("<!--", "-->"), ("<![CDATA[", "]]>"), ("<?", "?>")]
		.into_iter()
		.find(|(open, _)| s.starts_with(open))
		.or_else(|| {
			s.as_bytes()
				.get(2)
				.filter(|c| s.starts_with("<!") && c.is_ascii_alphabetic())
				.map(|_| ("<!", ">"))
		})?;
	Some(
		s[open.len()..]
			.find(close)
			.map_or(s.len(), |end| open.len() + end + close.len()),
	)
}

/// [`html_tokens`] of a tag [`tag_len`] accepted.
fn tag_tokens<'s>(tag: &'s str, emit: &mut impl FnMut(HtmlToken, &'s str)) {
	let open = if is_closing(tag) { 2 } else { 1 };
	let name = open + name_len(tag.as_bytes(), open);
	let close = if is_self_closing(tag) {
		tag[..tag.len() - 1].trim_end().len() - 1
	} else {
		tag.len() - 1
	}
	.max(name);
	emit(HtmlToken::Punct, &tag[..open]);
	emit(HtmlToken::Name, &tag[open..name]);
	let attrs = &tag[name..close];
	let b = attrs.as_bytes();
	let mut at = 0;
	let mut value = false;
	while at < b.len() {
		let c = b[at];
		let until = |stop: fn(&u8) -> bool| b[at..].iter().position(stop).map_or(b.len(), |n| at + n);
		let (token, end) = match c {
			_ if c.is_ascii_whitespace() => (HtmlToken::Text, until(|c| !c.is_ascii_whitespace())),
			b'=' => (HtmlToken::Punct, at + 1),
			b'"' | b'\'' => {
				let end = memchr::memchr(c, &b[at + 1..]).map_or(b.len(), |n| at + n + 2);
				(HtmlToken::Value, end)
			},
			_ if value => (HtmlToken::Value, until(u8::is_ascii_whitespace)),
			_ => (HtmlToken::Attr, until(|c| c.is_ascii_whitespace() || *c == b'=')),
		};
		emit(token, &attrs[at..end]);
		if token != HtmlToken::Text {
			value = c == b'=';
		}
		at = end;
	}
	emit(HtmlToken::Punct, &tag[close..]);
}
