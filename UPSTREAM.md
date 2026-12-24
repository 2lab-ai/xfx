# Upstream

xfx is an unofficial Rust port of [`vercel-labs/fx`](https://github.com/vercel-labs/fx).

| | |
|---|---|
| Upstream | `vercel-labs/fx` |
| Original pin | `580a0c5da9386317251968c09c1cee69e763487a` |
| Current parity target | fx v0.0.21, `1790ba8e60805e815050114481c3110f260ab7d0` |
| Reference archive | [fx-macos-aarch64.tar.gz](https://github.com/vercel-labs/fx/releases/download/v0.0.21/fx-macos-aarch64.tar.gz) · SHA-256 `a1f799cb78d43198de20aa1eca492fdbcc9a291dbfa24b2a183a2f80fa81d3eb` |
| Reference executable | `fx` · SHA-256 `1e1110a90e22f8314dd547f3178cb7bcd554682ed69fdc6ea89e45c8c2547760` |
| Upstream license | Apache-2.0, Copyright 2025 Vercel, Inc. |
| xfx license | Apache-2.0, Copyright 2026 2lab.ai |
| Relationship | Independent reimplementation. No Zig source is copied; four themes' colour values are ([below](#values-reused)). |

xfx is not affiliated with or endorsed by Vercel. Every behavioral claim below
cites a file and line at the original pin. When a claim here disagrees with the
code, the code wins and this file is wrong.

## Why the name is `xfx`

The executable is `xfx`, the profile home is `~/.xfx`, and the project file is
`.xfx.json`. Upstream uses `fx`, `~/.fx`, and `.fx.json`
(`src/core/config/config_runtime.zig:341`). The names are deliberately distinct
so that installing xfx cannot shadow the upstream binary, cannot read or corrupt
an upstream profile, and cannot be mistaken for the official product. Environment
overrides follow the same rule: `XFX_MODEL`, `XFX_PERMISSION_MODE`, and
`XFX_MAX_AGENT_STEPS` rather than the upstream `FX_` prefix.

Credential variables are the exception. `VERCEL_OIDC_TOKEN` and
`AI_GATEWAY_API_KEY` name a Vercel service, not the fx product, so renaming them
would break the integration rather than disambiguate it.

## Upstream has moved since the original pin

This file's citations are read at the original pin,
`580a0c5da9386317251968c09c1cee69e763487a`. `docs/parity.md` has moved on: it
records behavior measured against fx v0.0.21 (`1790ba8e`), and a row or a
citation written against an earlier pin -- v0.0.20, v0.0.16 (`481104fd`),
`c1db9191` (fx 0.0.13) or the original one -- names it.

Of what upstream added after the original pin, xfx 1.0 has workspace skills
(under `.xfx/skills`), provider switching inside a session (`/provider`), goals,
themes and MCP servers. It does not have Codex or Grok subscription OAuth,
ACP or the WASM SDK, and `docs/parity.md` records each of those as absent.

The 1.0 sweep measures xfx against v0.0.21. Its [ledger](scripts/fxcap/parity-ledger.toml)
keeps earlier measurements and their pins, v0.0.20's with them. No earlier
divergence carries over to this release. fx v0.0.21 removed `/sandbox` and
`/hook`, reads skills only from `.fx/skills` and `.agents/skills`, and keeps an
unsent draft. The [receipt](.prd/v1/receipts/repin-v0.0.21/README.md) has the
hashes, the inventory change and what the comparison dropped.

## Values reused

The colours of the four themes xfx ships -- `geist`, `breadbin`, `dotmatrix`
and `beige` -- are fx v0.0.21's, from `src/core/shared/themes/<name>-dark.json`
and `<name>-light.json` at `1790ba8e60805e815050114481c3110f260ab7d0`, and so
are the one line each is described by and the slot names a theme file uses.

| | |
|---|---|
| License of those files | Apache-2.0, Copyright 2025 Vercel, Inc.: fx's `LICENSE` covers the repository, and neither the files nor `THIRD_PARTY_NOTICES` name another for them |
| What is reused | Colour values, as data. A theme picked by name has to look the same in both |
| Where | [`src/tui/theme_colours.rs`](src/tui/theme_colours.rs), a table of xfx's own by slot; its code is xfx's |
| Origin fx gives | `geist` is made of the Geist palette's published tokens (`scripts/themes/audit.py`) |

The indices of fx's own theme (`src/tui/theme.rs`) are xterm palette numbers
measured from fx's output, as before.

## Behavior taken from upstream

| xfx behavior | Upstream evidence |
|---|---|
| Command grammar shape and the `unknown` outcome | `src/core/cli/cli_surface.zig:58-84`, `:441-517` |
| Exit code 1 for a usage rejection, diagnostics on stderr | `tests/e2e/cli.test.ts:404-412` |
| Settings merge order: project, profile global, exact workspace, environment | `src/core/config/config_runtime.zig:341-455` |
| A later layer overrides only the keys it sets | `src/core/config/config_runtime.zig:1532-1545` |
| Profile-only keys in the project file are ignored with a diagnostic | `src/core/config/config_runtime.zig:548-593` |
| Exact-workspace settings under `workspaces["<root>"]` | `src/core/config/config_runtime.zig:405-443` |
| A blank environment override does not displace a configured value | `src/core/config/config_runtime.zig:449-453` |
| 64 KiB settings size ceiling | `src/core/config/config_runtime.zig:17` |
| Default permission mode `auto` | `src/core/config/config_runtime.zig:18`, `tests/e2e/cli.test.ts:786-806` |
| Default model `zai/glm-5.2` | `src/builtins/gateway.zig:40` |
| `0` means an unbounded agent step limit | `src/core/config/agent_steps.zig:3-31` |
| Credential precedence and source labels | `tests/e2e/cli.test.ts:686-717`, `src/core/shared/types.zig:90-96` |
| `status` fields and JSON shape | `src/core/output/output_contracts.zig:410-446`, `:489-540` |
| `doctor` aggregate counts and `{name,status,detail}` checks | `src/core/output/output_contracts.zig:1209-1285` |
| `doctor` check names `workspace`, `config`, `auth`, `startup` | `src/core/cli/doctor_runtime.zig:90`, `:156-179`, `:207-214`, `:237` |
| `startup` detail format `resolved model=..., permission_mode=..., agent_step_limit=N` | `src/core/cli/doctor_runtime.zig:231-237`, `tests/e2e/cli.test.ts:808-848` |
| `config` warning text when no settings file exists | `src/core/cli/doctor_runtime.zig:174` |
| `status` and `doctor` succeed without credentials and do not mutate an empty home | `tests/e2e/cli.test.ts:551-586` |
| A bare invocation starts the interactive shell | `src/core/cli/cli_surface.zig:443` |
| Refusing to open a shell without a terminal, exit 1 | `src/core/app/app_entry_runtime.zig:224` |
| The shell's `/clear` clears the transcript rather than the conversation | `src/core/app/app_input_runtime.zig:2718` |
| `/new` starts a fresh session; `/model` takes an id; `/version`; `/quit` | `src/builtins/commands.zig:415-457` |
| An unrecognized slash command is one refusal that points at `/help` | `src/core/app/app_commands.zig:1754-1761` |
| Snapshots print the credential source label, never the secret | `tests/e2e/cli.test.ts:625-640`, `:698-716` |
| 12-character abbreviated build revision | `tests/e2e/cli.test.ts:729` |

## Deliberate deviations

Each of these is a decision, not an omission.

1. **The step limit of an unwatched goal.** xfx compiles in `0`, unbounded, as
   upstream does (`src/core/config/agent_steps.zig:3`). Goals are xfx's own, and
   one that runs from the command line, where nobody watches it, stops after 200
   steps unless `max_agent_steps` or `XFX_MAX_AGENT_STEPS` says otherwise, `0`
   included.
2. **`sandbox` is always `none`.** Upstream reports `os` on macOS
   (`tests/e2e/cli.test.ts:572`). xfx does not confine commands in v0.1, so
   reporting a sandbox it does not have would be the most dangerous possible
   lie. `ask`/`auto` are a policy boundary, not confinement.
3. **No `update_channel` field.** Upstream reports one
   (`src/core/output/output_contracts.zig:497-499`). xfx has no updater, and an
   update channel with nothing to deliver implies a command that does not exist.
   `build_channel` is retained, and it says where a binary came from rather than
   what will be delivered to it: the compile profile, `debug` or `release`,
   unless the build declared `preview` -- the one channel that is not a profile,
   because a published prerelease compiles with the release profile and must not
   read as a tagged release. A declared channel that is neither is rejected at
   compile time rather than stamped (`src/build_meta.rs`).
4. **The missing-credential help names only environment variables.** Upstream
   points at `fx login` and `fx setup` (`tests/e2e/cli.test.ts:39-40`). xfx
   defers both, so naming them would advertise absent commands.
5. **`auth_refreshable` is always `false`.** xfx has no refreshable credential
   source, because OAuth login is deferred.
6. **The shell is line-oriented, not a TUI.** Upstream's interactive product is
   a full terminal application with a composer, a status line, a slash-command
   menu, and five classes of owner that may take the alternate screen
   (`AGENTS.md:265-278`, `src/ui/shell_runtime.zig`). xfx's shell appends lines
   to the terminal it was given: it uses the kernel's own canonical mode, never
   takes the alternate screen, and leaves the line discipline byte-identical. It
   sets two things and puts both back: line editing off for the instant in which
   it drops what waits before a question, and paste marks while a turn runs, as
   `fx ask` does (`src/core/cli/decision_line.zig@v0.0.21`). The cost is real and is recorded as the deferred
   `prompt history` row -- no recall, no arrow-key editing, no completion menu.
   The benefit is that scrollback survives, output is pipeable in the parts that
   are meant to be, and there is little to restore on an exit.
7. **The shell owns six slash commands, not forty.** Upstream registers about
   forty (`src/builtins/commands.zig:414-457`). xfx answers `/help`, `/new`,
   `/clear`, `/model`, `/version`, and `/quit`, and refuses everything else by
   name. `/exit` is not aliased to `/quit`, because a seventh accepted spelling
   is a seventh promise.
8. **Settings surface is a small subset.** Upstream's `Settings` carries ~35
   keys (`src/core/config/config_runtime.zig:68-129`). xfx implements five --
   `model`, `permission_mode`, `max_agent_steps`, and the two the llmux backend
   added, `backend` and `llmux_url` -- which are the keys its runtime actually
   consumes. An unread key is not configuration; it is decoration.
9. **The default permission mode asks you, where upstream asks a model.**
   Upstream's `auto` runs routine work such as edits and tests directly and
   sends the rest to a reviewing model (`README.md:33@v0.0.21`). xfx has no
   reviewer and no sandbox. Its `auto` runs by itself only reads, bounded
   workspace writes and a grammar of reporting commands that cannot compile or
   run project code, and puts the rest to the person, tests included, with the
   question of `ask` and why it asks -- as upstream does when its review gives
   no decision (`promptUnavailableReview`, `tool_admission.zig:1484@v0.0.21`).
   With nobody to ask it refuses.
10. **The version line names the build.** Upstream's `--version` and `-v`
    print the bare version with no program name (`tests/e2e/cli.test.ts:441-452`)
    and its welcome line says `v<version>`. xfx says llmux's line everywhere it
    names itself -- `xfx 0.2.0 (preview 2026-11-10-0019-ec40c7ad2e50)`: the
    version, the channel, and the build's id, the UTC minute and the commit --
    because the user asked for it on 2026-11-10: a local build that says only
    its version cannot be told from another. `docs/parity.md`'s `version text`
    row has the surfaces and the rules.

## Scope

`docs/parity.md` is the authoritative row-by-row account of what is implemented,
partial, and deferred. `scripts/check-no-stubs.sh` reconciles it against the
source in both directions -- an advertised surface with no `implemented` row and
an `implemented` row with no surface both fail the build -- and
`tests/parity.rs` runs the same reconciliation against the running binary.

xfx does not claim parity with `fx` and will not encode closeness to it in a
version number.
