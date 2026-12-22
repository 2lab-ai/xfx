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

Scope and reasons are in [09-v1-scope](../09-v1-scope.md). One unit is one worker, one worktree and one
review, and it wires its own part of the shell. The first slice joins `v1/integration`, the rest go to
`main` by their own pull requests. At most four workers run at once, because test suites share one
machine-wide lock, and at most one of them owns `src/tui/shell.rs`.

| ID | Status | Branch | Scope and next evidence |
|---|---|---|---|
| V1-TESTS | 🟡 | v1/tests | Every weakened check restored, smoke 16 and 19 on the v0.0.20 menu, hosted CI green. |
| V1-GOAL | 🟡 | v1/goal-2 | [Goal contract](../08-v1.md#goal-contract), driven on a loopback model and reviewed. V1-STEPS is part of it. |
| V1-TOKENS | 🟡 | v1/tokens | Counts merged per counter. Meter visible on a llmux turn. Compaction counts instructions and tools. |
| V1-TAIL | 🟡 | v1/tail | Head and tail kept, also after resume. No half secret at a cut. |
| V1-PROMPT | 🔴 | v1/prompt | [Base instructions](../08-v1.md#base-instructions) in the request, checked on the wire and on live models. |
| V1-RETRY | 🔴 | v1/retry | 503 for a minute, a cut stream and a refused connection all recover. Esc and typing during a wait. |
| V1-LONGCMD | 🔴 | v1/longcmd | A three-minute command finishes. Wait, stop, quit and hang-up leave no process behind. |
| V1-LENGTH | 🔴 | v1/length | A 20,000-token answer arrives whole. A cut one says so in the TUI, `ask` and `--json`. |
| V1-DRAFT | 🔴 | v1/draft-2 | [Draft contract](../08-v1.md#draft-contract), with a kill between typing and sending. |
| V1-RESUME | 🔴 | v1/resume | Folder question, question asked again, note on calls that may have run, 100 MB log. |
| V1-FORK | 🔴 | v1/fork | Fork after the last turn, title on demand, titles on llmux. |
| V1-FIND | 🔴 | v1/find | Suggestions for a wrong name. A Korean query finds a described tool. |
| V1-MCP | 🔴 | v1/mcp | Connecting row, left-out reasons, missing command, outside edits, five-minute limit. |
| V1-GUARD | 🔴 | v1/guard | Control files ask in every mode. Masking corpus from v0.0.21. Security review. |
| V1-ISSUES | 🔴 | v1/issues | #6, #14, #16, #27 by code and test. `doctor` exit code. |
| V1-BASH | 🟡 | v1/integration | Journey passed at `b8104173f`: helper written and used again, forged call refused before the batch ran, no terminal means refusal. Security review open. |
| V1-REPIN | 🔴 | v1/repin | v0.0.21 pin, inventory, scenarios, ledger, workflows. Full sweep as the new floor. Before every screen unit. |
| V1-MENUS | 🔴 | v1/menus | Esc, Ctrl+C, Ctrl+D and Ctrl+O on every menu with a draft and an image. |
| V1-ROWS | 🔴 | v1/rows | v0.0.21 row corpus and paired captures. |
| V1-STREAM | 🔴 | v1/stream | Partial lines formatted, no flicker, bounded frames. |
| V1-START | 🔴 | v1/start | Shell output above the launch stays. Late cursor answer. Title. |
| V1-COMPACT | 🔴 | v1/compact | Percentage, own clock and final time, manual and automatic. |
| V1-QUESTION | 🔴 | v1/question | Markdown, line breaks, resize, blank answer. |
| V1-TABLES | 🔴 | v1/tables | Boxed, borderless and card layouts. `9.` and `10.` aligned. |
| V1-COLOR | 🔴 | v1/color | `NO_COLOR`, `--no-color`, `TERM=dumb`, child `COLORFGBG`. |
| V1-THEME | 🔴 | v1/theme | Shipped and user themes, live preview, rollback, tables repainted. |
| V1-COPY | 🔴 | v1/copy | Targets and picker. Text paste. |
| V1-SLASH | 🔴 | v1/slash | Registry, arguments, retired aliases, help entries. |
| V1-CALLS | 🔴 | v1/calls | One line per call with model, time and tokens. |
| V1-CRASH | 🔴 | v1/crash | Forced panic leaves a 0600 masked record. |
| V1-LONGTURN | 🔴 | v1/longturn | Key-to-frame time with 500 tool rows, resize pairs. Build only what the numbers ask. |
| V1-QA | 🔴 | — | Paired screens, journeys 1 to 5, full v0.0.21 sweep at the release head against the V1-REPIN floor. |
| V1-MERGE | 🔴 | #129 | Hosted CI green at the exact head. Reviews closed. |
| V1-SHIP | 🔴 | — | Preview, install, real-profile run, v1.0.0, Homebrew, install check. |
