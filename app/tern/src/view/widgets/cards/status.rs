//! The Plugin segments widget's card: everything the plugins'
//! `tern.chrome.status` formatters say about the focused pane, grouped by
//! the plugin that said it, so a segment in the bar can be traced to its
//! plugin and its command read (and run) before clicking.
//!
//! - The head names the pane the segments are for (its program and directory):
//!   formatters answer for the focused pane only.
//! - One section per plugin with segments, headed by its icon and name; each
//!   segment a row: its icon on a tile in its tone, its text, and when it has a
//!   command, the command's palette label and keys. A click on such a row runs
//!   the command, as a click on the segment in the bar does.
//! - Plugins with a formatter that said nothing for this pane fold into one
//!   quiet line; one whose formatter is paused for running over its budget
//!   keeps its section, saying so.
//! - The foot says what a click does and leads to Settings › Plugins.
//!
//! With no segments at all the widget is blank, hidden from the bar, and its
//! card closes, so the card has no empty state of its own.
//!
//! The data is the formatters' cached answers ([`crate::plugins`]), so
//! reading it costs a lookup; the card rebuilds its sections only when
//! they change. Styles: `styles/cards/status.css`.

use std::{borrow::Cow, path::Path};

use stencil_i18n::tr;
use stencil_kit::Kbds;
use stencil_ui::{Document, NodeId, RetainedComponent, Tag, ui};
use tern_icons::Icon;

use super::{
	super::draw::{Act, FittedIcon},
	Card, Cx,
};
use crate::{
	plugins::{PaneInput, Segment, StatusSource},
	view::{
		Tern,
		keymap::{self, Action},
		prefs,
	},
};

/// The Plugin segments widget's card.
pub fn card() -> Box<dyn Card> {
	Box::new(Status::default())
}

/// The status card: what it shows.
#[derive(Default)]
struct Status {
	/// What the last read took.
	model: Model,
}

/// What the card shows.
#[derive(Clone, Debug, Default, PartialEq)]
struct Model {
	/// The focused pane's program and directory leaf, when a pane is focused.
	pane: Option<(String, String)>,
	/// The sections.
	view: View,
}

/// What shows under the head: the plugins' segments for the focused pane.
#[derive(Clone, Debug, Default, PartialEq)]
struct View {
	/// The plugins with segments (or a paused formatter), in plugin order.
	groups: Vec<Group>,
	/// The names of the plugins whose formatter said nothing.
	quiet:  Vec<String>,
}

/// One plugin's segments.
#[derive(Clone, Debug, PartialEq)]
struct Group {
	/// The plugin's id.
	id:     String,
	/// The plugin's name.
	name:   String,
	/// Its icon.
	icon:   Option<String>,
	/// Its formatter is paused for running over its budget.
	paused: bool,
	/// Its segments.
	rows:   Vec<Row>,
}

/// A segment as the card shows it.
#[derive(Clone, Debug, PartialEq)]
struct Row {
	/// Its text.
	text:    String,
	/// Its icon's name.
	icon:    Option<String>,
	/// Its tone (`data-tone`).
	tone:    Option<String>,
	/// The command a click runs, with its label and keycaps.
	command: Option<Run>,
}

/// A segment's command.
#[derive(Clone, Debug, PartialEq)]
struct Run {
	/// The action name ([`Act::Command`]).
	action: String,
	/// What it does, as the palette names it (else the action name).
	label:  String,
	/// The keys that run it, empty when none does.
	keys:   Vec<Cow<'static, str>>,
}

impl Card for Status {
	fn read(&mut self, cx: &Cx<'_>) -> bool {
		let model = Model { pane: cx.pane.as_ref().map(pane), view: view(cx) };
		let changed = model != self.model;
		self.model = model;
		changed
	}

	fn paint(&mut self, doc: &mut Document, body: NodeId) {
		let View { groups, quiet } = &self.model.view;
		let runs = groups
			.iter()
			.flat_map(|g| &g.rows)
			.any(|r| r.command.is_some());
		let hint = if runs {
			tr!("widgets.cards_status.click_a_segment_to_run_it")
		} else {
			tr!("widgets.cards_status.updates_as_the_pane_changes")
		};
		let quiet_line = (!groups.is_empty() && !quiet.is_empty()).then(|| {
			let verb = if quiet.len() == 1 { "has" } else { "have" };
			tr!(
				"widgets.cards_status.nothing_for_this_pane",
				value = stencil_i18n::Arg::display(&(names(quiet))),
				verb = stencil_i18n::Arg::display(&verb),
			)
		});
		ui!(patch doc, body =>
			<div>
				<div class="wgc-head">
					<span class="wgc-ico" aria-hidden="true"><i:puzzle/></span>
					<div class="wgc-name">
						<span class="wgc-title">{tr!("widgets.cards_status.plugin_segments")}</span>
						<span class="wgc-sub">
							if let Some((program, place)) = &self.model.pane {
								{tr!("widgets.cards_status.for")}
								<span class="wgc-status-m">{program.as_str()}</span>
								if !place.is_empty() {
									{tr!("widgets.cards_status.in_place")}
									<span class="wgc-status-m">{place.as_str()}</span>
								}
							} else {
								{tr!("widgets.cards_status.for_focused_pane")}
							}
						</span>
					</div>
				</div>
				<div class="wgc-status-main">
					for group in groups, key = group.id.clone() {
						<div class="wgc-sec wgc-status-group">
							<div class="wgc-sh">
								<span class="wgc-status-who">
									<span class="wgc-status-pico" aria-hidden="true">
										<FittedIcon props={group.icon.as_deref().and_then(tern_surface::icons::resolve).unwrap_or_else(|| Icon::Puzzle.any())}/>
									</span>
									<span class="wgc-status-name">{group.name.as_str()}</span>
									if group.paused {
										<span class="wgc-status-paused">{tr!("widgets.cards_status.paused")}</span>
									}
								</span>
							</div>
							if group.paused {
								<div class="wgc-status-note">
									{tr!("widgets.cards_status.its_formatter_ran_over_its_4_ms_budget_it_resumes_short")}
								</div>
							}
							for (i, r) in group.rows.iter().enumerate(), key = (i, r.command.is_some()) {
								<Seg props={r}/>
							}
						</div>
					}
					if let Some(line) = &quiet_line {
						<div class="wgc-sec wgc-status-quiet">{line.as_str()}</div>
					}
					<div class="wgc-foot">
						<span class="wgc-hint">{hint}</span>
						<button class="wgc-btn" title={tr!("widgets.cards_status.settings_plugins")}
							on:click={|doc, ev| { ev.stop(); crate::view::defer(doc, settings); }}>{tr!("widgets.editor_groups.plugins")}<i:chev-r/></button>
					</div>
				</div>
			</div>
		);
	}
}

/// One segment row: a button running its command when it has one.
struct Seg;

impl RetainedComponent for Seg {
	type Action = ();
	type Props<'a> = &'a Row;
	type State = ();

	fn mount(doc: &mut Document, parent: NodeId, row: &Row) -> (NodeId, ()) {
		let root = doc.create(if row.command.is_some() {
			Tag::Button
		} else {
			Tag::Div
		});
		doc.append(parent, root);
		paint_seg(doc, root, row);
		(root, ())
	}

	fn patch(doc: &mut Document, root: NodeId, _: &mut (), row: &Row) {
		paint_seg(doc, root, row);
	}
}

/// Draws segment `r` into `root`: its tile, text and, with a command, the
/// command's label and keys, running it on a click.
fn paint_seg(doc: &mut Document, root: NodeId, r: &Row) {
	let action = r.command.as_ref().map(|run| run.action.clone());
	ui!(patch doc, root =>
		<div class="wgc-status-seg" class:run={r.command.is_some()} data-tone={r.tone.as_deref()}
			title={r.command.as_ref().map(|run| format!("{} · {}", run.label, run.action))}
			on:click={move |doc, ev| {
				let Some(action) = action.clone() else { return };
				ev.stop();
				crate::view::defer(doc, move |app| {
					super::close(app);
					super::super::act(app, &Act::Command(action));
				});
			}}>
			<span class="wgc-status-tile" aria-hidden="true">
				if let Some(icon) = r.icon.as_deref().and_then(tern_surface::icons::named) {
					<FittedIcon props={icon.any()}/>
				} else {
					<span class="wgc-status-dot"/>
				}
			</span>
			<span class="wgc-status-text">{r.text.as_str()}</span>
			if let Some(run) = &r.command {
				<span class="wgc-status-cmd">
					<span class="wgc-status-label">{run.label.as_str()}</span>
					if !run.keys.is_empty() {
						<Kbds keys={&run.keys}/>
					}
					<span class="wgc-status-chev" aria-hidden="true"><i:chev-r/></span>
				</span>
			}
		</div>
	);
}

/// The pane's program (else its title, else its kind) and its directory's
/// leaf (`~` for the home directory).
fn pane(pane: &PaneInput) -> (String, String) {
	let program = [pane.program.as_str(), pane.title.as_str(), pane.kind]
		.into_iter()
		.find(|s| !s.is_empty())
		.unwrap_or_default()
		.to_owned();
	let home = std::env::var("HOME").ok();
	let place = if pane.cwd.is_empty() {
		String::new()
	} else if home.as_deref() == Some(pane.cwd.trim_end_matches('/')) {
		String::from("~")
	} else {
		Path::new(&pane.cwd)
			.file_name()
			.map_or_else(|| pane.cwd.clone(), |leaf| leaf.to_string_lossy().into_owned())
	};
	(program, place)
}

/// What shows under the head now (nothing without a focused pane).
fn view(cx: &Cx<'_>) -> View {
	let Some(pane) = &cx.pane else {
		return View::default();
	};
	let app = cx.app;
	let segments = app.plugins.status(pane);
	let mut groups = Vec::new();
	let mut quiet = Vec::new();
	for source in &app.plugins.status_sources() {
		let rows: Vec<Row> = segments
			.iter()
			.filter(|s| s.plugin == source.id)
			.map(|s| row(app, s))
			.collect();
		if rows.is_empty() && !source.paused {
			quiet.push(source.name.clone());
		} else {
			groups.push(group(source, rows));
		}
	}
	View { groups, quiet }
}

/// `source`'s section of `rows`.
fn group(source: &StatusSource, rows: Vec<Row>) -> Group {
	Group {
		id: source.id.clone(),
		name: source.name.clone(),
		icon: source.icon.clone(),
		paused: source.paused,
		rows,
	}
}

/// Segment `s` as a row, its command labeled as the palette labels it.
fn row(app: &Tern, s: &Segment) -> Row {
	let command = s.command.as_ref().map(|action| {
		let (label, keys) = match action.parse::<Action>() {
			Ok(parsed) => {
				let label = match &parsed {
					Action::Run(command) => command.label_in(app).into_owned(),
					Action::Plugin(name) => app
						.plugins
						.commands()
						.iter()
						.find(|c| c.action == **name)
						.map_or_else(|| action.clone(), |c| c.title.clone()),
					_ => action.clone(),
				};
				(label, keymap::shown_caps(&parsed))
			},
			Err(_) => (action.clone(), Vec::new()),
		};
		Run { action: action.clone(), label, keys }
	});
	Row { text: s.text.clone(), icon: s.icon.clone(), tone: s.tone.clone(), command }
}

/// Hides the card and opens Settings › Plugins.
fn settings(app: &mut Tern) {
	super::close(app);
	prefs::open(app, Some(prefs::Page::Plugins));
}

/// `names` as a phrase: `A`, `A and B`, `A, B and 2 more`.
fn names(names: &[String]) -> String {
	match names {
		[] => String::new(),
		[one] => one.clone(),
		[a, b] => tr!(
			"widgets.cards_status.and",
			a = stencil_i18n::Arg::display(&a),
			b = stencil_i18n::Arg::display(&b),
		),
		[a, b, rest @ ..] => tr!(
			"widgets.cards_status.and_more",
			a = stencil_i18n::Arg::display(&a),
			b = stencil_i18n::Arg::display(&b),
			value = stencil_i18n::Arg::display(&(rest.len())),
		),
	}
}

#[cfg(test)]
mod tests {
	use super::names;

	#[test]
	fn quiet_plugins_read_as_a_phrase() {
		let n = |list: &[&str]| names(&list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
		assert_eq!(n(&["Hello"]), "Hello");
		assert_eq!(n(&["Hello", "Workspaces"]), "Hello and Workspaces");
		assert_eq!(n(&["A", "B", "C", "D"]), "A, B and 2 more");
	}
}
