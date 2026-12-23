# Themes of fx v0.0.21

Status: done. Measured 2026-12-23 on macOS arm64 with the harness of this branch, `--jobs 2`, 40x120, release builds,
against the pinned fx v0.0.21 (`1e1110a90e22`). "Main" is the hosted full sweep at `8b6292874`.

What a person gets, and where xfx differs, is in the `/theme` and the colour row of [parity.md](../../../../docs/parity.md).
The licence of the colours that are reused is in [UPSTREAM.md](../../../../UPSTREAM.md#values-reused).

## Result

| Scenario | Main | After | Pairs | What still differs |
|---|---:|---:|---:|---|
| `theme` | 1 | 9 | 9 | |
| `v1-theme-files` (new) | — | 5 | 5 | |
| `p5-inline-code-table` and its three variants | 8 | 12 | 12 | |
| `p5-inline-code-retint` and its three variants | 12 | 12 | 12 | |
| `p5-toolgroup-retint` and its three variants | 0 | 12 | 12 | |
| `p5-toolstop-retint` and its three variants | 0 | 12 | 12 | |
| `p5-toolgroup-live`, `-tc` | 0 | 8 | 8 | |
| `p5-toolgroup-ctrlo`, `-tc` | 0 | 6 | 12 | The Ctrl+O page (V1-CALLS) |
| `allowlist-remember` | 2 | 7 | 7 | |
| `p5-permissions-early` | 1 | 11 | 11 | |
| `filepicker` | 10 | 10 | 10 | |
| `quit` | 1 | 4 | 4 | |
| `v1-no-color` | — | 5 | 6 | The chosen row of the `@` list is bold in xfx, on purpose |

The tool rows and the panels are V1-ROWS's and V1-MENUS's work too; this unit is measured on top of them. In every pair
that is left, no row differs in its colour alone but that bold one.

`theme` is the list, two moves down, one up, Escape, Enter, a name nobody has and a name typed whole. `v1-theme-files`
picks a file in fx's format, a VS Code theme, a file whose value is no colour, and `off`. The settings file each
binary wrote after Escape and after Enter is in the captures: nothing, then the theme.

## Themes in the ledger

`v21-theme` is gone: a difference on those screens is a defect again. `own-theme-name` keeps the comparison from
reading the theme called `fx` as the product's name. `chosen-row-without-colours` names the bold row.

## Security

A theme file is input from outside. What holds:

- Only three channels and two switches come out of a value, and the sequence is spelt from them (`src/tui/theme.rs`,
  `Style::open`). The output check refuses anything else: `48;2` and the sixteen foregrounds came in, a slot's own name
  did not, and `OSC 10`, `11`, `110` and `111` only in a vector that declares them, `#rrggbb` or nothing.
- The file is opened by a name of 64 letters, digits, `-`, `_` and `.` in one folder, without following a link or
  waiting for a pipe's writer, and judged by the descriptor. At most 1 MB, 500 files to a list, and 8 MB read for one.
- What a file got wrong is quoted escaped and cut to 160 characters.
- The terminal's own colours are given back by the exit, by a stop, by a death signal and by a panic, and only where
  a theme set them.
