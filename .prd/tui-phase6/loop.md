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
2. Each unit: one worker, one worktree, one external review — one review event that closes when both engines return MUST none on the same head in the same round (`07:54`); `S` adds a security review with no round cap. The review closes at a frozen head, or the unit misses the train.
3. The epic's train assembler takes up to 4 closed units of one epic, adds their `mod` lines and `docs/parity.md` rows at the join, and runs the train gate. A train leaves at 4 units, or before a step whose unit depends on one of its units or owns one of its files; two owners of one file never share a step or a train.
4. Once the units it wires have merged, the assembler writes `SH-<epic>`; after the epic's last train, one preview for the epic (`.github/preview-epoch` bump in its own small merge).

---

## Round 0 — Lane 0: TOOLCHAIN-PIN → preview → REPIN-V0.0.20

| Step | WU | Status | Tag | Branch | Goal |
|---|---|---|---|---|---|
| 0a | `TOOLCHAIN-PIN` | open | | `p6/toolchain-1100` | The toolchain step of all 5 workflows pinned to ci.yml's `1.99.1`; the preview contract ties every workflow's rustup lines to ci.yml's pin (`check-preview-contract.sh:604` flips from `stable`). |
| 0b | preview | after 0a merges | | — | A preview release built on the pinned toolchain, proving `preview.yml` and the contract. |
| 0c | `REPIN-V0.0.20` | open | `S` | `p6/repin-v0.0.20` | Oracle to fx v0.0.20; the three `inventory.py` changes; `capture.sh` reports; ledger normalizations; the 29 broken scenarios; `settings-scrollback` replaced + the `✗ usage: /settings` negative check; owner `[[cause]]` rows for the scenarios `delta-v0.0.20.md` §2 lists. Branches from `main` after 0a. |
| later | `TOOLCHAIN-BUMP` | queued | | `p6/toolchain-bump` | Pin to 1.100+ (1.100.1 measured clean at `2e84fe75`); first free slot after 0c merges, its own train. |

Round 0 holds one worker at a time, so a Round 1 worker may start beside it; no feature train merges before 0c does, so the sweep tracks v0.0.20 before the first feature merge (`07:28`).

## Round 1 — the first two workers: M2-1 and T3-1

| WU | Status | Tag | Branch | Owned files | Goal | Train |
|---|---|---|---|---|---|---|
| `M2-1` | open | | `p6/m2-1-fuzzy-match` | `src/tui/fuzzy_match.rs`, `src/tui/model_search.rs` | R1–R12 ordered-subsequence matcher (`Ranking`, `Filter`, `/mdl` -> `/model`). | `M1` (leaves alone: M2-2..M2-4 wait on it) |
| `T3-1` | open | `S` | `p6/t3-1-sanitize-mask` | `src/tui/sanitize.rs`, `src/tui/{bridge,statusline,drawn_wider,notice}.rs` | Canonical `terminal_safe`, multi-line/table/URL secret masking incl. a URL joined without a space (S5), `!` -> `⚠`. | `S` (leaves alone: M2-5, T3-* wait on it) |

## Round 2 — C5-1 and C5-2 (one S train)

| WU | Status | Tag | Branch | Owned files | Goal | Train |
|---|---|---|---|---|---|---|
| `C5-1` | queued | `S` | `p6/c5-1-perm-deny-webfetch` | `src/permission/rules.rs`, `src/tools/mod.rs` | Tool-name deny at admission; `web_fetch` wildcard `deny`/`ask`. | `S` (C5-1 + C5-2) |
| `C5-2` | queued | `S` | `p6/c5-2-url-secret-cloexec` | `src/url_authority.rs`, `src/secret.rs`, `src/gateway/mod.rs`, `src/process.rs` | URL authority guard, invalid gateway URL warning, zero-on-drop secrets + quoted-key wipe (S4), `CLOEXEC` test. | `S` (C5-1 + C5-2) |

After that train: the `S` foundations preview.

---

## Queue — every step (≤2 workers; the trains listed leave when the step ends)

| Step | Workers | Trains leaving (epic: units) | Preview after |
|---|---|---|---|
| 1 | M2-1, T3-1 | `M1`: M2-1 · `S`: T3-1 | |
| 2 | C5-1, C5-2 | `S`: C5-1 + C5-2 | `S` |
| 3 | A4-2, M2-6 | `M1`: A4-2 + M2-6 | |
| 4 | M2-2, M2-3 | `M1`: M2-2 | |
| 5 | SH-M1, M2-4 | `M1`: SH-M1 | `M1` |
| 6 | M2-5, TC-1 | `M2`: M2-3 + M2-4 + M2-5 · `TC1`: TC-1 | |
| 7 | SH-M2, TC-2 | `M2`: SH-M2 | `M2` |
| 8 | T3-4, TC-6 | `TC1`: TC-2 + T3-4 | |
| 9 | TC-3, C5-3 | `TC1`: TC-3 + C5-3 · `TC2`: TC-6 | |
| 10 | SH-TC1, TC-8 | `TC1`: SH-TC1 | `TC1` |
| 11 | C5-5, T3-3 | `TC2`: TC-8 + C5-5 | |
| 12 | SH-TC2, T3-5 | `TC2`: SH-TC2 | `TC2` |
| 13 | T3-2, T3-6 | `T3A`: T3-3 + T3-5 + T3-2 + T3-6 | |
| 14 | SH-T3A, T3-8 | `T3A`: SH-T3A | `T3A` |
| 15 | T3-7, T3-9 | — | |
| 16 | T3-10, C5-7 | `T3B`: T3-7 + T3-8 + T3-9 + T3-10 · `C`: C5-7 | |
| 17 | SH-T3B, A4-4 | `T3B`: SH-T3B · `RT1`: A4-4 | `T3B` |
| 18 | C5-8, A4-5 | `C`: C5-8 | `C` |
| 19 | A4-1, A4-8 | `RT1`: A4-5 + A4-1 · `RT2`: A4-8 | |
| 20 | A4-3, A4-9 | `RT1`: A4-3 · `RT2`: A4-9 | |
| 21 | A4-10, A4-11 | `RT1`: A4-11 · `RT2`: A4-10 | |
| 22 | A4-6, SH-RT2 | `RT1`: A4-6 · `RT2`: SH-RT2 | `RT2` |
| 23 | SH-RT1 | `RT1`: SH-RT1 | `RT1` |
| gated | as each gate clears: A4-7 (`D-A4-1`), C5-6 (`D1`, `D6`), C5-9 (`D6`, `D9`), C5-10 (`D7`), C5-11 (`D4`, `D5`), CTL-1 (`D-CTL`) | per gate | per gate |

TOOLCHAIN-BUMP takes the first free worker slot after REPIN-V0.0.20 merges (it touches only workflow toolchain lines). Each step needs its units' dependencies merged (`ssot.md` Depends columns) and no file shared with an unmerged unit (`ssot.md` §Ownership rules). Checked by script 2026-12-11: no step or train pairs two owners of a file, every dependency merges first, every train stays in one epic of ≤7 units, one shell slice open at a time.

## Open decision gates (blocking only the gated lane)

Ask the user in one batch before the gated lane (`ssot.md` §Decision Gates; `07:58`):
- `D1` (`xfx setup` -> `xfx provider` vs keep `xfx setup`)
- `D-A4-1` (`/trust` per-entry SHA-256 binding vs `enableAllProjectMcpServers`; status quo holds)
- `D6` (usage exit `2`, `doctor` exit `1`)
- `D7` (`xfx ask --json` one final object + `--stream-events`)
- `D8` (`~/.xfx` check-never-repair vs `go-w` repair; status quo holds, blocks nothing)
- `D9` (`xfx doctor` 8-area model)
- `D4`/`D5` (cloud/OAuth/Vercel deferred, Google included though public in v0.0.20; `toolbox` + local extensions)
- `D-CTL` (external control channel `--control-dir`; absent until answered)

Settled, no longer a gate: former `D2` — the `XFX_*` / `~/.xfx` identity follows from `.prd/01-spec.md:58-59` (`ssot.md` §Settled invariants).
