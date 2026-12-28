# 1.0 integration — completed work

Append-only record for [the open driver](loop.md). Each measurement belongs to the stated revision.

## R2 — closed 2026-12-22

### Closed rows

| ID | Status | Scope | Verification Evidence | Last Measured |
|---|---|---|---|---|
| V1-SWEEP | ✅ | Hosted sweep of the changed surfaces on fx v0.0.20 | Run `50841879640` succeeded at `7db91702f`. It covers the changed scenarios and the core set, not the full list. | 2026-12-22 |

### Round section

R2 pushed the integration line and recorded its status. The rows it called done for the menus, the
goal, Bash-only mode and drafts are open again in R3, because the built binary did not meet the contract.

## R3 — closed units, first slice

### Closed rows

| ID | Status | Scope | Verification Evidence | Last Measured |
|---|---|---|---|---|
| V1-TESTS | ✅ | Every weakened terminal check restored, smoke 16 and 19 on the current menu | `62fdfa650`. Smoke 1,183 checks, 0 failures. Three deliberate breaks turned the restored checks red and the weakened ones stayed green. [CI](https://github.com/2lab-ai/xfx/actions/runs/51034864863) passed on both Linux targets and Intel macOS. Apple Silicon got no runner. | 2026-12-22 |
| V1-TOKENS | ✅ | Real input counts from llmux, meter, compaction by the room left | `764dfdf84`. The meter read `4k/200k` where it was empty, a session total 8,012 where it was 0, and 0 compactions in 6 turns where it was 4. Two review points refuted from the code. | 2026-12-22 |
| V1-TAIL | ✅ | Head and tail of long output, no half secret at a cut | `e9138a85a`. The last lines, stderr and exit code reached the next request and a resumed session. Ten secret shapes at both cuts. | 2026-12-22 |
| V1-LENGTH | ✅ | Answers up to 64,000 tokens, a cut one says so, a cut call never runs | `a8e2a1f16`, `bf7cb44cf` and the remembered-limit fix. A refused limit used to end the turn and now goes on. llmux tests 113 passed. | 2026-12-22 |

### Round section

First units of the slice that #129 carries. Each was reviewed on its own branch and driven on a loopback model before it joined.

## R4 — closed units, first slice, second half

### Closed rows

| ID | Status | Scope | Verification Evidence | Last Measured |
|---|---|---|---|---|
| V1-GOAL | ✅ | [Goal contract](../08-v1.md#goal-contract) with no step limit by default | `7f355fde0`, `437bd3af2`. Six end-to-end tests failed on the old code: 8 requests instead of 13, 25 steps instead of 200, 43 requests for a model that repeats itself. Driven on a loopback model outside and inside a real terminal: done, needs input, no progress, stopped, resumed. A review found that a pasted goal was kept as its placeholder and that a fork took up a goal again; both fixed with tests. | 2026-12-22 |
| V1-BASH | ✅ | Bash-only mode, one shell for every command, grants that name it | `5552de757`, `1d699dd20`, `d82c50e11`. Helper written and used again, a forged call refused before the batch ran, no terminal means refusal, nothing of the environment reached the child. Two security reviews. Their findings on masking in `/trace` and on quoted subscripts are fixed, 155 permission tests passed. | 2026-12-22 |
| V1-FIND | ✅ | Close names beside a missing file, tool search in any script | `ce9bc4279`. Hidden, ignored, linked, outside and denied files are never named. Two deliberate breaks turned the tests red. Review: one point refuted from the code, one sentence of the ledger corrected. | 2026-12-22 |

### Round section

These three close the slice that #129 carries. The hosted result at its head is recorded with V1-MERGE.

## R5 — closed units, second slice

### Closed rows

| ID | Status | Scope | Verification Evidence | Last Measured |
|---|---|---|---|---|
| V1-DRAFT | ✅ | [Draft contract](../08-v1.md#draft-contract): unsent text over a crash, a quit and a session move | `44de8a102`, `6cfc302a9`, `c76c6052f`. Driven on the built binary: `kill -9`, hang-up, a second window, `/new`, `/resume`, a link, a wrong mode, bad JSON, a pipe. A disk that never answers held no key: median 2.4 ms, longest 20 ms. Two security reviews. One found that text was lost when the new session's folder could not be opened, which is fixed. Its later point about a text saved twice did not reproduce, and the test that shows it stays. | 2026-12-23 |
| V1-PROMPT | ✅ | [Base instructions](../08-v1.md#base-instructions) and a context block, the user's own `~/.xfx/AGENTS.md` | `0368bced8` and the order fix after review. On the wire, a branch switched in the middle of a turn changed one line and left the 3,428 bytes before it as they were, also after a resume. Compared on two live models with one run per cell, which is weak evidence: both used the macOS form of `sed`, one answered branch and date without a command, and one model announced a commit and push that only a project file asked for without the text, and not with it. About 610 tokens per request. Not taken from the review: a check of access lists, because `settings.json` is trusted on the same terms and only the owner can add one. | 2026-12-23 |
| V1-NOTICE | ✅ | Notices of v0.0.21, a changed setting at the right of the status line | [Receipt](receipts/notice/README.md): 47 of 265 pairs before, 96 after, none lost. Smoke 1,183 checks, 0 failures. Not taken from the review: a lasting notice for full access, because the status line names the mode at all times and cannot hide it. | 2026-12-23 |
| V1-REPIN | ✅ | fx v0.0.21 as the reference | [Receipt](receipts/repin-v0.0.21/README.md). Full sweep at `8b6292874`: 700 of 2,536 pairs, 27.6%, no scenario failed or timed out ([run](https://github.com/2lab-ai/xfx/actions/runs/51111453561)). This is the floor of 1.0. | 2026-12-23 |
| V1-RETRY | ✅ | [Retry contract](../08-v1.md#retry-contract) | [Receipt](receipts/retry/README.md): `retry-resend` 9 of 9 pairs where it was 0. A stop reaches a request before its first header, which it did not. Review: that finding fixed, the half answer kept with typed words is fx's own rule and is in the contract now, an empty answer went to V1-ISSUES. | 2026-12-23 |
| V1-GUARD | ✅ | File tools outside the workspace in full access, control files ask in every mode, more secret forms | `1c1baf4d3` to `24ba960f7`, 183 permission tests. Two security reviews. Not taken: a race by a program that already runs as the same user, which could read the file itself, and an MCP server's own writes, which the README says are not covered. A reported leak of keys cut short with three dots did not reproduce, and the test that shows it stays. | 2026-12-23 |
| V1-LONGCMD | ✅ | A command outlasts its call; wait, stop and quit leave no process behind | `a_command_ends_with_xfx_even_when_none_of_xfxs_code_runs`: close, stop and `kill -9` of xfx end every process of the command, also one that stopped its own group. Driven with two background `xfx ask` and a grandchild. Words sent during a wait reach the model after one second. Two security reviews: the reported deadlock at 16 commands and the stopped group did not reproduce, and tests hold both. Left: a process that moved to its own session, or a command that kills its guard. | 2026-12-23 |
| V1-MCP | ✅ | Servers that fail say so; stable names; outside edits; left-out reasons | `1ce3e751b`. A deny holds under any name a tool had. The `/mcp` menu matches fx row for row but for the marker's phase and `/trust`. `Mcp-Param-*` headers for a 2026-07-28 server. Two security reviews without a must-fix. Not taken: a `${VAR}` in a project server is shown by name when it is approved, and an "always" stays when the person changes their own server. | 2026-12-23 |

### Round section

First units of the slice after #129.

#129 reached `main` as `ad5840111`. Hosted CI passed on all four targets at `8b6292874`
([run](https://github.com/2lab-ai/xfx/actions/runs/51111453615)), the preview of that commit was published
([run](https://github.com/2lab-ai/xfx/actions/runs/51111453816)), installed from Homebrew and driven on a live model.

## R6 — closed

The third slice of 1.0: asking in `auto`, the crash record, the open issues, tables, the launch and the compaction row.

### Closed rows

| ID | Status | Scope | Verification Evidence | Last Measured |
|---|---|---|---|---|
| V1-AUTO | ✅ | `auto` asks where a person can answer instead of refusing | `3616e6535`. Live with a real model: one question, the tests ran, the goal completed, where it ended in `needs input` before. Three reviews: `--json` asks nobody, and only a line typed after the question answers it (both fixed). Not taken: paste marks stay on while xfx is stopped with Ctrl+Z, as in fx, and text that arrives together with a yes makes it a no. | 2026-12-23 |
| V1-CRASH | ✅ | A panic leaves one private record without the session's words | [Receipt](receipts/crash/README.md), seven fault tests. Review: the record is written before the panic's own words, so a blocked standard error cannot stop it (fixed). Not taken: a swap of the folder by a program of the same user, and a stale record that is replaced by rename, which is the intent. | 2026-12-23 |
| V1-ISSUES | ✅ | #6, #14, #16, #27, `doctor`, blank line, empty answer, malformed call, image paste, `edit_file` on bytes | `79198f8c2` to `322f28580`, evidence per issue in the commits. #14 refuted by a test. Of #6, two refactors without a visible effect are left out. | 2026-12-23 |
| V1-TABLES | ✅ | Tables boxed, borderless or as cards by width; list numbers in one column | [Receipt](receipts/tables/README.md): 43 of 76 pairs where it was 19, none lost, the other 33 belong to other units. The same text as fx's own renderer on 165,600 random tables. Review: a cell's later `<br>` lines are not drawn on a screen of one or two columns, as in fx, and that stays. | 2026-12-23 |
| V1-START | ✅ | The shell's text stays above the launch; xfx ends on a terminal that reads nothing | [Receipt](receipts/start/README.md): a stop signal ends it within 0.62 s where it never did, `quit` 4 of 4 pairs, `resume-launch` 4 of 4. Review, not taken: a normal `/quit` waits for a frozen terminal, because a limit there would cut a slow link's last screen; the calls named as unsafe in a signal handler are on the POSIX list of safe ones. | 2026-12-23 |
| V1-COMPACT | ✅ | A compaction shows how far it is and how long it took | [Receipt](receipts/compact/README.md): the same numbers as fx at the same seconds, rows of a compaction that differ from 16 to 0. Review: a feared change of the session log refuted, the time is worked out when a log is read. | 2026-12-23 |
| V1-QUESTION | ✅ | A question keeps its lines and its Markdown, is laid out again on a resize, and refuses an empty custom answer | [Receipt](receipts/question/README.md): 75 of 107 pairs where it was 35, and the panel is the same in every one. Review: rows that scrolled above the panel are not drawn again after a resize, which is V1-LONGTURN's; a reported bold row is fx's own, the pairs compare it. | 2026-12-23 |
| V1-MENUS | ✅ | Esc, Ctrl+C and Ctrl+D leave every menu and never xfx, and the draft with its images and pastes comes back | [Receipt](receipts/menus/README.md): 374 of 615 pairs where it was 149, none worse; the new `menu-leave` 16 of 17. Found on the way and fixed: Shift+Tab over `/effort` changed the permission mode, and a paste over a panel went into the hidden composer. | 2026-12-23 |
| V1-COLOR | ✅ | `NO_COLOR` leaves no colour and keeps bold and reverse; `TERM=dumb` is refused with a way on; a command learns the background only when it was measured | [Receipt](receipts/color/README.md): 0 colour codes where 14 kinds went out, the new `v1-no-color` 6 of 6. Review: colour codes with colons were feared to pass and cannot, they are no code a row may carry. That nothing marks the chosen row of a list without colours is as in fx and goes to V1-THEME. | 2026-12-23 |
| V1-RESUME | ✅ | A session of another folder asks first; an unanswered question is asked again; a crash is told to the model; any size opens | `a171ef7d3` to `30b979f67`, 811 session, agent and screen tests. Driven on the release build: a log of 102.9 MB opens in 1.45 s, `ask` takes 0.35 s and 128 MiB; after `kill -9` in a command the next request says it may have partly run; Esc at the folder question leaves the log untouched. Two reviews: a fork of a partly loaded session lost old images, now in V1-FORK. Not taken: a folder that the same user swaps while the question shows, and memory for a log that somebody else would have to write into the private folder. | 2026-12-23 |
| V1-ROWS | ✅ | Tool rows say what was done instead of a count, as in fx v0.0.21 | [Receipt](receipts/rows/README.md): 82 of 178 pairs where it was 16, none lost; what differs is mostly Ctrl+O's page (V1-CALLS). A call shows while the model still writes it, a failure gives its reason, a file name is a link. | 2026-12-23 |
| V1-COPY | ✅ | `/copy` lists the blocks of the three newest replies; Ctrl+V pastes the clipboard's text when it holds no image | [Receipt](receipts/copy/README.md): 139 of 255 pairs where it was 100, none lost; the names and bytes of 1.2 million random replies equal those of fx's own module. Review: the list is built again at each key, which takes 1.2 ms on three replies of 500 KB; a command is copied as the model wrote it, and the screen spells out what is invisible in it. | 2026-12-23 |

### Round section

Built on 2026-12-23 on branches from the second slice and merged one by one. A unit was
held to its named tests, and the whole suite is the hosted run of the slice.

## R7 — closed

The last units of the 1.0 line. The third slice, block R6, is on `main` as `71778d0aa` (#135).

### Closed rows

| ID | Status | Scope | Verification Evidence | Last Measured |
|---|---|---|---|---|
| V1-STREAM | ✅ | The line being written is drawn with its formatting, and text is released at once | [Receipt](receipts/stream/README.md): from a delta to its frame 12 ms at the median where it was 1,649, 168 of 218 pairs where it was 106, none lost. Not taken: a paragraph of more than 16 KiB without a line break shows its first 16 KiB until it ends; the drain at the end of a session has a test of its own in `event_loop`. | 2026-12-23 |
| V1-CALLS | ✅ | Each request to a model is one line on Ctrl+O, with its model, time, tokens and end, live and resumed | [Receipt](receipts/calls/README.md): 196 of 355 pairs where it was 166, none lost; 72 more differ only in the size of each product's own prompt. An older build read and resumed a log with the new field. Review: a provider's words lose xfx's own token before anything is written; a kill during the wait before a retry loses the line of that failed try. The cost of a key on a very long page goes to V1-LONGTURN. | 2026-12-23 |
| V1-FORK | ✅ | `/fork` starts after the last finished turn, a session open elsewhere can be forked, and a session is titled on llmux too | [Receipt](receipts/fork/README.md): 104 of 165 pairs where it was 56, none lost. A fork of a 108 MB log holds 32 MB where it held 300. Two reviews: a rule taken back while a long log is copied was still in the fork, and now is not (test red without it); a model's title loses every control. Kept: a fork whose name could not be made durable is reported and left, as fx leaves it. A prompt sent before the runtime was ready got no title, and gets one now. | 2026-12-23 |
| V1-THEME | ✅ | `/theme` with the shipped themes, a person's own files and a live preview that Escape takes back | [Receipt](receipts/theme/README.md): 191 of 357 pairs where it was 59, none lost, `theme` 9 of 9. Security review: a theme could draw a command in the colour of its background, and every word now has a contrast of 3 to 1 or is black or white; an exit resets only the colour a theme set. The whole suite on the merged tree: 6,796 passed, 0 failed. | 2026-12-23 |
| V1-SLASH | ✅ | The commands stand in fx v0.0.21's order with its words, and each has a help entry | [Receipt](receipts/slash/README.md): 406 of 734 pairs where it was 317, the four lost explained. A speed change under `XFX_MODEL` writes no other setting. Left out: `Message background`, `Rex session names`, the sound's `max` ([scope](../09-v1-scope.md)). Review: `/alias` with words goes to the model as in fx; the command never did anything in xfx. The whole suite on the merged tree: 6,806 passed, 0 failed. | 2026-12-23 |
| V1-LONGTURN | ✅ | Typing stays quick in a long turn, and a window that changes size shows the document laid out for it | [Receipt](receipts/longturn/README.md): with 500 finished rows a key is on the screen in 0.2 to 0.3 ms, 2.9 ms at the 95th percentile. Up to eleven lines of an answer were lost for good when a window was made shorter and taller; none in 105 tries now. 46 of 80 pairs where it was 20. Review: a late answer of the terminal was taken for a later question, fixed. The whole suite on the merged tree: 6,826 passed, 0 failed. | 2026-12-24 |

### Round section

Built on 2026-12-23 and later, each on a branch of its own from the slice before it, reviewed
and merged one by one.

## R8 — closed

The release itself. Block R7 is on `main` as `d205f1dd6` (#138).

### Closed rows

| ID | Status | Scope | Verification Evidence | Last Measured |
|---|---|---|---|---|
| V1-MERGE | ✅ | #138, hosted CI green at its exact head | Run 51562684785 at `f33c80f95`, all five jobs: Linux on both processors, macOS on both. Reviews below. | 2026-12-24 |

### Round section

The last reviews, and what became of each finding:

| Finding | End |
|---|---|
| A second Ctrl-C at a turn's end leaves the shell marking pastes | Real, in three forms. The marking is taken back twice, each time after the terminal has read it, and a lock is held over each look and write. 0 of 600 runs in a crowd, 2 of 192 before |
| A key without an end takes the rest of a JSON refusal with it, so a used-up allowance reads as a passing fault | Real. The string is masked by itself and the body stays JSON |
| A kill within 300 ms of a turn taking a prompt brings that prompt back | Real. The file is written at once when a prompt is sent or taken. One within the moment of that write can still bring it back, in the composer, never sent by itself (`08-v1.md`, Draft contract) |
| A prompt a failed turn gives back is lost by an exit before the next tick | Real, found by a test on a slow runner. The exit keeps it |
| The changelog's heading for the release | Refuted: the release notes are cut from it by its tag, and a rehearsal did |
| A signal to a command's group before its guard has read its first line ends the guard, and the command goes on when xfx is killed | Real, found on a slow runner. The guard ignores those signals from before its `exec` |
| A second Ctrl-C while the terminal is drained has no test of its own | Accepted. The crowd test ends in every way a turn can, and the wait takes no lock and ends after 400 ms |

Slow runners and a crowd of runs on one machine also showed tests that asked for something the machine had not
come to yet. They wait for the thing itself now, and were repeated in a crowd. A debug build looks a
crash's names up in all of its debug information, which passed the 3 s a record may take, so a debug build has
30 s. A release has 3 s as before.

## R9 — closed

What the preview of the candidate showed. Block R8 is on `main` as `402e101c6` (#139).

### Closed rows

| ID | Status | Scope | Verification Evidence | Last Measured |
|---|---|---|---|---|
| V1-REASON | ✅ | Why the turn's last call failed is written however late the screen is drawn | The comparison of #138 with the `main` before it: 111 scenarios, 754 pairs, 55 better, 1 worse. `p5-mcp-errdata` had lost the reason, and the full comparison of #139 lost it in `p5-mcp-rpcerror`. Two causes, each with a test that failed with the same screen | 2026-12-25 |

### Round section

| Cause | What it did |
|---|---|
| The row was looked for down to where the band stood before the update's own rows went in | A machine that draws the call, the answer and the turn's end in one update did not find it. On a hosted Mac 13 of 48 runs lost the reason, in 96 runs on a faster one none |
| A row that could not be written just then was owed, and nothing asked for the write | It never came |

The first was found by a build that logged what it did, run on the hosted machine itself. Until then only the second was
known, and it alone did not close the row.

Smoke scenario `10b-approval-mid-turn` sent its second prompt when the gateway had two requests, which can be before the
turn is on the screen. It waits for the turn now.

## R10 — closed

What Phase 4 had left open. Block R9 is on `main` as `5083d79db` (#140).

### Closed rows

| ID | Status | Scope | Verification Evidence | Last Measured |
|---|---|---|---|---|
| V1-CARRY | ✅ | The twenty rows still open in [Phase 4](../tui-phase4/loop.done.md), each read against the code | Six things were missing and are built. The three that a person meets were run against the source before them, and failed there: the write was refused, the Gateway was asked, and the server was alive a minute after `kill -9` | 2026-12-25 |

### Round section

| What was missing | What it did |
|---|---|
| A key past 4,096 bytes was no key at all | After one `/permissions remember`, every write of a few pages, every long MCP call and every long question was refused, in full access too, and nobody was asked. Commands had been fixed before, and the rest had not |
| `ask --resume` built its provider before it opened the session | A conversation held with one provider went to another one without a word |
| An MCP server had no guard | One that ignores the end of its input went on after a kill, a crash or a second Ctrl-C |
| A 2025 server over HTTP was not told of a call given up | Its tool went on |
| Folders above the workspace were read whoever owned them | For a workspace under `/tmp`, anybody on the machine could write into the prompt. fx reads them |
| A repository inside the work tree was not looked at | `git status` ran its filter, and `git diff` its `diff.external` when the outer configuration showed submodules whole. The ledger had left it out as something only the user can author. An unpacked archive can carry one |

The last one was reproduced on git 2.56.1 with the options `auto` gives git. With every other program a
configuration can name armed in the nested repository, nothing else ran.

The guard starts between a server and its hand-over to xfx, which made that a few milliseconds later. Three tests took a
server that had written its id for one that a stop takes, and failed on both hosted Linux machines. They wait for the
hand-over now. With a hand-over made 0.7 s late, the old ones fail with the same words and the new ones pass. A stop
before the hand-over leaves the close to the try and waits for it, which has a test of its own.

The next hosted run failed once more, on one machine of five, in a case this round did not touch: a prompt typed right
behind the first one was to wait for the next turn. It waits only while the turn has not opened. After that it is a steer,
which the running turn had already taken, so an Escape had nothing to drop. Sent late on purpose, the old case fails with
the same words. Two cases now put an image in that prompt, which makes it wait whenever it comes. With the drop switched
off, the one about Escape fails.

## R11 — closed

v1.0.0 is published. The two rows that were still open are closed.

### Closed rows

| ID | Status | Scope | Verification Evidence | Last Measured |
|---|---|---|---|---|
| V1-QA | ✅ | Every gate once more at the release commit | CI run 52254954645 on `5415928351f4`: five gates, all success. One earlier attempt of that run was cancelled before a runner was given. The sweep of the same commit, run 52254954572, passed after two such cancels. The full comparison of `a164ef29b`, the same code before the changelog date, was 1,871 of 2,625 across 466 scenarios, and none was worse. | 2026-12-28 |
| V1-SHIP | ✅ | The preview, an install, a real run, the v1.0.0 release, Homebrew and the install check | [v1.0.0](https://github.com/2lab-ai/xfx/releases/tag/v1.0.0) is `5415928351f4`, with four archives and `SHA256SUMS`. The Homebrew formula is `8417f03`. The installed release reports `xfx 1.0.0 (release 2026-12-28-0815-5415928351f4)`, `build_channel` release, `build_revision` `5415928351f4`. The preview `preview-2026-12-28-125030-52298560103-1-35e41109e121` is `35e41109e`, which changes only the preview epoch. The installed preview reports `xfx 1.0.0 (preview 2026-12-28-1250-35e41109e121)`, `build_channel` preview, `build_revision` `35e41109e121`. On 2026-12-25 a preview of the same code was driven: a goal ran to completion, auto asked before a command and cancelling ran nothing, and `ask --resume` stayed on the provider the session had recorded. | 2026-12-29 |

### Round section

The release commit and the commit that had just passed review have the same tree. The date in the
changelog is the release day, so the notes cut from it say 2026-12-28. The preview of that version is
the release plus the epoch line `v1.0.0`, and both channels were installed and identified.
