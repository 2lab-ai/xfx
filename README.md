# xfx

xfx is a coding agent for your terminal. You give it a task in your own words.
It reads the files in the folder you start it in, changes them and runs
commands, until the task is done. By default it changes files there
[without asking](#what-it-does-without-asking).

It works with a model that you connect: one from
[Vercel AI Gateway](https://vercel.com/ai-gateway), or one from
[llmux](https://github.com/2lab-ai/llmux), a model proxy on your own computer.

[한국어 README](README.ko.md) · free, [Apache-2.0](LICENSE) · an unofficial Rust
port of [fx](https://github.com/vercel-labs/fx), not affiliated with or endorsed
by Vercel

## Start

You need macOS or Linux, and a model: a key for Vercel AI Gateway, or llmux
running on the same computer. The provider bills you for the model.

1. Install xfx with Homebrew, or [without it](#without-homebrew).

   ```bash
   brew install 2lab-ai/tap/xfx
   ```

2. Connect a model. With a Gateway key:

   ```bash
   export AI_GATEWAY_API_KEY=...
   ```

   Or with llmux:

   ```bash
   xfx setup llmux
   ```

   It prints the model it chose. If that is a Claude model, read
   [Connect a model](#llmux) before you go on: Claude plans are meant for
   Anthropic's own applications.

3. Go to your project, check the setup, and start.

   ```bash
   cd your-project
   xfx doctor
   xfx
   ```

Type a task and press Enter. `/help` lists the commands and `/quit` leaves. For
one question from the command line, use `xfx ask "what does this project do"`.

### What it does without asking

- **It reads** the files in that folder. What it reads goes to the model you
  connected, and is saved as plain text under `~/.xfx/sessions`.
- **It changes files** in that folder. That includes tests, build scripts and CI
  workflows. Work in a Git repository, so that you can see and take back a change.
- **It runs a few commands** that only report something, such as `git status`.

It asks before any other command: a test, a build, a deletion, anything that
uses the network. There is no sandbox, so a command you approve can do
everything that you can do.

This is `auto`, the default mode. To be asked before every change and every
command, type `/permissions ask` in xfx. Shift+Tab also changes the mode, and
from `auto` one press turns on full access, which stops asking. xfx saves the
mode you choose. All of it is in [Safety, in plain terms](#safety-in-plain-terms).

## What you can do with it

### Work in the full-screen interface

A bare `xfx` opens it. The conversation goes into your terminal's own
scrollback, and the line you type in stays at the bottom.

- Type `/` for the commands and `@` to pick a file.
- Keep typing while it works. What you send joins the running turn.
- Ctrl+C stops a running turn. Ctrl+O shows the whole conversation, with every call.
- Up brings back what you sent before.
- Text you did not send comes back the next time, after a closed window or a
  crash. Ctrl+C clears it.

### Ask from the command line

```bash
xfx ask "what does src/main.rs do"
xfx ask "add a doc comment to the main function"
```

xfx prints the answer as it arrives. On a terminal it asks the same questions as
the interface does. With no terminal to ask on, it refuses instead. For a
program, add `--json` ([JSON output](#json-output-and-exit-codes)).

### Give it a task to finish

`/goal fix the failing tests`, or `xfx goal "..."` from the command line, keeps
working until the model says that the task is done or that it needs you. It also
stops after three follow-ups in a row that bring nothing new, and it says why it
stopped. A goal gives no permission: xfx still asks what it would ask without
one. From the command line a goal stops after 200 steps, unless you set
`max_agent_steps`.

### Let a command run

A command runs until it ends, unless the model gave it a time limit. The model
can go on while the command runs, wait for it, or stop it. So it can keep a
server up while it runs the tests. Every command ends with xfx, except a process
that moved to a session or a process group of its own. The model cannot type
into a running command.

### Continue later, or try another way

- xfx saves each conversation as a session. `xfx --resume last` opens the latest
  one of this folder, and `xfx ask --resume last "..."` continues it from the
  command line. Both go on with the provider the session used last.
- `/resume` lists the saved sessions, and `xfx sessions` does so from the command
  line.
- A session of another folder is not opened by surprise. The interface asks
  whether to restart there. `xfx ask` refuses and names both folders.
- `/undo` takes back the newest change of the file tools in this session. It does
  not take back what a command did.
- `/fork` starts a new session from this one, as it is or from before one of your
  prompts. It leaves the first session and your files as they are.

### Tell it how you work

- `AGENTS.md` in a project holds its instructions. xfx reads each one from the
  top of the disk down to your folder, again for every prompt. It does not read
  `CLAUDE.md`.
- Above your folder, xfx skips an `AGENTS.md` or a `skills/` that belongs to
  another user. Anybody can put one in a shared folder such as `/tmp`.
- `~/.xfx/AGENTS.md` holds yours, for every project.
- xfx tells the model to commit, push or open a pull request only when you ask,
  in the conversation or in your own file. A project's file cannot ask for it.
- Skills are read from `.xfx/skills` and `skills/` in the project, and from
  `~/.xfx/skills`. `/skills` shows and manages them.

### Connect MCP servers

`/mcp` lists them. `/mcp add` adds one to `~/.xfx/mcp.json`, or with `--project`
to the project's `.mcp.json`. A server that a project names starts only after you
approve it. When its entry changes, it waits for you again. MCP servers run in the
full-screen interface only. xfx cannot sign in to a server that needs a login.

### Choose the model and the look

- `/model` shows the models of your provider, and `/model <name>` changes to one.
  `/effort` and `/fast` are there for the models that have them.
- `/provider` changes between the Gateway and llmux.
- `/image <path>` attaches a picture. Ctrl+V pastes a picture, or text when the
  clipboard holds no picture.
- `/copy` copies the last answer. `/copy` and a space lists its commands, code
  blocks and tables.
- `/theme` chooses the colors, and your own themes go in `~/.xfx/themes`.
  `NO_COLOR` turns colors off.
- `/settings` has the rest.

### When something goes wrong

- `xfx doctor` checks the setup, and exits 1 when a check fails.
- When the provider is busy or the connection is lost, xfx sends the request
  again, and says why.
- `/trace` writes a report about the session to a file, for a bug report. Read it
  before you share it: it holds prompts, paths and command output.
- After a crash, xfx names a file under `~/.xfx/diagnostics`. That file holds
  nothing that you, the model or a command wrote.

### Give the model one tool

`xfx --bash-only`, or `xfx ask --bash-only "..."`, offers the model the terminal
and no other tool. The permissions stay the same.

## What it does not do

These are not in xfx. There is no hidden switch for them, and a command for one
of them gives an error:

- subagents, an ACP server, web tools, hooks, an updater
- signing in to Vercel, ChatGPT, Claude or Grok. xfx has no direct connection to
  OpenAI, xAI or Anthropic: such a model comes from the Gateway or from llmux
- commands that you or the model can type into while they run
- an OS sandbox
- Windows

fx is larger. xfx follows its behavior where it has the same feature, and does
not claim to be complete. [`docs/parity.md`](docs/parity.md) lists the features of
fx with their state in xfx. Installing xfx does not touch fx: the command is
`xfx`, the settings are in `~/.xfx`, and a project's file is `.xfx.json`.

## What stays the same from 1.0

Versions follow [Semantic Versioning](https://semver.org/spec/v2.0.0.html). Until
2.0:

- xfx reads the session logs and the settings that an earlier version wrote
- the JSON events and their fields keep their meaning. New ones can be added, so
  ignore what you do not know
- the exit codes keep their meaning

Not promised: the look of the screen, the words of a message, the plain text
output, and the Rust crate as a library. An older xfx may refuse a session that a
newer one continued. A version number says nothing about how close xfx is to fx.

## Connect a model

xfx uses one provider at a time. `xfx setup gateway` and `xfx setup llmux`
change it and save the choice.

### Vercel AI Gateway

This is the default. xfx reads the key from the environment: `VERCEL_OIDC_TOKEN`
when it is set and not blank, else `AI_GATEWAY_API_KEY`. Vercel's page
[Authentication](https://vercel.com/docs/ai-gateway/authentication-and-byok) says
how to get one.

### llmux

```bash
xfx setup llmux            # or: xfx setup llmux --url http://127.0.0.1:3456
```

This looks for llmux at the address of the last setup, then at
`http://127.0.0.1:3456`, then at the port in llmux's own settings. It records the
address only when llmux answers there with its list of models. It sends no prompt,
so it costs nothing. When you had not chosen a model, it takes the first one on
the list, often a Claude model, and prints its name. To take another, type
`/model <name>` in xfx, or set `XFX_MODEL` for one run.

The models are the ones that llmux offers, `gpt-` and `grok-` models among them.
Whether an account answers xfx is up to its provider:

- **Claude.** Use an account with an Anthropic API key. Anthropic says that
  signing in with a Claude plan is for ordinary use of
  [Claude Code and Anthropic's other applications](https://code.claude.com/docs/en/legal-and-compliance).
- **Other subscriptions.** The terms of the provider decide, and they can change.

When an account refuses, xfx shows the provider's answer. Choose another model
with `/model`.

xfx sends llmux no key, and does not read or pass on a key of llmux's. That is
safe only while the request stays on this computer, so xfx makes sure that it does:

- the address must be `127.0.0.1` or `[::1]`, with a port and without a path
- another computer is refused, with `https` too
- a proxy in `HTTP_PROXY` or `ALL_PROXY` is not used for llmux

## Safety, in plain terms

Read this before you use full access in a repository you care about.

| Mode | Files | Commands |
|---|---|---|
| `ask` | It asks before every change. | It asks before every command. |
| `auto`, the default | It changes files in your folder without asking, except the [files that decide what runs later](#files-that-auto-asks-about). | It runs commands that only report something. It asks about the rest. |
| full access | It changes any file your account can change, except those [below](#what-holds-in-every-mode). | It runs every command. |

Reading asks nothing in any mode, unless one of your rules says so.

**Choosing the mode.** `/permissions` and Shift+Tab change it and save it.
`XFX_PERMISSION_MODE` sets it for one start, as in
`XFX_PERMISSION_MODE=ask xfx`. `xfx ask` and `xfx goal` take `--auto` and
`--full-access` for one run. `--yolo` is another name for `--full-access`, and
settings, JSON output and one warning call this mode `yolo`.

**There is no sandbox.** `xfx status` says `sandbox=none`, because that is true.
The mode decides what xfx starts. It cannot limit what a started program does: a
command runs with your rights and your network. It gets `PATH` and `HOME` from
your environment and nothing else of yours, so the Gateway key is not in it. A
known read-only command runs without a shell. Any other runs in `/bin/bash`, or in
`/bin/sh` where there is no Bash.

**With nobody to ask, xfx refuses.** That is so in a pipe, in CI, and with
`--json` even on a terminal, unless the run is in `ask` mode. `xfx ask` still
exits 0 when the model finished its answer after a refusal.

### What auto does by itself

After your own rules, `auto` does three things without asking:

- it reads
- it writes files in your folder, once it has checked where the path leads
- it runs commands from a short list that report something. The list has nothing
  that builds or runs your project's code, no `&&`, and no package manager's
  build or test command

It asks about everything else, with a line that says why. No other model checks a
command, so read what you approve.

A folder you add with `--add-dir` or `/workspace add` counts as your folder:
`auto` writes there too. In `ask` and `auto` the file tools cannot leave these
folders. In full access they open any path.

### Files that auto asks about

`auto` asks before it changes a file that decides what runs later, in any folder:

- the startup files of zsh, Bash and fish, such as `.zshrc` and `.zshenv`
- everything in `.ssh`
- launch agents on macOS, systemd user units and autostart entries on Linux
- `~/.gitconfig`, `~/.config/git`, and every file they include
- the startup files of vim, neovim, emacs and tmux
- `~/.aws/config`, `~/.kube/config`, and the settings of Claude Code

It knows them in any upper and lower case, and through a link. When it cannot
finish looking for such links, it asks.

It does not ask about your project's own files, although some of them run later
too: a `Makefile`, a test, a CI workflow, `AGENTS.md`.

### What holds in every mode

Full access has these limits too:

- **The file tools never write in `.git` or `.xfx`**, except for three files in
  `~/.xfx`, which are in the next point. What is in there decides what later
  commands run.
- **A change to xfx's own control files asks you every time.** These are
  `settings.json`, `mcp.json` and `AGENTS.md` in `~/.xfx`, what a saved session
  was allowed, and any `.xfx.json` and `.mcp.json`, by whatever name or link the
  path reaches them. No rule and no "always" answers for you. With nobody to ask,
  the change is refused. An MCP call that names one of these files asks too.
- **A rule of yours that denies a file** holds for the file tools.

**None of this holds for a command.** A command that runs can write every file
that you can, these included, and so can an MCP server. In full access, `xfx ask`
and `xfx goal` print a warning on every run. Use it where you can lose
everything, such as in a container.

### Your rules and your answers

In `ask` and `auto`, what you decided earlier comes before the mode:

- a rule that allows runs the call without a question
- a rule that denies refuses it
- a rule that asks makes `auto` ask too

`/allowlist` keeps rules in your settings. `/permissions remember` keeps one for a
saved session. A project cannot add a rule: `permission` in its `.xfx.json` is
ignored.

An answer of "always" allows one tool on one target, in this session and when you
resume it. The target is the full path of the file, or the exact command with its
folder and its shell. `xfx session <id>` lists these.

Only a line that you type after the question shows is an answer. A pasted line is
not.

### What is saved on your computer

- **The conversation, with everything the model read.** Every tool result, a
  file's content or a command's output, is written as it was to
  `~/.xfx/sessions/<id>/events.jsonl`. So are your prompts, the model's answers
  and, with llmux, its reasoning. The file is plaintext that only your account can
  read (`0600`). When the model reads a file with a password in it, the password
  is in that log until you delete the session's folder.
- **Not the Gateway key.** xfx does not save its own Gateway credential. It takes
  it from the environment and sends it to the Gateway only.
- **What you typed in the full-screen interface**: every line you sent, in
  `~/.xfx/history.jsonl`, and the text you have not sent. `Prompt history` in
  `/settings` stops the first. Lines that are there already stay until you delete
  the file.

`xfx ask --no-save` saves nothing for that run.

## Settings

A setting is taken from the last of these places that has it:

1. `.xfx.json` in the project
2. `~/.xfx/settings.json`
3. the entry of this folder in that file, `workspaces["<full path>"]`
4. the environment
5. a flag of the command

**A project can set one thing: `max_agent_steps`.** Everything else in its
`.xfx.json` is ignored, and `xfx doctor` says so. A repository is shared, so one
that you clone cannot choose your model, your permissions, or where your prompt
goes.

In xfx, `/settings`, `/model`, `/permissions`, `/theme` and the like write
`~/.xfx/settings.json` for you. These keys are the ones to know when you edit it
by hand:

| Key | What it sets |
|---|---|
| `provider` | `gateway` or `llmux`. `backend` is its older name. When one place has both, `provider` wins. |
| `models`, `model` | The model of each provider, and the model in use. `/model` keeps them the same. |
| `llmux_url` | The address of llmux. |
| `permission_mode` | `ask`, `auto` or `yolo` (full access). |
| `permission` | The rules that `/allowlist` writes. |
| `max_agent_steps` | The most model steps in one turn. `0`, the default, is no limit. |
| `skill_symlink_authorities` | Folders outside the project that a link in its skills may lead to. There are none by default, and none when the list cannot be read. |

| Variable | What it does |
|---|---|
| `AI_GATEWAY_API_KEY`, `VERCEL_OIDC_TOKEN` | The key for the Gateway. |
| `XFX_MODEL`, `XFX_PERMISSION_MODE`, `XFX_MAX_AGENT_STEPS` | Set the same as `model`, `permission_mode` and `max_agent_steps`. |
| `XFX_THEME` | A theme for one session. |
| `XFX_SOUND` | `off` stops the bell when a turn ends or needs you. It is on by default on macOS only. |
| `XFX_SKILL_SYMLINK_AUTHORITIES` | The same as the key, with `:` between the paths. |
| `XFX_TUI` | `0` makes a bare `xfx` open a plain line shell, which leaves the screen alone. A command that needs the full screen says so there. Use it, or `xfx ask`, where `TERM` is `dumb`. |
| `NO_COLOR` | Anything but an empty value turns off colors. |

xfx does not guess at a setting that it cannot read:

- when `~/.xfx/settings.json` is not valid JSON, xfx does not start, and
  `xfx doctor` names the file
- when the file breaks while xfx runs, every tool is refused, except in full
  access, because the file can hold a rule that denies
- when `provider` or `backend` has a value xfx does not know, every prompt is
  refused. Another choice could send it where you did not want it

## Files xfx writes

Everything is in `~/.xfx`, readable by your account only. Nothing is written until
it is needed. `xfx status` and `xfx doctor` write nothing.

| Path | What it is |
|---|---|
| `settings.json`, `mcp.json` | Your settings and your MCP servers. |
| `sessions/<id>/` | One session: its log, an unsent draft, attached pictures, remembered permissions. Delete the folder to delete the session. |
| `index.jsonl` | The list of sessions, with their titles. |
| `history.jsonl` | The lines you sent in the full-screen interface. |
| `drafts/` | Text you typed before a session began. |
| `skills/` | Skills you made or added with `/skills`. |
| `diagnostics/`, `last-tui-error.json` | The last crash, and the last screen error. |
| `usage-cache/` | What `/usage` read from the Gateway. |

You make `AGENTS.md` and `themes/` there yourself. In a project, xfx writes
`.mcp.json` when you use `/mcp add --project`, and otherwise only what the task
changes. `/trace` writes its report to `$TMPDIR`, or to `/tmp`.

## JSON output and exit codes

`xfx ask --json "..."` and `xfx goal --json "..."` print one JSON object per line:

```json
{"kind":"tool_start","call_id":"c1","tool":"write_file"}
{"kind":"tool_result","call_id":"c1","tool":"write_file","ok":true,"detail":"wrote new.txt (4 bytes)"}
{"kind":"assistant_delta","text":"done"}
{"kind":"final","output":"done"}
```

| `kind` | Fields | Meaning |
|---|---|---|
| `assistant_delta` | `text` | A piece of the answer. |
| `assistant_restarted` | `discarded` | The answer was cut and starts again. Drop this text. |
| `tool_start` | `call_id`, `tool` | A tool call starts. |
| `tool_result` | `call_id`, `tool`, `ok`, `detail` | The call ended. `ok` is `false` when it was refused or failed. |
| `tool_feedback` | `call_id`, `text` | What you wrote with your answer to a question. |
| `final` | `output`, `finish_reason` | The whole answer. `finish_reason` is there only as `length`: the answer hit the limit of the model. |
| `error` | `message` | The turn failed. |

The last line is one `final` or one `error`, unless you stopped xfx with a second
Ctrl+C. `status`, `doctor`, `sessions`, `session` and `setup` take `--json` too,
and print one object.

| Exit code | When |
|---|---|
| 0 | The command did its work. For `ask`, the model finished its answer. For `goal`, the goal is complete. |
| 1 | It failed, was stopped, or was used wrongly. For `goal`, the goal is not complete. For `doctor`, a check failed. |
| 130 | You pressed Ctrl+C a second time. |

## Install

Homebrew installs the newest release. `brew upgrade xfx` updates it.

```bash
brew install 2lab-ai/tap/xfx
```

xfx runs on macOS (Apple Silicon and Intel) and Linux (arm64 and x86_64). On
Linux it needs glibc: 2.39 or newer on arm64, as in Ubuntu 24.04 and Debian 13,
and 2.34 or newer on x86_64.

### Without Homebrew

Each [release](https://github.com/2lab-ai/xfx/releases/latest) has one archive for
each platform, with a checksum. Set these two for your computer: the tag is on the
release page, and the platform is `aarch64-apple-darwin`, `x86_64-apple-darwin`,
`aarch64-unknown-linux-gnu` or `x86_64-unknown-linux-gnu`.

```bash
tag=v1.0.0
platform=aarch64-apple-darwin

curl -LO "https://github.com/2lab-ai/xfx/releases/download/$tag/xfx-$platform.tar.gz"
curl -LO "https://github.com/2lab-ai/xfx/releases/download/$tag/xfx-$platform.tar.gz.sha256"
shasum -a 256 -c "xfx-$platform.tar.gz.sha256"
tar -xzf "xfx-$platform.tar.gz"
mkdir -p ~/.local/bin
install -m 0755 "xfx-$platform/xfx" ~/.local/bin/xfx
```

`~/.local/bin` must be on your `PATH`.

### Previews

A preview is a build between two releases. Both install the command `xfx`, so you
have one or the other. Remove the release first with `brew uninstall xfx`:

```bash
brew install 2lab-ai/tap/xfx-preview
```

When the tap is there already, `brew install xfx-preview` and
`brew upgrade xfx-preview` are enough. To go back, run
`brew uninstall xfx-preview` and install the release. Each preview is also a
[prerelease on GitHub](https://github.com/2lab-ai/xfx/releases) with one program
for each platform and a `SHA256SUMS` file.

`xfx --version` says which build you have: the version, then `release` or
`preview`, then the time in UTC and the commit. `xfx status --json` has
`release` or `preview` as `build_channel` and the commit as `build_revision`.

## Build

You need Rust 1.96 or newer.

```bash
git clone https://github.com/2lab-ai/xfx
cd xfx
cargo build --locked --release
./target/release/xfx --version
```

`./scripts/smoke.sh target/release/xfx` runs the built program from end to end on
a stand-in for the Gateway, without a key and without the network.
[`CONTRIBUTING.md`](CONTRIBUTING.md#the-gate) has the full list of checks that a
change must pass.

## Contributing

Start with [`CONTRIBUTING.md`](CONTRIBUTING.md). One rule is unusual:
**advertisement is a promise.** A name in `--help`, in `/help` or in a tool's
description must have a handler, a test and an `implemented` row in
[`docs/parity.md`](docs/parity.md), in the same change.

When this page and `docs/parity.md` disagree, `docs/parity.md` is right. When that
file and the code disagree, the code is right and both pages are wrong.

- [`docs/architecture.md`](docs/architecture.md): how a prompt moves through the code
- [`docs/parity-sweep.md`](docs/parity-sweep.md): how CI compares the screens with fx
- [`CHANGELOG.md`](CHANGELOG.md): what changed in each version
- [`UPSTREAM.md`](UPSTREAM.md): what comes from fx, and what xfx does differently on purpose

## License

xfx is Apache-2.0, Copyright 2026 2lab.ai. fx is Apache-2.0, Copyright 2025
Vercel, Inc. xfx is written from scratch after fx's behavior: no Zig source is
copied. The colors of four themes are fx's
([details](UPSTREAM.md#values-reused)). `LICENSE` and `NOTICE` are in every
release archive.
