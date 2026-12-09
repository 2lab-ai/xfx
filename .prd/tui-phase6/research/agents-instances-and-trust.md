---
title: Phase 6 research -- agents, instances, trust, hooks, and live sessions (fx v0.0.16 -> fx v0.0.19)
type: research
tags: [xfx, tui, fx-parity, phase6, agents, instances, trust, mcp, hooks, sessions]
---

# Cluster 4 Research: Subagents, Multi-Instance, Folder Trust, Hooks, `/mcp` & Live Sessions

Date: 2026-12-09
Upstream range: `fx v0.0.16` (`481104fd`) -> `fx v0.0.19` (`8f46e26e1`)
Current `xfx` baseline: `2e84fe75`

---

## 1. `[LIVE]` Screen & CLI Observations (`fx v0.0.19`)

### 1.1 `/agents`, `/launch`, `/close`, `Ctrl+X` & `Down` on Empty Composer (`[LIVE]`, `[CHANGED-VS-0.0.16]`)
- **Single instance `/agents`:**
  ```text
    Agents 1

    main  new session  idle  model-a
  ────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
  ↑↓ preview     enter switch     esc back
  ```
- **After `/launch` (2 instances):**
  - Status bar right slot displays `fx 2/2 ↓` when the composer is empty, dynamically changing to `fx 2/2 · ctrl+x` as soon as the composer holds draft text (`┃ keep draft text`)!
  - Opening via `Ctrl+X` or `Down` on empty composer renders:
    ```text
      Agents 2

      fx 1  new session  idle  model-a
      fx 2  new session  idle  model-a
    ────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
    ↑↓ preview     enter switch     delete close     esc back
    ```
  - Pressing `Esc` after `Ctrl+X` preserves the composer draft (`┃ keep draft text`).
  - `/close` closes instance 2 and removes the right-side instance indicator (`auto · model-a`).

### 1.2 Untrusted `.mcp.json` Folder Notice, `/trust`, `/mcp`, `/hook` & `/sandbox` (`[LIVE]`, `[CHANGED-VS-0.0.16]`)
- Launching in a workspace containing an unapproved `.mcp.json` shows BOTH a startup notice AND a status-bar right-side indicator:
  ```text
  * This repo contains .mcp.json – it's ignored until you trust this folder. Run /trust.

  ┃

  auto · model-a                                                                    demo-local waiting for approval · /mcp
  ```
- Running `/trust` (with `experimental.hooks` off) approves `.mcp.json` in one step and prints:
  ```text
  * mcp: Trusted this folder. fx starts the servers in its .mcp.json now, and servers added later when fx next starts.
  ```
  and clears the status bar right slot.
- `/mcp` then shows `MCP servers` with `demo-local   retrying   project`.
- `/hook` prints workspace hook paths (`<home>/.fx/hooks.json`, `<work>/.fx/hooks.json`), notes `(experimental.hooks is off: no hook runs)`, and reports schema errors cleanly (`hooks must be an object`).
- Bare `/sandbox` prints `✗ usage: /sandbox setup`.

### 1.3 Live Sessions CLI (`[LIVE]`, `[CHANGED-VS-0.0.16]`)
- `fx sessions --live` prints `No live sessions in this workspace.` when none are open; `fx sessions --live --json` emits `{"kind":"live_sessions","count":0,"sessions":[]}`.
- Observed on-disk v2 session files (`p2-theme-copy`): `~/.fx/sessions/v2/<id>/lock` stores the holding process PID as plain text (`61149`), and `~/.fx/sessions/v2/index.jsonl` stores checksummed `{"op":"put",...,"log":5490,"log_mtime":...,"crc":"..."}` entries for 19x faster `/resume` listing!

### 1.4 `[SOURCE-ONLY / 미조작]` Boundaries
- **Subagent execution, 2-level nesting, parent approval delegation, Wait Cards (`wait_card_ui.zig`), and 2-min quiet-command relay** — require scripted multi-turn subagent tool calls (`[SOURCE-ONLY / 미조작]`).
- **Two-step `/trust` -> `/trust yes` with `experimental.hooks = true` and live hook execution** — `[SOURCE-ONLY / 미조작]` (observed only `experimental.hooks = false` live).
- **Shared stdio MCP owner daemon (`--fx-internal-mcp-owner`), 10-min idle shutdown, `fx mcp call` 16-slot queueing, and all 7 dropped-tool reasons (`left out  N tool(s): <reason>`)** — `[SOURCE-ONLY / 미조작]` (require dedicated multi-process stdio MCP fixtures).

---

## 2. Exact Upstream Source Rules (`@8f46e26e1`)

### 2.1 Subagents, Agent List, Wait Cards, Multi-Instance, Profiles & `FX_HOME`
- **Subagent tool (`src/tools/agent/subagent.zig:33-42,130,164-220,847-882@8f46e26e1`):** 7 actions (`run` removed): `message`, `wait`, `status`, `stop`, `close` (supports batch `agents: [...]`), `approve`, `deny`.
  - Nesting capped at 2 levels (`main -> subagent -> grandchild`, `authority.zig:421-422,771,1270`); `max_children = 256` (`child_state.zig:25`); child permission mode capped by `capChildMode(parent, requested)` (`ask < auto < yolo`, `authority.zig:22-34,510`).
  - Child approval delegates to parent (`tool_host.zig:3971`), and parent `approve` re-runs parent permission check failing closed to `.deny` (`:3302-3355,14775-14835`).
  - 2-minute quiet-command relay (`120_000 ms`, `tool_host.zig:312-358`); secret-masked `LiveMetrics` (`live_metrics.zig:6-100`).
- **Agents menu (`agents_menu_presentation.zig:29-188,269-322`, `app_agents_runtime.zig:225-366,2230-2243,3653-3709,4958-4963@8f46e26e1`):**
  - Triggers: `/agents`, `Ctrl+X`, or `Down` when `composerIdle` (empty input, 0 paste blocks, 0 pending images, no history recall).
  - Columns: `name` (with tree branch glyphs `├ `, `└ `), `title`/`purpose`, `state` (9 labels sorted by urgency: `needs approval`, `has a question`, `needs you`, `waiting`, `working`, `finished`, `idle`, `failed`, `stopped`; working appends **turn** duration `working 4m12s`), `model`, optional `profile`.
  - Double-Delete arming with `edit_run` guard so holding Backspace to clear search cannot accidentally arm close (`app_agents_runtime.zig:225-259`).
  - Closing a subagent frees only `agent.pending_images`, preserving draft images in the on-screen composer (`:4958-4963`).
- **Wait cards & activity waits (`wait_card.zig:12-168`, `wait_card_ui.zig:20-84`, `wait.zig:11-103@8f46e26e1`):**
  - User-only subagent waits (`sign_in`, `quota`, `daily_limit`, `rejected`, `too_long`, `content_filter`) show numbered card (`  ⚠ <name>: <reason>`, live `sign_in` countdown, `EnterGuard` dropping 1 stray `\r`/`\n` after choice).
  - `TurnWait` (`wait_grace_ms = 300`, `row_edge_ms = 500`) handles 8 wait states (`Starting`, `Loading models`, `Loading skills`, etc.).
- **Multi-instance & Agent Profiles (`profiles.zig:1-81,215-389`, `app_instances_runtime.zig:556-573`, `cli_surface.zig:195-203,2308-2316@8f46e26e1`):**
  - `--instances <n>` (`>= 1`, interactive only), `/launch [profile]`, `/close` (refuses on subagent screen; closing last exits).
  - `--profile <name>` (`[a-z0-9_-]{1,64}`); `<name>/profile.json` (<=64 KiB) + `prompt.md` (<=256 KiB); precedence `home -> mods -> project -> builtin(main, agent)` (`main` unshadowable); **ignores `permission_mode` from `.fx/agents/`** with diagnostic; symlink containment inside repo root; launch flag permission mode wins.
- **`FX_HOME` (`profile_paths.zig:39-102`, `main.zig:4974-5005@8f46e26e1`):**
  - Must be absolute, != `/`, != `$HOME`, not an existing file or path through a file (exit 1); rewrites `~/.fx` -> `$FX_HOME` in all user-facing messages.

### 2.2 Unified `/trust`, Hooks System & `/mcp` v0.0.19 Updates
- **Unified `/trust` & Hooks (`app_folder_trust_runtime.zig:105-267`, `hooks_host/trust.zig:15-69,210-260`, `hooks/event.zig:33-120`, `hooks/limits.zig:5-25@8f46e26e1`):**
  - Hooks gated by `experimental.hooks`. When off, `/trust` runs one-step `.mcp.json` trust; when on, `/trust` lists every pending hook + `.mcp.json` note and requires `/trust yes`, re-hashing every file under 3s lock on `~/.fx/hooks-trust.json` (`0o600`, refuses `0o022`) to prevent TOCTOU.
  - Refuses special folders (`/`, strict parent of `$HOME`, equal to or inside profile dir) and refuses `AI_AGENT=fx` for `trust`/`untrust`/`enable`/`disable`.
  - 23 user events; limits: 60s default / 600s max timeout, 10,000 text chars, 1 MiB stdout, 64 KiB stderr, 256 hooks/file, 3 stop continuations/turn.
- **`/mcp` & MCP Runtime (`mcp_host_menu_presentation.zig:77-101,527-528,1264-1310`, `dropped_tools.zig:1-86`, `owner.zig:40-119`, `mcp_call_client.zig:1-92`, `project_config.zig:999-1006`, `server_json_depth.zig:21-82`, `mcp_contract.zig:8@8f46e26e1`):**
  - Blinking `• ` loading marker (`row_text.zig:316-335`) in `/mcp` list & detail views.
  - Closed 7-variant `Drop` enum (`unnamed`, `escaped_name`, `repeated_field`, `repeated_name`, `bad_header`, `over_limit`, `unusable`) shown as `  left out  <N> tool[s]: <reason>` in `/mcp` and `fx mcp show`.
  - Shared stdio MCP owner (`"shared": true` default, `"shared": false` opt-out) over `<fx_home>/run/mcp-owner-<10hex>.sock` keyed by `(wire_version, app_version, git_commit)` + SHA-256 `share_key`; inherited env restricted to `HOME LOGNAME PATH SHELL TERM USER`; 10-min (`600_000 ms`) idle auto-stop + restart on next call.
  - `$${VAR}` expands to literal `${VAR}`; `configStamp` reloads external MCP config changes at next idle prompt; default MCP operation timeout raised `60s -> 5m` (`300_000 ms`); iterative 128-level MCP server JSON depth guard + 64-level pre-parse edit/arg guard; `fx mcp add` defaults auto-login with `--no-login` opt-out; `fx mcp call` runs over per-session Unix bridge socket with 16 concurrent slots, 2m wait, 16 MiB cap, and exit codes `0..=7`.

### 2.3 Live Sessions, CLI Fork, Subagent Inspection & Fast Resume Picker
- **`fx sessions [ls] --live [--all] [--json]` (`cli_surface.zig:5312-5356`, `session_list_text.zig:223-393`, `output_contracts.zig:3899-3995@8f46e26e1`):** Non-blocking `tryLock` + holder PID from `lock` file + lock-free peek for `state` (`working`/`idle`/`unknown`), `saved_model`, recursive `agents` tree; refuses `--limit`/`--cursor` (exit 2); aligned tables for both saved and live lists.
- **`fx session fork <last|id> [--json]`, `current`, `<id>/<agent>[/<agent>]`, `--tail <1-1000>` (`cli_surface.zig:5431-5855`, `session_adapter.zig:1374-1430@8f46e26e1`):** Lock-free fork leaving original running; `FX_SESSION_ID` & `FX_AGENT` exported into shell commands; `--tail` preserves original turn numbers.
- **Fast `/resume` index (`session_manager/catalog.zig:1-100,688-793@8f46e26e1`):** Checksummed append-only `index.jsonl` with per-session `LogStamp` (19x speedup: 7.75s -> 0.40s on 16,105 sessions), cancellable when picker closes.

---

## 3. Current `xfx` State (`@2e84fe75`)

- Single-agent runtime only: zero subagent tool, no `agents_menu`, no `wait_card`, no `--instances`, no `--profile`, no `/launch`/`/close`/`/agents`.
- `src/config.rs:49,773-840` hardcodes `$HOME/.xfx` (no `XFX_HOME`/`FX_HOME`); `src/profile_home.rs:30-37` enforces strict check-never-repair `0o700` (diverges intentionally from upstream `go-w` auto-chmod).
- Zero hooks implementation (`/hook`, `/trust`, `src/hooks/` absent); `.mcp.json` approvals in `src/mcp/config.rs:18-25,82-86` intentionally use per-entry SHA-256 digests (`enabledMcpjsonServerDigests`) rather than `enableAllProjectMcpServers`, and have no startup `.mcp.json` trust banner.
- `src/mcp/`: `DEFAULT_OPERATION_TIMEOUT_MS = 60_000` (not 5m); no `$${VAR}` escape; no `"shared"` owner daemon or 10-min idle stop; no 128-level MCP wire depth guard; no `configStamp` external reload; no `mcp call` bridge; `src/mcp/command.rs:211` still uses `--profile`; `src/tui/mcp_menu.rs` lacks blinking `• ` loading marker and `left out` dropped-tool rows.
- `src/session/store.rs`: `flock` writes no PID; `SessionId` rejects `/`; `list()` scans every `session.json` (no `index.jsonl` cache); `fork` is TUI-only (not exposed on CLI); `src/cli.rs:436-458` lacks `ls`, `--live`, `fork`, `current`, `<id>/<agent>`, and `--tail`.

---

## 4. Proposed Disjoint Units

| Unit ID | Title | Owned `xfx` Files | Tags | Acceptance Criteria |
|---|---|---|---|---|
| **A4-1** | `XFX_HOME` Profile Root & Path Display | `src/profile_home.rs`, `src/config.rs` (root resolver), `src/main.rs`, `src/output.rs` | `S`, `D` | Validates `XFX_HOME` at startup (absolute, != `/`, != `$HOME`, not file/through-file, exit 1); moves all profile state; rewrites `~/.xfx` -> `$XFX_HOME` in user messages. *(Resolves `D2` strict `XFX_HOME` isolation.)* |
| **A4-2** | Session Catalog `index.jsonl` & Fast `/resume` Picker | `src/session/index.rs` (new), `src/session/store.rs` (`list`), `src/tui/session_picker.rs` | | Checksummed append-only `index.jsonl` with per-session stat/log stamp; re-reads only on mismatch; cancels scan on picker close; sub-500ms on 5k+ synthetic sessions. |
| **A4-3** | Live Sessions (`--live`), CLI `session fork`, `--tail`, `current` & Aligned Tables | `src/cli.rs` (`session`/`sessions`), `src/app.rs`, `src/output.rs`, `src/session/store.rs` (lock PID + `list_live` + subagent paths), `src/session/store/fork.rs` | `S` | Writes holder PID under `flock` (`0o600`); `xfx sessions [ls] --live [--all] [--json]`; `xfx session fork <last\|id>`; `current` (`XFX_SESSION_ID`/`XFX_AGENT`), `<id>/<agent>`, `--tail <1-1000>`; aligned tables. |
| **A4-4** | MCP v0.0.19 Hardening, Dropped Tools & `/mcp` Loading Marker | `src/mcp/{config,wire,runtime,command}.rs`, `src/mcp/json_depth.rs` (new), `src/tui/mcp_menu.rs` | `S` | `$${VAR}` escape; 128-level MCP wire depth + 64-level edit guard; URL space/control check; 5m op timeout; 7-reason `Drop` counters + `left out` row; blinking `• ` loading marker; `--global` (retire `--profile`) + `--no-login`; external `configStamp` reload at next idle prompt. |
| **A4-5** | Shared Stdio MCP Owner & 10-Min Idle Stop | `src/mcp/{share_key,owner,owner_wire,shared_client}.rs` (new), `src/mcp/{runtime,config}.rs` | `S` | `"shared": false` opt-out; build-versioned Unix socket owner (`0o700` dir, `0o600` socket, peer UID check); SHA-256 `share_key`; env allowlist (`HOME LOGNAME PATH SHELL TERM USER` + config `env`); 600s idle auto-stop & restart on next call. |
| **A4-6** | `xfx mcp call` & Session Tool Bridge | `src/mcp/{bridge,call_client}.rs` (new), `src/cli.rs` (`mcp`), `src/app.rs`, `src/tools/terminal.rs` | `S` | Per-session `0o600` Unix bridge socket with CSPRNG per-command token; `call TOOL [JSON\|-]`, `list`, `search`, `help`; enforces live agent permissions; 16 concurrent slots, 120s wait, 16 MiB cap, exit codes `0..=7`. |
| **A4-7** | Unified `/trust`, Startup `.mcp.json` Notice, Hooks Engine & `xfx hook` CLI | `src/hooks/*` (new), `src/cli.rs` (`hook`), `src/tui/{router,shell}.rs` | `S`, `D` | Startup unapproved `.mcp.json`/hook notices + status-bar right slot; `experimental.hooks` 23-event engine + `hooks-trust.json` (`0o600`, refuses `0o022`, SHA-256 TOCTOU check); two-step `/trust` -> `/trust yes`; special-folder & `AI_AGENT` refusals. *(Blocked on `D-A4-1`: `.mcp.json` per-entry digest vs `enableAll`.)* |
| **A4-8** | Agent Profiles (`--profile`, `~/.xfx/agents`, `.fx/agents`) | `src/profiles/mod.rs` (new), `src/cli.rs` (`--profile`), `src/agent/` | `S` | Loads `profile.json` (<=64 KiB) + `prompt.md` (<=256 KiB); rejects `permission_mode` in project profiles; repo symlink containment; launch flag permission wins. |
| **A4-9** | Subagent Runtime, `subagent` Tool, Parent Approval Delegation & Wait Cards | `src/subagent/*` (new), `src/tools/spec.rs`, `src/tui/{wait_card,wait}.rs` (new), `src/tui/worker.rs` | `S` | 7 `subagent` actions (incl. batch `close`); 2-level nesting cap, `max_children=256`, `capChildMode`, fail-closed parent approval re-check, 2-min quiet relay, masked `LiveMetrics`, 6-kind `WaitCardPrompt` + `EnterGuard`, `TurnWait` (300ms/500ms). |
| **A4-10** | Multi-Instance Host (`--instances`, `/launch`, `/close`) & `/agents` Menu | `src/tui/{agents_menu,instances}.rs` (new), `src/cli.rs` (`--instances`), `src/tui/{router,shell}.rs` | | `--instances <n>`, `/launch`, `/close`, `/agents`, `Down` on idle composer, `Ctrl+X`, right-slot `xfx 2/2 ↓` / `· ctrl+x`, 9 status badges, turn-duration timer, double-Delete `edit_run` guard, draft image preserved on subagent close. |

---

## 5. Harness Needs & Open Decisions

- **Harness needs:**
  1. Fault/env test knobs (`XFX_TEST_MCP_IDLE_MS`, `XFX_TEST_MCP_CALL_ROOM_WAIT_MS`) + fake stdio MCP fixtures emitting PID, 128/129-level JSON, all 7 `Drop` reasons, slow load, and >16 MiB payloads.
  2. Synthetic 5,000+ session generator + live locked-session fixtures for `index.jsonl` and `sessions --live`.
  3. Multi-instance / subagent fakegw turn fixtures + `capture.sh` support for `relaunch --instances 2`.
- **Decision gates (`D`):**
  - **D-A4-1 (`.mcp.json` trust model — `S`):** Upstream `/trust` sets `enableAllProjectMcpServers: true` (auto-trusting future `.mcp.json` edits on next start), whereas `xfx` (`src/mcp/config.rs:18-25`) intentionally binds trust to per-entry SHA-256 digests (`enabledMcpjsonServerDigests`). **Recommended:** Keep SHA-256 digest binding for `/trust` (approving every currently listed server by digest, matching upstream's own hook SHA-256 TOCTOU model) and record the stricter security posture, OR adopt `enableAll` if exact upstream re-start behavior is desired.
  - **D-A4-2 (MCP OAuth & `add` auto-login):** Keep OAuth flows gated behind `AUTH_UNAVAILABLE` until sign-in is lifted (`D`), while shipping `--no-login` flag parsing for CLI compatibility.
