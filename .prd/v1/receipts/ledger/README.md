# Every difference from fx v0.0.21 has an end

Status: done. Measured 2026-12-24 on macOS arm64, 40x120, against the pinned fx v0.0.21 (`1e1110a90e22`), at a load of 5 to 29.

The question of this unit was not how many screens are the same. It was whether a person is worse off with xfx's screen
than with fx's, for each one that is not.

| Full comparison | The same | Of | Kept on purpose | The rest |
|---|---:|---:|---:|---:|
| First at v0.0.21, `8b629287c` | 700 | 2,536 | 0 | 1,836 |
| Second slice, `b2883e25d` | 891 | 2,536 | 0 | 1,645 |
| Last slice before the commands, `fb2e41f3e` | 1,508 | 2,613 | 0 | 1,105 |
| With the commands, `ae8f4e96f` | 1,630 | 2,613 | 0 | 983 |
| The 1.0.0 tree, `ff5441482` | 1,865 | 2,625 | 702 | 54, and 4 of a scene that did not run |
| **The same with what it found fixed**, 12 scenes run again | **1,876** | **2,625** | **704** | **45** |

Of the 54 at `ff5441482`, 23 stand beside an approved difference of the same screen and 7 hold a clock. The other 31 were read one by one, below.

## What was wrong and is fixed

Found by reading the pairs, each with a test that failed first:

- Escape twice cleared a draft that had been typed on in between.
- A failed request was shown as the provider's JSON.
- The question about a command said `terminal.exec shell=/bin/bash cwd=api`.
- A paste over the limit with a key behind it said that the key was ignored, and not that the text was not taken.
- `/model` named an effort level for a model that has none.
- xfx did not say that a session is not saved without `HOME`.
- A first paragraph stood directly under the prompt when a table followed it.
- `/workspace` opened a list of one row under the command it had just written.
- A session whose images are gone said `xfx: Io` or `xfx: InvalidSessionFormat`.
- A key of somebody else's that a provider quotes in its refusal went to stderr and the log unmasked.

## What stays different

74 differences, each with its reason in [What stays different from fx v0.0.21](../../../../docs/parity.md). In
`scripts/fxcap/parity-ledger.toml` each is held to the words that differ, and `scripts/fxcap/test_approvals.py` shows for
each, on a row from a capture, that a word changed in it is a defect again. The agent that drives 1.0 decided them. The
owner has not chosen them one by one.

One approval was taken back while this was written: words sent while a command runs were said to wait for it. A slow run
had shown that. xfx sends them after a second, which
`words_sent_while_a_command_runs_reach_the_model_and_leave_it_running` holds and the full comparison shows.

## The 31 pairs that no rule covers

| Pairs | What differs | A person |
|---|---|---|
| `skills`, 7 | `.xfx` is a letter longer than `.fx`, so a long path wraps three columns earlier | sees the same words |
| `interrupt-retry`, 3 | The scene sent its second prompt as the retried answer arrived. It waits for the answer now: 8 of 8 | – |
| `h1-refuse`, `h1-refuse-pause`, `h1-mcphttp-fail`, `p5-lifecycle-login2`, `p5-question-ctrl-j-panel`, 5 | The second of a retry, or which of two notes came first | sees either, on either |
| `workspace`, 2 | The list of one row. Fixed: 11 of 11 | – |
| `p5-image-loss-folder`, `-gone`, 2 | The refusal. Said in words now, and kept | is told what is wrong |
| `p5-image-loss-changed`, 1 | xfx puts the prompt that failed back in the composer, fx a line with its time | can send it again |
| `settings-collapse-open`, 2; `allowlist2`, 1; `resize-document`, 1 | The list has two rows less, or closed. The rows over it stand one to nine rows further on | sees the same rows |
| `toolrows`, `v1-theme-review`, `p5-transcript-safe`, 4 | The Ctrl+O page has a row less for each command (`own-page-start`), so its edge falls elsewhere | sees the same page |
| `p5-mcp-live`, 1 | xfx connects its servers at launch (`own-mcp-at-launch`) | waits less at the first call |
| `trace`, 1 | `.md` where fx writes `.jsonl` (`own-trace-file`) | can read it |
| `rename`, 1 | fx did not come up again after its quit in this scene, xfx did | – |

`p5-esc-clear` did not run at `ff5441482`: it still asked for the old, wrong clearing of a draft. It asks for the right one
now: 4 of 4.
