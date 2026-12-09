---
title: Phase 6 research -- menus, pickers, and input (fx v0.0.16 -> fx v0.0.19)
type: research
tags: [xfx, tui, fx-parity, phase6, menus, pickers, input]
---

# Cluster 2 Research: Menus, Pickers, Shortcuts & Input

Date: 2026-12-09
Upstream range: `fx v0.0.16` (`481104fd`) -> `fx v0.0.19` (`8f46e26e1`)
Current `xfx` baseline: `2e84fe75`

---

## 1. `[LIVE]` Screen Observations (`fx v0.0.19` at `40x120`)

### 1.1 `menu_frame.zig` Slash Popup & Ordered-Subsequence Fuzzy Matching (`[LIVE]`, `[CHANGED-VS-0.0.16]`)
- Typing `/` opens the redesigned `menu_frame` popup: lowercase `commands` header (no count, no `type to filter`, no `1–6`), 5 visible command rows, and a dim `  ↓ 39 more` overflow line.
- Typing `/mdl` matches `/model` immediately via ordered-subsequence fuzzy matching:
  ```text
  ┃ /mdl
  ────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
  commands

    /model      choose what model and reasoning effort to use      Model
  ────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
  ↑↓ navigate     enter use     esc close
  ```

### 1.2 `/effort` Type-to-Filter & `Ctrl+T` Effort Cycle (`[LIVE]`, `[CHANGED-VS-0.0.16]`)
- Opening `/effort` on `anthropic/claude-opus-5` shows `Effort 5  anthropic/claude-opus-5` (`default  current`, `low`, `medium`, `high`, `max`). Typing `hi` filters in place to:
  ```text
  ┃ hi
  ────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
  Effort 1  anthropic/claude-opus-5

    high
  ────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
  ↑↓ navigate     enter use     esc close
  ```
- Pressing `Ctrl+T` on the composer cycles effort without opening a menu or emitting a transcript notice: `auto · opus 5` -> `auto · opus 5 · low` -> `auto · opus 5 · medium` (keeping draft intact).

### 1.3 `/usage` Live Search (`[LIVE]`, `[CHANGED-VS-0.0.16]`)
- With gateway usage rows loaded (`Usage 3  today  7d  [month]  API key (AI_GATEWAY_API_KEY) · updated just now`), typing `opus` directly in the composer filters the model table live to `Usage 1` (`anthropic/claude-opus-5`) while preserving the `today`/`7d`/`month` period summary above. Footer hint updated to `ctrl+r refresh` (replacing bare `r`).

### 1.4 `/model` Picker, Fast Labels, GPT Ordering & `/credits` (`[LIVE]`, `[CHANGED-VS-0.0.16]`)
- With a mixed catalog (`gpt-5.1`, `gpt-5.4`, `gpt-6-astra`, `claude-opus-5`, `claude-opus-5-fast`, `grok-4.7-fast`, `fake/model-a`), `/model` renders:
  ```text
  models   < All >

    openai/gpt-6-astra             Fast mode
    anthropic/claude-opus-5-fast   Fast
    anthropic/claude-opus-5        Fast mode
    fake/model-a
    openai/gpt-5.4
    xai/grok-4.7-fast              Fast
    openai/gpt-5.1
  ```
  - Newer GPT versions (`gpt-6-astra` > `gpt-5.4` > `gpt-5.1`) sort ahead of older ones.
  - Intrinsic `-fast` models display `Fast`, while toggleable Fast mode displays `Fast mode` and Ultrafast displays `Ultrafast mode` (renamed from `Ultra`).
  - `/model ` inline column pre-selects the currently active model (`fake/model-a`), and selecting a model with Fast mode off no longer shows `· ⚡︎` in the status bar (`ci-core.txt` `model-column` delta).
- `/credits` prints `* credits: balance=42.17`, `  used=7.83`, `  plan=pro`.

### 1.5 `Esc`, `Ctrl+C`, `Ctrl+D` Menu Dismissal & Personal Shortcuts (`[LIVE]`, `[CHANGED-VS-0.0.16]`)
- Pressing `Ctrl+C` while `/effort` is open closes `/effort` without exiting or arming Ctrl+C exit; pressing `Ctrl+D` while `/model` is open closes `/model` without exiting.
- Seeding `{"shortcuts":{"ctrl+f":"/fast"}}` and pressing `Ctrl+F` dispatches `/fast` directly (`* fast: This model does not come with a fast mode.`).

### 1.6 Wait-for-Arg Commands, Backslash Continuation & Approval Paste Safety (`[LIVE]`, `[CHANGED-VS-0.0.16]`)
- Picking `/rename`, `/image`, or `/shell` from the slash popup inserts `/rename `, `/image `, or `/shell ` into the composer and waits for an argument instead of running bare.
- Typing `line one \` + `Enter` + `line two` continues cleanly onto line 2 without submitting.
- While an approval card (`Permission needed · Choose one`) is open, bracketed-pasting `y\n` leaves the approval card completely untouched (does not answer or confirm); pressing `Esc` cancels cleanly.

### 1.7 `[SOURCE-ONLY / 미조작]` Boundaries
- **Kitty CSI u / modifyOtherKeys raw sequences** (`Ctrl+Backspace` `\x1b[127;5u`/`\x1b[27;5;127~`, `Cmd+Backspace` `\x1b[127;9u`, Super/Shift personal shortcut chords) — tmux alters or drops several CSI u modifier sequences; verified from `escape_parser.zig@8f46e26e1` and require raw PTY / unit tests.
- **Ghostty/kitty DEC mode 5522 (`Cmd+V` screenshot)** — disabled inside tmux (`clipboard_protocol.zig:48-50@8f46e26e1`), owned by Cluster 1 (`TC-8`).
- **Live Vercel Token Pass catalog grouping & `/credits` Token Pass fields** (`token_pass: true`, `fast_variant_of`, `total_used`, `token_pass.{remaining,resets_at}`) — require custom gateway fixtures (no live cloud OAuth in research).
- **Sign-in prompt paste safety (`auth_picker` / `auth_code`)** — `/login` UI is deferred in `xfx@2e84fe75` (`src/tui/provider_picker.rs:6-10`).

---

## 2. Exact Upstream Source Rules (`@8f46e26e1`)

### 2.1 Shared `menu_frame.zig` & Adoption Matrix (`src/ui/footer/menu_frame.zig:1-555@8f46e26e1`)
- Constants: `max_columns = 4`, `row_indent = 2`, `widest_column_gap = 6`, `narrowest_column_gap = 2`, `min_flex_width = 16`, `header_rows = 2`, `tab_gap = "   "`.
- Reserves 1 trailing cell (`width -| 1`); drops header when `row_budget <= 2`; bottom row shows dim `↓ N more` when `hidden_below > 0`.
- Title row renders dim `title` (no count, no range) + optional `selected_completion_style` `"< {tab} >"`.
- Full-catalog column measurement (`measureColumns` `:114-124`, `fitColumns` `:253-276`): measures EVERY item so columns never jump while scrolling; narrows by shrinking gap `6 -> 2`, dropping trailing column when flex drops below `16`, then clipping flex.
- **Adoption across the 11 menus:**
  - **Full `menu_frame.Spec`:** Slash popup (`picker_presentation.zig:857-879,1400-1436`), Skills menu (`skills_menu_presentation.zig:15-131`, `Tab` skips empty sources).
  - **Partial `menu_frame` (`composeTitleRow` / `composeMessageRow`):** Model menu (`model_menu_presentation.zig:174-247,528`, keeping fixed full-catalog height & aligned `FactColumns`), MCP menu (`mcp_host_menu_presentation.zig:364,568,616`).
  - **Custom (unchanged frame, composer-sourced query):** `/effort` (`Effort N  <model>`), `/usage` (`Usage N  [today] 7d month`), `/settings` (`Settings 15` with `[All]` tabs; zero-width guard; Model sub-list owns composer search + `Tab` provider filter), `/help` (`Commands 44`), `/resume` (`Sessions N`, title capped at 60 cols), `/fork` (adds confirmation prompt), `/agents` (`Agents N`).
- **Unified composer-sourced search (PR #4921, `e05880e03`):** Menus read live composer text directly instead of maintaining stale 256-byte cached query copies.

### 2.2 Ordered-Subsequence Fuzzy Matching (`src/core/shared/fuzzy_match.zig:1-527@8f46e26e1`)
- **R1 Tiers (`:18-35`):** `exact > prefix > substring > words > fuzzy` (`isAsTyped()` = `>= substring`).
- **R2–R12 rules:**
  - Trims `" \t\r\n"`; empty trimmed query -> `Match { tier: .exact, field: 0 }`.
  - `.name` vs `.text` fields: `.text` NEVER matches `.exact`, `.prefix`, or `.fuzzy` — ONLY `.substring` or multi-word `.words` as typed.
  - `max_fuzzy_chars = 64` (`:40,77-92`): queries > 64 chars match ONLY via R3 (as typed).
  - R5 Fuzzy (`containsWordStartSubsequence`, `:293-320`): `.name` only; first word char anchored at a field word start (R9 `:198-203`: index 0, after separator, or digit<->non-digit boundary, e.g., `gpt4o` -> `gpt-4o`).
  - R8 Character model (`:161-188`): ASCII alnum = ASCII case-folded word char; other ASCII = separator; non-ASCII UTF-8 bytes = exact byte equality (no Unicode case fold). No highlight spans.
- **Two strategies:**
  - **`Ranking` (R10, `:384-466`):** sorts by `(tier desc, field asc, base_order asc)` — used by `/model`, `/model <q>`, slash `/` popup, `/skills`, `$` skill menu.
  - **`Filter` (R11, `:473-512`):** preserves base order; drops `.words`/`.fuzzy` whenever ANY item matches `isAsTyped()` — used by `/resume`, `/mcp`, `/help`, `/settings`, `/effort`, `/effort `, `/usage`, runtime arg lists, provider picker.
  - Excluded (keep own matchers): `@` file picker, ghost completions, fixed enum arg lists.

### 2.3 Model Picker, Fast Variants, GPT Ordering, Token Pass & `/credits`
- **Speed labels & `FactColumns` (`model_capabilities.zig:188`, `model_menu_presentation.zig:298-520@8f46e26e1`):** `intrinsic_fast` (`endsWith("-fast")`) -> `"Fast"`, `supports_fast_mode` -> `"Fast mode"`, `supports_ultrafast_mode` -> `"Ultrafast mode"`. `offersFastMode` suppresses `"Fast mode"` on Token Pass team models (`token_pass.zig:104-106`). `FactColumns` aligns `[Token Pass] | [context] | [output] | [speed]` (`fact_gap = 3`, `min_id_width = 20`, right-to-left drop on narrow terminals).
- **Folding fast variants (`gateway.zig:3540,3585-3589`, `model_catalog.zig:493-499,687@8f46e26e1`):** Parses `"fast_variant_of"`; hides variant from picker when its base model exists in catalog with `supports_fast_mode == true` while keeping it resolvable for existing sessions.
- **GPT & tier ordering (`ascii_case.zig:28-72`, `model_catalog.zig:501-614@8f46e26e1`):** `hasWordIgnoreCase` prevents `"mini"` matching `"gemini"`/`"minimax"`; `hasMajorVersionAtLeast("gpt-", 5)` and `("grok-", 4)` place GPT-5/GPT-6+ in tier 0; Gemini 4 lineup ordered `neon`, `carbon`, `hydrogen`.
- **Token Pass (`gateway.zig:3563`, `model_menu_presentation.zig:95-169,577-585@8f46e26e1`):** Parses `"token_pass": true`; sorts Token Pass models first under bold `"Token Pass"` / `"Other models"` headings on empty query (or `"Token Pass"` fact column when searching).
- **`/credits` (`gateway.zig:1050-1130`, `output_contracts.zig:4640-4790@8f46e26e1`):** Reads `"total_used"` first (fallback `"used"`), parses `"token_pass": {"remaining", "resets_at"}` (validated & terminal-safe), renders `token_pass_remaining=` and `token_pass_resets_at=`.

### 2.4 Shortcuts, `Ctrl+T`, Menu Dismissal, Editing & Paste Framing
- **Personal shortcuts (`src/core/shortcuts/{chord,shortcut_map,check}.zig`, `command_router.zig:62-87`, `personal_shortcut_runtime.zig:150-173@8f46e26e1`):**
  - Profile-only top-level `~/.fx/settings.json` `"shortcuts"` (ignored in `.fx.json`); stat-stamp reloaded at turn end (retaining prior map + warning on invalid edit).
  - Canonical chord order `ctrl+alt+shift+super+key`; **9 reserved keys refused**: `ctrl+c`, `ctrl+d`, `ctrl+g`, `ctrl+o`, `ctrl+p`, `ctrl+t`, `ctrl+x`, `ctrl+enter`, `alt+enter`.
  - Strict command security allowlist (`command_router.zig:62-87`): `.run_now` (`/fast`, `/version`, `/status`, `/stats`, `/usage`, `/help`, `/effort <arg>`, `/ultrafast [|status|on|off]`), `.open_catalog` (bare `/model`), `.preview` (empty composer only), `.refuse` (all dangerous/state-changing commands: `/permissions`, `/allowlist`, `/settings`, `/shell`, `/launch`, `/workspace`, `/mcp`, `/skills`, `/login`, `/provider`, `/quit`, `/reset`).
  - Model presets require exact 4 fields (`provider`, `model`, `effort`, `fast_mode`) and exact catalog/capability match (`check.zig:7-31`).
- **`Ctrl+T` (`escape_parser.zig:273`, `session_commands.zig:1226-1247@8f46e26e1`):** Cycles declared effort levels in catalog order (wrapping to lowest), persists preference, updates status bar silently, preserves draft; emits notice when model lacks levels or catalog is still loading; blocked over modals/pickers.
- **`Esc`/`Ctrl+C`/`Ctrl+D` menu dismissal (`app_input_runtime.zig:2174-2318,4169-4216@8f46e26e1`):** Closes any open menu (`/mcp`, `/help`, `/settings`, `/model`, `/skills`, `/resume`, `/effort`, `/usage`, `Ctrl+P`), restores stashed draft **including pending image tokens** (`fcf66c084`), and disarms Ctrl+C exit. `/usage` clears non-empty search first (preserving selection/detail) before closing on second press; `Ctrl+D` deletes forward when search query is non-empty.
- **Word & cross-line delete (`escape_parser.zig:261-262`, `composer_kill_ring.zig:147-153`, `question_prompt.zig:559-567`, `approval_amendment.zig:134-142@8f46e26e1`):** `Ctrl+Backspace` (`keycode == 127 && (mods & (alt|ctrl)) != 0`, after Super check) -> `.delete_word_left`; `Cmd+Backspace`/`Ctrl+U` at `cursor == line_start && line_start > 0` deletes preceding `\n` across all 3 editors.
- **Wait-for-arg & backslash continuation (`commands.zig:987,995,1019`, `command_lex.zig:189-225@8f46e26e1`):** `/rename`, `/image` (`/img`), `/shell` set `requires_args = true`; slash menu stops listing skills once a known command + space is typed. Shell/arg lexer elides `\` + `\n` outside single quotes.
- **Paste safety (`paste_framing.zig:9-120`, `input_paste_runtime.zig:148-215,375-560@8f46e26e1`):** Explicit `Owner` (`none`, `composer`, `decision_prompt`, `question_freeform`, `approval_amendment`, `auth_code`, `auth_picker`), `paste_stall_ms = 1000` drop-whole timeout, multi-block `\x1b[201~\x1b[200~` continuation, `secureZero` on secret buffers.

---

## 3. Current `xfx` State (`@2e84fe75`)

- No `menu_frame` module; all menus still render v0.0.16 headers with counts/ranges and cache their own `query: String`.
- `src/tui/model_search.rs` is v0.0.16 model-only (`Substring > Words > Fuzzy`, no `Exact`/`Prefix`, no `.name`/`.text`, no 64-char cap, unused by slash/skills/help/settings/resume/effort/usage/mcp).
- `src/provider/model.rs:48-67,570-600` hardcodes `"gpt-5"`/`"grok-4"` substring checks (missing `hasWordIgnoreCase` and `hasMajorVersionAtLeast`), lacks `fast_variant_of` & `token_pass`; `src/tui/model_menu.rs` labels `fast_mode` as `"Fast"` and `ultrafast` as `"Ultra"`; `src/credits.rs:70-123` ignores `"total_used"` and `"token_pass"`.
- `src/tui/effort_menu.rs` has no type-to-filter; `src/tui/usage_menu.rs` is modal (swallows typing, uses `'r'` instead of `Ctrl+R`).
- `src/tui/input.rs:1558,2156` leaves `Ctrl+T` unbound and checks only `ALT` (not `ALT | CTRL`) for `127`; `src/tui/editor.rs:552` & `src/tui/freeform.rs:158` stop `KillToStart` at `line_start()`; `src/mcp/command.rs:483` lacks `\`+`\n` elision.
- `src/tui/shell.rs:8650,13491-13574` intercepts `Ctrl+C`/`Ctrl+D` only for `model_draft` (not `/help`, `/settings`, `/model`, `/skills`, `/resume`, `/effort`, `/usage`) and lacks unified draft+image restore.
- `src/tui/paste.rs` drops paste on non-drafting approval/question already, but lacks `1000 ms` stall expiry, multi-block `\x1b[201~\x1b[200~` continuation, and explicit `PasteOwner` (`AuthCode`/`AuthPicker`).
- Personal `shortcuts.*` does not exist anywhere in `xfx`.

---

## 4. Proposed Disjoint Units

*(Note: OSC 5522 `clipboard_protocol` & `pbpaste`/`xclip -o` text read are owned by Cluster 1 units `TC-6` and `TC-8` so file ownership never collides.)*

| Unit ID | Title | Owned `xfx` Files | Tags | Acceptance Criteria |
|---|---|---|---|---|
| **M2-1** | Unified Fuzzy Matching Engine (`fuzzy_match`) | `src/tui/fuzzy_match.rs` (new), `src/tui/model_search.rs` | | Full R1–R12 spec (`exact > prefix > substring > words > fuzzy`, `.name`/`.text`, 64-char cap, digit<->non-digit word starts, `Ranking` & `Filter`) with full upstream test corpus (`/mdl` -> `/model`). |
| **M2-2** | Shared `menu_frame` & Catalog Menus Migration | `src/tui/menu_frame.rs` (new), `src/tui/{picker,skills_menu,mcp_menu,help_menu,settings,session_picker,fork_menu}.rs` | | `menu_frame` adopted by Slash (`commands` + `↓ N more`) & Skills (`skills` + `< tab >`, skipping empty tabs); MCP title/message rows; live `&str` queries (no cached `query`); `fuzzy_match` across all 7 menus; `startup_scrollback` removed from `settings.rs`; zero-width guards; fork confirmation. |
| **M2-3** | Model Catalog Ordering, Fast Labels, Token Pass & `/credits` | `src/provider/{model,effort}.rs`, `src/credits.rs`, `src/tui/{model_menu,model_column}.rs` | | `has_major_version_at_least`, `has_word_ignore_case`, `fast_variant_of` folding, `token_pass` grouping & headings, `Fast` vs `Fast mode` vs `Ultrafast mode`, aligned `FactColumns`, fixed catalog height, active-model pre-selection in `/model `, `· ⚡︎` omitted when Fast off, `/credits` `total_used` + `token_pass`. |
| **M2-4** | `/effort` Type-to-Filter & `/usage` Composer Search | `src/tui/{effort_menu,usage_menu}.rs` | | Shared `fuzzy_match::Filter` on `/effort` & `/effort ` (`no matching levels`); live composer search on `/usage` (`Usage N`, `ctrl+r refresh`, `preserveSelectionAfterQueryClear`). |
| **M2-5** | Input Editing, Wait-for-Arg, Lexer Continuation & Paste Framing | `src/tui/{input,editor,freeform,paste,approval_amendment,approval,approval_view,approval_screen}.rs`, `src/mcp/command.rs`, `src/tui/router.rs`, `src/interactive.rs` | `S` | `Ctrl+Backspace` word delete; cross-line `Cmd+Backspace`/`Ctrl+U` in all 3 editors; `Ctrl+T` action + `Option<Chord>` decoder; `\`+`\n` elision in lexer; `requires_args` on `/rename`, `/image`, `/shell`; `PasteOwner`, 1000ms stall expiry, multi-block `\x1b[201~\x1b[200~` join, secret buffer zeroization. |
| **M2-6** | Personal Keyboard Shortcuts (`shortcuts.*`) Core | `src/shortcuts/{mod,chord,map,check}.rs` (new), `src/config.rs` (profile-only `shortcuts` read) | `S` | Top-level `~/.xfx/settings.json` only (ignored in `.xfx.json`); 9 reserved keys refused; strict command allowlist (`.run_now`/`.open_catalog`/`.preview`/`.refuse`); 4-field preset validator; stat-stamp reload at turn end keeping prior valid map on error. |
| **M2-7** | `Shell` Menu Dismissal, `Ctrl+T`, Shortcuts & Paste Wiring | `src/tui/{shell,mod}.rs` | `S` | Unified `query_menu_draft` (incl. draft image tokens) + `Esc`/`Ctrl+C`/`Ctrl+D` close-and-restore across all menus; `Ctrl+T` cycle; `Ctrl+R` usage refresh; `Ctrl+V` search-box text paste & `NoImage` text fallback (using `TC-6`/`TC-8`); `requires_args` wait-for-arg; personal shortcut dispatch when composer owns keyboard. |

---

## 5. Harness Needs & Open Decisions

- **Harness needs:**
  1. Fake gateway catalog fixtures with `fast_variant_of`, `token_pass: true`, `-fast` models, `gpt-5.1`/`gpt-5.4`/`gpt-6-astra`, and `/credits` fixtures with `total_used` + `token_pass.{remaining,resets_at}`.
  2. Raw PTY tests in `tests/tui.rs` (outside tmux) for Kitty CSI u `Ctrl+Backspace` (`\x1b[127;5u`), `Cmd+Backspace` (`\x1b[127;9u`), Super shortcut chords, and 1000ms paste stall expiry.
- **Decision gates (`D`):**
  - **D-M2-1 (Token Pass OAuth/purchase UX):** Implement catalog/picker display and `/credits` parsing for Token Pass (zero network risk, driven by Gateway JSON), while keeping Vercel Token Pass purchase/sign-in prompts deferred (`D`).
