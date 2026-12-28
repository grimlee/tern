//! ```` ```svg ```` fences as figures ([`stencil_diagram_view::figure`]):
//! `figure.mfig.sfig` with the mermaid figure's header (an image icon,
//! `svg` and, once the fence is complete, the Source toggle and Copy
//! ([`Builder::figure_tools`])) over `div.mfig-body.sfig-body[role=img]`,
//! labeled by the root's `aria-label` ([`figure::label`]) or else
//! "SVG figure", holding the drawing's `svg`, sized by the figure's intrinsic size (CSS
//! shrinks it to the column and the viewport, keeping its aspect). With
//! [`Hooks::on_zoom`], a complete figure's drawing (`.mfig-zoom`) reports a
//! click on it.
//!
//! A fence still being written draws what has arrived, drawing each shape on
//! as it comes ([`stencil_diagram_view::figure`]); a finished one whose SVG
//! does not parse draws from its repaired source when that parses, and shows
//! as an `svg` code block only when neither does. A mapped render (an editor)
//! shows every SVG fence as the code block it edits as.
//!
//! TikZ fences draw through the same figure ([`Builder::svg_figure`]), the
//! picture [`stencil_tikz`] made of them in place of the fence's SVG.

use stencil_diagram_view::figure::{self, Fence as FigureFence, Phase};

use super::*;

impl Builder<'_> {
	/// Draws SVG fence `source` (`closed` once its fence ended), the source
	/// map's block `index`.
	pub fn svg(&mut self, parent: NodeId, index: Option<u32>, source: &str, closed: bool) -> NodeId {
		if self.sink.is_some() {
			let block = CodeBlock { block: index, lang: "svg", text: source };
			let hooked = self
				.hooks
				.on_code
				.clone()
				.and_then(|f| f(self.doc, &block, parent));
			return hooked.unwrap_or_else(|| self.code(parent, "svg", source, true));
		}
		let partial = self.streaming && !closed;
		self.svg_figure(parent, "svg", Icon::Image, LocalText::SvgLabel, source, source, partial)
	}

	/// `figure.mfig.sfig` drawing SVG document `svg` for fence `source` of
	/// language `lang` (`partial` while still being written): headed by
	/// `icon` and `lang`, its tools showing `source`, named by the root's
	/// `aria-label` or else `label`; the fence's code block when `svg`
	/// does not parse even repaired.
	pub(crate) fn svg_figure(
		&mut self,
		parent: NodeId,
		lang: &str,
		icon: Icon,
		label: LocalText,
		source: &str,
		svg: &str,
		partial: bool,
	) -> NodeId {
		let root = self.doc.closest(parent, ".md").unwrap_or(parent);
		let at = self.next_figure();
		let phase = if partial {
			Phase::Open
		} else if self.streaming {
			Phase::Closed
		} else {
			Phase::Settled
		};
		let (state, size) = match figure::fence(self.doc, root, at, svg, phase) {
			FigureFence::Figure { state, size } => (state, size),
			FigureFence::Code => return self.code(parent, lang, source, true),
		};
		let fig = self.el(parent, Tag::Figure, &["mfig", "sfig"]);
		figure::bind(&state, fig);
		let head = self.el(fig, Tag::Div, &["mfig-head"]);
		self.icon(head, icon, &[]);
		let kind = self.el(head, Tag::Span, &[]);
		self.text(kind, lang);
		if !partial && self.hooks.sources {
			self.el(head, Tag::Span, &["grow"]);
			self.figure_tools(fig, head, lang, source);
		}
		let body = self.el(fig, Tag::Div, &["mfig-body", "sfig-body"]);
		self.doc.set_attr(body, "role", "img");
		if let Some(name) = figure::label(svg) {
			self.doc.set_attr(body, "aria-label", name);
		} else {
			set_local_text(self.doc, body, label);
		}
		if !partial && let Some(f) = self.hooks.on_zoom.clone() {
			self.doc.add_class(body, "mfig-zoom");
			self.doc.on_event(body, EventKind::Click, move |doc, _| {
				f(doc, fig);
				doc.emit(body, MarkdownAction::Zoom(fig));
			});
		}
		if let Some(size) = size {
			let svg = self.el(body, Tag::Svg, &[]);
			figure::attach(self.doc, svg, state, size);
		}
		fig
	}

	/// Takes the next figure's position in this view. A fence's text can
	/// stop borrowing from the source when a new line needs de-indenting;
	/// its drawing and reveal progress must survive that change.
	pub const fn next_figure(&mut self) -> usize {
		let at = self.figure;
		self.figure += 1;
		at
	}
}
