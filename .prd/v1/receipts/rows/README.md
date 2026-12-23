# Tool rows say what was done

Status: done. Measured 2026-12-23 on macOS 26.7.1 arm64, release builds, against the pinned fx v0.0.21
(`1e1110a90e22`), 40x120, `--jobs 2`.

| | xfx |
|---|---|
| Before | the 1.0 line at `d81995a88` (`5cb7e724d2cf`) |
| After | this branch at `957db63e0` (`50c9bd6cf3c4`) |

The local set at `8b6292874` kept its scoreboards and not its screens, so the 29 scenarios that its two causes name
were captured again at the base of this branch, and once more after it.

## Result

| | Before | After |
|---|---:|---:|
| **Pairs matched** | **16 of 178** | **80 of 178** |
| Pairs a tool row holds back | 105 | 19 |
| Pairs the word in the activity row holds back | 5 | 0 |

No pair that matched before differs now. Nothing failed or timed out.

| Scenario | Before | After | Pairs | What still differs |
|---|---:|---:|---:|---|
| `interrupt-cmd` | 0 | 5 | 5 | |
| `p5-toolgroup-live` | 0 | 4 | 4 | |
| `undo` | 0 | 4 | 4 | |
| `p5-toolstop-retint` | 0 | 3 | 3 | |
| `toolgroup-noop` | 0 | 2 | 2 | |
| `toolgroup-wire` | 0 | 2 | 2 | |
| `question` | 9 | 9 | 9 | |
| `toolrows` | 0 | 3 | 4 | The Ctrl+O page (V1-CALLS) |
| `permissions-midturn` | 0 | 3 | 4 | The approval's words |
| `interrupt-recovered` | 0 | 6 | 10 | A line still arriving (V1-STREAM), snaps within a second of a retry, the Ctrl+O page |
| `toolgroup` | 0 | 4 | 13 | The approval's words |
| `approvals` | 0 | 2 | 10 | The approval's words |
| `cmd-wrap` | 0 | 2 | 4 | The approval's words |
| `rules-read` | 0 | 4 | 7 | The approval's words, the `/permissions` panel |
| `resume-tools` | 1 | 6 | 18 | The approval's words, the Ctrl+O page |
| `fulltranscript` | 0 | 6 | 15 | The Ctrl+O page, the approval's words |
| `p5-toolgroup-ctrlo` | 0 | 3 | 6 | The Ctrl+O page |
| `read-failures` | 0 | 2 | 6 | The Ctrl+O page |
| `search-roots` | 0 | 1 | 2 | The Ctrl+O page |
| `timeout` | 0 | 1 | 2 | The Ctrl+O page |
| `p5-transcript-tools` | 0 | 1 | 8 | The Ctrl+O page, two calls of a sub-agent xfx has not |
| `settings-collapse` | 0 | 1 | 8 | `global` or `user` in the setting's notice |
| `settings-collapse-open` | 0 | 1 | 3 | The same, and a settings list two rows shorter |
| `sound` | 3 | 3 | 12 | `/sound max` |
| `interrupt-steer` | 2 | 2 | 5 | xfx says which command goes on after a steer |
| `p5-mcp-turn` | 1 | 1 | 3 | The script calls tools by names fx v0.0.21 has not |
| `p5-mcp-live` | 0 | 0 | 6 | The same, and the Ctrl+O page |
| `p5-call-row-safe` | 0 | 0 | 2 | xfx spells every control character of a pattern and a path, fx drops some |
| `p5-call-row-long` | 0 | 0 | 1 | xfx refuses a command over 8 KiB, fx runs it |

The totals are the first run's. Eight scenarios ran again at `74dc9c78f` (`rows-after2`), and `toolgroup` is listed from
there: 4, where the first run had 3, because the machine was so busy that fx did not see the Escape which stops a
command. The same load moved the snaps of `settings-collapse-open` in the second run, 0 of 3, so it is listed from the
first. The other six had the same count in both.

The [ledger](../../../../scripts/fxcap/parity-ledger.toml) has no cause left that excuses a tool row of the transcript.
What was left of the old one is three narrow causes: the Ctrl+O page, the MCP names in the script, and the spelled rows.

## One pair

`toolgroup`, `end`.

```text
fx v0.0.21, and xfx now
  ● Edited a file, ran commands, read files, and more ✗ · 1 denied
  ├ Read a.txt, b.txt
  ├ Matched **/*.rs
  ├ Searched alpha
  ├ Ran sleep, echo, ls
  ├ Edited a.txt +1/-1
  ├ Denied c.txt
  ├ Couldn't read missing.txt
  └ Exited 3 echo · err
xfx before
  ● 9 tool calls · 4 read · 2 commands · 1 list · 1 write · 1 edit · 2 failed · 1 denied
  ├ Read a.txt
  ├ Read b.txt
  ├ Matched **/*.rs
  ├ Searched alpha
  ├ Ran sleep 3; echo hello from shell; ls
  ├ Edited a.txt +1 / -1
  ├ Denied file
  ├ Failed missing.txt: Path not found: missing.txt
  └ Exited 3 echo boom; echo err >&2; exit 3
```

## Behaviour

- A call has its row while the model still writes it. An answer that breaks off takes the row with it.
- A command that goes on after its call keeps its row, and the calls that look at it or stop it join that row.
- The reason of a turn's last failure is added to its row where it stands, once the turn has ended on it.
- A resumed session shows the same rows. Only the links to files are missing, because the log does not say where a file
  was.

## The tests of fx v0.0.21

`src/ui/transcript/tool_group_projection.zig` has 304 tests. [corpus.tsv](corpus.tsv) names each one and what holds the
same behaviour here.

| Tests | What they are about | Here |
|---:|---|---|
| 141 | What a row or a header says | The test named beside it, which often has several cases |
| 38 | The short form of a command | `src/tools/short_command.rs` |
| 92 | Sub-agents and their messages, web search and fetch, saved output, monitors, remote runners, `toolbox`, the safety review's notices | Not built: xfx has none of them |
| 33 | How fx stores its rows, reads them back and rebuilds them | Not built: xfx keeps the calls of a group, not lines to read back |

The table was made by name, and the text of a test was read where a name left a doubt. That reading found two rows to
fix (a space after a command, a skill that did not load) and two cases with no test (a command that never ran, a call
after a notice). So a case inside a test that has more than its name says can still be missing.

## Decisions

- `list_files`, which fx has not, counts as a search and reads `Listed .`. `create_folder` reads `Created <path>`.
- Of two commands that run at once, one that has ended does not join the row of one that goes on: the row says how its
  latest call stands, and would say it of the other.
- On Ctrl+O only the header and the tree are gone. The rail and the time under a call are V1-CALLS'.
- A failure that a tool wrote for the model as JSON gives its row no reason, as in fx.

## Not verified

- The branch as it stands was not captured. After the second run three rows changed (a space after a command, a skill
  that did not load, the link of a file whose name holds a control character), and the 1.0 line was merged twice. Tests
  hold the rows. The machine was at a load of 800, where a capture shows the load.
- `scripts/smoke-tui.sh` waits for the new words in scenarios 9, 10, 20, 25, 26 and 26b. It did not run here, and runs
  on the pull request.
- The rows on a terminal other than the capture's 40x120. Widths from 1 up are tested, not captured.
- An MCP call in v0.0.21's own words on fx's side, until the script calls it as v0.0.21 does.
