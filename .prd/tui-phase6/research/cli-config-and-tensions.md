---
title: Phase 6 research -- CLI, config, security hardening, and tensions (fx v0.0.16 -> fx v0.0.19)
type: research
tags: [xfx, tui, fx-parity, phase6, cli, config, security, tensions]
---

# Cluster 5 Research: CLI, Config, Breaking Removals, Security & Tensions

Date: 2026-12-09
Upstream range: `fx v0.0.16` (`481104fd`) -> `fx v0.0.19` (`8f46e26e1`)
Current `xfx` baseline: `2e84fe75`

---

## 1. `[LIVE]` CLI & Config Observations (`fx v0.0.19`)

### 1.1 `fx config`, Closest-Match Suggestions & Breaking Removal Errors (`[LIVE]`)
- `fx config set shortcuts.ctrl+f /fast` -> `shortcuts.ctrl+f set to /fast in ~/.fx/settings.json.` (exit `0`)
- `fx config list --show-origin` -> `file:~/.fx/settings.json	shortcuts.ctrl+f=/fast` / `env:FX_AUTO_UPGRADE	auto_upgrade=false` (exit `0`)
- `fx config set statusLine.context false` (after `status_line.context` was already `false`) -> **`status_line.context is already false.`** (exit `0`) — live confirmation that v0.0.19 keeps `statusLine`/`notifications` back-compat!
- `fx config set status_lin.context false` -> exit **`2`**, `fx config: unknown setting status_lin (did you mean status_line?)`
- `fx modls` -> exit **`2`**, `fx: unknown command modls (did you mean models?)`
- `fx --modl` -> exit **`2`**, `fx: unknown flag --modl (did you mean --model?)`
- `fx setup` -> exit **`2`**, `fx: fx setup was removed; use fx login vercel --api-key`
- `fx resume` -> exit **`2`**, `fx: fx resume was removed; use fx --resume [last|<id>] or fx session resume [last|<id>]`
- `fx --resume-last` -> exit **`2`**, `fx: --resume-last was removed; use fx --resume last`
- `fx ask --resume-id abc hi` -> exit **`2`**, `fx ask: --resume-id was removed; use --resume <id>`
- `fx ask --verbose hi` -> exit **`2`**, `fx ask: unknown flag --verbose`
- `fx mcp list --profile` -> exit **`2`**, `fx mcp list: unknown flag --profile`
- Interactive TUI breaking removals (`probe-breaking-shortcuts`):
  - `/setup` -> `✗ command: /setup was removed; use /provider`
  - `/alias` -> `✗ command: Unknown command. Try /help.`
  - `/allowlist user` / `/allowlist local` -> `✗ usage: /allowlist [view [effective|workspace|global]|[workspace|global] add|remove|reset ...]`

### 1.2 `fx doctor` Area Model & `fx completion` (`[LIVE]`)
- Bare `fx doctor` exits **`2`** and prints all 8 areas with reach labels:
  ```text
  fx doctor: name what to check, or use --all

    install    this fx and any other fx on PATH                 local
    config     settings, .fx.json, env values, hooks            local
    auth       your credential, and the provider's model list   network
    mcp        MCP config, and each approved server's tools     starts servers
    sessions   your 64 newest saved sessions                    local
    git        git, and gh for fx pr and fx issue               network
    skills     skill files that do not load                     local
    themes     theme files that do not load                     local
  ```
- `fx doctor themes` runs only the `themes` area locally (`✓ themes  every theme file loads`, `1 ok · 0 warnings · 0 failures`, exit `0`).
- `fx completion zsh` outputs a self-contained static completion script covering every command, subcommand, flag, and `fx config` key without invoking `fx` at Tab time.

---

## 2. Critical CHANGELOG-vs-HEAD Corrections Verified in Source (`@8f46e26e1`)

1. **`statusLine` & `notifications` are STILL READ FOREVER in `v0.0.19`:** Although the `v0.0.18` changelog stated they were no longer read, `v0.0.19` PR #4932 (`bbe7f81c0` + `cbb1f9aa7`) restored permanent backward compatibility: `settings_keys.zig:102-105,225,247@8f46e26e1` maps `statusLine -> status_line` and `notifications -> sound` (current name wins any overlapping child; invalid legacy child values are ignored rather than failing load, `config_runtime.zig:2650-2715`; next save migrates them cleanly, `settings_store.zig:1548-1589`; `fx doctor` emits a migration warning). **Zero backward-compatibility tension for existing `xfx` profiles!**
2. **Project-file JSON depth refusal was reverted for reads (`3b0c56582`):** `.mcp.json`, `~/.fx/mcp.json`, `settings.json`, and `.fx.json` reads accept arbitrary depth (`project_config.zig:450,701,794`, `config_runtime.zig:545,805@8f46e26e1`). The 64-level cap applies to **in-place MCP config edits** (`config_file.zig:43-45`) and provider JSON (`json_depth.zig:11`), while MCP server/client wire & `fx mcp call` enforce `128` (`server_json_depth.zig:21-82`).

---

## 3. Exact Upstream Rules (`@8f46e26e1`)

### 3.1 CLI Grammar, Shared Flags, `config`, `completion`, `ask`, `doctor` & Exit Codes
- **Shared flag parser (`src/core/cli/cli_flags.zig:1-96,246-297@8f46e26e1`):** `--flag=value` everywhere; Levenshtein closest-match (`max_edits = 2`, names <= 64 B); launch-wide flags (`--context-limit`, `--add-dir`, `--no-additional-dirs`, `--tool-placement`) placed after a subcommand print `; it goes before the command: fx <flag> <cmd>` (`flag_placement.zig:10-25`).
- **Exit codes:** Usage / parse / removed-command errors exit **`2`** (`output_contracts.zig:494`, `cli_surface.zig:312-313,8434`); `fx doctor` exits **`1`** on any `.fail` check (`cli_surface.zig:6920-6933`).
- **Shared agent-run flags (`agent_run_flags.zig:14-109@8f46e26e1`):** `--permission-mode <mode>`, `--ask`, `--auto`, `--full-access`, `--yolo`, `--provider`, `--model`, `--effort`, `--fast/--no-fast`, `--ultrafast/--no-ultrafast`, `--provider-order`, `--provider-strict/--no-provider-strict` with **last-flag-wins** semantics across interactive launch, `ask`, `pr`, `issue`, and `acp`.
- **Interactive launch (`cli_surface.zig:156-160,759,908-922,7392-7418@8f46e26e1`):** `fx "<prompt>"` (single quoted positional prompt), `-r`/`--resume [last|<id>|<folder>]`, `-c`/`--continue`, `--profile`, `--instances`, `--tool-placement`.
- **Exit resume line (`render.zig:948-956`, `app_session_runtime.zig:5931@8f46e26e1`):** Two lines: `Resume this session with:\nfx --resume <id>` (fork: `Resume the original session with:\nfx --resume <source_id>\n\n`).
- **`fx config` (`cli_config.zig:35-290`, `settings_schema.zig:1-60@8f46e26e1`):** Closed `Writable` allowlist deliberately **excludes** security/account keys (`permission`, `permission_mode`, `review_model`, `provider`, `providers`, `model`, `models`, `credential_source`, `additional_directories`, `skill_symlink_authorities`) because an agent can run `fx config` via `shell`. Refuses writes with `--workspace`. `schema [--project]` emits draft 2020-12 JSON Schema.
- **`fx ask` (`cli_ask.zig:528-534,1438-1445,4440-4540,5500-5575`, `ask_presentation.zig:28,138-350@8f46e26e1`):** `--config <key=value>` (repeatable top layer), `--timeout <seconds>`, `--stream-events` (NDJSON `turn_start`, `tool_start`, `tool_end`, `result`), `--json` (single final JSON object with `output`, `final_output`, `partial`, `exit_code`, `usage`, `subagents`), short TTY header (`AskHeader`), `• Thinking`, scrollback-preserving resize.
- **Crash report (`crash_panic.zig:451-455,860-967@8f46e26e1`):** `~/.fx/diagnostics/last-crash.jsonl` written atomically (`.tmp` + fsync + rename over regular file, refusing symlink/non-regular file as `CrashReportFileUnsafe`, `0o700` dir, secrets masked).
- **Gateway URL warning (`gateway_base_url.zig:13-90@8f46e26e1`):** Accepts only loopback `http://` with explicit port, no userinfo/space/control; refused values emit a one-line redacted ignore warning.
- **Runtime extensions (`[SOURCE-ONLY / 미조작]`):** `toolbox` tool (`toolbox.zig:28-56`) replacing `capability_search`/`mcp_select_tool`/`skill`; custom `providers` with `command` auth (`command_auth.zig:1-120`); `cache_warming` (5m TTL / 4.5m ping / 30m cap for Claude); provider-side compaction keeping newest 4 turns; `experimental.{hooks,monitor,sandbox_execution,workspace_capture}` + dark `experimental.{mods,google}`.

### 3.2 Security Hardening (`v0.0.17 -> v0.0.19`)
1. **Deny rule blocks calls + `web_fetch` wildcard deny/ask (`permissions.zig:1258-1293,1747-1780`, `tool_admission.zig:1823@8f46e26e1`):** Global tool-name deny hides the tool AND refuses calls at admission (regardless of permission category or `toolbox`); `web_fetch` keeps exact domain for `allow`, but matches wildcards (`"*"`, `"web_fetch"`, `domain:*`) for `deny`/`ask`.
2. **JSON nesting depth guards (`json_depth.zig:11-57`, `server_json_depth.zig:21-82@8f46e26e1`):** `64` pre-parse for provider JSON / MCP config edits / bridge replies; `128` iterative for MCP wire / `fx mcp call`; `256` for ACP/hooks/stringify.
3. **URL validation (`url_authority.zig:12-64`, `url_reader.zig:1-130@8f46e26e1`):** Rejects ASCII space/control (`<= 0x20 || == 0x7f`), bad bracketed IPv6, and non-digit ports across MCP, OAuth, gateway base URL, and proxy settings.
4. **Profile permissions & v1 session write refusal (`settings_store.zig:443-500`, `v1_conversion.zig:118-125@8f46e26e1`):** Refuses group/other-writable v1 session folders; upstream strips `0o022` on startup read of `~/.fx` (see Tension `D8`).
5. **Secret wiping (`auth/secret.zig:14-75@8f46e26e1`):** `secureZero` before free for tokens, OAuth codes, auth headers, and provider error bodies.
6. **`fx doctor` safe `.mcp.json` fix quoting (`doctor_probes.zig:796-803,929-954`, `command_lex.zig:618-631@8f46e26e1`):** POSIX single-quotes server & env names in fix lines; emits rename instruction for dash-leading names; skips unprintable names.
7. **Socket `CLOEXEC` (`http_fetch.zig:1490,1512@8f46e26e1`):** Prevents child shell commands inheriting `web_fetch` connections.

---

## 4. Current `xfx` State (`@2e84fe75`) & Explicit Tensions (`D1`–`D12`)

### 4.1 Current `xfx` Gaps (`@2e84fe75`)
- `src/cli.rs:30-38,180-459` & `src/app.rs:36,289-307`: 7 commands (`ask`, `doctor`, `help`, `session`, `sessions`, `setup`, `status`); `REJECTED_EXIT_CODE = 1` (not `2`); `doctor` always exits `0` and has no areas/`--fix`/`--deep`; `ask --json` emits JSONL stream events (clashing with upstream single-object `--json` vs NDJSON `--stream-events`); `ask` lacks `--config`, `--stream-events`, `--timeout`, `--permission-mode`, `--provider`, `--model`, `--effort`, `--fast/--ultrafast`, `--no-color`, and uses mutually-exclusive flags instead of last-flag-wins.
- `src/config.rs:64,74,265`: still uses `statusLine`, `notifications`, and active `startup_scrollback`.
- `src/permission/allowlist.rs:32-33`: still uses `user`/`local` (rejects `global`/`workspace`).
- `src/permission/rules.rs:262-267,604-622`: `decide_web_fetch` ignores `"*"` / `"web_fetch"` wildcard deny/ask; `denies_every_target_of_tool` is not enforced at tool admission.
- `src/mcp/config.rs:380-413`: `validate_endpoint` returns `Ok(())` on `https://` without checking spaces, control chars, or bracketed IPv6!
- `src/tui/shell.rs:203-220`: single-line `Continue session with: xfx --resume <id>`.
- `src/llmux/setup.rs` & `src/provider/setup.rs`: `xfx setup <gateway|llmux>` is `xfx`'s active local llmux configuration command!

### 4.2 Explicit Tensions & Decision Gates (`D1`–`D10`)

| Gate | Tension | Recommended Resolution |
|---|---|---|
| **D1 (`fx setup` / `/setup` vs `xfx setup llmux`)** | Upstream removed `fx setup` & `/setup` (exit 2 / notice pointing to `/provider`), while `xfx setup llmux` is `xfx`'s local daemon setup flow. | Remove `/setup` TUI alias (exact upstream notice -> `/provider`) immediately; **ask user** whether to migrate CLI `xfx setup <gateway\|llmux>` to `xfx provider <gateway\|llmux>` (removing `xfx setup`) or keep `xfx setup` as an explicit `user-decision` divergence. |
| **D2 (`XFX_*` vs `FX_*` isolation)** | `v0.0.19` adds `FX_HOME`, `FX_THEME`, `FX_SYNC_UPDATES`, `FX_SESSION_ID`, `FX_AGENT`. | Keep strict `XFX_*` / `~/.xfx` isolation (`UPSTREAM.md:18-26`, `tests/isolation.rs`) so `xfx` never reads or mutates `~/.fx`; mirror semantics under `XFX_HOME`, `XFX_THEME`, `XFX_SYNC_UPDATES`, `XFX_SESSION_ID`, `XFX_AGENT`. |
| **D3 (`statusLine`/`notifications` back-compat)** | v0.0.18 changelog vs v0.0.19 HEAD. | Match `v0.0.19` HEAD: read both forever (current wins, bad legacy child ignored), migrate to `status_line`/`sound` on next save. Zero breakage! |
| **D4 (Cloud / Vercel / OAuth / Host-only surfaces)** | `login google`, Token Pass purchase, Vercel Sandbox (`/sandbox`, `experimental.sandbox_execution`), `fx slack`, `Ctrl+G` self-updater, Rex, `experimental.mods`, `fx pr`/`issue`/`acp`. | Keep cloud/Vercel-OAuth/self-updater/Rex/Slack **deferred** (`user-decision` in `docs/parity.md` & `parity-ledger.toml`, zero stubs); scope local-viable extensions (`custom providers`, `monitor`, `workspace_capture`, `acp`) separately after core UI parity. |
| **D5 (`toolbox` vs current `src/tools/`)** | Upstream replaces `capability_search`, `mcp_select_tool`, `skill` with `toolbox` + `tool_placement`. | Gate `toolbox` wire migration on explicit decision (impacts `ADVERTISED_TOOLS`, `docs/parity.md`, and every MCP/skill wire capture). |
| **D6 (Exit codes: usage `2`, `doctor` `1`)** | `xfx` currently uses `1` for usage and `0` for `doctor`. | Adopt upstream exit `2` (usage) and exit `1` (`doctor` failure); update `src/app.rs`, `UPSTREAM.md`, and tests. |
| **D7 (`xfx ask --json` vs `--stream-events`)** | Today `xfx ask --json` emits JSONL stream events, whereas upstream `--json` emits one final JSON object and `--stream-events` emits JSONL! | **Breaking CLI change for existing `xfx ask --json` callers -> ask user** before flipping `--json` to single final object + adding `--stream-events`. |
| **D8 (`~/.xfx` loose permissions: auto-tighten vs refuse)** | Upstream auto-`chmod`s `go-w` on startup read; `xfx` (`profile_home.rs:30-37`) strictly checks and never repairs (`0o077` refused). | **Ask user** whether to keep `xfx`'s stricter check-never-repair as `unsafe-to-copy` divergence (recommended for safety) or adopt upstream's `go-w` tightening. |
| **D9 (`xfx doctor` local-only vs area probes)** | `docs/parity.md:43` promised zero network I/O on `doctor`; upstream separates `local` vs `network` vs `starts servers` areas and refuses bare `doctor` (exit 2). | Adopt upstream's explicit area model (`install|config|sessions|skills|themes` remain 100% local; `auth|mcp|git` run only when named or `--all`). |
| **D10 (Scope/settings removals)** | `/allowlist global\|workspace`, `/alias` removal, `startup_scrollback` retirement. | Adopt directly (low-risk, exact `v0.0.19` UI parity). |

---

## 5. Proposed Disjoint Units

| Unit ID | Title | Owned `xfx` Files | Tags | Acceptance Criteria |
|---|---|---|---|---|
| **C5-1** | Permission Deny-Blocks-Calls & `web_fetch` Wildcard Deny/Ask | `src/permission/rules.rs`, `src/tools/mod.rs` | `S` | Global tool-name deny blocks calls at admission regardless of category; `decide_web_fetch` matches `"*"`/`"web_fetch"`/`domain:*` for `deny`/`ask` while keeping exact domain for `allow`. |
| **C5-2** | URL Authority Hardening, Gateway Base Warning & Secret Wiping | `src/url_authority.rs` (new), `src/mcp/config.rs` (`validate_endpoint`), `src/gateway/mod.rs`, `src/secret.rs` (new), `src/process.rs` | `S` | Refuse space/control (`<=0x20`/`0x7f`), bad IPv6, non-digit port on HTTP & HTTPS URLs; one-line redacted ignore warning for invalid `XFX_GATEWAY_URL`; zero-on-drop wrapper for tokens/auth headers; `CLOEXEC` regression test. |
| **C5-3** | Settings Schema Renames (`status_line`, `sound`) & `startup_scrollback` Retirement | `src/config.rs`, `src/config/layer_json.rs`, `src/tui/settings.rs` | `S` | Read `status_line`/`statusLine` and `sound`/`notifications` forever (current wins, bad legacy child ignored), migrate on save; retire `startup_scrollback` key; `XFX_SYNC_UPDATES` env wiring (`scripts/check-env-reads.py`). |
| **C5-4** | Crash Report (`~/.xfx/diagnostics/last-crash.jsonl`) | `src/tui/panic.rs`, `src/app.rs` | `S` | Atomic `.tmp`+fsync+rename into `0o700` dir on panic/fatal error; refuse symlink/non-regular target (`CrashReportFileUnsafe`); mask secrets. |
| **C5-5** | Breaking Slash/Scope Cleanups (`/alias`, `/setup`, `/allowlist`, `/statusline`, Exit Resume) | `src/interactive.rs`, `src/tui/router.rs`, `src/permission/allowlist.rs`, `src/tui/statusline.rs`, `src/tui/shell.rs` (exit resume line), `docs/parity.md` | `S` | Remove `/alias` and `/setup` alias (exact removal notice); `/allowlist` & `/statusline` switch `user|local` -> `global|workspace`; two-line exit resume `Resume this session with:\nxfx --resume <id>` and updated fork notice. |
| **C5-6** | CLI Grammar Overhaul, Shared Run Flags & Closest-Match Suggestions | `src/cli.rs`, `src/app.rs`, `UPSTREAM.md`, `docs/parity.md` | `D` | Exit `2` on usage (`D6`), `--flag=value`, Levenshtein suggestions (`max_edits=2`), launch-wide flag placement hints, `xfx "<prompt>"`, `-r`/`-c`, shared last-flag-wins run flags, `sessions ls`/`models ls`, removed-spelling errors (`D1`). |
| **C5-7** | `xfx config` Command & JSON Schema | `src/config/{cli,schema}.rs` (new), `src/cli.rs`, `src/app.rs`, `docs/parity.md` | `S` | `list|get|set|unset|schema [--project]`, `--global`/`--workspace`/`--show-origin`/`--json`, closed `Writable` allowlist blocking permission/provider/model/account keys. |
| **C5-8** | `xfx completion bash\|zsh\|fish` | `src/completion.rs` (new), `src/cli.rs`, `src/app.rs`, `docs/parity.md` | | Static offline completion scripts built from command/flag/setting metadata. |
| **C5-9** | `xfx doctor` Area Model, Safe `.mcp.json` Quoting & Exit Code `1` | `src/doctor/*` (new), `src/cli.rs`, `src/app.rs`, `docs/parity.md` | `S`, `D` | 8 areas (`<area...|--all> [--json] [--fix] [--deep]`), exit `1` on `.fail`, exit `2` bare; POSIX single-quote `.mcp.json` server/env names in fix lines; skip unprintable names; rename hint for dash-leading names (`D9`). |
| **C5-10** | `xfx ask` Upgrades (`--config`, `--stream-events`, `--timeout`, TTY Header) | `src/cli.rs`, `src/app.rs`, `src/output.rs`, `src/ask_ui.rs` (new) | `D` | `--config key=value`, `--timeout`, `--stream-events` vs `--json` (`D7`), short TTY header + `• Thinking` + scrollback-preserving resize. |
| **C5-11** | Runtime Extensions (`toolbox`, Custom Providers `command` Auth, `cache_warming`, Provider Compaction) | `src/tools/toolbox.rs`, `src/provider/`, `src/gateway/`, `src/agent/` | `D` | Decision-gated (`D4`, `D5`) post-UI wave. |
