//! File operations and the records that undo them.
//!
//! Every operation takes absolute paths and runs on the thread that calls it
//! (a Files worker thread locally, the daemon for a remote root). A batch
//! keeps going past a failed item: the [`Outcome`] lists each failure with
//! its message and the [`UndoRecord`] covers only what succeeded, so undoing
//! a partly failed batch undoes exactly what happened.
//!
//! Nothing here overwrites: renames and moves onto an existing entry fail,
//! copies pick a free ` copy` name, and undo refuses per item when the world
//! moved on since (the destination now exists or the source is gone).
//!
//! The types are plain data that also build on wasm32, where the web client
//! only sends them to a daemon; [`run`] and [`revert`] act on the local
//! filesystem.

use std::{fmt, path::PathBuf};

use stencil_os::trash::Trashed;

#[cfg(native)]
mod local;

#[cfg(native)]
pub use local::{free_name, revert, run};

/// One file operation on absolute paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
	/// Renames an entry; fails rather than replace an existing one.
	Rename {
		/// The entry to rename.
		from: PathBuf,
		/// Its new path.
		to:   PathBuf,
	},
	/// Creates an empty file or folder, and any missing folders above it;
	/// fails if it exists.
	Create {
		/// The new entry.
		path: PathBuf,
		/// Whether it is a folder.
		dir:  bool,
	},
	/// Moves entries into a folder under their own names.
	Move {
		/// The entries to move.
		items: Vec<PathBuf>,
		/// The destination folder.
		into:  PathBuf,
	},
	/// Copies entries into a folder; a taken name gets a ` copy` suffix.
	Copy {
		/// The entries to copy.
		items: Vec<PathBuf>,
		/// The destination folder.
		into:  PathBuf,
	},
	/// Moves entries to the trash.
	Trash {
		/// The entries to trash.
		items: Vec<PathBuf>,
	},
	/// Deletes entries permanently (not undoable).
	Delete {
		/// The entries to delete.
		items: Vec<PathBuf>,
	},
}

/// Where trashed entries go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trash {
	/// The user's trash (`stencil_os::trash::trash`).
	System,
	/// `<dir>/.tern-trash/`, for headless runs that must not touch the
	/// user's trash; entries keep their names (numbered when taken).
	Sandbox(PathBuf),
}

/// What undoes one operation or batch; [`revert`] applies it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UndoRecord {
	/// An entry was renamed.
	Renamed {
		/// Its old path.
		from: PathBuf,
		/// Its new path.
		to:   PathBuf,
	},
	/// Entries were created (undo trashes them).
	Created {
		/// The topmost created entries (a created parent folder stands for
		/// everything made inside it).
		paths: Vec<PathBuf>,
	},
	/// Entries were moved.
	Moved {
		/// Each moved entry's `(old, new)` path.
		pairs: Vec<(PathBuf, PathBuf)>,
	},
	/// Entries were copied (undo trashes the copies).
	Copied {
		/// The copies made.
		created: Vec<PathBuf>,
	},
	/// Entries were trashed (undo puts them back).
	Trashed {
		/// Where each entry was and where the trash put it.
		items: Vec<Trashed>,
	},
	/// Trashed entries were put back (undo trashes them again).
	Restored {
		/// The restored entries.
		paths: Vec<PathBuf>,
	},
}

/// The result of [`run`] or [`revert`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
	/// What undoes the part that succeeded; `None` when nothing succeeded or
	/// the operation can't be undone (delete).
	pub record:  Option<UndoRecord>,
	/// The resulting entries, for the tree to select; a delete lists the
	/// removed ones.
	pub done:    Vec<PathBuf>,
	/// Each failed item with its message.
	pub errors:  Vec<(PathBuf, String)>,
	/// Folders whose entries changed, to re-list.
	pub touched: Vec<PathBuf>,
}

/// Why a name can't be used for an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameError {
	/// The name is empty.
	Empty,
	/// The name contains a path separator.
	Separator,
	/// The name contains a NUL character.
	Nul,
	/// The name is `.` or `..`.
	Dots,
}

impl fmt::Display for NameError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(&match self {
			Self::Empty => stencil_i18n::tr!("name.required"),
			Self::Separator => stencil_i18n::tr!("name.separator"),
			Self::Nul => stencil_i18n::tr!("name.nul"),
			Self::Dots => stencil_i18n::tr!("name.dots"),
		})
	}
}

impl std::error::Error for NameError {}

/// Checks that `name` can name one entry (no path separators, no NUL, not
/// empty, `.` or `..`).
pub fn validate_name(name: &str) -> Result<(), NameError> {
	if name.is_empty() {
		Err(NameError::Empty)
	} else if name == "." || name == ".." {
		Err(NameError::Dots)
	} else if name.contains('/') || (cfg!(windows) && name.contains('\\')) {
		Err(NameError::Separator)
	} else if name.contains('\0') {
		Err(NameError::Nul)
	} else {
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn names() {
		assert_eq!(validate_name(""), Err(NameError::Empty));
		assert_eq!(validate_name("a/b"), Err(NameError::Separator));
		assert_eq!(validate_name("a\0"), Err(NameError::Nul));
		assert_eq!(validate_name(".."), Err(NameError::Dots));
		assert_eq!(validate_name("."), Err(NameError::Dots));
		assert_eq!(validate_name("..."), Ok(()));
		assert_eq!(validate_name(".env"), Ok(()));
	}
}
