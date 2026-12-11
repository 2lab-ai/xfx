# TUI Phase 6 — Loop Driver (`fx v0.0.20`)

Status: **ready** — re-baselined to `fx v0.0.20` 2026-12-11; Round 0 open
SSOT: `.prd/tui-phase6/ssot.md` (units, trains, epics, gates)
Base: `origin/main` `2e84fe75` (the facts below were measured here); workers branch from current `main`
Oracle pin: `fx v0.0.20` (`1da8221ca`, executable sha256 `76a259490ded4102280618a0b710cfc16224197c29ca22c68afc24f070a8201c`)

---

## Gates (verified at `2e84fe75`)

- Toolchain: `rustc 1.99.1`, `cargo 1.99.1` (`Cargo.toml` `rust-version = "1.96"`); CI pins `1.99.1` in `ci.yml` only until TOOLCHAIN-PIN merges.
- **Unit gate** (the worker, on the unit's head, before its review freezes) and **train gate** (the dispatcher, once per train, on the assembled head):
  - `cargo fmt --check`
  - `cargo clippy --all-targets -- -D warnings`
  - `cargo test --locked` (under `suite-lock.sh`)
  - `./scripts/check-no-local-paths.sh`
  - `./scripts/check-no-secrets.sh`
  - `./scripts/check-no-stubs.sh`
  - `./scripts/check-xfx-identity.sh`
  - `python3 ./scripts/check-env-reads.py`
  - `./scripts/fxcap/test-sweep.sh` and `./scripts/fxcap/test-capture.sh` (when harness files change)
- Parity sweep (after REPIN-V0.0.20 merges; under `suite-lock.sh`, `--jobs 2`): the changed surfaces + `ci-core.txt` per train; the full sweep at each epic preview.
  - `./scripts/fxcap/sweep.sh --fx <v0.0.20-bin> --pin-sha 76a259490ded4102280618a0b710cfc16224197c29ca22c68afc24f070a8201c --jobs 2 --out <off-repo-dir>`

## Loop (rules: `ssot.md` §Delivery)

1. Dispatch the next units from the queue below: at most 2 workers at a time.
2. Each unit: one worker, one worktree, one external review (`S` adds a security review, no round cap). The review closes at a frozen head, or the unit misses the train.
3. The epic's train assembler takes up to 4 closed units of one epic, adds their `mod` lines at the join, and runs the train gate. A train leaves at 4 units, or before a step whose unit depends on one of its units or owns one of its files; two owners of one file never share a step or a train.
4. Once the units it wires have merged, the assembler writes `SH-<epic>`; after the epic's last train, one preview for the epic (`.github/preview-epoch` bump in its own small merge).

---

## Round 0 — Lane 0: TOOLCHAIN-PIN → preview → REPIN-V0.0.20

| Step | WU | Status | Tag | Branch | Goal |
|---|---|---|---|---|---|
| 0a | `TOOLCHAIN-PIN` | open | | `p6/toolchain-1100` | The toolchain step of all 5 workflows pinned to ci.yml's `1.99.1`; the preview contract ties every workflow's rustup lines to ci.yml's pin (`check-preview-contract.sh:604` flips from `stable`). |
| 0b | preview | after 0a merges | | — | A preview release built on the pinned toolchain, proving `preview.yml` and the contract. |
| 0c | `REPIN-V0.0.20` | open | `S` | `p6/repin-v0.0.20` | Oracle to fx v0.0.20; the three `inventory.py` changes; `capture.sh` reports; ledger normalizations; the 29 broken scenarios; `settings-scrollback` replaced + the `✗ usage: /settings` negative check; owner `[[cause]]` rows for the scenarios `delta-v0.0.20.md` §2 lists. Branches from `main` after 0a. |
| later | `TOOLCHAIN-BUMP` | queued | | `p6/toolchain-bump` | Pin to 1.100+ (1.100.1 measured clean at `2e84fe75`); first free slot after 0c merges, its own train. |

Round 0 holds one worker at a time, so a Round 1 worker may start beside it; no feature train merges before 0c does, so the sweep tracks v0.0.20 before the first feature merge (`07:27`).

## Round 1 — the first two workers: M2-1 and T3-1

| WU | Status | Tag | Branch | Owned files | Goal | Train |
|---|---|---|---|---|---|---|
| `M2-1` | open | | `p6/m2-1-fuzzy-match` | `src/tui/fuzzy_match.rs`, `src/tui/model_search.rs` | R1–R12 ordered-subsequence matcher (`Ranking`, `Filter`, `/mdl` -> `/model`). | M-1 (leaves alone: M2-2..M2-4 wait on it) |
| `T3-1` | open | `S` | `p6/t3-1-sanitize-mask` | `src/tui/sanitize.rs`, `src/tui/{bridge,statusline,drawn_wider,notice}.rs` | Canonical `terminal_safe`, multi-line/table/URL secret masking incl. a URL joined without a space (S5), `!` -> `⚠`. | S-1 (leaves alone: M2-5, T3-* wait on it) |

## Round 2 — C5-1 and C5-2 (one S train)

| WU | Status | Tag | Branch | Owned files | Goal | Train |
|---|---|---|---|---|---|---|
| `C5-1` | queued | `S` | `p6/c5-1-perm-deny-webfetch` | `src/permission/rules.rs`, `src/tools/mod.rs` | Tool-name deny at admission; `web_fetch` wildcard `deny`/`ask`. | S-2 |
| `C5-2` | queued | `S` | `p6/c5-2-url-secret-cloexec` | `src/url_authority.rs`, `src/secret.rs`, `src/gateway/mod.rs`, `src/process.rs` | URL authority guard, invalid gateway URL warning, zero-on-drop secrets + quoted-key wipe (S4), `CLOEXEC` test. | S-2 |

After S-2: the `S` foundations preview.

---

## Queue — Round 3 on (two workers per step, top to bottom; trains per epic)

| Epic | Dispatch steps (`·` = next step) | Trains (≤4, one epic each) | Preview |
|---|---|---|---|
| Menus `M` | A4-2, M2-6 · M2-2, M2-3 · M2-4, M2-5 · SH-M | M-2 A4-2 + M2-6 · M-3 M2-2 + M2-3 + M2-4 + M2-5 · M-4 SH-M | after M-4 |
| Theme `TC` | TC-1, TC-6 · TC-2, T3-4 · TC-3, C5-3 · TC-8, C5-5 · SH-TC | TC-A TC-1 + TC-6 · TC-B TC-2 + T3-4 · TC-C TC-3 + C5-3 · TC-D TC-8 + C5-5 · TC-E SH-TC | after TC-E |
| Transcript `T3` | T3-3, T3-5 · T3-2, T3-6 · T3-7, T3-8 · T3-9, T3-10 · SH-T3 | T-A T3-3 + T3-5 + T3-2 + T3-6 · T-B T3-7 + T3-8 + T3-9 + T3-10 · T-C SH-T3 | after T-C |
| CLI `C` + Runtime `RT` (one queue: they share `src/{cli,app,output}.rs`) | C5-7, A4-4 · C5-8, A4-5 · A4-1, A4-8 · A4-3, A4-9 · A4-10, A4-11 · A4-6, SH-RT | C-A C5-7 · C-B C5-8 · R-A A4-4 · R-B A4-5 + A4-1 + A4-8 · R-C A4-3 + A4-9 · R-D A4-10 + A4-11 · R-E A4-6 + SH-RT | `C` after C-B; `RT` after R-E |
| Gated | as each gate clears: A4-7 (`D-A4-1`), C5-6 (`D1`, `D6`), C5-9 (`D6`, `D9`), C5-10 (`D7`), C5-11 (`D4`, `D5`), CTL-1 (`D-CTL`) | per gate | per gate |

Each step needs its units' dependencies merged (`ssot.md` Depends columns) and no file shared with an unmerged unit (`ssot.md` §Ownership rules); the trains listed for a step leave when it ends. Checked by script 2026-12-11: no step or train pairs two owners of a file, every dependency merges first, every train stays in one epic.

---

## Open decision gates (not blocking Lane 0, `S`, Menus, Theme, Transcript, CLI or Runtime)

Ask the user in one batch before the gated lane (`ssot.md` §Decision Gates; `07:57`):
- `D1` (`xfx setup` -> `xfx provider` vs keep `xfx setup`)
- `D-A4-1` (`/trust` per-entry SHA-256 binding vs `enableAllProjectMcpServers`; status quo holds)
- `D6` (usage exit `2`, `doctor` exit `1`)
- `D7` (`xfx ask --json` one final object + `--stream-events`)
- `D8` (`~/.xfx` check-never-repair vs `go-w` repair; status quo holds, blocks nothing)
- `D9` (`xfx doctor` 8-area model)
- `D4`/`D5` (cloud/OAuth/Vercel deferred, Google included though public in v0.0.20; `toolbox` + local extensions)
- `D-CTL` (external control channel `--control-dir`; absent until answered)

Settled, no longer a gate: former `D2` — the `XFX_*` / `~/.xfx` identity follows from `.prd/01-spec.md:58-59` (`ssot.md` §Settled invariants).
