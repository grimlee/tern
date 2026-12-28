//! Bottom collapsible drawer for `DisasmBlock`: Python REPL (with Run Script
//! `Alt+F7`), Output Log, Patched Bytes manager (with Apply to File & Revert
//! All), Expression Calculator (`?`), and Navigation & Undo History.

use stencil_disasm::{DisasmOp, ExportKind, static_eval_expr};
use stencil_ui::{Document, Key, NodeId, RetainedComponent, ScrollBlock, Tag, ui};
use tern_icons::Icon;

use super::{
	ActiveModal, BackendPhase, DisasmView, DrawerState, PendingKind, ReplEntry, chord_label,
	chord_title,
};
use crate::{
	session::{
		Pane,
		disasm::{DisasmBlock, DrawerTab},
	},
	view::{
		Tern,
		keymap::{self, Action, DisasmChord},
	},
};

#[derive(Clone)]
enum DrawerAct {
	SelectTab(DrawerTab),
	OpenRunScript,
	ClearTab,
	Close,
	ReplInput(String),
	ReplExecute(NodeId),
	ReplCycleHistory(NodeId, bool),
	FocusRoot,
	ApplyPatchedExe,
	RevertAllPatches,
	Jump(u64),
	RevertPatch(u64),
	EvalCalc(String),
	CopyText(String, String),
	NavBack,
	NavForward,
	Undo,
	Redo,
}

#[derive(Clone)]
struct LogLineData {
	text:    String,
	is_err:  bool,
	is_warn: bool,
	is_ok:   bool,
}

#[derive(Clone)]
struct PatchRowData {
	ea:      u64,
	ea_fmt:  String,
	orig:    u8,
	patched: u8,
}

#[derive(Clone)]
struct CalcKvData {
	label: &'static str,
	value: String,
}

#[derive(Clone, Default)]
struct CalcViewData {
	expr:        String,
	error:       Option<String>,
	rows:        Vec<CalcKvData>,
	jump_target: Option<(u64, String)>,
	history:     Vec<(String, String)>,
}

#[derive(Clone)]
struct NavLogRow {
	ea:     u64,
	ea_fmt: String,
	label:  String,
	is_cur: bool,
}

#[derive(Clone, Default)]
struct DrawerProps {
	tab:        DrawerTab,
	repl_hint:  Option<&'static str>,
	entries:    Vec<ReplEntry>,
	logs:       Vec<LogLineData>,
	patches:    Vec<PatchRowData>,
	calc:       CalcViewData,
	nav_rows:   Vec<NavLogRow>,
	nav_total:  usize,
	undo_rows:  Vec<(usize, String)>,
	undo_total: usize,
	scroll_seq: u64,
}

struct DrawerPaneState {
	props:           DrawerProps,
	body:            NodeId,
	input_node:      NodeId,
	calc_in:         Option<NodeId>,
	last_tab:        DrawerTab,
	last_calc_expr:  String,
	last_scroll_seq: u64,
	hist_pos:        Option<usize>,
	saved_draft:     String,
}

/// History exposes the alternatives (e.g. Escape and Alt+Left), distinct
/// from the successive chords of a single binding.
fn history_title(map: &keymap::Keymap, title: &str, chord: DisasmChord) -> String {
	let mut text = title.to_owned();
	for (index, keys) in map.keys(&Action::Disasm(chord)).enumerate() {
		text.push_str(if index == 0 { " (" } else { " / " });
		text.push_str(&keymap::label(&keymap::caps(keys)));
	}
	if text.len() != title.len() {
		text.push(')');
	}
	text
}

fn repl_instructions() -> String {
	let run = chord_label(DisasmChord::RunScript);
	let mut text = String::from(
		"Run Python expressions directly inside the live backend session. Use ↑/↓ for history",
	);
	if !run.is_empty() {
		text.push_str(" or ");
		text.push_str(&run);
		text.push_str(" to run a script file");
	}
	text.push('.');
	text
}

struct DrawerPane;

impl RetainedComponent for DrawerPane {
	type Action = std::convert::Infallible;
	type Props<'a> = DrawerProps;
	type State = DrawerPaneState;

	fn mount(doc: &mut Document, parent: NodeId, props: DrawerProps) -> (NodeId, DrawerPaneState) {
		let root = doc.create(Tag::Section);
		doc.append(parent, root);
		(root, DrawerPaneState {
			props,
			body: NodeId::default(),
			input_node: NodeId::default(),
			calc_in: None,
			last_tab: DrawerTab::Repl,
			last_calc_expr: String::new(),
			last_scroll_seq: 0,
			hist_pos: None,
			saved_draft: String::new(),
		})
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut DrawerPaneState, props: DrawerProps) {
		state.props = props;
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut DrawerPaneState) {
		state.calc_in = None;
		let p = &state.props;
		let is_repl = p.tab == DrawerTab::Repl;
		let hide_clear = p.tab == DrawerTab::Patches;
		let patch_cnt = p.patches.len();
		let hist_cnt = p.nav_total + p.undo_total;
		let tabs: [(DrawerTab, &'static str, Option<usize>); 5] = [
			(DrawerTab::Repl, "REPL", None),
			(DrawerTab::Log, "Output", None),
			(DrawerTab::Patches, "Patches", (patch_cnt > 0).then_some(patch_cnt)),
			(DrawerTab::Calculator, "Calculator", None),
			(DrawerTab::History, "History", (hist_cnt > 0).then_some(hist_cnt)),
		];
		let body_ref = &mut state.body;
		let input_ref = &mut state.input_node;
		let calc_in_ref = &mut state.calc_in;

		ui!(patch doc, root =>
			<section class="da-drawer" aria-label={stencil_i18n::tr!("disasm.disassembler_drawer")}>
				<header class="da-drawer-head">
					<div class="da-drawer-tabs" role="tablist">
						for (tab, label, count) in tabs, key = tab as u8 {
							<button class="da-drawer-tab" class:on={tab == p.tab} role="tab"
								on:click={DrawerAct::SelectTab(tab)}>
								<span class="da-drawer-tab-lbl">{label}</span>
								if let Some(n) = count {
									<span class="da-drawer-tab-cnt">{n.to_string()}</span>
								}
							</button>
						}
					</div>
					<div class="da-drawer-acts">
						<button class="da-ic-btn da-drawer-ic" class:hidden={!is_repl} hidden={!is_repl}
							title={chord_title("Run Python/IDC script file", DisasmChord::RunScript)} aria-label={stencil_i18n::tr!("disasm.run_script")}
							on:click={DrawerAct::OpenRunScript}>
							<i:play/>
						</button>
						<button class="da-ic-btn da-drawer-ic" class:hidden={hide_clear} hidden={hide_clear}
							title={stencil_i18n::tr!("disasm.clear_active_drawer_tab")} aria-label={stencil_i18n::tr!("disasm.clear")}
							on:click={DrawerAct::ClearTab}>
							<i:trash/>
						</button>
						<button class="da-ic-btn da-drawer-ic" title={stencil_i18n::tr!("disasm.close_drawer_j", shortcut = keymap::chord_label("cmd+j"))} aria-label={stencil_i18n::tr!("disasm.close_drawer")}
							on:click={DrawerAct::Close}>
							<i:x/>
						</button>
					</div>
				</header>
				<div ref={body_ref} class="da-drawer-body">
					match p.tab {
						DrawerTab::Repl => if p.entries.is_empty() {
							<div class="da-drawer-empty">{p.repl_hint.map_or_else(repl_instructions, str::to_owned)}</div>
						} else {
							for (i, entry) in p.entries.iter().enumerate(), key = i {
								<div class="da-repl-entry">
									<div class="da-repl-code da-mono da-sel">
										<span class="da-repl-ps">{">>> "}</span>
										<span>{entry.code.clone()}</span>
									</div>
									<div>
										if !entry.output.is_empty() {
											<pre class="da-repl-out da-mono da-sel">{entry.output.clone()}</pre>
										}
										if let Some(ref val) = entry.value {
											<div class="da-repl-val da-mono da-sel">
												<span class="da-repl-arrow">{"=> "}</span>
												<span>{val.clone()}</span>
											</div>
										}
										if let Some(ref err) = entry.error {
											<pre class="da-repl-err da-mono da-sel">{err.clone()}</pre>
										}
									</div>
								</div>
							}
						},
						DrawerTab::Log => if p.logs.is_empty() {
							<div class="da-drawer-empty">{stencil_i18n::tr!("disasm.no_log_entries_yet")}</div>
						} else {
							for (i, line) in p.logs.iter().enumerate(), key = i {
								<div class="da-log-line da-mono da-sel"
									class:is-err={line.is_err} class:is-warn={line.is_warn} class:is-ok={line.is_ok}>
									{line.text.clone()}
								</div>
							}
						},
						DrawerTab::Patches => <div class="da-patches-wrap">
							<div class="da-drawer-subbar">
								<span class="da-types-bar-lbl">{if patch_cnt == 1 {
									String::from("1 patched byte")
								} else {
									format!("{patch_cnt} patched bytes")
								}}</span>
								<div class="da-insp-head-acts">
									<button class="da-insp-link" title="Write patched executable to disk"
										on:click={DrawerAct::ApplyPatchedExe}>{stencil_i18n::tr!("disasm.apply_to_file")}</button>
									if !p.patches.is_empty() {
										<button class="da-insp-link" title="Revert all patched bytes to their original values"
											on:click={DrawerAct::RevertAllPatches}>
											<i:revert/><span>{stencil_i18n::tr!("disasm.revert_all")}</span>
										</button>
									}
								</div>
							</div>
							if p.patches.is_empty() {
								<div class="da-drawer-empty">{"No patched bytes recorded in this database."}</div>
							} else {
								<div class="da-patch-tbl">
									<div class="da-patch-row da-patch-hdr">
										<span class="da-patch-ea">{"EA"}</span>
										<span class="da-patch-byte">{stencil_i18n::tr!("disasm.original")}</span>
										<span class="da-patch-byte">{"Patched"}</span>
										<span class="da-patch-act">{stencil_i18n::tr!("disasm.action")}</span>
									</div>
									for (ea, patch) in p.patches.iter().map(|patch| (patch.ea, patch)), key = ea {
										<div class="da-patch-row" title={format!("Jump to {}", patch.ea_fmt)}
											on:click={DrawerAct::Jump(ea)}>
											<span class="da-patch-ea da-mono">{patch.ea_fmt.clone()}</span>
											<span class="da-patch-byte da-mono">{format!("0x{:02x}", patch.orig)}</span>
											<span class="da-patch-byte da-mono da-patch-new">{format!("0x{:02x}", patch.patched)}</span>
											<span class="da-patch-act">
												<button class="da-insp-link" title="Revert byte to original value"
													on:click={move |doc, ev| {
														ev.stop();
														doc.emit(ev.current, DrawerAct::RevertPatch(ea));
													}}>
													<i:revert/><span>{stencil_i18n::tr!("disasm.revert")}</span>
												</button>
											</span>
										</div>
									}
								</div>
							}
						</div>,
						DrawerTab::Calculator => <div class="da-calc-wrap">
							<div class="da-calc-bar">
								<span class="da-repl-ps da-mono">{"?"}</span>
								<input ref={calc_in_ref} class="da-repl-input da-mono" autocomplete="off" spellcheck="false"
									placeholder="Expression (e.g. 0x401000 + 0x20, main + 8, (1 << 16) - 1)…"
									on:keydown={|doc, ev| {
										let Some(key_ev) = ev.as_key() else {
											return;
										};
										match key_ev.key {
											Key::Enter => {
												ev.stop();
												ev.prevent();
												let expr = doc.input_value(ev.current).to_owned();
												doc.emit(ev.current, DrawerAct::EvalCalc(expr));
											},
											Key::Escape => {
												ev.stop();
												ev.prevent();
												doc.emit(ev.current, DrawerAct::FocusRoot);
											},
											_ => {
												if !key_ev.mods.primary && !key_ev.mods.alt && !key_ev.mods.secondary {
													ev.stop();
												}
											},
										}
									}}/>
								<button class="da-insp-link" title="Evaluate expression (Enter)"
									on:click={move |doc, ev| {
										if let Some(calc_in) = doc.component_state::<DrawerPane>(root).and_then(|s| s.calc_in) {
											let expr = doc.input_value(calc_in).to_owned();
											doc.emit(ev.current, DrawerAct::EvalCalc(expr));
										}
									}}>{"Eval"}</button>
							</div>
							if let Some(ref err) = p.calc.error {
								<pre class="da-repl-err da-mono da-sel">{err.clone()}</pre>
							} else if p.calc.rows.is_empty() {
								<div class="da-drawer-empty">{"Evaluate arithmetic, bitwise, or symbol expressions (?, e.g. main + 0x20)."}</div>
							} else {
								<div class="da-calc-tbl">
									for kv in p.calc.rows.iter(), key = kv.label {
										<div class="da-calc-item" title={format!("Click to copy {}: {}", kv.label, kv.value)}
											on:click={DrawerAct::CopyText(kv.value.clone(), kv.label.to_owned())}>
											<span class="da-calc-k">{kv.label}</span>
											<span class="da-calc-v da-mono da-sel">{kv.value.clone()}</span>
										</div>
									}
								</div>
								if let Some((addr, ref lbl)) = p.calc.jump_target {
									<button class="da-insp-link da-calc-jmp" title="Jump disassembler cursor to computed address"
										on:click={DrawerAct::Jump(addr)}>
										<i:arrow-right/><span>{lbl.clone()}</span>
									</button>
								}
							}
							if !p.calc.history.is_empty() {
								<div class="da-insp-sub">{stencil_i18n::tr!("disasm.recent_expressions")}</div>
								<div class="da-lvar-list">
									for (i, (expr, summary)) in p.calc.history.iter().enumerate(), key = i {
										<div class="da-lvar-row" title={format!("Re-evaluate: {expr}")}
											on:click={DrawerAct::EvalCalc(expr.clone())}>
											<span class="da-lvar-name da-mono">{expr.clone()}</span>
											<span class="da-lvar-loc da-mono">{summary.clone()}</span>
										</div>
									}
								</div>
							}
						</div>,
						DrawerTab::History => <div class="da-hist-grid">
							<section class="da-drawer-sec">
								<div class="da-insp-head">
									<span class="da-insp-head-lbl">
										<span>{stencil_i18n::tr!("disasm.navigation")}</span>
										<span class="da-insp-cnt">{p.nav_total.to_string()}</span>
									</span>
									<div class="da-insp-head-acts">
										<button class="da-insp-link"
											title={history_title(&keymap::current(), &stencil_i18n::tr!("disasm.navigate_back"), DisasmChord::Back)}
											on:click={DrawerAct::NavBack}>{stencil_i18n::tr!("disasm.back")}</button>
										<button class="da-insp-link"
											title={history_title(&keymap::current(), &stencil_i18n::tr!("disasm.navigate_forward"), DisasmChord::Forward)}
											on:click={DrawerAct::NavForward}>{stencil_i18n::tr!("disasm.forward")}</button>
									</div>
								</div>
								<div class="da-lvar-list">
									if p.nav_rows.is_empty() {
										<div class="da-insp-muted">{stencil_i18n::tr!("disasm.no_navigation_history_recorded_yet")}</div>
									} else {
										for (i, row) in p.nav_rows.iter().enumerate(), key = (i, row.ea) {
											<div class="da-lvar-row" class:on={row.is_cur}
												title={format!("Jump to {} ({})", row.label, row.ea_fmt)}
												on:click={DrawerAct::Jump(row.ea)}>
												<span class="da-xref-ea da-mono">{row.ea_fmt.clone()}</span>
												<span class="da-lvar-name">{row.label.clone()}</span>
											</div>
										}
									}
								</div>
							</section>
							<section class="da-drawer-sec">
								<div class="da-insp-head">
									<span class="da-insp-head-lbl">
										<span>{stencil_i18n::tr!("disasm.undo_log")}</span>
										<span class="da-insp-cnt">{p.undo_total.to_string()}</span>
									</span>
									<div class="da-insp-head-acts">
										<button class="da-insp-link"
											title={history_title(&keymap::current(), &stencil_i18n::tr!("disasm.undo_last_database_mutation"), DisasmChord::Undo)}
											on:click={DrawerAct::Undo}>
											<i:undo/><span>{stencil_i18n::tr!("files_carly.file_phone.undo")}</span>
										</button>
										<button class="da-insp-link"
											title={history_title(&keymap::current(), &stencil_i18n::tr!("disasm.redo_undone_mutation"), DisasmChord::Redo)}
											on:click={DrawerAct::Redo}>
											<i:redo/><span>{stencil_i18n::tr!("files_carly.file_phone.redo")}</span>
										</button>
									</div>
								</div>
								<div class="da-lvar-list">
									if p.undo_rows.is_empty() {
										<div class="da-insp-muted">{stencil_i18n::tr!("disasm.no_database_mutations_recorded_in_this_session")}</div>
									} else {
										for (step_num, summary) in p.undo_rows.iter(), key = *step_num {
											<div class="da-lvar-row">
												<span class="da-insp-cnt">{format!("#{step_num}")}</span>
												<span class="da-lvar-name da-sel">{summary.clone()}</span>
											</div>
										}
									}
								</div>
							</section>
						</div>,
					}
				</div>
				<div class="da-repl-bar" class:hidden={!is_repl} hidden={!is_repl}>
					<span class="da-repl-ps da-mono">{">>>"}</span>
					<input ref={input_ref} class="da-repl-input da-mono" autocomplete="off" spellcheck="false"
						placeholder="Python snippet (idaapi / bv / currentProgram)…"
						on:input={|doc, ev| {
							let val = doc.input_value(ev.current).to_owned();
							doc.emit(ev.current, DrawerAct::ReplInput(val));
						}}
						on:keydown={|doc, ev| {
							let Some(key_ev) = ev.as_key() else {
								return;
							};
							match key_ev.key {
								Key::Enter if !key_ev.mods.shift => {
									ev.stop();
									ev.prevent();
									doc.emit(ev.current, DrawerAct::ReplExecute(ev.current));
								},
								Key::Up => {
									ev.stop();
									ev.prevent();
									doc.emit(ev.current, DrawerAct::ReplCycleHistory(ev.current, true));
								},
								Key::Down => {
									ev.stop();
									ev.prevent();
									doc.emit(ev.current, DrawerAct::ReplCycleHistory(ev.current, false));
								},
								Key::Escape => {
									ev.stop();
									ev.prevent();
									doc.emit(ev.current, DrawerAct::FocusRoot);
								},
								_ => {
									if !key_ev.mods.primary && !key_ev.mods.alt && !key_ev.mods.secondary {
										ev.stop();
									}
								},
							}
						}}/>
					<button class="da-insp-link da-repl-run" title="Run Python snippet (Enter)"
						on:click={move |doc, ev| {
							if let Some(input) = doc.component_state::<DrawerPane>(root).map(|s| s.input_node) {
								doc.emit(ev.current, DrawerAct::ReplExecute(input));
							}
						}}>{stencil_i18n::tr!("disasm.run")}</button>
				</div>
			</section>
		);

		if let Some(calc_in) = state.calc_in
			&& (state.last_tab != DrawerTab::Calculator || state.last_calc_expr != p.calc.expr)
		{
			doc.set_input_value(calc_in, &p.calc.expr);
			state.last_calc_expr = p.calc.expr.clone();
		}
		state.last_tab = p.tab;

		if p.scroll_seq != state.last_scroll_seq {
			state.last_scroll_seq = p.scroll_seq;
			if matches!(p.tab, DrawerTab::Repl | DrawerTab::Log) {
				let body = state.body;
				doc.after_layout(body, move |doc| {
					if let Some(last) = doc.children(body).last().copied() {
						doc.scroll_into_view_within(last, body, ScrollBlock::End);
					}
				});
			}
		}
	}
}

/// Mounts the bottom drawer inside `parent` and records DOM handles on `state`.
pub fn mount(ui: &mut Document, parent: NodeId, id: u64, state: &mut DrawerState) {
	let root = ui.mount_component::<DrawerPane>(parent, DrawerProps::default());

	ui.on_action::<DrawerAct>(root, move |doc, act| {
		let act = act.clone();
		crate::view::defer(doc, move |app| match &act {
			DrawerAct::SelectTab(tab) => {
				if let Some(pane) = app.session.pane_mut(id)
					&& let Some(b) = pane.disasm_mut()
				{
					b.drawer_tab = *tab;
					b.drawer_open = true;
				}
				if let Some(view) = app.stage.registered_mut::<DisasmView>(id) {
					view.drawer.rev = view.drawer.rev.wrapping_add(1);
				}
				app.render();
			},
			DrawerAct::OpenRunScript => {
				super::open_modal(app, id, ActiveModal::RunScript { path: String::new() });
			},
			DrawerAct::ClearTab => {
				let tab = app
					.session
					.pane(id)
					.and_then(Pane::disasm)
					.map_or(DrawerTab::Repl, |b| b.drawer_tab);
				if let Some(view) = app.stage.registered_mut::<DisasmView>(id) {
					match tab {
						DrawerTab::Repl => view.drawer.entries.clear(),
						DrawerTab::Log => view.drawer.logs.clear(),
						DrawerTab::Patches => return,
						DrawerTab::Calculator => {
							view.calc_history.clear();
							view.calc_result = None;
						},
						DrawerTab::History => {
							view.nav_history_log.clear();
							view.undo_history.clear();
						},
					}
					view.drawer.rev = view.drawer.rev.wrapping_add(1);
				}
				app.render();
			},
			DrawerAct::Close => super::toggle_drawer(app, id, None),
			DrawerAct::ReplInput(val) => {
				app.ui
					.update_component::<DrawerPane, _>(root, |_, s| s.hist_pos = None);
				if let Some(view) = app.stage.registered_mut::<DisasmView>(id) {
					view.drawer.input = val.clone();
				}
			},
			DrawerAct::ReplExecute(input) => {
				app.ui.update_component::<DrawerPane, _>(root, |_, s| {
					s.hist_pos = None;
					s.saved_draft.clear();
				});
				execute_repl(app, id, *input);
			},
			DrawerAct::ReplCycleHistory(input, up) => {
				cycle_history(app, id, root, *input, *up);
			},
			DrawerAct::FocusRoot => {
				if let Some(view) = app.stage.registered::<DisasmView>(id) {
					app.ui.focus(view.root);
				}
			},
			DrawerAct::ApplyPatchedExe => {
				let path = super::default_export_path(app, id, ExportKind::PatchedExe);
				super::open_modal(app, id, ActiveModal::ExportFile {
					kind: ExportKind::PatchedExe,
					path,
				});
			},
			DrawerAct::RevertAllPatches => revert_all_patches(app, id),
			DrawerAct::Jump(ea) => super::jump_to(app, id, *ea),
			DrawerAct::RevertPatch(ea) => {
				super::submit_op(
					app,
					id,
					DisasmOp::RevertPatch { ea: *ea, size: 1 },
					PendingKind::Mutation,
				);
			},
			DrawerAct::EvalCalc(expr) => submit_calculator_expr(app, id, expr.clone()),
			DrawerAct::CopyText(val, lbl) => super::menus::copy_text(app, val, lbl),
			DrawerAct::NavBack => {
				super::nav_back(app, id);
			},
			DrawerAct::NavForward => {
				super::nav_forward(app, id);
			},
			DrawerAct::Undo => super::undo(app, id),
			DrawerAct::Redo => super::redo(app, id),
		});
		true
	});

	state.root = Some(root);
	state.rev = 1;
}

/// Focuses the Python REPL input if mounted.
pub fn focus_input(ui: &mut Document, view: &DisasmView) -> bool {
	let Some(input) = view
		.drawer
		.root
		.and_then(|root| ui.component_state::<DrawerPane>(root))
		.map(|pane| pane.input_node)
	else {
		return false;
	};
	ui.focus(input);
	true
}

/// Synchronizes the bottom drawer DOM against `view.drawer` and `block`.
pub fn sync(ui: &mut Document, view: &mut DisasmView, block: &DisasmBlock) {
	if !block.drawer_open {
		return;
	}
	let Some(root) = view.drawer.root else {
		return;
	};

	let repl_hint = if view.phase != BackendPhase::Ready {
		Some("Waiting for backend worker before Python REPL commands can execute.")
	} else if !view.meta.capabilities.python_repl {
		Some("Active backend does not expose a live Python REPL.")
	} else {
		None
	};

	let logs: Vec<LogLineData> = view
		.drawer
		.logs
		.iter()
		.map(|line| {
			let is_err = line.starts_with("Error:") || line.contains("exited");
			let is_warn = !is_err && (line.contains("fallback") || line.contains("Fallback"));
			let is_ok = !is_err
				&& !is_warn
				&& (line.contains("ready") || line.contains("Saved") || line.contains("Auto-saved"));
			LogLineData { text: line.clone(), is_err, is_warn, is_ok }
		})
		.collect();

	let patches: Vec<PatchRowData> = view
		.drawer
		.patches
		.iter()
		.map(|p| PatchRowData {
			ea:      p.ea,
			ea_fmt:  view.fmt_ea(p.ea),
			orig:    p.original,
			patched: p.patched,
		})
		.collect();

	let calc = build_calc_data(view);

	let nav_rows: Vec<NavLogRow> = view
		.nav_history_log
		.iter()
		.rev()
		.take(64)
		.map(|(ea, label)| NavLogRow {
			ea:     *ea,
			ea_fmt: view.fmt_ea(*ea),
			label:  label.clone(),
			is_cur: view.cursor_ea == *ea,
		})
		.collect();

	let undo_rows: Vec<(usize, String)> = view
		.undo_history
		.iter()
		.rev()
		.take(64)
		.enumerate()
		.map(|(idx, summary)| (view.undo_history.len().saturating_sub(idx), summary.clone()))
		.collect();

	let scroll_seq = (view.drawer.entries.len() as u64)
		.wrapping_mul(1_000_003)
		.wrapping_add(view.drawer.logs.len() as u64);

	ui.patch_component::<DrawerPane>(root, DrawerProps {
		tab: block.drawer_tab,
		repl_hint,
		entries: view.drawer.entries.clone(),
		logs,
		patches,
		calc,
		nav_rows,
		nav_total: view.nav_history_log.len(),
		undo_rows,
		undo_total: view.undo_history.len(),
		scroll_seq,
	});
}

fn build_calc_data(view: &DisasmView) -> CalcViewData {
	let mut data = CalcViewData {
		expr:        view.calc_expr.clone(),
		error:       None,
		rows:        Vec::new(),
		jump_target: None,
		history:     view.calc_history.iter().rev().take(20).cloned().collect(),
	};
	if let Some(res) = &view.calc_result {
		if res.ok {
			if !res.hex.is_empty() {
				data
					.rows
					.push(CalcKvData { label: "Hex", value: res.hex.clone() });
			}
			if !res.dec.is_empty() {
				data
					.rows
					.push(CalcKvData { label: "u64", value: res.dec.clone() });
			}
			if let Some(s) = res.signed {
				data
					.rows
					.push(CalcKvData { label: "i64", value: s.to_string() });
			}
			if !res.bin.is_empty() {
				data
					.rows
					.push(CalcKvData { label: "Bin", value: res.bin.clone() });
			}
			if !res.oct.is_empty() {
				data
					.rows
					.push(CalcKvData { label: "Oct", value: res.oct.clone() });
			}
			if !res.ascii.is_empty() {
				data
					.rows
					.push(CalcKvData { label: "ASCII", value: res.ascii.clone() });
			}
			if let Some(sym) = res.symbol.as_deref().filter(|s| !s.is_empty()) {
				data
					.rows
					.push(CalcKvData { label: "Symbol", value: sym.to_owned() });
			}
			if let Some(addr) = res.value {
				let in_range = addr != 0
					&& (view.meta.max_ea == 0 || (addr >= view.meta.min_ea && addr < view.meta.max_ea));
				if in_range {
					data.jump_target = Some((addr, format!("Jump to {}", view.fmt_ea(addr))));
				}
			}
		} else {
			data.error = res.error.clone();
		}
	}
	data
}

fn revert_all_patches(app: &mut Tern, id: u64) {
	let mut eas: Vec<u64> = app
		.stage
		.registered::<DisasmView>(id)
		.map(|v| v.drawer.patches.iter().map(|p| p.ea).collect())
		.unwrap_or_default();
	if eas.is_empty() {
		return;
	}
	eas.sort_unstable();
	eas.dedup();

	let mut runs: Vec<(u64, u32)> = Vec::new();
	for ea in eas {
		if let Some((start, len)) = runs.last_mut()
			&& start.saturating_add(u64::from(*len)) == ea
			&& *len < u32::MAX
		{
			*len += 1;
		} else {
			runs.push((ea, 1));
		}
	}
	for (ea, size) in runs {
		super::submit_op(app, id, DisasmOp::RevertPatch { ea, size }, PendingKind::Mutation);
	}
}

fn submit_calculator_expr(app: &mut Tern, id: u64, expr: String) {
	let trimmed = expr.trim().to_owned();
	if trimmed.is_empty() {
		return;
	}
	let is_ready = app
		.stage
		.registered::<DisasmView>(id)
		.is_some_and(|v| v.phase == BackendPhase::Ready);
	if is_ready {
		super::eval_calculator(app, id, trimmed);
		return;
	}
	if let Some(view) = app.stage.registered_mut::<DisasmView>(id) {
		view.calc_expr = trimmed.clone();
		let ea = (view.cursor_ea != 0).then_some(view.cursor_ea);
		if let Some(snap) = &view.static_snap {
			let res = static_eval_expr(snap, &trimmed, ea);
			let summary = if res.ok {
				if res.dec.is_empty() {
					res.hex.clone()
				} else {
					format!("{} ({})", res.hex, res.dec)
				}
			} else {
				res.error
					.clone()
					.unwrap_or_else(|| String::from("Evaluation error"))
			};
			view.calc_history.push((trimmed, summary));
			if view.calc_history.len() > 100 {
				view.calc_history.drain(0..25);
			}
			view.calc_result = Some(res);
			view.drawer.rev = view.drawer.rev.wrapping_add(1);
		}
	}
	app.render();
}

fn execute_repl(app: &mut Tern, id: u64, input_node: NodeId) {
	let code = app.ui.input_value(input_node).trim().to_owned();
	if code.is_empty() {
		return;
	}
	app.ui.set_input_value(input_node, "");

	let ready = if let Some(view) = app.stage.registered_mut::<DisasmView>(id) {
		view.drawer.input.clear();
		if view.drawer.history.last().is_none_or(|prev| prev != &code) {
			view.drawer.history.push(code.clone());
		}
		if view.phase != BackendPhase::Ready {
			view.drawer.entries.push(ReplEntry {
				code:   code.clone(),
				output: String::new(),
				value:  None,
				error:  Some(String::from("Backend worker is not ready yet.")),
			});
			view.drawer.rev = view.drawer.rev.wrapping_add(1);
			false
		} else {
			true
		}
	} else {
		return;
	};

	if ready {
		super::submit_op(app, id, DisasmOp::Exec { code: code.clone() }, PendingKind::ReplExec {
			code,
		});
	}
	app.render();
}

fn cycle_history(app: &mut Tern, id: u64, root: NodeId, input_node: NodeId, up: bool) {
	let Some(history) = app
		.stage
		.registered::<DisasmView>(id)
		.map(|v| v.drawer.history.clone())
	else {
		return;
	};
	let len = history.len();
	if len == 0 {
		return;
	}
	let current_text = app.ui.input_value(input_node).to_owned();
	let next_val = app.ui.update_component::<DrawerPane, _>(root, |_, st| {
		if up {
			let idx = match st.hist_pos {
				None => {
					st.saved_draft = current_text;
					len - 1
				},
				Some(cur) => cur.saturating_sub(1),
			};
			st.hist_pos = Some(idx);
			Some(history[idx].clone())
		} else {
			match st.hist_pos {
				None => None,
				Some(cur) if cur + 1 < len => {
					let idx = cur + 1;
					st.hist_pos = Some(idx);
					Some(history[idx].clone())
				},
				Some(_) => {
					st.hist_pos = None;
					Some(st.saved_draft.clone())
				},
			}
		}
	});
	if let Some(Some(val)) = next_val {
		if let Some(view) = app.stage.registered_mut::<DisasmView>(id) {
			view.drawer.input = val.clone();
		}
		app.ui.set_input_value(input_node, &val);
	}
}

#[cfg(test)]
mod tests {
	use crate::{
		plugins::PluginKeys,
		settings::{Binding, Settings},
		view::keymap::{self, Action, DisasmChord, Keymap},
	};

	#[test]
	fn history_titles_show_rebound_alternatives_and_omit_unbound_keys() {
		let mut settings = Settings::default();
		let back = Action::Disasm(DisasmChord::Back);
		let forward = Action::Disasm(DisasmChord::Forward);
		let plugins = PluginKeys::default();
		for (keys, actions) in Keymap::defaults(&settings, &plugins).binds() {
			if actions.contains(&back) || actions.contains(&forward) {
				settings
					.keybinds
					.insert(keymap::spelled(keys), Binding::Many(Vec::new()));
			}
		}
		for keys in ["f8", "f9>f10"] {
			settings
				.keybinds
				.insert(keys.to_owned(), Binding::One(back.to_string()));
		}
		let (map, errors) = Keymap::new(&settings, &plugins);
		assert!(errors.is_empty(), "{errors:?}");
		assert_eq!(super::history_title(&map, "Back", DisasmChord::Back), "Back (F8 / F9 F10)");
		assert_eq!(super::history_title(&map, "Forward", DisasmChord::Forward), "Forward");
	}
}
