//! The process heap.

/// Has the allocator return the free memory at the end of every thread's
/// heap as it is freed, where it would otherwise keep it for good.
///
/// glibc's `malloc` on Linux gives an arena's free top back once it passes
/// the trim threshold, 128 KiB. Freeing one large mapped buffer raises that
/// threshold to twice the buffer's size, up to 64 MiB, for the whole
/// process: a driver's shader compiles then leave tens of megabytes on top
/// of each compiler thread's arena, which [`release_free_heap`] cannot
/// reach. Setting the threshold, even to its default, keeps it there, and
/// keeps the mmap threshold at its 128 KiB too: for the rest of the process,
/// every block of 128 KiB or more that glibc's `malloc` hands out is mapped
/// and unmapped on its own. That covers C libraries' blocks, and in a binary
/// without a Rust allocator of its own, Rust's too. Call it before that work
/// starts. Elsewhere a no-op: those allocators return free memory on their
/// own.
#[cfg_attr(
	not(all(target_os = "linux", target_env = "gnu")),
	expect(clippy::missing_const_for_fn, reason = "glibc's body calls mallopt")
)]
pub fn keep_heap_trimmed() {
	#[cfg(all(target_os = "linux", target_env = "gnu"))]
	// SAFETY: `mallopt` takes no pointers and locks the allocator's state
	// itself; the trim threshold only decides when free memory is returned.
	unsafe {
		libc::mallopt(libc::M_TRIM_THRESHOLD, 128 * 1024);
	}
}

/// Hands the heap's free pages back to the system where the allocator keeps
/// them.
///
/// glibc's `malloc` on Linux holds on to what every thread's arena freed
/// below its top ([`keep_heap_trimmed`] covers the top itself), so a
/// launch's transient work (the driver's shader compiles, font scans, the
/// first layout of a large document) would keep counting toward the
/// process's resident memory for its whole life. The heap keeps its free
/// chunks; only their whole pages go. A few milliseconds for a large heap,
/// taking each arena's lock in turn: call it off the main thread, after a
/// burst of work. Elsewhere a no-op: those allocators return free memory on
/// their own.
#[cfg_attr(
	not(all(target_os = "linux", target_env = "gnu")),
	expect(clippy::missing_const_for_fn, reason = "glibc's body calls malloc_trim")
)]
pub fn release_free_heap() {
	#[cfg(all(target_os = "linux", target_env = "gnu"))]
	// SAFETY: `malloc_trim` takes no pointers and is safe on any thread at
	// any time; it only advises the kernel about free pages.
	unsafe {
		libc::malloc_trim(0);
	}
}

#[cfg(all(test, target_os = "linux", target_env = "gnu"))]
mod tests {
	use stencil_thread::{Builder, Qos};

	const MIB: usize = 1 << 20;

	/// A written `malloc` block of `size` bytes.
	fn filled(size: usize) -> *mut libc::c_void {
		// SAFETY: the block is checked and written within its size.
		unsafe {
			let block = libc::malloc(size);
			assert!(!block.is_null());
			std::hint::black_box(libc::memset(block, 1, size))
		}
	}

	fn resident() -> usize {
		let statm = std::fs::read_to_string("/proc/self/statm").unwrap();
		let pages: usize = statm.split(' ').nth(1).unwrap().parse().unwrap();
		// SAFETY: `sysconf` only reads a system constant.
		pages * usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap()
	}

	/// What a driver's compiler thread does: a large buffer freed, then
	/// smaller ones on its own arena, the thread living on.
	#[test]
	fn a_threads_freed_buffers_return_to_the_system() {
		super::keep_heap_trimmed();
		let kept = Builder::new("compiler", Qos::Utility)
			.spawn(|| {
				let before = resident();
				let pin = filled(64);
				let large = filled(25 * MIB);
				// SAFETY: each block came from `malloc` and is freed once.
				unsafe { libc::free(large) };
				let (first, second) = (filled(20 * MIB), filled(20 * MIB));
				// SAFETY: as above.
				unsafe {
					libc::free(second);
					libc::free(first);
				}
				super::release_free_heap();
				let kept = resident().saturating_sub(before);
				// SAFETY: as above.
				unsafe { libc::free(pin) };
				kept
			})
			.unwrap()
			.join()
			.unwrap();
		assert!(kept < 10 * MIB, "{} MiB stayed resident", kept / MIB);
	}
}
