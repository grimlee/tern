//! An ignore or attributes file as its rules: what each matches in the
//! worktree, why a path is ignored, which attributes it gets.
//!
//! DOM: `.ed-dr`, two panes. The left (`.ed-dr-main`) holds the "check a
//! path" field (ignore files; attributes files keep it atop the right pane)
//! with its verdict line, the filter, the rule rows (`.ed-dr-list`: section
//! titles, line numbers, pattern tokens, attribute chips, the census facts
//! or a lint on the right), the "Add a pattern…" field and the suggestions
//! (untracked paths to ignore, templates, large files to store in Git LFS).
//! The right (`.ed-dr-side`) explains the selection: an ignore rule's
//! largest matches and the rules files in effect; a path's resolved
//! attributes, its LFS state and the selected rule's attributes.
//!
//! The worktree facts are the host's ([`crate::data::Feed::Rules`],
//! [`crate::data::Feed::Verdict`]); edits are [`stencil_data::rules::RuleOp`]s
//! applied with [`crate::host::apply_edit`].

mod handlers;
pub mod model;

use std::path::Path;

use stencil_data::{
	rules::{Facts, Flavor, Lint, Rule, Rules, State, Verdict},
	schema::Severity,
};
use stencil_i18n::tr;
use stencil_icons::{Icon, IconHandle};
use stencil_thread::Wake;
use stencil_ui::{Document, NodeId, ScrollBlock, Tag, ui};

use self::model::{Fact, Row, Tok};
use super::{KeyClaims, Show, replace_children};
use crate::{host::with_state, human_size};

fn fix_hint(doc: &Document, root: NodeId) -> String {
	let keys = KeyClaims::get(doc, root).rules;
	if keys.fix {
		tr!("data_rules.menu_fix").into_owned()
	} else {
		tr!("data_rules.fixes", keys = stencil_kit::named_chord(keys.fix_keys()))
	}
}

/// An inline edit of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Edit {
	/// Rule `i`'s pattern.
	Pattern(usize),
	/// A new rule before rule `i` (the count appends).
	Insert(usize),
	/// The comment above rule `i`.
	Comment(usize),
	/// The value of attribute `name` of rule `i`.
	AttrValue(usize, String),
	/// A new attribute (`name`, `-name`, `name=value`) on rule `i`.
	AttrNew(usize),
}

/// A mounted [`RulesView`]: the `Copy` handle apps use to reach its state on
/// its `.ed-dr` root node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RulesHandle {
	root: NodeId,
}

impl RulesHandle {
	/// Wraps an already-mounted `.ed-dr` root node as a [`RulesHandle`].
	#[must_use]
	pub const fn from_root(root: NodeId) -> Self {
		Self { root }
	}

	/// The `.ed-dr` root element.
	#[must_use]
	pub const fn root(self) -> NodeId {
		self.root
	}

	/// The rules view, when mounted and not lent out.
	#[must_use]
	pub fn view(self, doc: &Document) -> Option<&RulesView> {
		doc.state::<RulesView>(self.root)
	}

	/// Calls `f` with the UI document and rules view.
	pub fn with<R>(
		self,
		doc: &mut Document,
		f: impl FnOnce(&mut Document, &mut RulesView) -> R,
	) -> Option<R> {
		with_state(doc, self.root, f)
	}
}

/// A rules file's view (see the module docs).
pub struct RulesView {
	root:      NodeId,
	main:      NodeId,
	/// The "check a path" field and its input.
	check:     NodeId,
	check_in:  NodeId,
	verdict:   NodeId,
	find:      NodeId,
	find_in:   NodeId,
	list:      NodeId,
	add_in:    NodeId,
	status:    NodeId,
	foot:      NodeId,
	/// The right pane's top (the attributes flavor's check field) and its
	/// content.
	side_top:  NodeId,
	pane:      NodeId,
	flavor:    Flavor,
	path:      String,
	version:   Option<u64>,
	text:      String,
	rules:     Option<Rules>,
	lints:     Vec<Lint>,
	fix_hint:  String,
	facts:     Option<Facts>,
	verdict_v: Option<Verdict>,
	rows:      Vec<Row>,
	/// Rule rows shown, with their elements.
	row_els:   Vec<(usize, NodeId)>,
	sel:       Option<usize>,
	/// The rule to select once the next version shows (after an edit).
	pending:   Option<usize>,
	query:     String,
	editing:   Option<(Edit, NodeId)>,
	/// The selected LFS rule lists its four attributes.
	show_quad: bool,
	read_only: bool,
}

impl RulesView {
	/// Mounts the rules view under `parent`.
	pub fn mount(doc: &mut Document, parent: NodeId, waker: &Wake) -> RulesHandle {
		let _ = waker;
		let (
			mut main,
			mut check,
			mut check_in,
			mut verdict,
			mut find,
			mut find_in,
			mut list,
			mut add,
			mut add_in,
			mut status,
			mut foot,
			mut side_top,
			mut pane,
		) = (
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
		);
		let root = ui!(retain doc, parent =>
			<div class="ed-dr" tabindex="0" role="region" aria-label={tr!("data_rules.region")}>
				<div ref={&mut main} class="ed-dr-main">
					<div class="ed-dr-top">
						<label ref={&mut check} class="ed-dr-check">
							<input ref={&mut check_in} class="ed-dr-check-in" type="text" autocomplete="off" spellcheck="false"
								aria-label={tr!("data_rules.check_label")}/>
							<span class="ed-dr-check-h">{tr!("data_rules.check_hint")}</span>
						</label>
						<div ref={&mut verdict} class="ed-dr-verdict" hidden/>
					</div>
					<div ref={&mut find} class="ed-dr-find" hidden>
						<input ref={&mut find_in} class="ed-dr-find-in" type="search" autocomplete="off" spellcheck="false"
							placeholder={tr!("data_rules.filter")} aria-label={tr!("data_rules.filter")}/>
					</div>
					<div ref={&mut list} class="ed-dr-list" role="listbox" aria-label={tr!("data_rules.region")}/>
					<label ref={&mut add} class="ed-dr-add">
						<input ref={&mut add_in} class="ed-dr-add-in" type="text" autocomplete="off" spellcheck="false"
							placeholder={tr!("data_rules.add_pattern")} aria-label={tr!("data_rules.add_pattern")}/>
					</label>
					<div ref={&mut status} class="ed-dr-status" hidden/>
					<div ref={&mut foot} class="ed-dr-foot"/>
				</div>
				<div class="ed-dr-side">
					<div ref={&mut side_top} class="ed-dr-side-top"/>
					<div ref={&mut pane} class="ed-dr-pane"/>
				</div>
			</div>
		);
		let search = IconHandle::mount(Icon::Search, doc, check).root;
		doc.insert_before(check, search, Some(check_in));
		let funnel = IconHandle::mount(Icon::Funnel, doc, find).root;
		doc.insert_before(find, funnel, Some(find_in));
		let plus = IconHandle::mount(Icon::Plus, doc, add).root;
		doc.insert_before(add, plus, Some(add_in));
		handlers::wire(doc, &handlers::Nodes {
			root,
			list,
			check_in,
			verdict,
			find_in,
			add_in,
			foot,
			pane,
		});
		let view = Self {
			root,
			main,
			check,
			check_in,
			verdict,
			find,
			find_in,
			list,
			add_in,
			status,
			foot,
			side_top,
			pane,
			flavor: Flavor::Ignore,
			path: String::new(),
			version: None,
			text: String::new(),
			rules: None,
			lints: Vec::new(),
			fix_hint: fix_hint(doc, root),
			facts: None,
			verdict_v: None,
			rows: Vec::new(),
			row_els: Vec::new(),
			sel: None,
			pending: None,
			query: String::new(),
			editing: None,
			show_quad: false,
			read_only: false,
		};
		doc.set_state(root, view);
		RulesHandle { root }
	}

	/// The root element.
	pub const fn root(&self) -> NodeId {
		self.root
	}

	/// The `Copy` handle for this view.
	#[must_use]
	pub const fn handle(&self) -> RulesHandle {
		RulesHandle { root: self.root }
	}

	/// Shows the rules `text` at document `version` (its flavor by
	/// `show.path`); cheap when `version` is the one shown.
	pub fn show(&mut self, doc: &mut Document, text: &str, version: u64, show: &Show<'_>) {
		if self.version == Some(version) && self.path == show.path {
			return;
		}
		let _span = tracing::debug_span!("rules_show", bytes = text.len()).entered();
		if self.path != show.path {
			show.path.clone_into(&mut self.path);
			self.flavor = Flavor::from_path(Path::new(show.path)).unwrap_or(Flavor::Ignore);
			self.facts = None;
			self.verdict_v = None;
			self.sel = None;
			// Attributes files check a path atop the right pane.
			if model::has_attrs(self.flavor) {
				doc.append(self.side_top, self.check);
			} else if let Some(&top) = doc.children(self.main).first()
				&& doc.parent(self.check) != Some(top)
			{
				let first = doc.children(top).first().copied();
				doc.insert_before(top, self.check, first);
			}
			doc.toggle_class(self.root, "attrs", model::has_attrs(self.flavor));
		}
		self.version = Some(version);
		text.clone_into(&mut self.text);
		let rules = stencil_data::rules::parse(text, self.flavor);
		self.lints = stencil_data::rules::lint(&rules);
		let n = rules.rules.len();
		self.rules = Some(rules);
		self.editing = None;
		self.sel = self
			.pending
			.take()
			.or(self.sel)
			.map(|s| s.min(n.saturating_sub(1)))
			.or_else(|| (n > 0).then_some(0))
			.filter(|&s| s < n);
		self.render(doc);
	}

	/// Relabel the fix actions in place, without interrupting an inline edit.
	pub(crate) fn refresh_keys(&mut self, doc: &mut Document) {
		let hint = fix_hint(doc, self.root);
		if self.fix_hint != hint {
			self.fix_hint = hint;
			for el in doc.query_all_in(self.list, ".fixk").unwrap() {
				doc.set_text(el, &self.fix_hint);
			}
		}
	}

	/// Whether nothing may be edited.
	pub(crate) fn set_read_only(&mut self, doc: &mut Document, read_only: bool) {
		self.read_only = read_only;
		doc.toggle_class(self.root, "ro", read_only);
	}

	/// Applies a census or a verdict the host pushed.
	pub fn feed(&mut self, doc: &mut Document, feed: &super::Feed) {
		match feed {
			super::Feed::Rules(facts) => {
				if self
					.facts
					.as_ref()
					.is_some_and(|f| f.generation > facts.generation)
				{
					return;
				}
				self.facts = Some(facts.clone());
				if self.rules.is_some() {
					self.render(doc);
				}
			},
			super::Feed::Verdict(v) => {
				self.verdict_v = Some(v.clone());
				self.render_verdict(doc);
				self.render_pane(doc);
			},
			super::Feed::Runs(_) | super::Feed::Tags(_) => {},
		}
	}

	/// Gives the view the keyboard.
	pub fn focus(&self, doc: &mut Document) {
		doc.focus(self.root);
	}

	/// The selected rule's pattern: the toolbar's crumb.
	pub fn crumbs(&self) -> Vec<String> {
		self
			.selected()
			.map_or_default(|r| vec![self.written(r).to_owned()])
	}

	/// The selected rule's byte offset in the text (⌘E to Source).
	pub fn offset(&self) -> Option<usize> {
		self.selected().map(|r| r.span.start)
	}

	/// Selects the rule on the line holding byte `offset` (⌘E from Source).
	pub fn reveal(&mut self, doc: &mut Document, offset: usize) {
		let at = self.rules.as_ref().and_then(|r| model::rule_at(r, offset));
		self.select(doc, at, true);
	}

	/// Gives the "check a path" field the keyboard (⌘L in Rules mode).
	pub fn focus_check(&self, doc: &mut Document) {
		doc.focus(self.check_in);
		doc.select_input(self.check_in);
	}

	/// Opens the rule filter (⌘F).
	pub fn open_find(&mut self, doc: &mut Document) {
		doc.remove_attr(self.find, "hidden");
		doc.focus(self.find_in);
		doc.select_input(self.find_in);
	}

	/// The selected rule.
	fn selected(&self) -> Option<&Rule> {
		self.rules.as_ref()?.rules.get(self.sel?)
	}

	/// Rule `r`'s pattern as written.
	fn written<'a>(&'a self, r: &'a Rule) -> &'a str {
		self.text.get(r.pattern_span.clone()).unwrap_or(&r.pattern)
	}

	/// The census, when it measured this text's rules.
	fn facts(&self) -> Option<&Facts> {
		let n = self.rules.as_ref()?.rules.len();
		self.facts.as_ref().filter(|f| f.rules.len() == n)
	}

	/// Shows an edit's error under the list (`None` clears it).
	fn set_status(&self, doc: &mut Document, status: Option<&str>) {
		doc.set_attr(self.status, "hidden", status.is_none());
		doc.set_text(self.status, status.unwrap_or(""));
	}

	/// Rebuilds the rows, the verdict, the foot and the pane.
	fn render(&mut self, doc: &mut Document) {
		self.render_rows(doc);
		self.render_verdict(doc);
		self.render_foot(doc);
		self.render_pane(doc);
	}

	/// The rule rows and section titles.
	fn render_rows(&mut self, doc: &mut Document) {
		self.row_els.clear();
		let Some(rules) = self.rules.clone() else {
			replace_children(doc, self.list, |_, _| {});
			return;
		};
		self.rows = model::rows(&rules, &self.text, &self.query);
		let facts = self.facts().map(|f| f.rules.clone());
		let attrs = model::has_attrs(self.flavor);
		let rows = self.rows.clone();
		let mut row_els = Vec::new();
		replace_children(doc, self.list, |doc, list| {
			for &row in &rows {
				match row {
					Row::Section(s) => {
						let title = rules.sections.get(s).map_or("", |s| s.title.as_str());
						let el = div(doc, list, "ed-dr-sec");
						let m = span(doc, el, "m");
						doc.set_text(m, "#");
						let t = span(doc, el, "t");
						doc.set_text(t, title);
					},
					Row::Rule(i) => {
						let rule = &rules.rules[i];
						let el = div(doc, list, "ed-dr-row");
						row_els.push((i, el));
						doc.set_attr(el, "role", "option");
						doc.set_attr(el, "data-rule", i as f64);
						doc.toggle_class(el, "on", self.sel == Some(i));
						doc.set_attr(
							el,
							"aria-selected",
							if self.sel == Some(i) { "true" } else { "false" },
						);
						let n = span(doc, el, "ed-dr-n");
						doc.set_text(n, &rule.line.to_string());
						let p = span(doc, el, "ed-dr-p");
						let written = self
							.text
							.get(rule.pattern_span.clone())
							.unwrap_or(&rule.pattern);
						let lint = self.lints.iter().find(|l| l.rule == i);
						// A lint not about one of the rule's attributes is about its
						// pattern (a re-include's span is the excluding rule's, which
						// its fix rewrites).
						let on_pattern = lint.is_some_and(|l| {
							!rule
								.attrs
								.iter()
								.any(|a| l.span.start < a.span.end && a.span.start < l.span.end)
						});
						doc.toggle_class(p, "bad", on_pattern);
						for (r, tok) in model::tokens(written) {
							let class = match tok {
								Tok::Neg => "neg",
								Tok::Glob => "glob",
								Tok::Slash => "sl",
								Tok::Text => "",
							};
							let s = span(doc, p, class);
							doc.set_text(s, &written[r]);
						}
						if attrs {
							let a = span(doc, el, "ed-dr-a");
							self.chips(doc, a, i, rule, lint, false);
						}
						let f = span(doc, el, "ed-dr-f");
						self.fact_into(doc, f, i, rule, facts.as_ref().and_then(|v| v.get(i)), lint);
					},
				}
			}
			if rows.is_empty() {
				let e = div(doc, list, "ed-dr-empty");
				doc.set_text(
					e,
					&if self.query.is_empty() {
						tr!("data_rules.empty")
					} else {
						tr!("data_rules.no_hits")
					},
				);
			}
		});
		self.row_els = row_els;
		if let Some(sel) = self.sel
			&& let Some(&(_, el)) = self.row_els.iter().find(|(i, _)| *i == sel)
		{
			doc.scroll_into_view(el, ScrollBlock::Nearest);
		}
	}

	/// A rule's attribute chips (`detail`: the right pane's editable ones).
	fn chips(
		&self,
		doc: &mut Document,
		parent: NodeId,
		i: usize,
		rule: &Rule,
		lint: Option<&Lint>,
		detail: bool,
	) {
		let lfs = stencil_data::rules::is_lfs(rule);
		if lfs && !(detail && self.show_quad) {
			let c = span(doc, parent, "chip lfs");
			IconHandle::mount(Icon::Database, doc, c);
			let t = span(doc, c, "");
			doc.set_text(t, &tr!("data_rules.lfs_chip"));
		}
		for (k, a) in rule.attrs.iter().enumerate() {
			if lfs
				&& !(detail && self.show_quad)
				&& matches!(a.name.as_str(), "filter" | "diff" | "merge" | "text")
			{
				continue;
			}
			let bad = lint.is_some_and(|l| l.span.start < a.span.end && a.span.start < l.span.end);
			let c = span(doc, parent, if bad { "chip bad" } else { "chip" });
			if detail {
				doc.set_attr(c, "data-act", "attr");
				doc.set_attr(c, "data-n", k as f64);
				doc.set_attr(c, "data-rule", i as f64);
			}
			match &a.state {
				State::Set => doc.set_text(c, &a.name),
				State::Unset => {
					let m = span(doc, c, "dim");
					doc.set_text(m, "-");
					doc.append_text(c, &a.name);
				},
				State::Unspecified => {
					let m = span(doc, c, "dim");
					doc.set_text(m, "!");
					doc.append_text(c, &a.name);
				},
				State::Value(v) => {
					let m = span(doc, c, "dim");
					doc.set_text(m, &format!("{}=", a.name));
					doc.append_text(c, v);
				},
			}
		}
	}

	/// A rule's right column: a lint, the tracked files, or what it matches.
	fn fact_into(
		&self,
		doc: &mut Document,
		f: NodeId,
		i: usize,
		rule: &Rule,
		facts: Option<&stencil_data::rules::RuleFacts>,
		lint: Option<&Lint>,
	) {
		if let Some(l) = lint {
			let attr_fix = model::has_attrs(self.flavor) && l.fix.is_some();
			if attr_fix {
				let t = span(doc, f, "lintw");
				doc.set_text(
					t,
					&l.fix
						.as_ref()
						.map_or_else(String::new, |(_, label)| label.clone()),
				);
				doc.set_attr(t, "title", l.message.clone());
			} else {
				let c = span(
					doc,
					f,
					if l.severity == Severity::Error {
						"lint"
					} else {
						"lint warn"
					},
				);
				doc.set_text(c, &l.message);
			}
			if l.fix.is_some() && !self.read_only {
				let k = span(doc, f, "fixk");
				doc.set_attr(k, "data-act", "fix");
				doc.set_attr(k, "data-rule", i as f64);
				doc.set_text(k, &self.fix_hint);
			}
			return;
		}
		if let Some(facts) = facts
			&& !facts.tracked.is_empty()
			&& !rule.negated
			&& !model::has_attrs(self.flavor)
		{
			let c = span(doc, f, "tracked");
			doc.set_text(c, &tr!("data_rules.tracked", count = facts.tracked.len()));
			doc.set_attr(c, "title", facts.tracked.join("\n"));
			let u = span(doc, f, "act");
			doc.set_attr(u, "data-act", "untrack");
			doc.set_attr(u, "data-rule", i as f64);
			doc.set_attr(u, "role", "button");
			doc.set_text(u, &tr!("data_rules.untrack"));
			return;
		}
		let (text, class) = match model::fact(rule, facts) {
			Fact::Unknown => return,
			Fact::NoMatches => (tr!("data_rules.no_matches").into_owned(), "none"),
			Fact::Keeps(n) => (tr!("data_rules.keeps", count = n), "keeps"),
			Fact::KeepsFolders(n) => (tr!("data_rules.keeps_folders", count = n), "keeps"),
			Fact::Count { folders, files, bytes, partial, all } => {
				(count_text(folders, files, bytes, partial, all, false), "")
			},
		};
		let s = span(doc, f, class);
		doc.set_text(s, &text);
	}

	/// The verdict line under the check field (ignore files).
	fn render_verdict(&self, doc: &mut Document) {
		let shown = !model::has_attrs(self.flavor)
			&& self
				.verdict_v
				.as_ref()
				.is_some_and(|v| !v.path.is_empty() && v.path == doc.input_value(self.check_in));
		doc.set_attr(self.verdict, "hidden", !shown);
		replace_children(doc, self.verdict, |doc, el| {
			let Some(v) = self.verdict_v.as_ref().filter(|_| shown) else {
				return;
			};
			if let Some(d) = &v.ignore {
				doc.toggle_class(self.verdict, "kept", d.negated);
				IconHandle::mount(if d.negated { Icon::Eye } else { Icon::EyeOff }, doc, el);
				let t = span(doc, el, "vt");
				doc.set_text(
					t,
					&if d.negated {
						tr!("data_rules.verdict_kept")
					} else {
						tr!("data_rules.verdict_ignored")
					},
				);
				let code = span(doc, el, "code");
				doc.set_attr(code, "data-act", "decider");
				doc.set_text(code, &d.pattern);
				let w = span(doc, el, "where");
				let line = match &d.source {
					None => tr!("data_rules.line_here", line = d.line),
					Some(file) => tr!("data_rules.line_other", line = d.line, file = file.as_str()),
				};
				doc.set_text(w, &format!("· {line}"));
				if d.source.is_some() {
					doc.set_attr(w, "data-act", "decider");
					doc.add_class(w, "link");
				}
			} else {
				doc.remove_class(self.verdict, "kept");
				IconHandle::mount(Icon::Eye, doc, el);
				let t = span(doc, el, "vt");
				doc.set_text(t, &tr!("data_rules.verdict_none"));
			}
			if !v.exists {
				let m = span(doc, el, "where");
				doc.set_text(m, &format!("· {}", tr!("data_rules.missing")));
			}
		});
	}

	/// The suggestions under the list: untracked paths and templates
	/// (ignore files), large files outside Git LFS (attributes files).
	fn render_foot(&self, doc: &mut Document) {
		replace_children(doc, self.foot, |doc, foot| {
			if self.read_only {
				return;
			}
			if model::has_attrs(self.flavor) {
				let Some(facts) = self.facts().filter(|f| !f.large.is_empty()) else {
					return;
				};
				let card = div(doc, foot, "ed-dr-large");
				IconHandle::mount(Icon::Warn, doc, card);
				let body = div(doc, card, "b");
				let files: u64 = facts.large.iter().map(|l| l.files).sum();
				let t = div(doc, body, "t");
				doc.set_text(t, &tr!("data_rules.large_title", count = files));
				let d = div(doc, body, "d");
				for (k, l) in facts.large.iter().enumerate() {
					if k > 0 {
						doc.append_text(d, " · ");
					}
					let c = span(doc, d, "code");
					doc.set_text(c, &l.pattern);
					doc.append_text(
						d,
						&format!(
							" {} · {}",
							tr!("data_rules.files", count = l.files),
							human_size(l.bytes)
						),
					);
				}
				let b = doc.create(Tag::Button);
				doc.set_attr(b, "type", "button");
				doc.add_class(b, "btn");
				doc.set_attr(b, "data-act", "track");
				doc.set_text(b, &tr!(model::track_label(facts.large.len())));
				doc.append(card, b);
				return;
			}
			let row = div(doc, foot, "ed-dr-sugg");
			let suggestions = self.facts().map_or_default(|f| f.untracked.clone());
			if !suggestions.is_empty() {
				let l = span(doc, row, "l");
				doc.set_text(l, &tr!("data_rules.untracked"));
				for (k, s) in suggestions.iter().take(3).enumerate() {
					let c = span(doc, row, "chip sugg");
					doc.set_attr(c, "data-act", "suggest");
					doc.set_attr(c, "data-n", k as f64);
					doc.set_attr(
						c,
						"title",
						tr!("data_rules.suggest_tip", pattern = s.pattern.as_str()),
					);
					let p = span(doc, c, "code");
					doc.set_text(p, &s.pattern);
					if s.count > 1 {
						let n = span(doc, c, "n");
						doc.set_text(n, &s.count.to_string());
					}
				}
			}
			let t = span(doc, row, "chip tmpl");
			doc.set_attr(t, "data-act", "template");
			IconHandle::mount(Icon::Plus, doc, t);
			let s = span(doc, t, "");
			doc.set_text(s, &tr!("data_rules.add_template"));
		});
	}

	/// The right pane for the selection and the checked path.
	fn render_pane(&self, doc: &mut Document) {
		replace_children(doc, self.pane, |doc, pane| {
			if model::has_attrs(self.flavor) {
				self.pane_attrs(doc, pane);
			} else {
				self.pane_ignore(doc, pane);
			}
		});
	}

	/// Ignore files: the selected rule's matches, the rules files in effect.
	fn pane_ignore(&self, doc: &mut Document, pane: NodeId) {
		let sec = div(doc, pane, "ed-dr-sect");
		if let Some(rule) = self.selected() {
			let head = div(doc, sec, "ed-dr-h");
			let p = span(doc, head, "code big");
			doc.set_text(p, self.written(rule));
			let l = span(doc, head, "meta");
			doc.set_text(l, &tr!("data_rules.line", line = rule.line));
			let facts = self
				.facts()
				.and_then(|f| f.rules.get(self.sel.unwrap_or_default()));
			// Tracked files an ignore rule can't reach until untracked.
			if let Some(f) = facts.filter(|f| !f.tracked.is_empty() && !rule.negated) {
				let n = div(doc, sec, "ed-dr-note warn");
				doc.set_text(n, &tr!("data_rules.tracked_note", count = f.tracked.len()));
				let list = div(doc, sec, "ed-dr-top");
				for path in f.tracked.iter().take(8) {
					let r = div(doc, list, "ed-dr-m");
					IconHandle::mount(Icon::File, doc, r);
					let p = span(doc, r, "nm code");
					doc.set_text(p, path);
					doc.set_attr(p, "title", path.clone());
				}
			}
			match facts {
				Some(f) if f.files > 0 || f.folders > 0 => {
					let s = div(doc, sec, "ed-dr-sum");
					doc.set_text(s, &count_text(f.folders, f.files, f.bytes, f.partial, false, true));
					let max = f.top.iter().map(|t| t.1).max().unwrap_or(0);
					let list = div(doc, sec, "ed-dr-top");
					for (path, bytes, folder) in &f.top {
						let r = div(doc, list, "ed-dr-m");
						IconHandle::mount(if *folder { Icon::Folder } else { Icon::File }, doc, r);
						let n = span(doc, r, "nm");
						doc.set_text(n, path);
						doc.set_attr(n, "title", path.clone());
						let bar = span(doc, r, "bar");
						let fill = span(doc, bar, "fill");
						doc.style(fill).var("--f", model::bar(*bytes, max));
						let sz = span(doc, r, "sz");
						doc.set_text(sz, &human_size(*bytes));
					}
					let more = f.files + f.folders;
					if more > f.top.len() as u64 && !f.top.is_empty() {
						let m = div(doc, list, "ed-dr-more");
						doc.set_text(m, &tr!("data_rules.more", count = more - f.top.len() as u64));
					}
				},
				Some(f) if f.tracked.is_empty() || rule.negated => {
					let s = div(doc, sec, "ed-dr-sum");
					doc.set_text(s, &tr!("data_rules.no_matches"));
				},
				None if self.facts.is_none() => {
					let s = div(doc, sec, "ed-dr-sum");
					doc.set_text(s, &tr!("data_rules.counting"));
				},
				Some(_) | None => {},
			}
		} else {
			let s = div(doc, sec, "ed-dr-sum");
			doc.set_text(s, &tr!("data_rules.no_selection"));
		}
		let Some(facts) = &self.facts else {
			return;
		};
		let sec = div(doc, pane, "ed-dr-sect");
		if facts.standalone {
			let h = div(doc, sec, "ed-dr-title");
			doc.set_text(h, &tr!("data_rules.standalone_title"));
			let s = div(doc, sec, "ed-dr-note");
			doc.set_text(s, &tr!("data_rules.standalone"));
			return;
		}
		if facts.sources.is_empty() {
			return;
		}
		let h = div(doc, sec, "ed-dr-title");
		doc.set_text(h, &tr!("data_rules.rules_here"));
		for (k, s) in facts.sources.iter().enumerate() {
			let r = div(doc, sec, "ed-dr-src");
			if !s.this {
				doc.set_attr(r, "data-act", "source");
				doc.set_attr(r, "data-n", k as f64);
				doc.set_attr(r, "title", s.path.clone());
			}
			let l = span(doc, r, "code");
			doc.set_text(l, &s.label);
			let m = span(doc, r, "meta");
			let count = tr!("data_rules.rule_count", count = s.rules);
			let meta = if s.this {
				format!("{} · {count}", tr!("data_rules.this_file"))
			} else if s.global {
				format!("{} · {count}", tr!("data_rules.global"))
			} else {
				count
			};
			doc.set_text(m, &meta);
		}
		let n = div(doc, sec, "ed-dr-note");
		doc.set_text(n, &tr!("data_rules.strongest"));
	}

	/// Attributes files: the checked path's attributes, its LFS state, the
	/// selected rule's attributes.
	fn pane_attrs(&self, doc: &mut Document, pane: NodeId) {
		let sec = div(doc, pane, "ed-dr-sect");
		let h = div(doc, sec, "ed-dr-title");
		doc.set_text(h, &tr!("data_rules.attrs_title"));
		let v = self
			.verdict_v
			.as_ref()
			.filter(|v| !v.path.is_empty() && v.path == doc.input_value(self.check_in));
		match v {
			Some(v) if v.attrs.is_empty() => {
				let n = div(doc, sec, "ed-dr-note");
				doc.set_text(n, &tr!("data_rules.attrs_none"));
			},
			Some(v) => {
				let grid = div(doc, sec, "ed-dr-attrs");
				for a in &v.attrs {
					let r = div(
						doc,
						grid,
						if a.no_effect {
							"ed-dr-at dim"
						} else {
							"ed-dr-at"
						},
					);
					let n = span(doc, r, "code an");
					doc.set_text(n, &a.name);
					let val = span(doc, r, "code av");
					doc.set_text(val, &state_text(&a.state));
					let w = span(doc, r, "meta");
					let line = match (&a.source, a.overrides) {
						(None, Some(over)) => tr!("data_rules.over", line = a.line, over = over),
						(None, None) => tr!("data_rules.line", line = a.line),
						(Some(src), _) => format!("{src}:{}", a.line),
					};
					doc.set_text(w, &line);
					if a.no_effect {
						let ne = div(doc, grid, "ed-dr-ne");
						let why = if a.name == "eol" {
							tr!("data_rules.no_effect_eol")
						} else {
							tr!("data_rules.no_effect")
						};
						doc.set_text(ne, &why);
					}
				}
			},
			None => {
				let n = div(doc, sec, "ed-dr-note");
				doc.set_text(n, &tr!("data_rules.attrs_hint"));
			},
		}
		// LFS state.
		let sec = div(doc, pane, "ed-dr-sect");
		if let Some(v) = v {
			let r = div(
				doc,
				sec,
				if v.pointer {
					"ed-dr-ok"
				} else {
					"ed-dr-ok off"
				},
			);
			IconHandle::mount(if v.pointer { Icon::Check } else { Icon::X }, doc, r);
			let t = span(doc, r, "");
			doc.set_text(
				t,
				&if v.pointer {
					tr!("data_rules.pointer")
				} else {
					tr!("data_rules.not_pointer")
				},
			);
		}
		if let Some(facts) = &self.facts {
			let r = div(
				doc,
				sec,
				if facts.lfs {
					"ed-dr-ok"
				} else {
					"ed-dr-ok off"
				},
			);
			IconHandle::mount(if facts.lfs { Icon::Check } else { Icon::X }, doc, r);
			let t = span(doc, r, "");
			if facts.lfs {
				let (files, bytes) = self
					.rules
					.as_ref()
					.zip(self.facts())
					.map_or((0, 0), |(r, f)| {
						model::lfs_totals(r, &f.rules, &stencil_data::rules::is_lfs)
					});
				doc.set_text(
					t,
					&tr!(
						"data_rules.lfs_installed",
						files = tr!("data_rules.files", count = files),
						size = human_size(bytes)
					),
				);
			} else {
				doc.set_text(t, &tr!("data_rules.lfs_missing"));
			}
		}
		// The selected rule.
		let Some(rule) = self.selected() else {
			return;
		};
		let i = self.sel.unwrap_or_default();
		let sec = div(doc, pane, "ed-dr-sect");
		let head = div(doc, sec, "ed-dr-h");
		let l = span(doc, head, "ed-dr-title");
		doc.set_text(l, &tr!("data_rules.rule_line", line = rule.line));
		let p = span(doc, head, "code meta");
		doc.set_text(p, self.written(rule));
		let lfs = stencil_data::rules::is_lfs(rule);
		let sw = div(doc, sec, "ed-dr-switch");
		let label = span(doc, sw, "l");
		doc.set_text(label, &tr!("data_rules.store_lfs"));
		let toggle = span(doc, sw, if lfs { "sw on" } else { "sw" });
		doc.set_attr(toggle, "role", "switch");
		doc.set_attr(toggle, "aria-checked", if lfs { "true" } else { "false" });
		doc.set_attr(toggle, "data-act", "lfs");
		span(doc, toggle, "knob");
		let files = self
			.facts()
			.and_then(|f| f.rules.get(i))
			.map_or(0, |f| f.files);
		let pattern = self.written(rule).to_owned();
		let what = div(doc, sec, "ed-dr-note");
		doc.set_text(
			what,
			&if lfs {
				tr!("data_rules.lfs_off", pattern = pattern.as_str(), count = files)
			} else {
				tr!("data_rules.lfs_on", pattern = pattern.as_str(), count = files)
			},
		);
		let chips = div(doc, sec, "ed-dr-chips");
		let lint = self.lints.iter().find(|l| l.rule == i);
		self.chips(doc, chips, i, rule, lint, true);
		if !self.read_only {
			let add = span(doc, chips, "chip add");
			doc.set_attr(add, "data-act", "attr-add");
			doc.set_attr(add, "title", tr!("data_rules.add_attr"));
			IconHandle::mount(Icon::Plus, doc, add);
		}
		if lfs {
			let a = div(doc, sec, "ed-dr-link");
			doc.set_attr(a, "data-act", "quad");
			doc.set_attr(a, "role", "button");
			doc.set_text(
				a,
				&if self.show_quad {
					tr!("data_rules.hide_four")
				} else {
					tr!("data_rules.show_four")
				},
			);
		}
	}

	/// Moves the selection to rule `i`.
	fn select(&mut self, doc: &mut Document, i: Option<usize>, reveal: bool) {
		let n = self.rules.as_ref().map_or(0, |r| r.rules.len());
		let i = i.filter(|&i| i < n);
		if self.sel != i {
			for &(k, el) in &self.row_els {
				doc.toggle_class(el, "on", Some(k) == i);
				doc.set_attr(el, "aria-selected", if Some(k) == i { "true" } else { "false" });
			}
			self.sel = i;
			self.show_quad = false;
			self.set_status(doc, None);
			self.render_pane(doc);
		}
		if reveal
			&& let Some(i) = i
			&& let Some(&(_, el)) = self.row_els.iter().find(|(k, _)| *k == i)
		{
			doc.scroll_into_view(el, ScrollBlock::Nearest);
		}
	}
}

/// What a count of matches reads as: `1 folder · 38.2 GB`, `214 files ·
/// 3.1 MB`, `all 18,204 files`, `≥ …` when partial (`full`: the files
/// inside matched folders too).
fn count_text(
	folders: u64,
	files: u64,
	bytes: u64,
	partial: bool,
	all: bool,
	full: bool,
) -> String {
	let mut parts = Vec::with_capacity(3);
	if all {
		parts.push(tr!("data_rules.all_files", count = files));
	} else {
		if folders > 0 {
			parts.push(tr!("data_rules.folders", count = folders));
		}
		// A row names the folders a rule matches; the pane adds the files
		// inside them.
		if files > 0 && (full || folders == 0) {
			parts.push(tr!("data_rules.files", count = files));
		}
		if bytes > 0 {
			parts.push(human_size(bytes));
		}
	}
	let text = parts.join(" · ");
	if partial {
		tr!("data_rules.at_least", value = text)
	} else {
		text
	}
}

/// An attribute state's value: `set`, `unset`, `unspecified`, the value.
fn state_text(state: &State) -> String {
	match state {
		State::Set => tr!("data_rules.state_set").into_owned(),
		State::Unset => tr!("data_rules.state_unset").into_owned(),
		State::Unspecified => tr!("data_rules.state_unspecified").into_owned(),
		State::Value(v) => v.clone(),
	}
}

/// Appends a `<div>` with `class` to `parent`.
fn div(doc: &mut Document, parent: NodeId, class: &str) -> NodeId {
	let d = doc.create(Tag::Div);
	for c in class.split(' ').filter(|c| !c.is_empty()) {
		doc.add_class(d, c);
	}
	doc.append(parent, d);
	d
}

/// Appends a `<span>` with `class` to `parent`.
fn span(doc: &mut Document, parent: NodeId, class: &str) -> NodeId {
	let s = doc.create(Tag::Span);
	for c in class.split(' ').filter(|c| !c.is_empty()) {
		doc.add_class(s, c);
	}
	doc.append(parent, s);
	s
}
