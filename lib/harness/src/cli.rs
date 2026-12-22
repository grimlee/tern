//! A harness app's command line ([`run`], the `main`
//! [`#[app]`](stencil_window::app) emits for an app with a world): the
//! runtime's ([`stencil_window::cli`]) plus the developer tooling.
//!
//! ```text
//! <app> [--control EP] [--out DIR] [ARGS]      the window (with a control endpoint)
//! <app> shot [SCENARIO…] [--out DIR] [--size WxH[@S]] [--scale S] [--theme light|dark|both] [--flat] [--css DIR] [--prelude FILE] [ARGS]
//! <app> film PROJECT.lua [--out FILE] [--draft] [--still BEAT | --sheet BEATS] [ARGS]
//! <app> film --run SCRIPT.lua [ARGS]           trusted production script with host access
//! <app> audit [SCENARIO…] [--out DIR] [--size WxH[@S]] [--scale S] [--theme light|dark|both] [--prelude FILE] [--jobs N] [ARGS]
//!                                               the touch audit of every shot (crate::touch)
//! <app> serve [--control EP] [--out DIR] [--css DIR] [ARGS]
//!                                               a headless session on a control endpoint
//! <app> ctl [--control EP] COMMAND…             one command to `serve` or a window
//! <app> ctl [--control EP] --file SCENARIO      a scenario's commands, paced by the replies
//! <app> register | unregister                   URL schemes and file types for this user
//! <app> bundle [--out DIR] [--version V] [--exe PATH] [--helper PATH] [--icns FILE]
//!                                               a macOS `<Name>.app` of this executable
//! <app> help [dev]                              the app's help, or the developer tooling's
//! ```
//!
//! `help` leads with the app's own commands ([`Harness::HELP`]) and leaves
//! this tooling to `help dev` ([`crate::help`]); a usage error names the
//! page.
//!
//! `EP` is a Unix-domain socket path or a loopback TCP port (0: any free
//! port, printed as `{"control":{"host":…,"port":…}}`); `serve` defaults
//! to `/tmp/<app>.sock`, and so does `ctl` unless one of the app's control
//! sources routes it elsewhere ([`Harness::CONTROL_SOURCES`]: e.g. in one
//! of its panes, to the window showing it). Shots go to `target/shots/<app>`
//! by default: `<out>/<scenario>/<shot>.png` plus `<shot>.layout.json`
//! (`--flat`: straight into `<out>`; `--theme both` runs each scenario light,
//! then dark with `-dark` shot names). Arguments the runtime does not take
//! (`ARGS`, flags in [`App::VALUE_FLAGS`](stencil_window::App::VALUE_FLAGS)
//! with their value) go to [`App::boot`](stencil_window::App::boot). `serve`
//! and `shot` take `--open-url URL` and
//! `--open-file PATH` out of the arguments like the window and deliver them
//! as `SystemEvent::OpenUrl` / `OpenFiles` once the document is attached.

use std::{
	marker::PhantomData,
	path::{Path, PathBuf},
	process::ExitCode,
	time::Duration,
};

use stencil_trace::{errln, outln};
use stencil_window::cli::{self, Launcher, Usage, fail};

use crate::{
	Harness,
	control::{self, Endpoint, Listener},
	live,
	session::{self, Session, SizeOverride},
};

/// How often an idle `serve` applies background results (pane output,
/// fetches) between commands.
const SERVE_IDLE: Duration = Duration::from_millis(10);

/// Parsed runtime options plus the rest.
#[derive(Default)]
struct Opts {
	/// `--control`.
	control:    Option<Endpoint>,
	/// `--out`.
	out:        Option<PathBuf>,
	/// `--size` / `--scale`.
	sizing:     SizeOverride,
	/// `--theme`: appearances to shoot in (`true`: dark;
	/// [`Harness::APPEARANCES`] when not given).
	themes:     Vec<bool>,
	/// `--flat`.
	flat:       bool,
	/// `--prelude`: a scenario every scenario plays first.
	prelude:    Option<PathBuf>,
	/// `--css`: where every scenario reads its style sheets again from
	/// ([`Session::set_sheets`]).
	css:        Option<PathBuf>,
	/// `--jobs`: sessions playing scenarios side by side.
	jobs:       Option<usize>,
	/// Positional arguments.
	positional: Vec<String>,
	/// Arguments for [`App::boot`](stencil_window::App::boot).
	app:        Vec<String>,
}

/// Parses `WxH`, `WxH@S` or `@S`.
fn parse_size(spec: &str) -> Result<SizeOverride, Usage> {
	let bad = || Usage(stencil_i18n::tr!("cli.size", spec = format!("{spec:?}")));
	let (size, scale) = match spec.split_once('@') {
		Some((size, scale)) => (size, Some(parse_scale(scale).map_err(|_| bad())?)),
		None => (spec, None),
	};
	let size = if size.is_empty() {
		None
	} else {
		let (w, h) = size.split_once('x').ok_or_else(bad)?;
		Some(stencil_platform::Size::new(
			w.parse().map_err(|_| bad())?,
			h.parse().map_err(|_| bad())?,
		))
	};
	Ok(SizeOverride { size, scale })
}

/// A positive device scale.
fn parse_scale(s: &str) -> Result<f32, Usage> {
	s.parse::<f32>()
		.ok()
		.filter(|s| *s > 0.0)
		.ok_or_else(|| Usage(stencil_i18n::tr!("cli.scale", scale = format!("{s:?}"))))
}

/// Splits `args` into runtime options, positionals and app arguments. Only
/// flags in `ours` are the runtime's.
fn parse<A: Harness>(args: Vec<String>, ours: &[&str]) -> Result<Opts, Usage> {
	let mut opts = Opts { themes: A::APPEARANCES.to_vec(), ..Opts::default() };
	let split = cli::split::<A>(
		args,
		|flag| ours.contains(&flag),
		|flag, value| {
			match flag {
				"--control" => {
					let Ok(ep) = value()?.parse();
					opts.control = Some(ep);
				},
				"--out" => opts.out = Some(PathBuf::from(value()?)),
				"--size" => {
					let size = parse_size(&value()?)?;
					opts.sizing.size = size.size.or(opts.sizing.size);
					opts.sizing.scale = size.scale.or(opts.sizing.scale);
				},
				"--scale" => opts.sizing.scale = Some(parse_scale(&value()?)?),
				"--theme" => {
					opts.themes = match value()?.as_str() {
						"light" => vec![false],
						"dark" => vec![true],
						"both" => vec![false, true],
						other => {
							return Err(Usage(stencil_i18n::tr!(
								"cli.theme",
								other = format!("{other:?}"),
							)));
						},
					};
				},
				"--flat" => opts.flat = true,
				"--prelude" => opts.prelude = Some(PathBuf::from(value()?)),
				"--css" => {
					let dir = value()?;
					opts.css = Some(std::path::absolute(&dir).map_err(|e| {
						Usage(stencil_i18n::tr!("cli.css_path", path = dir, error = e.to_string(),))
					})?);
				},
				"--jobs" => {
					let v = value()?;
					let n =
						v.parse().ok().filter(|&n: &usize| n > 0).ok_or_else(|| {
							Usage(stencil_i18n::tr!("cli.jobs", jobs = format!("{v:?}")))
						})?;
					opts.jobs = Some(n);
				},
				_ => unreachable!("flag lists match"),
			}
			Ok(())
		},
	)?;
	opts.positional = split.positional;
	opts.app = split.app;
	Ok(opts)
}

/// The default shot directory.
fn default_out(name: &str) -> PathBuf {
	PathBuf::from("target/shots").join(name)
}

/// Scenario files for one `shot` argument: a file, every `.txt` in a
/// directory, or `<goldens>/<name>.txt`.
fn scenario_files<A: Harness>(arg: &str) -> Result<Vec<PathBuf>, Usage> {
	let direct = PathBuf::from(arg);
	let path = if direct.exists() {
		direct
	} else {
		A::goldens()
			.map_err(|e| Usage(e.to_string()))?
			.map(|dir| dir.join(format!("{arg}.txt")))
			.filter(|p| p.exists())
			.ok_or_else(|| {
				Usage(stencil_i18n::tr!("cli.scenario_not_found", arg = format!("{arg:?}")))
			})?
	};
	if !path.is_dir() {
		return Ok(vec![path]);
	}
	let entries = std::fs::read_dir(&path).map_err(|e| {
		Usage(stencil_i18n::tr!(
			"cli.list_failed",
			path = path.to_string_lossy(),
			error = e.to_string(),
		))
	})?;
	let mut files: Vec<PathBuf> = entries
		.filter_map(Result::ok)
		.map(|e| e.path())
		.filter(|p| p.extension().is_some_and(|x| x == "txt"))
		.collect();
	files.sort();
	Ok(files)
}

/// The window's control endpoint (`--control`) and shot directory
/// (`--out`): the live control hub starts right before the window launches
/// ([`live::install`]).
struct Live<A> {
	/// `--control`.
	control: Option<Endpoint>,
	/// `--out`.
	out:     Option<PathBuf>,
	/// The app.
	app:     PhantomData<fn() -> A>,
}

impl<A: Harness> Launcher for Live<A> {
	fn flags(&self) -> &'static [&'static str] {
		&["--control", "--out"]
	}

	fn flag(&mut self, flag: &str, value: String) {
		match flag {
			"--control" => {
				let Ok(ep) = value.parse();
				self.control = Some(ep);
			},
			_ => self.out = Some(PathBuf::from(value)),
		}
	}

	fn launch(self) -> Result<(), String> {
		let listener = match self.control.as_ref().map(Listener::bind) {
			Some(Ok(listener)) => Some(listener),
			Some(Err(err)) => return Err(err.to_string()),
			None => None,
		};
		let out = self
			.out
			.unwrap_or_else(|| default_out(A::NAME))
			.join("live");
		if let Some(listener) = &listener {
			listener.announce(A::NAME);
		}
		live::install::<A>(listener, out);
		Ok(())
	}
}

/// `args` with each open request as one `--open-url=URL` /
/// `--open-file=PATH` argument (after the others), so option parsing hands
/// them to the [`Session`] intact.
fn joined_opens(args: Vec<String>) -> Vec<String> {
	let launch = stencil_platform::split_launch(args);
	let mut args = launch.args;
	let url = stencil_platform::OPEN_URL_FLAG;
	let file = stencil_platform::OPEN_FILE_FLAG;
	args.extend(launch.urls.into_iter().map(|u| format!("{url}={u}")));
	args.extend(
		launch
			.files
			.into_iter()
			.map(|f| format!("{file}={}", f.display())),
	);
	args
}

/// The scenario `--prelude` names, read: its source and, for errors, its
/// path.
fn prelude(path: Option<&Path>) -> Result<Option<(String, String)>, Usage> {
	let Some(path) = path else {
		return Ok(None);
	};
	let source = std::fs::read_to_string(path).map_err(|e| {
		Usage(stencil_i18n::tr!(
			"cli.prelude_path",
			path = path.to_string_lossy(),
			error = e.to_string(),
		))
	})?;
	Ok(Some((source, path.display().to_string())))
}

/// `shot`: runs scenarios headless.
// Not inlined into `run`: the session holds the app by value (some 180 KiB of
// frame for Tern), and the window would launch on top of it, on a main thread
// whose stack is 1 MiB on iOS.
#[inline(never)]
fn shot<A: Harness>(args: Vec<String>) -> Result<ExitCode, Usage> {
	let opts = parse::<A>(joined_opens(args), &[
		"--out",
		"--size",
		"--scale",
		"--theme",
		"--flat",
		"--css",
		"--prelude",
	])?;
	let out = opts.out.unwrap_or_else(|| default_out(A::NAME));
	let mut files = Vec::new();
	for arg in &opts.positional {
		files.extend(scenario_files::<A>(arg)?);
	}
	if files.is_empty() {
		if A::DEFAULT_SHOTS.is_empty() {
			let dir = A::goldens()
				.map_err(|e| Usage(e.to_string()))?
				.ok_or_else(|| Usage(stencil_i18n::tr!("cli.shot_scenarios").into_owned()))?;
			files = scenario_files::<A>(&dir.to_string_lossy())?;
		} else {
			for name in A::DEFAULT_SHOTS {
				files.extend(scenario_files::<A>(name)?);
			}
		}
	}
	let prelude = prelude(opts.prelude.as_deref())?;
	let mut session = match Session::<A>::new(opts.app) {
		Ok(session) => session,
		Err(err) => return Ok(fail::<A>(err)),
	};
	if let Some(dir) = opts.css {
		session.set_sheets(dir);
	}
	if let Some((source, file)) = &prelude
		&& let Err(err) = session.set_prelude(source, file)
	{
		return Err(Usage(stencil_i18n::tr!("cli.prelude", error = err.to_string())));
	}
	let mut failed = 0;
	for file in &files {
		for &dark in &opts.themes {
			let suffix = if dark { "-dark" } else { "" };
			let dir = if opts.flat {
				out.clone()
			} else {
				out.join(file.file_stem().unwrap_or_default())
			};
			match session::run_file(&mut session, file, dir.clone(), opts.sizing, dark, suffix) {
				Ok(shots) => outln!(
					"{}",
					stencil_i18n::tr!(
						"cli.shots_in_dir",
						count = shots.len(),
						path = dir.to_string_lossy(),
					),
				),
				Err(err) => {
					errln!("{}", stencil_i18n::tr!("cli.error", error = err.to_string()));
					failed += 1;
				},
			}
		}
	}
	if failed > 0 {
		errln!(
			"{}",
			stencil_i18n::tr!(
				"cli.runs_failed",
				failed = failed,
				count = files.len() * opts.themes.len(),
			),
		);
		return Ok(ExitCode::FAILURE);
	}
	Ok(ExitCode::SUCCESS)
}

/// How many sessions `audit` runs side by side by default: the cores, at
/// most [`MAX_JOBS`]. A scenario mostly waits on its app's background work
/// (shells starting, files read), so sessions overlap their waits.
fn default_jobs() -> usize {
	std::thread::available_parallelism().map_or(1, |n| n.get().min(MAX_JOBS))
}

/// The most sessions `audit` runs at once unless `--jobs` says otherwise:
/// each holds its own app, documents and GPU renderer.
const MAX_JOBS: usize = 8;

/// `audit`: plays scenarios like `shot` (every golden when none is named)
/// and audits each shot for touch ([`crate::touch`]); writes
/// `<out>/touch.json` and `<out>/touch.txt` (the summary, also printed).
///
/// `--jobs` sessions (default [`default_jobs`]) run on their own threads,
/// each booted once and taking the next scenario from a shared queue as it
/// finishes one (its app reboots per scenario, its GPU and renderer stay).
fn audit<A: Harness + 'static>(args: Vec<String>) -> Result<ExitCode, Usage> {
	let opts = parse::<A>(joined_opens(args), &[
		"--out",
		"--size",
		"--scale",
		"--theme",
		"--prelude",
		"--jobs",
	])?;
	let out = opts
		.out
		.unwrap_or_else(|| PathBuf::from("target/audit").join(A::NAME));
	let mut files = Vec::new();
	for arg in &opts.positional {
		files.extend(scenario_files::<A>(arg)?);
	}
	if files.is_empty() {
		let dir = A::goldens()
			.map_err(|e| Usage(e.to_string()))?
			.ok_or_else(|| Usage(stencil_i18n::tr!("cli.audit_scenarios").into_owned()))?;
		files = scenario_files::<A>(&dir.to_string_lossy())?;
	}
	let prelude = prelude(opts.prelude.as_deref())?;
	let (queue, todo) = flume::unbounded();
	for file in &files {
		for &dark in &opts.themes {
			let _ = queue.send((file.clone(), dark));
		}
	}
	drop(queue);
	let jobs = opts
		.jobs
		.unwrap_or_else(default_jobs)
		.min(todo.len())
		.max(1);
	let (report, results) = flume::unbounded();
	for i in 0..jobs {
		let (todo, report) = (todo.clone(), report.clone());
		let (app, prelude, out, sizing) =
			(opts.app.clone(), prelude.clone(), out.clone(), opts.sizing);
		let worker = move || {
			let mut session = Session::<A>::new(app)?;
			if let Some((source, file)) = &prelude {
				session
					.set_prelude(source, file)
					.map_err(|e| stencil_i18n::tr!("cli.prelude", error = e.to_string()))?;
			}
			for (file, dark) in &todo {
				let suffix = if dark { "-dark" } else { "" };
				let dir = out.join(file.file_stem().unwrap_or_default());
				let (shots, err) =
					crate::touch::run_file(&mut session, &file, &dir, sizing, dark, suffix);
				let _ = report.send((shots, err.map(|e| e.to_string())));
			}
			Ok::<(), String>(())
		};
		let spawned = stencil_thread::Builder::new(format!("audit-{i}"), stencil_thread::Qos::User)
			.spawn(move || {
				if let Err(err) = worker() {
					errln!("{}", stencil_i18n::tr!("cli.audit_session", index = i, error = err));
				}
			});
		if let Err(err) = spawned {
			return Ok(fail::<A>(stencil_i18n::tr!(
				"cli.start_audit_session",
				error = err.to_string(),
			)));
		}
	}
	drop(report);
	let mut shots = Vec::new();
	let mut failed = Vec::new();
	for (audited, err) in &results {
		shots.extend(audited);
		if let Some(err) = err {
			errln!("{}", stencil_i18n::tr!("cli.error", error = &err));
			failed.push(err);
		}
	}
	if shots.is_empty() && !todo.is_empty() {
		return Ok(fail::<A>(stencil_i18n::tr!("cli.no_audit_session").into_owned()));
	}
	shots.sort_by(|a, b| (&a.scenario, &a.shot).cmp(&(&b.scenario, &b.shot)));
	let summary = crate::touch::summary(&shots, 25);
	outln!("\n{summary}");
	let report = serde_json::json!({ "shots": shots, "failed": failed });
	let written = std::fs::create_dir_all(&out)
		.and_then(|()| std::fs::write(out.join("touch.json"), report.to_string()))
		.and_then(|()| std::fs::write(out.join("touch.txt"), &summary));
	if let Err(e) = written {
		errln!(
			"{}",
			stencil_i18n::tr!(
				"cli.write_report",
				directory = out.to_string_lossy(),
				error = e.to_string(),
			),
		);
		return Ok(ExitCode::FAILURE);
	}
	outln!(
		"{}",
		stencil_i18n::tr!("cli.report_path", path = out.join("touch.json").to_string_lossy()),
	);
	Ok(ExitCode::SUCCESS)
}

/// `serve`: a headless session on a control endpoint until `quit`.
// Not inlined into `run`, as `shot`.
#[inline(never)]
fn serve<A: Harness>(args: Vec<String>) -> Result<ExitCode, Usage> {
	let opts = parse::<A>(joined_opens(args), &["--control", "--out", "--css"])?;
	let mut app_args = opts.positional;
	app_args.extend(opts.app);
	let endpoint = opts.control.unwrap_or_else(|| Endpoint::socket(A::NAME));
	let out = opts
		.out
		.unwrap_or_else(|| default_out(A::NAME))
		.join("serve");
	let mut session = match Session::<A>::new(app_args) {
		Ok(session) => session,
		Err(err) => return Ok(fail::<A>(err)),
	};
	let viewport = session::Viewport::of(&A::window(), 2.0);
	if let Err(err) = session.open("serve", out, viewport, false, "") {
		return Ok(fail::<A>(err));
	}
	if let Some(dir) = opts.css {
		session.set_sheets(dir);
		session.reload_sheets();
	}
	if std::env::var_os("STENCIL_PERF").is_some() {
		session.set_perf(true);
	}
	let listener = match Listener::bind(&endpoint) {
		Ok(listener) => listener,
		Err(err) => return Ok(fail::<A>(err)),
	};
	listener.announce(A::NAME);
	let endpoint = listener.endpoint.clone();
	errln!("{}", stencil_i18n::tr!("cli.serving", app = A::NAME));
	let requests = listener.spawn(stencil_thread::Wake::Noop);
	loop {
		let request = match requests.recv_timeout(SERVE_IDLE) {
			Ok(request) => request,
			Err(flume::RecvTimeoutError::Timeout) => {
				session.idle();
				continue;
			},
			Err(_) => break,
		};
		let (result, quit) = session.control(&request.line);
		let reply = control::reply(result);
		errln!("> {}\n< {}", request.line, reply.chars().take(200).collect::<String>());
		let _ = request.reply.send(reply);
		if quit {
			control::await_delivery(&request.reply, control::QUIT_REPLY_WAIT);
			break;
		}
	}
	if let Err(err) = Listener::remove(&endpoint) {
		return Ok(fail::<A>(stencil_i18n::tr!(
			"cli.endpoint_failed",
			endpoint = endpoint.to_string(),
			error = err.to_string(),
		)));
	}
	Ok(ExitCode::SUCCESS)
}

/// `ctl`: commands to a running `serve` or window: `--control`'s, else
/// along the first control source whose route applies
/// ([`Harness::CONTROL_SOURCES`]), else the default socket.
fn ctl<A: Harness>(args: Vec<String>) -> Result<ExitCode, Usage> {
	let mut endpoint: Option<Endpoint> = None;
	let mut file: Option<PathBuf> = None;
	let mut words = Vec::new();
	let mut it = args.into_iter();
	while let Some(arg) = it.next() {
		match arg.as_str() {
			"--control" if words.is_empty() => {
				let Ok(ep) = it
					.next()
					.ok_or_else(|| Usage(stencil_i18n::tr!("cli.control_value").into_owned()))?
					.parse();
				endpoint = Some(ep);
			},
			"--file" if words.is_empty() => {
				file = Some(PathBuf::from(
					it.next()
						.ok_or_else(|| Usage(stencil_i18n::tr!("cli.file_value").into_owned()))?,
				));
			},
			_ => words.push(arg),
		}
	}
	let script = match (file, words.is_empty()) {
		(Some(file), true) => match std::fs::read_to_string(&file) {
			Ok(source) => Some(source),
			Err(err) => {
				return Ok(fail::<A>(stencil_i18n::tr!(
					"cli.path_error",
					path = file.to_string_lossy(),
					error = err.to_string(),
				)));
			},
		},
		(None, false) => None,
		(Some(_), false) => {
			return Err(Usage(stencil_i18n::tr!("cli.ctl_file_arguments",).into_owned()));
		},
		(None, true) => return Err(Usage(stencil_i18n::tr!("cli.ctl_no_command").into_owned())),
	};
	let routed = if endpoint.is_none() {
		A::CONTROL_SOURCES
			.iter()
			.find_map(|source| (source.route)())
	} else {
		None
	};
	let mut channel = match routed {
		Some(Ok(channel)) => channel,
		Some(Err(err)) => return Ok(fail::<A>(err)),
		None => {
			let endpoint = endpoint.unwrap_or_else(|| Endpoint::socket(A::NAME));
			match control::connect(&endpoint) {
				Ok(channel) => channel,
				Err(err) => {
					let hint = stencil_i18n::tr!("cli.serve_hint", app = A::NAME);
					return Ok(fail::<A>(stencil_i18n::tr!(
						"cli.endpoint_failed_hint",
						endpoint = endpoint.to_string(),
						error = err.to_string(),
						hint = hint,
					)));
				},
			}
		},
	};
	let sent = match &script {
		Some(source) => control::ctl_file(&mut *channel, source),
		None => control::ctl(&mut *channel, &words.join(" ")),
	};
	Ok(match sent {
		Ok(true) => ExitCode::SUCCESS,
		Ok(false) => ExitCode::FAILURE,
		Err(err) => fail::<A>(stencil_i18n::tr!(
			"cli.channel_failed",
			channel = channel.to_string(),
			error = err.to_string(),
		)),
	})
}

/// `help [dev]`: [`crate::help::page`] or [`crate::help::dev`].
fn help<A: Harness>(args: &[String]) -> Result<ExitCode, Usage> {
	let text = match args {
		[] => crate::help::page::<A>(crate::style::color()),
		[topic] if topic == "dev" => crate::help::dev::<A>(crate::style::color()),
		_ => {
			return Err(Usage(stencil_i18n::tr!(
				"cli.help_arguments",
				arguments = format!("{:?}", args.join(" ")),
			)));
		},
	};
	// A pager or `head` that quit early is no failure.
	let _ = std::io::Write::write_all(&mut std::io::stdout().lock(), text.as_bytes());
	Ok(ExitCode::SUCCESS)
}

/// Runs app `A`'s command line from `std::env::args`.
///
/// The window logs to `<NAME>.log`, `serve` and `shot` to `<NAME>-serve.log`
/// and `<NAME>-shot.log`, and the short commands to standard error only
/// ([`cli::trace`]).
pub fn run<A: Harness>() -> ExitCode {
	let mut args = cli::start::<A>().into_iter();
	let first = args.next();
	let rest: Vec<String> = args.collect();
	// `-h` or `--help` asks for the developer tooling's page: `shot`, `audit`
	// and `serve` hand flags they don't take to the app, which would start
	// with it, and `ctl` would send it as a command (its later words are the
	// command's own).
	let asks_help = |arg: &String| arg == "-h" || arg == "--help";
	let wants_help = match first.as_deref() {
		Some("film") if rest.first().is_some_and(|arg| arg == "--run") => false,
		Some("shot" | "audit" | "serve" | "film") => rest.iter().any(asks_help),
		Some("ctl") => rest.first().is_some_and(asks_help),
		_ => false,
	};
	let role = match first.as_deref() {
		_ if wants_help => None,
		Some(command @ ("shot" | "serve" | "audit" | "film")) => {
			Some(format!("{}-{command}", A::NAME))
		},
		Some("ctl" | "register" | "unregister" | "bundle" | "help" | "-h" | "--help") => None,
		_ => Some(A::NAME.to_owned()),
	};
	cli::trace::<A>(role.as_deref());
	// Where a usage error points: the developer tooling's own page for its
	// commands.
	let topic = match first.as_deref() {
		Some("shot" | "serve" | "audit" | "film" | "ctl" | "bundle") => "help dev",
		_ => "help",
	};
	let live = Live::<A> { control: None, out: None, app: PhantomData };
	let result = match first.as_deref() {
		_ if wants_help => help::<A>(&["dev".to_owned()]),
		Some("shot") => shot::<A>(rest),
		#[cfg(desktop)]
		Some("film") => match session::film::run::<A>(rest) {
			Ok(()) => Ok(ExitCode::SUCCESS),
			Err(error) => Ok(fail::<A>(error)),
		},
		Some("audit") => audit::<A>(rest),
		Some("serve") => serve::<A>(rest),
		Some("ctl") => ctl::<A>(rest),
		Some("register") => cli::associate::<A>(true, &rest),
		Some("unregister") => cli::associate::<A>(false, &rest),
		Some("bundle") => cli::bundle::<A>(rest),
		Some("help" | "-h" | "--help") => help::<A>(&rest),
		Some(_) => cli::window::<A>(first.into_iter().chain(rest).collect(), live),
		None => cli::window::<A>(Vec::new(), live),
	};
	cli::finish::<A>(result, topic)
}
