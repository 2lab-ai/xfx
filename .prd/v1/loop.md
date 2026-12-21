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
