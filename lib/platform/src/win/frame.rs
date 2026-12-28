//! The custom frame of [`Chrome::Client`](crate::Chrome::Client) windows,
//! the DWM backdrop of windows with a [`Material`], and the bare DWM
//! window of [`Chrome::Bare`](crate::Chrome::Bare) ([`bare`]).
//!
//! The custom frame follows Windows Terminal's (`NonClientIslandWindow`):
//! `WM_NCCALCSIZE` lets default processing lay out the standard frame, then
//! gives the caption and top border to the client area ([`calc_size`]). The
//! side and bottom borders stay non-client, so they resize the window and
//! DWM keeps drawing the window's shadow (and its rounded corners on Windows
//! 11); the top edge resizes from a band of the border's thickness inside
//! the client area ([`hit_test`]). The frame is not extended into the client
//! area (`DwmExtendFrameIntoClientArea` margins stay 0): an extended frame
//! has DWM draw the system caption beneath translucent content, and an empty
//! caption is what makes DWM place the Snap Layouts flyout from
//! `WM_NCHITTEST`'s `HTMAXBUTTON`.
//!
//! The backdrop is `DWMWA_SYSTEMBACKDROP_TYPE` (Windows 11 22H2 and later),
//! drawn behind the whole window. It shows through the pixels a composition
//! swapchain leaves transparent in a window without a redirection surface
//! (`WS_EX_NOREDIRECTIONBITMAP`); `DWMWA_USE_IMMERSIVE_DARK_MODE` tints it
//! dark or light. Earlier versions lack the attribute, so the backdrop is
//! the window's accent policy instead (`SetWindowCompositionAttribute`, as
//! Alacritty and `window-vibrancy` use): Acrylic
//! (`ACCENT_ENABLE_ACRYLICBLURBEHIND`, Windows 10 1803 and 1809; a plain
//! blur before, and from 1903, where Acrylic makes dragging the window lag)
//! for a material, a plain blur (`ACCENT_ENABLE_BLURBEHIND`)
//! for a blur, and none (the desktop sharp) for `Backdrop::Blur(0)` and
//! `Backdrop::Opaque`. The accent also stands in for the system backdrop
//! while the user's Transparency Effects switch is off ([`Effects::Off`]),
//! under which DWM fills system backdrops solid.

use std::{ffi::c_void, mem, sync::LazyLock};

use windows_sys::{
	Win32::{
		Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
		Graphics::{
			Dwm::{
				DWM_SYSTEMBACKDROP_TYPE, DWMNCRP_DISABLED, DWMSBT_MAINWINDOW, DWMSBT_NONE,
				DWMSBT_TRANSIENTWINDOW, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_NCRENDERING_POLICY,
				DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_TRANSITIONS_FORCEDISABLED,
				DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND, DwmSetWindowAttribute,
			},
			Gdi::ScreenToClient,
		},
		System::{
			LibraryLoader::{GetModuleHandleW, GetProcAddress},
			SystemInformation::OSVERSIONINFOW,
		},
		UI::{
			HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi},
			Shell::{
				ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETAUTOHIDEBAREX, ABM_GETSTATE,
				ABS_AUTOHIDE, APPBARDATA, SHAppBarMessage,
			},
			WindowsAndMessaging::{
				DefWindowProcW, GetClientRect, HTCLIENT, HTMAXBUTTON, HTTOP, HTTOPLEFT, HTTOPRIGHT,
				IsZoomed, LWA_ALPHA, NCCALCSIZE_PARAMS, SM_CXPADDEDBORDER, SM_CXSIZEFRAME,
				SM_CYSIZEFRAME, SYSTEM_METRICS_INDEX, SetLayeredWindowAttributes, WM_NCCALCSIZE,
				WM_NCHITTEST,
			},
		},
	},
	core::{BOOL, s, w},
};

use super::{input, window::monitor_rect};
use crate::{Backdrop, Material};

/// How far a maximized window stays off an edge holding an auto-hide
/// taskbar, so the pointer can still reach the edge and reveal it (Windows
/// Terminal's value).
const AUTOHIDE_GAP: i32 = 2;

/// The thickness of the resize border along one axis (`SM_CXSIZEFRAME` or
/// `SM_CYSIZEFRAME` plus the padded border) at `dpi`: how far a maximized
/// window overhangs its monitor, and the top resize band.
fn resize_border(dpi: u32, axis: SYSTEM_METRICS_INDEX) -> i32 {
	// SAFETY: plain system metric queries.
	unsafe { GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi) + GetSystemMetricsForDpi(axis, dpi) }
}

/// `WM_NCCALCSIZE` with a non-zero `wParam` for a custom-frame window:
/// default processing's client rect with the original top edge restored
/// (no caption, no top border). A maximized window's frame overhangs the
/// monitor by the border's thickness, so its top edge moves down by that
/// much, and it keeps [`AUTOHIDE_GAP`] off each edge of its monitor holding
/// an auto-hide taskbar. Returns what the message returns.
///
/// # Safety
///
/// `wparam` and `lparam` must be those of a `WM_NCCALCSIZE` sent to `hwnd`
/// with a non-zero `wparam` (`lparam` points to its `NCCALCSIZE_PARAMS`).
pub unsafe fn calc_size(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
	let params = lparam as *mut NCCALCSIZE_PARAMS;
	// SAFETY: the caller passes the message's writable parameters.
	let top = unsafe { (*params).rgrc[0].top };
	// SAFETY: default processing of the same message lays out the standard
	// frame in place.
	let result = unsafe { DefWindowProcW(hwnd, WM_NCCALCSIZE, wparam, lparam) };
	if result != 0 {
		return result;
	}
	// SAFETY: as above; nothing else refers to the parameters meanwhile.
	let client = unsafe { &mut (*params).rgrc[0] };
	client.top = top;
	// SAFETY: plain queries of this window.
	let (zoomed, dpi) = unsafe { (IsZoomed(hwnd) != 0, GetDpiForWindow(hwnd)) };
	if zoomed {
		client.top += resize_border(dpi, SM_CYSIZEFRAME);
		let gap =
			autohide_edges(monitor_rect(hwnd, false)).map(|bar| if bar { AUTOHIDE_GAP } else { 0 });
		client.left += gap[0];
		client.top += gap[1];
		client.right -= gap[2];
		client.bottom -= gap[3];
	}
	0
}

/// Which edges of `monitor` (left, top, right, bottom) hold an auto-hide
/// taskbar.
fn autohide_edges(monitor: RECT) -> [bool; 4] {
	let mut state = APPBARDATA { cbSize: mem::size_of::<APPBARDATA>() as u32, ..Default::default() };
	// SAFETY: `state` is sized; the message only reads `cbSize`.
	let flags = unsafe { SHAppBarMessage(ABM_GETSTATE, &mut state) };
	if flags & ABS_AUTOHIDE as usize == 0 {
		return [false; 4];
	}
	[ABE_LEFT, ABE_TOP, ABE_RIGHT, ABE_BOTTOM].map(|edge| {
		let mut bar = APPBARDATA {
			cbSize: mem::size_of::<APPBARDATA>() as u32,
			uEdge: edge,
			rc: monitor,
			..Default::default()
		};
		// SAFETY: `bar` is sized and names an edge and monitor; the answer is
		// the auto-hide bar's window, or null.
		unsafe { SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &mut bar) != 0 }
	})
}

/// `WM_NCHITTEST` for a custom-frame window at the screen point packed in
/// `lparam`: default processing's answer outside the client area (the side
/// and bottom borders); inside it `HTTOP`, `HTTOPLEFT` or `HTTOPRIGHT` in a
/// band of the border's thickness along the top edge (not while maximized),
/// `HTMAXBUTTON` over `maximize` (client px), else `HTCLIENT`.
pub fn hit_test(hwnd: HWND, lparam: LPARAM, maximize: Option<RECT>) -> LRESULT {
	// SAFETY: default hit testing of this window at the same point.
	let hit = unsafe { DefWindowProcW(hwnd, WM_NCHITTEST, 0, lparam) };
	if hit != HTCLIENT as LRESULT {
		return hit;
	}
	let (x, y) = input::lparam_point(lparam);
	let mut point = POINT { x, y };
	let mut client = RECT { left: 0, top: 0, right: 0, bottom: 0 };
	// SAFETY: plain queries and conversions of this window.
	let (zoomed, dpi) = unsafe {
		ScreenToClient(hwnd, &mut point);
		GetClientRect(hwnd, &mut client);
		(IsZoomed(hwnd) != 0, GetDpiForWindow(hwnd))
	};
	if !zoomed && point.y < resize_border(dpi, SM_CYSIZEFRAME) {
		let corner = resize_border(dpi, SM_CXSIZEFRAME);
		let edge = if point.x < corner {
			HTTOPLEFT
		} else if point.x >= client.right - corner {
			HTTOPRIGHT
		} else {
			HTTOP
		};
		return edge as LRESULT;
	}
	let on_maximize = maximize.is_some_and(|rect| {
		point.x >= rect.left && point.x < rect.right && point.y >= rect.top && point.y < rect.bottom
	});
	if on_maximize {
		HTMAXBUTTON as LRESULT
	} else {
		HTCLIENT as LRESULT
	}
}

/// The first build with `DWMWA_SYSTEMBACKDROP_TYPE` (Windows 11 22H2).
const SYSTEM_BACKDROP_BUILD: u32 = 22621;

/// The first build whose DWM rounds window corners (Windows 11 21H2).
const ROUNDED_CORNERS_BUILD: u32 = 22000;

/// The first build with the Acrylic accent (Windows 10 1803).
const ACRYLIC_ACCENT_BUILD: u32 = 17134;

/// The first build where the Acrylic accent makes moving and resizing the
/// window lag far behind the pointer (Windows 10 1903, through Windows 11
/// 21H2; `window-vibrancy` documents the same).
const LAGGY_ACRYLIC_BUILD: u32 = 18362;

/// `WINDOWCOMPOSITIONATTRIB::WCA_ACCENT_POLICY`.
const WCA_ACCENT_POLICY: u32 = 19;

/// `ACCENT_STATE::ACCENT_DISABLED`: no backdrop.
const ACCENT_DISABLED: u32 = 0;

/// `ACCENT_STATE::ACCENT_ENABLE_BLURBEHIND`: the desktop blurred.
const ACCENT_ENABLE_BLURBEHIND: u32 = 3;

/// `ACCENT_STATE::ACCENT_ENABLE_ACRYLICBLURBEHIND`: Acrylic (blur, noise,
/// luminosity and the gradient color's tint).
const ACCENT_ENABLE_ACRYLICBLURBEHIND: u32 = 4;

/// The Acrylic accent's tint (`0xAABBGGRR`): a neutral gray at alpha 1,
/// the faintest tint, since Acrylic with alpha 0 renders opaque on some
/// builds.
const ACRYLIC_TINT: u32 = 0x0128_2828;

/// `ACCENT_POLICY`, the data of `WCA_ACCENT_POLICY`.
#[repr(C)]
struct AccentPolicy {
	/// An `ACCENT_*` state.
	state:        u32,
	/// Accent flags (0: the gradient color tints only Acrylic).
	flags:        u32,
	/// The tint, `0xAABBGGRR`.
	color:        u32,
	/// Animation id (unused, 0).
	animation_id: u32,
}

/// `WINDOWCOMPOSITIONATTRIBDATA`, the argument of
/// `SetWindowCompositionAttribute`.
#[repr(C)]
struct CompositionData {
	/// The `WCA_*` attribute.
	attribute: u32,
	/// The attribute's data.
	data:      *mut c_void,
	/// The size of `data` in bytes.
	size:      usize,
}

/// `user32!SetWindowCompositionAttribute`, undocumented.
type SetWindowCompositionAttribute = unsafe extern "system" fn(HWND, *mut CompositionData) -> BOOL;

/// `ntdll!RtlGetVersion`, which unlike `GetVersionExW` reports the real
/// version regardless of the app's manifest.
type RtlGetVersion = unsafe extern "system" fn(*mut OSVERSIONINFOW) -> i32;

/// The system's build number (0 when unknown).
static BUILD: LazyLock<u32> = LazyLock::new(|| {
	// SAFETY: ntdll is loaded in every process; a plain export lookup.
	let found = unsafe {
		let module = GetModuleHandleW(w!("ntdll.dll"));
		if module.is_null() {
			None
		} else {
			GetProcAddress(module, s!("RtlGetVersion"))
		}
	};
	let Some(found) = found else { return 0 };
	// SAFETY: the export has `RtlGetVersion`'s documented signature.
	let get_version =
		unsafe { mem::transmute::<unsafe extern "system" fn() -> isize, RtlGetVersion>(found) };
	let mut info = OSVERSIONINFOW {
		dwOSVersionInfoSize: mem::size_of::<OSVERSIONINFOW>() as u32,
		..Default::default()
	};
	// SAFETY: `info` is sized; the call fills it in.
	if unsafe { get_version(&mut info) } == 0 {
		info.dwBuildNumber
	} else {
		0
	}
});

/// `user32!SetWindowCompositionAttribute`, where the system has it.
static SET_COMPOSITION_ATTRIBUTE: LazyLock<Option<SetWindowCompositionAttribute>> =
	LazyLock::new(|| {
		// SAFETY: user32 is loaded in every windowed process; a plain export
		// lookup.
		let found = unsafe {
			let module = GetModuleHandleW(w!("user32.dll"));
			if module.is_null() {
				None
			} else {
				GetProcAddress(module, s!("SetWindowCompositionAttribute"))
			}
		}?;
		// SAFETY: the export has `SetWindowCompositionAttribute`'s signature
		// (undocumented, stable since Windows 7); user32 stays loaded.
		Some(unsafe {
			mem::transmute::<unsafe extern "system" fn() -> isize, SetWindowCompositionAttribute>(
				found,
			)
		})
	});

/// The user's Transparency Effects switch, as a window's backdrop follows
/// it ([`set_backdrop`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effects {
	/// DWM draws its system backdrops.
	On,
	/// DWM would fill its system backdrops solid: the accent policy's blur
	/// draws in their place (dragging or resizing the window may stutter
	/// with it from 22H2 on, a price only this setting pays).
	Off,
}

/// Has the system draw `backdrop` behind `hwnd`, a window of `material`
/// without a redirection surface: the DWM system backdrop on Windows 11
/// 22H2 and later ([`backdrop_type`]), the accent policy before and while
/// `effects` are [`Effects::Off`] ([`accent_state`]).
///
/// A `fullscreen` window gets no accent: DWM draws the accent's blur over
/// the window's rect grown by the blur's reach, which for a window covering
/// its monitor spills onto the neighbouring monitor (Windows 10). The
/// system backdrop stays inside the window, so it is kept.
pub fn set_backdrop(
	hwnd: HWND,
	material: Material,
	backdrop: Backdrop,
	fullscreen: bool,
	effects: Effects,
) {
	let build = *BUILD;
	if build >= SYSTEM_BACKDROP_BUILD {
		let system = match effects {
			Effects::On => backdrop_type(material, backdrop),
			Effects::Off => DWMSBT_NONE,
		};
		set_attribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &system);
		if effects == Effects::On {
			return;
		}
	}
	if fullscreen {
		set_accent(hwnd, ACCENT_DISABLED);
	} else {
		set_accent(hwnd, accent_state(build, backdrop));
	}
}

/// Clears the accent [`set_backdrop`] drew with [`Effects::Off`] on Windows
/// 11 22H2 and later, as the switch comes back on and the system backdrop
/// takes over again. Earlier versions keep theirs: it is their backdrop.
#[cfg(not(feature = "reduce-transparency"))]
pub fn drop_accent(hwnd: HWND) {
	if *BUILD >= SYSTEM_BACKDROP_BUILD {
		set_accent(hwnd, ACCENT_DISABLED);
	}
}

/// The accent for `backdrop` on `build` (before Windows 11 22H2): Acrylic
/// for the material on Windows 10 1803 and 1809, a plain blur otherwise
/// (Acrylic is missing before; from 1903 it makes dragging the window
/// crawl, [`LAGGY_ACRYLIC_BUILD`]), a plain blur for any non-zero blur (the
/// accent takes no radius), none for `Backdrop::Blur(0)` and
/// `Backdrop::Opaque`.
const fn accent_state(build: u32, backdrop: Backdrop) -> u32 {
	match backdrop {
		Backdrop::Material if build >= ACRYLIC_ACCENT_BUILD && build < LAGGY_ACRYLIC_BUILD => {
			ACCENT_ENABLE_ACRYLICBLURBEHIND
		},
		Backdrop::Material | Backdrop::Blur(1..) => ACCENT_ENABLE_BLURBEHIND,
		Backdrop::Blur(0) | Backdrop::Opaque => ACCENT_DISABLED,
	}
}

/// Sets the accent policy of `hwnd` to `state` (Acrylic tinted with
/// [`ACRYLIC_TINT`]); a system without `SetWindowCompositionAttribute`
/// leaves the window as it was.
fn set_accent(hwnd: HWND, state: u32) {
	let Some(set) = *SET_COMPOSITION_ATTRIBUTE else {
		return;
	};
	let color = if state == ACCENT_ENABLE_ACRYLICBLURBEHIND {
		ACRYLIC_TINT
	} else {
		0
	};
	let mut policy = AccentPolicy { state, flags: 0, color, animation_id: 0 };
	let mut data = CompositionData {
		attribute: WCA_ACCENT_POLICY,
		data:      (&raw mut policy).cast::<c_void>(),
		size:      mem::size_of::<AccentPolicy>(),
	};
	// SAFETY: `data` points at a sized `ACCENT_POLICY`, read before the call
	// returns.
	unsafe { set(hwnd, &mut data) };
}

/// The system backdrop for `backdrop` in a window of `material`: Mica
/// (`DWMSBT_MAINWINDOW`) for [`Material::Sidebar`], Acrylic
/// (`DWMSBT_TRANSIENTWINDOW`) for [`Material::Hud`] and for any blur (DWM
/// takes no radius), none for `Backdrop::Blur(0)` and `Backdrop::Opaque`.
const fn backdrop_type(material: Material, backdrop: Backdrop) -> DWM_SYSTEMBACKDROP_TYPE {
	match backdrop {
		Backdrop::Material => match material {
			Material::Sidebar => DWMSBT_MAINWINDOW,
			Material::Hud => DWMSBT_TRANSIENTWINDOW,
		},
		Backdrop::Blur(0) | Backdrop::Opaque => DWMSBT_NONE,
		Backdrop::Blur(_) => DWMSBT_TRANSIENTWINDOW,
	}
}

/// Whether DWM rounds a framed window's corners: Windows 11 does, Windows 10
/// leaves them square.
pub fn rounds_corners() -> bool {
	*BUILD >= ROUNDED_CORNERS_BUILD
}

/// Asks for rounded corners (Windows 11; ignored before), which Windows 11
/// may otherwise skip for a window whose frame the app lays out.
pub fn round_corners(hwnd: HWND) {
	set_attribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &DWMWCP_ROUND);
}

/// Strips a [`Chrome::Bare`](crate::Chrome::Bare) window to the app's
/// pixels: square corners and no border color (Windows 11), no system
/// backdrop, no non-client rendering (the DWM shadow) and no show and hide
/// animations. A system without an attribute ignores it.
pub fn bare(hwnd: HWND) {
	set_attribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &DWMWCP_DONOTROUND);
	// `COLORREF` `0xFFFFFFFE`, the same 32 bits as an `i32`.
	set_attribute(hwnd, DWMWA_BORDER_COLOR, &(DWMWA_COLOR_NONE as i32));
	set_attribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &DWMSBT_NONE);
	set_attribute(hwnd, DWMWA_NCRENDERING_POLICY, &DWMNCRP_DISABLED);
	set_attribute(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, &1);
}

/// Shows a layered window as its content, fully opaque: a layered window
/// shows nothing until its attributes are set. The alpha of its
/// `DirectComposition` content still applies.
pub fn show_layered(hwnd: HWND) {
	// SAFETY: plain attribute change of a layered window of this thread.
	unsafe { SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA) };
}

/// Sets the DWM attribute `attribute` of `hwnd` to the `i32` `value`; a
/// system without the attribute leaves the window as it was.
fn set_attribute(hwnd: HWND, attribute: i32, value: &i32) {
	// SAFETY: every attribute set here takes one 32-bit value (an enum, a
	// `BOOL` or a `COLORREF`), whose size is passed.
	unsafe {
		DwmSetWindowAttribute(
			hwnd,
			attribute as u32,
			(value as *const i32).cast::<c_void>(),
			mem::size_of::<i32>() as u32,
		)
	};
}
