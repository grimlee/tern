use std::{
	fs, io,
	path::{Path, PathBuf},
	process,
	sync::atomic::{AtomicU32, Ordering},
};

use super::{has_trash, trash, untrash};

/// A fresh directory under the temp dir (on the home volume), removed on
/// drop.
struct Scratch(PathBuf);

impl Scratch {
	fn new() -> Self {
		static NEXT: AtomicU32 = AtomicU32::new(0);
		let dir = std::env::temp_dir().join(format!(
			"stencil-trash-{}-{}",
			process::id(),
			NEXT.fetch_add(1, Ordering::Relaxed)
		));
		fs::create_dir_all(&dir).unwrap();
		Self(fs::canonicalize(&dir).unwrap())
	}
}

impl Drop for Scratch {
	fn drop(&mut self) {
		let _ = fs::remove_dir_all(&self.0);
	}
}

/// Trashes `path`, checks it moved, puts it back and checks it returned.
fn round_trip(path: &Path) {
	let trashed = trash(&[path.to_path_buf()]).pop().unwrap().unwrap();
	assert_eq!(trashed.from, path);
	assert!(fs::symlink_metadata(path).is_err(), "still at its path");
	assert!(
		fs::symlink_metadata(&trashed.to).is_ok(),
		"not in the trash at {}",
		trashed.to.display()
	);
	untrash(&trashed).unwrap();
	assert!(fs::symlink_metadata(&trashed.to).is_err(), "left behind in the trash");
}

#[test]
fn trash_round_trips_a_file_and_a_folder() {
	let scratch = Scratch::new();
	assert!(has_trash(&scratch.0));
	let file = scratch.0.join("note.txt");
	fs::write(&file, "kept").unwrap();
	round_trip(&file);
	assert_eq!(fs::read_to_string(&file).unwrap(), "kept");

	let folder = scratch.0.join("folder");
	fs::create_dir_all(folder.join("inner")).unwrap();
	fs::write(folder.join("inner/deep.txt"), "deep").unwrap();
	round_trip(&folder);
	assert_eq!(fs::read_to_string(folder.join("inner/deep.txt")).unwrap(), "deep");
}

#[test]
fn trash_reports_each_path_in_order() {
	let scratch = Scratch::new();
	let (first, missing, last) =
		(scratch.0.join("first same"), scratch.0.join("missing"), scratch.0.join("first same.d"));
	fs::write(&first, "1").unwrap();
	fs::write(&last, "3").unwrap();
	let results = trash(&[first.clone(), missing, last.clone()]);
	assert_eq!(results.len(), 3);
	assert_eq!(results[1].as_ref().unwrap_err().kind(), io::ErrorKind::NotFound);
	for (result, path) in [(&results[0], &first), (&results[2], &last)] {
		let trashed = result.as_ref().unwrap();
		assert_eq!(&trashed.from, path);
		untrash(trashed).unwrap();
		assert!(path.exists());
	}
}

#[test]
fn untrash_refuses_to_replace_a_new_item() {
	let scratch = Scratch::new();
	let file = scratch.0.join("taken.txt");
	fs::write(&file, "old").unwrap();
	let trashed = trash(std::slice::from_ref(&file)).pop().unwrap().unwrap();
	fs::write(&file, "new").unwrap();
	assert_eq!(untrash(&trashed).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
	assert_eq!(fs::read_to_string(&file).unwrap(), "new");
	assert!(trashed.to.exists(), "the trashed copy must stay in the trash");
	fs::remove_file(&file).unwrap();
	untrash(&trashed).unwrap();
	assert_eq!(fs::read_to_string(&file).unwrap(), "old");
}

/// The parts of the move across Btrfs subvolumes, on any file system.
#[cfg(target_os = "linux")]
mod relocated {
	use std::{
		ffi::CString,
		fs, io,
		os::unix::{
			ffi::OsStrExt,
			fs::{MetadataExt, PermissionsExt, symlink},
		},
		path::Path,
		time::{Duration, SystemTime},
	};

	use super::{
		super::linux::relocate::{MoveError, copy, relocate, remove_original},
		Scratch, trash, untrash,
	};

	fn c(path: &Path) -> CString {
		CString::new(path.as_os_str().as_bytes()).unwrap()
	}

	fn set_note(path: &Path) {
		let (path, value) = (c(path), b"kept");
		// SAFETY: NUL-terminated strings and `value.len()` readable bytes.
		let done = unsafe {
			libc::setxattr(path.as_ptr(), c"user.note".as_ptr(), value.as_ptr().cast(), value.len(), 0)
		};
		assert_eq!(done, 0, "{}", io::Error::last_os_error());
	}

	fn note(path: &Path) -> Vec<u8> {
		let path = c(path);
		let mut value = [0u8; 16];
		// SAFETY: NUL-terminated strings; `value` has room for its length.
		let read = unsafe {
			libc::getxattr(
				path.as_ptr(),
				c"user.note".as_ptr(),
				value.as_mut_ptr().cast(),
				value.len(),
			)
		};
		value[..usize::try_from(read).unwrap()].to_vec()
	}

	#[test]
	fn a_copied_folder_keeps_contents_and_metadata() {
		let scratch = Scratch::new();
		let (from, to) = (scratch.0.join("from"), scratch.0.join("to"));
		let old = SystemTime::UNIX_EPOCH + Duration::new(981_173_106, 123_456_789);
		fs::create_dir_all(from.join("locked")).unwrap();
		fs::write(from.join("locked/run"), "#!/bin/sh").unwrap();
		fs::set_permissions(from.join("locked/run"), fs::Permissions::from_mode(0o6751)).unwrap();
		set_note(&from.join("locked/run"));
		set_note(&from.join("locked"));
		symlink("/nowhere", from.join("dangling")).unwrap();
		for path in ["locked/run", "locked"] {
			fs::File::open(from.join(path))
				.unwrap()
				.set_modified(old)
				.unwrap();
		}
		fs::set_permissions(from.join("locked"), fs::Permissions::from_mode(0o500)).unwrap();

		relocate(&from, &to).map_err(MoveError::into_error).unwrap();

		assert!(fs::symlink_metadata(&from).is_err(), "the original is left");
		let run = to.join("locked/run");
		assert_eq!(fs::read_to_string(&run).unwrap(), "#!/bin/sh");
		for (path, mode) in [(&run, 0o6751), (&to.join("locked"), 0o500)] {
			let meta = fs::metadata(path).unwrap();
			assert_eq!(meta.mode() & 0o7777, mode);
			assert_eq!(meta.modified().unwrap(), old);
			assert_eq!(note(path), b"kept");
		}
		assert_eq!(fs::read_link(to.join("dangling")).unwrap(), Path::new("/nowhere"));
		fs::set_permissions(to.join("locked"), fs::Permissions::from_mode(0o700)).unwrap();
	}

	#[test]
	fn a_failed_copy_leaves_only_the_original() {
		let scratch = Scratch::new();
		let from = scratch.0.join("from");
		// Read-only, so removing the partial copy has to open it up.
		fs::create_dir_all(from.join("locked")).unwrap();
		fs::write(from.join("locked/short"), "a").unwrap();
		fs::set_permissions(from.join("locked"), fs::Permissions::from_mode(0o500)).unwrap();
		let long = "n".repeat(250);
		fs::write(from.join(&long), "b").unwrap();
		// Deep enough that the long name no longer fits in a path.
		let mut deep = scratch.0.clone();
		while deep.as_os_str().len() < 3700 {
			deep.push("d".repeat(200));
		}
		deep.push("d".repeat(3900 - deep.as_os_str().len()));
		fs::create_dir_all(&deep).unwrap();
		let to = deep.join("to");

		let failed = relocate(&from, &to).unwrap_err();

		assert!(matches!(failed, MoveError::Unmoved(_)), "{failed:?}");
		assert_eq!(failed.into_error().raw_os_error(), Some(libc::ENAMETOOLONG));
		assert!(fs::symlink_metadata(&to).is_err(), "a partial copy is left");
		assert_eq!(fs::read_to_string(from.join("locked/short")).unwrap(), "a");
		assert_eq!(fs::read_to_string(from.join(&long)).unwrap(), "b");
		fs::set_permissions(from.join("locked"), fs::Permissions::from_mode(0o700)).unwrap();
	}

	#[test]
	fn a_folder_that_cannot_be_removed_stays_whole() {
		let scratch = Scratch::new();
		let (locked, to) = (scratch.0.join("locked"), scratch.0.join("to"));
		let from = locked.join("from");
		fs::create_dir_all(&from).unwrap();
		fs::write(from.join("a"), "a").unwrap();
		fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).unwrap();

		let moved = relocate(&from, &to);

		fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
		if crate::user::uid() == 0 {
			// Root removes it all the same.
			moved.map_err(MoveError::into_error).unwrap();
			return;
		}
		let failed = moved.unwrap_err();
		assert!(matches!(failed, MoveError::Unmoved(_)), "{failed:?}");
		assert_eq!(failed.into_error().kind(), io::ErrorKind::PermissionDenied);
		assert_eq!(fs::read_to_string(from.join("a")).unwrap(), "a");
		assert!(fs::symlink_metadata(&to).is_err(), "a copy is left");
	}

	#[test]
	fn a_copy_never_replaces_the_destination() {
		let scratch = Scratch::new();
		let (from, to) = (scratch.0.join("from"), scratch.0.join("to"));
		fs::write(&from, "mine").unwrap();
		fs::write(&to, "theirs").unwrap();
		let failed = relocate(&from, &to).unwrap_err().into_error();
		assert_eq!(failed.kind(), io::ErrorKind::AlreadyExists);
		assert_eq!(fs::read_to_string(&from).unwrap(), "mine");
		assert_eq!(fs::read_to_string(&to).unwrap(), "theirs");
	}

	/// Each of these is trashed by a rename instead, which takes it whole.
	#[test]
	fn what_a_copy_cannot_keep_is_refused_whole() {
		let scratch = Scratch::new();
		let (from, to) = (scratch.0.join("from"), scratch.0.join("to"));
		let entry = from.join("inner/entry");
		fs::create_dir_all(from.join("inner")).unwrap();
		fs::write(from.join("first"), "first").unwrap();
		let refused = |what: &str, errno| {
			let failed = relocate(&from, &to).unwrap_err();
			assert!(matches!(failed, MoveError::Unmoved(_)), "{what}: {failed:?}");
			assert_eq!(failed.into_error().raw_os_error(), Some(errno), "{what}");
			assert!(fs::symlink_metadata(&to).is_err(), "{what}: a copy is left");
			assert_eq!(fs::read_to_string(from.join("first")).unwrap(), "first");
			assert!(fs::symlink_metadata(&entry).is_ok(), "{what}: the original lost it");
		};

		fs::write(&entry, "shared").unwrap();
		fs::hard_link(&entry, scratch.0.join("other name")).unwrap();
		refused("a hard link", libc::EMLINK);
		fs::remove_file(&entry).unwrap();

		// SAFETY: a NUL-terminated path.
		assert_eq!(unsafe { libc::mkfifo(c(&entry).as_ptr(), 0o640) }, 0);
		refused("a FIFO", libc::EOPNOTSUPP);
		fs::remove_file(&entry).unwrap();

		// Root reads it all the same.
		if crate::user::uid() != 0 {
			fs::write(&entry, "secret").unwrap();
			fs::set_permissions(&entry, fs::Permissions::from_mode(0o000)).unwrap();
			refused("an unreadable file", libc::EACCES);
		}
	}

	#[test]
	fn a_failed_removal_puts_the_original_back() {
		let scratch = Scratch::new();
		let (from, to) = (scratch.0.join("from"), scratch.0.join("to"));
		let old = SystemTime::UNIX_EPOCH + Duration::new(981_173_106, 123_456_789);
		fs::create_dir_all(from.join("locked")).unwrap();
		fs::write(from.join("held"), "held").unwrap();
		fs::write(from.join("locked/deep"), "deep").unwrap();
		fs::write(from.join("edited"), "before").unwrap();
		fs::File::open(from.join("locked"))
			.unwrap()
			.set_modified(old)
			.unwrap();
		fs::set_permissions(from.join("locked"), fs::Permissions::from_mode(0o500)).unwrap();
		copy(&from, &to, &mut false).unwrap();
		// Written since: neither may be lost, and both keep the folder.
		fs::write(from.join("added"), "new").unwrap();
		fs::write(from.join("edited"), "after, and longer").unwrap();

		let mount = super::super::linux::mount_id(&from, false).unwrap();
		let failed = remove_original(&from, &to, mount).unwrap_err();

		assert!(matches!(failed, MoveError::Unmoved(_)), "{failed:?}");
		assert!(fs::symlink_metadata(&to).is_err(), "the copy is left");
		for (name, text) in [
			("held", "held"),
			("locked/deep", "deep"),
			("added", "new"),
			("edited", "after, and longer"),
		] {
			assert_eq!(fs::read_to_string(from.join(name)).unwrap(), text);
		}
		let locked = fs::metadata(from.join("locked")).unwrap();
		assert_eq!(locked.mode() & 0o7777, 0o500);
		assert_eq!(locked.modified().unwrap(), old);
		fs::set_permissions(from.join("locked"), fs::Permissions::from_mode(0o700)).unwrap();
	}

	/// The regression test for Btrfs: `TMPDIR` and `XDG_DATA_HOME` must be
	/// on one Btrfs mount.
	#[test]
	#[ignore = "needs TMPDIR and XDG_DATA_HOME on one Btrfs mount"]
	fn a_subvolume_uses_the_home_trash() {
		let scratch = Scratch::new();
		let volume = scratch.0.join("vol");
		let made = std::process::Command::new("btrfs")
			.args(["subvolume", "create"])
			.arg(&volume)
			.status()
			.unwrap();
		assert!(made.success());
		let file = volume.join("doomed.txt");
		let folder = volume.join("doomed");
		fs::write(&file, "text").unwrap();
		fs::create_dir(&folder).unwrap();
		fs::write(folder.join("deep"), "deep").unwrap();
		let home = crate::user::Env::current()
			.data_home()
			.unwrap()
			.join("Trash");

		for result in trash(&[file.clone(), folder.clone()]) {
			let trashed = result.unwrap();
			assert!(trashed.to.starts_with(&home), "trashed to {}", trashed.to.display());
			assert!(fs::symlink_metadata(&trashed.from).is_err());
			untrash(&trashed).unwrap();
			assert!(fs::symlink_metadata(&trashed.to).is_err());
		}
		assert_eq!(fs::read_to_string(&file).unwrap(), "text");
		assert_eq!(fs::read_to_string(folder.join("deep")).unwrap(), "deep");
		assert_eq!(fs::read_dir(&volume).unwrap().count(), 2, "a volume trash was made");

		// A read-only snapshot inside cannot be copied exactly nor emptied, so
		// the folder is renamed into the volume's own trash.
		// A name no other test trashes into the shared home trash.
		let held = volume.join("holds-snapshot");
		fs::rename(&folder, &held).unwrap();
		let snapshot = held.join("snapshot");
		let btrfs = |args: &[&str]| {
			let done = std::process::Command::new("btrfs")
				.args(args)
				.status()
				.unwrap();
			assert!(done.success());
		};
		let (source, target) = (volume.to_str().unwrap(), snapshot.to_str().unwrap());
		btrfs(&["subvolume", "snapshot", "-r", source, target]);
		let trashed = trash(std::slice::from_ref(&held)).pop().unwrap().unwrap();
		assert!(trashed.to.starts_with(&volume), "trashed to {}", trashed.to.display());
		assert!(fs::symlink_metadata(&held).is_err());
		untrash(&trashed).unwrap();
		btrfs(&["property", "set", "-f", target, "ro", "false"]);
		assert_eq!(fs::read_to_string(held.join("deep")).unwrap(), "deep");
		assert_eq!(fs::read_to_string(snapshot.join("doomed.txt")).unwrap(), "text");
		assert!(fs::symlink_metadata(home.join("files/holds-snapshot")).is_err());
		assert!(fs::symlink_metadata(home.join("info/holds-snapshot.trashinfo")).is_err());
		fs::remove_dir_all(&volume).unwrap();
	}
}
