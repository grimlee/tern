//! The Audits panel.
//!
//! Run (⌘⏎ or the button), then one gauge per category
//! with its 0–100 score and, under it, the category's failed audits worst
//! first: title, how many places fail, the fix hint and links to each place
//! (elements highlight on hover and reveal in Elements on click; stylesheet
//! places open in Sources).

use stencil_i18n::tr;
use stencil_icons::Icon;
use stencil_ui::{Document, EventKind, Key, NodeId, Tag, ui};

use super::{Category, Request, Target};
use crate::{
	link::{Highlight, Request as Top, Tab},
	view::{FrontState, Hosts, with_front},
};

/// The mounted Audits panel.
pub struct Panel {
	/// Its root element.
	pub root: NodeId,
	/// The gauges and categories.
	body:     NodeId,
	/// The status line beside Run.
	status:   NodeId,
	/// Every link's place, by `data-at`.
	targets:  Vec<Target>,
	/// The model version rendered.
	seen:     u64,
}

impl Panel {
	/// Mounts the panel into its host.
	pub fn mount(ui: &mut Document, hosts: &Hosts) -> Self {
		let host = hosts.panel(Tab::Audits);
		let (mut status, mut body) = Default::default();
		let root = ui!(retain ui, host =>
			<div class="dt-au">
				<div class="dt-toolbar">
					<button class="dt-au-run" title={tr!("audits.analyze_the_document", shortcut = stencil_kit::primary_chord("Enter"))}
						on:click={|doc, _| with_front(doc, |_, dt| dt.send(Top::Audits(Request::Run)))}>
						<i:play/>{tr!("audits.run_audits")}</button>
					<span ref={&mut status} class="dt-au-status"/>
				</div>
				<div ref={&mut body} class="dt-au-body"/>
			</div>
		);
		ui.on(root, EventKind::KeyDown, |doc, ev| {
			// ⌘, or a PC's Ctrl: hosts report both as `primary`.
			let cmd = ev.mods.primary;
			if cmd && ev.key == Some(Key::Enter) {
				with_front(doc, |_, dt| dt.send(Top::Audits(Request::Run)));
				ev.prevent();
				ev.stop();
			}
		});
		ui.on(body, EventKind::Click, |doc, ev| {
			let target = ev.target;
			with_front(doc, |doc, dt| {
				let Some(at) = target_at(doc, target) else {
					return;
				};
				match dt.panels.audits.targets.get(at).cloned() {
					Some(Target::Node { node, .. }) => dt.reveal_node(doc, node),
					Some(Target::Source { sheet, line, column, .. }) => {
						dt.reveal_source(doc, &sheet, line, column);
					},
					_ => {},
				}
			});
		});
		ui.on(body, EventKind::PointerMove, |doc, ev| {
			let target = ev.target;
			with_front(doc, |doc, dt| {
				let node =
					target_at(doc, target).and_then(|at| match dt.panels.audits.targets.get(at) {
						Some(Target::Node { node, .. }) => Some(*node),
						_ => None,
					});
				dt.send(Top::Highlight(node.map(Highlight::Node)));
			});
		});
		ui.on(body, EventKind::PointerLeave, |doc, _| {
			with_front(doc, |_, dt| dt.send(Top::Highlight(None)));
		});
		let panel = Self { root, body, status, targets: Vec::new(), seen: u64::MAX };
		panel.empty(ui);
		panel
	}

	/// The state before the first run.
	fn empty(&self, ui: &mut Document) {
		ui.reconcile_children(
			self.body,
			[(self.body, 0usize, ())],
			|doc, parent, _, _| {
				let empty = doc.create(Tag::Div);
				doc.add_class(empty, "dt-empty");
				doc.append_text(
					empty,
					&tr!("audits.run_audits_to_check_accessibility_contrast_dom_performance_and_css_best_practices"),
				);
				doc.append(parent, empty);
				empty
			},
			|_, _, _, _| {},
		);
		ui.set_text(self.status, &tr!("audits.not_run_yet"));
	}

	/// Renders what the agent published (after each run).
	pub(crate) fn render(ui: &mut Document, dt: &mut FrontState) {
		if dt.view().tab != Tab::Audits {
			return;
		}
		let version = dt.model().audits.version;
		if dt.panels.audits.seen == version {
			return;
		}
		dt.panels.audits.seen = version;
		let (categories, runs, elements) = {
			let m = dt.model();
			(m.audits.categories.clone(), m.audits.runs, m.audits.elements)
		};
		let p = &mut dt.panels.audits;
		if runs == 0 {
			p.empty(ui);
			return;
		}
		let issues: usize = categories.iter().map(|c| c.issues.len()).sum();
		let status = tr!("audits.status", elements = elements, issues = issues, runs = runs);
		ui.set_text(p.status, &status);
		p.targets.clear();
		render_body(ui, p.body, &categories, &mut p.targets);
	}
}

/// The `data-at` index of the link under `target`.
fn target_at(ui: &Document, target: NodeId) -> Option<usize> {
	let link = ui.closest(target, "[data-at]")?;
	ui.attr(link, "data-at")
		.and_then(|v| v.text())?
		.parse()
		.ok()
}

/// `good`, `ok` or `bad` for a score.
const fn grade(score: u8) -> &'static str {
	match score {
		90..=100 => "good",
		50..=89 => "ok",
		_ => "bad",
	}
}

/// Appends a `tag` with the space-separated `classes` and `text` to
/// `parent`.
fn el(
	ui: &mut stencil_ui::Document,
	parent: NodeId,
	tag: Tag,
	classes: &str,
	text: &str,
) -> NodeId {
	let n = ui.create(tag);
	for class in classes.split_whitespace() {
		ui.add_class(n, class);
	}
	if !text.is_empty() {
		ui.append_text(n, text);
	}
	ui.append(parent, n);
	n
}

/// Rebuilds the gauges and the categories.
fn render_body(
	ui: &mut Document,
	body: NodeId,
	categories: &[Category],
	targets: &mut Vec<Target>,
) {
	let mut rows = Vec::with_capacity(1 + categories.len());
	rows.push((body, 0usize, None));
	for (i, c) in categories.iter().enumerate() {
		rows.push((body, i + 1, Some((c, targets.len()))));
		for issue in &c.issues {
			targets.extend_from_slice(&issue.targets);
		}
	}
	let fill_gauges = |doc: &mut stencil_ui::Document, gauges: NodeId| {
		doc.add_class(gauges, "dt-au-gauges");
		for c in categories {
			let g = el(doc, gauges, Tag::Div, "dt-au-gauge", "");
			doc.add_class(g, grade(c.score));
			doc.set_attr(g, "role", "img");
			doc.set_attr(
				g,
				"aria-label",
				tr!("audits.category_score", category = &c.name, score = c.score),
			);
			el(doc, g, Tag::Span, "dt-au-score", &c.score.to_string());
			el(doc, g, Tag::Span, "dt-au-name", &c.name);
		}
	};
	let fill_cat = |doc: &mut Document, sec: NodeId, c: &Category, mut at: usize| {
		doc.add_class(sec, "dt-au-cat");
		doc.set_attr(sec, "aria-label", c.name.clone());
		let head = el(doc, sec, Tag::H3, "dt-au-head", "");
		let dot = el(doc, head, Tag::Span, "dt-au-dot", "");
		doc.add_class(dot, grade(c.score));
		el(doc, head, Tag::Span, "dt-au-title", &c.name);
		el(doc, head, Tag::Span, "dt-au-num", &c.score.to_string());
		let passed = c.audits - c.issues.len();
		el(
			doc,
			head,
			Tag::Span,
			"dt-au-meta",
			&tr!("audits.passed", passed = passed, total = c.audits),
		);
		if c.issues.is_empty() {
			el(doc, sec, Tag::Div, "dt-au-pass", &tr!("audits.no_issues_found"));
			return;
		}
		for issue in &c.issues {
			let row = el(doc, sec, Tag::Div, "dt-au-issue", "");
			let line = el(doc, row, Tag::Div, "dt-au-line", "");
			let mark = el(doc, line, Tag::Span, "dt-au-mark", "");
			doc.add_class(mark, if issue.score < 0.5 { "bad" } else { "ok" });
			el(doc, line, Tag::Span, "dt-au-text", &issue.title);
			el(doc, line, Tag::Span, "dt-au-count", &issue.count.to_string());
			el(doc, row, Tag::Div, "dt-au-hint", &issue.hint);
			let list = el(doc, row, Tag::Ul, "dt-au-links", "");
			for t in &issue.targets {
				let item = el(doc, list, Tag::Li, "dt-code", "");
				match t {
					Target::Node { label, detail, .. } => {
						let b = el(doc, item, Tag::Button, "dt-link dt-tag", label);
						doc.set_attr(b, "data-at", at.to_string());
						doc.set_attr(b, "title", tr!("audits.reveal_in_elements"));
						if !detail.is_empty() {
							el(doc, item, Tag::Span, "dt-au-detail", detail);
						}
					},
					Target::Source { sheet, line, label, .. } => {
						el(doc, item, Tag::Span, "dt-au-sel", label);
						let b = el(doc, item, Tag::Button, "dt-link", &format!("{sheet}:{line}"));
						doc.set_attr(b, "data-at", at.to_string());
						doc.set_attr(b, "title", tr!("audits.open_in_sources"));
					},
					Target::Note(text) => {
						el(doc, item, Tag::Span, "dt-au-detail", text);
					},
				}
				at += 1;
			}
			if issue.count > issue.targets.len() {
				let more = issue.count - issue.targets.len();
				el(doc, list, Tag::Li, "dt-au-more", &tr!("audits.more", more = more));
			}
		}
	};
	ui.reconcile_children(
		body,
		rows,
		|doc, parent, _, c| {
			let node = doc.create(match c {
				None => Tag::Div,
				Some(_) => Tag::Section,
			});
			doc.append(parent, node);
			match c {
				None => fill_gauges(doc, node),
				Some((c, at)) => fill_cat(doc, node, c, *at),
			}
			node
		},
		|doc, node, _, c| {
			for child in doc.children(node).to_vec() {
				doc.remove(child);
			}
			match c {
				None => fill_gauges(doc, node),
				Some((c, at)) => fill_cat(doc, node, c, *at),
			}
		},
	);
}
