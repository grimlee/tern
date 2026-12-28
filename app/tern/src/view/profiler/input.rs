//! A profile block's pointer and keys: the graph (select, zoom, scroll,
//! pinch, hover card, box menu), the functions sheet (pick, sort), the
//! search, the thread picker and the bar's switches.

use stencil_i18n::tr;
use stencil_kit::MenuItem;
use stencil_ui::{
	Document, Event, Key, Modifiers, NodeId, PointerButton, RetainedComponent, ScrollBlock, Tag, ui,
};
use tern_icons::Icon;

use super::{ProfilerPane, ProfilerView, Show, Sort, Tern, functions};
use crate::{
	profiling::{Label, short},
	session::Pane,
	view::menus,
};

/// How far a ⌘-scroll step zooms (per px of travel).
const WHEEL_ZOOM: f64 = 0.01;

/// Whether `ev` is a secondary press (a ⌃-click on macOS).
pub(super) fn secondary(ev: &Event) -> bool {
	ev.button == PointerButton::Secondary || (cfg!(target_os = "macos") && ev.mods.secondary)
}

/// Block `id`'s view, when it shows its graph.
fn ready(app: &mut Tern, id: u64) -> Option<&mut ProfilerView> {
	app.stage
		.registered_mut::<crate::view::profiler::ProfilerView>(id)
		.filter(|v| v.show == Show::Ready)
}

/// Brings block `id`'s view up to date after a change of its own and
/// repaints the graph.
pub fn resync(app: &mut Tern, id: u64) {
	let zoom = crate::view::zoom::factor(app);
	let Tern { ui, stage, profiles, session, .. } = app;
	if let Some(block) = session.pane(id).and_then(Pane::profile)
		&& let Some(view) = stage.registered_mut::<ProfilerView>(id)
	{
		super::sync_view(ui, view, block, profiles, zoom);
		ui.mark_paint(view.canvas(ui));
	}
}

/// Selects `node` in block `id` (none: clears the selection).
pub fn select(app: &mut Tern, id: u64, node: Option<u32>) {
	let Some(view) = ready(app, id) else {
		return;
	};
	view.flame.borrow_mut().selected = node.filter(|&n| n != 0);
	resync(app, id);
}

/// Zooms block `id` into `node` (the root: everything); it is selected.
pub fn zoom(app: &mut Tern, id: u64, node: u32) {
	let now = app.ui.now;
	let Some(view) = ready(app, id) else {
		return;
	};
	{
		let mut flame = view.flame.borrow_mut();
		flame.zoom_to(node, now);
		if node != 0 {
			flame.selected = Some(node);
		}
	}
	resync(app, id);
}

/// Zooms block `id` into its selected box.
pub fn zoom_selected(app: &mut Tern, id: u64) {
	let selected = app
		.stage
		.registered::<crate::view::profiler::ProfilerView>(id)
		.and_then(|v| v.flame.borrow().selected);
	if let Some(node) = selected {
		zoom(app, id, node);
	}
}

/// Secondary presses outside the graph open the pane menu, except on native
/// text controls.
pub(super) fn pane_press(doc: &mut Document, id: u64, ev: &mut Event) {
	if secondary(ev) && doc.closest(ev.target, "input").is_none() {
		ev.prevent();
		ev.stop();
		let (x, y) = (ev.x, ev.y);
		crate::view::defer(doc, move |app| pane_menu(app, id, x, y));
	}
}

fn pane_menu(app: &mut Tern, id: u64, x: f32, y: f32) {
	menus::pane_menu(app, id, stencil_termview::GridMenu { x, y, ..Default::default() });
}

/// A press on the graph selects a box or opens its menu; taps select on
/// release.
pub fn graph_press_doc(doc: &mut Document, id: u64, root: NodeId, ev: &mut Event) {
	if !doc
		.component_state::<ProfilerPane>(root)
		.is_some_and(|s| s.props.show == Show::Ready)
	{
		return;
	}
	let sec = secondary(ev);
	let canvas = ev.current;
	doc.focus(canvas);
	if sec {
		ev.prevent();
		ev.stop();
	} else if ev.button != PointerButton::Primary {
		return;
	}
	let (x, y) = (ev.x, ev.y);
	let rect = doc.rect(canvas).raw();
	crate::view::defer(doc, move |app| {
		if !sec && super::super::phone::on(app) {
			return;
		}
		let now = app.ui.now;
		let Some(view) = ready(app, id) else {
			return;
		};
		let hit = {
			let mut flame = view.flame.borrow_mut();
			flame.advance(now);
			flame.hit(x - rect.x, y - rect.y)
		};
		if sec && hit.is_none() {
			pane_menu(app, id, x, y);
			return;
		}
		select(app, id, hit);
		if sec && let Some(node) = hit {
			node_menu(app, id, node, x, y);
		}
	});
}

/// A double click zooms into the box under it, or out to everything.
pub fn graph_double_at(app: &mut Tern, id: u64, x: f32, y: f32) {
	let Some(view) = app
		.stage
		.registered::<ProfilerView>(id)
		.filter(|v| v.show == Show::Ready)
	else {
		return;
	};
	let r = app.ui.rect(view.canvas(&app.ui)).raw();
	let hit = {
		let mut flame = view.flame.borrow_mut();
		flame.advance(app.ui.now);
		flame.hit(x - r.x, y - r.y)
	};
	zoom(app, id, hit.unwrap_or(0));
}

/// Pointer motion should only patch the hover card, not controls or the table.
pub(super) struct HoverCard;

#[derive(Default)]
pub(super) struct Tip {
	on:    bool,
	name:  String,
	from:  String,
	total: String,
	own:   String,
	vx:    f32,
	vy:    f32,
}

impl RetainedComponent for HoverCard {
	type Action = std::convert::Infallible;
	type Props<'a> = bool;
	type State = Tip;

	fn mount(doc: &mut Document, parent: NodeId, _: bool) -> (NodeId, Tip) {
		let root = doc.create(Tag::Div);
		doc.append(parent, root);
		(root, Tip::default())
	}

	fn patch(_: &mut Document, _: NodeId, tip: &mut Tip, ready: bool) {
		tip.on &= ready;
	}

	fn render(doc: &mut Document, root: NodeId, tip: &mut Tip) {
		ui!(patch doc, root =>
			<div class="fl-tip" class:on={tip.on} aria-hidden="true">
				<div class="fl-tip-n">{tip.name.as_str()}</div>
				<div class="fl-tip-m" class:none={tip.from.is_empty()}>{tip.from.as_str()}</div>
				<div class="fl-tip-g">
					<span class="k">{tr!("widgets.profiler.total")}</span>
					<span class="v">{tip.total.as_str()}</span>
					<span class="k">{tr!("widgets.profiler.self")}</span>
					<span class="v">{tip.own.as_str()}</span>
				</div>
			</div>
		);
		if !tip.on {
			return;
		}
		let (vx, vy) = (tip.vx, tip.vy);
		doc.after_layout(root, move |doc| {
			let graph = doc.parent(root).expect("hover card in graph");
			let area = doc.rect(graph).raw();
			let size = doc.box_size(root);
			let offset = |at: f32, len: f32, limit: f32| {
				if at + super::TIP_GAP + len > limit {
					(at - super::TIP_GAP - len).max(4.0)
				} else {
					at + super::TIP_GAP
				}
			};
			let left = offset(vx - area.x, size.w, area.w);
			let top = offset(vy - area.y, size.h, area.h);
			super::place_doc(doc, root, left, top);
		});
	}
}

pub(super) fn hide_tip(doc: &mut Document, tip: NodeId) {
	doc.update_component::<HoverCard, _>(tip, |_, tip| tip.on = false);
}

/// A move within one box changes only the card's position.
pub fn hover_at(app: &mut Tern, id: u64, vx: f32, vy: f32) {
	let Some(view) = app
		.stage
		.registered::<ProfilerView>(id)
		.filter(|v| v.show == Show::Ready)
	else {
		return;
	};
	let bindings = view.bindings(&app.ui);
	let (canvas, tip) = (bindings.canvas, bindings.tip);
	let r = app.ui.rect(canvas).raw();
	let (hit, changed) = {
		let mut flame = view.flame.borrow_mut();
		flame.advance(app.ui.now);
		let hit = flame.hit(vx - r.x, vy - r.y);
		let changed = flame.hover != hit;
		flame.hover = hit;
		(hit, changed)
	};
	if changed {
		app.ui.mark_paint(canvas);
	}
	let (Some(node), Some(profile), Some(tree)) = (hit, &view.profile, &view.tree) else {
		if changed {
			hide_tip(&mut app.ui, tip);
		}
		return;
	};
	app.ui.update_component::<HoverCard, _>(tip, |_, tip| {
		tip.vx = vx;
		tip.vy = vy;
		if !changed && tip.on {
			return;
		}
		let n = &tree.nodes[node as usize];
		let whole = tree.nodes[0].total;
		tip.on = true;
		tip.name = short(&view.label(node)).into_owned();
		tip.from = match n.label {
			Label::Frame(f) => profile.module(f).unwrap_or_default().to_owned(),
			Label::Thread(_) => tr!("widgets.profiler.thread").into_owned(),
			Label::Root => String::new(),
		};
		let weight = |value| {
			format!(
				"{}  {}",
				functions::share(value, whole),
				functions::weight(value, profile.meta.time_weighted)
			)
		};
		tip.total = weight(n.total);
		tip.own = weight(n.own);
	});
}

/// The pointer left the graph: nothing is hovered.
pub fn graph_leave(app: &mut Tern, id: u64) {
	let Some(view) = app.stage.registered::<ProfilerView>(id) else {
		return;
	};
	if view.flame.borrow_mut().hover.take().is_some() {
		let bindings = view.bindings(&app.ui);
		let (canvas, tip) = (bindings.canvas, bindings.tip);
		app.ui.mark_paint(canvas);
		hide_tip(&mut app.ui, tip);
	}
}

/// Wheel scrolls or pans; with ⌘ (or ⌃) it zooms around the pointer.
pub fn graph_wheel_doc(doc: &mut Document, id: u64, root: NodeId, ev: &mut Event) {
	if !doc
		.component_state::<ProfilerPane>(root)
		.is_some_and(|s| s.props.show == Show::Ready)
	{
		return;
	}
	ev.prevent();
	ev.stop();
	let canvas = ev.current;
	let at_x = ev.x - doc.rect(canvas).raw().x;
	let (delta, mods) = (ev.delta, ev.mods);
	crate::view::defer(doc, move |app| {
		let now = app.ui.now;
		let Some(view) = ready(app, id) else {
			return;
		};
		{
			let mut flame = view.flame.borrow_mut();
			flame.advance(now);
			let (mut dx, mut dy) = (delta[0], delta[1]);
			if mods.primary || mods.secondary {
				flame.zoom_at(at_x, (f64::from(dy) * WHEEL_ZOOM).exp());
			} else {
				if mods.shift && dx == 0.0 {
					(dx, dy) = (dy, 0.0);
				}
				flame.pan(dx);
				flame.scroll(dy);
			}
		}
		graph_leave(app, id);
		app.ui.mark_paint(canvas);
	});
}

/// A pinch on the graph zooms around the fingers.
pub fn graph_pinch_doc(doc: &mut Document, id: u64, root: NodeId, ev: &mut Event) {
	if !doc
		.component_state::<ProfilerPane>(root)
		.is_some_and(|s| s.props.show == Show::Ready)
		|| ev.scale <= 0.0
	{
		return;
	}
	ev.prevent();
	ev.stop();
	let canvas = ev.current;
	let at_x = ev.x - doc.rect(canvas).raw().x;
	let scale = ev.scale;
	crate::view::defer(doc, move |app| {
		let now = app.ui.now;
		let Some(view) = ready(app, id) else {
			return;
		};
		{
			let mut flame = view.flame.borrow_mut();
			flame.advance(now);
			flame.zoom_at(at_x, 1.0 / f64::from(scale));
		}
		graph_leave(app, id);
		app.ui.mark_paint(canvas);
	});
}

/// Synchronous `KeyDown` filter on the graph; dispatches state changes via
/// `defer`.
pub fn graph_key_doc(doc: &mut Document, id: u64, root: NodeId, ev: &mut Event) {
	let Some(key) = ev.key else {
		return;
	};
	let m = ev.mods;
	if m.primary || m.secondary || m.alt {
		return;
	}
	let Some(props) = doc.component_state::<ProfilerPane>(root).map(|s| &s.props) else {
		return;
	};
	let consumed = match props.show {
		Show::Sampling => matches!(key, Key::Enter | Key::Escape),
		Show::Ready => {
			matches!(
				key,
				Key::Up | Key::Down | Key::Left | Key::Right | Key::Enter | Key::Char('0' | 'i' | '/')
			) || (key == Key::Escape && props.escapes)
		},
		_ => false,
	};
	if consumed {
		ev.prevent();
		ev.stop();
		crate::view::defer(doc, move |app| graph_key(app, id, key, m));
	}
}

/// Keys on the graph (the table in the module docs); while this window
/// records, ⏎ stops and Esc cancels.
pub fn graph_key(app: &mut Tern, id: u64, key: Key, m: Modifiers) {
	if m.primary || m.secondary || m.alt {
		return;
	}
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::profiler::ProfilerView>(id)
	else {
		return;
	};
	if view.show == Show::Sampling {
		match key {
			Key::Enter => {
				super::stop(app, id);
			},
			Key::Escape => {
				super::cancel(app, id);
			},
			_ => {},
		}
		return;
	}
	if view.show != Show::Ready {
		return;
	}
	let Some(tree) = view.tree.clone() else {
		return;
	};
	let (selected, focus) = {
		let f = view.flame.borrow();
		(f.selected, f.focus)
	};
	let first = || tree.nodes[focus as usize].children.first().copied();
	let goto = match key {
		Key::Up => Some(selected.map_or(focus, |s| tree.nodes[s as usize].parent)),
		Key::Down => match selected {
			Some(s) => tree.nodes[s as usize].children.first().copied(),
			None => first(),
		},
		Key::Left | Key::Right => selected.and_then(|s| {
			let siblings = &tree.nodes[tree.nodes[s as usize].parent as usize].children;
			let at = siblings.iter().position(|&c| c == s)?;
			if key == Key::Left {
				at.checked_sub(1).map(|i| siblings[i])
			} else {
				siblings.get(at + 1).copied()
			}
		}),
		_ => None,
	};
	if matches!(key, Key::Up | Key::Down | Key::Left | Key::Right) {
		if let Some(node) = goto.filter(|&n| n != 0) {
			view.flame.borrow_mut().reveal(node);
			select(app, id, Some(node));
		}
		return;
	}
	match key {
		Key::Enter => {
			zoom_selected(app, id);
		},
		Key::Escape => {
			let picked = view.picked.is_some();
			let searching = !view.query.is_empty();
			if !(picked || searching || focus != 0 || selected.is_some()) {
				return;
			}
			if picked {
				pick(app, id, None);
			} else if searching {
				clear_search(app, id);
			} else if focus != 0 {
				zoom(app, id, tree.nodes[focus as usize].parent);
			} else {
				select(app, id, None);
			}
		},
		Key::Char('0') => {
			zoom(app, id, 0);
		},
		Key::Char('i') => {
			let inverted = app
				.session
				.pane(id)
				.and_then(Pane::profile)
				.is_some_and(|b| b.inverted);
			app.session.set_profile_inverted(id, !inverted);
			app.render();
		},
		Key::Char('/') => {
			super::focus_filter(app);
		},
		_ => {},
	}
}

/// The menu of box `node` in block `id` at (`x`, `y`).
fn node_menu(app: &mut Tern, id: u64, node: u32, x: f32, y: f32) {
	let Some(view) = app
		.stage
		.registered::<crate::view::profiler::ProfilerView>(id)
	else {
		return;
	};
	let Some(tree) = view.tree.clone() else {
		return;
	};
	let name = view.label(node);
	let label = tree.nodes[node as usize].label;
	let focus = view.flame.borrow().focus;
	let stack: Vec<String> = tree
		.path(node)
		.into_iter()
		.skip(1)
		.map(|n| view.label(n))
		.collect();
	// The zooms that move the graph, on one row: into the box (not the one
	// shown whole), out a level and out to everything (when that is not
	// the same as out a level).
	let mut zooms: Vec<(Icon, std::borrow::Cow<'static, str>, String, u32)> = Vec::new();
	if node != focus {
		let enter = stencil_kit::named_chord(&["enter"]);
		zooms.push((Icon::ZoomIn, tr!("widgets.profiler_input.zoom_in"), enter, node));
	}
	if focus != 0 {
		let parent = tree.nodes[focus as usize].parent;
		zooms.push((Icon::ZoomOut, tr!("widgets.profiler_input.zoom_out"), "esc".into(), parent));
		if parent != 0 {
			zooms.push((Icon::Fit, tr!("widgets.profiler_input.show_everything"), "0".into(), 0));
		}
	}
	let mut items = Vec::new();
	match zooms.len() {
		0 => {},
		1 => {
			let (icon, text, keys, to) = zooms.remove(0);
			items.push(MenuItem::new(text).lead(icon).keys(&keys).on_click(
				move |doc: &mut Document| {
					crate::view::defer(doc, move |app| zoom(app, id, to));
				},
			));
		},
		_ => {
			let buttons = zooms
				.into_iter()
				.map(|(icon, text, keys, to)| menus::RowButton {
					icon,
					title: format!("{text}  {keys}"),
					on: false,
					run: std::rc::Rc::new(move |app: &mut Tern| zoom(app, id, to)),
				})
				.collect();
			items.push(menus::icon_row(tr!("widgets.profiler_input.zoom"), Icon::ZoomIn, buttons));
		},
	}
	if let Label::Frame(frame) = label {
		items.push(
			MenuItem::new(tr!("widgets.profiler_input.light_every_call"))
				.lead(Icon::Search)
				.on_click(move |doc: &mut Document| {
					crate::view::defer(doc, move |app| pick(app, id, Some(frame)));
				}),
		);
	}
	if !items.is_empty() {
		items.push(MenuItem::separator());
	}
	items.push(
		MenuItem::new(tr!("widgets.profiler_input.copy_name"))
			.lead(Icon::Copy)
			.sub(menus::keycaps(crate::view::commands::Command::Copy))
			.on_click(move |doc: &mut Document| doc.copy(name.clone())),
	);
	items.push(
		MenuItem::new(tr!("widgets.profiler_input.copy_stack"))
			.lead(Icon::Stack)
			.on_click(move |doc: &mut Document| doc.copy(stack.join("\n"))),
	);
	menus::open_at(app, x, y, items);
}

/// Picks `frame`'s function in block `id` (none: unpicks): its every call
/// lights, the heaviest is selected and brought into view.
pub fn pick(app: &mut Tern, id: u64, frame: Option<u32>) {
	let Some(view) = ready(app, id) else {
		return;
	};
	view.picked = frame;
	view.cursor = frame.and_then(|f| view.rows.iter().position(|&i| view.functions[i].frame == f));
	super::light(view);
	if let Some(node) = frame.and_then(|f| view.heaviest(f)) {
		let mut flame = view.flame.borrow_mut();
		flame.reveal(node);
		flame.selected = Some(node);
	}
	let cursor = view.cursor;
	let Tern { ui, stage, .. } = app;
	if let Some(view) = stage.registered_mut::<crate::view::profiler::ProfilerView>(id) {
		// A row out of view (or at its edge, where the foot opening may
		// cover it) comes to the middle.
		let table = &view.bindings(ui).table;
		let body = table.body;
		let shown = stencil_kit::rows::visible(ui, body, table.scroller);
		if let Some(row) = cursor.filter(|&r| !(shown.start < r && r + 1 < shown.end)) {
			ui.reveal_item(body, row, ScrollBlock::Center);
		}
		super::refill(ui, view);
	}
	resync(app, id);
}

/// Sorts block `id`'s functions by `sort`.
pub fn sort(app: &mut Tern, id: u64, sort: Sort) {
	let Tern { ui, stage, .. } = app;
	let Some(view) = stage.registered_mut::<crate::view::profiler::ProfilerView>(id) else {
		return;
	};
	view.sort = sort;
	super::arrange(ui, view);
	resync(app, id);
}

/// A press in the functions sheet picks the function under it (again: unpicks).
pub fn list_press_at(app: &mut Tern, id: u64, target: NodeId) {
	let Some(view) = app.stage.registered::<ProfilerView>(id) else {
		return;
	};
	let table = &view.bindings(&app.ui).table;
	let Some(&at) = app
		.ui
		.item_index(table.body, target)
		.and_then(|row| view.rows.get(row))
	else {
		return;
	};
	let frame = view.functions[at].frame;
	let picked = (view.picked != Some(frame)).then_some(frame);
	let list = table.scroller;
	app.ui.focus(list);
	pick(app, id, picked);
}

/// A double click on a function zooms into its heaviest call.
pub fn list_double_at(app: &mut Tern, id: u64, row: usize) {
	let Some(view) = app.stage.registered::<ProfilerView>(id) else {
		return;
	};
	let Some(&at) = view.rows.get(row) else {
		return;
	};
	let frame = view.functions[at].frame;
	let node = view.heaviest(frame);
	pick(app, id, Some(frame));
	if let Some(node) = node {
		zoom(app, id, node);
	}
}

/// Synchronous `KeyDown` filter on the functions sheet.
pub fn list_key_doc(doc: &mut Document, id: u64, root: NodeId, ev: &mut Event) {
	let Some(key) = ev.key else {
		return;
	};
	if !doc
		.component_state::<ProfilerPane>(root)
		.is_some_and(|s| s.props.show == Show::Ready && s.props.side_len != 0)
	{
		return;
	}
	if matches!(key, Key::Up | Key::Down | Key::Home | Key::End | Key::Enter | Key::Escape) {
		ev.prevent();
		ev.stop();
		crate::view::defer(doc, move |app| list_key(app, id, key));
	}
}

/// Keys in the functions sheet: ↑↓ pick the function above or below, ⏎
/// zooms into its heaviest call, Esc unpicks and returns to the graph.
pub fn list_key(app: &mut Tern, id: u64, key: Key) {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::profiler::ProfilerView>(id)
		.filter(|v| v.show == Show::Ready)
	else {
		return;
	};
	let len = view.rows.len();
	if len == 0 {
		return;
	}
	let row = match key {
		Key::Up => Some(view.cursor.map_or_default(|c| c.saturating_sub(1))),
		Key::Down => Some(view.cursor.map_or_default(|c| (c + 1).min(len - 1))),
		Key::Home => Some(0),
		Key::End => Some(len - 1),
		_ => None,
	};
	if let Some(row) = row {
		let frame = view.functions[view.rows[row]].frame;
		// Stepping scrolls as little as it can.
		let table = view.bindings(&app.ui).table.body;
		app.ui.reveal_item(table, row, ScrollBlock::Nearest);
		pick(app, id, Some(frame));
		return;
	}
	match key {
		Key::Enter => {
			let node = view.picked.and_then(|p| view.heaviest(p));
			if let Some(node) = node {
				zoom(app, id, node);
			}
		},
		Key::Escape => {
			let canvas = view.canvas(&app.ui);
			pick(app, id, None);
			app.ui.focus(canvas);
		},
		_ => {},
	}
}

/// Sets block `id`'s search to `text` (lowercase).
pub fn set_query(app: &mut Tern, id: u64, text: String) {
	let Tern { ui, stage, .. } = app;
	let Some(view) = stage.registered_mut::<crate::view::profiler::ProfilerView>(id) else {
		return;
	};
	if view.query == text {
		return;
	}
	view.query = text;
	super::arrange(ui, view);
	super::light(view);
	resync(app, id);
}

/// Clears block `id`'s search.
fn clear_search(app: &mut Tern, id: u64) {
	if let Some(view) = app.stage.registered::<ProfilerView>(id) {
		view.bindings(&app.ui).field.set_value(&mut app.ui, "");
	}
	set_query(app, id, String::new());
}

/// Synchronous `KeyDown` filter in the search field.
pub fn search_key_doc(doc: &mut Document, id: u64, root: NodeId, ev: &mut Event) {
	let Some(key) = ev.key else {
		return;
	};
	let Some(state) = doc.component_state::<ProfilerPane>(root) else {
		return;
	};
	let bindings = state.bindings();
	let canvas = bindings.canvas;
	match key {
		Key::Down | Key::Enter => {
			ev.prevent();
			ev.stop();
			let list = bindings.table.scroller;
			let show_list = state.props.side_open && state.props.side_len != 0 && doc.visible(list);
			doc.focus(if show_list { list } else { canvas });
		},
		Key::Escape => {
			ev.prevent();
			ev.stop();
			if doc.input_value(bindings.field.input).is_empty() {
				doc.focus(canvas);
			} else {
				crate::view::defer(doc, move |app| clear_search(app, id));
			}
		},
		_ => {},
	}
}

/// Shows or hides block `id`'s idle samples.
pub fn toggle_idle(app: &mut Tern, id: u64) {
	let show = app
		.session
		.pane(id)
		.and_then(Pane::profile)
		.is_some_and(|b| b.show_idle);
	app.session.set_profile_show_idle(id, !show);
	app.render();
}

/// Opens or closes block `id`'s functions sheet.
pub fn toggle_side(app: &mut Tern, id: u64) {
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::profiler::ProfilerView>(id)
	{
		view.side_open = !view.side_open;
	}
	resync(app, id);
}

/// Shows thread `thread` alone in block `id` (none: every thread).
pub fn set_thread(app: &mut Tern, id: u64, thread: Option<u32>) {
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::profiler::ProfilerView>(id)
	{
		view.thread = thread;
	}
	app.render();
}

/// The thread picker's menu under the button `ev` pressed: every thread
/// with a share of the samples shown, the busiest first.
pub fn thread_menu(app: &mut Tern, id: u64, anchor: NodeId) {
	let Some(view) = ready(app, id) else {
		return;
	};
	let (Some(profile), Some(shape)) = (view.profile.clone(), view.shape) else {
		return;
	};
	let current = view.thread;
	let mut samples = vec![0u64; profile.threads.len()];
	for stack in &profile.stacks {
		let idle = profile
			.calls(stack)
			.last()
			.is_some_and(|&f| profile.frames[f as usize].idle);
		if !(shape.hide_idle && idle) {
			samples[stack.thread as usize] += stack.weight;
		}
	}
	let whole: u64 = samples.iter().sum();
	let mut order: Vec<usize> = (0..samples.len()).filter(|&t| samples[t] > 0).collect();
	order.sort_by_key(|&t| (std::cmp::Reverse(samples[t]), t));
	let mut items = vec![
		MenuItem::new(tr!("widgets.profiler_input.all_threads"))
			.radio(current.is_none())
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| set_thread(app, id, None));
			}),
		MenuItem::separator(),
	];
	for t in order.into_iter().take(40) {
		let thread = u32::try_from(t).unwrap_or(u32::MAX);
		items.push(
			MenuItem::new(profile.threads[t].clone())
				.radio(current == Some(thread))
				.sub(functions::share(samples[t], whole))
				.on_click(move |doc: &mut Document| {
					crate::view::defer(doc, move |app| set_thread(app, id, Some(thread)));
				}),
		);
	}
	menus::toggle_below(app, anchor, items);
}
