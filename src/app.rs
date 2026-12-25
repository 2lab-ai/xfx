//! Application composition and command dispatch.
//!
//! [`run`] is the one place that turns a parsed invocation into bytes on a
//! stream and an exit code. Every later slice adds a match arm here rather than
//! a second entry point, so there is exactly one path from argument to effect.

use std::fmt::{self, Write as _};
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use crate::agent::{run_turn_with_skills, TurnRequest};
use crate::cli::{Cli, Command};
use crate::config::{ConfigError, Environment, PermissionMode, RuntimeConfig, SettingSource};
use crate::gateway::{CancelToken, UNWATCHED_RETRIES};
use crate::output::{
    CheckStatus, DoctorCheck, DoctorSnapshot, Event, EventSink, JsonlSink, OutputFormat,
    SessionDetailSnapshot, SessionFacts, SessionsSnapshot, SetupSnapshot, StatusSnapshot, TextSink,
};
use crate::permission::{Grant, LiveRules, PermissionSession, TtyPrompter, YOLO_WARNING};
use crate::provider::{Bundle, ProviderId};
use crate::session::store::DurableState;
use crate::session::{
    ListFilter, ListScope, NewSession, Selector, SessionError, SessionEvent, SessionId,
    SessionRecorder, SessionStore,
};
use crate::tools::ToolContext;
use crate::workspace::{AccessScope, ProjectContext};

/// The exit code for a rejected invocation.
///
/// Upstream exits 1 rather than the shell's conventional 2 for a usage error
/// (`vercel-labs/fx@580a0c5d tests/e2e/cli.test.ts:404-412`), and scripts around
/// xfx should not have to learn a second convention.
const REJECTED_EXIT_CODE: u8 = 1;

/// Why `xfx --resume` did not open anything.
const RESUME_NEEDS_THE_TUI: &str = "xfx: `--resume` continues a session in the TUI, which \
     needs a terminal on both ends and `XFX_TUI` not set to 0; without one, \
     `xfx ask --resume <last|ID> <prompt>` continues it";

/// The exit code for a turn that did not complete.
///
/// The same value as a rejection: from a script's point of view both mean "xfx
/// did not do what you asked", and the `error` event carries the difference.
const TURN_FAILURE_EXIT_CODE: u8 = 1;

/// What xfx prints when the user interrupts a turn.
///
/// The first interrupt is a request, not a kill: xfx stops the running command,
/// lets the turn report itself as cancelled, and exits with a terminal event a
/// `--json` caller can still parse. Saying so is the difference between "it
/// ignored me" and "it is stopping".
///
/// **"before it stops" is the whole of the second clause, and it is a state
/// fact rather than a hedge.** Every surface that writes this sentence writes
/// it from the same state -- a turn that has been asked to stop and has not
/// finished stopping -- and on two of the three that state ends by itself. The
/// line-oriented shell's `Interrupts` returns to `Idle` at `end_turn`, so the
/// press after the conclusion offers a fresh prompt line and it takes two more
/// to leave (`crate::interactive`). Only `ask`'s one-shot watcher keeps the
/// exiting arm for the rest of the process, and there the turn's end *is* the
/// process's. (The TUI no longer writes this sentence: it answers a cancel with
/// upstream's `▪ Cancelled` line and says `press ctrl+c again to exit` on its
/// hint row for exactly as long as a press would leave, `crate::tui::gesture`.)
/// So an unconditional
/// "press Ctrl-C again to exit immediately" was true only while the turn was
/// still stopping, and the sentence now says exactly that rather than promising
/// a keystroke that would, a second later, clear a draft instead.
///
/// **It is also no longer than the sentence it replaces**, and that is a
/// constraint rather than a coincidence: this is a *document* line on the TUI's
/// transcript, and a sentence that wrapped would spend two of the rows an
/// answer is being written into to say one thing about a keystroke.
pub const INTERRUPT_NOTICE: &str =
    "xfx: interrupted -- stopping the turn; another Ctrl-C before it stops exits.";

/// The exit status for a process killed on a second interrupt: 128 + SIGINT.
const INTERRUPTED_EXIT_CODE: i32 = 130;

/// The longest xfx waits for its interrupt handler before starting anyway.
///
/// Installing one takes a fraction of a millisecond. This bound exists so that
/// a machine where it somehow cannot be installed still gets a working xfx,
/// with the default Ctrl-C behaviour, rather than a hung one.
const INTERRUPT_INSTALL_TIMEOUT: Duration = Duration::from_secs(2);

/// A failure that stops a command before it can report anything.
///
/// Malformed settings are deliberately not in here: they are facts `status` and
/// `doctor` must be able to describe, not reasons to refuse to run.
#[derive(Debug)]
pub enum AppError {
    /// The workspace could not be resolved.
    Config(ConfigError),
    /// Output could not be written.
    Io(io::Error),
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(err) => write!(f, "{err}"),
            Self::Io(err) => write!(f, "cannot write output: {err}"),
        }
    }
}

impl std::error::Error for AppError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Config(err) => Some(err),
            Self::Io(err) => Some(err),
        }
    }
}

impl From<ConfigError> for AppError {
    fn from(err: ConfigError) -> Self {
        Self::Config(err)
    }
}

impl From<io::Error> for AppError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// Runs one invocation against the real process streams.
///
/// The handles are deliberately *not* locked for the duration of the command.
/// xfx's interrupt watcher lives on another thread and its whole job is to say
/// something while a command is still running; a lock held across the command
/// makes that write block forever on the lock the command is holding. That is
/// the difference between "Ctrl-C says it is stopping" and "Ctrl-C appears to
/// do nothing, and the second one does nothing either". Each write takes the
/// lock for itself instead.
pub async fn run(cli: Cli) -> Result<ExitCode, AppError> {
    let terminal = io::stdout().is_terminal();
    run_streams(cli, &mut io::stdout(), terminal, &mut io::stderr()).await
}

/// Runs one invocation against explicit streams.
///
/// Splitting this out keeps the dispatch table testable without a subprocess,
/// and makes the stdout/stderr split an argument rather than an assumption.
pub async fn run_with(
    cli: Cli,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<ExitCode, AppError> {
    run_streams(cli, stdout, false, stderr).await
}

/// [`run_with`], told whether `stdout` is a terminal.
///
/// Only the process's own stdout can be one, so only [`run`] says so: a
/// caller's buffer is bytes, and an answer written to it arrives as the model
/// wrote it ([`crate::output::TextSink::on_terminal`]).
async fn run_streams(
    cli: Cli,
    stdout: &mut dyn Write,
    stdout_is_terminal: bool,
    stderr: &mut dyn Write,
) -> Result<ExitCode, AppError> {
    match cli.command {
        // The shell is the one command whose streams are not arguments: it is
        // defined by the terminal the process was given, and it refuses to run
        // when there is not one. Its startup diagnostics still go through the
        // caller's stderr, so the refusal is testable without a terminal.
        Command::Interactive {
            resume: None,
            bash_only,
        } => {
            let mut config = load_config()?;
            config.bash_only = bash_only;
            crate::interactive::run(&config, stderr).await
        }
        // Reached only when the TUI was not: a pipe on either end, or
        // `XFX_TUI=0`. The line shell continues no saved session, so the flag
        // is refused here rather than quietly opening a fresh conversation
        // under a command line that asked for an old one.
        Command::Interactive {
            resume: Some(_), ..
        } => {
            writeln!(stderr, "{RESUME_NEEDS_THE_TUI}")?;
            Ok(ExitCode::from(REJECTED_EXIT_CODE))
        }
        Command::Help { page } => {
            write!(stdout, "{page}")?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Version => {
            // Upstream prints the bare version with no program name
            // (`tests/e2e/cli.test.ts:445`). xfx prints llmux's line,
            // `xfx 0.2.0 (preview 2026-11-10-0019-ec40c7ad2e50)`, because the
            // user asked for it on 2026-11-10: the bare version cannot tell
            // two local builds apart (`docs/parity.md`, `version text`).
            writeln!(stdout, "{}", crate::interactive::version_line())?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Ask {
            bash_only,
            prompt,
            json,
            no_save,
            add_dirs,
            mode,
            resume,
        } => {
            let mut config = load_config()?;
            config.bash_only = bash_only;
            let request = AskRequest {
                goal: None,
                prompt,
                json,
                no_save,
                add_dirs,
                mode,
                resume,
            };
            ask(&config, request, stdout, stdout_is_terminal, stderr).await
        }
        Command::Setup {
            provider,
            url,
            json,
        } => {
            let (env, config) = load_config_with_env()?;
            setup_provider(
                &config,
                &env,
                provider,
                url.as_deref(),
                json,
                stdout,
                stderr,
            )
            .await
        }
        Command::Status { json } => {
            let config = load_config()?;
            // fx's `status` fails with its load (`cli_surface.zig:1336-1357`).
            if let Some(refusal) = config.launch_refusal(crate::config::Launch::Status) {
                writeln!(stderr, "xfx: {refusal}")?;
                return Ok(ExitCode::from(REJECTED_EXIT_CODE));
            }
            let snapshot =
                StatusSnapshot::new(&config, crate::build_info(), session_facts(&config));
            write!(
                stdout,
                "{}",
                snapshot.render(OutputFormat::from_json_flag(json))
            )?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Goal {
            action,
            resume,
            add_dirs,
            mode,
            json,
            bash_only,
        } => {
            let mut config = load_config()?;
            config.bash_only = bash_only;
            let selector = if matches!(action, crate::goal::Action::Set(_)) {
                resume
            } else {
                Some(resume.unwrap_or(Selector::Last))
            };
            if let Some(task) = action.prompt() {
                let request = AskRequest {
                    prompt: task.to_string(),
                    json,
                    no_save: false,
                    add_dirs,
                    mode,
                    resume: selector,
                    goal: Some(action),
                };
                return ask(&config, request, stdout, stdout_is_terminal, stderr).await;
            }
            let Some(dir) = config.profile_dir.as_deref() else {
                return refuse_without_home(stderr, "goal");
            };
            let selector = selector.unwrap_or(Selector::Last);
            let result = local_goal(dir, &config.workspace_root, &selector, &action, stderr);
            let (id, goal) = match result {
                Ok(value) => value,
                Err(err) => return fail_command(stderr, &err),
            };
            if json {
                writeln!(
                    stdout,
                    "{}",
                    serde_json::json!({"session_id":id, "goal":goal})
                )?;
            } else {
                writeln!(
                    stdout,
                    "{}",
                    crate::goal::describe(goal.as_ref(), true, goal_reader(Some(&selector)))
                )?;
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Sessions { json, all, limit } => {
            let config = load_config()?;
            let scope = if all {
                ListScope::AllWorkspaces
            } else {
                ListScope::CurrentWorkspace(config.workspace_root.clone())
            };
            // Read-only: a machine that has never run `ask` still has an empty
            // home after `xfx sessions`.
            let Some(store) = read_only_store(&config) else {
                return refuse_without_home(stderr, "sessions");
            };
            let listed = match store.list(&ListFilter::new(scope).with_limit(limit)) {
                Ok(listed) => listed,
                Err(err) => return fail_command(stderr, &err.to_string()),
            };
            write!(
                stdout,
                "{}",
                SessionsSnapshot::new(&listed).render(OutputFormat::from_json_flag(json))
            )?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Session { json, selector } => {
            let config = load_config()?;
            let Some(store) = read_only_store(&config) else {
                return refuse_without_home(stderr, "session");
            };
            let detail = match store.detail(&selector, &config.workspace_root) {
                Ok(detail) => detail,
                Err(err) => return fail_command(stderr, &err.to_string()),
            };
            write!(
                stdout,
                "{}",
                SessionDetailSnapshot::new(&detail).render(OutputFormat::from_json_flag(json))
            )?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Doctor { json } => {
            let config = load_config()?;
            let snapshot = DoctorSnapshot::new(&config, doctor_checks(&config));
            write!(
                stdout,
                "{}",
                snapshot.render(OutputFormat::from_json_flag(json))
            )?;
            // A script reads the code: a failed check is a turn that cannot
            // run, a warning is not (`cli_surface.zig:11021` at v0.0.21).
            Ok(match snapshot.fail_count {
                0 => ExitCode::SUCCESS,
                _ => ExitCode::from(REJECTED_EXIT_CODE),
            })
        }
        Command::Rejected { message } => {
            // Diagnostics go to stderr so a rejected `--json` invocation never
            // puts non-JSON bytes on a pipe a caller is parsing.
            write!(stderr, "{message}")?;
            if !message.ends_with('\n') {
                writeln!(stderr)?;
            }
            Ok(ExitCode::from(REJECTED_EXIT_CODE))
        }
    }
}

/// Who a goal's words are for, when the command chose its session by
/// `selector`.
fn goal_reader(selector: Option<&Selector>) -> crate::goal::Reader<'_> {
    crate::goal::Reader::CommandLine(match selector {
        Some(Selector::Id(id)) => Some(id.as_str()),
        _ => None,
    })
}

/// A status query never takes the writer lock or opens a provider.
fn local_goal(
    profile: &Path,
    workspace: &Path,
    selector: &Selector,
    action: &crate::goal::Action,
    stderr: &mut dyn Write,
) -> Result<(Option<String>, Option<crate::goal::Goal>), String> {
    let store = SessionStore::read_only(profile);
    if *action == crate::goal::Action::Show {
        return match store.detail(selector, workspace) {
            Ok(detail) => {
                let running = SessionId::parse(&detail.state.id).is_ok_and(|id| store.is_open(&id));
                let goal = detail.state.goal;
                let shown = goal.map(|goal| if running { goal } else { goal.at_rest() });
                Ok((Some(detail.state.id), shown))
            }
            Err(SessionError::NoSession { .. }) if matches!(selector, Selector::Last) => {
                Ok((None, None))
            }
            Err(error) => Err(error.to_string()),
        };
    }
    let store = SessionStore::open(profile).map_err(|error| error.to_string())?;
    let resumed = store
        .resume(selector, workspace)
        .map_err(|error| error.to_string())?;
    if let Some(moved) = &resumed.moved {
        let _ = writeln!(stderr, "xfx goal: {}", moved.sentence());
    }
    let mut recorder = SessionRecorder::new(store, resumed.session);
    action.apply(&mut recorder)?;
    Ok((
        Some(recorder.id().to_string()),
        recorder.state().goal.clone(),
    ))
}

/// One `ask` invocation, as parsed.
struct AskRequest {
    goal: Option<crate::goal::Action>,
    prompt: String,
    json: bool,
    no_save: bool,
    add_dirs: Vec<PathBuf>,
    /// The mode the invocation asked for, if it asked. Kept as an `Option` so
    /// "the user chose ask mode" and "nothing chose a mode" stay different
    /// facts after a session is restored.
    mode: Option<PermissionMode>,
    resume: Option<Selector>,
}

/// Runs one streamed model turn, and records it unless told not to.
///
/// Every failure is reported through the same event sink as a success, so a
/// `--json` caller gets exactly one terminal JSONL event whatever happened, and
/// a human gets the answer on stdout and the diagnosis on stderr.
///
/// The order below is the order the failures cost the least in: the workspace,
/// then the credential and the endpoint, then the session. A resume that names a
/// session that does not exist must fail before a token is spent, and a machine
/// with no credential must not collect one empty session per attempt.
async fn ask(
    config: &RuntimeConfig,
    request: AskRequest,
    stdout: &mut dyn Write,
    stdout_is_terminal: bool,
    stderr: &mut dyn Write,
) -> Result<ExitCode, AppError> {
    // A profile fx refuses, before anything else is said or read: fx's `ask`
    // loads it first and fails with the error's name, on stderr, or under
    // `--json` as the result's error on stdout (`cli_ask.zig:1306-1327`,
    // `:1434-1458@481104fd`), and exits 1.
    if let Some(refusal) = config.launch_refusal(crate::config::Launch::Ask) {
        if request.json {
            let mut sink = JsonlSink::new(stdout).on_terminal(stdout_is_terminal);
            return fail_turn(&mut sink, refusal.to_string());
        }
        writeln!(stderr, "xfx: {refusal}")?;
        return Ok(ExitCode::from(REJECTED_EXIT_CODE));
    }
    // The permission mode is deliberately *not* restored from a session. It is
    // the most dangerous setting xfx has, and a `--yolo` turn recorded last week
    // must not become the default of a turn run today without the word being
    // typed again.
    let mode = request.mode.unwrap_or(config.permission_mode);
    // Before anything runs, and on stderr, so it is visible whether or not the
    // caller is parsing stdout as JSONL.
    if mode == PermissionMode::Yolo {
        writeln!(stderr, "{YOLO_WARNING}")?;
    }
    // Then what the configuration could not use, one line each, as upstream's
    // headless run says it (`vercel-labs/fx@c1db9191
    // src/core/cli/cli_ask.zig:1716-1727`) -- and, when a permission table was
    // among it, what that means in the mode this run is in
    // ([`crate::config::PermissionTables::refusal`]).
    for diagnostic in &config.diagnostics {
        writeln!(stderr, "xfx ask: config {}", diagnostic.startup_line())?;
    }
    if let Some(refusal) = config.permission.refusal(mode) {
        writeln!(stderr, "xfx ask: permissions: {refusal}")?;
    }

    // The sink borrows both streams in text mode, so the whole turn happens in
    // here and anything that still has to be said afterwards comes back out.
    let (code, warnings) =
        run_ask(config, request, mode, stdout, stdout_is_terminal, stderr).await?;
    for warning in warnings {
        writeln!(stderr, "{warning}")?;
    }
    Ok(code)
}

/// The body of `ask`, returning the exit code and anything left to report.
async fn run_ask(
    config: &RuntimeConfig,
    request: AskRequest,
    mode: PermissionMode,
    stdout: &mut dyn Write,
    stdout_is_terminal: bool,
    stderr: &mut dyn Write,
) -> Result<(ExitCode, Vec<String>), AppError> {
    let quiet = |code: Result<ExitCode, AppError>| code.map(|code| (code, Vec::new()));

    // The authority the turn's tools will run under, resolved before anything
    // else. A directory the user named but xfx cannot use is a mistake in the
    // invocation, and reporting it here costs no credential and no round trip.
    //
    // **The saved directories too**, as upstream's `ask` has them
    // (`vercel-labs/fx@c1db9191 src/core/cli/cli_ask.zig:1193`, the launch's
    // saved and command-line entries in one scope): one `/workspace add`
    // means the same directory to every surface. A saved one that is not
    // there is skipped rather than failing the turn -- it is not something
    // this invocation named.
    let saved = crate::workspace::access::WorkspaceAccess::load(
        &config.workspace_root,
        &config.additional_directories,
    );
    let roots = request
        .add_dirs
        .iter()
        .map(PathBuf::as_path)
        .chain(saved.active_roots());
    let scope = match AccessScope::new(&config.workspace_root, roots) {
        Ok(scope) => scope,
        Err(err) => {
            let mut sink: Box<dyn EventSink> = if request.json {
                Box::new(JsonlSink::new(stdout).on_terminal(stdout_is_terminal))
            } else {
                Box::new(TextSink::new(stdout, stderr))
            };
            return quiet(fail_turn(sink.as_mut(), err.to_string()));
        }
    };

    // A resumed session is found first: it says which provider it goes on
    // with, and its prompts are not for another one. No turn is written in it
    // before that provider can be asked.
    let resumed = match resumed_session(config, &request) {
        Ok(resumed) => resumed,
        Err(err) => {
            let mut sink = plain_sink(&request, stdout, stdout_is_terminal, stderr);
            return quiet(fail_turn(sink.as_mut(), session_refusal(&request, err)));
        }
    };
    let elsewhere = resumed
        .as_ref()
        .and_then(|(_, resumed)| recorded_provider(resumed.session.state()))
        .filter(|provider| *provider != config.provider)
        .map(|provider| RuntimeConfig {
            provider,
            ..config.clone()
        });
    let config = elsewhere.as_ref().unwrap_or(config);
    if elsewhere.is_some() {
        writeln!(
            stderr,
            "xfx ask: this session continues on {}, the provider it was recorded on; \
             /provider in the full-screen xfx moves it",
            config.provider.label()
        )?;
    }

    // The provider is built next because it is free, it leaks nothing, and it is
    // the way an `ask` most often cannot start at all: no credential on the
    // Gateway backend, no daemon url on the llmux one. Building it before a new
    // session is opened is also what keeps such a machine from accumulating one
    // empty session per failed attempt.
    let cancel = CancelToken::new();
    let bundle = match Bundle::select(config, &cancel) {
        Ok(bundle) => bundle,
        Err(message) => {
            let mut sink = plain_sink(&request, stdout, stdout_is_terminal, stderr);
            return quiet(fail_turn(sink.as_mut(), message));
        }
    };

    // The session, before anything is asked of a model. A resume that names a
    // session that does not exist must fail before a token is spent.
    let mut opened = match open_session(config, &request, mode, resumed) {
        Ok(opened) => opened,
        Err(err) => {
            let mut sink = plain_sink(&request, stdout, stdout_is_terminal, stderr);
            return quiet(fail_turn(sink.as_mut(), session_refusal(&request, err)));
        }
    };

    if let Some(moved) = &opened.moved {
        writeln!(stderr, "xfx ask: {}", moved.sentence())?;
    }
    if opened
        .recorder
        .as_ref()
        .is_some_and(|open| open.state().left_out() > 0)
    {
        writeln!(stderr, "xfx ask: {}", crate::session::store::NOT_ALL_READ)?;
    }

    // On a terminal the answer arrives inert: the approval question is asked
    // on the same one, after it, and must not find a state the model left
    // there.
    let inner: Box<dyn EventSink + '_> = if request.json {
        Box::new(JsonlSink::new(stdout).on_terminal(stdout_is_terminal))
    } else {
        Box::new(TextSink::new(stdout, stderr).on_terminal(stdout_is_terminal))
    };
    let copy_failed = std::rc::Rc::default();
    let mut sink: Box<dyn EventSink + '_> = Box::new(CopyErrorNamed {
        inner,
        json: request.json,
        failed: std::rc::Rc::clone(&copy_failed),
    });

    // A resumed session's model, by [`resumed_model`]'s rule; a fresh one's is
    // the configuration's.
    let model = opened
        .restored_model
        .clone()
        .unwrap_or_else(|| config.model.clone());
    if let Some(recorder) = opened.recorder.as_mut() {
        let model_changed = recorder.state().model != model;
        let mode_changed = recorder.state().permission_mode != mode;
        // The provider too, so a later resume judges a restored Fast binding by
        // the selection this one went on with (`restoredFastModeModelBound`,
        // `app_session_runtime.zig:6318-6328`).
        let provider = config.provider.label();
        let provider_changed = recorder.state().provider.as_deref() != Some(provider);
        if model_changed || mode_changed || provider_changed {
            recorder.commit(SessionEvent::PreferencesChanged {
                model: model_changed.then(|| model.clone()),
                permission_mode: mode_changed.then(|| mode.label().to_string()),
                provider: provider_changed.then(|| provider.to_string()),
                effort: None,
                fast_mode: None,
                ultrafast_mode: None,
            });
        }
    }

    // Project instructions, read now rather than restored: they are a fact about
    // the working tree as it is, and a resumed session must not carry a stale
    // copy that outranks the file on disk.
    let context = ProjectContext::discover(&scope, config.home());
    if let Some(recorder) = opened.recorder.as_mut() {
        recorder.commit(SessionEvent::ProjectContextRecorded {
            sources: context
                .sources()
                .iter()
                .map(|path| path.display().to_string())
                .collect(),
            bytes: context.total_bytes() as u64,
        });
    }

    // Ctrl-C now means something. Without this the token existed and nothing
    // ever set it, so every cancellation path in the turn and in `terminal` was
    // unreachable from the binary.
    watch_for_interrupt(cancel.clone());

    let rules = LiveRules::new(config.permission.effective().clone());
    // A script reads JSON, on a terminal too, so it is refused rather than
    // asked, unless the run is in the mode whose whole point is to ask. fx asks
    // there only with `--prompt-permissions` (`commands.zig:430@v0.0.21`).
    let mut permissions = if request.json && mode != PermissionMode::Ask {
        PermissionSession::new(mode).with_live_rules(rules)
    } else {
        permission_session(mode, rules)
    };
    let _marks = permissions
        .has_prompter()
        .then(crate::permission::decision_line::mark_pastes);
    // The prompt has to state the scope it is actually selling. When this turn
    // is being recorded, an "always" answer outlives the process and will be
    // reused by any later `ask --resume-id <id>`, so the id goes into the
    // question rather than being discovered afterwards.
    if let Some(recorder) = opened.recorder.as_ref() {
        permissions = permissions
            .with_durable_session(recorder.id().as_str())
            // And its saved-session rules decide this turn's calls, as a
            // resumed upstream session's do.
            .with_session_rules(recorder.permission_rules_path());
    }
    for grant in &opened.restored_grants {
        permissions.grant(grant.clone());
    }
    // No `.with_questioner(..)`: this is a single non-interactive run (a bare
    // `xfx ask`, not the TUI), so it never has anywhere to show a question,
    // and this context builds with no requester. `ask_user_question` answers
    // such a call with `NOT_AVAILABLE_SENTINEL` rather than reaching for a UI
    // that isn't there.
    // The skills this workspace has, and those the prompt names, read now as
    // the project instructions are (`crate::skills`). `ask` reads no catalog,
    // so the catalog's budget is sized by the window the Gateway is known to
    // give the model, and by none elsewhere.
    let window = (config.provider == ProviderId::Gateway)
        .then(|| crate::provider::model::gateway_context_window(&model))
        .flatten();
    let skills = if config.bash_only {
        crate::skills::TurnSkills::default()
    } else {
        crate::skills::TurnSkills::prepare(
            scope.primary(),
            config.home(),
            &request.prompt,
            &[],
            window,
        )
    };
    let tools = ToolContext::new(scope)
        .with_bash_only(config.bash_only)
        .with_permissions(permissions)
        .with_cancel(cancel.clone())
        .with_skills(
            Some(std::sync::Arc::new(skills.catalog.locations.clone())),
            config.home().map(Path::to_path_buf),
        )
        .with_link_bases(crate::permission::LinkBase::from_environment())
        .with_git_environment(crate::permission::GitEnvironment::from_process());

    if let Some(action) = &request.goal {
        let Some(recorder) = opened.recorder.as_mut() else {
            return quiet(fail_turn(
                sink.as_mut(),
                "A goal needs a saved session".into(),
            ));
        };
        if let Err(problem) = action.apply(recorder) {
            return quiet(fail_turn(sink.as_mut(), problem));
        }
    }
    let carried = opened.recorder.as_ref().is_some_and(|recorder| {
        let goal = recorder.state().goal.as_ref();
        goal.is_some_and(crate::goal::Goal::carried)
    });
    let turn = TurnRequest {
        images: Vec::new(),
        model,
        prompt: request.prompt,
        history: opened.history,
        max_steps: match config.sources.max_agent_steps {
            SettingSource::CompiledDefault if carried => crate::goal::UNWATCHED_STEPS,
            _ => config.max_agent_steps,
        },
        resend_for: Some(UNWATCHED_RETRIES),
        cancel,
        // Cloned rather than moved: a context shares one permission ledger and
        // one set of read proofs with the turn, so the grants it accumulates are
        // readable here after the turn ends.
        tools: tools.clone(),
    };

    // Each request's images read again from the session's copies
    // ([`crate::session::store::CopiesChecked`]).
    let checked = crate::session::store::CopiesChecked {
        inner: bundle.stream.as_ref(),
        copies: std::mem::take(&mut opened.copies),
        failed: copy_failed,
    };
    // The turn writes its own terminal event, including on failure.
    let outcome = match opened.recorder.as_mut() {
        Some(recorder) => {
            run_turn_with_skills(turn, context, &skills, &checked, sink.as_mut(), recorder).await
        }
        None => {
            let mut journal = crate::agent::NoJournal;
            run_turn_with_skills(
                turn,
                context,
                &skills,
                &checked,
                sink.as_mut(),
                &mut journal,
            )
            .await
        }
    };

    #[cfg(all(unix, feature = "fault-injection"))]
    if crate::tui::fault::injected(crate::tui::fault::Fault::QuotingPanic) {
        let session = opened.recorder.as_ref().map(|recorder| recorder.state());
        panic!("the turn came apart over {session:?}");
    }

    // Approvals the user gave during the turn are recorded after it, once, so a
    // grant survives to the next resume. Reading them back from the shared
    // context is what makes this the real list rather than a second tally, and
    // the step itself is the recorder's
    // ([`SessionRecorder::record_new_grants`]) so that every front end takes
    // the same one.
    let mut warnings = Vec::new();
    let mut finished = outcome.is_ok();
    if let Some(recorder) = opened.recorder.as_mut() {
        let granted = tools.permissions().grants().to_vec();
        recorder.record_new_grants(&granted);
        if carried {
            let stopped = crate::goal::stopped(recorder, goal_reader(request.resume.as_ref()));
            warnings.extend(stopped.map(|stopped| format!("goal: {stopped}")));
        }
        // `xfx goal` succeeds when its goal does, and `ask` when its turn does.
        if request.goal.is_some() {
            let goal = recorder.state().goal.as_ref();
            finished &= goal.is_some_and(|goal| goal.status == crate::goal::Status::Complete);
        }
        // A turn that could not be recorded is reported next to the answer
        // rather than instead of it: the answer did arrive, and saying the turn
        // failed would be a lie in the other direction.
        warnings.extend(recorder.failure().map(|failure| format!("xfx: {failure}")));
    }

    // What the answer left running ends with this process, which is not what
    // its text may say.
    warnings.extend(tools.commands().left_running().iter().map(|left| {
        format!(
            "xfx: still running after {}, ended with this run: {}",
            crate::tui::running_commands::spoken(left.elapsed),
            left.command
        )
    }));

    Ok((
        if finished {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(TURN_FAILURE_EXIT_CODE)
        },
        warnings,
    ))
}

/// The model a resumed `ask` is sent in.
///
/// **The session's**, as upstream's `ask --resume` goes on in the model the
/// session recorded (`vercel-labs/fx@c1db9191 src/core/cli/cli_ask.zig:1035-1042`),
/// which only a process override outranks (`XFX_MODEL`, upstream's
/// `model_source == .process_override`, `:1810-1811`) -- never the profile's,
/// which is the model a fresh session starts in. The TUI's resume has the same
/// rule (`crate::tui::worker::Resumption::selection`).
///
/// `config` has the session's own provider by now, as upstream restores the
/// provider with the model (`:1037`). A session that recorded none keeps the launch's rule:
/// its model only when no setting chose one.
///
/// **Never a model xfx would not have written**
/// ([`crate::provider::model::model_id_problem`]), as the TUI's rule never
/// restores one: the log is file input, and such a model would go into a
/// request header and onto the terminal. The configuration's goes instead,
/// and the turn records it, so the log is clean again after it.
fn resumed_model<'a>(config: &'a RuntimeConfig, state: &'a DurableState) -> &'a str {
    let logged = match crate::provider::model::model_id_problem(&state.model) {
        None => &state.model,
        Some(_) => &config.model,
    };
    if recorded_provider(state) == Some(config.provider) {
        if config.sources.model == SettingSource::ProcessOverride {
            &config.model
        } else {
            logged
        }
    } else if config.sources.model == SettingSource::CompiledDefault {
        logged
    } else {
        &config.model
    }
}

/// The provider the session last recorded, which a resume goes on with, here
/// and in the TUI, whatever the profile says by now: what the session holds was
/// said to that one.
fn recorded_provider(state: &DurableState) -> Option<ProviderId> {
    state.provider.as_deref().and_then(ProviderId::parse)
}

/// `ask`'s events, a request a copy failed said as upstream's `ask` says it:
/// no notice is its, so the error goes up and its name is printed,
/// `fx: ImageSnapshotCorrupt`, or with `--json` is the error (`askErrorNotice`,
/// `cli_ask.zig:1189-1197@481104fd`; `:1802-1823`; `tryWriteErrorMessage`,
/// `app_entry_runtime.zig:563-567`). The TUI says `request failed: …`, as
/// upstream's does. `failed` is the name
/// [`crate::session::store::CopiesChecked`] failed the request with, which is
/// the turn's end: such a failure is not retried.
struct CopyErrorNamed<'a> {
    inner: Box<dyn EventSink + 'a>,
    json: bool,
    failed: std::rc::Rc<std::cell::Cell<Option<&'static str>>>,
}

/// An error with no notice of its own, as upstream's `ask` prints it: its name
/// after `fx: `, or with `--json` the name alone.
fn named(json: bool, error: &str) -> String {
    if json {
        error.to_string()
    } else {
        format!("xfx: {error}")
    }
}

impl EventSink for CopyErrorNamed<'_> {
    fn emit(&mut self, event: &Event) -> io::Result<()> {
        match (event, self.failed.get()) {
            (Event::Error { .. }, Some(name)) => self.inner.emit(&Event::Error {
                message: named(self.json, name),
            }),
            _ => self.inner.emit(event),
        }
    }

    /// On the diagnostic stream in every mode, as upstream's `ask` says it
    /// (`pushRouteRecoveryStatus`, `cli_ask.zig` at v0.0.21): the JSON stream is
    /// what the turn produced, and a wait is not.
    fn resending(&mut self, resend: &crate::output::Resend<'_>) {
        if self.json {
            self.remark(&crate::output::resend_line(
                &resend.cause(),
                resend.delay,
                resend.attempt,
            ));
        } else {
            self.inner.resending(resend);
        }
    }

    fn remark(&mut self, sentence: &str) {
        if self.json {
            let _ = writeln!(io::stderr(), "[notice] {sentence}");
        } else {
            self.inner.remark(sentence);
        }
    }

    fn steered(&mut self, steers: &[crate::agent::Steer]) {
        self.inner.steered(steers);
    }

    fn output_tokens(&mut self, progress: crate::agent::tokens::Progress) {
        self.inner.output_tokens(progress);
    }

    fn answer_follows(&mut self) -> io::Result<()> {
        self.inner.answer_follows()
    }

    fn goal_marker(&mut self, text: &str) -> io::Result<()> {
        self.inner.goal_marker(text)
    }
}

/// What opening a session produced for the turn that follows.
struct OpenedSession {
    recorder: Option<SessionRecorder>,
    history: Vec<crate::gateway::protocol::Message>,
    /// The copies the history's prompt images were read from, which every
    /// request reads again ([`crate::session::store::CopiesChecked`]).
    copies: Vec<crate::session::store::SavedCopy>,
    restored_grants: Vec<Grant>,
    restored_model: Option<String>,
    /// The folder the session worked in, when it has gone and the session
    /// works in this one now.
    moved: Option<crate::session::Moved>,
}

/// Why the turn's session cannot be used, as `ask` says it.
///
/// Upstream's `ask` has no sentence for a session a prompt image's blob is
/// gone from, nor for a request such an image fails: the error goes up and
/// its name is printed, `fx: <Error>`, or with `--json` is the error. xfx
/// has one for the first, and `--json` keeps the name
/// (`askErrorNotice`, `cli_ask.zig:1189-1197@481104fd`; `:1306-1326`,
/// `:1802-1823`; `tryWriteErrorMessage`, `app_entry_runtime.zig:563-567`).
fn session_refusal(request: &AskRequest, err: SessionError) -> String {
    match err {
        SessionError::Unreadable { error, .. } if request.json => error.to_string(),
        err @ SessionError::Unreadable { .. } => format!("xfx: {err}"),
        err => err.to_string(),
    }
}

/// Where a turn that never starts says so.
fn plain_sink<'a>(
    request: &AskRequest,
    stdout: &'a mut dyn Write,
    stdout_is_terminal: bool,
    stderr: &'a mut dyn Write,
) -> Box<dyn EventSink + 'a> {
    if request.json {
        Box::new(JsonlSink::new(stdout).on_terminal(stdout_is_terminal))
    } else {
        Box::new(TextSink::new(stdout, stderr))
    }
}

/// The saved session this invocation goes on with, its lock held, and the
/// store it is in. The turn its last process left is still open, and what
/// [`SessionStore::resume`] itself puts right is done.
fn resumed_session(
    config: &RuntimeConfig,
    request: &AskRequest,
) -> Result<Option<(SessionStore, crate::session::store::Resumed)>, SessionError> {
    let Some(selector) = request.resume.as_ref().filter(|_| !request.no_save) else {
        return Ok(None);
    };
    let store = SessionStore::open(recorded_in(config)?)?;
    let resumed = store.resume(selector, &config.workspace_root)?;
    Ok(Some((store, resumed)))
}

/// The profile this invocation is recorded in.
fn recorded_in(config: &RuntimeConfig) -> Result<&Path, SessionError> {
    config
        .profile_dir
        .as_deref()
        .ok_or_else(|| SessionError::Unavailable {
            detail: "xfx cannot record this turn because no home directory is set; \
                     rerun with --no-save to ask without recording"
                .to_string(),
        })
}

/// Creates the session this invocation writes to, or goes on with `resumed`.
/// `config` has the provider the turn is sent to.
///
/// `--no-save` returns an empty result without touching the filesystem, so the
/// flag's promise is kept by there being no code path that could break it: not
/// an empty session directory, not a manifest, nothing.
fn open_session(
    config: &RuntimeConfig,
    request: &AskRequest,
    mode: PermissionMode,
    resumed: Option<(SessionStore, crate::session::store::Resumed)>,
) -> Result<OpenedSession, SessionError> {
    let empty = OpenedSession {
        recorder: None,
        history: Vec::new(),
        copies: Vec::new(),
        restored_grants: Vec::new(),
        restored_model: None,
        moved: None,
    };
    if request.no_save {
        return Ok(empty);
    }
    match resumed {
        Some((store, resumed)) => {
            let mut recorder = SessionRecorder::new(store, resumed.session);
            // Nobody is here to answer what its last turn may have asked.
            recorder.conclude_left_turn();
            let state = recorder.state();
            // The model the turn will be sent to.
            let model = resumed_model(config, state);
            let replay = state.history_messages(config.provider.wire(), model);
            let restored_grants = state.grants.clone();
            let restored_model = Some(model.to_string());
            Ok(OpenedSession {
                recorder: Some(recorder),
                history: replay.messages,
                copies: replay.copies,
                restored_grants,
                restored_model,
                moved: resumed.moved,
            })
        }
        None => {
            let store = SessionStore::open(recorded_in(config)?)?;
            let session = store.create(
                SessionId::generate(),
                NewSession {
                    origin_workspace_root: config.workspace_root.clone(),
                    workspace_root: config.workspace_root.clone(),
                    model: config.model.clone(),
                    permission_mode: mode,
                    provider: Some(config.provider),
                },
            )?;
            Ok(OpenedSession {
                recorder: Some(SessionRecorder::new(store, session)),
                ..empty
            })
        }
    }
}

/// Turns the next Ctrl-C into a cancellation, and the one after that into an exit.
fn watch_for_interrupt(cancel: CancelToken) {
    spawn_interrupt_thread(move || {
        if cancel.is_cancelled() {
            // Asked twice. The first request is still being honored somewhere;
            // the user has decided not to wait for it.
            crate::permission::decision_line::leave_paste_marks_for_good();
            std::process::exit(INTERRUPTED_EXIT_CODE);
        }
        cancel.cancel();
        let _ = writeln!(io::stderr(), "{INTERRUPT_NOTICE}");
    });
}

/// Calls `on_signal` once for every SIGINT, forever.
///
/// It runs on its own OS thread with its own small runtime, because xfx's
/// runtime is single-threaded and `terminal` blocks it for the duration of a
/// command -- and the shell blocks it for as long as a user takes to type. A
/// signal that could only be observed by the blocked runtime would arrive
/// exactly when it is least able to be noticed, which is when the user is most
/// likely to send one.
///
/// The thread is detached. It has nothing to clean up, and it must outlive
/// nothing: when the process ends, it ends.
///
/// **It returns only once the handler exists.** The OS handler is installed by
/// the first poll of the signal future, and until then SIGINT keeps its default
/// disposition -- so a caller that started printing a prompt before this
/// returned would be offering the user a Ctrl-C that kills xfx outright. The
/// wait is bounded because a handler xfx cannot install must not stop it from
/// starting either.
pub(crate) fn spawn_interrupt_thread<F>(mut on_signal: F)
where
    F: FnMut() + Send + 'static,
{
    let (installed, wait_for_install) = std::sync::mpsc::sync_channel::<()>(1);
    let spawned = std::thread::Builder::new()
        .name("xfx-interrupt".to_string())
        .spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                // No runtime means no handler, which means the default SIGINT
                // disposition stays in place. Ctrl-C then kills xfx outright:
                // worse, but not silently worse. Dropping `installed` releases
                // the caller immediately rather than making it wait for a
                // handler that is never coming.
                return;
            };
            runtime.block_on(async move {
                // Polled once, before anything is reported as ready: that poll
                // is the registration.
                let mut first = std::pin::pin!(tokio::signal::ctrl_c());
                let during_install = tokio::time::timeout(Duration::ZERO, first.as_mut()).await;
                let _ = installed.send(());
                // A signal that arrived inside that window is still the user's
                // interrupt, so it is delivered rather than dropped.
                if during_install.is_ok() {
                    on_signal();
                }
                loop {
                    if tokio::signal::ctrl_c().await.is_err() {
                        return;
                    }
                    on_signal();
                }
            });
        });
    if spawned.is_ok() {
        let _ = wait_for_install.recv_timeout(INTERRUPT_INSTALL_TIMEOUT);
    }
}

/// Builds the permission session one `ask` runs under.
///
/// The approval channel is attached only when there is a real terminal on both
/// ends. Without one, `ask` mode denies every mutation rather than hanging on a
/// question nobody can see -- so a piped or scripted `xfx ask` fails closed by
/// construction rather than by remembering to check.
///
/// `rules` is the configured table every decision reads: a fresh one from the
/// profile for a single `ask`, and the line shell's own handle, which
/// `/allowlist` replaces, for a conversation it opens.
pub(crate) fn permission_session(mode: PermissionMode, rules: LiveRules) -> PermissionSession {
    let session = PermissionSession::new(mode).with_live_rules(rules);
    match TtyPrompter::available() {
        Some(prompter) => session.with_prompter(Box::new(prompter)),
        None => session,
    }
}

/// Reports a turn that could not start, in the same shape as one that failed.
fn fail_turn(sink: &mut dyn EventSink, message: String) -> Result<ExitCode, AppError> {
    sink.emit(&Event::Error { message })?;
    Ok(ExitCode::from(TURN_FAILURE_EXIT_CODE))
}

/// Reports a command that produced no output, on the diagnostic stream.
///
/// `sessions` and `session` are not turns: they have no event stream, so a
/// failure is a plain diagnostic and stdout stays empty rather than carrying
/// half a document a caller might try to parse.
fn fail_command(stderr: &mut dyn Write, message: &str) -> Result<ExitCode, AppError> {
    writeln!(stderr, "xfx: {message}")?;
    Ok(ExitCode::from(REJECTED_EXIT_CODE))
}

/// A store that can only read, rooted at the configured profile home.
///
/// A machine with no home -- `HOME` unset, empty or relative
/// ([`crate::config::home_dir`]) -- has no store, rather than one rooted at
/// a relative `.xfx`, which is the workspace's own project directory. An
/// unusable path is reported by the operation that needed it rather than by
/// refusing to start.
fn read_only_store(config: &RuntimeConfig) -> Option<SessionStore> {
    config.profile_dir.as_deref().map(SessionStore::read_only)
}

/// Why a store command did nothing: there is no home to find the store in.
/// Upstream's words with this product's name (`no_home_dir_reason`,
/// `src/core/shared/io.zig:1381@1790ba8e6`): a relative `HOME` is set, and is
/// none.
pub(crate) const HOME_NOT_SET: &str = "HOME is not set to an absolute path";

/// `xfx <kind>: ` and why, on stderr, and the rejected exit.
fn refuse_without_home(stderr: &mut dyn Write, kind: &str) -> Result<ExitCode, AppError> {
    writeln!(stderr, "xfx {kind}: {HOME_NOT_SET}")?;
    Ok(ExitCode::from(REJECTED_EXIT_CODE))
}

/// What `status` says about the session a turn in this workspace would continue.
///
/// Read-only and best-effort: `status` describes the machine, so a store that
/// cannot be read is reported as "nothing to continue" rather than as a failed
/// command. A session that exists but is damaged is visible through `doctor`'s
/// job, not by making `status` refuse to run.
fn session_facts(config: &RuntimeConfig) -> SessionFacts {
    let Some(store) = read_only_store(config) else {
        return SessionFacts::default();
    };
    match store.detail(&Selector::Last, &config.workspace_root) {
        Ok(detail) => SessionFacts {
            history_turns: detail.state.turns.len() as u64,
            permission_grants: detail.state.grants.len() as u64,
        },
        Err(_) => SessionFacts::default(),
    }
}

/// Resolves configuration for the current directory.
pub(crate) fn load_config() -> Result<RuntimeConfig, AppError> {
    Ok(load_config_with_env()?.1)
}

/// The same, keeping the environment it was resolved from.
///
/// Only `setup` needs it: finding the daemon means reading llmux's own
/// configuration file, whose location comes from `LLMUX_CONFIG` or
/// `XDG_CONFIG_HOME`. Those are llmux's and XDG's variables rather than xfx's,
/// and passing them through the same injected [`Environment`] every other
/// setting travels in is what keeps that reading testable without a test having
/// to mutate the process environment.
fn load_config_with_env() -> Result<(Environment, RuntimeConfig), AppError> {
    let workspace = std::env::current_dir().map_err(ConfigError::Workspace)?;
    let env = Environment::from_process();
    let config = RuntimeConfig::load_with(&env, &workspace)?;
    // Where a link in a workspace skill root may resolve, for every discovery
    // this process makes from now on, as upstream configures it once at
    // launch (`setConfiguredSymlinkAuthorities`, `app_lifecycle.zig:709`).
    crate::skills::discovery::set_authorities(crate::skills::discovery::Authorities::new(
        &config.skill_symlink_authorities,
        &config.skill_symlink_authorities_env,
    ));
    Ok((env, config))
}

/// Runs `xfx setup <provider>` and reports what it did, or why it did not.
///
/// A failure is reported in whichever shape the caller asked for, matching
/// `ask`: text goes to stderr so stdout stays empty, and `--json` puts exactly
/// one terminal document on stdout so a caller parsing it gets a document
/// whatever happened.
async fn setup_provider(
    config: &RuntimeConfig,
    env: &Environment,
    provider: ProviderId,
    url: Option<&str>,
    json: bool,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<ExitCode, AppError> {
    let format = OutputFormat::from_json_flag(json);
    match crate::provider::setup::run(config, env, provider, url).await {
        Ok(report) => {
            let snapshot = SetupSnapshot::new(&report);
            write!(stdout, "{}", snapshot.render(format))?;
            // On stderr in both modes: credentials and overrides are facts about the
            // operator's shell rather than about the setup, and a `--json` caller's
            // stdout has to stay exactly one document.
            if let Some(warning) = snapshot.override_warning() {
                writeln!(stderr, "{warning}")?;
            }
            if let Some(warning) = snapshot.credential_warning() {
                writeln!(stderr, "{}", warning)?;
            }
            Ok(ExitCode::SUCCESS)
        }
        Err(err) => match format {
            OutputFormat::Json => {
                let mut sink = JsonlSink::new(stdout);
                sink.emit(&Event::Error {
                    message: err.to_string(),
                })?;
                Ok(ExitCode::from(TURN_FAILURE_EXIT_CODE))
            }
            OutputFormat::Text => fail_command(stderr, &err.to_string()),
        },
    }
}

/// Builds the diagnostic checks in a fixed order: what xfx is looking at, what
/// it read, whether it can authenticate, and what it resolved.
fn doctor_checks(config: &RuntimeConfig) -> Vec<DoctorCheck> {
    let mut checks = vec![DoctorCheck::new(
        "workspace",
        CheckStatus::Ok,
        format!("using workspace {}", config.workspace_root.display()),
    )];

    checks.push(config_presence_check(config));
    for diagnostic in &config.diagnostics {
        checks.push(DoctorCheck::new(
            "config",
            CheckStatus::Warn,
            diagnostic.detail(),
        ));
    }

    // Only when something is wrong with it. A provider that is configured and
    // usable is already reported by the snapshot's own `provider` field, and a
    // check that always fires would be a line that means nothing when it is
    // green and is therefore not read when it is not.
    if let Some(check) = provider_check(config) {
        checks.push(check);
    }

    checks.push(auth_check(config));

    checks.push(permissions_check(config.permission_mode));
    checks.push(sessions_check(config));

    // fx's words: `full access`, not the wire `yolo` (`doctor_runtime.zig:237-240`,
    // `:529-535@481104fd`).
    checks.push(DoctorCheck::new(
        "startup",
        CheckStatus::Ok,
        format!(
            "resolved model={}, permission_mode={}, agent_step_limit={}",
            config.model,
            config.permission_mode.display_label(),
            config.max_agent_steps
        ),
    ));
    // A load fx's fails says so in place of the config and startup checks
    // (`doctor_runtime.zig:92-104@481104fd`, `formatConfigLoadFailure`).
    if let Some(error) = config.launch_refusal(crate::config::Launch::Status) {
        let fail = |name: &str, what: &str| {
            DoctorCheck::new(name, CheckStatus::Fail, format!("{what}: {error}"))
        };
        checks.retain(|check| check.name != "config" && check.name != "startup");
        checks.insert(1, fail("config", "failed to load config"));
        checks.push(fail("startup", "failed to resolve startup settings"));
    } else if let Some(error) = config.launch_refusal(crate::config::Launch::Ask) {
        // `status` answers for a profile no turn starts with, so that is said
        // here, and as a failure (`doctor_runtime.zig:349-371` at v0.0.21).
        let detail = format!(
            "`xfx ask` refuses ~/{}/settings.json: {error}",
            crate::config::PROFILE_DIR_NAME
        );
        checks.insert(1, DoctorCheck::new("config", CheckStatus::Fail, detail));
    }
    checks
}

/// Reports a provider that cannot run, and nothing when it can.
///
/// The one way the llmux provider is broken from `doctor`'s point of view is
/// having no endpoint: the operator selected it and either never named a URL or
/// named one the endpoint policy refused. It is a failure rather than a warning
/// because no turn can run at all, however easy it is to fix, and the detail
/// names the command that fixes it.
///
/// It is decided from configuration alone. `doctor` is the command that is
/// always safe to run, so it does not probe the daemon to find out whether it is
/// up -- that is `xfx setup llmux`'s job, and it is the one that writes.
fn provider_check(config: &RuntimeConfig) -> Option<DoctorCheck> {
    // An unreadable provider selection fails rather than warns: nothing selected a
    // provider, so there is no turn this machine can run at all.
    if let Some(rejected) = &config.provider_rejected {
        return Some(DoctorCheck::new(
            "provider",
            CheckStatus::Fail,
            crate::output::rejected_provider_help(rejected),
        ));
    }
    if config.provider != ProviderId::Llmux || config.llmux_url.is_some() {
        return None;
    }
    // Fail rather than warn. `auth` is a separate axis and stays accurate -- this
    // provider really does need no credential -- but every turn on this machine
    // refuses, and a `doctor` that reported `fail=0` would be telling its owner
    // the setup is fine while `xfx ask` refuses one hundred percent of the time.
    Some(DoctorCheck::new(
        "provider",
        CheckStatus::Fail,
        format!(
            "provider=llmux, but no usable `llmux_url` is configured, so every turn \
             refuses; {}",
            crate::llmux::SETUP_HINT
        ),
    ))
}

/// Reports whether the configured provider can authenticate at all.
///
/// The two providers are asked different questions, because they need different
/// things. The Gateway needs a bearer credential and a machine without one is a
/// failure. llmux needs none: a keyless loopback request is what the daemon
/// accepts, and it holds the operator's model credentials itself -- so failing
/// that machine, and telling its owner to set two Vercel variables, would be a
/// diagnosis of a provider they configured away from.
fn auth_check(config: &RuntimeConfig) -> DoctorCheck {
    if config.provider == ProviderId::Llmux {
        return DoctorCheck::new(
            "auth",
            CheckStatus::Ok,
            "provider=llmux needs no credential: a loopback request is accepted keyless, \
             and xfx neither reads nor forwards an llmux key",
        );
    }
    if config.provider_rejected.is_some() {
        // The `provider` check already fails and names the setting; saying
        // anything about a credential here would be advice about the wrong
        // problem, and a second Fail would double-count one broken setting.
        return DoctorCheck::new(
            "auth",
            CheckStatus::Warn,
            "no provider was validly chosen, so there is no credential question to answer",
        );
    }
    match &config.credential {
        Some(credential) => DoctorCheck::new(
            "auth",
            CheckStatus::Ok,
            format!("{} is configured", credential.source_label()),
        ),
        None => DoctorCheck::new("auth", CheckStatus::Fail, crate::output::MISSING_AUTH_HELP),
    }
}

/// Reports what the current mode will and will not do without being asked.
///
/// This check exists because the most confusing failure in the whole permission
/// system is invisible from the outside: `ask` mode in a pipe refuses every
/// change, correctly, and the only symptom is a model that keeps apologizing.
/// Saying so here turns that into a diagnosis. `yolo` is reported as a warning
/// even though nothing is wrong with it, because a machine configured that way
/// is a fact its owner should be reminded of.
fn permissions_check(mode: PermissionMode) -> DoctorCheck {
    let sandbox = crate::output::SANDBOX_LABEL;
    match mode {
        PermissionMode::Ask => {
            let (status, detail) = match TtyPrompter::available() {
                Some(_) => (
                    CheckStatus::Ok,
                    "mode=ask: changes and commands will ask for approval on this terminal"
                        .to_string(),
                ),
                None => (
                    CheckStatus::Warn,
                    "mode=ask, but this run has no terminal to ask on, so a change or a command that no rule of yours allows will be refused; --auto runs bounded workspace changes and recognized read-only commands".to_string(),
                ),
            };
            DoctorCheck::new("permissions", status, detail)
        }
        PermissionMode::Auto => {
            let rest = match TtyPrompter::available() {
                Some(_) => "asks for approval on this terminal",
                None => "is refused, because this run has no terminal to ask on",
            };
            DoctorCheck::new(
                "permissions",
                CheckStatus::Ok,
                format!(
                    "mode=auto: bounded workspace changes and reporting commands run without asking; anything else that no rule of yours allows, such as compiling or running project code, {rest}; sandbox={sandbox}"
                ),
            )
        }
        PermissionMode::Yolo => DoctorCheck::new(
            "permissions",
            CheckStatus::Warn,
            // xfx's own check (fx's doctor has none); its word is the lines' beside it.
            format!(
                "mode=full access: no permission check runs but the file tools' two: your deny rules, and a question before a change to xfx's own settings, its MCP servers or your ~/.xfx/AGENTS.md; sandbox={sandbox}"
            ),
        ),
    }
}

/// Reports what the session store holds, and what it holds that xfx cannot use.
///
/// Three facts, in one line, and each of them is something a user can otherwise
/// only discover by accident:
///
/// - how many sessions are recorded, so `~/.xfx` is not a black box;
/// - how many session directories could not be trusted -- a store that is
///   quietly losing conversations should say so out loud rather than only in the
///   `skipped_invalid` field of a listing nobody reads; and
/// - how many staged manifests were left behind by a process that died between
///   staging and rename. `session/store.rs` promises exactly this report as the
///   reason it never unlinks a stage file it did not create, and until now that
///   promise had no reader. They are inert, but they are also the only visible
///   evidence that xfx was killed mid-write.
///
/// It is a report, not a repair: nothing here deletes, rebuilds, or compacts
/// anything. Read-only and bounded, so `doctor` stays a command that is always
/// safe to run.
fn sessions_check(config: &RuntimeConfig) -> DoctorCheck {
    // A warning, as upstream's `state` check is one for `HomeNotSet`
    // (`appendStateChecks`, `src/core/cli/doctor_runtime.zig:255-261@481104fd`).
    let Some(store) = read_only_store(config) else {
        return DoctorCheck::new(
            "sessions",
            CheckStatus::Warn,
            format!("cannot read the session store: {HOME_NOT_SET}"),
        );
    };
    let listed = match store.list(&ListFilter::new(ListScope::AllWorkspaces).with_limit(usize::MAX))
    {
        Ok(listed) => listed,
        Err(err) => {
            return DoctorCheck::new(
                "sessions",
                CheckStatus::Warn,
                format!("cannot read the session store: {err}"),
            )
        }
    };
    let stages = leftover_stage_count(store.sessions_dir());

    // "at least", never a bare number that could be a ceiling reported as a
    // total: the listing is bounded twice, once by the limit it was asked for
    // and once by the store's own scan cap.
    let mut detail = if listed.truncated || listed.has_more {
        format!(
            "at least {} session(s) recorded; the store holds more than xfx reads in one pass",
            listed.sessions.len()
        )
    } else {
        format!("{} session(s) recorded", listed.sessions.len())
    };
    let mut status = CheckStatus::Ok;
    if listed.skipped_invalid > 0 {
        status = CheckStatus::Warn;
        let _ = write!(
            detail,
            "; {} session director{} could not be read and {} skipped by `xfx sessions`",
            listed.skipped_invalid,
            if listed.skipped_invalid == 1 {
                "y"
            } else {
                "ies"
            },
            if listed.skipped_invalid == 1 {
                "is"
            } else {
                "are"
            },
        );
    }
    if stages > 0 {
        status = CheckStatus::Warn;
        let _ = write!(
            detail,
            "; {stages} staged manifest file(s) left by an interrupted write remain under {} \
             (inert, and never read as session state)",
            store.sessions_dir().display()
        );
    }
    DoctorCheck::new("sessions", status, detail)
}

/// Counts leftover `*.staged` files under the session store.
///
/// Depth-bounded by construction: exactly one directory level below `sessions`,
/// which is the only place xfx's own staging writes, and only entries whose name
/// ends in that suffix. `DirEntry::file_type` does not follow symbolic links, so
/// a link planted in the store cannot make this walk somewhere else. A path it
/// cannot read contributes nothing rather than failing the check -- why it
/// cannot be read is already reported by the check above.
fn leftover_stage_count(sessions_dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(sessions_dir) else {
        return 0;
    };
    let mut count = 0usize;
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let Ok(inner) = std::fs::read_dir(entry.path()) else {
            continue;
        };
        count += inner
            .flatten()
            .filter(|file| {
                file.file_name()
                    .to_string_lossy()
                    .ends_with(crate::session::STAGE_SUFFIX)
            })
            .count();
    }
    count
}

/// Reports which settings layers were found, and which were found but ignored.
///
/// A file that exists but could not be parsed is the case that most needs to be
/// said out loud: the user wrote settings, xfx silently ran without them, and
/// reporting "no config files found" would tell them to go looking for a file
/// that is already there. Presence and usability are therefore reported
/// separately.
fn config_presence_check(config: &RuntimeConfig) -> DoctorCheck {
    // Paths are written in their documented `~/.xfx/...` and `.xfx.json` forms
    // rather than expanded, so the detail is stable across machines and carries
    // no home directory name into a pasted report.
    let profile = format!("~/{}/settings.json", crate::config::PROFILE_DIR_NAME);
    let project = crate::config::PROJECT_SETTINGS_FILE.to_string();

    let layers = [
        (
            config.user_settings_present,
            config.user_settings_loaded,
            profile,
        ),
        (
            config.project_settings_present,
            config.project_settings_loaded,
            project,
        ),
    ];

    let mut loaded: Vec<&str> = Vec::new();
    let mut unusable: Vec<&str> = Vec::new();
    for (present, was_loaded, name) in &layers {
        if *was_loaded {
            loaded.push(name);
        } else if *present {
            unusable.push(name);
        }
    }

    if loaded.is_empty() && unusable.is_empty() {
        return DoctorCheck::new(
            "config",
            CheckStatus::Warn,
            "no config files found; using defaults and env overrides",
        );
    }

    if unusable.is_empty() {
        return DoctorCheck::new(
            "config",
            CheckStatus::Ok,
            format!("loaded settings from {}", loaded.join(", ")),
        );
    }

    // The specific reason each layer was rejected is reported by its own
    // diagnostic check; this one states the consequence.
    let mut detail = format!("found but could not use {}", unusable.join(", "));
    if loaded.is_empty() {
        detail.push_str("; using defaults and env overrides");
    } else {
        detail.push_str(&format!("; loaded settings from {}", loaded.join(", ")));
    }
    DoctorCheck::new("config", CheckStatus::Warn, detail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Cli;

    async fn run_capture(command: Command) -> (ExitCode, String, String) {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = run_with(Cli { command }, &mut stdout, &mut stderr)
            .await
            .expect("run succeeds");
        (
            code,
            String::from_utf8(stdout).unwrap(),
            String::from_utf8(stderr).unwrap(),
        )
    }

    #[tokio::test]
    async fn version_prints_the_version_line_on_stdout() {
        let (_, stdout, stderr) = run_capture(Command::Version).await;
        assert_eq!(stdout, format!("xfx {}\n", crate::build_info().version()));
        assert_eq!(stderr, "");
    }

    #[tokio::test]
    async fn help_goes_to_stdout_verbatim() {
        let (_, stdout, stderr) = run_capture(Command::Help {
            page: "PAGE".to_string(),
        })
        .await;
        assert_eq!(stdout, "PAGE");
        assert_eq!(stderr, "");
    }

    #[tokio::test]
    async fn a_rejection_goes_to_stderr_and_terminates_its_line() {
        let (_, stdout, stderr) = run_capture(Command::Rejected {
            message: "nope".to_string(),
        })
        .await;
        assert_eq!(stdout, "");
        assert_eq!(stderr, "nope\n");
    }

    #[tokio::test]
    async fn a_rejection_that_already_ends_in_a_newline_is_not_double_spaced() {
        let (_, _, stderr) = run_capture(Command::Rejected {
            message: "nope\n".to_string(),
        })
        .await;
        assert_eq!(stderr, "nope\n");
    }

    #[tokio::test]
    async fn the_shell_is_dispatched_and_refuses_a_test_harness_that_is_not_a_terminal() {
        // Under `cargo test` there is no terminal, so this exercises the arm
        // and the refusal at once -- and proves the refusal goes to the stderr
        // it was handed rather than to the process's own. The arm loads the
        // configuration first, from a home of the case's own
        // (`crate::test_env`), never the one running the suite.
        let home = tempfile::tempdir().expect("a home");
        let _process = crate::test_env::FakeProcess::new()
            .home(home.path())
            .enter();
        let (code, stdout, stderr) = run_capture(Command::Interactive {
            resume: None,
            bash_only: false,
        })
        .await;
        assert_eq!(
            format!("{code:?}"),
            format!("{:?}", ExitCode::from(REJECTED_EXIT_CODE))
        );
        assert_eq!(stdout, "");
        assert!(stderr.contains("interactive terminal"), "{stderr}");
        assert!(stderr.contains("xfx ask"), "{stderr}");
    }

    #[tokio::test]
    async fn a_resume_the_line_shell_cannot_honour_is_refused_rather_than_ignored() {
        // The line shell opens a fresh conversation on its first prompt, so
        // running it here would answer `--resume <id>` with a session that is
        // not the one named.
        let (code, stdout, stderr) = run_capture(Command::Interactive {
            bash_only: false,
            resume: Some(crate::session::Selector::Last),
        })
        .await;
        assert_eq!(
            format!("{code:?}"),
            format!("{:?}", ExitCode::from(REJECTED_EXIT_CODE))
        );
        assert_eq!(stdout, "");
        assert_eq!(stderr, format!("{RESUME_NEEDS_THE_TUI}\n"));
        assert!(stderr.contains("xfx ask --resume"), "{stderr}");
    }

    #[test]
    fn the_interrupt_notice_bounds_its_promise_to_the_turn_that_is_stopping() {
        // The sentence itself, spelled out rather than derived, because it is a
        // policy literal three surfaces share and a test that imported it would
        // pass whatever it became. What it may not say is the thing that is
        // false the moment the turn concludes: an unconditional "press Ctrl-C
        // again to exit". `interactive`'s `Interrupts` goes back to `Idle` at
        // `end_turn` and answers the next press with a fresh prompt line, and
        // pins that beside its own table. (The TUI's promise is its hint row's
        // now, and `crate::tui::gesture` pins that one.)
        assert_eq!(
            INTERRUPT_NOTICE,
            "xfx: interrupted -- stopping the turn; another Ctrl-C before it \
             stops exits."
        );
        // And it still fits one row of a standard terminal: the line shell
        // writes it under the answer it is interrupting, and a sentence that
        // wrapped would spend a second row of it -- which is why the qualifier
        // above replaced words rather than being added to them.
        assert!(
            INTERRUPT_NOTICE.len() <= 78,
            "the notice no longer fits one row of an 80-column terminal: {} \
             characters",
            INTERRUPT_NOTICE.len()
        );
    }

    #[test]
    fn a_turn_that_cannot_start_reports_one_error_event_and_a_failure_code() {
        let mut sink = crate::output::RecordingSink::new();
        let code = fail_turn(&mut sink, "no credential".to_string()).expect("reported");
        assert_eq!(sink.events().len(), 1);
        assert!(matches!(sink.events()[0], Event::Error { .. }));
        assert_eq!(
            format!("{code:?}"),
            format!("{:?}", ExitCode::from(TURN_FAILURE_EXIT_CODE))
        );
    }
}
