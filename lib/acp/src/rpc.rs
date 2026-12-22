//! The agent's process and the NDJSON JSON-RPC between us: one JSON object
//! per line each way, over its stdin and stdout.
//!
//! [`spawn`] starts the agent and three I/O tasks: a writer that sends what
//! [`Connection::request`], [`Connection::notify`] and
//! [`Connection::respond`] queue, in order; a reader that sorts stdout's
//! lines into [`Incoming`] messages; and one that keeps the last lines of
//! stderr. Every message the reader queues calls the [`Wake`], and
//! [`Connection::take`] drains them on the caller's thread. Every line read
//! and written is recorded ([`traffic`](crate::traffic),
//! [`Connection::traffic_since`]), and wakes the caller too while a
//! [`traffic::Watch`] lives. Dropping the connection closes stdin and kills
//! the agent if it is still there after [`GRACE`].
//!
//! The agent is kept out of the signals of the terminal its caller runs in:
//! a closing pane hangs up on the caller, which then closes the session and
//! stops the agent itself.

use std::{
	collections::VecDeque,
	io,
	process::{Command, ExitStatus, Stdio},
	sync::{
		Arc,
		atomic::{AtomicU64, Ordering},
	},
	time::Duration,
};

use flume::{Receiver, Sender};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use stencil_os::process::{read_lines, reap};
use stencil_thread::{Qos, Wake};
use tokio::{
	io::AsyncWriteExt as _,
	process::{Child, ChildStderr, ChildStdin, ChildStdout},
};

use crate::traffic::{self, Direction, Recorder};

/// How long a dropped agent gets to exit after its stdin closes, and an agent
/// that closed its stdout gets before it is killed.
pub const GRACE: Duration = Duration::from_secs(3);

/// The stderr lines kept to say why an agent ended.
const STDERR_LINES: usize = 40;

/// How long the end waits for stderr's last lines once stdout closed: a
/// process the agent started may hold stderr open for longer.
const STDERR_SETTLE: Duration = Duration::from_secs(1);

/// The JSON-RPC version every message carries.
const JSONRPC: &str = "2.0";

/// A JSON-RPC error: what a request failed with, either way.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{message} ({code})")]
pub struct RpcError {
	/// One of the constants below, or the agent's own code.
	pub code:    i64,
	/// What went wrong, for people.
	pub message: String,
	/// More about it, as the sender gave it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub data:    Option<Value>,
}

impl RpcError {
	/// The agent needs the user to authenticate first.
	pub const AUTH_REQUIRED: i64 = -32000;
	/// Anything else that failed while handling the request.
	pub const INTERNAL: i64 = -32603;
	/// The params do not fit the method.
	pub const INVALID_PARAMS: i64 = -32602;
	/// The method is not known.
	pub const METHOD_NOT_FOUND: i64 = -32601;
	/// The request was withdrawn with `$/cancel_request`.
	pub const REQUEST_CANCELLED: i64 = -32800;
	/// A file or terminal that does not exist.
	pub const RESOURCE_NOT_FOUND: i64 = -32002;

	/// An error with `code` and `message` and no data.
	pub fn new(code: i64, message: impl Into<String>) -> Self {
		Self { code, message: message.into(), data: None }
	}
}

/// `params` as the request type `T`; `-32602` when they do not fit.
pub(crate) fn parse<T: serde::de::DeserializeOwned>(params: Value) -> Result<T, RpcError> {
	serde_json::from_value(params).map_err(|error| {
		RpcError::new(
			RpcError::INVALID_PARAMS,
			stencil_i18n::tr!("error.invalid_params", error = error.to_string()),
		)
	})
}

/// Why an agent could not be started.
#[derive(Debug, thiserror::Error)]
pub enum SpawnError {
	/// Its program did not start.
	#[error("{}", stencil_i18n::tr!("error.spawn", program = program.as_str(), source = source.to_string()))]
	Program {
		/// The program, as the command named it.
		program: String,
		/// What the system said.
		#[source]
		source:  io::Error,
	},
}

/// A message from the agent.
#[derive(Debug)]
pub enum Incoming {
	/// A request to answer with [`Connection::respond`].
	Request {
		/// Its id, as the agent wrote it, for the response.
		id:     Value,
		/// The method it calls.
		method: String,
		/// Its params (`null` when it had none).
		params: Value,
	},
	/// A notification.
	Notification {
		/// The method it calls.
		method: String,
		/// Its params (`null` when it had none).
		params: Value,
	},
	/// The answer to a [`Connection::request`].
	Response {
		/// The id [`Connection::request`] returned.
		id:     u64,
		/// Its `result`, or its `error`.
		result: Result<Value, RpcError>,
	},
	/// The agent closed its stdout: nothing more comes. The last message.
	Closed {
		/// How it exited, once it was reaped (`None` when that failed).
		status: Option<ExitStatus>,
		/// The last lines of its stderr.
		stderr: Vec<String>,
	},
}

/// A running agent and the JSON-RPC connection to it.
pub struct Connection {
	/// Lines for its stdin; the writer closes stdin once this goes.
	out:    Sender<Vec<u8>>,
	/// The id of the next request.
	next:   AtomicU64,
	/// What the I/O tasks hand over.
	shared: Arc<Shared>,
	/// Never sent on: disconnects once the reader is done reaping the agent
	/// after its stdout closed, which [`Connection::shutdown`] waits for when
	/// the reader took the agent first.
	reaped: Receiver<()>,
}

/// Shared with the I/O tasks.
struct Shared {
	/// Messages since the last [`Connection::take`].
	inbox:   Mutex<Vec<Incoming>>,
	/// The agent, until it is reaped (by the reader once stdout closed, or
	/// on shutdown or drop).
	child:   Mutex<Option<Child>>,
	/// The last [`STDERR_LINES`] lines of its stderr.
	stderr:  Mutex<VecDeque<String>>,
	/// The messages both ways.
	traffic: Recorder,
	/// Pokes the caller.
	wake:    Wake,
}

/// Starts the agent `command` with piped stdio; `wake` is called whenever a
/// message arrives or the agent ends.
///
/// On Unix the agent runs in its own session without the pane's controlling
/// terminal. On Linux it gets SIGTERM when the calling thread ends, so call
/// this from a thread that outlives the connection (the main one).
pub fn spawn(mut command: Command, wake: Wake) -> Result<Connection, SpawnError> {
	let program = command.get_program().to_string_lossy().into_owned();
	command
		.stdin(Stdio::piped())
		.stdout(Stdio::piped())
		.stderr(Stdio::piped());
	stencil_os::console::windowless(&mut command);
	#[cfg(unix)]
	detach(&mut command);
	let runtime = stencil_os::io(Qos::User);
	let _guard = runtime.enter();
	let mut child = tokio::process::Command::from(command)
		.spawn()
		.map_err(|source| SpawnError::Program { program: program.clone(), source })?;
	let (Some(stdin), Some(stdout), Some(stderr)) =
		(child.stdin.take(), child.stdout.take(), child.stderr.take())
	else {
		let _ = child.start_kill();
		stencil_os::io(Qos::Background).spawn(async move {
			let _ = child.wait().await;
		});
		let source = io::Error::other(stencil_i18n::tr!("error.missing_pipes").into_owned());
		return Err(SpawnError::Program { program, source });
	};
	tracing::debug!(pid = child.id(), program, "agent started");
	let shared = Arc::new(Shared {
		inbox: Mutex::default(),
		child: Mutex::new(Some(child)),
		stderr: Mutex::default(),
		traffic: Recorder::from_env(wake.clone()),
		wake,
	});
	let (out, lines) = flume::unbounded();
	let reaped = start_tasks(&shared, stdin, stdout, stderr, lines);
	Ok(Connection { out, next: AtomicU64::new(0), shared, reaped })
}

/// Lets the caller send `session/close` after a pane hangup. A new process
/// group alone would still be subject to the pane's job control (for example,
/// `stty` in a shell startup script would stop the group with SIGTTOU).
#[cfg(unix)]
fn detach(command: &mut Command) {
	stencil_os::process::in_new_session(command);
	#[cfg(target_os = "linux")]
	{
		use std::os::unix::process::CommandExt as _;
		/// What the agent gets when the spawning thread ends.
		const DEATH: libc::c_ulong = libc::SIGTERM as libc::c_ulong;
		let parent = std::process::id();
		let die_with_parent = move || {
			// SAFETY: `PR_SET_PDEATHSIG` takes the signal as its one argument
			// and only sets this process's death signal.
			if unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, DEATH) } != 0 {
				return Err(io::Error::last_os_error());
			}
			// The caller died before the death signal was set: it would
			// never come.
			if std::os::unix::process::parent_id() != parent {
				return Err(io::Error::from_raw_os_error(libc::ESRCH));
			}
			Ok(())
		};
		// SAFETY: the closure runs in the forked child before `exec` and
		// calls only async-signal-safe functions (`prctl`, `getppid`); it
		// neither allocates nor locks.
		unsafe { command.pre_exec(die_with_parent) };
	}
}

/// Starts the stderr, reader and writer tasks; the returned receiver
/// disconnects once the reader is done reaping the agent.
fn start_tasks(
	shared: &Arc<Shared>,
	stdin: ChildStdin,
	stdout: ChildStdout,
	stderr: ChildStderr,
	lines: Receiver<Vec<u8>>,
) -> Receiver<()> {
	// The stderr task drops `said` when stderr ends, which the reader
	// waits for (a while) before it reports the end.
	let (said, ended) = flume::bounded::<()>(0);
	// The reader drops `done` once it reaped the agent, which a shutdown
	// that found the agent taken waits for.
	let (done, reaped) = flume::bounded::<()>(0);
	let keeper = Arc::clone(shared);
	stencil_os::io(Qos::User).spawn(async move { keep_stderr(stderr, &keeper, said).await });
	let reader = Arc::clone(shared);
	stencil_os::io(Qos::User).spawn(async move { read(stdout, &reader, &ended, done).await });
	let writer = Arc::clone(shared);
	stencil_os::io(Qos::User).spawn(async move { write(stdin, &lines, &writer).await });
	reaped
}

impl Connection {
	/// Sends request `method` with `params`; its [`Incoming::Response`]
	/// carries the returned id. Ids count up from 0.
	pub fn request(&self, method: &str, params: &impl Serialize) -> u64 {
		let id = self.next.fetch_add(1, Ordering::Relaxed);
		self.send(&Outgoing { jsonrpc: JSONRPC, id: Some(id), method, params });
		id
	}

	/// Sends notification `method` with `params`.
	pub fn notify(&self, method: &str, params: &impl Serialize) {
		self.send(&Outgoing { jsonrpc: JSONRPC, id: None, method, params });
	}

	/// Answers the agent's request `id` with `result`.
	pub fn respond(&self, id: Value, result: Result<Value, RpcError>) {
		let outcome = match &result {
			Ok(value) => Outcome::Result(value),
			Err(error) => Outcome::Error(error),
		};
		self.send(&Reply { jsonrpc: JSONRPC, id: &id, outcome });
	}

	/// The messages since the last call, in the order the agent wrote them;
	/// [`Incoming::Closed`] comes last, once.
	pub fn take(&self) -> Vec<Incoming> {
		std::mem::take(&mut *self.shared.inbox.lock())
	}

	/// The last lines of the agent's stderr, oldest first.
	pub fn stderr_tail(&self) -> Vec<String> {
		self.shared.stderr.lock().iter().cloned().collect()
	}

	/// The kept messages (the last [`traffic::CAPACITY`] both ways) recorded
	/// after number `after`, oldest first, and the number of the newest;
	/// `after` 0 gets all of them.
	pub fn traffic_since(&self, after: u64) -> (Vec<traffic::Message>, u64) {
		self.shared.traffic.since(after)
	}

	/// Wakes the caller on every recorded message until the guard drops.
	pub fn watch_traffic(&self) -> traffic::Watch {
		self.shared.traffic.watch()
	}

	/// Queues `message` for the writer.
	fn send(&self, message: &impl Serialize) {
		match serde_json::to_vec(message) {
			// The writer is gone only once the agent's stdin broke; the
			// reader reports that end.
			Ok(line) => {
				let _ = self.out.send(line);
			},
			Err(error) => tracing::error!(%error, "couldn't encode a message for the agent"),
		}
	}
}

impl Connection {
	/// Closes the agent's stdin and waits up to [`GRACE`] for it to exit,
	/// then kills it: unlike drop, which reaps on a background I/O task, the
	/// agent is gone when this returns, also when the reader was already
	/// reaping it because it closed its stdout.
	pub fn shutdown(mut self) {
		// Swapping in a sender whose channel is already gone ends the writer,
		// which flushes what is queued and closes stdin.
		let (closed, _) = flume::bounded(0);
		drop(std::mem::replace(&mut self.out, closed));
		let child = self.shared.child.lock().take();
		if let Some(child) = child {
			let (done, waited) = flume::bounded(1);
			stencil_os::io(Qos::Background).spawn(async move {
				let _ = done.send_async(reap(child, GRACE).await.ok()).await;
			});
			let status = waited.recv().ok().flatten();
			tracing::debug!(?status, "agent shut down");
		} else {
			// Only the reader takes it while the connection lives: it closed
			// its stdout, and the reader kills it after `GRACE` at the latest,
			// then disconnects `reaped`.
			let _ = self.reaped.recv();
			tracing::debug!("agent shut down after the reader reaped it");
		}
	}
}

impl Drop for Connection {
	fn drop(&mut self) {
		// `out` goes right after this, so the writer sends what is queued and
		// closes stdin; a writer stuck on a full pipe is unstuck by the kill.
		let child = self.shared.child.lock().take();
		if let Some(child) = child {
			stencil_os::io(Qos::Background).spawn(reap(child, GRACE));
		}
	}
}

/// A request or notification on the wire.
#[derive(Serialize)]
struct Outgoing<'a, P> {
	/// Always [`JSONRPC`].
	jsonrpc: &'static str,
	/// The request id; `None` for a notification.
	#[serde(skip_serializing_if = "Option::is_none")]
	id:      Option<u64>,
	/// The method it calls.
	method:  &'a str,
	/// Its params.
	params:  &'a P,
}

/// A response on the wire.
#[derive(Serialize)]
struct Reply<'a> {
	/// Always [`JSONRPC`].
	jsonrpc: &'static str,
	/// The id of the request it answers.
	id:      &'a Value,
	/// `result` or `error`.
	#[serde(flatten)]
	outcome: Outcome<'a>,
}

/// How a [`Reply`] answers.
#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum Outcome<'a> {
	/// `"result": …`
	Result(&'a Value),
	/// `"error": {code, message, data?}`
	Error(&'a RpcError),
}

impl Shared {
	/// Queues `incoming` and wakes the caller.
	fn push(&self, incoming: Incoming) {
		self.inbox.lock().push(incoming);
		self.wake.wake();
	}
}

/// The writer task: records each queued line, then writes it and `\n`,
/// until the connection drops or stdin breaks; stdin closes when it returns.
async fn write(mut stdin: ChildStdin, lines: &Receiver<Vec<u8>>, shared: &Shared) {
	while let Ok(mut line) = lines.recv_async().await {
		// Parsed here, off the caller's thread, and dropped before the write.
		let message = serde_json::from_slice::<Value>(&line).ok();
		shared
			.traffic
			.record(Direction::Out, &line, message.as_ref());
		drop(message);
		line.push(b'\n');
		if stdin.write_all(&line).await.is_err() || stdin.flush().await.is_err() {
			// The reader reports the end.
			return;
		}
	}
}

/// The reader task: stdout's lines as messages, then the end; `reaped`
/// drops once the agent is reaped.
async fn read(
	stdout: ChildStdout,
	shared: &Shared,
	stderr_ended: &Receiver<()>,
	reaped: Sender<()>,
) {
	let result = read_lines(stdout, |line| {
		let text = line.trim_ascii();
		if text.is_empty() {
			return Ok(());
		}
		match serde_json::from_slice::<Value>(text) {
			Ok(message) => {
				shared.traffic.record(Direction::In, text, Some(&message));
				if let Some(incoming) = classify(message) {
					shared.push(incoming);
				}
			},
			Err(error) => {
				shared.traffic.record(Direction::In, text, None);
				tracing::warn!(%error, bytes = text.len(), "the agent printed a line that is not JSON");
			},
		}
		Ok(())
	})
	.await;
	if let Err(error) = result {
		tracing::warn!(%error, "couldn't read the agent's output");
	}
	// `None` when the connection shut down or dropped first and reaps it
	// itself.
	let child = shared.child.lock().take();
	let status = match child {
		Some(child) => {
			let (done, waited) = flume::bounded(1);
			stencil_os::io(Qos::Background).spawn(async move {
				let _ = done.send_async(reap(child, GRACE).await.ok()).await;
			});
			waited.recv_async().await.ok().flatten()
		},
		None => None,
	};
	// The agent is gone: a shutdown waiting on this reap may return.
	drop(reaped);
	let _ = tokio::time::timeout(STDERR_SETTLE, stderr_ended.recv_async()).await;
	let stderr = shared.stderr.lock().iter().cloned().collect();
	tracing::debug!(?status, "agent ended");
	shared.push(Incoming::Closed { status, stderr });
}

/// The stderr task: keeps the last [`STDERR_LINES`] lines; `said` drops
/// when stderr ends.
async fn keep_stderr(stderr: ChildStderr, shared: &Shared, said: Sender<()>) {
	let _ = read_lines(stderr, |line| {
		let text = String::from_utf8_lossy(line).trim_end().to_owned();
		let mut kept = shared.stderr.lock();
		if kept.len() == STDERR_LINES {
			kept.pop_front();
		}
		kept.push_back(text);
		Ok(())
	})
	.await;
	drop(said);
}

/// One JSON-RPC message as [`Incoming`]; `None` (with a warning) when it is
/// none of a request, a notification or a response to one of our requests.
fn classify(message: Value) -> Option<Incoming> {
	let Value::Object(mut fields) = message else {
		tracing::warn!("the agent sent a message that is not a JSON object");
		return None;
	};
	let method = match fields.remove("method") {
		None => None,
		Some(Value::String(method)) => Some(method),
		Some(_) => {
			tracing::warn!("the agent sent a message whose method is not a string");
			return None;
		},
	};
	let id = fields.remove("id");
	let params = fields.remove("params").unwrap_or(Value::Null);
	match (method, id) {
		(Some(method), Some(id)) => Some(Incoming::Request { id, method, params }),
		(Some(method), None) => Some(Incoming::Notification { method, params }),
		(None, Some(id)) => response(&id, &mut fields),
		(None, None) => {
			tracing::warn!("the agent sent a message with neither a method nor an id");
			None
		},
	}
}

/// A response to request `id` from its remaining `fields`.
fn response(id: &Value, fields: &mut Map<String, Value>) -> Option<Incoming> {
	let Some(id) = id.as_u64() else {
		tracing::warn!(%id, "the agent answered a request this client never sent");
		return None;
	};
	let result = match (fields.remove("error"), fields.remove("result")) {
		(Some(error), _) if !error.is_null() => {
			Err(RpcError::deserialize(&error).unwrap_or_else(|_| RpcError {
				code:    RpcError::INTERNAL,
				message: String::from(stencil_i18n::tr!("error.malformed")),
				data:    Some(error),
			}))
		},
		(_, Some(result)) => Ok(result),
		_ => {
			tracing::warn!(id, "the agent sent a response with neither a result nor an error");
			return None;
		},
	};
	Some(Incoming::Response { id, result })
}

#[cfg(all(test, unix))]
mod tests {
	use std::{thread, time::Instant};

	use super::*;

	const REAP_POLL: Duration = Duration::from_millis(20);

	#[test]
	fn shutdown_waits_for_the_reader_reaping_an_agent_that_closed_its_stdout() {
		// Says its pid on stderr, closes stdout and reads until stdin closes.
		let mut command = Command::new("sh");
		command.args(["-c", "echo $$ >&2; exec >&-; read -r line; exec sleep 0.05"]);
		let conn = spawn(command, Wake::Noop).unwrap();
		let deadline = Instant::now() + Duration::from_secs(10);
		let pid = loop {
			let said = conn.stderr_tail();
			if let Some(pid) = said.first().and_then(|line| line.parse::<u32>().ok()) {
				break pid;
			}
			assert!(Instant::now() < deadline, "the agent never said its pid");
			thread::sleep(REAP_POLL);
		};
		// The reader takes the agent once stdout closes and reaps it once
		// shutdown closes its stdin.
		while conn.shared.child.lock().is_some() {
			assert!(Instant::now() < deadline, "the reader never took the agent");
			thread::sleep(REAP_POLL);
		}
		conn.shutdown();
		assert!(!stencil_os::process::alive(pid), "shutdown returned while the agent still ran");
	}

	#[test]
	fn the_agent_leads_a_process_group_of_its_own() {
		let mut command = Command::new("sh");
		command.args(["-c", "exec cat"]);
		let conn = spawn(command, Wake::Noop).unwrap();
		let pid = conn
			.shared
			.child
			.lock()
			.as_ref()
			.map(|child| libc::pid_t::try_from(child.id().unwrap()).unwrap())
			.expect("the agent runs");
		// SAFETY: `getpgid` only reads the group of our own unreaped child.
		let group = unsafe { libc::getpgid(pid) };
		// SAFETY: as above, for this process.
		let ours = unsafe { libc::getpgid(0) };
		conn.shutdown();
		assert_eq!(group, pid, "the agent leads its own group");
		assert_ne!(group, ours, "the agent left the caller's group");
	}
}
