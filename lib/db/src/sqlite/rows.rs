//! A sparse cache of a query's rows, filled page by page (DB4S `RowCache`).
//!
//! The browse grid knows how many rows a query has long before it has
//! them: rows arrive in pages around what is on screen, so the cache holds
//! sorted runs ("segments") of loaded rows with gaps between them. It
//! behaves like a `Vec<Option<T>>` without storing the gaps: inserting or
//! erasing a row shifts every later row, as adding or deleting a record
//! does. Loaded rows are never evicted; a new query starts a new cache.

use std::ops::Range;

/// How many rows a page load fetches by default (DB4S `db/prefetchsize`).
pub const DEFAULT_CHUNK: usize = 50_000;

/// The reason to issue a page. Kept separate for content-free queue tracing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageDemandKind {
	/// Rows the grid currently mounts.
	Viewport,
	/// One adjacent page while the user scrolls.
	ReadAhead,
	/// An explicit request to finish the cache.
	Bulk,
}

/// A one-slot mailbox, not a queue of scroll positions. The caller owns
/// the single outstanding page ticket; while it is pending, new requests
/// only update this state. Recompute gaps from delivered rows, not from
/// the requested range (a transport can return a byte-limited prefix).
#[derive(Default)]
pub struct PageDemand {
	visible: Option<Range<usize>>,
	last: Option<usize>,
	direction_from: Option<usize>,
	bulk: bool,
}

impl PageDemand {
	/// Replace any older unserved viewport. Only speculate on an idle grid.
	pub fn see(&mut self, rows: Range<usize>, idle: bool) {
		self.direction_from = self.last.replace(rows.start).filter(|_| idle);
		self.visible = Some(rows);
	}

	/// Request full coverage. Repeated calls are idempotent.
	pub fn all(&mut self) {
		self.bulk = true;
	}

	/// Return at most one not-yet-loaded page, and none while a ticket
	/// is outstanding. The latest real viewport wins over bulk loading.
	pub fn next<T>(
		&mut self,
		cache: &RowCache<T>,
		in_flight: bool,
		chunk: usize,
		total: Option<usize>,
	) -> Option<(Range<usize>, PageDemandKind)> {
		if in_flight {
			return None;
		}
		let chunk = chunk.max(1);
		if let Some(visible) = self.visible.take() {
			let previous = self.direction_from.take();
			if let Some(window) = cache.needed(visible.clone(), chunk, total) {
				// Start with the first missing mounted row, rather than
				// refetching a run inside a large window.
				let shown = visible.start..visible.end.min(total.unwrap_or(usize::MAX));
				if let Some(missing) = cache.first_gap(shown) {
					let lower = window.start.max(missing.start.saturating_sub(chunk - 1));
					let start = cache.beyond(missing.start).checked_sub(1)
						.map_or(lower, |i| lower.max(cache.segments[i].end()));
					let range = cache.first_gap(start..window.end)?;
					let end = range.end.min(range.start.saturating_add(chunk));
					self.visible = Some(visible);
					return Some((range.start..end, PageDemandKind::Viewport));
				}
			} else if !self.bulk && let (Some(previous), Some(total)) = (previous, total)
				&& let Some(page) = cache.prefetch(visible, previous, chunk, total)
			{
				return Some((page, PageDemandKind::ReadAhead));
			}
		}
		if self.bulk && let Some(total) = total {
			if let Some(gap) = cache.first_gap(0..total) {
				return Some((gap.start..gap.end.min(gap.start.saturating_add(chunk)), PageDemandKind::Bulk));
			}
			self.bulk = false;
		}
		None
	}
}

/// Contiguous loaded rows starting at `begin`.
#[derive(Clone, Debug, PartialEq)]
struct Segment<T> {
	begin: usize,
	rows:  Vec<T>,
}

impl<T> Segment<T> {
	const fn end(&self) -> usize {
		self.begin + self.rows.len()
	}
}

/// Loaded rows by position, with gaps for rows not loaded yet. The browse
/// view keeps one per query; the worker's pages go in through
/// [`Self::set`], the grid reads through [`Self::get`].
#[derive(Clone, Debug, PartialEq)]
pub struct RowCache<T> {
	/// Non-overlapping, sorted by `begin`.
	segments: Vec<Segment<T>>,
}

impl<T> Default for RowCache<T> {
	fn default() -> Self {
		Self::new()
	}
}

impl<T> RowCache<T> {
	/// An empty cache.
	pub const fn new() -> Self {
		Self { segments: Vec::new() }
	}

	/// How many rows are loaded.
	pub fn loaded(&self) -> usize {
		self.segments.iter().map(|s| s.rows.len()).sum()
	}

	/// The loaded runs as row ranges, in order.
	pub fn runs(&self) -> impl Iterator<Item = Range<usize>> + '_ {
		self.segments.iter().map(|s| s.begin..s.end())
	}

	/// Index of the first segment starting after `pos` (DB4S
	/// `getSegmentBeyond`).
	fn beyond(&self, pos: usize) -> usize {
		self.segments.partition_point(|s| s.begin <= pos)
	}

	/// Index of the segment holding `pos`.
	fn holding(&self, pos: usize) -> Option<usize> {
		let i = self.beyond(pos).checked_sub(1)?;
		(pos < self.segments[i].end()).then_some(i)
	}

	/// Whether row `pos` is loaded.
	pub fn contains(&self, pos: usize) -> bool {
		self.holding(pos).is_some()
	}

	/// Row `pos`, if loaded.
	pub fn get(&self, pos: usize) -> Option<&T> {
		let s = &self.segments[self.holding(pos)?];
		s.rows.get(pos - s.begin)
	}

	/// Row `pos` for changing in place (a cell edit), if loaded.
	pub fn get_mut(&mut self, pos: usize) -> Option<&mut T> {
		let i = self.holding(pos)?;
		let s = &mut self.segments[i];
		s.rows.get_mut(pos - s.begin)
	}

	/// Stores row `pos`, replacing it when loaded (positions of other rows
	/// stay).
	pub fn set(&mut self, pos: usize, row: T) {
		let next = self.beyond(pos);
		if let Some(prev) = next.checked_sub(1) {
			let s = &mut self.segments[prev];
			let d = pos - s.begin;
			if d < s.rows.len() {
				s.rows[d] = row;
				return;
			}
			if d == s.rows.len() {
				s.rows.push(row);
				// Join the following run when this closed the gap.
				if self.segments.get(next).is_some_and(|n| n.begin == pos + 1) {
					let following = self.segments.remove(next);
					self.segments[prev].rows.extend(following.rows);
				}
				return;
			}
		}
		self
			.segments
			.insert(next, Segment { begin: pos, rows: vec![row] });
	}

	/// Inserts a row at `pos`, moving every row from `pos` on down by one
	/// (a new record).
	pub fn insert(&mut self, pos: usize, row: T) {
		let mut next = self.beyond(pos);
		match next.checked_sub(1).map(|prev| &mut self.segments[prev]) {
			Some(s) if pos - s.begin <= s.rows.len() => {
				let at = pos - s.begin;
				s.rows.insert(at, row);
			},
			_ => {
				self
					.segments
					.insert(next, Segment { begin: pos, rows: vec![row] });
				next += 1;
			},
		}
		for s in &mut self.segments[next..] {
			s.begin += 1;
		}
	}

	/// Removes row `pos`, moving every later row up by one (a deleted
	/// record); a row that was not loaded still closes its position.
	pub fn erase(&mut self, pos: usize) {
		let mut next = self.beyond(pos);
		if let Some(prev) = next.checked_sub(1) {
			let s = &mut self.segments[prev];
			let d = pos - s.begin;
			if d < s.rows.len() {
				s.rows.remove(d);
				if s.rows.is_empty() {
					self.segments.remove(prev);
					next = prev;
				}
			}
		}
		for s in &mut self.segments[next..] {
			s.begin -= 1;
		}
	}

	/// Forgets every row.
	pub fn clear(&mut self) {
		self.segments.clear();
	}

	/// `range` with its loaded rows trimmed from both ends (DB4S
	/// `smallestNonAvailableRange`): what to fetch to fill it. Loaded rows
	/// inside the result are fetched again. Empty when all is loaded.
	pub fn missing(&self, range: Range<usize>) -> Range<usize> {
		let Range { mut start, mut end } = range;
		while start < end {
			match self.holding(start) {
				Some(i) => start = self.segments[i].end(),
				None => break,
			}
		}
		while end > start {
			match self.holding(end - 1) {
				Some(i) => end = self.segments[i].begin,
				None => break,
			}
		}
		start..end.max(start)
	}

	/// First contiguous gap in a range. Binary-search the first segment
	/// instead of allocating all gaps, including for a million-row bulk read.
	fn first_gap(&self, range: Range<usize>) -> Option<Range<usize>> {
		let start = self.holding(range.start)
			.map_or(range.start, |i| self.segments[i].end());
		if start >= range.end {
			return None;
		}
		let end = self.segments.get(self.beyond(start)).map_or(range.end, |s| s.begin.min(range.end));
		Some(start..end)
	}

	/// The next uncached page in the direction a loaded viewport is moving,
	/// once less than a viewport (at most half a page) remains in its run.
	/// Read ahead at most two viewports, even when pages are large. A
	/// stationary viewport never speculates; reads stop at the next run and
	/// the query limit.
	pub fn prefetch(
		&self,
		visible: Range<usize>,
		previous: usize,
		chunk: usize,
		total: usize,
	) -> Option<Range<usize>> {
		let visible = visible.start..visible.end.min(total);
		if visible.is_empty() || visible.start == previous {
			return None;
		}
		let i = self.holding(visible.start)?;
		let run = &self.segments[i];
		if visible.end > run.end() {
			return None;
		}
		let chunk = chunk.min(visible.len().saturating_mul(2));
		let reach = visible.len().min(chunk / 2);
		let page = if visible.start > previous && run.end() - visible.end <= reach {
			let edge = run.end();
			let limit = self
				.segments
				.get(i + 1)
				.map_or(total, |next| next.begin.min(total));
			edge..edge.saturating_add(chunk).min(limit)
		} else if visible.start < previous && visible.start - run.begin <= reach {
			let edge = run.begin;
			let floor = i.checked_sub(1).map_or(0, |p| self.segments[p].end());
			edge.saturating_sub(chunk).max(floor)..edge
		} else {
			return None;
		};
		(!page.is_empty()).then_some(page)
	}

	/// The page to load so `visible` rows can show (DB4S
	/// `triggerCacheLoad`): a window of `chunk` rows centered on `visible`
	/// (always covering it; near the top it starts at row 0 and keeps its
	/// length), cut to `total` rows when the count is known, minus the rows
	/// loaded at its ends. `None` when `visible` is loaded.
	pub fn needed(
		&self,
		visible: Range<usize>,
		chunk: usize,
		total: Option<usize>,
	) -> Option<Range<usize>> {
		let visible = match total {
			Some(total) => visible.start.min(total)..visible.end.min(total),
			None => visible,
		};
		if visible.is_empty() || self.missing(visible.clone()).is_empty() {
			return None;
		}
		let center = visible.start.midpoint(visible.end);
		let half = chunk / 2;
		let start = center.saturating_sub(half).min(visible.start);
		let mut end = start.saturating_add(chunk).max(visible.end);
		if let Some(total) = total {
			end = end.min(total);
		}
		let page = self.missing(start..end);
		(!page.is_empty()).then_some(page)
	}
}

#[cfg(test)]
mod tests {
	use super::RowCache;

	fn runs(c: &RowCache<u32>) -> Vec<(usize, usize)> {
		c.runs().map(|r| (r.start, r.end)).collect()
	}

	#[test]
	fn set_fills_extends_and_joins_runs() {
		let mut c = RowCache::new();
		c.set(5, 5);
		c.set(6, 6);
		c.set(2, 2);
		assert_eq!(runs(&c), [(2, 3), (5, 7)]);
		c.set(3, 3);
		c.set(4, 4);
		assert_eq!(runs(&c), [(2, 7)]);
		c.set(4, 40);
		assert_eq!(c.get(4), Some(&40));
		assert_eq!(c.get(7), None);
		assert_eq!(c.get(1), None);
		assert_eq!(c.loaded(), 5);
		*c.get_mut(2).unwrap() = 20;
		assert_eq!(c.get(2), Some(&20));
	}

	#[test]
	fn insert_shifts_later_rows() {
		let mut c = RowCache::new();
		for i in [0, 1, 10, 11] {
			c.set(i, i as u32);
		}
		c.insert(1, 100);
		assert_eq!(runs(&c), [(0, 3), (11, 13)]);
		assert_eq!(c.get(1), Some(&100));
		assert_eq!(c.get(2), Some(&1));
		assert_eq!(c.get(11), Some(&10));
		// In a gap: a run of its own, later runs move.
		c.insert(5, 5);
		assert_eq!(runs(&c), [(0, 3), (5, 6), (12, 14)]);
		// Right after a run: that run grows.
		c.insert(3, 3);
		assert_eq!(runs(&c), [(0, 4), (6, 7), (13, 15)]);
		assert_eq!(c.get(14), Some(&11));
	}

	#[test]
	fn erase_closes_positions_loaded_or_not() {
		let mut c = RowCache::new();
		for i in [0, 1, 2, 5, 9] {
			c.set(i, i as u32);
		}
		c.erase(1);
		assert_eq!(runs(&c), [(0, 2), (4, 5), (8, 9)]);
		assert_eq!(c.get(1), Some(&2));
		// Not loaded: later rows still move up.
		c.erase(6);
		assert_eq!(runs(&c), [(0, 2), (4, 5), (7, 8)]);
		// Last row of a run: the run disappears.
		c.erase(4);
		assert_eq!(runs(&c), [(0, 2), (6, 7)]);
		assert_eq!(c.get(6), Some(&9));
		c.clear();
		assert_eq!(c.loaded(), 0);
		assert!(!c.contains(0));
	}

	#[test]
	fn missing_trims_loaded_ends_only() {
		let mut c = RowCache::new();
		for i in (0..10).chain(20..25).chain(40..50) {
			c.set(i, 0);
		}
		assert_eq!(c.missing(0..50), 10..40);
		assert_eq!(c.missing(0..10), 10..10);
		assert_eq!(c.missing(5..30), 10..30);
		assert_eq!(c.missing(22..45), 25..40);
		assert_eq!(c.missing(12..12), 12..12);
	}

	#[test]
	fn moving_toward_a_cache_edge_prefetches_only_the_next_gap() {
		let mut cache = RowCache::new();
		for row in (0..32).chain(48..96).chain(110..128) {
			cache.set(row, ());
		}
		assert_eq!(cache.prefetch(84..92, 83, 32, 128), Some(96..110));
		assert_eq!(cache.prefetch(50..58, 51, 32, 128), Some(32..48));
		assert_eq!(cache.prefetch(84..92, 83, 32, 100), Some(96..100));
		assert_eq!(cache.prefetch(45..55, 60, 32, 44), None);
		assert_eq!(cache.prefetch(94..96, 93, 50_000, 128), Some(96..100));
		assert_eq!(cache.prefetch(84..92, 84, 32, 128), None);
		assert_eq!(cache.prefetch(60..68, 59, 32, 128), None);
		assert_eq!(cache.prefetch(92..100, 91, 32, 128), None);
		assert_eq!(cache.prefetch(120..128, 119, 32, 128), None);
		assert_eq!(cache.prefetch(0..8, 1, 32, 128), None);
	}

	#[test]
	fn needed_plans_a_centered_page() {
		let mut c: RowCache<u32> = RowCache::new();
		assert_eq!(c.needed(0..30, 100, None), Some(0..100));
		assert_eq!(c.needed(500..530, 100, Some(10_000)), Some(465..565));
		assert_eq!(c.needed(500..530, 10, Some(10_000)), Some(500..530));
		assert_eq!(c.needed(0..30, 100, Some(40)), Some(0..40));
		assert_eq!(c.needed(50..60, 100, Some(40)), None);
		for i in 0..40 {
			c.set(i, 0);
		}
		assert_eq!(c.needed(0..30, 100, Some(40)), None);
		assert_eq!(c.needed(30..45, 20, None), Some(40..47));
	}
	#[test]
	fn two_slow_pages_do_not_turn_126_scrolls_into_a_fifo_backlog() {
		use super::{PageDemand, PageDemandKind::*};
		let mut cache = RowCache::new();
		let mut demand = PageDemand::default();
		let total = Some(1_300_000);
		let chunk = 2_000;
		demand.see(0..28, true);
		let (first, kind) = demand.next(&cache, false, chunk, total).unwrap();
		assert_eq!((first.clone(), kind), (0..chunk, Viewport));
		for i in 1..=126 {
			let at = i * chunk;
			demand.see(at..at + 28, false);
			assert!(demand.next(&cache, true, chunk, total).is_none());
		}
		for i in first { cache.set(i, ()); }
		let (latest, kind) = demand.next(&cache, false, chunk, total).unwrap();
		assert_eq!(kind, Viewport);
		assert!(latest.contains(&(126 * chunk)));
		// A duplicate viewport while that range is in flight is a no-op.
		demand.see(252_000..252_028, false);
		assert!(demand.next(&cache, true, chunk, total).is_none());
		for i in latest { cache.set(i, ()); }
		assert!(demand.next(&cache, false, chunk, total).is_none());
		assert_eq!(cache.loaded(), 2 * chunk);
	}

	#[test]
	fn confirmed_bulk_pumps_gaps_to_completion_including_short_pages() {
		use super::{PageDemand, PageDemandKind::*};
		let mut cache = RowCache::new();
		let mut demand = PageDemand::default();
		demand.all();
		assert!(demand.next(&cache, false, 2_000, None).is_none());
		let total = Some(252_017); // 126 full pages and a tail
		for row in 2020..2050 { cache.set(row, ()); }
		let mut pages = 0;
		while let Some((page, kind)) = demand.next(&cache, false, 2_000, total) {
			assert_eq!(kind, Bulk);
			assert!(page.len() <= 2_000);
			demand.all(); // repeated Load All during an overlapping fetch
			assert!(demand.next(&cache, true, 2_000, total).is_none());
			let len = if pages == 0 { 17 } else { page.len() };
			for row in page.take(len) {
				assert!(!cache.contains(row), "overlapping page {row}");
				cache.set(row, ());
			}
			pages += 1;
			assert!(pages < 132);
		}
		assert!(pages >= 126);
		assert_eq!(cache.loaded(), total.unwrap());
	}

}
