use std::{
	cell::{Cell, RefCell},
	collections::HashSet,
	rc::Rc,
};

use stencil_icons::IconHandle;
use stencil_kit::{Axis, MultiSplit};
use stencil_ui::{Document, DropOp, EventKind, NodeId, PointerButton, Tag, gfx::Vec2, ui};

use super::{
	Bound as Node, MAX_NODES, Tree, UiEvent, UiOp, cap, drag, draw,
	events::{KeyOf, Pending},
	follow::Follow,
	layer,
	rows::{self, Window},
	slider, swipe,
};

/// The authored key of an instance node (leased native leaves carry none).
pub(super) fn authored(doc: &Document, node: NodeId) -> Option<String> {
	doc.state::<KeyOf>(node).map(|k| k.0.to_string())
}

/// Instance-wide primitive state shared with native handlers.
pub(super) struct Shared {
	zones:   drag::Zones,
	icons:   cap::Icons,
	feel:    swipe::Feel,
	/// Containers following their end, pinned again after each patch.
	follows: Vec<Rc<Follow>>,
}
impl Shared {
	pub(super) fn new(icons: Option<cap::Icons>, feel: swipe::Feel) -> Self {
		Self {
			zones: Rc::default(),
			icons: icons.unwrap_or(cap::stencil_icons),
			feel,
			follows: Vec::new(),
		}
	}

	#[cfg(native)]
	pub(super) fn reset(&mut self) {
		self.zones.borrow_mut().clear();
		self.follows.clear();
	}
}

#[derive(Default)]
pub(super) struct Bound {
	/// A row node owned by its list, never removed or moved by the script.
	pub(super) row: bool,
	rows:           Option<Rc<RefCell<rows::Live>>>,
	drag:           Option<drag::Source>,
	swipe:          Option<swipe::Swipe>,
	/// The split's model, slots, axis and the basis points last applied (the
	/// ones a drag released at, too).
	split:          Option<(Rc<RefCell<MultiSplit>>, [NodeId; 3], bool, Rc<Cell<u16>>)>,
	source:         Option<(String, String)>,
	canvas:         Option<Rc<RefCell<draw::Drawn>>>,
	icon:           Option<IconHandle>,
	follow:         Option<Rc<Follow>>,
	slider:         Option<slider::Live>,
}
impl Bound {
	fn leaf(&self) -> Option<&'static str> {
		if self.canvas.is_some() {
			Some("canvas")
		} else if self.icon.is_some() {
			Some("icon")
		} else if self.rows.is_some() {
			Some("rows")
		} else if self.slider.is_some() {
			Some("slider")
		} else {
			None
		}
	}
}

impl Tree {
	/// Free nodes held by lists whose containers left the document, then
	/// forget every key whose node is gone.
	pub(super) fn reap(&mut self, doc: &mut Document) {
		loop {
			let dead: Vec<_> = self
				.nodes
				.values()
				.filter(|b| !doc.contains(b.node))
				.filter_map(|b| b.primitives.rows.clone())
				.collect();
			self.nodes.retain(|_, b| doc.contains(b.node));
			if dead.is_empty() {
				break;
			}
			for live in dead {
				self.release_list(doc, &mut live.borrow_mut());
			}
		}
		self.budget.retain(|k| self.nodes.contains_key(k));
	}

	/// Free the off-document rows of every list in `node`'s subtree before the
	/// subtree is retired; lists nested in those rows follow in [`Self::reap`].
	pub(super) fn release_under(&self, doc: &mut Document, node: NodeId) {
		let lists: Vec<_> = self
			.nodes
			.values()
			.filter(|b| {
				b.primitives.rows.is_some() && doc.inclusive_ancestors(b.node).any(|a| a == node)
			})
			.filter_map(|b| b.primitives.rows.clone())
			.collect();
		for live in lists {
			self.release_list(doc, &mut live.borrow_mut());
		}
	}

	/// Free every list's off-document rows (the instance is going away).
	pub(super) fn release_rows(&self, doc: &mut Document) {
		for b in self.nodes.values() {
			if let Some(live) = &b.primitives.rows {
				live.borrow_mut().release(doc);
			}
		}
	}

	/// Repaint every canvas: an image grant came or went.
	pub(super) fn repaint_canvases(&self, doc: &mut Document) {
		for b in self.nodes.values() {
			if b.primitives.canvas.is_some() && doc.contains(b.node) {
				doc.update_painted(b.node, |_: &mut draw::Canvas| ());
			}
		}
	}

	/// Keep following containers at their end once the patch lays out.
	pub(super) fn repin(&mut self, doc: &mut Document) {
		self.kit.follows.retain(|f| f.live(doc));
		for f in &self.kit.follows {
			f.queue(doc);
		}
	}

	/// Stop every follow a complete image does not restate.
	pub(super) fn clear_follows(&self, doc: &mut Document) {
		for f in &self.kit.follows {
			f.set(doc, false);
		}
	}

	fn opaque(&self, doc: &Document, n: NodeId) -> Result<(), String> {
		if doc
			.children(n)
			.iter()
			.any(|c| self.nodes.values().any(|b| b.node == *c))
		{
			return Err("opaque leaf cannot replace keyed children".into());
		}
		Ok(())
	}

	fn leaf_kind(&self, key: &str, kind: &str) -> Result<(), String> {
		match self.nodes[key].primitives.leaf() {
			Some(old) if old != kind => Err("native leaf kind changed without remount".into()),
			_ if kind != "native"
				&& self.nodes[key]
					.primitives
					.source
					.as_ref()
					.is_some_and(|(k, _)| k == "native") =>
			{
				Err("native leaf kind changed without remount".into())
			},
			_ => Ok(()),
		}
	}

	fn rows(&mut self, doc: &mut Document, key: &str, w: &Window) -> Result<(), String> {
		w.validate(key)?;
		let n = self
			.node(key)
			.ok_or_else(|| format!("unknown UI key: {key}"))?;
		let first = self.nodes[key].primitives.rows.is_none();
		if first {
			self.leaf_kind(key, "rows")?;
			if self.nodes[key].primitives.source.is_some() || super::holds_elements(doc, n) {
				return Err("a virtual list starts empty".into());
			}
		}
		let live = self
			.nodes
			.get_mut(key)
			.unwrap()
			.primitives
			.rows
			.get_or_insert_default()
			.clone();
		let anchor = if first {
			None
		} else {
			rows::anchor(doc, n, &live.borrow())
		};
		{
			let mut l = live.borrow_mut();
			if !first && (l.window.columns == 0) != (w.columns == 0) {
				return Err("virtual list kind changed without remount".into());
			}
			if !first && l.window == *w {
				return Ok(());
			}
			let keep: HashSet<u64> = w.keys.iter().map(|k| k.0).collect();
			let gone: Vec<u64> = l
				.nodes
				.keys()
				.filter(|k| !keep.contains(k))
				.copied()
				.collect();
			let added = w
				.keys
				.iter()
				.filter(|k| !l.nodes.contains_key(&k.0))
				.count();
			if self.nodes.len() + added > MAX_NODES + gone.len() {
				return Err("UI node budget exceeded".into());
			}
			for k in gone {
				let node = l.nodes.remove(&k).unwrap();
				self.remove_authored(doc, node);
			}
			let grid = w.columns != 0;
			for &(k, _) in &w.keys {
				if l.nodes.contains_key(&k) {
					continue;
				}
				let name = Window::node_key(key, k);
				let node = doc.create(Tag::Div);
				doc.add_class(node, if grid { "plugin-cell" } else { "plugin-row" });
				doc.set_state(node, KeyOf(Rc::from(name.as_str())));
				let mut bound = Node::new(node);
				bound.primitives.row = true;
				self.nodes.insert(name, bound);
				l.nodes.insert(k, node);
			}
			l.window = w.clone();
		}
		self.reap(doc);
		rows::model(doc, n, w);
		if first {
			rows::install(doc, n, key, &live, self.events.clone(), self.listener.clone());
		}
		live.borrow_mut().bind(doc, n, false);
		if let Some(a) = anchor {
			let window = live.borrow().window.clone();
			rows::restore(doc, n, &window, a);
		}
		Ok(())
	}
}

/// Install a canvas painter on `n`: clicks on a named region send `hit`,
/// the region under the pointer sends `hover` as it changes (`""` once the
/// pointer is over none or leaves; coalesced with the instance's moves) and
/// shows as `data-hit` for CSS cursors, and pointer and wheel events bound on
/// the node carry it as their value ([`draw::Hits`]).
fn canvas(
	doc: &mut Document,
	n: NodeId,
	key: &str,
	events: super::Events,
	listen: Option<super::Listener>,
	moves: Rc<super::events::Moves>,
	drawing: draw::Drawn,
) -> Rc<RefCell<draw::Drawn>> {
	let drawn = Rc::new(RefCell::new(drawing));
	doc.set_painted(n, draw::Canvas(drawn.clone()));
	doc.set_state(n, draw::Hits(drawn.clone()));
	let key: Rc<str> = Rc::from(key);
	let hits = drawn.clone();
	let (k, ev_sink, ev_listen, ev_moves) =
		(key.clone(), events.clone(), listen.clone(), moves.clone());
	doc.on_event(n, EventKind::Click, move |doc, ev| {
		let Some(at) = doc.to_local(n, ev.x, ev.y) else {
			return;
		};
		let hit = hits.borrow().hit(at).map(str::to_owned);
		if let Some(id) = hit {
			ev_moves.flush(doc);
			super::emit(doc, &ev_sink, &ev_listen, &UiEvent::named(&k, "hit", &id));
		}
	});
	// Where the pointer is now (for `data-hit`) and what the script last
	// heard: a hover is held for the frame and delivered only if it still
	// differs then.
	let shown: Rc<RefCell<String>> = Rc::default();
	let heard: Rc<RefCell<String>> = Rc::default();
	let always = Rc::new(Cell::new(true));
	for kind in [EventKind::PointerMove, EventKind::PointerLeave] {
		let (hits, shown, heard, always) =
			(drawn.clone(), shown.clone(), heard.clone(), always.clone());
		let (key, events, listen, moves) =
			(key.clone(), events.clone(), listen.clone(), moves.clone());
		doc.on_event(n, kind, move |doc, ev| {
			let id = match kind {
				EventKind::PointerMove => doc
					.to_local(n, ev.x, ev.y)
					.and_then(|at| hits.borrow().hit(at).map(str::to_owned))
					.unwrap_or_default(),
				_ => String::new(),
			};
			if *shown.borrow() == id {
				return;
			}
			if id.is_empty() {
				doc.remove_attr(n, "data-hit");
			} else {
				doc.set_attr(n, "data-hit", id.clone());
			}
			let mut out = UiEvent::named(&key, "hover", &id);
			out.pointer = super::PointerInfo::of(ev);
			*shown.borrow_mut() = id;
			moves.push(doc, Pending {
				node: n,
				out,
				active: always.clone(),
				events: events.clone(),
				listener: listen.clone(),
				heard: Some(heard.clone()),
			});
		});
	}
	drawn
}

impl Tree {
	pub(super) fn primitive(&mut self, doc: &mut Document, op: &UiOp) -> Result<bool, String> {
		let key = op.key();
		let node = |key: &str| {
			self
				.node(key)
				.ok_or_else(|| format!("unknown UI key: {key}"))
		};
		match op {
			UiOp::Layer(_, spec) => {
				let n = node(key)?;
				let focus = (!spec.focus.is_empty())
					.then(|| node(&spec.focus))
					.transpose()?;
				layer::layer(doc, n, spec, focus)?;
			},
			UiOp::Anchor(_, spec) => {
				let n = node(key)?;
				let a = node(&spec.target)?;
				if a == n {
					return Err("a layer cannot anchor to itself".into());
				}
				layer::anchor(doc, n, a, spec)?;
			},
			UiOp::Bind(_, name) if name == "drop" => {
				let n = node(key)?;
				let b = self.nodes.get_mut(key).unwrap();
				if let Some(active) = b.events.get("drop") {
					active.set(true);
					return Ok(true);
				}
				let active = Rc::new(Cell::new(true));
				b.events.insert("drop".into(), active.clone());
				self
					.kit
					.zones
					.borrow_mut()
					.push((key.to_owned(), n, active.clone()));
				let live = active.clone();
				doc.on_event(n, EventKind::DragOver, move |_, e| {
					if live.get() && e.kinds.text {
						let op = if e.allowed.contains(DropOp::Move) {
							DropOp::Move
						} else {
							DropOp::Copy
						};
						e.set_drop_operation(Some(op));
					}
				});
				let (events, listen, key) =
					(self.events.clone(), self.listener.clone(), key.to_owned());
				doc.on_event(n, EventKind::Drop, move |doc, e| {
					if !active.get() {
						return;
					}
					let text = e
						.data
						.as_ref()
						.and_then(|d| d.text.clone())
						.unwrap_or_default();
					let value = drag::external_value(doc, n, Vec2::new(e.x, e.y), &text);
					super::emit(doc, &events, &listen, &UiEvent::named(&key, "drop", &value));
				});
			},
			UiOp::Rows(_, w) => self.rows(doc, key, w)?,
			UiOp::Reveal(_, index, block) => {
				let n = node(key)?;
				let live = self.nodes[key]
					.primitives
					.rows
					.clone()
					.ok_or("reveal needs a virtual list")?;
				let window = live.borrow().window.clone();
				rows::reveal(doc, n, &window, *index, block)?;
			},
			UiOp::Drag(_, spec) => {
				if spec.payload.len() > 4096 {
					return Err("drag payload too large".into());
				}
				let n = node(key)?;
				let (zones, events, listen) =
					(self.kit.zones.clone(), self.events.clone(), self.listener.clone());
				let b = &mut self.nodes.get_mut(key).unwrap().primitives;
				match &b.drag {
					Some(source) => source.update(doc, n, spec),
					None => {
						b.drag = Some(drag::Source::install(doc, n, spec.clone(), zones, events, listen));
					},
				}
			},
			UiOp::Swipe(_, spec) => {
				if spec.actions.iter().any(|a| a.len() > 128) {
					return Err("swipe action too long".into());
				}
				let n = node(key)?;
				let (events, listen, feel) =
					(self.events.clone(), self.listener.clone(), self.kit.feel.clone());
				let b = &mut self.nodes.get_mut(key).unwrap().primitives;
				b.swipe
					.get_or_insert_with(|| {
						swipe::Swipe::install(doc, n, key.to_owned(), events, listen, feel)
					})
					.update(doc, n, spec);
			},
			UiOp::Split(_, left, grip, right, bp, column) => {
				if *bp > 10_000 {
					return Err("split fraction out of range".into());
				}
				let n = node(key)?;
				let nodes = [node(left)?, node(grip)?, node(right)?];
				let [a, g, b] = nodes;
				if a == g || a == b || b == g || nodes.iter().any(|n2| doc.parent(*n2) != Some(n)) {
					return Err("split slots must be distinct direct children".into());
				}
				let column = *column;
				let tip = |_: &mut Document, _: usize, _: u32, _: u32| ();
				let (events, listen) = (self.events.clone(), self.listener.clone());
				let slot = &mut self.nodes.get_mut(key).unwrap().primitives.split;
				if let Some((_, old, axis, _)) = slot
					&& (*old != nodes || *axis != column)
				{
					return Err("split topology changed without remount".into());
				}
				let (model, _, _, last) = slot.get_or_insert_with(|| {
					doc.add_class(n, "sv");
					doc.toggle_class(n, "col", column);
					for p in [a, b] {
						doc.add_class(p, "sv-pane");
					}
					doc.add_class(g, "sv-grip");
					doc.set_attr(g, "role", "separator");
					doc.set_attr(g, "aria-orientation", if column { "horizontal" } else { "vertical" });
					let mut model = MultiSplit::default();
					model.set_axis(if column { Axis::Column } else { Axis::Row });
					model.set_slots(vec![a, b], vec![g]);
					let model = Rc::new(RefCell::new(model));
					let last = Rc::new(Cell::new(u16::MAX));
					let press = model.clone();
					doc.on_event(g, EventKind::PointerDown, move |doc, e| {
						if e.button == PointerButton::Primary
							&& press.borrow_mut().press(
								doc,
								n,
								0,
								vec![0., 0.],
								if column { e.y } else { e.x },
								"dragging",
							) {
							e.prevent();
							e.stop();
						}
					});
					let drag = model.clone();
					doc.on_event(g, EventKind::PointerMove, move |doc, e| {
						if drag
							.borrow_mut()
							.move_to(doc, if column { e.y } else { e.x }, tip)
						{
							e.stop();
						}
					});
					for kind in
						[EventKind::PointerUp, EventKind::PointerCancel, EventKind::LostPointerCapture]
					{
						let model = model.clone();
						let events = events.clone();
						let listen = listen.clone();
						let key = key.to_owned();
						let last = last.clone();
						doc.on_event(g, kind, move |doc, _| {
							let values = model.borrow_mut().release(doc, n, "dragging");
							if let Some(values) = values {
								// The drag's basis is the one applied now: restating
								// the basis it started from moves it back.
								last.set((values[0] * 10_000.).round().clamp(0., 10_000.) as u16);
								let value = values[0].to_string();
								super::emit(doc, &events, &listen, &UiEvent::named(&key, "resize", &value));
							}
						});
					}
					(model, nodes, column, last)
				});
				if last.get() != *bp {
					last.set(*bp);
					let f = f32::from(*bp) / 10_000.;
					model
						.borrow_mut()
						.sync(doc, vec![f, 1. - f], vec![f, 1. - f], tip);
				}
			},
			UiOp::Canvas(_, list) => {
				let n = node(key)?;
				self.leaf_kind(key, "canvas")?;
				let b = &self.nodes[key].primitives;
				if let Some(drawn) = &b.canvas {
					if drawn.borrow_mut().set(list, &self.grants.images)? {
						doc.update_painted(n, |_: &mut draw::Canvas| ());
					}
				} else {
					if b.source.is_some() {
						return Err("native leaf kind changed without remount".into());
					}
					self.opaque(doc, n)?;
					let mut drawing = draw::Drawn::default();
					drawing.set(list, &self.grants.images)?;
					let drawn = canvas(
						doc,
						n,
						key,
						self.events.clone(),
						self.listener.clone(),
						self.moves.clone(),
						drawing,
					);
					self.nodes.get_mut(key).unwrap().primitives.canvas = Some(drawn);
				}
			},
			UiOp::Follow(_, on) => {
				let n = node(key)?;
				let (events, listen) = (self.events.clone(), self.listener.clone());
				let b = &mut self.nodes.get_mut(key).unwrap().primitives;
				if let Some(f) = &b.follow {
					f.set(doc, *on);
				} else if *on {
					let f = Follow::bind(doc, n, key, &events, &listen);
					b.follow = Some(f.clone());
					self.kit.follows.push(f);
				}
			},
			UiOp::Slider(_, spec) => {
				spec.validate()?;
				let n = node(key)?;
				self.leaf_kind(key, "slider")?;
				if self.nodes[key].primitives.slider.is_none() {
					if self.nodes[key].primitives.source.is_some() {
						return Err("native leaf kind changed without remount".into());
					}
					self.opaque(doc, n)?;
				}
				let (events, listen) = (self.events.clone(), self.listener.clone());
				let b = &mut self.nodes.get_mut(key).unwrap().primitives;
				if let Some(live) = &mut b.slider {
					live.update(doc, n, spec);
				} else {
					b.slider = Some(slider::Live::mount(doc, n, key, spec, events, listen));
				}
			},
			UiOp::IntoView(_, block) => {
				let n = node(key)?;
				let block = rows::block(block)?;
				doc.scroll_into_view_within(n, self.root, block);
			},
			UiOp::Icon(_, name) => {
				let n = node(key)?;
				let icon = (self.kit.icons)(name).ok_or_else(|| format!("unknown icon: {name}"))?;
				self.leaf_kind(key, "icon")?;
				if self.nodes[key].primitives.icon.is_none() {
					if self.nodes[key].primitives.source.is_some() {
						return Err("native leaf kind changed without remount".into());
					}
					self.opaque(doc, n)?;
				}
				let b = &mut self.nodes.get_mut(key).unwrap().primitives;
				match b.icon {
					Some(handle) => {
						if handle.current(doc) != Some(icon) {
							handle.show(doc, icon);
						}
					},
					None => b.icon = Some(IconHandle::mount(icon, doc, n)),
				}
			},
			UiOp::Embed(_, kind, token) if kind == "native" => {
				self.leaf_kind(key, "native")?;
				if self
					.nodes
					.get(key)
					.and_then(|b| b.primitives.source.as_ref())
					.is_some_and(|(k, _)| k != "native")
				{
					return Err("native leaf kind changed without remount".into());
				}
				self.lease(doc, key, token)?;
				let b = &mut self.nodes.get_mut(key).unwrap().primitives;
				if b.source.as_ref().is_none_or(|(_, old)| old != token) {
					b.source = Some((kind.clone(), token.clone()));
				}
			},
			UiOp::Svg(_, source) | UiOp::Embed(_, _, source) => {
				let n = node(key)?;
				let kind = match op {
					UiOp::Svg(..) => "svg",
					UiOp::Embed(_, kind, _) => kind.as_str(),
					_ => unreachable!(),
				};
				self.leaf_kind(key, kind)?;
				if self.nodes[key]
					.primitives
					.source
					.as_ref()
					.is_some_and(|(k, s)| k == kind && s == source)
				{
					return Ok(true);
				}
				if source.len() > super::LEAF_SOURCE_LIMIT {
					return Err("native leaf exceeds source limit".into());
				}
				self.opaque(doc, n)?;
				let b = &mut self.nodes.get_mut(key).unwrap().primitives;
				if b
					.source
					.as_ref()
					.is_some_and(|(previous, _)| previous != kind)
				{
					return Err("native leaf kind changed without remount".into());
				}
				// A text op can precede the first native leaf. It is not part
				// of the subview slot, so retire it only after a successful mount.
				let text = doc
					.children(n)
					.iter()
					.copied()
					.find(|&c| doc.node(c).is_text());
				let child = match kind {
					"svg" => {
						let source = stencil_xml::Document::parse(source).map_err(|e| e.to_string())?;
						let scope = format!("plugin-{:?}-{:?}", self.root, n);
						let (root, _) = stencil_ui::svg_mount::mount(doc, n, None, &source, Some(&scope))
							.map_err(|e| format!("invalid live SVG: {e:?}"))?;
						Some(root)
					},
					"vector" => {
						// The painter replaces the display list on the host itself.
						stencil_diagram_view::figure::attach_source(doc, n, source)?;
						None
					},
					"diagram" => {
						let view = stencil_diagram_view::DiagramView::default().source(source);
						if b.source.is_some() {
							doc.patch_component::<stencil_diagram_view::DiagramView>(n, view);
						} else {
							view.attach(doc, n);
						}
						None
					},
					"math" => {
						// Rejected formulas append a readable code element instead of
						// SVG.
						let math = stencil_markdown_view::mount_formula(
							doc,
							n,
							source,
							stencil_tex::Style::Display,
						);
						Some(math.map_or_else(
							|| {
								doc.children(n)
									.iter()
									.rev()
									.copied()
									.find(|&c| doc.node(c).tag() == Some(Tag::Code))
									.expect("a rejected formula appends its source")
							},
							|(svg, _)| svg,
						))
					},
					_ => return Err(format!("unsupported native embed: {kind}")),
				};
				if let Some(text) = text {
					doc.remove(text);
				}
				if let Some(child) = child {
					ui!(patch doc, n => <div>{|_, _| child}</div>);
				}
				b.source = Some((kind.into(), source.clone()));
			},
			_ => return Ok(false),
		}
		Ok(true)
	}
}
