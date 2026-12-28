//! Choosers: [`Select`] (a compact button showing the current option that
//! opens the options as a Document-owned popup below it, the current one
//! checked) and [`Combo`] (an editable field with a dropdown of
//! suggestions, for free text with common values: SQL types, collations).
//!
//! Both are retained components (see [`super`]): their live state is
//! Document-owned, on the root, and their handles `Copy`.

use std::{marker::PhantomData, rc::Rc};

use stencil_icons::{AnyIcon, IconSet};
use stencil_textbuf::fuzzy::Match;
use stencil_ui::{
	Document, EventKind, Handle, Key, NodeId, Props, RetainedComponent, Sheet, Tag,
	placement::Side,
	sheet,
	top_layer::{Anchor, AnchorPlacement, InputTrap, LayerTier},
};

use super::{
	Activation, ActivationVia, FieldHandle, Listbox, ListboxAction, ListboxHandle, ListboxQuery,
	ListboxRow, TypeAhead,
	popup::{self, MenuItemSpec, MenuRow, MenuSpec, PopupAction, PopupPlace},
};

/// One choice of a [`Select`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectOption<T> {
	/// What choosing it sets.
	pub value:    T,
	/// Its label (the button shows it while chosen).
	pub label:    String,
	/// Leading icon.
	pub icon:     Option<AnyIcon>,
	/// Trailing detail in the menu (dim): a keycap, a count.
	pub detail:   Option<String>,
	/// Shown but not choosable.
	pub disabled: bool,
}

impl<T> SelectOption<T> {
	/// An option labeled `label`.
	pub fn new(value: T, label: impl Into<String>) -> Self {
		Self { value, label: label.into(), icon: None, detail: None, disabled: false }
	}

	/// Sets the leading icon.
	#[must_use]
	pub fn icon(mut self, icon: impl IconSet) -> Self {
		self.icon = Some(icon.any());
		self
	}

	/// Sets the trailing detail.
	#[must_use]
	pub fn detail(mut self, detail: impl Into<String>) -> Self {
		self.detail = Some(detail.into());
		self
	}

	/// Makes it not choosable.
	#[must_use]
	pub const fn disabled(mut self, disabled: bool) -> Self {
		self.disabled = disabled;
		self
	}
}

/// The [`Select`] component sheet (`:host`/`::part`).
pub const SELECT_SHEET: Sheet = sheet!("kit-select.css", "../../styles/select.css");

/// What a retained [`Select`] answers: the logical id of the chosen option,
/// emitted from the control's root (a host catches it with
/// [`Document::on_action`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelectAction {
	/// The option with this id was chosen.
	Change(String),
}

/// A dropdown chooser: `<button class="sel-btn" aria-haspopup="menu"
/// aria-expanded="…">[icon]<span class="v">Label</span><svg chev/></button>`.
///
/// Click, Space, ⏎, ↓ or ↑ open the options as a Document-owned popup under
/// it, the current one checked and highlighted; letters typed on the closed
/// button choose the next option starting with them (Finder-style), as a
/// native popup button does.
///
/// Retained markup mounts its defaults: `T = String`, so each option is a
/// stable logical id with a label, icon, detail and disabled flag and a
/// choice emits [`SelectAction`] from the root. [`Select::mount_in`] maps
/// typed choices to stable ids; its handle reads the domain value.
#[derive(Props)]
pub struct Select<T: 'static = String> {
	/// Replaces the options.
	options:     Vec<SelectOption<T>>,
	/// Sets the current value.
	value:       Option<T>,
	/// Sets the text shown while nothing is chosen.
	#[prop(into)]
	placeholder: String,
	/// Names the control (`aria-label`) when no form label does.
	#[prop(into)]
	label:       Option<String>,
	/// Compact (26px) variant for toolbars.
	sm:          bool,
	/// Mono labels, for code (SQL types, expressions).
	mono:        bool,
	/// Starts disabled.
	disabled:    bool,
}

impl<T: 'static> Select<T> {
	/// Appends one option.
	#[must_use]
	pub fn option(mut self, value: T, label: impl Into<String>) -> Self {
		self.options.push(SelectOption::new(value, label));
		self
	}
}

/// The renderer's live state, on the select's root: the trigger's slots, the
/// choices keyed by their logical id, and the open menu.
pub struct SelectState {
	/// The trigger's icon slot.
	icon:        NodeId,
	/// Its label text node.
	text:        NodeId,
	/// The choices, keyed by `SelectOption::value`.
	options:     Vec<SelectOption<String>>,
	/// The current choice's id.
	value:       Option<String>,
	/// Shown while nothing is chosen.
	placeholder: String,
	/// The control's accessible name.
	label:       Option<String>,
	/// Mono labels.
	mono:        bool,
	/// The open menu's `.pop` root.
	menu:        Option<NodeId>,
	/// Type-ahead on the closed button.
	typed:       TypeAhead,
}

/// A mounted [`Select`]: its root, whose state it reads.
pub struct SelectHandle<T: 'static = String> {
	/// The `.sel-btn`.
	root:   NodeId,
	/// The domain value type.
	marker: PhantomData<fn() -> T>,
}

impl<T: 'static> Clone for SelectHandle<T> {
	fn clone(&self) -> Self {
		*self
	}
}

impl<T: 'static> Copy for SelectHandle<T> {}

impl<T: 'static> Handle for SelectHandle<T> {
	fn root(&self) -> NodeId {
		self.root
	}
}

/// The domain `T` a generic builder keeps on its own side of a [`Select`]:
/// its typed choices under stable opaque ids, on the control's root beside
/// the renderer's state.
struct TypedSelect<T: 'static> {
	/// The typed choices in display order.
	entries: Vec<TypedChoice<T>>,
	/// The next opaque id to hand out.
	next:    u64,
}

/// One typed choice and its opaque logical id.
struct TypedChoice<T> {
	/// The id the renderer keys this choice by.
	id:     String,
	/// The choice itself.
	option: SelectOption<T>,
}

impl<T: 'static> TypedSelect<T> {
	/// A fresh table: ids `0..n`, one per choice.
	fn new(options: Vec<SelectOption<T>>) -> Self {
		let entries = options
			.into_iter()
			.enumerate()
			.map(|(i, option)| TypedChoice { id: i.to_string(), option })
			.collect::<Vec<_>>();
		let next = entries.len() as u64;
		Self { entries, next }
	}

	/// Replaces the choices, reusing the id of each surviving equal `T` (and
	/// allocating fresh ids for the rest) so a stale id can never resolve to a
	/// different choice.
	fn replace(&mut self, options: Vec<SelectOption<T>>)
	where
		T: PartialEq,
	{
		let mut old: Vec<Option<TypedChoice<T>>> = self.entries.drain(..).map(Some).collect();
		let mut entries = Vec::with_capacity(options.len());
		for option in options {
			let mut reused = None;
			for slot in &mut old {
				if let Some(entry) = slot
					&& entry.option.value == option.value
				{
					reused = Some(entry.id.clone());
					*slot = None;
					break;
				}
			}
			let id = reused.unwrap_or_else(|| {
				let id = self.next.to_string();
				self.next += 1;
				id
			});
			entries.push(TypedChoice { id, option });
		}
		self.entries = entries;
	}

	/// The id of the entry whose value is `value`.
	fn id_of(&self, value: &T) -> Option<&str>
	where
		T: PartialEq,
	{
		self
			.entries
			.iter()
			.find(|e| e.option.value == *value)
			.map(|e| e.id.as_str())
	}

	/// The choice under id `id`.
	fn get(&self, id: &str) -> Option<&SelectOption<T>> {
		self.entries.iter().find(|e| e.id == id).map(|e| &e.option)
	}

	/// The renderer's string-id choices, in display order.
	fn strings(&self) -> Vec<SelectOption<String>> {
		self
			.entries
			.iter()
			.map(|e| SelectOption {
				value:    e.id.clone(),
				label:    e.option.label.clone(),
				icon:     e.option.icon,
				detail:   e.option.detail.clone(),
				disabled: e.option.disabled,
			})
			.collect()
	}
}

/// The trigger's pointer/keyboard bindings.
struct SelectTrigger;
struct SelectKeys;

/// The select a detached options menu answers to, on the menu's root.
#[derive(Clone, Copy)]
struct SelectOwner(NodeId);

impl<T: Clone + PartialEq + 'static> SelectHandle<T> {
	/// The `.sel-btn`.
	pub const fn root(self) -> NodeId {
		self.root
	}

	/// The current value.
	pub fn value(self, doc: &Document) -> Option<T> {
		let id = doc.component_state::<Select>(self.root)?.value.as_deref()?;
		doc.state::<TypedSelect<T>>(self.root)?
			.get(id)
			.map(|o| o.value.clone())
	}

	/// Shows `value` as chosen (no callback runs); `None` shows the
	/// placeholder.
	pub fn set_value(self, doc: &mut Document, value: Option<T>) {
		let id = doc
			.state::<TypedSelect<T>>(self.root)
			.and_then(|t| value.as_ref().and_then(|v| t.id_of(v)).map(str::to_owned));
		Select::set_value(doc, self.root, id);
	}

	/// Replaces the options, keeping the value when it is still present and
	/// keeping each surviving choice's id.
	pub fn set_options(self, doc: &mut Document, options: Vec<SelectOption<T>>) {
		self.close(doc);
		let current = self.value(doc);
		let strings;
		let value;
		{
			let Some(table) = doc.state_mut::<TypedSelect<T>>(self.root) else {
				return;
			};
			table.replace(options);
			strings = table.strings();
			value = current
				.as_ref()
				.and_then(|v| table.id_of(v))
				.map(str::to_owned);
		}
		doc.update_component::<Select, _>(self.root, |_doc, s| {
			s.options = strings;
			s.value = value;
		});
	}

	/// Enables or disables it (closing its menu).
	pub fn set_disabled(self, doc: &mut Document, disabled: bool) {
		Select::set_disabled(doc, self.root, disabled);
	}

	/// Opens the options menu.
	pub fn open(self, doc: &mut Document) {
		show_menu(doc, self.root);
	}

	/// Closes the options menu if open.
	pub fn close(self, doc: &mut Document) {
		hide_menu(doc, self.root);
	}

	/// Whether the options menu is open.
	pub fn is_open(self, doc: &Document) -> bool {
		menu_open(doc, self.root)
	}
}

/// Whether the select at `root` has its options menu open.
fn menu_open(doc: &Document, root: NodeId) -> bool {
	doc.component_state::<Select>(root)
		.and_then(|s| s.menu)
		.is_some_and(|m| popup::menu_is_open(doc, m))
}

/// Opens the options menu under the select at `root`.
fn show_menu(doc: &mut Document, root: NodeId) {
	if doc.has_class(root, "dis") || menu_open(doc, root) {
		return;
	}
	// Own under the noninteractive slot that holds the trigger (never the
	// button itself), so the menu retires with it; refuse a gone or detached
	// slot rather than promoting it to the window.
	let Some(owner) = doc.parent(root) else {
		return;
	};
	let Some(home) = super::popover::overlay_home(doc, super::popover::PopoverOwner::Node(owner))
	else {
		return;
	};
	let Some((options, value, mono, label)) = doc
		.component_state::<Select>(root)
		.map(|s| (s.options.clone(), s.value.clone(), s.mono, s.label.clone()))
	else {
		return;
	};
	let mut items = Vec::with_capacity(options.len());
	let select = value
		.as_ref()
		.and_then(|v| options.iter().position(|o| &o.value == v));
	for (i, o) in options.into_iter().enumerate() {
		let lead = o.icon.map(|icon| {
			let holder = doc.create(Tag::Span);
			super::decorative_icon(doc, icon, holder);
			holder
		});
		items.push(MenuItemSpec::Row(MenuRow {
			key: o.value,
			label: o.label,
			detail: o.detail,
			disabled: o.disabled,
			checked: Some(select == Some(i)),
			radio: true,
			lead,
			..MenuRow::default()
		}));
	}
	let class = if mono { "sel-menu mono" } else { "sel-menu" };
	let spec =
		MenuSpec { items, select, class: Some(class.to_owned()), label, ..MenuSpec::default() };
	let place = PopupPlace {
		owner:   root,
		home:    home.parent,
		tier:    LayerTier::Menu,
		trap:    InputTrap::None,
		place:   Some(AnchorPlacement {
			anchor: Anchor::Node(root),
			prefer: Side::Below,
			gap:    4.0,
			margin: 8.0,
		}),
		invoker: Some(root),
		confine: home.confine,
	};
	let handle = popup::open_menu(doc, place, &spec);
	doc.set_state(handle.root, SelectOwner(root));
	doc.receive_action::<PopupAction>(handle.root, on_popup_action);
	doc.update_component::<Select, _>(root, |_doc, s| s.menu = Some(handle.root));
}

/// Closes the select's options menu if open.
fn hide_menu(doc: &mut Document, root: NodeId) {
	let menu = doc
		.component_state::<Select>(root)
		.and_then(|s| s.menu)
		.filter(|m| doc.contains(*m));
	if let Some(menu) = menu {
		popup::close_menu(doc, menu, None, popup::MenuClose::Notify);
	}
}

/// The menu answers through the select root it records: set the id, emit
/// [`SelectAction`], and clear `menu` when the menu closes.
fn on_popup_action(doc: &mut Document, node: NodeId, action: &PopupAction) -> bool {
	let Some(root) = doc.state::<SelectOwner>(node).map(|o| o.0) else {
		return false;
	};
	match action {
		PopupAction::Menu(id) => {
			if let Some(i) = doc
				.component_state::<Select>(root)
				.and_then(|s| s.options.iter().position(|o| &o.value == id))
			{
				choose(doc, root, i);
			}
			true
		},
		PopupAction::MenuClosed => {
			doc.update_component::<Select, _>(root, |_doc, s| s.menu = None);
			true
		},
		PopupAction::MenuHighlight(..)
		| PopupAction::Confirm
		| PopupAction::Cancel
		| PopupAction::BackdropPressed => false,
	}
}

/// Chooses option `i` of the select at `root` (no-op when it is current or
/// disabled), emitting [`SelectAction`].
fn choose(doc: &mut Document, root: NodeId, i: usize) {
	let changed = doc
		.update_component::<Select, Option<String>>(root, |_doc, s| {
			let o = s.options.get(i).filter(|o| !o.disabled)?;
			if s.value.as_deref() == Some(o.value.as_str()) {
				return None;
			}
			s.value = Some(o.value.clone());
			Some(o.value.clone())
		})
		.flatten();
	if let Some(id) = changed {
		doc.emit(root, SelectAction::Change(id));
	}
}

/// Shows the current choice (or the placeholder) on the trigger at `root`.
fn sync(doc: &mut Document, root: NodeId, state: &SelectState) {
	let current = state
		.value
		.as_ref()
		.and_then(|v| state.options.iter().find(|o| &o.value == v));
	let label = current.map_or(state.placeholder.as_str(), |o| o.label.as_str());
	let glyph = current.and_then(|o| o.icon);
	doc.set_text(state.text, label);
	doc.toggle_class(root, "empty", current.is_none());
	for child in doc.children(state.icon).to_vec() {
		doc.remove(child);
	}
	match glyph {
		Some(glyph) => {
			super::decorative_icon(doc, glyph, state.icon);
			doc.remove_attr(state.icon, "hidden");
		},
		None => doc.set_attr(state.icon, "hidden", true),
	}
	match &state.label {
		Some(label) => doc.set_attr(root, "aria-label", label.clone()),
		None => doc.remove_attr(root, "aria-label"),
	}
	let open = state
		.menu
		.is_some_and(|m| doc.contains(m) && !doc.has_class(m, "closing"));
	doc.set_attr(root, "aria-expanded", if open { "true" } else { "false" });
}

impl RetainedComponent for Select {
	type Action = SelectAction;
	type Props<'a> = Self;
	type State = SelectState;

	const SHEET: Option<(&'static str, &'static Sheet)> = Some(("select", &SELECT_SHEET));

	fn mount(doc: &mut Document, parent: NodeId, props: Self) -> (NodeId, SelectState) {
		let root = doc.create(Tag::Button);
		doc.add_class(root, "sel-btn");
		doc.toggle_class(root, "sm", props.sm);
		doc.toggle_class(root, "mono", props.mono);
		doc.set_attr(root, "aria-haspopup", "menu");
		doc.set_attr(root, "aria-expanded", "false");
		if props.disabled {
			doc.set_attr(root, "disabled", true);
			doc.add_class(root, "dis");
		}
		if let Some(label) = &props.label {
			doc.set_attr(root, "aria-label", label.clone());
		}
		let icon = doc.create(Tag::Span);
		doc.add_class(icon, "sel-ic");
		doc.set_attr(icon, "part", "icon");
		doc.append(root, icon);
		let v = doc.create(Tag::Span);
		doc.add_class(v, "v");
		doc.set_attr(v, "part", "value");
		let text = doc.append_text(v, "");
		doc.append(root, v);
		super::decorative_glyph(doc, |g| g.chev, root);
		doc.append(parent, root);
		doc.bind_event::<SelectTrigger, _>(root, EventKind::Click, move |doc, ev| {
			ev.stop();
			if doc.has_class(root, "dis") {
				return;
			}
			if menu_open(doc, root) {
				hide_menu(doc, root);
			} else {
				show_menu(doc, root);
			}
		});
		doc.bind_event::<SelectKeys, _>(root, EventKind::KeyDown, move |doc, ev| {
			if ev.mods.primary || ev.mods.secondary || ev.mods.alt {
				return;
			}
			match ev.key {
				Some(Key::Down | Key::Up) => {
					ev.prevent();
					show_menu(doc, root);
				},
				Some(Key::Char(c)) => {
					ev.prevent();
					let now = doc.now;
					let found = doc
						.update_component::<Select, Option<usize>>(root, |_doc, s| {
							s.typed.push(c, now);
							let from = s
								.value
								.as_ref()
								.and_then(|v| s.options.iter().position(|o| &o.value == v))
								.unwrap_or_else(|| {
									if s.typed.is_cycle() {
										s.options.len().saturating_sub(1)
									} else {
										0
									}
								});
							let options = &s.options;
							s.typed.find(options.len(), from, |i| {
								if options[i].disabled {
									""
								} else {
									options[i].label.as_str()
								}
							})
						})
						.flatten();
					if let Some(i) = found {
						choose(doc, root, i);
					}
				},
				_ => {},
			}
		});
		let state = SelectState {
			icon,
			text,
			options: props.options,
			value: props.value,
			placeholder: props.placeholder,
			label: props.label,
			mono: props.mono,
			menu: None,
			typed: TypeAhead::new(),
		};
		(root, state)
	}

	fn patch(doc: &mut Document, root: NodeId, state: &mut SelectState, props: Self) {
		if state.menu.is_some()
			&& (props.disabled || props.options != state.options || props.value != state.value)
			&& let Some(menu) = state.menu.take()
		{
			popup::close_menu(doc, menu, None, popup::MenuClose::Silent);
		}
		state.options = props.options;
		state.value = props.value;
		state.placeholder = props.placeholder;
		state.label = props.label;
		state.mono = props.mono;
		doc.toggle_class(root, "sm", props.sm);
		doc.toggle_class(root, "mono", props.mono);
		if props.disabled {
			doc.set_attr(root, "disabled", true);
			doc.add_class(root, "dis");
		} else {
			doc.remove_attr(root, "disabled");
			doc.remove_class(root, "dis");
		}
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut SelectState) {
		sync(doc, root, state);
	}
}

impl Select {
	/// The trigger's current logical id, from the document side.
	pub fn current(doc: &Document, root: NodeId) -> Option<String> {
		doc.component_state::<Self>(root)?.value.clone()
	}

	/// Shows `value` as chosen from the document side (no [`SelectAction`]
	/// runs); `None` shows the placeholder.
	pub fn set_value(doc: &mut Document, root: NodeId, value: Option<String>) {
		doc.update_component::<Self, _>(root, |_doc, s| s.value = value);
	}

	/// Replaces the choices from the document side, keyed by logical id,
	/// keeping the value when its id survives.
	pub fn set_options(doc: &mut Document, root: NodeId, options: Vec<SelectOption<String>>) {
		hide_menu(doc, root);
		doc.update_component::<Self, _>(root, |_doc, s| {
			s.value = s
				.value
				.take()
				.filter(|v| options.iter().any(|o| o.value == *v));
			s.options = options;
		});
	}

	/// Enables or disables the trigger, closing any open menu.
	pub fn set_disabled(doc: &mut Document, root: NodeId, disabled: bool) {
		hide_menu(doc, root);
		if disabled {
			doc.set_attr(root, "disabled", true);
		} else {
			doc.remove_attr(root, "disabled");
		}
		doc.toggle_class(root, "dis", disabled);
	}

	/// Whether the options menu is open.
	pub fn is_open(doc: &Document, root: NodeId) -> bool {
		menu_open(doc, root)
	}

	/// Opens the options menu.
	pub fn open_menu(doc: &mut Document, root: NodeId) {
		show_menu(doc, root);
	}

	/// Closes the options menu if open.
	pub fn close_menu(doc: &mut Document, root: NodeId) {
		hide_menu(doc, root);
	}
}

impl<T: Clone + PartialEq + 'static> Select<T> {
	/// Mounts a typed select under `parent` and returns its [`SelectHandle`].
	pub fn mount_in(self, doc: &mut Document, parent: NodeId) -> SelectHandle<T> {
		let table = TypedSelect::new(self.options);
		let props = Select {
			options:     table.strings(),
			value:       self
				.value
				.as_ref()
				.and_then(|v| table.id_of(v))
				.map(str::to_owned),
			placeholder: self.placeholder,
			label:       self.label,
			sm:          self.sm,
			mono:        self.mono,
			disabled:    self.disabled,
		};
		let root = doc.mount_component::<Select>(parent, props);
		doc.set_state(root, table);
		SelectHandle { root, marker: PhantomData }
	}
}

/// A choice displayed by a host-controlled select.
pub trait SelectViewOption {
	/// Choice value.
	fn value(&self) -> &str;
	/// Visible label.
	fn label(&self) -> &str;
	/// Optional trailing detail.
	fn detail(&self) -> Option<&str>;
	/// Section heading.
	fn group(&self) -> Option<&str>;
	/// Whether the choice cannot be selected.
	fn disabled(&self) -> bool;
}

/// Icon slots in a host-controlled select.
pub enum SelectViewIcon {
	/// Search indicator.
	Search,
	/// Selection indicator.
	Check,
	/// Trigger chevron.
	Chevron,
	/// Leading icon of the choice at this index.
	Option(usize),
}

/// A select whose state, events and placement are controlled by its host.
///
/// The host supplies icon and label slots and may redraw the trigger and menu
/// independently. The menu remains a child of the host's chosen container.
pub struct SelectView<'a, O> {
	/// Available choices, already filtered by the host.
	pub options:     &'a [O],
	/// Current value.
	pub value:       Option<&'a str>,
	/// Highlighted value.
	pub active:      Option<&'a str>,
	/// Quiet trigger; the current option on the neutral plate.
	pub quiet:       bool,
	/// Compact trigger.
	pub small:       bool,
	/// Whether searching is enabled.
	pub search:      bool,
	/// Whether the menu is open.
	pub open:        bool,
	/// Visible label before the value.
	pub label:       &'a str,
	/// Accessible name.
	pub name:        Option<&'a str>,
	/// Trigger and search placeholder.
	pub placeholder: &'a str,
	/// Disabled reason; an empty reason disables without a tooltip.
	pub disabled:    Option<&'a str>,
	/// Search query.
	pub query:       &'a str,
	/// Search caret byte offset, on a character boundary.
	pub cursor:      usize,
	/// Total number of choices before filtering.
	pub total:       Option<usize>,
	/// Empty menu message, or an empty string for the default.
	pub empty:       &'a str,
}

impl<O: SelectViewOption> SelectView<'_, O> {
	/// Draws the controlled trigger, using `icon` for its visual slots.
	pub fn trigger(
		&self,
		ui: &mut Document,
		btn: NodeId,
		icon: &impl Fn(&mut Document, NodeId, SelectViewIcon) -> Option<NodeId>,
	) {
		let searching = self.search && !self.quiet && self.open;
		ui.add_class(btn, "sf-select-btn");
		ui.toggle_class(btn, "sel-btn", !self.quiet);
		ui.toggle_class(btn, "sm", self.small && !self.quiet);
		ui.toggle_class(btn, "searching", searching);
		ui.set_attr(btn, "role", "combobox");
		ui.set_attr(btn, "aria-haspopup", "listbox");
		ui.set_attr(btn, "aria-expanded", if self.open { "true" } else { "false" });
		if let Some(name) = self.name {
			ui.set_attr(btn, "aria-label", name.to_owned());
		} else {
			ui.remove_attr(btn, "aria-label");
		}
		if let Some(reason) = self.disabled {
			ui.set_attr(btn, "aria-disabled", "true");
			if reason.is_empty() {
				ui.remove_attr(btn, "title");
			} else {
				ui.set_attr(btn, "title", reason.to_owned());
			}
		} else {
			ui.remove_attr(btn, "aria-disabled");
			ui.remove_attr(btn, "title");
		}
		for child in ui.children(btn).to_vec() {
			ui.remove(child);
		}
		if searching {
			ui.remove_class(btn, "empty");
			self.search_line(ui, btn, icon);
			return;
		}
		let current = self
			.value
			.and_then(|v| self.options.iter().position(|o| o.value() == v));
		if let Some(i) = current {
			let slot = select_view_add(ui, btn, Tag::Span, "sf-select-ic");
			if icon(ui, slot, SelectViewIcon::Option(i)).is_none() {
				ui.remove(slot);
			}
		}
		if !self.label.is_empty() {
			let label = select_view_add(ui, btn, Tag::Span, "sf-select-label");
			ui.append_text(label, self.label);
		}
		let value = select_view_add(ui, btn, Tag::Span, "sf-select-v v");
		if let Some(text) = current.map(|i| self.options[i].label()).or(self.value) {
			ui.append_text(value, text);
		} else {
			ui.add_class(value, "ph");
			ui.append_text(
				value,
				&if self.placeholder.is_empty() {
					stencil_i18n::tr!("select.prompt")
				} else {
					std::borrow::Cow::Borrowed(self.placeholder)
				},
			);
		}
		ui.toggle_class(btn, "empty", self.value.is_none());
		if let Some(chevron) = icon(ui, btn, SelectViewIcon::Chevron) {
			ui.add_class(chevron, "sf-select-chev");
		}
	}

	/// Draws the controlled menu with host-provided icon and label slots.
	pub fn menu(
		&self,
		ui: &mut Document,
		menu: NodeId,
		icon: &impl Fn(&mut Document, NodeId, SelectViewIcon) -> Option<NodeId>,
		label: &impl Fn(&mut Document, NodeId, &str, &str),
	) {
		if self.search && self.quiet {
			let find = select_view_add(ui, menu, Tag::Div, "sf-select-find");
			self.search_line(ui, find, icon);
		}
		let rows = select_view_add(ui, menu, Tag::Div, "sf-select-rows");
		if self.options.is_empty() {
			let empty = select_view_add(ui, rows, Tag::Div, "sf-select-empty");
			let text = if !self.empty.is_empty() {
				std::borrow::Cow::Borrowed(self.empty)
			} else if self.search && !self.query.is_empty() {
				stencil_i18n::tr!("search.no_matches")
			} else {
				stencil_i18n::tr!("select.no_options")
			};
			ui.append_text(empty, &text);
			return;
		}
		let mut group = None;
		for (i, option) in self.options.iter().enumerate() {
			if let Some(g) = option.group()
				&& group != Some(g)
			{
				let head = select_view_add(ui, rows, Tag::Div, "mi-sec sf-select-group");
				ui.set_attr(head, "role", "presentation");
				ui.append_text(head, g);
			}
			group = option.group();
			let on = self.value == Some(option.value());
			let row = select_view_add(ui, rows, Tag::Div, "mi sf-select-opt");
			ui.set_attr(row, "role", "option");
			ui.set_attr(row, "data-i", i.to_string());
			ui.set_attr(row, "aria-selected", if on { "true" } else { "false" });
			ui.toggle_class(row, "cur", on);
			ui.toggle_class(row, "sel", self.active == Some(option.value()));
			ui.toggle_class(row, "dis", option.disabled());
			if option.disabled() {
				ui.set_attr(row, "aria-disabled", "true");
			}
			if !self.quiet {
				let check = select_view_add(ui, row, Tag::Span, "mi-ck");
				ui.set_attr(check, "aria-hidden", "true");
				if on {
					icon(ui, check, SelectViewIcon::Check);
				}
			}
			let slot = select_view_add(ui, row, Tag::Span, "sf-select-ic");
			if icon(ui, slot, SelectViewIcon::Option(i)).is_none() {
				ui.remove(slot);
			}
			let text = select_view_add(ui, row, Tag::Span, "sf-select-text");
			label(ui, text, option.label(), if self.search { self.query } else { "" });
			if let Some(detail) = option.detail() {
				let sub = select_view_add(ui, row, Tag::Span, "sub");
				ui.append_text(sub, detail);
			}
		}
	}

	fn search_line(
		&self,
		ui: &mut Document,
		parent: NodeId,
		icon: &impl Fn(&mut Document, NodeId, SelectViewIcon) -> Option<NodeId>,
	) {
		let lead = select_view_add(ui, parent, Tag::Span, "sf-select-find-ic");
		ui.set_attr(lead, "aria-hidden", "true");
		icon(ui, lead, SelectViewIcon::Search);
		let field = select_view_add(ui, parent, Tag::Span, "sf-select-field");
		if self.query.is_empty() {
			select_view_add(ui, field, Tag::Span, "sf-select-caret");
			let ph = select_view_add(ui, field, Tag::Span, "sf-select-ph");
			ui.append_text(
				ph,
				&if self.placeholder.is_empty() {
					stencil_i18n::tr!("search.prompt")
				} else {
					std::borrow::Cow::Borrowed(self.placeholder)
				},
			);
			return;
		}
		let (before, after) = self.query.split_at(self.cursor);
		if !before.is_empty() {
			let q = select_view_add(ui, field, Tag::Span, "sf-select-q");
			ui.append_text(q, before);
		}
		select_view_add(ui, field, Tag::Span, "sf-select-caret");
		if !after.is_empty() {
			let q = select_view_add(ui, field, Tag::Span, "sf-select-q");
			ui.append_text(q, after);
		}
		let n = self.options.len();
		let count = match self.total {
			Some(total) if total != n => format!("{n} of {total}"),
			_ => n.to_string(),
		};
		let count_el = select_view_add(ui, parent, Tag::Span, "sf-select-count");
		ui.append_text(count_el, &count);
	}
}

/// Appends a controlled select element.
fn select_view_add(ui: &mut Document, parent: NodeId, tag: Tag, classes: &str) -> NodeId {
	let node = ui.create(tag);
	for class in classes.split_whitespace() {
		ui.add_class(node, class);
	}
	ui.append(parent, node);
	node
}

/// Draws the first whole-query match, or fuzzy hits, in `mark.sf-mark`.
pub fn controlled_select_marked(ui: &mut Document, parent: NodeId, text: &str, query: &str) {
	let lower = |c: char| stencil_i18n::search_lowercase(c).next().unwrap_or(c);
	let query = query.trim();
	let needle: Vec<char> = query.chars().map(lower).collect();
	if needle.is_empty() {
		ui.append_text(parent, text);
		return;
	}
	let chars: Vec<char> = text.chars().map(lower).collect();
	let hits: Vec<usize> = if let Some(at) = chars.windows(needle.len()).position(|w| w == needle) {
		(at..at + needle.len()).collect()
	} else {
		stencil_textbuf::fuzzy::fuzzy(query, text).map_or_else(Vec::new, |m| m.hits)
	};
	if hits.is_empty() {
		ui.append_text(parent, text);
		return;
	}
	let bytes: Vec<_> = text
		.char_indices()
		.map(|(i, _)| i)
		.chain(std::iter::once(text.len()))
		.collect();
	let mut at = 0;
	let mut i = 0;
	while i < hits.len() {
		let start = hits[i];
		let mut end = start + 1;
		i += 1;
		while i < hits.len() && hits[i] == end {
			end += 1;
			i += 1;
		}
		if start >= chars.len() || end > chars.len() || start < at {
			continue;
		}
		if start > at {
			ui.append_text(parent, &text[bytes[at]..bytes[start]]);
		}
		let mark = select_view_add(ui, parent, Tag::Mark, "sf-mark");
		ui.append_text(mark, &text[bytes[start]..bytes[end]]);
		at = end;
	}
	if at < chars.len() {
		ui.append_text(parent, &text[bytes[at]..]);
	}
}

/// An owned option for a pointer-controlled select.
#[derive(Clone, Default)]
pub struct ControlledSelectOption {
	/// Wire value.
	pub value:    String,
	/// Display label.
	pub label:    String,
	/// Trailing detail.
	pub detail:   Option<String>,
	/// Section heading.
	pub group:    Option<String>,
	/// Whether this option cannot be chosen.
	pub disabled: bool,
}

impl SelectViewOption for ControlledSelectOption {
	fn value(&self) -> &str {
		&self.value
	}

	fn label(&self) -> &str {
		&self.label
	}

	fn detail(&self) -> Option<&str> {
		self.detail.as_deref()
	}

	fn group(&self) -> Option<&str> {
		self.group.as_deref()
	}

	fn disabled(&self) -> bool {
		self.disabled
	}
}

/// Host-supplied state of a pointer-controlled select.
#[derive(Clone, Default)]
pub struct ControlledSelectState {
	/// Filtered options in display order.
	pub options:     Vec<ControlledSelectOption>,
	/// Selected value.
	pub value:       Option<String>,
	/// Highlighted value.
	pub active:      Option<String>,
	/// Quiet variant.
	pub quiet:       bool,
	/// Compact variant.
	pub small:       bool,
	/// Search presentation.
	pub search:      bool,
	/// Whether the menu is open.
	pub open:        bool,
	/// Visible prefix label.
	pub label:       String,
	/// Accessible name.
	pub name:        Option<String>,
	/// Placeholder.
	pub placeholder: String,
	/// Disabled reason, including an empty reason.
	pub disabled:    Option<String>,
	/// Search text.
	pub query:       String,
	/// Search caret byte offset.
	pub cursor:      usize,
	/// Unfiltered count.
	pub total:       Option<usize>,
	/// Empty message.
	pub empty:       String,
}

/// Intent emitted by a pointer-controlled select.
pub enum ControlledSelectIntent {
	/// A different option was chosen.
	Change(String),
	/// The menu was opened or closed.
	Toggle(bool),
}

type ControlledIcon = Rc<dyn Fn(&mut Document, NodeId, SelectViewIcon) -> Option<NodeId>>;
type ControlledLabel = Rc<dyn Fn(&mut Document, NodeId, &str, &str)>;
type ControlledIntent = Rc<dyn Fn(&mut Document, ControlledSelectIntent)>;
type ControlledEnabled = Rc<dyn Fn() -> bool>;

/// The value a host last set on a controlled select (which may be no value).
#[derive(Clone, Debug, PartialEq, Eq)]
enum HostValue {
	/// The host has not set a value yet.
	Unset,
	/// The host's last value.
	Set(Option<String>),
}

struct ControlledSelectInner {
	root:       NodeId,
	button:     NodeId,
	menu:       Option<NodeId>,
	state:      ControlledSelectState,
	host_value: HostValue,
	host_open:  Option<bool>,
	icon:       ControlledIcon,
	label:      ControlledLabel,
	intent:     ControlledIntent,
	enabled:    ControlledEnabled,
	reveal:     bool,
}

/// A pointer-only select whose host supplies data and receives user intent.
///
/// Programmatic updates never emit callbacks. Pointer interactions
/// optimistically update the presentation until the next host update.
pub struct ControlledSelect<A: 'static = ()> {
	inner:   Rc<std::cell::RefCell<ControlledSelectInner>>,
	_marker: PhantomData<fn() -> A>,
}

impl<A: 'static> Clone for ControlledSelect<A> {
	fn clone(&self) -> Self {
		Self { inner: Rc::clone(&self.inner), _marker: PhantomData }
	}
}

impl<A: 'static> ControlledSelect<A> {
	/// Mounts into an existing root, with icon and text-rendering slots.
	pub fn mount(
		doc: &mut Document,
		root: NodeId,
		icon: impl Fn(&mut Document, NodeId, SelectViewIcon) -> Option<NodeId> + 'static,
		label: impl Fn(&mut Document, NodeId, &str, &str) + 'static,
		enabled: impl Fn() -> bool + 'static,
		intent: impl Fn(&mut Document, ControlledSelectIntent) + 'static,
	) -> Self {
		doc.add_class(root, "kit-controlled-select");
		let button = doc.create(Tag::Button);
		doc.append(root, button);
		let this = Self {
			inner:   Rc::new(std::cell::RefCell::new(ControlledSelectInner {
				root,
				button,
				menu: None,
				state: ControlledSelectState::default(),
				host_value: HostValue::Unset,
				host_open: None,
				icon: Rc::new(icon),
				label: Rc::new(label),
				enabled: Rc::new(enabled),
				intent: Rc::new(intent),
				reveal: false,
			})),
			_marker: PhantomData,
		};
		doc.on(root, EventKind::PointerDown, |_, ev| {
			if ev.button == stencil_ui::PointerButton::Primary {
				ev.keep_focus();
			}
		});
		let handle = this.clone();
		doc.on(root, EventKind::Click, move |doc, ev| {
			ev.stop();
			let inner = handle.inner.borrow();
			if !(inner.enabled)() || inner.state.disabled.is_some() {
				return;
			}
			let mut on_button = false;
			let mut row = None;
			for node in doc.inclusive_ancestors(ev.target) {
				if node == inner.root {
					break;
				}
				if node == inner.button {
					on_button = true;
					break;
				}
				if doc.has_class(node, "sf-select-opt") {
					row = doc
						.attr(node, "data-i")
						.and_then(|v| v.text())
						.and_then(|v| v.parse::<usize>().ok());
					break;
				}
			}
			let mut intents = Vec::new();
			if on_button {
				if inner.state.search && !inner.state.quiet && inner.state.open {
					return;
				}
				intents.push(ControlledSelectIntent::Toggle(!inner.state.open));
			} else if let Some(option) = row
				.and_then(|i| inner.state.options.get(i))
				.filter(|o| !o.disabled)
			{
				if inner.state.value.as_deref() != Some(option.value.as_str()) {
					intents.push(ControlledSelectIntent::Change(option.value.clone()));
				}
				intents.push(ControlledSelectIntent::Toggle(false));
			}
			drop(inner);
			if intents.is_empty() {
				return;
			}
			{
				let mut inner = handle.inner.borrow_mut();
				for intent in &intents {
					match intent {
						ControlledSelectIntent::Change(value) => inner.state.value = Some(value.clone()),
						ControlledSelectIntent::Toggle(open) => inner.state.open = *open,
					}
				}
			}
			handle.draw(doc);
			let callback = Rc::clone(&handle.inner.borrow().intent);
			for intent in intents {
				callback(doc, intent);
			}
		});
		this
	}

	/// Updates host state without reporting an intent. Unchanged value and open
	/// props retain optimistic pointer changes until the host changes them.
	pub fn update(&self, doc: &mut Document, mut state: ControlledSelectState) {
		let mut inner = self.inner.borrow_mut();
		if matches!(&inner.host_value, HostValue::Set(value) if *value == state.value) {
			state.value.clone_from(&inner.state.value);
		} else {
			inner.host_value = HostValue::Set(state.value.clone());
		}
		if inner.host_open == Some(state.open) {
			state.open = inner.state.open;
		} else {
			inner.host_open = Some(state.open);
		}
		inner.state = state;
		drop(inner);
		self.draw(doc);
	}

	fn draw(&self, doc: &mut Document) {
		let mut inner = self.inner.borrow_mut();
		let root = inner.root;
		let open = inner.state.open && inner.state.disabled.is_none();
		doc.set_attr(root, "data-variant", if inner.state.quiet { "quiet" } else { "field" });
		doc.set_attr(root, "data-size", if inner.state.small { "sm" } else { "md" });
		doc.toggle_class(root, "open", open);
		doc.toggle_class(root, "search", inner.state.search);
		doc.toggle_class(root, "disabled", inner.state.disabled.is_some());
		let s = &inner.state;
		let active = s
			.active
			.as_deref()
			.filter(|a| s.options.iter().any(|o| o.value == *a))
			.or(s.value.as_deref());
		let mut cursor = s.cursor.min(s.query.len());
		while !s.query.is_char_boundary(cursor) {
			cursor -= 1;
		}
		let view = SelectView {
			options: &s.options,
			value: s.value.as_deref(),
			active,
			quiet: s.quiet,
			small: s.small,
			search: s.search,
			open,
			label: &s.label,
			name: s.name.as_deref(),
			placeholder: &s.placeholder,
			disabled: s.disabled.as_deref(),
			query: &s.query,
			cursor,
			total: s.total,
			empty: &s.empty,
		};
		view.trigger(doc, inner.button, &|doc, parent, icon| (inner.icon)(doc, parent, icon));
		if !open {
			if let Some(menu) = inner.menu.take()
				&& doc.contains(menu)
				&& !doc.is_exiting(menu)
			{
				doc.retire_top_layer(menu);
				crate::motion::leave(doc, menu, move |doc| {
					if doc.contains(menu) {
						doc.remove(menu);
					}
				});
			}
			return;
		}
		let menu = if let Some(menu) = inner.menu.filter(|m| doc.contains(*m)) {
			menu
		} else {
			let menu = select_view_add(doc, root, Tag::Div, "pop sel-menu sf-select-menu");
			doc.set_attr(menu, "role", "listbox");
			doc.show_top_layer(
				menu,
				stencil_ui::top_layer::LayerTier::Menu,
				stencil_ui::top_layer::InputTrap::None,
			);
			doc.observe_layer_anchor(menu, |doc, node, p| {
				doc.toggle_class(node, "up", p.side == stencil_ui::placement::Side::Above);
				doc.toggle_class(node, "end", p.bounds.x < p.reference.x);
			});
			menu
		};
		if let Some(name) = s.name.as_deref() {
			doc.set_attr(menu, "aria-label", name.to_owned());
		} else {
			doc.remove_attr(menu, "aria-label");
		}
		for child in doc.children(menu).to_vec() {
			doc.remove(child);
		}
		view.menu(
			doc,
			menu,
			&|doc, parent, icon| (inner.icon)(doc, parent, icon),
			&|doc, parent, text, query| (inner.label)(doc, parent, text, query),
		);
		let button = inner.button;
		inner.menu = Some(menu);
		inner.reveal = true;
		drop(inner);
		let handle = self.clone();
		doc.set_layer_light_dismiss(menu, Some(button));
		doc.on_layer_dismiss(menu, move |doc| {
			let mut inner = handle.inner.borrow_mut();
			if !(inner.enabled)() || !inner.state.open {
				return;
			}
			inner.state.open = false;
			let callback = Rc::clone(&inner.intent);
			drop(inner);
			handle.draw(doc);
			callback(doc, ControlledSelectIntent::Toggle(false));
		});
	}

	/// Fits the open menu inside `bounds`, then reveals the highlighted row.
	pub fn fit(&self, doc: &mut Document, bounds: NodeId, zoom: f32) {
		let mut inner = self.inner.borrow_mut();
		let Some(menu) = inner.menu.filter(|m| doc.contains(*m)) else {
			return;
		};
		use stencil_ui::top_layer::{Anchor, AnchorPlacement, AnchorSizing};
		doc.set_layer_anchor_sizing(
			menu,
			Some(AnchorPlacement {
				anchor: Anchor::Node(inner.button),
				prefer: stencil_ui::placement::Side::Below,
				gap:    4.0 * zoom,
				margin: 0.0,
			}),
			AnchorSizing::Within(bounds),
		);
		if std::mem::take(&mut inner.reveal) {
			let mut stack = vec![menu];
			while let Some(node) = stack.pop() {
				if node != menu && doc.has_class(node, "sel") {
					doc.scroll_into_view(node, stencil_ui::ScrollBlock::Nearest);
					break;
				}
				stack.extend(doc.children(node).iter().rev().copied());
			}
		}
	}
}

/// A user edit to a [`Combo`], emitted from its root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComboAction {
	/// The user typed free text or picked a suggestion.
	Change(String),
}

/// An editable field with a list of common values. Typing filters the list;
/// the drop button opens all suggestions without moving focus out of the field.
#[derive(Props)]
pub struct Combo {
	/// The field's look.
	#[prop(skip)]
	field:       super::TextField,
	/// Sets the suggestions.
	suggestions: Vec<String>,
}

impl Combo {
	/// Sets the initial text.
	#[must_use]
	pub fn value(mut self, value: impl Into<String>) -> Self {
		self.field = self.field.value(value);
		self
	}

	/// Sets the placeholder.
	#[must_use]
	pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
		self.field = self.field.placeholder(placeholder);
		self
	}

	/// Names the field when no form label does.
	#[must_use]
	pub fn label(mut self, label: impl Into<String>) -> Self {
		self.field = self.field.label(label);
		self
	}

	/// Mono text.
	#[must_use]
	pub fn mono(mut self, mono: bool) -> Self {
		self.field = self.field.mono(mono);
		self
	}

	/// Compact (26px) variant.
	#[must_use]
	pub fn sm(mut self, sm: bool) -> Self {
		self.field = self.field.sm(sm);
		self
	}

	/// Starts disabled.
	#[must_use]
	pub fn disabled(mut self, disabled: bool) -> Self {
		self.field = self.field.disabled(disabled);
		self
	}
}

/// A [`Combo`]'s live state, on its field's root.
pub struct ComboState {
	/// The field.
	text:        super::TextFieldState,
	/// The open list.
	list:        Option<ListboxHandle>,
	/// The suggestions.
	suggestions: Vec<String>,
}

/// The private binding sites of a combo's field, drop button and suggestion
/// list.
struct ComboDrop;
struct ComboKeys;
struct ComboDismiss;

/// A mounted [`Combo`]: its field, whose root holds the state.
#[derive(Clone, Copy)]
pub struct ComboHandle {
	/// The field.
	field: FieldHandle,
}

impl Handle for ComboHandle {
	fn root(&self) -> NodeId {
		self.field.root
	}
}

impl ComboHandle {
	/// The field (value, invalid state, focus).
	pub const fn field(self) -> FieldHandle {
		self.field
	}

	/// The text.
	pub fn value(self, doc: &Document) -> String {
		self.field.value(doc)
	}

	/// Replaces the text (no callback runs).
	pub fn set_value(self, doc: &mut Document, value: &str) {
		self.field.set_value(doc, value);
		close_list(doc, self.field.root);
	}

	/// Replaces the suggestions.
	pub fn set_suggestions(self, doc: &mut Document, suggestions: Vec<String>) {
		doc.update_component::<Combo, _>(self.field.root, |doc, s| {
			s.close(doc);
			s.suggestions = suggestions;
		});
	}

	/// Whether the suggestion list is open.
	pub fn is_open(self, doc: &Document) -> bool {
		doc.component_state::<Combo>(self.field.root)
			.is_some_and(|s| s.list.is_some())
	}
}

impl ComboState {
	fn close(&mut self, doc: &mut Document) {
		let Some(list) = self.list.take() else {
			return;
		};
		let field = self.text.field();
		doc.retire_top_layer(list.root);
		crate::motion::leave(doc, list.root, move |doc| {
			if doc.contains(list.root) {
				doc.remove(list.root);
			}
		});
		doc.set_attr(field.input, "aria-expanded", "false");
		doc.remove_attr(field.input, "aria-controls");
		doc.remove_attr(field.input, "aria-activedescendant");
		doc.remove_class(field.root, "open");
	}
}

fn close_list(doc: &mut Document, root: NodeId) {
	doc.update_component::<Combo, _>(root, |doc, s| s.close(doc));
}

/// The key a combo compares typed text and labels by: ASCII case-insensitive,
/// except in Turkish, where dotted and dotless I also fold together.
fn combo_key(text: &str) -> String {
	if stencil_i18n::active_locale().language() == "tr" {
		stencil_i18n::search_key(text)
	} else {
		text.to_ascii_lowercase()
	}
}

/// An exact value opens the full list of alternatives. Otherwise prefer
/// prefixes, preserving source order within each group of matches.
fn suggest(query: &str, rows: &[ListboxRow]) -> Vec<(usize, Match)> {
	let query = combo_key(query);
	let mut matches = Vec::new();
	let mut infixes = Vec::new();
	for (i, row) in rows.iter().enumerate() {
		let label = combo_key(&row.label);
		if query.is_empty() || label == query {
			return (0..rows.len()).map(|i| (i, Match::default())).collect();
		}
		match label.find(&query) {
			Some(0) => matches.push((i, Match::default())),
			Some(_) => infixes.push(i),
			None => {},
		}
	}
	matches.extend(infixes.into_iter().map(|i| (i, Match::default())));
	matches
}

/// Opens or refreshes the suggestions. The list is promoted in place so
/// removing the field also removes its popup and all of its bindings.
fn show_list(doc: &mut Document, root: NodeId, query: &str) {
	let Some(s) = doc.component_state::<Combo>(root) else {
		return;
	};
	let field = s.text.field();
	if let Some(list) = s.list {
		list.clear_selection(doc);
		list.filter(doc, query);
		if list.len(doc) == 0 {
			close_list(doc, root);
		}
		return;
	}
	let needle = combo_key(query);
	if s.suggestions.is_empty()
		|| doc.has_class(root, "dis")
		|| (!query.is_empty()
			&& !s
				.suggestions
				.iter()
				.any(|label| combo_key(label).contains(&needle)))
	{
		return;
	}
	let rows = s
		.suggestions
		.iter()
		.map(|label| ListboxRow { label: label.clone(), ..ListboxRow::default() })
		.collect();
	let list = Listbox::new(rows)
		.class("combo-list")
		.input(field.input)
		.row_class("mi")
		.keep_focus(true)
		.initial_selection(false)
		.matcher(suggest)
		.query(query)
		.mount(doc, root);
	doc.update_component::<Combo, _>(root, |_, s| s.list = Some(list));
	doc.add_class(list.root, "pop");
	doc.toggle_class(list.root, "mono", doc.has_class(root, "mono"));
	doc.show_top_layer(list.root, LayerTier::Popover, InputTrap::None);
	doc.bind_event::<ComboDismiss, _>(list.root, EventKind::Dismiss, move |doc, ev| {
		if ev.target == list.root {
			ev.prevent();
			close_list(doc, root);
		}
	});
	doc.set_layer_light_dismiss(list.root, Some(root));
	doc.add_class(root, "open");
	hang(doc, list.root, root);
}

/// Translate field edits once. Enter belongs to the list while it is open,
/// not to a surrounding form's submit handler.
fn combo_field_action(doc: &mut Document, root: NodeId, action: &super::FieldAction) -> bool {
	match action {
		super::FieldAction::Input(text) => {
			if text.is_empty() {
				close_list(doc, root);
			} else {
				show_list(doc, root, text);
			}
			doc.emit(root, ComboAction::Change(text.clone()));
			true
		},
		super::FieldAction::Submit(_) => doc
			.component_state::<Combo>(root)
			.is_some_and(|s| s.list.is_some()),
		super::FieldAction::Escape => false,
	}
}

fn combo_list_action(doc: &mut Document, root: NodeId, action: &ListboxAction) -> bool {
	if let ListboxAction::Activate(row, _) = *action {
		pick(doc, root, row);
	}
	true
}

/// Places popover `pop` under `anchor`, at least as wide (over it when
/// there is no room below and there is above), within the window.
pub(super) fn hang(doc: &mut Document, pop: NodeId, anchor: NodeId) {
	use stencil_ui::top_layer::{Anchor, AnchorPlacement, AnchorSizing};
	doc.set_layer_anchor_sizing(
		pop,
		Some(AnchorPlacement {
			anchor: Anchor::Node(anchor),
			prefer: stencil_ui::placement::Side::Below,
			gap:    4.0,
			margin: 8.0,
		}),
		AnchorSizing::Menu { min_room: f32::INFINITY },
	);
}

/// Takes the suggestion on list row `row` of the combo on field root
/// `root`.
fn pick(doc: &mut Document, root: NodeId, row: usize) {
	let Some((field, text)) = doc.component_state::<Combo>(root).and_then(|s| {
		s.suggestions
			.get(row)
			.cloned()
			.map(|text| (s.text.field(), text))
	}) else {
		return;
	};
	field.set_value(doc, &text);
	close_list(doc, root);
	doc.emit(root, ComboAction::Change(text));
}

impl RetainedComponent for Combo {
	type Action = ComboAction;
	type Props<'a> = Self;
	type State = ComboState;

	const SHEET: Option<(&'static str, &'static Sheet)> = Some(("combo", &super::FIELD_SHEET));

	fn mount(doc: &mut Document, parent: NodeId, props: Self) -> (NodeId, ComboState) {
		let (root, text) = super::TextField::mount(doc, parent, props.field.claim_submit(true));
		let field = text.field();
		doc.receive_action::<super::FieldAction>(root, combo_field_action);
		doc.receive_action::<ListboxAction>(root, combo_list_action);
		doc.add_class(root, "combo");
		doc.set_attr(field.input, "role", "combobox");
		doc.set_attr(field.input, "aria-autocomplete", "list");
		doc.set_attr(field.input, "aria-expanded", "false");
		let drop = doc.create(Tag::Button);
		doc.add_class(drop, "fld-drop");
		doc.set_attr(drop, "aria-label", stencil_i18n::tr!("select.show_suggestions"));
		doc.set_attr(drop, "tabindex", "-1");
		super::decorative_glyph(doc, |g| g.chev, drop);
		doc.append(root, drop);
		doc.bind_event::<ComboDrop, _>(drop, EventKind::PointerDown, |_, ev| ev.prevent());
		doc.bind_event::<ComboDrop, _>(drop, EventKind::Click, move |doc, ev| {
			ev.stop();
			if doc.has_class(root, "dis") {
				return;
			}
			doc.focus(field.input);
			if doc
				.component_state::<Combo>(root)
				.is_some_and(|s| s.list.is_some())
			{
				close_list(doc, root);
			} else {
				show_list(doc, root, "");
			}
		});
		doc.bind_event::<ComboKeys, _>(field.input, EventKind::KeyDown, move |doc, ev| {
			if ev.mods.primary || ev.mods.secondary || ev.mods.alt {
				return;
			}
			let Some(list) = doc.component_state::<Combo>(root).map(|s| s.list) else {
				return;
			};
			let handled = match ev.key {
				Some(Key::Down | Key::Up) => {
					if list.is_none() {
						show_list(doc, root, "");
					}
					doc.component_state::<Combo>(root)
						.and_then(|s| s.list)
						.is_some_and(|list| list.key(doc, ev, ListboxQuery::Empty))
				},
				Some(Key::Enter) if list.is_some() => {
					if let Some(list) = list {
						if list.selected(doc).is_some() {
							list.activate(doc, &Activation { mods: ev.mods, via: ActivationVia::Key });
						} else {
							close_list(doc, root);
						}
					}
					true
				},
				Some(Key::Escape) if list.is_some() => {
					close_list(doc, root);
					true
				},
				_ => false,
			};
			if handled {
				ev.prevent();
				ev.stop();
			}
		});
		doc.bind_event::<ComboDismiss, _>(field.input, EventKind::Blur, move |doc, _| {
			close_list(doc, root)
		});
		(root, ComboState { text, list: None, suggestions: props.suggestions })
	}

	fn patch(doc: &mut Document, root: NodeId, state: &mut ComboState, props: Self) {
		super::TextField::patch(doc, root, &mut state.text, props.field.claim_submit(true));
		if state.suggestions != props.suggestions {
			state.close(doc);
			state.suggestions = props.suggestions;
		}
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut ComboState) {
		let input = state.text.field().input;
		let revision = state.list.map(|_| doc.field_generations(input).0);
		<super::TextField as RetainedComponent>::render(doc, root, &mut state.text);
		if let Some(before) = revision
			&& (doc.has_class(root, "dis") || before != doc.field_generations(input).0)
		{
			state.close(doc);
		}
	}
}

impl Combo {
	/// Mounts a combo field under `parent` and returns its [`ComboHandle`].
	pub fn mount_in(self, doc: &mut Document, parent: NodeId) -> ComboHandle {
		let root = doc.mount_component::<Self>(parent, self);
		let state = doc
			.component_state::<Self>(root)
			.expect("mounted combo state");
		ComboHandle { field: state.text.field() }
	}
}

#[cfg(test)]
mod tests {
	use std::{cell::RefCell, rc::Rc};

	use stencil_ui::{Document, InputEvent, Key, Modifiers};

	use super::{
		Combo, ComboAction, Handle, Select, SelectAction, SelectOption, TypedSelect, suggest,
	};

	fn doc() -> Document {
		let mut doc = Document::new();
		crate::install(&mut doc, &[&crate::testing::GEIST]);
		doc.set_viewport(800.0, 600.0, 1.0);
		doc
	}

	fn press(doc: &mut Document, key: Key) {
		let event = InputEvent::KeyDown {
			key,
			mods: Modifiers::default(),
			repeat: false,
			physical: Default::default(),
		};
		doc.handle_input(event);
		doc.update(doc.now);
	}

	fn types() -> Select<&'static str> {
		Select::default()
			.options(vec![
				SelectOption::new("INTEGER", "INTEGER"),
				SelectOption::new("TEXT", "TEXT"),
				SelectOption::new("TIME", "TIME").disabled(true),
				SelectOption::new("BLOB", "BLOB"),
				SelectOption::new("REAL", "REAL"),
				SelectOption::new("NUMERIC", "NUMERIC"),
			])
			.value("TEXT")
	}

	#[test]
	fn typing_on_the_closed_button_chooses_by_prefix() {
		let mut doc = doc();
		let body = doc.body();
		let got = Rc::new(RefCell::new(Vec::new()));
		let sel = types().mount_in(&mut doc, body);
		let log = Rc::clone(&got);
		doc.on_action::<SelectAction>(sel.root(), move |doc, action| {
			let SelectAction::Change(id) = action;
			if let Some(v) = doc
				.state::<TypedSelect<&'static str>>(sel.root())
				.and_then(|t| t.get(id))
				.map(|o| o.value)
			{
				log.borrow_mut().push(v.to_owned());
			}
			true
		});
		doc.focus(sel.root());
		press(&mut doc, Key::Char('t'));
		assert_eq!(sel.value(&doc), Some("TEXT"), "T from TEXT skips the disabled TIME and wraps");
		doc.update(doc.now + 2_000.0);
		press(&mut doc, Key::Char('b'));
		assert_eq!(sel.value(&doc), Some("BLOB"), "a new letter after the pause starts over");
		doc.update(doc.now + 2_000.0);
		press(&mut doc, Key::Char('n'));
		assert_eq!(sel.value(&doc), Some("NUMERIC"));
		assert_eq!(*got.borrow(), ["BLOB", "NUMERIC"]);
		assert_eq!(doc.text_content(sel.root()), "NUMERIC");
	}

	#[test]
	fn arrow_opens_the_menu_on_the_current_choice_and_enter_picks() {
		let mut doc = doc();
		let body = doc.body();
		let got = Rc::new(RefCell::new(Vec::new()));
		let sel = types().mount_in(&mut doc, body);
		let log = Rc::clone(&got);
		doc.on_action::<SelectAction>(sel.root(), move |doc, action| {
			let SelectAction::Change(id) = action;
			if let Some(v) = doc
				.state::<TypedSelect<&'static str>>(sel.root())
				.and_then(|t| t.get(id))
				.map(|o| o.value)
			{
				log.borrow_mut().push(v.to_owned());
			}
			true
		});
		doc.update(0.0);
		doc.focus(sel.root());
		press(&mut doc, Key::Down);
		assert!(sel.is_open(&doc));
		let focused = doc.focused().map(|f| doc.text_content(f));
		assert_eq!(focused.as_deref(), Some("TEXT"));
		press(&mut doc, Key::Down);
		press(&mut doc, Key::Enter);
		assert!(!sel.is_open(&doc));
		assert_eq!(sel.value(&doc), Some("BLOB"));
		assert_eq!(doc.focused(), Some(sel.root()), "focus returns to the button");
		assert_eq!(*got.borrow(), ["BLOB"]);
	}

	#[test]
	fn a_typed_choice_keeps_its_id_and_a_removed_id_resolves_to_nothing() {
		let mut doc = doc();
		let body = doc.body();
		let sel = Select::<&'static str>::default()
			.options(vec![
				SelectOption::new("a", "a"),
				SelectOption::new("b", "b"),
				SelectOption::new("c", "c"),
			])
			.value("b")
			.mount_in(&mut doc, body);
		let root = sel.root();
		let b_id = doc
			.state::<TypedSelect<&'static str>>(root)
			.and_then(|t| t.id_of(&"b"))
			.map(str::to_owned)
			.expect("the table has an id for b");

		// A reorder keeps each surviving value's id.
		sel.set_options(&mut doc, vec![
			SelectOption::new("c", "c"),
			SelectOption::new("b", "b"),
			SelectOption::new("a", "a"),
		]);
		let table = doc
			.state::<TypedSelect<&'static str>>(root)
			.expect("the table survives");
		assert_eq!(table.id_of(&"b"), Some(b_id.as_str()), "the id survives a reorder");
		assert_eq!(sel.value(&doc), Some("b"), "the value follows its surviving id");
		assert_eq!(
			doc.component_state::<Select>(root)
				.expect("the renderer is mounted")
				.value
				.as_deref(),
			Some(b_id.as_str()),
			"the renderer keys the value by the surviving id"
		);

		// Removing the value leaves its old id resolving to nothing, never to
		// the choice that took its place.
		sel.set_options(&mut doc, vec![SelectOption::new("a", "a"), SelectOption::new("c", "c")]);
		let table = doc
			.state::<TypedSelect<&'static str>>(root)
			.expect("the table survives");
		assert!(table.get(&b_id).is_none(), "a removed id resolves to no choice");
		assert_eq!(sel.value(&doc), None, "the removed value is gone, not remapped");
		assert_eq!(
			doc.component_state::<Select>(root)
				.expect("the renderer is mounted")
				.value,
			None
		);
	}

	#[test]
	fn suggestions_rank_prefix_matches_first() {
		let all = ["BINARY", "NOCASE", "RTRIM", "UNICODE_NOCASE"]
			.map(|label| super::ListboxRow { label: label.to_owned(), ..Default::default() });
		let indices = |q| {
			suggest(q, &all)
				.into_iter()
				.map(|(i, _)| i)
				.collect::<Vec<_>>()
		};
		assert_eq!(indices("no"), [1, 3]);
		assert_eq!(indices("case"), [1, 3]);
		assert_eq!(indices("trim"), [2]);
		assert_eq!(indices(""), [0, 1, 2, 3]);
		assert_eq!(indices("nocase"), [0, 1, 2, 3], "an exact value lists every alternative");
		assert!(indices("zz").is_empty());
	}

	#[test]
	fn turkish_suggestions_keep_the_original_labels_and_order() {
		stencil_i18n::with_locale(stencil_i18n::Locale::parse("tr").unwrap(), || {
			let rows = ["Kalın yazı", "Yazı tipi", "İmleç"]
				.map(|label| super::ListboxRow { label: label.to_owned(), ..Default::default() });
			let labels = |q| {
				suggest(q, &rows)
					.into_iter()
					.map(|(i, _)| rows[i].label.as_str())
					.collect::<Vec<_>>()
			};
			assert_eq!(labels("YAZI"), ["Yazı tipi", "Kalın yazı"]);
			assert_eq!(labels("iml"), ["İmleç"]);
			assert_eq!(labels("YAZI TİPİ").len(), rows.len());
		});
	}

	#[test]
	fn suggestions_outside_turkish_keep_ascii_case_folding() {
		stencil_i18n::with_locale(stencil_i18n::Locale::EN, || {
			let rows = ["Éditeur", "Editor", "ışık"]
				.map(|label| super::ListboxRow { label: label.to_owned(), ..Default::default() });
			let labels = |q| {
				suggest(q, &rows)
					.into_iter()
					.map(|(i, _)| rows[i].label.as_str())
					.collect::<Vec<_>>()
			};
			assert_eq!(labels("EDIT"), ["Editor"]);
			assert_eq!(labels("é"), Vec::<&str>::new());
			assert_eq!(labels("IŞ"), Vec::<&str>::new());
		});
	}

	#[test]
	fn combo_activates_the_source_row_of_a_ranked_match() {
		let mut doc = doc();
		let body = doc.body();
		let combo = Combo::default()
			.suggestions(vec!["BIGINT".into(), "INTEGER".into()])
			.mount_in(&mut doc, body);
		let got = Rc::new(RefCell::new(Vec::new()));
		let log = Rc::clone(&got);
		doc.on_action::<ComboAction>(combo.root(), move |_, ComboAction::Change(text)| {
			log.borrow_mut().push(text.clone());
			true
		});
		doc.update(0.0);
		let input = combo.field().input;
		doc.focus(input);
		doc.handle_input(InputEvent::Text("int".into()));
		doc.update(0.0);
		press(&mut doc, Key::Down);
		press(&mut doc, Key::Enter);
		assert_eq!(combo.value(&doc), "INTEGER");
		assert_eq!(doc.focused(), Some(input));
		assert_eq!(*got.borrow(), ["int", "INTEGER"]);
	}

	#[test]
	fn combo_arrows_pick_a_suggestion_and_keep_focus() {
		let mut doc = doc();
		let body = doc.body();
		let got = Rc::new(RefCell::new(Vec::new()));
		let combo = Combo::default()
			.suggestions(["INTEGER", "INT", "TEXT"].map(String::from).to_vec())
			.mount_in(&mut doc, body);
		let log = Rc::clone(&got);
		doc.on_action::<ComboAction>(combo.root(), move |_, action| {
			let ComboAction::Change(v) = action;
			log.borrow_mut().push(v.clone());
			true
		});
		doc.update(0.0);
		let input = combo.field().input;
		doc.focus(input);
		press(&mut doc, Key::Down);
		assert!(combo.is_open(&doc));
		press(&mut doc, Key::Down);
		press(&mut doc, Key::Enter);
		assert!(!combo.is_open(&doc));
		assert_eq!(combo.value(&doc), "INT");
		assert_eq!(doc.focused(), Some(input));
		assert_eq!(*got.borrow(), ["INT"]);
	}
}
