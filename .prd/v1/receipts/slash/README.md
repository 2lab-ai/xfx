# The commands of fx v0.0.21

Status: done, but for two rows of `/settings` that this unit did not build. It proposes to leave them out, and that
waits for a decision. Measured 2026-12-23 on macOS 26.7.1 arm64 with the harness of this branch, `--jobs 2`, 40x120,
against the pinned fx v0.0.21 (`1e1110a90e22`).

| | xfx |
|---|---|
| Floor | the debug build of `b2883e25`, the full sweep before the 1.0 units |
| Base | the release build of `c304a7fbd`, where this branch began (`f7a1205c724c`) |
| After | the release build of `add67ba82`, with themes and forks merged (`0308dcbc9e89`). What came after it changes tests, comments, documents and the harness |
| After, for `/usage` | the debug build of `574202857`: only that one can pin the clock |

## One list, in fx's order and words

fx lists 42 commands. xfx lists 35: the 34 that both have, and `/goal`. The eight that xfx left out are `/launch`,
`/close`, `/agents`, `/login`, `/logout`, `/feedback`, `/shell` and `/trust`. The reason of each is in
[the scope](../../../09-v1-scope.md) and in `docs/parity.md`.

`the_commands_fx_has_too_stand_in_its_order_with_its_words_and_categories` in `src/interactive.rs` holds the 34 to fx's
table: name, words, category and place.

| Command | Before | After |
|---|---|---|
| `/copy` | copy the last assistant response | copy the latest reply or a named target from recent replies |
| `/stats` | show token and turn statistics | show terminal rendering counters |
| `/setup` | the other name of `/provider` | `✗ command: /setup was removed; use /provider` |
| `/alias` | listed, and said only that it cannot do anything | an unknown command |
| `/allowlist` | `local` and `user` | `workspace` and `global`; the old words are still read |
| `/statusline`, `/settings`, `/effort` | `saved to user settings (scope=user)` | `saved to global settings (scope=global)` |
| `/fast` | a switch and nothing else | `/fast [on|off]`, and the switch |
| `/image` in the list | Enter said how it is used | Enter writes it and waits for the path |
| `/credits` | silent until the answer came | `» credits: Checking credits…` |
| `/images` with none | a line in the transcript | five seconds at the right of the footer |
| `/help` | searched the name, the words and the category | also the arguments: `llmux` finds `/provider` |

## Where xfx keeps its own

| What | Why a person is better served |
|---|---|
| `/goal` | It is xfx's own |
| `/setup llmux` says to use `/provider` | fx sends it to the model as a prompt, and the model answers it (below) |
| `/allowlist view local` works | fx answers with its usage line. A person who learned the old words still lands on the right table |
| `/trace` does not say `as JSONL` | The report is text for a person to read |
| `/skills [name|path]`, `Check the source folder` | fx says `url`. xfx installs a skill from a folder and from no address |
| `/sound` offers no `max`, `/allowlist add tool ` no `install_skill` and no `subagent` | xfx refuses all three |
| `Message background` and `Rex session names` are not in `/settings` | The first is off until someone turns it on, the second is for a terminal of Vercel's |

The real fx on the second row, asked with a scenario that is not kept:

```text
┃ /setup llmux

  ANSWER-ONE.

  0s (↑4 ↓40)
```

## The speed

- `/fast` under `XFX_MODEL` wrote that model into the profile. It is this run's choice now, and nothing is saved or said
  about it.
- The footer's `⚡︎` follows the model's row in the catalog once it has answered. After a resume it was missing.

```text
p5-session-early-prefs, resumed
fx v0.0.21   auto · opus 5 · high · ⚡︎
xfx before   auto · opus 5 · high
xfx after    auto · opus 5 · high · ⚡︎
```

## Result

| | Floor | Base | After | Pairs |
|---|---:|---:|---:|---:|
| 93 scenarios | 248 | 317 | **406** | 734 |
| `p5-usage-turns`, debug build | | | 18 | 20 |

`p5-usage-turns` was not measured on this base. V1-MENUS had it at 0 of 20.

32 scenarios match on every pair, 18 before. None failed or timed out. The eight settings scenarios were measured again on
the base after their keys were corrected (below).

Checked pair by pair, 93 were gained and four that matched no longer did:

| Pair | Why |
|---|---|
| `p5-slash-arg-skills` `sound` | On purpose: no `max` in the list |
| `p5-slash-arg-skills` `allowlist-add-tool` | On purpose: six tools where fx has eight |
| `copy` `turn1`, `p5-panels-keys` `after-ctrl-c-esc` | Time: a footer note that lasts five seconds was on one side only, on a loaded machine. A second run on both binaries has them as before, 5 of 5 and 2 of 10 |

The list as each program drew it (`p5-panels-slash`, walked to its end): fx has 42 rows. Less the eight they are in xfx's
order with xfx's words and categories, but for `/trace`. The walk leaves xfx's last two, `/version` and `/quit`, out of
view; `help` `all-up-wrap` shows both with fx's words.

| Improved | Floor | Base | After | Pairs |
|---|---:|---:|---:|---:|
| `p5-input-model-rank` | 12 | 16 | 27 | 27 |
| `p5-panels-permissions` | 6 | 6 | 16 | 20 |
| `alias` | 0 | 0 | 7 | 11 |
| `p5-slash-arg-skills` | 10 | 12 | 17 | 20 |
| `provider` | 2 | 2 | 7 | 15 |
| `settings-collapse` | 0 | 1 | 6 | 8 |
| `statusline` | 4 | 4 | 8 | 8 |
| `allowlist-turn` | 0 | 0 | 3 | 3 |
| `credits-404` | 0 | 0 | 3 | 3 |
| `fast-unsup` | 1 | 2 | 5 | 7 |
| `image` | 2 | 2 | 5 | 17 |
| `allowlist2` | 0 | 0 | 2 | 4 |
| `credits-busy` | 0 | 0 | 2 | 2 |
| `credits-ok` | 1 | 1 | 3 | 3 |
| `fast-override` | 1 | 1 | 3 | 3 |
| `p5-effort-fork-slash-rank` | 1 | 1 | 3 | 5 |
| `p5-panels-help` | 6 | 7 | 9 | 17 |
| `p5-panels-slash` | 0 | 0 | 2 | 24 |
| `p5-session-early-prefs` | 3 | 3 | 5 | 5 |
| `settings-toggle` | 1 | 1 | 3 | 3 |
| `statusline-turn` | 1 | 1 | 3 | 3 |
| `titles-settings` | 1 | 1 | 3 | 4 |
| `allowlist` | 2 | 2 | 3 | 10 |
| `allowlist-remember` | 6 | 6 | 7 | 7 |
| `credits-empty` | 0 | 0 | 1 | 1 |
| `credits-partial` | 0 | 0 | 1 | 1 |
| `fast-unavailable` | 0 | 0 | 1 | 2 |
| `p5-input-model-swap` | 3 | 3 | 4 | 4 |
| `rules-hidden` | 1 | 1 | 2 | 2 |
| `settings-history` | 5 | 5 | 6 | 9 |
| `settings2` | 0 | 1 | 2 | 12 |

## What still differs

| Why | Where |
|---|---|
| The eight commands left out, and `/goal`: another count, another window, wider columns | `help`, `slash`, `popup-full`, `p5-panels-slash`, `p5-ctrlo-*`, `composer-keys`, `menu-leave` |
| Two settings and `max`, proposed for leaving out | `settings*`, `sound`, `p5-page-keys-settings` |
| Sign-in is left out | `provider*` |
| fx links an address inside a notice, with the quote after it in the link | `allowlist*` |
| `/trace` answers in the footer in fx, in the transcript here | `trace`, `p5-panels-sweep-*` |

Found on the way, and not changed here:

- With the models open inside `/settings`, typing searches the models in fx and the settings in xfx. The scenario never
  reached that row in fx before.
- fx opens a list again when a word is edited after Escape. xfx keeps it closed (`p5-slash-leading-ws`,
  `p5-slash-arg-skills` `esc-back`, `skills-ghost`).
- The harness reads two `» version:` rows as the same words with another style, because the styled part is as long as the
  version. Twelve pairs fail on that row alone.

## The scenarios of `/settings`

fx has a row above `Model` and one under `Prompt history` that xfx has not, so a counted Down landed on two different
settings. fx takes one key more now. A cause that excused two of these scenarios whole is gone from the ledger.

## The rule, broken on purpose

`/stats` and `/usage` changed places in both lists, and `/setup` was let through. Five tests went red:
`the_commands_fx_has_too_stand_in_its_order_with_its_words_and_categories`,
`stats_and_status_are_upstreams_rows_and_take_nothing`, `setup_is_retired_for_provider_and_alias_is_gone`,
`a_retired_name_is_refused_whatever_follows_it` and
`a_retired_name_says_what_to_use_and_none_of_its_forms_reaches_the_model`.
