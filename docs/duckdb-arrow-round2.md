# DuckDB Arrow: second acceptance pass

**Decision: go for an opt-in Windows pilot after CI; no-go for an unconditional release or a claim that every latency gate passes.** This report tests the backend on Linux, not scrolling or typing in the Windows graphical app. No office databases, new dependencies, release builds, or archive replacements were used.

## What changed after the independent checks

Reproduced on the original Arrow commit `2f2c649`: `DATE 'infinity'` exported as a finite year (5881580); `TIMESTAMPTZ '2026-12-29 08:15:00+08'` and the *naive* timestamp at 00:15 exported identically; `TIME '24:00:00'` became `00:00:00`; non-finite floats, including inside a list, became JSON null. These were observable errors in that candidate, not necessarily regressions introduced by Arrow.

The fix preserves DuckDB's signed date/timestamp infinity sentinels, the end-of-day time and the semantics of **instants**: a finite TIMESTAMPTZ is rendered with a UTC offset `+00:00`, a naive timestamp has none. This does not reconstruct the input timezone name or original offset. JSON lacks non-finite numbers, so Execute now uses the strings `"NaN"`, `"Infinity"`, `"-Infinity"` rather than conflating them with SQL NULL; finite numbers retain their existing numeric representation. The additions were verified in an in-memory snapshot and a real spill.

A separate read-only file-backed test found the initial Arrow CSV exporter paid an unnecessary per-cell conversion cost. CSV now projects the grid representation once per block, borrows UTF-8 payloads and reuses the row scratch vector. The original CSV writer still owns quoting, binary encoding and newline handling. JSON retains its typed export path. The CSV parity test includes a custom separator, quote and CRLF, Unicode, a binary payload, null, decimal, unsigned 128-bit integer, nested list and zoned timestamp.

## Data integrity

- A real OS write to an already-open **read-only file handle** failed after SQL had started. Inside an explicit transaction the test observed one inserted row and one sequence advance, not zero or two. Explicit ROLLBACK then removed the row. A spill error is not evidence a mutation was rolled back; do not retry it automatically.
- A late conversion error preserves the existing export and removes the temporary sibling. A canceled export likewise must not publish a partial replacement. Dropping a spilled snapshot released its anonymous temp file. This is normal cleanup, not a secure-erasure claim.
- Re-ran the existing high-risk cases: duplicate aliases and logical types by ordinal, `u128::MAX`, signed minimum, DECIMAL(38,0), nested values, uneven batch lengths 3/1/4, depth and last row, hard storage cutoff, storage failure, engine error, native Stop, volatile expressions and write CTEs.
- Default DuckDB Arrow can discard a TIMETZ offset before Tern sees the array. That is **not** fixed by the TIMESTAMPTZ change. The pinned duckdb-rs binding rejects VARIANT at stream initialization, before any RecordBatch is available; it is not a same-batch decoding fallback. A failed type conversion reports that no snapshot was created and SQL was not replayed. Unsupported representations must fail rather than inventing a value or executing SQL twice. For a new query, request the precise text intentionally with a cast, or choose supported lossless settings before executing.
- All release tests used generated data. Ordinary correctness covers both engines; a new synthetic file-backed test explicitly opens the source database read-only, checks all 200 rows at each of 61 different offsets and verifies every line of the CSV against a formula independent of the snapshot.

Local final source: **303 ordinary tests passed, zero failures**; all **5** normally ignored scale/seek/export/stage cases were run explicitly and passed. These are functional checks, not certification of the timing thresholds.

## File-backed A/B: 831,039 rows

A = Phase 1, `707b119`; B = this candidate. Same cloud Linux machine, DuckDB 2.0.1 and pinned workspace test profile. Three fresh processes per version, order A/B, B/A, A/B. Generated a persistent database with BIGINT ID, DECIMAL(18,2) amount and dealer text, closed it, reopened read-only, then queried with explicit ordering. Each 61-page read used a fresh scattered offset on the same snapshot. No cold OS-cache or GUI claim. Reporting medians across the three processes; “page p95” is the median of the three per-process 61-page p95s, not a pooled percentile.

| Metric | Phase 1 | Arrow candidate |
|---|---:|---:|
| Capture (ms) | 752.57 | 127.51 |
| 200-row page p50 (µs) | 93.8 | 95.9 |
| 200-row page p95 (µs) | 220.2 | 249.4 |
| Export CSV (s) | 0.811 | 0.649 |
| Identical formula-checked CSV bytes | 21,190,610 | 21,190,610 |
| Temp file bytes | 24,617,604 | 30,907,632 |
| Whole process peak RSS (KiB) | 133,096 | 137,336 |

Capture was **5.90×** faster. Export was ~20% shorter in this trial (per-process range A 0.724–0.991s, B 0.597–0.807s); prior to the CSV change an independent pilot measured a median 1.323s on Arrow vs 0.987s on Phase 1. Do not infer that every export is faster. This fixture's temp use rose **25.6%**, and the higher page tail is real even though ordinary pages were close. Whole-process RSS includes database creation, capture, paging, export and independent CSV readback.

## Scale gates and tails

Same-machine repeat using the round-1 harness with its one warm-up and 9/7/5/3 narrow and 5 wide samples. The baseline was earlier in the run on the same host; the order-alternated trial above is stronger evidence for the office-style case. Times in ms.

| Shape | A capture p50 | B capture p50 / p95 | B speedup (p50) |
|---|---:|---:|---:|
| 3 × 100 | 2.44 | 1.31 / 1.94 | 1.86× |
| 3 × 10k | 11.81 | 2.36 / 3.39 | 5.00× |
| 3 × 1M | 943.37 | 146.75 / 193.57 | 6.43× |
| 3 × 10M | 10,024.58 | 1,607.13 / 2,114.76 | 6.24× |
| 30 × 100k | 1,025.05 | 151.51 / 288.13 | 6.77× |

The 100-row 1ms target **still misses**. Small-sample p95s are descriptive, not a tail SLA. For 10M rows the scale harness's middle-page p50 was 130.8µs (A 133.9µs), but an independent single-snapshot series centered on the midpoint measured **290.0µs for the first midpoint, p50 99.3µs, p95 348.0µs and max 533.2µs** over 61 distinct 200-row pages. All row IDs were checked. Therefore **not consistently ≤200µs**. The 10M temp file remained 390,715,096 vs 325,612,668 bytes (+20.0%). Peak RSS over the scale-matrix process, including DuckDB execution, was 259,528 vs 800,548 KiB.

An additional end-to-end rerun of the exact final source (including the last VARIANT diagnostic) confirms the same trade-off, not the same exact timings: capture medians **1.73 / 2.67 / 131.02 / 1816.87 ms** at 100 / 10k / 1M / 10M rows; wide 30 × 100k **126.70 ms**. The 10k p95 was 6.81ms in this rerun. File-backed capture/CSV were 130.27ms/0.688s with unchanged output bytes. The scale harness midpoint p50 was 258.2µs; in the 61-page central series, exact midpoint 335.4µs, p50 113.0µs, p95 990.7µs, max 2116.8µs. This variability reinforces the no-go for a fixed 200µs guarantee.

## Reproduction / release boundary

Use the pinned Rust toolchain, native DuckDB library, identical builds, a dedicated disk-backed writable temp directory, `cargo test --locked -p stencil-db --lib`, then:

```sh
export TERN_BENCH_ACCEPTANCE=1
for test in capture_and_seek_large_results benchmark_snapshot_scales \
    benchmark_capture_breakdown benchmark_file_backed_pages_and_csv \
    benchmark_ten_million_deep_pages; do
  cargo test --locked -p stencil-db --lib -- --ignored --exact \
    "sqlite::duckdb::snapshot::volume::$test" --nocapture --test-threads=1
done
```

For a like-for-like Phase 1 comparison, copy only the candidate's benchmark test functions into a disposable Phase 1 worktree, not the candidate capture implementation. Initial large-result and quota behavior still applies as documented in [the first-round report](duckdb-arrow-prototype.md). There is no graphical executable for this commit in the local cloud environment; no display/Vulkan ICD or CMake/X11/Wayland development packages were available. A green Linux application type-check or Windows database unit run is not Windows GUI acceptance. Next gate: synthetic read-only database, real Windows user-level build, open/Execute, scroll/deep jump, Stop, CSV export, and check cleanup plus the allowed temp storage location before handling work data.
