//! A lazy model over one query's rows (DB4S `SqliteTableModel` with its
//! `RowLoader`): the Browse Data grid's and the Execute SQL results'.
//!
//! [`QueryModel::start`] runs a query on the block's engine: the first
//! page, then the row count. The grid asks for the rows it mounts
//! ([`QueryModel::need`]); pages of `chunk` rows centered on them load
//! in the background (DB4S `triggerCacheLoad`), so a table of millions
//! of rows costs what is on screen. The count goes Unknown → Partial
//! (rows seen so far) → Complete, clipped at the rows limit. Starting
//! again bumps the model's generation and tells the engine
//! ([`Engine::stale`]), so stale fetches give up without touching the
//! database; with `keep` the old
//! rows stay on screen until the new first page replaces them (a refetch
//! after an edit does not flash skeletons).
//!
//! [`QueryModel::cell`] shows a value the DB4S way: `NULL`/`BLOB` text
//! from the settings, text past the symbol limit cut with ` ...`, numbers
//! right-aligned by column affinity, image thumbnails when the preview
//! setting is on (decoded by the engine, registered with the UI by
//! [`QueryModel::take_thumbs`]).

use std::{
	borrow::Cow,
	collections::HashMap,
	ops::Range,
	sync::atomic::{AtomicU32, Ordering},
	time::Duration,
};

use smallvec::SmallVec;
use stencil_db::sqlite::{
	Class, ObjectId, Value, data,
	ops::{Engine, Failed, Op, Page, Reply, Thumb, Ticket},
	rows::{PageDemand, RowCache},
};
use stencil_kit::grid::{Cell, CellKind, GridModel, Header};
use stencil_ui::{
	Document, ImageKey, NodeId,
	gfx::{ImageData, ImageFormat},
};
use web_time::Instant;

use super::super::Inbox;
use crate::settings::sqlite::SqliteSettings;

/// The next model's id (the engine tells models' paged reads apart by it).
static NEXT_MODEL: AtomicU32 = AtomicU32::new(1);

/// Rows of a fresh start's first page the engine sends ahead of the rest
/// (a screenful and more), so they show before the whole page is read.
const AHEAD: u64 = 256;

/// How sure the model is of its row count (DB4S `RowCount`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowCount {
	/// Nothing known yet ("determining row count…").
	Unknown,
	/// At least this many rows (pages arrived before the count did).
	Partial(usize),
	/// Exactly this many rows (before the rows limit).
	Complete(usize),
}

/// How cells read: the Data Browser preferences that change the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Display {
	/// Longest text shown before it is cut with ` ...` (DB4S `symbol_limit`).
	pub symbol_limit:  usize,
	/// What a `NULL` reads as.
	pub null_text:     String,
	/// What binary data reads as.
	pub blob_text:     String,
	/// Images show as thumbnails.
	pub image_preview: bool,
}

impl Display {
	/// Whether these settings give the same painted text and thumbnails.
	pub fn matches(&self, settings: &SqliteSettings) -> bool {
		self.symbol_limit
			== usize::try_from(settings.symbol_limit)
				.unwrap_or(usize::MAX)
				.max(1)
			&& self.null_text == settings.null_text
			&& self.blob_text == settings.blob_text
			&& self.image_preview == settings.image_preview
	}

	/// The display `settings` ask for.
	pub fn of(settings: &SqliteSettings) -> Self {
		Self {
			symbol_limit:  usize::try_from(settings.symbol_limit)
				.unwrap_or(usize::MAX)
				.max(1),
			null_text:     settings.null_text.clone(),
			blob_text:     settings.blob_text.clone(),
			image_preview: settings.image_preview,
		}
	}
}

impl Default for Display {
	fn default() -> Self {
		Self {
			symbol_limit:  5000,
			null_text:     String::from("NULL"),
			blob_text:     String::from("BLOB"),
			image_preview: false,
		}
	}
}

/// What a model shows: the query and how to page it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
	/// The `SELECT` paged through.
	pub sql:       String,
	/// A captured Execute result on this engine, if present.
	pub snapshot:  Option<u64>,
	/// The count query; `None` counts `sql` itself (`SELECT COUNT(*) FROM
	/// (sql)`, or by stepping for `PRAGMA`/`EXPLAIN`).
	pub count_sql: Option<String>,
	/// The relation `sql` shows every row of, unfiltered (the engine may
	/// know its count without counting).
	pub whole:     Option<ObjectId>,
	/// Leading values per row that are not columns (1 for the browse
	/// query's rowid, 0 for a plain query).
	pub offset:    usize,
	/// The text encoding to decode through (a table's setting).
	pub encoding:  Option<&'static encoding_rs::Encoding>,
	/// Rows per page (DB4S `db/prefetchsize`).
	pub chunk:     usize,
	/// Rows shown at most (DB4S `databrowser/rows_limit`, the
	/// `rows_limit` setting); past it the record label says "clipped".
	pub limit:     usize,
	/// Each column's storage class by affinity (numbers right-align);
	/// shorter than the columns (or empty): the value's own class decides.
	pub affinity:  Vec<Option<Class>>,
	/// Decode image thumbnails (the preview setting).
	pub thumbs:    bool,
}

impl Source {
	fn paging(settings: &SqliteSettings) -> (usize, usize, bool) {
		(
			usize::try_from(settings.prefetch)
				.unwrap_or(usize::MAX)
				.max(1),
			settings.rows_limit.max(1),
			settings.image_preview,
		)
	}

	/// A source paging `sql` with the defaults `settings` give.
	pub fn new(sql: String, settings: &SqliteSettings) -> Self {
		let (chunk, limit, thumbs) = Self::paging(settings);
		Self {
			sql,
			snapshot: None,
			count_sql: None,
			whole: None,
			offset: 0,
			encoding: None,
			chunk,
			limit,
			affinity: Vec::new(),
			thumbs,
		}
	}
}

/// A page on its way.
struct Fetch {
	/// The rows asked for.
	range:  Range<usize>,
	/// Its op.
	ticket: Ticket,
}

/// One query's rows for a grid; see the module docs.
pub struct QueryModel {
	/// Its id with the engine.
	model:       u32,
	/// What it shows.
	source:      Option<Source>,
	/// The current generation (older paged reads are stale).
	generation:  u64,
	/// Column names (from the first page).
	columns:     Vec<String>,
	/// Declared types.
	decltypes:   Vec<Option<String>>,
	/// Loaded rows (each with `source.offset` leading values).
	cache:       RowCache<Vec<Value>>,
	/// The thumbnails of each loaded row's cells: (value in row, key).
	thumb_of:    RowCache<Vec<(usize, u64)>>,
	/// While a restart keeps the old rows on screen, their count. A count
	/// arriving for the new query belongs to `count`, even before its page.
	kept_count:  Option<RowCount>,
	/// The row count.
	count:       Option<RowCount>,
	/// Pages in flight.
	fetches:     Vec<Fetch>,
	/// A small ready page was consumed during grid binding; the ordinary
	/// poll must still publish it to the other consumers.
	grid_landed: bool,
	/// Coalesces viewport and explicit bulk demand behind one page ticket.
	demand:      PageDemand,
	/// The count in flight.
	counting:    Option<Ticket>,
	/// The last failure.
	error:       Option<String>,
	/// Thumbnails decoded, waiting for the UI.
	new_thumbs:  Vec<(u64, Thumb)>,
	/// Registered thumbnails by key.
	thumbs:      HashMap<u64, ImageKey>,
	/// When the query started.
	started:     Option<Instant>,
	/// Time to the first page.
	first_page:  Option<Duration>,
	/// Bumped whenever rows, columns or the count change.
	seq:         u64,
	/// Sorted disjoint row runs since the grid's last refresh. `None`
	/// requires a full refresh (and tracks no ranges while inactive).
	grid_rows:   Option<SmallVec<[Range<usize>; 2]>>,
}

impl Default for QueryModel {
	fn default() -> Self {
		Self {
			model:       NEXT_MODEL.fetch_add(1, Ordering::Relaxed),
			source:      None,
			generation:  0,
			columns:     Vec::new(),
			decltypes:   Vec::new(),
			cache:       RowCache::default(),
			thumb_of:    RowCache::default(),
			kept_count:  None,
			count:       None,
			fetches:     Vec::new(),
			grid_landed: false,
			demand:      PageDemand::default(),
			counting:    None,
			error:       None,
			new_thumbs:  Vec::new(),
			thumbs:      HashMap::new(),
			started:     None,
			first_page:  None,
			seq:         0,
			grid_rows:   None,
		}
	}
}

impl QueryModel {
	/// An empty model (no query).
	pub fn new() -> Self {
		Self::default()
	}

	/// Shows `source`'s rows: drops what is in flight (the engine skips
	/// the older generation's queued reads), then loads the first page and
	/// counts. With `keep`, the rows shown stay until the first page
	/// arrives.
	pub fn start(&mut self, db: &dyn Engine, source: Source, keep: bool) {
		self.generation += 1;
		let generation = self.generation;
		db.stale(self.model, generation);
		self.fetches.clear();
		self.grid_landed = false;
		self.demand = PageDemand::default();
		self.counting = None;
		self.error = None;
		self.first_page = None;
		self.started = Some(Instant::now());
		if keep
			&& self
				.source
				.as_ref()
				.is_some_and(|s| s.offset == source.offset)
		{
			self.kept_count = Some(self.count());
		} else {
			self.cache.clear();
			self.thumb_of.clear();
			self.kept_count = None;
			self.columns.clear();
			self.decltypes.clear();
		}
		self.count = None;
		self.invalidate_grid();
		let first = 0..db.chunk(source.chunk);
		tracing::debug!(generation, keep, chunk = first.end, "browse query started");
		self.source = Some(source);
		// Rows kept on screen are replaced by the whole page at once, never
		// by its first rows with the rest gone.
		let ahead = self.kept_count.is_none().then_some(AHEAD);
		self.fetch(db, first, ahead, "first");
		self.count_rows(db);
		self.seq += 1;
	}

	/// Forgets the query (nothing shows); `db`, when given, skips its
	/// queued reads.
	pub fn clear(&mut self, db: Option<&dyn Engine>) {
		let generation = self.generation + 1;
		if let Some(db) = db {
			db.stale(self.model, generation);
		}
		*self = Self { model: self.model, generation, seq: self.seq + 1, ..Self::default() };
	}

	/// Applies paging/thumbnail preferences to an already-running query.
	pub fn sync_paging(&mut self, db: &dyn Engine, settings: &SqliteSettings) {
		let Some(source) = self.source.as_mut() else {
			return;
		};
		let paging = Source::paging(settings);
		if (source.chunk, source.limit, source.thumbs) != paging {
			(source.chunk, source.limit, source.thumbs) = paging;
			let updated = source.clone();
			self.start(db, updated, true);
		}
	}

	/// Repaint every mounted row on the next grid sync. Does not advance
	/// `seq`: other readers did not acquire different data.
	pub fn invalidate_grid(&mut self) {
		self.grid_rows = None;
	}

	/// The grid needs a full refresh, even if the data sequence is unchanged.
	pub fn grid_invalidated(&self) -> bool {
		self.grid_rows.is_none()
	}

	/// Takes this grid's damage without consuming any other reader's sequence.
	pub fn take_grid_rows(&mut self) -> Option<SmallVec<[Range<usize>; 2]>> {
		self.grid_rows.replace(SmallVec::new())
	}

	fn dirty_rows(&mut self, mut rows: Range<usize>) {
		let Some(runs) = &mut self.grid_rows else {
			return;
		};
		if rows.is_empty() {
			return;
		}
		let first = runs.partition_point(|run| run.end < rows.start);
		let past = first + runs[first..].partition_point(|run| run.start <= rows.end);
		if first == past {
			runs.insert(first, rows);
		} else {
			rows.start = rows.start.min(runs[first].start);
			rows.end = rows.end.max(runs[past - 1].end);
			runs[first] = rows;
			runs.drain(first + 1..past);
		}
	}

	/// Queues the count.
	fn count_rows(&mut self, db: &dyn Engine) {
		let Some(source) = &self.source else {
			return;
		};
		self.counting = Some(db.submit(Op::Count {
			snapshot:   source.snapshot,
			model:      self.model,
			generation: self.generation,
			sql:        source.sql.clone(),
			count_sql:  source.count_sql.clone(),
			whole:      source.whole.clone(),
		}));
	}

	/// Queues a page of `range`, its first `ahead` rows sent ahead when
	/// given.
	fn fetch(&mut self, db: &dyn Engine, range: Range<usize>, ahead: Option<u64>, origin: &str) {
		let Some(source) = &self.source else {
			return;
		};
		if range.is_empty() || !self.fetches.is_empty() {
			return;
		}
		let ticket = db.submit(Op::Page {
			snapshot: source.snapshot,
			model: self.model,
			generation: self.generation,
			sql: source.sql.clone(),
			start: u64::try_from(range.start).unwrap_or(u64::MAX),
			asked: u64::try_from(range.len()).unwrap_or(u64::MAX),
			lead: u32::try_from(source.offset).unwrap_or(u32::MAX),
			encoding: source.encoding.map(|e| e.name().to_owned()),
			thumbs: source.thumbs,
			ahead,
		});
		tracing::debug!(model = self.model, generation = self.generation, ticket, origin, in_flight = 1, start = range.start, rows = range.len(), "browse page queued");
		self.fetches.push(Fetch { range, ticket });
	}

	/// Takes landed pages and the count from `inbox`; whether anything
	/// changed.
	pub fn poll(&mut self, inbox: &mut Inbox) -> bool {
		std::mem::take(&mut self.grid_landed) | self.take_replies(inbox)
	}

	/// Use a completed viewport-sized read as soon as the grid asks for its
	/// rows, rather than waiting for the next poll to replace the skeletons.
	/// Never waits for a read or moves bulk, count or replacement work into
	/// input. Whether rows landed (the grid then wants a refresh).
	pub(in crate::view::sqlite) fn bind_ready(
		&mut self,
		db: Option<&dyn Engine>,
		inbox: &mut Inbox,
	) -> bool {
		let [fetch] = self.fetches.as_slice() else {
			return false;
		};
		if fetch.range.len() as u64 > AHEAD
			|| self.counting.is_some()
			|| self.kept_count.is_some()
			|| !matches!(self.count, Some(RowCount::Complete(_)))
		{
			return false;
		}
		let Some(db) = db.filter(|db| !db.busy()) else {
			return false;
		};
		inbox.fill(db);
		let landed = self.take_replies(inbox);
		self.grid_landed |= landed;
		landed
	}

	fn take_replies(&mut self, inbox: &mut Inbox) -> bool {
		let mut changed = false;
		let parts: Vec<Page> = self
			.fetches
			.iter()
			.flat_map(|fetch| inbox.take_parts(fetch.ticket))
			.collect();
		for part in parts {
			changed = true;
			self.land(part);
		}
		let mut i = 0;
		while i < self.fetches.len() {
			let Some(reply) = inbox.take_ticket(self.fetches[i].ticket) else {
				i += 1;
				continue;
			};
			self.fetches.remove(i);
			changed = true;
			match reply {
				Reply::Paged(Ok(page)) => self.land(page),
				Reply::Paged(Err(Failed::Sql(message))) => {
					tracing::warn!("browse page failed");
					self.demand = PageDemand::default();
					self.error = Some(message);
				},
				Reply::Paged(Err(Failed::Stale)) => {},
				other => tracing::warn!(?other, "a page got an unexpected reply"),
			}
		}
		if let Some(reply) = inbox.take(&mut self.counting) {
			changed = true;
			let Reply::Counted(result) = reply else {
				tracing::warn!(?reply, "the count got an unexpected reply");
				return changed;
			};
			match result {
				Ok(n) => {
					tracing::debug!(rows = n, "browse count landed");
					self.count = Some(RowCount::Complete(usize::try_from(n).unwrap_or(usize::MAX)));
					self.seq += 1;
				},
				Err(Failed::Sql(message)) => {
					tracing::warn!("browse count failed");
					self.demand = PageDemand::default();
					self.error = Some(message);
				},
				Err(Failed::Stale) => {},
			}
		}
		changed
	}

	/// Puts a page in the cache.
	fn land(&mut self, page: Page) {
		if self.kept_count.take().is_some() {
			self.cache.clear();
			self.thumb_of.clear();
			self.invalidate_grid();
		}
		if self.first_page.is_none() {
			self.first_page = self.started.map(|s| s.elapsed());
		}
		if self.columns != page.columns || self.decltypes != page.decltypes {
			self.columns = page.columns;
			self.decltypes = page.decltypes;
			self.invalidate_grid();
		}
		let start = usize::try_from(page.start).unwrap_or(usize::MAX);
		let end = start + page.rows.len();
		let mut thumb_of: Vec<Vec<(usize, u64)>> = vec![Vec::new(); page.rows.len()];
		for (row, col, key) in page.thumb_of {
			let (row, col) = (usize::try_from(row), usize::try_from(col));
			if let (Ok(row), Ok(col)) = (row, col)
				&& let Some(cells) = thumb_of.get_mut(row)
			{
				cells.push((col, key));
			}
		}
		for (i, (row, thumbs)) in page.rows.into_iter().zip(thumb_of).enumerate() {
			self.cache.set(start + i, row);
			self.thumb_of.set(start + i, thumbs);
		}
		self.new_thumbs.extend(page.thumbs);
		self.dirty_rows(start..end);
		self.count = Some(match self.count {
			// The data ended in this page, whatever an older count said.
			_ if page.end => RowCount::Complete(end),
			Some(RowCount::Complete(n)) => RowCount::Complete(n),
			Some(RowCount::Partial(n)) => RowCount::Partial(n.max(end)),
			Some(RowCount::Unknown) | None => RowCount::Partial(end),
		});
		self.seq += 1;
	}

	/// Registers decoded thumbnails with the UI owned by `owner` (call from a
	/// sync).
	pub fn take_thumbs(&mut self, ui: &mut Document, owner: NodeId) -> bool {
		if self.new_thumbs.is_empty() {
			return false;
		}
		for (hash, thumb) in self.new_thumbs.drain(..) {
			self.thumbs.entry(hash).or_insert_with(|| {
				ui.add_image_for(owner, ImageData {
					width:  thumb.width,
					height: thumb.height,
					format: ImageFormat::Rgba8Premul,
					bytes:  thumb.bytes,
				})
			});
		}
		self.seq += 1;
		true
	}

	/// Only the newest viewport is actionable. Do not submit another
	/// read while a page is in progress, even for a different range.
	pub fn need(&mut self, db: &dyn Engine, rows: Range<usize>) {
		if self.source.is_none() || rows.is_empty() || self.kept_count.is_some() {
			return;
		}
		self.demand.see(rows, self.fetches.is_empty());
		self.follow_up(db);
	}

	/// Explicit full loads are streamed one page at a time. The next
	/// page is planned from the actual cache, including short replies.
	pub fn load_all(&mut self, db: &dyn Engine) {
		if self.source.is_some() {
			self.demand.all();
			self.follow_up(db);
		}
	}

	/// After a page/count lands, service the most recent demand, never
	/// fan the whole table into the shared connection's FIFO.
	pub fn follow_up(&mut self, db: &dyn Engine) {
		let Some(source) = &self.source else { return };
		if self.kept_count.is_some() {
			return;
		}
		let total = match self.count {
			Some(RowCount::Complete(n)) => Some(n.min(source.limit)),
			_ => None,
		};
		if let Some((page, kind)) = self.demand.next(&self.cache, !self.fetches.is_empty(), db.chunk(source.chunk), total) {
			use stencil_db::sqlite::rows::PageDemandKind::*;
			self.fetch(db, page, None, match kind {
				Viewport => "viewport",
				ReadAhead => "prefetch",
				Bulk => "bulk",
			});
		}
	}

	/// Yield this model's ordinary Browse reads to foreground SQL. The
	/// worker abandons queued pages by generation and interrupts only a
	/// matching active read. Never discard rows that already landed.
	pub fn yield_reads(&mut self, db: &dyn Engine) {
		self.demand = PageDemand::default();
		if self.fetches.is_empty() && self.counting.is_none() {
			return;
		}
		self.generation += 1;
		db.stale(self.model, self.generation);
		if self.kept_count.is_some() || self.first_page.is_none() || self.counting.is_some() {
			// Initialization must restart when the tab is shown again.
			self.source = None;
		}
		self.fetches.clear();
		self.counting = None;
		self.invalidate_grid();
	}
	/// Identity of the current result (a deferred selection must not cross a restart).
	pub const fn generation(&self) -> u64 {
		self.generation
	}

	/// Whether jobs are in flight.
	pub const fn busy(&self) -> bool {
		self.grid_landed || !self.fetches.is_empty() || self.counting.is_some()
	}

	/// The last failure (SQLite's message).
	pub fn error(&self) -> Option<&str> {
		self.error.as_deref()
	}

	/// Whether a query is shown.
	pub const fn is_started(&self) -> bool {
		self.source.is_some()
	}

	/// What it shows.
	pub const fn source(&self) -> Option<&Source> {
		self.source.as_ref()
	}

	/// The rows a grid shows: the count clipped at the rows limit (rows
	/// seen so far while counting).
	pub fn rows(&self) -> usize {
		let limit = self.source.as_ref().map_or(usize::MAX, |s| s.limit);
		match self.count() {
			RowCount::Complete(n) | RowCount::Partial(n) => n.min(limit),
			RowCount::Unknown => 0,
		}
	}

	/// How sure the count is.
	pub fn count(&self) -> RowCount {
		self.kept_count.or(self.count).unwrap_or(RowCount::Unknown)
	}

	/// Whether the rows limit cut the rows shown.
	pub fn clipped(&self) -> bool {
		let limit = self.source.as_ref().map_or(usize::MAX, |s| s.limit);
		matches!(self.count(), RowCount::Complete(n) if n > limit)
	}

	/// Whether every row shown is loaded.
	pub fn complete(&self) -> bool {
		self.kept_count.is_none()
			&& matches!(self.count, Some(RowCount::Complete(_)))
			&& self.cache.missing(0..self.rows()).is_empty()
	}

	/// The column names.
	pub fn columns(&self) -> &[String] {
		let offset = self.offset().min(self.columns.len());
		&self.columns[offset..]
	}

	/// The columns' declared types.
	pub fn decltypes(&self) -> &[Option<String>] {
		let offset = self.offset().min(self.decltypes.len());
		&self.decltypes[offset..]
	}

	/// Leading values per row that are not columns.
	pub fn offset(&self) -> usize {
		self.source.as_ref().map_or_default(|s| s.offset)
	}

	/// Row `r` with its leading values, if loaded.
	pub fn row(&self, r: usize) -> Option<&[Value]> {
		self.cache.get(r).map(Vec::as_slice)
	}

	/// Row `r`'s leading value `i` (the browse rowid is 0).
	pub fn lead(&self, r: usize, i: usize) -> Option<&Value> {
		self.cache.get(r)?.get(i)
	}

	/// Column `c` of row `r`, if loaded.
	pub fn value(&self, r: usize, c: usize) -> Option<&Value> {
		self.cache.get(r)?.get(self.offset() + c)
	}

	/// The loaded rows.
	pub const fn cache(&self) -> &RowCache<Vec<Value>> {
		&self.cache
	}

	/// Bumped whenever what it shows changed.
	pub const fn seq(&self) -> u64 {
		self.seq
	}

	/// Time from the start to the first page.
	pub const fn first_page(&self) -> Option<Duration> {
		self.first_page
	}

	/// Sets column `c` of row `r` (an edit shown before the refetch).
	pub fn set_value(&mut self, r: usize, c: usize, value: Value) {
		let offset = self.offset();
		if let Some(slot) = self
			.cache
			.get_mut(r)
			.and_then(|row| row.get_mut(offset + c))
		{
			*slot = value;
			if let Some(thumbs) = self.thumb_of.get_mut(r) {
				thumbs.retain(|(col, _)| *col != offset + c);
			}
			self.dirty_rows(r..r + 1);
			self.seq += 1;
		}
	}

	/// Sets row `r`'s leading value `i` (a new rowid after a key edit).
	pub fn set_lead(&mut self, r: usize, i: usize, value: Value) {
		if let Some(slot) = self.cache.get_mut(r).and_then(|row| row.get_mut(i)) {
			*slot = value;
			self.dirty_rows(r..r + 1);
			self.seq += 1;
		}
	}

	/// A local edit changes the count of the rows it edited, not the
	/// count already received for a query about to replace them.
	fn set_visible_count(&mut self, count: RowCount) {
		if let Some(kept) = &mut self.kept_count {
			*kept = count;
		} else {
			self.count = Some(count);
		}
	}

	/// Inserts `row` at `r` (a new record), counting it.
	pub fn insert_row(&mut self, r: usize, row: Vec<Value>) {
		self.invalidate_grid();
		self.cache.insert(r, row);
		self.thumb_of.insert(r, Vec::new());
		self.set_visible_count(match self.count() {
			RowCount::Complete(n) => RowCount::Complete(n + 1),
			RowCount::Partial(n) => RowCount::Partial(n + 1),
			RowCount::Unknown => RowCount::Partial(r + 1),
		});
		self.seq += 1;
	}

	/// Removes row `r` (a deleted record), uncounting it.
	pub fn erase_row(&mut self, r: usize) {
		self.invalidate_grid();
		self.cache.erase(r);
		self.thumb_of.erase(r);
		self.set_visible_count(match self.count() {
			RowCount::Complete(n) => RowCount::Complete(n.saturating_sub(1)),
			RowCount::Partial(n) => RowCount::Partial(n.saturating_sub(1)),
			RowCount::Unknown => RowCount::Unknown,
		});
		self.seq += 1;
	}

	/// Column `c`'s class by affinity, when the source gives one.
	pub fn affinity(&self, c: usize) -> Option<Class> {
		self
			.source
			.as_ref()
			.and_then(|s| s.affinity.get(c).copied().flatten())
	}

	/// Whether column `c`'s value in row `r` shows as binary.
	pub fn is_binary(&self, r: usize, c: usize) -> bool {
		let encoding = self.source.as_ref().and_then(|s| s.encoding);
		self
			.value(r, c)
			.is_some_and(|v| data::value_is_binary(v, encoding))
	}

	/// Cell (`r`, `c`) as the grid shows it (see the module docs).
	pub fn cell<'a>(&'a self, display: &'a Display, r: usize, c: usize) -> Cell<'a> {
		let value = self.value(r, c);
		let ordinary_kind = || match self.affinity(c).or_else(|| value.map(Value::class)) {
			Some(Class::Integer | Class::Real) => CellKind::Number,
			_ => CellKind::Plain,
		};
		let Some(value) = value else {
			return Cell::loading(ordinary_kind());
		};
		let encoding = self.source.as_ref().and_then(|s| s.encoding);
		match value {
			Value::Null => Cell::new(display.null_text.as_str(), CellKind::Absent),
			v if data::value_is_binary(v, encoding) => {
				let mut cell = Cell::new(display.blob_text.as_str(), CellKind::Binary);
				if display.image_preview {
					let at = self.offset() + c;
					cell.image = self
						.thumb_of
						.get(r)
						.and_then(|cells| cells.iter().find(|(col, _)| *col == at))
						.and_then(|(_, key)| self.thumbs.get(key))
						.copied();
				}
				cell
			},
			v => Cell::new(truncated(v.display_text(), display.symbol_limit), ordinary_kind()),
		}
	}

	/// The full text an inline editor starts from.
	pub fn edit_text(&self, r: usize, c: usize) -> Cow<'_, str> {
		self.value(r, c).map_or(Cow::Borrowed(""), Value::text)
	}
}

/// `text` cut after `limit` characters with ` ...` (DB4S's symbol limit).
pub fn truncated(text: Cow<'_, str>, limit: usize) -> Cow<'_, str> {
	match text.char_indices().nth(limit) {
		Some((at, _)) => Cow::Owned(format!("{} ...", &text[..at])),
		None => text,
	}
}

/// A read-only grid model over a [`QueryModel`] (the Execute SQL results).
pub struct Plain<'a> {
	/// The rows.
	pub model:   &'a QueryModel,
	/// How cells read.
	pub display: &'a Display,
}

impl GridModel for Plain<'_> {
	fn rows(&self) -> usize {
		self.model.rows()
	}

	fn columns(&self) -> usize {
		self.model.columns().len()
	}

	fn header(&self, col: usize) -> Header<'_> {
		Header::new(self.model.columns().get(col).map_or_default(String::as_str))
	}

	fn cell(&self, row: usize, col: usize) -> Cell<'_> {
		self.model.cell(self.display, row, col)
	}

	fn edit_mode(&self, _row: usize, _col: usize) -> stencil_kit::grid::EditMode {
		stencil_kit::grid::EditMode::ReadOnly
	}

	fn edit_text(&self, row: usize, col: usize) -> Cow<'_, str> {
		self.model.edit_text(row, col)
	}
}

#[cfg(test)]
mod tests {
	use stencil_db::sqlite::{Class, Db, Value};

	use super::{CellKind, Display, QueryModel, RowCount, Source, truncated};
	use crate::view::sqlite::{Inbox, memory_db};

	/// A memory database with `n` rows in `t(a)`.
	fn db(n: usize) -> Db {
		memory_db(&format!(
			"CREATE TABLE t(a); WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM c WHERE \
			 i<{n}) INSERT INTO t SELECT i FROM c;"
		))
	}

	fn source(chunk: usize) -> Source {
		Source {
			sql: String::from("SELECT rowid, a FROM t"),
			snapshot: None,
			count_sql: None,
			whole: None,
			offset: 1,
			encoding: None,
			chunk,
			limit: 10_000_000,
			affinity: Vec::new(),
			thumbs: false,
		}
	}

	/// Polls until nothing is in flight.
	fn settle(m: &mut QueryModel, db: &Db) {
		let mut inbox = Inbox::default();
		while m.busy() {
			db.settle();
			inbox.fill(db);
			m.poll(&mut inbox);
			m.follow_up(db);
		}
	}

	#[test]
	fn missing_cells_use_column_affinity_but_loaded_exceptions_keep_their_ink() {
		use CellKind::{Absent, Binary, Number, Plain};

		let mut model = QueryModel::new();
		model.source = Some(Source {
			offset: 0,
			affinity: vec![Some(Class::Integer), None, Some(Class::Integer), Some(Class::Real)],
			..source(1)
		});
		let display = Display::default();
		let kinds = |model: &QueryModel, loading| {
			[0, 1, 2, 3].map(|c| {
				let cell = model.cell(&display, 0, c);
				assert_eq!(cell.loading, loading);
				cell.kind
			})
		};
		assert_eq!(kinds(&model, true), [Number, Plain, Number, Number]);

		model.cache.set(0, vec![
			Value::Integer(1),
			Value::Real(2.5),
			Value::Null,
			Value::Blob(vec![0]),
		]);
		assert_eq!(kinds(&model, false), [Number, Number, Absent, Binary]);
	}

	#[test]
	fn pages_load_around_the_view_and_the_count_completes() {
		let db = db(1000);
		let mut m = QueryModel::new();
		m.start(&db, source(100), false);
		assert_eq!(m.count(), RowCount::Unknown);
		settle(&mut m, &db);
		assert_eq!(m.count(), RowCount::Complete(1000));
		assert_eq!(m.columns(), ["a"]);
		assert_eq!(m.value(99, 0), Some(&Value::Integer(100)));
		assert_eq!(m.value(500, 0), None);
		m.need(&db, 500..510);
		settle(&mut m, &db);
		assert_eq!(m.value(505, 0), Some(&Value::Integer(506)));
		assert!(!m.complete());
		m.load_all(&db);
		settle(&mut m, &db);
		assert!(m.complete());
	}

	#[test]
	fn binding_a_completed_page_preserves_the_wake_and_other_consumers_replies() {
		let db = db(200);
		let mut first = QueryModel::new();
		let mut other = QueryModel::new();
		first.start(&db, source(32), false);
		settle(&mut first, &db);
		first.need(&db, 104..112);
		other.start(&db, source(32), false);
		db.settle();

		let mut inbox = Inbox::default();
		first.bind_ready(Some(&db), &mut inbox);
		assert_eq!(first.value(104, 0), Some(&Value::Integer(105)));
		assert!(first.poll(&mut inbox), "controls must still see the arrival");
		assert!(!first.poll(&mut inbox), "publish a page only once");
		assert!(other.poll(&mut inbox));
		assert_eq!(other.count(), RowCount::Complete(200));
		assert_eq!(other.value(0, 0), Some(&Value::Integer(1)));
	}

	#[test]
	fn continuous_scroll_has_the_next_page_before_its_first_row_shows() {
		let db = db(200);
		let mut m = QueryModel::new();
		m.start(&db, source(64), false);
		settle(&mut m, &db);
		m.need(&db, 0..24);
		m.need(&db, 22..46);
		m.need(&db, 48..72); // Cross the edge while read-ahead is still in flight.
		settle(&mut m, &db);
		assert_eq!(m.value(64, 0), Some(&Value::Integer(65)));
		assert_eq!(m.value(111, 0), Some(&Value::Integer(112)));
		assert_eq!(m.value(112, 0), None);
	}

	#[test]
	fn page_damage_joins_adjacent_arrivals_without_repainting_gaps() {
		let db = db(100);
		let mut m = QueryModel::new();
		m.start(&db, source(10), false);
		settle(&mut m, &db);
		assert!(m.take_grid_rows().is_none());
		for rows in [70..80, 20..30, 30..40] {
			m.need(&db, rows);
			settle(&mut m, &db); // Three landed pages, not three queued viewports.
		}
		m.set_value(4, 0, Value::Integer(999));
		m.set_lead(30, 0, Value::Integer(888));
		let seq = m.seq();
		assert_eq!(m.take_grid_rows().unwrap().as_slice(), [4..5, 20..40, 70..80]);
		assert_eq!(m.value(4, 0), Some(&Value::Integer(999)));
		assert_eq!(m.value(40, 0), None);
		assert_eq!(m.seq(), seq, "grid consumption must not hide a change from other readers");
	}

	#[test]
	fn a_byte_capped_page_marks_only_delivered_rows_and_releases_the_suffix() {
		let db = db(100);
		let mut m = QueryModel::new();
		m.start(&db, source(10), false);
		settle(&mut m, &db);
		let _ = m.take_grid_rows();
		m.need(&db, 30..40);
		let ticket = m.fetches[0].ticket;
		db.settle();
		let mut inbox = Inbox::default();
		inbox.fill(&db);
		let Some(super::Reply::Paged(Ok(page))) = inbox.replies.get_mut(&ticket) else {
			panic!("missing page reply");
		};
		page.rows.truncate(3); // A wire byte cap, not the end of the data.
		m.poll(&mut inbox);
		assert_eq!(m.take_grid_rows().unwrap().as_slice(), [30..33]);
		m.need(&db, 30..40);
		settle(&mut m, &db);
		assert_eq!(m.take_grid_rows().unwrap().as_slice(), [33..40]);
		assert_eq!(m.value(39, 0), Some(&Value::Integer(40)));
	}

	#[test]
	fn same_shape_replacement_discards_stale_pages_even_when_the_count_lands_first() {
		let db = db(100);
		let mut m = QueryModel::new();
		m.start(&db, source(10), false);
		settle(&mut m, &db);
		m.need(&db, 50..60);
		settle(&mut m, &db);
		let _ = m.take_grid_rows();
		// Hold a successful old-generation page across the restart.
		m.need(&db, 70..80);
		db.settle();
		let mut inbox = Inbox::default();
		inbox.fill(&db);
		let mut replacement = source(10);
		replacement.sql = String::from("SELECT rowid, a * 2 AS a FROM t");
		m.start(&db, replacement, true);
		assert!(m.take_grid_rows().is_none(), "starting a new query invalidates its presentation");
		db.settle();
		inbox.fill(&db);
		let ticket = m.fetches[0].ticket;
		let first = inbox.replies.remove(&ticket).unwrap();
		m.poll(&mut inbox);
		assert_eq!(m.value(55, 0), Some(&Value::Integer(56)), "keep the old rows until replacement");
		assert_eq!(m.value(75, 0), None, "never install the stale reply");
		inbox.replies.insert(ticket, first);
		m.poll(&mut inbox);
		// One more new page before the grid syncs must not downgrade the
		// replacement to a row repaint, or the old row 55 stays on screen.
		m.need(&db, 20..30);
		settle(&mut m, &db);
		assert_eq!(m.columns(), ["a"]);
		assert_eq!(m.count(), RowCount::Complete(100));
		assert_eq!(m.value(25, 0), Some(&Value::Integer(52)));
		assert_eq!(m.value(55, 0), None);
		assert!(m.take_grid_rows().is_none());
	}

	#[test]
	fn a_first_page_lands_in_two_parts_without_a_gap() {
		let db = db(5000);
		let mut m = QueryModel::new();
		m.start(&db, source(1000), false);
		settle(&mut m, &db);
		for (row, value) in [(0, 1), (255, 256), (256, 257), (999, 1000)] {
			assert_eq!(m.value(row, 0), Some(&Value::Integer(value)), "row {row}");
		}
		assert_eq!(m.value(1000, 0), None);
		assert_eq!(m.cache().loaded(), 1000);
		assert_eq!(m.count(), RowCount::Complete(5000));
	}

	#[test]
	fn the_rows_limit_clips() {
		let db = db(30);
		let mut m = QueryModel::new();
		let mut s = source(10);
		s.limit = 20;
		m.start(&db, s, false);
		settle(&mut m, &db);
		assert_eq!(m.rows(), 20);
		assert_eq!(m.count(), RowCount::Complete(30));
		assert!(m.clipped());
	}

	#[test]
	fn a_restart_keeps_old_rows_until_its_first_page_and_drops_stale_jobs() {
		let db = db(50);
		let mut m = QueryModel::new();
		m.start(&db, source(10), false);
		settle(&mut m, &db);
		assert_eq!(m.value(0, 0), Some(&Value::Integer(1)));
		let mut s = source(10);
		s.sql = String::from("SELECT rowid, a * 2 FROM t");
		m.start(&db, s.clone(), true);
		assert_eq!(m.value(0, 0), Some(&Value::Integer(1)), "old rows stay");
		m.start(&db, s, true);
		settle(&mut m, &db);
		assert_eq!(m.value(0, 0), Some(&Value::Integer(2)));
	}

	#[test]
	fn the_symbol_limit_cuts_text() {
		assert_eq!(truncated("abcdef".into(), 3), "abc ...");
		assert_eq!(truncated("abc".into(), 3), "abc");
		assert_eq!(truncated("ééé".into(), 2), "éé ...");
	}
	#[test]
	fn stale_viewport_and_deferred_bulk_do_not_cross_yield_to_execute() {
		let db = db(1_000);
		let mut m = QueryModel::new();
		m.start(&db, source(10), false);
		settle(&mut m, &db);
		m.load_all(&db);
		for i in 1..=126 {
			let row = 100 + i * 4;
			m.need(&db, row..row + 4);
			assert_eq!(m.fetches.len(), 1);
		}
		// Hold an already successful page across the user switching to Execute.
		db.settle();
		let mut inbox = Inbox::default();
		inbox.fill(&db);
		m.yield_reads(&db);
		m.poll(&mut inbox);
		m.follow_up(&db);
		assert!(!m.busy());
		assert_eq!(m.cache.loaded(), 10);
		assert_eq!(m.count(), RowCount::Complete(1000));
		m.need(&db, 810..819);
		settle(&mut m, &db);
		assert_eq!(m.value(815, 0), Some(&Value::Integer(816)));
		assert!(!m.complete());
	}

}
