# Permission and Gateway integration checks

Measured 2026-12-19 to 2026-12-20 on macOS arm64. The source under test
was `de7c12e7f`, based on `81c81f37`. Rust 1.99.1 and Clippy 0.1.99
were selected from the same toolchain directory. No preview or publication
was triggered by the local checks.

## Integrated changes

| Unit | Reviewed commit | Merge | Behavior checked |
|---|---|---|---|
| C5-1 | `ef10c4c8` | `9cd42ebb` | Built-in denial at dispatch and exact-domain fetch authorization |
| C5-2 | `dfc124ca` | `8c657c97` | URL authority validation, owned secret lifetimes and child descriptor inheritance |

The two input commits changed 19 distinct files. Both updated
`docs/parity.md` in separate rows. Both rows and every other file
matched their respective unit sources at the merge. The only subsequent
code change bounded the test's loopback connection setup with a ten-second
timeout. Production code and test assertions were unchanged by that edit.

## Observed release behavior

- The admission probe ran `pwd` in a synthetic workspace as a positive
  control. A global shell deny, wildcard deny and command ask with no
  approval channel each returned a denial without running the command.
  The permission suite also refused a hidden terminal despite an explicit
  command allow and preserved a narrower read allow for its target only.
- Three `/allowlist` cases produced 0, 3 and 1 warnings as expected.
  Only a canonical exact domain can authorize a future fetch. This change
  registers no fetch tool.
- Eight malformed endpoint cases produced one redacted error each.
  The loopback listener observed no request for three invalid overrides.
  The HTTP and SSE error replies quoted a synthetic credential. Neither
  output stream exposed it. In the stalled-body probes cancellation returned
  in 4 ms for Gateway and 53 ms for llmux. Both stopped reading
  the oversized response at the 4,096-byte cap.
- The child socket test observed only the deliberate stdin copy. The
  header lifetime test checked wiping on rejection and after dropping
  the last clone. The wiping claim covers buffers owned by xfx. Third-party
  HTTP, parser and TLS libraries may hold separate copies.

## Gates

Elapsed seconds include any waits inside each command. Build times are from
the first compilation. Repeating both builds under the host default
permissions used Cargo's cache. The 19 tracked input hashes matched across
both runs.

| Check | Result | Seconds |
|---|---|---:|
| `cargo fmt --check` | Passed | 1 |
| `cargo clippy --locked --all-targets -- -D warnings` | Passed | 29 |
| Same with `--features fault-injection` | Passed | 17 |
| `cargo test --locked --all-targets --no-fail-fast` | 6,102 passed, 8 ignored | 171 |
| `cargo test --locked --features fault-injection --lib --test tui --no-fail-fast` | 5,379 passed, 7 ignored | 107 |
| `cargo build --locked --release` | Passed | 136 |
| Separate release with `--features fault-injection` | Passed | 91 |
| CLI smoke | 47 checks passed | 2 |
| TUI smoke, release and faulty binaries | 37 scenarios plus the oracle, 1,167 checks passed | 67 |
| Admission, listing, endpoint and provider probes | 4, 3, 8 and 9 cases passed | 3 |
| Gate environment, path and early-stop checks | 95, 31 and 15 cases passed | 713 |
| Preview contract and mutation checks | 54 mutations rejected | 190 |
| Environment reads and self-test | Passed | 538 |

The sweep harness also passed 82 sweep and 28 CI tests. These checks
used isolated profiles, fake credentials and local fixtures.

## Boundaries

The initial suite inherited `umask 077` from scratch creation. Two existing
profile restoration tests expected 0644 and observed 0600. Both passed in
isolation and in both full runs above with the host default `umask 022`.
The restrictive-umask behavior remains outside these units.

A forward check with Clippy 0.1.100 found the existing range-loop warning
at `src/mcp/era.rs:449`. A scratch copy with only the two Rust compatibility
edits from `38229656` passed both Clippy commands. The compatibility changes
and the workflow pin remain in their own train.
