//! [`run`] and [`revert`] on the local filesystem, and their helpers.

use std::{
	ffi::{OsStr, OsString},
	fmt::Write as _,
	fs, io,
	path::{Path, PathBuf},
};

use stencil_os::trash::Trashed;
#[cfg(any(target_vendor = "apple", target_os = "linux", windows))]
use stencil_os::trash::rename_new;

use super::{Op, Outcome, Trash, UndoRecord};

impl Outcome {
	/// Records a failed item.
	fn fail(&mut self, path: &Path, message: String) {
		tracing::warn!(path = %path.display(), error = %message, "file operation failed");
		self.errors.push((path.to_path_buf(), message));
	}

	/// Marks `path`'s parent folder as changed.
	fn touch_parent(&mut self, path: &Path) {
		if let Some(parent) = path.parent() {
			self.touch(parent);
		}
	}

	/// Marks folder `dir` as changed.
	fn touch(&mut self, dir: &Path) {
		// Batches touch one or two folders, so a scan beats a set.
		if !self.touched.iter().any(|t| t == dir) {
			self.touched.push(dir.to_path_buf());
		}
	}
}

/// A path in `dir` for `name` that no entry takes.
///
/// That is `name` itself when free, else Finder's `stem copy.ext`,
/// `stem copy 2.ext`, … (`suffix` is the word, e.g. `"copy"`). Folders keep
/// dots in their names (`v1.2 copy`), and a name
/// that already ends in the suffix counts on from it (`a copy.rs` →
/// `a copy 2.rs`).
#[must_use]
pub fn free_name(dir: &Path, name: &OsStr, suffix: &str) -> PathBuf {
	let is_dir = fs::metadata(dir.join(name)).is_ok_and(|m| m.is_dir());
	free_in(dir, name, suffix, is_dir)
}

/// [`free_name`] for an entry whose kind the caller knows.
fn free_in(dir: &Path, name: &OsStr, suffix: &str, is_dir: bool) -> PathBuf {
	let mut path = dir.join(name);
	if !taken(&path) {
		return path;
	}
	let (stem, ext) = if is_dir {
		(name, None)
	} else {
		let p = Path::new(name);
		(p.file_stem().unwrap_or(name), p.extension())
	};
	let base = strip_suffix(stem, suffix);
	let mut buf = OsString::with_capacity(name.len() + suffix.len() + 8);
	for n in 1u64.. {
		buf.clear();
		buf.push(base);
		buf.push(" ");
		buf.push(suffix);
		if n > 1 {
			// Writing into an `OsString` can't fail.
			let _ = write!(buf, " {n}");
		}
		if let Some(ext) = ext {
			buf.push(".");
			buf.push(ext);
		}
		path.set_file_name(&buf);
		if !taken(&path) {
			break;
		}
	}
	path
}

/// `stem` without a trailing ` suffix` or ` suffix N`, unless that leaves
/// nothing.
fn strip_suffix<'a>(stem: &'a OsStr, suffix: &str) -> &'a OsStr {
	let Some(s) = stem.to_str() else { return stem };
	let numbered = s.rsplit_once(' ').and_then(|(head, n)| {
		(!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).then_some(head)
	});
	for head in [Some(s), numbered].into_iter().flatten() {
		if let Some(base) = head.strip_suffix(suffix).and_then(|h| h.strip_suffix(' '))
			&& !base.is_empty()
		{
			return OsStr::new(base);
		}
	}
	stem
}

/// Whether an entry (or a dangling symlink) exists at `path`.
fn taken(path: &Path) -> bool {
	fs::symlink_metadata(path).is_ok()
}

/// Runs `op`, trashing into `trash`.
#[must_use]
pub fn run(op: &Op, trash: &Trash) -> Outcome {
	tracing::debug!(op = ?op, "file operation started");
	let mut out = Outcome::default();
	match op {
		Op::Rename { from, to } => {
			match rename_item(from, to) {
				Ok(()) => {
					if from != to {
						out.record = Some(UndoRecord::Renamed { from: from.clone(), to: to.clone() });
					}
					out.done.push(to.clone());
				},
				Err(message) => out.fail(from, message),
			}
			out.touch_parent(from);
			out.touch_parent(to);
		},
		Op::Create { path, dir } => create(&mut out, path, *dir),
		Op::Move { items, into } => move_into(&mut out, items, into),
		Op::Copy { items, into } => copy_into(&mut out, items, into),
		Op::Trash { items } => trash_items(&mut out, items, trash),
		Op::Delete { items } => {
			for item in items {
				match remove_tree(item) {
					Ok(()) => out.done.push(item.clone()),
					Err(e) => out.fail(item, os_message(&e)),
				}
				out.touch_parent(item);
			}
		},
	}
	out
}

/// Undoes `record` against the current filesystem. The outcome's record is
/// the inverse, so reverting that redoes the operation.
#[must_use]
pub fn revert(record: &UndoRecord, trash: &Trash) -> Outcome {
	tracing::debug!(op = ?record, "undo started");
	let mut out = Outcome::default();
	match record {
		UndoRecord::Renamed { from, to } => {
			match rename_item(to, from) {
				Ok(()) => {
					out.record = Some(UndoRecord::Renamed { from: to.clone(), to: from.clone() });
					out.done.push(from.clone());
				},
				Err(message) => out.fail(to, message),
			}
			out.touch_parent(from);
			out.touch_parent(to);
		},
		UndoRecord::Moved { pairs } => {
			let mut back = Vec::with_capacity(pairs.len());
			for (from, to) in pairs {
				match rename_item(to, from) {
					Ok(()) => {
						back.push((to.clone(), from.clone()));
						out.done.push(from.clone());
					},
					Err(message) => out.fail(to, message),
				}
				out.touch_parent(from);
				out.touch_parent(to);
			}
			if !back.is_empty() {
				out.record = Some(UndoRecord::Moved { pairs: back });
			}
		},
		UndoRecord::Created { paths: items }
		| UndoRecord::Copied { created: items }
		| UndoRecord::Restored { paths: items } => trash_items(&mut out, items, trash),
		UndoRecord::Trashed { items } => {
			let mut paths = Vec::with_capacity(items.len());
			for t in items {
				match untrash(t, trash) {
					Ok(()) => {
						out.done.push(t.from.clone());
						paths.push(t.from.clone());
					},
					Err(message) => out.fail(&t.from, message),
				}
				out.touch_parent(&t.from);
				if let Trash::Sandbox(_) = trash {
					out.touch_parent(&t.to);
				}
			}
			if !paths.is_empty() {
				out.record = Some(UndoRecord::Restored { paths });
			}
		},
	}
	out
}

/// Creates `path` (a folder with `dir`) and any missing folders above it.
fn create(out: &mut Outcome, path: &Path, dir: bool) {
	if taken(path) {
		out.fail(path, exists_message(path));
		return;
	}
	// The topmost missing ancestor: undo trashes it with everything inside.
	let mut top = path;
	while let Some(parent) = top.parent() {
		if taken(parent) {
			break;
		}
		top = parent;
	}
	let made = match path.parent() {
		Some(parent) if top != path => fs::create_dir_all(parent),
		_ => Ok(()),
	}
	.and_then(|()| {
		if dir {
			fs::create_dir(path)
		} else {
			fs::File::create_new(path).map(drop)
		}
	});
	match made {
		Ok(()) => {
			out.record = Some(UndoRecord::Created { paths: vec![top.to_path_buf()] });
			out.done.push(path.to_path_buf());
			// The new folders along the way are listed too, so the tree can
			// reveal the created entry.
			let mut dir = path.parent();
			while let Some(d) = dir {
				out.touch(d);
				if d == top {
					break;
				}
				dir = d.parent();
			}
			out.touch_parent(top);
		},
		Err(e) => {
			// Take back the folders made for it; `remove_dir` only removes
			// them while they are still empty.
			let mut dir = path.parent();
			while let Some(d) = dir
				&& top != path
				&& d.starts_with(top)
				&& fs::remove_dir(d).is_ok()
			{
				dir = d.parent();
			}
			out.fail(path, error_message(&e, path));
		},
	}
}

/// Moves `items` into folder `into`.
fn move_into(out: &mut Outcome, items: &[PathBuf], into: &Path) {
	let mut pairs = Vec::with_capacity(items.len());
	for item in items {
		let Some(name) = item.file_name() else {
			out.fail(item, stencil_i18n::tr!("operation.move", path = item.to_string_lossy()));
			continue;
		};
		let dest = into.join(name);
		if dest == *item {
			// Already there: nothing to do, nothing to undo.
			out.done.push(dest);
			continue;
		}
		if into.starts_with(item) {
			out.fail(item, stencil_i18n::tr!("operation.move_into_itself", name = display_name(item)));
			continue;
		}
		match rename_item(item, &dest) {
			Ok(()) => {
				out.done.push(dest.clone());
				pairs.push((item.clone(), dest));
			},
			Err(message) => out.fail(item, message),
		}
		out.touch_parent(item);
	}
	out.touch(into);
	if !pairs.is_empty() {
		out.record = Some(UndoRecord::Moved { pairs });
	}
}

/// Copies `items` into folder `into` under free names.
fn copy_into(out: &mut Outcome, items: &[PathBuf], into: &Path) {
	let mut created = Vec::with_capacity(items.len());
	let copy = stencil_i18n::tr!("name.copy");
	for item in items {
		let meta = match fs::symlink_metadata(item) {
			Ok(meta) => meta,
			Err(e) => {
				out.fail(item, source_message(&e, item));
				continue;
			},
		};
		let Some(name) = item.file_name() else {
			out.fail(item, stencil_i18n::tr!("operation.copy", path = item.to_string_lossy()));
			continue;
		};
		if meta.is_dir() && into.starts_with(item) {
			out.fail(item, stencil_i18n::tr!("operation.copy_into_itself", name = display_name(item)));
			continue;
		}
		let dest = free_in(into, name, &copy, meta.is_dir());
		match copy_tree(item, &dest, &meta) {
			Ok(()) => {
				out.done.push(dest.clone());
				created.push(dest);
			},
			Err(e) => out.fail(item, error_message(&e, &dest)),
		}
	}
	out.touch(into);
	if !created.is_empty() {
		out.record = Some(UndoRecord::Copied { created });
	}
}

/// Trashes `items`, recording where each went.
fn trash_items(out: &mut Outcome, items: &[PathBuf], trash: &Trash) {
	let mut trashed = Vec::with_capacity(items.len());
	match trash {
		Trash::System => {
			for (item, result) in items.iter().zip(stencil_os::trash::trash(items)) {
				match result {
					Ok(t) => trashed.push(t),
					Err(e) => out.fail(item, source_message(&e, item)),
				}
				out.touch_parent(item);
			}
		},
		Trash::Sandbox(dir) => {
			let bin = dir.join(SANDBOX_DIR);
			if let Err(e) = fs::create_dir_all(&bin) {
				let message = os_message(&e);
				for item in items {
					out.fail(item, message.clone());
				}
				return;
			}
			for item in items {
				match sandbox_trash(item, &bin) {
					Ok(to) => trashed.push(Trashed { from: item.clone(), to }),
					Err(e) => out.fail(item, source_message(&e, item)),
				}
				out.touch_parent(item);
			}
			out.touch(&bin);
		},
	}
	if !trashed.is_empty() {
		out.record = Some(UndoRecord::Trashed { items: trashed });
	}
}

/// The sandbox trash's folder inside [`Trash::Sandbox`]'s directory.
const SANDBOX_DIR: &str = ".tern-trash";

/// Moves `item` into sandbox folder `bin` under its name, numbered (`name 2`)
/// when taken; returns where it went.
fn sandbox_trash(item: &Path, bin: &Path) -> io::Result<PathBuf> {
	let name = item
		.file_name()
		.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
	let mut to = bin.join(name);
	let mut buf = OsString::with_capacity(name.len() + 4);
	for n in 2u64.. {
		match move_path(item, &to) {
			Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {},
			other => return other.map(|()| to),
		}
		buf.clear();
		buf.push(name);
		// Writing into an `OsString` can't fail.
		let _ = write!(buf, " {n}");
		to.set_file_name(&buf);
	}
	unreachable!("u64 names run out")
}

/// Puts a trashed entry back where it was.
fn untrash(t: &Trashed, trash: &Trash) -> Result<(), String> {
	if taken(&t.from) {
		return Err(exists_message(&t.from));
	}
	if !taken(&t.to) {
		return Err(stencil_i18n::tr!("operation.not_in_trash", name = display_name(&t.from)));
	}
	let result = match trash {
		Trash::System => stencil_os::trash::untrash(t),
		Trash::Sandbox(_) => move_path(&t.to, &t.from),
	};
	result.map_err(|e| error_message(&e, &t.from))
}

/// Renames `from` to `to` without replacing anything; a rename to another
/// spelling of the same entry (case-only on a case-insensitive volume) goes
/// through a temporary name.
fn rename_item(from: &Path, to: &Path) -> Result<(), String> {
	if let Err(e) = fs::symlink_metadata(from) {
		return Err(source_message(&e, from));
	}
	if from == to {
		return Ok(());
	}
	let result = if from.parent() == to.parent() && same_entry(from, to) {
		rename_via_temp(from, to)
	} else {
		move_path(from, to)
	};
	result.map_err(|e| error_message(&e, to))
}

/// Renames `from` → a free temporary sibling → `to`, putting it back if the
/// second step fails (e.g. `to` is a hard link to `from`, not a respelling).
fn rename_via_temp(from: &Path, to: &Path) -> io::Result<()> {
	let name = from
		.file_name()
		.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
	let mut temp = from.to_path_buf();
	let mut buf = OsString::with_capacity(name.len() + 16);
	for n in 0u32.. {
		buf.clear();
		buf.push(".");
		buf.push(name);
		// Writing into an `OsString` can't fail.
		let _ = write!(buf, ".tern-rename-{n}");
		temp.set_file_name(&buf);
		match rename_new(from, &temp) {
			Ok(()) => break,
			Err(e) if e.kind() == io::ErrorKind::AlreadyExists && n < 64 => {},
			Err(e) => return Err(e),
		}
	}
	rename_new(&temp, to).inspect_err(|_| {
		// Best effort: the temporary name is ours, so nothing can take
		// `from` back except a concurrent writer.
		if let Err(e) = rename_new(&temp, from) {
			tracing::warn!(
				path = %temp.display(),
				error = %e,
				"cannot put the renamed entry back"
			);
		}
	})
}

/// Whether `a` and `b` name the same entry (not following symlinks).
#[cfg(unix)]
fn same_entry(a: &Path, b: &Path) -> bool {
	use std::os::unix::fs::MetadataExt;
	match (fs::symlink_metadata(a), fs::symlink_metadata(b)) {
		(Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
		_ => false,
	}
}

/// Whether `a` and `b` name the same entry: both resolve to one path and
/// differ only in case.
#[cfg(not(unix))]
fn same_entry(a: &Path, b: &Path) -> bool {
	let (Some(na), Some(nb)) = (a.file_name(), b.file_name()) else {
		return false;
	};
	let same_name = match (na.to_str(), nb.to_str()) {
		(Some(x), Some(y)) => x.to_lowercase() == y.to_lowercase(),
		_ => false,
	};
	same_name
		&& match (fs::canonicalize(a), fs::canonicalize(b)) {
			(Ok(a), Ok(b)) => a == b,
			_ => false,
		}
}

/// Moves `from` to `to` without replacing anything: a rename, or across
/// volumes a copy and then removing the original.
fn move_path(from: &Path, to: &Path) -> io::Result<()> {
	match rename_new(from, to) {
		Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
			let meta = fs::symlink_metadata(from)?;
			copy_tree(from, to, &meta)?;
			remove_tree(from)
		},
		other => other,
	}
}

/// A no-replace rename for systems without [`stencil_os::trash::rename_new`]:
/// checks, then renames.
#[cfg(not(any(target_vendor = "apple", target_os = "linux", windows)))]
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
	if taken(to) {
		return Err(io::Error::from(io::ErrorKind::AlreadyExists));
	}
	fs::rename(from, to)
}

/// `path` as a C string for a libc call.
#[cfg(target_vendor = "apple")]
fn c_path(path: &Path) -> io::Result<std::ffi::CString> {
	use std::os::unix::ffi::OsStrExt;
	std::ffi::CString::new(path.as_os_str().as_bytes())
		.map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
}

/// Copies `src` (described by `meta`, not following symlinks) to the new
/// path `dst`: folders recursively, symlinks as symlinks, permissions kept.
/// Fails without touching `dst` if it exists; a failure midway removes the
/// partial copy.
fn copy_tree(src: &Path, dst: &Path, meta: &fs::Metadata) -> io::Result<()> {
	let (mut s, mut d) = (src.to_path_buf(), dst.to_path_buf());
	let mut made = false;
	let result = copy_entry(&mut s, &mut d, meta, &mut made);
	if result.is_err()
		&& made
		&& let Err(e) = remove_tree(dst)
	{
		tracing::debug!(path = %dst.display(), error = %e, "cannot remove the partial copy");
	}
	result
}

/// One step of [`copy_tree`]; `src` and `dst` are scratch buffers the
/// recursion pushes names onto and pops. Sets `made` once `dst` exists.
fn copy_entry(
	src: &mut PathBuf,
	dst: &mut PathBuf,
	meta: &fs::Metadata,
	made: &mut bool,
) -> io::Result<()> {
	let kind = meta.file_type();
	if kind.is_symlink() {
		stencil_os::fs::copy_link(src, dst)?;
		*made = true;
		Ok(())
	} else if kind.is_dir() {
		fs::create_dir(&*dst)?;
		*made = true;
		for entry in fs::read_dir(&*src)? {
			let entry = entry?;
			let meta = entry.metadata()?;
			let name = entry.file_name();
			src.push(&name);
			dst.push(&name);
			let result = copy_entry(src, dst, &meta, &mut false);
			src.pop();
			dst.pop();
			result?;
		}
		// Last, so a read-only folder can still be filled.
		fs::set_permissions(&*dst, meta.permissions())
	} else if kind.is_file() {
		copy_file(src, dst, made)
	} else {
		Err(io::Error::new(io::ErrorKind::Unsupported, stencil_i18n::tr!("operation.special_file")))
	}
}

/// Copies a regular file to the new path `dst` with its permissions: an
/// APFS clone when possible (instant, no space used).
#[cfg(target_vendor = "apple")]
fn copy_file(src: &Path, dst: &Path, made: &mut bool) -> io::Result<()> {
	/// `CLONE_NOFOLLOW` from `<sys/clonefile.h>`.
	const CLONE_NOFOLLOW: u32 = 1;
	let (src_c, dst_c) = (c_path(src)?, c_path(dst)?);
	// SAFETY: both are NUL-terminated paths that outlive the call.
	if unsafe { libc::clonefile(src_c.as_ptr(), dst_c.as_ptr(), CLONE_NOFOLLOW) } == 0 {
		*made = true;
		return Ok(());
	}
	let e = io::Error::last_os_error();
	match e.raw_os_error() {
		// Not APFS, or another volume: copy the bytes.
		Some(libc::ENOTSUP | libc::EXDEV) => copy_bytes(src, dst, made),
		_ => Err(e),
	}
}

/// Copies a regular file to the new path `dst` with its permissions.
#[cfg(not(target_vendor = "apple"))]
fn copy_file(src: &Path, dst: &Path, made: &mut bool) -> io::Result<()> {
	copy_bytes(src, dst, made)
}

/// Claims `dst` (failing if it exists), then copies `src`'s bytes and
/// permissions into it.
fn copy_bytes(src: &Path, dst: &Path, made: &mut bool) -> io::Result<()> {
	fs::File::create_new(dst)?;
	*made = true;
	fs::copy(src, dst).map(drop)
}

/// Removes `path`: a folder with everything inside, or a file or symlink.
fn remove_tree(path: &Path) -> io::Result<()> {
	let kind = fs::symlink_metadata(path)?.file_type();
	if kind.is_dir() {
		return fs::remove_dir_all(path);
	}
	#[cfg(windows)]
	{
		use std::os::windows::fs::FileTypeExt;
		if kind.is_symlink_dir() {
			return fs::remove_dir(path);
		}
	}
	fs::remove_file(path)
}

/// An entry's name for messages.
fn display_name(path: &Path) -> std::borrow::Cow<'_, str> {
	path
		.file_name()
		.map_or_else(|| path.to_string_lossy(), OsStr::to_string_lossy)
}

/// `"name.rs" already exists`.
fn exists_message(path: &Path) -> String {
	stencil_i18n::tr!("operation.already_exists", name = display_name(path))
}

/// The message for a failure reading the source entry `path`.
fn source_message(e: &io::Error, path: &Path) -> String {
	if e.kind() == io::ErrorKind::NotFound {
		stencil_i18n::tr!("operation.no_longer_exists", name = display_name(path))
	} else {
		os_message(e)
	}
}

/// The message for a failure writing the destination `to` (its source
/// already checked): a taken name, a missing folder, or the OS's words.
fn error_message(e: &io::Error, to: &Path) -> String {
	match e.kind() {
		io::ErrorKind::AlreadyExists => exists_message(to),
		io::ErrorKind::NotFound => to.parent().map_or_else(
			|| os_message(e),
			|dir| stencil_i18n::tr!("operation.no_longer_exists", name = display_name(dir)),
		),
		_ => os_message(e),
	}
}

/// The OS's message without Rust's ` (os error N)` tail.
fn os_message(e: &io::Error) -> String {
	let mut s = e.to_string();
	if let Some(at) = s.rfind(" (os error ") {
		s.truncate(at);
	}
	s
}

#[cfg(test)]
#[cfg(test)]
mod tests {
	use super::*;

	/// A sandbox trash rooted at the temp dir.
	fn sandbox(dir: &Path) -> Trash {
		Trash::Sandbox(dir.to_path_buf())
	}

	fn write(path: &Path, text: &str) {
		fs::write(path, text).unwrap();
	}

	fn read(path: &Path) -> String {
		fs::read_to_string(path).unwrap()
	}

	/// A temp dir with its path canonical (macOS `/var` → `/private/var`).
	fn tmp() -> (tempfile::TempDir, PathBuf) {
		let t = tempfile::tempdir().unwrap();
		let root = fs::canonicalize(t.path()).unwrap();
		(t, root)
	}

	/// Runs, reverts and re-reverts, checking `before`/`after` hold in the
	/// matching states.
	fn round_trip(
		op: &Op,
		trash: &Trash,
		after: impl Fn() -> bool,
		before: impl Fn() -> bool,
	) -> Outcome {
		assert!(before(), "precondition");
		let out = run(op, trash);
		assert!(out.errors.is_empty(), "{:?}", out.errors);
		assert!(after(), "after run");
		let undo = revert(out.record.as_ref().unwrap(), trash);
		assert!(undo.errors.is_empty(), "{:?}", undo.errors);
		assert!(before(), "after undo");
		let redo = revert(undo.record.as_ref().unwrap(), trash);
		assert!(redo.errors.is_empty(), "{:?}", redo.errors);
		assert!(after(), "after redo");
		out
	}

	#[test]
	fn rename_round_trip_and_refuses_overwrite() {
		let (_t, root) = tmp();
		let (a, b) = (root.join("a.rs"), root.join("b.rs"));
		write(&a, "a");
		let op = Op::Rename { from: a.clone(), to: b.clone() };
		let out = round_trip(
			&op,
			&sandbox(&root),
			|| !taken(&a) && read(&b) == "a",
			|| read(&a) == "a" && !taken(&b),
		);
		assert_eq!(out.done, std::slice::from_ref(&b));
		assert_eq!(out.touched, std::slice::from_ref(&root));

		// Onto an existing different file: an error, both untouched.
		fs::rename(&b, &a).unwrap();
		write(&b, "b");
		let out = run(&op, &sandbox(&root));
		assert_eq!(out.errors, [(a.clone(), "\"b.rs\" already exists".to_owned())]);
		assert!(out.record.is_none());
		assert_eq!((read(&a).as_str(), read(&b).as_str()), ("a", "b"));
	}

	#[test]
	fn case_only_rename() {
		let (_t, root) = tmp();
		let (lower, upper) = (root.join("readme.md"), root.join("README.md"));
		write(&lower, "x");
		let names = || -> Vec<OsString> {
			fs::read_dir(&root)
				.unwrap()
				.map(|e| e.unwrap().file_name())
				.collect()
		};
		let out = run(&Op::Rename { from: lower.clone(), to: upper }, &sandbox(&root));
		assert!(out.errors.is_empty(), "{:?}", out.errors);
		assert_eq!(names(), [OsString::from("README.md")]);
		let undo = revert(out.record.as_ref().unwrap(), &sandbox(&root));
		assert!(undo.errors.is_empty(), "{:?}", undo.errors);
		assert_eq!(names(), [OsString::from("readme.md")]);
		assert_eq!(read(&lower), "x");
	}

	#[test]
	fn rename_onto_hard_link_fails_and_keeps_source() {
		let (_t, root) = tmp();
		let (a, b) = (root.join("a"), root.join("b"));
		write(&a, "x");
		fs::hard_link(&a, &b).unwrap();
		let out = run(&Op::Rename { from: a.clone(), to: b.clone() }, &sandbox(&root));
		assert_eq!(out.errors, [(a.clone(), "\"b\" already exists".to_owned())]);
		assert!(taken(&a) && taken(&b));
		assert_eq!(fs::read_dir(&root).unwrap().count(), 2, "no temporary left behind");
	}

	#[test]
	fn create_with_intermediate_folders_round_trip() {
		let (_t, root) = tmp();
		let file = root.join("x/y/z.rs");
		let op = Op::Create { path: file.clone(), dir: false };
		let out = round_trip(&op, &sandbox(&root), || file.is_file(), || !taken(&root.join("x")));
		assert_eq!(out.record, Some(UndoRecord::Created { paths: vec![root.join("x")] }));
		assert_eq!(out.done, std::slice::from_ref(&file));
		assert!(out.touched.contains(&root) && out.touched.contains(&root.join("x/y")));

		// Exists now: refused.
		let again = run(&op, &sandbox(&root));
		assert_eq!(again.errors, [(file, "\"z.rs\" already exists".to_owned())]);
		assert!(again.record.is_none());

		let dir = root.join("new folder");
		round_trip(
			&Op::Create { path: dir.clone(), dir: true },
			&sandbox(&root),
			|| dir.is_dir(),
			|| !taken(&dir),
		);
	}

	#[test]
	fn move_round_trip_with_partial_failure() {
		let (_t, root) = tmp();
		let dest = root.join("dest");
		fs::create_dir(&dest).unwrap();
		let (a, missing, c) = (root.join("a.rs"), root.join("missing.rs"), root.join("c"));
		write(&a, "a");
		fs::create_dir(&c).unwrap();
		write(&c.join("inner"), "i");

		let out = run(
			&Op::Move { items: vec![a.clone(), missing.clone(), c.clone()], into: dest.clone() },
			&sandbox(&root),
		);
		assert_eq!(out.errors, [(missing, "\"missing.rs\" no longer exists".to_owned())]);
		let pairs = vec![(a.clone(), dest.join("a.rs")), (c.clone(), dest.join("c"))];
		assert_eq!(out.record, Some(UndoRecord::Moved { pairs: pairs.clone() }));
		assert_eq!(out.done, [dest.join("a.rs"), dest.join("c")]);
		assert_eq!(read(&dest.join("c/inner")), "i");

		let undo = revert(out.record.as_ref().unwrap(), &sandbox(&root));
		assert!(undo.errors.is_empty(), "{:?}", undo.errors);
		assert_eq!(read(&a), "a");
		assert_eq!(read(&c.join("inner")), "i");
		let redo = revert(undo.record.as_ref().unwrap(), &sandbox(&root));
		assert_eq!(redo.record, Some(UndoRecord::Moved { pairs }));
		assert!(taken(&dest.join("c/inner")) && !taken(&a));
	}

	#[test]
	fn move_into_own_descendant_rejected() {
		let (_t, root) = tmp();
		let dir = root.join("dir");
		fs::create_dir_all(dir.join("sub")).unwrap();
		for into in [dir.clone(), dir.join("sub")] {
			let out = run(&Op::Move { items: vec![dir.clone()], into }, &sandbox(&root));
			assert_eq!(out.errors, [(dir.clone(), "Can't move \"dir\" into itself".to_owned())]);
			assert!(out.record.is_none());
			let copy =
				run(&Op::Copy { items: vec![dir.clone()], into: dir.join("sub") }, &sandbox(&root));
			assert_eq!(copy.errors.len(), 1);
		}
		assert!(dir.join("sub").is_dir());
		assert_eq!(fs::read_dir(dir.join("sub")).unwrap().count(), 0);
	}

	#[test]
	fn move_onto_existing_name_refused() {
		let (_t, root) = tmp();
		fs::create_dir(root.join("d")).unwrap();
		write(&root.join("a"), "mine");
		write(&root.join("d/a"), "theirs");
		let out =
			run(&Op::Move { items: vec![root.join("a")], into: root.join("d") }, &sandbox(&root));
		assert_eq!(out.errors, [(root.join("a"), "\"a\" already exists".to_owned())]);
		assert_eq!(read(&root.join("d/a")), "theirs");
	}

	#[test]
	fn copy_suffix_sequence() {
		let (_t, root) = tmp();
		let file = root.join("name.rs");
		write(&file, "x");
		let copy = |item: &Path| {
			let out =
				run(&Op::Copy { items: vec![item.to_path_buf()], into: root.clone() }, &sandbox(&root));
			assert!(out.errors.is_empty(), "{:?}", out.errors);
			out.done[0].file_name().unwrap().to_owned()
		};
		assert_eq!(copy(&file), "name copy.rs");
		assert_eq!(copy(&file), "name copy 2.rs");
		assert_eq!(copy(&root.join("name copy.rs")), "name copy 3.rs");
		assert_eq!(copy(&root.join("name copy 2.rs")), "name copy 4.rs");

		let dir = root.join("v1.2");
		fs::create_dir(&dir).unwrap();
		assert_eq!(copy(&dir), "v1.2 copy");
		assert_eq!(copy(&dir), "v1.2 copy 2");

		let dot = root.join(".gitignore");
		write(&dot, "");
		assert_eq!(copy(&dot), ".gitignore copy");
		assert_eq!(free_name(&root, OsStr::new("free.rs"), "copy"), root.join("free.rs"));
	}

	#[cfg(unix)]
	#[test]
	fn copy_keeps_symlinks_and_permissions() {
		use std::os::unix::fs::{PermissionsExt, symlink};
		let (_t, root) = tmp();
		let src = root.join("src");
		fs::create_dir(&src).unwrap();
		write(&src.join("run.sh"), "#!/bin/sh");
		fs::set_permissions(src.join("run.sh"), fs::Permissions::from_mode(0o751)).unwrap();
		symlink("run.sh", src.join("link")).unwrap();
		symlink("/nowhere", src.join("dangling")).unwrap();
		let into = root.join("into");
		fs::create_dir(&into).unwrap();

		let op = Op::Copy { items: vec![src.clone(), src.join("link")], into: into.clone() };
		let out = round_trip(
			&op,
			&sandbox(&root),
			|| taken(&into.join("src")),
			|| fs::read_dir(&into).unwrap().count() == 0,
		);
		assert_eq!(out.done, [into.join("src"), into.join("link")]);
		let copied = into.join("src");
		assert_eq!(read(&copied.join("run.sh")), "#!/bin/sh");
		let mode = fs::metadata(copied.join("run.sh"))
			.unwrap()
			.permissions()
			.mode()
			& 0o777;
		assert_eq!(mode, 0o751);
		for (link, target) in [
			(copied.join("link"), "run.sh"),
			(copied.join("dangling"), "/nowhere"),
			(into.join("link"), "run.sh"),
		] {
			assert!(
				fs::symlink_metadata(&link)
					.unwrap()
					.file_type()
					.is_symlink()
			);
			assert_eq!(fs::read_link(&link).unwrap(), Path::new(target));
		}
	}

	#[cfg(unix)]
	#[test]
	fn failed_copy_leaves_nothing() {
		use std::os::unix::fs::PermissionsExt;
		let (_t, root) = tmp();
		let src = root.join("src");
		fs::create_dir_all(src.join("locked")).unwrap();
		write(&src.join("a"), "a");
		fs::set_permissions(src.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
		if fs::read_dir(src.join("locked")).is_ok() {
			// Running as root: permissions don't stop the copy.
			return;
		}
		let into = root.join("into");
		fs::create_dir(&into).unwrap();
		let out = run(&Op::Copy { items: vec![src.clone()], into: into.clone() }, &sandbox(&root));
		fs::set_permissions(src.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
		assert_eq!(out.errors.len(), 1);
		assert!(out.record.is_none());
		assert_eq!(fs::read_dir(&into).unwrap().count(), 0);
	}

	#[test]
	fn sandbox_trash_round_trip() {
		let (_t, root) = tmp();
		let (a, b) = (root.join("a.rs"), root.join("b"));
		write(&a, "a");
		fs::create_dir(&b).unwrap();
		let trash = sandbox(&root);
		let op = Op::Trash { items: vec![a.clone(), b.clone()] };
		let out = round_trip(&op, &trash, || !taken(&a) && !taken(&b), || taken(&a) && b.is_dir());
		let Some(UndoRecord::Trashed { items }) = &out.record else {
			panic!("{:?}", out.record)
		};
		let bin = root.join(SANDBOX_DIR);
		assert_eq!(items[0], Trashed { from: a.clone(), to: bin.join("a.rs") });

		// Trashing another `a.rs` while one is in the trash numbers it.
		write(&a, "second");
		let out = run(&Op::Trash { items: vec![a] }, &trash);
		let Some(UndoRecord::Trashed { items }) = &out.record else {
			panic!("{:?}", out.record)
		};
		assert_eq!(items[0].to, bin.join("a.rs 2"));
		assert_eq!(read(&bin.join("a.rs")), "a");
	}

	#[test]
	fn revert_refuses_when_destination_reappeared() {
		let (_t, root) = tmp();
		let trash = sandbox(&root);
		let a = root.join("a.rs");
		write(&a, "old");
		let out = run(&Op::Trash { items: vec![a.clone()] }, &trash);
		write(&a, "new");
		let undo = revert(out.record.as_ref().unwrap(), &trash);
		assert_eq!(undo.errors, [(a.clone(), "\"a.rs\" already exists".to_owned())]);
		assert!(undo.record.is_none());
		assert_eq!(read(&a), "new");

		let b = root.join("b.rs");
		let out = run(&Op::Rename { from: a.clone(), to: b.clone() }, &trash);
		write(&a, "again");
		let undo = revert(out.record.as_ref().unwrap(), &trash);
		assert_eq!(undo.errors, [(b.clone(), "\"a.rs\" already exists".to_owned())]);
		assert_eq!((read(&a).as_str(), read(&b).as_str()), ("again", "new"));

		// Source gone: a clear message too.
		fs::remove_file(&b).unwrap();
		let undo = revert(out.record.as_ref().unwrap(), &trash);
		assert_eq!(undo.errors, [(b, "\"b.rs\" no longer exists".to_owned())]);
	}

	#[test]
	fn delete_is_final() {
		let (_t, root) = tmp();
		let (f, d) = (root.join("f"), root.join("d"));
		write(&f, "");
		fs::create_dir_all(d.join("e")).unwrap();
		let out =
			run(&Op::Delete { items: vec![f.clone(), d.clone(), root.join("gone")] }, &sandbox(&root));
		assert!(out.record.is_none());
		assert_eq!(out.errors.len(), 1);
		// What went is reported beside what failed.
		assert_eq!(out.done, [f.clone(), d.clone()]);
		assert!(!taken(&f) && !taken(&d));
	}
}
