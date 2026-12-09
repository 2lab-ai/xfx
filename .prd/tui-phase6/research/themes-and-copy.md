---
title: Phase 6 research -- themes and copy (fx v0.0.16 -> fx v0.0.19)
type: research
tags: [xfx, tui, fx-parity, phase6, themes, copy, clipboard]
---

# Cluster 1 Research: Themes, `/theme`, `/copy`, Clipboard Protocol & `NO_COLOR`

Date: 2026-12-09
Upstream range: `fx v0.0.16` (`481104fd`) -> `fx v0.0.19` (`8f46e26e1`)
Current `xfx` baseline: `2e84fe75`

---

## 1. `[LIVE]` Screen & CLI Observations (`fx v0.0.19`)

### 1.1 `/theme` Interactive Surface (`[LIVE]`, `[CHANGED-VS-0.0.16]`)
- **Bare `/theme` + Enter** does NOT open a full-screen menu; it prints a status notice listing all available themes (built-ins + custom files in `~/.fx/themes`):
  ```text
  * theme: fx (follows the terminal) · choose off, fx, light, dark, geist, breadbin, dotmatrix, beige, or testcustom
  ```
- **Typing `/theme ` (command + space)** opens an inline argument completion column under the composer (`5` visible rows + `↓ N more`):
  ```text
  ┃ /theme 
  ────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
           off        the terminal's own colors
           fx         fx's own colors, the default · current
           geist      grays and teal, only colors from the Geist palette
           breadbin   light blue and lavender, like an 8-bit home computer
           dotmatrix  olive greens, like a handheld game screen
           ↓ 2 more
  ────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
  auto · model-a
  ```
- Selecting `geist` via `Down`/`Enter` prints `* theme: geist`, retints the live transcript (including existing code blocks and tables), and persists `{"theme":"geist"}` to `~/.fx/settings.json`.

### 1.2 `fx theme` CLI (`[LIVE]`, `[CHANGED-VS-0.0.16]`)
- `fx theme list` (exit `0`):
  ```text
    off        the terminal's own colors
  * fx         fx's own colors, the default
    geist      grays and teal, only colors from the Geist palette
    breadbin   light blue and lavender, like an 8-bit home computer
    dotmatrix  olive greens, like a handheld game screen
    beige      cream, brown, and olive, like a beige PC
  ```
- `fx theme show` (exit `0`):
  ```text
  theme     fx, the default
  shows     fx
  mode      dark
  terminal  unknown: nothing says whether it is light or dark, so fx shows dark colors
  ```
- `fx theme list --json` emits `{"kind":"theme_list","count":6,"capped":false,"themes":[...]}` with `source` in `reserved|shipped|file|mod`, `mode`, `about`, `file`, `mod`, `problem`, `current`.
- `fx theme --help` documents `list` (default, alias `ls`), `show`, `check <name|path>` (exits `1` when broken; unknown keys are warnings), and `schema` (draft 2020-12 JSON Schema, `$id: https://fx.sh/schemas/theme.json`).

### 1.3 `/copy` Interactive Target Picker (`[LIVE]`, `[CHANGED-VS-0.0.16]`)
- **Bare `/copy` + Enter** copies the full latest assistant reply directly and prints `* clipboard: Copied to clipboard.`.
- **Invalid target** (`/copy 1`) prints:
  ```text
  ✗ clipboard: Copy target not found. Type /copy followed by a space to see targets.
  ```
- **Typing `/copy ` (command + space)** after a reply containing prose, a `bash` fence, a `rust` fence, and a Markdown table opens the inline target column:
  ```text
  ┃ /copy 
  ────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
          all
          paragraph_here_is_a_command
          cmd_cargo_test_locked_all
          code_fn_hello_static_str
          table_columna_columnb
          paragraph_end_of_reply
  ────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
  auto · model-a
  ```
- Selecting `code_fn_hello_static_str` copies the raw unwrapped code block body (no triple-backtick fences!) to `pbcopy` and records `/copy code_fn_hello_static_str` in history.

### 1.4 `NO_COLOR=1` (`[LIVE]`, `[CHANGED-VS-0.0.16]`)
- Running `NO_COLOR=1 fx` at `40x120` and opening `/help` produced `.ansi` containing **only** `\x1b[0m` and `\x1b[1m` (reset and bold) — **zero** foreground/background color SGR codes (`30–37`, `38`, `48`, `90–97`) and zero OSC 10/11 escapes.

### 1.5 Kitty OSC 5522 Mode Enable on Non-Tmux PTY (`[LIVE]`, `[CHANGED-VS-0.0.16]`)
- Direct PTY startup probe observed `\x1b[?5522h` immediately after `\x1b[?2004h` on `v0.0.19` (absent in `v0.0.16`).
- **`[SOURCE-ONLY / 미조작]`:** Actual OSC 5522 image/text transfer packets (Ghostty/kitty unsolicited paste events and SSH clipboard reads) and Linux `xclip -o` fallback were not triggered under tmux (`?5522h` is withheld under `TMUX`); rules below come from `clipboard_protocol.zig@8f46e26e1`.

---

## 2. Exact Upstream Source Rules (`@8f46e26e1`)

### 2.1 Theme Model, 4 Shipped Themes, Schema & VS Code Auto-Detection
- **Values (`src/core/themes/themes.zig:100-156@8f46e26e1`):** `off | fx | light | dark | named(str)`. Reserved names match ASCII case-insensitively. Empty value = unset (`fx`). `light`/`dark` pin `fx_light`/`fx_dark` and lock terminal mode. `off` (`src/core/shared/theme.zig:210-266@8f46e26e1`) uses 16 ANSI colors with leading-zero padding (`\x1b[090m`, `\x1b[0090m`, ...) so every slot remains distinctly retintable.
- **4 Shipped Named Themes (`src/core/shared/theme.zig:1693-1698@8f46e26e1`):** `geist`, `breadbin`, `dotmatrix`, `beige` (each has `-dark.json` and `-light.json` under `src/core/shared/themes/`, 8 JSON files; `phosphor` was dropped in `f8aba6bdc`). None sets `background` or `colors.foreground`; all 8 define `type`, 39 `colors` slots, and 10 `syntax` slots.
- **JSON Schema (`src/core/themes/schema.zig:1-285`, `src/core/shared/theme.zig:908-963@8f46e26e1`):**
  - Top-level keys: `$schema`, `type` (`dark|light`, default `dark`), `name` (`minLength: 1`), `background` (`#RGB|#RRGGBB|#RRGGBBFF`, no alpha != `0xff`; sets terminal bg via OSC 11 and allows theme to render in either terminal mode), `colors` (40 slots: 37 style slots accepting `#hex` or `{fg?, bg?, bold?, italic?}` + 3 color-only slots `diff_added_marker`, `diff_removed_marker`, `foreground` rejecting `bg`/`bold:true`/`italic:true`), `syntax` (boolean or 10 slots: `keyword`, `string`, `number`, `comment`, `function`, `variable`, `operator`, `constant`, `type`, `punctuation`).
  - Unknown keys emit warnings (`.unknown_key`) and still load. Parser `Report` caps at `max_findings = 200`, evicting the last warning when a new error arrives (`theme.zig:1033-1071@8f46e26e1`).
  - Truecolor (`COLORTERM` contains `truecolor`/`24bit` or `TERM_PROGRAM != "Apple_Terminal"`, `theme_protocol.zig:84-93`) emits `38;2;r;g;b` / `48;2;r;g;b`; non-truecolor quantizes via `rgbToAnsi256` (`theme.zig:690-785,849-875@8f46e26e1`).
  - **VS Code themes (`theme.zig:1150-1163,1400-1614@8f46e26e1`):** auto-detected if `tokenColors` is an array or any `colors` key contains `.`; composites alpha over `editor.background` or black/white; maps 33 workbench keys, 3 markdown scopes, and 10 syntax scopes.
- **Discovery, Precedence, Safety & Live Watch (`src/core/themes/{source,catalog}.zig`, `src/core/app/app_theme_runtime.zig@8f46e26e1`):**
  - Config precedence: `FX_THEME` (trimmed, blank = unset) > `settings.json` `"theme"` (workspace override > global; NOT `.fx.json`) > default `fx`.
  - Source precedence: `~/.fx/themes/<name>.json` (follows symlinks) > enabled mods' `themes/<name>.json` (refuses symlinks, `FinalSymlinkPolicy.no_follow`) > shipped themes.
  - Name validation (`source.zig:708-719`): 1..=64 ASCII bytes `[A-Za-z0-9._-]`, not `.` or `..`.
  - Sibling variant swap (`source.zig:24-41,453-503`): when loaded `type != terminal_light`, tries `-dark`/`-light`/`_dark`/`_light` sibling in the **same directory only**; if missing and original has `background`, keeps original; else `.other_mode` fallback to `fx`.
  - File safety (`source.zig:408-446,767-795`, `theme.zig:898`): non-blocking open rejects FIFOs (`FXC-2627`), dirs, symlink loops; detects broken links; `max_theme_bytes = 1 MiB`; `max_files_per_folder = 500`.
  - Live watch (`app_theme_runtime.zig:19,55-143`): polls every `2_000 ms` on `settings.json` and active theme/sibling stat stamp; broken edit keeps active colors and warns once per stamp.

### 2.2 OSC 10/11, Mode 2031 Rearm, Lossless Retinting & `COLORFGBG`
- **OSC 10 / 11 (`src/ui/terminal/terminal.zig:15-50`, `src/ui/render_engine/terminal_diff.zig:865-908@8f46e26e1`):** emits `\x1b]10;#rrggbb\x1b\\` / `\x1b]11;#rrggbb\x1b\\` when set (suppressed under `NO_COLOR`) and resets via `\x1b]110\x1b\\` / `\x1b]111\x1b\\` on exit, signal, suspend, or leaving a background-setting theme.
- **Tmux echo guard (`src/ui/terminal/theme_monitor.zig:88-93,128-151@8f46e26e1`):** under `TMUX`, drops mode 2031 / `CSI ? 997` reports while `own_background == true` and re-queries when leaving a background-setting theme.
- **Distinct slot escapes & retint (`src/core/shared/theme.zig:346-496`, `src/core/shared/theme_retint.zig:1-140`, `src/ui/transcript/store.zig:3372-3427@8f46e26e1`):** `giveSlotsDistinctEscapes` pads repeated SGR color parameters with up to 2 leading zeros (`max_restorable_open_bytes = 24`) so single-pass longest-first `rewrite` retints all raw theme-owned rows, `assistant_turn`, **`assistant_table` cells** (`931f33a40`), pacer tail, and hidden subagents without ever mutating raw child command output; atomic rollback restores prior theme on error.
- **Child `COLORFGBG` (`theme.zig:548-583`, `child_env.zig:91-110@8f46e26e1`):** passes `0;15` (light) or `15;0` (dark) to child processes when detected or theme sets `background`, withholding guessed dark.

### 2.3 `NO_COLOR` & `TERM=dumb` (`src/core/shared/terminal_env.zig:1-123@8f46e26e1`)
- `NO_COLOR` disables color only when set AND non-empty (`""` keeps colors on).
- `TERM=dumb` refuses interactive TUI with exit `1` and stderr `"fx: TERM=dumb can't show the interactive session; use fx ask, or run fx in a terminal that supports cursor movement\n"` (`app_entry_runtime.zig:250-253@8f46e26e1`).
- Under `NO_COLOR`, interactive TUI stays up with `colors_enabled = false`: preserves emphasis (`bold`, `dim`, `italic`, `underline`, `reverse`, `strikethrough`), strips all color SGRs (including `38`/`48`/`58` semicolon and colon forms), suppresses OSC 10/11 and user-card bg fill, and notes `NO_COLOR` in `/theme`.

### 2.4 `/copy` Target Extraction & Staleness Guard (`src/core/app/copy_targets.zig:1-889`, `picker_state.zig:312-355`, `input_completion_runtime.zig:696-786@8f46e26e1`)
- Scans up to `max_copy_replies = 3` most recent non-empty assistant replies, newest first; emits `"all"` first (`replies[0]`).
- Caps: `max_targets = 1000`, `max_nesting = 16`, `max_name_len = 48`.
- Extracted kinds: `code` (fenced/indented), `cmd` (shell fence `sh|shell|bash|zsh|fish` OR prompted `$ ` transcript with POSIX/bash/zsh/ksh continuation lexer `ShellCommand` stripping `$ ` prompts and dropping command output), `table`, `list`, `quote`, `heading`, `footnote`, `definition`, `thematic_break`, `paragraph`.
- Naming: `<kind>` + up to 4 ASCII lowercase alphanumeric words joined by `_` (strictly `[a-z0-9_]` — zero control/escape bytes possible); collisions append `_2`, `_3`, ... with `suffix_group_len = 26`.
- Snapshot staleness: caches targets keyed by `(agent_ptr, reply_count, reply_lengths[3], Wyhash(reply)[3])`; if new replies arrive while picker is open, marks stale (`"copy targets changed or unavailable; edit to refresh"`) and blocks Enter on named/moved target until edited.

### 2.5 Clipboard Protocol (`src/ui/terminal/clipboard_protocol.zig:1-2547`, `src/core/hosts/native.zig:22-103,388-394@8f46e26e1`)
- **Writes:** `pbcopy` (macOS) / `xclip -selection clipboard` (Linux) with non-blocking deadline write + kill/reap on timeout. **Upstream has NO OSC 52 write and NO `wl-copy`.**
- **Reads (`Ctrl+V` / `/paste` / unsolicited kitty paste events):**
  - `clipboard_protocol.zig` implements **kitty OSC 5522 clipboard read & paste-event protocol** (`DECRQM ?5522$p`, `DECSET ?5522h` non-tmux, `OSC 5522;type=read;... ST`).
  - MIME priority on paste event: `text/plain;charset=utf-8` > `text/plain` > `image/png` (only when `image_allowed`, i.e., composer not acting as menu search).
  - Local macOS (non-SSH): off-loop `osascript` (5s timeout) -> falls back to `pbpaste` text on `.no_image`. Local Linux without paste events: `Ctrl+V` reads `xclip -selection clipboard -o` (treating `"target STRING not available"` as empty).
  - **Security bounds (`clipboard_protocol.zig:40-62,651-697,1174-1268@8f46e26e1`):** `max_packet_bytes = 8 KiB`, `max_paste_password_bytes = 128`, `max_paste_mime_list_bytes = 4096`, `mode_report_timeout_ms = 2_000`, `reply_timeout_ms = 60_000`, `transfer_idle_timeout_ms = 5_000`, `packet_idle_timeout_ms = 1_000`; `InputOwner.resync` drops stalled reply bytes with no timer so base64 garbage never leaks into the composer; `secureZero` wipes passwords, packets, request buffers, and text payloads on clear/free; trace status restricted to closed enum `{OK, DATA, DONE, EPERM, EBUSY, ENOSYS, unknown}`.

---

## 3. Current `xfx` State (`@2e84fe75`)

- `src/tui/theme.rs:39-125,159-682@2e84fe75`: Hardcoded 16-role 256-color `DARK`/`LIGHT` palette; `XFX_THEME` only accepts untrimmed `light`/`dark`; `Grid::retint_document` (`src/tui/grid.rs:793-870`) skips `DocumentRow::Table` (`src/tui/theme.rs:337-343`) and `Redraw` only stores `[dark, light]`.
- `src/markdown/theme.rs:14-166@2e84fe75`: Only 3 chrome + 7 syntax slots (missing `heading`, `quote`, `list_marker`, `rule`, `constant`, `type`, `punctuation`, `code_function_style`).
- `src/tui/pacer.rs:559-598` & `src/tui/check.rs:2865-2933,3145-3183@2e84fe75`: Wire allowlists reject `48;2;r;g;b`, 16-color SGR (`30..37`, `90..97`), OSC 10/11/110/111, and OSC 5522.
- `src/clipboard.rs:38-512` & `src/tui/router.rs:64-65,233@2e84fe75`: `/copy` has `has_args: false` and walks only 1 reply (`last_reply`); `copy_until` has no write deadline; no `pbpaste`/`xclip -o` text read; no OSC 5522 protocol.
- `src/cli.rs:29-38@2e84fe75`: No `theme` CLI subcommand, no `--no-color`, no `NO_COLOR`/`TERM=dumb` handling (`scripts/check-env-reads.py` does not yet register `NO_COLOR`, `TERM`, `SSH_CONNECTION`, `SSH_TTY`).

---

## 4. Proposed Disjoint Units

| Unit ID | Title | Owned `xfx` Files | Tags | Summary & Acceptance Criteria |
|---|---|---|---|---|
| **TC-1** | Theme Core, Schema, Shipped Palettes & Catalog Engine | `src/theme/*` (new, incl. 8 JSONs), `src/markdown/{theme,code_highlight,block_render,inline_render}.rs` | `S` | 40 color + 10 syntax slots; `off`/`fx`/4 shipped themes; native + VS Code parser (`max_findings=200`); draft 2020-12 schema; FIFO/symlink/1 MiB/500-file safety; single-pass retint. |
| **TC-2** | `NO_COLOR`, `TERM=dumb`, Terminal Env & Child `COLORFGBG` | `src/terminal_env.rs` (new), `src/env_exception.rs`, `scripts/check-env-reads.py`, `src/app.rs` (dumb gate), `src/tools/` (child `COLORFGBG`), `src/output.rs` | `S` | `NO_COLOR` (non-empty only) strips color SGRs/OSC 10-11/OSC 8; `TERM=dumb` refuses interactive TUI (exit 1); detected/theme `COLORFGBG` propagated to child tools; `check-env-reads.py` green. |
| **TC-3** | TUI Full-Theme Rendering, OSC 10/11, Allowlists & Table Retint | `src/tui/{theme,pacer,check,grid,frame,term,toolgroup,transcript,mod,probe}.rs` | `S` | Full `Theme`-backed palette; widen `pacer`/`check` allowlists strictly for `48;2`, 16-color, OSC 10/11/110/111; async-signal-safe `110`/`111` restore; tmux echo guard; retint `DocumentRow::Table` & semantic/tool rows in active theme. |
| **TC-4** | `/theme` Command, Arg Picker, Settings Key & Live 2s Watch | `src/config.rs`, `src/config/layer_json.rs`, `src/interactive.rs`, `src/tui/{router,picker,shell,help_menu}.rs`, `docs/parity.md` | | `theme` setting key + trimmed `XFX_THEME`; `/theme ` inline argument picker (5 rows + `more`, ` · current`); bare notice; 2s file/settings watch; atomic rollback on retint error. |
| **TC-5** | `xfx theme [list\|show\|check\|schema]` CLI | `src/cli_theme.rs` (new), `src/cli.rs`, `src/app.rs`, `src/output.rs`, `docs/parity.md` | | Text + JSON contracts, typo suggestions (`did you mean`), exit `0` (`loads|shipped|reserved`) vs `1` (`broken|missing`), `check-no-stubs.sh` green. |
| **TC-6** | `/copy` Target Extraction (`copy_targets`) & Clipboard Text Read | `src/copy_targets.rs` (new), `src/clipboard.rs`, `src/tui/worker.rs` | `S` | Scans 3 recent replies; extracts `all`/`cmd`/`code`/`table`/`list`/`quote`/`heading`/`footnote`/`definition`/`thematic_break`/`paragraph` with POSIX/bash/zsh/ksh `$ ` lexer; `[a-z0-9_]` 48-char labels (zero escapes); 1000-target/16-depth caps; 5s copy write deadline + `pbpaste`/`xclip -o` read. |
| **TC-7** | `/copy` Interactive Picker & Staleness Guard | `src/tui/copy_picker.rs` (new), `src/interactive.rs`, `src/tui/{router,shell,frame}.rs` | | `/copy ` inline picker with fuzzy filter & exact-match auto-select; snapshot `(count, lengths, hashes)` staleness guard (`"copy targets changed or unavailable; edit to refresh"`); updated `/copy` error notice. |
| **TC-8** | Kitty OSC 5522 Clipboard Read & Paste-Event Protocol | `src/tui/clipboard_protocol.rs` (new), `src/tui/{input,term,check,shell,clipboard_image}.rs` | `S` | `?5522h` non-tmux, `DECRQM ?5522$p`, unsolicited paste events, MIME priority, SSH/Linux `Ctrl+V` text fallback, 8 KiB packet / 128 B pw / 4 KiB MIME caps, timerless `InputOwner::Resync`, `secureZero` wiping, `EPERM` auto-disable. |

---

## 5. Harness Needs & Open Decisions

- **Harness needs:**
  1. Profile-mapped theme seeding (`themefile`/`rethemefile`) and env (`FX_THEME` vs `XFX_THEME`) in `scripts/fxcap/capture.sh`.
  2. Fake `pbpaste` (and `xclip -o`) shim in `capture.sh` to verify `Ctrl+V` text fallback when clipboard holds no image.
  3. Non-tmux PTY integration tests in `tests/tui.rs` for OSC 5522 packet framing/stalls/resync and OSC 10/11 non-tmux background emission.
- **Decision gates (`D`):**
  - **D-TC1 (Identity isolation):** Keep `~/.xfx/themes` + `XFX_THEME` (recommended, preserves `tests/isolation.rs`) vs also reading `~/.fx/themes` / `FX_THEME`.
  - **D-TC2 (Reserved theme name `"fx"` vs `"xfx"`):** Keep `"fx"` as the reserved default value (recommended for shared settings & parity with `fx`) vs rename to `"xfx"`.
  - **D-TC3 (Clipboard write backends):** Keep strict upstream parity (`pbcopy`/`xclip` + OSC 5522 read/paste, recommended) vs adding optional `wl-copy` / OSC 52 write.
