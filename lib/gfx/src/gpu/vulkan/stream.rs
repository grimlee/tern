//! Streams: per-frame data in host-visible memory the GPU reads in place.
//!
//! A stream's buffer is a ring of regions of its size. A write fills a
//! region no submitted work reads (the one it wrote last when the GPU is
//! done with it, else the next free one) and makes it current: bindings
//! read the current region, through a dynamic offset or a descriptor set
//! per region ([`super::resources::Bindings`]). When every region is still
//! read, the ring grows by one (a new buffer; work in flight keeps the
//! old), up to [`MAX_REGIONS`]; only past that does a write wait for the
//! GPU.

use std::sync::Arc;

use ash::vk;
use parking_lot::Mutex;

use super::{
	device::Core,
	memory::{Allocation, Purpose},
	resources::{buffer_memory, buffer_usage},
};
use crate::gpu::{BufferUses, Error, backend};

/// Regions a stream starts with: one the GPU reads while the CPU writes the
/// other.
const FIRST_REGIONS: usize = 2;

/// Most regions of a stream: frames the GPU may be behind the CPU before a
/// write waits for it.
const MAX_REGIONS: usize = 8;

/// A stream's buffer: its regions, side by side.
pub struct RingBuffer {
	core:       Arc<Core>,
	/// The buffer.
	pub raw:    vk::Buffer,
	/// Tells a stream's buffers apart.
	pub id:     u64,
	allocation: Allocation,
}

impl std::fmt::Debug for RingBuffer {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("RingBuffer")
			.field("id", &self.id)
			.finish_non_exhaustive()
	}
}

impl Drop for RingBuffer {
	fn drop(&mut self) {
		// SAFETY: every submission that read it held it and ran.
		unsafe { self.core.raw.destroy_buffer(self.raw, None) };
		self.core.memory.free(&self.core.raw, &self.allocation);
	}
}

/// Where a stream's contents are now: its buffer and the region's offset.
#[derive(Clone, Debug)]
pub struct StreamView {
	/// The buffer.
	pub ring: Arc<RingBuffer>,
	/// The byte offset of the current region.
	pub base: u64,
}

/// What a stream's bindings follow.
#[derive(Debug)]
pub struct StreamShared {
	view: Mutex<StreamView>,
}

impl StreamShared {
	/// Where the stream's contents are now.
	pub fn view(&self) -> StreamView {
		self.view.lock().clone()
	}
}

/// A buffer rewritten whole before the frames that read it.
pub struct Stream {
	core:    Arc<Core>,
	shared:  Arc<StreamShared>,
	ring:    Arc<RingBuffer>,
	usage:   vk::BufferUsageFlags,
	label:   String,
	/// Bytes from one region to the next.
	stride:  u64,
	/// Per region: the last submission that may read it (0: none).
	busy:    Vec<u64>,
	/// The region written last.
	current: usize,
}

impl std::fmt::Debug for Stream {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Stream")
			.field("label", &self.label)
			.field("regions", &self.busy.len())
			.finish_non_exhaustive()
	}
}

/// The region to write next of regions read until `busy` (serials), the
/// GPU having run every submission up to `done`: the one written last if
/// free, else the first free one after it; `None` when all are read.
pub fn choose(busy: &[u64], current: usize, done: u64) -> Option<usize> {
	(0..busy.len())
		.map(|step| (current + step) % busy.len())
		.find(|&region| busy[region] <= done)
}

/// Picks a free region from the already-known `completed` serial, calling
/// `poll` to refresh `completed` only when every region still looks busy.
fn choose_or_poll(
	busy: &[u64],
	current: usize,
	mut completed: impl FnMut() -> u64,
	mut poll: impl FnMut() -> Result<(), Error>,
) -> Result<Option<usize>, Error> {
	if let Some(region) = choose(busy, current, completed()) {
		return Ok(Some(region));
	}
	poll()?;
	Ok(choose(busy, current, completed()))
}

/// A buffer of `regions` regions of `stride` bytes.
fn ring(
	core: &Arc<Core>,
	stride: u64,
	regions: usize,
	usage: vk::BufferUsageFlags,
	label: &str,
) -> Result<Arc<RingBuffer>, Error> {
	let info = vk::BufferCreateInfo::default()
		.size(stride * regions as u64)
		.usage(usage)
		.sharing_mode(vk::SharingMode::EXCLUSIVE);
	let (raw, allocation) = buffer_memory(core, &info, Purpose::Stream, label)?;
	if allocation.mapped.is_none() {
		// SAFETY: nothing uses the buffer yet.
		unsafe { core.raw.destroy_buffer(raw, None) };
		core.memory.free(&core.raw, &allocation);
		return Err(Error::Gpu(stencil_i18n::tr!(
			"error.stream_memory_not_mapped",
			label = label.to_string()
		)));
	}
	Ok(Arc::new(RingBuffer { core: Arc::clone(core), raw, id: core.id(), allocation }))
}

/// A stream of `size` bytes bound as `uses`.
pub fn stream(core: &Arc<Core>, label: &str, size: u64, uses: BufferUses) -> Result<Stream, Error> {
	if core.lost() {
		return Err(Core::gone("stream"));
	}
	let stride = size.max(1).next_multiple_of(core.limits.buffer_align);
	let usage = buffer_usage(uses);
	let ring = ring(core, stride, FIRST_REGIONS, usage, label)?;
	let shared =
		Arc::new(StreamShared { view: Mutex::new(StreamView { ring: Arc::clone(&ring), base: 0 }) });
	Ok(Stream {
		core: Arc::clone(core),
		shared,
		ring,
		usage,
		label: label.to_owned(),
		stride,
		busy: vec![0; FIRST_REGIONS],
		current: 0,
	})
}

impl Stream {
	/// What its bindings follow.
	pub fn shared(&self) -> Arc<StreamShared> {
		Arc::clone(&self.shared)
	}

	/// The region to write next, growing the ring when every one is read.
	fn region(&mut self) -> Result<usize, Error> {
		if self.core.lost() {
			return Err(Core::gone("stream write"));
		}
		// Whatever bound the current region was submitted by now.
		self.busy[self.current] = self.core.submitted();
		if let Some(region) = choose_or_poll(
			&self.busy,
			self.current,
			|| self.core.completed(),
			|| {
				self.core.poll();
				if self.core.lost() {
					return Err(Core::gone("stream write"));
				}
				Ok(())
			},
		)? {
			return Ok(region);
		}
		if self.busy.len() < MAX_REGIONS {
			let regions = self.busy.len() + 1;
			let ring = ring(&self.core, self.stride, regions, self.usage, &self.label)?;
			tracing::debug!(label = self.label, regions, "stream grows");
			// Work in flight holds the old buffer through its sets.
			self.ring = ring;
			self.busy = vec![0; regions];
			return Ok(0);
		}
		// The GPU is frames behind: wait for the region read longest ago.
		let (oldest, &serial) = self
			.busy
			.iter()
			.enumerate()
			.min_by_key(|(_, serial)| **serial)
			.unwrap_or((0, &0));
		self.core.wait_for(serial)?;
		if self.core.lost() {
			return Err(Core::gone("stream write"));
		}
		Ok(oldest)
	}
}

impl backend::Stream for Stream {
	fn write(&mut self, len: u64, fill: impl FnOnce(&mut [u8])) -> Result<(), Error> {
		let region = self.region()?;
		let base = region as u64 * self.stride;
		let Some(mapped) = self.ring.allocation.mapped else {
			return Err(Error::Gpu(stencil_i18n::tr!(
				"error.stream_memory_not_mapped_2",
				detail = &self.label
			)));
		};
		// SAFETY: the region lies inside the buffer, which is mapped whole, and
		// no submitted work reads it; only this stream writes it.
		let bytes = unsafe {
			std::slice::from_raw_parts_mut(
				mapped.ptr().add(base as usize),
				len.min(self.stride) as usize,
			)
		};
		fill(bytes);
		self.current = region;
		*self.shared.view.lock() = StreamView { ring: Arc::clone(&self.ring), base };
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::{choose, choose_or_poll};
	use crate::gpu::Error;

	#[test]
	fn a_stream_stays_in_its_region_while_the_gpu_keeps_up() {
		// Everything submitted ran: the region written last is free again.
		assert_eq!(choose(&[5, 3], 0, 5), Some(0));
	}

	#[test]
	fn a_stream_moves_on_past_regions_the_gpu_still_reads() {
		assert_eq!(choose(&[5, 3, 4], 0, 3), Some(1));
		assert_eq!(choose(&[5, 6, 2], 1, 4), Some(2));
		// Wrapping around to the start.
		assert_eq!(choose(&[1, 6, 7], 2, 4), Some(0));
		assert_eq!(choose(&[5, 6, 7], 0, 4), None);
	}

	#[test]
	fn atomic_first_skips_poll_when_a_region_is_already_free() {
		let mut polls = 0;
		let region = choose_or_poll(
			&[5, 3],
			0,
			|| 4,
			|| {
				polls += 1;
				Ok(())
			},
		);
		assert_eq!(region, Ok(Some(1)));
		assert_eq!(polls, 0);
	}

	#[test]
	fn atomic_first_polls_once_when_all_regions_look_busy() {
		let completed = std::cell::Cell::new(0_u64);
		let mut polls = 0;
		let region = choose_or_poll(
			&[5, 3],
			0,
			|| completed.get(),
			|| {
				polls += 1;
				completed.set(3);
				Ok(())
			},
		);
		assert_eq!(region, Ok(Some(1)));
		assert_eq!(polls, 1);

		// Still busy after polling yields Ok(None) so the stream grows or waits.
		let mut polls = 0;
		let none = choose_or_poll(
			&[5, 4],
			0,
			|| 3,
			|| {
				polls += 1;
				Ok(())
			},
		);
		assert_eq!(none, Ok(None));
		assert_eq!(polls, 1);

		// Device loss discovered during poll returns the error.
		let lost = choose_or_poll(&[5, 4], 0, || 3, || Err(Error::Gpu("lost".to_owned())));
		assert!(lost.is_err());
	}
}
