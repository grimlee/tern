//! The DXGI adapters that run the renderer ([`Adapter`]) and opening a
//! device on one.

use std::{ffi::c_void, sync::Arc};

use windows::{
	Win32::{
		Foundation::{E_INVALIDARG, HMODULE},
		Graphics::{
			Direct3D::{
				D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_UNKNOWN, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL,
				D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
			},
			Direct3D11::{
				D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_DEBUG,
				D3D11_CREATE_DEVICE_DISABLE_GPU_TIMEOUT, D3D11_CREATE_DEVICE_FLAG,
				D3D11_FEATURE_D3D11_OPTIONS, D3D11_FEATURE_D3D11_OPTIONS2,
				D3D11_FEATURE_DATA_D3D11_OPTIONS, D3D11_FEATURE_DATA_D3D11_OPTIONS2,
				D3D11_FORMAT_SUPPORT_MULTISAMPLE_RENDERTARGET,
				D3D11_FORMAT_SUPPORT_MULTISAMPLE_RESOLVE, D3D11_SDK_VERSION, D3D11CreateDevice,
				ID3D11Device, ID3D11Device1, ID3D11DeviceContext, ID3D11DeviceContext1,
				ID3D11InfoQueue,
			},
			Dxgi::{
				Common::{
					DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_D32_FLOAT,
					DXGI_FORMAT_R8G8B8A8_UNORM,
				},
				CreateDXGIFactory2, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_CREATE_FACTORY_DEBUG,
				DXGI_CREATE_FACTORY_FLAGS, DXGI_FEATURE_PRESENT_ALLOW_TEARING,
				DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IDXGIAdapter, IDXGIAdapter1, IDXGIDevice,
				IDXGIFactory1, IDXGIFactory2, IDXGIFactory5, IDXGIFactory6,
			},
		},
	},
	core::{BOOL, Interface},
};

use super::{
	Direct3D11,
	context::Immediate,
	device::{Device, Features, Shared},
	hlsl::{Class, REGISTERS},
	stream,
};
use crate::{
	D3d11Output, d3d11_output_owners,
	gpu::{
		backend::{self, Wait},
		faults::Faults,
		types::{AdapterInfo, AdapterKind, Api, Caps, Error},
	},
};

/// Microsoft's PCI vendor id.
const MICROSOFT: u32 = 0x1414;

/// The Microsoft Basic Render Driver's device id. The software flag
/// distinguishes WARP from the device Windows exposes for display.
const WARP: u32 = 0x008c;

/// PCI vendor ids of virtual machines' display adapters: `VMware`,
/// Parallels, `VirtualBox`, `virtio` (QEMU) and Red Hat's QXL.
const VIRTUAL: [u32; 5] = [0x15ad, 0x1ab8, 0x80ee, 0x1af4, 0x1b36];

/// The feature levels asked for, best first: `11_0` is the least the renderer
/// runs on (storage arrays in vertex shaders).
const LEVELS: [D3D_FEATURE_LEVEL; 2] = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];

/// A DXGI adapter that runs the renderer.
#[derive(Clone, Debug)]
pub struct Adapter {
	raw:      IDXGIAdapter1,
	info:     AdapterInfo,
	/// Software adapters go without the GPU timeout.
	software: bool,
	/// The Microsoft WARP software adapter, not another CPU renderer.
	warp:     bool,
	/// The debug layer is wanted.
	validate: bool,
}

/// A device on `adapter` (or of `driver`, without one), with its immediate
/// context, at feature level `11_0` or above. The levels are asked again
/// without `11_1` where the runtime does not know it.
fn create(
	adapter: Option<&IDXGIAdapter>,
	driver: D3D_DRIVER_TYPE,
	flags: D3D11_CREATE_DEVICE_FLAG,
) -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
	let mut result = Err(windows::core::Error::from_hresult(E_INVALIDARG));
	for levels in [&LEVELS[..], &LEVELS[1..]] {
		let (mut device, mut context, mut level) = (None, None, D3D_FEATURE_LEVEL::default());
		// SAFETY: valid out slots; no software rasterizer module.
		let created = unsafe {
			D3D11CreateDevice(
				adapter,
				driver,
				HMODULE(std::ptr::null_mut()),
				flags,
				Some(levels),
				D3D11_SDK_VERSION,
				Some(&mut device),
				Some(&mut level),
				Some(&mut context),
			)
		};
		result = created.and_then(|()| match (device, context) {
			(Some(device), Some(context)) if level.0 >= D3D_FEATURE_LEVEL_11_0.0 => {
				Ok((device, context))
			},
			_ => Err(windows::core::Error::from_hresult(E_INVALIDARG)),
		});
		if !matches!(&result, Err(error) if error.code() == E_INVALIDARG) {
			break;
		}
	}
	result
}

/// A DXGI factory, the debug one where validation is wanted and installed.
fn factory(validate: bool) -> windows::core::Result<IDXGIFactory1> {
	if validate {
		// SAFETY: plain factory creation.
		match unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_DEBUG) } {
			Ok(factory) => return Ok(factory),
			Err(error) => tracing::warn!(%error, "no DXGI debug layer (Graphics Tools)"),
		}
	}
	// SAFETY: plain factory creation.
	unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)) }
}

/// Every adapter of `factory`, in the system's high-performance order where
/// the factory has one.
fn enumerate(factory: &IDXGIFactory1) -> Vec<IDXGIAdapter1> {
	let mut adapters = Vec::new();
	let by_preference = factory.cast::<IDXGIFactory6>().ok();
	for index in 0.. {
		// SAFETY: enumeration ends with an error (`DXGI_ERROR_NOT_FOUND`).
		let adapter = unsafe {
			match &by_preference {
				Some(factory) => factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(
					index,
					DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
				),
				None => factory.EnumAdapters1(index),
			}
		};
		match adapter {
			Ok(adapter) => adapters.push(adapter),
			Err(_) => break,
		}
	}
	adapters
}

/// The driver version DXGI reports for `adapter`, as `a.b.c.d`.
fn driver_version(adapter: &IDXGIAdapter1) -> String {
	// SAFETY: asks for the version of the driver behind `IDXGIDevice`.
	unsafe { adapter.CheckInterfaceSupport(&IDXGIDevice::IID) }.map_or_else(
		|_| String::new(),
		|version| {
			let version = version as u64;
			format!(
				"{}.{}.{}.{}",
				version >> 48,
				(version >> 32) & 0xffff,
				(version >> 16) & 0xffff,
				version & 0xffff
			)
		},
	)
}

/// Whether `device` shares the CPU's memory
/// (`D3D11_FEATURE_D3D11_OPTIONS2`, Windows 10).
fn unified_memory(device: &ID3D11Device) -> bool {
	let mut options = D3D11_FEATURE_DATA_D3D11_OPTIONS2::default();
	// SAFETY: the feature's struct, of its size.
	unsafe {
		device.CheckFeatureSupport(
			D3D11_FEATURE_D3D11_OPTIONS2,
			(&raw mut options).cast::<c_void>(),
			size_of::<D3D11_FEATURE_DATA_D3D11_OPTIONS2>() as u32,
		)
	}
	.is_ok_and(|()| options.UnifiedMemoryArchitecture.as_bool())
}

/// `adapter`, if it runs the renderer, with whether it drives no display.
fn probe(raw: IDXGIAdapter1, validate: bool, headless: bool) -> Option<Adapter> {
	// SAFETY: a plain description query.
	let desc = unsafe { raw.GetDesc1() }.ok()?;
	let name_len = desc
		.Description
		.iter()
		.position(|&c| c == 0)
		.unwrap_or(desc.Description.len());
	let name = String::from_utf16_lossy(&desc.Description[..name_len]);
	let software = (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0;
	let warp = software && desc.VendorId == MICROSOFT && desc.DeviceId == WARP;
	// Without a GPU Windows lists WARP twice, once as hardware: keep the
	// one that says it is software.
	if desc.VendorId == MICROSOFT && !software && name.contains("Microsoft Basic Render Driver") {
		return None;
	}
	let (device, _) =
		match create(Some(&raw.cast().ok()?), D3D_DRIVER_TYPE_UNKNOWN, D3D11_CREATE_DEVICE_FLAG(0)) {
			Ok(created) => created,
			Err(error) => {
				tracing::debug!(adapter = %name, %error, "no Direct3D 11 feature level 11_0");
				return None;
			},
		};
	let kind = if software {
		AdapterKind::Cpu
	} else if VIRTUAL.contains(&desc.VendorId) {
		AdapterKind::Virtual
	} else if unified_memory(&device) {
		AdapterKind::Integrated
	} else {
		AdapterKind::Discrete
	};
	let info = AdapterInfo {
		name,
		vendor: desc.VendorId,
		device_id: Some(desc.DeviceId),
		pci_address: None,
		kind,
		api: Api::Direct3D11,
		driver: driver_version(&raw),
		low_power: false,
		headless,
	};
	Some(Adapter { raw, info, software, warp, validate })
}

/// WARP's adapter, for systems that list none.
fn warp() -> Option<IDXGIAdapter1> {
	let (device, _) = create(None, D3D_DRIVER_TYPE_WARP, D3D11_CREATE_DEVICE_FLAG(0)).ok()?;
	let device = device.cast::<IDXGIDevice>().ok()?;
	// SAFETY: the adapter WARP's device runs on.
	unsafe { device.GetAdapter() }.ok()?.cast().ok()
}

/// The adapters that run the renderer, the system's high-performance
/// preference first, WARP last; integrated GPUs beside a discrete one are
/// low-power.
pub(super) fn adapters(validate: bool) -> Vec<Adapter> {
	let factory = match factory(validate) {
		Ok(factory) => factory,
		Err(error) => {
			tracing::warn!(%error, "no DXGI factory");
			return Vec::new();
		},
	};
	let owners = output_owner_luids(&factory);
	let mut adapters: Vec<Adapter> = enumerate(&factory)
		.into_iter()
		.filter_map(|raw| {
			let headless = adapter_luid(&raw).is_none_or(|luid| !owners.contains(&luid));
			probe(raw, validate, headless)
		})
		.collect();
	if !adapters.iter().any(|adapter| adapter.software)
		&& let Some(adapter) = warp().and_then(|raw| probe(raw, validate, true))
	{
		adapters.push(adapter);
	}
	let discrete = adapters
		.iter()
		.any(|adapter| adapter.info.kind == AdapterKind::Discrete);
	for adapter in &mut adapters {
		adapter.info.low_power = discrete && adapter.info.kind == AdapterKind::Integrated;
	}
	adapters
}

/// The output device name of a DXGI output description.
fn output_name(name: &[u16]) -> String {
	let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
	String::from_utf16_lossy(&name[..len])
}

/// The LUID of a DXGI adapter, for matching its output ownership.
fn adapter_luid(adapter: &IDXGIAdapter1) -> Option<(u32, i32)> {
	// SAFETY: a plain description query.
	let desc = unsafe { adapter.GetDesc1() }.ok()?;
	Some((desc.AdapterLuid.LowPart, desc.AdapterLuid.HighPart))
}

/// The `(vendor, device)` models of DXGI adapters that own an attached display,
/// for adapters listed through another API.
pub fn display_owner_models() -> Vec<(u32, u32)> {
	let Ok(factory) = factory(false) else {
		return Vec::new();
	};
	let owners = output_owner_luids(&factory);
	let mut models = Vec::new();
	for index in 0.. {
		// SAFETY: enumeration ends with an error.
		let Ok(adapter) = (unsafe { factory.EnumAdapters1(index) }) else {
			break;
		};
		let Some(luid) = adapter_luid(&adapter) else {
			continue;
		};
		if !owners.contains(&luid) {
			continue;
		}
		// SAFETY: a plain description query.
		let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
			continue;
		};
		let model = (desc.VendorId, desc.DeviceId);
		if !models.contains(&model) {
			models.push(model);
		}
	}
	models
}

/// The LUIDs of adapters that own an attached display, in DXGI's default
/// adapter order: the first adapter listing an output scans it out.
fn output_owner_luids(factory: &IDXGIFactory1) -> Vec<(u32, i32)> {
	let mut adapters = Vec::new();
	let mut luids = Vec::new();
	for index in 0.. {
		// SAFETY: enumeration ends with an error.
		let Ok(adapter) = (unsafe { factory.EnumAdapters1(index) }) else {
			break;
		};
		let mut outputs = Vec::new();
		for output_index in 0.. {
			// SAFETY: plain COM call on a live adapter.
			let Ok(output) = (unsafe { adapter.EnumOutputs(output_index) }) else {
				break;
			};
			// SAFETY: plain COM call on a live output.
			let Ok(desc) = (unsafe { output.GetDesc() }) else {
				continue;
			};
			outputs.push(D3d11Output {
				name:     output_name(&desc.DeviceName),
				attached: desc.AttachedToDesktop.as_bool(),
			});
		}
		adapters.push(outputs);
		luids.push(adapter_luid(&adapter));
	}
	let owners = d3d11_output_owners(&adapters);
	luids
		.into_iter()
		.zip(owners)
		.filter_map(|(luid, owns)| if owns { luid } else { None })
		.collect()
}

/// The sample counts above 1 `format` renders with: bit `n` for `n`
/// samples, bit 1 always. For a color format (`resolves`), only where it
/// also renders multisampled and resolves (`ResolveSubresource`, into any
/// texture of the format: a flip-model back buffer is one).
fn sample_counts(device: &ID3D11Device, format: DXGI_FORMAT, resolves: bool) -> u32 {
	let needed = if resolves {
		(D3D11_FORMAT_SUPPORT_MULTISAMPLE_RENDERTARGET.0 | D3D11_FORMAT_SUPPORT_MULTISAMPLE_RESOLVE.0)
			as u32
	} else {
		0
	};
	// SAFETY: a plain format query.
	let support = unsafe { device.CheckFormatSupport(format) }.unwrap_or(0);
	if support & needed != needed {
		return 1 << 1;
	}
	let mut counts = 1 << 1;
	for samples in [2, 4, 8] {
		// SAFETY: a plain format query.
		if unsafe { device.CheckMultisampleQualityLevels(format, samples) }
			.is_ok_and(|levels| levels > 0)
		{
			counts |= 1 << samples;
		}
	}
	counts
}

/// Whether the driver supports constant-buffer windows and partial updates,
/// respectively, from one feature query.
fn constant_buffers(device: &ID3D11Device) -> (bool, bool) {
	let mut options = D3D11_FEATURE_DATA_D3D11_OPTIONS::default();
	// SAFETY: the feature's struct, of its size.
	let result = unsafe {
		device.CheckFeatureSupport(
			D3D11_FEATURE_D3D11_OPTIONS,
			(&raw mut options).cast::<c_void>(),
			size_of::<D3D11_FEATURE_DATA_D3D11_OPTIONS>() as u32,
		)
	};
	if result.is_err() {
		return (false, false);
	}
	(options.ConstantBufferOffsetting.as_bool(), options.ConstantBufferPartialUpdate.as_bool())
}

/// Whether presents through `factory` may tear.
fn tearing(factory: &IDXGIFactory2) -> bool {
	let Ok(factory) = factory.cast::<IDXGIFactory5>() else {
		return false;
	};
	let mut allowed = BOOL::default();
	// SAFETY: the feature's `BOOL`, of its size.
	unsafe {
		factory.CheckFeatureSupport(
			DXGI_FEATURE_PRESENT_ALLOW_TEARING,
			(&raw mut allowed).cast::<c_void>(),
			size_of::<BOOL>() as u32,
		)
	}
	.is_ok_and(|()| allowed.as_bool())
}

impl Adapter {
	/// A device on the adapter: with the debug layer when validation is
	/// wanted (and installed), without the GPU timeout on WARP (whose
	/// frames on a slow virtual machine outlasted it, removing the device),
	/// each dropped again where the system refuses it.
	fn device(&self) -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
		let adapter: IDXGIAdapter = self.raw.cast()?;
		let base = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
		let debug = if self.validate {
			D3D11_CREATE_DEVICE_DEBUG
		} else {
			D3D11_CREATE_DEVICE_FLAG(0)
		};
		let untimed = if self.software {
			D3D11_CREATE_DEVICE_DISABLE_GPU_TIMEOUT
		} else {
			D3D11_CREATE_DEVICE_FLAG(0)
		};
		let mut last = None;
		for flags in [base | debug | untimed, base | untimed, base] {
			match create(Some(&adapter), D3D_DRIVER_TYPE_UNKNOWN, flags) {
				Ok(created) => return Ok(created),
				Err(error) => last = Some(error),
			}
		}
		Err(last.unwrap_or_else(|| windows::core::Error::from_hresult(E_INVALIDARG)))
	}

	/// The device, opened.
	fn open_device(&self, faults: Arc<Faults>) -> Result<Device, Error> {
		let fail = |what: &str, error: windows::core::Error| {
			Error::Device(format!("{}: {what}: {error}", self.info.name))
		};
		let (device, context) = self.device().map_err(|e| fail("D3D11CreateDevice", e))?;
		let device1 = device
			.cast::<ID3D11Device1>()
			.map_err(|e| fail("ID3D11Device1", e))?;
		let context = context
			.cast::<ID3D11DeviceContext1>()
			.map_err(|e| fail("ID3D11DeviceContext1", e))?;
		// SAFETY: the parent of an adapter is the factory that listed it.
		let factory =
			unsafe { self.raw.GetParent::<IDXGIFactory2>() }.map_err(|e| fail("IDXGIFactory2", e))?;
		let caps = Caps {
			max_texture_size:   16384,
			max_layers:         2048,
			// Counts both color formats render, resolve and present with.
			samples:            sample_counts(&device, DXGI_FORMAT_R8G8B8A8_UNORM, true)
				& sample_counts(&device, DXGI_FORMAT_B8G8R8A8_UNORM, true),
			depth_samples:      sample_counts(&device, DXGI_FORMAT_D32_FLOAT, false),
			// Direct3D 11 allocates every texture, transient or not.
			transient_free:     false,
			max_anisotropy:     16,
			// Storage arrays are shader resource views, as textures are.
			fragment_storage:   REGISTERS[Class::Resource as usize],
			timestamps:         true,
			parallel_pipelines: true,
			parallel_recording: true,
		};
		let (offsetting, partial_constant_update) = constant_buffers(&device);
		let tearing = tearing(&factory);
		let mapped_storage = self.warp && stream::supports_mapped_storage(&device1, &context);
		let features =
			Features { offsetting, partial_constant_update, tearing, mapped_storage, warp: self.warp };
		let messages = if self.validate {
			device.cast::<ID3D11InfoQueue>().ok()
		} else {
			None
		};
		tracing::info!(
			adapter = %self.info.name,
			offsetting,
			partial_constant_update,
			tearing,
			mapped_storage,
			"Direct3D 11 device"
		);
		let shared = Shared::new(
			device1,
			self.raw.clone(),
			factory,
			Immediate::new(context),
			caps,
			features,
			faults,
			messages,
		);
		Ok(Device(Arc::new(shared)))
	}
}

impl backend::Adapter<Direct3D11> for Adapter {
	fn info(&self) -> &AdapterInfo {
		&self.info
	}

	fn open(&self, faults: Arc<Faults>) -> Wait<'_, Result<Device, Error>> {
		Box::pin(std::future::ready(self.open_device(faults)))
	}
}
