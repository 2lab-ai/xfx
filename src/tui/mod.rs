//! The Phase-1 TUI: a raw-mode shell that owns a band at the bottom of the
//! terminal's **normal** buffer.
//!
//! It is reached by `XFX_TUI=1` on a bare `xfx` and by nothing else, because it
//! is narrower than the line-oriented shell it sits beside; `docs/parity.md`
//! states exactly how much narrower. The UI thread here is the process's main
//! thread and it owns the terminal exclusively: nothing else writes a byte to
//! stdout, which is what makes "what is on the terminal is what this module
//! wrote" a property rather than a hope (`.prd/03-tui-port.md`).
//!
//! Startup has one order, and every step of it is there because the step before
//! it opens a window that the step itself closes:
//!
//! > **mask** -> **hook** -> **raw** -> **handlers** -> **announce**
//!
//! The signal mask goes on first, so no owned signal can be *taken* by a
//! default disposition while the terminal is being transformed. The panic hook
//! is armed next, against ownership recorded a statement earlier, so there is
//! no instant in which the terminal is raw with nothing behind a panic. Only
//! then does the terminal become raw. The handlers are installed after that --
//! inside `hold`, where a `sigaction` that fails travels back through the
//! restore instead of escaping above it -- and the mask lifts as they go on.
//! The mode set is announced last, because it is the first byte a terminal sees
//! and every path that could still fail is now behind a restore.
//!
//! The launch probe follows that order rather than joining it: only once the
//! terminal is raw can a `CSI 6n` be asked and its answer read back off
//! standard input, which is what tells the session where the shell's output
//! ends (see [`probe`]). The palette's own question
//! rides in the same write and the same read ([`theme`]), so the launch spends
//! one deadline rather than two.
//!
//! What the session then owns is a **band**: a divider, the composer, and a
//! hint row at the bottom of the screen, plus a row above the divider while a
//! turn is running ([`layout`], [`activity`]), repainted whole inside one
//! synchronized frame ([`frame`]) whenever something asks for one
//! ([`render_request`]), by a loop that waits on a fixed tick ([`event_loop`]).
//! Everything above the divider stays the terminal's own document.
//!
//! The screen those rows are measured against is standard **output**'s, because
//! that is where they are drawn; the line discipline is standard input's,
//! because that is where input arrives. [`term::window_size`] carries the whole
//! of that ruling, including what a session whose two ends are different
//! terminals gets instead of a cursor report.

use std::io::{self, IsTerminal, Write};

use deliver::Sink;
use std::os::fd::{AsFd, AsRawFd};
use std::process::ExitCode;
use std::time::Instant;

use crate::cli::{Cli, Command};

/// The variable that opts a bare invocation **out** of the TUI.
pub const TUI_ENV: &str = "XFX_TUI";

/// Whether this invocation is the one the TUI owns.
///
/// A bare `xfx` with a real terminal on both ends, which is what a bare `fx`
/// is upstream (`c1db919`: no flag, no variable). `XFX_TUI=0` is the one way
/// back to the line-oriented shell on a terminal; any other value, or none, is
/// the TUI. A subcommand or a pipe on either end is the line shell or an
/// ordinary command, unchanged.
pub fn should_run(cli: &Cli) -> bool {
    matches!(cli.command, Command::Interactive { .. })
        && process_env!("tui::should_run", var_os(TUI_ENV)).is_none_or(|value| value != "0")
        && io::stdin().is_terminal()
        && io::stdout().is_terminal()
}

/// Runs the TUI on the calling thread, which must be the process's main thread.
pub fn run_blocking(cli: Cli) -> ExitCode {
    /// Runs last, after whatever a session or its failure still had to say on
    /// the terminal, and on a panic's way out as well.
    struct LetGo;
    impl Drop for LetGo {
        fn drop(&mut self) {
            term::let_go();
        }
    }
    let _last = LetGo;
    // The session draws by moving the cursor, which such a terminal cannot do.
    // Refused first, as fx does, and not handed to the line shell
    // (`ensureInteractive`, `shell_runtime.zig:203-210@v0.0.21`, and
    // `app_entry_runtime.zig:227-230`).
    if env_exception!(var_os("TERM")).is_some_and(|term| term == "dumb") {
        return fail(
            "TERM=dumb can't show the interactive session; use xfx ask, or run xfx in a terminal \
             that supports cursor movement",
        );
    }
    theme::decide_colours(env_exception!(var_os("NO_COLOR")).as_deref());
    let (resume, bash_only) = match cli.command {
        Command::Interactive { resume, bash_only } => (resume, bash_only),
        _ => (None, false),
    };
    let mut config = match crate::app::load_config() {
        Ok(config) => config,
        Err(err) => return fail(&format!("{err}")),
    };
    config.bash_only = bash_only;
    // A profile fx refuses, before the terminal is taken and before a resume
    // looks for its session: upstream loads it after its terminal check and
    // before raw mode (`bootstrapInteractiveApp`,
    // `app_lifecycle.zig:851-883@481104fd`) and exits 1 naming the error.
    if let Some(refusal) = config.launch_refusal(crate::config::Launch::Interactive) {
        return fail(refusal);
    }
    let (code, restart) = match session(&config, resume.as_ref()) {
        Ok(exit) => (exit.code, exit.restart),
        Err(err) => (fail(&format!("{err}")), None),
    };
    // A panic the session outlived: its line waited for the terminal.
    crate::crash::say();
    match restart {
        Some(id) => start_over(&config, &id),
        None => code,
    }
}

/// Starts xfx again in the folder session `id` works in, which the picker's
/// question chose, with this launch's own flags (`relaunchInSessionFolder`,
/// `app_entry_runtime.zig`, `vercel-labs/fx` v0.0.21): one launch there reads
/// that folder's settings, instructions, skills and MCP servers, as any does.
/// The mode the person chose is in the profile, which it reads too. Returns
/// only when it could not, having said how to resume by hand.
fn start_over(config: &crate::config::RuntimeConfig, id: &str) -> ExitCode {
    let mut args = Vec::new();
    if config.bash_only {
        args.push("--bash-only");
    }
    args.extend(["--resume", id]);
    // Read again from the store, which has the path as it is; what the screen
    // showed was made inert.
    let folder = crate::session::SessionId::parse(id).and_then(|id| {
        let profile = config
            .profile_dir
            .as_deref()
            .unwrap_or(std::path::Path::new(""));
        crate::session::SessionStore::read_only(profile).folder(&id)
    });
    let (folder, problem) = match folder {
        Ok(folder) => {
            let problem = crate::process::start_over(&args, &folder);
            (folder.display().to_string(), problem.to_string())
        }
        Err(err) => ("the session's folder".to_string(), err.to_string()),
    };
    let args = args.join(" ");
    fail(&format!(
        "couldn't start again in {}: {}\nResume the session from that folder with:\nxfx {args}",
        sanitize::terminal_safe(&folder),
        sanitize::terminal_safe(&problem),
    ))
}

/// How a session that ran to its end left.
struct Exit {
    code: ExitCode,
    /// Upstream's way back in (`formatResumeHandoff`, `render.zig:964@v0.0.21`):
    /// the lines that name the session to resume, written to standard output
    /// once the terminal has been given back. `None` for a session with nothing
    /// to come back to ([`worker::Worker::resumable`]).
    handoff: Option<String>,
    /// The session to start again with, in its own folder ([`start_over`]).
    /// The one this leaves is saved and the picker lists it, so nothing names
    /// it then, as upstream's restart does not.
    restart: Option<String>,
}

/// Takes the terminal, holds it, and gives it back.
///
/// The two descriptors are named separately and stay separate: `termios` is
/// captured from -- and raw mode entered on -- the descriptor input arrives on,
/// while the mode sequences go to the one output leaves by. On an ordinary
/// invocation they are the same terminal; when they are not, restoring the
/// wrong one would leave the input raw.
fn session(
    config: &crate::config::RuntimeConfig,
    resume: Option<&crate::session::Selector>,
) -> io::Result<Exit> {
    // The matrix row for a startup that fails before the terminal is touched:
    // nothing has been captured, nothing has been set, and the exit must write
    // no restore bytes for state it never took.
    #[cfg(feature = "fault-injection")]
    if fault::injected(fault::Fault::BeforeRaw) {
        return Err(io::Error::other("the session store could not be opened"));
    }

    // A screen too small for a band is refused **before** the terminal is
    // touched, and that is the whole of the ordering argument: a refusal
    // discovered after raw mode would have to give a terminal back that it had
    // no reason to take, and a band painted onto a screen that cannot hold one
    // writes over the user's shell output and then clears it on the way out.
    let (rows, columns) = term::window_size();
    if layout::solve(rows, columns, layout::INITIAL_INPUT_ROWS).is_none() {
        return Err(io::Error::other(too_small(rows, columns)));
    }

    // The session `--resume` names, opened -- and locked -- **before** the
    // terminal is touched, for the reason the size refusal above is: an id
    // that names nothing, or a session another xfx is writing, is reported on
    // a terminal the user still has, rather than after a band was drawn and
    // taken down again for nothing.
    //
    // One that works in another folder is not opened: the band asks where to,
    // and nothing is written until the person has said ([`worker::Opened`]).
    let (resumed, elsewhere) = match resume
        .map(|selector| worker::Resumption::open(config, selector))
        .transpose()?
    {
        Some(worker::Opened::Session(resumed)) => (Some(*resumed), None),
        Some(worker::Opened::Elsewhere(session)) => (None, Some(session)),
        None => (None, None),
    };
    // The provider the session last recorded is the one it continues on, as
    // upstream's resume puts it back (`restoreRuntimePreferences`,
    // `app_session_runtime.zig:6147`), and the model with it, which only a
    // process override outranks; a session that recorded no provider goes on
    // with the configured one under the launch's rule -- the same rules as
    // `xfx ask --resume` (`app::resumed_model`), in
    // [`worker::Resumption::selection`]. The band and the
    // runtime both read the provider and the model from the configuration, so
    // they are restored there, once, for both of them.
    //
    // The effort and the speed switches the session recorded come back with
    // it whatever the profile says, as upstream's do
    // (`restoreRuntimePreferences`, `app_session_runtime.zig:6126-6175`, which
    // only a launch flag outranks -- xfx has none): they are the session's, and
    // the profile's are only what the last session left.
    let restored;
    let config = match &resumed {
        Some(resumed) => {
            let mut owned = config.clone();
            (owned.provider, owned.model) = resumed.selection(config, &config.model);
            // The Fast binding survives only for the selection this launch
            // was configured with: the session's provider, model and Fast
            // ([`worker::Resumption::keeps_fast_binding`]).
            owned.fast_mode_model_bound = config.fast_mode_model_bound
                && resumed.keeps_fast_binding(config.provider, &config.model, config.fast_mode);
            if let Some(settings) = resumed.settings() {
                owned.effort = settings.effort.clone();
                owned.fast_mode = settings.fast && !settings.ultrafast;
                owned.ultrafast_mode = settings.ultrafast;
            }
            restored = owned;
            &restored
        }
        None => config,
    };

    let stdin = io::stdin();
    let stdout = io::stdout();
    // Made before the terminal is taken and held until after it is given back,
    // and both halves are the reason it is here rather than beside the handler
    // installation it belongs to. Creating it on a terminal that is still
    // cooked makes a pipe this process cannot open an ordinary early return.
    // Outliving `hold` keeps the write end the handlers were handed pointing at
    // this pipe for as long as a handler can run, rather than at a descriptor
    // number the process has since closed and reused.
    let wakeup = signals::Wakeup::new()?;
    // Nothing that owns a signal may be delivered from here until the last
    // handler is installed. Without this the transition below has a window in
    // it: `enter_raw` makes the terminal raw, and until `signals::install` runs
    // -- one `sigaction` at a time -- a `SIGTERM` finds the default
    // disposition and kills xfx with the terminal still raw and nothing left to
    // put it back. The token is consumed by `install` and by nothing else, so
    // the ordering is the compiler's to keep; dropping it early on a failed
    // `capture` restores the mask this thread arrived with.
    let blocked = signals::block_owned()?;
    let saved = term::capture(stdin.as_fd())?;
    let tmux = term::under_tmux();
    // Ownership is recorded, and the panic hook armed, **before** the terminal
    // becomes raw -- so that there is no instant in which the terminal is raw
    // and nothing is behind a panic. The alternative was to prove that the two
    // statements between an earlier `enter_raw` and this hook could not panic,
    // and a proof that has to be re-done by every future edit is not one worth
    // having.
    //
    // Arming it early costs only this: a panic in the sliver before `enter_raw`
    // now writes the *abnormal* restore for screen state that was never set,
    // and puts back a `termios` the terminal already has. Both are harmless --
    // the escape sequence is upstream's deliberately defensive one
    // (`app_lifecycle.zig:36-38`), written on an exit that by definition does
    // not know what is on the screen, and the `tcsetattr` is a no-op. A raw
    // terminal nobody will cook again is not harmless, which is the trade.
    term::adopt(
        stdin.as_fd().as_raw_fd(),
        stdout.as_fd().as_raw_fd(),
        saved.clone(),
        tmux,
    );
    panic::install_hook();
    term::enter_raw(stdin.as_fd(), &saved)?;

    // The band is made here rather than in `hold` for one reason: the row the
    // exit clears from is the top of what the band **painted**, and the band is
    // the only thing that knows whether it painted anything. A session that
    // left before its first frame -- a Ctrl-D that shared a read with the
    // cursor report, or a startup that failed on this side of raw mode -- hands
    // back `None`, and the exit moves no cursor and erases nothing, exactly as
    // it did before there was a band at all. Made before the failure paths
    // below so that every one of them asks the same question.
    let mut band = frame::Band::new();

    // The matrix row for a panic on a thread that owns nothing. It has to be
    // taken while the terminal is raw, because "the hook left the terminal
    // alone" is only a claim about a terminal that was in a state to be left.
    #[cfg(feature = "fault-injection")]
    if fault::injected(fault::Fault::NonOwnerPanic) {
        fault::panic_off_the_ui_thread();
    }
    // The matrix row for a startup that fails on the far side of raw mode, and
    // the rule this whole hook exists for: a failure after raw mode restores
    // before it reports. The `?` is the restore's own failure, not an escape
    // around it -- `shutdown` has already run either way.
    #[cfg(feature = "fault-injection")]
    if fault::injected(fault::Fault::AfterRaw) {
        term::shutdown(band.painted_top(), band.on_alternate(), band.screen_size())?;
        return Err(io::Error::other("the poll set could not be created"));
    }
    // The matrix row for a panic while the terminal is raw. It unwinds past
    // every restore below, which is the point: only the hook can answer it.
    #[cfg(feature = "fault-injection")]
    if fault::injected(fault::Fault::UiFrame) {
        panic!("a frame commit failed");
    }

    // The terminal is raw from here on, and `term::shutdown` is the only thing
    // that gives it back, so this function must not return before it runs --
    // no `?`, no early return. Everything that can fail happens inside `hold`,
    // which reports its failure rather than escaping with it.
    let held = hold(
        config, tmux, &wakeup, blocked, &mut band, resumed, elsewhere,
    );
    // The plane the terminal is really on, asked of the band rather than of the
    // session: `event_loop::shut_down` gives an approval screen back in one
    // frame on every way out of the loop, so this is `false` on every ordinary
    // exit -- and it is the backstop for one that never reached the loop at
    // all. Conditional, because `RESTORE` deliberately carries no `1049l`: an
    // exit that reset a buffer it never took would swap in, on a terminal that
    // models one, a screen its user was not looking at.
    let restored = term::shutdown(band.painted_top(), band.on_alternate(), band.screen_size());
    // The terminal is back, so the signals go back too -- before `wakeup` is
    // dropped, because the handlers were handed its write end and outlive it.
    signals::release();
    signals::let_go_on_death();
    // The first failure wins, and the restore was attempted either way: a
    // screen error that happened while xfx still had the terminal is the one
    // worth reporting, and a terminal left raw is worse than either.
    let result = held.and_then(|code| restored.map(|()| code));
    // P3-DIAGNOSTIC: a restoration attempt was already made, either way, by
    // the two lines above -- `term::shutdown` itself can return `Err`, so
    // this is a report written *after that attempt*, not a guarantee the
    // termios or the parser state actually came back. `diagnostic::report`
    // is itself a no-op for anything it did not mark, so an ordinary
    // provider or I/O error is never relabeled and an unmarked failure never
    // touches -- or overwrites -- an existing report. A report write that
    // fails must not replace the result this session is about to return
    // with; the only thing it may add is one fixed line on stderr, written
    // best-effort so a broken stderr cannot itself panic on the way out --
    // because "the report itself could not be saved" and "the report was
    // saved but says the session failed" must never be confused with each
    // other.
    if let Err(err) = &result {
        if diagnostic::report(config, err).is_err() {
            let _ = writeln!(
                io::stderr(),
                "xfx: could not save a diagnostic report for this failure"
            );
        }
    }
    // The way back in, on a terminal that is the user's again: upstream writes
    // it to standard output after the restore (`app_entry_runtime.zig:424-438`),
    // so it lands under the document the band floated beneath, on the row the
    // exit's own cleanup left the cursor on. Best effort, as upstream's is: a
    // standard output that will not take it changes nothing about how the
    // session ended.
    result.inspect(|exit| {
        if let Some(line) = &exit.handoff {
            let mut stdout = io::stdout();
            let _ = stdout
                .write_all(line.as_bytes())
                .and_then(|()| stdout.flush());
        }
    })
}

/// Why a screen cannot hold a band, in the words the refusal is reported in.
fn too_small(rows: u16, columns: u16) -> String {
    let (min_rows, min_columns) = (layout::MIN_ROWS, layout::MIN_COLS);
    format!(
        "this terminal is {rows}x{columns}, which is too small for xfx's band; \
         it needs at least {min_rows} rows and {min_columns} columns"
    )
}

/// Holds the terminal for the length of the session.
///
/// Installs the signal handlers, writes the mode set, and then reads until the
/// user leaves. Its failures are returned rather than acted on, because the
/// caller owns the restore.
///
/// The handlers are installed here rather than next to `term::adopt`, where
/// they logically belong, for one reason: `sigaction` can fail, and a `?` above
/// the caller's `hold`/`shutdown` pair would return with the terminal raw and
/// no restore behind it. Installed here the failure travels back through that
/// restore like every other one. It is still the first thing the session does,
/// and the caller's [`signals::block_owned`] token -- passed through to be
/// consumed here -- means the delay costs nothing: no owned signal can be
/// delivered until this call has returned.
fn hold(
    config: &crate::config::RuntimeConfig,
    tmux: bool,
    wakeup: &signals::Wakeup,
    blocked: signals::Blocked,
    band: &mut frame::Band,
    resumed: Option<worker::Resumption>,
    elsewhere: Option<session_picker::ListedSession>,
) -> io::Result<Exit> {
    // **Before `install`, and that is the whole of the ordering.** A new thread
    // inherits the creating thread's signal mask, and the mask is still the
    // whole of `block_owned`'s here -- `install` is what lifts the death
    // signals from it. So the runtime thread starts with `SIGINT`, `SIGTERM`,
    // `SIGHUP` and `SIGTSTP` all blocked and can never be the thread the kernel
    // picks to deliver one to, which is what keeps the handlers, the restore
    // and the stop/resume dance the UI thread's alone. Task 3 recorded that
    // constraint against whichever task added the process's second thread; this
    // is that thread.
    //
    // The `?` is safe above the caller's restore for the reason every other
    // failure in this function is: `hold` reports, and `session` restores.
    // Nothing has been spawned yet when it fires.
    let cancel = bridge::Cancellation::new(crate::gateway::CancelToken::new());
    // Read before the session goes to the runtime thread, which is the only
    // place it lives from then on: what the saved session replays as, built
    // from the state the open already read, with no read of its own.
    // The band is built from this configuration, with the provider the
    // session continues on already in it; what it still has to say is
    // whether that provider can authenticate ([`worker::unauthenticated`]),
    // and whether the session's model was one it could not restore
    // ([`worker::Resumption::replaces_model`]; the restore above changed the
    // provider and the model, not the sources the rule reads).
    let replay = resumed.as_ref().map(|resumed| {
        let mut replay = resumed.hydration();
        replay.unauthenticated = worker::unauthenticated(config);
        replay.model_replaced = resumed.replaces_model(config);
        replay
    });
    let goal = resumed
        .as_ref()
        .and_then(worker::Resumption::unfinished_goal);
    let (mut worker, mut events) = worker::spawn(config.clone(), cancel.clone(), resumed)?;

    // The block lifts inside `install`, so anything held across the transition
    // is delivered there. A held `SIGTSTP` is the case that has to be answered
    // here: it stops the process on the way out of `install`, and the stop
    // handler cooked the terminal before it did. Waiting for the read loop to
    // notice would not work -- it only consults the flag on an `EINTR`, and
    // nothing has been read yet, so no `EINTR` is coming -- and announcing
    // first would put a session that believes it is raw on a cooked terminal.
    let held = signals::install(wakeup, blocked)?;
    if held.stopped_before_the_session_began() {
        resume(tmux)?;
    } else {
        announce(tmux)?;
    }

    // Where the shell left the cursor decides which row the session starts on,
    // and how big the screen is decides where the band goes. Both are measured
    // here, after the mode set and before anything is
    // drawn, for the same reason the handler installation is: they read and
    // write, either can fail, and a failure inside `hold` travels back through
    // the caller's restore instead of escaping above it with the terminal still
    // raw.
    //
    // The palette's question rides along with them, for the same reason and one
    // more of its own: the background query and the cursor report share a
    // single write and a single read, so a terminal that answers neither waits
    // once rather than twice ([`theme::QUERY`]).
    //
    // Read here rather than inside the closure because the answer decides
    // whether the *question* is asked at all: a user who set `XFX_THEME` has
    // decided, and a decided session must not spend a deadline -- or put a
    // query on a terminal -- to be told something it will ignore.
    let env_theme = process_env!("tui::hold", var(theme::ENV)).ok();
    // The same answer twice over, which is why it is read once: a session the
    // user decided for asks the terminal nothing at launch **and** ignores what
    // the terminal volunteers afterwards. The second half travels to the shell
    // as a constructor argument rather than as a variable the shell reads for
    // itself, so `super::shell` touches no environment and a case about a
    // locked session sets no global.
    let theme_locked = theme::decided(env_theme.as_deref());
    let ask_background = !theme_locked;
    let mut cursor = probe::CursorProbe::new();
    // What the launch keeps free under its start: a resume has no welcome.
    let reserve = if replay.is_some() {
        0
    } else {
        probe::STARTUP_BODY_ROWS
    };
    let answered_where = std::cell::Cell::new(false);
    let screen = settle_screen(
        || {
            let reply = cursor.read_reply(ask_background, Instant::now() + probe::DEADLINE)?;
            answered_where.set(reply.is_some());
            let (rows, columns) = term::window_size();
            let cursor_row = reply.map(|(row, column)| probe::start_row(row, column, rows));
            Ok(Screen {
                cursor_row,
                rows,
                columns,
            })
        },
        |screen| push_scrollback(screen, reserve),
        signals::take_winch,
    )?;

    // Solved from the screen the push settled on rather than from the one the
    // caller refused on: those are the same numbers on every ordinary launch,
    // and a resize in between is exactly the case `settle_screen` exists to
    // answer.
    let geometry = layout::solve(screen.rows, screen.columns, layout::INITIAL_INPUT_ROWS)
        .ok_or_else(|| io::Error::other(too_small(screen.rows, screen.columns)))?;

    // What the user typed while the query was in flight was read by the probe,
    // off a terminal that was already raw, and no second read will produce it
    // again. It is handed to the loop, which routes it exactly as it routes
    // anything read afterwards: a Ctrl-D is a Ctrl-D whichever read happened to
    // take it.
    let deferred = cursor.take_deferred();

    // Settled after the probe, because the terminal's own answer is the middle
    // of the three sources and it is not in hand until the read is over. The
    // environment is read here rather than in `theme` so that every variable
    // this session consults is named on one screen.
    // The variable some terminals export their foreground and background
    // indices in (`theme_detection.zig:31`).
    let colorfgbg = env_exception!(var("COLORFGBG")).ok();
    // The variable a terminal claims 24-bit colour in
    // (`theme_protocol.zig:44-48`), which reaches the Ultra mark alone
    // (`theme::ultra_marker`).
    let colorterm = env_exception!(var("COLORTERM")).ok();
    // The variable a terminal names itself in (`theme_protocol.zig:49-51`).
    let term_program = env_exception!(var("TERM_PROGRAM")).ok();
    let answered = cursor.background().and_then(theme::parse_osc11);
    let (pinned, exported) = (env_theme.as_deref(), colorfgbg.as_deref());
    if let Some(mode) = theme::measured(pinned, answered, exported) {
        crate::process::terminal_background(mode == theme::Mode::Light);
    }
    let palette = theme::Palette {
        mode: theme::detect(pinned, answered, exported),
    };

    // The window title is the shell's to decide (`Shell::take_title`) and
    // goes out with the first frame rather than from here: a title written
    // outside a frame is a second writer on a terminal this module owns
    // exclusively, and the band is the writer. The push that makes the user's
    // own title borrowable rather than taken is in the mode set
    // (`term::PUSH_TITLE`), which `announce` has already written above.
    // Sized now rather than by the first frame: the welcome line is a document
    // row written before any frame, and a band whose record of the screen is
    // still 0x0 when it lands keeps no record of it -- so a later theme report
    // would find nothing on row 1 to recolour.
    band.invalidate(geometry.rows, geometry.cols);

    let mut shell = shell::Shell::new(config, geometry, palette, theme_locked, worker.handle());
    // The rows above the session's first are the shell's, and the band floats
    // under them (`initViewportWithReservedRows`,
    // `app_lifecycle.zig:875@v0.0.21`).
    shell.document_landed(u32::from(origin(&screen, reserve).row - 1));
    shell.set_ultra_marker(theme::ultra_marker(
        colorterm.as_deref(),
        term_program.as_deref(),
    ));
    if answered_where.get() {
        shell.answers_where_the_cursor_is();
    }
    open(&mut shell, config, replay, goal);
    if let Some(session) = elsewhere {
        shell.ask_folder(session);
    }
    let ran = event_loop::run(
        &mut shell,
        band,
        &event_loop::Launch {
            wakeup,
            held: &held,
            tmux,
            deferred: &deferred,
        },
        &mut worker,
        &mut events,
    );
    // However the session ended: the last words typed are kept.
    shell.keep_last_draft();
    let code = ran?;
    // The session's MCP servers stop with it, each by its own process group
    // ([`crate::mcp::McpRuntime::shutdown`]): a server that ignores the end of
    // its input is not left running after the person has gone.
    worker.handle().mcp().shutdown();
    // Asked of the worker after the loop, because the loop's exit is what
    // joined the thread that knows ([`worker::Worker::resumable`]); formatted
    // by the shell, because the palette and the width are its.
    let restart = shell.take_restart();
    let handoff = worker
        .resumable()
        .filter(|_| restart.is_none())
        .map(|id| shell.resume_handoff(id));
    Ok(Exit {
        code,
        handoff,
        restart,
    })
}

/// The session as the launch hands it to the loop, before its first frame:
/// the document it starts with, the launch's notices, and the `@` index's
/// walk. Upstream's `runInteractiveWithDeps` (`app_entry_runtime.zig:
/// 302-343@481104fd`) builds the app -- `App.init`, which resumes -- then
/// starts the index's walk, and only then runs the loop that paints.
fn open(
    shell: &mut shell::Shell,
    config: &crate::config::RuntimeConfig,
    replay: Option<hydration::Hydration>,
    goal: Option<notice::Notice>,
) {
    // A resumed launch writes no welcome line, as upstream's does not
    // (`app_bootstrap_runtime.zig:619`): the session's own notice and turns
    // are the document, on the screen the launch's push left.
    match replay {
        Some(replay) => {
            shell.hydrate(replay, false);
            if let Some(goal) = goal {
                shell.apply(bridge::UiEvent::Notice(goal).made_inert());
            }
        }
        None => {
            shell.welcome();
            shell.session_assembled();
        }
    }
    shell.keep_drafts_in(config.profile_dir.as_deref());
    // Fresh or resumed, as upstream's launch says them either way
    // (`app_bootstrap_runtime.zig:666-687`).
    shell.config_issues(config);
    shell.history_unavailable();
    // The `@` index's walk, fresh or resumed, as upstream's launch starts it
    // whatever `resume_requested` says (`startFileIndex`,
    // `app_entry_runtime.zig:334`; that flag gates only the warmup, `:330`):
    // the session's first `@` finds it under way or whole.
    shell.start_file_index();
}

/// The one measurement a launch is computed from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Screen {
    /// The row the shell left the cursor on, one-based -- or the one under it,
    /// when the cursor was past the first column ([`probe::start_row`]).
    ///
    /// `None` when nobody can say: the terminal did not answer, or was resized
    /// through every measurement of it.
    cursor_row: Option<u16>,
    rows: u16,
    columns: u16,
}

/// How many times a launch will measure and push before it gives up on
/// settling.
const MEASUREMENTS: usize = 3;

/// Measures the screen and pushes what has to make room for the launch into
/// scrollback, **as one transaction**.
///
/// The launch reads two numbers -- where the cursor is, and how big the screen
/// is -- and computes the scrollback push and the band's geometry from both. A
/// `SIGWINCH` invalidates both: the terminal reflows, the cursor moves, and a
/// push aimed at the bottom row of the screen that *was* scrolls the wrong
/// amount of the screen that *is*. **Nothing else re-runs the push**, and that
/// is still true now that resize is implemented: the event loop debounces a
/// later `SIGWINCH` and re-solves the band from it (Phase 2 item 12,
/// `event_loop::resolve_resize`), but re-solving a band is not the same act as
/// pushing the shell's output above it -- a push is a scroll, it cannot be
/// taken back, and only a launch has anything to push. So the launch race is
/// the launch's to close, here, and the whole of it.
///
/// Closing it means the validation has to cover the **push**, not just the
/// measurement, and it has to cover *every* push including the last:
///
/// * A resize *during the measurement* is the cheap case. Nothing has been
///   written, so there is nothing to compensate for: measure again.
/// * A resize *during a push* is the one a measurement-only check misses. The
///   push cannot be taken back -- those rows are in the terminal's scrollback
///   now -- but it can be **repeated**, and repeating it is safe in the only
///   direction that matters: the next one is computed from where the cursor is
///   then. Pushing more than was needed costs rows that are still in
///   scrollback; pushing less opens the band on top of the shell's own output.
/// * The **last** attempt gets the reading that assumes the worst -- the cursor
///   treated as being on the bottom row, so the most a launch can need is
///   pushed -- and is still post-checked like every other one. A final push
///   that returned unchecked would hand back a geometry the flag had already
///   invalidated, and the push it was computed from would be the one thing
///   nothing downstream can repair: the loop would re-solve the band on the
///   next tick, correctly, on top of rows the launch had already scrolled by
///   the wrong amount.
///
/// Every turn reads the flag with `take_winch`, so a resize this function
/// compensates for is **consumed** here rather than left for the loop to
/// answer a second time -- which would cost a whole repaint for a screen that
/// has not changed since the geometry above was solved from it.
///
/// **When even the last attempt is invalidated, the launch claims nothing.** It
/// takes one fresh measurement for the geometry, consumes the flag with it, and
/// reports the cursor unknown -- pushing nothing further, because every
/// number it has about what is on that screen has been contradicted. That is
/// the one path on which xfx may open its band over rows the shell wrote, and
/// it is still the safe side of the trade: a push computed from numbers already
/// known to be wrong scrolls the wrong amount, which can cover the same rows
/// *and* tear the alignment of everything it did move. It takes a terminal
/// being resized continuously through the whole launch to reach, and the next
/// launch measures a screen that has stopped moving.
///
/// The sampler, the push, and the flag are parameters because a `SIGWINCH`
/// cannot honestly be made to land inside a real hundred-millisecond launch
/// window on demand. The ordering is therefore proven against injected ones
/// (`tests` below); the real screen, the real push, and the real flag are wired
/// in by the three lines in `hold` above, and nothing else calls this.
fn settle_screen(
    mut sample: impl FnMut() -> io::Result<Screen>,
    mut push: impl FnMut(&Screen) -> io::Result<()>,
    mut resized: impl FnMut() -> bool,
) -> io::Result<Screen> {
    // Whatever the flag remembers from before the first sample is about a
    // screen this call is about to measure for itself.
    resized();
    for attempt in 1..=MEASUREMENTS {
        let mut screen = sample()?;
        if resized() {
            // It changed while it was being measured. Nothing has been written
            // yet, so there is nothing to compensate for: measure again.
            continue;
        }
        if attempt == MEASUREMENTS {
            // The last word xfx gets, so it is the one that assumes the least
            // about what survived.
            screen.cursor_row = Some(screen.rows);
        }
        push(&screen)?;
        if !resized() {
            return Ok(screen);
        }
        // It changed while the push was on the wire. Nothing about this screen
        // can be claimed any more, so the next attempt starts from a fresh one.
    }
    let mut screen = sample()?;
    resized();
    screen.cursor_row = None;
    Ok(screen)
}

/// Scrolls into scrollback what of the shell's output leaves the launch fewer
/// than `reserve` rows under its start.
///
/// The amount lives in [`probe::launch_origin`] and the mechanics in
/// [`probe::push_lines`], against a writer it is handed, so that what the push
/// does to a screen is a test rather than a claim; this hands it the real one.
/// Nothing is erased here -- what leaves the top of the screen goes into the
/// terminal's own scrollback, where the user can still reach it.
fn push_scrollback(screen: &Screen, reserve: u16) -> io::Result<()> {
    probe::push_lines(
        &mut deliver::RawTty::stdout(),
        origin(screen, reserve).push,
        screen.rows,
        screen.columns,
    )
}

/// Where the launch on `screen` starts, and what it pushes to start there
/// ([`probe::launch_origin`]), against the document rows a band at the bottom
/// of that screen leaves.
fn origin(screen: &Screen, reserve: u16) -> probe::Origin {
    let content_bottom = layout::solve(screen.rows, screen.columns, layout::INITIAL_INPUT_ROWS)
        .map_or(screen.rows, |geometry| geometry.content_bottom);
    probe::launch_origin(screen.cursor_row, content_bottom, reserve)
}

/// Announces the session on the wire.
///
/// The interactive mode set is the first byte a terminal sees from the TUI, and
/// the acceptance suite waits on part of it, so "the session is up" and "these
/// bytes were written" are the same event. One function, so the ordinary path
/// and the resume path cannot drift apart.
fn announce(tmux: bool) -> io::Result<()> {
    let modes = if tmux {
        term::MODE_SET_TMUX
    } else {
        term::MODE_SET
    };
    check_announced(modes.as_bytes(), tmux)?;
    // The same counted emit every later byte of the session goes out through,
    // and it starts here: from this call until the restore there is no buffered
    // writer on this terminal at all, so there is never a vector the session
    // believes it wrote that is still sitting in a buffer.
    deliver::RawTty::stdout()
        .emit(modes.as_bytes())
        .map_err(deliver::Emit::into_error)
}

/// What the mode set leaves behind, declared as state rather than read back out
/// of the constant being written.
///
/// A mode this session turns on and never gives back, or a title stack pushed
/// twice, is a terminal the user is left holding after xfx has gone.
fn check_announced(bytes: &[u8], tmux: bool) -> io::Result<()> {
    check::preflight(
        // A mode sequence moves no cell, so the model needs no screen: anything
        // in this vector that touched one is refused.
        &check::TerminalModel::seed_modes(
            1,
            1,
            check::ModeSet::fresh(),
            0,
            check::PlaneKind::Primary,
        ),
        bytes,
        &check::Declared::new(
            check::Intent::Modes {
                modes: check::ModeSet::announced(tmux),
                // The window title the terminal's own user set, pushed onto its
                // title stack so the one this session sets is borrowed rather
                // than taken.
                title_stack: 1,
                plane: check::PlaneKind::Primary,
                cursor_visible: None,
                // The mode set reports nothing: the loop's first tick does.
                clears_status: false,
            },
            check::Footprint::none(check::PlaneKind::Primary),
        ),
    )?;
    Ok(())
}

/// What a SIGCONT means, done on the UI thread where it is allowed to allocate.
///
/// Order matters: reinstall the handler first, because the window in which a
/// second `SIGTSTP` would hit the default disposition is open until it is
/// closed (`app_lifecycle.zig:609-620,646-656`). Doing it before raw mode is
/// re-entered is also what keeps that window from needing a mask of its own:
/// the terminal is cooked for the whole of it.
// Called from `event_loop::collect_facts`, which is where every fact the loop
// wakes up to is turned into work, and once from `hold` for a session that was
// stopped before it ever waited.
fn resume(tmux: bool) -> io::Result<()> {
    signals::install_tstp()?;
    let stdin = io::stdin();
    // Re-captured rather than remembered: the shell may have changed the
    // terminal while this process was stopped. The write-once original stays
    // what it was -- that is what a handler restores to.
    let current = term::capture(stdin.as_fd())?;
    term::enter_raw(stdin.as_fd(), &current)?;
    announce(tmux)
}

/// Reports a failure that stopped the TUI, on a terminal that is still cooked.
fn fail(message: &str) -> ExitCode {
    let _ = writeln!(io::stderr(), "xfx: {message}");
    ExitCode::FAILURE
}

mod activity;
mod approval;
mod approval_amendment;
mod approval_readiness;
mod approval_screen;
pub(crate) mod approval_view;
mod arg_lists;
mod blocks;
mod bridge;
mod check;
mod clipboard_image;
mod compaction;
mod copy;
mod credits_ask;
mod deliver;
mod diagnostic;
mod drafts;
mod drawn_wider;
mod edit_history;
mod editor;
mod effort_menu;
mod entity;
mod event_loop;
#[cfg(feature = "fault-injection")]
pub(crate) mod fault;
mod file_index;
mod file_picker;
mod fork_menu;
mod frame;
mod freeform;
mod full_transcript;
mod fuzzy_match;
mod gesture;
mod grid;
mod held_skills;
mod help_menu;
mod hint;
mod history;
mod hydration;
mod hyperlink;
mod image_paths;
mod info_panel;
mod inline_completion;
mod input;
mod layout;
mod marks;
mod mcp_args;
mod mcp_menu;
mod menu_frame;
mod model_column;
mod model_menu;
mod model_search;
mod notice;
mod pacer;
mod panic;
mod paste;
mod permissions;
mod picker;
mod probe;
mod program_status;
mod prose;
mod provider_picker;
mod question;
mod recall;
mod render_request;
mod resized;
mod retry;
mod router;
mod rule_confirm;
pub(crate) mod running_commands;
pub(crate) mod sanitize;
mod session_picker;
mod settings;
mod shell;
mod signals;
mod skills_menu;
mod sound;
mod speed_save;
mod status_note;
pub(crate) mod statusline;
mod term;
mod theme;
mod titles;
mod toolgroup;
mod trace;
mod transcript;
mod usage_menu;
mod worker;
mod workspace_menu;
pub(crate) mod wrap;

#[cfg(test)]
mod tests {
    use super::*;

    use std::cell::{Cell, RefCell};

    /// What the launch did, in order.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Step {
        Measured(Screen),
        Pushed(Screen),
    }

    /// A screen that answers with a scripted set of samples and a scripted set
    /// of resize answers, and records every measurement and every push.
    ///
    /// The order is the whole property: a push that ran against a sample the
    /// flag had already invalidated, and a push that was never re-checked after
    /// the flag went up underneath it, both produce a `Screen` and differ only
    /// in what they did to the terminal on the way.
    struct Launch {
        samples: Vec<Screen>,
        taken: Cell<usize>,
        /// One answer per `resized()` call, in order. The first is the clearing
        /// read `settle_screen` makes before its first sample.
        resizes: Vec<bool>,
        asked: Cell<usize>,
        steps: RefCell<Vec<Step>>,
    }

    impl Launch {
        fn new(samples: &[Screen], resizes: &[bool]) -> Self {
            Self {
                samples: samples.to_vec(),
                taken: Cell::new(0),
                resizes: resizes.to_vec(),
                asked: Cell::new(0),
                steps: RefCell::new(Vec::new()),
            }
        }

        fn measure(&self) -> io::Result<Screen> {
            let taken = self.taken.get();
            self.taken.set(taken + 1);
            let screen = *self
                .samples
                .get(taken)
                .unwrap_or_else(|| panic!("the launch took {} samples", taken + 1));
            self.steps.borrow_mut().push(Step::Measured(screen));
            Ok(screen)
        }

        fn push(&self, screen: &Screen) -> io::Result<()> {
            self.steps.borrow_mut().push(Step::Pushed(*screen));
            Ok(())
        }

        fn resized(&self) -> bool {
            let asked = self.asked.get();
            self.asked.set(asked + 1);
            *self
                .resizes
                .get(asked)
                .unwrap_or_else(|| panic!("the launch read the resize flag {} times", asked + 1))
        }

        fn settle(&self) -> io::Result<Screen> {
            settle_screen(
                || self.measure(),
                |screen| self.push(screen),
                || self.resized(),
            )
        }

        fn steps(&self) -> Vec<Step> {
            self.steps.borrow().clone()
        }

        fn pushes(&self) -> Vec<Screen> {
            self.steps()
                .into_iter()
                .filter_map(|step| match step {
                    Step::Pushed(screen) => Some(screen),
                    Step::Measured(_) => None,
                })
                .collect()
        }

        /// Requires that the whole script was used.
        ///
        /// Not tidiness: a trailing answer nobody read is a flag nobody
        /// checked, which is exactly the defect these cases exist to pin. The
        /// fake panics loudly when the script runs *short*, so between the two
        /// the number of reads is nailed from both sides.
        fn assert_script_spent(&self) {
            assert_eq!(
                self.asked.get(),
                self.resizes.len(),
                "the launch left {} resize answer(s) unread, so a flag it should \
                 have checked went unchecked",
                self.resizes.len() - self.asked.get()
            );
            assert_eq!(
                self.taken.get(),
                self.samples.len(),
                "the launch left a scripted sample unused"
            );
        }
    }

    fn screen(cursor_row: u16, rows: u16) -> Screen {
        Screen {
            cursor_row: Some(cursor_row),
            rows,
            columns: 80,
        }
    }

    #[test]
    fn a_quiet_launch_measures_once_and_pushes_once() {
        let launch = Launch::new(&[screen(7, 24)], &[false, false, false]);
        assert_eq!(launch.settle().expect("settle"), screen(7, 24));
        assert_eq!(
            launch.steps(),
            vec![Step::Measured(screen(7, 24)), Step::Pushed(screen(7, 24))]
        );
        launch.assert_script_spent();
    }

    #[test]
    fn a_resize_during_the_measurement_is_answered_before_anything_is_pushed() {
        // The cheap half of the race: the numbers describe a screen that no
        // longer exists, and nothing has been written yet, so the stale sample
        // must never reach the push at all.
        let launch = Launch::new(
            &[screen(7, 24), screen(11, 40)],
            &[false, true, false, false],
        );
        assert_eq!(launch.settle().expect("settle"), screen(11, 40));
        assert_eq!(
            launch.steps(),
            vec![
                Step::Measured(screen(7, 24)),
                Step::Measured(screen(11, 40)),
                Step::Pushed(screen(11, 40)),
            ],
            "the launch pushed against a screen it had already been told was gone"
        );
        launch.assert_script_spent();
    }

    #[test]
    fn a_resize_during_the_push_is_compensated_for_by_pushing_again() {
        // The half a measurement-only check misses. The push is on the wire
        // when the terminal reflows: it cannot be taken back, so it is redone
        // against the screen that exists, and the geometry the caller gets is
        // the one that last push agrees with.
        let launch = Launch::new(
            &[screen(7, 24), screen(11, 40)],
            &[false, false, true, false, false],
        );
        assert_eq!(launch.settle().expect("settle"), screen(11, 40));
        assert_eq!(
            launch.steps(),
            vec![
                Step::Measured(screen(7, 24)),
                Step::Pushed(screen(7, 24)),
                Step::Measured(screen(11, 40)),
                Step::Pushed(screen(11, 40)),
            ],
            "a resize that landed while the push was on the wire was never made good"
        );
        launch.assert_script_spent();
    }

    #[test]
    fn the_last_attempt_takes_the_cursor_for_the_bottom_row_and_is_checked_like_the_others() {
        // Two attempts lost to resizes during their pushes, and a third that
        // settles. The third gets the reading that assumes the worst -- the
        // cursor on the bottom row, which the most is pushed for -- and is
        // still post-checked, which is what lets it return at all.
        let launch = Launch::new(
            &[screen(7, 24), screen(11, 40), screen(3, 50)],
            &[false, false, true, false, true, false, false],
        );
        let settled = launch.settle().expect("settle");
        assert_eq!(settled, screen(50, 50), "the last attempt guessed");
        assert_eq!(
            launch.pushes(),
            vec![screen(7, 24), screen(11, 40), screen(50, 50)]
        );
        launch.assert_script_spent();
    }

    #[test]
    fn a_resize_during_the_final_push_is_never_returned_as_a_settled_screen() {
        // The case an unchecked final push hides. All three attempts are lost,
        // the third while its push is on the wire -- so the
        // geometry that push was computed from is already contradicted, and
        // returning it would hand the band numbers the flag has invalidated
        // *and* leave the loop to take that flag and drop it.
        let launch = Launch::new(
            &[screen(7, 24), screen(11, 40), screen(3, 50), screen(9, 30)],
            &[false, false, true, false, true, false, true, false],
        );
        let settled = launch.settle().expect("settle");
        assert_eq!(
            (settled.rows, settled.columns),
            (30, 80),
            "the launch returned the screen its last push was aimed at, which \
             the flag had already contradicted"
        );
        assert_eq!(
            settled.cursor_row, None,
            "a launch that could not settle still claimed to know what was \
             above the cursor"
        );
        assert_eq!(
            launch.pushes().last().copied(),
            Some(screen(50, 50)),
            "nothing may be pushed against a screen measured after every \
             number about it was contradicted"
        );
        launch.assert_script_spent();
    }

    #[test]
    fn a_launch_that_can_never_be_measured_pushes_nothing_and_claims_nothing() {
        // A window being dragged for the whole launch: every measurement is
        // contradicted before anything can be written against it, so nothing
        // ever is. The band opens on the freshest geometry there is, and the
        // record says the cursor row is unknown rather than inventing one.
        let launch = Launch::new(
            &[screen(7, 24), screen(11, 40), screen(3, 50), screen(9, 30)],
            &[true, true, true, true, true],
        );
        let settled = launch.settle().expect("settle");
        assert_eq!((settled.rows, settled.columns), (30, 80));
        assert_eq!(settled.cursor_row, None);
        assert!(
            launch.pushes().is_empty(),
            "the launch scrolled a screen it had no valid measurement of: {:?}",
            launch.steps()
        );
        launch.assert_script_spent();
    }

    #[test]
    fn the_geometry_a_launch_returns_is_always_its_most_recent_measurement() {
        // The property behind every case above, asserted as one: whatever the
        // flag does, the band is solved from the last screen the launch
        // measured -- never from an older one the flag has since contradicted.
        // And whenever the launch pushed at all, its last push agrees with what
        // it returned, unless it is the degraded reading that pushes nothing.
        for resizes in [
            vec![false, false, false],
            vec![false, true, false, false],
            vec![false, false, true, false, false],
            vec![true, false, false, false],
            vec![false, false, true, false, true, false, false],
            vec![false, false, true, false, true, false, true, false],
            vec![true, true, true, true, true],
        ] {
            let launch = Launch::new(
                &[screen(7, 24), screen(11, 40), screen(3, 50), screen(9, 30)],
                &resizes,
            );
            let settled = launch.settle().expect("settle");
            let last_measured = launch
                .steps()
                .into_iter()
                .filter_map(|step| match step {
                    Step::Measured(screen) => Some(screen),
                    Step::Pushed(_) => None,
                })
                .next_back()
                .expect("a launch measures at least once");
            assert_eq!(
                (settled.rows, settled.columns),
                (last_measured.rows, last_measured.columns),
                "with resizes {resizes:?} the band would be solved from a screen \
                 the launch had already re-measured"
            );
            if settled.cursor_row.is_some() {
                assert_eq!(
                    launch.pushes().last().copied(),
                    Some(settled),
                    "with resizes {resizes:?} the band would open against a \
                     screen the push never scrolled"
                );
            }
        }
    }

    #[test]
    fn a_resize_that_arrived_before_the_launch_is_not_charged_to_it() {
        // A `SIGWINCH` delivered between the handler installation and the first
        // sample set the flag for a screen the sample below measures for
        // itself. Reading it as an interruption would cost a second probe --
        // and a hundred milliseconds -- on a perfectly quiet launch.
        let launch = Launch::new(&[screen(7, 24)], &[true, false, false]);
        assert_eq!(launch.settle().expect("settle"), screen(7, 24));
        launch.assert_script_spent();
    }

    #[test]
    fn a_terminal_that_cannot_be_measured_is_reported_rather_than_guessed_at() {
        let failed = settle_screen(
            || {
                Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "the screen went away",
                ))
            },
            |_| Ok(()),
            || false,
        )
        .expect_err("a broken descriptor is not a screen size");
        assert_eq!(failed.kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn a_push_that_cannot_be_written_is_reported_rather_than_drawn_over() {
        let failed = settle_screen(
            || Ok(screen(7, 24)),
            |_| {
                Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "the screen went away",
                ))
            },
            || false,
        )
        .expect_err("a push that never reached the terminal is not a settled screen");
        assert_eq!(failed.kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn a_screen_too_small_for_a_band_is_refused_by_name_and_by_number() {
        // The message a user reads when xfx will not start. It has to say what
        // the terminal is as well as what xfx needs -- "too small" alone leaves
        // them resizing by trial.
        let refusal = too_small(4, 80);
        assert!(refusal.contains("4x80"), "{refusal}");
        assert!(
            refusal.contains(&layout::MIN_ROWS.to_string())
                && refusal.contains(&layout::MIN_COLS.to_string()),
            "the refusal does not say what would be big enough: {refusal}"
        );
    }

    #[test]
    fn a_launch_says_a_resumed_sessions_unfinished_goal_under_the_session() {
        let home = tempfile::tempdir().expect("a home");
        let workspace = tempfile::tempdir().expect("a workspace");
        let config = crate::config::RuntimeConfig::load_with(
            &crate::config::Environment::new(
                Some(home.path().to_path_buf()),
                std::collections::BTreeMap::new(),
            ),
            workspace.path(),
        )
        .expect("a configuration");
        let (work, _work, _control) = worker::WorkHandle::detached();
        let mut shell = shell::Shell::new(
            &config,
            layout::solve(24, 80, 1).expect("a band"),
            theme::Palette {
                mode: theme::Mode::Dark,
            },
            false,
            work,
        );
        let state = crate::session::DurableState::empty_for_tests();
        let goal = notice::Notice::neutral("goal", "paused \u{b7} write the report");
        open(
            &mut shell,
            &config,
            Some(hydration::Hydration::of(&state, None)),
            Some(goal),
        );
        let mut document: Vec<String> = Vec::new();
        while shell
            .emit_document_front(|append| {
                document.extend(append.rows.iter().cloned());
                transcript::Landed::<std::convert::Infallible>::All
            })
            .is_some()
        {}
        let row = |text: &str| document.iter().position(|row| row.contains(text));
        let resumed = row("session resumed").expect("the resume's notice");
        let goal = row("write the report").expect("the goal's notice");
        assert!(resumed < goal, "{document:?}");
    }

    #[test]
    fn the_launch_starts_the_index_walk_fresh_or_resumed() {
        // fx's launch walks the `@` index once the app is built -- `App.init`,
        // which resumes -- and before the loop paints: `startFileIndex` at
        // `app_entry_runtime.zig:334@481104fd`, whatever `resume_requested`
        // says (it gates only the warmup, `:330`). The shell's constructor
        // walks nothing, as `App.init` does not; the launch's `open` does,
        // over a workspace that is this case's own.
        let resumed = hydration::Hydration {
            title: None,
            turns: Vec::new(),
            model: None,
            settings: None,
            keeps_fast_binding: true,
            provider: None,
            unauthenticated: None,
            model_replaced: false,
            moved: None,
            cut: false,
            context_used: None,
            next_image: 1,
        };
        for replay in [None, Some(resumed)] {
            let home = tempfile::tempdir().expect("a home");
            let workspace = tempfile::tempdir().expect("a workspace");
            let config = crate::config::RuntimeConfig::load_with(
                &crate::config::Environment::new(
                    Some(home.path().to_path_buf()),
                    std::collections::BTreeMap::new(),
                ),
                workspace.path(),
            )
            .expect("a configuration");
            let (work, _work, _control) = worker::WorkHandle::detached();
            let mut shell = shell::Shell::new(
                &config,
                layout::solve(24, 80, 1).expect("a band"),
                theme::Palette {
                    mode: theme::Mode::Dark,
                },
                false,
                work,
            );
            let built = shell.files_for_test().walks_for_test();
            let fresh = replay.is_none();
            open(&mut shell, &config, replay, None);
            assert_eq!(
                (built, shell.files_for_test().walks_for_test()),
                (0, 1),
                "the launch's walks (fresh: {fresh}): none built, one opened"
            );
        }
    }

    #[test]
    fn the_launch_walk_covers_the_saved_directories_with_the_launch_epoch_fresh_or_resumed() {
        // fx's launch applies the workspace's directories before it walks
        // (`main.zig:682-686@481104fd`, `applyLaunch`, which moves the
        // scope's epoch, `app_workspace_runtime.zig:112-124`), resumes
        // (`main.zig:696-713`), and only then walks, with the epoch as it
        // stands (`app_entry_runtime.zig:334`; `startFileIndex`,
        // `app_workspace_runtime.zig:145-148`) -- so the launch walk's roots
        // are the workspace and every active directory it was launched with
        // (`activeRootsAlloc`, `file_index.zig:1041-1061`), and an indexed
        // lookup once it is whole answers from it (`readableRevision`,
        // `:572-583`). xfx's launch directories are the workspace's saved
        // ones, read from the profile (`RuntimeConfig::additional_directories`).
        // Here they are a directory holding `plan.md`, under this case's own
        // temp home and roots; fresh, and resumed with a turn.
        let resumed = hydration::Hydration {
            title: Some("saved".to_string()),
            turns: vec![hydration::HydratedTurn {
                sent: "hello".to_string(),
                steps: vec![hydration::HydratedStep::Text("hi".to_string())],
                ending: hydration::Ending::Concluded {
                    seconds: 1,
                    output: None,
                },
                started_at_ms: 0,
                concluded_at_ms: Some(1_000),
                details: Vec::new(),
                images: Vec::new(),
            }],
            model: None,
            settings: None,
            keeps_fast_binding: true,
            provider: None,
            unauthenticated: None,
            model_replaced: false,
            moved: None,
            cut: false,
            context_used: None,
            next_image: 2,
        };
        for replay in [None, Some(resumed)] {
            let home = tempfile::tempdir().expect("a home");
            let roots = tempfile::tempdir().expect("the roots");
            let base = roots.path().canonicalize().expect("canonical");
            let workspace = base.join("work");
            let extra = base.join("extra");
            std::fs::create_dir_all(&workspace).expect("the workspace");
            std::fs::create_dir_all(&extra).expect("the directory");
            std::fs::write(extra.join("plan.md"), "").expect("a file");
            let profile = home.path().join(".xfx");
            std::fs::create_dir_all(&profile).expect("a profile");
            std::fs::write(
                profile.join("settings.json"),
                serde_json::json!({
                    "workspaces": {
                        workspace.display().to_string(): {
                            "additional_directories": [extra.display().to_string()]
                        }
                    }
                })
                .to_string(),
            )
            .expect("the profile's settings");
            let config = crate::config::RuntimeConfig::load_with(
                &crate::config::Environment::new(
                    Some(home.path().to_path_buf()),
                    std::collections::BTreeMap::new(),
                ),
                &workspace,
            )
            .expect("a configuration");
            assert_eq!(
                config.additional_directories,
                [extra.display().to_string()],
                "the profile's directory was not the launch's"
            );
            let (work, _work, _control) = worker::WorkHandle::detached();
            let mut shell = shell::Shell::new(
                &config,
                layout::solve(24, 80, 1).expect("a band"),
                theme::Palette {
                    mode: theme::Mode::Dark,
                },
                false,
                work,
            );
            let fresh = replay.is_none();
            open(&mut shell, &config, replay, None);
            let files = shell.files_for_test();
            // One change of scope before the walk -- the launch's, which
            // applied its directories -- and the walk carries its epoch.
            assert_eq!(
                (files.walks_for_test(), files.epochs_for_test()),
                (1, (1, Some(1))),
                "not one launch walk with the launch's epoch (fresh: {fresh})"
            );
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while files.busy() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the launch walk never finished"
                );
                std::thread::sleep(std::time::Duration::from_millis(5));
                files.poll();
            }
            let plan = extra.join("plan.md").display().to_string();
            let found = match files.lookup("plan") {
                file_index::Lookup::Rows(found) => {
                    found.into_iter().map(|found| found.path).collect()
                }
                other => {
                    panic!("the launch walk's index did not answer (fresh: {fresh}): {other:?}")
                }
            };
            assert_eq!(
                (found, files.walks_for_test()),
                (vec![plan], 1),
                "the launch walk did not cover the saved directory (fresh: {fresh})"
            );
        }
    }
}
