//! Optional NVIDIA device utilization. Match by PCI address so a sleeping
//! card can be skipped before even asking the driver for its handle.
//!
//! Poll only power-neutral queries here. Utilization is expected to let an
//! idle hybrid-laptop card suspend between samples; others, such as
//! `nvmlDeviceGetMemoryInfo`, can keep it awake.

use std::{
	cell::OnceCell,
	ffi::{CString, c_char, c_uint, c_void},
	fs,
	path::{Path, PathBuf},
	ptr,
};

use libloading::Library;

pub(super) struct Nvml {
	cards: Vec<Card>,
	/// Loaded for the first awake card. A failed load is not retried.
	api:   OnceCell<Option<Api>>,
}

struct Card {
	bus:    CString,
	power:  PathBuf,
	device: Option<Device>,
	/// The last logged query failure, so a persistent one logs only once.
	fault:  Option<(&'static str, c_uint)>,
}

impl Card {
	/// Drops the handle so the next tick reacquires it, and logs a new failure.
	fn fail(&mut self, call: &'static str, code: c_uint) {
		self.device = None;
		if self.fault.replace((call, code)) != Some((call, code)) {
			tracing::debug!(card = ?self.bus, call, code, "NVML query failed");
		}
	}
}

impl Nvml {
	/// Finds the cards bound to the PCI driver at `driver` in sysfs. `params`
	/// is the text of the driver's `/proc/driver/nvidia/params`.
	pub(super) fn new(driver: &Path, params: &str) -> Self {
		// Coarse-grained power control: a card stays powered for as long as any
		// process has it open, as NVML would until it shuts down.
		if params
			.lines()
			.any(|line| line == "DynamicPowerManagement: 1")
		{
			return Self { cards: Vec::new(), api: OnceCell::new() };
		}
		let cards = fs::read_dir(driver)
			.into_iter()
			.flatten()
			.flatten()
			.filter_map(|entry| {
				let name = entry.file_name();
				let bus = name.to_str()?;
				if !bus.contains(':') {
					return None;
				}
				Some(Card {
					bus:    CString::new(bus).ok()?,
					power:  entry.path().join("power/runtime_status"),
					device: None,
					fault:  None,
				})
			})
			.collect();
		Self { cards, api: OnceCell::new() }
	}

	pub(super) fn readings(&mut self) -> impl Iterator<Item = Option<f32>> {
		self.cards.iter_mut().map(|card| {
			if let Ok(status) = fs::read_to_string(&card.power)
				&& matches!(status.trim(), "suspended" | "suspending")
			{
				card.device = None;
				return None;
			}
			self.api.get_or_init(Api::load).as_ref()?.busy(card)
		})
	}
}

// nvml.h: nvmlDevice_t is an opaque pointer, nvmlReturn_t is a C enum.
#[derive(Clone, Copy)]
#[repr(transparent)]
struct Device(*mut c_void);

// SAFETY: NVML is thread-safe. Only NVML ever dereferences this handle.
unsafe impl Send for Device {}
// SAFETY: Sharing the handle permits only thread-safe NVML queries.
unsafe impl Sync for Device {}

#[repr(C)]
#[derive(Default)]
struct Utilization {
	gpu:    c_uint,
	memory: c_uint,
}

struct Api {
	handle:      unsafe extern "C" fn(*const c_char, *mut Device) -> c_uint,
	utilization: unsafe extern "C" fn(Device, *mut Utilization) -> c_uint,
	shutdown:    unsafe extern "C" fn() -> c_uint,
	_library:    Library,
}

impl Api {
	fn load() -> Option<Self> {
		Self::open()
			.inspect_err(|error| {
				tracing::debug!(error = %error, "cannot load NVML; no NVIDIA busy figures");
			})
			.ok()?
	}

	/// Resolves and initializes NVML. `None` is a logged `nvmlInit_v2` failure;
	/// library and symbol errors name what is missing.
	fn open() -> Result<Option<Self>, libloading::Error> {
		// SAFETY: Signatures and layouts match nvml.h. Keep the driver loaded
		// through shutdown and resolve every symbol before initializing it.
		unsafe {
			let library = Library::new("libnvidia-ml.so.1")?;
			let init = *library.get::<unsafe extern "C" fn() -> c_uint>(b"nvmlInit_v2")?;
			let handle = *library.get(b"nvmlDeviceGetHandleByPciBusId_v2")?;
			let utilization = *library.get(b"nvmlDeviceGetUtilizationRates")?;
			let shutdown = *library.get(b"nvmlShutdown")?;
			let code = init();
			if code != 0 {
				tracing::debug!(code, "nvmlInit_v2 failed; no NVIDIA busy figures");
				return Ok(None);
			}
			Ok(Some(Self { handle, utilization, shutdown, _library: library }))
		}
	}

	fn busy(&self, card: &mut Card) -> Option<f32> {
		let mut rates = Utilization::default();
		// SAFETY: The bus id is NUL-terminated, both out parameters are
		// writable, and cached handles belong to this initialized driver.
		unsafe {
			let device = if let Some(device) = card.device {
				device
			} else {
				let mut device = Device(ptr::null_mut());
				let code = (self.handle)(card.bus.as_ptr(), &mut device);
				if code != 0 {
					card.fail("nvmlDeviceGetHandleByPciBusId_v2", code);
					return None;
				}
				card.device = Some(device);
				device
			};
			let code = (self.utilization)(device, &mut rates);
			if code != 0 {
				card.fail("nvmlDeviceGetUtilizationRates", code);
				return None;
			}
		}
		card.fault = None;
		(rates.gpu <= 100).then_some(rates.gpu as f32)
	}
}

impl Drop for Api {
	fn drop(&mut self) {
		// SAFETY: Each Api owns one successful init, and the library is still
		// loaded.
		unsafe {
			(self.shutdown)();
		}
	}
}

#[cfg(test)]
mod tests {
	use std::sync::atomic::{AtomicUsize, Ordering};

	use tempfile::TempDir;

	use super::*;

	/// A sysfs driver directory with `cards` (PCI address, runtime status)
	/// beside the driver's own control entries.
	fn driver(cards: &[(&str, &str)]) -> TempDir {
		let dir = tempfile::tempdir().unwrap();
		for file in ["bind", "unbind", "new_id", "remove_id", "uevent"] {
			fs::write(dir.path().join(file), "").unwrap();
		}
		fs::create_dir(dir.path().join("module")).unwrap();
		for (bus, status) in cards {
			fs::create_dir_all(dir.path().join(bus).join("power")).unwrap();
			set_status(&dir, bus, status);
		}
		dir
	}

	fn set_status(dir: &TempDir, bus: &str, status: &str) {
		let path = dir.path().join(bus).join("power/runtime_status");
		fs::write(path, format!("{status}\n")).unwrap();
	}

	#[test]
	fn lists_only_pci_devices() {
		let dir = driver(&[("0000:01:00.0", "active"), ("0000:41:00.0", "suspended")]);
		let nvml = Nvml::new(dir.path(), "DynamicPowerManagement: 3\n");
		let mut buses: Vec<_> = nvml.cards.iter().map(|c| c.bus.to_str().unwrap()).collect();
		buses.sort_unstable();
		assert_eq!(buses, ["0000:01:00.0", "0000:41:00.0"]);
		assert!(Nvml::new(&dir.path().join("absent"), "").cards.is_empty());
	}

	#[test]
	fn coarse_power_control_leaves_cards_alone() {
		let dir = driver(&[("0000:01:00.0", "active")]);
		let params = "EnableMSI: 1\nDynamicPowerManagement: 1\n";
		let mut nvml = Nvml::new(dir.path(), params);
		assert_eq!(nvml.readings().count(), 0);
		assert!(nvml.api.get().is_none());
	}

	#[test]
	fn sleeping_cards_never_load_the_driver() {
		let dir = driver(&[("0000:01:00.0", "suspended"), ("0000:41:00.0", "suspending")]);
		let mut nvml = Nvml::new(dir.path(), "");
		assert_eq!(nvml.readings().collect::<Vec<_>>(), [None, None]);
		assert!(nvml.api.get().is_none());
	}

	#[test]
	fn failure_and_suspend_drop_the_handle() {
		static HANDLES: AtomicUsize = AtomicUsize::new(0);

		/// Numbers each handle it gives out, from 1.
		unsafe extern "C" fn handle(_: *const c_char, device: *mut Device) -> c_uint {
			let number = HANDLES.fetch_add(1, Ordering::Relaxed) + 1;
			// SAFETY: `busy` passes a writable out parameter.
			unsafe { *device = Device(ptr::without_provenance_mut(number)) };
			0
		}
		/// The first handle is lost; later ones report ten times their number.
		unsafe extern "C" fn utilization(device: Device, rates: *mut Utilization) -> c_uint {
			let number = device.0.addr() as c_uint;
			if number == 1 {
				return 15; // NVML_ERROR_GPU_IS_LOST
			}
			// SAFETY: `busy` passes a writable out parameter.
			unsafe { (*rates).gpu = number * 10 };
			0
		}
		unsafe extern "C" fn shutdown() -> c_uint {
			0
		}

		const BUS: &str = "0000:01:00.0";
		let dir = driver(&[(BUS, "active")]);
		let mut nvml = Nvml::new(dir.path(), "");
		nvml.api = OnceCell::from(Some(Api {
			handle,
			utilization,
			shutdown,
			_library: libloading::os::unix::Library::this().into(),
		}));
		let mut read = || nvml.readings().next().unwrap();

		assert_eq!(read(), None);
		assert_eq!(read(), Some(20.0), "reacquired after the failure");
		assert_eq!(read(), Some(20.0), "handle is cached");
		set_status(&dir, BUS, "suspended");
		assert_eq!(read(), None);
		set_status(&dir, BUS, "active");
		assert_eq!(read(), Some(30.0), "reacquired after resume");
	}
}
