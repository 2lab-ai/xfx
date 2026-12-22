# 1.0 integration

Status: in-progress

## R1 — 2026-12-21

### Closed in this round

| ID | Status | Evidence |
|---|---|---|
| V1-BASH | ✅ | `ffe13a9ae`, terminal-only schema, helper reuse and forged-call refusal tests. |
| V1-GOAL | ✅ | `a69f69fe8`, `GoalChanged` events, CLI/TUI/line `/goal`, bounded continuation tests. |
| V1-MENU | ✅ | `b0a0e9ddb`, full library gate 5,256 passed and 7 ignored before goal additions. |


Base `9de0d2c74`. Review the inherited Phase 6 rows against source and real
output. The release and preview requirements are in [08-v1](../08-v1.md).
Use the commands in [Phase 6](../tui-phase6/loop.md) and CI, including
`scripts/smoke-tui.sh`. Verify the installed binary independently.

| ID | Status | Branch | Scope |
|---|---|---|---|
| V1-MENU | 🟡 | v1/integration | Reconcile M2 integration with 0.3.0, verify menu routing and wire regressions. |
| V1-BASH | ✅ | v1/integration | Restrict advertised and dispatched tools and verify composable Bash scripts. |
| V1-GOAL | ✅ | v1/integration | Session objective, CLI, slash, provider context and continuation. |
| V1-DRAFT | ✅ | v1/integration | Atomic 0600 session-scoped draft with workspace/session binding, restore on resume and removal on submit. |
| V1-DELTA | 🔴 | v1/integration | Compare v0.0.21 and check session, prompt, tool output and model gaps. |
| V1-P6 | 🔴 | v1/integration | Reconcile outstanding Phase 6 and issue acceptance against the build. |
| V1-QA | 🔴 | v1/integration | Gate, paired real renders, sweep, CI, review and preview. |
| V1-SHIP | 🔴 | v1/integration | Package 1.0.0, verify distribution, install and smoke. |

## R2 — 2026-12-22

### Closed in this round

| ID | Status | Evidence |
|---|---|---|
| V1-BASH | ✅ | `ffe13a9ae`, terminal-only request projection, Bash helper reuse and forged-call batch refusal. Focused tests and all-target Clippy passed. |
| V1-GOAL | ✅ | `a69f69fe8`, `335f67800`, `GoalChanged` session events, `xfx goal`, `/goal`, bounded continuation and goal-flow tests. |
| V1-DRAFT | ✅ | `1c8c69646`, `00fbbb2af`, `ad981f712`, atomic 0600 `draft.json`, session/workspace binding, debounce and restore/remove hooks. |
| V1-SWEEP | ✅ | Hosted Sweep run `50764902690` observed success for the pushed integration line. |

### Current hosted evidence

- PR #129 remains open against `main`.
- The latest hosted CI evidence recorded in this workstream is not green. The runner reached the PTY suite and exposed remaining receipt expectations around the skills/model menu. Subsequent local receipt adjustments are on the integration branch, but the newest hosted result must be re-read before merge.
- Stable `v1.0.0` release is intentionally blocked until hosted CI is green, PR merge is complete, a real terminal render is observed, and the release artifact plus Homebrew channel are verified.

### Open work

| ID | Status | Owner path | Next evidence |
|---|---|---|---|
| V1-DELTA | 🔴 | `.prd/08-v1.md` | Finish the v0.0.21 command/session/tool-output delta matrix and attach receipts. |
| V1-P6 | 🔴 | `.prd/tui-phase6/loop.md` | Reconcile remaining Phase 6 units and issue acceptance against the integrated head. |
| V1-QA | 🔴 | `scripts/smoke-tui.sh`, fx21 captures | Re-run hosted CI, real TUI paired captures and installation checks at the exact head. |
| V1-MERGE | 🔴 | PR #129 | Merge only after hosted CI is green and review state is clean. |
| V1-SHIP | 🔴 | `.github/workflows/release.yml` | Bump/package `1.0.0`, tag, watch Release workflow, refresh Homebrew and verify install. |

The draft persistence contract remains session-scoped. A first prompt typed before a session is actually created is not promised to survive a process restart.
