# 1.0 integration — completed work

Append-only record for [the open driver](loop.md). Each measurement belongs to the stated revision.

## R2 — closed 2026-12-22

### Closed rows

| ID | Status | Scope | Verification Evidence | Last Measured |
|---|---|---|---|---|
| V1-SWEEP | ✅ | Hosted sweep of the changed surfaces on fx v0.0.20 | Run `50841879640` succeeded at `7db91702f`. It covers the changed scenarios and the core set, not the full list. | 2026-12-22 |

### Round section

R2 pushed the integration line and recorded its status. The rows it called done for the menus, the
goal, Bash-only mode and drafts are open again in R3, because the built binary did not meet the contract.

## R3 — closed units, first slice

### Closed rows

| ID | Status | Scope | Verification Evidence | Last Measured |
|---|---|---|---|---|
| V1-TESTS | ✅ | Every weakened terminal check restored, smoke 16 and 19 on the current menu | `62fdfa650`. Smoke 1,183 checks, 0 failures. Three deliberate breaks turned the restored checks red and the weakened ones stayed green. [CI](https://github.com/2lab-ai/xfx/actions/runs/51034864863) passed on both Linux targets and Intel macOS. Apple Silicon got no runner. | 2026-12-22 |
| V1-TOKENS | ✅ | Real input counts from llmux, meter, compaction by the room left | `764dfdf84`. The meter read `4k/200k` where it was empty, a session total 8,012 where it was 0, and 0 compactions in 6 turns where it was 4. Two review points refuted from the code. | 2026-12-22 |
| V1-TAIL | ✅ | Head and tail of long output, no half secret at a cut | `e9138a85a`. The last lines, stderr and exit code reached the next request and a resumed session. Ten secret shapes at both cuts. | 2026-12-22 |
| V1-LENGTH | ✅ | Answers up to 64,000 tokens, a cut one says so, a cut call never runs | `a8e2a1f16`, `bf7cb44cf` and the remembered-limit fix. A refused limit used to end the turn and now goes on. llmux tests 113 passed. | 2026-12-22 |

### Round section

First units of the slice that #129 carries. Each was reviewed on its own branch and driven on a loopback model before it joined.
