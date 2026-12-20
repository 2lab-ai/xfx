---
title: M2-5 terminal input and paste ownership
type: receipt
tags: [xfx, tui, phase6, input, security]
---

# M2-5 input verification

Measured on 2026-12-21 KST with Rust and Cargo 1.100.1 on macOS arm64.
The checkout starts at `a468a93f6238d620f67429da2a71224212b6c4bc`.
The source head is `2a0ed265b5299a93b4d0db1cd083550b84a28b26`.
The production shell and event loop are unchanged. The [SH-M2 checklist](SH-M2.md)
identifies remaining integration work and the tests needed for it.

## What changed

- Ctrl/Alt+Backspace deletes to the preceding word start. Ctrl-W retains
  its whitespace-token behavior. Word movement and deletion share the
  macOS-style boundaries in fx v0.0.20. Straight and curly apostrophes
  stay in words only when flanked by word characters. The editor reuses
  the project's Unicode 17 punctuation and symbol table.
- Ctrl-U and Cmd+Backspace at a logical line start remove one preceding
  newline. The composer records a reversible kill. Freeform shares the
  same rule. Approval uses the editor and keeps its one-line paste policy.
  Its cross-line case seeds a multiline draft directly.
- The MCP argument lexer removes backslash followed by LF outside single
  quotes. The command grammar is unchanged.
- Adjacent paste blocks become one edit. An intervening byte rejects the
  suffix. A partial adjacent opening marker waits up to 1,000 ms and then
  settles the complete payload with a dropped-byte warning. A delayed
  continuation remains quarantined through its own end marker, even if
  only ESC arrived before the timeout. A mismatching continuation is
  discarded and the ordinary 50 ms quiet period restores the keyboard. The shared capture bounds each
  owner's input and clears an unfinished amendment on a choice change.
- The decoder returns Ctrl-T and chord metadata alongside the built-in key.
  It exposes a stalled-frame discard for composer and authentication input.
  A direct capture path keeps authentication payloads out of the ordinary
  event vector. The capture reserves a secret's full limit before writing,
  redacts debug output and uses zeroize on reset and drop. The authentication
  and stall checks use a synthetic owner and an injected clock. The running
  shell still needs to dispatch these features.
- A shell test verifies existing history recall keeps a matching dollar
  mention closed through a skills refresh, restores the stashed draft, and
  permits the list to open on new typing.

## Captured behavior

The [paired sheet](paired.png) shows exact input rows from 32×100 tmux
panes. The Phase 5 usage-screen renderer drew their ANSI cells. The
comparison covers the entire pane except the product and version banner.
An untouched build of the base ran the same editing and prompt scenarios.

| Scenario | Pairs | Exact cells | Observation |
|---|---:|---:|---|
| [editing](editing.cap) | 7 | 7 | Both word encodings preserve `keep foo.`. Alt-d leaves `, world`. Line joins produce `firstsecond` and `AB`. Adjacent paste produces `onetwo`. A stray byte prevents the join and leaves `first` with a warning. |
| `p5-input-ctrlbs` | 4 | 4 | Literal Kitty, modifyOtherKeys and Alt-Backspace work. tmux sends the text `C-BSpace` for its own key name on both sides, so that row cannot establish physical Ctrl-Backspace support. |
| `p5-input-paste-field` | 5 | 1 | Both retain `keepnew` until a separate Enter. Four open-question rows differ in hints. The answered pane matches. |
| `p5-input-paste-amend` | 6 | 0 | Both retain `keepnew` and answer once after explicit Enter. Tool grouping, spacing and scope explanations differ. xfx keeps the narrower per-file permission. |

All 11 question and approval snapshots match the base xfx text after
removing the banner and replacing the generated resume ID. Neither editing
run made a completion request. For both programs the question's third
request and the amendment's fourth request were the first to contain
`keepnew`. Raw frames and gateway bodies stay outside the checkout.

The reference is fx v0.0.20 at `1da8221cafc4df7893d5afd78ede6b93f1413837`.
Each capture ran in the repository's guarded harness with isolated profiles,
a fake loopback gateway and upgrade checks disabled on fx. The executable
checksums were verified before and after each run. All four reference runs
reported the sound guards intact.

| SHA-256 | Value |
|---|---|
| Cached reference | `76a259490ded4102280618a0b710cfc16224197c29ca22c68afc24f070a8201c` |
| Release binary | `e93b04cc2790db546a58dd72ad3333d124335b9acfc8a532abde15ef1b93bf29` |
| Release with fault injection | `e66bc49635842e9613f8a6649963652bee2eb36c6e2e1609871f619ca177a67d` |
| Base source archive build | `1ee9be0a51bce18ec5210aecc6b70ac702742a2f4378dc342198cab828d8abc6` |
| `git diff a468a93f6238 -- src` | `34e40b1c9c6bd6db6c583698dec451a53195c9f81fb0bee36988fe494d6d0c6a` |

To replay, set `FX_BIN` to the verified reference and `XFX_BIN` to the
build. Run `scripts/fxcap/capture.sh <fx|xfx> <scenario> 32x100 <out>`
for each row. Set `FXCAP_SCENARIOS` to this receipt's directory only
for `editing`. The other scenarios are in the repository's normal
scenario directory.

## Verification

- All eight initial behavior probes failed before implementation. Further
  cases reproduced the unfinished approval paste crossing from the allow
  draft into the deny draft, and premature settlement of a split marker.
- At `83e895f0f` a delayed start marker after a 1,000 ms timeout and a
  further 50 ms quiet could answer a test approval with Always. The fix
  at `2a0ed265b` keeps that prefix in discard mode. All five split points
  passed both with an existing approval and with one that opened during
  paste. Neither 1 nor 2 followed by Enter sent an answer or another turn.
  An explicit Deny worked after the closing marker and a fresh quiet.
  The decoder also recovered after every mismatched prefix.
- The 137 focused tests include all 20 new `m25_` cases. Three older
  forward-delete expectations now follow v0.0.20 `nextWordEnd`, confirmed
  by the captured comma and space.
- Formatting and Clippy with warnings denied passed for default and
  fault-injection configurations.
- Before the two delayed-marker cases were added, the serialized
  `cargo test --locked --all-targets` run passed 6,152 tests with eight
  existing exclusions, including 203 passing TUI tests. Fault injection
  passed 5,204 library tests with seven exclusions and all 217 TUI tests.
  Those counts belong to the first implementation. The 137 focused cases,
  both Clippy configurations, release smoke and paired captures above
  were measured again on the corrected source.
- The first concurrent PTY run exhausted its writer-gap samples above
  50 ms. The three 1 MiB hostile-clipboard tests then passed under the
  shared suite lock, including a maximum 12.09 ms gap in the paced case.
  The complete serial rerun passed them again with unchanged thresholds.
- The final release TUI smoke run passed 37 scenarios plus its oracle
  with 1,167 checks and no failures. The original optimized build warned
  that rust-objcopy could not find libLLVM. A fresh build used the
  toolchain's lib directory in DYLD_FALLBACK_LIBRARY_PATH for the build
  processes only. A preliminary run crossed a commit between the two
  builds and failed three banner comparisons. Both final binaries report
  the same source ID `2a0ed265b529` and built without warnings.
- The repository checks for local paths, credentials, stubs, product
  identity and environment reads passed. The environment audit verified
  all 52 test executables with its isolation marker.
