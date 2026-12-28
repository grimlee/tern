//! A deterministic stand-in for the platform
//! (`STENCIL_SCREEN_SOURCE=synthetic`).
//!
//! One 1280 × 800 display showing a desktop-like [`Scene`] that draws the
//! input it receives, so a viewer (or a test) sees its input land: a marker
//! at each button press, lit indicators for held buttons and keys, a block
//! per typed character, stripes that scroll with the wheel. No clock and no
//! randomness: the same input gives the same pixels.

use crate::{
	Button, Buttons, Display, Failure, Rect,
	keys::Code,
	proto::Cursor,
	source::{Frame, Sink, Source},
};

/// The display's width.
pub const WIDTH: u32 = 1280;
/// The display's height.
pub const HEIGHT: u32 = 800;

/// The menu bar strip across the top.
const MENU: Rect = Rect { x: 0, y: 0, width: WIDTH, height: 24 };
/// The first held-button indicator (one per [`Button::ALL`], 32 px apart).
const BUTTONS: Rect = Rect { x: 1110, y: 4, width: 24, height: 16 };
/// The window whose text area counts typed characters.
const EDITOR: Rect = Rect { x: 80, y: 80, width: 520, height: 360 };
/// The editor's text area: [`TEXT_COLS`] × [`TEXT_ROWS`] cells.
const TEXT: Rect =
	Rect { x: 100, y: 124, width: TEXT_COLS * 12, height: TEXT_ROWS * 16 };
/// Text cells a row.
const TEXT_COLS: u32 = 40;
/// Text rows.
const TEXT_ROWS: u32 = 18;
/// The window whose stripes follow the wheel.
const SCROLLER: Rect = Rect { x: 680, y: 120, width: 480, height: 300 };
/// The scroller's striped body.
const STRIPES: Rect = Rect { x: 688, y: 152, width: 464, height: 260 };
/// A window with a smooth gradient (photographic tiles).
const PHOTO: Rect = Rect { x: 200, y: 480, width: 360, height: 220 };
/// The panel behind the held-key cells.
const KEY_PANEL: Rect = Rect { x: 50, y: 736, width: 1180, height: 40 };
/// The held-key cell of HID usage 0 (usage `n` is `5n` px to its right).
const KEY_CELL: Rect = Rect { x: 60, y: 744, width: 4, height: 24 };
/// A window's title bar height.
const TITLE: u32 = 24;
/// Side of a button-press marker.
const MARKER: u32 = 9;
/// Wheel px a line scrolls.
const LINE: f32 = 16.0;

/// The character key `code` types unshifted on a US layout: letters,
/// digits, space and punctuation; `None` for every other key.
fn typed_char(code: Code) -> Option<char> {
	const PUNCTUATION: &[u8; 11] = b"-=[]\\#;'`,.";
	let usage = code.0;
	let c = match usage {
		0x04..=0x1d => b'a' + (usage - 0x04) as u8,
		0x1e..=0x26 => b'1' + (usage - 0x1e) as u8,
		0x27 => b'0',
		0x2c => b' ',
		0x2d..=0x37 => PUNCTUATION[usize::from(usage - 0x2d)],
		0x38 => b'/',
		_ => return None,
	};
	Some(char::from(c))
}

/// The stand-in's one display.
pub fn displays() -> Vec<Display> {
	vec![Display {
		id:      "synthetic".into(),
		name:    stencil_i18n::tr!("synthetic.display_name").into_owned(),
		width:   WIDTH,
		height:  HEIGHT,
		scale:   1.0,
		primary: true,
	}]
}

/// The stand-in's displays with every monitor off: its own, which cannot be
/// shared then, and a virtual one.
pub fn displays_without_monitor() -> Vec<Display> {
	let mut displays = displays();
	displays.push(Display {
		id:      Display::VIRTUAL_ID.into(),
		name:    stencil_i18n::tr!("virtual.display_name").into_owned(),
		width:   WIDTH,
		height:  HEIGHT,
		scale:   1.0,
		primary: false,
	});
	displays
}

/// Shares the test pattern into `sink` (whichever display was asked for).
pub fn open(display: &Display, sink: Sink) -> Box<dyn Source> {
	let _ = display;
	let scene = Scene::new();
	sink.cursor(Some(arrow()));
	sink.frame(&Frame {
		width:  WIDTH,
		height: HEIGHT,
		stride: WIDTH as usize * 4,
		pixels: scene.pixels(),
		dirty:  &[],
	});
	Box::new(Synthetic { sink, scene, clipboard: None })
}

/// The synthetic source: a [`Scene`] that redraws into the sink as input
/// arrives, on the session's thread.
struct Synthetic {
	/// Where frames go.
	sink:      Sink,
	/// What it shows.
	scene:     Scene,
	/// The "host" clipboard, until polled.
	clipboard: Option<String>,
}

impl Synthetic {
	/// Hands the sink the scene with `dirty` changed.
	fn push(&self, dirty: &[Rect]) {
		if dirty.is_empty() {
			return;
		}
		self.sink.frame(&Frame {
			width: WIDTH,
			height: HEIGHT,
			stride: WIDTH as usize * 4,
			pixels: self.scene.pixels(),
			dirty,
		});
	}
}

impl Source for Synthetic {
	fn motion(&mut self, x: f32, y: f32) -> Result<(), Failure> {
		self.scene.motion(x, y);
		self.sink.cursor_at(x, y);
		Ok(())
	}

	fn button(&mut self, button: Button, down: bool) -> Result<(), Failure> {
		let dirty = self.scene.button(button, down);
		self.push(&dirty);
		Ok(())
	}

	fn wheel(&mut self, dx: f32, dy: f32, lines: bool) -> Result<(), Failure> {
		let dirty = self.scene.wheel(dx, dy, lines);
		self.push(&[dirty]);
		Ok(())
	}

	fn key(&mut self, code: Code, down: bool) -> Result<(), Failure> {
		let dirty = self.scene.key(code, down);
		self.push(&dirty);
		Ok(())
	}

	fn text(&mut self, text: &str) -> Result<(), Failure> {
		let dirty = self.scene.text(text);
		self.push(dirty.as_slice());
		Ok(())
	}

	fn clipboard(&mut self) -> Option<String> {
		self.clipboard.take()
	}

	fn set_clipboard(&mut self, text: &str) -> Result<(), Failure> {
		self.clipboard = Some(text.to_owned());
		Ok(())
	}
}

/// The synthetic desktop: BGRX pixels plus the input state they show.
pub struct Scene {
	/// BGRX rows, [`WIDTH`] × 4 bytes apart.
	pixels:  Vec<u8>,
	/// Keys held, by HID usage.
	keys:    Vec<bool>,
	/// Buttons held.
	buttons: Buttons,
	/// Where the pointer is.
	pointer: stencil_math::Vec2,
	/// Characters typed.
	typed:   u32,
	/// Wheel px scrolled (right, down).
	scroll:  stencil_math::Vec2,
}

impl Scene {
	/// The desktop before any input.
	pub fn new() -> Self {
		let mut scene = Self {
			pixels:  vec![0; WIDTH as usize * HEIGHT as usize * 4],
			keys:    vec![false; usize::from(u16::MAX) + 1],
			buttons: Buttons::default(),
			pointer: stencil_math::Vec2::ZERO,
			typed:   0,
			scroll:  stencil_math::Vec2::ZERO,
		};
		scene.fill(Rect { x: 0, y: 0, width: WIDTH, height: HEIGHT }, desktop);
		scene.fill(MENU, |_, _| [232, 232, 236]);
		for button in Button::ALL {
			scene.indicator(button);
		}
		for window in [EDITOR, SCROLLER, PHOTO] {
			scene.fill(window, |_, _| [250, 250, 250]);
			scene.fill(Rect { height: TITLE, ..window }, |_, _| [58, 62, 72]);
		}
		scene.fill(TEXT, |_, _| [236, 236, 240]);
		scene.stripes();
		let body = Rect { y: PHOTO.y + TITLE, height: PHOTO.height - TITLE, ..PHOTO };
		scene.fill(body, |x, y| {
			let (x, y) = (x - body.x, y - body.y);
			[
				(x * 255 / body.width) as u8,
				(y * 255 / body.height) as u8,
				(255 - (x + y) * 255 / (body.width + body.height)) as u8,
			]
		});
		scene.fill(KEY_PANEL, |_, _| [20, 20, 24]);
		for usage in 0..=0xe7 {
			scene.key_cell(usage);
		}
		scene
	}

	/// BGRX rows, [`WIDTH`] × 4 bytes apart.
	pub fn pixels(&self) -> &[u8] {
		&self.pixels
	}

	/// The pointer moved (nothing to draw: the pointer is a cursor shape).
	pub const fn motion(&mut self, x: f32, y: f32) {
		self.pointer = stencil_math::Vec2::new(x, y);
	}

	/// A button went down or up: a marker where it went down, and its
	/// indicator. Returns what changed.
	pub fn button(&mut self, button: Button, down: bool) -> Vec<Rect> {
		let bit = button.bit().0;
		self.buttons.0 = if down {
			self.buttons.0 | bit
		} else {
			self.buttons.0 & !bit
		};
		let mut dirty = vec![self.indicator(button)];
		if down {
			let pointer = self.pointer;
			let x = pointer.x.round().clamp(-1e6, 1e6) as i64;
			let y = pointer.y.round().clamp(-1e6, 1e6) as i64;
			let half = i64::from(MARKER / 2);
			let x0 = (x - half).clamp(0, i64::from(WIDTH - MARKER)) as u32;
			let y0 = (y - half).clamp(0, i64::from(HEIGHT - MARKER)) as u32;
			let marker = Rect { x: x0, y: y0, width: MARKER, height: MARKER };
			let color = button_color(button);
			self.fill(marker, |_, _| color);
			dirty.push(marker);
		}
		dirty
	}

	/// Key `code` went down or up: its cell lights while held, and a
	/// character key going down (again: a repeat) types a block as a
	/// keyboard types its character, unless Control or Command is held (a
	/// chord types nothing). Returns what changed.
	pub fn key(&mut self, code: Code, down: bool) -> Vec<Rect> {
		self.keys[usize::from(code.0)] = down;
		let mut dirty = Vec::with_capacity(2);
		if code.0 <= 0xe7 {
			dirty.push(self.key_cell(code.0));
		}
		let chord = [0xe0, 0xe3, 0xe4, 0xe7].iter().any(|&m| self.keys[m]);
		if down
			&& !chord
			&& let Some(c) = typed_char(code)
		{
			self.type_block(c);
			dirty.push(TEXT);
		}
		dirty
	}

	/// Text typed: a block per character, in the next cells of the text area.
	/// Returns what changed.
	pub fn text(&mut self, text: &str) -> Option<Rect> {
		for c in text.chars() {
			self.type_block(c);
		}
		(!text.is_empty()).then_some(TEXT)
	}

	/// Draws character `c`'s block (its color from the character) in the
	/// text area's next cell.
	fn type_block(&mut self, c: char) {
		let cell = self.typed % (TEXT_COLS * TEXT_ROWS);
		self.typed = self.typed.wrapping_add(1);
		let block = Rect {
			x:      TEXT.x + (cell % TEXT_COLS) * 12 + 1,
			y:      TEXT.y + (cell / TEXT_COLS) * 16 + 1,
			width:  10,
			height: 14,
		};
		let c = c as u32;
		let color = [(c * 53 % 200 + 55) as u8, (c * 97 % 200 + 55) as u8, (c * 31 % 200 + 55) as u8];
		self.fill(block, |_, _| color);
	}

	/// A scroll: the stripes move with it. Returns what changed.
	pub fn wheel(&mut self, dx: f32, dy: f32, lines: bool) -> Rect {
		let unit = if lines { LINE } else { 1.0 };
		self.scroll.x += dx * unit;
		self.scroll.y += dy * unit;
		self.stripes();
		STRIPES
	}

	/// Draws the stripes at the current scroll.
	fn stripes(&mut self) {
		let [sx, sy] = self
			.scroll
			.to_array()
			.map(|v| (v.floor() as i64).rem_euclid(32) as u32);
		self.fill(STRIPES, |x, y| {
			let (x, y) = (x - STRIPES.x + sx, y - STRIPES.y + sy);
			if (x / 16 + y / 16).is_multiple_of(2) {
				[40, 120, 200]
			} else {
				[230, 240, 250]
			}
		});
	}

	/// Draws `button`'s indicator; returns where.
	fn indicator(&mut self, button: Button) -> Rect {
		let rect = Rect { x: BUTTONS.x + button as u32 * 32, ..BUTTONS };
		let color = if self.buttons.has(button) {
			button_color(button)
		} else {
			[200, 200, 206]
		};
		self.fill(rect, |_, _| color);
		rect
	}

	/// Draws the held-key cell of HID `usage`; returns where.
	fn key_cell(&mut self, usage: u16) -> Rect {
		let rect = Rect { x: KEY_CELL.x + u32::from(usage) * 5, ..KEY_CELL };
		let color = if self.keys[usize::from(usage)] {
			[255, 214, 10]
		} else {
			[52, 52, 60]
		};
		self.fill(rect, |_, _| color);
		rect
	}

	/// Paints `rect` with `rgb(x, y)`.
	fn fill(&mut self, rect: Rect, rgb: impl Fn(u32, u32) -> [u8; 3]) {
		for y in rect.y..rect.y + rect.height {
			let row = &mut self.pixels
				[(y * WIDTH + rect.x) as usize * 4..(y * WIDTH + rect.x + rect.width) as usize * 4];
			for (px, x) in row.as_chunks_mut::<4>().0.iter_mut().zip(rect.x..) {
				let [r, g, b] = rgb(x, y);
				*px = [b, g, r, 0xff];
			}
		}
	}
}

/// The desktop behind the windows: bands of a vertical gradient, a grid.
const fn desktop(x: u32, y: u32) -> [u8; 3] {
	if x.is_multiple_of(80) || y.is_multiple_of(80) {
		return [64, 76, 116];
	}
	let band = (y / 100 % 2) as u8 * 8;
	[
		(24 + y * 40 / HEIGHT) as u8 + band,
		(36 + x * 40 / WIDTH) as u8,
		(80 + y * 70 / HEIGHT) as u8 + band,
	]
}

/// A button's marker and indicator color.
const fn button_color(button: Button) -> [u8; 3] {
	match button {
		Button::Left => [230, 40, 40],
		Button::Middle => [40, 200, 70],
		Button::Right => [40, 90, 230],
		Button::Back => [230, 150, 20],
		Button::Forward => [170, 50, 210],
	}
}

/// The pointer: a classic arrow, hotspot at its tip.
fn arrow() -> Cursor {
	const ART: [&[u8; 11]; 17] = [
		b"X..........",
		b"XX.........",
		b"X#X........",
		b"X##X.......",
		b"X###X......",
		b"X####X.....",
		b"X#####X....",
		b"X######X...",
		b"X#######X..",
		b"X########X.",
		b"X#####XXXXX",
		b"X##X##X....",
		b"X#X.X##X...",
		b"XX..X##X...",
		b"X....X##X..",
		b".....X##X..",
		b"......XX...",
	];
	let rgba = ART
		.iter()
		.flat_map(|row| row.iter())
		.flat_map(|&c| match c {
			b'X' => [0, 0, 0, 255],
			b'#' => [255, 255, 255, 255],
			_ => [0, 0, 0, 0],
		})
		.collect();
	Cursor { width: 11, height: 17, hotspot: [0, 0], rgba }
}
