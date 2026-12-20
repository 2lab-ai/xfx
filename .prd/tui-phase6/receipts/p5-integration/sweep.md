# Phase 5 integration sweep · 2026-12-19

[Run 50475774815](https://github.com/2lab-ai/xfx/actions/runs/50475774815) measured the debug build at `774bf1c6ddcafe6cff3b3ca455a0be8cd7963691` against fx v0.0.16 on macOS arm64. The run used 40×120 terminals and three workers, took 93 min 53 s and left no tmux servers. The release asset and the later v0.0.20 comparison have separate evidence.

All 444 scenarios ran. Fourteen had no snapshots. The sweep recorded **1,723 of 2,468 pairs matched (69.8%)** and 745 unresolved. The job completed successfully, which means the measurement ran to completion.

| Pair outcome | Count |
|---|---:|
| Total | 2,468 |
| Executed | 2,468 |
| Identical | 71 |
| Identical after normalization | 1,652 |
| Approved divergence | 0 |
| Approved divergence cascade | 0 |
| Replaced in the next pin | 0 |
| Unresolved | 745 |
| Failed | 0 |
| Timed out | 0 |

All 38 commands and seven key hints mapped to at least one scenario. Mapping alone cannot establish behavioral parity. The ledger allowed one divergence, `mcp-approval-wrap-led`, which covered no snapshot.

## Most frequent causes

A snapshot may count under several causes. The last column counts snapshots attributed to that cause alone. In 311 snapshots, at least one row had no assigned cause.

| Cause | Kind | Snapshots | Sole cause |
|---|---|---:|---:|
| `approval-grant-scope` | decision | 156 | 122 |
| `menu-count` | decision, unit | 64 | 16 |
| `sound-max` | defect | 61 | 60 |
| `tool-schema` | defect | 53 | 4 |
| `menu-shift` | decision, unit | 47 | 0 |
| `session-record` | defect | 36 | 1 |
| `C7-help-entries` | unit | 34 | 3 |
| `stats-bytes` | defect | 34 | 17 |
| `transcript-page-offset` | defect | 28 | 15 |
| `provider-label` | defect | 20 | 0 |
| `full-transcript-shift` | defect | 17 | 1 |
| `grant-scope-push` | decision | 14 | 8 |

## Provenance

- [Artifact 17308800320](https://github.com/2lab-ai/xfx/actions/runs/50475774815/artifacts/17308800320) has SHA-256 `77c783dd06a88726884d8c38d8edb44249b545173b7d732dac115f9eb99e8480`.
- Reference executable SHA-256 `8e6cda2efddb1d116ccc291e678809b3dd0be342fdb84bbdf3c683d179a3c6a2`
- xfx debug executable SHA-256 `29b2f8300b83379ebdb56b779ee11b1266beee2c4a2eb5c920a0c27857240003`
