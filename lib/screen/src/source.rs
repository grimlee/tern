//! The platform side of hosting: what a capture backend implements
//! ([`Source`]) and hands its pixels to ([`Sink`]).
//!
//! [`displays`] lists what the host can share and [`open`] starts sharing
//! one: the backend captures on threads or callbacks of its own and calls
//! the [`Sink`] with each frame, while the [`crate::Server`]'s thread calls
//! the [`Source`] to inject input. Dropping the source stops capture; the
//! server releases every key and button it pressed before it does.
//!
//! `STENCIL_SCREEN_SOURCE=synthetic` (or [`force_synthetic`]) replaces the
//! platform with a deterministic test pattern that draws the input it
//! receives.
//! While it is in effect, `STENCIL_SCREEN_OS=mac|windows|linux` overrides
//! the advertised operating system for headless checks, and
//! `STENCIL_SCREEN_MONITORS=none` makes the host one whose monitors are all
//! off: its display cannot be shared, but it offers a virtual one.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::{
	Button, Display, Failure, FailureKind, Os, Rect,
	keys::Code,
	proto::{Cursor, SessionEnv},
};

/// One captured frame, borrowed for the duration of [`Sink::frame`].
#[derive(Clone, Copy, Debug)]
pub struct Frame<'a> {
	/// Width in px (the display's [`Display::width`]).
	pub width:  u32,
	/// Height in px.
	pub height: u32,
	/// Bytes from one row to the next (at least `width × 4`).
	pub stride: usize,
	/// BGRX rows (blue, green, red, then a byte the sink ignores),
	/// `stride × height` bytes.
	pub pixels: &'a [u8],
	/// What changed since the backend's previous frame; empty: unknown, all
	/// of it may have.
	pub dirty:  &'a [Rect],
}

/// Where a backend delivers what it captures: cheap to clone, callable from
/// any thread.
#[derive(Clone)]
pub struct Sink(pub(crate) std::sync::Arc<crate::server::Shared>);

impl Sink {
	/// A new frame of the shared display; the sink copies what changed
	/// before it returns. A size other than the last frame's restarts the
	/// viewer's frame ([`crate::proto::Event::Started`]).
	pub fn frame(&self, frame: &Frame<'_>) {
		self.0.frame(frame);
	}

	/// The pointer's shape changed; `None`: frames include the pointer (or
	/// it is hidden).
	pub fn cursor(&self, cursor: Option<Cursor>) {
		self.0.cursor(cursor);
	}

	/// The host's pointer moved to (`x`, `y`) display px.
	pub fn cursor_at(&self, x: f32, y: f32) {
		self.0.cursor_at(x, y);
	}

	/// Capture stopped for good (the display went away, permission was
	/// revoked): the session reports it and drops the source.
	pub fn fail(&self, failure: Failure) {
		self.0.fail(failure);
	}

	/// The host's displays changed (one came or went, a mode changed): the
	/// session lists them again.
	pub fn displays_changed(&self) {
		self.0.displays_changed();
	}
}

/// A display being shared: injects input into the host's desktop. Methods
/// run on the session's thread; capture runs on the backend's own.
///
/// Coordinates are the shared display's pixels; the backend maps them to its
/// desktop's coordinates (points, the virtual desktop, the portal stream).
pub trait Source: Send {
	/// Moves the pointer to (`x`, `y`), dragging whatever buttons are held.
	///
	/// # Errors
	///
	/// [`crate::FailureKind::InputPermission`] when the host refuses injected
	/// input; others when injection fails.
	fn motion(&mut self, x: f32, y: f32) -> Result<(), Failure>;

	/// Presses or releases `button` where the pointer is.
	///
	/// # Errors
	///
	/// As [`Source::motion`].
	fn button(&mut self, button: Button, down: bool) -> Result<(), Failure>;

	/// Scrolls where the pointer is: positive `dy` down, positive `dx` right;
	/// `lines` (a notched wheel) or pixels.
	///
	/// # Errors
	///
	/// As [`Source::motion`].
	fn wheel(&mut self, dx: f32, dy: f32, lines: bool) -> Result<(), Failure>;

	/// Presses (again while held: a repeat) or releases physical key `code`.
	///
	/// # Errors
	///
	/// As [`Source::motion`].
	fn key(&mut self, code: Code, down: bool) -> Result<(), Failure>;

	/// Types `text` as is, whatever the host's layout.
	///
	/// # Errors
	///
	/// As [`Source::motion`].
	fn text(&mut self, text: &str) -> Result<(), Failure>;

	/// The host clipboard's text when it changed since the last call
	/// (`None`: unchanged, or not text). The session polls it.
	fn clipboard(&mut self) -> Option<String>;

	/// Puts `text` on the host's clipboard.
	///
	/// # Errors
	///
	/// When the host's clipboard refuses it.
	fn set_clipboard(&mut self, text: &str) -> Result<(), Failure>;
}

/// The host's operating system, or the synthetic source's advertised override.
pub fn os() -> Os {
	if synthetic() {
		match std::env::var("STENCIL_SCREEN_OS").as_deref() {
			Ok("mac") => return Os::Mac,
			Ok("windows") => return Os::Windows,
			Ok("linux") => return Os::Linux,
			_ => {},
		}
	}
	if cfg!(target_os = "macos") {
		Os::Mac
	} else if cfg!(windows) {
		Os::Windows
	} else {
		Os::Linux
	}
}

/// What the host can share now (its main display first), in graphical
/// session `session` on Linux (`None`: the one this process is in).
///
/// # Errors
///
/// [`crate::FailureKind::Unsupported`] where nothing can be captured (no
/// graphical session), [`crate::FailureKind::CapturePermission`] when the
/// host's privacy settings hide the displays.
pub fn displays(session: Option<&SessionEnv>) -> Result<Vec<Display>, Failure> {
	if synthetic() {
		return Ok(if monitors_off() {
			crate::synthetic::displays_without_monitor()
		} else {
			crate::synthetic::displays()
		});
	}
	#[cfg(target_os = "linux")]
	{
		crate::linux::displays(session)
	}
	#[cfg(not(target_os = "linux"))]
	{
		let _ = session;
		platform::displays()
	}
}

/// Starts sharing `display` of graphical session `session` (as for
/// [`displays`]) into `sink`.
///
/// # Errors
///
/// As [`displays`], plus [`crate::FailureKind::DisplayGone`] for a display the
/// host no longer has.
pub fn open(
	display: &Display,
	session: Option<&SessionEnv>,
	sink: Sink,
) -> Result<Box<dyn Source>, Failure> {
	if synthetic() {
		if monitors_off() && display.id != Display::VIRTUAL_ID {
			return Err(Failure::new(
				FailureKind::DisplayGone,
				stencil_i18n::tr!("session.display_gone"),
			));
		}
		return Ok(crate::synthetic::open(display, sink));
	}
	#[cfg(target_os = "linux")]
	{
		crate::linux::open(display, session, sink)
	}
	#[cfg(not(target_os = "linux"))]
	{
		let _ = session;
		platform::open(display, sink)
	}
}

/// Set by [`force_synthetic`].
static SYNTHETIC: AtomicBool = AtomicBool::new(false);

/// Makes every later session of this process share the synthetic test
/// pattern, as `STENCIL_SCREEN_SOURCE=synthetic` does for a whole host.
///
/// For tests and in-process golden hosts, which must never capture the real
/// screen.
pub fn force_synthetic() {
	SYNTHETIC.store(true, Ordering::Relaxed);
}

/// Whether the synthetic host's monitors are all off.
fn monitors_off() -> bool {
	std::env::var_os("STENCIL_SCREEN_MONITORS").is_some_and(|v| v == "none")
}

/// Whether the synthetic pattern replaces the platform.
pub(crate) fn synthetic() -> bool {
	SYNTHETIC.load(Ordering::Relaxed)
		|| std::env::var_os("STENCIL_SCREEN_SOURCE").is_some_and(|v| v == "synthetic")
}

#[cfg(target_os = "macos")]
use crate::mac as platform;
#[cfg(windows)]
use crate::win as platform;

/// Hosts without a capture backend.
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod platform {
	use super::{Display, Failure, FailureKind, Sink, Source};

	pub fn displays() -> Result<Vec<Display>, Failure> {
		Err(unsupported())
	}

	pub fn open(_: &Display, _: Sink) -> Result<Box<dyn Source>, Failure> {
		Err(unsupported())
	}

	fn unsupported() -> Failure {
		Failure::new(FailureKind::Unsupported, stencil_i18n::tr!("session.unsupported"))
	}
}
