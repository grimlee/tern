//! The animation decoder and clock shared by the image viewer and looping
//! textures. A task owns the decoder until it sends its last requested frame
//! back with it. Only the viewer needs a ring, mip tiles and straight pixels.

use stencil_code::work::{self, Budget, Handle, Task};
use stencil_image::{Format, Frame, Frames, Limits, PremulBitmap, decode_frames, fit};
use stencil_thread::{Later, Wake};
use stencil_ui::Document;

/// Keep small scheduling slips from accumulating. After a stall, do not
/// race through overdue frames or leave the next deadline in the past.
const LATE_MS: f64 = 250.0;

#[derive(Clone, Copy)]
pub(super) struct Clock {
	pub(super) due: f64,
}

impl Clock {
	pub(super) fn start(now: f64, delay: u32) -> Self {
		Self { due: now + f64::from(delay) }
	}

	pub(super) fn advance(self, now: f64, delay: u32) -> Self {
		let next = Self::start(self.due, delay);
		if now - self.due > LATE_MS || next.due <= now {
			Self::start(now, delay)
		} else {
			next
		}
	}
}

/// The compressed bytes outlive each loop's canvas. Cloning the byte
/// handle to rewind never copies the file (`Arc<[u8]>` or `Bytes`).
pub(super) struct Decoder<B: AsRef<[u8]>> {
	bytes:  B,
	format: Format,
	limits: Limits,
	frames: Option<Frames<B>>,
	index:  u32,
}

impl<B: AsRef<[u8]> + Clone> Decoder<B> {
	pub(super) const fn new(bytes: B, format: Format, limits: Limits) -> Self {
		Self { bytes, format, limits, frames: None, index: 0 }
	}

	/// Decodes one frame, returning its zero-based index in this loop.
	fn decode(&mut self, buf: &mut Frame) -> Result<u32, String> {
		let frames = match &mut self.frames {
			Some(frames) => frames,
			None => self.frames.insert(
				decode_frames(self.format, self.bytes.clone(), self.limits)
					.map_err(|err| err.to_string())?,
			),
		};
		frames
			.next_into(buf)
			.ok_or_else(|| stencil_i18n::tr!("media_image.no_frames").into_owned())?
			.map_err(|err| err.to_string())?;
		let index = self.index;
		self.index += 1;
		if self.index == frames.frame_count() {
			// Release the canvas before starting the next loop.
			self.frames = None;
			self.index = 0;
		}
		Ok(index)
	}

	pub(super) const fn ahead<T>(self) -> Ahead<B, T> {
		Ahead { idle: Some(self), task: None }
	}
}

/// The last result parks the decoder in the same message as its frame,
/// so a consumer waiting for a single frame never needs a second wake.
type Decoded<B, T> = Result<(T, Option<Decoder<B>>), String>;

struct AheadTask<B: AsRef<[u8]>, F> {
	decoder: Option<Decoder<B>>,
	buf:     Frame,
	skip:    u32,
	want:    usize,
	prepare: F,
}

impl<B, F, T> Task for AheadTask<B, F>
where
	B: AsRef<[u8]> + Clone + Send + 'static,
	F: FnMut(u32, Frame) -> T + Send + 'static,
	T: Send + 'static,
{
	type Out = Decoded<B, T>;

	fn run(&mut self, budget: &Budget, out: &mut Vec<Self::Out>) -> bool {
		let _span = tracing::trace_span!("anim_decode_ahead", want = self.want).entered();
		let decoder = self.decoder.as_mut().expect("active decoder");
		loop {
			let index = match decoder.decode(&mut self.buf) {
				Ok(index) => index,
				Err(err) => {
					out.push(Err(err));
					return true;
				},
			};
			if self.skip > 0 {
				// Seeking past the ring reuses one buffer for every skipped frame.
				self.skip -= 1;
			} else {
				let frame = (self.prepare)(index, std::mem::take(&mut self.buf));
				self.want -= 1;
				if self.want == 0 {
					out.push(Ok((frame, self.decoder.take())));
					return true;
				}
				out.push(Ok((frame, None)));
			}
			if budget.over() {
				return false;
			}
		}
	}
}

/// One resumable decode-ahead task at a time. `prepare` consumes each
/// frame on the worker, before any results cross back to the UI thread.
pub(super) struct Ahead<B: AsRef<[u8]>, T> {
	idle: Option<Decoder<B>>,
	task: Option<Handle<Decoded<B, T>>>,
}

impl<B, T> Ahead<B, T>
where
	B: AsRef<[u8]> + Clone + Send + 'static,
	T: Send + 'static,
{
	pub(super) const fn busy(&self) -> bool {
		self.task.is_some()
	}

	pub(super) fn release(&mut self) {
		self.task = None;
		self.idle = None;
	}

	pub(super) fn start(
		&mut self,
		want: usize,
		skip: u32,
		wake: Wake,
		prepare: impl FnMut(u32, Frame) -> T + Send + 'static,
	) {
		debug_assert!(want > 0 && self.idle.is_some());
		self.task = Some(work::spawn(
			AheadTask { decoder: self.idle.take(), buf: Frame::default(), skip, want, prepare },
			wake,
		));
	}

	pub(super) fn drain(&mut self, mut accept: impl FnMut(T)) -> Result<(), String> {
		let Some(task) = &self.task else {
			return Ok(());
		};
		let mut result = Ok(());
		task.drain(|item| match item {
			Ok((frame, decoder)) => {
				accept(frame);
				self.idle = decoder;
			},
			Err(error) => result = Err(error),
		});
		if self.idle.is_some() || result.is_err() {
			self.task = None;
		}
		result
	}
}

/// A looping animated texture with exactly one frame of lookahead. The
/// caller owns the texture and ticks only while the animation is playing.
pub struct AnimationStream<B: AsRef<[u8]>> {
	ahead:   Ahead<B, (PremulBitmap, u32)>,
	side:    u32,
	pending: Pending,
}

enum Pending {
	First(u32),
	Next { clock: Clock, wake: Later },
}

impl<B: AsRef<[u8]> + Clone + Send + 'static> AnimationStream<B> {
	/// On a worker, decode just the first frame and fit it to `side`.
	/// Use a shared byte handle: the decoder clones it once per loop.
	pub fn open(
		bytes: B,
		format: Format,
		limits: Limits,
		side: u32,
	) -> Result<(PremulBitmap, Self), String> {
		let mut decoder = Decoder::new(bytes, format, limits);
		let mut first = Frame::default();
		decoder.decode(&mut first)?;
		let stream = Self { ahead: decoder.ahead(), side, pending: Pending::First(first.delay_ms) };
		Ok((fit(first.bitmap, side), stream))
	}

	/// Arm the clock on the first tick. After that, return a new bitmap
	/// only when due and ready. Only a late decode wakes the window itself.
	pub fn tick(&mut self, doc: &mut Document) -> Result<Option<PremulBitmap>, String> {
		let (clock, next) = match &self.pending {
			Pending::First(delay) => (Clock::start(doc.now, *delay), None),
			Pending::Next { clock, wake } => {
				if doc.now < clock.due {
					doc.wake_at(clock.due);
					return Ok(None);
				}
				let mut ready = None;
				self.ahead.drain(|frame| ready = Some(frame))?;
				let Some((bitmap, delay)) = ready else {
					// Later also delivers a wake that raced the drain above.
					wake.set(doc.work_wake());
					return Ok(None);
				};
				(clock.advance(doc.now, delay), Some(bitmap))
			},
		};
		let side = self.side;
		let wake = Later::default();
		self
			.ahead
			.start(1, 0, Wake::Later(wake.clone()), move |_, frame| {
				(fit(frame.bitmap, side), frame.delay_ms)
			});
		work::drive(doc);
		doc.wake_at(clock.due);
		self.pending = Pending::Next { clock, wake };
		Ok(next)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_late_frame_keeps_the_cadence_until_it_would_miss_the_next_deadline() {
		let clock = Clock::start(100.0, 30);
		assert_eq!(clock.advance(135.0, 110).due, 240.0);
		assert_eq!(clock.advance(240.0, 110).due, 350.0);
		assert_eq!(clock.advance(500.0, 1000).due, 1500.0);
	}
}
