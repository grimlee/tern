//! The Console panel: the message list, the filter bar and the Luau prompt,
//! in the Console tab or (under another panel) the drawer's Console tab,
//! plus the toolbar's warning and error counters.
//!
//! The list is retained and append-only: a render adds rows for the
//! entries after the last one shown, updates the last row's repeat count,
//! drops rows whose entries fell off the front, and rebuilds nothing.
//! Filters only toggle a class per row.
//!
//! Keys in the prompt: ⏎ runs, ⇧⏎ adds a line, ↑/↓ on the first/last line
//! walk the history, ⇥ completes (↑/↓ pick, ⏎/⇥ take, Esc closes the list).
//! ⌘K (Ctrl+L) clears the console.

use std::{collections::VecDeque, fmt::NumBuffer, rc::Rc};

use stencil_highlight::{self as highlight, Grammar};
use stencil_i18n::tr;
use stencil_icons::Icon;
use stencil_kit::{
	Completion, Empty, FieldAction, HistoryDirection, KeyHandled, KeyOutcome, ListboxAction,
	ListboxReveal, ListboxRow, SearchField, TextArea, TextAreaAction, TextAreaHandle,
	components::json_tree::{JsonLoads, JsonTree},
	popup::{MenuItemSpec, MenuRow, MenuSpec},
};
use stencil_ui::{Document, Event, EventKind, Key, NodeId, Tag, ui};

use super::{Entry, Kind, Model, Remote, Request, ValueKind};
use crate::{
	agent::Level,
	link::{DrawerTab, Highlight, Tab},
	view::{FrontState, Hosts, with_front},
};

/// Lines the prompt grows to before it scrolls.
const PROMPT_LINES: usize = 8;

/// Completions the list shows at most.
const SUGGESTIONS: usize = 60;

/// Which levels the list shows: Verbose, Info, Warnings, Errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Levels([bool; 4]);

impl Default for Levels {
	fn default() -> Self {
		Self([false, true, true, true])
	}
}

impl Levels {
	/// The menu's names, in order.
	const NAME_KEYS: [&'static str; 4] =
		["console.verbose", "console.info", "console.warnings", "console.errors"];

	/// Whether `level` shows.
	const fn allows(self, level: Level) -> bool {
		self.0[index(level)]
	}

	/// The button's label.
	fn label(self) -> std::borrow::Cow<'static, str> {
		match self.0 {
			[true, true, true, true] => tr!("console.all_levels"),
			[false, true, true, true] => tr!("console.default_levels"),
			[false, false, false, true] => tr!("console.errors_only"),
			[false, false, true, false] => tr!("console.warnings_only"),
			[false, false, false, false] => tr!("console.hide_all"),
			_ => tr!("console.custom_levels"),
		}
	}
}

/// `level`'s place in [`Levels`].
const fn index(level: Level) -> usize {
	match level {
		Level::Debug => 0,
		Level::Info => 1,
		Level::Warn => 2,
		Level::Error => 3,
	}
}

/// One rendered entry.
struct Row {
	/// Its entry's number.
	seq:    u64,
	/// `.dc-row`.
	node:   NodeId,
	/// The repeat badge.
	badge:  NodeId,
	/// The timestamp.
	time:   NodeId,
	/// The repeat count shown.
	count:  u32,
	/// Its level.
	level:  Level,
	/// What the text filter searches, lowercased.
	search: String,
}

/// The open completion list.
struct Suggest {
	/// The prompt text before the caret it completes.
	input: String,
	/// Where the replaced word starts.
	start: usize,
	/// The items.
	items: Vec<String>,
	/// The mounted completion popup.
	popup: Completion,
}

/// The mounted Console panel.
pub struct Panel {
	/// Its root element.
	pub root:    NodeId,
	/// The Console tab's host.
	tab_host:    NodeId,
	/// The drawer's Console host.
	drawer_host: NodeId,
	/// The drawer's note while the console shows in the main panel.
	away:        NodeId,
	/// The message list (the scroll container).
	list:        NodeId,
	/// The "older messages" line.
	elided:      NodeId,
	/// The prompt field.
	prompt:      TextAreaHandle,
	/// The text filter.
	filter:      NodeId,
	/// The levels button.
	levels_btn:  NodeId,
	/// The "N hidden" note.
	hidden:      NodeId,
	/// The timestamps toggle.
	time_btn:    NodeId,
	/// The Preserve log toggle.
	keep_btn:    NodeId,
	/// The toolbar's warning counter and its number.
	warn_issue:  (NodeId, NodeId),
	/// The toolbar's error counter and its number.
	error_issue: (NodeId, NodeId),
	/// Rendered rows, oldest first.
	rows:        VecDeque<Row>,
	/// The model version the list shows (`None`: never rendered).
	seen:        Option<u64>,
	/// The model version the counters show.
	seen_issues: Option<u64>,
	/// The clear epoch the rows belong to.
	epoch:       u64,
	/// The reveal number handled last.
	revealed:    u64,
	/// Where the root is.
	at:          Option<NodeId>,
	/// Levels shown.
	levels:      Levels,
	/// The text filter, lowercased.
	query:       String,
	/// Trees waiting for their children.
	pending:     JsonLoads<u32>,
	/// The list follows new messages (it was scrolled to the bottom).
	stick:       bool,
	/// Commands run, oldest first.
	history:     Vec<String>,
	/// The history entry the prompt shows while walking it.
	walking:     Option<usize>,
	/// The prompt text before walking the history.
	draft:       String,
	/// The prompt text a completion was asked for.
	asked:       Option<String>,
	/// The open completion list.
	open:        Option<Suggest>,
}

/// A completion list dismissed from outside: the typed hook the top
/// layer's dismiss event emits back to the panel.
#[derive(Clone, Copy, Debug)]
struct SuggestDismissed;

impl Panel {
	/// Mounts the panel into its host.
	pub fn mount(ui: &mut Document, hosts: &Hosts) -> Self {
		let tab_host = hosts.panel(Tab::Console);
		let drawer_host = hosts.drawer(DrawerTab::Console);
		let away = Empty::default()
			.title(tr!("console.open_elsewhere"))
			.skin(stencil_kit::EmptySkin { root: "dc-away", ..Default::default() })
			.mount(ui, drawer_host)
			.root;
		ui.add_class(away, "dt-empty");
		let (
			mut search_host,
			mut levels_btn,
			mut hidden,
			mut time_btn,
			mut keep_btn,
			mut list,
			mut elided,
			mut prompt_host,
		) = Default::default();
		let root = ui!(retain ui, tab_host =>
			<div class="dt-console" role="region" aria-label={tr!("console.panel_label")}
				on:keydown={|doc, ev| with_front(doc, |_, dt| key(dt, ev))}>
				<div class="dt-toolbar dc-bar" role="toolbar" aria-label={tr!("console.panel_label")}>
					<button class="dt-tool" title={tr!("console.clear_shortcut", shortcut = stencil_kit::primary_chord("K"))} aria-label={tr!("console.clear")}
						on:click={|doc, _| with_front(doc, |_, dt| dt.send(Request::Clear.into()))}><i:slash-circle/></button>
					<span class="dt-sep" aria-hidden="true"/>
					<span ref={&mut search_host} class="dc-search-host"/>
					<button ref={&mut levels_btn} class="dc-levels" title={tr!("console.log_levels")} aria-haspopup="menu"
						on:click={|doc, _| with_front(doc, |doc, dt| levels_menu(doc, dt))}>
						<span class="dc-levels-l">{tr!("console.default_levels")}</span><i:chev/></button>
					<span class="dt-fill"/>
					<span ref={&mut hidden} class="dc-hidden"/>
					<button ref={&mut time_btn} class="dt-tool" title={tr!("console.show_timestamps")}
						aria-label={tr!("console.show_timestamps")} aria-pressed="false"
						on:click={|doc, _| with_front(doc, |doc, dt| toggle_time(doc, dt))}><i:clock/></button>
					<button ref={&mut keep_btn} class="dt-tool" title={tr!("console.preserve_log_title")}
						aria-label={tr!("console.preserve_log")} aria-pressed="false"
						on:click={|doc, _| with_front(doc, |doc, dt| toggle_preserve(doc, dt))}><i:pin/></button>
				</div>
				<div ref={&mut list} class="dc-list" role="log" aria-label={tr!("console.messages")}
					on:scroll={|doc, _| with_front(doc, |doc, dt| scrolled(doc, dt))}
					on:click={|doc, ev| {
						let target = ev.target;
						with_front(doc, |doc, dt| list_click(doc, dt, target));
					}}>
					<div ref={&mut elided} class="dc-elided"/>
				</div>
				<div ref={&mut prompt_host} class="dc-prompt"/>
			</div>
		);
		let filter_root = ui.mount_component::<SearchField<()>>(
			search_host,
			SearchField::<()>::default().label(tr!("console.filter")),
		);
		ui.on_action::<FieldAction>(filter_root, |doc, action| {
			if matches!(action, FieldAction::Input(_)) {
				with_front(doc, |doc, dt| filtered(doc, dt));
				true
			} else {
				false
			}
		});
		let filter = ui
			.component_state::<SearchField<()>>(filter_root)
			.expect("console filter mounted")
			.field();
		ui.add_class(filter.root, "dc-search");
		ui.add_class(filter.input, "dc-filter");
		let prompt_root = ui.mount_component::<TextArea<()>>(
			prompt_host,
			TextArea::<()>::default()
				.label(tr!("console.prompt"))
				.placeholder(tr!("console.prompt_placeholder"))
				.spellcheck(false)
				.max_rows(PROMPT_LINES),
		);
		let prompt = ui
			.component_state::<TextArea<()>>(prompt_root)
			.expect("console prompt mounted")
			.area();
		ui.on_action::<TextAreaAction>(prompt_root, |doc, _| {
			with_front(doc, |doc, dt| typed(doc, dt));
			true
		});
		let prompt_input = prompt.input;
		ui.on(prompt_input, EventKind::KeyDown, move |doc, ev: &mut Event| {
			let mut handled = false;
			with_front(doc, |doc, dt| {
				if prompt_key(doc, dt, ev) == KeyHandled::Handled {
					handled = true;
					return;
				}
				let mods = ev.mods;
				match ev.key {
					Some(Key::Enter) if !mods.shift && !mods.alt && !mods.primary && !mods.secondary => {
						let code = doc.input_value(prompt_input).to_owned();
						handled = true;
						run(doc, dt, &code);
					},
					Some(Key::Up) if !mods.shift && !mods.alt && !mods.primary && !mods.secondary => {
						let value = doc.input_value(prompt_input).to_owned();
						let caret = doc.node(prompt_input).input().caret().min(value.len());
						if !value[..caret].contains('\n')
							&& let Some(text) = walk(dt, HistoryDirection::Older, &value)
						{
							handled = true;
							let handle = dt.panels.console.prompt;
							handle.set_value(doc, &text);
						}
					},
					Some(Key::Down) if !mods.shift && !mods.alt && !mods.primary && !mods.secondary => {
						let value = doc.input_value(prompt_input).to_owned();
						let caret = doc.node(prompt_input).input().caret().min(value.len());
						if !value[caret..].contains('\n')
							&& let Some(text) = walk(dt, HistoryDirection::Newer, &value)
						{
							handled = true;
							let handle = dt.panels.console.prompt;
							handle.set_value(doc, &text);
						}
					},
					_ => {},
				}
			});
			if handled {
				ev.prevent();
				ev.stop();
			}
		});
		ui.add_class(prompt.root, "dc-area");
		ui.add_class(prompt.input, "dc-input");
		ui!(retain ui, prompt.prefix => <span class="dc-chev" aria-hidden="true"><i:chev-r/></span>);
		let (warn_issue, error_issue) = mount_issues(ui, hosts.issues);
		ui.on_action(root, |doc, _: &SuggestDismissed| {
			with_front(doc, |_, dt| {
				dt.panels.console.open = None;
				dt.panels.console.asked = None;
			});
			true
		});
		Self {
			root,
			tab_host,
			drawer_host,
			away,
			list,
			elided,
			prompt,
			filter: filter.input,
			levels_btn,
			hidden,
			time_btn,
			keep_btn,
			warn_issue,
			error_issue,
			rows: VecDeque::new(),
			seen: None,
			seen_issues: None,
			epoch: 0,
			revealed: 0,
			at: Some(tab_host),
			levels: Levels::default(),
			query: String::new(),
			pending: JsonLoads::default(),
			stick: true,
			history: Vec::new(),
			walking: None,
			draft: String::new(),
			asked: None,
			open: None,
		}
	}

	/// Renders what the agent published.
	pub(crate) fn render(ui: &mut Document, dt: &mut FrontState) {
		let view = dt.view();
		place(ui, dt, view.tab == Tab::Console, view.drawer_shows(DrawerTab::Console));
		let link = Rc::clone(&dt.link);
		let reveal = {
			let link = link.borrow();
			let model = &link.model.console;
			let p = &mut dt.panels.console;
			if p.seen_issues != Some(model.version) {
				p.seen_issues = Some(model.version);
				counters(ui, p, model);
			}
			if view.console_shows() && p.seen != Some(model.version) {
				p.seen = Some(model.version);
				sync(ui, p, model);
			}
			let reveal = (model.reveal.0 != p.revealed)
				.then_some(model.reveal.1)
				.flatten();
			p.revealed = model.reveal.0;
			reveal
		};
		if let Some(node) = reveal {
			dt.reveal_node(ui, node);
		}
		complete(ui, dt);
	}
}

/// Keeps the prompt and its history when the shell is remounted.
pub(crate) fn preserve_for_locale(ui: &mut Document, dt: &mut FrontState, new: &mut Panel) {
	close_list(ui, dt);
	let old = &mut dt.panels.console;
	new.history = std::mem::take(&mut old.history);
	new.walking = old.walking;
	new.draft = std::mem::take(&mut old.draft);
	new.levels = old.levels;
	new.query = std::mem::take(&mut old.query);
	new.revealed = old.revealed;
	let text = old.prompt.value(ui);
	new.prompt.set_value(ui, &text);
	let filter = ui.input_value(old.filter).to_owned();
	ui.set_input_value(new.filter, &filter);
	let label = first_child(ui, new.levels_btn);
	ui.set_text(label, &new.levels.label());
}

impl From<Request> for crate::Request {
	fn from(request: Request) -> Self {
		Self::Console(request)
	}
}

/// Moves the root into the Console tab or the drawer, whichever shows it.
fn place(ui: &mut Document, dt: &mut FrontState, main: bool, drawer: bool) {
	let p = &mut dt.panels.console;
	let host = if main {
		p.tab_host
	} else if drawer {
		p.drawer_host
	} else {
		p.at = None;
		return;
	};
	if p.at == Some(host) {
		return;
	}
	let (root, away, prompt, list, stick) = (p.root, p.away, p.prompt, p.list, p.stick);
	p.at = Some(host);
	ui.append(host, root);
	ui.toggle_class(away, "on", main);
	prompt.focus(ui);
	if stick {
		ui.scroll_to(list, 0.0, f32::MAX, stencil_ui::ScrollBehavior::Instant);
	}
}

/// The toolbar's warning and error counters, in `host`.
fn mount_issues(ui: &mut Document, host: NodeId) -> ((NodeId, NodeId), (NodeId, NodeId)) {
	let (mut warn, mut warn_n, mut error, mut error_n) = Default::default();
	ui!(retain ui, host =>
		<span class="dc-issues">
			<button ref={&mut warn} class="dc-issue warn" title={tr!("console.warnings_title")}
				aria-label={tr!("console.warnings")}
				on:click={|doc, _| with_front(doc, |doc, dt| show_only(doc, dt, Level::Warn))}>
				<i:warn/><span ref={&mut warn_n} class="dc-issue-n"/></button>
			<button ref={&mut error} class="dc-issue error" title={tr!("console.errors_title")}
				aria-label={tr!("console.errors")}
				on:click={|doc, _| with_front(doc, |doc, dt| show_only(doc, dt, Level::Error))}>
				<i:x-circle/><span ref={&mut error_n} class="dc-issue-n"/></button>
		</span>
	);
	((warn, warn_n), (error, error_n))
}

/// Updates the toolbar's counters.
fn counters(ui: &mut Document, p: &Panel, model: &Model) {
	for ((button, number), count, label, title) in [
		(p.warn_issue, model.warnings, "console.warning_count", "console.warning_count_title"),
		(p.error_issue, model.errors, "console.error_count", "console.error_count_title"),
	] {
		ui.toggle_class(button, "on", count > 0);
		ui.set_text(number, count.format_into(&mut NumBuffer::new()));
		ui.set_attr(button, "aria-label", tr!(label, count = count));
		ui.set_attr(button, "title", tr!(title, count = count));
	}
}

/// Opens the Console showing only `level`.
fn show_only(ui: &mut Document, dt: &mut FrontState, level: Level) {
	let mut levels = [false; 4];
	levels[index(level)] = true;
	dt.panels.console.levels = Levels(levels);
	dt.show(ui, Tab::Console);
	refilter(ui, dt);
}

/// Brings the rows in line with `model`.
fn sync(ui: &mut Document, p: &mut Panel, model: &Model) {
	if p.epoch != model.epoch {
		p.epoch = model.epoch;
		for row in p.rows.drain(..) {
			ui.remove(row.node);
		}
		p.pending.clear();
		p.stick = true;
	}
	let first = model.entries.front().map_or(u64::MAX, |e| e.seq);
	while let Some(row) = p.rows.pop_front_if(|r| r.seq < first) {
		ui.remove(row.node);
	}
	if let Some(last) = p.rows.back_mut()
		&& let Ok(at) = model.entries.binary_search_by_key(&last.seq, |e| e.seq)
	{
		let entry = &model.entries[at];
		if entry.count != last.count {
			last.count = entry.count;
			ui.set_text(last.badge, entry.count.format_into(&mut NumBuffer::new()));
			ui.toggle_class(last.node, "rep", entry.count > 1);
			ui.set_text(last.time, &entry.time);
		}
	}
	let after = p.rows.back().map_or_default(|r| r.seq);
	let start = model.entries.partition_point(|e| e.seq <= after);
	let mut code = Vec::new();
	for entry in model.entries.range(start..) {
		let row = row(ui, p.list, entry, &mut code);
		let shown = visible(p, &row);
		ui.toggle_class(row.node, "off", !shown);
		p.rows.push_back(row);
	}
	if !code.is_empty() {
		highlight::fill(ui, Grammar::Name("lua".to_owned()), code);
	}
	ui.toggle_class(p.elided, "on", model.dropped > 0);
	if model.dropped > 0 {
		ui.set_text(p.elided, &tr!("console.older_messages", count = model.dropped));
	}
	p.pending.resolve(|kids, id| match model.props.get(id) {
		Some(props) => {
			for prop in props {
				let line = ui.create(Tag::Div);
				ui.add_class(line, "dc-prop");
				let key = ui.create(Tag::Span);
				ui.add_class(key, "dc-key");
				ui.append_text(key, &prop.key);
				ui.append(line, key);
				ui.append_text(line, ": ");
				value(ui, line, &prop.value);
				ui.append(kids, line);
			}
			if props.is_empty() {
				let none = ui.create(Tag::Div);
				ui.add_class(none, "dc-prop");
				ui.add_class(none, "dc-none");
				ui.append_text(none, &tr!("console.expired_children"));
				ui.append(kids, none);
			}
			true
		},
		None => false,
	});
	hidden_note(ui, p);
	if p.stick {
		ui.scroll_to(p.list, 0.0, f32::MAX, stencil_ui::ScrollBehavior::Instant);
	}
}

/// Builds the row of `entry` at the end of `list`; code lines to highlight
/// go to `code`.
fn row(ui: &mut Document, list: NodeId, entry: &Entry, code: &mut Vec<(NodeId, String)>) -> Row {
	let kind = match entry.kind {
		Kind::Input => "dc-in",
		Kind::Result => "dc-out",
		Kind::Log => "dc-log",
	};
	let level = match entry.level {
		Level::Debug => "lv-debug",
		Level::Info => "lv-info",
		Level::Warn => "lv-warn",
		Level::Error => "lv-error",
	};
	let node = ui.create(Tag::Div);
	ui.append(list, node);
	let (mut gutter, mut badge, mut time, mut msg, mut src) = Default::default();
	ui!(patch ui, node =>
		<div class="dc-row" role="listitem">
			<span ref={&mut gutter} class="dc-gut" aria-hidden="true"/>
			<span ref={&mut badge} class="dc-count"/>
			<span ref={&mut time} class="dc-time"/>
			<div ref={&mut msg} class="dc-msg"/>
			<span ref={&mut src} class="dc-src"/>
		</div>
	);
	ui.add_class(node, kind);
	ui.add_class(node, level);
	ui.toggle_class(node, "rep", entry.count > 1);
	ui.set_text(badge, entry.count.format_into(&mut NumBuffer::new()));
	ui.set_text(time, &entry.time);
	let icon = match (entry.kind, entry.level) {
		(Kind::Input, _) => Some(Icon::ChevR),
		(Kind::Result, _) => Some(Icon::Back),
		(_, Level::Warn) => Some(Icon::Warn),
		(_, Level::Error) => Some(Icon::XCircle),
		_ => None,
	};
	if let Some(icon) = icon {
		ui.mount_component::<Icon>(gutter, icon);
	}
	if entry.source.is_empty() {
		ui.add_class(src, "none");
	} else {
		ui.set_text(src, &entry.source);
		ui.set_attr(src, "title", entry.source.clone());
	}
	let mut search = entry.text.to_lowercase();
	if entry.kind == Kind::Input {
		let block = ui.create(Tag::Div);
		ui.add_class(block, "dc-code");
		for line in entry.text.lines() {
			let node = ui.create(Tag::Div);
			ui.add_class(node, "dc-line");
			ui.append_text(node, line);
			ui.append(block, node);
			code.push((node, line.to_owned()));
		}
		ui.append(msg, block);
	} else {
		if !entry.text.is_empty() {
			let text = ui.create(Tag::Span);
			ui.add_class(text, "dc-text");
			ui.append_text(text, &entry.text);
			ui.append(msg, text);
		}
		for v in &entry.values {
			if !ui.children(msg).is_empty() && v.kind != ValueKind::Text {
				ui.append_text(msg, " ");
			}
			value(ui, msg, v);
			search.push(' ');
			search.push_str(&v.text.to_lowercase());
		}
		if !entry.trace.is_empty() {
			let trace = ui.create(Tag::Div);
			ui.add_class(trace, "dc-trace");
			for frame in &entry.trace {
				let line = ui.create(Tag::Div);
				ui.append_text(line, frame);
				ui.append(trace, line);
			}
			ui.append(msg, trace);
		}
	}
	search.push(' ');
	search.push_str(&entry.source.to_lowercase());
	Row { seq: entry.seq, node, badge, time, count: entry.count, level: entry.level, search }
}

/// Appends the widget of value `v` to `parent`: a link for an element, a
/// disclosure tree for a value with children, a colored token otherwise.
fn value(ui: &mut Document, parent: NodeId, v: &Remote) {
	let label = |ui: &mut Document, at: NodeId| {
		if v.kind == ValueKind::Element {
			element_label(ui, at, &v.text);
		} else {
			ui.append_text(at, &v.text);
		}
	};
	let Some(id) = v.id else {
		if let (ValueKind::Element, Some(node)) = (v.kind, v.node) {
			let link = ui.create(Tag::Button);
			ui.add_class(link, "dc-el");
			ui.set_attr(link, "title", tr!("application.reveal_in_elements"));
			label(ui, link);
			element_events(ui, link, node);
			ui.append(parent, link);
			return;
		}
		let token = ui.create(Tag::Span);
		ui.add_class(token, "dc-v");
		ui.add_class(token, kind_class(v.kind));
		label(ui, token);
		ui.append(parent, token);
		return;
	};
	let root = ui.create(Tag::Span);
	ui.append(parent, root);
	let (mut head, mut kids) = Default::default();
	ui!(patch ui, root =>
		<span class="dc-tree">
			<button ref={&mut head} class="dc-tw" aria-expanded="false"><i:chev-r/></button>
			<div ref={&mut kids} class="dc-kids" role="group"/>
		</span>
	);
	let token = ui.create(Tag::Span);
	ui.add_class(token, "dc-v");
	ui.add_class(token, kind_class(v.kind));
	label(ui, token);
	ui.append(head, token);
	let tree = JsonTree::retained(root);
	ui.on(head, EventKind::Click, move |doc, ev| {
		ev.stop();
		with_front(doc, |doc, dt| toggle(doc, dt, &tree, kids, id));
	});
	if let Some(node) = v.node {
		ui.set_attr(head, "title", tr!("console.expand_title"));
		element_events(ui, head, node);
	}
}

/// `<div#app.card>` with the tag in the tag color.
fn element_label(ui: &mut Document, at: NodeId, text: &str) {
	let split = text.find(['#', '.']).unwrap_or(text.len());
	let (tag, rest) = text.split_at(split);
	for (class, part) in [("dt-tag", "<"), ("dt-tag", tag), ("dt-attr", rest), ("dt-tag", ">")] {
		if part.is_empty() {
			continue;
		}
		let span = ui.create(Tag::Span);
		ui.add_class(span, class);
		ui.append_text(span, part);
		ui.append(at, span);
	}
}

/// Hover highlights element `node` in the inspected window; a click (a
/// double-click on a disclosure) reveals it in Elements.
fn element_events(ui: &mut Document, at: NodeId, node: NodeId) {
	ui.on(at, EventKind::PointerEnter, move |doc, _| {
		with_front(doc, |_, dt| {
			dt.send(crate::Request::Highlight(Some(Highlight::Node(node))));
		});
	});
	ui.on(at, EventKind::PointerLeave, |doc, _| {
		with_front(doc, |_, dt| dt.send(crate::Request::Highlight(None)));
	});
	let reveal = move |doc: &mut Document, ev: &mut Event| {
		ev.stop();
		with_front(doc, |doc, dt| {
			dt.send(crate::Request::Highlight(None));
			dt.reveal_node(doc, node);
		});
	};
	if ui.has_class(at, "dc-tw") {
		ui.on(at, EventKind::DblClick, reveal);
	} else {
		ui.on(at, EventKind::Click, reveal);
	}
}

/// The class coloring a value of `kind`.
const fn kind_class(kind: ValueKind) -> &'static str {
	match kind {
		ValueKind::Nil => "k-nil",
		ValueKind::Boolean => "k-bool",
		ValueKind::Number => "k-num",
		ValueKind::String => "k-str",
		ValueKind::Text => "k-text",
		ValueKind::Function => "k-fn",
		ValueKind::Table => "k-table",
		ValueKind::Element => "k-el",
		ValueKind::Other => "k-other",
	}
}

/// Opens or closes a value tree, asking the agent for its children the
/// first time.
fn toggle(ui: &mut Document, dt: &mut FrontState, tree: &JsonTree, kids: NodeId, id: u32) {
	let Some(head) = ui.children(tree.root).first().copied() else {
		return;
	};
	let p = &mut dt.panels.console;
	if tree.toggle_retained_load(ui, head, kids, &mut p.pending, id) {
		p.seen = None;
		if dt.link.borrow().model.console.props.contains_key(&id) {
			Panel::render(ui, dt);
		} else {
			dt.send(Request::Expand(id).into());
		}
	}
}

/// Whether `row` passes the filters.
fn visible(p: &Panel, row: &Row) -> bool {
	p.levels.allows(row.level) && (p.query.is_empty() || row.search.contains(&p.query))
}

/// Applies the filters to every row.
fn refilter(ui: &mut Document, dt: &FrontState) {
	let p = &dt.panels.console;
	for row in &p.rows {
		ui.toggle_class(row.node, "off", !visible(p, row));
	}
	let label = first_child(ui, p.levels_btn);
	ui.set_text(label, &p.levels.label());
	hidden_note(ui, p);
}

/// Updates the "N hidden" note.
fn hidden_note(ui: &mut Document, p: &Panel) {
	let hidden = p.rows.iter().filter(|r| !visible(p, r)).count();
	ui.toggle_class(p.hidden, "on", hidden > 0);
	if hidden > 0 {
		ui.set_text(p.hidden, &tr!("console.hidden_count", count = hidden));
	}
}

/// The first child of `node` (the label span of a button).
fn first_child(ui: &Document, node: NodeId) -> NodeId {
	ui.children(node).first().copied().unwrap_or(node)
}

/// The filter field changed.
fn filtered(ui: &mut Document, dt: &mut FrontState) {
	let filter = dt.panels.console.filter;
	dt.panels.console.query = ui.input_value(filter).trim().to_lowercase();
	refilter(ui, dt);
}

/// The levels menu.
fn levels_menu(ui: &mut Document, dt: &mut FrontState) {
	let levels = dt.panels.console.levels;
	let mut actions: Vec<Rc<dyn Fn(&mut Document, &mut FrontState)>> = Vec::new();
	let mut items = Vec::with_capacity(Levels::NAME_KEYS.len() + 2);
	for (i, name) in Levels::NAME_KEYS.iter().enumerate() {
		let key = actions.len().to_string();
		actions.push(Rc::new(move |doc, dt| {
			let p = &mut dt.panels.console;
			p.levels.0[i] = !p.levels.0[i];
			refilter(doc, dt);
		}));
		items.push(MenuItemSpec::Row(MenuRow {
			key,
			label: tr!(*name).into_owned(),
			checked: Some(levels.0[i]),
			..Default::default()
		}));
	}
	items.push(MenuItemSpec::Separator);
	let reset_key = actions.len().to_string();
	actions.push(Rc::new(|doc, dt| {
		dt.panels.console.levels = Levels::default();
		refilter(doc, dt);
	}));
	items.push(MenuItemSpec::Row(MenuRow {
		key: reset_key,
		label: tr!("console.default_levels").into_owned(),
		..Default::default()
	}));
	let spec =
		MenuSpec { items, label: Some(tr!("console.log_levels").into_owned()), ..Default::default() };
	let anchor = dt.panels.console.levels_btn;
	dt.open_menu_below(ui, spec, actions, anchor);
}

/// Shows or hides the timestamps.
fn toggle_time(ui: &mut Document, dt: &FrontState) {
	let p = &dt.panels.console;
	let on = !ui.has_class(p.root, "stamps");
	let (root, button) = (p.root, p.time_btn);
	ui.toggle_class(root, "stamps", on);
	ui.toggle_class(button, "on", on);
	ui.set_attr(button, "aria-pressed", if on { "true" } else { "false" });
}

/// Turns Preserve log on or off.
fn toggle_preserve(ui: &mut Document, dt: &mut FrontState) {
	let button = dt.panels.console.keep_btn;
	let on = !ui.has_class(button, "on");
	ui.toggle_class(button, "on", on);
	ui.set_attr(button, "aria-pressed", if on { "true" } else { "false" });
	dt.send(Request::Preserve(on).into());
}

/// The list scrolled: it follows new messages while at the bottom.
fn scrolled(ui: &Document, dt: &mut FrontState) {
	let list = dt.panels.console.list;
	let top = ui.node(list).scroll[1];
	let max = ui.max_scroll(list)[1];
	dt.panels.console.stick = top >= max - 4.0;
}

/// A click on the list's empty space focuses the prompt.
fn list_click(ui: &mut Document, dt: &FrontState, target: NodeId) {
	let p = &dt.panels.console;
	if target == p.list && ui.focused() != Some(p.prompt.input) {
		let prompt = p.prompt;
		prompt.focus(ui);
	}
}

/// The panel's own keys: ⌘K and ⌃L clear (Ctrl+K and Ctrl+L on a PC).
fn key(dt: &mut FrontState, ev: &mut Event) {
	let Some(Key::Char(c)) = ev.key else {
		return;
	};
	let mods = ev.mods;
	// A PC's Ctrl is the command key: hosts report it as `primary`.
	let ctrl = if cfg!(target_os = "macos") {
		mods.secondary && !mods.primary
	} else {
		mods.primary && !mods.secondary
	};
	let clear = (mods.primary && !mods.shift && c.eq_ignore_ascii_case(&'k'))
		|| (ctrl && c.eq_ignore_ascii_case(&'l'));
	if clear {
		ev.prevent();
		ev.stop();
		dt.send(Request::Clear.into());
	}
}

/// Routes completion keys before the textarea handles submit and history.
fn prompt_key(ui: &mut Document, dt: &mut FrontState, ev: &Event) -> KeyHandled {
	if let Some(open) = &dt.panels.console.open {
		match open.popup.key(ui, ev) {
			KeyOutcome::Select(index) => {
				if let Some(open) = &mut dt.panels.console.open {
					open.popup.select(ui, index, ListboxReveal::Nearest);
				}
				return KeyHandled::Handled;
			},
			KeyOutcome::Accept(index) => {
				accept(ui, dt, index);
				return KeyHandled::Handled;
			},
			KeyOutcome::Dismiss => {
				close_list(ui, dt);
				return KeyHandled::Handled;
			},
			KeyOutcome::Ignored => {},
		}
	}
	if ev.key == Some(Key::Enter)
		&& !ev.mods.shift
		&& !ev.mods.alt
		&& (ev.mods.primary || ev.mods.secondary)
	{
		let value = ui.input_value(dt.panels.console.prompt.input).to_owned();
		run(ui, dt, &value);
		return KeyHandled::Handled;
	}
	if ev.key == Some(Key::Tab) && !ev.mods.shift && !ev.mods.primary && !ev.mods.secondary {
		let prompt = dt.panels.console.prompt.input;
		let value = ui.input_value(prompt);
		let caret = ui.node(prompt).input().caret().min(value.len());
		let before = value[..caret].to_owned();
		dt.panels.console.asked = Some(before.clone());
		dt.send(Request::Complete(before).into());
		return KeyHandled::Handled;
	}
	KeyHandled::Continue
}

/// Runs the prompt's code.
fn run(ui: &mut Document, dt: &mut FrontState, code: &str) {
	if code.trim().is_empty() {
		return;
	}
	let p = &mut dt.panels.console;
	if p.history.last().map(String::as_str) != Some(code) {
		p.history.push(code.to_owned());
	}
	p.walking = None;
	p.draft.clear();
	p.stick = true;
	close_list(ui, dt);
	let prompt = dt.panels.console.prompt;
	prompt.set_value(ui, "");
	dt.send(Request::Eval(code.to_owned()).into());
}

/// Steps through the command history.
fn walk(dt: &mut FrontState, direction: HistoryDirection, value: &str) -> Option<String> {
	let p = &mut dt.panels.console;
	let next = match (p.walking, direction) {
		(None, HistoryDirection::Older) if !p.history.is_empty() => {
			value.clone_into(&mut p.draft);
			Some(p.history.len() - 1)
		},
		(Some(at), HistoryDirection::Older) => Some(at.saturating_sub(1)),
		(Some(at), HistoryDirection::Newer) if at + 1 < p.history.len() => Some(at + 1),
		(Some(_), HistoryDirection::Newer) => None,
		_ => return None,
	};
	let text = next.map_or_else(|| p.draft.clone(), |at| p.history[at].clone());
	p.walking = next;
	Some(text)
}

/// The prompt changed: refines an open completion list.
fn typed(ui: &Document, dt: &mut FrontState) {
	if dt.panels.console.open.is_none() {
		return;
	}
	let prompt = dt.panels.console.prompt.input;
	let value = ui.input_value(prompt);
	let caret = ui.node(prompt).input().caret().min(value.len());
	let before = value[..caret].to_owned();
	dt.panels.console.asked = Some(before.clone());
	dt.send(Request::Complete(before).into());
}

/// Shows completions that answer the last Tab.
fn complete(ui: &mut Document, dt: &mut FrontState) {
	let (input, start, items) = {
		let link = dt.link.borrow();
		let completion = &link.model.console.completion;
		if dt.panels.console.asked.as_deref() != Some(completion.input.as_str()) {
			return;
		}
		let items: Vec<String> = completion.items.iter().take(SUGGESTIONS).cloned().collect();
		(completion.input.clone(), completion.start, items)
	};
	dt.panels.console.asked = None;
	match items.len() {
		0 => close_list(ui, dt),
		1 if dt.panels.console.open.is_none() => {
			if items[0] != input[start..] {
				apply(ui, dt, &input, start, &items[0]);
			}
		},
		_ => {
			let at = dt
				.panels
				.console
				.open
				.as_ref()
				.and_then(|s| items.iter().position(|i| *i == s.items[s.popup.sel(ui)]))
				.unwrap_or(0);
			if let Some(old) = dt.panels.console.open.take() {
				old.popup.remove(ui);
			}
			let rows: Vec<ListboxRow> = items
				.iter()
				.map(|item| ListboxRow { label: item.clone(), ..Default::default() })
				.collect();
			let prompt = dt.panels.console.prompt;
			let caret = prompt
				.caret_rect(ui)
				.unwrap_or_else(|| ui.rect(prompt.input).raw());
			let popup = Completion::mount_capped(
				ui,
				"dc-suggest",
				&tr!("console.completions"),
				&rows,
				caret,
				SUGGESTIONS,
			);
			ui.on_action(popup.root(), |doc, action: &ListboxAction| {
				if let ListboxAction::Activate(index, _) = *action {
					with_front(doc, |doc, dt| accept(doc, dt, index));
				}
				true
			});
			popup.attach_anchor(ui, prompt.input);
			popup.select(ui, at, ListboxReveal::Nearest);
			let root = popup.root();
			let console_root = dt.panels.console.root;
			dt.panels.console.open = Some(Suggest { input, start, items, popup });
			ui.show_top_layer(
				root,
				stencil_ui::top_layer::LayerTier::Popover,
				stencil_ui::top_layer::InputTrap::None,
			);
			ui.set_layer_light_dismiss(root, Some(prompt.input));
			ui.on_event(root, EventKind::Dismiss, move |doc, ev| {
				if ev.target == root {
					ev.prevent();
					doc.retire_top_layer(root);
					doc.remove(root);
					doc.emit(console_root, SuggestDismissed);
				}
			});
		},
	}
}

/// Takes the selected completion.
fn accept(ui: &mut Document, dt: &mut FrontState, index: usize) {
	let Some(open) = dt.panels.console.open.take() else {
		return;
	};
	if let Some(item) = open.items.get(index) {
		apply(ui, dt, &open.input, open.start, item);
	}
	open.popup.remove(ui);
}

/// Closes the completion list.
fn close_list(ui: &mut Document, dt: &mut FrontState) {
	if let Some(open) = dt.panels.console.open.take() {
		open.popup.remove(ui);
	}
	dt.panels.console.asked = None;
}

/// Replaces the word starting at `start` of the prompt text `input`
/// (before the caret) with `item`, keeping the text after the caret.
fn apply(ui: &mut Document, dt: &mut FrontState, input: &str, start: usize, item: &str) {
	let prompt = dt.panels.console.prompt.input;
	let value = ui.input_value(prompt).to_owned();
	let caret = ui.node(prompt).input().caret().min(value.len());
	let tail = if value.starts_with(input) {
		&value[input.len().max(caret)..]
	} else {
		&value[caret..]
	};
	let head = format!("{}{item}", &input[..start.min(input.len())]);
	let text = format!("{head}{tail}");
	dt.panels.console.prompt.set_value(ui, &text);
	let at = head.chars().count();
	ui.select_input_range(prompt, at, at);
}
