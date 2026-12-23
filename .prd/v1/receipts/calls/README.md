# One line for each request to a model

Status: done. Measured 2026-12-23 on macOS 26.7.1 arm64, release builds, against the pinned fx v0.0.21
(`1e1110a90e22`), 40x120, `--jobs 4`.

| | xfx |
|---|---|
| Before | the 1.0 line at `c4c564e27` (`ddaf600582cf`) |
| After | this branch at `5cc071db7` (`6da49fb8f34c`) |

The local set at `8b6292874` kept its scoreboards and not its screens, so the 57 scenarios that open Ctrl+O were
captured again at the base of this branch, and once more after it.

## Result

| | Before | After |
|---|---:|---:|
| **Pairs matched** | **166 of 355** | **196 of 355** |

No pair that matched before differs now. Nothing failed or timed out. Two of the 30 new ones, `rec-2.4` and `rec-3.2` of
`interrupt-recovered`, depend on the second a snap lands in: in a run an hour before they differed.

72 more pairs are pages of Ctrl+O on which every line is the same but these: the size of the system prompt and the names of
the tools, which the page says first, and `action: run` and `yield_time_ms`, two arguments that the script gives fx's
`shell` and not xfx's `terminal`. They push a page's edge by two rows for each command on it. That those rows are only pushed was checked: of the 100
rows that one side alone has at the edge of a page, 96 stand on another page of the other side, and four are line 1 of a
file whose other lines are there.

| Scenario | Before | After | Pairs | What still differs |
|---|---:|---:|---:|---|
| `fulltranscript-response-split` | 8 | 14 | 14 | |
| `p5-modified-arrows-full` | 6 | 11 | 11 | |
| `p5-input-question21` | 0 | 3 | 3 | |
| `p5-transcript-diffwrap2` | 2 | 3 | 3 | |
| `p5-question-resume-ctrlo` | 0 | 1 | 1 | |
| `p5-modified-page-keys` | 5 | 9 | 10 | The prompt and the tools |
| `p5-transcript-md`, `-md-light` | 3 | 4 | 5 | The prompt and the tools |
| `read-failures` | 2 | 4 | 6 | The prompt and the tools |
| `question-markdown` | 2 | 4 | 8 | What a resize leaves in the document |
| `p5-question-resume` | 0 | 1 | 4 | A `✗` fx puts on a failed call after a resume, where the panel left the document |
| `resume-tools` | 6 | 7 | 18 | The two arguments, the approval's words |
| `p5-transcript-resize` | 1 | 1 | 14 | The two arguments (13) |
| `p5-transcript-anchormid` | 2 | 2 | 8 | The two arguments (6) |
| `fulltranscript` | 6 | 6 | 15 | The two arguments (6), the approval's words (3) |
| `p5-transcript-anchor` | 2 | 2 | 6 | The two arguments (4) |
| `p5-toolgroup-ctrlo`, `-tc` | 3 | 3 | 6 | The two arguments (3) |
| `p5-transcript-records`, `-tz`, `-tzsys`, `-diffbad`, `-diffwide`, `-diffwrap`, `links`, `search-roots`, `timeout`, `fulltranscript-notice` | | | | The prompt and the tools |
| `p5-transcript-cancel` | 0 | 0 | 7 | The text of a line still arriving (V1-STREAM), on every screen after it |
| `p5-transcript-safe`, `-safetab`, `-diffodd`, `-diffwide2` | 7 | 7 | 12 | Marks that xfx names, a skin tone's cells, a carriage return at the end of a line that was read |
| `toolrows` | 3 | 3 | 4 | A failed edit (below), the two arguments |
| `interrupt-recovered`, `interrupt-recovery` | 5 | 7 | 11 | A line still arriving; the two pages differ only in the prompt, the tools and the two arguments |
| `p5-ctrlo-*`, `provider-ctrlo` | | | | Menus, `/fork`, and characters that a terminal draws wider |

The [ledger](../../../../scripts/fxcap/parity-ledger.toml) has no cause left that excuses a line of this page, and
`test_no_cause_excuses_a_line_of_the_transcript_page` holds it to that. Eight causes that excused whole pages or their
edges are gone. What is left is named row by row, but for the edges of the 11 scenarios with a command on the page.

That uncovered rows no cause names, none of them a line of this page: the words of an approval (`fulltranscript`,
`resume-tools`, `p5-transcript-diffask`), and the `✗` that fx puts on a failed call after a resume
(`p5-question-resume`).

## One pair

`interrupt-recovered`, `rec-transcript`: fx v0.0.21, and xfx now, without the prompt, the tools and the two arguments.

```text
┃ run it
  Dec 23 18:35:41

  18:35:41 · Gateway error · retrying (try 2)
    gateway · model-a · server error

  18:35:42 · model-a · 0.0 s · in 1,200 · out 40 · recovered on try 2

● Ran sleep 4
    18:35:42

  after recovery.
  18:35:47 · model-a · 0.1 s · in 1,200 · out 40

  Turn · 18:35:47 · 5s (↑2 ↓80)

  esc close · pgup/pgdn scroll
```

xfx before had a header with a full date over every entry (`2026-10-06 14:43:50.620 UTC · Tool`), a rail beside a call's
detail, and no line for a request.

## Behaviour

- A request has its line as it settles: the model, how long it took, the tokens the provider reported, `recovered on
  try N` when an earlier send of it failed. One that failed has two lines, and says whether it went again. A stop, and
  the notes of a compaction, are lines too.
- The line stands under the text it wrote, above the calls its reply wrote, and above a stop's line.
- A generation id is shown when the Gateway sends one. xfx makes none up, and says nothing in its place.
- A resume has the same lines in the same places, of the times they were.
- `● Asked` is in the document when a question is refused, as it happens. The calls written with it stay in one group
  above it.
- xfx keeps every entry of a session on the page. So a page key goes past a result of any length and past a compaction,
  live and resumed, where fx reads the older entries back from an archive.
  `a_page_key_walks_past_a_long_result_and_a_compaction_to_the_first_prompt` walks it, over a result of 3,000 lines.

## The session log

Each request is one `usage_recorded` frame with no totals and a `call` in it. The built binaries read each other's log:
the release build of this branch wrote a session with a failed, a recovered and an answered request; the build at
`c4c564e27` showed it, resumed it and added a turn; this one resumed that. `xfx session` prints the same text for it on
both. A log from before this has no such frames, and its page has no such lines.

A frame keeps up to 256 bytes of what the provider said of a failure, as the log already keeps a failed turn's. It is
masked where it is shown.

## Decisions

- The field is on a frame older builds know. A new kind of frame makes them refuse the log.
- A frame per request, and not one per turn: a crash keeps what was written before it.
- An edit whose text is not in the file keeps `text not found` on its line, then what was to be replaced by what, then
  the answer. fx writes the tool's whole answer on the line and again under it, and not what the edit was asked to do.
- Half an answer that a retry replaced is taken off the page when the whole one begins, as it is off the document.
- What a provider said of a failure is in `/trace`. The page has the kind of the failure, as in fx.
- A tab that a wrap moves to the next row goes to that row's next stop, as in fx v0.0.21.

## Checks

Unit tests of the modules touched (2,311, and 325 again after the last change to them), and `gateway` 104,
`permissions` 199, `tool_loop` 129, `sessions` 88, `session_compat` 9, `ledger_compat` 5. Of the terminal tests, the 52
that a request, a question, a resume, a compaction, `/trace` or Ctrl+O names: one of them,
`a_goal_left_at_its_question_keeps_the_question_the_draft_and_the_goal`, waits for a word that the row unit had
replaced at this base, and the 1.0 line has corrected it since. The whole suite and the whole smoke did not run.

An earlier form of this change wrote an answer's last line when its request settled, a moment before the turn was over,
and three compaction tests that pass at the base then typed `/compact` too soon. A request's line now waits for the
words the document has not been given yet (`a_requests_line_waits_for_the_words_the_presenter_holds_and_writes_none_of_them`).

## Not verified

- Widths other than 80 and 120 columns are tested, from 1 up, and not captured.
- `via <provider>`: read from the same fields as in fx, and tested on them. The scripted Gateway sends none.
- That fx's own `/compact` has no line here was read from its source and not captured.
