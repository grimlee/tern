//! Fence embeds: renderers other crates register ([`register_embed`]) for
//! code fences ([`Block::Code`]) by language (`stencil-model`'s 3D models:
//! `obj`, `stl`, `gltf`, …). A fence no renderer claims, or in a mapped
//! render (an editor), shows as its code block. A fence with a language
//! costs a registry lookup; one a renderer claims, a second lookup and a
//! call to its renderer.
//!
//! [`Block::Code`]: stencil_markdown::Block::Code

use parking_lot::Mutex;

use super::*;

/// A fence an [`Embed`] draws.
#[derive(Clone, Copy, Debug)]
pub struct EmbedFence<'a> {
	/// The source map's block, if any.
	pub index:   Option<u32>,
	/// The fence's language as written.
	pub lang:    &'a str,
	/// Its source.
	pub source:  &'a str,
	/// It is still being written (an open fence of a streaming view).
	pub partial: bool,
}

/// A renderer of fences in some languages ([`register_embed`]).
#[derive(Clone, Copy)]
pub struct Embed {
	/// The fence languages it draws (ASCII case-insensitive).
	pub langs:  &'static [&'static str],
	/// Draws fence `fence` under `parent`; None: the fence shows as its
	/// code block.
	pub render: fn(&mut Builder<'_>, NodeId, &EmbedFence<'_>) -> Option<NodeId>,
	/// The extent of the figure's body (CSS px, its header aside) a lazy
	/// box stands in by before the figure is laid out; None: the fence is
	/// estimated as its code block.
	pub height: fn(&EmbedFence<'_>) -> Option<f32>,
}

/// Every registered [`Embed`].
static EMBEDS: Mutex<Vec<Embed>> = Mutex::new(Vec::new());

/// Registers `embed` for markdown views on every thread.
///
/// Fences in its languages draw through it. Registering the same languages
/// again replaces the earlier renderer; a language two renderers claim
/// draws through the later one.
pub fn register_embed(embed: Embed) {
	let mut embeds = EMBEDS.lock();
	embeds.retain(|e| e.langs != embed.langs);
	embeds.push(embed);
}

/// Whether a renderer draws fence language `lang` ([`register_embed`]): for
/// views that draw fences for whichever app hosts them (an editor deciding
/// which code blocks are figures).
pub fn is_embed(lang: &str) -> bool {
	!lang.is_empty()
		&& EMBEDS
			.lock()
			.iter()
			.any(|e| e.langs.iter().any(|l| l.eq_ignore_ascii_case(lang)))
}

/// The renderer of fence language `lang` (none for an empty language:
/// indented code and bare fences).
pub fn embed(lang: &str) -> Option<Embed> {
	if lang.is_empty() {
		return None;
	}
	EMBEDS
		.lock()
		.iter()
		.rev()
		.find(|e| e.langs.iter().any(|l| l.eq_ignore_ascii_case(lang)))
		.copied()
}

impl Builder<'_> {
	/// Draws embed fence `source` in language `lang` (`closed` once its
	/// fence ended), the source map's block `index`, through the renderer
	/// registered for its language ([`register_embed`]); without one, or in
	/// a mapped render, as its code block.
	pub fn embed(
		&mut self,
		parent: NodeId,
		index: Option<u32>,
		lang: &str,
		source: &str,
		closed: bool,
	) -> NodeId {
		let Some(embed) = embed(lang).filter(|_| self.sink.is_none()) else {
			let block = CodeBlock { block: index, lang, text: source };
			let hooked = self
				.hooks
				.on_code
				.clone()
				.and_then(|f| f(self.doc, &block, parent));
			return hooked.unwrap_or_else(|| self.code(parent, lang, source, true));
		};
		let fence = EmbedFence { index, lang, source, partial: self.streaming && !closed };
		(embed.render)(self, parent, &fence).unwrap_or_else(|| self.code(parent, lang, source, true))
	}
}
