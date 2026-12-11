---
title: TOOLCHAIN-1100 receipt
type: receipt
tags: [xfx, ci, toolchain, phase6]
---

# TOOLCHAIN-1100: every workflow builds with ci.yml's Rust 1.99.1

Branch `p6/toolchain-1100`. It was cut from main `2e84fe75`. The first commit,
`7da49124`, was rebased onto main `70dbd4a2`, and the review round's fixes
follow it. No Rust file changes.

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
other-workflow checks read), never from this repository. This describes the
script after the review round below.

- **How run text is read.** Each step's `run` is read as the shell reads it.
  First, a backslash before a line's end (and an optional CR) joins the line
  to the next. Then comment lines are dropped, and so is a `#` comment after
  a command.
- **One parser.** It reads every `rustup toolchain install` and
  `rustup default`, ending each at `;`, `&`, `|` or the line's end. A
  command's toolchains are its words that are neither an option nor the value
  of `--profile`, `-c`/`--component` or `-t`/`--target`. The pin, preview's
  build job and every workflow are all read through it.
- **ci.yml's pin.** Each of these is a named problem, so `ci_pin` is never
  nil without one recorded:
  - a missing file;
  - YAML that does not parse;
  - a document that is not a mapping (an empty, comment-only or `null` file
    loads as nil);
  - no `rustup toolchain install` command;
  - install commands that name more or fewer than one distinct toolchain
    between them;
  - a toolchain that is not an exact `N.N.N`.
- **Every workflow, ci.yml included.** This covers each `*.yml` or `*.yaml`,
  in every job.
  - Every `rustup toolchain install` and `rustup default` must name exactly
    the pin.
  - None may name a floating channel: `stable`, `beta` or `nightly`, alone or
    with a host suffix. A dated `nightly-2026-11-01` is not a channel, but it
    is not the pin either.
  - A workflow with no rustup command has nothing to check.
  - Messages name the file, e.g. `sweep.yml installs 1.98.0, not ci.yml's
    toolchain 1.99.1`.
- **The backstop.** It looks at every other `rustup` word, one that does not
  begin `rustup toolchain install` or `rustup default`. If its own command
  names a channel or a version-like word, the check fails. A version-like
  word starts with `N.N`. Its message is ``<file> runs `<command>`, a rustup
  command that names a toolchain but is not ...``.
  - It covers `rustup run stable`, `rustup override set beta`,
    `rustup install 1.98.0`, `rustup update stable`,
    `rustup toolchain add stable` and `rustup-init --default-toolchain nightly`.
  - It leaves alone a `rustup` that names neither, such as
    `rustup component add clippy` or `rustup show`.
  - It does not see anything that does not spell `rustup`; see "Not in this
    unit".
- **Preview's build job** must also contain an install command and a default
  command whose toolchains include the pin. It may name no channel in either,
  and its messages are its own "a build job ...". The match is on the whole
  word, so `1.99.1` is not `1.99.10`, wherever the options put it.

**`scripts/test-preview-contract.sh`.**
- `mutate()` takes an optional third argument, the workflow file. It defaults
  to preview.yml, so the existing rows are unchanged.
- A row may carry that file as a third field. The loop's "left unchanged"
  guard compares that file: ci.yml for the `ci-*` rows.
- Twelve mutants are added, six in each round. Each one that edits a rustup
  line reads the current pin from the file it breaks, so a later pin bump
  leaves them standing.

| mutant | file | edit | expected message |
|---|---|---|---|
| `toolchain-stable` | preview.yml | `rustup toolchain install <pin>` to `stable` | `a build job installs the floating channel stable` |
| `toolchain-other-version` | preview.yml | `rustup toolchain install <pin>` to `1.98.0` | `a build job does not install ci.yml's toolchain` |
| `default-stable` | preview.yml | only `rustup default <pin>` to `stable` | `a build job does not make ci.yml's toolchain` |
| `release-stable` | release.yml | `rustup toolchain install <pin>` to `stable` | `release.yml installs the floating channel stable` |
| `sweep-other-version` | sweep.yml | `rustup toolchain install <pin>` to `1.98.0` | `sweep.yml installs 1.98.0, not ci.yml's toolchain` |
| `sweep-full-default-stable` | sweep-full.yml | only `rustup default <pin>` to `stable` | `sweep-full.yml makes the floating channel stable its default` |
| `release-continued-stable` | release.yml | `rustup \` + newline + `toolchain install stable ...` | `release.yml installs the floating channel stable` |
| `sweep-continued-default-stable` | sweep.yml | `rustup \` + newline + `default stable` | `sweep.yml makes the floating channel stable its default` |
| `ci-default-stable` | ci.yml | only `rustup default <pin>` to `stable` | `ci.yml makes the floating channel stable its default` |
| `ci-second-install` | ci.yml | `; rustup toolchain install stable` appended to the install line | ``ci.yml's `rustup toolchain install` commands name 2 toolchains`` |
| `ci-empty` | ci.yml | the whole file replaced by one comment line | `ci.yml is not a mapping of jobs` |
| `ci-null` | ci.yml | the whole file replaced by `null` | `ci.yml is not a mapping of jobs (it loads as nil)` |

**Spellings that must pass.** A new section in the test builds two copies,
using the same `mutate()`, and requires the check to exit 0 on each. They are
not mutants, and the final line counts them apart:
- `install-options-first` edits ci.yml, preview.yml and release.yml to
  `rustup toolchain install --profile minimal <pin> ...`.
- `default-continued` edits preview.yml and sweep.yml to `rustup \` +
  newline + `default <pin>`.

## Review round 1 (external, gpt-6-astra, two personas): REQUEST_CHANGES

Round 1 reviewed commit `7da49124`. The line numbers are in that commit's
`scripts/check-preview-contract.sh`.

| item | the gap | the fix |
|---|---|---|
| MUST 1 (`:606`) | `rustup \` + newline + `toolchain install stable` (or `default stable`) is one command to the shell. `[ \t]+` could not cross the continuation, so neither was read. | Continuations are joined before any rustup parsing, in every workflow and ci.yml. The backstop refuses any other `rustup` command that names a channel or a version. New mutants: `release-continued-stable` and `sweep-continued-default-stable`. |
| MUST 2 (`:638-648`, `:663`) | ci.yml's own `rustup default stable` passed. A second install after `;` on the install line was not counted, because lines were counted, not commands. | The pin is taken from parsed install commands: exactly one distinct toolchain between them. ci.yml is then held to that pin, and to no channel, by the same per-workflow check as the rest. New mutants: `ci-default-stable` and `ci-second-install`. |
| MUST 3 (`:629,636,660,712`) | An empty, comment-only or `null` ci.yml loads as nil. `unless ci_document.nil?` then recorded nothing and skipped every pin check. | A document that is not a mapping is a problem. Every path that leaves `ci_pin` nil records one. New mutants: `ci-empty` and `ci-null`. These replace the whole file in `mutate()`, not through `once()`. |
| SHOULD (`:646`, `:716`) | `rustup toolchain install --profile minimal 1.99.1 ...` installs the pin. The extractor and the build job's presence regex both refused it. | The separate regexes are gone. The pin and the build job's two presence checks go through the one parser. The positive fixture is `install-options-first`, plus `default-continued` for MUST 1's join. |

**RED before GREEN.** The new test-preview-contract.sh was run against
`7da49124`'s check-preview-contract.sh, in a scratch copy laid out the way
test-gate-env.sh lays out its contract tree. The result is:

```
test-preview-contract: release-continued-stable was not caught: the check exited 0
test-preview-contract: sweep-continued-default-stable was not caught: the check exited 0
test-preview-contract: ci-default-stable was not caught: the check exited 0
test-preview-contract: ci-second-install was not caught: the check exited 0
test-preview-contract: ci-empty was not caught: the check exited 0
test-preview-contract: ci-null was not caught: the check exited 0
test-preview-contract: install-options-first fails the check, but writes the same pin
test-preview-contract: default-continued fails the check, but writes the same pin
test-preview-contract: 8 mutant(s) not caught, 41 caught
```

So each of the six new mutants survives the round-1 script, and both
spellings fail it. `default-continued` fails because the round-1 build-job
regex wanted `rustup default 1.99.1` on one line. The same test passes the
final script: 47 caught and 2 spellings passed (Gates).

## Cases run by hand (no mutant holds them)

These cases probe the edges of the parser, the backstop and ci.yml. They were
rebuilt after the review round and run once, against the script in its final
form, on scratch copies built the way `tree_for` builds them. "Appended"
means added after preview's (or the named file's) `rustup default` on the
same line.

| case | result |
|---|---|
| ci.yml installs `stable` | rc 1, `ci.yml installs the toolchain "stable", not an exact N.N.N release` and `ci.yml installs the floating channel stable` |
| ci.yml installs `1.99` | rc 1, the same "not an exact N.N.N release" message with `"1.99"` |
| ci.yml gets a second line, `rustup toolchain install 1.98.0` | rc 1, ``ci.yml's `rustup toolchain install` commands name 2 toolchains ["1.99.1", "1.98.0"]`` |
| ci.yml gets a second line, `rustup toolchain install 1.99.1` (the same pin) | rc 0: one distinct toolchain |
| ci.yml's install line removed | rc 1, ``ci.yml runs no `rustup toolchain install` command`` |
| ci.yml's install line turned into a comment | rc 1, the same |
| ci.yml whose `jobs` is a list | rc 1, the same |
| ci.yml deleted | rc 1, `there is no ci.yml beside the preview workflow` |
| ci.yml not YAML | rc 1, `ci.yml is not YAML this check can read ... so the toolchain it pins is unknown` |
| ci.yml at `1.99.10` (install and default), the rest at `1.99.1` | rc 1: preview, release, sweep and sweep-full each get `installs 1.99.1, not ci.yml's toolchain 1.99.10` and `makes 1.99.1 its default, ...`, plus the build job's two messages |
| preview's install at `1.99.10`, ci.yml at `1.99.1` | rc 1, `preview.yml installs 1.99.10, not ci.yml's toolchain 1.99.1` and `a build job does not install ci.yml's toolchain 1.99.1` |
| `&& rustup toolchain install beta` appended | rc 1, `preview.yml installs the floating channel beta` and `a build job installs the floating channel beta` |
| `&& rustup default stable-x86_64-unknown-linux-gnu` appended | rc 1, `makes the floating channel stable-x86_64-unknown-linux-gnu its default`, in both forms |
| `; rustup toolchain install nightly-2026-11-01` appended | rc 1, `preview.yml installs nightly-2026-11-01, not ci.yml's toolchain 1.99.1`: it is dated, not a channel, but it is not the pin |
| `rustup default 1.99.1 # not stable` (a trailing comment) | rc 0 |
| a `rustup default stable` step in preview's publish job, not its build job | rc 1, `preview.yml makes the floating channel stable its default` |
| release.yml's install as `--profile minimal 1.99.10 ...` (options first) | rc 1, `release.yml installs 1.99.10, not ci.yml's toolchain 1.99.1` |
| a new `extra.yaml` with `rustup toolchain install 1.98.0` and `rustup default beta` | rc 1, `extra.yaml installs 1.98.0, ...` and `extra.yaml makes the floating channel beta its default` |
| a new `plain.yml` with no rustup command | rc 0 |
| `&& rustup run stable cargo --version` appended in release.yml | rc 1, ``release.yml runs `rustup run stable cargo --version`, a rustup command that names a toolchain but is not ...`` |
| a `rustup override set beta` line added to sweep.yml | rc 1, ``sweep.yml runs `rustup override set beta`, ...`` |
| a `rustup install 1.98.0` line added to sweep-full.yml | rc 1, ``sweep-full.yml runs `rustup install 1.98.0`, ...`` |
| `&& rustup component add clippy` appended in release.yml | rc 0: it names no toolchain |
| a new `crlf.yml` whose double-quoted run is `rustup \`, CR, LF, `default stable` | rc 1, `crlf.yml makes the floating channel stable its default` |
| unmodified copy | rc 0 |

## Gates

These were run after the review round, on the branch rebased onto `70dbd4a2`,
in its worktree, on these files in their final form. The two file checks are
the exception. They list tracked files only, so they ran in a scratch clone
of the branch with this round's three changed files staged, this README among
them.

```
$ ./scripts/check-preview-contract.sh
check-preview-contract: ok (.github/workflows/preview.yml)

$ ./scripts/test-preview-contract.sh     # base 2e84fe75: 35 mutants; 7da49124: 41
test-preview-contract: caught toolchain-stable             a build job installs the floating channel stable
test-preview-contract: caught toolchain-other-version      a build job does not install ci.yml's toolchain
test-preview-contract: caught default-stable               a build job does not make ci.yml's toolchain
test-preview-contract: caught release-stable               release.yml installs the floating channel stable
test-preview-contract: caught sweep-other-version          sweep.yml installs 1.98.0, not ci.yml's toolchain
test-preview-contract: caught sweep-full-default-stable    sweep-full.yml makes the floating channel stable its default
test-preview-contract: caught release-continued-stable     release.yml installs the floating channel stable
test-preview-contract: caught sweep-continued-default-stable sweep.yml makes the floating channel stable its default
test-preview-contract: caught ci-default-stable            ci.yml makes the floating channel stable its default
test-preview-contract: caught ci-second-install            ci.yml's `rustup toolchain install` commands name 2 toolchains
test-preview-contract: caught ci-empty                     ci.yml is not a mapping of jobs
test-preview-contract: caught ci-null                      ci.yml is not a mapping of jobs (it loads as nil)
test-preview-contract: passed install-options-first        ci.yml preview.yml release.yml
test-preview-contract: passed default-continued            preview.yml sweep.yml
test-preview-contract: ok (47 mutants caught; the unbroken copy and 2 other spelling(s) of the pin pass)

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
