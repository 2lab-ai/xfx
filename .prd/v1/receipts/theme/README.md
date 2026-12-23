# Themes of fx v0.0.21

Status: done. Measured 2026-12-23 on macOS arm64, 40x120, `--jobs 2`, against the pinned fx v0.0.21
(`1e1110a90e22`). "Before" is the hosted full sweep at `8b6292874`. "After" is the release build of `0abe68fb3`, and
for `p5-usage-*` the debug build of `dfaa22ecf`, whose source is the same.

What a person gets, and where xfx differs, is in the `/theme` and the colour row of [parity.md](../../../../docs/parity.md).
The licence of the colours that are reused is in [UPSTREAM.md](../../../../UPSTREAM.md#values-reused).

## Result

| Scenario | Before | After | Pairs | What still differs |
|---|---:|---:|---:|---|
| `theme` | 1 | 9 | 9 | |
| `v1-theme-files` (new) | — | 5 | 5 | |
| `v1-theme-review` (new) | — | 1 | 4 | The words of a question, the Ctrl+O page (V1-CALLS) |
| `p5-inline-code-table` and its three variants | 8 | 12 | 12 | |
| `p5-inline-code-retint` and its three variants | 12 | 12 | 12 | |
| `p5-toolgroup-retint` and its three variants | 0 | 12 | 12 | |
| `p5-toolstop-retint` and its three variants | 0 | 12 | 12 | |
| `p5-toolgroup-live` | 0 | 4 | 4 | |
| `p5-toolgroup-ctrlo` | 0 | 3 | 6 | The Ctrl+O page |
| `p5-transcript-md`, `-light` | 0 | 6 | 10 | The Ctrl+O page |
| `allowlist-remember` | 2 | 7 | 7 | |
| `p5-permissions-early` | 1 | 11 | 11 | |
| `p5-permissions-early-probe-ask-after` | 0 | 0 | 1 | xfx honours a remembered deny, fx asks: approved in the ledger |
| `p5-usage-budget`, `-cached` | 2 | 33 | 35 | The first second of a fetch: fx shows its Token Pass row |
| `p5-usage-many`, `-noledger`, `-oidc` | 3 | 12 | 12 | |
| `p5-usage-codex`, `-nokey` | 0 | 0 | 8 | Sign-in, left out of 1.0 |
| `p5-usage-turns` | 0 | 0 | 20 | `user` or `global` in the notice of `/statusline` |
| `p5-panels*` (13 scenarios) | 19 | 38 | 149 | Words, commands and notices, no colour |
| `approvals`, `toolgroup` | 0 | 6 | 23 | The words of a question, the shell a command runs in |
| `filepicker` | 10 | 10 | 10 | |
| `quit` | 1 | 4 | 4 | |
| `copy-list`, `paste-text` | — | 20 | 20 | |
| `v1-no-color` | — | 5 | 6 | The chosen row of the `@` list is bold in xfx, on purpose |
| **The 49 scenarios with a "before"** | **59** | **191** | **357** | |

V1-ROWS, V1-MENUS and V1-COPY landed between the two sweeps, so the tool rows, the panels and the approvals are their
gain as much as this unit's. No scenario matches fewer pairs than before. Two kinds of row still differ in colour
alone: that bold one, and one cell of `» version: <build>`. The bytes of both sides give that notice one grey, so it
is the comparison's stand-in for the build's name. It is older than this unit: 22 rows in the sweep at the base of
V1-COPY, 17 now.

V1-STREAM was merged into this branch afterwards. At `998128aec` eleven of these scenarios match as many pairs as the
table says of them, and `streaming` 2 of 2. A theme picked while a line is still being written repaints that line too.

`p5-usage-*` pin a clock that only a build with debug assertions reads (`src/usage/clock.rs`). On a release build
`-budget` and `-cached` show today's months and match nothing, which looks like a regression and is not one.

`theme` is the list, two moves down, one up, Escape, Enter, a name nobody has and a name typed whole. It now waits for
the note of a saved theme to go before the next name: on a slow run fx's pair was taken 5.0 s after the choice and
xfx's 3.8 s, on either side of the note's four seconds. `v1-theme-files` picks a file in fx's format, a VS Code theme,
a file whose value is no colour, and `off`. The settings file each binary wrote after Escape and after Enter is in the
captures: nothing, then the theme. `v1-theme-review` is a change under `geist`: it showed that xfx left the number of a
changed line grey, where fx gives it the diff's colour. That is fixed.

## Themes in the ledger

`v21-theme` and `v21-label-colour` are gone: a difference they excused is a defect again. `own-theme-name` keeps the
comparison from reading the theme called `fx` as the product's name. `chosen-row-without-colours` names the bold row.

## Security

A theme file is input from outside. What holds:

- Only three channels and two switches come out of a value, and the sequence is spelt from them (`src/tui/theme.rs`,
  `Style::open`). The output check refuses anything else: `48;2` and the sixteen foregrounds came in, a slot's own name
  did not, and `OSC 10`, `11`, `110` and `111` only in a vector that declares them, `#rrggbb` or nothing.
- The file is opened by a name of 64 letters, digits, `-`, `_` and `.` in one folder, without following a link or
  waiting for a pipe's writer, and judged by the descriptor. At most 1 MiB to a file, 500 files
  to a list, and 8 MiB read to make it.
- What a file got wrong is quoted escaped and cut to 160 characters.
- The terminal's own colours are given back by the exit, by a stop, by a death signal and by a panic, and only where
  a theme set them.

Two rules were broken on purpose. Without `O_NOFOLLOW`,
`a_link_a_pipe_a_folder_and_a_large_file_are_refused_at_once` fails. With a preview that nothing takes back,
`however_the_theme_list_goes_away_the_theme_in_use_is_back` and
`a_preview_sets_the_terminals_colours_and_its_end_gives_them_back` fail.
