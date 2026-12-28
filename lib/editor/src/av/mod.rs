//! Native GPU audio and video players (`AudioView`, `VideoView`) backed by
//! `stencil-av`.

mod audio;
mod video;

use std::{cell::RefCell, path::Path, rc::Rc};

use stencil_color::Rgba;
use stencil_icons::{Icon, IconHandle};
use stencil_kit::decorative_icon;
use stencil_math::Rect;
use stencil_ui::{
	Document, Event, Keymap, NodeId, PaintCx, Painted, PointerButton, VarColor,
	gfx::{self, Radii},
};

pub use self::{
	audio::{AudioHandle, AudioView},
	video::{Handoff, VideoHandle, VideoTexture, VideoView, copy_video_frame},
};

/// Playback speed steps cycled by the transport speed button.
pub(crate) const RATES: &[f32] = &[0.5, 0.75, 1.0, 1.25, 1.5, 2.0];

/// Maximum decoded cover-art dimension on either side (px).
const COVER_MAX_PX: u32 = 512;

/// Premultiplied cover-art bitmap decoded off the UI thread.
pub(crate) struct CoverBitmap {
	pub(crate) width:  u32,
	pub(crate) height: u32,
	pub(crate) pixels: Vec<u8>,
}

/// Decodes embedded cover-art bytes to a premultiplied RGBA8 bitmap capped at
/// [`COVER_MAX_PX`] on either edge.
pub(crate) fn decode_cover_art(bytes: &[u8]) -> Option<CoverBitmap> {
	let format = stencil_image::Format::sniff(bytes)?;
	let limits = stencil_image::Limits { side: 4096, pixels: 16_000_000 };
	let bitmap = stencil_image::decode(format, bytes, limits).ok()?;
	let mut bitmap = bitmap.premultiply();
	while (bitmap.width > COVER_MAX_PX || bitmap.height > COVER_MAX_PX)
		&& bitmap.width > 1
		&& bitmap.height > 1
	{
		bitmap = stencil_image::halve(&bitmap);
	}
	Some(CoverBitmap {
		width:  bitmap.width,
		height: bitmap.height,
		pixels: bytemuck::allocation::cast_vec(bitmap.pixels),
	})
}

/// Returns the next playback speed in [`RATES`], wrapping back to `0.5`.
pub(crate) fn next_rate(current: f32) -> f32 {
	for &rate in RATES {
		if rate > current + 0.01 {
			return rate;
		}
	}
	RATES[0]
}

/// Formats a playback rate as e.g. `"0.5×"`, `"0.75×"`, `"1×"`, `"1.25×"`,
/// `"1.5×"`, `"2×"`.
pub(crate) fn format_rate(rate: f32) -> String {
	if (rate - rate.round()).abs() < 0.005 {
		format!("{}×", rate.round() as i32)
	} else {
		let s = format!("{rate:.2}");
		let trimmed = s.trim_end_matches('0').trim_end_matches('.');
		format!("{trimmed}×")
	}
}

/// Formats seconds as `MM:SS` or `H:MM:SS` (e.g. `"01:23"`, `"00:05"`,
/// `"1:04:12"`).
pub(crate) fn format_timecode(secs: f64) -> String {
	if !secs.is_finite() || secs <= 0.0 {
		return String::from("00:00");
	}
	let total = secs.floor() as u64;
	let hours = total / 3600;
	let mins = (total % 3600) / 60;
	let rem = total % 60;
	if hours > 0 {
		format!("{hours}:{mins:02}:{rem:02}")
	} else {
		format!("{mins:02}:{rem:02}")
	}
}

/// Formats elapsed and total time as `"01:23 / 03:42"`.
pub(crate) fn format_time_pair(pos_secs: f64, dur_secs: Option<f64>) -> String {
	let pos = format_timecode(pos_secs);
	match dur_secs {
		Some(dur) if dur.is_finite() && dur >= 0.0 => {
			format!("{pos} / {}", format_timecode(dur))
		},
		_ => format!("{pos} / --:--"),
	}
}

/// Formats a sample rate in Hz as e.g. `"44.1 kHz"` or `"48 kHz"`.
pub(crate) fn format_sample_rate(hz: u32) -> String {
	if hz < 1000 {
		return format!("{hz} Hz");
	}
	let whole = hz / 1000;
	let rem = hz % 1000;
	if rem == 0 {
		format!("{whole} kHz")
	} else if rem.is_multiple_of(100) {
		format!("{whole}.{} kHz", rem / 100)
	} else if rem.is_multiple_of(10) {
		format!("{whole}.{:02} kHz", rem / 10)
	} else {
		format!("{whole}.{rem:03} kHz")
	}
}

/// Formats a video frame rate as e.g. `"30 fps"` or `"29.97 fps"`.
pub(crate) fn format_fps(fps: f32) -> Option<String> {
	if !fps.is_finite() || fps <= 0.1 || fps > 1000.0 {
		return None;
	}
	let rounded = fps.round();
	if (fps - rounded).abs() < 0.01 {
		Some(format!("{} fps", rounded as u32))
	} else {
		let s = format!("{fps:.2}");
		let trimmed = s.trim_end_matches('0').trim_end_matches('.');
		Some(format!("{trimmed} fps"))
	}
}

/// Extracts the lowercased extension without leading dot from a file name or
/// path.
pub(crate) fn media_extension(name: &str) -> Option<String> {
	Path::new(name)
		.extension()?
		.to_str()
		.map(str::to_ascii_lowercase)
}

/// Returns the display file name from `name` (falling back to `"Audio"` /
/// `"Video"` when empty).
pub(crate) fn file_display_name(name: &str, fallback: &str) -> String {
	let trimmed = name.trim();
	if trimmed.is_empty() {
		return fallback.to_owned();
	}
	Path::new(trimmed)
		.file_name()
		.and_then(|n| n.to_str())
		.filter(|s| !s.is_empty())
		.unwrap_or(trimmed)
		.to_owned()
}

/// Whether `ev` is a secondary (context menu) pointer press, including
/// `⌃`-click on Apple platforms.
pub(crate) fn is_secondary_click(ev: &Event) -> bool {
	ev.button == PointerButton::Secondary
		|| (Keymap::HOST.ctrl_click_is_secondary()
			&& ev.button == PointerButton::Primary
			&& ev.mods.secondary)
}

/// Maps viewport `x` to a normalized `0.0..=1.0` fraction inside `node`'s
/// horizontal bounds.
pub(crate) fn fraction_x(doc: &Document, node: NodeId, x: f32) -> f32 {
	let rect = doc.rect_now(node).raw();
	if rect.w <= 1e-3 {
		return 0.0;
	}
	((x - rect.x) / rect.w).clamp(0.0, 1.0)
}

/// Replaces `button`'s child icon with `icon`.
pub(crate) fn set_button_icon(doc: &mut Document, button: NodeId, icon: Icon) {
	doc.reconcile_children(
		button,
		[(button, (), icon)],
		|doc, parent, (), icon| decorative_icon(doc, *icon, parent),
		|doc, node, (), icon| IconHandle { root: node }.show(doc, *icon),
	);
}

/// Starts or ends a volume drag on `bar`: its painter draws the held thumb,
/// and `.drag` keeps the slider out of its mute capsule (av.css) while the
/// pointer strays from it.
pub(crate) fn set_vol_drag(
	doc: &mut Document,
	bar: NodeId,
	state: &RefCell<VolumeBarState>,
	on: bool,
) {
	state.borrow_mut().dragging = on;
	doc.toggle_class(bar, "drag", on);
}

/// Shared state for [`VolumeBarPainted`].
#[derive(Default)]
pub(crate) struct VolumeBarState {
	pub(crate) volume:   f32,
	pub(crate) muted:    bool,
	pub(crate) hovered:  bool,
	pub(crate) dragging: bool,
}

/// GPU painter for the interactive volume bar (`.ed-av-vol`).
pub(crate) struct VolumeBarPainted {
	state:  Rc<RefCell<VolumeBarState>>,
	tokens: [VarColor; 3],
}

impl VolumeBarPainted {
	pub(crate) fn new(state: &Rc<RefCell<VolumeBarState>>) -> Self {
		Self { state: Rc::clone(state), tokens: Default::default() }
	}
}

impl Painted for VolumeBarPainted {
	fn paint(&mut self, cx: &mut PaintCx<'_>) {
		let (volume, muted, hovered, dragging) = {
			let st = self.state.borrow();
			(st.volume, st.muted, st.hovered, st.dragging)
		};
		let bounds = cx.content.raw();
		if bounds.w <= 2.0 || bounds.h <= 2.0 {
			return;
		}
		let [track_tok, fill_tok, thumb_tok] = &mut self.tokens;
		track_tok.sync(cx.style, "--ed-av-track");
		fill_tok.sync(cx.style, "--ed-av-fill");
		thumb_tok.sync(cx.style, "--t1");

		let track_col = track_tok.get(Rgba::new(0.5, 0.5, 0.54, 0.28));
		let fill_col = fill_tok.get(Rgba::new(0.24, 0.56, 0.98, 1.0));
		let thumb_col = thumb_tok.get(Rgba::WHITE);

		let pad = 5.0;
		let track_w = (bounds.w - pad * 2.0).max(2.0);
		let track_h = if hovered || dragging { 4.5 } else { 3.5 };
		let track_x = bounds.x + pad;
		let track_y = bounds.y + (bounds.h - track_h) * 0.5;
		let track_r = Radii::all(track_h * 0.5);

		cx.scene.fill(
			Rect::new(track_x, track_y, track_w, track_h),
			track_r,
			&gfx::Paint::Solid(track_col),
		);

		let level = if muted { 0.0 } else { volume.clamp(0.0, 1.0) };
		let fill_w = track_w * level;
		if fill_w > 0.5 {
			cx.scene.fill(
				Rect::new(track_x, track_y, fill_w, track_h),
				track_r,
				&gfx::Paint::Solid(fill_col),
			);
		}

		let knob_d = if dragging {
			11.0
		} else if hovered {
			10.0
		} else {
			8.0
		};
		let knob_x = track_x + fill_w - knob_d * 0.5;
		let knob_y = bounds.y + (bounds.h - knob_d) * 0.5;
		let knob_rect = Rect::new(knob_x, knob_y, knob_d, knob_d);
		cx.scene
			.fill(knob_rect, Radii::all(knob_d * 0.5), &gfx::Paint::Solid(thumb_col));
		cx.scene.ring(
			knob_rect,
			Radii::all(knob_d * 0.5),
			1.0,
			&gfx::Paint::Solid(Rgba::new(0.0, 0.0, 0.0, 0.22)),
		);
	}
}
