//! Deferred Metal drawing fuses uploads with the drawing command buffer.
#![cfg(target_os = "macos")]

use std::ptr::NonNull;

use objc2_quartz_core::CAMetalLayer;
use stencil_color::Rgba;
use stencil_gfx::{
	GlyphFormat, GlyphImage, GlyphInstance, GlyphKey, GlyphSource, Gpu, Paint, Presented, Radii,
	Rect, Renderer, Scene, Surface, gpu::metal::committed_command_buffers,
};

/// Frames measured after setting up.
const FRAMES: u64 = 6;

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

/// A moving square and, optionally, a new glyph.
fn scene(x: f32, glyph: Option<GlyphKey>) -> Scene {
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fill(Rect::new(x, 4.0, 16.0, 16.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
	if let Some(key) = glyph {
		scene.glyphs(&[GlyphInstance { key, x, y: 28.0 }], &Paint::Solid(Rgba::WHITE));
	}
	scene
}

#[test]
fn frames_fuse_glyph_uploads_into_their_drawing_submission() {
	let gpu = Gpu::new().expect("GPU device");
	if gpu.info.backend != "Metal" {
		return;
	}
	let layer = CAMetalLayer::new();
	// SAFETY: `layer` is a live CAMetalLayer that outlives the surface, which
	// is dropped before it.
	let mut surface = unsafe { Surface::from_metal_layer(&gpu, NonNull::from(&*layer).cast()) }
		.expect("a surface on the layer");
	surface.configure(&gpu, 64, 48);
	let mut renderer = Renderer::new(&gpu);
	// The first frame sets up on this thread; the frames after it go to the
	// renderer's courier, as a window's do.
	for x in [0.0, 4.0] {
		assert_eq!(
			renderer.render_surface(
				&gpu,
				&mut surface,
				&scene(x, None),
				&mut Blocks,
				1.0,
				Rgba::BLACK
			),
			Presented::Shown
		);
	}
	// The second one's command buffer is committed beside this thread.
	surface.settle();
	for held in [false, true] {
		for upload in [false, true] {
			let before = committed_command_buffers();
			for i in 0..FRAMES {
				let x = 8.0 + 4.0 * i as f32;
				let glyph = upload.then_some(GlyphKey(i + 1 + u64::from(held) * FRAMES));
				let scene = scene(x, glyph);
				let shown = if held {
					assert!(renderer.draw(&gpu, &surface, &scene, &mut Blocks, 1.0, Rgba::BLACK));
					renderer.submit_drawn(&gpu);
					renderer.present(&gpu, &mut surface)
				} else {
					renderer.render_surface(&gpu, &mut surface, &scene, &mut Blocks, 1.0, Rgba::BLACK)
				};
				assert_eq!(shown, Presented::Shown);
				// A window draws only when its pool has a free surface; frames
				// back to back would hold all of them before Metal schedules
				// the first.
				surface.settle();
			}
			assert_eq!(
				committed_command_buffers() - before,
				FRAMES * (1 + u64::from(held)),
				"no separate upload buffer (held={held}, uploads={upload})",
			);
		}
	}
}
