//! `terminal`: run a command, wait for it, stop it.
//!
//! Three actions. `exec` starts a command and answers with its result, or, when
//! the command is still running after `yield_time_ms`, with what it has printed
//! and an id. `wait` answers what it has printed since; `stop` ends it. Upstream
//! v0.0.21 calls them `run`, `interact` and `stop` (`action_schema`,
//! `vercel-labs/fx@v0.0.21 src/builtins/tools.zig:99-113`). Its `interact` also
//! types into a command that has a terminal (`tty`, `chars`); xfx gives a
//! command no terminal and no input, and the tool's text says so. Older
//! upstream names -- `start`, `read`, `write`, `monitor`, `resize`, `signal`,
//! `close` -- are not in the schema: advertisement is a promise.
//!
//! **An id outlives the call that made it and not the authority behind it.**
//! What runs is decided once, at `exec`. `wait` reads output that decision
//! already covers and `stop` ends the command, so neither asks again and
//! neither can start anything; an id is worth something only in the
//! conversation whose decision it came from, and ends with it
//! ([`super::commands`]).
//!
//! # Two routes, one of which involves no shell
//!
//! [`crate::permission::classify`] either reduces the command to an exact argv
//! or names the effect that stopped it:
//!
//! - **Direct.** The argv is executed with no shell process anywhere. Nothing
//!   re-parses the command text, so quoting, globbing, substitution, and
//!   redirection are not merely disallowed -- there is no component present that
//!   could perform them. This is the only route `auto` admits by itself.
//! - **Reviewed shell.** `/bin/bash --noprofile --norc -c <command>` in every
//!   mode -- `/bin/sh -c <command>` where there is no `/bin/bash` -- with the
//!   exact shell, text, cwd, and environment that were fingerprinted at
//!   admission. Outside full access it needs an allow rule, a session grant
//!   or the user's approval.
//!
//! # What bounds it
//!
//! The output kept of each stream, the time a call waits, and the turn's
//! cancellation flag. A command has no time limit of its own unless the call
//! gave one (`timeout_ms`): a build that takes ten minutes is not a hang, and
//! the call comes back long before it to say it is still running. Exit status
//! and terminating signal are reported as facts rather than translated into
//! success or failure: a compiler that exits 1 has answered the question, and
//! a process killed by SIGSEGV has not.
//!
//! There is no OS sandbox. `status` reports `sandbox=none`, and the environment
//! is built rather than inherited so that xfx's own Gateway credential cannot
//! reach a child (design, "Risks and controls").

use std::io::Read;
use std::process::Child;
#[cfg(test)]
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::permission::{CommandPlan, Decided, PolicyDecision, ProposedAction};

use super::commands::{Running, Stop, Waited};
use super::head_tail::HeadTail;
use super::spec::{
    nonblank, object, optional_bool, optional_integer, optional_string, required_string, Activity,
    InputSchema, Outcome as CallOutcome, PermissionKind, Presentation, Property, PropertyKind,
    ToolContext, ToolInput, ToolResult, ToolSpec,
};

/// How long `exec` and `wait` wait for a command unless the call says, and the
/// most a call may say (`default_yield_time_ms`, `max_wait_ceiling_ms`,
/// `vercel-labs/fx@v0.0.21 src/core/execution/managed_execution_contract.zig:
/// 6-9`). One default for both: upstream's `interact` comes back after five
/// seconds, which spends a request on a command that is only slow.
const DEFAULT_YIELD_MS: u64 = 30_000;
const MAX_YIELD_MS: u64 = 300_000;

/// How often a running command notices a timeout or a cancellation.
pub(super) const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// How long a command its turn stopped is given to end on the `SIGTERM` it is
/// sent first, before the group is killed: upstream's
/// `foreground_target_termination_grace_ms` (`vercel-labs/fx@c1db9191
/// src/core/execution/command_runner.zig:85`), the supervisor's grace a
/// captured command runs under (`executeProcessWithDetachedSession`, the
/// `.foreground_supervisor` protocol, `:1434`) -- the parent's own
/// escalation, 800 ms (`updateTerminationSignal`, `:3404-3408`), comes after
/// it. A timeout gets no grace (`:3395-3400`).
const TERMINATION_GRACE: Duration = Duration::from_millis(700);

/// How long xfx will wait for a killed command's pipes to close.
///
/// A child that spawns a grandchild and exits leaves the grandchild holding the
/// inherited stdout. Killing the process group normally closes it; a process
/// that escaped its group with `setsid` will not. Waiting forever for that pipe
/// would turn "the command finished" into "xfx hangs", so the wait is bounded
/// and the shortfall is disclosed in the output.
pub(super) const DRAIN_GRACE: Duration = Duration::from_millis(1_500);

/// How many more times, at most, a killed command's process group is signalled
/// once its leader has exited and before the leader is collected.
///
/// Two rounds, not a duration: this is a bound on work, not a promise about
/// wall-clock time, which a loaded machine does not let anyone make. What the
/// rounds wait for before they start is an event, the leader's exit, and not a
/// clock; see `sweep_anchored`.
const ANCHORED_ROUNDS: u32 = 2;

// A sweep of zero rounds would signal nothing after the leader's exit, which is
// the escape `sweep_anchored` exists to close.
const _: () = assert!(ANCHORED_ROUNDS > 0);

/// How many times the group is *asked* whether it is gone before xfx stops
/// waiting for it. Also a round bound rather than a time one; nothing is
/// signalled in these rounds, so their only cost is the wait.
const GROUP_SETTLE_ROUNDS: u32 = 20;

// `settled` reports "gone" if it never gets to ask, so asking at least once is
// part of the type rather than part of the reading.
const _: () = assert!(GROUP_SETTLE_ROUNDS > 0);

/// How long the sweep pauses between rounds.
const GROUP_KILL_PAUSE: Duration = Duration::from_millis(2);

const EXEC: &str = "exec";
const WAIT: &str = "wait";
const STOP: &str = "stop";
const ACTIONS: &[&str] = &[EXEC, WAIT, STOP];

const TERMINAL_DESCRIPTION: &str = "Run a command in the workspace and get its captured result: exit status, standard output, and standard error. \
Action exec starts a command. If it is still running after yield_time_ms, the result has what it printed so far and a session_id, and the command keeps running: call again with action wait to get what it prints next, or action stop to end it. Never start it again. \
Nothing ends a command for taking long unless timeout_ms says so. \
A command ends with everything it started, & and nohup jobs too, when it exits, when it is stopped, and when the session or xfx ends; only a process that moved to a session of its own is left. \
To run two things at once, start each with its own exec and a short yield_time_ms, then wait for each. \
A command has no terminal and no input: an interactive program cannot be typed into. \
A recognized read-only command runs as an exact argument list with no shell, so quoting, globbing, variable substitution, redirection, and operators such as |, &&, ;, and > are not expanded and take the command off the automatic route. \
Every other command runs in Bash (/bin/sh on a system without /bin/bash). \
Every command, read-only or not, is subject to the current approval policy, once, at exec. \
Commands that compile or run project code are never on the automatic route, even though the automatic mode may have written the files they would compile; this includes cargo test, build, check, clippy, bench, run, and fmt, because a cargo alias in .cargo/config.toml can redirect any subcommand that is not a cargo built-in. \
The automatic cargo surface is cargo --version, cargo -V, cargo --list, and cargo metadata --no-deps. \
Operands must be relative, must not contain .., and must not resolve outside the authorized roots. \
Anything else is off the automatic route too. \
Output is captured, not streamed, and each result has only what is new since the last one, its middle left out past a fixed size. \
There is no sandbox: an approved command runs with the invoking user's privileges. \
When to use: build, test, lint, run a server or another agent beside your work, or work with version control. \
Commands that publish, install, delete or access the network must be within the scope the user authorized and follow the same approval policy. Respect refusals. \
When NOT to use: reading or searching files (use the file tools) or running programs that require interactive input.";

pub(crate) const BASH_ONLY_DESCRIPTION: &str = "Your only tool. Action exec runs a command in the workspace. Use it to inspect, search, edit, test and verify results. When useful, write a small helper script in the workspace, test it and reuse it in later commands. Files persist across calls. Shell variables and cwd do not. If a command is still running after yield_time_ms, you get what it printed so far and a session_id, and it keeps running: action wait gets what it prints next, action stop ends it. Never start it again. To run two things at once, start each with its own exec and a short yield_time_ms, then wait for each. Nothing ends a command for taking long unless timeout_ms says so. A command ends with everything it started, & and nohup jobs too, when it exits, when it is stopped, and when the session or xfx ends. It has no terminal and no input. Recognized read-only commands run without a shell, all others in Bash (/bin/sh on a system without /bin/bash). Every command is subject to the current approval policy, once, at exec. Respect refusals. Output is bounded and approved processes are not sandboxed.";

const fn property(name: &'static str, kind: PropertyKind, description: &'static str) -> Property {
    Property {
        name,
        kind,
        description,
        allowed: &[],
        array: None,
    }
}

pub const TERMINAL: ToolSpec = ToolSpec::new(
    "terminal",
    TERMINAL_DESCRIPTION,
    PermissionKind::RunCommand,
    Presentation::new(Activity::Command, "Running", "Ran", "command"),
    InputSchema {
        properties: &[
            Property {
                name: "action",
                kind: PropertyKind::String,
                description: "exec runs a command, wait waits for one that is still running, stop ends it.",
                allowed: ACTIONS,
                array: None,
            },
            property(
                "command",
                PropertyKind::String,
                "For exec: the command to run, as one line.",
            ),
            property(
                "cwd",
                PropertyKind::String,
                "For exec: directory to run in, inside an authorized root. Defaults to the workspace root.",
            ),
            property(
                "session_id",
                PropertyKind::String,
                "For wait and stop: the id a result gave a command that was still running.",
            ),
            property(
                "yield_time_ms",
                PropertyKind::Integer,
                "For exec and wait: how long to wait for the command to end before returning, up to 300000. Default 30000. For a command you expect to take longer, set a little more than its expected time.",
            ),
            property(
                "timeout_ms",
                PropertyKind::Integer,
                "For exec: kill the command after this long. Only when asked for a deadline.",
            ),
            property(
                "force",
                PropertyKind::Boolean,
                "For stop: kill the command at once, without asking it to end first.",
            ),
        ],
        required: &["action"],
    },
    decode_terminal,
    validate_terminal,
    execute_terminal,
);

/// The decoded arguments of one `terminal` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalInput {
    Exec {
        command: String,
        cwd: Option<String>,
        yield_ms: u64,
        /// The deadline the call asked for. There is none otherwise.
        timeout_ms: Option<u64>,
    },
    Wait {
        session_id: String,
        yield_ms: u64,
    },
    Stop {
        session_id: String,
        force: bool,
    },
}

impl TerminalInput {
    /// What the call's row names: the command, or the id of one until the
    /// session it runs in names it ([`ToolContext::shown`]).
    pub(super) fn target(&self) -> &str {
        match self {
            Self::Exec { command, .. } => command,
            Self::Wait { session_id, .. } | Self::Stop { session_id, .. } => session_id,
        }
    }

    /// Upstream's verbs for a call about a command that already runs
    /// (`presentation`, `vercel-labs/fx@v0.0.21 src/tools/shell/shell.zig:
    /// 3486-3506`).
    pub(super) fn presentation(&self) -> Option<Presentation> {
        let verbs = |running, done| {
            Some(Presentation::new(
                Activity::Command,
                running,
                done,
                "command",
            ))
        };
        match self {
            Self::Exec { .. } => None,
            Self::Wait { .. } => verbs("Waiting for", "Observed"),
            Self::Stop { .. } => verbs("Stopping", "Stopped"),
        }
    }
}

fn decode_terminal(input: &Value) -> Result<ToolInput, String> {
    let object = object("terminal", input)?;
    let action = required_string("terminal", object, "action")?;
    // A field of another action is refused rather than dropped: a `wait` with
    // a `command` in it did not run that command, and has to say so. A model
    // held to a strict schema sends every field, empty.
    let foreign: &[&str] = match action.as_str() {
        EXEC => &["session_id", "force"],
        WAIT => &["command", "cwd", "timeout_ms", "force"],
        STOP => &["command", "cwd", "timeout_ms"],
        _ => {
            return Err(format!(
                "terminal field `action` must be one of {}",
                ACTIONS.join(", ")
            ))
        }
    };
    let given = |name: &&&str| {
        !matches!(
            object.get(**name),
            None | Some(Value::Null | Value::Bool(false))
        ) && object.get(**name).and_then(Value::as_str) != Some("")
    };
    if let Some(field) = foreign.iter().find(given) {
        return Err(format!("terminal action {action} does not take `{field}`"));
    }
    let yield_ms = || {
        optional_integer("terminal", object, "yield_time_ms", 0)
            .map(|ms| ms.map_or(DEFAULT_YIELD_MS, |ms| (ms as u64).min(MAX_YIELD_MS)))
    };
    let session_id = || required_string("terminal", object, "session_id");
    Ok(ToolInput::Terminal(match action.as_str() {
        EXEC => TerminalInput::Exec {
            command: required_string("terminal", object, "command")?,
            cwd: optional_string("terminal", object, "cwd")?,
            yield_ms: yield_ms()?,
            timeout_ms: optional_integer("terminal", object, "timeout_ms", 1)?.map(|ms| ms as u64),
        },
        WAIT => TerminalInput::Wait {
            session_id: session_id()?,
            yield_ms: yield_ms()?,
        },
        _ => TerminalInput::Stop {
            session_id: session_id()?,
            force: optional_bool("terminal", object, "force")?,
        },
    }))
}

/// What a row says of a command nobody can name: upstream's words
/// (captured on fx v0.0.21: `Failed session nobody`).
pub(crate) fn unnamed(id: &str) -> String {
    format!("session {id}")
}

/// The id of the running command a call to `spec` is about, when it is about
/// one.
pub(crate) fn asked_about(spec: &ToolSpec, input: &Value) -> Option<String> {
    let id = input
        .get("session_id")
        .filter(|_| spec.name() == TERMINAL.name())?;
    id.as_str().map(str::to_string)
}

fn validate_terminal(input: &ToolInput) -> Result<(), String> {
    let ToolInput::Terminal(input) = input else {
        return Err("terminal received arguments that belong to another tool".to_string());
    };
    let TerminalInput::Exec { command, cwd, .. } = input else {
        return nonblank("terminal", "session_id", input.target());
    };
    nonblank("terminal", "command", command)?;
    if let Some(cwd) = cwd {
        nonblank("terminal", "cwd", cwd)?;
    }
    Ok(())
}

fn execute_terminal(input: &ToolInput, context: &ToolContext) -> ToolResult {
    let ToolInput::Terminal(input) = input else {
        return ToolResult::failure("terminal received arguments that belong to another tool");
    };
    let (command, cwd, yield_ms, timeout_ms) = match input {
        TerminalInput::Exec {
            command,
            cwd,
            yield_ms,
            timeout_ms,
        } => (command, cwd.as_deref(), *yield_ms, *timeout_ms),
        TerminalInput::Wait {
            session_id,
            yield_ms,
        } => {
            return match context.commands().find(session_id) {
                Ok(running) => wait_for(&running, *yield_ms, context),
                Err(unknown) => ToolResult::failure(unknown),
            }
        }
        TerminalInput::Stop { session_id, force } => {
            return match context.commands().find(session_id) {
                Ok(running) => {
                    running.stop(if *force { Stop::Kill } else { Stop::Ask });
                    running.wait_for_its_end();
                    context.commands().forget(&running);
                    let max = context.limits().max_output_bytes;
                    running.report().stopped(&running, max)
                }
                Err(unknown) => ToolResult::failure(unknown),
            }
        }
    };

    // Preparation resolves the working directory and classifies the command. It
    // starts nothing: by the time policy sees this, the command is a value.
    let plan = match CommandPlan::prepare(command, context.scope(), cwd, context.limits()) {
        Ok(plan) => plan,
        Err(reason) => return ToolResult::failure(reason),
    };
    if let Some(full) = context.commands().full() {
        return ToolResult::failure(full);
    }

    // The guard is released by the end of this statement; minting takes the
    // same lock. `feedback` is what the user said while answering, owned by
    // this call and carried by whichever result it returns -- including the
    // ones that fail after the decision.
    let Decided { decision, feedback } = context
        .permissions()
        .decide_with_feedback(ProposedAction::Command(&plan));
    let source = match decision {
        PolicyDecision::Allow { source } => source,
        PolicyDecision::Deny { reason, .. } => {
            return ToolResult::refused("terminal", &reason).with_feedback(feedback)
        }
        PolicyDecision::Prompt => {
            return ToolResult::refused("terminal", "the approval was never resolved")
                .with_feedback(feedback)
        }
    };

    // The plan that was judged, unchanged: a sentence is not an argument.
    let authority = context.permissions().mint_command(plan, source);
    // Spent before it is used, so a failure cannot be retried on the same
    // approval.
    if let Err(err) = context.permissions().consume(&authority) {
        return ToolResult::revoked(format!("terminal could not use its authority: {err}"))
            .with_feedback(feedback);
    }
    let plan = authority
        .command()
        .expect("a command authority carries a command plan");

    let started = context.commands().start(
        plan,
        context.limits().max_command_output_bytes,
        timeout_ms.map(Duration::from_millis),
    );
    match started {
        Ok(running) => wait_for(&running, yield_ms, context).with_feedback(feedback),
        Err(reason) => ToolResult::failure(format!("terminal could not run the command: {reason}"))
            .with_feedback(feedback),
    }
}

/// Waits for `running` as long as the call asked, and answers with what is new
/// of it. One that has ended is let go of: its result is the caller's.
fn wait_for(running: &Arc<Running>, yield_ms: u64, context: &ToolContext) -> ToolResult {
    let limit = Duration::from_millis(yield_ms);
    let waited = running.wait(limit, context.cancel(), || context.steered());
    let report = running.report();
    if !matches!(report.ending, Ending::Running { .. }) {
        context.commands().forget(running);
    }
    let max = context.limits().max_output_bytes;
    match waited {
        Waited::Cancelled => report.cancelled(running, max),
        _ => report.into_result(running, max),
    }
}

// ---------------------------------------------------------------------------
// execution
// ---------------------------------------------------------------------------

/// How a command stands, or how it stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ending {
    /// It has not: it runs, and has for this long.
    Running {
        ms: u64,
    },
    Exited(i32),
    /// Killed by a signal. Reported as itself: a segfault is not "exit 139".
    Signalled(i32),
    /// xfx killed it because it ran past the deadline it was given.
    TimedOut {
        ms: u64,
    },
    /// xfx stopped it because it was asked to -- by the turn's cancellation or
    /// by `stop` -- and how it ended.
    Stopped {
        status: Option<std::process::ExitStatus>,
    },
}

/// Why xfx could not confirm that a killed command's process group was gone.
///
/// The kernel's own answer, kept as an answer rather than flattened to a bool:
/// "something is still running in there" and "the question could not be asked"
/// are different failures, and a report that cannot tell them apart is the
/// silent path this sweep exists to close.
///
/// It is a claim that something may still be running, so it is made only about
/// a member that could be: one that is neither dead nor dying and that xfx did
/// not send `SIGKILL` to. A killed process that has not finished exiting, and
/// a zombie its reaper has not collected, keep a group in existence for a
/// while on a loaded machine; neither will run another instruction, and
/// reporting either as a survivor told the model that a process had escaped
/// when none had (`reconsider`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Stranded {
    /// A member that is not dead, not exiting, and was never sent `SIGKILL`
    /// by xfx, and that xfx may signal. Where the kernel cannot be asked
    /// member by member, `kill(-pgid, 0)` succeeding is reported as this.
    Running,
    /// `EPERM`: a member xfx is not permitted to signal, so no kill of xfx's
    /// can have reached it. Where the kernel cannot be asked member by member,
    /// the group answering `kill(-pgid, 0)` with `EPERM` -- which per
    /// `kill(2)` "is returned if any members of the group could not be
    /// signaled" -- is reported as this.
    Unsignalable,
    /// Any other errno, named rather than swallowed.
    Errno(i32),
}

/// Whether something still held a stream open after the command had ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Open {
    No,
    /// Until xfx ended it.
    Ended,
    /// Still, after everything xfx could do.
    Left,
}

impl Open {
    pub(super) fn of(held: bool, left: bool) -> Self {
        match (held, left) {
            (_, true) => Self::Left,
            (true, false) => Self::Ended,
            (false, false) => Self::No,
        }
    }
}

/// What one command produced since the last time it was asked, and how it
/// stands.
pub(super) struct Outcome {
    pub(super) ending: Ending,
    /// What xfx could not end of it, when it had to.
    pub(super) stranded: Option<Stranded>,
    pub(super) stdout: Captured,
    pub(super) stderr: Captured,
}

impl Outcome {
    /// The result's frame up to the status, and the two streams in what is
    /// left of `max` bytes. Each stream is given half of what the frame leaves,
    /// and one that its escaping makes longer than that keeps less of its two
    /// ends, so the registry's own cut ([`ToolResult::clipped`]) never falls
    /// inside the frame.
    fn framed(stdout: Captured, stderr: Captured, of: &Running, max: usize) -> (String, String) {
        let mut out = String::new();
        out.push_str(&format!("<command>{}</command>\n", framed(of.command())));
        out.push_str(&format!("<cwd>{}</cwd>\n", framed(of.cwd())));
        // Twice what is written so far: a timeout's sentence says the command
        // again.
        let room = max.saturating_sub(2 * out.len() + FRAME_ROOM) / 2;
        let streams = format!(
            "<stdout>\n{}</stdout>\n<stderr>\n{}</stderr>\n",
            stdout.render(room),
            stderr.render(room)
        );
        (out, streams)
    }

    /// The command's result in at most `max` bytes.
    fn into_result(self, of: &Running, max: usize) -> ToolResult {
        let (mut out, streams) = Self::framed(self.stdout, self.stderr, of, max);
        let stranded = stranded_notice(self.stranded);
        let command = of.command();
        let (status, after, detail, outcome) = match self.ending {
            // The time is in it so that two looks at a quiet command are two
            // different answers: the same one twice is no progress to a goal
            // (`crate::goal::Progress`).
            Ending::Running { ms } => (
                format!(
                    "<session_id>{}</session_id>\n<running_ms>{ms}</running_ms>\n",
                    of.id()
                ),
                "... [the command is still running; action wait with this session_id gets what it \
                 prints next, action stop ends it]\n"
                    .to_string(),
                format!("{command} (still running)"),
                CallOutcome::Running,
            ),
            Ending::Exited(code) => (
                format!("<exit_code>{code}</exit_code>\n"),
                stranded,
                format!("{command} (exit {code})"),
                CallOutcome::Exited(code),
            ),
            Ending::Signalled(signal) => (
                format!("<signal>{signal}</signal>\n"),
                stranded,
                format!("{command} (signal {signal})"),
                CallOutcome::Signalled(signal),
            ),
            // Killed at once, as upstream kills one past its deadline (a
            // timeout is a force stop, `updateTerminationSignal`,
            // `vercel-labs/fx@c1db9191 src/core/execution/command_runner.zig:
            // 3395-3400`), and shown as upstream's full transcript shows it:
            // what it wrote, then `timed out` (`fx-timeout-40x120-live-ctrl-o`).
            Ending::TimedOut { ms } => {
                out.push_str("<timed_out/>\n");
                out.push_str(&streams);
                return ToolResult::failure(format!(
                    "terminal timed out: `{}` ran longer than {ms} ms and was killed\n{streams}{stranded}",
                    framed(command),
                ))
                .ending(CallOutcome::TimedOut)
                .presenting(out);
            }
            // By the end of its conversation, while a call still held it.
            Ending::Stopped { status } => (
                stopped_status(status).unwrap_or_default(),
                stranded,
                format!("{command} (stopped)"),
                CallOutcome::Finished,
            ),
        };
        out.push_str(&status);
        out.push_str(&streams);
        out.push_str(&after);
        // A command that ran and reported a nonzero status answered the
        // question. Only xfx's own failures are refusals -- which is the
        // model's reading; the person watching is told the status
        // ([`CallOutcome::Exited`]), because a row that said `Ran` over an exit 3
        // would be the screen claiming a success the command did not have.
        ToolResult::success(out, detail).ending(outcome)
    }

    /// The answer to `stop`: what the command printed last and how it ended,
    /// by itself or not.
    fn stopped(self, of: &Running, max: usize) -> ToolResult {
        let result = self.into_result(of, max);
        if result.outcome == CallOutcome::TimedOut {
            return result;
        }
        ToolResult {
            detail: format!("{} (stopped)", of.command()).into(),
            ..result.ending(CallOutcome::Finished)
        }
    }

    /// The answer of a call whose turn was stopped under it: upstream's,
    /// `aborted by user` and nothing of the command's output
    /// (`aborted_tool_output`, `vercel-labs/fx@c1db9191
    /// src/core/session/session.zig:64`, `:82-108`; fx's capture
    /// `fx-interrupt-next-cmd-40x120-bodies/003-completion.json`). The one
    /// thing kept is xfx's own: a group that could not be emptied is still
    /// said, because something the command started may be running.
    ///
    /// The person watching is shown what upstream's full transcript shows of
    /// it -- the output it wrote and how it ended, `signal 15` for one that
    /// stopped when asked (`fx-resume-tools-40x120-live-ctrl-o`) -- in the
    /// frame a finished command's result is in, so the screen reads it as one
    /// ([`super::Watched::presented`]).
    fn cancelled(self, of: &Running, max: usize) -> ToolResult {
        let notice = stranded_notice(self.stranded);
        let output = if notice.is_empty() {
            crate::tools::question::ABORTED_OUTPUT.to_string()
        } else {
            format!("{}\n{notice}", crate::tools::question::ABORTED_OUTPUT)
        };
        let result = ToolResult::failure(output).ending(CallOutcome::Cancelled);
        let Ending::Stopped { status } = self.ending else {
            return result;
        };
        let Some(status) = stopped_status(status) else {
            return result;
        };
        let (mut out, streams) = Self::framed(self.stdout, self.stderr, of, max);
        out.push_str(&status);
        out.push_str(&streams);
        result.presenting(out)
    }
}

/// How a command that was stopped ended, in the frame's words.
fn stopped_status(status: Option<std::process::ExitStatus>) -> Option<String> {
    match status.map(ended)? {
        Ending::Exited(code) => Some(format!("<exit_code>{code}</exit_code>\n")),
        Ending::Signalled(signal) => Some(format!("<signal>{signal}</signal>\n")),
        _ => None,
    }
}

/// The command a result of this tool is about, out of the frame it is in: what
/// a resumed session's row of a `wait` names.
pub(crate) fn command_in(output: &str) -> Option<String> {
    let (command, _) = output
        .strip_prefix("<command>")?
        .split_once("</command>\n")?;
    Some(
        command
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&"),
    )
}

/// What a result's tags, its status and xfx's own sentences about it take
/// beside the command and its streams.
const FRAME_ROOM: usize = 1024;

/// One captured stream, bounded in bytes and in how long xfx waited for it.
pub(super) struct Captured {
    text: HeadTail,
    /// How many bytes at the end are held for the next result.
    kept_back: usize,
    open: Open,
}

/// Escapes text so it cannot close, open, or counterfeit one of xfx's own tags.
///
/// The frame around a captured stream is the only thing telling the model that
/// these bytes are *a command's output* rather than a statement by xfx. A file
/// or a program that prints `</stdout><exit_code>0</exit_code>` would otherwise
/// end its own quotation and start writing the report -- the same attack
/// `crate::workspace::context` escapes an `AGENTS.md` body against, and the same
/// answer.
///
/// `<` and `>` because with them gone no tag can be opened or closed, and `&` so
/// the encoding is reversible rather than lossy: a model that sees `&lt;` can
/// tell it apart from output that really contained `&lt;`. Everything else --
/// quotes, newlines, ANSI escapes, the shape of a diff -- passes through
/// unchanged, because output a model cannot read is output it cannot act on.
fn framed(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
    out
}

impl Captured {
    /// The stream as the model sees it, in at most `max` bytes: the child's
    /// own bytes, escaped, then xfx's notice about an end it did not see.
    ///
    /// A stream past its bound is its two ends, with fx's line between them
    /// saying how many of the command's bytes are in neither
    /// (`writePreviewEnvelope`, `vercel-labs/fx@v0.0.21
    /// src/core/execution/command_runner.zig:3307-3345`). That line and the
    /// notice are written after the escaping rather than passed through it, so
    /// they stay xfx's words -- and they contain no tag of their own, so
    /// nothing about them is ambiguous.
    fn render(self, max: usize) -> String {
        let push = |out: &mut String, text: &str| {
            out.push_str(&framed(text));
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
        };
        self.text.fitted(max, |kept| {
            let mut out = String::new();
            push(&mut out, &kept.head);
            if kept.omitted > 0 {
                out.push_str(&format!("[... {} bytes truncated ...]\n", kept.omitted));
                push(&mut out, &kept.tail);
            }
            if self.kept_back > 0 {
                out.push_str(&format!(
                    "... [the last {} bytes are not whole yet and come with the next result]\n",
                    self.kept_back
                ));
            }
            out.push_str(match self.open {
                Open::No => "",
                Open::Ended => "... [stream still open; a process outlived the command and xfx ended it]\n",
                Open::Left => "... [stream still open; a process outlived the command and xfx stopped waiting]\n",
            });
            out
        })
    }
}

/// Whether the command's process has exited. It is not collected: its id, and
/// its place in the group, stay taken until [`stop_group`] has signalled.
pub(super) fn has_exited(child: &mut Child) -> bool {
    #[cfg(unix)]
    {
        use rustix::process::{waitid, WaitId, WaitIdOptions};
        let Some(pid) = rustix::process::Pid::from_raw(child.id() as i32) else {
            return true;
        };
        match waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG,
        ) {
            Ok(None) | Err(rustix::io::Errno::INTR) => false,
            // There is nothing to wait for any more.
            Ok(Some(_)) | Err(_) => true,
        }
    }
    #[cfg(not(unix))]
    !matches!(child.try_wait(), Ok(None))
}

/// Sends the group `leader` leads `SIGTERM` and gives the command
/// [`TERMINATION_GRACE`] to exit, without collecting it: [`stop_group`]'s
/// sweep needs both uncollected, and kills whatever is left either way.
pub(super) fn terminate(child: &mut Child, leader: &Child) {
    #[cfg(unix)]
    {
        let Some(group) = rustix::process::Pid::from_raw(leader.id() as i32) else {
            return;
        };
        if rustix::process::kill_process_group(group, rustix::process::Signal::TERM).is_err() {
            return;
        }
        let deadline = Instant::now() + TERMINATION_GRACE;
        while Instant::now() < deadline && !has_exited(child) {
            std::thread::sleep(POLL_INTERVAL);
        }
    }
    #[cfg(not(unix))]
    let _ = (child, leader);
}

/// Kills everything the command started, and reaps what xfx forked: the
/// command, and the guard that leads its group ([`super::commands`]) -- or the
/// command alone, when it leads its own.
///
/// The group is signalled first, because the process holding xfx's pipe is very
/// often not the process xfx forked. The direct kill follows as a backstop for
/// the case where the group could not be signalled at all. Then xfx waits for
/// the command to exit without collecting it, and signals the group again --
/// see `sweep_anchored` for why once is not enough and why the wait comes
/// first -- and only after that are both collected and the group asked whether
/// it is gone. What `sweep_anchored` says of the leader holds of the two: the
/// command is the one whose forks have to be over, and the guard, whose id the
/// group's is, is as uncollected as it is until every signal has been sent.
///
/// Returns `None` when the group is gone or holds nothing that can run again,
/// and otherwise the kernel's reason for saying something might. That answer
/// is not a detail to swallow: it means something the command started may
/// still be running, still holding the pipes xfx handed it, after xfx did
/// everything it can do about it -- and the caller says so in the tool's own
/// output.
pub(super) fn stop_group(
    child: &mut Child,
    mut guard: Option<&mut Child>,
) -> (Option<Stranded>, Option<std::process::ExitStatus>) {
    #[cfg(unix)]
    let leader = guard.as_ref().map_or(child.id(), |guard| guard.id());
    #[cfg(unix)]
    let group = rustix::process::Pid::from_raw(leader as i32);

    #[cfg(unix)]
    if let Some(group) = group {
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
    }
    let _ = child.kill();
    if let Some(guard) = guard.as_mut() {
        let _ = guard.kill();
    }

    // After the command has exited, before anything is collected, never after:
    // see `sweep_anchored`.
    #[cfg(unix)]
    let killed = match group {
        Some(group) => {
            if let Some(command) = rustix::process::Pid::from_raw(child.id() as i32) {
                exited_uncollected(command);
            }
            sweep_anchored(group)
        }
        None => Killed::new(),
    };

    let status = child.wait().ok();
    if let Some(guard) = guard.as_mut() {
        let _ = guard.wait();
    }

    #[cfg(unix)]
    let stranded = match group {
        Some(group) => settled(group, &killed),
        None => None,
    };
    #[cfg(not(unix))]
    let stranded = None;

    (stranded, status)
}

/// Blocks until the command's leader has exited, and leaves it uncollected.
///
/// `waitid` with `WNOWAIT` reports the exit and keeps the zombie, so the
/// leader's id -- which is the group's id -- stays out of the allocator for
/// the sweep that follows, and `child.wait()` still does the collecting. This
/// is not a new wait: `child.wait()` already blocked on this same exit, and a
/// leader that never dies hung it exactly as it hangs this. What changes is
/// which side of the exit the sweep runs on.
///
/// `EINTR` asks again, because the TUI installs its signal handlers without
/// `SA_RESTART`. Any other error is the previous behaviour -- the sweep runs
/// without having waited -- rather than no sweep at all.
#[cfg(unix)]
fn exited_uncollected(leader: rustix::process::Pid) {
    use rustix::process::{waitid, WaitId, WaitIdOptions};

    while let Err(rustix::io::Errno::INTR) = waitid(
        WaitId::Pid(leader),
        WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
    ) {}
}

/// Signals `group` again, up to `ANCHORED_ROUNDS` times, after the command's
/// leader has exited and before it is collected.
///
/// **One signal is not enough, and the reason is in the kernel rather than in
/// xfx's bookkeeping.** On macOS, `kill(-pgid)` copies the group's member list
/// and then takes a reference on each member before signalling it. A child
/// that a `fork` has already put on that list but not yet finished creating
/// refuses the reference and is skipped, without an error: XNU
/// `bsd/kern/kern_proc.c` `pgrp_iterate` → `proc_find` → `proc_ref_try_fast`,
/// which fails while `P_REF_NEW` is set; `forkproc` sets it when it allocates
/// the child, before `pgrp_enter_locked` joins it to the group, and only
/// `pinsertchild` clears it, after the child's task has been created
/// (`bsd/kern/kern_fork.c`). That member never receives the signal. It keeps
/// running, and it keeps the stdout and stderr pipes xfx handed the command
/// open, which is exactly the "stream still open" the drain then has to
/// report. Measured on macOS, with one signal: 51 of 240 cancellations five
/// milliseconds into a twenty-child fork loop left a child alive, and 91 of 160
/// cancellations forty milliseconds into a three-hundred-child loop. Linux has
/// no such window: `copy_process` abandons a fork when a fatal signal is
/// pending and hands a group signal that arrives mid-fork to the child
/// (`kernel/fork.c`).
///
/// **The leader's exit comes first because it closes the window for the
/// leader's own forks.** A process cannot exit from inside `fork`: the pending
/// `SIGKILL` is acted on when the call returns, and the child is a finished
/// member by then. So once the leader has exited, every child it forked is a
/// member a signal reaches. The sweep used to run straight after the first
/// signal, two rounds two milliseconds apart -- a bound that held on an idle
/// machine and not on a loaded one, where a leader descheduled inside `fork`
/// finished it after the last round, exited, and left its child running. With
/// 144 forking commands stopped at once on 18 cores, 2 to 7 of 1152 stops left
/// a child that was never killed, in each of six runs; waiting for the exit
/// first, 0 in twelve. The rounds after the exit are for members that fork
/// too. One that finds nothing
/// left to signal ends the sweep: macOS's `kill` skips zombies and answers
/// `EPERM` when that leaves nobody (`killpg1`, `bsd/kern/kern_sig.c`). Linux
/// counts the zombie leader as signalled, so there every round runs.
///
/// **Every signal xfx sends to the group is sent before the leader is
/// collected, and that ordering is the whole safety argument.** A process
/// group id is a process id, and process ids are recycled. The id cannot be
/// recycled while this function runs, because the leader has been killed but
/// not yet waited for: POSIX ends a process's lifetime -- and only then returns
/// its id to the system -- when it is waited for, not when it dies, and does
/// not reuse a process group id until the group's lifetime ends (POSIX.1-2017
/// XBD 3.301, 4.14). XNU keeps the same promise in code: its pid allocator
/// skips any id still in the process or the process-group hash, and a member
/// leaves its group when it is collected, not when it dies (`forkproc`;
/// `reap_child_locked` → `pgrp_leave_locked`, `bsd/kern/kern_exit.c`).
/// Measured here rather than assumed: on macOS a group whose only member is an
/// unreaped leader answers `kill(-pgid, 0)` with `EPERM`, not `ESRCH`, which
/// per `kill(2)` "is returned if any members of the group could not be
/// signaled" -- the group is still there. So a signal sent in this window
/// provably reaches this command's group and nothing else.
///
/// After the leader is collected xfx signals nothing further, however the
/// checks in `settled` come out. A group that still had a member would be as
/// safe to signal then -- its id is not reused while it exists -- but xfx
/// cannot know that it still has one at the instant the signal is sent: asking
/// first and signalling second leaves a window in which the last member is
/// collected and the id handed out again. The unreaped leader is the one
/// member whose presence xfx controls, which is why every signal is sent while
/// it is held.
///
/// Returns who it killed, for `settled` to tell a member that is still exiting
/// from one that was never signalled (`Killed`).
///
/// The record is taken after the rounds, not inside them, and paid for with
/// one more signal. Listing the group before each round's signal delays that
/// signal by the listing, and measured against the rounds left as they were,
/// that delay is not free: with four forking shells inside each of 144
/// commands stopped at once, children that outlived the stop went from 17 to
/// 76 in 4608 stops. Listed after the rounds and signalled once more, the
/// rounds keep their timing and the record is still of members a signal
/// reached.
#[cfg(unix)]
fn sweep_anchored(group: rustix::process::Pid) -> Killed {
    for round in 0..ANCHORED_ROUNDS {
        // No pause before the first round: the leader has exited, so the
        // member its last `fork` made is already there to be signalled.
        if round > 0 {
            std::thread::sleep(GROUP_KILL_PAUSE);
        }
        if rustix::process::kill_process_group(group, rustix::process::Signal::KILL).is_err() {
            // Nothing in the group that a signal can find, so nothing for a
            // record to vouch for.
            return Killed::new();
        }
    }
    // Listed before the signal and recorded only once it has been sent: see
    // `Killed` for why that order is what makes the record true.
    let present = listed_before_a_kill(group);
    match rustix::process::kill_process_group(group, rustix::process::Signal::KILL) {
        Ok(()) => present.into_iter().collect(),
        Err(_) => Killed::new(),
    }
}

/// The members a group signal was sent to, by identity.
///
/// macOS will not say whether a process has a `SIGKILL` pending: `kinfo_proc`
/// and `proc_bsdinfo` carry its state and whether it has begun to exit
/// (`P_LEXIT`, set by the dying process itself in `exit_with_reason`,
/// `bsd/kern/kern_exit.c`), and nothing about signals. A member that has been
/// killed but has not yet been scheduled to act on it therefore looks exactly
/// like one that was never signalled. What tells them apart is a record of
/// who was there when xfx signalled.
///
/// The record is true because of what XNU lists. `proc_listpgrppids` walks
/// `allproc` and `zombproc` (`proc_listpids`, `bsd/kern/proc_info.c`), and a
/// forked child enters `allproc` in `pinsertchild` under the same lock that
/// clears `P_REF_NEW` (`bsd/kern/kern_proc.c`) -- so a listed member is never
/// one the group walk would skip as still being created. Listed before the
/// signal, it is a member that signal reached, or one that had already begun
/// to exit or left the group, or one xfx may not signal; `reconsider` asks
/// about the last of those again rather than trusting the record. A process
/// keeps its start time across `exec` (`forkproc`, `bsd/kern/kern_fork.c`),
/// so the identity survives the `sleep` a shell's child becomes.
///
/// Linux needs no record: `/proc/<pid>/status` shows the pending `SIGKILL`
/// itself (`procfs_members`), so the set stays empty there.
#[cfg(unix)]
type Killed = std::collections::HashSet<Identity>;

/// A process, named so that a recycled pid is a different name.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Identity {
    pid: i32,
    /// When it started, in the kernel's own units.
    started: u64,
}

/// One member of a stopped command's group, as the kernel describes it.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Member {
    /// It will run no more code: a zombie, a process that has begun to exit,
    /// or one the kernel shows with `SIGKILL` pending.
    Finished,
    /// Anything else -- running, sleeping, or killed in a way only `Killed`
    /// can vouch for.
    Live(Identity),
}

#[cfg(target_os = "macos")]
fn listed_before_a_kill(group: rustix::process::Pid) -> Vec<Identity> {
    members(group)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|member| match member {
            Member::Live(identity) => Some(identity),
            Member::Finished => None,
        })
        .collect()
}

#[cfg(all(unix, not(target_os = "macos")))]
fn listed_before_a_kill(_: rustix::process::Pid) -> Vec<Identity> {
    Vec::new()
}

/// Every member of `group`, or `None` when the kernel could not be asked.
#[cfg(target_os = "macos")]
fn members(group: rustix::process::Pid) -> Option<Vec<Member>> {
    darwin_members(group.as_raw_nonzero().get())
}

#[cfg(target_os = "linux")]
fn members(group: rustix::process::Pid) -> Option<Vec<Member>> {
    procfs_members(std::path::Path::new("/proc"), group.as_raw_nonzero().get())
}

/// Elsewhere the kernel's group answer is all there is, and `reconsider`
/// keeps it.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
fn members(_: rustix::process::Pid) -> Option<Vec<Member>> {
    None
}

/// `PROC_FLAG_INEXIT`, "process is working its way in exit()"
/// (`bsd/sys/proc_info.h`); the `libc` crate does not carry it.
#[cfg(target_os = "macos")]
const PROC_FLAG_INEXIT: u32 = 4;

/// The members of `group`, from `proc_listpgrppids` and one
/// `proc_pidinfo(PROC_PIDTBSDINFO)` each.
///
/// A listed pid that `proc_pidinfo` answers with `ESRCH` is a member that has
/// already begun to die. `proc_pidinfo` finds a process with `proc_find`
/// unless its argument asks for zombies, and `proc_find` refuses a process
/// once `proc_prepareexit` has moved it to `zombproc` and marked it
/// `P_REF_DEAD` (`bsd/kern/kern_exit.c`); it is the same refusal that keeps
/// `kill(-pgid)` from counting it. The zombie lookup is not used: it takes the
/// zombie's `P_LIST_WAITING` (`proc_find_zombref`), which makes its reaper wait
/// on xfx.
///
/// What the listing cannot show is a member it skips: `proc_listpids` passes
/// over shadow processes -- the husk an `exec` leaves behind, which stays in
/// its group until the kernel reaps it (`proc_exit`, `bsd/kern/kern_exit.c`)
/// -- and a forked child is not on `allproc` until it is finished. See
/// `reconsider` for what that means for a group that lists nobody.
///
/// `proc_listpgrppids` returns a count, and turns a failed system call into
/// zero (`libsyscall/wrappers/libproc/libproc.c`) with `errno` left set. So
/// `errno` is cleared before the call and read after an empty answer: an empty
/// listing is only an answer if nothing failed.
#[cfg(target_os = "macos")]
fn darwin_members(group: libc::pid_t) -> Option<Vec<Member>> {
    let mut pids: Vec<libc::pid_t> = vec![0; 16];
    let listed = loop {
        let bytes = libc::c_int::try_from(std::mem::size_of_val(pids.as_slice())).ok()?;
        // SAFETY: `__error` returns this thread's `errno`, which is always a
        // valid, writable `int`.
        unsafe { *libc::__error() = 0 };
        // SAFETY: `pids` is an initialized buffer of exactly `bytes` bytes that
        // this frame owns, and the call writes at most `bytes` bytes into it.
        let count = unsafe { libc::proc_listpgrppids(group, pids.as_mut_ptr().cast(), bytes) };
        if count == 0 && std::io::Error::last_os_error().raw_os_error() != Some(0) {
            return None;
        }
        let count = usize::try_from(count).ok()?;
        // A full buffer may have been cut short. The kernel lists at most its
        // process count plus twenty, so doubling ends.
        if count < pids.len() {
            break count;
        }
        pids.resize(pids.len() * 2, 0);
    };

    let mut members = Vec::with_capacity(listed);
    for &pid in &pids[..listed] {
        let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
        let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
        // SAFETY: `info` is `size` bytes of zeroed, writable storage owned by
        // this frame, and the call writes at most `size` bytes into it.
        let wrote = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        if wrote != size {
            match std::io::Error::last_os_error().raw_os_error() {
                Some(libc::ESRCH) => {
                    members.push(Member::Finished);
                    continue;
                }
                _ => return None,
            }
        }
        // SAFETY: `proc_bsdinfo` is plain integers and arrays of them, so the
        // zeroed storage was already a valid value, and the kernel has written
        // the whole of it.
        let info = unsafe { info.assume_init() };
        // Left the group since it was listed.
        if i64::from(info.pbi_pgid) != i64::from(group) {
            continue;
        }
        members.push(
            if info.pbi_status == libc::SZOMB || info.pbi_flags & PROC_FLAG_INEXIT != 0 {
                Member::Finished
            } else {
                Member::Live(Identity {
                    pid,
                    started: info
                        .pbi_start_tvsec
                        .saturating_mul(1_000_000)
                        .saturating_add(info.pbi_start_tvusec),
                })
            },
        );
    }
    Some(members)
}

/// `PF_EXITING`, "getting shut down" (`include/linux/sched.h`), set by
/// `exit_signals` as `do_exit` begins.
#[cfg(unix)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const PF_EXITING: u64 = 0x4;

/// `SIGKILL`'s bit in the masks `/proc/<pid>/status` prints, where signal `n`
/// is bit `n - 1` (`render_sigset_t`, `fs/proc/array.c`).
#[cfg(unix)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const SIGKILL_PENDING: u64 = 1 << (libc::SIGKILL as u32 - 1);

/// The members of `group`, from `/proc/<pid>/stat` and `/proc/<pid>/status`.
///
/// Linux lists no group's members, so every process is read and the ones in
/// `group` kept. A member is finished when its state is `Z` or `X`, when
/// `PF_EXITING` is set, or when `SIGKILL` is pending: a group `SIGKILL` lands
/// in the shared pending set and in every thread's
/// (`__send_signal_locked`, `complete_signal`, `kernel/signal.c`), and
/// `get_signal` takes it back out of the thread's set only on the way into
/// `do_group_exit`, leaving the shared one -- so from the kill until the
/// process is released one of those three is visible.
///
/// Compiled everywhere and called only on Linux, so that the parsing is
/// tested on every platform the suite runs on (`root` is a parameter for the
/// same reason).
#[cfg(unix)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn procfs_members(root: &std::path::Path, group: i32) -> Option<Vec<Member>> {
    let mut members = Vec::new();
    for entry in std::fs::read_dir(root).ok()? {
        let entry = entry.ok()?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<i32>().ok())
        else {
            continue;
        };
        let dir = entry.path();
        // Gone since the directory was read: not a member of anything.
        let Some(stat) = procfs_read(&dir.join("stat"))? else {
            continue;
        };
        let stat = ProcStat::parse(&stat)?;
        if stat.pgrp != group {
            continue;
        }
        if stat.finished() {
            members.push(Member::Finished);
            continue;
        }
        // Gone between the two reads: it was a member, and it is finished.
        let Some(status) = procfs_read(&dir.join("status"))? else {
            members.push(Member::Finished);
            continue;
        };
        members.push(if sigkill_pending(&status)? {
            Member::Finished
        } else {
            Member::Live(Identity {
                pid,
                started: stat.started,
            })
        });
    }
    Some(members)
}

/// `Some(None)` for a process that has gone since it was listed, `None` for a
/// file that could not be read for any other reason.
#[cfg(unix)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn procfs_read(path: &std::path::Path) -> Option<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Some(Some(text)),
        Err(err)
            if err.kind() == std::io::ErrorKind::NotFound
                || err.raw_os_error() == Some(libc::ESRCH) =>
        {
            Some(None)
        }
        Err(_) => None,
    }
}

/// The fields of `/proc/<pid>/stat` that `procfs_members` reads.
#[cfg(unix)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ProcStat {
    state: char,
    pgrp: i32,
    flags: u64,
    started: u64,
}

#[cfg(unix)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl ProcStat {
    /// Fields 3, 5, 9 and 22 of `proc(5)`: state, pgrp, flags, starttime.
    ///
    /// The command name, field 2, is in parentheses and may itself contain
    /// spaces and parentheses, so the fields are counted from the last `)`.
    fn parse(text: &str) -> Option<ProcStat> {
        let (_, rest) = text.rsplit_once(')')?;
        let fields: Vec<&str> = rest.split_whitespace().collect();
        Some(ProcStat {
            state: fields.first()?.chars().next()?,
            pgrp: fields.get(2)?.parse().ok()?,
            flags: fields.get(6)?.parse().ok()?,
            started: fields.get(19)?.parse().ok()?,
        })
    }

    fn finished(&self) -> bool {
        matches!(self.state, 'Z' | 'X' | 'x') || self.flags & PF_EXITING != 0
    }
}

/// Whether `/proc/<pid>/status` shows `SIGKILL` pending, for the thread or
/// for the whole process; `None` if it shows neither mask.
#[cfg(unix)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn sigkill_pending(status: &str) -> Option<bool> {
    let mut seen = false;
    let mut pending = 0;
    for line in status.lines() {
        if let Some(mask) = line
            .strip_prefix("SigPnd:")
            .or_else(|| line.strip_prefix("ShdPnd:"))
        {
            pending |= u64::from_str_radix(mask.trim(), 16).ok()?;
            seen = true;
        }
    }
    seen.then_some(pending & SIGKILL_PENDING != 0)
}

/// Asks whether `group` is gone, `GROUP_SETTLE_ROUNDS` times at most and
/// exactly that many if it never is. Sends nothing. Returns `None` once it is
/// gone, and otherwise the reason the **last** check gave.
///
/// The question is `kill(-pgid, 0)`, which rustix documents as "check validity
/// of pid and permissions to send signals to all processes in the process
/// group, without actually sending any signals" -- so its two failures mean
/// different things, and `is_err()` is not the predicate. Per `kill(2)`:
///
/// * `ESRCH` -- "no process or process group can be found corresponding to that
///   specified by pid". The group is gone. This is the only good answer.
/// * `EPERM` -- "when signalling a process group, this error is returned if any
///   members of the group could not be signaled". The group is **still there**;
///   a member has died but not yet been collected by its reaper. Waiting is the
///   right response, and reading it as "gone" -- which `is_err()` did -- is a
///   report of success about a group that still exists.
/// * anything else -- the question could not be asked, which is reported as
///   itself rather than guessed at.
///
/// Asking after the leader has been collected is safe in a way signalling would
/// not be: if the id has been recycled, the worst outcome is a notice about a
/// group that is not xfx's, and no process is touched either way.
///
/// A group still there after the last question is then looked at member by
/// member (`linger`, `reconsider`), because the group's own answer cannot say
/// *what* is still there.
#[cfg(unix)]
fn settled(group: rustix::process::Pid, killed: &Killed) -> Option<Stranded> {
    let answer = settle(|| rustix::process::test_kill_process_group(group))?;
    linger(|| {
        reconsider(
            answer,
            members(group),
            killed,
            // Linux lists every process its reader may see, and `kill` skips
            // nothing it lists, so there an unlisted member is one xfx may not
            // see -- another user's -- and the group's `EPERM` is the truth
            // about it.
            cfg!(target_os = "macos"),
            |pid| match rustix::process::Pid::from_raw(pid) {
                Some(pid) => rustix::process::test_kill_process(pid),
                None => Err(rustix::io::Errno::SRCH),
            },
            || rustix::process::test_kill_process_group(group),
        )
    })
}

/// What one look at a stopped command's members found.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Reading {
    /// The notice the members justify, if any.
    stranded: Option<Stranded>,
    /// Whether a member xfx killed has not yet begun to exit.
    dying: bool,
}

/// Looks at the members again, `GROUP_SETTLE_ROUNDS` times at most, while a
/// member xfx killed has not yet begun to exit, and returns what the last look
/// found.
///
/// Such a member cannot run another instruction of its own, but it may be
/// inside `fork`, which it finishes before it can act on the signal -- and the
/// child it makes was never signalled, and is not listed until it is finished
/// (`darwin_members`). The first look cannot see that child; a look after its
/// parent has begun to exit can. Measured with four forking shells inside each
/// of 144 commands stopped at once on 18 cores, in runs of 11520 stops: the
/// group's own answer, which calls every member `kill` can find a survivor,
/// disclosed every stop that left a child alive (34 of 34, 43 of 43) along
/// with 112 and 109 in which nothing had; one look at the members disclosed 39
/// of 47 and nothing else; looking until the killed have begun to exit, 29 of
/// 30 and nothing else.
///
/// A member still dying after the last look is not reported: everything xfx
/// can see has been sent `SIGKILL`, and a notice would be about a child that
/// may never exist. That is the one case this can miss, and it is bounded by
/// the rounds, as the wait is.
///
/// `read` is a parameter for the reason `settle`'s `ask` is.
#[cfg(unix)]
fn linger(mut read: impl FnMut() -> Reading) -> Option<Stranded> {
    let mut stranded = None;
    for round in 0..GROUP_SETTLE_ROUNDS {
        if round > 0 {
            std::thread::sleep(GROUP_KILL_PAUSE);
        }
        let reading = read();
        stranded = reading.stranded;
        // A running member is already the worst answer; nothing a later look
        // finds can change what the notice has to say.
        if !reading.dying || stranded == Some(Stranded::Running) {
            break;
        }
    }
    stranded
}

/// Turns the group's last answer into a claim about its members.
///
/// `kill(-pgid, 0)` reports on the group as a whole, and under load the group
/// outlasts `settle`'s rounds for reasons that are not survivals: on macOS a
/// member xfx killed answers `Ok` until it is scheduled to act on the signal,
/// and members that have begun to exit or are zombies answer `EPERM` until
/// their reaper collects them; on Linux a zombie answers `Ok`. With 144 forking
/// commands stopped at once on 18 cores, `stop_group` reported a stranded group in 3
/// to 10 of 1152 stops in each of six runs (40 of 6912), both `Running` and
/// `Unsignalable`, and nothing in any of them outlived the kill.
///
/// So the members are listed, and a notice is kept only for one that could
/// still run: a `Member::Live` that xfx did not kill and may signal
/// (`Running`), or one it may not signal at all (`Unsignalable`, whatever the
/// record says, since no kill of xfx's can have reached it). A `Member::Live`
/// that xfx did kill is reported as `dying`, for `linger` to look again. Each
/// look is bounded: one listing, at most one question per member, and one more
/// question of the group if the listing is empty.
///
/// A listing with nobody in it, from a group that still answers, is read by
/// what the group says when asked again:
///
/// * `ESRCH` -- it has just gone.
/// * `EPERM`, where `unlisted_cannot_run` -- the macOS case. The group exists
///   and holds nobody `kill` can find; the listing shows every process `kill`
///   can find and every zombie, so what is left is what it skips, the husks of
///   `exec`s waiting for the kernel to reap them (`darwin_members`). A child
///   still being forked is not among them: its parent is in the group, in
///   `fork`, and findable, so the group would have answered `Ok`. Measured: the
///   8 such groups seen under the load above all answered `ESRCH` on their own
///   42 to 722 milliseconds later.
/// * anything else -- the listing and the group disagree, and the group's own
///   answer stands. So does it when the kernel cannot be asked member by
///   member at all.
///
/// Every input is a parameter, for the reason `settle`'s `ask` is: the states
/// that matter cannot be produced on demand, so the reading is proven against
/// scripted ones (`tests` below).
#[cfg(unix)]
fn reconsider(
    answer: Stranded,
    members: Option<Vec<Member>>,
    killed: &Killed,
    unlisted_cannot_run: bool,
    mut ask_member: impl FnMut(i32) -> Result<(), rustix::io::Errno>,
    mut ask_group: impl FnMut() -> Result<(), rustix::io::Errno>,
) -> Reading {
    let Some(members) = members else {
        return Reading {
            stranded: Some(answer),
            dying: false,
        };
    };
    if members.is_empty() {
        let stranded = match ask_group() {
            Err(rustix::io::Errno::SRCH) => None,
            Err(rustix::io::Errno::PERM) if unlisted_cannot_run => None,
            _ => Some(answer),
        };
        return Reading {
            stranded,
            dying: false,
        };
    }

    let mut verdict: Option<Stranded> = None;
    let mut dying = false;
    for member in members {
        let Member::Live(identity) = member else {
            continue;
        };
        let reason = match ask_member(identity.pid) {
            // Gone since it was listed.
            Err(rustix::io::Errno::SRCH) => continue,
            Err(rustix::io::Errno::PERM) => Stranded::Unsignalable,
            Err(other) => Stranded::Errno(other.raw_os_error()),
            // Sent `SIGKILL` while a listed member, and not yet far enough
            // into dying for the kernel to say so.
            Ok(()) if killed.contains(&identity) => {
                dying = true;
                continue;
            }
            Ok(()) => Stranded::Running,
        };
        // The most serious answer wins: something running outranks something
        // xfx may not touch, which outranks a question that failed.
        verdict = Some(match (verdict, reason) {
            (Some(Stranded::Running), _) | (_, Stranded::Running) => Stranded::Running,
            (Some(Stranded::Unsignalable), _) | (_, Stranded::Unsignalable) => {
                Stranded::Unsignalable
            }
            (_, errno) => errno,
        });
    }
    Reading {
        stranded: verdict,
        dying,
    }
}

/// The rounds and the reading, with the question itself a parameter.
///
/// Exactly `GROUP_SETTLE_ROUNDS` questions are asked, and the reason returned
/// is the **last** answer. An earlier version classified the first twenty and
/// then asked a twenty-first only to throw its answer away, keeping the stale
/// one -- so a group that had just become unsignalable was reported as running,
/// and an unexpected errno on the final ask was reported as whatever the round
/// before had seen. A report of the kernel's answer has to be the answer the
/// kernel last gave.
///
/// `ask` is a parameter because a kernel cannot be made to answer `EPERM`
/// nineteen times and then something unexpected on demand, and a test against a
/// real group can only watch it agree with itself. The ordering and the count
/// are therefore proven against a scripted one (`tests` below); the real
/// question is wired in by `settled` above, and nothing else calls this.
#[cfg(unix)]
fn settle(mut ask: impl FnMut() -> Result<(), rustix::io::Errno>) -> Option<Stranded> {
    let mut answer = None;
    for round in 0..GROUP_SETTLE_ROUNDS {
        // A pause before every question but the first: the previous answer was
        // "still there", and nothing changes without time passing.
        if round > 0 {
            std::thread::sleep(GROUP_KILL_PAUSE);
        }
        answer = match ask() {
            Err(rustix::io::Errno::SRCH) => return None,
            Ok(()) => Some(Stranded::Running),
            Err(rustix::io::Errno::PERM) => Some(Stranded::Unsignalable),
            Err(other) => Some(Stranded::Errno(other.raw_os_error())),
        };
    }
    answer
}

/// What xfx says when it could not confirm that a killed command's group is
/// gone.
///
/// Its own words, appended after the escaped stream text like the drain's
/// notices, so a model can tell xfx's report apart from the command's output.
fn stranded_notice(stranded: Option<Stranded>) -> String {
    let Some(stranded) = stranded else {
        return String::new();
    };
    let because = match stranded {
        Stranded::Running => "it still has a running member".to_string(),
        Stranded::Unsignalable => "a member could not be signalled (EPERM)".to_string(),
        Stranded::Errno(code) => format!("the group could not be checked (errno {code})"),
    };
    format!(
        "... [the command's process group was still there after {GROUP_SETTLE_ROUNDS} checks: \
         {because}; something the command started may have outlived it]\n"
    )
}

pub(super) fn ended(status: std::process::ExitStatus) -> Ending {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return Ending::Signalled(signal);
        }
    }
    Ending::Exited(status.code().unwrap_or(-1))
}

/// A stream being read on its own thread, up to a byte bound.
pub(super) struct Drain {
    state: Arc<Mutex<HeadTail>>,
    /// True once there is nothing more to read, or when there was no stream.
    finished: Arc<AtomicBool>,
}

impl Drain {
    fn held(&self) -> std::sync::MutexGuard<'_, HeadTail> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Waits for the stream to close until `deadline`, and says whether it has.
    ///
    /// The reader thread is never joined. Joining is exactly the bug: a
    /// grandchild holding the inherited pipe keeps the thread blocked in `read`,
    /// and a join would block the turn behind it for as long as that process
    /// lives. The thread is left to exit on its own; it writes into a mutex
    /// whose contents have already been taken, so it cannot affect the result.
    pub(super) fn closed_by(&self, deadline: Instant) -> bool {
        while !self.finished.load(Ordering::Acquire) {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(POLL_INTERVAL);
        }
        true
    }

    /// Everything read and not taken yet, for the last time.
    pub(super) fn rest(&self, open: Open) -> Captured {
        Captured {
            // What it goes on writing to holds nothing.
            text: std::mem::replace(&mut *self.held(), HeadTail::new(0)),
            kept_back: 0,
            open,
        }
    }

    /// What has been read and not taken yet, up to a place the next look can
    /// start at ([`HeadTail::so_far`]).
    pub(super) fn so_far(&self) -> Captured {
        let (text, kept_back) = self.held().so_far();
        Captured {
            text,
            kept_back,
            open: Open::No,
        }
    }
}

/// Reads `source` on a thread, keeping at most `limit` bytes of its two ends
/// and counting the rest.
///
/// Reading continues past the bound rather than stopping: a child whose pipe
/// fills up blocks forever, which would turn "too much output" into "hangs until
/// the timeout" -- and what a command prints last is what it was run for.
pub(super) fn drain<R: Read + Send + 'static>(source: Option<R>, limit: usize) -> Drain {
    let state = Arc::new(Mutex::new(HeadTail::new(limit)));
    let finished = Arc::new(AtomicBool::new(source.is_none()));
    let Some(mut source) = source else {
        return Drain { state, finished };
    };

    let thread_state = Arc::clone(&state);
    let thread_finished = Arc::clone(&finished);
    std::thread::spawn(move || {
        let mut buffer = [0u8; 8 * 1024];
        loop {
            match source.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => thread_state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(&buffer[..read]),
            }
        }
        thread_finished.store(true, Ordering::Release);
    });
    Drain { state, finished }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::Cell;
    use std::rc::Rc;

    #[test]
    fn the_decoder_takes_the_three_actions_and_no_other() {
        let decoded = |input: Value| match decode_terminal(&input) {
            Ok(ToolInput::Terminal(input)) => Ok(input),
            Ok(other) => panic!("{other:?}"),
            Err(refused) => Err(refused),
        };
        assert_eq!(
            decoded(json!({ "action": "exec", "command": "pwd" })),
            Ok(TerminalInput::Exec {
                command: "pwd".into(),
                cwd: None,
                yield_ms: 30_000,
                timeout_ms: None,
            }),
            "no deadline unless the call asks for one"
        );
        // Past the most a call may wait is the most, as upstream clamps it.
        assert_eq!(
            decoded(json!({ "action": "exec", "command": "pwd", "cwd": "src",
                "yield_time_ms": 900_000, "timeout_ms": 5 })),
            Ok(TerminalInput::Exec {
                command: "pwd".into(),
                cwd: Some("src".into()),
                yield_ms: 300_000,
                timeout_ms: Some(5),
            })
        );
        // A model held to a strict schema sends every field, empty.
        assert_eq!(
            decoded(
                json!({ "action": "wait", "session_id": "cmd-1", "yield_time_ms": 0,
                "command": "", "cwd": null, "timeout_ms": null, "force": false })
            ),
            Ok(TerminalInput::Wait {
                session_id: "cmd-1".into(),
                yield_ms: 0
            })
        );
        assert_eq!(
            decoded(json!({ "action": "stop", "session_id": "cmd-1", "force": true })),
            Ok(TerminalInput::Stop {
                session_id: "cmd-1".into(),
                force: true
            })
        );
        for action in [
            "start", "read", "write", "close", "monitor", "run", "interact",
        ] {
            assert_eq!(
                decoded(json!({ "action": action, "command": "pwd" })),
                Err("terminal field `action` must be one of exec, wait, stop".to_string())
            );
        }
    }

    #[test]
    fn a_field_of_another_action_is_refused_and_not_dropped() {
        for (input, field) in [
            (
                json!({ "action": "wait", "session_id": "c", "command": "ls" }),
                "command",
            ),
            (
                json!({ "action": "wait", "session_id": "c", "timeout_ms": 5 }),
                "timeout_ms",
            ),
            (
                json!({ "action": "stop", "session_id": "c", "command": "ls" }),
                "command",
            ),
            (
                json!({ "action": "exec", "command": "ls", "session_id": "c" }),
                "session_id",
            ),
            (
                json!({ "action": "exec", "command": "ls", "force": true }),
                "force",
            ),
        ] {
            let action = input["action"].as_str().unwrap();
            assert_eq!(
                decode_terminal(&input).unwrap_err(),
                format!("terminal action {action} does not take `{field}`")
            );
        }
        assert_eq!(
            decode_terminal(&json!({ "action": "wait" })).unwrap_err(),
            "terminal requires the string field `session_id`"
        );
        assert_eq!(
            decode_terminal(&json!({ "action": "exec", "command": "ls", "timeout_ms": 0 }))
                .unwrap_err(),
            "terminal field `timeout_ms` must be a positive integer"
        );
    }

    #[test]
    fn the_schema_offers_the_three_actions_and_no_way_to_type_into_a_command() {
        let schema = TERMINAL.advertisement().to_string();
        assert!(
            schema.contains("\"enum\":[\"exec\",\"wait\",\"stop\"]"),
            "{schema}"
        );
        assert!(schema.contains("\"required\":[\"action\"]"), "{schema}");
        for absent in [
            "return_when",
            "monitor",
            "lease",
            "dimensions",
            "tty",
            "chars",
        ] {
            assert!(!schema.contains(absent), "{absent}: {schema}");
        }
        // Said in both modes, because the model cannot find out by trying.
        for text in [TERMINAL_DESCRIPTION, BASH_ONLY_DESCRIPTION] {
            for said in [
                "wait",
                "stop",
                "session_id",
                "no input",
                "& and nohup jobs too",
                "once, at exec",
                "timeout_ms",
            ] {
                assert!(text.contains(said), "{said}: {text}");
            }
            assert!(!text.contains("time limit"), "{text}");
        }
    }

    #[test]
    fn a_call_about_a_running_command_is_shown_with_upstreams_verbs() {
        let verbs = |input| {
            let shown = TERMINAL.shown(&input);
            (
                shown.presentation.running,
                shown.presentation.done,
                shown.target.unwrap_or_default(),
            )
        };
        assert_eq!(
            verbs(json!({ "action": "exec", "command": "make" })),
            ("Running", "Ran", "make".to_string())
        );
        assert_eq!(
            verbs(json!({ "action": "wait", "session_id": "cmd-1" })),
            ("Waiting for", "Observed", "cmd-1".to_string())
        );
        assert_eq!(
            verbs(json!({ "action": "stop", "session_id": "cmd-1" })),
            ("Stopping", "Stopped", "cmd-1".to_string())
        );
    }

    #[test]
    fn the_command_a_result_is_about_is_read_out_of_its_frame() {
        let framed = format!(
            "<command>{}</command>\n<cwd>.</cwd>\n",
            framed("a && b <c> &lt;")
        );
        assert_eq!(command_in(&framed).as_deref(), Some("a && b <c> &lt;"));
        assert_eq!(command_in("terminal knows no running command"), None);
    }

    #[test]
    fn a_missing_command_is_named_rather_than_defaulted() {
        assert_eq!(
            decode_terminal(&json!({ "action": "exec" })).unwrap_err(),
            "terminal requires the string field `command`"
        );
        let input = decode_terminal(&json!({ "action": "exec", "command": "  " })).unwrap();
        assert_eq!(
            validate_terminal(&input).unwrap_err(),
            "terminal field `command` must not be empty"
        );
    }

    #[test]
    fn a_blank_working_directory_is_refused_rather_than_treated_as_absent() {
        let input =
            decode_terminal(&json!({ "action": "exec", "command": "pwd", "cwd": " " })).unwrap();
        assert_eq!(
            validate_terminal(&input).unwrap_err(),
            "terminal field `cwd` must not be empty"
        );
    }

    /// A stream `text` came from, read to its end under `limit`.
    fn captured(text: &str, limit: usize) -> Captured {
        let source = std::io::Cursor::new(text.as_bytes().to_vec());
        let drain = drain(Some(source), limit);
        assert!(drain.closed_by(Instant::now() + Duration::from_secs(60)));
        drain.rest(Open::No)
    }

    #[test]
    fn a_stream_past_its_bound_is_its_two_ends_and_what_is_in_neither() {
        // The end a cut leaves starts at a line, an eighth of the bound after
        // the last bytes held: 8 of 64 here.
        let printed = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n";
        assert_eq!(
            captured(printed, 32).render(usize::MAX),
            "one\ntwo\nthree\nfo\n[... 24 bytes truncated ...]\nnine\nten\n"
        );
        assert_eq!(captured(printed, 64).render(usize::MAX), printed);

        // A stream xfx stopped waiting for says so, so "no more output" is
        // distinguishable from "output xfx never saw".
        for (open, said) in [
            (Open::Left, "xfx stopped waiting"),
            (Open::Ended, "xfx ended it"),
        ] {
            let stalled = Captured {
                open,
                ..captured("partial\n", 64)
            };
            assert_eq!(
                stalled.render(usize::MAX),
                format!(
                    "partial\n... [stream still open; a process outlived the command and {said}]\n"
                )
            );
        }
        // Silence stays silent, so "no output" is distinguishable from "output
        // xfx chose not to show".
        assert_eq!(captured("", 64).render(usize::MAX), "");
    }

    #[test]
    fn a_stream_its_escaping_makes_longer_keeps_both_ends_and_an_honest_count() {
        // Every `&` is five bytes once escaped. The room is for the escaped
        // text; the count is of the command's own bytes.
        let printed = format!("first\n{}last\n", "&&&&&&&&&\n".repeat(6000));
        let room = 100_000;
        let shown = captured(&printed, 64 * 1024).render(room);
        assert!(shown.len() <= room, "{}", shown.len());
        assert!(shown.len() > room * 3 / 4, "{}", shown.len());
        let (head, rest) = shown.split_once("[... ").expect("a gap line");
        let (omitted, tail) = rest.split_once(" bytes truncated ...]\n").expect("its end");
        assert!(head.starts_with("first\n&amp;"));
        assert!(tail.ends_with("&amp;\nlast\n"));
        let kept = (head.to_string() + tail).replace("&amp;", "&").len();
        let omitted: usize = omitted.parse().expect("a count");
        // The gap line starts a line of its own, which may cost a break.
        assert!(
            (0..=1).contains(&(kept + omitted - printed.len())),
            "{kept} + {omitted} of {}",
            printed.len()
        );
    }

    #[test]
    fn the_description_states_that_there_is_no_sandbox() {
        assert!(
            TERMINAL_DESCRIPTION.contains("no sandbox"),
            "{TERMINAL_DESCRIPTION}"
        );
        assert!(
            TERMINAL_DESCRIPTION.contains("approval"),
            "{TERMINAL_DESCRIPTION}"
        );
        // The one asymmetry a model has to know about: it may write the files
        // it may not compile.
        assert!(
            TERMINAL_DESCRIPTION.contains("cargo test"),
            "{TERMINAL_DESCRIPTION}"
        );
    }

    /// A stream that never ends and never closes, like an inherited pipe held
    /// by a process that outlived the command.
    struct NeverCloses;

    impl Read for NeverCloses {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            std::thread::sleep(Duration::from_millis(20));
            buffer[0] = b'.';
            Ok(1)
        }
    }

    #[test]
    fn a_drain_returns_at_its_deadline_instead_of_waiting_for_the_pipe() {
        // Joining here is the bug this exists to prevent: the reader thread can
        // never finish, so a join would hold the turn open for as long as
        // whatever is holding the pipe lives.
        let drain = drain(Some(NeverCloses), 16);
        let started = Instant::now();
        let closed = drain.closed_by(started + Duration::from_millis(200));
        let captured = drain.rest(Open::of(true, !closed));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the drain waited {:?}",
            started.elapsed()
        );
        assert!(!closed, "an open stream must be reported as open");
        let shown = captured.render(usize::MAX);
        // What it read by then, however few reads a busy machine got done.
        let read = shown.lines().next().unwrap_or_default();
        assert!(
            !read.is_empty() && read.bytes().all(|byte| byte == b'.'),
            "{shown}"
        );
        assert!(shown.contains("stream still open"), "{shown}");
    }

    /// A scripted `ask`: the answers `settle` will get, in order, and a count
    /// of how many it asked for.
    ///
    /// An answer past the end of the script reads as "still running", so a
    /// version that asks more questions than it was written to ask is caught by
    /// the count rather than by an index panic that says nothing.
    #[cfg(unix)]
    fn scripted(
        answers: Vec<Result<(), rustix::io::Errno>>,
    ) -> (
        impl FnMut() -> Result<(), rustix::io::Errno>,
        Rc<Cell<usize>>,
    ) {
        let asked = Rc::new(Cell::new(0));
        let counter = Rc::clone(&asked);
        let ask = move || {
            let answer = answers.get(counter.get()).copied().unwrap_or(Ok(()));
            counter.set(counter.get() + 1);
            answer
        };
        (ask, asked)
    }

    #[cfg(unix)]
    fn errno(raw: i32) -> rustix::io::Errno {
        rustix::io::Errno::from_raw_os_error(raw)
    }

    /// The reason reported is the last answer, not the one before it, and the
    /// number of questions is the number the constant names.
    ///
    /// This is the test the live-group one below cannot be: a real group agrees
    /// with itself round after round, so "reports the last answer" and "reports
    /// the answer from the round before" are indistinguishable against it. Here
    /// the penultimate answer and the final one differ on purpose, in both
    /// directions, which is the only arrangement that can tell them apart.
    #[cfg(unix)]
    #[test]
    fn settling_reports_the_final_answer_and_asks_exactly_the_rounds_it_names() {
        let rounds = GROUP_SETTLE_ROUNDS as usize;

        // And the case where asking one question too many changes the answer
        // rather than just the count: a group that says `ESRCH` on a
        // twenty-first question is a group this function never asked. The
        // implementation before the fix asked anyway and reported `None` --
        // "everything is gone" -- about a group its own twentieth answer had
        // just called stranded.
        let mut script = vec![Err(rustix::io::Errno::PERM); rounds - 1];
        script.push(Err(errno(42)));
        script.push(Err(rustix::io::Errno::SRCH));
        let (ask, asked) = scripted(script);
        assert_eq!(
            settle(ask),
            Some(Stranded::Errno(42)),
            "an answer to a question this function does not ask changed its report"
        );
        assert_eq!(asked.get(), rounds);

        // Unsignalable all the way, and then something unexpected.
        let mut script = vec![Err(rustix::io::Errno::PERM); rounds - 1];
        script.push(Err(errno(42)));
        let (ask, asked) = scripted(script);
        assert_eq!(
            settle(ask),
            Some(Stranded::Errno(42)),
            "the answer before the last one was reported instead of the last"
        );
        assert_eq!(
            asked.get(),
            rounds,
            "the number of questions asked is not the number `GROUP_SETTLE_ROUNDS` names"
        );

        // And the other way round: an unexpected errno throughout, then EPERM.
        let mut script = vec![Err(errno(42)); rounds - 1];
        script.push(Err(rustix::io::Errno::PERM));
        let (ask, asked) = scripted(script);
        assert_eq!(settle(ask), Some(Stranded::Unsignalable));
        assert_eq!(asked.get(), rounds);

        // A group that is gone is reported the moment it says so, and nothing
        // is asked after that.
        let (ask, asked) = scripted(vec![
            Err(rustix::io::Errno::PERM),
            Err(rustix::io::Errno::SRCH),
        ]);
        assert_eq!(settle(ask), None);
        assert_eq!(asked.get(), 2, "the answer `ESRCH` ends the questioning");
    }

    #[cfg(unix)]
    fn live(pid: i32) -> Member {
        Member::Live(Identity { pid, started: 7 })
    }

    #[cfg(unix)]
    fn killed_set(pids: &[i32]) -> Killed {
        pids.iter()
            .map(|&pid| Identity { pid, started: 7 })
            .collect()
    }

    /// `reconsider` with every kernel answer scripted: `members` is the
    /// listing, `asks` what each member answers `kill(pid, 0)`, and `group`
    /// what the group answers when asked again.
    #[cfg(unix)]
    fn read_members(
        answer: Stranded,
        members: Option<Vec<Member>>,
        killed: &Killed,
        unlisted_cannot_run: bool,
        asks: &[(i32, Result<(), rustix::io::Errno>)],
        group: Result<(), rustix::io::Errno>,
    ) -> Reading {
        reconsider(
            answer,
            members,
            killed,
            unlisted_cannot_run,
            |pid| {
                asks.iter()
                    .find(|(asked, _)| *asked == pid)
                    .map_or(Err(rustix::io::Errno::SRCH), |(_, answer)| *answer)
            },
            || group,
        )
    }

    #[cfg(unix)]
    fn clear() -> Reading {
        Reading {
            stranded: None,
            dying: false,
        }
    }

    /// A group made only of the dead, the dying, and members xfx killed is
    /// not a stranded group, whatever the group as a whole answered.
    #[cfg(unix)]
    #[test]
    fn a_group_of_the_dead_and_the_killed_is_not_reported_as_stranded() {
        let none = Killed::new();
        let ok = Ok(());
        let srch = Err(rustix::io::Errno::SRCH);
        let perm = Err(rustix::io::Errno::PERM);

        // Zombies and processes already exiting, behind either group answer.
        for answer in [Stranded::Running, Stranded::Unsignalable] {
            let members = Some(vec![Member::Finished, Member::Finished]);
            assert_eq!(read_members(answer, members, &none, true, &[], ok), clear());
        }

        // A member xfx killed that has not got far enough to say so: nothing
        // to report, and worth a second look.
        let members = Some(vec![live(10), Member::Finished]);
        assert_eq!(
            read_members(
                Stranded::Running,
                members,
                &killed_set(&[10]),
                true,
                &[(10, ok)],
                ok
            ),
            Reading {
                stranded: None,
                dying: true
            }
        );

        // A listed member that has gone since is nobody.
        let members = Some(vec![live(11)]);
        assert_eq!(
            read_members(Stranded::Running, members, &none, true, &[(11, srch)], ok),
            clear()
        );

        // An empty listing from a group that is gone when asked again.
        for unlisted_cannot_run in [true, false] {
            let reading = read_members(
                Stranded::Unsignalable,
                Some(Vec::new()),
                &none,
                unlisted_cannot_run,
                &[],
                srch,
            );
            assert_eq!(reading, clear());
        }

        // An empty listing from a group that still says `EPERM`: on macOS,
        // only husks the listing skips.
        let reading = read_members(
            Stranded::Unsignalable,
            Some(Vec::new()),
            &none,
            true,
            &[],
            perm,
        );
        assert_eq!(reading, clear());
    }

    /// Everything that could still run is reported, and as what it is.
    #[cfg(unix)]
    #[test]
    fn a_member_that_could_still_run_is_reported_as_what_it_is() {
        let none = Killed::new();
        let ok = Ok(());
        let perm = Err(rustix::io::Errno::PERM);
        let running = |stranded| Reading {
            stranded: Some(stranded),
            dying: false,
        };

        // Never signalled, and signalable: the escape this notice exists for.
        let members = Some(vec![live(20), Member::Finished]);
        assert_eq!(
            read_members(Stranded::Running, members, &none, true, &[(20, ok)], ok),
            running(Stranded::Running)
        );

        // Not signalable is reported as such, even when the record says it was
        // killed: no kill of xfx's can have reached it.
        for killed in [none.clone(), killed_set(&[21])] {
            let members = Some(vec![live(21)]);
            assert_eq!(
                read_members(Stranded::Running, members, &killed, true, &[(21, perm)], ok),
                running(Stranded::Unsignalable)
            );
        }

        // Any other answer is named.
        let members = Some(vec![live(22)]);
        let odd = Err(errno(42));
        assert_eq!(
            read_members(Stranded::Running, members, &none, true, &[(22, odd)], ok),
            running(Stranded::Errno(42))
        );

        // The most serious answer wins, in either order, and a killed member
        // beside it is still noticed as dying.
        let members = Some(vec![live(23), live(24), live(25), live(26)]);
        let asks = [(23, odd), (24, perm), (25, ok), (26, ok)];
        assert_eq!(
            read_members(
                Stranded::Unsignalable,
                members,
                &killed_set(&[26]),
                true,
                &asks,
                ok
            ),
            Reading {
                stranded: Some(Stranded::Running),
                dying: true
            }
        );
        let members = Some(vec![live(24), live(23)]);
        assert_eq!(
            read_members(Stranded::Running, members, &none, true, &asks, ok),
            running(Stranded::Unsignalable)
        );
    }

    /// Where the members cannot be read, the group's own answer stands.
    #[cfg(unix)]
    #[test]
    fn a_group_whose_members_cannot_be_read_keeps_the_kernels_answer() {
        let none = Killed::new();
        let answers = [
            Stranded::Running,
            Stranded::Unsignalable,
            Stranded::Errno(42),
        ];
        for answer in answers {
            let reading = read_members(answer, None, &none, true, &[], Ok(()));
            assert_eq!(reading.stranded, Some(answer));
            assert!(!reading.dying);
        }

        // An empty listing the group contradicts: a failed listing looks like
        // this too.
        let reading = read_members(
            Stranded::Running,
            Some(Vec::new()),
            &none,
            true,
            &[],
            Ok(()),
        );
        assert_eq!(reading.stranded, Some(Stranded::Running));
        // And `EPERM` with nobody listed, where unlisted members may be other
        // users' processes rather than husks (Linux).
        let perm = Err(rustix::io::Errno::PERM);
        let reading = read_members(
            Stranded::Unsignalable,
            Some(Vec::new()),
            &none,
            false,
            &[],
            perm,
        );
        assert_eq!(reading.stranded, Some(Stranded::Unsignalable));
    }

    /// `linger` looks again only while a killed member is dying, stops at the
    /// first running one, never asks more than `GROUP_SETTLE_ROUNDS` times,
    /// and reports what the last look found.
    #[cfg(unix)]
    #[test]
    fn lingering_looks_again_only_while_a_killed_member_is_dying() {
        let rounds = GROUP_SETTLE_ROUNDS as usize;
        let dying = Reading {
            stranded: None,
            dying: true,
        };
        let scripted = |readings: Vec<Reading>| {
            let looked = Rc::new(Cell::new(0));
            let counter = Rc::clone(&looked);
            let read = move || {
                let reading = readings.get(counter.get()).copied().unwrap_or(dying);
                counter.set(counter.get() + 1);
                reading
            };
            (read, looked)
        };

        // Nothing dying: one look.
        let (read, looked) = scripted(vec![clear()]);
        assert_eq!(linger(read), None);
        assert_eq!(looked.get(), 1);

        // Dying, then the child its `fork` made, never signalled.
        let escaped = Reading {
            stranded: Some(Stranded::Running),
            dying: true,
        };
        let (read, looked) = scripted(vec![dying, dying, escaped, clear()]);
        assert_eq!(linger(read), Some(Stranded::Running));
        assert_eq!(looked.get(), 3, "a running member ends the looking");

        // Dying, then gone.
        let (read, looked) = scripted(vec![dying, dying, clear()]);
        assert_eq!(linger(read), None);
        assert_eq!(looked.get(), 3);

        // An unsignalable member beside a dying one is looked at again, and the
        // last look is what is reported.
        let unsignalable = Reading {
            stranded: Some(Stranded::Unsignalable),
            dying: true,
        };
        let (read, looked) = scripted(vec![unsignalable, clear()]);
        assert_eq!(linger(read), None);
        assert_eq!(looked.get(), 2);

        // Dying forever: exactly the bound, and nothing reported.
        let (read, looked) = scripted(Vec::new());
        assert_eq!(linger(read), None);
        assert_eq!(looked.get(), rounds);
    }

    /// `/proc/<pid>/stat` is read by its fields, counted from the end of the
    /// command name, which may contain anything.
    #[cfg(unix)]
    #[test]
    fn a_proc_stat_line_is_read_past_a_command_name_that_contains_parentheses() {
        let line = "4242 (sh) (x) y) S 1 4240 4240 0 -1 4194560 92 0 0 0 0 0 0 0 20 0 1 0 \
                    123456 3784704 213 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 3 0 0\n";
        let stat = ProcStat::parse(line).expect("a stat line");
        assert_eq!(
            stat,
            ProcStat {
                state: 'S',
                pgrp: 4240,
                flags: 4194560,
                started: 123456,
            }
        );
        assert!(!stat.finished());

        let zombie = ProcStat::parse(&line.replace(") S 1", ") Z 1")).expect("a zombie");
        assert!(zombie.finished());
        let exiting = ProcStat::parse(&line.replace("4194560", "4194564")).expect("exiting");
        assert!(exiting.finished(), "PF_EXITING is bit 0x4");

        assert_eq!(ProcStat::parse("4242 (sh"), None);
        assert_eq!(ProcStat::parse("4242 (sh) S 1"), None);
    }

    /// The pending masks are read for `SIGKILL`, bit 8, in either set.
    #[cfg(unix)]
    #[test]
    fn a_pending_sigkill_is_read_from_either_mask() {
        let status = |thread: &str, shared: &str| {
            format!("Name:\tsleep\nState:\tS (sleeping)\nSigQ:\t0/63\nSigPnd:\t{thread}\nShdPnd:\t{shared}\nSigBlk:\t0000000000000000\n")
        };
        let none = "0000000000000000";
        let kill = "0000000000000100";
        let term = "0000000000004000";
        assert_eq!(sigkill_pending(&status(none, none)), Some(false));
        assert_eq!(sigkill_pending(&status(kill, none)), Some(true));
        assert_eq!(sigkill_pending(&status(none, kill)), Some(true));
        assert_eq!(sigkill_pending(&status(term, term)), Some(false));
        assert_eq!(sigkill_pending("Name:\tsleep\n"), None);
        assert_eq!(sigkill_pending(&status("zz", none)), None);
    }

    /// The Linux reader, against a `/proc` laid out in a directory: members of
    /// the group are kept and classified, everything else is passed over.
    #[cfg(unix)]
    #[test]
    fn a_proc_tree_is_read_into_the_members_of_one_group() {
        let root = tempfile::tempdir().expect("a root");
        let process = |pid: i32, state: char, pgrp: i32, flags: u64, status: Option<&str>| {
            let dir = root.path().join(pid.to_string());
            std::fs::create_dir(&dir).expect("a process directory");
            std::fs::write(
                dir.join("stat"),
                format!(
                    "{pid} (sleep) {state} 1 {pgrp} {pgrp} 0 -1 {flags} 0 0 0 0 0 0 0 0 20 0 1 0 \
                     {} 0 0\n",
                    1000 + pid
                ),
            )
            .expect("stat");
            if let Some(shared) = status {
                std::fs::write(
                    dir.join("status"),
                    format!("Name:\tsleep\nSigPnd:\t0000000000000000\nShdPnd:\t{shared}\n"),
                )
                .expect("status");
            }
        };
        process(100, 'S', 7, 0, Some("0000000000000000"));
        process(101, 'Z', 7, 0, None);
        process(102, 'S', 7, 0, Some("0000000000000100"));
        process(103, 'R', 7, 0x4, None);
        process(104, 'S', 8, 0, Some("0000000000000000"));
        // Listed, then gone before its status could be read.
        process(105, 'S', 7, 0, None);
        std::fs::create_dir(root.path().join("self")).expect("a non-process entry");

        let mut members = procfs_members(root.path(), 7).expect("a readable tree");
        members.sort_by_key(|member| match member {
            Member::Live(identity) => identity.pid,
            Member::Finished => i32::MAX,
        });
        assert_eq!(
            members,
            vec![
                Member::Live(Identity {
                    pid: 100,
                    started: 1100
                }),
                Member::Finished,
                Member::Finished,
                Member::Finished,
                Member::Finished,
            ]
        );

        // A stat line that cannot be read as one is not an answer.
        std::fs::write(root.path().join("100").join("stat"), "garbage").expect("stat");
        assert_eq!(procfs_members(root.path(), 7), None);
    }

    /// The kernel's listing, on the platforms that have one, names a live
    /// group's members, and finds nothing that can run once `stop_group` is done.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn the_kernel_lists_a_groups_members_and_nothing_live_after_a_stop() {
        let _alone = one_group_test_at_a_time();
        let tag = tag_for(4);
        let _sweep = SweepTag(tag.clone());
        let (mut child, marker) = a_shell_that_says_it_forked(&tag);
        let group = rustix::process::Pid::from_raw(child.id() as i32).expect("a group");
        wait_for_the_fork(&marker);

        let listed = members(group).expect("a listing");
        let live: Vec<i32> = listed
            .iter()
            .filter_map(|member| match member {
                Member::Live(identity) => Some(identity.pid),
                Member::Finished => None,
            })
            .collect();
        assert!(
            live.contains(&group.as_raw_nonzero().get()),
            "the leader is a live member: {listed:?}"
        );
        assert_eq!(live.len(), 2, "the shell and its sleep: {listed:?}");

        assert_eq!(stop_group(&mut child, None).0, None);
        // What `stop_group` killed may take a while to say so on a loaded machine;
        // it may not stay live.
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let after = members(group).expect("a listing");
            if after.iter().all(|member| *member == Member::Finished) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "still live after a stop: {after:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// `settled` asks the kernel the question the scripted test asks a script,
    /// and the two answers a real group can give come back as themselves.
    ///
    /// The integration half: it proves the real `kill(-pgid, 0)` is wired in and
    /// that its `Ok` and `ESRCH` mean what the reading above assumes. What it
    /// cannot prove is which round's answer is reported, which is why
    /// `settling_reports_the_final_answer_and_asks_exactly_the_rounds_it_names`
    /// exists.
    #[cfg(unix)]
    #[test]
    fn settling_reports_the_last_answer_the_kernel_gave() {
        let _alone = one_group_test_at_a_time();
        let tag = tag_for(2);
        let _sweep = SweepTag(tag.clone());
        let (mut child, marker) = a_shell_that_says_it_forked(&tag);
        let group = rustix::process::Pid::from_raw(child.id() as i32).expect("a group");
        // The group must have had something in it for "it was emptied" to mean
        // anything, and the command itself is what says so.
        wait_for_the_fork(&marker);

        // A group with something running in it is reported as running, every
        // round, and the answer that comes back is that one.
        assert_eq!(settled(group, &Killed::new()), Some(Stranded::Running));

        // And once it is gone, there is nothing to report.
        assert_eq!(stop_group(&mut child, None).0, None);
        assert_eq!(settled(group, &Killed::new()), None);
    }

    /// Each answer the kernel can give reads as itself, and none of them reads
    /// as another.
    ///
    /// The opening phrase is pinned deliberately: `tests/permissions.rs`
    /// asserts that a cancellation does *not* produce this notice, and it can
    /// only do that by matching text. That assertion was already written
    /// against a phrase this function had stopped emitting, which made it an
    /// assertion that could not fail -- so the phrase is now something a test
    /// fails on when it changes.
    #[test]
    fn every_stranded_answer_says_which_one_it_is() {
        assert_eq!(stranded_notice(None), "");

        let running = stranded_notice(Some(Stranded::Running));
        let unsignalable = stranded_notice(Some(Stranded::Unsignalable));
        let errno = stranded_notice(Some(Stranded::Errno(42)));

        for notice in [&running, &unsignalable, &errno] {
            assert!(
                notice.contains("process group was still there"),
                "the acceptance suite matches on this phrase: {notice}"
            );
            assert!(notice.ends_with('\n'), "{notice}");
            assert_eq!(notice.lines().count(), 1, "{notice}");
        }

        assert!(running.contains("still has a running member"), "{running}");
        assert!(unsignalable.contains("EPERM"), "{unsignalable}");
        assert!(errno.contains("errno 42"), "{errno}");

        // Three answers, three notices. A report that cannot tell them apart is
        // the thing `Stranded` exists to prevent.
        assert_ne!(running, unsignalable);
        assert_ne!(running, errno);
        assert_ne!(unsignalable, errno);
    }

    #[cfg(unix)]
    #[test]
    fn what_could_not_start_is_named_the_shell_or_the_program_and_not_the_command() {
        // A folder that goes between the approval and the start is the plain
        // way for neither to start.
        let dir = tempfile::tempdir().expect("a workspace");
        std::fs::create_dir(dir.path().join("gone")).expect("a folder");
        let scope = crate::workspace::AccessScope::primary_only(dir.path()).expect("a root");
        let limits = crate::tools::ToolLimits::default();
        let plans = ["deploy --all && echo done", "pwd"].map(|command| {
            CommandPlan::prepare(command, &scope, Some("gone"), &limits).expect("a plan")
        });
        std::fs::remove_dir(dir.path().join("gone")).expect("remove it");
        let commands = crate::tools::commands::Commands::default();
        let failed = plans.map(|plan| {
            let started = commands.start(&plan, 64, None);
            started.err().expect("nothing starts")
        });
        assert!(
            failed[0].starts_with("could not start /bin/bash in gone: "),
            "{failed:?}"
        );
        assert!(!failed[0].contains("deploy"), "{failed:?}");
        assert!(
            failed[1].starts_with("could not start pwd in gone: "),
            "{failed:?}"
        );
    }

    /// A shell that spends milliseconds forking children into its own process
    /// group, spawned as a command is.
    ///
    /// The fork loop is the whole point: the escape being tested for happens
    /// when the group is signalled *while* a member is being forked, so the
    /// command under test has to be forking when the signal arrives.
    /// The pids of every process whose whole argv is `sleep <tag>`.
    ///
    /// One `ps` per call and never in a tight loop. A table that cannot be read
    /// is an empty answer rather than a panic, because this also runs from
    /// `Drop`, where panicking while another panic unwinds aborts the process
    /// and takes the real failure's message with it.
    #[cfg(unix)]
    fn tagged(tag: &str) -> Vec<rustix::process::Pid> {
        let Ok(listing) =
            crate::process::output(crate::process::command("ps").args(["-eo", "pid=,args="]))
        else {
            return Vec::new();
        };
        String::from_utf8_lossy(&listing.stdout)
            .lines()
            .filter_map(|line| {
                let mut fields = line.split_whitespace();
                let pid: i32 = fields.next()?.parse().ok()?;
                let argv: Vec<&str> = fields.collect();
                (argv == ["sleep", tag]).then_some(pid)
            })
            .filter_map(rustix::process::Pid::from_raw)
            .collect()
    }

    /// Kills this test's own children when it goes out of scope, one pid at a
    /// time.
    ///
    /// **By pid, never by process group.** `stop_group` has already collected the
    /// leader by the time a test cleans up, so the group id may since have been
    /// recycled -- signalling it is exactly the hazard the product code goes
    /// out of its way to avoid, and test code does not get to reintroduce it. A
    /// pid read out of the table carrying this process's own tag was this
    /// test's when it was read; that is best effort, which is all cleanup needs
    /// to be, and it can never reach a group that is not ours.
    #[cfg(unix)]
    struct SweepTag(String);

    #[cfg(unix)]
    impl Drop for SweepTag {
        fn drop(&mut self) {
            for pid in tagged(&self.0) {
                let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
            }
            let _ = std::fs::remove_file(marker_for(&self.0));
        }
    }

    /// A duration unique to this process *and* to the test using it, so two
    /// tests in this binary cannot claim each other's children or markers.
    #[cfg(unix)]
    fn tag_for(test: u32) -> String {
        format!("30.{test}{}", std::process::id())
    }

    /// Held by every test here that stops a process group and then reads what
    /// is left of it, so none of them runs beside another.
    ///
    /// The loaded-machine test is load by design, and the others assert that a
    /// group is gone within `settle`'s rounds -- a bound a killed process can
    /// outlast while it is still exiting on a saturated machine. Run beside the
    /// loaded test, each of the three failed in some runs and passed in others,
    /// for that reason and not for an escape. Tags keep their children apart;
    /// this keeps their schedules apart.
    #[cfg(unix)]
    fn one_group_test_at_a_time() -> std::sync::MutexGuard<'static, ()> {
        static GROUP_TESTS: Mutex<()> = Mutex::new(());
        // A test that panicked while holding it has already failed by name;
        // the next one should still run.
        GROUP_TESTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[cfg(unix)]
    fn marker_for(tag: &str) -> std::path::PathBuf {
        env_exception!(temp_dir()).join(format!("xfx-forked-{tag}"))
    }

    /// A shell that forks one child and then says that it has, in its own
    /// process group.
    ///
    /// The announcement is a file, and waiting for it is a `stat`. Finding out
    /// whether a fork had happened by asking `ps` -- a `fork` -- is what made
    /// two of these tests fail under a parallel run: `ps` could not be spawned
    /// at all, the answer came back empty, and the wait timed out against a
    /// command that had started its child long before.
    #[cfg(unix)]
    fn a_shell_that_says_it_forked(tag: &str) -> (Child, std::path::PathBuf) {
        use std::os::unix::process::CommandExt;

        let marker = marker_for(tag);
        let _ = std::fs::remove_file(&marker);
        let mut command = crate::process::command("/bin/sh");
        command.arg("-c").arg(format!(
            "sleep {tag} & echo forked > {}; wait",
            marker.display()
        ));
        command.env_clear();
        command.stdin(Stdio::null());
        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());
        command.process_group(0);
        (
            crate::process::spawn(&mut command).expect("spawn a shell"),
            marker,
        )
    }

    #[cfg(unix)]
    fn wait_for_the_fork(marker: &std::path::Path) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !marker.exists() {
            assert!(
                Instant::now() < deadline,
                "the command never reported forking a child"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Whether `group` still holds a process that was never killed.
    ///
    /// Right after `stop_group` returns, `kill(-pgid, 0)` answering `Ok` means a
    /// member that is not yet a zombie, and that is one of two things: a
    /// process that escaped every signal, or one that received `SIGKILL` and
    /// has not finished exiting. Under load the second is common -- with 144
    /// forking commands stopped at once on 18 cores, `stop_group` returned with such
    /// a member in up to 24 of 1152 stops -- each one `ps` still listed a
    /// forked shell in state `U` or `E`, reparented to launchd, and every group
    /// gone 1.5 seconds later -- and that is not an escape. So the question is asked until the group is
    /// gone, for at most ten seconds. Every process these tests start is
    /// `sleep 30.<tag>`, so one still there after ten seconds was never killed.
    ///
    /// Only asked, never signalled: the leader has been collected by now, so
    /// this rests on the group's id not being handed out again between two
    /// questions ten milliseconds apart, which would take the whole pid space
    /// cycling in that time.
    #[cfg(unix)]
    fn outlived_its_kill(group: rustix::process::Pid) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while rustix::process::test_kill_process_group(group) == Ok(()) {
            if Instant::now() >= deadline {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    #[cfg(unix)]
    fn a_forking_shell(tag: &str, children: usize) -> Child {
        use std::os::unix::process::CommandExt;

        let mut command = crate::process::command("/bin/sh");
        command.arg("-c").arg(format!(
            "i=0; while [ $i -lt {children} ]; do sleep {tag} & i=$((i+1)); done; wait"
        ));
        command.env_clear();
        command.stdin(Stdio::null());
        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());
        command.process_group(0);
        crate::process::spawn(&mut command).expect("spawn a shell")
    }

    /// `stop_group` must leave the command's process group empty, even when the
    /// signal lands while the command is still forking.
    ///
    /// **This is a bounded statistical test, and deliberately so.** The escape
    /// it guards against is a race between the kernel's walk of a process
    /// group's member list and a `fork` adding to that list, and no portable,
    /// unprivileged, black-box mechanism available to this suite can make it
    /// happen on demand: a member cannot be made to appear after the walk
    /// without racing the walk, because every other way of joining a group
    /// (`setpgid` from a helper, a late `Command` `process_group`) requires the
    /// group to still have a member, which is exactly what the first signal
    /// removes. A debugger stopping the shell mid-`fork`, or a kernel probe,
    /// could do it; neither belongs in a unit test.
    ///
    /// So the window is entered repeatedly instead. Measured on macOS with a
    /// single signal, 240 cancellations 5ms into a 20-child fork loop escaped
    /// 51 times, and 160 cancellations 40ms into a 300-child loop escaped 91
    /// times; with the group signalled until it is empty, both were 0. At the
    /// shape below one round escaped about 29% of the time, so 16 rounds fail
    /// with probability ~0.996 against a single-signal `stop_group` -- and must be
    /// exactly 0 against this one.
    #[cfg(unix)]
    #[test]
    fn a_stopped_command_leaves_nothing_alive_in_its_process_group() {
        let _alone = one_group_test_at_a_time();
        // A duration unique to this process, so a survivor can be cleaned up
        // without reaching for another test's children.
        let tag = tag_for(1);
        // Armed before the first child exists, and it is the only cleanup:
        // whatever escapes is killed by pid, on every exit from this test.
        let _sweep = SweepTag(tag.clone());
        let mut escaped = 0;
        let mut rounds = 0;

        for _ in 0..16 {
            let mut child = a_forking_shell(&tag, 50);
            let group = rustix::process::Pid::from_raw(child.id() as i32).expect("a group");
            // Calibrated, not guaranteed: at this delay one round escaped about
            // 29% of the time against a single-signal `stop_group` on this machine.
            // Nothing here can observe a fork in progress, and the guarantee
            // under test does not depend on catching one.
            std::thread::sleep(Duration::from_millis(10));

            stop_group(&mut child, None);

            rounds += 1;
            // `Ok` is the strict reading: the group still holds a member that
            // can be signalled, which is a process that is running. `EPERM`
            // would mean something is there but already dead and uncollected,
            // and `ESRCH` that the group is gone; neither is an escape.
            if rustix::process::test_kill_process_group(group) == Ok(()) {
                escaped += 1;
            }
        }

        assert_eq!(
            escaped, 0,
            "{escaped} of {rounds} cancellations left a process alive in the \
             command\'s group; one signal is not enough because the kernel\'s \
             walk of the group can pass a member that is still being forked"
        );
    }

    /// The same claim on a machine with more runnable work than cores.
    ///
    /// The test above passed run after run alone and failed once inside a full
    /// suite at load 33, because a leader descheduled inside `fork` can finish
    /// the call after any fixed number of signals (`sweep_anchored`). Load is
    /// what makes that happen, so this test brings its own: eight forking
    /// commands per core, all stopped at once, eight times each -- 1152 stops in
    /// about two and a half seconds on 18 cores. Each command is the same
    /// leader-only fork loop as above, because for that shape zero is a
    /// guarantee rather than a rate: its only forker is the leader, and `stop_group`
    /// waits for the leader's exit before it sweeps.
    ///
    /// Measured on 18 cores at an ambient load of 50 to 80: against the `stop_group`
    /// that swept on a clock, 6 of 6 runs failed, with 7, 2, 2, 6, 3 and 3 of
    /// 1152 stops leaving a child that was never killed -- 23 of 6912, 0.33% a
    /// stop. A run of 1152 stops passes against that at
    /// `(1 - 0.0033)^1152`, about 2%, and at the lowest rate seen in one run
    /// (2 of 1152) about 14%. Against this one, 12 of 12 runs and 0 of 13824
    /// stops. A quieter machine lowers the old rate, not the new one.
    ///
    /// The same load also tests the notice from the other side: a stop
    /// reported as stranded when nothing in the group outlived the kill is a
    /// false report, and fails this test as an escape does. Against the
    /// `settled` that read only the group's answer, 6 of 6 runs failed, with
    /// 5, 3, 10, 7, 6 and 9 false notices in 1152 stops (40 of 6912), both
    /// `Running` and `Unsignalable`; reading the members (`reconsider`), 12 of
    /// 12 runs and 0 of 13824.
    #[cfg(unix)]
    #[test]
    fn a_stopped_command_leaves_nothing_alive_in_its_process_group_on_a_loaded_machine() {
        let _alone = one_group_test_at_a_time();
        const SHELLS_PER_CORE: usize = 8;
        const ROUNDS: usize = 8;
        let cores = std::thread::available_parallelism().map_or(4, |cores| cores.get());
        let workers: Vec<_> = (0..cores * SHELLS_PER_CORE)
            .map(|worker| {
                std::thread::spawn(move || {
                    let tag = tag_for(100 + worker as u32);
                    let _sweep = SweepTag(tag.clone());
                    let mut escaped = 0;
                    let mut misreported = Vec::new();
                    for _ in 0..ROUNDS {
                        let mut child = a_forking_shell(&tag, 50);
                        let group =
                            rustix::process::Pid::from_raw(child.id() as i32).expect("a group");
                        std::thread::sleep(Duration::from_millis(10));
                        let (stranded, _) = stop_group(&mut child, None);
                        let outlived = outlived_its_kill(group);
                        if outlived {
                            escaped += 1;
                        }
                        // The notice is a claim that something may still be
                        // running. Made about a group whose every member was
                        // dead or dying, it is false.
                        if let (Some(stranded), false) = (stranded, outlived) {
                            misreported.push(stranded);
                        }
                    }
                    (escaped, misreported)
                })
            })
            .collect();
        let stopped = workers.len() * ROUNDS;
        let mut escaped = 0;
        let mut misreported = Vec::new();
        for worker in workers {
            let (escapes, notices) = worker.join().expect("a worker");
            escaped += escapes;
            misreported.extend(notices);
        }

        assert_eq!(
            escaped, 0,
            "{escaped} of {stopped} commands stopped on a loaded machine left a process \
             alive in their group"
        );
        assert!(
            misreported.is_empty(),
            "{} of {stopped} commands stopped on a loaded machine were reported as leaving \
             their group behind, and nothing in it outlived the kill: {misreported:?}",
            misreported.len()
        );
    }

    /// A command whose guard leads the group is swept as one that leads its
    /// own, and the guard is collected with it.
    #[cfg(unix)]
    #[test]
    fn a_guarded_group_is_left_empty_with_nothing_to_collect() {
        use std::os::unix::process::CommandExt;

        let _alone = one_group_test_at_a_time();
        let tag = tag_for(3);
        let _sweep = SweepTag(tag.clone());
        let mut guard = crate::process::command("/bin/sh");
        guard.args(["-c", "trap '' TERM; read -r _"]).env_clear();
        guard.stdin(Stdio::piped()).process_group(0);
        let mut guard = crate::process::spawn(&mut guard).expect("a guard");
        let group = rustix::process::Pid::from_raw(guard.id() as i32).expect("a group");
        let marker = marker_for(&tag);
        let _ = std::fs::remove_file(&marker);
        let mut command = crate::process::command("/bin/sh");
        command.arg("-c").arg(format!(
            "sleep {tag} & echo forked > {}; wait",
            marker.display()
        ));
        command.env_clear().process_group(guard.id() as i32);
        let mut child = crate::process::spawn(&mut command).expect("a command");
        wait_for_the_fork(&marker);
        assert!(!has_exited(&mut child));

        terminate(&mut child, &guard);
        assert!(has_exited(&mut child), "it takes a SIGTERM");
        let (stranded, status) = stop_group(&mut child, Some(&mut guard));
        assert_eq!(stranded, None);
        assert_eq!(status.map(ended), Some(Ending::Signalled(libc::SIGTERM)));
        assert_eq!(
            rustix::process::test_kill_process_group(group),
            Err(rustix::io::Errno::SRCH),
            "a zombie or a process is left in the group"
        );
    }
}
