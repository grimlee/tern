//! A GitHub Actions workflow as a form: triggers, the job graph, steps with
//! their action versions, problems, secrets and the latest runs.
//!
//! The head names the workflow and its triggers (branch filters edit in
//! place, a schedule in words with a cron picker), the last ten runs as
//! squares that open them, and **Run workflow** when it can be dispatched.
//! The job graph lays the jobs out in columns by `needs`, each card with
//! its runner, matrix, `if` in words and the latest run's state. The
//! selected job's steps sit on the right: action versions with their
//! updates (Update, Pin to SHA from the tags the host fetches), scripts
//! that expand, each step's state in the latest run per matrix leg and a
//! failed step's log. Problems (the workflow's lint and its schema-catalog
//! schema) and the secrets, variables and permissions it uses close the
//! form. Runs and tags come from the host ([`super::Feed`]); edits are
//! YAML ops on the text.

mod model;

use std::{path::Path, rc::Rc, sync::Arc};

use stencil_code::Feel;
use stencil_data::{
	NodeId as DataNode, Op, Tree,
	schema::Severity,
	workflow::{self as wf, Problem, Runs, Status, Tags, Workflow},
};
use stencil_hash::{HashMap, HashSet};
use stencil_i18n::tr;
use stencil_icons::{Icon, IconHandle};
use stencil_thread::Wake;
use stencil_ui::{
	Document, Event, EventKind, Key, NodeId, PointerButton, SvgElement, Tag, css::Property as P, ui,
};

use self::model::{Grid, Version};
use super::{
	Feed, Show,
	form::{
		commit,
		view::{button, el, text},
	},
	outline::schema::SchemaState,
	popup_row, replace_children,
};
use crate::host::{EditorAction, PopupItem, open_popup, with_state};

/// The graph's geometry (px).
const GRID: Grid = Grid { card_w: 158.0, card_h: 58.0, col_gap: 36.0, row_gap: 10.0 };

/// Which half has the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Area {
	/// The job graph.
	Jobs,
	/// The selected job's steps.
	Steps,
}

/// An open inline editor.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Edit {
	/// Trigger `i`'s branch filters.
	Branches(usize),
	/// Trigger `i`'s cron expression.
	Cron(usize),
	/// A new step of the selected job: `uses` or `run`.
	Step(&'static str),
	/// A new job.
	Job,
}

/// A mounted [`WorkflowView`]: the `Copy` handle apps use to reach its
/// state on its `.ed-dw` root node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WorkflowHandle {
	root: NodeId,
}

impl WorkflowHandle {
	/// Wraps an already-mounted `.ed-dw` root node as a [`WorkflowHandle`].
	#[must_use]
	pub const fn from_root(root: NodeId) -> Self {
		Self { root }
	}

	/// The `.ed-dw` root element.
	#[must_use]
	pub const fn root(self) -> NodeId {
		self.root
	}

	/// The workflow view, when mounted and not lent out.
	#[must_use]
	pub fn view(self, doc: &Document) -> Option<&WorkflowView> {
		doc.state::<WorkflowView>(self.root)
	}

	/// Calls `f` with the UI document and workflow view.
	pub fn with<R>(
		self,
		doc: &mut Document,
		f: impl FnOnce(&mut Document, &mut WorkflowView) -> R,
	) -> Option<R> {
		with_state(doc, self.root, f)
	}
}

/// A workflow's form (see the module docs).
pub struct WorkflowView {
	/// `.ed-dw`.
	root:    NodeId,
	/// `.ed-dw-head`.
	head:    NodeId,
	/// `.ed-dw-main`.
	main:    NodeId,
	/// `.ed-dw-pane`.
	pane:    NodeId,
	/// The Run workflow sheet's layer.
	layer:   NodeId,
	/// The document version shown.
	seen:    Option<u64>,
	/// The file's path.
	path:    String,
	/// The tree shown.
	tree:    Option<Arc<Tree>>,
	/// Its text.
	text:    Arc<str>,
	/// The workflow read from it.
	wf:      Workflow,
	/// Its lint.
	lint:    Vec<Problem>,
	/// The catalog's workflow schema and its check.
	schema:  SchemaState,
	/// The runs the host pushed.
	runs:    Option<Runs>,
	/// Action tags the host pushed, by `owner/repo`.
	tags:    HashMap<String, Tags>,
	/// Repositories whose tags were asked for.
	asked:   HashSet<String>,
	/// The selected job (its id).
	job:     Option<String>,
	/// The selected step of the job.
	step:    Option<usize>,
	/// Which half has the keyboard.
	area:    Area,
	/// The matrix leg whose steps show (its job run's name).
	leg:     Option<String>,
	/// Steps opened or closed against their default (job id, index).
	toggled: HashSet<(String, usize)>,
	/// The inline editor.
	edit:    Option<Edit>,
	/// Its field.
	input:   Option<NodeId>,
	/// The Run workflow sheet's fields: the branch, then each input.
	sheet:   Option<Vec<NodeId>>,
	/// What the inline editor held when the form was last rebuilt.
	typed:   Option<String>,
}

impl WorkflowView {
	/// Mounts a workflow form under `parent`.
	pub fn mount(doc: &mut Document, parent: NodeId, waker: &Wake) -> WorkflowHandle {
		let (mut head, mut main, mut pane, mut layer) =
			(NodeId::default(), NodeId::default(), NodeId::default(), NodeId::default());
		let root = ui!(retain doc, parent =>
			<div class="ed-dw" tabindex="0" role="form" aria-label={tr!("data_workflow.region")}>
				<div ref={&mut head} class="ed-dw-head"/>
				<div class="ed-dw-body">
					<div ref={&mut main} class="ed-dw-main"/>
					<div ref={&mut pane} class="ed-dw-pane"/>
				</div>
				<div ref={&mut layer} class="ed-dw-layer" hidden/>
			</div>
		);
		doc.on(root, EventKind::KeyDown, move |doc, ev| key(doc, root, ev));
		let view = Self {
			root,
			head,
			main,
			pane,
			layer,
			seen: None,
			path: String::new(),
			tree: None,
			text: Arc::from(""),
			wf: Workflow::default(),
			lint: Vec::new(),
			schema: SchemaState::new(waker.clone()),
			runs: None,
			tags: HashMap::default(),
			asked: HashSet::default(),
			job: None,
			step: None,
			area: Area::Jobs,
			leg: None,
			toggled: HashSet::default(),
			edit: None,
			input: None,
			sheet: None,
			typed: None,
		};
		doc.set_state(root, view);
		WorkflowHandle { root }
	}

	/// The root element.
	pub const fn root(&self) -> NodeId {
		self.root
	}

	/// Shows the workflow `tree`, parsed from `text` at document `version`;
	/// cheap when `version` is the one shown.
	pub fn show(
		&mut self,
		doc: &mut Document,
		text: &str,
		tree: &Tree,
		version: u64,
		show: &Show<'_>,
	) {
		if self.seen == Some(version) && self.path == show.path {
			return;
		}
		let _span = tracing::debug_span!("workflow_show", bytes = text.len()).entered();
		self.seen = Some(version);
		show.path.clone_into(&mut self.path);
		let tree = Arc::new(tree.clone());
		self.text = Arc::from(text);
		self.wf = Workflow::read(&tree);
		self.lint = if tree.errors.is_empty() {
			wf::lint(&self.wf, &tree, text)
		} else {
			Vec::new()
		};
		if tree.errors.is_empty() {
			self.schema.update(&tree, text, show.path, show.net);
		}
		self.tree = Some(tree);
		if self
			.job
			.as_ref()
			.is_none_or(|j| !self.wf.jobs.iter().any(|x| x.id == *j))
		{
			self.job = self.default_job();
			self.step = None;
		}
		tracing::debug!(jobs = self.wf.jobs.len(), problems = self.lint.len(), "workflow read");
		self.render(doc);
	}

	/// The job to show first: a failed one, else the first.
	fn default_job(&self) -> Option<String> {
		let failed = self.runs.as_ref().and_then(|runs| {
			self.wf.jobs.iter().find(|j| {
				model::summary(&model::job_runs(runs, j)).is_some_and(|(s, _)| s == Status::Failure)
			})
		});
		failed
			.or_else(|| self.wf.jobs.first())
			.map(|j| j.id.clone())
	}

	/// Applies runs or tags the host pushed.
	pub fn feed(&mut self, doc: &mut Document, feed: &Feed) {
		match feed {
			Feed::Runs(runs) => {
				let first = self.runs.is_none();
				self.runs = Some(runs.clone());
				self.leg = None;
				if first {
					let kept = self.job.take();
					self.job = self.default_job().or(kept);
				}
			},
			Feed::Tags(tags) => {
				self.tags.insert(tags.repo.clone(), tags.clone());
			},
			_ => return,
		}
		self.render(doc);
	}

	/// Applies finished background work (schema problems); true when
	/// anything changed.
	pub fn refresh(&mut self, doc: &mut Document) -> bool {
		let changed = self.schema.poll();
		if changed {
			self.render(doc);
		}
		changed
	}

	/// Whether no background work is out.
	pub const fn settled(&self) -> bool {
		self.schema.settled()
	}

	/// Gives the form the keyboard.
	pub fn focus(&self, doc: &mut Document) {
		doc.focus(self.input.unwrap_or(self.root));
	}

	/// The selected job (and step): the toolbar's crumbs (`jobs`, `build`).
	pub fn crumbs(&self) -> Vec<String> {
		let Some(job) = &self.job else {
			return Vec::new();
		};
		let mut out = vec![String::from("jobs"), job.clone()];
		if let (Some(i), Some(j)) = (self.step, self.current_job()) {
			let step = j.steps.get(i);
			let label = step.and_then(|s| s.name.clone()).or_else(|| {
				step.and_then(|s| {
					s.uses
						.as_ref()
						.map(|a| a.repo.clone())
						.or_else(|| s.id.clone())
				})
			});
			out.push(label.unwrap_or_else(|| (i + 1).to_string()));
		}
		out
	}

	/// The selected job's or step's node (⌘E to Source maps it to bytes).
	pub fn selected(&self) -> Option<DataNode> {
		let job = self.current_job()?;
		Some(
			self
				.step
				.and_then(|i| job.steps.get(i))
				.map_or(job.node, |s| s.node),
		)
	}

	/// Selects the job or step holding node `node` (⌘E from Source).
	pub fn select(&mut self, doc: &mut Document, node: DataNode) {
		let Some(tree) = self.tree.clone() else {
			return;
		};
		let mut at = Some(node);
		while let Some(n) = at {
			for job in &self.wf.jobs {
				if let Some(i) = job.steps.iter().position(|s| s.node == n) {
					self.job = Some(job.id.clone());
					self.step = Some(i);
					self.area = Area::Steps;
					self.render(doc);
					return;
				}
				if job.node == n {
					self.job = Some(job.id.clone());
					self.step = None;
					self.area = Area::Jobs;
					self.render(doc);
					return;
				}
			}
			at = tree.get(n).and_then(|x| x.parent);
		}
	}

	/// The newest major of action repository `repo`, from its tags.
	fn newest_major(&self, repo: &str) -> Option<String> {
		model::newest_major(&self.tags.get(repo)?.tags)
	}

	/// The selected job.
	fn current_job(&self) -> Option<&wf::Job> {
		let id = self.job.as_ref()?;
		self.wf.jobs.iter().find(|j| j.id == *id)
	}

	/// The jobs in graph order (columns left to right, top to bottom).
	fn order(&self) -> Vec<usize> {
		self.wf.columns().into_iter().flatten().collect()
	}

	/// The run legs of the selected job, and the one whose steps show.
	fn legs(&self) -> (Vec<&wf::JobRun>, Option<&wf::JobRun>) {
		let (Some(runs), Some(job)) = (&self.runs, self.current_job()) else {
			return (Vec::new(), None);
		};
		let legs = model::job_runs(runs, job);
		let shown = self
			.leg
			.as_ref()
			.and_then(|l| legs.iter().copied().find(|r| r.name == *l))
			.or_else(|| legs.iter().copied().find(|r| r.status == Status::Failure))
			.or_else(|| legs.first().copied());
		(legs, shown)
	}
}

/// The workflow form mounted at `root`, if it shows one.
fn with<R>(
	doc: &mut Document,
	root: NodeId,
	f: impl FnOnce(&mut Document, &mut WorkflowView) -> R,
) -> Option<R> {
	with_state(doc, root, f)
}

/// A status's class and icon.
const fn status_class(status: Status) -> &'static str {
	match status {
		Status::Success => "ok",
		Status::Failure => "bad",
		Status::Running | Status::Queued => "run",
		Status::Cancelled => "cancel",
		Status::Skipped => "skip",
	}
}

/// A status glyph under `parent`.
fn status_icon(doc: &mut Document, parent: NodeId, status: Status) -> NodeId {
	let s = el(doc, parent, Tag::Span, &format!("ed-dw-st {}", status_class(status)));
	let icon = match status {
		Status::Success => Icon::Check,
		Status::Failure => Icon::X,
		Status::Running | Status::Queued => Icon::Clock,
		Status::Cancelled | Status::Skipped => Icon::Minus,
	};
	IconHandle::mount(icon, doc, s);
	s
}

/// A status in a word (`failed`, `passed`).
fn status_word(status: Status) -> String {
	match status {
		Status::Success => tr!("data_workflow.passed"),
		Status::Failure => tr!("data_workflow.failed"),
		Status::Running => tr!("data_workflow.running"),
		Status::Queued => tr!("data_workflow.queued"),
		Status::Cancelled => tr!("data_workflow.cancelled"),
		Status::Skipped => tr!("data_workflow.skipped"),
	}
	.into_owned()
}

/// Seconds since the Unix epoch, now.
fn now_secs() -> i64 {
	web_time::SystemTime::now()
		.duration_since(web_time::UNIX_EPOCH)
		.map_or(0, |d| d.as_secs() as i64)
}

/// How long ago `then` was (`now`, `12m ago`, `3h ago`, `2d ago`).
fn ago(then: i64) -> String {
	let s = (now_secs() - then).max(0);
	match s {
		0..60 => tr!("data_workflow.just_now").into_owned(),
		60..3600 => tr!("data_workflow.mins_ago", n = s / 60),
		3600..86_400 => tr!("data_workflow.hours_ago", n = s / 3600),
		_ => tr!("data_workflow.days_ago", n = s / 86_400),
	}
}

/// Text with `` `code` `` spans in mono.
fn rich(doc: &mut Document, parent: NodeId, message: &str) {
	for (i, part) in message.split('`').enumerate() {
		if !part.is_empty() {
			text(doc, parent, if i % 2 == 1 { "mono" } else { "" }, part);
		}
	}
}

/// A line with its `${{ }}` expressions picked out.
fn script_line(doc: &mut Document, parent: NodeId, line: &str) {
	for (expr, part) in model::expressions(line) {
		text(doc, parent, if expr { "expr" } else { "" }, part);
	}
}

impl WorkflowView {
	/// Builds the form again from its state.
	fn render(&mut self, doc: &mut Document) {
		let keep = self.input.map(|n| doc.input_value(n).to_owned());
		self.typed.clone_from(&keep);
		self.input = None;
		doc.toggle_class(
			self.root,
			"broken",
			self.tree.as_ref().is_some_and(|t| !t.errors.is_empty()),
		);
		let head = self.head;
		replace_children(doc, head, |doc, host| self.render_head(doc, host));
		let main = self.main;
		replace_children(doc, main, |doc, host| {
			self.render_jobs(doc, host);
			self.render_problems(doc, host);
			self.render_secrets(doc, host);
		});
		let pane = self.pane;
		replace_children(doc, pane, |doc, host| self.render_pane(doc, host));
		if let Some(input) = self.input {
			if let Some(k) = keep {
				doc.set_input_value(input, &k);
			}
			doc.focus(input);
		}
	}

	/// The head: name, triggers, runs, Run workflow.
	fn render_head(&mut self, doc: &mut Document, head: NodeId) {
		let root = self.root;
		let icon = el(doc, head, Tag::Div, "ed-dw-icon");
		IconHandle::mount(Icon::Play, doc, icon);
		let ident = el(doc, head, Tag::Div, "ed-dw-id");
		let name = self.wf.name.clone().unwrap_or_else(|| {
			Path::new(&self.path)
				.file_stem()
				.and_then(|s| s.to_str())
				.unwrap_or_default()
				.to_owned()
		});
		text(doc, ident, "ed-dw-name", &name);
		let chips = el(doc, ident, Tag::Div, "ed-dw-triggers");
		for (i, t) in self.wf.triggers.clone().iter().enumerate() {
			if self.edit == Some(Edit::Branches(i)) {
				let c = el(doc, chips, Tag::Span, "ed-dw-trig editing");
				text(doc, c, "", &t.event);
				self.field(
					doc,
					c,
					&model::branches_text(&t.branches),
					&tr!("data_workflow.branches_hint"),
				);
				continue;
			}
			let c = button(doc, chips, "ed-dw-trig", "", move |doc, node| {
				trigger_click(doc, root, i, node);
			});
			doc.on(c, EventKind::PointerDown, move |doc, ev| {
				if ev.button == PointerButton::Secondary {
					ev.prevent();
					ev.stop();
					trigger_menu(doc, root, i, ev.current);
				}
			});
			if let Some(cron) = t.cron.as_deref() {
				IconHandle::mount(Icon::Clock, doc, c);
				text(doc, c, "", &wf::cron_words(cron).unwrap_or_else(|| cron.to_owned()));
			} else {
				text(doc, c, "", &t.event);
				let filters: Vec<&str> = t
					.branches
					.iter()
					.chain(&t.tags)
					.map(String::as_str)
					.collect();
				if !filters.is_empty() {
					text(doc, c, "ed-dw-filter", &format!(" · {}", filters.join(", ")));
				}
			}
			if self.edit == Some(Edit::Cron(i)) {
				self.render_cron(doc, chips, t.cron.as_deref().unwrap_or_default());
			}
		}
		let add = button(doc, chips, "ed-dw-trig add", "", move |doc, node| {
			add_trigger_menu(doc, root, node);
		});
		doc.set_attr(add, "aria-label", tr!("data_workflow.add_trigger"));
		IconHandle::mount(Icon::Plus, doc, add);
		el(doc, head, Tag::Span, "ed-dw-gap");
		// Runs and Run workflow.
		let side = el(doc, head, Tag::Div, "ed-dw-side");
		let top = el(doc, side, Tag::Div, "ed-dw-top");
		if let Some(runs) = &self.runs {
			let strip = el(doc, top, Tag::Div, "ed-dw-strip");
			for run in runs.runs.iter().rev() {
				let url = run.url.clone();
				let sq = button(
					doc,
					strip,
					&format!("ed-dw-sq {}", status_class(run.status)),
					"",
					move |doc, _| {
						doc.emit(root, EditorAction::OpenUrl(url.clone()));
					},
				);
				let label = tr!(
					"data_workflow.run_title",
					number = run.number,
					branch = run.branch.as_str(),
					status = status_word(run.status)
				);
				doc.set_attr(sq, "title", label.clone());
				doc.set_attr(sq, "aria-label", label);
			}
		}
		if self
			.wf
			.triggers
			.iter()
			.any(|t| t.event == "workflow_dispatch")
		{
			button(doc, top, "ed-dw-runbtn", &tr!("data_workflow.run_workflow"), move |doc, _| {
				with(doc, root, |doc, v| v.open_sheet(doc));
			});
		}
		if let Some(run) = self.runs.as_ref().and_then(|r| r.runs.first()) {
			let line = el(doc, side, Tag::Div, "ed-dw-latest");
			let state = text(
				doc,
				line,
				&format!("st {}", status_class(run.status)),
				&format!("{} {}", run.branch, status_word(run.status)),
			);
			let _ = state;
			let mut rest = String::new();
			if let Some(t) = run.started {
				rest.push(' ');
				rest.push_str(&ago(t.as_second()));
			}
			if let Some(s) = run.seconds {
				rest.push_str(" · ");
				rest.push_str(&model::duration(s));
			}
			text(doc, line, "", &rest);
		}
	}

	/// The cron picker under the schedule chips: the expression, its words
	/// and the next runs in local time.
	fn render_cron(&mut self, doc: &mut Document, parent: NodeId, cron: &str) {
		let pop = el(doc, parent, Tag::Div, "ed-dw-pop");
		doc.on(pop, EventKind::Click, |_, ev| ev.stop());
		let typed = self.typed.clone().unwrap_or_else(|| cron.to_owned());
		self.field(doc, pop, cron, &tr!("data_workflow.cron_hint"));
		let words = wf::cron_words(&typed);
		let w = text(
			doc,
			pop,
			"ed-dw-words",
			&words
				.clone()
				.unwrap_or_else(|| tr!("data_workflow.cron_bad").into_owned()),
		);
		doc.toggle_class(w, "bad", words.is_none());
		if words.is_some() {
			let tz = jiff::tz::TimeZone::system();
			for at in wf::cron_next(&typed, jiff::Timestamp::now(), 3) {
				let local = at
					.to_zoned(tz.clone())
					.strftime("%a %d %b · %H:%M")
					.to_string();
				text(doc, pop, "ed-dw-next mono", &local);
			}
		}
		text(
			doc,
			pop,
			"ed-dw-hint",
			&tr!("data_workflow.cron_keys", shortcut = stencil_kit::named_chord(&["enter"])),
		);
	}

	/// The inline editor's field holding `value`.
	fn field(&mut self, doc: &mut Document, parent: NodeId, value: &str, hint: &str) -> NodeId {
		let root = self.root;
		let n = el(doc, parent, Tag::Input, "ed-dw-in mono");
		doc.set_attr(n, "type", "text");
		doc.set_attr(n, "spellcheck", "false");
		doc.set_attr(n, "autocomplete", "off");
		doc.set_attr(n, "placeholder", hint.to_owned());
		doc.set_attr(n, "aria-label", hint.to_owned());
		doc.set_input_value(n, value);
		doc.on(n, EventKind::KeyDown, move |doc, ev| field_key(doc, root, ev));
		doc.on(n, EventKind::Input, move |doc, _| {
			with(doc, root, |doc, v| {
				if matches!(v.edit, Some(Edit::Cron(_))) {
					v.render(doc);
				}
			});
		});
		doc.on(n, EventKind::Click, |_, ev| ev.stop());
		self.input = Some(n);
		n
	}

	/// What the inline editor holds.
	fn input_text(&self, doc: &Document) -> Option<String> {
		self.input.map(|n| doc.input_value(n).to_owned())
	}

	/// The job graph.
	fn render_jobs(&mut self, doc: &mut Document, main: NodeId) {
		let root = self.root;
		let (sec, shead) = section(doc, main, &tr!("data_workflow.jobs"));
		let aside = tr!(
			"data_workflow.jobs_count",
			jobs = self.wf.jobs.len(),
			runs = self.wf.runs_per_event()
		);
		text(doc, shead, "aside", &aside);
		let columns = self.wf.columns();
		let (places, w, h) = model::layout(self.wf.jobs.len(), &columns, GRID);
		let scroll = el(doc, sec, Tag::Div, "ed-dw-graphs");
		let graph = el(doc, scroll, Tag::Div, "ed-dw-graph");
		doc.style(graph).set(P::Width, w);
		doc.style(graph).set(P::Height, h);
		let svg = doc.create(Tag::Svg);
		doc.add_class(svg, "ed-dw-wires");
		doc.set_attr(svg, "width", w.to_string());
		doc.set_attr(svg, "height", h.to_string());
		doc.set_attr(svg, "viewBox", format!("0 0 {w} {h}"));
		doc.append(graph, svg);
		for d in model::edges(&self.wf, &places, GRID) {
			let path = doc.create(Tag::SvgElement(SvgElement::Path));
			doc.set_attr(path, "d", d);
			doc.set_attr(path, "fill", "none");
			doc.set_attr(path, "stroke", "currentColor");
			doc.set_attr(path, "stroke-width", "1.25");
			doc.append(svg, path);
		}
		let runs = self.runs.clone();
		for (j, job) in self.wf.jobs.clone().iter().enumerate() {
			let Some(place) = places.get(j).copied().flatten() else {
				continue;
			};
			let summary = runs
				.as_ref()
				.and_then(|r| model::summary(&model::job_runs(r, job)));
			let card = el(doc, graph, Tag::Div, "ed-dw-card tp-press");
			doc.set_attr(card, "role", "button");
			doc.style(card).set(P::Left, place.x);
			doc.style(card).set(P::Top, place.y);
			doc.style(card).set(P::Width, GRID.card_w);
			doc.style(card).set(P::Height, GRID.card_h);
			doc.toggle_class(card, "sel", self.job.as_deref() == Some(job.id.as_str()));
			doc.toggle_class(card, "skipped", summary.is_some_and(|(s, _)| s == Status::Skipped));
			let title = el(doc, card, Tag::Div, "ed-dw-ctitle");
			if let Some((status, _)) = summary {
				status_icon(doc, title, status);
			}
			text(doc, title, "", job.name.as_deref().unwrap_or(&job.id));
			let runner = match &job.uses {
				Some(a) => a.text.clone(),
				None => model::runs_on(job),
			};
			text(doc, card, "ed-dw-cline", &runner);
			let mut line = String::new();
			let legs = job
				.matrix
				.as_ref()
				.filter(|m| !m.dynamic)
				.map_or(1, |m| m.legs);
			if legs > 1 {
				line.push('×');
				line.push_str(&legs.to_string());
			}
			let mut bad = false;
			let words = job.condition.as_deref().and_then(wf::if_words);
			let state = match summary {
				Some((Status::Failure, s)) => {
					bad = true;
					Some(s.map_or_else(
						|| tr!("data_workflow.failed").into_owned(),
						|s| tr!("data_workflow.failed_after", time = model::duration(s)),
					))
				},
				Some((Status::Skipped, _)) => Some(match &words {
					Some(w) => format!("{w} · {}", tr!("data_workflow.skipped")),
					None => tr!("data_workflow.skipped").into_owned(),
				}),
				Some((Status::Success, Some(s))) => Some(model::duration(s)),
				Some((status, _)) => Some(status_word(status)),
				None => words,
			};
			if let Some(state) = state {
				if !line.is_empty() {
					line.push_str(" · ");
				}
				line.push_str(&state);
			}
			let l = text(doc, card, "ed-dw-cline", &line);
			doc.toggle_class(l, "bad", bad);
			let jid = job.id.clone();
			doc.on(card, EventKind::Click, move |doc, _| {
				with(doc, root, |doc, v| {
					v.job = Some(jid.clone());
					v.step = None;
					v.area = Area::Jobs;
					v.leg = None;
					v.render(doc);
					doc.focus(v.root);
				});
				doc.emit(root, EditorAction::Feel(Feel::Selection));
			});
		}
		// Add job.
		if self.edit == Some(Edit::Job) {
			let row = el(doc, sec, Tag::Div, "ed-dw-addline open");
			self.field(doc, row, "", &tr!("data_workflow.job_hint"));
		} else {
			let row = button(doc, sec, "ed-dw-addline", "", move |doc, _| {
				with(doc, root, |doc, v| {
					v.edit = Some(Edit::Job);
					v.render(doc);
				});
			});
			IconHandle::mount(Icon::Plus, doc, row);
			text(doc, row, "", &tr!("data_workflow.add_job"));
		}
	}

	/// Problems: the lint, then the schema's.
	fn render_problems(&self, doc: &mut Document, main: NodeId) {
		let root = self.root;
		let Some(tree) = &self.tree else { return };
		let mut all: Vec<Listed> = self
			.lint
			.iter()
			.map(|p| (p.span.clone(), p.message.clone(), p.severity, p.fix.clone()))
			.collect();
		if let Some(checked) = self.schema.checked() {
			for p in &checked.problems {
				let span = tree.find(&p.path).map_or(0..0, |n| {
					let node = tree.node(n);
					if p.key {
						node
							.key
							.as_ref()
							.map_or_else(|| node.span.clone(), |k| k.span.clone())
					} else {
						node.span.clone()
					}
				});
				all.push((span, p.message.clone(), p.severity, None));
			}
		}
		all.sort_by_key(|p| p.0.start);
		if all.is_empty() {
			return;
		}
		let (sec, shead) = section(doc, main, &tr!("data_workflow.problems"));
		text(doc, shead, "count", &all.len().to_string());
		for (span, message, severity, fix) in all {
			let row = el(doc, sec, Tag::Div, "ed-dw-prob tp-press");
			let icon = el(doc, row, Tag::Span, "ed-dw-sev");
			if severity == Severity::Error {
				doc.add_class(icon, "bad");
				IconHandle::mount(Icon::WarnX, doc, icon);
			} else {
				doc.add_class(icon, "warn");
				IconHandle::mount(Icon::Warn, doc, icon);
			}
			let msg = el(doc, row, Tag::Span, "ed-dw-msg");
			rich(doc, msg, &message);
			if let Some((replacement, label)) = fix {
				let range = span.clone();
				button(doc, row, "ed-dw-fix", &label, move |doc, _| {
					let (range, replacement) = (range.clone(), replacement.clone());
					commit(doc, root, move |_, _| {
						Ok(vec![stencil_data::Splice { range, text: replacement }])
					});
				});
			}
			let line = model::line_of(&self.text, span.start);
			text(doc, row, "ed-dw-line", &tr!("data_workflow.line", n = line));
			let at = span.start;
			doc.on(row, EventKind::Click, move |doc, _| {
				with(doc, root, |doc, v| {
					if let Some(t) = v.tree.clone() {
						v.select(doc, t.at(at));
					}
				});
			});
		}
	}

	/// Secrets, variables and permissions.
	fn render_secrets(&self, doc: &mut Document, main: NodeId) {
		let w = &self.wf;
		if w.secrets.is_empty() && w.vars.is_empty() && w.permissions.is_empty() {
			return;
		}
		let (sec, _) = section(doc, main, &tr!("data_workflow.secrets"));
		let grid = el(doc, sec, Tag::Div, "ed-dw-facts");
		for (label, names) in [
			(tr!("data_workflow.secrets_label"), &w.secrets),
			(tr!("data_workflow.vars_label"), &w.vars),
		] {
			if names.is_empty() {
				continue;
			}
			text(doc, grid, "k", &label);
			let v = el(doc, grid, Tag::Div, "v chips");
			for n in names {
				text(doc, v, "ed-dw-chip mono", n);
			}
		}
		if !w.permissions.is_empty() {
			text(doc, grid, "k", &tr!("data_workflow.permissions_label"));
			let line: Vec<String> = w
				.permissions
				.iter()
				.map(|(scope, level)| {
					if scope.is_empty() {
						level.clone()
					} else {
						format!("{scope}: {level}")
					}
				})
				.collect();
			text(doc, grid, "v mono", &line.join(" · "));
		}
	}

	/// The selected job's steps.
	fn render_pane(&mut self, doc: &mut Document, pane: NodeId) {
		let root = self.root;
		let Some(job) = self.current_job().cloned() else {
			text(doc, pane, "ed-dw-empty", &tr!("data_workflow.no_jobs"));
			return;
		};
		let head = el(doc, pane, Tag::Div, "ed-dw-phead");
		text(doc, head, "ed-dw-ptitle", job.name.as_deref().unwrap_or(&job.id));
		if !job.needs.is_empty() {
			text(doc, head, "aside", &tr!("data_workflow.needs", jobs = job.needs.join(", ")));
		}
		let (legs, shown) = self.legs();
		let shown_name = shown.map(|r| r.name.clone());
		let legs: Vec<(String, Status)> = legs.iter().map(|r| (r.name.clone(), r.status)).collect();
		let shown = shown.cloned();
		// Matrix axes: a value picks the leg that ran it.
		if let Some(m) = job.matrix.as_ref().filter(|m| !m.axes.is_empty()) {
			for (axis, values) in &m.axes {
				let row = el(doc, pane, Tag::Div, "ed-dw-axis");
				text(doc, row, "k", axis);
				for value in values {
					let leg = legs
						.iter()
						.find(|(n, _)| n.contains(value.as_str()))
						.map(|(n, _)| n.clone());
					let on = leg.is_some() && leg == shown_name;
					let chip = button(doc, row, "ed-dw-chip mono", value, move |doc, _| {
						if let Some(leg) = leg.clone() {
							with(doc, root, |doc, v| {
								v.leg = Some(leg);
								v.render(doc);
							});
						}
					});
					doc.toggle_class(chip, "on", on);
				}
			}
		} else if legs.len() > 1 {
			let row = el(doc, pane, Tag::Div, "ed-dw-axis");
			for (name, _) in &legs {
				let leg = name.clone();
				let chip = button(doc, row, "ed-dw-chip", name, move |doc, _| {
					with(doc, root, |doc, v| {
						v.leg = Some(leg.clone());
						v.render(doc);
					});
				});
				doc.toggle_class(chip, "on", Some(name) == shown_name.as_ref());
			}
		}
		if let Some(uses) = &job.uses {
			let row = el(doc, pane, Tag::Div, "ed-dw-calls");
			text(doc, row, "", &tr!("data_workflow.calls"));
			text(doc, row, "mono", &uses.text);
			return;
		}
		let list = el(doc, pane, Tag::Div, "ed-dw-steps");
		doc.set_attr(list, "role", "list");
		for (i, step) in job.steps.iter().enumerate() {
			let run = shown
				.as_ref()
				.and_then(|r| model::step_run(&job.steps, i, &r.steps));
			let failed = run.is_some_and(|r| r.status == Status::Failure);
			let open = failed != self.toggled.contains(&(job.id.clone(), i));
			let item = el(doc, list, Tag::Div, "ed-dw-stepbox");
			doc.toggle_class(item, "failed", failed);
			let row = el(doc, item, Tag::Div, "ed-dw-step tp-press");
			doc.toggle_class(row, "sel", self.step == Some(i));
			text(doc, row, "ed-dw-num", &(i + 1).to_string());
			let icon = el(doc, row, Tag::Span, "ed-dw-kind");
			if let Some(action) = &step.uses {
				IconHandle::mount(Icon::Cube, doc, icon);
				let label = match &action.path {
					Some(p) => format!("{}/{p}", action.repo),
					None if action.repo.is_empty() => action.text.clone(),
					None => action.repo.clone(),
				};
				let l = text(doc, row, "ed-dw-slabel", step.name.as_deref().unwrap_or(&label));
				doc.set_attr(l, "title", action.text.clone());
				if !action.at.is_empty() && !action.local {
					let kind = model::version(action);
					let shown_at = if model::is_sha(&action.at) {
						action.at[..7].to_owned()
					} else {
						action.at.clone()
					};
					let a = action.clone();
					let chip = button(doc, row, "ed-dw-ver mono", &shown_at, move |doc, node| {
						version_menu(doc, root, a.clone(), node);
					});
					doc.toggle_class(chip, "warn", kind != Version::Current);
					if kind != Version::Current
						&& !action.repo.is_empty()
						&& self.asked.insert(action.repo.clone())
					{
						// Outdated: the newest major comes from its tags.
						let repo = action.repo.clone();
						doc.after_for(root, 0.0, move |doc| {
							doc.emit(root, EditorAction::ActionTags(repo));
						});
					}
					if let Version::Deprecated(floor) = kind {
						let major = self
							.newest_major(&action.repo)
							.unwrap_or_else(|| floor.to_owned());
						let a = action.clone();
						let label = format!("→ {major}");
						button(doc, row, "ed-dw-bump", &label, move |doc, _| {
							retarget(doc, root, &a, &major, None);
						});
					}
				}
			} else {
				IconHandle::mount(Icon::Terminal, doc, icon);
				let script = step.run.clone().unwrap_or_default();
				let l = el(doc, row, Tag::Span, "ed-dw-slabel mono");
				match &step.name {
					Some(n) => {
						doc.remove_class(l, "mono");
						doc.set_text(l, n);
					},
					None => script_line(doc, l, model::first_line(&script)),
				}
			}
			el(doc, row, Tag::Span, "ed-dw-gap");
			if let Some(r) = run {
				let st = status_icon(doc, row, r.status);
				if let Some(s) = r.seconds {
					doc.set_attr(st, "title", model::duration(s));
				}
			}
			let jid = job.id.clone();
			doc.on(row, EventKind::Click, move |doc, _| {
				with(doc, root, |doc, v| {
					if v.step == Some(i) {
						let key = (jid.clone(), i);
						if !v.toggled.remove(&key) {
							v.toggled.insert(key);
						}
					}
					v.step = Some(i);
					v.area = Area::Steps;
					v.render(doc);
					doc.focus(v.root);
				});
			});
			if open {
				let body = el(doc, item, Tag::Div, "ed-dw-sbody");
				if let Some(script) = &step.run {
					let pre = el(doc, body, Tag::Div, "ed-dw-script mono");
					if let Some(shell) = &step.shell {
						text(doc, pre, "ed-dw-shell", &format!("{shell}\n"));
					}
					for line in script.trim_end().lines() {
						let l = el(doc, pre, Tag::Div, "ed-dw-sl");
						script_line(doc, l, line);
					}
				}
				if failed && let Some(r) = &shown {
					if let Some(log) = &r.log {
						let pre = el(doc, body, Tag::Div, "ed-dw-log mono");
						for line in log.trim_end().lines() {
							let l = el(doc, pre, Tag::Div, "ed-dw-ll");
							match line.split_once(':') {
								Some((head, rest)) if head.trim().eq_ignore_ascii_case("error") => {
									text(doc, l, "err", head);
									text(doc, l, "", &format!(":{rest}"));
								},
								_ => doc.set_text(l, line),
							}
						}
					}
					let foot = el(doc, body, Tag::Div, "ed-dw-lfoot");
					let url = r.url.clone();
					let open_log = button(doc, foot, "ed-dw-link", "", move |doc, _| {
						doc.emit(root, EditorAction::OpenUrl(url.clone()));
					});
					text(
						doc,
						open_log,
						"",
						&if r.log.is_some() || self.runs.as_ref().is_some_and(|x| x.signed_in) {
							tr!("data_workflow.open_log").into_owned()
						} else {
							tr!("data_workflow.open_github").into_owned()
						},
					);
					IconHandle::mount(Icon::ArrowDiag, doc, open_log);
					el(doc, foot, Tag::Span, "ed-dw-gap");
					let leg = r
						.name
						.split_once(" (")
						.map_or(r.name.as_str(), |(_, l)| l.trim_end_matches(')'));
					let mut facts = leg.to_owned();
					if let Some(s) = run.and_then(|x| x.seconds).or(r.seconds) {
						facts.push_str(" · ");
						facts.push_str(&model::duration(s));
					}
					text(doc, foot, "aside", &facts);
				}
			}
		}
		// Add step.
		if let Some(Edit::Step(kind)) = self.edit {
			let row = el(doc, pane, Tag::Div, "ed-dw-addline open");
			let hint = if kind == "uses" {
				tr!("data_workflow.action_hint")
			} else {
				tr!("data_workflow.script_hint")
			};
			self.field(doc, row, "", &hint);
		} else {
			let row = button(doc, pane, "ed-dw-addline", "", move |doc, node| {
				add_step_menu(doc, root, node);
			});
			IconHandle::mount(Icon::Plus, doc, row);
			text(doc, row, "ed-dw-gap", &tr!("data_workflow.add_step"));
			text(doc, row, "aside", &tr!("data_workflow.add_step_kinds"));
		}
	}

	/// Opens the Run workflow sheet: the branch, then each input.
	fn open_sheet(&mut self, doc: &mut Document) {
		let root = self.root;
		let layer = self.layer;
		doc.remove_attr(layer, "hidden");
		let branch = self
			.runs
			.as_ref()
			.and_then(|r| r.runs.first())
			.map_or("main", |r| r.branch.as_str())
			.to_owned();
		let inputs: Vec<wf::Input> = self
			.wf
			.triggers
			.iter()
			.filter(|t| t.event == "workflow_dispatch")
			.flat_map(|t| t.inputs.clone())
			.collect();
		let mut fields = Vec::new();
		replace_children(doc, layer, |doc, host| {
			let sheet = el(doc, host, Tag::Div, "ed-dw-sheet");
			doc.set_attr(sheet, "role", "dialog");
			doc.on(sheet, EventKind::Click, |_, ev| ev.stop());
			doc.on(layer, EventKind::Click, move |doc, _| close_sheet(doc, root));
			text(doc, sheet, "ed-dw-stitle", &tr!("data_workflow.run_workflow"));
			let row = |doc: &mut Document, label: &str, value: &str, hint: &str| {
				let r = el(doc, sheet, Tag::Label, "ed-dw-srow");
				text(doc, r, "k", label);
				let n = el(doc, r, Tag::Input, "ed-dw-in");
				doc.set_attr(n, "type", "text");
				doc.set_attr(n, "spellcheck", "false");
				doc.set_attr(n, "placeholder", hint.to_owned());
				doc.set_input_value(n, value);
				doc.on(n, EventKind::KeyDown, move |doc, ev| match ev.key {
					Some(Key::Enter) => {
						ev.prevent();
						ev.stop();
						dispatch(doc, root);
					},
					Some(Key::Escape) => {
						ev.prevent();
						ev.stop();
						close_sheet(doc, root);
					},
					_ => ev.stop(),
				});
				n
			};
			fields.push(row(doc, &tr!("data_workflow.branch"), &branch, "main"));
			for input in &inputs {
				let hint = if input.options.is_empty() {
					input
						.description
						.clone()
						.unwrap_or_else(|| input.kind.clone())
				} else {
					input.options.join(" · ")
				};
				let label = if input.required {
					format!("{} *", input.name)
				} else {
					input.name.clone()
				};
				fields.push(row(doc, &label, input.default.as_deref().unwrap_or_default(), &hint));
			}
			let bar = el(doc, sheet, Tag::Div, "ed-dw-sbar");
			button(doc, bar, "ed-dw-cancel", &tr!("data_workflow.cancel"), move |doc, _| {
				close_sheet(doc, root);
			});
			button(doc, bar, "ed-dw-runbtn primary", &tr!("data_workflow.run"), move |doc, _| {
				dispatch(doc, root);
			});
		});
		doc.focus(fields[0]);
		self.sheet = Some(fields);
	}
}

/// A problem as the list shows it: where, what, how bad, its fix.
type Listed = (std::ops::Range<usize>, String, Severity, Option<(String, String)>);

/// A main-column section headed `title`: the section and its head.
fn section(doc: &mut Document, parent: NodeId, title: &str) -> (NodeId, NodeId) {
	let sec = el(doc, parent, Tag::Section, "ed-dw-sec");
	let head = el(doc, sec, Tag::Div, "ed-dw-shead");
	text(doc, head, "ed-dw-stitle", title);
	(sec, head)
}

/// Closes the Run workflow sheet.
fn close_sheet(doc: &mut Document, root: NodeId) {
	with(doc, root, |doc, v| {
		v.sheet = None;
		replace_children(doc, v.layer, |_, _| {});
		doc.set_attr(v.layer, "hidden", true);
		doc.focus(v.root);
	});
}

/// Run workflow: `gh workflow run` with the sheet's branch and inputs, in a
/// pane beside, from the repository's root.
fn dispatch(doc: &mut Document, root: NodeId) {
	let Some((cmd, cwd)) = with(doc, root, |doc, v| {
		let fields = v.sheet.as_ref()?;
		let mut values = fields.iter().map(|&n| doc.input_value(n).trim().to_owned());
		let branch = values
			.next()
			.filter(|b| !b.is_empty())
			.unwrap_or_else(|| String::from("main"));
		let inputs: Vec<(String, String)> = v
			.wf
			.triggers
			.iter()
			.filter(|t| t.event == "workflow_dispatch")
			.flat_map(|t| t.inputs.iter().map(|i| i.name.clone()))
			.zip(values)
			.collect();
		let path = Path::new(&v.path);
		let file = path.file_name()?.to_str()?;
		let cwd = model::repo_root(path)?;
		Some((model::gh_command(file, &branch, &inputs), cwd))
	})
	.flatten() else {
		return;
	};
	close_sheet(doc, root);
	tracing::debug!(command = cmd.as_str(), "workflow dispatched");
	doc.emit(root, EditorAction::RunCommand { command: cmd, cwd });
	doc.emit(root, EditorAction::Feel(Feel::Light));
}

/// A trigger chip's click: branch filters or the cron picker.
fn trigger_click(doc: &mut Document, root: NodeId, i: usize, invoker: NodeId) {
	let Some(edit) = with(doc, root, |_, v| {
		let t = v.wf.triggers.get(i)?;
		match t.event.as_str() {
			"schedule" => Some(Edit::Cron(i)),
			"push" | "pull_request" | "pull_request_target" => Some(Edit::Branches(i)),
			_ => None,
		}
	})
	.flatten() else {
		trigger_menu(doc, root, i, invoker);
		return;
	};
	with(doc, root, |doc, v| {
		v.edit = Some(edit);
		v.render(doc);
	});
}

/// A trigger's menu: remove it.
fn trigger_menu(doc: &mut Document, root: NodeId, i: usize, invoker: NodeId) {
	let Some(node) = with(doc, root, |_, v| v.wf.triggers.get(i).map(|t| t.node)).flatten() else {
		return;
	};
	let items = vec![PopupItem::Row {
		label:    tr!("data_workflow.remove_trigger").into_owned(),
		detail:   None,
		keys:     None,
		icon:     None,
		checked:  None,
		radio:    false,
		disabled: false,
		danger:   true,
		on_click: Rc::new(move |doc| {
			commit(doc, root, |tree, text| stencil_data::edit(tree, text, &Op::Remove { node }));
		}),
	}];
	popup(doc, root, invoker, items);
}

/// The menu of triggers to add.
fn add_trigger_menu(doc: &mut Document, root: NodeId, invoker: NodeId) {
	let Some(have) = with(doc, root, |_, v| {
		v.wf
			.triggers
			.iter()
			.map(|t| t.event.clone())
			.collect::<Vec<_>>()
	}) else {
		return;
	};
	let items = ["push", "pull_request", "workflow_dispatch", "release", "merge_group"]
		.into_iter()
		.filter(|e| !have.iter().any(|h| h == e))
		.map(|e| {
			popup_row(e, move |doc| {
				commit(doc, root, |tree, text| model::add_trigger(tree, text, e));
			})
		})
		.collect();
	popup(doc, root, invoker, items);
}

/// The add-step menu: an action or a script.
fn add_step_menu(doc: &mut Document, root: NodeId, invoker: NodeId) {
	let start = move |kind: &'static str| {
		move |doc: &mut Document| {
			with(doc, root, |doc, v| {
				v.edit = Some(Edit::Step(kind));
				v.render(doc);
			});
		}
	};
	let items = vec![
		popup_row(tr!("data_workflow.add_action"), start("uses")),
		popup_row(tr!("data_workflow.add_script"), start("run")),
	];
	popup(doc, root, invoker, items);
}

/// Opens `items` as a menu under `invoker`.
fn popup(doc: &mut Document, root: NodeId, invoker: NodeId, items: Vec<PopupItem>) {
	if items.is_empty() {
		return;
	}
	let rect = doc.rect_now(invoker).raw();
	doc.emit(root, EditorAction::Feel(Feel::Medium));
	open_popup(doc, root, rect.x, rect.y + rect.h + 4.0, Some(invoker), items);
}

/// An action version chip's menu: Update and Pin to SHA from the
/// repository's tags (asked for on first use).
fn version_menu(doc: &mut Document, root: NodeId, action: wf::Action, invoker: NodeId) {
	let Some((tags, ask)) = with(doc, root, |_, v| {
		let ask = v.asked.insert(action.repo.clone());
		(v.tags.get(&action.repo).cloned(), ask)
	}) else {
		return;
	};
	if ask && tags.is_none() && !action.repo.is_empty() {
		doc.emit(root, EditorAction::ActionTags(action.repo.clone()));
	}
	let mut items = Vec::new();
	if let Version::Deprecated(floor) = model::version(&action) {
		let major = tags
			.as_ref()
			.and_then(|t| model::newest_major(&t.tags))
			.unwrap_or_else(|| floor.to_owned());
		let a = action.clone();
		items.push(popup_row(tr!("data_workflow.update_to", version = major.as_str()), move |doc| {
			retarget(doc, root, &a, &major, None);
		}));
	}
	match tags.as_ref().and_then(|t| t.tags.first().cloned()) {
		Some((tag, sha)) => {
			if tag != action.at {
				let (a, t) = (action.clone(), tag.clone());
				items.push(popup_row(
					tr!("data_workflow.update_to", version = tag.as_str()),
					move |doc| {
						retarget(doc, root, &a, &t, None);
					},
				));
			}
			if sha != action.at {
				let a = action.clone();
				items.push(PopupItem::Row {
					label:    tr!("data_workflow.pin", version = tag.as_str()),
					detail:   Some(sha[..7.min(sha.len())].to_owned()),
					keys:     None,
					icon:     None,
					checked:  None,
					radio:    false,
					disabled: false,
					danger:   false,
					on_click: Rc::new(move |doc| retarget(doc, root, &a, &sha, Some(&tag))),
				});
			}
		},
		None if !action.repo.is_empty() => {
			items.push(PopupItem::Row {
				label:    tr!("data_workflow.looking_up").into_owned(),
				detail:   None,
				keys:     None,
				icon:     None,
				checked:  None,
				radio:    false,
				disabled: true,
				danger:   false,
				on_click: Rc::new(|_| {}),
			});
		},
		None => {},
	}
	if !action.repo.is_empty() {
		let url = format!("https://github.com/{}/releases", action.repo);
		items.push(PopupItem::Separator);
		items.push(popup_row(tr!("data_workflow.releases"), move |doc| {
			doc.emit(root, EditorAction::OpenUrl(url.clone()));
		}));
	}
	popup(doc, root, invoker, items);
}

/// Points `action` at `at` (with a version comment).
fn retarget(
	doc: &mut Document,
	root: NodeId,
	action: &wf::Action,
	at: &str,
	comment: Option<&str>,
) {
	let action = action.clone();
	commit(doc, root, |tree, text| Ok(model::retarget(tree, text, &action, at, comment)));
}

/// The form's keys.
fn key(doc: &mut Document, root: NodeId, ev: &mut Event) {
	let Some(k) = ev.key else { return };
	let mods = ev.mods;
	let handled = match k.lowercase() {
		Key::Up | Key::Down if mods.primary => reorder(doc, root, k == Key::Up),
		Key::Up | Key::Down => {
			with(doc, root, |doc, v| v.step_sel(doc, if k == Key::Up { -1 } else { 1 })).is_some()
		},
		Key::Right | Key::Enter if !mods.primary => with(doc, root, |doc, v| v.enter(doc)).is_some(),
		Key::Left | Key::Escape => with(doc, root, |doc, v| {
			if v.area == Area::Steps {
				v.area = Area::Jobs;
				v.step = None;
				v.render(doc);
				true
			} else {
				false
			}
		})
		.unwrap_or(false),
		Key::Backspace | Key::Delete if mods.primary => remove_selected(doc, root),
		key if super::add_key(key, mods) => with(doc, root, |doc, v| {
			v.edit = Some(Edit::Step("run"));
			v.render(doc);
		})
		.is_some(),
		_ => false,
	};
	if handled {
		ev.prevent();
		ev.stop();
		doc.emit(root, EditorAction::Feel(Feel::Selection));
	}
}

impl WorkflowView {
	/// Moves the selection by `by` in the area with the keyboard.
	fn step_sel(&mut self, doc: &mut Document, by: isize) {
		match self.area {
			Area::Jobs => {
				let order = self.order();
				if order.is_empty() {
					return;
				}
				let at = self
					.job
					.as_ref()
					.and_then(|j| order.iter().position(|&i| self.wf.jobs[i].id == *j));
				let next =
					at.map_or(0, |a| (a as isize + by).clamp(0, order.len() as isize - 1) as usize);
				self.job = Some(self.wf.jobs[order[next]].id.clone());
				self.leg = None;
			},
			Area::Steps => {
				let n = self.current_job().map_or(0, |j| j.steps.len());
				if n == 0 {
					return;
				}
				let next = self
					.step
					.map_or(0, |s| (s as isize + by).clamp(0, n as isize - 1) as usize);
				self.step = Some(next);
			},
		}
		self.render(doc);
	}

	/// ⏎/→: into the steps, or a step opens (or closes).
	fn enter(&mut self, doc: &mut Document) {
		match (self.area, self.step, self.job.clone()) {
			(Area::Jobs, _, Some(_)) => {
				self.area = Area::Steps;
				self.step = Some(0);
			},
			(Area::Steps, Some(i), Some(job)) => {
				let key = (job, i);
				if !self.toggled.remove(&key) {
					self.toggled.insert(key);
				}
			},
			_ => return,
		}
		self.render(doc);
	}
}

/// ⌘↑/⌘↓: moves the selected step (or job) up or down.
fn reorder(doc: &mut Document, root: NodeId, up: bool) -> bool {
	let Some((node, index, follow)) = with(doc, root, |_, v| {
		let job = v.current_job()?;
		if let (Area::Steps, Some(i)) = (v.area, v.step) {
			let to = if up {
				i.checked_sub(1)?
			} else {
				(i + 1 < job.steps.len()).then_some(i + 1)?
			};
			// Move counts the index before the move.
			Some((job.steps[i].node, if up { to } else { to + 1 }, Some(to)))
		} else {
			let i = v.wf.jobs.iter().position(|j| j.id == job.id)?;
			let to = if up {
				i.checked_sub(1)?
			} else {
				(i + 1 < v.wf.jobs.len()).then_some(i + 1)?
			};
			Some((job.node, if up { to } else { to + 1 }, None))
		}
	})
	.flatten() else {
		return false;
	};
	let moved =
		commit(doc, root, |tree, text| stencil_data::edit(tree, text, &Op::Move { node, index }));
	if moved && let Some(to) = follow {
		with(doc, root, |_, v| v.step = Some(to));
	}
	moved
}

/// ⌘⌫: removes the selected step (or job).
fn remove_selected(doc: &mut Document, root: NodeId) -> bool {
	let Some(node) = with(doc, root, |_, v| v.selected()).flatten() else {
		return false;
	};
	let removed =
		commit(doc, root, |tree, text| stencil_data::edit(tree, text, &Op::Remove { node }));
	if removed {
		with(doc, root, |_, v| v.step = None);
	}
	removed
}

/// Keys of the inline editor: ⏎ writes, Esc cancels.
fn field_key(doc: &mut Document, root: NodeId, ev: &mut Event) {
	match ev.key {
		Some(Key::Enter) => {
			ev.prevent();
			submit(doc, root);
		},
		Some(Key::Escape) => {
			ev.prevent();
			with(doc, root, |doc, v| {
				v.edit = None;
				v.render(doc);
				doc.focus(v.root);
			});
		},
		_ => {},
	}
	ev.stop();
}

/// Writes the inline editor's text.
fn submit(doc: &mut Document, root: NodeId) {
	let Some((edit, value, trigger, job)) = with(doc, root, |doc, v| {
		let edit = v.edit.clone()?;
		let value = v.input_text(doc)?.trim().to_owned();
		let trigger = match &edit {
			Edit::Branches(i) | Edit::Cron(i) => v.wf.triggers.get(*i).cloned(),
			_ => None,
		};
		Some((edit, value, trigger, v.current_job().cloned()))
	})
	.flatten() else {
		return;
	};
	let done = match (&edit, trigger, job) {
		(Edit::Branches(_), Some(t), _) => {
			let branches = model::parse_branches(&value);
			commit(doc, root, |tree, text| model::set_branches(tree, text, &t, &branches))
		},
		(Edit::Cron(_), Some(t), _) => {
			wf::cron_words(&value).is_some()
				&& commit(doc, root, |tree, text| model::set_cron(tree, text, &t, &value))
		},
		(Edit::Step(kind), _, Some(job)) if !value.is_empty() => {
			commit(doc, root, |tree, text| model::add_step(tree, text, &job, kind, &value))
		},
		(Edit::Job, ..) if !value.is_empty() => {
			commit(doc, root, |tree, text| model::add_job(tree, text, &value))
		},
		_ => false,
	};
	with(doc, root, |doc, v| {
		if done && edit == Edit::Job {
			v.job = Some(value.clone());
		}
		v.edit = None;
		v.render(doc);
		doc.focus(v.root);
	});
	if !done {
		tracing::debug!(?edit, "workflow edit not written");
	}
}
