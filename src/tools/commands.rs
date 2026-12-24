//! The commands `terminal` started, for as long as they run.
//!
//! One belongs to the conversation that started it: [`Commands`] is part of its
//! `ToolSession`, so `/new`, a resume and a fork end what the conversation
//! before them left running, and an id from another conversation finds
//! nothing. The id is random for the same reason: a resumed history names
//! commands of a process that is gone, and a counter would give one of those
//! names to a new command.
//!
//! **An id is not a permission.** What runs was decided once, at `exec`. The
//! id reads what that command prints and ends it, and starts nothing.
//!
//! # What ends a command
//!
//! Its own end, the `timeout_ms` it was given, `stop`, Esc in a call that waits
//! for it, the end of its conversation -- and the end of xfx, however that
//! comes. For the last one there may be no code of xfx's to run: a crash,
//! `kill -9`, a signal that ends the process inside its handler. So each
//! command has a **guard** ([`guard`]), a `/bin/sh` that waits on a pipe whose
//! other end only xfx holds. The kernel closes that end when xfx is gone, for
//! any reason, and the guard then ends the command. Upstream's supervisor
//! waits on the same kind of pipe (`foregroundSessionOwnerAlive`,
//! `vercel-labs/fx@v0.0.21 src/core/execution/command_runner.zig:561-568`).
//!
//! The guard leads the command's process group, and that is what makes it safe:
//! it signals its own group and so needs no number that could by then be
//! somebody else's, and the group cannot be anybody else's while xfx has not
//! collected it (`terminal::sweep_anchored`).
//!
//! **What it cannot end** is a process that left the group -- `setsid`, a
//! daemon -- which no way of ending a command reaches, and everything, if the
//! guard itself was killed before xfx was.

use std::io;
use std::process::{Child, Stdio};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::gateway::CancelToken;
use crate::permission::{CommandPlan, CommandRoute};

use super::spec::clip;
use super::terminal::{
    self, drain, Drain, Ending, Open, Outcome, Stranded, DRAIN_GRACE, POLL_INTERVAL,
};

/// How many commands one conversation may have running at once: more than a
/// person can follow, and few enough that a model starting them in a loop is
/// told so. Upstream's is 64 (`max_live_entries`,
/// `managed_execution_contract.zig:4@v0.0.21`).
pub(crate) const MAX_RUNNING: usize = 16;

/// How many are kept in all: one that ended is kept until somebody reads how,
/// and past this the oldest of those goes.
const MAX_KEPT: usize = 2 * MAX_RUNNING;

/// The pace at which a command's end is looked for once it has run for
/// [`SETTLED_IN`]. Nobody notices fifty milliseconds after ten seconds.
const SLOW_POLL: Duration = Duration::from_millis(50);
const SETTLED_IN: Duration = Duration::from_secs(10);

/// How long a call still waits when the person has sent something: a quick
/// command answers with its result (`default_steer_yield_grace_ms`,
/// `managed_execution.zig:88-91@v0.0.21`).
const STEERED_GRACE: Duration = Duration::from_secs(1);

/// What a terminal, a `kill 0` in the command or a stop sends the group, and the
/// guard ignores: from before its `exec`, because the command starts next and a
/// `trap` is not there until the shell has read it.
#[cfg(unix)]
const GUARD_IGNORES: [libc::c_int; 11] = [
    libc::SIGHUP,
    libc::SIGINT,
    libc::SIGQUIT,
    libc::SIGTERM,
    libc::SIGTSTP,
    libc::SIGTTIN,
    libc::SIGTTOU,
    libc::SIGPIPE,
    libc::SIGALRM,
    libc::SIGUSR1,
    libc::SIGUSR2,
];

/// What the guard runs. It waits for the end of its input, which is xfx's: the
/// command is asked to stop, and killed a second later with whatever it
/// started. The guard is in the group and goes with it.
const GUARD: &str = "read -r _; kill -TERM 0; sleep 1; kill -KILL 0";

/// The commands of one conversation.
#[derive(Default)]
pub struct Commands(Mutex<Vec<Arc<Running>>>);

/// A command, from its start until its end has been read.
pub(super) struct Running {
    id: String,
    command: String,
    cwd: String,
    started: Instant,
    stdout: Drain,
    stderr: Drain,
    state: Mutex<State>,
    /// Told of every change to `state`, by whoever makes it.
    changed: Condvar,
}

#[derive(Default)]
struct State {
    /// What the command's own thread is asked to do with it.
    asked: Option<Stop>,
    /// How it ended, once nothing of it runs.
    ended: Option<Ended>,
    /// Whether a call has returned with the command still running, so that
    /// it is the conversation's now and not that call's.
    handed_over: bool,
    /// Whether the person has been told that it goes on after a turn.
    said: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Stop {
    /// `SIGTERM`, and `SIGKILL` once the grace is over.
    Ask,
    /// `SIGKILL`.
    Kill,
}

#[derive(Clone, Copy)]
struct Ended {
    ending: Ending,
    stranded: Option<Stranded>,
    stdout: Open,
    stderr: Open,
}

/// What a wait for a command came to.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Waited {
    Ended,
    StillRunning,
    /// The turn was cancelled, and the command stopped with it.
    Cancelled,
}

/// A command that goes on after the call that started it, as the person
/// watching is told of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Live {
    /// Its first line, safe to put on a screen, with no secret in it.
    pub(crate) command: String,
    pub(crate) elapsed: Duration,
}

impl Commands {
    fn entries(&self) -> MutexGuard<'_, Vec<Arc<Running>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Why another command may not start now, or `None`. Asked before the
    /// person is, so nobody approves what cannot run.
    pub(super) fn full(&self) -> Option<String> {
        let running = self.entries().iter().filter(|entry| entry.runs()).count();
        (running >= MAX_RUNNING).then(|| {
            format!(
                "terminal did not start the command: {MAX_RUNNING} commands are already running, \
                 which is the most at once. Wait for one or stop one. {}",
                self.listed()
            )
        })
    }

    /// Starts `plan` under a guard, on a thread of its own that ends it at
    /// `timeout`, and keeps it.
    pub(super) fn start(
        &self,
        plan: &CommandPlan,
        limit: usize,
        timeout: Option<Duration>,
    ) -> Result<Arc<Running>, String> {
        let mut command = match plan.route() {
            CommandRoute::Direct { argv } => {
                let mut command = crate::process::command(&argv[0]);
                command.args(&argv[1..]);
                command
            }
            CommandRoute::Shell { program, options } => {
                let mut command = crate::process::command(program);
                command.args(*options).arg("-c").arg(plan.command());
                command
            }
        };
        command.current_dir(plan.cwd());
        // Built, not inherited: whatever is in xfx's environment stays there.
        command.env_clear();
        for (name, value) in plan.environment() {
            command.env(name, value);
        }
        // Not the plan's: a theme that changes while a question is open must
        // not make the command another one than was approved.
        if let Some(background) = crate::process::colorfgbg() {
            command.env("COLORFGBG", background);
        }
        // A command that waits for input would otherwise wait forever; an
        // immediate end-of-file makes it fail fast and say so.
        command.stdin(Stdio::null());
        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());

        // The guard first: from the command's first instruction there is
        // something that ends it.
        let mut guard = guard().map_err(|err| {
            format!("could not start /bin/sh, which ends the command if xfx is gone: {err}")
        })?;
        // The guard's process group, so a stop can reach every process the
        // command started and not only the one xfx forked. `sh -c 'x &'`
        // exits immediately while `x` keeps running.
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(guard.id() as i32);
        }
        // The program named is the one that did not start: the shell, not a
        // word of the command it was never handed.
        let mut child = match crate::process::spawn(&mut command) {
            Ok(child) => child,
            Err(err) => {
                let _ = guard.kill();
                let _ = guard.wait();
                let program = command.get_program().to_string_lossy();
                return Err(format!(
                    "could not start {program} in {}: {err}",
                    plan.display_cwd()
                ));
            }
        };

        let running = Arc::new(Running {
            id: format!("cmd-{}", &crate::session::event::new_identifier()[..8]),
            command: plan.command().to_string(),
            cwd: plan.display_cwd().to_string(),
            started: Instant::now(),
            stdout: drain(child.stdout.take(), limit),
            stderr: drain(child.stderr.take(), limit),
            state: Mutex::default(),
            changed: Condvar::new(),
        });
        let owned = Arc::clone(&running);
        // A thread that does not start drops the guard's pipe, which ends the
        // command as the end of xfx does.
        std::thread::Builder::new()
            .name("xfx-command".to_string())
            .spawn(move || owned.own(child, guard, timeout))
            .map_err(|err| format!("could not start a thread for the command: {err}"))?;

        let mut entries = self.entries();
        while entries.len() >= MAX_KEPT {
            let Some(oldest) = entries.iter().position(|entry| !entry.runs()) else {
                break;
            };
            entries.remove(oldest);
        }
        entries.push(Arc::clone(&running));
        Ok(running)
    }

    /// The command `id` names, or why there is none: the ids there are, for a
    /// model that lost one.
    pub(super) fn find(&self, id: &str) -> Result<Arc<Running>, String> {
        let found = self.entries().iter().find(|entry| entry.id == id).cloned();
        found.ok_or_else(|| {
            format!(
                "terminal knows no running command `{id}`. It has ended and its last output was \
                 given, or it belongs to another session: a command ends with the session that \
                 started it, and a resumed session has none of the earlier ones. {}",
                self.listed()
            )
        })
    }

    fn listed(&self) -> String {
        let listed: Vec<String> = self
            .entries()
            .iter()
            .map(|entry| {
                let line = entry.command.lines().next().unwrap_or_default();
                let cut = clip(line, 80).map(|line| format!("{line}..."));
                format!("{} `{}`", entry.id, cut.as_deref().unwrap_or(line))
            })
            .collect();
        if listed.is_empty() {
            return "No command is running.".to_string();
        }
        format!("Commands of this session: {}.", listed.join(", "))
    }

    /// Lets go of a command whose end has been read.
    pub(super) fn forget(&self, ended: &Arc<Running>) {
        self.entries().retain(|entry| !Arc::ptr_eq(entry, ended));
    }

    /// The command `id` names, for the row of a call that waits for it.
    pub(crate) fn command_of(&self, id: &str) -> Option<String> {
        let entries = self.entries();
        let entry = entries.iter().find(|entry| entry.id == id)?;
        Some(entry.command.clone())
    }

    /// What goes on after the call that started it, oldest first.
    pub(crate) fn live(&self) -> Vec<Live> {
        let entries = self.entries();
        let live = entries.iter().filter(|entry| {
            let state = entry.state();
            state.handed_over && state.ended.is_none()
        });
        live.map(|entry| entry.live()).collect()
    }

    /// What a turn that has just ended leaves running and has not been said,
    /// each command once.
    pub(crate) fn left_running(&self) -> Vec<Live> {
        let entries = self.entries();
        let left = entries.iter().filter(|entry| {
            let mut state = entry.state();
            let left = state.handed_over && state.ended.is_none() && !state.said;
            state.said |= left;
            left
        });
        left.map(|entry| entry.live()).collect()
    }
}

/// The end of the conversation: what it left running is asked to stop, each on
/// its own thread. If xfx is on its way out too, those threads go with it and
/// the guards finish what they began.
impl Drop for Commands {
    fn drop(&mut self) {
        for entry in self.entries().iter() {
            entry.stop(Stop::Ask);
        }
    }
}

impl std::fmt::Debug for Commands {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Commands")
            .field(&self.entries().len())
            .finish()
    }
}

impl Running {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn runs(&self) -> bool {
        self.state().ended.is_none()
    }

    pub(super) fn id(&self) -> &str {
        &self.id
    }

    pub(super) fn command(&self) -> &str {
        &self.command
    }

    pub(super) fn cwd(&self) -> &str {
        &self.cwd
    }

    fn live(&self) -> Live {
        let line = self.command.lines().next().unwrap_or_default();
        let masked = crate::tui::sanitize::mask(line);
        Live {
            command: crate::tools::question::terminal_safe(&masked).into_owned(),
            elapsed: self.started.elapsed(),
        }
    }

    /// Asks the command's thread to end it. A second, harder ask replaces the
    /// first; one that has ended is left as it is.
    pub(super) fn stop(&self, how: Stop) {
        let mut state = self.state();
        state.asked = state.asked.max(Some(how));
        self.changed.notify_all();
    }

    /// Waits until the command has ended, for `limit` at most, or until the
    /// turn is cancelled -- which stops the command too. What the person sent
    /// (`steered`) goes to the model with the call's answer, so it ends the
    /// wait and leaves the command running.
    pub(super) fn wait(
        &self,
        limit: Duration,
        cancel: &CancelToken,
        steered: impl Fn() -> bool,
    ) -> Waited {
        let began = Instant::now();
        let until = began + limit;
        loop {
            if !self.runs() {
                return Waited::Ended;
            }
            if cancel.is_cancelled() {
                self.stop(Stop::Ask);
                self.wait_for_its_end();
                return Waited::Cancelled;
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() || (began.elapsed() >= STEERED_GRACE && steered()) {
                return Waited::StillRunning;
            }
            // The flag is not on the condition: it is looked at as often as
            // the process is.
            self.changed_within(left.min(POLL_INTERVAL), |state| state.ended.is_some());
        }
    }

    pub(super) fn wait_for_its_end(&self) {
        while self.runs() {
            self.changed_within(SLOW_POLL, |state| state.ended.is_some());
        }
    }

    fn changed_within(&self, limit: Duration, done: impl Fn(&State) -> bool) {
        let _state = self
            .changed
            .wait_timeout_while(self.state(), limit, |state| !done(state))
            .unwrap_or_else(PoisonError::into_inner);
    }

    /// What it has printed since the last time this was asked, and how it
    /// stands. The caller has the only copy.
    pub(super) fn report(&self) -> Outcome {
        let ended = self.state().ended;
        match ended {
            Some(ended) => Outcome {
                ending: ended.ending,
                stranded: ended.stranded,
                stdout: self.stdout.rest(ended.stdout),
                stderr: self.stderr.rest(ended.stderr),
            },
            None => {
                self.state().handed_over = true;
                Outcome {
                    ending: Ending::Running {
                        ms: self.started.elapsed().as_millis() as u64,
                    },
                    stranded: None,
                    stdout: self.stdout.so_far(),
                    stderr: self.stderr.so_far(),
                }
            }
        }
    }

    /// The command's own thread: it holds the processes, and is the one place
    /// they are signalled from and collected in.
    ///
    /// A poll loop rather than a blocking wait: it has to notice three reasons
    /// to stop, and none of them arrives on the child's own file descriptors.
    fn own(&self, mut child: Child, mut guard: Child, timeout: Option<Duration>) {
        let ended = loop {
            if terminal::has_exited(&mut child) {
                // What it wrote last may still be on its way through the
                // pipes. Then the rest of its group goes with it, as
                // upstream's does ("& and nohup jobs end with their
                // command", `src/builtins/tools.zig:78@v0.0.21`).
                let held = self.open_after(DRAIN_GRACE);
                let (stranded, status) = terminal::stop_group(&mut child, Some(&mut guard));
                let ending = status.map_or(Ending::Exited(-1), terminal::ended);
                let left = if held == [false; 2] {
                    held
                } else {
                    self.open_after(DRAIN_GRACE)
                };
                break Ended {
                    ending,
                    stranded,
                    stdout: Open::of(held[0], left[0]),
                    stderr: Open::of(held[1], left[1]),
                };
            }
            let asked = self.state().asked;
            let late = timeout.filter(|limit| self.started.elapsed() >= *limit);
            if asked.is_some() || late.is_some() {
                // Asked first, as upstream asks (`terminationSignalPlan`,
                // `command_runner.zig:2473-2493`: `SIGTERM` to the group for a
                // cooperative stop, `SIGKILL` once its grace is spent). A
                // timeout is a force stop there and here.
                if asked == Some(Stop::Ask) {
                    terminal::terminate(&mut child, &guard);
                }
                let (stranded, status) = terminal::stop_group(&mut child, Some(&mut guard));
                let left = self.open_after(DRAIN_GRACE);
                break Ended {
                    ending: match late {
                        Some(limit) if asked.is_none() => Ending::TimedOut {
                            ms: limit.as_millis() as u64,
                        },
                        _ => Ending::Stopped { status },
                    },
                    stranded,
                    stdout: Open::of(false, left[0]),
                    stderr: Open::of(false, left[1]),
                };
            }
            let pace = if self.started.elapsed() < SETTLED_IN {
                POLL_INTERVAL
            } else {
                SLOW_POLL
            };
            self.changed_within(pace, |state| state.asked.is_some());
        };
        self.state().ended = Some(ended);
        self.changed.notify_all();
    }

    /// Whether stdout and stderr are still open once `limit` is over: bounded,
    /// because a process holding one can hold it for as long as it lives.
    fn open_after(&self, limit: Duration) -> [bool; 2] {
        let until = Instant::now() + limit;
        [&self.stdout, &self.stderr].map(|stream| !stream.closed_by(until))
    }
}

/// Starts a guard: see the head of this module. Its input is the pipe, and
/// `Child` holds the end that has to stay open. Nothing of xfx's environment
/// reaches it.
fn guard() -> io::Result<Child> {
    let mut command = crate::process::command("/bin/sh");
    command
        .args(["-c", GUARD, "xfx-guard"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
        crate::process::ignoring(&mut command, &GUARD_IGNORES);
    }
    crate::process::spawn(&mut command)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::permission::{PermissionMode, PermissionSession};
    use crate::tools::terminal::TERMINAL;
    use crate::tools::{ToolContext, ToolLimits};
    use serde_json::json;

    fn started(context: &ToolContext, command: &str) -> Arc<Running> {
        let plan =
            CommandPlan::prepare(command, context.scope(), None, context.limits()).expect("a plan");
        let limit = ToolLimits::default().max_command_output_bytes;
        context
            .commands()
            .start(&plan, limit, None)
            .expect("a command")
    }

    fn context() -> (tempfile::TempDir, ToolContext) {
        let dir = tempfile::tempdir().expect("a workspace");
        let scope = crate::workspace::AccessScope::primary_only(dir.path()).expect("a root");
        let context =
            ToolContext::new(scope).with_permissions(PermissionSession::new(PermissionMode::Yolo));
        (dir, context)
    }

    #[test]
    fn what_goes_on_is_named_to_the_person_and_a_turns_end_says_each_once() {
        let (_dir, context) = context();
        let commands = context.commands();
        // The name is safe to draw and holds no secret; the model's is whole.
        // Built here: the repository's own check refuses one written out.
        let token = format!("ghp_{}", "A1b2".repeat(9));
        let command = format!("sleep 30 # \u{1b}[2J {token}\necho second line");
        let running = started(&context, &command);
        assert_eq!(commands.live(), [], "its call still waits for it");
        running.report();
        let [live] = &commands.live()[..] else {
            panic!("one goes on");
        };
        assert!(live.command.starts_with("sleep 30 # \\x1b[2J "), "{live:?}");
        assert!(!live.command.contains(&token), "{live:?}");
        assert!(!live.command.contains("second"), "{live:?}");

        assert_eq!(commands.left_running().len(), 1);
        assert_eq!(commands.left_running(), [], "said once");
        assert_eq!(commands.live().len(), 1, "and still shown");

        // A call about it is shown by its command.
        let wait = json!({ "action": "wait", "session_id": running.id() });
        assert_eq!(
            context.shown(&TERMINAL, &wait).target.as_deref(),
            Some(command.as_str())
        );
        let unknown = json!({ "action": "wait", "session_id": "cmd-0" });
        assert_eq!(
            context.shown(&TERMINAL, &unknown).target.as_deref(),
            Some("session cmd-0")
        );

        running.stop(Stop::Kill);
        running.wait_for_its_end();
        assert_eq!(commands.live(), [], "ended, whoever reads how");
        assert!(commands.find(running.id()).is_ok(), "its end is unread");
    }

    /// The end of xfx, as the guard sees it: its pipe closes and nothing else
    /// happens. No code of ours signals anything here.
    #[test]
    fn the_guard_ends_its_group_when_the_pipe_closes_and_not_before() {
        use std::os::unix::process::CommandExt;
        let mut guard = guard().expect("a guard");
        let mut command = crate::process::command("/bin/sh");
        command
            // It ignores what it can, and says when it does.
            .args([
                "-c",
                "trap '' TERM HUP; echo ready; while :; do sleep 1; done",
            ])
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .process_group(guard.id() as i32);
        let mut child = crate::process::spawn(&mut command).expect("a command");
        let mut said = [0; 6];
        io::Read::read_exact(&mut child.stdout.take().expect("its output"), &mut said)
            .expect("it is ready");

        // What a terminal or the command itself sends the group is not its end.
        let group = rustix::process::Pid::from_raw(guard.id() as i32).expect("a group");
        for signal in [rustix::process::Signal::TERM, rustix::process::Signal::HUP] {
            rustix::process::kill_process_group(group, signal).expect("signal the group");
        }
        std::thread::sleep(Duration::from_millis(300));
        assert!(guard.try_wait().expect("a status").is_none(), "it is gone");
        assert!(child.try_wait().expect("a status").is_none());

        drop(guard.stdin.take());
        let status = child.wait().expect("a status");
        assert_eq!(terminal::ended(status), Ending::Signalled(libc::SIGKILL));
        guard.wait().expect("a status");
    }

    /// A command's first instruction can be a `kill 0`, and nothing says that
    /// the guard's shell has read a line by then.
    #[test]
    fn a_guard_ignores_what_its_group_is_sent_from_its_first_moment() {
        for signal in GUARD_IGNORES {
            let mut guard = guard().expect("a guard");
            let group = rustix::process::Pid::from_raw(guard.id() as i32).expect("a group");
            // SAFETY: `kill` takes two numbers; the group is this guard's own.
            assert_eq!(
                unsafe { libc::kill(-group.as_raw_nonzero().get(), signal) },
                0
            );
            // Its answer to the end of its input: it was there to give one.
            drop(guard.stdin.take());
            let status = guard.wait().expect("a status");
            assert_eq!(
                terminal::ended(status),
                Ending::Signalled(libc::SIGKILL),
                "signal {signal}"
            );
        }
    }

    #[test]
    fn one_more_than_the_most_at_once_is_refused_by_name_until_one_ends() {
        let (_dir, context) = context();
        let commands = context.commands();
        assert_eq!(commands.full(), None);
        let running: Vec<_> = (0..MAX_RUNNING)
            .map(|_| started(&context, "sleep 30"))
            .collect();
        let refused = commands.full().expect("one too many");
        assert!(refused.contains("16 commands"), "{refused}");
        assert!(refused.contains(running[0].id()), "{refused}");
        // Refused before anyone is asked, and nothing was started.
        let call = json!({ "action": "exec", "command": "touch started" });
        let call = crate::gateway::protocol::ToolCall {
            id: "c".to_string(),
            name: "terminal".to_string(),
            input: call,
        };
        let answer = crate::tools::Registry::builtin().execute(&call, &context);
        assert!(format!("{answer:?}").contains("16 commands"), "{answer:?}");
        assert!(!context.scope().primary().join("started").exists());

        running[0].stop(Stop::Kill);
        running[0].wait_for_its_end();
        assert_eq!(commands.full(), None, "one ended");
    }

    #[test]
    fn a_goal_counts_a_look_at_a_quiet_command_as_progress() {
        // The same call with the same answer three times stops a goal, so two
        // looks may not read the same (`crate::goal::Progress`).
        let (_dir, context) = context();
        let running = started(&context, "sleep 30");
        let look = |report: Outcome| match report.ending {
            Ending::Running { ms } => ms,
            other => panic!("{other:?}"),
        };
        let first = look(running.report());
        std::thread::sleep(Duration::from_millis(2));
        assert!(look(running.report()) > first);
        running.stop(Stop::Kill);
        running.wait_for_its_end();
    }
}
