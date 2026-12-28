//! Commit messages with their code spans drawn as chips; all other Markdown
//! stays literal.

use stencil_markdown::{backtick_runs, code_paragraphs};
use stencil_ui::{CopyMarks, Document, NodeId, RetainedComponent, Tag};

/// The text whose chips [`set_text`] drew in an element.
struct Source(Box<str>);

/// Sets element `el`'s content to `text`, each closed code span as a
/// `code.git-code` chip that copies with the backticks around it. Writing the
/// text the element holds keeps its nodes, and so a selection in them.
pub(super) fn set_text(doc: &mut Document, el: NodeId, text: &str) {
	if doc
		.state::<Source>(el)
		.is_some_and(|source| *source.0 == *text)
	{
		return;
	}
	if !text.contains('`') {
		doc.take_state::<Source>(el);
		doc.set_text(el, text);
		return;
	}
	doc.set_text(el, "");
	let mut at = 0;
	code_paragraphs(text, |paragraph| {
		let start = paragraph.start;
		for run in backtick_runs(&text[paragraph]) {
			let Some(body) = run.body else {
				continue;
			};
			let span = start + run.span.start..start + run.span.end;
			if at < span.start {
				doc.append_text(el, &text[at..span.start]);
			}
			let chip = doc.create(Tag::Code);
			doc.append(el, chip);
			doc.add_classes(chip, "git-code");
			doc.append_text(chip, &text[start + body.start..start + body.end]);
			doc.set_copy_marks(
				chip,
				Some(CopyMarks {
					open:  text[span.start..start + body.start].into(),
					close: text[start + body.end..span.end].into(),
				}),
			);
			at = span.end;
		}
	});
	if at < text.len() {
		doc.append_text(el, &text[at..]);
	}
	doc.set_state(el, Source(text.into()));
}

/// A commit's subject in a list row: a `span` of the given class filled by
/// [`set_text`].
pub(super) struct Subject;

impl RetainedComponent for Subject {
	type Action = std::convert::Infallible;
	type Props<'a> = (&'static str, &'a str);
	type State = ();

	fn mount(doc: &mut Document, parent: NodeId, (class, text): Self::Props<'_>) -> (NodeId, ()) {
		let root = doc.create(Tag::Span);
		doc.append(parent, root);
		doc.add_classes(root, class);
		set_text(doc, root, text);
		(root, ())
	}

	fn patch(doc: &mut Document, root: NodeId, (): &mut (), (_, text): Self::Props<'_>) {
		set_text(doc, root, text);
	}
}
