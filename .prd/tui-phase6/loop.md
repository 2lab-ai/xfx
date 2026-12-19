# TUI Phase 6 — open work for fx v0.0.20

Status: in-progress

## R1 — integration baseline `a6703d38` · 2026-12-19

1. Resolve the Intel macOS check for #106. [R0](loop.done.md) closed only the TOOLCHAIN-PIN
   implementation and drift checks. PREVIEW-P5 owns Rust 1.99.1 candidate checks, publication
   and installation. The preview tag for #98 predates Phase 5 train 16.
2. Start with REPIN and the M2-1 matcher. Use at most two workers, one per unit,
   with a single workflow owner. No feature train merges before REPIN-V0.0.20.
3. Follow the [unit contracts, first traces and ownership](ssot.md). Branch names
   below are planning references. Assign one isolated worktree per unit.
   Each ID maps to its full owned files, scope, gates and negative tests in the SSOT.
   🟡 means in progress, 🔴 unverified or queued, 🚪 decision required. S adds security review.

### PREVIEW-P5 · 2026-12-19 · pending

- [BUNDLE] Candidate `96b28ff5` on `a6703d38` changes only `.github/preview-epoch`.
  Preflight checks on Rust 1.99.1 passed formatting and Clippy (default and fault injection).
  The locked all-targets suite passed 6,083 tests and ignored 8. With fault injection,
  the TUI passed 217 and the library passed 5,153 with 7 ignored. Preview contract checks
  rejected 54 mutants. Path, secret, identity, stub and environment checks passed.
- [LIVE] On the first #106 run, five checks succeeded including the sweep. On Intel macOS,
  [run 48797112053, job 150025078955](https://github.com/2lab-ai/xfx/actions/runs/48797112053/job/150025078955)
  failed at `The @ search still fits inside a frame`. A rerun was requested. Its outcome
  is unverified. Review the job output and `scripts/check-at-search-cost.sh` before
  assigning cause. Keep the performance check in force.
- Require passing CI on the candidate built with 1.99.1. After merge, record
  the merge SHA and publishing run, verify artifacts and checksums, then install through
  the preview tap. Compare `xfx --version` and `xfx status --json` with that merge and
  smoke-test startup. Keep the publication and installation checks pending until observed.

## Gates

- [BUNDLE] `Cargo.toml` uses MSRV 1.96 and all five workflow defaults are 1.99.1.
  Run `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`,
  `cargo test --locked`, and the applicable fault-injection and release smoke checks.
  Serialize suites and sweeps. Keep evidence off-repo
  until sanitized. Record the head, tool versions, command results and unrun cases.
- Run `./scripts/check-no-local-paths.sh`, `./scripts/check-no-secrets.sh`,
  `./scripts/check-no-stubs.sh`, `./scripts/check-xfx-identity.sh` and
  `python3 ./scripts/check-env-reads.py`. Check preview changes with
  `./scripts/check-preview-contract.sh` and `./scripts/test-preview-contract.sh`.
  Harness changes require `./scripts/fxcap/test-sweep.sh` and `./scripts/fxcap/test-capture.sh`.
- After REPIN, use the following command for the full sweep at each epic preview. Run the
  changed surfaces plus `ci-core.txt` per train. Preserve paired captures, comparison sheet
  and checklist. Report unresolved and unmeasured surfaces separately. Set `FX_BIN` to the
  verified v0.0.20 executable and `SWEEP_OUT` to a fresh directory outside the repository.

```sh
./scripts/fxcap/sweep.sh --fx "${FX_BIN:?}" --pin-sha 76a259490ded4102280618a0b710cfc16224197c29ca22c68afc24f070a8201c --jobs 2 --out "${SWEEP_OUT:?}"
```

- Run the gate per unit before review freezes and on the assembled train. Both reviewers
  must return MUST none on the same head in the same round. Security findings have no cap.
  Assemble at most four reviewed units of one epic. Join module declarations and parity
  rows once. Serialize conflicting files. Gate and check CI before merge. One small epoch
  change per completed epic. Follow [the program](../07-fx-parity-program.md) for evidence,
  safety and authorization. No stable release.

## Open evidence gaps outside the unit count

| ID | Status | Scope | Next evidence |
|---|---|---|---|
| PREVIEW-P5 | 🟡 | Open [#106](https://github.com/2lab-ai/xfx/pull/106) on `ci/preview-p5-integration` at `96b28ff5` proposes `p5-integration` over `a6703d38`. | Pass the 1.99.1 candidate checks and Intel job above. Prove publication from the actual merge SHA and run, then verify tap installation and smoke. |
| P4-CARRY | 🔴 | [Phase 4](../tui-phase4/loop.md) still lists receipt, shipping, security findings and KEEP defects. | Reconcile each against the final integration and newer evidence. Retain unverified gaps and superseded surface classifications. |
| P5-CARRY | 🔴 | [Train 16](../tui-phase5/receipts/train-16/sweep-head.md) measured a subset at `2b78aab6`. | Reconcile outstanding rows against integrated captures, retain owners, separate coverage from pass rate and record pin lag. |
| ISSUE-RECONCILE | 🔴 | [Open issues](https://github.com/2lab-ai/xfx/issues) on 2026-12-19 numbered #5, #6, #12, #13, #14, #15, #16, #25, #26 and #27. | Match each issue to its acceptance criteria, implementing change, tests and remaining gaps. Track overlap with earlier phases and the 54 units without double-counting or inferring closure. |

## Open units

| ID | Status | Tag | Depends or gate | Branch | Check |
|---|---|---|---|---|---|
| REPIN-V0.0.20 | 🟡 | S | after TOOLCHAIN-PIN merges | `p6/repin-v0.0.20` | Verify hashes, migrate 29 scenarios, reconcile inventory, reports and owner rows. |
| TOOLCHAIN-BUMP | 🔴 | — | after REPIN-V0.0.20 merges and PREVIEW-P5 proves Rust 1.99.1 publication | `p6/toolchain-bump` | Select the same 1.100+ compiler in all five workflows. |
| T3-1 | 🔴 | S | — | `p6/t3-1-sanitize-mask` | Escape controls and mask split secrets, including adjacent URLs. |
| C5-1 | 🔴 | S | — | `p6/c5-1-perm-deny-webfetch` | Denied and unapproved calls cause no effect. |
| C5-2 | 🔴 | S | — | `p6/c5-2-url-secret-cloexec` | Reject invalid authorities, wipe secrets and close inherited descriptors. |
| M2-1 | 🟡 | — | — | `p6/m2-1-fuzzy-match` | Verify R1–R12 ranking and filtering including /mdl → /model. |
| A4-2 | 🔴 | — | — | `p6/a4-2-session-index` | Check stamps, cancellation, backfill and 5,000-session latency. |
| M2-2 | 🔴 | — | M2-1, A4-2 | `p6/m2-2-menu-frame` | Share frame and matcher across seven menus with live queries. |
| M2-6 | 🔴 | — | — | `p6/m2-6-file-picker` | Recover missing folders, order recent files and measure 100k paths. |
| SH-M1 | 🔴 | S | other units of `M1` | `p6/sh-m1` | Restore draft and images on dismissal and print resume instructions. |
| M2-3 | 🔴 | — | M2-1 | `p6/m2-3-model-menu` | Fold model variants, retain speed and effort, align credits and facts. |
| M2-4 | 🔴 | — | M2-1 | `p6/m2-4-usage-effort` | Filter effort and usage live, recover selection and report empty plans. |
| M2-5 | 🔴 | S | T3-1 | `p6/m2-5-input` | Test word and line deletion, chords, paste timeout and secret cleanup. |
| SH-M2 | 🔴 | S | other units of `M2` | `p6/sh-m2` | Wire effort, usage refresh and Ctrl+O return to every menu. |
| TC-1 | 🔴 | S | — | `p6/tc-1-theme` | Parse bounded themes safely, validate schema and retint. |
| TC-2 | 🔴 | S | TC-1 | `p6/tc-2-terminal-env` | Verify color opt-out, dumb terminal refusal and child environment. |
| T3-4 | 🔴 | — | — | `p6/t3-4-tables` | Check boxed, borderless and card layouts, list alignment and safe breaks. |
| TC-3 | 🔴 | S | TC-1, TC-2, T3-4 | `p6/tc-3-palette` | Restrict escapes, retint semantic rows and restore backgrounds. |
| C5-3 | 🔴 | S | TC-1, M2-5 | `p6/c5-3-config` | Migrate compatible settings and validate profile-only shortcuts. |
| SH-TC1 | 🔴 | S | other units of `TC1` | `p6/sh-tc1` | Reload themes atomically, roll back invalid edits and dispatch shortcuts. |
| TC-6 | 🔴 | S | — | `p6/tc-6-copy` | Bound copy targets, clipboard reads and write deadline. |
| TC-8 | 🔴 | S | TC-3, TC-6, M2-5 | `p6/tc-8-clipboard` | Exercise OSC 5522 caps, resync, zeroing and fallback. |
| C5-5 | 🔴 | S | M2-2, TC-6, C5-3 | `p6/c5-5-slash` | Reconcile slash registry, retired aliases, argument and copy picker behavior. |
| SH-TC2 | 🔴 | S | other units of `TC2` | `p6/sh-tc2` | Wire theme, copy and text paste with staleness checks. |
| T3-3 | 🔴 | — | — | `p6/t3-3-compaction` | Track summary progress and elapsed time. |
| T3-5 | 🔴 | — | — | `p6/t3-5-questions` | Preserve Markdown and newlines through resize, reject blank custom answers. |
| T3-2 | 🔴 | S | TC-1, T3-1 | `p6/t3-2-tool-rows` | Group calls and failures, preserve safe links and resume details. |
| T3-6 | 🔴 | — | TC-1, T3-1 | `p6/t3-6-stream` | Render partial Markdown and bound paced updates. |
| SH-T3A | 🔴 | S | other units of `T3A` | `p6/sh-t3a` | Prevent lost or duplicate rows during resize, resume and partial writes. |
| T3-7 | 🔴 | — | T3-1, T3-3 | `p6/t3-7-transcript` | Verify compact call rows, clocks and archived pages. |
| T3-8 | 🔴 | S | T3-1 | `p6/t3-8-trace` | Write redacted JSONL atomically without delaying quit. |
| T3-9 | 🔴 | — | T3-1 | `p6/t3-9-retry` | Preserve retry count, join typed messages and cancel without resending. |
| T3-10 | 🔴 | S | TC-3, TC-8 | `p6/t3-10-terminal` | Check delayed cursor responses, restore sequences and stalled output. |
| SH-T3B | 🔴 | S | other units of `T3B` | `p6/sh-t3b` | Wire retry, interruption, terminal reports and archive prewarm. |
| C5-7 | 🔴 | S | C5-3, TC-1 | `p6/c5-7-config-cli` | Enforce writable settings, theme validation and origin reporting. |
| C5-8 | 🔴 | — | C5-7 | `p6/c5-8-completion` | Generate offline completion for three shells. |
| A4-1 | 🔴 | S | C5-3 | `p6/a4-1-home` | Validate profile root, preserve check-only permissions and record D8. |
| A4-3 | 🔴 | S | A4-2 | `p6/a4-3-sessions` | Verify live sessions, forks, current agent and bounded tails. |
| A4-4 | 🔴 | S | C5-2, M2-2 | `p6/a4-4-mcp` | Validate configuration, reload and surface connection progress. |
| A4-5 | 🔴 | S | A4-4 | `p6/a4-5-shared-mcp` | Authenticate local owner peers and enforce idle shutdown. |
| A4-6 | 🔴 | S | A4-4, A4-3 | `p6/a4-6-mcp-call` | Bind calls to live permissions, reject stale capability and isolate children. |
| A4-11 | 🔴 | S | M2-2, A4-3 | `p6/a4-11-resume-folder` | Confirm folder change and prove cancellation preserves the current folder. |
| SH-RT1 | 🔴 | S | other units of `RT1` | `p6/sh-rt1` | Wire folder choice and MCP activity. |
| A4-8 | 🔴 | S | C5-3 | `p6/a4-8-profiles` | Contain project profiles and restore the stopped session’s profile. |
| A4-9 | 🔴 | S | A4-8, SH-T3B | `p6/a4-9-agents` | Enforce depth and mode bounds, resume, stop and wait behavior. |
| A4-10 | 🔴 | S | A4-9, SH-T3B | `p6/a4-10-instances` | Keep model, draft and permission choices isolated across instances. |
| SH-RT2 | 🔴 | S | other units of `RT2` | `p6/sh-rt2` | Wire instances, agents menu and wait cards. |
| A4-7 | 🚪 | S+D | `D-A4-1` | `p6/a4-7-trust` | Resolve trust binding before hook engine and notices. |
| C5-6 | 🚪 | D | `D1`, `D6` | `p6/c5-6-grammar` | Resolve setup migration and usage exits before changing grammar. |
| C5-9 | 🚪 | S+D | `D6`, `D9` | `p6/c5-9-doctor` | Resolve doctor areas and exits before checks and fixes. |
| C5-10 | 🚪 | D | `D7` | `p6/c5-10-ask` | Resolve JSON and stream compatibility before changing ask. |
| C5-11 | 🚪 | S+D | `D4`, `D5` | `p6/c5-11-providers` | Resolve provider scope and verify key changes before sending. |
| CTL-1 | 🚪 | S+D | `D-CTL` | `p6/ctl-1-control` | Resolve external control, reject mismatched approvals and invalid keys. |

## Queue and train boundaries (up to two workers)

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

Start TOOLCHAIN-BUMP in the first free slot only after REPIN-V0.0.20 merges and PREVIEW-P5 proves Rust 1.99.1 publication. It touches only workflow toolchain lines. Each step needs its units' dependencies merged (`ssot.md` Depends columns) and no file shared with an unmerged unit (`ssot.md` §Ownership rules). Keep each train in one epic of at most seven units. Open one shell slice at a time.

## Open decision gates (blocking only the gated lane)

Ask at the blocking point, at most seven decisions per batch (`ssot.md` §Decision Gates; `07:58`):
- `D1` (`xfx setup` -> `xfx provider` vs keep `xfx setup`)
- `D-A4-1` (`/trust` per-entry SHA-256 binding vs `enableAllProjectMcpServers`; status quo holds)
- `D6` (usage exit `2`, `doctor` exit `1`)
- `D7` (`xfx ask --json` one final object + `--stream-events`)
- `D8` (`~/.xfx` check-never-repair vs `go-w` repair; status quo holds, blocks nothing)
- `D9` (`xfx doctor` 8-area model)
- `D4`/`D5` (cloud/OAuth/Vercel deferred, Google included though public in v0.0.20; `toolbox` + local extensions)
- `D-CTL` (external control channel `--control-dir`; absent until answered)
