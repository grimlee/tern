//! The direct address each host reached by endpoint id last answered at,
//! kept beside `known_hosts` ([`beside`]) so the next dial to it, in this
//! process or a later one, tries that address first: on the same network
//! a reconnect after the app or the phone restarted reaches the host
//! directly, without waiting for the relay.
//!
//! The file holds addresses only (the keys stay pinned in `known_hosts`,
//! and a direct dial checks the endpoint id's key as the relay's does): a
//! line per host, its endpoint id and the address, the most recent first,
//! at most [`MOST`]. A line this build cannot read is dropped. Each change
//! replaces the whole file (a temporary file renamed over it), so a reader
//! never sees half of one; two processes writing at once keep the later
//! one's.
//!
//! Each file is read once per process, on first use, and kept in memory.

use std::{
	collections::HashMap,
	fmt::Write as _,
	fs, io,
	net::SocketAddr,
	path::{Path, PathBuf},
	sync::{
		Arc,
		atomic::{AtomicU64, Ordering},
	},
};

use parking_lot::Mutex;
use stencil_net::NodeId;

/// The file's name, in `known_hosts`'s directory.
const FILE: &str = "direct_addresses";
/// The most hosts a file remembers: past it, the one that answered
/// directly longest ago goes.
const MOST: usize = 64;

/// A file's entries: each host and the direct address it last answered
/// at, the most recent first.
type Entries = Vec<(NodeId, SocketAddr)>;

/// In-memory entries for one `direct_addresses` file and their monotonic
/// revision.
struct MemState {
	/// Entries currently visible to this process.
	entries: Entries,
	/// Bumped on every mutation that changes `entries`.
	version: u64,
}

/// Per-file in-memory state and serialised disk writer.
struct FileState {
	/// In-memory entries read/updated quickly without holding any disk lock.
	mem:  Mutex<MemState>,
	/// Highest revision flushed to disk; held across disk writes so concurrent
	/// background flushes never write older snapshots over newer ones.
	disk: Mutex<u64>,
}

/// Each file read so far.
static FILES: Mutex<Option<HashMap<PathBuf, Arc<FileState>>>> = Mutex::new(None);

/// The file that goes with the `known_hosts` at `known_hosts`.
pub(super) fn beside(known_hosts: &Path) -> PathBuf {
	known_hosts.with_file_name(FILE)
}

/// Returns the shared [`FileState`] for `file`, reading the file once on first
/// use.
fn state_of(file: &Path) -> Arc<FileState> {
	let mut files = FILES.lock();
	let map = files.get_or_insert_with(HashMap::new);
	if let Some(state) = map.get(file) {
		return Arc::clone(state);
	}
	let state = Arc::new(FileState {
		mem:  Mutex::new(MemState { entries: read(file), version: 0 }),
		disk: Mutex::new(0),
	});
	map.insert(file.to_path_buf(), Arc::clone(&state));
	state
}

/// The direct address host `id` last answered at, as `file` remembers it in
/// process memory without waiting on disk writes.
pub(super) fn remembered(file: &Path, id: NodeId) -> Option<SocketAddr> {
	let state = state_of(file);
	let mem = state.mem.lock();
	mem.entries
		.iter()
		.find(|(at, _)| *at == id)
		.map(|&(_, addr)| addr)
}

/// Remembers in `file` that host `id` answered directly at `addr`.
/// Blocks (it writes the file when that changed what it says).
#[cfg(test)]
pub(super) fn remember(file: &Path, id: NodeId, addr: SocketAddr) {
	if let Some((state, version)) = mutate(file, |entries| apply_remember(entries, id, addr)) {
		flush(file, &state, version);
	}
}

/// Updates process memory immediately so all callers see `addr` for `id`, and
/// writes the updated snapshot to `file` on the background pool.
pub(super) fn remember_in_background(file: &Path, id: NodeId, addr: SocketAddr) {
	if let Some((state, version)) = mutate(file, |entries| apply_remember(entries, id, addr)) {
		schedule_flush(file, state, version);
	}
}

/// Forgets in `file` the direct address of host `id` (a dial to it failed,
/// or lost to the relay). Blocks (it writes the file when it held one).
#[cfg(test)]
pub(super) fn forget(file: &Path, id: NodeId) {
	if let Some((state, version)) = mutate(file, |entries| apply_forget(entries, id)) {
		flush(file, &state, version);
	}
}

/// Forgets `id`'s direct address in process memory immediately so every link in
/// the process sees the removal at once, and persists the update to `file` in
/// the background.
pub(super) fn forget_in_background(file: &Path, id: NodeId) {
	if let Some((state, version)) = mutate(file, |entries| apply_forget(entries, id)) {
		schedule_flush(file, state, version);
	}
}

/// Moves in `file` the direct address of host `old` to `new` (the host's
/// new key, which the old one vouched for), in its place; one `new` had
/// already goes. Blocks (it writes the file when it held `old`'s).
pub(super) fn rekey(file: &Path, old: NodeId, new: NodeId) {
	if let Some((state, version)) = mutate(file, |entries| {
		let Some(at) = entries.iter().position(|(id, _)| *id == old) else {
			return false;
		};
		entries[at].0 = new;
		let mut kept = false;
		entries.retain(|(id, _)| *id != new || !std::mem::replace(&mut kept, true));
		true
	}) {
		flush(file, &state, version);
	}
}

fn apply_remember(entries: &mut Entries, id: NodeId, addr: SocketAddr) -> bool {
	if entries.first() == Some(&(id, addr)) {
		return false;
	}
	entries.retain(|(at, _)| *at != id);
	entries.insert(0, (id, addr));
	entries.truncate(MOST);
	true
}

fn apply_forget(entries: &mut Entries, id: NodeId) -> bool {
	let before = entries.len();
	entries.retain(|(at, _)| *at != id);
	entries.len() != before
}

/// Applies `change` to `file`'s in-memory entries under its memory lock alone,
/// returning `Some((state, version))` when a background/sync flush is needed.
fn mutate(file: &Path, change: impl FnOnce(&mut Entries) -> bool) -> Option<(Arc<FileState>, u64)> {
	let state = state_of(file);
	let mut mem = state.mem.lock();
	if !change(&mut mem.entries) {
		return None;
	}
	mem.version = mem.version.saturating_add(1);
	let version = mem.version;
	drop(mem);
	Some((state, version))
}

/// Schedules an ordered disk flush for `file` up to at least `target`.
fn schedule_flush(file: &Path, state: Arc<FileState>, target: u64) {
	let path = file.to_path_buf();
	if let Err(error) = stencil_thread::blocking::run(stencil_thread::Qos::Background, move || {
		flush(&path, &state, target);
	}) {
		tracing::debug!(path = %file.display(), %error, "cannot schedule direct address write");
	}
}

/// Serialises writes to `file` and skips superseded snapshots so out-of-order
/// flushes can never overwrite newer in-memory state.
fn flush(file: &Path, state: &FileState, target: u64) {
	let mut written = state.disk.lock();
	if *written >= target {
		return;
	}
	let (snapshot, version) = {
		let mem = state.mem.lock();
		if *written >= mem.version {
			return;
		}
		(mem.entries.clone(), mem.version)
	};
	match write(file, &snapshot) {
		Ok(()) => *written = version,
		Err(error) => {
			tracing::debug!(path = %file.display(), error = %error, "cannot save the direct addresses");
		},
	}
}

/// What `file` says: nothing when it is missing or unreadable.
fn read(file: &Path) -> Entries {
	let Ok(text) = fs::read_to_string(file) else {
		return Vec::new();
	};
	let mut entries = Entries::new();
	for line in text.lines() {
		let mut fields = line.split_whitespace();
		let (Some(id), Some(addr)) = (fields.next(), fields.next()) else {
			continue;
		};
		let (Ok(id), Ok(addr)) = (id.parse::<NodeId>(), addr.parse::<SocketAddr>()) else {
			continue;
		};
		if !entries.iter().any(|(at, _)| *at == id) {
			entries.push((id, addr));
		}
	}
	entries.truncate(MOST);
	entries
}

/// Replaces `file` with `entries`: a temporary file beside it, renamed over
/// it.
fn write(file: &Path, entries: &[(NodeId, SocketAddr)]) -> io::Result<()> {
	/// Tells apart the temporary files of one process's writes.
	static NEXT: AtomicU64 = AtomicU64::new(0);
	let mut text = String::new();
	for (id, addr) in entries {
		let _ = writeln!(text, "{id} {addr}");
	}
	if let Some(dir) = file.parent() {
		fs::create_dir_all(dir)?;
	}
	let n = NEXT.fetch_add(1, Ordering::Relaxed);
	let tmp = file.with_file_name(format!(".{FILE}.{}.{n}", std::process::id()));
	fs::write(&tmp, text)
		.and_then(|()| fs::rename(&tmp, file))
		.inspect_err(|_| {
			let _ = fs::remove_file(&tmp);
		})
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Host `n`'s endpoint id.
	fn host(n: usize) -> NodeId {
		NodeId::from_seed(&[u8::try_from(n % 256).expect("small"); 32])
	}

	/// An address on the LAN.
	fn addr(port: u16) -> SocketAddr {
		SocketAddr::from(([192, 168, 1, 2], port))
	}

	/// What one process remembers, a later one (reading the file afresh)
	/// finds; a forgotten host is gone for it too, and the file never
	/// holds more than [`MOST`] hosts, the oldest dropped first.
	#[test]
	fn addresses_outlive_the_process_and_stay_bounded() {
		let dir = tempfile::tempdir().expect("tmp");
		let file = beside(&dir.path().join("known_hosts"));
		let ids: Vec<NodeId> = (0..=MOST).map(host).collect();
		remember(&file, ids[1], addr(1));
		remember(&file, ids[2], addr(2));
		remember(&file, ids[1], addr(3));
		forget(&file, ids[2]);
		let later = read(&file);
		assert_eq!(later, vec![(ids[1], addr(3))]);
		for (n, &id) in ids.iter().enumerate() {
			remember(&file, id, addr(u16::try_from(n).expect("small")));
		}
		let later = read(&file);
		assert_eq!(later.len(), MOST);
		assert!(!later.iter().any(|(at, _)| *at == ids[0]), "the oldest went");
		assert_eq!(remembered(&file, ids[1]), Some(addr(1)));
	}

	/// A host that moved to its new key keeps its direct address under the
	/// new id, in its place, and an address the new id had goes.
	#[test]
	fn a_rekeyed_host_keeps_its_address_under_the_new_id() {
		let dir = tempfile::tempdir().expect("tmp");
		let file = beside(&dir.path().join("known_hosts"));
		let (old, new) = (NodeId::legacy_from_seed(&[1; 32]), NodeId::from_seed(&[1; 32]));
		remember(&file, new, addr(1));
		remember(&file, old, addr(2));
		remember(&file, host(3), addr(3));
		rekey(&file, old, new);
		assert_eq!(read(&file), vec![(host(3), addr(3)), (new, addr(2))]);
	}

	/// Background updates change process memory immediately without waiting on
	/// disk writes, and queued flushes settle on the latest snapshot.
	#[test]
	fn background_updates_are_immediately_visible_and_flush_in_order() {
		let dir = tempfile::tempdir().expect("tmp");
		let file = beside(&dir.path().join("known_hosts"));
		let id = host(9);
		remember(&file, id, addr(10));

		// Hold the per-file disk lock to simulate a slow disk write while
		// foreground readers and mutations run without blocking.
		let state = state_of(&file);
		let disk_guard = state.disk.lock();
		forget_in_background(&file, id);
		assert_eq!(remembered(&file, id), None, "in-memory forget is immediate while disk stalls");

		remember_in_background(&file, id, addr(20));
		assert_eq!(
			remembered(&file, id),
			Some(addr(20)),
			"subsequent background remember is immediately visible"
		);
		let target_version = state.mem.lock().version;
		drop(disk_guard);

		let limit = std::time::Instant::now() + std::time::Duration::from_secs(2);
		loop {
			if *state.disk.lock() >= target_version {
				break;
			}
			assert!(std::time::Instant::now() < limit, "background flush timed out");
			std::thread::sleep(std::time::Duration::from_millis(10));
		}
		assert_eq!(read(&file), vec![(id, addr(20))]);
	}
}
