//! Command lenses for Tern: native views of common shell commands' output.
//!
//! When a shell reports the command it is about to run (OSC 133;C),
//! `stencil-term` asks the host's [`Lenses`] registry for a [`Lens`]; Tern
//! installs this crate's [`Registry`]. With a lens, the command's output is
//! diverted into a block surface that keeps the raw bytes and shows the
//! lens's native view beside them.
//!
//! A lens works in three steps:
//!
//! 1. **Recognize.** [`command::Command::parse`] reads the line as a simple
//!    command (pipelines, lists and stdout redirections decline), and each
//!    family module (`git_tree`, `files`, `rust`, …) decides whether the
//!    program and its arguments are one it reads.
//! 2. **Collect.** The terminal hands the lens finished output lines
//!    ([`OutputLine`]: text, styles, links); most lenses keep them all with
//!    [`collect()`].
//! 3. **View.** The lens parses the lines ([`parse`]) and builds TSP wire nodes
//!    ([`build`]); `None` leaves the output as a plain terminal shows it.
//!
//! Every family lists its lenses in [`FAMILIES`] (Settings › Lenses shows
//! them), and the user can turn any of them off ([`Registry::set_off`]).
//!
//! ```
//! use tern_lens::{Invocation, command::Command};
//!
//! let run = Invocation { line: "git -C repo log --oneline", typed: "gl", cwd: None };
//! let cmd = Command::parse(&run).unwrap();
//! assert_eq!(cmd.program, "git");
//! assert_eq!(cmd.sub(&["-C"]), Some("log"));
//! assert!(cmd.flag(&["--oneline"]));
//! ```

use std::sync::Arc;

use parking_lot::RwLock;
// Listed only for its features ("One build" in the workspace manifest).
use regex_automata as _;
pub use stencil_term::{Invocation, Lens, Lenses, OutputLine};

pub use self::collect::{Ctx, Incremental, collect, collect_done, stream};
use self::command::Command;

pub mod build;
mod collect;
pub mod command;
mod i18n;
pub mod parse;
pub mod testing;

mod cloud;
mod docs;
mod files;
mod forge;
mod git_history;
mod git_tree;
mod js;
mod net;
mod py_go;
mod rust;
mod search;
mod system;
mod view;

/// A family's `open`: its lens for the command, or `None`.
type Open = fn(&Command<'_>) -> Option<Box<dyn Lens>>;

/// A family of built-in lenses: the commands it recognizes, and the lenses
/// it opens for them as Settings › Lenses lists them, one section each.
#[derive(Clone, Copy, Debug)]
pub struct Family {
	/// Its section's title (`Git history`).
	title_key:  &'static str,
	/// Every lens it opens, in the order Settings lists them.
	pub lenses: &'static [Builtin],
	/// Its lens for a command, or `None`.
	open:       Open,
}

impl Family {
	/// The localized section title.
	#[must_use]
	pub fn title(&self) -> std::borrow::Cow<'static, str> {
		stencil_i18n::tr!(self.title_key)
	}

	/// Whether it lists lens `id`.
	fn lists(&self, id: &str) -> bool {
		self.lenses.iter().any(|lens| lens.id == id)
	}
}

/// A built-in lens as Settings › Lenses lists it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Builtin {
	/// Its [`Lens::id`] (`git.log`): what [`Registry::set_off`] takes.
	pub id:       &'static str,
	/// What it shows (`Log`).
	name_key:     &'static str,
	/// The commands it reads, as typed (`git log`).
	commands_key: &'static str,
}

impl Builtin {
	/// The localized display name.
	#[must_use]
	pub fn name(&self) -> std::borrow::Cow<'static, str> {
		stencil_i18n::tr!(self.name_key)
	}

	/// The commands it reads, as typed.
	#[must_use]
	pub fn commands(&self) -> std::borrow::Cow<'static, str> {
		stencil_i18n::tr!(self.commands_key)
	}
}

/// Every family, in the order they are asked: the first to recognize a
/// command reads it.
pub const FAMILIES: &[Family] = &[
	git_tree::FAMILY,
	git_history::FAMILY,
	forge::FAMILY,
	files::FAMILY,
	view::FAMILY,
	search::FAMILY,
	rust::FAMILY,
	js::FAMILY,
	py_go::FAMILY,
	system::FAMILY,
	net::FAMILY,
	cloud::FAMILY,
	docs::FAMILY,
];

/// The lens registry Tern installs in `stencil_term::Config::lenses`: every
/// built-in lens but the ones turned off.
///
/// Clones share the switches, so [`Registry::set_off`] reaches every screen
/// holding one at its next command.
#[derive(Clone, Debug, Default)]
pub struct Registry {
	/// Ids of the lenses turned off.
	off: Arc<RwLock<Vec<String>>>,
}

impl Registry {
	/// A registry with the lenses `off` names turned off.
	#[must_use]
	pub fn new(off: &[String]) -> Self {
		Self { off: Arc::new(RwLock::new(off.to_vec())) }
	}

	/// Ids of the lenses turned off.
	#[must_use]
	pub fn off(&self) -> Vec<String> {
		self.off.read().clone()
	}

	/// Turns off the lenses `off` names ([`Lens::id`]s; unknown ids are kept
	/// and ignored) and turns every other back on, in this registry and its
	/// clones; whether that changed anything. A command a lens turned off
	/// recognizes keeps its plain output.
	pub fn set_off(&self, off: &[String]) -> bool {
		let mut now = self.off.write();
		if now.as_slice() == off {
			return false;
		}
		*now = off.to_vec();
		true
	}
}

impl Lenses for Registry {
	fn open(&self, run: &Invocation<'_>) -> Option<Box<dyn Lens>> {
		let Some(cmd) = Command::parse(run) else {
			tracing::debug!(
				program = command::program_name(run.line).as_deref(),
				reason = "not a simple command",
				"no lens",
			);
			return None;
		};
		let Some((family, lens)) = FAMILIES
			.iter()
			.find_map(|family| Some((family, (family.open)(&cmd)?)))
		else {
			tracing::debug!(program = cmd.program, reason = "no family recognizes it", "no lens",);
			return None;
		};
		debug_assert!(
			family.lists(lens.id()),
			"{} opens {}, which it doesn't list",
			family.title_key,
			lens.id()
		);
		if self.off.read().iter().any(|id| id == lens.id()) {
			tracing::debug!(lens = lens.id(), program = cmd.program, reason = "turned off", "no lens");
			return None;
		}
		tracing::debug!(lens = lens.id(), program = cmd.program, "lens recognized");
		Some(lens)
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::testing::recognize;

	/// The lens `registry` opens for `line`.
	fn opens(registry: &Registry, line: &str) -> Option<String> {
		let run = Invocation { line, typed: line, cwd: None };
		registry.open(&run).map(|lens| lens.id().to_owned())
	}

	#[test]
	fn a_lens_turned_off_leaves_its_commands_plain_in_every_clone() {
		let registry = Registry::new(&[String::from("git.log")]);
		let screen = registry.clone();
		assert_eq!(opens(&screen, "git log"), None);
		assert_eq!(opens(&screen, "git status").as_deref(), Some("git.status"));
		assert!(!registry.set_off(&[String::from("git.log")]), "the same switches");
		assert!(registry.set_off(&[String::from("git.status")]));
		assert_eq!(opens(&screen, "git log").as_deref(), Some("git.log"));
		assert_eq!(opens(&screen, "git status"), None);
	}

	/// Every listed lens opens for a command (so its switch does something),
	/// and no id is listed twice.
	#[test]
	fn every_listed_lens_reads_a_command() {
		const READS: &[(&str, &str)] = &[
			("git.status", "git status"),
			("git.diff", "git diff"),
			("git.branch", "git branch"),
			("git.tag", "git tag"),
			("git.remote", "git remote -v"),
			("git.transfer", "git fetch"),
			("git.files", "git ls-files"),
			("git.log", "git log"),
			("git.show", "git show"),
			("git.reflog", "git reflog"),
			("git.stash", "git stash list"),
			("git.blame", "git blame a.rs"),
			("git.shortlog", "git shortlog"),
			("gh.list", "gh pr list"),
			("gh.view", "gh pr view 1"),
			("jj.log", "jj log"),
			("jj.status", "jj status"),
			("jj.diff", "jj diff --git"),
			("files.ls", "ls"),
			("files.tree", "tree"),
			("files.find", "find ."),
			("files.du", "du -sh ."),
			("files.wc", "wc -l a.txt"),
			("files.stat", "stat a.txt"),
			("files.which", "which ls"),
			("view.file", "cat a.txt"),
			("view.follow", "tail -f a.log"),
			("view.diff", "diff -u a b"),
			("view.json", "jq . a.json"),
			("view.sql", "sqlite3 a.db 'select 1'"),
			("view.table", "column -t a.txt"),
			("search.grep", "rg foo"),
			("rust.cargo", "cargo build"),
			("rust.test", "cargo test"),
			("rust.tree", "cargo tree"),
			("build.diag", "rustc main.rs"),
			("build.make", "make"),
			("build.swift", "swift build"),
			("js.tsc", "tsc"),
			("js.lint", "eslint ."),
			("js.test", "jest"),
			("js.install", "npm install"),
			("js.pkg", "npm outdated"),
			("py.test", "pytest"),
			("py.lint", "mypy ."),
			("py.pkg", "pip list"),
			("go.test", "go test ./..."),
			("go.build", "go build ./..."),
			("sys.ps", "ps aux"),
			("sys.df", "df -h"),
			("sys.env", "env"),
			("sys.sockets", "ss -tln"),
			("sys.load", "uptime"),
			("sys.info", "uname -a"),
			("sys.history", "history"),
			("sys.cal", "cal"),
			("sys.brew", "brew list"),
			("net.ping", "ping example.com"),
			("net.http", "curl -i https://example.com"),
			("net.dns", "dig example.com"),
			("net.trace", "traceroute example.com"),
			("docker.table", "docker ps"),
			("docker.build", "docker build ."),
			("docker.logs", "docker logs web"),
			("k8s.get", "kubectl get pods"),
			("k8s.describe", "kubectl describe pod web"),
			("k8s.helm", "helm list"),
			("tf.plan", "terraform plan"),
			("cloud.json", "aws ec2 describe-instances"),
			("docs.man", "man ls"),
			("docs.tldr", "tldr tar"),
			("docs.help", "ls --help"),
			("docs.systemd", "systemctl status nginx"),
		];
		let listed: Vec<&str> = FAMILIES
			.iter()
			.flat_map(|f| f.lenses)
			.map(|l| l.id)
			.collect();
		let read: Vec<&str> = READS.iter().map(|(id, _)| *id).collect();
		assert_eq!(listed, read, "one command per listed lens, in order");
		for (id, line) in READS {
			assert_eq!(recognize(line).as_deref(), Some(*id), "{line}");
		}
	}
}
