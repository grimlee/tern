//! Cases and their runners: GPU time per frame from timestamp queries, and
//! one captured frame per case for pixel parity.
//!
//! A [`Case::scene`] is drawn by the real [`Renderer`] (`render_offscreen`,
//! a window frame, timed from its first pass to its last); by default every
//! frame starts with [`Renderer::reset_caches`], so layer rasters, filters
//! and backdrops are redrawn instead of reused. A [`Case::raw`] records its
//! own passes with gfx's GPU layer ([`stencil_gfx::gpu`]), for pipelines
//! outside the 2D renderer; a raw case creating a
//! module from a repo shader passes its source through
//! [`stencil_gfx::patch_wgsl`], so `sb compare` can swap the edited file in.

use stencil_color::Rgba;
use stencil_gfx::{
	GlyphFormat, GlyphImage, GlyphKey, GlyphSource, Gpu, RenderOptions, Renderer, Scene,
	gpu::{self, BufferDesc, BufferUses, Lap, UNIFORM_ALIGN},
};

/// Glyph source rasterizing every key to an opaque 3x3 block, so text draws
/// deterministically without fonts.
pub struct Blocks;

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

/// One captured frame: `width x height` pixels of 4 bytes, rows top to
/// bottom (RGBA for scene cases; raw cases pick their target's order).
pub struct Frame {
	/// Width in px.
	pub width:  u32,
	/// Height in px.
	pub height: u32,
	/// `width * height * 4` bytes.
	pub bytes:  Vec<u8>,
}

/// A raw case's per-process state: its pipelines, buffers and targets.
pub trait RawFrame {
	/// Records one frame, taking the timestamp of its passes
	/// (`stamps.only()` for a frame of one pass).
	fn encode(&mut self, gpu: &Gpu, commands: &mut gpu::Commands, stamps: &Stamps);
	/// The output of the frame just recorded and submitted, for parity.
	fn readback(&mut self, gpu: &Gpu) -> Frame;
}

/// Timestamps bracketing a raw frame's passes.
pub struct Stamps {
	watch: gpu::Stopwatch,
}

impl Stamps {
	/// The stamp of a frame, timing it from its first pass's beginning to
	/// its last pass's end.
	// An `Option`, as a pass takes it.
	#[expect(clippy::unnecessary_wraps, reason = "what `PassDesc::stamp` takes")]
	pub const fn only(&self) -> Option<gpu::Stamp<'_>> {
		Some(gpu::Stamp { watch: &self.watch, lap: 0, begin: true, end: true })
	}
}

/// A uniform buffer holding the one block `block` (whole binding units).
pub fn uniform_buffer(gpu: &Gpu, label: &str, block: &[u8]) -> gpu::Buffer {
	let mut contents = vec![0; block.len().next_multiple_of(UNIFORM_ALIGN as usize)];
	contents[..block.len()].copy_from_slice(block);
	let desc = BufferDesc { label, size: contents.len() as u64, uses: BufferUses::UNIFORM };
	gpu.device.buffer(&desc, Some(&contents))
}

type Build = Box<dyn Fn(&Gpu, &mut Renderer) -> Scene>;
type Setup = Box<dyn Fn(&Gpu) -> Box<dyn RawFrame>>;

enum Kind {
	Scene { size: [u32; 2], scale: f32, options: Option<RenderOptions>, build: Build },
	Raw(Setup),
}

/// One benchmark. Names are `[a-z0-9_.-]+` and unique: they key the
/// comparison and name the captured frame's file.
pub struct Case {
	/// The case's name.
	pub name: String,
	kind:     Kind,
}

impl Case {
	/// A scene drawn by the renderer at `size` device px (scale 1, opaque
	/// black clear, caches reset every frame). `build` runs once per process
	/// and may upload images through the renderer.
	pub fn scene(
		name: &str,
		size: [u32; 2],
		build: impl Fn(&Gpu, &mut Renderer) -> Scene + 'static,
	) -> Self {
		Self {
			name: name.to_owned(),
			kind: Kind::Scene { size, scale: 1.0, options: None, build: Box::new(build) },
		}
	}

	/// Passes the case records itself; `setup` runs once per process.
	pub fn raw(name: &str, setup: impl Fn(&Gpu) -> Box<dyn RawFrame> + 'static) -> Self {
		Self { name: name.to_owned(), kind: Kind::Raw(Box::new(setup)) }
	}

	/// Device px per logical px (scene cases).
	#[must_use]
	pub const fn scale(mut self, value: f32) -> Self {
		if let Kind::Scene { scale, .. } = &mut self.kind {
			*scale = value;
		}
		self
	}

	/// Renderer options, e.g. MSAA (scene cases).
	#[must_use]
	pub const fn options(mut self, value: RenderOptions) -> Self {
		if let Kind::Scene { options, .. } = &mut self.kind {
			*options = Some(value);
		}
		self
	}
}

/// A case set up to draw frames: its renderer and scene, or its raw state.
#[expect(
	clippy::large_enum_variant,
	reason = "one runner per case, built once; boxing only adds indirection to the timed loop"
)]
pub enum Runner<'a> {
	/// A scene case.
	Scene {
		/// The case's parameters.
		case:     &'a Case,
		/// Draws it, with GPU timing on.
		renderer: Renderer,
		/// Built once.
		scene:    Scene,
	},
	/// A raw case.
	Raw {
		/// Its pipelines and targets.
		frame: Box<dyn RawFrame>,
		/// Times its frames.
		clock: Clock,
	},
}

impl<'a> Runner<'a> {
	/// Sets `case` up: builds its scene or raw state.
	///
	/// # Panics
	/// When the device has no timestamp queries.
	pub fn new(gpu: &Gpu, case: &'a Case) -> Self {
		match &case.kind {
			Kind::Scene { options, build, .. } => {
				let mut renderer = Renderer::new(gpu);
				if let Some(options) = options {
					renderer.set_options(gpu, options);
				}
				assert!(renderer.set_gpu_timing(gpu, true), "the device has no timestamp queries");
				let scene = build(gpu, &mut renderer);
				Self::Scene { case, renderer, scene }
			},
			Kind::Raw(setup) => Self::Raw { frame: setup(gpu), clock: Clock::new(gpu) },
		}
	}

	/// Draws one frame and returns its GPU time (ms), waiting for it.
	///
	/// # Panics
	/// When the renderer reports no GPU time for the frame.
	pub fn frame(&mut self, gpu: &Gpu) -> f64 {
		match self {
			Self::Scene { case, renderer, scene } => {
				let Kind::Scene { size, scale, .. } = &case.kind else {
					unreachable!("a scene runner has a scene case")
				};
				renderer.reset_caches();
				renderer.render_offscreen(
					gpu,
					scene,
					&mut Blocks,
					size[0],
					size[1],
					*scale,
					Rgba::BLACK,
				);
				gpu.wait_idle();
				renderer.poll_gpu_timing();
				let times = renderer.take_gpu_times();
				assert_eq!(times.len(), 1, "{}: no GPU time for a frame", case.name);
				times[0]
			},
			Self::Raw { frame, clock } => clock.frame(gpu, frame.as_mut()),
		}
	}

	/// One frame's pixels, for parity: a scene read back through
	/// `render_to_image` (straight alpha, RGBA), a raw case's `readback`.
	pub fn capture(&mut self, gpu: &Gpu) -> Frame {
		match self {
			Self::Scene { case, renderer, scene } => {
				let Kind::Scene { size, scale, .. } = &case.kind else {
					unreachable!("a scene runner has a scene case")
				};
				let image = renderer.render_to_image(
					gpu,
					scene,
					&mut Blocks,
					size[0],
					size[1],
					*scale,
					Rgba::BLACK,
				);
				Frame {
					width:  image.width,
					height: image.height,
					bytes:  image.pixels.iter().flat_map(|p| p.0).collect(),
				}
			},
			Self::Raw { frame, clock } => {
				clock.frame(gpu, frame.as_mut());
				frame.readback(gpu)
			},
		}
	}
}

/// Reads back a 2D texture of a 4-byte format (made to be copied from) as
/// stored.
pub fn read_texture(gpu: &Gpu, texture: &gpu::Texture) -> Frame {
	let [width, height] = texture.size();
	Frame { width, height, bytes: gpu.device.read_texture(texture, [0, 0, width, height]) }
}

/// Times a raw case's frames: one stopwatch lap from its first pass's
/// beginning to its last pass's end.
pub struct Clock {
	stamps: Stamps,
}

impl Clock {
	/// # Panics
	/// When the device's passes write no timestamps.
	fn new(gpu: &Gpu) -> Self {
		let watch = gpu
			.device
			.stopwatch(1)
			.expect("the device has no pass timestamps");
		Self { stamps: Stamps { watch } }
	}

	/// Records, submits and times one raw frame (ms).
	///
	/// # Panics
	/// When the GPU reports no time for the frame.
	fn frame(&self, gpu: &Gpu, frame: &mut dyn RawFrame) -> f64 {
		let mut commands = gpu.device.commands();
		frame.encode(gpu, &mut commands, &self.stamps);
		gpu.device.submit([commands], None);
		gpu.wait_idle();
		match self.stamps.watch.lap(0) {
			Lap::Done(ms) => ms,
			lap => panic!("no GPU time for a raw frame: {lap:?}"),
		}
	}
}
