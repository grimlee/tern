//! The theme picker (Change theme, ⌃⌘T): the looks of one appearance at a time,
//! each with a swatch strip of its colors, filtered by a fuzzy query. It opens
//! on the window's appearance; its Dark | Light switch (or ⇥) picks the other
//! appearance's theme instead, keeping the query.
//!
//! The selected row previews live across the whole window, in its own
//! appearance; ↵ (or a click) keeps it as that appearance's theme, Esc (or a
//! press outside) restores the theme the window shows.
//!
//! [`tint`] applies a theme variant: its tokens go on the root element, at
//! once (a deliberate change cross-fades the whole window from a capture,
//! [`Tern::show_theme`]).

use stencil_color::{Rgb8, Rgba};
use stencil_i18n::tr;
use stencil_kit::{
	AttachedPopover, Empty, Kbd, Listbox, ListboxAction, ListboxHandle, ListboxQuery, ListboxReveal,
	ListboxRow, Popover, PopoverDismiss,
};
use stencil_ui::{Document, Event, Key, NodeId, SheetOrigin, ui};
use tern_icons::Icon;

use super::{Tern, palette};
use crate::themes::Variant;

/// The query input owns its list and the catalog entries in source order.
/// Filtering only changes which of these entries the list shows.
struct PickerBox {
	handle: ListboxHandle,
	rows:   Vec<Choice>,
}

#[derive(Clone, Copy)]
struct Choice {
	index:      usize,
	background: Rgb8,
	foreground: Rgb8,
	swatches:   [Rgb8; 7],
	current:    bool,
}

fn choices(doc: &Document, input: NodeId) -> &PickerBox {
	doc.state::<PickerBox>(input).expect("mounted theme picker")
}

/// The mounted picker and its state.
#[derive(Default)]
pub struct ThemePicker {
	/// `#thm`, the click-away layer; `[hidden]` while closed.
	root:       NodeId,
	/// The dialog card used by light dismissal.
	card:       NodeId,
	/// The `.ck-top` query row.
	top:        NodeId,
	/// The filter field.
	input:      NodeId,
	/// Showing.
	open:       bool,
	/// Where focus was before it opened ([`super::stage::return_focus`]).
	restore:    Option<NodeId>,
	/// Registered dismissal layer.
	popover:    Option<AttachedPopover>,
	/// The theme shown while open (the selected row's).
	preview:    Option<usize>,
	/// The appearance (dark) whose theme the picker picks.
	slot:       bool,
	/// The catalog generation caught up with ([`catalog`]).
	generation: u64,
}

/// Mounts the hidden picker into `<body>`.
pub fn mount(app: &mut Tern) {
	let dark = app.dark_slot();
	let ui = &mut app.ui;
	let body = ui.body();
	let (mut card, mut top, mut slot) = (NodeId::default(), NodeId::default(), NodeId::default());
	let root = ui!(retain ui, body =>
		<div id="thm" class="tn-thm-layer" hidden>
			<div ref={&mut card} class="cmdk tn-thm" role="dialog" aria-label={tr!("stage.theme_picker.themes")}>
				<div ref={&mut top} class="ck-top"/>
				<div ref={&mut slot}/>
				<div class="ck-foot">
					<span><Kbd key="↑"/><Kbd key="↓"/>{tr!("stage.theme_picker.preview")}</span>
					<span><Kbd key="↵"/>{tr!("stage.theme_picker.apply")}</span>
					<span><Kbd key={super::keymap::chord_label("tab")}/>{tr!("stage.theme_picker.switch_appearance")}</span>
					<span class="grow"><Kbd key="esc"/>{tr!("stage.theme_picker.restore")}</span>
				</div>
			</div>
		</div>
	);
	let input = query_row(ui, top, dark);
	let list = ui!(retain ui, slot =>
		<Listbox props={theme_list(input)}
			on:action={move |doc, _, action: &ListboxAction| {
				let (ListboxAction::Select(source) | ListboxAction::Activate(source, _)) = *action;
				let theme = choices(doc, input).rows[source].index;
				let keep = matches!(action, ListboxAction::Activate(..));
				super::defer(doc, move |app| {
					if !app.theme_picker.open {
						return;
					}
					if keep {
						app.theme_picker.preview = Some(theme);
						close(app, true);
					} else {
						preview(app, theme);
					}
				});
				true
			}}/>
	);
	ui.add_class(list, "ck-list");
	ui.set_attr(list, "aria-label", tr!("stage.theme_picker.themes"));
	let handle = *ui
		.component_state::<Listbox>(list)
		.expect("mounted theme list");
	ui.set_state(input, PickerBox { handle, rows: Vec::new() });
	app.theme_picker = ThemePicker { root, card, top, input, ..ThemePicker::default() };
}

/// The dock moves this row between the card and the layer. Patch the row
/// itself, never its parent, so a change of slot keeps the live input.
fn query_row(ui: &mut Document, top: NodeId, dark: bool) -> NodeId {
	let mut input = NodeId::default();
	let checked = |on: bool| if on { "true" } else { "false" };
	ui!(patch ui, top =>
		<div class="ck-top">
			<i:palette/>
			<input ref={&mut input} autocomplete="off" spellcheck="false" placeholder={tr!("stage.theme_picker.filter_themes")}
				aria-label={tr!("stage.theme_picker.filter_themes_2")}
				on:input={|doc, ev| filter(doc, ev)} on:keydown={|doc, ev| keydown(doc, ev)}/>
			<div class="tn-thm-mode" role="radiogroup">
				<button class="tn-thm-opt" class:on={dark} role="radio" aria-checked={checked(dark)}
					aria-label={tr!("stage.theme_picker.dark_theme")} title={tr!("stage.theme_picker.dark_theme")}
					on:pointerdown={|_doc, ev| ev.prevent()}
					on:click={|doc, _| super::defer(doc, |app| switch(app, true))}><i:moon/></button>
				<button class="tn-thm-opt" class:on={!dark} role="radio" aria-checked={checked(!dark)}
					aria-label={tr!("stage.theme_picker.light_theme")} title={tr!("stage.theme_picker.light_theme")}
					on:pointerdown={|_doc, ev| ev.prevent()}
					on:click={|doc, _| super::defer(doc, |app| switch(app, false))}><i:sun/></button>
			</div>
		</div>
	);
	input
}

/// The catalog index of the theme the window shows: the preview while
/// the picker is open, else the preferences gallery's, else the window's
/// appearance's theme.
pub fn shown(app: &Tern) -> usize {
	app.theme_picker
		.preview
		.or_else(|| super::prefs::preview(app))
		.unwrap_or_else(|| app.session.theme(app.dark_slot()))
}

/// The catalog index of the picked appearance's kept theme.
fn saved(app: &Tern) -> usize {
	app.session.theme(app.theme_picker.slot)
}

/// Picks `dark`'s theme instead: redraws the rows under the same query and
/// previews that appearance's kept theme.
fn switch(app: &mut Tern, dark: bool) {
	if !app.theme_picker.open || app.theme_picker.slot == dark {
		return;
	}
	app.theme_picker.slot = dark;
	let current = saved(app);
	list(app);
	highlight(app, current);
	preview(app, current);
}

/// `#thm`, its `.cmdk` card and its `.ck-top` query row.
pub(super) const fn query_parts(app: &Tern) -> (NodeId, NodeId, NodeId) {
	(app.theme_picker.root, app.theme_picker.card, app.theme_picker.top)
}

/// Whether the picker shows.
pub const fn is_open(app: &Tern) -> bool {
	app.theme_picker.open
}

/// Opens the picker on the window's appearance and the theme shown, with an
/// empty filter.
pub fn open(app: &mut Tern) {
	super::menus::close(app);
	palette::close(app);
	let slot = app.dark_slot();
	let current = shown(app);
	let restore = if app.theme_picker.open {
		app.theme_picker.restore
	} else {
		app.ui
			.focused()
			.or_else(|| app.palette.handle.and_then(|handle| handle.opener(&app.ui)))
	};
	let p = &mut app.theme_picker;
	let (root, input) = (p.root, p.input);
	p.open = true;
	p.restore = restore;
	p.preview = Some(current);
	p.slot = slot;
	app.ui.cancel_exit(root);
	app.ui.remove_attr(root, "hidden");
	app.ui.set_input_value(input, "");
	let top = app.theme_picker.top;
	let popover = Popover::new()
		.dismiss(PopoverDismiss::Light { invoker: Some(top) })
		.attach_with(&mut app.ui, app.theme_picker.card, |doc| {
			super::defer(doc, |app| close(app, false));
		});
	app.ui
		.set_layer_key_scope(app.theme_picker.card, stencil_ui::top_layer::KeyScope::Local);
	app.theme_picker.popover = Some(popover);
	list(app);
	highlight(app, current);
	app.ui.focus(input);
}

/// Closes the picker: `keep` saves the previewed look as its appearance's
/// theme, otherwise the window's appearance's theme comes back.
pub fn close(app: &mut Tern, keep: bool) {
	if !app.theme_picker.open {
		return;
	}
	let root = app.theme_picker.root;
	app.theme_picker.open = false;
	if let Some(index) = app.theme_picker.preview.take().filter(|_| keep) {
		app.session.set_theme(index);
	}
	stencil_kit::motion::leave(&mut app.ui, root, move |ui| ui.set_attr(root, "hidden", true));
	if let Some(popover) = app.theme_picker.popover.take() {
		popover.close(&mut app.ui);
	}
	app.ui.blur();
	app.render();
	let restore = app.theme_picker.restore.take();
	super::stage::return_focus(app, restore);
}

/// Previews the look `name` names as if arrowed to (automation;
/// [`crate::themes::Themes::look`], the picked appearance's first),
/// switching to its appearance; `false` when no row shows it.
pub fn preview_named(app: &mut Tern, name: &str) -> bool {
	let themes = &app.session.themes;
	let Some((index, dark)) = themes
		.look(name, app.theme_picker.slot)
		.and_then(|i| Some((i, themes.get(i)?.dark)))
	else {
		return false;
	};
	switch(app, dark);
	if !highlight(app, index) {
		return false;
	}
	preview_selected(app);
	true
}

/// Highlights the row of catalog theme `index`; `false` when no row shows it.
fn highlight(app: &mut Tern, index: usize) -> bool {
	let list = choices(&app.ui, app.theme_picker.input);
	let Some(source) = list.rows.iter().position(|row| row.index == index) else {
		return false;
	};
	list
		.handle
		.select_source(&mut app.ui, source, ListboxReveal::Nearest)
}

/// The previewed theme's id while open (automation state).
pub fn state(app: &Tern) -> Option<String> {
	let p = &app.theme_picker;
	p.open
		.then(|| p.preview.and_then(|i| app.session.themes.get(i)))
		.flatten()
		.map(|t| t.id.clone())
}

/// Catches up with omp's themes changing while Tern runs
/// ([`crate::themes::Themes::generation`]).
///
/// The picker's rows and preview name catalog indices, which may have moved: an
/// open picker redraws, previewing the saved theme again; the preferences
/// gallery drops its preview and rebuilds.
pub fn catalog(app: &mut Tern) {
	let now = app.session.themes.generation();
	if std::mem::replace(&mut app.theme_picker.generation, now) == now {
		return;
	}
	if app.theme_picker.open {
		let current = saved(app);
		app.theme_picker.preview = Some(current);
		list(app);
		highlight(app, current);
	}
	super::prefs::catalog_changed(app);
}

/// The sheet a CSS theme's overlay is registered as.
const OVERLAY: &str = "user-theme.css";

/// Applies `variant` to the window.
///
/// Its tokens go on the root element, and a CSS theme's `sheet` is laid over
/// them (every declaration `!important`; its errors were logged when the
/// catalog read the file), replaced only when it differs from the one shown
/// ([`Tern::overlay`]). Nothing transitions: the change lands at once.
pub fn tint(app: &mut Tern, variant: &Variant, sheet: Option<&str>) {
	let root = app.ui.root();
	let mut style = app.ui.style(root);
	for (name, color) in variant.tokens() {
		style.var(name, Rgba::from(color));
	}
	for (name, color) in variant.omp_tokens() {
		match color {
			Some(color) => style.var(name, Rgba::from(color)),
			None => style.clear_var(name),
		};
	}
	if app.overlay.as_deref() != sheet {
		match sheet {
			Some(css) => {
				app.ui.replace_sheet_in(OVERLAY, css, SheetOrigin::Override);
			},
			None => {
				app.ui.remove_sheet(OVERLAY);
			},
		}
	}
	app.ui.add_class(root, "tn-themed");
}

/// Supply the picked appearance's looks once per opening, slot or catalog
/// change. A blank query follows catalog order (by title).
fn list(app: &mut Tern) {
	let dark = app.theme_picker.slot;
	let current = saved(app);
	let themes = &app.session.themes;
	let input = app.theme_picker.input;
	query_row(&mut app.ui, app.theme_picker.top, dark);
	let list = app
		.ui
		.state_mut::<PickerBox>(input)
		.expect("mounted theme picker");
	list.rows.clear();
	let mut rows = Vec::new();
	for (index, theme) in themes.looks(dark) {
		let choice = Choice {
			index,
			background: theme.variant.background,
			foreground: theme.variant.foreground,
			swatches: theme.variant.swatch(),
			current: index == current,
		};
		rows.push(ListboxRow {
			label: theme.title.clone(),
			key: Some(index as u64),
			revision: stencil_hash::hash((themes.generation(), choice.current)),
			..ListboxRow::default()
		});
		list.rows.push(choice);
	}
	let handle = list.handle;
	let query = app.ui.input_value(input).trim().to_owned();
	handle.set_rows(&mut app.ui, rows, &query);
}

/// The kit retains options by catalog key across changes of query. A fresh
/// query previews its highest-scoring result, not the previous highlight.
fn filter(doc: &mut Document, ev: &mut Event) {
	let handle = choices(doc, ev.current).handle;
	let query = doc.input_value(ev.current).trim().to_owned();
	handle.filter(doc, &query);
	handle.select(doc, Some(0), ListboxReveal::Nearest);
	super::defer(doc, preview_selected);
}

fn theme_list(input: NodeId) -> Listbox {
	Listbox::default()
		.input(input)
		.class("tn-thm-list")
		.row_class("tn-thm-row")
		.matcher(|query, rows| {
			let mut matches: Vec<_> = rows
				.iter()
				.enumerate()
				.filter_map(|(i, row)| row.matches(query).map(|m| (i, m)))
				.collect();
			if !query.is_empty() {
				matches.sort_by(|(a, x), (b, y)| {
					y.score
						.total_cmp(&x.score)
						.then(rows[*a].key.cmp(&rows[*b].key))
				});
			}
			matches
		})
		.empty(move |doc, parent| {
			let query = doc.input_value(input).trim();
			let empty = Empty::default()
				.icon(Icon::Search)
				.title(tr!("stage.theme_picker.no_theme_matches", query = query,))
				.body(tr!("stage.theme_picker.try_a_name_like_nord_dracula_or"))
				.skin(stencil_kit::EmptySkin {
					root: "tn-pl-empty",
					icon: "tn-pl-empty-ic",
					title: "tn-pl-empty-t",
					body: "tn-pl-empty-s",
					..Default::default()
				})
				.mount(doc, parent);
			doc.add_class(empty.root, "ck-empty");
		})
		.row_slot(move |ui, root, index| {
			let choice = choices(ui, input).rows[index];
			let first = ui.children(root).first().copied();
			let strip = ui!(retain ui, root =>
				<span class="tn-sw" aria-hidden="true" style:background-color={Rgba::from(choice.background)}
					style:color={Rgba::from(choice.foreground)}>
					<span class="tn-sw-fg">"Aa"</span>
					for (i, color) in choice.swatches.into_iter().enumerate(), key = i {
						<span class="tn-sw-dot" style:background-color={Rgba::from(color)}/>
					}
				</span>
			);
			if first != Some(strip) {
				ui.insert_before(root, strip, first);
			}
			if choice.current {
				ui!(retain ui, root =>
					<span class="tn-thm-cur" title={tr!("stage.theme_picker.saved_theme")}><i:check/></span>
				);
			}
		})
}

/// Shows the selected row's theme across the window.
fn preview_selected(app: &mut Tern) {
	let list = choices(&app.ui, app.theme_picker.input);
	if let Some(index) = list.handle.selected_source(&app.ui) {
		let theme = list.rows[index].index;
		preview(app, theme);
	}
}

fn preview(app: &mut Tern, theme: usize) {
	if app.theme_picker.preview != Some(theme) {
		app.theme_picker.preview = Some(theme);
		app.render();
	}
}

/// Handles list navigation, preview, dismissal and the focus trap.
fn keydown(doc: &mut Document, ev: &mut Event) {
	let handle = choices(doc, ev.current).handle;
	let query = if doc.input_value(ev.current).is_empty() {
		ListboxQuery::Empty
	} else {
		ListboxQuery::NonEmpty
	};
	if handle.key(doc, ev, query) {
		ev.prevent();
		ev.stop();
		return;
	}
	match ev.key {
		Some(Key::Char('n')) if super::palette::ctrl_key(ev) => {
			let len = handle.len(doc);
			if len > 0 {
				let next = (handle.selected(doc).unwrap_or(0) + 1) % len;
				handle.select(doc, Some(next), ListboxReveal::Nearest);
			}
		},
		Some(Key::Char('p')) if super::palette::ctrl_key(ev) => {
			let len = handle.len(doc);
			if len > 0 {
				let next = (handle.selected(doc).unwrap_or(0) + len - 1) % len;
				handle.select(doc, Some(next), ListboxReveal::Nearest);
			}
		},
		// Tab and Shift+Tab switch the slot (focus stays trapped in the field).
		Some(Key::Tab) => super::defer(doc, |app| {
			let other = !app.theme_picker.slot;
			switch(app, other);
		}),
		Some(Key::Escape) => super::defer(doc, |app| close(app, false)),
		_ => return,
	}
	ev.prevent();
	ev.stop();
}
