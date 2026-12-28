//! The Memory widget in the bar: how full this machine's memory is and
//! what holds it.
//!
//! | style | draws |
//! |---|---|
//! | `parts` Breakdown (default) | the icon, a bar split into app, wired and compressed memory with cached files as a faint tail, the used share |
//! | `chip` Chip | the icon, a 2 × 10 grid of cells (5% each) filled by the same parts, the used share |
//! | `pressure` Pressure | the memory pressure as a dot (ok, warn, bad), used of installed (`25.9/36G`) |
//! | `ring` Ring, `text` Text | the generic faces |
//!
//! The parts come from the OS where it splits them (macOS); elsewhere the
//! bar and the cells show used memory alone, and the pressure dot follows
//! the used share. The widget warns past 85% used or under elevated
//! pressure, and alarms past 95% or under critical pressure.

use stencil_i18n::tr;
use stencil_procs::{MemoryParts, Pressure, Vitals};

use super::{
	super::{
		draw::{Glyph, Tree},
		tree::El,
	},
	Cx, Face, StyleDef, reading,
};
use crate::widgets::{Builtin, Style};

/// Its styles, the default first.
pub const STYLES: &[StyleDef] = &[
	StyleDef { word: "parts", label: "widgets.skins_memory.breakdown" },
	StyleDef { word: "chip", label: "widgets.skins_memory.chip" },
	StyleDef { word: "pressure", label: "widgets.skins_memory.pressure" },
	Style::Ring.def(),
	Style::Text.def(),
];

/// Cells across the chip; it has two rows of them.
const COLUMNS: usize = 10;
/// Cells in the chip, each this share of installed memory.
const CELLS: usize = COLUMNS * 2;
/// Bytes in a GB, as the bar counts them.
const GB: u64 = 1 << 30;

/// What it shows in style `style` (a word of [`STYLES`]).
pub fn face(cx: &Cx<'_>, style: &str) -> Face {
	let custom = matches!(style, "parts" | "chip" | "pressure");
	if !custom {
		return super::generic(cx, Builtin::Memory, style);
	}
	let Some(v) = cx.app.widgets.feeds.latest() else {
		return Face::Blank(Builtin::Memory.name().to_owned());
	};
	let m = Memory::of(v);
	let used = || reading("wg-memory-v", percent(m.used, m.total), "100%");
	let els = match style {
		"chip" => vec![icon(), chip(&m), used()],
		"pressure" => pressure(&m),
		_ => vec![icon(), bar(&m), used()],
	};
	Face::Tree(Tree { els, title: title(&m), level: m.level(), tone: None, click: None })
}

/// The newest sample's memory figures.
struct Memory {
	/// Used bytes.
	used:     u64,
	/// Installed bytes.
	total:    u64,
	/// What the used memory holds, where the OS tells.
	parts:    Option<MemoryParts>,
	/// Memory pressure, where the OS tells.
	pressure: Option<Pressure>,
}

impl Memory {
	/// The figures of sample `v`.
	const fn of(v: &Vitals) -> Self {
		Self {
			used:     v.memory_used,
			total:    v.memory_total,
			parts:    v.memory_parts,
			pressure: v.pressure,
		}
	}

	/// The parts drawn, in order (`data-part`, bytes): app, wired,
	/// compressed and cached files, or used memory alone.
	const fn segments(&self) -> [(&'static str, u64); 4] {
		match self.parts {
			Some(p) => {
				[("app", p.app), ("wired", p.wired), ("compressed", p.compressed), ("cached", p.cached)]
			},
			None => [("app", self.used), ("wired", 0), ("compressed", 0), ("cached", 0)],
		}
	}

	/// `data-level`: the worse of what the used share and the pressure say.
	fn level(&self) -> Option<&'static str> {
		let share = share(self.used, self.total);
		let by_share = u8::from(share >= 0.95) + u8::from(share >= 0.85);
		let by_pressure = match self.pressure {
			Some(Pressure::Critical) => 2,
			Some(Pressure::Elevated) => 1,
			Some(Pressure::Normal) | None => 0,
		};
		match by_share.max(by_pressure) {
			2 => Some("bad"),
			1 => Some("warn"),
			_ => None,
		}
	}
}

/// The memory icon.
fn icon() -> El {
	El::icon("wg-ico", Glyph::Icon(Builtin::Memory.icon()))
}

/// The breakdown bar: four segments (one per part, an empty one folded
/// away) over the track, which is free memory.
fn bar(m: &Memory) -> El {
	// Each segment spans the track and shows only [--a, --b] (clip), so
	// shares move without relayout.
	let mut at = 0.0_f32;
	El::span("wg-memory-bar")
		.attr("aria-hidden", "true")
		.kids(m.segments().into_iter().map(|(part, bytes)| {
			let part_share = share(bytes, m.total);
			let end = (at + part_share).min(1.0);
			let el = El::span("wg-memory-seg")
				.class_if("nil", part_share < 0.005)
				.attr("data-part", part)
				.style(super::clip(at, end));
			at = end;
			el
		}))
}

/// The chip: [`COLUMNS`] columns of two cells, filled top then bottom,
/// left to right, each cell the part that covers it (free ones empty).
fn chip(m: &Memory) -> El {
	let parts = cells(m);
	El::span("wg-memory-chip")
		.attr("aria-hidden", "true")
		.kids((0..COLUMNS).map(|c| {
			El::span("wg-memory-col").kids(
				parts[c * 2..c * 2 + 2]
					.iter()
					.map(|&part| El::span("wg-memory-cell").attr("data-part", part)),
			)
		}))
}

/// Each of the [`CELLS`] cells' part: the parts' running totals rounded
/// to whole cells, so they always add up; any used memory fills at least
/// one.
fn cells(m: &Memory) -> [&'static str; CELLS] {
	let mut out = ["free"; CELLS];
	let mut from = 0;
	let mut sum = 0;
	for (part, bytes) in m.segments() {
		sum += bytes;
		let mut to = round_cells(share(sum, m.total));
		if part == "app" && bytes > 0 {
			to = to.max(1);
		}
		for cell in out.iter_mut().take(to).skip(from) {
			*cell = part;
		}
		from = from.max(to);
	}
	out
}

/// `share` (0–1) in whole cells.
#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to 0–CELLS")]
fn round_cells(share: f32) -> usize {
	#[expect(clippy::cast_precision_loss, reason = "a small count")]
	let cells = CELLS as f32;
	(share * cells).round().clamp(0.0, cells) as usize
}

/// The pressure style: the dot, then used of installed (`25.9/36G`).
fn pressure(m: &Memory) -> Vec<El> {
	let state = match (m.pressure, m.level()) {
		(Some(Pressure::Critical), _) | (None, Some("bad")) => "critical",
		(Some(Pressure::Elevated), _) | (None, Some("warn")) => "elevated",
		_ => "normal",
	};
	let (used, used_unit) = amount(m.used);
	let (total, total_unit) = amount(m.total);
	let used = if used_unit == total_unit {
		used
	} else {
		format!("{used}{used_unit}")
	};
	vec![
		El::span("wg-memory-dot")
			.attr("aria-hidden", "true")
			.attr("data-p", state),
		El::span("wg-memory-of")
			.kid(reading("wg-memory-used", used, "999M"))
			.kid(El::span("wg-memory-total").text(format!("/{total}{total_unit}"))),
	]
}

/// The tooltip: used of installed, the pressure, the parts.
fn title(m: &Memory) -> String {
	let mut title = tr!(
		"widgets.skins_memory.memory_in_use_of",
		value1 = stencil_i18n::Arg::display(&(size(m.used))),
		value2 = stencil_i18n::Arg::display(&(size(m.total))),
		value3 = stencil_i18n::Arg::display(&(percent(m.used, m.total))),
	);
	if let Some(pressure) = m.pressure {
		let word = match pressure {
			Pressure::Normal => tr!("widgets.cards_memory.normal"),
			Pressure::Elevated => tr!("widgets.cards_memory.elevated"),
			Pressure::Critical => tr!("widgets.cards_memory.critical"),
		};
		title.push_str(&tr!("widgets.skins_memory.pressure_hint", word = word));
	}
	if let Some(p) = m.parts {
		title.push_str(&tr!(
			"widgets.skins_memory.breakdown_hint",
			app = size(p.app),
			wired = size(p.wired),
			compressed = size(p.compressed),
			cached = size(p.cached)
		));
	}
	title
}

/// `part` of `whole` (0 without a whole).
#[expect(clippy::cast_precision_loss, reason = "a share to draw")]
fn share(part: u64, whole: u64) -> f32 {
	if whole == 0 {
		0.0
	} else {
		(part as f32 / whole as f32).clamp(0.0, 1.0)
	}
}

/// `part` of `whole` as a whole percent (`72%`).
fn percent(part: u64, whole: u64) -> String {
	format!("{:.0}%", share(part, whole) * 100.0)
}

/// `bytes` as a number of at most four characters and its unit letter: GB
/// to one decimal below 100 (`25.9`, `G`; `36`, `G` when whole; `128`,
/// `G`), whole MB below 1000 MB (`812`, `M`).
#[expect(clippy::cast_precision_loss, reason = "sizes shown to one decimal")]
fn amount(bytes: u64) -> (String, &'static str) {
	if bytes < 1000 << 20 {
		return (format!("{}", bytes >> 20), "M");
	}
	let gb = bytes as f64 / GB as f64;
	let text = if gb >= 100.0 {
		format!("{gb:.0}")
	} else {
		format!("{gb:.1}")
	};
	match text.strip_suffix(".0") {
		Some(whole) => (whole.to_owned(), "G"),
		None => (text, "G"),
	}
}

/// `bytes` written out for the tooltip (`25.9 GB`, `812 MB`).
fn size(bytes: u64) -> String {
	let (num, unit) = amount(bytes);
	tr!(
		"widgets.skins_memory.b",
		num = stencil_i18n::Arg::display(&num),
		unit = stencil_i18n::Arg::display(&unit),
	)
}

#[cfg(test)]
mod tests {
	use stencil_procs::MemoryParts;

	use super::{CELLS, GB, Memory, amount, cells};

	#[test]
	fn memory_chip_cells_follow_the_parts_and_add_up() {
		let m = Memory {
			used:     21 * GB,
			total:    40 * GB,
			parts:    Some(MemoryParts {
				app:        14 * GB,
				wired:      4 * GB,
				compressed: 3 * GB,
				cached:     6 * GB,
			}),
			pressure: None,
		};
		let c = cells(&m);
		let count = |part: &str| c.iter().filter(|&&p| p == part).count();
		assert_eq!(count("app"), 7);
		assert_eq!(count("wired"), 2);
		assert_eq!(count("compressed"), 2);
		assert_eq!(count("cached"), 3);
		assert_eq!(count("free"), CELLS - 14);
		assert_eq!(c[0], "app", "the chip fills from its first cell");
	}

	#[test]
	fn memory_amounts_drop_a_needless_decimal() {
		assert_eq!(amount(36 * GB), ("36".to_owned(), "G"));
		assert_eq!(amount(25 * GB + GB * 9 / 10), ("25.9".to_owned(), "G"));
		assert_eq!(amount(812 << 20), ("812".to_owned(), "M"));
		assert_eq!(amount(128 * GB), ("128".to_owned(), "G"));
	}
}
