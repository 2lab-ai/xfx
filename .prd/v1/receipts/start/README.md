# V1-START: the launch, and the end when the terminal is gone

Base `c35499df8`, macOS (Darwin 25.6.0, arm64), release build, a pty of the script's own.

## 1. The hang

The trigger is a terminal that is open and **reads nothing**. Closing the terminal did not hang (0.01 s, by SIGHUP).
`pending` is the terminal's queued output (`TIOCOUTQ`) when the signal went out. `leads` = xfx leads its session, as in a
terminal that starts it directly. `job` = a shell leads and xfx is its foreground job.

### Before (`c35499df8`)

| Case | pending | Result after 6-8 s | Main thread |
|---|---|---|---|
| SIGTERM, idle session, leads | 0 | still there, terminal raw | handler, `tcsetattr(TCSAFLUSH)` |
| SIGTERM, idle session, job | 0 | still there, terminal raw | handler, `tcsetattr(TCSAFLUSH)` |
| SIGTERM, frame half out, leads and job | 1024 | still there, terminal raw | handler, `write` of the restore |
| SIGHUP, frame half out, leads and job | 1024 | still there, terminal raw | handler, `write` of the restore |
| Ctrl+C three times, frame half out | 1024 | still there, terminal raw | frame `write`, no handler |
| `/quit`, frame half out | 1024 | still there, terminal raw | frame `write`, no handler |
| SIGTSTP, idle session, job | 0 | never stops | handler, `tcsetattr(TCSAFLUSH)` |
| SIGTERM to a **stopped** job, terminal healthy | 0 | stopped again, never ends | handler, `tcsetattr` from the background (SIGTTOU) |
| the terminal closes, output pending | 1024 | ends in 0.01-0.04 s | |

The kernel has a wait of its own, with no xfx in it: a process that leads its session and dies (SIGKILL) with 300 bytes
queued on a terminal that another process holds open was still there after 75 s, and went when the terminal read. With the
queue discarded first (`tcflush(TCOFLUSH)`) it went in 0.02 s.

### After

Same script, same machine, release build. The number is when the process was gone.

| Case | pending | Ends |
|---|---|---|
| SIGTERM, idle session, leads / job | 0 | 0.3 s / 0.03 s, by SIGTERM |
| SIGTERM, frame half out, leads / job | 512 | 0.6 s / 0.3 s, by SIGTERM |
| SIGHUP, frame half out, leads / job | 512 | 0.6 s / 0.3 s, by SIGHUP |
| Ctrl+C twice, frame half out, leads / job | 512 | 0.6 s / 0.3 s, exit 130 |
| Ctrl+C a third time, leads | 512 | 0.3 s, by SIGINT (130 to a shell as well) |
| SIGTERM to a stopped job | 0 | 0.01 s, by SIGTERM |
| the terminal closes, output pending | 512 | 0.01 s, by SIGHUP |
| `/quit` or Ctrl+D, frame half out | 512 | **waits for the terminal**, see below |

The terminal's mode was given back in every row whose terminal outlives the process.

What bounds it: the mode is set without waiting for the output; the restore waits 0.3 s for room and then drops what is
queued; a process that leads its session gives its last bytes 0.3 s and drops them; and a timer ends the process after
1.5 s whatever a handler is doing. Ctrl+C is heard because a frame goes out 256 bytes at a time with room asked for first.

Left as it is:

- `/quit` and Ctrl+D typed at a frozen terminal are kept, not lost, and act when it reads again. Nothing typed blind
  runs, so nothing typed blind quits either. Ctrl+C twice, SIGTERM and SIGHUP are the ways out.
- A SIGTSTP sent while a frame is half out waits with the frame. On an idle session it stops at once.
- A terminal somebody left non-blocking still ends the session after half a second of refusals, as before.

## 2. The launch

xfx in a 24x90 tmux pane of its own, under 6 and under 40 lines printed by a shell.

| | Before | After |
|---|---|---|
| 6 lines above | all 6 in scrollback, welcome on row 1 | rows 1-6 as they were, welcome on row 7 |
| 40 lines above | the whole screen in scrollback, welcome on row 1 | lines 22-40 on the screen, welcome on row 20 |
| Answer to the cursor query after 400 ms | too late, row 1 | under the shell's text |
| No answer ever | 0.2 s, row 1 | 1 s, the bottom of the screen |

An idle session writes 16 bytes, `?2004h` and `?2031h`, and the theme question at 30.5 s and 60 s after the launch, and
nothing else in that minute.

## 3. Against fx v0.0.21

Matched pairs, 40x120, `cmp.sh`. Before is main at `8b6292874`; after is this unit, on its base `c35499df8`. What else
that base brought since main is in the numbers too.

| Scenario | Before | After | What still differs |
|---|---:|---:|---|
| `quit` | 1/4 | 4/4 | |
| `resume-launch` | 0/4 | 4/4 | |
| `draft-relaunch` | 2/5 | 5/5 | |
| `settings-scrollback` | 2/5 | 5/5 | |
| `resume` | 2/13 | 7/13 | how a long title is cut (six pairs) |
| `links` | 3/6 | 5/6 | a transcript row |
| `startup`, `quit-pristine`, `titles` | 1/1, 1/1, 3/3 | the same | |
| `provider-carry`, `provider-resume` | 1/8, 1/6 | the same | tool rows (V1-ROWS); the exit's rows match |
| `not-sent`, `rename`, `notices` | 0/6, 0/5, 0/4 | the same | other words |
| `p5-lifecycle-osc` | 0/9 | the same | other words and the failure card, which move the rows under them |
| `p5-panels-sweep-a` | 4/33 | none taken | the fixture answers 500 and xfx asks again, as the retry contract says, so the scenario does not end |
| `p5-effort-fork-*` (3), `p5-image-loss-gone`, `p5-lifecycle-relhome-unsaved`, `p5-panels-sweep-b` | 11/56 | the same | rows of other units |

The ledger's cause for this unit, `v21-resume-line`, covered seven pairs and is removed: fx writes the label and the
command on two rows, in the dim grey, from the row the band began on, and so does xfx. One pair it covered still differs:
in `not-sent`, fx names a session whose only prompts never left, and xfx makes no session for them.

## Not verified

- Linux. Its pty holds no output back, so the waits above should not arise there; the tests run on both.
- A real SSH link that drops. The cases here stop reading a pty, which is what the program sees of it.
