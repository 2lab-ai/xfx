---
title: Phase 6 research -- transcript, tables, questions, trace, and terminal protocols (fx v0.0.16 -> fx v0.0.19)
type: research
tags: [xfx, tui, fx-parity, phase6, transcript, tables, questions, trace]
---

# Cluster 3 Research: Transcript, Tables, Questions, `Ctrl+O`, `/trace` & Terminal Protocols

Date: 2026-12-09
Upstream range: `fx v0.0.16` (`481104fd`) -> `fx v0.0.19` (`8f46e26e1`)
Current `xfx` baseline: `2e84fe75`

---

## 1. `[LIVE]` Screen & Wire Observations (`fx v0.0.19`)

### 1.1 Refreshed Single-Row Tool View, Filenames, Failed Row & Turn Recap (`[LIVE]`, `[CHANGED-VS-0.0.16]`)
Running a 4-tool turn (`read_file` on `sub/dir/notes.txt`, `edit_file`, passing `shell`, failing `shell` exit 7) at `40x120` produced:
```text
● Edited a file, ran commands, read a file ✗
├ Read notes.txt
├ Edited notes.txt +4/-2
├ Ran echo first-ok
└ Exited 7 echo · second-fail
...
  1 file changed +4 -2 · ran 2 commands · 0s (↑6 ↓80)
```
Key live changes vs `v0.0.16`:
- Verb-based story header (`Edited a file, ran commands, read a file ✗`) replaces count header (`● 4 tool calls · ...`), with edits always listed first.
- Filenames only (`notes.txt`, not `sub/dir/notes.txt`).
- Failed call fits on one single row with inline ` · <reason>` (`Exited 7 echo · second-fail`).
- Turn summary prepends compact recap (`1 file changed +4 -2 · ran 2 commands · 0s (↑6 ↓80)`).

### 1.2 Ordered List Alignment & Word-Breaking Table (`[LIVE]`, `[CHANGED-VS-0.0.16]`)
- Ordered lists right-align numbers up to 3 digits so dots line up cleanly:
  ```text
      1. First item
      ...
      9. Ninth
     10. Tenth item aligned
     11. Eleventh item
  ```
- Resizing to `40x60` (`p2-table-ctrlo-settings / narrow-table`) broke an 89-char unbroken column header and 72-char snake_case cell inside a 42-col cell instead of overflowing:
  ```text
    ┌─────┬──────────────────────────────────────────┬───────┐
    │ Key │ VeryLongUnbrokenIdentifierColumnValueTha │ Notes │
    │     │ tMustWordBreakInsideTheTableCellInsteadO │       │
    │     │ fWidening                                │       │
    ├─────┼──────────────────────────────────────────┼───────┤
    │ a   │ supercalifragilisticexpialidocious_      │ short │
    │     │ abcdefghijklmnopqrstuvwxyz_0123456789    │       │
    └─────┴──────────────────────────────────────────┴───────┘
  ```

### 1.3 Markdown Questions & Blank Custom Answer Guard (`[LIVE]`, `[CHANGED-VS-0.0.16]`)
- Sending a question containing `**bold**`, `` `code` ``, and a bullet list rendered the bullets and inline Markdown styles inside the question panel AND inside the answered transcript resolution (`1) Pick strategy with code:\n   • item one\n   • item two\n   custom reply`).
- Navigating to `3) Other` and pressing `Enter` on an empty custom answer did **not** submit; typing `custom reply` + `Enter` submitted and moved directly to the next tool call in a new row below the answered question.
- Live ANSI check (`ci-core.txt` `question`): selected option row (`1) Postgres`) dropped bold (`\x1b[38;5;255m` without `\x1b[1m`).

### 1.4 Full Transcript (`Ctrl+O`), `/stats`, `/trace` JSONL & Retry Status Line (`[LIVE]`, `[CHANGED-VS-0.0.16]`)
- `Ctrl+O` (`ctrlo-top`) displays session header (`13:04:47 · session: provider: gateway · model: fake/model-a · effort: auto`, `tools: 12 advertised (...)`), compact date-aware `HH:MM:SS` timestamps, and per-call model rows:
  ```text
    13:04:49 · model-a · 0.0 s · in 1,200 · out 40 · no gen ID returned
  ```
- `/stats` changed from token/turn stats to rendering counters:
  ```text
  * stats: ansi_bytes=14677, redraws=0, debounced_resizes=0, footer_updates=0, stream_chunks=0
  ```
- `/trace` wrote `<scratch___>/fxtmp/fx-trace-2026-12-09-040311-354f78d0b9b5.jsonl` (JSONL instead of `.md`) and printed `* Trace copied to clipboard. Review and redact it before sharing.`.
- Live retry banner observed during gateway failure (`probe-menus-fuzzy-esc`):
  `⚠ Gateway error · retrying in 1s (try 2)` -> `⚠ Gateway error · retrying in 2s (try 3)`.
- Warning notice glyph changed from `!` to `⚠` (`ci-core.txt` `allowlist-remember`: `⚠ permissions: saved-session permission rule not found`).

### 1.5 Startup Viewport Without 10 Blank Lines (`[LIVE]`, `[CHANGED-VS-0.0.16]`)
- Direct 30x100 PTY probe answering `CSI 6n` with `\x1b[12;1R` confirmed `v0.0.19` emits **0** `\r\n` scrollback pushes and paints directly at row 12 (`\x1b[12;1H`), preserving shell output above `fx` (whereas `v0.0.16` emitted 11 `\r\n` lines and cleared rows 1..11). Window title switched from OSC 2 + BEL to OSC 0 + ST (`\x1b]0;...\x1b\\`).

### 1.6 `[SOURCE-ONLY / 미조작]` Boundaries
- **OSC 9;4 terminal progress** (`terminal_progress.zig`) & **OSC 7577 program resume** (`program_resume.zig`) — suppressed inside tmux or require `OSC7577_TOKEN`; verified from source and require non-tmux PTY tests.
- **Compaction streaming `%` counter, post-compaction instant `Ctrl+O` archive prewarm, crash-loop guard (`crash_loop_after = 3`), `Interrupted turn · /resume to continue`, out-of-credits/daily-limit pickers, `Still running` steered shell, and footer shrink mid-turn** — verified at exact `path:line@8f46e26e1` below; require dedicated fakegw scenarios in Wave 1/2.

---

## 2. Exact Upstream Source Rules (`@8f46e26e1`)

### 2.1 Refreshed Tool Story Projection & Compaction
- **Story headers (`src/ui/transcript/tool_group_projection.zig:2239-2277,2805-2906,7865-7877@8f46e26e1`):**
  - `WorkKind` priority: `edits, subagents, commands, sessions, mcp, web_pages, web_searches, tool_opens, skill_opens, toolbox_searches, reads, output_reads, searches, opens, other_calls`. Edits always first; max `header_max_parts = 3` + `, and more`. Collapsed edit headers carry `+N/-M`. `✓`/`✗` withheld while any command is running or `Still running`. Single-row groups promote directly to `● <row> [✓/✗]`.
- **Filenames, safe OSC 8 links, merging & newest command steps (`:3409-3433,5528-5693,6560-6762,8396-8450@8f46e26e1`):**
  - Basename only (`readRowPhrase`, `editRowPhrase`, `pendingPathPhrase`); OSC 8 `file://` links emitted only from `resolved_path` passing `linkOpensSafely` (blocks extensionless files and 18 macOS runnable extensions like `.app`, `.command`, `.pkg`, `.jar`).
  - `buildStoryRows` merges by `StoryIdentity` (`Read a.zig, b.zig`; per-file summed `+N/-M · K edits`; consecutive commands naming newest steps with `+N earlier`); `joinRepeatedRows` collapses identical finished rows into `· N calls` / `· N messages`.
- **Single-line failed calls & wide `+N/-M` preservation (`:849-915,6105-6146,7941-7970@8f46e26e1`):**
  - `clipStoryRow` appends ` · <reason>` (`story_reason_min_cols = 8`), dropping older command steps before the reason. `clipKeepingDiffStats` preserves trailing `+N`, `-N`, `+N / -M`, `+N/-M` unless `suffix_width * 2 > cols`.
- **`Still running`, streaming `toolbox` & question group break (`src/core/agent/runtime/tool_presentation.zig:177-316,831-879,1909-1944@8f46e26e1`):**
  - `shell` returning `"state":"running"` displays `Still running` and withholds `✓`.
  - Streaming `toolbox` stays hidden until complete `"run"`/`"open"` action string is extracted.
  - Answered questions, `.user_turn`, compact-visible `.semantic_notice`, and operational `.assistant_turn` break the active tool group.
- **Compaction progress & instant `Ctrl+O` (`compaction_progress.zig:26-118`, `compactor/progress.zig:60-160`, `activity_status.zig:10-85`, `transcript_window.zig:1-200`, `runtime.zig:9460-9495@8f46e26e1`):**
  - Own 0-based clock for both manual and auto compaction; `• Compacting 23% (53s)` (no `Preparing compaction`; `100%` only in `.publication`); commits `Context compacted (2m10s)` notice.
  - Between turns, prewarms 1 page (`max_source_entries = 256`) of the older compaction cycle so `Ctrl+O` opens immediately.

### 2.2 Tables, Markdown Questions, Ordered Lists & Streaming Pacer
- **3-tier tables (`src/ui/render_engine/table_layout.zig:1-310`, `transcript_blocks.zig:1649-1980@8f46e26e1`):** `.boxed` -> `.borderless` (`borderless_gap_cells = 2`, blank body-row gap only when wrapped) -> `.cards`. Word/token breaking: `whole_word_cells = 16`, `min_column_cells = 3`, `long_token_cells = 20`, `token_break_marks = "/-_,"`, `closing_punctuation = ",.;:)]}!?"`, `tokenHeavy()` settled first. Borders use theme `rule_open`; wrapped cells carry and close `SgrState` + OSC 8 per line.
- **Markdown questions & blank guard (`ask_user_question.zig:417-427`, `markdown_document.zig:1-269`, `question_resolution.zig:1-243`, `question_ui.zig:18-360`, `question_prompt.zig:647-652@8f46e26e1`):** Preserves `\n` in question text; renders question, descriptions, and dynamically re-laid-out resolutions via `markdown_document`; blocks submitting blank/whitespace-only custom answer when `options.len > 1`.
- **Ordered list alignment (`block_render.zig:97-156`, `assistant_presentation.zig:195-200,700-730`, `assistant_wrap.zig@8f46e26e1`):** `ordered_number_columns = 3` right-aligned (quoted lists stay `.as_written`); nested children shift by `orderedMarkerPad`.
- **Word-by-word streaming (`assistant_presentation.zig:686-960`, `pacer.zig:55-146,720-820@8f46e26e1`):** Provisional partial-line formatting (`inlineMode`, hides bare block markers, completes open table headers); frame-windowed pacer (`16 ms` frame, `100 ms` drain/rate/finish windows, `TailSlot` cap 4096, `holdModelCall`).

### 2.3 Full Transcript, `/trace` JSONL, Secret Masking & Terminal Sanitization
- **Full transcript model calls (`model_call_record.zig:1-110`, `full_transcript_metadata.zig:10-160`, `full_transcript_screen.zig:6309-6439@8f46e26e1`):** `HH:MM:SS` (or `Mon D HH:MM:SS` on date change), `<model> [via <served_by>] · 2.1 s · in 1,204 · out 188 [· recovered on try N] · <gen_id | no gen ID returned> [· cancelled] [(compaction)]`; 2-line failed calls (warning if retrying, else error); `Turn · HH:MM:SS · <summary>`.
- **`/trace` JSONL (`trace_report.zig:1-445,2712-3000,3620-3677@8f46e26e1`):** `fx-trace-YYYY-MM-DD-HHMMSS-<12hex>.jsonl` (`format_version: 1`); records `fx_trace`..`end` including `subagents`, `network_call` (provider, cache read/write, `first_output_ms` TTFT, `generation_id`), 32 whole `failed_tool_call`s (8 KiB head+tail), `sign_in`, `auto_reviews`, `git`, `settings`, `skills`, masked `shadow_grid.visible_rows`.
- **Secret masking & sanitization (`text_utils.zig:649-1800`, `url_reader.zig:1-140@8f46e26e1`):** `SecretValues` (1024 cap) + `maskSecretPieces` (wrapped rows & borderless tables) + `maskSecretTailsAfterBreaks` (split across real or escaped `\n`) + quoted assignment restoration + nested URL redaction (`[redacted URL]`). `terminal_safe` escapes C0/DEL/C1, bidi including **`U+061C`**, and **Unicode Tags `U+E0000..=U+E007F`** across replies (before Markdown), tool names, model IDs, approvals, tables, wait cards, MCP errors, and HTTP errors.

### 2.4 Startup Viewport, Window Stability, Recovery & Terminal Protocols
- **Startup viewport (`render.zig:23`, `app_bootstrap_runtime.zig:438`, `app_lifecycle.zig:379-397,1697@8f46e26e1`):** `welcome_message_reserved_rows` `11 -> 2` (`0` on resume); push scrollback only when needed; skip shutdown erase if no frame committed.
- **Frozen prefix, transcript window, footer shrink & resize interlock (`frozen_prefix.zig`, `transcript_window.zig`, `resize_runtime.zig:70-171`, `transcript/runtime.zig:11387-11410@8f46e26e1`):** Content-hashed prefix cache; 256-entry window state machine; `ResizeApprovalInterlock`; `paintedStableTargetWouldRewind` checks on-screen `history_visual_offset` so shrinking footer mid-turn never crashes.
- **Recovery & interrupted turns (`recovery.zig:155,274-282,590-967`, `app_session_runtime.zig:1819-1842`, `gateway_error_format.zig:85-165`, `app_callbacks.zig:1624-1667@8f46e26e1`):** Plain `fx` emits `Interrupted turn · /resume to continue`; crash continuation caps at `crash_loop_after = 3`; unlimited TUI transient retries with exact waiting/retrying/need-user strings; 3x `content_filter` resend; empty-composer `Enter` resend & 1-`Esc` cancel on `need_user`; out-of-credits & daily-limit pickers; plain-word `body` vs Ctrl+O `codes` split; restarted answer replaces un-scrolled partial answer in place (else `↻ Restarted the answer`).
- **Terminal protocols (`mode_rearm.zig:1-82`, `terminal_progress.zig:1-200`, `program_resume.zig:1-180`, `program_status.zig:28,63+@8f46e26e1`):** `mode_rearm` (30s + SIGCONT re-arming `?2004h`, `?5522h`, `?2031h`+`?996n`); OSC 9;4 `terminal_progress` (`0;0` clear, `3;0` working, `4;100` blocked, `2;100` error, 5s keepalive, emulator allowlist excluding tmux/screen/zellij/dumb); OSC 7577 `program_resume` (`OSC7577_TOKEN`); OSC 7501 raised to `2048 B` + 63 subagent records.

---

## 3. Current `xfx` State (`@2e84fe75`)

- `src/tui/toolgroup.rs`: v0.0.16 count headers, full paths, 1 row/call, no merging/recap/`Still running`/single-line failed clip/wide `+N/-M`.
- `src/tui/compaction.rs`: `Preparing compaction`, no `%` counter, auto-compaction shares turn clock, no `Context compacted (Xs)` notice, no Ctrl+O archive prewarm.
- `src/tui/blocks.rs:536-758`: 2-tier tables only (no `.borderless`, no token-break solver, hardcoded `DIM_OPEN`).
- `src/markdown/block_render.rs:109-130` & `src/tui/prose.rs:87-143`: unaligned ordered list numbers.
- `src/tools/question.rs:241` & `src/tui/question.rs:782-865,1195-1200`: flattens `\n`, plain bold question text, pre-wrapped resolutions, no blank custom-answer guard.
- `src/markdown/processor.rs:331-348` & `src/tui/pacer.rs:52-65`: line-buffered Markdown + byte-CPS pacer (no provisional word streaming).
- `src/tui/full_transcript.rs:138-367`: v0.0.16 `YYYY-MM-DD HH:MM:SS.mmm TZ` headings and multiline `* network:` blocks.
- `src/trace.rs:173`: writes Markdown `.md` with flat single-pass `mask_secrets`.
- `src/tui/probe.rs:534`: `STARTUP_BODY_ROWS = 11` (still reserves 10 blank rows + `startup_scrollback`).
- `src/tui/retry.rs:1-688`: v0.0.16 3-try cap, old error strings, no Enter-to-resend, no credits picker, no in-place restart replacement, no `Interrupted turn` hint.
- `src/tui/term.rs` & `src/tui/program_status.rs:44`: `MAX_MESSAGE_BYTES = 256`; no `mode_rearm`, no OSC 9;4, no OSC 7577.
- Notice warning glyph in `src/tui/notice.rs` still uses `!` instead of `⚠`.

---

## 4. Proposed Disjoint Units

| Unit ID | Title | Owned `xfx` Files | Tags | Acceptance Criteria |
|---|---|---|---|---|
| **T3-1** | Unified Terminal Sanitization, Warning Glyph `⚠` & Secret Masking | `src/tui/sanitize.rs` (new), `src/tui/{bridge,statusline,drawn_wider,notice}.rs` | `S` | Canonical `terminal_safe` covering C0/DEL/C1/`U+061C`/Unicode Tags `U+E0000..=U+E007F`; sanitize replies pre-Markdown; `SecretValues` + `mask_secret_pieces` + cross-line tails + quoted assignment + nested URL redaction; warning glyph `!` -> `⚠`. |
| **T3-2** | Refreshed Tool Story Projection & Single-Row Tool View | `src/tui/toolgroup.rs`, `src/tools/spec.rs` (presentation metadata) | `S` | Verb `StoryHeader`, 1-row promotion, basenames + safe OSC 8 `file://` (`linkOpensSafely`), row merging & `· N calls`, newest command steps, single-line failed clip, `clipKeepingDiffStats`, `Still running`, streaming `toolbox` naming, turn recap, question/notice group breaks. |
| **T3-3** | Compaction Progress, Own Clock & Notice | `src/tui/compaction.rs`, `src/compactor/progress.rs` (new) | | Streaming summary `%` counter, 0-based clock for manual+auto, `• Compacting N% (Ts)`, `Context compacted (2m10s)` notice, updated feedback labels. |
| **T3-4** | 3-Tier Table Layout & Ordered List Alignment | `src/tui/blocks.rs`, `src/markdown/block_render.rs`, `src/tui/prose.rs` | | `.boxed`/`.borderless`/`.cards` tables, `whole_word_cells=16`/`tokenHeavy()`/punctuation-safe breaks, theme `rule_open` + SGR/OSC8 carry+close; 3-col right-aligned ordered list numbers (non-quoted) + themed hanging indents. |
| **T3-5** | Markdown Questions & Blank Custom Answer Guard | `src/tools/question.rs`, `src/tui/question.rs`, `src/markdown/document.rs` (new) | | Preserve `\n` in question text; render panel & live-resized resolutions via `markdown/document.rs`; drop bold on selected choice; block blank custom answer when `options.len() > 1`. |
| **T3-6** | Word-by-Word Live Streaming & Frame Pacer | `src/markdown/{processor,inline_render}.rs`, `src/tui/pacer.rs` | | Provisional partial-line formatting (`inlineMode`); 16ms/100ms frame pacer, `TailSlot` (4096), `hold_model_call`, theme-owned `SgrState`. |
| **T3-7** | Full Transcript (`Ctrl+O`) Model Call Rows & Archive Paging | `src/tui/full_transcript.rs`, `src/tui/full_transcript/{position,tool_status}.rs` | | Compact `model call` rows (model, `via`, time, tokens, `gen_id`, `recovered on try N`), 2-line failed calls, `HH:MM:SS` / `Mon D` clock, `Turn · HH:MM:SS`, 256-entry prewarmed compaction archive page. |
| **T3-8** | `/trace` JSONL Format & Expanded Diagnostics | `src/trace.rs`, `src/tui/trace.rs` | `S` | `xfx-trace-YYYY-MM-DD-HHMMSS-<12hex>.jsonl` (`format_version: 1`), full record stream (subagents, 32 failed tool calls, cache/TTFT/provider, sign-in, auto_reviews, git, settings, skills), `mask_secret_pieces` on `shadow_grid`. |
| **T3-9** | Recovery State Machine, Plain-Word Errors & Credits Pickers | `src/tui/{retry,credits_ask}.rs`, `src/gateway/error_format.rs` (new) | | Unlimited TUI transient retry + exact status strings (`⚠ <cause> · retrying in Ts (try N)`), 3x `content_filter` resend, 32B CRC-32 record + `crash_loop_after=3`, `HttpErrorNotice` body/codes split, out-of-credits/daily-limit pickers, `↻ Restarted the answer`. |
| **T3-10** | Terminal Protocols (`mode_rearm`, OSC 9;4, OSC 7577) & Startup Viewport | `src/tui/{term,probe,signals,program_status}.rs`, `src/tui/{terminal_progress,program_resume,mode_rearm}.rs` (new) | `S` | `STARTUP_BODY_ROWS = 2` (`0` resume, no 10 blank rows); OSC 0 + ST title; 30s+SIGCONT `mode_rearm`; OSC 9;4 progress with emulator matrix; OSC 7577 (`OSC7577_TOKEN`); OSC 7501 2048B + 63 subagent records. |
| **T3-11** | Transcript Window, Frozen Prefix, Footer Shrink, `/stats` & Shell Wiring | `src/tui/{transcript,frame,shell,event_loop,mod}.rs` | | Content-hashed `frozen_prefix`, 256-entry `transcript_window`, incremental resume write, `ResizeApprovalInterlock`, footer-shrink rewind check against on-screen offset, in-place broken-answer replace, `Interrupted turn · /resume to continue`, `Enter`-resend/1-`Esc` cancel on `need_user`, `/stats` rendering counters. |

---

## 5. Harness Needs

1. **`scripts/fxcap/capture.sh` (`reports` verb):** Update glob from `*-trace-*.md` to `*-trace-*.{jsonl,md}` preserving extension (`test_capture.py:1265` too).
2. **`scripts/fxcap/parity-ledger.toml` & `ledger.py`:** Update `trace-file-name` regex for `.jsonl`, extend `transcript-timestamp` (`HH:MM:SS` / `Mon D`), `network-ms` (`model call` row), `activity-pulse`/`activity-clock` (`Compacting N%`), `turn-wall-time` (recap prefix), broaden `ledger.py` `FX_REF` regex past `@c1db9191`, and re-audit expired v0.0.16 `arabic-letter-mark` / `call-row-raw-argument` divergences (now fixed upstream in `v0.0.19`).
3. **New scenarios:** Story-header tool group + `Still running` + failed clip + wide `+N/-M`; `.borderless`/`.cards` tables; Markdown questions + blank custom answer; ordered lists `1.`..`100.`; `/trace` `.jsonl` secret masking; `Interrupted turn` + `Enter`-resend + footer shrink; non-tmux PTY tests for OSC 9;4, OSC 7577, `mode_rearm`, and row-12 startup scrollback.
