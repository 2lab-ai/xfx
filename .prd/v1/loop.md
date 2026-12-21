# 1.0 integration

Status: in-progress

## R1 — 2026-12-21

Base `9de0d2c74`. Review the inherited Phase 6 rows against source and real
output. The release and preview requirements are in [08-v1](../08-v1.md).
Use the commands in [Phase 6](../tui-phase6/loop.md) and CI, including
`scripts/smoke-tui.sh`. Verify the installed binary independently.

| ID | Status | Branch | Scope |
|---|---|---|---|
| V1-MENU | 🟡 | v1/integration | Reconcile M2 integration with 0.3.0, verify menu routing and wire regressions. |
| V1-BASH | 🔴 | v1/bash-only | Restrict advertised and dispatched tools and verify composable Bash scripts. |
| V1-GOAL | 🔴 | v1/goal | Session objective, CLI, slash, provider context and continuation. |
| V1-DRAFT | 🔴 | v1/draft | Durable scoped draft, dismissal and restore. |
| V1-DELTA | 🔴 | v1/integration | Compare v0.0.21 and check session, prompt, tool output and model gaps. |
| V1-P6 | 🔴 | v1/integration | Reconcile outstanding Phase 6 and issue acceptance against the build. |
| V1-QA | 🔴 | v1/integration | Gate, paired real renders, sweep, CI, review and preview. |
| V1-SHIP | 🔴 | v1/integration | Package 1.0.0, verify distribution, install and smoke. |
