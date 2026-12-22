//! Retained fragments draw like their content inlined and replan only when
//! their version changes.

use std::sync::Arc;

use stencil_color::Rgba;
use stencil_gfx::{
	Fragment, FragmentId, GlyphFormat, GlyphImage, GlyphInstance, GlyphKey, GlyphSource, Gpu, Image,
	Layer, Paint, Radii, Rect, Renderer, Scene,
};
use stencil_math::{Mat4, Size, Vec2, Vec3};

use super::test_gpu;

/// Every key rasterizes to an opaque 3x3 block whose top sits 3 px above the
/// baseline.
struct Blocks;

impl GlyphSource for Blocks {
	fn rasterize(&mut self, _key: GlyphKey) -> Option<GlyphImage> {
		Some(GlyphImage {
			width:  3,
			height: 3,
			left:   0,
			top:    3,
			data:   vec![255; 9],
			format: GlyphFormat::Mask,
		})
	}
}

const RED: Rgba = Rgba::new(1.0, 0.0, 0.0, 1.0);
const GREEN: Rgba = Rgba::new(0.0, 0.8, 0.2, 1.0);
const TRANSLUCENT_BLUE: Rgba = Rgba::new(0.0, 0.2, 1.0, 0.4);

/// Window size in logical px.
const WINDOW: Size = Size::new(200.0, 140.0);

/// Size of the fragments [`card`] fills.
const CARD: Size = Size::new(120.0, 80.0);

/// A card's content with its top-left at `o`: a translucent background,
/// a rounded block, a half-opacity layer, glyphs when `text`, and a block that
/// overflows the card's bottom-right corner (clipped away when the card is a
/// fragment).
fn card(scene: &mut Scene, o: Vec2, tint: Rgba, text: bool) {
	let at = |x: f32, y: f32, w: f32, h: f32| Rect::new(o.x + x, o.y + y, w, h);
	scene.fill(at(0.0, 0.0, CARD.w, CARD.h), Radii::ZERO, &Paint::Solid(TRANSLUCENT_BLUE));
	scene.fill(at(10.0, 10.0, 60.0, 40.0), Radii::all(8.0), &Paint::Solid(tint));
	let mut veil = Layer::new(at(30.0, 30.0, 50.0, 30.0));
	veil.opacity = 0.5;
	scene.push_layer(veil);
	scene.fill(at(30.0, 30.0, 50.0, 30.0), Radii::ZERO, &Paint::Solid(GREEN));
	scene.pop_layer();
	if text {
		let glyphs: Vec<GlyphInstance> = (0..5)
			.map(|i| GlyphInstance {
				key: GlyphKey(i),
				x:   o.x + 20.0 + i as f32 * 6.0,
				y:   o.y + 70.0,
			})
			.collect();
		scene.glyphs(&glyphs, &Paint::Solid(Rgba::BLACK));
	}
	scene.fill(at(90.0, 50.0, 60.0, 60.0), Radii::ZERO, &Paint::Solid(Rgba::BLACK));
}

/// A fragment of `size` whose recording is `record`'s.
fn fragment(
	id: FragmentId,
	version: u64,
	size: Size,
	record: impl FnOnce(&mut Scene),
) -> Arc<Fragment> {
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	record(&mut scene);
	Arc::new(Fragment { id, version, size, origin: Vec2::ZERO, scene })
}

/// A card fragment tinted `tint`, with glyphs when `text`.
fn card_fragment(id: FragmentId, version: u64, tint: Rgba, text: bool) -> Arc<Fragment> {
	fragment(id, version, CARD, |s| card(s, Vec2::ZERO, tint, text))
}

/// The window around `body`: a white page with a gray stripe crossing where
/// the cards go, so translucent fragment content blends over something.
fn window(body: impl FnOnce(&mut Scene)) -> Scene {
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fill(Rect::from_origin_size(Vec2::ZERO, WINDOW), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
	scene.fill(
		Rect::new(0.0, 40.0, WINDOW.w, 30.0),
		Radii::ZERO,
		&Paint::Solid(Rgba::new(0.5, 0.5, 0.5, 1.0)),
	);
	body(&mut scene);
	scene
}

/// Renders `scene` over the window at device `scale` with a fresh renderer.
fn render(gpu: &Gpu, scene: &Scene, scale: f32) -> Image {
	let mut renderer = Renderer::new(gpu);
	let (w, h) = ((WINDOW.w * scale) as u32, (WINDOW.h * scale) as u32);
	renderer.render_to_image(gpu, scene, &mut Blocks, w, h, scale, Rgba::WHITE)
}

/// Largest channel difference between two equally sized images.
fn max_diff(a: &Image, b: &Image) -> u8 {
	assert_eq!((a.width, a.height), (b.width, b.height));
	let mut worst = 0;
	for y in 0..a.height {
		for x in 0..a.width {
			for (p, q) in a.pixel(x, y).0.into_iter().zip(b.pixel(x, y).0) {
				worst = worst.max(p.abs_diff(q));
			}
		}
	}
	worst
}

#[cfg_attr(not(target_os = "macos"), test)]
fn fragment_at_an_integral_rect_matches_its_content_inlined() {
	let gpu = test_gpu::device().expect("Metal device");
	let rect = Rect::from_origin_size(Vec2::new(30.0, 20.0), CARD);
	let frag = card_fragment(FragmentId::next(), 1, RED, true);
	let referenced = window(|s| s.fragment(rect, &frag));
	let inlined = window(|s| {
		s.push_clip(rect, Radii::ZERO);
		card(s, rect.origin(), RED, true);
		s.pop_clip();
	});
	for scale in [1.0, 2.0] {
		let diff = max_diff(&render(&gpu, &referenced, scale), &render(&gpu, &inlined, scale));
		assert!(diff <= 2, "scale {scale}: fragment differs from inline content by {diff}");
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn downscaled_fragment_matches_its_content_inlined_in_a_scaled_layer() {
	let gpu = test_gpu::device().expect("Metal device");
	// A half-size thumbnail of the card.
	// Without glyphs: their bitmaps keep their logical size per producer
	// density, which this comparison is not about.
	let rect = Rect::from_origin_size(Vec2::new(40.0, 30.0), CARD / 2.0);
	let frag = card_fragment(FragmentId::next(), 1, RED, false);
	let referenced = window(|s| s.fragment(rect, &frag));
	let inlined = window(|s| {
		let mut layer = Layer::new(Rect::from_origin_size(Vec2::ZERO, CARD));
		layer.transform = Mat4::from_translation(rect.origin().extend(0.0))
			* Mat4::from_scale(Vec3::new(0.5, 0.5, 1.0));
		s.push_layer(layer);
		s.push_clip(Rect::from_origin_size(Vec2::ZERO, CARD), Radii::ZERO);
		card(s, Vec2::ZERO, RED, false);
		s.pop_clip();
		s.pop_layer();
	});
	for scale in [1.0, 2.0] {
		let diff = max_diff(&render(&gpu, &referenced, scale), &render(&gpu, &inlined, scale));
		assert!(diff <= 8, "scale {scale}: thumbnail differs from inline content by {diff}");
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn nested_fragments_match_their_content_inlined() {
	let gpu = test_gpu::device().expect("Metal device");
	// The card sits inside a panel fragment at (10, 6); the panel at (24, 18).
	let panel_size = Size::new(160.0, 110.0);
	let inner = Rect::from_origin_size(Vec2::new(10.0, 6.0), CARD);
	let outer = Rect::from_origin_size(Vec2::new(24.0, 18.0), panel_size);
	let frag = card_fragment(FragmentId::next(), 1, RED, true);
	let panel = fragment(FragmentId::next(), 1, panel_size, |s| {
		s.fill(
			Rect::from_origin_size(Vec2::ZERO, panel_size),
			Radii::all(12.0),
			&Paint::Solid(Rgba::new(1.0, 0.9, 0.6, 0.8)),
		);
		s.fragment(inner, &frag);
		// Overflows the panel's right edge.
		s.fill(Rect::new(140.0, 90.0, 40.0, 10.0), Radii::ZERO, &Paint::Solid(RED));
	});
	let referenced = window(|s| s.fragment(outer, &panel));
	let inlined = window(|s| {
		s.push_clip(outer, Radii::ZERO);
		s.fill(outer, Radii::all(12.0), &Paint::Solid(Rgba::new(1.0, 0.9, 0.6, 0.8)));
		let at = Rect::from_origin_size(outer.origin() + inner.origin(), inner.size());
		s.push_clip(at, Radii::ZERO);
		card(s, at.origin(), RED, true);
		s.pop_clip();
		s.fill(
			Rect::from_origin_size(outer.origin() + Vec2::new(140.0, 90.0), Size::new(40.0, 10.0)),
			Radii::ZERO,
			&Paint::Solid(RED),
		);
		s.pop_clip();
	});
	for scale in [1.0, 2.0] {
		let diff = max_diff(&render(&gpu, &referenced, scale), &render(&gpu, &inlined, scale));
		assert!(diff <= 2, "scale {scale}: nested fragments differ from inline content by {diff}");
	}
}

#[test]
fn a_fragment_canvas_replans_only_when_its_version_changes() {
	let gpu = Gpu::new().expect("Metal device");
	let mut renderer = Renderer::new(&gpu);
	let id = FragmentId::next();
	let rect = Rect::from_origin_size(Vec2::new(30.0, 20.0), CARD);
	let mut frame = |frag: &Arc<Fragment>| {
		let scene = window(|s| s.fragment(rect, frag));
		renderer.render_offscreen(&gpu, &scene, &mut Blocks, 200, 140, 1.0, Rgba::WHITE);
		renderer.frame_timings().canvases
	};
	let first = card_fragment(id, 1, RED, true);
	assert_eq!(frame(&first), 1, "a new fragment is planned");
	assert_eq!(frame(&first), 0, "the same version reuses its canvas");
	let same = card_fragment(id, 1, RED, true);
	assert_eq!(frame(&same), 0, "an equal version of the same id reuses its canvas");
	let bumped = card_fragment(id, 2, GREEN, true);
	assert_eq!(frame(&bumped), 1, "a bumped version replans its canvas");
	assert_eq!(frame(&bumped), 0, "the bumped version is reused afterwards");
}

#[test]
fn side_render_of_another_size_keeps_the_window_frame_partial() {
	let gpu = Gpu::new().expect("Metal device");
	let mut renderer = Renderer::new(&gpu);
	let frag = card_fragment(FragmentId::next(), 1, RED, true);
	let scene = window(|s| s.fragment(Rect::from_origin_size(Vec2::new(30.0, 20.0), CARD), &frag));
	renderer.render_offscreen(&gpu, &scene, &mut Blocks, 200, 140, 1.0, Rgba::WHITE);
	assert!(renderer.frame_timings().full_redraw, "the first window frame draws everything");
	let mut side = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	card(&mut side, Vec2::ZERO, GREEN, true);
	let capture = renderer.render_to_texture(&gpu, &side, &mut Blocks, 96, 64, 0.8, Rgba::BLACK);
	renderer.remove_image(capture);
	renderer.render_offscreen(&gpu, &scene, &mut Blocks, 200, 140, 1.0, Rgba::WHITE);
	let timings = renderer.frame_timings();
	assert!(!timings.full_redraw, "a side render must not force a full window redraw");
	assert_eq!(timings.side_renders, 1, "the side render is counted against the next frame");
}

test_gpu::batch!(shared_device_regressions:
	fragment_at_an_integral_rect_matches_its_content_inlined,
	downscaled_fragment_matches_its_content_inlined_in_a_scaled_layer,
	nested_fragments_match_their_content_inlined,
);
