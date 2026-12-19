# TOOLCHAIN-BUMP evidence

Base commit: 54038a4d in this checkout. Requested 81c81f37 was not locally available and host fetch was blocked. No push or merge occurred. Five workflows only change 1.99.1 to 1.100.1.

check-preview-contract.sh, test-preview-contract.sh with 54 mutants, and actionlint 1.7.12 passed. cargo fmt --check under Rust 1.100.1 passed. cargo test --locked --all-targets passed 6,083 tests (8 ignored), and fault-injection TUI passed 217 tests.

Both clippy commands used the Rust 1.100.1 bin directory first in PATH. They stop on unchanged src/mcp/era.rs:449-450, clippy::needless-range-loop, under -D warnings. This workflow-only WU does not alter source owned by another unit or suppress the warning. The clippy gate is blocked and is not claimed green.
