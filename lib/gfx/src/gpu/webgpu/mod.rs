//! The browser's WebGPU ([`WebGpu`]), on bindings of its own ([`sys`]).
//!
//! The mapping is nearly one to one: a recorder is a `GPUCommandEncoder`,
//! a pass a `GPURenderPassEncoder`, bindings a `GPUBindGroup` made for a
//! layout interned by its entries, a stream a `GPUBuffer` rewritten through
//! `queue.writeBuffer` from a scratch copy in wasm memory. What it adds is
//! what crossing into JavaScript costs: the descriptors of passes, copies
//! and writes are made once and refilled, strings the hot calls pass are
//! made once, and dynamic offsets and written bytes go over as offsets
//! into one view of wasm memory instead of a view made per call.
//!
//! Creation never fails synchronously in WebGPU: what the browser rejects
//! comes back as an `uncapturederror` event, raised on the device's
//! [`Faults`], and its loss through `device.lost`.

mod commands;
mod map;
mod surface;
mod sys;
mod watch;

use std::{
	cell::{Cell, RefCell},
	fmt,
	rc::Rc,
	sync::Arc,
};

use js_sys::{Array, Object, Promise, Reflect, Uint8Array, Uint32Array, WebAssembly};
use stencil_hash::HashMap;
use sys::{
	Dict, GpuAdapter, GpuBindGroup, GpuBindGroupLayout, GpuBuffer, GpuDevice, GpuOutOfMemoryError,
	GpuPipelineLayout, GpuQueue, GpuRenderPipeline, GpuSampler, GpuShaderModule, GpuTexture,
	GpuTextureView, GpuUncapturedErrorEvent,
};
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::JsFuture;

pub use self::{
	commands::Commands,
	surface::{Drawable, Surface},
	watch::Stopwatch,
};
use super::{
	backend::{Backend, Wait},
	faults::Faults,
	types::{
		AdapterInfo, AdapterKind, Api, Bind, BufferDesc, BufferUses, Caps, Entry, EntryKind, Error,
		Factor, Format, Handles, InstanceDesc, LayoutDesc, PipelineDesc, SamplerDesc, Source,
		SurfaceTarget, TextureDesc, TextureWrite, Topology, Uses,
	},
};

/// The browser's WebGPU: the backend of wasm32.
#[derive(Clone, Copy, Debug)]
pub struct WebGpu;

impl Handles for WebGpu {
	type Buffer = Buffer;
	type Layout = Layout;
	type Sampler = Sampler;
	type Shader = Shader;
	type Stopwatch = Stopwatch;
	type Stream = Stream;
	type Texture = Texture;
}

impl Backend for WebGpu {
	type Adapter = Adapter;
	type Bindings = Bindings;
	type Commands = Commands;
	type Device = Device;
	type Drawable = Drawable;
	type Pipeline = Pipeline;
	type Surface = Surface;

	fn adapters(_: InstanceDesc) -> Wait<'static, Vec<Adapter>> {
		Box::pin(async {
			let Some(gpu) = navigator_gpu() else {
				tracing::debug!("the browser has no WebGPU (navigator.gpu)");
				return Vec::new();
			};
			let options = Dict::new();
			options.set_power_preference("high-performance");
			let mut answer = JsFuture::from(gpu.request_adapter(&options)).await;
			// Without a GPU, the browser's CPU rasterizer (SwiftShader,
			// WARP) where it has one. Asked only then: Chrome warns on the
			// console of every page it answers no adapter to.
			if answer
				.as_ref()
				.is_ok_and(|adapter| adapter.is_null() || adapter.is_undefined())
			{
				options.set_force_fallback_adapter(true);
				answer = JsFuture::from(gpu.request_adapter(&options)).await;
			}
			answer
				.inspect_err(|error| {
					tracing::debug!(error = %message(error), "requestAdapter failed");
				})
				.ok()
				.and_then(adapter)
				.into_iter()
				.collect()
		})
	}
}

/// `navigator.gpu`, where the browser has it.
fn navigator_gpu() -> Option<sys::Gpu> {
	let navigator = Reflect::get(&js_sys::global(), &JsValue::from_str("navigator")).ok()?;
	let gpu = Reflect::get(&navigator, &JsValue::from_str("gpu")).ok()?;
	(!gpu.is_undefined() && !gpu.is_null()).then(|| gpu.unchecked_into())
}

/// The adapter `requestAdapter` answered, if any, and if it runs the
/// renderer.
fn adapter(answer: JsValue) -> Option<Adapter> {
	if answer.is_null() || answer.is_undefined() {
		return None;
	}
	let raw: GpuAdapter = answer.unchecked_into();
	let limits = raw.limits();
	// The renderer reads three storage arrays in each stage (a fourth in
	// the fragment stage where the device has it); core WebGPU offers
	// eight, compatibility-mode adapters split the limit per stage and may
	// offer none to vertices.
	let storage = fewest(&limits, STORAGE_LIMITS);
	if storage < STORAGE_PER_STAGE {
		tracing::debug!(storage, "skipping a WebGPU adapter with too few storage buffers");
		return None;
	}
	let info = raw.info();
	let field = |name: &str| {
		Reflect::get(&info, &JsValue::from_str(name))
			.ok()
			.and_then(|value| value.as_string())
			.unwrap_or_default()
	};
	let vendor = field("vendor");
	let description = field("description");
	let architecture = field("architecture");
	let name = if description.is_empty() {
		format!("{vendor} {architecture}").trim().to_owned()
	} else {
		description
	};
	let fallback = Reflect::get(&info, &JsValue::from_str("isFallbackAdapter"))
		.ok()
		.and_then(|value| value.as_bool())
		.unwrap_or(false);
	Some(Adapter {
		info: AdapterInfo {
			name:        if name.is_empty() {
				"WebGPU adapter".to_owned()
			} else {
				name
			},
			vendor:      map::vendor(&vendor),
			device_id:   None,
			pci_address: None,
			kind:        if fallback {
				AdapterKind::Cpu
			} else {
				AdapterKind::Other
			},
			api:         Api::WebGpu,
			driver:      String::new(),
			low_power:   false,
			headless:    false,
		},
		raw,
	})
}

/// The limit `name` of `limits`, where the browser knows it.
fn limit(limits: &Object, name: &str) -> Option<f64> {
	Reflect::get(limits, &JsValue::from_str(name))
		.ok()
		.and_then(|value| value.as_f64())
}

/// The least of the limits `names` of `limits` the browser knows; infinite
/// when it knows none.
fn fewest<'a>(limits: &Object, names: impl IntoIterator<Item = &'a str>) -> f64 {
	names
		.into_iter()
		.filter_map(|name| limit(limits, name))
		.fold(f64::INFINITY, f64::min)
}

/// What a thrown or rejected JavaScript value says.
fn message(error: &JsValue) -> String {
	if let Some(error) = error.dyn_ref::<js_sys::Error>() {
		String::from(error.message())
	} else if let Some(text) = error.as_string() {
		text
	} else {
		format!("{error:?}")
	}
}

/// A failed call as the contract's error.
fn gpu_error(error: JsValue) -> Error {
	let text = message(&error);
	if error.dyn_ref::<js_sys::RangeError>().is_some() {
		Error::OutOfMemory(text)
	} else {
		Error::Gpu(text)
	}
}

/// Applies `label` where debug builds keep labels.
fn label(dict: &Dict, label: &str) {
	if cfg!(debug_assertions) && !label.is_empty() {
		dict.set_label(label);
	}
}

/// A WebGPU adapter.
#[derive(Debug)]
pub struct Adapter {
	raw:  GpuAdapter,
	info: AdapterInfo,
}

/// Storage buffers the renderer reads in each of the vertex and fragment
/// stages on every device; its fragment stages read one more where
/// [`Caps::fragment_storage`] has room for it.
const STORAGE_PER_STAGE: f64 = 3.0;

/// The limits on storage buffers per stage: the one of core WebGPU and the
/// per-stage ones of compatibility mode, where the browser has them.
const STORAGE_LIMITS: [&str; 3] = [
	"maxStorageBuffersPerShaderStage",
	"maxStorageBuffersInFragmentStage",
	"maxStorageBuffersInVertexStage",
];

/// The [`STORAGE_LIMITS`] that bound a fragment stage.
const FRAGMENT_STORAGE_LIMITS: [&str; 2] = [STORAGE_LIMITS[0], STORAGE_LIMITS[1]];

/// The limits the renderer raises from WebGPU's defaults to the adapter's,
/// besides [`STORAGE_LIMITS`]. Each is requested only where the adapter
/// names it: `requestDevice` fails on a limit it does not know.
const LIMITS: [&str; 4] = [
	"maxTextureDimension2D",
	"maxTextureArrayLayers",
	"maxStorageBufferBindingSize",
	"maxBufferSize",
];

/// The optional feature the stopwatch needs.
const TIMESTAMPS: &str = "timestamp-query";

impl super::backend::Adapter<WebGpu> for Adapter {
	fn info(&self) -> &AdapterInfo {
		&self.info
	}

	fn open(&self, faults: Arc<Faults>) -> Wait<'_, Result<Device, Error>> {
		Box::pin(async move {
			let desc = Dict::new();
			let timestamps = self.raw.features().has(TIMESTAMPS);
			let features = Array::new();
			if timestamps {
				features.push(&JsValue::from_str(TIMESTAMPS));
			}
			desc.set_required_features(&features);
			let adapter_limits = self.raw.limits();
			let limits = Object::new();
			for name in LIMITS.into_iter().chain(STORAGE_LIMITS) {
				if let Some(value) = limit(&adapter_limits, name) {
					Reflect::set(&limits, &JsValue::from_str(name), &JsValue::from_f64(value))
						.map_err(|error| Error::Device(message(&error)))?;
				}
			}
			desc.set_required_limits(&limits);
			let raw: GpuDevice = JsFuture::from(self.raw.request_device(&desc))
				.await
				.map_err(|error| Error::Device(message(&error)))?
				.unchecked_into();
			Ok(Device::new(raw, faults, timestamps))
		})
	}
}

/// What the device's recorders, streams and surfaces share: the device, its
/// queue and the JavaScript objects made once for the hot calls.
pub(super) struct Shared {
	device: GpuDevice,
	queue:  GpuQueue,
	faults: Arc<Faults>,
	/// Views of wasm memory and the memory size they were made at.
	memory: RefCell<Memory>,
	/// Strings the hot calls pass.
	words:  Words,
	/// The descriptors of passes and copies.
	forms:  commands::Forms,
}

impl fmt::Debug for Shared {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Shared")
			.field("device", &self.device)
			.finish()
	}
}

/// `GPULoadOp`, `GPUStoreOp` and `GPUIndexFormat` values, made once.
pub(super) struct Words {
	load:    JsValue,
	clear:   JsValue,
	store:   JsValue,
	discard: JsValue,
	uint32:  JsValue,
}

/// Views of all of wasm memory, made again once it grew: growing detaches
/// the buffer under them. Checking costs a `memory.size` instruction, not
/// a call into JavaScript.
#[derive(Default)]
struct Memory {
	/// Pages of memory the views cover.
	pages: usize,
	views: Option<(Uint8Array, Uint32Array)>,
}

impl Memory {
	/// The byte and 32-bit views, made again if memory grew since.
	fn fresh(&mut self) -> &(Uint8Array, Uint32Array) {
		let pages = core::arch::wasm32::memory_size::<0>();
		if pages != self.pages {
			self.views = None;
			self.pages = pages;
		}
		self.views.get_or_insert_with(|| {
			let buffer = wasm_bindgen::memory()
				.unchecked_into::<WebAssembly::Memory>()
				.buffer();
			(Uint8Array::new(&buffer), Uint32Array::new(&buffer))
		})
	}
}

impl Shared {
	/// Runs `with` on a byte view of all of wasm memory.
	fn bytes<R>(&self, with: impl FnOnce(&Uint8Array) -> R) -> R {
		let mut memory = self.memory.borrow_mut();
		with(&memory.fresh().0)
	}

	/// Runs `with` on a 32-bit view of all of wasm memory.
	fn words<R>(&self, with: impl FnOnce(&Uint32Array) -> R) -> R {
		let mut memory = self.memory.borrow_mut();
		with(&memory.fresh().1)
	}

	/// Writes `bytes` (a multiple of 4 long) into `buffer` from `offset`.
	fn write(&self, buffer: &GpuBuffer, offset: u64, bytes: &[u8]) -> Result<(), Error> {
		self
			.bytes(|memory| {
				self.queue.write_buffer(
					buffer,
					offset as f64,
					memory,
					bytes.as_ptr() as usize as f64,
					bytes.len() as f64,
				)
			})
			.map_err(gpu_error)
	}
}

type Completion = (Promise, Box<dyn FnOnce(bool)>);

/// The single loss observer also wakes outstanding background completions:
/// racing every tile against `device.lost` would retain one promise reaction
/// per tile for the entire life of a healthy device.
#[derive(Default)]
struct Lost {
	gone:    Cell<bool>,
	reason:  RefCell<Option<String>>,
	pending: RefCell<Vec<Completion>>,
}

impl Lost {
	fn notify(&self) {
		self.gone.set(true);
		for (_, done) in self.pending.take() {
			done(false);
		}
	}
}

impl super::Device<WebGpu> {
	/// Captures the queue prefix now, before returning to the browser.
	pub(crate) fn after_background(&self, done: impl FnOnce(bool) + 'static) {
		let raw = &self.0.raw;
		let lost = Rc::clone(&raw.lost);
		let work = if lost.gone.get() {
			None
		} else {
			raw.shared.queue.on_submitted_work_done().ok()
		};
		let Some(work) = work else {
			wasm_bindgen_futures::spawn_local(async move { done(false) });
			return;
		};
		let submitted = JsFuture::from(work.clone());
		lost
			.pending
			.borrow_mut()
			.push((work.clone(), Box::new(done)));
		wasm_bindgen_futures::spawn_local(async move {
			let ok = submitted.await.is_ok();
			let done = {
				let mut pending = lost.pending.borrow_mut();
				pending
					.iter()
					.position(|(promise, _)| Object::is(promise, &work))
					.map(|index| pending.swap_remove(index).1)
			};
			if let Some(done) = done {
				done(ok);
			}
		});
	}
}

/// An open WebGPU device.
pub struct Device {
	shared:     Rc<Shared>,
	caps:       Caps,
	lost:       Rc<Lost>,
	/// Bind group layouts by their entries, so bindings made for a group of
	/// one layout bind to an equal group of any other.
	groups:     RefCell<HashMap<Vec<Entry>, GpuBindGroupLayout>>,
	/// The command buffers of a submission, kept for the next.
	submission: Array,
	/// The `uncapturederror` handler, held for as long as the device is
	/// set to call it.
	_on_error:  Closure<dyn FnMut(GpuUncapturedErrorEvent)>,
}

impl fmt::Debug for Device {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Device")
			.field("device", &self.shared.device)
			.field("caps", &self.caps)
			.field("lost", &self.lost.gone)
			.field("lost_reason", &self.lost.reason)
			.finish()
	}
}

impl Device {
	/// The device over `raw`, raising its errors on `faults`.
	fn new(raw: GpuDevice, faults: Arc<Faults>, timestamps: bool) -> Self {
		let limits = raw.limits();
		let caps = Caps {
			max_texture_size: limit(&limits, "maxTextureDimension2D").unwrap_or(8192.0) as u32,
			max_layers: limit(&limits, "maxTextureArrayLayers").unwrap_or(256.0) as u32,
			// WebGPU guarantees 4 samples, resolved, for every format the
			// renderer draws into (`rgba8unorm`, `bgra8unorm`, depth).
			samples: (1 << 1) | (1 << 4),
			depth_samples: (1 << 1) | (1 << 4),
			// WebGPU has no memoryless attachments.
			transient_free: false,
			max_anisotropy: map::MAX_ANISOTROPY,
			// The device was asked for all its adapter offers.
			fragment_storage: fewest(&limits, FRAGMENT_STORAGE_LIMITS) as u32,
			timestamps,
			parallel_pipelines: false,
			parallel_recording: true,
		};
		let errors = Arc::clone(&faults);
		let on_error = Closure::<dyn FnMut(GpuUncapturedErrorEvent)>::new(
			move |event: GpuUncapturedErrorEvent| {
				let error = event.error();
				let text = error.message();
				errors.raise(if error.is_instance_of::<GpuOutOfMemoryError>() {
					Error::OutOfMemory(text)
				} else {
					Error::Gpu(text)
				});
			},
		);
		raw.set_onuncapturederror(on_error.as_ref());
		let lost = Rc::new(Lost::default());
		let lost_promise = raw.lost();
		let lost_state = Rc::clone(&lost);
		let lost_faults = Arc::clone(&faults);
		wasm_bindgen_futures::spawn_local(async move {
			let Ok(info) = JsFuture::from(lost_promise).await else {
				lost_state.notify();
				return;
			};
			let info: sys::GpuDeviceLostInfo = info.unchecked_into();
			let reason = info.reason();
			// `destroyed`: this device dropped and destroyed itself.
			if reason == "destroyed" {
				lost_state.notify();
				return;
			}
			let why = format!("{reason}: {}", info.message());
			lost_faults.raise(Error::Gpu(stencil_i18n::tr!("error.device_lost", why = why.clone())));
			*lost_state.reason.borrow_mut() = Some(why);
			lost_state.notify();
		});
		let queue = raw.queue();
		Self {
			shared: Rc::new(Shared {
				device: raw,
				queue,
				faults,
				memory: RefCell::default(),
				words: Words {
					load:    JsValue::from_str("load"),
					clear:   JsValue::from_str("clear"),
					store:   JsValue::from_str("store"),
					discard: JsValue::from_str("discard"),
					uint32:  JsValue::from_str("uint32"),
				},
				forms: commands::Forms::new(),
			}),
			caps,
			lost,
			groups: RefCell::default(),
			submission: Array::new(),
			_on_error: on_error,
		}
	}

	/// The bind group layout of `entries`, made once per distinct list.
	fn group_layout(&self, entries: &[Entry]) -> Result<GpuBindGroupLayout, Error> {
		let known = self.groups.borrow().get(entries).cloned();
		if let Some(layout) = known {
			return Ok(layout);
		}
		let list = Array::new();
		for entry in entries {
			let dict = Dict::new();
			dict.set_binding(entry.binding);
			dict.set_visibility(map::stages(entry.stages));
			let kind = Dict::new();
			match entry.kind {
				EntryKind::Uniform { size, dynamic } => {
					kind.set_type("uniform");
					kind.set_has_dynamic_offset(dynamic);
					// A known minimum spares the browser checking sizes at
					// every draw.
					kind.set_min_binding_size(size as f64);
					dict.set_buffer(&kind);
				},
				EntryKind::Storage => {
					kind.set_type("read-only-storage");
					dict.set_buffer(&kind);
				},
				EntryKind::Texture { array, filterable } => {
					kind.set_sample_type(if filterable {
						"float"
					} else {
						"unfilterable-float"
					});
					kind.set_view_dimension(if array { "2d-array" } else { "2d" });
					dict.set_texture(&kind);
				},
				EntryKind::Sampler => {
					kind.set_type("filtering");
					dict.set_sampler(&kind);
				},
			}
			list.push(&dict);
		}
		let desc = Dict::new();
		desc.set_entries(&list);
		let layout = self
			.shared
			.device
			.create_bind_group_layout(&desc)
			.map_err(gpu_error)?;
		self
			.groups
			.borrow_mut()
			.insert(entries.to_vec(), layout.clone());
		Ok(layout)
	}
}

impl Drop for Device {
	fn drop(&mut self) {
		self.shared.device.set_onuncapturederror(&JsValue::NULL);
		// Frees the device's memory now rather than at the next collection.
		self.shared.device.destroy();
	}
}

impl super::backend::Device<WebGpu> for Device {
	fn caps(&self) -> Caps {
		self.caps
	}

	fn texture(&self, desc: &TextureDesc<'_>) -> Result<Texture, Error> {
		let dict = Dict::new();
		label(&dict, desc.label);
		let size = Dict::new();
		size.set_width(desc.size[0]);
		size.set_height(desc.size[1]);
		size.set_depth_or_array_layers(desc.layers.unwrap_or(1));
		dict.set_extent(&size);
		dict.set_format(map::format(desc.format));
		dict.set_mip_level_count(desc.mips);
		dict.set_sample_count(desc.samples);
		dict.set_usage(map::texture_uses(desc.uses));
		let raw = self
			.shared
			.device
			.create_texture(&dict)
			.map_err(gpu_error)?;
		Texture::new(raw, desc.layers.is_some(), desc.mips > 1, desc.uses).map_err(gpu_error)
	}

	fn sampler(&self, desc: &SamplerDesc<'_>) -> Result<Sampler, Error> {
		let dict = Dict::new();
		label(&dict, desc.label);
		dict.set_address_mode_u(map::address(desc.address[0]));
		dict.set_address_mode_v(map::address(desc.address[1]));
		dict.set_mag_filter(map::filter(desc.filter));
		dict.set_min_filter(map::filter(desc.filter));
		dict.set_mipmap_filter(map::filter(desc.mips));
		dict.set_max_anisotropy(u32::from(map::anisotropy(desc.anisotropy, desc.filter, desc.mips)));
		self
			.shared
			.device
			.create_sampler(&dict)
			.map(Sampler)
			.map_err(gpu_error)
	}

	fn buffer(&self, desc: &BufferDesc<'_>, contents: Option<&[u8]>) -> Result<Buffer, Error> {
		let size = map::aligned(desc.size);
		let buffer = Buffer::new(&self.shared, desc.label, size, map::buffer_uses(desc.uses))?;
		if let Some(contents) = contents {
			let contents = &contents[..contents.len().min(desc.size as usize)];
			if (contents.len() as u64).is_multiple_of(map::WRITE_ALIGN) {
				self.shared.write(&buffer.0.raw, 0, contents)?;
			} else {
				let mut padded = vec![0; map::aligned(contents.len() as u64) as usize];
				padded[..contents.len()].copy_from_slice(contents);
				self.shared.write(&buffer.0.raw, 0, &padded)?;
			}
		}
		Ok(buffer)
	}

	fn stream(&self, label: &str, size: u64, uses: BufferUses) -> Result<Stream, Error> {
		let size = map::aligned(size);
		let buffer = Buffer::new(&self.shared, label, size, map::buffer_uses(uses))?;
		Ok(Stream { shared: Rc::clone(&self.shared), buffer, scratch: vec![0; size as usize] })
	}

	fn shader(&self, label_text: &str, wgsl: &str) -> Result<Shader, Error> {
		let dict = Dict::new();
		label(&dict, label_text);
		dict.set_code(wgsl);
		self
			.shared
			.device
			.create_shader_module(&dict)
			.map(Shader)
			.map_err(gpu_error)
	}

	fn layout(&self, desc: &LayoutDesc<'_>) -> Result<Layout, Error> {
		let groups = desc
			.groups
			.iter()
			.map(|entries| {
				Ok(Group {
					layout:   self.group_layout(entries)?,
					bindings: entries.iter().map(|entry| entry.binding).collect(),
				})
			})
			.collect::<Result<Vec<_>, Error>>()?;
		let list = Array::new();
		for group in &groups {
			list.push(&group.layout);
		}
		let dict = Dict::new();
		label(&dict, desc.label);
		dict.set_bind_group_layouts(&list);
		let raw = self
			.shared
			.device
			.create_pipeline_layout(&dict)
			.map_err(gpu_error)?;
		Ok(Layout(Rc::new(LayoutInner { raw, groups })))
	}

	fn pipeline(&self, desc: &PipelineDesc<'_, WebGpu>) -> Result<Pipeline, Error> {
		let dict = Dict::new();
		label(&dict, desc.label);
		dict.set_layout(&desc.layout.0.raw);

		let vertex = Dict::new();
		vertex.set_module(&desc.shader.0);
		vertex.set_entry_point(desc.vertex);
		let buffers = Array::new();
		for layout in desc.buffers {
			let attributes = Array::new();
			for attribute in layout.attributes {
				let entry = Dict::new();
				entry.set_format(map::vertex_format(attribute.format));
				entry.set_offset(f64::from(attribute.offset));
				entry.set_shader_location(attribute.location);
				attributes.push(&entry);
			}
			let buffer = Dict::new();
			buffer.set_array_stride(f64::from(layout.stride));
			buffer.set_step_mode(map::step(layout.step));
			buffer.set_attributes(&attributes);
			buffers.push(&buffer);
		}
		vertex.set_buffers(&buffers);
		dict.set_vertex(&vertex);

		let primitive = Dict::new();
		primitive.set_topology(map::topology(desc.topology));
		if desc.topology == Topology::TriangleStrip {
			// Indexed strips read 32-bit indices, the only kind there is.
			primitive.set_strip_index_format("uint32");
		}
		primitive.set_cull_mode(map::cull(desc.cull));
		primitive.set_front_face("ccw");
		dict.set_primitive(&primitive);

		if let Some(depth) = desc.depth {
			let state = Dict::new();
			state.set_format(map::format(Format::Depth32F));
			state.set_depth_write_enabled(depth.write);
			state.set_depth_compare(map::compare(depth.compare));
			dict.set_depth_stencil(&state);
		}

		let multisample = Dict::new();
		multisample.set_count(desc.samples);
		multisample.set_alpha_to_coverage_enabled(desc.alpha_to_coverage);
		dict.set_multisample(&multisample);

		let fragment = Dict::new();
		fragment.set_module(&desc.shader.0);
		fragment.set_entry_point(desc.fragment);
		// Constants go to the fragment stage alone: Safari before WebKit
		// 315653@main fails a pipeline given one its stage does not read.
		if !desc.constants.is_empty() {
			let constants = Object::new();
			for (name, value) in desc.constants {
				Reflect::set(&constants, &JsValue::from_str(name), &JsValue::from_f64(*value))
					.map_err(gpu_error)?;
			}
			fragment.set_constants(&constants);
		}
		let target = Dict::new();
		target.set_format(map::format(desc.format));
		if let Some(blend) = desc.blend {
			let component = |factors: [Factor; 2]| {
				let component = Dict::new();
				component.set_src_factor(map::factor(factors[0]));
				component.set_dst_factor(map::factor(factors[1]));
				component.set_operation("add");
				component
			};
			let state = Dict::new();
			state.set_color(&component(blend.color));
			state.set_alpha(&component(blend.alpha));
			target.set_blend(&state);
		}
		target.set_write_mask(0xf);
		let targets = Array::new();
		targets.push(&target);
		fragment.set_targets(&targets);
		dict.set_fragment(&fragment);

		self
			.shared
			.device
			.create_render_pipeline(&dict)
			.map(Pipeline)
			.map_err(gpu_error)
	}

	fn bindings(
		&self,
		layout: &Layout,
		group: u32,
		binds: &[Bind<'_, WebGpu>],
	) -> Result<Bindings, Error> {
		let Some(group) = layout.0.groups.get(group as usize) else {
			return Err(Error::Gpu(stencil_i18n::tr!(
				"error.the_layout_has_no_group",
				group = group.to_string()
			)));
		};
		let entries = Array::new();
		let mut keep = Vec::with_capacity(binds.len());
		// One bind per entry of the group, in the entries' order.
		for (binding, bind) in group.bindings.iter().zip(binds) {
			let entry = Dict::new();
			entry.set_binding(*binding);
			match bind {
				Bind::Buffer { source, offset, size } => {
					let buffer = match source {
						Source::Buffer(buffer) => *buffer,
						Source::Stream(stream) => &stream.buffer,
					};
					let resource = Dict::new();
					resource.set_buffer(&buffer.0.raw);
					resource.set_offset(*offset as f64);
					resource.set_size(*size as f64);
					entry.set_resource(&resource);
					keep.push(Kept::Buffer(buffer.clone()));
				},
				Bind::Texture(texture) => {
					entry.set_resource(&texture.0.view);
					keep.push(Kept::Texture((*texture).clone()));
				},
				Bind::Sampler(sampler) => entry.set_resource(&sampler.0),
			}
			entries.push(&entry);
		}
		let dict = Dict::new();
		dict.set_layout(&group.layout);
		dict.set_entries(&entries);
		let raw = self
			.shared
			.device
			.create_bind_group(&dict)
			.map_err(gpu_error)?;
		Ok(Bindings(Rc::new(BindingsInner { raw, _keep: keep })))
	}

	fn write_texture(
		&self,
		texture: &Texture,
		to: &TextureWrite,
		texels: &[u8],
	) -> Result<(), Error> {
		let destination = Dict::new();
		destination.set_texture(&texture.0.raw);
		destination.set_mip_level(to.mip);
		let origin = Dict::new();
		origin.set_x(to.at[0]);
		origin.set_y(to.at[1]);
		origin.set_z(to.layer);
		destination.set_origin(&origin);
		let layout = Dict::new();
		layout.set_offset(texels.as_ptr() as usize as f64);
		layout.set_bytes_per_row(to.stride);
		layout.set_rows_per_image(to.size[1]);
		let size = Dict::new();
		size.set_width(to.size[0]);
		size.set_height(to.size[1]);
		size.set_depth_or_array_layers(1);
		self
			.shared
			.bytes(|memory| {
				self
					.shared
					.queue
					.write_texture(&destination, memory, &layout, &size)
			})
			.map_err(gpu_error)
	}

	fn write_buffer(&self, buffer: &Buffer, offset: u64, bytes: &[u8]) -> Result<(), Error> {
		self.shared.write(&buffer.0.raw, offset, bytes)
	}

	fn commands(&self) -> Result<Commands, Error> {
		Commands::new(&self.shared)
	}

	fn submit(
		&self,
		commands: impl IntoIterator<Item = Commands>,
		present: Option<Drawable>,
	) -> Result<(), Error> {
		let result = commands::submit(&self.shared, &self.submission, commands);
		// The canvas shows what was rendered into its texture once the page
		// yields: presenting needs no call.
		drop(present);
		result
	}

	fn stopwatch(&self, laps: u32) -> Option<Stopwatch> {
		if !self.caps.timestamps || laps == 0 {
			return None;
		}
		match Stopwatch::new(&self.shared, laps) {
			Ok(watch) => Some(watch),
			Err(error) => {
				self.shared.faults.raise(error);
				None
			},
		}
	}

	fn lost(&self) -> bool {
		self.lost.gone.get()
	}

	fn lost_reason(&self) -> Option<String> {
		self.lost.reason.borrow().clone()
	}

	unsafe fn surface(&self, target: SurfaceTarget) -> Result<Surface, Error> {
		let SurfaceTarget::Canvas(canvas) = target;
		Surface::new(&self.shared, canvas)
	}
}

/// A texture and its views. Cloning shares it; the last clone destroys it.
#[derive(Clone, Debug)]
pub struct Texture(Rc<TextureInner>);

#[derive(Debug)]
struct TextureInner {
	raw:    GpuTexture,
	/// All of it, as an array when it is one: what bindings sample.
	view:   GpuTextureView,
	/// Mip 0 of layer 0, as a plain 2D view: what passes render into.
	target: GpuTextureView,
	/// Made here, so destroyed here; a canvas's texture is the canvas's.
	owned:  bool,
}

impl Texture {
	/// The texture over `raw`, with its views; `raw` is destroyed when they
	/// cannot be made.
	fn new(raw: GpuTexture, array: bool, mipped: bool, uses: Uses) -> Result<Self, JsValue> {
		let view = if array {
			let desc = Dict::new();
			desc.set_dimension("2d-array");
			raw.create_view_with(&desc)
		} else {
			raw.create_view()
		};
		let view = view.inspect_err(|_| raw.destroy())?;
		let renders = uses.contains(Uses::TARGET) || uses.contains(Uses::TRANSIENT);
		// An attachment is one mip of one layer.
		let target = if renders && (array || mipped) {
			let desc = Dict::new();
			desc.set_dimension("2d");
			desc.set_base_mip_level(0);
			desc.set_mip_level_count(1);
			desc.set_base_array_layer(0);
			desc.set_array_layer_count(1);
			raw.create_view_with(&desc).inspect_err(|_| raw.destroy())?
		} else {
			view.clone()
		};
		Ok(Self(Rc::new(TextureInner { raw, view, target, owned: true })))
	}

	/// A canvas's current texture, which the canvas keeps.
	fn borrowed(raw: GpuTexture) -> Result<Self, JsValue> {
		let view = raw.create_view()?;
		Ok(Self(Rc::new(TextureInner { raw, target: view.clone(), view, owned: false })))
	}
}

impl Drop for TextureInner {
	fn drop(&mut self) {
		if self.owned {
			// Submitted work still reading it runs first.
			self.raw.destroy();
		}
	}
}

/// A sampler.
#[derive(Clone, Debug)]
pub struct Sampler(GpuSampler);

/// A buffer. Cloning shares it; the last clone destroys it.
#[derive(Clone, Debug)]
pub struct Buffer(Rc<BufferInner>);

#[derive(Debug)]
struct BufferInner {
	raw: GpuBuffer,
}

impl Buffer {
	/// A buffer of `size` bytes (a multiple of 4) used as `usage`.
	fn new(shared: &Shared, label_text: &str, size: u64, usage: u32) -> Result<Self, Error> {
		let dict = Dict::new();
		label(&dict, label_text);
		dict.set_size(size as f64);
		dict.set_usage(usage);
		let raw = shared.device.create_buffer(&dict).map_err(gpu_error)?;
		Ok(Self(Rc::new(BufferInner { raw })))
	}
}

impl Drop for BufferInner {
	fn drop(&mut self) {
		// Submitted work still reading it runs first.
		self.raw.destroy();
	}
}

/// A buffer rewritten whole every frame through `queue.writeBuffer`, from a
/// scratch copy in wasm memory the fill writes once.
#[derive(Debug)]
pub struct Stream {
	shared:  Rc<Shared>,
	buffer:  Buffer,
	/// What the fill writes; its length is the buffer's.
	scratch: Vec<u8>,
}

impl super::backend::Stream for Stream {
	fn write(&mut self, len: u64, fill: impl FnOnce(&mut [u8])) -> Result<(), Error> {
		let len = (len as usize).min(self.scratch.len());
		fill(&mut self.scratch[..len]);
		// The queue takes whole words; the bytes past `len` are undefined.
		let words = (map::aligned(len as u64) as usize).min(self.scratch.len());
		if words == 0 {
			return Ok(());
		}
		self
			.shared
			.write(&self.buffer.0.raw, 0, &self.scratch[..words])
	}
}

/// A WGSL module.
#[derive(Clone, Debug)]
pub struct Shader(GpuShaderModule);

/// A pipeline layout and the interned layouts of its groups.
#[derive(Clone, Debug)]
pub struct Layout(Rc<LayoutInner>);

#[derive(Debug)]
struct LayoutInner {
	raw:    GpuPipelineLayout,
	groups: Vec<Group>,
}

/// One group of a layout.
#[derive(Debug)]
struct Group {
	/// Its interned bind group layout.
	layout:   GpuBindGroupLayout,
	/// The binding number of each entry, in the entries' order.
	bindings: Vec<u32>,
}

/// A render pipeline.
#[derive(Clone, Debug)]
pub struct Pipeline(GpuRenderPipeline);

/// A bind group, keeping the textures and buffers it binds from being
/// destroyed.
#[derive(Clone, Debug)]
pub struct Bindings(Rc<BindingsInner>);

#[derive(Debug)]
struct BindingsInner {
	raw:   GpuBindGroup,
	_keep: Vec<Kept>,
}

/// A resource a recorder or bindings keep alive: dropping its last handle
/// destroys it, which must wait for the work naming it to be submitted.
#[derive(Clone, Debug)]
#[expect(dead_code, reason = "held only to be dropped once the work naming it is submitted")]
enum Kept {
	Texture(Texture),
	Buffer(Buffer),
	Bindings(Bindings),
}
