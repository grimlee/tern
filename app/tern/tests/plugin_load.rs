//! `plugins load DIR` runs a package of the author's own in a headless
//! session: a package in a directory outside any plugins directory loads,
//! its block opens and counts, and its data stays in the session's scratch
//! directory; a directory holding no package, or one that does not load,
//! fails the step and names it. `tern plugin test DIR` runs a package's
//! scenarios that way, and exits as they went.

use std::{
	path::Path,
	process::{Command, Output},
};

use stencil_harness::{Session, Viewport};
use tern::view::Tern;

use crate::checkout;

/// A headless Tern, booted, writing its shots to `shots`.
fn session(shots: &Path) -> Session<Tern> {
	let args = vec![String::from("--dir"), checkout::crate_dir().display().to_string()];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	let viewport = Viewport { width: 900.0, height: 600.0, scale: 1.0 };
	session
		.open("plugin-load", shots.to_path_buf(), viewport, false, "")
		.expect("tern boots");
	session
}

/// The `plugins load` line for `dir`.
fn load(dir: &Path) -> String {
	format!("plugins load {:?}", dir.to_str().expect("a UTF-8 path"))
}

/// Copies directory `from` (the `hello` fixture with its `icons/`) to `to`.
fn copy_dir(from: &Path, to: &Path) {
	std::fs::create_dir_all(to).expect("the package directory");
	for entry in std::fs::read_dir(from).expect("the fixture") {
		let entry = entry.expect("a fixture file");
		let target = to.join(entry.file_name());
		if entry.file_type().expect("a fixture file type").is_dir() {
			copy_dir(&entry.path(), &target);
		} else {
			std::fs::copy(entry.path(), target).expect("copied");
		}
	}
}

/// The `hello` fixture, copied to `<dir>/my-plugin`.
fn hello(dir: &Path) -> std::path::PathBuf {
	let package = dir.join("my-plugin");
	copy_dir(&checkout::crate_dir().join("../tern-plugins/fixtures/hello"), &package);
	package
}

/// `tern plugin test PACKAGE ARGS…`, away from any window or daemon.
fn plugin_test(package: &Path, args: &[&Path]) -> Output {
	Command::new(checkout::tern())
		.args(["plugin", "test"])
		.arg(package)
		.args(args)
		.env_remove("TERN_PANE_SOCKET")
		.env_remove("TERN_WINDOW_SOCKET")
		.env_remove("TERN_WINDOW_KEY")
		.output()
		.expect("tern runs")
}

#[test]
fn plugins_load_runs_a_package_directory_headless() {
	let dir = tempfile::tempdir().expect("a package and shots");
	let package = hello(dir.path());
	let mut session = session(&dir.path().join("shots"));
	let load = load(&package);
	for line in [
		load.as_str(),
		r#"palette "New Counter""#,
		"key Enter",
		r#"plugins expect "Count: 0""#,
		r#"type "+""#,
		r#"plugins expect "Count: 1""#,
	] {
		let (result, _) = session.control(line);
		result.unwrap_or_else(|e| panic!("{line}: {e}"));
	}
	let data = tern::session::scratch_dir().join("tern-plugins-load/data/hello");
	assert!(data.is_dir(), "the plugin keeps its data in the session's scratch: {}", data.display());
}

#[test]
fn plugins_load_fails_a_directory_without_a_loadable_package() {
	let dir = tempfile::tempdir().expect("directories and shots");
	let mut session = session(&dir.path().join("shots"));

	let empty = dir.path().join("empty");
	std::fs::create_dir(&empty).expect("an empty directory");
	let (result, _) = session.control(&load(&empty));
	let error = result.expect_err("no package to load");
	assert!(error.contains("holds no plugin package"), "{error}");

	let broken = dir.path().join("broken");
	std::fs::create_dir(&broken).expect("a package directory");
	std::fs::write(broken.join("plugin.toml"), "schema = 1\n").expect("a manifest without an id");
	let (result, _) = session.control(&load(&broken));
	let error = result.expect_err("a manifest that does not load");
	assert!(error.contains(broken.to_str().expect("a UTF-8 path")), "{error}");

	let (result, _) = session.control(&load(&dir.path().join("missing")));
	let error = result.expect_err("no such directory");
	assert!(error.contains("is not a directory"), "{error}");
}

#[test]
fn plugin_test_runs_the_scenarios_in_a_package_s_tests_directory() {
	let dir = tempfile::tempdir().expect("a package and shots");
	let package = hello(dir.path());
	let tests = package.join("tests");
	std::fs::create_dir(&tests).expect("the tests directory");
	std::fs::write(
		tests.join("counter.txt"),
		"palette \"New Counter\"\nkey Enter\nplugins expect \"Count: 0\"\nshot counter\n",
	)
	.expect("a scenario that never names the package");

	let passed = plugin_test(&package, &[]);
	assert!(
		passed.status.success(),
		"{}\n{}",
		String::from_utf8_lossy(&passed.stdout),
		String::from_utf8_lossy(&passed.stderr)
	);
	let said = String::from_utf8_lossy(&passed.stdout);
	let shots = said
		.split_whitespace()
		.map(Path::new)
		.find(|word| word.ends_with("counter") && word.is_dir())
		.unwrap_or_else(|| panic!("the directory the shots went to: {said}"));
	assert!(shots.join("counter.png").is_file(), "the scenario's shot in {}", shots.display());
	assert!(!shots.starts_with(&package), "shots outside the watched package: {}", shots.display());
	assert!(!tests.join("shots").exists(), "nothing written into the package");
	std::fs::remove_dir_all(shots.parent().expect("the run's directory")).expect("cleanup");
}

#[test]
fn plugin_test_exits_1_when_a_scenario_fails_and_names_what_it_lacks() {
	let dir = tempfile::tempdir().expect("a package and shots");
	let package = hello(dir.path());
	let failing = dir.path().join("failing.txt");
	std::fs::write(&failing, "click \"#no-such-button\"\n").expect("a failing scenario");
	let shots = dir.path().join("shots");

	let failed = plugin_test(&package, &[&failing, Path::new("--out"), &shots]);
	assert_eq!(
		failed.status.code(),
		Some(1),
		"{}\n{}",
		String::from_utf8_lossy(&failed.stdout),
		String::from_utf8_lossy(&failed.stderr)
	);

	let none = plugin_test(&package, &[]);
	assert_eq!(none.status.code(), Some(1), "no tests directory");
	let error = String::from_utf8_lossy(&none.stderr);
	assert!(error.contains("no scenarios in"), "{error}");
}
