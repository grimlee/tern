//! Modal dialogs scoped to one node (`.mdl-layer` over the scope, a glass
//! `.mdl` card in it): the scope dims and takes no input while the rest of
//! the window stays live, so a dialog belongs to one pane, not the app.
//!
//! DOM:
//!
//! ```text
//! <div class="mdl-layer">                      absolute over the scope, --dim
//!   <div class="mdl mdl-md" role="dialog" aria-modal="true" aria-label="Title">
//!     <header class="mdl-head">
//!       [<span class="mdl-ic">icon</span>]
//!       <div class="mdl-titles"><h2 class="mdl-t">Title</h2><p class="mdl-sub">…</p></div>
//!       [<div class="seg mode-seg">tabs</div>]
//!       <button class="icon-btn mdl-x" aria-label="Close">×</button>
//!     </header>
//!     <div class="mdl-body">…the app's content…</div>
//!     <div class="mdl-err" role="alert" hidden>⚠ <span class="mono">message</span></div>
//!     <footer class="mdl-foot">
//!       <div class="mdl-lead">lead buttons</div>
//!       trail buttons · Cancel · <button class="btn accent mdl-go">Primary <span class="kbd">⌘⏎</span></button>
//!     </footer>
//!   </div>
//! </div>
//! ```
//!
//! Keys: Esc cancels (closes and runs `on_close`), ⌘⏎ (or ⌃⏎; Ctrl+Enter on
//! PCs, its keycap written as [`primary_chord`] writes it) runs the primary
//! action, Tab/⇧Tab cycle through the card's controls only. Focus
//! moves into the dialog when it opens and back where it was when it closes.
//!
//! An alert ([`Dialog::alert`], `.mdl-alert`) is the short question with no
//! fields: centered over the scope, its icon on a filled tile over the
//! title, no ×, Cancel and the primary action side by side, or stacked with
//! the action on top when their labels don't fit one line or there are
//! three or more buttons. Focus starts on the primary action, so ⏎ runs it;
//! the arrow keys move between the buttons in the order they show.

use std::rc::Rc;

use stencil_icons::{AnyIcon, IconSet};
use stencil_ui::{Document, EventKind, Key, NodeId, RetainedComponent, Sheet, Tag, sheet, ui};

use super::{Kbd, Segmented, SegmentedAction, SegmentedHandle, popup, primary_chord};

/// The `data-component` identity of a mounted dialog's layer
/// (`.mdl-layer`): its card, head, body and footer carry `::part()` hooks
/// (`card`/`head`/`body`/`foot`/`error`). A dialog mounts under the scope it
/// belongs to ([`Dialog::open`]) and is presented window-global.
pub const DIALOG_HOST: &str = "kit-dialog";

/// The [`Dialog`] host sheet (`:host`/`::part`).
pub const DIALOG_HOST_SHEET: Sheet = sheet!("kit-dialog.css", "../../styles/kit-dialog.css");

/// Typed action emitted on a mounted [`Dialog`]'s layer node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialogAction {
	/// The primary action was invoked (button click or `⌘⏎`).
	Primary,
	/// The dialog was dismissed (Esc, Cancel, ×, or backdrop when enabled).
	Close,
	/// A header tab was selected (`value`).
	Tab(String),
	/// An extra footer button was clicked (`label`).
	Extra(String),
}

/// Dialog callback.
type Callback = Rc<dyn Fn(&mut Document)>;
/// Escape interceptor returning whether a wizard consumed the key.
type OnEscape = Rc<dyn Fn(&mut Document) -> bool>;
/// Tab change callback.
type OnTab = Rc<dyn Fn(&mut Document, &str)>;
/// Header tabs: `(value, label)` pairs, selection and optional effect.
type Tabs = (Vec<(String, String)>, String, Option<OnTab>);
/// Body builder.
type Build = Box<dyn FnOnce(&mut Document, NodeId)>;

/// A dialog's width.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DialogSize {
	/// 420px: a question with a field or two.
	Sm,
	/// 560px: a form.
	#[default]
	Md,
	/// 820px: a table editor, an import preview.
	Lg,
}

impl DialogSize {
	/// The card's size class.
	const fn class(self) -> &'static str {
		match self {
			Self::Sm => "mdl-sm",
			Self::Md => "mdl-md",
			Self::Lg => "mdl-lg",
		}
	}
}

/// Which end of the footer a [`Dialog::button`] sits at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
	/// Left, apart from the actions (Reset, Help, Show Source).
	Lead,
	/// Right, before Cancel and the primary action.
	Trail,
}

/// A footer button besides Cancel and the primary action.
struct Extra {
	/// Its label.
	label:    String,
	/// Its tooltip.
	title:    Option<String>,
	/// Where it sits.
	side:     Side,
	/// What it does (the dialog stays open).
	on_click: Option<Callback>,
}

/// A modal dialog over one scope node; [`Dialog::open`] mounts it.
pub struct Dialog {
	/// Title.
	title:               String,
	/// Line under the title (`--t3`).
	subtitle:            Option<String>,
	/// Icon tile before the title.
	icon:                Option<AnyIcon>,
	/// An alert ([`Dialog::alert`]).
	alert:               bool,
	/// Width.
	size:                DialogSize,
	/// Header tabs and their selection.
	tabs:                Option<Tabs>,
	/// Primary action label and optional effect.
	primary:             Option<(String, Option<Callback>)>,
	/// The primary action destroys something (`--bad` button).
	danger:              bool,
	/// Cancel button label (`None`: no Cancel button; Esc still cancels).
	cancel:              Option<String>,
	/// Other footer buttons.
	extras:              Vec<Extra>,
	/// Intercepts Escape when a wizard can go back a step.
	on_escape:           Option<OnEscape>,
	/// Whether pressing the dimmed scope dismisses the dialog.
	dismiss_on_backdrop: bool,
	/// Runs when the user dismissed the dialog (Esc, Cancel, ×).
	on_close:            Option<Callback>,
	/// Fills the body before focus moves in.
	body:                Option<Build>,
}

impl Default for Dialog {
	fn default() -> Self {
		Self::new("")
	}
}

impl Dialog {
	/// A dialog titled `title`.
	pub fn new(title: impl Into<String>) -> Self {
		Self {
			title:               title.into(),
			subtitle:            None,
			icon:                None,
			alert:               false,
			size:                DialogSize::Md,
			tabs:                None,
			primary:             None,
			danger:              false,
			cancel:              Some(stencil_i18n::tr!("action.cancel").into()),
			extras:              Vec::new(),
			on_escape:           None,
			dismiss_on_backdrop: false,
			on_close:            None,
			body:                None,
		}
	}

	/// Sets the title.
	#[must_use]
	pub fn title(mut self, title: impl Into<String>) -> Self {
		self.title = title.into();
		self
	}

	/// Sets the line under the title.
	#[must_use]
	pub fn subtitle(mut self, subtitle: impl Into<String>) -> Self {
		self.subtitle = Some(subtitle.into());
		self
	}

	/// Shows `icon` in a tinted tile before the title.
	#[must_use]
	pub fn icon(mut self, icon: impl IconSet) -> Self {
		self.icon = Some(icon.any());
		self
	}

	/// Makes it an alert: a question with no fields, centered over the
	/// scope with its icon on a filled tile (red with [`Self::danger`]) over
	/// the title and the primary action full width over Cancel, without ×
	/// (Esc still cancels) or the primary action's keycap (focus starts on
	/// it, so ⏎ runs it). ↑/↓ move between its buttons.
	#[must_use]
	pub const fn alert(mut self) -> Self {
		self.alert = true;
		self
	}

	/// Sets the width.
	#[must_use]
	pub const fn size(mut self, size: DialogSize) -> Self {
		self.size = size;
		self
	}

	/// Header `(value, label)` pairs that emit [`DialogAction::Tab`] on
	/// selection.
	#[must_use]
	pub fn tabs_action(mut self, tabs: Vec<(String, String)>, value: impl Into<String>) -> Self {
		self.tabs = Some((tabs, value.into(), None));
		self
	}

	/// Adds tabs (a segmented control) to the header: `(value, label)`
	/// pairs, the current value, and the callback run with the new value
	/// (the app swaps the body).
	#[must_use]
	pub fn tabs(
		mut self,
		tabs: Vec<(String, String)>,
		value: impl Into<String>,
		f: impl Fn(&mut Document, &str) + 'static,
	) -> Self {
		self.tabs = Some((tabs, value.into(), Some(Rc::new(f))));
		self
	}

	/// A footer button and shortcut that emit [`DialogAction::Primary`].
	/// The dialog stays open until the action succeeds and its owner closes it.
	#[must_use]
	pub fn primary_action(mut self, label: impl Into<String>) -> Self {
		self.primary = Some((label.into(), None));
		self
	}

	/// Sets the primary action (the footer's last button, with its ⌘⏎
	/// keycap). It does not close the dialog: the app closes it when the
	/// action succeeded ([`DialogHandle::close`]) or shows why not
	/// ([`DialogHandle::set_error`]).
	#[must_use]
	pub fn primary(mut self, label: impl Into<String>, f: impl Fn(&mut Document) + 'static) -> Self {
		self.primary = Some((label.into(), Some(Rc::new(f))));
		self
	}

	/// Marks the primary action destructive (a `--bad` button and glow).
	#[must_use]
	pub const fn danger(mut self, danger: bool) -> Self {
		self.danger = danger;
		self
	}

	/// Renames the Cancel button (`"Close"` for a dialog without a primary
	/// action).
	#[must_use]
	pub fn cancel(mut self, label: impl Into<String>) -> Self {
		self.cancel = Some(label.into());
		self
	}

	/// Leaves out the Cancel button (Esc and × still cancel).
	#[must_use]
	pub fn no_cancel(mut self) -> Self {
		self.cancel = None;
		self
	}

	/// Adds a footer button that emits [`DialogAction::Extra`] with its label.
	#[must_use]
	pub fn button_action(mut self, label: impl Into<String>, side: Side) -> Self {
		self
			.extras
			.push(Extra { label: label.into(), title: None, side, on_click: None });
		self
	}

	/// Like [`Self::button_action`], with a tooltip.
	#[must_use]
	pub fn button_titled_action(
		mut self,
		label: impl Into<String>,
		title: impl Into<String>,
		side: Side,
	) -> Self {
		self.extras.push(Extra {
			label: label.into(),
			title: Some(title.into()),
			side,
			on_click: None,
		});
		self
	}

	/// Adds a footer button at `side` (the dialog stays open).
	#[must_use]
	pub fn button(
		mut self,
		label: impl Into<String>,
		side: Side,
		f: impl Fn(&mut Document) + 'static,
	) -> Self {
		self.extras.push(Extra {
			label: label.into(),
			title: None,
			side,
			on_click: Some(Rc::new(f)),
		});
		self
	}

	/// Adds a footer button with a tooltip (`"Copy as JSON  ⌘⇧C"`).
	#[must_use]
	pub fn button_titled(
		mut self,
		label: impl Into<String>,
		title: impl Into<String>,
		side: Side,
		f: impl Fn(&mut Document) + 'static,
	) -> Self {
		self.extras.push(Extra {
			label: label.into(),
			title: Some(title.into()),
			side,
			on_click: Some(Rc::new(f)),
		});
		self
	}

	/// Intercepts Escape when `f` returns true, for example to go back a wizard
	/// step.
	#[must_use]
	pub fn on_escape(mut self, f: impl Fn(&mut Document) -> bool + 'static) -> Self {
		self.on_escape = Some(Rc::new(f));
		self
	}

	/// Dismisses the dialog when its backdrop is pressed.
	#[must_use]
	pub const fn dismiss_on_backdrop(mut self) -> Self {
		self.dismiss_on_backdrop = true;
		self
	}

	/// Sets the callback run after the user dismissed the dialog (Esc,
	/// Cancel, ×); the dialog is already closed.
	#[must_use]
	pub fn on_close(mut self, f: impl Fn(&mut Document) + 'static) -> Self {
		self.on_close = Some(Rc::new(f));
		self
	}

	/// Fills the body (`f(doc, body)`) while opening, so focus can move to
	/// its first control.
	#[must_use]
	pub fn body(mut self, f: impl FnOnce(&mut Document, NodeId) + 'static) -> Self {
		self.body = Some(Box::new(f));
		self
	}
}

/// A mounted [`Dialog`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DialogHandle {
	/// The `.mdl-layer` over the scope.
	pub layer:   NodeId,
	/// The `.mdl` card.
	pub card:    NodeId,
	/// The scrolling `.mdl-body`: the app's content goes here.
	pub body:    NodeId,
	/// The `.mdl-foot`.
	pub foot:    NodeId,
	/// The primary button.
	pub primary: Option<NodeId>,
	/// The header tabs.
	pub tabs:    Option<SegmentedHandle>,
	/// The title text node.
	title:       NodeId,
	/// The subtitle `<p>`.
	subtitle:    NodeId,
	/// The `.mdl-err` banner.
	error:       NodeId,
	/// The banner's message text node.
	error_text:  NodeId,
}

impl DialogHandle {
	/// Whether the dialog is open: mounted and not leaving.
	pub fn is_open(self, doc: &Document) -> bool {
		doc.contains(self.layer)
			&& !doc.is_exiting(self.layer)
			&& doc.attr(self.layer, "hidden").is_none()
	}

	/// Closes the dialog (no-op once closed or leaving): off the Escape
	/// stack at once, drawn (inert) for the exit its stylesheet gives the
	/// layer's `.closing` ([`crate::motion::leave`]), then removed once it
	/// ends (after the style pass without one). Focus goes back to where it was
	/// when it opened (unless focus moved out of the dialog). Runs no callback:
	/// the caller closing it knows.
	pub fn close(self, doc: &mut Document) {
		self.finish(doc, false);
	}

	/// Dismisses this dialog as its Cancel button would, including its
	/// close action and callback, even when another surface hosts its card.
	pub fn dismiss(self, doc: &mut Document) {
		if self.is_open(doc) {
			Dialog::dismiss(doc, self.layer);
		}
	}

	/// Keep the action route alive through dispatch even when reduced motion
	/// or a not-yet-laid-out dialog completes its exit synchronously.
	fn finish(self, doc: &mut Document, dismissed: bool) {
		if !self.is_open(doc) {
			return;
		}
		let layer = self.layer;
		doc.retire_top_layer(layer);
		crate::motion::leave(doc, layer, move |doc| {
			if dismissed {
				doc.set_attr(layer, "hidden", true);
				doc.after_for(layer, 0.0, move |doc| doc.remove(layer));
			} else {
				doc.remove(layer);
			}
		});
		if dismissed {
			doc.emit(layer, DialogAction::Close);
		}
		tracing::debug!("dialog closed");
	}

	/// Replaces the body of a wizard step and moves focus to its first control.
	pub fn set_body(self, doc: &mut Document, build: impl FnOnce(&mut Document, NodeId)) {
		for child in doc.children(self.body).to_vec() {
			doc.remove(child);
		}
		build(doc, self.body);
		self.focus_first(doc);
	}

	/// Replaces the title.
	pub fn set_title(self, doc: &mut Document, title: &str) {
		doc.set_text(self.title, title);
		doc.patch_attr(self.card, "aria-label", title);
	}

	/// Replaces (or, `None`, hides) the subtitle.
	pub fn set_subtitle(self, doc: &mut Document, subtitle: Option<&str>) {
		doc.set_text(self.subtitle, subtitle.unwrap_or_default());
		doc.patch_attr(self.subtitle, "hidden", subtitle.is_none().then_some(true));
	}

	/// Shows `message` (the source's own words, mono) in the error banner over
	/// the footer, or hides it.
	pub fn set_error(self, doc: &mut Document, message: Option<&str>) {
		if let Some(m) = message {
			doc.set_text(self.error_text, m);
			doc.remove_attr(self.error, "hidden");
			doc.add_class(self.error, "on");
		} else {
			doc.set_attr(self.error, "hidden", true);
			doc.remove_class(self.error, "on");
		}
	}

	/// Enables or disables the primary action (button and ⌘⏎).
	pub fn set_primary_enabled(self, doc: &mut Document, enabled: bool) {
		if let Some(p) = self.primary {
			if enabled {
				doc.remove_attr(p, "disabled");
			} else {
				doc.set_attr(p, "disabled", true);
			}
			doc.toggle_class(p, "dis", !enabled);
		}
	}

	/// Shows the primary action busy (spinning, disabled) while it runs.
	pub fn set_busy(self, doc: &mut Document, busy: bool) {
		doc.toggle_class(self.card, "busy", busy);
		if let Some(p) = self.primary {
			doc.toggle_class(p, "busy", busy);
			doc.set_attr(p, "aria-busy", if busy { "true" } else { "false" });
		}
		self.set_primary_enabled(doc, !busy);
	}

	/// Shakes the card (a refused action: the primary pressed while
	/// invalid, a press on the dimmed scope).
	pub fn shake(self, doc: &mut Document) {
		crate::motion::shake(doc, self.card);
	}

	/// Focuses the first control in the body (else the primary button,
	/// else the card).
	pub fn focus_first(self, doc: &mut Document) {
		let order = doc.tab_stops(self.card);
		let first = order
			.iter()
			.copied()
			.find(|&n| doc.ancestors(n).any(|a| a == self.body))
			.or_else(|| self.primary.filter(|p| order.contains(p)))
			.unwrap_or(self.card);
		crate::focus::focus(doc, first);
	}
}

/// The first render precedes projection of markup children. Remember only
/// the fallback focus we chose, never a user's subsequent selection.
enum InitialFocus {
	Mount,
	Projected(NodeId),
	Done,
}

/// The mounted dialog's shell and current action handlers.
pub struct DialogState {
	/// The live controls, including this patch's primary button and tabs.
	pub handle:          DialogHandle,
	focus:               InitialFocus,
	head:                NodeId,
	titles:              NodeId,
	lead:                NodeId,
	extras:              Vec<Extra>,
	on_primary:          Option<Callback>,
	on_close:            Option<Callback>,
	on_escape:           Option<OnEscape>,
	dismiss_on_backdrop: bool,
}

impl RetainedComponent for Dialog {
	type Action = DialogAction;
	type Props<'a> = Dialog;
	type State = DialogState;

	const SHEET: Option<(&'static str, &'static Sheet)> = Some((DIALOG_HOST, &DIALOG_HOST_SHEET));

	fn slot(_doc: &Document, _root: NodeId, state: &DialogState) -> NodeId {
		state.handle.body
	}

	fn mount(doc: &mut Document, scope: NodeId, mut props: Dialog) -> (NodeId, DialogState) {
		tracing::debug!(title = %props.title, "dialog opened");
		let restore = doc.focused();
		let popup::DialogNodes {
			layer,
			card,
			head,
			titles,
			title,
			subtitle,
			body,
			error,
			foot,
			lead,
		} = popup::open_dialog(
			doc,
			popup::PopupPlace {
				owner:   scope,
				home:    scope,
				tier:    stencil_ui::top_layer::LayerTier::Modal,
				trap:    stencil_ui::top_layer::InputTrap::Modal,
				place:   None,
				invoker: None,
				confine: None,
			},
			&popup::DialogSpec {
				title:    &props.title,
				subtitle: props.subtitle.as_deref().unwrap_or(""),
				shape:    props.size.class(),
				alert:    props.alert,
				danger:   props.danger,
			},
		);
		super::decorative_glyph(doc, |g| g.warn, error);
		let msg = doc.create(Tag::Span);
		doc.add_class(msg, "mono");
		let error_text = doc.append_text(msg, "");
		doc.append(error, msg);
		let mut state = DialogState {
			handle: DialogHandle {
				layer,
				card,
				body,
				foot,
				primary: None,
				tabs: None,
				title,
				subtitle,
				error,
				error_text,
			},
			focus: InitialFocus::Mount,
			head,
			titles,
			lead,
			extras: Vec::new(),
			on_primary: None,
			on_close: None,
			on_escape: None,
			dismiss_on_backdrop: false,
		};
		let build = props.body.take();
		Self::patch(doc, layer, &mut state, props);
		doc.receive_action::<popup::PopupAction>(layer, |doc, layer, action| {
			if !matches!(action, popup::PopupAction::BackdropPressed) {
				return false;
			}
			let state = doc.component_state::<Dialog>(layer).unwrap();
			if state.dismiss_on_backdrop {
				Self::dismiss(doc, layer);
			} else {
				state.handle.shake(doc);
			}
			true
		});
		doc.set_layer_return_focus(layer, restore);
		doc.on_layer_dismiss(layer, move |doc| {
			let escape = doc
				.component_state::<Dialog>(layer)
				.unwrap()
				.on_escape
				.clone();
			if !escape.is_some_and(|f| f(doc)) {
				Self::dismiss(doc, layer);
			}
		});
		doc.on_event(card, EventKind::KeyDown, move |doc, ev| {
			let Some(key) = ev.key else {
				return;
			};
			let chord = ev.mods.primary || ev.mods.secondary;
			match key {
				Key::Escape if !chord => {
					doc.dismiss_top_layer();
				},
				Key::Enter if chord => Self::activate(doc, layer),
				Key::Up | Key::Down | Key::Left | Key::Right
					if doc.has_class(layer, "alert") && !chord && !ev.mods.alt && !ev.mods.shift =>
				{
					step(doc, foot, matches!(key, Key::Down | Key::Right));
				},
				_ => return,
			}
			ev.prevent();
			ev.stop();
		});
		if let Some(build) = build {
			build(doc, body);
		}
		(layer, state)
	}

	fn render(doc: &mut Document, layer: NodeId, state: &mut DialogState) {
		let h = state.handle;
		match std::mem::replace(&mut state.focus, InitialFocus::Done) {
			InitialFocus::Mount => {
				h.focus_first(doc);
				// Projection finishes before the next component phase, in
				// both standalone documents and hosts with a layout batch.
				if doc.children(h.body).is_empty()
					&& !doc.has_class(layer, "alert")
					&& let Some(fallback) = doc.focused()
				{
					state.focus = InitialFocus::Projected(fallback);
					doc.invalidate(layer);
				}
			},
			InitialFocus::Projected(fallback) => {
				if h.is_open(doc) && doc.focused() == Some(fallback) && !doc.children(h.body).is_empty()
				{
					h.focus_first(doc);
				}
			},
			InitialFocus::Done => {},
		}
	}

	fn patch(doc: &mut Document, layer: NodeId, state: &mut DialogState, props: Dialog) {
		let handle = &mut state.handle;
		let focused = doc
			.focused()
			.is_some_and(|f| doc.inclusive_ancestors(f).any(|n| n == layer));
		let alert = props.alert;
		doc.toggle_class(layer, "alert", alert);
		doc.toggle_class(handle.card, "mdl-alert", alert);
		doc.toggle_class(handle.card, "danger", props.danger);
		doc.set_attr(handle.card, "role", if alert { "alertdialog" } else { "dialog" });
		for size in [DialogSize::Sm, DialogSize::Md, DialogSize::Lg] {
			doc.toggle_class(handle.card, size.class(), !alert && props.size == size);
		}
		handle.set_title(doc, &props.title);
		handle.set_subtitle(doc, props.subtitle.as_deref());
		state.on_close = props.on_close;
		state.on_escape = props.on_escape;
		state.dismiss_on_backdrop = props.dismiss_on_backdrop;

		let close = stencil_i18n::tr!("action.close");
		let close_icon = crate::Glyphs::of(doc).close;
		let mut tabs = None;
		ui!(patch doc, state.head =>
			<header>
				if let Some(icon) = props.icon {
					<span class="mdl-ic" aria-hidden="true">
						<AnyIcon props={icon} aria-hidden="true"/>
					</span>
				}
				{state.titles}
				if let Some((options, value, effect)) = props.tabs {
					<Segmented ref={&mut tabs}
						props={Segmented::default().options(options).value(value).class("mode-seg mdl-tabs")}
						on:action={move |doc, _, action| {
							let SegmentedAction::Select(value) = action;
							doc.emit(layer, DialogAction::Tab(value.clone()));
							if let Some(f) = &effect {
								f(doc, value);
							}
							true
						}}/>
				}
				if !alert {
					<button class="icon-btn mdl-x" title={format!("{close}  Esc")} aria-label={close}
						on:click={move |doc, _| Self::dismiss(doc, layer)}>
						<AnyIcon props={close_icon} aria-hidden="true"/>
					</button>
				}
			</header>
		);
		handle.tabs = tabs.map(|root| SegmentedHandle { root, thumb: doc.children(root)[0] });

		let buttons = props.extras.len()
			+ usize::from(props.cancel.is_some())
			+ usize::from(props.primary.is_some());
		doc.toggle_class(handle.foot, "stack", alert && buttons > 2);
		let primary = props.primary.as_ref().map(|(label, _)| label);
		let chord = if alert {
			super::keycap("enter")
		} else {
			primary_chord("Enter")
		};
		state.extras = props.extras;
		handle.primary = None;
		for (side, parent) in [(Side::Lead, state.lead), (Side::Trail, handle.foot)] {
			let trail = side == Side::Trail;
			let extras = state
				.extras
				.iter()
				.enumerate()
				.filter(|(_, b)| b.side == side);
			ui!(patch doc, parent =>
				<div>
					{trail.then_some(state.lead)}
					for (index, extra) in extras, key = extra.label.clone() {
						<button class="btn sm quiet" title={extra.title.as_deref()}
							on:click={move |doc, _| Self::extra(doc, layer, index)}>
							{&extra.label}
						</button>
					}
					if trail {
						if let Some(label) = &props.cancel {
							<button class="btn sm mdl-cancel" on:click={move |doc, _| Self::dismiss(doc, layer)}>
								{label}
							</button>
						}
						if let Some(label) = primary {
							<button ref={&mut handle.primary} class="btn sm accent mdl-go"
								title={format!("{label}  {chord}")}
								on:click={move |doc, _| Self::activate(doc, layer)}>
								{label}
								if !alert {
									<Kbd props={Kbd::default().key(chord.as_str())} aria-hidden="true"/>
								}
							</button>
						}
					}
				</div>
			);
		}
		state.on_primary = props.primary.and_then(|(_, effect)| effect);
		if let Some(button) = handle.primary {
			doc.toggle_class(button, "bad", props.danger);
		}
		if focused && doc.focused().is_none() {
			handle.focus_first(doc);
		}
	}
}

impl Dialog {
	/// Mounts the dialog over `scope` (which must be a positioned element:
	/// the layer is `position:absolute; inset:0` in it) and moves focus in.
	pub fn open(self, doc: &mut Document, scope: NodeId) -> DialogHandle {
		let layer = doc.mount_component::<Self>(scope, self);
		doc.component_state::<Self>(layer).unwrap().handle
	}

	fn dismiss(doc: &mut Document, layer: NodeId) {
		let state = doc.component_state::<Self>(layer).unwrap();
		if !state.handle.is_open(doc) {
			return;
		}
		let effect = state.on_close.clone();
		state.handle.finish(doc, true);
		if let Some(f) = effect {
			f(doc);
		}
	}

	fn activate(doc: &mut Document, layer: NodeId) {
		let state = doc.component_state::<Self>(layer).unwrap();
		let Some(button) = state.handle.primary else {
			return;
		};
		if doc.attr(button, "disabled").is_some() {
			state.handle.shake(doc);
			return;
		}
		let effect = state.on_primary.clone();
		doc.emit(layer, DialogAction::Primary);
		if let Some(f) = effect {
			f(doc);
		}
	}

	fn extra(doc: &mut Document, layer: NodeId, index: usize) {
		let extra = &doc.component_state::<Self>(layer).unwrap().extras[index];
		let effect = extra.on_click.clone();
		doc.emit(layer, DialogAction::Extra(extra.label.clone()));
		if let Some(f) = effect {
			f(doc);
		}
	}
}

/// Moves focus to the button before or (`down`) after the focused one in an
/// alert's footer `foot`, in reading order on screen (top to bottom, then
/// left to right), stopping at either end; from outside, to the first or
/// last button.
fn step(doc: &mut Document, foot: NodeId, down: bool) {
	let mut stack: Vec<((f32, f32), NodeId)> = doc
		.tab_stops(foot)
		.into_iter()
		.map(|n| {
			let r = doc.rect(n).raw();
			((r.y, r.x), n)
		})
		.collect();
	stack.sort_by(|a, b| a.0.0.total_cmp(&b.0.0).then(a.0.1.total_cmp(&b.0.1)));
	let last = stack.len().saturating_sub(1);
	let at = doc
		.focused()
		.and_then(|f| stack.iter().position(|&(_, n)| n == f));
	let next = match at {
		Some(i) if down => (i + 1).min(last),
		Some(i) => i.saturating_sub(1),
		None if down => 0,
		None => last,
	};
	if let Some(&(_, n)) = stack.get(next) {
		crate::focus::focus(doc, n);
	}
}

#[cfg(test)]
mod tests {
	use std::{cell::RefCell, rc::Rc};

	use stencil_ui::{Document, InputEvent, Key, Modifiers, NodeId, Tag, ui};

	use super::{Dialog, DialogAction, Side};
	use crate::TextField;

	fn press(doc: &mut Document, key: Key, mods: Modifiers) {
		let event = InputEvent::KeyDown { key, mods, repeat: false, physical: Default::default() };
		doc.handle_input(event);
	}

	#[test]
	fn focus_is_trapped_and_keys_run_the_actions() {
		let mut doc = Document::new();
		crate::install(&mut doc, &[&crate::testing::GEIST]);
		doc.set_viewport(900.0, 700.0, 1.0);
		let body = doc.body();
		let outside = doc.create(Tag::Button);
		doc.append(body, outside);
		let scope = doc.create(Tag::Div);
		doc.set_style(scope, "position:relative;width:600px;height:500px");
		doc.append(body, scope);
		doc.focus(outside);
		doc.update(0.0);
		let log: Rc<RefCell<Vec<&'static str>>> = Rc::default();
		let (a, b) = (Rc::clone(&log), Rc::clone(&log));
		let dlg = Dialog::new("Create index")
			.primary("Create", move |_| a.borrow_mut().push("primary"))
			.on_close(move |_| b.borrow_mut().push("closed"))
			.body(|doc, body| {
				doc.mount_component::<TextField>(body, TextField::default().label("Name"));
			})
			.open(&mut doc, scope);
		let input = doc.focused().expect("focus moved in");
		assert_eq!(doc.node(input).tag(), Some(Tag::Input), "the first field takes focus");

		// Tab cycles field → Cancel → Create → × (tree order: the header
		// first) → field, never leaving.
		let mut seen = Vec::new();
		for _ in 0..4 {
			press(&mut doc, Key::Tab, Modifiers::default());
			seen.push(doc.focused().expect("focused"));
		}
		assert_eq!(seen[3], input);
		assert_eq!(Some(seen[1]), dlg.primary);
		press(&mut doc, Key::Tab, Modifiers { shift: true, ..Modifiers::default() });
		assert_eq!(doc.focused(), Some(seen[2]), "⇧Tab wraps backwards");

		press(&mut doc, Key::Enter, Modifiers { primary: true, ..Modifiers::default() });
		dlg.set_primary_enabled(&mut doc, false);
		press(&mut doc, Key::Enter, Modifiers { primary: true, ..Modifiers::default() });
		assert_eq!(*log.borrow(), ["primary"], "a disabled primary does not run");
		press(&mut doc, Key::Escape, Modifiers::default());
		assert_eq!(*log.borrow(), ["primary", "closed"]);
		assert!(!dlg.is_open(&doc));
		assert_eq!(doc.focused(), Some(outside), "focus goes back");
	}

	#[test]
	fn retained_actions_follow_the_current_selection_and_preserve_the_draft() {
		fn editor(doc: &mut Document, scope: NodeId, value: &str) -> NodeId {
			let props = Dialog::new("Edit")
				.tabs_action(vec![("a".into(), "First".into()), ("b".into(), "Second".into())], value)
				.button_action("Reset", Side::Lead)
				.primary_action("Save");
			ui!(retain doc, scope => <Dialog props={props}><TextField label="Name"/></Dialog>)
		}
		let mut doc = Document::new();
		crate::install(&mut doc, &[&crate::testing::GEIST]);
		doc.set_viewport(900.0, 700.0, 1.0);
		let scope = doc.body();
		let layer = editor(&mut doc, scope, "a");
		let dlg = doc.component_state::<Dialog>(layer).unwrap().handle;
		doc.update(0.0);
		let input = doc.focused().unwrap();
		assert_eq!(doc.node(input).tag(), Some(Tag::Input));
		assert!(doc.ancestors(input).any(|n| n == dlg.body));
		doc.set_input_value(input, "draft");
		let tabs = dlg.tabs.unwrap();
		let second = doc.children(tabs.root)[2];
		let reset = doc.query_all(".mdl-lead button").unwrap()[0];
		let actions = Rc::new(RefCell::new(Vec::new()));
		let log = Rc::clone(&actions);
		doc.on_action::<DialogAction>(layer, move |_, action| {
			log.borrow_mut().push(action.clone());
			true
		});
		editor(&mut doc, scope, "b");
		assert_eq!(tabs.value(&doc).as_deref(), Some("b"));
		assert!(doc.has_class(second, "on"));
		assert_eq!(doc.focused(), Some(input));
		assert_eq!(doc.input_value(input), "draft");
		doc.click(doc.children(tabs.root)[1]);
		doc.click(reset);
		doc.click(dlg.primary.unwrap());
		doc.dismiss_top_layer();
		assert_eq!(*actions.borrow(), [
			DialogAction::Tab("a".into()),
			DialogAction::Extra("Reset".into()),
			DialogAction::Primary,
			DialogAction::Close,
		]);
	}

	/// An alert is the canonical Document shell (`popup::open_dialog`): the
	/// layer, the card's role and parts come from it, and there is no close
	/// button.
	#[test]
	fn an_alert_dialog_is_the_canonical_shell() {
		let mut doc = Document::new();
		crate::install(&mut doc, &[&crate::testing::GEIST]);
		doc.set_viewport(900.0, 700.0, 1.0);
		let body = doc.body();
		let scope = doc.create(Tag::Div);
		doc.set_style(scope, "position:relative;width:600px;height:500px");
		doc.append(body, scope);
		let dlg = Dialog::new("Discard changes?")
			.alert()
			.cancel("Keep")
			.primary_action("Discard")
			.open(&mut doc, scope);
		assert!(doc.has_class(dlg.layer, "mdl-layer"));
		assert!(doc.has_class(dlg.layer, "alert"));
		assert_eq!(
			doc.attr(dlg.layer, "data-component")
				.and_then(|v| v.text())
				.as_deref(),
			Some(super::DIALOG_HOST)
		);
		assert_eq!(doc.attr(dlg.card, "role").and_then(|v| v.text()).as_deref(), Some("alertdialog"));
		assert!(doc.attr(dlg.card, "part").is_some());
		assert!(doc.query_all(".mdl-x").unwrap().is_empty(), "an alert has no close button");
	}
}
