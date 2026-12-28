//! The Version widget's card: the Tern this window runs and where its
//! updates stand, with what to do about them.
//!
//! - The hero is the version; beside it the commit it was built from (or
//!   Development build).
//! - Where the window updates itself (the desktop), a line says where the
//!   update stands as Settings › General › Updates does: up to date and when it
//!   checked, downloading, ready to install, failed.
//! - The foot opens the release notes, then Restart to Update while a build is
//!   ready, else Check for Updates.
//!
//! Styles: `styles/cards/version.css`.

use stencil_i18n::tr;
use stencil_ui::{Document, NodeId, ui};
use tern_icons::Icon;

use super::{super::draw::Act, Card, Cx};
use crate::{view::Tern, widgets::Builtin};

/// The Version widget's card.
pub fn card() -> Box<dyn Card> {
	Box::new(Version::default())
}

/// The version card: what it shows.
#[derive(Default)]
struct Version {
	/// What it shows.
	model: Model,
}

/// What the card shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Model {
	/// The commit it was built from, else Development build.
	build:  String,
	/// Where the update stands: a tone class, an icon and the words; `None`
	/// where the window doesn't update itself.
	status: Option<(&'static str, Icon, String)>,
	/// The update button: Restart to Update while a build is ready, else Check
	/// for Updates; `None` where the window doesn't update itself.
	update: Option<Update>,
}

/// What the update button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(desktop), expect(dead_code, reason = "only desktop builds update themselves"))]
enum Update {
	/// Check for Updates.
	Check,
	/// Restart to Update.
	Restart,
}

impl Update {
	/// The command it runs, its icon and its label.
	fn parts(self) -> (&'static str, Icon, std::borrow::Cow<'static, str>) {
		match self {
			Self::Check => {
				("check_for_updates", Icon::Fetch, tr!("widgets.cards_version.check_for_updates"))
			},
			Self::Restart => {
				("restart_to_update", Icon::Download, tr!("widgets.cards_version.restart_to_update"))
			},
		}
	}
}

impl Model {
	/// What the card shows now.
	fn of(app: &Tern) -> Self {
		let build = crate::commit().map_or_else(
			|| tr!("widgets.cards_version.development_build").into_owned(),
			|commit| crate::short_commit(commit).to_owned(),
		);
		#[cfg(desktop)]
		{
			use crate::view::update;
			if update::applies(app) {
				let restart = update::pending(app).is_some();
				return Self {
					build,
					status: Some(update::describe(app)),
					update: Some(if restart {
						Update::Restart
					} else {
						Update::Check
					}),
				};
			}
		}
		#[cfg(not(desktop))]
		let _ = app;
		Self { build, status: None, update: None }
	}
}

impl Card for Version {
	fn read(&mut self, cx: &Cx<'_>) -> bool {
		let model = Model::of(cx.app);
		let changed = model != self.model;
		self.model = model;
		changed
	}

	fn paint(&mut self, doc: &mut Document, body: NodeId) {
		let m = &self.model;
		let update = m.update.map(Update::parts);
		ui!(patch doc, body =>
			<div>
				<div class="wgc-head">
					<span class="wgc-ico" aria-hidden="true"><i:{Builtin::Version.icon()}/></span>
					<span class="wgc-title">{tr!("widgets.cards_version.tern")}</span>
				</div>
				<div class="wgc-hero">
					<span class="wgc-num">{crate::VERSION}</span>
					<span class="wgc-cap">{m.build.as_str()}</span>
				</div>
				<div class="wgc-sec wgc-version-up" hidden={m.status.is_none()}>
					<div class="wgc-version-line" data-tone={m.status.as_ref().map(|(tone, ..)| *tone)}>
						if let Some((_, icon, words)) = &m.status {
							<i:{*icon}/>
							<span class="wgc-version-say">{words.as_str()}</span>
						}
					</div>
				</div>
				<div class="wgc-foot">
					<span class="wgc-hint"/>
					<button class="wgc-btn" title={tr!("widgets.cards_version.what_s_new_release_notes")}
						on:click={|doc, ev| { ev.stop(); crate::view::defer(doc, |app| run(app, "release_notes")); }}>
						<i:history/>{tr!("widgets.cards_version.release_notes")}
					</button>
					<button class="wgc-btn" hidden={m.update.is_none()}
						on:click={|doc, ev| {
							ev.stop();
							crate::view::defer(doc, |app| {
								if let Some(update) = Model::of(app).update {
									run(app, update.parts().0);
								}
							});
						}}>
						if let Some((_, icon, label)) = update {
							<i:{icon}/>{label}
						}
					</button>
				</div>
			</div>
		);
	}
}

/// Hides the card and runs command `command`, as the palette does.
fn run(app: &mut Tern, command: &str) {
	super::close(app);
	super::super::act(app, &Act::Command(command.to_owned()));
}
