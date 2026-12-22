# fx v0.0.21 as the reference

Status: done. Measured 2026-12-22 on macOS 26.7.1 arm64 with tmux 3.7b,
Bun 1.3.14, Python 3.15.2 and the xfx release build at `b8104173f`, whose sources are the ones of
`48ff0722c`, where this branch starts. Harness at `dba964035`, the ledger applied again at the commit
that adds this file.

## Pin

| | SHA-256 |
|---|---|
| Tag `v0.0.21` | commit `1790ba8e60805e815050114481c3110f260ab7d0` |
| `fx-macos-aarch64.tar.gz` | `a1f799cb78d43198de20aa1eca492fdbcc9a291dbfa24b2a183a2f80fa81d3eb` |
| `fx` | `1e1110a90e22f8314dd547f3178cb7bcd554682ed69fdc6ea89e45c8c2547760` |

The archive was downloaded again and both hashes were computed from it. GitHub's own digest of the asset
is the same.

**Re-baseline record.** The reason is the tripwire in the [parity program](../../../07-fx-parity-program.md): v0.0.21
changed surfaces the v0.0.20 delta had still open, and each is built once, in this form. v0.0.20 stops being
the bar. Its last [full sweep](https://github.com/2lab-ai/xfx/actions/runs/51026366598) ran the same xfx
sources, `b8104173f`: 906 of 2,485 pairs (36.5%), 11 scenarios failed and 1 timed out. It stays as history, as
does the v0.0.20 `[[pin]]` in the ledger. No divergence is approved for v0.0.21.

- Dropped with v0.0.20 as the bar: `/hook` and `/sandbox`, the row that counted connecting MCP servers, `*` and `⚠` in front of
  a notice, a transcript line for a changed setting, a count-of-calls header, forking only before a prompt, and
  skills from other tools' folders.
- The pin is fixed for 1.0. A later fx release is the next delta.

## Result

| Set | Scenarios | Pairs | Matched |
|---|---:|---:|---:|
| CI core | 10 | 51 | 33 |
| New | 9 | 51 | 5 |
| Migrated | 23 | 210 | 70 |
| Checked, unchanged | 1 | 33 | 4 |
| **All** | **43** | **345** | **112 (32.5%)** |

Nothing failed and nothing timed out. On v0.0.20 the same xfx matched 40 of 51 in the core and 115 of 294 in the 34
scenarios that are not new. Here those 34 match 107. [One row per scenario](scenarios.tsv).

- One change of fx is in almost half of the difference: a notice starts with `»` where it had `*` and `!` where it
  had `⚠`, and its topic is no longer bold. It is in 110 of the 233 unmatched pairs and alone in 22 of them.
- **Full sweep, hosted CI after the merge:** 700 of 2,536 pairs (27.6%) at `8b6292874`, none failed, none timed out
  ([run](https://github.com/2lab-ai/xfx/actions/runs/51111453561)). It is the floor of 1.0. The local set is not.

The scenario set grew from 446 to 455 and from 2,485 to 2,536 pairs. Every earlier snapshot ID is still there.

**How far the old scenarios were checked.** All 446 ran once on the v0.0.21 binary alone, which finds the ones that
stop. 64 of them, the relaunch, copy, fork, rename, model, tool and panel cases among them, also ran on v0.0.20 and
were compared frame by frame: 34 are the same but for the notice's mark, and the first rows that changed in the other
30 are forms named in this file. In the remaining 382 a script that runs on past a changed screen without stopping
would show first in the full sweep.

## Inventory

42 commands and 7 key hints, read off the screens, where v0.0.20 had 44 and 7.

| | |
|---|---|
| Left | `/sandbox`, `/hook`, and `fx hook` on the command line. No scenario typed them. |
| New names | None. The seven key hints are the same. |
| Other words | `/rename`: "rename the session, or name it again from recent messages". `/fork`: "fork the session as it is, or before a prompt". `/trust`: "trust this folder's .mcp.json servers". |
| No scenario | `/launch`, `/close`, `/agents` and `/trust`, all [left out of 1.0](../../../09-v1-scope.md). `/theme` has one now. |

## Scenarios

| New | What it holds | Unit |
|---|---|---|
| `theme` | Move, Enter, Escape, a wrong name, the settings file after each | V1-THEME |
| `fork-end`, `rename-generate` | Fork after the last turn. A title written on demand | V1-FORK |
| `toolrows` | A pending call, calls on one row, a failed read, command and edit | V1-ROWS |
| `retry-resend`, `not-sent` | A cut answer replaced, a wait with its try number, text sent during it, a prompt that never left | V1-RETRY |
| `draft-relaunch` | A draft over a killed process, with a session and before one | V1-DRAFT |
| `copy-targets` | The list, a target by Tab, by name, and a wrong one | V1-COPY |
| `model-marks` | Fast, Ultrafast and an always-fast model | V1-MENUS |

Thirteen scenarios stopped on this binary. Three of them are new breaks: `p5-panels-slash` counted 44
commands, and `p5-mcp-verbs` and `p5-mcp-fail-held` waited for MCP words that changed. The other ten had
stopped on v0.0.20 too, because they waited for `Models 1  [All]`, for `full detail`, for a menu closed by typing or
for the exit hint over a menu. `p5-mcp-fail` and `p5-mcp-fail-held` stopped on xfx, whose words had changed. All fourteen run
through now, on both. Nine scenarios read their skills from a bare `skills/` folder, which fx no longer reads.

## Dropped from the comparison

No scenario and no pair. Inside them:

- **The second skill folder.** The fixtures keep each product's skills in its own folder, `.fx/skills` and
  `.xfx/skills`. fx's other folder is `.agents/skills` and xfx's is `skills/`, by decision, so a pair would only
  ever show the two names.
- **Two demands on fx.** `interrupt-help` and `p5-effort-fork-effort-ctrlc` no longer require the exit hint over a
  menu, and `p5-mcp-fail-held` no longer requires `loading tools…`. fx draws neither.
- **Not a new gap, but not covered.** Since v0.0.19 fx ignores Ctrl+J at a question and an approval, so
  `p5-approval-ctrl-j` and `p5-question-ctrl-j` stay on their first prompt on fx.

## New in v0.0.21 and not in the plan when this was measured

- **A changed setting is answered in the status line.** `/fast`, `/ultrafast`, `/effort`, `/sound`, `/statusline`
  and a permission mode show `topic: value` at the right for 5 seconds, 8 when it is a refusal, and leave no transcript
  line. The ledger gives it to V1-NOTICE. A snap near those seconds is a race once xfx draws it, and
  `capfile.py` does not know this timer yet.
- **No row for connecting MCP servers.** v0.0.20 counted them at launch. v0.0.21 shows MCP only when a server needs
  something, so V1-MCP has no such row to build. The `/mcp` list still says `connecting`.
- A picture over the limit is named in a longer sentence, and two picture tokens have a space between them (`image`).
  V1-NOTICE has both.

## Safety

- From inside fx, a command that called two public addresses got no connection (curl exit 7) and the loopback
  gateway answered 200. The network profile is unchanged.
- A re-signed copy of each release, with a tracer in it, was started, given a turn and taken through sign-in,
  provider, MCP, credits, sound and update screens. Both releases connected to 127.0.0.1 only and looked up no other
  name. The tracer sees `open`, `connect`, `getaddrinfo` and process starts, not every system call.
- New files at launch are the model list under `~/.fx/model-catalog` and `draft.json` in the session's folder. Both are in
  the run's own HOME. Keychain, browser and update switches have the same names, and the seven sound
  files too.
- Two limits were found. xfx reads skills from every folder above a workspace that is outside its HOME, so a run
  under the user's home would have read their `~/.xfx/skills`: `capture.sh` refuses such a folder now. fx cuts a long
  workspace path at its start in the status line, and the path guard refuses that frame: a local sweep needs a
  short `--tmp`, as CI has.

## Per-change sweep when the pin moves

Both xfx builds run against the fx the head names, with the head's ledger. Tests in
[test_ci_sweep.py](../../../../scripts/fxcap/test_ci_sweep.py) (`PinMoves`) hold four cases: a change that moves the pin
blames no screen it did not touch, a screen the same change breaks is still a regression, a later change to the new form
counts as improved, and the same change against the old pin reads as a regression. The report has a
count of improved pairs now. With the rule broken on purpose, three of the four tests failed.
