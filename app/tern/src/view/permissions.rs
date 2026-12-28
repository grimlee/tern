//! macOS permissions: a guide to what Tern may do in macOS's Privacy &
//! Security, for the programs Tern runs.
//!
//! Programs in Tern's panes run under the session daemon, which runs as Tern
//! ([`crate::daemon::AGENT`]), so they hold Tern's permissions. The guide
//! ([`open`]: the palette's Set up macOS permissions, Settings › General ›
//! System, and once per Mac by itself, [`offer`]) shows Tern as a tile that
//! drags into a list of System Settings, and a row for each permission tools
//! in a terminal need ([`ROWS`]). Each row opens its pane; Local Network's
//! has macOS ask again (it asks once), and Developer Tools' shows its pane,
//! which macOS hides until `sudo spctl developer-mode enable-terminal` ran:
//! in a new tab, the guide coming back once it ends ([`tick`]).
//!
//! Where macOS tells (Full Disk Access), a row shows whether Tern holds it
//! ([`stencil_window::system::System::permission`]), read again as the window
//! comes back to the front, perhaps from System Settings ([`window_focus`]).
//! Headless, the `permissions` world command opens it ([`Script`]).

use std::{
	fs::{self, File},
	io,
	path::{Path, PathBuf},
};

use stencil_harness::Settle;
use stencil_i18n::tr;
use stencil_kit::{Dialog, DialogHandle, DialogSize};
use stencil_platform::Permission;
use stencil_ui::{Document, DragData, DragOps, DropOp, EventKind, NodeId, PointerButton, ui};
use stencil_window::grammar::Grammar;
use tern_icons::Icon;

use super::Tern;
use crate::session::Launch;

/// The file in the state directory recording that the guide opened by
/// itself on this Mac ([`offer`]).
const OFFERED: &str = "permissions-offered";

/// The guide's stylesheet (`styles/permissions.css`): the kit card
/// (`.mdl.tn-perm-card`), its tile, rows and status chips.
const SHEET: stencil_ui::Sheet = stencil_ui::sheet!("../../styles/permissions.css");

/// A permission the guide walks through.
struct Row {
	/// Which.
	permission: Permission,
	/// Its pane's name in Privacy & Security.
	title:      &'static str,
	/// What programs in Tern get from it.
	why:        &'static str,
	/// How to grant it.
	how:        &'static str,
}

/// The guide's rows, in order.
const ROWS: [Row; 3] = [
	Row {
		permission: Permission::LocalNetwork,
		title:      "stage.permissions.local_network",
		why:        "stage.permissions.local_network_reason",
		how:        "stage.permissions.local_network_instruction",
	},
	Row {
		permission: Permission::FullDiskAccess,
		title:      "stage.permissions.full_disk_access",
		why:        "stage.permissions.full_disk_access_reason",
		how:        "stage.permissions.full_disk_access_instruction",
	},
	Row {
		permission: Permission::DeveloperTools,
		title:      "stage.permissions.developer_tools",
		why:        "stage.permissions.developer_tools_reason",
		how:        "stage.permissions.developer_tools_instruction",
	},
];

/// The guide's state.
#[derive(Default)]
pub struct View {
	/// The open dialog.
	dialog:  Option<DialogHandle>,
	/// The tab running `spctl`: the guide comes back once it ends.
	spctl:   Option<u64>,
	/// This window decided whether the guide opens by itself ([`offer`]).
	offered: bool,
}

/// Opens the guide; a no-op while it is open.
pub fn open(app: &mut Tern) {
	if is_open(app) {
		return;
	}
	let scope = app.ui.body();
	let dialog = Dialog::new(tr!("stage.permissions.macos_permissions"))
		.subtitle(tr!("stage.permissions.programs_you_run_in_tern_have_tern"))
		.icon(Icon::Shield)
		.size(DialogSize::Md)
		.cancel(tr!("stage.permissions.done"))
		.on_close(|doc| super::defer(doc, closed))
		.open(&mut app.ui, scope);
	app.ui.add_class(dialog.card, "tn-perm-card");
	app.ui
		.attach_component_sheets(dialog.card, "tn-perm", &[SHEET]);
	app.desktop.permissions.dialog = Some(dialog);
	show(app);
	// No row's action comes first: focus starts on Done, as on a default
	// button.
	if let Some(done) = app.ui.children(dialog.foot).last().copied() {
		app.ui.focus(done);
	}
	app.render();
}

/// Whether the guide is open.
fn is_open(app: &Tern) -> bool {
	app.desktop
		.permissions
		.dialog
		.is_some_and(|d| d.is_open(&app.ui))
}

/// Closes the guide.
fn close(app: &mut Tern) {
	if let Some(dialog) = app.desktop.permissions.dialog {
		dialog.close(&mut app.ui);
	}
	closed(app);
}

/// The guide closed: its nodes go.
fn closed(app: &mut Tern) {
	app.desktop.permissions.dialog = None;
}

/// Tern's bundle; `None` outside one (a development build, headless).
fn bundle() -> Option<PathBuf> {
	crate::firstrun::bundle_of(&std::env::current_exe().ok()?).filter(|path| path.is_dir())
}

/// Tern's tile in `parent`, which drags its bundle at `path` out of the
/// window. Returns it.
fn tile(ui: &mut Document, parent: NodeId, path: Option<PathBuf>) -> NodeId {
	let title = if path.is_some() {
		tr!("stage.permissions.drag_installed")
	} else {
		tr!("stage.permissions.drag_missing")
	};
	let root = ui!(retain ui, parent =>
		<div class="tn-perm-app" title={title} aria-label="Tern">
			<span class="tn-perm-ic" aria-hidden="true"><i:tile-shell/></span>
			<span class="tn-perm-name">"Tern"</span>
		</div>
	);
	if let Some(path) = path {
		ui.on_event(root, EventKind::PointerDown, move |doc, ev| {
			let button = ev.button;
			let path = path.clone();
			super::defer(doc, move |app| drag(app, &path, button));
		});
	} else {
		ui.add_class(root, "off");
	}
	root
}

/// Drags the bundle at `path` out of the window from a primary press: what
/// System Settings' lists take. It may be copied or linked, never moved
/// out of where it is installed.
fn drag(app: &mut Tern, path: &Path, button: PointerButton) {
	if button != PointerButton::Primary {
		return;
	}
	let data = DragData { files: vec![path.to_path_buf()], ..DragData::default() };
	app.ui
		.start_drag(data, None, DragOps::COPY.with(DropOp::Link));
}

/// Keep the draggable tile and each permission's controls while refreshing
/// the status chips. macOS doesn't report a status for every permission.
fn show(app: &mut Tern) {
	let Some(dialog) = app
		.desktop
		.permissions
		.dialog
		.filter(|d| d.is_open(&app.ui))
	else {
		return;
	};
	let now = ROWS
		.each_ref()
		.map(|row| app.system.permission(row.permission));
	let ui = &mut app.ui;
	ui!(retain ui, dialog.body =>
		<div class="tn-perm">
			<div class="tn-perm-apps" memo={true}>
				{|doc, parent| tile(doc, parent, bundle())}
				<p class="tn-perm-drag">{tr!("stage.permissions.drag_into_a_list_in_system_settings")}</p>
			</div>
			<div class="tn-perm-rows" memo={now}>
				for (row, granted) in ROWS.into_iter().zip(now), key = row.title {
					<section class="tn-perm-row" aria-label={tr!(row.title)}>
						<div class="tn-perm-text">
							<div class="tn-perm-head">
								<h3 class="tn-perm-t">{tr!(row.title)}</h3>
								<span class="tn-perm-st">
									if let Some(on) = granted {
										<span class="tn-perm-chip" class:on={on} class:off={!on}
											title={if on {
												tr!("stage.permissions.granted_detail", permission = tr!(row.title))
											} else {
												tr!("stage.permissions.not_granted_detail", permission = tr!(row.title))
											}}>
											<span class="tn-perm-dot" aria-hidden="true"/>
											{if on { tr!("stage.permissions.granted") } else { tr!("stage.permissions.not_yet") }}
										</span>
									}
								</span>
							</div>
							<p class="tn-perm-why">{tr!(row.why)}</p>
							<p class="tn-perm-how">{tr!(row.how)}</p>
						</div>
						<div class="tn-perm-acts">
							match row.permission {
								Permission::LocalNetwork => {
									<button class="btn sm quiet" title={tr!("stage.permissions.have_macos_ask_tern_again")}
										on:click={|doc, _| super::defer(doc, ask_again)}>{tr!("stage.permissions.ask_again")}</button>
								},
								Permission::DeveloperTools => {
									<button class="btn sm quiet" title={tr!("stage.permissions.runs_sudo_spctl_developer_mode_enable_terminal")}
										on:click={|doc, _| super::defer(doc, show_developer_tools)}>{tr!("stage.permissions.show_pane")}</button>
								},
								_ => {},
							}
							<button class="btn sm" title={tr!("stage.permissions.open_settings_pane", permission = tr!(row.title))}
								on:click={move |doc, _| super::defer(doc, move |app| open_pane(app, row.permission))}>
								{tr!("stage.permissions.open")}
							</button>
						</div>
					</section>
				}
			</div>
		</div>
	);
}

/// The window came back to the front, perhaps from System Settings: the
/// open guide shows the answers the window read again.
pub fn window_focus(app: &mut Tern) {
	show(app);
}

/// Has macOS ask Tern for Local Network access again. It asks once: an app
/// that answered already gets no question.
fn ask_again(app: &mut Tern) {
	app.system.request_permission(Permission::LocalNetwork);
	stencil_kit::toast(
		&mut app.ui,
		&tr!("stage.permissions.asked_macos_for_local_network_access"),
		&tr!("stage.permissions.it_asks_once_no_question_means_you"),
	);
}

/// Opens `permission`'s pane of System Settings.
fn open_pane(app: &mut Tern, permission: Permission) {
	app.system.open_permission_settings(permission);
}

/// Shows Developer Tools in Privacy & Security: closes the guide and runs
/// `sudo spctl developer-mode enable-terminal` in a new tab, which opens the
/// pane once it succeeds; the guide comes back when the tab's command ends
/// ([`tick`]).
fn show_developer_tools(app: &mut Tern) {
	let mut command = String::from("sudo spctl developer-mode enable-terminal");
	if let Some(url) = Permission::DeveloperTools.settings_url() {
		command.push_str(" && open '");
		command.push_str(url);
		command.push('\'');
	}
	close(app);
	app.desktop.permissions.spctl = app
		.session
		.new_tab_with(Launch { command: Some(command), ..Launch::default() });
	app.render();
}

/// Each frame: brings the guide back once the `spctl` tab's command ended,
/// and offers it once per Mac ([`offer`]).
pub fn tick(app: &mut Tern) {
	if let Some(pane) = app.desktop.permissions.spctl
		&& app.session.pane(pane).is_none_or(|p| p.exited.is_some())
	{
		app.desktop.permissions.spctl = None;
		open(app);
	}
	offer(app);
}

/// Opens the guide by itself, once per Mac: in a packaged desktop window,
/// once this machine's daemon settled and no sign-in card shows (one that
/// opens after covers it).
fn offer(app: &mut Tern) {
	if app.desktop.permissions.offered
		|| app.session.files.headless
		|| crate::commit().is_none()
		|| !app.session.local_settled()
		|| super::account::is_shown(app)
	{
		return;
	}
	app.desktop.permissions.offered = true;
	if first_offer() {
		open(app);
	}
}

/// Records that the guide opened by itself ([`OFFERED`] in the state
/// directory): whether this is the first time. Concurrent windows agree on
/// one; a state directory Tern can't write counts as offered, so the guide
/// never opens by itself at every launch.
fn first_offer() -> bool {
	let Some(dir) = crate::daemon::state_dir() else {
		return false;
	};
	let path = dir.join(OFFERED);
	match fs::create_dir_all(&dir).and_then(|()| File::create_new(&path)) {
		Ok(_) => true,
		Err(e) if e.kind() == io::ErrorKind::AlreadyExists => false,
		Err(e) => {
			tracing::warn!(path = %path.display(), error = %e, "cannot record the permissions guide");
			false
		},
	}
}

/// The `permissions` world command: the macOS permissions guide, with
/// Tern's answers as the script's `permission` commands give them.
#[derive(Clone, Debug, PartialEq, Eq, Grammar)]
pub enum Script {
	/// Opens the macOS permissions guide.
	#[op("permissions")]
	Open,
}

impl Script {
	/// Puts the guide in the state and settles.
	pub fn run(&self, app: &mut Tern) -> Settle<Tern> {
		match self {
			Self::Open => open(app),
		}
		app.render();
		Settle::After(300.0)
	}
}
