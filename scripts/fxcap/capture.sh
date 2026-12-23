#!/usr/bin/env bash
# Captures one scenario on fx or xfx, the same way for both, so a parity row
# closes on a pair of screens rather than on a description of one.
#
# usage: scripts/fxcap/capture.sh <fx|xfx> <scenario> <rows>x<cols> [out-dir]
#
#   FX_BIN     the reference fx binary (required for `fx`), e.g. v0.0.21
#   XFX_BIN    the xfx binary (default: target/debug/xfx in this checkout)
#   FXCAP_RUN  the run directory's name under TMPDIR, `fxcap.` and six digits
#              (default: six random ones); the sweep gives a unit's two runs
#              one (make_run, below)
#
# The macOS capture runner requires /usr/bin/sandbox-exec. Both binaries
# and their children may reach only localhost over IP, including on relaunch.
# Each run gets its own tmux server on its own socket (never the user's), its
# own empty HOME, a fake key, and a loopback fake gateway (fakegw.ts) fed the
# scenario's turns. A scenario is a file in scenarios/, one command per line:
#
#   gateway <turns.json>   turns for the fake gateway (default: none)
#   env <K=V>...           extra environment for the binary
#   seed <settings.json>   copied to the binary's own profile before launch,
#                          owner-only: ~/.fx/settings.json for fx,
#                          ~/.xfx/settings.json for xfx
#   homefile <path> <file> copies scenarios/<file> to HOME/<path> before
#                          launch, owner-only (the file 0600, every directory
#                          made for it 0700) -- a saved sign-in, say
#                          (`.fx/chatgpt-auth.json`); <path> is relative and
#                          has no `..`
#   themefile <name> <file>
#                          copies scenarios/<file> into the binary's own
#                          profile's theme folder before launch, owner-only
#                          as `homefile` is: ~/.fx/themes/<name> for fx,
#                          ~/.xfx/themes/<name> for xfx -- a user theme, which
#                          each product reads from its own profile (fx
#                          src/core/themes/catalog.zig:107@1da8221ca); <name>
#                          is a plain file name: no `/`, not `.` or `..`
#
# `@PORT@` in a seeded file (including `themefile`) and in
# an `env` value is the fake gateway's port, written in once it listens: the
# same port also answers as a llmux daemon and as a Codex endpoint (fakegw.ts),
# so a profile can name `"llmux_url":"http://127.0.0.1:@PORT@"` and a provider
# switch reaches it. `@HOME@` there is the run's HOME, and `@MCPPORT@` the
# port of the run's HTTP MCP server (`mcphttp`; a scenario that names it
# without one is refused). `@SCENARIOS@` is the scenario directory this run
# reads, as an absolute path, and `@BUN@` the absolute path of the `bun` that
# runs fakegw.ts: a stdio MCP server the scenario keeps beside it,
# `"command":"@BUN@","args":["@SCENARIOS@/p5-mcp-stdio.ts"]`, starts
# on any checkout (the binary's PATH is /usr/bin:/bin, which has no bun). A run
# whose scenario names either, and whose path has a character outside
# `A-Za-z0-9._/+-`, is refused: such a path cannot be written into JSON, a
# shell word and a typed line as itself (and a scenario that names neither
# runs whatever its path). All five are also written into every file a `work`
# or `dir` line copies (a regular text file inside the run: one with no NUL;
# a link is left a link, and nothing is written through one), and into the
# text of a `type`, `paste` or `relaunch` line when it runs, so
# `type /mcp add two -- @BUN@ @SCENARIOS@/p5-mcp-stdio.ts` names the
# fixture on this machine.
#   models <catalog.json>  what the fake gateway answers for
#                          GET /coding-agent/v1/models (default: one model)
#   modelsdown             that path answers 503 from the launch on, until a
#                          `modelsup` line (or for the whole run, without
#                          one): a catalog the launch could not read
#   modelsup               from this line on, that path answers again -- a
#                          catalog back at a point in the scenario rather than
#                          a moment on the gateway's clock, which each binary's
#                          launch reaches at a different time (FLAKE-MODELSDOWN,
#                          registry #19; the old `modelsdown <ms>` is refused)
#   modelsdelay <ms>       a catalog that path serves answers <ms> after it
#                          is asked (a `modelsdown` 503 answers at once), so a
#                          read can still be on its way when the model asks
#                          its question; with it (`0` too) the gateway log's
#                          catalog lines say when, in ms since it started
#   modelspad <bytes> <head|tail>
#                          that path's catalog padded with spaces, before or
#                          after it, to exactly <bytes> (64 MiB at most): JSON
#                          either way -- past a client's cap, or a body whose
#                          first bytes still read as the catalog
#   modelsstall <ms>       that path sends its head and half its body, and the
#                          rest <ms> later (120000 at most): a read stalled
#                          mid-body, past a client's deadline or not
#   models2 <catalog.json> from this line on, that path answers
#                          <catalog.json> instead -- an ask answered after the
#                          line (after any `modelsdelay`) gets it: a model
#                          released while the binary runs, at a point in the
#                          scenario rather than a moment on the gateway's
#                          clock (fakegw logs each ask that got it as
#                          `-> second catalog`)
#   credits <credits.json> what it answers for GET /coding-agent/v1/credits
#                          (default: 404 `not found`)
#   titled <title.json>    what it answers a session-title request with
#                          ({chunks, delayMs, status, body}; default: a
#                          stream with no text, so no title is generated)
#   nomodel                launch without FX_MODEL / XFX_MODEL, so the model
#                          comes from the profile and no process override
#                          shadows what a command saves there
#   unsendable             the chat address is one no request can leave for
#                          (`http://[::1`), for the whole run: a prompt fails
#                          before it is sent, which fx v0.0.21 says as `Not
#                          sent: ...` and asks what to do with
#   work <dir>             a directory under scenarios/ copied into the
#                          workspace before launch
#   githead <branch>       makes the workspace a checkout on <branch>: a
#                          `.git/HEAD` naming it, and nothing else
#   dir <name> [<from>]    a directory beside the workspace, <run>/<name>, made
#                          before launch -- empty, or a copy of scenarios/<from>
#                          -- so `/workspace add ../<name>` names a directory
#                          inside the run and nowhere else (a plain name: no
#                          `/`, not `.` or `..`)
#   sparsepng <name> <bytes>
#                          a file of <bytes> in the workspace that begins with
#                          the PNG signature and is a hole after it -- an image
#                          over a size limit, without one in the repository
#   pnghdr <name> <width> <height>
#                          a PNG signature and an IHDR declaring <width> x
#                          <height> and nothing else, in the workspace -- an
#                          image over a pixel limit, as fx's own tests make one
#   wait <seconds>
#   held                   waits until the fake gateway holds a stream (a
#                          turn's `holdAt`, fakegw.ts) -- the next hold this
#                          run has not waited for -- up to 30 s, and fails the
#                          run (exit 1) if none comes: a point in the stream,
#                          not a moment on the clock, so a snap after it reads
#                          the same events on fx and xfx whatever the load
#   release                lets a held stream go on, the holds in the order
#                          they were made: a line in the file fakegw.ts reads
#                          as FAKEGW_RELEASE
#   until shown <text>     waits until <text> is on the pane's screen (`shown`)
#   until gone <text>      or is not (`gone`) -- the screen a `snap` writes,
#                          as plain text, <text> matched as it is on one row
#                          -- for 30 s of elapsed time, and fails the run
#                          (exit 1), with the screen it last read, if it never
#                          is: a state of the screen, not a moment on the
#                          clock, so a snap after it does not race a row the
#                          binary takes away on a timer of its own (the
#                          full-access warning's 4 s; capfile.py TIMERS lists
#                          them, and refuses a snap inside one's window that
#                          no `until` precedes). Prints how long it waited and
#                          how long since the binary was up ("since launch":
#                          its first frame, at launch or at the last
#                          `relaunch`, below) -- and, for a `gone` whose text
#                          no `until` has seen on the screen since that
#                          launch, `never seen`: nothing showed it came and
#                          went.
#   absent <text>          fails the run (exit 1), with the screen, if <text>
#                          is on the pane's screen now: a row that must not
#                          be there at all (the exit hint after a Ctrl-C a
#                          question answers), checked at a moment rather
#                          than waited away
#   expect <label> <text>  fails the run (exit 1) unless the snap <label>
#                          this run already wrote holds <text> on one of its
#                          rows: the frame itself shows the row the snap is
#                          for, not only a look taken before it. A `snapfull`
#                          label is <label>.full. A frame of that name an
#                          earlier run left in the out directory is not read.
#   settingsmark           remember the digest of the active profile's
#                          settings.json, which must exist
#   settingsunchanged      fail if it went away or changed since settingsmark
#                          (history.jsonl records even refused commands)
#   expectrow <label> <text>
#                          `expect`, but one of the snap's rows must be
#                          <text> whole, its trailing blanks aside: a row that
#                          only holds <text> (`✗ usage: /settings [...]` for
#                          `✗ usage: /settings`) fails the run
#   type <text>            literal keys
#   paste <text>           a bracketed paste (printf %b escapes)
#   pastex <bytes>         a bracketed paste of <bytes> `x`s, through a file in
#                          the run directory -- a paste too large for a
#                          command line, such as one past the prompt's budget
#   key <tmux key>...      named keys (Enter, Escape, C-c, Down, ...)
#   snap <label>           writes <bin>-<scenario>-<size>-<label>.{txt,ansi}
#   snapfull <label>       the same, with the whole tmux history (.full.*)
#   title <label>          writes the pane's window title (OSC 2) to
#                          <bin>-<scenario>-<size>-<label>.title
#   cursor <label>         writes where the terminal's cursor is, `x,y` from
#                          the pane's top left, to
#                          <bin>-<scenario>-<size>-<label>.cursor
#   keep                   keeps the pane after the program exits, so a title
#                          or a screen can still be read once it has
#   nodraw                 the binary draws nothing until it reads input (a
#                          stub: /bin/cat), so the run does not wait for its
#                          first frame (below), at launch or at a `relaunch`
#   gwlog                  the gateway log and every request body it received
#   workls <label>         the workspace's files after the run
#   home <label>           every file under the run's HOME, as it stands now,
#                          to <bin>-<scenario>-<size>-<label>.files: the path
#                          relative to HOME, its size, and its bytes (locks
#                          and logs by size only) -- what a settings write
#                          left
#   clip <label>           moves the bytes the fake pbcopy was last fed to
#                          <bin>-<scenario>-<size>-<label>.clip, or says that
#                          nothing was copied since the last clip
#   clipfail on|off        makes the fake pbcopy read its input and exit 1,
#                          and the fake osascript exit 1
#   clipfile <label>       moves the paths the fake osascript was handed as its
#                          last argument -- a file copy, `/trace`'s -- to
#                          <bin>-<scenario>-<size>-<label>.clipfile, or says
#                          none was
#   reports <label>        copies every `/trace` report the binary wrote into
#                          its own TMPDIR -- `*-trace-*.md` (fx v0.0.16, xfx)
#                          and `*-trace-*.jsonl` (fx v0.0.20,
#                          src/core/app/trace_report.zig:3936@1da8221ca; a
#                          `.jsonl.partial` is one still being written, and
#                          not read) -- to
#                          <bin>-<scenario>-<size>-<label>-<n>.<md|jsonl>,
#                          oldest first, and prints the mode each was written
#                          with
#   clipimage <file>|off   makes the fake osascript answer a clipboard-image
#                          read (`-e` with `POSIX file "<path>"` and
#                          `class PNGf`) by copying <file> (under scenarios/)
#                          to <path>, as the real clipboard would write its
#                          image; `off` (the default) writes nothing and exits
#                          0. Such a read is never kept for `clipfile`.
#   cliptext <file>|off    makes the fake pbpaste answer a clipboard text read
#                          (fx v0.0.20's Ctrl-V when the clipboard holds no
#                          image, src/core/hosts/native.zig:398@1da8221ca)
#                          with scenarios/<file>'s bytes, from a copy in the
#                          run; `off` (the default) answers nothing and exits
#                          0. The fake never reads the clipboard. While it is
#                          set the clipboard holds no image, so an image read
#                          exits 1, unless `clipimage` is set too; an empty
#                          file is a clipboard with neither.
#   relaunch [<args>...]   starts the binary again in the same pane, with the
#                          same HOME and environment and these arguments --
#                          after `keep` and an exit, so a second launch sees
#                          what the first one saved (`relaunch --resume
#                          last`)
#   reseed <settings.json> writes scenarios/<settings.json> over the binary's
#                          own profile now, `@PORT@` written in, owner-only,
#                          renamed into place as `rehomefile` is --
#                          between an exit and a `relaunch`, so the second
#                          launch reads a profile the first one did not leave
#   rmhome <path>          deletes HOME/<path> now (a relative path, no `..`)
#                          -- a saved sign-in, between an exit and a
#                          `relaunch`
#   homemode <mode> <path> sets the mode of the folder HOME/<path> to <mode>
#                          (three octal digits) now -- one a resume cannot read,
#                          between an exit and a `relaunch`; set it back
#                          before `home` lists the files
#   bells <label>          writes how many terminal bells the pane has rung so
#                          far (tmux's alert-bell hook, one line per bell; an
#                          OSC's BEL terminator is not one) and the clients
#                          attached to this server -- none, so no bell reaches
#                          any real terminal -- to
#                          <bin>-<scenario>-<size>-<label>.bells
#   wire <label>           copies every byte the binary has written to its
#                          terminal so far, exactly as written (tmux's
#                          pipe-pane, attached in the command that creates the
#                          pane), to <bin>-<scenario>-<size>-<label>.wire --
#                          what a screen capture cannot show: which writes a
#                          synchronized update brackets, and where a scroll
#                          lands among them
#   resize <rows>x<cols>   resizes the window now (tmux's resize-window, which
#                          sets the window's `window-size` to `manual`, so no
#                          client can size it back), and fails the run unless
#                          the pane is then that size; the kernel sends the
#                          terminal's foreground group SIGWINCH. A later
#                          `snap` keeps the launch size in its file name.
#   jobctl                 runs the binary under jobctl.pl, as a job-control
#                          shell runs a foreground job: in a process group of
#                          its own that owns the terminal, with a parent in its
#                          session. Without it the binary is the pane's session
#                          leader, its group is orphaned, and the kernel
#                          discards a stop signal: SIGTSTP (fx's own Ctrl-Z
#                          `raise` too) does not stop it. With it, SIGTSTP
#                          stops it and SIGCONT continues it.
#   signal <SIG>           sends SIGTSTP, SIGCONT, SIGTERM or SIGHUP (`SIG` may
#                          be left off) to the binary's own pid and nothing
#                          else: the pane's pid -- the binary, `exec`'d -- or,
#                          under `jobctl`, the pid its child wrote before it
#                          exec'd, checked to be that child of the pane's.
#                          Refused unless that pid's executable (lsof's `txt`)
#                          is the binary. Waits up to 3 s for the signal to
#                          show (stopped, running again, gone) and prints the
#                          pid's state, and the pane's dead status when it has
#                          one. Put `keep` first for SIGTERM/SIGHUP: without it
#                          the pane closes with the binary and so does the run.
#   rehomefile <path> <file>
#                          `homefile` now: writes scenarios/<file> over
#                          HOME/<path>, placeholders written in, owner-only
#                          (the file 0600, every directory made for it 0700;
#                          the file is renamed into place, and a <path> that
#                          is a link or a directory is refused), and prints
#                          the mode and size -- a settings file made malformed
#                          after launch; the same <path> rules as `homefile`
#   clock <ms>             pins fx's usage clock (FX_TEST_USAGE_CLOCK_FILE,
#                          vercel-labs/fx@481104fd src/core/app/usage_host.zig:
#                          20-22, :205-219) to <ms> since the epoch, through
#                          HOME/.fxcap-usage-clock (owner-only): with any
#                          `clock` line, fx is launched with that variable set
#                          and the file holding the first one's <ms>; each
#                          `clock` line writes its <ms> there when the script
#                          reaches it. fx's own e2e time is 1791819000000
#                          (2026-10-12 15:30 UTC, usage-fakes.ts:10). xfx is
#                          launched with XFX_E2E_USAGE_CLOCK_FILE naming the
#                          same file: xfx's usage clock (src/usage/clock.rs),
#                          which only a build with debug assertions reads --
#                          target/debug/xfx, the binary this script runs by
#                          default and the CI sweep builds -- and a release
#                          build ignores.
#   usage <usage.json>|off what the fake gateway answers fx v0.0.16's usage
#                          reads with (/v1/report, /ai-gateway/usage-report,
#                          the three /backend-api/wham paths, /billing,
#                          /settings; the file's shape is in fakegw.ts): the
#                          first `usage` line is in place before launch, and
#                          each one swaps it when the script reaches it; `off`
#                          (and no `usage` line at all) leaves those paths
#                          unknown, 404
#   mcphttp <mode>         starts the run's HTTP MCP server (mcphttp.ts) before
#                          launch, on a loopback port the OS picks, in <mode>
#                          -- `ready`, `methodnotfound`, `hang`, `fail`,
#                          `rpcerror`, or one of the p5-mcp-discover modes
#                          `modern`, `notimpl`, `old2024`, `malformed`,
#                          `hostile`, `ssehold`, `sseidless`, `ssestrid`,
#                          `ssefail`
#                          (mcphttp.ts says what each answers) -- and
#                          writes its port where `@MCPPORT@` is, so a
#                          `homefile .fx/mcp.json` naming
#                          `http://127.0.0.1:@MCPPORT@/mcp` reaches it; each
#                          `mcphttp` line sets the mode when the script reaches
#                          it (a held request answers in the new one). Its log
#                          is copied by `gwlog`, as
#                          <bin>-<scenario>-<size>-mcphttp.log, and its port
#                          written to <bin>-<scenario>-<size>-mcphttp.port.
#   sockets <label>        writes the binary's internet sockets (lsof -i on its
#                          pid) to <bin>-<scenario>-<size>-<label>.sockets, and
#                          fails the run loudly if one is connected to any
#                          address but 127.0.0.1 or ::1
#
# A scenario's first line runs once the binary is up, and so does the line
# after each `relaunch`: the run waits for the binary's first frame -- anything
# but blanks on the pane's screen -- looking every 0.05 s for 30 s of elapsed
# time, and fails the run (exit 1) if none comes. Both binaries make the
# terminal raw before they draw anything (xfx src/tui/mod.rs:220, fx
# src/core/app/app_lifecycle.zig:880@481104fd), and raw takes ISIG away, so a
# key after the first frame reaches the binary as a key; a Ctrl-C before it is
# SIGINT and ends it (a freshly copied binary's first frame came 2.13 s after
# its launch, and `interrupt`'s Ctrl-C at 2 s ended xfx so:
# .prd/tui-phase5/receipts/flake-hint4/r2/launch-probe.txt; the wait's own
# evidence is .prd/tui-phase5/receipts/launch-settle/). Under `keep`, a pane
# whose binary has already ended is a final state, and the scenario goes on
# to read it; without `keep`, a pane gone before its first frame fails the
# run. The wait prints one `up:` line. Where it returns is what `until` and
# `absent` count "since launch" from -- the moment the full-access warning's
# own clock starts (xfx src/tui/permissions.rs `observe`). `nodraw` skips it.
#
# fx plays its sound cues through `/usr/bin/afplay`, by absolute path, which
# the PATH shims below do not reach, and FX_SOUND=0 only sets the level at
# launch: a scenario that types `/sound on` (or moves the /settings sound row)
# turns it back on. So every fx run gets a TMPDIR of its own in which each
# chime's file name is already a directory: fx cannot write the chime there,
# rings the terminal bell instead (vercel-labs/fx@c1db9191
# src/core/notifications/sound.zig:40-62, :176-181), and the bell reaches no
# real terminal (no client is attached). The run checks afterwards that every
# one of those names is still a directory, and fails loudly if not. The names
# move with the pin: c1db919 and v0.0.16 write six `.m4a` cues and
# `fx-click.caf`, v0.0.20 all seven as `fx-<cue>.caf`, renamed into place
# over the name (src/core/notifications/sound.zig:30-33, :47-49, :90-95
# @1da8221ca), which a directory there refuses; so every cue is made a
# directory under both names. v0.0.21 writes the same seven.
#
# fx also upgrades itself: ten seconds after launch its auto-upgrade thread
# fetches the latest release from https://releases.fx.sh and copies it over its
# own executable (vercel-labs/fx@c1db9191 src/main.zig:727-733,
# src/core/upgrade/auto_upgrade.zig:344), unless FX_AUTO_UPGRADE=0 or the binary
# sits under a `/zig-out/bin/` path. A reference binary that upgrades itself is
# no longer the reference, and the run reaches the network. Every fx run is
# launched with FX_AUTO_UPGRADE=0, last in its environment so no scenario `env`
# can lift it, and the run fails loudly if the binary's bytes changed under it.
# Both checks run on every way out of a run that launched fx -- a refused verb,
# a failed `resize`, a `signal` that found no binary -- once the tmux server
# is gone, and a run that passes them says so in one `guards:` line.
# (2026-10-06 23:09 and 23:14: a research copy of this script, without the
# guard, let fx write /tmp/fx-toggle.m4a and /tmp/fx-bloom.m4a and play them.)
#
# Each binary gets a TMPDIR inside the run (fx `$run/fxtmp`, xfx
# `$run/xfxtmp`), so what either writes there -- `/trace`'s report -- stays in
# the run and is read out with `reports`. What fx v0.0.21 writes anew, the
# model list it keeps (~/.fx/model-catalog) and the unsent draft (draft.json in
# the session's folder), is under the run's HOME, and a launch and a turn open
# no other connection than v0.0.20's.
#
# Every file a run writes for the out directory -- a snap's .txt and .ansi, the
# gateway log and every request body, mcphttp's log and port, a wire log, a
# title, a cursor, a clipboard copy, a copied file's path, a report, the bells,
# the sockets, the workspace and HOME dumps -- is written first to the run's
# own stage, rewritten there by roots.py, and only then renamed into the out
# directory (`publish`). So nothing reads it before (`expect`, the sweep's
# comparison), a run killed halfway leaves no unrewritten file there, and a
# file roots.py refuses never reaches it: the run fails (exit 3). At the
# run's end everything it left there is read once more (`--check`).
#
# Every such file is named `<bin>-<scenario>-<rows>x<cols>-...` (a `/trace`
# report's copy `...-<label>-<n>.md`, a request body under `...-bodies/`).
# That name is reserved for captures: scripts/check-no-local-paths.sh reads
# any tracked file so named, or under a directory so named, as a binary's
# text, which no `local-path-ok` mark excuses. A capture renamed out of it is
# read by its kind alone (a report renamed to another `.md` is authored
# text, whose marks excuse their lines), and an authored file named into it
# is read as a capture.
#
#   work         $run/work, the binary's working directory
#   scratch      $run, the rest of the run: its HOME is <scratch___>/home,
#                its TMPDIR <scratch___>/fxtmp or <scratch___>/xfxtmp
#   scenarios    the scenario directory, resolved (what `@SCENARIOS@` is)
#   bun          the `bun` that runs fakegw.ts (what `@BUN@` is)
#   tmp          this script's own TMPDIR without its trailing slashes,
#                unless that is /tmp, /private/tmp or /var/tmp, which name
#                no one
#   home         this script's own HOME (the user's: no binary is given it)
#
# A root is written as a placeholder exactly as wide as it: its name between
# `<` and `>`, filled with `_` to the root's width (`<work_______>`), or, for
# a root narrower than its name, the name's letter (`/root` is `<h__>`); a
# root narrower than four columns refuses the file. The placeholder is written
# over the root's own characters, column for column, so a wrap or a colour
# change inside a root stays where it was and every column after it keeps its
# column. A root as given is `<name...>`; resolved, when that differs (macOS's
# /tmp and /var are links), `<name:real...>`, as wide as the resolved path: a
# binary that prints `$PWD` and its pair that prints `getcwd()` differ in the
# capture as they did on the screen. Its JSON-escaped, percent-encoded and
# `//`-collapsed spellings are the same root. roots.py finds a root in the
# text a reader sees: across a colour change (a picker bolds the letters a
# query matched, inside a path), across a row's end (a terminal's wrap at its
# margin, or a binary's own break behind a gutter), and inside an OSC 8
# link's target; it ends where no path-name character follows it in its row.
# Text that already reads like a placeholder gains a `!` first (`<work>` ->
# `<!work>`), so a placeholder is a root and nothing else. A root that
# survives -- in any spelling, where it ends whole, or the run directory's own
# name anywhere -- refuses the file. roots.py's docstring is the whole rule.
#
# fx's side and xfx's are rewritten by the same rule, so a pair compares as it
# did: the two runs of a sweep unit share one run directory (FXCAP_RUN), so
# each root is the same path on both. The binaries' own TMPDIRs are no roots:
# each is written as the run directory's placeholder and its own name,
# `<scratch___>/fxtmp` and `<scratch___>/xfxtmp`, so a row that names one is
# a column wider on xfx's side, as it was on the screen, and the ledger's
# `capture-tmpdir` reads fx's name as xfx's right after that placeholder.
#
# The rewrite comes after the binary laid out its frame, and keeps it: a path
# it wrapped or padded to its real width keeps that layout, column for column.
# The `roots:` line each run prints first gives each root's length on that
# run in bytes (`:real` too, where the resolved path is another). A
# placeholder is as wide as its root in columns (roots.py counts them as
# cells.py does): the same number for a root of ASCII characters, every root
# on the CI runners and on this machine; a root with a character past ASCII
# is wider in bytes than in columns.
#
# A line prefixed `fx: ` or `xfx: ` applies to that binary only. The two
# products name their tools and settings differently (fx's `shell` with
# `request.action: run` is xfx's `terminal` with `action: exec`,
# `FX_PERMISSION_MODE` is `XFX_PERMISSION_MODE`), so one keystroke script can
# drive both with a turns file and an environment of each's own.
set -euo pipefail

# The line, if it is for this binary, with its prefix taken off; nothing if it
# is for the other one.
for_this() {
  local which=$1 line=$2
  case $line in
    'fx: '*) [[ $which == fx ]] && printf '%s' "${line#fx: }" ;;
    'xfx: '*) [[ $which == xfx ]] && printf '%s' "${line#xfx: }" ;;
    *) printf '%s' "$line" ;;
  esac
  return 0
}

# Globals, not locals: the EXIT trap runs after main has returned. The guard_*
# three are set once fx's chime names are made, so a run that never launched fx
# is not checked for what it could not have done.
gateway='' sock='' mcphttp='' guard_run='' guard_bin='' guard_sha=''
# Every sound cue fx has (src/core/notifications/notification_contract.zig:
# 13-21@1da8221ca), each made a directory under both its names (above).
chimes='success error bloom press click release toggle'
# The record of the pane's process (pane_set): its kind -- `pid`, `gone`,
# `unknown`, or empty, no pane made -- pid, start time and why. It lives in
# this shell, out of the binary's reach, and cleanup decides from it alone;
# $pane_rec (main sets it) is a copy for the tests, never read back.
pane_kind='' pane_pid='' pane_start='' pane_why='' pane_rec=''
# The record of the process a relaunch replaced, until it is confirmed gone
# (kind empty then): cleanup waits for it as well.
old_kind='' old_pid='' old_start='' old_why=''
# The paths `@SCENARIOS@` and `@BUN@` stand for (main sets them), what
# `fill` and `fill_text` write for each, and the one line `fill_text` leaves
# its text in.
path_scenarios='' path_bun='' fill_scenarios='' fill_bun='' filled=''
# A path a placeholder can be written as: absolute, and every character one
# that sed, JSON, a shell word and a typed line all carry as itself.
writable='^/[A-Za-z0-9._/+-]+$'
# The run's roots as roots.py takes them, the stage every file of the run's
# is written to before the out directory sees it, roots.py itself, and what
# the exit's check reads (main sets them once the run directory exists).
root_args=() stage='' roots_py='' net_out='' net_prefix='' net_since=''

# Makes the run directory under $1, owner-only, and prints its path: the name
# FXCAP_RUN gives (`fxcap.` and six digits), refused if it is another shape or
# already there, or else `fxcap.` and six random digits, never one that
# exists. Digits, not mktemp's letters: a binary reads its path's letters --
# workspace-index's `@plan` matched the added `<run>/extra/notes/` through the
# whole path, so mktemp's letters decided whether that row was there at all
# (WORKSPACE-INDEX-AT-PLAN) -- and digits leave every run the same letters.
# The sweep gives a unit's two runs one FXCAP_RUN (sweep.py `run_unit`), so fx
# and xfx see the same path, byte for byte.
make_run() {
  local tmpdir=$1 name n try
  if [[ -n ${FXCAP_RUN:-} ]]; then
    [[ $FXCAP_RUN =~ ^fxcap\.[0-9]{6}$ ]] || { echo "FXCAP_RUN is \`fxcap.\` and six digits" >&2; return 1; }
    mkdir -m 700 "$tmpdir/$FXCAP_RUN" 2> /dev/null ||
      { echo "FXCAP_RUN names a run directory that is already there or cannot be made" >&2; return 1; }
    printf '%s\n' "$tmpdir/$FXCAP_RUN"
    return 0
  fi
  for (( try = 0; try < 100; try++ )); do
    n=$(od -An -N4 -tu4 /dev/urandom | tr -d ' \n')
    name=fxcap.$(printf '%06d' $(( n % 1000000 )))
    if mkdir -m 700 "$tmpdir/$name" 2> /dev/null; then
      printf '%s\n' "$tmpdir/$name"
      return 0
    fi
    # A name already there is tried again; any other failure (no TMPDIR, no
    # permission) ends here, as sweep.py's digit_dir does.
    [[ -e $tmpdir/$name || -L $tmpdir/$name ]] ||
      { echo "no run directory can be made under TMPDIR" >&2; return 1; }
  done
  echo "no run directory could be made under TMPDIR in 100 tries" >&2
  return 1
}

# Each root's length on this run, in bytes (the C locale's `${#}`), for a
# claim about a path's width: its placeholder is that many columns wide for
# an ASCII root, and no row moves where it stands.
roots_line() {
  local LC_ALL=C line='roots:' i root real
  for (( i = 0; i < ${#root_args[@]}; i++ )); do
    [[ ${root_args[i]} == --root ]] || continue
    root=${root_args[i + 1]%/}
    line+=" <${root_args[i + 2]}>=${#root}"
    # The resolved form, when it is another path: its own placeholder, its
    # own length (roots.py `rules_for`).
    real=$(realpath "$root" 2>/dev/null || true)
    [[ -z $real || $real == "$root" ]] || line+=" <${root_args[i + 2]}:real>=${#real}"
  done
  echo "$line bytes"
}

# Puts each staged file or directory, $stage/<name>, in the out directory as
# <dest> (its name the same): roots.py writes its roots as placeholders, and
# only then is it renamed into place. A file roots.py refuses -- a root that
# survived its rewrite, or one it cannot write (broken beside a space, or
# with too many runs of them) -- never reaches the out directory, and the run
# fails (exit 3). A directory already at <dest> (an earlier `gwlog`'s bodies) is
# moved aside into the stage first.
publish() {
  local dest staged
  for dest in "$@"; do
    staged=$stage/${dest##*/}
    python3 -I "$roots_py" "${root_args[@]}" -- "$staged" ||
      { echo "LOCAL-PATH GUARD: refusing to write ${dest##*/}: roots.py refused it (its line above says why: a path of this run that survived the rewrite, or a root it cannot write)" >&2; exit 3; }
  done
  for dest in "$@"; do
    staged=$stage/${dest##*/}
    if [[ -d $dest && ! -L $dest ]]; then
      mv "$dest" "$(mktemp -d "$stage/replaced.XXXXXX")/"
    fi
    mv -f "$staged" "$dest"
  done
}

# fx's sound and upgrade guards (above), every one checked and every breach
# named; the one line that says they held.
guards() {
  local chime ext breached=0
  # The chime names only: fx writes other files here too (`/trace`'s
  # fx-trace-*.md and fx-trace-*.jsonl), and those are not sound.
  for chime in $chimes; do
    for ext in m4a caf; do
      [[ -d $guard_run/fxtmp/fx-$chime.$ext ]] || { echo "SOUND GUARD BREACHED: fx wrote fx-$chime.$ext" >&2; breached=1; }
    done
  done
  [[ $(shasum -a 256 "$guard_bin" | cut -d' ' -f1) == "$guard_sha" ]] || { echo "UPGRADE GUARD BREACHED: $guard_bin changed during the run" >&2; breached=1; }
  (( breached == 0 )) || return 1
  echo "guards: $guard_bin sha256 ${guard_sha:0:12} unchanged; fx-{${chimes// /,}}.{m4a,caf} still directories"
}

# Sets the record (kind, pid, start, why), and writes its copy: into a file
# of mktemp's, renamed over the name, so nothing the binary left there -- a
# link, a FIFO -- is ever opened.
pane_set() {
  local t
  pane_kind=$1 pane_pid=$2 pane_start=$3 pane_why=$4
  [[ -n $pane_rec ]] && t=$(mktemp "$pane_rec.XXXXXX" 2> /dev/null) || return 0
  { printf '%s\n' "$@" > "$t" && mv -f "$t" "$pane_rec"; } 2> /dev/null || rm -f "$t"
}

# Records the process this script just started in its pane -- at launch and
# at each `relaunch`, never later: `pid`, the pid and its start time (`ps
# lstart`, which an exec keeps: the pane runs `sh`, `env`, then the binary in
# one process); `gone`, already; or `unknown` and why, when a look failed --
# which cleanup never reads as gone.
#
# tmux 3.8 prints no `#{pane_pid}` once the pane's pty is closed (format.c
# `format_cb_pane_pid`, `wp->fd != -1`, at tmux's 3.8 tag; 3.7b printed it),
# so a binary gone at once can leave no pid to read. Its exit is then tmux's
# own word: `#{pane_dead_status}` (or `_signal`) is set only once tmux has
# reaped that very process (server.c `server_child_exited`, which matches the
# pane's current `wp->pid`, sets PANE_STATUSREADY), and a respawn clears it
# before it forks the new process (spawn.c, PANE_STATUSREADY cleared, then
# `fdforkpty`), so no status outlives the process it is for. Neither yet --
# the pty closed, the reaping not done, or the process alive with its pty
# closed -- and it looks again: 20 looks, 0.05 s apart, 1 s of sleeps plus
# the looks' own time (a look that hangs is the sweep's per-run timeout's),
# then records `unknown`.
own_pane() {
  local sock=$1 pid='' exit='' out start i
  for (( i = 0; i < 20; i++ )); do
    out=$(tmux -f /dev/null -S "$sock" display-message -p -t cap '#{pane_pid}:#{pane_dead_status}#{pane_dead_signal}' 2>/dev/null) || break
    pid=${out%%:*} exit=${out#*:}
    [[ -z $pid && -z $exit ]] || break
    sleep 0.05
  done
  if [[ ! $pid =~ ^[0-9]+$ ]]; then
    if [[ -z $pid && -n $exit ]]; then
      pane_set gone '' '' "tmux reaped it ($exit)"
    else
      pane_set unknown '' '' 'the pane pid could not be read'
    fi
  elif ! kill -0 "$pid" 2>/dev/null; then
    pane_set gone "$pid" '' ''
  elif start=$(start_of "$pid") && [[ -n $start ]]; then
    pane_set pid "$pid" "$start" ''
  elif ! kill -0 "$pid" 2>/dev/null; then
    pane_set gone "$pid" '' ''
  else
    pane_set unknown "$pid" '' "pid $pid: its start time could not be read"
  fi
}

# A pid's start time as `ps` prints it, without the padding around it; a
# failure when `ps` fails.
start_of() {
  local out start=''
  out=$(ps -o lstart= -p "$1" 2>/dev/null) || return 1
  read -r start <<< "$out" || true
  printf '%s' "$start"
}

# The recorded process now: `there` (the pid runs with the recorded start
# time), `gone` (no process of ours has the pid, or its start time is
# another: the pid was reused), or `unknown` (a look failed). `kill -0` sends
# no signal; it fails only when no process has the pid or another user's
# does, and either way ours is gone. A pid and a start second are
# conservative evidence, not an exact identity: another process started in
# the same second under the same pid reads as `there`, and is waited for.
pane_state() {
  local pid=$1 start=$2 now
  kill -0 "$pid" 2>/dev/null || { echo gone; return 0; }
  if ! now=$(start_of "$pid") || [[ -z $now ]]; then echo unknown
  elif [[ $now == "$start" ]]; then echo there
  else echo gone; fi
}

# Once a pane's process is hung up -- by kill-server at the end, or by a
# relaunch's respawn-pane -- waits, 3 s at most, while the process recorded as
# kind $1, pid $2, start $3 (why $4) is there or a look cannot tell. Gone, or
# no pane was ever made (no kind), and it returns 0. A record that could not
# be made, or anything but gone at the end, and it says so -- $5 names the
# process, $6 when it was hung up -- and returns 1. It reads the record in
# this shell only, and sends no signal: ending that process is tmux's.
await_pane() {
  local kind=$1 pid=$2 start=$3 why=$4 what=$5 when=$6 i state=unknown
  case $kind in
    ''|gone) return 0 ;;
    pid) ;;
    *)
      echo "LIVE-WRITER GUARD: $what could not be recorded ($why); this run fails, so the sweep does not run another binary in its directory" >&2
      return 1 ;;
  esac
  for (( i = 0; i < 60; i++ )); do
    state=$(pane_state "$pid" "$start")
    if [[ $state == gone ]]; then
      echo "pane: ${what/#the process this run started in its pane/the process the run started} is gone ($i looks)"
      return 0
    fi
    sleep 0.05
  done
  echo "LIVE-WRITER GUARD: $what, pid $pid (started $start), is $([[ $state == there ]] && echo still running || echo 'in a state no look could read') 3 s after $when; this run fails, so the sweep does not run another binary in its directory" >&2
  return 1
}

cleanup() {
  local code=$?
  # kill-server hangs the pane's process up and returns at once, and a
  # binary still on its way out could write under $run after the run has
  # ended -- where a sweep unit's next run, under the same name (FXCAP_RUN),
  # keeps its HOME. So the run waits for it, and fails if it stays.
  if [[ -n $sock ]]; then
    tmux -f /dev/null -S "$sock" kill-server 2>/dev/null || true
    local gone=1
    await_pane "$old_kind" "$old_pid" "$old_start" "$old_why" "the relaunched pane's process" 'the relaunch replaced it' || gone=0
    await_pane "$pane_kind" "$pane_pid" "$pane_start" "$pane_why" \
      'the process this run started in its pane' 'its tmux server went' || gone=0
    if (( ! gone && code == 0 )); then code=4; fi
  fi
  [[ -z $gateway ]] || kill "$gateway" 2>/dev/null || true
  [[ -z $mcphttp ]] || kill "$mcphttp" 2>/dev/null || true
  if [[ -n $guard_run ]]; then guards || code=3; fi
  # Every file this run left in the out directory, read once more: one a
  # verb wrote past `publish` would hold the run's paths, and fails the run.
  if [[ -n $net_since ]]; then
    local left=()
    while IFS= read -r -d '' f; do left+=("$f"); done < <(find "$net_out" -type f -newer "$net_since" \( -name "$net_prefix*" -o -path "*/$net_prefix*-bodies/*" \) -print0 2>/dev/null)
    if (( ${#left[@]} )) && ! python3 -I "$roots_py" "${root_args[@]}" --check -- "${left[@]}"; then
      echo "LOCAL-PATH GUARD: a file this run left in the out directory holds one of its paths" >&2
      code=3
    fi
  fi
  exit "$code"
}

# `@PORT@`, `@HOME@`, `@MCPPORT@`, `@SCENARIOS@` and `@BUN@`, written in: stdin
# to stdout.
fill() {
  local port=$1 home=$2 mcpport=$3
  sed -e "s/@PORT@/$port/g" -e "s#@HOME@#$home#g" -e "s/@MCPPORT@/$mcpport/g" \
    -e "s#@SCENARIOS@#$fill_scenarios#g" -e "s#@BUN@#$fill_bun#g"
}

# The same five in one line of a scenario's own text (`type`, `paste`,
# `relaunch`), left in `filled`: no subshell, so a trailing space stays.
fill_text() {
  local port=$1 home=$2 mcpport=$3
  filled=${4//@PORT@/$port}
  filled=${filled//@HOME@/$home}
  filled=${filled//@MCPPORT@/$mcpport}
  filled=${filled//@SCENARIOS@/$fill_scenarios}
  filled=${filled//@BUN@/$fill_bun}
}

# Refuses a path `@SCENARIOS@` or `@BUN@` would be written as, unless it is
# `writable`.
writable_path() {
  local name=$1 value=$2
  [[ $value =~ $writable ]] && return 0
  echo "@$name@ would be written as '$value': a placeholder is an absolute path of A-Za-z0-9._/+- only" >&2
  exit 2
}

# Refuses a file that names a placeholder this run cannot write in:
# `@MCPPORT@` with no HTTP MCP server, `@SCENARIOS@` or `@BUN@` whose path
# writable_path refuses.
can_fill() {
  local mcpport=$1 file
  shift
  for file in "$@"; do
    if [[ -z $mcpport ]] && grep -q '@MCPPORT@' "$file" 2>/dev/null; then
      echo "$file names @MCPPORT@, and the scenario starts no mcphttp server" >&2
      exit 2
    fi
    if grep -q '@SCENARIOS@' "$file" 2>/dev/null; then writable_path SCENARIOS "$path_scenarios"; fi
    if grep -q '@BUN@' "$file" 2>/dev/null; then writable_path BUN "$path_bun"; fi
  done
  return 0
}

# The binary's own pid, or a failure that says why not: the pane's pid when
# the binary is `exec`'d into it, the pid jobctl.pl's child wrote under
# `jobctl` (that child of the pane's, and no other) -- and in either case one
# whose executable is the binary. Asked again for a moment, so a pid read
# between jobctl.pl's fork and its exec is not taken for an answer.
binary_pid() {
  local sock=$1 run=$2 jobctl=$3 want=$4 pane pid exe tries=0
  local lsof=/usr/sbin/lsof
  [[ -x $lsof ]] || lsof=lsof
  while :; do
    if [[ $(tmux -f /dev/null -S "$sock" display-message -p -t cap '#{pane_dead}') == 1 ]]; then
      echo "the binary is not running: its pane is dead" >&2
      return 1
    fi
    pane=$(tmux -f /dev/null -S "$sock" display-message -p -t cap '#{pane_pid}')
    pid=$pane exe=''
    if [[ -n $jobctl ]]; then
      pid=$(cat "$run/binpid" 2>/dev/null || true)
      [[ -n $pid && $(ps -o ppid= -p "$pid" 2>/dev/null | tr -d ' ') == "$pane" ]] || pid=''
    fi
    [[ -z $pid ]] || exe=$("$lsof" -nP -a -p "$pid" -d txt -Fn 2>/dev/null | sed -n 's/^n//p' | head -1)
    if [[ -n $pid && $exe == "$want" ]]; then
      echo "$pid"
      return 0
    fi
    if (( ++tries >= 20 )); then
      echo "no pid runs $want: pane ${pane:-?}, pid ${pid:-none}, executable ${exe:-none}" >&2
      return 1
    fi
    sleep 0.1
  done
}

# The seconds since a file was last written, to the hundredth. A moment is
# stamped with `: > <file>`, which forks nothing (bash 3.2 has no
# EPOCHREALTIME), so stamping the launch moves no scenario's timing.
since() {
  /usr/bin/perl -MTime::HiRes=stat,time -e 'printf "%.2f", time - (stat $ARGV[0])[9]' "$1"
}

# Waits until the binary just launched (or relaunched) is up: its first frame
# on the pane's screen, or, under `keep`, its pane dead. Fails the run (exit
# 1) if the pane is gone, if it is dead without `keep`, or if nothing is on
# the screen after 30 s of elapsed time. Then stamps `$run/launched`, the
# moment `until` and `absent` count from.
await_up() {
  local sock=$1 run=$2 keep=$3 began=$SECONDS looks=0 dead screen
  : > "$run/up"
  while :; do
    looks=$((looks + 1))
    # The screen, then whether the pane is dead: a kept dead pane says so in
    # a row of its own, which tmux writes as it marks the pane dead, so a
    # screen read first that holds that row is never read as a frame.
    screen=$(tmux -f /dev/null -S "$sock" capture-pane -p -t cap 2>/dev/null) &&
      dead=$(tmux -f /dev/null -S "$sock" display-message -p -t cap '#{pane_dead}' 2>/dev/null) ||
      { echo "up: the pane is gone after $(since "$run/up") s ($looks looks): the binary ended before its first frame, and no \`keep\` held the pane" >&2; exit 1; }
    if [[ $dead == 1 ]]; then
      [[ -n $keep ]] || { echo "up: the pane is dead after $(since "$run/up") s ($looks looks), and no \`keep\` holds it" >&2; exit 1; }
      echo "up: the pane is dead after $(since "$run/up") s ($looks looks)"
      break
    fi
    if [[ $screen == *[![:space:]]* ]]; then
      echo "up: a first frame after $(since "$run/up") s ($looks looks)"
      break
    fi
    # Elapsed time, whole seconds (bash's own clock), as `until` counts it.
    if (( SECONDS - began >= 30 )); then
      echo "up: nothing on the screen after $(since "$run/up") s ($looks looks): the binary never drew a frame" >&2
      exit 1
    fi
    sleep 0.05
  done
  : > "$run/launched"
}

# Puts <tmp> in place as <dest>, a file in HOME the binary may be reading,
# by a rename: the binary finds it old or new, whole, never half written
# (FLAKE-MCPMODE, registry #19). A <dest> that is a link or a directory is
# refused, not followed: `>` would write through a link, and `mv` would move
# <tmp> into the directory a link names.
put_in_home() {
  local tmp=$1 dest=$2
  if [[ -L $dest || -d $dest ]]; then
    rm -f "$tmp"
    echo "refusing to replace $dest: it is a link or a directory" >&2
    exit 2
  fi
  mv -f "$tmp" "$dest"
}

main() {
  local which=${1:?fx or xfx} scenario=${2:?scenario} size=${3:?rowsxcols}
  local here root out
  here=$(cd "$(dirname "$0")" && pwd)
  root=$(cd "$here/../.." && pwd)
  out=${4:-$root/.prd/tui-phase4/receipts/cap}
  local rows=${size%x*} cols=${size#*x}
  # FXCAP_SCENARIOS points at another scenario directory (research keeps its
  # scenarios out of the repo); the default is the one beside this script.
  local scenarios=${FXCAP_SCENARIOS:-$here/scenarios}
  local file=$scenarios/$scenario.cap
  [[ -f $file ]] || { echo "no scenario $file" >&2; exit 2; }
  mkdir -p "$out"
  # What `@SCENARIOS@` and `@BUN@` stand for: checked where a line or a
  # copied file names one. What `fill` writes is the path, or, when the path
  # is not `writable`, the placeholder itself: such a path never reaches sed's
  # program (a `#` ends its expression; `#w <file>` would empty <file> when
  # sed reads it), so a scenario that names neither runs as before, and one
  # that names it is refused where it does.
  path_scenarios=$(cd "$scenarios" && pwd -P)
  path_bun=$(command -v bun || true)
  fill_scenarios=@SCENARIOS@ fill_bun=@BUN@
  if [[ $path_scenarios =~ $writable ]]; then fill_scenarios=$path_scenarios; fi
  if [[ $path_bun =~ $writable ]]; then fill_bun=$path_bun; fi

  local run port='' bin tmpdir=${TMPDIR:-/tmp}
  # Without its trailing slashes (macOS's own TMPDIR ends in one): the run
  # would be `<TMPDIR>//fxcap.XXXXXX`, a path a binary that normalizes it
  # prints otherwise.
  while [[ $tmpdir == */ && $tmpdir != / ]]; do tmpdir=${tmpdir%/}; done
  # The run's tmux socket is $run/s, and tmux takes a socket path of at most
  # 103 bytes (macOS's sun_path is 104 with its NUL): a longer TMPDIR is
  # refused now, before anything starts, not by tmux's "File name too long"
  # once the gateway is up. Bytes, not characters; the path is not printed.
  local sock_len tmp_len
  sock_len=$(printf %s "$tmpdir/fxcap.XXXXXX/s" | wc -c) tmp_len=$(printf %s "$tmpdir" | wc -c)
  if (( sock_len > 103 )); then
    echo "TMPDIR is too long for this run's tmux socket: <TMPDIR>/fxcap.XXXXXX/s would be $((sock_len)) bytes, and a socket path holds at most 103 (macOS's sun_path is 104 bytes with its NUL): a TMPDIR of at most $((tmp_len - sock_len + 103)) bytes, not $((tmp_len))" >&2
    exit 2
  fi
  # xfx reads skills from every folder above a workspace that is not under its
  # HOME (src/skills/discovery.rs `roots`), and a run's never is, so a run
  # under the user's home would put their own `~/.xfx/skills` on the screen.
  # A TMPDIR that is not there is make_run's to refuse.
  local above='' folder
  above=$(cd "$tmpdir" 2> /dev/null && pwd -P) || above=''
  while [[ -n $above ]]; do
    for folder in .xfx/skills skills; do
      [[ ! -e ${above%/}/$folder ]] ||
        { echo "a folder above TMPDIR holds $folder, which xfx reads as the workspace's own: use a TMPDIR outside it" >&2; exit 2; }
    done
    if [[ $above == / ]]; then above=''; else above=${above%/*}; above=${above:-/}; fi
  done
  run=$(make_run "$tmpdir") || exit 2
  mkdir -p "$run/home" "$run/work"
  # What roots.py writes each of this run's roots as (the list at the top),
  # and the run directory's own name, which no file may keep. A shared system
  # TMPDIR names no one and is left as it is: fx's help text says /tmp, and
  # keeps saying it.
  stage=$run/stage roots_py=$here/roots.py pane_rec=$run/pane
  mkdir -p "$stage"
  : > "$run/started"
  net_out=$out net_prefix=$which-$scenario-$size- net_since=$run/started
  root_args=(--suffix "${run##*/}" --root "$run/work" work --root "$run" scratch --root "$path_scenarios" scenarios)
  [[ -z $path_bun ]] || root_args+=(--root "$path_bun" bun)
  case $tmpdir in
    /|/tmp|/private/tmp|/var/tmp) ;;
    *) root_args+=(--root "$tmpdir" tmp) ;;
  esac
  [[ -z ${HOME:-} || $HOME == / ]] || root_args+=(--root "$HOME" home)
  roots_line
  case $which in
    fx) bin=${FX_BIN:?set FX_BIN to the reference fx binary} ;;
    xfx) bin=${XFX_BIN:-$root/target/debug/xfx} ;;
    *) echo "fx or xfx, not $which" >&2; exit 2 ;;
  esac
  [[ -x $bin ]] || { echo "not executable: $bin" >&2; exit 2; }
  local bin_sha='' bin_real
  [[ $which == fx ]] && bin_sha=$(shasum -a 256 "$bin" | cut -d' ' -f1)
  # What lsof names as the executable of the binary's pid, for `signal`.
  bin_real=$(realpath "$bin")

  local turns='[]' extra_env='' models='' credits='' titled='' nomodel='' unsendable='' modelsdown='' modelsup='' modelsdelay='' modelspad='' modelsstall=''
  local jobctl='' clock='' usage='' mcpmode='' keep='' nodraw=''
  # The directories `work` and `dir` copied into, whose files get the
  # placeholders too; and whether a line the run fills names `@MCPPORT@`.
  local copied=() names_mcpport=''
  local raw line
  while IFS= read -r raw; do
    line=$(for_this "$which" "$raw")
    # A line whose text is written in when it runs: refused now, not halfway.
    case $line in
      env\ *|type\ *|paste\ *|relaunch\ *)
        [[ $line != *@SCENARIOS@* ]] || writable_path SCENARIOS "$path_scenarios"
        [[ $line != *@BUN@* ]] || writable_path BUN "$path_bun"
        [[ $line != *@MCPPORT@* || $line == env\ * ]] || names_mcpport=1 ;;
    esac
    [[ $line == gateway\ * ]] && turns=$(cat "$scenarios/${line#gateway }")
    [[ $line == keep ]] && keep=1
    [[ $line == nodraw ]] && nodraw=1
    [[ $line == env\ * ]] && extra_env="$extra_env ${line#env }"
    # Owner-only, as each product keeps its own profile: xfx refuses to read
    # a profile directory anyone else can reach.
    [[ $line == seed\ * ]] && { mkdir -p -m 700 "$run/home/.$which"; cp "$scenarios/${line#seed }" "$run/home/.$which/settings.json"; chmod 600 "$run/home/.$which/settings.json"; }
    if [[ $line == homefile\ * ]]; then
      local dest from
      read -r dest from <<< "${line#homefile }"
      case $dest in ''|/*|..|../*|*/..|*/../*) echo "homefile takes a relative path inside HOME, not $dest" >&2; exit 2 ;; esac
      (umask 077 && mkdir -p "$run/home/$(dirname "$dest")")
      cp "$scenarios/$from" "$run/home/$dest"
      chmod 600 "$run/home/$dest"
    fi
    if [[ $line == themefile\ * ]]; then
      local name from
      read -r name from <<< "${line#themefile }"
      case $name in ''|.|..|*/*) echo "themefile takes a plain file name, not $name" >&2; exit 2 ;; esac
      [[ -n $from && $from != */* && -f $scenarios/$from && ! -L $scenarios/$from ]] || { echo "themefile takes <name> <file in $scenarios>, not ${line#themefile }" >&2; exit 2; }
      # A preceding dir home can have copied a link at any of these names.
      # This is pre-launch: make the file before an application can see it.
      local profile=$run/home/.$which
      [[ ! -L $profile && ! -L $profile/themes && ! -L $profile/themes/$name && ! -e $profile/themes/$name ]] ||
        { echo "themefile: refusing a link or existing destination" >&2; exit 2; }
      (umask 077 && mkdir -p "$profile/themes" && cat "$scenarios/$from" > "$profile/themes/$name")
    fi
    [[ $line == models\ * ]] && models=$scenarios/${line#models }
    # The file whose arrival ends the outage (`modelsup` puts it in place).
    [[ $line == modelsdown ]] && modelsdown=$run/models-up
    [[ $line == modelsup ]] && modelsup=1
    [[ $line == modelsdelay\ * ]] && modelsdelay=${line#modelsdelay }
    [[ $line == modelspad\ * ]] && modelspad=${line#modelspad }
    [[ $line == modelsstall\ * ]] && modelsstall=${line#modelsstall }
    [[ $line == credits\ * ]] && credits=$scenarios/${line#credits }
    [[ $line == titled\ * ]] && titled=$scenarios/${line#titled }
    [[ $line == nomodel ]] && nomodel=1
    [[ $line == unsendable ]] && unsendable=1
    [[ $line == work\ * ]] && { cp -R "$scenarios/${line#work }/." "$run/work/"; copied+=("$run/work"); }
    [[ $line == githead\ * ]] && { mkdir -p "$run/work/.git"; printf 'ref: refs/heads/%s\n' "${line#githead }" > "$run/work/.git/HEAD"; }
    if [[ $line == sparsepng\ * ]]; then
      # Not `name`/`size`: `size` is this run's terminal size.
      local png=${line#sparsepng }
      dd if=/dev/zero of="$run/work/${png%% *}" bs=1 count=0 seek="${png#* }" 2>/dev/null
      printf '\211PNG\r\n\032\n' | dd of="$run/work/${png%% *}" conv=notrunc 2>/dev/null
    fi
    if [[ $line == pnghdr\ * ]]; then
      local header name width height value bits
      read -r name width height <<< "${line#pnghdr }"
      header='\211PNG\r\n\032\n\000\000\000\015IHDR'
      for value in "$width" "$height"; do
        for bits in 24 16 8 0; do
          header+=$(printf '\\%03o' $(( (value >> bits) & 255 )))
        done
      done
      # shellcheck disable=SC2059 # the format is the bytes, built above
      printf "$header" > "$run/work/$name"
    fi
    if [[ $line == dir\ * ]]; then
      local name from
      read -r name from <<< "${line#dir }"
      # Not the binaries' own TMPDIR names, nor one that extends them, in any
      # case: a sibling of `$run/fxtmp` the ledger's capture-tmpdir would be
      # asked to tell from it, or, on a case-insensitive volume (macOS's
      # default), `$run/fxtmp` itself. Bracket classes, not `nocasematch`:
      # bash 3.2 and later read them alike.
      case $name in
        ''|.|..|*/*|[fF][xX][tT][mM][pP]*|[xX][fF][xX][tT][mM][pP]*)
          echo "dir takes a plain name, not $name" >&2; exit 2 ;;
      esac
      mkdir -p "$run/$name"
      [[ -n $from ]] && { cp -R "$scenarios/$from/." "$run/$name/"; copied+=("$run/$name"); }
    fi
    # Checked here, before anything is launched: a verb used later in the
    # script is refused now rather than halfway through a run. For `clock`,
    # `usage` and `mcphttp` the first line is the one in place at launch.
    case $line in
      models2\ *)
        [[ ${line#models2 } != *' '* && -f $scenarios/${line#models2 } ]] || { echo "models2 takes <catalog.json>, served from its line on, not ${line#models2 }" >&2; exit 2; } ;;
      jobctl) jobctl=1 ;;
      modelsdelay\ *)
        [[ ${line#modelsdelay } =~ ^[0-9]+$ ]] || { echo "modelsdelay takes milliseconds, not ${line#modelsdelay }" >&2; exit 2; } ;;
      modelspad\ *)
        [[ ${line#modelspad } =~ ^([0-9]{1,8})\ (head|tail)$ ]] && (( 10#${BASH_REMATCH[1]} <= 67108864 )) || { echo "modelspad takes <bytes> (64 MiB at most) and head or tail, not ${line#modelspad }" >&2; exit 2; } ;;
      modelsstall\ *)
        [[ ${line#modelsstall } =~ ^[0-9]{1,6}$ ]] && (( 10#${line#modelsstall } <= 120000 )) || { echo "modelsstall takes milliseconds (120000 at most), not ${line#modelsstall }" >&2; exit 2; } ;;
      clock\ *)
        [[ ${line#clock } =~ ^[0-9]+$ ]] || { echo "clock takes milliseconds since the epoch, not ${line#clock }" >&2; exit 2; }
        [[ -n $clock ]] || clock=${line#clock } ;;
      usage\ *)
        [[ ${line#usage } == off || -f $scenarios/${line#usage } ]] || { echo "usage takes a file in $scenarios or off, not ${line#usage }" >&2; exit 2; }
        [[ -n $usage ]] || usage=${line#usage } ;;
      mcphttp\ *)
        case ${line#mcphttp } in ready|methodnotfound|hang|fail|rpcerror|modern|notimpl|old2024|malformed|hostile|ssehold|sseidless|ssestrid|ssefail) ;; *) echo "mcphttp takes ready, methodnotfound, hang, fail, rpcerror, modern, notimpl, old2024, malformed, hostile, ssehold, sseidless, ssestrid or ssefail, not ${line#mcphttp }" >&2; exit 2 ;; esac
        [[ -n $mcpmode ]] || mcpmode=${line#mcphttp } ;;
      resize\ *)
        [[ ${line#resize } =~ ^[1-9][0-9]{0,3}x[1-9][0-9]{0,3}$ ]] || { echo "resize takes <rows>x<cols>, not ${line#resize }" >&2; exit 2; } ;;
      signal\ *)
        case ${line#signal } in SIGTSTP|SIGCONT|SIGTERM|SIGHUP|TSTP|CONT|TERM|HUP) ;; *) echo "signal takes SIGTSTP, SIGCONT, SIGTERM or SIGHUP, not ${line#signal }" >&2; exit 2 ;; esac ;;
      rehomefile\ *)
        local dest from
        read -r dest from <<< "${line#rehomefile }"
        case $dest in ''|/*|..|../*|*/..|*/../*) echo "rehomefile takes a relative path inside HOME, not $dest" >&2; exit 2 ;; esac
        [[ -n $from && -f $scenarios/$from ]] || { echo "rehomefile takes <path> <file in $scenarios>, not ${line#rehomefile }" >&2; exit 2; } ;;
      jobctl\ *) echo "jobctl takes no argument, not ${line#jobctl }" >&2; exit 2 ;;
      nodraw\ *) echo "nodraw takes no argument, not ${line#nodraw }" >&2; exit 2 ;;
      held\ *|release\ *|modelsup\ *|settingsmark\ *|settingsunchanged\ *|unsendable\ *) echo "${line%% *} takes no argument, not ${line#* }" >&2; exit 2 ;;
      # The old form, a moment on the gateway's clock: refused, not read anew.
      modelsdown\ *) echo "modelsdown takes no argument (down from the launch until a \`modelsup\` line), not ${line#modelsdown }: the wall-clock form is retired (FLAKE-MODELSDOWN)" >&2; exit 2 ;;
      until\ *)
        local cond=${line#until } text
        text=${cond#* }
        [[ ( $cond == shown\ * || $cond == gone\ * ) && $text =~ [^[:space:]] ]] || { echo "until takes shown <text> or gone <text>, not ${line#until }" >&2; exit 2; } ;;
      absent\ *)
        [[ ${line#absent } =~ [^[:space:]] ]] || { echo "absent takes <text>, not ${line#absent }" >&2; exit 2; } ;;
      expect\ *|expectrow\ *)
        local label=${line#* } text
        text=${label#* }
        label=${label%% *}
        [[ ${line#* } == *' '* && $text =~ [^[:space:]] ]] || { echo "${line%% *} takes <label> <text>, not ${line#* }" >&2; exit 2; } ;;
      cliptext\ *)
        [[ ${line#cliptext } == off || ( ${line#cliptext } != */* && -f $scenarios/${line#cliptext } && ! -L $scenarios/${line#cliptext } ) ]] || { echo "cliptext takes a file in $scenarios or off, not ${line#cliptext }" >&2; exit 2; } ;;
      modelsdelay|modelspad|modelsstall|models2|clock|usage|mcphttp|resize|signal|rehomefile|themefile|sockets|until|absent|expect|expectrow|cliptext)
        echo "$line takes an argument: see the verbs at the top of capture.sh" >&2; exit 2 ;;
    esac
  done < "$file"
  [[ -z $modelsup || -n $modelsdown ]] || { echo "modelsup ends a \`modelsdown\` outage, and this scenario has no modelsdown line" >&2; exit 2; }
  printf '%s' "$turns" > "$run/turns.json"
  # Port 0: the OS picks a free one, and the gateway says which.
  mkdir -p "$run/bodies"
  # The usage answers are a file fakegw reads on every request, so a `usage`
  # line later in the script swaps them; absent, those paths are unknown there.
  [[ -n $usage && $usage != off ]] && cp "$scenarios/$usage" "$run/usage.json"
  # A held stream (a turn's `holdAt`) goes on once this file has a line for
  # it: `release` writes one, `held` waits for the hold in the gateway's log.
  local holds=0
  FAKEGW_RELEASE=$run/gw-release FAKEGW_MODELS=$models FAKEGW_MODELS_UP=$modelsdown FAKEGW_MODELS_DELAY_MS=$modelsdelay FAKEGW_MODELS_PAD=$modelspad FAKEGW_MODELS_STALL_MS=$modelsstall FAKEGW_MODELS2=$run/models2.json FAKEGW_CREDITS=$credits FAKEGW_TITLE=$titled FAKEGW_USAGE=$run/usage.json bun "$here/fakegw.ts" 0 "$run/turns.json" "$run/bodies" > "$run/gateway.log" 2>&1 &
  gateway=$!
  sock=$run/s
  trap cleanup EXIT
  local tries=0
  until grep -q listening "$run/gateway.log" 2>/dev/null; do
    kill -0 "$gateway" 2>/dev/null || { cat "$run/gateway.log" >&2; exit 1; }
    (( ++tries < 100 )) || { echo "the fake gateway never listened" >&2; exit 1; }
    sleep 0.1
  done
  port=$(sed -n 's/.*listening \([0-9]*\).*/\1/p' "$run/gateway.log" | head -1)
  # The HTTP MCP server, when the scenario has one: loopback, its own port, its
  # mode a file it reads on every request.
  local mcpport=''
  if [[ -n $mcpmode ]]; then
    printf '%s\n' "$mcpmode" > "$run/mcphttp.mode"
    bun "$here/mcphttp.ts" 0 "$run/mcphttp.mode" > "$run/mcphttp.log" 2>&1 &
    mcphttp=$!
    tries=0
    until grep -q listening "$run/mcphttp.log" 2>/dev/null; do
      kill -0 "$mcphttp" 2>/dev/null || { cat "$run/mcphttp.log" >&2; exit 1; }
      (( ++tries < 100 )) || { echo "the HTTP MCP server never listened" >&2; exit 1; }
      sleep 0.1
    done
    mcpport=$(sed -n 's/.*listening \([0-9]*\).*/\1/p' "$run/mcphttp.log" | head -1)
    # The port, for the sweep: this run's, and only it, is the same as the
    # other side's (sweep.py `run_rules`).
    printf '%s\n' "$mcpport" > "$stage/$which-$scenario-$size-mcphttp.port"
    publish "$out/$which-$scenario-$size-mcphttp.port"
  fi
  # The placeholders, into every seeded file under HOME that names one and
  # every `env` value; and into every text file (`-I`: one with a NUL, a sparse
  # image say, is left as it is) under each directory a `work` or `dir` line
  # copied into. The names come from `find -type f -print0` and no `-L`: a
  # name with a newline in it is one name, a link is never listed (`cp -R`
  # copied it as a link, and its target is outside the run) and no directory
  # is entered through one. The name read and written is the listed one,
  # never one derived from it: `$(realpath x<NL>)` would lose the newline and
  # name the sibling `x`, maybe a link. Before the write the name is checked
  # once more -- still no link, still a file, and resolving (newline kept)
  # under its own tree -- and refused otherwise. The rewrite goes through
  # `cat >` so a file keeps the mode it was seeded or copied with.
  local root root_real seeded real names='@(PORT|HOME|MCPPORT|SCENARIOS|BUN)@'
  for root in "$run/home" ${copied[@]+"${copied[@]}"}; do
    root_real=$(cd "$root" && pwd -P)
    while IFS= read -r -d '' seeded; do
      if [[ $root == "$run/home" ]]; then
        grep -qE "$names" "$seeded" 2>/dev/null || continue
      else
        grep -qIE "$names" "$seeded" 2>/dev/null || continue
      fi
      real=$(realpath -- "$seeded"; printf x)
      real=${real%$'\nx'}
      if [[ -L $seeded || ! -f $seeded || $real != "$root_real"/* ]]; then
        echo "refusing to rewrite $seeded: it is not a file under $root" >&2
        exit 2
      fi
      can_fill "$mcpport" "$seeded"
      fill "$port" "$run/home" "$mcpport" < "$seeded" > "$run/seed.tmp"
      cat "$run/seed.tmp" > "$seeded"
      rm -f "$run/seed.tmp"
    done < <(find "$root" -type f -print0)
  done
  [[ -n $mcpport || $extra_env != *@MCPPORT@* ]] || { echo "an env value names @MCPPORT@, and the scenario starts no mcphttp server" >&2; exit 2; }
  [[ -n $mcpport || -z $names_mcpport ]] || { echo "a type, paste or relaunch line names @MCPPORT@, and the scenario starts no mcphttp server" >&2; exit 2; }
  extra_env=${extra_env//@PORT@/$port}
  extra_env=${extra_env//@HOME@/$run/home}
  extra_env=${extra_env//@MCPPORT@/$mcpport}
  extra_env=${extra_env//@SCENARIOS@/$fill_scenarios}
  extra_env=${extra_env//@BUN@/$fill_bun}
  # The usage clock (fx's and xfx's), owner-only in HOME, holding the first
  # `clock` line's time.
  local clockfile=''
  if [[ -n $clock ]]; then
    clockfile=$run/home/.fxcap-usage-clock
    (umask 077 && printf '%s\n' "$clock" > "$clockfile")
  fi

  # Nothing a binary does under capture may reach the user's desktop: a shim
  # directory ahead of the system PATH answers `open` (browser sign-in) and
  # `afplay` (sound) with no-ops, `pbcopy`/`pbpaste` and `osascript`
  # (clipboard) from files in the run, and fx's own switch keeps it from
  # launching a browser at all.
  mkdir -p "$run/shim"
  local tool
  for tool in open afplay; do
    printf '#!/bin/sh\nexit 0\n' > "$run/shim/$tool"
  done
  # pbpaste, a clipboard text read (fx v0.0.20's Ctrl-V with no image), says
  # what `cliptext` set and nothing otherwise -- or, while `clipfail on`,
  # fails. It reads that copy in the run, never the clipboard: PATH would
  # fall through to /usr/bin/pbpaste without it, so every run has it.
  printf '#!/bin/sh\nif [ -f "%s/clipboard-fail" ]; then exit 1; fi\nif [ -L "%s/cliptext" ]; then exit 1; fi\nif [ -f "%s/cliptext" ]; then cat "%s/cliptext"; fi\nexit 0\n' \
    "$run" "$run" "$run" "$run" > "$run/shim/pbpaste"
  # osascript writes nothing either; it keeps the path a file copy hands it as
  # its last argument (`/trace`), for `clipfile`, and exits 0 -- or, while
  # `clipfail on`, exits 1 and keeps nothing. A clipboard-image read (`/paste`,
  # Ctrl-V) is never kept: it writes the `clipimage` file, when one is set, to
  # the path its script names; it fails while `cliptext` is, as the real one
  # does for a clipboard that holds text; and it does nothing otherwise.
  cat > "$run/shim/osascript" <<SHIM
#!/bin/sh
if [ -f "$run/clipboard-fail" ]; then exit 1; fi
case \$2 in
  *'POSIX file "'*'class PNGf'*)
    if [ "\$1" = "-e" ] && [ -f "$run/clipimage" ]; then
      out=\${2#*POSIX file \\"}
      out=\${out%%\\"*}
      cp "$run/clipimage" "\$out" 2>/dev/null
    elif [ -e "$run/cliptext" ]; then
      exit 1
    fi
    exit 0
    ;;
esac
for arg in "\$@"; do last=\$arg; done
printf '%s\\n' "\$last" >> "$run/clipboard-file"
exit 0
SHIM
  # pbcopy is fed through a pipe: drain it, keep a copy for the receipt -- or,
  # while `clipfail on`, drain it and fail.
  printf '#!/bin/sh\nif [ -f "%s/clipboard-fail" ]; then cat >/dev/null; exit 1; fi\ncat > "%s/clipboard"\n' \
    "$run" "$run" > "$run/shim/pbcopy"
  chmod +x "$run/shim/"*
  # macOS assesses an executable the first time it runs, which costs a second
  # or more and would land inside a scenario's `wait`: run pbcopy, pbpaste and
  # osascript once now.
  : | "$run/shim/pbcopy"
  "$run/shim/pbpaste" > /dev/null
  "$run/shim/osascript" warm-up
  rm -f "$run/clipboard" "$run/clipboard-file"
  local base="HOME=$run/home TERM=xterm-256color PATH=$run/shim:/usr/bin:/bin LANG=en_US.UTF-8 AI_GATEWAY_API_KEY=fake-key-not-real FX_NO_OPEN_BROWSER=1"
  local launch fx_model=FX_MODEL=fake/model-a xfx_model=XFX_MODEL=fake/model-a
  [[ -n $nomodel ]] && { fx_model=''; xfx_model=''; }
  local chat=http://127.0.0.1:$port/v4/ai/language-model
  [[ -z $unsendable ]] || chat="'http://[::1'"
  # A renamed provider override could silently select the real service.
  # Constrain the process and its children independently of those names.
  # The pinned binary and both capture jobs run on macOS. No fallback if
  # the profile cannot load. The wrapper execs the binary, preserving its PID.
  local network='(version 1) (allow default) (deny network-outbound (remote ip "*:*")) (allow network-outbound (remote ip "localhost:*"))'
  local runner="/usr/bin/sandbox-exec -p '$network' $bin"
  [[ -n $jobctl ]] && runner="/usr/bin/perl $here/jobctl.pl $run/binpid $runner"
  if [[ $which == fx ]]; then
    mkdir -p "$run/fxtmp"
    local cue
    for cue in $chimes; do mkdir -p "$run/fxtmp/fx-$cue.m4a" "$run/fxtmp/fx-$cue.caf"; done
    guard_run=$run guard_bin=$bin guard_sha=$bin_sha
    # fx v0.0.20 renamed the FX_E2E_* endpoints to FX_TEST_* (client.zig:277,
    # openai_codex_models.zig:21, openai_codex.zig:22, usage_host.zig:28,180,
    # upgrade_helpers.zig:89@1da8221ca). Pin them centrally, after the
    # scenario's env, even if the scenario only opens a provider menu.
    local origin=http://127.0.0.1:$port
    launch="env -i $base FX_SOUND=0 TMPDIR=$run/fxtmp $fx_model $extra_env \
FX_DISABLE_KEYCHAIN=1 FX_NO_OPEN_BROWSER=1 FX_TEST_SKIP_ONBOARDING=1 \
FX_GATEWAY_BASE_URL=$origin FX_TEST_GATEWAY_CHAT_URL=$chat \
FX_TEST_GATEWAY_MODELS_URL=$origin/coding-agent/v1/models \
FX_TEST_OPENAI_CODEX_MODELS_URL=$origin/codex/models FX_TEST_OPENAI_CODEX_RESPONSES_URL=$origin/codex/responses \
FX_TEST_CHATGPT_ORIGIN=$origin FX_TEST_GROK_ORIGIN=$origin \
FX_TEST_XAI_GROK_MODELS_URL=$origin/grok/models FX_TEST_XAI_GROK_RESPONSES_URL=$origin/grok/responses \
FX_TEST_XAI_GROK_MODALITIES_URL=$origin/grok/modalities FX_TEST_GEMINI_BASE_URL=$origin/gemini \
FX_TEST_CHATGPT_ISSUER_URL=$origin FX_TEST_GROK_ISSUER_URL=$origin FX_TEST_OAUTH_ISSUER_URL=$origin \
FX_TEST_CHATGPT_TOKEN_URL=$origin/token FX_TEST_GROK_TOKEN_URL=$origin/token \
FX_TEST_GOOGLE_AUTH_URL=$origin/auth FX_TEST_GOOGLE_TOKEN_URL=$origin/token \
FX_TEST_UPGRADE_BASE_URL=$origin ${clockfile:+FX_TEST_USAGE_CLOCK_FILE=$clockfile} \
FX_AUTO_UPGRADE=0 $runner"
  else
    mkdir -p "$run/xfxtmp"
    launch="env -i $base TMPDIR=$run/xfxtmp XFX_GATEWAY_URL=$chat \
$xfx_model ${clockfile:+XFX_E2E_USAGE_CLOCK_FILE=$clockfile} $extra_env $runner"
  fi
  # Every bell the pane rings, one line each, for `bells`. The hook is set on a
  # server started for it, **before** the session that runs the binary: fx
  # rings its start-up cue as soon as it is up (`app_entry_runtime.zig:327`),
  # and a hook set after `new-session` returned can be set after that bell.
  # The pane's output is piped to `$run/wire` (for `wire`) in the same command
  # list, so the server has read none of it before the pipe is attached.
  # A scenario that `keep`s its pane keeps it from the first byte, as the
  # pipe is attached: a binary that refuses at once (no usable HOME, say)
  # can be gone before the scenario's own `keep` line runs, and the server
  # with it.
  local hold=()
  [[ -z $keep ]] || hold=(set-option -gw remain-on-exit on ';')
  # Until own_pane reads it, the pane's process is unknown, never gone.
  pane_set unknown '' '' 'the pane was being made'
  tmux -f /dev/null -S "$sock" start-server \; \
    set-hook -g alert-bell "run-shell 'echo bell >> $run/bells'" \; \
    ${hold[@]+"${hold[@]}"} \
    new-session -d -s cap -x "$cols" -y "$rows" "cd $run/work && exec $launch" \; \
    pipe-pane -o -t cap "cat >> $run/wire"
  own_pane "$sock"
  # The texts an `until` has seen on the screen since the binary was last
  # launched, and the labels this run's snaps wrote (`expect` reads no other).
  : > "$run/seen"
  : > "$run/snapped"
  # When the binary was up (its first frame), for `until`'s and `absent`'s
  # lines: the scenario's first line waits for it (the launch wait, above).
  if [[ -n $nodraw ]]; then
    echo "up: not waited for (nodraw)"
    : > "$run/launched"
  else
    await_up "$sock" "$run" "$keep"
  fi

  local settings_path=$run/home/.$which/settings.json settings_digest=''
  while IFS= read -r raw; do
    line=$(for_this "$which" "$raw")
    local verb=${line%% *} rest=${line#* }
    # A verb with nothing after it has no rest: `relaunch` alone starts the
    # binary again with no arguments, rather than with the word `relaunch`.
    [[ $line == *' '* ]] || rest=''
    case $verb in
      ''|'#'*|gateway|env|seed|homefile|themefile|work|models|credits|titled|modelsdown|modelsdelay|modelspad|modelsstall|jobctl|nomodel|unsendable|nodraw|githead|sparsepng|pnghdr|dir) ;;
      wait) sleep "$rest" ;;
      held)
        holds=$((holds + 1))
        tries=0
        until grep -q "^\[fakegw\] hold $holds after " "$run/gateway.log" 2>/dev/null; do
          (( ++tries < 600 )) || { echo "held: the fake gateway made no hold $holds in 30 s (a turn's holdAt; its log: $(grep -m1 'holdAt' "$run/gateway.log" || echo 'no holdAt line'))" >&2; exit 1; }
          sleep 0.05
        done
        grep -m1 "^\[fakegw\] hold $holds after " "$run/gateway.log" ;;
      # Every file a verb changes while something reads it is renamed into
      # place, never rewritten: a reader finds it old or new, whole
      # (FLAKE-MCPMODE, registry #19; test_capture.py
      # test_a_file_a_verb_changes_mid_run_is_replaced_whole).
      release) { cat "$run/gw-release" 2>/dev/null || true; echo release; } > "$run/gw-release.tmp"; mv -f "$run/gw-release.tmp" "$run/gw-release" ;;
      modelsup) echo up > "$run/models-up.tmp"; mv -f "$run/models-up.tmp" "$run/models-up" ;;
      until)
        local cond=${rest%% *} text=${rest#* } screen on seen='' looks=0 began=$SECONDS
        : > "$run/until"
        while :; do
          screen=$(tmux -f /dev/null -S "$sock" capture-pane -p -t cap) || { echo "until $cond '$text': the pane is gone" >&2; exit 1; }
          on=0
          [[ $screen != *"$text"* ]] || on=1
          (( on == 0 )) || seen=1
          looks=$((looks + 1))
          if [[ $cond == shown ]]; then (( on == 0 )) || break; else (( on == 1 )) || break; fi
          # Elapsed time, whole seconds (bash's own clock: no fork per look).
          if (( SECONDS - began >= 30 )); then
            echo "until $cond '$text': still $( (( on )) && echo shown || echo not shown) after $(since "$run/until") s ($looks looks); the screen's rows that are not blank:" >&2
            printf '%s\n' "$screen" | grep -v '^[[:space:]]*$' | sed 's/^/  | /' >&2 || true
            exit 1
          fi
          sleep 0.05
        done
        if [[ -n $seen ]]; then printf '%s\n' "$text" >> "$run/seen"; elif grep -qxF -- "$text" "$run/seen"; then seen=1; fi
        echo "until $cond '$text': after $(since "$run/until") s, $(since "$run/launched") s since launch$([[ $cond == gone && -z $seen ]] && echo '; never seen')" ;;
      absent)
        local screen
        screen=$(tmux -f /dev/null -S "$sock" capture-pane -p -t cap) || { echo "absent '$rest': the pane is gone" >&2; exit 1; }
        if [[ $screen == *"$rest"* ]]; then
          echo "absent '$rest': it is on the screen, $(since "$run/launched") s since launch; the screen's rows that are not blank:" >&2
          printf '%s\n' "$screen" | grep -v '^[[:space:]]*$' | sed 's/^/  | /' >&2 || true
          exit 1
        fi
        echo "absent '$rest': not on the screen, $(since "$run/launched") s since launch" ;;
      settingsmark|settingsunchanged)
        if [[ $verb == settingsunchanged && -z $settings_digest ]]; then
          echo "settingsunchanged: no settingsmark in this run" >&2; exit 1
        fi
        [[ -f $settings_path && ! -L $settings_path ]] ||
          { echo "$verb: no regular settings.json" >&2; exit 1; }
        local digest
        digest=$(shasum -a 256 < "$settings_path" | cut -d' ' -f1)
        if [[ $verb == settingsmark ]]; then
          settings_digest=$digest
        else
          [[ $settings_digest == "$digest" ]] || { echo "settingsunchanged: settings.json changed" >&2; exit 1; }
          echo "settingsunchanged: settings.json unchanged"
        fi ;;
      expect|expectrow)
        local label=${rest%% *} text=${rest#* } frame held suffix=""
        frame=$out/$which-$scenario-$size-$label.txt
        # This run's snap, by its label, not a file of that name: the out
        # directory keeps what earlier runs wrote.
        grep -qxF -- "$label" "$run/snapped" && [[ -f $frame ]] ||
          { echo "$verb $label: no snap $label was written before it in this run" >&2; exit 1; }
        # `expectrow`: a whole row, its trailing blanks aside.
        if [[ $verb == expect ]]; then
          grep -qF -- "$text" "$frame" && held=1 || held=''
        else
          suffix=" as a row"
          # Read through EOF even if the first line matched. With pipefail,
          # grep -q could otherwise turn sed's SIGPIPE on a long snap into a miss.
          sed 's/[[:space:]]*$//' "$frame" | grep -xF -- "$text" >/dev/null && held=1 || held=""
        fi
        if [[ -z $held ]]; then
          echo "$verb $label '$text': the snap does not hold it$suffix; its rows that are not blank:" >&2
          grep -v '^[[:space:]]*$' "$frame" | sed 's/^/  | /' >&2 || true
          exit 1
        fi
        echo "$verb $label '$text': the snap holds it$suffix" ;;
      type) fill_text "$port" "$run/home" "$mcpport" "$rest"; tmux -f /dev/null -S "$sock" send-keys -t cap -l "$filled" ;;
      paste) fill_text "$port" "$run/home" "$mcpport" "$rest"; tmux -f /dev/null -S "$sock" set-buffer -b capbuf -- "$(printf '%b' "$filled")"; tmux -f /dev/null -S "$sock" paste-buffer -p -b capbuf -t cap ;;
      pastex)
        head -c "$rest" /dev/zero | tr '\0' x > "$run/pastex"
        tmux -f /dev/null -S "$sock" load-buffer -b capbuf "$run/pastex"
        tmux -f /dev/null -S "$sock" paste-buffer -p -b capbuf -t cap
        rm -f "$run/pastex" ;;
      key) # shellcheck disable=SC2086
        tmux -f /dev/null -S "$sock" send-keys -t cap $rest ;;
      snap)
        local name=$out/$which-$scenario-$size-$rest
        tmux -f /dev/null -S "$sock" capture-pane -p -t cap > "$stage/${name##*/}.txt"
        tmux -f /dev/null -S "$sock" capture-pane -e -p -t cap > "$stage/${name##*/}.ansi"
        publish "$name.txt" "$name.ansi"
        printf '%s\n' "$rest" >> "$run/snapped"
        echo "$name.txt"
        ;;
      snapfull)
        local name=$out/$which-$scenario-$size-$rest.full
        tmux -f /dev/null -S "$sock" capture-pane -p -S - -t cap > "$stage/${name##*/}.txt"
        tmux -f /dev/null -S "$sock" capture-pane -e -p -S - -t cap > "$stage/${name##*/}.ansi"
        publish "$name.txt" "$name.ansi"
        printf '%s\n' "$rest.full" >> "$run/snapped"
        echo "$name.txt"
        ;;
      gwlog)
        local logged=("$out/$which-$scenario-$size-gateway.log" "$out/$which-$scenario-$size-bodies")
        cp "$run/gateway.log" "$stage/$which-$scenario-$size-gateway.log"
        cp -R "$run/bodies" "$stage/$which-$scenario-$size-bodies"
        [[ ! -f $run/mcphttp.log ]] || { cp "$run/mcphttp.log" "$stage/$which-$scenario-$size-mcphttp.log"; logged+=("$out/$which-$scenario-$size-mcphttp.log"); }
        publish "${logged[@]}" ;;
      # One name per line rather than a word-split `$(find)`, so a file
      # with a space in its name is listed whole.
      workls)
        (cd "$run/work" && find . -type f | sort | while IFS= read -r f; do
          echo "== $f"; head -c 2000 "$f"; echo
        done) > "$stage/$which-$scenario-$size-work-$rest.txt"
        publish "$out/$which-$scenario-$size-work-$rest.txt"
        ;;
      home)
        local name=$out/$which-$scenario-$size-$rest.files
        (
          cd "$run/home"
          find . -type f ! -path '*/file-index/*' | LC_ALL=C sort | while IFS= read -r f; do
            echo "=== ~/${f#./} ($(wc -c < "$f" | tr -d ' ') bytes)"
            case $f in
              *.lock|*.log|*.sqlite*) ;;
              # A binary file (an image fx copied) is named, not printed:
              # sed under a UTF-8 locale stops on it, and so did the run.
              *) if LC_ALL=C grep -Iq . "$f" 2>/dev/null || [[ ! -s $f ]]; then
                   head -c 4000 "$f"; echo
                 else
                   echo "(binary)"
                 fi ;;
            esac
          done
        ) > "$stage/${name##*/}"
        publish "$name"
        echo "$name"
        ;;
      title)
        local name=$out/$which-$scenario-$size-$rest
        tmux -f /dev/null -S "$sock" display-message -p -t cap '#{pane_title}' > "$stage/${name##*/}.title"
        publish "$name.title"
        echo "$name.title"
        ;;
      cursor)
        local name=$out/$which-$scenario-$size-$rest
        tmux -f /dev/null -S "$sock" display-message -p -t cap '#{cursor_x},#{cursor_y}' > "$stage/${name##*/}.cursor"
        publish "$name.cursor"
        echo "$name.cursor"
        ;;
      keep) tmux -f /dev/null -S "$sock" set-option -w -t cap remain-on-exit on > /dev/null ;;
      clip)
        local name=$out/$which-$scenario-$size-$rest
        if [[ -f $run/clipboard ]]; then
          mv "$run/clipboard" "$stage/${name##*/}.clip"
          publish "$name.clip"
          echo "$name.clip"
        else
          echo "clip $rest: nothing was copied"
        fi
        ;;
      bells)
        local name=$out/$which-$scenario-$size-$rest.bells
        # The hook runs a shell of its own; give it a moment to append.
        sleep 0.3
        {
          echo "bells=$( [[ -f $run/bells ]] && wc -l < "$run/bells" | tr -d ' ' || echo 0)"
          echo "clients=$(tmux -f /dev/null -S "$sock" list-clients | wc -l | tr -d ' ')"
        } > "$stage/${name##*/}"
        publish "$name"
        echo "$name: $(tr '\n' ' ' < "$name")"
        ;;
      wire)
        local name=$out/$which-$scenario-$size-$rest.wire
        # The pipe is a `cat` of the server's own; give it a moment to write
        # what the server has already handed it.
        sleep 0.3
        cp "$run/wire" "$stage/${name##*/}"
        publish "$name"
        echo "$name ($(wc -c < "$name" | tr -d ' ') bytes)"
        ;;
      relaunch)
        fill_text "$port" "$run/home" "$mcpport" "$rest"
        # The process it replaces is hung up and waited for as cleanup waits
        # for the last: one that stays would write beside the new binary. Its
        # record is kept until it is confirmed gone, so an exit on the way
        # (a respawn that fails) leaves cleanup to wait for it.
        old_kind=$pane_kind old_pid=$pane_pid old_start=$pane_start old_why=$pane_why
        pane_set unknown '' '' 'the pane was being remade'
        tmux -f /dev/null -S "$sock" respawn-pane -k -t cap "cd $run/work && exec $launch $filled"
        own_pane "$sock"
        await_pane "$old_kind" "$old_pid" "$old_start" "$old_why" "the relaunched pane's process" 'the relaunch replaced it' || exit 4
        old_kind=''
        # A new binary on a cleared screen: what an `until` saw before says
        # nothing of what this one showed.
        : > "$run/seen"
        if [[ -n $nodraw ]]; then
          : > "$run/launched"
        else
          await_up "$sock" "$run" "$keep"
        fi
        ;;
      reseed)
        can_fill "$mcpport" "$scenarios/$rest"
        (umask 077 && mkdir -p "$run/home/.$which" && fill "$port" "$run/home" "$mcpport" < "$scenarios/$rest" > "$run/home.tmp")
        chmod 600 "$run/home.tmp"
        put_in_home "$run/home.tmp" "$run/home/.$which/settings.json"
        ;;
      rehomefile)
        local dest from
        read -r dest from <<< "$rest"
        can_fill "$mcpport" "$scenarios/$from"
        (umask 077 && mkdir -p "$run/home/$(dirname "$dest")" && fill "$port" "$run/home" "$mcpport" < "$scenarios/$from" > "$run/home.tmp")
        chmod 600 "$run/home.tmp"
        put_in_home "$run/home.tmp" "$run/home/$dest"
        echo "rehomefile ~/$dest: mode $(stat -f %Lp "$run/home/$dest" 2>/dev/null || stat -c %a "$run/home/$dest"), $(wc -c < "$run/home/$dest" | tr -d ' ') bytes"
        ;;
      resize)
        local got
        tmux -f /dev/null -S "$sock" resize-window -t cap -x "${rest#*x}" -y "${rest%x*}"
        got=$(tmux -f /dev/null -S "$sock" display-message -p -t cap '#{pane_height}x#{pane_width}')
        [[ $got == "$rest" ]] || { echo "resize $rest: the pane is $got" >&2; exit 1; }
        echo "resize: the pane is now $got"
        ;;
      signal)
        local sig=${rest#SIG} pid state='' tries=0 dead=''
        pid=$(binary_pid "$sock" "$run" "$jobctl" "$bin_real") || exit 1
        kill -s "$sig" "$pid"
        while (( tries++ < 30 )); do
          state=$(ps -o stat= -p "$pid" 2>/dev/null | tr -d ' ') || state=gone
          case $sig in
            TSTP) [[ $state == T* ]] && break ;;
            CONT) [[ $state != T* ]] && break ;;
            *) [[ $state == gone || $state == Z* ]] && dead=$(tmux -f /dev/null -S "$sock" display-message -p -t cap '#{pane_dead}' 2>/dev/null || echo closed)
               [[ $dead == 1 || $dead == closed ]] && break ;;
          esac
          sleep 0.1
        done
        case $dead in
          1) dead="; $(tmux -f /dev/null -S "$sock" display-message -p -t cap 'pane dead, #{?pane_dead_signal,signal #{pane_dead_signal},status #{pane_dead_status}}')" ;;
          closed) dead='; pane closed' ;;
        esac
        echo "signal SIG$sig -> pid $pid: ${state}$dead"
        ;;
      # Renamed into place, owner-only: the binary reads its clock whenever
      # it asks the time, and a file caught empty is the system clock to it.
      clock) (umask 077 && printf '%s\n' "$rest" > "$run/home.tmp"); put_in_home "$run/home.tmp" "$run/home/.fxcap-usage-clock" ;;
      usage)
        # Renamed into place, so fakegw never reads a file half written.
        case $rest in
          off) rm -f "$run/usage.json" ;;
          *) cp "$scenarios/$rest" "$run/usage.tmp"; mv -f "$run/usage.tmp" "$run/usage.json" ;;
        esac
        ;;
      mcphttp) printf '%s\n' "$rest" > "$run/mcphttp.tmp"; mv -f "$run/mcphttp.tmp" "$run/mcphttp.mode" ;;
      # Renamed into place, as `usage` is: fakegw serves it while it exists.
      models2) cp "$scenarios/$rest" "$run/models2.tmp"; mv -f "$run/models2.tmp" "$run/models2.json" ;;
      sockets)
        local name=$out/$which-$scenario-$size-$rest.sockets pid lsof=/usr/sbin/lsof
        [[ -x $lsof ]] || lsof=lsof
        pid=$(binary_pid "$sock" "$run" "$jobctl" "$bin_real") || exit 1
        # lsof exits 1 when the pid has no internet socket at all.
        { echo "pid $pid"; "$lsof" -nP -a -p "$pid" -i 2>/dev/null | awk 'NR > 1 { print $5, $8, $9, $10 }' || true; } > "$stage/${name##*/}"
        publish "$name"
        echo "$name: $(( $(wc -l < "$name") - 1 )) socket(s)"
        # Every address on every line, the local and the remote: 127.0.0.1,
        # [::1], or `*` (a port listening on nothing yet).
        if awk 'NR > 1 { n = split($3, ends, "->"); for (i = 1; i <= n; i++) { a = ends[i]; sub(/:[0-9*]+$/, "", a); if (a != "127.0.0.1" && a != "[::1]" && a != "*") bad = 1 } } END { exit !bad }' "$name"; then
          echo "NETWORK GUARD BREACHED: the binary has a socket off loopback:" >&2
          cat "$name" >&2
          exit 3
        fi
        ;;
      rmhome)
        case $rest in ''|/*|..|../*|*/..|*/../*) echo "rmhome takes a relative path inside HOME, not $rest" >&2; exit 2 ;; esac
        rm -f "$run/home/$rest"
        ;;
      homemode)
        local mode dest
        read -r mode dest <<< "$rest"
        case $mode in [0-7][0-7][0-7]) ;; *) echo "homemode takes a three-digit octal mode, not $mode" >&2; exit 2 ;; esac
        case $dest in ''|/*|..|../*|*/..|*/../*) echo "homemode takes a relative path inside HOME, not $dest" >&2; exit 2 ;; esac
        # chmod follows a link: none on the way, so no mode outside the run
        # is ever changed. A folder only: a file may be a hard link to one
        # outside the run, whose inode a chmod would change. A run that dies
        # before the line that sets the mode back leaves it in the run
        # directory, which `cleanup` keeps anyway.
        local at=$run/home part
        local -a parts
        IFS=/ read -ra parts <<< "$dest"
        for part in "${parts[@]}"; do
          at=$at/$part
          [[ -L $at ]] && { echo "homemode: refusing to change a mode through a link, ~/$dest" >&2; exit 2; }
        done
        [[ -d $at ]] || { echo "homemode takes a folder, not ~/$dest" >&2; exit 2; }
        chmod "$mode" "$at"
        ;;
      clipimage)
        case $rest in
          off) rm -f "$run/clipimage" ;;
          *) cp "$scenarios/$rest" "$run/clipimage.tmp"; mv -f "$run/clipimage.tmp" "$run/clipimage" ;;
        esac
        ;;
      cliptext)
        case $rest in
          off) rm -f "$run/cliptext" ;;
          *)
            # Publish from a fresh descriptor. A predictable .tmp name may
            # already be a link left by a command in the running binary.
            python3 -I - "$scenarios/$rest" "$run/cliptext" <<'PY'
import os, shutil, sys, tempfile
source, dest = sys.argv[1:]
with open(source, "rb") as src, tempfile.NamedTemporaryFile(dir=os.path.dirname(dest), delete=False) as tmp:
    shutil.copyfileobj(src, tmp)
os.replace(tmp.name, dest)
PY
            ;;
        esac
        ;;
      clipfile)
        local name=$out/$which-$scenario-$size-$rest
        if [[ -f $run/clipboard-file ]]; then
          cat "$run/clipboard-file" > "$stage/${name##*/}.clipfile"
          publish "$name.clipfile"
          rm -f "$run/clipboard-file"
          echo "$name.clipfile"
        else
          echo "clipfile $rest: no file was copied"
        fi
        ;;
      reports)
        local reports number ext mode
        # A command can replace TMPDIR or leave a link among real reports.
        # Keep the directory open through enumeration and reads. Publish only
        # after the entire batch has been checked and staged. No source name
        # is parsed as a line of shell input.
        reports=$(python3 -I - "$run/${which}tmp" "$stage" "$which-$scenario-$size-$rest" <<'PY'
import os, shutil, stat, sys

directory, stage, prefix = sys.argv[1:]
if "/" in prefix:
    sys.exit("reports: expected a plain label")
try:
    root = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
except OSError:
    sys.exit("reports: expected the run's TMPDIR, not a link or missing directory")

def check(info):
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
        sys.exit("reports: expected a regular file in the run's TMPDIR")

try:
    found = []
    for name in os.listdir(root):
        if "-trace-" in name and name.endswith((".md", ".jsonl")):
            info = os.stat(name, dir_fd=root, follow_symlinks=False)
            check(info)
            found.append((info.st_mtime_ns, name, info))
    for number, (_, name, expected) in enumerate(sorted(found), 1):
        ext = name.rsplit(".", 1)[1]
        fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=root)
        with os.fdopen(fd, "rb") as report:
            info = os.fstat(report.fileno())
            check(info)
            if not os.path.samestat(expected, info):
                sys.exit("reports: the report changed before it could be read")
            with open(os.path.join(stage, f"{prefix}-{number}.{ext}"), "xb") as dest:
                shutil.copyfileobj(report, dest)
        print(number, ext, format(stat.S_IMODE(info.st_mode), "o"))
except OSError:
    sys.exit("reports: could not safely read and stage the run's reports")
finally:
    os.close(root)
PY
) || exit 1
        if [[ -z $reports ]]; then
          echo "reports $rest: none was written"
        else
          while read -r number ext mode; do
            publish "$out/$which-$scenario-$size-$rest-$number.$ext"
            echo "$out/$which-$scenario-$size-$rest-$number.$ext (written mode $mode)"
          done <<< "$reports"
        fi
        ;;
      clipfail)
        case $rest in
          on) : > "$run/clipboard-fail" ;;
          off) rm -f "$run/clipboard-fail" ;;
          *) echo "clipfail on|off, not $rest" >&2; exit 2 ;;
        esac
        ;;
      *) echo "unknown verb $verb in $file" >&2; exit 2 ;;
    esac
  done < "$file"
  # fx's guards run in the EXIT trap (cleanup), after the tmux server is gone.
}

main "$@"
