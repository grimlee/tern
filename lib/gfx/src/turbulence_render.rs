//! Draws [`Turbulence`] noise into deferred raster tiles on the GPU.
//!
//! Planning ([`Canvas::render_turbulence`]) records a render for each noise
//! tile cache miss; [`Canvas::encode_turbulence`] encodes them ahead of
//! the canvas's planned ops, so every canvas samples finished renders in the
//! same submission.

use stencil_color::PremulRgba;

use crate::{
	DeferredGrid, Gpu, Turbulence,
	canvas::Canvas,
	gpu::{
		self, Bind, BufferDesc, BufferUses, Cull, Entry, EntryKind, LayoutDesc, Load, PassDesc,
		PipelineDesc, Stages, Topology, UNIFORM_ALIGN,
	},
	gpu_types::TurbulenceParams,
	renderer::{Shared, TARGET_FORMAT},
};

/// The noise pipeline and the layout of its parameters, shared by every
/// renderer of the device.
#[derive(Debug)]
pub struct TurbulencePipe {
	layout:              gpu::Layout,
	pub(crate) pipeline: gpu::Pipeline,
}

/// A noise render [`Canvas::encode_turbulence`] draws this frame.
#[derive(Debug)]
pub struct TurbulencePass {
	/// The image it fills.
	image:   u64,
	/// Its parameters.
	bind:    gpu::Bindings,
	/// The texels the filter's crop covers (x, y, width, height); the rest
	/// stays transparent.
	scissor: Option<[u32; 4]>,
}

/// The noise's parameters: one uniform block the fragment stage reads.
const PARAMS: [Entry; 1] = [Entry {
	binding: 0,
	stages:  Stages::Fragment,
	kind:    EntryKind::Uniform { size: size_of::<TurbulenceParams>() as u64, dynamic: false },
}];

impl TurbulencePipe {
	pub(crate) fn new(device: &gpu::Device) -> Self {
		let _span = tracing::debug_span!("turbulence_pipeline").entered();
		let layout = device.layout(&LayoutDesc { label: "stencil turbulence", groups: &[&PARAMS] });
		let shader = crate::renderer::effect_shader(
			device,
			"stencil turbulence",
			concat!(
				include_str!("shaders/turbulence.wgsl"),
				"\n",
				include_str!("shaders/turbulence_common.wgsl"),
			),
		);
		let pipeline = device.effect_pipeline(&PipelineDesc {
			label:             "stencil turbulence",
			layout:            &layout,
			shader:            &shader,
			vertex:            "vs_turbulence",
			fragment:          "fs_turbulence",
			constants:         &[],
			buffers:           &[],
			topology:          Topology::Triangles,
			cull:              Cull::None,
			format:            TARGET_FORMAT,
			blend:             None,
			depth:             None,
			samples:           1,
			alpha_to_coverage: false,
		});
		Self { layout, pipeline }
	}
}

impl Canvas {
	/// A new image of `grid` showing `noise` at `scale` device px per user
	/// unit; its render is recorded for [`Self::encode_turbulence`].
	pub(crate) fn render_turbulence(
		&mut self,
		sh: &mut Shared,
		gpu: &Gpu,
		noise: &Turbulence,
		scale: f32,
		grid: DeferredGrid,
	) -> u64 {
		let device = &gpu.device;
		let pipe = sh.pipes.turbulence(device);
		// A uniform buffer holds whole binding units.
		let block = size_of::<TurbulenceParams>();
		let mut contents = vec![0; block.next_multiple_of(UNIFORM_ALIGN as usize)];
		contents[..block].copy_from_slice(bytemuck::bytes_of(&noise.params(grid.origin, scale)));
		let params = device.buffer(
			&BufferDesc {
				label: "stencil turbulence",
				size:  contents.len() as u64,
				uses:  BufferUses::UNIFORM,
			},
			Some(&contents),
		);
		let bind = device.bindings(&pipe.layout, 0, &[Bind::buffer(&params, 0, block as u64)]);
		let image = sh.insert_render_image(device, grid.size);
		let scissor = noise.scissor(grid.origin, scale, grid.size);
		self
			.bufs
			.turbulence_passes
			.push(TurbulencePass { image, bind, scissor });
		image
	}

	/// Encodes this canvas's noise renders (one pass each: clear, then the
	/// noise over the crop). Returns how many passes it began.
	pub(crate) fn encode_turbulence(&self, sh: &Shared, commands: &mut gpu::Commands) -> u32 {
		let Some(pipe) = sh.pipes.turbulence_pipe() else {
			return 0;
		};
		let mut passes = 0;
		for pass in &self.bufs.turbulence_passes {
			let Some(image) = sh.images.get(&pass.image) else {
				continue;
			};
			let mut rpass = commands.pass(&PassDesc::new(
				"stencil turbulence",
				&image.texture,
				Load::Clear(PremulRgba([0.0; 4])),
			));
			passes += 1;
			if let Some(scissor) = pass.scissor {
				rpass.pipeline(&pipe.pipeline);
				rpass.bind(0, &pass.bind, &[]);
				rpass.scissor(scissor);
				rpass.draw(0..3, 0..1);
			}
		}
		passes
	}
}
