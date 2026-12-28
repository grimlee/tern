//! The plain-text flavor of a copied table: tab-separated values, the
//! header row first, then a line per body row, as spreadsheets paste them
//! into cells.

use crate::{Cell, Inline};

/// Table `head` and `rows` ([`crate::Block::Table`]) as TSV.
///
/// Cells are
/// tab-separated, a line per row (no trailing line break). A cell's text
/// is its plain text as the view shows it (math keeps its `$` / `$$`
/// delimiters, raw HTML its source), its tabs and line breaks spaces.
pub fn table(head: &[Vec<Inline<'_>>], rows: &[Vec<Cell<'_>>]) -> String {
	let mut out = String::new();
	for (k, cell) in head.iter().enumerate() {
		if k > 0 {
			out.push('\t');
		}
		inlines(&mut out, cell);
	}
	for (i, row) in rows.iter().enumerate() {
		if i > 0 || !head.is_empty() {
			out.push('\n');
		}
		for (k, cell) in row.iter().enumerate() {
			if k > 0 {
				out.push('\t');
			}
			match cell {
				Cell::Inline(content) => inlines(&mut out, content),
				Cell::Severity { text, .. } => text_into(&mut out, text),
			}
		}
	}
	out
}

/// Appends the plain text of `nodes`.
fn inlines(out: &mut String, nodes: &[Inline<'_>]) {
	for node in nodes {
		match node {
			Inline::Text(text) | Inline::Code { text, .. } | Inline::Html(text) => {
				text_into(out, text);
			},
			Inline::Swatch { text, .. } => text_into(out, text),
			Inline::Pill { pill, .. } => text_into(out, pill.label()),
			Inline::Note { pill, content, .. } => {
				text_into(out, pill.label());
				inlines(out, content);
			},
			Inline::Image { alt, .. } => text_into(out, alt),
			Inline::Math { tex, display } => {
				let fence = if *display { "$$" } else { "$" };
				out.push_str(fence);
				text_into(out, tex);
				out.push_str(fence);
			},
			Inline::SoftBreak | Inline::Break => out.push(' '),
			Inline::Link { content, .. }
			| Inline::Strong(content)
			| Inline::Em(content)
			| Inline::Del(content) => inlines(out, content),
		}
	}
}

/// Appends `text` with its tabs and line breaks as spaces, so it stays one
/// cell.
fn text_into(out: &mut String, text: &str) {
	out.extend(text.chars().map(|c| {
		if matches!(c, '\t' | '\n' | '\r') {
			' '
		} else {
			c
		}
	}));
}

#[cfg(test)]
mod tests {
	use crate::{Block, Options, parse};

	/// The TSV of the first block of `src`, a table.
	fn tsv(src: &str) -> String {
		match &parse(src, &Options::default()).blocks[..] {
			[Block::Table { head, rows, .. }] => super::table(head, rows),
			blocks => panic!("one table: {blocks:?}"),
		}
	}

	#[test]
	fn tables_copy_as_tab_separated_rows_of_plain_cells() {
		assert_eq!(
			tsv(
				"| **name** | `x` | sev |\n|---|:-:|---|\n| [a](http://x) | $x^2$ | high |\n| | $$y$$ \
				 | |"
			),
			"name\tx\tsev\na\t$x^2$\thigh\n\t$$y$$\t"
		);
	}
}
