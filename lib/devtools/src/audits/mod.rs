//! Audits (Chrome's Lighthouse): on Run, checks the inspected document in
//! three categories and scores each 0–100.
//!
//! - **Accessibility**: controls without an accessible name and icon-only
//!   buttons, tabs and links without a `title` ([`stencil_ui::a11y::audit`]);
//!   text whose contrast with its effective background (the ancestors'
//!   background colors composited) is below 4.5:1, or 3:1 for large text (24px,
//!   or 18.66px bold).
//! - **Performance**: DOM size, depth and widest parent, elements with many
//!   handlers, detached subtrees kept alive.
//! - **Best practices**: inline styles, `!important` in author sheets, and
//!   author rules whose selectors match nothing (CSS coverage).
//!
//! A category's score is the mean of its audits' scores; an audit scores
//! the share of the elements it applies to that pass (pass/fail for
//! document-wide limits). Results publish on Run only: they are a snapshot.

pub mod view;

use stencil_i18n::tr;
use stencil_ui::{
	Document, NodeId, NodeKind,
	a11y::audit::{self as a11y_audit, Problem},
	color::Rgba,
	css::{self, Keyword, Property},
};

use crate::{agent::Cx, node, overlay::Overlay};

/// Elements past which the DOM is large.
pub const MAX_NODES: usize = 1500;
/// Depth past which the DOM is deep.
pub const MAX_DEPTH: usize = 32;
/// Children past which a parent is wide.
pub const MAX_CHILDREN: usize = 60;
/// Handlers on one element past which it has many.
pub const MAX_LISTENERS: usize = 12;
/// Elements an issue lists before it counts the rest.
const LINKS: usize = 50;

/// Where an issue points.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Target {
	/// An element: its label (`button.tb-btn`) and a detail (`2.1:1`).
	Node {
		/// The element.
		node:   NodeId,
		/// `tag#id.class`.
		label:  String,
		/// What about it (`contrast 2.1:1`); may be empty.
		detail: String,
	},
	/// A place in a stylesheet: `sheet:line` and the rule's text.
	Source {
		/// The sheet's name.
		sheet:  String,
		/// 1-based line.
		line:   u32,
		/// 1-based column.
		column: u32,
		/// The selector or declaration.
		label:  String,
	},
	/// Something without a place (`3 detached subtrees, 41 nodes`).
	Note(String),
}

/// One failed audit.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Issue {
	/// What is wrong (`Buttons do not have an accessible name`).
	pub title:   String,
	/// How to fix it.
	pub hint:    String,
	/// The audit's score, 0–1.
	pub score:   f64,
	/// How many places fail (may exceed `targets`).
	pub count:   usize,
	/// The first [`LINKS`] places.
	pub targets: Vec<Target>,
}

/// One category's result.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Category {
	/// `Accessibility`, `Performance`, `Best practices`.
	pub name:   std::borrow::Cow<'static, str>,
	/// 0–100.
	pub score:  u8,
	/// Audits run.
	pub audits: usize,
	/// The failed ones.
	pub issues: Vec<Issue>,
}

/// What the Audits panel shows.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Model {
	/// Bumped on every republish.
	pub version:    u64,
	/// The last run's categories (empty before the first run).
	pub categories: Vec<Category>,
	/// Runs so far.
	pub runs:       u32,
	/// Elements checked in the last run.
	pub elements:   usize,
}

/// What the Audits panel asks of the agent.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub enum Request {
	/// Audits the document now.
	Run,
}

/// The agent's Audits state for one inspected document (results live in
/// the model).
#[derive(Debug, Default)]
pub struct State {}

/// Applies `request`.
pub(crate) fn serve(_state: &mut State, cx: &mut Cx<'_>, model: &mut Model, request: Request) {
	match request {
		Request::Run => {
			let listeners = listeners(cx);
			let overlay = &cx.core.overlay;
			let doc = cx.target.document();
			let (categories, elements) = run(doc, overlay, &listeners);
			model.categories = categories;
			model.elements = elements;
			model.runs += 1;
			cx.bump(&mut model.version);
		},
	}
}

/// Results publish on Run only.
pub(crate) const fn publish(_state: &mut State, _cx: &mut Cx<'_>, _model: &mut Model) {}

/// Handler counts of the attached elements outside the overlay with any.
fn listeners(cx: &mut Cx<'_>) -> Vec<(NodeId, usize)> {
	let doc = cx.target.document();
	let nodes = elements(doc, &cx.core.overlay);
	let mut out = Vec::new();
	for node in nodes {
		let n = cx.target.listeners(node).len();
		if n > 0 {
			out.push((node, n));
		}
	}
	out
}

/// The attached elements outside the overlay, in document order.
fn elements(doc: &Document, overlay: &Overlay) -> Vec<NodeId> {
	let skip = overlay.root();
	let mut out = Vec::new();
	let mut stack = vec![doc.root()];
	while let Some(node) = stack.pop() {
		if Some(node) == skip {
			continue;
		}
		let n = doc.node(node);
		if n.tag().is_none() || n.pseudo.is_some() {
			continue;
		}
		out.push(node);
		stack.extend(n.children.iter().rev().copied());
	}
	out
}

/// Every audit over `doc`; returns the categories and how many elements
/// were checked.
fn run(
	doc: &mut Document,
	overlay: &Overlay,
	listeners: &[(NodeId, usize)],
) -> (Vec<Category>, usize) {
	let found = a11y_audit::audit(doc);
	let doc = &*doc;
	let els = elements(doc, overlay);
	let mut acc = Audits::default();
	let controls = doc_controls(doc, &els);
	let tooltip_hint = std::borrow::Cow::Owned(tr!(
		"audits.tooltip_hint",
		shortcut = stencil_kit::primary_chord("K")
	));
	for (problem, title, hint) in [
		(Problem::Unnamed, &tr!("audits.accessible_name"), &tr!("audits.accessible_name_hint")),
		(Problem::Untitled, &tr!("audits.tooltip"), &tooltip_hint),
	] {
		let failing: Vec<Target> = found
			.iter()
			.filter(|f| f.problem == problem && !overlay.contains(doc, f.node))
			.map(|f| element(doc, f.node, format!("{:?}", f.role)))
			.collect();
		acc.ratio(title, hint, controls.max(failing.len()), failing);
	}
	let (texts, low) = contrast(doc, &els);
	acc.ratio(&tr!("audits.contrast"), &tr!("audits.contrast_hint"), texts, low);

	let mut perf = Audits::default();
	perf.limit(
		&tr!("audits.dom_large"),
		&tr!("audits.dom_large_hint", count = els.len(), limit = MAX_NODES),
		els.len() > MAX_NODES,
		vec![Target::Note(tr!("audits.elements_count", count = els.len()))],
	);
	let (depth, deepest) = deepest(doc, &els);
	perf.limit(
		&tr!("audits.dom_deep"),
		&tr!("audits.dom_deep_hint", depth = depth, limit = MAX_DEPTH),
		depth > MAX_DEPTH,
		deepest.map_or_default(|n| vec![element(doc, n, tr!("audits.depth", depth = depth))]),
	);
	let wide: Vec<Target> = els
		.iter()
		.filter(|n| doc.children(**n).len() > MAX_CHILDREN)
		.map(|n| element(doc, *n, tr!("audits.children", count = doc.children(*n).len())))
		.collect();
	let parents = els.iter().filter(|n| !doc.children(**n).is_empty()).count();
	perf.ratio(
		&tr!("audits.many_children"),
		&tr!("audits.many_children_hint", limit = MAX_CHILDREN),
		parents,
		wide,
	);
	let busy: Vec<Target> = listeners
		.iter()
		.filter(|(_, n)| *n > MAX_LISTENERS)
		.map(|(node, n)| element(doc, *node, tr!("audits.handlers", count = *n)))
		.collect();
	perf.ratio(
		&tr!("audits.many_handlers"),
		&tr!("audits.many_handlers_hint", limit = MAX_LISTENERS),
		listeners.len(),
		busy,
	);
	let (subtrees, nodes) = detached(doc);
	perf.limit(&tr!("audits.detached"), &tr!("audits.detached_hint"), subtrees > 0, vec![
		Target::Note(tr!("audits.detached_counts", subtrees = subtrees, nodes = nodes)),
	]);

	let mut best = Audits::default();
	let inline: Vec<Target> = els
		.iter()
		.filter(|n| doc.node(**n).inline.as_ref().is_some_and(|s| !s.is_empty()))
		.map(|n| element(doc, *n, String::new()))
		.collect();
	best.ratio(&tr!("audits.inline_styles"), &tr!("audits.inline_styles_hint"), els.len(), inline);
	let sheets = author_sheets(doc);
	let mut decls = 0;
	let mut important = Vec::new();
	let mut rules = 0;
	let mut unused = Vec::new();
	let mut seen = std::collections::HashSet::new();
	for (name, sheet) in &sheets {
		for rule in &sheet.rules {
			for d in &rule.declarations {
				decls += 1;
				if d.important {
					important.push(Target::Source {
						sheet:  name.clone(),
						line:   rule.line,
						column: rule.column,
						label:  format!("{} !important", property_name(d)),
					});
				}
			}
			for sel in &rule.selectors {
				let text = sel.to_string();
				// Flattened nesting repeats a parent's selectors per block.
				if !seen.insert((name.as_str(), text.clone())) {
					continue;
				}
				rules += 1;
				if !matches_any(doc, &text, &els) {
					unused.push(Target::Source {
						sheet:  name.clone(),
						line:   rule.line,
						column: rule.column,
						label:  text,
					});
				}
			}
		}
	}
	best.ratio(&tr!("audits.important"), &tr!("audits.important_hint"), decls, important);
	best.ratio(&tr!("audits.unused_css"), &tr!("audits.unused_css_hint"), rules, unused);
	let categories = vec![
		acc.category(tr!("audits.accessibility")),
		perf.category(tr!("audits.performance")),
		best.category(tr!("audits.best_practices")),
	];
	(categories, els.len())
}

/// Audits of one category as they run.
#[derive(Default)]
struct Audits {
	/// Each audit's score, 0–1.
	audits: Vec<f64>,
	/// The failed ones.
	issues: Vec<Issue>,
}

impl Audits {
	/// An audit applying to `applicable` places of which `failing` fail.
	fn ratio(&mut self, title: &str, hint: &str, applicable: usize, failing: Vec<Target>) {
		let count = failing.len();
		let score = if applicable == 0 {
			1.0
		} else {
			1.0 - ratio(count, applicable).min(1.0)
		};
		self.push(title, hint, score, count, failing);
	}

	/// A pass/fail audit.
	fn limit(&mut self, title: &str, hint: &str, fails: bool, targets: Vec<Target>) {
		let count = usize::from(fails);
		self.push(title, hint, if fails { 0.0 } else { 1.0 }, count, targets);
	}

	/// Records an audit; a failing one becomes an issue.
	fn push(&mut self, title: &str, hint: &str, score: f64, count: usize, mut targets: Vec<Target>) {
		self.audits.push(score);
		if count == 0 {
			return;
		}
		targets.truncate(LINKS);
		self.issues.push(Issue {
			title: title.to_owned(),
			hint: hint.to_owned(),
			score,
			count,
			targets,
		});
	}

	/// The category: mean score, issues worst first.
	fn category(mut self, name: std::borrow::Cow<'static, str>) -> Category {
		let mean = self.audits.iter().sum::<f64>() / ratio(self.audits.len().max(1), 1);
		self.issues.sort_by(|a, b| a.score.total_cmp(&b.score));
		Category { name, score: percent(mean), audits: self.audits.len(), issues: self.issues }
	}
}

/// `a / b` as a float.
fn ratio(a: usize, b: usize) -> f64 {
	let f = |n: usize| u32::try_from(n).map_or(f64::MAX, f64::from);
	f(a) / f(b)
}

/// A 0–1 score as a whole percentage.
fn percent(score: f64) -> u8 {
	let p = (score.clamp(0.0, 1.0) * 100.0).round();
	(0..=100u8).rev().find(|v| f64::from(*v) <= p).unwrap_or(0)
}

/// An element target with `detail`.
fn element(doc: &Document, node: NodeId, detail: String) -> Target {
	Target::Node { node, label: node::describe(doc, node), detail }
}

/// Interactive elements among `els` (the share the name audits apply to).
fn doc_controls(doc: &Document, els: &[NodeId]) -> usize {
	els.iter()
		.filter(|n| {
			let tag = doc.node(**n).tag().map(|t| t.name());
			matches!(tag, Some("button" | "a" | "input" | "textarea" | "select"))
				|| doc.attr(**n, "role").is_some()
		})
		.count()
}

/// The deepest element's depth below `<html>` and the element.
fn deepest(doc: &Document, els: &[NodeId]) -> (usize, Option<NodeId>) {
	els.iter()
		.map(|n| (doc.ancestors(*n).count(), Some(*n)))
		.max_by_key(|(d, _)| *d)
		.unwrap_or((0, None))
}

/// Live subtrees outside the document (roots, total nodes).
fn detached(doc: &Document) -> (usize, usize) {
	let root = doc.root();
	let mut subtrees = 0;
	let mut nodes = 0;
	for (id, n) in doc.nodes.iter() {
		if id == root || n.pseudo.is_some() || doc.is_attached(id) {
			continue;
		}
		nodes += 1;
		if n.parent.is_none() {
			subtrees += 1;
		}
	}
	(subtrees, nodes)
}

/// The contrast ratio of two opaque colors (WCAG 2).
pub fn contrast_ratio(a: Rgba, b: Rgba) -> f32 {
	let lum = |c: Rgba| {
		let lin = |v: f32| {
			if v <= 0.040_45 {
				v / 12.92
			} else {
				((v + 0.055) / 1.055).powf(2.4)
			}
		};
		0.0722f32.mul_add(lin(c.0[2]), 0.2126f32.mul_add(lin(c.0[0]), 0.7152 * lin(c.0[1])))
	};
	let (x, y) = (lum(a), lum(b));
	let (hi, lo) = if x > y { (x, y) } else { (y, x) };
	(hi + 0.05) / (lo + 0.05)
}

/// `top` over `under` (straight alpha), opaque when `under` is.
fn over(top: Rgba, under: Rgba) -> Rgba {
	let a = top.0[3];
	let mix = |i: usize| top.0[i].mul_add(a, under.0[i] * (1.0 - a));
	Rgba([mix(0), mix(1), mix(2), a + under.0[3] * (1.0 - a)])
}

/// The background `node` paints over.
///
/// Its own and its ancestors' background colors composited over white (the
/// canvas), up to the first opaque one. `None` when an image or gradient
/// shows through (the color under the text is unknown; Lighthouse reports
/// such text incomplete).
pub fn effective_background(doc: &Document, node: NodeId) -> Option<Rgba> {
	let mut chain = Vec::new();
	for n in doc.inclusive_ancestors(node) {
		let style = &doc.node(n).style().computed;
		let c = style.color(Property::BackgroundColor);
		let image = matches!(
			style.get(Property::BackgroundImage),
			css::Value::Images(l) if l.iter().any(|i| *i != css::Image::None)
		);
		if image {
			return None;
		}
		chain.push(c);
		if c.0[3] >= 1.0 {
			break;
		}
	}
	let white = Rgba([1.0, 1.0, 1.0, 1.0]);
	Some(
		chain
			.into_iter()
			.rev()
			.fold(white, |bg, c| if c.0[3] > 0.0 { over(c, bg) } else { bg }),
	)
}

/// Elements holding visible text (`els` checked), and those whose text
/// fails the contrast threshold, with their ratio.
fn contrast(doc: &Document, els: &[NodeId]) -> (usize, Vec<Target>) {
	let mut checked = 0;
	let mut low = Vec::new();
	for &el in els {
		let has_text = doc
			.children(el)
			.iter()
			.any(|c| matches!(&doc.node(*c).kind, NodeKind::Text(t) if !t.trim().is_empty()));
		if !has_text {
			continue;
		}
		let style = &doc.node(el).style().computed;
		if style.is(Property::Display, Keyword::None)
			|| style.is(Property::Visibility, Keyword::Hidden)
			|| doc.ancestors(el).any(|a| {
				doc.node(a)
					.style()
					.computed
					.is(Property::Display, Keyword::None)
			}) {
			continue;
		}
		let opacity: f32 = doc
			.inclusive_ancestors(el)
			.map(|a| {
				doc.node(a)
					.style()
					.computed
					.number(Property::Opacity)
					.unwrap_or(1.0)
			})
			.product();
		if opacity < 0.05 {
			continue;
		}
		let Some(bg) = effective_background(doc, el) else {
			continue;
		};
		checked += 1;
		let fg = over(style.color(Property::Color), bg);
		let ratio = contrast_ratio(fg, bg);
		let size = style.font_size();
		let bold = style.number(Property::FontWeight).unwrap_or(400.0) >= 700.0;
		let large = size >= 24.0 || (bold && size >= 18.66);
		let need = if large { 3.0 } else { 4.5 };
		if ratio < need {
			low.push(element(
				doc,
				el,
				tr!("audits.contrast_ratio", ratio = format!("{ratio:.2}"), minimum = need.to_string()),
			));
		}
	}
	(checked, low)
}

/// Parsed author (non user-agent) sheets with their names.
fn author_sheets(doc: &Document) -> Vec<(String, css::Stylesheet)> {
	doc.sheets()
		.into_iter()
		.filter(|s| !s.user_agent)
		.map(|s| (s.name.to_owned(), css::parse_stylesheet(s.source, s.name).0))
		.collect()
}

/// A declaration's property as CSS spells it.
fn property_name(d: &css::Declaration) -> &str {
	match &d.value {
		css::DeclValue::Custom { name, .. } => name,
		_ => d.property.name(),
	}
}

/// Whether selector `text` (states like `:hover` and pseudo-elements set
/// aside: they match while the user interacts) matches an element of `els`.
fn matches_any(doc: &Document, text: &str, els: &[NodeId]) -> bool {
	let mut s = text.to_owned();
	for state in [
		"::before",
		"::after",
		"::placeholder",
		"::selection",
		"::marker",
		":focus-visible",
		":focus-within",
		":focus",
		":hover",
		":active",
		":checked",
	] {
		s = s.replace(state, "");
	}
	let s = s.trim();
	if s.is_empty() || s.ends_with(['>', '+', '~']) {
		return true;
	}
	match doc.query_all(s) {
		Ok(found) => found.iter().any(|n| els.contains(n)),
		Err(_) => true,
	}
}

#[cfg(test)]
mod tests {
	use stencil_ui::{Tag, color::Rgba};
	use stencil_window::Driver as _;

	use super::{Category, Request, Target, contrast_ratio};
	use crate::{Request as Top, testing::Pair};

	fn run(p: &mut Pair) -> Vec<Category> {
		p.send(Top::Audits(Request::Run));
		p.settle();
		p.front.model().audits.categories.clone()
	}

	fn issue<'a>(cats: &'a [Category], title: &str) -> Option<&'a super::Issue> {
		cats
			.iter()
			.flat_map(|c| &c.issues)
			.find(|i| i.title.starts_with(title))
	}

	fn targets(cats: &[Category], title: &str) -> Vec<String> {
		issue(cats, title).map_or_default(|i| {
			i.targets
				.iter()
				.map(|t| match t {
					Target::Node { label, .. } | Target::Source { label, .. } => label.clone(),
					Target::Note(n) => n.clone(),
				})
				.collect()
		})
	}

	#[test]
	fn contrast_flags_faint_text_over_the_composited_background_and_passes_good_text() {
		assert!(
			(contrast_ratio(Rgba([0.0, 0.0, 0.0, 1.0]), Rgba([1.0, 1.0, 1.0, 1.0])) - 21.0).abs()
				< 0.01
		);
		let mut p = Pair::default();
		let doc = p.target.document();
		doc.add_sheet(
			"app.css",
			".card { background: #222 } .faint { color: #555 } .good { color: #eee } .big { color: \
			 #888; font-size: 28px } .over { color: #666 }",
		);
		let body = doc.body();
		let card = doc.create(Tag::Div);
		doc.add_class(card, "card");
		doc.append(body, card);
		for class in ["faint", "good", "big"] {
			let p = doc.create(Tag::P);
			doc.add_class(p, class);
			doc.append_text(p, "Hello");
			doc.append(card, p);
		}
		let plain = doc.create(Tag::P);
		doc.add_class(plain, "over");
		doc.append_text(plain, "On white");
		doc.append(body, plain);
		let cats = run(&mut p);
		let low = targets(&cats, "Text does not have enough contrast");
		assert_eq!(low, ["p.faint"], "#555 on #222 fails; #eee passes; #888 at 28px passes 3:1");
		let acc = &cats[0];
		assert!(acc.score < 100);
		assert!(
			issue(&cats, "Text does not have enough contrast")
				.unwrap()
				.targets
				.iter()
				.all(|t| matches!(t, Target::Node { detail, .. } if detail.contains(":1")))
		);
	}

	#[test]
	fn unused_rules_and_important_are_reported_with_their_source() {
		let mut p = Pair::default();
		let doc = p.target.document();
		doc.add_sheet(
			"app.css",
			".used { color: red }\n.ghost, .used:hover { color: blue }\n.used > .missing { color: \
			 green !important }\n",
		);
		let body = doc.body();
		let el = doc.create(Tag::Div);
		doc.add_class(el, "used");
		doc.append_text(el, "x");
		doc.append(body, el);
		let cats = run(&mut p);
		let unused = targets(&cats, "Rules match no element");
		assert_eq!(unused, [".ghost", ".used > .missing"], ":hover rules count as used");
		let important = issue(&cats, "Author styles use !important").expect("reported");
		assert!(matches!(
			&important.targets[0],
			Target::Source { sheet, line: 3, label, .. } if sheet == "app.css" && label == "color !important"
		));
	}

	#[test]
	fn moved_audit_finds_unnamed_controls_and_dom_limits_score_performance() {
		let mut p = Pair::default();
		let doc = p.target.document();
		let body = doc.body();
		let bare = doc.create(Tag::Button);
		doc.append(body, bare);
		let mut at = body;
		for _ in 0..40 {
			let d = doc.create(Tag::Div);
			doc.append(at, d);
			at = d;
		}
		let cats = run(&mut p);
		assert!(issue(&cats, "Controls do not have an accessible name").is_some());
		assert!(issue(&cats, "Icon-only controls have no tooltip").is_some());
		assert!(issue(&cats, "The DOM is deep").is_some());
		assert!(issue(&cats, "The DOM is large").is_none());
		let perf = cats.iter().find(|c| c.name == "Performance").unwrap();
		assert!(perf.score < 100 && perf.score > 0);
	}
}
