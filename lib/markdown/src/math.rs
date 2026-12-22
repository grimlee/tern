//! TeX math delimiters, following omp's shared delimiter grammar: inline and
//! display spans (`$…$`, `$$…$$`, `\(…\)`, `\[…\]`) with pandoc's
//! anti-currency rules and no words between dollars, own-line display
//! blocks, and bare `\begin{env}` math environments. [`Math::Strict`] reads
//! dollars warily, for prose that mixes TeX with shell.

use std::{mem, ops::Range};

/// Which math a parse reads ([`crate::Options::math`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Math {
	/// None: every delimiter is text, as in a Word document full of prices.
	Off,
	/// Every delimiter, `$` by pandoc's anti-currency rules, and no `$`
	/// closing right before a `{`: `${a}-${b}` is two template interpolations,
	/// not the formula `{a}-` ([`Self::span`]).
	#[default]
	On,
	/// As [`Self::On`], but a `$` or `$$` span stands apart from the words
	/// around it: no letter or digit before its opener, no whitespace inside
	/// its delimiters (unless a `$$` span fills its line), no letter, digit,
	/// `{` or `(` after its closer. A model thinking aloud writes shell beside
	/// its TeX: `R=$HOME`, `${A}${B}`, `$(a)$(b)` and `kill $$ || echo $$`
	/// stay text, `$x$`, `($\sum_i x_i$)` and `$k$-th` typeset.
	Strict,
	/// Only `$$…$$` (inline spans and own-line `$$` blocks); single `$`,
	/// `\(...\)`, `\[...\]` and bare `\begin{env}` stay text.
	Double,
}

/// A math span found in inline text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
	/// `$$` or `\[`.
	pub display: bool,
	/// The source between the delimiters.
	pub body:    Range<usize>,
	/// Offset one past the closing delimiter.
	pub end:     usize,
}

impl Math {
	/// The math span opened at `s[at..]`, if this reads one.
	///
	/// The caller has already consumed backslash escapes before `at`, so an
	/// opener here is never escaped. `$` spans may not cross a line nor close
	/// inside a `{…}` group, the opener may not be followed by whitespace,
	/// the closer may not follow whitespace nor precede a digit (`$20 and $30`
	/// is prose) or a `{` (`${a}-${b}` is code); `$$` bodies must not be
	/// blank, and no dollar body may read as words ([`words`]: `with $$ ig,
	/// and only on $$ close` talks about the delimiter). A body containing a
	/// backtick is prose, not math. [`Self::Strict`] adds its rules to the
	/// dollars'.
	pub fn span(self, s: &str, at: usize) -> Option<Span> {
		if self == Self::Off {
			return None;
		}
		let b = s.as_bytes();
		let (display, width, close) = match (b.get(at), b.get(at + 1)) {
			(Some(b'$'), Some(b'$')) => (true, 2, None),
			(Some(b'$'), _) if self != Self::Double => (false, 1, None),
			(Some(b'\\'), Some(b'(')) if self != Self::Double => (false, 2, Some("\\)")),
			(Some(b'\\'), Some(b'[')) if self != Self::Double => (true, 2, Some("\\]")),
			_ => return None,
		};
		let strict = self == Self::Strict && close.is_none();
		if strict && at > 0 && b[at - 1].is_ascii_alphanumeric() {
			return None;
		}
		let start = at + width;
		let close_at = match (width, close) {
			(1, _) => self.dollar_closer(s, start)?,
			(_, Some(closer)) => closer_at(s, closer, start)?,
			_ => {
				let close_at = closer_at(s, "$$", start)?;
				let body = &s[start..close_at];
				let end = close_at + 2;
				let apart = !strict
					|| self.closes_before(b.get(end).copied())
						&& (body.trim_ascii().len() == body.len() || alone(s, at, end));
				if body.trim().is_empty() || !apart {
					return None;
				}
				close_at
			},
		};
		let body = &s[start..close_at];
		if body.contains('`') || close.is_none() && words(body) {
			return None;
		}
		Some(Span { display, body: start..close_at, end: close_at + width })
	}

	/// Offset of the `$` closing an inline span whose body starts at `from`.
	///
	/// A `$` inside an open `{…}` group belongs to the body, as `MathJax`
	/// scans it: `$\colorbox{yellow}{$x$}$` is one span whose `\colorbox`
	/// text switches back to math.
	fn dollar_closer(self, s: &str, from: usize) -> Option<usize> {
		let b = s.as_bytes();
		if matches!(b.get(from), None | Some(b' ' | b'\t' | b'\n' | b'$')) {
			return None;
		}
		let mut depth = 0usize;
		let mut i = from;
		while i < b.len() {
			match b[i] {
				b'\\' => i += 1,
				b'\n' => return None,
				b'{' => depth += 1,
				b'}' => depth = depth.saturating_sub(1),
				b'$' if depth > 0 => {},
				b'$' => {
					if matches!(b[i - 1], b' ' | b'\t') {
						return None;
					}
					let next = b.get(i + 1).copied();
					if self.closes_before(next) {
						return (!s[from..i].trim().is_empty()).then_some(i);
					}
					// A `$` opening `${…}`, or strictly any word, is the next
					// interpolation: the text is code, and no later `$` closes.
					if self == Self::Strict || next == Some(b'{') {
						return None;
					}
				},
				_ => {},
			}
			i += 1;
		}
		None
	}

	/// Whether a closing `$` may precede `next`: never a digit (`$5 and $6`
	/// is prose) nor a `{` (`${x}` opening right after), and strictly no
	/// letter or `(` either (shell's `$HOME`, `$(cmd)`). The source writer
	/// asks it before writing `$tex$` ahead of text.
	pub(crate) fn closes_before(self, next: Option<u8>) -> bool {
		next.is_none_or(|c| match self {
			Self::Strict => !c.is_ascii_alphanumeric() && !matches!(c, b'{' | b'('),
			Self::On | Self::Double | Self::Off => !c.is_ascii_digit() && c != b'{',
		})
	}
}

/// Whether a dollar span's `body` is words, not TeX: two words of two or more
/// letters side by side (punctuation around them aside) and no backslash.
/// Math mode drops the space between them (`$$so on$$` sets "soon"), and
/// only a command (`\text`, `\mathrm`, `\,`) could have kept it.
fn words(body: &str) -> bool {
	if body.contains('\\') {
		return false;
	}
	let word = |w: &str| {
		let w = w.trim_matches(|c: char| c.is_ascii_punctuation());
		w.chars().all(char::is_alphabetic) && w.chars().nth(1).is_some()
	};
	let mut after_word = false;
	body
		.split_whitespace()
		.map(word)
		.any(|w| mem::replace(&mut after_word, w) && w)
}

/// Whether `s[at..end]` fills its lines: only spaces and tabs before it on
/// its first line and after it on its last.
fn alone(s: &str, at: usize, end: usize) -> bool {
	let blank = |c: &u8| matches!(c, b' ' | b'\t');
	s.as_bytes()[..at]
		.iter()
		.rev()
		.take_while(|&&c| c != b'\n')
		.all(blank)
		&& s.as_bytes()[end..]
			.iter()
			.take_while(|&&c| c != b'\n')
			.all(blank)
}

/// Offset of the first `closer` at or after `from` that an odd run of
/// backslashes (back to `from`) does not escape.
pub(crate) fn closer_at(s: &str, closer: &str, from: usize) -> Option<usize> {
	s[from..]
		.match_indices(closer)
		.map(|(i, _)| from + i)
		.find(|&i| {
			s.as_bytes()[from..i]
				.iter()
				.rev()
				.take_while(|&&c| c == b'\\')
				.count()
				.is_multiple_of(2)
		})
}

/// Delimiter lines of an own-line display block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fence {
	/// `$$` … `$$`.
	Dollars,
	/// `\[` … `\]`.
	Brackets,
}

impl Fence {
	/// The opener alone on `line` (up to three spaces of indentation, then
	/// the delimiter and trailing spaces or tabs), if any.
	pub fn open(line: &str) -> Option<Self> {
		let rest = unindent(line)?.trim_end_matches([' ', '\t']);
		match rest {
			"$$" => Some(Self::Dollars),
			"\\[" => Some(Self::Brackets),
			_ => None,
		}
	}

	/// Whether `line` is this block's closer alone on its line.
	pub fn closes(self, line: &str) -> bool {
		let closer = match self {
			Self::Dollars => "$$",
			Self::Brackets => "\\]",
		};
		unindent(line).is_some_and(|rest| rest.trim_end_matches([' ', '\t']) == closer)
	}
}

/// `line` without up to three leading spaces; `None` when indented further.
fn unindent(line: &str) -> Option<&str> {
	let rest = line.trim_start_matches(' ');
	(line.len() - rest.len() <= 3).then_some(rest)
}

/// Math environments that may stand bare (without `$$` / `\[`); the `*` of a
/// starred variant is ignored.
const BARE_ENVIRONMENTS: &[&str] = &[
	"matrix",
	"smallmatrix",
	"pmatrix",
	"bmatrix",
	"Bmatrix",
	"vmatrix",
	"Vmatrix",
	"cases",
	"dcases",
	"rcases",
	"drcases",
	"aligned",
	"alignedat",
	"align",
	"alignat",
	"split",
	"gathered",
	"gatheredat",
	"gather",
	"multline",
	"equation",
	"eqnarray",
	"array",
	"subarray",
];

/// The environment name (with its `*`) of a bare math environment opening
/// `line`: up to three spaces or tabs, then `\begin{name}`.
pub fn env_begin(line: &str) -> Option<&str> {
	let rest = line.trim_start_matches([' ', '\t']);
	if line.len() - rest.len() > 3 {
		return None;
	}
	let rest = rest.strip_prefix("\\begin{")?;
	let letters = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
	let star = usize::from(rest.as_bytes().get(letters) == Some(&b'*'));
	let name = &rest[..letters + star];
	(letters > 0
		&& rest.as_bytes().get(letters + star) == Some(&b'}')
		&& BARE_ENVIRONMENTS.contains(&&name[..letters]))
	.then_some(name)
}

/// Whether `line` contains `\end{name}`.
pub fn env_ends(line: &str, name: &str) -> bool {
	line.match_indices("\\end{").any(|(i, _)| {
		line[i + 5..]
			.strip_prefix(name)
			.is_some_and(|r| r.starts_with('}'))
	})
}

/// Whether a paragraph line directly before a bare environment belongs to
/// it: it ends (before trailing whitespace) with `=`, `(`, `[` or `{`.
pub fn pulls_into_env(line: &str) -> bool {
	line.trim_end().ends_with(['=', '(', '[', '{'])
}
