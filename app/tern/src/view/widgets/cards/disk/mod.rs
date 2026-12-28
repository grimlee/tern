//! The Disk widget's card: the volume holding home in full, then the rest.
//!
//! - The head names the volume (`Macintosh HD`) with its file system and medium
//!   under it, and a button that opens it in the file manager.
//! - The space left is the headline, the share used beside it, over a gauge of
//!   the space used (tinted as the bar's meter tints) and the used and total
//!   sizes.
//! - Activity: the disk's read and write rates now and over the last [`SPAN`]
//!   seconds, on one graph scaled to their peak.
//! - Other volumes: every volume a person mounted (external drives, disk
//!   images; never the system's own), each with a small gauge and its free
//!   space; a click opens it.
//! - The foot names the volumes that share home's space (an APFS container's
//!   other volumes, which report the same free space) or where home is mounted,
//!   and on macOS opens the system's storage settings.
//!
//! The bar's sample carries only home's used and total bytes, so the card
//! lists volumes and measures rates itself on a thread of its own
//! ([`sampler`]) that lives while the card shows. Until its first turn
//! lands the card shows the bar's figures, or the volumes the last card
//! listed. `widgets fixture` shows [`fixture`] and starts nothing.
//!
//! For a remote host it runs no sampler: it shows the host's home figures
//! from the bar's sample, names the host under them, and hides the activity,
//! this machine's volumes and the buttons opening them or its settings.
//!
//! Styles: `styles/cards/disk.css` (`.wgc-disk-*`).

#[cfg(desktop)]
mod sampler;

use std::{collections::VecDeque, path::PathBuf};

#[cfg(desktop)]
use parking_lot::Mutex;
use stencil_i18n::tr;
use stencil_math::{DSize, DVec2};
use stencil_ui::{Document, Event, NodeId, ui};
use tern_icons::Icon;

use super::{Card, Cx};
use crate::view::procs::units;

/// Rate samples the activity graph spans, one a second.
const SPAN: usize = 60;
/// The activity graph's box (px): the card's inner width, and its height.
const SPARK: DSize = DSize::new(288.0, 32.0);
/// The activity graph's least scale (bytes/s): an idle disk draws flat
/// along the floor rather than its noise blown up.
const FLOOR: u64 = 1 << 20;
/// Other volumes listed at most.
const MOST: usize = 6;
/// Shares of a volume used past which its gauge warns, then alarms (the
/// bar's meter's).
const LEVELS: (f64, f64) = (0.85, 0.95);
/// The system's storage settings (macOS).
const STORAGE_SETTINGS: &str = "x-apple.systempreferences:com.apple.settings.Storage";

/// The volumes the last sampler listed, so a card showing again names them
/// at once.
#[cfg(desktop)]
static LAST: Mutex<Option<Turn>> = Mutex::new(None);

/// The Disk widget's card.
pub fn card() -> Box<dyn Card> {
	Box::new(DiskCard::default())
}

/// What a volume is stored on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Medium {
	/// Flash.
	Ssd,
	/// Spinning platters.
	Hdd,
	/// Not told.
	#[default]
	Unknown,
}

/// A mounted volume.
#[derive(Clone, Debug, Default, PartialEq)]
struct Volume {
	/// Its name (`Macintosh HD`; on Linux its mount point's last part).
	name:      String,
	/// Where it is mounted.
	mount:     PathBuf,
	/// Its file system as the OS names it (`apfs`, `exfat`).
	fs:        String,
	/// What it is stored on.
	medium:    Medium,
	/// Its size in bytes.
	total:     u64,
	/// Bytes free for files (on macOS counting purgeable space, as Finder
	/// does).
	free:      u64,
	/// Ejectable (an external drive, a card).
	removable: bool,
	/// Mounted read-only.
	read_only: bool,
}

/// One turn of the sampler.
#[derive(Clone, Debug, Default, PartialEq)]
struct Turn {
	/// The volume holding home.
	home:   Option<Volume>,
	/// The other volumes a person mounted, by name.
	others: Vec<Volume>,
	/// The names of the volumes sharing home's space.
	shared: Vec<String>,
	/// Home's disk's read and write bytes per second since the previous
	/// turn (none on the first).
	rates:  Option<[u64; 2]>,
}

/// The open card owns the sampler, its latest volume list and the graph
/// history.
#[derive(Default)]
struct DiskCard {
	turn:    Option<Turn>,
	history: VecDeque<[u64; 2]>,
	/// The bar's home figures (used, total) before a listing or on a remote
	/// host.
	bar:     Option<(u64, u64)>,
	/// Fixed data stands in.
	fixed:   bool,
	/// The remote host the meters show, by name (`None`: this machine).
	remote:  Option<String>,
	/// The sampler, while the card shows live data.
	#[cfg(desktop)]
	sampler: Option<sampler::Sampler>,
}

impl DiskCard {
	/// Keep every rate in order, but publish only the newest volume list.
	#[cfg(desktop)]
	fn sample(&mut self, wake: &stencil_thread::Wake) -> bool {
		let mut started = false;
		if self.sampler.is_none() {
			self.sampler = sampler::Sampler::start(wake.clone());
			started = self.sampler.is_some();
			if self.turn.is_none()
				&& let Some(last) = LAST.lock().clone()
			{
				self.turn = Some(Turn { rates: None, ..last });
				started = true;
			}
		}
		let Some(sampler) = &self.sampler else {
			return started;
		};
		let mut latest = None;
		for turn in sampler.turns.try_iter() {
			if let Some(rates) = turn.rates {
				if self.history.len() == SPAN {
					self.history.pop_front();
				}
				self.history.push_back(rates);
			}
			latest = Some(turn);
		}
		let Some(turn) = latest else {
			return started;
		};
		*LAST.lock() = Some(turn.clone());
		self.turn = Some(turn);
		true
	}

	/// Whether anything measures the disk's activity.
	const fn measured(&self) -> bool {
		#[cfg(desktop)]
		if self.sampler.is_some() {
			return true;
		}
		self.fixed
	}
}

impl Card for DiskCard {
	fn read(&mut self, cx: &Cx<'_>) -> bool {
		let feeds = &cx.app.widgets.feeds;
		let fixed = feeds.fixed();
		let remote = if fixed {
			None
		} else {
			super::super::feeds::remote(cx.app)
		};
		let mut changed = self.fixed != fixed || self.remote.as_deref() != remote;
		if changed {
			self.fixed = fixed;
			self.remote = remote.map(str::to_owned);
			#[cfg(desktop)]
			{
				self.sampler = None;
			}
			if fixed {
				let (turn, history) = fixture();
				self.turn = Some(turn);
				self.history = history.into();
			} else {
				self.turn = None;
				self.history.clear();
			}
		}
		#[cfg(desktop)]
		if !fixed && remote.is_none() {
			changed |= self.sample(feeds.wake());
		}
		let bar = feeds.latest().map(|v| (v.disk_used, v.disk_total));
		changed |= bar != self.bar && self.turn.as_ref().is_none_or(|t| t.home.is_none());
		self.bar = bar;
		changed
	}

	fn paint(&mut self, doc: &mut Document, body: NodeId) {
		let turn = self.turn.as_ref();
		let home = turn.and_then(|t| t.home.as_ref());
		let (used, total) = home.map_or_else(
			|| self.bar.unwrap_or_default(),
			|h| (h.total.saturating_sub(h.free), h.total),
		);
		let usage = share(used, total);
		let free = units::size(total.saturating_sub(used));
		let (num, unit) = free.split_once(' ').unwrap_or((&free, ""));
		let name = home.map_or_else(
			|| tr!("widgets.disk.home_volume"),
			|h| std::borrow::Cow::Borrowed(h.name.as_str()),
		);
		let sub = self
			.remote
			.clone()
			.unwrap_or_else(|| home.map_or_default(describe));
		let open_label = stencil_platform::in_file_manager_label(&tr!("widgets.disk.show"));
		let mount = home.map(|h| h.mount.clone());
		let settings = cfg!(target_os = "macos") && self.remote.is_none();
		let activity = self.measured();
		let (paths, peak) = spark(&self.history);
		let rates = self.history.back();
		let others = turn.map_or(&[][..], |t| t.others.as_slice());
		let shared = turn.map_or(&[][..], |t| t.shared.as_slice());
		let names = list(shared);
		let title = if !shared.is_empty() {
			Some(tr!("widgets.disk.shares_space_with", value = stencil_i18n::Arg::display(&names)))
		} else {
			home.map(|h| {
				tr!("widgets.disk.mounted_at", value = stencil_i18n::Arg::display(&(h.mount.display())))
			})
		};
		ui!(patch doc, body =>
			<div>
				<div class="wgc-head">
					<span class="wgc-ico" aria-hidden="true"><i:cylinder/></span>
					<div class="wgc-name">
						<span class="wgc-title">{name}</span>
						<span class="wgc-sub" hidden={sub.is_empty()}>{sub}</span>
					</div>
					<div class="wgc-tools">
						if let Some(path) = mount {
							<button class="wgc-act" aria-label={&open_label} title={&open_label} data-mount={path.to_string_lossy()}
								on:click={move |doc, ev| open_volume(doc, ev, &path)}><i:folder-open/></button>
						}
					</div>
				</div>
				if total > 0 {
					<div class="wgc-hero">
						<span class="wgc-num">{num}</span>
						<span class="wgc-unit">{tr!("widgets.disk.free_2", unit = stencil_i18n::Arg::display(&unit))}</span>
						<span class="wgc-cap">{tr!("widgets.disk.used_2", value = format!("{:.0}", usage * 100.0))}</span>
					</div>
					<div class="wgc-disk-gauge">
						<div class="wgc-meter" data-level={level(usage)}>
							<span class="wgc-fill" style:--v={fill_share(usage)}/>
						</div>
						<div class="wgc-disk-legend">
							<span><span class="wgc-disk-n">{units::size(used)}</span>{tr!("widgets.disk.used")}</span>
							<span><span class="wgc-disk-n">{units::size(total)}</span>{tr!("widgets.disk.total")}</span>
						</div>
					</div>
				} else {
					<div class="wgc-empty">{if activity || self.remote.is_some() {
						tr!("widgets.disk.reading_volumes")
					} else {
						tr!("widgets.disk.no_volumes")
					}}</div>
				}
				if activity {
					<div class="wgc-sec wgc-disk-io">
						<div class="wgc-sh">
							<span>{tr!("widgets.disk.activity")}</span>
							<span class="wgc-disk-peak">
								if paths[1].is_empty() {
									{tr!("widgets.disk.measuring")}
								} else {
									{tr!("widgets.disk.peak_s", value = stencil_i18n::Arg::display(&(units::size(peak))))}
								}
							</span>
						</div>
						<div class="wgc-disk-rates">
							<span class="wgc-disk-rate" data-io="read"><span class="wgc-disk-key"/>{tr!("widgets.disk.read")}<span class="wgc-v">{rate(rates.map(|r| r[0]))}</span></span>
							<span class="wgc-disk-rate" data-io="write"><span class="wgc-disk-key"/>{tr!("widgets.disk.write")}<span class="wgc-v">{rate(rates.map(|r| r[1]))}</span></span>
						</div>
						<svg class="wgc-spark wgc-disk-spark" viewBox={format!("0 0 {} {}", SPARK.w, SPARK.h)} aria-hidden="true">
							<path class="wgc-disk-area" d={&paths[0]} fill="currentColor" fill-opacity="0.14" stroke="none"/>
							<path class="wgc-disk-rline" d={&paths[1]} fill="none" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round"/>
							<path class="wgc-disk-wline" d={&paths[2]} fill="none" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round"/>
						</svg>
					</div>
				}
				if !others.is_empty() {
					<div class="wgc-sec wgc-disk-vols">
						<div class="wgc-sh"><span>{tr!("widgets.disk.other_volumes")}</span><span>{tr!("widgets.disk.free")}</span></div>
						<div class="wgc-disk-list">
							for (v, path, used) in others.iter().take(MOST).map(|v| (v, v.mount.clone(), share(v.total.saturating_sub(v.free), v.total))), key = v.mount.clone() {
								<div class="wgc-disk-vol" role="button"
									aria-label={tr!("widgets.disk.open_2", value = stencil_i18n::Arg::display(&v.name))}
									title={v.title()} on:click={move |doc, ev| open_volume(doc, ev, &path)}>
									<span class="wgc-disk-vico" aria-hidden="true"><i:{if v.read_only { Icon::Box } else { Icon::Cylinder }}/></span>
									<span class="wgc-disk-vname">{&v.name}</span>
									if v.read_only || v.removable {
										<span class="wgc-disk-tag">{if v.read_only { tr!("widgets.disk.read_only") } else { tr!("widgets.disk.external") }}</span>
									}
									<span class="wgc-meter wgc-disk-vbar" data-level={if v.read_only { None } else { level(used) }}>
										<span class="wgc-fill" style:--v={fill_share(used)}/>
									</span>
									<span class="wgc-v">{units::size(v.free)}</span>
								</div>
							}
						</div>
					</div>
				}
				if settings || title.is_some() {
					<div class="wgc-foot">
						<span class="wgc-hint" title={title}>
							if !shared.is_empty() {
								{tr!("widgets.disk.shared_with")}" "<span class="wgc-disk-names">{names}</span>
							} else if let Some(h) = home {
								{tr!("widgets.disk.mount_point")}" "<span class="wgc-disk-path">{h.mount.to_string_lossy()}</span>
							}
						</span>
						if settings {
							<button class="wgc-btn" title={tr!("widgets.disk.open_storage_in_system_settings")}
								on:click={|doc, ev| {
									ev.stop();
									crate::view::defer(doc, |app| {
										app.system.open_url(STORAGE_SETTINGS);
									});
								}}><i:gear/>{tr!("widgets.disk.storage_settings")}</button>
						}
					</div>
				}
			</div>
		);
	}
}

impl Volume {
	fn title(&self) -> String {
		tr!(
			"widgets.disk.free_of",
			value1 = stencil_i18n::Arg::display(&self.name),
			value2 = stencil_i18n::Arg::display(&(units::size(self.free))),
			value3 = stencil_i18n::Arg::display(&(units::size(self.total))),
			value4 = stencil_i18n::Arg::display(&(self.mount.display())),
		)
	}
}

fn open_volume(doc: &mut Document, ev: &mut Event, path: &std::path::Path) {
	ev.stop();
	let mount = path.to_owned();
	crate::view::defer(doc, move |app| {
		app.system.open_path(mount);
	});
}

fn rate(bytes: Option<u64>) -> String {
	bytes.map_or_else(
		|| String::from("–"),
		|r| tr!("widgets.disk.s", value = stencil_i18n::Arg::display(&(units::size(r)))),
	)
}

fn level(share: f64) -> Option<&'static str> {
	if share >= LEVELS.1 {
		Some("bad")
	} else if share >= LEVELS.0 {
		Some("warn")
	} else {
		None
	}
}

/// A gauge's fill share (`--v`, 0–1) for `share`.
const fn fill_share(share: f64) -> f32 {
	#[expect(clippy::cast_possible_truncation, reason = "a share to draw")]
	let v = share as f32;
	v
}

/// `part` of `whole`, 0–1.
fn share(part: u64, whole: u64) -> f64 {
	if whole == 0 {
		return 0.0;
	}
	#[expect(clippy::cast_precision_loss, reason = "a share to show")]
	let share = (part as f64 / whole as f64).clamp(0.0, 1.0);
	share
}

/// A volume's file system and medium, as people call them (`APFS · SSD`).
fn describe(v: &Volume) -> String {
	let fs = match v.fs.to_ascii_lowercase().as_str() {
		"apfs" => "APFS",
		"hfs" => "Mac OS Extended",
		"exfat" => "ExFAT",
		"msdos" | "vfat" | "fat32" => "MS-DOS (FAT)",
		"ntfs" => "NTFS",
		"btrfs" => "Btrfs",
		"zfs" => "ZFS",
		"xfs" => "XFS",
		"smbfs" => "SMB",
		"nfs" => "NFS",
		_ => v.fs.as_str(),
	};
	let medium = match v.medium {
		Medium::Ssd => Some(tr!("widgets.disk.ssd")),
		Medium::Hdd => Some(tr!("widgets.disk.hard_disk")),
		Medium::Unknown => None,
	};
	[Some(fs).filter(|f| !f.is_empty()), medium.as_deref()]
		.into_iter()
		.flatten()
		.collect::<Vec<_>>()
		.join(" · ")
}

/// `names` as a sentence lists them (`a`, `a and b`, `a, b and c`).
fn list(names: &[String]) -> String {
	match names {
		[] => String::new(),
		[one] => one.clone(),
		[rest @ .., last] => tr!(
			"widgets.disk.and",
			value = stencil_i18n::Arg::display(&(rest.join(", "))),
			last = stencil_i18n::Arg::display(&last),
		),
	}
}

/// The activity graph's paths (read area, read line, write line) and scale
/// for `history`, the newest sample on the right edge, [`SPAN`] across.
fn spark(history: &VecDeque<[u64; 2]>) -> ([String; 3], u64) {
	let peak = history.iter().flatten().copied().max().unwrap_or(0);
	if history.len() < 2 {
		return (Default::default(), peak);
	}
	let DSize { w, h } = SPARK;
	let n = history.len().min(SPAN);
	let scale = peak.max(FLOOR);
	let points = |k: usize| -> Vec<Option<DVec2>> {
		history
			.iter()
			.skip(history.len() - n)
			.enumerate()
			.map(|(i, r)| {
				let x = stencil_kit::meter::at(SPAN - n + i, SPAN);
				Some(DVec2::new(x, (1.0 + share(r[k], scale) * (h - 3.0)) / h))
			})
			.collect()
	};
	let (rline, area) = stencil_kit::meter::paths(&points(0), w, h, h);
	let (wline, _) = stencil_kit::meter::paths(&points(1), w, h, h);
	([area, rline, wline], peak)
}

/// The fixed volumes and rate history `widgets fixture` shows: home as the
/// bar's fixture has it (612 GB of 994 GB used), a work volume in its
/// space, an external drive, a nearly full archive disk and a mounted
/// installer image.
fn fixture() -> (Turn, Vec<[u64; 2]>) {
	const GB: u64 = 1 << 30;
	const MB: u64 = 1 << 20;
	let volume = |name: &str, mount: &str, fs: &str, medium, total, free| Volume {
		name: name.to_owned(),
		mount: PathBuf::from(mount),
		fs: fs.to_owned(),
		medium,
		total,
		free,
		removable: false,
		read_only: false,
	};
	let home = volume("Macintosh HD", "/", "apfs", Medium::Ssd, 994 * GB, 382 * GB);
	let others = vec![
		Volume {
			removable: true,
			..volume("Backup", "/Volumes/Backup", "exfat", Medium::Ssd, 1862 * GB, 1214 * GB)
		},
		Volume {
			removable: true,
			..volume(
				"Photo Archive",
				"/Volumes/Photo Archive",
				"hfs",
				Medium::Hdd,
				3726 * GB,
				141 * GB,
			)
		},
		Volume {
			read_only: true,
			..volume("Xcode 26.1", "/Volumes/Xcode 26.1", "hfs", Medium::Unknown, 11 * GB, 0)
		},
	];
	// A quiet disk with a build's burst: reads ramp up, then its writes.
	let peak = |i: u64, at: u64, width: u64, height: u64| {
		let d = i.abs_diff(at);
		if d < width {
			height * (width - d) / width
		} else {
			0
		}
	};
	let history = (0..SPAN as u64)
		.map(|i| {
			let read =
				3 * MB + (i * 7 % 11) * MB / 2 + peak(i, 22, 5, 46 * MB) + peak(i, 44, 3, 28 * MB);
			let write = MB + (i * 5 % 9) * MB / 3 + peak(i, 47, 6, 64 * MB);
			[read, write]
		})
		.collect();
	let turn = Turn { home: Some(home), others, shared: vec![String::from("Work")], rates: None };
	(turn, history)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn disk_card_lists_names_as_a_sentence() {
		let names = |n: &[&str]| n.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
		assert_eq!(list(&names(&["Work"])), "Work");
		assert_eq!(list(&names(&["Work", "Srv"])), "Work and Srv");
		assert_eq!(list(&names(&["A", "B", "C"])), "A, B and C");
	}
}
