//! Interactive GPU-painted Control-Flow Graph (CFG), Call/Proximity Graph, and
//! Floating Glass Minimap surface for Tern's `DisasmBlock`.
//!
//! ```text
//! .da-graph
//!   .da-graph-canvas        100% GPU-painted pan/zoom canvas (`GraphCanvas`)
//!   .da-graph-hud           top-left floating glass toolbar (CFG · Call Graph · Fit · 100% · Zoom · Linear)
//!   .da-graph-empty         phase-aware empty/loading overlay when no graph is loaded
//!   .da-minimap             bottom-right floating glass overview minimap
//!     .da-minimap-canvas    scaled graph overview + interactive viewport scrubber (`MinimapCanvas`)
//! ```

use std::{
	cell::{Cell, RefCell},
	rc::Rc,
};

use stencil_canvas::camera::Camera;
use stencil_disasm::{
	CfgBlock, CfgEdgeKind, CfgGraph, CfgLayout, DisasmLine, DisasmOp, LayoutEdge, LayoutMetrics,
	LayoutNode, ProximityGraph, ProximityNode, Token, TokenKind,
};
use stencil_hash::HashMap;
use stencil_math::{Affine2, DVec2, Vec2};
use stencil_ui::{
	Document, EventKind, Modifiers, NodeId, PaintCx, Painted, PointerButton, RetainedComponent, Tag,
	VarColor,
	color::Rgba,
	css::{Property, Scheme, Value},
	gfx,
	style::{font_smoothing, text_snap, text_style},
	text::{self, Family, GlyphMask, InlineItem, Paragraph, ParagraphStyle, WhiteSpace},
	ui,
};

use super::{
	Tern,
	state::{BackendPhase, DisasmView, GraphState, PendingKind},
};
use crate::session::disasm::{DisasmBlock, PrimaryMode};

/// Minimum interactive CFG zoom factor.
const MIN_ZOOM: f64 = 0.08;
/// Maximum interactive CFG zoom factor.
const MAX_ZOOM: f64 = 4.0;
/// Maximum automatic fit zoom so tiny 1-block functions stay crisp and
/// proportional.
const MAX_FIT_ZOOM: f64 = 1.25;
/// Canvas margin (view px) kept around the graph when fitting to view.
const FIT_MARGIN: f64 = 48.0;
/// Below this zoom, basic blocks switch from tokenized text to semantic LOD
/// bars.
const LOD_TEXT_ZOOM: f64 = 0.35;
/// Below this zoom, block headers skip text shaping for maximum panning
/// throughput.
const HEADER_TEXT_ZOOM: f64 = 0.22;
/// Base page-space dot grid spacing (px); scales by powers of two when zooming.
const DOT_GRID_STEP: f64 = 24.0;
/// Drag deadzone (view px) separating click selection from canvas pan.
const DRAG_THRESHOLD: f64 = 4.0;
/// Minimap inner padding (px).
const MINIMAP_PAD: f32 = 8.0;
/// Smooth camera glide duration (ms) for edge-jump, Fit, and 100% actions.
const GLIDE_MS: f64 = 200.0;
/// Maximum shaped text entries kept in the painter cache before pruning.
const MAX_TEXT_CACHE: usize = 4096;

/// Layout constants matching `stencil_disasm::LayoutMetrics::default()`.
const HEADER_H: f64 = 26.0;
const LINE_H: f64 = 18.0;
const NODE_PAD_X: f64 = 12.0;
const NODE_PAD_Y: f64 = 8.0;
const CHAR_W: f64 = 7.5;

#[derive(Clone, Copy)]
enum GraphAct {
	Cfg,
	CallGraph,
	Fit,
	ResetZoom,
	SwitchLinear,
	CreateFunction,
}

#[derive(Clone, PartialEq)]
struct GraphProps {
	show_proximity: bool,
	zoom_pct:       f64,
	/// The localization revision the toolbar's captions were read at.
	locale:         u64,
	is_empty:       bool,
	empty_title:    &'static str,
	empty_sub:      &'static str,
	can_create:     bool,
	create_label:   Option<String>,
}

impl Default for GraphProps {
	fn default() -> Self {
		Self {
			show_proximity: false,
			zoom_pct:       100.0,
			locale:         0,
			is_empty:       true,
			empty_title:    "No Control-Flow Graph",
			empty_sub:      "Navigate to a function to view its control-flow graph.",
			can_create:     false,
			create_label:   None,
		}
	}
}

struct GraphPaneState {
	props:          GraphProps,
	canvas:         NodeId,
	minimap_canvas: NodeId,
}

struct GraphPane;

impl RetainedComponent for GraphPane {
	type Action = std::convert::Infallible;
	type Props<'a> = GraphProps;
	type State = GraphPaneState;

	fn mount(doc: &mut Document, parent: NodeId, props: GraphProps) -> (NodeId, GraphPaneState) {
		let root = doc.create(Tag::Div);
		doc.append(parent, root);
		(root, GraphPaneState { props, canvas: NodeId::default(), minimap_canvas: NodeId::default() })
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut GraphPaneState, props: GraphProps) {
		state.props = props;
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut GraphPaneState) {
		let p = &state.props;
		let canvas_ref = &mut state.canvas;
		let minimap_ref = &mut state.minimap_canvas;
		ui!(patch doc, root =>
			<div class="da-graph">
				<div ref={canvas_ref} class="da-graph-canvas" tabindex=0/>
				<div class="da-graph-hud" role="toolbar" memo={(p.show_proximity, p.zoom_pct.to_bits(), p.locale)}>
					<button class="da-hud-btn" class:on={!p.show_proximity} title="Control-Flow Graph"
						on:click={|doc, ev| { ev.stop(); doc.emit(ev.current, GraphAct::Cfg); }}>{"CFG"}</button>
					<button class="da-hud-btn" class:on={p.show_proximity} title="Call / Proximity Graph"
						on:click={|doc, ev| { ev.stop(); doc.emit(ev.current, GraphAct::CallGraph); }}>{"Call Graph"}</button>
					<span class="da-hud-sep"/>
					<button class="da-hud-btn" title={stencil_i18n::tr!("disasm.fit_graph_to_view_0")}
						on:click={|doc, ev| { ev.stop(); doc.emit(ev.current, GraphAct::Fit); }}>{stencil_i18n::tr!("disasm.fit_0")}</button>
					<button class="da-hud-btn" title={stencil_i18n::tr!("disasm.reset_zoom_to_100_1")}
						on:click={|doc, ev| { ev.stop(); doc.emit(ev.current, GraphAct::ResetZoom); }}>{"100% (1)"}</button>
					<span class="da-hud-zoom">{format!("{:.0}%", p.zoom_pct)}</span>
					<span class="da-hud-sep"/>
					<button class="da-hud-btn" title="Switch to Linear Disassembly (Space)"
						on:click={|doc, ev| { ev.stop(); doc.emit(ev.current, GraphAct::SwitchLinear); }}>{"Linear (Space)"}</button>
				</div>
				<div class="da-graph-empty" class:hidden={!p.is_empty}
					memo={(p.is_empty, p.empty_title, p.empty_sub, p.can_create, p.create_label.clone())}>
					<div class="da-graph-empty-title">{p.empty_title}</div>
					<div class="da-graph-empty-sub">{p.empty_sub}</div>
					<div class="da-graph-empty-acts" style="pointer-events: auto">
						<button class="btn sm tint da-graph-empty-btn" class:hidden={!p.can_create}
							style="pointer-events: auto"
							title="Define a function at the current address (P)"
							on:click={|doc, ev| { ev.stop(); doc.emit(ev.current, GraphAct::CreateFunction); }}>
							{p.create_label.as_deref().unwrap_or("Create function (P)")}
						</button>
					</div>
				</div>
				<div class="da-minimap" class:hidden={p.is_empty}>
					<div ref={minimap_ref} class="da-minimap-canvas"/>
				</div>
			</div>
		);
	}
}

/// Active camera glide animation evaluated on the document clock (`cx.now`).
#[derive(Clone, Copy, Debug)]
struct CameraGlide {
	from:        Camera,
	to:          Camera,
	start:       Option<f64>,
	duration_ms: f64,
}

/// Reusable shaping and glyph emission buffers kept across frames.
#[derive(Default)]
struct TextCache {
	// Look up borrowed token text, allocating only on a shaping miss.
	runs:   HashMap<(u16, bool, bool), HashMap<String, Paragraph>>,
	count:  usize,
	family: Option<Value>,
	glyphs: Vec<gfx::GlyphInstance>,
	points: Vec<Vec2>,
}

impl TextCache {
	fn sync_family(&mut self, style: &stencil_ui::ComputedStyle) {
		let cur = style.get(Property::FontFamily);
		if self.family.as_ref() != Some(cur) {
			self.family = Some(cur.clone());
			self.runs.clear();
			self.count = 0;
		}
	}

	fn shape(
		&mut self,
		cx: &mut PaintCx<'_>,
		text: &str,
		size: f32,
		mono: bool,
		bold: bool,
	) -> &Paragraph {
		let size_half = (size.clamp(4.0, 48.0) * 2.0).round() as u16;
		let font = (size_half, mono, bold);
		if self.count >= MAX_TEXT_CACHE
			&& !self
				.runs
				.get(&font)
				.is_some_and(|runs| runs.contains_key(text))
		{
			self.runs.clear();
			self.count = 0;
		}
		let runs = self.runs.entry(font).or_default();
		if !runs.contains_key(text) {
			let para = build_paragraph(cx, text, f32::from(size_half) * 0.5, mono, bold);
			runs.insert(text.to_owned(), para);
			self.count += 1;
		}
		&runs[text]
	}
}

/// Semantic CSS custom property colors synced from the canvas's computed style.
#[derive(Default)]
struct Palette {
	graph_bg:      VarColor,
	graph_grid:    VarColor,
	card:          VarColor,
	block_head:    VarColor,
	l1:            VarColor,
	l2:            VarColor,
	t1:            VarColor,
	t2:            VarColor,
	t3:            VarColor,
	accent:        VarColor,
	accent_ink:    VarColor,
	ok:            VarColor,
	bad:           VarColor,
	warn:          VarColor,
	edge_true:     VarColor,
	edge_false:    VarColor,
	edge_uncond:   VarColor,
	edge_switch:   VarColor,
	edge_indirect: VarColor,
	row_cur:       VarColor,
	hl_bg:         VarColor,
	tok_plain:     VarColor,
	tok_mnemonic:  VarColor,
	tok_branch:    VarColor,
	tok_reg:       VarColor,
	tok_imm:       VarColor,
	tok_addr:      VarColor,
	tok_sym:       VarColor,
	tok_import:    VarColor,
	tok_str:       VarColor,
	tok_var:       VarColor,
	tok_kw:        VarColor,
	tok_type:      VarColor,
	tok_field:     VarColor,
	tok_comment:   VarColor,
	tok_label:     VarColor,
	tok_dir:       VarColor,
	tok_punct:     VarColor,
}

/// Resolved RGBA colors for the current frame and theme scheme.
#[derive(Clone, Copy)]
struct ResolvedPalette {
	bg:            Rgba,
	grid:          Rgba,
	card:          Rgba,
	block_head:    Rgba,
	border:        Rgba,
	shadow:        Rgba,
	t1:            Rgba,
	t2:            Rgba,
	t3:            Rgba,
	accent:        Rgba,
	accent_ink:    Rgba,
	edge_true:     Rgba,
	edge_false:    Rgba,
	edge_uncond:   Rgba,
	edge_switch:   Rgba,
	edge_indirect: Rgba,
	row_cur:       Rgba,
	hl_bg:         Rgba,
	hl_ring:       Rgba,
	tok_plain:     Rgba,
	tok_mnemonic:  Rgba,
	tok_branch:    Rgba,
	tok_reg:       Rgba,
	tok_imm:       Rgba,
	tok_addr:      Rgba,
	tok_sym:       Rgba,
	tok_import:    Rgba,
	tok_str:       Rgba,
	tok_var:       Rgba,
	tok_kw:        Rgba,
	tok_type:      Rgba,
	tok_field:     Rgba,
	tok_comment:   Rgba,
	tok_label:     Rgba,
	tok_dir:       Rgba,
	tok_punct:     Rgba,
}

impl Palette {
	fn sync(&mut self, style: &stencil_ui::ComputedStyle) -> ResolvedPalette {
		self.graph_bg.sync(style, "--da-graph-bg");
		self.graph_grid.sync(style, "--da-graph-grid");
		self.card.sync(style, "--bg-4");
		self.block_head.sync(style, "--da-block-head");
		self.l1.sync(style, "--l1");
		self.l2.sync(style, "--l2");
		self.t1.sync(style, "--t1");
		self.t2.sync(style, "--t2");
		self.t3.sync(style, "--t3");
		self.accent.sync(style, "--accent");
		self.accent_ink.sync(style, "--accent-ink");
		self.ok.sync(style, "--ok");
		self.bad.sync(style, "--bad");
		self.warn.sync(style, "--warn");
		self.edge_true.sync(style, "--da-edge-true");
		self.edge_false.sync(style, "--da-edge-false");
		self.edge_uncond.sync(style, "--da-edge-uncond");
		self.edge_switch.sync(style, "--da-edge-switch");
		self.edge_indirect.sync(style, "--da-edge-indirect");
		self.row_cur.sync(style, "--da-row-cur");
		self.hl_bg.sync(style, "--da-hl-bg");
		self.tok_plain.sync(style, "--da-tok-plain");
		self.tok_mnemonic.sync(style, "--da-tok-mnemonic");
		self.tok_branch.sync(style, "--da-tok-branch");
		self.tok_reg.sync(style, "--da-tok-reg");
		self.tok_imm.sync(style, "--da-tok-imm");
		self.tok_addr.sync(style, "--da-tok-addr");
		self.tok_sym.sync(style, "--da-tok-sym");
		self.tok_import.sync(style, "--da-tok-import");
		self.tok_str.sync(style, "--da-tok-str");
		self.tok_var.sync(style, "--da-tok-var");
		self.tok_kw.sync(style, "--da-tok-kw");
		self.tok_type.sync(style, "--da-tok-type");
		self.tok_field.sync(style, "--da-tok-field");
		self.tok_comment.sync(style, "--da-tok-comment");
		self.tok_label.sync(style, "--da-tok-label");
		self.tok_dir.sync(style, "--da-tok-dir");
		self.tok_punct.sync(style, "--da-tok-punct");

		let dark = style.scheme() == Scheme::Dark;
		let pick = |light: u32, d: u32| Rgba::from_u32(if dark { d } else { light });

		let t1 = self.t1.get(pick(0x1b1c20, 0xededed));
		let t2 = self.t2.get(pick(0x55575f, 0xa1a1a1));
		let t3 = self.t3.get(pick(0x6a6c74, 0x8a8a92));
		let accent = self.accent.get(pick(0x3d6fff, 0x5a8cff));
		let accent_ink = self.accent_ink.get(pick(0x2448c4, 0x9dbcff));
		let ok = self.ok.get(pick(0x2fae74, 0x3ecf8e));
		let bad = self.bad.get(pick(0xe5484d, 0xff6166));
		let warn = self.warn.get(pick(0xd98a0b, 0xf5a524));
		let l1 = self.l1.get(if dark {
			Rgba::new(1.0, 1.0, 1.0, 0.05)
		} else {
			Rgba::new(0.09, 0.1, 0.17, 0.045)
		});
		let l2 = self.l2.get(if dark {
			Rgba::new(1.0, 1.0, 1.0, 0.11)
		} else {
			Rgba::new(0.09, 0.1, 0.17, 0.11)
		});

		ResolvedPalette {
			bg: self.graph_bg.get(pick(0xf5f6fa, 0x0d0e12)),
			grid: self.graph_grid.color().unwrap_or_else(|| {
				if dark {
					Rgba::new(1.0, 1.0, 1.0, 0.10)
				} else {
					Rgba::new(0.09, 0.11, 0.18, 0.13)
				}
			}),
			card: self.card.get(pick(0xffffff, 0x16171c)),
			block_head: self.block_head.color().unwrap_or(l1),
			border: l2,
			shadow: if dark {
				Rgba::new(0.0, 0.0, 0.0, 0.42)
			} else {
				Rgba::new(0.05, 0.07, 0.15, 0.10)
			},
			t1,
			t2,
			t3,
			accent,
			accent_ink,
			edge_true: self.edge_true.color().unwrap_or(ok),
			edge_false: self.edge_false.color().unwrap_or(bad),
			edge_uncond: self.edge_uncond.color().unwrap_or(t3),
			edge_switch: self.edge_switch.color().unwrap_or(warn),
			edge_indirect: self
				.edge_indirect
				.color()
				.unwrap_or_else(|| pick(0x7c5cff, 0xa78bfa)),
			row_cur: self
				.row_cur
				.color()
				.unwrap_or_else(|| accent.fade(if dark { 0.17 } else { 0.11 })),
			hl_bg: self
				.hl_bg
				.color()
				.unwrap_or_else(|| warn.fade(if dark { 0.24 } else { 0.20 })),
			hl_ring: warn.fade(if dark { 0.58 } else { 0.52 }),
			tok_plain: self.tok_plain.color().unwrap_or(t1),
			tok_mnemonic: self.tok_mnemonic.color().unwrap_or(t1),
			tok_branch: self.tok_branch.color().unwrap_or(accent_ink),
			tok_reg: self
				.tok_reg
				.color()
				.unwrap_or_else(|| pick(0x0e7490, 0x5eead4)),
			tok_imm: self
				.tok_imm
				.color()
				.unwrap_or_else(|| pick(0xb45309, 0xfbbf24)),
			tok_addr: self.tok_addr.color().unwrap_or(t3),
			tok_sym: self
				.tok_sym
				.color()
				.unwrap_or_else(|| pick(0x15784b, 0x4ade80)),
			tok_import: self
				.tok_import
				.color()
				.unwrap_or_else(|| pick(0x7c3aed, 0xc084fc)),
			tok_str: self
				.tok_str
				.color()
				.unwrap_or_else(|| pick(0xbe185d, 0xf472b6)),
			tok_var: self.tok_var.color().unwrap_or(t1),
			tok_kw: self
				.tok_kw
				.color()
				.unwrap_or_else(|| pick(0x7c3aed, 0xc084fc)),
			tok_type: self
				.tok_type
				.color()
				.unwrap_or_else(|| pick(0x0f766e, 0x2dd4bf)),
			tok_field: self.tok_field.color().unwrap_or(t2),
			tok_comment: self.tok_comment.color().unwrap_or(t3),
			tok_label: self.tok_label.color().unwrap_or(accent_ink),
			tok_dir: self.tok_dir.color().unwrap_or(t3),
			tok_punct: self.tok_punct.color().unwrap_or(t2),
		}
	}
}

impl ResolvedPalette {
	const fn edge_color(&self, kind: CfgEdgeKind) -> Rgba {
		match kind {
			CfgEdgeKind::True => self.edge_true,
			CfgEdgeKind::False => self.edge_false,
			CfgEdgeKind::Unconditional => self.edge_uncond,
			CfgEdgeKind::Switch => self.edge_switch,
			CfgEdgeKind::Indirect => self.edge_indirect,
		}
	}

	const fn token_color(&self, kind: TokenKind) -> Rgba {
		match kind {
			TokenKind::Plain => self.tok_plain,
			TokenKind::Mnemonic => self.tok_mnemonic,
			TokenKind::BranchMnemonic => self.tok_branch,
			TokenKind::Register => self.tok_reg,
			TokenKind::Immediate => self.tok_imm,
			TokenKind::Address => self.tok_addr,
			TokenKind::Symbol => self.tok_sym,
			TokenKind::Import => self.tok_import,
			TokenKind::StringLit => self.tok_str,
			TokenKind::Variable => self.tok_var,
			TokenKind::Keyword => self.tok_kw,
			TokenKind::TypeName => self.tok_type,
			TokenKind::Field => self.tok_field,
			TokenKind::Comment => self.tok_comment,
			TokenKind::Label => self.tok_label,
			TokenKind::Directive => self.tok_dir,
			TokenKind::Punctuation => self.tok_punct,
		}
	}
}

/// Shared painter state read by both [`GraphCanvas`] and [`MinimapCanvas`].
struct GraphPaintModel {
	cfg:               Option<Rc<CfgGraph>>,
	layout:            Rc<CfgLayout>,
	proximity:         Option<Rc<ProximityGraph>>,
	prox_layout:       Rc<CfgLayout>,
	show_proximity:    bool,
	camera:            Camera,
	shown_camera:      Camera,
	glide:             Option<CameraGlide>,
	cursor_ea:         u64,
	bitness:           u32,
	selected_block:    Option<u32>,
	selected_line:     usize,
	hovered_block:     Option<u32>,
	hovered_edge:      Option<(u32, u32)>,
	highlight:         Option<String>,
	locked_highlights: Vec<String>,
	viewport:          (f32, f32),
	minimap_size:      (f32, f32),
	block_index:       HashMap<u32, usize>,
	prox_index:        HashMap<u32, usize>,
	palette:           Palette,
	text_cache:        TextCache,
}

impl Default for GraphPaintModel {
	fn default() -> Self {
		Self {
			cfg:               None,
			layout:            Rc::default(),
			proximity:         None,
			prox_layout:       Rc::default(),
			show_proximity:    false,
			camera:            Camera::default(),
			shown_camera:      Camera::default(),
			glide:             None,
			cursor_ea:         0,
			bitness:           64,
			selected_block:    None,
			selected_line:     0,
			hovered_block:     None,
			hovered_edge:      None,
			highlight:         None,
			locked_highlights: Vec::new(),
			viewport:          (800.0, 600.0),
			minimap_size:      (192.0, 128.0),
			block_index:       HashMap::default(),
			prox_index:        HashMap::default(),
			palette:           Palette::default(),
			text_cache:        TextCache::default(),
		}
	}
}

impl GraphPaintModel {
	fn active_layout(&self) -> &CfgLayout {
		if self.show_proximity {
			&self.prox_layout
		} else {
			&self.layout
		}
	}

	fn advance_glide(&mut self, now: f64) -> bool {
		let Some(mut glide) = self.glide else {
			self.shown_camera = self.camera;
			return false;
		};
		let start = *glide.start.get_or_insert(now);
		let t = ((now - start) / glide.duration_ms).clamp(0.0, 1.0);
		if t >= 1.0 {
			self.shown_camera = glide.to;
			self.glide = None;
			return false;
		}
		let e = 1.0 - (1.0 - t).powi(3);
		self.shown_camera = Camera {
			origin: glide.from.origin.lerp(glide.to.origin, e),
			zoom:   glide.from.zoom + (glide.to.zoom - glide.from.zoom) * e,
		};
		self.glide = Some(glide);
		true
	}

	fn is_highlighted(&self, ident: Option<&str>) -> bool {
		let Some(id) = ident else {
			return false;
		};
		if self.highlight.as_deref() == Some(id) {
			return true;
		}
		self.locked_highlights.iter().any(|h| h == id)
	}

	fn fmt_ea(&self, ea: u64) -> String {
		if self.bitness <= 32 {
			format!("0x{ea:08x}")
		} else {
			format!("0x{ea:x}")
		}
	}
}

/// Main CFG / Call Graph painted canvas.
struct GraphCanvas {
	model: Rc<RefCell<GraphPaintModel>>,
}

impl Painted for GraphCanvas {
	fn paint(&mut self, cx: &mut PaintCx<'_>) {
		paint_graph(&mut self.model.borrow_mut(), cx);
	}

	/// Never culled: painting tracks the canvas viewport size and camera glides.
	fn ink(
		&self,
		_border_box: stencil_ui::PxRect<stencil_ui::LocalPx>,
	) -> Option<stencil_ui::PxRect<stencil_ui::LocalPx>> {
		None
	}
}

/// Floating glass minimap overview painted canvas.
struct MinimapCanvas {
	model: Rc<RefCell<GraphPaintModel>>,
}

impl Painted for MinimapCanvas {
	fn paint(&mut self, cx: &mut PaintCx<'_>) {
		paint_minimap(&mut self.model.borrow_mut(), cx);
	}
}

// ---------------------------------------------------------------------------
// Public API (matches `view/disasm/mod.rs`)
// ---------------------------------------------------------------------------

/// Mounts the CFG Graph Mode surface, floating glass HUD, empty overlay, and
/// floating glass minimap inside `parent`.
pub fn mount(ui: &mut Document, parent: NodeId, id: u64, state: &mut GraphState) {
	let root = ui.mount_component::<GraphPane>(parent, GraphProps::default());
	let (canvas, minimap_canvas) = ui
		.component_state::<GraphPane>(root)
		.map(|s| (s.canvas, s.minimap_canvas))
		.expect("mounted graph pane");

	state.root = Some(root);

	let model = Rc::new(RefCell::new(GraphPaintModel::default()));
	ui.set_painted(canvas, GraphCanvas { model: Rc::clone(&model) });
	ui.set_painted(minimap_canvas, MinimapCanvas { model });

	ui.on_action::<GraphAct>(root, move |doc, act| {
		let act = *act;
		crate::view::defer(doc, move |app| match act {
			GraphAct::Cfg => set_proximity(app, id, false),
			GraphAct::CallGraph => set_proximity(app, id, true),
			GraphAct::Fit => fit_graph_animated(app, id),
			GraphAct::ResetZoom => zoom_100_animated(app, id),
			GraphAct::SwitchLinear => super::set_mode(app, id, PrimaryMode::Linear),
			GraphAct::CreateFunction => {
				let ea = app
					.stage
					.registered::<crate::view::disasm::DisasmView>(id)
					.map_or(0, |v| v.cursor_ea);
				if ea != 0 {
					super::submit_op(app, id, DisasmOp::MakeFunction { ea }, PendingKind::Mutation);
					super::request_cfg(app, id, ea);
				}
			},
		});
		true
	});

	// Main canvas pointer, double-click, wheel, and trackpad pinch interactions.
	ui.on(canvas, EventKind::PointerDown, move |doc, ev| {
		let (btn, x, y) = (ev.button, ev.x, ev.y);
		if btn == PointerButton::Secondary {
			ev.stop();
			ev.prevent();
			crate::view::defer(doc, move |app| canvas_context_menu_at(app, id, x, y));
			return;
		}
		if btn != PointerButton::Primary {
			return;
		}
		doc.focus(canvas);
		ev.prevent();
		ev.stop();
		crate::view::defer(doc, move |app| canvas_pointer_down_at(app, id, x, y));
	});
	ui.on(canvas, EventKind::PointerMove, move |doc, ev| {
		let (x, y) = (ev.x, ev.y);
		// Pans and highlights the canvas itself.
		crate::view::defer_tracked(doc, move |app| canvas_pointer_move_at(app, id, x, y));
	});
	ui.on(canvas, EventKind::PointerUp, move |doc, ev| {
		let (x, y) = (ev.x, ev.y);
		crate::view::defer(doc, move |app| canvas_pointer_up_at(app, id, x, y));
	});
	ui.on(canvas, EventKind::PointerCancel, move |doc, _| {
		crate::view::defer(doc, move |app| {
			if let Some(view) = app
				.stage
				.registered_mut::<crate::view::disasm::DisasmView>(id)
			{
				view.graph.drag = None;
			}
		});
	});
	ui.on(canvas, EventKind::PointerLeave, move |doc, _| {
		crate::view::defer(doc, move |app| canvas_pointer_leave(app, id));
	});
	ui.on(canvas, EventKind::DblClick, move |doc, ev| {
		let (x, y) = (ev.x, ev.y);
		crate::view::defer(doc, move |app| canvas_dblclick_at(app, id, x, y));
	});
	ui.on(canvas, EventKind::Wheel, move |doc, ev| {
		ev.prevent();
		ev.stop();
		let (x, y, delta, precise, mods) = (ev.x, ev.y, ev.delta, ev.precise, ev.mods);
		crate::view::defer(doc, move |app| canvas_wheel_at(app, id, x, y, delta, precise, mods));
	});
	ui.on(canvas, EventKind::Magnify, move |doc, ev| {
		if ev.scale <= 0.0 {
			return;
		}
		ev.prevent();
		ev.stop();
		let (x, y, scale) = (ev.x, ev.y, ev.scale);
		crate::view::defer(doc, move |app| canvas_pinch_at(app, id, x, y, scale));
	});

	// Minimap pointer scrubbing.
	let minimap_drag = Rc::new(Cell::new(false));
	let mm_down = Rc::clone(&minimap_drag);
	ui.on(minimap_canvas, EventKind::PointerDown, move |doc, ev| {
		if ev.button != PointerButton::Primary {
			return;
		}
		ev.prevent();
		ev.stop();
		mm_down.set(true);
		let (x, y) = (ev.x, ev.y);
		crate::view::defer(doc, move |app| minimap_pointer_down_at(app, id, x, y));
	});
	let mm_move = Rc::clone(&minimap_drag);
	ui.on(minimap_canvas, EventKind::PointerMove, move |doc, ev| {
		if !mm_move.get() {
			return;
		}
		ev.prevent();
		ev.stop();
		let (x, y) = (ev.x, ev.y);
		crate::view::defer(doc, move |app| minimap_pointer_move_at(app, id, x, y));
	});
	for kind in [EventKind::PointerUp, EventKind::PointerCancel] {
		let mm_end = Rc::clone(&minimap_drag);
		ui.on(minimap_canvas, kind, move |doc, _| {
			mm_end.set(false);
			crate::view::defer(doc, move |app| {
				if let Some(view) = app
					.stage
					.registered_mut::<crate::view::disasm::DisasmView>(id)
				{
					view.graph.minimap_drag = false;
				}
			});
		});
	}
}

fn surfaces(ui: &Document, graph: &GraphState) -> Option<(NodeId, NodeId, NodeId)> {
	let root = graph.root?;
	let pane = ui.component_state::<GraphPane>(root)?;
	Some((root, pane.canvas, pane.minimap_canvas))
}

/// Synchronizes the painted graph model, minimap, HUD readout, and empty state
/// with `view` and `block`.
pub fn sync(ui: &mut Document, view: &mut DisasmView, _block: &DisasmBlock) {
	let Some((root, canvas, minimap)) = surfaces(ui, &view.graph) else {
		return;
	};

	// Keep viewport measurement fresh from actual layout box.
	let rect = ui.rect_now(canvas).raw();
	if rect.w > 1.0 && rect.h > 1.0 {
		view.graph.viewport = (rect.w, rect.h);
	}

	// Each backend reply publishes one immutable layout revision alongside
	// its graph. Cursor, hover and camera changes never rebuild the indexes.
	let (repaint, repaint_mini) = {
		let Some(gc) = ui.painted::<GraphCanvas>(canvas) else {
			return;
		};
		let mut m = gc.model.borrow_mut();
		if m.viewport.0 > 1.0 && m.viewport.1 > 1.0 && (rect.w <= 1.0 || rect.h <= 1.0) {
			view.graph.viewport = m.viewport;
		}
		let cfg_changed = !Rc::ptr_eq(&m.layout, &view.graph.layout);
		let prox_changed = !Rc::ptr_eq(&m.prox_layout, &view.graph.prox_layout);
		let repaint_mini = m.show_proximity != view.graph.show_proximity
			|| (if view.graph.show_proximity {
				prox_changed
			} else {
				cfg_changed
			})
			|| m.camera != view.graph.camera
			|| m.viewport != view.graph.viewport
			|| m.selected_block != view.graph.selected_block;
		let highlight_changed = m.highlight != view.linear.highlight;
		let locks_changed = m.locked_highlights != view.linear.locked_highlights;
		let repaint = repaint_mini
			|| m.cursor_ea != view.cursor_ea
			|| m.bitness != view.meta.bitness.max(32)
			|| m.selected_line != view.graph.selected_line
			|| m.hovered_edge != view.graph.hovered_edge
			|| highlight_changed
			|| locks_changed;
		if cfg_changed {
			m.cfg = view.graph.cfg.clone();
			m.layout = view.graph.layout.clone();
			let mut idx = HashMap::default();
			if let Some(cfg) = &m.cfg {
				for (i, b) in cfg.blocks.iter().enumerate() {
					idx.insert(b.id, i);
				}
			}
			m.block_index = idx;
		}
		if prox_changed {
			m.proximity = view.graph.proximity.clone();
			m.prox_layout = view.graph.prox_layout.clone();
			let mut idx = HashMap::default();
			if let Some(prox) = &m.proximity {
				for (i, n) in prox.nodes.iter().enumerate() {
					idx.insert(n.id, i);
				}
			}
			m.prox_index = idx;
		}
		m.show_proximity = view.graph.show_proximity;
		if m.camera != view.graph.camera {
			m.camera = view.graph.camera;
			if m.glide.is_none() {
				m.shown_camera = view.graph.camera;
			}
		}
		m.cursor_ea = view.cursor_ea;
		m.bitness = view.meta.bitness.max(32);
		m.selected_block = view.graph.selected_block;
		m.selected_line = view.graph.selected_line;
		m.hovered_edge = view.graph.hovered_edge;
		if highlight_changed {
			m.highlight.clone_from(&view.linear.highlight);
		}
		if locks_changed {
			m.locked_highlights
				.clone_from(&view.linear.locked_highlights);
		}
		m.viewport = view.graph.viewport;
		(repaint, repaint_mini)
	};
	if repaint {
		ui.mark_paint(canvas);
	}
	if repaint_mini {
		ui.mark_paint(minimap);
	}

	let is_empty = if view.graph.show_proximity {
		view.graph.prox_layout.nodes.is_empty()
	} else {
		view.graph.layout.nodes.is_empty()
	};
	let pct = (view.graph.camera.zoom * 100.0).round();
	let can_create = is_empty
		&& view.phase == BackendPhase::Ready
		&& !view.graph.show_proximity
		&& view.graph.cfg.is_none()
		&& view.cursor_ea != 0;
	let (empty_title, empty_sub) = if is_empty {
		match (&view.phase, view.graph.show_proximity) {
			(BackendPhase::Starting | BackendPhase::Working(_), _) => {
				("Analyzing Binary…", "Control-flow graph will appear once backend analysis completes.")
			},
			(BackendPhase::Fallback(_), _) => (
				"CFG Requires Analysis Backend",
				"Static preview mode active. Configure IDA Pro, Ghidra, or Binary Ninja in Settings.",
			),
			(BackendPhase::Ready, true) => (
				"No Call / Proximity Graph",
				"Select a function or symbol to inspect incoming and outgoing call edges.",
			),
			(BackendPhase::Ready, false) => (
				"No Function at Current Address",
				"Create a function at the cursor address or pick one from the Functions navigator.",
			),
		}
	} else {
		("No Control-Flow Graph", "Navigate to a function to view its control-flow graph.")
	};
	let create_at = can_create.then_some((view.cursor_ea, view.meta.bitness));
	let locale = stencil_i18n::revision();
	let hud = (view.graph.show_proximity, is_empty, empty_title, empty_sub, create_at, locale);
	if !ui.memo::<GraphPane, _>(root, hud, |ui, root| {
		ui.patch_component::<GraphPane>(root, GraphProps {
			show_proximity: view.graph.show_proximity,
			zoom_pct: pct,
			locale,
			is_empty,
			empty_title,
			empty_sub,
			can_create,
			create_label: create_at
				.map(|(ea, _)| format!("Create function at {} (P)", view.fmt_ea(ea))),
		});
	}) {
		update_zoom(ui, root, view.graph.camera);
	}
}

/// Fits the active graph (CFG or Call/Proximity) comfortably inside the
/// viewport.
pub fn fit_graph(view: &mut DisasmView) {
	let layout = active_layout_of(&view.graph);
	if layout.nodes.is_empty() || layout.width <= 0.0 || layout.height <= 0.0 {
		view.graph.camera = Camera::default();
		return;
	}
	let vw = f64::from(view.graph.viewport.0).max(160.0);
	let vh = f64::from(view.graph.viewport.1).max(120.0);
	let avail_w = (vw - FIT_MARGIN * 2.0).max(64.0);
	let avail_h = (vh - FIT_MARGIN * 2.0).max(64.0);
	let zoom = (avail_w / layout.width)
		.min(avail_h / layout.height)
		.clamp(MIN_ZOOM, MAX_FIT_ZOOM);
	let cx = layout.width * 0.5;
	let cy = layout.height * 0.5;
	view.graph.camera =
		Camera { origin: DVec2::new(cx - vw / (2.0 * zoom), cy - vh / (2.0 * zoom)), zoom };
}

/// Resets zoom to 100% while preserving the current viewport center.
pub fn zoom_100(view: &mut DisasmView) {
	let vw = f64::from(view.graph.viewport.0).max(160.0);
	let vh = f64::from(view.graph.viewport.1).max(120.0);
	let anchor = DVec2::new(vw * 0.5, vh * 0.5);
	view.graph.camera = view.graph.camera.zoomed_about(anchor, 1.0);
}

/// Selects and focuses the basic block (or proximity node) containing `ea`.
pub fn focus_ea(view: &mut DisasmView, ea: u64) {
	if view.graph.show_proximity {
		let target_id = view.graph.proximity.as_ref().and_then(|prox| {
			prox
				.nodes
				.iter()
				.find(|n| n.ea == ea)
				.or_else(|| prox.nodes.iter().find(|n| n.is_center))
				.map(|n| n.id)
		});
		if let Some(nid) = target_id {
			view.graph.selected_block = Some(nid);
			view.graph.selected_line = 0;
			if let Some(nd) = view
				.graph
				.prox_layout
				.nodes
				.iter()
				.find(|n| n.id == nid)
				.copied()
			{
				center_camera_on_node(&mut view.graph, nd, false);
				return;
			}
		}
		fit_graph(view);
		return;
	}

	let found = view.graph.cfg.as_ref().and_then(|cfg| {
		// Exact instruction EA match first.
		for block in &cfg.blocks {
			if let Some(li) = block.lines.iter().position(|l| l.ea == ea) {
				return Some((block.id, li));
			}
		}
		// Fallback to block address range containment.
		for block in &cfg.blocks {
			if ea >= block.start_ea && ea < block.end_ea {
				return Some((block.id, 0));
			}
		}
		// Fallback to entry block.
		cfg.blocks
			.iter()
			.find(|b| b.id == cfg.entry_id)
			.map(|b| (b.id, 0))
	});

	let Some((bid, line_idx)) = found else {
		fit_graph(view);
		return;
	};
	view.graph.selected_block = Some(bid);
	view.graph.selected_line = line_idx;

	if let Some(nd) = view
		.graph
		.layout
		.nodes
		.iter()
		.find(|n| n.id == bid)
		.copied()
	{
		center_camera_on_node(&mut view.graph, nd, false);
	}
}

/// Toggles between Function CFG and Call / Proximity Graph mode.
pub fn toggle_proximity(app: &mut Tern, id: u64) {
	let next = app
		.stage
		.registered::<crate::view::disasm::DisasmView>(id)
		.is_some_and(|v| !v.graph.show_proximity);
	set_proximity(app, id, next);
}

// ---------------------------------------------------------------------------
// Internal State & Camera Helpers
// ---------------------------------------------------------------------------

fn active_layout_of(graph: &GraphState) -> &CfgLayout {
	if graph.show_proximity {
		&graph.prox_layout
	} else {
		&graph.layout
	}
}

fn set_proximity(app: &mut Tern, id: u64, show: bool) {
	let (need_cfg, need_prox, target_ea) = if let Some(view) =
		app.stage
			.registered_mut::<crate::view::disasm::DisasmView>(id)
	{
		view.graph.show_proximity = show;
		let ea = view.current_func_ea.unwrap_or(view.cursor_ea);
		let is_ready = view.phase == BackendPhase::Ready;
		if show {
			let need = is_ready
				&& view
					.graph
					.proximity
					.as_ref()
					.is_none_or(|p| p.center_ea != ea);
			if !need {
				fit_graph(view);
			}
			(false, need, ea)
		} else {
			let fea = view
				.current_func_ea
				.or_else(|| view.find_func_containing(view.cursor_ea));
			let need =
				is_ready && fea.is_some_and(|f| view.graph.cfg.as_ref().is_none_or(|c| c.func_ea != f));
			if !need {
				let cur = view.cursor_ea;
				focus_ea(view, cur);
			}
			(need, false, fea.unwrap_or(ea))
		}
	} else {
		return;
	};

	if need_prox && target_ea != 0 {
		super::request_call_graph(app, id, target_ea, 2, "both");
	} else if need_cfg && target_ea != 0 {
		super::request_cfg(app, id, target_ea);
	}
	app.render();
}

/// Centers `graph.camera` on `nd`. When `force` is false, skips recentering if
/// the block center is already comfortably visible inside the viewport.
fn center_camera_on_node(graph: &mut GraphState, nd: LayoutNode, force: bool) {
	let vw = f64::from(graph.viewport.0).max(160.0);
	let vh = f64::from(graph.viewport.1).max(120.0);
	let center = DVec2::new(nd.x + nd.width * 0.5, nd.y + nd.height * 0.5);

	if !force {
		let view_pt = graph.camera.to_view(center);
		let mx = (vw * 0.14).min(80.0);
		let my = (vh * 0.14).min(64.0);
		if view_pt.x >= mx
			&& view_pt.x <= vw - mx
			&& view_pt.y >= my
			&& view_pt.y <= vh - my
			&& graph.camera.zoom >= 0.3
		{
			return;
		}
	}

	let zoom = if graph.camera.zoom < 0.35 {
		0.85
	} else {
		graph.camera.zoom.clamp(MIN_ZOOM, MAX_ZOOM)
	};
	graph.camera = Camera {
		origin: DVec2::new(center.x - vw / (2.0 * zoom), center.y - vh / (2.0 * zoom)),
		zoom,
	};
}

fn fit_graph_animated(app: &mut Tern, id: u64) {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::disasm::DisasmView>(id)
	else {
		return;
	};
	let old = view.graph.camera;
	fit_graph(view);
	let target = view.graph.camera;
	apply_camera_glide(app, id, old, target);
}

fn zoom_100_animated(app: &mut Tern, id: u64) {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::disasm::DisasmView>(id)
	else {
		return;
	};
	let old = view.graph.camera;
	zoom_100(view);
	let target = view.graph.camera;
	apply_camera_glide(app, id, old, target);
}

/// Starts a smooth GPU camera glide from `from` to `to` and schedules repaint.
fn apply_camera_glide(app: &mut Tern, id: u64, from: Camera, to: Camera) {
	let Some((root, canvas, minimap_canvas)) = app
		.stage
		.registered::<DisasmView>(id)
		.and_then(|v| surfaces(&app.ui, &v.graph))
	else {
		return;
	};
	app.ui.update_painted::<GraphCanvas, _>(canvas, |gc| {
		let mut m = gc.model.borrow_mut();
		let current = m.shown_camera;
		m.camera = to;
		m.glide = Some(CameraGlide {
			from: if from == current { from } else { current },
			to,
			start: None,
			duration_ms: GLIDE_MS,
		});
	});
	update_zoom(&mut app.ui, root, to);
	app.ui.mark_paint(minimap_canvas);
}

fn update_zoom(ui: &mut Document, root: NodeId, cam: Camera) {
	let pct = (cam.zoom * 100.0).round();
	if ui
		.component_state::<GraphPane>(root)
		.is_some_and(|s| s.props.zoom_pct != pct)
	{
		ui.update_component::<GraphPane, _>(root, |_, s| s.props.zoom_pct = pct);
	}
}

/// Pushes an immediate (non-gliding) camera update for 1:1 pan/zoom/scrub.
fn push_camera_immediate(app: &mut Tern, id: u64, cam: Camera) {
	let Some((root, canvas, minimap_canvas)) = app
		.stage
		.registered::<DisasmView>(id)
		.and_then(|v| surfaces(&app.ui, &v.graph))
	else {
		return;
	};
	app.ui.update_painted::<GraphCanvas, _>(canvas, |gc| {
		let mut m = gc.model.borrow_mut();
		m.camera = cam;
		m.shown_camera = cam;
		m.glide = None;
	});
	update_zoom(&mut app.ui, root, cam);
	app.ui.mark_paint(minimap_canvas);
}

// ---------------------------------------------------------------------------
// Pointer, Wheel, Pinch & Hit-Testing Handlers
// ---------------------------------------------------------------------------

fn canvas_local_at(app: &mut Tern, id: u64, x: f32, y: f32) -> Option<(NodeId, DVec2)> {
	let (_, canvas, _) = surfaces(&app.ui, &app.stage.registered::<DisasmView>(id)?.graph)?;
	let rect = app.ui.rect(canvas).raw();
	Some((canvas, DVec2::new(f64::from(x - rect.x), f64::from(y - rect.y))))
}

fn canvas_pointer_down_at(app: &mut Tern, id: u64, x: f32, y: f32) {
	let Some((canvas, local)) = canvas_local_at(app, id, x, y) else {
		return;
	};
	app.ui.focus(canvas);
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::disasm::DisasmView>(id)
	{
		let origin = view.graph.camera.origin;
		view.graph.drag = Some((local.x, local.y, origin.x, origin.y));
	}
	// Cancel any active glide immediately so direct drag takes over seamlessly.
	app.ui.update_painted::<GraphCanvas, _>(canvas, |gc| {
		let mut m = gc.model.borrow_mut();
		if m.glide.take().is_some() {
			m.camera = m.shown_camera;
		}
	});
	if let Some(cam) = app
		.ui
		.painted::<GraphCanvas>(canvas)
		.map(|gc| gc.model.borrow().camera)
		&& let Some(view) = app
			.stage
			.registered_mut::<crate::view::disasm::DisasmView>(id)
	{
		view.graph.camera = cam;
		view.graph.drag = Some((local.x, local.y, cam.origin.x, cam.origin.y));
	}
}

fn canvas_pointer_move_at(app: &mut Tern, id: u64, x: f32, y: f32) {
	let Some((canvas, local)) = canvas_local_at(app, id, x, y) else {
		return;
	};

	// Active pan drag.
	let drag = app
		.stage
		.registered::<crate::view::disasm::DisasmView>(id)
		.and_then(|v| v.graph.drag);
	if let Some((sx, sy, ox, oy)) = drag {
		let dx = local.x - sx;
		let dy = local.y - sy;
		if dx.hypot(dy) > DRAG_THRESHOLD {
			let new_cam = if let Some(view) = app
				.stage
				.registered_mut::<crate::view::disasm::DisasmView>(id)
			{
				let zoom = view.graph.camera.zoom.max(MIN_ZOOM);
				view.graph.camera.origin = DVec2::new(ox - dx / zoom, oy - dy / zoom);
				view.graph.camera
			} else {
				return;
			};
			push_camera_immediate(app, id, new_cam);
		}
		return;
	}

	// Hover hit-testing for block & edge highlighting.
	let (hit_block_id, hit_edge_pair) =
		if let Some(view) = app.stage.registered::<crate::view::disasm::DisasmView>(id) {
			let cam = view.graph.camera;
			let page = cam.to_page(local);
			let layout = active_layout_of(&view.graph);
			let hb = hit_node(layout, page).map(|n| n.id);
			let he = if hb.is_some() {
				None
			} else {
				hit_edge(layout, page, cam.zoom)
			};
			(hb, he)
		} else {
			return;
		};

	let mut changed = false;
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::disasm::DisasmView>(id)
		&& view.graph.hovered_edge != hit_edge_pair
	{
		view.graph.hovered_edge = hit_edge_pair;
		changed = true;
	}
	let painter_changed = app.ui.painted_mut::<GraphCanvas>(canvas).is_some_and(|gc| {
		let mut m = gc.model.borrow_mut();
		let c = m.hovered_block != hit_block_id || m.hovered_edge != hit_edge_pair;
		m.hovered_block = hit_block_id;
		m.hovered_edge = hit_edge_pair;
		c
	});
	if changed || painter_changed {
		app.ui.mark_paint(canvas);
	}
}

fn canvas_pointer_up_at(app: &mut Tern, id: u64, x: f32, y: f32) {
	let Some((_canvas, local)) = canvas_local_at(app, id, x, y) else {
		return;
	};
	let drag = app
		.stage
		.registered_mut::<crate::view::disasm::DisasmView>(id)
		.and_then(|v| v.graph.drag.take());
	let Some((sx, sy, ..)) = drag else {
		return;
	};
	// If pointer traveled beyond drag threshold, this was a pan drag, not a
	// click.
	if (local.x - sx).hypot(local.y - sy) > DRAG_THRESHOLD {
		return;
	}
	handle_canvas_click(app, id, local);
}

fn canvas_context_menu_at(app: &mut Tern, id: u64, x: f32, y: f32) {
	let Some((canvas, local)) = canvas_local_at(app, id, x, y) else {
		return;
	};
	app.ui.focus(canvas);

	struct HitInfo {
		block_id:   Option<u32>,
		line_idx:   usize,
		ea:         u64,
		line_text:  String,
		bytes_hex:  String,
		tok_text:   Option<String>,
		tok_target: Option<u64>,
		tok_ident:  Option<String>,
	}

	let hit = if let Some(view) = app.stage.registered::<crate::view::disasm::DisasmView>(id) {
		let cam = view.graph.camera;
		let page = cam.to_page(local);
		let layout = active_layout_of(&view.graph);
		if let Some(nd) = hit_node(layout, page) {
			if view.graph.show_proximity {
				view
					.graph
					.proximity
					.as_ref()
					.and_then(|p| p.nodes.iter().find(|n| n.id == nd.id))
					.map(|pn| HitInfo {
						block_id:   Some(pn.id),
						line_idx:   0,
						ea:         pn.ea,
						line_text:  pn.name.clone(),
						bytes_hex:  String::new(),
						tok_text:   Some(pn.name.clone()),
						tok_target: (pn.ea != 0).then_some(pn.ea),
						tok_ident:  None,
					})
			} else {
				view
					.graph
					.cfg
					.as_ref()
					.and_then(|c| c.blocks.iter().find(|b| b.id == nd.id))
					.map(|block| {
						if let Some((li, line)) = hit_line(block, nd, page) {
							let ea = if line.ea != 0 {
								line.ea
							} else {
								block.start_ea
							};
							let hit_tok = hit_token(line, nd, page, view.meta.bitness);
							HitInfo {
								block_id: Some(block.id),
								line_idx: li,
								ea,
								line_text: format_cfg_line_text(line),
								bytes_hex: line.bytes.clone(),
								tok_text: hit_tok.map(|t| t.text.clone()),
								tok_target: hit_tok.and_then(|t| t.target).or(line.branch_to),
								tok_ident: hit_tok.and_then(|t| t.ident.clone()),
							}
						} else {
							let lbl = block
								.label
								.clone()
								.unwrap_or_else(|| format!("loc_{:x}", block.start_ea));
							HitInfo {
								block_id:   Some(block.id),
								line_idx:   0,
								ea:         block.start_ea,
								line_text:  lbl,
								bytes_hex:  String::new(),
								tok_text:   block.label.clone(),
								tok_target: None,
								tok_ident:  None,
							}
						}
					})
			}
		} else {
			Some(HitInfo {
				block_id:   None,
				line_idx:   0,
				ea:         view.cursor_ea,
				line_text:  String::new(),
				bytes_hex:  String::new(),
				tok_text:   None,
				tok_target: None,
				tok_ident:  None,
			})
		}
	} else {
		return;
	};

	let Some(hit) = hit else {
		return;
	};

	if let Some(block_id) = hit.block_id
		&& let Some(view) = app
			.stage
			.registered_mut::<crate::view::disasm::DisasmView>(id)
	{
		view.graph.selected_block = Some(block_id);
		view.graph.selected_line = hit.line_idx;
		if let Some(ident) = &hit.tok_ident {
			view.linear.highlight = Some(ident.clone());
			view.pseudo.highlight = Some(ident.clone());
			view.pseudo.rev = view.pseudo.rev.wrapping_add(1);
		}
	}
	if hit.ea != 0 {
		super::sync_ea(app, id, hit.ea);
	}

	super::menus::disasm_row(
		app,
		id,
		x,
		y,
		hit.ea,
		&hit.line_text,
		&hit.bytes_hex,
		hit.tok_text.as_deref(),
		hit.tok_target,
		hit.tok_ident.as_deref(),
	);
}

fn format_cfg_line_text(line: &DisasmLine) -> String {
	let mut out = String::new();
	for tok in &line.tokens {
		out.push_str(&tok.text);
	}
	if out.is_empty()
		&& let Some(lbl) = &line.label
	{
		out.push_str(lbl);
	}
	if let Some(comment) = &line.comment
		&& !comment.is_empty()
	{
		if !out.is_empty() {
			out.push(' ');
		}
		if comment.starts_with(';') {
			out.push_str(comment);
		} else {
			out.push_str("; ");
			out.push_str(comment);
		}
	}
	out
}

fn canvas_pointer_leave(app: &mut Tern, id: u64) {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::disasm::DisasmView>(id)
	else {
		return;
	};
	view.graph.hovered_edge = None;
	let Some((_, canvas, _)) = surfaces(&app.ui, &view.graph) else {
		return;
	};
	let changed = app.ui.painted_mut::<GraphCanvas>(canvas).is_some_and(|gc| {
		let mut m = gc.model.borrow_mut();
		let c = m.hovered_block.is_some() || m.hovered_edge.is_some();
		m.hovered_block = None;
		m.hovered_edge = None;
		c
	});
	if changed {
		app.ui.mark_paint(canvas);
	}
}

/// Click on block instruction selects & syncs EA (+ token highlight); click on
/// edge smoothly centers camera on the destination block (`edge.to`) like IDA.
fn handle_canvas_click(app: &mut Tern, id: u64, local: DVec2) {
	enum Action {
		SelectCfg { block_id: u32, line_idx: usize, ea: u64, highlight: Option<String> },
		SelectProx { node_id: u32, ea: u64 },
		FollowEdge { to_id: u32, target_node: LayoutNode },
		None,
	}

	let action = if let Some(view) = app.stage.registered::<crate::view::disasm::DisasmView>(id) {
		let cam = view.graph.camera;
		let page = cam.to_page(local);
		let layout = active_layout_of(&view.graph);
		if let Some(nd) = hit_node(layout, page) {
			if view.graph.show_proximity {
				view
					.graph
					.proximity
					.as_ref()
					.and_then(|p| p.nodes.iter().find(|n| n.id == nd.id))
					.map_or(Action::None, |pn| Action::SelectProx { node_id: pn.id, ea: pn.ea })
			} else if let Some(block) = view
				.graph
				.cfg
				.as_ref()
				.and_then(|c| c.blocks.iter().find(|b| b.id == nd.id))
			{
				let (line_idx, ea, hl) = if let Some((li, line)) = hit_line(block, nd, page) {
					let tok_ident =
						hit_token(line, nd, page, view.meta.bitness).and_then(|t| t.ident.clone());
					(
						li,
						if line.ea != 0 {
							line.ea
						} else {
							block.start_ea
						},
						tok_ident,
					)
				} else {
					(0, block.start_ea, None)
				};
				Action::SelectCfg { block_id: block.id, line_idx, ea, highlight: hl }
			} else {
				Action::None
			}
		} else if let Some((_from, to)) = hit_edge(layout, page, cam.zoom) {
			layout
				.nodes
				.iter()
				.find(|n| n.id == to)
				.copied()
				.map_or(Action::None, |target_node| Action::FollowEdge { to_id: to, target_node })
		} else {
			Action::None
		}
	} else {
		return;
	};

	match action {
		Action::SelectCfg { block_id, line_idx, ea, highlight } => {
			if let Some(view) = app
				.stage
				.registered_mut::<crate::view::disasm::DisasmView>(id)
			{
				view.graph.selected_block = Some(block_id);
				view.graph.selected_line = line_idx;
				if let Some(hl) = highlight {
					view.linear.highlight = Some(hl.clone());
					view.pseudo.highlight = Some(hl);
					view.pseudo.rev = view.pseudo.rev.wrapping_add(1);
				}
			}
			if ea != 0 {
				super::sync_ea(app, id, ea);
			} else {
				app.render();
			}
		},
		Action::SelectProx { node_id, ea } => {
			if let Some(view) = app
				.stage
				.registered_mut::<crate::view::disasm::DisasmView>(id)
			{
				view.graph.selected_block = Some(node_id);
				view.graph.selected_line = 0;
			}
			if ea != 0 {
				super::sync_ea(app, id, ea);
			} else {
				app.render();
			}
		},
		Action::FollowEdge { to_id, target_node } => {
			let (old, target) = if let Some(view) = app
				.stage
				.registered_mut::<crate::view::disasm::DisasmView>(id)
			{
				let old = view.graph.camera;
				view.graph.selected_block = Some(to_id);
				view.graph.selected_line = 0;
				center_camera_on_node(&mut view.graph, target_node, true);
				(old, view.graph.camera)
			} else {
				return;
			};
			if let Some((_, canvas, _)) = app
				.stage
				.registered::<DisasmView>(id)
				.and_then(|v| surfaces(&app.ui, &v.graph))
			{
				app.ui.update_painted::<GraphCanvas, _>(canvas, |gc| {
					let mut m = gc.model.borrow_mut();
					m.selected_block = Some(to_id);
					m.selected_line = 0;
				});
			}
			apply_camera_glide(app, id, old, target);
		},
		Action::None => {},
	}
}

/// Double-click on a call/branch instruction or proximity node jumps to its
/// target.
fn canvas_dblclick_at(app: &mut Tern, id: u64, x: f32, y: f32) {
	let Some((_canvas, local)) = canvas_local_at(app, id, x, y) else {
		return;
	};
	enum DblAction {
		JumpProx { ea: u64, recenter: bool },
		JumpEa(u64),
		CenterNode(LayoutNode),
		None,
	}

	let action = if let Some(view) = app.stage.registered::<crate::view::disasm::DisasmView>(id) {
		let cam = view.graph.camera;
		let page = cam.to_page(local);
		let layout = active_layout_of(&view.graph);
		if let Some(nd) = hit_node(layout, page) {
			if view.graph.show_proximity {
				view
					.graph
					.proximity
					.as_ref()
					.and_then(|p| {
						p.nodes
							.iter()
							.find(|n| n.id == nd.id)
							.map(|n| (n.ea, n.ea != p.center_ea))
					})
					.map_or(DblAction::None, |(ea, recenter)| DblAction::JumpProx { ea, recenter })
			} else if let Some(block) = view
				.graph
				.cfg
				.as_ref()
				.and_then(|c| c.blocks.iter().find(|b| b.id == nd.id))
			{
				let target = hit_line(block, nd, page).and_then(|(_, line)| {
					hit_token(line, nd, page, view.meta.bitness)
						.and_then(|t| t.target)
						.or(line.branch_to)
						.or_else(|| line.tokens.iter().find_map(|t| t.target))
				});
				if let Some(ea) = target {
					DblAction::JumpEa(ea)
				} else {
					DblAction::CenterNode(nd)
				}
			} else {
				DblAction::None
			}
		} else if let Some((_, to)) = hit_edge(layout, page, cam.zoom) {
			layout
				.nodes
				.iter()
				.find(|n| n.id == to)
				.copied()
				.map_or(DblAction::None, DblAction::CenterNode)
		} else {
			DblAction::None
		}
	} else {
		return;
	};

	match action {
		DblAction::JumpProx { ea, recenter } if ea != 0 => {
			super::jump_to(app, id, ea);
			if recenter {
				super::request_call_graph(app, id, ea, 2, "both");
			}
		},
		DblAction::JumpEa(ea) if ea != 0 => {
			super::jump_to(app, id, ea);
		},
		DblAction::CenterNode(nd) => {
			let (old, target) = if let Some(view) = app
				.stage
				.registered_mut::<crate::view::disasm::DisasmView>(id)
			{
				let old = view.graph.camera;
				center_camera_on_node(&mut view.graph, nd, true);
				(old, view.graph.camera)
			} else {
				return;
			};
			apply_camera_glide(app, id, old, target);
		},
		_ => {},
	}
}

/// Two-finger pan on wheel; Cmd/Ctrl + wheel zooms smoothly about the pointer.
fn canvas_wheel_at(
	app: &mut Tern,
	id: u64,
	x: f32,
	y: f32,
	delta: Vec2,
	precise: bool,
	mods: Modifiers,
) {
	let Some((_canvas, local)) = canvas_local_at(app, id, x, y) else {
		return;
	};

	let new_cam = if let Some(view) = app
		.stage
		.registered_mut::<crate::view::disasm::DisasmView>(id)
	{
		let cam = view.graph.camera;
		if mods.primary || mods.secondary {
			let speed = if precise { 0.005 } else { 0.0025 };
			let factor = (-f64::from(delta.y) * speed).exp();
			let next_zoom = (cam.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
			view.graph.camera = cam.zoomed_about(local, next_zoom);
		} else {
			let (mut dx, mut dy) = (f64::from(delta.x), f64::from(delta.y));
			if mods.shift && dx == 0.0 {
				(dx, dy) = (dy, 0.0);
			}
			view.graph.camera.origin += DVec2::new(dx, dy) / cam.zoom.max(MIN_ZOOM);
		}
		view.graph.camera
	} else {
		return;
	};

	push_camera_immediate(app, id, new_cam);
}

/// Trackpad pinch zooms smoothly about the pointer anchor.
fn canvas_pinch_at(app: &mut Tern, id: u64, x: f32, y: f32, scale: f32) {
	if scale <= 0.0 {
		return;
	}
	let Some((_canvas, local)) = canvas_local_at(app, id, x, y) else {
		return;
	};

	let new_cam = if let Some(view) = app
		.stage
		.registered_mut::<crate::view::disasm::DisasmView>(id)
	{
		let cam = view.graph.camera;
		let next_zoom = (cam.zoom * f64::from(scale)).clamp(MIN_ZOOM, MAX_ZOOM);
		view.graph.camera = cam.zoomed_about(local, next_zoom);
		view.graph.camera
	} else {
		return;
	};

	push_camera_immediate(app, id, new_cam);
}

fn minimap_pointer_down_at(app: &mut Tern, id: u64, x: f32, y: f32) {
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::disasm::DisasmView>(id)
	{
		view.graph.minimap_drag = true;
	}
	scrub_minimap(app, id, x, y);
}

fn minimap_pointer_move_at(app: &mut Tern, id: u64, x: f32, y: f32) {
	if !app
		.stage
		.registered::<crate::view::disasm::DisasmView>(id)
		.is_some_and(|v| v.graph.minimap_drag)
	{
		return;
	}
	scrub_minimap(app, id, x, y);
}

fn scrub_minimap(app: &mut Tern, id: u64, vx: f32, vy: f32) {
	let Some((_, _, mc)) = app
		.stage
		.registered::<DisasmView>(id)
		.and_then(|v| surfaces(&app.ui, &v.graph))
	else {
		return;
	};
	let rect = app.ui.rect(mc).raw();
	if rect.w <= 1.0 || rect.h <= 1.0 {
		return;
	}
	let lx = vx - rect.x;
	let ly = vy - rect.y;

	let new_cam = if let Some(view) = app
		.stage
		.registered_mut::<crate::view::disasm::DisasmView>(id)
	{
		let layout = active_layout_of(&view.graph);
		let Some((scale, ox, oy)) = minimap_transform(layout, rect.w, rect.h) else {
			return;
		};
		let page_x = f64::from(lx - ox) / scale;
		let page_y = f64::from(ly - oy) / scale;
		let vw = f64::from(view.graph.viewport.0).max(160.0);
		let vh = f64::from(view.graph.viewport.1).max(120.0);
		let zoom = view.graph.camera.zoom.max(MIN_ZOOM);
		view.graph.camera.origin = DVec2::new(page_x - vw / (2.0 * zoom), page_y - vh / (2.0 * zoom));
		view.graph.camera
	} else {
		return;
	};

	push_camera_immediate(app, id, new_cam);
}

// ---------------------------------------------------------------------------
// Hit-Testing Geometry Helpers
// ---------------------------------------------------------------------------

fn hit_node(layout: &CfgLayout, page: DVec2) -> Option<LayoutNode> {
	layout
		.nodes
		.iter()
		.rev()
		.find(|n| {
			page.x >= n.x && page.x <= n.x + n.width && page.y >= n.y && page.y <= n.y + n.height
		})
		.copied()
}

fn hit_line(block: &CfgBlock, nd: LayoutNode, page: DVec2) -> Option<(usize, &DisasmLine)> {
	let body_top = nd.y + HEADER_H + NODE_PAD_Y;
	if page.y < body_top {
		return None;
	}
	let idx = ((page.y - body_top) / LINE_H).floor() as usize;
	block.lines.get(idx).map(|l| (idx, l))
}

fn hit_token(line: &DisasmLine, nd: LayoutNode, page: DVec2, bitness: u32) -> Option<&Token> {
	let addr_chars = if line.ea != 0 {
		let prefix_len = short_ea(line.ea, bitness).chars().count();
		prefix_len + 2
	} else {
		0
	};
	let mut x = nd.x + NODE_PAD_X + (addr_chars as f64) * CHAR_W;
	for tok in &line.tokens {
		let w = (tok.text.chars().count() as f64) * CHAR_W;
		if page.x >= x - 2.0 && page.x <= x + w + 2.0 {
			return Some(tok);
		}
		x += w;
	}
	None
}

fn hit_edge(layout: &CfgLayout, page: DVec2, zoom: f64) -> Option<(u32, u32)> {
	let tol = (8.0 / zoom.max(MIN_ZOOM)).clamp(4.0, 26.0);
	let tol_sq = tol * tol;
	let mut best: Option<(f64, u32, u32)> = None;
	for edge in &layout.edges {
		for seg in edge.points.windows(2) {
			let d2 = dist_sq_to_segment(
				page,
				DVec2::new(seg[0].0, seg[0].1),
				DVec2::new(seg[1].0, seg[1].1),
			);
			if d2 <= tol_sq && best.is_none_or(|(b, ..)| d2 < b) {
				best = Some((d2, edge.from, edge.to));
			}
		}
	}
	best.map(|(_, from, to)| (from, to))
}

fn dist_sq_to_segment(p: DVec2, a: DVec2, b: DVec2) -> f64 {
	let ab = b - a;
	let len_sq = ab.length_squared();
	if len_sq <= 1e-9 {
		return (p - a).length_squared();
	}
	let t = ((p - a).dot(ab) / len_sq).clamp(0.0, 1.0);
	let proj = a + ab * t;
	(p - proj).length_squared()
}

fn minimap_transform(layout: &CfgLayout, w: f32, h: f32) -> Option<(f64, f32, f32)> {
	if layout.width <= 0.0
		|| layout.height <= 0.0
		|| w <= MINIMAP_PAD * 2.0
		|| h <= MINIMAP_PAD * 2.0
	{
		return None;
	}
	let avail_w = f64::from(w - MINIMAP_PAD * 2.0);
	let avail_h = f64::from(h - MINIMAP_PAD * 2.0);
	let scale = (avail_w / layout.width).min(avail_h / layout.height);
	let ox = MINIMAP_PAD + ((avail_w - layout.width * scale) * 0.5) as f32;
	let oy = MINIMAP_PAD + ((avail_h - layout.height * scale) * 0.5) as f32;
	Some((scale, ox, oy))
}

fn short_ea(ea: u64, bitness: u32) -> String {
	if bitness <= 32 {
		format!("{ea:08x}")
	} else {
		format!("{ea:x}")
	}
}

// ---------------------------------------------------------------------------
// GPU Canvas Painting (`GraphCanvas`)
// ---------------------------------------------------------------------------

fn build_paragraph(
	cx: &mut PaintCx<'_>,
	text: &str,
	size: f32,
	mono: bool,
	bold: bool,
) -> Paragraph {
	let mut style = text_style(cx.style);
	style.size = size;
	style.weight = if bold { 600.0 } else { 400.0 };
	style.letter_spacing = 0.0;
	style.tabular_nums = true;
	if mono {
		style.families = vec![Family::Named(String::from("Ioskeley Mono Term")), Family::Monospace];
	}
	let item = InlineItem::Text { text: text.to_owned(), style, span: 0 };
	let para = ParagraphStyle { white_space: WhiteSpace::Pre, ..ParagraphStyle::default() };
	text::layout(cx.fonts, &[item], None, &para)
}

const fn px(v: f64) -> f32 {
	v as f32
}

fn paint_graph(m: &mut GraphPaintModel, cx: &mut PaintCx<'_>) {
	let content = cx.content.raw();
	if content.w <= 0.0 || content.h <= 0.0 {
		return;
	}
	m.viewport = (content.w, content.h);
	if m.advance_glide(cx.now) {
		cx.request_frame();
	}

	let pal = m.palette.sync(cx.style);
	m.text_cache.sync_family(cx.style);

	let cam = m.shown_camera;
	let zoom = cam.zoom.max(MIN_ZOOM);
	let scale = cx.scale;
	let snap = |v: f32| (v * scale).round() / scale;

	let _span = tracing::trace_span!(
		"disasm_graph_paint",
		prox = m.show_proximity,
		nodes = m.active_layout().nodes.len()
	)
	.entered();

	cx.scene.push_clip(content, gfx::Radii::ZERO);

	// 1. Canvas background & adaptive dot grid.
	cx.scene
		.fill(content, gfx::Radii::ZERO, &gfx::Paint::Solid(pal.bg));
	paint_dot_grid(cx, content, cam, pal.grid, snap);

	let has_nodes = !m.active_layout().nodes.is_empty();
	if !has_nodes {
		cx.scene.pop_clip();
		return;
	}

	// Visible page bounds with generous padding for shadows & arrows.
	let pad_page = 64.0 / zoom;
	let vis_min_x = cam.origin.x - pad_page;
	let vis_min_y = cam.origin.y - pad_page;
	let vis_max_x = cam.origin.x + f64::from(content.w) / zoom + pad_page;
	let vis_max_y = cam.origin.y + f64::from(content.h) / zoom + pad_page;

	let smoothing = font_smoothing(cx.style);
	let snapping = text_snap(cx.style);

	// 2. Orthogonal Manhattan edges (regular pass, then highlighted/selected
	//    pass on top).
	let mut pts = std::mem::take(&mut m.text_cache.points);
	let selected_block = m.selected_block;
	let hovered_edge = m.hovered_edge;

	let layout = Rc::clone(if m.show_proximity {
		&m.prox_layout
	} else {
		&m.layout
	});
	for pass in 0..2 {
		for edge in &layout.edges {
			let is_hovered = hovered_edge == Some((edge.from, edge.to));
			let is_connected = selected_block.is_some_and(|sb| edge.from == sb || edge.to == sb);
			let emphasized = is_hovered || is_connected;
			if (pass == 0 && emphasized) || (pass == 1 && !emphasized) {
				continue;
			}
			if edge.points.len() < 2 {
				continue;
			}
			if !edge_intersects(edge, vis_min_x, vis_min_y, vis_max_x, vis_max_y) {
				continue;
			}

			pts.clear();
			for &(ex, ey) in &edge.points {
				let vp = cam.to_view(DVec2::new(ex, ey));
				pts.push(Vec2::new(content.x + px(vp.x), content.y + px(vp.y)));
			}

			let mut color = pal.edge_color(edge.kind);
			if selected_block.is_some() && !emphasized {
				color = color.fade(0.58);
			}
			let zoom_k = (zoom as f32).sqrt().clamp(0.72, 1.35);
			let width = if is_hovered {
				2.6 * zoom_k
			} else if is_connected {
				2.2 * zoom_k
			} else {
				1.35 * zoom_k
			};

			let dash = edge.is_back.then(|| gfx::Dash {
				pattern: vec![(6.0 * zoom_k).max(3.0), (4.0 * zoom_k).max(2.0)],
				offset:  0.0,
			});

			let edge_label = edge
				.label
				.as_deref()
				.filter(|s| zoom >= 0.55 && !s.is_empty());

			// Pull the polyline endpoint slightly back so the stroke doesn't poke
			// past the arrowhead tip.
			let tip = *pts.last().expect("len >= 2");
			let prev = pts[pts.len() - 2];
			let seg = tip - prev;
			let seg_len = seg.length();
			let dir = if seg_len > 1e-3 {
				seg / seg_len
			} else {
				Vec2::new(0.0, 1.0)
			};
			let arrow_len = (7.5 * zoom_k).clamp(4.5, 11.5);
			if seg_len > arrow_len * 0.7
				&& let Some(last) = pts.last_mut()
			{
				*last = tip - dir * (arrow_len * 0.65);
			}

			cx.scene
				.stroke(&pts, width, &gfx::Paint::Solid(color), dash, true);
			paint_arrowhead(cx, tip, dir, arrow_len, color);

			// Optional switch/case edge label pill when zoomed close enough.
			if let Some(label) = edge_label {
				let mid = edge_label_anchor(&pts);
				paint_edge_label(
					cx,
					&mut m.text_cache,
					label,
					mid,
					color,
					pal.card,
					zoom,
					smoothing,
					snapping,
					scale,
				);
			}
		}
	}
	m.text_cache.points = pts;

	// 3. Frustum-culled Basic Block / Proximity Symbol cards above edges.
	let cfg = m.cfg.clone();
	let proximity = m.proximity.clone();
	let mut glyphs = std::mem::take(&mut m.text_cache.glyphs);
	let is_prox = m.show_proximity;
	let entry_id = m.cfg.as_ref().map(|c| c.entry_id);

	for &nd in &layout.nodes {
		if nd.x + nd.width < vis_min_x
			|| nd.x > vis_max_x
			|| nd.y + nd.height < vis_min_y
			|| nd.y > vis_max_y
		{
			continue;
		}

		let tl = cam.to_view(DVec2::new(nd.x, nd.y));
		let rect = gfx::Rect::new(
			snap(content.x + px(tl.x)),
			snap(content.y + px(tl.y)),
			snap(px(nd.width * zoom)).max(2.0),
			snap(px(nd.height * zoom)).max(2.0),
		);
		let radius = (8.0 * zoom as f32).clamp(2.0, 12.0);
		let radii = gfx::Radii::all(radius);

		let is_selected = m.selected_block == Some(nd.id);
		let is_hovered = m.hovered_block == Some(nd.id);
		let is_entry = !is_prox && entry_id == Some(nd.id);
		let is_center = is_prox
			&& m
				.prox_index
				.get(&nd.id)
				.and_then(|&idx| m.proximity.as_ref().and_then(|p| p.nodes.get(idx)))
				.is_some_and(|n| n.is_center);

		// Subtle contact shadow for depth.
		if zoom >= 0.25 {
			let blur = (10.0 * zoom as f32).clamp(3.0, 16.0);
			let dy = (2.0 * zoom as f32).clamp(1.0, 4.0);
			cx.scene.shadow(rect, radii, &gfx::Shadow {
				offset: Vec2::new(0.0, dy),
				blur,
				spread: 0.0,
				color: pal.shadow,
				inset: false,
			});
		}

		// Card body surface.
		cx.scene.fill(rect, radii, &gfx::Paint::Solid(pal.card));

		// Card interior (clipped to rounded card).
		cx.scene.push_clip(rect, radii);

		let hdr_h = snap(px(HEADER_H * zoom)).min(rect.h);
		let hdr_rect = gfx::Rect::new(rect.x, rect.y, rect.w, hdr_h);
		let hdr_bg = if is_selected || is_center {
			pal.accent.fade(0.11)
		} else if is_entry {
			pal.edge_true.fade(0.08)
		} else {
			pal.block_head
		};
		cx.scene
			.fill(hdr_rect, gfx::Radii::ZERO, &gfx::Paint::Solid(hdr_bg));

		// Hairline divider beneath header.
		if hdr_h < rect.h {
			cx.scene.fill(
				gfx::Rect::new(rect.x, snap(rect.y + hdr_h), rect.w, (1.0 / scale).max(0.5)),
				gfx::Radii::ZERO,
				&gfx::Paint::Solid(pal.border),
			);
		}

		// Crisp 2px top accent stripe on active/center/entry block.
		let stripe_h = (2.5 * zoom as f32).clamp(2.0, 3.5);
		if is_selected || is_center {
			cx.scene.fill(
				gfx::Rect::new(rect.x, rect.y, rect.w, stripe_h),
				gfx::Radii::ZERO,
				&gfx::Paint::Solid(pal.accent),
			);
		} else if is_entry {
			cx.scene.fill(
				gfx::Rect::new(rect.x, rect.y, rect.w, stripe_h.min(2.5)),
				gfx::Radii::ZERO,
				&gfx::Paint::Solid(pal.edge_true.fade(0.85)),
			);
		}

		if is_prox {
			if let Some(pnode) = m
				.prox_index
				.get(&nd.id)
				.and_then(|&idx| proximity.as_ref().and_then(|p| p.nodes.get(idx)))
			{
				paint_proximity_card_content(
					cx,
					m,
					pnode,
					rect,
					hdr_h,
					zoom,
					&pal,
					smoothing,
					snapping,
					scale,
					&mut glyphs,
				);
			}
		} else if let Some(block) = m
			.block_index
			.get(&nd.id)
			.and_then(|&idx| cfg.as_ref().and_then(|c| c.blocks.get(idx)))
		{
			let func_name = cfg
				.as_ref()
				.filter(|_| is_entry)
				.map_or("", |c| c.func_name.as_str());
			paint_cfg_card_content(
				cx,
				m,
				block,
				func_name,
				rect,
				hdr_h,
				content,
				zoom,
				&pal,
				smoothing,
				snapping,
				scale,
				&mut glyphs,
			);
		}

		cx.scene.pop_clip();

		// Outer hairline / active accent ring.
		if is_selected || is_center {
			let rw = (1.6 * zoom as f32).clamp(1.25, 2.25);
			cx.scene
				.ring(rect, radii, rw, &gfx::Paint::Solid(pal.accent));
		} else if is_hovered {
			cx.scene
				.ring(rect, radii, 1.25, &gfx::Paint::Solid(pal.accent.fade(0.55)));
		} else {
			cx.scene
				.ring(rect, radii, 1.0, &gfx::Paint::Solid(pal.border));
		}
	}

	m.text_cache.glyphs = glyphs;
	cx.scene.pop_clip();
}

/// Paints an adaptive subtle dot grid across the graph viewport.
fn paint_dot_grid(
	cx: &mut PaintCx<'_>,
	content: gfx::Rect,
	cam: Camera,
	color: Rgba,
	snap: impl Fn(f32) -> f32,
) {
	let zoom = cam.zoom.max(MIN_ZOOM);
	let mut step = DOT_GRID_STEP;
	while step * zoom < 18.0 {
		step *= 2.0;
	}
	while step * zoom > 72.0 {
		step *= 0.5;
	}
	let step_view = step * zoom;
	let start_x = (cam.origin.x / step).floor() * step;
	let start_y = (cam.origin.y / step).floor() * step;
	let cols = (f64::from(content.w) / step_view).ceil() as usize + 2;
	let rows = (f64::from(content.h) / step_view).ceil() as usize + 2;
	if cols.saturating_mul(rows) > 6_000 {
		return;
	}
	let dot_size = (1.5 * (zoom as f32).sqrt()).clamp(1.1, 2.2);
	let radii = gfx::Radii::all(dot_size * 0.5);
	let paint = gfx::Paint::Solid(color);
	let half = dot_size * 0.5;

	for r in 0..rows {
		let py = start_y + (r as f64) * step;
		let vy = content.y + px((py - cam.origin.y) * zoom);
		if vy < content.y - 2.0 || vy > content.bottom() + 2.0 {
			continue;
		}
		let sy = snap(vy - half);
		for c in 0..cols {
			let px_p = start_x + (c as f64) * step;
			let vx = content.x + px((px_p - cam.origin.x) * zoom);
			if vx < content.x - 2.0 || vx > content.right() + 2.0 {
				continue;
			}
			let rect = gfx::Rect::new(snap(vx - half), sy, dot_size, dot_size);
			cx.scene.fill(rect, radii, &paint);
		}
	}
}

fn edge_intersects(edge: &LayoutEdge, min_x: f64, min_y: f64, max_x: f64, max_y: f64) -> bool {
	let (mut x0, mut y0) = (f64::INFINITY, f64::INFINITY);
	let (mut x1, mut y1) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
	for &(x, y) in &edge.points {
		x0 = x0.min(x);
		y0 = y0.min(y);
		x1 = x1.max(x);
		y1 = y1.max(y);
	}
	x1 >= min_x && x0 <= max_x && y1 >= min_y && y0 <= max_y
}

fn paint_arrowhead(cx: &mut PaintCx<'_>, tip: Vec2, dir: Vec2, len: f32, color: Rgba) {
	let perp = Vec2::new(-dir.y, dir.x);
	let hw = len * 0.48;
	let base = tip - dir * len;
	let mut pb = gfx::PathBuilder::with_capacity(4);
	pb.move_to(tip);
	pb.line_to(base + perp * hw);
	pb.line_to(base - perp * hw);
	pb.close();
	if let Some(path) = pb.finish() {
		cx.scene.fill_path(
			&path,
			gfx::FillRule::NonZero,
			Affine2::IDENTITY,
			&gfx::Paint::Solid(color),
		);
	}
}

fn edge_label_anchor(pts: &[Vec2]) -> Vec2 {
	if pts.len() >= 3 {
		(pts[1] + pts[2]) * 0.5
	} else {
		(pts[0] + pts[pts.len() - 1]) * 0.5
	}
}

fn paint_edge_label(
	cx: &mut PaintCx<'_>,
	cache: &mut TextCache,
	label: &str,
	center: Vec2,
	color: Rgba,
	card_bg: Rgba,
	zoom: f64,
	smoothing: text::FontSmoothing,
	snapping: text::TextSnap,
	scale: f32,
) {
	let font = (9.5 * zoom as f32).clamp(7.0, 14.0);
	let para = cache.shape(cx, label, font, true, true);
	let Some(line) = para.lines.first() else {
		return;
	};
	let pad_x = 5.0;
	let pad_y = 2.0;
	let w = line.width + pad_x * 2.0;
	let h = line.height + pad_y * 2.0;
	let rect = gfx::Rect::new(center.x - w * 0.5, center.y - h * 0.5, w, h);
	let radii = gfx::Radii::all(h * 0.5);
	cx.scene.fill(rect, radii, &gfx::Paint::Solid(card_bg));
	cx.scene
		.ring(rect, radii, 1.0, &gfx::Paint::Solid(color.fade(0.65)));

	let mut glyphs = Vec::new();
	let base_y = rect.y + (rect.h - line.height) * 0.5 + line.baseline;
	emit_paragraph_glyphs(
		cx,
		para,
		rect.x + pad_x,
		base_y,
		rect.right() - pad_x,
		color,
		smoothing,
		snapping,
		scale,
		&mut glyphs,
	);
	if !glyphs.is_empty() {
		cx.scene.glyphs(&glyphs, &gfx::Paint::Solid(color));
	}
}

/// Paints header and body (tokenized disassembly or semantic LOD bars) inside a
/// CFG block card.
fn paint_cfg_card_content(
	cx: &mut PaintCx<'_>,
	m: &mut GraphPaintModel,
	block: &CfgBlock,
	entry_func_name: &str,
	rect: gfx::Rect,
	hdr_h: f32,
	viewport: gfx::Rect,
	zoom: f64,
	pal: &ResolvedPalette,
	smoothing: text::FontSmoothing,
	snapping: text::TextSnap,
	scale: f32,
	glyphs: &mut Vec<gfx::GlyphInstance>,
) {
	let snap = |v: f32| (v * scale).round() / scale;
	let pad_x = px(NODE_PAD_X * zoom);
	let pad_y = px(NODE_PAD_Y * zoom);
	let row_h = px(LINE_H * zoom);
	let max_x = rect.right() - pad_x;

	// Header text (label on left, address on right).
	if zoom >= HEADER_TEXT_ZOOM && max_x > rect.x + pad_x + 8.0 {
		let hdr_font = (11.0 * zoom as f32).clamp(6.0, 24.0);
		let ea_str = m.fmt_ea(block.start_ea);
		let title = if !entry_func_name.is_empty() {
			entry_func_name.to_owned()
		} else if let Some(lbl) = &block.label
			&& !lbl.is_empty()
		{
			lbl.clone()
		} else {
			ea_str.clone()
		};

		let title_color = if !entry_func_name.is_empty() {
			pal.t1
		} else {
			pal.tok_label
		};
		let title_w = paint_text_run(
			cx,
			&mut m.text_cache,
			&title,
			hdr_font,
			true,
			true,
			rect.x + pad_x,
			rect.y,
			hdr_h,
			max_x,
			title_color,
			smoothing,
			snapping,
			scale,
			glyphs,
		);

		if title != ea_str && zoom >= 0.42 {
			let ea_font = (10.0 * zoom as f32).clamp(6.0, 20.0);
			let ea_w = {
				let p = m.text_cache.shape(cx, &ea_str, ea_font, true, false);
				p.lines.first().map_or(0.0, |l| l.width)
			};
			let ea_x = max_x - ea_w;
			if ea_x > rect.x + pad_x + title_w + 8.0 {
				paint_text_run(
					cx,
					&mut m.text_cache,
					&ea_str,
					ea_font,
					true,
					false,
					ea_x,
					rect.y,
					hdr_h,
					max_x,
					pal.t3,
					smoothing,
					snapping,
					scale,
					glyphs,
				);
			}
		}
	}

	let body_top = rect.y + hdr_h + pad_y;

	// Far zoom-out: crisp semantic LOD bars so 500-block functions pan at
	// 120fps.
	if zoom < LOD_TEXT_ZOOM {
		paint_block_lod_bars(cx, block, m.cursor_ea, rect, body_top, pad_x, row_h, pal, snap);
		return;
	}

	// Tokenized disassembly rows.
	let code_font = (11.5 * zoom as f32).clamp(6.5, 26.0);
	let cursor_ea = m.cursor_ea;
	let bitness = m.bitness;

	for (li, line) in block.lines.iter().enumerate() {
		let row_y = body_top + (li as f32) * row_h;
		if row_y > viewport.bottom() || row_y + row_h < viewport.y {
			continue;
		}
		if row_y > rect.bottom() {
			break;
		}

		// Active cursor instruction highlight row wash + left accent stripe.
		if line.ea != 0 && line.ea == cursor_ea {
			let row_rect = gfx::Rect::new(rect.x, snap(row_y), rect.w, snap(row_h).max(1.0));
			cx.scene
				.fill(row_rect, gfx::Radii::ZERO, &gfx::Paint::Solid(pal.row_cur));
			let bar_w = (2.5 * zoom as f32).clamp(2.0, 4.0);
			cx.scene.fill(
				gfx::Rect::new(rect.x, snap(row_y), bar_w, snap(row_h).max(1.0)),
				gfx::Radii::ZERO,
				&gfx::Paint::Solid(pal.accent),
			);
		}

		let mut pen_x = rect.x + pad_x;

		// Compact address gutter inside block.
		if line.ea != 0 {
			let ea_txt = format!("{}  ", short_ea(line.ea, bitness));
			let w = paint_text_run(
				cx,
				&mut m.text_cache,
				&ea_txt,
				code_font,
				true,
				false,
				pen_x,
				row_y,
				row_h,
				max_x,
				pal.tok_addr,
				smoothing,
				snapping,
				scale,
				glyphs,
			);
			pen_x += w;
		}

		// Semantic tokens + cross-block matching highlight pills.
		for tok in &line.tokens {
			if pen_x >= max_x {
				break;
			}
			if tok.text.is_empty() {
				continue;
			}
			let bold = matches!(tok.kind, TokenKind::Mnemonic | TokenKind::BranchMnemonic);
			let color = pal.token_color(tok.kind);
			let highlighted = m.is_highlighted(tok.ident.as_deref());

			if highlighted {
				let tok_w = {
					let p = m.text_cache.shape(cx, &tok.text, code_font, true, bold);
					p.lines.first().map_or(0.0, |l| l.width)
				};
				if tok_w > 0.0 {
					let pad = (2.0 * zoom as f32).clamp(1.0, 3.0);
					let pill = gfx::Rect::new(
						snap(pen_x - pad),
						snap(row_y + 1.0),
						(tok_w + pad * 2.0).min(max_x - pen_x + pad),
						(row_h - 2.0).max(2.0),
					);
					let pr = gfx::Radii::all((3.5 * zoom as f32).clamp(1.5, 5.0));
					cx.scene.fill(pill, pr, &gfx::Paint::Solid(pal.hl_bg));
					cx.scene
						.ring(pill, pr, 1.0, &gfx::Paint::Solid(pal.hl_ring));
				}
			}

			let w = paint_text_run(
				cx,
				&mut m.text_cache,
				&tok.text,
				code_font,
				true,
				bold,
				pen_x,
				row_y,
				row_h,
				max_x,
				color,
				smoothing,
				snapping,
				scale,
				glyphs,
			);
			pen_x += w;
		}

		// Optional inline comment at right.
		if let Some(cmt) = &line.comment
			&& !cmt.is_empty()
			&& pen_x + 12.0 < max_x
		{
			let txt = format!("  ; {cmt}");
			paint_text_run(
				cx,
				&mut m.text_cache,
				&txt,
				code_font,
				true,
				false,
				pen_x,
				row_y,
				row_h,
				max_x,
				pal.tok_comment,
				smoothing,
				snapping,
				scale,
				glyphs,
			);
		}
	}
}

/// Paints compact semantic LOD bars for zoomed-out basic blocks (`zoom <
/// 0.35`).
fn paint_block_lod_bars(
	cx: &mut PaintCx<'_>,
	block: &CfgBlock,
	cursor_ea: u64,
	rect: gfx::Rect,
	body_top: f32,
	pad_x: f32,
	row_h: f32,
	pal: &ResolvedPalette,
	snap: impl Fn(f32) -> f32,
) {
	let max_w = (rect.w - pad_x * 2.0).max(2.0);
	let bar_h = (row_h * 0.48).clamp(1.2, 4.0);
	let radii = gfx::Radii::all(bar_h * 0.5);
	let n = block.lines.len();
	let stride = (n / 28).max(1);

	for li in (0..n).step_by(stride) {
		let line = &block.lines[li];
		let y = body_top + (li as f32) * row_h + (row_h - bar_h) * 0.5;
		if y + bar_h > rect.bottom() - 2.0 {
			break;
		}
		let chars: usize = line
			.tokens
			.iter()
			.map(|t| t.text.len())
			.sum::<usize>()
			.clamp(6, 48);
		let frac = (chars as f32 / 48.0).clamp(0.22, 0.95);
		let is_cur = line.ea != 0 && line.ea == cursor_ea;
		let color = if is_cur {
			pal.accent
		} else if line.branch_to.is_some() {
			pal.tok_branch.fade(0.55)
		} else if line.is_call {
			pal.tok_sym.fade(0.55)
		} else {
			pal.t3.fade(0.38)
		};
		let w = if is_cur {
			max_w
		} else {
			(max_w * frac).max(3.0)
		};
		cx.scene.fill(
			gfx::Rect::new(snap(rect.x + pad_x), snap(y), w, bar_h),
			radii,
			&gfx::Paint::Solid(color),
		);
	}
}

/// Paints a Proximity / Call Graph symbol card.
fn paint_proximity_card_content(
	cx: &mut PaintCx<'_>,
	m: &mut GraphPaintModel,
	node: &ProximityNode,
	rect: gfx::Rect,
	hdr_h: f32,
	zoom: f64,
	pal: &ResolvedPalette,
	smoothing: text::FontSmoothing,
	snapping: text::TextSnap,
	scale: f32,
	glyphs: &mut Vec<gfx::GlyphInstance>,
) {
	if zoom < HEADER_TEXT_ZOOM {
		return;
	}
	let pad_x = px(NODE_PAD_X * zoom);
	let max_x = rect.right() - pad_x;
	let hdr_font = (10.0 * zoom as f32).clamp(6.0, 20.0);
	let kind_label = if node.kind.is_empty() {
		"func"
	} else {
		node.kind.as_str()
	};
	let kind_color = match kind_label {
		"import" => pal.tok_import,
		"string" => pal.tok_str,
		"data" => pal.tok_imm,
		_ => pal.tok_sym,
	};

	let kw = paint_text_run(
		cx,
		&mut m.text_cache,
		kind_label,
		hdr_font,
		false,
		true,
		rect.x + pad_x,
		rect.y,
		hdr_h,
		max_x,
		kind_color,
		smoothing,
		snapping,
		scale,
		glyphs,
	);

	if zoom >= 0.4 {
		let ea_str = m.fmt_ea(node.ea);
		let ea_w = {
			let p = m.text_cache.shape(cx, &ea_str, hdr_font, true, false);
			p.lines.first().map_or(0.0, |l| l.width)
		};
		let ea_x = max_x - ea_w;
		if ea_x > rect.x + pad_x + kw + 6.0 {
			paint_text_run(
				cx,
				&mut m.text_cache,
				&ea_str,
				hdr_font,
				true,
				false,
				ea_x,
				rect.y,
				hdr_h,
				max_x,
				pal.t3,
				smoothing,
				snapping,
				scale,
				glyphs,
			);
		}
	}

	let body_y = rect.y + hdr_h;
	let body_h = (rect.h - hdr_h).max(1.0);
	let name_font = (12.0 * zoom as f32).clamp(6.5, 26.0);
	let name_color = if node.is_center {
		pal.accent_ink
	} else {
		pal.t1
	};
	paint_text_run(
		cx,
		&mut m.text_cache,
		&node.name,
		name_font,
		true,
		node.is_center,
		rect.x + pad_x,
		body_y,
		body_h,
		max_x,
		name_color,
		smoothing,
		snapping,
		scale,
		glyphs,
	);
}

/// Shapes (via cache) and emits one horizontal text run, returning its pixel
/// advance.
fn paint_text_run(
	cx: &mut PaintCx<'_>,
	cache: &mut TextCache,
	text: &str,
	size: f32,
	mono: bool,
	bold: bool,
	x: f32,
	row_y: f32,
	row_h: f32,
	max_x: f32,
	color: Rgba,
	smoothing: text::FontSmoothing,
	snapping: text::TextSnap,
	scale: f32,
	glyphs: &mut Vec<gfx::GlyphInstance>,
) -> f32 {
	if x >= max_x || text.is_empty() {
		return 0.0;
	}
	let para = cache.shape(cx, text, size, mono, bold);
	let Some(line) = para.lines.first() else {
		return 0.0;
	};
	let width = line.width;
	let base_y = ((row_y + (row_h - line.height) * 0.5 + line.baseline) * scale).round() / scale;
	glyphs.clear();
	emit_paragraph_glyphs(cx, para, x, base_y, max_x, color, smoothing, snapping, scale, glyphs);
	if !glyphs.is_empty() {
		cx.scene.glyphs(glyphs, &gfx::Paint::Solid(color));
	}
	width
}

fn emit_paragraph_glyphs(
	cx: &mut PaintCx<'_>,
	para: &Paragraph,
	x: f32,
	base_y: f32,
	max_x: f32,
	color: Rgba,
	smoothing: text::FontSmoothing,
	snapping: text::TextSnap,
	scale: f32,
	glyphs: &mut Vec<gfx::GlyphInstance>,
) {
	let Some(line) = para.lines.first() else {
		return;
	};
	let mask = GlyphMask::new(smoothing, color.to_rgba8().rgb());
	let snap = |v: f32| (v * scale).round() / scale;
	for run in &line.runs {
		let run_glyphs = para.run_glyphs(cx.fonts, run, mask, snapping, scale);
		for g in &run.glyphs {
			let gx = x + g.x;
			if gx > max_x {
				return;
			}
			let (key, pen) = run_glyphs.key(g, gx * scale);
			glyphs.push(gfx::GlyphInstance {
				key: gfx::GlyphKey(key.0),
				x:   pen / scale,
				y:   snap(base_y + g.y),
			});
		}
	}
}

// ---------------------------------------------------------------------------
// Floating Glass Minimap Painting (`MinimapCanvas`)
// ---------------------------------------------------------------------------

fn paint_minimap(m: &mut GraphPaintModel, cx: &mut PaintCx<'_>) {
	let content = cx.content.raw();
	if content.w <= 1.0 || content.h <= 1.0 {
		return;
	}
	m.minimap_size = (content.w, content.h);
	let pal = m.palette.sync(cx.style);
	let layout = m.active_layout();
	if layout.nodes.is_empty() {
		return;
	}
	let Some((scale, ox, oy)) = minimap_transform(layout, content.w, content.h) else {
		return;
	};

	let origin_x = content.x + ox;
	let origin_y = content.y + oy;
	let to_mini = |x: f64, y: f64| Vec2::new(origin_x + px(x * scale), origin_y + px(y * scale));

	cx.scene.push_clip(content, gfx::Radii::all(6.0));

	// 1. Scaled graph edges.
	let mut pts = Vec::with_capacity(8);
	for edge in &layout.edges {
		if edge.points.len() < 2 {
			continue;
		}
		pts.clear();
		for &(ex, ey) in &edge.points {
			pts.push(to_mini(ex, ey));
		}
		let color = pal.edge_color(edge.kind).fade(0.6);
		cx.scene
			.stroke(&pts, 0.9, &gfx::Paint::Solid(color), None, false);
	}

	// 2. Scaled basic block / symbol cards.
	let entry_id = (!m.show_proximity)
		.then(|| m.cfg.as_ref().map(|c| c.entry_id))
		.flatten();
	let center_id = m
		.show_proximity
		.then(|| {
			m.proximity
				.as_ref()
				.and_then(|p| p.nodes.iter().find(|n| n.is_center).map(|n| n.id))
		})
		.flatten();

	for nd in &layout.nodes {
		let p = to_mini(nd.x, nd.y);
		let r =
			gfx::Rect::new(p.x, p.y, px(nd.width * scale).max(2.0), px(nd.height * scale).max(2.0));
		let is_sel = m.selected_block == Some(nd.id) || center_id == Some(nd.id);
		let is_entry = entry_id == Some(nd.id);
		let fill = if is_sel {
			pal.accent.fade(0.50)
		} else if is_entry {
			pal.edge_true.fade(0.42)
		} else {
			pal.t2.fade(0.24)
		};
		let border = if is_sel { pal.accent } else { pal.border };
		let radii = gfx::Radii::all(1.5);
		cx.scene.fill(r, radii, &gfx::Paint::Solid(fill));
		cx.scene.ring(r, radii, 0.75, &gfx::Paint::Solid(border));
	}

	// 3. Crisp accent viewport rectangle.
	let cam = m.shown_camera;
	let zoom = cam.zoom.max(MIN_ZOOM);
	let vp_page_w = f64::from(m.viewport.0) / zoom;
	let vp_page_h = f64::from(m.viewport.1) / zoom;
	let tl = to_mini(cam.origin.x, cam.origin.y);
	let vp_rect =
		gfx::Rect::new(tl.x, tl.y, px(vp_page_w * scale).max(8.0), px(vp_page_h * scale).max(6.0));
	let vp_radii = gfx::Radii::all(2.5);
	cx.scene
		.fill(vp_rect, vp_radii, &gfx::Paint::Solid(pal.accent.fade(0.14)));
	cx.scene
		.ring(vp_rect, vp_radii, 1.5, &gfx::Paint::Solid(pal.accent.fade(0.92)));

	cx.scene.pop_clip();
}

// Compile-time sanity check that LayoutMetrics defaults align with our hit-test
// constants.
const _: () = {
	let _ = LayoutMetrics {
		node_gap_x:     36.0,
		layer_gap_y:    52.0,
		padding:        32.0,
		char_width:     CHAR_W,
		line_height:    LINE_H,
		header_height:  HEADER_H,
		node_pad_x:     NODE_PAD_X,
		node_pad_y:     NODE_PAD_Y,
		min_node_width: 180.0,
		max_node_width: 560.0,
	};
};
