//! The user's omp, as an app started outside a shell runs it.
//!
//! Tern's Carly (`omp --mode rpc`) and git AI help (`omp auth-gateway
//! stdio`), and Clawdi's usage limits (`omp usage --json`), start it from
//! [`command`] (Tern its own omp first, [`command_at`]), in the environment a
//! program running `omp` starts from ([`env::pane`]: an interactive login
//! shell's `PATH`, its XDG base directories, where omp may keep its
//! credentials and models, and the provider keys its startup files export).
//!
//! That `PATH` can still lack omp (a profile that never added its directory,
//! or a login shell that has not answered yet), so omp is also looked for
//! where it installs, and runs with its own directory on `PATH`: omp from
//! `bun install -g` is a `#!/usr/bin/env bun` script beside `bun`.

use std::{
	ffi::OsString,
	path::{Path, PathBuf},
	process::Command,
	sync::OnceLock,
};

use crate::env;

/// The command starting the user's omp; `None` when none is installed. The
/// caller adds the arguments, the directory and the pipes.
///
/// omp is the first on the login shell's `PATH`, else in its install
/// directories: `~/.local/bin` from its installer and `~/.bun/bin` from `bun
/// install -g` (`%LOCALAPPDATA%\omp`, `%USERPROFILE%\.bun\bin` and npm's
/// `%APPDATA%\npm` on Windows, where it may also be the `omp.cmd` npm
/// installs, [`NAMES`]), and on Linux the Nix profiles (`env::nix_dirs`). The
/// first omp
/// found is kept for the life of the process; until one is, every call looks
/// again, and the first waits for the login shell to report `PATH`.
pub fn command() -> Option<Command> {
	static FOUND: OnceLock<PathBuf> = OnceLock::new();
	let env = login_env();
	let env = env.as_deref();
	if let Some(program) = FOUND.get() {
		return Some(launch(program, env));
	}
	let found = find(env)?;
	Some(launch(FOUND.get_or_init(|| found), env))
}

/// [`command`] for the omp at `program` (a development build) instead of the
/// user's.
pub fn command_at(program: &Path) -> Command {
	launch(program, login_env().as_deref())
}

/// The environment omp is found and run in: a program's running `omp`.
fn login_env() -> Option<std::borrow::Cow<'static, [(String, String)]>> {
	env::pane("omp", &[])
}

/// The command starting `program` in `env` without a console window, its
/// directory first on `PATH` when `env`'s lacks it.
fn launch(program: &Path, env: Option<&[(String, String)]>) -> Command {
	let mut command = Command::new(program);
	if let Some(env) = env {
		command
			.env_clear()
			.envs(env.iter().map(|(key, value)| (key, value)));
	}
	let path = search_path(env);
	if let Some(dir) = program
		.parent()
		.filter(|dir| !dir.is_empty() && !path.iter().any(|entry| entry == dir))
		&& let Ok(joined) =
			std::env::join_paths(std::iter::once(dir).chain(path.iter().map(PathBuf::as_path)))
	{
		command.env("PATH", joined);
	}
	stencil_os::console::windowless(&mut command);
	command
}

/// The names omp's executable goes by, in the order a directory is searched:
/// on Windows `PATHEXT`'s order, as a shell finds `omp`: the installer's and
/// bun's `omp.exe`, or the batch file npm installs (`omp.cmd`), which
/// [`Command`] runs through `cmd.exe`.
const NAMES: &[&str] = if cfg!(windows) {
	&["omp.com", "omp.exe", "omp.bat", "omp.cmd"]
} else {
	&["omp"]
};

/// The omp executable in `env` ([`command`] says where it is looked for).
fn find(env: Option<&[(String, String)]>) -> Option<PathBuf> {
	find_named(env, NAMES)
}

/// The first of `names` in [`find`]'s directories, each directory trying
/// them in order.
fn find_named(env: Option<&[(String, String)]>, names: &[&str]) -> Option<PathBuf> {
	let under = |key: &str, dir: &[&str]| {
		var(env, key).map(|root| {
			dir.iter()
				.fold(PathBuf::from(root), |path, part| path.join(part))
		})
	};
	let installs = if cfg!(windows) {
		[
			under("LOCALAPPDATA", &["omp"]),
			under("USERPROFILE", &[".bun", "bin"]),
			under("APPDATA", &["npm"]),
		]
	} else {
		[under("HOME", &[".local", "bin"]), under("HOME", &[".bun", "bin"]), None]
	};
	search_path(env)
		.into_iter()
		.chain(installs.into_iter().flatten())
		.chain(nix_dirs(env))
		.find_map(|dir| {
			names
				.iter()
				.map(|name| dir.join(name))
				.find(|file| file.is_file())
		})
}

/// The Nix profiles of the user `env` names (`env::nix_dirs`), on Linux.
#[cfg(target_os = "linux")]
fn nix_dirs(env: Option<&[(String, String)]>) -> Vec<PathBuf> {
	let text = |key: &str| var(env, key).and_then(|value| value.into_string().ok());
	env::nix_dirs(text("HOME").as_deref(), text("USER").as_deref())
}

/// None off Linux.
#[cfg(not(target_os = "linux"))]
const fn nix_dirs(_env: Option<&[(String, String)]>) -> Vec<PathBuf> {
	Vec::new()
}

/// `key` in `env`, or in this process's environment when `env` is `None`.
///
/// On Windows names match in any case, as Windows matches them: the
/// environment a new login gets ([`env::pane`]) names `PATH` `Path`.
fn var(env: Option<&[(String, String)]>, key: &str) -> Option<OsString> {
	match env {
		Some(env) => env
			.iter()
			.find(|(name, _)| {
				if cfg!(windows) {
					name.eq_ignore_ascii_case(key)
				} else {
					name == key
				}
			})
			.map(|(_, value)| OsString::from(value)),
		None => std::env::var_os(key),
	}
}

/// The non-empty directories on `env`'s `PATH` ([`var`]).
fn search_path(env: Option<&[(String, String)]>) -> Vec<PathBuf> {
	var(env, "PATH").map_or_default(|path| {
		std::env::split_paths(&path)
			.filter(|dir| !dir.is_empty())
			.collect()
	})
}

#[cfg(all(test, unix))]
mod tests {
	use std::os::unix::fs::PermissionsExt;

	use super::*;

	#[test]
	fn omp_off_path_is_found_where_it_installs_and_runs_beside_its_interpreter() {
		let home = std::env::temp_dir().join(format!("stencil-omp-home-{}", std::process::id()));
		let bin = home.join(".bun").join("bin");
		std::fs::create_dir_all(&bin).unwrap();
		let executable = |name: &str, body: &str| {
			let file = bin.join(name);
			std::fs::write(&file, body).unwrap();
			std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
		};
		// What `bun install -g` leaves: a script run by the interpreter beside
		// it.
		executable("fake-bun", "#!/bin/sh\nexec /bin/sh \"$@\"\n");
		executable("omp", "#!/usr/bin/env fake-bun\necho \"omp $1\"\n");
		let env = [
			(String::from("PATH"), String::from("/usr/bin:/bin")),
			(String::from("HOME"), home.display().to_string()),
		];
		let program = find(Some(&env));
		let output = program
			.as_deref()
			.map(|program| launch(program, Some(&env)).arg("--version").output());
		std::fs::remove_dir_all(&home).unwrap();
		assert_eq!(program, Some(bin.join("omp")));
		let output = output.unwrap().unwrap();
		assert_eq!(
			String::from_utf8_lossy(&output.stdout),
			"omp --version\n",
			"{}",
			String::from_utf8_lossy(&output.stderr)
		);
	}

	/// npm's batch shim (Windows' `omp.cmd`) is found when no `omp.exe` is on
	/// `PATH`, and an `omp.exe` beside it wins, in `PATHEXT`'s order.
	#[test]
	fn a_batch_shim_is_found_after_an_executable_in_the_same_folder() {
		let home = std::env::temp_dir().join(format!("stencil-omp-cmd-{}", std::process::id()));
		let npm = home.join("npm");
		std::fs::create_dir_all(&npm).unwrap();
		let env = [
			(String::from("PATH"), npm.display().to_string()),
			(String::from("HOME"), home.display().to_string()),
		];
		let names = ["omp.com", "omp.exe", "omp.bat", "omp.cmd"];
		std::fs::write(npm.join("omp.cmd"), "").unwrap();
		let shim = find_named(Some(&env), &names);
		std::fs::write(npm.join("omp.exe"), "").unwrap();
		let exe = find_named(Some(&env), &names);
		std::fs::remove_dir_all(&home).unwrap();
		assert_eq!(shim, Some(npm.join("omp.cmd")));
		assert_eq!(exe, Some(npm.join("omp.exe")));
	}

	/// The user's Nix profile, off the fallback `PATH` a failed login shell
	/// capture leaves.
	#[cfg(target_os = "linux")]
	#[test]
	fn omp_in_the_nix_profile_is_found_off_path() {
		let home = std::env::temp_dir().join(format!("stencil-omp-nix-{}", std::process::id()));
		let bin = home.join(".nix-profile").join("bin");
		std::fs::create_dir_all(&bin).unwrap();
		std::fs::write(bin.join("omp"), "").unwrap();
		let env = [
			(String::from("PATH"), String::from("/nonexistent-stencil-bin")),
			(String::from("HOME"), home.display().to_string()),
		];
		let program = find(Some(&env));
		std::fs::remove_dir_all(&home).unwrap();
		assert_eq!(program, Some(bin.join("omp")));
	}
}

#[cfg(all(test, windows))]
mod tests {
	use super::*;

	/// The environment a new Windows login gets names `PATH` `Path`: omp
	/// on it, in no folder omp installs to, is found, and runs with that
	/// `PATH` whole rather than only its own folder.
	#[test]
	fn omp_on_a_path_named_path_is_found_and_keeps_the_whole_path() {
		let root = std::env::temp_dir().join(format!("stencil-omp-path-{}", std::process::id()));
		let bin = root.join("scoop").join("bun").join("bin");
		let tools = root.join("tools");
		std::fs::create_dir_all(&bin).unwrap();
		std::fs::write(bin.join("omp.exe"), "").unwrap();
		let path = std::env::join_paths([&tools, &bin])
			.unwrap()
			.into_string()
			.unwrap();
		let env = [
			(String::from("Path"), path.clone()),
			(String::from("USERPROFILE"), root.display().to_string()),
			(String::from("LOCALAPPDATA"), root.join("local").display().to_string()),
			(String::from("APPDATA"), root.join("roaming").display().to_string()),
		];
		let program = find(Some(&env));
		let launched_path = program.as_deref().and_then(|program| {
			launch(program, Some(&env))
				.get_envs()
				.find(|(key, _)| key.eq_ignore_ascii_case("PATH"))
				.and_then(|(_, value)| value.map(std::ffi::OsStr::to_os_string))
		});
		std::fs::remove_dir_all(&root).unwrap();
		assert_eq!(program, Some(bin.join("omp.exe")));
		assert_eq!(launched_path, Some(OsString::from(path)));
	}
}
