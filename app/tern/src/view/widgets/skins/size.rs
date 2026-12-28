//! The Grid size widget in the bar: the focused terminal's columns × rows,
//! drawn four ways.
//!
//! - **Map** (default): a pictogram of the tab, its panes as the split lays
//!   them out and the focused one drawn in outline (the whole tab while it is
//!   zoomed), then `120×34`. It tells which pane the numbers are about, which
//!   plain numbers can't in a split.
//! - **Text**: `120×34`.
//! - **Columns**: `120 cols`, for those who only watch the width lines wrap at.
//! - **Pixels**: the pane's box, `936×544 px`.
//!
//! Every style marks a grid smaller than the classic 80 × 24 that programs
//! assume: the dimension that falls short reads in the warning color. With
//! an image or a 3D model in focus the widget shows its readout (zoom,
//! primitives) as text instead.

use std::fmt::Write as _;

use stencil_i18n::tr;
use stencil_math::Size;
use stencil_ui::{SvgElement, Tag};

use super::{
	super::{draw::Tree, tree::El},
	Cx, Face, StyleDef,
};
use crate::{
	layout::Rect,
	widgets::{Builtin, Style},
};

/// Its styles, the default first.
pub const STYLES: &[StyleDef] = &[
	StyleDef { word: "map", label: "widgets.skins_size.map" },
	Style::Text.def(),
	StyleDef { word: "cols", label: "widgets.skins_size.columns" },
	StyleDef { word: "pixels", label: "widgets.skins_size.pixels" },
];

/// The size programs have long assumed: columns, rows.
const CLASSIC: (u16, u16) = (80, 24);
/// The map pictogram's box (user units, drawn at 1 px each).
const MAP: Size = Size::new(16.0, 12.0);
/// The gap between panes on the map (user units).
const GAP: f32 = 1.5;

/// What it shows in style `style` (a word of [`STYLES`]).
pub fn face(cx: &Cx<'_>, style: &str) -> Face {
	let Some(grid) = read(cx) else {
		return super::generic(cx, Builtin::Size, Style::Text.word());
	};
	let (cols, rows) = (grid.cols, grid.rows);
	let short = (cols < CLASSIC.0, rows < CLASSIC.1);
	let els: Vec<El> = match style {
		"cols" => vec![
			El::span("wg-v wg-size-n")
				.class_if("short", short.0)
				.text(cols.to_string()),
			El::span("wg-size-u").text(tr!("widgets.skins_size.cols")),
		],
		"pixels" => match grid.px {
			Some((w, h)) => pair(w.to_string(), h.to_string(), (false, false))
				.into_iter()
				.chain([El::span("wg-size-u").text(tr!("widgets.skins_size.px"))])
				.collect(),
			None => vec![El::span("wg-v wg-size-n").text("—")],
		},
		"text" => pair(cols.to_string(), rows.to_string(), short),
		_ => std::iter::once(map(&grid))
			.chain(pair(cols.to_string(), rows.to_string(), short))
			.collect(),
	};
	let mut title = tr!(
		"widgets.skins_size.columns_rows",
		cols = stencil_i18n::Arg::display(&cols),
		rows = stencil_i18n::Arg::display(&rows),
	);
	if let Some((w, h)) = grid.px {
		let _ = write!(title, " · {w} × {h} px");
	}
	if grid.count > 1 {
		title.push_str(&tr!("widgets.skins_size.pane_count", index = grid.index, total = grid.count));
	}
	if grid.zoomed {
		title.push_str(&tr!("widgets.skins_size.zoomed"));
	}
	if short.0 || short.1 {
		title.push_str(&tr!("widgets.skins_size.small_grid"));
	}
	Face::Tree(Tree {
		els,
		title,
		level: (short.0 || short.1).then_some("warn"),
		tone: None,
		click: None,
	})
}

/// `a×b`, the × dimmer than the numbers, each number marked `short`
/// when it falls under the classic size.
fn pair(a: String, b: String, short: (bool, bool)) -> Vec<El> {
	vec![El::span("wg-v wg-size-pair").kids([
		El::span("wg-size-n").class_if("short", short.0).text(a),
		El::span("wg-size-x").text("×"),
		El::span("wg-size-n").class_if("short", short.1).text(b),
	])]
}

/// The tab's pictogram: every pane laid out as the split lays it, the
/// focused one in outline (`split`: in the accent, among others).
fn map(grid: &Grid) -> El {
	let svg = El::svg("wg-size-map", f64::from(MAP.w), f64::from(MAP.h))
		.class_if("split", grid.tiles.len() > 1);
	svg.kids(grid.tiles.iter().map(|(r, focus)| {
		let Rect { x, y, w, h } = tile(*r);
		// The outline's stroke sits inside the box.
		let (x, y, w, h) = if *focus {
			(x + 0.5, y + 0.5, (w - 1.0).max(0.0), (h - 1.0).max(0.0))
		} else {
			(x, y, w, h)
		};
		El::new(
			Tag::SvgElement(SvgElement::Rect),
			if *focus {
				"wg-size-pane focus"
			} else {
				"wg-size-pane"
			},
		)
		.attr("x", fmt(x))
		.attr("y", fmt(y))
		.attr("width", fmt(w))
		.attr("height", fmt(h))
		.attr("rx", "1.5")
	}))
}

/// Pane share `r` of the tab as a box on the map (user units), [`GAP`]
/// from its neighbours, flush with the map's edges.
fn tile(r: Rect) -> Rect {
	let inner = |at: f32| {
		if at <= 0.001 || at >= 0.999 {
			0.0
		} else {
			GAP / 2.0
		}
	};
	let (x0, y0) = (r.x * MAP.w + inner(r.x), r.y * MAP.h + inner(r.y));
	let (x1, y1) = ((r.x + r.w) * MAP.w - inner(r.x + r.w), (r.y + r.h) * MAP.h - inner(r.y + r.h));
	Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

/// `v` to a tenth, without a trailing `.0`.
fn fmt(v: f32) -> String {
	let v = (v * 10.0).round() / 10.0;
	if v.fract() == 0.0 {
		format!("{v:.0}")
	} else {
		format!("{v:.1}")
	}
}

/// The focused terminal's grid, as the widget shows it.
struct Grid {
	/// Columns.
	cols:   u16,
	/// Rows.
	rows:   u16,
	/// The pane's box (px), once laid out.
	px:     Option<(u32, u32)>,
	/// The panes the map draws (the tab's share of each) and which is
	/// focused: the split's, or the focused pane alone while it is zoomed.
	tiles:  Vec<(Rect, bool)>,
	/// The focused pane's place in the split's reading order (from 1).
	index:  usize,
	/// Panes in the split.
	count:  usize,
	/// The focused pane fills its tab.
	zoomed: bool,
}

/// The focused terminal's grid; `None` when the focus has no terminal.
fn read(cx: &Cx<'_>) -> Option<Grid> {
	let app = cx.app;
	let s = &app.session;
	let pane = s.focused()?;
	let screen = pane.term.as_ref()?.screen();
	let (cols, rows) = (screen.cols(), screen.rows());
	if cols == 0 {
		return None;
	}
	let px = app
		.stage
		.grid(&app.ui, pane.id)
		.map(|g| app.ui.box_size(g.root()))
		.filter(|b| b.w > 0.0 && b.h > 0.0)
		.map(|b| (b.w.round() as u32, b.h.round() as u32));
	let (laid, zoomed) = s.tab().filter(|t| t.root.contains(pane.id)).map_or_else(
		|| (vec![(pane.id, crate::layout::FULL)], false),
		|t| (t.root.layout(crate::layout::FULL).0, t.zoomed),
	);
	let index = laid
		.iter()
		.position(|(id, _)| *id == pane.id)
		.map_or(1, |i| i + 1);
	let count = laid.len();
	let zoomed = zoomed && count > 1;
	let tiles = if zoomed {
		vec![(crate::layout::FULL, true)]
	} else {
		laid.iter().map(|(id, r)| (*r, *id == pane.id)).collect()
	};
	Some(Grid { cols, rows, px, tiles, index, count, zoomed })
}
