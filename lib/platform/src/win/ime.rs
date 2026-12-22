//! Input Method Manager (IMM32): enabling the IME only while a text field is
//! focused, reading the composition, and placing the IME windows at the
//! caret. The composition is drawn inline by the app, so the system's own
//! composition window is suppressed.

use std::ptr;

use windows_sys::Win32::{
	Foundation::{HWND, POINT, RECT},
	UI::Input::Ime::{
		ATTR_TARGET_CONVERTED, ATTR_TARGET_NOTCONVERTED, CANDIDATEFORM, CFS_EXCLUDE, CFS_POINT,
		COMPOSITIONFORM, CPS_CANCEL, GCS_COMPATTR, GCS_COMPSTR, GCS_CURSORPOS, GCS_RESULTSTR, HIMC,
		IACE_DEFAULT, IME_COMPOSITION_STRING, ImmAssociateContextEx, ImmGetCompositionStringW,
		ImmGetContext, ImmNotifyIME, ImmReleaseContext, ImmSetCandidateWindow,
		ImmSetCompositionWindow, NI_COMPOSITIONSTR,
	},
};

use crate::input::utf16_to_byte;

/// Runs `f` with the window's input context; `None` when it has none (IME
/// disabled).
fn with_context<R>(hwnd: HWND, f: impl FnOnce(HIMC) -> R) -> Option<R> {
	// SAFETY: `hwnd` is a live window of this thread.
	let context = unsafe { ImmGetContext(hwnd) };
	if context.is_null() {
		return None;
	}
	let result = f(context);
	// SAFETY: releases the context obtained above.
	unsafe { ImmReleaseContext(hwnd, context) };
	Some(result)
}

/// Enables (the window's default input context) or disables (no context)
/// the IME for `hwnd`.
pub fn enable(hwnd: HWND, on: bool) {
	let flags = if on { IACE_DEFAULT } else { 0 };
	// SAFETY: `hwnd` is a live window of this thread; a null context with
	// these flags restores or removes the default one.
	unsafe { ImmAssociateContextEx(hwnd, ptr::null_mut(), flags) };
}

/// Cancels the composition in progress.
pub fn cancel(hwnd: HWND) {
	with_context(hwnd, |context| {
		// SAFETY: `context` is valid for this call.
		unsafe { ImmNotifyIME(context, NI_COMPOSITIONSTR, CPS_CANCEL, 0) };
	});
}

/// Anchors the composition window at the caret and keeps the candidate
/// window clear of it (`caret` in client px).
pub fn place(hwnd: HWND, caret: RECT) {
	with_context(hwnd, |context| {
		let composition = COMPOSITIONFORM {
			dwStyle:      CFS_POINT,
			ptCurrentPos: POINT { x: caret.left, y: caret.top },
			rcArea:       caret,
		};
		let candidate = CANDIDATEFORM {
			dwIndex:      0,
			dwStyle:      CFS_EXCLUDE,
			ptCurrentPos: POINT { x: caret.left, y: caret.bottom },
			rcArea:       caret,
		};
		// SAFETY: `context` is valid for this call; the forms are read only.
		unsafe {
			ImmSetCompositionWindow(context, &composition);
			ImmSetCandidateWindow(context, &candidate);
		}
	});
}

/// The raw bytes of composition string `kind`.
fn read(context: HIMC, kind: IME_COMPOSITION_STRING) -> Vec<u8> {
	// SAFETY: a null buffer asks for the size in bytes.
	let size = unsafe { ImmGetCompositionStringW(context, kind, ptr::null_mut(), 0) };
	let Ok(size) = u32::try_from(size) else {
		return Vec::new();
	};
	let mut bytes = vec![0u8; size as usize];
	// SAFETY: `bytes` holds `size` bytes.
	let read = unsafe { ImmGetCompositionStringW(context, kind, bytes.as_mut_ptr().cast(), size) };
	bytes.truncate(usize::try_from(read).unwrap_or(0));
	bytes
}

/// UTF-16 code units of composition string `kind`.
fn read_wide(context: HIMC, kind: IME_COMPOSITION_STRING) -> Vec<u16> {
	read(context, kind)
		.as_chunks::<2>()
		.0
		.iter()
		.map(|&pair| u16::from_le_bytes(pair))
		.collect()
}

/// Composition change flags that update the inline preedit string, target
/// clause highlight, or composition caret.
const PREEDIT_FLAGS: u32 = GCS_COMPSTR | GCS_COMPATTR | GCS_CURSORPOS;

/// Whether `WM_IME_COMPOSITION` change `flags` may change the preedit: IMEs
/// moving the caret or switching conversion clauses often set only
/// `GCS_CURSORPOS` or `GCS_COMPATTR`, and some clear the composition (or
/// change it without saying what) with no flags at all, so those read the
/// composition as it is now.
const fn updates_preedit(flags: u32) -> bool {
	flags == 0 || flags & PREEDIT_FLAGS != 0
}

/// A `WM_IME_COMPOSITION` update.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Update {
	/// Committed text (`GCS_RESULTSTR`).
	pub result:  Option<String>,
	/// The composition after the commit (empty when it ended) with its
	/// selected byte range, when the change flags say it may have changed.
	pub preedit: Option<(String, Option<(usize, usize)>)>,
}

/// Reads what a `WM_IME_COMPOSITION` with change flags `flags` reports.
pub fn update(hwnd: HWND, flags: u32) -> Update {
	with_context(hwnd, |context| {
		let result = (flags & GCS_RESULTSTR != 0)
			.then(|| String::from_utf16_lossy(&read_wide(context, GCS_RESULTSTR)));
		let preedit = updates_preedit(flags).then(|| {
			let wide = read_wide(context, GCS_COMPSTR);
			let text = String::from_utf16_lossy(&wide);
			let attributes = read(context, GCS_COMPATTR);
			// SAFETY: a null buffer with `GCS_CURSORPOS` returns the caret.
			let cursor =
				unsafe { ImmGetCompositionStringW(context, GCS_CURSORPOS, ptr::null_mut(), 0) };
			let selection = selection(&attributes, usize::try_from(cursor).ok(), wide.len())
				.map(|(start, end)| (utf16_to_byte(&text, start), utf16_to_byte(&text, end)));
			(text, selection)
		});
		Update { result, preedit }
	})
	.unwrap_or_default()
}

/// The IME's selection in UTF-16 units: the target clause (the one being
/// converted), else the collapsed caret, else the end.
fn selection(attributes: &[u8], cursor: Option<usize>, len: usize) -> Option<(usize, usize)> {
	if len == 0 {
		return None;
	}
	let target = |attribute: &u8| {
		u32::from(*attribute) == ATTR_TARGET_CONVERTED
			|| u32::from(*attribute) == ATTR_TARGET_NOTCONVERTED
	};
	if let Some(start) = attributes.iter().position(target) {
		let end = attributes[start..]
			.iter()
			.position(|attribute| !target(attribute))
			.map_or(attributes.len(), |offset| start + offset);
		return Some((start, end.min(len)));
	}
	let caret = cursor.unwrap_or(len).min(len);
	Some((caret, caret))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn selection_prefers_the_target_clause_then_the_caret() {
		let converted = ATTR_TARGET_CONVERTED as u8;
		assert_eq!(selection(&[0, converted, converted, 0], Some(4), 4), Some((1, 3)));
		assert_eq!(selection(&[0, 0, converted], Some(0), 3), Some((2, 3)));
		assert_eq!(selection(&[0, 0], Some(1), 2), Some((1, 1)));
		assert_eq!(selection(&[], None, 2), Some((2, 2)));
		assert_eq!(selection(&[], Some(0), 0), None);
	}

	#[test]
	fn preedit_updates_on_text_attribute_or_cursor_changes() {
		assert!(updates_preedit(0));
		assert!(!updates_preedit(GCS_RESULTSTR));
		assert!(updates_preedit(GCS_COMPSTR));
		assert!(updates_preedit(GCS_COMPATTR));
		assert!(updates_preedit(GCS_CURSORPOS));
		assert!(updates_preedit(GCS_COMPATTR | GCS_CURSORPOS));
		assert!(updates_preedit(GCS_RESULTSTR | GCS_CURSORPOS));
	}
}
