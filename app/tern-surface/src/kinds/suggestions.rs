//! Suggested prompts (`docs/src/elements/work.md`): `suggestions`.
//!
//! A set of things the user could ask next, each sent with one click. Three
//! looks by `variant`: `chips` (default; wrapping pills with a sparkle or the
//! item's icon), `rows` (full-width rows led by a `›` or the item's icon,
//! with a number keycap 1–9, or the item's own `keys`, at the right) and
//! `cards` (a two-column grid of
//! small cards, the text over a muted `detail`). A click sends `activate`
//! with the item id; the program sends the text. Items arrive staggered and
//! lift under the pointer.
//!
//! DOM: `div.sf-suggestions(role=list)[data-variant] >
//! div.sf-sug(role=listitem; data-item, --i) > span.sf-sug-ic (svg) +
//! span.sf-sug-body > (span.sf-sug-text + span.sf-sug-detail?) +
//! span.sf-sug-keys.kbds? (rows)`.

use serde_json::{Value, json};
use stencil_term::Node;
use stencil_ui::{Document, Event, EventKind, NodeId, Tag};
use tern_icons::Icon;

use crate::{
	icons,
	kinds::chips::append_icon,
	props::Props,
	view::{self, Cx, Mounted, Pass, State},
};

/// The looks, by `variant`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Variant {
	Chips,
	Rows,
	Cards,
}

impl Variant {
	fn parse(s: Option<&str>) -> Self {
		match s {
			Some("rows") => Self::Rows,
			Some("cards") => Self::Cards,
			_ => Self::Chips,
		}
	}

	const fn name(self) -> &'static str {
		match self {
			Self::Chips => "chips",
			Self::Rows => "rows",
			Self::Cards => "cards",
		}
	}
}

/// The items last drawn, by row: each with the variant and its index among
/// the node's items.
#[derive(Default)]
struct Drawn {
	items:    view::KeyedDrawn<usize, (Variant, usize, Value)>,
	fill_seq: u64,
}

/// Builds or patches a `suggestions` node.
pub fn render(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, pass: Pass) {
	if pass.first {
		cx.ui.set_attr(m.el, "role", "list");
		let el = m.el;
		let id = node.id().to_owned();
		cx.on(el, EventKind::Click, move |st: &mut State, ui, e: &mut Event| {
			let Some(item) = ui
				.inclusive_ancestors(e.target)
				.take_while(|&n| n != el)
				.find_map(|n| {
					ui.attr(n, "data-item")
						.and_then(|v| v.text().map(|t| t.into_owned()))
				})
			else {
				return;
			};
			e.stop();
			if st.host.listens {
				st.event(json!({ "ev": "activate", "id": id, "item": item }));
			}
		});
	}
	let p = Props(node.props());
	let variant = Variant::parse(p.str("variant"));
	// Items without text draw nothing; the rest keep their index among the
	// node's items (their `--i`, their default key).
	let items: Vec<(usize, &Value)> = p
		.arr("items")
		.iter()
		.enumerate()
		.filter(|(_, item)| field(item, "text").is_some())
		.collect();
	let el = m.el;
	let drawn = m.state::<Drawn>();
	let ui = &mut *cx.ui;
	ui.set_attr(el, "data-variant", variant.name());
	// The rows are the list's keyed children by place: an unchanged row
	// keeps its element (its entrance played once, when it arrived), a
	// changed one (every one, in another variant) is refilled in place, and
	// the rows past a shorter list go.
	let rows = items
		.into_iter()
		.enumerate()
		.map(|(j, (i, item))| (j, (variant, i, item.clone())));
	let due = view::keyed_children(ui, el, rows, &mut drawn.items, |doc, _| {
		let row = doc.create(Tag::Div);
		doc.add_class(row, "sf-sug");
		doc.set_attr(row, "role", "listitem");
		row
	});
	for (row, (variant, i, item)) in due {
		drawn.fill_seq = drawn.fill_seq.wrapping_add(1);
		fill_item(ui, row, &item, i, variant, drawn.fill_seq);
	}
}

/// Field `k` of `item` when a non-empty string.
fn field<'v>(item: &'v Value, k: &str) -> Option<&'v str> {
	item
		.get(k)
		.and_then(Value::as_str)
		.filter(|s| !s.is_empty())
}

/// Draws item `i` (one with text) on its row `row`.
fn fill_item(ui: &mut Document, row: NodeId, item: &Value, i: usize, variant: Variant, seq: u64) {
	let Some(text) = field(item, "text") else {
		return;
	};
	let id = field(item, "id").unwrap_or(text);
	let span = |ui: &mut Document, parent: NodeId, class: &str| {
		let s = ui.create(Tag::Span);
		ui.add_class(s, class);
		ui.append(parent, s);
		s
	};
	ui.remove_attr(row, "title");
	ui.set_attr(row, "data-item", id.to_owned());
	ui.style(row).var("--i", i.min(12));

	let mut children = Vec::with_capacity(3);
	let icon = field(item, "icon").and_then(icons::named);
	if variant != Variant::Cards || icon.is_some() {
		let ic = ui.create(Tag::Span);
		ui.add_class(ic, "sf-sug-ic");
		let fallback = if variant == Variant::Rows {
			Icon::ChevR
		} else {
			Icon::Sparkle
		};
		append_icon(ui, ic, icon.unwrap_or(fallback));
		children.push(ic);
	}
	let body = ui.create(Tag::Span);
	ui.add_class(body, "sf-sug-body");
	let t = span(ui, body, "sf-sug-text");
	ui.append_text(t, text);
	if let Some(detail) = field(item, "detail") {
		if variant == Variant::Chips {
			ui.set_attr(row, "title", detail.to_owned());
		} else {
			let d = span(ui, body, "sf-sug-detail");
			ui.append_text(d, detail);
		}
	}
	children.push(body);
	if variant == Variant::Rows {
		let caps = match item.get("keys").and_then(Value::as_array) {
			Some(keys) => {
				let keys: Vec<_> = keys.iter().filter_map(Value::as_str).collect();
				(!keys.is_empty()).then(|| stencil_kit::Kbds::default().named_keys(&keys))
			},
			None if i < 9 => Some(stencil_kit::Kbds::default().keys(&[(i + 1).to_string()])),
			None => None,
		};
		if let Some(caps) = caps {
			let k = ui.create(Tag::Span);
			ui.add_class(k, "sf-sug-keys");
			ui.set_attr(k, "aria-hidden", "true");
			caps.mount_into(ui, k);
			children.push(k);
		}
	}
	#[derive(Clone, Copy, PartialEq, Eq, Hash)]
	struct SugPart(u64, usize);
	ui.reconcile_children(
		row,
		children
			.into_iter()
			.enumerate()
			.map(|(idx, c)| (row, SugPart(seq, idx), c)),
		|doc, parent, _, &c| {
			doc.append(parent, c);
			c
		},
		|_, _, _, _| {},
	);
}
