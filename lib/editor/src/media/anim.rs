//! Animations: GIF, APNG and animated WebP played at their delays.
//!
//! A worker ([`Ahead`]) owns the `stencil-image` frame decoder and decodes
//! frames ahead into a ring of at most [`IMAGE_RING`] (the shown frame,
//! up to [`BEHIND`] before it for ← steps, the rest ahead): each arrives
//! with its exact straight pixels (readout, copy) and its texture already
//! premultiplied — and box-filtered down to the mip level the zoom needs —
//! so showing a frame on the UI thread is one texture swap. When the ring is
//! full the task ends and hands the decoder back; the next one resumes it.
//! A finished loop restarts the decoder (headers only). Stepping back past
//! the ring decodes again from the first frame up to the wanted one.
//!
//! Frames are numbered by a sequence that keeps counting across loops, so
//! "next" and "previous" are plain neighbors in the ring; the frame's place
//! in its loop (the counter `12 / 48`) is its `index`.

use std::{collections::VecDeque, sync::Arc};

use stencil_code::{
	limits::IMAGE_RING,
	work::{self, Budget, Handle, Task},
};
use stencil_color::{PremulRgba8, Rgba8};
use stencil_image::{Bitmap, Format, PremulBitmap, Tile, halve, halve_premul, tile};
use stencil_math::Rect;
use stencil_media::Backdrop;
use stencil_thread::Wake;
use stencil_ui::{
	Document, NodeId,
	gfx::{ImageData, ImageFormat},
};

use super::{
	paint::Draw,
	pyramid::LIMITS,
	stream::{Ahead, Clock, Decoder},
};

/// Frames kept before the shown one (for ← steps without re-decoding).
pub const BEHIND: usize = 2;
/// The side textures of a frame are cut to (animations are rarely larger).
const FRAME_TILE: u32 = 4096;

/// A frame's texture: premultiplied tiles at mip `level`.
pub struct Prepared {
	/// Its tiles.
	tiles: Vec<Tile<PremulRgba8>>,
	/// The mip level they are at.
	level: usize,
	/// The level's size.
	size:  [u32; 2],
}

/// `bitmap` premultiplied at mip `level`, in tiles.
fn prepare(bitmap: &Bitmap, level: usize) -> Prepared {
	let mut out: PremulBitmap = if level == 0 {
		bitmap.clone().premultiply()
	} else {
		halve_premul(bitmap)
	};
	for _ in 1..level {
		out = halve(&out);
	}
	let size = [out.width, out.height];
	Prepared { tiles: tile(out, FRAME_TILE), level, size }
}

/// One decoded frame in the ring.
pub struct Slot {
	/// Decode order across loops.
	seq:      u64,
	/// Its place in the loop, from 0.
	index:    u32,
	/// How long it shows (ms).
	delay:    u32,
	/// The exact pixels (shared with a re-preparation).
	frame:    Arc<Bitmap>,
	/// Its texture data, until shown.
	prepared: Option<Prepared>,
}

/// Prepares one decoded frame's texture again: it was shown and released
/// (a step back), or the zoom needs another mip level.
struct PrepTask {
	/// The frame's sequence number.
	seq:    u64,
	/// Its pixels.
	bitmap: Option<Arc<Bitmap>>,
	/// The level.
	level:  usize,
}

impl Task for PrepTask {
	type Out = (u64, Prepared);

	fn run(&mut self, _budget: &Budget, out: &mut Vec<Self::Out>) -> bool {
		if let Some(bitmap) = self.bitmap.take() {
			out.push((self.seq, prepare(&bitmap, self.level)));
		}
		true
	}
}

/// What the shown frame is on the GPU.
#[derive(Default)]
struct Shown {
	/// Its sequence number.
	seq:   u64,
	/// Its index in the loop.
	index: u32,
	/// The mip level of its textures.
	level: usize,
	/// Its textures and their image-px rectangles.
	keys:  Vec<Draw>,
}

/// An animation's playback (see the module docs).
pub struct Player {
	/// Node whose lifetime owns uploaded frame textures.
	owner:       NodeId,
	/// The file.
	bytes:       Arc<[u8]>,
	/// Its format.
	format:      Format,
	/// Frames in a loop (from the headers).
	pub count:   u32,
	/// How many times it plays (0: forever).
	plays:       u32,
	/// The image size.
	size:        [u32; 2],
	/// Decoded frames by sequence number.
	ring:        VecDeque<Slot>,
	/// The frame to show (its sequence number).
	cur:         u64,
	/// What is shown.
	shown:       Option<Shown>,
	/// Frames from the worker, with the first frame's backdrop.
	ahead:       Ahead<Arc<[u8]>, (Slot, Option<Backdrop>)>,
	/// The next sequence number the decoder produces.
	next:        u64,
	/// A re-preparation in flight: the frame's sequence number and the task.
	prep:        Option<(u64, Handle<(u64, Prepared)>)>,
	/// Playing (else paused).
	pub playing: bool,
	/// Loops forever regardless of the file's play count.
	pub repeat:  bool,
	/// When the shown frame's delay ends (ms), while playing.
	clock:       Option<Clock>,
	/// Loops completed.
	loops:       u32,
	/// Why it stopped (a decode error).
	pub error:   Option<String>,
	/// The next decode starts over and skips to this index (a step back).
	skip:        u32,
	/// What the first frame reads on, once measured.
	backdrop:    Option<Backdrop>,
}

impl Player {
	/// A player of `bytes` (`count` frames, playing `plays` times), owning its
	/// uploaded textures on `owner`.
	pub fn new(
		owner: NodeId,
		bytes: Arc<[u8]>,
		format: Format,
		size: [u32; 2],
		count: u32,
		plays: u32,
	) -> Self {
		Self {
			owner,
			ahead: Decoder::new(Arc::clone(&bytes), format, LIMITS).ahead(),
			bytes,
			format,
			count: count.max(1),
			plays,
			size,
			ring: VecDeque::with_capacity(IMAGE_RING),
			cur: 0,
			shown: None,
			next: 0,
			prep: None,
			playing: true,
			repeat: plays == 0,
			clock: None,
			loops: 0,
			error: None,
			skip: 0,
			backdrop: None,
		}
	}

	/// What shows under the frames' transparent pixels: the first frame's
	/// backdrop, or the checkerboard while it is unmeasured or opaque (a
	/// later frame may not be).
	pub const fn backdrop(&self) -> Backdrop {
		match self.backdrop {
			None | Some(Backdrop::None) => Backdrop::Checker,
			Some(backdrop) => backdrop,
		}
	}

	/// The shown frame's index in its loop (from 0).
	pub fn index(&self) -> u32 {
		self.shown.as_ref().map_or_default(|s| s.index)
	}

	/// Decoded frames held (the ring).
	pub const fn resident(&self) -> usize {
		self.ring.len()
	}

	/// The frame with sequence number `seq`, when decoded.
	fn slot(&self, seq: u64) -> Option<&Slot> {
		self.ring.iter().find(|s| s.seq == seq)
	}

	/// The shown frame's exact pixels.
	pub fn bitmap(&self) -> Option<&Arc<Bitmap>> {
		self
			.shown
			.as_ref()
			.and_then(|s| self.slot(s.seq))
			.map(|s| &s.frame)
	}

	/// Whether a frame is on screen.
	pub const fn visible(&self) -> bool {
		self.shown.is_some()
	}

	/// Whether no frame is being decoded or prepared: the frames the ring
	/// holds ahead are all there, so playback for their delays follows the
	/// clock alone, never a decode landing late.
	pub const fn decoded(&self) -> bool {
		!self.ahead.busy() && self.prep.is_none()
	}

	/// Plays or pauses at `now`.
	pub fn toggle(&mut self, now: f64) {
		self.playing = !self.playing;
		if self.playing {
			// A finished animation starts over.
			if !self.repeat && self.plays > 0 && self.loops >= self.plays {
				self.loops = 0;
			}
			self.clock = Some(Clock::start(now, self.slot(self.cur).map_or(100, |s| s.delay)));
		} else {
			self.clock = None;
		}
	}

	/// Steps one frame forward or back (pauses).
	pub fn step(&mut self, forward: bool) {
		self.playing = false;
		self.clock = None;
		if forward {
			self.cur += 1;
			return;
		}
		if self.cur > 0 && self.slot(self.cur - 1).is_some() {
			self.cur -= 1;
			return;
		}
		// Past the ring: decode again from the first frame up to the one
		// before (the last one, before the first).
		let index = self.index();
		let target = if index == 0 {
			self.count - 1
		} else {
			index - 1
		};
		// The shown textures stay until the wanted frame arrives; the ring
		// restarts numbering there.
		self.ring.clear();
		if let Some(shown) = &mut self.shown {
			shown.seq = u64::MAX;
		}
		self.ahead = Decoder::new(Arc::clone(&self.bytes), self.format, LIMITS).ahead();
		self.prep = None;
		let base = self.cur.saturating_sub(1);
		self.cur = base;
		self.next = base;
		self.skip = target;
	}

	/// Brings playback and textures up to `now`: advances frames that are
	/// due, keeps the ring filled, uploads the shown frame at `level`.
	/// Writes the textures into `draws` when they changed (returns true).
	pub fn update(
		&mut self,
		doc: &mut Document,
		now: f64,
		level: usize,
		wake: &Wake,
		draws: &mut Vec<Draw>,
	) -> bool {
		if doc.occluded() {
			return false;
		}
		self.drain();
		if self.playing
			&& let Some(clock) = self.clock
			&& now >= clock.due
			// A late decode holds the current frame until the worker wakes us.
			&& let Some(next) = self.slot(self.cur + 1)
		{
			let (index, delay) = (next.index, next.delay);
			if index == 0 && !self.repeat && self.plays > 0 && self.loops + 1 >= self.plays {
				// The last loop ended: stay on its last frame.
				self.loops += 1;
				self.playing = false;
				self.clock = None;
			} else {
				if index == 0 {
					self.loops += 1;
				}
				self.cur += 1;
				self.clock = Some(clock.advance(now, delay));
			}
		}
		// Old frames leave the ring.
		while self
			.ring
			.pop_front_if(|s| s.seq + (BEHIND as u64) < self.cur)
			.is_some()
		{}
		let changed = self.show(doc, level, wake, draws);
		// The clock starts once the first frame is on screen.
		if self.playing && self.clock.is_none() && self.shown.is_some() {
			self.clock = Some(Clock::start(now, self.slot(self.cur).map_or(100, |s| s.delay)));
		}
		self.fill(level, wake);
		changed
	}

	/// When the next frame is due (ms), while playing.
	pub const fn due(&self) -> Option<f64> {
		match self.clock {
			Some(clock) if self.playing => Some(clock.due),
			_ => None,
		}
	}

	/// Takes the tasks' results.
	fn drain(&mut self) {
		if let Err(error) = self.ahead.drain(|(slot, backdrop)| {
			self.next = slot.seq + 1;
			self.ring.push_back(slot);
			if backdrop.is_some() {
				self.backdrop = backdrop;
			}
		}) {
			self.error = Some(error);
			self.playing = false;
		}
		if let Some((_, prep)) = &self.prep {
			let mut got = None;
			let done = prep.drain(|out| got = Some(out));
			if let Some((seq, prepared)) = got
				&& let Some(slot) = self.ring.iter_mut().find(|s| s.seq == seq)
			{
				slot.prepared = Some(prepared);
				// Shown again at the new level.
				if let Some(shown) = &mut self.shown
					&& shown.seq == seq
				{
					shown.level = usize::MAX;
				}
			}
			if done {
				self.prep = None;
			}
		}
	}

	/// Shows frame `cur` if it is decoded and not shown yet (or shown at
	/// another level).
	fn show(
		&mut self,
		doc: &mut Document,
		level: usize,
		wake: &Wake,
		draws: &mut Vec<Draw>,
	) -> bool {
		let cur = self.cur;
		let Some(slot) = self.ring.iter_mut().find(|s| s.seq == cur) else {
			return false;
		};
		let same = self.shown.as_ref().is_some_and(|s| s.seq == cur);
		if same && self.shown.as_ref().is_some_and(|s| s.level == level) {
			return false;
		}
		let prepared = match slot.prepared.take() {
			Some(p) if !same || p.level == level => p,
			// Released after it was shown (a step back to it), or prepared
			// at a level the zoom no longer needs: again, off the thread.
			_ => {
				if self.prep.as_ref().is_none_or(|(seq, _)| *seq != cur) {
					let task = PrepTask { seq: cur, bitmap: Some(Arc::clone(&slot.frame)), level };
					self.prep = Some((cur, work::spawn(task, wake.clone())));
				}
				return false;
			},
		};
		let fx = self.size[0] as f32 / prepared.size[0] as f32;
		let fy = self.size[1] as f32 / prepared.size[1] as f32;
		let mut keys = Vec::with_capacity(prepared.tiles.len());
		for t in prepared.tiles {
			let rect = Rect::new(
				t.x as f32 * fx,
				t.y as f32 * fy,
				t.bitmap.width as f32 * fx,
				t.bitmap.height as f32 * fy,
			);
			let key = doc.add_image_for(self.owner, ImageData {
				width:  t.bitmap.width,
				height: t.bitmap.height,
				format: ImageFormat::Rgba8Premul,
				bytes:  bytemuck::allocation::cast_vec(t.bitmap.pixels),
			});
			keys.push(Draw { rect, key });
		}
		if let Some(old) = self.shown.take() {
			for d in old.keys {
				doc.release_image_for(self.owner, d.key);
			}
		}
		draws.clear();
		draws.extend_from_slice(&keys);
		self.shown = Some(Shown { seq: cur, index: slot.index, level: prepared.level, keys });
		true
	}

	/// Starts decoding ahead when the ring has room and no task runs.
	fn fill(&mut self, level: usize, wake: &Wake) {
		if self.ahead.busy() || self.error.is_some() {
			return;
		}
		let room = IMAGE_RING.saturating_sub(self.ring.len());
		if room == 0 {
			return;
		}
		let want = if self.playing {
			let ahead = self.ring.iter().filter(|s| s.seq > self.cur).count();
			if ahead >= IMAGE_RING - 1 - BEHIND && self.slot(self.cur).is_some() {
				return;
			}
			room
		} else {
			// When paused, decode only as far as an explicit step requires.
			if self.cur < self.next {
				return;
			}
			room.min((self.cur - self.next + 1) as usize)
		};
		let mut seq = self.next;
		let mut measure = self.backdrop.is_none();
		self
			.ahead
			.start(want, std::mem::take(&mut self.skip), wake.clone(), move |index, frame| {
				let backdrop = std::mem::take(&mut measure)
					.then(|| Backdrop::of(&frame.bitmap, Rgba8::premultiply));
				let prepared = prepare(&frame.bitmap, level);
				let slot = Slot {
					seq,
					index,
					delay: frame.delay_ms,
					frame: Arc::new(frame.bitmap),
					prepared: Some(prepared),
				};
				seq += 1;
				(slot, backdrop)
			});
	}

	/// Releases every texture.
	pub fn release(&mut self, doc: &mut Document) {
		if let Some(shown) = self.shown.take() {
			for d in shown.keys {
				doc.release_image_for(self.owner, d.key);
			}
		}
		self.ahead.release();
		self.prep = None;
	}
}
