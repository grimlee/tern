//! The CPU renderer ([`GpuChoice::Cpu`]) draws what the GPU draws, wherever
//! the system has a software rasterizer to draw on (none on macOS).

use stencil_color::{Rgba, Rgba8};
use stencil_gfx::{
	Filter, GlyphFormat, GlyphImage, GlyphInstance, GlyphKey, GlyphSource, Gpu, GpuChoice,
	GpuOptions, Gradient, GradientGeometry, Image, Layer, Paint, Radii, Rect, Renderer, Scene,
	Shadow, Stop,
};
use stencil_math::Vec2;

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

/// A gradient backdrop under a shadowed rounded card, a blurred glass layer,
/// a path and text.
fn scene() -> Scene {
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fill(
		Rect::new(0.0, 0.0, 160.0, 120.0),
		Radii::ZERO,
		&Paint::Gradient(Gradient::new(
			GradientGeometry::Linear { start: Vec2::ZERO, end: Vec2::new(160.0, 120.0) },
			[Stop { offset: 0.0, color: Rgba::new(0.1, 0.2, 0.8, 1.0) }, Stop {
				offset: 1.0,
				color:  Rgba::new(0.9, 0.5, 0.1, 1.0),
			}],
		)),
	);
	let card = Rect::new(20.0, 20.0, 80.0, 50.0);
	scene.shadow(card, Radii::all(10.0), &Shadow {
		offset: Vec2::new(0.0, 4.0),
		blur:   12.0,
		spread: 0.0,
		color:  Rgba::new(0.0, 0.0, 0.0, 0.5),
		inset:  false,
	});
	scene.fill(card, Radii::all(10.0), &Paint::Solid(Rgba::WHITE));
	let glass = Rect::new(70.0, 50.0, 70.0, 50.0);
	let mut layer = Layer::new(glass);
	layer.clip = Some((glass, Radii::all(12.0)));
	layer.backdrop = vec![Filter::Blur(6.0)];
	scene.push_layer(layer);
	scene.fill(glass, Radii::all(12.0), &Paint::Solid(Rgba::new(1.0, 1.0, 1.0, 0.3)));
	scene.pop_layer();
	let mut path = stencil_gfx::PathBuilder::new();
	path.move_to(Vec2::new(30.0, 100.0));
	path.cubic_to(Vec2::new(50.0, 70.0), Vec2::new(70.0, 120.0), Vec2::new(90.0, 90.0));
	path.line_to(Vec2::new(90.0, 110.0));
	path.close();
	scene.fill_path(
		&path.finish().expect("path"),
		stencil_gfx::FillRule::NonZero,
		stencil_math::Affine2::IDENTITY,
		&Paint::Solid(Rgba::new(0.0, 0.6, 0.3, 0.8)),
	);
	let glyphs: Vec<GlyphInstance> = (0..8)
		.map(|i| GlyphInstance { key: GlyphKey(i), x: 28.0 + i as f32 * 6.0, y: 40.0 })
		.collect();
	scene.glyphs(&glyphs, &Paint::Solid(Rgba::BLACK));
	scene
}

fn render(gpu: &Gpu) -> Image {
	Renderer::new(gpu).render_to_image(gpu, &scene(), &mut Blocks, 320, 240, 2.0, Rgba::WHITE)
}

#[test]
fn cpu_renderer_matches_the_gpu() {
	let cpu = Gpu::with_options(GpuOptions { choice: GpuChoice::Cpu, ..GpuOptions::default() })
		.expect("cpu device");
	if !cpu.info.cpu {
		return;
	}
	assert!(cpu.info.software, "{} is no cpu renderer", cpu.info);
	let gpu = Gpu::with_options(GpuOptions { choice: GpuChoice::Discrete, ..GpuOptions::default() })
		.expect("gpu device");
	let (actual, expected) = (render(&cpu), render(&gpu));
	assert_eq!((actual.width, actual.height), (expected.width, expected.height));
	let channel = |a: Rgba8, b: Rgba8| (0..4).map(|c| a.0[c].abs_diff(b.0[c])).max().unwrap_or(0);
	let diffs: Vec<u8> = actual
		.pixels
		.iter()
		.zip(&expected.pixels)
		.map(|(&a, &b)| channel(a, b))
		.collect();
	let off = diffs.iter().filter(|&&d| d > 8).count();
	let worst = diffs.iter().copied().max().unwrap_or(0);
	// Rasterizers may round edge coverage and blur weights a little apart.
	assert!(
		off * 1000 < diffs.len() && worst <= 64,
		"{} of {} pixels differ by more than 8 (worst {worst}) on {}",
		off,
		diffs.len(),
		cpu.info
	);
}
