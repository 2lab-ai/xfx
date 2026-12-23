# A failed request is sent again until it is answered

Status: done. Measured 2026-12-23 on macOS 26.7.1 arm64, release build of this branch, against fx v0.0.21
(`1e1110a90e22`), 40x120, `--jobs 2`. The rules are the [retry contract](../../../08-v1.md#retry-contract).

## Screens

| Scenario | At `8b6292874` | Now | Pairs | What still differs |
|---|---:|---:|---:|---|
| `retry-resend` | 0 | 9 | 9 | |
| `p5-lifecycle-retryok` | 1 | 3 | 3 | |
| `p5-lifecycle-retry` | 0 | 4 | 7 | xfx names a model that refused three times and offers `/model`, and Escape ends the wait. Both are in the contract. |
| `interrupt-retry` | 1 | 3 | 8 | Snaps within a second of a retry. fx adds up to half a second at random to a wait and xfx does not. |
| `not-sent` | 0 | 0 | 6 | The reason in the sentence. fx has a test-only one, xfx names the setting that is wrong. The question, its keys and their effect are the same. |
| `interrupt-recovered` | 0 | 0 | 10 | The tool rows (V1-ROWS). |

## Behaviour

- A cut answer is replaced by the whole one. A line says so only when the half has scrolled away and has to stay. The
  full transcript keeps both.
- Words typed into a wait join the request with the half answer the person read, as in fx.
- A stop ends a request at once, also before the first header arrives. It waited for that header before, on both
  backends. The test ran past a minute on the old code.
- A turn that never got an answer is not told to the model again, live or after a resume.
- With no terminal, `ask` and `goal` give up after five minutes with exit code 1.

## Not verified

- A provider that bills a request it accepted and then dropped bills the next one too. Nothing on either wire lets a
  client say that two requests are one.
