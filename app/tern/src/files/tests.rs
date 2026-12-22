//! The hub and its windows end to end: in-process hubs, windows as
//! [`Files`] with replicas built from what they hear, real files in a
//! temporary directory.

use std::{
	path::{Path, PathBuf},
	sync::Arc,
	thread,
	time::{Duration, Instant},
};

use stencil_textbuf::{Bias, ChangeSet, Rope};

use super::{
	client::{FileEvent, Files, Origin},
	hub::{Hub, WATCH_SETTLE},
	wire::{DiskChange, Error},
};
use crate::session::{file::FileRef, hosts::LOCAL};

/// How long a test waits for the hub.
const PATIENCE: Duration = Duration::from_secs(10);

/// A window: its files link and the replica of one document.
struct Window {
	/// The link.
	files:  Files,
	/// The document.
	doc:    u64,
	/// The replica.
	rope:   Rope,
	/// Its text is complete.
	loaded: bool,
	/// Everything heard, in order.
	heard:  Vec<FileEvent>,
}

impl Window {
	/// A window on `hub` opening `path`.
	fn open(hub: &Arc<Hub>, path: &Path) -> Self {
		let mut files = Files::new();
		files.in_process(LOCAL, hub);
		let doc = files.open(&FileRef::local(path), true);
		let mut window = Self { files, doc, rope: Rope::new(), loaded: false, heard: Vec::new() };
		window.until(|w| w.loaded);
		window
	}

	/// Applies what arrived to the replica.
	fn drive(&mut self) {
		let events: Vec<FileEvent> = self.files.poll().collect();
		for event in events {
			match &event {
				FileEvent::Chunk { offset, text, .. } => {
					let _ = self.rope.split_off(*offset);
					self.rope.append(text.clone());
				},
				FileEvent::Loaded { .. } => self.loaded = true,
				FileEvent::Edited { changes, ack: false, .. } => changes.apply(&mut self.rope),
				_ => {},
			}
			self.heard.push(event);
		}
	}

	/// Drives until `done` holds.
	fn until(&mut self, done: impl Fn(&Self) -> bool) {
		let start = Instant::now();
		loop {
			self.drive();
			if done(self) {
				return;
			}
			assert!(start.elapsed() < PATIENCE, "gave up waiting; heard {:?}", self.heard);
			thread::sleep(Duration::from_millis(2));
		}
	}

	/// Types `text` at `at`, as the view would: the replica first.
	fn type_at(&mut self, at: usize, text: &str) {
		let changes = ChangeSet::insert(self.rope.len(), at, text);
		changes.apply(&mut self.rope);
		self.files.edit(self.doc, &changes);
	}

	/// The replica's text.
	fn text(&self) -> String {
		self.rope.chunks().collect()
	}

	/// Whether it heard an event `matches` accepts.
	fn heard(&self, matches: impl Fn(&FileEvent) -> bool) -> bool {
		self.heard.iter().any(matches)
	}
}

/// A file named `name` holding `text` in a new temporary directory.
fn fixture(name: &str, text: &str) -> (tempfile::TempDir, PathBuf) {
	let dir = tempfile::tempdir().expect("temp dir");
	let path = dir.path().join(name);
	std::fs::write(&path, text).expect("write fixture");
	let path = path.canonicalize().expect("canonical");
	(dir, path)
}

/// A hub without journals.
fn hub() -> Arc<Hub> {
	Arc::new(Hub::start(None).expect("hub"))
}

#[test]
fn concurrent_edits_from_two_windows_converge() {
	let (_dir, path) = fixture("a.txt", "hello\nworld\n");
	let hub = hub();
	let (mut a, mut b) = (Window::open(&hub, &path), Window::open(&hub, &path));
	// Both type before hearing of the other's change.
	for i in 0..20 {
		a.type_at(0, &format!("a{i} "));
		b.type_at(b.rope.len(), &format!("b{i}\n"));
		let middle = a.rope.floor_char(a.rope.len() / 2);
		a.type_at(middle, "·");
	}
	let start = Instant::now();
	while (a.text(), a.files.dirty(a.doc)) != (b.text(), b.files.dirty(b.doc)) {
		a.drive();
		b.drive();
		assert!(start.elapsed() < PATIENCE, "diverged:\n{}\n---\n{}", a.text(), b.text());
		thread::sleep(Duration::from_millis(2));
	}
	assert!(a.text().starts_with("a19 "), "{}", a.text());
	assert!(a.text().ends_with("b19\n"), "{}", a.text());
	assert_eq!(a.text().matches('·').count(), 20);
	// The hub holds the same text: a third window opening now sees it.
	let c = Window::open(&hub, &path);
	assert_eq!(c.text(), a.text());
}

#[test]
fn save_writes_the_acknowledged_text_and_every_window_turns_clean() {
	let (_dir, path) = fixture("s.txt", "one\ntwo\n");
	let hub = hub();
	let (mut a, mut b) = (Window::open(&hub, &path), Window::open(&hub, &path));
	a.type_at(4, "one and a half\n");
	a.files.save(a.doc, None, None);
	a.until(|w| w.heard(|e| matches!(e, FileEvent::Saved { clean: true, .. })));
	assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\none and a half\ntwo\n");
	b.until(|w| w.heard(|e| matches!(e, FileEvent::Saved { .. })));
	assert_eq!(b.text(), a.text());
	assert!(!a.files.dirty(a.doc) && !b.files.dirty(b.doc));
	// The save's own write is not taken for an outside change.
	thread::sleep(WATCH_SETTLE + Duration::from_millis(300));
	a.drive();
	assert!(!a.heard(|e| matches!(e, FileEvent::Changed { .. })), "{:?}", a.heard);
}

#[test]
fn a_clean_buffer_follows_the_disk_as_an_edit_that_keeps_carets_on_their_text() {
	let (_dir, path) = fixture("r.txt", "alpha\nbeta\ngamma\ndelta\n");
	let hub = hub();
	let mut a = Window::open(&hub, &path);
	// A caret at the start of "gamma".
	let caret = a.text().find("gamma").unwrap();
	std::fs::write(&path, "alpha\nBETA, longer\nbeta\ngamma\ndelta\nepsilon\n").unwrap();
	a.until(|w| w.heard(|e| matches!(e, FileEvent::Changed { kind: DiskChange::Reloaded, .. })));
	let changes = a
		.heard
		.iter()
		.find_map(|e| match e {
			FileEvent::Edited { changes, origin: Origin::Disk, .. } => Some(changes.clone()),
			_ => None,
		})
		.expect("a reload edit");
	assert_eq!(a.text(), "alpha\nBETA, longer\nbeta\ngamma\ndelta\nepsilon\n");
	let moved = changes.map(caret, Bias::After);
	assert_eq!(&a.text()[moved..moved + 5], "gamma");
	assert!(!a.files.dirty(a.doc));
}

/// How many times `window` heard its file changed on disk as `kind`.
fn disk_changes(window: &Window, kind: DiskChange) -> usize {
	window
		.heard
		.iter()
		.filter(|e| matches!(e, FileEvent::Changed { kind: k, .. } if *k == kind))
		.count()
}

#[test]
fn a_dirty_buffer_hears_of_a_file_written_in_steps_once() {
	let (_dir, path) = fixture("steps.txt", "x\n");
	let hub = hub();
	let mut a = Window::open(&hub, &path);
	a.type_at(0, "mine ");
	a.until(|w| w.heard(|e| matches!(e, FileEvent::Edited { ack: true, .. })));
	for step in 1..=5 {
		std::fs::write(&path, format!("theirs {step}\n")).unwrap();
		thread::sleep(Duration::from_millis(100));
	}
	a.until(|w| disk_changes(w, DiskChange::Modified) == 1);
	thread::sleep(WATCH_SETTLE + Duration::from_millis(300));
	a.drive();
	assert_eq!(disk_changes(&a, DiskChange::Modified), 1, "{:?}", a.heard);
	assert_eq!(a.text(), "mine x\n");
}

#[test]
fn a_dirty_buffer_reports_the_outside_change_instead_of_following_it() {
	let (_dir, path) = fixture("c.txt", "x\n");
	let hub = hub();
	let mut a = Window::open(&hub, &path);
	a.type_at(0, "mine ");
	a.until(|w| w.heard(|e| matches!(e, FileEvent::Edited { ack: true, .. })));
	std::fs::write(&path, "theirs\n").unwrap();
	a.until(|w| w.heard(|e| matches!(e, FileEvent::Changed { kind: DiskChange::Modified, .. })));
	assert_eq!(a.text(), "mine x\n");
	// Saving now asks first; with the user's word it overwrites.
	a.files.save(a.doc, None, None);
	a.until(|w| w.heard(|e| matches!(e, FileEvent::SaveFailed { .. })));
	let over = a.heard.iter().find_map(|e| match e {
		FileEvent::SaveFailed { failure: super::wire::SaveFailure::Changed(disk), .. } => {
			Some(disk.hash)
		},
		_ => None,
	});
	a.files.save(a.doc, None, over);
	a.until(|w| w.heard(|e| matches!(e, FileEvent::Saved { .. })));
	assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine x\n");
}

/// How many acknowledgements of its own changes `window` heard.
fn acks(window: &Window) -> usize {
	window
		.heard
		.iter()
		.filter(|e| matches!(e, FileEvent::Edited { ack: true, .. }))
		.count()
}

#[test]
fn a_file_written_with_the_dirty_buffers_own_text_is_no_conflict() {
	let (_dir, path) = fixture("same.txt", "x\n");
	let hub = hub();
	let mut a = Window::open(&hub, &path);
	a.type_at(0, "mine ");
	a.until(|w| acks(w) == 1);
	std::fs::write(&path, "mine x\n").unwrap();
	a.until(|w| !w.files.dirty(w.doc));
	assert_eq!(disk_changes(&a, DiskChange::Modified), 0, "{:?}", a.heard);
	// A save running into the same is no conflict either.
	a.type_at(0, "more ");
	a.until(|w| acks(w) == 2);
	std::fs::write(&path, "more mine x\n").unwrap();
	a.files.save(a.doc, None, None);
	a.until(|w| w.heard(|e| matches!(e, FileEvent::Saved { .. })));
	assert!(!a.heard(|e| matches!(e, FileEvent::SaveFailed { .. })), "{:?}", a.heard);
	assert_eq!(std::fs::read_to_string(&path).unwrap(), "more mine x\n");
}

#[test]
fn a_buffer_whose_edits_were_undone_follows_the_disk() {
	let (_dir, path) = fixture("undone.txt", "x\n");
	let hub = hub();
	let mut a = Window::open(&hub, &path);
	a.type_at(0, "mine ");
	let undo = ChangeSet::delete(a.rope.len(), 0..5);
	undo.apply(&mut a.rope);
	a.files.edit(a.doc, &undo);
	a.until(|w| acks(w) == 2);
	assert!(a.files.dirty(a.doc), "dirty by version, though its text is the disk's");
	std::fs::write(&path, "theirs\n").unwrap();
	a.until(|w| w.heard(|e| matches!(e, FileEvent::Changed { kind: DiskChange::Reloaded, .. })));
	assert_eq!(disk_changes(&a, DiskChange::Modified), 0, "{:?}", a.heard);
	assert_eq!(a.text(), "theirs\n");
	assert!(!a.files.dirty(a.doc));
}

#[test]
fn a_window_that_was_away_catches_up_and_resends_what_it_typed() {
	let (_dir, path) = fixture("w.txt", "base\n");
	let hub = hub();
	let (mut a, mut b) = (Window::open(&hub, &path), Window::open(&hub, &path));
	a.files.disconnect(LOCAL);
	a.type_at(0, "offline ");
	b.type_at(5, "online ");
	b.until(|w| w.heard(|e| matches!(e, FileEvent::Edited { ack: true, .. })));
	a.files.in_process(LOCAL, &hub);
	let start = Instant::now();
	while (a.text(), a.files.dirty(a.doc)) != (b.text(), b.files.dirty(b.doc)) {
		a.drive();
		b.drive();
		assert!(start.elapsed() < PATIENCE, "diverged:\n{}\n---\n{}", a.text(), b.text());
		thread::sleep(Duration::from_millis(2));
	}
	assert_eq!(a.text(), "offline base\nonline ");
	assert!(!a.heard(|e| matches!(e, FileEvent::Reopened { .. })));
}

/// A stat the link dropped fails rather than staying asked forever (a
/// terminal link hovered during an outage would never be checked again); once
/// the link is back, asking again is answered.
#[test]
fn a_stat_the_link_dropped_fails_and_is_answered_once_back() {
	let (_dir, path) = fixture("s.txt", "x\n");
	let hub = hub();
	let mut w = Window::open(&hub, &path);
	let file = FileRef::local(&path);
	let failed = |ticket: u64| {
		move |w: &Window| {
			w.heard(|e| matches!(e, FileEvent::Failed { ticket: t, .. } if *t == ticket))
		}
	};
	let dropped = w.files.stat(&file);
	w.files.disconnect(LOCAL);
	w.until(failed(dropped));
	let away = w.files.stat(&file);
	w.until(failed(away));
	w.files.in_process(LOCAL, &hub);
	let back = w.files.stat(&file);
	w.until(|w| {
		w.heard(|e| matches!(e, FileEvent::Stat { ticket, stat: Ok(_), .. } if *ticket == back))
	});
	assert!(
		!w.heard(|e| matches!(e, FileEvent::Stat { ticket, .. } if *ticket == dropped)),
		"a failed stat is not answered as well"
	);
}

#[test]
fn unsaved_text_survives_a_crash_through_its_journal() {
	let (dir, path) = fixture("j.txt", "saved\n");
	let journals = dir.path().join("buffers");
	let crashed = Arc::new(Hub::start(Some(journals.clone())).expect("hub"));
	let mut a = Window::open(&crashed, &path);
	a.type_at(0, "unsaved ");
	let start = Instant::now();
	while std::fs::read_dir(&journals).map_or_default(|d| {
		d.filter_map(Result::ok)
			.filter(|e| e.path().extension().is_some_and(|x| x == "journal"))
			.count()
	}) == 0
	{
		a.drive();
		assert!(start.elapsed() < PATIENCE, "no journal written");
		thread::sleep(Duration::from_millis(10));
	}
	// A crash: the hub never stops (nothing flushes, nothing cleans up).
	std::mem::forget(a);
	std::mem::forget(crashed);
	let restarted = Arc::new(Hub::start(Some(journals.clone())).expect("hub"));
	let b = Window::open(&restarted, &path);
	assert_eq!(b.text(), "unsaved saved\n");
	let meta = b.heard.iter().find_map(|e| match e {
		FileEvent::Meta { meta, first: true, .. } => Some(meta.clone()),
		_ => None,
	});
	let meta = meta.expect("meta");
	assert!(meta.restored && !meta.clean, "{meta:?}");
	assert!(b.files.dirty(b.doc));
	// Saving it removes the journal.
	let mut b = b;
	b.files.save(b.doc, None, None);
	b.until(|w| w.heard(|e| matches!(e, FileEvent::Saved { .. })));
	assert_eq!(std::fs::read_to_string(&path).unwrap(), "unsaved saved\n");
	let left = std::fs::read_dir(&journals)
		.unwrap()
		.filter_map(Result::ok)
		.filter(|e| e.path().extension().is_some_and(|x| x == "journal"))
		.count();
	assert_eq!(left, 0);
}

#[test]
fn binary_content_is_refused_as_text_and_read_by_range() {
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("blob.bin");
	let bytes: Vec<u8> = (0..=255u8).cycle().take(3 << 20).collect();
	std::fs::write(&path, &bytes).unwrap();
	let hub = hub();
	let mut files = Files::new();
	files.in_process(LOCAL, &hub);
	let file = FileRef::local(&path);
	let doc = files.open(&file, false);
	let mut heard = Vec::new();
	wait(
		&mut files,
		&mut heard,
		|e| matches!(e, FileEvent::Failed { ticket, .. } if *ticket == doc),
	);
	let size = bytes.len() as u64;
	assert!(
		matches!(heard[..], [FileEvent::Failed { error: Error::Binary(n), .. }] if n == size),
		"{heard:?}"
	);
	let ticket = files.bytes(&file, 1000..(2 << 20) + 5);
	heard.clear();
	wait(&mut files, &mut heard, |e| matches!(e, FileEvent::Bytes { last: true, .. }));
	let mut got = Vec::new();
	for event in heard {
		let FileEvent::Bytes { ticket: t, offset, bytes: piece, .. } = event else {
			panic!("unexpected {event:?}");
		};
		assert_eq!((t, offset), (ticket, 1000 + got.len() as u64));
		assert!(piece.len() <= super::wire::CHUNK);
		got.extend_from_slice(&piece);
	}
	assert_eq!(got, bytes[1000..(2 << 20) + 5]);
}

/// A read past one window ([`super::client::READ_WINDOW`]) to the end of
/// the file comes whole, in order and under its one ticket, with only its
/// very last piece marked last.
#[test]
fn a_read_larger_than_a_window_comes_whole_and_ends_once() {
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("video.mp4");
	let size = super::client::READ_WINDOW * 2 + 12_345;
	let bytes: Vec<u8> = (0..=250u8).cycle().take(size as usize).collect();
	std::fs::write(&path, &bytes).unwrap();
	let hub = hub();
	let mut files = Files::new();
	files.in_process(LOCAL, &hub);
	let file = FileRef::local(&path);
	let ticket = files.bytes(&file, 7..u64::MAX);
	let mut heard = Vec::new();
	wait(&mut files, &mut heard, |e| matches!(e, FileEvent::Bytes { last: true, .. }));
	let mut got = Vec::new();
	let pieces = heard.len();
	for (at, event) in heard.into_iter().enumerate() {
		let FileEvent::Bytes { ticket: t, offset, bytes: piece, size: told, last } = event else {
			panic!("unexpected {event:?}");
		};
		assert_eq!((t, offset, told), (ticket, 7 + got.len() as u64, size));
		assert_eq!(last, at + 1 == pieces, "only the final piece is last");
		got.extend_from_slice(&piece);
	}
	assert_eq!(got, bytes[7..]);
}

#[test]
fn thumbnail_reads_reject_oversized_or_overlapping_replies() {
	use crate::daemon::{client::Client, wire as daemon};

	let client = Client::replaying(daemon::THUMBNAIL_LEVEL);
	let mut files = Files::new();
	files.connect(LOCAL, &client);
	let file = FileRef::local("movie.mp4");
	for invalid in [(1, super::wire::MAX_THUMBNAIL_BYTES + 1, false), (0, 2, true)] {
		let ticket = files.thumbnail(&file);
		for (offset, size, last) in [(0, 2, false), invalid] {
			client.replay(daemon::Reply::File(super::wire::Reply::Bytes {
				id: ticket,
				offset,
				bytes: bytes::Bytes::from_static(b"x"),
				size,
				last,
			}));
		}
		let events: Vec<_> = files.poll().collect();
		assert!(matches!(&events[..], [
			FileEvent::Bytes { ticket: first, last: false, .. },
			FileEvent::Failed { ticket: failed, .. },
		] if *first == ticket && *failed == ticket));
	}
}

#[test]
fn an_older_daemon_fails_a_thumbnail_without_waiting_for_a_reply() {
	use crate::daemon::{client::Client, wire as daemon};

	let mut files = Files::new();
	files.connect(LOCAL, &Client::replaying(daemon::THUMBNAIL_LEVEL - 1));
	let ticket = files.thumbnail(&FileRef::local("picture.png"));
	assert!(
		files
			.poll()
			.any(|e| matches!(e, FileEvent::Failed { ticket: id, .. } if id == ticket))
	);
}

#[test]
fn a_pdf_with_no_nul_up_front_is_refused_as_text() {
	// Its first stream is a long, readable XMP packet (tern-sdk#59).
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("paper.pdf");
	let mut bytes = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n1 0 obj\n<</Type/Metadata>>stream\n".to_vec();
	bytes.extend(b"<x:xmpmeta xmlns:x='adobe:ns:meta/'></x:xmpmeta>\n".repeat(400));
	bytes.extend(b"endstream\nendobj\n\0\x01\x02%%EOF\n");
	std::fs::write(&path, &bytes).unwrap();
	let hub = hub();
	let mut files = Files::new();
	files.in_process(LOCAL, &hub);
	let doc = files.open(&FileRef::local(&path), false);
	let mut heard = Vec::new();
	wait(
		&mut files,
		&mut heard,
		|e| matches!(e, FileEvent::Failed { ticket, .. } if *ticket == doc),
	);
	let size = bytes.len() as u64;
	assert!(
		matches!(heard[..], [FileEvent::Failed { error: Error::Binary(n), .. }] if n == size),
		"{heard:?}"
	);
}

#[test]
fn a_clean_buffer_whose_file_turns_binary_is_let_go_not_decoded() {
	// Opened empty (a tool about to write it), then written as a PNG.
	let (_dir, path) = fixture("shot.png", "");
	let hub = hub();
	let mut a = Window::open(&hub, &path);
	let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x02\0\0\0";
	std::fs::write(&path, png).unwrap();
	a.until(|w| w.heard(|e| matches!(e, FileEvent::Changed { kind: DiskChange::Binary, .. })));
	assert!(
		!a.heard(|e| matches!(e, FileEvent::Edited { origin: Origin::Disk, .. })),
		"{:?}",
		a.heard
	);
	// The buffer is gone: opening the file again reads it as a binary.
	let doc = a.files.open(&FileRef::local(&path), false);
	let mut heard = Vec::new();
	wait(
		&mut a.files,
		&mut heard,
		|e| matches!(e, FileEvent::Failed { ticket, .. } if *ticket == doc),
	);
	let size = png.len() as u64;
	assert!(
		matches!(heard[..], [FileEvent::Failed { error: Error::Binary(n), .. }] if n == size),
		"{heard:?}"
	);
}

#[test]
fn a_watched_binary_hears_every_rewrite_until_it_closes() {
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("out.pdf");
	let pdf = |pages: usize| {
		let mut bytes = b"%PDF-1.4\n\0\x01\x02\n".to_vec();
		bytes.extend(b"1 0 obj <</Type/Page>> endobj\n".repeat(pages));
		bytes.extend(b"%%EOF\n");
		bytes
	};
	std::fs::write(&path, pdf(1)).unwrap();
	let file = FileRef::local(&path);
	let hub = hub();
	// Two windows show it; each follows it on disk.
	let mut windows: Vec<(Files, u64, Vec<FileEvent>)> = (0..2)
		.map(|_| {
			let mut files = Files::new();
			files.in_process(LOCAL, &hub);
			let doc = files.open(&file, false);
			let mut heard = Vec::new();
			wait(
				&mut files,
				&mut heard,
				|e| matches!(e, FileEvent::Failed { ticket, error: Error::Binary(_) } if *ticket == doc),
			);
			files.watch(doc, &file);
			(files, doc, Vec::new())
		})
		.collect();
	let told = |doc: u64, size: Option<usize>| {
		move |e: &FileEvent| match e {
			FileEvent::Watched { doc: d, stat } if *d == doc => {
				stat.as_ref().ok().map(|s| s.size) == size.map(|n| n as u64)
			},
			_ => false,
		}
	};
	for (files, doc, heard) in &mut windows {
		wait(files, heard, told(*doc, Some(pdf(1).len())));
	}

	// A build writes it again; then cleans it away and writes it anew.
	std::fs::write(&path, pdf(3)).unwrap();
	for (files, doc, heard) in &mut windows {
		wait(files, heard, told(*doc, Some(pdf(3).len())));
	}
	std::fs::remove_file(&path).unwrap();
	for (files, doc, heard) in &mut windows {
		let doc = *doc;
		wait(
			files,
			heard,
			|e| matches!(e, FileEvent::Watched { doc: d, stat: Err(Error::NotFound) } if *d == doc),
		);
	}
	std::fs::write(&path, pdf(2)).unwrap();
	for (files, doc, heard) in &mut windows {
		wait(files, heard, told(*doc, Some(pdf(2).len())));
	}

	// The first window closes it: the second still hears, the first no more.
	let (first, rest) = windows.split_first_mut().unwrap();
	first.0.close(first.1);
	std::fs::write(&path, pdf(5)).unwrap();
	let (files, doc, heard) = &mut rest[0];
	wait(files, heard, told(*doc, Some(pdf(5).len())));
	thread::sleep(Duration::from_millis(100));
	let after: Vec<FileEvent> = first.0.poll().collect();
	assert!(after.is_empty(), "{after:?}");
}

/// Polls `files` into `heard` until an event `done` accepts arrives.
fn wait(files: &mut Files, heard: &mut Vec<FileEvent>, done: impl Fn(&FileEvent) -> bool) {
	let start = Instant::now();
	loop {
		heard.extend(files.poll());
		if heard.iter().any(&done) {
			return;
		}
		assert!(start.elapsed() < PATIENCE, "gave up waiting; heard {heard:?}");
		thread::sleep(Duration::from_millis(2));
	}
}

#[test]
fn a_file_that_turns_out_not_to_be_utf8_loads_again_as_windows_1252() {
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("latin1.txt");
	// Valid UTF-8 for more than one chunk, then a lone Latin-1 byte.
	let mut bytes = "naïve line\n".repeat(200_000).into_bytes();
	bytes.extend_from_slice(b"caf\xe9\n");
	std::fs::write(&path, &bytes).unwrap();
	let hub = hub();
	let w = Window::open(&hub, &path);
	let expected: String = bytes.iter().map(|&b| char::from(b)).collect();
	assert_eq!(w.text(), expected);
	let last_meta = w.heard.iter().rev().find_map(|e| match e {
		FileEvent::Meta { meta, .. } => Some(meta.clone()),
		_ => None,
	});
	let meta = last_meta.unwrap();
	assert_eq!(meta.text.encoding, stencil_textbuf::encoding::WINDOWS_1252);
	assert!(w.heard(|e| matches!(e, FileEvent::Chunk { offset: 0, done, .. } if *done > 0)));
}

/// A hub keeping journals (and so notes) under `dir`.
fn hub_in(dir: &Path) -> Arc<Hub> {
	Arc::new(Hub::start(Some(dir.join("buffers"))).expect("hub"))
}

/// Note `id`'s file under `dir` ([`super::hub::notes_dir`]).
fn note_file(dir: &Path, id: &str) -> PathBuf {
	super::hub::notes_dir(&dir.join("buffers")).join(format!("{id}.md"))
}

#[test]
fn a_note_saves_itself_and_is_never_dirty() {
	let dir = tempfile::tempdir().unwrap();
	let hub = hub_in(dir.path());
	let mut w = Window::open(&hub, Path::new("note:0a1b2c"));
	assert_eq!(w.text(), "", "a new note is empty");
	w.type_at(0, "# Groceries\n");
	assert!(!w.files.dirty(w.doc), "typing never makes a note dirty");
	w.until(|w| w.heard(|e| matches!(e, FileEvent::Saved { .. })));
	assert_eq!(std::fs::read_to_string(note_file(dir.path(), "0a1b2c")).unwrap(), "# Groceries\n");
	let meta = w.heard.iter().find_map(|e| match e {
		FileEvent::Meta { meta, first: true, .. } => Some(meta.clone()),
		_ => None,
	});
	assert_eq!(meta.expect("meta").path, "note:0a1b2c", "windows only see the note's name");
}

#[test]
fn a_note_outlives_its_window_and_its_hub() {
	let dir = tempfile::tempdir().unwrap();
	let hub = hub_in(dir.path());
	let mut w = Window::open(&hub, Path::new("note:feed"));
	w.type_at(0, "typed just before quitting");
	// Straight away: the hub has not saved yet, its stop writes it.
	w.until(|w| w.heard(|e| matches!(e, FileEvent::Edited { ack: true, .. })));
	drop(w);
	drop(hub);
	let hub = hub_in(dir.path());
	let back = Window::open(&hub, Path::new("note:feed"));
	assert_eq!(back.text(), "typed just before quitting");
}

#[test]
fn deleting_a_note_removes_it_for_good() {
	let dir = tempfile::tempdir().unwrap();
	let hub = hub_in(dir.path());
	let mut w = Window::open(&hub, Path::new("note:gone"));
	w.type_at(0, "short-lived");
	let file = FileRef::local("note:gone");
	w.files.close(w.doc);
	w.files.delete_note(&file);
	let path = note_file(dir.path(), "gone");
	let start = Instant::now();
	while path.exists() {
		assert!(start.elapsed() < PATIENCE, "the note file stayed");
		thread::sleep(Duration::from_millis(5));
	}
	let again = Window::open(&hub, Path::new("note:gone"));
	assert_eq!(again.text(), "", "a deleted note comes back empty");
}

#[test]
fn save_as_turns_a_note_into_an_ordinary_file() {
	let dir = tempfile::tempdir().unwrap();
	let hub = hub_in(dir.path());
	let mut w = Window::open(&hub, Path::new("note:keep"));
	w.type_at(0, "keep me\n");
	let to = dir.path().join("kept.md");
	w.files.save(w.doc, Some(to.clone()), None);
	w.until(|w| {
		w.heard(
			|e| matches!(e, FileEvent::Meta { first: false, meta, .. } if !meta.path.starts_with("note:")),
		)
	});
	w.until(|w| w.heard(|e| matches!(e, FileEvent::Saved { .. })));
	assert_eq!(std::fs::read_to_string(&to).unwrap(), "keep me\n");
	let start = Instant::now();
	while note_file(dir.path(), "keep").exists() {
		assert!(start.elapsed() < PATIENCE, "the note file stayed");
		thread::sleep(Duration::from_millis(5));
	}
	// Now an ordinary file: unsaved typing makes it dirty.
	w.type_at(0, "more ");
	assert!(w.files.dirty(w.doc));
}

#[test]
fn a_note_name_that_could_leave_the_notes_folder_is_refused() {
	let hub = hub();
	let mut files = Files::new();
	files.in_process(LOCAL, &hub);
	let doc = files.open(&FileRef::local("note:../../etc/passwd"), true);
	let mut heard = Vec::new();
	wait(
		&mut files,
		&mut heard,
		|e| matches!(e, FileEvent::Failed { ticket, .. } if *ticket == doc),
	);
}

#[test]
fn a_note_deleted_while_the_link_is_down_goes_when_it_is_back() {
	let dir = tempfile::tempdir().unwrap();
	let hub = hub_in(dir.path());
	let mut w = Window::open(&hub, Path::new("note:later"));
	w.type_at(0, "bye");
	let file = FileRef::local("note:later");
	w.files.close(w.doc);
	w.files.disconnect(LOCAL);
	w.files.delete_note(&file);
	let path = note_file(dir.path(), "later");
	thread::sleep(Duration::from_millis(100));
	assert!(path.exists(), "nothing reached the hub while away");
	w.files.in_process(LOCAL, &hub);
	let start = Instant::now();
	while path.exists() {
		assert!(start.elapsed() < PATIENCE, "the deletion never went");
		thread::sleep(Duration::from_millis(5));
	}
}

#[test]
fn orphaned_notes_go_once_and_named_open_or_fresh_ones_stay() {
	let dir = tempfile::tempdir().unwrap();
	let notes = super::hub::notes_dir(&dir.path().join("buffers"));
	std::fs::create_dir_all(&notes).unwrap();
	let old = std::time::SystemTime::now() - super::hub::ORPHAN_AGE - Duration::from_secs(60);
	for id in ["named", "orphan", "open"] {
		let file = std::fs::File::create(notes.join(format!("{id}.md"))).unwrap();
		file.set_modified(old).unwrap();
	}
	std::fs::write(notes.join("fresh.md"), "just made").unwrap();
	let hub = hub_in(dir.path());
	let _w = Window::open(&hub, Path::new("note:open"));
	let structure = r#"{"panes":[{"file":{"path":"note:named","mode":"rendered"}}]}"#;
	hub.reconcile_notes(super::hub::note_ids_in(structure));
	let start = Instant::now();
	while notes.join("orphan.md").exists() {
		assert!(start.elapsed() < PATIENCE, "the orphan stayed");
		thread::sleep(Duration::from_millis(5));
	}
	for id in ["named", "open", "fresh"] {
		assert!(notes.join(format!("{id}.md")).exists(), "{id} went");
	}
	// Only the first structure counts.
	hub.reconcile_notes(Vec::new());
	thread::sleep(Duration::from_millis(100));
	assert!(notes.join("named.md").exists());
}

#[test]
fn a_structure_names_its_notes() {
	let json = r#"{"a":{"path":"note:0a1b"},"b":{"path":"/tmp/note:x.md"},"c":"note:../etc","d":{"path":"note:ff_2"}}"#;
	assert_eq!(super::hub::note_ids_in(json), ["0a1b", "ff_2"]);
}

#[test]
fn closing_right_after_typing_keeps_the_last_keystrokes() {
	let dir = tempfile::tempdir().unwrap();
	let hub = hub_in(dir.path());
	let mut w = Window::open(&hub, Path::new("note:quick"));
	// The first change is in flight, the rest wait behind it.
	for (at, c) in "Oat milk".char_indices() {
		w.type_at(at, &c.to_string());
	}
	w.files.close(w.doc);
	let start = Instant::now();
	loop {
		w.drive();
		let back = std::fs::read_to_string(note_file(dir.path(), "quick")).unwrap_or_default();
		if back == "Oat milk" {
			break;
		}
		assert!(start.elapsed() < PATIENCE, "the note lost its last keystrokes: {back:?}");
		thread::sleep(Duration::from_millis(5));
	}
}

#[test]
fn a_search_brings_the_projects_matching_lines_and_a_newer_one_silences_it() {
	use stencil_files::{proto::path_string, search};

	let dir = tempfile::tempdir().unwrap();
	let src = dir.path().join("src");
	std::fs::create_dir_all(&src).unwrap();
	std::fs::write(src.join("a.rs"), "one\n  needle two\n").unwrap();
	std::fs::write(src.join("b.rs"), "nothing\n").unwrap();
	let hub = hub();
	let mut files = Files::new();
	files.in_process(LOCAL, &hub);
	let mut heard = Vec::new();
	let first = files.search(LOCAL, &src, "needle");
	let ticket = files.search(LOCAL, &src, "two");
	wait(
		&mut files,
		&mut heard,
		|e| matches!(e, FileEvent::Found { ticket: t, done: true, .. } if *t == ticket),
	);
	let mut found = Vec::new();
	for event in &heard {
		match event {
			FileEvent::Found { ticket: t, root, files, capped, .. } if *t == ticket => {
				assert_eq!((root.as_str(), *capped), (path_string(&src).as_str(), false));
				found.extend(files.iter().cloned());
			},
			other => panic!("only the newer search is heard: {other:?}"),
		}
	}
	assert_eq!(found, [search::File {
		path:  String::from("a.rs"),
		lines: vec![search::Line {
			number: 2,
			column: 10,
			text:   String::from("needle two"),
			ranges: vec![std::ops::Range { start: 7, end: 10 }],
			before: Vec::new(),
			after:  Vec::new(),
		}],
	}]);
	assert_ne!(first, ticket);

	let missing = files.search(LOCAL, &dir.path().join("gone"), "x");
	wait(
		&mut files,
		&mut heard,
		|e| matches!(e, FileEvent::Failed { ticket, error: Error::NotFound } if *ticket == missing),
	);
}

fn path_query(files: &mut Files, path: &Path, method: &str, col: usize) -> u64 {
	files.lsp_query(
		LOCAL,
		path.display().to_string(),
		method,
		serde_json::json!({"line": 1, "col": col}).to_string(),
	)
}

fn path_reply(files: &mut Files, ticket: u64) -> Result<serde_json::Value, String> {
	let mut heard = Vec::new();
	wait(
		files,
		&mut heard,
		|e| matches!(e, FileEvent::LspQueryResponse { ticket: t, .. } if *t == ticket),
	);
	heard
		.into_iter()
		.find_map(|e| match e {
			FileEvent::LspQueryResponse { ticket: t, ok, payload_json } if t == ticket => {
				Some(if ok {
					Ok(serde_json::from_str(&payload_json).unwrap())
				} else {
					Err(serde_json::from_str(&payload_json).unwrap())
				})
			},
			_ => None,
		})
		.unwrap()
}

#[test]
fn path_queries_report_disabled_and_missing_files_without_opening_an_editor() {
	let dir = tempfile::tempdir().unwrap();
	let missing = dir.path().join("missing.rs");
	let hub = hub();
	let mut files = Files::new();
	files.in_process(LOCAL, &hub);
	let fails = |files: &mut Files, path: &Path, code: &str| {
		let ticket = path_query(files, path, "hover", 1);
		let error = path_reply(files, ticket).unwrap_err();
		assert!(error.starts_with(code), "{error}");
	};
	fails(&mut files, &missing, "disabled:");
	files.set_lsp_config(stencil_lsp::LspConfig { enabled: true, ..Default::default() });
	fails(&mut files, &missing, "not_found:");
	fails(&mut files, dir.path(), "not_text:");
	let binary = dir.path().join("binary.rs");
	std::fs::write(&binary, b"\0\0\0").unwrap();
	fails(&mut files, &binary, "not_text:");
	#[cfg(unix)]
	{
		let cycle = dir.path().join("loop.rs");
		std::os::unix::fs::symlink(&cycle, &cycle).unwrap();
		fails(&mut files, &cycle, "io:");
	}
}

/// Runs the test binary as the workspace's language server over stdio.
pub fn mock_lsp() -> stencil_lsp::LspConfig {
	let mut cfg = stencil_lsp::LspConfig { enabled: true, ..Default::default() };
	cfg.servers
		.insert("rust".into(), stencil_lsp::ServerOverride {
			command: Some(std::env::current_exe().unwrap().display().to_string()),
			args: Some(
				[
					"--exact",
					"files::tests::definition_uses_the_synced_source_and_each_targets_scalar_columns",
					"mock-lsp",
					"--quiet",
					"--nocapture",
				]
				.map(String::from)
				.into(),
			),
			..Default::default()
		});
	cfg
}

fn serve_queries() {
	use serde_json::json;
	use stencil_lsp::rpc::{IncomingMessage, OutgoingResponse, read_frame, write_frame};
	let mut input = std::io::stdin().lock();
	let mut output = std::io::stdout().lock();
	let mut held = None;
	while let Some(msg) = read_frame(&mut input).unwrap() {
		match msg {
			IncomingMessage::Request { id, method, params } => {
				let result = match method.as_str() {
					"initialize" => {
						let deadline = Instant::now() + PATIENCE;
						while Path::new("starting").exists() {
							assert!(Instant::now() < deadline, "startup not released");
							thread::sleep(Duration::from_millis(2));
						}
						json!({"capabilities": {"textDocumentSync": 1, "definitionProvider":true, "hoverProvider":true}})
					},
					"textDocument/definition" => {
						let target = std::env::current_dir().unwrap().join("target.rs");
						json!([
							{"uri":params["textDocument"]["uri"],"range":{"start":params["position"],"end":{"line":0,"character":4}}},
							{"uri":stencil_lsp::uri::path_to_uri(&target),"range":{"start":{"line":0,"character":5},"end":{"line":0,"character":8}}}
						])
					},
					"textDocument/hover" => {
						held = Some(serde_json::to_value(id).unwrap());
						std::fs::write("hovering", "").unwrap();
						continue;
					},
					_ => serde_json::Value::Null,
				};
				write_frame(&mut output, &OutgoingResponse {
					jsonrpc: "2.0",
					id,
					result: Some(result),
					error: None,
				})
				.unwrap();
			},
			IncomingMessage::Notification { method, params }
				if method == "$/cancelRequest" && held.as_ref() == Some(&params["id"]) =>
			{
				std::fs::write("canceled", "").unwrap();
			},
			IncomingMessage::Notification { method, .. } if method == "exit" => break,
			_ => {},
		}
	}
}

#[test]
fn definition_uses_the_synced_source_and_each_targets_scalar_columns() {
	if std::env::args().any(|a| a == "mock-lsp") {
		serve_queries();
		return;
	}
	let (dir, source) = fixture("source.rs", "abcdefg");
	let root = source.parent().unwrap();
	std::fs::write(root.join("Cargo.toml"), "").unwrap();
	let target = root.join("target.rs");
	std::fs::write(&target, "x\u{1f642}\u{1f642}foo").unwrap();
	let gate = dir.path().join("starting");
	std::fs::write(&gate, "").unwrap();
	let hub = hub();
	let mut w = Window::open(&hub, &source);
	w.files.set_lsp_config(mock_lsp());
	let ticket = path_query(&mut w.files, &source, "definition", 3);
	w.type_at(0, "\u{1f642}");
	w.until(|w| w.heard(|e| matches!(e, FileEvent::Edited { ack: true, .. })));
	std::fs::remove_file(gate).unwrap();
	let reply = path_reply(&mut w.files, ticket).unwrap();
	assert_eq!(
		reply,
		serde_json::json!([
			{"path":source, "line":1, "col":3, "end_line":1, "end_col":4},
			{"path":target, "line":1, "col":4, "end_line":1, "end_col":7}
		])
	);
}

#[test]
fn a_query_reads_an_unsaved_new_file_before_its_first_save() {
	let dir = tempfile::tempdir().unwrap();
	let root = dunce::canonicalize(dir.path()).unwrap();
	std::fs::write(root.join("Cargo.toml"), "").unwrap();
	let path = root.join("untitled.rs");
	let hub = hub();
	let mut w = Window::open(&hub, &path);
	w.files.set_lsp_config(mock_lsp());
	w.type_at(0, "abcde");
	let ticket = path_query(&mut w.files, &path, "definition", 3);
	let reply = path_reply(&mut w.files, ticket).unwrap();
	assert_eq!(reply[0]["col"], 3);
	#[cfg(unix)]
	{
		let alias = root.join("alias");
		std::os::unix::fs::symlink(&root, &alias).unwrap();
		let ticket = path_query(&mut w.files, &alias.join("untitled.rs"), "definition", 3);
		assert_eq!(path_reply(&mut w.files, ticket).unwrap()[0]["path"], serde_json::json!(path));
	}
	assert!(!path.exists());
}

#[test]
fn lsp_is_off_by_default_and_workspace_edits_apply_to_open_and_closed_files() {
	let dir = tempfile::tempdir().unwrap();
	let open_path = dir.path().join("open.rs");
	let closed_path = dir.path().join("closed.rs");
	std::fs::write(&open_path, "fn old_name() {}\n").unwrap();
	std::fs::write(&closed_path, "fn call() { old_name(); }\n").unwrap();

	let hub = hub();
	let mut w = Window::open(&hub, &open_path);
	assert_eq!(w.text(), "fn old_name() {}\n");

	// With default config (LSP off), zero servers spawn and requests fail
	// cleanly.
	let req_ticket = w
		.files
		.lsp_request(w.doc, "hover", r#"{"byte":3}"#.to_owned())
		.expect("open doc produces a ticket");
	let mut heard = Vec::new();
	wait(
		&mut w.files,
		&mut heard,
		|e| matches!(e, FileEvent::LspResponse { ticket, .. } if *ticket == req_ticket),
	);
	assert!(heard.iter().any(|e| matches!(
		e,
		FileEvent::LspResponse { ticket, ok: false, .. } if *ticket == req_ticket
	)));
	assert!(
		!heard
			.iter()
			.any(|e| matches!(e, FileEvent::LspStatus { .. }))
	);

	// Multi-file WorkspaceEdit updates the open buffer through OT and the closed
	// file on disk.
	let open_uri = stencil_lsp::uri::path_to_uri(&dunce::canonicalize(&open_path).unwrap());
	let closed_uri = stencil_lsp::uri::path_to_uri(&dunce::canonicalize(&closed_path).unwrap());
	let edit_json = serde_json::json!({
		"changes": {
			open_uri: [{
				"range": {
					"start": { "line": 0, "character": 3 },
					"end": { "line": 0, "character": 11 }
				},
				"newText": "new_name"
			}],
			closed_uri: [{
				"range": {
					"start": { "line": 0, "character": 12 },
					"end": { "line": 0, "character": 20 }
				},
				"newText": "new_name"
			}]
		}
	})
	.to_string();

	let apply_ticket = w
		.files
		.lsp_host_request(LOCAL, "applyWorkspaceEdit", edit_json);
	w.until(|w| {
		w.text() == "fn new_name() {}\n"
			&& w.heard(
				|e| matches!(e, FileEvent::LspResponse { ticket, ok: true, .. } if *ticket == apply_ticket),
			)
	});
	assert_eq!(w.text(), "fn new_name() {}\n");
	assert_eq!(std::fs::read_to_string(&closed_path).unwrap(), "fn call() { new_name(); }\n");
}

#[test]
fn project_replace_updates_open_buffer_via_ot_and_writes_unopened_atomically() {
	let dir = tempfile::tempdir().unwrap();
	let open_path = dir.path().join("open.rs");
	let closed_path = dir.path().join("closed.rs");
	std::fs::write(&open_path, "fn get_alpha() {}\nfn get_beta() {}\n").unwrap();
	std::fs::write(&closed_path, "fn get_gamma() {}\n").unwrap();

	let hub = hub();
	let mut files = Files::new();
	files.in_process(LOCAL, &hub);

	// Open `open.rs` in the hub so it lives as an active OT buffer.
	let doc = files.open(&FileRef::local(open_path.clone()), false);
	let mut rope = Rope::new();
	let mut events = Vec::new();
	wait(&mut files, &mut events, |e| matches!(e, FileEvent::Loaded { doc: d } if *d == doc));
	for e in events.drain(..) {
		if let FileEvent::Chunk { doc: d, text, .. } = e
			&& d == doc
		{
			rope.append(text);
		}
	}
	assert_eq!(rope, "fn get_alpha() {}\nfn get_beta() {}\n");

	// Run regex project-wide replace with capture group `$1`.
	let opts = stencil_files::search::SearchOptions {
		regex: true,
		..stencil_files::search::SearchOptions::default()
	};
	let ticket = files.replace(LOCAL, dir.path(), r"get_(\w+)", "fetch_$1", opts, Vec::new());
	wait(
		&mut files,
		&mut events,
		|e| matches!(e, FileEvent::Replaced { ticket: t, .. } if *t == ticket),
	);

	let mut saw_replaced = false;
	let mut saw_ot_edit = false;
	for e in &events {
		match e {
			FileEvent::Edited { doc: d, changes, origin: Origin::Replace, ack: false }
				if *d == doc =>
			{
				changes.apply(&mut rope);
				saw_ot_edit = true;
			},
			FileEvent::Replaced {
				ticket: t,
				files_changed,
				replacements,
				open_buffers_updated,
				errors,
			} if *t == ticket => {
				assert!(errors.is_empty(), "{errors:?}");
				assert_eq!(*files_changed, 2);
				assert_eq!(*replacements, 3);
				assert_eq!(*open_buffers_updated, 1);
				saw_replaced = true;
			},
			_ => {},
		}
	}
	assert!(saw_ot_edit, "open buffer must receive OT edit");
	assert!(saw_replaced, "replace reply must arrive");
	assert_eq!(rope, "fn fetch_alpha() {}\nfn fetch_beta() {}\n");
	// Open buffer stays dirty until saved (not clobbered silently on disk).
	assert!(files.dirty(doc));
	// Unopened file was updated atomically on disk.
	assert_eq!(std::fs::read_to_string(&closed_path).unwrap(), "fn fetch_gamma() {}\n");
}
