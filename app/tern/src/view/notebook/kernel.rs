//! A notebook block's kernel: started on the first run (or on open, per
//! the setting) off the UI thread, fed the cells to run, its events
//! applied to the cells they belong to.
//!
//! The interpreter is the block's own choice, else the setting's, else the
//! automatic one (`python::default_for`: the notebook folder's virtual
//! environment up the tree, the active one, `python3` on the login
//! environment's `PATH`). The kernel runs in the notebook's folder with the
//! user's login environment. Cells run before the kernel is up wait
//! (`[*]`) and go once it is. A kernel that dies restarts once by itself
//! with a toast quoting what it said; one that dies again stays dead
//! until a restart.

use std::{
	collections::HashMap,
	fmt::Write as _,
	path::{Path, PathBuf},
	sync::Arc,
};

use serde_json::{Value, json};
use stencil_i18n::tr;
use stencil_kit::{MenuItem, ToastLevel};
use stencil_math::Vec2;
#[cfg(desktop)]
use stencil_notebook::kernel::Kernel;
use stencil_notebook::{
	CellKind, MimeBundle,
	kernel::{
		Completions, Done, Engine, Event as KernelEvent, Execute, FigureFormat, Info, RequestId,
		Status, Variable,
	},
	python::Interpreter,
};
use stencil_ui::{Document, NodeId};
use stencil_window::system::{FileFilter, MessageBox, MessageKind};
use web_time::Instant;

use super::{
	Phase,
	io::{self, Ask},
	model::Run,
};
#[cfg(desktop)]
use crate::notebook::host;
use crate::{
	daemon::{
		client::{Client, HostKernel, NotebookSession},
		notebook::{NotebookReply, NotebookRequest, Running},
	},
	session::{
		Pane,
		hosts::{HostId, host_of, on_this_machine},
	},
	settings::notebook::FigureFormat as FigureSetting,
	view::{
		Tern, menus,
		pathask::{self, PathAsk, PathKind},
	},
};

/// Whether host `host`'s kernels run in this window's process: this
/// machine's, in a build that runs processes (not a browser tab or iOS).
pub const fn runs_here(host: HostId) -> bool {
	on_this_machine(host) && cfg!(desktop)
}

/// Why block `id`'s cells can't run, as a bar shows it (title, detail):
/// a phone or tablet's own notebook, or a host running an older Tern.
pub fn note(app: &Tern, id: u64) -> Option<(String, String)> {
	let host = host_of(id);
	if runs_here(host) {
		return None;
	}
	if on_this_machine(host) {
		return Some((
			tr!("blocks.notebook.this_device_can_t_run_python").into_owned(),
			tr!("blocks.notebook.open_the_notebook_from_a_remote_host_to_run").into_owned(),
		));
	}
	let client = app.session.screen_client(host)?;
	if client.runs_notebooks() {
		return None;
	}
	let name = app.session.host(host).map_or_else(
		|| tr!("blocks.notebook.the_host"),
		|h| std::borrow::Cow::Borrowed(h.name.as_str()),
	);
	let old = crate::view::hosts::too_old(&name, &tr!("blocks.notebook.run_notebooks_there"));
	Some((old.title, old.detail))
}

/// Why block `id`'s kernel can't start now ([`note`], or its host is not
/// connected), as one message.
fn cant_start(app: &Tern, id: u64) -> Option<String> {
	let host = host_of(id);
	if let Some((title, detail)) = note(app, id) {
		return Some(tr!(
			"blocks.notebook.title_detail",
			title = stencil_i18n::Arg::display(&title),
			detail = stencil_i18n::Arg::display(&detail)
		));
	}
	if runs_here(host) || app.session.screen_client(host).is_some() {
		return None;
	}
	let name = app.session.host(host).map_or_else(
		|| tr!("blocks.notebook.the_host"),
		|h| std::borrow::Cow::Borrowed(h.name.as_str()),
	);
	Some(tr!(
		"blocks.notebook.name_isn_t_connected_cells_run_there_once_it",
		name = stencil_i18n::Arg::display(&name)
	))
}

/// What the kernel chip shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chip {
	/// No kernel yet (it starts on the first run).
	NotStarted,
	/// Starting.
	Starting,
	/// Waiting for work.
	Idle,
	/// Running a cell.
	Busy,
	/// Gone (it died twice, or couldn't start).
	Dead,
}

/// What a restart goes on with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum After {
	/// Nothing.
	Nothing,
	/// Every output cleared.
	Clear,
	/// Every cell run.
	RunAll,
}

/// The kernel asking a cell for input (`input()`, `getpass()`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Input {
	/// The request asking.
	pub request:  RequestId,
	/// The cell it runs.
	pub cell:     u32,
	/// The prompt.
	pub prompt:   String,
	/// Whether to mask what is typed.
	pub password: bool,
}

/// A started kernel and the interpreter it runs.
#[cfg(desktop)]
type Started = Result<(Kernel, PathBuf), String>;

/// A kernel start in progress.
enum Starting {
	/// On a worker here.
	#[cfg(desktop)]
	Here(flume::Receiver<Started>),
	/// By the block's host's daemon (its `Started` answers).
	Host,
	/// By the block's host's daemon once its session's `Attach` is answered
	/// (the request then goes, unless a kernel parked there came back with
	/// the answer): sent sooner, it would read that answer as its kernel
	/// lost.
	Attach(NotebookRequest),
}

/// One block's kernel and what waits on it.
#[derive(Default)]
pub struct Runner {
	/// Changes whenever this kernel shuts down, invalidating waits for old runs.
	pub epoch:       u64,
	/// The kernel, once started.
	kernel:          Option<Box<dyn Engine>>,
	/// A start in progress.
	starting:        Option<Starting>,
	/// The kernel session with the block's host's daemon (blocks on
	/// other hosts).
	session:         Option<Arc<NotebookSession>>,
	/// Starts on the host given up on whose answers are still to come.
	stale:           u32,
	/// Where the interpreter picker opens once the list arrives, and the
	/// chip when a click on it asked (the chip toggles the picker).
	picking:         Option<(Vec2, Option<NodeId>)>,
	/// This machine's interpreter listing on a worker.
	#[cfg(desktop)]
	listing:         Option<flume::Receiver<Vec<Interpreter>>>,
	/// The interpreter the kernel runs (or is starting).
	pub python:      Option<PathBuf>,
	/// What the kernel reported about itself.
	pub info:        Option<Info>,
	/// Its last status.
	status:          Option<Status>,
	/// It died twice, or couldn't start: the reason.
	pub dead:        Option<String>,
	/// It died once and was restarted by itself.
	restarted:       bool,
	/// Cells to run once the kernel is up.
	waiting:         Vec<u32>,
	/// Execute requests by the cell they run.
	requests:        HashMap<RequestId, u32>,
	/// When the running request started (the kernel's `Started`).
	started:         HashMap<RequestId, Instant>,
	/// The kernel's question for input.
	pub input:       Option<Input>,
	/// The last completions (the side tools read them).
	pub completions: Option<(RequestId, Completions)>,
	/// Inspections answered since the side tools last took them: the
	/// request, found, and the help bundle.
	pub inspections: Vec<(RequestId, bool, MimeBundle)>,
	/// Cells asking for their next input (`set_next_input`, `%load`) since
	/// the view last applied them: the cell, the text, replace.
	pub set_inputs:  Vec<(u32, String, bool)>,
	/// The last variables listing.
	pub variables:   Option<(RequestId, Vec<Variable>)>,
	/// A variable's value shown on its own (the phone's Variables sheet
	/// pushes it): evaluated without a count or history.
	pub peek:        Option<Peek>,
	/// How many cell runs ended in an error (the phone plays the error
	/// haptic as it grows).
	pub failures:    u64,
}

/// A variable's value the kernel evaluates on its own ([`peek`]).
#[derive(Debug, Default)]
pub struct Peek {
	/// The request (`None`: no kernel runs).
	pub request: Option<RequestId>,
	/// The variable.
	pub name:    String,
	/// What it displayed as (a frame's HTML table, an array's text).
	pub outputs: stencil_notebook::outputs::Outputs,
	/// The kernel answered.
	pub done:    bool,
}

/// Asks block `id`'s kernel for variable `name`'s value as it displays (an
/// execute without a count, history or input), replacing the last ask; its
/// outputs land in [`Runner::peek`].
pub fn peek(app: &mut Tern, id: u64, name: &str) {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	else {
		return;
	};
	let request = view.kernel.kernel_mut().map(|kernel| {
		kernel.execute(name, Execute {
			silent:        false,
			store_history: false,
			allow_stdin:   false,
			stop_on_error: false,
		})
	});
	let done = request.is_none();
	view.kernel.peek = Some(Peek { request, name: name.to_owned(), done, ..Peek::default() });
}

impl Runner {
	/// Whether a kernel runs or starts.
	pub const fn started(&self) -> bool {
		self.kernel.is_some() || self.starting.is_some()
	}

	/// The kernel, once it runs (completion, inspection and variables
	/// requests go to it directly).
	pub fn kernel_mut(&mut self) -> Option<&mut (dyn Engine + 'static)> {
		self.kernel.as_deref_mut()
	}

	/// Whether something runs or waits.
	pub fn busy(&self) -> bool {
		self.starting.is_some()
			|| !self.waiting.is_empty()
			|| !self.requests.is_empty()
			|| self.status == Some(Status::Busy)
	}

	/// The kernel state shown in the toolbar.
	pub(super) fn chip_state(&self) -> Chip {
		if self.dead.is_some() {
			Chip::Dead
		} else if self.starting.is_some() {
			Chip::Starting
		} else if self.kernel.is_none() {
			Chip::NotStarted
		} else {
			match self.status {
				Some(Status::Busy) => Chip::Busy,
				Some(Status::Dead) => Chip::Dead,
				Some(Status::Starting) | None => Chip::Starting,
				Some(Status::Idle) => Chip::Idle,
			}
		}
	}

	/// What the chip shows: its state, label and title.
	pub fn chip(&self) -> (Chip, String, String) {
		let chip = self.chip_state();
		let label = self.info.as_ref().map_or_else(
			|| {
				self
					.python
					.as_deref()
					.and_then(Path::file_name)
					.map_or_else(|| String::from("Python"), |n| n.to_string_lossy().into_owned())
			},
			label,
		);
		let state = match chip {
			Chip::NotStarted => tr!("blocks.notebook.not_started_starts_on_the_first_run"),
			Chip::Starting => tr!("blocks.notebook.starting_2"),
			Chip::Idle => tr!("blocks.notebook.idle"),
			Chip::Busy => tr!("blocks.notebook.busy"),
			Chip::Dead => tr!("blocks.notebook.dead_restart_to_go_on"),
		};
		let mut title = tr!(
			"blocks.notebook.label_state",
			label = stencil_i18n::Arg::display(&label),
			state = stencil_i18n::Arg::display(&state)
		);
		if let Some(info) = &self.info {
			let _ = write!(title, "\n{}", info.executable.display());
		}
		if let Some(why) = &self.dead {
			let _ = write!(title, "\n{why}");
		}
		title.push_str(&tr!("blocks.notebook.click_to_change_the_interpreter"));
		(chip, label, title)
	}

	/// What `state` reports.
	pub fn state(&self) -> Value {
		let (chip, label, _) = self.chip();
		json!({
			"status": match chip {
				Chip::NotStarted => "not_started",
				Chip::Starting => "starting",
				Chip::Idle => "idle",
				Chip::Busy => "busy",
				Chip::Dead => "dead",
			},
			"label": label,
			"python": self.python.as_ref().map(|p| p.to_string_lossy().into_owned()),
			"version": self.info.as_ref().map(|i| i.version.clone()),
			"implementation": self.info.as_ref().map(|i| i.implementation.clone()),
			"env": self.info.as_ref().and_then(|i| i.env_name.clone()),
			"pid": self.info.as_ref().map(|i| i.pid),
			"waiting": self.waiting.len(),
			"running": self.requests.len(),
			"input": self.input.as_ref().map(|i| json!({ "prompt": i.prompt, "password": i.password })),
			"dead": self.dead,
		})
	}

	/// Ends the kernel (gracefully: off the UI thread here, a `Shutdown`
	/// to its host elsewhere) and forgets what waited on it.
	pub fn shutdown(&mut self) {
		self.epoch = self.epoch.wrapping_add(1);
		if let Some(kernel) = self.kernel.take() {
			tracing::info!(pid = ?kernel.pid(), "notebook kernel shutting down");
			#[cfg(desktop)]
			stencil_thread::Builder::new("notebook-kernel-stop", stencil_thread::Qos::Background)
				.spawn(move || kernel.shutdown())
				.ok();
			#[cfg(not(desktop))]
			kernel.shutdown();
		}
		if matches!(self.starting.take(), Some(Starting::Host)) {
			// Its `Started` still comes; the kernel it reports ends.
			if let Some(session) = &self.session {
				session.send(&NotebookRequest::Shutdown);
			}
			self.stale += 1;
		}
		self.status = None;
		self.info = None;
		self.waiting.clear();
		self.requests.clear();
		self.started.clear();
		self.input = None;
		self.peek = None;
	}
}

/// The chip's label for `info`: `Python 3.14.7 · .venv`.
fn label(info: &Info) -> String {
	let name = match info.implementation.as_str() {
		"" | "cpython" | "CPython" => "Python",
		other => other,
	};
	match &info.env_name {
		Some(env) => format!("{name} {} · {env}", info.version),
		None => format!("{name} {}", info.version),
	}
}

/// The interpreter block `id` asks for: its own (a path on its host), else
/// on this machine the setting's (`None`: the automatic choice).
fn chosen(app: &Tern, id: u64) -> Option<PathBuf> {
	let own = app
		.session
		.pane(id)
		.and_then(Pane::notebook)
		.and_then(|b| b.python.clone());
	if on_this_machine(host_of(id)) {
		own.or_else(|| app.session.settings.notebook.python.clone())
	} else {
		own
	}
}

/// Block `id`'s notebook folder (`~` on another host without one).
fn folder(app: &Tern, id: u64) -> PathBuf {
	app.session
		.pane(id)
		.and_then(Pane::notebook)
		.and_then(|b| b.path.parent().map(Path::to_path_buf))
		.filter(|d| !d.is_empty())
		.unwrap_or_else(|| {
			if on_this_machine(host_of(id)) {
				crate::session::home_dir()
			} else {
				PathBuf::from("~")
			}
		})
}

/// Starts block `id`'s kernel unless it runs or starts: here the
/// interpreter resolved, probed and spawned on a worker, elsewhere by its
/// host's daemon; [`poll`] takes it. A block whose host can't run it
/// gets the reason as a death.
pub fn start(app: &mut Tern, id: u64) {
	if app.session.pane(id).and_then(Pane::notebook).is_none()
		|| app
			.stage
			.registered::<crate::view::notebook::NotebookView>(id)
			.is_none_or(|v| v.kernel.started())
	{
		return;
	}
	let chosen = chosen(app, id);
	let figure_format = match app.session.settings.notebook.figure_format {
		FigureSetting::Png => FigureFormat::Png,
		FigureSetting::Retina => FigureFormat::Retina,
		FigureSetting::Svg => FigureFormat::Svg,
	};
	if let Some(why) = cant_start(app, id) {
		on_death(app, id, &why, false);
		return;
	}
	let cwd = folder(app, id);
	if runs_here(host_of(id)) {
		#[cfg(desktop)]
		start_here(app, id, chosen, cwd, figure_format);
	} else {
		start_on_host(app, id, chosen, &cwd, figure_format);
	}
}

/// Asks block `id`'s host's daemon to start its kernel in `cwd` on
/// `chosen`.
fn start_on_host(
	app: &mut Tern,
	id: u64,
	chosen: Option<PathBuf>,
	cwd: &Path,
	figure_format: FigureFormat,
) {
	let Tern { session, stage, .. } = app;
	let (Some(client), Some(view)) = (
		session.screen_client(host_of(id)),
		stage.registered_mut::<crate::view::notebook::NotebookView>(id),
	) else {
		return;
	};
	let kernel = Arc::clone(
		view
			.kernel
			.session
			.get_or_insert_with(|| Arc::new(client.notebook_session(id))),
	);
	view.kernel.dead = None;
	view.kernel.python.clone_from(&chosen);
	tracing::info!(id, python = ?chosen, cwd = %cwd.display(), "starting a notebook kernel on its host");
	let request = NotebookRequest::Start {
		block: id,
		nonce: client.nonce(),
		python: chosen.map(|p| p.to_string_lossy().into_owned()),
		dir: cwd.to_string_lossy().into_owned(),
		figure_format,
	};
	if kernel.attaching() {
		view.kernel.starting = Some(Starting::Attach(request));
	} else {
		kernel.send(&request);
		view.kernel.starting = Some(Starting::Host);
	}
}

/// Starts block `id`'s kernel on this machine, on a worker.
#[cfg(desktop)]
fn start_here(
	app: &mut Tern,
	id: u64,
	chosen: Option<PathBuf>,
	cwd: PathBuf,
	figure_format: FigureFormat,
) {
	let wake = app.notebooks.wake();
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	else {
		return;
	};
	let (tx, rx) = flume::bounded(1);
	view.kernel.starting = Some(Starting::Here(rx));
	view.kernel.dead = None;
	view.kernel.python.clone_from(&chosen);
	tracing::info!(id, python = ?chosen, cwd = %cwd.display(), "starting notebook kernel");
	let worker = move || {
		let started = host::start(chosen, &cwd, figure_format, wake.clone())
			.map(|(process, python)| (Kernel::from(process), python));
		let _ = tx.send(started);
		wake.wake();
	};
	if let Err(e) =
		stencil_thread::Builder::new("notebook-kernel-start", stencil_thread::Qos::User).spawn(worker)
	{
		view.kernel.starting = None;
		view.kernel.dead = Some(e.to_string());
	}
}

/// Runs the cells keyed `keys` of block `id`, in order: code cells go to
/// the kernel (started if it isn't), markdown cells render, raw cells stay.
pub fn run(app: &mut Tern, id: u64, keys: &[u32]) {
	let stop_on_error = app.session.settings.notebook.stop_on_error;
	let mut needs_start = false;
	{
		let Some(view) = app
			.stage
			.registered_mut::<crate::view::notebook::NotebookView>(id)
		else {
			return;
		};
		let Some(model) = &mut view.model else {
			return;
		};
		for &key in keys {
			let Some(cell) = model.get_mut(key) else {
				continue;
			};
			match cell.kind {
				CellKind::Markdown | CellKind::Raw => cell.rendered = true,
				CellKind::Code => {
					// A cell already waiting runs once.
					if cell.run != Run::Idle {
						continue;
					}
					cell.outputs.clear(false);
					cell.count = None;
					let empty = cell.source().trim().is_empty();
					if !empty {
						cell.run = Run::Queued;
						view.kernel.waiting.push(key);
					}
					model.changed = true;
				},
			}
		}
		if view.kernel.kernel.is_none() {
			needs_start = !view.kernel.waiting.is_empty();
			if view.kernel.dead.is_some() && needs_start {
				// A dead kernel starts over on a run.
				view.kernel.dead = None;
				view.kernel.restarted = false;
			}
		}
	}
	if needs_start {
		start(app, id);
	}
	send_waiting(app, id, stop_on_error);
}

/// Sends the cells waiting for block `id`'s kernel, once it is up.
fn send_waiting(app: &mut Tern, id: u64, stop_on_error: bool) {
	let record = app.session.settings.notebook.record_timing;
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	else {
		return;
	};
	let (Some(kernel), Some(model)) = (view.kernel.kernel.as_mut(), view.model.as_mut()) else {
		return;
	};
	for key in std::mem::take(&mut view.kernel.waiting) {
		let Some(cell) = model.get_mut(key) else {
			continue;
		};
		let code = cell.source();
		let request = kernel.execute(&code, Execute {
			silent: false,
			store_history: true,
			allow_stdin: true,
			stop_on_error,
		});
		if record {
			stamp(cell, "iopub.status.busy");
		}
		view.kernel.requests.insert(request, key);
	}
}

/// Records `metadata.execution.<what>` = now on `cell` (the record-timing
/// setting, as `JupyterLab` writes it).
fn stamp(cell: &mut super::model::Cell, what: &str) {
	let now = stencil_time::clock::now().to_string();
	let execution = cell
		.metadata
		.entry("execution")
		.or_insert_with(|| Value::Object(serde_json::Map::new()));
	if let Value::Object(map) = execution {
		map.insert(what.to_owned(), Value::String(now));
	}
}

/// Takes block `id`'s finished start and drains its kernel's events into
/// the cells; whether anything landed.
pub fn poll(app: &mut Tern, id: u64) -> bool {
	connect(app, id);
	let stop_on_error = app.session.settings.notebook.stop_on_error;
	let record = app.session.settings.notebook.record_timing;
	let mut landed = false;
	let mut died = None;
	let mut started_now = false;
	#[cfg(desktop)]
	listed(app, id);
	{
		let Tern { session, stage, .. } = &mut *app;
		let Some(view) = stage.registered_mut::<crate::view::notebook::NotebookView>(id) else {
			return false;
		};
		let host = session
			.host(host_of(id))
			.map_or("the host", |h| h.name.as_str());
		let replies = view.kernel.session.as_ref().map_or_default(|s| s.take());
		for reply in replies {
			match reply {
				NotebookReply::Started(result) => {
					if view.kernel.stale > 0 {
						view.kernel.stale -= 1;
						continue;
					}
					if !matches!(view.kernel.starting, Some(Starting::Host)) {
						continue;
					}
					view.kernel.starting = None;
					landed = true;
					match result {
						Ok(running) => {
							tracing::info!(id, pid = ?running.info.as_ref().map(|i| i.pid), python = %running.python, "notebook kernel started on its host");
							adopt(&mut view.kernel, &running, host);
							started_now = true;
						},
						Err(message) => {
							tracing::warn!(id, error = %message, "notebook kernel didn't start on its host");
							died = Some((message, false));
						},
					}
				},
				NotebookReply::Attached { running: Some(running) } => {
					// A parked kernel picked up (a reloaded tab): unless one
					// runs or starts already. A start waiting on this answer
					// takes it instead, and its cells run there.
					let waited = matches!(view.kernel.starting, Some(Starting::Attach(_)));
					if waited || !view.kernel.started() {
						tracing::info!(id, python = %running.python, "notebook kernel adopted");
						view.kernel.starting = None;
						adopt(&mut view.kernel, &running, host);
						landed = true;
						started_now |= waited;
					}
				},
				NotebookReply::Failed(why) => {
					tracing::warn!(id, error = %why, "notebook session refused");
					if matches!(view.kernel.starting, Some(Starting::Host | Starting::Attach(_))) {
						view.kernel.starting = None;
						died = Some((why, false));
					}
				},
				NotebookReply::Attached { running: None }
				| NotebookReply::Event { .. }
				| NotebookReply::Interpreters { .. }
				| NotebookReply::Done { .. } => {},
			}
		}
		// The session's `Attach` answered without a kernel (or its link
		// dropped): the start that waited on it goes now.
		if matches!(view.kernel.starting, Some(Starting::Attach(_)))
			&& let Some(session) = &view.kernel.session
			&& !session.attaching()
			&& let Some(Starting::Attach(request)) = view.kernel.starting.take()
		{
			session.send(&request);
			view.kernel.starting = Some(Starting::Host);
		}
		#[cfg(desktop)]
		if let Some(Starting::Here(rx)) = &view.kernel.starting
			&& let Ok(result) = rx.try_recv()
		{
			view.kernel.starting = None;
			landed = true;
			match result {
				Ok((kernel, python)) => {
					tracing::info!(id, pid = ?kernel.pid(), python = %python.display(), "notebook kernel started");
					view.kernel.python = Some(python);
					view.kernel.status = Some(kernel.status());
					view.kernel.kernel = Some(Box::new(kernel));
					started_now = true;
				},
				Err(message) => {
					tracing::warn!(id, error = %message, "notebook kernel didn't start");
					died = Some((message, false));
				},
			}
		}
		let events = view
			.kernel
			.kernel
			.as_mut()
			.map_or_default(|kernel| kernel.events());
		landed |= !events.is_empty();
		for event in events {
			if let Some(d) = apply(view, event, record) {
				died = Some((d, true));
			}
		}
	}
	if started_now {
		send_waiting(app, id, stop_on_error);
	}
	if let Some((message, was_running)) = died {
		on_death(app, id, &message, was_running);
	}
	landed
}

/// Opens block `id`'s interpreter picker once this machine's listing on a
/// worker lands.
#[cfg(desktop)]
fn listed(app: &mut Tern, id: u64) {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	else {
		return;
	};
	let Some(Ok(list)) = view.kernel.listing.as_ref().map(flume::Receiver::try_recv) else {
		return;
	};
	view.kernel.listing = None;
	interpreters_found(app, id, Ok(list));
}

/// Moves every kernel session with `host` to its new connection `client`
/// (S6, [`crate::view::reconnect`]).
pub(super) fn reattach(app: &mut Tern, host: HostId, client: &Client) {
	for view in app
		.stage
		.registered_views_mut::<crate::view::notebook::NotebookView>()
	{
		if host_of(view.id) == host
			&& let Some(kernel) = &view.kernel.session
		{
			kernel.reattach(client);
		}
	}
}

/// Opens block `id`'s kernel session with its host once the host runs
/// notebooks. With kernels
/// not started on open, a new session first asks for the kernel this
/// window left parked there (a reloaded tab).
fn connect(app: &mut Tern, id: u64) {
	let host = host_of(id);
	if on_this_machine(host) {
		return;
	}
	let attach = !app.session.settings.notebook.start_on_open;
	let Tern { session, stage, .. } = app;
	let Some(client) = session.screen_client(host).filter(|c| c.runs_notebooks()) else {
		return;
	};
	let Some(view) = stage.registered_mut::<crate::view::notebook::NotebookView>(id) else {
		return;
	};
	if view.kernel.session.is_some() {
		return;
	}
	let kernel = Arc::new(client.notebook_session(id));
	if attach {
		kernel.send(&NotebookRequest::Attach { block: id, nonce: client.nonce(), seq: None });
	}
	view.kernel.session = Some(kernel);
}

/// Takes over the kernel `running` describes on host `host` (just started,
/// or adopted) through the runner's session.
fn adopt(runner: &mut Runner, running: &Running, host: &str) {
	let Some(session) = &runner.session else {
		return;
	};
	let kernel = HostKernel::new(running, Arc::clone(session), host);
	runner.python = Some(PathBuf::from(&running.python));
	runner.info.clone_from(&running.info);
	runner.status = Some(kernel.status());
	runner.kernel = Some(Box::new(kernel));
	runner.dead = None;
}

/// Applies one kernel event to block `view`'s cells; returns the message
/// of a death.
fn apply(view: &mut super::NotebookView, event: KernelEvent, record: bool) -> Option<String> {
	let runner = &mut view.kernel;
	let model = view.model.as_mut();
	match event {
		KernelEvent::Ready(info) => {
			tracing::debug!(version = %info.version, pid = info.pid, "kernel ready");
			runner.info = Some(info);
		},
		KernelEvent::Status(status) => runner.status = Some(status),
		KernelEvent::Started { request, count } => {
			runner
				.started
				.insert(request, stencil_time::clock::instant());
			if let Some(cell) = runner
				.requests
				.get(&request)
				.and_then(|&key| model?.get_mut(key))
			{
				cell.count = Some(count);
				cell.run = Run::Running(stencil_time::clock::instant());
				if record {
					stamp(cell, "iopub.execute_input");
				}
			}
		},
		KernelEvent::Output { request, output } => {
			if let Some(peek) = &mut runner.peek
				&& peek.request == Some(request)
			{
				peek.outputs.push(output);
			} else if let Some(model) = model
				&& let Some(&key) = runner.requests.get(&request)
				&& let Some(cell) = model.get_mut(key)
			{
				cell.outputs.push(output);
				model.changed = true;
			}
		},
		KernelEvent::Clear { request, wait } => {
			if let Some(cell) = runner
				.requests
				.get(&request)
				.and_then(|&key| model?.get_mut(key))
			{
				cell.outputs.clear(wait);
			}
		},
		KernelEvent::Update { display_id, data, metadata } => {
			if let Some(model) = model {
				for cell in &mut model.cells {
					if cell.outputs.update_display(&display_id, &data, &metadata) {
						model.changed = true;
					}
				}
			}
		},
		KernelEvent::Input { request, prompt, password } => {
			if let Some(&cell) = runner.requests.get(&request) {
				runner.input = Some(Input { request, cell, prompt, password });
			}
		},
		KernelEvent::Done { request, status, count } => {
			let started = runner.started.remove(&request);
			if let Some(peek) = &mut runner.peek
				&& peek.request == Some(request)
			{
				peek.done = true;
			}
			if runner.input.as_ref().is_some_and(|i| i.request == request) {
				runner.input = None;
			}
			if let Some(key) = runner.requests.remove(&request)
				&& let Some(model) = model
				&& let Some(cell) = model.get_mut(key)
			{
				cell.run = Run::Idle;
				if status == Done::Error {
					runner.failures += 1;
				}
				match status {
					Done::Aborted => cell.count = None,
					Done::Ok | Done::Error => {
						if count.is_some() {
							cell.count = count;
						}
						cell.took = started.map(stencil_time::clock::since);
						if record {
							stamp(cell, "shell.execute_reply");
						}
					},
				}
				model.changed = true;
			}
		},
		KernelEvent::Completions { request, completions } => {
			runner.completions = Some((request, completions));
		},
		KernelEvent::Inspection { request, found, data } => {
			runner.inspections.push((request, found, data));
		},
		KernelEvent::SetInput { request, text, replace } => {
			if let Some(&cell) = runner.requests.get(&request) {
				runner.set_inputs.push((cell, text, replace));
			}
		},
		KernelEvent::Variables { request, variables } => {
			runner.variables = Some((request, variables));
		},
		KernelEvent::Died { code, message } => {
			tracing::warn!(?code, message = %message, "notebook kernel died");
			return Some(if message.trim().is_empty() {
				code.map_or_else(
					|| tr!("blocks.notebook.the_kernel_exited").into_owned(),
					|c| {
						tr!(
							"blocks.notebook.the_kernel_exited_with_c",
							c = stencil_i18n::Arg::display(&c)
						)
					},
				)
			} else {
				message
			});
		},
	}
	None
}

/// Block `id`'s kernel died (`was_running`) or couldn't start: its cells
/// stop waiting, a toast quotes `message`; a kernel that ran restarts once
/// by itself.
fn on_death(app: &mut Tern, id: u64, message: &str, was_running: bool) {
	let again = {
		let Some(view) = app
			.stage
			.registered_mut::<crate::view::notebook::NotebookView>(id)
		else {
			return;
		};
		view.kernel.shutdown();
		if let Some(model) = &mut view.model {
			for cell in &mut model.cells {
				match cell.run {
					Run::Queued => {
						cell.run = Run::Idle;
						cell.count = None;
					},
					Run::Running(_) => cell.run = Run::Idle,
					Run::Idle => {},
				}
			}
		}
		let again = was_running && !view.kernel.restarted;
		if again {
			view.kernel.restarted = true;
		} else {
			view.kernel.dead = Some(message.to_owned());
		}
		again
	};
	let tail: String = {
		let lines: Vec<&str> = message.trim().lines().collect();
		lines[lines.len().saturating_sub(3)..].join("\n")
	};
	if again {
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Error,
			&tr!("blocks.notebook.the_kernel_died_and_was_restarted"),
			&tail,
		);
		start(app, id);
	} else if was_running {
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Error,
			&tr!("blocks.notebook.the_kernel_died_again"),
			&tail,
		);
	} else {
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Error,
			&tr!("blocks.notebook.the_kernel_didn_t_start"),
			&tail,
		);
	}
}

/// Replies to the kernel's question in block `id` with the stdin field's
/// text.
pub fn reply_input(app: &mut Tern, id: u64) {
	let Tern { ui, stage, .. } = app;
	let Some(view) = stage.registered_mut::<crate::view::notebook::NotebookView>(id) else {
		return;
	};
	let Some(input) = view.kernel.input.take() else {
		return;
	};
	let Some(field) = view.views.get(input.cell).and_then(|c| c.stdin_field(ui)) else {
		return;
	};
	let value = ui.input_value(field).to_owned();
	if let Some(kernel) = &mut view.kernel.kernel {
		kernel.reply_input(&value);
	}
	// The answer echoes into the output as Jupyter shows it (a password
	// masked).
	if let Some(cell) = view.model.as_mut().and_then(|m| m.get_mut(input.cell)) {
		let shown = if input.password { String::new() } else { value };
		cell.outputs.push(stencil_notebook::Output::Stream {
			name: stencil_notebook::Stream::Stdout,
			text: format!("{}{shown}\n", input.prompt),
		});
	}
	view.refocus = Some(super::Focus::List);
	app.render();
}

/// Interrupts block `id`'s kernel (cells waiting for it to start stop
/// waiting).
pub fn interrupt(app: &mut Tern, id: u64) {
	if let Some((title, detail)) = note(app, id) {
		stencil_kit::toast_level(&mut app.ui, ToastLevel::Error, &title, &detail);
	}
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	else {
		return;
	};
	if let Some(kernel) = &mut view.kernel.kernel {
		kernel.interrupt();
	}
	let waiting = std::mem::take(&mut view.kernel.waiting);
	if let Some(model) = &mut view.model {
		for key in waiting {
			if let Some(cell) = model.get_mut(key) {
				cell.run = Run::Idle;
			}
		}
	}
}

/// Restart (asking first unless the setting is off), then `after`.
pub fn ask_restart(app: &mut Tern, id: u64, after: After) {
	if !app.session.settings.notebook.ask_restart
		|| app
			.stage
			.registered::<crate::view::notebook::NotebookView>(id)
			.is_none_or(|v| !v.kernel.started())
	{
		restart(app, id, after);
		return;
	}
	let (message, button) = match after {
		After::Nothing => (
			tr!("blocks.notebook.restart_the_kernel").into_owned(),
			tr!("blocks.notebook.restart_2").into_owned(),
		),
		After::Clear => (
			tr!("blocks.notebook.restart_the_kernel_and_clear_every_output").into_owned(),
			tr!("blocks.notebook.restart_2").into_owned(),
		),
		After::RunAll => (
			tr!("blocks.notebook.restart_the_kernel_and_run_every_cell").into_owned(),
			tr!("blocks.notebook.restart_2").into_owned(),
		),
	};
	let dialog = MessageBox {
		kind: MessageKind::Warning,
		title: Some(tr!("blocks.notebook.restart_kernel").into_owned()),
		message,
		detail: Some(tr!("blocks.notebook.every_variable_the_notebook_defined_is_lost").into_owned()),
		buttons: vec![button, tr!("blocks.notebook.cancel").into_owned()],
		default: 0,
		cancel: Some(1),
		checkbox: Some((tr!("blocks.notebook.don_t_ask_again").into_owned(), false)),
	};
	io::ask_message(app, dialog, Ask::Restart(id, after));
}

/// Restarts block `id`'s kernel at once, then `after`.
pub fn restart(app: &mut Tern, id: u64, after: After) {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	else {
		return;
	};
	if view.phase != Phase::Ready {
		return;
	}
	view.kernel.shutdown();
	view.kernel.dead = None;
	view.kernel.restarted = false;
	if let Some(model) = &mut view.model {
		for cell in &mut model.cells {
			cell.run = Run::Idle;
		}
	}
	start(app, id);
	match after {
		After::Nothing => {},
		After::Clear => super::ops::clear_all(app, id),
		After::RunAll => {
			let keys: Vec<u32> = app
				.stage
				.registered::<crate::view::notebook::NotebookView>(id)
				.and_then(|v| v.model.as_ref())
				.map_or_default(|m| m.cells.iter().map(|c| c.key).collect());
			run(app, id, &keys);
		},
	}
	app.render();
}

/// Shuts block `id`'s kernel down (the next run starts another).
pub fn shut_down(app: &mut Tern, id: u64) {
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	{
		view.kernel.shutdown();
		view.kernel.dead = None;
		if let Some(model) = &mut view.model {
			for cell in &mut model.cells {
				cell.run = Run::Idle;
			}
		}
	}
}

/// Uses `python` (`None`: the automatic choice) for block `id`; a running
/// kernel restarts on it.
pub fn set_python(app: &mut Tern, id: u64, python: Option<PathBuf>) {
	app.session.set_notebook_python(id, python);
	let running = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.is_some_and(|v| v.kernel.started());
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	{
		view.kernel.shutdown();
		view.kernel.dead = None;
		view.kernel.python = None;
		if let Some(model) = &mut view.model {
			for cell in &mut model.cells {
				cell.run = Run::Idle;
			}
		}
	}
	if running {
		start(app, id);
	}
	app.render();
}

/// The interpreter picker: the interpreters `found` on the block's host,
/// Use automatic, Choose….
fn picker_items(app: &Tern, id: u64, found: Result<Vec<Interpreter>, String>) -> Vec<MenuItem> {
	let block = app.session.pane(id).and_then(Pane::notebook);
	let own = block.and_then(|b| b.python.clone());
	let running = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| v.kernel.python.clone());
	let mut items: Vec<MenuItem> = match found {
		Ok(found) => found
			.into_iter()
			.map(|interp| {
				let path = interp.path;
				let on =
					own.as_ref() == Some(&path) || (own.is_none() && running.as_ref() == Some(&path));
				MenuItem::new(interp.label)
					.sub(crate::session::display_path(&path))
					.checked(on)
					.on_click(move |doc: &mut Document| {
						let path = path.clone();
						crate::view::defer(doc, move |app| set_python(app, id, Some(path)));
					})
			})
			.collect(),
		Err(why) => vec![
			MenuItem::new(tr!("blocks.notebook.couldn_t_list_the_interpreters"))
				.sub(why)
				.disabled(true),
		],
	};
	if items.is_empty() {
		items.push(MenuItem::new(tr!("blocks.notebook.no_interpreters_found")).disabled(true));
	}
	items.push(MenuItem::separator());
	items.push(
		MenuItem::new(tr!("blocks.notebook.use_automatic"))
			.checked(own.is_none())
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| set_python(app, id, None));
			}),
	);
	items.push(MenuItem::new(tr!("blocks.notebook.choose")).on_click(move |doc: &mut Document| {
		crate::view::defer(doc, move |app| choose(app, id));
	}));
	items
}

/// The kernel chip's menu under it, or closing it when it shows.
pub fn chip_menu(app: &mut Tern, id: u64, anchor: NodeId) {
	if menus::untoggle(app, anchor) {
		return;
	}
	app.session.focus(id);
	let r = app.ui.rect(anchor).raw();
	list_interpreters(app, id, Vec2::new(r.x, r.y + r.h + 4.0), Some(anchor));
}

/// The interpreter picker under block `id`'s chip (the palette's Change
/// interpreter…; on the phone, the kernel chip's).
pub fn open_picker(app: &mut Tern, id: u64) {
	let Some(chip) = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.map(|v| v.chip(&app.ui))
	else {
		return;
	};
	let r = app.ui.rect(chip).raw();
	list_interpreters(app, id, Vec2::new(r.x, r.y + r.h + 4.0), None);
}

/// Lists the interpreters for block `id`'s folder on its host (on a worker
/// here, by its daemon elsewhere); the picker opens at `at` when they land
/// ([`interpreters_found`]), toggled by `chip` when a click on it asked.
fn list_interpreters(app: &mut Tern, id: u64, at: Vec2, chip: Option<NodeId>) {
	let host = host_of(id);
	let dir = folder(app, id);
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	else {
		return;
	};
	view.kernel.picking = Some((at, chip));
	if runs_here(host) {
		#[cfg(desktop)]
		list_here(app, id, dir);
	} else if let Some((title, _)) = note(app, id).filter(|_| on_this_machine(host)) {
		interpreters_found(app, id, Err(title));
	} else {
		let dir = dir.to_string_lossy().into_owned();
		let asked = io::ask_host(app, host, io::HostAsk::Interpreters(id), |ticket| {
			NotebookRequest::Interpreters { ticket, dir }
		});
		if !asked
			&& let Some(view) = app
				.stage
				.registered_mut::<crate::view::notebook::NotebookView>(id)
		{
			view.kernel.picking = None;
		}
	}
}

/// Lists this machine's interpreters for `dir` on a worker for block
/// `id`'s picker.
#[cfg(desktop)]
fn list_here(app: &mut Tern, id: u64, dir: PathBuf) {
	let wake = app.notebooks.wake();
	let (tx, rx) = flume::bounded(1);
	let spawned = stencil_thread::Builder::new("notebook-interpreters", stencil_thread::Qos::User)
		.spawn(move || {
			let _ = tx.send(host::interpreters(&dir));
			wake.wake();
		});
	match spawned {
		Ok(_) => {
			if let Some(view) = app
				.stage
				.registered_mut::<crate::view::notebook::NotebookView>(id)
			{
				view.kernel.listing = Some(rx);
			}
		},
		Err(e) => interpreters_found(app, id, Err(e.to_string())),
	}
}

/// Opens block `id`'s interpreter picker where it was asked for with the
/// interpreters its host found (or why none).
pub fn interpreters_found(app: &mut Tern, id: u64, found: Result<Vec<Interpreter>, String>) {
	let Some((at, chip)) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| v.kernel.picking.take())
	else {
		return;
	};
	let items = picker_items(app, id, found);
	match chip.filter(|&c| app.ui.contains(c)) {
		Some(chip) => {
			menus::toggle_at(app, chip, at.x, at.y, items);
		},
		None => {
			menus::open_at(app, at.x, at.y, items);
		},
	}
	app.render();
}

/// Choose…: asks for an interpreter on the block's host (a program on
/// Windows, any file elsewhere).
fn choose(app: &mut Tern, id: u64) {
	let host = host_of(id);
	let (kind, filters) = if cfg!(windows) && on_this_machine(host) {
		(PathKind::Open { exts: vec![String::from("exe")] }, vec![FileFilter {
			name:       tr!("blocks.notebook.programs_exe").into_owned(),
			extensions: vec![String::from("exe")],
		}])
	} else {
		(PathKind::File, Vec::new())
	};
	let ask = PathAsk {
		host,
		dir: None,
		title: tr!("blocks.notebook.choose_a_python_interpreter").into_owned(),
		kind,
		button: Some(tr!("blocks.notebook.use").into_owned()),
		filters,
	};
	pathask::ask(app, ask, move |app, file| {
		if let Some(file) = file {
			set_python(app, id, Some(file.path));
		}
	});
}
