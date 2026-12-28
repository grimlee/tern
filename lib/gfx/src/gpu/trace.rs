//! A backend that draws nothing and remembers what it was asked, for the
//! tests of what the front lets through: [`Trace`] records the calls that
//! reach a backend ([`Call`]) and fails a creation on request
//! ([`Trace::fail_next`]).

use std::{ops::Range, sync::Arc};

use parking_lot::Mutex;
use stencil_math::Rect;

#[cfg(test)]
use super::{Adapter as FrontAdapter, Device as FrontDevice};
use super::{
	backend::{Adapter, Backend, Commands, Device, Drawable, Stopwatch, Stream, Surface, Wait},
	faults::Faults,
	types::{
		Acquired, AdapterInfo, AdapterKind, Api, Bind, BufferDesc, BufferUses, Caps, Error, Handles,
		InstanceDesc, Lap, LayoutDesc, PassDesc, PipelineDesc, SamplerDesc, SurfaceCaps,
		SurfaceConfig, SurfaceTarget, TextureCopy, TextureDesc, TextureWrite,
	},
};

/// The recording backend.
#[derive(Clone, Copy, Debug)]
pub struct Trace;

/// A call that reached the backend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call {
	BeginPass,
	EndPass,
	Scissor([u32; 4]),
	Pipeline,
	/// The group bound.
	Bind(u32),
	/// The instances drawn.
	Draw(Range<u32>),
	Copy,
	/// How many recorders were submitted.
	Submit(usize),
}

/// Any resource: it holds nothing.
#[derive(Clone, Copy, Debug)]
pub struct Handle;

/// The calls so far, shared by a device and its recorders.
type Log = Arc<Mutex<Vec<Call>>>;

/// A device that makes [`Handle`]s.
#[derive(Debug, Default)]
pub struct TraceDevice {
	log:  Log,
	/// The error of the next creation.
	fail: Mutex<Option<Error>>,
}

impl TraceDevice {
	/// The calls that reached the device and its recorders, in order.
	#[cfg(test)]
	pub fn calls(&self) -> Vec<Call> {
		self.log.lock().clone()
	}

	/// A handle, unless the next creation is to fail.
	fn make(&self) -> Result<Handle, Error> {
		self.fail.lock().take().map_or(Ok(Handle), Err)
	}
}

#[cfg(test)]
impl Trace {
	/// A device of the one adapter.
	pub fn open() -> FrontDevice<Self> {
		pollster::block_on(async {
			let adapters = FrontAdapter::<Self>::list(InstanceDesc::default()).await;
			adapters[0].open().await.expect("the trace device opens")
		})
	}

	/// Makes `device`'s next creation fail with `error`.
	pub fn fail_next(device: &FrontDevice<Self>, error: Error) {
		*device.0.raw.fail.lock() = Some(error);
	}

	/// The calls that reached `device` and its recorders, in order.
	pub fn calls(device: &FrontDevice<Self>) -> Vec<Call> {
		device.0.raw.calls()
	}
}

impl Handles for Trace {
	type Buffer = Handle;
	type Layout = Handle;
	type Sampler = Handle;
	type Shader = Handle;
	type Stopwatch = Handle;
	type Stream = Handle;
	type Texture = Handle;
}

impl Backend for Trace {
	type Adapter = TraceAdapter;
	type Bindings = Handle;
	type Commands = TraceCommands;
	type Device = TraceDevice;
	type Drawable = Handle;
	type Pipeline = Handle;
	type Surface = Handle;

	fn adapters(_: InstanceDesc) -> Wait<'static, Vec<TraceAdapter>> {
		Box::pin(async {
			vec![TraceAdapter(AdapterInfo {
				name:        "trace".to_owned(),
				vendor:      0,
				device_id:   None,
				pci_address: None,
				kind:        AdapterKind::Other,
				api:         Api::Vulkan,
				driver:      String::new(),
				low_power:   false,
				headless:    true,
			})]
		})
	}
}

/// The one adapter.
#[derive(Debug)]
pub struct TraceAdapter(AdapterInfo);

impl Adapter<Trace> for TraceAdapter {
	fn info(&self) -> &AdapterInfo {
		&self.0
	}

	fn open(&self, _: Arc<Faults>) -> Wait<'_, Result<TraceDevice, Error>> {
		Box::pin(async { Ok(TraceDevice::default()) })
	}
}

impl Device<Trace> for TraceDevice {
	fn caps(&self) -> Caps {
		Caps {
			max_texture_size:   4096,
			max_layers:         256,
			samples:            (1 << 1) | (1 << 4),
			depth_samples:      (1 << 1) | (1 << 4),
			transient_free:     false,
			max_anisotropy:     16,
			fragment_storage:   8,
			timestamps:         false,
			parallel_pipelines: true,
			parallel_recording: true,
		}
	}

	fn texture(&self, _: &TextureDesc<'_>) -> Result<Handle, Error> {
		self.make()
	}

	fn sampler(&self, _: &SamplerDesc<'_>) -> Result<Handle, Error> {
		self.make()
	}

	fn buffer(&self, _: &BufferDesc<'_>, _: Option<&[u8]>) -> Result<Handle, Error> {
		self.make()
	}

	fn stream(&self, _: &str, _: u64, _: BufferUses) -> Result<Handle, Error> {
		self.make()
	}

	fn shader(&self, _: &str, _: &str) -> Result<Handle, Error> {
		self.make()
	}

	fn layout(&self, _: &LayoutDesc<'_>) -> Result<Handle, Error> {
		self.make()
	}

	fn pipeline(&self, _: &PipelineDesc<'_, Trace>) -> Result<Handle, Error> {
		self.make()
	}

	fn bindings(&self, _: &Handle, _: u32, _: &[Bind<'_, Trace>]) -> Result<Handle, Error> {
		self.make()
	}

	fn write_texture(&self, _: &Handle, _: &TextureWrite, _: &[u8]) -> Result<(), Error> {
		Ok(())
	}

	fn write_buffer(&self, _: &Handle, _: u64, _: &[u8]) -> Result<(), Error> {
		Ok(())
	}

	fn commands(&self) -> Result<TraceCommands, Error> {
		Ok(TraceCommands(Arc::clone(&self.log)))
	}

	fn submit(
		&self,
		commands: impl IntoIterator<Item = TraceCommands>,
		_: Option<Handle>,
	) -> Result<(), Error> {
		let count = commands.into_iter().count();
		self.log.lock().push(Call::Submit(count));
		Ok(())
	}

	#[cfg(native)]
	fn read_texture(&self, _: &Handle, rect: [u32; 4]) -> Result<Vec<u8>, Error> {
		Ok(vec![0; rect[2] as usize * rect[3] as usize * 4])
	}

	fn stopwatch(&self, _: u32) -> Option<Handle> {
		None
	}

	#[cfg(native)]
	fn wait(&self) {}

	fn lost(&self) -> bool {
		false
	}

	unsafe fn surface(&self, _: SurfaceTarget) -> Result<Handle, Error> {
		Err(Error::CreateSurface(
			stencil_i18n::tr!("error.the_trace_backend_presents_nowhere").into_owned(),
		))
	}
}

/// A recorder that logs as it records.
#[derive(Debug)]
pub struct TraceCommands(Log);

impl Commands<Trace> for TraceCommands {
	fn begin_pass(&mut self, _: &PassDesc<'_, Trace>) {
		self.0.lock().push(Call::BeginPass);
	}

	fn end_pass(&mut self) {
		self.0.lock().push(Call::EndPass);
	}

	fn viewport(&mut self, _: Rect) {}

	fn scissor(&mut self, rect: [u32; 4]) {
		self.0.lock().push(Call::Scissor(rect));
	}

	fn pipeline(&mut self, _: &Handle) {
		self.0.lock().push(Call::Pipeline);
	}

	fn bind(&mut self, group: u32, _: &Handle, _: &[u32]) {
		self.0.lock().push(Call::Bind(group));
	}

	fn vertices(&mut self, _: u32, _: &Handle, _: u64) {}

	fn indices(&mut self, _: &Handle, _: u64) {}

	fn draw(&mut self, _: Range<u32>, instances: Range<u32>) {
		self.0.lock().push(Call::Draw(instances));
	}

	fn draw_indexed(&mut self, _: Range<u32>, _: i32, instances: Range<u32>) {
		self.0.lock().push(Call::Draw(instances));
	}

	fn copy(&mut self, _: &TextureCopy<'_, Trace>) {
		self.0.lock().push(Call::Copy);
	}
}

impl Stream for Handle {
	fn write(&mut self, len: u64, fill: impl FnOnce(&mut [u8])) -> Result<(), Error> {
		fill(&mut vec![0; len as usize]);
		Ok(())
	}
}

impl Stopwatch for Handle {
	fn lap(&self, _: u32) -> Lap {
		Lap::Lost
	}
}

impl Surface<Trace> for Handle {
	fn caps(&self) -> SurfaceCaps {
		SurfaceCaps { formats: Vec::new(), pacings: Vec::new(), translucent: false }
	}

	fn configure(&mut self, _: &SurfaceConfig) -> Result<(), Error> {
		Err(Error::Gpu(stencil_i18n::tr!("error.the_trace_backend_presents_nowhere").into_owned()))
	}

	fn acquire(&mut self) -> Acquired<Self> {
		Acquired::Lost
	}
}

impl Drawable<Trace> for Handle {
	fn texture(&self) -> Self {
		Self
	}
}
