//! The image annotator.
//!
//! It shows a picture a program offers (the `annotate` action,
//! [`tern_surface::Output::Annotate`]: omp's pasted images) on its own
//! over the dimmed window, to draw, write and mark on, then hand back.
//!
//! The picture is all there is: it sits centered on a dark scrim, as large
//! as the window lets it (at most [`FIT_ZOOM`]), with a compact bar of tools
//! floating over it (under it on a phone, in reach of the thumb). There is
//! no page around it: zooming in (pinch, ⌘-scroll, ⌘= and ⌘−, a two-finger
//! double tap; up to [`PIXEL_ZOOM`]) and panning (scroll, Space-drag, two
//! fingers, one where a Pencil draws) stay on the picture, rubber-banding at
//! its edges, and zooming out stops where it fits (⌘0). The result is the
//! picture as cropped (or extended, Crop below): what is drawn past its
//! edges is cut off.
//!
//! Under the picture runs a canvas block's engine ([`stencil_canvas`]'s
//! editor and renderer, [`CanvasView`] without its chrome) held here alone:
//! nothing saves or syncs it, and it goes when the annotator closes. Its
//! camera is held on the picture ([`Editor::set_frame`]); its page is
//! transparent, so the scrim shows in the [`HANDLES`] margin its crop
//! handles reach into. On a touch screen the canvas's own fingers apply: a
//! two-finger tap undoes, three redo. The picture lies
//! locked at the page origin in the clean look on the light theme, whatever
//! the window's; a picture longer than [`LONG`] px a side lies at a
//! power-of-two fraction of its size, so pens and text keep a size that
//! reads on it, and the result gets its pixels back.
//!
//! # The bar
//!
//! Tools (select V, pen P, highlighter H, arrow A, rectangle R, ellipse O,
//! text T: each stays in hand after drawing; as in screenshot markup tools,
//! a double tap or double click of the pen or highlighter types where it
//! lands, any tool but the arrow drags what it presses on (text, a badge,
//! a shape or an arrow; ink is drawn over), a second click on text editing
//! it, and the press that ends typing only ends it), then
//! what screenshot markup tools (`CleanShot` X, Shottr, macOS Markup) add
//! for a picture:
//!
//! - **Steps** (N or #): a click puts a numbered badge there, one past the
//!   highest number on the picture, to name a place "step 2".
//! - **Redact** (B): a box dragged over the picture pixelates what is under it
//!   in the picture's own pixels ([`Batch::repaint`]), so what it hides never
//!   reaches the program: coarse blocks, each a little lighter or darker than
//!   the colors it averages, so no text can be read back.
//! - **Crop** (C): the picture in the canvas's crop mode ([`Editor::crop`]):
//!   the whole picture shows, the part cut off dimmed, handles on the box, ⇧
//!   keeping its proportions, with room around it ([`CROP_FIT`]). The picture
//!   and what is drawn on it hold still: a drag inside moves the box over them,
//!   and the handles reach past the picture into the room to add white around
//!   it; letting go at the room's edge makes more room. C again, ⏎, Esc or a
//!   click off it ends it, the tool in hand before coming back.
//!
//! Then six colors (1–6), undo and redo (⌘Z, ⇧⌘Z), Cancel and Done. Steps
//! and Redact take the pointer, a pen or one finger over the picture while
//! armed (a `.tn-an-pick` layer over the canvas's painter), handing a
//! second finger, the wheel and trackpad pinches on to the canvas; Esc or
//! another tool puts them away. Every edit is one undo step.
//!
//! # The result
//!
//! Done (⌘⏎) renders the picture as cropped with what was drawn over it, at
//! its own pixels and transparency (all on white once the box reaches past
//! the picture), and sends the program a `change` for
//! the image node whose `value` is the new picture: `{mime, data, w, h}`,
//! `data` base64, a lossless PNG
//! ([`super::window::encoded`]). Cancel drops it. An Escape nothing else
//! takes (an op, the canvas's gesture or selection) closes an annotator
//! with nothing drawn; after a drawing it arms Cancel as Discard, and a
//! second Escape discards. The window's keymap stands down meanwhile
//! ([`super::keys`]); Edit › Copy, Cut and Paste reach the canvas as they
//! reach a canvas block ([`super::canvas`]).
//!
//! DOM: `.tn-an[role=dialog][data-op]` (the scrim; `.cropping` in crop
//! mode) > `.tn-an-stage` (the canvas sheet's host, [`STAGE`];
//! `.tn-an-edge`, the result's ring and shadow under its box, white past the
//! picture, under the canvas's `.cv`,
//! which holds `.tn-an-pick > .tn-an-band` over its painter) +
//! `.tn-an-top > .tn-an-bar[role=toolbar]` (`.tn-an-tool[data-mode]`,
//! `.tn-an-dots > .tn-an-dot`, undo, redo, `.tn-an-end` > Cancel, Done).
//!
//! [`Batch::repaint`]: stencil_canvas::editor::Batch::repaint

use serde_json::{Value, json};
use stencil_canvas::{
	camera::{Camera, Frame},
	doc::Doc,
	editor::{Command, Editor, Make, Pointer, StyleEdit, Tool},
	export,
	geom::DRect,
	model::{
		Align, Asset, Color, Crop, Dash, FORMAT, FillStyle, Form, Id, Image, Kind, Look, Meta, Paper,
		Shape, Snapshot, VAlign, ZIndex,
	},
	theme::Theme,
	view::{self as canvas_view, CanvasEvent, CanvasView, Options},
};
use stencil_color::{Rgba, Rgba8};
use stencil_encoding::base64::{Engine as _, STANDARD};
use stencil_i18n::tr;
use stencil_image::Bitmap;
use stencil_kit::{Popover, PopoverDismiss, PopoverFocus, PopoverHandle, ToastLevel};
use stencil_math::{DVec2, Vec2};
use stencil_ui::{
	Document, Event, EventKind, InlineStyle, Key, NodeId, PointerButton, PointerType,
	css::{Length, Property as P},
	picture::{Picture, PremulBitmap},
	ui,
};
use tern_icons::Icon;

use super::Tern;

/// The key the annotator's canvas is hosted under
/// ([`stencil_canvas::view::CanvasHost`]); no canvas block has it.
pub const KEY: u64 = u64::MAX - 4;

/// The stage's component name: the host of the canvas's own sheet
/// ([`canvas_view::SHEET`]), apart from the canvas block's `tn-canvas`,
/// whose skins are the block's.
const STAGE: &str = "tn-annotate";

/// The picture's shape: the editor mints random ids, so a fixed small one
/// never meets theirs.
const PICTURE: Id = Id(1);

/// The longest picture side, in page units, that lies a page unit a pixel;
/// a longer one lies at a power-of-two fraction of its size.
pub const LONG: f64 = 1600.0;

/// The most the picture is enlarged to fit the window.
pub const FIT_ZOOM: f64 = 2.0;

/// The closest the user zooms in: a picture pixel this many CSS px.
pub const PIXEL_ZOOM: f64 = 8.0;

/// Room between the window's edges and the picture or the bar, px.
const EDGE: f32 = 20.0;

/// Room between the bar and the picture, px.
const GAP: f32 = 10.0;

/// How much of the size that would fit them the picture and its box take
/// in crop mode, leaving the rest of the window for the box to reach into.
const CROP_FIT: f64 = 0.75;

/// How far past the picture a box still crops it alone, page units: float
/// error.
const SLACK: f64 = 1e-3;

/// The canvas's margin around the picture, px: its crop handles reach into
/// it; the scrim shows through.
pub const HANDLES: f32 = 12.0;

/// A step badge's diameter, page units.
const BADGE: f64 = 24.0;

/// The bar's tools: tool, icon, name, key.
const TOOLS: [(Tool, Icon, &str, char); 7] = [
	(Tool::Select, Icon::Cursor, "stage.annotate.select", 'v'),
	(Tool::Draw, Icon::Pen, "stage.annotate.pen", 'p'),
	(Tool::Highlight, Icon::Highlighter, "stage.annotate.highlighter", 'h'),
	(Tool::Arrow, Icon::ArrowDiag, "stage.annotate.arrow", 'a'),
	(Tool::Geo(Form::Rect), Icon::Rect, "stage.annotate.rectangle", 'r'),
	(Tool::Geo(Form::Ellipse), Icon::Ellipse, "stage.annotate.ellipse", 'o'),
	(Tool::Text, Icon::Type, "stage.annotate.text", 't'),
];

/// The bar's colors, keys 1–6: name, color.
const COLORS: [(&str, Rgba8); 6] = [
	("stage.annotate.red", Rgba8([255, 59, 48, 255])),
	("stage.annotate.yellow", Rgba8([255, 204, 0, 255])),
	("stage.annotate.green", Rgba8([52, 199, 89, 255])),
	("stage.annotate.blue", Rgba8([10, 132, 255, 255])),
	("stage.annotate.black", Rgba8([17, 17, 17, 255])),
	("stage.annotate.white", Rgba8([255, 255, 255, 255])),
];

/// The open annotator, if any.
#[derive(Default)]
pub struct Annotator {
	open: Option<Drawing>,
}

impl Annotator {
	/// The canvas, while the annotator shows.
	pub fn view(&self) -> Option<&CanvasView> {
		self.open.as_ref().map(|s| &s.view)
	}

	/// The canvas, mutably.
	pub fn view_mut(&mut self) -> Option<&mut CanvasView> {
		self.open.as_mut().map(|s| &mut s.view)
	}
}

/// Where the annotated picture goes: image node `node` of surface `sf` in
/// pane `pane`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
	/// The pane.
	pub pane: u64,
	/// The surface's id (`sf`).
	pub sf:   String,
	/// The `image` node.
	pub node: String,
}

/// An op that takes the pointer over the picture while armed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
	/// Put a numbered badge where clicked.
	Steps,
	/// Pixelate a dragged box.
	Redact,
}

impl Op {
	/// Its `data-op` and `state` name.
	const fn name(self) -> &'static str {
		match self {
			Self::Steps => "steps",
			Self::Redact => "redact",
		}
	}
}

/// What a bar button puts in hand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
	/// A canvas tool.
	Tool(Tool),
	/// An op of the annotator's.
	Op(Op),
	/// Crop mode.
	Crop,
}

/// A press of an armed op.
#[derive(Clone, Debug)]
struct Press {
	/// Where, px from the pick layer's corner.
	at:      Vec2,
	/// Where, on the page.
	page:    DVec2,
	/// The contact as the canvas would take it, where it is now: a second
	/// finger hands it over to pinch ([`relay`]).
	pointer: Pointer,
}

/// Where [`follow`] last laid the edge.
#[derive(Clone, Copy, PartialEq)]
struct Edge {
	/// Its box on the stage, px.
	rect: [f32; 4],
	/// White: the box reaches past the picture.
	past: bool,
}

/// A drawing session. The dialog owns its target, layout and toolbar.
struct Drawing {
	/// The modal layer.
	layer:   PopoverHandle,
	/// The dialog owns key capture, focus and outstanding exports.
	root:    NodeId,
	/// The canvas pointer capture target while an op is armed.
	pick:    NodeId,
	/// The result's edge under the canvas ([`follow`]).
	edge:    NodeId,
	/// Where it lies now.
	edge_at: Option<Edge>,
	/// The canvas.
	view:    CanvasView,
	/// The picture's size, px.
	natural: (u32, u32),
	/// Its pixels per page unit (a power of two).
	scale:   f64,
	/// The armed op.
	op:      Option<Op>,
	/// The armed op's press under way.
	press:   Option<Press>,
	/// Crop mode was entered from the bar over this tool, which comes back
	/// when it ends.
	cropped: Option<Tool>,
	/// Crop mode's page area ([`crop_room`]), held while it lasts so the
	/// view stands still under a drag.
	room:    Option<DRect>,
}

impl Drawing {
	/// The whole picture, page units: it lies at the origin, and crop mode
	/// moves its box over it, never it.
	fn picture(&self) -> DRect {
		let (w, h) = self.natural;
		DRect::new(0.0, 0.0, f64::from(w) / self.scale, f64::from(h) / self.scale)
	}

	/// Whether page box `b` reaches past the picture: the result is white
	/// there.
	fn past(&self, b: DRect) -> bool {
		!self.picture().outset(SLACK).contains_rect(&b)
	}

	/// The page area the stage shows with `w`×`h` px of room, and the part of
	/// it the bar sits over: the result's box, or in crop mode its
	/// [`crop_room`] (held while crop mode lasts) over the picture and box.
	fn area(&mut self, w: f64, h: f64) -> Option<(DRect, DRect)> {
		let editor = self.view.editor();
		let frame = editor.frame(PICTURE)?;
		if editor.cropping().is_none() {
			return Some((frame, frame));
		}
		let both = self.picture().union(&frame);
		Some((*self.room.get_or_insert_with(|| crop_room(both, w, h)), both))
	}
}

/// Whether the annotator shows.
pub const fn is_open(app: &Tern) -> bool {
	app.annotator.open.is_some()
}

/// Shows picture `bytes` (called `name`) in the annotator over the window,
/// replacing any annotator, its result going to `target`. A picture the
/// canvas can't read says so in a toast instead.
pub fn open(app: &mut Tern, target: Target, bytes: &[u8], name: &str) {
	close(app);
	super::menus::close(app);
	let Some(asset) = Asset::image(bytes.to_vec()) else {
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Error,
			&tr!("stage.annotate.can_t_annotate_this_image"),
			&tr!("stage.annotate.tern_can_t_read_its_format"),
		);
		return;
	};
	let natural = (asset.width, asset.height);
	let scale = scale_for(natural);
	let editor = Editor::new(snapshot(asset, scale), super::canvas::seed(app, KEY));
	let ui = &mut app.ui;
	let layer = Popover::new()
		.dismiss(PopoverDismiss::None)
		.layer(stencil_ui::top_layer::LayerTier::Modal, stencil_ui::top_layer::InputTrap::Modal)
		.focus(PopoverFocus::Restore)
		.open_window_with(ui, |doc| {
			crate::view::defer(doc, |app| {
				close(app);
			});
		});
	ui.add_class(layer.root, "tn-an-host");
	if let Some(backdrop) = ui.parent(layer.root) {
		ui.add_class(backdrop, "tn-an-layer");
	}
	let title = if name.is_empty() {
		tr!("stage.annotate.annotate_image").into_owned()
	} else {
		tr!("stage.annotate.annotate", name = AsRef::<str>::as_ref(&name))
	};
	let mut stage = NodeId::default();
	let mut edge = NodeId::default();
	let mut top = NodeId::default();
	let mut bar = NodeId::default();
	let root = ui!(retain ui, layer.root =>
		<div class="tn-an" role="dialog" aria-label={title} data-theme="dark" tabindex="-1"
			on:keydown={|doc, ev| key(doc, ev)}>
			<div ref={&mut stage} class="tn-an-stage" data-theme="light">
				<div ref={&mut edge} class="tn-an-edge"/>
			</div>
			<div ref={&mut top} class="tn-an-top">
				<div ref={&mut bar} class="tn-an-bar"/>
			</div>
		</div>
	);
	ui.attach_component_sheets(stage, STAGE, [&canvas_view::SHEET]);
	ui.provide(root, target);
	ui.watch_context::<Placement>(stage, |doc, stage| {
		let Some(&Placement { rect: [x, y, w, h], .. }) = doc.context::<Placement>(stage) else {
			return;
		};
		doc.set_style(
			stage,
			InlineStyle::new()
				.with(P::Left, Length::Px(x))
				.with(P::Top, Length::Px(y))
				.with(P::Width, Length::Px(w))
				.with(P::Height, Length::Px(h)),
		);
	});
	ui.watch_context::<Placement>(top, |doc, top| {
		if let Some(&Placement { phone, inset, .. }) = doc.context::<Placement>(top) {
			let edge = if phone { P::Bottom } else { P::Top };
			doc.set_style(top, InlineStyle::new().with(edge, Length::Px(inset)));
		}
	});
	ui.watch_context::<Toolbar>(bar, toolbar);
	ui.on_action::<AnnotateAction>(root, move |doc, action| {
		let action = *action;
		crate::view::defer(doc, move |app| {
			if app.annotator.open.as_ref().is_some_and(|s| s.root == root) {
				action.run(app);
			}
		});
		true
	});
	// ⌘⏎ (Done), Escape over an armed op and Space (no panning) are the
	// annotator's wherever the keys are, ahead of the canvas.
	ui.on_capture(root, EventKind::KeyDown, captured_key);
	// The bar follows whatever the canvas did with a press.
	ui.on_capture(root, EventKind::PointerUp, move |doc, _| {
		doc.after_for(root, 0.0, move |doc| {
			doc.emit(root, AnnotateAction::Released);
		});
	});
	let view = CanvasView::mount(ui, stage, editor, Options { keys: false, chrome: false });
	// Canvas edits emit while the editor settles, including programmatic
	// edits with no enclosing input dispatch. Disarm before another Escape
	// can arrive; only the host's layout work needs the window.
	ui.receive_action::<CanvasEvent>(root, |doc, root, event| {
		if matches!(event, CanvasEvent::Changed(_)) {
			if let Some(toolbar) = doc.context::<Toolbar>(root).copied()
				&& toolbar.discard
			{
				doc.provide(root, Toolbar { discard: false, ..toolbar });
			}
			crate::view::defer(doc, move |app| {
				if app.annotator.open.as_ref().is_some_and(|s| s.root == root) {
					sync(app);
				}
			});
			return true;
		}
		let event = event.clone();
		crate::view::defer(doc, move |app| {
			if app.annotator.open.as_ref().is_some_and(|s| s.root == root) {
				super::canvas::canvas_event(app, KEY, event);
			}
		});
		true
	});
	let pick = mount_pick(ui, &view);
	ui.observe_size(root, |doc, _, _| crate::view::defer(doc, layout));
	ui.observe_size(bar, move |doc, _, size| {
		doc.set_state(root, BarHeight(size.h));
		crate::view::defer(doc, layout);
	});
	ui.set_focus_boundary(root, true);
	view.focus(ui);
	app.annotator.open = Some(Drawing {
		layer,
		root,
		pick,
		edge,
		edge_at: None,
		view,
		natural,
		scale,
		op: None,
		press: None,
		cropped: None,
		room: None,
	});
	let dots = super::phone::on(app);
	super::canvas::view_edit(app, KEY, |e, m| {
		e.set_dots(dots);
		e.run(Command::Tool(Tool::Draw));
		// Tools stay in hand after drawing, as markup tools keep them.
		e.run(Command::ToggleToolLock);
		e.set_style(StyleEdit::Color(Color::Rgba(COLORS[0].1)), m);
	});
	layout(app);
	sync(app);
	app.render();
}

#[derive(Clone, Copy, PartialEq)]
struct Toolbar {
	mode:    Mode,
	color:   Color,
	undo:    bool,
	redo:    bool,
	discard: bool,
	/// Done was pressed: the result is drawing and encoding until it reaches
	/// the program.
	saving:  bool,
}

#[derive(Clone, Copy)]
enum AnnotateAction {
	Choose(Mode),
	Paint(Rgba8),
	Run(Command),
	Cancel,
	Done,
	Sync,
	/// A press let go.
	Released,
}

impl AnnotateAction {
	fn run(self, app: &mut Tern) {
		match self {
			Self::Choose(mode) => choose(app, mode),
			Self::Paint(color) => paint(app, color),
			Self::Run(command) => {
				super::canvas::view_run(app, KEY, command);
				sync(app);
			},
			Self::Cancel => {
				close(app);
				return;
			},
			Self::Done => return done(app),
			Self::Sync => return sync(app),
			Self::Released => return released(app),
		}
		refocus(app);
	}
}

fn toolbar(doc: &mut Document, bar: NodeId) {
	let Some(&Toolbar { mode, color, undo, redo, discard, saving }) = doc.context::<Toolbar>(bar)
	else {
		return;
	};
	let ops = [
		(Icon::ListOrdered, "stage.annotate.numbered_steps", Mode::Op(Op::Steps)),
		(Icon::EyeOff, "stage.annotate.redact", Mode::Op(Op::Redact)),
		(Icon::Crop, "stage.annotate.crop", Mode::Crop),
	];
	let done_title = tr!(
		"stage.annotate.attach_the_annotated_image",
		shortcut = super::keymap::chord_label("cmd+enter"),
	);
	let flag = |on| if on { "true" } else { "false" };
	let cancel = if discard {
		tr!("stage.annotate.discard")
	} else {
		tr!("stage.annotate.cancel")
	};
	ui!(patch doc, bar =>
		<div class="tn-an-bar" role="toolbar" aria-label={tr!("stage.annotate.annotate_2")}>
			<div class="tn-an-group">
				for (tool, icon, name, k) in TOOLS, key = name {
					<button class="icon-btn tn-an-tool" class:on={mode == Mode::Tool(tool)}
						aria-pressed={flag(mode == Mode::Tool(tool))} aria-label={tr!(name)}
						title={tr!("stage.annotate.tool_shortcut", name = tr!(name), key = k.to_ascii_uppercase().to_string())}
						on:click={AnnotateAction::Choose(Mode::Tool(tool))}><i:{icon}/></button>
				}
			</div>
			<div class="tn-an-group">
				for (icon, name, op) in ops, key = name {
					<button class="icon-btn tn-an-tool" class:on={mode == op}
						aria-pressed={flag(mode == op)} aria-label={tr!(name)} title={tr!(name)}
						on:click={AnnotateAction::Choose(op)}><i:{icon}/></button>
				}
			</div>
			<div class="tn-an-group tn-an-dots" role="radiogroup" aria-label={tr!("stage.annotate.color")}>
				for ((name, value), n) in COLORS.into_iter().zip(1_u8..), key = name {
					<button class="tn-an-dot" class:on={color == Color::Rgba(value)}
						role="radio" aria-checked={flag(color == Color::Rgba(value))} aria-label={tr!(name)}
						title={tr!("stage.annotate.color_shortcut", name = tr!(name), key = n)}
						on:click={AnnotateAction::Paint(value)}>
						<i style:background-color={Rgba::from(value)}/>
					</button>
				}
			</div>
			<div class="tn-an-group">
				<button class="icon-btn tn-an-tool" disabled={!undo}
					title={tr!("stage.annotate.undo", shortcut = super::keymap::chord_label("cmd+z"))}
					aria-label={tr!("stage.annotate.undo", shortcut = super::keymap::chord_label("cmd+z"))}
					on:click={AnnotateAction::Run(Command::Undo)}><i:undo/></button>
				<button class="icon-btn tn-an-tool" disabled={!redo}
					title={tr!("stage.annotate.redo", shortcut = super::keymap::chord_label("shift+cmd+z"))}
					aria-label={tr!("stage.annotate.redo", shortcut = super::keymap::chord_label("shift+cmd+z"))}
					on:click={AnnotateAction::Run(Command::Redo)}><i:redo/></button>
			</div>
			<div class="tn-an-group tn-an-end">
				<button class="btn quiet" class:armed={discard} title={tr!("stage.annotate.discard_the_drawing_esc")}
					on:click={AnnotateAction::Cancel}>{cancel}</button>
				<button class="btn accent" class:busy={saving} title={done_title}
					aria-busy={flag(saving)} on:click={AnnotateAction::Done}>{tr!("stage.annotate.done")}</button>
			</div>
		</div>
	);
}

/// The pointer capture target sits directly over the canvas painter.
fn mount_pick(ui: &mut Document, view: &CanvasView) -> NodeId {
	let root = ui!(retain ui, view.root() => <div class="tn-an-pick" hidden/>);
	let after = ui
		.children(view.root())
		.iter()
		.position(|&n| n == view.surface())
		.and_then(|at| ui.children(view.root()).get(at + 1).copied());
	ui.insert_before(view.root(), root, after);
	for kind in [
		EventKind::PointerDown,
		EventKind::PointerMove,
		EventKind::PointerUp,
		EventKind::PointerCancel,
		EventKind::LostPointerCapture,
		EventKind::Wheel,
		EventKind::Magnify,
		EventKind::SmartMagnify,
	] {
		ui.on(root, kind, pick_event);
	}
	root
}

/// The pixels a page unit stands for: the least power of two that lays the
/// picture's longer side within [`LONG`] units.
#[expect(
	clippy::while_float,
	reason = "scale doubles each pass, so the loop ends for any finite size"
)]
fn scale_for((w, h): (u32, u32)) -> f64 {
	let long = f64::from(w.max(h));
	let mut scale = 1.0;
	while long / scale > LONG {
		scale *= 2.0;
	}
	scale
}

/// The document the annotator opens on: `asset` as a locked picture at the
/// page origin, `scale` pixels a unit, on blank paper in the clean look.
fn snapshot(asset: Asset, scale: f64) -> Snapshot {
	let (w, h) = (f64::from(asset.width) / scale, f64::from(asset.height) / scale);
	let mut picture = Shape::new(
		PICTURE,
		ZIndex::first(),
		Kind::Image(Image { asset: asset.id, w, h, crop: None }),
	);
	picture.locked = true;
	Snapshot {
		format: FORMAT,
		meta:   Meta { look: Look::Clean, paper: Paper::None },
		shapes: vec![picture],
		assets: vec![asset],
	}
}

/// Crop mode's page area in `w`×`h` px of room: `both` (the picture and its
/// box) at [`CROP_FIT`] of the size that fits them (at most [`FIT_ZOOM`]),
/// centered, the rest of the room around them for the box to reach into
/// (the canvas holds it there, [`Editor::crop`]).
fn crop_room(both: DRect, w: f64, h: f64) -> DRect {
	let zoom = ((w / both.w).min(h / both.h) * CROP_FIT).min(FIT_ZOOM);
	DRect::from_center_size(both.center(), (DVec2::new(w, h) / zoom).into())
}

struct BarHeight(f32);

#[derive(Clone, Copy, PartialEq)]
struct Placement {
	area:  DRect,
	rect:  [f32; 4],
	phone: bool,
	inset: f32,
}

/// Lays the picture out on the window when the window, the bar or the area
/// to show ([`Drawing::area`]) changed: as large as the room beside the bar
/// lets it (at most [`FIT_ZOOM`]), centered, the stage [`HANDLES`] around
/// it, the bar over the picture and its box, also in crop mode's room
/// (under them on a phone, in reach of the thumb, above the home
/// indicator). The camera fits it and is held on it
/// ([`Editor::set_frame`]): pinches, ⌘-scrolls and ⌘± zoom in up to
/// [`PIXEL_ZOOM`] and no further out than the fit, scrolls and drags pan
/// only over the picture.
fn layout(app: &mut Tern) {
	let phone = super::phone::on(app);
	let home = app.home_indicator as f32;
	let Some(shown) = app.annotator.open.as_mut() else {
		return;
	};
	let ui = &mut app.ui;
	let viewport = ui.viewport;
	let bar = ui
		.state::<BarHeight>(shown.root)
		.map_or(36.0, |h| h.0.max(36.0));
	let (above, below) = if phone {
		(EDGE, EDGE + bar + GAP + home)
	} else {
		(EDGE + bar + GAP, EDGE)
	};
	let room_w = f64::from(viewport.w - 2.0 * (EDGE + HANDLES));
	let room_h = f64::from(viewport.h - above - below - 2.0 * HANDLES);
	if room_w <= 0.0 || room_h <= 0.0 {
		return;
	}
	let Some((area, under)) = shown
		.area(room_w, room_h)
		.filter(|(a, _)| a.w > 0.0 && a.h > 0.0)
	else {
		return;
	};
	let zoom = (room_w / area.w).min(room_h / area.h).min(FIT_ZOOM);
	let (w, h) = ((area.w * zoom) as f32, (area.h * zoom) as f32);
	let x = ((viewport.w - w) / 2.0).round();
	let y = (above + HANDLES + (room_h as f32 - h) / 2.0).round();
	let placed = [x - HANDLES, y - HANDLES, w + 2.0 * HANDLES, h + 2.0 * HANDLES];
	let inset = if phone {
		EDGE + home
	} else {
		let top = y + ((under.y - area.y) * zoom) as f32;
		(top - HANDLES - GAP - bar).max(EDGE)
	};
	let refit = ui
		.context::<Placement>(shown.root)
		.is_none_or(|p| p.area != area || p.rect != placed);
	ui.provide(shown.root, Placement { area, rect: placed, phone, inset });
	ui.toggle_class(shown.root, "phone", phone);
	if !refit {
		return;
	}
	let [_, _, sw, sh] = placed;
	let pad = f64::from(HANDLES);
	let frame = Frame { area, pad, max_zoom: PIXEL_ZOOM * shown.scale };
	let fit = Camera { origin: area.origin() - DVec2::splat(pad / zoom), zoom };
	let view = DVec2::new(f64::from(sw), f64::from(sh));
	super::canvas::view_edit(app, KEY, |e, _| {
		// The stage's new size, before the canvas lays it out.
		e.set_view(view);
		e.set_frame(Some(frame));
		e.set_camera(fit);
	});
}

/// The annotator's keys ahead of the canvas: ⌘⏎ (Done) and an Escape that
/// puts an armed op away. After any key, the bar follows what it did.
fn captured_key(doc: &mut Document, ev: &mut Event) {
	let root = ev.current;
	doc.after_for(root, 0.0, move |doc| {
		doc.emit(root, AnnotateAction::Sync);
	});
	let m = ev.mods;
	let bare = !(m.primary || m.secondary || m.alt || m.shift);
	match ev.key {
		Some(Key::Enter) if m.primary && !(m.shift || m.alt || m.secondary) => {
			crate::view::defer(doc, done);
		},
		Some(Key::Escape) if bare && doc.attr(root, "data-op").is_some() => {
			crate::view::defer(doc, |app| {
				if disarm(app) {
					sync(app);
				}
			});
		},
		_ => return,
	}
	ev.prevent();
	ev.stop();
}

/// The annotator's keys the canvas left, none while its text editor has
/// them: the tools' and ops' letters, 1–6 for the colors, ⌘Z and ⇧⌘Z (⌘Y)
/// to undo and redo, ⌘= and ⌘− to zoom, ⌘0 to fit, Escape ([`escape`]).
fn key(doc: &mut Document, ev: &mut Event) {
	let (Some(k), m) = (ev.key, ev.mods) else {
		return;
	};
	if m.secondary || m.alt || doc.closest(ev.target, "input,textarea").is_some() {
		return;
	}
	if m.primary {
		let command = match k {
			Key::Char('z' | 'Z') if m.shift => Command::Redo,
			Key::Char('z') => Command::Undo,
			Key::Char('y') if !m.shift => Command::Redo,
			Key::Char('=' | '+') => Command::ZoomIn,
			Key::Char('-') => Command::ZoomOut,
			// Held on the picture, fitting what is on it fits the picture.
			Key::Char('0') => Command::ZoomToFit,
			_ => return,
		};
		crate::view::defer(doc, move |app| {
			super::canvas::view_run(app, KEY, command);
			sync(app);
		});
		ev.prevent();
		ev.stop();
		return;
	}
	let mode = match k {
		Key::Escape if !m.shift => {
			crate::view::defer(doc, |app| {
				escape(app);
			});
			None
		},
		Key::Char('#') => Some(Mode::Op(Op::Steps)),
		Key::Char('3') if m.shift => Some(Mode::Op(Op::Steps)),
		Key::Char(c @ '1'..='6') if !m.shift => {
			let color = COLORS[usize::from(c as u8 - b'1')].1;
			crate::view::defer(doc, move |app| paint(app, color));
			None
		},
		Key::Char(c) if !m.shift => match c.to_ascii_lowercase() {
			'n' => Some(Mode::Op(Op::Steps)),
			'b' => Some(Mode::Op(Op::Redact)),
			'c' => Some(Mode::Crop),
			'd' => Some(Mode::Tool(Tool::Draw)),
			c => match TOOLS.iter().find(|t| t.3 == c) {
				Some(&(tool, ..)) => Some(Mode::Tool(tool)),
				None => return,
			},
		},
		_ => return,
	};
	if let Some(mode) = mode {
		crate::view::defer(doc, move |app| choose(app, mode));
	}
	ev.prevent();
	ev.stop();
}

/// Puts `mode` in hand: a tool, an op (armed, or put away when it was), or
/// crop mode (entered, or ended when on). Every mode ends the others.
fn choose(app: &mut Tern, mode: Mode) {
	let Some(shown) = app.annotator.open.as_mut() else {
		return;
	};
	let (cropping, tool) = {
		let editor = shown.view.editor();
		(editor.cropping().is_some(), editor.tool())
	};
	let armed = shown.op;
	disarm(app);
	if cropping {
		super::canvas::view_edit(app, KEY, |e, _| e.end_crop());
		sync(app);
	}
	match mode {
		Mode::Tool(tool) => {
			super::canvas::view_run(app, KEY, Command::Tool(tool));
		},
		Mode::Op(op) if armed != Some(op) => {
			if let Some(shown) = app.annotator.open.as_mut() {
				shown.op = Some(op);
				app.ui.set_attr(shown.pick, "hidden", false);
				app.ui.set_attr(shown.root, "data-op", op.name());
			}
		},
		Mode::Op(_) => {},
		Mode::Crop if !cropping => {
			if let Some(shown) = app.annotator.open.as_mut() {
				shown.cropped = Some(tool);
			}
			super::canvas::view_edit(app, KEY, |e, _| e.crop(PICTURE));
		},
		Mode::Crop => {},
	}
	sync(app);
}

/// Sets the color of what is drawn next, and of the selection.
fn paint(app: &mut Tern, color: Rgba8) {
	if let Some(view) = super::canvas::view_cloned(app, KEY) {
		view.set_style(&mut app.ui, StyleEdit::Color(Color::Rgba(color)));
	}
	sync(app);
}

/// Gives the canvas the keys back after a press on the bar.
fn refocus(app: &mut Tern) {
	let Tern { annotator, ui, .. } = app;
	if let Some(shown) = annotator.open.as_ref() {
		shown.view.focus(ui);
	}
}

/// Puts the armed op away; whether one was armed.
fn disarm(app: &mut Tern) -> bool {
	let Some(shown) = app.annotator.open.as_mut() else {
		return false;
	};
	if shown.op.take().is_none() {
		return false;
	}
	let tracking = app
		.ui
		.take_state::<PickTracking>(shown.pick)
		.unwrap_or_default();
	if shown.press.take().is_some() || !tracking.relay.is_empty() {
		app.ui.release_pointer_capture();
	}
	for id in tracking.relay {
		shown.view.edit(&mut app.ui, |e, _| e.pointer_cancel(id));
	}
	band(&mut app.ui, shown.pick, None);
	app.ui.set_attr(shown.pick, "hidden", true);
	app.ui.remove_attr(shown.root, "data-op");
	true
}

/// Brings the annotator up to date with the canvas: the tool in hand before
/// a crop back once crop mode ended (the picture unselected), the layout
/// (crop mode shows the picture with room around it; an undo may bring a
/// crop back), and the bar's pressed mode, color, undo and redo.
fn sync(app: &mut Tern) {
	let Some(shown) = app.annotator.open.as_mut() else {
		return;
	};
	let cropping = shown.view.editor().cropping().is_some();
	if !cropping {
		shown.room = None;
		if let Some(before) = shown.cropped.take() {
			super::canvas::view_edit(app, KEY, |e, _| {
				e.select(&[]);
				e.run(Command::Tool(before));
			});
		}
	}
	layout(app);
	let Some(shown) = app.annotator.open.as_ref() else {
		return;
	};
	app.ui.toggle_class(shown.root, "cropping", cropping);
	let editor = shown.view.editor();
	let mode = match (shown.op, cropping) {
		(Some(op), _) => Mode::Op(op),
		(None, true) => Mode::Crop,
		(None, false) => Mode::Tool(editor.tool()),
	};
	let style = editor.style();
	let color = if editor.tool() == Tool::Highlight {
		style.marker
	} else {
		style.color
	};
	let (discard, saving) = app
		.ui
		.context::<Toolbar>(shown.root)
		.map_or((false, false), |bar| (bar.discard, bar.saving));
	app.ui.provide(shown.root, Toolbar {
		mode,
		color,
		undo: editor.can(Command::Undo),
		redo: editor.can(Command::Redo),
		discard,
		saving,
	});
}

/// A press let go: a crop box left at the edge of crop mode's room gets
/// more room around it ([`crop_room`] again); then [`sync`].
fn released(app: &mut Tern) {
	if let Some(shown) = app.annotator.open.as_mut()
		&& let Some(room) = shown.room
	{
		let editor = shown.view.editor();
		let slack = 1.0 / editor.camera().zoom;
		if editor
			.frame(PICTURE)
			.is_some_and(|b| !room.outset(-slack).contains_rect(&b))
		{
			shown.room = None;
		}
	}
	sync(app);
}

/// Lays the result's edge under its box as the camera shows it.
///
/// The edge (`.tn-an-edge`) is the result's ring and shadow, white where
/// the box reaches past the picture, kept to the stage. Every app frame
/// calls it, as the camera also moves on its own (glides, pinches).
pub fn follow(app: &mut Tern) {
	let Tern { annotator, ui, .. } = app;
	let Some(shown) = annotator.open.as_mut() else {
		return;
	};
	let Some(&Placement { rect: [_, _, w, h], .. }) = ui.context::<Placement>(shown.root) else {
		return;
	};
	let (b, camera) = {
		let editor = shown.view.editor();
		let Some(b) = editor.frame(PICTURE) else {
			return;
		};
		(b, editor.camera())
	};
	let lo = camera.to_view(b.origin()).as_vec2().max(Vec2::ZERO);
	let hi = camera.to_view(b.max()).as_vec2().min(Vec2::new(w, h));
	let size = (hi - lo).max(Vec2::ZERO);
	let edge = Edge { rect: [lo.x, lo.y, size.x, size.y], past: shown.past(b) };
	if shown.edge_at == Some(edge) {
		return;
	}
	shown.edge_at = Some(edge);
	let mut style = InlineStyle::new()
		.with(P::Left, Length::Px(lo.x))
		.with(P::Top, Length::Px(lo.y))
		.with(P::Width, Length::Px(size.x))
		.with(P::Height, Length::Px(size.y));
	if edge.past {
		// The page the result is painted on: the canvas's light one.
		style = style.with(P::BackgroundColor, Theme::new(false).chrome.page);
	}
	ui.set_style(shown.edge, style);
}

/// The pick layer's input while an op is armed: Redact's box and Steps'
/// click from the pointer, a pen or one finger. A second finger hands both
/// to the canvas ([`relay`]), which pinches and pans the picture (or takes
/// a two-finger tap as undo); wheel, trackpad pinch and smart zoom go on to
/// its camera.
#[derive(Default)]
struct PickTracking {
	press: Option<u32>,
	relay: Vec<u32>,
}

/// Synchronous pick-layer event handler; extracts event geometry and handles
/// capture/prevent/stop before deferring editor mutations onto `&mut Tern`.
fn pick_event(doc: &mut Document, ev: &mut Event) {
	let pick = ev.current;
	let origin = doc.rect(pick).raw().origin();
	let at = Vec2::new(ev.x, ev.y) - origin;
	let id = ev.pointer.id;
	let contact = canvas_view::button(ev).map(|button| canvas_view::pointer(ev, origin, button));
	let mut tracking = doc.take_state::<PickTracking>(pick).unwrap_or_default();
	match ev.kind {
		EventKind::PointerDown => {
			let Some(pointer) = contact.filter(|_| ev.button == PointerButton::Primary) else {
				doc.set_state(pick, tracking);
				return;
			};
			ev.keep_focus();
			ev.prevent();
			ev.stop();
			let relay = pointer.device == PointerType::Touch
				&& (tracking.press.is_some() || !tracking.relay.is_empty());
			if relay {
				if let Some(first_id) = tracking.press.take() {
					tracking.relay.push(first_id);
				}
				tracking.relay.push(pointer.id);
			} else if tracking.press.is_none() {
				tracking.press = Some(pointer.id);
				doc.set_pointer_capture(pick);
			}
			doc.set_state(pick, tracking);
			pick_defer(doc, pick, move |app| pick_down(app, at, pointer, relay));
		},
		EventKind::PointerMove => {
			let relayed = tracking.relay.contains(&id);
			doc.set_state(pick, tracking);
			pick_defer(doc, pick, move |app| {
				if relayed {
					if let Some(pointer) = contact {
						relay(app, None, Relay::Move(pointer));
					}
				} else {
					pick_move(app, at, id, contact);
				}
			});
		},
		EventKind::PointerUp => {
			if let Some(pos) = tracking.relay.iter().position(|&r| r == id) {
				tracking.relay.swap_remove(pos);
				if tracking.relay.is_empty() {
					doc.release_pointer_capture();
				}
				doc.set_state(pick, tracking);
				if let Some(pointer) = contact {
					pick_defer(doc, pick, move |app| relay(app, None, Relay::Up(pointer)));
				}
				return;
			}
			if tracking.press == Some(id) {
				tracking.press = None;
				ev.stop();
				doc.release_pointer_capture();
				doc.set_state(pick, tracking);
				pick_defer(doc, pick, move |app| pick_up(app, at, id));
				return;
			}
			doc.set_state(pick, tracking);
		},
		EventKind::PointerCancel | EventKind::LostPointerCapture => {
			let relayed = tracking.relay.contains(&id);
			if let Some(pos) = tracking.relay.iter().position(|&r| r == id) {
				tracking.relay.swap_remove(pos);
				if tracking.relay.is_empty() {
					doc.release_pointer_capture();
				}
			} else if tracking.press == Some(id) {
				tracking.press = None;
			}
			doc.set_state(pick, tracking);
			pick_defer(doc, pick, move |app| {
				if relayed {
					relay(app, None, Relay::Cancel(id));
				} else {
					pick_cancel(app, id);
				}
			});
		},
		EventKind::Wheel if tracking.press.is_none() => {
			ev.prevent();
			ev.stop();
			let (delta, precise, mods, time) = (ev.delta.as_dvec2(), ev.precise, ev.mods, ev.time);
			doc.set_state(pick, tracking);
			pick_defer(doc, pick, move |app| {
				super::canvas::view_edit(app, KEY, |e, _| {
					e.wheel(at.as_dvec2(), delta, precise, mods, time);
				});
			});
		},
		EventKind::Magnify if tracking.press.is_none() => {
			ev.prevent();
			ev.stop();
			let (scale, phase, time) = (f64::from(ev.scale), canvas_view::phase(ev.phase), ev.time);
			doc.set_state(pick, tracking);
			pick_defer(doc, pick, move |app| {
				super::canvas::view_edit(app, KEY, |e, _| {
					e.magnify(at.as_dvec2(), scale, phase, time);
				});
			});
		},
		EventKind::SmartMagnify if tracking.press.is_none() => {
			ev.prevent();
			ev.stop();
			let time = ev.time;
			doc.set_state(pick, tracking);
			pick_defer(doc, pick, move |app| {
				super::canvas::view_edit(app, KEY, |e, _| {
					e.smart_magnify(at.as_dvec2(), time);
				});
			});
		},
		_ => doc.set_state(pick, tracking),
	}
}

fn pick_defer(doc: &mut Document, pick: NodeId, f: impl FnOnce(&mut Tern) + 'static) {
	crate::view::defer(doc, move |app| {
		if app
			.annotator
			.open
			.as_ref()
			.is_some_and(|s| s.pick == pick && s.op.is_some())
		{
			f(app);
		}
	});
}

fn pick_down(app: &mut Tern, at: Vec2, pointer: Pointer, relayed: bool) {
	let Some(shown) = app.annotator.open.as_mut() else {
		return;
	};
	let Some(op) = shown.op else {
		return;
	};
	if relayed {
		let first = shown.press.take();
		band(&mut app.ui, shown.pick, None);
		relay(app, first.map(|p| p.pointer), Relay::Down(pointer));
		return;
	}
	if shown.press.is_some() {
		return;
	}
	let page = shown.view.editor().camera().to_page(at.as_dvec2());
	shown.press = Some(Press { at, page, pointer });
	if op == Op::Redact {
		band(&mut app.ui, shown.pick, Some((at, at)));
	}
}

fn pick_move(app: &mut Tern, at: Vec2, id: u32, contact: Option<Pointer>) {
	let Some(shown) = app.annotator.open.as_mut() else {
		return;
	};
	let Some(op) = shown.op else {
		return;
	};
	let Some(press) = shown.press.as_mut().filter(|p| p.pointer.id == id) else {
		return;
	};
	if let Some(pointer) = contact {
		press.pointer = pointer;
	}
	if op == Op::Redact {
		band(&mut app.ui, shown.pick, Some((press.at, at)));
	}
}

fn pick_up(app: &mut Tern, at: Vec2, id: u32) {
	let Some(shown) = app.annotator.open.as_mut() else {
		return;
	};
	let Some(op) = shown.op else {
		return;
	};
	let Some(press) = shown.press.take_if(|p| p.pointer.id == id) else {
		return;
	};
	band(&mut app.ui, shown.pick, None);
	let page = shown.view.editor().camera().to_page(at.as_dvec2());
	match op {
		// A box too small to see is no drag: nothing to hide.
		Op::Redact if (at - press.at).abs().min_element() >= 3.0 => {
			redact(app, DRect::from_corners(press.page, page));
		},
		Op::Redact => {},
		Op::Steps => place_step(app, press.page),
	}
	sync(app);
}

fn pick_cancel(app: &mut Tern, id: u32) {
	let Some(shown) = app.annotator.open.as_mut() else {
		return;
	};
	if shown.press.take_if(|p| p.pointer.id == id).is_some() {
		band(&mut app.ui, shown.pick, None);
	}
}

/// A touch contact [`relay`] hands to the canvas.
enum Relay {
	/// It pressed.
	Down(Pointer),
	/// It moved.
	Move(Pointer),
	/// It lifted.
	Up(Pointer),
	/// It was taken away.
	Cancel(u32),
}

/// Hands touch contact `contact` to the canvas, as the canvas would have
/// taken it from its own painter: `first`, the finger an op's press held,
/// goes down there first, where it is now, so a second finger makes a
/// pinch of the two. The relayed contacts are the canvas's until they
/// lift.
fn relay(app: &mut Tern, first: Option<Pointer>, contact: Relay) {
	super::canvas::view_edit(app, KEY, |e, _| {
		if let Some(first) = &first {
			e.pointer_down(first);
		}
		match &contact {
			Relay::Down(p) => e.pointer_down(p),
			Relay::Move(p) => e.pointer_move(p),
			Relay::Up(p) => e.pointer_up(p),
			Relay::Cancel(id) => e.pointer_cancel(*id),
		}
	});
}

/// Patches Redact's selection box in untransformed pick-layer pixels.
fn band(ui: &mut Document, pick: NodeId, points: Option<(Vec2, Vec2)>) {
	let mut rect = NodeId::default();
	ui!(patch ui, pick =>
		<div class="tn-an-pick">
			if points.is_some() {
				<div ref={&mut rect} class="tn-an-band"/>
			}
		</div>
	);
	if let Some((a, b)) = points {
		let (min, max) = (a.min(b), a.max(b));
		ui.set_style(
			rect,
			InlineStyle::new()
				.with(P::Left, Length::Px(min.x))
				.with(P::Top, Length::Px(min.y))
				.with(P::Width, Length::Px(max.x - min.x))
				.with(P::Height, Length::Px(max.y - min.y)),
		);
	}
}

/// Redact: pixelates the picture's pixels under page box `area`, as one
/// undo step. A box off the picture does nothing; a picture that won't
/// decode or encode again says so.
fn redact(app: &mut Tern, area: DRect) {
	let Some(scale) = app.annotator.open.as_ref().map(|s| s.scale) else {
		return;
	};
	let done = super::canvas::view_edit(app, KEY, |e, m| -> Result<bool, String> {
		let Some((bytes, pixels)) = picture_pixels(e.doc(), area) else {
			return Ok(false);
		};
		let format = stencil_image::Format::sniff(&bytes)
			.ok_or_else(|| tr!("stage.annotate.tern_can_t_read_the_picture_s").into_owned())?;
		let mut bitmap = stencil_image::decode(format, &bytes, stencil_image::Limits::NONE)
			.map_err(|error| error.to_string())?;
		pixelate(&mut bitmap, pixels, block(pixels, scale));
		let mut png = Vec::new();
		stencil_image::encode_png(bitmap.width, bitmap.height, &bitmap.pixels, &mut png)
			.map_err(|error| error.to_string())?;
		let mut batch = e.batch(m);
		let repainted = batch
			.lock(&[PICTURE], false)
			.and_then(|()| batch.repaint(PICTURE, png))
			.and_then(|()| batch.lock(&[PICTURE], true));
		match repainted {
			Ok(()) => Ok(true),
			Err(error) => {
				batch.abandon();
				Err(error.to_string())
			},
		}
	});
	if let Some(Err(error)) = done {
		tracing::warn!(%error, "the picture was not redacted");
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Error,
			&tr!("stage.annotate.can_t_redact_the_picture"),
			&error,
		);
	}
}

/// The picture's encoded pixels and the source pixel box `[x0, y0, x1,
/// y1)` page box `area` covers of it, kept to the part its crop shows;
/// `None` when the box shows none of it.
fn picture_pixels(doc: &Doc, area: DRect) -> Option<(std::sync::Arc<[u8]>, [u32; 4])> {
	let shape = doc.shape(PICTURE)?;
	let Kind::Image(image) = &shape.kind else {
		return None;
	};
	let asset = doc.asset(image.asset)?;
	let (nw, nh) = (f64::from(asset.width), f64::from(asset.height));
	let crop = image.crop.unwrap_or(Crop { x: 0.0, y: 0.0, w: nw, h: nh });
	let per = DVec2::new(crop.w / image.w, crop.h / image.h);
	let at = |page: DVec2| (page - DVec2::new(shape.x, shape.y)) * per + DVec2::new(crop.x, crop.y);
	let (lo, hi) = (at(area.origin()), at(area.max()));
	let x0 = lo.x.max(crop.x).floor().max(0.0);
	let y0 = lo.y.max(crop.y).floor().max(0.0);
	let x1 = hi.x.min(crop.x + crop.w).ceil().min(nw);
	let y1 = hi.y.min(crop.y + crop.h).ceil().min(nh);
	(x1 > x0 && y1 > y0).then(|| (asset.bytes.clone(), [x0 as u32, y0 as u32, x1 as u32, y1 as u32]))
}

/// Redact's block side for source box `[x0, y0, x1, y1)` of a picture at
/// `scale` pixels a page unit: a third of its shorter side, at least 8
/// page units' worth (so a line of text is two or three blocks high) and
/// at most 48 px.
fn block([x0, y0, x1, y1]: [u32; 4], scale: f64) -> u32 {
	let least = (8.0 * scale) as u32;
	((x1 - x0).min(y1 - y0) / 3).clamp(least, least.max(48))
}

/// Pixelates source box `[x0, y0, x1, y1)` of `bitmap` in place: each
/// `block`-px square (from the box's corner) takes its pixels' average
/// color, nudged lighter or darker by a fixed amount of its own, so the
/// blocks can't be matched back to text rendered under them.
fn pixelate(bitmap: &mut Bitmap, [x0, y0, x1, y1]: [u32; 4], block: u32) {
	let block = block.max(1);
	let width = bitmap.width as usize;
	for by in (y0..y1).step_by(block as usize) {
		for bx in (x0..x1).step_by(block as usize) {
			let (ex, ey) = ((bx + block).min(x1), (by + block).min(y1));
			let mut sum = [0u64; 4];
			for y in by..ey {
				for x in bx..ex {
					let Rgba8(px) = bitmap.pixels[y as usize * width + x as usize];
					for (s, c) in sum.iter_mut().zip(px) {
						*s += u64::from(c);
					}
				}
			}
			let n = u64::from((ex - bx) * (ey - by));
			let nudge = noise(bx, by);
			let avg = sum.map(|s| (s / n) as u8);
			let shade = |c: u8| c.saturating_add_signed(nudge);
			let color = Rgba8([shade(avg[0]), shade(avg[1]), shade(avg[2]), avg[3]]);
			for y in by..ey {
				let row = y as usize * width;
				bitmap.pixels[row + bx as usize..row + ex as usize].fill(color);
			}
		}
	}
}

/// Block `(x, y)`'s fixed nudge, −12..=12.
fn noise(x: u32, y: u32) -> i8 {
	let mut z = ((u64::from(x) << 32) | u64::from(y)).wrapping_add(0x9e37_79b9_7f4a_7c15);
	z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
	z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
	((z ^ (z >> 31)) % 25) as i8 - 12
}

/// Steps: a numbered badge centered on page point `at`, one past the
/// highest number on the picture: the number and its ring in the color in
/// hand on a white disc (a black one for white).
fn place_step(app: &mut Tern, at: DVec2) {
	super::canvas::view_edit(app, KEY, |e, m| {
		let color = e.style().color;
		let white = Color::Rgba(COLORS[5].1);
		let disc = if color == white {
			Color::Rgba(COLORS[4].1)
		} else {
			white
		};
		let style = [
			StyleEdit::Color(color),
			StyleEdit::Fill(Some(disc)),
			StyleEdit::FillStyle(Some(FillStyle::Solid)),
			StyleEdit::Width(3.0),
			StyleEdit::Dash(Dash::Solid),
			StyleEdit::Opacity(1.0),
			StyleEdit::FontSize(13.0),
			StyleEdit::Bold(true),
			StyleEdit::Align(Align::Center),
			StyleEdit::VAlign(VAlign::Middle),
		];
		let label = (last_step(e.doc()) + 1).to_string();
		let rect = DRect::new(at.x - BADGE / 2.0, at.y - BADGE / 2.0, BADGE, BADGE);
		let make = Make::Geo { form: Form::Ellipse, rect, label };
		if let Err(error) = e.batch(m).add(make, &style) {
			tracing::warn!(%error, "the step badge was not placed");
		}
	});
}

/// The highest number a step badge shows: an ellipse whose label is a
/// number (a badge renumbered by hand counts as its new number); 0 with
/// none.
fn last_step(doc: &Doc) -> u32 {
	doc.paint_order()
		.iter()
		.filter_map(|&id| match &doc.shape(id)?.kind {
			Kind::Geo(g) if g.form == Form::Ellipse => g.label.text.trim().parse::<u32>().ok(),
			_ => None,
		})
		.max()
		.unwrap_or(0)
}

/// Escape: puts an armed op away; else closes an annotator with nothing
/// drawn; with a drawing, the first arms Cancel (it reads Discard) and the
/// second discards. Whether the annotator was open.
pub fn escape(app: &mut Tern) -> bool {
	if disarm(app) {
		sync(app);
		return true;
	}
	let Some(shown) = app.annotator.open.as_ref() else {
		return false;
	};
	if shown.view.editor().history().can_undo()
		&& let Some(toolbar) = app.ui.context::<Toolbar>(shown.root).copied()
		&& !toolbar.discard
	{
		app.ui
			.provide(shown.root, Toolbar { discard: true, ..toolbar });
		return true;
	}
	close(app);
	true
}

/// What the canvas tells the annotator of its own (the rest goes as a
/// canvas block's does, [`super::canvas`]); whether it took `event`.
///
/// Edits are consumed at the dialog. The object menu and the phone's
/// style sheet have no place here. The bar follows every event.
pub fn canvas_event(app: &mut Tern, event: &CanvasEvent) -> bool {
	if let Some(root) = app.annotator.open.as_ref().map(|o| o.root) {
		app.ui.after_for(root, 0.0, move |doc| {
			doc.emit(root, AnnotateAction::Sync);
		});
	}
	match event {
		CanvasEvent::Changed(_)
		| CanvasEvent::Menu { .. }
		| CanvasEvent::Minimap(_)
		| CanvasEvent::Styling(_)
		| CanvasEvent::More(_) => true,
		_ => false,
	}
}

/// Done: draws the result ([`picture`]), then sends it to the program and
/// closes ([`deliver`]). A program that went in the meantime, or a result
/// that does not draw, says so and keeps the annotator open.
fn done(app: &mut Tern) {
	let Some(root) = app.annotator.open.as_ref().map(|s| s.root) else {
		return;
	};
	let Some(target) = app.ui.context::<Target>(root).cloned() else {
		return;
	};
	if app
		.ui
		.context::<Toolbar>(root)
		.is_some_and(|bar| bar.saving)
	{
		return;
	}
	disarm(app);
	// The text being typed lands in the document first, and a crop under way
	// stays as it is.
	super::canvas::view_edit(app, KEY, |e, _| {
		if e.editing().is_some() {
			e.key_down(&Key::Escape, stencil_ui::Modifiers::default());
		}
		e.end_crop();
	});
	let listening = app
		.session
		.pane(target.pane)
		.and_then(|p| p.term.as_ref())
		.is_some_and(|t| {
			t.screen()
				.surfaces()
				.iter()
				.any(|s| s.id() == target.sf && s.is_open() && s.listens())
		});
	if !listening {
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Error,
			&tr!("stage.annotate.can_t_attach_the_annotated_image"),
			&tr!("stage.annotate.the_program_that_showed_it_is_gone"),
		);
		return;
	}
	let picture = match picture(app) {
		Ok(picture) => picture,
		Err(error) => {
			attach_failed(app, &error);
			return;
		},
	};
	let size = picture.size;
	set_saving(app, root, true);
	app.ui.picture_for(root, picture, move |doc, pixels| {
		crate::view::defer(doc, move |app| {
			if app.annotator.open.as_ref().is_some_and(|s| s.root == root) {
				deliver(app, &target, size, pixels);
			}
		});
	});
}

/// Sends the program at `target` the drawn result, `pixels` of a `size`
/// picture, and closes; nothing when the annotator closed meanwhile (or
/// went to another picture). A result that does not encode says so and
/// keeps the annotator open.
fn deliver(app: &mut Tern, target: &Target, size: [u32; 2], pixels: Option<PremulBitmap>) {
	let event = match change(size, pixels) {
		Ok(value) => json!({"ev": "change", "sf": target.sf, "id": target.node, "value": value}),
		Err(error) => {
			attach_failed(app, &error);
			return;
		},
	};
	if let Some(term) = app
		.session
		.pane_mut(target.pane)
		.and_then(|p| p.term.as_mut())
	{
		term.respond(|s| s.surface_event(&event));
	}
	close(app);
}

/// Shows Done busy (`on`) from the press until the result reaches the
/// program, or not after it failed.
fn set_saving(app: &mut Tern, root: NodeId, on: bool) {
	if let Some(toolbar) = app.ui.context::<Toolbar>(root).copied()
		&& toolbar.saving != on
	{
		app.ui.provide(root, Toolbar { saving: on, ..toolbar });
	}
}

/// Says the result could not be attached, and why; Done is ready again.
fn attach_failed(app: &mut Tern, error: &str) {
	if let Some(root) = app.annotator.open.as_ref().map(|s| s.root) {
		set_saving(app, root, false);
	}
	stencil_kit::toast_level(
		&mut app.ui,
		ToastLevel::Error,
		&tr!("stage.annotate.can_t_attach_the_annotated_image"),
		error,
	);
}

/// The result to draw: the picture as cropped with what was drawn over it
/// (what reaches past its edges cut off), at its own pixels, in the light
/// theme the annotator draws in; on its white page once the box reaches
/// past the picture.
fn picture(app: &mut Tern) -> Result<Picture, String> {
	let Tern { annotator, ui, .. } = app;
	let shown = annotator
		.open
		.as_ref()
		.ok_or_else(|| tr!("stage.annotate.the_annotator_closed").into_owned())?;
	let editor = shown.view.editor();
	let frame = editor
		.frame(PICTURE)
		.ok_or_else(|| tr!("stage.annotate.the_picture_is_gone").into_owned())?;
	let background = shown.past(frame);
	// On whole pixels.
	let scale = shown.scale;
	let (x0, y0) = ((frame.x * scale).floor() / scale, (frame.y * scale).floor() / scale);
	let (x1, y1) =
		(((frame.x + frame.w) * scale).ceil() / scale, ((frame.y + frame.h) * scale).ceil() / scale);
	let frame = DRect::new(x0, y0, x1 - x0, y1 - y0);
	let options = export::Options { padding: 0.0, background, frame: Some(frame) };
	export::picture(editor.doc(), None, false, &options, &mut ui.fonts, scale as f32)
		.map_err(|error| error.to_string())
}

/// The drawn result, `pixels` of a `size` picture ([`picture`]), as the
/// `change` value, `{mime, data, w, h}`.
fn change(size: [u32; 2], pixels: Option<PremulBitmap>) -> Result<Value, String> {
	let [width, height] = size;
	let bitmap = pixels
		.ok_or_else(|| export::ExportError::Raster { width, height }.to_string())?
		.unpremultiply();
	let (mime, bytes) = super::window::encoded(bitmap.width, bitmap.height, &bitmap.pixels, None)
		.ok_or_else(|| tr!("stage.annotate.the_picture_did_not_encode").into_owned())?;
	Ok(json!({"mime": mime, "data": STANDARD.encode(bytes), "w": bitmap.width, "h": bitmap.height}))
}

/// Closes the annotator, dropping what was drawn, and gives focus back to
/// what had it before (else the grid); whether it was open.
pub fn close(app: &mut Tern) -> bool {
	let Some(shown) = app.annotator.open.take() else {
		return false;
	};
	if shown.press.is_some()
		|| app
			.ui
			.state::<PickTracking>(shown.pick)
			.is_some_and(|t| !t.relay.is_empty())
	{
		app.ui.release_pointer_capture();
	}
	shown.view.remove(&mut app.ui);
	shown.layer.close(&mut app.ui);
	let focused = app.ui.focused();
	super::stage::return_focus(app, focused);
	app.render();
	true
}

/// Whether the canvas holds the keys outside its text editor: what its
/// copy, cut and paste take ([`super::canvas`]).
pub fn holds_keys(app: &Tern) -> bool {
	let (Some(view), Some(focused)) = (app.annotator.view(), app.ui.focused()) else {
		return false;
	};
	view.holds_focus(&app.ui) && app.ui.closest(focused, "input,textarea").is_none()
}

/// What the annotator shows, for `state`.
///
/// Where its result goes, the picture's size and scale, the stage's box,
/// the tool, the armed op, crop mode, whether the result reaches past the
/// picture and the shapes drawn.
pub fn state(app: &Tern) -> Value {
	let Some(shown) = app.annotator.open.as_ref() else {
		return Value::Null;
	};
	let editor = shown.view.editor();
	json!({
		"pane": app.ui.context::<Target>(shown.root).map(|t| t.pane),
		"node": app.ui.context::<Target>(shown.root).map(|t| t.node.as_str()),
		"size": [shown.natural.0, shown.natural.1],
		"scale": shown.scale,
		"stage": app.ui.context::<Placement>(shown.root).map(|p| p.rect),
		"zoom": editor.camera().zoom,
		"tool": format!("{:?}", editor.tool()),
		"op": shown.op.map(Op::name),
		"cropping": editor.cropping().is_some(),
		"past": editor.frame(PICTURE).is_some_and(|b| shown.past(b)),
		"drawn": editor.doc().paint_order().len().saturating_sub(1),
		"discard": app.ui.context::<Toolbar>(shown.root).is_some_and(|bar| bar.discard),
	})
}

#[cfg(test)]
use stencil_ui::gfx;
#[cfg(test)]
#[path = "../../../../lib/gfx/tests/support/device.rs"]
mod test_gpu;

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{session::Session, settings::Settings, view::canvas};

	test_gpu::batch!(shared_device_regressions:
		the_result_is_the_picture_with_what_was_drawn_over_it,
		a_large_picture_comes_back_at_its_own_pixels,
		redact_pixelates_the_pixels_under_the_box,
		a_box_past_the_picture_comes_back_white_there,
	);

	/// The picture's colors: blue, with a white stripe down columns 12–15.
	const BLUE: Rgba8 = Rgba8([20, 60, 200, 255]);
	const WHITE: Rgba8 = Rgba8([255, 255, 255, 255]);

	/// A `w`×`h` PNG: [`BLUE`] with a [`WHITE`] stripe down columns 12–15.
	fn png(w: u32, h: u32) -> Vec<u8> {
		let pixels: Vec<Rgba8> = (0..w * h)
			.map(|i| {
				if (12..16).contains(&(i % w)) {
					WHITE
				} else {
					BLUE
				}
			})
			.collect();
		let mut png = Vec::new();
		stencil_image::encode_png(w, h, &pixels, &mut png).expect("a PNG");
		png
	}

	/// A 1280×800 window on an ephemeral session, the annotator open on
	/// `png`.
	fn annotating(png: &[u8]) -> Tern {
		let settings = Settings { shell: String::from("/bin/sh"), ..Default::default() };
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		app.render();
		let target = Target { pane: 0, sf: String::from("s1"), node: String::from("img") };
		open(&mut app, target, png, "Image #1");
		assert!(is_open(&app));
		app
	}

	/// A red-filled rectangle over `rect` (one undo step).
	fn rect(app: &mut Tern, rect: DRect) -> Id {
		canvas::view_edit(app, KEY, |e, m| {
			let fill = StyleEdit::Fill(Some(Color::Rgba(COLORS[0].1)));
			let make = Make::Geo { form: Form::Rect, rect, label: String::new() };
			e.batch(m).add(make, &[fill]).expect("drawn")
		})
		.expect("the canvas shows")
	}

	/// The result, drawn on the GPU and decoded.
	fn result(app: &mut Tern) -> Bitmap {
		let picture = picture(app).expect("it renders");
		let gpu = test_gpu::device().expect("GPU");
		let mut renderer = gfx::Renderer::new(&gpu);
		let pixels = stencil_ui::picture::render(&gpu, &mut renderer, &mut app.ui.fonts, &picture);
		let value = change(picture.size, pixels).expect("it encodes");
		let bytes = STANDARD
			.decode(value["data"].as_str().expect("base64 data"))
			.expect("base64");
		assert_eq!(value["mime"], "image/png");
		let back =
			stencil_image::decode(stencil_image::Format::Png, &bytes, stencil_image::Limits::NONE)
				.expect("a PNG");
		assert_eq!(
			(value["w"].as_u64(), value["h"].as_u64()),
			(Some(u64::from(back.width)), Some(u64::from(back.height)))
		);
		back
	}

	fn near(a: Rgba8, b: Rgba8) -> bool {
		a.0.iter().zip(b.0).all(|(x, y)| x.abs_diff(y) <= 2)
	}

	/// Window px of page point `p` on the stage.
	fn on_window(app: &Tern, p: DVec2) -> (f32, f32) {
		let shown = app.annotator.open.as_ref().expect("shown");
		let [x, y, ..] = app
			.ui
			.context::<Placement>(shown.root)
			.expect("laid out")
			.rect;
		let v = shown.view.editor().camera().to_view(p);
		(x + v.x as f32, y + v.y as f32)
	}

	/// A mouse press at page point `from` dragged to `to` and let go.
	fn drag(app: &mut Tern, from: DVec2, to: DVec2) {
		app.render();
		let ((x0, y0), (x1, y1)) = (on_window(app, from), on_window(app, to));
		let (button, pointer) = (PointerButton::Primary, stencil_ui::Pointer::MOUSE);
		let mods = stencil_ui::Modifiers::default();
		let send = |app: &mut Tern, input| {
			app.ui.handle_input(input);
			app.ui.run_callbacks();
			app.drain_deferred();
		};
		send(app, stencil_ui::InputEvent::PointerDown {
			x: x0,
			y: y0,
			button,
			clicks: 1,
			pointer,
			mods,
		});
		for k in [0.5, 1.0] {
			let (x, y) = (x0 + (x1 - x0) * k, y0 + (y1 - y0) * k);
			send(app, stencil_ui::InputEvent::PointerMove { x, y, pointer, mods });
		}
		send(app, stencil_ui::InputEvent::PointerUp { x: x1, y: y1, button, pointer, mods });
		let now = app.ui.now + 16.0;
		app.ui.update(now);
		app.ui.run_callbacks();
		app.drain_deferred();
	}

	/// The result's box, page units.
	fn framed(app: &Tern) -> DRect {
		app.annotator
			.view()
			.and_then(|v| v.editor().frame(PICTURE))
			.expect("the picture")
	}

	fn same(a: DRect, b: DRect) -> bool {
		[a.x - b.x, a.y - b.y, a.w - b.w, a.h - b.h]
			.iter()
			.all(|d| d.abs() < 1e-3)
	}

	/// The picture is enlarged to the room under the bar (at most
	/// [`FIT_ZOOM`]) and centered, the camera showing exactly it with the
	/// handles' margin around it; zooming in stays on the picture, and
	/// zooming out stops at the fit.
	#[test]
	fn the_picture_fills_the_room_and_the_camera_shows_just_it() {
		let app = annotating(&png(400, 100));
		let [x, y, w, h] =
			serde_json::from_value::<[f32; 4]>(state(&app)["stage"].clone()).expect("laid out");
		assert_eq!((w, h), (800.0 + 2.0 * HANDLES, 200.0 + 2.0 * HANDLES), "at most twice");
		assert_eq!(x + w / 2.0, 640.0, "centered");
		assert!(y > EDGE, "under the bar");
		let editor = app.annotator.view().expect("shown").editor();
		let corner = editor.camera().to_view(DVec2::ZERO);
		assert_eq!(corner, DVec2::splat(f64::from(HANDLES)));
		drop(editor);
		let mut app = app;
		canvas::view_edit(&mut app, KEY, |e, _| {
			// Zoomed 4× about a point near the right edge, the view stays on
			// the picture; zoomed out past the fit, it stops at the fit.
			e.set_camera(Camera { origin: DVec2::new(390.0, 0.0), zoom: 4.0 });
			let c = e.camera();
			assert!((c.origin.x + 824.0 / 4.0 - 403.0).abs() < 1e-9, "{c:?}");
			e.set_camera(Camera { origin: DVec2::ZERO, zoom: 0.5 });
			assert_eq!(e.camera().zoom, 2.0);
		});
	}

	/// Drawing keeps the result at the picture's size, the picture under it
	/// kept; what reaches past the edge is cut off.
	#[cfg_attr(not(target_os = "macos"), test)]
	fn the_result_is_the_picture_with_what_was_drawn_over_it() {
		let mut app = annotating(&png(40, 30));
		rect(&mut app, DRect::new(20.0, 10.0, 30.0, 10.0));
		let back = result(&mut app);
		assert_eq!((back.width, back.height), (40, 30), "nothing past the edge");
		assert!(near(back.pixel(2, 2), BLUE), "kept: {:?}", back.pixel(2, 2));
		assert!(near(back.pixel(13, 2), WHITE), "kept: {:?}", back.pixel(13, 2));
		assert!(!near(back.pixel(25, 15), BLUE), "drawn over: {:?}", back.pixel(25, 15));
	}

	/// A long picture lies at a fraction of its size on the page; the result
	/// still has every pixel.
	#[cfg_attr(not(target_os = "macos"), test)]
	fn a_large_picture_comes_back_at_its_own_pixels() {
		assert_eq!(scale_for((1600, 900)), 1.0);
		assert_eq!(scale_for((3456, 2234)), 4.0);
		let mut app = annotating(&png(1800, 20));
		assert_eq!(state(&app)["scale"], 2.0);
		let back = result(&mut app);
		assert_eq!((back.width, back.height), (1800, 20));
		assert!(near(back.pixel(13, 10), WHITE), "{:?}", back.pixel(13, 10));
	}

	/// Redact pixelates only the box, in blocks, for real: the stripe under
	/// it is gone from the result, the rest kept; undo brings it back.
	#[cfg_attr(not(target_os = "macos"), test)]
	fn redact_pixelates_the_pixels_under_the_box() {
		let mut app = annotating(&png(40, 30));
		redact(&mut app, DRect::new(8.0, 4.0, 16.0, 16.0));
		let back = result(&mut app);
		assert!(near(back.pixel(13, 2), WHITE), "above the box: {:?}", back.pixel(13, 2));
		assert!(near(back.pixel(2, 10), BLUE), "beside the box: {:?}", back.pixel(2, 10));
		// One 8 px block from the box's corner: (8, 4)–(16, 12).
		let block = back.pixel(10, 6);
		assert!(!near(block, WHITE) && !near(block, BLUE), "{block:?}");
		assert_eq!(back.pixel(13, 8), block, "the stripe is gone in its block");
		assert_eq!(back.pixel(14, 10), block);
		assert_eq!(state(&app)["drawn"], 0, "no shape: the picture itself changed");
		canvas::view_run(&mut app, KEY, Command::Undo);
		assert!(near(result(&mut app).pixel(13, 8), WHITE), "undone");
	}

	/// Steps number on from the highest badge, one renumbered by hand
	/// included.
	#[test]
	fn steps_count_on_from_the_highest_badge() {
		let mut app = annotating(&png(40, 30));
		place_step(&mut app, DVec2::new(10.0, 10.0));
		place_step(&mut app, DVec2::new(30.0, 10.0));
		let labels = |app: &Tern| -> Vec<String> {
			let editor = app.annotator.view().expect("shown").editor();
			let doc = editor.doc();
			doc.paint_order()
				.iter()
				.filter_map(|&id| match &doc.shape(id)?.kind {
					Kind::Geo(g) => Some(g.label.text.clone()),
					_ => None,
				})
				.collect()
		};
		assert_eq!(labels(&app), ["1", "2"]);
		let first = app
			.annotator
			.view()
			.and_then(|v| v.editor().doc().paint_order().get(1).copied())
			.expect("the first badge");
		canvas::view_edit(&mut app, KEY, |e, m| e.batch(m).retext(first, "7").expect("renumbered"));
		place_step(&mut app, DVec2::new(20.0, 25.0));
		assert_eq!(labels(&app), ["7", "2", "8"]);
	}

	/// Crop shows the whole picture with the select tool; ending it brings
	/// the pen back with nothing selected. Another mode ends it too.
	#[test]
	fn crop_comes_and_goes_with_the_tool_in_hand() {
		let mut app = annotating(&png(40, 30));
		choose(&mut app, Mode::Crop);
		assert_eq!(state(&app)["cropping"], true);
		assert_eq!(state(&app)["tool"], "Select");
		choose(&mut app, Mode::Crop);
		assert_eq!(state(&app)["cropping"], false);
		assert_eq!(state(&app)["tool"], "Draw");
		assert!(
			app.annotator
				.view()
				.expect("shown")
				.editor()
				.selection()
				.is_empty()
		);
		choose(&mut app, Mode::Crop);
		choose(&mut app, Mode::Op(Op::Redact));
		assert_eq!(state(&app)["cropping"], false);
		assert_eq!(state(&app)["op"], "redact");
	}

	/// Crop shows room around the picture. Its box reaches past the picture
	/// into it, then a drag in the box moves the box over the picture, which
	/// holds still with what is drawn on it, as does the view; letting go at
	/// the room's edge makes more room.
	#[test]
	fn crop_reaches_past_the_picture_and_moves_its_box_over_it() {
		let mut app = annotating(&png(400, 100));
		let drawn = rect(&mut app, DRect::new(10.0, 10.0, 20.0, 20.0));
		let inset = |app: &Tern| {
			app.ui
				.context::<Placement>(app.annotator.open.as_ref().expect("shown").root)
				.expect("laid out")
				.inset
		};
		let bar = inset(&app);
		choose(&mut app, Mode::Crop);
		assert_eq!(inset(&app), bar, "the bar stays over the picture");
		let room = |app: &Tern| {
			app.annotator
				.open
				.as_ref()
				.and_then(|s| s.room)
				.expect("crop mode's room")
		};
		let first = room(&app);
		assert!(first.contains_rect(&DRect::new(-50.0, -50.0, 500.0, 200.0)), "{first:?}");

		drag(&mut app, DVec2::new(400.0, 50.0), DVec2::new(450.0, 50.0));
		assert!(same(framed(&app), DRect::new(0.0, 0.0, 450.0, 100.0)), "{:?}", framed(&app));
		assert_eq!(state(&app)["past"], true);
		assert_eq!(room(&app), first, "let go inside it, the room stays");

		let camera = app.annotator.view().expect("shown").editor().camera();
		drag(&mut app, DVec2::new(425.0, 50.0), DVec2::new(405.0, 50.0));
		assert!(same(framed(&app), DRect::new(-20.0, 0.0, 450.0, 100.0)), "{:?}", framed(&app));
		let editor = app.annotator.view().expect("shown").editor();
		assert_eq!(editor.camera(), camera, "the view held still");
		let Some(Kind::Image(image)) = editor.doc().shape(PICTURE).map(|s| &s.kind) else {
			panic!("the picture");
		};
		assert_eq!(image.crop, Some(Crop { x: -20.0, y: 0.0, w: 450.0, h: 100.0 }), "it stayed put");
		let ink = editor.doc().shape(drawn).expect("drawn");
		assert_eq!((ink.x, ink.y), (10.0, 10.0));
		drop(editor);

		drag(&mut app, DVec2::new(-20.0, 50.0), DVec2::new(-115.0, 50.0));
		assert!(
			(framed(&app).x - first.x).abs() < 1e-3,
			"stops at the room's edge: {:?}",
			framed(&app)
		);
		let more = room(&app);
		assert!(more.x < first.x && more.contains_rect(&framed(&app)), "{more:?}");

		// The box reaching above the picture takes the bar up with it.
		let (bar, zoom) = (inset(&app), app.annotator.view().expect("shown").editor().camera().zoom);
		drag(&mut app, DVec2::new(163.0, 0.0), DVec2::new(163.0, -20.0));
		assert!(same(framed(&app), DRect::new(-104.0, -20.0, 534.0, 120.0)), "{:?}", framed(&app));
		let rose = bar - inset(&app);
		assert!((f64::from(rose) - 20.0 * zoom).abs() < 0.01, "rose {rose} px at {zoom}×");

		choose(&mut app, Mode::Crop);
		assert_eq!(state(&app)["cropping"], false);
		let area = app
			.ui
			.context::<Placement>(app.annotator.open.as_ref().expect("shown").root)
			.expect("laid out")
			.area;
		assert!(same(area, framed(&app)), "the result's box shows: {area:?}");
	}

	/// A box reaching past the picture adds white there: the result grows by
	/// it, the picture where it was.
	#[cfg_attr(not(target_os = "macos"), test)]
	fn a_box_past_the_picture_comes_back_white_there() {
		let mut app = annotating(&png(40, 30));
		choose(&mut app, Mode::Crop);
		drag(&mut app, DVec2::new(40.0, 15.0), DVec2::new(50.0, 15.0));
		choose(&mut app, Mode::Crop);
		let back = result(&mut app);
		assert_eq!((back.width, back.height), (50, 30));
		assert!(near(back.pixel(2, 2), BLUE), "kept: {:?}", back.pixel(2, 2));
		assert!(near(back.pixel(13, 2), WHITE), "kept: {:?}", back.pixel(13, 2));
		assert!(near(back.pixel(38, 15), BLUE), "in place: {:?}", back.pixel(38, 15));
		assert!(near(back.pixel(45, 15), WHITE), "white: {:?}", back.pixel(45, 15));
	}

	/// Escape puts an armed op away first; then closes an untouched
	/// annotator at once; after a drawing it arms Discard, a new stroke
	/// disarms it, and a second Escape discards.
	#[test]
	fn escape_puts_ops_away_and_discards_a_drawing_only_when_pressed_twice() {
		let mut app = annotating(&png(40, 30));
		choose(&mut app, Mode::Op(Op::Redact));
		assert_eq!(state(&app)["op"], "redact");
		assert!(escape(&mut app));
		assert!(is_open(&app));
		assert_eq!(state(&app)["op"], Value::Null);
		assert!(escape(&mut app));
		assert!(!is_open(&app), "nothing drawn: it closes");

		let mut app = annotating(&png(40, 30));
		rect(&mut app, DRect::new(5.0, 5.0, 10.0, 10.0));
		escape(&mut app);
		assert!(is_open(&app));
		assert_eq!(state(&app)["discard"], true);
		rect(&mut app, DRect::new(20.0, 5.0, 10.0, 10.0));
		assert_eq!(state(&app)["discard"], false, "drawing on disarms it");
		escape(&mut app);
		escape(&mut app);
		assert!(!is_open(&app), "the second Escape discards");
	}
}
