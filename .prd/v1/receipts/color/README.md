# Colours off, a dumb terminal, and what a command is told

Status: done. Measured 2026-12-23 on macOS 26.7.1 arm64, release build of `26939544f`, against the pinned fx v0.0.21
(`1e1110a90e22`). "Before" is `8baedaaac`, the line this unit started from.

## What went out

Each row is one run of the real binary on a terminal of its own (tmux 3.7b, a server of the script's own), read as the
bytes it wrote (`pipe-pane`), not as a screen capture. The session: a Markdown answer with a table, a code block and a
link, an approval amended and given, the `@` list, `/help`, Ctrl+O, the terminal gone light and dark again, `/quit`.

| TUI | Exit | SGR sequences | With a colour, before | Now |
|---|---:|---:|---:|---:|
| nothing set | 0 | 524 | 14 kinds | 14 kinds |
| `NO_COLOR=` | 0 | 520 | 14 kinds | 14 kinds |
| `NO_COLOR=1` | 0 | 121 | 14 kinds | **0** |
| `NO_COLOR=0` | 0 | 121 | 14 kinds | **0** |
| `TERM=dumb` | 1 | 0 | a session was drawn | refused |
| `xfx --no-color` | 1 | 0 | refused | refused, as in fx |

Every code that still goes out under `NO_COLOR=1`: `0` reset, `1` bold, `2` dim, `3` italic, `4` underline, `7` reverse,
`9` strike, and their ends `22` `23` `24` `29`. The answer's link stays a link.

| `ask` | On a terminal | In a pipe |
|---|---|---|
| nothing, `NO_COLOR=`, `NO_COLOR=1`, `--no-color`, `TERM=dumb` | one `0`, ahead of a permission question | none |

`ask` prints plain text, so the five runs are the same bytes, and the same as before; `--no-color` was refused then. That
one `0` undoes what another program left on the terminal before a person is asked (`src/permission/policy.rs`,
`QUESTION_RESET`).

## Against fx

`v1-no-color`, new, at 40x120: welcome, answer, `@` list, light, dark and exit are the same in **6 of 6** screens, and in
0 of 6 before. fx writes the kinds `0 1 2 4 22 24`, xfx the same six, and both wires open the answer's link with `OSC 8`.

```text
$ TERM=dumb xfx
xfx: TERM=dumb can't show the interactive session; use xfx ask, or run xfx in a terminal that supports cursor movement
```

`p5-inline-code-table` (2 of 3, V1-THEME) and `p5-toolgroup-retint` (0 of 3, V1-ROWS) match as often as the base binary
does. `filepicker`, `p5-inline-code-retint`, its `-light` and `quit` match in full.

## What a command gets in `COLORFGBG`

The model runs `printf %s "${COLORFGBG-unset}"`. Before, every row was `unset`.

| The terminal | `COLORFGBG` |
|---|---|
| answers white | `0;15` |
| answers black | `15;0` |
| answers black, then reports light | `0;15` |
| answers nothing | `unset` |
| answers nothing, xfx started with `COLORFGBG=0;15` | `0;15` |
| answers black, `XFX_THEME=light` | `unset` |
| answers white, `NO_COLOR=1` | `0;15` |

## Decisions

- **Colours are taken out where a row is written, not where it is made.** `row_text` is the one door between a row and
  the terminal, the band's record of the screen and the check of the bytes, so no painter has to ask and a new one
  cannot forget. `theme::colours_on` is the one answer. V1-THEME asks it before it writes `OSC 10` or `11`.
- **`--no-color` belongs to `ask` alone**, as in fx (`commands.zig:402`; its launch flags have none). TC-2 did not say
  where. For the session it is `NO_COLOR=1`.
- **Links stay.** TC-2's research has `NO_COLOR` drop OSC 8 in the TUI. fx keeps it (`writeRawStyles`, `engine.zig:3853-3856`).
- **`COLORFGBG` is not part of a command's fingerprint**: a theme that changes under an open question would otherwise
  undo the approval.
- The terminal tests ran the TUI on `TERM=dumb`. They name a real terminal now, and three cases name the dumb one.

## Left

- With colours off nothing marks the chosen row of the `@` list: it is a grey bar and nothing else. fx's is the same
  (`composeFilePickerOptionRow`), so it is kept. The other menus mark it bold.
- On `TERM=dumb` an `ask` that can put a question still writes the paste marks (`ESC[?2004h`, `l`), as fx's does
  (`beginPasteMode`, `ask_presentation.zig:460-471`), and a cursor save, a margin reset and a cursor restore ahead of the
  question, which are xfx's own. A terminal that prints them shows a few stray characters.
- fx with a pinned theme hands down the `COLORFGBG` it was started with. xfx's commands inherit nothing, so they get
  none.
