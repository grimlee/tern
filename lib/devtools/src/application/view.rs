//! The Application panel.
//!
//! A sidebar of sections (App state, Menus, System,
//! Web views) beside the chosen one; JSON sections show in a [`JsonTree`].
//! The toolbar refreshes now (⌘R) and turns auto refresh on and off.

use stencil_i18n::tr;
use stencil_icons::Icon;
use stencil_kit::{
	Empty, EmptySize, JsonAction, JsonTree, Tab as KitTab, Tabs, TabsAction, TabsHandle,
};
use stencil_ui::{Document, EventKind, Key, NodeId, Tag, ui};

use super::{Request, WebView};
use crate::{
	link::{Highlight, Request as Top, Tab},
	view::{FrontState, Hosts, with_front},
};

/// The sidebar's sections.
const SECTIONS: [(&str, &str); 4] = [
	("application.app_state", "application.app_state_hint"),
	("application.menus", "application.menus_hint"),
	("application.system", "application.system_hint"),
	("application.web_views", "application.web_views_hint"),
];

/// The mounted Application panel.
pub struct Panel {
	/// Its root element.
	pub root: NodeId,
	/// One nav row per section.
	nav:      TabsHandle,
	/// One body per section.
	bodies:   Vec<NodeId>,
	/// The section shown.
	at:       usize,
	/// The section title in the toolbar.
	title:    NodeId,
	/// The auto refresh toggle.
	auto:     NodeId,
	/// App state, menus, system.
	trees:    [JsonTree; 3],
	/// The web views list.
	webviews: NodeId,
	/// The web views shown.
	shown:    Vec<WebView>,
	/// The model version rendered.
	seen:     u64,
}

impl Panel {
	/// Mounts the panel into its host.
	pub fn mount(ui: &mut Document, hosts: &Hosts) -> Self {
		let host = hosts.panel(Tab::Application);
		let (mut side, mut title, mut auto, mut body) = Default::default();
		let root = ui!(retain ui, host =>
			<div class="dt-app">
				<div ref={&mut side}/>
				<div class="dt-app-main">
					<div class="dt-toolbar">
						<span ref={&mut title} class="dt-app-title"/>
						<span class="dt-fill"/>
						<button ref={&mut auto} class="dt-tool sm on" aria-pressed="true"
							title={tr!("application.auto_refresh_title")} aria-label={tr!("application.auto_refresh")}
							on:click={|doc, _| with_front(doc, |_, dt| {
								let on = !dt.model().application.auto;
								dt.send(Top::Application(Request::Auto(on)));
							})}><i:repeat/></button>
						<button class="dt-tool sm" title={tr!("application.refresh_shortcut", shortcut = stencil_kit::primary_chord("R"))} aria-label={tr!("application.refresh")}
							on:click={|doc, _| with_front(doc, |_, dt| dt.send(Top::Application(Request::Refresh)))}>
							<i:refresh/></button>
					</div>
					<div ref={&mut body} class="dt-app-body"/>
				</div>
			</div>
		);
		let tabs = SECTIONS
			.iter()
			.enumerate()
			.map(|(i, (label, _))| KitTab::new(i.to_string(), tr!(*label)))
			.collect();
		let nav_root = ui.mount_component::<Tabs<()>>(
			root,
			Tabs::<()>::default()
				.tabs(tabs)
				.selected("0")
				.label(tr!("application.sections"))
				.class("dt-app-nav")
				.tab_class("dt-app-row")
				.vertical(true),
		);
		ui.on_action::<TabsAction>(nav_root, |doc, action| {
			if let TabsAction::Select(value) = action
				&& let Ok(at) = value.parse::<usize>()
			{
				with_front(doc, |doc, dt| show(doc, dt, at));
			}
			true
		});
		let nav = TabsHandle {
			root:   nav_root,
			tabs:   ui.children(nav_root).to_vec(),
			labels: Vec::new(),
		};
		ui.insert_before(root, nav.root, Some(side));
		ui.remove(side);
		for (row, (_, hint)) in nav.tabs.iter().zip(SECTIONS) {
			ui.set_attr(*row, "title", tr!(hint));
		}
		let mut bodies = Vec::new();
		for (label, _) in SECTIONS {
			let body_el = ui.create(Tag::Div);
			ui.add_class(body_el, "dt-app-sec");
			ui.set_attr(body_el, "role", "tabpanel");
			ui.set_attr(body_el, "aria-label", tr!(label));
			ui.append(body, body_el);
			bodies.push(body_el);
		}
		let trees = [
			JsonTree::mount(ui, bodies[0], &tr!("application.app_state")),
			JsonTree::mount(ui, bodies[1], &tr!("application.menus")),
			JsonTree::mount(ui, bodies[2], &tr!("application.system")),
		];
		let webviews = ui.create(Tag::Div);
		ui.add_class(webviews, "dt-app-web");
		ui.set_attr(webviews, "role", "list");
		ui.append(bodies[3], webviews);
		ui.on(body, EventKind::Click, |doc, ev| {
			let target = ev.target;
			with_front(doc, |doc, dt| click(doc, dt, target));
		});
		ui.on(body, EventKind::PointerMove, |doc, ev| {
			let target = ev.target;
			with_front(doc, |doc, dt| {
				let node = web_link(doc, dt, target).map(Highlight::Node);
				dt.send(Top::Highlight(node));
			});
		});
		ui.on(body, EventKind::PointerLeave, |doc, _| {
			with_front(doc, |_, dt| dt.send(Top::Highlight(None)));
		});
		ui.on(root, EventKind::KeyDown, |doc, ev| {
			// ⌘, or a PC's Ctrl: hosts report both as `primary`.
			let cmd = ev.mods.primary;
			let key = ev.key;
			let target = ev.target;
			let mut handled = false;
			with_front(doc, |doc, dt| {
				handled = match key {
					Some(Key::Char(c)) if cmd && c.eq_ignore_ascii_case(&'r') => {
						dt.send(Top::Application(Request::Refresh));
						true
					},
					Some(Key::Up) if doc.closest(target, ".dt-app-nav").is_some() => {
						let at = dt.panels.application.at;
						show(doc, dt, at.saturating_sub(1));
						true
					},
					Some(Key::Down) if doc.closest(target, ".dt-app-nav").is_some() => {
						let at = dt.panels.application.at;
						show(doc, dt, (at + 1).min(SECTIONS.len() - 1));
						true
					},
					_ => false,
				};
			});
			if handled {
				ev.prevent();
				ev.stop();
			}
		});
		let mut panel = Self {
			root,
			nav,
			bodies,
			at: usize::MAX,
			title,
			auto,
			trees,
			webviews,
			shown: Vec::new(),
			seen: u64::MAX,
		};
		panel.select(ui, 0);
		panel
	}

	/// Shows section `at`.
	fn select(&mut self, ui: &mut Document, at: usize) {
		if self.at == at {
			return;
		}
		self.at = at;
		self.nav.set_selected(ui, at);
		for (i, body) in self.bodies.iter().enumerate() {
			ui.toggle_class(*body, "on", i == at);
		}
		ui.set_text(self.title, &tr!(SECTIONS[at].0));
	}

	/// Renders what the agent published.
	pub(crate) fn render(ui: &mut Document, dt: &mut FrontState) {
		if dt.view().tab != Tab::Application {
			return;
		}
		let version = dt.model().application.version;
		if dt.panels.application.seen == version {
			return;
		}
		dt.panels.application.seen = version;
		let (state, menus, system, webviews, auto) = {
			let m = dt.model();
			let a = &m.application;
			(a.state.clone(), a.menus.clone(), a.system.clone(), a.webviews.clone(), a.auto)
		};
		let p = &mut dt.panels.application;
		ui.toggle_class(p.auto, "on", auto);
		ui.set_attr(p.auto, "aria-pressed", if auto { "true" } else { "false" });
		for (tree, value) in p.trees.iter_mut().zip([&state, &menus, &system]) {
			tree.set(ui, value);
		}
		if p.shown != webviews {
			render_webviews(ui, p.webviews, &webviews);
			p.shown = webviews;
		}
	}
}

/// Shows section `at` and focuses its nav row.
fn show(ui: &mut Document, dt: &mut FrontState, at: usize) {
	let p = &mut dt.panels.application;
	p.select(ui, at);
	ui.focus(p.nav.tabs[at]);
}

/// A click in the section bodies: JSON trees and web view links.
fn click(ui: &mut Document, dt: &mut FrontState, target: NodeId) {
	if let Some(node) = web_link(ui, dt, target) {
		dt.reveal_node(ui, node);
		return;
	}
	let p = &mut dt.panels.application;
	let Some(tree) = p
		.trees
		.iter_mut()
		.find(|t| ui.inclusive_ancestors(target).any(|a| a == t.root))
	else {
		return;
	};
	match tree.click(ui, target) {
		Some(JsonAction::Copy(text)) => dt.copy(ui, text),
		Some(JsonAction::Render | JsonAction::Expand(_)) => tree.render(ui),
		None => {},
	}
}

/// The web view element a link under `target` points at.
fn web_link(ui: &Document, dt: &FrontState, target: NodeId) -> Option<NodeId> {
	let link = ui.closest(target, "[data-wv]")?;
	let at: usize = ui
		.attr(link, "data-wv")
		.and_then(|v| v.text())?
		.parse()
		.ok()?;
	dt.panels.application.shown.get(at).map(|w| w.node)
}

/// Patches the web views list by inspected element.
fn render_webviews(ui: &mut Document, list: NodeId, webviews: &[WebView]) {
	if webviews.is_empty() {
		ui.reconcile_children(
			list,
			[(list, None::<NodeId>, ())],
			|doc, parent, _, _| {
				Empty::default()
					.body(tr!("application.no_web_views"))
					.size(EmptySize::Inline)
					.skin(stencil_kit::EmptySkin { root: "dt-empty", ..Default::default() })
					.mount(doc, parent)
					.root
			},
			|_, _, _, _| {},
		);
		return;
	}
	let rows = webviews
		.iter()
		.enumerate()
		.map(|(i, w)| (list, Some(w.node), (i, w)));
	ui.reconcile_children(
		list,
		rows,
		|doc, parent, _, &(i, w)| {
			let row = doc.create(Tag::Div);
			doc.append(parent, row);
			patch_webview(doc, row, i, w);
			row
		},
		|doc, row, _, &(i, w)| patch_webview(doc, row, i, w),
	);
}

fn patch_webview(doc: &mut Document, row: NodeId, i: usize, w: &WebView) {
	let flags = [(w.hidden, "application.hidden"), (w.focused, "application.focused")]
		.into_iter()
		.filter_map(|(on, flag)| on.then_some(flag));
	let title = if w.title.is_empty() {
		tr!("application.untitled_page")
	} else {
		std::borrow::Cow::Borrowed(w.title.as_str())
	};
	let url = if w.url.is_empty() {
		tr!("application.nothing_loaded")
	} else {
		std::borrow::Cow::Borrowed(w.url.as_str())
	};
	ui!(patch doc, row =>
		<div class="dt-app-wv" role="listitem">
			<div class="dt-app-wv-head">
				<span class="dt-app-wv-title">{title}</span>
				for flag in flags, key = flag {
					<span class="dt-chip">{tr!(flag)}</span>
				}
			</div>
			<div class="dt-app-wv-url dt-code">{url}</div>
			<div class="dt-app-wv-meta dt-code">
				<button class="dt-link dt-tag" data-wv={i.to_string()}>{w.label.as_str()}</button>
			</div>
		</div>
	);
}
