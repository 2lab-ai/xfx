---
title: CI-X86-TIMEOUT receipt
type: receipt
tags: [xfx, ci, timeout, macos, phase6]
---

# CI-X86-TIMEOUT: the x86_64 macOS row has the time a slower runner takes

This is the second unit on branch `p6/toolchain-1100`, after TOOLCHAIN-1100
(`.prd/tui-phase6/receipts/toolchain-1100/README.md`). Its base is `26bbf44d`.
It changes no Rust and no step: three timeouts, their comments, and the mutant
anchors that name one of them.

## Why (measured by the dispatcher, not re-run here)

- **main's CI on `70dbd4a2`** (run 48760307060): the row
  `gate (x86_64-apple-darwin, checks)` was cancelled at exactly 60m00s, in
  step 14. The cancel came from `timeout-minutes: 60` (`ci.yml:30`). Every
  other row passed.
- **That row on `macos-15-intel`, over time:**

  | date | duration |
  |---|---|
  | 2026-11-11 | 25-30 min |
  | 2026-11-16 to 11-23 | 38-57 min |
  | 2026-12-11 | 54 min (PR #104), 60+ min (main, cancelled) |

- **Runner variance, not code growth.** Step 10, `check-env-reads.py`, took
  1489 s (11-23), then 1979 s, then 2450 s (12-11), on near-identical code.
- **The timeout's own intent.** ci.yml's comment (`:26`) says it "is here to
  stop a hung job, not to bound a slow runner".
  - The 11-08 numbers that made the row two jobs still stand: 41.5-53.1 min
    whole, over PRs #78-#83.
  - Each half now takes about what the whole did then.
- **The preview build has less margin still.** The last preview (2026-11-11,
  run 43019311819) built `xfx-macos-x86_64` in 24 min, against
  `timeout-minutes: 45` (`preview.yml:234`).
  - At the 1.2-1.8x slowdown above, that is 24 x 1.2 = 29 to 24 x 1.8 = 43 min.
  - The brief first said 22-43. Its low end does not follow from 24 min x 1.2,
    and the dispatcher accepted 29-43.
- **The release build had the same margin.** release.yml's `package` job
  (`:28`, `timeout-minutes: 45`) runs the full gate on the same four runners,
  `macos-15-intel` among them.
  - Its own comment (`:25-27`) measured 32-33 min for that runner on
    2026-11-04 (PR #29).
  - At the same slowdown, that is 32 x 1.2 = 38 to 33 x 1.8 = 59 min. So a
    `v*` tag could be cancelled the way main's CI was.

## The change

| file | line | before | after |
|---|---|---|---|
| `.github/workflows/ci.yml` | `:30` (gate job) | `timeout-minutes: 60` | `timeout-minutes: 90` |
| `.github/workflows/preview.yml` | `:234`, now `:236` (build job) | `timeout-minutes: 45` | `timeout-minutes: 75` |
| `.github/workflows/release.yml` | `:28` (`package` job) | `timeout-minutes: 45` | `timeout-minutes: 75` |
| `scripts/test-preview-contract.sh` | `:130-140` | 8 anchors `"    timeout-minutes: 45\n"` | `"    timeout-minutes: 75\n"` |

**ci.yml.** The four comment lines above the timeout (`:26-29`) are rewritten
in place: `git diff --numstat` is `5 5`, so no line moves. In order, they say:
1. the timeout stops a hung job and does not bound a slow runner;
2. the whole gate took 41.5-53.1 min (PRs #78-#83, 2026-11-08), hence the two
   `part` jobs;
3. each part took 25-30 min on 11-11, but 54 and 60+ on 12-11;
4. `check-env-reads.py` took 1489 s (11-23), then 2450 s on the same code;
5. so the runner slowed, hence 90.

**preview.yml.** Two comment lines are added above the build job's timeout:
the 24 min build of 2026-11-11 and the 29-43 min projection.
- `git diff --numstat` is `3 1`.
- **So every preview.yml line after `:233` moves down 2.** The TOOLCHAIN-1100
  receipt's preview.yml references (`:277`, `:279-280`, `:299-300`, `:822`)
  are as of `26bbf44d`. On this unit's head they are `:279`, `:281-282`,
  `:301-302` and `:824`.
- No script or test names a workflow line number. A `git grep` for
  `preview\.yml:[0-9]` or `ci\.yml:[0-9]` over `scripts`, `tests`, `src`,
  `.github` and `docs` finds only fixture text in `tests/tool_loop.rs:1437`.
- preflight's (`:64`) and publish's (`:411`, was `:409`) `timeout-minutes: 20`
  are untouched.

**release.yml.** The three comment lines above the `package` job's timeout
(`:25-27`) are rewritten in place. In order, they say:
1. the timeout stops a hung job and does not bound a slow runner;
2. x86_64 macOS ran the full gate in 32-33 min (2026-11-04, PR #29);
3. at the 1.2-1.8x slowdown that runner has shown since (ci.yml's gate), that
   is 38-59 min, hence 75.

- `git diff --numstat` is `4 4`, so no release.yml line moves. The
  TOOLCHAIN-1100 receipt's release.yml references (`:47`, `:49-50`, `:87`)
  still hold.
- The `publish` job's `timeout-minutes: 15` (`:129`) is untouched. It runs on
  `ubuntu-24.04` (`:128`), not on macos-15-intel with the gate.

**test-preview-contract.sh.** Four mutants insert an `env:` block after the
build job's `timeout-minutes` line:
- `key-without-environment`
- `build-whole-context`
- `build-bracket-key`
- `build-brace-literal`

Their anchors move from 45 to 75. `75` occurs once in preview.yml (20, 75,
20), so each still lands exactly once. All four are caught in the gate run
below.

**Readers that do not change:**
- `scripts/check-preview-contract.sh` checks no timeout. A `grep -i timeout`
  finds nothing, and the same is true of `scripts/test-gate-env.sh`.
- `scripts/fxcap/test_ci_sweep.py` reads only sweep.yml and sweep-full.yml
  (`WORKFLOWS`, `:442`). It asserts sweep's timeout (`:522`) and no other.

## Gates

There were two runs.

The first was before release.yml joined the unit, on ci.yml, preview.yml and
test-preview-contract.sh in their final form:
- every gate below ran;
- the two file checks ran in a scratch clone with those files and this README
  staged.

The second was after the release.yml edit, and is the light set:
- actionlint;
- the contract check and its mutant test;
- test-gate-env.sh.

No script changed between the two runs. The dispatcher runs the file checks
on the final combined head.

```
# second run, after the release.yml edit
$ actionlint .github/workflows/*.yml     # actionlint 1.7.12, five workflows
(no output, rc 0)

$ ./scripts/check-preview-contract.sh
check-preview-contract: ok (.github/workflows/preview.yml)

$ ./scripts/test-preview-contract.sh
test-preview-contract: ok (47 mutants caught; the unbroken copy and 2 other spelling(s) of the pin pass)

$ ./scripts/test-gate-env.sh
test-gate-env: ok (95 cases)

# first run
$ ./scripts/check-preview-contract.sh
check-preview-contract: ok (.github/workflows/preview.yml)

$ ./scripts/test-preview-contract.sh     # 26bbf44d: 47 mutants, 2 spellings
test-preview-contract: caught key-without-environment      build reads TAP_PUSH_KEY under environment nil
test-preview-contract: caught build-whole-context          the jobs reading secrets are ["build", "publish"]
test-preview-contract: caught build-bracket-key            the jobs reading secrets are ["build", "publish"]
test-preview-contract: caught build-brace-literal          the jobs reading secrets are ["build", "publish"]
test-preview-contract: ok (47 mutants caught; the unbroken copy and 2 other spelling(s) of the pin pass)

$ ./scripts/test-gate-env.sh
test-gate-env: ok (95 cases)

$ actionlint .github/workflows/*.yml     # actionlint 1.7.12, five workflows
(no output, rc 0)

$ ./scripts/test-early-stop.sh
test-early-stop: ok (15 cases)

$ bash -n scripts/check-preview-contract.sh; bash -n scripts/test-preview-contract.sh
(no output, rc 0 each)

$ python3 -I scripts/fxcap/test_ci_sweep.py
Ran 28 tests in 23.556s
OK

$ ./scripts/check-no-local-paths.sh
check-no-local-paths: ok (26133 tracked file(s) scanned; 8 marked fixture line(s), 84 placeholder line(s); 0 symlink(s))

$ ./scripts/check-no-secrets.sh
check-no-secrets: ok (26133 tracked file(s) scanned)
```

## Not in this unit

Nothing. The release.yml timeout, first reported here as left out, was
brought into the unit (above).
