---
title: TOOLCHAIN-1100 receipt
type: receipt
tags: [xfx, ci, toolchain, phase6]
---

# TOOLCHAIN-1100: every workflow builds with ci.yml's Rust 1.99.1

The branch was cut from main `2e84fe75`. The first commit, `7da49124`, was
rebased onto main `70dbd4a2`, and review round 1's fixes follow it as
`26bbf44d`. Review round 2's fixes sit on `154caad5`, which also carries the
CI-X86-TIMEOUT and SSOT commits, as `120a9014`; review round 3's sit on that.
No Rust file changes.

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
script after both review rounds below.

- **What it holds, and what it does not (the threat model).**
  - It catches honest drift: a workflow edited back to a channel, to another
    release, or to a rustup command written another way.
  - It is not an evasion boundary. Whoever can edit a workflow can edit this
    check too.
  - It is not a shell parser.
  - These are out of its reach: a command assembled from variables or run
    through `eval`, a toolchain action under `uses:`, `cargo +<toolchain>`,
    `RUSTUP_TOOLCHAIN`, and `rust-toolchain.toml`.
  - Within its reach it fails closed. A command it cannot read is refused,
    not read past. The same paragraph is a comment at the head of the section.
- **How run text is read.**
  - A line whose first non-blank character is `#` is a comment and is dropped
    whole. A backslash at its end continues nothing, as in the shell.
  - Any other line that ends in a backslash (and an optional CR) runs on into
    the next, with both removed, as the shell removes them: `rus\` over `tup`
    is `rustup`.
  - A `#` later in a line is kept, because it may sit inside quotes.
- **Commands and shapes.**
  - Each run text is cut into commands at `;`, `&&`, `||`, `|`, `&` and line
    ends.
  - Every command that contains the substring `rustup` anywhere must have one
    of these shapes, in bare words: letters, digits and `._,:/+=@-` only, so no
    quote, `$`, backtick, backslash or redirection.
    - `rustup toolchain install <toolchain>`, with `--profile`,
      `-c`/`--component` or `-t`/`--target` and a value before or after it,
      and exactly one toolchain;
    - `rustup default <toolchain>`;
    - `rustup component add <component>...`, with no option.
  - Anything else is ``<file>: unrecognised rustup usage `<command>` ``. That
    covers quoted words, `override`, `run`, `update`, `install`,
    `rustup-init`, a path to rustup, an unknown option, a redirection, and a
    comment on the same line.
  - `rustup show`, `rustup --version` and `rustup target add` are not shapes,
    because no workflow runs them (the list is below).
- **ci.yml's pin.** Each of these is a named problem, so `ci_pin` is never
  nil without one recorded:
  - a missing file;
  - YAML that does not parse;
  - a document that is not a mapping (an empty, comment-only or `null` file
    loads as nil);
  - no install command;
  - install commands that name more or fewer than one distinct toolchain
    between them;
  - a toolchain that is not an exact `N.N.N`.
- **Every workflow, ci.yml included.** This covers each `*.yml` or `*.yaml`,
  in every job.
  - Every install and default must name exactly the pin.
  - None may name a floating channel: `stable`, `beta` or `nightly`, alone or
    with a host suffix. A dated `nightly-2026-11-01` is not a channel, but it
    is not the pin either.
  - A workflow with no command that mentions rustup has nothing to check.
  - Messages name the file, e.g. `sweep.yml installs 1.98.0, not ci.yml's
    toolchain 1.99.1`.
  - **A job that installs also makes the pin its default** (review round 3).
    A job whose run text has any `rustup toolchain install` must also have a
    `rustup default <pin>`. If it does not, the message is
    ``<file> job `<job>` installs the pin but never makes it the default``.
    The reason: installing leaves a default the runner already selected in
    place, so the job's bare cargo runs the runner's compiler. A job with no
    rustup command has nothing to check.
- **Preview's build job** must also run an install and a default of the pin.
  It may name no channel in either, and its messages are its own "a build job
  ...". The match is on the whole toolchain word, so `1.99.1` is not
  `1.99.10`, wherever the options put it.

**The shapes in use** (`git grep -n -i rustup -- .github/workflows` at
`154caad5`; every hit in run text is one of the first two shapes):

| shape | used at |
|---|---|
| `rustup toolchain install <pin> --profile minimal --component rustfmt,clippy` | `ci.yml:128`, `preview.yml:281`, `release.yml:49` |
| `rustup toolchain install <pin> --profile minimal` | `sweep.yml:133`, `sweep-full.yml:70` |
| `rustup default <pin>` | `ci.yml:129`, `preview.yml:282`, `release.yml:50`, `sweep.yml:134`, `sweep-full.yml:71` |
| `rustup component add <component>...` | none today. It is in the brief's list and kept; delete it if it stays unused. |

The grep's one other hit, `sweep.yml:140`, is a YAML comment beside a step,
not run text.

**`scripts/test-preview-contract.sh`.**
- `mutate()` takes an optional third argument, the workflow file. It defaults
  to preview.yml, so the existing rows are unchanged.
- A row may carry that file as a third field. The loop's "left unchanged"
  guard compares that file: ci.yml for the `ci-*` rows.
- Nineteen mutants are added: six in the first round, six in review round 1,
  four in review round 2 and three in review round 3.
- Each one that edits a rustup line finds that line and the release it names
  through `rustup_line`. The release is the first word after the verb that is
  neither an option nor an option's value, wherever the options stand. So a
  later pin bump, or a workflow that moves to the options-first spelling,
  leaves the mutants standing (review round 2's SHOULD).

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
| `ci-quoted-default` | ci.yml | `; rustup "default" "stable"` appended to the default line | ``ci.yml: unrecognised rustup usage `rustup "default" "stable"` `` |
| `ci-override-quoted` | ci.yml | `; rustup override set "stable"` appended to the default line | ``ci.yml: unrecognised rustup usage `rustup override set "stable"` `` |
| `ci-comment-hidden` | ci.yml | `; printf '%s\n' ' # setup'; rustup default stable` appended to the default line | ``ci.yml makes the floating channel stable its default (`rustup default stable`)`` |
| `ci-split-identifier` | ci.yml | a line `rus\` + newline + `tup default stable` after the default line | ``ci.yml makes the floating channel stable its default (`rustup default stable`)`` |
| `release-default-dropped` | release.yml | the `rustup default <pin>` line deleted | ``release.yml job `package` installs the pin but never makes it the default`` |
| `sweep-default-dropped` | sweep.yml | the `rustup default <pin>` line deleted | ``sweep.yml job `sweep` installs the pin but never makes it the default`` |
| `options-first-stable` | release.yml | the install rewritten options-first (as `install-options-first`), then its toolchain to `stable` | ``release.yml installs the floating channel stable (`rustup toolchain install --profile minimal --component rustfmt,clippy stable`)`` |

**Spellings that must pass.** A new section in the test builds two copies,
using the same `mutate()`, and requires the check to exit 0 on each. They are
not mutants, and the final line counts them apart:
- `install-options-first` edits ci.yml, preview.yml and release.yml to
  `rustup toolchain install <options> <pin>`, with the toolchain last.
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
regex wanted `rustup default 1.99.1` on one line. The same test passed the
round-1 script: 47 caught and 2 spellings passed.

## Review round 2 (external, gpt-6-astra, aligned): REQUEST_CHANGES

Round 2 reviewed `26bbf44d`. It confirmed three things:
- every round-1 item is closed;
- the six round-1 mutants and both spellings target what they claim;
- the real ci.yml is not failed falsely.

The line numbers below are in the head the review read.

| item | the gap | the fix |
|---|---|---|
| MUST 1 (`:602`, `:670-677`), quoting | `rustup "default" "stable"` and `rustup override set "stable"` escaped both the parser and the backstop. | The parser and the backstop are both replaced by the shape allowlist above. Any command that mentions rustup and is not an allowed shape, in bare words, is "unrecognised rustup usage". New mutants: `ci-quoted-default` and `ci-override-quoted`. |
| MUST 2a (`:609-610`), trailing comment | `printf '%s\n' ' # setup'; rustup default stable`: the trailing-comment regex cut from ` # setup'` on and removed the executable default. | Only whole lines whose first non-blank character is `#` are dropped. A later `#` is kept, so a command beside it is read (or refused). New mutant: `ci-comment-hidden`. |
| MUST 2b (`:609-610`), continuation | `rus\` + newline + `tup default stable`: the shell removes the backslash-newline and runs `rustup`, but the round-1 join put a space there. | A backslash-newline (with an optional CR) is removed, not replaced, on any line that is not a comment line. New mutant: `ci-split-identifier`. |
| SHOULD (`test-preview-contract.sh:92-95`) | `pinned.()` read only `rustup <verb> <release>`, so a workflow that moved to the options-first spelling would abort the mutants. | `rustup_line` finds the release wherever the options stand, and every rustup mutant edits through it. |

**The decision, from the dispatcher:** close the class fail-closed, and do
not build a shell parser. The threat model above is the reason. Edits that
the shell runs the same but that the shapes do not read are refused, not
followed. Two hand cases below show the cost: a trailing comment, and a
redirect on a `rustup default` line.

**RED before GREEN.** The round-2 test-preview-contract.sh was run against
`26bbf44d`'s check-preview-contract.sh, in the same scratch layout as round
1. The result is:

```
test-preview-contract: ci-quoted-default was not caught: the check exited 0
test-preview-contract: ci-override-quoted was not caught: the check exited 0
test-preview-contract: ci-comment-hidden was not caught: the check exited 0
test-preview-contract: ci-split-identifier was not caught: the check exited 0
test-preview-contract: 4 mutant(s) not caught, 47 caught
```

So each of the four survives the round-1 script, while its 47 mutants and
both spellings still pass. The same test against this round's script:

```
test-preview-contract: caught ci-quoted-default            ci.yml: unrecognised rustup usage `rustup "default" "stable"`
test-preview-contract: caught ci-override-quoted           ci.yml: unrecognised rustup usage `rustup override set "stable"`
test-preview-contract: caught ci-comment-hidden            ci.yml makes the floating channel stable its default (`rustup default stable`)
test-preview-contract: caught ci-split-identifier          ci.yml makes the floating channel stable its default (`rustup default stable`)
test-preview-contract: ok (51 mutants caught; the unbroken copy and 2 other spelling(s) of the pin pass)
```

## Review round 3 (external, gpt-6-astra, aligned): REQUEST_CHANGES

Round 3 reviewed `120a9014`. It confirmed that every round-2 item is closed,
and it traced all five real workflows as passing. It raised one MUST and one
SHOULD. The line numbers below are in that commit.

| item | the gap | the fix |
|---|---|---|
| MUST (`check-preview-contract.sh:732-763,792-799`) | Deleting `release.yml:50` (`rustup default 1.99.1`) and keeping the install at `:49` passed the contract. Installing leaves an already selected default in place, so later bare cargo runs the runner's compiler. Only preview's build job had to run a default. | A per-job rule now covers every job in every workflow, ci.yml included. A job with any `rustup toolchain install` must also run `rustup default <pin>`, or it is ``<file> job `<job>` installs the pin but never makes it the default``. New mutants: `release-default-dropped` and `sweep-default-dropped`. |
| SHOULD (`test-preview-contract.sh:328-350`) | The options-first positive case never ran a mutation helper on options-first input. | `options-first-stable` rewrites release.yml's install options-first (the `options_first` helper the positive case now shares), then swaps its toolchain to `stable` through `rustup_line` and `swap`. |

**Preview's presence check is kept, not folded in.** The new rule does not
require an install to exist, but preview's build job does: it must run both
commands. So both stay. On preview, a dropped default now gives two distinct
messages: ``preview.yml job `build` installs the pin but never makes it the
default`` and `a build job does not make ci.yml's toolchain 1.99.1 its default`.

**RED before GREEN.** The round-3 test-preview-contract.sh was run against
`120a9014`'s check-preview-contract.sh, in the same scratch layout as before.
The result is:

```
test-preview-contract: release-default-dropped was not caught: the check exited 0
test-preview-contract: sweep-default-dropped was not caught: the check exited 0
test-preview-contract: caught options-first-stable         release.yml installs the floating channel stable (`rustup toolchain install --profile minimal --component rustfmt,clippy stable`)
test-preview-contract: 2 mutant(s) not caught, 52 caught
```

So both dropped-default mutants survive the round-2 script.
`options-first-stable` is caught there too: it is the SHOULD's test-coverage
item, not a check fix. The round-2 script already read the options-first
spelling, and the mutant now proves the helpers do as well. The same test
against this round's script:

```
test-preview-contract: caught release-default-dropped      release.yml job `package` installs the pin but never makes it the default
test-preview-contract: caught sweep-default-dropped        sweep.yml job `sweep` installs the pin but never makes it the default
test-preview-contract: caught options-first-stable         release.yml installs the floating channel stable (`rustup toolchain install --profile minimal --component rustfmt,clippy stable`)
test-preview-contract: ok (54 mutants caught; the unbroken copy and 2 other spelling(s) of the pin pass)
```

## Cases run by hand (no mutant holds them)

These cases probe the edges of the shapes, the line joining, the per-job
default and ci.yml. They were rebuilt after review round 2, then run again
after review round 3 against the script in its final form, on scratch copies
built the way `tree_for` builds them. Round 3 changed no rc. Some rows where
a default is lost or unreadable now also carry the per-job message (``<file>
job `<job>` installs the pin but never makes it the default``); the result
column names the message each row is there for.
"Appended" means added after the named file's `rustup default` on the same
line (preview's when no file is named).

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
| ci.yml's install as `--profile minimal --component rustfmt,clippy 1.99.1` (toolchain last) | rc 0 |
| ci.yml at `1.99.10` (install and default), the rest at `1.99.1` | rc 1: preview, release, sweep and sweep-full each get `installs 1.99.1, not ci.yml's toolchain 1.99.10` and `makes 1.99.1 its default, ...`, plus the build job's two messages |
| preview's install at `1.99.10`, ci.yml at `1.99.1` | rc 1, `preview.yml installs 1.99.10, not ci.yml's toolchain 1.99.1` and `a build job does not install ci.yml's toolchain 1.99.1` |
| `&& rustup toolchain install beta` appended | rc 1, `preview.yml installs the floating channel beta` and `a build job installs the floating channel beta` |
| `&& rustup default stable-x86_64-unknown-linux-gnu` appended | rc 1, `makes the floating channel stable-x86_64-unknown-linux-gnu its default`, in both forms |
| `; rustup toolchain install nightly-2026-11-01` appended | rc 1, `preview.yml installs nightly-2026-11-01, not ci.yml's toolchain 1.99.1`: it is dated, not a channel, but it is not the pin |
| `rustup default 1.99.1 # not stable` (a trailing comment) | rc 1, ``preview.yml: unrecognised rustup usage `rustup default 1.99.1 # not stable` ``, and the build job's "does not make ci.yml's toolchain 1.99.1 its default". It passed in round 1; it is the price of failing closed. |
| a `rustup default stable` step in preview's publish job, not its build job | rc 1, `preview.yml makes the floating channel stable its default` |
| release.yml's install as `--profile minimal 1.99.10 ...` (options first) | rc 1, `release.yml installs 1.99.10, not ci.yml's toolchain 1.99.1` |
| a new `extra.yaml` with `rustup toolchain install 1.98.0` and `rustup default beta` | rc 1, `extra.yaml installs 1.98.0, ...` and `extra.yaml makes the floating channel beta its default` |
| a new `plain.yml` with no rustup command | rc 0 |
| `&& rustup run stable cargo --version` appended in release.yml | rc 1, ``release.yml: unrecognised rustup usage `rustup run stable cargo --version` `` |
| a `rustup override set beta` line added to sweep.yml | rc 1, ``sweep.yml: unrecognised rustup usage `rustup override set beta` `` |
| a `rustup install 1.98.0` line added to sweep-full.yml | rc 1, ``sweep-full.yml: unrecognised rustup usage `rustup install 1.98.0` `` |
| `&& rustup component add clippy` appended in release.yml | rc 0: the component shape |
| `&& rustup component add clippy --toolchain stable` appended in release.yml | rc 1, unrecognised: the component shape takes no option |
| a `rustup show` line added to sweep.yml | rc 1, unrecognised: not a shape, as no workflow runs it |
| a new `crlf.yml` whose double-quoted run is `rustup \`, CR, LF, `default stable` | rc 1, ``crlf.yml makes the floating channel stable its default (`rustup default stable`)`` |
| sweep.yml: a comment line `# setup \`, then `rustup default stable` | rc 1, `sweep.yml makes the floating channel stable its default`: the comment's backslash continues nothing |
| a new `echo.yml` whose run is `echo "rustup"` | rc 1, ``echo.yml: unrecognised rustup usage `echo "rustup"` `` |
| release.yml's default as `~/.cargo/bin/rustup default 1.99.1` | rc 1, unrecognised: the first word must be `rustup` |
| release.yml's install with `--force` | rc 1, unrecognised: an option outside the list |
| sweep.yml's default as `rustup default 1.99.1 >/dev/null` | rc 1, unrecognised: a redirection is not a bare word |
| ci.yml's `rustup default` line removed | rc 1, ``ci.yml job `gate` installs the pin but never makes it the default`` |
| preview.yml's `rustup default` line removed | rc 1, ``preview.yml job `build` installs the pin but never makes it the default`` and `a build job does not make ci.yml's toolchain 1.99.1 its default` |
| sweep-full.yml's `rustup default` line removed | rc 1, ``sweep-full.yml job `full` installs the pin but never makes it the default`` |
| unmodified copy | rc 0 |

## Gates

These were run after review round 3, on `120a9014` plus this round's edits,
in the branch's worktree, on the scripts in their final form. The two scripts
and all five workflows had the same hashes before and after the run. The
dispatcher runs the path and secret scans on the combined head.

```
$ ./scripts/check-preview-contract.sh
check-preview-contract: ok (.github/workflows/preview.yml)

$ ./scripts/test-preview-contract.sh     # 2e84fe75: 35 mutants; 7da49124: 41; 26bbf44d: 47 + 2 spellings; 120a9014: 51 + 2
test-preview-contract: ok (54 mutants caught; the unbroken copy and 2 other spelling(s) of the pin pass)

$ ./scripts/test-gate-env.sh             # it reads every workflow
test-gate-env: ok (95 cases)

$ actionlint .github/workflows/*.yml     # actionlint 1.7.12, five workflows
(no output, rc 0)

$ bash -n scripts/check-preview-contract.sh; bash -n scripts/test-preview-contract.sh
(no output, rc 0 each)

$ ./scripts/test-early-stop.sh
test-early-stop: ok (15 cases)
```

Each mutant's own line is in the RED/GREEN blocks of the review sections
above. The round-1 run of this section also covered the path and secret
scans: `check-no-local-paths: ok (26132 tracked file(s) scanned; ...)` and
`check-no-secrets: ok (26132 tracked file(s) scanned)`.

## Not in this unit

- The move to 1.100+. See above.
- The toolchain steps still only print `rustc --version`. They do not assert
  the selected version. That was item 4 (optional) of PR #101's follow-up.
- What the threat model names as out of reach. That is a command assembled
  from variables or run through `eval`, a toolchain action under `uses:`
  (`dtolnay/rust-toolchain@stable`), `cargo +stable`, `RUSTUP_TOOLCHAIN`, and
  a `rust-toolchain.toml` in the tree.
  - No workflow does any of these today. A case-insensitive grep for `rustup`
    in `.github/workflows` finds only the ten pinned lines and a YAML comment
    (sweep.yml:140).
  - A grep for `rust-toolchain`, `cargo +` and `toolchain:` finds only that
    comment's neighbour at sweep.yml:139.
  - `git ls-files` lists no `rust-toolchain` or `rust-toolchain.toml` file.
