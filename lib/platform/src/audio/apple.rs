//! Float PCM playback through `AudioToolbox`'s `AudioQueue` on macOS and iOS.

use std::{
	ffi::c_void,
	ptr,
	sync::atomic::{AtomicU64, Ordering},
	time::Duration,
};

use super::{AudioError, AudioSink};

type OSStatus = i32;
type AudioQueueRef = *mut c_void;
type AudioQueueBufferRef = *mut AudioQueueBuffer;

const NO_ERR: OSStatus = 0;
const K_AUDIO_FORMAT_LINEAR_PCM: u32 = u32::from_be_bytes(*b"lpcm");
const K_AUDIO_FORMAT_FLAG_IS_FLOAT: u32 = 1 << 0;
const K_AUDIO_FORMAT_FLAG_IS_PACKED: u32 = 1 << 3;
const K_AUDIO_QUEUE_PARAM_VOLUME: u32 = 1;
/// Buffers queued on the device. [`LiveOutput`](super::LiveOutput) writes
/// 10 ms periods, one to a buffer: ten keep 100 ms queued, enough to ride out
/// its worker waking late on a busy machine, where four (40 ms) ran dry.
const BUFFER_COUNT: usize = 10;

#[repr(C)]
struct AudioStreamBasicDescription {
	sample_rate:        f64,
	format_id:          u32,
	format_flags:       u32,
	bytes_per_packet:   u32,
	frames_per_packet:  u32,
	bytes_per_frame:    u32,
	channels_per_frame: u32,
	bits_per_channel:   u32,
	reserved:           u32,
}

#[repr(C)]
struct AudioQueueBuffer {
	audio_data_bytes_capacity:   u32,
	audio_data:                  *mut c_void,
	audio_data_byte_size:        u32,
	user_data:                   *mut c_void,
	packet_description_capacity: u32,
	packet_descriptions:         *mut c_void,
	packet_description_count:    u32,
}

type AudioQueueOutputCallback =
	unsafe extern "C" fn(*mut c_void, AudioQueueRef, AudioQueueBufferRef);

// SAFETY: These are AudioToolbox's AudioQueue declarations, using its C ABI.
#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
	fn AudioQueueNewOutput(
		in_format: *const AudioStreamBasicDescription,
		in_callback_proc: AudioQueueOutputCallback,
		in_user_data: *mut c_void,
		in_callback_run_loop: *mut c_void,
		in_callback_run_loop_mode: *mut c_void,
		in_flags: u32,
		out_aq: *mut AudioQueueRef,
	) -> OSStatus;

	fn AudioQueueAllocateBuffer(
		in_aq: AudioQueueRef,
		in_buffer_byte_size: u32,
		out_buffer: *mut AudioQueueBufferRef,
	) -> OSStatus;

	fn AudioQueueEnqueueBuffer(
		in_aq: AudioQueueRef,
		in_buffer: AudioQueueBufferRef,
		in_num_packet_descs: u32,
		in_packet_descs: *const c_void,
	) -> OSStatus;

	fn AudioQueueStart(in_aq: AudioQueueRef, in_start_time: *const c_void) -> OSStatus;
	fn AudioQueuePause(in_aq: AudioQueueRef) -> OSStatus;
	fn AudioQueueReset(in_aq: AudioQueueRef) -> OSStatus;
	fn AudioQueueStop(in_aq: AudioQueueRef, in_immediate: u8) -> OSStatus;
	fn AudioQueueDispose(in_aq: AudioQueueRef, in_immediate: u8) -> OSStatus;
	fn AudioQueueSetParameter(in_aq: AudioQueueRef, in_param_id: u32, in_value: f32) -> OSStatus;
}

/// Shared with the `AudioQueue` callback thread until the queue is disposed.
struct CallbackCtx {
	free_tx:         flume::Sender<usize>,
	played_frames:   AtomicU64,
	generation:      AtomicU64,
	buf_gen:         [AtomicU64; BUFFER_COUNT],
	bytes_per_frame: u32,
}

// SAFETY: Registered only with a live context and buffers created below.
unsafe extern "C" fn audio_queue_callback(
	in_user_data: *mut c_void,
	_in_aq: AudioQueueRef,
	in_buffer: AudioQueueBufferRef,
) {
	// SAFETY: `in_user_data` points to the `CallbackCtx` kept alive until
	// `AudioQueueDispose` completes; `in_buffer` belongs to this queue and
	// its `user_data` is the index of its slot in the buffer pool.
	let (ctx, idx, byte_size) = unsafe {
		let ctx = &*in_user_data.cast::<CallbackCtx>();
		let buf = &*in_buffer;
		(ctx, buf.user_data as usize, buf.audio_data_byte_size)
	};
	let generation = ctx.generation.load(Ordering::Acquire);
	if ctx.buf_gen[idx].load(Ordering::Acquire) == generation {
		let frames = u64::from(byte_size / ctx.bytes_per_frame);
		ctx.played_frames.fetch_add(frames, Ordering::Relaxed);
	}
	let _ = ctx.free_tx.try_send(idx);
}

/// Float PCM output using a reusable pool of `AudioQueue` buffers.
pub(super) struct CoreAudioSink {
	queue:                AudioQueueRef,
	buffers:              [AudioQueueBufferRef; BUFFER_COUNT],
	buf_capacity_samples: usize,
	free_rx:              flume::Receiver<usize>,
	ctx:                  *mut CallbackCtx,
	sample_rate:          u32,
	channels:             u16,
	started:              bool,
	paused:               bool,
}

// SAFETY: The sink exclusively owns the queue, context and buffer pool;
// only the synchronized `CallbackCtx` is shared with the queue callback.
unsafe impl Send for CoreAudioSink {}

impl CoreAudioSink {
	/// Opens a queue with the requested PCM format.
	pub(super) fn try_open(sample_rate: u32, channels: u16) -> Result<Self, AudioError> {
		let bytes_per_frame = u32::from(channels) * size_of::<f32>() as u32;
		let desc = AudioStreamBasicDescription {
			sample_rate: f64::from(sample_rate),
			format_id: K_AUDIO_FORMAT_LINEAR_PCM,
			format_flags: K_AUDIO_FORMAT_FLAG_IS_FLOAT | K_AUDIO_FORMAT_FLAG_IS_PACKED,
			bytes_per_packet: bytes_per_frame,
			frames_per_packet: 1,
			bytes_per_frame,
			channels_per_frame: u32::from(channels),
			bits_per_channel: 32,
			reserved: 0,
		};

		let (free_tx, free_rx) = flume::bounded(BUFFER_COUNT);
		for idx in 0..BUFFER_COUNT {
			let _ = free_tx.send(idx);
		}
		let ctx = Box::into_raw(Box::new(CallbackCtx {
			free_tx,
			played_frames: AtomicU64::new(0),
			generation: AtomicU64::new(0),
			buf_gen: std::array::from_fn(|_| AtomicU64::new(0)),
			bytes_per_frame,
		}));
		let mut queue = ptr::null_mut();
		// SAFETY: `desc` is a valid PCM format, `ctx` outlives the queue and
		// null run-loop pointers use AudioQueue's internal callback thread.
		let status = unsafe {
			AudioQueueNewOutput(
				&raw const desc,
				audio_queue_callback,
				ctx.cast(),
				ptr::null_mut(),
				ptr::null_mut(),
				0,
				&raw mut queue,
			)
		};
		if status != NO_ERR || queue.is_null() {
			// SAFETY: No queue was created, so no callback can reference `ctx`.
			unsafe { drop(Box::from_raw(ctx)) };
			return Err(AudioError::Failed(format!("AudioQueueNewOutput failed ({status})")));
		}

		// Each buffer holds up to 20 ms; a longer write fills several.
		let frames_per_buf = (sample_rate / 50).max(256);
		let buf_bytes = frames_per_buf.saturating_mul(bytes_per_frame);
		let buf_capacity_samples = (frames_per_buf as usize) * usize::from(channels);
		let mut buffers = [ptr::null_mut(); BUFFER_COUNT];
		for (idx, slot) in buffers.iter_mut().enumerate() {
			// SAFETY: `queue` is live and `slot` can hold the pointer to the
			// newly allocated buffer owned by that queue.
			let status = unsafe { AudioQueueAllocateBuffer(queue, buf_bytes, slot) };
			if status != NO_ERR || slot.is_null() {
				// SAFETY: Dispose of the queue synchronously before freeing `ctx`.
				unsafe {
					AudioQueueDispose(queue, 1);
					drop(Box::from_raw(ctx));
				}
				return Err(AudioError::Failed(format!("AudioQueueAllocateBuffer failed ({status})")));
			}
			// SAFETY: `*slot` points to the newly allocated buffer.
			unsafe { (**slot).user_data = idx as *mut c_void };
		}

		Ok(Self {
			queue,
			buffers,
			buf_capacity_samples,
			free_rx,
			ctx,
			sample_rate,
			channels,
			started: false,
			paused: false,
		})
	}

	fn ctx(&self) -> &CallbackCtx {
		// SAFETY: `self.ctx` remains live until the queue is disposed in Drop.
		unsafe { &*self.ctx }
	}
}

impl AudioSink for CoreAudioSink {
	fn sample_rate(&self) -> u32 {
		self.sample_rate
	}

	fn channels(&self) -> u16 {
		self.channels
	}

	fn write_f32(&mut self, interleaved: &[f32]) -> Result<(), AudioError> {
		if self.paused {
			return Ok(());
		}
		for chunk in interleaved.chunks(self.buf_capacity_samples) {
			let Ok(idx) = self.free_rx.recv_timeout(Duration::from_millis(250)) else {
				return Ok(());
			};
			let buf = self.buffers[idx];
			let generation = self.ctx().generation.load(Ordering::Acquire);
			self.ctx().buf_gen[idx].store(generation, Ordering::Release);

			// SAFETY: Receiving the index grants access to the unqueued
			// buffer. Copy no more than its capacity, then return it to the queue.
			let status = unsafe {
				let copy_len = size_of_val(chunk).min((*buf).audio_data_bytes_capacity as usize);
				ptr::copy_nonoverlapping(
					chunk.as_ptr().cast::<u8>(),
					(*buf).audio_data.cast::<u8>(),
					copy_len,
				);
				(*buf).audio_data_byte_size = copy_len as u32;
				AudioQueueEnqueueBuffer(self.queue, buf, 0, ptr::null())
			};
			if status != NO_ERR {
				let _ = self.ctx().free_tx.try_send(idx);
				return Err(AudioError::Failed(format!("AudioQueueEnqueueBuffer failed ({status})")));
			}
			if !self.started {
				// SAFETY: The queue is live; a null start time starts it
				// immediately.
				let status = unsafe { AudioQueueStart(self.queue, ptr::null()) };
				if status != NO_ERR {
					return Err(AudioError::Failed(format!("AudioQueueStart failed ({status})")));
				}
				self.started = true;
			}
		}
		Ok(())
	}

	fn set_volume(&mut self, volume: f32) {
		// SAFETY: The queue is live and gain is in range.
		unsafe {
			AudioQueueSetParameter(self.queue, K_AUDIO_QUEUE_PARAM_VOLUME, volume.clamp(0.0, 1.0))
		};
	}

	fn pause(&mut self) {
		self.paused = true;
		// SAFETY: The queue is live.
		unsafe { AudioQueuePause(self.queue) };
	}

	fn resume(&mut self) {
		self.paused = false;
		// SAFETY: The queue is live and a null start time starts it immediately.
		self.started = unsafe { AudioQueueStart(self.queue, ptr::null()) } == NO_ERR;
	}

	fn flush(&mut self) {
		self.ctx().generation.fetch_add(1, Ordering::AcqRel);
		// SAFETY: The queue is live; resetting it returns the queued buffers.
		unsafe { AudioQueueReset(self.queue) };
		self.ctx().played_frames.store(0, Ordering::Release);
	}

	fn played_frames(&self) -> u64 {
		self.ctx().played_frames.load(Ordering::Relaxed)
	}
}

impl Drop for CoreAudioSink {
	fn drop(&mut self) {
		// SAFETY: The queue is live. Synchronous disposal ends callbacks
		// before reclaiming their context.
		unsafe {
			AudioQueueStop(self.queue, 1);
			AudioQueueDispose(self.queue, 1);
			drop(Box::from_raw(self.ctx));
		}
	}
}
