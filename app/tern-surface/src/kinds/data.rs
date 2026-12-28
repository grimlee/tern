//! Data kinds (`docs/src/elements/data.md`): `kv`, `table`, `tree` and `json`.
//!
//! - `kv`: `items [{k, v}]` as an aligned two-column grid (`layout:grid`, the
//!   default: keys in `--t3`, values as spans) or one wrapping `k v · k v` line
//!   (`layout:inline`). DOM: `div.sf-kv(.inline) > div.sf-kv-item* >
//!   [span.sf-kv-sep, div.sf-kv-k, div.sf-kv-v]` (in the grid layout each item
//!   is a grid row inheriting the element's tracks, the key track as wide as
//!   the widest key). A value of ` · `-separated facts holds each in a
//!   `span.sf-fact` ([`render_facts`]), so a line breaks between facts.
//! - `table`: `cols [{id, head, align, truncate, priority, grow, mono}]` and
//!   `rows [{id, cells:{col: cell}, disabled, menu, title}]` as a CSS grid with
//!   hairline rows and a small sans header. [`fit`] sizes the columns from
//!   their natural widths in cells: when they do not fit the element, the
//!   lowest `priority` columns hide first (ties: the rightmost first; a missing
//!   priority is 0) until they do or one is left ([`visible_columns`]); spare
//!   width goes to `grow` columns. Cells cut with an ellipsis per their
//!   column's `truncate` (`end` in CSS, `start`/`middle` by
//!   [`text::truncate`]); `mono` columns' cells carry `.mono`. DOM:
//!   `div.sf-table` holds `div.sf-tbl(role=table)`, which holds the head row
//!   `div.sf-tbl-row.head` of `div.sf-tbl-h` and `div.sf-tbl-body` (role
//!   rowgroup) of `div.sf-tbl-row(role=row)`, each a grid inheriting
//!   `.sf-tbl`'s column tracks, of `div.sf-tbl-c(role=cell)`.
//!
//!   Cells ([`Shape`]; any other value degrades to text, [`fallback`]):
//!   - spans: the cell's text;
//!   - `{"meter": {value, parts, thresholds, tone, title}}`: a thin bar read as
//!     the `meter` kind reads those props ([`meter::parts`], [`meter::level`]),
//!     [`METER_CELLS`] wide naturally, as wide as the track in a `grow` column:
//!     `div.sf-tbl-c.meter` around a `div.sf-meter`;
//!   - `{text, icon, dot, tone, title}`: `div.sf-tbl-c.c-text` holding a
//!     `span.sf-tbl-dot[data-tone]` or `span.sf-tbl-ic[data-tone]`, then
//!     `span.sf-tbl-t`;
//!   - `{badge: {text, tone, title}}`: `div.sf-tbl-c.c-badge` around a
//!     `span.sf-badge`;
//!   - `{button: {text, act, icon, keys, variant, disabled}}`:
//!     `div.sf-tbl-c.c-btn` around an sm `button.sf-button[data-act]`
//!     ([`button::draw`]);
//!   - `{spark: {values, tone, min, max, title}}`: `div.sf-tbl-c.c-spark`
//!     around a `div.sf-chart[data-kind=spark]` ([`chart::series`]),
//!     [`SPARK_CELLS`] wide naturally.
//!
//!   Rows: `selected` draws its row `.sel` (`aria-selected`) and brings it
//!   into view when it changes; `disabled` (true or a reason, the tooltip)
//!   draws `.dis` (`aria-disabled`); `title` is the row's tooltip. `empty`
//!   shows in `div.sf-tbl-empty` while there are no rows. Rows are data, not
//!   nodes, so their events are the table's, naming the row as `item`
//!   ([`row_handlers`]): on a `selectable` table (`.sf-table.selectable`) a
//!   click sends `{"ev":"select","id":<table>,"item":<row>}` and a double
//!   click `activate`; a button cell sends
//!   `{"ev":"action","id":<table>,"act":<act>,"item":<row>}` without
//!   selecting; a right-click lists the row's `menu` (each an `action` naming
//!   the row) and Copy row (its cells, tab-separated, [`row_text`]). A
//!   disabled row sends nothing.
//!
//!   Sorting: a `sortable` column's head is `div.sf-tbl-h.sortable` holding
//!   `span.sf-tbl-hw > [span.sf-tbl-hl, span.sf-tbl-sort]` (label, arrow);
//!   `sort {col, dir}` draws that column's head `.sorted` (`.asc` turns the
//!   arrow up, `aria-sort`) and its cells `.sorted`. A click on a sortable
//!   head sorts by it locally (the other way when it already does) and
//!   sends `{"ev":"action","id":<table>,"act":"sort","value":{col, dir}}`;
//!   Tern never reorders rows, the program does ([`head_handler`]).
//!
//!   Picking several rows (`multi`, `picked [ids]`): a click on a row toggles
//!   its pick, a shift-click picks the enabled rows from the last clicked
//!   one, and the table sends `{"ev":"change","id":<table>,"value":[ids]}`
//!   (in the order they were picked). Picked rows are `.picked`
//!   (`aria-selected`). `variant: "check"` (the default) adds a first
//!   column `div.sf-tbl-c.c-check` of kit checkboxes (`span.cbx`) under a
//!   tri-state header box that picks every enabled row or none;
//!   `variant: "bar"` drops the column and marks picks by the row's
//!   neutral plate alone. While
//!   there are picks, `div.sf-tbl-bar` shows below the rows: the count,
//!   the `hint`, the `bar` buttons (each an `action` with the picked ids as
//!   `value`) and Clear (a `change` to none) ([`bar_handlers`]). Local picks
//!   and sorts hold until the program's `picked` / `sort` change from what
//!   was last drawn; a surface that does not listen flips nothing.
//! - `tree`: `nodes [{id, label, icon, open, children}]` as a disclosure tree
//!   with 14px indents, guides and chevrons that turn. A chevron click opens or
//!   closes the item locally (remembered by item id until the program sends a
//!   different `open`) and tells the program
//!   `{"ev":"toggle","id":<tree>,"key":<item>,"collapsed":bool}`. DOM:
//!   `div.sf-tree.windowed(role=tree) > div.sf-tree-node(role=treeitem, --d
//!   depth, aria-level, .shut) > [div.sf-tree-row > button.sf-tree-tw +
//!   span.sf-tree-ic + div.sf-tree-lbl] + div.sf-tree-kids(role=group,
//!   hidden)`: the visible preorder rows, flat.
//! - `json`: a `tree` of the items [`json::items`] builds from `value`, its
//!   element `div.sf-json.sf-tree.windowed`; a click anywhere on a folding row
//!   turns it, and tells the program nothing.
//!
//! The rows are engine virtual containers' items (the grid `kv`, the table
//! body, the tree; [`stencil_ui::Document::wanted_items`]): only the rows near
//! the viewport mount, table and tree rows at a fixed stride, key/value rows
//! keyed by index and measured. Table widths come from borrowed wire text,
//! not rich offscreen cells; trees index disclosure metadata independently of
//! mounted labels, so rows can unmount without forgetting local expansion.
//! Mounted rows patch in place, retaining spans when their source is
//! unchanged.
//! Table framing, column fitting and multi-pick policy use kit's table
//! composition; tree and JSON disclosure rows use kit's flat tree slots.
//! Spark cells share the chart renderer, which uses kit meter geometry.

use std::{
	hash::{Hash, Hasher},
	rc::Rc,
};

use serde_json::{Value, json};
use stencil_hash::{HashMap, HashSet};
use stencil_i18n::tr;
use stencil_kit::{
	DisclosureClasses, DisclosureRow,
	grid::{
		Align,
		table::{ColumnDef, QueryChange, TableSource},
	},
	table::{
		self as kit_table, PickMode, TableCellRole, TableFrame, needed_width, track_widths,
		visible_columns,
	},
};
use stencil_term::{
	Kind, Node, RevealAt,
	surface::{
		Derived,
		search::{cell_text, searchable_rows},
	},
};
use stencil_ui::{
	Document, EventKind, InlineStyle, NodeId, PointerButton, ScrollBlock, Tag,
	css::{Length, Property as P, TrackSize, Value as CssValue},
	gfx,
};
use tern_icons::Icon;

use crate::{
	files,
	find::Query,
	icons,
	kinds::{
		button, chart, chips, json,
		meter::{self, Part},
	},
	props::Props,
	text::{self, Span, Truncate},
	tokens,
	view::{self, Cx, FitWhen, Mounted, Output, Pass, State},
};

/// Horizontal padding of a table cell, both sides together (CSS px, zoomed
/// with the region; the grid overhangs the element by half of it on each
/// side, see `data.css`).
const CELL_PAD: f32 = 14.0;

/// Builds or patches a `kv`, `table`, `tree` or `json` node.
pub fn render(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, pass: Pass) {
	match node.kind() {
		Kind::Kv => kv(cx, node, m),
		Kind::Table => table(cx, node, m, pass.first),
		Kind::Tree | Kind::Json => tree(cx, node, m, pass.first),
		_ => {},
	}
}

/// Puts `els` under `slot` in order, moving only what is out of place and
/// detaching whatever follows them.
fn place(ui: &mut Document, slot: NodeId, els: &[NodeId]) {
	for (i, &el) in els.iter().enumerate() {
		let at = ui.children(slot).get(i).copied();
		if at != Some(el) {
			ui.insert_before(slot, el, at);
		}
	}
	while let Some(&extra) = ui.children(slot).get(els.len()) {
		ui.detach(extra);
	}
}

// ---------------------------------------------------------------- kv

/// A drawn `kv`.
#[derive(Default)]
struct Kv {
	/// Items mounted, in order.
	items:     Vec<KvItem>,
	/// Grid layout: the element is a keyed virtual container of its rows.
	virt:      bool,
	/// Widest key from this revision's raw source, independent of the mounted
	/// rows.
	key_width: Derived<usize>,
	/// Sans regions: a stamp of the source's keys, whose change drops
	/// `key_seen`.
	keys:      u64,
	/// Sans regions: the widest key drawn (window px) since the keys last
	/// changed; 0 before one is laid out.
	key_seen:  f32,
	/// Width of the shared key track in CSS px.
	key_track: Option<f32>,
}

/// One drawn key/value pair.
struct KvItem {
	/// Index in source `items`, independent of the mounted window.
	index: usize,
	/// `.sf-kv-item`.
	el:    NodeId,
	/// `.sf-kv-k`.
	k:     NodeId,
	/// `.sf-kv-v`.
	v:     NodeId,
	/// Key spans drawn.
	key:   Vec<Span>,
	/// Value spans drawn.
	val:   Vec<Span>,
}

/// What separates the facts of a machine value (`$0.19 · 5 req · 7 tools`).
const FACT_SEP: &str = " · ";

/// The part of `spans` between bytes `start` and `end` of their joined text
/// (both on character boundaries), each piece keeping its run's style.
fn slice(spans: &[Span], start: usize, end: usize) -> Vec<Span> {
	let mut out = Vec::new();
	let mut at = 0;
	for span in spans {
		let next = at + span.t.len();
		let (from, to) = (start.max(at), end.min(next));
		if from < to {
			out.push(Span { t: span.t[from - at..to - at].to_owned(), ..span.clone() });
		}
		at = next;
	}
	out
}

/// Replaces `parent`'s children with `spans`, drawn as [`text::render`] draws
/// them, except that a value of [`FACT_SEP`]-separated facts holds each fact
/// in its own `span.sf-fact` with the dot that ends it (`$0.19 ·`), the
/// separator's last space between two as plain text: data.css keeps a fact
/// whole, so the value wraps between facts and never inside one. A value
/// that cites sources is left whole: its markers are numbered across it.
fn render_facts(ui: &mut Document, parent: NodeId, spans: &[Span]) {
	#[derive(Clone, Copy, PartialEq, Eq, Hash)]
	struct FactPart(u64, usize);
	struct FactSeq(u64);
	let plain = text::plain(spans);
	if !plain.contains(FACT_SEP) || spans.iter().any(|span| !span.cite.is_empty()) {
		ui.reconcile_children::<FactPart, NodeId>(
			parent,
			[],
			|_, _, _, _| unreachable!(),
			|_, _, _, _| {},
		);
		text::render(ui, parent, spans);
		return;
	}
	text::render(ui, parent, &[]);
	let seq = if let Some(s) = ui.state_mut::<FactSeq>(parent) {
		s.0 = s.0.wrapping_add(1);
		s.0
	} else {
		ui.set_state(parent, FactSeq(1));
		1
	};
	let staging = ui.create(Tag::Div);
	// A fact ends after its separator's dot; the next starts past the space.
	let dot = FACT_SEP.trim_end().len();
	let ends = plain
		.match_indices(FACT_SEP)
		.map(|(at, _)| at + dot)
		.chain(std::iter::once(plain.len()));
	let mut start = 0;
	for end in ends {
		if start > 0 {
			ui.append_text(staging, " ");
		}
		let fact = ui.create(Tag::Span);
		ui.add_class(fact, "sf-fact");
		ui.append(staging, fact);
		text::append(ui, fact, &slice(spans, start, end));
		start = end + 1;
	}
	let kids = ui.children(staging).to_vec();
	for &k in &kids {
		ui.detach(k);
	}
	ui.remove(staging);
	ui.reconcile_children(
		parent,
		kids
			.into_iter()
			.enumerate()
			.map(|(i, k)| (parent, FactPart(seq, i), k)),
		|doc, p, _, &k| {
			doc.append(p, k);
			k
		},
		|_, _, _, _| {},
	);
}

/// A content stamp of a raw item: changes with its source.
fn stamp(value: &Value) -> u64 {
	let mut h = stencil_hash::hasher();
	value.to_string().hash(&mut h);
	h.finish()
}

/// The estimated height (px) of key/value row `item` whose value wraps at
/// `columns` cells of `line` px lines.
#[expect(clippy::cast_precision_loss, reason = "row estimates below 2^24")]
fn kv_estimate(item: &Value, columns: f32, line: f32) -> f32 {
	let rows = item
		.as_object()
		.and_then(|o| o.get("v"))
		.map_or(1, |value| raw_lines(value, columns));
	rows as f32 * line
}

/// Draws the `kv` items the grid wants (all of them inline), patching the
/// pairs that changed.
fn kv(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted) {
	let epoch = cx.doc().node_epoch(node);
	let p = Props(node.props());
	let el = m.el;
	let inline = p.str("layout") == Some("inline");
	cx.ui.toggle_class(el, "inline", inline);
	let zoom = cx.st.zoom;
	let line = cx.st.text_line();
	let cw = cx.env.cell.w.max(1.0);
	let sans = cx.st.sans;
	let measured_width = cx.ui.box_size(el).w;
	let width = if measured_width > 0.0 {
		measured_width
	} else {
		cx.ui.viewport.w
	};
	let ui = &mut *cx.ui;
	let s = m.state::<Kv>();
	let items = p.arr("items");
	let virt = !inline;
	if virt != s.virt {
		s.virt = virt;
		s.key_width.clear();
		if !virt {
			ui.clear_items(el);
		}
	}
	let source_changed = s.key_width.get(epoch).is_none();
	let mut rekeyed = false;
	let key = *s.key_width.update(epoch, |_| {
		let width = items
			.iter()
			.filter_map(Value::as_object)
			.filter_map(|o| o.get("k"))
			.map(raw_width)
			.max()
			.unwrap_or(0);
		if sans {
			let mut h = stencil_hash::hasher();
			for k in items
				.iter()
				.filter_map(Value::as_object)
				.filter_map(|o| o.get("k"))
			{
				k.to_string().hash(&mut h);
			}
			let keys = h.finish();
			if keys != s.keys {
				s.keys = keys;
				s.key_seen = 0.0;
				rekeyed = true;
			}
		}
		width
	});
	// Sans keys (left-aligned, so drawn at their own width) are measured as
	// laid out: the widest drawn so far, never narrowing while the keys
	// hold (the rows still show the old keys when they change). Until one
	// is, and in mono regions, the widest key in cells.
	if sans && !rekeyed {
		let widest = s
			.items
			.iter()
			.map(|item| ui.box_size(item.k).w)
			.fold(0.0, f32::max);
		s.key_seen = s.key_seen.max(widest.ceil());
	}
	#[expect(clippy::cast_precision_loss, reason = "text widths below 2^24")]
	let key_px = if sans && s.key_seen > 0.0 {
		s.key_seen
	} else {
		key as f32 * cw
	};
	let track = key_px / zoom;
	if s.key_track != Some(track) {
		ui.style(el).var("--sf-key-width", Length::Px(track));
		s.key_track = Some(track);
	}
	let range = if virt {
		if source_changed {
			let value_width = (width - key_px - 14.0 * zoom).max(cw);
			let columns = (value_width / cw).floor().max(1.0);
			// KV entries are an unkeyed value array: their position is
			// their identity.
			ui.sync_items(
				el,
				stencil_ui::ItemSelection::Stored,
				items
					.iter()
					.enumerate()
					.map(|(i, item)| (i as u64, stamp(item))),
				|i, _| kv_estimate(&items[i], columns, line),
			);
		}
		ui.constrain_items(el, width, line);
		ui.wanted_items(el)
	} else {
		0..items.len()
	};
	let mut old: HashMap<usize, KvItem> = s.items.drain(..).map(|item| (item.index, item)).collect();
	let mut order = Vec::with_capacity(range.len());
	let band = ui.item_band(el, range.clone());
	for i in band.indices() {
		let item = items[i].as_object().map(Props);
		let key = item.map_or_default(|o| o.text("k"));
		let val = item.map_or_default(|o| o.text("v"));
		let mut drawn = old.remove(&i).unwrap_or_else(|| {
			let row = ui.create(Tag::Div);
			ui.add_class(row, "sf-kv-item");
			let sep = ui.create(Tag::Span);
			ui.add_class(sep, "sf-kv-sep");
			ui.set_attr(sep, "aria-hidden", "true");
			ui.append_text(sep, "·");
			ui.append(row, sep);
			let k = ui.create(Tag::Div);
			ui.add_class(k, "sf-kv-k");
			ui.append(row, k);
			let v = ui.create(Tag::Div);
			ui.add_class(v, "sf-kv-v");
			ui.append(row, v);
			KvItem { index: i, el: row, k, v, key: Vec::new(), val: Vec::new() }
		});
		ui.toggle_class(drawn.el, "first", i == 0);
		if drawn.key != key {
			text::render(ui, drawn.k, &key);
			drawn.key = key;
		}
		if drawn.val != val {
			render_facts(ui, drawn.v, &val);
			drawn.val = val;
		}
		order.push(drawn.el);
		s.items.push(drawn);
	}
	for gone in old.into_values() {
		ui.remove(gone.el);
	}
	if virt {
		band.place(ui, &order);
		for i in ui.missing_item_texts(el) {
			let item = items[i].as_object().map(Props);
			let [k, v] = ["k", "v"].map(|key| item.map_or_default(|o| text::plain(&o.text(key))));
			ui.set_item_text(el, i, Rc::from(format!("{k}\n{v}")), false);
		}
		cx.st.track_items(el);
	} else {
		place(ui, el, &order);
	}
	m.fit = Some(FitWhen {
		resize: true,
		box_size: virt,
		items: virt.then_some(el),
		..FitWhen::default()
	});
}

// ---------------------------------------------------------------- table

/// A column as the table was drawn with it.
#[derive(Clone, Debug, PartialEq)]
struct Col {
	/// Cell key in each row's `cells`.
	id:       String,
	/// Header spans.
	head:     Vec<Span>,
	/// `start`, `center` or `end`.
	align:    String,
	/// How cells cut.
	truncate: Truncate,
	/// Lower hides first.
	priority: f64,
	/// Share of spare width.
	grow:     f64,
	/// Identifier cells: tabular figures in the text's face (`mono`).
	mono:     bool,
	/// A click on its head sorts by it (`sortable`).
	sortable: bool,
}

impl Col {
	/// Parses one `cols` entry (`None` without an `id`).
	fn parse(value: &Value) -> Option<Self> {
		let p = Props(value.as_object()?);
		Some(Self {
			id:       p.str("id")?.to_owned(),
			head:     p.text("head"),
			align:    p.str("align").unwrap_or("start").to_owned(),
			truncate: Truncate::parse(p.str("truncate")),
			priority: p.num("priority").unwrap_or(0.0),
			grow:     p.num("grow").filter(|g| *g > 0.0).unwrap_or(0.0),
			mono:     p.flag("mono"),
			sortable: p.flag("sortable"),
		})
	}
}

/// A drawn `table`.
#[derive(Default)]
struct Table {
	/// `.sf-tbl`: the table.
	grid:        Option<NodeId>,
	/// `.sf-tbl-body`: the virtual container of the rows.
	body:        Option<NodeId>,
	/// `.sf-tbl-probe`: a hidden row measured by [`fit`]: [`PROBE`] zeros
	/// in the cells' face, then each column's head at its natural width.
	probe:       Option<NodeId>,
	/// The probe's zeros.
	zeros:       Option<NodeId>,
	/// The probe's heads, by column (empty without heads).
	measures:    Vec<NodeId>,
	/// Columns drawn.
	cols:        Vec<Col>,
	/// The header row and its cells (when any column has a head).
	head:        Option<(NodeId, Vec<NodeId>)>,
	/// Rows drawn, in order.
	rows:        Vec<Row>,
	/// Which columns show.
	shown:       Vec<bool>,
	/// `grid-template-columns` set (the rows inherit it).
	template:    Vec<TrackSize>,
	/// Valid source rows and column widths derived from those same rows.
	map:         Derived<RowMap>,
	/// Estimate under which this revision's rows were registered.
	item_stride: f32,
	/// `.sf-tbl-empty`: the `empty` text, shown while there are no rows.
	empty_el:    Option<NodeId>,
	/// The `empty` spans drawn.
	empty:       Vec<Span>,
	/// Rows take clicks (`selectable`).
	pick:        bool,
	/// The `selected` row id drawn.
	selected:    Option<String>,
	/// `selected` changed: [`fit`] brings its row into view.
	reveal:      bool,
	/// `multi`: rows pick several.
	multi:       bool,
	/// The checkbox column shows (`multi`, `variant` not `bar`).
	check:       bool,
	/// The `variant` drawn (`data-variant`).
	variant:     &'static str,
	/// The header's tri-state box (with the checkbox column).
	head_box:    Option<NodeId>,
	/// The rows picked as drawn, in the order they were picked: the
	/// program's `picked` until a click changes them.
	picked:      Vec<String>,
	/// The `picked` prop last drawn: a change from it wins over local picks.
	picked_prop: Vec<String>,
	/// The row a click last picked or unpicked: a shift-click picks from it.
	anchor:      Option<String>,
	/// Valid rows in order and whether each is disabled (`multi` only: the
	/// header box and shift-clicks read them).
	ids:         Vec<(String, bool)>,
	/// The sorted column and whether it sorts descending, as drawn.
	sort:        Option<(String, bool)>,
	/// The `sort` prop last drawn: a change from it wins over a local sort.
	sort_prop:   Option<(String, bool)>,
	/// The selection bar (built once the table is `multi`).
	bar:         Option<Bar>,
}

#[derive(Default)]
struct RowMap {
	/// Indices in the source array, with invalid rows and duplicates omitted.
	indices: Vec<usize>,
	/// Widths of the widest cells (the heads are measured in fit).
	natural: Vec<usize>,
}

/// The program-owned query behind a surface table's sorting controls.
struct SurfaceTableSource<'a>(&'a mut Table);

impl TableSource for SurfaceTableSource<'_> {
	type Clipboard = String;
	type Query = Option<QueryChange>;
	type Selection = Vec<String>;

	fn query(&self) -> Self::Query {
		let (id, descending) = self.0.sort.as_ref()?;
		let col = self.0.cols.iter().position(|col| &col.id == id)?;
		Some(QueryChange::Sort { col, descending: *descending, add: false })
	}

	fn submit(&mut self, query: Self::Query) {
		self.0.sort = match query {
			Some(QueryChange::Sort { col, descending, .. }) => self
				.0
				.cols
				.get(col)
				.map(|column| (column.id.clone(), descending)),
			_ => None,
		};
	}

	fn columns(&self) -> Vec<ColumnDef> {
		self
			.0
			.cols
			.iter()
			.map(|col| ColumnDef {
				name: text::plain(&col.head),
				align: match col.align.as_str() {
					"center" => Some(Align::Center),
					"end" => Some(Align::Right),
					_ => Some(Align::Left),
				},
				sortable: col.sortable,
				..ColumnDef::default()
			})
			.collect()
	}
}

/// A `multi` table's selection bar: `div.sf-tbl-bar(role=toolbar) >
/// [span.sf-tbl-count, span.sf-tbl-sep, span.sf-tbl-hint, div.sf-tbl-acts >
/// button.sf-button*, button.sf-button.sf-tbl-clear]`, shown while rows are
/// picked.
struct Bar {
	/// `.sf-tbl-bar`.
	el:    NodeId,
	/// `.sf-tbl-count`: "N selected".
	count: NodeId,
	/// `.sf-tbl-sep` and `.sf-tbl-hint`: the `hint`, after a dot.
	hint:  (NodeId, NodeId),
	/// `.sf-tbl-acts`: the `bar` buttons.
	acts:  NodeId,
	/// The `bar` buttons drawn, by action ([`draw_bar`]).
	drawn: view::KeyedDrawn<String, Value>,
	/// The `hint` spans drawn.
	said:  Vec<Span>,
}

/// A checkbox's state: the header box is `Mixed` while some rows are picked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tri {
	/// Unchecked.
	Off,
	/// Checked.
	On,
	/// Some of what it stands for is picked.
	Mixed,
}

impl Tri {
	/// The `aria-checked` value.
	const fn aria(self) -> &'static str {
		match self {
			Self::Off => "false",
			Self::On => "true",
			Self::Mixed => "mixed",
		}
	}
}

/// Width (CSS px) of the checkbox column: a 15px box in the cells' padding.
const CHECK_TRACK: f32 = 30.0;

/// One drawn table row.
struct Row {
	/// Row id.
	id:    String,
	/// `.sf-tbl-row`.
	el:    NodeId,
	/// Cells by column.
	cells: Vec<Cell>,
	/// Its `menu` actions (a right-click lists them, then Copy row).
	menu:  Vec<String>,
	/// Its checkbox (`span.cbx`), with the checkbox column.
	check: Option<NodeId>,
}

/// One drawn cell.
struct Cell {
	/// `.sf-tbl-c`.
	el:    NodeId,
	/// Where its spans draw: the cell, or a text cell's `span.sf-tbl-t`.
	text:  NodeId,
	/// Its full spans (a plain cell's, a text cell's `text`).
	spans: Vec<Span>,
	/// The width (cells) its text is cut to, `None` when shown whole.
	cut:   Option<usize>,
	/// The richer shape it shows (`None`: spans, or the meter).
	shape: Option<Shape>,
	/// A spark cell's `div.sf-chart`.
	spark: Option<NodeId>,
	/// The meter it shows instead of text: what it shows, its `.sf-meter`
	/// and its fills.
	meter: Option<(CellMeter, NodeId, Vec<NodeId>)>,
}

/// Natural width of a meter cell, in cells: the bar's floor; a `grow`
/// column stretches it.
const METER_CELLS: usize = 8;

/// Natural width of a spark cell, in cells (a `grow` column stretches it).
const SPARK_CELLS: usize = 8;

/// Cells a text cell's leading dot or icon takes, its gap included.
const MARK_CELLS: usize = 3;

/// Cells a badge cell's pill adds to its label.
const BADGE_CELLS: usize = 2;

/// Cells a button cell adds to its label: padding and ring; an icon and
/// each keycap add [`MARK_CELLS`].
const BUTTON_CELLS: usize = 3;

/// The classes a cell carries for its shape (prefixed: kit styles `.badge`
/// and `.btn` globally).
const SHAPES: [&str; 5] = ["meter", "c-text", "c-badge", "c-btn", "c-spark"];

/// A cell richer than spans, as the wire gives it (compared to redraw only
/// what changed).
#[derive(Clone, Debug, PartialEq)]
enum Shape {
	/// `{text, icon, dot, tone, title}`: the text after a status dot (`dot`,
	/// a tone) or an icon (colored by `tone`).
	Text {
		/// The leading icon.
		icon:  Option<Icon>,
		/// The status dot's tone (wins over `icon`).
		dot:   Option<String>,
		/// The icon's tone.
		tone:  Option<String>,
		/// The cell's tooltip.
		title: Option<String>,
	},
	/// `{badge: {text, tone, title}}`: the `badge` look.
	Badge {
		/// Its label.
		text:  String,
		/// Its tone.
		tone:  Option<String>,
		/// Its tooltip.
		title: Option<String>,
	},
	/// `{button: {text, act, icon, keys, variant, disabled}}`: a small
	/// `button` ([`button::draw`]) that acts for its row.
	Button(serde_json::Map<String, Value>),
	/// `{spark: {values, tone, min, max, title}}`: a sparkline drawn by the
	/// `chart` kind ([`chart::series`]).
	Spark {
		/// The series.
		values: Vec<Value>,
		/// Its tone (default accent).
		tone:   Option<String>,
		/// `min` and `max` of its domain.
		range:  (Option<f64>, Option<f64>),
		/// Its tooltip.
		title:  Option<String>,
	},
}

impl Shape {
	/// Reads cell `value` (not a meter, [`CellMeter::parse`]): its shape,
	/// `None` for spans, and the spans it shows as text. A shape this view
	/// does not know degrades to text ([`fallback`]).
	fn parse(value: &Value) -> (Option<Self>, Vec<Span>) {
		let Some(o) = value.as_object() else {
			return (None, fallback(value));
		};
		let p = Props(o);
		let tone = |p: Props<'_>| p.tone().map(str::to_owned);
		let title = |p: Props<'_>| p.str("title").map(str::to_owned);
		if let Some(b) = p.obj("badge") {
			let text = b.str("text").unwrap_or_default().to_owned();
			return (Some(Self::Badge { text, tone: tone(b), title: title(b) }), Vec::new());
		}
		if let Some(Value::Object(b)) = o.get("button") {
			return (Some(Self::Button(b.clone())), Vec::new());
		}
		if let Some(s) = p.obj("spark") {
			let shape = Self::Spark {
				values: s.arr("values").to_vec(),
				tone:   tone(s),
				range:  (s.num("min"), s.num("max")),
				title:  title(s),
			};
			return (Some(shape), Vec::new());
		}
		if o.contains_key("text") {
			let shape = Self::Text {
				icon:  p.str("icon").and_then(icons::named),
				dot:   p
					.str("dot")
					.filter(|t| tokens::TONES.contains(t))
					.map(str::to_owned),
				tone:  tone(p),
				title: title(p),
			};
			return (Some(shape), p.text("text"));
		}
		(None, fallback(value))
	}

	/// Cells the shape's text gives to what leads it.
	const fn lead(&self) -> usize {
		match self {
			Self::Text { icon, dot, .. } if icon.is_some() || dot.is_some() => MARK_CELLS,
			_ => 0,
		}
	}
}

/// The text a cell shows when it is not a shape: spans as given, a number or
/// boolean as written, and any other object (a shape this view does not
/// know) its own `text` or that of its one inner object; else nothing.
fn fallback(value: &Value) -> Vec<Span> {
	match value {
		Value::Number(_) | Value::Bool(_) => vec![Span::plain(&value.to_string())],
		Value::Object(o) => {
			let inner = || match o.values().next() {
				Some(inner) if o.len() == 1 => inner.get("text"),
				_ => None,
			};
			o.get("text").or_else(inner).map_or_default(Span::parse)
		},
		_ => Span::parse(value),
	}
}

/// A cell's `{"meter": {value, parts, thresholds, tone, title}}`: a thin
/// bar across the cell.
#[derive(Clone, Debug, PartialEq)]
struct CellMeter {
	/// The value (0–1), `None` with neither `value` nor `parts`.
	value: Option<f64>,
	/// What fills the bar ([`meter::parts`]).
	parts: Vec<Part>,
	/// `warn`/`bad` under `thresholds` ([`meter::level`]).
	level: Option<&'static str>,
	/// A known tone coloring the fill.
	tone:  Option<String>,
	/// Tooltip: `title`, else the labeled parts ([`meter::tip`]).
	title: String,
}

impl CellMeter {
	/// Reads a cell value, `None` unless it is a meter object.
	fn parse(cell: &Value) -> Option<Self> {
		let p = Props(cell.as_object()?.get("meter")?.as_object()?);
		let raw = p.arr("parts");
		let parts = meter::parts(p.num("value"), raw);
		let value = p
			.num("value")
			.or_else(|| (!raw.is_empty()).then(|| parts.iter().map(|p| p.value).sum()))
			.map(|v| v.clamp(0.0, 1.0));
		let th = p.obj("thresholds");
		Some(Self {
			value,
			level: meter::level(value, th.and_then(|t| t.num("warn")), th.and_then(|t| t.num("bad"))),
			tone: p.tone().map(str::to_owned),
			title: p
				.str("title")
				.map_or_else(|| meter::tip(&parts), str::to_owned),
			parts,
		})
	}

	/// Whether `other` can be drawn by refilling this meter's bar.
	fn same_bar(&self, other: &Self) -> bool {
		self.parts.len() == other.parts.len()
			&& self
				.parts
				.iter()
				.zip(&other.parts)
				.all(|(a, b)| a.token == b.token && a.hatch == b.hatch && a.label == b.label)
	}
}

/// Shows `next` in `cell`: builds `div.sf-meter > div.sf-mt-track > fills`
/// when the bar's structure changed, else refills and retints it in place.
fn draw_meter(ui: &mut Document, cell: &mut Cell, next: CellMeter) {
	if cell.meter.as_ref().is_some_and(|(m, ..)| *m == next) {
		return;
	}
	let (bar, fills) = match cell.meter.take() {
		Some((old, bar, fills)) if old.same_bar(&next) => {
			meter::fill_bar(ui, &fills, &next.parts, false);
			(bar, fills)
		},
		_ => {
			clear_cell(ui, cell);
			let bar = ui.create(Tag::Div);
			ui.add_class(bar, "sf-meter");
			ui.set_attr(bar, "data-style", "bar");
			ui.set_attr(bar, "data-size", "sm");
			ui.set_attr(bar, "role", "meter");
			ui.set_attr(bar, "aria-valuemin", "0");
			ui.set_attr(bar, "aria-valuemax", "100");
			let fills = meter::build_bar(ui, bar, &next.parts, &[]);
			meter::fill_bar(ui, &fills, &next.parts, false);
			ui.append(cell.el, bar);
			(bar, fills)
		},
	};
	if let Some(v) = next.value {
		ui.set_attr(bar, "aria-valuenow", format!("{}", (v * 100.0).round()));
		ui.remove_class(bar, "unknown");
	} else {
		ui.remove_attr(bar, "aria-valuenow");
		ui.add_class(bar, "unknown");
	}
	if let Some(l) = next.level {
		ui.set_attr(bar, "data-level", l);
	} else {
		ui.remove_attr(bar, "data-level");
	}
	match &next.tone {
		Some(t) => ui.set_attr(bar, "data-tone", t.clone()),
		None => ui.remove_attr(bar, "data-tone"),
	}
	if next.title.is_empty() {
		ui.remove_attr(bar, "title");
	} else {
		ui.set_attr(bar, "title", next.title.clone());
	}
	ui.add_class(cell.el, "meter");
	cell.spans.clear();
	cell.cut = None;
	cell.meter = Some((next, bar, fills));
}

/// Draws a `table`, reconciling rows by id and patching changed cells.
fn table(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, first: bool) {
	let epoch = cx.doc().node_epoch(node);
	let p = Props(node.props());
	let el = m.el;
	let stride = cx.st.line_css() + 6.0;
	let zoom = cx.st.zoom;
	if first {
		let body = build_table(cx.ui, el, m.state::<Table>());
		row_handlers(cx, el, body, node.id());
		if let Some(grid) = m.state::<Table>().grid {
			head_handler(cx, grid, node.id());
		}
	}
	let multi = p.flag("multi");
	if multi && m.state::<Table>().bar.is_none() {
		let bar = build_bar(cx.ui, el);
		bar_handlers(cx, bar.el, node.id());
		m.state::<Table>().bar = Some(bar);
	}
	let ui = &mut *cx.ui;
	let s = m.state::<Table>();
	let (Some(grid), Some(body)) = (s.grid, s.body) else {
		return;
	};
	let variant = if p.str("variant") == Some("bar") {
		"bar"
	} else {
		"check"
	};
	if variant != s.variant {
		ui.set_attr(el, "data-variant", variant);
		s.variant = variant;
	}
	let check = multi && variant == "check";
	let cols: Vec<Col> = p.arr("cols").iter().filter_map(Col::parse).collect();
	let columns_changed = cols != s.cols || check != s.check;
	if columns_changed {
		// New columns: every row redraws.
		ui.set_mounted_items(body, 0, &[]);
		for row in s.rows.drain(..) {
			ui.remove(row.el);
		}
		if let Some((row, _)) = s.head.take() {
			ui.remove(row);
		}
		s.head_box = None;
		s.shown = vec![true; cols.len()];
		s.template.clear();
		for gone in s.measures.drain(..) {
			ui.remove(gone);
		}
		if check || cols.iter().any(|c| !c.head.is_empty()) {
			let row = TableFrame::row(ui, "sf-tbl-row");
			ui.add_class(row, "head");
			if check {
				let h = TableFrame::cell(ui, "sf-tbl-h", TableCellRole::ColumnHeader);
				ui.add_class(h, "c-check");
				let b = checkbox(ui, h);
				ui.set_attr(b, "aria-label", tr!("data.select_all_rows"));
				ui.append(row, h);
				s.head_box = Some(b);
			}
			let mut heads = Vec::with_capacity(cols.len());
			for col in &cols {
				let h = TableFrame::cell(ui, "sf-tbl-h", TableCellRole::ColumnHeader);
				ui.set_attr(h, "data-col", col.id.clone());
				align_class(ui, h, &col.align);
				draw_head(ui, h, col);
				ui.append(row, h);
				heads.push(h);
				if let Some(probe) = s.probe {
					let h = ui.create(Tag::Div);
					ui.add_class(h, "sf-tbl-h");
					draw_head(ui, h, col);
					ui.append(probe, h);
					s.measures.push(h);
				}
			}
			ui.set_attr(row, "aria-rowindex", "1");
			ui.insert_before(grid, row, Some(body));
			s.head = Some((row, heads));
		}
		s.cols = cols;
		s.check = check;
	}
	let pick = p.flag("selectable");
	if pick != s.pick {
		ui.toggle_class(el, "selectable", pick);
		s.pick = pick;
	}
	if multi != s.multi {
		ui.toggle_class(el, "multi", multi);
		if multi {
			ui.set_attr(grid, "aria-multiselectable", "true");
		} else {
			ui.remove_attr(grid, "aria-multiselectable");
		}
		s.multi = multi;
	}
	let sort = p
		.obj("sort")
		.and_then(|o| Some((o.str("col")?, o.str("dir") == Some("desc"))));
	if sort != s.sort_prop.as_ref().map(|(c, d)| (c.as_str(), *d)) {
		s.sort_prop = sort.map(|(c, d)| (c.to_owned(), d));
		s.sort.clone_from(&s.sort_prop);
	}
	let picked = p.arr("picked").iter().filter_map(Value::as_str);
	if !picked.clone().eq(s.picked_prop.iter().map(String::as_str)) {
		s.picked_prop = picked.map(str::to_owned).collect();
		s.picked.clone_from(&s.picked_prop);
	}
	if let Some(bar) = &mut s.bar {
		draw_bar(ui, bar, p);
	}
	let selected = p.str("selected");
	if s.selected.as_deref() != selected {
		s.selected = selected.map(str::to_owned);
		s.reveal = s.selected.is_some();
	}
	let raw = p.arr("rows");
	let stride = stride * zoom;
	let source_changed = s.map.get(epoch).is_none() || columns_changed || s.item_stride != stride;
	let map = s.map.update(epoch, |old| {
		let mut map = old.unwrap_or_default();
		let mut seen = HashSet::default();
		map.indices.clear();
		map.natural.clear();
		map.natural.resize(s.cols.len(), 0);
		s.ids.clear();
		for (index, value) in raw.iter().enumerate() {
			let Some(row) = value.as_object().map(Props) else {
				continue;
			};
			let Some(id) = row.str("id") else { continue };
			if !seen.insert(id) {
				continue;
			}
			map.indices.push(index);
			if s.multi {
				s.ids.push((id.to_owned(), button::disabled(row).is_some()));
			}
			let cells = row.obj("cells");
			for (col, width) in s.cols.iter().zip(&mut map.natural) {
				*width = (*width).max(cells.and_then(|c| c.0.get(&col.id)).map_or(0, cell_width));
			}
		}
		map
	});
	let row_count = map.indices.len();
	if let Some(empty_el) = s.empty_el {
		let empty = p.text("empty");
		if s.empty != empty {
			text::render(ui, empty_el, &empty);
			s.empty = empty;
		}
		ui.toggle_class(empty_el, "sf-hidden", row_count != 0 || s.empty.is_empty());
	}
	if source_changed {
		s.item_stride = stride;
		let stamp = stencil_hash::hash((epoch, stride.to_bits()));
		let selection = if s.pick {
			stencil_ui::ItemSelection::Widget
		} else {
			stencil_ui::ItemSelection::Stored
		};
		ui.sync_items(
			body,
			selection,
			map.indices.iter().map(|&i| {
				(stencil_hash::hash(raw[i]["id"].as_str().expect("indexed table row id")), stamp)
			}),
			|_, _| stride,
		);
	}
	ui.bind_item_rows(body, |doc, _, _, old| {
		old.unwrap_or_else(|| TableFrame::row(doc, "sf-tbl-row"))
	});
	// The engine owns row identity, order, held selection endpoints, and
	// release. Keep rich cell caches for surviving nodes, with no allocation on
	// a stable window.
	if !ui
		.children(body)
		.iter()
		.copied()
		.eq(s.rows.iter().map(|r| r.el))
	{
		let mut old: HashMap<NodeId, Row> = s.rows.drain(..).map(|r| (r.el, r)).collect();
		for at in 0..ui.children(body).len() {
			let el = ui.children(body)[at];
			let Some(i) = ui.item_index(body, el) else {
				continue;
			};
			let id = raw[map.indices[i]]["id"]
				.as_str()
				.expect("indexed table row id");
			s.rows.push(
				old.remove(&el)
					.unwrap_or_else(|| new_row(ui, el, id, &s.cols, &s.shown, s.check)),
			);
		}
	}
	for drawn in &mut s.rows {
		let Some(index) = ui.item_index(body, drawn.el) else {
			continue;
		};
		let id = &drawn.id;
		let row = Props(
			raw[map.indices[index]]
				.as_object()
				.expect("indexed table row"),
		);
		let cells = row.obj("cells");
		ui.set_attr(
			drawn.el,
			"aria-rowindex",
			(index + 1 + usize::from(s.head.is_some())).to_string(),
		);
		ui.set_attr(drawn.el, "data-key", id.clone());
		ui.toggle_class(drawn.el, "last", index + 1 == row_count);
		let disabled = button::disabled(row);
		ui.toggle_class(drawn.el, "dis", disabled.is_some());
		match disabled {
			Some(_) => ui.set_attr(drawn.el, "aria-disabled", "true"),
			None => ui.remove_attr(drawn.el, "aria-disabled"),
		}
		match disabled
			.filter(|r| !r.is_empty())
			.or_else(|| row.str("title"))
		{
			Some(tip) => ui.set_attr(drawn.el, "title", tip.to_owned()),
			None => ui.remove_attr(drawn.el, "title"),
		}
		let sel = s.selected.as_deref() == Some(id.as_str());
		ui.toggle_class(drawn.el, "sel", sel);
		// A multi table's aria-selected follows its picks.
		if !s.multi {
			if s.pick || s.selected.is_some() {
				ui.set_attr(drawn.el, "aria-selected", if sel { "true" } else { "false" });
			} else {
				ui.remove_attr(drawn.el, "aria-selected");
			}
		}
		let menu = row.arr("menu").iter().filter_map(Value::as_str);
		if !drawn.menu.iter().map(String::as_str).eq(menu.clone()) {
			drawn.menu = menu.map(str::to_owned).collect();
		}
		ui.toggle_class(drawn.el, "sf-tbl-menu", !drawn.menu.is_empty());
		for (col, cell) in s.cols.iter().zip(&mut drawn.cells) {
			draw_cell(ui, cell, cells.and_then(|c| c.0.get(&col.id)));
		}
	}
	for i in ui.missing_item_texts(body) {
		let row = Props(raw[map.indices[i]].as_object().expect("indexed table row"));
		let cells = row.obj("cells");
		let text = s
			.cols
			.iter()
			.zip(&s.shown)
			.filter(|(_, shown)| **shown)
			.map(|(col, _)| {
				cells
					.and_then(|c| c.0.get(&col.id))
					.map_or_default(cell_text)
			})
			.collect::<Vec<_>>()
			.join("\n");
		ui.set_item_text(body, i, Rc::from(text), false);
	}
	paint_sort(ui, s);
	paint_picks(ui, s);
	ui.set_attr(grid, "aria-rowcount", (row_count + usize::from(s.head.is_some())).to_string());
	cx.st.track_items(body);
	m.fit = Some(FitWhen { box_size: true, items: Some(body), ..FitWhen::default() });
}

/// Builds a table's frame into its element `el`: the grid with its body and
/// `empty` line, and the hidden probe ([`fit`]). Returns the body.
fn build_table(ui: &mut Document, el: NodeId, s: &mut Table) -> NodeId {
	let TableFrame { root: grid, body } = TableFrame::mount(ui, el, "sf-tbl", "sf-tbl-body");
	s.grid = Some(grid);
	s.body = Some(body);
	let empty = ui.create(Tag::Div);
	ui.add_class(empty, "sf-tbl-empty");
	ui.add_class(empty, "sf-hidden");
	ui.append(grid, empty);
	s.empty_el = Some(empty);
	let probe = ui.create(Tag::Div);
	ui.add_class(probe, "sf-tbl-probe");
	ui.set_attr(probe, "aria-hidden", "true");
	let zeros = ui.create(Tag::Span);
	ui.append_text(zeros, &"0".repeat(PROBE));
	ui.append(probe, zeros);
	ui.append(el, probe);
	s.probe = Some(probe);
	s.zeros = Some(zeros);
	body
}

/// Mounts row `id`: its checkbox cell when `check`, then an empty cell per
/// column of `cols` (hidden where `shown` says so).
fn new_row(
	ui: &mut Document,
	el: NodeId,
	id: &str,
	cols: &[Col],
	shown: &[bool],
	check: bool,
) -> Row {
	let check = check.then(|| {
		let c = TableFrame::cell(ui, "sf-tbl-c", TableCellRole::Cell);
		ui.add_class(c, "c-check");
		ui.append(el, c);
		let b = checkbox(ui, c);
		ui.set_attr(b, "aria-label", tr!("data.select_named", id = id));
		b
	});
	let cells = cols
		.iter()
		.enumerate()
		.map(|(i, col)| {
			let c = TableFrame::cell(ui, "sf-tbl-c", TableCellRole::Cell);
			align_class(ui, c, &col.align);
			ui.toggle_class(c, "mono", col.mono);
			ui.toggle_class(c, "off", !shown.get(i).copied().unwrap_or(true));
			ui.append(el, c);
			Cell {
				el:    c,
				text:  c,
				spans: Vec::new(),
				cut:   None,
				shape: None,
				spark: None,
				meter: None,
			}
		})
		.collect();
	Row { id: id.to_owned(), el, cells, menu: Vec::new(), check }
}

/// Appends kit's checkbox look to `parent`, unchecked: `span.cbx(role=
/// checkbox) > span.cbx-box > [check, i.cbx-dash]` (a span: nodes never
/// take focus; the row or header click flips it).
fn checkbox(ui: &mut Document, parent: NodeId) -> NodeId {
	let root = part(ui, parent, "cbx");
	ui.set_attr(root, "role", "checkbox");
	ui.set_attr(root, "aria-checked", "false");
	let mark = part(ui, root, "cbx-box");
	ui.set_attr(mark, "aria-hidden", "true");
	chips::append_icon(ui, mark, Icon::Check);
	let dash = ui.create(Tag::I);
	ui.add_class(dash, "cbx-dash");
	ui.append(mark, dash);
	root
}

/// Draws checkbox `b` ([`checkbox`]) in `state`.
fn set_box(ui: &mut Document, b: NodeId, state: Tri) {
	ui.set_attr(b, "aria-checked", state.aria());
	ui.toggle_class(b, "on", state == Tri::On);
	ui.toggle_class(b, "mixed", state == Tri::Mixed);
}

/// Fills header cell `h` for `col`: its head; a sortable column's in
/// `span.sf-tbl-hw` with `span.sf-tbl-hl` (the label) and the arrow
/// `span.sf-tbl-sort` (down; `.asc` on the head turns it up).
fn draw_head(ui: &mut Document, h: NodeId, col: &Col) {
	if !col.sortable {
		text::render(ui, h, &col.head);
		return;
	}
	ui.add_class(h, "sortable");
	let wrap = part(ui, h, "sf-tbl-hw");
	let label = part(ui, wrap, "sf-tbl-hl");
	text::render(ui, label, &col.head);
	let arrow = part(ui, wrap, "sf-tbl-sort");
	ui.set_attr(arrow, "aria-hidden", "true");
	chips::append_icon(ui, arrow, Icon::ArrowDown);
}

/// The index of table `s`'s sorted column, if it has it.
fn sorted_col(s: &Table) -> Option<usize> {
	let (col, _) = s.sort.as_ref()?;
	s.cols.iter().position(|c| c.id == *col)
}

/// Draws table `s`'s sort: the sorted column's head `.sorted` (`.asc`
/// ascending) with `aria-sort` (`none` on the other sortable heads), and
/// its mounted cells `.sorted`.
fn paint_sort(ui: &mut Document, s: &Table) {
	let at = sorted_col(s);
	let asc = s.sort.as_ref().is_some_and(|(_, desc)| !desc);
	if let Some((_, heads)) = &s.head {
		for (i, (&h, col)) in heads.iter().zip(&s.cols).enumerate() {
			let on = at == Some(i);
			ui.toggle_class(h, "sorted", on);
			ui.toggle_class(h, "asc", on && asc);
			let aria = match (on, asc) {
				(true, true) => Some("ascending"),
				(true, false) => Some("descending"),
				_ => col.sortable.then_some("none"),
			};
			set_or_clear(ui, h, "aria-sort", aria);
		}
	}
	for row in &s.rows {
		for (i, cell) in row.cells.iter().enumerate() {
			ui.toggle_class(cell.el, "sorted", at == Some(i));
		}
	}
}

/// The header box's state: on when every enabled row is picked, mixed
/// while something else is (some rows, or picks the rows do not hold),
/// else off.
fn head_state(s: &Table) -> Tri {
	if s.picked.is_empty() {
		return Tri::Off;
	}
	let picked: HashSet<&str> = s.picked.iter().map(String::as_str).collect();
	let mut enabled = s.ids.iter().filter(|(_, dis)| !dis).peekable();
	if enabled.peek().is_some() && enabled.all(|(id, _)| picked.contains(id.as_str())) {
		Tri::On
	} else {
		Tri::Mixed
	}
}

/// Draws table `s`'s picks: each mounted row `.picked` with
/// `aria-selected` and its box, the header's tri-state box, and the
/// selection bar's count, shown while a `multi` table has picks.
fn paint_picks(ui: &mut Document, s: &Table) {
	for row in &s.rows {
		let on = s.multi && s.picked.contains(&row.id);
		ui.toggle_class(row.el, "picked", on);
		if s.multi {
			ui.set_attr(row.el, "aria-selected", if on { "true" } else { "false" });
		}
		if let Some(b) = row.check {
			set_box(ui, b, if on { Tri::On } else { Tri::Off });
		}
	}
	if let Some(b) = s.head_box {
		set_box(ui, b, head_state(s));
	}
	if let Some(bar) = &s.bar {
		let shown = s.multi && !s.picked.is_empty();
		ui.toggle_class(bar.el, "sf-hidden", !shown);
		if shown {
			ui.set_text(bar.count, &format!("{} selected", s.picked.len()));
		}
	}
}

/// Builds a `multi` table's selection bar ([`Bar`]) at the end of its
/// element `el`, hidden: Clear is a quiet button with an esc keycap (the
/// program owns the key).
fn build_bar(ui: &mut Document, el: NodeId) -> Bar {
	let bar = ui.create(Tag::Div);
	ui.add_class(bar, "sf-tbl-bar");
	ui.add_class(bar, "sf-hidden");
	ui.set_attr(bar, "role", "toolbar");
	ui.set_attr(bar, "aria-label", tr!("data.selection"));
	let count = part(ui, bar, "sf-tbl-count");
	ui.set_attr(count, "aria-live", "polite");
	let sep = part(ui, bar, "sf-tbl-sep");
	ui.set_attr(sep, "aria-hidden", "true");
	ui.append_text(sep, "·");
	let hint = part(ui, bar, "sf-tbl-hint");
	ui.add_class(sep, "sf-hidden");
	ui.add_class(hint, "sf-hidden");
	let acts = ui.create(Tag::Div);
	ui.add_class(acts, "sf-tbl-acts");
	ui.append(bar, acts);
	let clear = ui.create(Tag::Button);
	let clear_label = tr!("data.clear");
	let look = button::Look {
		text: &clear_label,
		keys: vec!["esc"],
		variant: "quiet",
		size: "sm",
		..button::Look::default()
	};
	button::draw(ui, clear, &look);
	ui.add_class(clear, "sf-tbl-clear");
	ui.set_attr(clear, "data-act", "clear");
	ui.set_attr(clear, "aria-label", tr!("data.clear_the_selection"));
	ui.append(bar, clear);
	ui.append(el, bar);
	Bar {
		el: bar,
		count,
		hint: (sep, hint),
		acts,
		drawn: view::KeyedDrawn::default(),
		said: Vec::new(),
	}
}

/// Patches `bar` to the table's `hint` and `bar` actions (sm buttons, each
/// `{act, text, icon, keys, variant, disabled, title}`).
fn draw_bar(ui: &mut Document, bar: &mut Bar, p: Props<'_>) {
	let hint = p.text("hint");
	if bar.said != hint {
		text::render(ui, bar.hint.1, &hint);
		ui.toggle_class(bar.hint.0, "sf-hidden", hint.is_empty());
		ui.toggle_class(bar.hint.1, "sf-hidden", hint.is_empty());
		bar.said = hint;
	}
	// By action: an unchanged button stays as it is (a press on it with
	// it), a changed one is redrawn in place.
	let acts = p
		.arr("bar")
		.iter()
		.filter(|act| act.is_object())
		.map(|act| {
			let id = act.get("act").and_then(Value::as_str).unwrap_or("click");
			(id.to_owned(), act.clone())
		});
	let due =
		view::keyed_children(ui, bar.acts, acts, &mut bar.drawn, |doc, _| doc.create(Tag::Button));
	for (btn, act) in due {
		let Some(a) = act.as_object().map(Props) else {
			continue;
		};
		let look = button::Look { size: "sm", ..button::Look::from_props(a) };
		button::draw(ui, btn, &look);
		ui.set_attr(btn, "data-act", a.str("act").unwrap_or("click").to_owned());
		let tip = button::tooltip(&look, a.str("title"), button::disabled(a));
		set_or_clear(ui, btn, "title", tip.as_deref());
	}
}

/// Sends `change` with table `id`'s picks as they now are.
fn send_picks(st: &mut State, id: &str, picked: &[String]) {
	st.event(json!({ "ev": "change", "id": id, "value": picked }));
}

/// A click on enabled row `item` of `multi` table `id`: toggles its pick
/// (with `range`, a shift-click, picks every enabled row from the last
/// clicked one to it), draws at once and sends `change`. Nothing on a
/// surface that does not listen.
fn pick_row(st: &mut State, ui: &mut Document, id: &str, item: &str, range: bool) {
	if !st.host.listens {
		return;
	}
	let Some(m) = st.nodes.get_mut(id) else {
		return;
	};
	let s = m.state::<Table>();
	let mode = if range {
		PickMode::Range
	} else {
		PickMode::Toggle
	};
	kit_table::pick_row(&mut s.picked, &mut s.anchor, &s.ids, &item.to_owned(), mode);
	paint_picks(ui, s);
	let picked = s.picked.clone();
	send_picks(st, id, &picked);
}

/// Header clicks on table `id`'s `grid`: the tri-state box picks every
/// enabled row, or none once all are; a sortable head sorts by its column
/// (the other way when it already does: ascending first) and sends
/// `{"ev":"action","act":"sort","value":{col, dir}}`. Tern never reorders
/// the rows; the program does. Nothing on a surface that does not listen.
fn head_handler(cx: &mut Cx<'_>, grid: NodeId, id: &str) {
	let id = id.to_owned();
	cx.on(grid, EventKind::Click, move |st: &mut State, ui, ev| {
		let Some(h) = ui
			.inclusive_ancestors(ev.target)
			.take_while(|&n| n != grid)
			.find(|&n| ui.has_class(n, "sf-tbl-h"))
		else {
			return;
		};
		if !st.host.listens {
			return;
		}
		let Some(m) = st.nodes.get_mut(&id) else {
			return;
		};
		let s = m.state::<Table>();
		if ui.has_class(h, "c-check") {
			ev.stop();
			if head_state(s) == Tri::On {
				s.picked.clear();
			} else {
				for (row, dis) in &s.ids {
					if !dis && !s.picked.contains(row) {
						s.picked.push(row.clone());
					}
				}
			}
			paint_picks(ui, s);
			let picked = s.picked.clone();
			send_picks(st, &id, &picked);
			return;
		}
		if !ui.has_class(h, "sortable") {
			return;
		}
		let Some(col) = ui
			.attr(h, "data-col")
			.and_then(|v| v.text())
			.map(|v| v.into_owned())
		else {
			return;
		};
		ev.stop();
		let Some(index) = s.cols.iter().position(|column| column.id == col) else {
			return;
		};
		let mut source = SurfaceTableSource(s);
		let desc = matches!(
			source.query(),
			Some(QueryChange::Sort { col, descending: false, .. }) if col == index
		);
		source.submit(Some(QueryChange::Sort {
			col:        index,
			descending: desc,
			add:        false,
		}));
		paint_sort(ui, s);
		let dir = if desc { "desc" } else { "asc" };
		st.event(json!({
			"ev": "action", "id": id, "act": "sort", "value": { "col": col, "dir": dir },
		}));
	});
}

/// Clicks on table `id`'s selection bar: an action button sends
/// `{"ev":"action","act":<act>,"value":[picked ids]}`, Clear unpicks every
/// row and sends `change` to none. Pointer-only: a press leaves focus where
/// it is. Nothing on a surface that does not listen.
fn bar_handlers(cx: &mut Cx<'_>, bar: NodeId, id: &str) {
	cx.on(bar, EventKind::PointerDown, move |_: &mut State, ui, ev| {
		if ev.button == PointerButton::Primary && bar_button(ui, bar, ev.target).is_some() {
			ev.keep_focus();
		}
	});
	let id = id.to_owned();
	cx.on(bar, EventKind::Click, move |st: &mut State, ui, ev| {
		let Some(btn) = bar_button(ui, bar, ev.target) else {
			return;
		};
		ev.stop();
		if !st.host.listens || ui.has_class(btn, "disabled") || ui.has_class(btn, "busy") {
			return;
		}
		let Some(m) = st.nodes.get_mut(&id) else {
			return;
		};
		let s = m.state::<Table>();
		if ui.has_class(btn, "sf-tbl-clear") {
			s.picked.clear();
			s.anchor = None;
			paint_picks(ui, s);
			send_picks(st, &id, &[]);
			return;
		}
		let Some(act) = ui
			.attr(btn, "data-act")
			.and_then(|v| v.text())
			.map(|v| v.into_owned())
		else {
			return;
		};
		let picked = s.picked.clone();
		st.event(json!({ "ev": "action", "id": id, "act": act, "value": picked }));
	});
}

/// The button of selection bar `bar` that `target` is in.
fn bar_button(ui: &Document, bar: NodeId, target: NodeId) -> Option<NodeId> {
	ui.inclusive_ancestors(target)
		.take_while(|&n| n != bar)
		.find(|&n| ui.has_class(n, "sf-button"))
}

/// Empties `cell` for another shape: its children, shape classes and
/// tooltip go.
fn clear_cell(ui: &mut Document, cell: &mut Cell) {
	for child in ui.children(cell.el).to_vec() {
		ui.remove(child);
	}
	for class in SHAPES {
		ui.remove_class(cell.el, class);
	}
	ui.remove_attr(cell.el, "title");
	cell.text = cell.el;
	cell.spans.clear();
	cell.cut = None;
	cell.shape = None;
	cell.spark = None;
	cell.meter = None;
}

/// Appends a `span.<class>` to `parent`.
fn part(ui: &mut Document, parent: NodeId, class: &str) -> NodeId {
	let el = ui.create(Tag::Span);
	ui.add_class(el, class);
	ui.append(parent, el);
	el
}

/// Sets or clears attribute `name` of `el`.
fn set_or_clear(ui: &mut Document, el: NodeId, name: &str, value: Option<&str>) {
	match value {
		Some(v) => ui.set_attr(el, name, v.to_owned()),
		None => ui.remove_attr(el, name),
	}
}

/// Shows cell `value` in `cell`: a meter bar, a shape or spans, patching
/// only what changed (a spark's bars refill in place, so a live series only
/// grows its new bars).
fn draw_cell(ui: &mut Document, cell: &mut Cell, value: Option<&Value>) {
	if let Some(next) = value.and_then(CellMeter::parse) {
		draw_meter(ui, cell, next);
		return;
	}
	let (shape, spans) = value.map_or_else(|| (None, Vec::new()), Shape::parse);
	if cell.meter.is_none() && cell.shape == shape {
		if cell.spans != spans {
			text::render(ui, cell.text, &spans);
			cell.spans = spans;
			cell.cut = None;
		}
		return;
	}
	if let (
		Some(Shape::Spark { values, tone, range, title }),
		Some(Shape::Spark { .. }),
		Some(chart),
	) = (&shape, &cell.shape, cell.spark)
	{
		draw_spark(ui, chart, values, tone.as_deref(), *range, title.as_deref());
		cell.shape = shape;
		return;
	}
	clear_cell(ui, cell);
	match &shape {
		None => text::render(ui, cell.el, &spans),
		Some(Shape::Text { icon, dot, tone, title }) => {
			ui.add_class(cell.el, "c-text");
			if let Some(dot) = dot {
				let d = part(ui, cell.el, "sf-tbl-dot");
				ui.set_attr(d, "data-tone", dot.clone());
				ui.set_attr(d, "aria-hidden", "true");
			} else if let Some(icon) = *icon {
				let ic = part(ui, cell.el, "sf-tbl-ic");
				set_or_clear(ui, ic, "data-tone", tone.as_deref());
				chips::append_icon(ui, ic, icon);
				files::mark_entry(ui, ic, Some(icon));
			}
			let t = part(ui, cell.el, "sf-tbl-t");
			text::render(ui, t, &spans);
			cell.text = t;
			set_or_clear(ui, cell.el, "title", title.as_deref());
		},
		Some(Shape::Badge { text, tone, title }) => {
			ui.add_class(cell.el, "c-badge");
			let b = part(ui, cell.el, "sf-badge");
			ui.set_text(b, text);
			set_or_clear(ui, b, "data-tone", tone.as_deref());
			set_or_clear(ui, b, "title", title.as_deref());
		},
		Some(Shape::Button(b)) => {
			ui.add_class(cell.el, "c-btn");
			let p = Props(b);
			let look = button::Look { size: "sm", ..button::Look::from_props(p) };
			let btn = ui.create(Tag::Button);
			button::draw(ui, btn, &look);
			ui.set_attr(btn, "data-act", p.str("act").unwrap_or("click").to_owned());
			let tip = button::tooltip(&look, p.str("title"), button::disabled(p));
			set_or_clear(ui, btn, "title", tip.as_deref());
			ui.append(cell.el, btn);
		},
		Some(Shape::Spark { values, tone, range, title }) => {
			ui.add_class(cell.el, "c-spark");
			let chart = ui.create(Tag::Div);
			ui.add_class(chart, "sf-chart");
			ui.set_attr(chart, "data-kind", "spark");
			ui.set_attr(chart, "data-size", "sm");
			ui.append(cell.el, chart);
			draw_spark(ui, chart, values, tone.as_deref(), *range, title.as_deref());
			cell.spark = Some(chart);
		},
	}
	cell.shape = shape;
	cell.spans = spans;
}

/// Shows spark `values` in `chart` (a cell's `div.sf-chart[data-kind=spark]`)
/// over `range`, refilling its `div.bars` in place.
fn draw_spark(
	ui: &mut Document,
	chart: NodeId,
	values: &[Value],
	tone: Option<&str>,
	range: (Option<f64>, Option<f64>),
	title: Option<&str>,
) {
	let bars = ui.children(chart).first().copied().unwrap_or_else(|| {
		let bars = ui.create(Tag::Div);
		ui.add_class(bars, "bars");
		ui.append(chart, bars);
		bars
	});
	chart::series(ui, bars, values, &[], range);
	set_or_clear(ui, chart, "data-tone", tone);
	set_or_clear(ui, chart, "title", title);
	if let Some(title) = title {
		ui.set_attr(chart, "role", "img");
		ui.set_attr(chart, "aria-label", title.to_owned());
		ui.remove_attr(chart, "aria-hidden");
	} else {
		ui.remove_attr(chart, "role");
		ui.remove_attr(chart, "aria-label");
		ui.set_attr(chart, "aria-hidden", "true");
	}
}

/// The button cell `target` is in, inside `row`.
fn button_at(ui: &Document, row: NodeId, target: NodeId) -> Option<NodeId> {
	ui.inclusive_ancestors(target)
		.take_while(|&n| n != row)
		.find(|&n| ui.has_class(n, "sf-button"))
}

/// Row-scoped pointer handling on table `id`'s `body` (rows are data, not
/// nodes, so their events are actions on the table naming the row as
/// `item`): a click on a row of a `selectable` table (its element `table`)
/// selects it, a double click activates it, a button cell sends its `act`
/// without selecting, and a right-click lists the row's `menu` and Copy row.
/// A disabled row takes none of them.
fn row_handlers(cx: &mut Cx<'_>, table: NodeId, body: NodeId, id: &str) {
	for (kind, act) in [(EventKind::Click, "select"), (EventKind::DblClick, "activate")] {
		let id = id.to_owned();
		cx.on(body, kind, move |st: &mut State, ui, ev| {
			let Some((row, item)) = TableFrame::hit_row(ui, body, ev.target, "sf-tbl-row", "data-key")
			else {
				return;
			};
			if ui.has_class(row, "dis") {
				return;
			}
			if let Some(btn) = button_at(ui, row, ev.target) {
				ev.stop();
				let live = !ui.has_class(btn, "disabled") && !ui.has_class(btn, "busy");
				let sends = ui
					.attr(btn, "data-act")
					.and_then(|v| v.text())
					.map(|v| v.into_owned());
				if act == "select"
					&& live
					&& let Some(sends) = sends
				{
					view::run_item_action(st, ui, &id, &item, &sends, ev);
				}
				return;
			}
			if st.link_click(ui, ev).is_some() || view::click_selected(ui) {
				return;
			}
			// A `multi` table's click picks (the second of a double click
			// leaves the pick to the first), then selects as well when
			// `selectable`.
			if act == "select" && ui.has_class(table, "multi") && ev.clicks < 2 {
				ev.stop();
				pick_row(st, ui, &id, &item, ev.mods.shift);
			}
			if !ui.has_class(table, "selectable") {
				return;
			}
			ev.stop();
			view::run_item_action(st, ui, &id, &item, act, ev);
		});
	}
	let id = id.to_owned();
	cx.on(body, EventKind::PointerDown, move |st: &mut State, ui, ev| {
		let Some((row, item)) = TableFrame::hit_row(ui, body, ev.target, "sf-tbl-row", "data-key")
		else {
			return;
		};
		if ev.button == PointerButton::Primary {
			// Pointer-only, as the `button` kind: a press leaves focus where it
			// is.
			if button_at(ui, row, ev.target).is_some() {
				ev.keep_focus();
			}
			return;
		}
		if ev.button != PointerButton::Secondary || ui.has_class(row, "dis") {
			return;
		}
		let Some(items) = st
			.nodes
			.get(&id)
			.and_then(|m| m.get::<Table>())
			.and_then(|t| t.rows.iter().find(|r| r.id == item))
			.filter(|r| !r.menu.is_empty())
			.map(|r| view::menu_items(&r.menu, &tr!("data.copy_row")))
		else {
			return;
		};
		ev.stop();
		st.out.push(Output::Haptic(crate::Haptic::Medium));
		st.out.push(Output::Menu {
			node: id.clone(),
			item: Some(item),
			x: ev.x,
			y: ev.y,
			items,
			from: None,
		});
	});
}

/// Row `item` of table `node` as text: its cells in column order,
/// tab-separated ([`cell_text`]); `None` without such a row.
pub fn row_text(node: &Node, item: &str) -> Option<String> {
	let p = Props(node.props());
	let row = p
		.arr("rows")
		.iter()
		.filter_map(|r| r.as_object().map(Props))
		.find(|r| r.str("id") == Some(item))?;
	let cells = row.obj("cells");
	let texts: Vec<String> = p
		.arr("cols")
		.iter()
		.filter_map(|c| c.get("id")?.as_str())
		.map(|col| cells.and_then(|c| c.get(col)).map_or_default(cell_text))
		.collect();
	Some(texts.join("\t"))
}

/// The drawn row of data node `node` (a `kv`, `table` or `tree`) holding
/// find occurrence `nth` of `query`, counted as [`searchable_rows`] counts
/// them, and the occurrence's number within it, scrolled into view inside
/// `main` (the pane around it is the host's to scroll); `Err` with where the
/// row will be (viewport px) while it is not mounted, its container scrolled to
/// bring it in when it scrolls inside `main`. `None` when every row is
/// drawn (an inline `kv`) or no row holds the occurrence.
pub(crate) fn reveal_hit(
	cx: &mut Cx<'_>,
	node: &Node,
	m: &Mounted,
	query: &Query,
	nth: usize,
) -> Option<Result<(NodeId, usize), gfx::Rect>> {
	let rows = searchable_rows(node);
	let mut before = 0;
	let (row, nth) = rows.iter().enumerate().find_map(|(i, (_, text))| {
		let n = query.find_in(text).count();
		before += n;
		(nth < before).then_some((i, nth + n - before))
	})?;
	let (container, index) = match node.kind() {
		Kind::Kv if m.get::<Kv>()?.virt => (m.el, row),
		Kind::Table => {
			let s = m.get::<Table>()?;
			match row.checked_sub(1) {
				Some(index) => (s.body?, index),
				None => return s.head.as_ref().map(|&(head, _)| Ok((head, nth))),
			}
		},
		Kind::Tree => {
			let id = rows[row].0?;
			let visible = m.get::<Tree>()?.rows.get(cx.doc().node_epoch(node))?;
			(m.el, visible.iter().position(|r| r.id == id)?)
		},
		_ => return None,
	};
	let main = cx.st.regions[0];
	if let Some(el) = cx.ui.item_element(container, index) {
		cx.ui
			.scroll_into_view_within(el, main, ScrollBlock::Nearest);
		return Some(Ok((el, nth)));
	}
	cx.ui
		.reveal_item_within(container, index, main, ScrollBlock::Nearest);
	let top = cx.ui.item_top(container, index);
	let h = if index + 1 < cx.ui.items_len(container) {
		cx.ui.item_top(container, index + 1) - top
	} else {
		cx.st.text_line()
	};
	let r = cx.ui.rect(container).raw();
	Some(Err(gfx::Rect::from_origin_size(
		r.origin() + gfx::Vec2::new(0.0, top),
		gfx::Size::new(r.w, h.max(1.0)),
	)))
}

/// Width in cells from the wire ([`text::cells`]: a wide character takes
/// two), without allocating styled spans or meter parts.
fn raw_width(value: &Value) -> usize {
	match value {
		Value::String(s) => text::cells(s),
		Value::Array(spans) => spans
			.iter()
			.map(|span| match span {
				Value::String(s) => text::cells(s),
				Value::Object(o) => o
					.get("t")
					.and_then(Value::as_str)
					.map_or_default(text::cells),
				_ => 0,
			})
			.sum(),
		_ => 0,
	}
}

/// Estimated wrapped lines without allocating offscreen styled text.
#[expect(clippy::cast_precision_loss, reason = "text widths below 2^24")]
fn raw_lines(value: &Value, columns: f32) -> usize {
	let mut lines = 1;
	let mut width = 0usize;
	let mut add = |s: &str| {
		for c in s.chars() {
			if c == '\n' {
				lines += 1;
				width = 0;
			} else {
				width += 1;
				if width as f32 > columns {
					lines += 1;
					width = 1;
				}
			}
		}
	};
	match value {
		Value::String(s) => add(s),
		Value::Array(spans) => {
			for span in spans {
				if let Some(s) = span
					.as_str()
					.or_else(|| span.get("t").and_then(Value::as_str))
				{
					add(s);
				}
			}
		},
		_ => {},
	}
	lines
}

/// Natural width of cell `value` in cells, from the wire: a meter's or
/// spark's floor, a text cell's text after its mark, a badge's or button's
/// label with its chrome, else its text.
fn cell_width(value: &Value) -> usize {
	let Some(o) = value.as_object() else {
		return match value {
			Value::String(_) | Value::Array(_) => raw_width(value),
			_ => text::width(&fallback(value)),
		};
	};
	let shape = |key: &str| o.get(key).filter(|v| v.is_object());
	let label = |v: &Value| v.get("text").map_or(0, raw_width);
	if shape("meter").is_some() {
		METER_CELLS
	} else if shape("spark").is_some() {
		SPARK_CELLS
	} else if let Some(b) = shape("badge") {
		label(b) + BADGE_CELLS
	} else if let Some(b) = shape("button") {
		let icon = usize::from(b.get("icon").is_some());
		let keys = b.get("keys").and_then(Value::as_array).map_or(0, Vec::len);
		label(b) + BUTTON_CELLS + (icon + keys) * MARK_CELLS
	} else if let Some(t) = o.get("text") {
		let mark = o.get("icon").is_some() || o.get("dot").is_some();
		raw_width(t) + usize::from(mark) * MARK_CELLS
	} else {
		text::width(&fallback(value))
	}
}

/// Sets `ta-center` / `ta-end` on a cell for `align`.
fn align_class(ui: &mut Document, el: NodeId, align: &str) {
	ui.toggle_class(el, "ta-center", align == "center");
	ui.toggle_class(el, "ta-end", align == "end");
}

/// Cells a `grow` column keeps before other columns give up width.
const ELASTIC_CELLS: f32 = 24.0;

/// Characters in a table's advance probe.
const PROBE: usize = 32;

/// Hides low-priority columns that do not fit, sizes the tracks and cuts
/// `start`/`middle` cells to their column.
pub fn fit(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted) {
	match node.kind() {
		Kind::Kv => {
			kv(cx, node, m);
			return;
		},
		Kind::Tree | Kind::Json => {
			tree(cx, node, m, false);
			return;
		},
		Kind::Table => table(cx, node, m, false),
		_ => return,
	}
	let el = m.el;
	let cell = cx.env.cell.w;
	let zoom = cx.st.zoom;
	let pad = CELL_PAD * zoom;
	let available = cx.ui.box_size(el).w + pad;
	let epoch = cx.doc().node_epoch(node);
	let ui = &mut *cx.ui;
	let s = m.state::<Table>();
	let Some(grid) = s.grid else { return };
	let map = s.map.get(epoch).expect("table prepared these rows");
	// The checkbox column is fixed; the data columns share the rest.
	let lead = if s.check { CHECK_TRACK * zoom } else { 0.0 };
	let available = available - lead;
	// The cells' text advance, not the grid's cell: a cell a hair under the
	// face's advance sizes a track that ellipsizes eight sha digits or a
	// five-digit PID.
	#[expect(clippy::cast_precision_loss, reason = "a small constant")]
	let cw = s
		.zeros
		.map(|z| ui.box_size(z).w / PROBE as f32)
		.filter(|w| *w > 0.0)
		.unwrap_or(cell)
		.max(1.0);
	// Whole pixels, rounded up: a track written to one decimal must not
	// fall a hair under its text. Heads are sans and measured as drawn.
	#[expect(clippy::cast_precision_loss, reason = "cell counts far below 2^24")]
	let natural: Vec<f32> = map
		.natural
		.iter()
		.enumerate()
		.map(|(i, &n)| {
			let head = s.measures.get(i).map_or_default(|&h| ui.box_size(h).w);
			(n as f32 * cw + pad).max(head).ceil()
		})
		.collect();
	let floor = ELASTIC_CELLS * cw + pad;
	let priorities: Vec<f64> = s.cols.iter().map(|c| c.priority).collect();
	let needs: Vec<f32> = natural
		.iter()
		.zip(&s.cols)
		.map(|(&w, c)| needed_width(w, c.grow, floor))
		.collect();
	let shown = visible_columns(&needs, &priorities, available);
	if shown != s.shown {
		for (i, &on) in shown.iter().enumerate() {
			if s.shown.get(i) == Some(&on) {
				continue;
			}
			if let Some((_, heads)) = &s.head {
				ui.toggle_class(heads[i], "off", !on);
			}
			for row in &s.rows {
				ui.toggle_class(row.cells[i].el, "off", !on);
			}
		}
		s.shown.clone_from(&shown);
	}
	let idx: Vec<usize> = (0..shown.len()).filter(|&i| shown[i]).collect();
	let nat: Vec<f32> = idx.iter().map(|&i| natural[i]).collect();
	let grow: Vec<f64> = idx.iter().map(|&i| s.cols[i].grow).collect();
	let tracks = track_widths(&nat, &grow, available, floor);
	let template: Vec<TrackSize> = s
		.check
		.then_some(lead)
		.iter()
		.chain(&tracks)
		.map(|w| TrackSize::Length(Length::Px(w / zoom)))
		.collect();
	if template != s.template {
		ui.set_style(
			grid,
			InlineStyle::new()
				.with(P::GridTemplateColumns, CssValue::GridTracks(template.clone().into())),
		);
		s.template = template;
	}
	for (&i, &w) in idx.iter().zip(&tracks) {
		let mode = s.cols[i].truncate;
		if mode == Truncate::End {
			continue;
		}
		#[expect(
			clippy::cast_possible_truncation,
			clippy::cast_sign_loss,
			reason = "non-negative, small"
		)]
		let room = ((w - pad).max(0.0) / cw + 0.01).floor() as usize;
		for row in &mut s.rows {
			let cell = &mut row.cells[i];
			let room = room.saturating_sub(cell.shape.as_ref().map_or(0, Shape::lead));
			let cut = (text::width(&cell.spans) > room).then_some(room);
			if cut == cell.cut {
				continue;
			}
			let spans = match cut {
				Some(room) => text::truncate(&cell.spans, room, mode),
				None => cell.spans.clone(),
			};
			text::render(ui, cell.text, &spans);
			cell.cut = cut;
		}
	}
	// A newly selected row comes into view, but only while the table shows: a
	// selection set from elsewhere (a control in another panel) leaves a
	// table scrolled out of sight alone instead of pulling the pane back to
	// it. A scroller inside `main` moves (a screen surface's `main`); the
	// pane around it is the host's, asked to scroll to the row.
	let main = cx.st.regions[0];
	if std::mem::take(&mut s.reveal)
		&& let (Some(body), Some(sel)) = (s.body, s.selected.as_deref())
		&& in_sight(ui, el, main)
	{
		let raw = Props(node.props()).arr("rows");
		let at = map
			.indices
			.iter()
			.position(|&i| raw[i].get("id").and_then(Value::as_str) == Some(sel));
		if let Some(at) = at
			&& !ui.reveal_item_within(body, at, main, ScrollBlock::Nearest)
		{
			let top = ui.offset_in(body, el)[1] + ui.item_top(body, at);
			let h = ui.item_extent(body, at).px.max(1.0);
			cx.st.out.push(Output::Reveal {
				id:   node.id().to_owned(),
				span: Some((top, h)),
				at:   RevealAt::Nearest,
			});
		}
	}
}

/// Whether some of `el` shows: its box meets both its region's (`main`, the
/// scroller of a screen surface) and the window's.
fn in_sight(ui: &mut Document, el: NodeId, main: NodeId) -> bool {
	let own = ui.rect(el).raw();
	let root = ui.root();
	[ui.rect(main).raw(), ui.rect(root).raw()]
		.into_iter()
		.all(|r| own.y < r.y + r.h && r.y < own.y + own.h && own.x < r.x + r.w && r.x < own.x + own.w)
}

// ---------------------------------------------------------------- tree

/// A drawn `tree`.
#[derive(Default)]
struct Tree {
	/// Items mounted, by item id.
	items:  HashMap<String, Item>,
	/// Local open state by item id (the user's chevron clicks).
	open:   HashMap<String, bool>,
	/// Program open props persist independently of the mounted rows.
	props:  HashMap<String, Option<bool>>,
	/// Cheap visible-preorder metadata, rebuilt only on source/disclosure
	/// changes.
	rows:   Derived<Vec<TreeRow>>,
	/// Stride used for the last projected revision.
	stride: f32,
	/// A `json` node's items ([`json::items`]) and the version they are of.
	json:   Derived<Rc<[Value]>>,
}

/// One drawn tree item.
struct Item {
	/// Shared disclosure row and content slots.
	view:   DisclosureRow,
	/// Label spans drawn.
	label:  Vec<Span>,
	/// Icon name drawn.
	icon:   Option<String>,
	/// Depth drawn.
	depth:  usize,
	/// Whether it has children.
	parent: bool,
	/// Whether it shows open.
	open:   bool,
}

/// Draws a `tree` (or a `json` value as one), reconciling items by id.
fn tree(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, first: bool) {
	let el = m.el;
	let is_json = node.kind() == Kind::Json;
	if first {
		cx.ui.set_attr(el, "role", "tree");
		cx.ui.add_class(el, "windowed");
		if is_json {
			cx.ui.add_class(el, "sf-tree");
		}
		let tree_id = node.id().to_owned();
		// A tree turns on its chevrons, a JSON value on its whole rows.
		let target = if is_json { "sf-tree-row" } else { "sf-tree-tw" };
		cx.on(el, EventKind::Click, move |st: &mut State, ui, ev| {
			let hit = ui
				.inclusive_ancestors(ev.target)
				.find(|&n| ui.has_class(n, target));
			let Some(key) = hit
				.and_then(|n| ui.attr(n, "data-key"))
				.and_then(|v| v.text())
				.map(|v| v.into_owned())
			else {
				return;
			};
			let Some(m) = st.nodes.get_mut(&tree_id) else {
				return;
			};
			let t = m.state::<Tree>();
			let Some(item) = t.items.get_mut(&key).filter(|i| i.parent) else {
				return;
			};
			let open = !item.open;
			show_open(ui, item, open);
			t.open.insert(key.clone(), open);
			t.rows.clear();
			ev.stop();
			if !is_json {
				st.event(json!({ "ev": "toggle", "id": tree_id, "key": key, "collapsed": !open }));
			}
			// The rows below the toggled one change: draw them again.
			st.refit.push(tree_id.clone());
			st.dirty = true;
			st.folded(ui, &tree_id, open);
		});
	}
	// A tree follows the region's line; a `json` value stays mono, on the
	// terminal's.
	let line = if is_json {
		cx.st.css(cx.st.line)
	} else {
		cx.st.line_css()
	};
	let stride = line + 6.0;
	let zoom = cx.st.zoom;
	let epoch = cx.doc().node_epoch(node);
	let ui = &mut *cx.ui;
	let t = m.state::<Tree>();
	let p = Props(node.props());
	let items = is_json.then(|| {
		Rc::clone(t.json.update(epoch, |_| {
			let open = p.num("open").map_or_default(|n| n.max(0.0) as usize);
			json::items(p.get("value").unwrap_or(&Value::Null), open).into()
		}))
	});
	let source = items.as_deref().unwrap_or_else(|| p.arr("nodes"));
	let projected = t.rows.get(epoch).is_none();
	if projected {
		let mut seen = HashSet::default();
		let mut rows = Vec::new();
		tree_rows(source, 0, true, t, &mut seen, &mut Vec::new(), &mut rows);
		t.open.retain(|id, _| seen.contains(id.as_str()));
		t.props.retain(|id, _| seen.contains(id.as_str()));
		t.rows.set(epoch, rows);
	}
	let rows = t.rows.get(epoch).expect("projected this tree");
	if projected || t.stride != stride * zoom {
		t.stride = stride * zoom;
		let stamp = stencil_hash::hash((epoch, t.stride.to_bits()));
		ui.sync_items(
			el,
			stencil_ui::ItemSelection::Stored,
			rows.iter().map(|r| (stencil_hash::hash(&r.id), stamp)),
			|_, _| t.stride,
		);
	}
	let range = ui.wanted_items(el);
	let band = ui.item_band(el, range.clone());
	let mut roots = Vec::with_capacity(range.len());
	let mut mounted = HashSet::default();
	for i in band.indices() {
		let row = &rows[i];
		let Some(p) = tree_props(source, &row.path) else {
			continue;
		};
		let id = row.id.as_str();
		mounted.insert(id.to_owned());
		let item = t
			.items
			.entry(id.to_owned())
			.or_insert_with(|| new_item(ui, id));
		draw_item(ui, item, p, row.depth, row.parent, row.open);
		ui.set_attr(item.view.node, "aria-posinset", row.position.to_string());
		ui.set_attr(item.view.node, "aria-setsize", row.siblings.to_string());
		roots.push(item.view.node);
	}
	t.items.retain(|id, item| {
		let keep = mounted.contains(id);
		if !keep {
			ui.remove(item.view.node);
		}
		keep
	});
	band.place(ui, &roots);
	for i in ui.missing_item_texts(el) {
		let text =
			tree_props(source, &rows[i].path).map_or_default(|p| text::plain(&p.text("label")));
		ui.set_item_text(el, i, Rc::from(text), false);
	}
	cx.st.track_items(el);
	m.fit = Some(FitWhen { items: Some(el), ..FitWhen::default() });
}

/// Source paths and disclosure metadata; rich labels/icons are read only on
/// mount.
struct TreeRow {
	id:       String,
	path:     Vec<usize>,
	depth:    usize,
	parent:   bool,
	open:     bool,
	position: usize,
	siblings: usize,
}

/// Visible preorder with stable program/local disclosure state, including
/// reconciliation of changed props on descendants that are currently shut.
fn tree_rows<'a>(
	nodes: &'a [Value],
	depth: usize,
	visible: bool,
	t: &mut Tree,
	seen: &mut HashSet<&'a str>,
	path: &mut Vec<usize>,
	rows: &mut Vec<TreeRow>,
) {
	let mut sibling_ids = HashSet::default();
	let siblings = nodes
		.iter()
		.filter_map(|v| v.as_object()?.get("id")?.as_str())
		.filter(|id| !seen.contains(*id) && sibling_ids.insert(*id))
		.count();
	let mut position = 0;
	for (index, value) in nodes.iter().enumerate() {
		let Some(p) = value.as_object().map(Props) else {
			continue;
		};
		let Some(id) = p.str("id") else { continue };
		if !seen.insert(id) {
			continue;
		}
		position += 1;
		let prop = p.bool("open");
		if t.props.get(id) != Some(&prop) {
			t.open.remove(id);
			t.props.insert(id.to_owned(), prop);
		}
		let open = t
			.open
			.get(id)
			.copied()
			.unwrap_or_else(|| prop.unwrap_or(false));
		let children = p.arr("children");
		let before = seen.len();
		let row_index = rows.len();
		path.push(index);
		if visible {
			rows.push(TreeRow {
				id: id.to_owned(),
				path: path.clone(),
				depth,
				parent: false,
				open,
				position,
				siblings,
			});
		}
		tree_rows(children, depth + 1, visible && open, t, seen, path, rows);
		if visible {
			rows[row_index].parent = seen.len() > before;
		}
		path.pop();
	}
}

/// Resolves a cached source path without copying the node's rich content.
fn tree_props<'a>(mut nodes: &'a [Value], path: &[usize]) -> Option<Props<'a>> {
	for (depth, &index) in path.iter().enumerate() {
		let p = Props(nodes.get(index)?.as_object()?);
		if depth + 1 == path.len() {
			return Some(p);
		}
		nodes = p.arr("children");
	}
	None
}

/// Patches only a mounted item's rich label, icon and disclosure affordance.
fn draw_item(
	ui: &mut Document,
	item: &mut Item,
	p: Props<'_>,
	depth: usize,
	parent: bool,
	open: bool,
) {
	let label = p.text("label");
	if label != item.label {
		text::render(ui, item.view.label, &label);
		item.label = label;
	}
	let icon = p.str("icon");
	if icon != item.icon.as_deref() {
		let named = icon.and_then(icons::named);
		ui.toggle_class(item.view.icon, "sf-hidden", icon.is_none());
		chips::set_icon(ui, item.view.icon, named);
		files::mark_entry(ui, item.view.icon, named);
		item.icon = icon.map(str::to_owned);
	}
	if depth != item.depth {
		item.depth = depth;
		item.view.set_depth(ui, depth);
	}
	if parent != item.parent {
		item.parent = parent;
		item.view.set_parent(ui, parent, "sf-hidden");
	}
	if parent {
		show_open(ui, item, open);
	}
}

/// Mounts an empty tree item.
fn new_item(ui: &mut Document, id: &str) -> Item {
	let view = DisclosureRow::new(ui, id, &DisclosureClasses {
		node:   "sf-tree-node",
		row:    "sf-tree-row",
		toggle: "sf-tree-tw",
		icon:   "sf-tree-ic",
		label:  "sf-tree-lbl",
		group:  "sf-tree-kids",
		hidden: "sf-hidden",
	});
	chips::append_icon(ui, view.toggle, Icon::Chev);
	Item { view, label: Vec::new(), icon: None, depth: 0, parent: false, open: false }
}

/// Shows `item` open or closed: chevron, children, ARIA and tooltip.
fn show_open(ui: &mut Document, item: &mut Item, open: bool) {
	item.open = open;
	item.view.set_open(ui, open);
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn offscreen_widths_match_rich_spans_without_preparing_them() {
		let wire = json!([{"t": "αβ", "s": "b", "href": "https://example.test"}, " tail"]);
		assert_eq!(raw_width(&wire), text::width(&Span::parse(&wire)));
		assert_eq!(
			cell_width(&json!({"meter": {"parts": [{"value": 0.5, "label": "x"}]}})),
			METER_CELLS
		);
		assert_eq!(raw_lines(&json!(["abc", {"t": "def\nx"}]), 4.0), 3);
	}

	#[test]
	fn wide_keys_and_cells_are_measured_two_cells_a_character() {
		// `캐시 읽기` is five characters but nine cells: a key track or a
		// column sized by characters cut it or ran it into its value.
		let key = json!("캐시 읽기");
		assert_eq!(raw_width(&key), 9);
		let wire = json!([{"t": "한글", "s": "strong"}, " 모델"]);
		assert_eq!(raw_width(&wire), 9);
		assert_eq!(raw_width(&wire), text::width(&Span::parse(&wire)));
	}

	#[test]
	fn disclosure_state_outlives_row_windows_but_changed_program_props_win() {
		let nodes = json!([{"id": "root", "open": true, "children": [
			{"id": "branch", "open": false, "children": [{"id": "leaf", "label": "last"}]},
		]}]);
		let mut tree = Tree::default();
		let index = |tree: &mut Tree, nodes: &Value| {
			let mut rows = Vec::new();
			tree_rows(
				nodes.as_array().expect("nodes"),
				0,
				true,
				tree,
				&mut HashSet::default(),
				&mut Vec::new(),
				&mut rows,
			);
			rows
		};
		assert_eq!(index(&mut tree, &nodes).len(), 2);
		tree.open.insert("branch".into(), true);
		assert_eq!(index(&mut tree, &nodes).len(), 3, "an unchanged prop keeps local expansion");
		let mut changed = nodes;
		changed[0]["open"] = json!(false);
		changed[0]["children"][0]["open"] = json!(true);
		assert_eq!(index(&mut tree, &changed).len(), 1);
		assert!(
			!tree.open.contains_key("branch"),
			"even a shut ancestor reconciles descendant props"
		);
		changed[0]["open"] = json!(true);
		let rows = index(&mut tree, &changed);
		assert_eq!(rows.len(), 3);
		assert_eq!(
			tree_props(changed.as_array().expect("nodes"), &rows[2].path)
				.expect("real source node")
				.str("label"),
			Some("last")
		);
	}

	#[test]
	fn columns_that_fit_exactly_all_show() {
		assert_eq!(visible_columns(&[10.0, 20.0, 30.0], &[0.0, 0.0, 0.0], 60.0), [true, true, true]);
	}

	#[test]
	fn lowest_priority_hides_first_until_the_rest_fit() {
		// 100 over by 10: the priority-1 column goes, priority 2 stays.
		let shown = visible_columns(&[40.0, 30.0, 30.0], &[5.0, 1.0, 2.0], 90.0);
		assert_eq!(shown, [true, false, true]);
		// Over by more: priority 2 goes next.
		let shown = visible_columns(&[40.0, 30.0, 30.0], &[5.0, 1.0, 2.0], 45.0);
		assert_eq!(shown, [true, false, false]);
	}

	#[test]
	fn equal_priorities_hide_from_the_right() {
		let shown = visible_columns(&[20.0, 20.0, 20.0, 20.0], &[1.0, 1.0, 1.0, 1.0], 50.0);
		assert_eq!(shown, [true, true, false, false]);
		// A missing priority reads as 0, below explicit ones.
		let shown = visible_columns(&[20.0, 20.0, 20.0], &[3.0], 45.0);
		assert_eq!(shown, [true, true, false]);
	}

	#[test]
	fn the_highest_priority_column_stays_when_nothing_fits() {
		let shown = visible_columns(&[50.0, 50.0, 50.0], &[1.0, 3.0, 2.0], 10.0);
		assert_eq!(shown, [false, true, false]);
		assert_eq!(visible_columns(&[], &[], 0.0), Vec::<bool>::new());
	}

	#[test]
	fn spare_width_goes_to_grow_columns_and_overflow_shrinks_proportionally() {
		assert_eq!(track_widths(&[20.0, 30.0], &[0.0, 1.0], 100.0, 10.0), [20.0, 80.0]);
		assert_eq!(track_widths(&[20.0, 30.0], &[0.0, 0.0], 100.0, 10.0), [20.0, 30.0]);
		assert_eq!(track_widths(&[200.0], &[0.0], 100.0, 10.0), [100.0]);
	}

	#[test]
	fn a_long_grow_column_gives_way_before_its_neighbors_cut() {
		// `ps`: PID beside a long command keeps its width; the command cuts.
		assert_eq!(track_widths(&[40.0, 400.0], &[0.0, 1.0], 200.0, 100.0), [40.0, 160.0]);
		// Past the command's floor, the rest shrinks proportionally.
		assert_eq!(track_widths(&[100.0, 300.0], &[0.0, 1.0], 100.0, 100.0), [50.0, 50.0]);
		// Counting the command at its floor, the PID column stays shown.
		let needs = [needed_width(40.0, 0.0, 100.0), needed_width(400.0, 1.0, 100.0)];
		assert_eq!(visible_columns(&needs, &[3.0, 3.0], 200.0), [true, true]);
	}
}
