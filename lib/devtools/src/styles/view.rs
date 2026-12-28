//! The Styles and Computed panes of the Elements sidebar.
//!
//! Styles: a toolbar (filter, `:hov` forced states, `.cls` classes, `+` new
//! rule), then `element.style`, the values animations override, the matched
//! rules highest priority first and the inherited sections. A section is
//! rebuilt only when its data changed (the animated values update at
//! 20 Hz). Names, values and selectors edit in place:
//!
//! | key | in an editor |
//! |---|---|
//! | ⏎ | commit (a new declaration's name: on to its value) |
//! | Esc | cancel (undoes a live preview) |
//! | Tab / ⇧Tab | commit, next / previous field |
//! | ↑ ↓ | value: the number at the caret ±1 (⇧ ±10, ⌥ ±0.1), previewed live; name: pick a completion |
//!
//! A click on a rule's empty space (or its `}`) adds a declaration; a color
//! swatch opens the color picker, ⇧-click cycles hex / rgb / hsl.
//!
//! Computed: the box model (position, margin, border, padding, content),
//! a filter, Show all, and every longhand with a ▸ trace of the
//! declarations that set it and a live marker on animated ones.

use std::{borrow::Cow, ops::Range};

use stencil_hash::HashSet;
use stencil_icons::Icon;
use stencil_kit::{
	CheckAction, Checkbox, CheckboxHandle, ColorPicker, ColorPickerHandle, Completion,
	CompletionHover, CompletionPointer, Empty, FieldAction, InlineEdit, ListboxAction,
	ListboxReveal, ListboxRow, SearchField, decorative_icon,
};
use stencil_ui::{
	Document, ElementState, Event, EventKind, Key, NodeId, Tag,
	color::{Hsl, Rgba},
	css::{self, Property, PseudoElement, Value},
	ui,
};

use super::{
	BlockRef, BoxModel, Computed, Decl, Longhand, Request, Section, SectionKind, Status,
	source::{declaration, strip_important},
};
use crate::{
	elements,
	link::{Highlight, Request as Top, SideTab},
	view::{FrontState, Hosts, with_front},
};

/// The forced states `:hov` offers.
const STATES: [(ElementState, &str); 5] = [
	(ElementState::ACTIVE, ":active"),
	(ElementState::HOVER, ":hover"),
	(ElementState::FOCUS, ":focus"),
	(ElementState::FOCUS_VISIBLE, ":focus-visible"),
	(ElementState::FOCUS_WITHIN, ":focus-within"),
];

/// Completions a name editor lists at most.
const SUGGESTIONS: usize = 8;

/// The field an editor edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
	/// A declaration's name.
	Name,
	/// A declaration's value.
	Value,
	/// A rule's selector.
	Selector,
}

/// Where an editor goes when it commits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Move {
	/// Nowhere: it closes.
	Close,
	/// The next field (Tab).
	Next,
	/// The previous field (⇧Tab).
	Prev,
}

/// Name completions under a name editor.
struct Suggest {
	/// The completion list.
	popup: Completion,
	/// Its names.
	items: Vec<String>,
}

/// An open in-place editor.
struct Editing {
	/// Section index in the model.
	sec:       usize,
	/// Declaration index (the count for a new one).
	index:     usize,
	/// What it edits.
	field:     Field,
	/// Where edits go.
	block:     BlockRef,
	/// The text field.
	input:     NodeId,
	/// The text it hides while open.
	hidden:    Option<NodeId>,
	/// A new declaration's row (removed on close).
	row:       Option<NodeId>,
	/// The declaration's name and value when it opened.
	name:      String,
	/// Value when it opened.
	value:     String,
	/// `!important`.
	important: bool,
	/// The text it opened with.
	original:  String,
	/// A live preview changed the declaration.
	previewed: bool,
	/// Completions (name fields).
	suggest:   Option<Suggest>,
}

/// A rendered entry of the Styles list.
#[derive(Clone, Debug, PartialEq)]
enum Entry {
	/// A section.
	Section {
		/// Index in the model's sections.
		sec:     usize,
		/// The data.
		section: Box<Section>,
		/// The header shown above it.
		header:  Header,
		/// Lowercase filter text.
		filter:  String,
		/// Per declaration: longhands expanded.
		open:    Vec<bool>,
	},
	/// The values animations override.
	Animating(Vec<Longhand>),
}

/// A line above a section.
#[derive(Clone, Debug, PartialEq)]
enum Header {
	/// None.
	None,
	/// "Inherited from `div.card`".
	Inherited(NodeId, String),
	/// "Pseudo `::before` element".
	Pseudo(PseudoElement),
}

/// The elements of a rendered declaration.
#[derive(Clone, Copy, Debug)]
struct RowEls {
	/// Its name.
	name:  NodeId,
	/// Its value.
	value: NodeId,
}

/// A rendered entry.
struct Shown {
	/// What it shows.
	entry:    Entry,
	/// Its element.
	el:       NodeId,
	/// Its declaration rows by index (`None`: filtered out).
	rows:     Vec<Option<RowEls>>,
	/// The selector text.
	selector: Option<NodeId>,
	/// The declarations' container.
	decls:    Option<NodeId>,
}

/// A rendered Computed row.
struct ComputedRow {
	/// What it shows, and whether its trace is open.
	data: (Computed, bool),
	/// Its element.
	el:   NodeId,
}

/// The mounted Styles and Computed panes.
pub struct Panel {
	/// The Styles pane.
	pub root:      NodeId,
	/// The Computed pane.
	pub computed:  NodeId,
	/// The filter field.
	filter:        NodeId,
	/// `:hov`.
	hov_button:    NodeId,
	/// `.cls`.
	cls_button:    NodeId,
	/// The forced states panel.
	hov:           NodeId,
	/// The classes panel.
	cls:           NodeId,
	/// Add-class field.
	class_input:   NodeId,
	/// Class checkboxes.
	class_list:    NodeId,
	/// Forced state checkboxes.
	states:        Vec<(ElementState, CheckboxHandle)>,
	/// "Select an element".
	empty:         NodeId,
	/// The sections.
	list:          NodeId,
	/// Rendered entries.
	shown:         Vec<Shown>,
	/// Classes rendered.
	classes:       Vec<(String, bool)>,
	/// Versions last rendered (styles, elements).
	seen:          Option<(u64, u64)>,
	/// Lowercase filter.
	filter_text:   String,
	/// The open editor.
	editing:       Option<Editing>,
	/// The color picker opened from one of this pane’s swatches.
	color_picker:  Option<ColorPickerHandle>,
	/// A render waited for the editor to close.
	deferred:      bool,
	/// The new rule last opened ([`super::Model::fresh`]).
	fresh:         u64,
	/// Expanded shorthands, by block and index.
	expanded:      HashSet<(BlockRef, usize)>,
	/// The Computed box model.
	c_box:         NodeId,
	/// The Computed filter.
	c_filter:      NodeId,
	/// Show all.
	c_all:         CheckboxHandle,
	/// "Select an element".
	c_empty:       NodeId,
	/// The Computed rows' container.
	c_list:        NodeId,
	/// Rendered rows.
	c_rows:        Vec<ComputedRow>,
	/// Rows with their trace open.
	c_open:        HashSet<Cow<'static, str>>,
	/// Version last rendered.
	c_seen:        Option<u64>,
	/// The box model rendered.
	c_box_shown:   Option<BoxModel>,
	/// Something was rendered into the box model.
	c_box_drawn:   bool,
	/// Lowercase filter.
	c_filter_text: String,
	/// Show all.
	show_all:      bool,
}

#[derive(Clone, Debug)]
struct ToggleClassAction {
	class: String,
	on:    bool,
}

impl Panel {
	/// Mounts the Styles and Computed panes into their hosts.
	pub fn mount(ui: &mut Document, hosts: &Hosts) -> Self {
		let host = hosts.side(SideTab::Styles);
		let (
			mut search,
			mut hov,
			mut cls,
			mut hov_pane,
			mut states_el,
			mut cls_pane,
			mut class_input,
			mut class_list,
			mut empty,
			mut list,
		) = Default::default();
		let root = ui!(retain ui, host =>
			<div class="dt-st dt-styles">
				<div class="dt-toolbar dt-st-bar" role="toolbar" aria-label={stencil_i18n::tr!("inspect.styles.styles")}>
					<div ref={&mut search} class="dt-st-search"/>
					<button ref={&mut hov} class="dt-st-btn" title={stencil_i18n::tr!("inspect.styles.toggle_element_state")} aria-label={stencil_i18n::tr!("inspect.styles.toggle_element_state")}
						aria-pressed="false" on:click={|doc, _| with_front(doc, |ui, dt| toggle_pane(ui, dt, true))}>":hov"</button>
					<button ref={&mut cls} class="dt-st-btn" title={stencil_i18n::tr!("inspect.styles.element_classes")} aria-label={stencil_i18n::tr!("inspect.styles.element_classes")}
						aria-pressed="false" on:click={|doc, _| with_front(doc, |ui, dt| toggle_pane(ui, dt, false))}>".cls"</button>
					<button class="dt-tool sm" title={stencil_i18n::tr!("inspect.styles.new_style_rule")} aria-label={stencil_i18n::tr!("inspect.styles.new_style_rule")}
						on:click={|doc, _| with_front(doc, |_, dt| dt.send(Top::Styles(Request::NewRule)))}><i:plus/></button>
				</div>
				<div ref={&mut hov_pane} class="dt-st-pane" hidden>
					<div class="dt-st-pane-title">{stencil_i18n::tr!("inspect.styles.force_element_state")}</div>
					<div ref={&mut states_el} class="dt-st-states"/>
				</div>
				<div ref={&mut cls_pane} class="dt-st-pane" hidden>
					<input ref={&mut class_input} class="dt-st-addcls" placeholder={stencil_i18n::tr!("inspect.styles.add_new_class")} aria-label={stencil_i18n::tr!("inspect.styles.add_new_class")}
						spellcheck="false" autocomplete="off"
						on:keydown={|doc, ev| with_front(doc, |ui, dt| add_class_key(ui, dt, ev))}/>
					<div ref={&mut class_list} class="dt-st-classes"/>
				</div>
				<div class="dt-st-body">
					<div ref={&mut empty} class="dt-empty"/>
					<div ref={&mut list} class="dt-st-list dt-code" role="list" aria-label={stencil_i18n::tr!("inspect.styles.matched_rules")}/>
				</div>
			</div>
		);
		let filter_root = ui.mount_component::<SearchField<()>>(
			search,
			SearchField::<()>::default()
				.placeholder(stencil_i18n::tr!("inspect.styles.filter"))
				.label(stencil_i18n::tr!("inspect.styles.filter_styles")),
		);
		ui.on_action::<FieldAction>(filter_root, |doc, action| {
			if matches!(action, FieldAction::Input(_)) {
				with_front(doc, |ui, dt| filter_changed(ui, dt));
				true
			} else {
				false
			}
		});
		let filter = ui
			.component_state::<SearchField<()>>(filter_root)
			.expect("search field mounted")
			.field();
		ui.add_class(filter.input, "dt-st-filter");
		ui.set_attr(filter.input, "autocomplete", "off");
		Empty::default()
			.skin(stencil_kit::EmptySkin { root: "dt-empty", ..Default::default() })
			.body(stencil_i18n::tr!("inspect.styles.select_an_element_to_see_its_styles"))
			.mount_into(ui, empty);
		let mut states = Vec::new();
		for (flag, label) in STATES {
			let cb_root =
				ui.mount_component::<Checkbox<()>>(states_el, Checkbox::<()>::default().label(label));
			ui.on_action::<CheckAction>(cb_root, move |doc, action| {
				let CheckAction::Changed(on) = *action;
				with_front(doc, |_, dt| {
					let node = dt.model().styles.node;
					if let Some(node) = node {
						dt.send(Top::Elements(elements::Request::ForceState { node, flag, on }));
					}
				});
				true
			});
			states.push((flag, CheckboxHandle { root: cb_root }));
		}
		ui.on_action(class_list, |doc, action: &ToggleClassAction| {
			let action = action.clone();
			with_front(doc, |_, dt| {
				let node = dt.model().styles.node;
				if let Some(node) = node {
					dt.send(Top::Elements(elements::Request::ToggleClass {
						node,
						class: action.class,
						on: action.on,
					}));
				}
			});
			true
		});
		let chost = hosts.side(SideTab::Computed);
		let (mut cbox, mut bar, mut csearch, mut cempty, mut clist) = Default::default();
		let c_root = ui!(retain ui, chost =>
			<div class="dt-st dt-computed">
				<div class="dt-cp-body">
					<div ref={&mut cbox} class="dt-cp-box" role="group" aria-label={stencil_i18n::tr!("inspect.styles.box_model")}/>
					<div ref={&mut bar} class="dt-toolbar dt-cp-bar" role="toolbar" aria-label={stencil_i18n::tr!("inspect.styles.computed")}>
						<div ref={&mut csearch} class="dt-st-search"/>
					</div>
					<div ref={&mut cempty} class="dt-empty"/>
					<div ref={&mut clist} class="dt-cp-list dt-code" role="list" aria-label={stencil_i18n::tr!("inspect.styles.computed_properties")}/>
				</div>
			</div>
		);
		let c_filter_root = ui.mount_component::<SearchField<()>>(
			csearch,
			SearchField::<()>::default()
				.placeholder(stencil_i18n::tr!("inspect.styles.filter"))
				.label(stencil_i18n::tr!("inspect.styles.filter_computed_properties")),
		);
		ui.on_action::<FieldAction>(c_filter_root, |doc, action| {
			if matches!(action, FieldAction::Input(_)) {
				with_front(doc, |ui, dt| computed_filter_changed(ui, dt));
				true
			} else {
				false
			}
		});
		let c_filter = ui
			.component_state::<SearchField<()>>(c_filter_root)
			.expect("computed search field mounted")
			.field();
		ui.add_class(c_filter.input, "dt-st-filter");
		ui.set_attr(c_filter.input, "autocomplete", "off");
		Empty::default()
			.skin(stencil_kit::EmptySkin { root: "dt-empty", ..Default::default() })
			.body(stencil_i18n::tr!("inspect.styles.select_an_element_to_see_its_computed_styles"))
			.mount_into(ui, cempty);
		let c_all_root = ui.mount_component::<Checkbox<()>>(
			bar,
			Checkbox::<()>::default()
				.label(stencil_i18n::tr!("inspect.styles.show_all"))
				.title(stencil_i18n::tr!("inspect.styles.show_every_property_set_or_not")),
		);
		ui.on_action::<CheckAction>(c_all_root, |doc, action| {
			let CheckAction::Changed(on) = *action;
			with_front(doc, |ui, dt| {
				dt.panels.styles.show_all = on;
				dt.panels.styles.c_seen = None;
				render_computed(ui, dt);
			});
			true
		});
		let c_all = CheckboxHandle { root: c_all_root };
		Self {
			root,
			computed: c_root,
			filter: filter.input,
			hov_button: hov,
			cls_button: cls,
			hov: hov_pane,
			cls: cls_pane,
			class_input,
			class_list,
			states,
			empty,
			list,
			shown: Vec::new(),
			classes: Vec::new(),
			seen: None,
			filter_text: String::new(),
			editing: None,
			color_picker: None,
			deferred: false,
			fresh: 0,
			expanded: HashSet::default(),
			c_box: cbox,
			c_filter: c_filter.input,
			c_all,
			c_empty: cempty,
			c_list: clist,
			c_rows: Vec::new(),
			c_open: HashSet::default(),
			c_seen: None,
			c_box_shown: None,
			c_box_drawn: false,
			c_filter_text: String::new(),
			show_all: false,
		}
	}

	/// Renders what the agent published into the pane that shows.
	pub(crate) fn render(ui: &mut Document, dt: &mut FrontState) {
		let view = dt.view();
		if view.side_shows(SideTab::Styles) {
			render_styles(ui, dt);
		}
		if view.side_shows(SideTab::Computed) {
			render_computed(ui, dt);
		}
	}
}

// ---------------------------------------------------------------------------
// Styles
// ---------------------------------------------------------------------------

/// Renders the Styles pane (deferred while an editor is open).
fn render_styles(ui: &mut Document, dt: &mut FrontState) {
	let key = {
		let model = dt.model();
		(model.styles.version, model.elements.version)
	};
	let panel = &mut dt.panels.styles;
	if panel.seen == Some(key) {
		return;
	}
	if panel.editing.is_some() {
		panel.deferred = true;
		return;
	}
	panel.seen = Some(key);
	panel.deferred = false;
	let (node, classes, sections, animating, forced, fresh, fresh_block) = {
		let model = dt.model();
		let s = &model.styles;
		let forced = s
			.node
			.and_then(|n| model.elements.forced.iter().find(|(f, _)| *f == n))
			.map_or_default(|(_, flags)| *flags);
		(
			s.node,
			s.classes.clone(),
			s.sections.clone(),
			s.animating.clone(),
			forced,
			s.fresh,
			s.fresh_block.clone(),
		)
	};
	let panel = &mut dt.panels.styles;
	ui.toggle_class(panel.empty, "hid", node.is_some());
	for (flag, handle) in &panel.states {
		handle.set_state(ui, forced.contains(*flag));
	}
	if panel.classes != classes {
		ui.reconcile_children(
			panel.class_list,
			classes
				.iter()
				.map(|(c, on)| (panel.class_list, c.clone(), *on)),
			|doc, parent, class, &on| {
				let handle = Checkbox::<()>::default()
					.label(class.as_str())
					.checked(on)
					.render(doc, parent);
				let root = handle.root;
				doc.receive_action::<CheckAction>(root, |doc, node, action| {
					let CheckAction::Changed(on) = *action;
					if let Some(name) = doc.attr(node, "data-class").and_then(|v| v.text()) {
						let class = name.into_owned();
						doc.emit(node, ToggleClassAction { class, on });
					}
					true
				});
				doc.set_attr(root, "data-class", class.clone());
				root
			},
			|doc, root, _, &on| {
				CheckboxHandle { root }.set_state(doc, on);
			},
		);
		panel.classes = classes;
	}
	let entries = entries(panel, &sections, &animating);
	for (i, entry) in entries.into_iter().enumerate() {
		if panel.shown.get(i).is_some_and(|s| s.entry == entry) {
			continue;
		}
		let host = ui.create(Tag::Div);
		if let Some(old) = panel.shown.get(i) {
			ui.insert_before(panel.list, host, Some(old.el));
			ui.remove(old.el);
		} else {
			ui.append(panel.list, host);
		}
		let shown = build_entry(ui, host, entry);
		if i < panel.shown.len() {
			panel.shown[i] = shown;
		} else {
			panel.shown.push(shown);
		}
	}
	let count = panel
		.shown
		.len()
		.min(entry_count(&sections, &animating, &panel.filter_text));
	for gone in panel.shown.drain(count..) {
		ui.remove(gone.el);
	}
	if fresh != panel.fresh {
		panel.fresh = fresh;
		let sec = fresh_block.and_then(|block| {
			panel.shown.iter().find_map(|s| match &s.entry {
				Entry::Section { sec, section, .. } if section.block.as_ref() == Some(&block) => {
					Some(*sec)
				},
				_ => None,
			})
		});
		if let Some(sec) = sec {
			begin_add(ui, dt, sec);
		}
	}
}

/// What the Styles list shows: the sections the filter keeps, the
/// animated values after `element.style`.
fn entries(panel: &Panel, sections: &[Section], animating: &[Longhand]) -> Vec<Entry> {
	let filter = panel.filter_text.clone();
	let mut out = Vec::with_capacity(sections.len() + 1);
	let mut prev: Option<&Section> = None;
	for (sec, section) in sections.iter().enumerate() {
		let header = match (&section.inherited, prev) {
			(Some((node, label)), p)
				if p.is_none_or(|p| p.inherited.as_ref().map(|i| i.0) != Some(*node)) =>
			{
				Header::Inherited(*node, label.clone())
			},
			(None, p) if section.pseudo.is_some() && p.is_none_or(|p| p.pseudo != section.pseudo) => {
				section.pseudo.map_or(Header::None, Header::Pseudo)
			},
			_ => Header::None,
		};
		prev = Some(section);
		let keep = filter.is_empty()
			|| section.kind == SectionKind::Inline && section.inherited.is_none()
			|| section.decls.iter().any(|d| matches_filter(d, &filter));
		if keep {
			let open = (0..section.decls.len())
				.map(|i| {
					section
						.block
						.as_ref()
						.is_some_and(|b| panel.expanded.contains(&(b.clone(), i)))
				})
				.collect();
			out.push(Entry::Section {
				sec,
				section: Box::new(section.clone()),
				header,
				filter: filter.clone(),
				open,
			});
		}
		if sec == 0 && !animating.is_empty() {
			out.push(Entry::Animating(animating.to_vec()));
		}
	}
	out
}

/// How many entries [`entries`] makes.
fn entry_count(sections: &[Section], animating: &[Longhand], filter: &str) -> usize {
	let kept = sections
		.iter()
		.filter(|s| {
			filter.is_empty()
				|| s.kind == SectionKind::Inline && s.inherited.is_none()
				|| s.decls.iter().any(|d| matches_filter(d, filter))
		})
		.count();
	kept + usize::from(!sections.is_empty() && !animating.is_empty())
}

/// Whether a declaration matches the (lowercase) filter.
fn matches_filter(d: &Decl, filter: &str) -> bool {
	filter.is_empty()
		|| d.name.to_ascii_lowercase().contains(filter)
		|| d.value.to_ascii_lowercase().contains(filter)
}

/// Creates `tag.class` under `parent`.
fn el(ui: &mut Document, parent: NodeId, tag: Tag, class: &str) -> NodeId {
	let node = ui.create(tag);
	for c in class.split_whitespace() {
		ui.add_class(node, c);
	}
	ui.append(parent, node);
	node
}

/// Makes `class` (space-separated) exactly `node`'s classes.
fn set_classes(ui: &mut Document, node: NodeId, class: &str) {
	let old: Vec<String> = ui
		.node(node)
		.classes
		.iter()
		.map(|c| c.text().to_string())
		.collect();
	for c in old {
		if !class.split_whitespace().any(|k| k == c) {
			ui.remove_class(node, &c);
		}
	}
	for c in class.split_whitespace() {
		ui.add_class(node, c);
	}
}

/// Creates `tag.class` holding `text` under `parent`.
fn text_el(ui: &mut Document, parent: NodeId, tag: Tag, class: &str, text: &str) -> NodeId {
	let node = el(ui, parent, tag, class);
	ui.append_text(node, text);
	node
}

/// Builds entry `entry` into the empty `host`.
fn build_entry(ui: &mut Document, host: NodeId, entry: Entry) -> Shown {
	let Entry::Section { sec, section, header, filter, open } = &entry else {
		let Entry::Animating(values) = &entry else {
			unreachable!("two kinds")
		};
		set_classes(ui, host, "dt-st-sec anim");
		ui.set_attr(host, "role", "listitem");
		let head = el_head(ui, host);
		text_el(ui, head, Tag::Span, "dt-st-live", "");
		text_el(
			ui,
			head,
			Tag::Span,
			"dt-st-sel anim",
			&stencil_i18n::tr!("inspect.styles.animating"),
		);
		text_el(ui, head, Tag::Span, "dt-st-brace", " {");
		let decls = el(ui, host, Tag::Div, "dt-st-decls");
		for v in values {
			let row = el(ui, decls, Tag::Div, "dt-st-decl");
			el(ui, row, Tag::Span, "dt-st-gap");
			text_el(ui, row, Tag::Span, "dt-st-name", &v.name);
			text_el(ui, row, Tag::Span, "dt-st-p", ": ");
			let wrap = el(ui, row, Tag::Span, "dt-st-vw");
			let value = el(ui, wrap, Tag::Span, "dt-st-val");
			fill_value(ui, value, &v.value, None);
			text_el(ui, wrap, Tag::Span, "dt-st-p", ";");
		}
		text_el(ui, host, Tag::Div, "dt-st-close", "}");
		return Shown { entry, el: host, rows: Vec::new(), selector: None, decls: None };
	};
	let sec = *sec;
	let editable = section.block.is_some();
	let class = match (section.kind, section.user_agent, section.inherited.is_some()) {
		(_, true, _) => "dt-st-sec ua",
		(_, _, true) => "dt-st-sec inh",
		_ => "dt-st-sec",
	};
	set_classes(ui, host, class);
	ui.set_attr(host, "role", "listitem");
	match header {
		Header::None => {},
		Header::Inherited(node, label) => {
			let title = stencil_i18n::tr!("inspect.styles.inherited_from");
			let (before, after) = title.split_once("{element}").unwrap_or((&title, ""));
			let line = text_el(ui, host, Tag::Div, "dt-st-inhead", before);
			let node = *node;
			let link = text_el(ui, line, Tag::Button, "dt-link dt-st-node", label);
			if !after.is_empty() {
				ui.append_text(line, after);
			}
			ui.set_attr(
				link,
				"title",
				stencil_i18n::tr!("inspect.styles.reveal_element", element = label),
			);
			ui.on(link, EventKind::Click, move |doc, _| {
				with_front(doc, |ui, dt| dt.reveal_node(ui, node));
			});
			ui.on(link, EventKind::PointerEnter, move |doc, _| {
				with_front(doc, |_, dt| dt.send(Top::Highlight(Some(Highlight::Node(node)))));
			});
			ui.on(link, EventKind::PointerLeave, |doc, _| {
				with_front(doc, |_, dt| dt.send(Top::Highlight(None)));
			});
		},
		Header::Pseudo(pseudo) => {
			let label =
				stencil_i18n::tr!("inspect.styles.pseudo_element", pseudo = pseudo.to_string(),);
			text_el(ui, host, Tag::Div, "dt-st-inhead", &label);
		},
	}
	let head = el_head(ui, host);
	match section.kind {
		SectionKind::Rule if section.user_agent => {
			text_el(
				ui,
				head,
				Tag::Span,
				"dt-st-src ua",
				&stencil_i18n::tr!("inspect.styles.user_agent_stylesheet"),
			);
		},
		SectionKind::Rule => {
			let file = section.sheet.rsplit('/').next().unwrap_or(&section.sheet);
			let link = text_el(
				ui,
				head,
				Tag::Button,
				"dt-st-src dt-link",
				&format!("{file}:{}", section.line),
			);
			ui.set_attr(
				link,
				"title",
				stencil_i18n::tr!(
					"inspect.styles.open_source_column",
					sheet = &section.sheet,
					line = section.line.to_string(),
					column = section.column.to_string()
				),
			);
			let (sheet, line, column) = (section.sheet.clone(), section.line, section.column);
			ui.on(link, EventKind::Click, move |doc, _| {
				with_front(doc, |ui, dt| dt.reveal_source(ui, &sheet, line, column));
			});
		},
		SectionKind::Inline | SectionKind::Hints => {},
	}
	if let Some(media) = &section.media {
		text_el(ui, head, Tag::Div, "dt-st-media", &format!("@media {media}"));
	}
	let line = el(ui, head, Tag::Div, "dt-st-selline");
	let selector = match section.kind {
		SectionKind::Inline => text_el(ui, line, Tag::Span, "dt-st-sel", "element.style"),
		SectionKind::Hints => text_el(
			ui,
			line,
			Tag::Span,
			"dt-st-sel",
			&stencil_i18n::tr!("inspect.styles.presentation_attributes"),
		),
		SectionKind::Rule => {
			let sel = el(ui, line, Tag::Span, "dt-st-sel");
			let (a, b, c) = section.specificity;
			ui.set_attr(
				sel,
				"title",
				stencil_i18n::tr!(
					"inspect.styles.specificity",
					ids = a.to_string(),
					classes = b.to_string(),
					types = c.to_string()
				),
			);
			for (i, (text, matched)) in section.selectors.iter().enumerate() {
				if i > 0 {
					text_el(ui, sel, Tag::Span, "dt-st-u", ", ");
				}
				text_el(ui, sel, Tag::Span, if *matched { "dt-st-m" } else { "dt-st-u" }, text);
			}
			if editable {
				ui.add_class(sel, "edit");
				on_press(ui, sel, move |ui, dt| begin(ui, dt, sec, 0, Field::Selector));
			}
			sel
		},
	};
	text_el(ui, line, Tag::Span, "dt-st-brace", " {");
	let decls = el(ui, host, Tag::Div, "dt-st-decls");
	let mut rows = Vec::with_capacity(section.decls.len());
	for (index, d) in section.decls.iter().enumerate() {
		if !matches_filter(d, filter) {
			rows.push(None);
			continue;
		}
		rows.push(Some(build_row(ui, decls, sec, index, d, section.block.as_ref(), open[index])));
	}
	let close = text_el(ui, host, Tag::Div, "dt-st-close", "}");
	if editable {
		ui.add_class(host, "edit");
		for target in [decls, close, line] {
			ui.on(target, EventKind::Click, move |doc, ev| {
				if ev.target == ev.current || ev.target == close {
					with_front(doc, |ui, dt| begin_add(ui, dt, sec));
				}
			});
		}
	}
	Shown { entry, el: host, rows, selector: Some(selector), decls: Some(decls) }
}

/// Runs `action` on a click of `node`, or ⏎ / Space while it has focus.
fn on_press(
	ui: &mut Document,
	node: NodeId,
	action: impl Fn(&mut Document, &mut FrontState) + Clone + 'static,
) {
	let click = action.clone();
	ui.on(node, EventKind::Click, move |doc, ev| {
		ev.stop();
		with_front(doc, |ui, dt| click(ui, dt));
	});
	keyable(ui, node, action);
}

/// Makes `node` focusable; ⏎ and Space on it run `action`.
fn keyable(
	ui: &mut Document,
	node: NodeId,
	action: impl Fn(&mut Document, &mut FrontState) + 'static,
) {
	ui.set_attr(node, "tabindex", "0");
	ui.on(node, EventKind::KeyDown, move |doc, ev| {
		if ev.target == ev.current && matches!(ev.key, Some(Key::Enter | Key::Space)) {
			ev.prevent();
			ev.stop();
			with_front(doc, |ui, dt| action(ui, dt));
		}
	});
}

/// A section's head line container.
fn el_head(ui: &mut Document, parent: NodeId) -> NodeId {
	el(ui, parent, Tag::Div, "dt-st-head")
}

/// The class of a declaration row in `status`.
const fn status_class(status: Status) -> &'static str {
	match status {
		Status::Applied => "dt-st-decl",
		Status::Overridden => "dt-st-decl over",
		Status::NotInherited => "dt-st-decl noinh",
		Status::Invalid => "dt-st-decl bad",
		Status::Disabled => "dt-st-decl off",
	}
}

/// A declaration row (and its longhands when `open`).
fn build_row(
	ui: &mut Document,
	parent: NodeId,
	sec: usize,
	index: usize,
	d: &Decl,
	block: Option<&BlockRef>,
	open: bool,
) -> RowEls {
	let row = el(ui, parent, Tag::Div, status_class(d.status));
	match d.status {
		Status::Overridden => {
			ui.set_attr(row, "title", stencil_i18n::tr!("inspect.styles.overridden"));
		},
		Status::NotInherited => {
			ui.set_attr(row, "title", stencil_i18n::tr!("inspect.styles.not_inherited"));
		},
		Status::Invalid => {
			ui.set_attr(row, "title", stencil_i18n::tr!("inspect.styles.invalid_property_or_value"));
		},
		Status::Applied | Status::Disabled => {},
	}
	if let Some(block) = block {
		let chk = el(ui, row, Tag::Span, "dt-st-chk");
		ui.set_attr(chk, "role", "checkbox");
		ui.set_attr(chk, "aria-checked", if d.enabled { "true" } else { "false" });
		let label = if d.enabled {
			stencil_i18n::tr!("inspect.styles.disable_property", property = &d.name)
		} else {
			stencil_i18n::tr!("inspect.styles.enable_property", property = &d.name)
		};
		ui.set_attr(chk, "aria-label", label.clone());
		ui.set_attr(chk, "title", label);
		let (block, on) = (block.clone(), !d.enabled);
		on_press(ui, chk, move |_, dt| {
			dt.send(Top::Styles(Request::Toggle { block: block.clone(), index, on }));
		});
	} else {
		el(ui, row, Tag::Span, "dt-st-gap");
	}
	if d.longhands.is_empty() {
		el(ui, row, Tag::Span, "dt-st-tw none");
	} else {
		let tw = el(ui, row, Tag::Span, if open { "dt-st-tw on" } else { "dt-st-tw" });
		ui.set_attr(tw, "role", "button");
		ui.set_attr(tw, "aria-expanded", if open { "true" } else { "false" });
		let label = stencil_i18n::tr!("inspect.styles.longhands", property = &d.name);
		ui.set_attr(tw, "aria-label", label.clone());
		ui.set_attr(tw, "title", label);
		decorative_icon(ui, Icon::ChevR, tw);
		if let Some(block) = block {
			let key = (block.clone(), index);
			on_press(ui, tw, move |ui, dt| {
				let panel = &mut dt.panels.styles;
				if !panel.expanded.remove(&key) {
					panel.expanded.insert(key.clone());
				}
				panel.seen = None;
				render_styles(ui, dt);
			});
		}
	}
	let name = text_el(ui, row, Tag::Span, "dt-st-name", &d.name);
	text_el(ui, row, Tag::Span, "dt-st-p", ": ");
	// The value, `!important` and `;` share one inline run, so a wrapped
	// value ends with its `;` rather than leaving it at the first line's end.
	let wrap = el(ui, row, Tag::Span, "dt-st-vw");
	let value = el(ui, wrap, Tag::Span, "dt-st-val");
	fill_value(ui, value, &d.value, block.map(|_| (sec, index)));
	if d.important {
		text_el(ui, wrap, Tag::Span, "dt-st-imp", " !important");
	}
	text_el(ui, wrap, Tag::Span, "dt-st-p", ";");
	if d.status == Status::Invalid {
		let warn = el(ui, row, Tag::Span, "dt-st-warn");
		ui.set_attr(
			warn,
			"aria-label",
			stencil_i18n::tr!("inspect.styles.invalid_property_or_value"),
		);
		decorative_icon(ui, Icon::Warn, warn);
	}
	if block.is_some() {
		ui.add_class(name, "edit");
		ui.add_class(value, "edit");
		on_press(ui, name, move |ui, dt| begin(ui, dt, sec, index, Field::Name));
		on_press(ui, value, move |ui, dt| begin(ui, dt, sec, index, Field::Value));
	}
	if open {
		let long = el(ui, parent, Tag::Div, "dt-st-long");
		for l in &d.longhands {
			let r = el(ui, long, Tag::Div, status_class(l.status));
			text_el(ui, r, Tag::Span, "dt-st-name", &l.name);
			text_el(ui, r, Tag::Span, "dt-st-p", ": ");
			let wrap = el(ui, r, Tag::Span, "dt-st-vw");
			let v = el(ui, wrap, Tag::Span, "dt-st-val");
			fill_value(ui, v, &l.value, None);
			text_el(ui, wrap, Tag::Span, "dt-st-p", ";");
		}
	}
	RowEls { name, value }
}

/// Fills a value element: its text, with a swatch before each color (that
/// edits declaration `edit` when given).
fn fill_value(ui: &mut Document, node: NodeId, value: &str, edit: Option<(usize, usize)>) {
	let mut at = 0;
	for (range, color) in colors(value) {
		if range.start > at {
			ui.append_text(node, &value[at..range.start]);
		}
		let sw = el(ui, node, Tag::Span, "dt-st-sw");
		let text = &value[range.clone()];
		ui.style(sw).set(Property::BackgroundColor, color);
		ui.set_attr(sw, "aria-label", stencil_i18n::tr!("inspect.styles.color", color = text));
		if let Some((sec, index)) = edit {
			ui.add_class(sw, "edit");
			ui.set_attr(sw, "role", "button");
			ui.set_attr(
				sw,
				"title",
				stencil_i18n::tr!(
					"inspect.styles.open_color_picker_click_to_change_format",
					key = stencil_kit::keycap("shift")
				),
			);
			let at = range.clone();
			ui.on(sw, EventKind::Click, move |doc, ev| {
				ev.stop();
				let shift = ev.mods.shift;
				let current = ev.current;
				let at = at.clone();
				with_front(doc, |ui, dt| swatch(ui, dt, sec, index, at, color, shift, current));
			});
			let at = range.clone();
			keyable(ui, sw, move |ui, dt| swatch(ui, dt, sec, index, at.clone(), color, false, sw));
		}
		ui.append_text(node, text);
		at = range.end;
	}
	if at < value.len() {
		ui.append_text(node, &value[at..]);
	}
}

/// Function names whose call is a color.
const COLOR_FNS: [&str; 10] =
	["rgb", "rgba", "hsl", "hsla", "hwb", "lab", "lch", "oklab", "oklch", "color-mix"];

/// The colors written in `value`: hex, color functions and named colors.
fn colors(value: &str) -> Vec<(Range<usize>, Rgba)> {
	let b = value.as_bytes();
	let mut out = Vec::new();
	let mut i = 0;
	let parse = |text: &str| match css::parse_value(Property::Color, text) {
		Ok(Value::Color(c)) => Some(c),
		_ => None,
	};
	while i < b.len() {
		let c = b[i];
		let boundary = i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'-');
		if c == b'#' && boundary {
			let end = (i + 1..b.len())
				.find(|&j| !b[j].is_ascii_hexdigit())
				.unwrap_or(b.len());
			if let Some(color) = parse(&value[i..end]) {
				out.push((i..end, color));
			}
			i = end.max(i + 1);
		} else if c.is_ascii_alphabetic() && boundary {
			let end = (i..b.len())
				.find(|&j| !(b[j].is_ascii_alphanumeric() || b[j] == b'-'))
				.unwrap_or(b.len());
			let word = &value[i..end];
			if b.get(end) == Some(&b'(') {
				let close = close_paren(b, end);
				if COLOR_FNS.contains(&word.to_ascii_lowercase().as_str())
					&& let Some(color) = parse(&value[i..close])
				{
					out.push((i..close, color));
					i = close;
					continue;
				}
				i = end + 1;
				continue;
			}
			if let Some(color) = parse(word) {
				out.push((i..end, color));
			}
			i = end;
		} else {
			i += 1;
		}
	}
	out
}

/// The byte after the `)` closing the `(` at `open`.
fn close_paren(b: &[u8], open: usize) -> usize {
	let mut depth = 0;
	for (j, &c) in b.iter().enumerate().skip(open) {
		match c {
			b'(' => depth += 1,
			b')' => {
				depth -= 1;
				if depth == 0 {
					return j + 1;
				}
			},
			_ => {},
		}
	}
	b.len()
}

/// `#rrggbb` (`#rrggbbaa` when translucent).
fn hex(c: Rgba) -> String {
	let text = c.to_rgba8().to_string();
	if text.ends_with("ff") {
		text[..7].to_owned()
	} else {
		text
	}
}

/// The next format of a color written as `text`: hex → rgb → hsl → hex.
fn next_format(text: &str, c: Rgba) -> String {
	let [r, g, b, a] = c.to_rgba8().0;
	let alpha = if a == 255 {
		String::new()
	} else {
		format!(" / {}", trim(c.a(), 2))
	};
	let lower = text.to_ascii_lowercase();
	if lower.starts_with('#') {
		format!("rgb({r} {g} {b}{alpha})")
	} else if lower.starts_with("rgb") {
		let Hsl([h, s, l]) = Hsl::from(c.srgb());
		format!(
			"hsl({}deg {}% {}%{alpha})",
			trim_f64(h, 1),
			trim_f64(s * 100.0, 1),
			trim_f64(l * 100.0, 1)
		)
	} else {
		hex(c)
	}
}

/// `v` with at most `places` decimals, trailing zeros trimmed.
fn trim(v: f32, places: usize) -> String {
	trim_f64(f64::from(v), places)
}

/// [`trim`] for `f64`.
fn trim_f64(v: f64, places: usize) -> String {
	let text = format!("{v:.places$}");
	let text = if text.contains('.') {
		text.trim_end_matches('0').trim_end_matches('.').to_owned()
	} else {
		text
	};
	if text == "-0" { "0".to_owned() } else { text }
}

/// A swatch press: ⇧ cycles the color's format, else the color picker
/// opens under the swatch.
#[allow(clippy::too_many_arguments)]
fn swatch(
	ui: &mut Document,
	dt: &mut FrontState,
	sec: usize,
	index: usize,
	range: Range<usize>,
	color: Rgba,
	shift: bool,
	anchor: NodeId,
) {
	let Some((block, d)) = decl(dt, sec, index) else {
		return;
	};
	let Some(text) = d.value.get(range.clone()) else {
		return;
	};
	if shift {
		let value = format!(
			"{}{}{}",
			&d.value[..range.start],
			next_format(text, color),
			&d.value[range.end..]
		);
		let text = declaration(&d.name, &value, d.important);
		dt.send(Top::Styles(Request::Set { block, index, text }));
		return;
	}
	if let Some(picker) = dt.panels.styles.color_picker.take() {
		picker.close(ui);
	}
	let picker = ColorPicker::<()>::default()
		.value(Some(hex(color)))
		.on_pick(move |doc, picked| {
			let Some(picked) = picked.clone() else { return };
			let range = range.clone();
			with_front(doc, |_, dt| {
				let Some((block, d)) = decl(dt, sec, index) else {
					return;
				};
				if d.value.get(range.clone()).is_none() {
					return;
				}
				let value = format!("{}{picked}{}", &d.value[..range.start], &d.value[range.end..]);
				let text = declaration(&d.name, &value, d.important);
				dt.send(Top::Styles(Request::Set { block, index, text }));
			});
		})
		.open_below(ui, anchor);
	dt.panels.styles.color_picker = picker;
}

/// Section `sec`'s block and declaration `index`, as rendered.
fn decl(dt: &FrontState, sec: usize, index: usize) -> Option<(BlockRef, Decl)> {
	let section = section(&dt.panels.styles, sec)?;
	Some((section.block.clone()?, section.decls.get(index)?.clone()))
}

/// Section `sec` as rendered.
fn section(panel: &Panel, sec: usize) -> Option<&Section> {
	panel.shown.iter().find_map(|s| match &s.entry {
		Entry::Section { sec: i, section, .. } if *i == sec => Some(&**section),
		_ => None,
	})
}

/// The rendered entry of section `sec`.
fn shown(panel: &Panel, sec: usize) -> Option<&Shown> {
	panel
		.shown
		.iter()
		.find(|s| matches!(&s.entry, Entry::Section { sec: i, .. } if *i == sec))
}

/// The filter changed.
fn filter_changed(ui: &mut Document, dt: &mut FrontState) {
	let text = ui
		.input_value(dt.panels.styles.filter)
		.trim()
		.to_ascii_lowercase();
	dt.panels.styles.filter_text = text;
	dt.panels.styles.seen = None;
	render_styles(ui, dt);
}

/// Opens or closes the `:hov` (`hov`) or `.cls` panel (one at a time).
fn toggle_pane(ui: &mut Document, dt: &FrontState, hov: bool) {
	let panel = &dt.panels.styles;
	let (pane, other, button, other_button) = if hov {
		(panel.hov, panel.cls, panel.hov_button, panel.cls_button)
	} else {
		(panel.cls, panel.hov, panel.cls_button, panel.hov_button)
	};
	let class_input = panel.class_input;
	let open = ui.attr(pane, "hidden").is_some();
	if open {
		ui.remove_attr(pane, "hidden");
	} else {
		ui.set_attr(pane, "hidden", true);
	}
	ui.set_attr(other, "hidden", true);
	ui.toggle_class(button, "on", open);
	ui.set_attr(button, "aria-pressed", if open { "true" } else { "false" });
	ui.toggle_class(other_button, "on", false);
	ui.set_attr(other_button, "aria-pressed", "false");
	if open && !hov {
		ui.focus(class_input);
	}
}

/// ⏎ in the add-class field adds its classes to the element.
fn add_class_key(ui: &mut Document, dt: &mut FrontState, ev: &mut Event) {
	if ev.key != Some(Key::Enter) {
		return;
	}
	ev.prevent();
	let input = dt.panels.styles.class_input;
	let text = ui.input_value(input).to_owned();
	let Some(node) = dt.model().styles.node else {
		return;
	};
	for class in text.split_whitespace().map(|c| c.trim_start_matches('.')) {
		if !class.is_empty() {
			let class = class.to_owned();
			dt.send(Top::Elements(elements::Request::ToggleClass { node, class, on: true }));
		}
	}
	ui.set_input_value(input, "");
}

// ---------------------------------------------------------------------------
// Editing
// ---------------------------------------------------------------------------

/// Every property name, longhands registered so far included, sorted, for
/// completion.
fn property_names<'a>(registered: &'a [Cow<'static, str>]) -> Vec<&'a str> {
	let mut names: Vec<_> = Property::BUILTIN_LONGHANDS
		.iter()
		.chain(Property::SHORTHANDS)
		.map(|p| p.name())
		.chain(registered.iter().map(AsRef::as_ref))
		.filter(|n| !n.starts_with("--") && !n.is_empty())
		.collect();
	names.sort_unstable();
	names.dedup();
	names
}

/// Opens an editor on `field` of declaration `index` of section `sec`
/// (the selector: any index), committing an open one first.
fn begin(ui: &mut Document, dt: &mut FrontState, sec: usize, index: usize, field: Field) {
	if dt.panels.styles.editing.is_some() {
		finish(ui, dt, Move::Close);
	}
	let panel = &dt.panels.styles;
	let Some(section) = section(panel, sec) else {
		return;
	};
	let Some(block) = section.block.clone() else {
		return;
	};
	let Some(shown) = shown(panel, sec) else {
		return;
	};
	let (span, name, value, important, original) = match field {
		Field::Selector => {
			let Some(sel) = shown.selector else { return };
			let text = section
				.selectors
				.iter()
				.map(|(s, _)| s.as_str())
				.collect::<Vec<_>>()
				.join(", ");
			(sel, String::new(), String::new(), false, text)
		},
		Field::Name | Field::Value => {
			let (Some(d), Some(Some(row))) = (section.decls.get(index), shown.rows.get(index)) else {
				return;
			};
			let span = if field == Field::Name {
				row.name
			} else {
				row.value
			};
			let text = if field == Field::Name {
				d.name.clone()
			} else {
				d.value.clone()
			};
			(span, d.name.clone(), d.value.clone(), d.important, text)
		},
	};
	let input = open_input(ui, span, &original, field);
	dt.panels.styles.editing = Some(Editing {
		sec,
		index,
		field,
		block,
		input,
		hidden: Some(span),
		row: None,
		name,
		value,
		important,
		original,
		previewed: false,
		suggest: None,
	});
}

/// Opens an editor for a new declaration at the end of section `sec`.
fn begin_add(ui: &mut Document, dt: &mut FrontState, sec: usize) {
	if dt.panels.styles.editing.is_some() {
		finish(ui, dt, Move::Close);
	}
	let panel = &dt.panels.styles;
	let Some(section) = section(panel, sec) else {
		return;
	};
	let Some(block) = section.block.clone() else {
		return;
	};
	let index = section.decls.len();
	let Some(decls) = shown(panel, sec).and_then(|s| s.decls) else {
		return;
	};
	let row = el(ui, decls, Tag::Div, "dt-st-decl new");
	el(ui, row, Tag::Span, "dt-st-gap");
	el(ui, row, Tag::Span, "dt-st-tw none");
	let slot = el(ui, row, Tag::Span, "dt-st-name hid");
	let input = open_input(ui, slot, "", Field::Name);
	dt.panels.styles.editing = Some(Editing {
		sec,
		index,
		field: Field::Name,
		block,
		input,
		hidden: None,
		row: Some(row),
		name: String::new(),
		value: String::new(),
		important: false,
		original: String::new(),
		previewed: false,
		suggest: None,
	});
}

/// A text field over `span` (hidden meanwhile) holding `text`, focused and
/// selected.
fn open_input(ui: &mut Document, span: NodeId, text: &str, field: Field) -> NodeId {
	let class = match field {
		Field::Name => "dt-st-in name",
		Field::Value => "dt-st-in value",
		Field::Selector => "dt-st-in sel",
	};
	let label = match field {
		Field::Name => stencil_i18n::tr!("inspect.styles.property_name"),
		Field::Value => stencil_i18n::tr!("inspect.styles.property_value"),
		Field::Selector => stencil_i18n::tr!("inspect.styles.selector"),
	};
	let parent = ui.parent(span).expect("editor anchor has a parent");
	let input = InlineEdit::<()>::default()
		.value(text)
		.class(class)
		.label(label)
		.render(ui, parent)
		.input;
	ui.on(input, EventKind::Input, |doc, ev| {
		let current = ev.current;
		with_front(doc, |ui, dt| editor_input(ui, dt, current));
	});
	ui.on(input, EventKind::KeyDown, |doc, ev| {
		with_front(doc, |ui, dt| {
			editor_key(ui, dt, ev);
		});
	});
	ui.on(input, EventKind::Blur, |doc, _| {
		with_front(doc, |ui, dt| finish(ui, dt, Move::Close));
	});
	ui.insert_before(parent, input, Some(span));
	ui.set_attr(input, "autocomplete", "off");
	ui.set_attr(input, "size", (text.chars().count().max(1) + 1).to_string());
	ui.add_class(span, "hid");
	input
}

/// Keys in an editor.
fn editor_key(ui: &mut Document, dt: &mut FrontState, ev: &mut Event) -> bool {
	let Some(e) = &dt.panels.styles.editing else {
		return false;
	};
	if e.input != ev.target {
		return false;
	}
	let suggesting = e.suggest.as_ref().is_some_and(|s| !s.items.is_empty());
	let field = e.field;
	let mods = ev.mods;
	match ev.key {
		Some(Key::Enter) => {
			accept_suggestion(ui, dt);
			let new_name = dt
				.panels
				.styles
				.editing
				.as_ref()
				.is_some_and(|e| e.row.is_some() && e.field == Field::Name);
			finish(ui, dt, if new_name { Move::Next } else { Move::Close });
		},
		Some(Key::Escape) => cancel(ui, dt),
		Some(Key::Tab) => {
			if !mods.shift {
				accept_suggestion(ui, dt);
			}
			finish(ui, dt, if mods.shift { Move::Prev } else { Move::Next });
		},
		Some(Key::Up | Key::Down) if suggesting => {
			let down = ev.key == Some(Key::Down);
			move_suggestion(ui, dt, down);
		},
		Some(Key::Up | Key::Down) if field == Field::Value => {
			let step = if mods.shift {
				10.0
			} else if mods.alt {
				0.1
			} else {
				1.0
			};
			let up = ev.key == Some(Key::Up);
			step_number(ui, dt, if up { step } else { -step });
		},
		_ => return false,
	}
	ev.prevent();
	ev.stop();
	true
}

/// Text typed into an editor: name fields complete.
fn editor_input(ui: &mut Document, dt: &mut FrontState, input: NodeId) {
	let Some(e) = &dt.panels.styles.editing else {
		return;
	};
	if e.input != input {
		return;
	}
	let text = ui.input_value(input).to_owned();
	let len = text.chars().count().max(1) + 1;
	ui.set_attr(input, "size", len.to_string());
	if e.field != Field::Name {
		return;
	}
	let query = text.trim().to_ascii_lowercase();
	let items: Vec<String> = if query.is_empty() {
		Vec::new()
	} else {
		let model = dt.model();
		let names = property_names(&model.styles.registered);
		let all = model.styles.vars.iter().map(String::as_str).chain(names);
		let (prefix, rest): (Vec<&str>, Vec<&str>) = all
			.filter(|n| n.contains(query.as_str()) && *n != query)
			.partition(|n| n.starts_with(query.as_str()));
		prefix
			.into_iter()
			.chain(rest)
			.take(SUGGESTIONS)
			.map(str::to_owned)
			.collect()
	};
	let Some(e) = &mut dt.panels.styles.editing else {
		return;
	};
	if let Some(old) = e.suggest.take() {
		old.popup.remove(ui);
	}
	if items.is_empty() {
		return;
	}
	let rows: Vec<ListboxRow> = items
		.iter()
		.map(|label| ListboxRow { label: label.clone(), ..Default::default() })
		.collect();
	let caret = ui.rect(e.input).raw();
	let popup = Completion::mount_with_pointer(
		ui,
		"dt-st-sug",
		&stencil_i18n::tr!("inspect.styles.property_names"),
		&rows,
		caret,
		SUGGESTIONS,
		CompletionPointer::KeepFocus,
		// ↑↓ alone move the highlight; a click takes its row.
		CompletionHover::Ignore,
	);
	ui.on_action(popup.root(), |doc, action: &ListboxAction| {
		if let ListboxAction::Activate(i, _) = *action {
			with_front(doc, |ui, dt| {
				if let Some(s) = dt
					.panels
					.styles
					.editing
					.as_ref()
					.and_then(|e| e.suggest.as_ref())
				{
					s.popup.select(ui, i, ListboxReveal::Nearest);
				}
				accept_suggestion(ui, dt);
				finish(ui, dt, Move::Next);
			});
		}
		true
	});
	popup.attach_anchor(ui, e.input);
	e.suggest = Some(Suggest { popup, items });
}

/// Moves the highlighted completion.
fn move_suggestion(ui: &mut Document, dt: &mut FrontState, down: bool) {
	let Some(s) = dt
		.panels
		.styles
		.editing
		.as_mut()
		.and_then(|e| e.suggest.as_mut())
	else {
		return;
	};
	let next = s.popup.step_to(ui, if down { 1 } else { -1 });
	s.popup.select(ui, next, ListboxReveal::Nearest);
}

/// Puts the highlighted completion into the name field.
fn accept_suggestion(ui: &mut Document, dt: &mut FrontState) {
	let Some(e) = dt.panels.styles.editing.as_mut() else {
		return;
	};
	let Some(s) = e.suggest.take() else { return };
	let pick = s.popup.sel(ui);
	s.popup.remove(ui);
	if let Some(item) = s.items.get(pick) {
		ui.set_input_value(e.input, item);
	}
}

/// ↑↓ in a value: steps the number at the caret (else the first) and
/// previews the declaration live.
fn step_number(ui: &mut Document, dt: &mut FrontState, by: f64) {
	let Some(e) = &dt.panels.styles.editing else {
		return;
	};
	let input = e.input;
	let text = ui.input_value(input).to_owned();
	let caret = ui.node(input).input().caret();
	let Some((range, number)) = number_at(&text, caret) else {
		return;
	};
	let decimals = text[range.clone()]
		.split_once('.')
		.map_or_default(|(_, d)| d.len());
	let places = if by.fract() == 0.0 {
		decimals
	} else {
		decimals.max(1)
	};
	let stepped = trim_f64(number + by, places);
	let value = format!("{}{stepped}{}", &text[..range.start], &text[range.end..]);
	ui.set_input_value(input, &value);
	ui.select_input_range(input, range.start, range.start + stepped.len());
	let Some(e) = &mut dt.panels.styles.editing else {
		return;
	};
	if e.row.is_some() {
		return;
	}
	e.previewed = true;
	let (v, important) = strip_important(&value);
	let text = declaration(&e.name, v, important || e.important);
	let (block, index) = (e.block.clone(), e.index);
	dt.send(Top::Styles(Request::Set { block, index, text }));
}

/// The number at byte `caret` of `text` (else the first one), with its
/// range.
fn number_at(text: &str, caret: usize) -> Option<(Range<usize>, f64)> {
	let b = text.as_bytes();
	let mut found = Vec::new();
	let mut i = 0;
	while i < b.len() {
		let start = i;
		let signed = (b[i] == b'-' || b[i] == b'+')
			&& b
				.get(i + 1)
				.is_some_and(|c| c.is_ascii_digit() || *c == b'.')
			&& (i == 0 || !b[i - 1].is_ascii_alphanumeric());
		if b[i].is_ascii_digit()
			|| signed
			|| (b[i] == b'.' && b.get(i + 1).is_some_and(u8::is_ascii_digit))
		{
			// Digits inside a word (`#a1b2`, `h1`) are not numbers.
			if start > 0 && (b[start - 1].is_ascii_alphabetic() || b[start - 1] == b'#') {
				while i < b.len() && b[i].is_ascii_alphanumeric() {
					i += 1;
				}
				continue;
			}
			i += 1;
			while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') {
				i += 1;
			}
			if let Ok(n) = text[start..i].parse::<f64>() {
				found.push((start..i, n));
			}
		} else {
			i += 1;
		}
	}
	found
		.iter()
		.find(|(r, _)| r.start <= caret && caret <= r.end)
		.or_else(|| found.first())
		.cloned()
}

/// Commits the open editor and moves as `mv` says.
fn finish(ui: &mut Document, dt: &mut FrontState, mv: Move) {
	let Some(e) = dt.panels.styles.editing.take() else {
		return;
	};
	let text = ui.input_value(e.input).trim().to_owned();
	close_input(ui, &e);
	match e.field {
		Field::Selector => {
			if !text.is_empty() && text != e.original {
				dt.send(Top::Styles(Request::Selector { block: e.block.clone(), text }));
			}
			match mv {
				Move::Next => begin(ui, dt, e.sec, 0, Field::Name),
				Move::Prev | Move::Close => {},
			}
		},
		Field::Name | Field::Value if e.row.is_some() => finish_new(ui, dt, e, text, mv),
		Field::Name | Field::Value => {
			let (mut name, mut value, mut important) = (e.name.clone(), e.value.clone(), e.important);
			if e.field == Field::Name {
				match text.split_once(':') {
					Some((n, v)) => {
						n.trim().clone_into(&mut name);
						let (v, imp) = strip_important(v.trim().trim_end_matches(';').trim_end());
						v.clone_into(&mut value);
						important = imp;
					},
					None => name.clone_from(&text),
				}
			} else {
				let (v, imp) = strip_important(text.trim_end_matches(';').trim_end());
				v.clone_into(&mut value);
				important |= imp;
			}
			if name != e.name || value != e.value || important != e.important || e.previewed {
				let text = if name.is_empty() || value.is_empty() {
					String::new()
				} else {
					declaration(&name, &value, important)
				};
				if let Some(span) = e.hidden {
					ui.set_text(
						span,
						if e.field == Field::Name {
							&name
						} else {
							&value
						},
					);
				}
				dt.send(Top::Styles(Request::Set { block: e.block.clone(), index: e.index, text }));
			}
			let count = section(&dt.panels.styles, e.sec).map_or_default(|s| s.decls.len());
			match (mv, e.field) {
				(Move::Close, _) => {},
				(Move::Next, Field::Name) => begin(ui, dt, e.sec, e.index, Field::Value),
				(Move::Next, _) if e.index + 1 < count => {
					begin(ui, dt, e.sec, e.index + 1, Field::Name);
				},
				(Move::Next, _) => begin_add(ui, dt, e.sec),
				(Move::Prev, Field::Value) => begin(ui, dt, e.sec, e.index, Field::Name),
				(Move::Prev, _) if e.index > 0 => begin(ui, dt, e.sec, e.index - 1, Field::Value),
				(Move::Prev, _) => begin(ui, dt, e.sec, 0, Field::Selector),
			}
		},
	}
	if dt.panels.styles.editing.is_none() && dt.panels.styles.deferred {
		render_styles(ui, dt);
	}
}

/// Commits a new declaration's editor: its name moves on to its value, its
/// value adds the declaration.
fn finish_new(ui: &mut Document, dt: &mut FrontState, e: Editing, text: String, mv: Move) {
	let row = e.row.expect("a new declaration's row");
	if e.field == Field::Name {
		if let Some((name, value)) = text.split_once(':') {
			let (value, important) = strip_important(value.trim().trim_end_matches(';').trim_end());
			ui.remove(row);
			if !name.trim().is_empty() && !value.is_empty() {
				let text = declaration(name.trim(), value, important);
				dt.send(Top::Styles(Request::Add { block: e.block.clone(), index: e.index, text }));
			}
			return;
		}
		if text.is_empty() || mv == Move::Prev || mv == Move::Close && text.is_empty() {
			ui.remove(row);
			return;
		}
		// The name stays as text; the value gets the editor.
		let shown_name = row_child(ui, row, "dt-st-name");
		if let Some(name) = shown_name {
			ui.remove_class(name, "hid");
			ui.append_text(name, &text);
		}
		text_el(ui, row, Tag::Span, "dt-st-p", ": ");
		let slot = el(ui, row, Tag::Span, "dt-st-val hid");
		let input = open_input(ui, slot, "", Field::Value);
		dt.panels.styles.editing = Some(Editing { field: Field::Value, input, name: text, ..e });
		return;
	}
	ui.remove(row);
	let (value, important) = strip_important(text.trim_end_matches(';').trim_end());
	if !value.is_empty() && !e.name.is_empty() {
		let text = declaration(&e.name, value, important);
		dt.send(Top::Styles(Request::Add { block: e.block.clone(), index: e.index, text }));
		if mv == Move::Next {
			// Chrome goes on to another new declaration.
			begin_add(ui, dt, e.sec);
		}
	}
}

/// The first child of `row` with `class`.
fn row_child(ui: &Document, row: NodeId, class: &str) -> Option<NodeId> {
	ui.children(row)
		.iter()
		.copied()
		.find(|&c| ui.has_class(c, class))
}

/// Removes an editor's field (and completions), showing what it hid.
fn close_input(ui: &mut Document, e: &Editing) {
	if let Some(s) = &e.suggest {
		ui.remove(s.popup.root());
	}
	ui.remove(e.input);
	if let Some(span) = e.hidden {
		ui.remove_class(span, "hid");
	}
}

/// Closes overlays that are mounted outside the Styles pane before it is
/// replaced.
pub(crate) fn close_for_locale(ui: &mut Document, dt: &mut FrontState) {
	if let Some(picker) = dt.panels.styles.color_picker.take() {
		picker.close(ui);
	}
	cancel(ui, dt);
}

/// Esc: closes the editor without committing, undoing a live preview.
fn cancel(ui: &mut Document, dt: &mut FrontState) {
	let Some(e) = dt.panels.styles.editing.take() else {
		return;
	};
	close_input(ui, &e);
	if let Some(row) = e.row {
		ui.remove(row);
	}
	if e.previewed {
		let text = declaration(&e.name, &e.value, e.important);
		dt.send(Top::Styles(Request::Set { block: e.block, index: e.index, text }));
	}
	if dt.panels.styles.deferred {
		render_styles(ui, dt);
	}
}

// ---------------------------------------------------------------------------
// Computed
// ---------------------------------------------------------------------------

/// The Computed filter changed.
fn computed_filter_changed(ui: &mut Document, dt: &mut FrontState) {
	let text = ui
		.input_value(dt.panels.styles.c_filter)
		.trim()
		.to_ascii_lowercase();
	dt.panels.styles.c_filter_text = text;
	dt.panels.styles.c_seen = None;
	render_computed(ui, dt);
}

/// Renders the Computed pane.
fn render_computed(ui: &mut Document, dt: &mut FrontState) {
	let version = dt.model().styles.version;
	if dt.panels.styles.c_seen == Some(version) {
		return;
	}
	dt.panels.styles.c_seen = Some(version);
	let (node, computed, boxes) = {
		let model = dt.model();
		(model.styles.node, model.styles.computed.clone(), model.styles.boxes.clone())
	};
	let panel = &mut dt.panels.styles;
	ui.toggle_class(panel.c_empty, "hid", node.is_some());
	panel.c_all.set_state(ui, panel.show_all);
	if !panel.c_box_drawn || panel.c_box_shown != boxes {
		let items: Vec<_> = boxes
			.as_ref()
			.map(|b| (panel.c_box, 0u8, b))
			.into_iter()
			.collect();
		ui.reconcile_children(
			panel.c_box,
			items,
			|doc, parent, _, b| {
				let wrap = doc.create(Tag::Div);
				doc.append(parent, wrap);
				build_box(doc, wrap, b);
				wrap
			},
			|doc, wrap, _, b| {
				for child in doc.children(wrap).to_vec() {
					doc.remove(child);
				}
				build_box(doc, wrap, b);
			},
		);
		ui.toggle_class(panel.c_box, "hid", boxes.is_none());
		panel.c_box_shown = boxes;
		panel.c_box_drawn = true;
	}
	let filter = panel.c_filter_text.clone();
	let rows: Vec<(Computed, bool)> = computed
		.into_iter()
		.filter(|c| panel.show_all || c.declared)
		.filter(|c| {
			filter.is_empty()
				|| c.property.contains(filter.as_str())
				|| c.value.to_ascii_lowercase().contains(filter.as_str())
		})
		.map(|c| {
			let open = panel.c_open.contains(&c.property);
			(c, open)
		})
		.collect();
	let count = rows.len();
	for (i, data) in rows.into_iter().enumerate() {
		if panel.c_rows.get(i).is_some_and(|r| r.data == data) {
			continue;
		}
		let row = ui.create(Tag::Div);
		if let Some(r) = panel.c_rows.get(i) {
			ui.insert_before(panel.c_list, row, Some(r.el));
			ui.remove(r.el);
		} else {
			ui.append(panel.c_list, row);
		}
		build_computed_row(ui, row, &data.0, data.1);
		if i < panel.c_rows.len() {
			panel.c_rows[i] = ComputedRow { data, el: row };
		} else {
			panel.c_rows.push(ComputedRow { data, el: row });
		}
	}
	for gone in panel.c_rows.drain(count..) {
		ui.remove(gone.el);
	}
}

/// Fills a Computed row.
fn build_computed_row(ui: &mut Document, row: NodeId, c: &Computed, open: bool) {
	let class = match (c.declared, open) {
		(true, true) => "dt-cp-row open",
		(true, false) => "dt-cp-row",
		(false, _) => "dt-cp-row dim",
	};
	set_classes(ui, row, class);
	ui.set_attr(row, "role", "listitem");
	let line = el(ui, row, Tag::Div, "dt-cp-line");
	let tw = el(
		ui,
		line,
		Tag::Span,
		if c.trace.is_empty() {
			"dt-st-tw none"
		} else {
			"dt-st-tw"
		},
	);
	let name = c.property.as_ref();
	if !c.trace.is_empty() {
		ui.toggle_class(tw, "on", open);
		ui.set_attr(tw, "role", "button");
		ui.set_attr(tw, "aria-expanded", if open { "true" } else { "false" });
		let label = stencil_i18n::tr!("inspect.styles.setting_declarations", property = name);
		ui.set_attr(tw, "aria-label", label.clone());
		ui.set_attr(tw, "title", label);
		decorative_icon(ui, Icon::ChevR, tw);
		let property = c.property.clone();
		ui.on(line, EventKind::Click, move |doc, _| {
			with_front(doc, |ui, dt| {
				let panel = &mut dt.panels.styles;
				if !panel.c_open.remove(&property) {
					panel.c_open.insert(property.clone());
				}
				panel.c_seen = None;
				render_computed(ui, dt);
			});
		});
	}
	text_el(ui, line, Tag::Span, "dt-st-name", name);
	let value = el(ui, line, Tag::Span, "dt-st-val");
	fill_value(ui, value, &c.value, None);
	if c.animated {
		let live = el(ui, line, Tag::Span, "dt-st-live");
		ui.set_attr(live, "title", stencil_i18n::tr!("inspect.styles.animating"));
		ui.set_attr(live, "aria-label", stencil_i18n::tr!("inspect.styles.animating"));
	}
	if !open {
		return;
	}
	let trace = el(ui, row, Tag::Div, "dt-cp-trace");
	for t in &c.trace {
		let line = el(
			ui,
			trace,
			Tag::Div,
			if t.applied {
				"dt-cp-tr"
			} else {
				"dt-cp-tr over"
			},
		);
		let v = el(ui, line, Tag::Span, "dt-st-val");
		fill_value(ui, v, &t.value, None);
		text_el(ui, line, Tag::Span, "dt-cp-sel", &t.label);
		if let Some(from) = &t.from {
			text_el(
				ui,
				line,
				Tag::Span,
				"dt-cp-from",
				&stencil_i18n::tr!("inspect.styles.inherited_trace", element = from),
			);
		}
		if !t.sheet.is_empty() {
			let file = t.sheet.rsplit('/').next().unwrap_or(&t.sheet);
			let link =
				text_el(ui, line, Tag::Button, "dt-st-src dt-link", &format!("{file}:{}", t.line));
			ui.set_attr(
				link,
				"title",
				stencil_i18n::tr!(
					"inspect.styles.open_source_line",
					sheet = &t.sheet,
					line = t.line.to_string()
				),
			);
			let (sheet, l, col) = (t.sheet.clone(), t.line, t.column);
			ui.on(link, EventKind::Click, move |doc, ev| {
				ev.stop();
				with_front(doc, |ui, dt| dt.reveal_source(ui, &sheet, l, col));
			});
		}
	}
}

/// A box-model number: `-` for zero.
fn side(v: f32) -> String {
	if v.abs() < 0.005 {
		"-".to_owned()
	} else {
		trim(v, 2)
	}
}

/// Builds Chrome's box-model diagram into `host`.
fn build_box(ui: &mut Document, host: NodeId, b: &BoxModel) {
	let mut slot = host;
	if let Some((position, offsets)) = &b.position {
		let text = offsets
			.clone()
			.map(|v| if v == "auto" { "-".to_owned() } else { v });
		slot = ring(ui, slot, "position", position, &text);
	}
	slot = ring(
		ui,
		slot,
		"margin",
		&stencil_i18n::tr!("inspect.styles.margin"),
		&b.margin.to_array().map(side),
	);
	slot = ring(
		ui,
		slot,
		"border",
		&stencil_i18n::tr!("inspect.styles.border"),
		&b.border.to_array().map(side),
	);
	slot = ring(
		ui,
		slot,
		"padding",
		&stencil_i18n::tr!("inspect.styles.padding"),
		&b.padding.to_array().map(side),
	);
	let content = text_el(
		ui,
		slot,
		Tag::Div,
		"dt-cp-content",
		&format!("{} × {}", trim(b.content.w, 2), trim(b.content.h, 2)),
	);
	ui.set_attr(
		content,
		"aria-label",
		stencil_i18n::tr!(
			"inspect.styles.content_size",
			width = trim(b.content.w, 2),
			height = trim(b.content.h, 2)
		),
	);
}

/// One ring of the box-model diagram (`[top, right, bottom, left]`);
/// returns its middle slot.
fn ring(
	ui: &mut Document,
	parent: NodeId,
	class: &str,
	label: &str,
	sides: &[String; 4],
) -> NodeId {
	let ring = el(ui, parent, Tag::Div, &format!("dt-cp-ring {class}"));
	ui.set_attr(
		ring,
		"aria-label",
		stencil_i18n::tr!(
			"inspect.styles.box_sides",
			label = label,
			top = &sides[0],
			right = &sides[1],
			bottom = &sides[2],
			left = &sides[3]
		),
	);
	text_el(ui, ring, Tag::Span, "dt-cp-lbl", label);
	text_el(ui, ring, Tag::Div, "dt-cp-n", &sides[0]);
	let mid = el(ui, ring, Tag::Div, "dt-cp-mid");
	text_el(ui, mid, Tag::Span, "dt-cp-n", &sides[3]);
	let slot = el(ui, mid, Tag::Div, "dt-cp-slot");
	text_el(ui, mid, Tag::Span, "dt-cp-n", &sides[1]);
	text_el(ui, ring, Tag::Div, "dt-cp-n", &sides[2]);
	slot
}
