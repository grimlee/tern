//! omp, ovnfs and ABKit in the window: each [`Tool`]'s [`Manager`]
//! ([`crate::managed`]) installs, updates and stops managing it in the
//! background; the window asks it to and says where the tool stands.
//!
//! A desktop window ([`launch`]) starts every manager once it can be woken
//! ([`start`]); headless runs, the web client and iOS never do. The managers
//! update their tools on their own unless Preferences › General › Updates
//! turned that off (`Settings::update_tools`, [`follow`]); Check for
//! updates installs a newer build either way. The palette
//! offers Install omp (Install ovnfs, Install ABKit) until Tern manages it,
//! then Check for omp updates and Stop managing omp, each answered with a
//! toast once the manager settles; its rows' subtitles and Preferences ›
//! General › omp (› ovnfs, › ABKit, [`section`]) show the version installed
//! and how it got there (copied or patched from the user's other install,
//! or downloaded), a check or download under way, and the other install the
//! user's shells find first (for ABKit, what else holds `~/.o2/lib/abkit`).
//! Nothing else is said unasked, except omp's first-time offer ([`offer`]:
//! once per machine, when the user's shells find no omp at all) and that a
//! background update installed a new version ([`apply`]); and when the
//! command the login shell runs is a development install (a source
//! checkout, [`Other::dev`]) or a local ABKit build holds its path, not even
//! that: only the palette's actions, when the user runs them, and the
//! status lines speak of it.

use std::{convert::Infallible, path::Path};

use stencil_i18n::tr;
use stencil_kit::{
	ToastLevel,
	prefs::{actions, section as prefs_section},
};
use stencil_ui::{Document, NodeId, RetainedComponent, ui};
use stencil_window::system::{DialogResult, MessageBox, MessageKind};
use tern_icons::Icon;

use super::{Tern, git::pathpick::tilde, services::Capability};
use crate::managed::{
	Busy, COUNT, Kind, Manager, Occupant, OfferKind, Origin, Other, Report, Root, Source, TOOLS,
	Theirs, Tool, Via,
};

/// The window's side of every tool's manager, one per [`TOOLS`] slot.
#[derive(Debug, Default)]
pub struct Views([View; COUNT]);

/// The window's side of one tool's manager.
#[derive(Debug, Default)]
pub struct View {
	/// A desktop window: the manager may run.
	applies: bool,
	/// The manager, once the window can be woken.
	manager: Option<Manager>,
	/// Whether it checks on its schedule, as last told
	/// (`Settings::update_tools`).
	auto:    bool,
	/// What it last reported.
	report:  Option<Report>,
	/// What the user asked for that the next settled report answers.
	asked:   Option<Asked>,
	/// The first-time offer's dialog is open.
	asking:  bool,
}

/// An action the user ran, answered once the manager settles.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Asked {
	/// Install the tool.
	Install,
	/// Check for updates, with the version installed then.
	Check(Option<String>),
	/// Stop managing the tool.
	Stop,
}

pub(in crate::view) fn subscribe(app: &mut Tern) {
	app.subscribe(app.stage.root(), &[Capability::Managed], poll);
}

/// The window's side of `tool`'s manager.
fn side<'a>(app: &'a mut Tern, tool: &Tool) -> &'a mut View {
	&mut app.desktop.managed.0[tool.slot()]
}

/// [`side`], read only.
fn seen<'a>(app: &'a Tern, tool: &Tool) -> &'a View {
	&app.desktop.managed.0[tool.slot()]
}

/// A desktop window's launch: the managers may run once it can be woken.
pub fn launch(app: &mut Tern) {
	for view in &mut app.desktop.managed.0 {
		view.applies = true;
	}
}

/// Starts the managers in a desktop window; elsewhere nothing.
pub fn start(app: &mut Tern, wake: &stencil_thread::Wake) {
	let auto = app.session.settings.update_tools;
	for tool in TOOLS {
		let view = side(app, tool);
		if !view.applies || view.manager.is_some() {
			continue;
		}
		match Manager::start(tool, auto, wake.clone()) {
			Ok(manager) => {
				view.manager = Some(manager);
				view.auto = auto;
			},
			Err(e) => tracing::warn!(tool = tool.name, error = %e, "cannot start tool manager"),
		}
	}
}

/// Tells the running managers whether to update their tools on their own
/// once `Settings::update_tools` changes.
pub fn follow(app: &mut Tern) {
	let auto = app.session.settings.update_tools;
	for view in &mut app.desktop.managed.0 {
		if view.auto != auto
			&& let Some(manager) = &view.manager
		{
			manager.set_auto(auto);
			view.auto = auto;
		}
	}
}

/// Which tools' managers hold a Check for updates of the user's as still
/// standing ([`Manager::asked`]), by [`TOOLS`] slot: what the window that
/// takes over from this one resumes ([`resume`]).
#[cfg(desktop)]
pub(super) fn asked(app: &Tern) -> [bool; COUNT] {
	std::array::from_fn(|slot| {
		app.desktop.managed.0[slot]
			.manager
			.as_ref()
			.is_some_and(Manager::asked)
	})
}

/// Has the managers this window started go on with what `asked` says the
/// window before it left standing ([`asked`]).
#[cfg(desktop)]
pub(super) fn resume(app: &Tern, asked: [bool; COUNT]) {
	for (view, asked) in app.desktop.managed.0.iter().zip(asked) {
		if asked && let Some(manager) = &view.manager {
			manager.resume();
		}
	}
}

/// Applies what the managers reported since the last poll.
pub fn poll(app: &mut Tern) {
	for tool in TOOLS {
		if let Some(report) = seen(app, tool).manager.as_ref().and_then(Manager::poll) {
			apply(app, tool, report);
		}
	}
}

/// Takes `report` in: answers what the user asked once it settles, says
/// that a background update installed a new version (unless the tool runs
/// from a source checkout), and shows it.
fn apply(app: &mut Tern, tool: &'static Tool, report: Report) {
	let before = side(app, tool).report.replace(report);
	let report = seen(app, tool).report.clone().unwrap_or_default();
	if let Some(kind) = &report.offer {
		offer(app, tool, kind);
	}
	if report.busy.is_none() {
		if let Some(asked) = side(app, tool).asked.take() {
			answer(app, tool, &asked, &report);
		} else if let (Some(was), Some(now)) =
			(before.as_ref().and_then(|r| r.installed.as_ref()), report.installed.as_ref())
			&& was != now
			&& !local(&report)
		{
			stencil_kit::toast_level(
				&mut app.ui,
				ToastLevel::Info,
				&format!("{} {now} installed", tool.title),
				&kept(tool),
			);
		}
	}
	app.render();
}

/// What a background update's toast adds: what copies already running do
/// ([`Tool::after_update`]: ovnfs's daemon, ABKit's web views), else that
/// Tern keeps the tool up to date.
fn kept(tool: &Tool) -> String {
	tool.after_update.map_or_else(
		|| tr!("stage.managed.tern_keeps_up_to_date", tool_title = &*tool.title,),
		String::from,
	)
}

/// Offers omp once per machine (`tool`'s manager claimed it,
/// [`crate::managed`]): to install it, or to keep the one the user has up
/// to date. Either answer yes is the palette's Install omp.
fn offer(app: &mut Tern, tool: &'static Tool, kind: &OfferKind) {
	if seen(app, tool).asking {
		return;
	}
	side(app, tool).asking = true;
	super::ask::message_box_then(app, offer_message(kind), move |app, result| {
		offered(app, tool, &result);
	});
}

/// The first-time offer's question for `kind`: Install omp or Manage omp
/// (button 0, the default) or Not Now (1, also Escape).
pub fn offer_message(kind: &OfferKind) -> MessageBox {
	let (message, detail, yes) = match kind {
		OfferKind::Install => (
			tr!("stage.managed.tern_is_better_with_omp_install_it").into_owned(),
			String::from(
				"omp is a coding agent for your terminal. Tern can install it and keep it up to date \
				 for you, downloading only what changed between versions.",
			),
			tr!("stage.managed.install_omp"),
		),
		OfferKind::Takeover(source) => {
			let stays = match source {
				Source::Binary(path) => {
					tr!("stage.managed.your_omp_at_stays_as_it_is", shown_path = shown(path),)
				},
				source => {
					let name = match source {
						Source::Homebrew => "Homebrew",
						Source::Mise => "mise",
						Source::Npm => "npm",
						Source::Bun => "bun",
						_ => "~/.omp",
					};
					tr!("stage.managed.your_install_stays_as_it_is", name = AsRef::<str>::as_ref(&name))
				},
			};
			(
				tr!("stage.managed.let_tern_keep_omp_up_to_date").into_owned(),
				format!(
					"Tern can manage omp updates for you, downloading only what changed between \
					 versions instead of the whole app. {stays}"
				),
				tr!("stage.managed.manage_omp"),
			)
		},
	};
	MessageBox {
		kind: MessageKind::Question,
		title: None,
		message,
		detail: Some(detail),
		buttons: vec![String::from(yes), tr!("stage.managed.not_now").into_owned()],
		default: 0,
		cancel: Some(1),
		checkbox: None,
	}
}

/// The dialog [`offer`] opened answered `result`. Install omp installs it;
/// anything else leaves it (the offer never comes back).
fn offered(app: &mut Tern, tool: &'static Tool, result: &DialogResult) {
	side(app, tool).asking = false;
	if matches!(result, DialogResult::Message { button: 0, .. }) {
		install(app, tool);
	} else {
		tracing::info!(tool = tool.name, "offer declined");
	}
	app.render();
}

/// The source checkout the user's shells run the tool from, when they do.
fn dev(report: &Report) -> Option<&Path> {
	report.other.as_ref().and_then(Other::dev)
}

/// Whether a development install stands in for the tool: a command's
/// source checkout ([`dev`]), or a local engine build at its path.
fn local(report: &Report) -> bool {
	dev(report).is_some() || report.occupant == Some(Occupant::Dev)
}

/// Where `tool`'s current link goes, for display: an engine's
/// `~/.o2/lib/abkit`.
fn place(tool: &'static Tool) -> String {
	Root::locate(tool).map_or_default(|root| shown(root.current()))
}

/// What holds an engine's path, in words.
fn occupant_words(tool: &'static Tool, occupant: &Occupant, managed: bool) -> String {
	let (title, at) = (tool.title, place(tool));
	match occupant {
		Occupant::Dev => tr!(
			"stage.managed.a_local_build_of_is_at_tern",
			title = AsRef::<str>::as_ref(&title),
			at = AsRef::<str>::as_ref(&at),
		),
		Occupant::Foreign(to) => tr!(
			"stage.managed.links_to_tern_leaves_it",
			at = AsRef::<str>::as_ref(&at),
			shown_to = shown(to),
		),
		Occupant::Unmanaged { version } => {
			let what = version.as_ref().map_or_else(
				|| {
					tr!(
						"stage.managed.the_at",
						title = AsRef::<str>::as_ref(&title),
						at = AsRef::<str>::as_ref(&at),
					)
				},
				|v| {
					tr!(
						"stage.managed.at",
						title = AsRef::<str>::as_ref(&title),
						v = AsRef::<str>::as_ref(&v),
						at = AsRef::<str>::as_ref(&at),
					)
				},
			);
			if managed {
				tr!("stage.managed.is_in_use_tern_takes_it_over", what = AsRef::<str>::as_ref(&what))
			} else {
				what
			}
		},
	}
}

/// `path` for display, the home folder as `~`.
fn shown(path: &Path) -> String {
	tilde(path, stencil_os::user::home().as_deref())
}

/// How the other install reads: `~/.bun/bin/omp (npm/bun global)`, or for
/// a development install the checkout it runs from.
fn other_words(other: &Other) -> String {
	match &other.checkout {
		Some(repo) => tr!(
			"stage.managed.a_source_checkout",
			shown_other_path = shown(&other.path),
			shown_repo = shown(repo),
		),
		None => format!("{} ({})", shown(&other.path), other.origin.label()),
	}
}

/// How the build installed got there: `Copied from your Homebrew omp`.
fn via_words(tool: &Tool, via: &Via) -> String {
	let name = tool.name;
	let theirs = |theirs: &Theirs| match theirs.origin {
		Origin::Homebrew => tr!("stage.managed.your_homebrew", name = AsRef::<str>::as_ref(&name)),
		Origin::Mise => tr!("stage.managed.your_mise", name = AsRef::<str>::as_ref(&name)),
		_ => tr!(
			"stage.managed.your_at",
			name = AsRef::<str>::as_ref(&name),
			shown_theirs_path = shown(&theirs.path),
		),
	};
	match via {
		Via::Download => tr!("stage.managed.downloaded").into_owned(),
		Via::Patch { from: None } => {
			tr!("stage.managed.patched_from_the_version_before").into_owned()
		},
		Via::Patch { from: Some(from) } => {
			tr!("stage.managed.patched_from", theirs_from = theirs(from),)
		},
		Via::Copy { from } => tr!("stage.managed.copied_from", theirs_from = theirs(from)),
	}
}

/// Where the user's own shells (an engine's readers) find the tool now that
/// Tern installed it.
fn reach(tool: &'static Tool, report: &Report) -> String {
	if let Kind::Engine(_) = tool.kind {
		return match (&report.occupant, &report.link) {
			(Some(occupant), _) => occupant_words(tool, occupant, report.managed),
			(None, Some(link)) => tr!("stage.managed.linked_as", shown_link = shown(link)),
			(None, None) => tr!("stage.managed.not_linked_at_yet", place_tool = place(tool)),
		};
	}
	match (&report.other, &report.link) {
		(Some(other), _) if other.ahead => {
			tr!("stage.managed.still_comes_first_on_your_path", other_words_other = other_words(other),)
		},
		(_, Some(link)) if cfg!(windows) => {
			tr!("stage.managed.is_on_your_path", shown_link = shown(link),)
		},
		(_, Some(link)) => tr!("stage.managed.linked_as", shown_link = shown(link)),
		(_, None) => tr!("stage.managed.in_tern_s_terminals_no_folder_on").into_owned(),
	}
}

/// Answers `asked` with where `tool` stands.
fn answer(app: &mut Tern, tool: &'static Tool, asked: &Asked, report: &Report) {
	let name = tool.title;
	let (level, text, sub) = match (asked, report) {
		(Asked::Stop, Report { failed: Some(why), .. }) => (
			ToastLevel::Error,
			tr!("stage.managed.couldn_t_stop_managing", name = AsRef::<str>::as_ref(&name),),
			why.clone(),
		),
		(Asked::Stop, _) => (
			ToastLevel::Info,
			tr!("stage.managed.tern_no_longer_manages", name = AsRef::<str>::as_ref(&name)),
			match (&report.other, &report.occupant) {
				(Some(other), _) => {
					tr!("stage.managed.stays_as_it_was", other_words_other = other_words(other),)
				},
				(None, Some(occupant)) => occupant_words(tool, occupant, false),
				(None, None) => String::new(),
			},
		),
		(Asked::Install, Report { failed: Some(why), .. }) => (
			ToastLevel::Error,
			tr!("stage.managed.couldn_t_install", name = AsRef::<str>::as_ref(&name),),
			why.clone(),
		),
		(Asked::Check(_), Report { failed: Some(why), .. }) => (
			ToastLevel::Error,
			tr!("stage.managed.couldn_t_check_for_updates", name = AsRef::<str>::as_ref(&name),),
			why.clone(),
		),
		(_, Report { waiting: Some(version), .. }) => (
			ToastLevel::Info,
			tr!(
				"stage.managed.is_on_its_way",
				name = AsRef::<str>::as_ref(&name),
				version = stencil_i18n::Arg::display(&version),
			),
			tr!("stage.managed.build_stencil_so_is_making_its_update").into_owned(),
		),
		(_, Report { installed: None, occupant: Some(occupant), .. }) if occupant.held() => (
			ToastLevel::Info,
			tr!("stage.managed.tern_leaves_as_it_is", place_tool = place(tool)),
			occupant_words(tool, occupant, report.managed),
		),
		(_, Report { installed: None, no_build: true, .. }) => (
			ToastLevel::Info,
			tr!("stage.managed.no_build_to_install_yet", name = AsRef::<str>::as_ref(&name)),
			tr!("stage.managed.build_stencil_so_has_none_for_this").into_owned(),
		),
		(_, Report { installed: None, .. }) => (
			ToastLevel::Info,
			tr!("stage.managed.isn_t_installed", name = AsRef::<str>::as_ref(&name)),
			tr!("stage.managed.tern_doesn_t_manage", name = AsRef::<str>::as_ref(&name)),
		),
		(Asked::Check(was), Report { installed: Some(now), .. }) if was.as_ref() == Some(now) => {
			(ToastLevel::Info, format!("{name} is up to date"), format!("{name} {now}"))
		},
		(_, Report { installed: Some(now), via, .. }) => {
			let reach = reach(tool, report);
			let sub = match via {
				Some(via) => format!("{} · {reach}", via_words(tool, via)),
				None => reach,
			};
			(
				ToastLevel::Info,
				tr!(
					"stage.managed.installed",
					name = AsRef::<str>::as_ref(&name),
					now = AsRef::<str>::as_ref(&now),
				),
				sub,
			)
		},
	};
	stencil_kit::toast_level(&mut app.ui, level, &text, &sub);
}

/// Install `tool`: Tern manages it from now on and installs it now.
pub fn install(app: &mut Tern, tool: &Tool) {
	ask(app, tool, Asked::Install, Manager::install);
}

/// Check for `tool` updates now.
pub fn check(app: &mut Tern, tool: &Tool) {
	let installed = seen(app, tool)
		.report
		.as_ref()
		.and_then(|r| r.installed.clone());
	ask(app, tool, Asked::Check(installed), Manager::check);
}

/// Stop managing `tool`: removes what Tern made.
pub fn stop(app: &mut Tern, tool: &Tool) {
	ask(app, tool, Asked::Stop, Manager::stop);
}

/// Sends `job` to `tool`'s manager and answers once it settles; without one
/// (headless), says so.
fn ask(app: &mut Tern, tool: &Tool, asked: Asked, job: fn(&Manager)) {
	tracing::info!(tool = tool.name, ?asked, "tool action requested");
	let Some(manager) = &seen(app, tool).manager else {
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Info,
			&tr!("stage.managed.tern_can_t_manage_here", tool_title = tool.title),
			&tr!("stage.managed.only_desktop_windows_do"),
		);
		return;
	};
	job(manager);
	side(app, tool).asked = Some(asked);
}

/// Whether Tern manages `tool` (as last reported).
pub fn managed(app: &Tern, tool: &Tool) -> bool {
	seen(app, tool).report.as_ref().is_some_and(|r| r.managed)
}

/// Whether the window can manage `tool`: a running manager with a folder.
pub fn applies(app: &Tern, tool: &Tool) -> bool {
	let view = seen(app, tool);
	view.manager.is_some() && view.report.as_ref().is_none_or(|r| !r.no_root)
}

/// The palette rows' subtitle: where `tool` stands, in a few words.
pub fn summary(app: &Tern, tool: &'static Tool) -> String {
	let Some(report) = &seen(app, tool).report else {
		return String::new();
	};
	let name = tool.title;
	match (&report.busy, &report.installed) {
		(Some(Busy::Downloading { version, .. }), _) => tr!(
			"stage.managed.downloading",
			name = AsRef::<str>::as_ref(&name),
			version = stencil_i18n::Arg::display(&version),
		),
		(Some(Busy::Checking), _) => tr!("stage.managed.checking").into_owned(),
		(Some(Busy::Stopping), _) => {
			tr!("stage.managed.removing_tern_s", name = AsRef::<str>::as_ref(&name),)
		},
		(None, _) if let Some(repo) = dev(report) => {
			tr!(
				"stage.managed.runs_from_a_source_checkout",
				name = AsRef::<str>::as_ref(&name),
				shown_repo = shown(repo),
			)
		},
		(None, _) if report.occupant == Some(Occupant::Dev) => {
			tr!("stage.managed.a_local_build_at", place_tool = place(tool))
		},
		(None, _) if let Some(Occupant::Foreign(_)) = &report.occupant => {
			tr!("stage.managed.links_elsewhere", place_tool = place(tool))
		},
		(None, Some(version)) if report.managed => format!("{name} {version}"),
		(None, None) if report.managed && report.no_build => {
			tr!("stage.managed.no_build_yet").into_owned()
		},
		(None, None) if let Some(Occupant::Unmanaged { version }) = &report.occupant => {
			if let Some(version) = version {
				tr!(
					"stage.managed.at_2",
					name = AsRef::<str>::as_ref(&name),
					version = stencil_i18n::Arg::display(&version),
					place_tool = place(tool),
				)
			} else {
				tr!("stage.managed.another_install_at", place_tool = place(tool))
			}
		},
		(None, _) => report.other.as_ref().map_or_default(|other| {
			tr!(
				"stage.managed.on_path",
				other_origin_label = stencil_i18n::Arg::display(&(other.origin.label())),
			)
		}),
	}
}

/// Where `tool` stands, for the status line: a tone class, an icon and the
/// words.
pub(super) fn describe(app: &Tern, tool: &'static Tool) -> (&'static str, Icon, String) {
	let name = tool.title;
	let view = seen(app, tool);
	let Some(report) = &view.report else {
		return if view.manager.is_none() {
			("", Icon::Info, tr!("stage.managed.off_in_headless_runs").into_owned())
		} else {
			("", Icon::Clock, tr!("stage.managed.looking_for", name = AsRef::<str>::as_ref(&name)))
		};
	};
	if report.no_root {
		return (
			"warn",
			Icon::Warn,
			tr!("stage.managed.tern_has_no_folder_to_install_in", name = AsRef::<str>::as_ref(&name),),
		);
	}
	match &report.busy {
		Some(Busy::Checking) => {
			return (
				"",
				Icon::Fetch,
				tr!("stage.managed.checking_for_updates", name = AsRef::<str>::as_ref(&name),),
			);
		},
		Some(Busy::Downloading { version, received, total }) => {
			let words = if let Some(percent) = received.saturating_mul(100).checked_div(*total) {
				tr!(
					"stage.managed.downloading_2",
					name = AsRef::<str>::as_ref(&name),
					version = stencil_i18n::Arg::display(&version),
					percent_min_100 = percent.min(100),
				)
			} else {
				tr!(
					"stage.managed.downloading",
					name = AsRef::<str>::as_ref(&name),
					version = stencil_i18n::Arg::display(&version),
				)
			};
			return ("", Icon::Download, words);
		},
		Some(Busy::Stopping) => {
			return (
				"",
				Icon::Fetch,
				tr!("stage.managed.removing_tern_s", name = AsRef::<str>::as_ref(&name),),
			);
		},
		None => {},
	}
	if let Some(why) = &report.failed {
		return ("warn", Icon::Warn, why.clone());
	}
	let checked = stencil_time::ago(
		i64::try_from(crate::account::now().saturating_sub(report.checked)).unwrap_or(i64::MAX),
		0,
		stencil_time::Format::PROSE,
	);
	match (&report.installed, &report.other) {
		(_, Some(other)) if other.dev().is_some() => (
			"",
			Icon::Info,
			tr!(
				"stage.managed.runs_from",
				name = AsRef::<str>::as_ref(&name),
				other_words_other = other_words(other),
			),
		),
		(_, None) if let Some(occupant) = report.occupant.as_ref().filter(|o| o.held()) => {
			let tone = if report.managed && *occupant != Occupant::Dev {
				"warn"
			} else {
				""
			};
			(tone, Icon::Info, occupant_words(tool, occupant, report.managed))
		},
		(Some(version), Some(other)) if report.managed && other.ahead => (
			"warn",
			Icon::Warn,
			tr!(
				"stage.managed.installed_2",
				name = AsRef::<str>::as_ref(&name),
				version = stencil_i18n::Arg::display(&version),
				reach_tool_report = reach(tool, report),
			),
		),
		(Some(version), None) if report.managed && report.occupant.is_some() => (
			"warn",
			Icon::Clock,
			tr!(
				"stage.managed.installed_2",
				name = AsRef::<str>::as_ref(&name),
				version = stencil_i18n::Arg::display(&version),
				reach_tool_report = reach(tool, report),
			),
		),
		(Some(version), _) if report.managed && report.waiting.is_some() => (
			"",
			Icon::Clock,
			format!(
				"{name} {version} · {} waits for its update patch · checked {checked}",
				report.waiting.as_deref().unwrap_or_default()
			),
		),
		(Some(version), _) if report.managed => {
			let via = report
				.via
				.as_ref()
				.map_or_default(|via| format!(" · {}", via_words(tool, via)));
			let words = tr!(
				"stage.managed.checked",
				name = AsRef::<str>::as_ref(&name),
				version = stencil_i18n::Arg::display(&version),
				via = AsRef::<str>::as_ref(&via),
				reach_tool_report = reach(tool, report),
				checked = AsRef::<str>::as_ref(&checked),
			);
			("ok", Icon::Check, words)
		},
		(None, _)
			if report.managed
				&& let Some(waiting) = &report.waiting =>
		{
			(
				"",
				Icon::Clock,
				tr!(
					"stage.managed.waits_for_its_patch_checked",
					name = AsRef::<str>::as_ref(&name),
					waiting = AsRef::<str>::as_ref(&waiting),
					checked = AsRef::<str>::as_ref(&checked),
				),
			)
		},
		(None, _) if report.managed && report.no_build => (
			"",
			Icon::Clock,
			tr!(
				"stage.managed.no_build_published_for_this_machine_yet",
				name = AsRef::<str>::as_ref(&name),
				checked = AsRef::<str>::as_ref(&checked),
			),
		),
		(None, _) if report.managed => {
			("", Icon::Clock, tr!("stage.managed.not_installed_yet").into_owned())
		},
		(_, Some(other)) => (
			"",
			Icon::Info,
			tr!(
				"stage.managed.tern_doesn_t_manage_2",
				name = AsRef::<str>::as_ref(&name),
				other_words_other = other_words(other),
			),
		),
		(_, None) if let Some(occupant) = &report.occupant => (
			"",
			Icon::Info,
			tr!(
				"stage.managed.tern_doesn_t_manage_3",
				name = AsRef::<str>::as_ref(&name),
				value_2 = occupant_words(tool, occupant, false),
			),
		),
		(_, None) => {
			("", Icon::Info, tr!("stage.managed.isn_t_installed", name = AsRef::<str>::as_ref(&name),))
		},
	}
}

/// Snapshot of one managed tool's preferences UI inputs.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct ManagedToolState {
	pub name:      &'static str,
	pub installed: bool,
	pub tone:      &'static str,
	pub icon:      Icon,
	pub words:     String,
}

/// Snapshot of every managed tool provided on the document root.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct ManagedState(pub Vec<ManagedToolState>);

impl ManagedState {
	pub(super) fn for_tool(&self, tool: &'static Tool) -> Option<&ManagedToolState> {
		self.0.iter().find(|entry| entry.name == tool.name)
	}
}

/// Snapshot of every managed tool's preferences status and controls.
pub(super) fn snapshot(app: &Tern) -> ManagedState {
	ManagedState(
		TOOLS
			.iter()
			.map(|tool| {
				let (tone, icon, words) = describe(app, tool);
				ManagedToolState { name: tool.name, installed: managed(app, tool), tone, icon, words }
			})
			.collect(),
	)
}

/// Preferences › General › omp (› ovnfs, › ABKit): `tool`'s status line
/// and buttons.
pub fn section(doc: &mut Document, prefs: stencil_kit::prefs::Prefs, tool: &'static Tool) {
	let name = tool.title;
	let sec = prefs_section(doc, prefs, name);
	super::update::status_line(doc, sec, Some(tool));
	let what = match tool.kind {
		Kind::Command(_) => format!(
			"Tern installs {name} from build.stencil.so, keeps it up to date, puts it first on PATH \
			 in its terminals and links it where your shell finds it."
		),
		Kind::Engine(_) => format!(
			"Tern installs {name}, the web engine of omp's browser and Tern's web views, from \
			 build.stencil.so, keeps it up to date and links it at {}, where both find it.",
			place(tool)
		),
	};
	let after = tool
		.after_update
		.map_or_default(|after| format!(" {after}."));
	let buttons =
		actions(doc, prefs, sec, &tr!("stage.managed.managed_by_tern"), &format!("{what}{after}"));
	doc.mount_component::<Controls>(buttons, tool);
	doc.on_action::<Control>(buttons, move |doc, &action| {
		super::defer(doc, move |app| match action {
			Control::Install => install(app, tool),
			Control::Check => check(app, tool),
			Control::Stop => stop(app, tool),
		});
		true
	});
}

#[derive(Clone, Copy)]
enum Control {
	Install,
	Check,
	Stop,
}

struct Controls;

impl RetainedComponent for Controls {
	type Action = Infallible;
	type Props<'a> = &'static Tool;
	type State = &'static Tool;

	fn mount(_doc: &mut Document, buttons: NodeId, tool: &'static Tool) -> (NodeId, &'static Tool) {
		(buttons, tool)
	}

	fn patch(_doc: &mut Document, _buttons: NodeId, state: &mut &'static Tool, tool: &'static Tool) {
		*state = tool;
	}

	fn render(doc: &mut Document, buttons: NodeId, tool: &mut &'static Tool) {
		let tool = *tool;
		let installed = doc
			.use_context::<ManagedState>(buttons)
			.and_then(|s| s.for_tool(tool))
			.is_some_and(|s| s.installed);
		ui!(patch doc, buttons =>
			<div class="pf-ctl acts">
				if installed {
					<button class="btn sm" on:click={Control::Check}>
						<Icon props={Icon::Fetch}/>{tr!("stage.managed.check_for_updates")}
					</button>
					<button class="btn sm" on:click={Control::Stop}>{tr!("stage.managed.stop_managing")}</button>
				} else {
					<button class="btn sm" on:click={Control::Install}>
						<i:download/>{tr!("stage.managed.install", tool_title = tool.title)}
					</button>
				}
			</div>
		);
	}
}
