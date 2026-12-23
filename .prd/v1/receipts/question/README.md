# Questions keep their lines and their Markdown

Status: done, but for the rows a resize finds already written ([below](#left)). Measured 2026-12-23 on macOS
26.7.1 arm64, release build of `d6342b67e`, against the pinned fx v0.0.21 (`1e1110a90e22`), 40x120, `--jobs 2`.

## Screens

"Before" is the sweep of `8b6292874`. The two new scenarios have no row there and were run on `7945387fc`, the line this
unit started from.

| Scenario | Before | Now | Pairs | What still differs |
|---|---:|---:|---:|---|
| `question-field` | 3 | 10 | 10 | |
| `question-other` | 3 | 7 | 7 | |
| `p5-question-ctrl-j` | 1 | 10 | 10 | |
| `interrupt-question` | 2 | 3 | 3 | |
| `question` | 9 | 9 | 9 | |
| `p5-input-question20` | 10 | 11 | 11 | |
| `p5-rule-confirm-keys` | 7 | 12 | 13 | A tool row (V1-ROWS). |
| `p5-question-ctrl-j-panel` | 0 | 3 | 4 | The row of a call the model is still writing (V1-ROWS). |
| `question-tall`, new | 0 | 6 | 11 | The rows above the panel after a resize (V1-LONGTURN). |
| `question-markdown`, new | 0 | 2 | 8 | The same in 4, and Ctrl+O's own records in 2 (V1-CALLS). |
| `p5-transcript-question` | 0 | 2 | 5 | The same: 1 and 2. |
| `p5-approval-ctrl-j` | 0 | 0 | 8 | The tool rows above the question (V1-ROWS). The question stays up and is marked as in fx. |
| `p5-input-question21` | 0 | 0 | 3 | fx writes `● Asked` for a refused batch as it happens. xfx writes it on a resume only. |
| `p5-question-resume` | 0 | 0 | 4 | The same, and the tool rows. |
| `p5-question-resume-ctrlo` | 0 | 0 | 1 | Ctrl+O's records (V1-CALLS). |
| **All** | **35** | **75** | **107** | |

The rows this unit draws are the same in every pair, also where a pair differs for another cause: the panel with its two
rules and its keys in 11 of 11 screens of the new scenarios, and the answered batch in 7 of 7, Ctrl+O at 120 and at 60
columns among them.

`p5-input-question` (6 of 6), `p5-modified-arrows-question` (17 of 17), `p5-super-arrows-question` (16 of 16),
`p5-question-word-left` (16 of 16) and `interrupt-next-question` (1 of 1) matched before and at `4db45fe91`.

## One pair

`question-tall`, `short-down3`: a question of 31 lines on 14 rows, three choices down.

```text
fx v0.0.21 and xfx now                          xfx before
    Read these thirty lines:                    (refused: the screen is too small,
    • line 1 of the list                         and the model was told so)
    • line 2 of the list
    • line 3 of the list
    • line 4 of the list…
      ↑ 3 more
      4) Choice 4       What choice 4 does
      ↓ 3 more
```

## Behaviour

- One line of question is the bold heading with its own styles in it. Several are laid out as an answer is, by the same
  functions. A description is Markdown too. A label is one line of plain text.
- The answered batch is kept as questions and answers. Ctrl+O and a resume lay it out at their own width.
- An empty custom answer, or one of blanks, is not sent. The test that pinned the opposite now pins this.
- Only Enter answers a question, a permission question or a rule's confirmation (fx `c7bd101f67`).
- The keys of a lone question name no Tab. A batch keeps its count on a narrow row, as `2/3` if it has to.
- The marked choice stays bold, as it is in fx. An earlier reading had it plain: a tmux capture writes only what changes,
  and with choice 1 marked the heading's bold is still on. In `question`, `q1-down` both write `ESC[1m` before choice 2.

## Left

- **An answered question that is already in the document is not laid out again when the window changes size.** fx clears
  the screen and writes the whole document again. xfx leaves every finished row to the terminal, answers and notices
  alike. That is one change for all of them: ledger cause `resize-document-repaint`, V1-LONGTURN.
- A choice off the screen cannot be taken by its number. fx takes it. Kept from before, because nobody should pick what
  they cannot read.
