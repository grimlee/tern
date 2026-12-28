//! Synchronized Pseudocode / Decompiler view for `DisasmBlock`.
//!
//! Renders tokenized C / IL lines (`Pseudocode`, `Microcode`/`P-Code`, `HLIL`,
//! `MLIL`, `LLIL`, `Decompiler`) in `--mono` with bidirectional EA
//! synchronization (`Disasm <-> Pseudocode`), synchronized active & locked
//! token highlights across surfaces, precise local-variable targeting (`N`
//! rename, `Y` retype lvar/function, `=` map lvar, `/` pseudocode comment,
//! `\` toggle casts), and a full Hex-Rays header toolbar.

use std::rc::Rc;

use stencil_disasm::{DecompiledFunc, DisasmOp, Token, TokenKind};
use stencil_kit::MenuItem;
use stencil_ui::{
	Document, EventKind, Key, NodeId, PointerButton, RetainedComponent, ScrollBlock, Tag, ui,
};
use tern_icons::Icon;

use super::{ActiveModal, BackendPhase, DisasmView, PendingKind, PseudoState};
use crate::{
	session::disasm::{DisasmBlock, StageSurface},
	view::{Tern, menus as view_menus},
};

#[derive(Clone)]
enum PseudoAct {
	SurfacePicker(NodeId, bool),
	SwitchIl(String, u64),
	IlMenu {
		btn:    NodeId,
		levels: Vec<String>,
		active: String,
		ea:     u64,
	},
	ToggleCasts,
	ToggleDecls,
	Refresh,
	CloseSplit,
	ToggleNotice,
	MakeFuncDecomp(u64, Option<String>),
	DecompileAt(u64, Option<String>),
	TokenClick {
		line_no: u32,
		line_ea: Option<u64>,
		ident:   Option<String>,
		lvar:    Option<String>,
	},
	TokenContext {
		line_no:  u32,
		line_ea:  Option<u64>,
		lvar:     Option<String>,
		tok_text: String,
		kind:     TokenKind,
		target:   Option<u64>,
		x:        f32,
		y:        f32,
	},
	LineClick {
		line_no: u32,
		line_ea: Option<u64>,
	},
	LineContext {
		line_no: u32,
		line_ea: Option<u64>,
		x:       f32,
		y:       f32,
	},
	Jump(u64),
}

#[derive(Clone)]
struct PseudoIlBtn {
	levels:     Vec<String>,
	active:     String,
	default_il: String,
	alt_il:     String,
	is_micro:   bool,
	tip:        String,
	aria_label: String,
	target_fea: u64,
}

#[derive(Clone)]
struct PseudoTokData {
	text:      String,
	kind_cls:  &'static str,
	is_hl:     bool,
	is_lock:   bool,
	is_link:   bool,
	clickable: bool,
	ident:     Option<String>,
	lvar:      Option<String>,
	kind:      TokenKind,
	target:    Option<u64>,
}

#[derive(Clone)]
struct PseudoLineData {
	line_no:   u32,
	ln_text:   String,
	line_ea:   Option<u64>,
	is_sync:   bool,
	is_active: bool,
	tokens:    Vec<PseudoTokData>,
}

#[derive(Clone)]
enum PseudoEmptyKind {
	Fallback,
	Waiting,
	ReadyFunc { fea: u64, label: String, il: Option<String> },
	ReadyNoFunc { ea: u64, ea_label: String, il: Option<String> },
	SelectFunc,
}

#[derive(Clone)]
enum PseudoBodyData {
	Loading(String),
	Empty(PseudoEmptyKind),
	NoLinesCta {
		ea:          u64,
		ea_label:    String,
		show_create: bool,
		il:          Option<String>,
	},
	Code {
		notice:           Option<(String, bool)>,
		notice_collapsed: bool,
		lines:            Rc<Vec<PseudoLineData>>,
	},
}

impl Default for PseudoBodyData {
	fn default() -> Self {
		Self::Empty(PseudoEmptyKind::SelectFunc)
	}
}

#[derive(Clone, Default)]
struct PseudoProps {
	title_text:     String,
	title_tip:      String,
	in_split:       bool,
	in_split_slot:  bool,
	hide_casts:     bool,
	collapse_decls: bool,
	il_btn:         Option<PseudoIlBtn>,
	body:           PseudoBodyData,
	scroll_seq:     u64,
}

struct PseudoPaneState {
	props:           PseudoProps,
	body:            NodeId,
	last_scroll_seq: u64,
}

struct PseudoPane;

impl RetainedComponent for PseudoPane {
	type Action = std::convert::Infallible;
	type Props<'a> = PseudoProps;
	type State = PseudoPaneState;

	fn mount(doc: &mut Document, parent: NodeId, props: PseudoProps) -> (NodeId, PseudoPaneState) {
		let root = doc.create(Tag::Section);
		doc.append(parent, root);
		(root, PseudoPaneState { props, body: NodeId::default(), last_scroll_seq: 0 })
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut PseudoPaneState, props: PseudoProps) {
		state.props = props;
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut PseudoPaneState) {
		let p = &state.props;
		let body_ref = &mut state.body;
		let in_split_slot = p.in_split_slot;

		ui!(patch doc, root =>
			<section class="da-pseudo" tabindex="0" aria-label="Pseudocode">
				<header class="da-pseudo-head">
					<div class="da-pseudo-title-wrap">
						<button
							class="da-pane-title da-pane-switcher da-pseudo-title"
							aria-haspopup="menu"
							title={p.title_tip.clone()}
							on:pointerdown={move |doc, ev| {
								if ev.button == PointerButton::Primary {
									ev.stop();
									ev.prevent();
									doc.emit(ev.current, PseudoAct::SurfacePicker(ev.current, in_split_slot));
								}
							}}
						>
							<span class="da-pane-title-lbl">{p.title_text.clone()}</span>
							<span class="da-pane-chev" aria-hidden="true">{"▾"}</span>
						</button>
					</div>
					<div class="da-pseudo-controls">
						if let Some(ref il) = p.il_btn {
							if il.levels.len() == 2 {
								<button
									class="btn sm quiet da-pane-act da-pane-toggle da-il-toggle"
									class:on={il.is_micro}
									aria-pressed={if il.is_micro { "true" } else { "false" }}
									title={il.tip.clone()}
									aria-label={il.aria_label.clone()}
									on:click={PseudoAct::SwitchIl(
										if il.is_micro { il.default_il.clone() } else { il.alt_il.clone() },
										il.target_fea,
									)}
								><i:cpu/></button>
							} else {
								<button
									class="btn sm quiet da-pane-act da-pane-toggle da-il-toggle"
									class:on={il.is_micro}
									aria-pressed={if il.is_micro { "true" } else { "false" }}
									title={il.tip.clone()}
									aria-label={il.aria_label.clone()}
									on:pointerdown={move |doc, ev| {
										if ev.button == PointerButton::Primary {
											ev.stop();
											ev.prevent();
											let menu = doc.component_state::<PseudoPane>(root)
												.and_then(|s| s.props.il_btn.as_ref())
												.map(|il| PseudoAct::IlMenu {
													btn: ev.current,
													levels: il.levels.clone(),
													active: il.active.clone(),
													ea: il.target_fea,
												});
											if let Some(menu) = menu {
												doc.emit(ev.current, menu);
											}
										}
									}}
								><i:cpu/></button>
							}
						}
						<button
							class="btn sm quiet da-pane-act da-pane-toggle da-pseudo-casts"
							class:on={!p.hide_casts}
							class:is-dim={p.hide_casts}
							aria-pressed={if p.hide_casts { "false" } else { "true" }}
							title="Toggle explicit type casts (\\)"
							on:click={PseudoAct::ToggleCasts}
						>{"Casts"}</button>
						<button
							class="btn sm quiet da-pane-act da-pane-toggle da-pseudo-decls"
							class:on={!p.collapse_decls}
							class:is-dim={p.collapse_decls}
							aria-pressed={if p.collapse_decls { "false" } else { "true" }}
							title="Toggle local variable declarations"
							on:click={PseudoAct::ToggleDecls}
						>{"Decls"}</button>
						<button
							class="btn sm quiet da-pane-act da-pseudo-refresh"
							title="Refresh decompilation bypassing cache"
							aria-label="Refresh decompilation"
							on:click={PseudoAct::Refresh}
						><i:refresh/></button>
						if p.in_split {
							<button
								class="btn sm quiet da-pane-act da-pane-close"
								title={stencil_i18n::tr!("disasm.close_split_view")}
								aria-label={stencil_i18n::tr!("disasm.close_split_view")}
								on:click={PseudoAct::CloseSplit}
							><i:x/></button>
						}
					</div>
				</header>
				<div ref={body_ref} class="da-pseudo-body">
					match &p.body {
						PseudoBodyData::Loading(msg) => <div class="da-pseudo-empty">
							<span class="da-spinner"/>
							<span class="da-pseudo-empty-msg">{msg.clone()}</span>
						</div>,
						PseudoBodyData::Empty(empty) => match empty {
							PseudoEmptyKind::Fallback => <div class="da-pseudo-empty">
								<span class="da-pseudo-empty-msg">
									{"Decompilation requires an active IDA, Ghidra, or Binary Ninja backend."}
								</span>
							</div>,
							PseudoEmptyKind::Waiting => <div class="da-pseudo-empty">
								<span class="da-spinner"/>
								<span class="da-pseudo-empty-msg">{stencil_i18n::tr!("disasm.waiting_for_backend_analysis")}</span>
							</div>,
							PseudoEmptyKind::ReadyFunc { fea, label, il } => <div class="da-pseudo-empty">
								<span class="da-pseudo-empty-msg">{format!("Ready to decompile {label}")}</span>
								<div class="da-pseudo-empty-acts">
									<button class="btn sm tint" title="Decompile function (F5)"
										on:click={PseudoAct::DecompileAt(*fea, il.clone())}>
										{"Decompile (F5)"}
									</button>
								</div>
							</div>,
							PseudoEmptyKind::ReadyNoFunc { ea, ea_label, il } => <div class="da-pseudo-empty">
								<span class="da-pseudo-empty-msg">{format!("No function defined at {ea_label}.")}</span>
								<div class="da-pseudo-empty-acts">
									<button class="btn sm tint"
										title="Create a function at the current address and decompile it (P)"
										on:click={PseudoAct::MakeFuncDecomp(*ea, il.clone())}>
										{format!("Create function at {ea_label} (P)")}
									</button>
									<button class="btn sm quiet"
										title="Attempt decompilation at the current address (F5)"
										on:click={PseudoAct::DecompileAt(*ea, il.clone())}>
										{"Decompile (F5)"}
									</button>
								</div>
							</div>,
							PseudoEmptyKind::SelectFunc => <div class="da-pseudo-empty">
								<span class="da-pseudo-empty-msg">{"Select a function to decompile."}</span>
							</div>,
						},
						PseudoBodyData::NoLinesCta { ea, ea_label, show_create, il } => <div class="da-pseudo-empty">
							<span class="da-pseudo-empty-msg">{"No pseudocode lines returned for this function."}</span>
							<div class="da-pseudo-empty-acts">
								<button class="btn sm tint" class:hidden={!*show_create}
									title="Create a function at the current address and decompile it (P)"
									on:click={PseudoAct::MakeFuncDecomp(*ea, il.clone())}>
									{format!("Create function at {ea_label} (P)")}
								</button>
								<button class="btn sm quiet" title="Decompile function (F5)"
									disabled={*ea == 0}
									on:click={PseudoAct::Refresh}>
									{"Decompile (F5)"}
								</button>
							</div>
						</div>,
						PseudoBodyData::Code { notice, notice_collapsed, lines } => <div class="da-pseudo-code-wrap">
							if let Some((summary, _)) = notice {
								<div class="da-pseudo-notice" class:is-collapsed={*notice_collapsed} role="status">
									<span class="da-pseudo-notice-ico"><i:info/></span>
									<span class="da-pseudo-notice-txt">{summary.clone()}</span>
									<button class="btn sm quiet da-pane-act" title="Toggle decompiler diagnostic"
										on:click={PseudoAct::ToggleNotice}>
										{if *notice_collapsed { "Show ▸" } else { "Hide ▾" }}
									</button>
								</div>
							}
							<div class="da-pseudo-code">
								for (line_no, line) in lines.iter().map(|line| (line.line_no, line)), key = line_no {
									<div class="da-pseudo-line" class:is-sync={line.is_sync} class:is-active={line.is_active}
										on:click={move |doc, _ev| {
											if let Some(l) = doc
												.component_state::<PseudoPane>(root)
												.and_then(|s| match &s.props.body {
													PseudoBodyData::Code { lines, .. } => lines.iter().find(|l| l.line_no == line_no),
													_ => None,
												})
											{
												doc.emit(root, PseudoAct::LineClick { line_no, line_ea: l.line_ea });
											}
										}}
										on:pointerdown={move |doc, ev| {
											if ev.button == PointerButton::Secondary {
												ev.stop();
												ev.prevent();
												if let Some(l) = doc
													.component_state::<PseudoPane>(root)
													.and_then(|s| match &s.props.body {
														PseudoBodyData::Code { lines, .. } => lines.iter().find(|l| l.line_no == line_no),
														_ => None,
													})
												{
													doc.emit(root, PseudoAct::LineContext {
														line_no,
														line_ea: l.line_ea,
														x: ev.x,
														y: ev.y,
													});
												}
											}
										}}>
										<span class="da-pseudo-ln">{line.ln_text.clone()}</span>
										<span class="da-pseudo-tokens">
											for (t_idx, tok) in line.tokens.iter().enumerate(), key = t_idx {
												<span
													class={format!("da-tk {}", tok.kind_cls)}
													class:is-hl={tok.is_hl}
													class:is-hl-lock={tok.is_lock}
													class:is-link={tok.is_link}
													on:click={move |doc, ev| {
														if let Some((line_ea, tok)) = doc
															.component_state::<PseudoPane>(root)
															.and_then(|s| match &s.props.body {
																PseudoBodyData::Code { lines, .. } => lines.iter().find(|l| l.line_no == line_no),
																_ => None,
															})
															.and_then(|l| l.tokens.get(t_idx).map(|t| (l.line_ea, t)))
															.filter(|(_, t)| t.clickable)
														{
															ev.stop();
															doc.emit(ev.current, PseudoAct::TokenClick {
																line_no,
																line_ea,
																ident: tok.ident.clone(),
																lvar: tok.lvar.clone(),
															});
														}
													}}
													on:pointerdown={move |doc, ev| {
														if ev.button == PointerButton::Secondary {
															ev.stop();
															ev.prevent();
															if let Some((line_ea, tok)) = doc
																.component_state::<PseudoPane>(root)
																.and_then(|s| match &s.props.body {
																	PseudoBodyData::Code { lines, .. } => lines.iter().find(|l| l.line_no == line_no),
																	_ => None,
																})
																.and_then(|l| l.tokens.get(t_idx).map(|t| (l.line_ea, t)))
																.filter(|(_, t)| t.clickable)
															{
																doc.emit(ev.current, PseudoAct::TokenContext {
																	line_no,
																	line_ea,
																	lvar: tok.lvar.clone(),
																	tok_text: tok.text.clone(),
																	kind: tok.kind,
																	target: tok.target,
																	x: ev.x,
																	y: ev.y,
																});
															}
														}
													}}
													on:dblclick={move |doc, ev| {
														if let Some(target_ea) = doc
															.component_state::<PseudoPane>(root)
															.and_then(|s| match &s.props.body {
																PseudoBodyData::Code { lines, .. } => lines.iter().find(|l| l.line_no == line_no),
																_ => None,
															})
															.and_then(|l| l.tokens.get(t_idx))
															.and_then(|t| t.target)
														{
															ev.stop();
															doc.emit(ev.current, PseudoAct::Jump(target_ea));
														}
													}}
												>{tok.text.clone()}</span>
											}
										</span>
									</div>
								}
							</div>
						</div>,
					}
				</div>
			</section>
		);

		if p.scroll_seq != state.last_scroll_seq {
			state.last_scroll_seq = p.scroll_seq;
			let body = state.body;
			doc.after_layout(body, move |doc| {
				if let Some(code_wrap) = doc.children(body).last().copied()
					&& let Some(code) = doc
						.children(code_wrap)
						.iter()
						.copied()
						.find(|&n| doc.has_class(n, "da-pseudo-code"))
				{
					let kids = doc.children(code);
					let target = kids
						.iter()
						.copied()
						.find(|&n| doc.has_class(n, "is-active"))
						.or_else(|| kids.iter().copied().find(|&n| doc.has_class(n, "is-sync")));
					if let Some(node) = target {
						doc.scroll_into_view_within(node, body, ScrollBlock::Nearest);
					}
				}
			});
		}
	}
}

/// Mounts the Pseudocode container inside `parent` and records DOM handles on
/// `state`.
pub fn mount(ui: &mut Document, parent: NodeId, id: u64, state: &mut PseudoState) {
	let root = ui.mount_component::<PseudoPane>(parent, PseudoProps::default());

	ui.on_action::<PseudoAct>(root, move |doc, act| {
		let act = act.clone();
		crate::view::defer(doc, move |app| handle_action(app, id, &act));
		true
	});

	ui.on(root, EventKind::KeyDown, move |doc, ev| {
		let Some(key_ev) = ev.as_key() else {
			return;
		};
		if key_ev.mods.primary || key_ev.mods.alt || key_ev.mods.secondary || key_ev.mods.shift {
			return;
		}
		let key = key_ev.key.lowercase();
		let Some(press) = ev.key_press() else {
			return;
		};
		if matches!(key, Key::Char('n' | 'y' | '=' | '/' | '\\') | Key::Up | Key::Down | Key::Enter) {
			ev.stop();
			ev.prevent();
			crate::view::defer(doc, move |app| {
				if app
					.stage
					.registered::<crate::view::disasm::DisasmView>(id)
					.is_some_and(|v| !matches!(v.modal, ActiveModal::None))
				{
					return;
				}
				let handled = match key {
					Key::Char('n') => open_rename_for_selection(app, id),
					Key::Char('y') => open_retype_for_selection(app, id),
					Key::Char('=') => open_map_lvar_for_selection(app, id),
					Key::Char('/') => open_comment_for_active_line(app, id),
					Key::Char('\\') => {
						super::toggle_hide_casts(app, id);
						true
					},
					Key::Up => step_pseudo_line(app, id, -1),
					Key::Down => step_pseudo_line(app, id, 1),
					Key::Enter => jump_to_active_target(app, id),
					_ => false,
				};
				// Without a pseudocode target the key does what it does
				// anywhere in the block (rename/type at the cursor, row step).
				if !handled {
					super::keys::handle_key(app, id, &press);
				}
			});
		}
	});

	state.root = Some(root);
	state.rev = 1;
}

fn handle_action(app: &mut Tern, id: u64, act: &PseudoAct) {
	match act {
		PseudoAct::SurfacePicker(btn, in_split_slot) => {
			let rect = app.ui.rect(*btn).raw();
			open_surface_picker(app, id, *in_split_slot, rect.x, rect.y + rect.h);
		},
		PseudoAct::SwitchIl(next_lvl, target_fea) => {
			if let Some(pane) = app.session.pane_mut(id)
				&& let Some(b) = pane.disasm_mut()
			{
				b.il_level = Some(next_lvl.clone());
			}
			let fea = active_func_ea(app, id).unwrap_or(*target_fea);
			if fea != 0 {
				super::request_decompile(app, id, fea, Some(next_lvl.clone()));
				app.render();
			}
		},
		PseudoAct::IlMenu { btn, levels, active, ea } => {
			let rect = app.ui.rect(*btn).raw();
			let target_fea = *ea;
			let items: Vec<MenuItem> = levels
				.iter()
				.map(|lvl| {
					let is_cur = lvl.eq_ignore_ascii_case(active);
					let lvl_c = lvl.clone();
					MenuItem::new(format_il_label(lvl))
						.checked(is_cur)
						.on_click(move |doc: &mut Document| {
							let lvl_c = lvl_c.clone();
							crate::view::defer(doc, move |app| {
								if let Some(pane) = app.session.pane_mut(id)
									&& let Some(b) = pane.disasm_mut()
								{
									b.il_level = Some(lvl_c.clone());
								}
								let fea = active_func_ea(app, id).unwrap_or(target_fea);
								if fea != 0 {
									super::request_decompile(app, id, fea, Some(lvl_c));
									app.render();
								}
							});
						})
				})
				.collect();
			crate::view::menus::open_at(app, rect.x, rect.y + rect.h + 2.0, items);
		},
		PseudoAct::ToggleCasts => super::toggle_hide_casts(app, id),
		PseudoAct::ToggleDecls => super::toggle_collapse_decls(app, id),
		PseudoAct::Refresh => super::request_decompile_current(app, id, true),
		PseudoAct::CloseSplit => super::close_split(app, id),
		PseudoAct::ToggleNotice => {
			if let Some(v) = app.stage.registered_mut::<DisasmView>(id) {
				v.pseudo.notice_collapsed = !v.pseudo.notice_collapsed;
				v.pseudo.rev = v.pseudo.rev.wrapping_add(1);
			}
			app.render();
		},
		PseudoAct::MakeFuncDecomp(ea, il) => {
			super::submit_op(app, id, DisasmOp::MakeFunction { ea: *ea }, PendingKind::Mutation);
			super::request_decompile(app, id, *ea, il.clone());
			app.render();
		},
		PseudoAct::DecompileAt(ea, il) => {
			super::request_decompile(app, id, *ea, il.clone());
			app.render();
		},
		PseudoAct::TokenClick { line_no, line_ea, ident, lvar } => {
			let next_hl = ident.as_ref().and_then(|ident_key| {
				app.stage
					.registered::<DisasmView>(id)
					.and_then(|v| v.pseudo.highlight.as_deref())
					.is_none_or(|cur| cur != ident_key.as_str())
					.then(|| ident_key.clone())
			});
			let focus_node = if let Some(v) = app.stage.registered_mut::<DisasmView>(id) {
				v.selected_lvar = lvar.clone();
				v.pseudo.active_line = Some(*line_no);
				v.pseudo.rev = v.pseudo.rev.wrapping_add(1);
				Some(v.pseudo.root.unwrap_or(v.root))
			} else {
				None
			};
			if let Some(n) = focus_node {
				app.ui.focus(n);
			}
			if ident.is_some() {
				super::set_highlight(app, id, next_hl);
			}
			if let Some(ea) = line_ea {
				super::sync_ea(app, id, *ea);
			} else {
				app.render();
			}
		},
		PseudoAct::TokenContext { line_no, line_ea, lvar, tok_text, kind, target, x, y } => {
			let focus_node = if let Some(v) = app.stage.registered_mut::<DisasmView>(id) {
				v.selected_lvar = lvar.clone();
				v.pseudo.active_line = Some(*line_no);
				v.pseudo.rev = v.pseudo.rev.wrapping_add(1);
				Some(v.pseudo.root.unwrap_or(v.root))
			} else {
				None
			};
			if let Some(n) = focus_node {
				app.ui.focus(n);
			}
			if let Some(ea) = line_ea {
				super::sync_ea(app, id, *ea);
			}
			super::menus::pseudo_line(
				app,
				id,
				*x,
				*y,
				*line_ea,
				Some(tok_text.as_str()),
				Some(*kind),
				*target,
			);
		},
		PseudoAct::LineClick { line_no, line_ea } => {
			let focus_node = if let Some(v) = app.stage.registered_mut::<DisasmView>(id) {
				v.selected_lvar = None;
				v.pseudo.active_line = Some(*line_no);
				v.pseudo.rev = v.pseudo.rev.wrapping_add(1);
				Some(v.pseudo.root.unwrap_or(v.root))
			} else {
				None
			};
			if let Some(n) = focus_node {
				app.ui.focus(n);
			}
			if let Some(ea) = line_ea {
				super::sync_ea(app, id, *ea);
			} else {
				app.render();
			}
		},
		PseudoAct::LineContext { line_no, line_ea, x, y } => {
			let focus_node = if let Some(v) = app.stage.registered_mut::<DisasmView>(id) {
				v.selected_lvar = None;
				v.pseudo.active_line = Some(*line_no);
				v.pseudo.rev = v.pseudo.rev.wrapping_add(1);
				Some(v.pseudo.root.unwrap_or(v.root))
			} else {
				None
			};
			if let Some(n) = focus_node {
				app.ui.focus(n);
			}
			if let Some(ea) = line_ea {
				super::sync_ea(app, id, *ea);
			}
			super::menus::pseudo_line(app, id, *x, *y, *line_ea, None, None, None);
		},
		PseudoAct::Jump(ea) => super::jump_to(app, id, *ea),
	}
}

/// Recomputes `pseudo.synced_lines` for effective address `ea`.
///
/// Prefers exact spans in `func.ea_map` and falls back to `func.lines` whose
/// primary `line.ea` matches `ea`.
pub fn update_synced_lines(pseudo: &mut PseudoState, ea: u64) {
	pseudo.synced_lines.clear();
	let Some(func) = &pseudo.func else {
		return;
	};
	for span in &func.ea_map {
		if span.ea == ea {
			pseudo.synced_lines.insert(span.line);
		}
	}
	if pseudo.synced_lines.is_empty() {
		for line in &func.lines {
			if line.ea == Some(ea) {
				pseudo.synced_lines.insert(line.line);
			}
		}
	}
}

/// Synchronizes the Pseudocode DOM against `view.pseudo` and `block`.
pub fn sync(ui: &mut Document, view: &mut DisasmView, block: &DisasmBlock) {
	let Some(root) = view.pseudo.root else {
		return;
	};

	let notice_collapsed = view.pseudo.notice_collapsed;
	let (title_text, title_tip) = if let Some(func) = &view.pseudo.func {
		let label = if !func.func_name.is_empty() {
			func.func_name.clone()
		} else if !func.signature.is_empty() {
			func.signature.clone()
		} else {
			view.fmt_ea(func.func_ea)
		};
		let tip = if !func.signature.is_empty() {
			func.signature.clone()
		} else {
			label.clone()
		};
		(label, tip)
	} else if let Some(ea) = view.pseudo.loading_ea {
		let msg = format!("Decompiling {}…", view.fmt_ea(ea));
		(msg.clone(), msg)
	} else {
		(String::from("Pseudocode"), String::from("Synchronized Pseudocode"))
	};

	let target_fea = view
		.pseudo
		.func
		.as_ref()
		.map(|f| f.func_ea)
		.or(view.current_func_ea)
		.unwrap_or(view.cursor_ea);

	let in_split = block.split_open
		&& (block.primary_surface == StageSurface::Pseudo
			|| block.split_surface == StageSurface::Pseudo);
	let in_split_slot = block.split_open && block.split_surface == StageSurface::Pseudo;

	let il_levels = &view.meta.capabilities.il_levels;
	let il_btn = (il_levels.len() > 1).then(|| {
		let active_il = view
			.pseudo
			.func
			.as_ref()
			.map(|f| f.il_level.as_str())
			.filter(|s| !s.is_empty())
			.or(block.il_level.as_deref())
			.or_else(|| il_levels.first().map(String::as_str))
			.unwrap_or("pseudocode");
		let default_il = il_levels
			.iter()
			.find(|l| l.eq_ignore_ascii_case("pseudocode"))
			.or_else(|| il_levels.first())
			.cloned()
			.unwrap_or_else(|| String::from("pseudocode"));
		let alt_il = il_levels
			.iter()
			.find(|l| !l.eq_ignore_ascii_case(&default_il))
			.cloned()
			.unwrap_or_else(|| String::from("microcode"));
		let is_micro = !active_il.eq_ignore_ascii_case(&default_il);
		let active_label = format_il_label(active_il);
		let alt_label = format_il_label(&alt_il);
		let tip = if il_levels.len() == 2 {
			if is_micro {
				format!("Showing {active_label} — click for Pseudocode")
			} else {
				format!("Toggle {alt_label}")
			}
		} else {
			format!("IR level: {active_label}")
		};
		PseudoIlBtn {
			levels: il_levels.clone(),
			active: active_il.to_owned(),
			default_il,
			alt_il,
			is_micro,
			tip,
			aria_label: format!("Toggle {alt_label}"),
			target_fea,
		}
	});

	let mut scroll_key: u64 = 0;
	let body = if let Some(loading_ea) = view.pseudo.loading_ea {
		PseudoBodyData::Loading(format!("Decompiling {}…", view.fmt_ea(loading_ea)))
	} else if let Some(func) = &view.pseudo.func {
		let notice = func
			.notice
			.as_deref()
			.filter(|s| !s.is_empty())
			.map(|notice| {
				let summary = if notice_collapsed {
					let first = notice.lines().next().unwrap_or(notice);
					let short = if first.chars().count() > 72 {
						let s: String = first.chars().take(71).collect();
						format!("{s}…")
					} else {
						first.to_owned()
					};
					format!("Diagnostic: {short}")
				} else {
					notice.to_owned()
				};
				(summary, notice_collapsed)
			});

		if func.lines.is_empty() {
			let ea = if func.func_ea != 0 {
				func.func_ea
			} else {
				view.current_func_ea.unwrap_or(view.cursor_ea)
			};
			let ea_label = if ea != 0 {
				view.fmt_ea(ea)
			} else {
				String::from("cursor")
			};
			PseudoBodyData::NoLinesCta {
				ea,
				ea_label,
				show_create: ea != 0 && view.current_func_ea.is_none(),
				il: block.il_level.clone(),
			}
		} else {
			let mut first_synced = None;
			let mut active_line = None;
			let mut lines = Vec::with_capacity(func.lines.len());
			for line in &func.lines {
				let line_no = line.line;
				let line_ea = resolve_line_ea(func, line_no, line.ea);
				let is_sync = view.pseudo.synced_lines.contains(&line_no);
				let is_active = view.pseudo.active_line == Some(line_no);
				if is_sync && first_synced.is_none() {
					first_synced = Some(line_no);
				}
				if is_active {
					active_line = Some(line_no);
				}
				let tokens = line
					.tokens
					.iter()
					.map(|tok| {
						let tok_lvar = resolve_token_lvar(func, tok);
						let is_active_hl = tok
							.ident
							.as_deref()
							.is_some_and(|i| view.pseudo.highlight.as_deref() == Some(i))
							|| tok_lvar
								.as_deref()
								.is_some_and(|lv| view.selected_lvar.as_deref() == Some(lv));
						let is_locked_hl = is_token_locked(view, tok, tok_lvar.as_deref());
						PseudoTokData {
							text:      tok.text.clone(),
							kind_cls:  token_class(tok.kind),
							is_hl:     is_active_hl || is_locked_hl,
							is_lock:   is_locked_hl,
							is_link:   tok.target.is_some(),
							clickable: !tok.text.trim().is_empty(),
							ident:     tok.ident.clone(),
							lvar:      tok_lvar,
							kind:      tok.kind,
							target:    tok.target,
						}
					})
					.collect();
				lines.push(PseudoLineData {
					line_no,
					ln_text: format!("{:>4}", line_no + 1),
					line_ea,
					is_sync,
					is_active,
					tokens,
				});
			}
			let scroll_target = active_line.or(first_synced);
			scroll_key = stencil_hash::hash((func.func_ea, &func.il_level, scroll_target));
			PseudoBodyData::Code { notice, notice_collapsed, lines: Rc::new(lines) }
		}
	} else {
		let empty = match &view.phase {
			BackendPhase::Fallback(_) => PseudoEmptyKind::Fallback,
			BackendPhase::Starting | BackendPhase::Working(_) => PseudoEmptyKind::Waiting,
			BackendPhase::Ready => {
				if let Some(fea) = view.current_func_ea {
					PseudoEmptyKind::ReadyFunc {
						fea,
						label: view.fmt_ea(fea),
						il: block.il_level.clone(),
					}
				} else if view.cursor_ea != 0 {
					PseudoEmptyKind::ReadyNoFunc {
						ea:       view.cursor_ea,
						ea_label: view.fmt_ea(view.cursor_ea),
						il:       block.il_level.clone(),
					}
				} else {
					PseudoEmptyKind::SelectFunc
				}
			},
		};
		PseudoBodyData::Empty(empty)
	};

	if scroll_key != 0 && scroll_key != view.pseudo.last_scroll_key {
		view.pseudo.last_scroll_key = scroll_key;
		view.pseudo.scroll_seq = view.pseudo.scroll_seq.wrapping_add(1);
	}

	ui.patch_component::<PseudoPane>(root, PseudoProps {
		title_text,
		title_tip,
		in_split,
		in_split_slot,
		hide_casts: view.decompile_opts.hide_casts,
		collapse_decls: view.decompile_opts.collapse_decls,
		il_btn,
		body,
		scroll_seq: view.pseudo.scroll_seq,
	});
}

fn open_surface_picker(app: &mut Tern, id: u64, in_split_slot: bool, x: f32, y: f32) {
	let items: Vec<MenuItem> = StageSurface::ALL
		.into_iter()
		.map(|surface| {
			let is_cur = surface == StageSurface::Pseudo;
			let mut item = MenuItem::new(surface.label()).checked(is_cur);
			item = item.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| {
					if in_split_slot {
						super::set_split_surface(app, id, surface);
					} else {
						super::set_primary_surface(app, id, surface);
					}
				});
			});
			item
		})
		.collect();
	view_menus::open_at(app, x, y, items);
}

fn active_func_ea(app: &Tern, id: u64) -> Option<u64> {
	app.stage
		.registered::<crate::view::disasm::DisasmView>(id)
		.and_then(|v| {
			v.pseudo
				.func
				.as_ref()
				.map(|f| f.func_ea)
				.filter(|&ea| ea != 0)
				.or(v.current_func_ea)
				.or_else(|| (v.cursor_ea != 0).then_some(v.cursor_ea))
		})
}

fn resolve_line_ea(func: &DecompiledFunc, line_no: u32, primary: Option<u64>) -> Option<u64> {
	primary.or_else(|| func.ea_map.iter().find(|s| s.line == line_no).map(|s| s.ea))
}

fn resolve_token_lvar(func: &DecompiledFunc, tok: &Token) -> Option<String> {
	if let Some(lv) = tok.lvar_name.as_deref().filter(|s| !s.is_empty()) {
		return Some(lv.to_owned());
	}
	if let Some(ident) = tok.ident.as_deref()
		&& let Some(stripped) = ident
			.strip_prefix("lvar:")
			.or_else(|| ident.strip_prefix("var:"))
		&& !stripped.is_empty()
	{
		return Some(stripped.to_owned());
	}
	let trimmed = tok.text.trim();
	if !trimmed.is_empty() && func.lvars.iter().any(|v| v.name == trimmed) {
		return Some(trimmed.to_owned());
	}
	None
}

fn is_token_locked(view: &DisasmView, tok: &Token, tok_lvar: Option<&str>) -> bool {
	if let Some(ident) = tok.ident.as_deref()
		&& view.linear.locked_highlights.iter().any(|l| l == ident)
	{
		return true;
	}
	if let Some(lv) = tok_lvar
		&& view.linear.locked_highlights.iter().any(|l| {
			l == lv || l.strip_prefix("lvar:") == Some(lv) || l.strip_prefix("var:") == Some(lv)
		}) {
		return true;
	}
	false
}

fn resolve_selected_lvar(view: &DisasmView, func: &DecompiledFunc) -> Option<String> {
	if let Some(lv) = view.selected_lvar.as_deref().filter(|s| !s.is_empty()) {
		return Some(lv.to_owned());
	}
	let hl = view.pseudo.highlight.as_deref()?;
	hl.strip_prefix("lvar:")
		.or_else(|| hl.strip_prefix("var:"))
		.or_else(|| {
			func
				.lvars
				.iter()
				.find(|v| v.name == hl)
				.map(|v| v.name.as_str())
		})
		.map(str::to_owned)
}

fn open_rename_for_selection(app: &mut Tern, id: u64) -> bool {
	let modal = {
		let Some(view) = app.stage.registered::<crate::view::disasm::DisasmView>(id) else {
			return false;
		};
		let Some(func) = &view.pseudo.func else {
			return false;
		};
		if let Some(name) = resolve_selected_lvar(view, func) {
			ActiveModal::Rename {
				target:    name.clone(),
				lvar_func: Some(func.func_ea),
				old_name:  name.clone(),
				value:     name,
			}
		} else {
			ActiveModal::Rename {
				target:    format!("0x{:x}", func.func_ea),
				lvar_func: None,
				old_name:  func.func_name.clone(),
				value:     func.func_name.clone(),
			}
		}
	};
	super::open_modal(app, id, modal);
	true
}

fn open_retype_for_selection(app: &mut Tern, id: u64) -> bool {
	let modal = {
		let Some(view) = app.stage.registered::<crate::view::disasm::DisasmView>(id) else {
			return false;
		};
		let Some(func) = &view.pseudo.func else {
			return false;
		};
		if let Some(name) = resolve_selected_lvar(view, func) {
			let decl = func
				.lvars
				.iter()
				.find(|lv| lv.name == name)
				.map(|lv| lv.ty.clone())
				.unwrap_or_default();
			ActiveModal::SetLvarType { func_ea: func.func_ea, name, decl }
		} else {
			ActiveModal::SetType {
				target:        format!("0x{:x}", func.func_ea),
				is_local_type: false,
				value:         func.signature.clone(),
			}
		}
	};
	super::open_modal(app, id, modal);
	true
}

fn open_map_lvar_for_selection(app: &mut Tern, id: u64) -> bool {
	let Some((func_ea, src_name)) = app
		.stage
		.registered::<crate::view::disasm::DisasmView>(id)
		.and_then(|view| {
			let func = view.pseudo.func.as_ref()?;
			let name = resolve_selected_lvar(view, func)?;
			Some((func.func_ea, name))
		})
	else {
		return false;
	};
	super::open_modal(app, id, ActiveModal::MapLvar { func_ea, src_name, selected: 0 });
	true
}

fn open_comment_for_active_line(app: &mut Tern, id: u64) -> bool {
	let Some(ea) = app
		.stage
		.registered::<crate::view::disasm::DisasmView>(id)
		.and_then(|view| {
			let func = view.pseudo.func.as_ref()?;
			let line_ea = view.pseudo.active_line.and_then(|ln| {
				let line = func.lines.iter().find(|l| l.line == ln);
				resolve_line_ea(func, ln, line.and_then(|l| l.ea))
			});
			line_ea
				.or_else(|| (view.cursor_ea != 0).then_some(view.cursor_ea))
				.or_else(|| (func.func_ea != 0).then_some(func.func_ea))
		})
	else {
		return false;
	};
	super::open_comment_modal(app, id, ea, "pseudo");
	true
}

fn step_pseudo_line(app: &mut Tern, id: u64, delta: i32) -> bool {
	let next_ea = {
		let Some(view) = app
			.stage
			.registered_mut::<crate::view::disasm::DisasmView>(id)
		else {
			return false;
		};
		let Some(func) = &view.pseudo.func else {
			return false;
		};
		if func.lines.is_empty() {
			return false;
		}
		let cur_idx = view
			.pseudo
			.active_line
			.and_then(|ln| func.lines.iter().position(|l| l.line == ln))
			.or_else(|| {
				func
					.lines
					.iter()
					.position(|l| view.pseudo.synced_lines.contains(&l.line))
			})
			.unwrap_or(0);
		let next_idx = if delta < 0 {
			cur_idx.saturating_sub(delta.unsigned_abs() as usize)
		} else {
			cur_idx
				.saturating_add(delta as usize)
				.min(func.lines.len() - 1)
		};
		let line = &func.lines[next_idx];
		let line_no = line.line;
		let line_ea = resolve_line_ea(func, line_no, line.ea);
		view.pseudo.active_line = Some(line_no);
		view.pseudo.rev = view.pseudo.rev.wrapping_add(1);
		line_ea
	};
	if let Some(ea) = next_ea {
		super::sync_ea(app, id, ea);
	} else {
		app.render();
	}
	true
}

fn jump_to_active_target(app: &mut Tern, id: u64) -> bool {
	let target_ea = app
		.stage
		.registered::<crate::view::disasm::DisasmView>(id)
		.and_then(|view| {
			let func = view.pseudo.func.as_ref()?;
			let line = view
				.pseudo
				.active_line
				.and_then(|ln| func.lines.iter().find(|l| l.line == ln))
				.or_else(|| {
					func
						.lines
						.iter()
						.find(|l| view.pseudo.synced_lines.contains(&l.line))
				})?;
			if let Some(hl) = view.pseudo.highlight.as_deref()
				&& let Some(t) = line
					.tokens
					.iter()
					.find(|tok| tok.ident.as_deref() == Some(hl) && tok.target.is_some())
					.and_then(|tok| tok.target)
			{
				return Some(t);
			}
			line.tokens.iter().find_map(|tok| tok.target)
		});
	let Some(dst) = target_ea else {
		return false;
	};
	super::jump_to(app, id, dst);
	true
}

fn format_il_label(raw: &str) -> String {
	match raw.to_ascii_lowercase().as_str() {
		"pseudocode" => String::from("Pseudocode"),
		"microcode" => String::from("Microcode"),
		"pcode" | "p-code" => String::from("P-Code"),
		"hlil" => String::from("HLIL"),
		"mlil" => String::from("MLIL"),
		"llil" => String::from("LLIL"),
		"decompiler" => String::from("Decompiler"),
		other => {
			let mut chars = other.chars();
			match chars.next() {
				Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
				None => String::new(),
			}
		},
	}
}

const fn token_class(kind: TokenKind) -> &'static str {
	match kind {
		TokenKind::Plain => "da-tk-plain",
		TokenKind::Mnemonic => "da-tk-mnem",
		TokenKind::BranchMnemonic => "da-tk-br",
		TokenKind::Register => "da-tk-reg",
		TokenKind::Immediate => "da-tk-imm",
		TokenKind::Address => "da-tk-addr",
		TokenKind::Symbol => "da-tk-sym",
		TokenKind::Import => "da-tk-imp",
		TokenKind::StringLit => "da-tk-str",
		TokenKind::Variable => "da-tk-var",
		TokenKind::Keyword => "da-tk-kw",
		TokenKind::TypeName => "da-tk-ty",
		TokenKind::Field => "da-tk-fld",
		TokenKind::Comment => "da-tk-cmt",
		TokenKind::Label => "da-tk-lbl",
		TokenKind::Directive => "da-tk-dir",
		TokenKind::Punctuation => "da-tk-punc",
	}
}
