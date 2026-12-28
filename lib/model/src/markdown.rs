//! ```` ```obj ```` / ```` ```ply ```` / ```` ```wrl ```` / ```` ```x3dv ````
//! (VRML) / ```` ```stl ```` / ```` ```gltf ```` / ```` ```usda ```` /
//! ```` ```usd ```` fences of kit markdown as 3D figures, through kit's embed
//! registry ([`stencil_markdown_view::register_embed`]): `figure.mfig.m3d`
//! with the mermaid figure's header (a cube icon, the language,
//! `span.m3d-facts` counting what has arrived and a Reset view button) over
//! `div.mfig-body.m3d-body[role=img]` holding the model's stage, the same
//! size from the first byte to the end.
//!
//! A fence still being written draws what has arrived; a finished one that
//! holds no model shows as its code block. A mapped render (an editor) shows
//! every model fence as the code block it edits as.

use stencil_i18n::tr;
use stencil_icons::Icon;
use stencil_kit::IconButton;
use stencil_markdown_view::{Builder, Embed, EmbedFence};
use stencil_mesh::Format;
use stencil_ui::{EventKind, NodeId, Tag};

use crate::fence;

/// The fence languages drawn as models (any case).
const LANGS: &[&str] = &["obj", "ply", "wrl", "vrml", "x3dv", "stl", "gltf", "usda", "usd"];

/// Kit markdown's renderer of model fences.
pub fn embed() -> Embed {
	Embed { langs: LANGS, render, height }
}

/// The extent of a model figure's body: its stage's fixed height, unless
/// the fence shows as its code.
fn height(fence: &EmbedFence<'_>) -> Option<f32> {
	let format = Format::from_name(fence.lang)?;
	(!fence::is_code(format, fence.source, fence.partial)).then_some(fence::HEIGHT)
}

/// Draws model fence `fence` under `parent`; a complete fence's head gets
/// the Source toggle and Copy ([`Builder::figure_tools`]) before Reset view.
/// None: the fence shows as its code block.
fn render(b: &mut Builder<'_>, parent: NodeId, fence: &EmbedFence<'_>) -> Option<NodeId> {
	let &EmbedFence { lang, source, partial, .. } = fence;
	let format = Format::from_name(lang)?;
	crate::adopt_fonts(&b.doc().fonts);
	let root = b.doc().closest(parent, ".md").unwrap_or(parent);
	let at = b.next_figure();
	let state = match fence::fence(b.doc(), root, at, format, source, partial) {
		fence::Fence::Model(state) => state,
		fence::Fence::Code => return None,
	};
	let fig = b.el(parent, Tag::Figure, &["mfig", "m3d"]);
	b.doc()
		.set_attr(fig, "data-lang", lang.to_ascii_lowercase());
	let head = b.el(fig, Tag::Div, &["mfig-head"]);
	b.icon(head, Icon::Cube, &[]);
	let kind = b.el(head, Tag::Span, &[]);
	b.text(kind, &lang.to_ascii_lowercase());
	let facts = b.el(head, Tag::Span, &["m3d-facts"]);
	b.el(head, Tag::Span, &["grow"]);
	if !partial {
		b.figure_tools(fig, head, lang, source);
	}
	let ui = b.doc();
	let reset = IconButton::default()
		.icon(Icon::Home)
		.label(tr!("fence.reset_view"))
		.title(tr!("fence.reset_view_hint"))
		.mount_in(ui, head);
	ui.add_class(reset, "m3d-reset");
	let stage = fence::stage(&state);
	ui.on_event(reset, EventKind::Click, move |doc, _| stage.reset(doc));
	let body = b.el(fig, Tag::Div, &["mfig-body", "m3d-body"]);
	let ui = b.doc();
	ui.set_attr(body, "role", "img");
	ui.set_attr(body, "aria-label", tr!("fence.model"));
	let stage = b.el(body, Tag::Div, &[]);
	fence::mount(b.doc(), &state, stage, facts);
	Some(fig)
}
