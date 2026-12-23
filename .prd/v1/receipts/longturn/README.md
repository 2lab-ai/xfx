# A long turn stays quick, and a window can change size

Status: done. Measured 2026-12-23 on macOS arm64, release builds, 40x120, against the pinned fx v0.0.21
(`1e1110a90e22`). Other work kept the machine at a load of 25 to 970 for most of it and of 5 at the end. Both builds of a
pair of runs ran at the same time.

**With 500 finished rows a key is on the screen in 0.2 to 0.3 ms on a quiet machine, 1.5 and 2.9 ms at the 95th percentile
in the worst case, a call arriving every 50 ms.** That is far under 16 ms. It was before this branch as well, at 4.3 and
5.2 ms: only a machine with other work on it took it over.

**A window that changes size shows the document as a window of that size would.** No row for the old width stays, no line
is lost, and what scrolled off is left as it is.

| | xfx |
|---|---|
| Before | the 1.0 line at `2386d237a`, without this branch |
| After, the cost | this branch at `37341ab4b` |
| After, the quiet runs | this branch at `044a719d6`, which adds to a resize only |
| After, the screens and the real terminal | this branch at `000e0009c`. What it adds is late answers, and the blank row over a first paragraph |

## What the numbers asked for

| Question | Answer | Built |
|---|---|---|
| A key while six commands print | 0.2 to 0.9 ms at 10, 100 and 500 finished rows, 0.3 to 13 ms at the 95th percentile | Nothing |
| A key while an answer streams | 0.2 to 0.9 ms, 0.3 to 10 ms | Nothing |
| A key while a call arrives every 50 ms, 500 rows in one group | 4.3 and 5.2 ms at the 95th percentile on a quiet machine, over 16 ms in 6 of 9 runs beside other work | A changed file is found by its name: 1.5 and 2.9 ms, over in 3 of 9 |
| Page Up and Page Down on Ctrl+O | 2 to 3 ms of the screen thread at 100, 2,000 and 10,000 entries | Nothing |
| Ctrl+O on a 256 KiB result | 6 to 9 ms to open, 2 to 4 ms a page | Nothing |
| A window that changes size | Up to eleven lines of an answer lost for good, the rest cut or run on | The document on the screen is written again |
| `/stats`: `footer_updates`, `stream_chunks` | Constants, 0 | Counted |

## The screens

| Scenario | Before | After | Pairs | What still differs |
|---|---:|---:|---:|---|
| `h1-resize` | 1 | 3 | 3 | |
| `p5-input-at-resize` | 1 | 5 | 6 | The `@` list's window, one row, on the first Up after a shrink |
| `question-markdown` | 4 | 8 | 8 | |
| `question-tall` | 6 | 11 | 11 | |
| `resize-document`, new | 1 | 11 | 12 | A closed menu's rows |
| `p5-transcript-question` | 2 | 3 | 5 | The Ctrl+O page: the size of the system prompt and the names of the tools |
| `p5-transcript-records` | 1 | 1 | 4 | The same |
| `p5-transcript-resize` | 1 | 1 | 14 | The same page's edge, two rows for each command on it (`v21-page-edge`) |
| `p5-transcript-tallfirst` | 2 | 2 | 2 | |
| `p5-ctrlo-wider-inline-fam` | 0 | 0 | 7 | Glyphs a terminal draws wider are named on xfx. `resized` differs in nothing else now |
| `status-version-stats` | 1 | 1 | 8 | Each product's own bytes; the rows of `/status` |
| **All** | **20** | **46** | **80** | |

"Before" is the 1.0 line without this branch, captured within two hours of the other. `v21-main-b2883e25` kept its
scoreboards and no screens: there `h1-resize` had 1 of 3, `p5-input-at-resize` 1 of 6, `p5-transcript-question` 0 of 5,
`p5-transcript-resize` 1 of 14 and `p5-transcript-tallfirst` 2 of 2.

The scenarios of an answer that streams, which the blank row over a paragraph could have moved, are as the stream unit left
them: `streaming` 2 of 2, `interrupt` 12 of 12, `p5-submit-preview-full` 8 of 8, `p5-transcript-cancel` 6 of 7,
`notice-midstream` 1 of 4, `interrupt2` 9 of 9. That last one had 8, and once 2, on a loaded machine, where its second
Escape comes too late: the base had the same 2 then, and 9 when the after had 9.

`resize-document` is new: prose, a list, a table, a code panel and a rule, taller than the screen. It goes narrower,
shorter, wider and back, idle, under a menu, inside an answer whose stream is held, and under a question.

The two causes that named this unit, `resize-document-repaint` and `at-resize-band-at-the-bottom`, are out of the
[ledger](../../../../scripts/fxcap/parity-ledger.toml). What they covered besides has a name of its own now, and none of
it is a row for an old width: `at-list-window-after-a-shrink` and `menu-closed-rows`. Both are on the base as well.

A third difference of `resize-document` was traced and fixed: an answer whose first paragraph came whole, on a full
screen, stood directly under the prompt. The document was moved out of the band's way before the band was placed for the
rows about to be written, and since `c8ae49478` (2026-12-23) a turn's band has a blank row of its own there. A person saw
it in any answer with a short first paragraph. The band is placed first now
(`a_first_paragraph_that_comes_whole_leaves_the_blank_row_over_it`, which failed before).

## A real terminal

tmux 3.7b, an answer of 40 numbered lines, 120 columns. A line is lost when it is neither on the screen nor in the
scrollback.

| What the window did | Lost before | Lost after | In the scrollback twice, after |
|---|---|---|---|
| 24, 30, 20, 40, 30 rows | 11 lines (30 to 40) | none | none |
| 30 to 20 and back, a row at a time | 4 | none | none |
| 30 to 20 and back at once | 3 to 5 lines, 16 of 16 times | none, 60 times | none |
| Dragged, a new height every few milliseconds | 2 to 6 lines, 6 of 6 times | none, 45 times | none |
| 80, 60, 120, 160, 120 columns | none | none | 6 (29 to 34) |
| Four sizes while an answer streams | 8 | none | 3 or 4 |
| Taller over 60 rows of the shell's | all 4 of a short answer, 2 of the shell's | none | none |

"At once" and "dragged" were found late, on builds of this branch that passed everything else:

- tmux is on the next size at once and tells the program in it up to 250 ms later, so rows for 20 were written on a screen
  of 30: a line was lost in 12 of 16. The terminal is asked how large it is.
- It can change again between its answer and the rows, some milliseconds: 1 of 18 drags. It is asked once more right behind
  the rows, and when they met another size they are written again.

## The cost

Time from a key to the frame that shows it, median and 95th percentile, 120 keys. "Work" is instructions a frame, in
millions, and the CPU of the screen thread a frame. The floor is the same measurement of `cat`.

| Finished rows | Meanwhile | Before | After | Floor, 95th | Work before | Work after | Thread before | Thread after |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| 10, one group | six commands print | 0.5, 2.1 ms | 0.5, 1.1 ms | 0.7, 0.7 ms | 5.6 M | 5.7 M | 0.6 ms | 0.6 ms |
| 10, one group | a call every 50 ms | 0.5, 3.3 ms | 0.5, 3.1 ms | 1.8, 6.1 ms | 13.2 M | 13.3 M | 0.9 ms | 0.9 ms |
| 10, one group | an answer streams | 0.6, 2.6 ms | 0.6, 3.9 ms | 2.5, 3.3 ms | 5.5 M | 5.5 M | 0.6 ms | 0.6 ms |
| 100, one group | six commands print | 0.4, 0.6 ms | 0.4, 0.6 ms | 0.1, 0.0 ms | 7.9 M | 7.8 M | 0.6 ms | 0.6 ms |
| 100, one group | a call every 50 ms | 0.4, 1.9 ms | 0.4, 2.0 ms | 0.1, 0.1 ms | 18.6 M | 17.9 M | 1.1 ms | 1.1 ms |
| 100, one group | an answer streams | 0.4, 0.7 ms | 0.4, 0.6 ms | 0.1, 0.1 ms | 5.5 M | 5.6 M | 0.5 ms | 0.5 ms |
| 500, one group | six commands print | 0.9, 5.6 ms | 0.8, 4.8 ms | 3.3, 2.4 ms | 16.8 M | 13.2 M | 1.4 ms | 1.1 ms |
| 500, one group | a call every 50 ms | 2.2, 19.5 ms | 1.1, 8.9 ms | 2.7, 2.6 ms | 64.1 M | 41.6 M | 4.5 ms | 2.6 ms |
| 500, one group | an answer streams | 0.7, 3.9 ms | 0.7, 3.5 ms | 1.4, 1.2 ms | 5.5 M | 5.5 M | 0.6 ms | 0.7 ms |
| 10, groups of five | six commands print | 0.5, 1.7 ms | 0.6, 2.1 ms | 0.9, 1.9 ms | 5.7 M | 5.8 M | 0.6 ms | 0.6 ms |
| 10, groups of five | a call every 50 ms | 1.2, 5.9 ms | 1.3, 9.9 ms | 2.9, 5.7 ms | 14.1 M | 14.4 M | 1.1 ms | 1.1 ms |
| 10, groups of five | an answer streams | 0.6, 10.3 ms | 0.7, 5.7 ms | 0.4, 0.3 ms | 5.6 M | 5.7 M | 0.6 ms | 0.6 ms |
| 100, groups of five | six commands print | 0.5, 5.4 ms | 0.5, 13.3 ms | 2.9, 1.6 ms | 6.6 M | 6.7 M | 0.6 ms | 0.6 ms |
| 100, groups of five | a call every 50 ms | 0.6, 2.9 ms | 0.6, 2.6 ms | 1.1, 0.1 ms | 15.8 M | 15.5 M | 1.1 ms | 1.1 ms |
| 100, groups of five | an answer streams | 0.9, 8.4 ms | 0.9, 4.4 ms | 0.3, 0.7 ms | 5.6 M | 5.7 M | 0.6 ms | 0.7 ms |
| 500, groups of five | six commands print | 0.5, 0.9 ms | 0.5, 1.0 ms | 0.3, 0.3 ms | 9.5 M | 9.4 M | 0.6 ms | 0.7 ms |
| 500, groups of five | a call every 50 ms | 0.6, 1.7 ms | 0.5, 1.6 ms | 0.1, 0.1 ms | 25.2 M | 24.9 M | 1.0 ms | 1.0 ms |
| 500, groups of five | an answer streams | 0.6, 1.2 ms | 0.6, 0.9 ms | 0.3, 0.1 ms | 5.5 M | 5.5 M | 0.6 ms | 0.6 ms |

The row the brief asks about is 500 rows in one group with calls arriving. Its paired runs, 95th percentile of a key, the
two quiet ones first:

| Load at the start | 4 | 5 | 26 | 31 | 32 | 39 | 59 | 59 | 61 | 68 | 72 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Before | 5.2 ms | 4.3 ms | 11.3 ms | 9.7 ms | 19.5 ms | 53.4 ms | 40.3 ms | 25.5 ms | 151.1 ms | 18.6 ms | 4.7 ms |
| After | 2.9 ms | 1.5 ms | 6.3 ms | 6.1 ms | 8.9 ms | 22.0 ms | 27.3 ms | 13.0 ms | 105.4 ms | 9.2 ms | 3.4 ms |
| Work before | 65 M | 54 M | 73 M | 61 M | 64 M | 66 M | 67 M | 61 M | 234 M | 77 M | 67 M |
| Work after | 43 M | 37 M | 47 M | 43 M | 42 M | 40 M | 38 M | 42 M | 106 M | 48 M | 44 M |

The load does not order them: it is a mean over a minute, and what a key meets is the moment. The nine busy runs are
of five pairs of builds. The two at 59 are of the last one, `000e0009c`: the quiet runs were made two commits before it, and
the work of a key is the same.

At a load of 970 the build this branch started from showed no key within 20 s. What is left is even: a profile of the
screen thread has it asleep 91 % of the time, and the rest spread over the text of the rows. A group is laid out on each of
its events; once a frame would be the next step, and these numbers do not ask for it.

Bytes a frame are the same on both builds, 62 to 200 above: neither writes the document again for a key.

A resize, 12 of them, to six sizes and back:

| Finished rows | Idle before | after | In a stream before | after | Screen thread before | after |
|---|---:|---:|---:|---:|---:|---:|
| 10, one group | 57 ms | 57 ms | 60 ms | 59 ms | 0.8 ms | 2.4 ms |
| 100, one group | 58 ms | 59 ms | 56 ms | 57 ms | 0.8 ms | 3.1 ms |
| 500, one group | 55 ms | 65 ms | 56 ms | 63 ms | 0.9 ms | 6.2 ms |
| 10, groups of five | 56 ms | 62 ms | 58 ms | 64 ms | 0.8 ms | 2.7 ms |
| 100, groups of five | 53 ms | 63 ms | 56 ms | 62 ms | 0.8 ms | 3.6 ms |
| 500, groups of five | 58 ms | 65 ms | 56 ms | 64 ms | 0.8 ms | 7.2 ms |

50 ms of the time is the wait for the end of a drag. The base wrote the band alone, 208 to 358 bytes; the document on the
screen is 4 to 5 KB. At 2,000 rows a resize takes the screen thread 33 ms, once.

Page keys on Ctrl+O, a session read back from its log, the page counted up to its first prompt:

| Entries | Page Up, screen thread | Page Down | Work | First open |
|---:|---:|---:|---:|---:|
| 100 | 2.3 ms | 2.2 ms | 8.7 M | 2.2 ms |
| 2,000 | 2.3 ms | 2.4 ms | 9.0 M | 8.1 ms |
| 10,000 | 3.1 ms | 3.2 ms | 12.1 M | 32.7 ms |

So the walk over every entry (`measure`) is about 3 M instructions of a key at 10,000.

## How it works

- **The newest 2,048 rows are kept as lines** (`src/tui/transcript/written.rs`), with the layout of whatever is laid out
  by width: tables, code panels, rules, tool groups, a question's answers, the turn's summary. After a resize they are laid
  out for the new width and written with the band, in one synchronized update.
- **The terminal is asked** how large it is and where its cursor is (`CSI 18t`, `CSI 6n`; `src/tui/resized.rs`). The rows
  of the band are known, so what is over it is the document's or the scrollback's: rows not in the scrollback are written
  into it, rows a taller window took out go back.
- **It is asked again behind the rows**, without waiting (`Proof`). An answer is held to its own question however late it
  comes, and rows whose answer has not come when the size changes again are written again.
- **It is waited for 250 ms**, and 250 more for a size xfx has not been told of. One that never answers gets every row
  that was on the old screen: some twice, none lost.
- **A changed file is found by its name.** A turn that changes many files asked every row of its group for each of them:
  500 files are 500 * 499 / 2 = 124,750 questions each time the group is laid out. A test counts none now (`Changed` in
  `src/tui/toolgroup.rs`).
- **`/stats`** counts the footer's rows a landed frame wrote, and the pieces of replies the document was given, as fx counts
  them. fx says 37 and xfx 38 on the same screen before a turn.

## Decisions

- **The scrollback is not erased.** fx sends `ESC[3J` and writes everything again. That takes what the shell printed
  before the session with it, and the unit asks that what scrolled off is left alone. So rows that scrolled off keep the
  width they were written at, and after a change of width some rows on the screen are in the scrollback as well.
- **The screen is blanked row by row**, not with one erase: tmux puts a screen that is erased whole into its history.
- **The counters are counted, not removed**: fx v0.0.21 counts both.
- **The lookup stays**, although a quiet machine did not ask for it: it is a third of the work of such a frame, and
  beside other work the base went over 16 ms.

## Limits

- A resize while Ctrl+O or an approval holds the other buffer is written when that is given back, without asking, so rows
  can be in the scrollback twice.
- A terminal that did not answer at launch is not asked, and one that does not say its size is believed to have the one xfx
  was told.
- tmux is the one real terminal this was driven on. Ghostty and others were not run.
- One answer that never comes ends the asking for that session: then every row that was on the old screen is written again,
  some twice, none lost.
- Found here and on the base as well, not touched: a menu that closes over a full screen leaves its rows blank under the
  band until the next row or the next size; a paragraph whose last space falls past the margin has two blank rows under it.

## Checks

At `521bd46cb`: `cargo fmt --check` and `cargo clippy --locked --all-targets -- -D warnings` are clean, 3,711 tests of
`tui::` pass (5 ignored, as before), 17 tests of `tests/tui.rs` by name pass, `check-no-stubs` and `check-xfx-identity`
pass. The full suite, the full sweep and the smoke did not run here.

The rule of this unit is `a_screen_of_another_size_holds_what_one_of_that_size_from_the_start_does`: with nothing open, a
stream, the slash menu, a question and an approval, to six sizes and back, on a terminal that answers and one that does
not, every row is the one a session of that size shows.

The deliberate break: the document is not written again after a resize. Six tests go red, that one and
`no_size_a_window_goes_through_loses_a_line_of_the_document` among them. With the terminal's own size ignored,
`a_size_the_terminal_has_left_already_is_not_written_for` does. Both were put back.

Two cases of an answer that is late failed first and pass now: `a_late_answer_is_not_taken_for_a_later_questions` (a line
was lost) and `a_late_answer_does_not_take_a_size_that_is_still_owed_to_the_screen` (the old width stayed on the screen).

The harness and its raw numbers are outside the repository.

## For issue #26, a draft that is not posted

> **Measured: retained-body reuse is not worth porting to the main-screen design.**
>
> fx keeps the body of a frame and reuses it, because each of its frames composes the whole transcript. An xfx frame does
> not: a finished row is the terminal's, and a frame writes the band and the rows that are new. With 10, 100 and 500
> finished tool rows in groups of five a key costs about the same while commands print: 0.5 ms from the key to its frame,
> 6 to 9 million instructions, about 70 bytes. There is no body in it to reuse.
>
> The two places where the length of the document did show were not frames of a body:
>
> - One open tool group is laid out again on each of its events. With 500 changed files that was quadratic, and is a lookup
>   now.
> - A resize writes the document on the screen again. It lays out at most the newest 2,048 rows, 2 to 7 ms of the screen
>   thread at 10 to 500 rows, once for each resize.
>
> Suggest closing. Reopen if a frame ever composes rows that have already been written.
