# Cargo dep-info gate repair

Measured 2026-12-20 on macOS arm64 against `a468a93f6`.
The [gate](../../../../scripts/check-env-reads.py) now reports missing
dep-info for every crate source, including `build.rs` and `src/main.rs`.

## Reproduction

At the starting revision, feeding either entry point a missing-evidence
marker yielded no refusal. The strict checker from `38229656` rejected
both on real Cargo 1.100.1 test-build records because it could not find
the relocated files. Fresh Clippy records also showed the build script
failure. Clippy's hashed `.rmeta` for the binary already resolved.

| Artifact | Evidence observed under the profile directory |
|---|---|
| Build script | `build/<package>/<hash>/out/build_script_build.d` names `build_script_build` |
| Application | The top-level executable was a copy of `build/<package>/<hash>/out/xfx`. Its neighbor `xfx.d` names the original. |
| Test harness | A separate `xfx-<hash>.d` names the corresponding hashed executable. |
| Clippy metadata | `xfx-<hash>.d` names the exact `libxfx-<hash>.rmeta`. |

The resolver checks the identity of the executable before inspecting
candidate evidence. It prefers a unique device and inode match, then a
unique byte-for-byte copy. Every output needs matching dep-info and output
rules, matching dependency targets and the expected source. Unverified
executables are excluded from the test probe and fail the gate.

## Verification

Removing one real dep-info file at a time from an isolated Cargo target
caused a refusal for each of the two entry points. Both passed with their
files restored. The original missing-`src/main.rs` self-test is back and
there is a corresponding check for `build.rs`.

The added 76 layout cases cover the previous and current layouts, including
renamed binaries, hard links, copies, duplicate candidates, foreign inputs,
mismatched executables, missing or truncated rules, symlinks and altered
outputs. The first 53 cases returned 51 incorrect verdicts before the repair.
Ten of the next 12 cases exposed additional gaps. Review added 11 more
cases. Ten reproduced an error at `c63babffb`. The checker now rejects a
linked output directory before handling a direct hashed executable and
rejects foreign output rules even when their inputs match. A library and
its metadata may share a dep-info file only for the same stem and the
same input set. The crate root need not be the first input.

| Local command | Result |
|---|---|
| `python3 scripts/check-env-reads.py --self-test`, Cargo 1.99.1 | 144 fixtures, 0 unexpected |
| Same self-test, Cargo 1.100.1 | 144 fixtures, 0 unexpected |
| `python3 scripts/check-env-reads.py`, Cargo 1.100.1 | Passed. 41 environment exception invocations, 75 compile-time reads of 7 names, 52 test executables probed. |

The full run covered dev and release, each with default and all features.
The commands used Python 3.15.2. This shell setup selects the tested
compiler and Clippy without changing the default toolchain.

```sh
compiler=$(rustup which --toolchain 1.100.1 rustc)
export PATH="$(dirname "$compiler"):$PATH" RUSTUP_TOOLCHAIN=1.100.1
cargo --version
cargo clippy --version
python3 scripts/check-env-reads.py --self-test
python3 scripts/check-env-reads.py
```

The tested versions were Cargo 1.100.1 (`3acc79c0c`) and Clippy 0.1.100
(`20ddd01716`). These are local checks. Hosted CI is separate.
