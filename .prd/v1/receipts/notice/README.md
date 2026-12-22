# Notices of fx v0.0.21

Status: done. Measured 2026-12-23 on macOS 26.7.1 arm64 with the harness of this branch, `--jobs 2`, 40x120, against
the pinned fx v0.0.21 (`1e1110a90e22`).

| | xfx |
|---|---|
| Before | the release build the [repin](../repin-v0.0.21/README.md) measured (`076cc6d922f4`) |
| After | the release build at `901a70509` (`500a06c0df00`) |

## Result

22 scenarios: the 13 that the repin's local set has under the notice causes, and 9 that change a setting or attach a
picture. Both sides ran the same `.cap` files.

| | Before | After |
|---|---:|---:|
| Pairs matched, the 13 | 38 of 188 | 68 of 188 |
| Pairs matched, the 9 | 9 of 77 | 28 of 77 |
| **Pairs matched, all** | **47 of 265** | **96 of 265** |
| xfx screens with an old mark (`*`, or `⚠` before a topic) | 165 | 0 |

49 pairs match that did not. No pair that matched before differs now. Nothing failed or timed out.

| Improved | Before | After | Pairs |
|---|---:|---:|---:|
| `p5-slash-mixed-skills` | 7 | 22 | 26 |
| `p5-effort-fork-effort-menu` | 7 | 15 | 18 |
| `allowlist-remember` | 2 | 6 | 7 |
| `image-composer` | 2 | 6 | 8 |
| `p5-effort-fork-effort-nolevels` | 0 | 4 | 5 |
| `permissions` | 1 | 5 | 9 |
| `fast-opus` | 1 | 3 | 4 |
| `quit` | 1 | 3 | 4 |
| `sound` | 1 | 3 | 12 |
| `image` | 0 | 2 | 17 |
| `skills` | 5 | 6 | 18 |
| `fast-unsup` | 0 | 1 | 7 |

The same count before and after, each held by another cause of the [ledger](../../../../scripts/fxcap/parity-ledger.toml):
`image-paste` 0 of 7, `p5-ctrlo-wider-inline-fam` 0 of 7, `p5-input-model-swap` 3 of 4, `p5-mcp-verbs` 0 of 28,
`p5-panels-slash` 0 of 24, `p5-panels-sweep-a` 4 of 33, `p5-rule-confirm-keys` 7 of 13, `settings-toggle` 1 of 3,
`statusline` 4 of 8, `statusline-turn` 1 of 3.

Two of those counts were low because the machine was busy with other work: a note had run out before its snap was
taken. Six scenarios ran again on the merged head (`c0d09c6f3`): `permissions` 6 of 9,
`p5-effort-fork-effort-nolevels` 5 of 5, `p5-effort-fork-effort-loading` 2 of 2, `fast-opus` 3 of 4,
`image-composer` 6 of 8, `sound` 3 of 12.

## One pair

`fast-opus`, `fast-on`: `/fast` on a model that has it.

```text
fx v0.0.21
  ┃
  auto · opus 5 · ⚡︎                                                                                              fast: on
xfx before
  * fast: on
  ┃
  auto · opus 5 · ⚡︎
xfx after
  ┃
  auto · opus 5 · ⚡︎                                                                                              fast: on
```

## The new timer

`scripts/fxcap/capfile.py` knows the 5 seconds of a changed setting and the 8 of full access. It named seven
scenarios with a snap inside a window: `model-speed`, `p5-mode-case-key`, `p5-panels-permissions`,
`p5-panels-permissions-saved`, `p5-panels-sweep-a`, `sound` and `statusline-turn`. Each waits longer now. It cannot
know what `/effort` answers, so `p5-effort-fork-effort-nolevels` waits for the answer before it to go.

## Left as it is

- fx also says some answers without a topic in the status line: `no pending images`, `reading clipboard`, the refused
  edit, the input behind a paste. xfx still writes a notice for each (ledger: `v21-plain-note`, no owner).
- fx shrinks a picture of up to 64 MiB. xfx shrinks none, so its sentence names its own 20 MiB (`v21-image-limit`).
- Beside a long note fx cuts the model line where the room ends. xfx leaves out a whole segment (`v21-hint-cut`).
