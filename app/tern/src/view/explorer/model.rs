//! Pure data model helpers for the Files (Explorer) block: entry records,
//! Finder-style kind classification, sorting, grouping, human formatting,
//! and breadcrumbs.

use std::{
	borrow::Cow,
	cmp::Ordering,
	path::{Component, Path, PathBuf},
};

use jiff::{Timestamp, tz::TimeZone};
use stencil_files::{
	listing::{Flags, Kind as EntryKind},
	model::{NodeIx, Tree},
	sort as natural_sort,
	status::Status as GitStatus,
};
use stencil_filetype::{Class, FileType};
use stencil_i18n::tr;
use stencil_icons::Entry as IconEntry;
use tern_icons::Icon;

use crate::session::{
	explorer::{GroupBy, SortKey},
	hosts::HostId,
};

/// One entry in a directory listing shown by the Files block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryItem {
	/// Host that supplied the listing, including when a tile mounts detached.
	pub host:       HostId,
	/// Full absolute path on the block's host.
	pub path:       PathBuf,
	/// Relative path inside the backend's active root (for tree/column lookups).
	pub rel:        Vec<u8>,
	/// Display name (lossy UTF-8).
	pub name:       String,
	/// Raw name bytes (for natural sorting).
	pub raw:        Vec<u8>,
	/// Folder, file, symlink, or other.
	pub kind:       EntryKind,
	/// Flags (`HIDDEN`, `IGNORED`, `EXEC`, `META`).
	pub flags:      Flags,
	/// File size in bytes (`0` for folders or when `!has_meta`).
	pub size:       u64,
	/// Modification timestamp in Unix seconds (`0` when `!has_meta`).
	pub mtime:      i64,
	/// POSIX permission mode bits (`0` when unavailable).
	pub mode:       u32,
	/// Git working-tree status (own for files, aggregate for folders).
	pub status:     GitStatus,
	/// Whether `size`/`mtime`/`mode` came from stat metadata.
	pub has_meta:   bool,
	/// Human-readable Finder-style kind label (e.g. `"Rust Source"`, `"PNG
	/// Image"`).
	pub kind_label: &'static str,
	/// Coarse kind category used for Group By Kind.
	pub kind_group: &'static str,
	/// Known identity of the file, shared by its kind column and thumbnail.
	pub file_type:  Option<FileType>,
	/// Material file icon for this entry.
	pub icon:       Icon,
}

impl EntryItem {
	/// The localized kind shown in the listing and previews.
	pub fn display_kind(&self) -> Cow<'static, str> {
		match self.kind_label {
			"Folder Alias" => tr!("files_carly.explorer.folder_alias"),
			"Folder" => tr!("files_carly.files_phone_acts.folder"),
			"Special File" => tr!("files_carly.explorer.special_file"),
			"Plain Text" => tr!("files_carly.explorer.plain_text"),
			"Executable" => tr!("files_carly.explorer.executable"),
			"Symbolic Link" => tr!("files_carly.explorer.symbolic_link"),
			"Document" => tr!("files_carly.explorer.document"),
			label => Cow::Borrowed(label),
		}
	}

	/// Matches a prepared search key against the filename and both kind names.
	pub(super) fn matches_filter(&self, needle: &str) -> bool {
		use stencil_i18n::search_key;

		search_key(&self.name).contains(needle) || search_key(self.kind_label).contains(needle) || {
			let label = self.display_kind();
			label != self.kind_label && search_key(&label).contains(needle)
		}
	}

	/// Builds an entry from a `Tree` node under `root`.
	pub fn from_tree(host: HostId, root: &Path, tree: &Tree, ix: NodeIx) -> Self {
		let rel = tree.rel(ix);
		let raw = tree.name(ix).to_vec();
		let name = String::from_utf8_lossy(&raw).into_owned();
		let kind = tree.kind(ix);
		let flags = tree.flags(ix);
		let has_meta = tree.has_meta(ix);
		let size = tree.size(ix);
		let mtime = tree.mtime(ix);
		let mode = tree.mode(ix);
		let status = if kind.is_dir() {
			tree.aggregate(ix)
		} else {
			tree.status(ix)
		};
		let path = stencil_files::proto::join(root, &rel);
		let exec = flags.has(Flags::EXEC);
		let (kind_label, kind_group, file_type) = classify_kind(&raw, kind, exec);
		let icon = entry_icon(&name, kind.is_dir(), exec);
		Self {
			host,
			path,
			rel,
			name,
			raw,
			kind,
			flags,
			size,
			mtime,
			mode,
			status,
			has_meta,
			kind_label,
			kind_group,
			file_type,
			icon,
		}
	}

	/// Whether this entry is a folder (including symlinks to folders).
	pub const fn is_dir(&self) -> bool {
		self.kind.is_dir()
	}

	/// Whether this entry is a symlink.
	pub const fn is_link(&self) -> bool {
		self.kind.is_link()
	}

	/// Whether this entry is a dotfile.
	pub const fn is_hidden(&self) -> bool {
		self.flags.has(Flags::HIDDEN)
	}

	/// Whether this entry is git-ignored.
	pub const fn is_ignored(&self) -> bool {
		self.flags.has(Flags::IGNORED)
	}

	/// Whether the media service can produce a picture for this entry.
	pub fn is_thumbnailable(&self) -> bool {
		self.file_type.is_some_and(stencil_av::thumbnail::supports)
	}
}

/// A material icon for an entry name.
pub fn entry_icon(name: &str, dir: bool, exec: bool) -> Icon {
	let entry = if dir {
		IconEntry::Folder { open: false }
	} else {
		IconEntry::File { exec }
	};
	Icon::from(stencil_icons::Icon::for_entry(name, entry))
}

/// The Finder-style kind label, its group and the identity of a known file.
pub fn classify_kind(
	raw: &[u8],
	kind: EntryKind,
	exec: bool,
) -> (&'static str, &'static str, Option<FileType>) {
	if kind.is_dir() {
		return if kind == EntryKind::SymlinkDir {
			("Folder Alias", "Folders", None)
		} else {
			("Folder", "Folders", None)
		};
	}
	if kind == EntryKind::Other {
		return ("Special File", "Other", None);
	}
	if let Some(file) = FileType::from_name(raw) {
		let group = match file.class() {
			Class::Image => "Images",
			Class::Audio => "Audio",
			Class::Video => "Video",
			Class::Document | Class::Text | Class::Presentation | Class::Diagram => "Documents",
			Class::Table | Class::Database | Class::Data => "Data",
			Class::Code => "Source Code",
			Class::Script | Class::Executable => "Scripts",
			Class::Config => "Config",
			Class::Archive => "Archives",
			Class::Model => "3D Models",
			Class::Font => "Fonts",
		};
		(file.label(), group, Some(file))
	} else if exec {
		("Executable", "Scripts", None)
	} else if kind == EntryKind::SymlinkFile {
		("Symbolic Link", "Other", None)
	} else {
		("Document", "Other", None)
	}
}

pub(super) fn status_label(value: GitStatus) -> Cow<'static, str> {
	match value {
		GitStatus::Modified => tr!("files_carly.explorer.modified"),
		GitStatus::Staged => tr!("files_carly.explorer.staged"),
		GitStatus::Untracked => tr!("files_carly.explorer.untracked"),
		GitStatus::Conflicted => tr!("files_carly.explorer.conflicted"),
		GitStatus::Clean => tr!("files_carly.explorer.clean"),
	}
}

/// Sorts `items` according to `sort`, `descending`, and `folders_first`.
pub fn sort_entries(items: &mut [EntryItem], sort: SortKey, descending: bool, folders_first: bool) {
	items.sort_by(|a, b| {
		if folders_first {
			match (a.is_dir(), b.is_dir()) {
				(true, false) => return Ordering::Less,
				(false, true) => return Ordering::Greater,
				_ => {},
			}
		}
		let primary = match sort {
			SortKey::Name => natural_sort::order(false, &a.raw, false, &b.raw),
			SortKey::Modified => a.mtime.cmp(&b.mtime),
			SortKey::Size => a.size.cmp(&b.size),
			SortKey::Kind => a.kind_label.cmp(b.kind_label),
			SortKey::Status => status_rank(a.status).cmp(&status_rank(b.status)),
		};
		let ord = if descending {
			primary.reverse()
		} else {
			primary
		};
		if ord != Ordering::Equal {
			ord
		} else {
			natural_sort::order(a.is_dir(), &a.raw, b.is_dir(), &b.raw)
		}
	});
}

/// Sort rank for git statuses (most urgent first when ascending).
const fn status_rank(s: GitStatus) -> u8 {
	match s {
		GitStatus::Conflicted => 0,
		GitStatus::Modified => 1,
		GitStatus::Staged => 2,
		GitStatus::Untracked => 3,
		GitStatus::Clean => 4,
	}
}

/// A grouped slice of indices into the sorted entries list.
#[derive(Clone, Debug)]
pub struct EntryGroup {
	/// Section header title (empty when `GroupBy::None`).
	pub title:   String,
	/// Indices into `entries`.
	pub indices: Vec<usize>,
}

/// Groups already-sorted `entries` according to `group`.
pub fn group_entries(entries: &[EntryItem], group: GroupBy, now_secs: i64) -> Vec<EntryGroup> {
	if group == GroupBy::None {
		return vec![EntryGroup { title: String::new(), indices: (0..entries.len()).collect() }];
	}
	let mut groups: Vec<(u8, &str, Vec<usize>)> = Vec::new();
	for (i, item) in entries.iter().enumerate() {
		let (rank, label) = match group {
			GroupBy::None => (0, ""),
			GroupBy::Kind => (u8::from(!item.is_dir()), item.kind_group),
			GroupBy::Date => (date_bucket(item.mtime, item.has_meta, now_secs), ""),
			GroupBy::Status => (status_rank(item.status), ""),
		};
		if let Some(slot) = groups
			.iter_mut()
			.find(|(r, l, _)| (*r, *l) == (rank, label))
		{
			slot.2.push(i);
		} else {
			groups.push((rank, label, vec![i]));
		}
	}
	groups.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
	groups
		.into_iter()
		.map(|(rank, label, indices)| {
			let title = match group {
				GroupBy::None => Cow::Borrowed(""),
				GroupBy::Kind => kind_group_label(label),
				GroupBy::Date => date_label(rank),
				GroupBy::Status => status_label(entries[indices[0]].status),
			};
			EntryGroup { title: title.into_owned(), indices }
		})
		.collect()
}

fn kind_group_label(label: &str) -> Cow<'_, str> {
	match label {
		"Folders" => tr!("files_carly.explorer.folders"),
		"Other" => tr!("files_carly.explorer.other"),
		"Images" => tr!("files_carly.explorer.images"),
		"Audio" => tr!("files_carly.explorer.audio"),
		"Video" => tr!("files_carly.explorer.video"),
		"Documents" => tr!("files_carly.explorer.documents"),
		"Data" => tr!("files_carly.explorer.data"),
		"Source Code" => tr!("files_carly.explorer.source_code"),
		"Scripts" => tr!("files_carly.explorer.scripts"),
		"Config" => tr!("files_carly.explorer.config"),
		"Archives" => tr!("files_carly.explorer.archives"),
		"3D Models" => tr!("files_carly.explorer.3d_models"),
		"Fonts" => tr!("files_carly.explorer.fonts"),
		_ => Cow::Borrowed(label),
	}
}

/// Relative date section bucket for Group By Date.
fn date_bucket(mtime: i64, has_meta: bool, now_secs: i64) -> u8 {
	if !has_meta || mtime == 0 {
		return 6;
	}
	let age = now_secs.saturating_sub(mtime);
	if age < 86_400 {
		0
	} else if age < 2 * 86_400 {
		1
	} else if age < 7 * 86_400 {
		2
	} else if age < 30 * 86_400 {
		3
	} else if age < 365 * 86_400 {
		4
	} else {
		5
	}
}

fn date_label(bucket: u8) -> Cow<'static, str> {
	match bucket {
		0 => tr!("files_carly.explorer.today"),
		1 => tr!("files_carly.explorer.yesterday"),
		2 => tr!("files_carly.explorer.previous_7_days"),
		3 => tr!("files_carly.explorer.previous_30_days"),
		4 => tr!("files_carly.explorer.this_year"),
		5 => tr!("files_carly.explorer.earlier"),
		_ => tr!("files_carly.explorer.unknown_date"),
	}
}

/// Formats a byte count cleanly for Finder/Explorer columns (`14.2 KB`, `3.1
/// MB`).
pub fn format_size(bytes: u64) -> String {
	stencil_editor::human_size(bytes)
}

/// Formats a Unix-second modification timestamp in Finder style (relative for
/// recent times, concise date for older ones).
pub fn format_mtime(mtime: i64, has_meta: bool, now_secs: i64) -> String {
	if !has_meta || mtime == 0 {
		return String::from("—");
	}
	let Ok(ts) = Timestamp::from_second(mtime) else {
		return String::from("—");
	};
	let zdt = ts.to_zoned(TimeZone::system());
	let age = now_secs.saturating_sub(mtime);
	if (0..2 * 86_400).contains(&age) {
		let now_zdt = Timestamp::from_second(now_secs)
			.ok()
			.map(|t| t.to_zoned(TimeZone::system()));
		let time = format!("{:02}:{:02}", zdt.hour(), zdt.minute());
		if age < 86_400 && now_zdt.as_ref().is_some_and(|n| n.date() == zdt.date()) {
			return tr!("files_carly.explorer.today_time", time = time.as_str());
		}
		return tr!("files_carly.explorer.yesterday_time", time = time.as_str());
	}
	let month = match zdt.month() {
		1 => tr!("files_carly.explorer.month_jan"),
		2 => tr!("files_carly.explorer.month_feb"),
		3 => tr!("files_carly.explorer.month_mar"),
		4 => tr!("files_carly.explorer.month_apr"),
		5 => tr!("files_carly.explorer.month_may"),
		6 => tr!("files_carly.explorer.month_jun"),
		7 => tr!("files_carly.explorer.month_jul"),
		8 => tr!("files_carly.explorer.month_aug"),
		9 => tr!("files_carly.explorer.month_sep"),
		10 => tr!("files_carly.explorer.month_oct"),
		11 => tr!("files_carly.explorer.month_nov"),
		12 => tr!("files_carly.explorer.month_dec"),
		_ => Cow::Borrowed("?"),
	};
	tr!("files_carly.explorer.date", month = month.as_ref(), day = zdt.day(), year = zdt.year())
}

/// Formats POSIX mode bits into `rwxr-xr-x` (empty if `mode == 0`).
pub fn format_mode(mode: u32, is_dir: bool, is_link: bool) -> String {
	if mode == 0 {
		return String::new();
	}
	let prefix = if is_link {
		'l'
	} else if is_dir {
		'd'
	} else {
		'-'
	};
	let mut out = String::with_capacity(10);
	out.push(prefix);
	for shift in [6, 3, 0] {
		let bits = (mode >> shift) & 0o7;
		out.push(if bits & 4 != 0 { 'r' } else { '-' });
		out.push(if bits & 2 != 0 { 'w' } else { '-' });
		out.push(if bits & 1 != 0 { 'x' } else { '-' });
	}
	out
}

/// Short git status badge text and CSS tone class.
pub const fn git_badge(status: GitStatus) -> Option<(&'static str, &'static str)> {
	match status {
		GitStatus::Clean => None,
		GitStatus::Modified => Some(("M", "st-mod")),
		GitStatus::Staged => Some(("A", "st-stg")),
		GitStatus::Untracked => Some(("U", "st-unt")),
		GitStatus::Conflicted => Some(("!", "st-con")),
	}
}

/// One segment of the breadcrumb bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Crumb {
	/// Display label.
	pub label: String,
	/// Full path this crumb navigates to.
	pub path:  PathBuf,
}

/// Splits `dir` into clickable breadcrumb segments (collapsing the home prefix
/// to `~` when on this machine).
pub fn breadcrumbs(dir: &Path, home: Option<&Path>) -> Vec<Crumb> {
	let mut out = Vec::new();
	if let Some(home) = home
		&& let Ok(rest) = dir.strip_prefix(home)
	{
		out.push(Crumb { label: String::from("~"), path: home.to_path_buf() });
		let mut acc = home.to_path_buf();
		for comp in rest.components() {
			if let Component::Normal(seg) = comp {
				acc.push(seg);
				out.push(Crumb { label: seg.to_string_lossy().into_owned(), path: acc.clone() });
			}
		}
		return out;
	}
	let mut acc = PathBuf::new();
	for comp in dir.components() {
		match comp {
			Component::Prefix(p) => {
				acc.push(p.as_os_str());
				out.push(Crumb {
					label: p.as_os_str().to_string_lossy().into_owned(),
					path:  acc.clone(),
				});
			},
			Component::RootDir => {
				acc.push(comp.as_os_str());
				if out.is_empty() {
					out.push(Crumb { label: String::from("/"), path: acc.clone() });
				}
			},
			Component::Normal(seg) => {
				acc.push(seg);
				out.push(Crumb { label: seg.to_string_lossy().into_owned(), path: acc.clone() });
			},
			Component::CurDir | Component::ParentDir => {},
		}
	}
	if out.is_empty() {
		out.push(Crumb { label: dir.display().to_string(), path: dir.to_path_buf() });
	}
	out
}

/// Computes the ancestor base root for Miller Columns mode: uses `repo` if
/// `dir` lies inside it, else `home` if inside it, else the filesystem root.
pub fn columns_base<'a>(dir: &'a Path, repo: Option<&'a Path>, home: Option<&'a Path>) -> &'a Path {
	repo
		.filter(|root| dir.starts_with(root))
		.or_else(|| home.filter(|root| dir.starts_with(root)))
		.unwrap_or_else(|| dir.ancestors().last().unwrap_or(dir))
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::session::hosts;

	#[test]
	fn kind_uses_raw_names_but_does_not_type_directories_or_special_files_by_suffix() {
		let name = b"\xff.PNG";
		assert_eq!(
			classify_kind(name, EntryKind::SymlinkFile, false),
			("PNG Image", "Images", Some(FileType::Png))
		);
		assert_eq!(
			classify_kind(name, EntryKind::SymlinkDir, false),
			("Folder Alias", "Folders", None)
		);
		assert_eq!(classify_kind(name, EntryKind::Other, true), ("Special File", "Other", None));
	}

	#[test]
	fn breadcrumbs_collapse_home_prefix() {
		let home = Path::new("/Users/alice");
		let crumbs = breadcrumbs(Path::new("/Users/alice/work/tern"), Some(home));
		let labels: Vec<_> = crumbs.iter().map(|c| c.label.as_str()).collect();
		assert_eq!(labels, ["~", "work", "tern"]);
		assert_eq!(crumbs[0].path, PathBuf::from("/Users/alice"));
		assert_eq!(crumbs[2].path, PathBuf::from("/Users/alice/work/tern"));
	}

	#[test]
	fn sort_and_group_respect_folders_first_and_descending() {
		let mk = |name: &str, dir: bool, size: u64, mtime: i64| EntryItem {
			host: hosts::LOCAL,
			path: PathBuf::from(format!("/{name}")),
			rel: name.as_bytes().to_vec(),
			name: name.to_owned(),
			raw: name.as_bytes().to_vec(),
			kind: if dir { EntryKind::Dir } else { EntryKind::File },
			flags: Flags(Flags::META),
			size,
			mtime,
			mode: 0o644,
			status: GitStatus::Clean,
			has_meta: true,
			kind_label: if dir { "Folder" } else { "Rust Source" },
			kind_group: if dir { "Folders" } else { "Source Code" },
			file_type: (!dir).then_some(FileType::Rust),
			icon: Icon::File,
		};
		let mut items =
			vec![mk("b.rs", false, 100, 10), mk("alpha", true, 0, 5), mk("a.rs", false, 500, 20)];
		sort_entries(&mut items, SortKey::Size, true, true);
		let names: Vec<_> = items.iter().map(|i| i.name.as_str()).collect();
		assert_eq!(names, ["alpha", "a.rs", "b.rs"]);

		let groups = stencil_i18n::with_locale(stencil_i18n::Locale::EN, || {
			group_entries(&items, GroupBy::Kind, 1_000_000)
		});
		assert_eq!(groups.len(), 2);
		assert_eq!(groups[0].title, "Folders");
		assert_eq!(groups[1].title, "Source Code");
	}

	#[test]
	fn turkish_filter_finds_filename_and_kind() {
		let name = "IŞIK ÇİZİMİ";
		let entry = EntryItem {
			host:       hosts::LOCAL,
			path:       PathBuf::from(name),
			rel:        name.as_bytes().to_vec(),
			name:       name.into(),
			raw:        name.as_bytes().to_vec(),
			kind:       EntryKind::Dir,
			flags:      Flags::default(),
			size:       0,
			mtime:      0,
			mode:       0,
			status:     GitStatus::Clean,
			has_meta:   false,
			kind_label: "Folder",
			kind_group: "Folders",
			file_type:  None,
			icon:       Icon::Folder,
		};
		stencil_i18n::with_locale(stencil_i18n::Locale::parse("tr-TR").unwrap(), || {
			for query in ["ışık çizimi", "IŞIK ÇİZİMİ", "klasör", "folder"] {
				assert!(entry.matches_filter(&stencil_i18n::search_key(query)), "{query}");
			}
			assert!(!entry.matches_filter(&stencil_i18n::search_key("belge")));
		});
	}
}
