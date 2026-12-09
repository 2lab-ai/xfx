# TUI Phase 6 — SSOT (`fx v0.0.16` -> `fx v0.0.19`)

Status: **planned** (Phase 1 Delta Research complete 2026-12-09; ready for Wave 0 & Wave 1 dispatch)
Date: 2026-12-09
Base: `origin/main` (`2e84fe75`, post-Phase 5 `fx v0.0.16` parity)
Old pin: `vercel-labs/fx` **v0.0.16** (`481104fdbc247aab4e987e875402dc735e82642e`, released 2026-10-29) — `fx-macos-aarch64.tar.gz` sha256 `2158a8d42e77457a774400d225d9802bb6c0e60a0bb0674a1116bc31252490d6`, executable sha256 `8e6cda2efddb1d116ccc291e678809b3dd0be342fdb84bbdf3c683d179a3c6a2`.
New pin: `vercel-labs/fx` **v0.0.19** (`8f46e26e1d69e1843ed7f0c77c114f24ff48b0a9`, released 2026-12-08/09) — `https://github.com/vercel-labs/fx/releases/download/v0.0.19/fx-macos-aarch64.tar.gz`, tarball sha256 `851a53a0c1a9028bb63a4ecd15ba96c5e97bda91e239e3a7995a33a7f112fcb0`, executable sha256 `b2befaab444682b59ca755de9ca53d810cae4476ea67f7776b2439c974bf396e`.

---

## Verbatim User Goal

> 최신 fx랑 비교해서 ui쪽으로 모든 기능 구현하고 기본적으로 최신 fx ui를 그대로 구현해줘

Carried program constraints (`.prd/07-fx-parity-program.md`):
- Preview channel only (no `v*` tag, no stable release without explicit confirmation).
- Running pinned `fx v0.0.19` binary is the UI oracle beside `xfx` at identical geometry through `scripts/fxcap/capture.sh` with `FX_AUTO_UPGRADE=0`, isolated tmux sockets, fake credentials, and loopback `fakegw.ts`.
- Never restart the user's `llmux` daemon or touch the user's default tmux server; captures never reach browser, clipboard, or speakers; kill by PID only.
- Public repository hygiene: **zero** local paths, usernames, or credentials in any committed file or commit message (`scripts/check-no-local-paths.sh` and `scripts/check-no-secrets.sh` green on every PR).
- One unit = one worker = one worktree = one PR straight to `main`; shared hot files have one owner unit per wave.

---

## Research Basis (`.prd/tui-phase6/research/`)

Seven evidence-backed research documents produced 2026-12-09 combining live `fx v0.0.19` vs `fx v0.0.16` captures (`[LIVE]`, `[CHANGED-VS-0.0.16]`), exact upstream source citations (`path:line@8f46e26e1`), explicit `[SOURCE-ONLY / 미조작]` boundaries, and current `xfx` state (`@2e84fe75`):

1. `research/inventory-diff.md` — Complete live `/help` (38 -> **44** visible slash commands; +7 added, -1 `/alias`, -1 alias `/setup`, 4 descriptions changed), redesigned `menu_frame.zig` `/` popup (`commands` + 5 rows + `↓ 39 more`, breaking `inventory.py`), `/settings` (14 -> 15 rows), and top-level + all-subcommand CLI `--help` diffs.
2. `research/sweep-delta.md` — Complete live `scripts/fxcap/ci-core.txt` sweep delta (10/10 ran, 0 errors/timeouts, 53 snap pairs: **32 identical**, **8 ANSI-only diff**, **13 text changed** across 7 root causes) + live 30x100 PTY startup scrollback proof (0 blank lines vs 11, `?5522h`, OSC 0+ST title) + 29 repo-wide broken v0.0.16 scenarios cataloged for Wave 0.
3. `research/themes-and-copy.md` — 4 shipped themes (`geist`, `breadbin`, `dotmatrix`, `beige`), `/theme ` inline picker, `fx theme` CLI, VS Code theme parser, OSC 10/11 & table retint, `/copy ` inline target picker (`copy_targets` over 3 replies), kitty OSC 5522 `clipboard_protocol`, `NO_COLOR`/`TERM=dumb`.
4. `research/menus-pickers-and-input.md` — `menu_frame.zig`, `fuzzy_match.zig` (`/mdl` -> `/model`), `/effort` type-to-filter, `/usage` live search + `Ctrl+R`, `/model` Fast vs Fast mode vs Ultrafast mode + `fast_variant_of` folding + GPT version ordering + Token Pass + `/credits`, `Ctrl+T` effort cycle, `Esc`/`Ctrl+C`/`Ctrl+D` closing menus & restoring draft+images, `Ctrl+Backspace` & cross-line `Cmd+Backspace`/`Ctrl+U`, wait-for-arg (`/rename`, `/image`, `/shell`), `\`+`\n` lexer, personal `shortcuts.*`, paste framing & stall timeout.
5. `research/transcript-tables-and-questions.md` — Refreshed single-row tool story view, filenames + safe OSC 8 `file://`, `Still running`, wide `+N/-M`, compaction `%` + own clock, 3-tier word-breaking tables + ordered-list alignment, Markdown questions + blank custom answer guard, word-by-word streaming pacer, `Ctrl+O` model call rows + 256-entry archive prewarm, `/trace` JSONL + cross-line/table/URL secret masking, warning glyph `!` -> `⚠`, recovery state machine + `Interrupted turn`, `mode_rearm`/OSC 9;4/OSC 7577, `frozen_prefix`/`transcript_window`/footer-shrink stability, `/stats` rendering counters.
6. `research/agents-instances-and-trust.md` — Subagents (7 actions, 2-level nesting, `capChildMode`, fail-closed parent approval, Wait Cards), `/agents`/`Down`/`Ctrl+X`, `/launch`/`/close`/`--instances`, `--profile`, `XFX_HOME`, unified `/trust` + `.mcp.json` startup notice + hooks engine, `/mcp` loading `• ` + 7-reason `left out` + shared stdio owner + `mcp call` bridge, `sessions --live` + CLI `session fork` + `--tail` + `index.jsonl` fast `/resume`.
7. `research/cli-config-and-tensions.md` — `fx config`, `fx completion`, `fx doctor` 8-area model, `fx ask` flags, security hardening (deny-blocks-calls, `web_fetch` wildcard deny/ask, JSON depth 64/128, URL space/control/IPv6, secret zeroing, `CLOEXEC`, crash JSONL, safe doctor quoting), CHANGELOG-vs-HEAD corrections (`statusLine`/`notifications` still read forever; project-file read depth reverted), and explicit `xfx` tensions (`D1`–`D10`).

---

## Prioritized Wave Plan

Tags: **`S`** = security-sensitive (extra security review required; no round cap); **`D`** = waits on explicit user decision gate before coding.

### Wave 0 — Toolchain & Oracle Repin (Prerequisite for `v0.0.19` Sweeps)

| Unit | Tag | Owned Files | Scope & Acceptance Criteria |
|---|---|---|---|
| **TOOLCHAIN-1100** | | `.github/workflows/{ci,preview,release,sweep,sweep-full}.yml` | Align Rust toolchain pin across all 5 workflows (`ci.yml` pins `1.99.1` while the other 4 float on `stable`, which drifts to Rust 1.100+); verify `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test --locked` pass on the pinned toolchain. |
| **REPIN-V0.0.19** | `S` | `scripts/fxcap/{ci-fetch.sh,parity-ledger.toml,ledger.py,inventory.py,capture.sh,ci-core.txt,test_ci_sweep.py,test_sweep.py,test_capture.py}`, `scripts/fxcap/inventory/inventory.cap`, `.github/workflows/{sweep,sweep-full}.yml`, 29 migrated scenarios in `scripts/fxcap/scenarios/`, `UPSTREAM.md` | Pin `v0.0.19` tarball (`851a53a0...`) + binary (`b2befaab...`) sha256s; add `[[pin]] name = "v0.0.19"`; update `inventory.py` + `inventory.cap` for `commands` lowercase header, `↓ N more`, and 4-row step; update `capture.sh` `reports` glob for `.jsonl` + `themefile` + fake `pbpaste`; update `parity-ledger.toml` normalizations (`trace-file-name` `.jsonl`, `transcript-timestamp` `HH:MM:SS`/`Mon D`, `network-ms` model call, `activity-pulse`/`activity-clock` `Compacting N%`, `turn-wall-time` recap) & `ledger.py` `FX_REF`; migrate 29 broken v0.0.16 scenarios (`18` `--resume-last`, `4` `/allowlist user\|local`, `3` `/alias`, `2` `/setup`, `2` `startup_scrollback`) and replace `settings-scrollback` in `ci-core.txt`. |

### Wave 1 — Independent UI & Security Foundations (Immediately Dispatchable in Parallel)

Every Wave 1 unit has **zero file overlap** and **zero blocking user decisions**:

| Unit | Tag | Owned `xfx` Files | Scope & Acceptance Criteria |
|---|---|---|---|
| **TC-1** | `S` | `src/theme/*` (new, incl. 8 shipped JSONs), `src/markdown/{theme,code_highlight}.rs` | 40 color + 10 syntax slots; `off`/`fx`/4 shipped themes (`geist`, `breadbin`, `dotmatrix`, `beige` light+dark); native + VS Code parser (`max_findings=200`, error evicts warning); draft 2020-12 schema; FIFO (`O_NONBLOCK`)/symlink/1 MiB/500-file safety; distinct padded escapes + single-pass `theme_retint`. |
| **TC-6** | `S` | `src/copy_targets.rs` (new), `src/clipboard.rs`, `src/tui/worker.rs` | Scan 3 newest non-empty replies; extract `all`, `cmd` (shell fence + POSIX/bash/zsh/ksh `$ ` lexer), `code`, `table`, `list`, `quote`, `heading`, `footnote`, `definition`, `thematic_break`, `paragraph`; strict `[a-z0-9_]` 48-char labels; 1000-target/16-depth caps; 5s copy write deadline + `pbpaste`/`xclip -o` `read_text`. |
| **M2-1** | | `src/tui/fuzzy_match.rs` (new), `src/tui/model_search.rs` | Full R1–R12 ordered-subsequence fuzzy matcher (`exact > prefix > substring > words > fuzzy`, `.name` vs `.text`, 64-char cap, digit<->non-digit word starts, ASCII fold / UTF-8 exact bytes, `Ranking` & `Filter`), matching `/mdl` -> `/model` and full upstream test corpus. |
| **T3-1** | `S` | `src/tui/sanitize.rs` (new), `src/tui/{bridge,statusline,drawn_wider,notice}.rs` | Canonical `terminal_safe` escaping C0/DEL/C1/bidi incl. `U+061C` & Unicode Tags `U+E0000..=U+E007F`; sanitize replies pre-Markdown; `SecretValues` + `mask_secret_pieces` (wrapped lines & borderless tables) + cross-line tails + quoted assignment + nested URL `[redacted URL]`; update warning notice glyph `!` -> `⚠`. |
| **T3-3** | | `src/tui/compaction.rs`, `src/compactor/progress.rs` (new) | Streaming summary `%` progress counter (`Progress` + `Counter`), own 0-based clock for manual & auto compaction, `• Compacting N% (Ts)` (drop `Preparing compaction`), transcript notice `Context compacted (2m10s)`, updated feedback labels. |
| **T3-4** | | `src/tui/blocks.rs`, `src/markdown/block_render.rs`, `src/tui/prose.rs` | 3-tier `table_layout` (`.boxed` -> `.borderless` -> `.cards`), `whole_word_cells=16`/`tokenHeavy()`/punctuation-safe breaks, theme `rule_open` + per-line SGR/OSC8 carry+close; 3-col right-aligned ordered list numbers (non-quoted) + themed hanging indents. |
| **T3-5** | | `src/tools/question.rs`, `src/tui/question.rs`, `src/markdown/document.rs` (new) | Preserve `\n` in question text; arbitrary-width Markdown rendering in question panel & live-resized answered resolutions; drop bold on selected option row; block blank/whitespace-only custom answer when `options.len() > 1`. |
| **A4-2** | | `src/session/index.rs` (new), `src/session/store.rs` (`list` & index sync) | Checksummed append-only `index.jsonl` with per-session stat/log stamp; re-read session log only on stamp mismatch; cancellable listing; sub-500 ms on 5,000+ synthetic sessions. |
| **C5-1** | `S` | `src/permission/rules.rs`, `src/tools/mod.rs` | Global tool-name deny blocks calls at admission (not only `Registry::offered`); `decide_web_fetch` matches `"*"`/`"web_fetch"`/`domain:*` for `deny`/`ask` while keeping exact canonical domain for `allow`. |
| **C5-2** | `S` | `src/url_authority.rs` (new), `src/secret.rs` (new), `src/gateway/mod.rs`, `src/process.rs` | Strict URL authority check (refuse ASCII `<=0x20`/`0x7f`, bad IPv6, non-digit port); one-line redacted ignore warning for invalid `XFX_GATEWAY_URL`; zero-on-drop wrapper for tokens/auth headers; child-fd `CLOEXEC` regression test. |

### Wave 2 — Dependent UI Modules (After Wave 1 Foundations Land)

| Unit | Depends On | Tag | Owned `xfx` Files | Scope Summary |
|---|---|---|---|---|
| **TC-2** | `TC-1` | `S` | `src/terminal_env.rs` (new), `src/env_exception.rs`, `scripts/check-env-reads.py`, `src/app.rs` (dumb gate), `src/output.rs` | `NO_COLOR` (non-empty only), `TERM=dumb` TUI refusal (exit 1), child `COLORFGBG` (`0;15`/`15;0`, withholding guessed dark), `--no-color`. |
| **TC-3** | `TC-1`, `TC-2`, `T3-4` | `S` | `src/tui/{theme,check,grid,frame}.rs` | Full `Theme`-backed palette; widen `check.rs` allowlists strictly for `48;2`, 16-color SGRs, OSC 10/11/110/111; tmux echo guard; retint `DocumentRow::Table` & semantic rows in active theme; `NO_COLOR` SGR stripping. |
| **M2-2** | `M2-1`, `A4-2` | | `src/tui/{menu_frame,picker,skills_menu,mcp_menu,help_menu,settings,session_picker,fork_menu}.rs` | `menu_frame.rs` (`commands`/`skills` + `< tab >` + `↓ N more`); live `&str` queries (no cached `query`); `fuzzy_match` across all 7 menus; remove `startup_scrollback` from `settings.rs`; zero-width guards; fork confirmation. |
| **M2-3** | `M2-1` | | `src/provider/{model,effort}.rs`, `src/credits.rs`, `src/tui/{model_menu,model_column}.rs` | `has_major_version_at_least`, `has_word_ignore_case`, `fast_variant_of` folding, `token_pass` grouping/headings, `Fast` vs `Fast mode` vs `Ultrafast mode`, `FactColumns`, fixed catalog height, active-model pre-selection in `/model `, omit `· ⚡︎` when Fast off, `/credits` `total_used` + `token_pass`. |
| **M2-4** | `M2-1` | | `src/tui/{effort_menu,usage_menu}.rs` | `/effort` & `/effort ` shared `fuzzy_match::Filter` (`no matching levels`); `/usage` live composer search (`Usage N`, `ctrl+r refresh`, query-clear selection restore). |
| **T3-2** | `TC-1`, `T3-1` | `S` | `src/tui/toolgroup.rs`, `src/tools/spec.rs` | Verb `StoryHeader`, 1-row group promotion, basenames + safe OSC 8 `file://` (`linkOpensSafely`), row merging & `· N calls`, newest command steps, single-line failed clip, `clipKeepingDiffStats`, `Still running`, streaming `toolbox` naming, turn recap, question/notice group breaks. |
| **T3-6** | `TC-1`, `T3-1` | | `src/markdown/{processor,inline_render}.rs`, `src/tui/pacer.rs` | Provisional word-by-word partial-line Markdown formatting; 16ms/100ms frame pacer, `TailSlot` (4096), `hold_model_call`, theme-owned `SgrState` + `48;2`/16-color `is_palette_sgr`. |
| **T3-7** | `T3-1`, `T3-3` | | `src/tui/full_transcript.rs`, `src/tui/full_transcript/{position,tool_status}.rs` | Compact `model call` rows (model, `via`, time, tokens, `gen_id`, `recovered on try N`), 2-line failed calls, `HH:MM:SS` / `Mon D` clock, `Turn · HH:MM:SS`, 256-entry prewarmed compaction archive page. |
| **T3-8** | `T3-1` | `S` | `src/trace.rs`, `src/tui/trace.rs` | `/trace` `.jsonl` format (`format_version: 1`, subagents, 32 failed tool calls, cache/TTFT/provider, sign-in, auto_reviews, git, settings, skills, `mask_secret_pieces` on `shadow_grid`). |
| **T3-9** | `T3-1` | | `src/tui/{retry,credits_ask}.rs`, `src/gateway/error_format.rs` (new) | Unlimited TUI transient retry + exact status strings (`⚠ <cause> · retrying in Ts (try N)`), 3x `content_filter` resend, 32B CRC-32 record + `crash_loop_after=3`, `HttpErrorNotice` split, out-of-credits/daily-limit pickers, `↻ Restarted the answer`. |
| **A4-4** | `C5-2`, `M2-2` | `S` | `src/mcp/{config,wire,runtime,command,json_depth}.rs` | `$${VAR}` escape, 128-level wire / 64-level edit depth guards, URL space/control check (`validate_endpoint`), 5m op timeout, 7-reason `Drop` + `left out`, blinking `• ` loading marker, `--global` (retire `--profile`) + `--no-login`, external `configStamp` reload. |

### Wave 3 — Input, Terminal Protocols, Config/Shortcuts, Non-Decision CLIs & Shell Wiring

| Unit | Depends On | Tag | Owned `xfx` Files | Scope Summary |
|---|---|---|---|---|
| **M2-5** | `T3-1` | `S` | `src/tui/{input,editor,freeform,paste,approval_amendment,approval,approval_view,approval_screen}.rs`, `src/mcp/command.rs` | `Ctrl+Backspace` word delete, cross-line `Cmd+Backspace`/`Ctrl+U` in all 3 editors, `Ctrl+T` + `Option<Chord>` decoder, lexer `\`+`\n` elision, `PasteOwner` + 1000ms stall expiry + multi-block `\x1b[201~\x1b[200~` join + secret zeroing. |
| **TC-8** | `TC-3`, `TC-6`, `M2-5` | `S` | `src/tui/clipboard_protocol.rs` (new), `src/tui/{clipboard_image,term}.rs`, `src/tui/check.rs` (`?5522`) | Kitty OSC 5522 clipboard read & paste-event protocol (`?5522h` non-tmux, `DECRQM`, MIME priority, 8 KiB/128 B/4 KiB caps, timerless `InputOwner::Resync`, `secureZero`, `EPERM` auto-disable, SSH/Linux `Ctrl+V` text fallback). |
| **T3-10** | `TC-3`, `TC-8` | `S` | `src/tui/{probe,signals,program_status,terminal_progress,program_resume,mode_rearm}.rs` | `STARTUP_BODY_ROWS = 2` (`0` resume, remove 10 blank rows), OSC 0+ST title, async-signal-safe OSC 110/111 restore, 30s+SIGCONT `mode_rearm`, OSC 9;4 `terminal_progress`, OSC 7577 `program_resume`, OSC 7501 2048B + 63 subagent records. |
| **C5-3** | `TC-1`, `M2-5` | `S` | `src/config.rs`, `src/config/layer_json.rs`, `src/shortcuts/{mod,chord,map,check}.rs` (new) | Permanent `status_line`/`statusLine` & `sound`/`notifications` back-compat + save migration; retire `startup_scrollback` key; `"theme"` setting + trimmed `XFX_THEME`; `XFX_SYNC_UPDATES`; profile-only `"shortcuts"` loader (9 reserved keys, strict command allowlist, 4-field presets, turn-end stat reload). |
| **C5-4** | `T3-8` | `S` | `src/tui/panic.rs` | Atomic redacted `~/.xfx/diagnostics/last-crash.jsonl` (`.tmp`+fsync+rename, `0o700`, refuses symlink/non-regular file). |
| **C5-5** | `M2-2`, `TC-6`, `C5-3` | `S` | `src/interactive.rs`, `src/tui/{router,copy_picker}.rs`, `src/permission/allowlist.rs`, `docs/parity.md` | Remove `/alias` and `/setup` alias (`/setup was removed; use /provider`); `/allowlist` & `/statusline` switch `user\|local` -> `global\|workspace`; register `/theme`, updated `/copy`, `requires_args` (`/rename`, `/image`), `/fast [on\|off]`, `/copy ` staleness-guarded picker. |
| **TC-5** | `TC-1`, `C5-3` | | `src/cli_theme.rs` (new), `src/cli.rs` (`theme`), `src/app.rs`, `src/output.rs`, `docs/parity.md` | `xfx theme [list\|show\|check <name\|path>\|schema] [--json]` with typo suggestions & exit `0`/`1`. |
| **C5-7** | `C5-3` | `S` | `src/config/{cli,schema}.rs` (new), `src/cli.rs` (`config`), `src/app.rs`, `docs/parity.md` | `xfx config [list\|get\|set\|unset\|schema [--project]] [--global\|--workspace] [--show-origin] [--json]`; closed `Writable` allowlist blocking security/account keys. |
| **C5-8** | `C5-7` | | `src/completion.rs` (new), `src/cli.rs` (`completion`), `src/app.rs`, `docs/parity.md` | Static offline `xfx completion bash\|zsh\|fish`. |
| **SH-1a** | `TC-3`, `TC-8`, `M2-2..5`, `C5-3`, `C5-5` | `S` | `src/tui/{shell,mod}.rs` (menus, input, theme, copy slice) | Wire `/theme` + 2s watch + atomic rollback, `/copy ` picker + staleness, unified `Esc`/`Ctrl+C`/`Ctrl+D` draft+image restore across all menus, `Ctrl+T` effort cycle, `Ctrl+R` usage refresh, `Ctrl+V` search-box & `NoImage` text paste, `requires_args`, shortcuts dispatch, two-line exit resume `Resume this session with:\nxfx --resume <id>`. |
| **SH-1b** | `SH-1a`, `T3-2..10` | `S` | `src/tui/{shell,event_loop,transcript,mod}.rs` (transcript, recovery, protocols slice) | Wire `frozen_prefix`, 256-entry `transcript_window`, incremental resume write, `ResizeApprovalInterlock`, footer-shrink on-screen offset check, in-place broken-answer replace, `Interrupted turn · /resume to continue`, `Enter`-resend/1-`Esc` on `need_user`, `/stats` rendering counters, `mode_rearm`/OSC 9;4/OSC 7577, post-compaction Ctrl+O archive prewarm. |

### Wave 4 — Multi-Instance, Subagents, Shared Stdio MCP & Live Sessions

| Unit | Depends On | Tag | Owned `xfx` Files | Scope Summary |
|---|---|---|---|---|
| **A4-3** | `A4-2` | `S` | `src/session/store.rs` (lock PID + `list_live` + subagent paths), `src/session/store/fork.rs`, `src/cli.rs` (`session`/`sessions`), `src/app.rs`, `src/output.rs` | Write holder PID under `flock`; `xfx sessions [ls] --live [--all] [--json]`; `xfx session fork <last\|id>`; `current` (`XFX_SESSION_ID`/`XFX_AGENT`), `<id>/<agent>`, `--tail <1-1000>`; aligned tables. |
| **A4-5** | `A4-4` | `S` | `src/mcp/{share_key,owner,owner_wire,shared_client}.rs` (new), `src/mcp/{runtime,config}.rs` | Shared stdio MCP owner daemon (`"shared": false` opt-out, `0o700`/`0o600` Unix socket + peer UID check, SHA-256 `share_key`, restricted 6-var env, 600s idle auto-stop). |
| **A4-6** | `A4-4`, `A4-3` | `S` | `src/mcp/{bridge,call_client}.rs` (new), `src/tools/terminal.rs`, `src/cli.rs` (`mcp`), `src/app.rs` | `xfx mcp call TOOL [JSON\|-]`, `list`, `search`, `help` over `0o600` session Unix bridge socket (CSPRNG per-command token, 16 slots, 120s wait, 16 MiB cap, exit codes `0..=7`). |
| **A4-8** | `C5-3` | `S` | `src/profiles/mod.rs` (new), `src/cli.rs` (`--profile`), `src/agent/` | Agent profiles (`~/.xfx/agents`, `.fx/agents`, <=64 KiB `profile.json`, <=256 KiB `prompt.md`, reject repo `permission_mode`, repo symlink containment, launch flag wins). |
| **A4-9** | `A4-8`, `SH-1b` | `S` | `src/subagent/*` (new), `src/tools/spec.rs`, `src/tui/{wait_card,wait}.rs` (new), `src/tui/worker.rs` | 7 `subagent` actions (incl. batch `close`), 2-level nesting cap, `max_children=256`, `capChildMode`, fail-closed parent approval re-check, 2-min quiet relay, masked `LiveMetrics`, 6-kind `WaitCardPrompt` + `EnterGuard`, `TurnWait` (300ms/500ms). |
| **A4-10** | `A4-9`, `SH-1b` | | `src/tui/{agents_menu,instances}.rs` (new), `src/cli.rs` (`--instances`), `src/tui/{router,shell}.rs` | `--instances <n>`, `/launch`, `/close`, `/agents`, `Down` on idle composer, `Ctrl+X`, right-slot `xfx 2/2 ↓` / `· ctrl+x`, 9 status badges, turn-duration timer, double-Delete `edit_run` guard, draft image preserved on subagent close. |

### Wave 5 — Decision-Gated Units (`D` — Ask User Before Dispatch)

| Unit | Gate(s) | Tag | Scope Summary |
|---|---|---|---|
| **A4-1** | `D2` | `S`, `D` | `XFX_HOME` (vs `FX_HOME`) profile root override & startup path validation + `$XFX_HOME` display rewrite. |
| **A4-7** | `D-A4-1` | `S`, `D` | Unified `/trust`, startup `.mcp.json`/hook notices, `experimental.hooks` 23-event engine, `hooks-trust.json` (`0o600`), `xfx hook` CLI. |
| **C5-6** | `D1`, `D6` | `D` | CLI grammar overhaul (`--flag=value`, Levenshtein suggestions, `xfx "<prompt>"`, `-r`/`-c`, shared last-flag-wins run flags, `sessions ls`/`models ls`, usage exit code `2`, `xfx setup` -> `xfx provider` resolution). |
| **C5-9** | `D6`, `D9` | `S`, `D` | `xfx doctor <area...\|--all> [--json] [--fix] [--deep]` (8 areas, exit `1` on fail, safe POSIX single-quoted `.mcp.json` fix lines). |
| **C5-10** | `D7` | `D` | `xfx ask --config`, `--timeout`, `--stream-events` vs `--json` single-object reconciliation, TTY `AskHeader` + `• Thinking` + resize scrollback. |
| **C5-11** | `D4`, `D5` | `D` | `toolbox` tool replacement + `tool_placement`, custom `providers` with `command` auth, `cache_warming`, provider-side compaction, `experimental.{monitor,workspace_capture}`. |

---

## Cross-Cluster Ownership Rules

- **`clipboard_protocol.rs` (OSC 5522):** Owned exclusively by **`TC-8`** (not duplicated in Cluster 2).
- **Clipboard text read (`pbpaste`/`xclip -o`) & 5s write deadline:** Owned exclusively by **`TC-6`** (`src/clipboard.rs`).
- **Warning notice glyph (`!` -> `⚠`) & canonical `terminal_safe`:** Owned exclusively by **`T3-1`** (`src/tui/sanitize.rs`, `src/tui/notice.rs`).
- **`src/markdown/` split in Wave 1/2:** `TC-1` owns `{theme,code_highlight}.rs`; `T3-4` owns `block_render.rs`; `T3-5` owns new `document.rs`; `T3-6` owns `{processor,inline_render}.rs`.
- **Hot file serialization (`src/tui/shell.rs`, `src/config.rs`, `src/cli.rs`, `docs/parity.md`):** Never touched in parallel within the same wave — `SH-1a` lands before `SH-1b` before `A4-10`; `C5-3` owns `src/config.rs` schema; `C5-5` owns slash registry + `docs/parity.md` count reconciliation (updating `scripts/check-no-stubs.sh` parity rows atomically).

---

## Decision Gates (`D` Batch — Presented When Blocking Wave 5, Zero Blocker on Waves 0–4)

1. **`D1` (`xfx setup llmux` vs upstream `/setup` & `fx setup` removal):** TUI `/setup` alias removes cleanly in `C5-5` (pointing to `/provider`). For CLI: migrate `xfx setup <gateway|llmux>` to `xfx provider <gateway|llmux>` and remove `xfx setup` (recommended for parity) vs keep `xfx setup` as an explicit `user-decision` divergence for `llmux` ergonomics.
2. **`D2` (`XFX_*` / `~/.xfx` isolation vs `FX_*`):** Keep strict `XFX_*` (`XFX_HOME`, `XFX_THEME`, `XFX_SYNC_UPDATES`, `XFX_SESSION_ID`, `XFX_AGENT`) and `~/.xfx/themes` (recommended, preserves `tests/isolation.rs`), and keep reserved default theme value `"fx"` (recommended for shared settings/parity).
3. **`D-A4-1` (`.mcp.json` `/trust` model — `S`):** Keep `xfx`'s per-entry SHA-256 `enabledMcpjsonServerDigests` binding when `/trust` runs (recommended, prevents silent repo edits from auto-running on next launch, matching upstream's own hook SHA-256 model) vs upstream's `enableAllProjectMcpServers: true`.
4. **`D6` (CLI exit codes):** Adopt upstream exit `2` for usage errors and exit `1` for `xfx doctor` check failures (recommended).
5. **`D7` (`xfx ask --json` vs `--stream-events`):** Breaking change for existing `xfx ask --json` scripts — flip `--json` to upstream single final JSON object and add `--stream-events` for NDJSON (recommended) vs keep `--json` legacy NDJSON.
6. **`D8` (`~/.xfx` loose permissions — `S`):** Keep `xfx`'s stricter check-never-repair `0o077` refusal as `unsafe-to-copy` divergence (recommended) vs upstream's read-only `chmod go-w` auto-tightening.
7. **`D9` (`xfx doctor` areas):** Adopt upstream's explicit 8-area model (`local` areas zero-network; `auth|mcp|git` run only when explicitly named or `--all`, recommended).
8. **`D4` & `D5` (Cloud / Vendor / Wire extensions):** Keep cloud/OAuth/Vercel-only surfaces deferred (`login google`, Token Pass purchase, Vercel Sandbox `/sandbox`, `fx slack`, `Ctrl+G` self-updater, Rex, `experimental.mods`, MCP OAuth) with zero stubs; confirm whether `toolbox` (`D5`), custom `providers` with `command` auth, `cache_warming`, `experimental.monitor`, and `experimental.workspace_capture` enter Wave 5 after UI parity closes.
