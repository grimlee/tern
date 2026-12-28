//! Moving an item to another Btrfs subvolume of the same mount, where the
//! kernel refuses a rename: copy it, then remove the original.
//!
//! The copy keeps contents (reflinked by the kernel where it can), owner,
//! permissions, times and extended attributes. What it could not keep, or
//! could not remove afterwards, is refused before anything is copied, and a
//! later failure puts the original back together.

use std::{
	ffi::{CStr, CString},
	fs, io,
	os::unix::fs::{MetadataExt, PermissionsExt, lchown},
	path::Path,
};

use super::{c_path, mount_id, mount_of, rename_new, statx};
use crate::{
	fs::{open_no_follow, private_dirs, private_files},
	trash::occupied,
};

/// Why a move failed, which says where the item is now.
#[derive(Debug)]
pub enum MoveError {
	/// The original is whole and nothing was left at the destination.
	Unmoved(io::Error),
	/// The destination holds a complete copy, and part of the original is
	/// gone.
	Copied(io::Error),
}

impl MoveError {
	/// The error to report.
	pub fn into_error(self) -> io::Error {
		match self {
			Self::Unmoved(error) | Self::Copied(error) => error,
		}
	}
}

/// An error before anything moved.
impl From<io::Error> for MoveError {
	fn from(error: io::Error) -> Self {
		Self::Unmoved(error)
	}
}

/// Moves `from` to `to` without replacing anything: a rename, or
/// [`relocate`] when the file system refuses it with `EXDEV`.
pub fn move_new(from: &Path, to: &Path) -> Result<(), MoveError> {
	match rename_new(from, to) {
		Err(error) if error.kind() == io::ErrorKind::CrossesDevices => relocate(from, to),
		other => other.map_err(MoveError::Unmoved),
	}
}

/// Moves `from` to the new path `to` by copying it and then removing it.
///
/// Refused with `EXDEV` for a mount point, and where the kernel reports no
/// mount IDs, as a mount inside `from` could not be told apart. Nothing moves
/// when [`check_movable`] refuses any part of it.
pub fn relocate(from: &Path, to: &Path) -> Result<(), MoveError> {
	let refused = |errno| MoveError::Unmoved(io::Error::from_raw_os_error(errno));
	let parent = from.parent().ok_or_else(|| refused(libc::EXDEV))?;
	let folder = statx(parent, true)?;
	let mount = mount_id(from, false)
		.filter(|&mount| mount_of(&folder) == Some(mount))
		.ok_or_else(|| refused(libc::EXDEV))?;
	access(parent, libc::W_OK | libc::X_OK)?;
	if is_fixed(&folder) {
		return Err(refused(libc::EPERM));
	}
	let device = fs::metadata(parent)?.dev();
	check_movable(from, &fs::symlink_metadata(from)?, mount, device)?;
	let mut made = false;
	if let Err(error) = copy(from, to, &mut made) {
		if made {
			discard(to);
		} else if error.kind() == io::ErrorKind::AlreadyExists {
			return Err(occupied(to).into());
		}
		return Err(error.into());
	}
	remove_original(from, to, mount)
}

/// Removes `from`, on `mount`, of which `to` is a complete copy. When part
/// of it cannot be removed, puts the rest back and removes the copy.
pub fn remove_original(from: &Path, to: &Path, mount: u64) -> Result<(), MoveError> {
	let Err(error) = remove_copied(from, to, mount) else {
		return Ok(());
	};
	if let Err(cause) = put_back(to, from) {
		tracing::warn!(
			path = %from.display(),
			error = %cause,
			"cannot put the original back together",
		);
		return Err(MoveError::Copied(io::Error::other(stencil_i18n::tr!(
			"trash.partly_removed",
			from = from.display().to_string(),
			to = to.display().to_string(),
			error = error.to_string(),
		))));
	}
	discard(to);
	Err(error.into())
}

/// The error for `path` being on another mount than its folder.
fn other_mount(path: &Path) -> io::Error {
	io::Error::new(
		io::ErrorKind::CrossesDevices,
		stencil_i18n::tr!("trash.mount_inside", path = path.display().to_string()),
	)
}

/// Fails unless this process may use `path` as `mode` says.
fn access(path: &Path, mode: libc::c_int) -> io::Result<()> {
	let path = c_path(path)?;
	// SAFETY: a NUL-terminated path that outlives the call.
	if unsafe { libc::access(path.as_ptr(), mode) } == 0 {
		Ok(())
	} else {
		Err(io::Error::last_os_error())
	}
}

/// Whether `chattr` made an item immutable or append-only, which keeps it,
/// or what a folder holds, from being removed.
fn is_fixed(stat: &libc::statx) -> bool {
	let fixed = libc::STATX_ATTR_IMMUTABLE | libc::STATX_ATTR_APPEND;
	stat.stx_attributes & u64::from(fixed.cast_unsigned()) != 0
}

/// Fails unless `from`, described by `meta`, and all it holds can be copied
/// exactly and then removed. Its folder is on `mount` and `device`.
fn check_movable(from: &Path, meta: &fs::Metadata, mount: u64, device: u64) -> io::Result<()> {
	let refused = |errno| Err(io::Error::from_raw_os_error(errno));
	let stat = statx(from, false)?;
	if mount_of(&stat) != Some(mount) {
		return Err(other_mount(from));
	}
	// Only root may give a copy another owner.
	let uid = crate::user::uid();
	if is_fixed(&stat) || (uid != 0 && meta.uid() != uid) {
		return refused(libc::EPERM);
	}
	let kind = meta.file_type();
	if kind.is_dir() {
		// A subvolume inside would become a plain folder.
		if meta.dev() != device {
			return refused(libc::EXDEV);
		}
		// Not for writing: the removal opens up a folder of this user.
		access(from, libc::R_OK | libc::X_OK)?;
		for entry in fs::read_dir(from)? {
			let entry = entry?;
			check_movable(&entry.path(), &entry.metadata()?, mount, device)?;
		}
		Ok(())
	} else if meta.nlink() > 1 {
		// The copy would no longer share its contents with the other names.
		refused(libc::EMLINK)
	} else if kind.is_file() {
		access(from, libc::R_OK)
	} else if kind.is_symlink() {
		Ok(())
	} else {
		refused(libc::EOPNOTSUPP)
	}
}

/// Copies `from` to the new path `to`. Sets `made` once `to` is ours.
pub fn copy(from: &Path, to: &Path, made: &mut bool) -> io::Result<()> {
	let meta = fs::symlink_metadata(from)?;
	let kind = meta.file_type();
	if kind.is_symlink() {
		std::os::unix::fs::symlink(fs::read_link(from)?, to)?;
		*made = true;
	} else if kind.is_dir() {
		private_dirs().create(to)?;
		*made = true;
		for entry in fs::read_dir(from)? {
			let name = entry?.file_name();
			copy(&from.join(&name), &to.join(&name), &mut false)?;
		}
	} else if kind.is_file() {
		let mut source = open_no_follow(from, fs::OpenOptions::new().read(true))?;
		let mut target = private_files().write(true).create_new(true).open(to)?;
		*made = true;
		io::copy(&mut source, &mut target)?;
	} else {
		return Err(io::Error::from_raw_os_error(libc::EOPNOTSUPP));
	}
	// After a folder's entries, which change its times and need it writable.
	keep_metadata(from, to, &meta)
}

/// Gives `to` the owner, group, extended attributes, permissions and times of
/// `from`, described by `meta`.
fn keep_metadata(from: &Path, to: &Path, meta: &fs::Metadata) -> io::Result<()> {
	lchown(to, Some(meta.uid()), Some(meta.gid()))?;
	copy_xattrs(&c_path(from)?, &c_path(to)?)?;
	// After the owner, whose change clears the set-ID bits.
	if !meta.is_symlink() {
		fs::set_permissions(to, fs::Permissions::from_mode(meta.mode() & 0o7777))?;
	}
	keep_times(to, meta)
}

/// Gives `to` the times of `meta`.
fn keep_times(to: &Path, meta: &fs::Metadata) -> io::Result<()> {
	let times = fs::FileTimes::new()
		.set_accessed(meta.accessed()?)
		.set_modified(meta.modified()?);
	fs::set_times_nofollow(to, times)
}

/// Copies the extended attributes (a POSIX ACL is one) of `from` to `to`,
/// following neither.
fn copy_xattrs(from: &CStr, to: &CStr) -> io::Result<()> {
	let names = match read_xattr(|buffer, len| {
		// SAFETY: a NUL-terminated path; `buffer` has room for `len` bytes.
		unsafe { libc::llistxattr(from.as_ptr(), buffer.cast(), len) }
	}) {
		Err(error) if error.raw_os_error() == Some(libc::ENOTSUP) => return Ok(()),
		names => names?,
	};
	for name in names.split(|&b| b == 0).filter(|name| !name.is_empty()) {
		let name = CString::new(name)?;
		let value = read_xattr(|buffer, len| {
			// SAFETY: NUL-terminated strings; `buffer` has room for `len` bytes.
			unsafe { libc::lgetxattr(from.as_ptr(), name.as_ptr(), buffer.cast(), len) }
		})?;
		// SAFETY: NUL-terminated strings and `value.len()` readable bytes.
		let done = unsafe {
			libc::lsetxattr(to.as_ptr(), name.as_ptr(), value.as_ptr().cast(), value.len(), 0)
		};
		if done != 0 {
			let error = io::Error::last_os_error();
			// The label is the system's to assign.
			if !(name.as_c_str() == c"security.selinux"
				&& error.kind() == io::ErrorKind::PermissionDenied)
			{
				return Err(error);
			}
			tracing::warn!(name = ?name, error = %error, "cannot keep the security label");
		}
	}
	Ok(())
}

/// The bytes an extended attribute call returns: asked for their count with
/// an empty buffer, then read.
fn read_xattr(call: impl Fn(*mut u8, usize) -> libc::ssize_t) -> io::Result<Vec<u8>> {
	let size = |done| usize::try_from(done).map_err(|_| io::Error::last_os_error());
	let mut bytes = vec![0; size(call(std::ptr::null_mut(), 0))?];
	if !bytes.is_empty() {
		let read = size(call(bytes.as_mut_ptr(), bytes.len()))?;
		bytes.truncate(read);
	}
	Ok(bytes)
}

/// Removes `from`, on `mount`, as far as `copy` holds it: an entry added or
/// changed since it was copied stays, and fails the removal.
fn remove_copied(from: &Path, copy: &Path, mount: u64) -> io::Result<()> {
	if mount_id(from, false) != Some(mount) {
		return Err(other_mount(from));
	}
	let meta = fs::symlink_metadata(from)?;
	if !meta.is_dir() {
		let copied = fs::symlink_metadata(copy)?;
		if (meta.len(), meta.mtime(), meta.mtime_nsec())
			!= (copied.len(), copied.mtime(), copied.mtime_nsec())
		{
			return Err(io::Error::other(stencil_i18n::tr!(
				"trash.changed",
				path = from.display().to_string(),
			)));
		}
		return fs::remove_file(from);
	}
	// A read-only folder is opened up to be emptied.
	let unlocked = meta.mode() & 0o700 != 0o700
		&& fs::set_permissions(from, fs::Permissions::from_mode(meta.mode() | 0o700)).is_ok();
	let emptied = fs::read_dir(from).and_then(|entries| {
		for entry in entries {
			let name = entry?.file_name();
			let copied = copy.join(&name);
			if fs::symlink_metadata(&copied).is_ok() {
				remove_copied(&from.join(&name), &copied, mount)?;
			}
		}
		fs::remove_dir(from)
	});
	if emptied.is_err()
		&& unlocked
		&& let Err(error) = fs::set_permissions(from, meta.permissions())
	{
		tracing::warn!(path = %from.display(), error = %error, "cannot restore permissions");
	}
	emptied
}

/// Copies back into `from` what [`remove_copied`] took from it, out of its
/// complete copy.
fn put_back(copied: &Path, from: &Path) -> io::Result<()> {
	let (whole, left) = (fs::symlink_metadata(copied)?, fs::symlink_metadata(from)?);
	if !whole.is_dir() || !left.is_dir() {
		return Ok(());
	}
	let mut opened = false;
	for entry in fs::read_dir(copied)? {
		let name = entry?.file_name();
		let (source, target) = (copied.join(&name), from.join(&name));
		match fs::symlink_metadata(&target) {
			Ok(_) => put_back(&source, &target)?,
			Err(error) if error.kind() == io::ErrorKind::NotFound => {
				if !opened {
					fs::set_permissions(from, fs::Permissions::from_mode(left.mode() | 0o700))?;
					opened = true;
				}
				copy(&source, &target, &mut false)?;
			},
			Err(error) => return Err(error),
		}
	}
	if opened {
		fs::set_permissions(from, left.permissions())?;
		keep_times(from, &whole)?;
	}
	Ok(())
}

/// Removes a copy this process made.
fn discard(copy: &Path) {
	let done = mount_id(copy, false)
		.ok_or_else(|| io::Error::from(io::ErrorKind::Unsupported))
		.and_then(|mount| remove_copied(copy, copy, mount));
	if let Err(error) = done {
		tracing::warn!(path = %copy.display(), error = %error, "cannot remove the partial copy");
	}
}
