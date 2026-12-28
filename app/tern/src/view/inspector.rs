//! The focused chat's agent inspector. One retained list, fed by the same
//! program document as the tray and Workplane. The program still owns every
//! operation, including the addressed draft and the model picker.

mod clocks;
mod list;
mod model;
mod render;
#[cfg(all(test, native))]
mod tests;

use stencil_i18n::{Locale, active_locale};
use stencil_kit::MenuItem;
use stencil_term::{Surface, surface::InstanceUid};
use stencil_ui::{Document, Event, Key, NodeId, RetainedComponent, ScrollBlock, Tag};

use self::{
	list::{Filter, Options, Row, Sort},
	model::{Agent, Snapshot},
};
use super::{Tern, defer, menus, stage};

const SHEET: stencil_ui::Sheet = stencil_ui::sheet!("../../styles/inspector.css");

/// No scan of the scrollback to decide whether to offer the inspector.
fn live(app: &Tern, pane: u64) -> Option<&Surface> {
	app.session
		.pane(pane)?
		.term
		.as_ref()?
		.screen()
		.surfaces()
		.live()
}

pub(super) fn available(app: &Tern, pane: u64) -> bool {
	live(app, pane).is_some_and(|s| model::tray(s.doc()).is_some())
}

pub(super) fn hide(ui: &mut Document, host: NodeId) {
	clocks::hide(ui, host);
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Source {
	pane:     u64,
	instance: InstanceUid,
}

struct Input {
	source:    Source,
	owner:     NodeId,
	at:        f64,
	stamp:     model::Stamp,
	locale:    Locale,
	listening: bool,
	data:      Snapshot,
}

struct Inspector;
struct Mounted(NodeId);

/// The pane owns its navigation, not the ephemeral surface instance. The
/// stage drops this state with the pane; no second map of open panes.
#[derive(Default)]
struct Navigation {
	options:   Options,
	selected:  Option<String>,
	searching: bool,
	activity:  bool,
}

struct State {
	input:     Input,
	options:   Options,
	rows:      Vec<Row>,
	/// The selection follows the agent, not its place in the sort order.
	selected:  Option<String>,
	searching: bool,
	activity:  bool,
	field:     Option<NodeId>,
	labels:    Vec<NodeId>,
}

impl State {
	fn new(input: Input) -> Self {
		let options = Options::default();
		let rows = list::rows(&input.data.agents, &options);
		Self {
			input,
			options,
			rows,
			labels: Vec::new(),
			selected: None,
			field: None,
			searching: false,
			activity: false,
		}
	}

	fn update(&mut self, ui: &mut Document, input: Input) {
		if self.input.source.pane != input.source.pane {
			let sort = self.options.sort;
			if ui.contains(self.input.owner) {
				ui.set_state(self.input.owner, Navigation {
					options:   std::mem::take(&mut self.options),
					selected:  self.selected.take(),
					searching: self.searching,
					activity:  self.activity,
				});
			}
			let saved = ui.take_state::<Navigation>(input.owner).unwrap_or_default();
			self.options = saved.options;
			self.options.sort = sort;
			self.selected = saved.selected;
			self.searching = saved.searching;
			self.activity = saved.activity;
		}
		self.input = input;
		self.refilter();
	}

	fn selected_index(&self) -> Option<usize> {
		let id = self.selected.as_deref()?;
		self
			.rows
			.iter()
			.position(|r| self.input.data.agents[r.index].id == id)
	}

	fn agent(&self) -> Option<&Agent> {
		let i = self.selected_index()?;
		Some(&self.input.data.agents[self.rows[i].index])
	}

	fn refilter(&mut self) {
		self.rows = list::rows(&self.input.data.agents, &self.options);
		if self.selected_index().is_none() {
			self.selected = None;
			self.activity = false;
		}
	}
}

/// A token in a chat answer need not remount the list. An idle clock tick
/// need not read the document again either.
pub(super) fn sync(app: &mut Tern, host: NodeId, pane: u64) {
	let Some(term) = app.session.pane(pane).and_then(|p| p.term.as_ref()) else {
		return;
	};
	let surfaces = term.screen().surfaces();
	let Some(surface) = surfaces.live() else {
		return;
	};
	let Some(owner) = app.stage.pane_root(pane) else {
		return;
	};
	if let Some(view) = app
		.stage
		.surfaces_only_mut(pane)
		.and_then(|v| v.live_mut(term))
	{
		view.compact_tray(&mut app.ui, true);
	}
	let doc = surface.doc();
	let source = Source { pane, instance: doc.epoch().instance() };
	let stamp = model::stamp(surface.key(), doc);
	let locale = active_locale();
	let now = surfaces.clock();
	let listening = surface.listens() && !term.input_held() && !doc.has_blocking_overlay();
	let ui = &mut app.ui;
	let mounted = ui.state::<Mounted>(host).map(|m| m.0);
	if let Some(root) = mounted
		&& let Some(s) = ui.component_state::<Inspector>(root)
		&& s.input.source == source
		&& s.input.owner == owner
		&& s.input.stamp == stamp
		&& ui.state::<clocks::Clocks>(root).is_some()
		&& s.input.locale == locale
		&& s.input.listening == listening
	{
		return;
	}
	let view = app.stage.surfaces(pane).and_then(|v| v.live(term));
	let data = model::read_with_clocks(doc, now, |id| view?.elapsed_ms(id, ui.now));
	let input = Input { source, owner, at: ui.now, stamp, locale, listening, data };
	if let Some(root) = mounted {
		ui.patch_component::<Inspector>(root, input);
	} else {
		let root = ui.mount_component::<Inspector>(host, input);
		ui.set_state(host, Mounted(root));
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verb {
	Open,
	Thread,
	Steer,
	Stop,
	Model,
	Retry,
	Peek,
	Finished,
	Tape,
	Hub,
}

impl Verb {
	fn wire(self) -> &'static str {
		match self {
			Self::Open => "tray.open",
			Self::Thread => "tray.thread",
			Self::Steer => "agent.steer",
			Self::Stop => "tray.stop",
			Self::Model => "tray.model",
			Self::Retry => "tray.retry",
			Self::Peek | Self::Finished => "tray.peek",
			Self::Tape => "fleet.tape",
			Self::Hub => "agents.open",
		}
	}

	fn offered(self, data: &Snapshot, id: &str) -> bool {
		let Some(tray) = &data.tray else { return false };
		match self {
			Self::Hub => return tray.hub,
			Self::Tape => return !tray.readonly,
			Self::Finished => return data.done.is_some(),
			Self::Open
				if data
					.done
					.as_ref()
					.is_some_and(|d| d.entries.iter().any(|e| e.id == id && e.openable)) =>
			{
				return true;
			},
			_ => {},
		}
		let Some(a) = data.agents.iter().find(|a| a.id == id) else {
			return false;
		};
		match self {
			Self::Open => a.openable != Some(false),
			Self::Thread => a.acts.thread,
			Self::Peek => a.look && a.acts.peek,
			Self::Steer => !tray.readonly && a.acts.steer,
			Self::Stop => !tray.readonly && a.acts.stop,
			Self::Model => !tray.readonly && a.acts.model,
			Self::Retry => !tray.readonly && a.acts.retry,
			_ => false,
		}
	}
}

/// A click can land after a tab switch, a reconnect or the end of a turn.
/// Resolve the id and capabilities again against the live surface before
/// sending the typed action. Never put commands in the shell input stream.
fn perform(app: &mut Tern, source: Source, verb: Verb, id: &str) {
	let pane = source.pane;
	if app.session.focus_id() != Some(pane) {
		return;
	}
	let Some((term, views)) = app
		.session
		.pane_mut(pane)
		.and_then(|p| p.term.as_mut())
		.zip(app.stage.surfaces_only_mut(pane))
	else {
		return;
	};
	let surfaces = term.screen().surfaces();
	let Some(surface) = surfaces.live() else {
		return;
	};
	let doc = surface.doc();
	if doc.epoch().instance() != source.instance
		|| !surface.listens()
		|| term.input_held()
		|| doc.has_blocking_overlay()
	{
		return;
	}
	let data = model::read(doc, surfaces.clock());
	if !verb.offered(&data, id) {
		return;
	}
	let Some(tray) = data.tray else { return };
	let value = match verb {
		Verb::Tape => "on",
		Verb::Finished if tray.peek.as_deref() == Some("done") => "",
		Verb::Finished => "done",
		Verb::Peek if tray.peek.as_deref() == Some(id) => "",
		_ => id,
	};
	let event = serde_json::json!({"ev":"action", "sf":surface.id(), "id":tray.node, "act":verb.wire(), "value":value});
	views.send_event(term, event);
	if matches!(verb, Verb::Steer | Verb::Open | Verb::Model | Verb::Thread | Verb::Tape | Verb::Hub)
	{
		return_to_chat(app);
	}
}

fn return_to_chat(app: &mut Tern) {
	if super::inspector_dock::has_focus(app) {
		app.ui.blur();
	}
	stage::focus_grid(app);
}

#[derive(Clone)]
enum Action {
	Find,
	Activity,
	Search(String),
	Filter(Filter),
	SortMenu(NodeId),
	Sort(Sort),
	Fold(String),
	Select(String),
	Step(bool),
	Run(Verb, String),
	Close,
	Return,
}

impl RetainedComponent for Inspector {
	type Action = Action;
	type Props<'a> = Input;
	type State = State;

	const SHEET: Option<(&'static str, &'static stencil_ui::Sheet)> =
		Some(("tn-agent-inspector", &SHEET));

	fn mount(ui: &mut Document, host: NodeId, input: Input) -> (NodeId, State) {
		let root = ui.create(Tag::Section);
		ui.append(host, root);
		(root, State::new(input))
	}

	fn patch(ui: &mut Document, _: NodeId, s: &mut State, input: Input) {
		s.update(ui, input);
	}

	fn render(ui: &mut Document, root: NodeId, s: &mut State) {
		s.labels.resize(s.rows.len(), NodeId::default());
		render::panel(ui, root, s);
		clocks::bind(ui, root, s);
	}

	fn action(ui: &mut Document, root: NodeId, s: &mut State, action: &Action) -> bool {
		let source = s.input.source;
		match action {
			Action::Close => defer(ui, super::inspector_dock::toggle),
			Action::Return => defer(ui, return_to_chat),
			Action::Find => {
				s.searching = !s.searching;
				if s.searching {
					ui.after_layout(root, move |ui| {
						if let Some(field) = ui.component_state::<Inspector>(root).and_then(|s| s.field) {
							ui.focus(field);
						}
					});
				} else {
					s.options.query.clear();
					s.refilter();
					defer(ui, return_to_chat);
				}
			},
			Action::Search(q) => {
				s.options.query.clone_from(q);
				s.refilter();
			},
			Action::Filter(f) => {
				s.options.filter = *f;
				s.refilter();
			},
			Action::SortMenu(anchor) => {
				let (anchor, sort) = (*anchor, s.options.sort);
				defer(ui, move |app| {
					let entries = [Sort::Status, Sort::Recent, Sort::Name]
						.into_iter()
						.map(|key| {
							MenuItem::new(key.label())
								.checked(sort == key)
								.on_click(move |doc| {
									doc.emit(root, Action::Sort(key));
								})
						})
						.collect();
					menus::toggle_below(app, anchor, entries);
				});
			},
			Action::Sort(sort) => {
				s.options.sort = *sort;
				s.refilter();
			},
			Action::Fold(id) => {
				if !s.options.folded.remove(id) {
					s.options.folded.insert(id.clone());
				}
				s.refilter();
			},
			Action::Select(id) => {
				s.activity = false;
				s.selected = (s.selected.as_ref() != Some(id)).then(|| id.clone());
			},
			Action::Activity => {
				s.activity = !s.activity;
			},
			Action::Step(next) => {
				let count = s.rows.len();
				if count == 0 {
					return true;
				}
				let index = match (s.selected_index(), *next) {
					(None, true) => 0,
					(None, false) => count - 1,
					(Some(i), true) => (i + 1).min(count - 1),
					(Some(i), false) => i.saturating_sub(1),
				};
				s.activity = false;
				s.selected = Some(s.input.data.agents[s.rows[index].index].id.clone());
				let keep_field = ui.focused() == s.field;
				ui.after_layout(root, move |doc| {
					if let Some(row) = doc.get_element_by_id("tn-inspector-selected") {
						if !keep_field {
							doc.focus(row);
						}
						doc.scroll_into_view(row, ScrollBlock::Nearest);
					}
				});
			},
			Action::Run(verb, id) => {
				let (verb, id) = (*verb, id.clone());
				defer(ui, move |app| perform(app, source, verb, &id));
			},
		}
		true
	}
}

fn key(ui: &mut Document, root: NodeId, ev: &mut Event) {
	let Some(s) = ui.component_state::<Inspector>(root) else {
		return;
	};
	if ev.mods.primary || ev.mods.secondary || ev.mods.alt {
		return;
	}
	let act = match ev.key {
		Some(Key::Escape) if !s.options.query.is_empty() => Action::Search(String::new()),
		Some(Key::Escape) if s.searching => Action::Find,
		Some(Key::Escape) => Action::Return,
		Some(Key::Char('/')) if !s.searching => Action::Find,
		Some(Key::Down) => Action::Step(true),
		Some(Key::Up) => Action::Step(false),
		Some(Key::Enter) if s.field == Some(ev.target) => {
			let Some(a) = s
				.agent()
				.or_else(|| s.rows.first().map(|r| &s.input.data.agents[r.index]))
			else {
				return;
			};
			Action::Run(Verb::Open, a.id.clone())
		},
		_ => return,
	};
	ev.prevent();
	ev.stop();
	ui.emit(root, act);
}
