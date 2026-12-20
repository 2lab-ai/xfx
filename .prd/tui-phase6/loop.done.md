# TUI Phase 6 — completed work

Append-only record for [the open driver](loop.md). Each measurement belongs to the stated revision.

## R0 — closed 2026-12-19

One implementation merged in #105 at `a6703d38`. This entry covers step 0a only.
The publication and installation check remains open as PREVIEW-P5.

### Closed rows

| ID | Status | Scope | Verification Evidence | Last Measured |
|---|---|---|---|---|
| TOOLCHAIN-PIN | ✅ | Install and select Rust 1.99.1 in all five workflows and reject drift. | #105, `a6703d38`. [Contract tests](receipts/toolchain-1100/README.md) record 54 rejected mutants and two accepted alternative spellings. | 2026-12-19 |

### Round section

Step 0a compared the `rustup toolchain install` and `rustup default`
lines in ci, preview, release, sweep and sweep-full at the merge. All five select 1.99.1.
The [recorded checks](receipts/toolchain-1100/README.md) cover the workflow contract.
The separate [timeout change](receipts/ci-x86-timeout/README.md) is part of the same train.
This entry makes no new build, publication, installation or parity claim.

## R1 — closed 2026-12-21

Seven implementation units and two delivery checks closed through #111 at `ddc0b7c3`. With R0 this accounts for 8/54 units. The S preview, a build-gate correction, partial #114 and outstanding differences carry into R2.

### Closed rows

| ID | Status | Scope | Verification Evidence | Last Measured |
|---|---|---|---|---|
| PREVIEW-P5 | ✅ | Phase 5 preview delivery | [#106](receipts/p5-integration/README.md) at `774bf1c6`. Public release, all four archive checksums and sweep verified. Host evidence is excluded. | 2026-12-19 |
| P5-CARRY | ✅ | Measure the complete integration on the old pin | [444 scenarios](receipts/p5-integration/sweep.md) at #106. 1,723/2,468 pairs matched. 745 unresolved in P5-DIFFS. | 2026-12-19 |
| REPIN-V0.0.20 | ✅ | Verify both hashes, migrate scenarios and inventory | [#108](receipts/repin-v0.0.20/README.md) at `81c81f37`. Initial subset 112/446 scenarios. 162/634 pairs matched. | 2026-12-19 |
| T3-1 | ✅ | Mask split secrets and escape terminal controls | [#109](receipts/t3-1/README.md) at `3ebaff69`. T3-6 and T3-7 retain timing and transcript layout. | 2026-12-19 |
| C5-1 | ✅ | Deny at dispatch and narrow web fetch grants | [#112](receipts/s-permissions/README.md) at `18fad301`. Denied commands and unanswered asks had no effect. | 2026-12-20 |
| C5-2 | ✅ | Validate authorities, protect secrets and inherited descriptors | [#112](receipts/s-permissions/README.md) at `18fad301`. Eight bad endpoints, cancellation and descriptor probes. | 2026-12-20 |
| TOOLCHAIN-BUMP | ✅ | Select 1.100.1 in all five workflows | [#110](receipts/toolchain-bump/README.md) at `8f9f9f9e`. DEP-INFO separately tracks an exception introduced in the same PR. | 2026-12-20 |
| A4-2 | ✅ | Stamp and cache the session list, recover missing counts on writable resume | [#113](receipts/a4-2/README.md) at `634e50c1`. 5,000-session median 61.71 ms. SH-M1 owns cancellation from the picker. | 2026-12-20 |
| M2-1 | ✅ | Rank and filter with the shared matcher | [#111](receipts/m2-1/README.md) at `ddc0b7c3`. 41,733 single matches and 1,182 lists agree. M2-2 owns the visible slash popup. | 2026-12-21 |

### Round section (as it was in loop.md)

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

### Observed outcome

The Intel check passed on remeasurement. [Publication](https://github.com/2lab-ai/xfx/actions/runs/50475774857) and [the full sweep](https://github.com/2lab-ai/xfx/actions/runs/50475774815) ran from the merge.
#108 switched the reference before feature merges. The observed run for
#111 at `4bf59d73` passed [CI](https://github.com/2lab-ai/xfx/actions/runs/50635963897)
and [Sweep](https://github.com/2lab-ai/xfx/actions/runs/50635963892). The PTY test quit
after checking the editor while the model could still be working.
#114 at `a468a93f` contains a partial file-index change only. Its recorded
test count is insufficient evidence for the complete M2-6 behavior.

## R2 — closed 2026-12-21

Three M1 units, the dep-info regression and the S preview delivery closed after #115 and #117.

### Closed rows

| ID | Status | Scope | Verification Evidence | Last Measured |
|---|---|---|---|---|
| DEP-INFO | ✅ | Strict Cargo dep-info evidence for every entry point | #115 `d1c3fb8c9`, 144 fixtures on 1.99.1/1.100.1, 52 probes and hosted CI | 2026-12-21 |
| PREVIEW-S | ✅ | Preview-only S integration delivery | #117 merged `dcea59ca6`, published tag and tap, five assets, CLI 47/47, TUI 1,167/1,167, profile replay 29/29 | 2026-12-21 |
| M2-2 | ✅ | Shared menu frame and live catalog queries | #120 branch `96316f793`, 5,195 library tests, 115 focused tests and Clippy | 2026-12-21 |
| M2-5 | ✅ | Input editing and delayed paste quarantine | `2e0a26e6`, 6,154 default, 5,206 fault library, 217 fault TUI, 137 focused, smoke 47/47 and 1,167/1,167 | 2026-12-21 |
| M2-6 | ✅ | File index fallback, recent ordering and files-only cap | `3b4a8e4d`, 121 focused, 33/33 picker pairs and receipt screens | 2026-12-21 |

### Round section

R2 closed the strict build regression before the S preview. M2-6 and M2-5 remained isolated until their receipts and independent reviews were complete. M2-2 uses `menu_frame.rs` and updates all non-MCP catalog surfaces from the live composer query. MCP migration and SH-M2 remain open.
