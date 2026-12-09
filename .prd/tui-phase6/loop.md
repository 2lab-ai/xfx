# TUI Phase 6 — Loop Driver (`fx v0.0.19`)

Status: **ready** (Phase 1 Delta Research complete 2026-12-09; Wave 0 & Wave 1 open for per-unit dispatch)
SSOT: `.prd/tui-phase6/ssot.md`
Base: `origin/main` (`2e84fe75`)
Oracle pin: `fx v0.0.19` (`8f46e26e1`, executable sha256 `b2befaab444682b59ca755de9ca53d810cae4476ea67f7776b2439c974bf396e`)

---

## Build & Gate Facts (Verified at `2e84fe75`, 2026-12-09)

- Local toolchain: `rustc 1.99.1`, `cargo 1.99.1` (`Cargo.toml` `rust-version = "1.96"`).
- Repo gates (run on every unit PR before merge):
  - `cargo fmt --check`
  - `cargo clippy --all-targets -- -D warnings`
  - `cargo test --locked` (under `suite-lock.sh`)
  - `./scripts/check-no-local-paths.sh`
  - `./scripts/check-no-secrets.sh`
  - `./scripts/check-no-stubs.sh`
  - `./scripts/check-xfx-identity.sh`
  - `python3 ./scripts/check-env-reads.py`
  - `./scripts/fxcap/test-sweep.sh` & `./scripts/fxcap/test-capture.sh` (when harness files change)
- Parity sweep (after `REPIN-V0.0.19` lands, run under `suite-lock.sh`, `--jobs 2`):
  - `./scripts/fxcap/sweep.sh --fx <v0.0.19-bin> --pin-sha b2befaab444682b59ca755de9ca53d810cae4476ea67f7776b2439c974bf396e --jobs 2 --out <off-repo-dir>`

---

## Round 0 — Wave 0 Open Units (Toolchain & Oracle Repin)

Dispatch first so CI and local sweeps track `fx v0.0.19` cleanly:

| WU | Status | Tag | Branch | Owned Files | Goal |
|---|---|---|---|---|---|
| `TOOLCHAIN-1100` | open | | `p6/toolchain-1100` | `.github/workflows/{ci,preview,release,sweep,sweep-full}.yml` | Pin identical Rust toolchain across all 5 workflows (eliminate `ci.yml` `1.99.1` vs `stable` drift). |
| `REPIN-V0.0.19` | open | `S` | `p6/repin-v0.0.19` | `scripts/fxcap/{ci-fetch.sh,parity-ledger.toml,ledger.py,inventory.py,capture.sh,ci-core.txt,test_*.py}`, `scripts/fxcap/inventory/inventory.cap`, `.github/workflows/sweep*.yml`, 29 migrated scenarios, `UPSTREAM.md` | Repin oracle to `fx v0.0.19`, fix `inventory.py` for `menu_frame` slash popup (`commands` + `↓ N more`), update `capture.sh` `reports` for `.jsonl` + `themefile` + `pbpaste`, update ledger normalizations, migrate 29 broken v0.0.16 scenarios. |

---

## Round 1 — Wave 1 Open Units (Independent Foundations — Zero Overlap, Parallel-Safe)

May be dispatched in parallel immediately (disjoint files, zero user decisions blocking):

| WU | Status | Tag | Branch | Owned Files | Goal |
|---|---|---|---|---|---|
| `TC-1` | open | `S` | `p6/tc-1-theme-core` | `src/theme/*`, `src/markdown/{theme,code_highlight}.rs` | 40+10 theme slots, 4 shipped themes (8 JSONs), native+VS Code parser, schema, FIFO/symlink/1 MiB safety, single-pass `theme_retint`. |
| `TC-6` | open | `S` | `p6/tc-6-copy-targets` | `src/copy_targets.rs`, `src/clipboard.rs`, `src/tui/worker.rs` | `/copy` target extractor (3 replies, shell `$ ` lexer, `[a-z0-9_]` 48-char labels), 5s copy write deadline, `pbpaste`/`xclip -o` `read_text`. |
| `M2-1` | open | | `p6/m2-1-fuzzy-match` | `src/tui/fuzzy_match.rs`, `src/tui/model_search.rs` | Unified R1–R12 ordered-subsequence fuzzy matcher (`Ranking` & `Filter`, `/mdl` -> `/model`). |
| `T3-1` | open | `S` | `p6/t3-1-sanitize-mask` | `src/tui/sanitize.rs`, `src/tui/{bridge,statusline,drawn_wider,notice}.rs` | Canonical `terminal_safe` (`U+061C`, Unicode Tags `U+E0000..=U+E007F`), multi-line/table/URL secret masking, warning glyph `!` -> `⚠`. |
| `T3-3` | open | | `p6/t3-3-compaction-progress` | `src/tui/compaction.rs`, `src/compactor/progress.rs` | Compaction streaming `%`, own 0-based clock (manual & auto), `Context compacted (Xs)` notice. |
| `T3-4` | open | | `p6/t3-4-tables-lists` | `src/tui/blocks.rs`, `src/markdown/block_render.rs`, `src/tui/prose.rs` | 3-tier `table_layout` word-breaking & theme `rule_open`; 3-col right-aligned ordered lists. |
| `T3-5` | open | | `p6/t3-5-md-questions` | `src/tools/question.rs`, `src/tui/question.rs`, `src/markdown/document.rs` | Markdown questions & live-resized resolutions, non-bold selected option, blank custom answer guard. |
| `A4-2` | open | | `p6/a4-2-session-index` | `src/session/index.rs`, `src/session/store.rs` | Checksummed `index.jsonl` with stamp self-heal & cancellable scan for fast `/resume` picker. |
| `C5-1` | open | `S` | `p6/c5-1-perm-deny-webfetch` | `src/permission/rules.rs`, `src/tools/mod.rs` | Global tool-name deny enforced at admission; `web_fetch` wildcard `deny`/`ask` (`"*"`, `"web_fetch"`, `domain:*`). |
| `C5-2` | open | `S` | `p6/c5-2-url-secret-cloexec` | `src/url_authority.rs`, `src/secret.rs`, `src/gateway/mod.rs`, `src/process.rs` | URL space/control/IPv6/port guard, invalid gateway URL warning, zero-on-drop secrets, `CLOEXEC` test. |

---

## Queued Later Waves (Summary — Full Specs in `ssot.md`)

- **Wave 2 (11 units):** `TC-2`, `TC-3`, `M2-2`, `M2-3`, `M2-4`, `T3-2`, `T3-6`, `T3-7`, `T3-8`, `T3-9`, `A4-4`.
- **Wave 3 (11 units):** `M2-5`, `TC-8`, `T3-10`, `C5-3`, `C5-4`, `C5-5`, `TC-5`, `C5-7`, `C5-8`, `SH-1a`, `SH-1b`.
- **Wave 4 (6 units):** `A4-3`, `A4-5`, `A4-6`, `A4-8`, `A4-9`, `A4-10`.
- **Wave 5 (6 decision-gated units, `D`):** `A4-1` (`D2`), `A4-7` (`D-A4-1`), `C5-6` (`D1`/`D6`), `C5-9` (`D6`/`D9`), `C5-10` (`D7`), `C5-11` (`D4`/`D5`).

---

## Open Decision Gates (Not Blocking Waves 0–4)

Ask the user in one concise batch before dispatching Wave 5 (`ssot.md` §Decision Gates):
- `D1` (`xfx setup llmux` -> `xfx provider` vs keep `xfx setup`)
- `D2` (strict `XFX_HOME` / `XFX_THEME` / `~/.xfx` isolation; keep reserved theme value `"fx"`)
- `D-A4-1` (`/trust` per-entry SHA-256 digest binding vs `enableAllProjectMcpServers`)
- `D6` (CLI usage exit code `2` & `doctor` exit code `1`)
- `D7` (`xfx ask --json` single final object + `--stream-events` NDJSON)
- `D8` (`~/.xfx` check-never-repair `0o077` vs read-only `go-w` tighten)
- `D9` (`xfx doctor` 8-area local/network/servers split)
- `D4`/`D5` (keep cloud/OAuth/Vercel Sandbox/Slack/self-updater deferred; scope `toolbox` + local runtime extensions)
