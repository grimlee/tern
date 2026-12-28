//! World commands for remote hosts (see `world`).
//!
//! Goldens have no remote machine: a host is played by a session daemon
//! running in this process on a private socket (`remote loopback`),
//! attached through the same client a network connection yields — its
//! panes, directory listings and published structure take the real path —
//! and link states it never goes through are set directly.

use std::{fmt, str::FromStr, time::Duration};

use stencil_harness::{CommandError, Settle};
use stencil_window::grammar::{self, Arg, Grammar};

use super::{Tern, hosts, world};
#[cfg(hosts)]
use crate::daemon::remote::{SetupEvent, SetupStep};
use crate::{
	daemon::{
		identity::{Hop, Identity, Method},
		remote::Service,
	},
	session::hosts::{HostId, HostState},
};

/// Settle after a command (ms).
const SETTLED_MS: f64 = 450.0;
/// Real time for output already on its way from an in-process daemon to
/// land before `remote hold` holds the rest.
const IN_FLIGHT: Duration = Duration::from_millis(300);

/// A remote-host world command.
#[derive(Clone, Debug, PartialEq, Eq, Grammar)]
pub enum Remote {
	/// Attaches an in-process daemon as a host and shows its session.
	///
	/// The address is `user@name`; the host's first shell moves to the
	/// window's directory, and the command ends once it drew its prompt
	/// there.
	#[op("remote loopback {address}")]
	Loopback(String),
	/// Shows a host in a link state.
	#[op("remote state {name} {state...}")]
	State(String, Link),
	/// Sets a host's identity chain to one hop.
	#[op("remote identity {name} {principal} {method} {from} {user}")]
	Identity {
		/// The host.
		name:      String,
		/// Who the hop is (`can@github`).
		principal: String,
		/// How it proved it.
		method:    Via,
		/// The machine it came from.
		from:      String,
		/// The user it acts as on the host.
		user:      String,
	},
	/// Sets which Tern service a host runs.
	///
	/// A version is a packaged build of a user's own service, which takes
	/// updates over the link, or of the system service (`kind`); `old` is
	/// one from before services said. Settings › Hosts offers Update when
	/// it is older than this Tern (whenever it can update it, in a
	/// development build).
	#[op("remote service {name} {build} [{kind}]")]
	Service {
		/// The host.
		name:  String,
		/// What it runs.
		build: Build,
		/// The system service rather than a user's own.
		kind:  Option<Kind>,
	},
	/// Opens the Add remote host dialog, filled in with the address.
	#[op("remote add [{address}]")]
	Add(Option<String>),
	/// Stages a host the Add remote host dialog waits on.
	///
	/// It is connecting or, with a fingerprint, waiting for its key to be
	/// trusted.
	#[op("remote stage {address} [{fingerprint}]")]
	Stage(String, Option<String>),
	/// Stages a disconnected saved host for the switcher in a headless run.
	#[op("remote saved {address} [{name}]")]
	Saved(String, Option<String>),
	/// Sets the Add remote host dialog's tailnet peers.
	#[op("remote peers {names...}")]
	Peers(Names),
	/// Sets the Add remote host dialog's `~/.ssh/config` hosts.
	#[op("remote ssh-hosts {aliases...}")]
	SshHosts(Names),
	/// Sets a host up over SSH in the Add remote host dialog.
	///
	/// No engine is behind it: `remote setup-step` and `remote setup-fail`
	/// move it along.
	#[cfg(hosts)]
	#[op("remote setup {destination}")]
	Setup(String),
	/// Moves the dialog's setup to a step, with a note when one is given.
	#[cfg(hosts)]
	#[op("remote setup-step {step} {note...}")]
	Step(SetupStep, String),
	/// Fails the dialog's setup at a step.
	///
	/// `terminal` after the error: ssh needs one to ask a password.
	#[cfg(hosts)]
	#[op("remote setup-fail {step} {failure...}")]
	Fail(SetupStep, Failure),
	/// Marks a failed host as one a setup over SSH may fix.
	///
	/// The host is one `remote stage` staged and `remote state … failed`
	/// failed: the dialog offers the setup.
	#[cfg(hosts)]
	#[op("remote setup-offer {name}")]
	Offer(String),
	/// Opens a host's popover, the current host's without a name.
	#[op("remote popover [{name}]")]
	Popover(Option<String>),
	/// Opens the palette's Hosts scope.
	#[op("remote hosts")]
	Hosts,
	/// Switches to a host.
	#[op("remote switch {name}")]
	Switch(String),
	/// Disconnects a host.
	#[op("remote disconnect {name}")]
	Disconnect(String),
	/// Pairs with a host at an address that refuses the code.
	///
	/// The host is added as a scanned code adds it, then fails as a
	/// computer refusing the code fails it: the toast says what to do.
	#[op("remote pair-refused {address}")]
	PairRefused(String),
	/// The phone's scanner reads a pairing code for `user@name` (a sample
	/// host key) whose code has `left` seconds to go (`0`: the link does not
	/// say), without a camera: the confirm card shows.
	#[op("remote scan-code {address} {left}")]
	ScanCode(String, u64),
	/// Opens the scanner (headless, its camera is unsupported and says so).
	#[op("remote scan")]
	Scan,
	/// Sets a host's link round trip, in milliseconds, as its panes see it.
	///
	/// Predictive echo guesses above 30 ms and underlines its guesses above
	/// 80 ms.
	#[op("remote rtt {name} {ms}")]
	Rtt(String, u64),
	/// Has a host's machine share saved hosts at these addresses, as its
	/// daemon would say them: Settings › Hosts offers those not saved here.
	#[op("remote shares {name} {addresses...}")]
	Shares(String, Names),
	/// Gives a host back its link's own round trip.
	#[op("remote rtt {name} off")]
	RttOff(String),
	/// Holds back a host's output, as if the link stalled.
	///
	/// Output already on its way lands first; the echo of what is typed next
	/// is still on its way.
	#[op("remote hold {name}")]
	Hold(String),
	/// Lets a held host's output through; the command ends once the screens
	/// took what it held.
	#[op("remote release {name}")]
	Release(String),
	/// Waits until no host is connecting: every attempt under way attached
	/// or failed.
	#[op("remote wait")]
	Wait,
	/// Attaches someone from another machine to the current session's host.
	///
	/// They come from machine `<name>` as `<identity>` (a tailnet login,
	/// `alice@github`), as another window there would: presence shows
	/// them.
	#[op("remote peer-join {name} {identity}")]
	PeerJoin(String, String),
	/// Detaches the people attached from a machine.
	#[op("remote peer-leave {name}")]
	PeerLeave(String),
	/// Starts a session called `session` (a shell) for window key `window`
	/// of the host `remote loopback` attached last, which no window shows:
	/// it runs there kept, as the sessions of a window that quit do.
	#[op("remote kept-session {window} {session}")]
	KeptSession(String, String),
	/// Offers a host's running windows as connecting with Add remote host
	/// does once it opened a new session there; the command ends once the
	/// picker shows them (it never does when no other window runs panes).
	#[op("remote offer-windows {name}")]
	OfferWindows(String),
}

/// A host's link state as `remote state` spells it ([`HostState`]).
#[derive(Clone, Debug, PartialEq, Eq, Grammar)]
pub enum Link {
	/// Attached and live.
	#[op("connected")]
	Connected,
	/// Connecting.
	#[op("connecting")]
	Connecting,
	/// Attached, but not answering for a few seconds.
	#[op("stalled")]
	Stalled,
	/// Reconnecting after this error (none: the network went away), with
	/// `in` the seconds to its next try.
	#[op("reconnecting [in {secs}] {error...}")]
	Reconnecting(Option<u32>, String),
	/// Disconnected by this error (none: the connection timed out).
	#[op("failed {error...}")]
	Failed(String),
	/// Waiting for its key, of this fingerprint, to be trusted.
	#[op("verify {fingerprint}")]
	Verify(String),
}

impl Link {
	/// The state it shows.
	fn state(&self) -> HostState {
		let or = |error: &str, none: &str| {
			if error.is_empty() {
				none.to_owned()
			} else {
				error.to_owned()
			}
		};
		match self {
			Self::Connected => HostState::Connected,
			Self::Connecting => HostState::Connecting,
			Self::Stalled => HostState::Stalled,
			Self::Reconnecting(_, error) => {
				HostState::Reconnecting { attempt: 2, error: or(error, "the network went away") }
			},
			Self::Failed(error) => HostState::Failed(or(error, "the connection timed out")),
			Self::Verify(print) => HostState::Verify(print.clone()),
		}
	}
}

/// How `remote identity`'s hop proved who it is ([`Method`], as scenarios
/// spell it).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Grammar)]
pub enum Via {
	/// The local user.
	#[op("local")]
	Local,
	/// An SSH key.
	#[op("ssh-key")]
	SshKey,
	/// A Tailscale login.
	#[op("tailscale")]
	Tailscale,
}

impl From<Via> for Method {
	fn from(via: Via) -> Self {
		match via {
			Via::Local => Self::Local,
			Via::SshKey => Self::SshKey,
			Via::Tailscale => Self::Tailscale,
		}
	}
}

/// The Tern service `remote service` says a host runs.
#[derive(Clone, Debug, PartialEq, Eq, Grammar)]
pub enum Build {
	/// One from before services said what they run.
	#[op("old")]
	Old,
	/// A packaged build of this version.
	#[op("{version}")]
	Version(String),
}

/// The system service `remote service` stages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Grammar)]
pub enum Kind {
	/// One that updates over the link, fetching the newest build itself.
	#[op("system")]
	System,
	/// One from before it updated over the link: Update runs `sudo tern
	/// remote update` in a tab there.
	#[op("system-sudo")]
	SystemSudo,
}

/// Names, a word each: the rest of a `remote peers` or `remote ssh-hosts`
/// line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Names(pub Vec<String>);

impl FromStr for Names {
	type Err = String;

	fn from_str(line: &str) -> Result<Self, String> {
		let tokens = grammar::tokenize(line)?;
		Ok(Self(tokens.into_iter().map(|t| t.text).collect()))
	}
}

/// The names separated by spaces, each quoted when it needs to be.
impl fmt::Display for Names {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		for (i, name) in self.0.iter().enumerate() {
			if i > 0 {
				f.write_str(" ")?;
			}
			grammar::word(f, name)?;
		}
		Ok(())
	}
}

impl Arg for Names {}

/// Why a setup failed: the rest of a `remote setup-fail` line, its last
/// word `terminal` when ssh needs a terminal to ask a password.
///
/// A flag after text no form can say, hence its own reading.
#[cfg(hosts)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
	/// Why, as one sentence.
	pub error:          String,
	/// `ssh` wanted to ask something only a terminal can.
	pub needs_terminal: bool,
}

#[cfg(hosts)]
impl FromStr for Failure {
	type Err = String;

	fn from_str(line: &str) -> Result<Self, String> {
		Self::from_rest(&grammar::tokenize(line)?)
	}
}

/// The error as one word, then `terminal` when ssh needs one.
#[cfg(hosts)]
impl fmt::Display for Failure {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		grammar::word(f, &self.error)?;
		if self.needs_terminal {
			f.write_str(" terminal")?;
		}
		Ok(())
	}
}

#[cfg(hosts)]
impl Arg for Failure {
	fn from_rest(tokens: &[grammar::Token]) -> Result<Self, String> {
		let (error, needs_terminal) = match tokens {
			[error @ .., last] if !error.is_empty() && !last.quoted && last.text == "terminal" => {
				(error, true)
			},
			error => (error, false),
		};
		if error.is_empty() {
			return Err(String::from("expected why it failed"));
		}
		let words: Vec<&str> = error.iter().map(|t| t.text.as_str()).collect();
		Ok(Self { error: words.join(" "), needs_terminal })
	}
}

impl Remote {
	/// Runs the command.
	///
	/// # Errors
	/// When a name matches no host, an address does not parse, or the
	/// in-process daemon does not answer.
	pub fn run(&self, app: &mut Tern) -> Result<Settle<Tern>, CommandError> {
		let failed = |e: String| CommandError::Failed(e);
		match self {
			Self::Loopback(address) => {
				let moving = loopback(app, address).map_err(failed)?;
				app.render();
				let done: fn(&Tern) -> bool = if moving { moved } else { world::ready };
				return Ok(Settle::Until { done, then: SETTLED_MS });
			},
			Self::State(name, link) => {
				let id = host(app, name)?;
				app.session.set_host_state(id, link.state());
				if let Link::Reconnecting(Some(secs), _) = link {
					app.session
						.set_host_retry(id, std::time::Duration::from_secs(u64::from(*secs)));
				}
			},
			Self::Identity { name, principal, method, from, user } => {
				let id = host(app, name)?;
				let hop = Hop {
					principal: principal.clone(),
					method:    (*method).into(),
					from:      from.clone(),
					host:      name.clone(),
					user:      user.clone(),
				};
				app.session
					.set_host_identity(id, Identity { hops: vec![hop] });
			},
			Self::Service { name, build, kind } => {
				let id = host(app, name)?;
				let service = match build {
					Build::Old => Service::default(),
					Build::Version(version) => Service {
						version: version.clone(),
						commit:  String::from("0123456789abcdef0123456789abcdef01234567"),
						target:  String::from("linux-x86_64"),
						system:  kind.is_some(),
						updates: kind.is_none(),
						fetches: *kind == Some(Kind::System),
						forward: true,
					},
				};
				app.session.set_host_service(id, service);
			},
			Self::Add(address) => {
				app.render();
				hosts::open_dialog(app, address.as_deref().unwrap_or_default());
				return Ok(Settle::After(SETTLED_MS));
			},
			Self::Stage(address, print) => {
				let id = app.session.stage_host(address).map_err(failed)?;
				if let Some(print) = print {
					app.session
						.set_host_state(id, HostState::Verify(print.clone()));
				}
				if !hosts::dialog_open(app) {
					hosts::open_dialog(app, address);
				}
				hosts::follow(app, id);
			},
			Self::Saved(address, name) => {
				if !app.session.is_ephemeral() {
					return Err(failed("saved host fixtures require a headless run".into()));
				}
				let spec = address
					.parse::<crate::daemon::remote::HostSpec>()
					.map_err(|error| failed(error.to_string()))?;
				app.hosts
					.saved
					.push(crate::daemon::remote::SavedHost { spec, name: name.clone() });
			},
			Self::Peers(Names(names)) => {
				let peers = names
					.iter()
					.map(|name| hosts::Peer {
						name:    name.clone(),
						address: format!("{name}:{}", crate::daemon::remote::DEFAULT_PORT),
						detail:  String::from("tailnet · Linux · online"),
					})
					.collect();
				hosts::set_peers(app, peers);
				return Ok(Settle::After(SETTLED_MS));
			},
			Self::SshHosts(Names(names)) => {
				hosts::set_ssh_hosts(app, names.clone());
				return Ok(Settle::After(SETTLED_MS));
			},
			#[cfg(hosts)]
			Self::Setup(destination) => hosts::stage_setup(app, destination),
			#[cfg(hosts)]
			Self::Step(step, note) => {
				let mut events = vec![SetupEvent::Step(*step)];
				if !note.is_empty() {
					events.push(SetupEvent::Note(note.clone()));
				}
				hosts::setup_events(app, events);
			},
			#[cfg(hosts)]
			Self::Fail(step, Failure { error, needs_terminal }) => {
				hosts::setup_events(app, vec![SetupEvent::Failed {
					step:           *step,
					error:          error.clone(),
					needs_terminal: *needs_terminal,
				}]);
			},
			#[cfg(hosts)]
			Self::Offer(name) => {
				let id = host(app, name)?;
				app.session.offer_setup(id);
				hosts::follow(app, id);
			},
			Self::Popover(name) => {
				app.render();
				let id = match name {
					Some(name) => host(app, name)?,
					None => app.session.current_host(),
				};
				let at = app.ui.viewport;
				hosts::open_popover(app, id, at.w * 0.5 - 170.0, 64.0);
				return Ok(Settle::After(SETTLED_MS));
			},
			Self::Hosts => {
				hosts::open_pick(app, hosts::Pick::Switch);
				return Ok(Settle::After(SETTLED_MS));
			},
			Self::Switch(name) => {
				let id = host(app, name)?;
				app.session.switch_host(id);
			},
			Self::Disconnect(name) => {
				let id = host(app, name)?;
				hosts::disconnect(app, id);
			},
			Self::PairRefused(address) => {
				let id = app.session.stage_host(address).map_err(failed)?;
				app.session.refuse_pairing(id);
			},
			Self::ScanCode(address, left) => {
				super::scan::stage_code(app, address, *left).map_err(failed)?;
				app.render();
			},
			Self::Scan => {
				super::scan::open(app);
				app.render();
			},
			Self::Rtt(name, ms) => {
				let id = host(app, name)?;
				app.session
					.set_host_rtt(id, Some(Duration::from_millis(*ms)));
			},
			Self::RttOff(name) => {
				let id = host(app, name)?;
				app.session.set_host_rtt(id, None);
			},
			Self::Shares(name, Names(addresses)) => {
				let id = host(app, name)?;
				let shared = addresses
					.iter()
					.map(|address| crate::daemon::wire::SharedHost {
						address: address.clone(),
						name:    None,
					})
					.collect();
				app.session.set_host_shared(id, shared);
			},
			Self::Hold(name) => {
				let id = host(app, name)?;
				app.session.hold_host(id, Some(IN_FLIGHT));
				app.render();
				return Ok(Settle::Until { done: holding, then: 100.0 });
			},
			Self::Release(name) => {
				let id = host(app, name)?;
				app.session.hold_host(id, None);
				// What arrived meanwhile woke nobody (its wake came while held):
				// apply it now, and let the screens take all of it before app
				// time moves on (when it lands shows: a guess judged, a blink).
				app.poll();
				app.render();
				return Ok(Settle::Until { done: caught_up, then: SETTLED_MS });
			},
			Self::Wait => return Ok(Settle::Until { done: dialed, then: SETTLED_MS }),
			Self::PeerJoin(name, identity) => peer_join(app, name, identity).map_err(failed)?,
			Self::PeerLeave(name) => peer_leave(app, name).map_err(failed)?,
			Self::KeptSession(window, session) => {
				let socket = app
					.script
					.last_loopback()
					.ok_or_else(|| failed(String::from("no loopback host")))?;
				crate::daemon::script::Script::connect_in(&socket, window)
					.and_then(|mut script| {
						script.new_session(session, &crate::daemon::script::Launch::default())
					})
					.map_err(|e| failed(e.to_string()))?;
			},
			Self::OfferWindows(name) => {
				let id = host(app, name)?;
				super::picker::offer_host_windows(app, id);
				app.render();
				return Ok(Settle::Until { done: super::picker::is_open, then: SETTLED_MS });
			},
		}
		app.render();
		Ok(Settle::After(SETTLED_MS))
	}
}

/// Whether the holds `remote hold` asked for are in force.
fn holding(app: &Tern) -> bool {
	app.session.holds_in_force()
}

/// Whether no host's connection attempt is under way.
fn dialed(app: &Tern) -> bool {
	app.session
		.hosts()
		.iter()
		.all(|h| h.link.state != HostState::Connecting)
}

/// Whether every pane's screen took the output that reached it: what a
/// released host held is on its screens.
fn caught_up(app: &Tern) -> bool {
	!app.session.backlogged()
}

/// Whether the loopback host's first shell ran the `cd` `remote loopback`
/// typed ([`world::ran`]) and every visible pane shows its prompt: until
/// then its directory, its screen and what follows from them (a new tab's
/// directory) are on their way.
fn moved(app: &Tern) -> bool {
	world::ran(app) && world::ready(app)
}

/// The host named `name`.
fn host(app: &Tern, name: &str) -> Result<HostId, CommandError> {
	app.session
		.hosts()
		.iter()
		.find(|h| h.name.eq_ignore_ascii_case(name))
		.map(|h| h.id)
		.ok_or_else(|| CommandError::Failed(format!("no host named “{name}”")))
}

/// Starts a session daemon in this process on a private socket, attaches
/// it as host `address` and moves its first shell to the window's
/// directory; whether it typed that move ([`world::ran`] tells when it is
/// done).
fn loopback(app: &mut Tern, address: &str) -> Result<bool, String> {
	use std::{
		sync::atomic::{AtomicUsize, Ordering},
		time::{Duration, Instant},
	};

	use crate::daemon::client::Client;

	/// Loopback daemons started by this process (their sockets differ).
	static STARTED: AtomicUsize = AtomicUsize::new(0);
	let n = STARTED.fetch_add(1, Ordering::Relaxed);
	let name = format!("tern-loopback-{}-{n}", std::process::id());
	let dir = std::env::temp_dir().join(&name);
	// An app's container (the iOS simulator's) lies deeper than a socket's
	// path may run: `/tmp` is short.
	#[cfg(unix)]
	let dir = if std::os::unix::net::SocketAddr::from_pathname(crate::daemon::private_socket(&dir))
		.is_err()
	{
		std::path::Path::new("/tmp").join(&name)
	} else {
		dir
	};
	std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
	let socket = crate::daemon::private_socket(&dir);
	app.script.keep_loopback(socket.clone(), dir);
	let path = socket.clone();
	stencil_thread::Builder::new("tern-loopback", stencil_thread::Qos::User)
		.spawn(move || {
			if let Err(error) = crate::daemon::serve(&path) {
				tracing::error!(path = %path.display(), error = %error, "loopback daemon failed");
			}
		})
		.map_err(|e| e.to_string())?;
	let deadline = Instant::now() + Duration::from_secs(3);
	let (client, welcome) = loop {
		match Client::connect_to(&socket) {
			Ok(attached) => break attached,
			Err(error) if Instant::now() >= deadline => {
				return Err(format!("the loopback daemon did not answer: {error}"));
			},
			Err(_) => std::thread::sleep(Duration::from_millis(5)),
		}
	};
	let start = app.session.focused().map(|p| p.dir.path.clone());
	let id = app.session.attach_client(address, client, welcome)?;
	let pane = app
		.session
		.tab()
		.filter(|t| crate::session::hosts::host_of(t.id) == id)
		.map(|t| t.focus);
	let (Some(dir), Some(pane)) = (start, pane) else {
		return Ok(false);
	};
	let quoted = crate::browse::shell_quote(&dir.to_string_lossy());
	// However long the shell takes to start: what follows (a new tab's
	// directory, the screen) must find it there.
	Ok(world::type_line(app, pane, &format!("cd {quoted} && clear"), true))
}

/// Stages a client attached to the current session's host from machine
/// `from` as tailnet login `identity`, acting as the host's user, since now
/// on the session's clock (pinned in goldens, as the popover's "since"
/// reads it); its connection id follows the peers already there.
fn peer_join(app: &mut Tern, from: &str, identity: &str) -> Result<(), String> {
	use crate::daemon::wire::{ClientInfo, ClientKind};

	let id = app.session.current_host();
	let host = app.session.host(id).ok_or("no current host")?;
	let user = match &host.link.identity {
		Some(chain) => chain.acting().user.clone(),
		None => identity.split('@').next().unwrap_or(identity).to_owned(),
	};
	let hop = Hop::new(identity, Method::Tailscale, from, &host.name, &user);
	let conn = 1000 + u64::try_from(app.session.peers(id).len()).unwrap_or(0);
	let since = u64::try_from(stencil_time::clock::now().as_millisecond()).unwrap_or_default();
	app.session.stage_peer(id, ClientInfo {
		conn,
		identity: Identity { hops: vec![hop] },
		kind: ClientKind::Remote,
		since,
		window: Some(app.session.window_key().to_owned()),
		controls: false,
	});
	Ok(())
}

/// Detaches the staged clients from machine `from`.
fn peer_leave(app: &mut Tern, from: &str) -> Result<(), String> {
	let id = app.session.current_host();
	app.session
		.drop_peer(id, from)
		.ok_or_else(|| format!("nobody from “{from}” is attached"))
}

#[cfg(all(test, hosts))]
mod tests {
	use super::*;

	#[test]
	fn setup_commands_parse_and_print_back() {
		let failed = "remote setup-fail login Permission denied (publickey,password) terminal";
		assert_eq!(
			failed.parse::<Remote>(),
			Ok(Remote::Fail(SetupStep::Login, Failure {
				error:          String::from("Permission denied (publickey,password)"),
				needs_terminal: true,
			}))
		);
		assert_eq!(
			"remote setup-fail install no space left".parse::<Remote>(),
			Ok(Remote::Fail(SetupStep::Install, Failure {
				error:          String::from("no space left"),
				needs_terminal: false,
			})),
			"without the flag ssh needs no terminal"
		);
		assert!("remote setup-fail login".parse::<Remote>().is_err(), "a failure says why");
		assert!("remote setup-step reboot".parse::<Remote>().is_err(), "no such step");
		for line in [
			"remote ssh-hosts spark pi",
			"remote setup can@spark",
			"remote setup-step inspect",
			"remote setup-step install Downloading Tern 0.5.1 on spark…",
			"remote setup-fail login Permission denied terminal",
			"remote setup-offer spark",
			"remote service spark 0.5.1",
			"remote service spark 0.5.1 system",
			"remote service spark old",
			"remote state devbox failed the connection timed out after 30 s",
			"remote rtt devbox off",
			"remote add",
		] {
			let command: Remote = line.parse().expect(line);
			assert_eq!(command.to_string().parse::<Remote>(), Ok(command), "{line}");
		}
	}
}
