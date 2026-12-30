# Changelog

Notable changes to xfx. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html) -- with one caveat
worth stating out loud: **a version number here never encodes closeness to
upstream `fx`.** What is and is not implemented lives in
[`docs/parity.md`](docs/parity.md) and nowhere else.

## [Unreleased]

### Fixed

- xfx no longer tells the model never to use the terminal for a command that publishes,
  installs, deletes or uses the network. A model that followed that turned down a pull
  request you had asked for, whatever the permission mode. Such a command now goes
  through your permission mode and rules, like any other.

## [1.0.0] - 2026-12-28

xfx keeps working on a task until it is done. A busy provider, a lost connection, a long
command or a cut answer no longer ends the turn, text you did not send comes back after a
crash, and `/goal` goes on until the model says that the task is done. The screen follows
fx v0.0.21.

**Before you upgrade from 0.3.0:**

- `auto`, the default mode, asks you about what it does not run by itself, such as your
  tests. It refused before. A script that reads the plain output of `xfx ask` on a
  terminal now waits for your answer; `< /dev/null` keeps the refusal.
- A command runs until it ends, and a turn has no step limit. Set `max_agent_steps` if you
  want one.
- A command that needs a shell runs in `/bin/bash`. An "always" you gave such a command is
  asked about again, once.
- A session that used a goal cannot be opened by 0.3.0. Your settings and your other
  sessions can.
- `/setup` is `/provider` now. `xfx setup` stays.
- From 1.0, the session logs, the settings, the JSON events and the exit codes keep their
  meaning until 2.0. The README says what is not promised.

### Added

- `xfx --bash-only`, and `xfx ask --bash-only`, give the model the terminal and no other
  tool. It works by composing commands and by small scripts that it writes and uses
  again. The permissions are the same.
- `/fork` can start after the last answer: `Fork at this exact point`, the row it
  opens on. A session another xfx has open can be forked from `/resume` with `f`.
- A fork keeps every permission rule of the session it was made from, allows and
  denies, as they stand. It holds nothing wider.
- `/rename` with no title has a model name the session from its newest messages.
- Sessions on llmux get a title from a model too: one request to the session's own
  model at its lowest effort. `/settings` turns it off with `Session titles`.
- `/theme` chooses the colors: xfx's default, your terminal's own (`off`), `light`
  or `dark`, and four that ship, `geist`, `breadbin`, `dotmatrix` and `beige`. The
  screen shows each one as you move through the list. Enter keeps it, Esc goes back.
- Your own themes go in `~/.xfx/themes`, in fx's format or VS Code's. An edit shows
  within two seconds, and one xfx cannot read says what is wrong and changes nothing.
  Text a theme would hide in its background is drawn in black or white.
- An answer shows word by word, with its bold, code and links, while the line is
  still being written. A paragraph appeared only when it ended.
- `/goal` and `xfx goal` keep working on a task until the model closes it, needs
  input or stops making progress, and say which it was. `xfx goal` takes the
  permission flags of `xfx ask`: `--auto`, `--full-access`, `--yolo`, `--add-dir`.
- The model can let a command go on while it works, wait for it or stop it. That
  runs a server beside its tests, or several `xfx ask` at once. The hint row
  shows what is still running and for how long.
- Text you typed and did not send comes back after a crash, a quit or a move to
  another session. It is kept in a private file until it is sent or cleared.
- A read or an edit of a file that is not there names up to five close names in
  the same folder.
- In full access the file tools open any path a command could: absolute, `~/` and
  `../`. `ask` and `auto` keep them in the workspace and the directories you
  added, and a refusal says how to open more.
- The model is told how to work and where: xfx's own short instructions, then the
  folder, platform, date, git branch, permission mode and model as they are now.
- `~/.xfx/AGENTS.md` holds your standing instructions for every project. Only it
  or the conversation can ask for a commit, a push or a pull request; a project's
  file cannot. xfx reads it when nobody else can write to it, and never makes it.
- `/status` and `xfx status` say how large the instructions are, and why your own
  file was left out when it was.
- A crash leaves one private file, `~/.xfx/diagnostics/last-crash.jsonl`, and says
  where it is. Attach it to a report. It holds the version, the place in the source
  and the functions that were running, and nothing you, the model or a command wrote.
- xfx loads a change made to `mcp.json` or `.mcp.json` outside the session at your
  next prompt or `/mcp`. A project server whose entry changed waits for approval
  again, and `/mcp approve` first says what it runs now.
- `/mcp add` and `/mcp remove` take `--global` for `~/.xfx/mcp.json`. `--profile`
  still works.
- `NO_COLOR`, set to anything, opens a session without colors. Bold, reverse and
  links stay. `xfx ask` takes `--no-color`; its answer is plain text either way.
- A command the model runs is told by `COLORFGBG` whether your terminal is light
  or dark, when the terminal said so.
- `/fast on` and `/fast off` set Fast mode. A bare `/fast` still switches it.
- `/help` finds a command by the arguments it takes: `llmux` finds `/provider`.
- `/copy ` lists the commands, code blocks, tables and other blocks of the last three
  answers, and copies the one you pick. A command is copied without its `$ ` prompt
  and its output. A bare `/copy` still copies the whole last answer.
- `Ctrl+V` pastes the clipboard's text when there is no picture on it, in the draft
  and in a menu's search.

### Fixed

- A window that changes size shows the conversation laid out for the new size: text,
  tables, code and tool rows. Lines cut by a narrower window came back cut, and up to
  eleven lines were lost for good when a tmux window was made shorter and then taller.
  Nothing of what your shell printed before xfx is erased.
- Typing stays quick in a turn that changes hundreds of files.
- The blank row over an answer stays when its first paragraph arrives at once.
- `/stats` counts the footer's rows and the pieces of an answer. Both read 0 before.
- Forking a very large session no longer reads it whole into memory.
- A prompt sent right after launch gets its session a title. It used to be missed when
  it came before the session was ready.
- `/rename name` names the session `name`. Enter used to drop what followed a
  command when every word of it was found in the command's name.
- `/fast` and `/ultrafast` in a session started with `XFX_MODEL` no longer write
  that model into your settings.
- The footer shows `⚡︎` when your turns run in Fast mode, after a resume too, and
  not when the model has none.
- `/skills` and the list after `/allowlist add tool ` and `/sound ` no longer offer
  what xfx refuses.
- A prompt that a failed turn gives back is kept when you leave at that moment, and one
  the model has already been given does not come back after a crash.
- A second Ctrl+C at the moment a turn of `xfx ask` or the line shell ended could leave
  the terminal marking pastes for your shell.
- Escape twice clears the draft only when nothing was typed in between.
- xfx says at launch when a session cannot be saved because `HOME` is not set.
- A session whose images are missing or cannot be read says so. It said `xfx: Io` or
  `xfx: InvalidSessionFormat`, which `--json` still does.
- `/settings` finds a model by its name.
- `/model` says `effort: default` for a model that has no effort levels. It named the
  level of the model before, which was not sent.
- Closing a menu gives back what you had typed, with its pictures and pasted
  text. Escape and Ctrl+C close every menu, and so does Ctrl+D when nothing is
  typed in it. None of them quits xfx any more, and Ctrl+O no longer hides a menu.
- `/model <id> <level>` works before the model list has loaded, and a refused level
  says which ones the model has. The columns under `/model ` follow the text
  however it got there, so a pasted line works too. They start on the level and
  speed in use, and the footer shows no speed before you choose one.
- `/usage` and `/effort` search as you type. `Ctrl+R` reads `/usage` again.
- On exit the command that resumes the session has a line to itself.
- A busy provider, a lost connection or a cut answer no longer ends the turn. The
  request goes again after 1, 2, 4, 8, 16 and then 30 seconds, and the row says
  why and which try it is. A cut answer is replaced by the whole one. Escape
  twice or Ctrl+C stops the wait, and what you type in it goes with the request.
  `xfx ask`, `xfx goal` and the line shell give up after five minutes.
- A prompt that could not leave says why. Enter sends it again, Up edits it and
  Escape lets it go. One the provider never answered is no longer told to the
  model a second time.
- When a model refuses the same way three times and never answered, the row says
  so in the provider's words. `/model` then sends the same prompt to another one.
- A command was killed after two minutes. It now runs until it ends, unless the
  model set a deadline for it.
- A command could go on after xfx: closing the pane or killing xfx left it
  running. It now ends with xfx, however xfx ends, and `&` and `nohup` jobs end
  with the command that started them. Only a process that moved to a session of
  its own is left.
- A long answer from llmux stopped at 8,192 tokens with no word of it. xfx asks
  for up to 64,000, says when an answer was cut, and never runs a cut tool call.
- A long tool result keeps its end as well as its start, so the last error line
  and the exit code reach the model, the log and Ctrl+O.
- The context meter and automatic compaction use llmux's real token counts. They
  read about zero before.
- One permission rule kept for a session refused every write or MCP call longer than
  about 4,000 characters, in full access too, and nobody was asked. Such a call is
  decided as if there were no rule.
- An MCP server that ignores the end of its input no longer goes on after xfx is
  killed or crashes.
- An MCP server on an older protocol over HTTP is told when a call is stopped or takes
  too long, so its tool can stop too.
- A search for an MCP tool finds words that are not English.
- An MCP tool xfx cannot use is counted with the reason, as `left out`, in `/mcp`.
  It vanished without a word before.
- An MCP server that gave up or went down is started once more by the next call
  that needs it.
- A call to an MCP server on 2026-07-28 over HTTP carries the `Mcp-Param-*`
  headers its tool asks for. Such a server may refuse a call without them.
- An MCP server whose command is not there says so at once instead of being tried
  for a minute and a half.
- `list_files`, `glob_files` and `grep_files` take an empty path as the workspace.
- `xfx setup llmux` names the model it chose and how to change it, and no longer
  says that a model you never chose is missing.
- `xfx setup llmux` called a daemon that was restarting "not llmux". It says that
  the answer was cut, and to run it again in a moment.
- A profile set up for llmux and turned back to the Gateway by hand sent it llmux's
  own name for the model. It starts from the default model and says so.
- A terminal that took only part of a colour change, or of the question about its
  theme, ended the session. xfx finishes either and goes on.
- A `model` edited by hand in `~/.xfx/settings.json` could be passed over in
  silence for the one `/model` had saved. xfx says which is used, and keeps the
  two the same when it writes one.
- `xfx doctor` exits 1 when a check fails. It exited 0 whatever it found.
- A reply with no text and no tool call ended the turn in silence. xfx says so and
  asks the model once to go on when the provider stopped it. A tool call the
  provider could not read is told to the model twice before the turn ends.
- `edit_file` edits a file that is not UTF-8 and keeps its other bytes. It sent the
  model to read the file first, which could never be enough.
- An image paste waits at most five seconds for the clipboard. A clipboard that
  never answered left a process waiting for ever.
- `xfx ask`, `xfx goal` and the line shell ran the answers of two steps together.
  One blank line stands between them now, in `--json` too.
- A table on a narrow screen keeps its words whole. It drops its frame when that
  is enough and else shows each row as labelled lines. It cut words into columns
  of three cells before. A path breaks after a `/` or `-` rather than inside a
  name, and `<br>` starts a new line in a cell.
- The numbers of a list line up from 1 to 999, what is nested in an item moves
  with its number, and a wrapped list item in a quote continues under its text.
- A question of the model's keeps its line breaks and shows Markdown, and so does
  each choice's description. A question taller than the screen is cut short and
  its choices scroll, where it was refused before.
- An empty custom answer to a question is no longer sent. The field stays open.
- Ctrl+J, the composer's new line, no longer answers a question, a permission
  question or a rule's confirmation. Only Enter does.

### Changed

- The question about a command says where it would run in words, as in `runs in
  /bin/bash, in the folder api`. It said `terminal.exec shell=/bin/bash cwd=api`.
- A failed request is said in the provider's own words and no longer as its JSON.
- Short notes, such as a paste that was not taken, stand beside the footer for some
  seconds. They were lines of the conversation.
- `/allowlist` calls its two tables `workspace` and `global`, and a saved setting
  says `global settings`. They were `local` and `user`, which `/allowlist` still
  reads. No rule moves.
- Enter on `/image` in the command list writes it and waits for the path.
- `/credits` says that it is checking. It said nothing until the answer came.
- The command list says what `/copy` and `/stats` do as they are now.
- On `TERM=dumb` a bare `xfx` says that it needs a terminal that moves its cursor
  and exits 1. It drew a session there that nobody could read.
- `auto`, the default mode, asks you instead of refusing. What it does not run by
  itself, such as your tests, is the question `ask` puts, with a line that says
  why, so a `/goal` can finish in the default mode. It runs nothing new by
  itself, and with no terminal to ask on it still refuses. `--json` asks nobody,
  on a terminal either, unless the run is in `ask` mode. Plain output on a
  terminal now waits for your answer; `< /dev/null` keeps the refusal.
- `/quit` does not wait for a `/trace` that is still being written. That report is
  dropped; one that was written stays.
- `xfx ask --json` writes `assistant_restarted` when an answer was cut and starts
  over. Its `discarded` is the text to drop. `final` holds only the whole answer.
- While xfx compacts, the row says how far it has come and for how long, as in
  `Compacting 23% (53s)`, and one line in the transcript says how long it took.
  A turn's own time no longer counts it.
- A turn has no step limit unless `max_agent_steps` or `XFX_MAX_AGENT_STEPS`
  sets one. The default was 25. A goal run from the command line stops after 200
  steps when neither is set.
- A command that needs a shell runs in `/bin/bash` in every mode, or in
  `/bin/sh` where there is no `/bin/bash`. It ran in `/bin/sh`, which on many
  Linux systems has no arrays, `[[ ]]` or `source`. An "always" or a
  `/permissions remember allow` you gave such a command before this is asked
  about again, once; a remembered deny still holds. An allow rule in your
  settings or from `/allowlist` is about a command's text, so it applies to
  that command in Bash without a new question.
- `xfx ask --resume` goes on with the provider the session used last, as the full-screen
  interface does, and says so. It sent the conversation to the provider in your settings.
- An MCP call may take five minutes, up from one, unless `operation_timeout_ms`
  says otherwise. A `restart_limit` above 0 no longer limits anything.
- In `.mcp.json`, a variable that is set to nothing is its value and no longer
  takes the default after `:-`. In both files `$${` is a literal `${`.

### Removed

- `/setup`. It says to use `/provider`, which takes the same words. `xfx setup`
  stays.
- `/alias`, which only said that aliases cannot be set.

### Security

- Only a line you type after a permission question shows answers it, in the line
  shell, `xfx ask` and `xfx goal`. A `y` typed ahead is dropped, and a paste
  counts as no.
- A file tool or an MCP call that would change xfx's own settings, approvals, MCP
  servers or your `~/.xfx/AGENTS.md` asks you every time, in full access too and
  whatever your rules allow. A command is not covered.
- A deny rule about a file holds for the file tools in full access.
- A key that a provider quotes in its refusal is masked in what `xfx ask` prints and in
  the session log too, not only on the screen.
- Replies, traces and logs also mask cookie headers, `--password`, MySQL's `-p`,
  netrc passwords, Vercel and Google sign-in tokens, xAI keys, and keys that were
  cut short.
- `auto` runs `git status` and `git diff` without asking. A repository inside the folder,
  as an archive you unpacked can hold one, could make them run a program of its own. xfx
  asks first now, or does not let git go into it.
- `AGENTS.md` and skills in the folders above yours are read only when they belong to you,
  to root or to the owner of your folder. For a folder under `/tmp`, anybody on the
  computer could give the model instructions.
- An allow rule with a wildcard no longer admits a command with `$(`, `${` or a
  backtick after a `[` inside single quotes: Bash 4 and later can run what it
  names, as in `printf -v 'a[$(cmd)]' x`. A rule that is exactly the command
  still admits it.
- An MCP tool's name no longer depends on which server answered first, so a
  permission rule cannot move to another tool. A tool whose name another could
  share ends in a hash instead of `_2`. A deny or ask rule for the old name still
  holds, a deny remembered in a session too; an allow rule for it asks.

## [0.3.0] - 2026-12-21

This release hardens the terminal agent runtime and completes the security/toolchain foundation of Phase 6.

### Added

- Rust 1.100.1 is pinned across all release and sweep workflows.
- fx v0.0.20 is the parity oracle for the Phase 6 comparison harness.
- Terminal redaction, permission admission, Gateway authority checks and stamped session indexing are included.
- Input editing and bracketed-paste quarantine are hardened.

### Fixed

- Strict compile-time environment evidence covers relocated Cargo artifacts, including build scripts and binary entry points.
- Split credentials, terminal controls, inherited descriptors and missing file-picker parents are handled safely.

### Security

- Tool denials remain fail-closed and sensitive values are bounded and cleared before display or reuse.

## [0.2.0] - 2026-11-11

The full-screen release. On a terminal, a bare `xfx` now opens a full-screen
interface, and most of the work since 0.1.0 brings that interface, its commands
and its tools to the behaviour of upstream `fx` v0.0.16. That work is recorded
surface by surface in [`docs/parity.md`](docs/parity.md), which says what is
implemented, what is partial and how, and what is absent; this version number
says nothing about how close xfx is to fx. Around it: switching between the AI
Gateway and llmux, MCP servers, skills, image input, saved permission rules, and
a version line that says when a build is from.

If you script against xfx, read **Changed** first. A bare `xfx` on a terminal
now opens the full-screen interface, so a script that drives the line shell
through a pseudoterminal must set `XFX_TUI=0`; and `xfx --version`, the
`status`/`doctor` field names and the `xfx setup` report are different.

### Added

- **The full-screen interface.** It runs on the terminal's normal screen: the
  conversation goes into your own scrollback, and a band at the bottom holds
  the composer, a status row and whichever menu is open. It never turns on
  mouse reporting, so the wheel and native selection keep working, and it
  takes the alternate screen only for the full transcript and for reviewing a
  change too large for the band. The terminal's settings are restored when xfx
  exits, panics or is suspended with Ctrl-Z. If the terminal takes only part of
  a frame, xfx repairs the band or ends the session cleanly and leaves a short
  report in `~/.xfx/last-tui-error.json`.
- **The composer.** Multi-line editing with undo, redo and a kill ring. A paste
  is framed: its line breaks never submit and its control bytes are dropped,
  and a long one shows as `[Pasted text #N, M lines]` while the whole text is
  what is sent. Ctrl-P and Ctrl-N walk the prompt history, kept in
  `~/.xfx/history.jsonl` and switchable in `/settings`. `/` opens command
  completion and `@` a file picker over the workspace. Keys arrive correctly
  from terminals that speak the kitty keyboard protocol, and under tmux.
- **The full transcript.** Ctrl-O opens every entry of the conversation on its
  own screen -- prompts, answers, notices, each tool call with its arguments,
  result and diff, and the time of each entry in your local zone -- and puts
  the conversation back exactly as it was when it closes.
- **Answers and tool calls as they happen.** Answers are rendered as Markdown,
  with highlighted code and tables, in a light or dark palette chosen from
  `XFX_THEME` (`light` or `dark`) or else from the terminal's background, with
  OSC 8 hyperlinks. Tool calls are grouped under their turn with a one-line
  status each. A row above the divider says what a running turn is doing.
- **Approvals and questions in the band.** A tool call that needs permission
  shows what it will do and waits for allow once, always or deny; you can type
  a note with the answer, and the model receives it. A change too large to show
  in the band is reviewed on the full screen. The new `ask_user_question` tool
  lets the model ask 1 to 20 multiple-choice questions, with a free-form answer
  beside the choices, in one panel; outside the full-screen interface it
  reports that it is unavailable. `ask --json` has a new `tool_feedback` event,
  which carries a note given with an approval.
- **Menus and panels.** `/help` is a searchable catalog by category. `/status`
  and a bare `/permissions` open read-only panels. `/model`, `/effort`,
  `/provider`, `/resume`, `/fork`, `/settings`, `/mcp` and `/skills` open
  their menus under the composer.
- **The status row.** It shows the permission mode, the model, the reasoning
  effort when it is not the default, a Fast or Ultra marker when one is on, and
  a missing credential, and `/statusline` adds a context meter, the session and
  the workspace. Each of those three is off until you turn it on. The meter
  appears once a turn has reported its token count: `12k/200k 6%` when the
  catalog gives the model's window, `12k` alone when it does not.
- **Telling the terminal what is happening.** The full-screen interface sends
  OSC 7501 program status reports (`idle`, `working`, `blocked`, `error`) for
  terminals that show them, and rings the terminal bell when a turn ends or
  needs you. `/sound` switches the bell; `XFX_SOUND` sets it for one run; it
  starts on for macOS and off elsewhere.
- **Two providers, switched in place.** `xfx setup gateway` and `xfx setup
  llmux` choose where prompts go, and `/provider` (or `/setup`) does the same
  inside a session. Each provider keeps its own model, so switching back
  restores it. `setup gateway` reads and writes no credential. Setup keeps
  0.1.0's `backend` and `model` keys in step with the new `provider` and
  `models`, so a 0.1.0 binary reading the same profile still reaches the
  endpoint you chose. A provider setting xfx cannot read still refuses every
  turn, and also keeps the catalog, title and `/credits` requests from sending
  the Gateway key.
- **The model menu.** `/model` lists the provider's catalog -- the Gateway's,
  or the one a llmux daemon serves -- with each model's context window, output
  limit and Fast or Ultra availability, ranked by your search; `/model <query>`
  switches to the best match and saves it as that provider's model. The
  catalog is read in the background at launch, again when `/model` asks for
  it, and retried with backoff after a failure; a catalog bigger than 16 MiB or
  slower than 30 seconds is refused whole. `/effort` chooses the reasoning
  effort, and `/fast` and `/ultrafast` the speed, for models whose catalog
  offers them.
- **Usage and credits.** `/usage` is fx's AI Gateway usage dashboard for an
  `AI_GATEWAY_API_KEY`: periods, budget and per-model tables, cached under
  `~/.xfx/usage-cache/`; a fetch starts only while the screen is open. Other
  sign-ins get a short "not shown yet" screen. `/credits` (or `/balance`) shows
  the Gateway account's balance, usage and plan.
- **Sessions you can come back to.** `xfx --resume <last|ID>` opens the
  full-screen interface on a saved session, and `/resume` picks one from this
  workspace or every workspace. `/rename` gives a session your own title, and
  a fresh session can get a generated one. `/fork` starts a new session from
  before one of this session's prompts and leaves the original as it was.
  `/reset` joins `/new` and `/clear`. Leaving a session that had a
  conversation prints the `xfx --resume <id>` command that reopens it.
- **Working with the conversation.** In the full-screen interface, `/compact`
  replaces older turns with a summary to free room, and a turn compacts on its
  own when its next request reaches the compaction threshold or the provider
  refuses one as too large. In both shells, `/undo`
  takes back the newest change this conversation's `write_file` or `edit_file`
  made. `/copy` puts the last reply on the clipboard, and `/trace` writes a
  private diagnostic report about the session and, on macOS, puts the file on
  the clipboard.
- **Image input.** `/image <path>` (or `/img`), `/paste` and Ctrl-V attach a
  PNG, JPEG, GIF or WebP image of up to 20 MiB to the prompt being written,
  after the configured read rules allow the file; `/images` lists or clears
  them. A model without image input is refused rather than sent the image.
- **MCP servers.** The full-screen interface runs an MCP client for stdio
  servers and streamable HTTP servers (with headers and a bearer token named by
  an environment variable; there is no OAuth sign-in). Servers come from
  `~/.xfx/mcp.json` and from a workspace's `.mcp.json`; a workspace's server
  starts only once you approve it in `/mcp`, and the approval is bound to the
  entry it showed you. `/mcp` lists, shows, adds, removes, approves and
  rejects servers, and its menu shows each one's state. A server's tools reach
  the model as `mcp_<server>_<tool>` through two new tools, `capability_search`
  and `mcp_select_tool`, and every call to one goes through the permission
  check. A stdio server starts with six basic environment variables plus the
  ones its entry names, and a workspace's server never gets xfx's own
  credentials.
- **Skills.** A directory holding a `SKILL.md` under `.xfx/skills` or `skills/`
  in the workspace and its parents, or under `~/.xfx/skills`, is offered to the
  model, which loads it with the new `skill` tool -- in `xfx ask` and in both
  shells. `/skills` lists, shows, creates and removes skills, and `add` or
  `install` copies one from a local directory; nothing is fetched from the
  network. Other agents' skill directories are not read.
- **Settings from inside a session.** `/settings` browses and changes the
  interface, agent, notification and advanced settings, such as session
  titles, prompt history, startup scrollback and collapsed tool groups.
  `/workspace` saves extra directories this workspace's turns may use, as
  `ask --add-dir` does for one turn. These commands write
  `~/.xfx/settings.json` and keep every key they did not change, and none of
  these settings can come from a project's `.xfx.json`.
- **Permission rules that are kept.** `/allowlist` manages rules for commands
  and tools in `~/.xfx/settings.json`: a global table, and a table for this
  workspace. A workspace's table, even an empty one, replaces the global table
  in that workspace, its denies included. Changing a global rule while a
  workspace table puts it out of force says so, and so does `/allowlist view`;
  adding a rule to the workspace's own table does not. xfx reads the tables at
  launch. A `~/.xfx/settings.json` that does not parse, or a table in it that
  cannot be read, refuses every tool outside full access, rather than letting
  xfx run without rules that may have been denies. `/permissions` switches
  between `ask`, `auto` and `full access`, and `remember` and `revoke` save or
  withdraw a rule for one exact call in the saved session. A fork keeps every
  deny its source holds.
- **For contributors.** `scripts/check-no-local-paths.sh` refuses a tracked
  file that holds a path belonging to one machine, such as a home directory or
  a temporary folder, and runs in CI.

### Changed

- **A bare `xfx` on a terminal opens the full-screen interface.** In 0.1.0 it
  opened the line-oriented shell, which is still there: `XFX_TUI=0` selects it.
  The line shell now answers every command name the full-screen interface has;
  the 13 that need the full screen (`/resume`, `/fork`, `/settings`, `/mcp`,
  `/usage`, `/stats`, `/compact`, `/effort`, `/fast`, `/ultrafast`, `/image`,
  `/images` and `/paste`) say so and point back to it. Without a terminal on
  both ends, xfx still refuses to open either and points at `xfx ask`.
- **Breaking for scripts: the version line.** `xfx --version` printed the bare
  version; it now prints the version, the channel and the build's id, `xfx 0.2.0
  (preview 2026-11-10-0019-ec40c7ad2e50)`. On a preview, the id is the UTC
  minute of the run that published it and its commit. On any other build, it is
  the UTC minute its commit was made and that commit, read from git. A build
  with neither says its channel alone, `xfx 0.2.0 (debug)`. The shell's
  `/version`, the full-screen welcome line, a new `version` field in `status`
  and a `/trace` report say the same line. `status` still reports
  `build_channel` and `build_revision` on their own.
- **Breaking for scripts: `status` and `doctor` say `provider`.** The fields
  `backend`, `backend_url` and `backend_rejected` are now `provider`,
  `provider_url` and `provider_rejected`, and the `doctor` check `backend` is
  now `provider`. The settings key `backend` still selects the provider, read
  as before, and the new `provider` key selects it too: between two settings
  layers the newer one's key wins, and within one layer `provider` wins over
  `backend`. When the two keys disagree, `doctor` reports it as a `config`
  check named `conflicting_provider_selection`.
- **Breaking for scripts: `xfx setup`'s report says `provider`.** Its
  `backend` line and JSON field are now `provider`; `url` and `models` appear
  only for a provider that has them (`setup llmux` has both, `setup gateway`
  neither); and a new `auth` field names the credential source.
- **`~/.xfx` must be private for every writer.** The settings writers,
  `xfx setup`, `/mcp add` and the skills commands now create a missing
  `~/.xfx` as `0700`. They refuse an existing one that is a symbolic link,
  that is not a directory, or that another account owns, saying which; and
  one open to group or other, naming the `chmod 700 <path>` that makes it
  private. In 0.1.0 only the session store refused such a directory.
- **`HOME` is used only when it is an absolute path.** An empty or relative
  `HOME` now counts as unset, and a `HOME` that names a missing directory is
  refused rather than created. With no usable home, the full-screen interface
  runs without saving anything.
- **"Always" answers can be withdrawn.** As in 0.1.0, an "always" answer is
  recorded with the session and a resume keeps it. `/permissions reset` now
  withdraws a session's grants, and the log records that, so a later resume
  does not bring them back. The full-screen interface records and restores
  grants the same way; in a session that cannot be saved, an "always" lasts
  only as long as the process.
- **Sessions written by 0.2.0 may not open in an older xfx.** 0.2.0 records
  seven event kinds 0.1.0 does not know: `session_renamed`, `images_attached`,
  `tool_images_attached`, `steered`, `tool_feedback`,
  `permission_grants_cleared` and `context_checkpoint`. An older xfx refuses a
  whole session that holds one -- `xfx session` and `ask --resume` say it
  cannot be trusted and exit 1 -- so go back to an older xfx only with
  sessions it wrote.
- **Previews are published per finished body of work, not on every push.** A
  push to `main` publishes a preview only when it changes
  `.github/preview-epoch`, and the key that updates the Homebrew tap can now be
  read only by the publishing job on `main`.

### Fixed

- **`read_file` no longer hangs a turn on a FIFO.** Only directories were
  refused before, so a named pipe with no writer blocked the whole turn. Any
  target that is not a regular file is now refused by name before it is
  opened.
- **A session is much less often reported busy because something forked.**
  xfx forks for every `terminal` command, and a child that had not yet reached
  `exec` briefly kept the session's lock, so a resume landing in that window
  was told another xfx was writing. Taking the lock now retries for about a
  quarter second; a lock that is really held is still refused, a little later.
- **A stopped or timed-out command leaves nothing running.** Stopping signalled
  the command's process group once, and on a loaded macOS machine a child the
  command was still creating could miss the signal and keep running. xfx now
  waits for the command to exit and signals its group until it is empty.
- **The Gateway key no longer follows a redirect or a cleartext proxy.** The
  completion client followed up to ten redirects, replaying the prompt
  wherever a reply pointed and, on the same host, with the key. Every client
  that sends the key now follows none, and uses a proxy from the environment
  only over https.
- **Model text on a terminal has its control characters blanked.** On a
  terminal, `xfx ask` and the line shell wrote the answer's bytes as they came,
  so an escape sequence in it could hide or redraw what came next, including the
  approval question. Control characters other than the line break, carriage
  return and tab are now written as spaces, a pipe or a file still gets the
  answer byte for byte, and `ask --json` on a terminal escapes invisible and
  bidirectional characters. The approval question in `ask` and the line shell
  spells every control character in the command, pattern or path it quotes.
- **`auto` asks before writing files that decide what runs next.** It used to
  admit a write to a shell's startup file, `.ssh`, `.gitconfig`, `.mcp.json`
  and similar files when they were inside the workspace -- for example when
  xfx ran in the home directory. Those writes, and any write inside a git
  directory, now ask, including spellings that a case-insensitive volume
  folds onto those names. `auto`'s read-only `git` commands now also switch
  off filter drivers, hooks and git's trace output, and ask when the
  repository's configuration could still make git run something of its
  choosing.
- **A resumed `ask` uses the session's recorded model only when it is a name
  xfx would write itself**; otherwise it uses the configured model, so an
  edited session log cannot put arbitrary text into the request.
- **Changing model on llmux no longer replays another model's reasoning.** A
  step's signed reasoning is sent back only to the model that produced it; for
  any other, the step is replayed as its text and tool calls.

### Removed

- **`XFX_BUILD_REVISION`**, the build-time variable that named the revision.
  `XFX_BUILD_ID` replaces it; a value not of the form
  `YYYY-MM-DD-HHMM-<12 hex>` fails the build.
- **The `backend`, `backend_url` and `backend_rejected` report fields, and the
  `backend` doctor check**, renamed as described under Changed.
- No command, tool or shell command that 0.1.0 had was removed.

## [0.1.0] - 2026-08-24

The first vertical slice, delivered as one bounded loop rather than a broad
facade: the CLI and configuration core, the Gateway transport and its bounded
SSE decoder, the read tools and multi-step turn, the mutating tools under typed
permission authorities, durable sessions with resume and refreshed project
context, and the interactive shell. Eight tools, six commands, one provider.
Everything else upstream has is absent from the binary and accounted for in
`docs/parity.md`.

There is no earlier release, so everything below is part of this one. The
sections separate what the last slice added from what it repaired in the
slices before it.

### Added

- **The interactive shell.** A bare `xfx` opens a line-oriented append shell on
  the terminal. It refuses to start without a terminal on both stdin and stdout,
  or without a place to record the conversation. It never enters raw mode and
  never takes the alternate screen, so scrollback survives and there is no
  terminal state to restore. Six commands: `/help`, `/new`, `/clear`, `/model`,
  `/version`, `/quit`; anything else beginning with `/` gets one deterministic
  refusal. Each prompt runs one ordinary turn through the same provider, tool
  registry, permission authority, and session store `xfx ask` uses.
- **Tool notices in the shell.** Each tool call is announced on stderr as it
  starts and finishes, with a refusal's reason flattened to one bounded line.
  `xfx ask` is unchanged: its output is its answer.
- **The llmux backend.** Streaming completions from a local
  [llmux](https://github.com/2lab-ai/llmux) daemon over the Anthropic Messages
  wire, chosen by the profile-only `backend` and `llmux_url` settings. It is
  **keyless**: a loopback request carries no `authorization` and no `x-api-key`,
  because that is what the daemon accepts, and xfx never reads or forwards an
  llmux key. That is enforced rather than assumed -- the endpoint must be a
  loopback address literal with an explicit port and no path, under either
  scheme, and neither llmux client honours `HTTP_PROXY` or `ALL_PROXY` -- so
  neither a remote url nor a proxy can carry a keyless prompt off the machine.
  Thinking is not pinned, so responses really can carry reasoning, and every
  content block is preserved verbatim in arrival order -- `thinking` with its
  signature, `redacted_thinking` with its payload, `tool_use` with its parsed
  input, and an unknown type exactly as it arrived -- because Anthropic verifies
  the signature when a tool continuation or a resumed conversation replays the
  assistant's prior reasoning. Reasoning is never rendered: it is preserved for
  the wire and no renderer reads it. The response is a bounded SSE decode --
  bounded per frame, per completion, and by tracked-block count -- that requires
  a `message_delta` stop reason and routes every delta by block index. An
  `error` frame arriving inside an HTTP 200 fails the attempt where it arrives
  and is replayable when its type is transient (`overloaded_error`,
  `rate_limit_error`, `api_error`), so the same upstream condition is worth the
  same number of attempts whether it arrives in band here or as a 429 on the
  Gateway.
- **`xfx setup llmux`**, which points xfx at that daemon. It discovers it --
  an explicit `--url`, else the url a previous setup recorded, else
  `http://127.0.0.1:3456`, else the `proxy.port` in llmux's own config; never a
  scan, never off this machine -- and proves it really is llmux before recording
  anything: `GET /` must answer exactly `llmux` and `GET /models` a non-empty
  catalog, each read through a bounded stream. It then merges `backend`,
  `llmux_url` and a model from that catalog into `~/.xfx/settings.json` through
  a staged `0600` file and a rename, preserving every unrelated key and refusing
  rather than replacing settings it could not parse, and it says on stderr and
  in `overridden_by` when a higher layer will still outrank the file it just
  wrote. It sends **no completion request**, so it costs nothing to run, and it
  reads exactly one field of llmux's own configuration -- `proxy.port` -- and no
  credential.
- **The backend is visible in `status` and `doctor`.** `backend`, and
  `backend_url` when the backend has a configured one, follow `model` directly,
  because a model name means nothing without the endpoint it is asked of; a
  `backend` setting that could not be read is quoted back as `backend_rejected`
  rather than replaced by a default. On llmux, `auth` is
  `llmux-keyless-loopback` rather than a variable name. `doctor` gains a
  `backend` check that appears only when the configured backend cannot run and
  **fails** when it does, because every turn on such a machine refuses; it names
  `xfx setup llmux` or quotes the unreadable value, and it does no network I/O,
  so `doctor` stays a command that is always safe to run.
- **A `sessions` check in `xfx doctor`**, reporting how many sessions are
  recorded, how many session directories could not be trusted, and how many
  staged manifest files an interrupted write left behind. A report, never a
  repair.
- **Two-directional parity reconciliation.** `scripts/check-no-stubs.sh` now
  also fails when an `implemented` row names a surface the binary does not
  advertise, when a name inside a grouped `deferred` row is advertised, and when
  a surface has more than one row. `tests/parity.rs` runs the same
  reconciliation against the running binary: the real parser, the real tool
  schemas, the rendered help pages.
- **`scripts/check-no-secrets.sh`**, a credential scan over the files a push
  would publish.
- **`scripts/smoke.sh`**, an end-to-end check of a built binary: help and
  status, a content-only answer, a five-step read/edit/exec/refuse/finish turn,
  the session lifecycle including resume, rebind and `--no-save`, and the shell
  on a real pseudoterminal. It uses a fake Gateway on a loopback port, never a
  live credential or the network, and leaves raw evidence in a directory outside
  the repository.
- **CI and release workflows** for Linux and macOS on x86_64 and aarch64, each
  on its own native runner. A tag builds, smoke-tests, archives, and checksums
  four target archives.
- **A preview channel.** Every push to `main` publishes a prerelease of that
  exact commit: four native executables and one `SHA256SUMS`, each binary
  stamped `build_channel=preview` with the twelve-character revision it was
  compiled from, and each one gated and smoke-tested on the machine it will run
  on before it is uploaded. The same run renders the Homebrew formula from the
  assets it just published and pushes it to `2lab-ai/tap` over a repository
  scoped deploy key, so `brew install xfx-preview` installs that build rather
  than one from whenever a cron last ran. Because a published release cannot be
  recalled, what can be checked cheaply is checked before it is created -- the
  key is there, it authenticates to GitHub, the tap clones at `master`, and the
  template is in it. Whether the update itself is accepted is decided when the
  push is attempted and is not promised in advance: that push is a hard failure,
  and the tap's scheduled bump remains the recovery path. The prerelease is never
  marked latest, and its version is the timestamp of the run that produced it
  rather than a release number: a preview is a provenance claim, not a version.
  `scripts/check-preview-contract.sh` holds the workflow to all of that,
  including running its no-downgrade comparator rather than grepping for it.
- **Documentation**: `README.md`, `CONTRIBUTING.md`, `docs/architecture.md`, and
  this file.

### Fixed

- **Ctrl-C now reaches the user.** `xfx ask` held locks on stdout and stderr for
  the whole command, so the interrupt watcher -- which runs on another thread and
  exists to say "stopping the turn" -- blocked forever on its first write. The
  first interrupt silently cancelled the turn and the second did nothing at all.
  The streams are no longer locked across a command.
- **Ctrl-C now ends a stalled stream.** Cancellation was only observed when a
  chunk arrived, so interrupting a stream that had started answering and gone
  quiet printed a notice and then waited for a server that had stopped talking.
  The read now re-checks cancellation on a short poll.
- **The interrupt handler is installed before the first prompt.** It is
  registered on the first poll of the signal future, so a Ctrl-C typed in the
  first milliseconds used to meet the default disposition and kill xfx outright.
  Startup now waits, briefly and boundedly, for the handler to exist.

- **The unknown-command refusal cannot be used to paint on the terminal.** A
  shell line beginning `/` is quoted back in the refusal; an escape sequence in
  it was quoted verbatim and obeyed. The quote is now flattened and bounded.

- **Thinking is no longer pinned to `disabled` on llmux.** The pin was there so
  that dropping thinking blocks would be a consequence of the request rather
  than a bet on a server default, but the daemon refuses it for the model
  `xfx setup llmux` selects: `fable` answers HTTP 400, "thinking.type.disabled
  is not supported for this model" (measured on the live wire, 2026-08-22), so
  the pin broke the default configuration outright. The field is omitted, xfx
  takes the adaptive thinking it is given, and preservation rather than
  suppression is the requirement that follows.
- **A tool round survives its own continuation.** A continuation that rebuilt
  the assistant turn from text and tool calls dropped the `thinking` block and
  its signature, and step two of every tool round at the default model was then
  a 400. The decoder now reconstructs every content block in arrival order, in
  the shape the next request has to send back -- accumulating the signature from
  `signature_delta`, keeping a `redacted_thinking` payload that arrives whole at
  block start, and keeping a type this build does not know exactly as it
  arrived. Sessions record them additively, so `ask --resume` puts the same
  blocks back; a record written before this has no field and rebuilds from text
  as before, and a session continued on the Gateway degrades to its
  text-and-tool-call shape instead of failing.
- **An assistant step that reasoned but said nothing visible is still
  recorded.** The terminal path asked one question -- is there text -- where
  there are three, so a completion that reasoned and hit `max_tokens` before
  producing any visible output recorded nothing at all. The session lost a block
  Anthropic requires back unchanged, and with the assistant turn gone the user
  messages on either side of the hole became adjacent, so the rule that merges
  same-role messages folded two separate prompts into a conversation that never
  happened. Both record sites now go through one point that asks all three
  questions. Nothing at all is still not evidence and is still not recorded.
- **A refused `llmux_url` clears rather than defers.** The merge only overwrote
  the key on a value it could accept, so a later layer naming a remote daemon
  was rejected with a diagnostic while the earlier layer's daemon quietly kept
  deciding where the prompt went -- the exact fallback that `backend_rejected`
  exists to refuse, arriving through the other key. A refused value now clears
  the accumulated one, so the operator's most recent word is never silently
  overridden by an older one, and `llmux_url` gained its own layer-source entry
  so `setup` can tell the operator which layer their next turn actually reads.
  Three smaller honesty defects went with it: a client that failed to build on
  the llmux path blamed the Gateway in its error, the integration tests
  constructed providers through the bearer rule rather than the product's own
  loopback gate -- so every loopback property was untested at that level -- and
  the one code path whose job is not to destroy a settings file took a byte
  slice of an identifier where it meant characters.
- **The workflows are linted by a linter that knows their runners.** The pinned
  `actionlint` predated the `macos-15-intel` label and rejected it as unknown,
  failing the preview channel in preflight before anything was built; the pin
  stays, but its version is now part of the contract and checked numerically.

### Changed

- A bare `xfx` runs the shell instead of exiting 1 with usage. Without a
  terminal it still exits 1, now naming the requirement and pointing at
  `xfx ask`.
