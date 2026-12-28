//! The focused page edits through the window's Wayland seat. Neither WPE's
//! headless display nor GTK's offscreen window has the compositor's keyboard
//! focus. A `WebKitInputMethodContext` per view tells us when the page edits
//! (including in subframes), and carries the seat's compositions back into
//! WebKit. Keys the compositor sends us have already passed the IME: leave
//! `filter_key_event` unset so the page still gets keys and shortcuts.

use std::{
	cell::{Cell, RefCell},
	ffi::{CStr, c_char, c_int, c_uint, c_void},
	rc::Rc,
	sync::OnceLock,
};

use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
	ContentHint, ContentPurpose, ZwpTextInputV3,
};

use super::{Page, Web, WebViews, Win};
use crate::{
	DRect, DSize, WebViewId,
	dl::api,
	linux::wayland::Ime,
	webengine::{
		glib::{self, GList, Glib, ObjectClass},
		webkit::View,
	},
};

api! {
	/// Both WebKit ports export the same input method API since 2.28.
	struct Api {
		fn webkit_input_method_context_get_type() -> usize;
		fn webkit_input_method_context_get_input_purpose(*mut c_void) -> c_uint;
		fn webkit_input_method_context_get_input_hints(*mut c_void) -> c_uint;
		fn webkit_web_view_set_input_method_context(*mut c_void, *mut c_void);
		fn g_object_new_with_properties(usize, c_uint, *const *const c_char, *const c_void) -> *mut c_void;
		fn g_object_set_data_full(*mut c_void, *const c_char, *mut c_void, glib::Destroy);
		fn g_object_get_data(*mut c_void, *const c_char) -> *mut c_void;
		fn g_strndup(*const c_char, usize) -> *mut c_char;
	}
}

type Emit = unsafe extern "C" fn(*mut c_void, *const c_char, ...);

/// The public prefix of `WebKitInputMethodContextClass`. The signal slots,
/// `set_enable_preedit` and `filter_key_event` keep the parent's defaults.
#[repr(C)]
struct Class {
	parent:             ObjectClass,
	signals:            [*mut c_void; 5],
	set_enable_preedit: *mut c_void,
	get_preedit:
		Option<unsafe extern "C" fn(*mut c_void, *mut *mut c_char, *mut *mut GList, *mut c_uint)>,
	filter_key_event:   *mut c_void,
	focus_in:           Option<unsafe extern "C" fn(*mut c_void)>,
	focus_out:          Option<unsafe extern "C" fn(*mut c_void)>,
	cursor:             Option<unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int, c_int)>,
	surrounding: Option<unsafe extern "C" fn(*mut c_void, *const c_char, c_uint, c_uint, c_uint)>,
	reset:              Option<unsafe extern "C" fn(*mut c_void)>,
}

unsafe extern "C" fn init(class: *mut c_void, _: *mut c_void) {
	// SAFETY: GLib supplies the class registered below, checked for size.
	let class = unsafe { &mut *class.cast::<Class>() };
	class.get_preedit = Some(get_preedit);
	class.focus_in = Some(focus_in);
	class.focus_out = Some(focus_out);
	class.cursor = Some(cursor);
	class.surrounding = Some(surrounding);
	class.reset = Some(reset);
}

struct Methods {
	api:  Api,
	emit: Emit,
	kind: usize,
}

static METHODS: OnceLock<Result<Methods, String>> = OnceLock::new();
const STATE: &CStr = c"stencil-web-ime";

impl Methods {
	fn load(glib: &Glib) -> Result<Self, String> {
		let api = Api::load(glib.library)?;
		let symbol = glib
			.library
			.symbol(c"g_signal_emit_by_name")
			.ok_or("missing g_signal_emit_by_name")?;
		// SAFETY: the variadic GObject signal emitter and a type getter.
		let (emit, parent) = unsafe {
			(
				std::mem::transmute::<*mut c_void, Emit>(symbol),
				(api.webkit_input_method_context_get_type)(),
			)
		};
		let kind = glib.register(parent, c"StencilWebInputMethod", size_of::<Class>(), init)?;
		Ok(Self { api, emit, kind })
	}
}

/// The window holds one reference; WebKit holds another while installed.
pub struct Context {
	raw:     *mut c_void,
	glib:    &'static Glib,
	methods: &'static Methods,
}

impl Drop for Context {
	fn drop(&mut self) {
		// SAFETY: our reference from `g_object_new_with_properties`.
		unsafe { self.glib.unref(self.raw) };
	}
}

#[derive(Default)]
struct State {
	/// Shared with the window, which flushes changes outside the callback.
	dirty:      Rc<Cell<bool>>,
	focused:    Cell<bool>,
	caret:      Cell<DRect>,
	last_caret: Cell<Option<[i32; 4]>>,
	preedit:    RefCell<String>,
	offset:     Cell<u32>,
	reset:      Cell<bool>,
	around:     RefCell<Surrounding>,
	changed:    Cell<bool>,
}

/// # Safety
/// `raw` is a live instance of our subclass, for the lifetime of the borrow.
unsafe fn state<'a>(raw: *mut c_void) -> &'a State {
	let api = &METHODS
		.get()
		.expect("registered")
		.as_ref()
		.expect("installed")
		.api;
	// SAFETY: `install` attaches the state before handing the context to
	// WebKit. Only the object's finalization releases it.
	unsafe { &*(api.g_object_get_data)(raw, STATE.as_ptr()).cast::<State>() }
}

unsafe extern "C" fn release(data: *mut c_void) {
	// SAFETY: the box attached by `install`, released once by GLib.
	unsafe { drop(Box::from_raw(data.cast::<State>())) };
}

unsafe extern "C" fn focus_in(raw: *mut c_void) {
	// SAFETY: WebKit calls our live context.
	let state = unsafe { state(raw) };
	state.focused.set(true);
	state.dirty.set(true);
}

unsafe extern "C" fn focus_out(raw: *mut c_void) {
	// SAFETY: WebKit calls our live context.
	let state = unsafe { state(raw) };
	state.focused.set(false);
	state.around.take();
	state.preedit.take();
	state.reset.set(true);
	state.dirty.set(true);
}

unsafe extern "C" fn reset(raw: *mut c_void) {
	// SAFETY: WebKit calls our live context after cancelling composition.
	let state = unsafe { state(raw) };
	state.preedit.take();
	state.reset.set(true);
	state.dirty.set(true);
}

unsafe extern "C" fn cursor(raw: *mut c_void, x: i32, y: i32, w: i32, h: i32) {
	// SAFETY: WebKit calls our live context.
	let state = unsafe { state(raw) };
	state
		.caret
		.set(DRect::new(x.into(), y.into(), w.into(), h.into()));
	state.dirty.set(true);
}

unsafe extern "C" fn get_preedit(
	raw: *mut c_void,
	text: *mut *mut c_char,
	underlines: *mut *mut GList,
	cursor: *mut u32,
) {
	// SAFETY: WebKit calls our live context with nullable out parameters.
	// It frees the GLib copy and supplies default underlines for a null list.
	unsafe {
		let state = state(raw);
		if !text.is_null() {
			let value = state.preedit.borrow();
			let api = &METHODS
				.get()
				.expect("registered")
				.as_ref()
				.expect("installed")
				.api;
			*text = (api.g_strndup)(value.as_ptr().cast(), value.len());
		}
		if !underlines.is_null() {
			*underlines = std::ptr::null_mut();
		}
		if !cursor.is_null() {
			*cursor = state.offset.get();
		}
	}
}

/// # Safety
/// `raw` is a live WebKit input method context.
unsafe fn private(raw: *mut c_void) -> bool {
	let api = &METHODS
		.get()
		.expect("registered")
		.as_ref()
		.expect("installed")
		.api;
	// SAFETY: getters on the live context. WEBKIT_INPUT_PURPOSE_PASSWORD
	// is 6 and WEBKIT_INPUT_HINT_PRIVATE is bit 6 (since 2.56).
	unsafe {
		(api.webkit_input_method_context_get_input_purpose)(raw) == 6
			|| (api.webkit_input_method_context_get_input_hints)(raw) & (1 << 6) != 0
	}
}

unsafe extern "C" fn surrounding(
	raw: *mut c_void,
	text: *const c_char,
	len: u32,
	at: u32,
	anchor: u32,
) {
	// SAFETY: WebKit calls our live context.
	let (state, private) = unsafe { (state(raw), private(raw)) };
	let text = if private || len == 0 {
		""
	} else {
		// SAFETY: WebKit supplies `len` readable bytes of UTF-8.
		let bytes = unsafe { std::slice::from_raw_parts(text.cast(), len as usize) };
		std::str::from_utf8(bytes).unwrap_or_default()
	};
	state
		.around
		.replace(Surrounding::new(text, at as usize, anchor as usize));
	state.changed.set(true);
	state.dirty.set(true);
}

/// Input purpose or hints changed without focus leaving the field.
unsafe extern "C" fn content_changed(raw: *mut c_void, _: *mut c_void, _: *mut c_void) {
	// SAFETY: `notify` on our live context.
	let (state, private) = unsafe { (state(raw), private(raw)) };
	if private {
		state.around.take();
	}
	state.changed.set(true);
	state.dirty.set(true);
}

/// Wayland limits surrounding text to 4000 bytes. Keep the entire selection
/// and clip both sides at UTF-8 boundaries. WebKit's deletion offsets, unlike
/// its surrounding indices, are UTF-16 units from the start of the selection.
#[derive(Default)]
struct Surrounding {
	text:   String,
	cursor: usize,
	anchor: usize,
}

impl Surrounding {
	fn new(text: &str, cursor: usize, anchor: usize) -> Self {
		const MAX: usize = 4000;
		let (lo, hi) = (cursor.min(anchor), cursor.max(anchor));
		if hi - lo > MAX || !text.is_char_boundary(lo) || !text.is_char_boundary(hi) {
			return Self::default();
		}
		let margin = (MAX - (hi - lo)) / 2;
		let start = text.ceil_char_boundary(
			lo.saturating_sub(margin)
				.min(text.len().saturating_sub(MAX)),
		);
		let end = text.floor_char_boundary((start + MAX).min(text.len()));
		let text = &text[start..end];
		if text.contains('\0') {
			return Self::default();
		}
		Self { text: text.to_owned(), cursor: cursor - start, anchor: anchor - start }
	}

	fn deletion(&self, before: u32, after: u32) -> Option<(i32, u32)> {
		let lo = self.cursor.min(self.anchor);
		let hi = self.cursor.max(self.anchor);
		let start = lo.checked_sub(before as usize)?;
		let end = hi.checked_add(after as usize)?;
		let offset = self.text.get(start..lo)?.encode_utf16().count();
		let count = self.text.get(start..end)?.encode_utf16().count();
		Some((-(offset as i32), count as u32))
	}
}

impl Context {
	pub(super) fn install(
		glib: &'static Glib,
		view: &View,
		dirty: Rc<Cell<bool>>,
	) -> Result<Self, String> {
		let methods = METHODS
			.get_or_init(|| Methods::load(glib))
			.as_ref()
			.map_err(Clone::clone)?;
		// SAFETY: a concrete registered type with no construct properties.
		let raw = unsafe {
			(methods.api.g_object_new_with_properties)(
				methods.kind,
				0,
				std::ptr::null(),
				std::ptr::null(),
			)
		};
		if raw.is_null() {
			return Err("cannot create a WebKit input method context".into());
		}
		let data = Box::into_raw(Box::new(State { dirty, ..State::default() }));
		// SAFETY: the live context owns the box before any WebKit callbacks.
		// Both notify handlers have GObject's (object, spec, data) signature.
		unsafe {
			(methods.api.g_object_set_data_full)(raw, STATE.as_ptr(), data.cast(), release);
			let notify: glib::Callback =
				std::mem::transmute(content_changed as unsafe extern "C" fn(_, _, _));
			for signal in [c"notify::input-purpose", c"notify::input-hints"] {
				glib.connect(raw, signal, notify, std::ptr::null_mut(), None);
			}
			(methods.api.webkit_web_view_set_input_method_context)(view.raw(), raw);
		}
		Ok(Self { raw, glib, methods })
	}

	fn state(&self) -> &State {
		// SAFETY: we keep the object alive throughout this borrow.
		unsafe { state(self.raw) }
	}

	fn sync(&self, text: &ZwpTextInputV3, web: &Web, enable: bool, commits: &mut u32) {
		let state = self.state();
		let rect = web.present.borrow().page();
		let (w, h, _) = web.layout.get();
		let size = match web.page.borrow().as_ref() {
			Some(Page::Gtk(page)) => page.input_size(),
			_ => DSize::new(w.into(), h.into()),
		};
		let (sx, sy) = (rect.w / size.w.max(1.0), rect.h / size.h.max(1.0));
		let caret = state.caret.get();
		let area = [
			(rect.x + sx * caret.x).round() as i32,
			(rect.y + sy * caret.y).round() as i32,
			(sx * caret.w).round().max(1.0) as i32,
			(sy * caret.h).round().max(1.0) as i32,
		];
		let moved = state.last_caret.replace(Some(area)) != Some(area);
		let changed = state.changed.replace(false);
		if !enable && !moved && !changed {
			return;
		}
		if enable {
			text.enable();
		}
		if enable || changed {
			// SAFETY: the window owns a reference to this context.
			if unsafe { private(self.raw) } {
				text.set_content_type(
					ContentHint::HiddenText | ContentHint::SensitiveData,
					ContentPurpose::Password,
				);
			} else {
				text.set_content_type(ContentHint::empty(), ContentPurpose::Normal);
			}
			let around = state.around.borrow();
			text.set_surrounding_text(around.text.clone(), around.cursor as i32, around.anchor as i32);
		}
		text.set_cursor_rectangle(area[0], area[1], area[2], area[3]);
		text.commit();
		*commits = commits.wrapping_add(1);
	}

	fn done(&self, win: &Win, ime: Ime) {
		let state = self.state();
		let emit = self.methods.emit;
		let mut composing = !state.preedit.borrow().is_empty();
		let deletion = ime
			.delete
			.and_then(|(before, after)| state.around.borrow().deletion(before, after));
		let commit = ime.commit.filter(|text| !text.is_empty());
		let preedit = ime.preedit.filter(|(text, ..)| !text.is_empty());
		if !composing
			&& deletion.is_none()
			&& preedit.is_none()
			&& let Some(code) = commit.as_deref().and_then(|text| win.chord_commit(text))
		{
			win.key(code, true, false);
			win.key(code, false, false);
			return;
		}
		// SAFETY: all five signals belong to the live context, return void
		// and take either no arguments, a string copied during emission, or
		// an int and an unsigned int. Never hold a borrow across emission.
		unsafe {
			if let Some((offset, count)) = deletion {
				if composing {
					state.preedit.take();
					emit(self.raw, c"preedit-finished".as_ptr());
					composing = false;
				}
				emit(self.raw, c"delete-surrounding".as_ptr(), offset, count);
			}
			let committed = commit.is_some();
			if let Some(value) = commit {
				let value = std::ffi::CString::new(value).expect("Wayland strings cannot contain NUL");
				emit(self.raw, c"committed".as_ptr(), value.as_ptr());
			}
			if composing && (committed || preedit.is_none()) {
				state.preedit.take();
				emit(self.raw, c"preedit-finished".as_ptr());
				composing = false;
			}
			if let Some((value, begin, _)) = preedit {
				if !composing {
					emit(self.raw, c"preedit-started".as_ptr());
				}
				state.offset.set(preedit_offset(&value, begin));
				state.preedit.replace(value);
				emit(self.raw, c"preedit-changed".as_ptr());
			}
		}
	}
}

fn preedit_offset(text: &str, byte: i32) -> u32 {
	let end = usize::try_from(byte).unwrap_or(text.len()).min(text.len());
	text[..text.floor_char_boundary(end)].encode_utf16().count() as u32
}

impl WebViews {
	/// `true` when the keyboard belongs to a page, not an app text field.
	pub fn sync_ime(
		&self,
		text: &ZwpTextInputV3,
		owner: &Cell<Option<WebViewId>>,
		commits: &mut u32,
	) -> bool {
		let Some(web) = self
			.focused
			.get()
			.filter(|_| self.keyed())
			.and_then(|id| self.find(id))
		else {
			if owner.take().is_some() {
				text.disable();
				text.commit();
				*commits = commits.wrapping_add(1);
			}
			return false;
		};
		let Some(context) = web
			.ime
			.get()
			.filter(|ctx| web.focused.get() && ctx.state().focused.get())
		else {
			// The previous focus may have been a native text field.
			owner.set(None);
			text.disable();
			text.commit();
			*commits = commits.wrapping_add(1);
			return true;
		};
		let reset = context.state().reset.replace(false);
		let enable = owner.replace(Some(web.id)) != Some(web.id) || reset;
		if enable {
			// Hyprland activates fcitx on the disabled -> enabled transition.
			text.disable();
			text.commit();
			*commits = commits.wrapping_add(1);
		}
		context.sync(text, &web, enable, commits);
		true
	}

	/// Do not deliver a batch to another page or to an unfocused editor.
	pub fn ime_done(&self, win: &Win, owner: Option<WebViewId>, ime: Ime) {
		if self.keyed()
			&& self.focused.get() == owner
			&& let Some(web) = owner.and_then(|id| self.find(id))
			&& let Some(context) = web.ime.get()
			&& web.focused.get()
			&& context.state().focused.get()
		{
			context.done(win, ime);
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn page_ime_counts_utf16_not_wayland_bytes() {
		let text = "a𠀀中文b";
		assert_eq!(preedit_offset(text, 5), 3);
		assert_eq!(preedit_offset(text, -1), 6);
		let around = Surrounding::new(text, 5, 5);
		assert_eq!(around.deletion(4, 3), Some((-2, 3)));
		assert_eq!(around.deletion(1, 0), None);
		assert_eq!(around.deletion(0, 100), None);
	}

	#[test]
	fn page_ime_clips_around_a_reversed_selection() {
		let text = "文".repeat(4000);
		for end in [6, 6000, text.len()] {
			let around = Surrounding::new(&text, end, end - 6);
			assert!(around.text.len() <= 4000);
			assert_eq!(&around.text[around.anchor..around.cursor], "文文");
		}
	}
}
