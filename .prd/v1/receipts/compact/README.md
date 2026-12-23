# A compaction shows how far it has come

Status: done. Measured 2026-12-23 on macOS 26.7.1 arm64, release builds, 40x120, `--jobs 2`, against the pinned fx
v0.0.21 (`1e1110a90e22`). Before is the 1.0 line at `7945387fc` (`a8f5f17476b6`), whose counts equal those of the full
sweep of `8b6292874`. After is `66da27647` (`e02d1c7813c4`).

## Screens

| Scenario | Pairs | Matched before | Matched now | A compaction row differs before | now | What still differs |
|---|---:|---:|---:|---:|---:|---|
| `compact` | 10 | 2 | 2 | 6 | 0 | Tool rows (V1-ROWS). `resumed`: xfx shows the whole conversation, fx starts after the compaction. |
| `compact-cancel` | 6 | 0 | 0 | 2 | 0 | Tool rows. |
| `compact-fail` | 3 | 0 | 0 | 0 | 0 | Tool rows. |
| `compact-inturn` | 2 | 0 | 0 | 2 | 0 | Tool rows. |
| `compact-overflow` | 1 | 0 | 1 | 1 | 0 | |
| `compact-text` | 2 | 0 | 2 | 2 | 0 | |
| `compact-toolarge` | 1 | 0 | 0 | 1 | 0 | The words of the refusal, and the prompt xfx puts back in the composer. |
| `p5-lifecycle-compactfail` | 1 | 0 | 0 | 0 | 0 | Tool rows. |
| `p5-lifecycle-compactok` | 3 | 1 | 1 | 2 | 0 | Tool rows. |
| **All** | **29** | **3** | **6** | **16** | **0** | |

`compact-inturn` had stopped compacting on both products. It was sized to instructions that have grown since. Now the
provider refuses the request, so no size decides it. Its count is from a second run at `2596914f4`, same binary.

## One compaction, second by second

A first reply that leaves the turn out, so the notes are asked for again, and a model that then writes nothing for 12
seconds. Same script on both.

| After | fx | xfx |
|---|---|---|
| 0 s | `• Compacting 33% (0s)` | `• Compacting 33% (0s)` |
| 2 s | `• Compacting 34% (2s)` | `• Compacting 34% (2s)` |
| 5 s | `• Compacting 35% (5s)` | `• Compacting 35% (5s)` |
| 9 s | `• Compacting 37% (9s)` | `• Compacting 37% (9s)` |
| 12 s | `• Compacting 99% (12s)` | `• Compacting 99% (12s)` |
| end | `✓ Context compacted (26s)` | `✓ Context compacted (24s)` |

On llmux, from a loopback daemon that waits 10 seconds and then writes the notes in pieces, xfx said 33 % at 1 s, 35 % at
5 s, 37 % at 9 s, 69 % at 14 s, 99 % at 18 s and `✓ Context compacted (21s)`.

## Behaviour

- The number is the share of the notes written, counted from the reply as it streams. While a request waits, it earns a
  share of what is left that stays under half. It is 100 only while the result is saved.
- A notes request that is sent again goes on from the number and the time on the row.
- An automatic compaction counts from 0 and holds its turn's clock. The turn's summary leaves the compaction out, live
  and on a resume.
- `Check authentication` is said only where there is no provider to ask.
