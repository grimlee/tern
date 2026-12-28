//! Recorder: edit and replay scenario lines, save them as a golden, or
//! direct them as a film. Film controls never change the scenario export.

#[cfg(desktop)]
mod director;

use std::{path::PathBuf, rc::Rc};

use stencil_i18n::tr;
use stencil_icons::Icon;
use stencil_kit::{
	Empty, InlineEdit,
	popup::{MenuItemSpec, MenuRow, MenuSpec},
};
use stencil_ui::{Document, Event, EventKind, Key, NodeId, Tag, ui};

use super::{Request as R, Speed, Status, Step};
use crate::{
	link::{Request, Tab},
	view::{FrontState, Hosts, with_front},
};

/// The mounted Recorder panel.
pub struct Panel {
	/// Its root element.
	pub root:    NodeId,
	/// Start / stop recording.
	record:      NodeId,
	/// Its label.
	record_text: NodeId,
	/// Replay / stop the replay.
	replay:      NodeId,
	/// Its label.
	replay_text: NodeId,
	/// The speed menu's button.
	speed:       NodeId,
	/// Its label.
	speed_text:  NodeId,
	/// The step count.
	count:       NodeId,
	/// The steps.
	list:        NodeId,
	/// Shown without steps.
	empty:       NodeId,
	/// The add-a-step row (last in the list).
	add_row:     NodeId,
	/// The recording's name.
	name:        NodeId,
	/// The file to save to.
	path:        NodeId,
	/// The outcome of copy and save.
	note:        NodeId,
	/// One row per step.
	rows:        Vec<Row>,
	#[cfg(desktop)]
	film:        director::Studio,
	/// The model version last rendered.
	seen:        u64,
	/// The path was typed by hand: the name no longer derives it.
	path_edited: bool,
}

/// A step's row.
struct Row {
	/// `div.dt-rec-step`.
	root:   NodeId,
	/// The line's field.
	line:   NodeId,
	/// The failure message.
	msg:    NodeId,
	/// The line shown.
	shown:  String,
	/// The status shown.
	status: Status,
	#[cfg(desktop)]
	mark:   director::Mark,
}

impl Panel {
	/// Mounts the panel into its host.
	pub fn mount(ui: &mut Document, hosts: &Hosts) -> Self {
		let host = hosts.panel(Tab::Recorder);
		let name = "recording";
		let path = default_path(name).to_string_lossy().into_owned();
		let [
			mut record,
			mut record_text,
			mut replay,
			mut replay_text,
			mut speed,
			mut speed_text,
			mut count,
			mut list,
			mut empty,
			mut add_row,
			mut add,
			mut name_in,
			mut path_in,
			mut note,
		] = [NodeId::default(); 14];
		let [mut actions, mut work, mut footer] = [NodeId::default(); 3];
		let root = ui!(retain ui, host =>
			<div class="dt-rec">
				<div class="dt-toolbar dt-rec-bar" role="toolbar" aria-label={tr!("recorder.toolbar")}>
					<button ref={&mut record} class="dt-rec-btn rec" title={tr!("recorder.start_tooltip", shortcut = stencil_kit::primary_chord("E"))}
						aria-label={tr!("recorder.start")} aria-pressed="false"
						on:click={|doc, _| with_front(doc, |_, dt| toggle_recording(dt))}>
						<span class="dt-rec-dot" aria-hidden="true"/>
						<span ref={&mut record_text}>{tr!("recorder.start")}</span>
					</button>
					<span class="dt-sep" aria-hidden="true"/>
					<button ref={&mut replay} class="dt-rec-btn dt-rec-replay" title={tr!("recorder.replay_tooltip", shortcut = stencil_kit::primary_chord("Enter"))}
						aria-label={tr!("recorder.replay")}
						on:click={|doc, _| with_front(doc, |_, dt| toggle_replay(dt))}>
						<i:play class="play"/><i:stop class="stop"/><span ref={&mut replay_text}>{tr!("recorder.replay")}</span>
					</button>
					<button ref={&mut speed} class="dt-rec-btn" title={tr!("recorder.speed")}
						aria-label={tr!("recorder.speed")} aria-haspopup="menu"
						on:click={|doc, _| with_front(doc, |doc, dt| speed_menu(doc, dt))}>
						<span ref={&mut speed_text}>{tr!("recorder.speed_normal")}</span><i:chev/>
					</button>
					<span class="dt-sep" aria-hidden="true"/>
					<button class="dt-tool" title={tr!("recorder.copy")} aria-label={tr!("recorder.copy")}
						on:click={|doc, _| with_front(doc, |_, dt| dt.send(Request::Recorder(R::Copy)))}><i:copy/></button>
					<button class="dt-tool" title={tr!("recorder.clear")} aria-label={tr!("recorder.clear")}
						on:click={|doc, _| with_front(doc, |_, dt| dt.send(Request::Recorder(R::Clear)))}><i:trash/></button>
					<span class="dt-fill"/>
					<span ref={&mut count} class="dt-rec-count"/>
					<span ref={&mut actions} class="dt-film-actions"/>
				</div>
				<div ref={&mut work} class="dt-rec-work">
					<div ref={&mut list} class="dt-rec-list" role="list" aria-label={tr!("recorder.steps")}>
						<div ref={&mut empty} class="dt-empty dt-rec-empty"/>
						<div ref={&mut add_row} class="dt-rec-step dt-rec-add" role="listitem">
							<span class="n" aria-hidden="true">"+"</span>
							<input ref={&mut add} class="dt-rec-line" placeholder={tr!("recorder.add_hint")}
								aria-label={tr!("recorder.add")} spellcheck="false" autocomplete="off"/>
						</div>
					</div>
				</div>
				<div ref={&mut footer} class="dt-film-footer"/>
				<div class="dt-toolbar dt-rec-save" role="group" aria-label={tr!("recorder.save")}>
					<label class="dt-rec-fld">{tr!("recorder.name")}
						<input ref={&mut name_in} class="dt-rec-in" aria-label={tr!("recorder.recording_name")}
							spellcheck="false" autocomplete="off"/>
					</label>
					<label class="dt-rec-fld path">{tr!("recorder.save_to")}
						<input ref={&mut path_in} class="dt-rec-in" aria-label={tr!("recorder.save_file")}
							spellcheck="false" autocomplete="off"/>
					</label>
					<button class="dt-rec-btn" title={tr!("recorder.save_tooltip")} aria-label={tr!("recorder.save")}
						on:click={|doc, _| with_front(doc, |doc, dt| save(doc, dt))}><i:save/>{tr!("recorder.save")}</button>
					<span ref={&mut note} class="dt-rec-note" role="status"/>
				</div>
			</div>
		);
		Empty::default()
			.body(tr!("recorder.empty"))
			.skin(stencil_kit::EmptySkin { root: "dt-rec-empty", ..Default::default() })
			.mount_into(ui, empty);
		ui.on(add, EventKind::KeyDown, move |doc, ev: &mut Event| {
			if ev.key != Some(Key::Enter) || ev.mods.primary || ev.mods.secondary {
				return;
			}
			ev.prevent();
			ev.stop();
			let line = doc.input_value(add).trim().to_owned();
			if line.is_empty() {
				return;
			}
			doc.set_input_value(add, "");
			with_front(doc, |_, dt| {
				let index = dt.model().recorder.steps.len();
				dt.send(Request::Recorder(R::Insert { index, line: line.clone() }));
			});
		});
		ui.set_input_value(name_in, name);
		ui.set_input_value(path_in, &path);
		ui.on(name_in, EventKind::Input, move |doc, _| {
			with_front(doc, |doc, dt| {
				if !dt.panels.recorder.path_edited {
					let name = doc.input_value(name_in).trim().to_owned();
					doc.set_input_value(path_in, &default_path(&name).to_string_lossy());
				}
			});
		});
		ui.on(path_in, EventKind::Input, |doc, _| {
			with_front(doc, |_, dt| dt.panels.recorder.path_edited = true);
		});
		for field in [name_in, path_in] {
			ui.on(field, EventKind::KeyDown, |doc, ev: &mut Event| {
				if ev.key == Some(Key::Enter) && !ev.mods.primary && !ev.mods.secondary {
					ev.prevent();
					with_front(doc, |doc, dt| save(doc, dt));
				}
			});
		}
		ui.on(root, EventKind::KeyDown, |doc, ev: &mut Event| {
			with_front(doc, |doc, dt| {
				#[cfg(desktop)]
				if dt.panels.recorder.film.editing {
					if ev.key == Some(Key::Escape) {
						ev.prevent();
						ev.stop();
						dt.panels.recorder.toggle_source(doc);
					}
					return;
				}
				keys(dt, ev);
			});
		});
		Self {
			root,
			record,
			record_text,
			replay,
			replay_text,
			speed,
			speed_text,
			count,
			list,
			empty,
			add_row,
			name: name_in,
			path: path_in,
			note,
			rows: Vec::new(),
			#[cfg(desktop)]
			film: director::Studio::mount(ui, root, actions, work, footer),
			seen: u64::MAX,
			path_edited: false,
		}
	}

	/// Renders what the agent published, while the panel shows.
	pub(crate) fn render(ui: &mut Document, dt: &mut FrontState) {
		#[cfg(desktop)]
		dt.panels.recorder.film.refresh(ui);
		if dt.view().tab != Tab::Recorder {
			return;
		}
		let link = Rc::clone(&dt.link);
		let link = link.borrow();
		let model = &link.model.recorder;
		let panel = &mut dt.panels.recorder;
		if panel.seen == model.version {
			return;
		}
		panel.seen = model.version;

		let recording = model.recording;
		ui.toggle_class(panel.record, "on", recording);
		ui.set_attr(panel.record, "aria-pressed", if recording { "true" } else { "false" });
		let (label, title) = if recording {
			(
				tr!("recorder.stop"),
				tr!("recorder.stop_tooltip", shortcut = stencil_kit::primary_chord("E")),
			)
		} else {
			(
				tr!("recorder.start"),
				tr!("recorder.start_tooltip", shortcut = stencil_kit::primary_chord("E")),
			)
		};
		ui.set_text(panel.record_text, &label);
		ui.set_attr(panel.record, "aria-label", label);
		ui.set_attr(panel.record, "title", title);
		let (label, title) = if model.replaying {
			(
				tr!("recorder.stop_replay"),
				tr!("recorder.stop_replay_tooltip", shortcut = stencil_kit::primary_chord("Enter")),
			)
		} else {
			(
				tr!("recorder.replay"),
				tr!("recorder.replay_tooltip", shortcut = stencil_kit::primary_chord("Enter")),
			)
		};
		ui.set_text(panel.replay_text, &label);
		ui.set_attr(panel.replay, "aria-label", label);
		ui.set_attr(panel.replay, "title", title);
		ui.toggle_class(panel.replay, "on", model.replaying);
		ui.toggle_class(panel.replay, "off", model.steps.is_empty());
		ui.set_text(panel.speed_text, &model.speed.label());
		let n = model.steps.len();
		ui.set_text(panel.count, &tr!("recorder.step_count", count = n));
		ui.toggle_class(panel.empty, "gone", n > 0 || recording);
		ui.toggle_class(panel.root, "recording", recording);

		render_note(ui, panel.note, model);
		#[cfg(desktop)]
		panel.film.sync(ui, model, &panel.rows);

		for (i, step) in model.steps.iter().enumerate() {
			if i == panel.rows.len() {
				let row = mount_row(ui, panel.list, panel.add_row, i);
				panel.rows.push(row);
			}
			sync_row(ui, &mut panel.rows[i], step);
		}
		for row in panel.rows.drain(n..) {
			ui.remove(row.root);
		}
		if let Some(i) = model.steps.iter().position(|s| s.status == Status::Running) {
			ui.scroll_into_view(panel.rows[i].root, stencil_ui::ScrollBlock::Nearest);
		}
	}
}

/// Shows the outcome of the last copy or save.
fn render_note(ui: &mut Document, note: NodeId, model: &super::Model) {
	let (text, class) = match (&model.saved, model.copied) {
		(_, true) => (tr!("recorder.copied").into_owned(), "ok"),
		(Some(Ok(path)), _) => (tr!("recorder.saved", path = path.display().to_string()), "ok"),
		(Some(Err(e)), _) => (e.clone(), "bad"),
		(None, false) => (String::new(), ""),
	};
	ui.set_text(note, &text);
	ui.toggle_class(note, "ok", class == "ok");
	ui.toggle_class(note, "bad", class == "bad");
}

/// Mounts step `i`'s row before the add row.
fn mount_row(ui: &mut Document, list: NodeId, before: NodeId, i: usize) -> Row {
	let root = ui.create(Tag::Div);
	ui.insert_before(list, root, Some(before));
	let (mut tools, mut msg) = Default::default();
	ui!(patch ui, root =>
		<div class="dt-rec-step" role="listitem">
			<span class="n" aria-hidden="true">{(i + 1).to_string()}</span>
			<span class="dt-rec-st" aria-hidden="true"><i:play class="st-run"/><i:check class="st-done"/><i:x-circle class="st-bad"/></span>
			<span ref={&mut tools} class="dt-rec-tools">
				<button class="dt-tool sm" title={tr!("recorder.add_wait")} aria-label={tr!("recorder.add_wait")}
					on:click={move |doc, _| {
						with_front(doc, |_, dt| dt.send(Request::Recorder(R::Insert { index: i + 1, line: "wait 500".to_owned() })));
					}}><i:timer/></button>
				<button class="dt-tool sm" title={tr!("recorder.add_shot")} aria-label={tr!("recorder.add_shot")}
					on:click={move |doc, _| {
						with_front(doc, |doc, dt| {
							let line = format!("shot {}-{}", shot_stem(doc, dt), i + 2);
							dt.send(Request::Recorder(R::Insert { index: i + 1, line }));
						});
					}}><i:image/></button>
				<button class="dt-tool sm" title={tr!("recorder.delete_step")} aria-label={tr!("recorder.delete_step")}
					on:click={move |doc, _| with_front(doc, |_, dt| dt.send(Request::Recorder(R::Delete(i))))}><i:x/></button>
			</span>
			<span ref={&mut msg} class="dt-rec-msg" role="alert"/>
		</div>
	);
	let line = InlineEdit::<()>::default()
		.class("dt-rec-line")
		.label(tr!("recorder.step", index = i + 1))
		.focus_on_mount(false)
		.render(ui, root)
		.input;
	ui.on(line, EventKind::KeyDown, move |doc, ev: &mut Event| match ev.key {
		Some(Key::Enter) if !ev.mods.primary && !ev.mods.secondary => {
			ev.prevent();
			ev.stop();
			let value = doc.input_value(line).to_owned();
			with_front(doc, |_, dt| commit(dt, i, &value));
		},
		Some(Key::Escape) => {
			ev.prevent();
			ev.stop();
			with_front(doc, |doc, dt| {
				if let Some(row) = dt.panels.recorder.rows.get(i) {
					let shown = row.shown.clone();
					doc.set_input_value(line, &shown);
				}
			});
		},
		_ => {},
	});
	ui.on(line, EventKind::Blur, move |doc, _| {
		let value = doc.input_value(line).to_owned();
		with_front(doc, |_, dt| commit(dt, i, &value));
	});
	ui.set_attr(line, "autocomplete", "off");
	ui.insert_before(root, line, Some(tools));
	Row {
		root,
		line,
		msg,
		shown: String::new(),
		status: Status::Idle,
		#[cfg(desktop)]
		mark: director::Mark::mount(ui, root, tools, i),
	}
}

/// Brings a recorder row in line with its published step.
fn sync_row(ui: &mut Document, row: &mut Row, step: &Step) {
	ui.sync_input_value(row.line, None, &step.line);
	#[cfg(desktop)]
	row.mark.sync(ui, step);
	if row.shown != step.line {
		row.shown.clone_from(&step.line);
	}
	if row.status != step.status {
		row.status = step.status.clone();
		ui.toggle_class(row.root, "run", step.status == Status::Running);
		ui.toggle_class(row.root, "done", step.status == Status::Done);
		let failed = match &step.status {
			Status::Failed(message) => Some(message.as_str()),
			_ => None,
		};
		ui.toggle_class(row.root, "bad", failed.is_some());
		ui.set_text(row.msg, failed.unwrap_or(""));
		ui.set_attr(
			row.root,
			"aria-current",
			if step.status == Status::Running {
				"step"
			} else {
				"false"
			},
		);
	}
}

/// Sends row `i`'s edited line, when it changed.
fn commit(dt: &mut FrontState, i: usize, value: &str) {
	let line = value.trim().to_owned();
	let Some(row) = dt.panels.recorder.rows.get_mut(i) else {
		return;
	};
	if line == row.shown {
		return;
	}
	line.clone_into(&mut row.shown);
	if line.is_empty() {
		dt.send(Request::Recorder(R::Delete(i)));
	} else {
		dt.send(Request::Recorder(R::Edit { index: i, line }));
	}
}

/// Starts or stops recording.
fn toggle_recording(dt: &mut FrontState) {
	let on = !dt.model().recorder.recording;
	dt.send(Request::Recorder(R::Record(on)));
}

/// Starts or stops the replay.
fn toggle_replay(dt: &mut FrontState) {
	let (replaying, empty) = {
		let model = dt.model();
		(model.recorder.replaying, model.recorder.steps.is_empty())
	};
	if replaying {
		dt.send(Request::Recorder(R::Stop));
	} else if !empty {
		dt.send(Request::Recorder(R::Replay));
	}
}

/// The replay speed menu.
fn speed_menu(ui: &mut Document, dt: &mut FrontState) {
	let current = dt.model().recorder.speed;
	let anchor = dt.panels.recorder.speed;
	choices(
		ui,
		dt,
		anchor,
		tr!("recorder.speed").into_owned(),
		Speed::ALL.map(|s| (s, s.label())),
		current,
		|_, dt, speed| dt.send(Request::Recorder(R::Speed(speed))),
	);
}

/// The same radio menu for speed, film preset and step direction.
fn choices<T: Copy + Eq + 'static>(
	ui: &mut Document,
	dt: &mut FrontState,
	anchor: NodeId,
	label: String,
	options: impl IntoIterator<Item = (T, std::borrow::Cow<'static, str>)>,
	current: T,
	choose: impl Fn(&mut Document, &mut FrontState, T) + Copy + 'static,
) {
	let mut actions: Vec<Rc<dyn Fn(&mut Document, &mut FrontState)>> = Vec::new();
	let mut items = vec![MenuItemSpec::Section { label: label.clone() }];
	for (value, name) in options {
		let key = actions.len().to_string();
		actions.push(Rc::new(move |ui, dt| choose(ui, dt, value)));
		items.push(MenuItemSpec::Row(MenuRow {
			key,
			label: name.into_owned(),
			checked: Some(value == current),
			radio: true,
			..Default::default()
		}));
	}
	let spec = MenuSpec { items, label: Some(label), ..Default::default() };
	dt.open_menu_below(ui, spec, actions, anchor);
}

/// Saves the script to the path field's file.
fn save(ui: &Document, dt: &mut FrontState) {
	let path = ui.input_value(dt.panels.recorder.path).trim().to_owned();
	dt.send(Request::Recorder(R::Save(PathBuf::from(path))));
}

/// The panel's keys: ⌘E records, ⌘⏎ replays, ⇧⌘C copies.
fn keys(dt: &mut FrontState, ev: &mut Event) {
	let cmd = ev.mods.primary;
	if !cmd {
		return;
	}
	match &ev.key {
		Some(Key::Char(c)) if c.eq_ignore_ascii_case(&'e') && !ev.mods.shift => toggle_recording(dt),
		Some(Key::Enter) => toggle_replay(dt),
		_ => return,
	}
	ev.prevent();
	ev.stop();
}

/// The stem of the save file, naming shots added to the steps.
fn shot_stem(ui: &Document, dt: &FrontState) -> String {
	let panel = &dt.panels.recorder;
	let name = ui.input_value(panel.name).trim();
	if name.is_empty() {
		"step".to_owned()
	} else {
		name.replace(char::is_whitespace, "-")
	}
}

/// `<cwd>/goldens/<name>.txt`.
fn default_path(name: &str) -> PathBuf {
	let name = if name.is_empty() { "recording" } else { name };
	std::env::current_dir()
		.unwrap_or_default()
		.join("goldens")
		.join(format!("{name}.txt"))
}
