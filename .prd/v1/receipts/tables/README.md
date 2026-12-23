# Tables and list numbers of fx v0.0.21

Status: done. Measured 2026-12-23 on macOS arm64 with the harness of this branch, `--jobs 2`, 40x120, against the
pinned fx v0.0.21 (`1e1110a90e22`). The xfx side is the release build at `a12c17c75`. The commits after it change
comments and documents only.

No cause in the [ledger](../../../../scripts/fxcap/parity-ledger.toml) names V1-TABLES. The scenarios below are all
the ones whose answer holds a table or a numbered list.

## Result

"Main" is the hosted full sweep at `8b6292874`, "before" the 1.0 line at `c35499df8`, where this branch starts.

| Scenario | Main | Before | After | Pairs |
|---|---:|---:|---:|---:|
| `table-wrap` | 0 | 0 | 2 | 2 |
| `prose-wrap` | 0 | 0 | 2 | 2 |
| `p5-transcript-md` | 0 | 0 | 3 | 5 |
| `p5-transcript-md-light` | 0 | 0 | 3 | 5 |
| `p5-modified-arrows-full` | 0 | 0 | 6 | 11 |
| `p5-modified-page-keys` | 0 | 0 | 5 | 10 |
| `fulltranscript-response-split` | 5 | 5 | 8 | 14 |
| `links` | 3 | 5 | 5 | 6 |
| `p5-inline-code-table` and its three variants | 8 | 8 | 8 | 12 |
| `copy-targets` | 1 | 1 | 1 | 7 |
| `p5-ctrlo-wider-mod` | 0 | 0 | 0 | 2 |
| **All 14** | **17** | **19** | **43** | **76** |

No pair that matched before differs now. What holds the other 33. The unit is a reading of the rows: the scoreboard
leaves most of these pairs without a cause.

| Pairs | Difference | Unit |
|---:|---|---|
| 21 | The records of Ctrl+O: headers, one line per model call, the session record | V1-CALLS |
| 6 | The list of `/copy` | V1-COPY |
| 4 | fx recolours the code in a table when the theme changes | V1-THEME |
| 2 | Emoji that xfx names because a terminal draws them wider | V1-QA |

## Narrow screens

Three answers written for this: a Korean table of five columns and one of paths, a table with `<br>` and a numeric
one of seven columns, and a list from 8 to 100 with nested, task and quoted items. The rows of the answer, as text:

| Columns | Before | After |
|---:|---:|---:|
| 120 | 1 of 3 the same | 3 of 3 |
| 60 | 0 of 3 | 3 of 3 |
| 46 | not taken | 3 of 3 |
| 34 | 0 of 3 | 3 of 3 |

In Ctrl+O the lists are the same at every width. The tables stand between other headers there, so they were not
paired. Every row the document shows of them, 119 in four captures at 34 and 60 columns, is in Ctrl+O too.

The Korean table at 34 columns, before and after:

```
┌─────┬─────┬──────┬─────┬─────┐     번호: 1
│ 번  │ 항  │ 설명 │ 담  │ 상  │     항목: 로그인 흐름
│ 호  │ 목  │      │ 당  │ 태  │     설명
├─────┼─────┼──────┼─────┼─────┤       토큰이 만료되면 다시 로그인을
│   1 │ 로  │ 토큰 │ 지  │ 완  │       묻고, 입력하던 글은 그대로
│     │ 그  │ 이   │ 원  │ 료  │       둔다.
│     │ 인  │ 만료 │ 팀  │     │     담당: 지원팀
│     │ 흐  │ 되면 │     │     │     상태: 완료
```

## Against fx's own renderer

A scratch program over the source at `1790ba8e6`, built with Zig 0.17.1, calls fx's `parseTablePayload`,
`renderTableForTranscript` and `wrapAssistantText`. It made the goldens in `src/tui/blocks.rs`: 16 tables, every width
from 3 to 120, compared byte for byte.

| Random input | Screens | Different |
|---|---:|---:|
| 1,200 tables, 3 to 140 columns | 165,600 | 0 |
| 900 lists, 20 to 100 columns | 72,900 | 46 |

- Every table screen is compared as text, and one in seventeen also by the colour and link of each cell. The tables mix
  Korean, Japanese, emoji, paths, links, code, `<br>`, tabs, empty cells and short rows.
- All 46 list screens are one older difference. When the last two words of a line do not fit a row together, xfx
  still takes both down if they are one cell too wide: it does not count the blank between them
  (`orphan_at_space`, `src/tui/prose.rs`). fx counts it since v0.0.21. The rows break one word earlier, and nothing is
  lost.

## Behaviour

- In a table, a word of up to 16 cells is whole at every width xfx runs at. The one exception is fx's too: a blank after a `<br>` takes a
  cell that no column makes room for, so a word there can lose its last letter to the next line.
- `/trace` on a table with four invented keys shows none of them, before and after. A reply is masked before it is
  Markdown, so where a table wraps cannot uncover a key.
- With the 16 cells set to 8 on purpose, seven tests failed. The tests of this change on the old code: 15 failed.

## Not changed

- The colours a theme can give rules and list markers. fx's own theme leaves them empty, so the rows are equal without
  them. V1-THEME brings the slots.
- A table already on the screen keeps its width when the window is resized, and a narrower terminal breaks its rows.
  fx draws it again. It was so before this change. V1-LONGTURN has resizing.
- Below three columns fx draws a label without its bold and xfx keeps it. The screen is never that narrow.
