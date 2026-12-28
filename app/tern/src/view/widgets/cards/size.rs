//! The Grid size widget's card: the focused terminal's columns × rows as
//! the headline, and what makes it that size.
//!
//! - A map of the tab drawn to its proportions: every pane of the split with
//!   its own columns × rows, the focused one tinted, ruled every ten cells,
//!   with the classic 80 × 24 outlined in its corner (and how far the grid
//!   clears it, or falls short, said under the map).
//! - The font the grid draws in (named in its own face), the text size with − /
//!   + / reset steppers (the ⌘− ⌘+ ⌘0 commands), the cell and the pane in px.
//! - In a split tab, a foot that zooms the pane to fill the tab, or back.
//!
//! An image or 3D model block in focus shows its own readout (zoom and
//! dimensions, primitives and vertices) instead; nothing focused that has
//! a grid says so.
//!
//! Everything comes from what the window already has (the session's
//! panes, the stage's measured cells and boxes, the settings): reading is
//! cheap, so it runs on every sync.

use stencil_i18n::tr;
use stencil_kit::Kbds;
use stencil_math::Size;
use stencil_ui::{
	Document, Event, NodeId,
	css::{BgSize, Length, Value},
	ui,
};
use tern_icons::Icon;

use super::{Card, Cx};
use crate::{layout::Rect, settings::DEFAULT_FONT, view::commands::Command, widgets::Builtin};

/// The map's widest box (px): the card's width less its padding.
const MAP_W: f32 = 272.0;
/// The map's tallest box (px); a taller tab narrows it instead.
const MAP_MAX_H: f32 = 124.0;
/// The map's shortest box (px).
const MAP_MIN_H: f32 = 64.0;
/// The gap a pane keeps from its neighbours on the map (px, each side).
const GAP: f32 = 1.5;
/// The size programs have assumed since the first video terminals:
/// columns, rows.
const CLASSIC: (u16, u16) = (80, 24);
/// Cells between the map's rules.
const RULE: f32 = 10.0;
/// The closest rules may come (px) before the map drops them.
const RULE_MIN: f32 = 4.0;
/// The smallest pane box (px, across and down) that names its size.
const LABEL_MIN: Size = Size::new(52.0, 20.0);

/// The Grid size widget's card.
pub fn card() -> Box<dyn Card> {
	Box::new(SizeCard::default())
}

/// What the card shows.
#[derive(Clone, Debug, Default, PartialEq)]
enum Model {
	/// Nothing in focus with a grid or a readout.
	#[default]
	None,
	/// An image or 3D model block's readout.
	Block(Block),
	/// A terminal's grid.
	Grid(Grid),
}

/// An image or 3D model block's readout, as its pane widgets say it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Block {
	/// The Grid size widget's text (zoom, primitives).
	value: String,
	/// What it is (`Zoom`, `Primitives`).
	what:  String,
	/// The Scrollback widget's text and what it is (dimensions, vertices).
	more:  Option<(String, String)>,
}

/// A terminal's grid and what sizes it.
#[derive(Clone, Debug, PartialEq)]
struct Grid {
	/// Columns.
	cols:   u16,
	/// Rows.
	rows:   u16,
	/// The focused pane's place in the split's reading order (from 1).
	index:  usize,
	/// Panes in the split.
	count:  usize,
	/// The focused pane fills its tab.
	zoomed: bool,
	/// The map's box (px).
	map:    Size,
	/// The panes on the map.
	tiles:  Vec<Tile>,
	/// The font as the settings name it (its first family), and whether
	/// it is the built-in one.
	family: (String, bool),
	/// The grid's CSS family list, to name the font in its own face.
	face:   String,
	/// The terminal's font size (px).
	font:   u16,
	/// The cell (px, to a tenth), once measured.
	cell:   Option<Size>,
	/// The grid's box (px), once laid out.
	px:     Option<(u32, u32)>,
}

/// A pane on the map.
#[derive(Clone, Debug, PartialEq)]
struct Tile {
	/// The pane keeps its tile when the split changes.
	pane:  u64,
	/// Its box on the map (px): left, top, width, height.
	rect:  Rect,
	/// Its columns × rows (none while it has no terminal).
	size:  Option<(u16, u16)>,
	/// The focused pane.
	focus: bool,
}

#[derive(Default)]
struct SizeCard {
	model: Model,
}

impl Card for SizeCard {
	fn read(&mut self, cx: &Cx<'_>) -> bool {
		let model = read(cx);
		let changed = model != self.model;
		self.model = model;
		changed
	}

	fn paint(&mut self, doc: &mut Document, body: NodeId) {
		let (min, max) = stencil_termview::FONT_RANGE;
		ui!(patch doc, body =>
			<div>
				<div class="wgc-head">
					<span class="wgc-ico" aria-hidden="true"><i:{Builtin::Size.icon()}/></span>
					<span class="wgc-title">{Builtin::Size.name()}</span>
					<span class="wgc-meta">
						if let Model::Grid(g) = &self.model {
							if g.zoomed {
								{tr!("widgets.cards_size.zoomed")}
							} else if g.count > 1 {
								{tr!(
									"widgets.cards_size.pane_of",
									value1 = stencil_i18n::Arg::display(&g.index),
									value2 = stencil_i18n::Arg::display(&g.count),
								)}
							}
						}
					</span>
				</div>
				if let Model::Grid(g) = &self.model {
					<div class="wgc-hero wgc-size-hero">
						<span class="wgc-num"><span>{g.cols}</span><span class="wgc-size-x">"×"</span><span>{g.rows}</span></span>
						<span class="wgc-unit">{tr!("widgets.cards_size.columns_rows")}</span>
						<span class="wgc-cap">{tr!(
							"widgets.cards_size.cells",
							value = stencil_i18n::Arg::display(&(grouped(u32::from(g.cols) * u32::from(g.rows)))),
						)}</span>
					</div>
					<div class="wgc-size-stage">
						<div class="wgc-size-map" aria-hidden="true" style:width={g.map.w} style:height={g.map.h}>
							for (tile, rules) in g.tiles.iter().map(|tile| (tile, tile.rules(g))), key = tile.pane {
								<div class="wgc-size-tile" class:focus={tile.focus}
									class:ruled={rules.is_some()} style:background-size={rules}
									style:left={tile.rect.x} style:top={tile.rect.y}
									style:width={tile.rect.w} style:height={tile.rect.h}>
									if tile.focus && g.cols > 0 && g.rows > 0 {
										<div class="wgc-size-ref" class:short={g.short()}
											style:width={reference(CLASSIC.0, g.cols)} style:height={reference(CLASSIC.1, g.rows)}/>
									}
									if let Some((cols, rows)) = tile.label() {
										<span class="wgc-size-tl">{format!("{cols}×{rows}")}</span>
									}
								</div>
							}
						</div>
						<div class="wgc-row wgc-size-fit" class:short={g.short()}>
							<span class="wgc-k"><span class="wgc-size-swatch"/>{tr!("widgets.cards_size.classic_80_24")}</span>
							<span class="wgc-v">{against_classic(g.cols, g.rows).0}</span>
						</div>
					</div>
					<div class="wgc-sec">
						<div class="wgc-row">
							<span class="wgc-k">{tr!("widgets.cards_size.font")}</span>
							<span class="wgc-size-font">
								<span class="wgc-size-stock" hidden={!g.family.1}>{tr!("widgets.cards_size.default")}</span>
								<span class="wgc-size-family" title={&g.face} style:font-family={&g.face}>{&g.family.0}</span>
							</span>
						</div>
						<div class="wgc-row wgc-size-steprow">
							<span class="wgc-k">{tr!("widgets.cards_size.text_size")}</span>
							<span class="wgc-size-step">
								<button class="wgc-act wgc-size-reset" hidden={g.font == DEFAULT_FONT} title={Command::FontReset.title()}
									aria-label={tr!("widgets.cards_size.reset_font_size")}
									on:pointerdown={|doc, ev| keep_focus(doc, ev)}
									on:click={|doc, ev| run(doc, ev, Command::FontReset)}><i:undo/></button>
								<button class="wgc-act" class:off={g.font <= min} title={Command::FontDown.title()}
									aria-label={tr!("widgets.cards_size.decrease_font_size")}
									on:pointerdown={|doc, ev| keep_focus(doc, ev)}
									on:click={|doc, ev| run(doc, ev, Command::FontDown)}><i:minus/></button>
								<span class="wgc-size-pt">{tr!("widgets.cards_size.px_3", value = stencil_i18n::Arg::display(&g.font))}</span>
								<button class="wgc-act" class:off={g.font >= max} title={Command::FontUp.title()}
									aria-label={tr!("widgets.cards_size.increase_font_size")}
									on:pointerdown={|doc, ev| keep_focus(doc, ev)}
									on:click={|doc, ev| run(doc, ev, Command::FontUp)}><i:plus/></button>
							</span>
						</div>
						<div class="wgc-row">
							<span class="wgc-k">{tr!("widgets.cards_size.cell")}</span>
							<span class="wgc-v">{g.cell_size()}</span>
						</div>
						<div class="wgc-row">
							<span class="wgc-k">{tr!("widgets.cards_size.pane")}</span>
							<span class="wgc-v">{g.pane_size()}</span>
						</div>
					</div>
					if g.count > 1 {
						<div class="wgc-foot">
							<span class="wgc-hint">
								if g.zoomed {
									{tr!("widgets.cards_size.other_panes_hidden")}
								} else {
									{tr!("widgets.cards_size.panes_in_this_tab", value = stencil_i18n::Arg::display(&g.count))}
								}
							</span>
							<button class="wgc-btn" title={Command::Zoom.title()}
								on:pointerdown={|doc, ev| keep_focus(doc, ev)}
								on:click={|doc, ev| run(doc, ev, Command::Zoom)}>
								<span class="wgc-size-zi" aria-hidden="true"><i:{if g.zoomed { Icon::Shrink } else { Icon::Expand }}/></span>
								<span>{if g.zoomed { tr!("widgets.cards_size.show_all_panes") } else { tr!("widgets.cards_size.zoom_pane") }}</span>
								<Kbds keys={&Command::Zoom.keys()}/>
							</button>
						</div>
					}
				} else if let Model::Block(b) = &self.model {
					<div class="wgc-hero">
						<span class="wgc-num">{&b.value}</span>
						<span class="wgc-unit">{b.what.to_lowercase()}</span>
					</div>
					if let Some((label, value)) = &b.more {
						<div class="wgc-sec">
							<div class="wgc-row"><span class="wgc-k">{label}</span><span class="wgc-v">{value}</span></div>
						</div>
					}
				} else {
					<div class="wgc-empty">{tr!("widgets.cards_size.no_terminal_in_focus_focus_a_shell_to_see_its_grid")}</div>
				}
			</div>
		);
	}
}

/// What the card shows now.
fn read(cx: &Cx<'_>) -> Model {
	let app = cx.app;
	let s = &app.session;
	let Some(pane) = s.focused() else {
		return Model::None;
	};
	let Some(term) = pane.term.as_ref() else {
		let Some(facts) = cx.facts.filter(|f| !f.size.text.is_empty()) else {
			return Model::None;
		};
		return Model::Block(Block {
			value: facts.size.text.clone(),
			what:  facts.size.title.clone(),
			more:  (!facts.lines.text.is_empty())
				.then(|| (facts.lines.title.clone(), facts.lines.text.clone())),
		});
	};
	let screen = term.screen();
	let (cols, rows) = (screen.cols(), screen.rows());
	let grid = app.stage.grid(&app.ui, pane.id);
	let px = grid
		.map(|g| app.ui.box_size(g.root()))
		.filter(|b| b.w > 0.0 && b.h > 0.0)
		.map(|b| (b.w.round() as u32, b.h.round() as u32));
	let cell = grid
		.and_then(stencil_termview::Grid::cell)
		.map(|c| (c.size() * 10.0).round() / 10.0);
	let tab = s.tab().filter(|t| t.root.contains(pane.id));
	let (laid, zoomed) = tab.map_or_else(
		|| (vec![(pane.id, crate::layout::FULL)], false),
		|t| (t.root.layout(crate::layout::FULL).0, t.zoomed),
	);
	let index = laid
		.iter()
		.position(|(id, _)| *id == pane.id)
		.map_or(1, |i| i + 1);
	let count = laid.len();
	let shown: Vec<(u64, Rect)> = if zoomed || count <= 1 {
		vec![(pane.id, crate::layout::FULL)]
	} else {
		laid
	};
	// The tab's proportions from the focused pane's box and its share of
	// the tab.
	let focus_rect = shown
		.iter()
		.find(|(id, _)| *id == pane.id)
		.map_or(crate::layout::FULL, |(_, r)| *r);
	let aspect = px.map_or(0.6, |(w, h)| {
		(h as f32 / focus_rect.h.max(0.01)) / (w as f32 / focus_rect.w.max(0.01))
	});
	let map = map_box(aspect);
	let tiles = shown
		.iter()
		.map(|(id, r)| Tile {
			pane:  *id,
			rect:  tile_box(*r, map),
			size:  s
				.pane(*id)
				.and_then(|p| p.term.as_ref())
				.map(|t| (t.screen().cols(), t.screen().rows())),
			focus: *id == pane.id,
		})
		.collect();
	let settings = &s.settings;
	let first = settings
		.font_family
		.split(',')
		.map(|f| f.trim().trim_matches(['"', '\'']).trim())
		.find(|f| !f.is_empty());
	let family = first.map_or_else(|| (built_in_font().to_owned(), true), |f| (f.to_owned(), false));
	Model::Grid(Grid {
		cols,
		rows,
		index,
		count,
		zoomed: zoomed && count > 1,
		map,
		tiles,
		family,
		face: crate::profile::font_family(&settings.font_family),
		font: settings.font_size,
		cell,
		px,
	})
}

/// The built-in grid font's name as it draws here (the first of
/// [`crate::profile::FONT_FAMILY`] this platform has).
const fn built_in_font() -> &'static str {
	if cfg!(target_os = "macos") {
		"SF Mono"
	} else {
		"Ioskeley Mono Term"
	}
}

/// `v` to a tenth, so sub-pixel jitter doesn't repaint.
fn tenth(v: f32) -> f32 {
	(v * 10.0).round() / 10.0
}

/// The map's box (px) for a tab `aspect` (height / width) tall: as wide as
/// the card allows, narrower for a tall tab.
fn map_box(aspect: f32) -> Size {
	let aspect = if aspect.is_finite() && aspect > 0.0 {
		aspect
	} else {
		0.6
	};
	let h = MAP_W * aspect;
	if h > MAP_MAX_H {
		Size::new((MAP_MAX_H / aspect).round(), MAP_MAX_H)
	} else {
		Size::new(MAP_W, h.max(MAP_MIN_H).round())
	}
}

/// Pane share `r` of the tab as a box on a `map` (px), a [`GAP`] from its
/// neighbours but flush with the map's edges.
fn tile_box(r: Rect, map: Size) -> Rect {
	let edge = |at: f32| if at <= 0.001 || at >= 0.999 { 0.0 } else { GAP };
	let (x0, y0) = (r.x * map.w, r.y * map.h);
	let (x1, y1) = ((r.x + r.w) * map.w, (r.y + r.h) * map.h);
	let (x0, y0) = (x0 + edge(r.x), y0 + edge(r.y));
	let (x1, y1) = (x1 - edge(r.x + r.w), y1 - edge(r.y + r.h));
	Rect::new(tenth(x0), tenth(y0), tenth((x1 - x0).max(0.0)), tenth((y1 - y0).max(0.0)))
}

/// `n` with its thousands grouped (`4,080`).
fn grouped(n: u32) -> String {
	let digits = n.to_string();
	let mut out = String::with_capacity(digits.len() + digits.len() / 3);
	for (i, c) in digits.chars().enumerate() {
		if i > 0 && (digits.len() - i) % 3 == 0 {
			out.push(',');
		}
		out.push(c);
	}
	out
}

/// How a `cols` × `rows` grid compares with the classic 80 × 24: what it
/// has to spare, or what it lacks; whether it falls short.
fn against_classic(cols: u16, rows: u16) -> (String, bool) {
	let (c, r) = (i32::from(cols) - i32::from(CLASSIC.0), i32::from(rows) - i32::from(CLASSIC.1));
	if c >= 0 && r >= 0 {
		return (
			tr!(
				"widgets.cards_size.cols_rows",
				c = stencil_i18n::Arg::display(&c),
				r = stencil_i18n::Arg::display(&r),
			),
			false,
		);
	}
	let short = match (c < 0, r < 0) {
		(true, true) => tr!(
			"widgets.cards_size.cols_rows_short",
			value1 = stencil_i18n::Arg::display(&(-c)),
			value2 = stencil_i18n::Arg::display(&(-r)),
		),
		(true, false) => {
			tr!("widgets.cards_size.cols_short", value = stencil_i18n::Arg::display(&(-c)))
		},
		_ => tr!("widgets.cards_size.rows_short", value = stencil_i18n::Arg::display(&(-r))),
	};
	(short, true)
}

/// A mouse press should leave keyboard focus on the terminal.
fn keep_focus(doc: &Document, ev: &mut Event) {
	if !doc.direct(ev.pointer) {
		ev.prevent();
	}
}

fn run(doc: &mut Document, ev: &mut Event, command: Command) {
	ev.stop();
	crate::view::defer(doc, move |app| {
		command.run(app);
	});
}

/// The classic grid's share of one axis, clipped to the pane.
fn reference(classic: u16, cells: u16) -> Length {
	Length::Percent((f32::from(classic) / f32::from(cells)).min(1.0) * 100.0)
}

impl Grid {
	fn short(&self) -> bool {
		self.cols < CLASSIC.0 || self.rows < CLASSIC.1
	}

	fn cell_size(&self) -> String {
		self.cell.map_or_else(
			|| String::from("—"),
			|s| {
				tr!(
					"widgets.cards_size.px_2",
					value1 = stencil_i18n::Arg::display(&(trim(s.w))),
					value2 = stencil_i18n::Arg::display(&(trim(s.h))),
				)
			},
		)
	}

	fn pane_size(&self) -> String {
		self.px.map_or_else(
			|| String::from("—"),
			|(w, h)| {
				tr!(
					"widgets.cards_size.px",
					w = stencil_i18n::Arg::display(&w),
					h = stencil_i18n::Arg::display(&h),
				)
			},
		)
	}
}

/// `v` without a trailing `.0` (`8`, `7.8`).
fn trim(v: f32) -> String {
	if v.fract() == 0.0 {
		format!("{v:.0}")
	} else {
		format!("{v:.1}")
	}
}

impl Tile {
	fn label(&self) -> Option<(u16, u16)> {
		self
			.size
			.filter(|_| self.rect.w >= LABEL_MIN.w && self.rect.h >= LABEL_MIN.h)
	}

	/// Rule the focused pane every ten cells when the lines fit.
	fn rules(&self, g: &Grid) -> Option<Value> {
		if !self.focus || g.cols == 0 || g.rows == 0 {
			return None;
		}
		let gx = self.rect.w * RULE / f32::from(g.cols);
		let gy = self.rect.h * RULE / f32::from(g.rows);
		(gx >= RULE_MIN && gy >= RULE_MIN).then(|| {
			let pitch = |v: f32| Some(Length::Px((v * 100.0).round_ties_even() / 100.0));
			Value::Sizes([BgSize::Explicit(pitch(gx), pitch(gy))].into())
		})
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn counts_group_and_the_classic_size_compares() {
		assert_eq!(grouped(4080), "4,080");
		assert_eq!(grouped(999), "999");
		assert_eq!(grouped(1_234_567), "1,234,567");
		assert_eq!(against_classic(120, 34), (String::from("+40 cols, +10 rows"), false));
		assert_eq!(against_classic(68, 30), (String::from("12 cols short"), true));
		assert_eq!(against_classic(70, 20), (String::from("10 cols, 4 rows short"), true));
	}
}
