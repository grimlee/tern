//! Carly's tools for canvas blocks: read a canvas's shapes, see an area of
//! it as a picture, edit shapes by id, and list, undo or redo its steps.
//!
//! Reads and edits are [`script`]'s, which `cx.whiteboard` shares: page
//! units, shapes by id or `ref`, one undo step per `canvas_edit` call. Undo
//! is the block's own: this window's edits to it, the user's and Carly's
//! alike.

use std::{cell::RefCell, fmt::Write as _, rc::Rc, time::Duration};

use serde_json::{Map, Value, json};
use stencil_canvas::{
	doc::{Entry, Write},
	editor::{Command, Editor, Inspect},
	geom,
	model::{Kind, Shape},
};
use stencil_encoding::base64::{Engine as _, STANDARD};
use tern_carly::{Answer, Image, Tool};
use web_time::Instant;

use super::tools::{Access, Builtin, Outcome, Pending, Visibility};
use crate::view::{
	Tern,
	canvas::{
		self,
		script::{self, MARGIN, MAX_SHAPES, OPS, TYPES},
	},
};

/// Steps `canvas_history` lists unless told otherwise.
const STEPS: u64 = 20;
/// The longest side of a shot, px: what a model sees without scaling.
const SHOT_SIDE: f64 = 1568.0;
/// The most px per page unit a shot takes (a small area stays sharp).
const SHOT_SCALE: f64 = 2.0;
/// How long a shot waits for its picture: a window that paints no frames
/// draws none.
const SHOT_WAIT: Duration = Duration::from_secs(10);
/// Shapes a history step names per verb before it counts the rest.
const NAMED: usize = 6;

/// Carly's canvas tools, for [`super::tools::BUILTINS`].
pub fn builtins() -> [Builtin; 4] {
	let block = json!({
		"type": ["string", "integer"],
		"description": "A canvas block's id or title. Default: the focused canvas block, else the only one open."
	});
	let ids = json!({ "type": "array", "items": { "type": "string" }, "description": "Shape ids." });
	let area = json!({
		"type": "object",
		"description": "A page area: top-left x, y and size w, h.",
		"properties": {
			"x": { "type": "number" }, "y": { "type": "number" },
			"w": { "type": "number" }, "h": { "type": "number" }
		},
		"required": ["x", "y", "w", "h"]
	});
	[
		Builtin {
			run:        |app, call, _| reply(read(app, &call.args)),
			access:     Access::Read,
			visibility: Visibility::Shared,
			tool:       Tool {
				name:        "canvas_read".into(),
				label:       "Read canvas".into(),
				description: String::from(
					"Read a canvas block (the whiteboard): every shape back to front with its id, \
					 type, page box (x, y, w, h), text, color, fill, outline width, dash, font size, \
					 opacity, group and lock, and arrow and line ends; the page area the user sees now \
					 (`view`), the selection, the look, the paper, the style new shapes take and how \
					 many steps undo and redo can take. Coordinates are page units (a view px at \
					 100%). Filter with `ids` (with what is inside them) or `area`.",
				),
				parameters:  json!({
					"type": "object",
					"properties": {
						"block": block,
						"ids": ids,
						"area": area,
						"max_shapes": { "type": "integer", "minimum": 1, "maximum": MAX_SHAPES, "description": "Default 200." }
					}
				}),
			},
		},
		Builtin {
			run:        |app, call, _| shot(app, &call.args),
			access:     Access::Read,
			visibility: Visibility::Shared,
			tool:       Tool {
				name:        "canvas_shot".into(),
				label:       "Look at canvas".into(),
				description: String::from(
					"See part of a canvas block as a picture: its shapes on the page color (no grid, \
					 no selection) in the window's theme. Default: what the user sees of it; else a \
					 page `area`, or the box around `ids`. The answer says how picture pixels map to \
					 page units.",
				),
				parameters:  json!({
					"type": "object",
					"properties": { "block": block, "area": area, "ids": ids }
				}),
			},
		},
		Builtin {
			run:        |app, call, _| reply(edit(app, &call.args)),
			access:     Access::Write,
			visibility: Visibility::Shared,
			tool:       Tool {
				name:        "canvas_edit".into(),
				label:       "Edit canvas".into(),
				description: String::from(EDIT_GUIDE),
				parameters:  json!({
					"type": "object",
					"properties": {
						"block": block,
						"edits": { "type": "array", "items": edit_schema(&ids) }
					},
					"required": ["edits"]
				}),
			},
		},
		Builtin {
			run:        |app, call, _| history(app, &call.args).into(),
			access:     Access::ByArgs(|args| {
				!matches!(
					args
						.get("operation")
						.and_then(Value::as_str)
						.map_or("", str::trim),
					"" | "list"
				)
			}),
			visibility: Visibility::Shared,
			tool:       Tool {
				name:        "canvas_history".into(),
				label:       "Canvas history".into(),
				description: String::from(
					"List, undo or redo a canvas block's steps: this window's edits to it, the user's \
					 and yours (each canvas_edit call is one), newest first. `steps`: how many to undo \
					 or redo (default 1) or list (default 20).",
				),
				parameters:  json!({
					"type": "object",
					"properties": {
						"block": block,
						"operation": { "type": "string", "enum": ["list", "undo", "redo"], "default": "list" },
						"steps": { "type": "integer", "minimum": 1, "maximum": 256 }
					}
				}),
			},
		},
	]
}

/// What `canvas_edit` tells the model.
const EDIT_GUIDE: &str =
	"Edit a canvas block by shape id: the edits in order, as one undo step (nothing lands when one \
	 fails). Each edit has an `op` and only the fields that op takes (another field fails it):\n- \
	 add: `type` rect|ellipse|diamond|triangle|hexagon|parallelogram|star|cylinder|pill (x, y, w, \
	 h; `text` inside; cylinder is a database, parallelogram input/output, hexagon preparation, \
	 pill start/end), bracket|brace (x, y, w, h: a `[` or `{` opening right; `rotate` turns it, \
	 flip `axis` horizontal makes `]`/`}`; arrows do not attach), text (x, y, `text`; `w` wraps \
	 it), arrow (each end either attaches to a shape id or ref, `from_shape` / `to_shape`, or sits \
	 at a point [x, y], `from_point` / `to_point`; `text` on it), line (`from_point`, `to_point`), \
	 polygon|curve|ink|highlight (`points` [[x, y], …]; polygon `text`, curve `closed`), image \
	 (`path` of a local file, x, y; `w`). New shapes take the canvas's current style; style fields \
	 override it. `ref` names the new shape for later edits of this call.\n- move (`ids`; by `dx`, \
	 `dy`, or to the top-left `x`, `y` of their box), resize (`ids`; the box's new `w`, `h`; \
	 top-left kept unless `x`, `y`), rotate (`ids`, `degrees` clockwise), text (`id`, `text`), \
	 style (`ids` and style fields), delete (`ids`), lock, unlock (`ids`).\n- group (`ids`; `ref` \
	 names the group), ungroup, duplicate (`ids`; copies 16 down and right; `ref` for a single \
	 copy), order (`ids`, `to` front|forward|backward|back), align (`ids`, `edge` \
	 left|center|right|top|middle|bottom), distribute (`ids`, `axis` horizontal|vertical: three or \
	 more spread evenly between the outer two; with `gap`, two or more go exactly `gap` apart \
	 after the first), flip (`ids`, `axis`).\n- layout: places `ids` (each alone) or `groups` \
	 (lists of ids, each moved as one) `gap` apart (default 40) from the top-left `x`, `y` \
	 (default: where they start): `axis` horizontal|vertical makes a row or column lined up across \
	 it at `edge` (top|middle|bottom, left|center|right; default the middle), or `cols` fills a \
	 grid row by row, each centered in its cell.\n- look (`look` clean|mono|sketch) and paper \
	 (`paper` dots|grid|lines|none), two separate edits; show (`ids`, or x, y, w, h: moves the \
	 user's view there; place new shapes inside canvas_read's `view` or show them).\nDiagrams: lay \
	 out each tier as a row, then stack the tiers with layout `groups` and `axis` vertical. A \
	 panel behind a tier is a rect sent `order` back, its caption the rect's own `text` with \
	 `valign` top and `align` left. Leave a gap between shapes an arrow joins.\nStyle fields: \
	 `color` and `fill` take palette names that follow the light or dark theme (ink, red, orange, \
	 yellow, green, emerald, cyan, sky, blue, violet, pink, indigo, slate, light slate, pale \
	 slate, paper) or #rrggbb (fill \"none\" clears it); `width` (outline, 0.5-32), `dash` \
	 solid|dashed|dotted, `opacity` 0-1, `font_size`, `align` left|center|right, `valign` \
	 top|middle|bottom, `bold`, `italic`, `underline`, `size` (ink diameter), `start_head`, \
	 `end_head` none|open|filled|bar|dot|diamond, `route` straight|curve|elbow. Locked shapes \
	 refuse edits until unlocked. Answers with the refs, the shapes touched as canvas_read lists \
	 them, those removed, and notes on style fields no shape took and on arrows whose shapes touch.";

/// The schema of one `canvas_edit` edit.
fn edit_schema(ids: &Value) -> Value {
	let number = json!({ "type": "number" });
	let string = json!({ "type": "string" });
	let boolean = json!({ "type": "boolean" });
	let words = |words: &[&str]| json!({ "type": "string", "enum": words });
	let point =
		json!({ "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2 });
	let heads = words(&["none", "open", "filled", "bar", "dot", "diamond"]);
	let groups = json!({
		"type": "array",
		"items": { "type": "array", "items": { "type": "string" } },
		"description": "layout: lists of shape ids, each list placed as one."
	});
	let properties: Map<String, Value> = [
		("op", words(&OPS)),
		("type", words(&TYPES)),
		("ref", string.clone()),
		("id", string.clone()),
		("ids", ids.clone()),
		("groups", groups),
		("x", number.clone()),
		("y", number.clone()),
		("w", number.clone()),
		("h", number.clone()),
		("dx", number.clone()),
		("dy", number.clone()),
		("degrees", number.clone()),
		("text", string.clone()),
		("path", string.clone()),
		("from_shape", string.clone()),
		("to_shape", string.clone()),
		("from_point", point.clone()),
		("to_point", point.clone()),
		("points", json!({ "type": "array", "items": point })),
		("closed", boolean.clone()),
		("to", words(&["front", "forward", "backward", "back"])),
		("edge", words(&["left", "center", "right", "top", "middle", "bottom"])),
		("axis", words(&["horizontal", "vertical"])),
		("gap", number.clone()),
		("cols", json!({ "type": "integer", "minimum": 1 })),
		("look", words(&["clean", "mono", "sketch"])),
		("paper", words(&["dots", "grid", "lines", "none"])),
		("color", string.clone()),
		("fill", string),
		("width", number.clone()),
		("dash", words(&["solid", "dashed", "dotted"])),
		("opacity", number.clone()),
		("font_size", number.clone()),
		("align", words(&["left", "center", "right"])),
		("valign", words(&["top", "middle", "bottom"])),
		("bold", boolean.clone()),
		("italic", boolean.clone()),
		("underline", boolean),
		("size", number),
		("start_head", heads.clone()),
		("end_head", heads),
		("route", words(&["straight", "curve", "elbow"])),
	]
	.into_iter()
	.map(|(key, schema)| (key.to_owned(), schema))
	.collect();
	json!({ "type": "object", "required": ["op"], "properties": properties })
}

/// A JSON result as the answer.
fn reply(result: Result<Value, String>) -> Outcome {
	result
		.map_or_else(Answer::err, |value| Answer::ok(value.to_string()))
		.into()
}

/// The canvas block `args.block` names (an id or title), else the focused
/// one, else the only one open.
fn target(app: &Tern, args: &Value) -> Result<u64, String> {
	let spec = match args.get("block") {
		Some(Value::Number(n)) => n.to_string(),
		Some(Value::String(s)) => s.trim().to_owned(),
		_ => String::new(),
	};
	let pane = if spec.is_empty() {
		None
	} else {
		let id = app
			.session
			.resolve(&spec)
			.ok_or_else(|| app.session.no_block(&spec))?;
		Some(id)
	};
	script::block(app, pane)
}

/// `canvas_read`.
fn read(app: &mut Tern, args: &Value) -> Result<Value, String> {
	let id = target(app, args)?;
	let mut query = args.as_object().cloned().unwrap_or_default();
	query.remove("block");
	script::read(app, id, &query)
}

/// `canvas_edit`.
fn edit(app: &mut Tern, args: &Value) -> Result<Value, String> {
	let id = target(app, args)?;
	let edits = args
		.get("edits")
		.and_then(Value::as_array)
		.ok_or("`edits` must be a list of edits")?;
	script::edit(app, id, edits)
}

/// `canvas_shot`: answers once the picture is drawn (the next paint).
fn shot(app: &mut Tern, args: &Value) -> Outcome {
	match picture(app, args) {
		Ok(wait) => Outcome::Wait(Pending::Shot(wait)),
		Err(why) => Answer::err(why).into(),
	}
}

/// A `canvas_shot` waiting for its picture to be drawn.
pub struct ShotWait {
	/// Its answer, once drawn.
	answer:   Rc<RefCell<Option<Answer>>>,
	/// When it gives up.
	deadline: Instant,
}

impl ShotWait {
	/// Its answer once the picture is drawn, an error past the deadline.
	pub fn step(&self, now: Instant) -> Option<Answer> {
		self.answer.borrow_mut().take().or_else(|| {
			(now >= self.deadline).then(|| {
				Answer::err(format!("The canvas was not drawn within {} seconds.", SHOT_WAIT.as_secs()))
			})
		})
	}

	/// Whether [`Self::step`] answers now.
	pub fn due(&self, now: Instant) -> bool {
		self.answer.borrow().is_some() || now >= self.deadline
	}

	/// When it gives up.
	pub const fn deadline(&self) -> Instant {
		self.deadline
	}
}

/// Asks for the shot's picture, answered with the mapping in words and the
/// picture after it.
fn picture(app: &mut Tern, args: &Value) -> Result<ShotWait, String> {
	let id = target(app, args)?;
	if let Some(view) = canvas::view_cloned(app, id) {
		view.sync_view(&mut app.ui);
	}
	let (area, met) = {
		let editor = canvas::editor(app, id)?;
		let area = match (args.get("area"), args.get("ids")) {
			(Some(area), _) => script::rect(area)?,
			(None, Some(ids)) => {
				script::frame_of(&editor, &script::shape_ids(ids, &[])?)?.outset(MARGIN)
			},
			(None, None) => script::view(&editor),
		};
		let mut met = Vec::new();
		editor.doc().query(area, &mut met);
		met.sort_unstable();
		met.dedup();
		(area, met.len())
	};
	if !(area.w > 0.0 && area.h > 0.0) {
		return Err(String::from("the area needs a positive w and h"));
	}
	let scale = (SHOT_SIDE / area.w.max(area.h)).min(SHOT_SCALE);
	let answer = Rc::new(RefCell::new(None));
	let slot = Rc::clone(&answer);
	canvas::shot(app, id, area, scale as f32, move |app: &mut Tern, png| {
		*slot.borrow_mut() =
			Some(png.map_or_else(Answer::err, |png| described(id, area, met, scale, &png)));
		super::poll_shared(app);
	})?;
	Ok(ShotWait { answer, deadline: Instant::now() + SHOT_WAIT })
}

/// The shot of page `area` of block `id` (`met` shapes in it, `scale` px
/// per unit): how its pixels map to the page, then `png`.
fn described(id: u64, area: geom::DRect, met: usize, scale: f64, png: &[u8]) -> Answer {
	let (width, height) = stencil_image::info(png).map_or_default(|i| (i.width, i.height));
	let round = script::round;
	let (x, y, s) = (round(area.x), round(area.y), (scale * 1000.0).round() / 1000.0);
	let text = format!(
		"Canvas block {id}, page area x {x}, y {y}, w {}, h {}, with {met} shape(s) in it. The \
		 picture is {width}×{height} px at {s} px per page unit: picture pixel (px, py) is page \
		 point ({x} + px / {s}, {y} + py / {s}).",
		round(area.w),
		round(area.h),
	);
	let image =
		Image { mime: String::from(stencil_filetype::mime::IMAGE_PNG), data: STANDARD.encode(png) };
	Answer::ok(text).with_image(image)
}

/// `canvas_history`.
fn history(app: &mut Tern, args: &Value) -> Answer {
	let id = match target(app, args) {
		Ok(id) => id,
		Err(why) => return Answer::err(why),
	};
	let operation = args
		.get("operation")
		.and_then(Value::as_str)
		.unwrap_or("list");
	let steps = args.get("steps").and_then(Value::as_u64);
	let (undo, steps) = match operation {
		"list" => {
			return canvas::editor(app, id).map_or_else(Answer::err, |editor| {
				Answer::ok(listing(id, &editor, steps.map_or(STEPS, |n| n.clamp(1, 256)) as usize))
			});
		},
		"undo" => (true, steps.map_or(1, |n| n.clamp(1, 256)) as usize),
		"redo" => (false, steps.map_or(1, |n| n.clamp(1, 256)) as usize),
		other => return Answer::err(format!("Unknown operation `{other}` (list, undo or redo).")),
	};
	let said: Vec<String> = match canvas::editor(app, id) {
		Ok(editor) => {
			let history = editor.history();
			if undo {
				history.undoable().take(steps).map(step).collect()
			} else {
				history.redoable().take(steps).map(step).collect()
			}
		},
		Err(why) => return Answer::err(why),
	};
	let command = if undo { Command::Undo } else { Command::Redo };
	let done = said
		.iter()
		.take_while(|_| canvas::view_run(app, id, command))
		.count();
	let mut out = match (done, undo) {
		(0, true) => String::from("Nothing to undo."),
		(0, false) => String::from("Nothing to redo."),
		(n, true) => format!("Undid {n} step(s):\n"),
		(n, false) => format!("Redid {n} step(s):\n"),
	};
	for (at, line) in said.iter().take(done).enumerate() {
		let _ = writeln!(out, "{}. {line}", at + 1);
	}
	if let Ok(editor) = canvas::editor(app, id) {
		let history = editor.history();
		let _ = write!(
			out,
			"Now {} step(s) to undo, {} to redo.",
			history.undoable().count(),
			history.redoable().count()
		);
	}
	Answer::ok(out)
}

/// The block's steps in words, at most `limit` each way.
fn listing(id: u64, editor: &Editor, limit: usize) -> String {
	let history = editor.history();
	let (undo, redo) = (history.undoable().count(), history.redoable().count());
	let mut out = format!(
		"Canvas block {id}: {undo} step(s) to undo, {redo} to redo (this window's edits, the user's \
		 and yours, newest first).\n"
	);
	for (title, entries, total) in [
		("Undo", history.undoable().take(limit).collect::<Vec<_>>(), undo),
		("Redo", history.redoable().take(limit).collect(), redo),
	] {
		if entries.is_empty() {
			continue;
		}
		let _ = writeln!(out, "{title}:");
		for (at, entry) in entries.into_iter().enumerate() {
			let _ = writeln!(out, "{}. {}", at + 1, step(entry));
		}
		if total > limit {
			let _ = writeln!(out, "… {} more", total - limit);
		}
	}
	out.trim_end().to_owned()
}

/// One step in words: what it added, removed and changed, shapes named by
/// kind, id and text.
fn step(entry: Entry<'_>) -> String {
	let mut verbs: Vec<(String, Vec<String>)> = Vec::new();
	let mut add = |verb: String, what: String| match verbs.iter_mut().find(|(v, _)| *v == verb) {
		Some((_, shapes)) => shapes.push(what),
		None => verbs.push((verb, vec![what])),
	};
	let mut settings = Vec::new();
	for write in entry.writes() {
		match write {
			Write::Shape(None, Some(after)) => add(String::from("added"), label(after)),
			Write::Shape(Some(before), None) => add(String::from("removed"), label(before)),
			Write::Shape(Some(before), Some(after)) => add(changes(before, after), label(after)),
			Write::Meta(before, after) => {
				if before.look != after.look {
					settings.push(format!(
						"look {} → {}",
						script::name(before.look),
						script::name(after.look)
					));
				}
				if before.paper != after.paper {
					settings.push(format!(
						"paper {} → {}",
						script::name(before.paper),
						script::name(after.paper)
					));
				}
			},
			Write::Shape(None, None) | Write::Asset(..) => {},
		}
	}
	let mut parts: Vec<String> = verbs
		.into_iter()
		.map(|(verb, shapes)| {
			let named = shapes
				.iter()
				.take(NAMED)
				.cloned()
				.collect::<Vec<_>>()
				.join(", ");
			match shapes.len().saturating_sub(NAMED) {
				0 => format!("{verb} {named}"),
				more => format!("{verb} {named} and {more} more"),
			}
		})
		.collect();
	parts.extend(settings);
	if parts.is_empty() {
		String::from("changed image data")
	} else {
		parts.join("; ")
	}
}

/// `shape` as a step names it: kind, id and the start of its text.
fn label(shape: &Shape) -> String {
	let mut out = format!("{} {}", script::type_name(shape), shape.id);
	if let Some(text) = shape.kind.text().map(str::trim).filter(|t| !t.is_empty()) {
		let short: String = text.chars().take(24).collect();
		let more = if short.len() < text.len() { "…" } else { "" };
		let _ = write!(out, " {:?}", format!("{short}{more}"));
	}
	out
}

/// What changed between two states of a shape, as a verb (`moved`,
/// `resized/restyled`).
fn changes(before: &Shape, after: &Shape) -> String {
	let box_kind = matches!(after.kind, Kind::Geo(_) | Kind::Text(_) | Kind::Image(_) | Kind::Group);
	let (a, b) = (geom::frame(before), geom::frame(after));
	let aspects = [
		((before.x, before.y) != (after.x, after.y), "moved"),
		(before.rotation != after.rotation, "rotated"),
		((a.w, a.h) != (b.w, b.h) && box_kind, "resized"),
		(a != b && !box_kind, "reshaped"),
		(Inspect::of(before) != Inspect::of(after), "restyled"),
		(before.kind.text() != after.kind.text(), "retexted"),
		(before.index != after.index, "reordered"),
		(before.parent != after.parent, "regrouped"),
		(!before.locked && after.locked, "locked"),
		(before.locked && !after.locked, "unlocked"),
	];
	let words: Vec<&str> = aspects
		.iter()
		.filter(|(on, _)| *on)
		.map(|&(_, w)| w)
		.collect();
	if words.is_empty() {
		String::from("changed")
	} else {
		words.join("/")
	}
}

#[cfg(test)]
mod tests {
	use std::time::{Duration, Instant};

	use tern_carly::{Call, Origin};

	use super::*;
	use crate::{session::Session, settings::Settings};

	/// A window on an ephemeral session with a canvas block open (its
	/// canvas in a hub of this process).
	fn app() -> Tern {
		let settings = Settings { shell: String::from("/bin/sh"), ..Default::default() };
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.canvases.set_wake(stencil_thread::Wake::Noop);
		app.render();
		canvas::open(&mut app);
		let start = Instant::now();
		while canvas::focused(&app).is_none_or(|id| canvas::editor(&app, id).is_err()) {
			assert!(start.elapsed() < Duration::from_secs(10), "the canvas opens");
			app.poll();
			app.render();
			std::thread::sleep(Duration::from_millis(5));
		}
		app
	}

	fn call(app: &mut Tern, name: &str, args: Value) -> Answer {
		let call = Call { id: String::from("t"), name: name.to_owned(), args, origin: Origin::User };
		match super::super::tools::run(app, &call) {
			Outcome::Now(answer) => answer,
			Outcome::Wait(_) => panic!("{name} answers at once"),
		}
	}

	fn read(app: &mut Tern) -> Value {
		let answer = call(app, "canvas_read", json!({}));
		assert!(!answer.error, "{}", answer.text);
		serde_json::from_str(&answer.text).unwrap()
	}

	#[test]
	fn edits_by_ref_land_as_one_step_that_undo_takes_back() {
		let mut app = app();
		let answer = call(
			&mut app,
			"canvas_edit",
			json!({"edits": [
				{"op": "add", "type": "rect", "x": 0, "y": 0, "w": 160, "h": 80, "text": "Client", "ref": "a"},
				{"op": "add", "type": "ellipse", "x": 320, "y": 0, "w": 160, "h": 80, "ref": "b", "color": "Blue"},
				{"op": "add", "type": "arrow", "from_shape": "a", "to_shape": "b", "text": "HTTP"},
				{"op": "style", "ids": ["a"], "fill": "pale slate", "width": 4},
			]}),
		);
		assert!(!answer.error, "{}", answer.text);
		let refs = serde_json::from_str::<Value>(&answer.text).unwrap()["refs"].clone();
		let canvas = read(&mut app);
		let shapes = canvas["shapes"].as_array().unwrap();
		assert_eq!(shapes.len(), 3, "{canvas}");
		let by = |id: &Value| shapes.iter().find(|s| s["id"] == *id).unwrap();
		let client = by(&refs["a"]);
		assert_eq!(client["fill"], "pale slate");
		assert_eq!(client["width"], 4.0);
		assert_eq!(client["text"], "Client");
		assert_eq!(by(&refs["b"])["color"], "blue");
		let arrow = shapes.iter().find(|s| s["type"] == "arrow").unwrap();
		assert_eq!(
			(&arrow["from_shape"], &arrow["to_shape"]),
			(&refs["a"], &refs["b"]),
			"attached by ref"
		);
		assert_eq!(canvas["undo"], 1, "one call is one step");
		let undone = call(&mut app, "canvas_history", json!({"operation": "undo"}));
		assert!(undone.text.contains("added rect"), "{}", undone.text);
		let canvas = read(&mut app);
		assert_eq!((canvas["total"].as_u64(), canvas["redo"].as_u64()), (Some(0), Some(1)));
	}

	#[test]
	fn an_end_attaches_to_a_shape_or_sits_at_a_point_never_both() {
		let mut app = app();
		let answer = call(
			&mut app,
			"canvas_edit",
			json!({"edits": [
				{"op": "add", "type": "rect", "x": 0, "y": 0, "w": 100, "h": 50, "ref": "a"},
				{"op": "add", "type": "arrow", "from_shape": "a", "to_point": [300, 25]},
				{"op": "add", "type": "line", "from_point": [0, 100], "to_point": [300, 100]},
			]}),
		);
		assert!(!answer.error, "{}", answer.text);
		let canvas = read(&mut app);
		let shapes = canvas["shapes"].as_array().unwrap();
		let of = |kind: &str| shapes.iter().find(|s| s["type"] == kind).unwrap();
		let arrow = of("arrow");
		assert!(arrow["from_shape"].is_string() && arrow.get("from_point").is_none(), "{arrow}");
		assert_eq!(arrow["to_point"], json!([300.0, 25.0]), "{arrow}");
		assert_eq!(of("line")["from_point"], json!([0.0, 100.0]));
		let both = json!({"op": "add", "type": "arrow", "from_shape": "a", "from_point": [0, 0], "to_point": [9, 9]});
		let answer = call(&mut app, "canvas_edit", json!({"edits": [both]}));
		assert!(answer.error && answer.text.contains("not both"), "{}", answer.text);
	}

	#[test]
	fn a_failing_edit_lands_nothing_and_says_which() {
		let mut app = app();
		let answer = call(
			&mut app,
			"canvas_edit",
			json!({"edits": [
				{"op": "add", "type": "rect", "x": 0, "y": 0, "w": 10, "h": 10},
				{"op": "move", "ids": ["00000000000000ff"], "dx": 5},
			]}),
		);
		assert!(answer.error);
		assert!(answer.text.starts_with("Nothing changed: edit 2 (move)"), "{}", answer.text);
		let canvas = read(&mut app);
		assert_eq!((canvas["total"].as_u64(), canvas["undo"].as_u64()), (Some(0), Some(0)));
	}

	#[test]
	fn diagram_forms_add_and_read_back_by_name() {
		let mut app = app();
		let forms = ["hexagon", "parallelogram", "star", "cylinder", "pill", "bracket", "brace"];
		let edits: Vec<Value> = forms
			.iter()
			.enumerate()
			.map(|(i, kind)| {
				json!({"op": "add", "type": kind, "x": 200 * i, "y": 0, "w": 120, "h": 90, "ref": kind})
			})
			.collect();
		let answer = call(&mut app, "canvas_edit", json!({ "edits": edits }));
		assert!(!answer.error, "{}", answer.text);
		let canvas = read(&mut app);
		let types: Vec<&str> = canvas["shapes"]
			.as_array()
			.unwrap()
			.iter()
			.filter_map(|s| s["type"].as_str())
			.collect();
		assert_eq!(types, forms, "{canvas}");
		// Brackets and braces are open: no label, no arrows.
		let labelled =
			json!({"op": "add", "type": "brace", "x": 0, "y": 0, "w": 30, "h": 90, "text": "x"});
		assert!(call(&mut app, "canvas_edit", json!({"edits": [labelled]})).error);
		let id = canvas["shapes"][5]["id"].clone();
		let attached = json!({"op": "add", "type": "arrow", "from_shape": id, "to_point": [0, 400]});
		assert!(call(&mut app, "canvas_edit", json!({"edits": [attached]})).error);
	}

	/// Draws on the GPU.
	#[test]
	fn a_shot_maps_its_picture_to_the_page() {
		let mut app = app();
		let rect = json!({"op": "add", "type": "rect", "x": 0, "y": 0, "w": 100, "h": 50});
		assert!(!call(&mut app, "canvas_edit", json!({"edits": [rect]})).error);
		let area = json!({"area": {"x": -50, "y": -50, "w": 400, "h": 200}});
		let call = Call {
			id:     String::from("t"),
			name:   String::from("canvas_shot"),
			args:   area,
			origin: Origin::User,
		};
		let Outcome::Wait(mut wait) = super::super::tools::run(&mut app, &call) else {
			panic!("the shot waits for its picture")
		};
		assert!(wait.step(&mut app, Instant::now()).is_none(), "not drawn before a paint");
		let gpu = stencil_ui::gfx::Gpu::new().expect("GPU");
		let mut renderer = stencil_ui::gfx::Renderer::new(&gpu);
		app.ui.scene(&gpu, &mut renderer);
		app.ui.run_callbacks();
		app.drain_deferred();
		let shot = wait
			.step(&mut app, Instant::now())
			.expect("answered once drawn");
		assert!(!shot.error, "{}", shot.text);
		let [image] = shot.images.as_slice() else {
			panic!("one picture: {}", shot.text)
		};
		let png = STANDARD.decode(&image.data).unwrap();
		let info = stencil_image::info(&png).unwrap();
		assert_eq!((info.width, info.height), (800, 400), "a small area at 2 px per unit");
		assert!(shot.text.contains("with 1 shape(s) in it"), "{}", shot.text);
	}

	/// Runs `edits` as one call; each ref's shape's top-left as read after.
	fn corners(app: &mut Tern, edits: Value) -> Value {
		let answer = call(app, "canvas_edit", json!({ "edits": edits }));
		assert!(!answer.error, "{}", answer.text);
		let refs = serde_json::from_str::<Value>(&answer.text).unwrap()["refs"].clone();
		let canvas = read(app);
		let shapes = canvas["shapes"].as_array().unwrap();
		let at = |id: &Value| {
			let shape = shapes.iter().find(|s| s["id"] == *id).unwrap();
			json!([shape["x"], shape["y"]])
		};
		let refs = refs.as_object().unwrap();
		Value::Object(
			refs
				.iter()
				.map(|(name, id)| (name.clone(), at(id)))
				.collect(),
		)
	}

	#[test]
	fn layout_lines_up_rows_stacks_groups_and_fills_grids() {
		let mut app = app();
		let rect = |name: &str, x: f64, y: f64, w: f64, h: f64| json!({"op": "add", "type": "rect", "x": x, "y": y, "w": w, "h": h, "ref": name});
		let placed = corners(
			&mut app,
			json!([
				rect("a", 500.0, 300.0, 100.0, 50.0),
				rect("b", 0.0, 0.0, 60.0, 80.0),
				rect("c", 900.0, 40.0, 120.0, 30.0),
				rect("d", 0.0, 600.0, 300.0, 40.0),
				{"op": "layout", "ids": ["a", "b", "c"], "axis": "horizontal", "gap": 20, "x": 0, "y": 0},
				{"op": "layout", "groups": [["a", "b", "c"], ["d"]], "axis": "vertical", "gap": 50},
				rect("e", 0.0, 0.0, 40.0, 40.0),
				rect("f", 0.0, 0.0, 80.0, 20.0),
				rect("g", 0.0, 0.0, 20.0, 20.0),
				{"op": "layout", "ids": ["e", "f", "g"], "cols": 2, "gap": 10, "x": 1000, "y": 0},
			]),
		);
		assert_eq!(
			placed,
			json!({
				// A row 80 high, middles lined up, 20 apart.
				"a": [0.0, 15.0], "b": [120.0, 0.0], "c": [200.0, 25.0],
				// Under the 320-wide row, 50 down, centered on it.
				"d": [10.0, 130.0],
				// 80×40 cells 10 apart, each shape centered in its own.
				"e": [1020.0, 0.0], "f": [1090.0, 10.0], "g": [1030.0, 60.0],
			})
		);
	}

	#[test]
	fn distribute_with_a_gap_keeps_the_first_and_spaces_the_rest_in_order() {
		let mut app = app();
		let placed = corners(
			&mut app,
			json!([
				{"op": "add", "type": "rect", "x": 300, "y": 10, "w": 50, "h": 10, "ref": "p"},
				{"op": "add", "type": "rect", "x": 0, "y": 20, "w": 100, "h": 10, "ref": "q"},
				{"op": "add", "type": "rect", "x": 120, "y": 30, "w": 40, "h": 10, "ref": "r"},
				{"op": "distribute", "ids": ["p", "q", "r"], "axis": "horizontal", "gap": 10},
			]),
		);
		assert_eq!(placed, json!({"q": [0.0, 20.0], "r": [110.0, 30.0], "p": [160.0, 10.0]}));
	}

	#[test]
	fn a_field_the_op_does_not_take_or_a_missing_op_lands_nothing() {
		let mut app = app();
		let rect = json!({"op": "add", "type": "rect", "x": 0, "y": 0, "w": 10, "h": 10});
		let labelled_line = json!({"op": "add", "type": "line", "from_point": [0, 0], "to_point": [9, 9], "text": "x"});
		let answer = call(&mut app, "canvas_edit", json!({"edits": [rect, labelled_line]}));
		assert!(answer.error && answer.text.contains("`text`"), "{}", answer.text);
		let show = json!({"type": "show", "x": 0, "y": 0, "w": 10, "h": 10});
		let answer = call(&mut app, "canvas_edit", json!({"edits": [show]}));
		assert!(answer.error && answer.text.contains(r#"{"op": "show""#), "{}", answer.text);
		assert_eq!(read(&mut app)["total"], 0);
	}

	#[test]
	fn an_arrow_between_touching_shapes_comes_with_a_note() {
		let mut app = app();
		let rect = |name: &str, x: f64| json!({"op": "add", "type": "rect", "x": x, "y": 0, "w": 100, "h": 50, "ref": name});
		let answer = call(
			&mut app,
			"canvas_edit",
			json!({"edits": [
				rect("a", 0.0),
				rect("b", 100.0),
				rect("c", 300.0),
				{"op": "add", "type": "arrow", "from_shape": "a", "to_shape": "b"},
				{"op": "add", "type": "arrow", "from_shape": "b", "to_shape": "c"},
			]}),
		);
		assert!(!answer.error, "{}", answer.text);
		let notes = serde_json::from_str::<Value>(&answer.text).unwrap()["notes"].clone();
		assert_eq!(notes.as_array().map(Vec::len), Some(1), "only a→b touches: {notes}");
	}

	#[test]
	fn a_read_right_after_show_reports_where_the_view_lands() {
		let mut app = app();
		let edits = json!([
			{"op": "add", "type": "rect", "x": 5000, "y": 4000, "w": 100, "h": 50, "ref": "far"},
			{"op": "show", "ids": ["far"]},
		]);
		assert!(!call(&mut app, "canvas_edit", json!({ "edits": edits })).error);
		let view = read(&mut app)["view"].clone();
		let (x, y, w, h) = ["x", "y", "w", "h"]
			.map(|k| view[k].as_f64().unwrap())
			.into();
		assert!(x <= 5000.0 && x + w >= 5100.0 && y <= 4000.0 && y + h >= 4050.0, "{view}");
	}

	#[test]
	fn a_cx_canvas_panel_is_refused_as_no_whiteboard() {
		let mut app = app();
		let panel = app
			.session
			.new_plugin_block(
				crate::session::hosts::LOCAL,
				tern_plugins::catalog::CANVAS,
				Vec::new(),
				None,
				crate::session::file::Where::Beside,
			)
			.unwrap();
		let answer = call(&mut app, "canvas_read", json!({ "block": panel }));
		assert!(answer.error && answer.text.contains("cx.canvas"), "{}", answer.text);
	}
}
