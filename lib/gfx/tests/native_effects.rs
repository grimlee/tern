//! Pixel regressions for retained analytic geometry, meshes, color matrices,
//! glyph effects and masks (the registered effects of `stencil-effects` are
//! covered there).
use std::sync::Arc;

use stencil_color::Rgba;
use stencil_gfx::*;

use super::test_gpu;

struct Blocks;
impl GlyphSource for Blocks {
	fn rasterize(&mut self, _: GlyphKey) -> Option<GlyphImage> {
		Some(GlyphImage {
			width:  4,
			height: 4,
			left:   0,
			top:    4,
			data:   vec![255; 16],
			format: GlyphFormat::Mask,
		})
	}
}
fn draw(gpu: &Gpu, renderer: &mut Renderer, scene: &Scene) -> Image {
	renderer.render_to_image(gpu, scene, &mut Blocks, 96, 64, 1.0, Rgba::TRANSPARENT)
}
const fn shape(rect: Rect) -> Shape {
	Shape { rect, radii: Radii::all(8.0), exponent: 2.0 }
}
fn filtered(filter: Filter, color: Rgba) -> Scene {
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let bounds = Rect::new(8.0, 8.0, 48.0, 40.0);
	let mut layer = Layer::new(bounds);
	layer.filters.push(filter);
	scene.push_layer(layer);
	scene.fill(bounds, Radii::ZERO, &Paint::Solid(color));
	scene.pop_layer();
	scene
}
fn near(actual: u8, expected: u8) {
	assert!(actual.abs_diff(expected) <= 3, "{actual} != {expected}");
}

#[cfg_attr(not(target_os = "macos"), test)]
fn smooth_shape_neck_and_shapes_within_the_cap_reach_gpu() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let shapes: Arc<[Shape]> = (0..10)
		.map(|i| shape(Rect::new(4.0 + i as f32 * 9.0, 16.0, 7.0, 24.0)))
		.collect();
	let make = |smoothness| {
		let mut s = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		s.fill_shape(&ShapeSet::new(shapes.clone(), smoothness), &Paint::Solid(Rgba::WHITE));
		s
	};
	let hard = draw(&gpu, &mut renderer, &make(0.0));
	let soft = draw(&gpu, &mut renderer, &make(12.0));
	assert!(hard.pixel(12, 28).0[3] < 10);
	assert!(soft.pixel(12, 28).0[3] > 240, "smooth union fills neck");
	assert!(hard.pixel(88, 28).0[3] > 240, "tenth shape is not truncated");
}

#[cfg_attr(not(target_os = "macos"), test)]
fn shapes_past_the_cap_neither_draw_nor_bound() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let square = |x: f32, y: f32| Shape {
		rect:     Rect::new(x, y, 4.0, 4.0),
		radii:    Radii::ZERO,
		exponent: 2.0,
	};
	// The cap's 64 shapes fill rows 0 to 5 of an 8 px grid; the rest sit in
	// row 7.
	let shapes: Vec<Shape> = (0..64)
		.map(|i| square((i % 12) as f32 * 8.0 + 2.0, (i / 12) as f32 * 8.0 + 2.0))
		.chain((0..6).map(|i| square(i as f32 * 8.0 + 2.0, 58.0)))
		.collect();
	let set = ShapeSet::new(shapes.clone(), 0.0);
	// The cap's shapes alone bound it (their grid and the least blend's
	// bulge), the rest adding nothing.
	assert_eq!(set.bounds(), ShapeSet::new(shapes[..64].to_vec(), 0.0).bounds());
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fill_shape(&set, &Paint::Solid(Rgba::WHITE));
	let image = draw(&gpu, &mut renderer, &scene);
	assert!(image.pixel(28, 44).0[3] > 240, "the 64th shape draws");
	for i in 0..6 {
		assert_eq!(image.pixel(i * 8 + 4, 60).0[3], 0, "shape {} is past the cap", 64 + i);
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn hundreds_of_stops_with_hard_edges_keep_every_band() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	// 100 solid bands of 0.8 px between x = 8 and 88: 200 stops, each band
	// boundary a pair at one offset.
	let band = |k: u32| [(k * 37) % 256, (k * 91) % 256, k * 2];
	let stops: Vec<Stop> = (0..100u32)
		.flat_map(|k| {
			let [r, g, b] = band(k).map(|v| v as f32 / 255.0);
			let color = Rgba::new(r, g, b, 1.0);
			[k, k + 1].map(|at| Stop { offset: at as f32 / 100.0, color })
		})
		.collect();
	assert_eq!(stops.len(), 200);
	let alphas: Vec<(f32, f32)> = (0..100u32)
		.flat_map(|k| {
			let alpha = ((k * 53) % 256) as f32 / 255.0;
			[k, k + 1].map(|at| (at as f32 / 100.0, alpha))
		})
		.collect();
	let bounds = Rect::new(0.0, 0.0, 96.0, 64.0);
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fill(
		Rect::new(0.0, 0.0, 96.0, 32.0),
		Radii::ZERO,
		&Paint::Gradient(Gradient::new(
			GradientGeometry::Linear { start: Vec2::new(8.0, 0.0), end: Vec2::new(88.0, 0.0) },
			stops,
		)),
	);
	let mut layer = Layer::new(bounds);
	layer.mask = Some(Mask::Linear {
		start:     Vec2::new(8.0, 0.0),
		end:       Vec2::new(88.0, 0.0),
		stops:     alphas,
		repeating: false,
	});
	scene.push_layer(layer);
	scene.fill(Rect::new(0.0, 32.0, 96.0, 32.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
	scene.pop_layer();
	let image = draw(&gpu, &mut renderer, &scene);
	for x in 0..96u32 {
		// Pixel centers fall at least 1/8 band from any band edge.
		let k = (((x as f32 + 0.5 - 8.0) * 1.25).floor() as i32).clamp(0, 99) as u32;
		let p = image.pixel(x, 16).0;
		for (actual, expected) in p.into_iter().zip(band(k)) {
			assert!(actual.abs_diff(expected as u8) <= 2, "x {x}: {p:?} is not band {k}");
		}
		let alpha = image.pixel(x, 48).0[3];
		let expected = ((k * 53) % 256) as u8;
		assert!(alpha.abs_diff(expected) <= 2, "x {x}: mask alpha {alpha} is not band {k}");
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn dense_mesh_interpolates_every_small_triangle() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let (cols, rows) = (64u32, 48u32);
	let color = |x: f32, y: f32| Rgba::new(x / 64.0, y / 48.0, 0.5, 1.0);
	let vertices: Arc<[MeshVertex]> = (0..=rows)
		.flat_map(|y| {
			(0..=cols).map(move |x| MeshVertex {
				position: Vec2::new(x as f32, y as f32),
				color:    color(x as f32, y as f32),
			})
		})
		.collect();
	let at = |x: u32, y: u32| y * (cols + 1) + x;
	let triangles: Arc<[[u32; 3]]> = (0..rows)
		.flat_map(|y| (0..cols).map(move |x| (x, y)))
		.flat_map(|(x, y)| {
			[[at(x, y), at(x + 1, y), at(x + 1, y + 1)], [at(x, y), at(x + 1, y + 1), at(x, y + 1)]]
		})
		.collect();
	assert_eq!(triangles.len(), 6144);
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fill(
		Rect::new(0.0, 0.0, 64.0, 48.0),
		Radii::ZERO,
		&Paint::Mesh(Mesh { vertices, triangles, tile: None }),
	);
	let image = draw(&gpu, &mut renderer, &scene);
	for (x, y) in [(1, 1), (10, 20), (40, 7), (33, 33), (62, 46)] {
		let expected = color(x as f32 + 0.5, y as f32 + 0.5);
		let p = image.pixel(x, y).0;
		for (channel, value) in [expected.r(), expected.g(), expected.b(), 1.0]
			.into_iter()
			.enumerate()
		{
			near(p[channel], (value * 255.0).round() as u8);
		}
	}
	assert_eq!(image.pixel(70, 20).0[3], 0);
}

#[cfg_attr(not(target_os = "macos"), test)]
fn squircle_corner_differs_from_circle_without_changing_center() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let make = |exponent| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fill_shape(
			&ShapeSet::new(
				vec![Shape {
					rect: Rect::new(8.0, 8.0, 40.0, 40.0),
					radii: Radii::all(20.0),
					exponent,
				}],
				0.0,
			),
			&Paint::Solid(Rgba::WHITE),
		);
		scene
	};
	let circular = draw(&gpu, &mut renderer, &make(2.0));
	let squircle = draw(&gpu, &mut renderer, &make(4.0));
	assert_eq!(circular.pixel(12, 12).0[3], 0);
	assert!(squircle.pixel(12, 12).0[3] > 240);
	assert_eq!(circular.pixel(28, 28), squircle.pixel(28, 28));
}

#[cfg_attr(not(target_os = "macos"), test)]
fn matrix_bias_uses_straight_rgba_and_preserves_step_clamping() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let rows =
		[[0.0, 0.0, 0.0, 0.0, 0.8], [0.0, 0.0, 0.0, 0.0, 0.2], [0.0; 5], [0.0, 0.0, 0.0, 0.5, 0.0]];
	let image = draw(
		&gpu,
		&mut renderer,
		&filtered(Filter::ColorMatrix(rows), Rgba::new(1.0, 0.0, 0.0, 0.5)),
	);
	let p = image.pixel(24, 24).0;
	near(p[0], 204);
	near(p[1], 51);
	near(p[3], 64);
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let mut layer = Layer::new(Rect::new(0.0, 0.0, 32.0, 32.0));
	layer.filters = vec![
		Filter::ColorMatrix([[2.0, 0.0, 0.0, 0.0, 0.0], [0.0; 5], [0.0; 5], [
			0.0, 0.0, 0.0, 1.0, 0.0,
		]]),
		Filter::ColorMatrix([[1.0, 0.0, 0.0, 0.0, -0.5], [0.0; 5], [0.0; 5], [
			0.0, 0.0, 0.0, 1.0, 0.0,
		]]),
	];
	scene.push_layer(layer);
	scene.fill(
		Rect::new(0.0, 0.0, 32.0, 32.0),
		Radii::ZERO,
		&Paint::Solid(Rgba::new(0.75, 0.0, 0.0, 1.0)),
	);
	scene.pop_layer();
	near(draw(&gpu, &mut renderer, &scene).pixel(16, 16).0[0], 128);
}

#[cfg_attr(not(target_os = "macos"), test)]
fn matrix_alpha_bias_generates_and_invalidates_empty_layer_pixels() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	for alpha in [0.5, 1.0, 0.0] {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		let mut layer = Layer::new(Rect::new(8.0, 8.0, 16.0, 16.0));
		layer
			.filters
			.push(Filter::ColorMatrix([[0.0, 0.0, 0.0, 0.0, 1.0], [0.0; 5], [0.0; 5], [
				0.0, 0.0, 0.0, 0.0, alpha,
			]]));
		scene.push_layer(layer);
		scene.pop_layer();
		near(draw(&gpu, &mut renderer, &scene).pixel(16, 16).0[3], (alpha * 255.0) as u8);
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn mesh_paints_interpolate_vertex_colors() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fill(
		Rect::new(0.0, 0.0, 40.0, 40.0),
		Radii::ZERO,
		&Paint::Mesh(Mesh {
			vertices:  Arc::from([
				MeshVertex { position: Vec2::new(0.0, 0.0), color: Rgba::new(1.0, 0.0, 0.0, 1.0) },
				MeshVertex { position: Vec2::new(40.0, 0.0), color: Rgba::new(0.0, 1.0, 0.0, 1.0) },
				MeshVertex { position: Vec2::new(0.0, 40.0), color: Rgba::new(0.0, 0.0, 1.0, 1.0) },
			]),
			triangles: Arc::from([[0, 1, 2]]),
			tile:      None,
		}),
	);
	let image = draw(&gpu, &mut renderer, &scene);
	let p = image.pixel(10, 10).0;
	assert!(p[0] > p[1] && p[1] > 50 && p[2] > 50);
	assert_eq!(image.pixel(35, 35).0[3], 0);
}

#[cfg_attr(not(target_os = "macos"), test)]
fn mesh_tiles_repeat_in_rectangles_and_glyph_ink() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let tile = Some(Tile {
		origin:  Vec2::new(4.0, 0.0),
		size:    Size::new(16.0, 16.0),
		repeat:  [true; 2],
		spacing: Vec2::splat(0.0),
	});
	let paints = [Paint::Mesh(Mesh {
		tile,
		vertices: Arc::from([
			MeshVertex { position: Vec2::new(0.0, 0.0), color: Rgba::new(1.0, 0.0, 0.0, 1.0) },
			MeshVertex { position: Vec2::new(16.0, 0.0), color: Rgba::new(0.0, 1.0, 0.0, 1.0) },
			MeshVertex { position: Vec2::new(0.0, 16.0), color: Rgba::new(0.0, 0.0, 1.0, 1.0) },
		]),
		triangles: Arc::from([[0, 1, 2]]),
	})];
	for paint in paints {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fill(Rect::new(-8.0, 0.0, 80.0, 48.0), Radii::ZERO, &paint);
		let image = draw(&gpu, &mut renderer, &scene);
		assert_eq!(image.pixel(1, 5), image.pixel(17, 5), "tile repeats after negative origin");
		assert_ne!(image.pixel(1, 5), image.pixel(9, 5), "tile contains varying paint");
		scene.clear(stencil_color::Rgba8::TRANSPARENT);
		scene.glyphs(
			&[GlyphInstance { key: GlyphKey(1), x: 8.0, y: 8.0 }, GlyphInstance {
				key: GlyphKey(1),
				x:   24.0,
				y:   8.0,
			}],
			&paint,
		);
		let image = draw(&gpu, &mut renderer, &scene);
		assert!(image.pixel(9, 5).0[3] > 0);
		assert_eq!(image.pixel(9, 5), image.pixel(25, 5), "glyph coverage preserves paint tiling");
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn single_stop_gradient_tiles_keep_no_repeat_boundaries_and_space_gaps() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let tile = Tile {
		origin:  Vec2::new(4.0, 4.0),
		size:    Size::new(8.0, 8.0),
		repeat:  [true, false],
		spacing: Vec2::new(4.0, 0.0),
	};
	{
		let paint = Paint::Gradient(
			Gradient::new(GradientGeometry::Linear { start: Vec2::ZERO, end: Vec2::new(8.0, 0.0) }, [
				Stop { offset: 0.0, color: Rgba::WHITE },
			])
			.with_tile(tile),
		);
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fill(Rect::new(0.0, 0.0, 64.0, 48.0), Radii::ZERO, &paint);
		let image = draw(&gpu, &mut renderer, &scene);
		assert_eq!(image.pixel(6, 6).0[3], 255);
		assert_eq!(image.pixel(13, 6).0[3], 0, "space gap");
		assert_eq!(image.pixel(18, 6).0[3], 255, "next repeated tile");
		assert_eq!(image.pixel(6, 2).0[3], 0, "before nonrepeated y tile");
		assert_eq!(image.pixel(6, 14).0[3], 0, "after nonrepeated y tile");
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn transformed_tiles_interpolate_in_the_authored_color_and_alpha_space() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let gradient =
		Gradient::new(GradientGeometry::Linear { start: Vec2::ZERO, end: Vec2::new(9.0, 0.0) }, [
			Stop { offset: 0.0, color: Rgba::new(1.0, 0.0, 0.0, 0.0) },
			Stop { offset: 1.0, color: Rgba::new(0.0, 0.0, 1.0, 1.0) },
		])
		.with_transform(stencil_math::Affine2::from_scale_angle_translation(
			Vec2::new(2.0, 1.0),
			0.0,
			Vec2::new(0.5, 0.0),
		))
		.with_tile(Tile {
			origin:  Vec2::splat(2.0),
			size:    Size::new(20.0, 12.0),
			repeat:  [true, false],
			spacing: Vec2::new(4.0, 0.0),
		});
	let cases = [
		(AlphaInterpolation::Straight, GradientColorSpace::Srgb, [128, 0, 128, 128]),
		(AlphaInterpolation::Straight, GradientColorSpace::LinearSrgb, [188, 0, 188, 128]),
		(AlphaInterpolation::Premultiplied, GradientColorSpace::LinearSrgb, [0, 0, 255, 128]),
	];
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	for (i, (alpha, space, _)) in cases.into_iter().enumerate() {
		let paint = Paint::Gradient(gradient.clone().with_interpolation(alpha, space));
		scene.fill(Rect::new(8.0, (i * 20) as f32, 54.0, 18.0), Radii::ZERO, &paint);
	}
	let image = draw(&gpu, &mut renderer, &scene);
	for (i, (_, _, expected)) in cases.into_iter().enumerate() {
		let y = 7 + i as u32 * 20;
		for x in [19, 43] {
			for (actual, expected) in image.pixel(x, y).0.into_iter().zip(expected) {
				near(actual, expected);
			}
		}
		assert_eq!(image.pixel(31, y).0[3], 0);
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn gradient_spread_resolves_unit_and_stop_intervals_separately() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let gradient =
		Gradient::new(GradientGeometry::Linear { start: Vec2::ZERO, end: Vec2::new(10.0, 0.0) }, [
			Stop { offset: 0.2, color: Rgba::new(1.0, 0.0, 0.0, 1.0) },
			Stop { offset: 0.6, color: Rgba::new(0.0, 0.0, 1.0, 1.0) },
		]);
	let cases = [
		(Spread::Pad, [0, 0, 255, 255]),
		(Spread::Repeat, [32, 0, 223, 255]),
		(Spread::Reflect, [96, 0, 159, 255]),
		(Spread::RepeatStops, [159, 0, 96, 255]),
	];
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	for (i, (spread, _)) in cases.into_iter().enumerate() {
		let paint = Paint::Gradient(gradient.clone().with_spread(spread));
		scene.fill(Rect::new(0.0, (i * 12) as f32, 24.0, 12.0), Radii::ZERO, &paint);
	}
	let image = draw(&gpu, &mut renderer, &scene);
	for (i, (_, expected)) in cases.into_iter().enumerate() {
		for (actual, expected) in image
			.pixel(15, 6 + i as u32 * 12)
			.0
			.into_iter()
			.zip(expected)
		{
			near(actual, expected);
		}
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn glyph_effects_move_ink_and_blur_without_affecting_missing_entries() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let make = |blur| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.glyphs_effects(
			&[GlyphInstance { key: GlyphKey(1), x: 8.0, y: 16.0 }, GlyphInstance {
				key: GlyphKey(2),
				x:   40.0,
				y:   16.0,
			}],
			&[GlyphEffect {
				offset: Vec2::new(8.0, 0.0),
				scale: Vec2::new(2.0, 1.0),
				opacity: 0.5,
				blur,
			}],
			&Paint::Solid(Rgba::WHITE),
		);
		scene
	};
	let sharp = draw(&gpu, &mut renderer, &make(0.0));
	assert_eq!(sharp.pixel(9, 13).0[3], 0);
	near(sharp.pixel(16, 13).0[3], 128);
	assert_eq!(sharp.pixel(41, 13).0[3], 255);
	let blurred = draw(&gpu, &mut renderer, &make(2.0));
	assert!(blurred.pixel(12, 13).0[3] > 0);
	assert_eq!(blurred.pixel(41, 13).0[3], 255);
}

#[cfg_attr(not(target_os = "macos"), test)]
fn fractional_glyph_blur_preserves_transparent_slot_edges() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	// Two opaque slots. Compare the first to the original bilinear grid
	// including the transparent texels just beyond its four edges.
	for sigma in [1.0_f32, 2.0, 3.0] {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.glyphs_effects(
			&[GlyphInstance { key: GlyphKey(1), x: 24.25, y: 28.625 }, GlyphInstance {
				key: GlyphKey(2),
				x:   64.0,
				y:   28.0,
			}],
			&[GlyphEffect { blur: sigma, ..Default::default() }],
			&Paint::Solid(Rgba::WHITE),
		);
		let image = draw(&gpu, &mut renderer, &scene);
		let spacing = (sigma * 0.5).max(1.0);
		let radius = (3.0 * sigma / spacing).ceil() as i32;
		let coverage = |p: f32| {
			let mut value = 0.0;
			let mut total = 0.0;
			for i in -radius..=radius {
				let d = i as f32 * spacing;
				let weight = (-0.5 * (d / sigma).powi(2)).exp();
				let at = p + d;
				value += weight * (at + 0.5).min(4.5 - at).clamp(0.0, 1.0);
				total += weight;
			}
			value / total
		};
		for y in 22..31 {
			for x in 22..31 {
				let alpha = coverage(x as f32 + 0.5 - 24.25) * coverage(y as f32 + 0.5 - 24.625);
				near(image.pixel(x, y).0[3], (255.0 * alpha).round() as u8);
			}
		}
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn destination_in_masks_empty_pixels_and_preserves_parent_clip() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let bounds = Rect::new(8.0, 8.0, 64.0, 48.0);
	let ink = Rect::new(16.0, 16.0, 16.0, 16.0);
	let make = |opacity, ink_alpha| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fill(Rect::new(0.0, 0.0, 96.0, 64.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
		scene.push_clip(Rect::new(8.0, 8.0, 48.0, 48.0), Radii::ZERO);
		let mut mask = Layer::new(bounds);
		mask.blend = BlendMode::DestinationIn;
		mask.opacity = opacity;
		mask.clip = Some((ink, Radii::ZERO));
		scene.push_layer(mask);
		if ink_alpha > 0.0 {
			scene.fill(bounds, Radii::ZERO, &Paint::Solid(Rgba::new(1.0, 1.0, 1.0, ink_alpha)));
		}
		scene.pop_layer();
		scene.pop_clip();
		scene
	};
	let initial = draw(&gpu, &mut renderer, &make(0.5, 0.5));
	near(initial.pixel(24, 24).0[3], 64);
	assert_eq!(initial.pixel(40, 24).0[3], 0, "transparent mask pixels erase the parent");
	assert_eq!(initial.pixel(60, 24).0[3], 255, "parent clip is neutral outside its bounds");
	assert_eq!(initial.pixel(4, 24).0[3], 255, "mask bounds do not erase outside the group");
	for scene in [make(1.0, 0.0), make(0.0, 1.0)] {
		let actual = draw(&gpu, &mut renderer, &scene);
		assert_eq!(actual.pixel(24, 24).0[3], 0, "empty and zero-opacity masks still erase");
		let mut fresh = Renderer::new(&gpu);
		assert_eq!(actual, draw(&gpu, &mut fresh, &scene), "full mask bounds participate in damage");
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn luminance_mask_preserves_translucent_coverage_and_group_opacity() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let bounds = Rect::new(8.0, 8.0, 64.0, 48.0);
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let mut group = Layer::new(bounds);
	group.opacity = 0.5;
	scene.push_layer(group);
	scene.fill(bounds, Radii::ZERO, &Paint::Solid(Rgba::WHITE));
	let mut mask = Layer::new(bounds);
	mask.blend = BlendMode::DestinationIn;
	mask.filters.push(Filter::LuminanceToAlpha);
	scene.push_layer(mask);
	scene.fill(
		Rect::new(16.0, 16.0, 16.0, 16.0),
		Radii::ZERO,
		&Paint::Solid(Rgba::new(1.0, 0.0, 0.0, 0.5)),
	);
	scene.pop_layer();
	scene.pop_layer();
	let image = draw(&gpu, &mut renderer, &scene);
	near(image.pixel(24, 24).0[3], 14);
	assert_eq!(image.pixel(40, 24).0[3], 0);
}

#[cfg_attr(not(target_os = "macos"), test)]
fn scene_image_lease_survives_external_drop_then_retires() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let id = renderer.upload_image(&gpu, &ImageData {
		width:  1,
		height: 1,
		format: ImageFormat::Rgba8Premul,
		bytes:  vec![255; 4],
	});
	let lease = renderer.retire_image_on_drop(id);
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.retain_image(&lease);
	scene.image(Rect::new(0.0, 0.0, 16.0, 16.0), Radii::ZERO, id, 1.0, Sampling::Linear);
	drop(lease);
	assert_eq!(draw(&gpu, &mut renderer, &scene).pixel(8, 8).0[3], 255);
	scene.clear(stencil_color::Rgba8::TRANSPARENT);
	scene.image(Rect::new(0.0, 0.0, 16.0, 16.0), Radii::ZERO, id, 1.0, Sampling::Linear);
	assert_eq!(draw(&gpu, &mut renderer, &scene).pixel(8, 8).0[3], 0);
}

test_gpu::batch!(shared_device_regressions:
	smooth_shape_neck_and_shapes_within_the_cap_reach_gpu,
	shapes_past_the_cap_neither_draw_nor_bound,
	hundreds_of_stops_with_hard_edges_keep_every_band,
	dense_mesh_interpolates_every_small_triangle,
	squircle_corner_differs_from_circle_without_changing_center,
	matrix_bias_uses_straight_rgba_and_preserves_step_clamping,
	matrix_alpha_bias_generates_and_invalidates_empty_layer_pixels,
	mesh_paints_interpolate_vertex_colors,
	mesh_tiles_repeat_in_rectangles_and_glyph_ink,
	single_stop_gradient_tiles_keep_no_repeat_boundaries_and_space_gaps,
	transformed_tiles_interpolate_in_the_authored_color_and_alpha_space,
	gradient_spread_resolves_unit_and_stop_intervals_separately,
	glyph_effects_move_ink_and_blur_without_affecting_missing_entries,
	fractional_glyph_blur_preserves_transparent_slot_edges,
	destination_in_masks_empty_pixels_and_preserves_parent_clip,
	luminance_mask_preserves_translucent_coverage_and_group_opacity,
	scene_image_lease_survives_external_drop_then_retires,
);
