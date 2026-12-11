---
title: Phase 6 research -- re-baseline delta (fx v0.0.19 -> fx v0.0.20)
type: research
tags: [xfx, tui, fx-parity, phase6, sweep-delta, inventory, release-notes, rebaseline]
---

# Re-baseline Delta: `fx v0.0.19` -> `fx v0.0.20`

Date: 2026-12-11
Old oracle: `vercel-labs/fx` **v0.0.19** (`8f46e26e1d69e1843ed7f0c77c114f24ff48b0a9`, executable sha256 `b2befaab444682b59ca755de9ca53d810cae4476ea67f7776b2439c974bf396e`)
New oracle: `vercel-labs/fx` **v0.0.20** (`1da8221cafc4df7893d5afd78ede6b93f1413837`, `fx-macos-aarch64.tar.gz` sha256 `b0a2a869349ddbbefd6d1002e2a80f14ee89ab9e9d4c310a400fbd6a23260b65` = the release's `.sha256`, executable sha256 `76a259490ded4102280618a0b710cfc16224197c29ca22c68afc24f070a8201c`, `--version` prints `0.0.20`)
Upstream range: `v0.0.19..v0.0.20` = 421 non-merge commits (832 with merges), 672 files +58,559/−8,088; `src/ui/` 43 files +6,040/−1,091. v0.0.19's tag commit is an ancestor of v0.0.20's.

Tags: `[LIVE]` = both binaries run here · `[SOURCE-ONLY]` = read in `v0.0.20` source, not run · `[추정]` = inferred · `[가설]` = a cause not proven by a run. Raw captures stay outside the repo as `<scratch>/…`. Every runner checked both executables' sha256 before and after (all `OK`), and every `capture.sh` run printed its own sha256 and sound-chime guard line.

---

## 1. Live `ci-core.txt` sweep, `fx v0.0.19` vs `fx v0.0.20` (`[LIVE]`)

Method (as `sweep-delta.md`): the 10 scenarios in `scripts/fxcap/ci-core.txt` through `scripts/fxcap/capture.sh` at `40x120`, under `suite-lock.sh`, 2 scenarios at a time (`--jobs 2`), both binaries sharing one `FXCAP_RUN` and `TMPDIR` per scenario so the redacted paths match byte for byte. Wall 183 s; 1-minute load 32.4 at the start and 216.8 at the peak (18 cores; another session's builds ran beside it). Captures: `<scratch>/core-delta/{v19,v20}/<scenario>/`, `summary.json`.

| Metric | Count | Notes |
|---|---:|---|
| Total snap pairs | **53** | same total as the 12-09 v0.0.16/v0.0.19 run |
| Identical (text + ANSI, banner version normalized) | **52** | |
| Identical after the ledger's own normalizations | **1** | `quit`/`quit`: row 16 `fx --resume <12-char id>` and row 40 `Pane is dead (status 0, <tmux clock>)` only -- `parity-ledger.toml` `session-id` and `tmux-dead-pane` |
| ANSI-only changed | **0** | |
| Text changed | **0** | |
| Failed / timeout | **0** | 20/20 runs exit 0 |

| Scenario | Snaps | Same | ANSI-only | Text changed | Root cause |
|---|---:|---:|---:|---:|---|
| `startup` | 1 | 1 | 0 | 0 | -- |
| `composer-wrap` | 11 | 11 | 0 | 0 | -- |
| `streaming` | 2 | 2 | 0 | 0 | -- |
| `statusline-turn` | 3 | 3 | 0 | 0 | -- |
| `question` | 9 | 9 | 0 | 0 | -- |
| `allowlist-remember` | 7 | 7 | 0 | 0 | -- |
| `model-column` | 8 | 8 | 0 | 0 | -- |
| `settings-scrollback` | 5 | 5 | 0 | 0 | -- |
| `h1-resize` | 3 | 3 | 0 | 0 | -- |
| `quit` | 4 | 4 | 0 | 0 | -- (`quit` pair: session id + tmux clock only) |

**Root causes:** none -- no pair changed, so there is nothing to rerun for load noise. Reproducibility check: today's `v0.0.19` snaps against the 12-09 `v0.0.19` snaps are byte-identical in 48/53; the other 5 differ only in a wall-clock turn time (`6s` -> `7s`), the width of the redacted workspace placeholder (the two days' `TMPDIR`s differ in length), and the session id. That is why the method shares one `FXCAP_RUN` per scenario.

### 1.1 The strategist's list of replaced v0.0.19 behaviours

No `ci-core` scenario reaches any of the five (grep of the 10 `.cap` files and the gateway/catalog fixtures they name: no error-status turn, no `@`, `C-o`, `/usage`, `/mcp`, `/provider` or bridge variable): none waits on a retry, types `@`, opens `/usage` or `/mcp`, starts below shell text (tmux answers the cursor query at once, from row 1), or runs a command with an outer bridge in its environment. Each was therefore checked with one existing or one new scenario, both binaries, same harness and `FXCAP_RUN` rule (`<scratch>/probe-out/<probe>/{v19,v20}/`). Every probe's `v0.0.19` leg reproduces the old behaviour, so it is its own positive control. These are outside the 10-scenario scoreboard.

| Item | Probe | `fx v0.0.19` | `fx v0.0.20` | Upstream (opened) |
|---|---|---|---|---|
| Retry wait: send | `retry-steer` (new: 5x502, then text; `steer now` typed in the first wait) | 0.5 s after the steer: `⚠ Gateway error · retrying in 1s (try 2)` -- try count and backoff restart; request gaps after it ~0.9/1.9/3.3/6.7 s; answer at ~20 s | `⚠ Gateway error · retrying in 2s (try 3)` -- the request keeps its wait and count; gaps ~1.8/4.0/7.5/13.0 s; answer at ~33 s. Both send the steer from the next completion on (request 3 of 7) | `src/core/agent/runtime/orchestrator.zig:907-923@1da8221ca` (`waitForResend`: "joins this request in place ... keeps its wait and its try count"); `8f4022ac1`, `1829d09b8` |
| Retry wait: Esc | `p5-lifecycle-retry` (existing, 8x502; `Esc Esc` at ~8.6 s), run twice | Run 2: `▪ Cancelled · What can fx do differently?`, no request after the Escs. Run 1 (load ~216): the Esc was lost -- `retrying in 13s (try 6)`, a 5th failing request after the Escs, no question. Load-variable | 2/2 runs: `▪ Cancelled`, no question, no request after the Escs | `src/core/app/input_interrupt_runtime.zig:139,202-208@1da8221ca` (`cancelQuestion`: none when the cancel stops a failed request); `0f2398d31`. v0.0.19's lost Esc: `[가설]` a cancel that lands on a resend, `9851e143c` ("stopped the wrong turn ... left a latch armed after a failed start") |
| `@` "Directory unavailable" | `at-missing` (new; workspace has `src/ui/footer.ts`) | `@ui/footer` -> `Directory unavailable. tab to retry; esc to dismiss.` | `@ui/footer` -> `src/ui/footer.ts` (index search). A failed index search says `Files unavailable. tab to retry; esc to dismiss.` `[SOURCE-ONLY]` | `src/core/input/file_completion_state.zig:103-105,145-156@1da8221ca`, `src/core/app/input_completion_runtime.zig:1060@1da8221ca`; `064ef21e6`, `793df8347`. Bare `@`: identical in a fresh workspace (no recent prompts or edits to order); recent-first ordering `[SOURCE-ONLY]` `cca0249c5` |
| Ctrl+O over `/usage` and `/mcp` | `ctrlo-usage-mcp` (new) | Ctrl+O leaves the full transcript (`esc close · pgup/pgdn scroll`) over the menu; the 1st Esc brings the menu back, the 2nd closes it | the menu stays in view after Ctrl+O; one Esc closes it | `src/core/app/app_render_runtime.zig:2458-2465@1da8221ca` (`footerMenuTakesFrame`: any composer menu); `27a31a99c` |
| Blank start rows | `startup-slow` (new: `FX_BIN` wrapper prints 11 shell lines, then a relay delays only the terminal's cursor-position reports by 0 or 400 ms) | 0 ms: banner on row 12. **400 ms: banner on row 35; rows 11-34 empty** (first shell line scrolled off) | 0 ms and 400 ms: banner on row 12, right below the shell text | `src/ui/terminal/launch_cursor.zig:1-22@1da8221ca` (`cursor_reply_deadline_ms = 1000`, query right after raw mode), `src/core/app/app_lifecycle.zig:377,423@1da8221ca`; `3ef3ec440` (v0.0.19 waited 100 ms from a query sent after theme detection) |
| Bridge access for unregistered programs (`S`) | `bridge-env` (new: launch env holds a fake outer `FX_MCP_CALL_SOCKET`/`FX_MCP_CALL_TOKEN`; full access; one `shell` call prints only whether each equals the fake value; read from the tool result in the next request body) | `BRIDGE-TOKEN=INHERITED`, `BRIDGE-SOCKET=INHERITED` | `BRIDGE-TOKEN=ABSENT`, `BRIDGE-SOCKET=ABSENT` | `src/core/child_env/child_env.zig:89-96,119-120,152-159@1da8221ca`, `src/core/execution/command_runner.zig:75-76@1da8221ca`, `src/tools/shell/shell.zig:972,1117@1da8221ca`; `9aa42114b`. Startup-file shells and snapshots (`native_session.zig:1897-1900`, `shell_snapshot.zig:942`, `8ac2dde2b`) and hooks: `[SOURCE-ONLY]` (the scratch `HOME` has no startup files) |

Other release-note behaviours checked live the same way (`[LIVE]`):
- `/provider` (`provider-picker`): v0.0.19 lists `vercel · current`, `codex`, `grok`; v0.0.20 adds a `google` row between `vercel` and `codex` (`src/core/auth/provider_picker_catalog.zig:144@1da8221ca`, `8f7621a10`).
- `/model fake/model-b high` with the catalog down (`model-typed-down`): v0.0.19 drops the space (`/model fake/model-bhigh`) and switches to the nonexistent `fake/model-bhigh`; v0.0.20 keeps it and prints `* Switched to fake/model-b (effort: high, speed: normal)`. Its save notice reads `* model picker: saved to global settings ...` where v0.0.19's path read `* model: saved ...` `[추정]` path-dependent (`cc5fd22f3`; test `src/core/app/app_input_runtime.zig:8833@1da8221ca`).
- `/settings` (`settings-rows`, 7 snaps): identical text and ANSI apart from the banner's version; 15 rows in both.

---

## 2. Surface inventory diff, `v0.0.19` -> `v0.0.20` (`[LIVE]`)

`/help` and `/` from `scripts/fxcap/inventory/inventory.cap` through `capture.sh` at `40x120`; `/settings` from `settings-rows`. CLI help: `fx --help` and `fx <name> --help` for the 12-09 list plus every name either top-level help prints (36 names), stdin `/dev/null`, a scratch `HOME` per binary, a fake key, gateway URLs on a closed loopback port, a shim `PATH` (no browser, clipboard or sound), `FX_AUTO_UPGRADE=0`, under a `sandbox-exec` profile that denies every outbound connection but loopback. Captures: `<scratch>/probe-out/inventory/`, `<scratch>/cli/{v19,v20}/`. "Identical" below means byte-identical once the banner's `v0.0.19`/`v0.0.20` is normalized.

| Surface | `fx v0.0.19` | `fx v0.0.20` | Delta |
|---|---:|---:|---|
| `/help` registry (`Commands N`) | 44 | 44 | **none**: all 27 `/help` snaps identical (text + ANSI), same order, same descriptions and categories |
| `/help` tabs + footer | 12 tabs (count carried from `inventory-diff.md`; the header row is cut at `Extensions  …` at 120 columns); `↑↓ navigate  tab category  enter open  esc close` | same | none: header row and footer identical; the category names (`src/core/slash_commands/command_specs.zig:823-833@1da8221ca`) are unchanged between the tags `[SOURCE-ONLY]` |
| `/` popup | `commands`, 5 rows + `↓ N more`; `↑↓ navigate  enter use  esc close` | same | **none**: all 27 slash snaps identical |
| `/settings` rows | 15 (`Settings 15  [All]  Interface  Agent  Notifications  Advanced`) | 15 | none |
| `fx --help` `Commands:` rows (incl. `session` sub-rows) | 28 | 28 | `theme` now reads `List fx's color themes, show the one in use, and choose one` |
| `fx --help` `Flags:` rows (a row may hold a flag pair; `inventory-diff.md` counted 25 commands / 24 flags by another rule) | 19 | **21** | **+2**: `--control-dir <path>` ("opt-in external control files (wait.json, inbox/, acks/) in an interactive session; needs --control-key-fd"), `--control-key-fd <n>` ("Inherited Unix socket fd ... signing key ... 64 hex digits"); the usage line gains both |
| Subcommand `--help` (36 names) | | | **28 identical**; `theme` changed; `help` = top-level help; 6 non-commands (`agents`, `auth`, `skills`, `trace`, `whoami`, `fx`) print the top usage line, which gained the two flags. Exit codes unchanged in all 36 |

| Subcommand | Status | Observed |
|---|---|---|
| `theme` | **CHANGED** | Usage `fx theme [list\|show\|check <name\|path>\|set <name>\|schema] [--json]`; new row `set <name>  Save a theme in ~/.fx/settings.json, as fx config set theme does`. Live: v0.0.19 `fx theme set geist` -> usage, exit `2`; v0.0.20 -> `theme set to geist in ~/.fx/settings.json.` exit `0`, then `fx config get theme` -> `geist`; `fx theme set nope` -> `fx theme: invalid value for theme: nope (use off, fx, light, dark, geist, breadbin, dotmatrix, or beige)` exit `2` (`src/core/cli/cli_theme.zig:18,27-30@1da8221ca`, `b03e6227d`). `fx theme list` and the theme value list: identical |
| `login`, `logout` | **SAME help** | `google` was already listed in v0.0.19's help. Live, fresh scratch `HOME`, local only: v0.0.19 `fx logout google` -> `usage: fx logout [vercel\|google\|codex\|grok] [--disconnect]` exit `2`; v0.0.20 -> `No Google API key found.` exit `0`. `fx login google` and `logout --disconnect` not run (browser sign-in, account call): `[SOURCE-ONLY]` `8f7621a10` |
| `config` | **SAME help**, behaviour changed | v0.0.19 `fx config set experimental.google true` -> saved, exit `0`; v0.0.20 -> `fx config: unknown setting experimental.google` exit `2` (`src/core/config/settings_keys.zig:224-225@1da8221ca`). Typo hints: `config get statusLin` `did you mean statusLine?` -> `did you mean status_line?`; `config get sandbox` `did you mean sandbox?` -> no hint (`settings_messages.zig:109`, `c9c3f6061`, `cf96607b1`) |
| `models` | **SAME help** | Router rows (`vercel/auto`) need a catalog that holds one: `[SOURCE-ONLY]` `c450dab48` |
| `acp`, `ask`, `balance`, `completion`, `credits`, `doctor`, `hook`, `issue`, `mcp`, `permissions`, `pr`, `provider`, `resume`, `session`, `sessions`, `setup`, `slack`, `status`, `teams`, `update`, `upgrade`, `usage`, `version`, `workspace` | **SAME** | byte-identical help and exit code |
| `--control-dir` / `--control-key-fd` behaviour | `[SOURCE-ONLY]` | `src/core/app/app_control_runtime.zig` (`d5a89af25`), flag pairing tests `src/core/cli/cli_surface.zig:7634-7649@1da8221ca`; also read from `FX_CONTROL_DIR` |

**Harness verdict.** The unmodified `scripts/fxcap/inventory.py` fails on both binaries with `InventoryError: a slash snap shows no menu`. A scratch copy with exactly the three changes the SSOT `REPIN-V0.0.19` row lists -- the popup's bare `commands` header, `↑`/`↓ N more` rows skipped, the count taken from `/help` alone with the popup's name set required to equal it -- reads both: `count=44 commands=44 keys=7`, with `inventory.cap` at its current 5-row steps and at the listed 4-row steps (the two v0.0.20 reads are equal). **So `inventory.py` and `inventory/inventory.cap` need nothing beyond the v0.0.19 list.** For these two files the repin only swaps the pin values (tag `1da8221ca`, tarball `b0a2a869…`, executable `76a25949…`).

**Other scenarios the repin touches (static grep of `scripts/fxcap/scenarios/`, not run).** Their fx side reaches a behaviour v0.0.20 changed, so their fx frames will move:
- `/provider` picker gains a `google` row (10): `p5-page-keys-anchor`, `p5-panels-sweep-a`, `provider`, `provider-carry`, `provider-carry-back`, `provider-carry-back-stop`, `provider-ctrlo`, `provider-resume`, `provider-resume-missing`, `provider-switch`.
- A retry wait with Esc or a second message (3): `p5-lifecycle-retry` (live: now `▪ Cancelled` with no question), `interrupt-retry`, `interrupt-recovered`.
- `@` with a slash query, which changes only if the folder is missing (7, folder not checked): `filepicker`, `filepicker-narrow`, `p5-input-at`, `p5-input-at-dir`, `p5-input-at-folders`, `p5-mcp-config`, `p5-mcp-verbs`.
- `/ultrafast` (notice placement, 5): `fast-astra`, `fast-opus`, `fast-unconfirmed`, `fast-unsup`, `p5-panels-sweep-a`.
- MCP servers configured (44 scenarios): the startup activity row may now read `Connecting N MCP servers`.
- None opens `/usage` or `/mcp` and then presses Ctrl+O, and none types `/model <id> <level>` with the catalog down.

---

## 3. Release-note mapping (54 bullets: 5 features, 16 improvements, 27 fixes, 5 security, 1 breaking)

Columns: **unit** = existing SSOT unit whose acceptance changes · `NEW` = proposed unit · `deferred: D4/D5` · `none` = no xfx surface (xfx refuses `acp`, `login`, `logout`, `models`, `provider` as deferred commands, `src/cli.rs:916-930@1ba38686`). **`S` rule:** every Security bullet, plus any bullet touching credentials, a permission mode, tool or bridge access, an external control channel, or the folder a session runs in. Commit = the upstream change read for the row.

| # | Bullet (short) | Map | S | Upstream | Evidence |
|---|---|---|:-:|---|---|
| F1 | `fx login google` (AI Ultra; `--api-key`, `GEMINI_API_KEY`) | deferred: D4/D5 | S | `8f7621a10` | help same; not run |
| F2 | `/provider` offers Google sign-in and Gemini key | deferred: D4/D5 | S | `8f7621a10`, `f86b8f590` | `[LIVE]` `google` row |
| F3 | `fx logout google`, `--disconnect` | deferred: D4/D5 | S | `8f7621a10` | `[LIVE]` exit 2 -> 0 |
| F4 | `fx theme set <name>` | TC-5 | | `b03e6227d` | `[LIVE]` |
| F5 | `--control-dir` + `--control-key-fd` signed control files | NEW `CTL-1` | S | `d5a89af25`, `38e123752`, `12ac99b56`, `d91a5e48e`, `dda335848` | `[LIVE]` help; rest `[SOURCE-ONLY]` |
| I1 | `-c`/`--resume` continue a closed window's subagent turns | A4-9 | | `b19bc145c` | `[SOURCE-ONLY]` |
| I2 | message during a retry wait goes with the next try | T3-9 | | `8f4022ac1`, `1829d09b8` | `[LIVE]` |
| I3 | Esc during a retry wait ends with `Cancelled`, no question | T3-9 | | `0f2398d31` | `[LIVE]` |
| I4 | 600-step turn: 3x less memory | SH-1b | | `8f5289de8`, `06fa8ca2a` | `[SOURCE-ONLY]` |
| I5 | 600-step turn on a question: 6x less CPU | SH-1b | | `[추정]` same frozen-prefix family | `[SOURCE-ONLY]` |
| I6 | paged ACP load of a long chat | none | | -- | -- |
| I7 | older chats open faster after their first open | A4-2 | | `5729de8f9` | `[SOURCE-ONLY]` |
| I8 | bare `@`: recent files, then `AGENTS.md`, `CLAUDE.md` | NEW `M2-6` | | `cca0249c5`, `809a49232` | `[LIVE]` no-recent case identical |
| I9 | `@` search ~2 ms/key at 100k accented/CJK paths | NEW `M2-6` | | `9cef87348` | `[SOURCE-ONLY]` |
| I10 | failed edits count on their file's row, say why | T3-2 | | `e8f8e6a5a`, `0fde44d77` | `[SOURCE-ONLY]` |
| I11 | activity row `Connecting N MCP servers` | A4-4 | | `cf810a9bf`, `b3baff8c2` | `[SOURCE-ONLY]` |
| I12 | MCP server that gave up gets one more try per call | A4-4 | | `6d9384e80` | `[SOURCE-ONLY]` |
| I13 | `fx --resume <id>` asks before another folder's session | NEW `A4-11` | S | `94f94252b`, `6cb09ba9d` | `[SOURCE-ONLY]` |
| I14 | ACP opens a gone-folder session in its own folder | none | | -- | -- |
| I15 | `models ls`, `/model`, `listModels` list routers (`vercel/auto`) | M2-3 | | `c450dab48` | `[SOURCE-ONLY]` |
| I16 | the agent knows fx's version and channel | none | | `f37c4a023` | fx's own prompt |
| B1 | Gateway search rows end on results; answer streams to scrollback | T3-2 | | `6731e5434`, `923e7f778` | `[SOURCE-ONLY]` |
| B2 | typing after `/trace` < 100 ms; `/quit` doesn't wait | T3-8 | | `f54d778cb`, `417a8886a`, `c191ee6a0` | `[SOURCE-ONLY]` |
| B3 | resumed session keeps its Fast/Ultrafast setting | M2-3 | | `92cf30c01` | `[SOURCE-ONLY]` |
| B4 | `/provider`, `/model` win over a launch's `--model` on resume | C5-6 | | `fcf0df0df`, `05cffa2df` | `[SOURCE-ONLY]` |
| B5 | 2nd instance keeps provider/model on `/new`, `/clear` | A4-10 | | `056d4743d` | `[SOURCE-ONLY]` |
| B6 | `fx acp` provider/model from flags, env, folder settings | none | | -- | -- |
| B7 | ACP cancel during a catalog load | none | | -- | -- |
| B8 | prompt during a connection key-source change uses that key | deferred: D4/D5 | S | `477f6309e` | custom `providers` (C5-11) |
| B9 | stopping a subagent's work stops only that turn | A4-9 | | `9851e143c` | `[SOURCE-ONLY]` |
| B10 | starts right below the shell's text over SSH / under load | T3-10 | | `3ef3ec440` | `[LIVE]` |
| B11 | macOS Ctrl+C ends fx when the terminal stops reading | T3-10 | | `30e29159c` | `[SOURCE-ONLY]` |
| B12 | no lost/repeated rows after a cut frame or rewritten notice | SH-1b | | `182cce4fa`, `4826bd40d`, `14e8e680d` | `[SOURCE-ONLY]` |
| B13 | theme colors return after prompts/resets; code/link backgrounds | TC-3 | | `1c8a60b48`, `459250a43`, `a848d52df` | `[SOURCE-ONLY]` |
| B14 | `@` missing folder searches all files | NEW `M2-6` | | `064ef21e6` | `[LIVE]` |
| B15 | `@` finds every file near the 100,000 limit | NEW `M2-6` | | `18f427d95` | `[SOURCE-ONLY]` |
| B16 | history recall no longer opens the `$` skill list | M2-5 | | `d5a7d30de` | `[SOURCE-ONLY]` |
| B17 | `/model <id> <level>` keeps spaces with no model list | M2-3 | | `cc5fd22f3` | `[LIVE]` |
| B18 | word motion/delete stop where macOS does (`don't`) | M2-5 | | `0b3786beb`, `5793675d9` | `[SOURCE-ONLY]` |
| B19 | Ctrl+O over `/usage`, `/mcp` gives the menu back | SH-1a | | `27a31a99c` | `[LIVE]` |
| B20 | Ultrafast notice below the reply it is about | M2-3 | | `7904cb2f2`, `af8fe3c29` | `[SOURCE-ONLY]` |
| B21 | piped `fx ask`: prompts and replies on their own line | C5-10 | | `81220bd1c` | `[SOURCE-ONLY]` |
| B22 | hook matchers: a multi-byte character is one | A4-7 | | `2abd07555` | `[SOURCE-ONLY]` |
| B23 | MCP tool rows name server and tool in words, also after resume | T3-2 | | `de7c25ba7`, `3ad41c525` | `[SOURCE-ONLY]` |
| B24 | another fx's dropped MCP login signs this fx out | deferred: D4/D5 | S | `ea41a0bf4` | MCP OAuth |
| B25 | `fx doctor mcp` lists every server, names a skipped config, fails | C5-9 | | `62a482236`, `4bc7ae268`, `996ceed1e` | `[SOURCE-ONLY]` |
| B26 | `/usage`, `fx usage`: team plan has no usage reports | M2-4 | | `f217621f0` | `[SOURCE-ONLY]` |
| B27 | typo hints name current settings only | C5-7 | | `c9c3f6061`, `cf96607b1` | `[LIVE]` |
| S1 | unregistered programs lose the outer `fx mcp call` access | A4-6 | S | `9aa42114b`, `8ac2dde2b` | `[LIVE]` |
| S2 | a launch's `--ask` applies to every instance; folder restart passes only a chosen mode | A4-10 | S | `6f2b33de2`, `9a060ed19` | `[SOURCE-ONLY]` |
| S3 | a stopped turn resumed from the picker runs with its own profile | A4-8 | S | `168dc1226` | `[SOURCE-ONLY]` |
| S4 | keys/tokens quoted by provider errors or Vercel replies wiped; no `VERCEL_TOKEN` copy | C5-2 | S | `3c6bb1ce4`, `f04b26800`, `18b53be48` | `VERCEL_TOKEN` part is D4 |
| S5 | URL password masked when joined to another URL without a space | T3-1 | S | `98c7bd532`, `f0d525cdc` | `[SOURCE-ONLY]` |
| X1 | `fx acp --provider` without `--model` refuses `initialize` | none | | `1f7a13285` | -- |

**Counts:** changes an existing unit **37** · `NEW` **6** rows (3 proposed units) · `deferred: D4/D5` **5** · `none` **6** (total 54) · `S` **12**.

**Proposed units.**
- `M2-6` `@` file picker (owns `src/tui/{file_picker,file_index}.rs`, which no SSOT unit owns; `menus-pickers-and-input.md:105` keeps the picker out of `M2-1`): missing folder -> index search and `Files unavailable` notice (xfx hardcodes the old string at `src/tui/file_picker.rs:106@1ba38686`), recent-first bare `@`, a 100,000 cap that counts files only, non-ASCII skip.
- `A4-11` (`S`) cross-folder `--resume <id>`: when the session's folder exists and differs, open the picker with the folder question (Enter/`y` restart there, `n` open here, Esc back).
- `CTL-1` (`S`; `[추정]` should get its own decision gate, since it lets another program answer approvals): `--control-dir`/`--control-key-fd`/`FX_CONTROL_DIR`, `wait.json`/`inbox/`/`acks/`/`rejected/`, approvals bound to `wait_id`, key only over a Unix socket fd, non-dumpable; the upgrade-relaunch carry-over stays with the D4 self-updater.

**Units whose acceptance text must change.**
- `REPIN-V0.0.19` -> v0.0.20: new pin values (tag, tarball, executable); the inventory items are unchanged; the static scenario list in section 2 is added to the migration.
- `TC-5`: add `set <name>` (= `config set theme`, exit 0/2, the new usage and help lines).
- `T3-9`: a message during a retry wait joins that request (wait and `try N` continue); Esc in a retry wait -> `▪ Cancelled`, no question, no further request.
- `SH-1b`: the frozen prefix covers a running turn's finished steps; no lost or repeated rows after a cut frame or a rewritten notice.
- `T3-10`: cursor query right after raw mode, answer awaited up to 1000 ms before the first frame (a 400 ms-late answer still lands below the shell text); a miss is traced.
- `SH-1a`: Ctrl+O over every composer menu, `/usage` and `/mcp` included, gives the menu back; one Esc closes it.
- `A4-6` (`S`): bridge variables only for a registered local command; strip inherited ones from every other child (hooks, startup-file shells, snapshots, isolated/remote).
- `A4-10` -- **gains the `S` tag** (untagged in the SSOT's Wave 4 table): the launch mode (`--ask`) applies to every instance it starts, and the folder restart passes only a mode the person chose; the 2nd instance keeps provider/model on `/new`/`/clear`.
- `A4-8` (`S`): a stopped turn resumed from the picker uses its own session's profile.
- `A4-9`: subagent turns continue on resume after a closed window; a stop ends only its own work's turn.
- `A4-4`: `Connecting N MCP servers` activity row; one more try per call after give-up.
- `A4-2`: write an older snapshot's missing counts back on its first open.
- `M2-3`: router rows; typed `/model <id> <level>` keeps spaces with no catalog; resume keeps Fast/Ultrafast; Ultrafast notice after its reply.
- `M2-4`: `/usage` says when the team plan has no usage reports.
- `M2-5`: macOS word edges; history recall does not open the `$` list.
- `T3-1` (`S`): mask the password of a URL joined to another without a space.
- `T3-2`: failed edits fold into their file's row with a plain reason (also after resume); search rows end on their result; MCP tool rows named in words.
- `T3-8`: `/trace` built off the input loop; `/quit` does not wait for it.
- `TC-3`: theme colors restored after prompts and resets; inline code and links keep their background.
- `C5-2` (`S`): wipe keys a provider error quotes.
- `C5-6`: session choices beat launch flags on resume.
- `C5-7`: typo hints suggest current names only; `experimental.google` retired.
- `C5-9`: `doctor mcp` lists every server, names a skipped config, fails on an unreadable one.
- `C5-10`: piped `ask` starts prompts and replies on their own line.
- `A4-7`: hook matchers count multi-byte characters as one.
- Decision gate `D4`: Google is public in v0.0.20 (`/provider` row, `logout google` works), so the gate's `login google` item now also covers F2/F3.

## Tensions
- `inventory-diff.md:186` says v0.0.19 "Added `google`" to `login`/`logout`. Live, v0.0.19's help lists `google` but refuses `fx logout google` (exit `2`) unless `experimental.google` is set, which matches `cli-config-and-tensions.md:73` ("dark `experimental.{mods,google}`"). v0.0.20 turned it on (`8f7621a10`).
- v0.0.19's Esc in a retry wait: one run matched the release note (`▪ Cancelled · What can fx do differently?`), the other, at load ~216, lost the Esc and kept retrying. Every probe above is a single run (two for this one) on a machine at load 30-216; v0.0.20's legs did not vary.
