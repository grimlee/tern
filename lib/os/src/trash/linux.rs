//! The freedesktop.org trash specification: the home trash
//! (`$XDG_DATA_HOME/Trash`) for items on its mount, else the volume's
//! `$topdir/.Trash/$uid` (an administrator-made, sticky `.Trash`) or
//! `$topdir/.Trash-$uid`. Each item gets a unique name under `files/` and a
//! `info/<name>.trashinfo` record with its original path and deletion date,
//! created first (exclusively) so concurrent trashers never share a name.
//!
//! A volume is a mount ([`Volume`]): Btrfs subvolumes of one mount share a
//! trash, and [`relocate`] copies where a rename cannot cross them. An item
//! it cannot copy exactly goes to its subvolume's own trash, by a rename.

use std::{
	ffi::{CString, OsStr, OsString},
	fmt::Write as _,
	fs,
	io::{self, Write as _},
	mem,
	os::unix::{ffi::OsStrExt, fs::MetadataExt},
	path::{Path, PathBuf},
};

use self::relocate::{MoveError, move_new};
use super::{Trashed, existing, occupied};
use crate::fs::{private_dirs, private_files};

pub mod relocate;

/// A trash directory and the volume top its records are relative to (none
/// for the home trash, whose records hold absolute paths).
struct Place {
	/// The directory holding `files/` and `info/`.
	dir: PathBuf,
	/// The volume's top directory for a per-volume trash.
	top: Option<PathBuf>,
}

/// What tells volumes apart.
#[derive(Clone, Copy, Debug)]
enum Volume {
	/// The mount, by the ID `statx` reports.
	Mount(u64),
	/// The device, of which each Btrfs subvolume has its own.
	Device(u64),
}

impl Volume {
	/// Whether what `path` links to is on this volume.
	fn holds(self, path: &Path) -> bool {
		match self {
			Self::Mount(mount) => mount_id(path, true) == Some(mount),
			Self::Device(device) => fs::metadata(path).is_ok_and(|meta| meta.dev() == device),
		}
	}
}

/// Moves each path into its volume's trash.
pub fn trash(paths: &[PathBuf]) -> Vec<io::Result<Trashed>> {
	super::traced(paths, || paths.iter().map(|path| trash_one(path)).collect())
}

/// Moves one item into its trash: its mount's, else its device's, so what
/// cannot be copied out of a Btrfs subvolume stays in it.
fn trash_one(path: &Path) -> io::Result<Trashed> {
	let from = existing(path)?;
	let name = from.file_name().ok_or_else(|| {
		io::Error::new(
			io::ErrorKind::InvalidInput,
			stencil_i18n::tr!("trash.cannot_trash", path = from.display().to_string()),
		)
	})?;
	let mut tried: Option<PathBuf> = None;
	let mut failed = None;
	for volume in volumes(&from, false)?.into_iter().flatten() {
		let error = match locate(&from, volume, true) {
			Ok(Some(place)) if tried.as_ref() == Some(&place.dir) => break,
			Ok(Some(place)) => match store(&from, name, &place, volume) {
				Ok(to) => return Ok(Trashed { from, to }),
				// Part of the original is gone: the copy and its record stay.
				Err(MoveError::Copied(error)) => return Err(error),
				Err(MoveError::Unmoved(error)) => {
					tried = Some(place.dir);
					error
				},
			},
			Ok(None) => continue,
			Err(error) => error,
		};
		tracing::debug!(path = %from.display(), ?volume, error = %error, "cannot use this trash");
		failed = Some(error);
	}
	Err(failed.unwrap_or_else(|| {
		io::Error::new(
			io::ErrorKind::Unsupported,
			stencil_i18n::tr!("trash.no_trash", path = from.display().to_string()),
		)
	}))
}

/// Moves `from`, called `name` and on `volume`, into the trash `place` and
/// returns where it is now. A failure leaves no record, unless the copy
/// stays too.
fn store(from: &Path, name: &OsStr, place: &Place, volume: Volume) -> Result<PathBuf, MoveError> {
	let (files, info) = (place.dir.join("files"), place.dir.join("info"));
	private_dirs().recursive(true).create(&files)?;
	private_dirs().recursive(true).create(&info)?;
	let recorded = match &place.top {
		Some(top) => {
			let real = fs::canonicalize(from.parent().unwrap_or(from))?.join(name);
			real
				.strip_prefix(top)
				.map_or_else(|_| real.clone(), Path::to_path_buf)
		},
		None => from.to_path_buf(),
	};
	let record = record(&recorded);
	let mut candidate = OsString::with_capacity(name.len() + 8);
	for n in 1..=u32::MAX {
		numbered(name, n, &mut candidate);
		let mut info_path = info.join(&candidate);
		info_path.as_mut_os_string().push(".trashinfo");
		let mut file = match private_files()
			.write(true)
			.create_new(true)
			.open(&info_path)
		{
			Ok(file) => file,
			Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
			Err(error) => return Err(error.into()),
		};
		if let Err(error) = file.write_all(record.as_bytes()) {
			drop(file);
			remove_record(&info_path);
			return Err(error.into());
		}
		drop(file);
		let to = files.join(&candidate);
		let moved = match volume {
			Volume::Mount(_) => move_new(from, &to),
			// Never a copy: only a rename takes any item whole.
			Volume::Device(_) => rename_new(from, &to).map_err(MoveError::Unmoved),
		};
		match moved {
			Err(MoveError::Unmoved(error)) => {
				remove_record(&info_path);
				if error.kind() != io::ErrorKind::AlreadyExists {
					return Err(error.into());
				}
			},
			done => return done.map(|()| to),
		}
	}
	Err(
		io::Error::other(stencil_i18n::tr!(
			"trash.name_exhausted",
			path = files.display().to_string(),
		))
		.into(),
	)
}

/// Whether `path` (absolute) has a usable trash: the home trash's mount or
/// device, or a per-volume trash that exists or can be made.
pub fn has_trash(path: &Path) -> bool {
	volumes(path, false)
		.ok()
		.or_else(|| path.ancestors().find_map(|dir| volumes(dir, true).ok()))
		.is_some_and(|volumes| {
			volumes
				.into_iter()
				.flatten()
				.any(|volume| matches!(locate(path, volume, false), Ok(Some(_))))
		})
}

/// Renames `from` to `to` without replacing an existing `to`
/// (`RENAME_NOREPLACE`; checked first on file systems without it).
pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
	let (source, target) = (c_path(from)?, c_path(to)?);
	// SAFETY: both are NUL-terminated paths that outlive the call.
	let done = unsafe {
		libc::syscall(
			libc::SYS_renameat2,
			libc::AT_FDCWD,
			source.as_ptr(),
			libc::AT_FDCWD,
			target.as_ptr(),
			libc::RENAME_NOREPLACE,
		)
	};
	if done == 0 {
		return Ok(());
	}
	let error = io::Error::last_os_error();
	if error.kind() == io::ErrorKind::AlreadyExists {
		return Err(occupied(to));
	}
	match error.raw_os_error() {
		Some(libc::EINVAL | libc::ENOSYS) => {
			if fs::symlink_metadata(to).is_ok() {
				return Err(occupied(to));
			}
			fs::rename(from, to)
		},
		_ => Err(error),
	}
}

/// Deletes the `.trashinfo` record of an item that left `trashed` (a path
/// under some trash's `files/`).
pub fn forget(trashed: &Path) {
	let (Some(files), Some(name)) = (trashed.parent(), trashed.file_name()) else {
		return;
	};
	if files.file_name() != Some(OsStr::new("files")) {
		return;
	}
	let Some(dir) = files.parent() else {
		return;
	};
	let mut info = dir.join("info").join(name);
	info.as_mut_os_string().push(".trashinfo");
	remove_record(&info);
}

/// Deletes a `.trashinfo` record, logging a failure other than it being gone.
fn remove_record(info: &Path) {
	if let Err(error) = fs::remove_file(info)
		&& error.kind() != io::ErrorKind::NotFound
	{
		tracing::warn!(path = %info.display(), error = %error, "cannot remove the trash record");
	}
}

/// The trash for an item on `volume` at `path`: the home trash when it is
/// on that volume, else the volume's. With `create` the directories are
/// made; without, only whether one is usable is checked.
fn locate(path: &Path, volume: Volume, create: bool) -> io::Result<Option<Place>> {
	if let Some(home) = crate::user::Env::current().data_home()
		&& home
			.ancestors()
			.find(|dir| fs::metadata(dir).is_ok())
			.is_some_and(|dir| volume.holds(dir))
	{
		let dir = home.join("Trash");
		if create {
			private_dirs().recursive(true).create(&dir)?;
		} else if !writable_or_creatable(&dir) {
			return Ok(None);
		}
		return Ok(Some(Place { dir, top: None }));
	}
	let top = volume_top(path, volume)?;
	let uid = crate::user::uid();
	let shared = top.join(".Trash");
	let admin = fs::symlink_metadata(&shared)
		.is_ok_and(|meta| meta.is_dir() && meta.mode() & libc::S_ISVTX != 0);
	if admin {
		let dir = shared.join(uid.to_string());
		let usable = if create {
			own_dir(&dir, uid).is_ok()
		} else {
			writable_or_creatable(&dir)
		};
		if usable {
			return Ok(Some(Place { dir, top: Some(top) }));
		}
	}
	let dir = top.join(format!(".Trash-{uid}"));
	if create {
		own_dir(&dir, uid)?;
	} else if !writable_or_creatable(&dir) {
		return Ok(None);
	}
	Ok(Some(Place { dir, top: Some(top) }))
}

/// The volumes `path`, or with `follow` what it links to, is on, in the
/// order to try their trashes: its mount, where the kernel reports one
/// (since 5.8), then its device.
fn volumes(path: &Path, follow: bool) -> io::Result<[Option<Volume>; 2]> {
	let meta = if follow {
		fs::metadata(path)
	} else {
		fs::symlink_metadata(path)
	}?;
	Ok([mount_id(path, follow).map(Volume::Mount), Some(Volume::Device(meta.dev()))])
}

/// The ID of the mount holding `path`, or with `follow` what it links to;
/// none when it cannot be asked or the kernel does not report one.
pub(super) fn mount_id(path: &Path, follow: bool) -> Option<u64> {
	statx(path, follow).ok().as_ref().and_then(mount_of)
}

/// The mount ID in `stat`, unless the kernel reports none.
fn mount_of(stat: &libc::statx) -> Option<u64> {
	(stat.stx_mask & libc::STATX_MNT_ID != 0).then_some(stat.stx_mnt_id)
}

/// The mount ID and attributes of `path`, or with `follow` of what it links
/// to.
fn statx(path: &Path, follow: bool) -> io::Result<libc::statx> {
	let path = c_path(path)?;
	let flags = libc::AT_NO_AUTOMOUNT | if follow { 0 } else { libc::AT_SYMLINK_NOFOLLOW };
	let mut stat = mem::MaybeUninit::<libc::statx>::zeroed();
	// SAFETY: a NUL-terminated path and room for the `statx` the call fills.
	let done = unsafe {
		libc::syscall(
			libc::SYS_statx,
			libc::AT_FDCWD,
			path.as_ptr(),
			flags,
			libc::STATX_MNT_ID,
			stat.as_mut_ptr(),
		)
	};
	if done != 0 {
		return Err(io::Error::last_os_error());
	}
	// SAFETY: plain data, zeroed and then filled by the successful call.
	Ok(unsafe { stat.assume_init() })
}

/// The topmost directory above `path` still on the volume `on`: the mount
/// point, or the root of a Btrfs subvolume.
fn volume_top(path: &Path, on: Volume) -> io::Result<PathBuf> {
	let mut top = fs::canonicalize(path.parent().unwrap_or(path))?;
	while let Some(up) = top.parent() {
		if on.holds(up) {
			top = up.to_path_buf();
		} else {
			break;
		}
	}
	Ok(top)
}

/// Makes `dir` (mode 0700) unless it exists, then checks it is a real
/// directory owned by `uid` (never a planted symbolic link).
fn own_dir(dir: &Path, uid: u32) -> io::Result<()> {
	match private_dirs().create(dir) {
		Ok(()) => {},
		Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {},
		Err(error) => return Err(error),
	}
	let meta = fs::symlink_metadata(dir)?;
	if meta.is_dir() && meta.uid() == uid {
		Ok(())
	} else {
		Err(io::Error::new(
			io::ErrorKind::PermissionDenied,
			stencil_i18n::tr!("trash.foreign_directory", path = dir.display().to_string()),
		))
	}
}

/// Whether `dir` is writable, or could be made in its nearest existing
/// ancestor.
fn writable_or_creatable(dir: &Path) -> bool {
	dir.ancestors()
		.find(|dir| fs::symlink_metadata(dir).is_ok())
		.is_some_and(|dir| {
			c_path(dir).is_ok_and(|dir| {
				// SAFETY: a NUL-terminated path.
				unsafe { libc::access(dir.as_ptr(), libc::W_OK) == 0 }
			})
		})
}

/// The `n`th candidate name for `name`: itself, then `stem.2.ext`,
/// `stem.3.ext`, … (a leading dot is part of the stem).
fn numbered(name: &OsStr, n: u32, out: &mut OsString) {
	out.clear();
	if n == 1 {
		out.push(name);
		return;
	}
	let bytes = name.as_bytes();
	let dot = bytes
		.iter()
		.rposition(|&b| b == b'.')
		.filter(|&i| i > 0)
		.unwrap_or(bytes.len());
	let mut digits = String::with_capacity(12);
	let _ = write!(digits, ".{n}");
	out.push(OsStr::from_bytes(&bytes[..dot]));
	out.push(&digits);
	out.push(OsStr::from_bytes(&bytes[dot..]));
}

/// The `.trashinfo` record for `path`: percent-encoded (RFC 3986, `/`
/// kept) with the local deletion time.
fn record(path: &Path) -> String {
	let bytes = path.as_os_str().as_bytes();
	let mut out = String::with_capacity(bytes.len() + 64);
	out.push_str("[Trash Info]\nPath=");
	for &b in bytes {
		if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
			out.push(char::from(b));
		} else {
			let _ = write!(out, "%{b:02X}");
		}
	}
	let mut now: libc::time_t = 0;
	// SAFETY: `tm` is plain data that `localtime_r` fills.
	let tm = unsafe {
		libc::time(&raw mut now);
		let mut tm: libc::tm = mem::zeroed();
		libc::localtime_r(&raw const now, &raw mut tm);
		tm
	};
	let _ = write!(
		out,
		"\nDeletionDate={:04}-{:02}-{:02}T{:02}:{:02}:{:02}\n",
		tm.tm_year + 1900,
		tm.tm_mon + 1,
		tm.tm_mday,
		tm.tm_hour,
		tm.tm_min,
		tm.tm_sec
	);
	out
}

/// `path` as a NUL-terminated C string.
fn c_path(path: &Path) -> io::Result<CString> {
	CString::new(path.as_os_str().as_bytes()).map_err(|_| {
		io::Error::new(io::ErrorKind::InvalidInput, stencil_i18n::tr!("trash.nul").into_owned())
	})
}
