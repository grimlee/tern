//! Language Server widget: the focused file's server and its controls.

use stencil_i18n::tr;
use stencil_ui::{Document, NodeId, ui};
use tern_icons::Icon;

use super::{Card, Cx};
use crate::view::{
	commands::Command,
	file::lsp::{Status, focused_server, restart},
	prefs::{self, Page},
};

/// The focused source file's language server card.
pub fn card() -> Box<dyn Card> {
	Box::new(ServerCard::default())
}

#[derive(Default)]
struct ServerCard {
	state:   Option<Status>,
	enabled: bool,
	online:  bool,
	facts:   [String; 4],
	error:   String,
}

#[derive(Clone, Copy)]
enum ServerAction {
	Enable(bool),
	Restart,
	CopyError,
	Settings,
}

/// Keep retained strings without allocating on unchanged widget syncs.
fn update(slot: &mut String, text: &str) -> bool {
	if slot == text {
		return false;
	}
	text.clone_into(slot);
	true
}

impl Card for ServerCard {
	fn read(&mut self, cx: &Cx<'_>) -> bool {
		let Some(s) = focused_server(cx.app) else {
			// The face is blank; cards::give closes it without painting.
			return false;
		};
		let mut changed =
			self.state != Some(s.state) || self.enabled != s.enabled || self.online != s.online;
		self.state = Some(s.state);
		self.enabled = s.enabled;
		self.online = s.online;
		let not_reported = tr!("widgets.cards_lsp.not_reported");
		let unknown_host = tr!("widgets.cards_lsp.unknown_host");
		let host = cx
			.app
			.session
			.host(s.host)
			.map_or(unknown_host.as_ref(), |h| h.name.as_str());
		for (slot, text) in self.facts.iter_mut().zip([
			host,
			s.language,
			s.server.unwrap_or(not_reported.as_ref()),
			s.workspace.unwrap_or(not_reported.as_ref()),
		]) {
			changed |= update(slot, text);
		}
		changed | update(&mut self.error, s.error.unwrap_or_default().trim())
	}

	fn paint(&mut self, doc: &mut Document, body: NodeId) {
		let Some(state) = self.state else { return };
		let hint = match state {
			Status::Off if self.enabled => {
				tr!("widgets.cards_lsp.overrides_disabled")
			},
			_ if !self.online => tr!("widgets.cards_lsp.reconnect"),
			Status::Waiting => tr!("widgets.cards_lsp.wait_for_status"),
			_ => std::borrow::Cow::Borrowed(""),
		};
		let restart_label = match state {
			Status::Stopped => tr!("widgets.cards_lsp.start"),
			Status::Waiting | Status::Error => tr!("widgets.cards_lsp.retry"),
			_ => tr!("widgets.cards_lsp.restart"),
		};
		let labels = [
			tr!("widgets.cards_lsp.host"),
			tr!("language.label"),
			tr!("widgets.cards_lsp.server"),
			tr!("widgets.cards_lsp.workspace"),
		];
		doc.memo::<ServerAction, _>(body, (), |doc, body| {
			doc.on_action::<ServerAction>(body, |doc, &action| {
				crate::view::defer(doc, move |app| match action {
					ServerAction::Enable(enabled) => {
						if focused_server(app).is_some_and(|s| s.enabled != enabled) {
							Command::ToggleLsp.run(app);
						}
					},
					ServerAction::Restart => {
						if let Some(server) =
							focused_server(app).filter(|s| s.enabled && s.online && s.state != Status::Off)
						{
							restart(app, Some(server.block));
						}
					},
					ServerAction::CopyError => {
						if let Some(error) = focused_server(app)
							.and_then(|s| s.error)
							.filter(|e| !e.trim().is_empty())
						{
							let error = error.to_owned();
							app.ui.copy(error);
						}
					},
					ServerAction::Settings => {
						super::close(app);
						prefs::open(app, Some(Page::Files));
					},
				});
				true
			});
		});
		ui!(patch doc, body =>
			<div>
				<div class="wgc-head">
					<span class="wgc-ico" aria-hidden="true"><i:code/></span>
					<span class="wgc-title">{tr!("widgets.cards_lsp.title")}</span>
					<span class="wgc-meta wgc-lsp-state" role="status">{state.label()}</span>
				</div>
				<div class="wgc-sec wgc-lsp-facts">
					for (index, (label, text)) in labels.into_iter().zip(&self.facts).enumerate(), key = index {
						<div class="wgc-row"><span class="wgc-k">{label}</span><span class="wgc-v" title={text}>{text.as_str()}</span></div>
					}
				</div>
				<div class="wgc-empty" hidden={hint.is_empty()}>{hint}</div>
				<div class="wgc-sec" hidden={self.error.is_empty()}>
					<div class="wgc-row"><span class="wgc-k">{tr!("widgets.cards_lsp.server_error")}</span>
						<button class="wgc-btn wgc-lsp-copy" on:click={|doc, ev| { ev.stop(); doc.emit(ev.current, ServerAction::CopyError); }}><i:copy/>{tr!("widgets.cards_lsp.copy_error")}</button>
					</div>
					<div class="wgc-lsp-error">{self.error.as_str()}</div>
				</div>
				<div class="wgc-foot">
					<button class="wgc-btn wgc-lsp-enable" hidden={self.enabled} title={tr!("widgets.cards_lsp.enable_all")}
						on:click={|doc, ev| { ev.stop(); doc.emit(ev.current, ServerAction::Enable(true)); }}>{tr!("widgets.cards_lsp.enable")}</button>
					<button class="wgc-btn wgc-lsp-restart" hidden={!self.online || !self.enabled || state == Status::Off}
						on:click={|doc, ev| { ev.stop(); doc.emit(ev.current, ServerAction::Restart); }}>{restart_label}</button>
					<button class="wgc-btn wgc-lsp-settings" title={tr!("widgets.cards_lsp.settings")}
						on:click={|doc, ev| { ev.stop(); doc.emit(ev.current, ServerAction::Settings); }}>{tr!("core.commands.preferences")}</button>
					<button class="wgc-btn wgc-lsp-disable" hidden={!self.enabled} title={tr!("widgets.cards_lsp.disable_all")}
						on:click={|doc, ev| { ev.stop(); doc.emit(ev.current, ServerAction::Enable(false)); }}>{tr!("widgets.cards_lsp.disable")}</button>
				</div>
			</div>
		);
	}
}
