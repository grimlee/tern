//! Glyph effects through the extension registry: the `-stencil-text-*`
//! grammar, CSS-selected text replacement in generated content, and what
//! retained text paint shows under effect owners.

use std::path::Path;

use stencil_effects::glyph::{self, DocumentGlyphEffects};
use stencil_ui::{
	Document, NodeId, NodeKind, Tag,
	color::{Rgba, Rgba8},
	css::{Property, PseudoElement, Value, parse_value},
	gfx,
};

#[path = "../../gfx/tests/support/device.rs"]
mod test_gpu;

test_gpu::batch!(shared_device_regressions:
	css_reveal_scene_preserves_pixels_without_relayout,
	retained_text_paint_follows_its_current_glyph_effect_owner,
	glyph_effect_in_fragment_root_keeps_the_rest_of_it_on_the_pixel_grid,
);

fn value(property: Property, css: &str) -> Value {
	parse_value(property, css)
		.unwrap_or_else(|error| panic!("{}: {css}: {error:?}", property.name()))
}

fn doc_with(css: &str) -> Document {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	let mut doc = Document::new();
	stencil_theme_geist::GEIST
		.register_fonts(&mut doc.fonts)
		.expect("the Geist faces parse");
	let errors = doc.add_sheet("test.css", css);
	assert!(errors.is_empty(), "{errors:?}");
	doc
}

fn el(doc: &mut Document, parent: NodeId, tag: Tag, classes: &str) -> NodeId {
	let node = doc.create(tag);
	for class in classes.split_whitespace() {
		doc.add_class(node, class);
	}
	doc.append(parent, node);
	node
}

fn generated(doc: &Document, host: NodeId, kind: PseudoElement) -> Option<NodeId> {
	doc.children(host)
		.iter()
		.copied()
		.find(|&c| doc.node(c).pseudo == Some(kind))
}

fn first_text(doc: &Document, node: NodeId) -> Option<String> {
	let &child = doc.children(node).first()?;
	match &doc.node(child).kind {
		NodeKind::Text(t) => Some(t.clone()),
		NodeKind::Element(_) => None,
	}
}

/// The red channel of `node`'s computed color.
fn red(doc: &Document, node: NodeId) -> u8 {
	doc.node(node)
		.style()
		.computed
		.color(Property::Color)
		.to_rgba8()
		.rgb()
		.0[0]
}

/// A document with Geist loaded and a `width` × `height` viewport.
fn geist(width: f32, height: f32) -> Document {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	let mut doc = Document::new();
	doc.fonts
		.add_face(
			"Geist",
			Path::new("../text/tests/fixtures/GeistVariable.ttf"),
			(100.0, 900.0),
			false,
		)
		.unwrap();
	doc.set_viewport(width, height, 1.0);
	doc
}

#[test]
fn grammar_parses_serializes_and_rejects() {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	for (property, css) in [
		(glyph::effect_property(), "morph"),
		(glyph::stagger_property(), ".02"),
		(glyph::offset_property(), "calc(10% - 2px) 12px"),
		(glyph::scale_property(), ".8 1.2"),
		(glyph::blur_property(), "4px"),
		(glyph::duration_property(), "calc(2 * 150ms)"),
	] {
		value(property, css);
	}
	for (property, css) in [
		(glyph::effect_property(), "wobble"),
		(glyph::offset_property(), "2 3px"),
		(glyph::offset_property(), "2px"),
		(glyph::offset_property(), "calc(2px * 3px) 0"),
		(glyph::offset_property(), "calc(2px + 1) 0"),
		(glyph::offset_property(), "calc(2px / 0) 0"),
		(glyph::offset_property(), "1e99px 0"),
		(glyph::scale_property(), "1 2 3"),
		(glyph::stagger_property(), "-.1"),
		(glyph::blur_property(), "-1px"),
		(glyph::duration_property(), "10px"),
		(glyph::duration_property(), "-1ms"),
	] {
		assert!(parse_value(property, css).is_err(), "{}: {css} parsed", property.name());
	}
	for (property, list) in [
		(glyph::effect_property(), &["none", "reveal", "morph", "numeric"][..]),
		(glyph::stagger_property(), &["0.04"]),
		(glyph::duration_property(), &["200ms"]),
		(glyph::offset_property(), &["10px 20%"]),
		(glyph::scale_property(), &["1 1.5"]),
		(glyph::blur_property(), &["2px"]),
	] {
		for css in list {
			let parsed = value(property, css);
			let text = parsed.css(property).to_string();
			assert_eq!(value(property, &text), parsed, "{css} → {text}");
		}
	}
}

#[test]
fn generated_text_updates_with_css_glyph_effects() {
	let mut doc = doc_with(
		".content{-stencil-text-effect:morph;-stencil-text-duration:100ms}
		 .content::before{content:attr(data-label)}
		 .content::after{content:'suffix'}
		 .changed{color:rgb(7,0,0)}",
	);
	let body = doc.body();
	let host = el(&mut doc, body, Tag::Div, "content");
	doc.set_attr(host, "data-label", "prefix");
	doc.append_text(host, "cab!");
	doc.update(doc.now);
	let before = generated(&doc, host, PseudoElement::Before).unwrap();
	let after = generated(&doc, host, PseudoElement::After).unwrap();
	assert_eq!(first_text(&doc, before).as_deref(), Some("prefix"));

	// A changed pseudo style dirties the document while the host is still
	// being visited; the existing text already has shaped layout.
	doc.add_class(host, "changed");
	doc.update(doc.now);
	assert_eq!(first_text(&doc, before).as_deref(), Some("prefix"));
	assert_eq!(red(&doc, before), 7);
	for label in ["a longer prefix", "", "x"] {
		doc.set_attr(host, "data-label", label);
		doc.update(doc.now);
		assert_eq!(first_text(&doc, before).as_deref(), (!label.is_empty()).then_some(label));
		assert_eq!(first_text(&doc, after).as_deref(), Some("suffix"));
		assert_eq!(doc.text_content(host), "cab!");
	}

	doc.set_text(host, "abc");
	assert_eq!(doc.text_content(host), "abc");
	assert!(doc.glyph_effects_active(host), "ordinary text updates still morph");
	assert_eq!(first_text(&doc, before).as_deref(), Some("x"));
	assert_eq!(first_text(&doc, after).as_deref(), Some("suffix"));
}

#[test]
fn ordered_list_markers_number_items_under_a_numeric_text_effect() {
	let mut doc = doc_with("li{-stencil-text-effect:numeric}li::marker{color:rgb(5,5,5)}");
	let body = doc.body();
	let ol = el(&mut doc, body, Tag::Ol, "");
	let items: Vec<NodeId> = (0..3).map(|_| el(&mut doc, ol, Tag::Li, "")).collect();
	doc.update(doc.now);
	for (i, &li) in items.iter().enumerate() {
		let marker = generated(&doc, li, PseudoElement::Marker).expect("marker node");
		assert_eq!(doc.children(li)[0], marker);
		assert_eq!(first_text(&doc, marker), Some(format!("{}. ", i + 1)));
		assert_eq!(red(&doc, marker), 5);
	}
	let first = doc.create(Tag::Li);
	doc.insert_before(ol, first, Some(items[0]));
	doc.update(doc.now);
	let marker = generated(&doc, items[2], PseudoElement::Marker).unwrap();
	assert_eq!(first_text(&doc, marker).as_deref(), Some("4. "));
	doc.remove(first);
	doc.update(doc.now);
	assert_eq!(first_text(&doc, marker).as_deref(), Some("3. "));
}

#[cfg_attr(not(target_os = "macos"), test)]
fn css_reveal_scene_preserves_pixels_without_relayout() {
	let Ok(gpu) = test_gpu::device() else {
		return;
	};
	let mut renderer = gfx::Renderer::new(&gpu);
	let mut doc = geist(240.0, 64.0);
	assert!(
		doc.add_sheet(
			"glyph-pixels.css",
			"body{margin:0}div{font-family:Geist;font-size:24px;color:black}
			.reveal{-stencil-text-effect:reveal;
			-stencil-text-offset:0 8px;-stencil-text-scale:.75 1.25;-stencil-text-blur:2px;
			animation:resolve 100ms linear both}
			@keyframes resolve{from{-stencil-progress:0}to{-stencil-progress:1}}"
		)
		.is_empty()
	);
	let node = doc.create(Tag::Div);
	doc.append(doc.body(), node);
	doc.set_text(node, "office e\u{301} שלום");
	let frame = |doc: &mut Document, renderer: &mut gfx::Renderer| {
		doc.update(doc.now);
		let scene = doc.scene(&gpu, renderer).clone();
		renderer.render_to_image(&gpu, &scene, &mut doc.fonts, 240, 64, 1.0, Rgba::WHITE)
	};
	let plain = frame(&mut doc, &mut renderer);
	let white = Rgba8([255; 4]);
	assert!(plain.pixels.iter().any(|pixel| *pixel != white));
	doc.add_class(node, "reveal");
	let hidden = frame(&mut doc, &mut renderer);
	assert!(
		hidden.pixels.iter().all(|pixel| *pixel == white),
		"forced layout publishes zero-progress CSS reveal without advancing time"
	);
	let structure = doc.structure_generation();
	let laid_out = doc.flush_times().laid_out;
	doc.seek_animations(50.0);
	let halfway = frame(&mut doc, &mut renderer);
	assert_ne!(halfway.pixels, hidden.pixels, "intermediate glyph effects paint visible ink");
	assert_ne!(halfway.pixels, plain.pixels, "intermediate geometry is not final text");
	assert_eq!(doc.structure_generation(), structure, "progress keeps the baked glyph path");
	assert_eq!(doc.flush_times().laid_out, laid_out);
	doc.seek_animations(100.0);
	let finished = frame(&mut doc, &mut renderer);
	assert_eq!(finished.pixels, plain.pixels, "identity reveal restores exact static pixels");
	assert_eq!(doc.structure_generation(), structure);
	doc.remove_class(node, "reveal");
	let cleared = frame(&mut doc, &mut renderer);
	assert_eq!(cleared.pixels, plain.pixels, "class removal restores ordinary glyph paint");
}

#[cfg_attr(not(target_os = "macos"), test)]
fn retained_text_paint_follows_its_current_glyph_effect_owner() {
	let Ok(gpu) = test_gpu::device() else {
		return;
	};
	let mut renderer = gfx::Renderer::new(&gpu);
	let mut doc = geist(240.0, 96.0);
	assert!(
		doc.add_sheet(
			"glyph-owners.css",
			"body{margin:0}div{font-family:Geist;font-size:24px;color:black}"
		)
		.is_empty()
	);
	let (owner, other) = (doc.create(Tag::Div), doc.create(Tag::Div));
	let (wrapper, label) = (doc.create(Tag::Div), doc.create(Tag::Div));
	doc.append(doc.body(), owner);
	doc.append(doc.body(), other);
	doc.append(owner, wrapper);
	doc.append(wrapper, label);
	doc.set_text(label, "office");
	// An unrelated owner, so the first paint resolves the label's (none).
	doc.set_glyph_effects(other, &[gfx::GlyphEffect::default()]);
	let mut shows = |doc: &mut Document| {
		doc.update(doc.now);
		let scene = doc.scene(&gpu, &mut renderer).clone();
		let image = renderer.render_to_image(&gpu, &scene, &mut doc.fonts, 240, 96, 1.0, Rgba::WHITE);
		image.pixels.iter().any(|pixel| *pixel != Rgba8([255; 4]))
	};
	assert!(shows(&mut doc));
	doc.set_glyph_effects(owner, &[gfx::GlyphEffect { opacity: 0.0, ..Default::default() }; 8]);
	assert!(!shows(&mut doc), "a new owner hides text painted before it");
	// Moving an ancestor keeps the label's own retained paint.
	doc.append(other, wrapper);
	assert!(shows(&mut doc), "text moved out from under its owner shows");
	doc.append(owner, wrapper);
	assert!(!shows(&mut doc), "text moved back under its owner hides again");
	doc.set_glyph_effects(wrapper, &[gfx::GlyphEffect::default()]);
	assert!(shows(&mut doc), "a nearer owner overrides the outer one");
	// Reordering under the same parent changes no owner.
	let sibling = doc.create(Tag::Div);
	doc.insert_before(owner, sibling, Some(wrapper));
	doc.append(owner, wrapper);
	assert!(shows(&mut doc));
	doc.clear_glyph_effects(wrapper);
	assert!(!shows(&mut doc), "a removed nearer owner hands its text back to the outer one");
	doc.clear_glyph_effects(owner);
	assert!(shows(&mut doc), "a removed owner releases its text");
}

/// A retained fragment root must show what its subtree painted inline would,
/// also while a glyph effect in it reaches past its border box. At a scale
/// where no small whole number of CSS px is whole device px, its recording
/// must still start on a device pixel, or the whole pane is drawn off its
/// pixel grid (shifted and soft) while the effect plays
/// (stencil-hq/tern-sdk#481). The clock below those lines must be mid-roll
/// at the sampled moment, or the equality would hold with no effect playing.
#[cfg_attr(not(target_os = "macos"), test)]
fn glyph_effect_in_fragment_root_keeps_the_rest_of_it_on_the_pixel_grid() {
	let Ok(gpu) = test_gpu::device() else {
		return;
	};
	let (w, h) = (640.0, 400.0);
	// Each moment of a tick, before it, while the effect plays and once it
	// settles: the lines above the clock, which its effect never reaches, and
	// the rest of the pane, the clock included.
	let lines = |scale: f32, retention: stencil_ui::Retention| {
		let mut renderer = gfx::Renderer::new(&gpu);
		let mut doc = geist(w, h);
		doc.set_viewport(w, h, scale);
		assert!(
			doc.add_sheet(
				"fragment-grid.css",
				"body{margin:0}
				.pane{position:absolute;width:600px;height:380px;overflow:hidden}
				div{font-family:Geist;font-size:15px;color:black}
				.row{display:flex;gap:8px}.ico{width:12px;height:12px;background:black}
				.clock{-stencil-text-effect:numeric;-stencil-text-offset:0 7px;
				-stencil-text-blur:1.5px;-stencil-text-duration:320ms}"
			)
			.is_empty()
		);
		let pane = doc.create(Tag::Div);
		doc.add_class(pane, "pane");
		doc.append(doc.body(), pane);
		doc.set_retention(pane, retention);
		for line in 0..12 {
			let text = doc.create(Tag::Div);
			doc.append(pane, text);
			doc.set_text(text, &format!("static line {line}, office"));
		}
		let row = doc.create(Tag::Div);
		doc.add_class(row, "row");
		doc.append(pane, row);
		let ico = doc.create(Tag::Div);
		doc.add_class(ico, "ico");
		doc.append(row, ico);
		let clock = doc.create(Tag::Span);
		doc.add_class(clock, "clock");
		doc.append(row, clock);
		doc.set_text(clock, "1m 1s");
		let (pw, ph) = ((w * scale) as u32, (h * scale) as u32);
		let top = (54.0 * scale) as usize * pw as usize;
		let mut frame = |doc: &mut Document, at: f64| {
			doc.update(at);
			let scene = doc.scene(&gpu, &mut renderer).clone();
			let image =
				renderer.render_to_image(&gpu, &scene, &mut doc.fonts, pw, ph, scale, Rgba::WHITE);
			let (lines, rest) = image.pixels.split_at(top);
			(lines.to_vec(), rest.to_vec())
		};
		let mut shown = vec![frame(&mut doc, 0.0), frame(&mut doc, 1_000.0)];
		doc.set_text(clock, "1m 2s");
		for at in [0.0, 50.0, 150.0, 1_000.0] {
			shown.push(frame(&mut doc, 1_000.0 + at));
		}
		shown
	};
	let (before, mid, settled) = (1, 3, 5);
	for scale in [1.35_f32, 1.34375] {
		let inline = lines(scale, stencil_ui::Retention::NONE);
		let retained = lines(scale, stencil_ui::Retention::FRAGMENT);
		for (at, (retained, inline)) in retained.iter().zip(&inline).enumerate() {
			assert!(
				retained.0 == inline.0,
				"at {scale}x, frame {at}: the retained pane moved its lines"
			);
		}
		for (how, shown) in [("inline", &inline), ("retained", &retained)] {
			let clock = |at: usize| &shown[at].1;
			assert!(clock(mid) != clock(before), "at {scale}x ({how}): the clock never repainted");
			assert!(clock(mid) != clock(settled), "at {scale}x ({how}): the clock did not roll");
		}
	}
}
