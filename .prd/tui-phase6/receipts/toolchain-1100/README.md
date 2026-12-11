---
title: TOOLCHAIN-1100 receipt
type: receipt
tags: [xfx, ci, toolchain, phase6]
---

# TOOLCHAIN-1100: every workflow builds with ci.yml's Rust 1.99.1

Branch `p6/toolchain-1100` on main `2e84fe75`. No Rust file changes.

## Why

- **PR #101 pinned ci.yml only.** ci.yml installs `1.99.1`
  (`.github/workflows/ci.yml:128-129`). Its receipt,
  `.prd/tui-phase5/receipts/ci-toolchain-pin/README.md`, records that `stable`
  moved to 1.100.0 (rustup date 2026-11-12). ci.yml's Lints then failed
  `-D warnings` with `clippy::needless_range_loop` at `src/mcp/era.rs:449`.
- **Four workflows still floated on `stable`** at `2e84fe75`:
  - `preview.yml:279-280` and `release.yml:49-50`. Both run
    `cargo clippy --locked --all-targets -- -D warnings`. For preview.yml this
    is the build job's Lints (`preview.yml:299-300`).
  - `sweep.yml:133-134` and `sweep-full.yml:70-71`. These only build.
- So a preview or a release was built and linted with whatever `stable` was on
  that day, not with the compiler the CI gate passed on.
- **The contract held the float in place.** `scripts/check-preview-contract.sh:604-605`
  required `rustup toolchain install stable` in preview's build job.
- The last epoch bump is `afeaea7c` (#98, 2026-11-11). Its preview is the last
  one published, per the CI-TOOLCHAIN-PIN receipt.

## 1.100.1, measured by the dispatcher (not re-run in this unit)

On 2026-12-11, on a fresh clone of origin/main `2e84fe75`, with
`rustc 1.100.1 (20ddd0171 2026-11-25)`:

- `cargo fmt --check`: rc 0
- `cargo clippy --locked --all-targets -- -D warnings`: rc 0
- `cargo clippy --locked --all-targets --features fault-injection -- -D warnings`: rc 0

So the 1.100.0 failure that PR #101 recorded does not reproduce on 1.100.1.
The loop is unchanged: `git diff --stat afeaea7c 2e84fe75 -- src/mcp/era.rs`
is empty. The later move to 1.100+ needs no lint fix at this head. Its cost is
moving the local gate toolchains.

## Why 1.99.1, not 1.100.1

The decision is one compiler for every workflow, and none floating. 1.99.1 is
ci.yml's pin. **The move to 1.100+ is deferred to a later, separate unit.**
That unit changes ci.yml's two lines and these eight together. Neither script
below needs an edit for it: the contract reads the pin from ci.yml, and each
mutant reads it from the workflow it breaks.

## The change

**Workflows.** Eight lines are edited in place, `stable` to `1.99.1`:
`preview.yml:279-280`, `release.yml:49-50`, `sweep.yml:133-134` and
`sweep-full.yml:70-71`.
- No line is added or removed, and each line keeps its components.
- `git diff --numstat` is `2 2` for each file.
- preview.yml:277 and release.yml:47 were already named "Install the pinned
  toolchain", and that name is now true.
- sweep.yml:131 and sweep-full.yml:68 are named "Install the toolchain",
  which stays true.
- No other comment in these files speaks about the toolchain. Their other
  `stable` hits are about the release channel (`release.yml:87`,
  `preview.yml:822`).

**`scripts/check-preview-contract.sh`.** The `stable` check is replaced by a
new "toolchain" section that sits before "native build". It reads `ci.yml`
from the tree under check (`$tree/.github/workflows`, the same directory the
other-workflow checks read), never from this repository.
- ci.yml is parsed as YAML. Its run text has comment lines stripped, as every
  other assertion does.
- It must contain exactly one `rustup toolchain install <v>` line, and `<v>`
  must be an exact `N.N.N`.
- A missing or unparseable ci.yml is a named failure.
- **Every other workflow** is checked, in every job: each `*.yml` or `*.yaml`
  in that directory except ci.yml, so preview, release, sweep and sweep-full
  today, plus any added later.
  - Every `rustup toolchain install` and `rustup default` must name exactly
    `<v>`.
  - No floating channel is allowed: `stable`, `beta` or `nightly`, alone or
    with a host suffix. A dated toolchain such as `nightly-2026-11-01` is not
    a channel.
  - A workflow with no such line has nothing to check.
  - The toolchains are the command's words that are neither an option nor the
    value of `--profile`, `-c`/`--component` or `-t`/`--target`. So
    `install --profile minimal 1.99.10` is read as 1.99.10.
  - Each message names the file, e.g. `sweep.yml installs 1.98.0, not ci.yml's
    toolchain 1.99.1`.
- **Preview's build job** must also run `rustup toolchain install <v>` and
  `rustup default <v>`, and may name no channel in either command, with its
  own "a build job ..." messages. The match is on the whole version: `1.99.1`
  does not match `1.99.10`.
- Both checks use one floating-channel rule and one parser.

**`scripts/test-preview-contract.sh`.** `mutate()` takes an optional third
argument, the workflow file. It defaults to preview.yml, so the existing rows
are unchanged. A row may carry that file as a third field. The loop's "left
unchanged" check compares that file. Six mutants are added. Each reads the
current pin from the file it breaks:

| mutant | file | edit | expected message |
|---|---|---|---|
| `toolchain-stable` | preview.yml | `rustup toolchain install <pin>` to `stable` | `a build job installs the floating channel stable` |
| `toolchain-other-version` | preview.yml | `rustup toolchain install <pin>` to `1.98.0` | `a build job does not install ci.yml's toolchain` |
| `default-stable` | preview.yml | only `rustup default <pin>` to `stable` | `a build job does not make ci.yml's toolchain` |
| `release-stable` | release.yml | `rustup toolchain install <pin>` to `stable` | `release.yml installs the floating channel stable` |
| `sweep-other-version` | sweep.yml | `rustup toolchain install <pin>` to `1.98.0` | `sweep.yml installs 1.98.0, not ci.yml's toolchain` |
| `sweep-full-default-stable` | sweep-full.yml | only `rustup default <pin>` to `stable` | `sweep-full.yml makes the floating channel stable its default` |

## Other failures, run by hand (no mutant holds them)

Most of these cases edit ci.yml or add a workflow, which the mutant rows do
not do. The rest probe edges of the parser. Each was run once, against the
script in its final form, on a scratch copy built the way `tree_for` builds
them. Appended commands were added to preview's `rustup default` line.

| case | result |
|---|---|
| ci.yml installs `stable` | rc 1, `ci.yml installs the toolchain "stable", not an exact N.N.N release` |
| ci.yml installs `1.99` | rc 1, the same message with `"1.99"` |
| ci.yml gets a second `rustup toolchain install 1.98.0` line | rc 1, ``ci.yml runs `rustup toolchain install` on 2 line(s)`` |
| ci.yml's install line removed | rc 1, `... on 0 line(s) []` |
| ci.yml's install line turned into a comment | rc 1, `... on 0 line(s) []` |
| ci.yml deleted | rc 1, `there is no ci.yml beside the preview workflow` |
| ci.yml not YAML | rc 1, `ci.yml is not YAML this check can read ... so the toolchain it pins is unknown` |
| ci.yml `1.99.10`, the rest `1.99.1` | rc 1: each of preview, release, sweep and sweep-full gets `installs 1.99.1, not ci.yml's toolchain 1.99.10` and `makes 1.99.1 its default, ...`, plus the build job's two messages |
| preview's install `1.99.10`, ci.yml `1.99.1` | rc 1, `preview.yml installs 1.99.10, not ci.yml's toolchain 1.99.1` and `a build job does not install ci.yml's toolchain 1.99.1` |
| `&& rustup toolchain install beta` appended | rc 1, `preview.yml installs the floating channel beta` and `a build job installs the floating channel beta` |
| `&& rustup default stable-x86_64-unknown-linux-gnu` appended | rc 1, `makes the floating channel stable-x86_64-unknown-linux-gnu its default`, in both forms |
| `; rustup toolchain install nightly-2026-11-01` appended | rc 1, `preview.yml installs nightly-2026-11-01, not ci.yml's toolchain 1.99.1`: it is dated, not a channel, but it is not the pin |
| `rustup default 1.99.1 # not stable` (a trailing comment) | rc 0 |
| a `rustup default stable` step added to preview's publish job, not its build job | rc 1, `preview.yml makes the floating channel stable its default` |
| release.yml: `rustup toolchain install --profile minimal 1.99.10 ...` (options first) | rc 1, `release.yml installs 1.99.10, not ci.yml's toolchain 1.99.1` |
| a new `extra.yaml` with `rustup toolchain install 1.98.0` and `rustup default beta` | rc 1, `extra.yaml installs 1.98.0, ...` and `extra.yaml makes the floating channel beta its default` |
| a new `plain.yml` with no rustup line | rc 0 |
| unmodified copy | rc 0 |

## Gates

Each gate was run in this branch's worktree on these files in their final
form, except the two file checks. Those list tracked files only, so they ran
in a scratch clone of the branch with the seven changed files staged, this
README among them.

```
$ ./scripts/check-preview-contract.sh
check-preview-contract: ok (.github/workflows/preview.yml)

$ ./scripts/test-preview-contract.sh     # base 2e84fe75: 35 mutants
test-preview-contract: caught toolchain-stable             a build job installs the floating channel stable
test-preview-contract: caught toolchain-other-version      a build job does not install ci.yml's toolchain
test-preview-contract: caught default-stable               a build job does not make ci.yml's toolchain
test-preview-contract: caught release-stable               release.yml installs the floating channel stable
test-preview-contract: caught sweep-other-version          sweep.yml installs 1.98.0, not ci.yml's toolchain
test-preview-contract: caught sweep-full-default-stable    sweep-full.yml makes the floating channel stable its default
test-preview-contract: ok (41 mutants caught; the unbroken copy passes)

$ actionlint .github/workflows/*.yml     # actionlint 1.7.12
(no output, rc 0)

$ ./scripts/test-early-stop.sh
test-early-stop: ok (15 cases)

$ bash -n scripts/check-preview-contract.sh; bash -n scripts/test-preview-contract.sh
(no output, rc 0 each)

$ ./scripts/check-no-local-paths.sh
check-no-local-paths: ok (26132 tracked file(s) scanned; 8 marked fixture line(s), 84 placeholder line(s); 0 symlink(s))

$ ./scripts/check-no-secrets.sh
check-no-secrets: ok (26132 tracked file(s) scanned)

$ ./scripts/test-gate-env.sh             # it reads every workflow
test-gate-env: ok (95 cases)
```

## Not in this unit

- The move to 1.100+. See above.
- The toolchain steps still only print `rustc --version`. They do not assert
  the selected version. That was item 4 (optional) of PR #101's follow-up.
- The contract reads `rustup` commands in run text only. A toolchain chosen
  any other way is not checked, for example an action's `uses:`
  (`dtolnay/rust-toolchain@stable`), `cargo +stable`, `RUSTUP_TOOLCHAIN`, or a
  `rust-toolchain.toml` in the tree. No workflow does any of the first three
  today: a grep of `.github/workflows/*.yml` finds only a comment at
  sweep.yml:139. `git ls-files` lists no `rust-toolchain` or
  `rust-toolchain.toml` file.
