# A line shows while it is being written

Status: done. Measured 2026-12-23 on macOS 26.7.1 arm64, release builds, 40x120, against the pinned fx v0.0.21
(`1e1110a90e22`).

| | xfx |
|---|---|
| Before | the 1.0 line at `c4c564e27`, where this branch starts |
| After, the 49 scenarios | this branch at `f7237ba32` |
| After, the cost and 8 of the scenarios again | this branch at `3ef799c4e`, which cuts a line of more than 16 KiB. The commits after it change tests and documents only |

## The screens

The local set at `8b6292874` kept its scoreboards and not its screens, and there `v21-partial-line`, the one cause that
named this unit, covered one pair. So every scenario that takes a screen while a turn runs, 49 of them, was captured at
the base of this branch and once more after it.

| | Main | Before | After |
|---|---:|---:|---:|
| **Pairs matched** | 52 of 218 | **106 of 218** | **168 of 218** |

"Main" is the hosted full sweep at `8b6292874`. What it lacks against "before" is the work of other units.

No pair that matched before differs now. The cause is out of the
[ledger](../../../../scripts/fxcap/parity-ledger.toml).

| Scenario | Main | Before | After | Pairs | What still differs |
|---|---:|---:|---:|---:|---|
| `streaming` | 1 | 1 | 2 | 2 | |
| `interrupt2` | 0 | 0 | 9 | 9 | |
| `p5-cancel-double-escape-turn` | 0 | 0 | 5 | 5 | |
| `model-column-reask` | 1 | 1 | 4 | 4 | |
| `p5-rule-confirm-keys-turn` | 0 | 0 | 3 | 3 | |
| `p5-submit-preview-full` | 3 | 5 | 8 | 8 | |
| `p5-submit-preview-fresh` | 3 | 3 | 5 | 5 | |
| `model-reask` | 1 | 2 | 4 | 4 | |
| `p5-submit-preview-first`, `-notice`, `-oneread` | 5 | 6 | 9 | 9 | |
| `p5-transcript-submit`, `-submit-multi` | 7 | 7 | 9 | 9 | |
| `model-busy`, `model-busy-known` | 0 | 2 | 4 | 4 | |
| `rename-midturn` | 0 | 2 | 3 | 3 | |
| `interrupt` | 2 | 2 | 9 | 12 | fx had not taken its second Escape in time; 12 of 12 on the last build |
| `p5-transcript-cancel` | 0 | 0 | 6 | 7 | The Ctrl+O page |
| `interrupt-recovered` | 0 | 5 | 9 | 10 | The Ctrl+O page |
| `interrupt-retry` | 1 | 3 | 7 | 8 | Which try a snap catches. The last build had 3 of 8 once, its third try after the 2.5 s snap, and 7 of 8 when it was run again |
| `p5-lifecycle-retry` | 0 | 1 | 4 | 7 | The words of a refused request |
| `p5-effort-fork-effort-menu` | 7 | 16 | 17 | 18 | The hint row beside a long message |
| `notice-midstream` | 0 | 0 | 1 | 4 | The grey of a notice's version |
| 21 more with pairs | 21 | 50 | 50 | 87 | The notices of `/fork`, `/resume`, `/credits`, `/statusline`, `/trace` and a steer, the grey of a version, the approval's words, the Ctrl+O page |

Three xfx captures of the after side (`retry-resend`, `p5-submit-preview-fresh`, `p5-transcript-md`) failed in the
harness on a loaded machine (in two of them its fake gateway never listened) and were taken again once. fx's inventory timed out in that run; the
one of an earlier run of the same fx was used, and it counts surfaces, not pairs. The 8 scenarios taken again on the
last build are `streaming`, `interrupt`, `interrupt2`, `interrupt-retry`, `retry-resend`, `notice-midstream`, `links` and
`p5-transcript-cancel`: the other six matched as in the table.

## The cost

One answer of 20,000 tokens (131,140 bytes: headings, prose with bold and code, lists, tables, code) from a loopback
provider, 200 tokens a second for 100 seconds. Both builds ran at the same time, at a load of 110 to 250.

| | Before | After |
|---|---:|---:|
| First word on the screen | 97 ms | 18 ms |
| A word of prose, sent to shown: median | 1,649 ms | 12 ms |
| The same, 95th percentile | 1,942 ms | 23 ms |
| The same, longest | 2,023 ms | 102 ms |
| A cell of a table: median | 1,600 ms | 126 ms |
| A word of a code block: median | 1,601 ms | 201 ms |
| Last word, after the stream ended | 941 ms | 17 ms |
| Bytes to the terminal | 374,485 | 734,817 |
| Frames | 1,110 | 3,922 |
| Bytes a frame | 337 | 187 |
| CPU, all threads | 3.79 s | 5.21 s |
| CPU a frame | 3.4 ms | 1.3 ms |

An earlier pair of runs at a load of 230 to 300 had 1,659 ms and 21 ms for the median, 369,572 and 685,645 bytes.

The delay before was not the wait for the end of a line alone: the pacer let 400 to 5,000 bytes a second out. fx
v0.0.21 has no such rate any more.

One line with no break, 200 tokens a second: 2,300 words cost 0.9 s of CPU over 11.5 s. Past 16 KiB nothing more of the
line is drawn until it ends, and 6,000 words cost 1.7 s over 30 s.

A finished line is written twice: drawn on the band, then placed in the document. Leaving the drawn cells where they are
saved 9 % of the bytes (84,133 against 92,097 on 2,400 tokens) and was taken out again: it was a second way to write a
document row.

## How it works

- `MarkdownProcessor::unfinished` renders what the presenter still holds, with every open mark closed. It changes
  nothing that is committed: the same calls with and without it write the same bytes.
- The band draws those rows on top, in place, by what changed. They are never rows of the document, so nothing of them
  can reach the scrollback, and a retry takes a half answer back as it did.
- The update that writes the finished line into the document takes it off the band.

`what_a_stream_leaves_is_what_the_whole_answer_writes` streams one answer 1, 3 and 11 characters at a time on
three screens and compares the screen and the scrollback with the answer written whole.
`a_stream_never_moves_the_composer_up_nor_shows_a_mark` looks at every one of its screens, a character at a time.

## Decisions

- A table, a code panel and a rule stay hidden until they are whole, as the brief says. fx draws the first two row by row.
- A line of digits alone is hidden. fx shows the `1`, takes it away at `1.` and puts it back with the text.
- 4096 in fx is a queue of tails that wait for their frame, not a number of cells. xfx keeps the newest tail only, and
  its bound is 16 KiB of one line.
- A stop and a cut keep the line as it was drawn, as fx does.
- A blank row stands over the turn's row while a line is unfinished, as in fx.

## Left as it is

- The filter for secrets holds back letters that may begin the name of one (`a`, `s`, `t`, `co`) until the next piece
  of text. A stream that stops there shows its last word without them.
- The Ctrl+O page does not show the unfinished line.
