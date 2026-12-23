# A crash leaves one private file and one line that names it

Status: done. Measured 2026-12-23 on macOS arm64 at `3db7b7378f14`: a release build with `fault-injection`,
stripped as a published one is, against a loopback model. The rules are the
[crash contract](../../../08-v1.md#crash-contract).

`XFX_TUI_FAULT=quoting-panic` forces the panic. Its message quotes the whole session: the prompt, what a tool read,
the answer, the model from the environment and the workspace's path. No other build has it.

## On the built binary

| Case | Screen | File |
|---|---|---|
| `xfx ask`, after its turn | The panic with the session in it, then `xfx: crash report saved to <home>/.xfx/diagnostics/last-crash.jsonl`. Exit 101. | `0600` in a `0700` folder, 692 bytes |
| TUI, in a tmux server of its own | The same two, below the restored screen. The next command runs in the same shell. Main screen, cursor shown, mouse off. `stty -a` is the same before and after. | `0600` in `0700`, 756 bytes |
| A link in the file's place | The panic, then `crash report not saved: … is not a regular file` | The link and its target are untouched |
| A link in the folder's place | The panic, then `… it is a symbolic link` | Nothing behind the link |
| A full disk | The panic, then `No space left on device (os error 28)` | None, and no part of one |
| A read-only disk | The panic, then `Read-only file system (os error 30)` | None |
| `/quit` while a `/trace` is stuck in its write | The shell is back 0.3 s after Enter | No report with a name |

Neither record holds the prompt, the tool's output, the answer, the model, the file's name, the run's folder, the
home folder or the user's name. `stty` is compared without `pendin`, which the tty driver flips between two commands
of a shell with no xfx in it too.

The record of the TUI's panic, as written:

```json
{"type":"crash","format_version":1,"version":"0.3.0 (release 2026-12-23-0043-3db7b7378f14)",
 "revision":"3db7b7378f14","platform":"macos aarch64","at":"2026-12-23T00:58:29Z","thread":"main",
 "message":"left out: it was put together while xfx ran and may quote the session",
 "location":"src/tui/shell.rs:16364:13","backtrace":["install+0x475cc0","install-0x944", …]}
```

The distances are what names a function of a published build, which has none. The same revision built from nothing
with `cargo rustc --locked --release --features fault-injection --bin xfx -- -C strip=none` gives the same function
for all 20 of `ask`'s and all 23 of the TUI's: `Shell::trace`, `Shell::submit`, `Shell::act`, …, `event_loop::run`,
`tui::hold`, `tui::run_blocking`, `main`. A build with `CARGO_PROFILE_RELEASE_STRIP=none` does not: it moves the code,
and functions outside xfx's own came out wrong.

## Tests

Seen failing first, and again with the rule broken on purpose:

| Broken | Red |
|---|---|
| The message is masked and kept, as fx does | `a_panic_in_ask_leaves_one_private_record_that_quotes_nothing_of_the_session` and `a_panic_on_the_ui_thread_names_its_record_last_on_a_terminal_given_back`: the prompt is in the record |
| A link is not looked for | `a_place_that_cannot_hold_the_record_is_left_as_it_was_and_hides_no_panic` |
| The exit joins the report's thread | `a_quit_does_not_wait_for_a_report_that_is_still_being_written` |

The three-second limit is held by a unit test, `a_disk_that_does_not_answer_costs_the_limit_and_no_more`, and was not
driven on a real disk that hangs.

## Not covered

- A segfault and a stack overflow are not panics and leave no record. fx records a segfault.
- Only the first panic of a process is recorded. A later one is on the screen and not in the file.
