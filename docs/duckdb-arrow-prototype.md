# DuckDB Execute: Arrow snapshot prototype

[Second-round independent acceptance and fixes](duckdb-arrow-round2.md). The measurements below refer to the initial prototype.

**Review branch only.** Base: [the tested Phase 1 merge, 707b119](https://github.com/grimlee/tern/commit/707b119f82ce59db48efa77b9c19ed7515b14b06). The candidate changes DuckDB **Execute** result capture, not SQLite, Browse, SQL semantics or the Windows package. No new dependency, version or feature: the workspace already pulls in Arrow array/schema/IPC 60.1.0 and DuckDB 2.0.1.

## What changed

- A prepared statement starts **once**. Capture takes the stream's schema and the executed statement's DuckDB logical type for each ordinal (including descendants); it then steps the **same** result to completion. No `DESCRIBE <sql>`, row-wise re-query, count re-query or second execution if conversion fails.
- In RAM, retain columnar batches. Above the existing **20,000-row / 16 MiB** per-result budget, stream into one anonymous tempfile. Each frame is an independently finished IPC **stream**, with an index of actual absolute first row, row count, byte offset and length. There is no fixed-batch-size assumption, linear scan to page N, or IPC-file footer dependency. A page reads only overlapping frames; export walks them sequentially. Common grid types are projected per block; export retains decimal precision and JSON types. Unsupported decoding must not re-run customer SQL.
- **512 MiB** hard limit on encoded tempfile bytes; near it, a partial last frame is removed and bisected to keep a prefix of complete rows. The retained index is capped as well. Existing connection limits are **128 MiB RAM, 2 GiB total, 32 snapshots**. These are retained-storage limits, not bounds on whole-process RSS: DuckDB query execution, transient Arrow buffers, a single exceptionally large value and page/export values are separate. Temp files can contain query data and are not encrypted by this patch.
- **Capture/spill failure does not mean a write was rolled back.** If a write's result cannot be stored or hits a storage cap, finish draining this same statement; stop only on explicit cancellation or an engine failure. Never replay SQL. Storage failure reports an error; a size cutoff allows browsing retained rows but rejects export instead of silently exporting an incomplete set. Explicit Stop guarantees no retry, not transaction rollback.
- **TIMETZ is not reliably lossless in ordinary DuckDB Arrow output.** A native test of 14:03:12.125+04:30 showed the default time64 carrier has already lost the offset. Refuse a misleading page/export; if the caller had selected lossless conversion before execution, reconstruct the exact signed offset from the captured native value. For a *new, deliberate* query, casting that column to VARCHAR is also an option. UUID and BIT have explicit display decoders; opaque BIGNUM/VARIANT encodings without a lossless decoder produce an explicit error rather than a fake number/BLOB. These are prototype limits, not SQL replays.
- The same signed 128-bit Arrow carrier may represent HUGEINT, UHUGEINT or DECIMAL(38,0). Use executed **ordinal** logical metadata, not column names or the sign of the payload. Both default and DuckDB's lossless fixed-binary carrier are covered. Tests use `u128::MAX`, `2^127`, `i128::MIN`, scale-preserving decimals, repeated aliases, NULL and nested unsigned values in both RAM and real spill. Other scalar and nested values (list, struct, map, enum/dictionary and union) are converted from the captured arrays, not by asking DuckDB to execute again.

## Measured results

Capture and middle-page **medians**. A = Phase 1 row/postcard snapshot; B = Arrow at this commit.

| Shape (cols × rows) | Capture A (ms) | Capture B (ms) | Capture speedup | Middle page A (µs) | Middle page B (µs) | Disk A / B (MiB) |
|---|---:|---:|---:|---:|---:|---:|
| 3 × 100 | 1.73 | 1.59 | 1.09× | 7.3 | 16.4 | 0.0 / 0.0 |
| 3 × 10,000 | 7.71 | 3.30 | 2.34× | 23.1 | 65.5 | 0.0 / 0.0 |
| 3 × 1,000,000 | 915.09 | 155.09 | 5.90× | 129.9 | 114.1 | 29.2 / 37.3 |
| 3 × 10,000,000 | 9,680.62 | 1,767.93 | 5.48× | 92.4 | 136.4 | 310.5 / 372.6 |
| 30 × 100,000 | 1,059.48 | 136.99 | 7.73× | 894.3 | 1,143.6 | 26.1 / 31.0 |

**Gate results:** 100 rows ≤1 ms: **missed** (1.59 ms); 10k ≤6 ms: met; 1M ≤300 ms: met; 10M ≤3 s: met; 30 cols × 100k ≥2×: met; 10M middle page ≤200 µs: met.

**Not a tail-latency pass:** candidate capture p95 was 2.23 / 7.90 / 305.53 / 1975.55 ms at 100 / 10k / 1M / 10M rows, and 144.42 ms for 30 × 100k. If the limits are p95 rather than p50, 10k and 1M also miss. Middle-page p95 was not part of this protocol.

**Trade-offs:** 10M retained spill bytes grew from 325,612,668 to 390,715,096 (+20.0%); a 512 MiB cap can therefore be reached at fewer rows. A warm 200-row wide middle page took 1.144 ms vs 0.894 ms (1.28× the Phase 1 time). Arrow moves work out of capture and into display/export; it is not faster at every interaction. No benchmark of whole-file exports or Windows UI is claimed.

Separate exploratory wide-query stage run (one pass, not additive to the table medians): Phase 1 query 119.65 ms, estimated Cell conversion 664.33 ms, postcard 207.91 ms, buffered file writes 21.87 ms. Arrow prepare/start 4.49 ms + engine/fetch/Arrow conversion 118.05 ms, indexed/buffered IPC 22.85 ms, then middle 200 rows 1427.2 µs. Engine and conversion performed inside DuckDB fetching cannot be separated by these application timers.

## Reproduce and interpret the numbers

Linux x86-64, Intel Xeon Platinum 8573C, 9 available logical CPUs, ~9.7 GiB RAM; pinned Rust nightly 2026-12-13, release DuckDB 2.0.1 shared library. Both binaries used Cargo's **same workspace test profile**. Run A (Phase 1) then B on the same otherwise idle runner, with the same native library and same disk-backed temp directory. No GUI, company files, network shares, Windows temps, cold-disk IOPS or fsync durability are being benchmarked.

The three-column query generates a BIGINT, a DECIMAL(18,2) and dealer text. The 30-column query repeats integer, decimal, text and date. Each shape has one warm-up then 9 / 7 / 5 / 3 timed samples at 100 / 10k / 1M / 10M rows; the wide case uses 5. Timers cover prepare, execution, full consumption and snapshot storage, and **separately** 200 grid rows beginning at the middle (only 50 remain for N=100). Every timed sample asserts the full expected row count, no truncation and the expected first values in both first and middle pages. Page latencies are warm-host, first visit to that snapshot page; no claim of a cold physical read. Medians with 3 samples are indicative, not production tail SLAs.

On disposable checkouts use the candidate's exact `benchmark_snapshot_scales` **test function only** on the Phase 1 checkout. The original test did not include the 30×100k case or acceptance-mode repeated sampling; comparing unmodified CI summaries would compare different protocols. Set a writable temp directory on the same filesystem for both and use the same pinned toolchain and DuckDB library:

```sh
export TMPDIR=/path/to/dedicated/disk-temp  # an existing empty directory
export TERN_BENCH_ACCEPTANCE=1
cargo test --locked -p stencil-db --lib
for name in capture_and_seek_large_results benchmark_snapshot_scales benchmark_capture_breakdown; do
  cargo test --locked -p stencil-db --lib -- --ignored --exact \
    "sqlite::duckdb::snapshot::volume::$name" --nocapture --test-threads=1
done
```

The stage benchmark deliberately executes **separate synthetic queries** for instrumentation; some Phase 1 conversion costs are estimated by subtraction. These extra test executions do not exist on the user SQL path. Ordinary CI keeps its shorter benchmark matrix unless the acceptance environment variable is set.

## Correctness gates

Local Linux, all stencil-db unit tests: **298 passed, 0 failed**; all three normally ignored large/benchmark tests were also run explicitly and passed. This is backend validation; it does not cover the Windows GUI.

- Nonuniform batch lengths 3,1,4: requesting absolute rows [2,5) returns 2,3,4 once in RAM and from IPC; last row 7 remains accessible.
- Successful and failed spill, byte-capped prefix, late engine error, true offsets, empty result, CSV/JSON, volatile sequence, data-changing CTE, Stop and a usable connection afterwards. Neither paging nor export can re-execute SQL. Mutations are never automatically retried after a result error.
- Before a release, run on an actual Windows target and measure representative file-backed queries, grid scroll and large exports. This report is not GUI acceptance or a change to any published Windows archive.
