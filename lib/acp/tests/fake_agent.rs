//! A [`Client`] against a scripted agent: this test binary re-run with
//! `ACP_FAKE=1`, which then plays [`fake_agent_main`].

use std::{
	collections::VecDeque,
	io::{self, BufRead as _, Write as _},
	path::Path,
	process::Command,
	time::{Duration, Instant},
};

use serde_json::{Value, json};
use stencil_acp::{Client, Event, acp};

/// How long the whole exchange may take.
const DEADLINE: Duration = Duration::from_secs(60);

/// The file the fake reads a line of, in the session's directory.
const NOTES: &str = "notes.txt";

/// A shell startup step like Prezto's: changing terminal settings must not
/// stop an agent or a host command. Finding any controlling tty is a failure.
const PANE_TTY_PROBE: &str = "if (: </dev/tty) 2>/dev/null; then stty -ixon </dev/tty; exit 1; fi";

#[cfg(unix)]
#[test]
fn prompt_turn_in_a_pane_pty() {
	use std::{
		fs::File,
		os::{
			fd::{FromRawFd as _, OwnedFd},
			unix::process::CommandExt as _,
		},
		ptr,
	};

	if std::env::var_os("ACP_TEST_PANE_PTY").is_some() {
		File::open("/dev/tty").expect("the client has a controlling terminal");
		prompt_turn();
		return;
	}

	let (mut master, mut slave) = (-1, -1);
	// SAFETY: both out-pointers are valid; no name, attributes or size are
	// requested.
	let opened = unsafe {
		libc::openpty(
			&raw mut master,
			&raw mut slave,
			ptr::null_mut(),
			ptr::null_mut(),
			ptr::null_mut(),
		)
	};
	assert_eq!(opened, 0, "openpty: {}", io::Error::last_os_error());
	// SAFETY: both descriptors were opened by openpty and are uniquely owned.
	let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
	for fd in [&master, &slave] {
		stencil_os::fd::set_on_exec(fd, stencil_os::fd::OnExec::Close).unwrap();
	}

	let mut client = Command::new(std::env::current_exe().unwrap());
	client
		.args(["--exact", "prompt_turn_in_a_pane_pty"])
		.env("ACP_TEST_PANE_PTY", "1")
		.stdin(slave);
	stencil_os::process::in_new_session(&mut client);
	// SAFETY: stdin has been set up as the open slave fd; ioctl only makes it
	// the controlling tty of the child session. The hook neither allocates nor
	// locks.
	unsafe {
		client.pre_exec(|| {
			#[cfg(any(target_os = "linux", target_os = "android"))]
			let controlling = libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY, 0);
			#[cfg(not(any(target_os = "linux", target_os = "android")))]
			let controlling = libc::ioctl(libc::STDIN_FILENO, libc::c_ulong::from(libc::TIOCSCTTY), 0);
			if controlling == -1 {
				return Err(io::Error::last_os_error());
			}
			Ok(())
		});
	}
	let output = client.output().expect("run the client under a pane PTY");
	assert!(
		output.status.success(),
		"client in a pane PTY:\n{}{}",
		String::from_utf8_lossy(&output.stdout),
		String::from_utf8_lossy(&output.stderr),
	);
}

/// The fake agent; returns at once unless this binary runs as one.
#[test]
fn fake_agent_main() {
	if std::env::var_os("ACP_FAKE").is_some_and(|fake| fake == "1") {
		Fake::new().run();
	}
}

/// The scripted turn: a file read, a terminal, a permission, then a chunk
/// echoing what the client answered, the end of the turn and the exit.
#[test]
fn prompt_turn() {
	let dir = tempfile::tempdir().expect("temp dir");
	std::fs::write(dir.path().join(NOTES), "one\ntwo\nthree\n").expect("notes");
	let mut command = Command::new(std::env::current_exe().expect("test binary"));
	command
		.args(["--exact", "fake_agent_main", "--nocapture"])
		.env("ACP_FAKE", "1");
	let (woke, wakes) = flume::unbounded();
	let wake = stencil_thread::Wake::Channel(woke);
	let client = Client::spawn(command, dir.path().to_path_buf(), wake).expect("spawn");
	let timeout = if std::env::var_os("ACP_TEST_PANE_PTY").is_some() {
		Duration::from_secs(3)
	} else {
		DEADLINE
	};
	let mut driver =
		Driver { client, wakes, deadline: Instant::now() + timeout, events: VecDeque::new() };

	let names = &acp::AGENT_METHOD_NAMES;
	let init = driver.client.request(
		names.initialize,
		&json!({
			"protocolVersion": 1,
			"clientCapabilities": {"fs": {"readTextFile": true, "writeTextFile": true}, "terminal": true},
		}),
	);
	driver.answer(init);
	let new = driver
		.client
		.request(names.session_new, &json!({"cwd": dir.path(), "mcpServers": []}));
	assert_eq!(driver.answer(new)["sessionId"], "s1");

	let prompt = driver.client.request(
		names.session_prompt,
		&json!({"sessionId": "s1", "prompt": [{"type": "text", "text": "go"}]}),
	);
	let mut tool_call = false;
	let mut options = Vec::new();
	let mut terminals = Vec::new();
	let mut chunk = None;
	let stop = loop {
		match driver.next() {
			Event::Update(update) => match update.update {
				acp::SessionUpdate::ToolCall(call) => tool_call = &*call.tool_call_id.0 == "t1",
				acp::SessionUpdate::AgentMessageChunk(acp::ContentChunk {
					content: acp::ContentBlock::Text(text),
					..
				}) => chunk = Some(text.text),
				other => panic!("unexpected update {other:?}"),
			},
			Event::Terminal { id } => terminals.push(id),
			Event::Permission { id, request } => {
				options = request
					.options
					.iter()
					.map(|option| option.option_id.0.to_string())
					.collect();
				driver
					.client
					.respond(id, Ok(json!({"outcome": {"outcome": "selected", "optionId": "allow"}})));
			},
			Event::Answer { id, result } if id == prompt => break result.expect("prompt answer"),
			other => panic!("unexpected event {other:?}"),
		}
	};
	assert_eq!(stop["stopReason"], "end_turn");
	assert!(tool_call, "the tool call arrives as an update");
	assert_eq!(options, ["allow", "reject"]);

	let terminal = terminals.first().expect("a terminal event");
	let view = driver.client.terminal(terminal).expect("the terminal");
	assert!(view.output.contains("hi"), "terminal output {:?}", view.output);
	assert_eq!((view.exit, view.running), (Some(0), false));

	let echo: Value = serde_json::from_str(&chunk.expect("a message chunk")).expect("echo");
	assert_eq!(echo["read"], "two\n", "the fs answer is line 2 only");
	assert!(
		echo["output"]
			.as_str()
			.is_some_and(|output| output.contains("hi")),
		"{echo}"
	);
	assert_eq!(echo["exitCode"], 0);
	assert_eq!(echo["outputExitCode"], 0);
	assert_eq!(echo["permission"], "allow");

	loop {
		match driver.next() {
			Event::Closed { status, stderr } => {
				assert!(status.is_some_and(|status| status.success()), "{status:?}: {stderr:?}");
				break;
			},
			Event::Terminal { .. } => {},
			other => panic!("unexpected event {other:?}"),
		}
	}
}

/// Polls a client, blocking on its wakes.
struct Driver {
	/// The client under test.
	client:   Client,
	/// One message per wake.
	wakes:    flume::Receiver<()>,
	/// When the test gives up.
	deadline: Instant,
	/// Polled events not handed out yet.
	events:   VecDeque<Event>,
}

impl Driver {
	/// The next event.
	fn next(&mut self) -> Event {
		loop {
			if let Some(event) = self.events.pop_front() {
				return event;
			}
			self.events.extend(self.client.poll());
			if self.events.is_empty() {
				let woke = self.wakes.recv_deadline(self.deadline);
				assert!(woke.is_ok(), "the fake stalled; its stderr: {:?}", self.client.stderr_tail());
			}
		}
	}

	/// The result of request `id`, which must come next.
	fn answer(&mut self, id: u64) -> Value {
		match self.next() {
			Event::Answer { id: answered, result } if answered == id => result.expect("answer"),
			other => panic!("expected the answer to {id}, got {other:?}"),
		}
	}
}

/// The fake agent's side: NDJSON on stdin and stdout.
struct Fake {
	/// Lines from the client.
	input:  io::Lines<io::StdinLock<'static>>,
	/// The id of the next request to the client.
	next:   u64,
	/// What this agent writes to.
	output: io::StdoutLock<'static>,
}

impl Fake {
	/// The fake on this process's stdio.
	fn new() -> Self {
		let mut output = io::stdout().lock();
		// Ends the line libtest may have started (`test fake_agent_main ...`)
		// so the first message stands on a line of its own.
		writeln!(output).expect("stdout");
		Self { input: io::stdin().lock().lines(), next: 0, output }
	}

	/// Plays the script until the turn ends.
	fn run(mut self) {
		let probe_pane_tty = std::env::var_os("ACP_TEST_PANE_PTY").is_some();
		if probe_pane_tty {
			assert!(
				Command::new("sh")
					.args(["-c", PANE_TTY_PROBE])
					.status()
					.unwrap()
					.success()
			);
		}
		let init = self.receive("initialize");
		self.send(&json!({"jsonrpc": "2.0", "id": init["id"], "result": {
			"protocolVersion": 1,
			"agentCapabilities": {},
			"authMethods": [],
		}}));
		let new = self.receive("session/new");
		let path = Path::new(new["params"]["cwd"].as_str().expect("cwd")).join(NOTES);
		self.send(&json!({"jsonrpc": "2.0", "id": new["id"], "result": {"sessionId": "s1"}}));

		let prompt = self.receive("session/prompt");
		self.update(&json!({
			"sessionUpdate": "tool_call",
			"toolCallId": "t1",
			"title": "Read notes.txt",
			"kind": "read",
			"status": "in_progress",
		}));
		let read = self.call(
			"fs/read_text_file",
			&json!({"sessionId": "s1", "path": path, "line": 2, "limit": 1}),
		);
		let command = if probe_pane_tty {
			json!({"sessionId": "s1", "command": format!("{PANE_TTY_PROBE}; echo hi")})
		} else {
			json!({"sessionId": "s1", "command": "echo", "args": ["hi"]})
		};
		let created = self.call("terminal/create", &command);
		let terminal = json!({"sessionId": "s1", "terminalId": created["terminalId"]});
		let exit = self.call("terminal/wait_for_exit", &terminal);
		let output = self.call("terminal/output", &terminal);
		let permission = self.call(
			"session/request_permission",
			&json!({
				"sessionId": "s1",
				"toolCall": {"toolCallId": "t1"},
				"options": [
					{"optionId": "allow", "name": "Allow", "kind": "allow_once"},
					{"optionId": "reject", "name": "Reject", "kind": "reject_once"},
				],
			}),
		);
		let echo = json!({
			"read": read["content"],
			"output": output["output"],
			"exitCode": exit["exitCode"],
			"outputExitCode": output["exitStatus"]["exitCode"],
			"permission": permission["outcome"]["optionId"],
		});
		self.update(&json!({
			"sessionUpdate": "agent_message_chunk",
			"content": {"type": "text", "text": echo.to_string()},
		}));
		self.send(
			&json!({"jsonrpc": "2.0", "id": prompt["id"], "result": {"stopReason": "end_turn"}}),
		);
	}

	/// The next message, which must be request `method`.
	fn receive(&mut self, method: &str) -> Value {
		let message = self.read();
		assert_eq!(message["method"], method, "{message}");
		message
	}

	/// Sends request `method` and waits for its result.
	fn call(&mut self, method: &str, params: &Value) -> Value {
		let id = self.next;
		self.next += 1;
		self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
		let message = self.read();
		assert_eq!(message["id"], id, "{message}");
		message
			.get("result")
			.cloned()
			.unwrap_or_else(|| panic!("{method} failed: {message}"))
	}

	/// Sends a `session/update`.
	fn update(&mut self, update: &Value) {
		self.send(&json!({
			"jsonrpc": "2.0",
			"method": "session/update",
			"params": {"sessionId": "s1", "update": update},
		}));
	}

	/// The next message from the client.
	fn read(&mut self) -> Value {
		let line = self
			.input
			.next()
			.expect("the client hung up")
			.expect("stdin");
		serde_json::from_str(&line).expect("a JSON line")
	}

	/// Writes `message` as one line.
	fn send(&mut self, message: &Value) {
		writeln!(self.output, "{message}")
			.and_then(|()| self.output.flush())
			.expect("stdout");
	}
}
