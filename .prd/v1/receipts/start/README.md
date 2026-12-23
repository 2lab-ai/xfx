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
