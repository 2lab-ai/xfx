---
title: Phase 6 research -- ci-core.txt live sweep delta (fx v0.0.16 vs fx v0.0.19)
type: research
tags: [xfx, tui, fx-parity, phase6, sweep-delta]
---

# Live `ci-core.txt` Sweep Delta: `fx v0.0.16` vs `fx v0.0.19`

Date: 2026-12-09
Method: Executed all 10 scenarios listed in `scripts/fxcap/ci-core.txt` through `scripts/fxcap/capture.sh` at `40x120` under `suite-lock.sh` (`--jobs 2`) against both `fx v0.0.16` (`481104fd`, sha256 `8e6cda2e...`) and `fx v0.0.19` (`8f46e26e1`, sha256 `b2befaab...`), sharing the same `FXCAP_RUN` per scenario so workspace/scratch paths matched byte-for-byte. Every run verified oracle sha256 and sound-chime guards before and after exit.

---

## 1. Scoreboard Summary (`[LIVE]`)

| Metric | Count | Notes |
|---|---:|---|
| Core scenarios (`scripts/fxcap/ci-core.txt`) | **10** | 100% ran cleanly on both binaries (`rc=0`, 0 errors, 0 timeouts) |
| Total snap pairs compared | **53** | |
| Identical (text + ANSI outside row-1 banner & clocks) | **32** | Across `startup` (1), `composer-wrap` (11), `h1-resize` (3), plus unchanged snaps in `streaming` (1), `statusline-turn` (1), `question` (2), `allowlist-remember` (6), `model-column` (4), `quit` (3) |
| Text normalized-identical, **ANSI-only changed** (outside banner) | **8** | `question` (7 snaps), `model-column` (`space`, 1 snap) |
| **Text changed** (outside banner & wall clocks) | **13** | `streaming` (1), `statusline-turn` (2), `allowlist-remember` (1), `model-column` (3), `settings-scrollback` (5), `quit` (1) |
| Failed / Timeout / Missing | **0** | All 10/10 exited `0` on both `v0.0.16` and `v0.0.19` |

---

## 2. Per-Scenario Breakdown (`[LIVE]`)

| Scenario | Snaps | Same (Txt+ANSI) | ANSI-Only Diff | Text Changed | Root Cause Group(s) |
|---|---:|---:|---:|---:|---|
| `startup` | 1 | 1 | 0 | 0 | *(Note: tmux pane starts on row 1; see §4 for PTY row-12 scrollback proof)* |
| `composer-wrap` | 11 | 11 | 0 | 0 | Identical |
| `h1-resize` | 3 | 3 | 0 | 0 | Identical |
| `streaming` | 2 | 1 | 0 | **1** (`mid`) | **RC-1**: Word-by-word immediate streaming pacer (`v0.0.18`) |
| `statusline-turn` | 3 | 1 | 0 | **2** (`after-turn`, `all-on`) | **RC-2**: Scope naming `user` -> `global` |
| `question` | 9 | 2 | **7** (`q1*`, `q2`) | 0 | **RC-3**: Question Markdown rendering & non-bold selected option styling |
| `allowlist-remember` | 7 | 6 | 0 | **1** (`refusals`) | **RC-4**: Warning notice glyph `!` -> `⚠` |
| `model-column` | 8 | 4 | **1** (`space`) | **3** (`effort-down`, `gpt-enter`, `menu-enter`) | **RC-5**: Model picker pre-selects active model + `⚡︎` Fast indicator omitted when Fast mode is off |
| `settings-scrollback` | 5 | 0 | 0 | **5** (all) | **RC-6**: `startup_scrollback` setting & `/settings` args removed (`v0.0.19` breaking change) |
| `quit` | 4 | 3 | 0 | **1** (`quit`) | **RC-7**: Two-line exit resume command (`Resume this session with:\nfx --resume <id>`) |

---

## 3. Root Causes of Every Core Delta (`[LIVE]` Evidence)

### RC-1: Word-by-Word Streaming Formatting (`streaming` / `mid`, 1 snap)
- **v0.0.16:** At the `mid` snap while the gateway stream is in flight, no response lines have flushed yet; row 5 shows only `~ Generating (<s>) (↑4 ↓61)`.
- **v0.0.19:** Words render formatted immediately as they arrive — rows 5–6 already show `  MARKER-HEAD word0 word1 ... word26` above row 8 `~ Generating (<s>) (↑4 ↓61)`.
- **Owner cluster:** Cluster 3 (`transcript-tables-and-questions`, `pacer.zig` + `assistant_presentation.zig` provisional partial-line formatting).

### RC-2: Settings Scope Rename `user` -> `global` (`statusline-turn` / `after-turn`, `all-on`, 2 snaps)
- **v0.0.16:** `* statusline: saved to user settings (scope=user)`
- **v0.0.19:** `* statusline: saved to global settings (scope=global)`
- **Owner cluster:** Cluster 5 (`cli-config-and-tensions`, unified `global`/`workspace` scope naming across `/statusline`, `/allowlist`, `fx mcp`).

### RC-3: Question Panel Styling (`question` / `q1`, `q1-down`, `q1-down3`, `q1-down4`, `q1-back`, `q1-tab`, `q2`, 7 ANSI-only snaps)
- **v0.0.16:**
  - Row 6 (question title): `\x1b[39m  \x1b[1mWhich database should I use?`
  - Row 7 (blank): `\x1b[0m`
  - Row 8 (selected choice): `\x1b[1m\x1b[38;5;255m    1) Postgres\x1b[0m  ...` (**bold** + 255)
- **v0.0.19:**
  - Row 6 (question title): `\x1b[1m\x1b[39m  Which database should I use?` (bold opens before 2-space indent, rendered via `markdown_document.zig`)
  - Row 7 (blank): empty (no stray SGR reset)
  - Row 8 (selected choice): `\x1b[38;5;255m    1) Postgres\x1b[0m  ...` (**non-bold** 255)
- **Owner cluster:** Cluster 3 (`transcript-tables-and-questions`, `question_ui.zig` + `markdown_document.zig`).

### RC-4: Warning Notice Prefix Glyph `!` -> `⚠` (`allowlist-remember` / `refusals`, 1 snap)
- **v0.0.16:** `! permissions: saved-session permission rule not found`
- **v0.0.19:** `⚠ permissions: saved-session permission rule not found`
- **Note:** This glyph change was not called out in the changelog and was caught directly by the live core sweep. Warning notices across the TUI (permission refusals, retry banners like `⚠ Gateway error · retrying in 1s (try 2)`, wait cards) now use `⚠` consistently.
- **Owner cluster:** Cluster 3 (`transcript-tables-and-questions` / notice glyph owner).

### RC-5: Model Inline Column Selection & Fast Mode Indicator (`model-column` / `space`, `gpt-enter`, `effort-down`, `menu-enter`, 4 snaps)
- **Active-model pre-selection (`space`, ANSI diff on rows 5 & 7):**
  - **v0.0.16:** Highlighted row 5 (`openai/gpt-6-astra`, index 0) as the initial selection when typing `/model `.
  - **v0.0.19:** Highlights row 7 (`fake/model-a`, the **currently active model**) as the initial selection.
- **Fast indicator `· ⚡︎` (`gpt-enter`, `effort-down`, `menu-enter`):**
  - **v0.0.16:** Status bar displayed `auto · gpt-6-astra · ⚡︎`, `auto · gpt-6-astra · low · ⚡︎`, and `auto · opus 5 · ⚡︎` whenever the selected model offered priority/fast tier.
  - **v0.0.19:** Status bar displays `auto · gpt-6-astra`, `auto · gpt-6-astra · low`, and `auto · opus 5` — `· ⚡︎` is no longer appended when Fast mode is not active.
- **Owner cluster:** Cluster 2 (`menus-pickers-and-input`, `model_menu_presentation.zig` + status bar model badge).

### RC-6: `startup_scrollback` Setting & `/settings` Subcommand Removed (`settings-scrollback` / all 5 snaps)
- **v0.0.16:** `/settings` filter `startup` showed `Settings 1` (`Startup scrollback    off  on`), toggling emitted `* settings: startup_scrollback: off (applies on next launch)`, and `/settings startup-scrollback maybe` printed `✗ usage: /settings [startup-scrollback [on|off]]`.
- **v0.0.19:** Filter `startup` shows `Settings 0` / `No settings found.`; `/settings startup-scrollback ...` prints `✗ usage: /settings`.
- **Harness impact:** `settings-scrollback` in `scripts/fxcap/ci-core.txt` is now testing a **removed feature**. During Wave 0 (`REPIN-V0.0.19`), replace or re-scope `settings-scrollback` in `ci-core.txt` (e.g., to a still-valid `/settings` toggle row such as `collapse` or `titles`, plus a dedicated negative check that `startup-scrollback` returns `✗ usage: /settings`).
- **Owner cluster:** Wave 0 (`REPIN-V0.0.19`) + Cluster 3 / Cluster 5 (`startup_scrollback` retirement).

### RC-7: Exit Resume Command on Its Own Line (`quit` / `quit`, 1 snap)
- **v0.0.16:**
  ```text
  Continue session with: fx --resume <id>
  ```
- **v0.0.19:**
  ```text
  Resume this session with:
  fx --resume <id>
  ```
- **Owner cluster:** Cluster 5 (`cli-config-and-tensions`, `render.zig:948-956@8f46e26e1`) + Wave 0 `parity-ledger.toml` normalization check.

---

## 4. Direct PTY Startup Proof (`startup` Row-12 Behavior, `[LIVE]`)

Because `capture.sh` launches in a fresh tmux pane with the cursor already at row 1, `startup` looked identical in tmux. Driving both binaries directly on a 30x100 PTY answering `CSI 6n` (cursor position query) with `\x1b[12;1R` (simulating 11 lines of prior shell output above `fx`) revealed three live byte-level differences:

1. **Startup blank lines removed (`[CHANGED-VS-0.0.16]`):**
   - `v0.0.16` jumped to row 30 and emitted 11 `\r\n` sequences (`\x1b[30;1H\r\n...\r\n`), cleared rows 1..11 (`\x1b[1;1H\x1b[2K...`), and drew at row 1.
   - `v0.0.19` emits **zero** `\r\n` scrollback pushes and begins drawing directly at row 12 (`\x1b[12;1H\x1b[2K`), leaving rows 1..11 of shell output intact above `fx`.
2. **Kitty clipboard paste-event mode enabled (`[CHANGED-VS-0.0.16]`):**
   - `v0.0.19` enables `\x1b[?5522h` right after `\x1b[?2004h` on non-tmux terminals (`clipboard_protocol.zig`).
3. **Window title escape changed (`[CHANGED-VS-0.0.16]`):**
   - `v0.0.16`: `\x1b]2;fx v0.0.16 | <dir>\x07` (OSC 2 + BEL)
   - `v0.0.19`: `\x1b]0;fx v0.0.19 | <dir>\x1b\\` (OSC 0 + ST)

---

## 5. Additional Repo-Wide Scenario Impact Observed for Wave 0 Repin

Beyond `ci-core.txt`, static scan of `scripts/fxcap/scenarios/` against `v0.0.19` breaking changes identified **29 scenarios** requiring Wave 0 migration:
- **18 scenarios** using `fx: relaunch --resume-last` -> migrate to `fx: relaunch --resume last` (v0.0.17 removed `--resume-last`, exit 2).
- **4 scenarios** (`allowlist.cap`, `allowlist2.cap`, `allowlist3.cap`, `p5-slash-arg-skills.cap`) using `/allowlist user|local` -> migrate to `global|workspace`.
- **3 scenarios** (`alias.cap`, `p5-panels-slash.cap`, `p5-panels-sweep-a.cap`) testing `/alias`.
- **2 scenarios** (`provider.cap`, `p5-effort-fork-slash-rank.cap`) testing `/setup`.
- **2 scenarios** (`settings-scrollback.cap`, `settings.cap`) testing `startup_scrollback`.
- Plus `trace*.cap` (`reports` verb globs `*-trace-*.md`, while `v0.0.19` writes `fx-trace-*.jsonl` — confirmed `[LIVE]` via `probe-tools-transcript`: `<scratch___>/fxtmp/fx-trace-2026-12-09-040311-354f78d0b9b5.jsonl`).
