//! A configurable pointer-driven slider with one or two non-crossing thumbs.

use std::rc::Rc;

use stencil_ui::{
	Document, Event, NodeId, PointerButton, Tag,
	css::{Length, Property as P},
};

type Formatter = Rc<dyn Fn(f64) -> String>;

const VALUE_CHARS: usize = 7;

/// How the value reads (`format`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RangeFormat {
	/// The number with the step's decimals, then `unit`.
	#[default]
	Number,
	/// A fraction as a percentage (`0.72` → `72%`).
	Percent,
	/// Milliseconds as `200 ms`, `1.2 s`, `1 min 30 s`.
	Duration,
}

/// What the props ask for, besides the value.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RangeSpec {
	/// Lowest value.
	pub min:      f64,
	/// Highest value (≥ `min`).
	pub max:      f64,
	/// Distance between values (> 0).
	pub step:     f64,
	/// Decimals a value carries (the step's and `min`'s).
	pub decimals: usize,
	/// How the value reads.
	pub format:   RangeFormat,
	/// Unit after a [`RangeFormat::Number`] value.
	pub unit:     String,
	/// Two thumbs.
	pub range:    bool,
	/// The `accent` look.
	pub accent:   bool,
	/// Draws but does not move.
	pub disabled: bool,
	/// Tick positions as fractions of the track.
	pub ticks:    Vec<f64>,
}

impl RangeSpec {
	/// `v` clamped into the track and stepped from `min`, without float
	/// noise in the step's decimals.
	pub fn snap(&self, v: f64) -> f64 {
		let v = v.clamp(self.min, self.max);
		let n = ((v - self.min) / self.step).round();
		let stepped = (self.min + n * self.step).min(self.max);
		round_to(stepped, self.decimals)
	}

	/// The fraction of the track value `v` sits at.
	fn fraction(&self, v: f64) -> f64 {
		let span = self.max - self.min;
		if span <= 0.0 {
			0.0
		} else {
			((v - self.min) / span).clamp(0.0, 1.0)
		}
	}

	/// `v` as the slider writes it beside its track, by `format` and
	/// `unit`.
	#[must_use]
	pub fn step_text(&self, v: f64) -> String {
		self.text(v, None)
	}

	/// `v` as text.
	fn text(&self, v: f64, formatter: Option<&Formatter>) -> String {
		if let Some(formatter) = formatter {
			return formatter(v);
		}
		match self.format {
			RangeFormat::Number => {
				let prec = self.decimals;
				let n = format!("{v:.prec$}");
				let n = if n.starts_with('-') && n.trim_start_matches(['-', '0', '.']).is_empty() {
					n[1..].to_owned()
				} else {
					n
				};
				match self.unit.as_str() {
					"" => n,
					u if attaches(u) => format!("{n}{u}"),
					u => format!("{n} {u}"),
				}
			},
			RangeFormat::Percent => {
				let (p, prec) = (v * 100.0, self.decimals.saturating_sub(2));
				format!("{p:.prec$}%")
			},
			RangeFormat::Duration => duration(v),
		}
	}

	/// The value text for `vals` (one value, or `lo – hi`).
	fn value_text(&self, vals: [f64; 2], formatter: Option<&Formatter>) -> String {
		if self.range {
			stencil_i18n::tr!(
				"slider.range",
				min = self.text(vals[0], formatter),
				max = self.text(vals[1], formatter)
			)
		} else {
			self.text(vals[0], formatter)
		}
	}

	/// The widest value text, in characters, so the value column keeps its
	/// width while dragging.
	fn widest(&self, formatter: Option<&Formatter>) -> usize {
		let one = [self.min, self.max, self.snap(f64::midpoint(self.min, self.max))]
			.iter()
			.map(|v| self.text(*v, formatter).chars().count())
			.max()
			.unwrap_or(0);
		if self.range { one * 2 + 3 } else { one }
	}
}

/// Formats numeric ARIA values without a trailing decimal for integers.
fn number(v: f64) -> String {
	if v.fract() == 0.0 && v.abs() < 9e15 {
		(v as i64).to_string()
	} else {
		v.to_string()
	}
}

/// The step a slider without one moves by: a hundredth of the span's order of
/// magnitude (`0.01` over 0–1, `1` over 0–100, `10` over 0–2000).
pub fn slider_default_step(span: f64) -> f64 {
	if span <= 0.0 {
		return 1.0;
	}
	// A division for negative powers, so `0.01` is the double nearest it
	// (and reads back with two decimals).
	let e = span.log10().floor() as i32 - 2;
	if e >= 0 {
		10f64.powi(e)
	} else {
		1.0 / 10f64.powi(-e)
	}
}

/// The decimals `x` is written with.
pub fn slider_decimals(x: f64) -> usize {
	let s = format!("{}", x.abs());
	s.split_once('.').map_or(0, |(_, f)| f.len())
}

/// `v` rounded to `d` decimals.
fn round_to(v: f64, d: usize) -> f64 {
	let k = 10f64.powi(d as i32);
	let r = (v * k).round() / k;
	if r == 0.0 { 0.0 } else { r }
}

/// Whether unit `u` sits against the number (`72%`, `90°`, `2×`) instead of
/// after a space (`13 px`).
fn attaches(u: &str) -> bool {
	matches!(u, "%" | "‰" | "°" | "×" | "x" | "′" | "″" | "'" | "\"")
}

/// Milliseconds as `200 ms`, `1.2 s` or `1 min 30 s`.
fn duration(ms: f64) -> String {
	let trim = |x: f64| {
		let s = format!("{x:.2}");
		let s = s.trim_end_matches('0').trim_end_matches('.');
		if s == "-0" {
			"0".to_owned()
		} else {
			s.to_owned()
		}
	};
	let a = ms.abs();
	if a == 0.0 {
		"0".to_owned()
	} else if a < 1000.0 {
		stencil_i18n::tr!("slider.milliseconds", value = trim(ms))
	} else if a < 60_000.0 {
		stencil_i18n::tr!("slider.seconds", value = trim(ms / 1000.0))
	} else {
		let mins = (a / 60_000.0).floor();
		let secs = ((a - mins * 60_000.0) / 1000.0).round();
		let mins = mins.copysign(ms);
		if secs == 0.0 {
			stencil_i18n::tr!("slider.minutes", value = mins)
		} else {
			stencil_i18n::tr!("slider.minutes_seconds", minutes = mins, seconds = secs)
		}
	}
}

/// The elements a slider draws into.
#[derive(Clone, Copy)]
struct Dom {
	/// `span.sf-slider-label`, absent while there is no label.
	label:   Option<NodeId>,
	/// `div.sf-slider-track`: the pointer's.
	track:   NodeId,
	/// `div.sf-slider-rail`: what positions measure against.
	rail:    NodeId,
	/// `div.sf-slider-fill`.
	fill:    NodeId,
	/// `div.sf-slider-ticks`.
	ticks:   NodeId,
	/// The `lo` and `hi` thumbs.
	thumbs:  [NodeId; 2],
	/// Their bubbles.
	bubbles: [NodeId; 2],
	/// `div.sf-slider-ends`' two texts.
	ends:    [NodeId; 2],
	/// `span.sf-slider-value`.
	value:   NodeId,
}

/// A drag under way.
#[derive(Clone, Copy, Debug)]
struct Drag {
	/// The thumb held: 0 (`lo`, or the only one) or 1 (`hi`).
	thumb: usize,
	/// The value when the press came.
	from:  [f64; 2],
}

/// A slider's kind state.
#[derive(Default)]
pub struct RangeSlider {
	/// Prefix used for the part classes.
	prefix:    String,
	/// Optional custom value formatting hook.
	formatter: Option<Formatter>,
	/// Its elements, once built.
	dom:       Option<Dom>,
	/// The props drawn.
	spec:      RangeSpec,
	/// The `label` drawn.
	label:     String,
	/// The program's value last drawn.
	prop:      Option<[f64; 2]>,
	/// The value the user set, until the program's value changes.
	local:     Option<[f64; 2]>,
	/// The drag under way.
	drag:      Option<Drag>,
}

impl RangeSlider {
	/// The value shown.
	fn shown(&self) -> [f64; 2] {
		self.local.or(self.prop).unwrap_or([self.spec.min; 2])
	}
}

/// Appends a `<tag class=class>` to `parent`.
fn add(ui: &mut Document, parent: NodeId, tag: Tag, class: &str) -> NodeId {
	let el = ui.create(tag);
	ui.add_class(el, class);
	ui.append(parent, el);
	el
}

/// Builds the slider's elements in `el` (the label comes with the props).
fn build(ui: &mut Document, el: NodeId, prefix: &str) -> Dom {
	let track = add(ui, el, Tag::Div, &format!("{prefix}-track"));
	let rail = add(ui, track, Tag::Div, &format!("{prefix}-rail"));
	let fill = add(ui, rail, Tag::Div, &format!("{prefix}-fill"));
	let ticks = add(ui, rail, Tag::Div, &format!("{prefix}-ticks"));
	ui.set_attr(ticks, "aria-hidden", "true");
	let mut thumbs = [track; 2];
	let mut bubbles = [track; 2];
	for (i, end) in ["lo", "hi"].into_iter().enumerate() {
		let thumb = add(ui, rail, Tag::Span, &format!("{prefix}-thumb"));
		ui.add_class(thumb, end);
		ui.set_attr(thumb, "role", "slider");
		ui.set_attr(thumb, "aria-orientation", "horizontal");
		let bubble = add(ui, thumb, Tag::Span, &format!("{prefix}-bubble"));
		ui.set_attr(bubble, "aria-hidden", "true");
		thumbs[i] = thumb;
		bubbles[i] = bubble;
	}
	let row = add(ui, track, Tag::Div, &format!("{prefix}-ends"));
	ui.set_attr(row, "aria-hidden", "true");
	let ends = [add(ui, row, Tag::Span, "lo"), add(ui, row, Tag::Span, "hi")];
	let value = add(ui, el, Tag::Span, &format!("{prefix}-value"));
	// The thumbs speak the value (`aria-valuetext`).
	ui.set_attr(value, "aria-hidden", "true");
	Dom { label: None, track, rail, fill, ticks, thumbs, bubbles, ends, value }
}

/// Shows `label` before the track (none when empty); returns its element.
fn relabel(ui: &mut Document, el: NodeId, dom: Dom, label: &str, prefix: &str) -> Option<NodeId> {
	match (dom.label, label.is_empty()) {
		(Some(l), true) => {
			ui.remove(l);
			None
		},
		(Some(l), false) => {
			ui.set_text(l, label);
			Some(l)
		},
		(None, false) => {
			let l = ui.create(Tag::Span);
			ui.add_class(l, &format!("{prefix}-label"));
			ui.set_text(l, label);
			ui.insert_before(el, l, Some(dom.track));
			Some(l)
		},
		(None, true) => None,
	}
}

/// Draws what `spec` asks for besides the value: look, ticks, end values,
/// the value column's width and the thumbs' bounds.
fn restyle(
	ui: &mut Document,
	el: NodeId,
	dom: Dom,
	spec: &RangeSpec,
	prefix: &str,
	formatter: Option<&Formatter>,
) {
	ui.set_attr(el, "data-variant", if spec.accent { "accent" } else { "default" });
	ui.toggle_class(el, "range", spec.range);
	ui.toggle_class(el, "disabled", spec.disabled);
	ui.toggle_class(el, "ticked", !spec.ticks.is_empty());
	for child in ui.children(dom.ticks).to_vec() {
		ui.remove(child);
	}
	for t in &spec.ticks {
		let tick = add(ui, dom.ticks, Tag::I, &format!("{prefix}-tick"));
		ui.style(tick).set(P::Left, Length::Percent(pct(*t)));
	}
	ui.set_text(dom.ends[0], &spec.text(spec.min, formatter));
	ui.set_text(dom.ends[1], &spec.text(spec.max, formatter));
	// Mono digits are 0.6em wide (`ch` reads as 0.5em here); at least seven,
	// so a column of sliders with short values lines its tracks up.
	let width = spec.widest(formatter).max(VALUE_CHARS) as f32 * 0.6;
	ui.style(dom.value).set(P::MinWidth, Length::Em(width));
	for (i, thumb) in dom.thumbs.into_iter().enumerate() {
		ui.set_attr(thumb, "aria-valuemin", number(spec.min));
		ui.set_attr(thumb, "aria-valuemax", number(spec.max));
		ui.set_attr(thumb, "aria-disabled", if spec.disabled { "true" } else { "false" });
		if i == 1 {
			ui.set_attr(thumb, "aria-hidden", if spec.range { "false" } else { "true" });
		}
	}
}

/// Fraction `t` as a CSS percentage.
const fn pct(t: f64) -> f32 {
	(t * 100.0) as f32
}

/// Draws `sl`'s shown value: fill, thumbs, bubbles, value text and ARIA.
fn draw(ui: &mut Document, sl: &RangeSlider) {
	let Some(dom) = sl.dom else {
		return;
	};
	let spec = &sl.spec;
	let vals = sl.shown();
	let [a, b] = [spec.fraction(vals[0]), spec.fraction(vals[1])];
	let (from, to) = if spec.range { (a, b) } else { (0.0, a) };
	ui.style(dom.fill)
		.set(P::Left, Length::Percent(pct(from)))
		.set(P::Width, Length::Percent(pct(to - from)));
	let held = sl.drag.map(|d| d.thumb);
	let parts = dom
		.thumbs
		.into_iter()
		.zip(dom.bubbles)
		.zip(vals.into_iter().zip([a, b]));
	for (i, ((thumb, bubble), (v, t))) in parts.enumerate() {
		ui.style(thumb).set(P::Left, Length::Percent(pct(t)));
		let text = spec.text(v, sl.formatter.as_ref());
		ui.set_text(bubble, &text);
		ui.set_attr(thumb, "aria-valuenow", number(v));
		ui.set_attr(thumb, "aria-valuetext", text);
		ui.toggle_class(thumb, "held", held == Some(i));
	}
	ui.set_text(dom.value, &spec.value_text(vals, sl.formatter.as_ref()));
	ui.toggle_class(dom.value, "min", vals == [spec.min; 2]);
}

/// The value at window x `x` along slider `sl`'s rail.
fn at(ui: &Document, sl: &RangeSlider, x: f32) -> Option<f64> {
	let dom = sl.dom?;
	let r = ui.rect_now(dom.rail).raw();
	let t = f64::from(((x - r.x) / r.w.max(1.0)).clamp(0.0, 1.0));
	let spec = &sl.spec;
	Some(spec.snap(spec.min + t * (spec.max - spec.min)))
}

/// Moves thumb `thumb` of `vals` to `v`, never past the other one.
const fn moved(range: bool, vals: [f64; 2], thumb: usize, v: f64) -> [f64; 2] {
	match (range, thumb) {
		(false, _) => [v, v],
		(true, 0) => [v.min(vals[1]), vals[1]],
		(true, _) => [vals[0], v.max(vals[0])],
	}
}

/// Which thumb of a range at `vals` a press at value `v` takes: the nearer
/// one; on a tie (the thumbs together), the one that can move toward `v`.
fn nearest(spec: &RangeSpec, vals: [f64; 2], v: f64) -> usize {
	let (d0, d1) = ((v - vals[0]).abs(), (v - vals[1]).abs());
	if d0 < d1 {
		0
	} else {
		usize::from(d1 < d0 || v > vals[1] || vals[1] < spec.max)
	}
}

impl RangeSlider {
	/// Builds into a caller-owned root slot, using `prefix` for part classes.
	pub fn mount(ui: &mut Document, root: NodeId, prefix: &str) -> Self {
		Self { dom: Some(build(ui, root, prefix)), prefix: prefix.to_owned(), ..Self::default() }
	}

	/// Overrides value formatting for the text, bubbles and accessible values.
	/// Set this before the first `sync`.
	pub fn set_formatter(&mut self, formatter: impl Fn(f64) -> String + 'static) {
		self.formatter = Some(Rc::new(formatter));
	}

	/// The track node, for attaching input handlers.
	pub const fn track(&self) -> NodeId {
		self.dom.expect("mounted slider").track
	}

	/// Applies configuration and a controlled value, retaining local changes
	/// until the value changes.
	pub fn sync(
		&mut self,
		ui: &mut Document,
		root: NodeId,
		spec: RangeSpec,
		prop: [f64; 2],
		label: &str,
		reason: Option<&str>,
	) {
		let Some(mut dom) = self.dom else {
			return;
		};
		let first = self.prop.is_none();
		if self.prop != Some(prop) || self.spec.range != spec.range {
			self.local = None;
		}
		self.prop = Some(prop);
		if let Some(local) = &mut self.local {
			*local = [spec.snap(local[0]), spec.snap(local[1])];
		}
		if self.label != label || (dom.label.is_none() && !label.is_empty()) {
			dom.label = relabel(ui, root, dom, label, &self.prefix);
			label.clone_into(&mut self.label);
			self.dom = Some(dom);
		}
		if first || self.spec != spec {
			restyle(ui, root, dom, &spec, &self.prefix, self.formatter.as_ref());
			self.spec = spec;
		}
		for (i, thumb) in dom.thumbs.into_iter().enumerate() {
			let name = match (self.spec.range, i, label) {
				(false, _, l) => std::borrow::Cow::Owned(l.to_owned()),
				(true, 0, "") => stencil_i18n::tr!("slider.minimum"),
				(true, _, "") => stencil_i18n::tr!("slider.maximum"),
				(true, 0, l) => {
					std::borrow::Cow::Owned(stencil_i18n::tr!("slider.labeled_minimum", label = l))
				},
				(true, _, l) => {
					std::borrow::Cow::Owned(stencil_i18n::tr!("slider.labeled_maximum", label = l))
				},
			};
			if name.is_empty() {
				ui.remove_attr(thumb, "aria-label");
			} else {
				ui.set_attr(thumb, "aria-label", name);
			}
		}
		match reason {
			Some(r) => ui.set_attr(dom.track, "title", r.to_owned()),
			None => ui.remove_attr(dom.track, "title"),
		}
		draw(ui, self);
	}

	/// Starts a pointer drag, preserving focus; `enabled` gates interaction.
	/// Returns the value the press moved the slider to, when it moved it.
	pub fn press(
		&mut self,
		ui: &mut Document,
		root: NodeId,
		ev: &mut Event,
		enabled: bool,
	) -> Option<[f64; 2]> {
		if ev.button != PointerButton::Primary {
			return None;
		}
		ev.keep_focus();
		if !enabled || self.spec.disabled {
			return None;
		}
		let v = at(ui, self, ev.x)?;
		ev.prevent();
		let vals = self.shown();
		let thumb = if self.spec.range {
			nearest(&self.spec, vals, v)
		} else {
			0
		};
		self.drag = Some(Drag { thumb, from: vals });
		let next = moved(self.spec.range, vals, thumb, v);
		self.local = Some(next);
		if let Some(dom) = self.dom {
			ui.set_pointer_capture(dom.track);
		}
		ui.add_class(root, "drag");
		draw(ui, self);
		(next != vals).then_some(next)
	}

	/// Follows the pointer during a drag. Returns the value it moved the
	/// slider to, when it moved it.
	pub fn follow(&mut self, ui: &mut Document, ev: &Event) -> Option<[f64; 2]> {
		let mut drag = self.drag?;
		let v = at(ui, self, ev.x)?;
		let vals = self.shown();
		if self.spec.range && vals[0] == vals[1] && v != vals[0] {
			drag.thumb = usize::from(v > vals[1]);
			self.drag = Some(drag);
		}
		let next = moved(self.spec.range, vals, drag.thumb, v);
		if next == vals {
			return None;
		}
		self.local = Some(next);
		draw(ui, self);
		Some(next)
	}

	/// Ends a drag and returns its changed value, if any.
	pub fn release(&mut self, ui: &mut Document, root: NodeId) -> Option<[f64; 2]> {
		let drag = self.drag.take()?;
		ui.remove_class(root, "drag");
		draw(ui, self);
		let vals = self.shown();
		(vals != drag.from).then_some(vals)
	}

	/// Whether this slider currently has two thumbs.
	pub const fn is_range(&self) -> bool {
		self.spec.range
	}
}
