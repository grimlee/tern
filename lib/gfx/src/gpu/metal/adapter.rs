//! The Metal devices of the machine ([`Adapter`]).

use std::{fmt, sync::Arc};

use objc2::{rc::Retained, runtime::ProtocolObject};
use objc2_metal::{MTLCopyAllDevices, MTLCreateSystemDefaultDevice, MTLDevice};

use super::{Metal, device::Device};
use crate::gpu::{
	backend::{self, Wait},
	faults::Faults,
	types::{AdapterInfo, AdapterKind, Api, Error},
};

/// A Metal device the backend can open.
pub struct Adapter {
	raw:       Retained<ProtocolObject<dyn MTLDevice>>,
	info:      AdapterInfo,
	/// An external GPU, which the user can unplug.
	removable: bool,
}

impl fmt::Debug for Adapter {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Adapter")
			.field("info", &self.info)
			.finish_non_exhaustive()
	}
}

/// Every Metal device, the high-performance one first: built-in GPUs that
/// are not low-power, then removable ones (an eGPU), then low-power ones,
/// the system's default first within each (on iOS the default is the only
/// device).
pub(super) fn adapters() -> Vec<Adapter> {
	objc2::rc::autoreleasepool(|_| {
		let mut devices: Vec<Retained<ProtocolObject<dyn MTLDevice>>> =
			MTLCreateSystemDefaultDevice().into_iter().collect();
		for device in MTLCopyAllDevices().to_vec() {
			if !devices
				.iter()
				.any(|known| known.registryID() == device.registryID())
			{
				devices.push(device);
			}
		}
		let mut adapters: Vec<Adapter> = devices.into_iter().map(Adapter::new).collect();
		adapters.sort_by_key(|adapter| rank(adapter.info.low_power, adapter.removable));
		adapters
	})
}

/// Where a device goes in the list: high performance first, a removable
/// GPU (which can go away) after the built-in ones, low power last.
const fn rank(low_power: bool, removable: bool) -> u8 {
	match (low_power, removable) {
		(false, false) => 0,
		(false, true) => 1,
		(true, _) => 2,
	}
}

impl Adapter {
	fn new(raw: Retained<ProtocolObject<dyn MTLDevice>>) -> Self {
		// `isLowPower` and `isHeadless` are macOS's alone: iOS devices do
		// not answer them.
		#[cfg(target_os = "macos")]
		let (low_power, headless, removable) =
			(raw.isLowPower(), raw.isHeadless(), raw.isRemovable());
		#[cfg(not(target_os = "macos"))]
		let (low_power, headless, removable) = (false, false, false);
		let info = AdapterInfo {
			name: raw.name().to_string(),
			vendor: 0,
			device_id: None,
			pci_address: None,
			kind: if raw.hasUnifiedMemory() {
				AdapterKind::Integrated
			} else {
				AdapterKind::Discrete
			},
			api: Api::Metal,
			driver: String::new(),
			low_power,
			headless,
		};
		Self { raw, info, removable }
	}
}

impl backend::Adapter<Metal> for Adapter {
	fn info(&self) -> &AdapterInfo {
		&self.info
	}

	fn open(&self, faults: Arc<Faults>) -> Wait<'_, Result<Device, Error>> {
		Box::pin(std::future::ready(Device::open(&self.raw, faults)))
	}
}

#[cfg(test)]
mod tests {
	use super::rank;

	#[test]
	fn built_in_high_performance_gpus_come_first_and_low_power_ones_last() {
		// (low power, removable): an Intel Mac with an eGPU.
		let mut devices = [(true, false), (false, true), (false, false)];
		devices.sort_by_key(|&(low_power, removable)| rank(low_power, removable));
		assert_eq!(devices, [(false, false), (false, true), (true, false)]);
	}
}
