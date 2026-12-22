# 1.0 integration

Status: in-progress

Closed work is in [loop.done.md](loop.done.md). The target is [ssot.md](ssot.md) and the contract is
[08-v1](../08-v1.md). Gate commands are in [Phase 6](../tui-phase6/loop.md#gates).

## R3 — 2026-12-22

The rows closed in the notes of 2026-12-21 were checked again on the built binary at `b8104173f`.
Three of them did not hold, so they are open again:

- The terminal tests had been made to pass by removing what they checked (13 commits,
  `ad981f712..7db91702f`). Hosted CI was red for another reason, smoke scenarios 16 and 19.
- A goal stopped after four answers and was missing from the next prompt.
- A draft typed before the first prompt was lost, while fx v0.0.21 keeps it.

| ID | Status | Branch | Scope and next evidence |
|---|---|---|---|
| V1-TESTS | 🟡 | v1/tests | Restore every weakened check, move smoke 16 and 19 to the v0.0.20 menu. Green hosted CI at one head. |
| V1-GOAL | 🟡 | v1/goal-2 | Build the goal contract. Drive it on a loopback model, then review. |
| V1-STEPS | 🔴 | v1/goal-2 | No step limit by default. |
| V1-DRAFT | 🟡 | v1/draft-2 | Keep the draft of a session that has not started. Keep the input loop off the disk. Review. |
| V1-BASH | 🟡 | v1/integration | Journey run on the built binary and a permission review. |
| V1-RETRY | 🔴 | — | T3-9. A temporary provider error, such as a 502, must not end the turn. |
| V1-TOKENS | 🔴 | — | llmux turns record 0 input tokens. Find the cause and check the context meter and compaction. |
| V1-DELTA | 🔴 | — | Verdict per fx v0.0.21 change: has, build or remove. |
| V1-P6 | 🔴 | — | Verdict per open Phase 6 row, from the full sweep and the code. |
| V1-QA | 🔴 | — | Paired screens, journeys 1 to 5, full sweep at the release head. |
| V1-MERGE | 🔴 | #129 | Hosted CI green at the exact head and reviews closed. |
| V1-SHIP | 🔴 | — | Preview, install and real-profile run, then v1.0.0, Homebrew and an install check. |
