//! What a context's strings say of it: its version and the adapter behind
//! it (`GL_VERSION`, `GL_VENDOR`, `GL_RENDERER`).

use super::super::types::{AdapterInfo, AdapterKind, Api};

/// A context's version, from `GL_VERSION`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
	/// OpenGL ES rather than desktop OpenGL.
	pub es:    bool,
	/// Major version.
	pub major: u8,
	/// Minor version.
	pub minor: u8,
}

impl Version {
	/// Reads `GL_VERSION`: `"4.6 (Core Profile) Mesa 24.0.5"` or
	/// `"OpenGL ES 3.2 Mesa 24.0.5"` (vendors append what they like after
	/// a space). `None` when it names no version.
	#[must_use]
	pub fn parse(version: &str) -> Option<Self> {
		const ES: &str = "OpenGL ES ";
		let (es, rest) = match version.find(ES) {
			Some(at) => (true, &version[at + ES.len()..]),
			None => (false, version),
		};
		// An ES profile names itself: "OpenGL ES-CM 1.1" is no ES 3.
		let number = rest.split_whitespace().next()?;
		let mut parts = number.split('.');
		let major = parts.next()?.parse().ok()?;
		let minor = parts
			.next()?
			.chars()
			.take_while(char::is_ascii_digit)
			.collect::<String>()
			.parse()
			.ok()?;
		Some(Self { es, major, minor })
	}

	/// Whether it is at least `major.minor`.
	#[must_use]
	pub const fn at_least(self, major: u8, minor: u8) -> bool {
		self.major > major || (self.major == major && self.minor >= minor)
	}

	/// Whether the renderer runs on it: desktop OpenGL 4.3 or OpenGL ES
	/// 3.1, the first versions with storage blocks.
	#[must_use]
	pub const fn runs_renderer(self) -> bool {
		if self.es {
			self.at_least(3, 1)
		} else {
			self.at_least(4, 3)
		}
	}
}

/// PCI vendor ids by the vendor (or Mesa driver) names their strings use,
/// lowercase. Intel's (`0x8086`) is what `rank` looks for.
const VENDORS: [(&str, u32); 11] = [
	("intel", 0x8086),
	("nvidia", 0x10de),
	("nouveau", 0x10de),
	("amd", 0x1002),
	("advanced micro devices", 0x1002),
	("radeon", 0x1002),
	("ati ", 0x1002),
	("qualcomm", 0x5143),
	("arm", 0x13b5),
	("imagination", 0x1010),
	("broadcom", 0x14e4),
];

/// Mesa's vendor id, for its software rasterizers and drivers that name
/// no GPU vendor.
const MESA: u32 = 0x10005;

/// Renderer names of GPUs that share the CPU's memory, lowercase (wgpu's GL
/// backend's list).
const INTEGRATED: [&str; 12] = [
	" xpress", // not "express"
	"amd renoir",
	"radeon(tm) r",
	"radeon r7 graphics",
	"nforce",
	"tegra",
	"igp",
	"mali",
	"adreno",
	"intel",
	"v3d",
	"powervr",
];

/// Renderer names of CPU rasterizers, lowercase.
const CPU: [&str; 4] = ["llvmpipe", "softpipe", "swiftshader", "mesa offscreen"];

/// Whether [`adapter`] can name PCI vendor `id` as an adapter's vendor:
/// one of the vendors its strings name, Mesa's, or none (0).
#[must_use]
pub fn names_vendor(id: u32) -> bool {
	id == 0 || id == MESA || VENDORS.iter().any(|&(_, known)| known == id)
}

/// The adapter a context with these strings runs on.
#[must_use]
pub fn adapter(vendor: &str, renderer: &str, version: &str, es: bool) -> AdapterInfo {
	let vendor_lower = vendor.to_ascii_lowercase();
	let renderer_lower = renderer.to_ascii_lowercase();
	let kind = if CPU.iter().any(|name| renderer_lower.contains(name)) {
		AdapterKind::Cpu
	} else if vendor_lower.contains("intel")
		|| vendor_lower.contains("qualcomm")
		|| INTEGRATED.iter().any(|name| renderer_lower.contains(name))
	{
		AdapterKind::Integrated
	} else {
		AdapterKind::Other
	};
	// Mesa's drivers say "Mesa" or "X.Org" as the vendor of other vendors'
	// GPUs ("AMD Radeon RX 6600 (radeonsi, ...)"): the renderer names it.
	let id = |name: &str| {
		VENDORS
			.iter()
			.find(|(known, _)| name.contains(known))
			.map(|&(_, id)| id)
	};
	let vendor_id = if kind == AdapterKind::Cpu {
		MESA
	} else {
		id(&vendor_lower)
			.or_else(|| id(&renderer_lower))
			.unwrap_or_else(|| {
				if vendor_lower.contains("mesa") {
					MESA
				} else {
					0
				}
			})
	};
	AdapterInfo {
		name: renderer.to_owned(),
		vendor: vendor_id,
		device_id: None,
		pci_address: None,
		kind,
		api: if es { Api::OpenGlEs } else { Api::OpenGl },
		driver: version.to_owned(),
		low_power: false,
		headless: false,
	}
}

/// The sample counts of 2, 4 and 8 among `counts` (what the driver lists
/// for a format) up to `max`, as [`Caps::samples`](super::super::Caps)
/// bits: bit 1 always.
#[must_use]
pub fn sample_bits(counts: &[i32], max: i32) -> u32 {
	counts
		.iter()
		.filter(|&&n| matches!(n, 2 | 4 | 8) && n <= max)
		.fold(1 << 1, |bits, &n| bits | (1 << n))
}

#[cfg(test)]
mod tests {
	use super::{AdapterKind, Api, Version, adapter, sample_bits};

	#[test]
	fn versions_parse_from_what_drivers_say() {
		let v = |es, major, minor| Some(Version { es, major, minor });
		assert_eq!(Version::parse("4.6 (Core Profile) Mesa 24.0.5"), v(false, 4, 6));
		assert_eq!(Version::parse("4.3.0 NVIDIA 550.54"), v(false, 4, 3));
		assert_eq!(Version::parse("OpenGL ES 3.2 Mesa 24.0.5"), v(true, 3, 2));
		assert_eq!(Version::parse("OpenGL ES 3.1 V@0502.0 (GIT@...)"), v(true, 3, 1));
		assert_eq!(Version::parse("OpenGL ES 3.2v1.r32p1"), v(true, 3, 2));
		assert_eq!(Version::parse("garbage"), None);
		assert!(Version::parse("4.3 Core").unwrap().runs_renderer());
		assert!(!Version::parse("4.1 Core").unwrap().runs_renderer());
		assert!(Version::parse("OpenGL ES 3.1").unwrap().runs_renderer());
		assert!(!Version::parse("OpenGL ES 3.0").unwrap().runs_renderer());
	}

	#[test]
	fn adapters_are_told_apart_by_their_strings() {
		let intel = adapter("Intel", "Mesa Intel(R) UHD Graphics 620 (KBL GT2)", "4.6", false);
		assert_eq!(
			(intel.vendor, intel.kind, intel.api),
			(0x8086, AdapterKind::Integrated, Api::OpenGl)
		);
		let llvmpipe = adapter("Mesa", "llvmpipe (LLVM 17.0.6, 256 bits)", "4.5", true);
		assert_eq!((llvmpipe.kind, llvmpipe.api), (AdapterKind::Cpu, Api::OpenGlEs));
		let radeon = adapter("AMD", "AMD Radeon RX 6600 (radeonsi, navi23, LLVM 17)", "4.6", false);
		assert_eq!((radeon.vendor, radeon.kind), (0x1002, AdapterKind::Other));
		let xorg = adapter("X.Org", "AMD Radeon RX 580 (polaris10, LLVM 15)", "4.6", false);
		assert_eq!(xorg.vendor, 0x1002);
		let nvidia = adapter("NVIDIA Corporation", "NVIDIA GeForce GTX 780/PCIe/SSE2", "4.6", false);
		assert_eq!((nvidia.vendor, nvidia.kind), (0x10de, AdapterKind::Other));
		let mali = adapter("ARM", "Mali-G78", "OpenGL ES 3.2", true);
		assert_eq!((mali.vendor, mali.kind), (0x13b5, AdapterKind::Integrated));
	}

	#[test]
	fn sample_counts_are_those_listed_up_to_the_maximum() {
		assert_eq!(sample_bits(&[8, 4, 2], 4), (1 << 1) | (1 << 2) | (1 << 4));
		assert_eq!(sample_bits(&[16, 8, 4, 2], 16), (1 << 1) | (1 << 2) | (1 << 4) | (1 << 8));
		assert_eq!(sample_bits(&[], 0), 1 << 1);
	}
}
