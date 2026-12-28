//! Fuzzy subsequence matching for finders (the command palette, quick
//! pickers): ranks labels by how well a typed query hits them and reports
//! which chars to highlight.
//!
//! [`long_match`] is the variant for long texts, which hold most queries as
//! a scattered subsequence.

/// A fuzzy match: the page's `fuzzy` result.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Match {
	/// Rank; higher is better.
	pub score: f64,
	/// Matched char indices into the label, ascending.
	pub hits:  Vec<usize>,
}

/// [`fuzzy`] score of a hit right after the previous one.
const RUN: f64 = 6.0;
/// [`fuzzy`] score of any other hit.
const HIT: f64 = 1.0;
/// [`fuzzy`] bonus for a hit on a word start.
const START: f64 = 4.0;
/// [`fuzzy`] cost per text char skipped before a hit.
const GAP: f64 = 0.05;

/// Subsequence match of `q` in `s` (the page's `fuzzy`): consecutive and
/// word-start hits score higher, gaps cost a little, and the best-scoring
/// placement of the query wins (`abkit` marks `ABKit` in `Install ABKit`,
/// not the `a` of `Install`). Spaces in `q` are skipped. `None` when some
/// query char is missing; an empty query matches everything with score 0.
pub fn fuzzy(q: &str, s: &str) -> Option<Match> {
	/// One query char's best placements so far.
	#[derive(Clone, Copy)]
	struct Row {
		/// Best score with the char on the previous text char.
		last: f64,
		/// Best `score + GAP * at` over its placements so far, and that `at`.
		far:  (f64, usize),
	}
	let q: Vec<char> = q.chars().map(lower).filter(|&c| c != ' ').collect();
	if q.is_empty() {
		return Some(Match::default());
	}
	// Most labels lack some query char: reject them before the table.
	let mut text = s.chars().map(lower);
	if !q.iter().all(|&ch| text.any(|c| c == ch)) {
		return None;
	}
	let n = q.len();
	let mut rows = vec![Row { last: f64::NEG_INFINITY, far: (f64::NEG_INFINITY, 0) }; n];
	// `back[k * (n - 1) + j - 1]`: the hit before query char `j` on text char
	// `k`.
	let mut back = vec![0; (n - 1) * s.chars().count()];
	let (mut end, mut before) = ((f64::NEG_INFINITY, 0), None::<char>);
	for (k, c) in s.chars().map(lower).enumerate() {
		let start = if before.is_none_or(|b| b.is_whitespace() || matches!(b, '/' | '.' | '_' | '-'))
		{
			START
		} else {
			0.0
		};
		#[expect(clippy::cast_precision_loss, reason = "label lengths are tiny")]
		let at = k as f64;
		// Descending, so row `j - 1` still holds its placements before `k`.
		for j in (0..n).rev() {
			let mut here = f64::NEG_INFINITY;
			if c == q[j] {
				if j == 0 {
					here = HIT + start - GAP * at;
				} else if rows[j - 1].far.0 > f64::NEG_INFINITY {
					let prev = rows[j - 1];
					// `far` includes `k - 1`, where the run always scores higher.
					let run = prev.last + RUN;
					let gap = prev.far.0 + HIT - GAP * (at - 1.0);
					let (score, from) = if run >= gap {
						(run, k - 1)
					} else {
						(gap, prev.far.1)
					};
					here = score + start;
					back[k * (n - 1) + j - 1] = from;
				}
			}
			let row = &mut rows[j];
			row.last = here;
			if here + GAP * at > row.far.0 {
				row.far = (here + GAP * at, k);
			}
			if j == n - 1 && here > end.0 {
				end = (here, k);
			}
		}
		before = Some(c);
	}
	let mut hits = vec![0; n];
	let mut k = end.1;
	for j in (0..n).rev() {
		hits[j] = k;
		if j > 0 {
			k = back[k * (n - 1) + j - 1];
		}
	}
	Some(Match { score: end.0, hits })
}

/// An item ranked by [`rank`], with matched character indices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ranked<T> {
	/// The original item.
	pub item: T,
	/// Matched character indices, sorted and deduplicated.
	pub hits: Vec<usize>,
}

/// Rank items against whitespace-separated query words, highest first.
///
/// Every word must match independently. A contiguous match scores above a
/// scattered subsequence; earlier matches and word boundaries score higher.
/// Equal scores preserve input order, including for an empty query.
pub fn rank<T>(
	items: impl IntoIterator<Item = T>,
	query: &str,
	text_of: impl Fn(&T) -> &str,
) -> Vec<Ranked<T>> {
	let words: Vec<Vec<char>> = query
		.split_whitespace()
		.map(|word| {
			word
				.chars()
				.flat_map(stencil_i18n::search_lowercase)
				.collect()
		})
		.collect();
	let mut scored: Vec<_> = items
		.into_iter()
		.filter_map(|item| {
			let text = text_of(&item);
			let mut lower = Vec::new();
			for (index, c) in text.chars().enumerate() {
				lower.extend(stencil_i18n::search_lowercase(c).map(|ch| (ch, index)));
			}
			let mut hits = Vec::new();
			let mut score = 0;
			for word in &words {
				if let Some(at) = lower
					.windows(word.len())
					.position(|window| window.iter().map(|entry| entry.0).eq(word.iter().copied()))
				{
					let boundary = at.checked_sub(1).is_none_or(|i| {
						let c = lower[i].0;
						c.is_whitespace() || matches!(c, '/' | '_' | '.' | ':' | '-')
					});
					score += 100 - lower[at].1.min(50) + if boundary { 25 } else { 0 };
					hits.extend(lower[at..at + word.len()].iter().map(|entry| entry.1));
				} else {
					let mut from = 0;
					for &ch in word {
						let at = from + lower[from..].iter().position(|entry| entry.0 == ch)?;
						hits.push(lower[at].1);
						from = at + 1;
					}
					score += 10;
				}
			}
			hits.sort_unstable();
			hits.dedup();
			Some((score, Ranked { item, hits }))
		})
		.collect();
	scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
	scored.into_iter().map(|(_, ranked)| ranked).collect()
}

/// Coalesces matched character indices into sorted, non-overlapping runs.
pub fn runs(hits: &[usize]) -> Vec<std::ops::Range<usize>> {
	let mut indices = hits.to_vec();
	indices.sort_unstable();
	indices.dedup();
	let mut runs: Vec<std::ops::Range<usize>> = Vec::new();
	for index in indices {
		if let Some(last) = runs.last_mut()
			&& last.end == index
		{
			last.end = index.saturating_add(1);
		} else {
			runs.push(index..index.saturating_add(1));
		}
	}
	runs
}

/// Least [`fuzzy`] score per query char a long text needs without
/// containing the query: a scattered subsequence is noise (`theme` in
/// `natives cache with minimal changes`); word-start runs (`mrs` →
/// `src/main.rs`) stay.
const TIGHT: f64 = 4.5;

/// [`fuzzy`] for long texts: commit subjects, pane titles, paths.
///
/// A text containing `q` (case-insensitively) matches that run, scored as
/// [`fuzzy`] scores consecutive hits there (a little lower the later it
/// starts); otherwise only a [`fuzzy`] match of at least [`TIGHT`] per
/// query char counts. An empty query matches everything with score 0.
#[expect(clippy::cast_precision_loss, reason = "query lengths and offsets are tiny")]
pub fn long_match(q: &str, s: &str) -> Option<Match> {
	if q.is_empty() {
		return Some(Match::default());
	}
	let qc: Vec<char> = q.chars().map(lower).collect();
	let t: Vec<char> = s.chars().map(lower).collect();
	if let Some(at) = t.windows(qc.len()).position(|w| w == qc.as_slice()) {
		let start = if at == 0 || !t[at - 1].is_alphanumeric() {
			START
		} else {
			0.0
		};
		let score = HIT + start + RUN * (qc.len() - 1) as f64 - at as f64 * 0.01;
		return Some(Match { score, hits: (at..at + qc.len()).collect() });
	}
	let chars = qc.iter().filter(|c| !c.is_whitespace()).count() as f64;
	fuzzy(q, s).filter(|m| m.score >= TIGHT * chars)
}

/// `c` lowercased to a single char, keeping indices aligned with the label.
fn lower(c: char) -> char {
	stencil_i18n::search_lowercase(c).next().unwrap_or(c)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn turkish_case_matching_keeps_original_highlight_positions() {
		stencil_i18n::with_locale(stencil_i18n::Locale::parse("tr").unwrap(), || {
			let label = "🎨 Yazı tipi";
			assert_eq!(fuzzy("YAZI TİPİ", label).unwrap().hits, [2, 3, 4, 5, 7, 8, 9, 10]);
			assert_eq!(long_match("YAZI", label).unwrap().hits, [2, 3, 4, 5]);
			assert_eq!(rank([label], "TİPİ", |s| s)[0].hits, [7, 8, 9, 10]);
		});
		stencil_i18n::with_locale(stencil_i18n::Locale::EN, || {
			assert!(fuzzy("i", "ı").is_none());
		});
	}

	#[test]
	fn rank_prefers_contiguous_early_and_word_boundary_matches() {
		let items = ["a---b", "zab", "ab", "x ab"];
		let ranked = rank(items, "ab", |s| s);
		assert_eq!(ranked.iter().map(|r| r.item).collect::<Vec<_>>(), ["ab", "x ab", "zab", "a---b"]);
		assert_eq!(ranked[3].hits, [0, 4]);
	}

	#[test]
	fn rank_matches_independent_words_and_unicode_expansions() {
		let ranked = rank(["😀 İdea alpha", "alpha alone"], "alpha i\u{307}", |s| s);
		assert_eq!(ranked.len(), 1);
		assert_eq!(ranked[0].hits, [2, 7, 8, 9, 10, 11]);
		assert_eq!(
			rank(["b", "a"], " ", |s| s)
				.into_iter()
				.map(|r| r.item)
				.collect::<Vec<_>>(),
			["b", "a"]
		);
	}

	#[test]
	fn runs_coalesce_unsorted_and_duplicate_hits() {
		assert_eq!(runs(&[4, 1, 2, 2, 6, 5]), [1..3, 4..7]);
		assert!(runs(&[]).is_empty());
	}

	#[test]
	fn fuzzy_ranks_consecutive_word_start_hits() {
		let m = fuzzy("auth", "Auth architecture").expect("matches");
		assert_eq!(m.hits, [0, 1, 2, 3]);
		// 1 + 4 (word start), then three consecutive hits at 6 each.
		assert!((m.score - 23.0).abs() < 1e-9, "{}", m.score);
		let scattered = fuzzy("auth", "a useful thing").expect("matches");
		assert!(scattered.score < m.score);
		assert_eq!(fuzzy("zz", "Auth"), None);
	}

	#[test]
	fn fuzzy_marks_the_best_placement_not_the_first() {
		let m = fuzzy("abkit", "Install ABKit").expect("matches");
		assert_eq!(m.hits, [8, 9, 10, 11, 12]);
		// a: 1 + 4 (word start) - 8 * 0.05, then four consecutive hits.
		assert!((m.score - 28.6).abs() < 1e-9, "{}", m.score);
		// A later word start beats an earlier mid-word char.
		assert_eq!(fuzzy("tl", "xtx tl").expect("matches").hits, [4, 5]);
	}

	#[test]
	fn fuzzy_skips_spaces_and_scores_gaps() {
		let m = fuzzy("s l", "session-lifecycle").expect("matches");
		assert_eq!(m.hits, [0, 8]);
		// s: 1 + 4; l: 1 + 4 (after `-`) - 7 * 0.05.
		assert!((m.score - 9.65).abs() < 1e-9, "{}", m.score);
	}

	#[test]
	fn long_match_takes_the_contained_run_and_drops_scattered_hits() {
		let m = long_match("theme", "teh thing theme").expect("contains the query");
		assert_eq!(m.hits, [10, 11, 12, 13, 14]);
		// Scored as `fuzzy` scores the same run at a word start, less 0.01
		// per char before it.
		let label = fuzzy("theme", "theme").expect("matches");
		assert!((m.score - (label.score - 0.1)).abs() < 1e-9, "{}", m.score);
		let scattered = "CACHE: Secure natives cache with minimal changes";
		assert!(fuzzy("theme", scattered).is_some());
		assert_eq!(long_match("theme", scattered), None);
		assert!(long_match("mrs", "src/main.rs").is_some(), "word starts stay");
	}
}
