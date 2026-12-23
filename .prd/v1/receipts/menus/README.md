# Menus of fx v0.0.21

Status: done. Measured 2026-12-23 on macOS 26.7.1 arm64 with the harness of this branch, `--jobs 2`, 40x120, against
the pinned fx v0.0.21 (`1e1110a90e22`).

| | xfx |
|---|---|
| Floor | the debug build of `8b6292874`, the full sweep before the 1.0 units |
| Base | the release build of `d81995a88`, where this branch began (`e0ba5e2134ad`) |
| After | the release build of `3e1f0fa38` (`f17df9162fc5`) |
| After, one more | the debug build of `40ca4345d` (`aea6f005aea2`), for `p5-mcp-verbs` |
| After, joined with the 1.0 line | the debug build of `8b924e3f6` (`d84c844776af`), for the sixteen under **Measured again** |

`/usage` reads a pinned clock from a file in a debug build alone. On a release build a scenario with that clock asks for
today's report and proves nothing, so those ran on the debug build of `29b3845bd` (`ef4b83715bd1`).

## Keys that leave a menu

One place decides them for every menu: `Shell::leave_menu` in `src/tui/shell.rs`. One place opens a menu that searches
and one closes it: `open_search` and `close_menus`.

| Menu | Esc | Ctrl+C | Ctrl+D |
|---|---|---|---|
| `/help`, `/settings`, `/model`, `/resume`, `/skills` | closes | closes | closes on an empty search, else deletes forward |
| `/effort` | closes | closes | closes |
| `/usage` | details to the list, then closes | clears a typed search, then closes | as Esc on an empty search, else deletes forward |
| `/mcp` | a server to the list, then closes | closes | closes on an empty search, else deletes forward |
| `/fork` | closes | closes | closes |
| `/status`, `/permissions`, `/statusline`, `/workspace` | closes | nothing | nothing |

Closing drops what was typed as the search and gives back what the composer held before, with its pictures and pasted
blocks. A key that closes a menu is not the first of the two that leave xfx.

`/fork` is xfx's own choice. fx passes Ctrl+C and Ctrl+D over it to the session, which can end it. The scope of 1.0
says that neither quits xfx from a menu.

### On the real program

`menu-leave` is new. It attaches a picture, opens each menu and leaves it by one of the keys.

| | fx v0.0.21 | xfx before | xfx after |
|---|---|---|---|
| Esc over `/help` | `┃ [Image 1]` | `┃`: the picture is gone | `┃ [Image 1]` |
| Ctrl+C over `/help` | `┃ [Image 1]` | the menu stays, over `press ctrl+c again to exit` | `┃ [Image 1]` |
| Ctrl+D over `/help` | `┃ [Image 1]` | nothing: the picture's name is the search, `No commands found.` | `┃ [Image 1]` |
| Screens matched | | 0 of 17, stopped after three | 16 of 17 |

The one left is the command list itself, which has 42 commands in fx and 35 here.

Without a picture the search is empty, and Ctrl+D over `/help` ended the old xfx: `Pane is dead (status 0)`. It closes
the menu now, as in fx.

## Result

| | Scenarios | Floor | Base | After | Pairs |
|---|---:|---:|---:|---:|---:|
| All | 75 | 149 | | **374** | 615 |
| Those the base was measured on | 47 | 112 | 157 | **248** | 360 |

40 scenarios match on every pair. `menu-leave` is new and in neither row.

No scenario matches fewer pairs than the floor or the base, and none failed or timed out.

**Measured again** after the launch, question, compaction and table units were in: `fast-unconfirmed`,
`interrupt-help`, `menu-leave`, `model`, `model-effort`, `model-speed`, `p5-ctrlo-mcp-args`,
`p5-effort-fork-effort-backtab`, `p5-effort-fork-effort-ctrlc`, `p5-page-keys-mcp`, `p5-panels-help`,
`p5-panels-keys`, `p5-panels-sweep-a`, `quit`, `settings`, `usage`.

The base column is empty where only the floor was measured. V1-NOTICE landed between the two, so what the base has over
the floor is its work.

| Improved | Floor | Base | After | Pairs |
|---|---:|---:|---:|---:|
| `p5-usage-cached` | 1 |  | 20 | 21 |
| `p5-effort-fork-effort-column` | 1 | 16 | 17 | 17 |
| `p5-page-keys-mcp` | 0 |  | 12 | 12 |
| `p5-usage-budget` | 1 |  | 13 | 14 |
| `model-speed` | 1 | 1 | 12 | 12 |
| `model` | 3 | 4 | 12 | 12 |
| `p5-effort-fork-effort-menu` | 7 | 15 | 16 | 18 |
| `usage` | 4 | 6 | 13 | 13 |
| `usage-billed` | 1 |  | 8 | 8 |
| `p5-ctrlo-model` | 1 | 1 | 7 | 7 |
| `h1-usage` | 0 |  | 5 | 5 |
| `model-effort` | 2 | 5 | 7 | 7 |
| `p5-effort-fork-effort-nolevels` | 0 | 5 | 5 | 5 |
| `p5-page-keys-column` | 12 | 12 | 17 | 17 |
| `resume` | 2 |  | 7 | 13 |
| `usage-session` | 0 |  | 5 | 5 |
| `fast-astra` | 1 | 5 | 5 | 5 |
| `model-router` | 0 | 2 | 4 | 4 |
| `p5-ctrlo-mcp-args` | 1 |  | 5 | 5 |
| `p5-input-model` | 3 | 3 | 7 | 7 |
| `p5-input-model-rank` | 12 | 12 | 16 | 27 |
| `p5-usage-many` | 1 |  | 5 | 5 |
| `usage-deferred` | 0 |  | 4 | 4 |
| `fast-opus` | 1 | 3 | 4 | 4 |
| `model-column` | 5 | 5 | 8 | 8 |
| `p5-ctrlo-burst-model` | 0 | 0 | 3 | 3 |
| `p5-usage-noledger` | 1 |  | 4 | 4 |
| `quit` | 1 |  | 4 | 4 |
| `composer-keys` | 6 | 6 | 8 | 11 |
| `fast-unsup` | 0 | 1 | 2 | 7 |
| `h1-models2` | 0 | 0 | 2 | 2 |
| `interrupt-help` | 0 | 0 | 2 | 3 |
| `model-floor` | 1 | 1 | 3 | 3 |
| `model-marks` | 1 | 1 | 3 | 3 |
| `p5-catalog-bounds-stall` | 0 | 0 | 2 | 2 |
| `p5-effort-fork-effort-ctrlc` | 0 | 0 | 2 | 2 |
| `p5-effort-fork-effort-down` | 0 | 2 | 2 | 2 |
| `p5-effort-fork-effort-loading` | 0 | 2 | 2 | 2 |
| `p5-input-model-fail` | 0 | 0 | 2 | 2 |
| `p5-input-row-limit-menus` | 2 | 2 | 4 | 4 |
| `p5-paragraph-move-menus` | 14 | 14 | 16 | 21 |
| `p5-session-early-prefs` | 1 | 3 | 3 | 5 |
| `p5-usage-oidc` | 1 |  | 3 | 3 |
| `settings` | 2 |  | 4 | 7 |
| `fast-unconfirmed` | 0 | 0 | 1 | 1 |
| `model-column-hold` | 3 | 3 | 4 | 4 |
| `model-empty` | 1 | 1 | 2 | 2 |
| `model-parked` | 1 | 1 | 2 | 5 |
| `model-reask` | 1 | 1 | 2 | 4 |
| `p5-effort-fork-effort-backtab` | 1 | 1 | 2 | 2 |
| `p5-panels-help` | 6 | 6 | 7 | 17 |
| `p5-panels-keys` | 0 |  | 1 | 10 |
| `settings-model` | 0 | 0 | 1 | 3 |
| `skills` | 5 |  | 6 | 18 |

## What still differs

The same count before and after: `fast-override` 1 of 3, `help` 4 of 19, `model-column-reask` 1 of 4,
`p5-ctrlo-burst-help` 0 of 3, `p5-ctrlo-burst-settings` 0 of 3, `p5-ctrlo-help` 2 of 9, `p5-input-model-swap` 3 of 4,
`p5-mcp-verbs` 0 of 28, `p5-page-keys-settings` 0 of 19, `p5-panels-sweep-a` 4 of 33, `p5-usage-nokey` 0 of 4,
`p5-usage-turns` 0 of 20, `settings-cats` 0 of 4, `settings-effort` 0 of 8, `settings-history` 5 of 9,
`settings-model-list` 0 of 5, `settings-speed` 0 of 4, `statusline` 4 of 8. `p5-ctrlo-effort`, `p5-ctrlo-sessions`,
`p5-effort-fork-effort-short` matched already on every pair.

| Why | Where |
|---|---|
| The command list has 42 commands in fx and 35 here, and other words for three (V1-SLASH) | `help`, `interrupt-help`, `composer-keys`, `p5-ctrlo-help`, `p5-ctrlo-burst-help`, `menu-leave` |
| `/settings` has two rows more in fx, and `max` for the sound | `settings*`, `p5-page-keys-settings`, `p5-ctrlo-burst-settings` |
| A saved setting is in `global settings` in fx and in `user settings` here (V1-SLASH) | `p5-usage-turns`, `p5-input-model-rank`, `p5-input-model-swap` |
| fx draws the line being written, xfx waits for its end (V1-STREAM) | `model-reask`, `model-column-reask`, `p5-effort-fork-effort-menu` |
| The labels of a panel are another grey (V1-THEME) | `p5-panels-keys` |
| `tab questions` in the keys of a single question (V1-QUESTION) | `model-parked` |
| Units still open: the words of `/copy`, `/shell reload`, `/statusline` and the panels' greys. xfx sends `/shell reload` as a prompt | `p5-panels-sweep-a`, `p5-panels-help` |
| fx starts MCP servers later and points to `/trust`, both decided otherwise for 1.0 | `p5-mcp-verbs` |
| Sign-in and Token Pass are left out of 1.0 | `p5-usage-nokey`, one screen each of `p5-usage-cached` and `p5-usage-budget` |
| fx cuts a long session title at its end, xfx in its middle. V1-RESUME is changing that file | `resume` |
| `/fast on` is an unknown command here | `fast-unsup` |
| `/fast` under `XFX_MODEL` says where it was saved, and fx says nothing | `fast-override` |
| The footer has no speed mark after a resume | `p5-session-early-prefs` |

## The Ultrafast answer

`fast-unconfirmed`, `turn`. The base wrote the sentence above the unfinished answer.

```text
  MARKER-ULTRA-UNCONFIRMED
  Ultrafast was requested, but Gateway did not confirm it was served; this response may have used a standard or
  lower tier.
```

## The footer while a model is chosen

`model-speed`, `effort`: `/model gpt` and Enter, before a speed is chosen.

```text
fx v0.0.21   auto · gpt-6-astra
xfx before   auto · gpt-6-astra · ⚡︎
xfx after    auto · gpt-6-astra
```

## Found on the way

- Shift+Tab over `/effort` changed the permission mode behind the menu, to full access as well. It does nothing now.
- A paste over `/status`, `/permissions`, `/statusline` or `/workspace` went into the composer that the panel hides. It
  is dropped, and the status line says so.
- The exit left an empty row above `Resume this session with:`.
