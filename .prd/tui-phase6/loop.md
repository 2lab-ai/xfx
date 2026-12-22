# TUI Phase 6 — closed into 1.0

Status: done

Every open row moved on 2026-12-22. [09-v1-scope](../09-v1-scope.md) gives the verdict and reason for
each, [the 1.0 driver](../v1/loop.md) builds the ones that stay, and [loop.done.md](loop.done.md) keeps
the record. The unit contracts in [ssot.md](ssot.md) stay the reference for what a unit means.

## Gates

- [BUNDLE] `Cargo.toml` uses MSRV 1.96 and all five workflow defaults are 1.100.1.
  Run `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`,
  `cargo test --locked`, and the applicable fault-injection and release smoke checks.
  Serialize suites and sweeps. Keep evidence off-repo
  until sanitized. Record the head, tool versions, command results and unrun cases.
- Run `./scripts/check-no-local-paths.sh`, `./scripts/check-no-secrets.sh`,
  `./scripts/check-no-stubs.sh`, `./scripts/check-xfx-identity.sh` and
  `python3 ./scripts/check-env-reads.py`. Check preview changes with
  `./scripts/check-preview-contract.sh` and `./scripts/test-preview-contract.sh`.
  Harness changes require `./scripts/fxcap/test-sweep.sh` and `./scripts/fxcap/test-capture.sh`.
- Use the following command for the full sweep at each epic preview. Run the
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

