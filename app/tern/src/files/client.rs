//! The window's side of file contents: [`Files`] keeps one link per host
//! (its daemon's file hub, or a hub in process when there is no daemon),
//! and the sync state of every file the window opened.
//!
//! The window's replica of a file (its rope, carets, undo) belongs to the
//! app; `Files` owns what keeps it in step with the hub: the OT client
//! (`stencil_textbuf::ot::Client`: the change in flight, the ones pending,
//! the version acknowledged) and whether the buffer matches the disk. The
//! app applies an edit to its replica at once and hands it to
//! [`Files::edit`]; everything the hub says arrives, after a wake, as
//! [`FileEvent`]s from [`Files::poll`], remote changes already transformed
//! over the window's pending ones so they apply to the replica as it is.
//!
//! A link that drops keeps editing: changes queue. When it is back, each
//! file resumes from the version the window last saw ([`Request::Resume`])
//! and re-sends what was not acknowledged; a link replaced by another (its
//! daemon restarted, a reattach) resumes the same way, and what the old one
//! still says is not heard. A hub that lost the buffer (it
//! restarted without a journal) opens the file afresh:
//! [`FileEvent::Reopened`] tells the app to keep its replica's text and,
//! when it held unsaved text the fresh one lacks, put it back on top
//! ([`super::diff::line_changes`]); nothing is overwritten silently.
//!
//! Save, revert and reopen wait until the window's own changes are
//! acknowledged, so the hub writes (or drops) exactly what the window has.
//!
//! A read of a file's bytes ([`Files::bytes`]) asks the hub for
//! [`READ_WINDOW`] at a time, the next once the last piece of the one before
//! came, and at most [`READS_IN_FLIGHT`] windows of a host's reads at once:
//! a hub sends what it is asked as fast as its disk reads it, and a host's
//! service ends a link whose replies queue past its budget (16 MiB), so a
//! large file read whole over a slow link took the link down.
//!
//! A binary document has no buffer at the hub: [`Files::watch`] follows its
//! file on disk instead ([`FileEvent::Watched`]), across dropped links, until
//! the document closes.
//!
//! [`Files::search`] finds text in a project on a host
//! ([`FileEvent::Found`] pieces); a window runs one search at a time.

use std::{
	collections::HashMap,
	ops::Range,
	path::{Path, PathBuf},
	sync::Arc,
};

use stencil_files::proto::path_string;
use stencil_textbuf::{ChangeSet, ot};
use stencil_thread::Wake;

#[cfg(native)]
use super::hub::{Access, Hub, Sink};
use super::wire::{
	DISK, Disk, DiskChange, Error, GitBases, LspDiagnostic, Meta, REPLACE, ReplaceError,
	ReplaceTarget, Reply, Request, SaveFailure, Stat as WireStat,
};
use crate::{
	daemon::client::Client,
	session::{file::FileRef, hosts::HostId},
};

/// What a link hands the window's [`Files`]: a hub reply, or news of the
/// link itself.
#[derive(Debug)]
pub enum Inbound {
	/// A reply of the host's hub.
	Reply(Reply),
	/// The link dropped; it is trying to come back (changes queue).
	Down,
	/// The link is back (after [`Inbound::Down`]).
	Up,
	/// The link is gone for good.
	Lost,
}

/// Where a link delivers what it hears (called on the link's thread).
pub type LinkSink = Arc<dyn Fn(Inbound) + Send + Sync>;

/// Who made a change the window receives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
	/// This window (an acknowledgement).
	Local,
	/// Another window.
	Remote,
	/// The file on disk (a reload, a revert, a reopen).
	Disk,
	/// A project-wide replace applied to an open buffer (undoable in open
	/// editors).
	Replace,
}

/// What the hubs said, for the app to apply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileEvent {
	/// Document `doc` opened (`first`), or its metadata changed (loading
	/// finished, Save As moved it, it reopened in another encoding).
	Meta {
		/// The document ([`Files::open`]'s ticket).
		doc:     u64,
		/// Everything about the file.
		meta:    Meta,
		/// The hub's version of its text.
		version: u64,
		/// The text's size in bytes (the file's while it loads), for
		/// progress.
		size:    u64,
		/// The answer to the open: the text follows as `Chunk`s.
		first:   bool,
	},
	/// A piece of `doc`'s text: it replaces the text from `offset` on (a
	/// load that restarted in another encoding sends offset 0 again).
	Chunk {
		/// The document.
		doc:    u64,
		/// Where it goes.
		offset: usize,
		/// The text (shares the in-process hub's leaves).
		text:   stencil_textbuf::Rope,
		/// How much of `total` is loaded.
		done:   u64,
		/// The size to load.
		total:  u64,
	},
	/// `doc`'s text is complete.
	Loaded {
		/// The document.
		doc: u64,
	},
	/// The hub lost `doc`'s buffer while the link was down and opened the
	/// file afresh; its text follows as `Chunk`s. The replica holds the
	/// user's text: keep it, and put it back over the fresh text when it
	/// was `dirty` and differs.
	Reopened {
		/// The document.
		doc:     u64,
		/// Everything about the file now.
		meta:    Meta,
		/// The fresh buffer's version.
		version: u64,
		/// Its size.
		size:    u64,
		/// The replica held text the disk did not: unsaved, or never sent.
		dirty:   bool,
	},
	/// Bytes [`Files::bytes`] or [`Files::thumbnail`] asked for.
	Bytes {
		/// The request.
		ticket: u64,
		/// Where they sit in the file or preview PNG.
		offset: u64,
		/// The bytes.
		bytes:  bytes::Bytes,
		/// The whole file's or PNG's size.
		size:   u64,
		/// The last piece.
		last:   bool,
	},
	/// What [`Files::stat`] asked.
	Stat {
		/// The request.
		ticket: u64,
		/// The path, canonical when it exists.
		path:   String,
		/// Its metadata.
		stat:   Result<WireStat, Error>,
	},
	/// What the file of `doc`, a document [`Files::watch`] follows, is on
	/// disk now: when the watch starts (again, after a dropped link) and
	/// after every change the hub's watcher sees.
	Watched {
		/// The document.
		doc:  u64,
		/// Its file's metadata.
		stat: Result<WireStat, Error>,
	},
	/// `doc` changed: apply `changes` to the replica and map carets through
	/// them (they are already transformed over the window's pending
	/// changes). An acknowledgement of the window's own change (`ack`)
	/// carries no changes.
	Edited {
		/// The document.
		doc:     u64,
		/// The change to apply.
		changes: ChangeSet,
		/// Whose it is.
		origin:  Origin,
		/// It acknowledges the window's own change.
		ack:     bool,
	},
	/// `doc` was written.
	Saved {
		/// The document.
		doc:   u64,
		/// The file as written.
		disk:  Disk,
		/// The replica matches the disk (nothing changed since).
		clean: bool,
	},
	/// Saving `doc` failed.
	SaveFailed {
		/// The document.
		doc:     u64,
		/// Why.
		failure: SaveFailure,
	},
	/// `doc`'s file changed outside: `Reloaded` after the `Edited` that
	/// brought the replica to the disk's text, `Modified` for the conflict
	/// bar, `Deleted` for the deleted bar, `Binary` when it holds binary
	/// content now (`doc` is closed: the file opens afresh, by range).
	Changed {
		/// The document.
		doc:   u64,
		/// The file now.
		disk:  Option<Disk>,
		/// What happened.
		kind:  DiskChange,
		/// The replica matches the disk.
		clean: bool,
	},
	/// The hub will not take changes to `doc` (the host lets this window
	/// only view): the block goes read-only.
	Refused {
		/// The document.
		doc:    u64,
		/// Why.
		reason: String,
	},
	/// `doc`'s stored versions in its repository (`None`: none); `staged`
	/// answers this window's [`Files::stage`].
	Git {
		/// The document.
		doc:    u64,
		/// The index and `HEAD` versions.
		bases:  Option<GitBases>,
		/// A stage ran: staged, or why not.
		staged: Option<Result<(), String>>,
	},
	/// Files search `ticket` ([`Files::search`]) found since its last
	/// piece; `done` ends it.
	Found {
		/// The search.
		ticket: u64,
		/// The folder searched (`files`' paths are below it), as its host
		/// spells it.
		root:   String,
		/// The files, with their matching lines.
		files:  Vec<stencil_files::search::File>,
		/// The search ended.
		done:   bool,
		/// It ended at a bound: the files are the first ones found.
		capped: bool,
	},
	/// Summary of a project-wide replace (`Files::replace`).
	Replaced {
		/// The replace request ticket.
		ticket:               u64,
		/// Number of files modified.
		files_changed:        u32,
		/// Total matches replaced.
		replacements:         u32,
		/// Open buffers updated via OT edits.
		open_buffers_updated: u32,
		/// Any per-file errors.
		errors:               Vec<ReplaceError>,
	},
	/// Answer to a format request (`Files::format`).
	Formatted {
		/// The format request ticket.
		ticket:    u64,
		/// Formatted text (`None` on failure).
		text:      Option<String>,
		/// Formatter name.
		formatter: String,
		/// Error message on failure.
		error:     Option<String>,
	},
	/// Ranked workspace symbols (`Files::workspace_symbols`).
	WorkspaceSymbols {
		/// The workspace symbols request ticket.
		ticket:  u64,
		/// Project root directory.
		root:    String,
		/// Matching symbols, best first.
		symbols: Vec<stencil_files::symbols::WorkspaceSymbol>,
		/// Indexing finished.
		done:    bool,
	},
	/// Request `ticket` failed (an open: the document is gone).
	Failed {
		/// The request.
		ticket: u64,
		/// Why ([`Error::Binary`]: read it with [`Files::bytes`]).
		error:  Error,
	},
	/// Answer to [`Files::lsp_request`] `ticket`.
	LspResponse {
		/// The request ticket.
		ticket:       u64,
		/// Whether the request succeeded.
		ok:           bool,
		/// JSON payload (or error message string when `!ok`).
		payload_json: String,
	},
	/// Answer to a read-only query by path.
	LspQueryResponse {
		/// The request ticket.
		ticket:       u64,
		/// Whether the request succeeded.
		ok:           bool,
		/// JSON result or an encoded error string.
		payload_json: String,
	},
	/// Diagnostics published by a language server for open document `doc`.
	LspDiagnostics {
		/// The document.
		doc:         u64,
		/// Diagnostics with UTF-8 byte ranges.
		diagnostics: Vec<LspDiagnostic>,
	},
	/// A disconnected host's reported server states are no longer current.
	LspDisconnected {
		/// The host whose link went away.
		host: HostId,
	},
	/// Language server lifecycle status for an open document on its owning host.
	LspStatus {
		/// The client document resolved from (host, hub handle).
		doc:          u64,
		/// Server registry name.
		server:       String,
		/// Language ID.
		language:     String,
		/// Workspace root path string.
		workspace:    String,
		/// Server status.
		status:       stencil_lsp::ServerStatus,
		/// Negotiated capabilities once ready.
		capabilities: Option<stencil_lsp::types::ServerCapabilities>,
	},
}

/// How a host's hub is reached.
enum Link {
	/// Its daemon.
	Daemon {
		/// What its news carries ([`Files::poll`] hears only the host's
		/// current link).
		id:     u64,
		/// The daemon connection.
		client: Client,
		/// Connected now.
		up:     bool,
	},
	/// A hub in this process (shared by its windows).
	#[cfg(native)]
	Hub {
		/// What its news carries, as a daemon link's.
		id:   u64,
		/// The hub.
		hub:  Arc<Hub>,
		/// This window's connection to it.
		conn: u64,
	},
}

#[cfg(native)]
impl Drop for Link {
	fn drop(&mut self) {
		if let Self::Hub { hub, conn, .. } = self {
			hub.leave(*conn);
		}
	}
}

impl Link {
	/// Sends `request` (dropped while the link is down: opens and documents
	/// are replayed or resumed when it is back, reads fail instead:
	/// [`Files::fail_reads`]).
	fn send(&self, request: Request) {
		match self {
			Self::Daemon { client, up: true, .. } => client.file(request),
			Self::Daemon { up: false, .. } => {},
			#[cfg(native)]
			Self::Hub { hub, conn, .. } => hub.request(*conn, request),
		}
	}

	/// What its news carries.
	const fn id(&self) -> u64 {
		match self {
			Self::Daemon { id, .. } => *id,
			#[cfg(native)]
			Self::Hub { id, .. } => *id,
		}
	}

	/// Whether requests go through now.
	const fn up(&self) -> bool {
		match self {
			Self::Daemon { up, .. } => *up,
			#[cfg(native)]
			Self::Hub { .. } => true,
		}
	}
}

/// A request waiting for its answer.
enum Ticket {
	/// Opening document (same id).
	Open,
	/// Resuming document `doc`.
	Resume(u64),
	/// Bytes of a file on a host, asked a window at a time.
	Bytes(Reading),
	/// A preview PNG on a host and how many bytes have been accepted.
	Thumbnail(HostId, u64),
	/// A stat of a path on a host.
	Stat(HostId),
	/// A binary document's file followed on a host ([`Files::watch`]), by
	/// the path the hub is asked.
	Watch(HostId, String),
	/// A project search on a host ([`Files::search`]).
	Search(HostId),
	/// An LSP code-intelligence request on a host ([`Files::lsp_request`]).
	Lsp(HostId),
	LspQuery(HostId),
	/// A project replace on a host ([`Files::replace`]).
	Replace(HostId),
	/// A format request on a host ([`Files::format`]).
	Format(HostId),
	/// A workspace symbol query on a host ([`Files::workspace_symbols`]).
	WorkspaceSymbols(HostId),
}

impl Ticket {
	/// The host of a one-off read (bytes or a stat): not sent again when its
	/// link comes back, so failed when it drops.
	const fn read_on(&self) -> Option<HostId> {
		match self {
			Self::Bytes(Reading { host, .. })
			| Self::Thumbnail(host, _)
			| Self::Stat(host)
			| Self::Search(host)
			| Self::Lsp(host)
			| Self::LspQuery(host)
			| Self::Replace(host)
			| Self::Format(host)
			| Self::WorkspaceSymbols(host) => Some(*host),
			Self::Open | Self::Resume(_) | Self::Watch(..) => None,
		}
	}
}

/// The most a read of bytes ([`Files::bytes`]) asks a hub for at once.
pub(super) const READ_WINDOW: u64 = 4 << 20;
/// The most windows of bytes asked of one host's hub and not all come yet:
/// with every other reply, well inside the budget past which its service
/// drops the link.
const READS_IN_FLIGHT: usize = 2;

/// A read of a file's bytes ([`Ticket::Bytes`]).
struct Reading {
	/// The host.
	host:   HostId,
	/// The file, as the hub is asked.
	path:   String,
	/// The first byte not asked for yet.
	next:   u64,
	/// The end of the bytes wanted (clamped by the hub to the file's size).
	end:    u64,
	/// A window was asked for and its last piece has not come.
	asking: bool,
}

/// A request held until the window's own changes are acknowledged.
enum Held {
	/// Save (As).
	Save {
		/// Save As.
		to:          Option<String>,
		/// Overwrite this disk content.
		over:        Option<u64>,
		/// Create missing parent directories.
		create_dirs: bool,
	},
	/// Revert.
	Revert,
	/// Reopen in an encoding.
	Reopen(String),
	/// Let go of the buffer (after the window's last changes reached it).
	Close,
}

/// One open document's sync state.
struct Doc {
	/// Its host.
	host:     HostId,
	/// Its path (canonical once the hub answered).
	path:     String,
	/// The hub's handle (`None` until the open is answered).
	handle:   Option<u64>,
	/// The window's replica id at the hub.
	replica:  u64,
	/// Pending, in flight, acknowledged.
	sync:     ot::Client,
	/// The hub version that matched the disk.
	clean:    Option<u64>,
	/// Asked to create the file when missing.
	create:   bool,
	/// The size loading, for progress.
	total:    u64,
	/// Requests waiting for the window's changes to be acknowledged.
	held:     Vec<Held>,
	/// A resume is answered by this ticket.
	resuming: Option<u64>,
	/// The hub refused its changes.
	refused:  bool,
}

/// The window's file contents on every host (see the [module docs](self)).
pub struct Files {
	/// Links by host.
	links:      HashMap<HostId, Link>,
	/// What the links heard: the host, the link's id, the news.
	inbox:      flume::Receiver<(HostId, u64, Inbound)>,
	/// The sending end the links push into.
	outbox:     flume::Sender<(HostId, u64, Inbound)>,
	/// Wakes the window when an in-process hub answers.
	wake:       stencil_thread::Later,
	/// Documents by id.
	docs:       HashMap<u64, Doc>,
	/// Documents by host and hub handle.
	by_handle:  HashMap<(HostId, u64), u64>,
	/// Requests in flight by id.
	tickets:    HashMap<u64, Ticket>,
	/// The next ticket.
	next:       u64,
	/// Events not drained yet.
	events:     Vec<FileEvent>,
	/// Note deletions waiting for their host's link.
	deletions:  Vec<(HostId, String)>,
	/// Preferences this window has supplied, replayed before documents resume.
	lsp_config: Option<stencil_lsp::LspConfig>,
}

impl std::fmt::Debug for Files {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Files")
			.field("docs", &self.docs.len())
			.finish_non_exhaustive()
	}
}

impl Default for Files {
	fn default() -> Self {
		Self::new()
	}
}

impl Files {
	/// No links, no documents.
	pub fn new() -> Self {
		let (outbox, inbox) = flume::unbounded();
		Self {
			links: HashMap::new(),
			inbox,
			outbox,
			wake: stencil_thread::Later::default(),
			docs: HashMap::new(),
			by_handle: HashMap::new(),
			tickets: HashMap::new(),
			next: 1,
			events: Vec::new(),
			deletions: Vec::new(),
			lsp_config: None,
		}
	}

	/// How an in-process hub wakes the window (daemon links wake it
	/// themselves).
	pub fn set_wake(&self, wake: Wake) {
		self.wake.set(wake);
	}

	/// Host `host`'s files go through its daemon `client`, in place of any
	/// link it had (ended as [`Self::disconnect`] ends one); documents
	/// already open there resume.
	pub fn connect(&mut self, host: HostId, client: &Client) {
		self.disconnect(host);
		let (id, outbox) = (self.ticket(), self.outbox.clone());
		client.set_files(Some(Arc::new(move |inbound| {
			outbox.send((host, id, inbound)).ok();
		})));
		self
			.links
			.insert(host, Link::Daemon { id, client: client.clone(), up: true });
		self.resume(host);
	}

	/// Host `host`'s files go through `hub`, a hub in this process (one per
	/// process, shared by its windows: [`Hub::start`]), in place of any link
	/// it had; documents already open there resume.
	#[cfg(native)]
	pub fn in_process(&mut self, host: HostId, hub: &Arc<Hub>) {
		self.disconnect(host);
		let (id, outbox, wake) = (self.ticket(), self.outbox.clone(), self.wake.clone());
		let conn = hub.attach(
			Access::Edit,
			Sink::Values(Arc::new(move |reply| {
				outbox.send((host, id, Inbound::Reply(reply))).ok();
				Wake::Later(wake.clone()).wake();
			})),
		);
		self
			.links
			.insert(host, Link::Hub { id, hub: Arc::clone(hub), conn });
		self.resume(host);
	}

	/// Makes in-process hubs write what is not on disk yet ([`Hub::flush`]:
	/// notes saved, other unsaved text journaled) before the process quits;
	/// a daemon's hub outlives the window and writes by itself.
	#[cfg(native)]
	pub fn flush(&self) {
		for link in self.links.values() {
			if let Link::Hub { hub, .. } = link {
				hub.flush();
			}
		}
	}

	/// Host `host` is gone (removed, or its daemon lost): its documents
	/// stay, their changes queued, until it connects again; what its link
	/// still says is not heard.
	pub fn disconnect(&mut self, host: HostId) {
		if let Some(link) = self.links.remove(&host) {
			match &link {
				Link::Daemon { client, .. } => client.set_files(None),
				#[cfg(native)]
				Link::Hub { .. } => {},
			}
			self.events.push(FileEvent::LspDisconnected { host });
		}
		self.fail_reads(host, "the host is not connected");
	}

	/// Fails `host`'s reads in flight (bytes, stats) with `why`: its link
	/// dropped them, and unlike opens they are not sent again, so their
	/// askers would wait forever.
	fn fail_reads(&mut self, host: HostId, why: &str) {
		let lost: Vec<u64> = self
			.tickets
			.iter()
			.filter(|(_, t)| t.read_on() == Some(host))
			.map(|(&id, _)| id)
			.collect();
		for ticket in lost {
			self.fail(ticket, Error::Io(why.to_owned()));
		}
	}

	/// A new ticket.
	const fn ticket(&mut self) -> u64 {
		let ticket = self.next;
		self.next += 1;
		ticket
	}

	/// Opens `file` as text (`create`: a missing file opens as a new, empty
	/// buffer). The ticket names the document from now on; its
	/// [`FileEvent::Meta`] and `Chunk`s follow, or [`FileEvent::Failed`].
	pub fn open(&mut self, file: &FileRef, create: bool) -> u64 {
		let doc = self.ticket();
		let path = path_string(&file.path);
		self.docs.insert(doc, Doc {
			host: file.host,
			path: path.clone(),
			handle: None,
			replica: 0,
			sync: ot::Client::new(0),
			clean: None,
			create,
			total: 0,
			held: Vec::new(),
			resuming: None,
			refused: false,
		});
		self.tickets.insert(doc, Ticket::Open);
		self.ask(file.host, doc, Request::Open { id: doc, path, create });
		doc
	}

	/// Whether requests to host `host`'s hub go through now: it is linked
	/// and its link is up (a read asked otherwise fails at once).
	pub fn reaches(&self, host: HostId) -> bool {
		self.links.get(&host).is_some_and(Link::up)
	}

	/// Reads bytes `range` of `file` (binary files, images): the answer
	/// comes as [`FileEvent::Bytes`] pieces of at most 1 MiB, asked a
	/// window at a time (see the module docs).
	pub fn bytes(&mut self, file: &FileRef, range: Range<u64>) -> u64 {
		let ticket = self.ticket();
		self.tickets.insert(
			ticket,
			Ticket::Bytes(Reading {
				host:   file.host,
				path:   path_string(&file.path),
				next:   range.start,
				end:    range.end.max(range.start),
				asking: false,
			}),
		);
		self.ask_reads(file.host);
		ticket
	}

	/// Stops read `ticket` ([`Self::bytes`]): no more of it is asked for,
	/// and what still comes of the window in flight is dropped.
	pub fn cancel_bytes(&mut self, ticket: u64) {
		if let Some(Ticket::Bytes(reading)) = self.tickets.get(&ticket) {
			let host = reading.host;
			self.tickets.remove(&ticket);
			self.ask_reads(host);
		}
	}

	/// Asks `host`'s hub for the next window of its reads waiting, oldest
	/// first, while fewer than [`READS_IN_FLIGHT`] are on their way.
	fn ask_reads(&mut self, host: HostId) {
		loop {
			let mut asking = 0;
			let mut waiting: Option<u64> = None;
			for (&ticket, t) in &self.tickets {
				if let Ticket::Bytes(reading) = t
					&& reading.host == host
				{
					if reading.asking {
						asking += 1;
					} else if waiting.is_none_or(|w| ticket < w) {
						waiting = Some(ticket);
					}
				}
			}
			let Some(ticket) = waiting.filter(|_| asking < READS_IN_FLIGHT) else {
				return;
			};
			let Some(Ticket::Bytes(reading)) = self.tickets.get_mut(&ticket) else {
				return;
			};
			let len = reading.end.saturating_sub(reading.next).min(READ_WINDOW);
			let request =
				Request::Bytes { id: ticket, path: reading.path.clone(), offset: reading.next, len };
			reading.next += len;
			reading.asking = true;
			// A link that is down fails the read, which then waits no more.
			self.ask(host, ticket, request);
		}
	}

	/// Asks the owning host for `file`'s preview PNG, never its source
	/// bytes. An older daemon would ignore the request, so fail it locally.
	pub fn thumbnail(&mut self, file: &FileRef) -> u64 {
		let ticket = self.ticket();
		self.tickets.insert(ticket, Ticket::Thumbnail(file.host, 0));
		if let Some(Link::Daemon { client, .. }) = self.links.get(&file.host)
			&& client.level() < crate::daemon::wire::THUMBNAIL_LEVEL
		{
			self.fail(ticket, Error::Io(String::from("the host does not support thumbnails")));
		} else {
			self.ask(file.host, ticket, Request::Thumbnail {
				id:   ticket,
				path: path_string(&file.path),
			});
		}
		ticket
	}

	/// What `file` is: [`FileEvent::Stat`].
	pub fn stat(&mut self, file: &FileRef) -> u64 {
		let ticket = self.ticket();
		self.tickets.insert(ticket, Ticket::Stat(file.host));
		let path = path_string(&file.path);
		self.ask(file.host, ticket, Request::Stat { id: ticket, path });
		ticket
	}

	/// Follows binary document `doc`'s `file` on disk (the hub refused it as
	/// text, [`Error::Binary`], and keeps no buffer for it):
	/// [`FileEvent::Watched`] now and after every change, until `doc`
	/// closes ([`Self::close`]).
	pub fn watch(&mut self, doc: u64, file: &FileRef) {
		if self.tickets.contains_key(&doc) {
			return;
		}
		let path = path_string(&file.path);
		// Without a link now, its next one sends it ([`Self::resume`]).
		if let Some(link) = self.links.get(&file.host) {
			link.send(Request::Watch { id: doc, path: path.clone() });
		}
		self.tickets.insert(doc, Ticket::Watch(file.host, path));
	}

	/// Finds `query` in the files of the project holding `dir` on `host`
	/// using default [`stencil_files::search::SearchOptions`].
	pub fn search(&mut self, host: HostId, dir: &Path, query: &str) -> u64 {
		self.search_with_options(host, dir, query, stencil_files::search::SearchOptions::default())
	}

	/// Finds `query` in the files of the project holding `dir` on `host`
	/// with explicit `options`.
	pub fn search_with_options(
		&mut self,
		host: HostId,
		dir: &Path,
		query: &str,
		options: stencil_files::search::SearchOptions,
	) -> u64 {
		let before: Vec<u64> = self
			.tickets
			.iter()
			.filter(|(_, t)| matches!(t, Ticket::Search(_)))
			.map(|(&id, _)| id)
			.collect();
		for ticket in before {
			self.end_search(ticket);
		}
		let ticket = self.ticket();
		self.tickets.insert(ticket, Ticket::Search(host));
		if let Some(Link::Daemon { client, .. }) = self.links.get(&host)
			&& !client.runs_search()
		{
			let why = "the host runs an older Tern that cannot search; update it";
			self.fail(ticket, Error::Io(String::from(why)));
			return ticket;
		}
		let request =
			Request::Search { id: ticket, dir: path_string(dir), query: query.to_owned(), options };
		self.ask(host, ticket, request);
		ticket
	}

	/// Stops search `ticket` ([`Self::search`]); nothing more is heard of
	/// it.
	pub fn end_search(&mut self, ticket: u64) {
		let Some(Ticket::Search(host)) = self.tickets.get(&ticket) else {
			return;
		};
		if let Some(link) = self.links.get(host) {
			link.send(Request::EndSearch { id: ticket });
		}
		self.tickets.remove(&ticket);
	}

	/// The effective configuration sent to host hubs, including user command
	/// overrides.
	pub fn lsp_config(&self) -> Option<&stencil_lsp::LspConfig> {
		self.lsp_config.as_ref()
	}

	/// Pushes `config` to every linked host's file hub (if it differs from the
	/// last pushed config).
	pub fn set_lsp_config(&mut self, config: stencil_lsp::LspConfig) {
		if self.lsp_config.as_ref() != Some(&config) {
			for link in self.links.values().filter(|link| link.up()) {
				link.send(Request::LspConfig { config: config.clone() });
			}
			self.lsp_config = Some(config);
		}
	}

	/// Whether position-based requests will see the same text as the local
	/// editor.
	pub fn lsp_synced(&self, doc: u64) -> bool {
		self.docs.get(&doc).is_some_and(|d| {
			d.handle.is_some()
				&& d.resuming.is_none()
				&& d.sync.is_synced()
				&& self.links.get(&d.host).is_some_and(Link::up)
		})
	}

	/// Sends an LSP code-intelligence request for open document `doc`.
	/// Returns `None` if `doc` is not yet bound to a hub handle.
	pub fn lsp_request(
		&mut self,
		doc: u64,
		method: impl Into<String>,
		params_json: impl Into<String>,
	) -> Option<u64> {
		let d = self.docs.get(&doc)?;
		let handle = d.handle?;
		let host = d.host;
		let ticket = self.ticket();
		self.tickets.insert(ticket, Ticket::Lsp(host));
		self.ask(host, ticket, Request::LspRequest {
			id: ticket,
			handle,
			path: None,
			method: method.into(),
			params_json: params_json.into(),
		});
		Some(ticket)
	}

	/// Sends a host-wide LSP request (e.g. `restart` or `applyWorkspaceEdit`)
	/// without requiring a specific document handle.
	pub fn lsp_host_request(
		&mut self,
		host: HostId,
		method: impl Into<String>,
		params_json: impl Into<String>,
	) -> u64 {
		let ticket = self.ticket();
		self.tickets.insert(ticket, Ticket::Lsp(host));
		self.ask(host, ticket, Request::LspRequest {
			id:          ticket,
			handle:      0,
			path:        None,
			method:      method.into(),
			params_json: params_json.into(),
		});
		ticket
	}

	/// Queries a host file without opening an editor for it.
	pub fn lsp_query(
		&mut self,
		host: HostId,
		path: String,
		method: &str,
		params_json: String,
	) -> u64 {
		let ticket = self.ticket();
		self.tickets.insert(ticket, Ticket::LspQuery(host));
		self.ask(host, ticket, Request::LspRequest {
			id: ticket,
			handle: 0,
			path: Some(path),
			method: method.to_owned(),
			params_json,
		});
		ticket
	}

	/// Cancels an in-flight LSP request `ticket`.
	pub fn lsp_cancel(&mut self, ticket: u64) {
		if let Some(Ticket::Lsp(host) | Ticket::LspQuery(host)) = self.tickets.remove(&ticket)
			&& let Some(link) = self.links.get(&host)
		{
			link.send(Request::LspCancel { id: ticket });
		}
	}

	/// Replaces matches of `query` with `replacement` in `dir`'s project on
	/// `host` (open buffers updated via OT edits; unopened files written
	/// atomically).
	pub fn replace(
		&mut self,
		host: HostId,
		dir: &Path,
		query: &str,
		replacement: &str,
		options: stencil_files::search::SearchOptions,
		targets: Vec<ReplaceTarget>,
	) -> u64 {
		let ticket = self.ticket();
		self.tickets.insert(ticket, Ticket::Replace(host));
		let request = Request::Replace {
			id: ticket,
			dir: path_string(dir),
			query: query.to_owned(),
			replacement: replacement.to_owned(),
			options,
			targets,
		};
		self.ask(host, ticket, request);
		ticket
	}

	/// Formats `text` (or its selected byte range) on `host` using the
	/// formatter configured or detected for `path`.
	pub fn format(
		&mut self,
		host: HostId,
		path: &Path,
		text: String,
		selection: Option<Range<usize>>,
		command: Option<String>,
	) -> u64 {
		let ticket = self.ticket();
		self.tickets.insert(ticket, Ticket::Format(host));
		let request =
			Request::Format { id: ticket, path: path_string(path), text, selection, command };
		self.ask(host, ticket, request);
		ticket
	}

	/// Searches workspace symbols in `dir`'s project on `host`.
	pub fn workspace_symbols(&mut self, host: HostId, dir: &Path, query: &str, limit: u32) -> u64 {
		let before: Vec<u64> = self
			.tickets
			.iter()
			.filter(|(_, t)| matches!(t, Ticket::WorkspaceSymbols(_)))
			.map(|(&id, _)| id)
			.collect();
		for ticket in before {
			self.end_workspace_symbols(ticket);
		}
		let ticket = self.ticket();
		self.tickets.insert(ticket, Ticket::WorkspaceSymbols(host));
		let request = Request::WorkspaceSymbols {
			id: ticket,
			dir: path_string(dir),
			query: query.to_owned(),
			limit,
		};
		self.ask(host, ticket, request);
		ticket
	}

	/// Cancels workspace symbol query `ticket`.
	pub fn end_workspace_symbols(&mut self, ticket: u64) {
		let Some(Ticket::WorkspaceSymbols(host)) = self.tickets.get(&ticket) else {
			return;
		};
		if let Some(link) = self.links.get(host) {
			link.send(Request::EndWorkspaceSymbols { id: ticket });
		}
		self.tickets.remove(&ticket);
	}

	/// Sends `request` (answered by `ticket`) to `host`'s hub, or fails
	/// the ticket when the host has no link, or when it is a read and the
	/// link is down (a read is not sent again when it is back).
	fn ask(&mut self, host: HostId, ticket: u64, request: Request) {
		let read = self
			.tickets
			.get(&ticket)
			.is_some_and(|t| t.read_on().is_some());
		match self.links.get(&host) {
			Some(link) if link.up() || !read => link.send(request),
			Some(_) => self.fail(
				ticket,
				Error::Io(stencil_i18n::tr!("cli.files_client.the_host_s_link_is_down").into_owned()),
			),
			None => self.fail(
				ticket,
				Error::Io(stencil_i18n::tr!("cli.files_client.the_host_is_not_connected").into_owned()),
			),
		}
	}

	/// Ends request `ticket` with `error`.
	fn fail(&mut self, ticket: u64, error: Error) {
		let what = self.tickets.remove(&ticket);
		if matches!(what, Some(Ticket::LspQuery(_))) {
			self.events.push(FileEvent::LspQueryResponse {
				ticket,
				ok: false,
				payload_json: r#""disconnected: the host is not connected""#.to_owned(),
			});
			return;
		}
		if matches!(what, Some(Ticket::Open)) {
			self.forget(ticket);
		}
		self.events.push(FileEvent::Failed { ticket, error });
		if matches!(what, Some(Ticket::Thumbnail(..))) {
			// A disconnected or older host never sends a reply to wake the
			// Files subscriber that delivers this thumbnail's callback.
			Wake::Later(self.wake.clone()).wake();
		}
	}

	/// Drops document `doc`'s state.
	fn forget(&mut self, doc: u64) {
		if let Some(d) = self.docs.remove(&doc)
			&& let Some(handle) = d.handle
		{
			self.by_handle.remove(&(d.host, handle));
		}
	}

	/// The window changed `doc`'s replica by `changes` (against the text
	/// before them): they go to the hub.
	pub fn edit(&mut self, doc: u64, changes: &ChangeSet) {
		let _span = tracing::trace_span!("file_client_edit", id = doc).entered();
		let Some(d) = self.docs.get_mut(&doc) else {
			return;
		};
		d.sync.local(changes);
		self.pump(doc);
	}

	/// Reads `doc` again from its hub once its replica is out of step with
	/// it (a change that does not fit the text here): the hub's text comes
	/// as after a lost buffer ([`FileEvent::Reopened`]), and the text here
	/// becomes the conflict's "mine". Applying the change anyway crashed.
	pub fn resync(&mut self, doc: u64) {
		let ticket = self.ticket();
		let Some(d) = self.docs.get_mut(&doc) else {
			return;
		};
		tracing::warn!(id = doc, "file replica out of step with its host; reading it again");
		let host = d.host;
		let old = d.handle.take();
		d.resuming = Some(ticket);
		let request = Request::Open { id: ticket, path: d.path.clone(), create: d.create };
		if let Some(handle) = old {
			self.by_handle.remove(&(host, handle));
		}
		self.tickets.insert(ticket, Ticket::Resume(doc));
		self.ask(host, ticket, request);
		// After the open: closing the last replica first would drop the hub's
		// buffer, and with it unsaved changes of other windows.
		if let (Some(handle), Some(link)) = (old, self.links.get(&host)) {
			link.send(Request::Close { handle });
		}
	}

	/// Saves `doc` (to `to` for Save As) once the window's changes are
	/// acknowledged; `over` is the disk content hash the user chose to
	/// overwrite after a [`SaveFailure::Changed`].
	pub fn save(&mut self, doc: u64, to: Option<PathBuf>, over: Option<u64>) {
		self.hold(doc, Held::Save { to: to.map(|p| path_string(&p)), over, create_dirs: false });
	}

	/// [`Files::save`] that also creates missing parent directories (after
	/// [`Error::MissingParent`], the user chose "Create folders").
	pub fn save_creating(&mut self, doc: u64, to: Option<PathBuf>, over: Option<u64>) {
		self.hold(doc, Held::Save { to: to.map(|p| path_string(&p)), over, create_dirs: true });
	}

	/// Drops `doc`'s unsaved changes: its text becomes the disk's (as an
	/// [`FileEvent::Edited`] from [`Origin::Disk`]).
	pub fn revert(&mut self, doc: u64) {
		self.hold(doc, Held::Revert);
	}

	/// Reads `doc`'s file again in `encoding` (an `encoding_rs` label),
	/// dropping unsaved changes.
	pub fn reopen(&mut self, doc: u64, encoding: &str) {
		self.hold(doc, Held::Reopen(encoding.to_owned()));
	}

	/// The window no longer shows `doc`: the last window closing a file
	/// drops its buffer, saved or not (ask before closing a dirty one).
	pub fn close(&mut self, doc: u64) {
		if let Some(Ticket::Watch(host, _)) = self.tickets.get(&doc) {
			if let Some(link) = self.links.get(host) {
				link.send(Request::Unwatch { id: doc });
			}
			self.tickets.remove(&doc);
			return;
		}
		let Some(d) = self.docs.get(&doc) else {
			return;
		};
		// Changes not acknowledged yet still go first (a note closed right
		// after typing keeps its last keystrokes); the hub lets go after.
		if d.handle.is_some() && !d.refused && !d.sync.is_synced() {
			self.hold(doc, Held::Close);
			return;
		}
		if let (Some(handle), Some(link)) = (d.handle, self.links.get(&d.host)) {
			link.send(Request::Close { handle });
		}
		self.let_go(doc);
	}

	/// Drops closed document `doc` and the requests it has in flight.
	fn let_go(&mut self, doc: u64) {
		self
			.tickets
			.retain(|&t, ticket| t != doc && !matches!(ticket, Ticket::Resume(d) if *d == doc));
		self.forget(doc);
	}

	/// Whether `doc`'s replica differs from the file on disk (never for a
	/// note: its hub saves it by itself).
	pub fn dirty(&self, doc: u64) -> bool {
		self.docs.get(&doc).is_some_and(Doc::dirty)
	}

	/// Stages `hunk` (a unified-diff hunk of `doc`'s text against its
	/// index) into its repository's index; the answer comes as a
	/// [`FileEvent::Git`] with `staged`.
	pub fn stage(&mut self, doc: u64, hunk: String) {
		let Some(d) = self.docs.get(&doc) else {
			return;
		};
		if let (Some(handle), Some(link)) = (d.handle, self.links.get(&d.host)) {
			link.send(Request::Stage { handle, hunk });
		}
	}

	/// Deletes note `file` (`note:<id>`) on its host for good: its text
	/// and its file. While the host's link is down the deletion waits and
	/// goes when it is back.
	pub fn delete_note(&mut self, file: &FileRef) {
		let path = path_string(&file.path);
		// Changes still on their way to it (a close waiting for them) go
		// with it.
		let gone: Vec<u64> = self
			.docs
			.iter()
			.filter(|(_, d)| d.host == file.host && d.path == path)
			.map(|(&id, _)| id)
			.collect();
		for doc in gone {
			self.let_go(doc);
		}
		match self.links.get(&file.host).filter(|l| l.up()) {
			Some(link) => link.send(Request::DeleteNote { path }),
			None => self.deletions.push((file.host, path)),
		}
	}

	/// Queues `held` for `doc` and sends it when nothing is unacknowledged.
	fn hold(&mut self, doc: u64, held: Held) {
		let Some(d) = self.docs.get_mut(&doc) else {
			return;
		};
		d.held.push(held);
		self.pump(doc);
	}

	/// Sends `doc`'s next change, or its held requests once it is in sync.
	fn pump(&mut self, doc: u64) {
		let Some(d) = self.docs.get_mut(&doc) else {
			return;
		};
		let (Some(handle), Some(link)) = (d.handle, self.links.get(&d.host)) else {
			return;
		};
		if !link.up() || d.resuming.is_some() || d.refused || d.sync.inflight_seq().is_some() {
			return;
		}
		if let Some(out) = d.sync.send() {
			link.send(Request::Edit {
				handle,
				base: out.base,
				seq: out.seq,
				changes: out.changes.clone(),
			});
			return;
		}
		if !d.sync.is_synced() {
			return;
		}
		let mut closed = false;
		for held in std::mem::take(&mut d.held) {
			closed |= matches!(held, Held::Close);
			link.send(match held {
				Held::Save { to, over, create_dirs } => {
					Request::Save { handle, version: d.sync.version(), to, over, create_dirs }
				},
				Held::Revert => Request::Revert { handle },
				Held::Reopen(encoding) => Request::Reopen { handle, encoding },
				Held::Close => Request::Close { handle },
			});
		}
		if closed {
			self.let_go(doc);
		}
	}

	/// Asks `host`'s hub to pick up every document the window has there
	/// (a link that came back, or a new one), re-sending opens not
	/// answered.
	fn resume(&mut self, host: HostId) {
		if let Some(link) = self.links.get(&host).filter(|l| l.up()) {
			if let Some(config) = &self.lsp_config {
				link.send(Request::LspConfig { config: config.clone() });
			}
			self.deletions.retain(|(h, path)| {
				let here = *h == host;
				if here {
					link.send(Request::DeleteNote { path: path.clone() });
				}
				!here
			});
			for (&id, ticket) in &self.tickets {
				if let Ticket::Watch(h, path) = ticket
					&& *h == host
				{
					link.send(Request::Watch { id, path: path.clone() });
				}
			}
		}
		let docs: Vec<u64> = self
			.docs
			.iter()
			.filter(|(_, d)| d.host == host)
			.map(|(&id, _)| id)
			.collect();
		for doc in docs {
			let d = &self.docs[&doc];
			let Some(handle) = d.handle else {
				let request = Request::Open { id: doc, path: d.path.clone(), create: d.create };
				self.ask(host, doc, request);
				continue;
			};
			let ticket = self.ticket();
			let d = self.docs.get_mut(&doc).expect("listed above");
			d.resuming = Some(ticket);
			let request = Request::Resume {
				id: ticket,
				path: d.path.clone(),
				handle,
				replica: d.replica,
				version: d.sync.version(),
			};
			self.tickets.insert(ticket, Ticket::Resume(doc));
			self.ask(host, ticket, request);
		}
	}

	/// What the hubs said since the last call: apply them in order.
	pub fn poll(&mut self) -> impl Iterator<Item = FileEvent> + '_ {
		let _span = tracing::trace_span!("file_client_poll").entered();
		let inbound: Vec<_> = self.inbox.try_iter().collect();
		for (host, link, inbound) in inbound {
			// A link since replaced or dropped: its news is stale (a lost
			// daemon connection's `Lost` would end the new link).
			if self.links.get(&host).is_none_or(|l| l.id() != link) {
				continue;
			}
			match inbound {
				Inbound::Reply(reply) => self.reply(host, reply),
				Inbound::Down => {
					if let Some(Link::Daemon { up, .. }) = self.links.get_mut(&host) {
						*up = false;
					}
					self.events.push(FileEvent::LspDisconnected { host });
					self.fail_reads(host, "the host's link is down");
				},
				Inbound::Up => {
					if let Some(Link::Daemon { up, .. }) = self.links.get_mut(&host) {
						*up = true;
					}
					self.resume(host);
				},
				Inbound::Lost => self.disconnect(host),
			}
		}
		self.events.drain(..)
	}

	/// The document `host`'s `handle` names.
	fn doc_of(&self, host: HostId, handle: u64) -> Option<u64> {
		self.by_handle.get(&(host, handle)).copied()
	}

	/// Applies one reply of `host`'s hub.
	#[expect(clippy::too_many_lines, reason = "one arm per reply, each short")]
	fn reply(&mut self, host: HostId, reply: Reply) {
		tracing::trace!(
			host,
			kind = match &reply {
				Reply::Meta { .. } => "meta",
				Reply::Chunk { .. } => "chunk",
				Reply::Bytes { .. } => "bytes",
				Reply::Stat { .. } => "stat",
				Reply::Edited { .. } => "edited",
				Reply::Saved { .. } => "saved",
				Reply::SaveFailed { .. } => "save_failed",
				Reply::Changed { .. } => "changed",
				Reply::Refused { .. } => "refused",
				Reply::Failed { .. } => "failed",
				Reply::Git { .. } => "git",
				Reply::Resumed { .. } => "resumed",
				Reply::Found { .. } => "found",
				Reply::LspResponse { .. } => "lsp_response",
				Reply::LspDiagnostics { .. } => "lsp_diagnostics",
				Reply::LspStatus { .. } => "lsp_status",
				Reply::Replaced { .. } => "replaced",
				Reply::Formatted { .. } => "formatted",
				Reply::WorkspaceSymbols { .. } => "workspace_symbols",
			},
			"file message received"
		);
		match reply {
			Reply::Meta { id: 0, handle, replica: _, meta, version, size } => {
				let Some(doc) = self.doc_of(host, handle) else {
					return;
				};
				let d = self.docs.get_mut(&doc).expect("handles name documents");
				d.path.clone_from(&meta.path);
				if meta.clean {
					d.clean = Some(version);
				}
				self
					.events
					.push(FileEvent::Meta { doc, meta, version, size, first: false });
			},
			Reply::Meta { id, handle, replica, meta, version, size } => {
				let resumed = match self.tickets.get(&id) {
					Some(Ticket::Open) => None,
					Some(Ticket::Resume(doc)) => Some(*doc),
					_ => {
						// Closed before the hub answered: let go of the replica.
						if let Some(link) = self.links.get(&host) {
							link.send(Request::Close { handle });
						}
						return;
					},
				};
				let doc = resumed.unwrap_or(id);
				if resumed.is_some() {
					self.tickets.remove(&id);
				}
				let Some(d) = self.docs.get_mut(&doc) else {
					return;
				};
				// A restarted hub numbers anew: another document may hold the
				// old number already.
				if let Some(old) = d.handle.replace(handle)
					&& self.by_handle.get(&(host, old)) == Some(&doc)
				{
					self.by_handle.remove(&(host, old));
				}
				let dirty = d.dirty() || !d.sync.is_synced();
				d.replica = replica;
				d.path.clone_from(&meta.path);
				d.sync = ot::Client::new(version);
				d.clean = meta.clean.then_some(version);
				d.total = size;
				d.resuming = None;
				d.refused = false;
				self.by_handle.insert((host, handle), doc);
				self.events.push(if resumed.is_none() {
					FileEvent::Meta { doc, meta, version, size, first: true }
				} else {
					// The held requests were for the lost buffer.
					d.held.clear();
					FileEvent::Reopened { doc, meta, version, size, dirty }
				});
			},
			Reply::Chunk { handle, offset, text, done, last } => {
				let Some(doc) = self.doc_of(host, handle) else {
					return;
				};
				let total = self.docs[&doc].total;
				let offset = usize::try_from(offset).unwrap_or(usize::MAX);
				self
					.events
					.push(FileEvent::Chunk { doc, offset, text, done, total });
				if last {
					self.tickets.remove(&doc);
					self.events.push(FileEvent::Loaded { doc });
					self.pump(doc);
				}
			},
			Reply::Bytes { id, offset, bytes, size, last } => {
				match self.tickets.get_mut(&id) {
					Some(Ticket::Thumbnail(owner, received)) if *owner == host => {
						let end = *received + bytes.len() as u64;
						if offset != *received
							|| size > super::wire::MAX_THUMBNAIL_BYTES
							|| bytes.is_empty()
							|| end > size
							|| last != (end == size)
						{
							self.fail(id, Error::Io(String::from("invalid thumbnail response")));
							return;
						}
						*received = end;
					},
					Some(Ticket::Bytes(reading)) if reading.host == host => {
						// A window's last piece: the read goes on with the next,
						// unless it reached the end asked for or the file's.
						if last {
							reading.asking = false;
							let at = offset.saturating_add(bytes.len() as u64);
							let more = at < size.min(reading.end);
							let ended = !more;
							if more {
								reading.next = at;
							}
							if ended {
								self.tickets.remove(&id);
							}
							self.events.push(FileEvent::Bytes {
								ticket: id,
								offset,
								bytes,
								size,
								last: ended,
							});
							self.ask_reads(host);
							return;
						}
					},
					_ => return,
				}
				if last {
					self.tickets.remove(&id);
				}
				self
					.events
					.push(FileEvent::Bytes { ticket: id, offset, bytes, size, last });
			},
			Reply::Stat { id, path, stat } => match self.tickets.get(&id) {
				Some(Ticket::Stat(_)) => {
					self.tickets.remove(&id);
					self.events.push(FileEvent::Stat { ticket: id, path, stat });
				},
				Some(Ticket::Watch(..)) => self.events.push(FileEvent::Watched { doc: id, stat }),
				_ => {},
			},
			Reply::Edited { handle, version, origin, seq, changes } => {
				let Some(doc) = self.doc_of(host, handle) else {
					return;
				};
				let d = self.docs.get_mut(&doc).expect("handles name documents");
				if origin == d.replica && origin != DISK && origin != REPLACE {
					if d.sync.inflight_seq() == Some(seq) {
						d.sync.ack(version);
						self.events.push(FileEvent::Edited {
							doc,
							changes: ChangeSet::default(),
							origin: Origin::Local,
							ack: true,
						});
						self.pump(doc);
					}
					return;
				}
				let Some(changes) = d.sync.remote(version, &changes) else {
					self.resync(doc);
					return;
				};
				let origin = if origin == DISK {
					Origin::Disk
				} else if origin == REPLACE {
					Origin::Replace
				} else {
					Origin::Remote
				};
				self
					.events
					.push(FileEvent::Edited { doc, changes, origin, ack: false });
			},
			Reply::Saved { handle, version, disk } => {
				let Some(doc) = self.doc_of(host, handle) else {
					return;
				};
				let d = self.docs.get_mut(&doc).expect("handles name documents");
				d.clean = Some(version);
				let clean = !d.dirty();
				self.events.push(FileEvent::Saved { doc, disk, clean });
			},
			Reply::SaveFailed { handle, failure } => {
				if let Some(doc) = self.doc_of(host, handle) {
					self.events.push(FileEvent::SaveFailed { doc, failure });
				}
			},
			Reply::Changed { handle, version, disk, kind } => {
				let Some(doc) = self.doc_of(host, handle) else {
					return;
				};
				let d = self.docs.get_mut(&doc).expect("handles name documents");
				if kind == DiskChange::Reloaded {
					d.clean = Some(version);
				}
				let clean = !d.dirty();
				if kind == DiskChange::Binary {
					// The hub let go of the buffer.
					self.let_go(doc);
				}
				self
					.events
					.push(FileEvent::Changed { doc, disk, kind, clean });
			},
			Reply::Refused { handle, reason } => {
				let Some(doc) = self.doc_of(host, handle) else {
					return;
				};
				let d = self.docs.get_mut(&doc).expect("handles name documents");
				d.refused = true;
				d.held.clear();
				self.events.push(FileEvent::Refused { doc, reason });
			},
			Reply::Failed { id, error } => {
				let doc = match self.tickets.get(&id) {
					Some(Ticket::Resume(doc)) => Some(*doc),
					Some(_) => None,
					None => return,
				};
				match doc {
					// The file cannot be opened afresh: the document fails.
					Some(doc) => {
						self.tickets.remove(&id);
						self.forget(doc);
						self.events.push(FileEvent::Failed { ticket: doc, error });
					},
					None => {
						self.fail(id, error);
						// A failed read leaves room for another of the host's.
						self.ask_reads(host);
					},
				}
			},
			Reply::Git { handle, bases, staged } => {
				if let Some(doc) = self.doc_of(host, handle) {
					self.events.push(FileEvent::Git { doc, bases, staged });
				}
			},
			Reply::Found { id, root, files, done, capped } => {
				if !matches!(self.tickets.get(&id), Some(Ticket::Search(_))) {
					return;
				}
				if done {
					self.tickets.remove(&id);
				}
				self
					.events
					.push(FileEvent::Found { ticket: id, root, files, done, capped });
			},
			Reply::Replaced { id, files_changed, replacements, open_buffers_updated, errors } => {
				if !matches!(self.tickets.get(&id), Some(Ticket::Replace(_))) {
					return;
				}
				self.tickets.remove(&id);
				self.events.push(FileEvent::Replaced {
					ticket: id,
					files_changed,
					replacements,
					open_buffers_updated,
					errors,
				});
			},
			Reply::Formatted { id, text, formatter, error } => {
				if !matches!(self.tickets.get(&id), Some(Ticket::Format(_))) {
					return;
				}
				self.tickets.remove(&id);
				self
					.events
					.push(FileEvent::Formatted { ticket: id, text, formatter, error });
			},
			Reply::WorkspaceSymbols { id, root, symbols, done } => {
				if !matches!(self.tickets.get(&id), Some(Ticket::WorkspaceSymbols(_))) {
					return;
				}
				if done {
					self.tickets.remove(&id);
				}
				self
					.events
					.push(FileEvent::WorkspaceSymbols { ticket: id, root, symbols, done });
			},
			Reply::Resumed { id, handle, version: _ } => {
				let Some(Ticket::Resume(doc)) = self.tickets.remove(&id) else {
					return;
				};
				let Some(d) = self.docs.get_mut(&doc) else {
					return;
				};
				d.resuming = None;
				let Some(link) = self.links.get(&host) else {
					return;
				};
				// The catch-up acknowledged what the hub had; the rest goes
				// again, under the same sequence numbers.
				if let Some(out) = d.sync.resend_from_acked() {
					link.send(Request::Edit {
						handle,
						base: out.base,
						seq: out.seq,
						changes: out.changes.clone(),
					});
				} else {
					self.pump(doc);
				}
			},
			Reply::LspResponse { id, ok, payload_json } => match self.tickets.remove(&id) {
				Some(Ticket::LspQuery(_)) => {
					self
						.events
						.push(FileEvent::LspQueryResponse { ticket: id, ok, payload_json });
				},
				Some(Ticket::Lsp(_)) => {
					self
						.events
						.push(FileEvent::LspResponse { ticket: id, ok, payload_json });
				},
				_ => {},
			},
			Reply::LspDiagnostics { handle, diagnostics } => {
				if let Some(doc) = self.doc_of(host, handle) {
					self
						.events
						.push(FileEvent::LspDiagnostics { doc, diagnostics });
				}
			},
			Reply::LspStatus { handle, server, language, workspace, status, capabilities } => {
				if let Some(doc) = self.doc_of(host, handle) {
					self.events.push(FileEvent::LspStatus {
						doc,
						server,
						language,
						workspace,
						status,
						capabilities,
					});
				}
			},
		}
	}
}

impl Doc {
	/// Whether the replica differs from the disk.
	fn dirty(&self) -> bool {
		!self.path.starts_with(super::wire::NOTE_PREFIX)
			&& (self.clean != Some(self.sync.version()) || !self.sync.is_synced())
	}
}
