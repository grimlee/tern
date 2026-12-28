//! One quiet column of agents. Keep actions and metrics with the selected
//! row; a selection costs no space in the transcript or over the editor.

use std::{borrow::Cow, fmt::Write as _};

use stencil_i18n::tr;
use stencil_ui::{Document, NodeId, css::Length, ui};
use tern_icons::Icon;
use tern_surface::fleet::Status;

use super::{Action, Agent, Filter, State, Verb, key};

fn state_label(status: Status) -> Cow<'static, str> {
	match status {
		Status::Running => tr!("stage.inspector.state_running"),
		Status::Queued => tr!("stage.inspector.state_queued"),
		Status::Done => tr!("stage.inspector.state_done"),
		Status::Failed => tr!("stage.inspector.state_failed"),
		Status::Stopped => tr!("stage.inspector.state_stopped"),
	}
}

fn status(a: &Agent) -> Cow<'static, str> {
	if a.waiting {
		tr!("stage.inspector.state_waiting")
	} else {
		a.status
			.map_or_else(|| tr!("stage.inspector.state_idle"), state_label)
	}
}

/// One quiet mark per row. A tool name is already in the activity line, so
/// the mark only says whether the agent is working, waiting or failed.
fn mark(a: &Agent) -> Option<&'static str> {
	match a.status? {
		Status::Failed => Some("failed"),
		Status::Done => Some("done"),
		Status::Queued => Some("queued"),
		Status::Running if a.waiting => Some("waiting"),
		Status::Running => Some("working"),
		_ => None,
	}
}

/// The model and the effort the agent reported, as one line of text.
fn engine(a: &Agent) -> Option<String> {
	match (a.display.as_str(), a.thinking.as_deref()) {
		("", None) => None,
		("", Some(level)) => Some(level.to_owned()),
		(model, None) => Some(model.to_owned()),
		(model, Some(level)) => Some(format!("{model} · {level}")),
	}
}

fn summary(a: &Agent) -> Cow<'_, str> {
	if let Some(why) = &a.why {
		return Cow::Borrowed(why);
	}
	if let Some(call) = &a.call {
		if !call.tool.is_empty() {
			return format!("{} {}", call.tool, call.text).into();
		}
		if !call.text.is_empty() {
			return Cow::Borrowed(&call.text);
		}
	}
	if let Some((tool, text)) = &a.tool {
		return Cow::Borrowed(if text.is_empty() { tool } else { text });
	}
	if !a.task.is_empty() {
		return Cow::Borrowed(&a.task);
	}
	status(a)
}

fn metrics(a: &Agent) -> String {
	let mut out = a.role.clone().unwrap_or_default();
	if let Some(n) = a.tools {
		if !out.is_empty() {
			out.push_str(" · ");
		}
		out.push_str(&tr!("stage.inspector.tools", count = n));
	}
	if let Some(n) = a.tokens {
		if !out.is_empty() {
			out.push_str(" · ");
		}
		out.push_str(&tr!(
			"stage.inspector.tokens",
			value = tern_surface::kinds::work::compact(n as f64)
		));
	}
	if let Some(cost) = a.cost {
		if !out.is_empty() {
			out.push_str(" · ");
		}
		if cost < 0.01 {
			out.push_str("<$0.01");
		} else {
			let _ = write!(out, "${cost:.2}");
		}
	}
	out
}

pub(super) fn panel(doc: &mut Document, root: NodeId, s: &mut State) {
	let data = &s.input.data;
	let tray = data.tray.as_ref();
	let selected = s.selected_index();
	let query = s.options.query.as_str();
	let enabled = s.input.listening;
	let sort = s.options.sort.title();
	let expanded = tray.is_some_and(|t| t.peek.as_deref() == Some("done"));
	let super::list::History { counts, group: done, count: finished, entries: history } =
		super::list::history(data, &s.options);
	let field = &mut s.field;
	let labels = &mut s.labels;
	let rows = s.rows.iter().enumerate().map(|(i, row)| {
		let a = &data.agents[row.index];
		(i, row, a, summary(a), mark(a), engine(a))
	});
	let none = s.rows.is_empty() && done.is_none();
	ui!(patch doc, root =>
		<section class="ai" aria-label={tr!("stage.inspector.region")}
			on:keydown={move |doc, ev| key(doc, root, ev)}>
			<header class="ai-head" class:searching={s.searching}>
				<span class="ai-title">{tr!("stage.inspector.title")}</span>
				<label class="ai-search"><i:search/>
					<input ref={field} type="search" placeholder={tr!("stage.inspector.search")} aria-label={tr!("stage.inspector.search")}
						spellcheck="false" autocomplete="off" value:sync={query}
						on:input={|doc, ev| {
							let q = doc.input_value(ev.target).to_owned();
							doc.emit(ev.current, Action::Search(q));
						}}/>
					if !query.is_empty() {
						<button class="icon-btn ai-clear" aria-label={tr!("stage.inspector.clear_search")} on:click={Action::Search(String::new())}><i:x-circle/></button>
					}
				</label>
				<button class="icon-btn ai-find" title={tr!("stage.inspector.search")} aria-label={tr!("stage.inspector.search")}
					aria-pressed={if s.searching { "true" } else { "false" }} on:click={Action::Find}>
					if s.searching { <i:x/> } else { <i:search/> }
				</button>
				<button class="icon-btn ai-sort" title={sort.as_ref()} aria-label={sort.as_ref()} aria-haspopup="menu"
					on:click={|doc, ev| { doc.emit(ev.current, Action::SortMenu(ev.current)); }}><i:sliders/></button>
				<button class="icon-btn ai-close" title={tr!("stage.inspector.close")} aria-label={tr!("stage.inspector.close")}
					on:click={Action::Close}><i:x/></button>
			</header>
			<div class="ai-filters" role="group" aria-label={tr!("stage.inspector.filters")}>
				for filter in Filter::ALL, key = filter as usize {
					<button class="ai-filter" class:on={s.options.filter == filter}
						aria-pressed={if s.options.filter == filter { "true" } else { "false" }}
						on:click={Action::Filter(filter)}>
						<span>{filter.label()}</span>
						if filter != Filter::All && counts[filter as usize] > 0 {
							<span class="ai-n">{counts[filter as usize]}</span>
						}
					</button>
				}
			</div>
			<div class="ai-list">
				if none {
					<div class="ai-empty">
						if data.agents.is_empty() && data.done.is_none() {
							<i:list-tree/><span>{tr!("stage.inspector.empty")}</span>
						} else {
							<i:search/><span>{tr!("stage.inspector.no_matches")}</span>
						}
					</div>
				}
				for (i, row, a, line, state, model) in rows, key = a.id.clone() {
					<div class="ai-entry" class:selected={selected == Some(i)} data-status={a.status.map_or("idle", Status::name)}
						data-agent={a.id.as_str()}
						style:--depth={row.depth.min(5)}>
						<div class="ai-row">
							if row.branch {
								<button class="ai-fold" class:folded={s.options.folded.contains(&a.id)}
									aria-expanded={if s.options.folded.contains(&a.id) { "false" } else { "true" }}
									aria-label={if s.options.folded.contains(&a.id) { tr!("stage.inspector.expand") } else { tr!("stage.inspector.collapse") }}
									on:click={Action::Fold(a.id.clone())}><i:chev-r/></button>
							}
							<button class="ai-item" id={(selected == Some(i)).then_some("tn-inspector-selected")}
								aria-expanded={if selected == Some(i) { "true" } else { "false" }}
								on:click={Action::Select(a.id.clone())}>
								<span class="ai-line">
									<span class="ai-name">{a.name.as_str()}</span>
									if let Some(model) = &model {
										<span class="ai-model" title={a.model.as_deref()}>{model.as_str()}</span>
									}
								</span>
								<span class="ai-line">
									<span class="ai-sub">{line.as_ref()}</span>
									<span class="ai-time">
										if let Some(state) = state {
											<span class="ai-mark" data-state={state} role="img" aria-label={status(a)}>
												if state == "done" { <i:check/> }
											</span>
										}
										if a.clock.is_some() {
											<span class="ai-elapsed" ref={&mut labels[i]}/>
										}
									</span>
								</span>
							</button>
						</div>
						if selected == Some(i) {
							<div class="ai-detail">
								<div class="ai-info">
									<span class="ai-stats">{metrics(a)}</span>
									if let Some(pct) = a.context {
										<span class="ai-context"
											aria-label={tr!("stage.inspector.context_percent", value = format!("{:.0}", pct * 100.0))}>
											<span class="ai-context-label">{tr!("stage.inspector.context")}</span>
											<span class="ai-bar"><i style:width={Length::Percent((pct * 100.0) as f32)}/></span>
											if let Some(label) = &a.context_label {
												<span>{label.as_str()}</span>
											} else {
												<span>{tr!("stage.inspector.percent", value = format!("{:.0}", pct * 100.0))}</span>
											}
										</span>
									} else if let Some(label) = &a.context_label {
										<span class="ai-context">{tr!("stage.inspector.context")}{label.as_str()}</span>
									}
								</div>
								if let Some(assignment) = a.assignment.as_deref().or_else(|| (!a.task.is_empty() && (a.call.is_some() || a.tool.is_some())).then_some(a.task.as_str())) && assignment != line {
									<div class="ai-task">{assignment}</div>
								}
								if let Some(call) = &a.call && (call.added > 0 || call.removed > 0 || call.failed) {
									<div class="ai-info">
										if call.added > 0 { <span class="ai-plus">{format!("+{}", call.added)}</span> }
										if call.removed > 0 { <span class="ai-minus">{format!("−{}", call.removed)}</span> }
										if call.failed { <span class="ai-minus">{tr!("stage.inspector.state_failed")}</span> }
									</div>
								}
								if !a.events.is_empty() && (s.activity || tray.is_some_and(|t| t.peek.as_deref() == Some(&a.id))) {
									<div class="ai-events">
										for (n, event) in a.events.iter().enumerate(), key = n {
											<div class="ai-event" data-state={event.state.as_str()}>
												if event.state == "ok" { <i:check/> } else if event.state == "err" { <i:x/> } else { <i:activity/> }
												<span>{event.tool.as_str()}</span><span class="ai-target">{event.text.as_str()}</span>
											</div>
										}
									</div>
								}
								<div class="ai-actions">
									if a.openable != Some(false) {
										<button class="ai-open" disabled={(!enabled).then_some(true)} on:click={Action::Run(Verb::Open, a.id.clone())}>{tr!("stage.inspector.open")}<i:arrow-diag/></button>
									}
									if a.acts.steer {
										<button class="ai-steer" disabled={(!enabled).then_some(true)} title={tr!("stage.inspector.message")} aria-label={tr!("stage.inspector.message")} on:click={Action::Run(Verb::Steer, a.id.clone())}><i:message/></button>
									}
									if a.acts.model {
										<button class="ai-change" disabled={(!enabled).then_some(true)} title={tr!("stage.inspector.model")} aria-label={tr!("stage.inspector.model")} on:click={Action::Run(Verb::Model, a.id.clone())}><i:asterisk/></button>
									}
									if a.acts.retry {
										<button class="ai-retry" disabled={(!enabled).then_some(true)} on:click={Action::Run(Verb::Retry, a.id.clone())}><i:refresh/>{tr!("stage.inspector.retry")}</button>
									}
									if a.acts.thread {
										<button class="ai-thread" disabled={(!enabled).then_some(true)} title={tr!("stage.inspector.details")} aria-label={tr!("stage.inspector.details")} on:click={Action::Run(Verb::Thread, a.id.clone())}><i:list/></button>
									}
									if a.acts.peek && a.card.is_some() && (a.events.is_empty() || tray.is_some_and(|t| t.peek.as_deref() == Some(&a.id))) {
										<button class="ai-peek" disabled={(!enabled).then_some(true)} title={tr!("stage.inspector.activity")} aria-label={tr!("stage.inspector.activity")} on:click={Action::Run(Verb::Peek, a.id.clone())}><i:history/></button>
									} else if !a.events.is_empty() {
										<button class="ai-peek" aria-expanded={if s.activity { "true" } else { "false" }} title={tr!("stage.inspector.activity")} aria-label={tr!("stage.inspector.activity")} on:click={Action::Activity}><i:history/></button>
									}
									if a.acts.stop {
										<button class="ai-stop" disabled={(!enabled).then_some(true)} title={tr!("stage.inspector.stop")} aria-label={tr!("stage.inspector.stop")} on:click={Action::Run(Verb::Stop, a.id.clone())}><i:stop/></button>
									}
								</div>
							</div>
						}
					</div>
				}
				if let Some(group) = done {
					<button class="ai-finished" aria-expanded={if expanded { "true" } else { "false" }} disabled={(!enabled).then_some(true)} on:click={Action::Run(Verb::Finished, String::new())}>
						<span class="ai-line"><i:history/><span class="ai-name">{tr!("stage.inspector.history")}</span><span>{finished}</span><i:chev/></span>
						if !expanded { <span class="ai-sub">{group.names.as_str()}</span> }
					</button>
					for e in history, key = e.id.clone() {
						<button class="ai-past" disabled={(!enabled || !e.openable).then_some(true)} on:click={Action::Run(Verb::Open, e.id.clone())}>
							<span class="ai-line"><span class="ai-name">{e.name.as_str()}</span><span>{state_label(e.status)}</span></span>
							<span class="ai-sub">{e.meta.as_str()}</span>
						</button>
					}
				}
			</div>
			if tray.is_some_and(|t| t.hub || !t.readonly) {
				<footer class="ai-foot">
					if tray.is_some_and(|t| t.hub) {
						<button class="ai-hub" disabled={(!enabled).then_some(true)} on:click={Action::Run(Verb::Hub, String::new())}><i:list-tree/>{tr!("stage.inspector.all_agents")}</button>
					}
					if tray.is_some_and(|t| !t.readonly) {
						<button class="ai-tape" disabled={(!enabled).then_some(true)} on:click={Action::Run(Verb::Tape, String::new())}><i:activity/>{tr!("stage.inspector.tape")}</button>
					}
				</footer>
			}
		</section>
	);
}
