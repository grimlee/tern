//! The prompt segment designer (Settings › Terminal › Prompt › Prompt
//! segments): what the native prompt bar shows, left and right, in order
//! (the `layout` part of
//! [`Settings::prompt_parts`](crate::settings::Settings::prompt_parts), one
//! layout for whichever preset; `None` shows the preset's own).
//!
//! On top a live preview: the current design with a
//! sample value for every chosen segment (each segment's
//! [`Segment::sample`]), as wide as it needs (it scrolls sideways inside the
//! sheet). Under it the Left and Right lists: each segment with its glyph,
//! name and sample value; drag one to reorder it or to move it to the other
//! side, × removes it. Under them the catalog of every segment Tern knows
//! ([`Engine::catalog`]), grouped by family with what each shows, a search
//! field over it and where a pick goes (Left or Right): a pick adds the
//! segment, a pick on one already shown removes it. "Reset to …'s
//! segments" goes back to the style's own. Every change applies at once to
//! every pane and every bar on screen.
//!
//! Keys: each list is one Tab stop; ↑↓ Home End move between its segments
//! (↑ on the first and ↓ on the last go on to the page's rows), ←→ to the
//! other list, ⌥↑↓ move the focused segment, ⌥←→ move it to the other side,
//! ⌫ or Delete removes it. In the search field ↓ enters the catalog, ⏎ picks
//! the first match, Esc clears it; in the catalog ↑↓ Home End move, ⏎ and
//! Space pick, ↑ on the first goes back to the field.
//!
//! On the phone it is one column: the preview and a `Left side (n) | Right
//! side (n)` choice stay pinned on top; the chosen side's list shows one
//! row per segment (name, id, what it shows) with a ≡ handle to drag it,
//! and a tap on a row opens its bar of tap twins (Up, Down, Move to the
//! other side, Remove). Catalog picks go to the side shown.

use std::borrow::Cow;

use stencil_kit::{
	FieldAction, SearchField,
	focus::{self, Axis},
	motion::{Keyframe, SpringAnimation, SpringCallbacks},
	prefs::{self as kit, row, stack},
};
use stencil_math::{Rect, Vec2};
use stencil_term::{
	Layout, PromptBar, PromptConfig, PromptStyle, ShellState, Values,
	prompt_bar::{icon_glyph, model},
};
use stencil_ui::{
	Document, Event, EventKind, Key, NodeId, PointerButton, ScrollBlock, Tag,
	anim::Fill,
	css::{Property as P, Transform},
	ui,
};
use tern_icons::Icon;
use tern_prompt::{CoreFact, Engine, Family, Out, Segment};

use super::{Tern, TernPrefsModel, appearance::find as descendant, prompt};
use crate::{
	settings::localized_prompt_style_label,
	view::{
		defer,
		touch::{self, Haptic},
	},
};

/// Pointer travel (px) before a press on a segment becomes a drag.
const DRAG_THRESHOLD: f32 = 4.0;

/// The row's element id, for [`super::open_prompt_segments`].
pub(super) const ROW_ID: &str = "tn-prompt-segments";

/// A side of the bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Side {
	/// The left side (`POWERLEVEL9K_LEFT_PROMPT_ELEMENTS`).
	#[default]
	Left,
	/// The right side.
	Right,
}

impl Side {
	/// Both, left first.
	const BOTH: [Self; 2] = [Self::Left, Self::Right];

	/// Its label.
	fn label(self) -> Cow<'static, str> {
		match self {
			Self::Left => stencil_i18n::tr!("prefs.segments.left"),
			Self::Right => stencil_i18n::tr!("prefs.segments.right"),
		}
	}

	/// Its `data-side` value.
	const fn key(self) -> &'static str {
		match self {
			Self::Left => "left",
			Self::Right => "right",
		}
	}

	/// The other side.
	const fn other(self) -> Self {
		match self {
			Self::Left => Self::Right,
			Self::Right => Self::Left,
		}
	}

	/// Its index in [`Side::BOTH`].
	const fn index(self) -> usize {
		match self {
			Self::Left => 0,
			Self::Right => 1,
		}
	}

	/// Its list in `layout`.
	const fn of(self, layout: &Layout) -> &Vec<String> {
		match self {
			Self::Left => &layout.left,
			Self::Right => &layout.right,
		}
	}

	/// Its list in `layout`, to change.
	const fn of_mut(self, layout: &mut Layout) -> &mut Vec<String> {
		match self {
			Self::Left => &mut layout.left,
			Self::Right => &mut layout.right,
		}
	}
}

// ------------------------------------------------------------- the layout

/// Where `name` is in `layout`: its side and index.
fn find(layout: &Layout, name: &str) -> Option<(Side, usize)> {
	Side::BOTH.into_iter().find_map(|side| {
		side
			.of(layout)
			.iter()
			.position(|n| n == name)
			.map(|at| (side, at))
	})
}

/// Moves `name` to `side` at index `to` (clamped), taking it from wherever
/// it was; a bar shows each segment once.
fn place(layout: &mut Layout, name: &str, side: Side, to: usize) {
	if let Some((from, at)) = find(layout, name) {
		from.of_mut(layout).remove(at);
	}
	let list = side.of_mut(layout);
	list.insert(to.min(list.len()), name.to_owned());
}

/// Moves `name` one slot up (`up`) or down its side; returns where it
/// lands, `None` when it is already at that end (or not shown).
fn step(layout: &mut Layout, name: &str, up: bool) -> Option<(Side, usize)> {
	let (side, at) = find(layout, name)?;
	let to = if up { at.checked_sub(1)? } else { at + 1 };
	if to >= side.of(layout).len() {
		return None;
	}
	side.of_mut(layout).swap(at, to);
	Some((side, to))
}

/// Removes `name` from `layout`.
fn remove(layout: &mut Layout, name: &str) {
	for side in Side::BOTH {
		side.of_mut(layout).retain(|n| n != name);
	}
}

/// What to store for `layout` under `style`: `None` when it is the style's
/// own, so the style's segments keep following the style.
fn stored(layout: Layout, style: PromptStyle) -> Option<Layout> {
	(layout != style.parts().layout).then_some(layout)
}

/// The layout the bars show: the user's, else the preset's.
fn current(model: &TernPrefsModel) -> Layout {
	model.settings.prompt_config().resolve().layout
}

// ------------------------------------------------------------- the catalog

/// The catalog entry named `name`.
fn segment(name: &str) -> Option<&'static dyn Segment> {
	Engine::catalog().iter().copied().find(|s| s.name() == name)
}

/// What the designer shows for an element: its title, what it shows and
/// its family; an element this Tern doesn't know keeps its name.
fn describe(name: &str) -> (Cow<'static, str>, Cow<'static, str>, Option<Family>) {
	segment(name).map_or_else(
		|| (Cow::Owned(name.to_owned()), stencil_i18n::tr!("prefs.segments.unknown_segment"), None),
		|s| (s.title(), s.about(), Some(s.family())),
	)
}

/// The p10k icon of an element whose value is a core fact or the shell's
/// state (their samples carry none).
const fn core_icon(name: &str) -> Option<&'static str> {
	Some(match name.as_bytes() {
		b"os_icon" => "APPLE_ICON",
		b"dir" => "HOME_SUB_ICON",
		b"vcs" => "VCS_GIT_ICON",
		b"direnv" => "DIRENV_ICON",
		b"virtualenv" | b"anaconda" => "PYTHON_ICON",
		b"node_version" => "NODE_ICON",
		b"go_version" => "GO_ICON",
		b"rust_version" => "RUST_ICON",
		b"context" => "SSH_ICON",
		b"time" => "TIME_ICON",
		b"status" => "OK_ICON",
		b"command_execution_time" => "EXECUTION_TIME_ICON",
		b"background_jobs" => "BACKGROUND_JOBS_ICON",
		_ => return None,
	})
}

/// The nerd-font glyph a segment draws with, if it has one.
fn glyph(name: &str) -> Option<String> {
	let icon = match segment(name).map(|s| s.sample()) {
		Some(Out::Segments(segments)) => segments
			.into_iter()
			.map(|s| s.icon)
			.find(|icon| !icon.is_empty()),
		_ => None,
	};
	icon
		.as_deref()
		.or_else(|| core_icon(name))
		.and_then(icon_glyph)
		.filter(|g| !g.trim().is_empty())
}

/// The icon standing for `family` (a segment without a glyph, the
/// catalog's headings).
const fn family_icon(family: Option<Family>) -> Icon {
	match family {
		Some(Family::Core) | None => Icon::Terminal,
		Some(Family::Languages) => Icon::Code,
		Some(Family::Cloud) => Icon::Globe,
		Some(Family::System) => Icon::Gauge,
		Some(Family::Environment) => Icon::Box,
	}
}

/// A segment's sample value as one line of text (the lists show it beside
/// its name).
fn sample_text(name: &str) -> String {
	let Some(out) = segment(name).map(|s| s.sample()) else {
		return String::new();
	};
	match out {
		Out::Segments(segments) => segments
			.iter()
			.map(|s| s.content.trim())
			.filter(|c| !c.is_empty())
			.collect::<Vec<_>>()
			.join(" "),
		Out::Core(fact) => match fact {
			CoreFact::Dir(dir) => {
				let mut text = dir.root;
				for part in &dir.parts {
					if !text.ends_with(dir.sep.as_str()) {
						text.push_str(&dir.sep);
					}
					text.push_str(part);
				}
				text
			},
			CoreFact::Vcs(vcs) => vcs.map_or_default(|v| v.branch),
			CoreFact::Direnv(on) => String::from(if on { "on" } else { "" }),
			CoreFact::Context(c) if c.host.is_empty() => c.user,
			CoreFact::Context(c) => format!("{}@{}", c.user, c.host),
			CoreFact::Os(v)
			| CoreFact::Venv(v)
			| CoreFact::Conda(v)
			| CoreFact::Node(v)
			| CoreFact::Go(v)
			| CoreFact::Rust(v)
			| CoreFact::Time(v) => v,
		},
		// The shell's own state: the preview's.
		Out::Hidden => String::from(match name {
			"status" => "1",
			"command_execution_time" => "2.3s",
			"background_jobs" => "1",
			"vi_mode" => "INSERT",
			_ => "",
		}),
	}
}

/// A prompt showing a sample value for every one of `elements`: the
/// picker's fixed prompt ([`model::sample`]) with each segment's
/// [`Segment::sample`] over it (in vi insert mode, so `vi_mode` shows).
fn sampled(elements: &[String]) -> (ShellState, Values) {
	let (mut state, mut values) = model::sample();
	for name in elements {
		if let Some(out) = segment(name).map(|s| s.sample()) {
			out.apply(name, &mut values);
		}
	}
	if elements.iter().any(|e| e == "vi_mode") {
		state.vi = String::from("insert");
	}
	(state, values)
}

/// The preview's bar: the design `config` (Classic's for "Your p10k
/// config") with `layout`, every segment sampled, on the terminals'
/// background `dark`.
fn preview_bar(config: &PromptConfig, layout: Layout, dark: prompt::Look) -> PromptBar {
	let elements: Vec<String> = layout.left.iter().chain(&layout.right).cloned().collect();
	let (state, values) = sampled(&elements);
	let mut config = config.clone();
	if config.style == PromptStyle::Imported {
		config.style = PromptStyle::Classic;
	}
	config.parts.layout = Some(layout);
	prompt::render(&config, &state, &values, dark)
}

/// Whether `entry` matches the search `query` (folded words, each in its
/// name, title, what it shows or its family).
fn matches(query: &str, name: &str, title: &str, about: &str, family: &str) -> bool {
	let hay = stencil_i18n::search_key(&format!("{name} {title} {about} {family}"));
	query.split_whitespace().all(|word| hay.contains(word))
}

// ------------------------------------------------------------- the view

/// A press on a segment that may become a drag.
struct Press {
	/// The segment.
	name:   String,
	/// Its side and index when pressed.
	from:   (Side, usize),
	/// The pointer when pressed.
	start:  Vec2,
	/// Every segment's top in each list when pressed, then the bottom of
	/// the last (window px), to find where the pointer drops.
	slots:  [Vec<f32>; 2],
	/// Each list's box when pressed.
	boxes:  [Rect; 2],
	/// Lifted past [`DRAG_THRESHOLD`].
	lifted: bool,
	/// Where it would drop now.
	to:     (Side, usize),
	/// Drops stay in its own list (the phone shows one side at a time).
	own:    bool,
}

/// Choices that survive rebuilding the page. A drag belongs to its list.
#[derive(Default)]
pub struct Designer {
	query: String,
	side:  Side,
	open:  Option<String>,
}

fn designer(doc: &Document, prefs: kit::Prefs) -> Option<NodeId> {
	descendant(doc, prefs.doc(doc), "tn-sd")
}

fn list_for(doc: &Document, root: NodeId, side: Side) -> Option<NodeId> {
	let columns = descendant(doc, root, "tn-sd-cols")?;
	list_in(doc, columns, side)
}

fn list_in(doc: &Document, columns: NodeId, side: Side) -> Option<NodeId> {
	let column = *doc.children(columns).get(side.index())?;
	doc.children(column)
		.iter()
		.copied()
		.find(|&n| doc.has_class(n, "tn-sd-list"))
}

fn search_input(doc: &Document, root: NodeId) -> Option<NodeId> {
	let slot = descendant(doc, root, "tn-sd-q")?;
	let field = *doc.children(slot).first()?;
	Some(doc.component_state::<SearchField>(field)?.field().input)
}

/// Builds the designer's row into section `sec`.
pub(super) fn build(
	doc: &mut Document,
	prefs: kit::Prefs,
	model: &mut TernPrefsModel,
	sec: NodeId,
) {
	let hint = stencil_i18n::tr!("prefs.segments.hint");
	let ctl = row(doc, prefs, sec, &stencil_i18n::tr!("prefs.segments.prompt_segments"), &hint);
	stack(doc, ctl);
	prompt::bind_enabled(doc, prefs, ctl);
	let side = model.segments.side;
	let holder = doc.parent(ctl);
	if let Some(holder) = holder {
		// Search finds the segments by name too.
		let names: Vec<_> = Engine::catalog().iter().map(|s| s.title()).collect();
		let q = stencil_i18n::search_key(&format!("prompt segments {hint} {}", names.join(" ")));
		doc.set_attr(holder, "data-q", q);
		doc.set_attr(holder, "id", ROW_ID);
	}
	let root = doc.create(Tag::Div);
	doc.append(ctl, root);
	let mut pv = NodeId::default();
	let mut cols = NodeId::default();
	let mut find_slot = NodeId::default();
	let mut to = NodeId::default();
	let mut catalog = NodeId::default();
	ui!(patch doc, root =>
		<div class="tn-sd">
			<div ref={&mut pv} class="tn-sd-pv" role="img" aria-label={stencil_i18n::tr!("prefs.segments.preview_of_the_prompt_bar")}>
				<span class="tn-ps-sw tn-sd-sw"/>
			</div>
			<div ref={&mut cols} class="tn-sd-cols"/>
			<div class="tn-sd-cat">
				<div class="tn-sd-find">
					<span ref={&mut find_slot} class="tn-sd-q"/>
					<div ref={&mut to} class="pf-seg tn-sd-to" role="radiogroup" aria-label={stencil_i18n::tr!("prefs.segments.add_to")}/>
				</div>
				<div ref={&mut catalog} class="tn-sd-catlist" role="listbox" aria-label={stencil_i18n::tr!("prefs.segments.segments_to_add")}
					aria-multiselectable="true" on:keydown={move |doc: &mut Document, ev: &mut Event| catalog_key(doc, prefs, ev)}/>
			</div>
			<div class="tn-sd-foot"/>
		</div>
	);
	let sf_root = doc.mount_component::<SearchField>(
		find_slot,
		SearchField::default()
			.label(stencil_i18n::tr!("prefs.segments.find_segments"))
			.placeholder(stencil_i18n::tr!("prefs.segments.find_segments"))
			.value(&model.segments.query),
	);
	let find_input_el = doc
		.component_state::<SearchField>(sf_root)
		.expect("SearchField mounted")
		.field()
		.input;
	doc.on_action(sf_root, move |doc, act: &FieldAction| {
		if let FieldAction::Input(text) = act {
			find_input(doc, prefs, text);
			return true;
		}
		false
	});
	doc.on_event(find_input_el, EventKind::KeyDown, move |doc, ev| {
		find_key(doc, prefs, ev);
	});
	for each in Side::BOTH {
		let on = each == side;
		let to_btn = doc.create(Tag::Button);
		doc.append(to, to_btn);
		ui!(patch doc, to_btn =>
			<button class:on={on} role="radio" aria-checked={on.to_string()}
				title={stencil_i18n::tr!("prefs.segments.picks_go_to_the_side_side", side = stencil_i18n::Arg::display(&(each.label().to_lowercase())))}
				on:click={move |doc: &mut Document, ev: &mut Event| choose_side(doc, prefs, each, ev.current)}>
				{each.label()}
			</button>
		);
	}
	stencil_kit::slide_thumb(doc, to);
	focus::roving(doc, to, Axis::Row);
	if model.phone {
		phone_top(doc, prefs, root, pv, cols, side);
	}
	doc.on_action(root, move |doc, _: &ResetLayoutAction| {
		reset_layout(doc, prefs);
		true
	});
	doc.on_action(root, move |doc, act: &ToggleCatalogSeg| {
		toggle(doc, prefs, act.0);
		true
	});
	doc.on_action(root, move |doc, act: &SegRowAction| {
		row_action(doc, prefs, act);
		true
	});
	fill_catalog(doc, catalog);
	filter(doc, catalog, &model.segments.query);
	present(doc, prefs, root, model);
}

/// The phone's pinned top (the preview over the Left side | Right side
/// choice) and the hint over the list with its Add segment button, put
/// into designer `root` around preview `pv` and before the lists `cols`.
fn phone_top(
	doc: &mut Document,
	prefs: kit::Prefs,
	root: NodeId,
	pv: NodeId,
	cols: NodeId,
	side: Side,
) {
	doc.set_attr(root, "data-show", side.key());
	let top = doc.create(Tag::Div);
	doc.append(root, top);
	let mut tabs = NodeId::default();
	ui!(patch doc, top =>
		<div class="tn-sd-top">
			<div ref={&mut tabs} class="tn-sd-tabs" role="radiogroup" aria-label={stencil_i18n::tr!("prefs.segments.side_shown")}/>
		</div>
	);
	doc.insert_before(root, top, Some(cols));
	doc.insert_before(top, pv, Some(tabs));
	for each in Side::BOTH {
		let on = each == side;
		let btn = doc.create(Tag::Button);
		doc.append(tabs, btn);
		ui!(patch doc, btn =>
			<button class="tp-press" class:on={on} role="radio" aria-checked={on.to_string()}
				data-side={each.key()}
				on:click={move |doc: &mut Document, _| show_side(doc, prefs, each)}/>
		);
	}
	focus::roving(doc, tabs, Axis::Row);
	let hint = doc.create(Tag::Div);
	doc.append(root, hint);
	ui!(patch doc, hint =>
		<div class="tn-sd-hint">
			<span>{stencil_i18n::tr!("prefs.segments.drag_or_tap_a_row_to_move")}</span>
			<button class="tp-press tp-btn" on:click={move |doc: &mut Document, _| add_segment(doc, prefs)}>
				"+ Add segment"
			</button>
		</div>
	);
	doc.insert_before(root, hint, Some(cols));
}

/// Shows `side`'s list on the phone; catalog picks go there too.
fn show_side(doc: &mut Document, prefs: kit::Prefs, side: Side) {
	let changed = super::with_model(doc, prefs, |model| {
		let d = &mut model.segments;
		if d.side == side {
			return false;
		}
		d.side = side;
		d.open = None;
		true
	});
	if !changed {
		return;
	}
	defer(doc, |app| {
		touch::haptic(app, Haptic::Selection);
		app.render();
	});
	refresh(doc, prefs, None);
}

/// Brings the catalog's search into view and focuses it (the phone's
/// Add segment).
fn add_segment(doc: &mut Document, prefs: kit::Prefs) {
	let Some(find) = designer(doc, prefs).and_then(|root| search_input(doc, root)) else {
		return;
	};
	doc.scroll_into_view(find, ScrollBlock::Start);
	focus::focus(doc, find);
}

#[derive(Clone)]
struct ToggleCatalogSeg(&'static str);

/// Fills the catalog: every segment by family, those already shown checked.
fn fill_catalog(doc: &mut Document, catalog: NodeId) {
	for family in Family::ALL {
		let title = family.title();
		let group = doc.create(Tag::Div);
		doc.append(catalog, group);
		ui!(patch doc, group =>
			<div class="tn-sd-fam" role="group" aria-label={title.clone()} data-family={title.clone()}>
				<div class="tn-sd-fh" aria-hidden="true">
					<i:{family_icon(Some(family))} aria-hidden="true"/><span>{title}</span>
				</div>
			</div>
		);
		for seg in Engine::catalog().iter().filter(|s| s.family() == family) {
			let name = seg.name();
			let (title, about) = (seg.title(), seg.about());
			let gl = glyph(name);
			let card = doc.create(Tag::Div);
			doc.append(group, card);
			ui!(patch doc, card =>
				<div class="tn-sd-c" role="option" aria-selected="false" tabindex="-1"
					aria-label={title.clone()} title={about.clone()} data-name={name}
					on:click={ToggleCatalogSeg(name)}>
					<span class="gl" class:ico-gl={gl.is_none()} aria-hidden="true">
						if gl.is_none() { <i:{family_icon(Some(family))}/> }
						{gl.unwrap_or_default()}
					</span>
					<span class="tx">
						<span class="t">{title}<span class="nm">{name}</span></span>
						<span class="a">{about}</span>
					</span>
					<span class="at"/>
				</div>
			);
		}
	}
	ui!(retain doc, catalog =>
		<div class="tn-sd-nomatch">{stencil_i18n::tr!("prefs.segments.no_segment_matches")}</div>
	);
}

#[derive(Clone, Copy)]
struct ResetLayoutAction;

#[derive(Clone, Copy)]
enum SegRowAction {
	MoveSide(NodeId),
	Drop(NodeId),
	Tap(NodeId),
	Bar { node: NodeId, up: Option<bool> },
	DropPhone(NodeId),
}

fn row_action(doc: &mut Document, prefs: kit::Prefs, act: &SegRowAction) {
	let node = match *act {
		SegRowAction::MoveSide(n)
		| SegRowAction::Drop(n)
		| SegRowAction::Tap(n)
		| SegRowAction::Bar { node: n, .. }
		| SegRowAction::DropPhone(n) => n,
	};
	let Some(name) = item_name(doc, node) else {
		return;
	};
	match *act {
		SegRowAction::MoveSide(_) => move_side(doc, prefs, &name),
		SegRowAction::Drop(_) => drop_segment(doc, prefs, &name),
		SegRowAction::Tap(_) => {
			super::with_model(doc, prefs, |model| {
				let open = &mut model.segments.open;
				*open = (open.as_deref() != Some(&name)).then_some(name);
			});
			refresh(doc, prefs, None);
			defer(doc, |app| app.render());
		},
		SegRowAction::Bar { up, .. } => {
			let mut layout = super::with_model(doc, prefs, |m| current(m));
			let at = match up {
				Some(up) => step(&mut layout, &name, up),
				None => find(&layout, &name).map(|(side, _)| {
					let to = side.other();
					let end = to.of(&layout).len();
					place(&mut layout, &name, to, end);
					(to, end)
				}),
			};
			if let Some(at) = at {
				let before = doc
					.closest(node, ".tn-sd-it")
					.map(|it| doc.rect(it).raw().y);
				defer(doc, |app| touch::haptic(app, Haptic::Selection));
				commit(doc, prefs, layout, Some(at));
				if up.is_some()
					&& let Some(y) = before
				{
					flip(doc, prefs, at, y);
				}
			}
		},
		SegRowAction::DropPhone(_) => {
			super::with_model(doc, prefs, |m| m.segments.open = None);
			defer(doc, |app| touch::haptic(app, Haptic::Selection));
			drop_segment(doc, prefs, &name);
		},
	}
}

/// Shows the catalog entries matching `query`, as typed, and the families
/// with any.
fn filter(doc: &mut Document, catalog: NodeId, query: &str) {
	let query = stencil_i18n::search_key(query);
	let groups: Vec<NodeId> = doc
		.children(catalog)
		.iter()
		.copied()
		.filter(|&g| doc.has_class(g, "tn-sd-fam"))
		.collect();
	for group in groups {
		let family = attr(doc, group, "data-family").unwrap_or_default();
		let mut any = false;
		for row in doc.children(group).to_vec() {
			let Some(name) = attr(doc, row, "data-name") else {
				continue;
			};
			let (title, about, _) = describe(&name);
			let hit = matches(&query, &name, &title, &about, &family);
			doc.toggle_class(row, "gone", !hit);
			any |= hit;
		}
		doc.toggle_class(group, "gone", !any);
	}
	let rows = catalog_rows(doc, catalog);
	doc.toggle_class(catalog, "none", rows.is_empty());
	if let Some(&first) = rows.first() {
		for &row in &rows {
			doc.set_attr(row, "tabindex", if row == first { "0" } else { "-1" });
		}
	}
}

/// The catalog's rows the search shows, in order.
fn catalog_rows(doc: &Document, catalog: NodeId) -> Vec<NodeId> {
	doc.children(catalog)
		.iter()
		.filter(|&&g| !doc.has_class(g, "gone"))
		.flat_map(|&g| doc.children(g).iter().copied())
		.filter(|&r| doc.has_class(r, "tn-sd-c") && !doc.has_class(r, "gone"))
		.collect()
}

/// Shows the layout: refills the lists, marks the catalog, redraws the
/// preview and sets the foot; then focuses `focus` (a side and index) in
/// its list.
fn refresh(doc: &mut Document, prefs: kit::Prefs, focus_at: Option<(Side, usize)>) {
	let Some(root) = designer(doc, prefs) else {
		return;
	};
	let cell = std::rc::Rc::clone(super::model_cell(doc, prefs));
	present(doc, prefs, root, &mut cell.borrow_mut());
	if let Some((side, at)) = focus_at {
		focus_item(doc, prefs, side, at);
	}
}

fn present(doc: &mut Document, prefs: kit::Prefs, root: NodeId, model: &mut TernPrefsModel) {
	let layout = current(model);
	let style = model.settings.prompt_style;
	let custom = model.settings.prompt_parts.layout.is_some() && style != PromptStyle::Imported;
	let d = &mut model.segments;
	if d
		.open
		.as_deref()
		.is_some_and(|name| find(&layout, name).is_none())
	{
		d.open = None;
	}
	if let Some(tabs) = descendant(doc, root, "tn-sd-tabs") {
		doc.set_attr(root, "data-show", d.side.key());
		for side in Side::BOTH {
			let Some(&tab) = doc.children(tabs).get(side.index()) else {
				continue;
			};
			doc.toggle_class(tab, "on", d.side == side);
			doc.set_attr(tab, "aria-checked", (d.side == side).to_string());
			doc.set_text(
				tab,
				&stencil_i18n::tr!(
					"prefs.segments.side_side_count",
					side = stencil_i18n::Arg::display(&(side.label())),
					count = stencil_i18n::Arg::display(&(side.of(&layout).len()))
				),
			);
		}
	}
	let cols = descendant(doc, root, "tn-sd-cols").expect("designer columns");
	render_lists(doc, prefs, cols, &layout, model.phone, d.open.as_deref());
	if let Some(catalog) = descendant(doc, root, "tn-sd-catlist") {
		for group in doc.children(catalog).to_vec() {
			for r in doc.children(group).to_vec() {
				let Some(name) = attr(doc, r, "data-name") else {
					continue;
				};
				let at = find(&layout, &name).map(|(side, _)| side);
				doc.toggle_class(r, "on", at.is_some());
				doc.set_attr(r, "aria-selected", at.is_some().to_string());
				if let Some(&mark) = doc.children(r).last() {
					doc.set_text(mark, &at.map_or_default(Side::label));
				}
			}
		}
	}
	if let Some(foot) = descendant(doc, root, "tn-sd-foot") {
		let label = localized_prompt_style_label(style);
		let text = if style == PromptStyle::Imported {
			stencil_i18n::tr!("prefs.segments.your_p10k_config_picks_its_own_segments").into_owned()
		} else if custom {
			stencil_i18n::tr!("prefs.segments.reset_to_label_s_segments", label = label.as_ref())
		} else {
			stencil_i18n::tr!("prefs.segments.showing_label_s_own_segments", label = label.as_ref())
		};
		ui!(patch doc, foot =>
			<div class="tn-sd-foot">
				if custom {
					<button class="btn sm" title={text.clone()} on:click={ResetLayoutAction}><i:undo/>{text}</button>
				} else {
					<span class="cap">{text}</span>
				}
			</div>
		);
	}
	if let Some(sw) = descendant(doc, root, "tn-sd-sw") {
		let bar = preview_bar(&model.settings.prompt_config(), layout, model.prompt_look);
		prompt::draw(doc, sw, bar, model.zoom, true);
	}
}

/// The segment name, not the current index or side, owns the row, its
/// focus and its press. The two lists share a key scope.
fn render_lists(
	doc: &mut Document,
	prefs: kit::Prefs,
	cols: NodeId,
	layout: &Layout,
	phone: bool,
	open: Option<&str>,
) {
	let reorder = if phone {
		String::new()
	} else {
		format!(
			"{} · {}",
			crate::view::keymap::chord_label("alt+up"),
			crate::view::keymap::chord_label("alt+down")
		)
	};
	let lanes = Side::BOTH.map(|side| {
		let move_title = if phone {
			String::new()
		} else {
			let chord = if side == Side::Left {
				"alt+right"
			} else {
				"alt+left"
			};
			format!("{}  {}", side.other().label(), crate::view::keymap::chord_label(chord))
		};
		(side, side.of(layout), move_title)
	});
	ui!(patch doc, cols =>
		<div class="tn-sd-cols">
			for (side, names, move_title) in lanes, key = side.index() {
				<div class="tn-sd-side" data-side={side.key()}>
					<div class="tn-sd-sh"><span>{side.label()}</span><span class="n">{names.len().to_string()}</span></div>
					<div class="tn-sd-list" role="listbox" data-side={side.key()}
						aria-label={stencil_i18n::tr!("prefs.segments.side_segments", side = side.label().as_ref())}
						on:keydown={move |doc: &mut Document, ev: &mut Event| list_key(doc, prefs, ev)}
						on:pointerdown={move |doc: &mut Document, ev: &mut Event| press(doc, prefs, ev)}
						on:pointermove={move |doc: &mut Document, ev: &mut Event| follow(doc, ev)}
						on:pointerup={move |doc: &mut Document, ev: &mut Event| release(doc, prefs, ev)}
						on:pointercancel={move |doc: &mut Document, ev: &mut Event| release(doc, prefs, ev)}>
						if names.is_empty() {
							<div class="tn-sd-none" aria-hidden="true">{stencil_i18n::tr!("prefs.segments.nothing_on_the_side", side = side.label().to_lowercase().as_str())}</div>
						}
						for (at, name, title, about, gl, family, bar) in names.iter().enumerate().map(|(at, name)| {
							let (title, about, family) = describe(name);
							(at, name, title, about, if phone { None } else { glyph(name) }, family, phone && open == Some(name.as_str()))
						}), key = name.clone() {
							<div key-scope=segments class="tn-sd-it" class:tp-press={phone} class:open={bar} role="option"
								aria-selected="false" tabindex="-1" aria-label={title.clone()} aria-expanded={bar.to_string()}
								title={if phone { String::new() } else { format!("{about}  {reorder}") }}
								data-name={name.as_str()} data-at={at.to_string()}
								on:click={move |doc: &mut Document, ev: &mut Event| {
									if phone && doc.closest(ev.target, "button").is_none() {
										doc.emit(ev.current, SegRowAction::Tap(ev.current));
									}
								}}>
								if phone {
									<span class="tx">
										<span class="t">{title.clone()}<span class="id">{name.as_str()}</span></span>
										<span class="d">{about.clone()}</span>
									</span>
									<span class="hd" aria-hidden="true"><i:align-justify/></span>
									if bar {
										<div class="tn-sd-bar" role="toolbar" aria-label={stencil_i18n::tr!("prefs.segments.move_title", title = title.as_ref())}>
											<button class="tp-press tp-btn" disabled={at == 0}
												on:click={|doc: &mut Document, ev: &mut Event| bar_action(doc, ev, Some(true))}>{stencil_i18n::tr!("prefs.segments.up")}</button>
											<button class="tp-press tp-btn" disabled={at + 1 >= names.len()}
												on:click={|doc: &mut Document, ev: &mut Event| bar_action(doc, ev, Some(false))}>{stencil_i18n::tr!("prefs.segments.down")}</button>
											<button class="tp-press tp-btn"
												on:click={|doc: &mut Document, ev: &mut Event| bar_action(doc, ev, None)}>
												{if side == Side::Left { stencil_i18n::tr!("prefs.segments.move_right") } else { stencil_i18n::tr!("prefs.segments.move_left") }}
											</button>
											<button class="tp-press tp-btn x" on:click={|doc: &mut Document, ev: &mut Event| {
												ev.stop();
												doc.emit(ev.current, SegRowAction::DropPhone(ev.current));
											}}>{stencil_i18n::tr!("prefs.segments.remove")}</button>
										</div>
									}
								} else {
									<span class="gl" class:ico-gl={gl.is_none()} aria-hidden="true">
										if gl.is_none() { <i:{family_icon(family)}/> }
										{gl.unwrap_or_default()}
									</span>
									<span class="tx"><span class="t">{title.clone()}</span><span class="v">{sample_text(name)}</span></span>
									<button class="mv" tabindex="-1"
										aria-label={stencil_i18n::tr!("prefs.segments.move_title_to_the_side_side", title = title.as_ref(), side = side.other().label().to_lowercase().as_str())}
										title={move_title.as_str()}
										on:click={|doc: &mut Document, ev: &mut Event| {
											ev.stop();
											doc.emit(ev.current, SegRowAction::MoveSide(ev.current));
										}}><i:{if side == Side::Left { Icon::ArrowRight } else { Icon::ArrowLeft }}/></button>
									<button class="x" tabindex="-1" aria-label={stencil_i18n::tr!("prefs.segments.remove_title", title = title.as_ref())}
										title={format!(
											"{}  {}",
											stencil_i18n::tr!(
												"prefs.segments.remove_title",
												title = title.as_ref()
											),
											crate::view::keymap::chord_label("backspace")
										)}
										on:click={|doc: &mut Document, ev: &mut Event| {
											ev.stop();
											doc.emit(ev.current, SegRowAction::Drop(ev.current));
										}}><i:x/></button>
								}
							</div>
						}
					</div>
				</div>
			}
		</div>
	);
	for side in Side::BOTH {
		if let Some(list) = list_in(doc, cols, side) {
			focus::rove(doc, list);
		}
	}
}

fn bar_action(doc: &mut Document, ev: &mut Event, up: Option<bool>) {
	ev.stop();
	doc.emit(ev.current, SegRowAction::Bar { node: ev.current, up });
}

/// Slides the same keyed item from its old top after layout.
fn flip(doc: &mut Document, prefs: kit::Prefs, (side, at): (Side, usize), from: f32) {
	let Some(list) = designer(doc, prefs).and_then(|root| list_for(doc, root, side)) else {
		return;
	};
	let Some(&item) = items(doc, list).get(at) else {
		return;
	};
	doc.after_layout(item, move |doc| {
		let dy = doc
			.zoom_of(item)
			.at_least(f32::EPSILON)
			.local(from - doc.rect(item).raw().y);
		if dy.abs() < 0.5 {
			return;
		}
		SpringAnimation::snappy().run(
			doc,
			item,
			Fill::None,
			move |x, _, _| {
				Keyframe::new().set(P::Transform, Transform::translate_y(f64::from(dy) * (1.0 - x)))
			},
			SpringCallbacks::default(),
		);
	});
}

/// The segment name of the item holding `node`.
fn item_name(doc: &Document, node: NodeId) -> Option<String> {
	let item = doc.closest(node, ".tn-sd-it")?;
	attr(doc, item, "data-name")
}

/// Attribute `name` of `node` as text.
fn attr(doc: &Document, node: NodeId, name: &str) -> Option<String> {
	doc.attr(node, name)
		.and_then(|v| v.text())
		.map(std::borrow::Cow::into_owned)
}

/// Focuses item `at` of `side`'s list (the last one when past it; the list
/// when empty) and makes it the list's Tab stop.
fn focus_item(doc: &mut Document, prefs: kit::Prefs, side: Side, at: usize) {
	let Some(root) = designer(doc, prefs) else {
		return;
	};
	let Some(list) = list_for(doc, root, side) else {
		return;
	};
	let items = items(doc, list);
	let target = items.get(at.min(items.len().saturating_sub(1))).copied();
	match target {
		Some(item) => {
			focus::rove_to(doc, list, item);
			for &each in &items {
				doc.set_attr(each, "aria-selected", (each == item).to_string());
			}
			focus::focus(doc, item);
		},
		None => {
			// An empty list keeps a stop: the other one, else the catalog.
			if let Some(other) = list_for(doc, root, side.other())
				&& let Some(&first) = self::items(doc, other).first()
			{
				focus::rove_to(doc, other, first);
				focus::focus(doc, first);
			} else if let Some(find) = search_input(doc, root) {
				focus::focus(doc, find);
			}
		},
	}
}

/// The items of `list`, in order.
fn items(doc: &Document, list: NodeId) -> Vec<NodeId> {
	doc.children(list)
		.iter()
		.copied()
		.filter(|&n| doc.has_class(n, "tn-sd-it"))
		.collect()
}

/// The style changed (the style picker): the lists show its segments when
/// the user has none of their own, and the preview draws it.
pub(super) fn restyle(doc: &mut Document, prefs: kit::Prefs) {
	refresh(doc, prefs, None);
}

/// Focuses the designer's Left list (the palette's Prompt segments…).
pub(super) fn focus_designer(app: &mut Tern) {
	let kit = app.prefs.kit;
	let Some(row) = designer(&app.ui, kit).and_then(|root| app.ui.closest(root, ".pf-row")) else {
		return;
	};
	app.ui.scroll_into_view(row, ScrollBlock::Start);
	focus_item(&mut app.ui, kit, Side::Left, 0);
}

/// Stores `layout`, applies it everywhere, and shows it with `focus_at`
/// focused.
fn commit(doc: &mut Document, prefs: kit::Prefs, layout: Layout, focus_at: Option<(Side, usize)>) {
	let parts = super::with_model(doc, prefs, |model| {
		let style = model.settings.prompt_style;
		let mut parts = model.settings.prompt_parts.clone();
		parts.layout = stored(layout, style);
		model.settings.prompt_parts = parts.clone();
		parts
	});
	refresh(doc, prefs, focus_at);
	prompt::relayout(doc, prefs);
	defer(doc, move |app| {
		app.session.set_prompt_parts(parts);
		app.render();
	});
}

/// Adds `name` to the chosen side, or removes it when shown (a catalog
/// pick).
fn toggle(doc: &mut Document, prefs: kit::Prefs, name: &str) {
	let layout = super::with_model(doc, prefs, |model| {
		let mut layout = current(model);
		if find(&layout, name).is_some() {
			remove(&mut layout, name);
		} else {
			let side = model.segments.side;
			let end = side.of(&layout).len();
			place(&mut layout, name, side, end);
		}
		layout
	});
	commit(doc, prefs, layout, None);
}

/// Removes `name` (its ×, or ⌫ on it), focusing its neighbor.
fn drop_segment(doc: &mut Document, prefs: kit::Prefs, name: &str) {
	let (layout, at) = super::with_model(doc, prefs, |model| {
		let mut layout = current(model);
		let at = find(&layout, name);
		remove(&mut layout, name);
		(layout, at)
	});
	commit(doc, prefs, layout, at);
}

/// Moves `name` to the end of the other side (its arrow button).
fn move_side(doc: &mut Document, prefs: kit::Prefs, name: &str) {
	let Some((layout, at)) = super::with_model(doc, prefs, |model| {
		let mut layout = current(model);
		let (side, _) = find(&layout, name)?;
		let to = side.other();
		let end = to.of(&layout).len();
		place(&mut layout, name, to, end);
		let at = find(&layout, name);
		Some((layout, at))
	}) else {
		return;
	};
	commit(doc, prefs, layout, at);
}

/// Goes back to the style's own segments.
fn reset_layout(doc: &mut Document, prefs: kit::Prefs) {
	let layout = super::with_model(doc, prefs, |m| m.settings.prompt_style.parts().layout);
	let find = designer(doc, prefs).and_then(|root| search_input(doc, root));
	commit(doc, prefs, layout, None);
	if let Some(find) = find {
		focus::focus(doc, find);
	}
}

/// Sends catalog picks to `side` (the Add to choice `button`).
fn choose_side(doc: &mut Document, prefs: kit::Prefs, side: Side, button: NodeId) {
	super::with_model(doc, prefs, |m| m.segments.side = side);
	if let Some(group) = doc.parent(button) {
		for b in doc.children(group).to_vec() {
			if doc.has_class(b, "mthumb") {
				continue;
			}
			doc.toggle_class(b, "on", b == button);
			doc.set_attr(b, "aria-checked", (b == button).to_string());
		}
		stencil_kit::slide_thumb(doc, group);
	}
}

// ------------------------------------------------------------- keys

/// The list keys (see the module docs).
fn list_key(doc: &mut Document, prefs: kit::Prefs, ev: &mut Event) {
	if ev.mods.primary || ev.mods.secondary {
		return;
	}
	let Some(item) = doc.closest(ev.target, ".tn-sd-it") else {
		return;
	};
	let Some(name) = attr(doc, item, "data-name") else {
		return;
	};
	let layout = super::with_model(doc, prefs, |m| current(m));
	let Some((side, at)) = find(&layout, &name) else {
		return;
	};
	let n = side.of(&layout).len();
	let alt = ev.mods.alt;
	let done = match ev.key {
		Some(Key::Up) if alt => {
			if at > 0 {
				let mut layout = layout;
				place(&mut layout, &name, side, at - 1);
				commit(doc, prefs, layout, Some((side, at - 1)));
			}
			true
		},
		Some(Key::Down) if alt => {
			if at + 1 < n {
				let mut layout = layout;
				place(&mut layout, &name, side, at + 1);
				commit(doc, prefs, layout, Some((side, at + 1)));
			}
			true
		},
		Some(Key::Left | Key::Right) if alt => {
			let to = if ev.key == Some(Key::Left) {
				Side::Left
			} else {
				Side::Right
			};
			if to != side {
				let mut layout = layout;
				let index = at.min(to.of(&layout).len());
				place(&mut layout, &name, to, index);
				commit(doc, prefs, layout, Some((to, index)));
			}
			true
		},
		Some(Key::Left | Key::Right) => {
			let to = if ev.key == Some(Key::Left) {
				Side::Left
			} else {
				Side::Right
			};
			if to != side && !to.of(&layout).is_empty() {
				focus_item(doc, prefs, to, at);
			}
			true
		},
		Some(Key::Up) if at > 0 => {
			focus_item(doc, prefs, side, at - 1);
			true
		},
		Some(Key::Down) if at + 1 < n => {
			focus_item(doc, prefs, side, at + 1);
			true
		},
		Some(Key::Home) => {
			focus_item(doc, prefs, side, 0);
			true
		},
		Some(Key::End) => {
			focus_item(doc, prefs, side, n.saturating_sub(1));
			true
		},
		Some(Key::Backspace | Key::Delete) => {
			drop_segment(doc, prefs, &name);
			true
		},
		_ => false,
	};
	if done {
		ev.prevent();
		ev.stop();
	}
}

/// The search field's keys: ↓ enters the catalog, ⏎ picks the first
/// match, Esc clears the search.
fn find_key(doc: &mut Document, prefs: kit::Prefs, ev: &mut Event) {
	let Some(catalog) = designer(doc, prefs).and_then(|root| descendant(doc, root, "tn-sd-catlist"))
	else {
		return;
	};
	let first = catalog_rows(doc, catalog).first().copied();
	match ev.key {
		Some(Key::Down) => {
			if let Some(first) = first {
				focus_row(doc, catalog, first);
			}
		},
		Some(Key::Enter) => {
			if let Some(name) = first.and_then(|r| attr(doc, r, "data-name")) {
				toggle(doc, prefs, &name);
			}
		},
		_ => return,
	}
	ev.prevent();
	ev.stop();
}

/// The search changed: the catalog shows what matches.
fn find_input(doc: &mut Document, prefs: kit::Prefs, text: &str) {
	if let Some(catalog) =
		designer(doc, prefs).and_then(|root| descendant(doc, root, "tn-sd-catlist"))
	{
		filter(doc, catalog, text);
	}
	super::with_model(doc, prefs, |m| text.clone_into(&mut m.segments.query));
}

/// Focuses catalog row `row` and makes it the catalog's Tab stop.
fn focus_row(doc: &mut Document, catalog: NodeId, row: NodeId) {
	for group in doc.children(catalog).to_vec() {
		for r in doc.children(group).to_vec() {
			if doc.has_class(r, "tn-sd-c") {
				doc.set_attr(r, "tabindex", if r == row { "0" } else { "-1" });
			}
		}
	}
	focus::focus(doc, row);
}

/// The catalog's keys: ↑↓ Home End move, ⏎ and Space pick, ↑ on the first
/// goes back to the search field.
fn catalog_key(doc: &mut Document, prefs: kit::Prefs, ev: &mut Event) {
	if ev.mods.primary || ev.mods.secondary || ev.mods.alt {
		return;
	}
	let catalog = ev.current;
	let find = designer(doc, prefs).and_then(|root| search_input(doc, root));
	let rows = catalog_rows(doc, catalog);
	let Some(at) = doc
		.closest(ev.target, ".tn-sd-c")
		.and_then(|r| rows.iter().position(|&x| x == r))
	else {
		return;
	};
	let to = match ev.key {
		Some(Key::Up) if at == 0 => {
			if let Some(find) = find {
				focus::focus(doc, find);
			}
			None
		},
		Some(Key::Up) => Some(at - 1),
		Some(Key::Down) if at + 1 < rows.len() => Some(at + 1),
		Some(Key::Down) => return,
		Some(Key::Home) => Some(0),
		Some(Key::End) => Some(rows.len() - 1),
		Some(Key::Enter | Key::Space) => {
			if let Some(name) = attr(doc, rows[at], "data-name") {
				toggle(doc, prefs, &name);
				// The catalog was marked again; focus stays on the row.
				focus_row(doc, catalog, rows[at]);
			}
			None
		},
		_ => return,
	};
	ev.prevent();
	ev.stop();
	if let Some(&row) = to.and_then(|i| rows.get(i)) {
		focus_row(doc, catalog, row);
	}
}

// ------------------------------------------------------------- dragging

/// A primary press on a segment (not its buttons): a drag may start.
fn press(doc: &mut Document, prefs: kit::Prefs, ev: &mut Event) {
	if ev.button != PointerButton::Primary || doc.closest(ev.target, "button").is_some() {
		return;
	}
	let (layout, own) = super::with_model(doc, prefs, |m| (current(m), m.phone));
	let Some(cols) = doc.closest(ev.current, ".tn-sd-cols") else {
		return;
	};
	// On the phone only the ≡ handle drags; a tap on the row opens its bar.
	if own && doc.closest(ev.target, ".hd").is_none() {
		return;
	}
	let Some(item) = doc.closest(ev.target, ".tn-sd-it") else {
		return;
	};
	let Some(name) = attr(doc, item, "data-name") else {
		return;
	};
	let Some(from) = find(&layout, &name) else {
		return;
	};
	let mut slots = [Vec::new(), Vec::new()];
	let mut boxes = [Rect::ZERO; 2];
	for side in Side::BOTH {
		let Some(list) = list_in(doc, cols, side) else {
			continue;
		};
		let r = doc.rect(list).raw();
		boxes[side.index()] = r;
		let rows = items(doc, list);
		let mut tops: Vec<f32> = rows.iter().map(|&i| doc.rect(i).raw().y).collect();
		let end = rows
			.last()
			.map_or(r.y, |&last| doc.rect(last).raw().y + doc.rect(last).raw().h);
		tops.push(end);
		slots[side.index()] = tops;
	}
	doc.set_pointer_capture(item);
	// Focus without scrolling: the slots were just measured.
	focus::rove_to(doc, ev.current, item);
	doc.focus(item);
	doc.set_state(ev.current, Press {
		name,
		from,
		start: Vec2::new(ev.x, ev.y),
		slots,
		boxes,
		lifted: false,
		to: from,
		own,
	});
}

/// Where a segment held at window point (`x`, `y`) drops: the list under
/// it (else the nearer one) and the slot whose middle it passed.
fn drop_at(press: &Press, x: f32, y: f32) -> (Side, usize) {
	let side = if press.own { Some(press.from.0) } else { None };
	let side = side
		.or_else(|| {
			Side::BOTH.into_iter().find(|s| {
				let Rect { x: l, w, .. } = press.boxes[s.index()];
				(l..=l + w).contains(&x)
			})
		})
		.unwrap_or_else(|| {
			let mid = |s: Side| {
				let Rect { x: l, w, .. } = press.boxes[s.index()];
				f32::midpoint(l, l + w)
			};
			if (x - mid(Side::Left)).abs() <= (x - mid(Side::Right)).abs() {
				Side::Left
			} else {
				Side::Right
			}
		});
	let slots = &press.slots[side.index()];
	// The held one leaves its own list's slot.
	let own = (press.from.0 == side).then_some(press.from.1);
	let mut to = 0;
	for (i, &[a, b]) in slots.array_windows().enumerate() {
		if Some(i) == own {
			continue;
		}
		if y > f32::midpoint(a, b) {
			to += 1;
		}
	}
	(side, to)
}

/// Moves the held segment with the pointer (lifting it past the threshold)
/// and slides the others out of its way.
fn follow(doc: &mut Document, ev: &mut Event) {
	let Some(cols) = doc.closest(ev.current, ".tn-sd-cols") else {
		return;
	};
	let Some(mut press) = doc.take_state::<Press>(ev.current) else {
		return;
	};
	let crossed = drag(doc, cols, ev, &mut press);
	doc.set_state(ev.current, press);
	if crossed {
		defer(doc, |app| touch::haptic(app, Haptic::Light));
	}
}

fn drag(doc: &mut Document, cols: NodeId, ev: &mut Event, press: &mut Press) -> bool {
	let d = Vec2::new(ev.x, ev.y) - press.start;
	let picked = if press.lifted {
		false
	} else {
		if d.length() < DRAG_THRESHOLD {
			return false;
		}
		press.lifted = true;
		// A drag, so the release is no click.
		doc.deny_click();
		for side in Side::BOTH {
			if let Some(list) = list_in(doc, cols, side) {
				doc.add_class(list, "dragging");
			}
		}
		true
	};
	ev.prevent();
	let to = drop_at(press, ev.x, ev.y);
	let crossed = picked || to != press.to;
	press.to = to;
	// The room the held segment takes: what the others slide by.
	let (side, at) = press.from;
	let own = &press.slots[side.index()];
	let gap = own
		.get(at + 1)
		.zip(own.get(at))
		.map_or_default(|(b, a)| b - a);
	for side in Side::BOTH {
		let Some(list) = list_in(doc, cols, side) else {
			continue;
		};
		let held = (press.from.0 == side).then_some(press.from.1);
		let mut slot = 0;
		for (i, item) in items(doc, list).into_iter().enumerate() {
			let scale = doc.zoom_of(item).at_least(f32::EPSILON);
			if Some(i) == held {
				doc.add_class(item, "lifted");
				doc.style(item)
					.set(P::Transform, Transform::translate(scale.local(d.x), scale.local(d.y)));
				continue;
			}
			// Where it sits among the others, and whether the held one goes
			// before it.
			let before = press.to.0 == side && press.to.1 <= slot;
			let shift = match held {
				Some(h) if i > h && !before => -gap,
				Some(h) if i < h && before => gap,
				None if before => gap,
				_ => 0.0,
			};
			if shift == 0.0 {
				doc.style(item).clear(P::Transform);
			} else {
				doc.style(item)
					.set(P::Transform, Transform::translate_y(scale.local(shift)));
			}
			slot += 1;
		}
	}
	crossed
}

/// Ends a press: a drag drops the segment where it is held.
fn release(doc: &mut Document, prefs: kit::Prefs, ev: &mut Event) {
	let Some(press) = doc.take_state::<Press>(ev.current) else {
		return;
	};
	let Some(cols) = doc.closest(ev.current, ".tn-sd-cols") else {
		return;
	};
	for side in Side::BOTH {
		let Some(list) = list_in(doc, cols, side) else {
			continue;
		};
		doc.remove_class(list, "dragging");
		for item in items(doc, list) {
			doc.remove_class(item, "lifted");
			doc.style(item).clear(P::Transform);
		}
	}
	if ev.kind == EventKind::PointerCancel || !press.lifted || press.to == press.from {
		return;
	}
	let mut layout = super::with_model(doc, prefs, |m| current(m));
	let (side, to) = press.to;
	place(&mut layout, &press.name, side, to);
	commit(doc, prefs, layout, Some((side, to)));
}

#[cfg(test)]
mod tests {
	use super::*;

	fn layout(left: &[&str], right: &[&str]) -> Layout {
		let names = |l: &[&str]| l.iter().map(|&n| n.to_owned()).collect();
		Layout { left: names(left), right: names(right) }
	}

	#[test]
	fn placing_a_segment_moves_it_and_keeps_it_once() {
		let mut l = layout(&["os_icon", "dir", "vcs"], &["time"]);
		place(&mut l, "vcs", Side::Left, 0);
		assert_eq!(l, layout(&["vcs", "os_icon", "dir"], &["time"]));
		place(&mut l, "dir", Side::Right, 9);
		assert_eq!(l, layout(&["vcs", "os_icon"], &["time", "dir"]));
		place(&mut l, "kubecontext", Side::Right, 0);
		assert_eq!(l, layout(&["vcs", "os_icon"], &["kubecontext", "time", "dir"]));
		remove(&mut l, "time");
		assert_eq!(find(&l, "dir"), Some((Side::Right, 1)));
		assert_eq!(find(&l, "time"), None);
	}

	#[test]
	fn the_styles_own_segments_are_stored_as_none() {
		let style = PromptStyle::Classic;
		assert_eq!(stored(style.parts().layout, style), None);
		let mut mine = style.parts().layout;
		mine.left.reverse();
		mine.left.push(String::from("kubecontext"));
		assert_eq!(stored(mine.clone(), style), Some(mine));
	}

	#[test]
	fn a_drop_lands_on_the_slot_whose_middle_the_pointer_passed() {
		let press = Press {
			name:   String::from("b"),
			from:   (Side::Left, 1),
			start:  Vec2::new(10.0, 30.0),
			slots:  [vec![0.0, 20.0, 40.0, 60.0], vec![0.0, 20.0, 40.0]],
			boxes:  [Rect { x: 0.0, y: 0.0, w: 100.0, h: 60.0 }, Rect {
				x: 110.0,
				y: 0.0,
				w: 100.0,
				h: 40.0,
			}],
			lifted: true,
			to:     (Side::Left, 1),
			own:    false,
		};
		// Over its own slot: stays.
		assert_eq!(drop_at(&press, 10.0, 30.0), (Side::Left, 1));
		// Above the first one's middle: first.
		assert_eq!(drop_at(&press, 10.0, 5.0), (Side::Left, 0));
		// Past the last one's middle: last.
		assert_eq!(drop_at(&press, 10.0, 55.0), (Side::Left, 2));
		// Over the other list, between its two.
		assert_eq!(drop_at(&press, 150.0, 25.0), (Side::Right, 1));
		// Beside both: the nearer.
		assert_eq!(drop_at(&press, 300.0, 100.0), (Side::Right, 2));
		// Kept to its own list (the phone): the other list's box is ignored.
		let own = Press { own: true, ..press };
		assert_eq!(drop_at(&own, 150.0, 25.0), (Side::Left, 1));
		assert_eq!(drop_at(&own, 300.0, 55.0), (Side::Left, 2));
	}

	#[test]
	fn a_step_swaps_with_the_neighbor_and_stops_at_the_ends() {
		let mut l = layout(&["os_icon", "dir", "vcs"], &["time"]);
		assert_eq!(step(&mut l, "vcs", true), Some((Side::Left, 1)));
		assert_eq!(l, layout(&["os_icon", "vcs", "dir"], &["time"]));
		assert_eq!(step(&mut l, "os_icon", false), Some((Side::Left, 1)));
		assert_eq!(l, layout(&["vcs", "os_icon", "dir"], &["time"]));
		assert_eq!(step(&mut l, "vcs", true), None);
		assert_eq!(step(&mut l, "dir", false), None);
		assert_eq!(step(&mut l, "time", false), None);
		assert_eq!(step(&mut l, "kubecontext", true), None);
		assert_eq!(l, layout(&["vcs", "os_icon", "dir"], &["time"]));
	}

	#[test]
	fn every_segment_has_a_sample_for_the_preview_and_the_search_finds_it() {
		for seg in Engine::catalog() {
			let (title, about, family) = describe(seg.name());
			assert!(!title.is_empty() && !about.is_empty(), "{}", seg.name());
			assert_eq!(family, Some(seg.family()));
			assert!(matches(&stencil_i18n::search_key(seg.name()), seg.name(), &title, &about, ""));
		}
		let names = [String::from("kubecontext"), String::from("vi_mode")];
		let (state, values) = sampled(&names);
		assert_eq!(state.vi, "insert");
		if segment("kubecontext").is_some_and(|s| matches!(s.sample(), Out::Segments(_))) {
			assert!(values.extra.contains_key("kubecontext"));
		}
		assert!(matches("kube ctx", "kubecontext", "Kubernetes ctx", "", "Cloud"));
		assert!(!matches("aws", "kubecontext", "Kubernetes context", "", "Cloud"));
	}

	#[test]
	fn core_and_state_icons_are_in_p10ks_table() {
		for name in [
			"os_icon",
			"dir",
			"vcs",
			"direnv",
			"virtualenv",
			"node_version",
			"go_version",
			"rust_version",
			"context",
			"time",
			"status",
			"command_execution_time",
			"background_jobs",
		] {
			assert!(core_icon(name).and_then(icon_glyph).is_some(), "{name}");
		}
	}
}
