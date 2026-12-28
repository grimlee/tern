//! The Memory panel displays snapshot totals and GPU memory.
//!
//! It shows a snapshot's totals as cards (with the change since
//! the previous snapshot), the renderer's GPU memory (cards, bytes by kind
//! and the largest canvases by element), the per-tag table (sortable by any
//! column) and the detached subtrees.

use std::rc::Rc;

use stencil_i18n::tr;
use stencil_icons::Icon;
use stencil_ui::{Document, EventKind, ItemSelection, NodeId, Tag, css::Length, ui};

use super::{GpuSnapshot, Request, Snapshot};
use crate::{
	link::{Highlight, Request as Top, Tab},
	perf::{
		count,
		view::{bytes, el, set_hidden, text},
	},
	view::{FrontState, Hosts, with_front},
};

/// A per-tag table column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Col {
	/// The tag's name.
	Tag,
	/// Elements with it.
	Count,
	/// The change since the previous snapshot.
	Delta,
	/// Detached elements with it.
	Detached,
}

impl Col {
	/// Every column, in table order.
	const ALL: [Self; 4] = [Self::Tag, Self::Count, Self::Delta, Self::Detached];

	/// The header's label.
	fn label(self) -> std::borrow::Cow<'static, str> {
		match self {
			Self::Tag => tr!("memory.tag"),
			Self::Count => tr!("memory.count"),
			Self::Delta => "Δ".into(),
			Self::Detached => tr!("memory.detached"),
		}
	}

	/// The header's tooltip.
	fn sort_title(self) -> std::borrow::Cow<'static, str> {
		match self {
			Self::Tag => tr!("memory.sort_by_tag"),
			Self::Count => tr!("memory.sort_by_count"),
			Self::Delta => tr!("memory.sort_by_delta"),
			Self::Detached => tr!("memory.sort_by_detached"),
		}
	}

	/// The header's accessible name.
	fn name(self) -> std::borrow::Cow<'static, str> {
		match self {
			Self::Tag => tr!("memory.tag"),
			Self::Count => tr!("memory.count"),
			Self::Delta => tr!("memory.change_since_the_previous_snapshot"),
			Self::Detached => tr!("memory.detached"),
		}
	}
}

/// The shared per-tag table column declarations.
fn tag_columns<'a>(
	labels: &'a [std::borrow::Cow<'static, str>; 4],
) -> [stencil_kit::table::Column<'a>; 4] {
	std::array::from_fn(|i| stencil_kit::table::Column {
		label:    &labels[i],
		class:    "mem-c",
		width:    None,
		grow:     0.0,
		align:    stencil_kit::table::Align::Start,
		sortable: true,
	})
}

/// A summary card: the label, the value and its change.
struct Card {
	/// The value.
	value: NodeId,
	/// The change.
	delta: NodeId,
}

/// One per-tag row's cells.
#[derive(Clone, Copy)]
struct TagRow {
	/// Tag name, count bar, count, change, detached.
	cells: [NodeId; 5],
}

/// One detached subtree's row.
struct RootRow {
	/// The row.
	row:   NodeId,
	/// Description, text, size.
	cells: [NodeId; 3],
}

/// One GPU memory kind's row.
struct KindRow {
	/// The row.
	row:   NodeId,
	/// Kind, bytes bar, bytes, change.
	cells: [NodeId; 4],
}

/// One fragment canvas's row.
struct CanvasRow {
	/// The row.
	row:   NodeId,
	/// Element, details, bytes.
	cells: [NodeId; 3],
	/// The element it shows, which hovering highlights and clicking reveals.
	node:  Option<NodeId>,
}

/// The mounted Memory panel.
pub struct Panel {
	/// Its root element.
	pub root:    NodeId,
	/// The toolbar's status.
	status:      NodeId,
	/// The empty state.
	empty:       NodeId,
	/// The snapshot's body.
	body:        NodeId,
	/// Summary cards, in [`totals`] order.
	cards:       Vec<Card>,
	/// The GPU memory section (hidden without a renderer).
	gpu:         NodeId,
	/// Its heading.
	gpu_head:    NodeId,
	/// Its cards, in [`gpu_totals`] order.
	gpu_cards:   Vec<Card>,
	/// Bytes by kind.
	kind_list:   NodeId,
	/// Pooled kind rows.
	kind_rows:   Vec<KindRow>,
	/// The largest canvases' heading.
	canvas_head: NodeId,
	/// The largest canvases.
	canvas_list: NodeId,
	/// Pooled canvas rows.
	canvas_rows: Vec<CanvasRow>,
	/// The per-tag table's headers and column geometry.
	heads:       stencil_kit::Table,
	/// The per-tag table's virtual row container.
	tag_list:    NodeId,
	/// The detached list's heading count.
	roots_head:  NodeId,
	/// The detached list.
	root_list:   NodeId,
	/// Pooled detached rows.
	root_rows:   Vec<RootRow>,
	/// The column the table sorts by, and whether descending.
	sort:        (Col, bool),
	/// The model version last rendered.
	seen:        u64,
}

impl Panel {
	/// Mounts the panel into its host.
	pub fn mount(ui: &mut Document, hosts: &Hosts) -> Self {
		let host = hosts.panel(Tab::Memory);
		let [
			mut status,
			mut empty,
			mut body,
			mut cards_el,
			mut gpu,
			mut gpu_head,
			mut gpu_cards_el,
			mut kind_list,
			mut canvas_head,
			mut canvas_list,
			mut head,
			mut tag_list_el,
			mut roots_head,
			mut root_list,
		] = [NodeId::default(); 14];
		let root = ui!(retain ui, host =>
			<div class="dt-memory">
				<div class="dt-toolbar mem-bar" role="toolbar" aria-label={tr!("memory.memory")}>
					<button class="dt-tool" title={tr!("memory.take_snapshot_s", shortcut = stencil_kit::primary_chord("S"))} aria-label={tr!("memory.take_snapshot")}
						on:click={|doc, _| with_front(doc, |_, dt| dt.send(Top::Memory(Request::Snapshot)))}><i:database/></button>
					<button class="dt-tool" title={tr!("memory.clear_snapshots")} aria-label={tr!("memory.clear_snapshots")}
						on:click={|doc, _| with_front(doc, |_, dt| dt.send(Top::Memory(Request::Clear)))}><i:trash/></button>
					<span class="dt-sep" aria-hidden="true"/>
					<span ref={&mut status} class="mem-status" role="status"/>
				</div>
				<div ref={&mut empty} class="dt-empty mem-empty">
					<div class="mem-empty-in">
						<p class="mem-empty-t">{tr!("memory.no_snapshot_yet")}</p>
						<p class="mem-empty-d">{tr!("memory.a_snapshot_counts_the_document_s_nodes_listeners_images_and_stylesheets_finds_detached_subtrees_still_held_in_memory_and_breaks_down_what_the_renderer_holds_on_the_gpu")}</p>
						<button class="mem-take" title={tr!("memory.take_snapshot_s", shortcut = stencil_kit::primary_chord("S"))}
							on:click={|doc, _| with_front(doc, |_, dt| dt.send(Top::Memory(Request::Snapshot)))}>{tr!("memory.take_snapshot")}</button>
					</div>
				</div>
				<div ref={&mut body} class="mem-body" hidden="true">
					<section ref={&mut cards_el} class="mem-cards" aria-label={tr!("memory.totals")}/>
					<section ref={&mut gpu} class="mem-gpu" aria-label={tr!("memory.gpu_memory")}>
						<h3 ref={&mut gpu_head} class="mem-h">{tr!("memory.gpu_memory")}</h3>
						<div ref={&mut gpu_cards_el} class="mem-cards"/>
						<div class="mem-cols">
							<section class="mem-kinds" aria-label={tr!("memory.gpu_memory_by_kind")}>
								<h3 class="mem-h">{tr!("memory.by_kind")}</h3>
								<div ref={&mut kind_list} class="mem-list" role="list"/>
							</section>
							<section class="mem-roots" aria-label={tr!("memory.largest_canvases")}>
								<h3 ref={&mut canvas_head} class="mem-h">{tr!("memory.largest_canvases")}</h3>
								<div ref={&mut canvas_list} class="mem-list" role="list"/>
							</section>
						</div>
					</section>
					<div class="mem-cols">
						<section class="mem-tags" aria-label={tr!("memory.elements_by_tag")}>
							<div ref={&mut head} class="mem-row head"/>
							<div ref={&mut tag_list_el} class="mem-list" role="grid" aria-label={tr!("memory.elements_by_tag")}/>
						</section>
						<section class="mem-roots" aria-label={tr!("memory.detached_subtrees")}>
							<h3 ref={&mut roots_head} class="mem-h">{tr!("memory.detached_subtrees")}</h3>
							<div ref={&mut root_list} class="mem-list" role="list"/>
						</section>
					</div>
				</div>
			</div>
		);
		ui.on(root, EventKind::KeyDown, |doc, ev| {
			let cmd = ev.mods.primary;
			if cmd && matches!(ev.key, Some(stencil_ui::Key::Char('s' | 'S'))) {
				with_front(doc, |_, dt| dt.send(Top::Memory(Request::Snapshot)));
				ev.prevent();
				ev.stop();
			}
		});
		let cards = card_row(ui, cards_el, totals(&Snapshot::default()).map(|(label, ..)| label));
		let gpu_cards =
			card_row(ui, gpu_cards_el, gpu_totals(&GpuSnapshot::default()).map(|(label, ..)| label));
		ui.on(canvas_list, EventKind::PointerLeave, |doc, _| {
			with_front(doc, |_, dt| dt.send(Top::Highlight(None)));
		});
		let labels = Col::ALL.map(Col::label);
		let columns = tag_columns(&labels);
		let table = stencil_kit::Table::mount_pull_with(
			ui,
			head,
			tag_list_el,
			&columns,
			20.0,
			|doc, index, _| with_front(doc, |doc, dt| sort_by(doc, dt, Col::ALL[index])),
		);
		for (&head, col) in table.headers.iter().zip(Col::ALL) {
			ui.set_attr(head, "aria-label", col.name());
			ui.set_attr(head, "title", col.sort_title());
			ui.set_attr(head, "data-col", col.label());
		}
		let tag_list = table.body;
		ui.sync_items(tag_list, ItemSelection::Widget, [], |_, _| 20.0);
		let columns = table.columns.clone();
		ui.on_item_demand(tag_list, move |doc, body| {
			let Some(data) = doc.state::<Rc<TagData>>(body).cloned() else {
				return;
			};
			doc.bind_item_rows(body, |doc, index, _, old| {
				let row = old.unwrap_or_else(|| {
					let row = stencil_kit::rows::row(doc, "mem-row");
					stencil_kit::table::row(doc, row);
					let cells = std::array::from_fn(|i| {
						let c = el(doc, row, Tag::Span, if i == 1 { "mem-meter" } else { "mem-c" });
						if i == 1 {
							doc.set_attr(c, "aria-hidden", "true");
						} else {
							stencil_kit::table::cell(doc, c, columns[i.saturating_sub(1)]);
						}
						c
					});
					doc.set_state(row, TagRow { cells });
					row
				});
				let slot = *doc.state::<TagRow>(row).expect("bound tag row");
				fill_tag(doc, &slot, &data.rows[index], data.most);
				row
			});
		});
		let heads = table;
		Self {
			root,
			status,
			empty,
			body,
			cards,
			gpu,
			gpu_head,
			gpu_cards,
			kind_list,
			kind_rows: Vec::new(),
			canvas_head,
			canvas_list,
			canvas_rows: Vec::new(),
			heads,
			tag_list,
			roots_head,
			root_list,
			root_rows: Vec::new(),
			sort: (Col::Count, true),
			seen: u64::MAX,
		}
	}

	/// Renders what the agent published.
	pub(crate) fn render(ui: &mut Document, dt: &mut FrontState) {
		if dt.view().tab != Tab::Memory {
			return;
		}
		let version = dt.model().memory.version;
		if dt.panels.memory.seen == version {
			return;
		}
		dt.panels.memory.seen = version;
		let link = Rc::clone(&dt.link);
		let link = link.borrow();
		let model = &link.model.memory;
		dt.panels
			.memory
			.show(ui, model.current.as_ref(), model.previous.as_ref());
	}

	/// Shows `now` compared with `before`.
	fn show(&mut self, ui: &mut Document, now: Option<&Snapshot>, before: Option<&Snapshot>) {
		set_hidden(ui, self.empty, now.is_some());
		set_hidden(ui, self.body, now.is_none());
		let Some(now) = now else {
			ui.set_text(self.status, "");
			return;
		};
		let status = if let Some(before) = before {
			tr!("memory.snapshot_comparison", current = now.id, previous = before.id)
		} else {
			tr!("memory.snapshot", number = now.id)
		};
		ui.set_text(self.status, &status);
		fill_cards(ui, &self.cards, &totals(now), before.map(totals).as_ref());
		ui.toggle_class(self.cards[5].value, "warn", now.detached > 0);
		self.gpu(ui, now.gpu.as_ref(), before.and_then(|b| b.gpu.as_ref()));
		self.tags(ui, now, before);
		self.roots(ui, now);
	}

	/// The GPU memory section: `now` compared with `before`.
	fn gpu(&mut self, ui: &mut Document, now: Option<&GpuSnapshot>, before: Option<&GpuSnapshot>) {
		set_hidden(ui, self.gpu, now.is_none());
		let Some(now) = now else {
			return;
		};
		let counted = bytes(now.counted());
		let head = if let Some(device) = now.device {
			tr!("memory.gpu_device", device = bytes(device), counted = counted)
		} else {
			tr!("memory.gpu_counted", counted = counted)
		};
		ui.set_text(self.gpu_head, &head);
		fill_cards(ui, &self.gpu_cards, &gpu_totals(now), before.map(gpu_totals).as_ref());
		self.kinds(ui, now, before);
		self.canvases(ui, now);
	}

	/// Bytes by kind, most first.
	fn kinds(&mut self, ui: &mut Document, now: &GpuSnapshot, before: Option<&GpuSnapshot>) {
		let was = before.map(GpuSnapshot::kinds);
		let mut rows: Vec<_> = now
			.kinds()
			.iter()
			.enumerate()
			.filter(|(_, (_, b))| *b > 0)
			.map(|(i, &(kind, b))| {
				(tr!(kind), b, was.as_ref().map(|w| i128::from(b) - i128::from(w[i].1)))
			})
			.collect();
		rows.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
		// Last whatever its size: what the device holds beyond the count.
		let uncounted = rows.len();
		if let Some(rest) = now.uncounted().filter(|&b| b > 0) {
			let was = before.and_then(GpuSnapshot::uncounted);
			rows.push((
				tr!("memory.not_counted"),
				rest,
				was.map(|w| i128::from(rest) - i128::from(w)),
			));
		}
		let most = rows.iter().map(|r| r.1).max().unwrap_or(1).max(1);
		while self.kind_rows.len() < rows.len() {
			let row = el(ui, self.kind_list, Tag::Div, "mem-row");
			ui.add_class(row, "kind");
			ui.set_attr(row, "role", "listitem");
			let cells = std::array::from_fn(|i| {
				let cell = el(ui, row, Tag::Span, if i == 1 { "mem-meter" } else { "mem-c" });
				if i == 1 {
					ui.set_attr(cell, "aria-hidden", "true");
				}
				cell
			});
			self.kind_rows.push(KindRow { row, cells });
		}
		for (i, slot) in self.kind_rows.iter().enumerate() {
			let Some((kind, b, d)) = rows.get(i) else {
				set_hidden(ui, slot.row, true);
				continue;
			};
			set_hidden(ui, slot.row, false);
			ui.toggle_class(slot.row, "rest", i == uncounted);
			let (b, d) = (*b, *d);
			ui.set_text(slot.cells[0], kind);
			let width = b * 100 / most;
			ui.style(slot.cells[1])
				.var("--w", Length::Percent(width as f32));
			ui.set_text(slot.cells[2], &bytes(b));
			ui.set_text(slot.cells[3], &d.map_or_default(signed_bytes));
			ui.toggle_class(slot.cells[3], "up", d.is_some_and(|d| d > 0));
			ui.toggle_class(slot.cells[3], "down", d.is_some_and(|d| d < 0));
			ui.set_attr(slot.row, "aria-label", tr!("memory.kind_size", kind = kind, size = bytes(b)));
		}
	}

	/// The fragment canvases holding the most: each one's element, size,
	/// whether it shows, and what it holds.
	fn canvases(&mut self, ui: &mut Document, now: &GpuSnapshot) {
		let groups = now.shown.count + now.hidden.count;
		ui.set_text(
			self.canvas_head,
			&tr!("memory.largest_canvases_count", shown = now.largest.len(), total = count(groups)),
		);
		while self.canvas_rows.len() < now.largest.len() {
			let i = self.canvas_rows.len();
			let row = el(ui, self.canvas_list, Tag::Div, "mem-root");
			ui.add_class(row, "canvas");
			ui.set_attr(row, "role", "listitem");
			let cells = [
				el(ui, row, Tag::Span, "mem-rd"),
				el(ui, row, Tag::Span, "mem-rt"),
				el(ui, row, Tag::Span, "mem-rs"),
			];
			ui.on(row, EventKind::PointerEnter, move |doc, _| {
				with_front(doc, |_, dt| {
					let node = dt.panels.memory.canvas_rows.get(i).and_then(|r| r.node);
					dt.send(Top::Highlight(node.map(Highlight::Node)));
				});
			});
			ui.on(row, EventKind::Click, move |doc, _| {
				with_front(doc, |doc, dt| {
					if let Some(node) = dt.panels.memory.canvas_rows.get(i).and_then(|r| r.node) {
						dt.reveal_node(doc, node);
					}
				});
			});
			self.canvas_rows.push(CanvasRow { row, cells, node: None });
		}
		for (i, slot) in self.canvas_rows.iter_mut().enumerate() {
			let Some(c) = now.largest.get(i) else {
				set_hidden(ui, slot.row, true);
				slot.node = None;
				continue;
			};
			set_hidden(ui, slot.row, false);
			slot.node = c.node;
			let b = &c.bytes;
			let mut parts = vec![format!("{}×{}", c.px[0], c.px[1])];
			if c.windowed {
				parts.push(tr!("memory.windowed").into_owned());
			}
			if !c.on_screen {
				parts.push(tr!("memory.hidden").into_owned());
			}
			for (kind, n) in [
				(tr!("memory.canvas_frame"), b.frames),
				(tr!("memory.canvas_cache"), b.cache),
				(tr!("memory.canvas_pool"), b.pool),
				(tr!("memory.canvas_backdrops"), b.backdrops),
				(tr!("memory.canvas_data"), b.frame_data),
				(tr!("memory.canvas_msaa"), b.msaa),
			] {
				if n > 0 {
					parts.push(tr!("memory.kind_detail", kind = kind, size = bytes(n)));
				}
			}
			let details = parts.join(" · ");
			ui.set_text(slot.cells[0], &c.description);
			ui.set_text(slot.cells[1], &details);
			ui.set_text(slot.cells[2], &bytes(b.total()));
			ui.toggle_class(slot.row, "off", !c.on_screen);
			ui.toggle_class(slot.row, "link", c.node.is_some());
			ui.set_attr(slot.row, "title", details.clone());
			ui.set_attr(
				slot.row,
				"aria-label",
				tr!(
					"memory.canvas_details",
					canvas = &c.description,
					size = bytes(b.total()),
					details = &details
				),
			);
		}
	}

	/// The per-tag table, sorted.
	fn tags(&mut self, ui: &mut Document, now: &Snapshot, before: Option<&Snapshot>) {
		let delta = |tag: &str| {
			before.map(|b| {
				let n = i128::try_from(now.tag(tag)).unwrap_or(0);
				n - i128::try_from(b.tag(tag)).unwrap_or(0)
			})
		};
		let mut rows: Vec<(&str, usize, Option<i128>, usize)> = now
			.tags
			.iter()
			.map(|t| (t.tag.as_ref(), t.count, delta(&t.tag), t.detached))
			.collect();
		// Tags the previous snapshot had and this one has not.
		if let Some(before) = before {
			for t in &before.tags {
				if now.tag(&t.tag) == 0 {
					let gone = -i128::try_from(t.count).unwrap_or(0);
					rows.push((&t.tag, 0, Some(gone), 0));
				}
			}
		}
		let (col, desc) = self.sort;
		rows.sort_by(|a, b| {
			let order = match col {
				Col::Tag => a.0.cmp(b.0),
				Col::Count => a.1.cmp(&b.1),
				Col::Delta => a.2.unwrap_or(0).cmp(&b.2.unwrap_or(0)),
				Col::Detached => a.3.cmp(&b.3),
			};
			let order = if desc { order.reverse() } else { order };
			order.then(a.0.cmp(b.0))
		});
		let index = Col::ALL.iter().position(|&c| c == col).unwrap_or(0);
		let direction = if desc {
			stencil_kit::table::SortDirection::Descending
		} else {
			stencil_kit::table::SortDirection::Ascending
		};
		self.heads.set_sort(ui, Some((index, direction)));
		let most = rows.iter().map(|r| r.1).max().unwrap_or(1).max(1);
		ui.sync_items(
			self.tag_list,
			ItemSelection::Widget,
			rows.iter().map(|&(tag, n, delta, detached)| {
				(stencil_hash::hash(tag), stencil_hash::hash((n, delta, detached, most)))
			}),
			|_, _| 20.0,
		);
		ui.set_state(
			self.tag_list,
			Rc::new(TagData {
				most,
				rows: rows
					.into_iter()
					.map(|(tag, n, d, detached)| (tag.to_owned(), n, d, detached))
					.collect(),
			}),
		);
	}

	/// The detached subtrees' list.
	fn roots(&mut self, ui: &mut Document, now: &Snapshot) {
		let head = if now.root_count > now.roots.len() {
			tr!("memory.subtrees_capped", total = count(now.root_count), shown = now.roots.len())
		} else {
			tr!("memory.subtrees_count", total = count(now.root_count))
		};
		ui.set_text(self.roots_head, &head);
		while self.root_rows.len() < now.roots.len().max(1) {
			let row = el(ui, self.root_list, Tag::Div, "mem-root");
			ui.set_attr(row, "role", "listitem");
			let cells = [
				el(ui, row, Tag::Span, "mem-rd"),
				el(ui, row, Tag::Span, "mem-rt"),
				el(ui, row, Tag::Span, "mem-rs"),
			];
			self.root_rows.push(RootRow { row, cells });
		}
		for (i, slot) in self.root_rows.iter().enumerate() {
			if now.roots.is_empty() && i == 0 {
				set_hidden(ui, slot.row, false);
				ui.add_class(slot.row, "none");
				ui.set_text(slot.cells[0], &tr!("memory.no_detached"));
				ui.set_text(slot.cells[1], "");
				ui.set_text(slot.cells[2], "");
				continue;
			}
			ui.remove_class(slot.row, "none");
			let Some(root) = now.roots.get(i) else {
				set_hidden(ui, slot.row, true);
				continue;
			};
			set_hidden(ui, slot.row, false);
			ui.set_text(slot.cells[0], &root.description);
			ui.set_text(slot.cells[1], &root.text);
			let size = tr!("memory.node_count", nodes = root.size, shown = count(root.size));
			ui.set_text(slot.cells[2], &size);
			let label =
				tr!("memory.root_label", description = &root.description, size = size.as_str());
			ui.set_attr(slot.row, "aria-label", label);
		}
	}
}

/// Sorts the per-tag table by `col` (again: flips the direction).
fn sort_by(ui: &mut Document, dt: &mut FrontState, col: Col) {
	let p = &mut dt.panels.memory;
	p.sort = if p.sort.0 == col {
		(col, !p.sort.1)
	} else {
		(col, col != Col::Tag)
	};
	p.seen = u64::MAX;
	Panel::render(ui, dt);
}

/// A summary card per label in `labels`, appended to `parent`.
fn card_row<const N: usize>(
	ui: &mut Document,
	parent: NodeId,
	labels: [std::borrow::Cow<'static, str>; N],
) -> Vec<Card> {
	labels
		.iter()
		.map(|label| {
			let card = el(ui, parent, Tag::Div, "mem-card");
			text(ui, card, "mem-cl", label);
			let line = el(ui, card, Tag::Div, "mem-cv");
			let value = text(ui, line, "mem-v", "0");
			let delta = text(ui, line, "mem-d", "");
			Card { value, delta }
		})
		.collect()
}

/// Shows `now`'s values in `cards`, each with its change since `before`.
fn fill_cards<const N: usize>(
	ui: &mut Document,
	cards: &[Card],
	now: &[(std::borrow::Cow<'static, str>, u64, String); N],
	before: Option<&[(std::borrow::Cow<'static, str>, u64, String); N]>,
) {
	for (i, (card, (_, value, shown))) in cards.iter().zip(now).enumerate() {
		ui.set_text(card.value, shown);
		let delta = before.map(|p| i128::from(*value) - i128::from(p[i].1));
		ui.set_text(card.delta, &delta.map_or_default(signed));
		ui.toggle_class(card.delta, "up", delta.is_some_and(|d| d > 0));
		ui.toggle_class(card.delta, "down", delta.is_some_and(|d| d < 0));
	}
}

/// The GPU cards: label, value in bytes (for the change) and how it shows.
fn gpu_totals(g: &GpuSnapshot) -> [(std::borrow::Cow<'static, str>, u64, String); 7] {
	let b = |v: u64| (v, bytes(v));
	let canvases = |c: &stencil_ui::gfx::CanvasMemory| {
		(c.total(), tr!("memory.canvas_memory", size = bytes(c.total()), count = count(c.count)))
	};
	let rows = [
		(tr!("memory.device"), g.device.map_or_else(|| (0, "—".to_owned()), b)),
		(tr!("memory.counted"), b(g.counted())),
		(tr!("memory.on_screen_canvases"), canvases(&g.shown)),
		(tr!("memory.hidden_canvases"), canvases(&g.hidden)),
		(tr!("memory.window_canvas"), b(g.root.total() + g.scratch.total())),
		(tr!("memory.free_targets"), b(g.recycler)),
		(tr!("memory.glyphs_and_images"), b(g.glyphs + g.images + g.free_images)),
	];
	rows.map(|(label, (value, shown))| (label, value, shown))
}

/// The summary cards: label, value (for the change) and how it shows.
fn totals(s: &Snapshot) -> [(std::borrow::Cow<'static, str>, u64, String); 13] {
	let n = |v: usize| u64::try_from(v).unwrap_or(u64::MAX);
	let c = |v: usize| (n(v), count(v));
	let b = |v: u64| (v, bytes(v));
	let rows = [
		(tr!("memory.nodes"), c(s.nodes)),
		(tr!("memory.elements"), c(s.elements)),
		(tr!("memory.text_nodes"), c(s.texts)),
		(tr!("memory.pseudo_elements"), c(s.pseudo)),
		(tr!("memory.attached"), c(s.attached)),
		(tr!("memory.detached"), c(s.detached)),
		(
			tr!("memory.listeners"),
			(
				n(s.listeners),
				tr!(
					"memory.listener_count",
					listeners = count(s.listeners),
					elements = count(s.listening)
				),
			),
		),
		(tr!("memory.images"), c(s.images)),
		(tr!("memory.image_memory"), b(s.image_bytes)),
		(tr!("memory.stylesheets"), c(s.sheets)),
		(tr!("memory.rules"), c(s.rules)),
		(tr!("memory.css_source"), b(n(s.source_bytes))),
		(tr!("memory.keyframes"), c(s.keyframes)),
	];
	rows.map(|(label, (value, shown))| (label, value, shown))
}

/// A change in bytes with its sign (`+1.2 MB`, `−512 B`, `±0`).
fn signed_bytes(d: i128) -> String {
	signed_as(d, bytes)
}

struct TagData {
	rows: Vec<(String, usize, Option<i128>, usize)>,
	most: usize,
}

fn fill_tag(
	ui: &mut Document,
	slot: &TagRow,
	data: &(String, usize, Option<i128>, usize),
	most: usize,
) {
	let (tag, n, d, detached) = data;
	ui.set_text(slot.cells[0], tag);
	let width = n * 100 / most;
	ui.style(slot.cells[1])
		.var("--w", Length::Percent(width as f32));
	ui.set_text(slot.cells[2], &count(*n));
	ui.set_text(slot.cells[3], &d.map_or_default(signed));
	ui.toggle_class(slot.cells[3], "up", d.is_some_and(|d| d > 0));
	ui.toggle_class(slot.cells[3], "down", d.is_some_and(|d| d < 0));
	ui.set_text(
		slot.cells[4],
		&if *detached > 0 {
			count(*detached)
		} else {
			String::new()
		},
	);
}

/// A change with its sign (`+12`, `−3`, `0`).
fn signed(d: i128) -> String {
	signed_as(d, count)
}

/// A change with its sign, its size shown by `show`.
fn signed_as(d: i128, show: fn(u64) -> String) -> String {
	let size = show(u64::try_from(d.unsigned_abs()).unwrap_or(u64::MAX));
	match d {
		0 => "±0".to_owned(),
		d if d > 0 => format!("+{size}"),
		_ => format!("−{size}"),
	}
}
