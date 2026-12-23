# /fork, /rename and titles of fx v0.0.21

Status: done. Measured 2026-12-23 on macOS 26.7.1 arm64, release builds, against the pinned fx v0.0.21
(`1e1110a90e22`), 40x120, `--jobs 2`.

| | xfx |
|---|---|
| Floor | main at `8b6292874` |
| Before | the 1.0 line at `30b979f67`, where this branch began |
| After | this branch at `4b6addea4` |
| Joined | this branch at `b285c12ec`, with the copy unit merged, for ten of the scenarios |

## Result

| | Floor | Before | After | Pairs |
|---|---:|---:|---:|---:|
| 30 scenarios | 37 | 56 | **104** | 165 |

No pair that matched before differs now. The ledger causes `v21-fork-at-the-end`, `v21-fork-words`,
`v21-rename-writes-a-title` and `v21-rename-words` name nothing any more and are gone.

| Scenario | Floor | Before | After | Pairs | What still differs |
|---|---:|---:|---:|---:|---|
| `fork-end` | 0 | 0 | 5 | 5 | |
| `rename-generate` | 0 | 0 | 3 | 3 | |
| `rename` | 0 | 0 | 4 | 5 | fx's relaunch in the harness ends at once |
| `resume` | 2 | 7 | 13 | 13 | |
| `p5-effort-fork-fork-edge` | 0 | 0 | 9 | 11 | the line being written; `/status`'s own rows |
| `p5-effort-fork-fork-empty` | 2 | 2 | 4 | 4 | |
| `p5-effort-fork-fork-continue` | 0 | 0 | 2 | 2 | |
| `p5-effort-fork-fork` | 0 | 0 | 4 | 16 | a long prompt's card: fx fills column 120, xfx stops at 119 |
| `p5-ctrlo-fork` | 1 | 1 | 7 | 9 | the full transcript's own rows |
| `resume-tools` | 1 | 1 | 6 | 18 | approval panels and the full transcript |
| `provider-resume` | 1 | 1 | 2 | 6 | fx switches to Codex where xfx switches to llmux |
| `undo-resume` | 0 | 0 | 1 | 1 | |

The same before and after: `p5-ctrlo-sessions` 7 of 7, `p5-effort-fork-oldread-src` 1 of 3, `-v1` 3 of 4, `-v2` 5 of 7,
`p5-lifecycle-relhome-resume` 0 of 1, `-unsaved` 2 of 9, `p5-session-early-prefs` 3 of 5, `rename-midturn` 2 of 3,
`resume-empty` 3 of 4, `resume-launch` 4 of 4, `resume-paging` 3 of 8, `resume-wire` 2 of 2, `titles` 3 of 3,
`titles-idle` 1 of 2, `titles-off` 2 of 2, `titles-rename` 1 of 2, `titles-settings` 1 of 4, `titles-steer` 1 of 2. What
differs there is other units' (notes of `/trace`, the settings list, the line being written) or the clock: the pages of
`resume-paging` read `1m` on one side and `now` on the other.

On the joined build `fork-end`, `p5-ctrlo-fork`, `p5-effort-fork-fork-edge`, `p5-effort-fork-fork-empty`, `rename`,
`rename-generate`, `rename-midturn`, `resume`, `titles` and `titles-steer` match as many pairs as in the table.

## The fork

`fork-end`, `menu`, the same rows on both sides:

```text
Fork 2  Select a prompt to fork before

  1  first prompt alpha

  2  second prompt beta

     Fork at this exact point
```

A fork from the last row holds the last reply and leaves the composer as it is. Under its replay:

```text
» session forked: first prompt alpha (fork)

Resume the original session with:
xfx --resume 1798004805766-c88a514616154dfb
```

**Rules.** fx v0.0.21 carries the original's saved rules as they stand when the fork is made (D116). So does xfx: the
whole store, allows and denies, their ids and the next generation. Before, a fork held the denies alone and asked again
about everything the person had allowed.

| Test | Before |
|---|---|
| `a_fork_carries_every_rule_its_source_holds_and_nothing_wider` | red |
| `a_command_a_fork_may_run_is_the_one_its_source_may_in_that_folder_and_shell` | red |
| `a_rule_taken_back_in_a_fork_or_its_source_stays_in_the_other` | red |
| `a_remembered_allow_runs_its_command_in_a_fork_without_a_question`, in a terminal | new |

With the carried denies dropped on purpose, the first of them and
`a_session_too_large_to_load_forks_whole_with_its_images_and_every_rule` went red.

**Memory.** A fork of a session of 108 MB, `/usr/bin/time -l`:

| | Peak | Time |
|---|---:|---:|
| Before | 285 to 301 MB | 1.8 to 1.9 s |
| After | 30 to 32 MB | 1.1 to 1.8 s |
| Resuming it, for scale | 24 MB | 0.4 s |

The log is read and written a frame at a time, and the fork keeps in memory what an open of it keeps. The pictures of
turns too old to load go with it: `a_fork_holds_and_sends_the_images_of_turns_too_old_to_load`.

**From `/resume`.** A session another xfx has open says so on its row, and `f` forks it. The other window keeps its
session, its lock and the turn it is running, which the fork leaves out:
`a_session_another_window_is_working_in_is_forked_with_f_and_goes_on_there` runs both windows in terminals.

## /rename with no title

`rename-generate`, the same rows on both sides:

```text
» session: naming the session from its recent messages…

» session: renamed to "Fix the renderer loop"
```

The request is fx's byte for byte (`003-title.json` of both captures).

`rename-words` is new: a title in quotes, the title the session has, an open quote and an empty pair. It matched 3 of 4
pairs at first. `/rename ""` ran the bare command in xfx, because Enter took the marked row of the `/` menu, whose
search finds no word in `""` that the command's name lacks. `/rename name` lost its title the same way, before this
unit too. Enter and Tab keep typed words now, as fx's `keepsTypedArguments` does, and the scenario matches 4 of 4.

## A prompt sent right after launch

Its title question was dropped when the runtime had not yet said whom to ask, and nothing asked again. The desk keeps
the first such prompt with its conversation now and asks once it is told:
`a_prompt_sent_before_the_runtime_said_whom_to_ask_is_asked_from_once_it_does`, red before ("the prompt was forgotten").

## Titles on llmux

fx has no llmux. Its connections to a server like it name a title model in the settings, and llmux names none, so xfx
asks the session's own model at the lowest effort its catalog row lists, with room for 1024 tokens because reasoning
counts in them. A smaller model could belong to a vendor the daemon has no account for.

| Rule | Test |
|---|---|
| One POST whatever comes back: 400, 429, 500, no text, nothing usable | `llmux_is_asked_once_whatever_it_answers` |
| Once for a conversation | `a_prompt_steered_into_the_first_turn_asks_for_no_second_title` |
| A model that gave none is asked again only by a person | `a_llmux_model_that_gave_no_title_is_asked_again_only_by_a_person` |
| Never in a turn's way | on a thread of its own, as the Gateway's |

With the last two taken out on purpose, both tests went red.

**On a live llmux**, once, as a client, in a temporary home, model `gpt-6.3-astra`, one turn and one `/rename`.
Requests: one `GET /models` and three `POST /v1/messages`, counted on a loopback stand-in driven by the same script before.

```text
┃ Answer in one sentence and use no tool: why does a terminal program draw only the rows that changed?

  A terminal program redraws only changed rows to minimize output, reducing flicker and improving performance.

  2s (↑25 ↓23)

» session: naming the session from its recent messages…

» session: renamed to "Efficient Terminal Redrawing"
```

What the session's log holds, the title xfx asked for and the one the person did:

```text
{"kind":"session_renamed","title":"Efficient screen updates reduce rendering work and flicker","source":"generated"}
{"kind":"session_renamed","title":"Efficient Terminal Redrawing"}
```

## Left

- A prompt's card fills 119 of 120 columns in xfx and all 120 in fx. That is every long prompt, not the fork's, and
  twelve pairs of `p5-effort-fork-fork` wait for it.
- `xfx ask` and the line-oriented shell ask for no title, and `/rename` with no title there says where it works.
