//! GPU accounting from DRM fdinfo: a process's DRM fds (`/dev/dri/*` links in
//! `/proc/<pid>/fd`) carry per-client engine and memory counters in
//! `/proc/<pid>/fdinfo/<fd>` (see [`super::fdinfo`]); amdgpu cards publish
//! `device/gpu_busy_percent`. NVIDIA cards report device utilization via NVML.
//!
//! Only DRM fds are read every tick: each process's fd table is listed, new fds
//! are resolved once and remembered until the process (pid and start time)
//! changes, with a rolling full re-resolve against fd number reuse. Processes
//! holding NVIDIA proprietary device fds (`/dev/nvidia*`), which have no
//! fdinfo counters, and processes whose fds we may not list are unknown.

mod nvml;

use std::{
	collections::HashMap,
	fmt::Write,
	fs,
	path::{Path, PathBuf},
	time::Instant,
};

use super::{Reading, Usage, fdinfo::Client};

/// Ticks between full re-resolves of one process's fds.
const RESCAN: u64 = 16;

/// GPU reader over DRM fdinfo.
pub struct Gpu {
	/// Whether the machine has DRM or NVIDIA device nodes at all.
	devices:    bool,
	/// `gpu_busy_percent` files of the cards that publish one.
	busy_files: Vec<PathBuf>,
	nvml:       nvml::Nvml,
	procs:      HashMap<u32, Fds>,
	/// When the previous reading was taken.
	at:         Option<Instant>,
	tick:       u64,
	/// Path buffer.
	path:       String,
}

/// What we know of one process's fds.
struct Fds {
	started: u64,
	/// Kind of each fd, with the tick that last saw it.
	kinds:   HashMap<u32, (Kind, u64)>,
	/// DRM clients at the previous reading, by client id.
	clients: HashMap<u64, Client>,
	/// The tick that last saw the process.
	seen:    u64,
}

/// What an fd refers to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
	Drm,
	Nvidia,
	Other,
}

impl Gpu {
	pub fn new() -> Self {
		let busy_files = fs::read_dir("/sys/class/drm")
			.inspect_err(|error| {
				tracing::debug!(error = %error, "cannot list the DRM cards; no GPU busy figures");
			})
			.into_iter()
			.flatten()
			.flatten()
			.filter(|e| {
				let name = e.file_name();
				let name = name.to_string_lossy();
				name.starts_with("card") && !name.contains('-')
			})
			.map(|e| e.path().join("device/gpu_busy_percent"))
			.filter(|p| p.exists())
			.collect();
		Self {
			devices: Path::new("/dev/dri").exists() || Path::new("/dev/nvidiactl").exists(),
			busy_files,
			nvml: nvml::Nvml::new(
				Path::new("/sys/bus/pci/drivers/nvidia"),
				&fs::read_to_string("/proc/driver/nvidia/params").unwrap_or_default(),
			),
			procs: HashMap::new(),
			at: None,
			tick: 0,
			path: String::new(),
		}
	}

	/// Reads the GPU use of `procs` (pid, start time) and the device
	/// utilization.
	pub fn sample(&mut self, procs: &[(u32, u64)]) -> Reading {
		let device = self.device_busy();
		if !self.devices {
			return Reading { device, ..Reading::default() };
		}
		let now = Instant::now();
		let wall = self
			.at
			.map(|at| now.duration_since(at).as_nanos() as f64)
			.filter(|&ns| ns > 0.0);
		self.at = Some(now);
		self.tick += 1;
		let tick = self.tick;

		let mut reading = Reading {
			device,
			procs: HashMap::new(),
			rest: Usage { busy: Some(0.0), memory: Some(0) },
			..Reading::default()
		};
		for &(pid, started) in procs {
			let fds = self.procs.entry(pid).or_insert_with(|| Fds::new(started));
			if fds.started != started {
				*fds = Fds::new(started);
			}
			fds.seen = tick;
			let full = (u64::from(pid) + tick).is_multiple_of(RESCAN);
			let usage = fds.read(&mut self.path, pid, tick, full, wall);
			if usage != reading.rest {
				reading.procs.insert(pid, usage);
			}
		}
		self.procs.retain(|_, fds| fds.seen == tick);
		reading
	}

	/// Reads the GPU busy percent from the cards that publish it.
	fn device_busy(&mut self) -> Option<f32> {
		let drm = self.busy_files.iter().map(|p| match fs::read_to_string(p) {
			Ok(text) => text.trim().parse::<f32>().ok(),
			Err(error) => {
				tracing::debug!(
					path = %p.display(),
					error = %error,
					"cannot read gpu_busy_percent"
				);
				None
			},
		});
		peak(drm, self.nvml.readings())
	}

	/// Reads only the device utilization, without per-process accounts.
	pub fn sample_device(&mut self) -> Reading {
		Reading { device: self.device_busy(), ..Reading::default() }
	}
}

impl Fds {
	fn new(started: u64) -> Self {
		Self { started, kinds: HashMap::new(), clients: HashMap::new(), seen: 0 }
	}

	/// Lists the process's fds and reads its DRM clients.
	fn read(
		&mut self,
		path: &mut String,
		pid: u32,
		tick: u64,
		full: bool,
		wall: Option<f64>,
	) -> Usage {
		let unknown = Usage { busy: None, memory: None };
		path.clear();
		let _ = write!(path, "/proc/{pid}/fd");
		let Ok(dir) = fs::read_dir(&*path) else {
			self.clients.clear();
			return unknown;
		};
		let mut nvidia = false;
		let mut drm = Vec::new();
		for entry in dir.flatten() {
			let Some(fd) = entry
				.file_name()
				.to_str()
				.and_then(|n| n.parse::<u32>().ok())
			else {
				continue;
			};
			let kind = match self.kinds.get(&fd) {
				Some(&(kind, _)) if !full => kind,
				_ => classify(&entry.path()),
			};
			self.kinds.insert(fd, (kind, tick));
			match kind {
				Kind::Drm => drm.push(fd),
				Kind::Nvidia => nvidia = true,
				Kind::Other => {},
			}
		}
		self.kinds.retain(|_, &mut (_, seen)| seen == tick);

		let mut clients = HashMap::new();
		for fd in drm {
			path.clear();
			let _ = write!(path, "/proc/{pid}/fdinfo/{fd}");
			let Ok(text) = fs::read_to_string(&*path) else {
				continue;
			};
			let client = Client::parse(&text);
			// Without a client id, each fd is its own client.
			let id = client.id.unwrap_or(u64::MAX - fd as u64);
			clients.insert(id, client);
		}

		let measured = clients.values().any(Client::has_engines);
		let busy = if nvidia || (!clients.is_empty() && !measured) {
			None
		} else {
			let busy: f64 = clients
				.iter()
				.filter_map(|(id, c)| Some(c.busy(self.clients.get(id)?, wall?)))
				.sum();
			Some((busy * 100.0).min(100.0) as f32)
		};
		let memory = if nvidia {
			None
		} else if clients.is_empty() {
			Some(0)
		} else {
			clients
				.values()
				.filter_map(Client::bytes)
				.reduce(|a, b| a + b)
		};
		self.clients = clients;
		Usage { busy, memory }
	}
}

/// What the fd link at `link` points to.
fn classify(link: &Path) -> Kind {
	match fs::read_link(link) {
		Ok(target) if target.starts_with("/dev/dri") => Kind::Drm,
		Ok(target)
			if target
				.to_str()
				.is_some_and(|t| t.starts_with("/dev/nvidia")) =>
		{
			Kind::Nvidia
		},
		_ => Kind::Other,
	}
}

/// The busiest readable card across both sources. Idle is distinct from
/// unknown.
fn peak(
	drm: impl IntoIterator<Item = Option<f32>>,
	nvidia: impl IntoIterator<Item = Option<f32>>,
) -> Option<f32> {
	drm.into_iter().chain(nvidia).flatten().reduce(f32::max)
}

#[cfg(test)]
mod tests {
	use super::peak;

	#[test]
	fn busiest_readable_card() {
		assert_eq!(peak([Some(0.0)], [Some(32.0)]), Some(32.0));
		assert_eq!(peak([Some(80.0)], [Some(32.0)]), Some(80.0));
		assert_eq!(peak([], [Some(32.0), None, Some(60.0)]), Some(60.0));
		assert_eq!(peak([Some(15.0)], [None]), Some(15.0));
		assert_eq!(peak([Some(20.0)], []), Some(20.0));
		assert_eq!(peak([], [Some(0.0)]), Some(0.0));
		assert_eq!(peak([None], [None]), None);
		assert_eq!(peak([], []), None);
	}
}
