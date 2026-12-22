//! `tern ctl` in a pane of the session daemon: the window showing the pane
//! runs its commands.
//!
//! The daemon relays each line
//! ([`Request::Control`](super::wire::Request::Control); see the
//! [module docs](super#control-relay)), so `tern ctl "css reload"` restyles
//! the window it is typed in. Outside a daemon pane, and with `--control`,
//! `tern ctl` reaches a control endpoint as every app's does
//! (`stencil_harness::cli`).

use std::{fmt, io, path::PathBuf};

use stencil_harness::control::{Channel, Source};

use super::{
	client::Client,
	identity::PANE_SOCKET_ENV,
	script,
	wire::{CONTROL_LEVEL, ClientKind},
};

/// The control source of `tern ctl` in a daemon pane
/// (`#[app(control_sources)]`): its window adds the relayed lines as it
/// attaches.
pub const PANE: Source = Source { name: "pane", route: channel };

/// Where a bare `tern ctl` goes ([`PANE`]'s route): in a daemon pane
/// (`$TERN_PANE_SOCKET`), the window showing it; elsewhere `None` (the
/// `tern serve` socket).
fn channel() -> Option<io::Result<Box<dyn Channel>>> {
	let socket = std::env::var_os(PANE_SOCKET_ENV).filter(|s| !s.is_empty())?;
	Some(Relay::connect(PathBuf::from(socket)).map(|relay| -> Box<dyn Channel> { Box::new(relay) }))
}

/// The pane's daemon, relaying each line to the window of the pane's
/// window key.
struct Relay {
	/// The daemon's socket.
	socket: PathBuf,
	/// The connection, as a script of the pane's window.
	client: Client,
}

impl Relay {
	/// Connects to the daemon on `socket` for the pane's window.
	///
	/// # Errors
	/// No daemon answers there, or it is a build that relays no control
	/// lines.
	fn connect(socket: PathBuf) -> io::Result<Self> {
		let at = socket.display();
		let (client, welcome) = Client::connect_as(&socket, ClientKind::Cli, &script::window())
			.map_err(|e| io::Error::new(e.kind(), format!("no session daemon on {at}: {e}")))?;
		if welcome.version < CONTROL_LEVEL {
			return Err(io::Error::new(
				io::ErrorKind::Unsupported,
				format!(
					"the session daemon on {at} predates `tern ctl` in panes: run Restart session \
					 daemon from the palette, or pass --control"
				),
			));
		}
		Ok(Self { socket, client })
	}
}

impl fmt::Display for Relay {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "the session daemon on {}", self.socket.display())
	}
}

impl Channel for Relay {
	fn send(&mut self, line: &str) -> io::Result<String> {
		self.client.control(line, None)
	}
}
