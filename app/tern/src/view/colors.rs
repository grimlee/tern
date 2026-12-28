//! The color HUD and Settings edit the same window-wide adjustments. The root
//! filter sees the composited UI, not the individual colors of a theme.

use std::{borrow::Cow, sync::LazyLock};

use smallvec::smallvec;
use stencil_i18n::tr;
use stencil_kit::{ContinuousSliderAction, ContinuousSliderHandle, Slider, prefs};
use stencil_ui::{
	Document, EventKind, FilterFnDesc, FilterFnId, Key, NodeId,
	css::{FilterFn, Property, Value, grammar},
	gfx, ui,
};
use tern_icons::Icon;

use super::{Tern, defer, defer_tracked, hud::Level, picker};
use crate::settings::{Adjustment, ColorAdjustments};

/// The default path has no root layer or filter parameters.
pub(super) fn apply(doc: &mut Document, colors: ColorAdjustments) {
	let root = doc.root();
	if colors == ColorAdjustments::default() {
		doc.style(root).clear(Property::Filter);
		return;
	}
	let mut colors = colors;
	let args = Adjustment::ALL.map(|a| Value::Number(f32::from(*a.field(&mut colors)) / 100.0));
	doc.style(root)
		.set(Property::Filter, FilterFn::Registered { id: *FILTER, args: args.into() });
}

static FILTER: LazyLock<FilterFnId> = LazyLock::new(|| {
	stencil_ui::register_filter_fn(FilterFnDesc {
		name:     "tern-colors",
		parse:    |input| {
			Adjustment::ALL
				.into_iter()
				.map(|a| {
					let (min, max) = a.bounds();
					let n = grammar::number(input)?;
					Ok(Value::Number(n.clamp(f32::from(min) / 100.0, f32::from(max) / 100.0)))
				})
				.collect()
		},
		identity: None,
		active:   Some(|_, args| parameters(args).is_some()),
		to_gfx:   |_, args, out| {
			if let Some([tone, color]) = parameters(args) {
				out.push(gfx::Filter::Custom {
					kind:   shader(),
					params: smallvec![tone, color],
					aux:    None,
					shape:  None,
				});
			}
		},
		spatial:  false,
		reach:    None,
		escapes:  false,
	})
});

pub(super) fn shader() -> gfx::FilterKind {
	static SHADER: LazyLock<gfx::FilterKind> = LazyLock::new(|| {
		gfx::register_filter(gfx::FilterDesc {
			label:   "tern-colors",
			wgsl:    include_str!("colors.wgsl").into(),
			margin:  |_| 0.0,
			passes:  1,
			spatial: None,
		})
	});
	*SHADER
}

/// Fold contrast about middle gray and brightness into one scale and offset.
fn parameters(args: &[Value]) -> Option<[[f32; 4]; 2]> {
	use Value::Number;
	let [
		Number(brightness),
		Number(luminance),
		Number(contrast),
		Number(gamma),
		Number(saturation),
		Number(vibrance),
		Number(warmth),
	] = args
	else {
		return None;
	};
	let gain = 1.0 + contrast * 0.5;
	let tone = [gain, brightness * 0.16 + (1.0 - gain) * 0.5, gamma.recip(), luminance * 0.8];
	let vibrance = if *saturation == -1.0 { 0.0 } else { *vibrance };
	let color = [1.0 + saturation, vibrance, warmth * 0.18, 0.0];
	(tone != [1.0, 0.0, 1.0, 0.0] || color != [1.0, 0.0, 0.0, 0.0]).then_some([tone, color])
}

impl Adjustment {
	fn label(self) -> Cow<'static, str> {
		match self {
			Self::Brightness => tr!("prefs.appearance.brightness"),
			Self::Luminance => tr!("prefs.appearance.luminance"),
			Self::Contrast => tr!("prefs.appearance.contrast"),
			Self::Gamma => tr!("prefs.appearance.gamma"),
			Self::Saturation => tr!("prefs.appearance.saturation"),
			Self::Vibrance => tr!("prefs.appearance.vibrance"),
			Self::Warmth => tr!("prefs.appearance.warmth"),
		}
	}

	fn icon(self) -> Icon {
		match self {
			Self::Brightness => Icon::Sun,
			Self::Luminance => Icon::Lightbulb,
			Self::Contrast => Icon::Contrast,
			Self::Gamma => Icon::Curve,
			Self::Saturation => Icon::Droplet,
			Self::Vibrance => Icon::Blend,
			Self::Warmth => Icon::Thermometer,
		}
	}

	fn scale(self) -> f64 {
		if self == Self::Gamma { 100.0 } else { 1.0 }
	}
}

/// The palette's undimmed, keyboard-navigable preview.
pub(super) fn hud(doc: &mut Document, root: NodeId, colors: ColorAdjustments, reset: NodeId) {
	let sliders = Adjustment::ALL.map(|a| slider(doc, root, a, colors, reset, None));
	wire_reset(doc, reset, reset, colors, sliders);
	doc.on_event(root, EventKind::KeyDown, move |doc, ev| {
		let Some(i) = sliders
			.iter()
			.position(|s| doc.focused() == Some(s.handle.track))
		else {
			return;
		};
		match ev.key {
			Some(Key::Up) => doc.focus(sliders[i.saturating_sub(1)].handle.track),
			Some(Key::Down) => doc.focus(sliders[(i + 1).min(sliders.len() - 1)].handle.track),
			Some(Key::Enter) => defer(doc, super::hud::close),
			_ => return,
		}
		ev.prevent();
		ev.stop();
	});
	doc.focus(sliders[0].handle.track);
}

/// One searchable row per adjustment, including on the phone.
pub(super) fn settings(doc: &mut Document, prefs: prefs::Prefs, colors: ColorAdjustments) {
	let sec = prefs::section(doc, prefs, &tr!("prefs.appearance.color_adjustments"));
	doc.add_class(sec, "tn-color-settings");
	let slots = Adjustment::ALL.map(|a| {
		let row = prefs::row_frame(doc);
		doc.set_attr(row, "data-q", stencil_i18n::search_key(&a.label()));
		doc.set_attr(row, "tabindex", "-1");
		doc.append(sec, row);
		row
	});
	let ctl = prefs::actions(doc, prefs, sec, "", "");
	let row = doc.parent(ctl).expect("preference row");
	let label = tr!("core.commands.reset_colors");
	doc.set_attr(row, "data-q", stencil_i18n::search_key(&label));
	let button = ui!(retain doc, ctl => <button class="btn sm"><i:undo/>{label}</button>);
	let sliders =
		std::array::from_fn(|i| slider(doc, slots[i], Adjustment::ALL[i], colors, row, Some(prefs)));
	wire_reset(doc, button, row, colors, sliders);
}

#[derive(Clone, Copy)]
struct ColorSlider {
	handle: ContinuousSliderHandle,
	value:  NodeId,
}

impl ColorSlider {
	fn readout(self, doc: &mut Document, a: Adjustment, value: i16) {
		let text = match a {
			Adjustment::Gamma => format!("{:.2}", f64::from(value) / a.scale()),
			_ if value == 0 => "0%".to_owned(),
			_ => format!("{value:+}%"),
		};
		doc.set_text(self.value, &text);
		doc.set_attr(self.handle.track, "aria-valuetext", text);
	}
}

/// Keep the track continuous while storing exact steps. Only a finished gesture
/// writes to disk.
fn slider(
	doc: &mut Document,
	parent: NodeId,
	a: Adjustment,
	mut colors: ColorAdjustments,
	reset: NodeId,
	prefs: Option<prefs::Prefs>,
) -> ColorSlider {
	let label = a.label();
	let level = Level::mount(doc, parent, &label, Some(a.icon()));
	let scale = a.scale();
	let (min, max) = a.bounds();
	let initial = *a.field(&mut colors);
	let handle = Slider::<()>::continuous(
		label,
		f64::from(min) / scale,
		f64::from(max) / scale,
		f64::from(initial) / scale,
	)
	.render(doc, level.track);
	let control = ColorSlider { handle, value: level.value };
	control.readout(doc, a, initial);
	doc.on_action(handle.root, move |doc, action: &ContinuousSliderAction| {
		match *action {
			ContinuousSliderAction::Input(raw) => {
				let value = (raw * scale).round() as i16;
				let snapped = f64::from(value) / scale;
				if raw != snapped {
					handle.set_value(doc, snapped);
				}
				control.readout(doc, a, value);
				if let Some(prefs) = prefs {
					super::prefs::with_model(doc, prefs, |m| {
						*a.field(&mut m.settings.color_adjustments) = value
					});
				}
				defer_tracked(doc, move |app| {
					let colors = &mut app.session.settings.color_adjustments;
					let current = a.field(colors);
					if *current == value {
						return;
					}
					*current = value;
					app.ui
						.toggle_class(reset, "tn-color-idle", *colors == ColorAdjustments::default());
					app.session.settings_changed();
					picker::sync_colors(app);
				});
			},
			ContinuousSliderAction::Commit(_) => defer(doc, |app| app.session.save_settings()),
		}
		true
	});
	control
}

fn wire_reset(
	doc: &mut Document,
	button: NodeId,
	row: NodeId,
	colors: ColorAdjustments,
	sliders: [ColorSlider; Adjustment::ALL.len()],
) {
	doc.toggle_class(row, "tn-color-idle", colors == ColorAdjustments::default());
	doc.on_event(button, EventKind::Click, move |doc, _| {
		let mut defaults = ColorAdjustments::default();
		for (a, slider) in Adjustment::ALL.into_iter().zip(sliders) {
			let value = *a.field(&mut defaults);
			slider.handle.set_value(doc, f64::from(value) / a.scale());
			slider.readout(doc, a, value);
		}
		doc.focus(sliders[0].handle.track);
		doc.add_class(row, "tn-color-idle");
		defer(doc, reset);
	});
}

/// Restore the current theme's own colors, without touching any other
/// preferences.
pub(super) fn reset(app: &mut Tern) {
	if app.session.settings.color_adjustments != ColorAdjustments::default() {
		app.session.settings.color_adjustments = ColorAdjustments::default();
		app.session.save_settings();
		app.render();
	}
}

#[cfg(test)]
mod tests {
	use std::{cell::RefCell, rc::Rc};

	use super::*;
	use crate::view::prefs::TernPrefsModel;

	#[test]
	fn turkish_color_rows_hold_the_text_a_search_looks_for() {
		stencil_i18n::with_locale(stencil_i18n::Locale::parse("tr").unwrap(), || {
			let mut doc = Document::new();
			let body = doc.body();
			let model = Rc::new(RefCell::new(TernPrefsModel::default()));
			let opts =
				prefs::Options { title: "Settings".into(), search: true, form: prefs::Form::Sheet };
			let prefs = prefs::Prefs::mount_model(&mut doc, body, opts, model);
			settings(&mut doc, prefs, ColorAdjustments::default());
			let rows: Vec<String> = doc
				.query_all_in(prefs.target(&doc), ".pf-row")
				.unwrap()
				.into_iter()
				.filter_map(|row| Some(doc.attr(row, "data-q")?.text()?.into_owned()))
				.collect();
			let labels = Adjustment::ALL
				.map(Adjustment::label)
				.into_iter()
				.chain([tr!("core.commands.reset_colors")]);
			for label in labels {
				let query = stencil_i18n::search_key(&label);
				assert!(rows.contains(&query), "{label}: {rows:?}");
			}
		});
	}
}
