# Rust 1.100.1 workflow validation

Measured 2026-12-19 on macOS arm64 after bringing merge commit
`81c81f372d09478114d6abe000b220c488850800` (#108) into the toolchain branch.
Comparing the five workflows byte for byte with that commit found only ten
version substitutions. CI, preview, release, sweep and full sweep each install
and select 1.100.1. The two sweep commands still select fx v0.0.20.

## Failure reproduced

Before updating the other four files, changing only the sweep workflow
made `check-preview-contract.sh` fail with the following diagnostic.

```text
check-preview-contract: sweep.yml installs 1.100.1, not ci.yml's toolchain 1.99.1 (`rustup toolchain install 1.100.1 --profile minimal`); every workflow builds with the compiler the CI gate passed on
```

On this host, `rustup run 1.100.1 cargo clippy --version` alone resolved
Clippy 0.1.99. Prepending the selected toolchain's bin directory for this
process found Clippy 0.1.100. The host default remained unchanged.
The resolved driver was
`$HOME/.rustup/toolchains/1.100.1-aarch64-apple-darwin/bin/clippy-driver`.

```sh
compiler=$(rustup which --toolchain 1.100.1 rustc)
export PATH="$(dirname "$compiler"):$PATH"
test "$(command -v clippy-driver)" = "$(rustup which --toolchain 1.100.1 clippy-driver)"
rustup run 1.100.1 rustc --version
rustup run 1.100.1 cargo --version
rustup run 1.100.1 cargo clippy --version
rustup run 1.100.1 rustfmt --version
```

```text
rustc 1.100.1 (20ddd0171 2026-11-25)
cargo 1.100.1 (3acc79c0c 2026-11-05)
clippy 0.1.100 (20ddd01716 2026-11-25)
rustfmt 1.11.0-stable (20ddd01716 2026-11-25)
```

With warnings denied, the new compiler exposed a range loop indexing
`self.tried` at `src/mcp/era.rs:449` and an irrefutable `let Err` in
`tests/tui.rs:4220`. Iterating attempts in preference order keeps the same
selection and retry behavior. The SIGURG test still checks the unwind
payload and restored signal disposition. Neither warning was suppressed.

## Checks on the integrated files

| Check | Observed result |
|---|---|
| `check-preview-contract.sh` and `test-preview-contract.sh` | Pass, 54 mutations rejected |
| actionlint 1.7.12 | Pass on all five workflows |
| `rustup run 1.100.1 cargo fmt --check` | Pass |
| `rustup run 1.100.1 cargo clippy --locked --all-targets -- -D warnings` | Pass, 4.75s |
| Same Clippy command with `--features fault-injection` | Pass, 5.21s |
| `cargo test --locked --all-targets` | 6,083 passed, 8 ignored |
| `cargo test --locked --features fault-injection --lib --test tui` | 5,370 passed, 7 ignored |
| `scripts/fxcap/test-sweep.sh` | 82 sweep and 28 CI tests passed |
| Release builds with and without fault injection | Pass |
| CLI and TUI smoke on release binaries | 47 CLI checks and 1,167 TUI checks across 37 scenarios plus the oracle passed |

Both builds, the test suite and Clippy used the same pinned toolchain.
The MCP era tests include the depth-seven state invariant and the TUI
suite exercises the failed assertion with SIGURG ignored. No stable
release or remote publication was performed by these checks.
