//! Moving files to the user's trash and putting them back: `NSFileManager`
//! on Apple platforms, the freedesktop.org trash specification on Linux and
//! the Recycle Bin (`IFileOperation`) on Windows.
//!
//! Android has no trash, so every trash fails there. Every call returns where
//! the item went, so a trash can be undone with [`untrash`].

use std::path::PathBuf;
#[cfg(native)]
use std::{fs, io, path::Path};

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
use android as imp;
#[cfg(target_vendor = "apple")]
mod apple;
#[cfg(target_vendor = "apple")]
use apple as imp;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as imp;
#[cfg(windows)]
mod win;
#[cfg(windows)]
use win as imp;
#[cfg(windows)]
pub use win::trash_owned;
#[cfg(all(test, native, not(target_os = "ios")))]
mod tests;

/// Where a trashed item went.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Trashed {
	/// The item's absolute path before it was trashed.
	pub from: PathBuf,
	/// Where it is now, inside the trash.
	pub to:   PathBuf,
}

/// Moves each path to the user's Trash; one result per path, in order.
///
/// macOS `NSFileManager trashItemAtURL:resultingItemURL:`, Linux XDG trash
/// spec (`$XDG_DATA_HOME/Trash` or `$topdir/.Trash-$uid` with
/// `.trashinfo`), Windows `IFileOperation` with a progress sink for the
/// recycled item's location. On Linux an item in another Btrfs subvolume of
/// the home mount is copied to the home trash; what cannot be copied exactly
/// goes to the subvolume's own trash. Relative paths are resolved against
/// the current directory.
#[cfg(native)]
#[must_use]
pub fn trash(paths: &[PathBuf]) -> Vec<io::Result<Trashed>> {
	imp::trash(paths)
}

/// Runs `trash` (one platform's move of `paths`) inside a `trash` span and
/// logs each outcome.
#[cfg(native)]
fn traced(
	paths: &[PathBuf],
	trash: impl FnOnce() -> Vec<io::Result<Trashed>>,
) -> Vec<io::Result<Trashed>> {
	let _span = tracing::debug_span!("trash", count = paths.len()).entered();
	let results = trash();
	for (path, result) in paths.iter().zip(&results) {
		match result {
			Ok(_) => tracing::debug!(path = %path.display(), "trashed"),
			Err(error) => {
				tracing::warn!(path = %path.display(), error = %error, "cannot trash");
			},
		}
	}
	results
}

/// Whether this machine has a trash for `path` (false e.g. on Linux with no
/// writable trash directory on that volume, or a Windows network drive).
#[cfg(native)]
#[must_use]
pub fn has_trash(path: &Path) -> bool {
	std::path::absolute(path).is_ok_and(|path| imp::has_trash(&path))
}

/// Renames `from` to `to` without replacing anything at `to`.
///
/// `renamex_np` with `RENAME_EXCL` on Apple platforms, the `renameat2` system
/// call with `RENAME_NOREPLACE` on Linux (called directly: musl and glibc
/// before 2.28 have no wrapper; checked first on file systems without the
/// flag), and `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING` on Windows.
///
/// # Errors
/// [`io::ErrorKind::AlreadyExists`] when `to` exists,
/// [`io::ErrorKind::CrossesDevices`] across volumes, or the rename's error.
#[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android", windows))]
pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
	imp::rename_new(from, to)
}

/// Puts a trashed item back where it was.
///
/// Also drops the trash's record of it. On Linux an item that a rename
/// cannot take back to another Btrfs subvolume is copied, then removed from
/// the trash. Fails with [`io::ErrorKind::AlreadyExists`] when something now
/// occupies the original path, and with the move's error when the item left
/// the trash or its folder is gone.
#[cfg(native)]
pub fn untrash(trashed: &Trashed) -> io::Result<()> {
	let _span = tracing::debug_span!("untrash").entered();
	if fs::symlink_metadata(&trashed.from).is_ok() {
		return Err(occupied(&trashed.from));
	}
	#[cfg(target_os = "linux")]
	let moved = linux::relocate::move_new(&trashed.to, &trashed.from)
		.map_err(linux::relocate::MoveError::into_error);
	#[cfg(not(target_os = "linux"))]
	let moved = imp::rename_new(&trashed.to, &trashed.from);
	if let Err(error) = moved {
		tracing::warn!(path = %trashed.from.display(), error = %error, "cannot put back");
		return Err(error);
	}
	imp::forget(&trashed.to);
	tracing::debug!(path = %trashed.from.display(), "put back");
	Ok(())
}

/// The error for a put-back onto an existing path.
#[cfg(native)]
fn occupied(path: &Path) -> io::Error {
	io::Error::new(
		io::ErrorKind::AlreadyExists,
		stencil_i18n::tr!("trash.occupied", path = path.display().to_string()),
	)
}

/// `path` made absolute and checked to exist (without following a final
/// symbolic link, which is trashed itself).
#[cfg(any(target_vendor = "apple", target_os = "linux", windows))]
fn existing(path: &Path) -> io::Result<PathBuf> {
	let path = std::path::absolute(path)?;
	fs::symlink_metadata(&path)
		.map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", path.display())))?;
	Ok(path)
}
