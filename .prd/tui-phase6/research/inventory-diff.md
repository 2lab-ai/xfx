---
title: Phase 6 research -- surface inventory diff (fx v0.0.16 -> fx v0.0.19)
type: research
tags: [xfx, tui, fx-parity, phase6, inventory]
---

# Surface Inventory Diff: `fx v0.0.16` -> `fx v0.0.19`

Date: 2026-12-09
Old oracle: `vercel-labs/fx` **v0.0.16** (`481104fdbc247aab4e987e875402dc735e82642e`, executable sha256 `8e6cda2efddb1d116ccc291e678809b3dd0be342fdb84bbdf3c683d179a3c6a2`)
New oracle: `vercel-labs/fx` **v0.0.19** (`8f46e26e1d69e1843ed7f0c77c114f24ff48b0a9`, macOS aarch64 tarball sha256 `851a53a0c1a9028bb63a4ecd15ba96c5e97bda91e239e3a7995a33a7f112fcb0`, executable sha256 `b2befaab444682b59ca755de9ca53d810cae4476ea67f7776b2439c974bf396e`)

All findings below are `[LIVE]` — directly observed by running both pinned `fx` binaries with `FX_AUTO_UPGRADE=0` on isolated tmux sockets (`scripts/fxcap/capture.sh` with `scripts/fxcap/inventory/inventory.cap` at `40x120`) and running `--help` across the top-level CLI and every subcommand — cross-checked against `src/builtins/commands.zig@8f46e26e1`.

---

## 1. Summary of Surface Counts (`[LIVE]`)

| Surface | `fx v0.0.16` | `fx v0.0.19` | Delta |
|---|---:|---:|---|
| Slash commands visible in `/help` & `/` popup | 38 | **44** (+1 dark `/mods` behind `experimental.mods` -> 45 canonical in `commands.zig:1110-1158@8f46e26e1`) | **+7 added, -1 removed** (`/alias`), **-1 removed alias** (`/setup`), **4 descriptions changed** |
| `/help` category tabs | 12 (`All`, `General`, `Session`, `Account`, `Model`, `Appearance`, `Security`, `Workspace`, `Media`, `Agents`, `Extensions`, `Product`) | 12 (same tabs; `Agents` tab currently holds `Commands 0` because `/launch`, `/close`, `/agents` are filed under `Session`) | Tab list unchanged; counts per tab shifted |
| `/help` footer key hints | `↑↓ navigate     tab category     enter open     esc close` | identical | Unchanged |
| Slash popup (`/`) footer key hints | `↑↓ navigate     enter use     esc close` | identical | Unchanged |
| Slash popup (`/`) header & chrome `[CHANGED-VS-0.0.16]` | `Commands 38 · type to filter` + right-aligned `1–6`, 6 command rows | `commands` (lowercase, no count/range), **5 command rows + `  ↓ 39 more`** (`menu_frame.zig`) | **Breaks `scripts/fxcap/inventory.py` parser** (Wave 0 repin required) |
| `/settings` rows | 14 (including `Startup scrollback`) | **15** (`Startup scrollback` removed; `Message background` and `Rex session names` added) | -1 removed, +2 added |
| Top-level CLI commands (`fx --help`) | 22 | **25** (+4 added: `hook`, `config`, `theme`, `completion`; +1 sub-entry `session fork`; -1 removed: `setup`; `resume` top-level alias removed) | +4 added, -1 removed (+ `resume` removed) |
| Top-level interactive flags (`fx --help`) | 15 | **24** (+11 added, -2 removed: `--resume-last`, `--resume-<id>`) | Major expansion |
| CLI usage-error exit code `[CHANGED-VS-0.0.16]` | `1` | **`2`** | Breaking change across all CLI subcommands |

---

## 2. Slash Command Inventory Diff (`[LIVE]` at `40x120`)

### 2.1 Added Slash Commands (7 visible + 1 experimental dark)

| Command | Category (`/` popup) | `/help` Description (`v0.0.19`) | Evidence |
|---|---|---|---|
| `/launch` | `Session` | `start another fx instance on this host` | `[LIVE]` `/help` row 9, `commands.zig:984@8f46e26e1` |
| `/close` | `Session` | `close the fx instance on screen` | `[LIVE]` `/help` row 10, `commands.zig:985@8f46e26e1` |
| `/agents` | `Session` | `list the open agents and switch to one` | `[LIVE]` `/help` row 11, `commands.zig:986@8f46e26e1` |
| `/theme` | `Appearance` | `choose the color theme` | `[LIVE]` `/help` row 30, `commands.zig:1017@8f46e26e1` |
| `/sandbox` | `Workspace` | `choose the Vercel team and project for remote commands` | `[LIVE]` `/help` row 35, `commands.zig@8f46e26e1` |
| `/hook` (alias `/hooks`) | `Extensions` | `list, trust, and test hooks` | `[LIVE]` `/help` row 40, `commands.zig@8f46e26e1` |
| `/trust` | `Extensions` | `trust this folder's hooks and .mcp.json servers, after a list of each` | `[LIVE]` `/help` row 42, `commands.zig@8f46e26e1` |
| `/mods` *(dark)* | `Extensions` | *(hidden unless `experimental.mods = true`)* | `[SOURCE-ONLY / 미조작]` `commands.zig:1110-1158@8f46e26e1` |

### 2.2 Removed Slash Commands & Aliases

| Command / Alias | `v0.0.16` Behavior | `v0.0.19` Behavior (`[LIVE]`) |
|---|---|---|
| `/alias` | Listed in `Extensions`: `show alias availability`; ran `* aliases: Aliases are not yet configurable.` | Removed from registry; prints `✗ command: Unknown command. Try /help.` |
| `/setup` *(alias on `/provider`)* | Alias for `/provider` / AI Gateway API key setup | Removed with explicit migration error: `✗ command: /setup was removed; use /provider` (`command_router.zig:246-250@8f46e26e1`) |

### 2.3 Modified Slash Commands (Description, Usage, or Behavior)

| Command | Category | `v0.0.16` | `v0.0.19` (`[LIVE]`) |
|---|---|---|---|
| `/copy` | `Session` | `copy the last assistant response` (no args) | `copy the latest reply or a named target from recent replies`; `/copy ` opens inline target picker (`all`, `cmd_*`, `code_*`, `table_*`, `paragraph_*`, etc.) |
| `/stats` | `Account` | `show token and turn statistics` | `show terminal rendering counters` (`* stats: ansi_bytes=..., redraws=..., debounced_resizes=..., footer_updates=..., stream_chunks=...`) |
| `/ultrafast` | `Model` | `request Ultra mode when supported` | `request Ultrafast mode when supported` |
| `/trace` | `Product` | `copy a private diagnostic trace` (`.md` report) | `copy a private diagnostic trace as JSONL` (`fx-trace-YYYY-MM-DD-HHMMSS-<12hex>.jsonl`) |
| `/allowlist` | `Security` | Scopes `user` / `local` | Scopes `workspace` / `global`; `user` & `local` refused with `✗ usage: /allowlist [view [effective\|workspace\|global]\|[workspace\|global] add\|remove\|reset ...]` |
| `/settings` | `Appearance` | Accepted `/settings startup-scrollback [on\|off]` | No arguments accepted (`✗ usage: /settings`); `Startup scrollback` row removed; `Message background` & `Rex session names` added (15 rows total) |
| `/fast` | `Model` | Toggled Fast mode | Accepts `/fast [on\|off]`; also bindable via `shortcuts.*` |
| `/rename`, `/image`, `/shell` | `Session`/`Media`/`Workspace` | Executing from `/` popup submitted immediately | `.requires_args = true`: picking from `/` popup inserts command into composer and waits for argument |

### 2.4 Full `v0.0.19` `/help` Registry Order (44 Visible Commands, `[LIVE]`)

1. `/help` (`General`)
2. `/clear` (`General`)
3. `/status` (`General`)
4. `/version` (`General`)
5. `/quit` (`General`)
6. `/new` (`Session`)
7. `/reset` (`Session`)
8. `/resume` (`Session`)
9. `/launch` (`Session`) **[NEW]**
10. `/close` (`Session`) **[NEW]**
11. `/agents` (`Session`) **[NEW]**
12. `/rename` (`Session`)
13. `/fork` (`Session`)
14. `/undo` (`Session`)
15. `/copy` (`Session`) **[CHANGED]**
16. `/compact` (`Session`)
17. `/login` (`Account`)
18. `/logout` (`Account`)
19. `/provider` (`Account`)
20. `/stats` (`Account`) **[CHANGED]**
21. `/usage` (`Account`)
22. `/credits` (`Account`)
23. `/model` (`Model`)
24. `/effort` (`Model`)
25. `/fast` (`Model`)
26. `/ultrafast` (`Model`) **[CHANGED]**
27. `/settings` (`Appearance`)
28. `/statusline` (`Appearance`)
29. `/sound` (`Appearance`)
30. `/theme` (`Appearance`) **[NEW]**
31. `/permissions` (`Security`)
32. `/allowlist` (`Security`) **[CHANGED]**
33. `/workspace` (`Workspace`)
34. `/shell` (`Workspace`)
35. `/sandbox` (`Workspace`) **[NEW]**
36. `/image` (`Media`)
37. `/images` (`Media`)
38. `/paste` (`Media`)
39. `/mcp` (`Extensions`)
40. `/hook` (`Extensions`) **[NEW]**
41. `/skills` (`Extensions`)
42. `/trust` (`Extensions`) **[NEW]**
43. `/feedback` (`Product`)
44. `/trace` (`Product`) **[CHANGED]**

---

## 3. Menu Chrome & Footer Key Hints Diff (`[LIVE]`)

| Menu / Surface | `v0.0.16` | `v0.0.19` (`[LIVE]`) |
|---|---|---|
| Slash popup (`/`) | Header `Commands 38 · type to filter` + `1–6`; 6 rows; footer `↑↓ navigate     enter use     esc close` | Header `commands`; **5 rows + `  ↓ 39 more`** (`menu_frame.zig`); footer unchanged (`↑↓ navigate     enter use     esc close`) |
| `/help` | Header `Commands 38  [All]  General ...`; 20 rows; footer `↑↓ navigate     tab category     enter open     esc close` | Header `Commands 44  [All]  General ...`; 20 rows; footer unchanged |
| `/model` | Header `Models ...`; provider tabs; footer `↑↓ navigate     tab provider     enter use     esc close` | Header `models   < All >` (`menu_frame.zig`); columns separate `Fast` (fast model) vs `Fast mode` (toggleable mode) + `Ultrafast mode`; footer unchanged |
| `/effort` | Static list (no filter) | Header `Effort 5  <model>`; **type-to-filter** composer input (`Effort 1  <model>` when typing `hi`); footer `↑↓ navigate     enter use     esc close` |
| `/usage` | No search | Header `Usage N  today  7d  [month]`; **type-to-filter** composer search updates model rows live (`Usage 1`); footer `↑↓ navigate     tab period     enter detail     ctrl+r refresh     esc close` |
| `/agents` (`Down` / `Ctrl+X`) | *(did not exist)* | Header `  Agents N`; columns `name`, `title`/`purpose`, `state` (+ working turn timer), `model`, optional `profile`; footer `↑↓ preview     enter switch     [delete close     ]esc back` |
| `/copy ` *(space)* | *(did not exist)* | Inline argument column under composer (`all`, `paragraph_*`, `cmd_*`, `code_*`, `table_*`, ...); status bar remains below |
| `/theme ` *(space)* | *(did not exist)* | Inline argument column under composer (`off`, `fx`, `geist`, `breadbin`, `dotmatrix`, `↓ N more`, with ` · current` marker); status bar remains below |
| `/mcp` | `MCP servers` list | Adds blinking `• ` loading marker (`row_text.zig:316-335@8f46e26e1`), `retrying` status, and `left out  N tool(s): <reason>` row in server detail |
| Multi-instance status bar right slot | *(did not exist)* | Shows `fx 2/2 ↓` when composer is empty, switching to `fx 2/2 · ctrl+x` when composer holds draft text |
| Untrusted `.mcp.json` status bar right slot | *(did not exist)* | Shows `<server> waiting for approval · /mcp` plus startup notice `* This repo contains .mcp.json – it's ignored until you trust this folder. Run /trust.` |
| Open-menu dismissal (`Esc` / `Ctrl+C` / `Ctrl+D`) | `Ctrl+C` / `Ctrl+D` armed exit or exited | All three close the open menu without exiting and restore the composer draft |
| Reasoning effort hotkey | *(none)* | **`Ctrl+T`** cycles reasoning effort (`default -> low -> medium -> high -> ...`) |

---

## 4. Top-Level CLI & Subcommand `--help` Diff (`[LIVE]`)

### 4.1 Top-Level Usage & Commands (`fx --help`)

- **New positional interactive usage:** `fx [flags] "<prompt>"` (starts interactive session with initial prompt; unquoted multi-word fails exit 2 with `fx: put the prompt in quotes: fx "..."`).
- **Added CLI commands (4 + 1 subcommand):**
  - `fx config [list|get <key>|set <key> <value>|unset <key>|schema [--project]] [--global|--workspace] [--show-origin] [--json]`
  - `fx theme [list|show|check <name|path>|schema] [--json]`
  - `fx hook [list|show ID|trust|untrust|enable ID|disable ID|test EVENT|log]`
  - `fx completion bash|zsh|fish`
  - `fx session fork <last|id>|--id <id> [--json]`
- **Removed CLI commands & spellings (exit 2 with migration hints):**
  - `fx setup` -> `fx: fx setup was removed; use fx login vercel --api-key`
  - `fx resume` -> `fx: fx resume was removed; use fx --resume [last|<id>] or fx session resume [last|<id>]`
  - `--resume-last` -> `fx: --resume-last was removed; use fx --resume last`
  - `--resume-<id>` -> removed
  - `fx ask --resume-id` -> `fx ask: --resume-id was removed; use --resume <id>`
  - `fx ask --verbose` -> `fx ask: unknown flag --verbose`
  - `fx mcp ... --profile` -> `fx mcp ...: unknown flag --profile` / `--profile was removed; use --global`

### 4.2 Top-Level Interactive Flags Diff (`fx --help`)

- **Added flags:**
  - `--tool-placement <spec>` (`tool=toolbox` or `tool=direct`; repeatable)
  - `--provider-order <a,b,...>`
  - `--provider-strict`, `--no-provider-strict`
  - `--profile <name>` (`~/.fx/agents` or `.fx/agents`)
  - `--instances <n>` (multi-instance interactive host)
  - `--permission-mode <mode>` (`ask`, `auto`, `full-access`)
  - `--ask`, `--auto`, `--full-access`, `--yolo`
- **Modified flags:**
  - `--provider`, `--model`, `--effort`, `--fast/--no-fast`, `--ultrafast/--no-ultrafast`: now persist for the session's later runs (`and keep it for the session's later runs`).
  - `--provider` now lists `google` alongside `gateway, codex, grok, or a configured name`.
  - `-r, --resume [last|<id>|<folder>]`: unified `-r` and `--resume` and added `<folder>` support.
  - `--flag=value` syntax accepted across every command.
  - Mistyped commands, flags, and settings emit Levenshtein closest-match suggestions (`did you mean ...?`, edit distance <= 2) with exit code `2`.

### 4.3 Subcommand `--help` Diff Summary (`[LIVE]`)

| Subcommand | Status (`0.0.16` -> `0.0.19`) | Key Changes Observed Live |
|---|---|---|
| `ask` | **CHANGED** | Added `--permission-mode`, `--ask`, `--provider`, `--stream-events` (JSONL), `--timeout <seconds>`, `--config <key=value>`, `<folder>` on `--resume`, `subagents` & `partial` JSON output docs, `NO_COLOR`/`TERM=dumb` note. Removed `--resume-id` and `--verbose`. |
| `acp` | **CHANGED** | Added shared run flags: `--permission-mode`, `--ask`, `--auto`, `--full-access`, `--yolo`, `--provider`, `--effort`, `--fast/--no-fast`. |
| `pr`, `issue` | **CHANGED** | Added full shared agent-run flags (`--permission-mode`, `--ask`, `--full-access`, `--yolo`, `--provider`, `--model`, `--effort`, `--fast/--no-fast`, `--ultrafast/--no-ultrafast`, `--provider-order`, `--provider-strict/--no-provider-strict`). |
| `sessions` | **CHANGED** | Added optional `ls` subcommand and `--live` (`--live --json` includes `pid`, `state`, `saved_model`, `agents` tree). |
| `session` | **CHANGED** | Added `current` (`FX_SESSION_ID`/`FX_AGENT`), `<id>/<agent>[/<agent>]`, `fork <last|id>`, `--tail <1-1000>`, `<folder>` on `resume`. |
| `models` | **CHANGED** | Added optional `ls` subcommand (`fx models [ls] [--json]`). |
| `mcp` | **CHANGED** | Added `call TOOL [JSON|-]` and `call list|search|help`; `list` doc changed `never connects` -> `starts none`; `--profile` replaced by `--global`; `add` auto-logins with `--no-login` opt-out. |
| `doctor` | **CHANGED** | Now requires `<area...|--all>` (bare `fx doctor` exits `2` listing all 8 areas: `install`, `config`, `auth`, `mcp`, `sessions`, `git`, `skills`, `themes` with `local`/`network`/`starts servers` labels); added `--fix` and `--deep`; exits `1` on any check failure. |
| `login`, `logout` | **CHANGED** | Added `google` provider, `login --api-key`, `logout --disconnect`. |
| `config`, `theme`, `hook`, `completion` | **ADDED** | New top-level commands (all exit `0` on `--help`). |
| `slack`, `workspace` | **CHANGED** | Help layout split into explicit `Commands:` and `Options:` sections. |
| `credits`, `balance`, `permissions`, `provider`, `status`, `teams`, `upgrade`, `update`, `usage` | **SAME** | `--help` text identical between `0.0.16` and `0.0.19`. |
| `setup`, `resume` | **REMOVED** | Exit `2` with migration error message. |

---

## 5. Harness Impact (`scripts/fxcap/inventory.py` & `inventory.cap`)

Running existing `scripts/fxcap/inventory.py` against `fx v0.0.19` fails with:
`InventoryError: a slash snap shows no menu`

Root cause: `inventory.py:36,61` expects the slash popup header to match `^Commands (\d+)\b`. In `v0.0.19`, `/help` still prints `Commands 44  [All] ...`, while the `/` popup uses `menu_frame.zig` and prints lowercase `commands` with **5 visible rows** plus a `  ↓ N more` / `  ↑ N more` row instead of 6 visible rows.

Required Wave 0 (`REPIN-V0.0.19`) updates:
1. Teach `scripts/fxcap/inventory.py` to recognize `^commands$` as the slash popup header, ignore `^[↑↓] \d+ more$` indicator rows, and verify that the slash popup's collected row set equals `/help`'s `Commands N` set (`44` in `v0.0.19`).
2. Keep (or trim) step size in `scripts/fxcap/inventory/inventory.cap` to `Up Up Up Up` (4 rows per step, <= 5 visible rows) so the slash walk never skips a row in a 5-row window! (With 5 rows/step on `v0.0.19`, `inventory.cap` happened to recover all 44 rows across 27 pages because of wrap-around overlap, but stepping by 4 guarantees zero skipped rows at any registry size.)
