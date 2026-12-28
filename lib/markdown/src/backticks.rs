//! Backtick runs and the code spans they close, for text read without the
//! rest of Markdown (a streaming source's cut, a commit message).

use std::ops::Range;

use crate::block::{fence_line, list_marker};

/// A backtick run that opens a code span, or that nothing closes.
pub struct BacktickRun {
	/// The code span, backticks included; the run itself when nothing closes
	/// it.
	pub span: Range<usize>,
	/// What the span shows: between its backticks, less one space at each end
	/// when both have one and more than spaces lie between. `None` when
	/// nothing closes the run.
	pub body: Option<Range<usize>>,
}

/// The backtick runs of `text`, in order: a run closes at the next run of
/// the same length, and a single backtick after a backslash opens nothing.
/// `text` is one paragraph: a span may run across its lines.
pub fn backtick_runs(text: &str) -> impl Iterator<Item = BacktickRun> {
	let b = text.as_bytes();
	let run = |at: usize| b[at..].iter().take_while(|&&c| c == b'`').count();
	let mut at = 0;
	std::iter::from_fn(move || {
		loop {
			let start = at + text[at..].find('`')?;
			let len = run(start);
			at = start + len;
			if len == 1 && escaped(b, start) {
				continue;
			}
			let mut from = at;
			while let Some(found) = text[from..].find('`') {
				let close = from + found;
				let n = run(close);
				from = close + n;
				if n == len {
					let mut body = at..close;
					let inner = &b[body.clone()];
					let spacey = |c: &u8| matches!(c, b' ' | b'\n');
					if inner.len() >= 2
						&& inner.first().is_some_and(spacey)
						&& inner.last().is_some_and(spacey)
						&& !inner.iter().all(spacey)
					{
						body = body.start + 1..body.end - 1;
					}
					at = from;
					return Some(BacktickRun { span: start..from, body: Some(body) });
				}
			}
			return Some(BacktickRun { span: start..at, body: None });
		}
	})
}

/// Calls `each` with the ranges of `text` a code span can lie in: its
/// paragraphs, which a blank line, a fenced block or the next list item ends.
/// Fenced blocks and fence lines indented as code are in none.
pub fn code_paragraphs(text: &str, mut each: impl FnMut(Range<usize>)) {
	let (mut start, mut at) = (0, 0);
	// The run that opened the fenced block `at` is in.
	let mut fence: Option<&str> = None;
	for line in text.split_inclusive('\n') {
		let end = at + line.len();
		if let Some(open) = fence {
			if fence_line(line).is_some_and(|(run, info)| info.is_empty() && run.starts_with(open)) {
				fence = None;
			}
			start = end;
		} else {
			let bare = line.trim();
			fence = fence_line(line)
				.filter(|(run, info)| !(run.starts_with('`') && info.contains('`')))
				.map(|(run, _)| run);
			// Indented too far to open a block, a fence line is literal.
			let literal = fence.is_some()
				|| bare.is_empty()
				|| (fence_line(line).is_none() && fence_line(bare).is_some());
			if literal || list_marker(bare).is_some() {
				if start < at {
					each(start..at);
				}
				start = if literal { end } else { at };
			}
		}
		at = end;
	}
	if start < at {
		each(start..at);
	}
}

/// Whether the byte at `at` follows an odd run of backslashes.
pub fn escaped(b: &[u8], at: usize) -> bool {
	!b[..at]
		.iter()
		.rev()
		.take_while(|&&c| c == b'\\')
		.count()
		.is_multiple_of(2)
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Each closed span of `text` as it is written and as it shows.
	fn spans(text: &str) -> Vec<[&str; 2]> {
		backtick_runs(text)
			.filter_map(|run| Some([&text[run.span], &text[run.body?]]))
			.collect()
	}

	/// The closed spans of `text`'s paragraphs, as written.
	fn paragraph_spans(text: &str) -> Vec<&str> {
		let mut found = Vec::new();
		code_paragraphs(text, |p| {
			let paragraph = &text[p];
			found.extend(
				backtick_runs(paragraph).filter_map(|run| run.body.map(|_| &paragraph[run.span])),
			);
		});
		found
	}

	#[test]
	fn a_span_stays_within_its_paragraph_and_outside_fenced_blocks() {
		assert_eq!(paragraph_spans("- Don't close `foo\n- bar `baz` here"), ["`baz`"]);
		assert!(paragraph_spans("- drop the ` key\n- add the ` key").is_empty());
		assert!(paragraph_spans("1. a `\n2) b `\n* c `\n  + d `\n\ne `").is_empty());
		assert_eq!(paragraph_spans("- a `wrapped\n  span`\n-not `an\nitem`"), [
			"`wrapped\n  span`",
			"`an\nitem`"
		]);
		assert!(paragraph_spans("````\n`a`\n```\n`b`\n````").is_empty());
		assert!(paragraph_spans("~~~ sh\n`a`").is_empty());
		assert_eq!(paragraph_spans("``` `a` ```\n`b`"), ["``` `a` ```", "`b`"]);
		assert_eq!(paragraph_spans("    ```\n    x\n    ```\n\nthen `c`"), ["`c`"]);
	}

	#[test]
	fn closed_spans_are_found_and_the_rest_is_literal() {
		assert_eq!(spans("é `a` 漢 `b c`"), [["`a`", "a"], ["`b c`", "b c"]]);
		assert_eq!(spans("`` `a` `` and ``b`c``"), [["`` `a` ``", "`a`"], ["``b`c``", "b`c"]]);
		assert_eq!(spans(r"\`a` `b\`"), [["` `", " "]]);
		assert_eq!(spans("``` open, then `x`"), [["`x`", "x"]]);
		assert!(spans("").is_empty());
		assert!(spans("`` and `").is_empty());
	}
}
