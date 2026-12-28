//! The session daemon's own systemd user scope (Linux).
//!
//! A desktop starts an app in a unit of the user's service manager: KDE
//! Plasma a transient `app-<id>@<uuid>.service`, active while any process is
//! left in it (`ExitType=cgroup`), GNOME an `app-gnome-<id>-<pid>.scope`, a
//! login's autostart an `app-<id>@autostart.service`, a terminal tab a
//! scope of its own. A daemon a window started would stay in that unit with
//! every program its panes run: the unit outlives the window, a later
//! launch gets one beside it, and stopping the stale-looking one ends every
//! pane (tern-sdk#657). So the daemon moves into a scope of its own as it
//! starts, before it starts any program ([`leave_launcher`]).

use std::{
	io,
	process::{Command, Output, Stdio},
	time::{Duration, Instant},
};

/// What the daemon's scope's name starts with; its process id and
/// `.scope` follow.
const SCOPE: &str = "app-so.stencil.tern.daemon-";

/// How long the move may take to show in `/proc/self/cgroup` once the
/// service manager accepted it: it moves the process as it runs the job,
/// just after answering.
const SETTLE: Duration = Duration::from_millis(500);

/// Moves this process into a transient scope of its own
/// (`app-so.stencil.tern.daemon-<pid>.scope` in `app.slice`) when it runs in
/// a unit a launcher made ([`leaves`]). Where that fails (no user service
/// manager on the bus, no `busctl`) it stays where it is, as before, which
/// is logged.
pub(super) fn leave_launcher() {
	let Some(from) = own_cgroup() else {
		return;
	};
	if !leaves(&from) {
		return;
	}
	let pid = std::process::id();
	let unit = format!("{SCOPE}{pid}.scope");
	let mut output = start_scope(&unit, pid, true);
	// systemd before 253 knows no `OOMPolicy` on a scope and refuses the
	// whole call over it.
	if output.as_ref().is_ok_and(|output| {
		!output.status.success() && String::from_utf8_lossy(&output.stderr).contains("OOMPolicy")
	}) {
		output = start_scope(&unit, pid, false);
	}
	match output {
		Ok(output) if output.status.success() => {},
		Ok(output) => {
			let error = String::from_utf8_lossy(&output.stderr);
			tracing::warn!(
				unit = %from,
				error = %error.trim(),
				"session daemon stays in its launcher's unit"
			);
			return;
		},
		Err(error) => {
			tracing::warn!(
				unit = %from,
				error = %error,
				"session daemon stays in its launcher's unit"
			);
			return;
		},
	}
	let own = format!("/{unit}");
	let deadline = Instant::now() + SETTLE;
	loop {
		if own_cgroup().is_some_and(|now| now.ends_with(&own)) {
			tracing::info!(from = %from, scope = %unit, "session daemon left its launcher's unit");
			return;
		}
		if Instant::now() >= deadline {
			tracing::warn!(unit = %from, scope = %unit, "session daemon's scope did not take it");
			return;
		}
		std::thread::sleep(Duration::from_millis(10));
	}
}

/// Asks the user's service manager to start the scope `unit` with process
/// `pid` in it. With `survive_oom` the scope goes on when the kernel kills
/// one of its processes for memory; systemd's default stops it, and so the
/// daemon and every pane, over one program.
fn start_scope(unit: &str, pid: u32, survive_oom: bool) -> io::Result<Output> {
	let mut call = Command::new("busctl");
	call
		.env("XDG_RUNTIME_DIR", stencil_os::user::runtime_dir())
		.args([
			"--user",
			"--timeout=5s",
			"call",
			"org.freedesktop.systemd1",
			"/org/freedesktop/systemd1",
			"org.freedesktop.systemd1.Manager",
			"StartTransientUnit",
			"ssa(sv)a(sa(sv))",
		])
		.arg(unit)
		.arg("fail");
	if survive_oom {
		call.args(["5", "OOMPolicy", "s", "continue"]);
	} else {
		call.arg("4");
	}
	call
		.args(["PIDs", "au", "1"])
		.arg(pid.to_string())
		.args(["Slice", "s", "app.slice"])
		.args(["Description", "s", "Tern session daemon"])
		.args(["CollectMode", "s", "inactive-or-failed", "0"])
		.stdin(Stdio::null())
		.output()
}

/// This process's cgroup, as systemd tracks it ([`systemd_cgroup`]).
fn own_cgroup() -> Option<String> {
	let cgroups = std::fs::read_to_string("/proc/self/cgroup").ok()?;
	systemd_cgroup(&cgroups).map(str::to_owned)
}

/// The cgroup systemd tracks a process in, from that process's
/// `/proc/PID/cgroup` text `cgroups`: the legacy `name=systemd` hierarchy's
/// path where there is one (cgroup v1), else the unified hierarchy's
/// (`0::PATH`).
fn systemd_cgroup(cgroups: &str) -> Option<&str> {
	cgroups
		.lines()
		.find_map(|line| line.split_once(":name=systemd:").map(|(_, path)| path))
		.or_else(|| cgroups.lines().find_map(|line| line.strip_prefix("0::")))
}

/// Whether a daemon in cgroup `path` moves to a scope of its own: it is in
/// a unit of a user's service manager (below `user@UID.service`) that a
/// launcher made, a scope or an `app-` unit, and not yet in its own. A
/// service of the user's own (`tern-daemon.service`) whose main process it
/// may be, and anything outside a user's manager (an SSH login's
/// `session-N.scope`, which that manager may not move), stay.
fn leaves(path: &str) -> bool {
	let Some((parent, unit)) = path.rsplit_once('/') else {
		return false;
	};
	parent
		.split('/')
		.any(|part| part.starts_with("user@") && part.ends_with(".service"))
		&& !unit.starts_with(SCOPE)
		&& (unit.ends_with(".scope") || unit.starts_with("app-"))
}

#[cfg(test)]
mod tests {
	use super::*;

	const USER: &str = "/user.slice/user-1000.slice/user@1000.service";

	#[test]
	fn launcher_units_are_left_and_the_daemons_own_or_others_kept() {
		let at = |unit: &str| format!("{USER}/app.slice/{unit}");
		// KDE Plasma's desktop launch, GNOME's, a login's autostart and a
		// terminal tab's scope are a launcher's.
		assert!(leaves(&at("app-so.stencil.tern@0f3c3b1e.service")));
		assert!(leaves(&at("app-gnome-so.stencil.tern-4312.scope")));
		assert!(leaves(&at("app-so.stencil.tern.login@autostart.service")));
		assert!(leaves(&format!(
			"{USER}/app.slice/app-org.gnome.Terminal.slice/vte-spawn-1c2d.scope"
		)));
		// Its own scope (an upgrade in place runs on in it), a service of
		// the user's own and an SSH login's scope stay.
		assert!(!leaves(&at("app-so.stencil.tern.daemon-4312.scope")));
		assert!(!leaves(&at("tern-daemon.service")));
		assert!(!leaves("/user.slice/user-1000.slice/session-5.scope"));
		assert!(!leaves("/"));
	}

	#[test]
	fn the_cgroup_systemd_tracks_reads_from_either_hierarchy() {
		let unified = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/a.scope\n";
		assert_eq!(
			systemd_cgroup(unified),
			Some("/user.slice/user-1000.slice/user@1000.service/app.slice/a.scope")
		);
		let legacy = "12:cpu,cpuacct:/user.slice\n1:name=systemd:/user.slice/user-1000.slice/user@\
		              1000.service/app.slice/b.scope\n0::/\n";
		assert_eq!(
			systemd_cgroup(legacy),
			Some("/user.slice/user-1000.slice/user@1000.service/app.slice/b.scope")
		);
		assert_eq!(systemd_cgroup("12:cpu:/\n"), None);
	}
}
