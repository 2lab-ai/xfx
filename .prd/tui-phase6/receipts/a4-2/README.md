# Session catalog checks

Measured on macOS arm64 on 2026-12-19, Rust 1.99.1, with changes based on
`774bf1c6`. The [source fingerprints](source.sha256) identify the four files
used in the final builds and tests.

## Scope

- [The index](../../../../src/session/index.rs) stores a SHA-256 checksum of the
  serialized `put` body and fingerprints both `session.json` and `events.jsonl`
  by device, inode, length, modification time and change time. Only summary
  fields go into the private cache. A checksum detects damage. It does not
  authenticate another process running under the same account.
- The directory scan remains authoritative for membership and the 5,000-entry
  cap. The index is beside `sessions` so it cannot consume a candidate slot
  or change the skipped count. An unchanged pair can reuse its row. A stale
  pair verifies the published prefix. Without a usable entry, a complete
  manifest and the log length still suffice for listing. Explicit opens verify
  the log and `last` selects independently of the index.
- Writes follow successful publication. A staged fork starts uncached. A busy
  index lock, insecure destination, a failed write, a torn row or no index
  leaves the session available. Reads never refresh a cache on disk. The
  read window is the last 8 MiB. At 64 MiB the writer stops adding entries.
  Rows outside the window or after that cutoff use the fallback.
- The v1 manifest is xfx's saved summary. Older projections missing turn,
  permission-grant or token counts recover those fields from the verified log.
  A successful locked writable resume publishes the complete manifest once.
  Existing counts are checked. The event log format stays unchanged.
- `SessionStore::list_cancellable` returns no page when cancelled. Closing
  the TUI picker must supply that signal in SH-M1. This receipt exercises
  the store API and CLI. It does not claim an end-to-end picker close.
- Reference behavior is documented in `vercel-labs/fx@1da8221ca`,
  `src/core/session_manager/catalog.zig:55-62,694-740`,
  `src/core/session/session_catalog_cache.zig:489-511,585-605` and
  `src/core/session_manager/session.zig:1459-1474`.

## Timings

Run from the repository root with a release build.

```sh
cargo build --locked --release
python3 .prd/tui-phase6/receipts/a4-2/measure.py target/release/xfx
```

The [fixture](measure.py) builds synthetic sessions from a checked-in
compatibility sample under temporary homes, with an independently encoded
index. It runs the real CLI once per measurement. The [raw timings](timings.txt)
exclude one priming pass per path and alternate the order over eight runs.

| Sessions | Plain median | Indexed median | Rows | Skipped | Has more | Scan truncated |
|---:|---:|---:|---:|---:|---|---|
| 5,000 | 188.86 ms | 61.71 ms | 200 | 0 | yes | no |
| 5,010 | 146.59 ms | 55.07 ms | 200 | 0 | yes | yes |

Each indexed response matched the unindexed JSON byte for byte. The script
also checks the 200 IDs independently, the scan boundary, and that the CLI
did not create or change the index. The speedup is specific to release builds
and this workload. In a separate unoptimized run the 5,000-session median
was 404.23 ms with the index and 380.20 ms without it. Both warm medians
met the 500 ms target. Startup and cold filesystem costs can exceed it.

## Regression checks

The baseline failed to append a catalog, omitted a session with missing counts
and followed a linked log during listing. A one-shot cancellation test then
caught the index reader consuming the notification and the outer scan
returning a page. The final tests also exercise checksum damage, a torn
append, same-size content changes, deletion, refusal of unsafe destinations,
nonblocking lock contention, a forged workspace and invalid legacy counts.

The final `cargo test --offline --locked --lib --test sessions --test session_compat`
passed 5,130 library tests, 75 session tests and 9 compatibility tests. Seven
library tests were ignored by the suite. Formatting and both default and
`fault-injection` all-target clippy runs passed with warnings denied.

CI retry baseline remains 81c81f37 and uses the v0.0.20 reference tools merged before this unit.
