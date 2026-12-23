# The parity sweep in CI

For maintainers. The sweep draws the same screens with fx and with xfx and
compares them cell by cell. This page says when CI runs it, what makes it fail,
and why it works the way it does. The tools are in [`scripts/fxcap/`](../scripts/fxcap/),
and the head of [`ci_sweep.py`](../scripts/fxcap/ci_sweep.py) is the manual.

A green CI run does not replace the sweep you run on your own machine.

## On every pull request and every push to `main`

[`sweep.yml`](../.github/workflows/sweep.yml) runs on one fixed `macos-15`
(arm64) runner, against the public fx v0.0.21 release.
[`ci-fetch.sh`](../scripts/fxcap/ci-fetch.sh) checks the SHA-256 of the release
archive and of the executable in it before anything runs, and fails on a
mismatch. The job needs no secret and gets a read-only token.

It runs three groups of scenarios:

- those the change adds or edits, and those that use a file the change edits
- those named in a receipt the change adds or edits
- the core set in [`ci-core.txt`](../scripts/fxcap/ci-core.txt), which every
  change runs

The job fails when a pair of screens that is identical to fx at the merge base
is not identical at the head. Identical includes normalized-identical. A pair
that the change adds is reported and does not fail the job. A pair that a
`nondeterminism` cause in the ledger covers is run up to three more times, on
each build, before it counts.

## With every preview

A push that changes `.github/preview-epoch` publishes a preview. The same push
starts [`sweep-full.yml`](../.github/workflows/sweep-full.yml), which can also be
started by hand. It runs every scenario and keeps the scoreboard as an artifact.
It reports the numbers and never fails on them. It fails only when the sweep
itself could not be made.

## Why the job measures the base

The job builds xfx twice, at the merge base and at the head, and runs both
builds on the same runner against the same fx. Both runs use the head's
scenarios and ledger, so only the xfx binary differs.

The alternative was a committed list of identical pairs that each pull request
updates. It was rejected for three reasons:

- The list would come from another machine, at another time, than the check
  that reads it. Timing on the runner would then show up as false regressions,
  unless every update were made in CI and copied back by hand.
- Several pull requests are often open at once. Each would rewrite the same
  file, so they would conflict.
- A change could lower the list in the same diff that causes the regression.

The price is a second debug build, and a base run of every scenario that holds a
pair the head does not pass. That run shows whether the base passed the pair.
