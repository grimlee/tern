//! The native prompt's design (Settings › Terminal › Prompt): the preset it
//! starts from, then a picker per part (colors, fill, shape, frame, line end,
//! gap, prompt character, separators, git, directory, icons, clock; see
//! [`Part`]), the blank-line and collapse switches, and the segment designer
//! ([`super::segments`]).
//!
//! Every option is a name over a sample drawn by the terminal's own
//! renderer ([`PromptSample`]) from a fixed prompt ([`model::sample`]): a
//! preset as it comes, a part's option as the current design with that
//! option (on a few segments that show the part; a part that only applies
//! with blocks, text or a frame is sampled with them). The preset's own
//! choice of each part says "preset"; the chosen preset says "Custom" while
//! parts differ from it, with "Reset to <preset>" beside it. "Your p10k
//! config" draws whatever the user's `~/.p10k.zsh` does: it shows Classic's
//! sample and every part dims, as do parts that do nothing in the current
//! design (the shape with text fill, separators with blocks, the line end
//! without a frame).
//!
//! Picking a preset clears every part ([`Session::set_prompt_style`]);
//! picking an option stores it over the preset (`None` when it is the
//! preset's own, [`Pick::apply`]). Either applies at once to every
//! terminal. Hovering or keyboard-focusing an option previews it on every
//! terminal ([`Session::preview_prompt`]; sent ~60 ms after the pointer
//! settles, so a sweep across a list sends one); leaving the list, tabbing
//! out of it, Esc or closing Settings ends the preview.
//!
//! Each list is one Tab stop (its chosen option): ↑↓ ←→ Home End move
//! between options, ⏎ or Space picks one; ↑ on the first and ↓ on the last
//! go on to the page's rows around it. Each sample lays out once its
//! element is laid out, again whenever that element changes size (the
//! sheet's width, a row the search shows; [`Document::observe_size`])
//! or draws another bar; a new font size or theme rebuilds the page.
//!
//! [`Session::set_prompt_style`]: crate::session::Session::set_prompt_style
//! [`Session::preview_prompt`]: crate::session::Session::preview_prompt

use stencil_kit::{
	focus,
	prefs::{self as kit, row, stack, switch},
};
use stencil_term::{
	Layout, PromptBar, PromptConfig, PromptStyle, ShellState, Values,
	prompt_bar::{
		design::{Fill, Frame, Parts, PromptChar, Resolved, TermColors},
		model,
	},
};
use stencil_termview::PromptSample;
use stencil_ui::{Document, Event, Key, NodeId, Signal, Tag, ui};
use tern_icons::Icon;

use super::{Tern, TernPrefsModel};
use crate::{
	settings::{
		Settings, localized_prompt_style_label,
		prompt::{Part, Pick, with},
	},
	view::defer,
};

/// Font size of the samples (px) at the default font: a little under the
/// grid's, so a prompt's usual width fits the sheet. Like the sheet they
/// scale with the font size ([`crate::view::zoom::factor`]), drawn by the
/// renderer at that size under a counter-zoom (the grid sizes itself in window
/// px).
pub(super) const FONT: u16 = 11;

/// The samples' row height as a multiple of [`FONT`]: a terminal row's
/// look (monospace faces' own line height is about 1.2 em), at a size of
/// their own like the font's.
const LINE_HEIGHT: f32 = 1.2;

/// How long the pointer rests on an option before every pane previews it
/// (ms): a sweep across a list sends one preview, not one per option.
const PREVIEW_DELAY: f64 = 60.0;

/// One input for every row, including rows mounted off-document during search.
#[derive(PartialEq)]
struct Design {
	config:  PromptConfig,
	current: Resolved,
	preset:  Resolved,
	enabled: bool,
}

impl Design {
	fn new(settings: &Settings) -> Self {
		let config = settings.prompt_config();
		let preset = drawn(&PromptConfig { style: config.style, parts: Parts::default() }).resolve();
		Self { current: config.resolve(), preset, config, enabled: settings.native_prompt }
	}

	fn editable(&self) -> bool {
		self.enabled && self.config.style != PromptStyle::Imported
	}

	fn custom(&self) -> bool {
		self.config.style != PromptStyle::Imported && !self.config.parts.is_preset()
	}
}

/// The preview outlives a rebuilt page, but not its preferences host.
#[derive(Default)]
struct Preview {
	/// The previewed design, if an option is hovered or focused.
	want:  Option<PromptConfig>,
	/// The design the panes were last told to preview (`None`: none, they
	/// show the saved one).
	sent:  Option<PromptConfig>,
	/// The pending send of `want` ([`PREVIEW_DELAY`]).
	timer: Option<stencil_ui::TimerId>,
}

/// The swatch owns the renderer and its size subscription inside `termview`.
/// A new bar invalidates the renderer's measurement, just like a change of
/// width.
pub(super) fn draw(doc: &mut Document, sw: NodeId, bar: PromptBar, zoom: f32, full: bool) {
	#[expect(
		clippy::cast_possible_truncation,
		clippy::cast_sign_loss,
		reason = "a small positive font size"
	)]
	let font = (f32::from(FONT) * zoom).round().max(1.0) as u16;
	PromptSample::show(doc, sw, bar, font, LINE_HEIGHT, zoom, full);
}

// ------------------------------------------------------------- samples

/// `config`'s bar for `state` and `values`, in the values' directory, on
/// the terminal's background `look` (dark or not, and its colors, which
/// the Tern palette tints its blocks from).
pub(super) fn render(
	config: &PromptConfig,
	state: &ShellState,
	values: &Values,
	look: Look,
) -> PromptBar {
	config.render_on(state, values, &values.cwd, look.dark, Some(look.colors))
}

/// The terminals' background the samples draw on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Look {
	/// The background is dark (palettes draw their dark variant).
	pub dark:   bool,
	/// The terminals' colors.
	pub colors: TermColors,
}

/// The background the window's terminals draw on now.
pub(super) fn look(app: &Tern) -> Look {
	let theme = app.session.colors();
	let mut ansi = [[0; 3]; 16];
	for (color, rgb) in ansi.iter_mut().zip(&theme.palette) {
		*color = rgb.0;
	}
	let colors = TermColors { fg: theme.foreground.0, bg: theme.background.0, ansi };
	Look { dark: app.dark_slot(), colors }
}

/// The design the samples start from: "Your p10k config" has no look of its
/// own here, so Classic's with the user's parts.
fn drawn(config: &PromptConfig) -> PromptConfig {
	match config.style {
		PromptStyle::Imported => PromptConfig { style: PromptStyle::Classic, ..config.clone() },
		_ => config.clone(),
	}
}

/// Preset `style`'s sample: the preset as it comes (picking it clears the
/// parts), past bars collapsing or not as the user has it.
fn preset_bar(style: PromptStyle, collapse: bool, dark: Look) -> PromptBar {
	let config = drawn(&PromptConfig { style, parts: Parts { collapse, ..Parts::default() } });
	let (state, values) = model::sample();
	render(&config, &state, &values, dark)
}

/// The segments a part's samples show: a few that show what it changes.
fn sample_layout(part: Part) -> Layout {
	let names = |list: &[&str]| list.iter().map(|&e| e.to_owned()).collect();
	let (left, right): (&[&str], &[&str]) = match part {
		Part::Git => (&["vcs"], &[]),
		Part::Dir => (&["dir"], &[]),
		Part::Clock => (&["dir"], &["time"]),
		Part::Char => (&["dir"], &[]),
		Part::Separator => (&["dir", "vcs", "node_version"], &["command_execution_time", "time"]),
		Part::Frame | Part::LineEnd | Part::Gap => (&["os_icon", "dir"], &["time"]),
		Part::Palette | Part::Fill | Part::Shape | Part::Icons => (&["os_icon", "dir", "vcs"], &[]),
	};
	Layout { left: names(left), right: names(right) }
}

/// `pick`'s sample: the current design `config` with the pick, on the
/// part's segments; a part that only shows with blocks, text or a frame is
/// sampled with them.
fn pick_bar(config: &PromptConfig, pick: &Pick, dark: Look) -> PromptBar {
	let mut config = drawn(&with(config, pick));
	let part = pick.part();
	match part {
		Part::Shape => config.parts.fill = Some(Fill::Blocks),
		Part::Separator => config.parts.fill = Some(Fill::Text),
		Part::LineEnd | Part::Gap if config.resolve().frame == Frame::None => {
			config.parts.frame = Some(Frame::Rounded);
		},
		_ => {},
	}
	config.parts.layout = Some(sample_layout(part));
	let (mut state, mut values) = model::sample();
	if part == Part::Char {
		// The character as it usually is, after a command that went well.
		state.status = 0;
		state.pipestatus.clear();
	}
	// A short directory leaves room for the part to show.
	if part != Part::Dir
		&& let Some(dir) = &mut values.core.dir
	{
		dir.parts.truncate(1);
		dir.anchors.clear();
		dir.repo = None;
	}
	render(&config, &state, &values, dark)
}

// ------------------------------------------------------------- building

/// Builds the preset and part rows and the blank-line switch into section
/// `sec` (the segment designer and [`build_collapse`] go after them).
pub(super) fn build(
	doc: &mut Document,
	prefs: kit::Prefs,
	model: &mut TernPrefsModel,
	sec: NodeId,
) {
	let design = Signal::new(Design::new(&model.settings));
	doc.set_state(prefs.root(), design.clone());
	build_presets(doc, prefs, model, sec, &design);
	for part in Part::ALL {
		build_part(doc, prefs, model, sec, part, &design);
	}
	let spaced = switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.prompt.blank_line"),
		&stencil_i18n::tr!("prefs.prompt.a_blank_line_above_each_prompt_between"),
		|s| s.prompt_config().resolve().spaced,
		set_spaced,
	);
	bind_enabled(doc, prefs, spaced);
}

/// Builds the collapse switch into section `sec`, last in the section, and
/// shows the saved design on the page.
pub(super) fn build_collapse(
	doc: &mut Document,
	prefs: kit::Prefs,
	model: &mut TernPrefsModel,
	sec: NodeId,
) {
	let collapse = switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.prompt.collapse_past_prompts"),
		&stencil_i18n::tr!("prefs.prompt.earlier_prompts_shrink_to_their_prompt_character"),
		|s| s.prompt_parts.collapse,
		|s, v| s.prompt_parts.collapse = v,
	);
	bind_enabled(doc, prefs, collapse);
}

pub(super) fn bind_enabled(doc: &mut Document, prefs: kit::Prefs, ctl: NodeId) {
	if let Some(row) = doc.parent(ctl)
		&& let Some(design) = doc.state::<Signal<Design>>(prefs.root()).cloned()
	{
		design.bind(doc, row, |doc, row, d| doc.toggle_class(row, "off", !d.editable()));
	}
}

/// Stores the blank-line switch over the preset (`None` when it is the
/// preset's).
fn set_spaced(settings: &mut Settings, on: bool) {
	let preset = settings.prompt_style.parts();
	settings.prompt_parts.spaced = (on != preset.spaced).then_some(on);
}

/// The preset row: every [`PromptStyle`] as it comes.
fn build_presets(
	doc: &mut Document,
	prefs: kit::Prefs,
	model: &TernPrefsModel,
	sec: NodeId,
	design: &Signal<Design>,
) {
	let hint = stencil_i18n::tr!("prefs.prompt.hint");
	let ctl = row(doc, prefs, sec, &stencil_i18n::tr!("prefs.prompt.start_from"), &hint);
	stack(doc, ctl);
	let (zoom, dark) = (model.zoom, model.prompt_look);
	let holder = doc.parent(ctl);
	if let Some(holder) = holder {
		// Search finds the presets by name too.
		let names = PromptStyle::ALL.map(localized_prompt_style_label).join(" ");
		let q = stencil_i18n::search_key(&format!("prompt preset style {hint} {names}"));
		doc.set_attr(holder, "data-q", q);
		design.bind(doc, holder, |doc, row, d| doc.toggle_class(row, "off", !d.enabled));
	}
	#[derive(Clone, Copy)]
	struct ResetParts;
	let state = doc.create(Tag::Div);
	doc.append(ctl, state);
	doc.on_action(state, move |doc, _: &ResetParts| {
		reset_parts(doc, prefs);
		true
	});
	design.bind(doc, state, |doc, state, d| {
		let label = localized_prompt_style_label(d.config.style);
		ui!(patch doc, state =>
			<div class="tn-pp-state">
				if d.custom() {
					<span class="cap">{stencil_i18n::tr!("prefs.prompt.your_parts_over_label", label = label.as_ref())}</span>
					<button class="btn sm" title={stencil_i18n::tr!("prefs.prompt.reset_to_label", label = label.as_ref())}
						on:click={ResetParts}><i:undo/>{stencil_i18n::tr!("prefs.prompt.reset_to_label", label = label.as_ref())}</button>
				}
			</div>
		);
	});
	let list = doc.create(Tag::Div);
	doc.append(ctl, list);
	ui!(patch doc, list =>
		<div class="tn-ps" role="radiogroup" aria-label={stencil_i18n::tr!("prefs.prompt.start_from")}
			on:keydown={move |doc: &mut Document, ev: &mut Event| key(doc, prefs, ev)}
			on:pointerleave={move |doc: &mut Document, ev: &mut Event| leave(doc, prefs, ev)}
			on:focusout={move |doc: &mut Document, ev: &mut Event| focus_out(doc, prefs, ev)}/>
	);
	for style in PromptStyle::ALL {
		let label = localized_prompt_style_label(style);
		let btn = doc.create(Tag::Button);
		doc.append(list, btn);
		let mut sw = NodeId::default();
		ui!(patch doc, btn =>
			<button class="tn-ps-o" role="radio"
				aria-label={label.clone()} data-style={style.name()}
				on:pointerenter={move |doc: &mut Document, _| hover_preset(doc, prefs, style, false)}
				on:focus={move |doc: &mut Document, _| hover_preset(doc, prefs, style, true)}
				on:click={move |doc: &mut Document, _| pick_preset(doc, prefs, style)}>
				<span class="tn-ps-h">
					<span class="nm">{label}</span>
					if style == PromptStyle::Imported {
						<span class="cap">{stencil_i18n::tr!("prefs.prompt.as_your_p10k_zsh_draws_it")}</span>
					}
					<span class="tag">{stencil_i18n::tr!("prefs.prompt.custom")}</span>
					<i:check/>
				</span>
				<span ref={&mut sw} class="tn-ps-sw"/>
			</button>
		);
		doc.set_state(btn, style);
		design.bind(doc, btn, move |doc, option, d| {
			let on = style == d.config.style;
			doc.toggle_class(option, "on", on);
			doc.toggle_class(option, "custom", on && d.custom());
			doc.set_attr(option, "aria-checked", on.to_string());
		});
		design.bind(doc, sw, move |doc, sw, d| {
			draw(doc, sw, preset_bar(style, d.config.parts.collapse, dark), zoom, false);
		});
	}
	design.bind(doc, list, |doc, list, _| focus::rove(doc, list));
}

/// `part`'s row.
fn build_part(
	doc: &mut Document,
	prefs: kit::Prefs,
	model: &mut TernPrefsModel,
	sec: NodeId,
	part: Part,
	input: &Signal<Design>,
) {
	let title = part.localized_title();
	let hint = part.localized_hint();
	let ctl = row(doc, prefs, sec, &title, &hint);
	stack(doc, ctl);
	let config = model.settings.prompt_config();
	let design = config.resolve();
	let (zoom, dark) = (model.zoom, model.prompt_look);
	let picks: Vec<Pick> = part
		.picks(&design)
		.into_iter()
		// The user's own prompt character is its field, not an option.
		.filter(|p| !matches!(p, Pick::Char(PromptChar::Custom(_))))
		.collect();
	let holder = doc.parent(ctl);
	if let Some(holder) = holder {
		let names: Vec<_> = picks.iter().map(Pick::title).collect();
		let q = format!("prompt {title} {hint} {}", names.join(" "));
		doc.set_attr(holder, "data-q", stencil_i18n::search_key(&q));
		doc.set_attr(holder, "data-part", part.name());
		input.bind(doc, holder, move |doc, row, d| {
			doc.toggle_class(row, "off", !d.editable() || !part.applies(&d.current));
		});
	}
	let list = doc.create(Tag::Div);
	doc.append(ctl, list);
	ui!(patch doc, list =>
		<div class="tn-ps tn-psh" role="radiogroup" aria-label={title} data-part={part.name()}
			on:keydown={move |doc: &mut Document, ev: &mut Event| key(doc, prefs, ev)}
			on:pointerleave={move |doc: &mut Document, ev: &mut Event| leave(doc, prefs, ev)}
			on:focusout={move |doc: &mut Document, ev: &mut Event| focus_out(doc, prefs, ev)}/>
	);
	for pick in picks {
		let label = pick.title();
		let btn = doc.create(Tag::Button);
		doc.append(list, btn);
		let mut sw = NodeId::default();
		ui!(patch doc, btn =>
			<button class="tn-ps-o" role="radio" aria-checked="false" aria-label={label.to_string()}
				data-pick={pick.name()}
				on:pointerenter={move |doc: &mut Document, ev: &mut Event| hover_option(doc, prefs, ev.current, false)}
				on:focus={move |doc: &mut Document, ev: &mut Event| hover_option(doc, prefs, ev.current, true)}
				on:click={move |doc: &mut Document, ev: &mut Event| choose(doc, prefs, ev.current)}>
				<span class="tn-ps-h">
					<span class="nm">{label.as_ref()}</span><span class="own">{stencil_i18n::tr!("prefs.keyboard.preset")}</span><i:check/>
				</span>
				<span ref={&mut sw} class="tn-ps-sw"/>
			</button>
		);
		doc.set_state(btn, pick);
		input.bind(doc, btn, move |doc, option, d| {
			let pick = doc.state::<Pick>(option).expect("part choice");
			let on = *pick == part.current(&d.current);
			let pre = *pick == part.current(&d.preset);
			let bar = pick_bar(&d.config, pick, dark);
			doc.toggle_class(option, "on", on);
			doc.toggle_class(option, "pre", pre);
			doc.set_attr(option, "aria-checked", on.to_string());
			draw(doc, sw, bar, zoom, false);
		});
	}
	input.bind(doc, list, |doc, list, _| focus::rove(doc, list));
	if part == Part::Char {
		build_own_char(doc, prefs, model, ctl, input);
	}
}

/// The prompt character's own field, under its options: one or two
/// columns, used as soon as it is valid.
fn build_own_char(
	doc: &mut Document,
	prefs: kit::Prefs,
	model: &TernPrefsModel,
	list: NodeId,
	design: &Signal<Design>,
) {
	let own = match model.settings.prompt_config().resolve().char {
		PromptChar::Custom(text) => text,
		_ => String::new(),
	};
	let label = doc.create(Tag::Label);
	doc.append(list, label);
	let mut input = NodeId::default();
	ui!(patch doc, label =>
		<label class="tn-pp-own">
			<span class="t">{stencil_i18n::tr!("prefs.prompt.your_own")}</span>
			<input ref={&mut input} class="pf-in mono" placeholder={stencil_i18n::tr!("prefs.prompt.one_or_two_columns")} autocomplete="off"
				spellcheck="false" aria-label={stencil_i18n::tr!("prefs.prompt.your_own_prompt_character")}
				on:input={move |doc: &mut Document, ev: &mut Event| own_char(doc, prefs, ev)}/>
			<span class="err">{stencil_i18n::tr!("prefs.prompt.use_one_or_two_columns_such_as")}</span>
		</label>
	);
	doc.set_input_value(input, &own);
	design.bind(doc, label, |doc, label, d| {
		doc.toggle_class(label, "on", matches!(d.current.char, PromptChar::Custom(_)));
	});
}

/// The segment designer and the pickers share a design, not handles into
/// each other's rows. Rebuilt rows automatically release their bindings.
pub(super) fn relayout(doc: &mut Document, prefs: kit::Prefs) {
	if let Some(signal) = doc.state::<Signal<Design>>(prefs.root()).cloned() {
		let design = super::with_model(doc, prefs, |model| Design::new(&model.settings));
		signal.set(doc, design);
	}
}

pub(super) fn clearing(doc: &mut Document, prefs: kit::Prefs) {
	doc.take_state::<Signal<Design>>(prefs.root());
}

// ------------------------------------------------------------- picking

/// Starts from preset `style`: every part goes back to the preset's.
fn pick_preset(doc: &mut Document, prefs: kit::Prefs, style: PromptStyle) {
	settle(doc, prefs);
	super::with_model(doc, prefs, |model| {
		model.settings.prompt_style = style;
		let collapse = model.settings.prompt_parts.collapse;
		model.settings.prompt_parts = Parts { collapse, ..Parts::default() };
	});
	relayout(doc, prefs);
	super::segments::restyle(doc, prefs);
	defer(doc, move |app| {
		app.session.set_prompt_style(style);
		app.render();
	});
}

/// Uses `pick` over the preset.
fn pick_part(doc: &mut Document, prefs: kit::Prefs, pick: &Pick) {
	let parts =
		super::with_model(doc, prefs, |model| with(&model.settings.prompt_config(), pick).parts);
	commit(doc, prefs, parts);
}

/// Saves `parts`: every terminal draws them at once (ending any preview),
/// and the page shows them.
fn commit(doc: &mut Document, prefs: kit::Prefs, parts: Parts) {
	settle(doc, prefs);
	super::with_model(doc, prefs, |model| {
		model.settings.prompt_parts = parts.clone();
	});
	relayout(doc, prefs);
	super::segments::restyle(doc, prefs);
	defer(doc, move |app| {
		app.session.set_prompt_parts(parts);
		app.render();
	});
}

/// Goes back to the preset as it comes.
fn reset_parts(doc: &mut Document, prefs: kit::Prefs) {
	let style = super::with_model(doc, prefs, |model| model.settings.prompt_style);
	pick_preset(doc, prefs, style);
}

/// The prompt character's own field changed: a valid one is used at once;
/// otherwise the field says what it takes.
fn own_char(doc: &mut Document, prefs: kit::Prefs, ev: &mut Event) {
	let text = doc.input_value(ev.current).trim().to_owned();
	let valid = PromptChar::custom(&text);
	if let Some(own) = doc.parent(ev.current) {
		doc.toggle_class(own, "bad", !text.is_empty() && valid.is_none());
	}
	if let Some(char) = valid {
		pick_part(doc, prefs, &Pick::Char(char));
	}
}

fn preview_mut(doc: &mut Document, root: NodeId) -> &mut Preview {
	if doc.state::<Preview>(root).is_none() {
		doc.set_state(root, Preview::default());
	}
	doc.state_mut::<Preview>(root).expect("mounted preferences")
}

/// Saving ends the panes' preview and cancels any delayed hover.
fn settle(doc: &mut Document, prefs: kit::Prefs) {
	let root = prefs.root();
	if let Some(timer) = doc.take_state::<Preview>(root).and_then(|p| p.timer) {
		doc.cancel_timer_for(root, timer);
	}
}

// ------------------------------------------------------------- preview

/// Previews preset `style` (as it comes) on every terminal; `now` for
/// keyboard focus, else once the pointer rests.
fn hover_preset(doc: &mut Document, prefs: kit::Prefs, style: PromptStyle, now: bool) {
	let collapse = super::with_model(doc, prefs, |m| m.settings.prompt_parts.collapse);
	let config = PromptConfig { style, parts: Parts { collapse, ..Parts::default() } };
	preview(doc, prefs, Some(config), now);
}

/// Previews the current design with `pick` on every terminal; `now` for
/// keyboard focus, else once the pointer rests.
fn hover_pick(doc: &mut Document, prefs: kit::Prefs, pick: &Pick, now: bool) {
	let config = super::with_model(doc, prefs, |m| m.settings.prompt_config());
	preview(doc, prefs, Some(with(&config, pick)), now);
}

/// Previews `config` on every terminal once the pointer rests
/// ([`PREVIEW_DELAY`]), or at once when `now`; `None` goes back to the
/// saved design.
fn preview(doc: &mut Document, prefs: kit::Prefs, config: Option<PromptConfig>, now: bool) {
	let root = prefs.root();
	let (timer, none_want) = {
		let preview = preview_mut(doc, root);
		preview.want = config;
		(preview.timer.take(), preview.want.is_none())
	};
	if let Some(timer) = timer {
		doc.cancel_timer_for(root, timer);
	}
	if now || none_want {
		send(doc, prefs);
	} else {
		let timer = doc.after_for(root, PREVIEW_DELAY, move |doc| {
			preview_mut(doc, root).timer = None;
			send(doc, prefs);
		});
		preview_mut(doc, root).timer = Some(timer);
	}
}

/// Tells every pane the previewed design, or that the preview ended;
/// nothing when that is what they show.
fn send(doc: &mut Document, prefs: kit::Prefs) {
	let saved = super::with_model(doc, prefs, |m| m.settings.prompt_config());
	let preview = preview_mut(doc, prefs.root());
	let want = preview.want.take().filter(|c| *c != saved);
	if want == preview.sent {
		return;
	}
	preview.sent.clone_from(&want);
	defer(doc, move |app| {
		app.session.preview_prompt(want);
		app.render();
	});
}

/// What the pickers preview (automation state): the previewed preset and
/// whether parts differ from the saved ones, `null` when none.
pub fn state(app: &Tern) -> serde_json::Value {
	app.ui
		.state::<Preview>(app.prefs.kit.root())
		.and_then(|p| p.sent.as_ref())
		.map_or(serde_json::Value::Null, |config| {
			serde_json::json!({
				"style": config.style.name(),
				"parts": config.parts,
			})
		})
}

/// Ends any preview: every terminal shows the saved design again (the
/// pointer left, focus left the lists, Esc, Settings closed).
pub fn end_preview(app: &mut Tern) {
	preview(&mut app.ui, app.prefs.kit, None, true);
	app.drain_deferred();
}

/// The pointer left a list: its preview ends unless keyboard focus is on
/// one of its options, which keeps previewing that.
fn leave(doc: &mut Document, prefs: kit::Prefs, ev: &mut Event) {
	let list = ev.current;
	let focused = doc.focused().filter(|&f| doc.parent(f) == Some(list));
	match focused {
		Some(option) => hover_option(doc, prefs, option, true),
		None => preview(doc, prefs, None, true),
	}
}

/// Focus left a list (Tab, a click elsewhere, the window): its preview
/// ends.
fn focus_out(doc: &mut Document, prefs: kit::Prefs, ev: &mut Event) {
	let list = ev.current;
	let inside = doc
		.focused()
		.is_some_and(|f| doc.ancestors(f).any(|a| a == list));
	if !inside {
		preview(doc, prefs, None, true);
	}
}

fn hover_option(doc: &mut Document, prefs: kit::Prefs, option: NodeId, now: bool) {
	if let Some(pick) = doc.state::<Pick>(option).cloned() {
		hover_pick(doc, prefs, &pick, now);
	} else if let Some(style) = doc.state::<PromptStyle>(option).copied() {
		hover_preset(doc, prefs, style, now);
	}
}

fn choose(doc: &mut Document, prefs: kit::Prefs, option: NodeId) {
	if let Some(pick) = doc.state::<Pick>(option).cloned() {
		pick_part(doc, prefs, &pick);
	} else if let Some(style) = doc.state::<PromptStyle>(option).copied() {
		pick_preset(doc, prefs, style);
	}
}

// ------------------------------------------------------------- keys

/// A list's keys: ↑↓ ←→ Home End move between its options (the focused one
/// is the list's Tab stop), ⏎ and Space pick it. ↑ on the first and ↓ on
/// the last go on to the page's rows around the list.
fn key(doc: &mut Document, prefs: kit::Prefs, ev: &mut Event) {
	if ev.mods.primary || ev.mods.secondary || ev.mods.alt {
		return;
	}
	let list = ev.current;
	let options = doc.children(list).to_vec();
	let Some(at) = doc
		.focused()
		.and_then(|f| options.iter().position(|&o| o == f))
	else {
		return;
	};
	let last = options.len().saturating_sub(1);
	let to = match ev.key {
		Some(Key::Up) => at.checked_sub(1),
		Some(Key::Down) => Some(at + 1),
		Some(Key::Left) => Some(at.saturating_sub(1)),
		Some(Key::Right) => Some((at + 1).min(last)),
		Some(Key::Home) => Some(0),
		Some(Key::End) => Some(last),
		Some(Key::Enter | Key::Space) => {
			ev.prevent();
			ev.stop();
			choose(doc, prefs, options[at]);
			return;
		},
		_ => return,
	};
	let next = to.and_then(|i| options.get(i)).copied();
	if next.is_none() && matches!(ev.key, Some(Key::Up | Key::Down)) {
		return;
	}
	ev.prevent();
	ev.stop();
	if let Some(next) = next {
		focus::rove_to(doc, list, next);
		focus::focus(doc, next);
	}
}

#[cfg(test)]
mod tests {
	use stencil_term::prompt_bar::design::Palette;

	use super::*;
	use crate::{session::Session, view::prefs};

	fn app() -> Tern {
		Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true))
	}

	#[test]
	fn a_hovered_option_previews_unsaved_and_ends_when_left() {
		let mut app = app();
		let saved = app.session.settings.clone();
		hover_pick(&mut app.ui, app.prefs.kit, &Pick::Palette(Palette::Dracula), true);
		app.drain_deferred();
		assert!(app.session.prompt_previewing());
		assert_eq!(app.session.settings, saved, "nothing saved");
		end_preview(&mut app);
		assert!(!app.session.prompt_previewing());
		// The saved design previews nothing.
		let current = Part::Palette.current(&app.session.settings.prompt_config().resolve());
		hover_pick(&mut app.ui, app.prefs.kit, &current, true);
		app.drain_deferred();
		assert!(!app.session.prompt_previewing());
	}

	#[test]
	fn picking_saves_over_the_preset_and_a_preset_clears_the_parts() {
		let mut app = app();
		hover_pick(&mut app.ui, app.prefs.kit, &Pick::Palette(Palette::Nord), true);
		app.drain_deferred();
		pick_part(&mut app.ui, app.prefs.kit, &Pick::Palette(Palette::Nord));
		app.drain_deferred();
		assert!(!app.session.prompt_previewing());
		assert_eq!(app.session.settings.prompt_parts.palette, Some(Palette::Nord));
		app.session.settings.prompt_parts.collapse = false;
		pick_preset(&mut app.ui, app.prefs.kit, PromptStyle::Lean);
		app.drain_deferred();
		assert_eq!(app.session.settings.prompt_style, PromptStyle::Lean);
		assert!(app.session.settings.prompt_parts.is_preset());
		assert!(!app.session.settings.prompt_parts.collapse, "collapse is kept");
	}

	#[test]
	fn search_results_draw_the_preset_samples() {
		let mut app = app();
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		prefs::open(&mut app, Some(prefs::Page::Terminal));
		// The results build every page; those after Terminal keep its pickers.
		kit::set_query(&mut app.ui, app.prefs.kit, "lean");
		stencil_window::update(&mut app, 0.0);
		let rows = app
			.ui
			.query_all(".tn-ps-o[data-style] .tv-mini-rows")
			.unwrap();
		assert_eq!(rows.len(), PromptStyle::ALL.len());
		for row in rows {
			assert!(app.ui.box_size(row).h > 0.0, "every preset's sample drew");
		}
	}

	#[test]
	fn every_option_has_a_sample() {
		let config = Settings::default().prompt_config();
		for part in Part::ALL {
			for pick in part.picks(&config.resolve()) {
				let bar = pick_bar(&config, &pick, Look::default());
				assert!(!bar.prefix.plain().is_empty(), "{part:?} {pick:?}");
			}
		}
	}
}
