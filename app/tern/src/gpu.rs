//! Which device Tern's windows draw with, and the GPUs that hung while
//! they did.
//!
//! [`options`] runs as the window's device opens (`#[app(gpu_options)]`):
//! the Renderer setting ([`Renderer`]) picks it, the OpenGL ES one
//! ([`Settings::opengl`]) its API, and on Automatic, Tern draws
//! without every GPU recorded as hung in the state directory ([`dir`];
//! [`HungGpus`]), so a GPU whose driver hangs stays unused from the next
//! start. Settings › Advanced › Rendering lists them and forgets them
//! (`crate::view::hangs`).

use std::path::{Path, PathBuf};

use stencil_ui::gfx::gpu::Api;
use stencil_window::{GpuChoice, GpuOptions, HungGpus};

use crate::settings::{Renderer, Settings};

/// The state directory the GPUs that hung are recorded in.
pub fn dir() -> Option<PathBuf> {
	crate::daemon::state_dir()
}

/// What the window's device opens with: [`choice_in`] for the saved Renderer
/// setting and the state directory, drawing with OpenGL (ES) first when the
/// OpenGL ES setting is on.
pub fn options() -> GpuOptions {
	#[cfg(windows)]
	crate::view::app::register_shaders();
	let saved = Settings::saved_gpu();
	let dir = dir();
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	let recovery = crate::launch_guard::recovering().then(|| recovery_choice(dir.as_deref()));
	#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
	let recovery = None;
	let (choice, prefer) = recovery.map_or_else(
		|| (choice_in(saved.renderer, dir.as_deref()), saved.opengl.then_some(Api::OpenGlEs)),
		|choice| (choice, None),
	);
	tracing::info!(?choice, ?prefer, "renderer");
	// macOS's own shader cache drops Tern's pipelines at times (it evicts
	// the oldest past its cap, and unbundled builds share one cache), and a
	// launch then compiled them all again before its first frame: Tern keeps
	// them in a Metal binary archive of its own. On iOS that archive closed
	// Tern at launch on iOS 18 and 26 (Metal crashed adding pipelines to it
	// and saving it), so iOS rebuilds the ones it dropped instead.
	#[cfg(any(windows, target_os = "linux", target_os = "android", target_os = "macos"))]
	if let Some(root) = stencil_os::user::Env::current().cache_dir("Tern") {
		stencil_ui::gfx::set_shader_cache(shader_cache(&root.join(SHADERS), crate::VERSION));
	}
	#[cfg(target_os = "linux")]
	{
		let set = stencil_platform::software_gl::added();
		if !set.is_empty() {
			tracing::info!(?set, "mesa rasterizes gl in software for the cpu renderer");
		}
	}
	GpuOptions { choice, prefer, ..GpuOptions::default() }
}

/// The folder in the cache directory the compiled shaders are kept in, a
/// folder per Tern version.
#[cfg(any(windows, target_os = "linux", target_os = "android", target_os = "macos", test))]
const SHADERS: &str = "shaders";

/// The folder in `root` ([`SHADERS`]) that version `version` keeps its
/// compiled shaders in. Other versions' folders are removed first: a release
/// never reads the shaders of another, which would otherwise pile up with
/// each update. Marks the GPU backends keep across versions stay (a Metal
/// archive write that crashed on this device and OS). A failed removal is
/// logged and tried again next launch.
#[cfg(any(windows, target_os = "linux", target_os = "android", target_os = "macos", test))]
fn shader_cache(root: &Path, version: &str) -> PathBuf {
	if let Ok(entries) = std::fs::read_dir(root) {
		for entry in entries.flatten() {
			let name = entry.file_name();
			if name == version || stencil_ui::gfx::gpu::cache::outlives_update(&name) {
				continue;
			}
			let path = entry.path();
			let removed = if path.is_dir() {
				std::fs::remove_dir_all(&path)
			} else {
				std::fs::remove_file(&path)
			};
			if let Err(error) = removed {
				tracing::warn!(path = %path.display(), %error, "cannot remove old compiled shaders");
			}
		}
	}
	root.join(version)
}

/// Readies Mesa's software rasterizer when this process draws on the CPU.
///
/// That is a `window` launch whose Renderer setting is CPU, or one that
/// renders (a window, or a `headless` session) with `STENCIL_GPU=cpu`, which
/// overrides the setting ([`stencil_platform::software_gl::prepare`]). Every
/// other process drops what one before it set.
///
/// # Safety
///
/// No other thread may run: call it first thing in `main`.
#[cfg(target_os = "linux")]
pub unsafe fn prepare_environment(window: bool, headless: bool) {
	let cpu = match stencil_window::gpu_preference() {
		Ok(Some(choice)) => (window || headless) && choice == GpuChoice::Cpu,
		Ok(None) => window && Settings::saved_gpu().renderer == Renderer::Cpu,
		// The device fails to open over it, saying why.
		Err(_) => false,
	};
	// SAFETY: the caller runs no other thread.
	unsafe { stencil_platform::software_gl::prepare(cpu) };
}

/// Software on Windows; automatic recovery on Linux (which also applies
/// its saved driver failures) and macOS (which has no software Metal).
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn recovery_choice(dir: Option<&Path>) -> GpuChoice {
	if cfg!(windows) {
		return GpuChoice::Cpu;
	}
	let mut choice = HungGpus::auto(dir);
	if let (GpuChoice::Auto { avoid }, Some(name)) =
		(&mut choice, crate::launch_guard::previous_gpu())
		&& !avoid.iter().any(|known| known == name)
	{
		avoid.push(name.to_owned());
	}
	choice
}

/// The device for `renderer`, with the hung GPUs recorded in `dir`.
///
/// GPU is the discrete one, Integrated GPU the low-power one, CPU the CPU
/// renderer, and Automatic the system's pick without the GPUs recorded as
/// hung (a chosen device is used even when it hung).
pub fn choice_in(renderer: Renderer, dir: Option<&Path>) -> GpuChoice {
	match renderer {
		Renderer::Auto => HungGpus::auto(dir),
		Renderer::Gpu => GpuChoice::Discrete,
		Renderer::Integrated => GpuChoice::Integrated,
		Renderer::Cpu => GpuChoice::Cpu,
	}
}

#[cfg(test)]
mod tests {
	use stencil_ui::gfx::GpuInfo;

	use super::*;

	#[test]
	fn the_setting_picks_the_device_and_automatic_avoids_the_hung_gpus() {
		let tmp = tempfile::tempdir().unwrap();
		let dir = Some(tmp.path());
		// Nothing recorded (or no state directory): the system's pick.
		assert_eq!(choice_in(Renderer::Auto, dir), GpuChoice::default());
		assert_eq!(choice_in(Renderer::Auto, None), GpuChoice::default());
		HungGpus::open(Some(tmp.path().to_owned())).record(&GpuInfo {
			name:        String::from("AMD Radeon Pro 5500M"),
			backend:     "Metal",
			driver:      String::new(),
			software:    false,
			cpu:         false,
			cpu_missing: false,
		});
		assert_eq!(choice_in(Renderer::Auto, dir), GpuChoice::Auto {
			avoid: vec![String::from("AMD Radeon Pro 5500M")],
		});
		// A chosen device is used even when it hung before.
		assert_eq!(choice_in(Renderer::Gpu, dir), GpuChoice::Discrete);
		assert_eq!(choice_in(Renderer::Integrated, dir), GpuChoice::Integrated);
		assert_eq!(choice_in(Renderer::Cpu, dir), GpuChoice::Cpu);
	}

	#[test]
	fn compiled_shaders_are_kept_per_version_and_old_versions_go() {
		let tmp = tempfile::tempdir().unwrap();
		let root = tmp.path().join(SHADERS);
		// No folder yet: nothing to remove.
		assert_eq!(shader_cache(&root, "0.9.6"), root.join("0.9.6"));
		std::fs::create_dir_all(root.join("0.9.5")).unwrap();
		std::fs::write(root.join("0.9.5").join("a.dxbc"), b"DXBC").unwrap();
		std::fs::create_dir_all(root.join("0.9.6")).unwrap();
		std::fs::write(root.join("0.9.6").join("b.dxbc"), b"DXBC").unwrap();
		std::fs::write(root.join("stray"), b"").unwrap();
		let mark = stencil_ui::gfx::gpu::cache::Key::new("mtlar", &1).mark(&root.join("0.9.6"));
		std::fs::write(&mark, b"").unwrap();
		assert_eq!(shader_cache(&root, "0.9.6"), root.join("0.9.6"));
		assert!(!root.join("0.9.5").exists());
		assert!(!root.join("stray").exists());
		assert!(mark.exists(), "a crash mark outlives the update");
		assert!(root.join("0.9.6").join("b.dxbc").exists());
	}
}
