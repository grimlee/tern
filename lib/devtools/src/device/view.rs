//! The device toolbar under the devtools toolbar (⇧⌘M).
//!
//! It holds the dimensions menu (Responsive and the presets), width × height,
//! the device pixel ratio, the touch toggle (the mouse as fingers), rotate
//! and reset, and what the window itself is while another size is emulated.
//!
//! ```text
//! ┌─── [iPhone 15 ▾]  393 × 852  │ DPR 3 │ [☝] [⟲] [↺] ───── window 1440 × 900 @2 ┐
//! ```

use std::rc::Rc;

use stencil_i18n::tr;
use stencil_icons::Icon;
use stencil_kit::{
	FloatNumber, FloatRange, NumberAction, NumberField,
	popup::{MenuItemSpec, MenuRow, MenuSpec},
};
use stencil_ui::{Document, Event, EventKind, Key, NodeId, gfx::Size, ui};

use super::{PRESETS, Request as R};
use crate::{
	link::Request,
	view::{FrontState, Hosts, with_front},
};

/// The mounted Device toolbar panel.
pub struct Panel {
	/// Its root element.
	pub root:    NodeId,
	/// The dimensions menu's button.
	preset:      NodeId,
	/// Its label.
	preset_text: NodeId,
	/// Width field.
	width:       NodeId,
	/// Height field.
	height:      NodeId,
	/// Device pixel ratio field.
	scale:       NodeId,
	/// The touch emulation toggle.
	touch:       NodeId,
	/// The window's own size while another is emulated.
	note:        NodeId,
	/// The model version last rendered.
	seen:        u64,
}

impl Panel {
	/// Mounts the panel into its host.
	pub fn mount(ui: &mut Document, hosts: &Hosts) -> Self {
		let (
			mut preset,
			mut preset_text,
			mut width_host,
			mut height_host,
			mut dpr,
			mut scale_host,
			mut touch,
			mut note,
		) = Default::default();
		let root = ui!(retain ui, hosts.device =>
			<div class="dt-dev" role="toolbar" aria-label={tr!("device.toolbar")}>
				<span class="dt-fill"/>
				<button ref={&mut preset} class="dt-dev-preset" title={tr!("device.dimensions")} aria-label={tr!("device.dimensions")}
					aria-haspopup="menu" on:click={|doc, _| with_front(doc, |doc, dt| presets(doc, dt))}>
					<span ref={&mut preset_text}>{tr!("device.responsive")}</span><i:chev/>
				</button>
				<span ref={&mut width_host}/>
				<span class="dt-dev-x" aria-hidden="true">"×"</span>
				<span ref={&mut height_host}/>
				<span class="dt-sep" aria-hidden="true"/>
				<label ref={&mut dpr} class="dt-dev-dpr">{tr!("device.dpr")}<span ref={&mut scale_host}/></label>
				<span class="dt-sep" aria-hidden="true"/>
				<button ref={&mut touch} class="dt-tool"
					title={tr!(
						"device.touch_tip",
						pinch = stencil_kit::keycap("alt"),
						pan = stencil_kit::named_chord(&["alt", "shift"])
					)}
					aria-label={tr!("device.touch")} aria-pressed="false"
					on:click={|doc, _| with_front(doc, |_, dt| {
						let on = !dt.model().device.touch;
						dt.send(Request::Device(R::Touch(on)));
					})}><i:hand/></button>
				<button class="dt-tool" title={tr!("device.rotate")} aria-label={tr!("device.rotate")}
					on:click={|doc, _| with_front(doc, |_, dt| dt.send(Request::Device(R::Rotate)))}><i:swap/></button>
				<button class="dt-tool" title={tr!("device.reset")} aria-label={tr!("device.reset")}
					on:click={|doc, _| with_front(doc, |_, dt| dt.send(Request::Device(R::Reset)))}><i:revert/></button>
				<span class="dt-fill"/>
				<span ref={&mut note} class="dt-dev-note"/>
			</div>
		);
		let dimension = |ui: &mut Document, host, label| {
			let root = ui.mount_component::<NumberField<()>>(
				host,
				NumberField::<()>::default()
					.label(label)
					.live(false)
					.stepper(false),
			);
			ui.on_action::<NumberAction>(root, |doc, _| {
				with_front(doc, |doc, dt| apply(doc, dt));
				true
			});
			let handle = ui
				.component_state::<NumberField<()>>(root)
				.expect("dimension number field mounted")
				.handle();
			ui.add_class(handle.field.root, "dt-dev-num");
			handle.field.input
		};
		let width = dimension(ui, width_host, tr!("device.width"));
		let height = dimension(ui, height_host, tr!("device.height"));
		let range = FloatRange {
			min:       f64::from(f32::MIN),
			max:       f64::from(f32::MAX),
			step:      0.1,
			precision: 2,
		};
		let scale_root = ui.mount_component::<NumberField<(), FloatNumber>>(
			scale_host,
			NumberField::<()>::float(0.0, range)
				.label(tr!("device.dpr_label"))
				.sm(true)
				.live(false)
				.stepper(false),
		);
		let scale_handle = ui
			.component_state::<NumberField<(), FloatNumber>>(scale_root)
			.expect("dpr number field mounted")
			.handle();
		ui.add_class(scale_handle.field.root, "dt-dev-num");
		let scale = scale_handle.field.input;
		ui.on_action::<NumberAction>(scale_root, move |doc, action| {
			if let NumberAction::Float(value) = action {
				doc.set_input_value(scale, &value.to_string());
				with_front(doc, |doc, dt| apply(doc, dt));
			}
			true
		});
		ui.set_attr(width, "title", tr!("device.width_tip"));
		ui.set_attr(height, "title", tr!("device.height_tip"));
		for field in [width, height, scale] {
			ui.on(field, EventKind::KeyDown, move |doc, ev: &mut Event| {
				with_front(doc, |doc, dt| key(doc, dt, ev, field));
			});
			ui.on(field, EventKind::Blur, |doc, _| with_front(doc, |doc, dt| apply(doc, dt)));
		}
		ui.set_attr(dpr, "title", dpr_title(1.0));
		Self { root, preset, preset_text, width, height, scale, touch, note, seen: u64::MAX }
	}

	/// Renders what the agent published, while the toolbar shows.
	pub(crate) fn render(ui: &mut Document, dt: &mut FrontState) {
		if !dt.view().device {
			return;
		}
		let (version, (Size { w: width, h: height }, scale), original, preset, touch) = {
			let model = &dt.model().device;
			(model.version, model.viewport, model.original, model.preset, model.touch)
		};
		let panel = &mut dt.panels.device;
		if panel.seen == version {
			return;
		}
		panel.seen = version;
		for (field, value) in [(panel.width, width), (panel.height, height), (panel.scale, scale)] {
			ui.sync_input_value(field, None, &number(value));
		}
		let name = preset
			.and_then(|i| PRESETS.get(i))
			.map_or_else(|| tr!("device.responsive"), |p| tr!(p.name_key));
		ui.set_text(panel.preset_text, &name);
		ui.toggle_class(panel.touch, "on", touch);
		ui.set_attr(panel.touch, "aria-pressed", if touch { "true" } else { "false" });
		if let Some(dpr) = ui.closest(panel.scale, ".dt-dev-dpr") {
			ui.set_attr(dpr, "title", dpr_title(scale));
		}
		let note = original
			.filter(|o| *o != (Size::new(width, height), scale))
			.map_or_default(|(Size { w, h }, s)| {
				tr!("device.original_size", width = number(w), height = number(h), scale = number(s))
			});
		ui.set_text(panel.note, &note);
	}
}

/// The DPR field's title: what it does where.
fn dpr_title(scale: f32) -> String {
	tr!("device.dpr_tip", scale = number(scale))
}

/// A side or ratio as the fields show it (`393`, `2.6`).
fn number(v: f32) -> String {
	let r = (v * 100.0).round() / 100.0;
	format!("{r}")
}

/// Sends the fields' size and ratio, when they differ from the viewport.
fn apply(ui: &mut Document, dt: &mut FrontState) {
	let panel = &dt.panels.device;
	let read = |node| ui.input_value(node).trim().parse::<f32>().ok();
	let (width, height, scale) = (read(panel.width), read(panel.height), read(panel.scale));
	let (Size { w, h }, s) = dt.model().device.viewport;
	let width = width.unwrap_or(w);
	let height = height.unwrap_or(h);
	let scale = scale.filter(|v| (v - s).abs() > f32::EPSILON);
	if width.round() != w || height.round() != h || scale.is_some() {
		dt.send(Request::Device(R::Set { width, height, scale }));
	}
	// Bad input goes back to the viewport's values.
	dt.panels.device.seen = u64::MAX;
	Panel::render(ui, dt);
}

/// Enter applies and Escape restores all fields.
fn key(ui: &mut Document, dt: &mut FrontState, ev: &mut Event, _field: NodeId) {
	match ev.key {
		Some(Key::Enter) => {
			ev.prevent();
			ev.stop();
			apply(ui, dt);
		},
		Some(Key::Escape) => {
			ev.prevent();
			ev.stop();
			let (Size { w, h }, s) = dt.model().device.viewport;
			let panel = &dt.panels.device;
			for (field, value) in [(panel.width, w), (panel.height, h), (panel.scale, s)] {
				ui.set_input_value(field, &number(value));
			}
			ui.blur();
		},
		_ => {},
	}
}

/// The dimensions menu: Responsive (the window's own size), then the
/// presets.
fn presets(ui: &mut Document, dt: &mut FrontState) {
	let current = dt.model().device.preset;
	let mut actions: Vec<Rc<dyn Fn(&mut Document, &mut FrontState)>> = Vec::new();
	let mut push = |f: Rc<dyn Fn(&mut Document, &mut FrontState)>| -> String {
		let key = actions.len().to_string();
		actions.push(f);
		key
	};
	let mut items = vec![
		MenuItemSpec::Row(MenuRow {
			key: push(Rc::new(|_, dt| dt.send(Request::Device(R::Reset)))),
			label: tr!("device.responsive").into_owned(),
			detail: Some(tr!("device.window").into_owned()),
			checked: Some(current.is_none()),
			radio: true,
			..Default::default()
		}),
		MenuItemSpec::Separator,
	];
	for (i, p) in PRESETS.iter().enumerate() {
		let width = number(p.width);
		let height = number(p.height);
		let size = if let Some(scale) = p.scale {
			tr!("device.preset_size_scaled", width = width, height = height, scale = number(scale))
		} else {
			tr!("device.preset_size", width = width, height = height)
		};
		items.push(MenuItemSpec::Row(MenuRow {
			key: push(Rc::new(move |_, dt| dt.send(Request::Device(R::Preset(i))))),
			label: tr!(p.name_key).into_owned(),
			detail: Some(size),
			checked: Some(current == Some(i)),
			radio: true,
			..Default::default()
		}));
	}
	let spec =
		MenuSpec { items, label: Some(tr!("device.dimensions").into_owned()), ..Default::default() };
	let anchor = dt.panels.device.preset;
	dt.open_menu_below(ui, spec, actions, anchor);
}
