# TUI Phase 6 — SSOT (`fx v0.0.16` -> `fx v0.0.20`)

Status: done -- closed into 1.0 on 2026-12-22

[Open work](loop.md) and [completed rounds](loop.done.md) separate implementation,
delivery and observation. The target changed from fx v0.0.19 to fx v0.0.20 on 2026-12-11.
Research: 2026-12-11 (opened 2026-12-09)
Research base: `2e84fe75` (after Phase 5 train 16, no full parity claim). Workers branch from current `main`.
Phase 5 reference through #106: `vercel-labs/fx` **v0.0.16** (`481104fdbc247aab4e987e875402dc735e82642e`, released 2026-10-29) — `fx-macos-aarch64.tar.gz` sha256 `2158a8d42e77457a774400d225d9802bb6c0e60a0bb0674a1116bc31252490d6`, executable sha256 `8e6cda2efddb1d116ccc291e678809b3dd0be342fdb84bbdf3c683d179a3c6a2`.
Active Phase 6 comparison from #108: `vercel-labs/fx` **v0.0.20** (tag commit `1da8221cafc4df7893d5afd78ede6b93f1413837`) — `https://github.com/vercel-labs/fx/releases/download/v0.0.20/fx-macos-aarch64.tar.gz`, tarball sha256 `b0a2a869349ddbbefd6d1002e2a80f14ee89ab9e9d4c310a400fbd6a23260b65`, executable sha256 `76a259490ded4102280618a0b710cfc16224197c29ca22c68afc24f070a8201c`.
History: `fx v0.0.19` (`8f46e26e1`, executable sha256 `b2befaab…`) was this delta's pin from 2026-12-09 to 2026-12-11; the re-baseline record below drops it.

### Release baseline · 2026-12-21

- [#106](receipts/p5-integration/README.md) published `774bf1c6ddca` on
  Rust 1.99.1. The [Phase 5 sweep](receipts/p5-integration/sweep.md) still had 745 unresolved pairs.
- [#108](receipts/repin-v0.0.20/README.md) pins the archive and executable above.
  Keep v0.0.20 throughout Phase 6. Upstream [v0.0.21](https://github.com/vercel-labs/fx/releases/tag/v0.0.21)
  is the next delta. [#110](receipts/toolchain-bump/README.md) selected Rust 1.100.1.
- The [program](../07-fx-parity-program.md) retains 54 units. Verification work and
  corrective actions have separate identifiers. A merged change earns no release or
  parity credit without the matching observation.

## Verbatim User Goal

> 최신 fx랑 비교해서 ui쪽으로 모든 기능 구현하고 기본적으로 최신 fx ui를 그대로 구현해줘

Carried program constraints (`.prd/07-fx-parity-program.md`):
- Preview channel only (no `v*` tag, no stable release without explicit confirmation).
- The pinned `fx v0.0.20` binary is the UI oracle beside `xfx` at identical geometry through `scripts/fxcap/capture.sh` with `FX_AUTO_UPGRADE=0`, isolated tmux sockets, fake credentials, and loopback `fakegw.ts`.
- Never restart the user's `llmux` daemon or touch the user's default tmux server; captures never reach browser, clipboard, or speakers; kill by PID only.
- Public repository hygiene: **zero** local paths, usernames, or credentials in any committed file or commit message (`scripts/check-no-local-paths.sh` and `scripts/check-no-secrets.sh` green at every unit head and train gate).
- Review per unit, merge per train (§Delivery); shared hot files have one owner at a time (§Ownership rules).

## Re-baseline record (2026-12-11)

- **Basis:** the pin rule's safety exception (`.prd/07-fx-parity-program.md:15`, "an explicit re-baseline only for a safety problem"). Upstream `9aa42114b` (2026-12-07, "Give the fx mcp call variables only to a command the bridge registered") and `8ac2dde2b` (startup-file shells and snapshots) are ancestors of v0.0.20 and not of v0.0.19. Live, v0.0.19 passed a fake outer bridge token and socket into a shell command (`BRIDGE-TOKEN=INHERITED`, `BRIDGE-SOCKET=INHERITED`) and v0.0.20 did not (`ABSENT`) — `research/delta-v0.0.20.md:57`. Keeping v0.0.19 would make that leak the ship bar.
- **New pin:** fx v0.0.20, tag commit `1da8221cafc4df7893d5afd78ede6b93f1413837`, `fx-macos-aarch64.tar.gz` sha256 `b0a2a869349ddbbefd6d1002e2a80f14ee89ab9e9d4c310a400fbd6a23260b65`, executable sha256 `76a259490ded4102280618a0b710cfc16224197c29ca22c68afc24f070a8201c`.
- **Dropped:**
  - v0.0.17–v0.0.19 as ship bars, and the v0.0.19 pin (executable sha256 `b2befaab…`);
  - the 53-pair v0.0.16↔v0.0.19 core baseline (`research/sweep-delta.md`). The v0.0.19↔v0.0.20 core sweep is 53 pairs: 52 identical + 1 normalized-identical, 0 changed (`delta-v0.0.20.md:24-29`), so the v0.0.16→v0.0.19 root causes carry to v0.0.20 as measured;
  - `@8f46e26e1` cites as authority: the 43 `src/ui` files that changed between the tags (`delta-v0.0.20.md:12`) are re-read at `@1da8221ca`, and so is a cite into any other changed file (`src/core/tool_bridge/bridge.zig` moved +4 lines);
  - the v0.0.19 behaviours v0.0.20 replaced (`delta-v0.0.20.md:52-61,82-84`): a message in a retry wait restarting its try count; Esc in a retry wait asking `What can fx do differently?`; `@` `Directory unavailable`; Ctrl+O hiding `/usage` and `/mcp`; blank start rows after a late cursor reply; bridge variables inherited by every child; `/model <id> <level>` losing its space with no catalog; `fx theme set` as a usage error.
- **v0.0.16 leftovers:** KEEP rows (surface still in v0.0.20) are carried as "left on the pin"; REPLACE rows (surface v0.0.20 replaced) become `replaced-in-next-pin` (`07:23-25`).
- **Freeze:** the pin freezes when the v0.0.20 `[[pin]]` row merges to `main` (REPIN-V0.0.20). v0.0.21+ is the next delta; no second re-baseline in this delta.
- **Backlog (tripwire, `07:19`):** 46 units at `1ba38686` → 54 here: REPIN-V0.0.19 deleted, REPIN-V0.0.20 added (0); TC-5 and C5-4 merged (−2); M2-6, A4-11, CTL-1 new surfaces (+3); TOOLCHAIN-BUMP (+1); shell slices SH-1a/SH-1b → one per epic, 8 (+6). One growth; the tripwire fires on growth over two consecutive pins.

## Research Basis (`.prd/tui-phase6/research/`)

Docs 1–7 (2026-12-09) measured fx v0.0.19 against v0.0.16 (`[LIVE]` captures, `path:line@8f46e26e1` cites, `[SOURCE-ONLY]` boundaries, xfx at `@2e84fe75`). Doc 8 (2026-12-11) measured v0.0.20 against v0.0.19. Their union is this delta; the pinned binary settles any disagreement.

1. `inventory-diff.md` — live `/help` (38 -> 44 slash commands: +7, -`/alias`, -`/setup` alias, 4 descriptions), `menu_frame.zig` `/` popup (`commands` + 5 rows + `↓ 39 more`, breaking `inventory.py`), `/settings` (14 -> 15 rows), top-level and subcommand CLI `--help`.
2. `sweep-delta.md` — `ci-core.txt` sweep v0.0.16↔v0.0.19 (53 pairs: 32 identical, 8 ANSI-only, 13 text changed across 7 root causes), 30x100 startup scrollback proof, 29 broken v0.0.16 scenarios.
3. `themes-and-copy.md` — 4 shipped themes, `/theme ` picker, `fx theme`, VS Code parser, OSC 10/11 + table retint, `/copy ` targets, OSC 5522 clipboard, `NO_COLOR`/`TERM=dumb`.
4. `menus-pickers-and-input.md` — `menu_frame`, `fuzzy_match`, `/effort` filter, `/usage` search, `/model` speed labels + folding + Token Pass, `Ctrl+T`, menu close/restore keys, word/line delete, wait-for-arg, lexer, `shortcuts.*`, paste framing.
5. `transcript-tables-and-questions.md` — tool story rows, safe OSC 8, compaction `%`, 3-tier tables, Markdown questions, pacer, `Ctrl+O` model call rows, `/trace` JSONL + masking, `⚠`, recovery, `mode_rearm`/OSC 9;4/7577, frozen prefix.
6. `agents-instances-and-trust.md` — subagents, `/agents`/`Ctrl+X`, `/launch`/`/close`/`--instances`, `--profile`, `XFX_HOME`, `/trust` + hooks, `/mcp` + shared stdio owner + `mcp call` bridge, live sessions, `index.jsonl`.
7. `cli-config-and-tensions.md` — `fx config`, `completion`, `doctor`, `ask` flags, security hardening, CHANGELOG-vs-HEAD corrections, tensions `D1`–`D10`.
8. `delta-v0.0.20.md` — live v0.0.19↔v0.0.20 core sweep (§1), replaced-behaviour probes incl. `bridge-env` (§1.1), surface inventory diff and the scenarios whose fx frames move (§2), 54 release-note bullets mapped to units (§3).

## Delivery — units, trains, epics

The program rule (`.prd/07-fx-parity-program.md:50`, trains adopted 2026-12-11) applied to this delta.
- **Unit:** one worker, one worktree, one external review, dispatched alone; that review is one review event that closes under the program's contract — both engines return MUST none on the same head in the same round (`07:54`). Its done includes its scenarios, smoke rows, docs and the public-suitability scan.
- **Train:** ≤4 reviewed units of one epic (cut by epic, never by wave), merged and gated together. A unit joins a train only with its review closed at a frozen head; an open MUST misses the train. A train leaves at 4 units, or before a step whose unit depends on one of its units or owns one of its files. Two units that own the same file never share a step or a train; the later one branches from `main` after the earlier one merges, and no unit branches from an unmerged unit.
- **Gate:** one dispatcher gate per train (`loop.md` §Gates), then one preview per epic, at epic done.
- **Parallelism:** at most 2 workers at a time (the account quota killed 4 parallel workers on 2026-12-09).
- **Join-owned files — the train assembler adds the `mod` lines and the `docs/parity.md` rows at the join.** A unit's diff to `src/lib.rs`, `src/tui/mod.rs`, any parent `mod.rs` it does not own (C5-1 owns `src/tools/mod.rs`, C5-2 `src/gateway/mod.rs`) or `docs/parity.md` is its own `mod` line(s) or its own parity rows only (the reviewer checks it); the assembler re-applies them in train order in one commit; one assembler holds these files at a time. C5-5, C5-7 and C5-8 keep the parity count reconciliation, serialized as at `a6703d38`.
- **Shell slice:** each epic's wiring in `src/tui/{shell,event_loop,transcript,mod}.rs` is one unit, `SH-<epic>`, written by that epic's train assembler once the units it wires have merged, and reviewed like any unit. One slice per epic, one open at a time, in queue order: SH-M1 → SH-M2 → SH-TC1 → SH-TC2 → SH-T3A → SH-T3B → SH-RT2 → SH-RT1. A gated unit carries its own slice when its gate clears.
- **Order:** Lane 0 → `S` → TUI epics, each ≤7 units (`07:52`) with its own preview: Menus `M1` → `M2`, Theme `TC1` → `TC2`, Transcript `T3A` → `T3B` → the `C` lane and Runtime `RT1`/`RT2` → the gated lane as gates clear. A unit an earlier epic needs is hoisted into it, named in its heading: A4-2 into `M1`; T3-4, C5-3 into `TC1`; C5-5 into `TC2`.
- **Tags:** `S` = security-sensitive (extra security review; no round cap); `D` = waits on a decision gate.

## Settled invariants (not gates)

- **Identity (was `D2`).** `.prd/01-spec.md` §Goals implemented in v0.1.0 fixes "A separate identity. Binary `xfx`, profile home `~/.xfx`, project file `.xfx.json`, overrides `XFX_*`". So each fx `FX_*` override this delta adds lands as `XFX_*` — `XFX_HOME` (A4-1), `XFX_THEME`, `XFX_SYNC_UPDATES` (C5-3), `XFX_SESSION_ID`, `XFX_AGENT` (A4-3), `XFX_CONTROL_DIR` (CTL-1) — and profile state under `~/.xfx` (`themes/`, `agents/`). The reserved theme value `"fx"` stays: it is fx's own default theme's name, fx's surface, not xfx's identity. Mechanized: `scripts/check-xfx-identity.sh` refuses the retired local name (`:3`); `scripts/check-env-reads.py` holds every environment read to `ALLOWED_NAMES` (`:123`), so a new name is a reviewed entry.
- **Profile permissions (`D8` open; the stricter status quo holds).** Through Phase 6 xfx keeps check-never-repair: a `~/.xfx` open to group or other is refused, never `chmod`ed (`src/profile_home.rs:30-37,192-193`), where fx repairs it — an `unsafe-to-copy` divergence. D8 stays the user's security decision, attached to A4-1/C5-3 profile work. Recorded at `a6703d38` in `docs/parity.md:204`; the ledger row `[[divergence]] id = "profile-home-check-never-repair"` (`class = "unsafe-to-copy"`, `owner = "user decision D8"`) lands in A4-1's train with the first scenario that reaches a loose profile home (a divergence needs a row selector, `scripts/fxcap/ledger.py:187-196`).

## Lane 0 — Toolchain & oracle (sequenced; one train each)

| Unit | Tag | Order | Owned | Acceptance |
|---|---|---|---|---|
| **TOOLCHAIN-PIN** (was TOOLCHAIN-1100) | | first | The toolchain step only (`rustup toolchain install` / `rustup default`) of `.github/workflows/ci.yml:126-129`, `preview.yml:277-280`, `release.yml:47-50`, `sweep.yml:131-134`, `sweep-full.yml:68-71` (`@2e84fe75`); `scripts/check-preview-contract.sh`, `scripts/test-preview-contract.sh` | Code only. All five install and select ci.yml’s `1.99.1` and the contract rejects drift in each workflow (#105, `a6703d38`). PREVIEW-P5 owns all candidate and publication checks below. |
| **REPIN-V0.0.20** | `S` | after TOOLCHAIN-PIN merges | `scripts/fxcap/{ci-fetch.sh,parity-ledger.toml,ledger.py,inventory.py,capture.sh,ci-core.txt,test_ci_sweep.py,test_sweep.py,test_capture.py}`, `scripts/fxcap/inventory/inventory.cap`, every non-toolchain line of `.github/workflows/{sweep,sweep-full}.yml`, migrated scenarios in `scripts/fxcap/scenarios/`, `UPSTREAM.md` | Pin v0.0.20 tarball + executable sha256s, `[[pin]] name = "v0.0.20"`, `ledger.py` `FX_REF` `1da8221ca`. `inventory.py` + `inventory.cap`: the three v0.0.19 changes and nothing more (`delta-v0.0.20.md:89`) — bare `commands` header, `↑`/`↓ N more` rows skipped, count from `/help` alone with the popup's name set equal to it; 4-row step. `capture.sh` `reports` glob for `.jsonl` + `themefile` + fake `pbpaste`. Ledger normalizations: `trace-file-name` `.jsonl`, `transcript-timestamp` `HH:MM:SS`/`Mon D`, `network-ms` model call, `activity-pulse`/`activity-clock` `Compacting N%`, `turn-wall-time` recap. Migrate the 29 broken v0.0.16 scenarios (18 `--resume-last`, 4 `/allowlist user\|local`, 3 `/alias`, 2 `/setup`, 2 `startup_scrollback`); replace `settings-scrollback` in `ci-core.txt` with a live `/settings` row plus the negative check that `/settings startup-scrollback …` returns `✗ usage: /settings` (`sweep-delta.md:85`). Re-capture the scenarios `delta-v0.0.20.md:91-97` lists and give each moved fx row its owner `[[cause]]`: `/provider` `google` row → D4, retry wait → T3-9, `@` → M2-6, `/ultrafast` notice → M2-3, `Connecting N MCP servers` → A4-4. |
| **TOOLCHAIN-BUMP** | | after REPIN-V0.0.20 merges and PREVIEW-P5 proves Rust 1.99.1 publication | The same toolchain lines as TOOLCHAIN-PIN (value only) | Move the pin to 1.100+ in all five workflows; the contract checks they match ci.yml. Dispatcher-measured: 1.100.1 `fmt` and `clippy`, default and `fault-injection`, clean at `2e84fe75`. |

### PREVIEW-P5 — separate evidence for Lane 0

This delivery check is outside the 54 implementation units. The [public release record](receipts/p5-integration/README.md) covers publication and CI. Keep host-specific evidence separate.

| Check | Prerequisite | Acceptance |
|---|---|---|
| PREVIEW-P5 | TOOLCHAIN-PIN merged | On the Rust 1.99.1 candidate, pass `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings` with default features and fault injection, `cargo test --locked --all-targets`, the fault-injection TUI and library tests, and required CI checks. Record the actual merge SHA and the preview workflow run that publishes from it on 1.99.1. Verify assets and checksums, install via the preview tap, check channel and revision, and smoke-test the installed binary. |

The candidate SHA identifies the tested branch. The publication record must identify the
merged revision that changed the epoch. The installed preview must report that revision.
Both prerequisites for the move from Rust 1.99.1 were met before #110.

## S foundations (epic `S`; trains: T3-1 · C5-1 + C5-2 as one S train)

| Unit | Tag | Depends | Owned `xfx` files | Acceptance |
|---|---|---|---|---|
| **T3-1** | `S` | — | `src/tui/sanitize.rs` (new), `src/tui/{bridge,statusline,drawn_wider,notice}.rs` | Canonical `terminal_safe` escaping C0/DEL/C1/bidi incl. `U+061C` & Unicode Tags `U+E0000..=U+E007F`; sanitize replies pre-Markdown; `SecretValues` + `mask_secret_pieces` (wrapped lines & borderless tables) + cross-line tails + quoted assignment + nested URL `[redacted URL]`; update warning notice glyph `!` -> `⚠`. v0.0.20 (S5): the password of a URL joined to another without a space is masked. Negative tests: hostile output (secrets, C0/C1/bidi/Tags, OSC/CSI) carries no secret and no unsafe terminal sequence after sanitize. |
| **C5-1** | `S` | — | `src/permission/rules.rs`, `src/tools/mod.rs` | Global tool-name deny blocks calls at admission (not only `Registry::offered`); `decide_web_fetch` matches `"*"`/`"web_fetch"`/`domain:*` for `deny`/`ask` while keeping exact canonical domain for `allow`. Negative tests: a denied call, and an ask with no approval, execute no tool. |
| **C5-2** | `S` | — | `src/url_authority.rs` (new), `src/secret.rs` (new), `src/gateway/mod.rs`, `src/process.rs` | Strict URL authority check (refuse ASCII `<=0x20`/`0x7f`, bad IPv6, non-digit port); one-line redacted ignore warning for invalid `XFX_GATEWAY_URL`; zero-on-drop wrapper for tokens/auth headers; child-fd `CLOEXEC` regression test. v0.0.20 (S4): keys and tokens a provider error quotes are wiped (the `VERCEL_TOKEN` part is D4). Negative tests: a token quoted in a provider error is wiped; a child's inherited fds are `CLOEXEC`. |

## Menus epic `M1` — menu frame and pickers (A4-2 hoisted: M2-2's `/resume` picker)

| Unit | Tag | Depends | Owned `xfx` files | Acceptance |
|---|---|---|---|---|
| **M2-1** | | — | `src/tui/fuzzy_match.rs` (new), `src/tui/model_search.rs` | Full R1–R12 ordered-subsequence fuzzy matcher (`exact > prefix > substring > words > fuzzy`, `.name` vs `.text`, 64-char cap, digit<->non-digit word starts, ASCII fold / UTF-8 exact bytes, `Ranking` & `Filter`), matching `/mdl` -> `/model` and full upstream test corpus. |
| **A4-2** (hoisted: M2-2's `/resume` picker) | | — | `src/session/index.rs` (new), `src/session/store.rs` (`list` + index sync) | Checksummed append-only `index.jsonl` with per-session stat/log stamp; re-read session log only on stamp mismatch; cancellable listing; sub-500 ms on 5,000+ synthetic sessions. v0.0.20 (I7): an older snapshot's missing counts are written back on its first open. |
| **M2-2** | | M2-1, A4-2 | `src/tui/{menu_frame,picker,skills_menu,mcp_menu,help_menu,settings,session_picker,fork_menu}.rs` | `menu_frame.rs` (`commands`/`skills` + `< tab >` + `↓ N more`); live `&str` queries (no cached `query`); `fuzzy_match` across all 7 menus; remove `startup_scrollback` from `settings.rs`; zero-width guards; fork confirmation. |
| **M2-6** (new) | | — | `src/tui/{file_picker,file_index}.rs` | `@` picker (v0.0.20 I8, I9, B14, B15): a missing folder searches the index; a failed index search says `Files unavailable. tab to retry; esc to dismiss.`, including after fallback. A failed direct listing retains `Directory unavailable` (v0.0.20 `file_completion_state.zig:151–155`). Keep a workspace `~` literal on Enter and Tab; bare `@` lists recent files first, then `AGENTS.md`, `CLAUDE.md`; the 100,000 cap counts files only; the non-ASCII skip and ~2 ms/key at 100k accented/CJK paths (`delta-v0.0.20.md:165`). |
| **SH-M1** | `S` | all of `M1` | `src/tui/{shell,event_loop,mod}.rs` (M1 slice) | From SH-1a: unified `Esc`/`Ctrl+C`/`Ctrl+D` draft+image restore across the M1 menus (`menu_frame` popups, `/resume`, `@`), two-line exit resume `Resume this session with:\nxfx --resume <id>`. |

## Menus epic `M2` — model, effort, usage, input (M2-3 + M2-4 on one train)

| Unit | Tag | Depends | Owned `xfx` files | Acceptance |
|---|---|---|---|---|
| **M2-3** | | M2-1 | `src/provider/{model,effort}.rs`, `src/credits.rs`, `src/tui/{model_menu,model_column}.rs` | `has_major_version_at_least`, `has_word_ignore_case`, `fast_variant_of` folding, `token_pass` grouping/headings, `Fast` vs `Fast mode` vs `Ultrafast mode`, `FactColumns`, fixed catalog height, active-model pre-selection in `/model `, omit `· ⚡︎` when Fast off, `/credits` `total_used` + `token_pass`. v0.0.20: router rows (`vercel/auto`); typed `/model <id> <level>` keeps its space with no catalog; resume keeps Fast/Ultrafast; the Ultrafast notice sits below the reply it is about. |
| **M2-4** | | M2-1 | `src/tui/{effort_menu,usage_menu}.rs` | `/effort` & `/effort ` shared `fuzzy_match::Filter` (`no matching levels`); `/usage` live composer search (`Usage N`, `ctrl+r refresh`, query-clear selection restore). v0.0.20: `/usage` says when a team plan has no usage reports. |
| **M2-5** | `S` | T3-1 | `src/tui/{input,editor,freeform,question,paste,approval_amendment,approval,approval_view,approval_screen}.rs`, `src/mcp/command.rs` | `Ctrl+Backspace` word delete, cross-line `Cmd+Backspace`/`Ctrl+U` in all 3 editors, `Ctrl+T` + `Option<Chord>` decoder, lexer `\`+`\n` elision, `PasteOwner` + 1000ms stall expiry + multi-block `\x1b[201~\x1b[200~` join + secret zeroing. v0.0.20: word motion/delete stop at macOS edges (`don't`); history recall does not open the `$` list. |
| **SH-M2** | `S` | all of `M2` | `src/tui/{shell,event_loop,mod}.rs` (M2 slice) | From SH-1a: `Ctrl+T` effort cycle, `Ctrl+R` usage refresh, unified `Esc`/`Ctrl+C`/`Ctrl+D` draft+image restore across all menus. v0.0.20: Ctrl+O over every composer menu, `/usage` and `/mcp` included, gives the menu back; one Esc closes it. |

## Theme epic `TC1` — theme engine and setting (T3-4, C5-3 hoisted: TC-3 and `/theme` need them)

| Unit | Tag | Depends | Owned `xfx` files | Acceptance |
|---|---|---|---|---|
| **TC-1** | `S` | — | `src/theme/*` (new, 8 shipped JSONs), `src/markdown/{theme,code_highlight}.rs` | 40 color + 10 syntax slots; `off`/`fx`/4 shipped themes (`geist`, `breadbin`, `dotmatrix`, `beige` light+dark); native + VS Code parser (`max_findings=200`, error evicts warning); draft 2020-12 schema; FIFO (`O_NONBLOCK`)/symlink/1 MiB/500-file safety; distinct padded escapes + single-pass `theme_retint`. |
| **TC-2** | `S` | TC-1 | `src/terminal_env.rs` (new), `src/env_exception.rs`, `scripts/check-env-reads.py`, `src/app.rs` (dumb gate), `src/output.rs` | `NO_COLOR` (non-empty only), `TERM=dumb` TUI refusal (exit 1), child `COLORFGBG` (`0;15`/`15;0`, withholding guessed dark), `--no-color`. |
| **T3-4** (hoisted: TC-3) | | — | `src/tui/blocks.rs`, `src/markdown/block_render.rs`, `src/tui/prose.rs` | 3-tier `table_layout` (`.boxed` -> `.borderless` -> `.cards`), `whole_word_cells=16`/`tokenHeavy()`/punctuation-safe breaks, theme `rule_open` + per-line SGR/OSC8 carry+close; 3-col right-aligned ordered list numbers (non-quoted) + themed hanging indents. |
| **TC-3** | `S` | TC-1, TC-2, T3-4 | `src/tui/{theme,check,grid,frame}.rs` | Full `Theme`-backed palette; widen `check.rs` allowlists strictly for `48;2`, 16-color SGRs, OSC 10/11/110/111; tmux echo guard; retint `DocumentRow::Table` & semantic rows in active theme; `NO_COLOR` SGR stripping. v0.0.20 (B13): theme colors are restored after prompts and resets; inline code and links keep their background. |
| **C5-3** (hoisted: `/theme` needs `"theme"`) | `S` | TC-1, M2-5 | `src/config.rs`, `src/config/layer_json.rs`, `src/shortcuts/{mod,chord,map,check}.rs` (new) | Permanent `status_line`/`statusLine` & `sound`/`notifications` back-compat + save migration; retire `startup_scrollback` key; `"theme"` setting + trimmed `XFX_THEME`; `XFX_SYNC_UPDATES`; profile-only `"shortcuts"` loader (9 reserved keys, strict command allowlist, 4-field presets, turn-end stat reload). Keeps check-never-repair (D8 status quo). |
| **SH-TC1** | `S` | all of `TC1` | `src/tui/{shell,event_loop,mod}.rs` (TC1 slice) | From SH-1a: the theme's 2s watch + atomic rollback (the `"theme"` setting), shortcuts dispatch. |

## Theme epic `TC2` — copy, clipboard, slash registry (C5-5 hoisted: it registers `/theme`, `/copy`)

| Unit | Tag | Depends | Owned `xfx` files | Acceptance |
|---|---|---|---|---|
| **TC-6** | `S` | — | `src/copy_targets.rs` (new), `src/clipboard.rs`, `src/tui/worker.rs` | Scan 3 newest non-empty replies; extract `all`, `cmd` (shell fence + POSIX/bash/zsh/ksh `$ ` lexer), `code`, `table`, `list`, `quote`, `heading`, `footnote`, `definition`, `thematic_break`, `paragraph`; strict `[a-z0-9_]` 48-char labels; 1000-target/16-depth caps; 5s copy write deadline + `pbpaste`/`xclip -o` `read_text`. |
| **TC-8** | `S` | TC-3, TC-6, M2-5 | `src/tui/clipboard_protocol.rs` (new), `src/tui/{clipboard_image,term}.rs`, `src/tui/check.rs` (`?5522`) | Kitty OSC 5522 clipboard read & paste-event protocol (`?5522h` non-tmux, `DECRQM`, MIME priority, 8 KiB/128 B/4 KiB caps, timerless `InputOwner::Resync`, `secureZero`, `EPERM` auto-disable, SSH/Linux `Ctrl+V` text fallback). |
| **C5-5** (hoisted: registers `/theme`, `/copy`) | `S` | M2-2, TC-6, C5-3 | `src/interactive.rs`, `src/tui/{router,copy_picker}.rs`, `src/permission/allowlist.rs`, `docs/parity.md` | Remove `/alias` and `/setup` alias (`/setup was removed; use /provider`); `/allowlist` & `/statusline` switch `user\|local` -> `global\|workspace`; register `/theme`, updated `/copy`, `requires_args` (`/rename`, `/image`), `/fast [on\|off]`, `/copy ` staleness-guarded picker. |
| **SH-TC2** | `S` | all of `TC2` | `src/tui/{shell,event_loop,mod}.rs` (TC2 slice) | From SH-1a: wire `/theme` (picker over the 2s watch), `/copy ` picker + staleness, `Ctrl+V` search-box & `NoImage` text paste, `requires_args`. |

## Transcript epic `T3A` — tool rows, questions, streaming, compaction

| Unit | Tag | Depends | Owned `xfx` files | Acceptance |
|---|---|---|---|---|
| **T3-3** | | — | `src/tui/compaction.rs`, `src/compactor/progress.rs` (new) | Streaming summary `%` progress counter (`Progress` + `Counter`), own 0-based clock for manual & auto compaction, `• Compacting N% (Ts)` (drop `Preparing compaction`), transcript notice `Context compacted (2m10s)`, updated feedback labels. |
| **T3-5** | | — | `src/tools/question.rs`, `src/tui/question.rs`, `src/markdown/document.rs` (new) | Preserve `\n` in question text; arbitrary-width Markdown rendering in question panel & live-resized answered resolutions; drop bold on selected option row; block blank/whitespace-only custom answer when `options.len() > 1`. |
| **T3-2** | `S` | TC-1, T3-1 | `src/tui/toolgroup.rs`, `src/tools/spec.rs` | Verb `StoryHeader`, 1-row group promotion, basenames + safe OSC 8 `file://` (`linkOpensSafely`), row merging & `· N calls`, newest command steps, single-line failed clip, `clipKeepingDiffStats`, `Still running`, streaming `toolbox` naming, turn recap, question/notice group breaks. v0.0.20: failed edits fold into their file's row with a plain reason (also after resume); search rows end on their result; MCP tool rows name server and tool in words. |
| **T3-6** | | TC-1, T3-1 | `src/markdown/{processor,inline_render}.rs`, `src/tui/pacer.rs` | Provisional word-by-word partial-line Markdown formatting; 16ms/100ms frame pacer, `TailSlot` (4096), `hold_model_call`, theme-owned `SgrState` + `48;2`/16-color `is_palette_sgr`. |
| **SH-T3A** | `S` | all of `T3A` | `src/tui/{shell,event_loop,transcript,mod}.rs` (T3A slice) | From SH-1b: wire `frozen_prefix`, 256-entry `transcript_window`, incremental resume write, `ResizeApprovalInterlock`, footer-shrink on-screen offset check, `/stats` rendering counters. v0.0.20: the frozen prefix covers a running turn's finished steps; no lost or repeated rows after a cut frame or a rewritten notice. |

## Transcript epic `T3B` — full transcript, trace, retry, terminal protocols (C5-4 merged into T3-8)

| Unit | Tag | Depends | Owned `xfx` files | Acceptance |
|---|---|---|---|---|
| **T3-7** | | T3-1, T3-3 | `src/tui/full_transcript.rs`, `src/tui/full_transcript/{position,tool_status}.rs` | Compact `model call` rows (model, `via`, time, tokens, `gen_id`, `recovered on try N`), 2-line failed calls, `HH:MM:SS` / `Mon D` clock, `Turn · HH:MM:SS`, 256-entry prewarmed compaction archive page. |
| **T3-8** (+ C5-4) | `S` | T3-1 | `src/trace.rs`, `src/tui/trace.rs`, `src/tui/panic.rs` | `/trace` `.jsonl` format (`format_version: 1`, subagents, 32 failed tool calls, cache/TTFT/provider, sign-in, auto_reviews, git, settings, skills, `mask_secret_pieces` on `shadow_grid`). v0.0.20: `/trace` is built off the input loop; `/quit` does not wait for it. From C5-4: Atomic redacted `~/.xfx/diagnostics/last-crash.jsonl` (`.tmp`+fsync+rename, `0o700`, refuses symlink/non-regular file). |
| **T3-9** | | T3-1 | `src/tui/{retry,credits_ask}.rs`, `src/gateway/error_format.rs` (new) | Unlimited TUI transient retry + exact status strings (`⚠ <cause> · retrying in Ts (try N)`), 3x `content_filter` resend, 32B CRC-32 record + `crash_loop_after=3`, `HttpErrorNotice` split, out-of-credits/daily-limit pickers, `↻ Restarted the answer`. v0.0.20: a message typed in a retry wait joins that request (its wait and `try N` continue); Esc in a retry wait ends `▪ Cancelled` with no question and no further request. |
| **T3-10** | `S` | TC-3, TC-8 | `src/tui/{probe,signals,program_status,terminal_progress,program_resume,mode_rearm}.rs` | `STARTUP_BODY_ROWS = 2` (`0` resume, remove 10 blank rows), OSC 0+ST title, async-signal-safe OSC 110/111 restore, 30s+SIGCONT `mode_rearm`, OSC 9;4 `terminal_progress`, OSC 7577 `program_resume`, OSC 7501 2048B + 63 subagent records. v0.0.20: cursor query right after raw mode, the answer awaited up to 1000 ms before the first frame (a 400 ms-late answer still lands below the shell text), a miss traced; macOS Ctrl+C ends xfx when the terminal stops reading (B11). |
| **SH-T3B** | `S` | all of `T3B` | `src/tui/{shell,event_loop,transcript,mod}.rs` (T3B slice) | From SH-1b: in-place broken-answer replace, `Interrupted turn · /resume to continue`, `Enter`-resend/1-`Esc` on `need_user`, `mode_rearm`/OSC 9;4/OSC 7577, post-compaction Ctrl+O archive prewarm. |

## CLI lane `C`

| Unit | Tag | Depends | Owned `xfx` files | Acceptance |
|---|---|---|---|---|
| **C5-7** (+ TC-5) | `S` | C5-3, TC-1 | `src/config/{cli,schema}.rs` (new), `src/cli_theme.rs` (new), `src/cli.rs` (`config`, `theme`), `src/app.rs`, `src/output.rs`, `docs/parity.md` | `xfx config [list\|get\|set\|unset\|schema [--project]] [--global\|--workspace] [--show-origin] [--json]`; closed `Writable` allowlist blocking security/account keys. v0.0.20: typo hints name current settings only; `experimental.google` is an unknown setting. From TC-5: `xfx theme [list\|show\|check <name\|path>\|set <name>\|schema] [--json]` with typo suggestions & exit `0`/`1`; v0.0.20 `set <name>` = `config set theme` (exit 0), and a bad value takes the usage-error exit (`2` once D6 lands, the existing code until then). |
| **C5-8** | | C5-7 | `src/completion.rs` (new), `src/cli.rs` (`completion`), `src/app.rs`, `docs/parity.md` | Static offline `xfx completion bash\|zsh\|fish`. |

## Runtime epic `RT1` — sessions and MCP

| Unit | Tag | Depends | Owned `xfx` files | Acceptance |
|---|---|---|---|---|
| **A4-1** | `S` | C5-3 | `src/profile_home.rs`, `src/config.rs` (root resolver), `src/main.rs`, `src/output.rs` | `XFX_HOME` profile root override & startup path validation + `$XFX_HOME` display rewrite — settled by the identity invariant, no gate: absolute, not `/`, not `$HOME`, not a file or through one (exit 1); profile state moves with it. Keeps check-never-repair and adds the D8 ledger row with its scenario. |
| **A4-3** | `S` | A4-2 | `src/session/store.rs` (lock PID, `list_live`, subagent paths), `src/session/store/fork.rs`, `src/cli.rs` (`session`/`sessions`), `src/app.rs`, `src/output.rs` | Write holder PID under `flock`; `xfx sessions [ls] --live [--all] [--json]`; `xfx session fork <last\|id>`; `current` (`XFX_SESSION_ID`/`XFX_AGENT`), `<id>/<agent>`, `--tail <1-1000>`; aligned tables. |
| **A4-4** | `S` | C5-2, M2-2 | `src/mcp/{config,wire,runtime,command,json_depth}.rs`, `src/tui/mcp_menu.rs` (after M2-2 merges) | `$${VAR}` escape, 128-level wire / 64-level edit depth guards, URL space/control check (`validate_endpoint`), 5m op timeout, 7-reason `Drop`; in `src/tui/mcp_menu.rs` (at `70dbd4a2` only `Tools::Loading`, `:155@70dbd4a2`): the `left out` row and the blinking `• ` loading marker; `--global` (retire `--profile`) + `--no-login`, external `configStamp` reload. v0.0.20: activity row `Connecting N MCP servers`; a server that gave up gets one more try per call. |
| **A4-5** | `S` | A4-4 | `src/mcp/{share_key,owner,owner_wire,shared_client}.rs` (new), `src/mcp/{runtime,config}.rs` | Shared stdio MCP owner daemon (`"shared": false` opt-out, `0o700`/`0o600` Unix socket + peer UID check, SHA-256 `share_key`, restricted 6-var env, 600s idle auto-stop). |
| **A4-6** | `S` | A4-4, A4-3 | `src/mcp/{bridge,call_client}.rs` (new), `src/tools/terminal.rs`, `src/cli.rs` (`mcp`), `src/app.rs` | `xfx mcp call TOOL [JSON\|-]`, `list`, `search`, `help` over `0o600` session Unix bridge socket (CSPRNG per-command token, 16 slots, 120s wait, 16 MiB cap, exit codes `0..=7`). **Enforces live agent permissions:** every call runs the session's live permission check (deny/ask rules) built from the agent's current state, as fx does (`src/core/tool_bridge/bridge.zig:1111-1151,1274-1315@1da8221ca`; `:1109,1268-1311@8f46e26e1`); a call that needs a person waits within the turn wait for a turn of its agent and otherwise runs nothing. Negative tests: denied tool; ask with no turn; stale capability after the agent ends. v0.0.20 S1 (`9aa42114b`, `8ac2dde2b`): bridge variables go only to a command the bridge registered and are stripped from every other child (hooks, startup-file shells, snapshots, isolated/remote); live proof `delta-v0.0.20.md:57`. |
| **A4-11** (new) | `S` | M2-2, A4-3 | proposed: `src/session/store.rs` (lookup across folders), `src/tui/session_picker.rs`, `src/app.rs` (resume path) | `xfx --resume <id>` of a session whose folder exists and differs opens the picker with the folder question: Enter/`y` restarts there, `n` opens here, Esc goes back (v0.0.20 I13). Negative tests: cancelling the folder question neither restarts nor switches folders. |
| **SH-RT1** | `S` | all of `RT1` | `src/tui/{shell,event_loop,mod}.rs` (RT1 slice) | Wiring for the folder question (A4-11) and the MCP activity row (A4-4). |

## Runtime epic `RT2` — agents

| Unit | Tag | Depends | Owned `xfx` files | Acceptance |
|---|---|---|---|---|
| **A4-8** | `S` | C5-3 | `src/profiles/mod.rs` (new), `src/cli.rs` (`--profile`), `src/agent/` | Agent profiles (`~/.xfx/agents`, `.fx/agents`, <=64 KiB `profile.json`, <=256 KiB `prompt.md`, reject repo `permission_mode`, repo symlink containment, launch flag wins). v0.0.20 (S3): a stopped turn resumed from the picker runs with its own session's profile. |
| **A4-9** | `S` | A4-8, SH-T3B | `src/subagent/*` (new), `src/tools/spec.rs`, `src/tui/{wait_card,wait}.rs` (new), `src/tui/worker.rs` | 7 `subagent` actions (incl. batch `close`), 2-level nesting cap, `max_children=256`, `capChildMode`, fail-closed parent approval re-check, 2-min quiet relay, masked `LiveMetrics`, 6-kind `WaitCardPrompt` + `EnterGuard`, `TurnWait` (300ms/500ms). v0.0.20: subagent turns continue on resume after a closed window; a stop ends only its own work's turn. |
| **A4-10** | `S` | A4-9, SH-T3B | `src/tui/{agents_menu,instances}.rs` (new), `src/cli.rs` (`--instances`), `src/tui/router.rs` | `--instances <n>`, `/launch`, `/close`, `/agents`, `Down` on idle composer, `Ctrl+X`, right-slot `xfx 2/2 ↓` / `· ctrl+x`, 9 status badges, turn-duration timer, double-Delete `edit_run` guard, draft image preserved on subagent close. v0.0.20 (now `S`; S2, B5): a launch's `--ask` applies to every instance it starts; a folder restart passes only a mode the person chose; a 2nd instance keeps provider/model on `/new` and `/clear`. Negative tests: no permission mode escalates across instances or a folder restart; a launch `--ask` holds in every instance. Shell wiring in SH-RT2. |
| **SH-RT2** | `S` | all of `RT2` | `src/tui/{shell,event_loop,mod}.rs` (RT2 slice) | Wiring for instances, `/agents` and Wait Cards. |

## Decision-gated lane (dispatched only after its gate is answered)

| Unit | Tag | Gate(s) | Scope |
|---|---|---|---|
| **A4-7** | `S`, `D` | `D-A4-1` | Unified `/trust`, startup `.mcp.json`/hook notices, `experimental.hooks` 23-event engine, `hooks-trust.json` (`0o600`), `xfx hook` CLI. v0.0.20: hook matchers count a multi-byte character as one. |
| **C5-6** | `D` | `D1`, `D6` | CLI grammar overhaul (`--flag=value`, Levenshtein suggestions, `xfx "<prompt>"`, `-r`/`-c`, shared last-flag-wins run flags, `sessions ls`/`models ls`, usage exit code `2`, `xfx setup` -> `xfx provider` resolution). v0.0.20: session choices (`/provider`, `/model`) beat launch flags on resume. |
| **C5-9** | `S`, `D` | `D6`, `D9` | `xfx doctor <area...\|--all> [--json] [--fix] [--deep]` (8 areas, exit `1` on fail, safe POSIX single-quoted `.mcp.json` fix lines). v0.0.20: `doctor mcp` lists every server, names a skipped config, fails on an unreadable one. |
| **C5-10** | `D` | `D7` | `xfx ask --config`, `--timeout`, `--stream-events` vs `--json` single-object reconciliation, TTY `AskHeader` + `• Thinking` + resize scrollback. v0.0.20: piped `ask` puts prompts and replies on their own line. |
| **C5-11** | `S`, `D` | `D4`, `D5` | `toolbox` tool replacement + `tool_placement`, custom `providers` with `command` auth, `cache_warming`, provider-side compaction, `experimental.{monitor,workspace_capture}`. v0.0.20 B8 (`S`, `delta-v0.0.20.md:135`): a prompt sent during a connection's key-source change goes out with that connection's key. Negative tests: never sent with the old key or with no key. |
| **CTL-1** (new) | `S`, `D` | `D-CTL` | Proposed files `src/control/*` (new), `src/cli.rs`. `--control-dir <path>` + `--control-key-fd <n>` (+ `XFX_CONTROL_DIR`): `wait.json`, `inbox/`, `acks/`, `rejected/`; approvals bound to `wait_id`; key only over an inherited Unix socket fd; non-dumpable. The upgrade-relaunch carry-over stays with the D4 self-updater. Negative tests: a missing or invalid key is refused; a stale or mismatched `wait_id` answers nothing. |

## First implementation traces · 2026-12-19

The starting points are [BUNDLE] at `a6703d38`. The rightmost column specifies [TARGET]
checks. A trace describes intended behavior, including failure and side effects. Each unit's
table row owns its file list. Reproduce gaps before changing code and record outcomes at
the tested revision.

| Unit | Input and current boundary | Expected path and checks |
|---|---|---|
| REPIN-V0.0.20 | `scripts/fxcap/ci-fetch.sh` still fetches v0.0.16. `inventory.py::read` collects a count from both menus. `ci-core.txt` still runs `settings-scrollback`. | Release archive → verified archive hash → verified executable → ledger pin → captures → help count and command-name equality → scoreboard. Reject either bad hash before use. Reject a missing row or contradictory count. Keep the retired setting as a refusal test and check no setting changes. |
| M2-1 → M2-2 → SH-M1 | Composer `/mdl` → `picker.rs::found` → `rank` stops at substring. `model_search.rs::of` has three matching tiers. | Query → shared name/text matcher → ordered Ranking or stable Filter → picker rows → selection or dismissal. Check direct, over-64, digit, UTF-8 and no-match cases. The pure matcher changes no draft or provider. Verify `/model` in the actual popup only after integration. |
| T3-1 | Provider events → `bridge.rs::translate` and `send_ui`. `statusline.rs::terminal_safe` also handles local text. | Untrusted text → canonical escaping and redaction → Markdown → visible cells. Compare split secrets, wrapped tables, adjacent URLs, control bytes and bidi marks to harmless controls. No leaked value or injected escape may reach the terminal. |
| C5-1 | A model sends a call independently of `Registry::offered`. `src/tools/mod.rs::execute` handles name-only tools separately from prepared actions. | Name and rules → admission → target-specific permission → one-use authority → effect. Test an explicitly denied call and an unanswered ask, including wildcard rules. Neither may run a tool. Preserve narrower allow rules and existing approval checks. |
| C5-2 | Gateway override → `src/gateway/mod.rs::Endpoint::resolve`, provider errors, child launch. | Validate authority before use. An invalid override yields one redacted warning and no request to it. Assert quoted synthetic values are wiped and a child inherits no restricted descriptor. |

## Ownership rules

- M2-5 also owns the question editor key mapping in `question.rs`. Serialize with T3-5.
  Reuse the existing Unicode punctuation/symbol classifier via crate-level visibility in
  `src/markdown/{mod,unicode_classes}.rs`. Do not duplicate its tables.
- M2-6 uses `history.rs` and `shell.rs` for submitted mentions, committed file changes and
  completion source. In `worker.rs` and `bridge.rs` the undo response carries remaining
  journal paths only. An undo must preserve resumed hints, including with repeated writes.
  Exclude folder creation and unchanged writes. Serialize these changes with SH-M1.
  Picker cancellation,
  draft restoration and resume instructions remain in SH-M1.

- **Workflows (Lane 0):** TOOLCHAIN-PIN owns the toolchain step of all five workflows and the two contract scripts; REPIN-V0.0.20 owns every other line of `sweep.yml`/`sweep-full.yml` and branches from `main` after TOOLCHAIN-PIN merges; TOOLCHAIN-BUMP touches only the toolchain lines once REPIN-V0.0.20 has merged and PREVIEW-P5 has proved Rust 1.99.1 publication. Never two in flight.
- `clipboard_protocol.rs` (OSC 5522): TC-8 only. Clipboard text read + 5 s write deadline: TC-6 (`src/clipboard.rs`). Warning glyph + canonical `terminal_safe`: T3-1.
- `src/markdown/`: TC-1 `{theme,code_highlight}.rs`; T3-4 `block_render.rs`; T3-5 `document.rs`; T3-6 `{processor,inline_render}.rs`.
- `mod` lines: the train assembler, at the join (§Delivery). Shell files past their `mod` lines: only the open `SH-<epic>`.
- Files more than one unit owns — `src/cli.rs` (C5-7, C5-8, A4-3, A4-6, A4-8, A4-10), `src/app.rs` (TC-2, C5-7, C5-8, A4-3, A4-6, A4-11), `src/output.rs` (TC-2, C5-7, A4-1, A4-3), `src/config.rs` (C5-3, A4-1), `src/session/store.rs` (A4-2, A4-3, A4-11), `src/mcp/{config,runtime}.rs` (A4-4, A4-5), `src/mcp/command.rs` (M2-5, A4-4), `src/tools/spec.rs` (T3-2, A4-9), `src/tui/check.rs` (TC-3, TC-8), `src/tui/worker.rs` (TC-6, A4-9), `src/tui/router.rs` (C5-5, A4-10), `src/tui/session_picker.rs` (M2-2, A4-11), `src/tui/mcp_menu.rs` (M2-2, A4-4), `docs/parity.md` count reconciliation (C5-5, C5-7, C5-8): their holders never share a step or a train (§Delivery); `loop.md`'s queue is cut to that rule.
- `docs/parity.md`: each unit's own rows are join-owned (§Delivery); C5-5, C5-7 and C5-8 reconcile the slash count and `scripts/check-no-stubs.sh` parity rows atomically, never in one step or train.

## Decision Gates (user's; asked at the point they block, one batch)

Gates block only the gated lane: no ungated unit waits on a gate or depends on a gated unit (C5-3, A4-1 and C5-7 name D8 or D6 without waiting on them). D8 blocks nothing (the status quo ships); D-A4-1 blocks only A4-7, and until it is answered xfx keeps its per-entry digest binding; D6 changes only an exit-code value inside C5-7.

1. **`D1`** (`xfx setup llmux` vs upstream's removal): the TUI `/setup` alias goes in C5-5. CLI: migrate `xfx setup <gateway|llmux>` to `xfx provider` and remove `xfx setup` (recommended for parity) vs keep it as a `user-decision` divergence.
2. **`D-A4-1`** (`.mcp.json` `/trust` — `S`): keep the per-entry SHA-256 `enabledMcpjsonServerDigests` binding (recommended; status quo) vs fx's `enableAllProjectMcpServers: true`.
3. **`D6`** (CLI exit codes): usage errors exit `2`, `xfx doctor` failures exit `1` (recommended).
4. **`D7`** (`xfx ask --json`): flip `--json` to one final object and add `--stream-events` NDJSON (recommended; breaking) vs keep NDJSON `--json`.
5. **`D8`** (`~/.xfx` loose permissions — `S`): keep check-never-repair as `unsafe-to-copy` (recommended; status quo, §Settled invariants) vs fx's `go-w` repair.
6. **`D9`** (`xfx doctor` areas): fx's 8-area model (`local` areas zero-network; `auth|mcp|git` only when named or `--all`; recommended).
7. **`D4` & `D5`** (cloud / vendor / wire): keep cloud/OAuth/Vercel surfaces deferred with zero stubs (`login google`, Token Pass purchase, `/sandbox`, `fx slack`, `Ctrl+G` updater, Rex, `experimental.mods`, MCP OAuth). Google is public in v0.0.20 (`/provider` `google` row, `fx logout google` works — `delta-v0.0.20.md:60,83`); `login google`, `logout google` and the `/provider` Google rows stay deferred under D4. D5: whether `toolbox`, custom `providers`, `cache_warming`, `experimental.{monitor,workspace_capture}` enter after UI parity.
8. **`D-CTL`** (new — `S`): `--control-dir` lets another program answer approvals. Build CTL-1 as fx does (opt-in, signed, bound to `wait_id`) vs keep it absent as a `user-decision` row. Until it is answered, the flags stay absent.

## Tensions

- `delta-v0.0.20.md:138` maps B11 (macOS Ctrl+C when the terminal stops reading) to T3-10, but its must-change list (`:174`) omits it; T3-10 carries it.
