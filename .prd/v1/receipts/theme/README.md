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
| `v1-theme-hidden` (new) | — | 0 | 2 | On purpose: fx draws an approval white on white, xfx does not ("No hidden words" below) |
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

V1-STREAM and V1-CALLS were merged into this branch afterwards, and the security review's two findings fixed. At
`854ef5b75` the theme scenarios match as the table says, `p5-toolgroup-ctrlo` 3 of 6 as V1-CALLS has it.

The first sweep after V1-CALLS showed what the text of those pairs had hidden: with the Ctrl+O page open, a report
of light or dark left the page in its old colours. The page is written again only when its rows change, and rows that
name slots do not. The look they were written in is kept with them now, and no row of that page differs in colour alone.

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

## No hidden words

A file could draw an approval's command in its own background, so that it is allowed unread. Where the session takes a
theme by name (`Themes::find`, `src/tui/legible.rs`), every slot that carries text has a contrast of at least 3 to 1
with the background it is drawn on, or becomes black or white, whichever is further from it. The background is the
slot's own, else the theme's, else the one the terminal answered the launch with, else black or white by its mode. The
terminal's own text colour, which an answer's prose is in, is held to the same; xfx does not ask the terminal for it and
takes it for white on dark and black on light. Colours are judged as they go out, after the step down to 256 where the
terminal takes no more.

The four shipped themes, each on black for its dark form and on white for its light one, are changed in no slot, in 24
bits or in 256 colours, so fx's values stay the reference for the pairs. Three slots are outside the rule: `divider`,
`rule` and `quote` draw rules, borders and the rail of a quote and never a word. In the light form of all four they are
under 3 to 1 on white, 2.3 to 2.8, as fx has them.

`v1-theme-hidden` is `{"type": "dark", "background": "#ffffff"}` with an edit's review and a command's question open.
fx writes the command and the marked answer in `38;5;255`, near white, and xfx in black. The line-number colour of
`v1-theme-files`' editor theme was made a little stronger, since the rule would have changed it.

A light or dark report names no colour, so after one the background is taken for black or white until the next launch.

## Giving back

An exit, a stop, a death signal and a panic reset only the one of the two terminal colours that a theme set.
`a_signal_gives_the_terminals_own_colours_back` drives a signal and an exit with both, with the text colour alone and
with the background alone, on the built binary.

## Broken on purpose

Two rules were broken on purpose. Without `O_NOFOLLOW`,
`a_link_a_pipe_a_folder_and_a_large_file_are_refused_at_once` fails. With a preview that nothing takes back,
`however_the_theme_list_goes_away_the_theme_in_use_is_back` and
`a_preview_sets_the_terminals_colours_and_its_end_gives_them_back` fail.
