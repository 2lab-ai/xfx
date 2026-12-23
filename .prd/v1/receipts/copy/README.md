# /copy takes a block of a reply, and Ctrl+V pastes text

Status: done. Measured 2026-12-23 on macOS 26.7.1 arm64, release builds, against the pinned fx v0.0.21
(`1e1110a90e22`), 40x120, `--jobs 2`.

| | xfx |
|---|---|
| Floor | main at `8b6292874` |
| Before | the 1.0 line at `c4c564e27`, which this branch has merged |
| After | this branch at `627b8c17a` |

One line of `src/clipboard.rs` changed after the last capture: a text read that was given up before it began starts no
tool. No screen shows it.

## Result

| | Before | After |
|---|---:|---:|
| **Pairs matched** | **100 of 255** | **139 of 255** |

No pair that matched before differs now, and none that matched at the floor. The causes `v21-copy-target` and
`v21-copy-notice` name nothing any more and are gone from the ledger.

| Scenario | Floor | Before | After | Pairs | What still differs |
|---|---:|---:|---:|---:|---|
| `copy-list` (new) | | 0 | 12 | 12 | |
| `paste-text` (new) | | 0 | 8 | 8 | |
| `image-paste` | 0 | 0 | 7 | 7 | |
| `copy-targets` | 1 | 1 | 7 | 7 | |
| `copy` | 0 | 0 | 5 | 5 | |
| `p5-panels-sweep-b` | 3 | 3 | 4 | 11 | Other commands' answers |

The same before and after: `composer-keys` 8 of 11, `help` 4 of 19, `image` 2 of 17, `image-composer` 6 of 8,
`image-undo` 5 of 5, `model-column` 8 of 8, `model-effort` 7 of 7, `model-speed` 12 of 12, `p5-ctrlo-help` 2 of 9,
`p5-ctrlo-mcp-args` 5 of 5, `p5-effort-fork-effort-column` 17 of 17, `p5-input-model` 7 of 7, `p5-panels-slash` 0 of 24,
`p5-panels-sweep-a` 4 of 33, `recall-edge` 0 of 3, `slash` 3 of 9, `slash-filter` 6 of 6, `trace` 0 of 4,
`trace-nowhere` 0 of 1. The columns of `/model` and `/effort` are among them because the list of `/copy` is drawn by the
same code.

Where `/copy` is typed in `p5-panels-sweep-a` and `recall-edge`, its own rows match. What differs there is the version and
the byte counts of `/stats` above them. In `trace` it is `/trace`'s own words, which are notices here and notes in fx.

`copy-list` first had a longer reply and matched 6 of 13. After a list closes, fx draws the rows that had scrolled off
again and xfx leaves the space under the composer empty. The scenario now fits the screen, so it measures the list alone.

## The list

`copy-targets`, `targets`: `/copy ` after one reply.

```text
fx v0.0.21                          xfx before               xfx after
┃ /copy                             ┃ /copy                  ┃ /copy
──────                              auto · model-a           ──────
        all                                                          all
        paragraph_run_this_first                                     paragraph_run_this_first
        cmd_echo_one                                                 cmd_echo_one
        paragraph_then_this_file                                     paragraph_then_this_file
        code_fn_main                                                 code_fn_main
        table_name_size                                              table_name_size
──────                                                       ──────
auto · model-a                                               auto · model-a
```

A reply that lands while a name is on the line (`copy-list`, `changed`, the same in both):

```text
┃ /copy heading_part
──────
        copy targets changed or unavailable; edit to refresh
──────
auto · model-a
```

Two unit tests of the list expected something else at first, and had not been run when they were committed. fx was asked
with the same replies and keys at 24x80: nine headings with six steps down, a page, a page, a step up and a step down, and
three replies with a block of one name, `/copy code_same_2` and two erased letters. The rows were the same in both at all
nine steps, so the expectations were corrected and not the list: a page past an end goes to the other end, and
`code_same_` leaves out `code_same`.

## The names and the bytes

fx's own module, `src/core/app/copy_targets.zig` at `1790ba8e6`, was built with Zig 0.17.1 and given the same replies as
`src/markdown/copy_targets.rs`. The names, their order and the bytes of each were compared.

| Replies | Count | Targets | Different |
|---|---:|---:|---:|
| Markdown of every kind, nested and broken | 720,000 | 5,785,106 | 0 |
| Shell transcripts | 480,000 | 1,248,482 | 0 |

A change of one character in xfx's reader gave 6 differences in 60,000, so the comparison can fail. Replies of about 1 MB
made to be slow took 0.30 s at most.

## Driven

The release build in a terminal, a model on the loopback, and scripts in place of `pbcopy`, `pbpaste` and `osascript`.

| What was done | What happened |
|---|---|
| Ctrl+V after `next: `, then `typed after`; an approval came up while the clipboard was still being read; its text was `1`, a line break, `1`, a line break | The approval stayed and the file was unchanged. After `3` (Don't apply) the draft was `next: 1`, `1`, `typed after`, and nothing had been sent |
| Ctrl+V at the approval | No clipboard tool started |
| `/copy cmd` with a `pbcopy` that never ends | `Failed to copy to clipboard.` after 5.1 s, no process left |
| `/copy` meanwhile | `/copy is still running. Wait for it to finish.` |

## Decided otherwise than fx

| fx v0.0.21 | xfx | Why |
|---|---|---|
| A text copy and a text read get 2 s | 5 s | The 1.0 scope says five seconds, which fx gives a file copy and an image |
| A failed copy or cut of a selection leaves a note | Nothing | Not in this unit |
| An empty bracketed paste reads the clipboard's image | It does not | Not in this unit |

## Found on the way

`cliptext` in the capture harness could not reach a text paste: the fake `osascript` answered an image read with success
while a text was set, which a real clipboard does not. `paste-text` matched 7 of 7 that way, because both products showed the same error.
The fake now fails that read, `test_a_clipboard_with_text_holds_no_image_and_one_with_nothing_set_is_left_alone` holds it,
and the numbers above are from after it.
