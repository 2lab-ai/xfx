---
title: T3-1 terminal output and credential masking
type: receipt
tags: [xfx, tui, phase6, security]
---

# T3-1 display checks on 2026-12-19

Base `a6703d38`, Rust 1.99.1 on macOS arm64. This unit compares the TUI with
fx v0.0.20 (`1da8221ca`). It does not change the session format, the model
request, the actual tool arguments, the approval decision, or the trace exporter.
T3-8 owns the latter. The source comparison used
`src/core/shared/text_utils.zig` (lines 682–744, 1115–1206, 1721–1800, 2761–2796),
`src/core/shared/url_reader.zig` (lines 127–190, 1085–1321) and
`src/core/shared/types.zig` (lines 70–78) at that tag.

## Observed results

[Paired display crops](paired.png) show the reply at rows 5–11, then the
warning and reset at rows 3–5. Both binaries received the same synthetic
input in private tmux sessions with separate temporary profiles and a loopback
gateway. The raw stream was captured through Ctrl-O. No real model account or
personal session was used.

| Check | Result |
|---|---|
| Reply at 32×100 | Row 5 preserves bold text and the styled link. Row 9 spells ESC, SGR and C1 identically. Both finish at row 11 with `SAFE-DONE`. |
| Mid-assignment hold | Both show the first line before release. The xfx capture has no first fragment of the value. The activity row is one line higher in xfx and its provisional count is 13 vs 17. That timing and layout difference remains open. |
| Joined URLs and quoted assignment | fx renders the synthetic values on rows 7–8. xfx shows `[redacted]` and `[redacted URL]` there and on Ctrl-O rows 20–21. |
| Hidden marks | The reference pane retains U+061C, U+202E and U+E007F. xfx spells each on row 10 and Ctrl-O row 23. |
| Full transcript | The response starts on row 13 in fx and 18 in xfx. xfx keeps the numeric usage report on row 12. T3-7 owns the remaining layout work. |
| Warning at 24×90 | Matching one-cell `⚠` at row 3 column 1. Both show the return to ask mode at row 5. This changes only the isolated fixture profile. |

The stricter xfx display follows T3-1's no-leak condition. These differences
are recorded here for review. They are not scored as identical or entered as
approved ledger divergences. Detection uses known patterns and previously
observed values. A wrapped run needs three bytes alone or four at an edge.
The stream keeps at most 1,024 distinct values and 1 MiB of value data, with
a 4 MiB comparison budget. It redacts a row on exhaustion. An undecidable
candidate or unbroken partial row beyond 64 KiB fails closed for the remaining
run of deltas. Executable text on an approval screen stays reviewable.
Credential masking here does not remove secrets from the on-disk conversation.

## Reproduction

Use the REPIN capture harness with its loopback guard, `FX_AUTO_UPGRADE=0`,
`FX_BIN` set to the verified reference and `XFX_BIN` set to the release build.
Point `FXCAP_SCENARIOS` at this directory. For each binary run
`capture.sh <fx|xfx> reply 32x100 <out>` and
`capture.sh <fx|xfx> warning 24x90 <out>`. The fixtures are
[reply.cap](reply.cap), [reply.json](reply.json) and [warning.cap](warning.cap).
Raw ANSI and wire captures stay outside the repository. The sheet uses
the Phase 5 usage-screen renderer on the ANSI rows with equal padding,
then the dotprd parity-sheet tool.

All seven xfx artifacts (held, reply and full text and ANSI, plus the
terminal wire) were checked for both synthetic values, the first and last
fragments of the split value, a raw SGR preceding the injected text, raw C1
CSI and the three hidden marks. No match. The completed captures contained
both redaction markers and the final sentinel. The held snapshots showed
the preceding Markdown text.

| SHA-256 | Digest |
|---|---|
| fx executable | `76a259490ded4102280618a0b710cfc16224197c29ca22c68afc24f070a8201c` |
| xfx release built from the worktree | `a1e138faa43711a05611fec2dbc4f51cf8b6ca7aad8a5d092dc93ec97c01d849` |
| fx reply wire | `ce855f42a38f0a24298630c067996b06a5f069df7ac471672ce943e771a48580` |
| xfx reply wire | `5726f0f2cb34b7e69ac5ed65ee857e55bd3f084c8cd2942f673ca45aa9c40673` |

## Local regression checks

- Before implementation the focused suite had 19 passes and six failures,
  including raw assignment values, invisible marks, the internal size cut
  and the old warning glyph. The later boundary probes reproduced quoted
  JSON damage, masked usage counts, a lost cancellation, unmasked tool
  arguments and wrapped cells spanning provider events.
- After implementation 102 focused library tests and nine PTY tests passed.
  The paste-framing smoke row failed on its old warning needle, then passed
  with the single glyph updated. The default and fault-injection Clippy
  checks passed with warnings denied. Formatting passed.
- A separate local stress run found a missed key after an escaped tab and
  variants of the HTTP authorization header. The fixes are covered by
  `t3_1_short_bearer_and_url_credentials_stay_hidden_across_events`.
  On the corrected code, 36,126 two-fragment inputs had no canary match.
  Another 20,000 mixed Unicode inputs completed without a panic or raw
  test control. These finite inputs do not prove detection of every secret.
