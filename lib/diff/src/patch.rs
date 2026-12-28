//! Unified patch parsing, including raw-byte patches from repositories with
//! legacy encodings.

use std::{borrow::Cow, fmt};

/// A line range in a unified hunk header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
	/// First line, or the preceding line for an empty range.
	pub start: u32,
	/// Number of lines.
	pub count: u32,
}

/// The ranges and optional section in a unified hunk header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HunkHeader<'a> {
	/// Old-side range.
	pub old:     Range,
	/// New-side range.
	pub new:     Range,
	/// Context following the closing delimiter, without surrounding whitespace.
	pub section: Option<&'a str>,
}

impl<'a> HunkHeader<'a> {
	/// Parses a unified hunk header, defaulting omitted counts to one.
	pub fn parse(line: &'a str) -> Option<Self> {
		let rest = line.strip_prefix("@@ -")?;
		let (ranges, section) = rest.split_once(" @@")?;
		let (old, new) = ranges.split_once(" +")?;
		fn range(text: &str) -> Option<Range> {
			let (start, count) = text.split_once(',').unwrap_or((text, "1"));
			Some(Range { start: start.trim().parse().ok()?, count: count.trim().parse().ok()? })
		}
		let section = section.trim();
		Some(Self {
			old:     range(old)?,
			new:     range(new)?,
			section: (!section.is_empty()).then_some(section),
		})
	}
}

impl fmt::Display for HunkHeader<'_> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		fn range(f: &mut fmt::Formatter<'_>, range: Range) -> fmt::Result {
			write!(f, "{}", range.start)?;
			if range.count != 1 {
				write!(f, ",{}", range.count)?;
			}
			Ok(())
		}
		write!(f, "@@ -")?;
		range(f, self.old)?;
		write!(f, " +")?;
		range(f, self.new)?;
		write!(f, " @@")?;
		if let Some(section) = self.section {
			write!(f, " {section}")?;
		}
		Ok(())
	}
}

/// Added and removed line counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Diffstat {
	/// Added lines.
	pub added:   usize,
	/// Removed lines.
	pub removed: usize,
}

impl fmt::Display for Diffstat {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "+{} −{}", self.added, self.removed)
	}
}

/// The side or sides a body line belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
	/// Present on both sides.
	Context,
	/// Present on the old side only.
	Removed,
	/// Present on the new side only.
	Added,
}

/// A borrowed hunk body line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PatchLine<'a> {
	/// Line classification.
	pub kind:   LineKind,
	/// Old line number, if present.
	pub old:    Option<u32>,
	/// New line number, if present.
	pub new:    Option<u32>,
	/// Bytes after the marker.
	pub text:   &'a [u8],
	/// Whether the next line marks a missing terminal newline.
	pub no_eol: bool,
}

/// A hunk with its original header and counted body lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatchHunk<'a> {
	/// Original header bytes.
	pub header:    &'a [u8],
	/// Parsed old range start.
	pub old_start: u32,
	/// Parsed old range count.
	pub old_lines: u32,
	/// Parsed new range start.
	pub new_start: u32,
	/// Parsed new range count.
	pub new_lines: u32,
	/// Body lines.
	pub lines:     Vec<PatchLine<'a>>,
}

impl PatchHunk<'_> {
	/// Returns the original section text, including its leading space.
	pub fn context(&self) -> &[u8] {
		let inner = &self.header[2.min(self.header.len())..];
		inner
			.windows(2)
			.position(|w| w == b"@@")
			.map_or_default(|at| &inner[at + 2..])
	}
}

/// One file section of a unified patch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilePatch<'a> {
	/// Original section including its trailing newline, when present.
	pub raw:         &'a [u8],
	/// Lines before the first hunk.
	pub header:      Vec<&'a [u8]>,
	/// Original header bytes including line terminators.
	pub header_text: &'a [u8],
	/// Decoded destination path, falling back to the source or diff header.
	pub path:        Option<Cow<'a, [u8]>>,
	/// Git reports binary content.
	pub binary:      bool,
	/// Parsed hunks.
	pub hunks:       Vec<PatchHunk<'a>>,
}

impl FilePatch<'_> {
	/// Whether this patch creates a file.
	pub fn creates(&self) -> bool {
		self
			.header
			.iter()
			.any(|l| l.starts_with(b"new file mode") || *l == b"--- /dev/null")
	}

	/// Whether this patch deletes a file.
	pub fn deletes(&self) -> bool {
		self
			.header
			.iter()
			.any(|l| l.starts_with(b"deleted file mode") || *l == b"+++ /dev/null")
	}

	/// Whether this patch renames a file.
	pub fn renames(&self) -> bool {
		self.header.iter().any(|l| l.starts_with(b"rename from "))
	}

	/// The decoded path the file was renamed or copied from.
	pub fn source(&self) -> Option<Cow<'_, [u8]>> {
		self.header.iter().find_map(|l| {
			let from = l
				.strip_prefix(b"rename from ")
				.or_else(|| l.strip_prefix(b"copy from "))?;
			path(from, b"")
		})
	}

	/// Returns added and removed counts as 32-bit values for git models.
	pub fn counts(&self) -> (u32, u32) {
		let stat = self.stats();
		(
			u32::try_from(stat.added).unwrap_or(u32::MAX),
			u32::try_from(stat.removed).unwrap_or(u32::MAX),
		)
	}

	/// Counts added and removed lines.
	pub fn stats(&self) -> Diffstat {
		let mut stat = Diffstat::default();
		for line in self.hunks.iter().flat_map(|h| &h.lines) {
			match line.kind {
				LineKind::Added => stat.added += 1,
				LineKind::Removed => stat.removed += 1,
				LineKind::Context => {},
			}
		}
		stat
	}
}

/// Parses UTF-8 unified diff text, borrowing its file and line contents.
pub fn parse_patch(text: &str) -> Vec<FilePatch<'_>> {
	parse_patch_bytes(text.as_bytes())
}

/// Parses unified diff bytes without decoding repository file content.
pub fn parse_patch_bytes(text: &[u8]) -> Vec<FilePatch<'_>> {
	let mut sections = Vec::new();
	let mut start = 0;
	let mut offset = 0;
	let mut left = (0_u32, 0_u32);
	let mut saw_pair = false;
	let mut lines = text.split_inclusive(|b| *b == b'\n').peekable();
	while let Some(raw) = lines.next() {
		let line = raw.strip_suffix(b"\n").unwrap_or(raw);
		let pair =
			line.starts_with(b"--- ") && lines.peek().is_some_and(|next| next.starts_with(b"+++ "));
		if (line.starts_with(b"diff --git ") || (pair && saw_pair && left == (0, 0)))
			&& offset > start
		{
			sections.push(&text[start..offset]);
			start = offset;
			saw_pair = false;
			left = (0, 0);
		}
		if pair && left == (0, 0) {
			saw_pair = true;
		} else if left != (0, 0) {
			match line.first() {
				Some(b' ') | None => {
					left.0 = left.0.saturating_sub(1);
					left.1 = left.1.saturating_sub(1);
				},
				Some(b'-') => left.0 = left.0.saturating_sub(1),
				Some(b'+') => left.1 = left.1.saturating_sub(1),
				_ => {},
			}
		}
		if line.starts_with(b"@@ ") {
			let end = line.windows(3).position(|w| w == b" @@").map(|i| i + 3);
			if let Some(header) = end
				.and_then(|end| std::str::from_utf8(&line[..end]).ok())
				.and_then(HunkHeader::parse)
			{
				left = (header.old.count, header.new.count);
			}
		}
		offset += raw.len();
	}
	if start < text.len() {
		sections.push(&text[start..]);
	}
	sections.into_iter().map(parse_section).collect()
}

fn parse_section(section: &[u8]) -> FilePatch<'_> {
	let mut file = FilePatch { raw: section, header_text: section, ..FilePatch::default() };
	let mut old_path = None;
	let mut new_path = None;
	let mut git_path = None;
	let mut left = (0_u32, 0_u32);
	let mut next = (0_u32, 0_u32);
	let mut offset = 0;
	for raw in section.split_inclusive(|b| *b == b'\n') {
		let line = raw.strip_suffix(b"\n").unwrap_or(raw);
		let at = offset;
		offset += raw.len();
		if line.starts_with(b"\\") {
			if let Some(last) = file.hunks.last_mut().and_then(|h| h.lines.last_mut()) {
				last.no_eol = true;
			}
			continue;
		}
		if (left.0 > 0 || left.1 > 0)
			&& let Some(hunk) = file.hunks.last_mut()
		{
			let (kind, body) = match line.first() {
				None => (LineKind::Context, line),
				Some(b' ') => (LineKind::Context, &line[1..]),
				Some(b'-') => (LineKind::Removed, &line[1..]),
				Some(b'+') => (LineKind::Added, &line[1..]),
				_ => (LineKind::Context, line),
			};
			let old = kind != LineKind::Added && left.0 > 0;
			let new = kind != LineKind::Removed && left.1 > 0;
			if (line.is_empty() || matches!(line.first(), Some(b' ' | b'-' | b'+'))) && (old || new) {
				let old = old.then(|| {
					left.0 -= 1;
					let n = next.0;
					next.0 = next.0.saturating_add(1);
					n
				});
				let new = new.then(|| {
					left.1 -= 1;
					let n = next.1;
					next.1 = next.1.saturating_add(1);
					n
				});
				hunk
					.lines
					.push(PatchLine { kind, old, new, text: body, no_eol: false });
				continue;
			}
		}
		let line = line.strip_suffix(b"\r").unwrap_or(line);
		let header_end = line.windows(3).position(|w| w == b" @@").map(|i| i + 3);
		if let Some(h) = header_end
			.and_then(|end| std::str::from_utf8(&line[..end]).ok())
			.and_then(HunkHeader::parse)
		{
			if file.hunks.is_empty() {
				file.header_text = &section[..at];
			}
			left = (h.old.count, h.new.count);
			next = (h.old.start, h.new.start);
			file.hunks.push(PatchHunk {
				header:    line,
				old_start: h.old.start,
				old_lines: h.old.count,
				new_start: h.new.start,
				new_lines: h.new.count,
				lines:     Vec::new(),
			});
		} else if file.hunks.is_empty() && !line.is_empty() {
			file.binary |= line.starts_with(b"Binary files ") || line == b"GIT binary patch";
			file.header.push(line);
			if let Some(p) = line.strip_prefix(b"+++ ") {
				new_path = path(p, b"b/").or(new_path);
			}
			if let Some(p) = line.strip_prefix(b"--- ") {
				old_path = path(p, b"a/").or(old_path);
			}
			if let Some(p) = line
				.strip_prefix(b"rename to ")
				.or_else(|| line.strip_prefix(b"copy to "))
			{
				new_path = path(p, b"").or(new_path);
			}
			if let Some(p) = line.strip_prefix(b"diff --git ") {
				let destination = if p.first() == Some(&b'"') {
					quoted_end(p)
						.and_then(|end| p.get(end + 1..))
						.and_then(|p| p.strip_prefix(b" "))
				} else {
					p.windows(4)
						.rposition(|w| w == b" \"b/")
						.or_else(|| p.windows(3).rposition(|w| w == b" b/"))
						.map(|i| &p[i + 1..])
				};
				if let Some(p) = destination {
					git_path = path(p, b"b/").or(git_path);
				}
			}
		}
	}
	file.path = new_path.or(old_path).or(git_path);
	file
}

/// Returns the byte offset of the closing quote without decoding the path.
#[must_use]
pub fn quoted_end(value: &[u8]) -> Option<usize> {
	if value.first() != Some(&b'"') {
		return None;
	}
	let mut escape = false;
	for (index, &byte) in value.iter().enumerate().skip(1) {
		if escape {
			escape = false;
		} else if byte == b'\\' {
			escape = true;
		} else if byte == b'"' {
			return Some(index);
		}
	}
	None
}

fn path<'a>(value: &'a [u8], prefix: &[u8]) -> Option<Cow<'a, [u8]>> {
	let value = value.split(|b| *b == b'\t').next()?;
	if value.is_empty() || value == b"/dev/null" {
		return None;
	}
	if value.first() != Some(&b'"') {
		return Some(Cow::Borrowed(value.strip_prefix(prefix).unwrap_or(value)));
	}
	let end = quoted_end(value)?;
	decode_quoted(&value[1..end], prefix)
}

/// Returns the decoded UTF-8 path and the text following its closing quote.
#[must_use]
pub fn quoted_path(text: &str) -> Option<(String, &str)> {
	let end = quoted_end(text.as_bytes())?;
	let bytes = decode_quoted(&text.as_bytes()[1..end], b"")?;
	Some((String::from_utf8(bytes.into_owned()).ok()?, &text[end + 1..]))
}

fn decode_quoted<'a>(quoted: &'a [u8], prefix: &[u8]) -> Option<Cow<'a, [u8]>> {
	if !quoted.contains(&b'\\') {
		return Some(Cow::Borrowed(quoted.strip_prefix(prefix).unwrap_or(quoted)));
	}
	let mut decoded = Vec::with_capacity(quoted.len());
	let mut i = 0;
	while i < quoted.len() {
		let byte = quoted[i];
		i += 1;
		if byte != b'\\' {
			decoded.push(byte);
			continue;
		}
		let escape = *quoted.get(i)?;
		i += 1;
		match escape {
			b'0'..=b'7' => {
				let mut number = u16::from(escape - b'0');
				for _ in 0..2 {
					let digit = *quoted.get(i)?;
					if !(b'0'..=b'7').contains(&digit) {
						return None;
					}
					number = number * 8 + u16::from(digit - b'0');
					i += 1;
				}
				decoded.push(u8::try_from(number).ok()?);
			},
			b'a' => decoded.push(7),
			b'b' => decoded.push(8),
			b't' => decoded.push(b'\t'),
			b'n' => decoded.push(b'\n'),
			b'v' => decoded.push(11),
			b'f' => decoded.push(12),
			b'r' => decoded.push(b'\r'),
			b'\\' | b'"' => decoded.push(escape),
			_ => return None,
		}
	}
	if decoded.starts_with(prefix) {
		decoded.drain(..prefix.len());
	}
	Some(Cow::Owned(decoded))
}
