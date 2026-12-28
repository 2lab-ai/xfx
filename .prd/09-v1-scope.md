# 1.0 scope: what is built and what is left out

Status: shipped — v1.0.0

Decided 2026-12-22 from three code audits at `b8104173f` and the full sweep of 2026-12-20. It answers the owner's instruction to finish the PRD and to question every item
([ssot](v1/ssot.md)). It covers all 43 open [Phase 6](tui-phase6/ssot.md) units, the Phase 4 carries,
the fx v0.0.21 release and the open issues.

## Rule

An item is **built** when a person using the TUI on a local provider meets it: it loses work, it stops
work, or it is part of the screen fx shows. It is **left out** when one of these holds, and the reason is
written down. "It is hard" is not a reason.

1. Something already in use gives the same result.
2. It opens a way in (a daemon, a socket, code run from a repository) that nobody has asked to use.
3. Nothing changes on the screen or in the result until someone configures it.
4. fx v0.0.21 replaced it.

fx grew by 284,000 lines between v0.0.20 and v0.0.21. That meets the program's
[tripwire](07-fx-parity-program.md#pins), whose first levers are delete and merge. Surfaces that
v0.0.21 changed again are built once, in the v0.0.21 form. V1-REPIN therefore moves the comparison to
v0.0.21 before the first screen unit, with the [re-baseline record](tui-phase6/ssot.md) the program asks
for. The v0.0.20 sweep of 2026-12-20 is kept as history and is no longer the gate.

## Built: the agent keeps working

None of the rows marked *new* was in the PRD. Real use and the audits found them.

| Unit | From | Result |
|---|---|---|
| V1-TESTS | R2 | The weakened terminal checks are back and hosted CI is green. |
| V1-GOAL, V1-STEPS | 08 | A goal goes on until it is done. No hidden step limit. |
| V1-PROMPT | *new*, v21 | The model gets base instructions and its context: folder, date, platform, branch, mode. |
| V1-RETRY | T3-9, K-recover, SH-T3B, v21 | A temporary error never ends the turn. A prompt that could not be sent can be sent again or edited, or go to another model. |
| V1-LONGCMD | *new*, v21 | A command is not killed after two minutes. The model can wait for it or stop it. Closing xfx ends it. |
| V1-LENGTH | *new* | A long answer is not cut at 8,192 tokens, and a cut answer says so. |
| V1-TOKENS | *new* | Input tokens are real, so the context meter and compaction are. |
| V1-TAIL | v21 | The end of long output, where errors are, reaches the model. |
| V1-DRAFT | 08, v21 | Unsent text survives a quit, a crash and a restart. |
| V1-RESUME | A4-11, SH-RT1, v21 | Resuming from another folder asks first. An unanswered question is asked again. The model learns which calls may have run. A very large session opens. |
| V1-FORK | v21 | `/fork` can start after the current turn. `/rename` with no title writes one. Sessions on llmux get titles. |
| V1-FIND | v21 | A wrong file name gets suggestions. MCP tool search reads descriptions in any script. |
| V1-MCP | A4-4, SH-RT1, v21 | Connecting, failing and left-out servers say so. Outside edits of the file are picked up. |
| V1-GUARD | v21 | In full access the file tools reach the paths the terminal already reaches, as in fx. Changing permission or MCP settings with one of them asks, even there. More secret forms are masked. |
| V1-AUTO | V1-GUARD | `auto`, the default, asks about what it does not admit by itself where a person can answer, and refuses only with nobody there. It refused in both cases, so a goal in the default mode could not run its tests. It admits nothing new by itself. |
| V1-CARRY | Phase 4 | The rows Phase 4 left open were checked one by one against the code. What was missing is built: a call too long for a kept rule is judged as if there were none, `ask --resume` keeps the session's provider, a stranger's `AGENTS.md` and skills above the folder are not read, an MCP server does not outlive xfx and is told of a call given up, and `auto`'s git runs nothing a nested repository configures. |
| V1-ISSUES | issues | #6, #14, #16 and #27 closed by code. #12, #13 and #15 already hold. #25 and #26 closed with the measured bound. |

## Built: the screen follows fx v0.0.21

| Unit | From | Result |
|---|---|---|
| V1-REPIN | 07 | Binary, inventory, scenarios, ledger and both sweep workflows compare with v0.0.21. A fresh full sweep is the new floor. |
| V1-NOTICE | V1-REPIN | Notices look as in v0.0.21: `»` and `!` in front, a plain topic. In 98 of the 233 pairs that differ. A picture over the limit is named in the new sentence. |
| V1-MENUS | SH-M1, SH-M2, M2-3, M2-4 | Leaving a menu gives the draft and images back. Ctrl+C and Ctrl+D close it and never quit xfx. Hints name keys that work. |
| V1-ROWS | T3-2 | Tool rows say what was done, not how many calls were made. |
| V1-STREAM | T3-6 | Text appears word by word with its formatting. |
| V1-START | T3-10 | Launch keeps the shell's earlier output on the screen. |
| V1-COMPACT | T3-3 | A compaction shows its percentage and its time. |
| V1-QUESTION | T3-5 | Questions keep line breaks and Markdown. An empty custom answer is refused. |
| V1-TABLES | T3-4 | Narrow tables stay readable and list numbers line up. |
| V1-COLOR | TC-2 | `NO_COLOR`, `--no-color` and a dumb terminal are respected. |
| V1-THEME | TC-1, TC-3, SH-TC1, SH-TC2 | `/theme` with live preview, the shipped themes and a user theme file. |
| V1-COPY | TC-6, SH-TC2 | `/copy` can take one code block, command or table. Ctrl+V pastes text when there is no image. |
| V1-SLASH | C5-5, SH-TC2, C7 | The command list, its words and its arguments match. |
| V1-CALLS | T3-7 | Ctrl+O shows one line per model call. |
| V1-CRASH | T3-8 | A crash leaves a private, masked record. |
| V1-LONGTURN | SH-T3A, K-resize | Typing stays fast in a long turn and resizing leaves no stale rows. Measured first, then built only as far as the numbers ask. |

## Left out

| Item | Reason |
|---|---|
| A4-9 subagents, A4-8 agent profiles, SH-RT2 | (1) Partly replaced. With V1-LONGCMD the model runs `xfx ask` in the background and waits for its report. Live status and approvals of a child are not replaced. Project instructions, skills and sessions cover profiles. Delegated approvals would be a second permission path. |
| A4-10 instances, A4-3 live sessions (`/launch`, `/close`, `/agents`) | (1) A terminal multiplexer already starts, lists and closes windows. |
| A4-5 shared MCP daemon | (2) A daemon and a socket that outlive xfx, to save one process per window. |
| A4-6 `xfx mcp call` | (2) A socket and tokens in every child process. The model calls MCP tools directly. |
| A4-7 hooks and `/trust` | (2) The largest new way in: commands taken from a repository. Per-entry approval of MCP servers stays. |
| CTL-1 external control | (2) Lets another program answer approvals. |
| C5-11 custom providers and extensions | (2) Runs a program to get a key. llmux already chooses between providers. |
| A4-1 `XFX_HOME` | (2) An environment variable would choose where permissions are read. `HOME` already moves the profile for tests. |
| C5-7 `xfx config`, `xfx theme` | (1) `/settings` and `/theme` write the same file under the same lock. A command would let a model change settings through the shell. |
| C5-3 shortcuts | (3) Every action already has a key or a slash command. |
| C5-6 grammar, C5-10 `ask` flags, C5-8 completion | (3) Typing aids and a changed `--json` format. The change would break callers of today's stream. |
| C5-9 doctor areas | (1) `/mcp list` and `/status` answer the same. A failing check now gives a failing exit code (V1-ISSUES). |
| TC-8 OSC 5522 | (3) fx turns it off inside a multiplexer. |
| T3-8 JSON trace format | (3) A file for fx's own support tools. `/trace` keeps its readable report. |
| T3-10 OSC 9;4 and OSC 7577 | (3) Signals for other programs. The screen is the same. |
| C8 `/shell reload`, K-jobctl, P1 held prompt, S1 usage words | (1) A new command shell reads the files again. The held prompt concerns a key that llmux does not use. |
| Codex, Grok, Google and Vercel sign-in (`/login`, `/logout`), Token Pass, updater | (1) llmux holds the accounts and Homebrew updates xfx. |
| MCP server sign-in (`/mcp login`) | (2) It opens a browser and keeps a token. A server's token goes in its entry, from a variable. `/mcp login` makes fx's checks and says that it cannot sign in. |
| MCP on 2026-07-28: `subscriptions/listen`, `input_required` rounds. MCP over HTTP: a server's own request on a call's stream, a place freed at the cancel | (3) No server in use asks for them. Such a call fails with the reason, and the lists are read again on `/mcp`. |
| A resumed session's "always" for an MCP tool names the tool, not its server | (3) It needs a server renamed so that both names spell the same, by the person who gave the answer. A project's new server waits for approval in any case. |
| Phase 4 security notes: C1 controls in the screen checker, a test for each of its four refusals, a hidden hardware cursor, a title limit of 128 bytes, `GIT_OBJECT_DIRECTORY`, images without `/proc` | (3) The checker is the second line, and text is made safe before it. The cursor and the title are looks: xfx's limit is 240 bytes. xfx's own git never has the variable. An image that cannot be judged stays text and is not sent. |
| `/feedback` | (1) It opens the form of fx's own project. xfx has its issue page. |
| `/settings`: `Message background`, `Rex session names`, and `max` for the sound | (3) The first is off until someone turns it on. The second names the tab of a terminal of Vercel's. `max` adds chimes, and xfx has the terminal's bell. |
| v0.0.21: skills only from `.fx/skills` and `.agents/skills` | Not adopted, for the same end by another way: xfx reads `.xfx/skills`, `skills/` and `~/.xfx/skills`, and no other agent's folder. |
| v0.0.21: ACP, libfx, virtual models, allowance pages | No such surface in xfx. |

Leaving an item out costs nothing to undo. Its contract stays in the Phase 6 tables and git history.

## Decision gates

The gates of Phase 6 fall with the items they block: `D1`, `D4`, `D5`, `D6`, `D7`, `D9`, `D-A4-1` and
`D-CTL`. `D8` is settled as it stands: xfx refuses a loose profile folder and does not repair it.
"Allow for this session" keeps xfx's narrower meaning, one tool on one file.

File tools leave the workspace only in full access, as in fx. That mode already says it runs with no
permission check, and the terminal tool reads and writes the same paths, so the refusal protected
nothing there. `ask` and `auto` keep the workspace bound. V1-GUARD carries this with its security review.

## Delivery

The work reaches `main` in slices, not in one long branch. #129 carries the checks, the goal, tokens,
long output and Bash-only mode. After it, each unit or small train is its own pull request, one owner at a
time for `src/tui/shell.rs`, and every slice that changes daily use publishes a preview.
