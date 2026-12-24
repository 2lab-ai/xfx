//! One turn of the UI: wait, reconcile, read, reconcile, commit.
//!
//! The shape is upstream's (`event_loop.zig:76-122`) and every part of it is
//! there for a reason the next part depends on:
//!
//! * **Wait with the mask handed to the kernel.** The wait is
//!   [`signals::wait_for_input`], which is `pselect(2)` carrying the mask, and
//!   the [`TICK`] is expressed as its timeout rather than as a `poll`'s. The
//!   invariant that buys: *while the terminal is raw, `SIGTSTP` is either
//!   blocked or the process is inside that call.* A plain `poll` would unmask
//!   and then wait, and a stop delivered between the two would leave a session
//!   parked on a cooked terminal it believes is raw.
//! * **Reconcile before reading and again before painting.** This is the
//!   turn's ordering invariant and it is not decoration:
//!
//!   > No byte is read, and no frame is painted, on a terminal whose state has
//!   > not been reconciled since the last wait.
//!
//!   A `SIGTSTP` can only be delivered *inside* a wait -- the tick wait, or one
//!   of the burst's readiness checks -- and its handler hands the terminal back
//!   **cooked** before stopping the process. The `SIGCONT` that follows only
//!   sets a flag; taking the terminal again is [`collect_facts`]'s job, on this
//!   thread. So reconciling once at the top of a turn is not enough: a stop
//!   delivered in that turn's own wait would be answered only on the *next*
//!   turn, and this one would read from, and paint onto, a terminal the user's
//!   shell has had back since. Hence one reconcile after the wait and one after
//!   the burst -- unconditional, because "was this turn interrupted" is a
//!   second thing to keep true, and two extra atomics and a drained pipe per
//!   tick is not a price worth a second thing to keep true.
//!
//!   The invariant is the **compiler's** to keep, not a comment's:
//!   [`collect_facts`] is the only thing that makes a [`Reconciled`], reading
//!   and painting are the only things that take one, and each takes it by
//!   value (a tick's frames borrow the one their tick took,
//!   [`commit_frame_led`]). Deleting either reconcile does not produce a
//!   subtle repaint on a cooked terminal; it fails the build. That nothing
//!   else in this module makes one, the compiler cannot see -- a unit struct
//!   is a value wherever it is in scope -- so a test does
//!   (`only_collect_facts_makes_a_reconciled`).
//! * **Read in a bounded burst.** At most [`READ_BURSTS`] reads of
//!   [`BURST_BYTES`], so a terminal delivering input faster than the band can
//!   be painted cannot starve the paint. Standard input is a *blocking*
//!   descriptor, so each read past the first is preceded by its own readability
//!   check -- a burst that simply read again would park the UI inside a read
//!   with the frame it owes unpainted.
//! * **Commit last, and only if something asked.** An idle tick writes no
//!   bytes at all. A frame the screen refused is owed again, and only up to
//!   [`FRAME_BUDGET`] of wall-clock time: past that the session leaves through
//!   the same restore every other failure travels through. The document
//!   appends the shell owes go out **first, inside the same commit**: an
//!   append scrolls the whole screen -- the band's own rows with it -- so a
//!   frame painted before one would be carried a row up and left there until
//!   something else asked for a repaint.
//!
//! The runtime's events are taken in the same turn, between the read and the
//! second reconcile: they are text, not terminal state, so they belong with
//! [`Shell::settle_input`] rather than inside [`collect_facts`] -- and keeping
//! them out of that function is what lets the exit's drain reconcile and paint
//! without racing itself for the same channel. Nothing wakes the wait for
//! them; the [`TICK`] is what bounds how long an arrived delta waits, which is
//! the same bound it puts on everything else the band shows.
//!
//! Leaving is [`worker::Worker::shutdown`] -- the drain protocol -- on **every**
//! exit path, because the alternative is a runtime thread still parked in a
//! `send().await` on a channel nobody will ever read again.

use std::io;
use std::os::fd::AsFd;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use tokio::sync::mpsc::Receiver;

use super::approval_readiness::Outcome;
use super::bridge::{self, UiEvent};
use super::deliver::{Counted, Emit, RawTty, Sink, Stalled};
use super::frame::{
    Band, Built, Collapse, Recorded, Retint, BEGIN_FRAME, END_FRAME, END_FRAME_HIDDEN,
};
use super::layout::{self, Geometry};
use super::render_request::Reason;
use super::shell::{Resize, Shell};
use super::signals::{self, Held, Wakeup};
use super::transcript::{Append, Landed};
use super::worker::{self, Worker};

/// The fixed tick. A turn that nothing woke still comes round this often, which
/// is what bounds how stale the band can be.
pub(crate) const TICK: Duration = Duration::from_millis(8);

/// How many reads one turn may take before it paints, whatever is still
/// arriving.
pub(crate) const READ_BURSTS: usize = 32;

/// How much one of those reads may take.
pub(crate) const BURST_BYTES: usize = 128;

/// How much answer text may be waiting to be released before the loop stops
/// taking more of it off the channel.
///
/// The one number that bounds `super::pacer::Pacer`'s queue, and it is here
/// rather than there because backpressure is the loop's to apply: what stops
/// the queue growing is the channel filling, and only the loop decides whether
/// to empty the channel.
///
/// What one frame may hold: the pacer lets all of it go every
/// `pacer::REVEAL_FRAME`. Past that the provider is producing faster than
/// anybody can read it and the right thing is to stop taking it, not to buffer
/// a megabyte for one update.
///
/// # What the bound really is
///
/// **`PACED_BACKLOG + bridge::DELTA_SLICE`**, and it is a number rather than a
/// hope. Two halves make it finite and neither is enough alone:
///
/// * This one stops the loop taking **the next** event once the mark is
///   reached, asked between events rather than once per batch. Checking per
///   batch was worth up to [`bridge::UI_EVENTS`] deltas of overshoot; checking
///   per event is worth one event.
/// * `bridge::DELTA_SLICE` is what makes "one event" a size. A `UiEvent` is
///   indivisible once it is off the channel -- `Shell::apply` cannot refuse
///   what it has already been handed -- and nothing downstream promises a delta
///   is small, so the division happens at the **ingress**, where the producer
///   can still await a permit between pieces.
///
/// Nothing is dropped to achieve it, which is the constraint the whole
/// arrangement is shaped by: dropping the tail of an answer to respect a
/// buffering number would be the one failure this module is built to prevent.
/// The peak is asserted rather than asserted-about, in
/// `the_queue_never_grows_past_the_bound_however_the_answer_arrives`.
///
/// The one input it is not exact for is a text whose first **indivisible** unit
/// -- one grapheme cluster, one escape sequence -- is itself larger than a
/// piece, which `bridge::slices` hands over whole rather than cutting in half
/// or hanging on. It documents that ruling and why the corner is degenerate.
pub(crate) const PACED_BACKLOG: usize = 64 * 1024;

/// How long a screen may refuse every frame before the session gives up on it.
///
/// A screen that has taken nothing for half a second is either gone or so far
/// behind that a band is not what the user is missing, and a session that kept
/// handing the frame back to itself would spin forever on a terminal nobody can
/// see -- which is exactly what an unbounded retry hides. Past the budget the
/// failure leaves through `hold`, so `term::shutdown` still runs and the
/// process exits with the error rather than with a hang.
///
/// **Time, not a count of turns**, and the difference is not pedantry.
/// [`TICK`] is the *longest* a turn waits, not the shortest: readable input or
/// a poked wakeup makes a turn immediate, so a budget of N turns is N turns of
/// unknown duration and can be spent in a millisecond under load. The case the
/// budget exists to be generous *for* is a standard output somebody left
/// non-blocking -- a full pipe answers `EAGAIN`, which is backpressure rather
/// than a broken screen -- and "half a second of backpressure" is the sentence
/// that means what it says only if it is measured on a clock. Half a second is
/// also nothing on an exit path, so there is no cost on the other side.
pub(crate) const FRAME_BUDGET: Duration = Duration::from_millis(500);

/// How often the modes that arrive with nothing to say they went are set again
/// (`interval_ms`, `src/ui/terminal/mode_rearm.zig:12@v0.0.21`).
const REARM: Duration = Duration::from_secs(30);

/// What a frame costs a build that was asked to be too slow to keep up.
///
/// Five ticks, so a run of them is unambiguously slower than a producer that
/// is filling a 256-deep channel -- which is the state the drain protocol is
/// measured in.
#[cfg(feature = "fault-injection")]
const SLOW_FRAME: Duration = Duration::from_millis(40);

/// What the loop needs from the session that started it and cannot re-derive.
///
/// The `Held` is the proof that the stop signal is still blocked outside the
/// waits, and is what those waits hand to the kernel; the rest is the session's
/// own context that a resume and the first turn need.
pub(crate) struct Launch<'a> {
    pub(crate) wakeup: &'a Wakeup,
    pub(crate) held: &'a Held,
    pub(crate) tmux: bool,
    /// What the launch probe read off the terminal and did not use.
    ///
    /// Typed on a terminal that was already raw, and no second read will
    /// produce them: they go through the loop's own routing, in order, before
    /// its first wait.
    pub(crate) deferred: &'a [u8],
}

/// Runs the session until it leaves, and stops the runtime behind it.
///
/// The drain runs on **every** way out of [`session`], including a failure,
/// which is the whole reason the two are separate functions: a runtime thread
/// parked in `send().await` on a channel the UI has stopped reading is a thread
/// that never returns, and the exit that abandoned it would hang in the join
/// rather than in anything a reader could name.
///
/// Which failure is reported is decided here too, and the order is: the
/// session's own failure first -- it is the one that says why the session
/// ended -- then a screen that broke during the drain, then a runtime that
/// could not go on. Anything the drain produced after a session that had
/// already failed is a second symptom of the same thing.
pub(crate) fn run(
    shell: &mut Shell,
    band: &mut Band,
    launch: &Launch<'_>,
    worker: &mut Worker,
    events: &mut Receiver<UiEvent>,
) -> io::Result<ExitCode> {
    let mut failures = FrameFailures::default();
    let stalled = Stalled::default();
    let outcome = session(shell, band, launch, events, &mut failures, &stalled);
    stalled.leave();

    // Everything an exit owes, in one call, with the two things this function
    // has that a test cannot make -- a terminal to reconcile and a runtime to
    // drain -- passed in as what they are.
    let broken = shut_down(
        shell,
        band,
        &mut RawTty::heard_by(&stalled),
        &mut failures,
        outcome.is_ok() && !stalled.interrupted(),
        Shutdown {
            reconcile: |shell, band| collect_facts(shell, band, launch, Instant::now()),
            drain: |taken| worker.shutdown(events, Instant::now() + worker::DRAIN_DEADLINE, taken),
            size: super::term::reported_window_size,
        },
    );

    let code = outcome?;
    if let Some(err) = broken {
        return Err(err);
    }
    match shell.fatal() {
        // Reported rather than painted, so it lands on a terminal `hold`'s
        // caller has already given back.
        Some(message) => Err(io::Error::other(message.to_string())),
        None => Ok(code),
    }
}

/// One session: wait, reconcile, read, reconcile, commit, until it leaves.
fn session(
    shell: &mut Shell,
    band: &mut Band,
    launch: &Launch<'_>,
    events: &mut Receiver<UiEvent>,
    failures: &mut FrameFailures,
    stalled: &Stalled,
) -> io::Result<ExitCode> {
    launch_title(shell, band);
    // The probe's leftovers are the session's first bytes, and they go into the
    // same decoder every later read does -- `Shell::route_read` is that
    // decoder's only door -- so a sequence the user typed across the report's
    // own read is decoded rather than scanned. Their delivery is not over
    // here: the first burst's readiness check is what knows whether more of it
    // is waiting, and it says so (`read_burst`).
    shell.route_read(launch.deferred);
    if shell.leaving() {
        // A Ctrl-D that shared a read with the cursor report ends the session
        // before a band is drawn, which is why the exit has a row to clear from
        // only once one has been.
        return Ok(shell.exit_code());
    }

    let stdin = io::stdin();
    let mut buffer = [0u8; BURST_BYTES];
    // The launch has just set them.
    let mut rearm = Instant::now() + REARM;
    loop {
        match signals::wait_for_input(
            &[stdin.as_fd(), launch.wakeup.read_fd()],
            Some(wait_timeout(shell, Instant::now())),
            launch.held,
        ) {
            Ok(_) => {}
            // A signal, not a failure: the handlers carry no `SA_RESTART`
            // precisely so that a delivered signal ends the wait and the UI
            // thread gets a turn. What it *meant* is the next line's business,
            // and nothing may happen before it.
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }

        // Before a byte is read: a stop delivered in the wait above handed the
        // terminal back cooked, and reading a cooked terminal reads lines the
        // line discipline assembled rather than the keystrokes this session is
        // decoding.
        let reconciled = collect_facts(shell, band, launch, Instant::now())?;
        let turned = loop_turn(
            shell,
            band,
            events,
            &mut RawTty::heard_by(stalled),
            failures,
            |shell| read_burst(shell, &stdin, &mut buffer, launch, reconciled, stalled),
            // Before a frame is painted: the burst's own readiness checks are
            // waits too, so a stop could have landed inside one of them. The
            // first token was spent on the read, so this reconcile is not
            // optional -- it is the only way to have one.
            |shell, band| {
                stalled.follow(shell.pasting());
                collect_facts(shell, band, launch, Instant::now())
            },
        );
        // Ahead of the turn's failure, which is the frame Ctrl+C gave up on.
        if stalled.interrupted() {
            shell.leave_interrupted();
            return Ok(shell.exit_code());
        }
        turned?;
        rearm_modes(
            shell,
            &mut RawTty::heard_by(stalled),
            failures,
            Instant::now(),
            &mut rearm,
        )?;

        // The matrix row for a UI that cannot keep up with what it asked for.
        // A frame that costs this much is what fills the `UiEvent` channel and
        // parks the producer in `send().await`, which is the state the drain
        // protocol exists to get out of.
        #[cfg(feature = "fault-injection")]
        if super::fault::injected(super::fault::Fault::SlowUi) {
            std::thread::sleep(SLOW_FRAME);
        }

        if shell.leaving() {
            return Ok(shell.exit_code());
        }
    }
}

/// Sets bracketed paste and the theme subscription again once `due` is past,
/// and asks which way round the terminal is, as after a stop
/// ([`collect_facts`]).
///
/// A terminal reset, or another program's restore on the same terminal, turns
/// them off under a running session and nothing says so: a paste then arrives
/// as keys, its first line break an Enter. Setting a mode that is on changes
/// nothing (`collectBracketedPasteFacts`, `main.zig:4659-4664@v0.0.21`;
/// `takeRearmRequest`, `theme_monitor.zig:175-182@v0.0.21`). Not inside a
/// paste, whose bytes the terminal's answer would land among.
fn rearm_modes(
    shell: &mut Shell,
    out: &mut impl Sink,
    failures: &mut FrameFailures,
    now: Instant,
    due: &mut Instant,
) -> io::Result<()> {
    if now < *due || shell.pasting() {
        return Ok(());
    }
    *due = now + REARM;
    shell.resync_theme();
    let modes = super::term::MODE_REARM.as_bytes();
    if let Err(emit) = check_rearm(modes)
        .map_err(Emit::rejected)
        .and_then(|()| out.emit(modes))
    {
        if let Some(fatal) = disposed(emit, failures, now) {
            return Err(fatal);
        }
    }
    Ok(())
}

/// What the re-arm says it does: those two modes on, and nothing else.
fn check_rearm(bytes: &[u8]) -> io::Result<()> {
    let plane = super::check::PlaneKind::Primary;
    super::check::preflight(
        &super::check::TerminalModel::seed_modes(1, 1, super::check::ModeSet::fresh(), 0, plane),
        bytes,
        &super::check::Declared::new(
            super::check::Intent::Modes {
                modes: super::check::ModeSet::rearmed(),
                title_stack: 0,
                plane,
                cursor_visible: None,
                clears_status: false,
            },
            super::check::Footprint::none(plane),
        ),
    )?;
    Ok(())
}

/// How often the loop checks back while a folder listing is in its first
/// tick (`focused_ui_worker_poll_timeout_ms`, `main.zig:175@481104fd`).
const LISTING_POLL: Duration = Duration::from_millis(1);

/// How long a turn's wait may last: the [`TICK`], or [`LISTING_POLL`] while a
/// folder listing is in its first tick (`nativeLoopPollTimeoutMs`,
/// `main.zig:191-207`, `:1140@481104fd`), so rows that land a millisecond
/// after the keystroke are painted then, not a tick later. The listing's
/// worker wakes nothing; this is what hears it.
fn wait_timeout(shell: &Shell, now: Instant) -> Duration {
    if shell.file_listing_hold_pending(now) {
        LISTING_POLL.min(TICK)
    } else {
        TICK
    }
}

/// The turn's writes ([`commit_counted`]), with its **frame** held while it
/// waits for the rows of a folder listing a keystroke started: fx's loop
/// skips `flushRequestedFrame` while `holdFrameForFileListing` says so
/// (`loopCommitFrame`, `main.zig:3007@481104fd`), at most 8 ms
/// ([`super::file_picker::ListingWait`]).
///
/// Held is what fx's `flushRequestedFrame` holds ([`commit_frame_led`] says
/// what that is): the band's or the plane's update, the document rows it
/// carries, the `/model` column's ask that comes with it, and the bells,
/// which fx flushes inside that function after the frame
/// (`app_render_runtime.zig:1059-1063`). The status report and the window
/// title -- written on its own then -- go out on their tick, in their order,
/// as fx writes them outside its frame. The frame and the bells stay owed, so
/// the next turn that is not held commits the frame and then rings them.
fn commit_or_hold(
    shell: &mut Shell,
    band: &mut Band,
    out: &mut impl Sink,
    failures: &mut FrameFailures,
    now: Instant,
    reconciled: Reconciled,
) -> io::Result<()> {
    let held = shell.hold_frame_for_file_listing(now);
    commit_counted_held(shell, band, out, failures, now, reconciled, held)
}

/// One turn of [`session`]'s loop, from its first reconcile to its frame: the
/// keys (`read`), what they could not settle, the runtime's events, the band,
/// the second reconcile (`reconcile`) and the frame, in that order. The
/// session runs it with the terminal's reads and [`collect_facts`]; a case runs
/// the same turn with keys of its own, so what it pins is the loop's order
/// rather than a copy of it.
fn loop_turn(
    shell: &mut Shell,
    band: &mut Band,
    events: &mut Receiver<UiEvent>,
    out: &mut impl Sink,
    failures: &mut FrameFailures,
    read: impl FnOnce(&mut Shell) -> io::Result<()>,
    reconcile: impl FnOnce(&mut Shell, &mut Band) -> io::Result<Reconciled>,
) -> io::Result<()> {
    read(shell)?;
    // What the bytes could not settle by themselves. A lone `ESC` is both a
    // key and the first byte of every sequence, so it is the Escape key only
    // once it has been alone for `input::Decoder::ESC_TIMEOUT`; asking here,
    // every turn, is what makes that a 50 ms wait rather than a wait for the
    // next keystroke. It reads no terminal and writes none, which is why it
    // is outside the two reconciles rather than between them.
    shell.settle_input(Instant::now());
    // What the runtime produced since the last turn. Text, not terminal
    // state, and therefore outside the reconciles for the same reason.
    take_ui_events(shell, events);
    // And what neither the bytes nor the events settled: how deep the
    // submission queue is now, and whether an armed Escape has gone stale.
    // Both are answers only the clock and the other thread produce, so like
    // `settle_input` this is what makes them a tick rather than a wait for
    // the next keystroke.
    shell.settle_band(Instant::now());
    let reconciled = reconcile(shell, band)?;
    commit_or_hold(shell, band, out, failures, Instant::now(), reconciled)
}

/// Hands the band the window title the session starts with, before the
/// session's first tick.
///
/// Upstream's bootstrap writes that title before its loop ever runs
/// (`syncTerminalTitle`, `src/main.zig:728@481104fd`, and again for a fresh
/// session, `app_bootstrap_runtime.zig:701`), so its launch is the title, then
/// the first tick's `idle`, then the first `?2026h` (`osc/w00-start`). Given
/// to the band here, the title is one the band already owes when that tick
/// begins, and the tick's report follows it ([`commit_tick`]); the band is
/// still the title's only writer, and it writes it with its first frame.
///
/// And takes the launch's report with it, before [`session`] routes the keys
/// typed ahead of the session ([`Shell::hold_launch_status`]): upstream's
/// first pass reports before it handles a key, so its launch is `idle`
/// whatever was typed while it started.
fn launch_title(shell: &mut Shell, band: &mut Band) {
    if let Some(title) = shell.take_title() {
        band.set_title(title);
    }
    shell.hold_launch_status();
}

/// Takes what the runtime has produced, in order, and shows it.
///
/// Bounded at the channel's own depth rather than drained until empty: a
/// producer that can fill it faster than the band can be painted would
/// otherwise keep this turn from ever reaching its frame, and a UI that stopped
/// painting because it was busy being told things is the failure this bound
/// exists to prevent. What is left over is taken by the next turn, [`TICK`]
/// later at the latest.
fn take_ui_events(shell: &mut Shell, events: &mut Receiver<UiEvent>) {
    // The drain is over, and whether it emptied the channel: the batch
    // boundary a stopped turn's late text is read against
    // ([`Shell::ui_events_taken`]).
    let emptied = drain_ui_events(shell, events);
    shell.ui_events_taken(emptied);
}

/// [`take_ui_events`]' drain: whether it stopped because the channel was
/// empty (or closed), rather than at one of its three bounds.
fn drain_ui_events(shell: &mut Shell, events: &mut Receiver<UiEvent>) -> bool {
    for _ in 0..bridge::UI_EVENTS {
        // And bounded a second way, which is where the pacer's queue gets its
        // bound. `Shell` releases answer text against a clock, so taking events
        // faster than it releases them would grow a `String` to the length of
        // the whole answer with nothing to stop it. Leaving them on the channel
        // instead fills it, parks the runtime in its `send().await`, and stops
        // the socket being read -- backpressure to the provider rather than
        // memory here. It cannot wedge: the pacer lets everything go within a
        // `pacer::REVEAL_FRAME`, so the door opens again on its own.
        //
        // **Inside the loop, and that is the whole of what makes it a bound.**
        // Asked once before the batch it was a bound on the depth *entered*
        // with: a batch that began under the mark could take
        // [`bridge::UI_EVENTS`] more deltas past it, so the number meant
        // nothing about how much is really in hand. Asked here it is worth one
        // event of overshoot, which is the least any policy that may not drop
        // an event can be ([`PACED_BACKLOG`]). What a stop holds for its
        // turn's end is not counted ([`Shell::paced_backlog`]): only reading
        // that end lets go of it, so the door has to stay open for it.
        if shell.paced_backlog() >= PACED_BACKLOG {
            return false;
        }
        match events.try_recv() {
            Ok(event) => {
                let starts = matches!(event, UiEvent::TurnStarted { .. });
                shell.apply(event);
                // And a third way: behind the start of a turn whose `working`
                // waits for the frame that first shows it, so that frame shows
                // the turn beginning and the report follows it
                // ([`Shell::turn_start_owes_its_frame`]).
                if starts && shell.turn_start_owes_its_frame() {
                    return false;
                }
            }
            // Empty, or a runtime that is gone -- and a runtime that is gone
            // said so with a `Fatal` before its sender dropped, so there is
            // nothing here that has to be inferred from a closed channel.
            Err(_) => return true,
        }
    }
    false
}

/// The three things an exit borrows from its caller.
///
/// One parameter rather than three because they are one role -- what the caller
/// can still do while the session comes down -- and because each of them is a
/// thing `run` alone can supply: a reconcile that takes the terminal back, a
/// drain that reaches the worker thread, and a reader of the process's own
/// window size. Named fields rather than a row of positional closures, so a
/// call site says which is which.
struct Shutdown<R, D, S>
where
    R: FnMut(&mut Shell, &mut Band) -> io::Result<Reconciled>,
    D: FnOnce(&mut dyn FnMut(UiEvent)),
    S: FnOnce() -> (u16, u16),
{
    /// Takes the terminal back before anything is read or painted.
    reconcile: R,
    /// What the runtime still has to say.
    drain: D,
    /// The screen's size, for the winch an exit may still owe an answer to
    /// ([`resolve_resize_on_exit`]).
    size: S,
}

/// The whole of an exit: what the runtime still has to say, and what the pacer
/// is still holding.
///
/// Extracted from [`run`] rather than written inside it, and the reason is the
/// second half. A drain that received nothing is the commonest exit there is --
/// a turn that concluded while its answer was still being released leaves an
/// empty channel behind it -- and it is exactly the case in which the flush
/// below is the *only* thing that can put the rest of that answer on the
/// terminal. Inside `run` that branch could not be reached by any test in this
/// process: `run` needs a worker thread, a signal token and the process's real
/// standard output. Out here the two facts it cannot fabricate are parameters,
/// so a test scripts a drain that carries nothing and a screen that remembers
/// what it was given, and `run`'s own wiring is one call with nothing in it to
/// get wrong.
///
/// Returns the screen error that ended it, if a screen did.
fn shut_down<R, D, S>(
    shell: &mut Shell,
    band: &mut Band,
    out: &mut impl Sink,
    failures: &mut FrameFailures,
    painting: bool,
    caller: Shutdown<R, D, S>,
) -> Option<io::Error>
where
    R: FnMut(&mut Shell, &mut Band) -> io::Result<Reconciled>,
    D: FnOnce(&mut dyn FnMut(UiEvent)),
    S: FnOnce() -> (u16, u16),
{
    let Shutdown {
        mut reconcile,
        drain,
        size,
    } = caller;
    // Fail closed: `session` returns an error without `leave_by`, and the
    // drain below applies events -- a provider switch among them would open
    // `/usage`'s runtime again with the new key.
    shell.quit_usage();
    // Before anything is written, and once: a winch nobody has resolved yet
    // would otherwise hold every write below -- the drain's frames and the
    // pacer's tail alike -- until a deadline this session will not live to see.
    let mut broken: Option<io::Error> = None;
    if painting {
        resolve_resize_on_exit(shell, band, size);
        // And then the plane, before a single byte of the drain is written. A
        // session can end with a question still up -- a `Fatal` from the
        // runtime, a second Ctrl-C, a supervisor's signal answered by the drain
        // -- and everything below belongs on the plane the user's shell is on.
        // Nobody is left to answer the question, so the plane is given back
        // rather than waited on; the tool call it belonged to is refused by the
        // prompter's own shutdown path (`super::approval::TuiPrompter`).
        if band.on_alternate() {
            shell.release_screen();
            if let Err(err) = paint_alternate(shell, band, out, failures, Instant::now()) {
                broken = Some(err);
            }
        }
    }
    // A screen that already refused the session's last frame is not a screen to
    // keep painting into; the events are still applied, because one of them may
    // be the `Fatal` that explains everything.
    drain(&mut |event| {
        let reconciled = if painting && broken.is_none() {
            match reconcile(shell, band) {
                Ok(token) => Some(token),
                Err(err) => {
                    broken = Some(err);
                    None
                }
            }
        } else {
            None
        };
        match reconciled {
            Some(token) => {
                if let Err(err) = drained(shell, band, out, failures, Instant::now(), token, event)
                {
                    broken = Some(err);
                }
            }
            // Shown but not painted: the screen is gone or has already refused,
            // and the event may still be the `Fatal` that says why.
            None => shell.apply(event),
        }
    });

    // The exit's own frame, for the exit whose drain carried nothing at all.
    // Phase 1 never repaints a document row, so this is the last moment any of
    // it can reach the terminal. It writes what the pacer and the presenter
    // still hold, a card the band is still previewing (`Shell::flush_paced`),
    // and -- once a band of this screen is on it -- whatever the document still
    // owes: rows a refused frame left, rows owed while the other plane was up,
    // a card whose preview the exit's own resize dropped
    // (`resolve_resize_on_exit`). Nothing
    // a stop or a reset threw away is owed (`Shell::abandon_answer`,
    // `reset_session`), and text after a stop waits in `Shell::late`, not in
    // the document. `painted_top` is `None` before the first band lands, and
    // after a handoff or a wipe lands until the next band does
    // (`Band::hand_off`, `Band::wipe`): a session that leaves then has no band
    // of this screen to clear from, owes what is not under one -- its welcome,
    // the next document -- and paints nothing.
    let owed = band.painted_top().is_some() && shell.owes_document();
    let held = shell.paced_backlog() > 0 || shell.holds_answer() || shell.previewing();
    if painting && broken.is_none() && (held || owed) {
        match reconcile(shell, band) {
            Ok(token) => {
                if let Err(err) = flushed(shell, band, out, failures, Instant::now(), token) {
                    broken = Some(err);
                }
            }
            Err(err) => broken = Some(err),
        }
    }
    broken
}

/// What the drain does with one event it took: show it, and paint what showing
/// it owed.
///
/// **Both halves, and the second one is a contract rather than a courtesy.**
/// Draining alone would be enough to get a session *out* -- it is what frees
/// the producer's permits and lets a parked turn reach its own conclusion -- so
/// deleting the paint here leaves every acceptance case green while silently
/// dropping the tail of an answer and the sentence saying why the turn ended.
/// That is the whole of what a user gets to keep from a turn they interrupted,
/// and Phase 1 never repaints a document row, so what is not written here is
/// gone. Named, and taking its writer, so that is a thing a test can hold.
fn drained(
    shell: &mut Shell,
    band: &mut Band,
    out: &mut impl Sink,
    failures: &mut FrameFailures,
    now: Instant,
    reconciled: Reconciled,
    event: UiEvent,
) -> io::Result<()> {
    shell.apply(event);
    flushed(shell, band, out, failures, now, reconciled)
}

/// What an exit owes the stream it is still holding: the text, and the frame
/// that text asks for.
///
/// **Flushed rather than paced.** A delta goes into the pacer like every other
/// one, and the pacer releases text against a clock that an exiting loop is no
/// longer ticking -- so an exit that only applied its events would free the
/// producer's permits, come down cleanly, and leave the tail of the answer in a
/// queue nobody will ever tick again. Phase 1 never repaints a document row, so
/// that text would simply be gone. Pacing an exit would be the wrong thing even
/// if it worked: the session is over, and the reader is owed the words rather
/// than the rhythm.
///
/// Called from **both** ways out, because they are different ways out. The
/// drain calls it per event, so an interrupted turn's tail is painted as it is
/// taken; [`run`] calls it once after the drain, for the session whose turn had
/// already concluded and whose drain therefore had nothing to carry.
fn flushed(
    shell: &mut Shell,
    band: &mut Band,
    out: &mut impl Sink,
    failures: &mut FrameFailures,
    now: Instant,
    reconciled: Reconciled,
) -> io::Result<()> {
    shell.flush_paced();
    commit_frame(shell, band, out, failures, now, reconciled)
}

/// Proof that the terminal's state has been reconciled since the last wait.
///
/// It exists to be a *token*, in the shape [`super::signals::Blocked`] uses for
/// the same kind of promise: [`collect_facts`] is the only thing that can make
/// one, reading and painting are the only things that take one, and each takes
/// it **by value**. So "nothing is read from, and nothing is painted onto, a
/// terminal whose state has not been reconciled since the last wait" is a fact
/// the compiler keeps rather than a comment the next edit can quietly falsify.
///
/// Not `Clone` and not `Copy`, which is the whole point: the second reconcile
/// of a turn cannot be satisfied with the first one's token.
#[must_use]
struct Reconciled;

/// Reads what the terminal has to give, bounded, and routes it.
///
/// `_reconciled` is consumed rather than read: a burst that ran on a terminal
/// the session had not taken back since the last wait would read whatever the
/// line discipline assembled while the user's shell had it.
///
/// The terminal's side of [`burst`]: standard input's readiness check, with no
/// wait, and its read.
fn read_burst(
    shell: &mut Shell,
    stdin: &io::Stdin,
    buffer: &mut [u8],
    launch: &Launch<'_>,
    _reconciled: Reconciled,
    stalled: &Stalled,
) -> io::Result<()> {
    burst(
        shell,
        buffer,
        // Standard input blocks, so "there was something a moment ago" is not
        // a licence to read again. The keys a stalled frame kept come first:
        // they were typed first.
        || {
            if stalled.has_keys() {
                return Ok(true);
            }
            signals::wait_for_input(&[stdin.as_fd()], Some(Duration::ZERO), launch.held)
        },
        |buffer| match stalled.take_keys(buffer) {
            0 => rustix::io::read(stdin, buffer),
            kept => Ok(kept),
        },
    )
}

/// One turn's reads: at most [`READ_BURSTS`] of them, each checked for first.
///
/// **The readiness check that finds nothing is the end of a delivery**, and
/// it is the only place that says so ([`Shell::end_delivery`]): upstream
/// settles a paste exactly there, once a burst has drained the input
/// (`event_loop.zig:94-119@481104fd`, the settle at `:118`) -- on an idle turn
/// too, whose first check finds nothing. Nowhere else: not after the 32nd read
/// with input still waiting, which upstream carries into the next turn
/// unsettled (`:109-112`); not on a signal or a read that was interrupted,
/// whose delivery the next turn's check ends; and not at the end of input,
/// which ends the session. So a check one past the last read is part of the
/// burst: a burst that drained on its 32nd read is settled in the turn that
/// read it.
///
/// That is a boundary a terminal draws, not one a clipboard does: a terminal
/// that writes one paste with a moment between two of its writes -- a paste
/// longer than the pty's input queue arrives as the terminal refills it --
/// ends the delivery at that moment, and fx v0.0.16 reads what follows as
/// keys. Here it is still the paste's, until a check finds nothing a quiet
/// period after the last one did: every turn's check says so, an idle one's
/// too, and only the decoder reads the time between them
/// ([`super::input::Decoder::PASTE_QUIET`], `docs/parity.md`'s `full-screen
/// TUI` row).
///
/// **What keeps it from holding the input forever.** Only input itself: every
/// byte dropped starts the quiet again, so the quarantine ends about
/// `PASTE_QUIET` plus a turn after the input stops, and a stream that never
/// stops is said once a second while it lasts (`PASTE_REPEAT`), never decoded
/// on a timer -- at a check that finds nothing and at the read cap alike
/// ([`Shell::still_at`]), so a stream that never pauses is said too. Two things
/// the decoder waits on besides: a marker read past its first byte, until the
/// sequence is finished or broken (a lone ESC is dropped by the quiet, as the
/// Escape key it was); and a second paste -- begun inside
/// the quarantine, where it is a paste, or behind the first one's end marker,
/// where it is dropped -- which ends at its own end marker: one a terminal
/// writes after every paste, and the one that closes whatever a clipboard
/// opened. Without it the stream is malformed and the input stays a paste's,
/// as an unterminated paste's does in fx (`paste_framing.zig:502-511
/// @481104fd`) and at the base. An outside signal ends the session either way.
///
/// `ready` and `read` are the terminal's ([`read_burst`]); a case passes its
/// own, so where a delivery ends is tested without a terminal's timing.
fn burst(
    shell: &mut Shell,
    buffer: &mut [u8],
    mut ready: impl FnMut() -> io::Result<bool>,
    mut read: impl FnMut(&mut [u8]) -> rustix::io::Result<usize>,
) -> io::Result<()> {
    for reads in 0..=READ_BURSTS {
        match ready() {
            Ok(true) => {}
            Ok(false) => {
                shell.end_delivery();
                return Ok(());
            }
            // A signal landed inside this wait. The turn goes on to its second
            // reconcile, which is where that is answered.
            Err(err) if err.kind() == io::ErrorKind::Interrupted => return Ok(()),
            Err(err) => return Err(err),
        }
        // Still readable after the last read this turn may take: the paint is
        // owed, and the delivery goes on into the next turn. What a paste's
        // quarantine owes is said here too, since no check of this turn has
        // found nothing -- said, and nothing settled or ended.
        if reads == READ_BURSTS {
            shell.still_at(Instant::now());
            return Ok(());
        }
        match read(&mut *buffer) {
            // No writer left on the terminal. There is nothing more to read,
            // ever, and a session with no input is over.
            Ok(0) => {
                shell.leave();
                return Ok(());
            }
            Ok(read) => shell.route_read(&buffer[..read]),
            Err(rustix::io::Errno::INTR | rustix::io::Errno::WOULDBLOCK) => return Ok(()),
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

/// Everything that happened while the UI thread was not looking.
///
/// Three facts in this phase. The drain comes first because it is what makes
/// the next wait a wait: the flags below are the *meaning* of a poke, and the
/// byte is only its knock.
///
/// `now` is a parameter for the reason [`commit_frame`]'s is: the resize
/// deadline below is a monotonic time, and a debounce measured on the process's
/// own clock could only be tested by sleeping through it.
fn collect_facts(
    shell: &mut Shell,
    band: &mut Band,
    launch: &Launch<'_>,
    now: Instant,
) -> io::Result<Reconciled> {
    launch.wakeup.drain();

    if signals::take_resumed() {
        // The stop handler gave the terminal back and the shell has had it
        // since. Taking it again -- reinstalling the stop handler, re-entering
        // raw mode, re-announcing -- happens here, before this turn reads or
        // paints anything, and the band it drew is gone from a screen somebody
        // else has been writing to.
        super::resume(launch.tmux)?;
        // The handler that stopped this process wrote the abnormal restore, and
        // that sequence writes `1049l` whichever plane was on the screen
        // (`super::term::abnormal_restore`); the mode set `resume` has just
        // re-announced carries no `1049h`. So a session that was reviewing a
        // change on the approval plane is on the normal buffer now, and the
        // band's own record is the only thing that still says otherwise. Told
        // here, the frame below takes the plane again from scratch; untold, it
        // would repaint the approval screen onto the buffer the user was given
        // back -- or, if nothing on it had changed, paint nothing at all and
        // leave the session with neither a band nor a question on the screen.
        adopt_resume(shell, band, signals::take_plane_restored());
        // And the palette, which the damage above does not cover. A stop hands
        // the terminal back with the theme subscription turned off
        // (`super::term::abnormal_restore`'s `?2031l`), so for however long the
        // user's shell had it this session heard nothing -- and the one thing
        // they may have done in that time is switch their system theme. The
        // mode set `resume` just re-announced subscribes again, which covers
        // every change from **now** on; what it cannot do is say what was
        // missed, so the session asks. Armed rather than written here:
        // `collect_facts` reconciles state and the paint tick is what writes
        // (`Shell::resync_theme`).
        shell.resync_theme();
    }

    // Taken rather than left set, so that the *launch* measurement -- which
    // acts on the same flag -- cannot be answered by a resize this loop already
    // saw. The band is not re-solved here: a drag is a burst of these, and what
    // it starts is a deadline ([`super::render_request::RESIZE_DEBOUNCE`]).
    if signals::take_winch() {
        shell.render.mark_resize(now);
    }
    resolve_resize(shell, band, now, super::term::reported_window_size);
    // **The post-write check**, and this is the point it belongs at: the winch
    // taken a few lines above is the one that landed *inside* the last tick's
    // write, so a frame proven here is a frame no signal has invalidated since.
    // Before the drain it would promote a composition the terminal has already
    // reflowed away from.
    shell.reconcile_approval();

    Ok(Reconciled)
}

/// What a resume owes the band, given whether a handler really gave the plane
/// back.
///
/// **The provenance is the whole of this function.** `SIGCONT`'s handler sets
/// the resume flag for *any* continue (`super::signals`'s `flag_resumed`, and
/// its own `Held::stopped_before_the_session_began` says so): the `SIGTSTP`
/// this session handles, an uncatchable `SIGSTOP` that ran no handler at all,
/// and an operator's bare `kill -CONT` on a process that was never stopped.
/// Only the first of those wrote the abnormal restore, and only the abnormal
/// restore writes the `1049l` that gives the alternate screen back.
///
/// Re-entering raw mode and re-announcing the mode set on any of the three is
/// harmless, because both are idempotent. Taking the plane again is not:
/// `1049h` saves the normal buffer a second time -- over the save that is
/// holding the user's real screen -- and leaves the session two enters against
/// one leave, so the exit gives back a buffer that is not the one it took.
///
/// `plane_restored` is a parameter rather than a call to
/// `signals::take_plane_restored` for the reason every reading in this module is
/// one: "a continue nothing restored takes no plane back" is a claim about a
/// signal that cannot honestly be delivered inside a unit test.
///
/// **The shell's half is here too, rather than beside the call**, because it is
/// the same event: somebody else has had the terminal, so every row on it --
/// the band's and the document's alike -- is a claim this session can no longer
/// make. Written as one seam so a test can reach the whole of what a resume
/// does to this side without a signal, and so the damage cannot be raised by a
/// road that misses what it means to the rest of the session.
fn adopt_resume(shell: &mut Shell, band: &mut Band, plane_restored: bool) {
    if plane_restored {
        band.plane_given_back();
        // The stop handler wrote the abnormal restore, and with it the clear
        // of the terminal's program status record
        // (`super::term::ABNORMAL_RESTORE`): the next report is written
        // whatever it says, and a result the user already saw comes back as
        // idle (`program_status.zig:98-104`). **Only then**, as upstream
        // invalidates only around its own suspend (`main.zig:1050-1055@481104fd`):
        // a bare `kill -CONT`, or an uncatchable `SIGSTOP` and its `CONT`,
        // cleared nothing, and the record still says what it said. Owed to
        // this tick's frame, and written after it ([`commit_tick`]).
        shell.owe_program_status_resume();
        // And with it the terminal's own colours.
        shell.colours_given_back();
    }
    // Through the shell's own door rather than by asking for the reason
    // directly: a resume is not only a frame the band owes, it is the moment
    // this session stops being able to say what is on **any** row -- the
    // document's included -- and `external_damage` is where both halves of that
    // are recorded together.
    shell.external_damage();
    // And the `@` list's keys wait for the frame that repaints it, as fx's
    // do while the reset a resume asks for is pending (`requestTerminalReset`,
    // `app_lifecycle.zig:1210@481104fd`; `terminal_reset_pending`,
    // `input_completion_runtime.zig:805-806`).
    shell.file_picker_unseen();
}

/// Re-solves the band from the terminal's size, once the debounce is out.
///
/// `size` is a parameter rather than [`super::term::reported_window_size`] for
/// the reason every screen in this module is one: "a burst of winches costs one
/// resolve" is a claim about how often a question is asked, and a function that
/// asked the process's own terminal could only be tested by resizing the
/// developer's window.
///
/// **It is the *reported* size and never `term::window_size`.** That one
/// answers a terminal that will not say its size with the 24x80 a launch has to
/// start from, and a running session handed that number moves its band to rows
/// 22-24 of a screen that is nothing of the kind. Here a reading that says
/// nothing arrives as `(0, 0)` and `Shell::resize` refuses it.
///
/// The band's shadow is forgotten **here** rather than left to
/// `Reason::ExternalDamage`, because the two facts are not the same size: the
/// shadow has to be re-sized to the screen that now exists, and the geometry
/// the shell just adopted is the only thing that knows what that is. What is
/// asked for is one [`Reason::Resize`]; the whole repaint is the band's
/// `damaged` flag, which survives until a frame really lands.
fn resolve_resize(
    shell: &mut Shell,
    band: &mut Band,
    now: Instant,
    size: impl FnOnce() -> (u16, u16),
) {
    if !shell.render.take_resize(now) {
        return;
    }
    adopt_resize(shell, band, size);
}

/// The same, at the exit, **without waiting for the deadline**.
///
/// The one moment the debounce cannot be allowed to run: nothing is written
/// while a winch is outstanding ([`Shell::blind`]), the resolve is up to
/// [`super::render_request::RESIZE_DEBOUNCE`] away, and a user who drags a
/// window and then presses Ctrl-D lands inside that window. The exit is the
/// last moment the answer they were reading can reach the terminal at all --
/// this phase never repaints a document row -- so the signal is answered now.
///
/// It is not the debounce being broken. The debounce is there so that a drag
/// costs one re-solve rather than one per signal, and there is no drag left to
/// protect: one measurement, and then the session is over. An exit with nothing
/// outstanding measures nothing, so an ordinary shutdown is unchanged.
///
/// A screen that turns out to hold no band is still silent afterwards, and that
/// is the same trade the running session makes for the harder reason: an append
/// is a scroll, and what it pushes into native scrollback at coordinates that
/// mean nothing can never be taken back.
fn resolve_resize_on_exit(shell: &mut Shell, band: &mut Band, size: impl FnOnce() -> (u16, u16)) {
    if shell.render.force_resize() {
        adopt_resize(shell, band, size);
    }
    shell.waits_for_no_cursor();
}

/// Measures the screen and re-solves the band from it.
fn adopt_resize(shell: &mut Shell, band: &mut Band, size: impl FnOnce() -> (u16, u16)) {
    let (rows, cols) = size();
    let (left, primary) = (band.left(), !band.on_alternate());
    let resized = shell.resize(rows, cols);
    // `/stats`'s `debounced_resizes`: one burst, answered once, at a size that
    // is really new -- whether or not a band fits on it, because the screen
    // the session knows about changed either way.
    if !matches!(resized, Resize::Unchanged) {
        shell.metrics.debounced_resizes += 1;
    }
    match resized {
        // A terminal that changed size re-wrapped its own document by rules xfx
        // does not model, so every cell the shadow describes is a claim about a
        // screen that no longer exists.
        Resize::Repaint(geometry) => {
            band.invalidate(geometry.rows, geometry.cols);
            shell.damage_told();
            shell.screen_left(left, primary);
        }
        Resize::Unchanged if rows > 0 && cols > 0 => shell.screen_came_back(left, primary),
        Resize::Unchanged | Resize::TooSmall => {}
    }
}

/// Writes what this tick owes the screen: on the primary plane, the document's
/// rows and the band under them as one synchronized update
/// ([`commit_primary`]), after whatever a reset owes first.
///
/// A screen that refused one write is usually still there, so the reasons go
/// back and the next tick tries again -- but only until the run of failures has
/// lasted [`FRAME_BUDGET`]. Then the **first** error of the run is returned,
/// and it travels out through `hold` to `term::shutdown`: the terminal goes
/// back and the process exits with the error, rather than retrying invisibly
/// onto a screen nobody can see.
///
/// `now` is a parameter rather than an `Instant::now()` inside, for the same
/// reason [`super::render_request::RenderRequest::animation_due`]'s is: a
/// budget measured on the process's own clock could only be tested by sleeping
/// through it, and a test that sleeps for half a second is a test that is
/// either slow or flaky.
fn commit_frame(
    shell: &mut Shell,
    band: &mut Band,
    out: &mut impl Sink,
    failures: &mut FrameFailures,
    now: Instant,
    reconciled: Reconciled,
) -> io::Result<()> {
    commit_frame_led(
        shell,
        band,
        out,
        failures,
        now,
        &reconciled,
        &mut None,
        false,
    )
}

/// [`commit_frame`], with a program status report to ride the lead of the
/// primary plane's update after the title the band owes ([`commit_tick`]).
/// Taken out of `lead` by the update that carries it ([`commit_primary`]);
/// left there by a tick that wrote no such update. It borrows the token its
/// caller took: [`commit_tick`]'s two frames, the preview's and its card's,
/// are written against one reconcile, with no wait between them. With
/// `held`, the frame waits for a folder listing's rows ([`commit_or_hold`])
/// and only what is not the frame is written.
// The frame's lead and whether the frame is held are the tick's to say, and
// the rest is every commit's: a struct for two flags would be one more thing
// for the other callers to build.
#[allow(clippy::too_many_arguments)]
fn commit_frame_led(
    shell: &mut Shell,
    band: &mut Band,
    out: &mut impl Sink,
    failures: &mut FrameFailures,
    now: Instant,
    _reconciled: &Reconciled,
    lead: &mut Option<super::program_status::Report>,
    held: bool,
) -> io::Result<()> {
    // The window title the session wants now, handed to the band before any
    // frame below is built: the band writes it with whichever frame comes
    // next (`Band::retitle`) and only when it differs from the one the
    // terminal was last told, so this costs nothing on a frame where it did
    // not change.
    if let Some(title) = shell.take_title() {
        band.set_title(title);
    }
    // **The theme query, above every exit below.** It carries no coordinates
    // and moves no cell, so it means the same thing on the borrowed buffer and
    // on a screen no band fits on -- and those are exactly the two states a
    // session can sit in for minutes at a time. Written after either of the
    // returns below it would be a resync that lands when the question is
    // answered or the window is made big enough again, which is the moment it
    // stops being worth anything.
    if shell.take_theme_query() {
        let query = super::theme::MODE_QUERY.as_bytes();
        let checked = check_aside(
            query,
            super::check::Intent::Queries(&[super::check::QueryId::ThemeMode]),
            band.on_alternate(),
        );
        if let Err(emit) = checked.and_then(|()| out.emit(query)) {
            return aside_refused(shell, out, failures, now, emit, query, "theme query", |s| {
                s.restore_theme_query();
            });
        }
    }
    // Where the cursor is, for the document of a screen that changed size
    // ([`super::resized`]): above the exits for the reason the theme query is,
    // and disposed of as it is, but for a prefix, which is asked again.
    if !band.on_alternate()
        && shell.asks_where_the_cursor_is(now)
        && !ask_the_terminal(shell, out, failures, now)?
    {
        return Ok(());
    }
    // The terminal's own text and background, where the theme sets them, for
    // the same reasons in the same place: ahead of the frame that is painted
    // for them. Said before they are written, because a signal that lands
    // between the two has to give them back (`super::term::abnormal_restore`).
    if let Some((was, orders)) = shell.take_colour_orders() {
        let told = shell.coloured_terminal();
        let before = was.map(|colour| colour.is_some());
        super::term::recoloured([before[0] || told[0], before[1] || told[1]]);
        let bytes = super::theme::spelled_orders(&orders);
        let intent = super::check::Intent::Colours(&orders);
        let checked = check_aside(bytes.as_bytes(), intent, band.on_alternate());
        if let Err(emit) = checked.and_then(|()| out.emit(bytes.as_bytes())) {
            // It took none of them, so it shows what it showed.
            if !matches!(emit, Emit::Partial { .. }) {
                super::term::recoloured(before);
            }
            return aside_refused(
                shell,
                out,
                failures,
                now,
                emit,
                bytes.as_bytes(),
                "terminal colours",
                |shell| shell.restore_colour_orders(was),
            );
        }
        super::term::recoloured(told);
    }
    // `/resume`'s terminal reset is not written here: it is the first part of
    // the primary plane's update ([`commit_primary`]), ahead of the replay it
    // clears the screen for, as upstream's reset bytes follow its `?2026h`
    // (`render_engine/terminal_diff.zig:611-616`, `:1311-1327`). It makes a
    // handoff moot -- the screen and its scrollback are reset (`Band::wipe`),
    // so the resume notice and the turns the shell has already queued land
    // from row 1 of a terminal with nothing above it, as upstream's do after
    // its terminal reset (`fx-sessions-40x120-resumed`) -- so the handoff below
    // waits while one is owed, and is dropped when it lands
    // (`Shell::wiped`). Held, and retried, under exactly the rules of that
    // update: a question's plane is not this screen, a screen no band fits on
    // is addressed by nothing, and a refused update leaves it owed.
    // `/clear`, `/new` and `/reset`, and before everything else on the primary
    // plane: the document still on the screen goes into the terminal's own
    // scrollback and the screen is left blank (`Band::hand_off`), so the
    // welcome line the shell has already queued lands on row 1 and the band
    // floats under it. The shell has dropped the appends it owed against the
    // old screen, so nothing below can land under the document being handed
    // off -- **provided this runs first**, which is why it is above the barrier
    // that pays the primary plane before a question takes the other one.
    //
    // Held, not written, in two states. On the **alternate** plane the screen
    // being handed off is the one `1049h` saved, and it is not on the terminal
    // to scroll: the handoff waits for the plane to come back, as upstream's
    // does (`SessionScrollbackHandoffUnavailable`,
    // `app_session_runtime.zig:1784-1793`). On a screen **no band fits on** it
    // waits for the reason every other write below does: it addresses rows by
    // number, and a scroll cannot be taken back.
    //
    // Nothing is taken until the write lands (`Shell::handed_off`), so a
    // `Rejected` or `ZeroProgress` -- neither of which moved a byte -- leaves
    // it owed for the next tick under the existing budget, and the tick ends
    // here: the welcome must not be appended under the document it replaces.
    // `Partial` is fatal on the spot, like every other scroll.
    if !band.on_alternate() && !shell.blind() && shell.owes_handoff() && !shell.owes_wipe() {
        if let Err(emit) = band.hand_off(
            out,
            shell.document_rows(),
            shell.handoff_spacing(),
            &shell.geometry,
        ) {
            return match disposed(emit, failures, now) {
                Some(fatal) => Err(fatal),
                None => Ok(()),
            };
        }
        shell.handed_off();
    }
    // **A frame held for a folder listing's rows** ([`commit_or_hold`]) stops
    // here. What is above is not fx's frame: its theme query is written while
    // it collects facts (`collectThemeFacts`, `main.zig:2830-2843@481104fd`),
    // and its handoff is settled after the frame, held or not (`:3009`),
    // which itself writes nothing while one is pending
    // (`flushRequestedFrame`, `app_render_runtime.zig:925-927`). What is below
    // is: the document rows ride the frame (`commit_primary`), as fx's
    // scrollback rows ride its wire frame, and the other plane's frame is the
    // same `flushRequestedFrame` on the full transcript's requests (`:934`).
    // The title a primary frame would lead with goes out on its own, as fx's
    // title is (`syncTerminalTitleWith`, `app_session_runtime.zig:2965-2987`).
    // The bells are fx's frame's too (`flushNotifications` after the commit,
    // `app_render_runtime.zig:1059-1063`): [`commit_tick`] leaves them owed.
    if held {
        let primary = !band.on_alternate()
            && shell.screen_owner() == super::shell::ScreenOwner::Primary
            && !shell.blind();
        return if primary {
            write_title_alone(band, out, failures, now)
        } else {
            Ok(())
        };
    }
    // Whose screen it is, before anything is written onto it. A question the
    // band cannot show is reviewed on the terminal's other buffer, and both the
    // frames that live there and the one write that gives the plane back are
    // this function's -- nothing below may run while the terminal is on it.
    //
    // **Except what the primary plane already owed, which is paid before the
    // plane changes hands.** One tick takes a *batch* of events
    // ([`take_ui_events`]) and composes one frame afterwards, so the row a tool
    // call put in the document and the question that follows it are both
    // applied before anything is written -- and a frame routed straight to the
    // other buffer leaves that row owed ([`paint_alternate`]), which on this
    // surface means never: it lands only when the plane comes back, minutes
    // later, under an answer to a question whose tool call left no trace.
    // Splitting the two events across ticks hides it, which is what local
    // scheduling and one CI runner did while two faster ones did not.
    //
    // It is a **barrier rather than a delay**: what is owed is written and then
    // the plane is taken, in this same tick, so a question still costs an extra
    // write only when there was really something owed.
    //
    // **And what is owed is the whole primary plane, not only its rows.** An
    // append is a scroll: it moves the band up out from under the coordinates
    // the last frame put it at, and `1049h` saves the buffer it leaves --
    // document rows, and a hole where the band was. That is the screen the user
    // is handed back when the question is answered, and it is what run
    // 33260998206 (exact head 3c89ea2) showed on both arm64 runners: the saved
    // primary buffer held the prompt and three tool rows with nothing below
    // them. So the rows are paid, and then the band frame they moved.
    let taking_the_plane =
        !band.on_alternate() && shell.screen_owner() == super::shell::ScreenOwner::Alternate;
    // A card held behind a preview its frame has not shown is owed too: it
    // is paid whole before the plane changes hands, as it was before there
    // was a preview, rather than left under the question
    // (`Shell::give_up_preview`).
    if taking_the_plane && shell.previewing() {
        shell.give_up_preview();
    }
    if band.on_alternate() || taking_the_plane {
        // Not on a screen no band fits on: there, `blind` says the row numbers
        // are claims about a screen that may not exist, and an append is a
        // scroll that cannot be taken back. Those rows keep waiting for a
        // screen, exactly as they do without a question.
        //
        // And not when the plane owes nothing: a question that arrives on a
        // screen whose band is exactly where the last frame put it is still
        // entered in **one write**, which is what keeps the transition from
        // flickering. [`Band::owes_primary_frame`] is the second half of the
        // question because a refused band frame leaves the rows landed and the
        // band moved, and `owes_document` alone would call that tick square.
        if taking_the_plane
            && !shell.blind()
            && (shell.owes_wipe() || shell.owes_document() || band.owes_primary_frame())
        {
            // **The whole of what the primary plane is owed, in the order the
            // primary tick pays it**: the rows first, then the band the rows
            // scrolled out from under. Paying only the document leaves the
            // band where it no longer is, and `1049h` saves *that* -- a buffer
            // carrying the document and a hole where the band was, which is the
            // screen the user is handed back when the question is answered.
            //
            // The same two functions the ordinary tick below calls, not a
            // painter of this branch's own: a second one would be the copy that
            // forgot the invalidate, or the cursor, or the budget.
            if !commit_primary(shell, band, out, failures, now, lead)? {
                // The write was refused and counted, or the rows landed and
                // the band did not. The plane stays where it is either way:
                // the next tick offers what is still owed, in order, and what
                // `1049h` would save now is a screen this session cannot
                // describe.
                return Ok(());
            }
        }
        return paint_alternate(shell, band, out, failures, now);
    }
    // **And nothing at all on a screen no band fits on.** Every write below
    // addresses a row by number, out of a geometry that still describes the
    // screen the band was last solved for; the terminal has since reported one
    // it does not fit on, and a terminal answers a `CUP` past its last row by
    // clamping it -- silently. The frame would land on the bottom row on top of
    // itself, and the append is worse, because an append is a **scroll** and
    // what leaves the top of the screen is in the terminal's native scrollback
    // for good: there is no later frame that can take it back.
    //
    // Nothing is taken and nothing is begun, so nothing is dropped either. The
    // rows the document is owed stay owed and the reasons stay pending, and
    // both are answered by the frame `Shell::resize` asks for when the screen
    // can hold a band again -- which is also the only thing that clears this
    // ([`Shell::blind`]). The handoff above is held for the same reason.
    if shell.blind() {
        return Ok(());
    }
    // Before every write below, and before the appends themselves: a band that
    // has grown has taken rows the **document** is holding, and the frame under
    // it opens with `CUP(band_top,1)` + `ED`. Carried up first, those rows leave
    // the top of the screen into the terminal's own scrollback, where they are
    // still the user's; left where they are, they are erased by the very next
    // frame -- and this phase never repaints a document row, so they are gone.
    //
    // It has to be here rather than inside either writer, because either can be
    // the one that runs first: a turn that starts with nothing to append still
    // grows the band, and an append that follows one would otherwise place its
    // own row on top of the row the growth had not yet moved.
    //
    // A refused carry is owed again -- nothing is recorded until it lands
    // (`Band::carry_document`) -- and it counts against the same budget every
    // other refused write does.
    commit_primary(shell, band, out, failures, now, lead)?;
    Ok(())
}

/// [`commit_tick`], with what the terminal took added to `/stats`'s
/// `ansi_bytes` (`super::shell::Metrics`).
///
/// The session's one way to commit, so every byte the loop writes while the
/// session runs -- appends, the band, a clear, a theme query, the other plane
/// -- passes the one counter. Credited **before** a failure leaves, because the
/// prefix of a torn frame is on the terminal whatever became of the frame.
/// The exit's last frames (`shut_down`) are not counted: nothing can ask
/// `/stats` after them.
#[cfg(test)]
fn commit_counted(
    shell: &mut Shell,
    band: &mut Band,
    out: &mut impl Sink,
    failures: &mut FrameFailures,
    now: Instant,
    reconciled: Reconciled,
) -> io::Result<()> {
    commit_counted_held(shell, band, out, failures, now, reconciled, false)
}

/// [`commit_counted`], with the tick's frame `held` for a folder listing's
/// rows ([`commit_or_hold`]).
fn commit_counted_held(
    shell: &mut Shell,
    band: &mut Band,
    out: &mut impl Sink,
    failures: &mut FrameFailures,
    now: Instant,
    reconciled: Reconciled,
    held: bool,
) -> io::Result<()> {
    // The frame about to be painted is the `/model` column's redraw, which
    // asks for a catalog that failed again, as upstream's render path does
    // ([`Shell::settle_column`]); a tick that owes no frame asks nothing, and
    // neither does one whose frame is held. On the catalog's clock, which
    // counts sleep, not the frame's.
    if !held {
        let catalog_now = shell.catalog_now();
        shell.settle_column(catalog_now);
    }
    let mut counted = Counted::new(out);
    let committed = commit_tick(shell, band, &mut counted, failures, now, reconciled, held);
    shell.metrics.ansi_bytes += counted.delivered();
    committed
}

/// One tick's writes: the program status report ([`super::program_status`]),
/// the frame ([`commit_frame`]) and the bells ([`commit_bells`]).
///
/// **The report goes out between frames, where upstream's does**:
///
/// * **Ahead of the tick's frame**, on its own. Upstream's loop collects facts
///   first -- the worker tick that reports the status as it drains the
///   worker's events (`loopCollectFacts`, `src/main.zig:2983@481104fd`) -- and
///   commits the frame afterwards (`src/ui/event_loop.zig:80`, `:116-117`), so
///   a report lands between two frames, "like the notification bell"
///   (`writeProgramStatus`, `transcript/runtime.zig:10416-10429`). A title the
///   tick's own events asked for is the frame's, behind the report, as
///   upstream's turn sets its title after it reported `done`
///   (`osc/w02-done`).
/// * **After a title the band already owed when the tick began** -- the
///   launch's ([`launch_title`]), one an earlier frame did not land, or one a
///   stopped turn's end gave the session, which upstream sets on a pass
///   before the next prompt's `working` ([`Shell::take_leading_title`]) --
///   and that the tick's own events did not replace. Upstream writes a title the
///   moment it is set, so that one is on its wire before this tick's report:
///   the report rides the frame's lead, after the title and ahead of its
///   `?2026h` ([`commit_primary`]), so the band stays the title's only writer.
///   A title the tick's events asked for over it is the frame's, behind the
///   report, as above. The other plane and a screen no band fits on are no
///   frame to ride: there the report goes out on its own **ahead** of the
///   frame, as on any tick. Only a tick that held it for the lead and then
///   built no update at all writes it on its own after the frame.
/// * **After the frame a keystroke asked for**, when this session's own
///   input moved the status to work or to a question
///   ([`Shell::take_status_moved_by_input`]): upstream handles the keys after
///   it reports, so what they did is on that pass's frame and reported by the
///   next (`osc/w02-done`: the prompt's `Thinking`, then `working`). A stop
///   is not one, and a prompt the runtime has not started -- typed or not --
///   is reported on the tick whose frame first shows its `Thinking`, after
///   that frame, unless it was sent while a turn that started was still in
///   hand, a stopped one included: that one goes ahead of the frame that
///   shows its turn, as upstream's queued prompt does
///   (`p5-lifecycle-osc-stopnext`; [`Shell::take_status_moved_by_input`]
///   says why). The launch's report
///   is taken before the keys typed ahead of the session are read
///   ([`launch_title`]), so the first tick writes it, as above, whatever
///   those keys did.
/// * **After the frame of a resume.** Upstream repaints inside
///   `suspendToJobControl` and invalidates its reporter on the way out
///   (`defer`, `main.zig:1050-1055`), so the record the stop's restore
///   cleared is written by the tick after the repaint (`osc/s02-resumed`).
///   Here the invalidation the stop owes ([`Shell::owe_program_status_resume`])
///   is taken on the tick that paints the resume, and that tick writes no
///   report ahead of its frame: the report it owes, whatever it says by then,
///   follows the frame.
///
/// And on **every** tick, whatever the frame does: a report carries no
/// coordinates, so it means the same on the borrowed plane and on a screen
/// no band fits on -- two of the states a session waits on the user in.
fn commit_tick(
    shell: &mut Shell,
    band: &mut Band,
    out: &mut impl Sink,
    failures: &mut FrameFailures,
    now: Instant,
    reconciled: Reconciled,
    frame_held: bool,
) -> io::Result<()> {
    // A title a stopped turn's end gave the session is the band's before the
    // report is taken, so the report follows it ([`Shell::take_leading_title`]).
    if let Some(title) = shell.take_leading_title() {
        band.set_title(title);
    }
    let resumed = shell.take_program_status_resume();
    let keyed = shell.take_status_moved_by_input();
    let after_frame = resumed || keyed == super::shell::Keyed::AfterFrame;
    let held = !resumed && keyed == super::shell::Keyed::NotYet;
    // The launch's report is the first tick's whatever the keys typed ahead
    // of the session did ([`launch_title`]), and ahead of its frame.
    let launch = shell.owes_launch_status();
    let mut lead = None;
    if launch || (!after_frame && !held) {
        if let Some(report) = take_checked_status(shell, failures, now)? {
            let rides = band.title_owed().is_some()
                && !shell.owes_title()
                && !band.on_alternate()
                && shell.screen_owner() == super::shell::ScreenOwner::Primary
                && !shell.blind();
            if rides {
                lead = Some(report);
            } else {
                write_program_status(&report, out, failures, now)?;
            }
        }
    }
    // A held frame has no lead to ride: its title goes out on its own, ahead
    // of the report here as it would be ahead of it there.
    commit_frame_led(
        shell,
        band,
        out,
        failures,
        now,
        &reconciled,
        &mut lead,
        frame_held,
    )?;
    // The card a preview's frame just showed, in the frame after it and in
    // this tick, as fx builds its card's frame once its preview's frame has
    // committed (`Shell::take_preview_shown`). Nothing is read and no resize
    // is taken between the two: the loop reads and takes a resize only in
    // `collect_facts` and `read_burst`, ahead of this commit (`run`). The
    // facts this tick reconciled are the ones the card is written against.
    // A held frame lands no band, so it showed no preview.
    if shell.take_preview_shown() {
        commit_frame_led(
            shell,
            band,
            out,
            failures,
            now,
            &reconciled,
            &mut None,
            frame_held,
        )?;
    }
    if let Some(report) = lead {
        write_program_status(&report, out, failures, now)?;
    }
    if after_frame {
        if let Some(report) = take_checked_status(shell, failures, now)? {
            write_program_status(&report, out, failures, now)?;
        }
    }
    // A title held past this frame is the next tick's ([`Shell::tick_committed`]).
    shell.tick_committed();
    // The bells wait with a held frame and ring after the one that releases
    // it: fx flushes its notifications inside `flushRequestedFrame`, after
    // the frame is committed (`flushNotifications`,
    // `app_render_runtime.zig:1059-1063@481104fd`), so its hold holds them.
    if frame_held {
        return Ok(());
    }
    commit_bells(shell, out, failures, now)
}

/// The window title the band owes, on its own: a primary tick whose frame is
/// held for a folder listing's rows ([`commit_or_hold`]) still tells the
/// terminal, as fx tells it outside any frame. The band's own bytes
/// ([`Band::write_title_lead`]), through the output check like every other
/// vector ([`check_title`]); refused without a byte taken it stays owed, for
/// the next frame's lead; torn, the session ends.
fn write_title_alone(
    band: &mut Band,
    out: &mut impl Sink,
    failures: &mut FrameFailures,
    now: Instant,
) -> io::Result<()> {
    let Some(title) = band.title_owed().map(str::to_string) else {
        return Ok(());
    };
    let mut bytes = Vec::new();
    band.write_title_lead(&mut bytes);
    if let Err(emit) = check_title(&bytes, &title)
        .map_err(Emit::rejected)
        .and_then(|()| out.emit(&bytes))
    {
        return match disposed(emit, failures, now) {
            Some(fatal) => Err(fatal),
            None => Ok(()),
        };
    }
    band.title_landed();
    Ok(())
}

/// What a title on its own says it does: set this title, and nothing else --
/// no cell, no caret, no mode. Seeded as the reports are.
fn check_title(bytes: &[u8], title: &str) -> io::Result<()> {
    let plane = super::check::PlaneKind::Primary;
    super::check::preflight(
        &super::check::TerminalModel::seed_modes(1, 1, super::check::ModeSet::fresh(), 0, plane),
        bytes,
        &super::check::Declared::new(
            super::check::Intent::Title(title),
            super::check::Footprint::none(plane),
        ),
    )?;
    Ok(())
}

/// The report the session owes now, if it owes one, through the output check
/// like every other vector ([`check_program_status`]).
///
/// One the check refuses is **dropped** here, and one the terminal does not
/// take is dropped by its writer, as upstream's is: the reporter recorded it
/// as written before the write was tried (`program_status.zig:124-127@481104fd`)
/// and upstream only traces the failure (`transcript/runtime.zig:10422-10428`),
/// so the next report is the next change. A refusal still counts against the
/// frame budget.
fn take_checked_status(
    shell: &mut Shell,
    failures: &mut FrameFailures,
    now: Instant,
) -> io::Result<Option<super::program_status::Report>> {
    let Some(report) = shell.take_program_status() else {
        return Ok(None);
    };
    if let Err(refused) = check_program_status(&report) {
        return match disposed(Emit::rejected(refused), failures, now) {
            Some(fatal) => Err(fatal),
            None => Ok(None),
        };
    }
    Ok(Some(report))
}

/// A report on its own, between two frames. One the terminal did not take is
/// dropped ([`take_checked_status`]): a refusal counts against the frame
/// budget and a torn one ends the session, as every coordinate-free vector's
/// does; a landed one mends nothing, because a report is no proof the screen
/// is taking frames.
fn write_program_status(
    report: &super::program_status::Report,
    out: &mut impl Sink,
    failures: &mut FrameFailures,
    now: Instant,
) -> io::Result<()> {
    if let Err(emit) = out.emit(report.bytes.as_bytes()) {
        if let Some(fatal) = disposed(emit, failures, now) {
            return Err(fatal);
        }
    }
    Ok(())
}

/// What a report says it does: tell the terminal this, and nothing else -- no
/// cell, no caret, no mode. Seeded as the bells are, for their reason.
fn check_program_status(report: &super::program_status::Report) -> io::Result<()> {
    let plane = super::check::PlaneKind::Primary;
    super::check::preflight(
        &super::check::TerminalModel::seed_modes(1, 1, super::check::ModeSet::fresh(), 0, plane),
        report.bytes.as_bytes(),
        &super::check::Declared::new(
            super::check::Intent::ProgramStatus(report.state),
            super::check::Footprint::none(plane),
        ),
    )?;
    Ok(())
}

/// `/sound`'s terminal bells, **after** everything else this tick wrote.
///
/// After, because a turn's bell is owed once its answer has been presented
/// ([`super::sound`]) and the last rows of that answer are in this tick's
/// appends: the bell rings with the end of the answer on the screen rather
/// than a frame before it. And after **every** way out of [`commit_frame`],
/// because a bell carries no coordinates: it means the same on the borrowed
/// plane, on a screen no band fits on, and after a frame the terminal refused
/// -- the three states a session can wait in while it waits on the user, which
/// is when a question's bell is for. Except a frame held for a folder
/// listing's rows: the bells wait for the frame that releases it
/// ([`commit_tick`]), as fx's wait inside its held `flushRequestedFrame`.
///
/// Through the output check like every other vector ([`check_bells`]), and
/// disposed of as the theme query is: refused without a byte taken, the bells
/// are owed again; torn, the session ends; landed, they mend nothing, because
/// a bell is no proof the screen is taking frames.
fn commit_bells(
    shell: &mut Shell,
    out: &mut impl Sink,
    failures: &mut FrameFailures,
    now: Instant,
) -> io::Result<()> {
    let rings = shell.take_bells();
    if rings == 0 {
        return Ok(());
    }
    let bells = vec![BEL; usize::from(rings)];
    if let Err(emit) = check_bells(&bells, rings)
        .map_err(Emit::rejected)
        .and_then(|()| out.emit(&bells))
    {
        let rearm = matches!(emit, Emit::Rejected(_) | Emit::ZeroProgress(_));
        return match disposed(emit, failures, now) {
            Some(fatal) => Err(fatal),
            None => {
                if rearm {
                    shell.restore_bells(rings);
                }
                Ok(())
            }
        };
    }
    Ok(())
}

/// The terminal bell (upstream's `writeNotificationBell`,
/// `src/ui/transcript/runtime.zig:10152-10163`: the one byte, on its own).
const BEL: u8 = 0x07;

/// What `/sound`'s bells say they do: ring, `rings` times, and nothing else.
///
/// Seeded as the theme query is, one cell and no footprint, and for the same
/// reason: a vector that moved a cell or the caret is refused by the emptiness
/// check whatever size the model is, and a bell that did either would be a
/// bell that also did something else.
fn check_bells(bytes: &[u8], rings: u16) -> io::Result<()> {
    let plane = super::check::PlaneKind::Primary;
    super::check::preflight(
        &super::check::TerminalModel::seed_modes(1, 1, super::check::ModeSet::fresh(), 0, plane),
        bytes,
        &super::check::Declared::new(
            super::check::Intent::Bell { rings },
            super::check::Footprint::none(plane),
        ),
    )?;
    Ok(())
}

/// A vector ahead of the frame that moves no cell, no caret and no mode -- the
/// theme query, the terminal's own colours -- against `intent`, which is the
/// whole of what it does.
///
/// The screen is one cell because a vector with no footprint needs no more: one
/// that moved a cell is refused by the emptiness check whatever size the model
/// is, which is the same argument [`super::probe`]'s launch queries make.
///
/// **The plane is the one the terminal is really on, and nothing here proves
/// that.** These intents license no row on *either* buffer and hold the caret
/// to the one the seed had, so bytes that touch neither are accepted against
/// either seed; it is passed because it is the true statement about where they
/// land, not because a wrong one would be caught
/// (`a_theme_query_is_accepted_on_either_plane_and_moves_no_cell_on_either`).
fn check_aside(
    bytes: &[u8],
    intent: super::check::Intent<'_>,
    on_alternate: bool,
) -> Result<(), Emit> {
    let plane = if on_alternate {
        super::check::PlaneKind::Alternate
    } else {
        super::check::PlaneKind::Primary
    };
    super::check::preflight(
        &super::check::TerminalModel::seed_modes(1, 1, super::check::ModeSet::fresh(), 0, plane),
        bytes,
        &super::check::Declared::new(intent, super::check::Footprint::none(plane)),
    )
    .map(|_| ())
    .map_err(Emit::rejected)
}

/// What becomes of such a vector the terminal did not take whole.
///
/// The same disposal `/clear` gets, for the same reasons. `Rejected` and
/// `ZeroProgress` moved no byte, so what it said is handed back (`owed`) and
/// offered again next tick under the existing budget. A prefix said nothing
/// either, and moved no cell: the cleanup's `CAN` ends the sequence it left
/// open, and the whole vector goes once more in this same call
/// ([`recover_tear`]). The cleanup shows the caret too, so a frame is owed.
///
/// **And one that lands does not mend the budget.** A frame is what proves the
/// screen is taking bytes; a few bytes with no cells behind them are not, and
/// calling `succeeded` for them would let a session that has refused every
/// frame for `FRAME_BUDGET` reset the run each time one happened to slip
/// through.
#[allow(clippy::too_many_arguments)]
fn aside_refused(
    shell: &mut Shell,
    out: &mut impl Sink,
    failures: &mut FrameFailures,
    now: Instant,
    emit: Emit,
    bytes: &[u8],
    what: &'static str,
    owed: impl FnOnce(&mut Shell),
) -> io::Result<()> {
    if matches!(emit, Emit::Partial { .. }) {
        shell.render.request(Reason::Footer);
        return recover_tear(emit, failures, now, what, || {
            write_cleanup(out)?;
            out.emit(bytes)
        });
    }
    match disposed(emit, failures, now) {
        Some(fatal) => Err(fatal),
        None => {
            owed(shell);
            Ok(())
        }
    }
}

/// Writes the question the shell has just said is asked
/// ([`super::resized::QUERY`]). `Ok(false)` when it did not reach the terminal
/// whole.
fn ask_the_terminal(
    shell: &mut Shell,
    out: &mut impl Sink,
    failures: &mut FrameFailures,
    now: Instant,
) -> io::Result<bool> {
    let query = super::resized::QUERY.as_bytes();
    let asked = check_cursor_query(query).map_err(Emit::rejected);
    let Err(emit) = asked.and_then(|()| out.emit(query)) else {
        return Ok(true);
    };
    shell.cursor_query_refused();
    if matches!(emit, Emit::Partial { .. }) {
        let cleaned = recover_tear(emit, failures, now, "cursor query", || write_cleanup(out));
        return cleaned.map(|()| false);
    }
    disposed(emit, failures, now).map_or(Ok(false), Err)
}

/// [`check_theme_query`], for the question where the cursor is.
fn check_cursor_query(bytes: &[u8]) -> io::Result<()> {
    let plane = super::check::PlaneKind::Primary;
    super::check::preflight(
        &super::check::TerminalModel::seed_modes(1, 1, super::check::ModeSet::fresh(), 0, plane),
        bytes,
        &super::check::Declared::new(
            super::check::Intent::Queries(&[
                super::check::QueryId::ScreenSize,
                super::check::QueryId::CursorPosition,
            ]),
            super::check::Footprint::none(plane),
        ),
    )?;
    Ok(())
}

/// The band's own frame on the **primary** plane: the rows the session wants
/// under the document, and nothing else.
///
/// `Ok(true)` when the screen has what the band owes it -- including when
/// nothing asked for a frame, which is a screen that already had one --  and
/// `Ok(false)` when the write was refused and counted.
///
/// A function of its own because [`commit_primary`] writes the band alone
/// through it on every tick that owes the document nothing, which is most of
/// them: the activity row's clock, a keystroke, a caret move. A tick that owes
/// the document rows writes the band inside the same update as those rows,
/// through the same three steps ([`prepare_band`], [`landed_band`],
/// [`failed_band`]) -- so neither road can be the copy that forgot the
/// invalidate, the cursor or the budget.
fn commit_band(
    shell: &mut Shell,
    band: &mut Band,
    out: &mut impl Sink,
    failures: &mut FrameFailures,
    now: Instant,
) -> io::Result<bool> {
    let ready = match prepare_band(shell, band, failures, now, false)? {
        Prepared::Nothing => return Ok(true),
        Prepared::Refused => return Ok(false),
        Prepared::Ready(ready) => ready,
    };
    if ready.built == Built::Frame {
        if let Err(emit) = out.emit(band.frame_bytes()) {
            return failed_band(shell, band, out, failures, now, ready, emit);
        }
        band.frame_landed_primary(&shell.geometry, ready.cursor);
    }
    landed_band(shell, failures, &ready);
    Ok(true)
}

/// A band frame that has been built and not yet written, and everything the
/// write's outcome is settled with.
struct BandAttempt {
    /// The reasons the frame was owed, handed back if it does not land.
    attempt: super::render_request::Attempt,
    /// Whether it is a whole repaint after external damage -- read before the
    /// attempt could be handed back, because the tick that lands it is the one
    /// `/stats` counts.
    damaged: bool,
    /// How many rows of the footer it writes ([`Band::footer_rows`]).
    footer: u64,
    /// The rows and caret it was built from, which are what a recovery from a
    /// tear rebuilds ([`Band::recover_primary`]).
    rows: Vec<String>,
    cursor: (u16, u16),
    built: Built,
}

/// What [`prepare_band`] came to.
enum Prepared {
    /// Nothing asked for a frame: the screen already has the band.
    Nothing,
    /// The builder's own check refused the frame, and that has been counted.
    Refused,
    /// A frame, or the finding that the screen already holds it.
    Ready(BandAttempt),
}

/// The band's frame up to its write: the attempt taken, a damaged screen
/// forgotten, the rows bound, the frame built and checked
/// ([`Band::build_frame`]).
///
/// `opened` is an update the document's growth has already begun
/// ([`commit_primary`]), whose `?2026h` the frame leaves out.
///
/// `Err` is the session's last error: a refusal that found the frame budget
/// already spent.
fn prepare_band(
    shell: &mut Shell,
    band: &mut Band,
    failures: &mut FrameFailures,
    now: Instant,
    opened: bool,
) -> io::Result<Prepared> {
    let Some(attempt) = shell.render.begin() else {
        return Ok(Prepared::Nothing);
    };
    // Read before the attempt can be handed back: a refused frame restores it,
    // and the tick that lands it is the one `/stats` counts.
    let damaged = attempt.damaged();
    // The matrix row for a terminal that takes part of a frame and then stops.
    // Armed here, where the first frame of the session is about to be built,
    // and performed by the sink against the real descriptor -- on the vector
    // that carries this frame, whatever else that update carries.
    #[cfg(feature = "fault-injection")]
    super::fault::arm_partial_frame();
    if attempt.damaged() {
        // Something that is not this band wrote on the screen -- a resume that
        // handed the terminal to the shell and took it back, a `/clear` that
        // erased it, a Ctrl-L asking for exactly this. The shadow is a claim
        // about what is on those rows and that claim is now false about all of
        // them, so the frame below is a whole one rather than a difference from
        // a screen that no longer exists.
        band.invalidate(shell.geometry.rows, shell.geometry.cols);
        // And a readiness receipt is the same kind of claim about the same
        // rows.
        shell.invalidate_approval();
        // The band has been told, so its own `damaged` is the fact from here
        // on and the shell's record of an untold one is spent
        // ([`super::shell::Shell::damage_told`]).
        shell.damage_told();
    } else if failures.pending_recovery {
        // A tick right behind a recovered tear, on a shadow that is already
        // correct: nothing about the rows is unknown the way damage leaves
        // them, so `invalidate` would only discard what recovery just
        // rebuilt. `force_redraw` asks for less -- a real write next, not a
        // trusted `Commit::NoChange` -- which is exactly the one thing this
        // tick still owes.
        band.force_redraw(&shell.geometry);
    }
    // Bound **once**, and before the intent: the rows are what is about to be
    // written, and a second `band_rows()` call after the composition would be a
    // second reading of a shell the first one may have changed.
    let rows = shell.band_rows();
    let cursor = shell.cursor();
    shell.intend_approval();
    match band.build_frame(&rows, &shell.geometry, cursor, opened) {
        Ok(built) => Ok(Prepared::Ready(BandAttempt {
            attempt,
            damaged,
            footer: band.footer_rows(),
            rows,
            cursor,
            built,
        })),
        // A builder does no I/O, so this is a refusal and nothing reached the
        // screen.
        Err(emit) => {
            shell.approval_write_failed();
            shell.render.restore(attempt);
            match disposed(emit, failures, now) {
                Some(fatal) => Err(fatal),
                None => Ok(Prepared::Refused),
            }
        }
    }
}

/// What a band frame that **landed** settles: the receipt, `/stats`, and the
/// budget. The band's own record is the caller's to adopt first
/// ([`Band::frame_landed_primary`]) -- a frame the screen already held has none
/// to adopt.
fn landed_band(shell: &mut Shell, failures: &mut FrameFailures, ready: &BandAttempt) {
    // A frame that wrote nothing is a frame the screen already had, so the
    // budget is whole for the same reason a delivered one leaves it whole --
    // and the two are told apart here, because a zero-byte repaint may keep a
    // receipt and may never mint one
    // ([`super::approval_readiness::Readiness::landed`]).
    shell.approval_landed(match ready.built {
        Built::Frame => Outcome::Painted,
        Built::Unchanged => Outcome::Unchanged,
    });
    // And the `@` list's arrows scroll the rows this frame showed it in.
    shell.file_picker_landed();
    // The screen the next preview is measured against, and a submitted
    // card's preview that has been on it for its frame: the card is the next
    // frame's to write (`Shell::band_landed`).
    shell.band_landed();
    // `/stats`'s `redraws`: a whole repaint that **landed**. A damaged attempt
    // that was refused is restored and counted by the tick that finally lands
    // it, so a screen that refused three times is still one repaint.
    if ready.damaged {
        shell.metrics.redraws += 1;
    }
    if ready.built == Built::Frame {
        shell.metrics.footer_updates += ready.footer;
    }
    // Only a frame that actually went out re-verifies the screen. An unchanged
    // frame wrote nothing -- on an ordinary tick that is fine, the screen
    // already held this, but on the tick `pending_recovery` forced
    // (`force_redraw` above) it would mean reading a diff against an
    // already-correct shadow as if it were proof the terminal is still there,
    // which is exactly the bug a recovered tear's budget must not have. That
    // is scoped to a recovery actually pending: an ordinary unchanged tick,
    // with no recovery owed, still resets the budget exactly as it did before
    // that gate existed -- `built == Frame` alone would swallow that reset too.
    if ready.built == Built::Frame || !failures.pending_recovery {
        failures.succeeded();
    }
}

/// What a band frame whose write **failed** settles, and the recovery a torn
/// one is owed.
///
/// `emit` is the failure of the vector the frame was written in -- the band's
/// own, or an update that carried the document's rows ahead of it, whose rows
/// the caller has established did land whole. Its count is the vector's, which
/// is what the session reports and what the terminal was handed.
fn failed_band(
    shell: &mut Shell,
    band: &mut Band,
    out: &mut impl Sink,
    failures: &mut FrameFailures,
    now: Instant,
    ready: BandAttempt,
    emit: Emit,
) -> io::Result<bool> {
    // A refused write may have left half a frame on the screen.
    shell.approval_write_failed();
    shell.render.restore(ready.attempt);
    if !matches!(emit, Emit::Partial { .. }) {
        return match disposed(emit, failures, now) {
            Some(fatal) => Err(fatal),
            None => Ok(false),
        };
    }
    // A torn primary-band frame: a fixed cleanup vector, then the same frame
    // rebuilt from an erased shadow, in this same call
    // (`Band::recover_primary`), under the policy every recoverable tear
    // shares ([`recover_tear`]). Recovered, the screen holds a whole, correct
    // band again, but this tick still reports `false` -- no `approval_landed`,
    // no `succeeded` -- so readiness and the budget are restored only by a
    // later frame this loop verifies on its own account. `pending_recovery` is
    // what that later frame reads ([`prepare_band`], on the next call) to make
    // sure it really is one.
    let (rows, cursor) = (ready.rows, ready.cursor);
    recover_tear(emit, failures, now, "primary-band frame", || {
        band.recover_primary(out, &rows, &shell.geometry, cursor)
            .map(|_| ())
    })
    .map(|()| false)
}

/// The parts of one synchronized update, collected as each part's emitter
/// writes them, for the one write that sends them all ([`commit_primary`]).
///
/// It takes every part it is offered, which is the one thing a screen must
/// never be assumed to do (`super::deliver`'s infallible `Vec` sink is test-only
/// for exactly that reason) -- and it is not a screen. Nothing in it reaches the
/// terminal until the whole is written through the real sink, once, and every
/// record the parts' emitters adopted as they were collected is given back if
/// that write does not land ([`Band::restore_document`],
/// [`Shell::unstage_document`]). Each part is checked by its own emitter before
/// it is offered here, exactly as it was when it went straight out.
struct Assembly(Vec<u8>);

impl Sink for Assembly {
    fn emit(&mut self, bytes: &[u8]) -> Result<(), Emit> {
        self.0.extend_from_slice(bytes);
        Ok(())
    }
}

/// The fixed vector a torn update is followed by when nothing can be rebuilt
/// in its place: the update closed, the link and the pen reset, autowrap off
/// and the caret shown -- [`super::check::RECOVERY_CLEANUP`], through the one
/// check that licenses it.
fn write_cleanup(out: &mut impl Sink) -> Result<(), Emit> {
    super::check::preflight_recovery_cleanup(super::check::RECOVERY_CLEANUP.as_bytes())
        .map_err(Emit::rejected)?;
    out.emit(super::check::RECOVERY_CLEANUP.as_bytes())
}

/// Whether this tick owes the document anything that writes: a resume's
/// reset, the rows a screen of another size had, a recolour, a collapse, a row
/// with more to say, rows a grown band must carry off, or an operation the
/// transcript has queued. Asked before an update is assembled,
/// so a tick that owes none of them -- most ticks -- saves nothing and writes
/// the band alone.
fn owes_document_write(shell: &Shell, band: &Band) -> bool {
    shell.owes_wipe()
        || shell.owes_again()
        || shell.owes_retint()
        || shell.owes_collapse()
        || !shell.owes_reword().is_empty()
        || shell.owes_document()
        || band.owes_carry(&shell.geometry)
}

/// The primary plane's frame: what the document is owed and the band under it,
/// in **one synchronized update and one write**.
///
/// Upstream composes a frame as `?2026h ?25l`, the movement bytes -- the
/// document's growth, the scroll that feeds native scrollback -- the band's
/// clears and difference, the caret's `CUP`, `?2026l`, and `?25h` only for a
/// visible caret (`composeWireFrame`, `render_engine/terminal_diff.zig:604-645`),
/// and writes it in one call (`:463`). Every append here used to be a vector of
/// its own ahead of the band's frame, outside any update, so a terminal could
/// present an answer's new row with the band a row above where it belongs
/// (`.prd/tui-phase4/receipts/t4/`). Now the document's writers
/// ([`commit_document`]) write into an [`Assembly`] behind `?2026h ?25l`, the
/// band's frame is built as the rest of that update ([`Band::build_frame`]),
/// and the whole goes out once.
///
/// **The linefeeds inside the update still feed native scrollback.** A
/// terminal that honours `?2026` defers presenting, not applying: tmux 3.7b,
/// libghostty-vt (`renderer/generic.zig:1176-1180`) and upstream's own emulator
/// (`core/terminal/engine.zig:560-596`) all scroll the rows into history in
/// order (`.prd/tui-phase4/receipts/t4/`, `t8/`).
///
/// **Nothing is recorded until the one write lands.** Each writer adopts what
/// it wrote as it is staged -- the next one is planned against the screen it
/// leaves -- and the session's and the band's records of the document are
/// saved first ([`Shell::stage_document`], [`Band::save_document`]) and given
/// back if the write does not land. What happens then is decided by how much
/// of the vector the terminal took, as upstream decides it
/// (`acceptedFrameWrite`, `terminal_diff.zig:768-799`):
///
/// * **None of it** -- refused, or a descriptor that took nothing: every
///   record goes back, the rows and the band are owed again, and the budget
///   counts the failure as it counts any refused write.
/// * **Only the opener** (`?2026h ?25l`): no cell moved. The records go back,
///   the cleanup vector closes the update, and the tick is a recovered tear
///   that the next frame must prove ([`recover_tear`]).
/// * **Part of the recolour that leads it** ([`commit_recolour`]), with no
///   reset ahead of it: it scrolls nothing and addresses every cell it writes,
///   and every one is a cell this session wrote. The records go back, and the
///   cleanup vector and the same recolour go out in this same call. The rows
///   behind it never left and are owed as they were.
/// * **Part of the document**: rows may be in scrollback that nothing can take
///   back, which no vector this session could write is known to finish. The
///   cleanup vector closes the update, and the session ends -- upstream's
///   `DocumentAppendInterrupted` (`terminal_diff.zig:648-689`), and what a
///   torn append always was here.
/// * **The document and part of the band**: the rows are the terminal's and
///   are kept, and the band is a torn band frame, recovered as one always was
///   ([`failed_band`]).
///
/// **A program status report can ride the lead**, after the title and ahead
/// of the opener: `status` is one the tick holds for a title the band already
/// owed when it began ([`commit_tick`]). It is taken only by an update whose
/// lead writes that title, and it shares the update's fate, as a write of its
/// own shares upstream's: dropped when the update is refused, lost or kept
/// with the title when a tear lands in the lead -- the cleanup vector opens
/// with `CAN`, which ends a string the tear left open
/// ([`super::check::RECOVERY_CLEANUP`]) -- and landed when the opener did. A
/// tick whose update writes no title leaves it for a write of its own. It
/// moves nothing a tear is measured by: the matrix's points are offsets past
/// the opener ([`super::fault::mark_update`]).
///
/// `Ok(true)` when the document and the band both landed.
fn commit_primary(
    shell: &mut Shell,
    band: &mut Band,
    out: &mut impl Sink,
    failures: &mut FrameFailures,
    now: Instant,
    status: &mut Option<super::program_status::Report>,
) -> io::Result<bool> {
    // A report rides only a lead that writes a title, so a tick that owes the
    // document nothing still writes one update when it carries one -- the
    // band's frame built `opened`, behind the title and the report.
    let rides = status.is_some() && band.title_owed().is_some();
    if !owes_document_write(shell, band) && !rides {
        return commit_band(shell, band, out, failures, now);
    }
    let staged = shell.stage_document();
    band.save_document();
    let again = shell.owes_again();
    let mut assembly = Assembly(Vec::new());
    assembly.0.extend_from_slice(BEGIN_FRAME.as_bytes());
    // A resume's terminal reset, first in the update and ahead of the replay,
    // as upstream's reset bytes are the first movement after its `?2026h`
    // (`appendFrameReset`, `render_engine/terminal_diff.zig:1311-1327`, written
    // after the opener for any reset but `RIS`, `:611-616`). The handoff a
    // reset owes is held while one is owed (`commit_frame`): the wipe takes
    // the old screen and its scrollback with it.
    if shell.owes_wipe() {
        if let Err(emit) = band.wipe(&mut assembly, &shell.geometry) {
            // A builder's refusal: nothing was written, and the reset is owed.
            shell.unstage_document(staged);
            band.restore_document();
            return match disposed(emit, failures, now) {
                Some(fatal) => Err(fatal),
                None => Ok(false),
            };
        }
        shell.wiped();
    }
    // The document on a screen that changed size, which is blanked for it: what
    // was on the old one, at this width, so that no row of that one stays.
    if shell.owes_again() {
        if let Err(emit) = lay_document_again(shell, band, &mut assembly) {
            shell.unstage_document(staged);
            band.restore_document();
            return match disposed(emit, failures, now) {
                Some(fatal) => Err(fatal),
                None => Ok(false),
            };
        }
    }
    let wiped = assembly.0.len() > BEGIN_FRAME.len();
    let mut recoloured = assembly.0.len();
    let staging = commit_recolour(shell, band, &mut assembly, failures, now).and_then(|paid| {
        recoloured = assembly.0.len();
        Ok(paid && commit_document(shell, band, &mut assembly, failures, now)?)
    });
    let paid = match staging {
        Ok(paid) => paid,
        Err(fatal) => {
            // The session is leaving on a refusal the budget had no room for,
            // and nothing staged was written.
            shell.unstage_document(staged);
            band.restore_document();
            return Err(fatal);
        }
    };
    if assembly.0.len() == BEGIN_FRAME.len() && !rides {
        // Nothing that writes: an operation that was a state change, a debt
        // with nothing knowable to pay. Those are settled, and the band goes
        // out as it always does.
        shell.settle_document();
        band.forget_saved();
        if !paid {
            return Ok(false);
        }
        return commit_band(shell, band, out, failures, now);
    }
    // The band, as the rest of this update -- unless a document write was
    // refused, which ends the tick there as it always has: the rows that were
    // staged before it go out, and the band waits for the next tick.
    //
    // `settled` is what the tick reports once the update lands: a band nothing
    // asked to repaint is a band the screen already has, and a refused one is
    // owed.
    let (ready, settled) = if paid {
        match prepare_band(shell, band, failures, now, true) {
            Ok(Prepared::Ready(ready)) => (Some(ready), true),
            Ok(Prepared::Nothing) => (None, true),
            Ok(Prepared::Refused) => (None, false),
            Err(fatal) => {
                shell.unstage_document(staged);
                band.restore_document();
                return Err(fatal);
            }
        }
    } else {
        (None, false)
    };
    let framed = matches!(&ready, Some(ready) if ready.built == Built::Frame);
    if !framed && assembly.0.len() == BEGIN_FRAME.len() {
        // A report held for a title, on a tick with neither rows nor a band
        // frame to write: no update at all, and the report goes out on its
        // own ([`commit_tick`]).
        shell.settle_document();
        band.forget_saved();
        if let Some(ready) = &ready {
            landed_band(shell, failures, ready);
        }
        return Ok(settled);
    }
    // The window title, when this frame owes one, **ahead of** the update:
    // upstream's title is a write of its own between two frames
    // (`syncTerminalTitleWith`, `app_session_runtime.zig:3608-3629`), and the
    // band built this frame `opened`, so it carries none. Only with the band's
    // frame, whose landing is what records the title as told. Then the report
    // that rides the lead, when the tick holds one for this title.
    let mut vector = Vec::with_capacity(assembly.0.len() + band.frame_bytes().len() + 64);
    let mut reported = None;
    if framed {
        band.write_title_lead(&mut vector);
        if rides && !vector.is_empty() {
            if let Some(report) = status.take() {
                reported = Some((vector.len(), report.state));
                vector.extend_from_slice(report.bytes.as_bytes());
            }
        }
    }
    let lead = vector.len();
    let opener = lead + BEGIN_FRAME.len();
    vector.extend_from_slice(&assembly.0);
    let document_end = vector.len();
    let closer = if framed {
        vector.extend_from_slice(band.frame_bytes());
        vector.len() - END_FRAME.len()
    } else {
        let closer = vector.len();
        // No band frame in this update: the caret is shown again only where a
        // frame left it and nothing has moved it since -- a recolour puts it
        // back, a scroll does not, and the frame that still owes the `CUP` is
        // what shows it.
        vector.extend_from_slice(if band.owes_primary_frame() {
            END_FRAME_HIDDEN.as_bytes()
        } else {
            END_FRAME.as_bytes()
        });
        closer
    };
    let cursor_visible = framed || !band.owes_primary_frame();
    // The matrix rows for a terminal that takes part of an update: where in
    // it the armed tear lands is said here, the one place that knows where
    // the rows end and the band begins.
    #[cfg(feature = "fault-injection")]
    super::fault::mark_update(opener, document_end, vector.len());
    let written = super::check::preflight_update(
        &super::check::TerminalModel::seed_foreign(shell.geometry.rows, shell.geometry.cols, None),
        &vector,
        super::check::Update {
            lead,
            title: band.title_owed().filter(|_| lead > 0),
            status: reported,
            opener,
            closer,
            cursor_visible,
        },
    )
    .map_err(Emit::rejected)
    .and_then(|()| out.emit(&vector));
    match written {
        Ok(()) => {
            shell.settle_document();
            band.forget_saved();
            if let Some(ready) = ready {
                if framed {
                    band.frame_landed_primary(&shell.geometry, ready.cursor);
                }
                landed_band(shell, failures, &ready);
            }
            if again && shell.asks_what_it_was_on() {
                ask_the_terminal(shell, out, failures, now)?;
            }
            Ok(settled)
        }
        // The document landed whole and the band did not.
        Err(emit @ Emit::Partial { delivered, .. }) if delivered >= document_end => {
            shell.settle_document();
            band.forget_saved();
            match ready {
                Some(ready) => failed_band(shell, band, out, failures, now, ready, emit),
                // Only the update's closer was torn: the cleanup vector closes
                // it, and the next frame proves the screen.
                None => recover_tear(emit, failures, now, "document update", || {
                    write_cleanup(out)
                })
                .map(|()| false),
            }
        }
        Err(emit) => {
            shell.unstage_document(staged);
            band.restore_document();
            if let Some(ready) = ready {
                shell.approval_write_failed();
                shell.render.restore(ready.attempt);
            }
            match emit {
                // The title ahead of the update -- and the report riding
                // with it -- and the opener, and nothing after them: no cell
                // moved.
                Emit::Partial { delivered, .. } if delivered <= opener => {
                    recover_tear(emit, failures, now, "document update", || {
                        write_cleanup(out)
                    })
                    .map(|()| false)
                }
                Emit::Partial { delivered, .. } if !wiped && delivered <= lead + recoloured => {
                    shell.render.request(Reason::Transcript);
                    recover_tear(emit, failures, now, "recolour", || {
                        write_cleanup(out)?;
                        let replayed = band.retint_document(out, &shell.geometry)?;
                        if matches!(replayed, Retint::Settled(_)) {
                            shell.retint_paid();
                        }
                        Ok(())
                    })
                    .map(|()| false)
                }
                Emit::Partial { .. } => {
                    // Best effort: the update must not be left open on a
                    // terminal the session is about to give back, and the
                    // error that ends the session is the tear, whatever
                    // became of this. If the terminal refuses it too, the
                    // exit's restore closes the update (`term::RESTORE`).
                    let _ = write_cleanup(out);
                    Err(disposed(emit, failures, now).unwrap_or_else(|| {
                        io::Error::other("a torn document update was not reported as fatal")
                    }))
                }
                refused => match disposed(refused, failures, now) {
                    Some(fatal) => Err(fatal),
                    None => Ok(false),
                },
            }
        }
    }
}

/// What a torn repaint whose whole content is still in hand costs: the one
/// policy both recoverable tears -- the primary band's frame ([`commit_band`])
/// and a repaint of the alternate plane the session already owns
/// ([`paint_alternate`]) -- are under, written once so the two cannot drift.
///
/// `torn` is the `Emit::Partial` the repaint ended in, and `recover` is the
/// caller's one attempt: a fixed cleanup vector and the same repaint rebuilt,
/// in this same call. `what` names the repaint in the message a failed
/// recovery leaves with.
///
/// * **Spent on the original failure exactly as a refused write is**
///   (`failures.record`, never `succeeded`), so a screen that keeps tearing
///   still runs the budget out even though each individual tear is recovered.
/// * **A tear found already past the budget ends the session on its own
///   error**, not the run's possibly different, already-repaired `first`, and
///   gets no recovery attempt either -- checked before the error moves into
///   `record`.
/// * **One attempt.** Recovered, `pending_recovery` is raised so the caller's
///   next tick forces a real write rather than trusting a cache or a shadow
///   recovery itself just rebuilt; readiness and the budget come back only from
///   that frame. Whatever failed the cleanup or the rebuild is fatal on the
///   spot, marked [`Partial`](super::diagnostic::Reason::Partial) the way the
///   tear itself would have been -- and still names the original tear, since
///   that is the failure this session could not get past. Its text is kept
///   before the error moves, so the message can say what the *first* tear was
///   and not only the second.
///
/// `Ok(())` when the tear was recovered; `Err` is the error the session leaves
/// with.
fn recover_tear(
    torn: Emit,
    failures: &mut FrameFailures,
    now: Instant,
    what: &str,
    recover: impl FnOnce() -> Result<(), Emit>,
) -> io::Result<()> {
    let original = torn.into_error();
    let original_text = original.to_string();
    if failures.expired(now) {
        return Err(super::diagnostic::mark(
            super::diagnostic::Reason::Partial,
            original,
        ));
    }
    // Ordinary first-failure bookkeeping for a tear still inside the budget;
    // `expired` above already rules out exhaustion here.
    failures.record(original, now);
    match recover() {
        Ok(()) => {
            failures.pending_recovery = true;
            Ok(())
        }
        Err(recovery) => Err(super::diagnostic::mark(
            super::diagnostic::Reason::Partial,
            io::Error::other(format!(
                "a torn {what} ({original_text}) could not be recovered: {recovery}",
                recovery = recovery.into_error(),
            )),
        )),
    }
}

/// **The recolour a theme report owes the rows already on the screen, and it
/// goes first.** It writes no scroll, so it cannot move anything the document's
/// other writers ([`commit_document`]) are about to address -- and ahead of
/// them a row that is carried off the top of the screen leaves in the palette
/// the user has now rather than the one they had. It answers as they do.
///
/// Only from the primary plane's update, which is the ordinary tick and the
/// barrier that pays that plane before a question takes the other one: on the
/// alternate plane this is never called at all, so the debt waits, and on a
/// screen no band fits on `commit_frame` returns above it for the reason every
/// other coordinate does.
///
/// Nothing is taken, so nothing is re-armed: the debt is cleared only by a
/// call that settled it, and a refused one leaves it owed under the same
/// budget as every other refused write. It is not a frame and does not count
/// as one -- `failures.succeeded` stays where the frames are.
fn commit_recolour(
    shell: &mut Shell,
    band: &mut Band,
    out: &mut impl Sink,
    failures: &mut FrameFailures,
    now: Instant,
) -> io::Result<bool> {
    if !shell.owes_retint() {
        return Ok(true);
    }
    match band.retint_document(out, &shell.geometry) {
        // Settled: the cells were repainted, or the screen already held
        // them, or this session owns no document row on it.
        Ok(Retint::Settled(_)) => shell.retint_paid(),
        // Deferred, and the tick **goes on**. The band cannot describe the
        // screen yet, so the debt stands -- and the frame below is exactly
        // what makes the next tick able to answer it, so returning early
        // here would starve the repair that settles this.
        Ok(Retint::Deferred) => {}
        Err(emit) => {
            return match disposed(emit, failures, now) {
                Some(fatal) => Err(fatal),
                None => Ok(false),
            }
        }
    }
    Ok(true)
}

/// Writes one append under a document `document` rows tall, on a band solved
/// as `geometry`, and answers how far down the screen the document reaches
/// then.
fn write_append(
    band: &mut Band,
    out: &mut impl Sink,
    append: &Append,
    geometry: &Geometry,
    document: u32,
) -> Result<u32, Emit> {
    let before = geometry.floated(document);
    let reached = document.saturating_add(u32::try_from(append.scroll).unwrap_or(u32::MAX));
    let after = geometry.floated(reached);
    let room = after.band_top().saturating_sub(before.band_top());
    band.append_floating(
        out,
        append.scroll,
        &append.rows,
        Recorded {
            kinds: &append.kinds,
            redraws: &append.redraws,
        },
        &after,
        room,
    )?;
    // **On the screen, not in the transcript.** Under a band that is already
    // on the bottom row the rows past `room` scrolled the screen, and what
    // they carried off the top is the terminal's scrollback now: the document
    // ends on the row above the band, whatever the append's own count says.
    // Counting those rows as still on it is how a band that later shrinks -- a
    // question answered, a menu closed -- floats back down by them and leaves
    // blank rows over the turn's own.
    let reached = reached.min(u32::from(after.content_bottom));
    if append.release == 0 {
        return Ok(reached);
    }
    // A block that shrank wrote its old rows blank, and they are the band's
    // again: the document ends above them.
    let released = u16::try_from(append.release).unwrap_or(u16::MAX);
    band.document_released(released);
    Ok(reached.saturating_sub(u32::from(released)))
}

/// The rows [`Shell::lay_again`] gives, on a screen blanked for them. The ones
/// that have no room go into the scrollback, as an append's do.
fn lay_document_again(shell: &mut Shell, band: &mut Band, out: &mut impl Sink) -> Result<(), Emit> {
    let Some((foreign, append)) = shell.lay_again() else {
        return Ok(());
    };
    let geometry = shell.geometry;
    band.start_again(out, foreign, &geometry)?;
    let rows = write_append(band, out, &append, &geometry, 0)?;
    shell.document_landed(rows);
    Ok(())
}

/// Writes the open block's next rewrite when it only gives rows back and the
/// band is about to grow over the document: under a band of the smallest size,
/// since the one on the screen still sits right below those rows. Anything
/// else at the front of the queue is left for [`commit_document`]'s own turn.
fn take_back_before_carry(
    shell: &mut Shell,
    band: &mut Band,
    out: &mut impl Sink,
) -> Result<(), Emit> {
    if !band.owes_carry(&shell.geometry) {
        return Ok(());
    }
    let document = shell.document_rows();
    let Some(small) = layout::solve(shell.geometry.rows, shell.geometry.cols, 1)
        .map(|small| small.floated(document))
        .filter(|small| u32::from(small.band_top()) == document.saturating_add(1))
    else {
        return Ok(());
    };
    loop {
        // Not asked about an operation that writes nothing, which is done.
        let mut asked = false;
        let mut reached = document;
        let offered = shell.emit_document_front(|append| {
            asked = true;
            // As in the loop below, only while the screen holds every row.
            let held = u32::try_from(append.release).is_ok_and(|rows| rows <= document);
            if append.release == 0 || append.scroll > 0 || !held {
                return Landed::None(None);
            }
            match write_append(band, out, append, &small, document) {
                Ok(rows) => {
                    reached = rows;
                    Landed::All
                }
                Err(emit @ Emit::Partial { .. }) => Landed::Prefix(Some(emit)),
                Err(emit) => Landed::None(Some(emit)),
            }
        });
        match offered {
            Some(Ok(())) if !asked => {}
            Some(Ok(())) => {
                shell.document_landed(reached);
                return Ok(());
            }
            Some(Err(Some(emit))) => return Err(emit),
            Some(Err(None)) | None => return Ok(()),
        }
    }
}

/// What the **document** is owed: the rows a growing band pushed up, and the
/// appends the session has not written yet.
///
/// `Ok(true)` when everything owed has landed, `Ok(false)` when a write was
/// refused and counted against the frame budget -- which ends the caller's tick
/// rather than this function, because what may be attempted after a refused
/// write is the caller's question and not this one's.
///
/// Its writes go into the update [`commit_primary`] is assembling, which is
/// the one caller -- for the ordinary primary frame and for the barrier that
/// pays the document before the plane changes hands alike. So every `Emit` it
/// can meet here is a refusal by a part's own check: whether the update
/// landed, and what is kept if part of it did, is settled once the whole has
/// been written, by the caller.
fn commit_document(
    shell: &mut Shell,
    band: &mut Band,
    out: &mut impl Sink,
    failures: &mut FrameFailures,
    now: Instant,
) -> io::Result<bool> {
    // The tool groups on the screen, collapsed where they stand, before
    // anything moves the rows they are on. The same rules as the recolour
    // above: settled is paid, deferred stands and the tick goes on, refused is
    // still owed.
    if shell.owes_collapse() {
        match band.collapse_groups(out, &shell.geometry, shell.open_document_rows()) {
            Ok(Collapse::Settled(rows)) => shell.document_collapsed(rows),
            Ok(Collapse::Deferred) => {}
            Err(emit) => {
                return match disposed(emit, failures, now) {
                    Some(fatal) => Err(fatal),
                    None => Ok(false),
                }
            }
        }
    }
    // The band as it stands under the rows this is about to write: an answer
    // that begins takes a blank row at its top, and the document makes room for
    // that before it grows.
    shell.refloat();
    // Rows the open block gives back go before the carry: a review that opens
    // takes the row its change had in the tool group, and only then scrolls
    // the document for what it still needs.
    if let Err(emit) = take_back_before_carry(shell, band, out) {
        return match disposed(emit, failures, now) {
            Some(fatal) => Err(fatal),
            None => Ok(false),
        };
    }
    match band.carry_document(out, &shell.geometry) {
        Ok(carried) => shell.document_carried(carried),
        Err(emit) => {
            return match disposed(emit, failures, now) {
                Some(fatal) => Err(fatal),
                None => Ok(false),
            }
        }
    }
    // Before the frame, and before the `begin` below, for two reasons. An
    // append scrolls the screen, so a band painted first ends up a row above
    // where it belongs. And the rows are the *document's*, not the band's: a
    // tick that had nothing to repaint would otherwise hold them forever.
    //
    // **One operation at a time, and each one measured as it is written.** The
    // shell hands over rows rather than text ([`Shell::emit_document_front`]),
    // and it builds them from the width the screen has at the moment of the
    // call -- so a write refused on one tick and retried on the next, across a
    // resize, is re-wrapped for the screen it really lands on. Taking the whole
    // batch up front, as this did, froze every row at the width the delta
    // happened to arrive at: the painter clips them to the columns there are
    // now, and this phase never repaints a document row, so the overhang was
    // gone from the session rather than from the frame.
    //
    // A refused operation and everything behind it stay owed, under the
    // existing frame budget, and the next attempt measures them again: the
    // refusal moved no byte. What landed in the update ahead of it is the
    // update's to deliver. The `Partial` arm below is the transcript's own
    // contract for a writer that reports one -- this sink cannot, and a
    // vector the terminal took part of is classified by [`commit_primary`],
    // which knows which part it was.
    //
    // The geometry is copied once, before the loop: the shell is borrowed for
    // each call, and nothing between the measurement and the write may change
    // the screen it is about -- which is exactly the promise being kept here.
    //
    // **The band floats down with each append** while the document is shorter
    // than the screen ([`super::layout::Geometry::floated`]): the rows it moves
    // down by are the rows the append's first new rows take, without a
    // scroll. Counted only for appends that landed, and handed back to the
    // shell on every way out of the loop, so the band's next frame is painted
    // under exactly the rows the screen holds.
    let geometry = shell.geometry;
    let mut document = shell.document_rows();
    while let Some(landed) = shell.emit_document_front(|append| {
        // Finished rows go only while the screen holds every one of them.
        if append.takes_back() && u32::try_from(append.release).is_ok_and(|rows| rows > document) {
            return Landed::Kept;
        }
        match write_append(band, out, append, &geometry, document) {
            Ok(reached) => {
                document = reached;
                Landed::All
            }
            Err(emit) => {
                if matches!(emit, Emit::Partial { .. }) {
                    Landed::Prefix(emit)
                } else {
                    Landed::None(emit)
                }
            }
        }
    }) {
        if let Err(emit) = landed {
            shell.document_landed(document);
            return match disposed(emit, failures, now) {
                Some(fatal) => Err(fatal),
                None => Ok(false),
            };
        }
    }
    shell.document_landed(document);
    // Rows above that have more to say now that their turn is over. After the
    // appends, which may be what puts it on the screen, and so with the band
    // where they leave it: under where it was, such a row is none of the
    // document's. Under the rules of the collapse above.
    if !shell.owes_reword().is_empty() {
        match band.reword_rows(out, shell.owes_reword(), &shell.geometry) {
            Ok(true) => shell.reworded(),
            Ok(false) => {}
            Err(emit) => {
                return match disposed(emit, failures, now) {
                    Some(fatal) => Err(fatal),
                    None => Ok(false),
                }
            }
        }
    }
    // **A scroll is a reason for a frame.** The rows that just landed moved the
    // band's own out from under the coordinates the last frame put them at, so
    // the band is a row above where it belongs until one repaints it. Nothing
    // else raises this: the appends came from events that asked for a frame in
    // every case seen so far, which is exactly the kind of "in every case seen
    // so far" that fails on one runner and not the others.
    if band.owes_primary_frame() {
        shell.render.request(Reason::Transcript);
    }
    Ok(true)
}

/// Everything that happens while the question owns the terminal's other buffer,
/// and the one write that gives it back.
///
/// **Three transitions and no fourth**, decided by comparing what the terminal
/// is really showing ([`Band::on_alternate`], a record of delivered bytes) with
/// whose screen the session wants it to be (`Shell::screen_owner`, a record of
/// intent). Reading only the second would enter a plane twice if a question
/// arrived on two consecutive ticks, and leave one that was never entered.
///
/// Nothing the *primary* plane owes is written here -- not a `/clear`, not a
/// document append, not a band frame. An append is a scroll, and what leaves the
/// top of the alternate buffer is gone for good: the terminal hands that buffer
/// back on the way out. So those stay owed, exactly as they do on a screen no
/// band fits on ([`commit_frame`]), and they land the moment the plane comes
/// back.
fn paint_alternate(
    shell: &mut Shell,
    band: &mut Band,
    out: &mut impl Sink,
    failures: &mut FrameFailures,
    now: Instant,
) -> io::Result<()> {
    use super::shell::ScreenOwner;

    match (band.on_alternate(), shell.screen_owner()) {
        // The question was answered -- or the session is coming down with one
        // still up. **One write**, and the ownership moves only after it: the
        // leave, the hidden cursor and the whole band repainted are one vector
        // precisely so that no terminal can present the gap between them.
        (true, ScreenOwner::Primary) => {
            let cursor = shell.cursor();
            // A frame the output check refuses is not written, and it takes the
            // same road a refused write does: into the budget, counted once,
            // with the plane still owed. There is no new failure policy here.
            let frame = match band.restore_primary(&shell.band_rows(), &shell.geometry, cursor) {
                Ok(frame) => frame,
                // A builder does no I/O, so its failure is a refusal and is
                // said so here rather than inferred downstream. The band it
                // composed was not painted: what `/mcp`'s menu drew in it is
                // not on the screen.
                Err(refusal) => {
                    shell.forget_mcp_drawn();
                    return match disposed(Emit::rejected(refusal), failures, now) {
                        Some(fatal) => Err(fatal),
                        None => Ok(()),
                    };
                }
            };
            match out.emit(frame.bytes()) {
                Ok(()) => {
                    band.frame_landed(&frame, &shell.geometry, cursor);
                    shell.metrics.footer_updates += shell.geometry.footer().count() as u64;
                    debug_assert!(!band.on_alternate());
                    // The band on the primary plane is now exactly what this
                    // frame painted, so whatever asked for a frame has had one
                    // -- an `@` list it showed included.
                    let _ = shell.render.begin();
                    shell.file_picker_landed();
                    failures.succeeded();
                    Ok(())
                }
                Err(emit) => {
                    shell.forget_mcp_drawn();
                    match disposed(emit, failures, now) {
                        Some(fatal) => Err(fatal),
                        None => Ok(()),
                    }
                }
            }
        }
        // A change the band cannot show: take the plane and paint the whole
        // surface onto it in the same frame.
        (false, ScreenOwner::Alternate) => {
            let rows = shell.screen_rows();
            let cursor = shell.screen_caret();
            shell.intend_approval();
            let frame = match band.enter_alternate(&rows, &shell.geometry, cursor) {
                Ok(frame) => frame,
                Err(refusal) => {
                    // Exactly the branch a refused write takes below: the
                    // question keeps its plane, and the tick is counted.
                    shell.approval_write_failed();
                    return match disposed(Emit::rejected(refusal), failures, now) {
                        Some(fatal) => Err(fatal),
                        None => Ok(()),
                    };
                }
            };
            match out.emit(frame.bytes()) {
                Ok(()) => {
                    band.frame_landed(&frame, &shell.geometry, cursor);
                    shell.approval_landed(Outcome::Painted);
                    // The band has left the screen, and the `@` list with it:
                    // its keys wait for the frame that gives the plane back
                    // (every frame of this plane is one without it,
                    // `app_render_runtime.zig:1024-1026@481104fd`).
                    shell.file_picker_unseen();
                    let _ = shell.render.begin();
                    failures.succeeded();
                    // The matrix row for a panic while the **other** plane is
                    // owned, and it is taken exactly here for two reasons. The
                    // entering frame has been written, flushed and recorded, so
                    // the terminal really is on the buffer the hook has to give
                    // back -- injected a statement earlier it would prove
                    // nothing the `ui-frame` row does not. And it is before the
                    // loop reads another byte, so no answer can race it: the
                    // question is up and unanswerable, which is the state a
                    // panic here leaves a user in.
                    #[cfg(feature = "fault-injection")]
                    if super::fault::injected(super::fault::Fault::AlternatePanic) {
                        panic!("the approval screen panicked");
                    }
                    Ok(())
                }
                Err(emit) => {
                    shell.approval_write_failed();
                    match disposed(emit, failures, now) {
                        Some(fatal) => Err(fatal),
                        None => Ok(()),
                    }
                }
            }
        }
        // Already there: a marker that moved, or a screen that changed size.
        (true, ScreenOwner::Alternate) => {
            let Some(attempt) = shell.render.begin() else {
                return Ok(());
            };
            if failures.pending_recovery {
                // A tick right behind a recovered tear of this plane
                // (`Band::recover_alternate`), whose cache is exactly what the
                // rebuild painted -- so left alone, this repaint would be the
                // empty "already holds this" one below, which proves nothing
                // about a screen that just tore and can never mint the receipt
                // the tear took. The alternate counterpart of `commit_band`'s
                // `force_redraw`, read off the same flag.
                //
                // Only an alternate recovery can still be pending here: a
                // primary one is settled before this arm is ever reached,
                // because the frame that takes the plane is a whole write
                // that calls `succeeded` when it lands.
                band.force_alternate_repaint();
            }
            let rows = shell.screen_rows();
            let cursor = shell.screen_caret();
            shell.intend_approval();
            let frame = match band.repaint_alternate(&rows, &shell.geometry, cursor) {
                Ok(frame) => frame,
                Err(refusal) => {
                    shell.approval_write_failed();
                    shell.render.restore(attempt);
                    return match disposed(Emit::rejected(refusal), failures, now) {
                        Some(fatal) => Err(fatal),
                        None => Ok(()),
                    };
                }
            };
            // The screen already holds this, which is the commonest frame while
            // a person is reading a change: the band's animation asks for one
            // twice a second and nothing on this plane has moved. It keeps a
            // receipt of this very composition and mints none, which is what
            // stops an unwritten repaint granting a question nobody has seen.
            if frame.bytes().is_empty() {
                shell.approval_landed(Outcome::Unchanged);
                // Not reached while a recovery is pending: the force above
                // drops the one cache that can make a repaint empty, so the
                // tick that owes a verified write always has bytes to write.
                // The guard is kept for the day that stops holding -- an empty
                // repaint is not known to prove anything about a recovery, and
                // must not clear one out from under the tick that still owes
                // it.
                if !failures.pending_recovery {
                    failures.succeeded();
                }
                return Ok(());
            }
            // The matrix row for a terminal that tears a repaint of the plane
            // this session already owns. Armed here -- past the empty return,
            // right before the one emit of a repaint that has bytes -- so the
            // vector it lands on is this repaint and never the `1049h` that
            // took the plane or the `1049l` that gives it back.
            #[cfg(feature = "fault-injection")]
            super::fault::arm_partial_alternate();
            match out.emit(frame.bytes()) {
                Ok(()) => {
                    band.frame_landed(&frame, &shell.geometry, cursor);
                    shell.approval_landed(Outcome::Painted);
                    failures.succeeded();
                    Ok(())
                }
                Err(emit) => {
                    shell.approval_write_failed();
                    shell.render.restore(attempt);
                    if !matches!(emit, Emit::Partial { .. }) {
                        return match disposed(emit, failures, now) {
                            Some(fatal) => Err(fatal),
                            None => Ok(()),
                        };
                    }
                    // A torn repaint of a plane this session already owns: no
                    // scroll, no plane transition and no native scrollback, and
                    // the whole of what it meant is the surface in hand. So it
                    // takes the road a torn primary band does
                    // ([`recover_tear`]): the fixed cleanup vector, then the
                    // same surface repainted whole, in this same call
                    // (`Band::recover_alternate`). Recovered, the question is on
                    // the screen whole again, and still no receipt is minted --
                    // `approval_write_failed` above took it, and only the forced
                    // repaint on a later tick may give it back.
                    recover_tear(emit, failures, now, "alternate-plane repaint", || {
                        band.recover_alternate(out, &rows, &shell.geometry, cursor)
                    })
                }
            }
        }
        // Not this function's turn; `commit_frame` guards against reaching here.
        (false, ScreenOwner::Primary) => Ok(()),
    }
}

/// Failure disposition for every write except the recoverable ones' `Partial`
/// -- `commit_band`'s primary band, `paint_alternate`'s repaint of a plane it
/// already owns, a recolour that leads its update and the theme query -- which
/// [`recover_tear`] answers instead.
///
/// Two roads, and which one a failure takes is settled by one question: is any
/// byte of that vector already on the terminal?
///
/// * A refusal and a zero-progress write left the screen exactly as it was, so
///   the vector is still owed and the session may offer it again. They spend
///   the frame budget, which is the policy that was already here: a screen that
///   refuses everything for [`FRAME_BUDGET`] ends the session, and one that
///   refuses a frame and then takes the next costs nothing at all.
/// * A partial write did not. The terminal took a prefix of a vector and then
///   stopped, so what reached it may be incomplete -- and the whole vector is
///   the only thing this session could offer again, which would put that
///   prefix on the screen twice. There is nothing to
///   re-offer and nothing to wait for, so it ends the session on the spot,
///   whatever the budget says. `Some` is always the error the session leaves
///   with, and the count is carried inside it rather than in any state that
///   outlives the failure.
///
/// `WouldBlock` is on whichever road its position puts it: a terminal that was
/// full before it took anything is a screen that is merely behind, and the
/// budget is where the room for that is given ([`super::deliver`]).
fn disposed(emit: Emit, failures: &mut FrameFailures, now: Instant) -> Option<io::Error> {
    match emit {
        // P3-DIAGNOSTIC: marked here for every `Partial` except the two
        // recoverable repaints', which `recover_tear` marks itself before
        // this function is ever reached for them -- together they are the
        // whole match, neither guessed from an error's text.
        prefix @ Emit::Partial { .. } => Some(super::diagnostic::mark(
            super::diagnostic::Reason::Partial,
            prefix.into_error(),
        )),
        Emit::Rejected(err) | Emit::ZeroProgress(err) => failures
            .failed(err, now)
            .map(|err| super::diagnostic::mark(super::diagnostic::Reason::Exhausted, err)),
    }
}

/// A run of frames the screen would not take.
#[derive(Debug, Default)]
struct FrameFailures {
    /// When the run began, on the caller's clock. `None` while the screen is
    /// taking frames.
    began: Option<Instant>,
    /// The failure that began the run, which is the one worth reporting: a
    /// later `EBADF` on a descriptor the first `EIO` already lost says less
    /// about what went wrong.
    first: Option<io::Error>,
    /// A tear [`Band::recover_primary`] or [`Band::recover_alternate`] fixed in
    /// the same call, still owed a tick that proves it on its own account.
    ///
    /// Set the moment recovery lands, by [`recover_tear`] -- the one policy
    /// both recovering arms call. Read at the top of the arm that tore, on
    /// every later call, to force the next write there to be a real one
    /// rather than trust what recovery itself just rebuilt: [`commit_band`]
    /// asks [`Band::force_redraw`] for a frame a diff cannot skip, and
    /// `paint_alternate`'s already-there arm asks
    /// [`Band::force_alternate_repaint`] for a repaint the cache cannot
    /// empty. Cleared only by [`FrameFailures::succeeded`], the one function
    /// that ever clears it: while this is set, a zero-byte repaint on either
    /// plane (primary [`Commit::NoChange`] or alternate already-there) cannot
    /// clear it -- neither one is the independently painted frame that
    /// actually re-verifies the screen. A successful, independently painted
    /// primary frame or a successful nonempty alternate write both call
    /// `succeeded` unconditionally and do clear it.
    pending_recovery: bool,
}

impl FrameFailures {
    /// A frame landed, so whatever was wrong is over and the budget is whole
    /// again.
    fn succeeded(&mut self) {
        self.began = None;
        self.first = None;
        self.pending_recovery = false;
    }

    /// True if a failure landing at `now` would already find the run's
    /// [`FRAME_BUDGET`] spent. The one comparison against `FRAME_BUDGET`
    /// this type makes; [`failed`](Self::failed) below defers to it rather
    /// than repeating the threshold. Read-only: `began` is read, not
    /// `get_or_insert`ed, so calling this never itself starts the clock.
    fn expired(&self, now: Instant) -> bool {
        self.began
            .is_some_and(|began| now.saturating_duration_since(began) >= FRAME_BUDGET)
    }

    /// Starts the run's clock, and its `first` failure, if this is the first
    /// one seen -- the bookkeeping half of [`failed`](Self::failed), split
    /// out for a caller that has already checked [`expired`](Self::expired)
    /// itself and so has no `Option` outcome left to handle: exhaustion is
    /// impossible here by construction, not by an unreachable branch.
    fn record(&mut self, err: io::Error, now: Instant) {
        self.began.get_or_insert(now);
        if self.first.is_none() {
            self.first = Some(err);
        }
    }

    /// Records a failed frame. `Some` is the error the session must leave with.
    ///
    /// Every kind that reaches it counts, and there is no carve-out for
    /// `Interrupted`, because there is nothing for one to catch: an emit
    /// retries that kind itself ([`super::deliver`]), so a signal landing
    /// between two of a frame's syscalls costs one more syscall and never
    /// arrives here.
    ///
    /// `WouldBlock` does count -- when it is the reason a vector went out
    /// whole-or-not-at-all. A screen that is permanently full is
    /// indistinguishable from one that is gone, and the whole point of the
    /// budget is that neither can hide; [`FRAME_BUDGET`] is where the room for
    /// a screen that is merely behind is given. A `WouldBlock` that arrived
    /// *after* the terminal took part of a vector never reaches this function
    /// at all: [`disposed`] ends the session on it.
    ///
    /// The *first* failure of a run never ends a session, whatever the clock
    /// says: it starts the budget rather than spending it.
    fn failed(&mut self, err: io::Error, now: Instant) -> Option<io::Error> {
        self.record(err, now);
        if self.expired(now) {
            self.first.take()
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::theme::Drawn as _;

    /// When the runtime would say the catalog is next owed a read: `after`
    /// from now on the catalog's clock.
    fn catalog_due(after: Duration) -> crate::provider::catalog_clock::CatalogDue {
        let clock = crate::provider::catalog_clock::CatalogClock::system();
        crate::provider::catalog_clock::CatalogDue::at(clock.now() + after)
    }

    /// The same, `ago` before now.
    fn catalog_due_ago(ago: Duration) -> crate::provider::catalog_clock::CatalogDue {
        let clock = crate::provider::catalog_clock::CatalogClock::system();
        let at = clock
            .now()
            .checked_sub(ago)
            .expect("a clock older than that");
        crate::provider::catalog_clock::CatalogDue::at(at)
    }

    use super::super::deliver::{emit_counted, RawWrite};

    use std::collections::BTreeMap;

    use tokio::sync::mpsc;

    // The debounce the loop's own cases advance a clock past. Imported rather
    // than pinned because these cases are not the ones that claim what it is --
    // `render_request::tests::the_resize_debounce_is_fifty_milliseconds` is --
    // and a second literal here would have to be kept correct beside it.
    use super::super::render_request::RESIZE_DEBOUNCE;
    use super::super::transcript::Append;

    use crate::config::{Environment, RuntimeConfig};

    /// A screen that refuses every write, as Task 2's exit test has one.
    struct BrokenScreen;

    impl RawWrite for BrokenScreen {
        fn write_once(&mut self, _bytes: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the screen went away",
            ))
        }
    }

    impl Sink for BrokenScreen {
        fn emit(&mut self, bytes: &[u8]) -> Result<(), Emit> {
            emit_counted(self, bytes)
        }
    }

    /// A screen that refuses `refusals` writes and then works.
    struct FlakyScreen {
        refusals: usize,
        kind: io::ErrorKind,
        written: Vec<u8>,
    }

    impl RawWrite for FlakyScreen {
        fn write_once(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.refusals > 0 {
                self.refusals -= 1;
                return Err(io::Error::new(self.kind, "not now"));
            }
            self.written.extend_from_slice(bytes);
            Ok(bytes.len())
        }
    }

    impl Sink for FlakyScreen {
        fn emit(&mut self, bytes: &[u8]) -> Result<(), Emit> {
            emit_counted(self, bytes)
        }
    }

    /// A shell, and the runtime end of the channels it submits through.
    ///
    /// The receivers are kept rather than dropped: dropping one closes its
    /// channel, and a shell whose runtime channel is closed is not the shell
    /// any of these cases mean to paint. Nothing here submits, so they are
    /// held and not read.
    struct Fixture {
        shell: Shell,
        /// The shell's work handle, shared: what the runtime's side does to
        /// it -- a place given back, a turn's steering opened -- in a test.
        handle: crate::tui::worker::WorkHandle,
        _work: tokio::sync::mpsc::Receiver<crate::tui::bridge::TurnWork>,
        _control: tokio::sync::mpsc::UnboundedReceiver<crate::tui::bridge::TurnControl>,
        // Kept for the fixture's life: a setting the shell saves goes into
        // this home, and xfx makes no home that is not there.
        _home: tempfile::TempDir,
        _workspace: tempfile::TempDir,
    }

    impl std::ops::Deref for Fixture {
        type Target = Shell;

        fn deref(&self) -> &Shell {
            &self.shell
        }
    }

    impl std::ops::DerefMut for Fixture {
        fn deref_mut(&mut self) -> &mut Shell {
            &mut self.shell
        }
    }

    impl Fixture {
        /// Everything the document owes, landed onto a terminal that takes
        /// everything, as the appends it was offered.
        ///
        /// What [`commit_document`] does with a sink that never refuses, for
        /// the cases that are about *what* was owed rather than about what the
        /// terminal did with it. The rows are measured at the width the shell
        /// has when this is called, which is the property under test wherever a
        /// resize sits between the text and this call.
        fn take_pending(&mut self) -> Vec<Append> {
            let mut offered = Vec::new();
            while self
                .shell
                .emit_document_front(|append| {
                    offered.push(append.clone());
                    Landed::<std::convert::Infallible>::All
                })
                .is_some()
            {}
            offered
        }
    }

    fn shell() -> Fixture {
        shell_of(24, 80)
    }

    /// [`shell`] on a screen of `rows` x `cols`.
    fn shell_of(rows: u16, cols: u16) -> Fixture {
        let home = tempfile::tempdir().expect("a home");
        let workspace = tempfile::tempdir().expect("a workspace");
        // A workspace with the same last component in every fixture, because
        // the window title names it (`frame::title`): two fixtures compared
        // byte for byte must not differ by a temporary directory's name.
        let root = workspace.path().join("work");
        std::fs::create_dir(&root).expect("the workspace directory");
        let config = RuntimeConfig::load_with(
            &Environment::new(Some(home.path().to_path_buf()), BTreeMap::new()),
            &root,
        )
        .expect("load a configuration");
        let (work, _work, _control) = crate::tui::worker::WorkHandle::detached();
        let handle = work.clone();
        Fixture {
            handle,
            shell: Shell::new(
                &config,
                crate::tui::layout::solve(rows, cols, 1).expect("a band"),
                crate::tui::theme::Palette {
                    mode: crate::tui::theme::Mode::Dark,
                },
                false,
                work,
            )
            .anchored(),
            _work,
            _control,
            _home: home,
            _workspace: workspace,
        }
    }

    /// A screen that takes everything and remembers it.
    /// What an empty composer's first row begins with.
    ///
    /// Pinned as a literal rather than imported from `super::super::shell`, for
    /// the reason every needle in this crate's tests is: a test that read the
    /// constant it is checking would pass for whatever that module happened to
    /// declare.
    const COMPOSER_MARKER: &str = "\u{2503}";

    fn screen() -> FlakyScreen {
        FlakyScreen {
            refusals: 0,
            kind: io::ErrorKind::BrokenPipe,
            written: Vec::new(),
        }
    }

    #[test]
    fn the_loop_stops_taking_events_while_the_stream_it_already_has_is_deep_enough() {
        // Where the pacer's queue gets its bound, and the only place it could:
        // `Shell::apply` cannot refuse an event -- by the time it is called the
        // event is already off the channel -- so the refusal has to be *not
        // taking it*. Left there, the channel fills, the runtime parks in its
        // `send().await`, and the socket stops being read. That is
        // backpressure to the provider; the alternative is a `String` here
        // growing to the length of the whole answer.
        let mut shell = shell();
        let (events, mut receiver) = tokio::sync::mpsc::channel(bridge::UI_EVENTS);
        shell.apply(UiEvent::Delta("x".repeat(PACED_BACKLOG)));
        let waiting = UiEvent::Delta("STILL-ON-THE-CHANNEL".to_string());
        events
            .try_send(waiting.clone())
            .expect("room on the channel");

        take_ui_events(&mut shell, &mut receiver);
        assert_eq!(
            receiver.try_recv().ok(),
            Some(waiting),
            "the loop took an event onto a stream that is already deep enough"
        );

        // And the door opens again on its own, which is what makes this
        // backpressure rather than a wedge: nothing outside has to notice.
        shell.flush_paced();
        events
            .try_send(UiEvent::Delta("TAKEN".to_string()))
            .expect("room on the channel");
        take_ui_events(&mut shell, &mut receiver);
        assert!(
            receiver.try_recv().is_err(),
            "the loop was still refusing events after the stream had drained"
        );
    }

    #[test]
    fn the_bound_is_asked_between_events_rather_than_once_a_batch() {
        // The defect a batch-level check hides. `take_ui_events` may consume
        // `UI_EVENTS` messages in one turn, so a check made only on the way in
        // is a statement about the depth the batch *started* at: a session one
        // byte under the mark could take 256 more deltas past it, and the
        // number would be describing a queue that no longer exists.
        //
        // Asked between events, the overshoot is one event -- which is the
        // least it can be for a policy that may not drop one.
        let mut shell = shell();
        let (events, mut receiver) = tokio::sync::mpsc::channel(bridge::UI_EVENTS);
        let delta = PACED_BACKLOG / 4;
        for index in 0..8 {
            events
                .try_send(UiEvent::Delta("x".repeat(delta)))
                .unwrap_or_else(|_| panic!("room for delta {index}"));
        }

        take_ui_events(&mut shell, &mut receiver);

        assert!(
            shell.paced_backlog() >= PACED_BACKLOG,
            "the loop stopped before it had to: {}",
            shell.paced_backlog()
        );
        assert!(
            shell.paced_backlog() < PACED_BACKLOG + delta,
            "the loop crossed the mark and kept going: {}",
            shell.paced_backlog()
        );
        // and what it did not take is still there to be taken -- refusing is
        // not dropping
        let mut left = 0usize;
        while let Ok(UiEvent::Delta(text)) = receiver.try_recv() {
            left += text.len();
        }
        assert_eq!(
            shell.paced_backlog() + left,
            delta * 8,
            "an event went missing between the channel and the stream"
        );
    }

    #[test]
    fn an_event_is_taken_whole_however_big_it_is_and_the_door_shuts_behind_it() {
        // What this half of the bound can and cannot do, stated rather than
        // hidden. A `UiEvent` is indivisible once it is off the channel and
        // this phase may not drop one, so whatever one carries is taken in
        // full -- and what the loop does about it is shut the door behind it.
        // That leaves the overshoot at exactly one event, which is why the
        // other half (`bridge::DELTA_SLICE`) exists: it is what turns "one
        // event" into a size.
        let mut shell = shell();
        let (events, mut receiver) = tokio::sync::mpsc::channel(bridge::UI_EVENTS);
        let huge = PACED_BACKLOG * 2 + 1;
        events
            .try_send(UiEvent::Delta("x".repeat(huge)))
            .expect("room on the channel");
        let next = UiEvent::Delta("BEHIND-THE-BIG-ONE".to_string());
        events.try_send(next.clone()).expect("room on the channel");

        take_ui_events(&mut shell, &mut receiver);

        assert_eq!(
            shell.paced_backlog(),
            huge,
            "the delta was truncated to fit a buffering number"
        );
        assert_eq!(
            receiver.try_recv().ok(),
            Some(next),
            "the loop kept taking events with twice the bound already in hand"
        );
    }

    #[test]
    fn the_queue_never_grows_past_the_bound_however_the_answer_arrives() {
        // The claim the two halves add up to, measured rather than argued. A
        // third of a megabyte of answer is put on the channel exactly as
        // `UiEventSink` would put it there, and the most the UI ever holds is
        // asserted against the bound.
        //
        // Two shapes, because they stress different halves: an answer that
        // arrived in **one frame** (divided at the ingress, which is the case
        // `bridge::DELTA_SLICE` exists for) and one that arrived as a **stream
        // of small deltas** (many events, which is what the per-event check is
        // for). The peak is read after every take rather than at the end,
        // because the end is the one moment it is guaranteed to be low.
        //
        // In lines: the document gets a line once it has its end, so an
        // answer with no break in it would reach the document only when the
        // turn closed, and "nothing was ever released" below would be true of
        // a correct session.
        let answer = format!("{}\n", "word ".repeat(14)).repeat(5_000);
        let one_frame: Vec<String> = bridge::slices(&answer)
            .into_iter()
            .map(str::to_string)
            .collect();
        let a_stream: Vec<String> = answer
            .as_bytes()
            .chunks(997)
            .map(|piece| String::from_utf8(piece.to_vec()).expect("ascii"))
            .collect();

        for shape in [one_frame, a_stream] {
            let mut shell = shell();
            let (events, mut receiver) = tokio::sync::mpsc::channel(bridge::UI_EVENTS);
            let mut queued = shape;
            queued.reverse();
            let start = Instant::now();
            let (mut peak, mut released, mut turn) = (0usize, 0usize, 0u32);

            // Two turns of the loop to a frame of the pacer, as the real tick is.
            while !queued.is_empty() || shell.paced_backlog() > 0 {
                while let Some(piece) = queued.pop() {
                    if events.try_send(UiEvent::Delta(piece.clone())).is_err() {
                        // A full channel is the runtime parked in its send,
                        // which is the backpressure this is all about.
                        queued.push(piece);
                        break;
                    }
                }
                take_ui_events(&mut shell, &mut receiver);
                peak = peak.max(shell.paced_backlog());
                turn += 1;
                shell.settle_band(start + TICK * turn);
                released += shell
                    .take_pending()
                    .into_iter()
                    .map(|append| append.rows.len())
                    .sum::<usize>();
                assert!(turn < 100_000, "the queue never drained");
            }

            assert!(
                peak <= PACED_BACKLOG + bridge::DELTA_SLICE,
                "the queue reached {peak} bytes, past the bound of {}",
                PACED_BACKLOG + bridge::DELTA_SLICE
            );
            assert!(peak >= PACED_BACKLOG, "the bound was never approached");
            assert!(released > 0, "nothing was ever released");
        }
    }

    #[test]
    fn a_tick_that_changed_nothing_leaves_the_wire_alone() {
        // Item 11's no-op skip, at the seam that decides it. Every reason the
        // loop can raise ends up here, and several of them are raised by things
        // that changed no cell -- an animation phase turning over, a keystroke
        // the decoder absorbed, a runtime event that produced no text. A frame
        // for one of those is a whole-band repaint on a link that may be a
        // serial line.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();

        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            now,
            Reconciled,
        )
        .expect("the first frame");
        assert!(
            !out.written.is_empty(),
            "the session painted nothing at all, so this case proves nothing"
        );

        out.written.clear();
        shell.render.request(Reason::Animation);
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            now,
            Reconciled,
        )
        .expect("the idle tick");
        assert!(
            out.written.is_empty(),
            "a tick that changed nothing repainted the band: {:?}",
            String::from_utf8_lossy(&out.written)
        );
    }

    #[test]
    fn an_ordinary_no_change_tick_still_clears_a_budget_no_recovery_owns() {
        // `xfx-recovery-budget-narrowing.md`'s own scope: gating
        // `commit_band`'s `failures.succeeded()` on `landed ==
        // Commit::Painted` alone (the prior round's recovery fix) also
        // swallowed the reset on an ordinary, non-recovery `NoChange` tick --
        // which at base `e94b933` reset unconditionally on any `Ok(landed)`.
        // This is a genuine production path, not a seam: a plain counted
        // failure (`disposed`, no tear, no `pending_recovery`) followed by an
        // unrelated redundant tick must still clear the budget.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();

        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            now,
            Reconciled,
        )
        .expect("the first frame");
        assert!(
            !out.written.is_empty(),
            "the session painted nothing at all, so this case proves nothing"
        );

        assert!(
            failures
                .failed(refused(io::ErrorKind::WouldBlock), now)
                .is_none(),
            "a single counted failure ended the session on its own"
        );
        assert!(
            !failures.pending_recovery,
            "a plain counted failure must never set recovery pending"
        );

        out.written.clear();
        shell.render.request(Reason::Animation);
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            now,
            Reconciled,
        )
        .expect("the idle tick");
        assert!(
            out.written.is_empty(),
            "the idle tick repainted the band: {:?}",
            String::from_utf8_lossy(&out.written)
        );

        assert!(
            failures.began.is_none(),
            "an ordinary NoChange tick with no recovery pending did not reset the budget's clock"
        );
        assert!(
            failures.first.is_none(),
            "an ordinary NoChange tick with no recovery pending kept the counted failure"
        );
    }

    #[test]
    fn a_screen_somebody_else_wrote_on_is_repainted_whole() {
        // `Reason::ExternalDamage` is the one reason a painter cannot answer by
        // painting a difference: the shadow is a claim about what is on those
        // rows, and a resume that handed the terminal to the shell, a `/clear`
        // that erased it, or a Ctrl-L each mean that claim is false about all
        // of them. Asked with nothing else changed, so a frame that came back
        // came back for this reason and no other.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();

        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            now,
            Reconciled,
        )
        .expect("the first frame");
        assert!(
            String::from_utf8_lossy(&out.written).contains(COMPOSER_MARKER),
            "the session painted no composer, so this case proves nothing"
        );

        out.written.clear();
        shell.render.request(Reason::ExternalDamage);
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            now,
            Reconciled,
        )
        .expect("the frame after the damage");
        let text = String::from_utf8_lossy(&out.written);
        assert!(
            text.contains(COMPOSER_MARKER),
            "a damaged screen was diffed against a shadow that describes it no \
             longer, so the band was never put back: {text:?}"
        );
    }

    #[test]
    fn a_reset_makes_the_next_frame_a_whole_one() {
        // A reset blanks the screen the band was painted on: a frame diffed
        // against what the band last painted would find nothing changed and
        // leave the user looking at an empty terminal for the rest of the
        // session.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();

        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            now,
            Reconciled,
        )
        .expect("the first frame");
        let painted = String::from_utf8_lossy(&out.written).into_owned();
        assert!(
            painted.contains(COMPOSER_MARKER),
            "the first frame painted no composer, so this case proves nothing: {painted:?}"
        );

        // Through the command the user really types, because the clear is the
        // shell's decision and a test that set the flag itself would prove
        // nothing about the path that sets it.
        shell.route_bytes(b"/clear\r");

        out.written.clear();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            now,
            Reconciled,
        )
        .expect("the frame after the clear");
        let text = String::from_utf8_lossy(&out.written);
        // The band was at the bottom of a full screen, rows 22 to 24: those
        // are erased, and so is row 21 -- the fixture's document ends blank,
        // and the blank row a document ends on is spacing, not history -- and
        // the twenty rows above them are handed to scrollback.
        let handoff = format!(
            "\u{1b}[?2026h\u{1b}[?25l\u{1b}[21;1H\u{1b}[J\u{1b}[24;1H{}\u{1b}[?2026l",
            "\n".repeat(20)
        );
        assert!(
            text.starts_with(&handoff),
            "the handoff never reached the screen: {text:?}"
        );
        let after = &text[handoff.len()..];
        assert!(
            after.contains(COMPOSER_MARKER),
            "the band was not repainted onto the screen the reset emptied: {text:?}"
        );
        assert!(!text.contains("\u{1b}[3J"), "the scrollback was erased");
        assert!(!text.contains("\u{1b}[2J"), "the screen was erased whole");
    }

    #[test]
    fn an_event_the_drain_takes_reaches_the_screen_and_not_only_the_shell() {
        // The shutdown contract's second half. Draining alone is enough to
        // *exit*: it frees the producer's permits, which is what lets a parked
        // turn reach its conclusion, so a drain that received and painted
        // nothing leaves every pty case green -- and drops the tail of the
        // answer and the sentence saying why the turn ended. Phase 1 never
        // repaints a document row, so those bytes are the user's only copy.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();

        drained(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
            UiEvent::Delta("TAIL-OF-THE-ANSWER".to_string()),
        )
        .expect("the screen took the frame");
        drained(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
            UiEvent::TurnEnded {
                failure: Some("WHY-THE-TURN-ENDED".to_string()),
            },
        )
        .expect("the screen took the frame");

        let written = String::from_utf8_lossy(&out.written);
        assert!(
            written.contains("TAIL-OF-THE-ANSWER"),
            "the drain took the answer's tail and never wrote it: {written:?}"
        );
        assert!(
            written.contains("WHY-THE-TURN-ENDED"),
            "the drain took the turn's conclusion and never wrote it: {written:?}"
        );
    }

    #[test]
    fn an_exit_whose_drain_carried_nothing_still_writes_what_the_pacer_held() {
        // The exit the drain **cannot** cover, and the commonest one there is.
        // A turn that concluded while its answer was still being released
        // leaves an empty channel behind it: the drain takes no event, the
        // per-event flush never runs, and what the pacer is still holding is an
        // answer the user was in the middle of reading. Phase 1 never repaints
        // a document row, so the flush at the end of `shut_down` is the last
        // moment those bytes can reach the terminal at all.
        //
        // The drain is a parameter, so "carried nothing" is a fact this case
        // states rather than one it has to arrange on a real runtime -- where
        // it is not arrangeable at all: a turn's conclusion is one of the lines
        // held behind the stream, so nothing on the terminal says the channel
        // has gone quiet.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        shell.apply(UiEvent::Delta("TAIL-NOBODY-DRAINED".to_string()));
        shell.apply(UiEvent::TurnEnded { failure: None });
        assert!(
            shell.paced_backlog() > 0,
            "the stream was empty, so this case proves nothing"
        );

        let broken = shut_down(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            true,
            Shutdown {
                reconcile: |_, _| Ok(Reconciled),
                drain: |_taken| {
                    // The runtime had already said everything and gone quiet.
                },
                size: || panic!("an exit with no winch outstanding measured the screen"),
            },
        );

        assert!(broken.is_none(), "the screen refused: {broken:?}");
        assert!(
            String::from_utf8_lossy(&out.written).contains("TAIL-NOBODY-DRAINED"),
            "the band came down on text the runtime had already handed over"
        );
    }

    #[test]
    fn an_exit_whose_drain_carried_an_event_writes_that_and_the_stream_with_it() {
        // The other half of the same call, so neither is wired by accident: an
        // event taken during the drain is shown *and* painted, and the stream
        // it arrived on top of goes out with it rather than a frame later.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        shell.apply(UiEvent::Delta("ALREADY-STREAMING".to_string()));

        let broken = shut_down(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            true,
            Shutdown {
                reconcile: |_, _| Ok(Reconciled),
                drain: |taken| {
                    taken(UiEvent::TurnEnded {
                        failure: Some("WHY-THE-TURN-ENDED".to_string()),
                    });
                },
                size: || panic!("an exit with no winch outstanding measured the screen"),
            },
        );

        assert!(broken.is_none(), "the screen refused: {broken:?}");
        let written = String::from_utf8_lossy(&out.written);
        assert!(
            written.contains("ALREADY-STREAMING"),
            "the drain dropped the answer it was draining on top of: {written:?}"
        );
        assert!(
            written.contains("WHY-THE-TURN-ENDED"),
            "the drain took the turn's conclusion and never wrote it: {written:?}"
        );
    }

    #[test]
    fn an_exit_onto_a_screen_that_has_already_refused_paints_nothing_more() {
        // `painting` is the session's own verdict on the terminal, and an exit
        // that ignored it would hand a frame to a screen the session has just
        // given up on. The events are still applied, because one of them may be
        // the `Fatal` that explains everything.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        shell.apply(UiEvent::Delta("NOT-FOR-A-DEAD-SCREEN".to_string()));

        let broken = shut_down(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            false,
            Shutdown {
                reconcile: |_, _| panic!("a screen the session gave up on was reconciled"),
                drain: |taken| taken(UiEvent::Fatal("A-TURN-CAME-APART".to_string())),
                size: || panic!("a screen the session gave up on was measured"),
            },
        );

        assert!(broken.is_none());
        assert!(out.written.is_empty(), "a frame reached a refused screen");
        assert_eq!(shell.fatal(), Some("A-TURN-CAME-APART"));
    }

    /// What `/usage` asks with `key` for a Gateway at `origin`.
    fn usage_question(origin: &str, key: &str) -> crate::usage::report::Question {
        let home = tempfile::tempdir().expect("a home");
        let workspace = tempfile::tempdir().expect("a workspace");
        let config = RuntimeConfig::load_with(
            &Environment::new(
                Some(home.path().to_path_buf()),
                BTreeMap::from([("AI_GATEWAY_API_KEY".to_string(), key.to_string())]),
            ),
            workspace.path(),
        )
        .expect("load a configuration");
        let endpoint =
            crate::gateway::Endpoint::resolve(Some(&format!("{origin}/v4/ai/language-model")))
                .expect("a loopback endpoint");
        crate::usage::report::question(&config, &endpoint).expect("a key is asked")
    }

    #[test]
    fn a_session_that_ended_in_error_asks_usage_nothing_while_it_drains() {
        // `session` returns its error without `leave_by`, so `/usage`'s
        // runtime is still live when the drain applies what the runtime had
        // left to say. A provider switch among it, with `/usage` up, opens the
        // runtime again with the new key -- which must start nothing: the
        // session is over (US-U4b; `Dashboard::deinit`, `usage.zig:265-278@481104fd`).
        let mut shell = shell();
        let started = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let held = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (counted, jobs) = (
            std::sync::Arc::clone(&started),
            std::sync::Arc::clone(&held),
        );
        shell.usage_runtime(crate::usage::dashboard::Dashboard::new(
            None,
            std::sync::Arc::new(|| 1_791_819_000_000),
            Box::new(move |job| {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                jobs.lock().expect("the jobs").push(job);
                std::thread::Builder::new().spawn(|| {})
            }),
        ));
        shell.publish_usage_question(Ok(usage_question("http://127.0.0.1:9", "fake-key-a")));
        shell.route_bytes(b"/usage\r");
        assert_eq!(started.load(std::sync::atomic::Ordering::SeqCst), 1);
        // The switch, published and then said, as the runtime does.
        shell.publish_usage_question(Ok(usage_question("http://127.0.0.1:9", "fake-key-b")));

        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let broken = shut_down(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            false,
            Shutdown {
                reconcile: |_, _| panic!("a screen the session gave up on was reconciled"),
                drain: |taken| {
                    taken(UiEvent::ProviderSelected {
                        provider: crate::provider::ProviderId::Gateway,
                        model: "fake/model-a".to_string(),
                        missing_credential: false,
                    })
                },
                size: || panic!("a screen the session gave up on was measured"),
            },
        );
        assert!(broken.is_none());
        assert_eq!(
            started.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the drain started a fetch with the new key"
        );
    }

    #[test]
    fn a_fatal_the_drain_takes_is_remembered_rather_than_written_into_the_band() {
        // The one event that is not a document row: it is for a cooked
        // terminal, and the caller prints it after the restore.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();

        drained(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
            UiEvent::Fatal("A-TURN-CAME-APART".to_string()),
        )
        .expect("the screen took the frame");

        assert_eq!(shell.fatal(), Some("A-TURN-CAME-APART"));
        assert!(
            !String::from_utf8_lossy(&out.written).contains("A-TURN-CAME-APART"),
            "the fatal was painted into a band that is about to come down"
        );
    }

    fn at(start: Instant, millis: u64) -> Instant {
        start + Duration::from_millis(millis)
    }

    fn refused(what: io::ErrorKind) -> io::Error {
        io::Error::new(what, "refused")
    }

    #[test]
    fn a_screen_that_refuses_one_frame_is_asked_again_on_the_next_tick() {
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let start = Instant::now();
        let mut screen = FlakyScreen {
            refusals: 1,
            kind: io::ErrorKind::BrokenPipe,
            written: Vec::new(),
        };

        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("one refusal is not the end of a session");
        assert!(
            screen.written.is_empty(),
            "the refused frame was written anyway"
        );
        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            at(start, 8),
            Reconciled,
        )
        .expect("the second attempt is the one that lands");
        assert!(
            String::from_utf8_lossy(&screen.written).contains("\u{1b}[22;1H"),
            "the frame the first tick owed was never painted: {:?}",
            String::from_utf8_lossy(&screen.written)
        );
    }

    /// A screen that takes `prefix` bytes of what it is offered, fails once,
    /// and takes everything after that.
    ///
    /// The failure is *not* permanent, and that is what makes the cases below
    /// discriminating: a screen that refused everything afterwards would leave
    /// "the loop stopped offering" and "the screen kept refusing" telling the
    /// same story on the wire. Here, anything a post-failure offer carries
    /// **lands**, so bytes past the prefix in `written` are proof that
    /// something was offered after a prefix had already reached the terminal.
    struct HalfDeaf {
        prefix: usize,
        failed: bool,
        written: Vec<u8>,
    }

    impl HalfDeaf {
        fn taking(prefix: usize) -> Self {
            Self {
                prefix,
                failed: false,
                written: Vec::new(),
            }
        }
    }

    impl RawWrite for HalfDeaf {
        fn write_once(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.failed || bytes.is_empty() {
                self.written.extend_from_slice(bytes);
                return Ok(bytes.len());
            }
            if self.prefix > 0 {
                let taken = self.prefix.min(bytes.len());
                self.prefix -= taken;
                self.written.extend_from_slice(&bytes[..taken]);
                return Ok(taken);
            }
            self.failed = true;
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the screen stopped taking bytes",
            ))
        }
    }

    impl Sink for HalfDeaf {
        fn emit(&mut self, bytes: &[u8]) -> Result<(), Emit> {
            emit_counted(self, bytes)
        }
    }

    /// A screen that takes `prefix` bytes of the first vector it is offered
    /// and then refuses everything for good, including a later synchronous
    /// recovery attempt's own fixed cleanup vector.
    ///
    /// [`HalfDeaf`] heals after its one failure, which is what
    /// [`Band::recover_primary`]'s cleanup vector finds and lands on. This one
    /// never does, so it stands in for the tear P3-COMMIT's containment is
    /// actually about: one no fixed reset this build knows can undo.
    struct IrrecoverablyTorn {
        prefix: usize,
        written: Vec<u8>,
        /// Every vector [`Sink::emit`] was asked to send, whole, in the order
        /// it was offered -- distinct from `written`, which is only the bytes
        /// this screen actually *took*. A cleanup vector refused outright is
        /// one entry here and none of it in `written`; recording only
        /// `written` cannot tell that apart from a cleanup that was never
        /// offered at all.
        offered: Vec<Vec<u8>>,
    }

    impl IrrecoverablyTorn {
        fn taking(prefix: usize) -> Self {
            Self {
                prefix,
                written: Vec::new(),
                offered: Vec::new(),
            }
        }
    }

    impl RawWrite for IrrecoverablyTorn {
        fn write_once(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.prefix > 0 {
                let taken = self.prefix.min(bytes.len());
                self.prefix -= taken;
                self.written.extend_from_slice(&bytes[..taken]);
                return Ok(taken);
            }
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the screen stopped taking bytes for good",
            ))
        }
    }

    impl Sink for IrrecoverablyTorn {
        fn emit(&mut self, bytes: &[u8]) -> Result<(), Emit> {
            self.offered.push(bytes.to_vec());
            emit_counted(self, bytes)
        }
    }

    #[test]
    fn a_frame_the_screen_took_only_part_of_ends_the_session_rather_than_being_offered_again() {
        // **The containment this unit exists for.** A refused frame is a frame
        // the terminal never saw, and the budget may offer it again. A frame
        // the terminal took a *prefix* of is a terminal holding half a vector,
        // and P3-COMMIT gives this build exactly one fixed thing to try on
        // that: `Band::recover_primary`. `IrrecoverablyTorn` refuses that
        // attempt too, so this stays the case recovery cannot be assumed to
        // fix -- there is no vector this session can write that is *known* to,
        // and re-offering the whole one would send the prefix twice. So the
        // tick does not end -- the session does.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut screen = IrrecoverablyTorn::taking(12);

        let err = commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect_err(
            "a frame the screen took part of, with no recovery available, ends the session",
        );

        assert_eq!(
            screen.written.len(),
            12,
            "something was offered after the prefix: {:?}",
            String::from_utf8_lossy(&screen.written)
        );
        assert!(
            err.to_string().contains("12"),
            "the failure does not say how much the screen accepted: {err}"
        );
    }

    #[test]
    fn a_partial_frame_on_the_way_out_still_lets_the_drain_collect_what_the_runtime_has() {
        // The exit's two halves are independent: a screen that took half a
        // frame ends the painting, and the drain still runs -- the event it
        // carries may be the `Fatal` that explains the session.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        // Past the window title written ahead of the update and the update's
        // opener, and into the answer's row: a tear there has put part of the
        // document on the terminal.
        let mut out = HalfDeaf::taking(40);
        shell.apply(UiEvent::Delta("HALF-A-FRAME".to_string()));

        let broken = shut_down(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            true,
            Shutdown {
                reconcile: |_, _| Ok(Reconciled),
                drain: |taken| taken(UiEvent::Fatal("A-TURN-CAME-APART".to_string())),
                size: || panic!("an exit with no winch outstanding measured the screen"),
            },
        );

        let broken = broken.expect("a screen that took half a frame was reported as sound");
        assert!(
            broken.to_string().contains("40"),
            "the exit's failure does not say how much the screen accepted: {broken}"
        );
        assert_eq!(
            shell.fatal(),
            Some("A-TURN-CAME-APART"),
            "the drain stopped collecting because the screen had failed"
        );
        // The tear, and then only the fixed vector that closes the update it
        // left open -- upstream's cleanup before `DocumentAppendInterrupted`
        // (`render_engine/terminal_diff.zig:648-689`) -- and no frame.
        assert_eq!(
            &out.written[40..],
            super::super::check::RECOVERY_CLEANUP.as_bytes(),
            "something other than the cleanup was written after the screen took half \
             of an update: {:?}",
            String::from_utf8_lossy(&out.written)
        );
    }

    #[test]
    fn a_screen_that_refuses_every_frame_ends_the_session_when_the_budget_runs_out() {
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let start = Instant::now();

        // Every tick of the budget, at the loop's own rate.
        let mut elapsed = 0;
        while elapsed < FRAME_BUDGET.as_millis() as u64 {
            commit_frame(
                &mut shell,
                &mut band,
                &mut BrokenScreen,
                &mut failures,
                at(start, elapsed),
                Reconciled,
            )
            .unwrap_or_else(|err| panic!("the session gave up after {elapsed} ms: {err}"));
            elapsed += TICK.as_millis() as u64;
        }
        let err = commit_frame(
            &mut shell,
            &mut band,
            &mut BrokenScreen,
            &mut failures,
            at(start, FRAME_BUDGET.as_millis() as u64),
            Reconciled,
        )
        .expect_err("a screen that refused every frame for the whole budget was retried anyway");
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe, "{err}");
    }

    #[test]
    fn a_burst_of_refusals_in_no_time_at_all_does_not_spend_the_budget() {
        // The reason the budget is a clock and not a count of turns: `TICK` is
        // the *longest* a turn waits, not the shortest. A terminal delivering
        // input, or a signal poking the wakeup pipe, makes turns immediate --
        // so a thousand of them can happen inside one millisecond, and a budget
        // of N turns would be gone before the backpressure it exists to
        // tolerate had a chance to clear.
        let mut failures = FrameFailures::default();
        let start = Instant::now();
        for _ in 0..10_000 {
            assert!(
                failures
                    .failed(refused(io::ErrorKind::WouldBlock), start)
                    .is_none(),
                "a burst of refusals inside one instant ended the session"
            );
        }
        // And the clock, not the count, is what ends it.
        assert!(failures
            .failed(refused(io::ErrorKind::WouldBlock), at(start, 499))
            .is_none());
        assert!(failures
            .failed(refused(io::ErrorKind::WouldBlock), at(start, 500))
            .is_some());
    }

    #[test]
    fn the_first_refusal_of_a_run_starts_the_budget_rather_than_spending_it() {
        // Whatever the clock says when it arrives: a session whose first frame
        // failed at some arbitrary process uptime must not exit on that frame.
        let mut failures = FrameFailures::default();
        let late = Instant::now() + Duration::from_secs(3_600);
        assert!(failures
            .failed(refused(io::ErrorKind::BrokenPipe), late)
            .is_none());
    }

    #[test]
    fn a_signal_that_lands_inside_a_frames_write_never_reaches_the_failure_policy() {
        // The reason `failed` has no `Interrupted` branch: an emit retries that
        // kind itself, so a signal arriving mid-frame costs one more syscall
        // and nothing else. This pins the fact the policy rests on -- a frame
        // built from a bare `write` instead would land on the screen truncated,
        // and a policy that counted the interruption would be counting a frame
        // that was really on the screen.
        //
        // Judged against the *same* frame on a screen that was not interrupted,
        // rather than against a rebuilt one: a frame is a difference from what
        // the terminal already holds, so rebuilding it after the fact would
        // rebuild it against a shadow the frame has already advanced and
        // compare two things that were never the same claim.
        let mut twin = shell();
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut interrupted = FlakyScreen {
            refusals: 1,
            kind: io::ErrorKind::Interrupted,
            written: Vec::new(),
        };
        commit_frame(
            &mut shell,
            &mut band,
            &mut interrupted,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("an interrupted write is retried by the write itself");

        let mut undisturbed = screen();
        commit_frame(
            &mut twin,
            &mut Band::new(),
            &mut undisturbed,
            &mut FrameFailures::default(),
            Instant::now(),
            Reconciled,
        )
        .expect("the same frame, uninterrupted");

        assert!(
            !undisturbed.written.is_empty(),
            "neither screen was painted, so this case proves nothing"
        );
        assert_eq!(
            String::from_utf8_lossy(&interrupted.written),
            String::from_utf8_lossy(&undisturbed.written),
            "the interrupted frame reached the screen short"
        );
        assert_eq!(interrupted.refusals, 0, "the refusal was never spent");
        assert!(
            failures.began.is_none(),
            "a frame that really landed started a failure budget"
        );
        assert!(
            shell.render.begin().is_none(),
            "a frame that landed was still owed"
        );
    }

    #[test]
    fn a_tick_with_nothing_to_draw_writes_nothing_at_all() {
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let start = Instant::now();
        let mut screen = FlakyScreen {
            refusals: 0,
            kind: io::ErrorKind::BrokenPipe,
            written: Vec::new(),
        };
        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("the first frame");
        let after_first = screen.written.len();
        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            at(start, 8),
            Reconciled,
        )
        .expect("an idle tick");
        assert_eq!(
            screen.written.len(),
            after_first,
            "an idle tick repainted the band"
        );
    }

    /// A screen that keeps every vector it is offered **as its own vector**.
    ///
    /// The cases below are about how a tick's bytes are bracketed, and that is
    /// a property of the vectors rather than of the bytes run together: two
    /// writes that each look like half of an update are a terminal presenting
    /// the gap between them.
    #[derive(Default)]
    struct EveryVector(Vec<Vec<u8>>);

    impl Sink for EveryVector {
        fn emit(&mut self, bytes: &[u8]) -> Result<(), Emit> {
            self.0.push(bytes.to_vec());
            Ok(())
        }
    }

    /// One tick, and every vector it wrote, as text.
    fn vectors_of(shell: &mut Shell, band: &mut Band) -> Vec<String> {
        let mut screen = EveryVector::default();
        commit_frame(
            shell,
            band,
            &mut screen,
            &mut FrameFailures::default(),
            Instant::now(),
            Reconciled,
        )
        .expect("the tick");
        screen
            .0
            .into_iter()
            .map(|bytes| String::from_utf8(bytes).expect("utf-8"))
            .collect()
    }

    /// The bytes that open a synchronized update with the caret hidden, and
    /// the ones that end one and show it -- upstream's frame
    /// (`render_engine/terminal_diff.zig:611-616`, `:643-644`), spelt out for
    /// the reason every needle here is.
    const OPENS: &str = "\u{1b}[?2026h\u{1b}[?25l";
    const CLOSES: &str = "\u{1b}[?2026l\u{1b}[?25h";

    /// `vector` without the window title a frame writes **ahead of** its
    /// update (`OSC 0 ; … ST`, upstream's position: a write of its own
    /// between two frames, `syncTerminalTitleWith`,
    /// `app_session_runtime.zig:3608-3629`) -- and the vector unchanged when it
    /// has none.
    fn untitled(vector: &str) -> &str {
        if let Some(rest) = vector.strip_prefix("\u{1b}]0;") {
            if let Some(end) = rest.find("\u{1b}\\") {
                return &rest[end + 2..];
            }
        }
        vector
    }

    /// The one-based rows every `CUP` in `text` addresses, in order.
    fn rows_addressed(text: &str) -> Vec<u16> {
        let mut rows = Vec::new();
        let mut rest = text;
        while let Some(at) = rest.find("\u{1b}[") {
            let tail = &rest[at + 2..];
            let end = tail
                .find(|c: char| !(c.is_ascii_digit() || c == ';'))
                .unwrap_or(tail.len());
            if tail[end..].starts_with('H') {
                if let Some((row, _)) = tail[..end].split_once(';') {
                    rows.extend(row.parse::<u16>().ok());
                }
            }
            rest = &tail[end..];
        }
        rows
    }

    /// `vector` is **one** synchronized update that carries `document` and
    /// then the band under it, and ends on the caret: `?2026h ?25l`, the
    /// document's rows, the band's rows (some row at or below `band_top` is
    /// addressed after the document text), a `CUP`, `?2026l ?25h` -- the order
    /// upstream composes a frame in (`composeWireFrame`,
    /// `render_engine/terminal_diff.zig:604-645`).
    #[track_caller]
    fn one_update(vector: &str, document: &str, band_top: u16) {
        // A title, if the frame owes one, is ahead of the update and is the
        // only thing that may be.
        let vector = untitled(vector);
        assert!(
            vector.starts_with(OPENS),
            "the vector does not open its synchronized update first: {vector:?}"
        );
        assert!(
            vector.ends_with(CLOSES),
            "the vector does not end the update and show the caret last: {vector:?}"
        );
        assert_eq!(
            (
                vector.matches("\u{1b}[?2026h").count(),
                vector.matches("\u{1b}[?2026l").count(),
                vector.matches("\u{1b}[?25h").count(),
            ),
            (1, 1, 1),
            "one update, closed once, the caret shown once: {vector:?}"
        );
        let body = &vector[OPENS.len()..vector.len() - CLOSES.len()];
        let text = body
            .find(document)
            .unwrap_or_else(|| panic!("{document:?} is not inside the update: {vector:?}"));
        assert!(
            rows_addressed(&body[text..])
                .iter()
                .any(|row| *row >= band_top),
            "no band row (from {band_top}) is painted after {document:?} in the same update: \
             {vector:?}"
        );
        let caret = body.rfind("\u{1b}[").expect("a sequence");
        assert!(
            body[caret..].ends_with('H') && rows_addressed(&body[caret..]).len() == 1,
            "the update does not end on the caret's CUP: {vector:?}"
        );
    }

    /// A composed update's two parts: the document's rows, and the band's
    /// frame behind them -- told apart by the frame the band built last
    /// ([`Band::frame_bytes`]), which is exactly the band part's own bytes.
    #[track_caller]
    fn parts<'a>(update: &'a str, band: &Band) -> (&'a str, &'a str) {
        let frame = std::str::from_utf8(band.frame_bytes()).expect("utf-8");
        assert!(
            !frame.starts_with(OPENS),
            "the band's last frame was not built as part of an update: {frame:?}"
        );
        let update = untitled(update);
        let at = update
            .rfind(frame)
            .unwrap_or_else(|| panic!("the band's frame is not in the update: {update:?}"));
        assert!(update.starts_with(OPENS), "not an update: {update:?}");
        (&update[OPENS.len()..at], &update[at..])
    }

    #[cfg(feature = "fault-injection")]
    #[test]
    fn a_first_update_with_long_rows_and_a_short_band_is_torn_inside_its_band() {
        // The premise of the band-tear rows of the matrix (smoke 3d's
        // `partial-frame-once`, 3c's `partial-frame`), held by the composer
        // rather than by a launch that happens to be short: those faults tear
        // the first update's **band**, and only a tear past every row is one.
        // Half of a first update whose rows outweigh its band is inside the
        // rows. The mark the composer hands the fault (`fault::mark_update`)
        // is where the band's part begins, and the tear is halfway into it.
        let mut shell = shell();
        let mut band = Band::new();
        for n in 1..=12 {
            shell.write_transcript(&format!("{n:02} {}\n", "w".repeat(70)));
        }
        let vectors = vectors_of(&mut shell, &mut band);
        assert_eq!(vectors.len(), 1, "the first tick is one write: {vectors:?}");
        let update = &vectors[0];
        let (opener, rows_end, len) = super::super::fault::marked().expect("the update was marked");
        assert_eq!(len, update.len(), "the mark is not this update's");
        let (rows, frame) = parts(update, &band);
        let lead = update.len() - untitled(update).len();
        assert!(lead > 0, "the first frame owes the title: {update:?}");
        assert_eq!(opener, lead + OPENS.len());
        assert_eq!(
            rows_end,
            opener + rows.len(),
            "the mark is not where the band's part begins: {update:?}"
        );
        assert!(rows.contains(&format!("12 {}", "w".repeat(70))), "{rows:?}");
        assert!(frame.contains(COMPOSER_MARKER), "{frame:?}");
        assert!(
            len / 2 < rows_end,
            "the premise: half of this update ({}) is inside its rows (to {rows_end})",
            len / 2
        );
        let at = super::super::fault::band_tear(rows_end, len).expect("a band after the rows");
        assert!(
            rows_end < at && at < len - CLOSES.len(),
            "the tear ({at}) is not inside the band's part ({rows_end}..{len})"
        );
    }

    #[test]
    fn a_streamed_answers_rows_land_in_the_update_that_paints_the_band_under_them() {
        // T4's finding: every document append was its own vector **ahead** of
        // the band's frame, outside any synchronized update, so a terminal
        // could present the answer's new row with the band still where the
        // scroll left it. Upstream's appends are movement bytes inside the
        // frame (`terminal_diff.zig:611-616`). On a floating band, where the
        // rows take the band's old place, and on one pinned at the bottom,
        // where every new row is a scroll.
        for floating_band in [true, false] {
            let mut shell = if floating_band { floating() } else { shell() };
            let mut band = Band::new();
            let _ = vectors_of(&mut shell, &mut band);
            shell.start_turn();
            let _ = vectors_of(&mut shell, &mut band);
            for chunk in [
                "STREAM-HEAD the first line of a streamed answer, long enough that it ",
                "wraps past the right edge of an eighty-column screen.\n\n",
                "A second paragraph STREAM-TAIL",
            ] {
                shell.apply(UiEvent::Delta(chunk.to_string()));
                shell.flush_paced();
                assert!(shell.owes_document(), "{chunk:?} owed nothing");
                let vectors = vectors_of(&mut shell, &mut band);
                assert_eq!(
                    vectors.len(),
                    1,
                    "one write for the tick that streamed {chunk:?} (floating: \
                     {floating_band}): {vectors:?}"
                );
                let marker = chunk.split_whitespace().last().expect("a word");
                one_update(&vectors[0], marker, shell.geometry.band_top());
            }
        }
    }

    #[test]
    fn a_notice_lands_in_the_update_that_paints_the_band_under_it() {
        let mut shell = floating();
        let mut band = Band::new();
        shell.write_transcript("an answer above the notice");
        let _ = vectors_of(&mut shell, &mut band);
        shell.route_bytes(b"/version\r");
        assert!(shell.owes_document(), "the notice owed nothing");
        let vectors = vectors_of(&mut shell, &mut band);
        assert_eq!(vectors.len(), 1, "{vectors:?}");
        one_update(&vectors[0], "version", shell.geometry.band_top());
    }

    #[test]
    fn every_rewrite_of_a_tool_group_lands_in_the_update_that_paints_the_band_under_it() {
        // The group is the document block written more than once: each call
        // that starts rewrites its rows where they stand, and what it came to
        // changes nothing on a row of reads.
        let mut shell = floating();
        let mut band = Band::new();
        shell.start_turn();
        shell.apply(UiEvent::Delta("Looking first.\n".to_string()));
        shell.flush_paced();
        let _ = vectors_of(&mut shell, &mut band);
        for call in 0..3 {
            let path = format!("file-{call}.txt");
            for event in a_call(&format!("call-{call}"), &path) {
                shell.apply(event);
            }
            assert!(shell.owes_document(), "call {call} changed nothing");
            let vectors = vectors_of(&mut shell, &mut band);
            assert_eq!(vectors.len(), 1, "call {call}: {vectors:?}");
            one_update(&vectors[0], &path, shell.geometry.band_top());
        }
    }

    #[test]
    fn a_submitted_prompts_card_lands_in_the_update_that_clears_the_composer() {
        let mut shell = floating();
        let mut band = Band::new();
        let _ = vectors_of(&mut shell, &mut band);
        shell.route_bytes(b"CARD-MARKER please\r");
        assert!(shell.owes_document(), "the card owed nothing");
        let vectors = vectors_of(&mut shell, &mut band);
        assert_eq!(vectors.len(), 1, "{vectors:?}");
        one_update(&vectors[0], "CARD-MARKER", shell.geometry.band_top());
    }

    #[test]
    fn the_welcome_after_a_reset_lands_in_the_update_that_paints_the_fresh_band() {
        // Upstream's `/clear` is two updates: the handoff, with the caret left
        // hidden (`transcript/runtime.zig:4904-4935`), then the fresh session
        // -- the welcome line *and* the band -- in the second
        // (`finishLiveSessionTransition`, `app_session_runtime.zig:2012-2018`;
        // `.prd/tui-phase4/receipts/t4/`).
        let mut shell = floating();
        let mut band = Band::new();
        let lines: Vec<String> = (1..=10).map(|n| format!("line {n}")).collect();
        shell.write_transcript(&lines.join("\n"));
        shell.end_transcript_line();
        let _ = vectors_of(&mut shell, &mut band);

        shell.route_bytes(b"/clear\r");
        let vectors = vectors_of(&mut shell, &mut band);
        assert_eq!(
            vectors.len(),
            2,
            "the handoff, then the fresh screen: {vectors:?}"
        );
        assert!(
            vectors[0].starts_with(OPENS) && vectors[0].ends_with("\u{1b}[?2026l"),
            "the handoff is an update of its own that leaves the caret hidden: {vectors:?}"
        );
        let welcome = super::super::shell::welcome_line(shell.palette()).drawn();
        one_update(&vectors[1], &welcome, shell.geometry.band_top());
    }

    #[test]
    fn a_resize_repaint_and_the_row_it_owes_are_one_update() {
        // A screen that changed size is blanked and gets a whole band; a row
        // the document is owed in the same tick lands in that same update,
        // between the two.
        let mut shell = shell();
        let mut band = Band::new();
        let _ = vectors_of(&mut shell, &mut band);
        shell.write_transcript("RESIZE-ROW owed across the resize");
        adopt_resize(&mut shell, &mut band, || (30, 100));
        let vectors = vectors_of(&mut shell, &mut band);
        assert_eq!(vectors.len(), 1, "{vectors:?}");
        one_update(&vectors[0], "RESIZE-ROW", shell.geometry.band_top());
        let row = vectors[0].find("RESIZE-ROW").expect("the row");
        assert!(
            vectors[0][..row].contains("\u{1b}[30;1H\u{1b}[K")
                && vectors[0][row..].contains(&format!("\u{1b}[{};1H", shell.geometry.input_first)),
            "the whole screen was not written again around the row: {vectors:?}"
        );
    }

    #[test]
    fn a_streamed_answer_costs_one_write_per_frame() {
        // The syscall count T8 was asked to watch: one vector per tick that
        // paints, where every append used to be one of its own. Counted as
        // vectors (`EveryVector`), which is one `write(2)` each on a
        // descriptor that takes the whole vector (`super::super::deliver`).
        let mut shell = shell();
        let mut band = Band::new();
        let _ = vectors_of(&mut shell, &mut band);
        shell.start_turn();
        let _ = vectors_of(&mut shell, &mut band);
        let words: Vec<String> = (0..60).map(|n| format!("word{n} ")).collect();
        let mut per_tick = Vec::new();
        for (index, word) in words.iter().enumerate() {
            shell.apply(UiEvent::Delta(if index % 12 == 11 {
                format!("{word}\n")
            } else {
                word.clone()
            }));
            shell.flush_paced();
            per_tick.push(vectors_of(&mut shell, &mut band).len());
        }
        eprintln!(
            "a streamed answer: {} writes over {} ticks ({per_tick:?})",
            per_tick.iter().sum::<usize>(),
            per_tick.len()
        );
        assert!(
            per_tick.iter().all(|writes| *writes == 1),
            "a tick that painted wrote more than one vector: {per_tick:?}"
        );
    }

    #[test]
    fn the_document_append_comes_before_the_band_it_scrolls_inside_one_update() {
        // The append moves the whole screen up, the band's own rows included.
        // A band painted first is a band drawn on rows the scroll then takes,
        // and nothing repaints it until something else changes -- so inside
        // the one update the two share, the append's bytes come first, as
        // upstream's movement bytes precede its band (`composeWireFrame`,
        // `render_engine/terminal_diff.zig:604-645`).
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut screen = FlakyScreen {
            refusals: 0,
            kind: io::ErrorKind::BrokenPipe,
            written: Vec::new(),
        };
        shell.write_transcript("answered");

        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the append and the frame");

        let text = String::from_utf8(screen.written).expect("utf-8");
        assert!(
            untitled(&text).starts_with(&format!("{OPENS}\u{1b}[24;1H\n\u{1b}[21;1Hanswered")),
            "the append did not scroll the screen and place the row: {text:?}"
        );
        let (document, frame) = parts(&text, &band);
        assert!(
            document.contains("answered") && !frame.contains("answered"),
            "the band was painted before the append that scrolls it: {text:?}"
        );
        assert!(
            frame.contains("\u{1b}[22;1H") && text.ends_with(CLOSES),
            "the band was never repainted onto the rows the scroll left it: {text:?}"
        );
    }

    /// The session as it opens: nothing on the screen yet, so the band
    /// floats on its first rows.
    fn floating() -> Fixture {
        let mut fixture = shell();
        fixture.shell.document_landed(0);
        fixture
    }

    fn committed(shell: &mut Shell, band: &mut Band) -> String {
        let mut failures = FrameFailures::default();
        let mut screen = FlakyScreen {
            refusals: 0,
            kind: io::ErrorKind::BrokenPipe,
            written: Vec::new(),
        };
        commit_frame(
            shell,
            band,
            &mut screen,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the append and the frame");
        String::from_utf8(screen.written).expect("utf-8")
    }

    /// One tool call's two events, as the runtime sends them for a call that
    /// ran to its end.
    fn a_call(id: &str, path: &str) -> [UiEvent; 2] {
        [
            UiEvent::ToolStart {
                call_id: id.to_string(),
                tool: "read_file".to_string(),
                shown: crate::tools::read::READ_FILE.shown(&serde_json::json!({ "path": path })),
            },
            UiEvent::ToolResult {
                call_id: id.to_string(),
                tool: "read_file".to_string(),
                ok: true,
                detail: String::new(),
                outcome: crate::tools::Outcome::Finished,
                changes: None,
                file: None,
            },
        ]
    }

    #[test]
    fn every_rewrite_of_an_open_tool_group_passes_the_output_check() {
        // **The group is the one document block that is written more than
        // once**, and every write of it goes through the same preflight a
        // streamed answer does (`Band::append_floating` -> `check::preflight`,
        // against the rows it was handed). A rewrite the check refused would
        // stay owed and the screen would keep the stale block, so "the
        // document owes nothing after every tick" is the claim -- on a band
        // floating under a short document, and on one pinned under a full
        // screen, where the group is taller than the rows above the band and
        // its header has already gone into scrollback.
        for (floating_band, calls) in [(true, 3), (false, 40)] {
            let mut shell = if floating_band { floating() } else { shell() };
            let mut band = Band::new();
            shell.apply(UiEvent::Delta("Looking first.\n".to_string()));
            shell.flush_paced();
            let _ = committed(&mut shell, &mut band);
            for call in 0..calls {
                // One that failed keeps a row of its own, so the group grows
                // by a row each time -- a write this tick has to make, not a
                // no-op that would pass for the wrong reason.
                a_command_failed(&mut shell, &format!("call-{call}"), &format!("make {call}"));
                assert!(shell.owes_document(), "call {call} changed nothing");
                let written = committed(&mut shell, &mut band);
                assert!(
                    !shell.owes_document(),
                    "a rewrite of the group was refused at call {call} \
                     (floating: {floating_band}): {written:?}"
                );
            }
            shell.apply(UiEvent::Delta("Done.".to_string()));
            shell.apply(UiEvent::TurnEnded { failure: None });
            shell.flush_paced();
            let written = committed(&mut shell, &mut band);
            assert!(!shell.owes_document(), "{written:?}");
            assert!(
                written.contains("Done."),
                "the text after the group never landed: {written:?}"
            );
        }
    }

    #[test]
    fn switching_collapse_on_collapses_the_groups_still_on_the_screen() {
        // `fx-settings-collapse-40x120-collapse-on`: a closed group on the
        // screen loses its call rows at once, the answer under it moves up,
        // and the band floats up with the document -- before anything else
        // the tick writes. On upstream's 40 rows, where the menu leaves the
        // group on the screen.
        let mut shell = shell_of(40, 120);
        shell.document_landed(0);
        let mut band = Band::new();
        let now = Instant::now();
        shell.route_bytes(b"look\r");
        committed(&mut shell, &mut band);
        shell.start_turn();
        for event in a_call("call-1", "a.txt")
            .into_iter()
            .chain(a_call("call-2", "b.txt"))
        {
            shell.apply(event);
        }
        a_command_ran(&mut shell, "call-3", "ls");
        shell.apply(UiEvent::Delta("Read both.\n".to_string()));
        shell.apply(UiEvent::TurnEnded { failure: None });
        shell.flush_paced();
        shell.settle_band(now);
        let painted = committed(&mut shell, &mut band);
        assert!(painted.contains("Read a.txt, b.txt"), "{painted:?}");
        let before = shell.document_rows();

        shell.route_bytes(b"/settings\r");
        committed(&mut shell, &mut band);
        shell.route_bytes(b"\x1b[B\x1b[B\x1b[B\x1b[B\x1b[C");
        assert!(shell.owes_collapse(), "the switch owed the screen nothing");
        let written = committed(&mut shell, &mut band);
        assert!(!shell.owes_collapse(), "the collapse is still owed");

        let moved = written
            .find("Read both.")
            .unwrap_or_else(|| panic!("the line under the group did not move: {written:?}"));
        let saved = written
            .find("saved to global settings")
            .unwrap_or_else(|| panic!("the switch said nothing: {written:?}"));
        assert!(
            moved < saved,
            "the collapse came after the append: {written:?}"
        );
        assert!(
            !written[..moved].contains('\n'),
            "the collapse scrolled the screen: {written:?}"
        );
        // Two rows fewer, and the notice's two rows more.
        assert_eq!(shell.document_rows(), before - 2 + 2);
        assert_eq!(
            shell.geometry.band_top(),
            u16::try_from(shell.document_rows()).expect("a short document") + 1,
            "the band is not under the document"
        );

        // Switched off, nothing on the screen is owed anything: the calls of a
        // group written collapsed were never there to put back.
        shell.route_bytes(b"\x1b[C");
        assert!(!shell.owes_collapse());
    }

    #[test]
    fn an_open_group_collapsed_gives_its_call_rows_back_to_what_comes_next() {
        // The group the turn is still writing is the transcript's open block,
        // rewritten rather than moved: collapsed, it writes its call rows
        // blank -- and they are the document's no longer, so what is written
        // next lands right under the group's own blank row, as upstream's
        // re-render puts it (`fx-settings-collapse-40x120-running`: the
        // header, one blank, the next row).
        let mut shell = shell_of(40, 120);
        shell.document_landed(0);
        let mut band = Band::new();
        let now = Instant::now();
        shell.route_bytes(b"look\r");
        committed(&mut shell, &mut band);
        shell.start_turn();
        for event in a_call("call-1", "a.txt")
            .into_iter()
            .chain(a_call("call-2", "b.txt"))
        {
            shell.apply(event);
        }
        a_command_ran(&mut shell, "call-3", "ls");
        shell.settle_band(now);
        committed(&mut shell, &mut band);
        // The header, two rows and the group's blank row end the document.
        let header = u16::try_from(shell.document_rows()).expect("a short document") - 3;
        let before = shell.document_rows();

        shell.route_bytes(b"/settings\r");
        committed(&mut shell, &mut band);
        shell.route_bytes(b"\x1b[B\x1b[B\x1b[B\x1b[B\x1b[C");
        let written = committed(&mut shell, &mut band);

        let said = written
            .find("collapse tool calls:")
            .unwrap_or_else(|| panic!("the switch said nothing: {written:?}"));
        let placed = written[..said]
            .rfind(";1H")
            .and_then(|end| {
                let start = written[..end].rfind('[')? + 1;
                written[start..end].parse::<u16>().ok()
            })
            .unwrap_or_else(|| panic!("the notice was not placed: {written:?}"));
        assert_eq!(
            placed,
            header + 2,
            "the notice is not under the collapsed group's blank row: {written:?}"
        );
        // Two rows given back, and the notice's two taken.
        assert_eq!(shell.document_rows(), before - 2 + 2);
    }

    /// The words on `band`'s screen, a row each, as the terminal holds them.
    fn on_the_screen(band: &Band) -> Vec<String> {
        use super::super::grid::Cell;
        let grid = band.shadow();
        (1..=grid.rows())
            .map(|line| {
                let row: String = (1..=grid.cols())
                    .filter_map(|column| match grid.cell(line, column) {
                        Some(Cell::Lead { grapheme, .. }) => Some(grapheme.to_string()),
                        Some(Cell::Empty) => Some(" ".to_string()),
                        _ => None,
                    })
                    .collect();
                row.trim_end().to_string()
            })
            .collect()
    }

    /// The screen after an answer of `rows` paragraphs was cut and the whole
    /// one took its place, and everything that was written for it.
    fn restarted(rows: usize) -> (Vec<String>, String) {
        let mut shell = floating();
        let mut band = Band::new();
        // The record of the screen begins with the first frame.
        committed(&mut shell, &mut band);
        shell.route_bytes(b"question\r");
        committed(&mut shell, &mut band);
        shell.start_turn();
        let half: Vec<String> = (1..=rows).map(|row| format!("half row {row}")).collect();
        shell.apply(UiEvent::Delta(half.join("\n\n")));
        shell.apply(UiEvent::Output(crate::agent::tokens::Progress::Settled(9)));
        shell.apply(UiEvent::Retrying {
            cause: "Connection lost".to_string(),
            attempt: 2,
            wants_model: false,
            delay: Duration::from_secs(1),
        });
        shell.flush_paced();
        shell.settle_band(Instant::now());
        let mut written = committed(&mut shell, &mut band);
        assert!(
            on_the_screen(&band).contains(&format!("  half row {rows}")),
            "the unfinished line is not shown while the turn waits"
        );
        shell.apply(UiEvent::Restarted);
        shell.apply(UiEvent::Delta("WHOLE answer\n".to_string()));
        shell.apply(UiEvent::TurnEnded { failure: None });
        shell.flush_paced();
        shell.settle_band(Instant::now());
        written.push_str(&committed(&mut shell, &mut band));
        (on_the_screen(&band), written)
    }

    #[test]
    fn a_half_answer_still_on_the_screen_is_gone_and_leaves_no_gap() {
        let (screen, _) = restarted(3);
        let shown: Vec<&str> = screen.iter().map(String::as_str).collect();
        let card = shown
            .iter()
            .position(|row| row.contains("question"))
            .unwrap_or_else(|| panic!("no card: {screen:#?}"));
        assert_eq!(
            shown[card + 1..card + 3],
            ["", "  WHOLE answer"],
            "{screen:#?}"
        );
        assert!(
            !shown.iter().any(|row| row.contains("half row")),
            "{screen:#?}"
        );
        assert_eq!(shown[card + 3], "", "{screen:#?}");
        assert!(
            shown[card + 4].contains("0s"),
            "rows stand between the answer and its summary: {screen:#?}"
        );
    }

    #[test]
    fn a_half_answer_that_has_begun_to_scroll_away_stays_whole_above_the_new_one() {
        // The terminal's own scrollback holds its first rows, and nothing
        // takes those back: half of a half answer would be worse than all of
        // it (fx's e2e, `a half answer that scrolled into history stays`).
        let (screen, written) = restarted(80);
        let at = |words: &str| {
            screen
                .iter()
                .position(|row| row == words)
                .unwrap_or_else(|| panic!("no `{words}`: {screen:#?}"))
        };
        assert!(at("  half row 80") < at("  \u{21bb} Restarted the answer"));
        assert!(at("  \u{21bb} Restarted the answer") < at("  WHOLE answer"));
        assert!(written.contains("half row 1"), "the first rows were lost");
    }

    #[test]
    fn rows_an_append_scrolled_off_the_screen_are_not_counted_as_on_it() {
        // `settings-collapse`'s `running` screen, on 24 rows: a command's group
        // lands in the same tick as its permission question, so it is written
        // under a band the question has already pinned to the bottom row, and
        // the rows that do not fit scroll the screen. Those rows left the top
        // of it: the document on the screen still ends directly above the band.
        // When the question goes and the band shrinks back, the turn's row is
        // the row under the group's own blank one, as upstream's is
        // (`fx-settings-collapse-40x120-running`: the header, one blank, the
        // activity row) -- not under two rows that are not there.
        let mut shell = floating();
        let mut band = Band::new();
        let now = Instant::now();
        let lines: Vec<String> = (1..=12).map(|n| format!("line {n}")).collect();
        shell.write_transcript(&lines.join("\n"));
        shell.end_transcript_line();
        committed(&mut shell, &mut band);
        shell.route_bytes(b"run it\r");
        committed(&mut shell, &mut band);
        shell.start_turn();
        shell.settle_band(now);
        committed(&mut shell, &mut band);

        let [start, _] = a_call("call-1", "notes.txt");
        shell.apply(start);
        shell.apply(asked_inline());
        shell.settle_band(now);
        let written = committed(&mut shell, &mut band);
        let (document, _) = parts(&written, &band);
        assert!(
            document.contains("Reading notes.txt"),
            "the group was not written before the band: {written:?}"
        );
        // An append writes each row on the row above the band and scrolls the
        // screen before the next, so the last row it placed before the frame
        // is where the group's trailing blank row stays.
        let group_bottom = document
            .rfind(";1H")
            .and_then(|end| {
                let start = document[..end].rfind('[')? + 1;
                document[start..end].parse::<u16>().ok()
            })
            .unwrap_or_else(|| panic!("the group's last row was not placed: {written:?}"));
        assert!(
            written.contains(&format!("\u{1b}[{};1H\n", shell.geometry.rows)),
            "the group did not scroll the screen, so this case proves nothing: {written:?}"
        );
        assert_eq!(
            shell.geometry.content_bottom, group_bottom,
            "the band is not directly under the group: {written:?}"
        );
        assert!(
            shell.document_rows() <= u32::from(shell.geometry.content_bottom),
            "the document is counted {} rows deep on a screen whose band starts on row {}",
            shell.document_rows(),
            shell.geometry.band_top()
        );

        shell.reconcile_approval();
        shell.route_bytes(b"1");
        shell.settle_band(now);
        committed(&mut shell, &mut band);

        assert_eq!(
            shell.geometry.activity,
            Some(group_bottom + 1),
            "the turn's row is not under the group's blank row: {:?}",
            shell.geometry
        );
    }

    #[test]
    fn a_band_under_a_short_document_follows_it_down_instead_of_scrolling_it() {
        let mut shell = floating();
        let mut band = Band::new();
        assert_eq!(shell.geometry.band_top(), 1, "nothing above the band yet");
        shell.write_transcript("answered");

        let text = committed(&mut shell, &mut band);

        assert!(
            !text.contains("\u{1b}[24;1H\n"),
            "a document shorter than the screen scrolled it: {text:?}"
        );
        assert!(
            untitled(&text).starts_with(&format!("{OPENS}\u{1b}[1;1Hanswered")),
            "the row was not placed on the screen's first row: {text:?}"
        );
        assert_eq!(shell.document_rows(), 1);
        assert_eq!(
            (shell.geometry.band_top(), shell.geometry.hint),
            (2, 4),
            "the band did not follow the document down"
        );
        let (_, frame) = parts(&text, &band);
        assert!(
            frame.contains("\u{1b}[2;1H"),
            "the band was not painted under the row: {text:?}"
        );
    }

    #[test]
    fn a_document_that_outgrows_the_screen_scrolls_only_the_rows_past_its_bottom() {
        let mut shell = floating();
        let mut band = Band::new();
        let lines: Vec<String> = (1..=30).map(|n| format!("line {n}")).collect();
        shell.write_transcript(&lines.join("\n"));

        let text = committed(&mut shell, &mut band);

        // 24 rows hold 21 document rows above a three-row band: the other 9
        // scroll, each after the row it carries off was on the screen.
        assert_eq!(
            text.matches("\u{1b}[24;1H\n").count(),
            9,
            "the wrong number of rows scrolled: {text:?}"
        );
        assert!(text.contains("\u{1b}[1;1Hline 1"), "{text:?}");
        assert!(text.contains("\u{1b}[21;1Hline 30"), "{text:?}");
        assert_eq!(
            (shell.geometry.band_top(), shell.geometry.hint),
            (22, 24),
            "a full screen leaves the band at the bottom"
        );
    }

    #[test]
    fn a_reset_floats_the_band_back_up_under_the_welcome_line() {
        let mut shell = floating();
        let mut band = Band::new();
        let lines: Vec<String> = (1..=30).map(|n| format!("line {n}")).collect();
        shell.write_transcript(&lines.join("\n"));
        committed(&mut shell, &mut band);
        assert_eq!(shell.geometry.band_top(), 22);

        shell.route_bytes(b"/clear\r");
        let text = committed(&mut shell, &mut band);

        // The twenty-one document rows still on the screen go to scrollback;
        // the nine that had already left it are there already.
        assert!(
            text.starts_with(&format!(
                "\u{1b}[?2026h\u{1b}[?25l\u{1b}[22;1H\u{1b}[J\u{1b}[24;1H{}\u{1b}[?2026l",
                "\n".repeat(21)
            )),
            "{text:?}"
        );
        // Upstream's fresh screen: the welcome line on row 1, a blank row,
        // and the band from row 3 (`fx-sessions-40x120-new.txt`).
        assert!(text.contains("\u{1b}[1;1H"), "{text:?}");
        assert_eq!(shell.document_rows(), 2);
        assert_eq!(
            shell.geometry.band_top(),
            3,
            "the band did not float under the welcome line: {:?}",
            shell.geometry
        );
    }

    #[test]
    fn a_reset_hands_to_scrollback_what_a_held_speed_save_said_before_it() {
        // Upstream saves on the command's own thread (`applyFastMode`,
        // `session_commands.zig:781-797`), so a `/clear` typed after `/fast`
        // hands off a screen that already holds what the save had to say. Here
        // the write is the band's writer's; the reset waits for it, writes what
        // it said, and hands the old screen off only once those rows have
        // landed -- the handoff's scroll carries them.
        let mut shell = floating();
        let mut band = Band::new();
        shell.save_speeds_by_hand();
        shell.apply(UiEvent::CatalogLoaded {
            due: catalog_due(crate::provider::model::REFRESH_INTERVAL),
            provider: crate::provider::ProviderId::Gateway,
            entries: vec![crate::provider::model::CatalogEntry {
                // The model a session over an empty profile is in.
                id: crate::config::DEFAULT_MODEL.to_string(),
                aliases: Vec::new(),
                name: None,
                efforts: Vec::new(),
                max_context: None,
                facts: crate::provider::model::ModelFacts {
                    fast: true,
                    ..Default::default()
                },
            }],
        });
        committed(&mut shell, &mut band);
        let before = shell.document_rows();

        shell.route_bytes(b"/fast\r");
        shell.deliver_speed_save(
            1,
            Some(super::super::notice::Notice::neutral(
                "fast",
                "saved to global settings (scope=global); fresh sessions here use \
                 higher-precedence model=process_override",
            )),
        );
        shell.route_bytes(b"/clear\r");
        // The first frame lands the old screen's last rows and hands off
        // nothing yet.
        let landed = committed(&mut shell, &mut band);
        assert!(
            landed.contains("higher-precedence model=process_override"),
            "the save's line was dropped: {landed:?}"
        );
        // The change itself is in the status line.
        assert!(landed.contains("\u{1b}[38;5;245mfast: on"), "{landed:?}");
        let welcome = super::super::shell::welcome_line(shell.palette()).drawn();
        assert!(!landed.contains(&welcome), "{landed:?}");
        assert!(shell.owes_handoff());
        let carried = shell.document_rows();
        assert!(carried > before, "{before} -> {carried}");
        // The next hands all of it off -- the save's rows with the rest --
        // and the fresh screen starts on the welcome line.
        let handed = committed(&mut shell, &mut band);
        assert!(!shell.owes_handoff());
        let scroll_at = handed
            .find("\u{1b}[J\u{1b}[24;1H")
            .unwrap_or_else(|| panic!("no handoff: {handed:?}"));
        let welcome_at = handed
            .find(&format!("\u{1b}[1;1H{welcome}"))
            .unwrap_or_else(|| panic!("no welcome line: {handed:?}"));
        assert!(scroll_at < welcome_at, "{handed:?}");
        assert!(!handed.contains("saved to"), "written again: {handed:?}");
    }

    #[test]
    fn the_reset_vector_for_a_ten_row_document_on_a_24_row_screen() {
        // The report's own case, spelled out byte for byte. A floating band
        // under ten document rows sits on rows 11 to 13; the reset erases from
        // row 11 down, scrolls the ten rows off the top from the bottom row,
        // and then the welcome line and its blank row land on rows 1 and 2,
        // with the band painted from row 3.
        let mut shell = floating();
        let mut band = Band::new();
        let lines: Vec<String> = (1..=10).map(|n| format!("line {n}")).collect();
        shell.write_transcript(&lines.join("\n"));
        shell.end_transcript_line();
        committed(&mut shell, &mut band);
        assert_eq!(shell.document_rows(), 10);
        assert_eq!(shell.geometry.band_top(), 11);

        shell.route_bytes(b"/reset\r");
        let text = committed(&mut shell, &mut band);

        let handoff = format!(
            "\u{1b}[?2026h\u{1b}[?25l\u{1b}[11;1H\u{1b}[J\u{1b}[24;1H{}\u{1b}[?2026l",
            "\n".repeat(10)
        );
        assert!(text.starts_with(&handoff), "{text:?}");
        let rest = &text[handoff.len()..];
        let welcome = super::super::shell::welcome_line(shell.palette()).drawn();
        let welcome_at = rest
            .find(&format!("\u{1b}[1;1H{welcome}"))
            .unwrap_or_else(|| panic!("the welcome line is not on row 1: {rest:?}"));
        let blank_at = rest
            .find("\u{1b}[2;1H\u{1b}[K")
            .unwrap_or_else(|| panic!("the welcome line's blank row is not row 2: {rest:?}"));
        // The fresh screen is the second update: the welcome line and its
        // blank row, then the band under them, in one -- upstream's
        // (`finishLiveSessionTransition`, `app_session_runtime.zig:2012-2018`).
        assert!(
            rest.starts_with(OPENS) && rest.ends_with(CLOSES),
            "{rest:?}"
        );
        let band_at = rest
            .find(&format!("\u{1b}[3;1H\u{1b}[38;5;255m{COMPOSER_MARKER}"))
            .unwrap_or_else(|| panic!("the composer is not on row 3: {rest:?}"));
        assert!(welcome_at < blank_at && blank_at < band_at, "{rest:?}");
        assert_eq!(
            rest.matches("\u{1b}[?2026h").count(),
            1,
            "the welcome line and the band are not one update: {rest:?}"
        );
        // Nothing of the old document is written again, and nothing erases a
        // screen or a scrollback.
        assert!(!rest.contains("line "), "{rest:?}");
        assert!(!text.contains("\u{1b}[3J") && !text.contains("\u{1b}[2J"));
    }

    /// A saved session of one turn, as the runtime hands it over.
    fn one_saved_turn() -> super::super::hydration::Hydration {
        use super::super::hydration::{Ending, HydratedStep, HydratedTurn, Hydration};
        Hydration {
            title: Some("first question alpha".to_string()),
            turns: vec![HydratedTurn {
                sent: "first question alpha".to_string(),
                steps: vec![HydratedStep::Text("ALPHA answer line one.".to_string())],
                ending: Ending::Concluded {
                    seconds: 0,
                    output: Some(40),
                },
                started_at_ms: 0,
                concluded_at_ms: None,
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
            next_image: 1,
        }
    }

    #[test]
    fn a_resume_resets_the_screen_and_its_scrollback_and_replays_from_row_one() {
        // `fx-sessions-40x120-resumed.full.txt`: after a picker's resume the
        // terminal holds the replay and nothing above it. Upstream writes
        // `ESC[0m ESC[2J ESC[3J ESC[H` (`terminal_diff.zig:1311-1325`); this
        // band closes every colour it opens, so its vector is the other three.
        let mut shell = floating();
        let mut band = Band::new();
        let lines: Vec<String> = (1..=10).map(|n| format!("line {n}")).collect();
        shell.write_transcript(&lines.join("\n"));
        shell.end_transcript_line();
        committed(&mut shell, &mut band);
        assert_eq!(shell.document_rows(), 10);

        shell.hydrate(one_saved_turn(), true);
        assert!(shell.owes_wipe());
        let mut screen = EveryVector::default();
        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut FrameFailures::default(),
            Instant::now(),
            Reconciled,
        )
        .expect("the resume's tick");
        assert_eq!(
            screen.0.len(),
            1,
            "the reset, the replay and the band are one write: {:?}",
            screen.0
        );
        let text = String::from_utf8(screen.0.remove(0)).expect("utf-8");

        // The first thing inside the update, ahead of the replay -- upstream's
        // reset bytes are the first movement after its `?2026h` for any reset
        // but `RIS` (`terminal_diff.zig:611-616`, `:1311-1327`) -- with the
        // session's title ahead of the update, where upstream writes a title.
        let reset = format!("{OPENS}\u{1b}[H\u{1b}[2J\u{1b}[3J");
        assert!(
            untitled(&text).starts_with(&reset),
            "the reset is not the first thing the update does: {text:?}"
        );
        assert!(
            text.starts_with("\u{1b}]0;first question alpha\u{1b}\\"),
            "{text:?}"
        );
        assert!(text.ends_with(CLOSES), "{text:?}");
        assert_eq!(text.matches("\u{1b}[3J").count(), 1, "{text:?}");
        assert!(!shell.owes_wipe(), "a reset that landed is still owed");
        let rest = &untitled(&text)[reset.len()..];
        let notice_at = rest
            .find("\u{1b}[1;1H")
            .unwrap_or_else(|| panic!("the replay does not start on row 1: {rest:?}"));
        assert!(rest[notice_at..].contains("session resumed:"), "{rest:?}");
        assert!(rest.contains("first question alpha"), "{rest:?}");
        assert!(rest.contains("ALPHA answer line one."), "{rest:?}");
        // Nothing of the old document is written again, and nothing is
        // scrolled into scrollback on the way: a reset, not a handoff.
        assert!(
            (1..=10).all(|n| !rest.contains(&format!("line {n}"))),
            "{rest:?}"
        );
        assert!(!text.contains("\u{1b}[24;1H\n"), "{text:?}");
        // The band is painted whole, under the replay and in the same
        // update: notice, blank, card, blank, answer, blank, summary, blank --
        // composer on row 9.
        let (_, frame) = parts(&text, &band);
        assert!(
            frame.contains(&format!("\u{1b}[9;1H\u{1b}[38;5;255m{COMPOSER_MARKER}")),
            "the composer is not under the replay: {rest:?}"
        );
        assert_eq!(shell.document_rows(), 8);
    }

    #[test]
    fn a_resume_owed_on_top_of_a_reset_is_only_the_reset_of_the_terminal() {
        // A `/new` whose handoff has not landed, then a resume: the handoff
        // would carry rows into a scrollback the reset is about to erase.
        let mut shell = floating();
        let mut band = Band::new();
        shell.write_transcript("line 1\nline 2\n");
        committed(&mut shell, &mut band);
        shell.route_bytes(b"/new\r");
        assert!(shell.owes_handoff());
        shell.hydrate(one_saved_turn(), true);
        assert!(!shell.owes_handoff(), "the handoff outlived the reset");
        let text = committed(&mut shell, &mut band);
        assert!(
            untitled(&text).starts_with(&format!("{OPENS}\u{1b}[H\u{1b}[2J\u{1b}[3J")),
            "{text:?}"
        );
        assert!(
            !text.contains("\u{1b}[J\u{1b}[24;1H"),
            "a handoff was written: {text:?}"
        );
        // The fresh session's welcome line went with it: a resume writes none.
        assert!(!text.contains("Run /help for commands"), "{text:?}");
    }

    #[test]
    fn a_refused_resume_update_still_owes_its_reset_and_retries_it_in_one_write() {
        // The reset is part of the resume's update now, so a terminal that
        // took none of that update took none of the reset either: it is owed
        // with the replay, and the retry is the same one write -- reset first
        // inside it -- not a reset alone and a replay after it.
        let mut shell = floating();
        let mut band = Band::new();
        shell.write_transcript("line 1\nline 2\n");
        shell.end_transcript_line();
        committed(&mut shell, &mut band);

        shell.hydrate(one_saved_turn(), true);
        let mut failures = FrameFailures::default();
        let start = Instant::now();
        let mut screen = ScriptedSink::new([Err(Emit::ZeroProgress(io::Error::new(
            io::ErrorKind::WouldBlock,
            "the screen took nothing",
        )))]);
        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("a zero-progress refusal is not fatal");
        assert_eq!(screen.calls.len(), 1, "{:?}", screen.calls);
        let refused = String::from_utf8_lossy(&screen.calls[0]).into_owned();
        assert!(
            untitled(&refused).starts_with(&format!("{OPENS}\u{1b}[H\u{1b}[2J\u{1b}[3J")),
            "the refused update did not carry the reset: {refused:?}"
        );
        assert!(
            shell.owes_wipe() && shell.owes_document(),
            "a reset the terminal never took was recorded as done"
        );

        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            at(start, 58),
            Reconciled,
        )
        .expect("the retry");
        assert_eq!(
            screen.calls.len(),
            2,
            "the retry was not one write: {:?}",
            screen.calls
        );
        let retried = String::from_utf8_lossy(&screen.calls[1]).into_owned();
        assert!(
            untitled(&retried).starts_with(&format!("{OPENS}\u{1b}[H\u{1b}[2J\u{1b}[3J")),
            "{retried:?}"
        );
        assert_eq!(retried.matches("\u{1b}[3J").count(), 1, "{retried:?}");
        assert!(retried.contains("session resumed:"), "{retried:?}");
        assert!(retried.ends_with(CLOSES), "{retried:?}");
        assert!(!shell.owes_wipe(), "a reset that landed is still owed");
    }

    #[test]
    fn a_launch_resume_resets_nothing_and_writes_no_welcome_line() {
        // `tui-resume.test.ts:330-400`: what the shell printed before
        // `fx --resume` is still above the replay. The launch has pushed it
        // into scrollback already; the replay is appended, not reset onto.
        let mut shell = floating();
        let mut band = Band::new();
        shell.hydrate(one_saved_turn(), false);
        assert!(!shell.owes_wipe());
        let text = committed(&mut shell, &mut band);
        assert!(
            !text.contains("\u{1b}[3J") && !text.contains("\u{1b}[2J"),
            "{text:?}"
        );
        assert!(!text.contains("Run /help for commands"), "{text:?}");
        assert!(text.contains("session resumed:"), "{text:?}");
    }

    #[test]
    fn a_zero_progress_append_refusal_is_retried_exactly_once_next_tick() {
        // Superseded rationale, kept as a note rather than deleted silently:
        // this case used to assert the opposite -- that a refused append was
        // *never* replayed, on the theory that a refusal of unknown shape may
        // have moved the screen before it failed. `FlakyScreen`'s refusal is a
        // `ZeroProgress` (`deliver::classify`'s own accounting: nothing was
        // taken before it failed), so that theory does not reach it -- the
        // terminal is exactly as it was, and an append never offered to it is
        // still owed. Dropping it, as the old code did by always resuming
        // after the failed index, was not the safety the comment claimed: it
        // was the row gone from the session for good.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let start = Instant::now();
        let mut screen = FlakyScreen {
            refusals: 1,
            kind: io::ErrorKind::BrokenPipe,
            written: Vec::new(),
        };
        shell.write_transcript("answered");

        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("one refusal is not the end of a session");
        assert!(screen.written.is_empty());

        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            at(start, 8),
            Reconciled,
        )
        .expect("the next tick");
        let text = String::from_utf8(screen.written).expect("utf-8");
        assert_eq!(
            text.matches("answered").count(),
            1,
            "a zero-progress refusal must land its row exactly once, not zero \
             and not twice: {text:?}"
        );
        assert!(
            text.contains("\u{1b}[22;1H"),
            "the frame the refused append asked for was never painted: {text:?}"
        );
    }

    #[test]
    fn a_zero_progress_refusal_and_what_was_ahead_of_it_both_land_next_tick_in_order() {
        // Superseded rationale, kept as a note: this case used to assert that
        // the refused row ("refused") was gone for good and only what was
        // queued behind it ("behind it") survived. That was true only because
        // the old code resumed the batch *after* the failed index for every
        // kind of refusal, including the two (`Rejected`, `ZeroProgress`) that
        // provably moved no bytes. Both are owed again now, oldest first: the
        // one that failed and the one that was never offered.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let start = Instant::now();
        let mut screen = FlakyScreen {
            refusals: 1,
            kind: io::ErrorKind::BrokenPipe,
            written: Vec::new(),
        };
        // Two document writes, because one whole line each is what the shell
        // owes per line of an answer: the first is refused, the second is never
        // tried.
        shell.write_transcript("refused\n");
        shell.write_transcript("behind it\n");

        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("one refusal is not the end of a session");
        assert!(screen.written.is_empty());

        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            at(start, 8),
            Reconciled,
        )
        .expect("the next tick");
        let text = String::from_utf8(screen.written).expect("utf-8");
        assert_eq!(
            text.matches("refused").count(),
            1,
            "the append that failed with zero progress must land exactly once: {text:?}"
        );
        assert!(
            text.contains("behind it"),
            "an append the terminal was never offered was dropped with the one \
             it was behind: {text:?}"
        );
        let refused_at = text.find("refused").expect("the retried refusal");
        let behind_at = text.find("behind it").expect("the append behind it");
        assert!(
            refused_at < behind_at,
            "the retried batch did not keep its original order: {text:?}"
        );
    }

    /// A [`Sink`] scripted at the `emit` boundary itself, unlike
    /// [`FlakyScreen`]'s [`RawWrite`] one.
    ///
    /// The seam exists for the `Emit` a whole vector can be answered with --
    /// including a `Rejected` the composer's own envelope check would mint,
    /// and a `Partial` at a chosen byte -- without a descriptor behind it.
    /// It does not exercise the checker: a refusal of **one part** of an
    /// update is the real one, through `Band::tamper_with`
    /// ([`refusing_rows_with`]).
    struct ScriptedSink {
        answers: std::collections::VecDeque<Result<(), Emit>>,
        calls: Vec<Vec<u8>>,
    }

    impl ScriptedSink {
        fn new(answers: impl IntoIterator<Item = Result<(), Emit>>) -> Self {
            Self {
                answers: answers.into_iter().collect(),
                calls: Vec::new(),
            }
        }
    }

    impl Sink for ScriptedSink {
        fn emit(&mut self, bytes: &[u8]) -> Result<(), Emit> {
            self.calls.push(bytes.to_vec());
            self.answers.pop_front().unwrap_or(Ok(()))
        }
    }

    /// A vector the output check refuses when it carries `needle`, and leaves
    /// alone otherwise. [`Band::tamper_with`] takes a function rather than a
    /// closure, so each needle is a function of its own below.
    fn refusing_rows_with(bytes: &mut Vec<u8>, needle: &[u8]) {
        if bytes.windows(needle.len()).any(|window| window == needle) {
            // A scrollback erase: refused by every declaration but a resume's.
            bytes.extend_from_slice(b"\x1b[3J");
        }
    }

    fn refusing_second(bytes: &mut Vec<u8>) {
        refusing_rows_with(bytes, b"second");
    }

    fn refusing_the_long_line(bytes: &mut Vec<u8>) {
        refusing_rows_with(bytes, b"AAAAAAAAAA");
    }

    fn refusing_the_hint(bytes: &mut Vec<u8>) {
        refusing_rows_with(bytes, HINT_MODEL.as_bytes());
    }

    /// The end of an update the band's frame is not part of: the caret is
    /// left hidden for the frame that is still owed to show it.
    const CLOSES_HIDDEN: &str = "\u{1b}[?2026l";

    #[test]
    fn a_rejected_append_in_the_middle_of_a_batch_is_retried_with_what_follows_it_and_not_what_already_landed(
    ) {
        // The cross-product the take-the-whole-batch shape makes possible to
        // get wrong: a batch of three, the first of which already landed on a
        // *previous* tick's own terms, is not the same case as a refusal
        // discovered mid-batch on the tick that offers all three together.
        // This is the second: one `commit_frame` call stages `[first, second,
        // third]` into one update, `second` is refused by its own output
        // check, and the assertion is that `first` -- written, alone, in the
        // update that tick sends -- is never reoffered, while `second` and
        // `third` are, in order, on the very next tick.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let start = Instant::now();
        let mut screen = EveryVector::default();

        shell.write_transcript("first\n");
        shell.write_transcript("second\n");
        shell.write_transcript("third\n");
        band.tamper_with(refusing_second);

        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("a rejection within budget is not fatal");
        let first = String::from_utf8_lossy(&screen.0[0]).into_owned();
        assert_eq!(
            screen.0.len(),
            1,
            "the batch must stop at the refusal, not run past it or fall short: {:?}",
            screen.0
        );
        assert!(
            first.contains("first") && !first.contains("second") && !first.contains("third"),
            "the update did not carry exactly what landed before the refusal: {first:?}"
        );
        // Its own update, and no band: the band frame waits for the rows still
        // owed above it, and the caret is left for that frame to show.
        assert!(
            first.starts_with(OPENS) && first.ends_with(CLOSES_HIDDEN) && !first.ends_with(CLOSES),
            "{first:?}"
        );

        band.untamper();
        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            at(start, 8),
            Reconciled,
        )
        .expect("the retried tail of the batch");
        let retried: Vec<String> = screen.0[1..]
            .iter()
            .map(|call| String::from_utf8_lossy(call).into_owned())
            .collect();
        assert!(
            retried.iter().any(|call| call.contains("second")),
            "the rejected append was not retried: {retried:?}"
        );
        assert!(
            retried.iter().any(|call| call.contains("third")),
            "what was queued behind the rejected append was not retried: {retried:?}"
        );
        assert!(
            !retried.iter().any(|call| call.contains("first")),
            "an append that already landed on the terminal was reoffered: {retried:?}"
        );
        assert_eq!(
            screen
                .0
                .iter()
                .filter(|call| String::from_utf8_lossy(call).contains("first"))
                .count(),
            1,
            "an append that already landed must appear exactly once across the whole run: {:?}",
            screen.0
        );
    }

    #[test]
    fn an_update_torn_inside_its_rows_ends_the_session_and_closes_the_update() {
        // The kind of failure the resume point does *not* move for: a
        // `Partial` that put part of the document's rows on the terminal --
        // some of them, perhaps, already in its scrollback. No vector this
        // session could write is known to finish that, so it is fatal on the
        // spot rather than spending the budget (`disposed`), as a torn append
        // always was. What is new is the update it tore: it is open on the
        // terminal, so the fixed cleanup vector closes it before the session
        // comes down, as upstream's does before `DocumentAppendInterrupted`
        // (`render_engine/terminal_diff.zig:648-689`).
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        // The window title told first, so the update below carries no title
        // ahead of it and three bytes past its opener are in its rows.
        let _ = vectors_of(&mut shell, &mut band);
        let torn_at = OPENS.len() + 3;
        let mut screen = ScriptedSink::new([Err(Emit::Partial {
            delivered: torn_at,
            cause: io::Error::new(io::ErrorKind::BrokenPipe, "gone mid-write"),
        })]);

        shell.write_transcript("first\n");
        shell.write_transcript("second\n");
        shell.write_transcript("third\n");

        let err = commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect_err("a partial write ends the session rather than being retried");
        assert!(err.to_string().contains(&torn_at.to_string()), "{err}");
        assert_eq!(
            screen.calls.len(),
            2,
            "the torn update and then the cleanup, and nothing else: {:?}",
            screen.calls
        );
        let update = String::from_utf8_lossy(&screen.calls[0]).into_owned();
        assert!(
            update.starts_with(OPENS) && update.contains("first") && update.contains("third"),
            "the torn vector was not the update carrying the rows: {update:?}"
        );
        assert_eq!(
            screen.calls[1],
            super::super::check::RECOVERY_CLEANUP.as_bytes(),
            "the torn update was not closed"
        );
    }

    #[test]
    fn an_update_torn_before_its_first_row_is_closed_and_offered_again_whole() {
        // The terminal took the opener and nothing after it: no cell moved, so
        // every record the staging adopted is given back, the cleanup vector
        // closes the update, and the tick is a recovered tear the next frame
        // must prove -- upstream's partial frame whose document append was
        // not reached (`interrupted` is false, `terminal_diff.zig:298-300`).
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let start = Instant::now();
        let _ = vectors_of(&mut shell, &mut band);
        let mut screen = ScriptedSink::new([Err(Emit::Partial {
            delivered: OPENS.len(),
            cause: io::Error::new(io::ErrorKind::WouldBlock, "full"),
        })]);
        shell.write_transcript("first\n");
        shell.write_transcript("second\n");

        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("a tear before the first row is recovered, not fatal");
        assert_eq!(
            screen.calls.get(1).map(Vec::as_slice),
            Some(super::super::check::RECOVERY_CLEANUP.as_bytes()),
            "the open update was not closed: {:?}",
            screen.calls
        );
        assert!(
            shell.owes_document(),
            "rows the terminal never took are no longer owed"
        );
        assert!(failures.pending_recovery, "the tear was not counted as one");

        let rows_before = shell.take_pending();
        assert_eq!(
            rows_before.len(),
            2,
            "both rows are owed again, as they were: {rows_before:?}"
        );
    }

    #[test]
    fn an_update_torn_inside_the_band_keeps_its_rows_and_rebuilds_the_band() {
        // The document went out whole and the band frame behind it did not:
        // the rows are the terminal's and are not offered again, and the band
        // is a torn band frame -- the cleanup vector, then the same frame
        // rebuilt whole (`Band::recover_primary`), in this same call.
        struct TornNearTheEnd {
            calls: Vec<Vec<u8>>,
        }
        impl Sink for TornNearTheEnd {
            fn emit(&mut self, bytes: &[u8]) -> Result<(), Emit> {
                self.calls.push(bytes.to_vec());
                if self.calls.len() == 1 {
                    return Err(Emit::Partial {
                        delivered: bytes.len() - 4,
                        cause: io::Error::new(io::ErrorKind::BrokenPipe, "gone"),
                    });
                }
                Ok(())
            }
        }
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut screen = TornNearTheEnd { calls: Vec::new() };
        shell.write_transcript("KEPT-ROW\n");

        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("a torn band frame is recovered");
        assert!(
            !shell.owes_document(),
            "rows the terminal took whole are owed again"
        );
        assert!(failures.pending_recovery, "the tear was not counted as one");
        let calls: Vec<String> = screen
            .calls
            .iter()
            .map(|call| String::from_utf8_lossy(call).into_owned())
            .collect();
        assert_eq!(
            calls.len(),
            3,
            "the update, the cleanup, the rebuild: {calls:?}"
        );
        assert_eq!(calls[1], super::super::check::RECOVERY_CLEANUP);
        assert!(
            untitled(&calls[2]).starts_with(OPENS)
                && calls[2].ends_with(CLOSES)
                && !calls[2].contains("KEPT-ROW"),
            "the rebuild is not the band's own whole frame: {calls:?}"
        );
    }

    #[test]
    fn a_zero_progress_handoff_is_retried_next_tick_and_text_queued_meanwhile_survives() {
        // A refused handoff moved no byte, so it is still owed -- it is never
        // taken until one lands -- and the tick ends there: the welcome line
        // the reset queued must not be appended under the document it was
        // supposed to replace.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let start = Instant::now();
        let mut screen = FlakyScreen {
            refusals: 1,
            kind: io::ErrorKind::BrokenPipe,
            written: Vec::new(),
        };

        shell.route_bytes(b"/clear\r");
        assert!(
            shell.owes_document(),
            "the reset's welcome line was not queued as a document row"
        );

        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("a zero-progress refusal of the handoff is not fatal");
        assert!(
            screen.written.is_empty(),
            "the refused handoff, or something behind it, reached the terminal"
        );
        assert!(shell.owes_handoff(), "a refused handoff was forgotten");

        // Text queued strictly between the refusal and the retry.
        shell.write_transcript("fresh text\n");

        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            at(start, 8),
            Reconciled,
        )
        .expect("the retried handoff");
        assert!(!shell.owes_handoff());

        let text = String::from_utf8(screen.written).expect("utf-8");
        // A band that had painted nothing claims none of the screen, so the
        // whole of it is handed off but the blank row the document ends on.
        let handoff = format!(
            "\u{1b}[?2026h\u{1b}[?25l\u{1b}[24;1H\u{1b}[J\u{1b}[24;1H{}\u{1b}[?2026l",
            "\n".repeat(23)
        );
        assert!(text.starts_with(&handoff), "{text:?}");
        assert_eq!(
            text.matches(&handoff).count(),
            1,
            "the handoff must land exactly once, not zero and not twice: {text:?}"
        );
        let welcome_at = text
            .find("Run /help for commands")
            .expect("the reset's welcome line");
        let fresh_at = text
            .find("fresh text")
            .expect("text queued while the handoff was still owed was dropped with it");
        assert!(
            welcome_at < fresh_at,
            "the retried handoff did not keep its order relative to what followed it: {text:?}"
        );
    }

    #[test]
    fn a_partial_handoff_ends_the_session_and_nothing_follows_it() {
        // The sibling that does not resume: a `Partial` handoff already put
        // some of its scroll on the terminal, and a scroll cannot be taken
        // back, so `disposed` ends the session on it rather than counting it
        // against the budget -- and nothing queued behind it is written.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut screen = HalfDeaf::taking(3);

        shell.route_bytes(b"/clear\r");

        let err = commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect_err(
            "a handoff the terminal took part of ends the session rather than being retried",
        );
        assert!(err.to_string().contains('3'), "{err}");
        assert_eq!(
            screen.written.len(),
            3,
            "something was written after the torn handoff"
        );
    }

    // -----------------------------------------------------------------------
    // the theme query a resume owes
    // -----------------------------------------------------------------------

    /// `DSR ? 996 n`, spelled here rather than imported for the reason every
    /// needle in this module's tests is: a test that read the constant it is
    /// checking would pass for whatever `super::super::theme` declared.
    const THEME_QUERY: &str = "\u{1b}[?996n";

    #[test]
    fn a_resume_asks_the_terminal_which_way_round_it_is_now() {
        // The gap mode 2031 cannot close. A stop hands the terminal back with
        // the subscription off, so whatever the user did to their theme while
        // their shell had it was said to nobody; re-announcing on the way back
        // subscribes to the *next* change and cannot report the one that was
        // missed. Armed by the resume and written by the tick, once.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the first frame");
        out.written.clear();

        shell.resync_theme();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the tick that carries the query");
        let text = String::from_utf8_lossy(&out.written).to_string();
        assert_eq!(
            text.matches(THEME_QUERY).count(),
            1,
            "the resync did not reach the terminal exactly once: {text:?}"
        );

        out.written.clear();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the tick after it");
        let text = String::from_utf8_lossy(&out.written).to_string();
        assert!(
            !text.contains(THEME_QUERY),
            "one resume put a query on every tick that followed it: {text:?}"
        );
    }

    #[test]
    fn the_modes_are_set_again_every_thirty_seconds_and_never_inside_a_paste() {
        let mut shell = shell();
        let mut out = Vec::new();
        let mut failures = FrameFailures::default();
        let start = Instant::now();
        let mut due = start + REARM;
        let mut turn = |shell: &mut Shell, now: Instant| {
            out.clear();
            rearm_modes(shell, &mut out, &mut failures, now, &mut due).expect("a re-arm");
            (
                String::from_utf8(out.clone()).expect("ascii"),
                shell.take_theme_query(),
            )
        };
        let nothing = (String::new(), false);
        let armed = ("\u{1b}[?2004h\u{1b}[?2031h".to_string(), true);
        let late = start + REARM - Duration::from_millis(1);
        assert_eq!(turn(&mut shell, late), nothing);
        assert_eq!(turn(&mut shell, start + REARM), armed);
        assert_eq!(turn(&mut shell, start + REARM + TICK), nothing);
        // A paste holds it, and its end lets it go.
        let next = start + REARM * 2;
        shell.route_read(b"\x1b[200~pasted");
        assert_eq!(turn(&mut shell, next), nothing);
        shell.route_read(b"\x1b[201~");
        shell.end_delivery();
        assert_eq!(turn(&mut shell, next + TICK), armed);
    }

    #[test]
    fn a_theme_query_reaches_a_screen_no_band_fits_on() {
        // The state a resync is worth the most in, and the one every write
        // below it refuses to make: on a screen the band cannot be painted on,
        // `commit_frame` returns without addressing a row, because a row number
        // out of a geometry that no longer describes the screen is a `CUP` the
        // terminal clamps and an append that cannot be taken back. The query
        // carries no coordinates at all, so it means the same thing on any
        // screen -- and a session can sit in this state for as long as somebody
        // leaves the window small.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        shell.render.mark_resize(Instant::now());
        assert!(shell.blind(), "this case does not start where it means to");

        shell.resync_theme();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the tick");

        assert_eq!(
            String::from_utf8_lossy(&out.written),
            THEME_QUERY,
            "a blind tick wrote something other than the query, or nothing at all"
        );
    }

    #[test]
    fn a_theme_query_is_accepted_on_either_plane_and_moves_no_cell_on_either() {
        // What the declaration can and cannot prove, asserted rather than
        // implied. These bytes touch no cell on the primary buffer and none on
        // the borrowed one, so the output check accepts them against a seed
        // that names either -- which is why `check_aside`'s plane is a
        // true statement about where the bytes land rather than a guard. A
        // future edit that gave this vector a cell would find exactly one of
        // these two accepting it.
        for on_alternate in [false, true] {
            check_aside(
                THEME_QUERY.as_bytes(),
                super::super::check::Intent::Queries(&[super::super::check::QueryId::ThemeMode]),
                on_alternate,
            )
            .unwrap_or_else(|err| panic!("on_alternate={on_alternate}: {err}"));
        }
        // And the emptiness is what carries it: a vector that placed a cell is
        // refused on both, so "accepted on either" is a statement about *this*
        // vector and not about the intent being lax.
        for on_alternate in [false, true] {
            let with_a_cell = format!("{THEME_QUERY}\u{1b}[1;1Hx");
            check_aside(
                with_a_cell.as_bytes(),
                super::super::check::Intent::Queries(&[super::super::check::QueryId::ThemeMode]),
                on_alternate,
            )
            .expect_err("a query vector that wrote a cell");
        }
    }

    #[test]
    fn a_question_on_the_other_plane_does_not_hold_the_theme_query_back() {
        // A question the band cannot show can own the terminal for minutes
        // while somebody reads a change, which is exactly long enough for a
        // background to move under it. `commit_frame` hands the rest of the
        // tick to `paint_alternate` and returns, so a query written after that
        // branch would land when the question was answered -- and the answer is
        // the moment the resync stops being worth anything.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();
        on_the_alternate_plane(&mut shell, &mut band, &mut out, &mut failures);
        assert!(band.on_alternate(), "the plane was never taken");
        out.written.clear();

        shell.resync_theme();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the tick while the question is up");

        let text = String::from_utf8_lossy(&out.written).to_string();
        assert!(
            text.starts_with(THEME_QUERY),
            "the query did not go out above the plane's own frame: {text:?}"
        );
        assert_eq!(
            shell.screen_owner(),
            ScreenOwner::Alternate,
            "the query gave the question's plane away"
        );
    }

    #[test]
    fn a_refused_theme_query_is_still_owed_on_the_next_tick() {
        // `take_theme_query` consumes the flag before the write is attempted,
        // so a refusal that moved no byte has nowhere to leave the intent but
        // `restore_theme_query` -- and nothing else ever sets it again for a
        // resume that has already been adopted. The same disposal `/clear`
        // gets, and the same reason.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let start = Instant::now();
        let mut out = FlakyScreen {
            refusals: 1,
            kind: io::ErrorKind::BrokenPipe,
            written: Vec::new(),
        };

        shell.resync_theme();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("a refused query is not fatal");
        assert!(
            out.written.is_empty(),
            "the refused query reached the terminal"
        );

        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            at(start, 8),
            Reconciled,
        )
        .expect("the retried query");
        let text = String::from_utf8_lossy(&out.written).to_string();
        assert_eq!(
            text.matches(THEME_QUERY).count(),
            1,
            "the query was forgotten, or asked twice: {text:?}"
        );
    }

    /// A session whose `/theme night` sets the terminal's own two colours, and
    /// what that is on the wire.
    fn a_session_with_a_night_theme() -> (tempfile::TempDir, Fixture) {
        a_session_with_a_theme(
            r##"{"background": "#0B3D0B", "colors": {"foreground": "#e08cff"}}"##,
        )
    }

    /// A session on a dark terminal whose profile holds `night`.
    fn a_session_with_a_theme(night: &str) -> (tempfile::TempDir, Fixture) {
        let home = tempfile::tempdir().expect("a home");
        let themes = home.path().join(".xfx/themes");
        std::fs::create_dir_all(&themes).expect("a folder");
        std::fs::write(themes.join("night.json"), night).expect("a theme");
        use std::os::unix::fs::PermissionsExt as _;
        let private = std::fs::Permissions::from_mode(0o700);
        std::fs::set_permissions(home.path().join(".xfx"), private).expect("a private one");
        let config = crate::config::RuntimeConfig::load_with(
            &crate::config::Environment::new(
                Some(home.path().to_path_buf()),
                std::collections::BTreeMap::new(),
            ),
            home.path(),
        )
        .expect("a configuration");
        let dark = Some(super::super::theme::Mode::Dark);
        let (themes, _) =
            super::super::theme_command::Themes::launch(&config, None, (dark, None), true);
        let mut shell = shell();
        shell.dress(themes);
        (home, shell)
    }

    const NIGHT: &str = "\u{1b}]10;#e08cff\u{1b}\\\u{1b}]11;#0b3d0b\u{1b}\\";
    const DAY: &str = "\u{1b}]110\u{1b}\\\u{1b}]111\u{1b}\\";

    #[test]
    fn a_themes_text_and_background_are_set_once_ahead_of_its_frame_and_given_back() {
        let (_home, mut shell) = a_session_with_a_night_theme();
        let mut band = Band::new();
        let first = vectors_of(&mut shell, &mut band);
        assert!(
            !first.iter().any(|vector| vector.contains("\u{1b}]1")),
            "a theme with no colours for it told the terminal some: {first:?}"
        );
        shell.route_bytes(b"/theme night\r");
        let vectors = vectors_of(&mut shell, &mut band);
        assert_eq!(vectors[0], NIGHT);
        assert!(vectors[1].starts_with(OPENS), "{vectors:?}");
        assert_eq!(shell.coloured_terminal(), [true; 2]);
        assert!(super::super::term::abnormal_restore(false).ends_with(DAY));
        // Not again for a frame that follows.
        shell.route_bytes(b"x");
        let next = vectors_of(&mut shell, &mut band);
        assert!(!next.concat().contains("\u{1b}]1"), "{next:?}");
        // Another stop's restore gave them back: set again.
        adopt_resume(&mut shell, &mut band, true);
        assert_eq!(vectors_of(&mut shell, &mut band)[0], NIGHT);
        shell.route_bytes(b"\x15/theme fx\r");
        assert_eq!(vectors_of(&mut shell, &mut band)[0], DAY);
        assert_eq!(
            super::super::term::abnormal_restore(false),
            super::super::term::ABNORMAL_RESTORE,
            "a terminal with its user's colours is told to reset them"
        );
    }

    #[test]
    fn a_death_gives_back_only_the_colour_a_theme_set() {
        // The other one is the user's own, set from their shell for all xfx
        // knows, and a reset would take it from them.
        for (theme, set, back) in [
            (
                r##"{"colors": {"foreground": "#e08cff"}}"##,
                "\u{1b}]10;#e08cff\u{1b}\\",
                "\u{1b}]110\u{1b}\\",
            ),
            (
                r##"{"background": "#0b3d0b"}"##,
                "\u{1b}]11;#0b3d0b\u{1b}\\",
                "\u{1b}]111\u{1b}\\",
            ),
        ] {
            let (_home, mut shell) = a_session_with_a_theme(theme);
            let mut band = Band::new();
            shell.route_bytes(b"/theme night\r");
            assert_eq!(vectors_of(&mut shell, &mut band)[0], set);
            use super::super::term::{abnormal_restore, ABNORMAL_RESTORE, ABNORMAL_RESTORE_TMUX};
            assert_eq!(
                abnormal_restore(false),
                format!("{ABNORMAL_RESTORE}{back}"),
                "{theme}"
            );
            assert_eq!(
                abnormal_restore(true),
                format!("{ABNORMAL_RESTORE_TMUX}{back}"),
                "{theme}"
            );
        }
    }

    #[test]
    fn a_dark_theme_on_white_hides_no_word_of_an_answer_or_an_approval() {
        // The review's own case: every colour the file leaves out is fx's for
        // a dark screen, and the terminal's own text is white. What an
        // approval asks about is not to be white on white.
        use super::super::theme::unreadable;
        const WHITE: [u8; 3] = [0xff; 3];
        const BLACK: [u8; 3] = [0; 3];
        for asked in [asked_inline(), a_change_too_big_for_the_band()] {
            let (_home, mut shell) =
                a_session_with_a_theme(r##"{"type": "dark", "background": "#ffffff"}"##);
            let mut band = Band::new();
            shell.route_bytes(b"/theme night\r");
            let mut written = vectors_of(&mut shell, &mut band).concat();
            shell.start_turn();
            shell.apply(UiEvent::Delta(
                "Plain, **bold** and `code`.\n\n> quoted\n\n- item\n\n".to_string(),
            ));
            shell.flush_paced();
            shell.apply(asked);
            written.push_str(&vectors_of(&mut shell, &mut band).concat());
            written.push_str(&vectors_of(&mut shell, &mut band).concat());
            assert!(written.contains("notes.txt"), "{written:?}");
            assert!(written.contains("Plain"), "{written:?}");
            assert_eq!(unreadable(&written, WHITE, BLACK), [""; 0], "{written:?}");
        }
    }

    #[test]
    fn in_tmux_a_themes_background_is_not_taken_for_the_terminals_mode() {
        // tmux answers for a pane by the pane's background, which is the
        // theme's own while it is set (`theme_monitor.zig:279-281@v0.0.21`).
        for tmux in [false, true] {
            let (_home, mut shell) = a_session_with_a_night_theme();
            shell.themes_in_tmux(tmux);
            let mut band = Band::new();
            shell.route_bytes(b"/theme night\r");
            let _ = vectors_of(&mut shell, &mut band);
            shell.route_bytes(WENT_LIGHT);
            shell.route_bytes(b"/theme fx\r");
            let _ = vectors_of(&mut shell, &mut band);
            let light = super::super::theme::Mode::Light;
            assert_eq!(shell.palette().mode == light, !tmux);
            // And is asked again once its own is back.
            let next = vectors_of(&mut shell, &mut band).concat();
            assert_eq!(next.contains(THEME_QUERY), tmux, "{next:?}");
        }
    }

    #[test]
    fn a_preview_sets_the_terminals_colours_and_its_end_gives_them_back() {
        let (_home, mut shell) = a_session_with_a_night_theme();
        let mut band = Band::new();
        let _ = vectors_of(&mut shell, &mut band);
        shell.route_bytes(b"/theme ni");
        shell.settle_band(Instant::now());
        assert_eq!(vectors_of(&mut shell, &mut band)[0], NIGHT);
        shell.route_bytes(b"\x15");
        shell.settle_band(Instant::now());
        assert_eq!(vectors_of(&mut shell, &mut band)[0], DAY);
    }

    #[test]
    fn refused_terminal_colours_are_still_owed_and_no_exit_resets_what_was_not_set() {
        let (_home, mut shell) = a_session_with_a_night_theme();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let start = Instant::now();
        let _ = vectors_of(&mut shell, &mut band);
        shell.route_bytes(b"/theme night\r");
        shell.settle_band(start);
        let mut out = FlakyScreen {
            refusals: 1,
            kind: io::ErrorKind::BrokenPipe,
            written: Vec::new(),
        };
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("a refusal is not fatal");
        assert!(out.written.is_empty());
        assert_eq!(
            super::super::term::abnormal_restore(false),
            super::super::term::ABNORMAL_RESTORE,
            "the terminal took no byte of them"
        );
        let retried = at(start, 8);
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            retried,
            Reconciled,
        )
        .expect("the retry");
        let text = String::from_utf8_lossy(&out.written).to_string();
        assert!(text.starts_with(NIGHT), "{text:?}");
        assert!(super::super::term::abnormal_restore(false).ends_with(DAY));
    }

    #[test]
    fn a_torn_theme_query_is_ended_and_asked_once_more_and_the_session_goes_on() {
        // A prefix of the query asked nothing, and it moves no cell: the `CAN`
        // that leads the cleanup ends the sequence the terminal was left in,
        // and the same query is a first question rather than a second.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let start = Instant::now();
        let _ = vectors_of(&mut shell, &mut band);
        let torn = |delivered| {
            Err(Emit::Partial {
                delivered,
                cause: io::Error::new(io::ErrorKind::WouldBlock, "full"),
            })
        };
        let mut out = ScriptedSink::new([torn(3)]);

        shell.resync_theme();
        let frame =
            |shell: &mut Shell, band: &mut Band, out: &mut ScriptedSink, failures: &mut _, now| {
                commit_frame(shell, band, out, failures, now, Reconciled)
            };
        frame(&mut shell, &mut band, &mut out, &mut failures, start)
            .expect("a torn query does not end the session");
        assert_eq!(
            out.calls,
            [
                THEME_QUERY.as_bytes(),
                super::super::check::RECOVERY_CLEANUP.as_bytes(),
                THEME_QUERY.as_bytes(),
            ],
            "the query, the cleanup, the query again"
        );
        assert!(
            !shell.take_theme_query(),
            "the answered question is still owed"
        );
        assert!(failures.pending_recovery, "the tear was not counted as one");

        // The cleanup showed the caret, so a frame is owed and is a real one.
        frame(&mut shell, &mut band, &mut out, &mut failures, at(start, 8)).expect("the frame");
        let next = String::from_utf8_lossy(&out.calls[3]).into_owned();
        assert!(
            next.starts_with(OPENS) && next.ends_with(CLOSES),
            "{next:?}"
        );
        assert!(!failures.pending_recovery && failures.first.is_none());

        // Asked again once: a terminal that tears that too is not answering.
        shell.resync_theme();
        let mut out = ScriptedSink::new([torn(3), Ok(()), torn(5)]);
        let err = frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            at(start, 16),
        )
        .expect_err("the second tear ends the session");
        assert_eq!(out.calls.len(), 3, "{:?}", out.calls);
        assert!(err.to_string().contains("a torn theme query"), "{err}");
    }

    #[test]
    fn a_recolour_torn_inside_an_update_is_replayed_and_the_rows_after_it_still_scroll_once() {
        // The recolour leads the update, addresses every cell by its row and
        // column and scrolls nothing, so what the terminal has of it is some of
        // the same cells: written again whole, they are the ones that were
        // meant. The row behind it never left.
        let now = Instant::now();
        let torn_at = |place: fn(&str) -> usize| {
            let mut shell = shell();
            let mut band = Band::new();
            let mut failures = FrameFailures::default();
            a_document_on_the_screen(&mut shell, &mut band, &mut screen(), &mut failures, now);
            shell.route_bytes(WENT_LIGHT);
            shell.write_transcript("a row behind it\n");
            struct Tears(fn(&str) -> usize, Vec<String>);
            impl Sink for Tears {
                fn emit(&mut self, bytes: &[u8]) -> Result<(), Emit> {
                    self.1.push(String::from_utf8_lossy(bytes).into_owned());
                    if self.1.len() > 1 {
                        return Ok(());
                    }
                    Err(Emit::Partial {
                        delivered: (self.0)(&self.1[0]),
                        cause: io::Error::new(io::ErrorKind::WouldBlock, "full"),
                    })
                }
            }
            let mut out = Tears(place, Vec::new());
            let ended = commit_frame(
                &mut shell,
                &mut band,
                &mut out,
                &mut failures,
                now,
                Reconciled,
            );
            (ended, out, shell, band, failures)
        };
        let recoloured = format!("{NOTICE_LIGHT} read_file ok");

        // In the middle of its first escape sequence, and of its text.
        let places: [fn(&str) -> usize; 2] = [
            |update| update.find(OPENS).expect("the opener") + OPENS.len() + 3,
            |update| update.find("read_file ok").expect("the recolour") + 4,
        ];
        for place in places {
            let (ended, mut out, mut shell, mut band, mut failures) = torn_at(place);
            ended.expect("a torn recolour does not end the session");
            assert_eq!(out.1.len(), 3, "{:?}", out.1);
            assert!(out.1[0].contains("a row behind it"), "{:?}", out.1[0]);
            assert_eq!(out.1[1], super::super::check::RECOVERY_CLEANUP);
            assert!(
                out.1[2].contains(&recoloured) && !out.1[2].contains("a row behind it"),
                "the replay is not the recolour alone: {:?}",
                out.1[2]
            );
            assert!(
                !out.1[2].contains('\n'),
                "a replay scrolled: {:?}",
                out.1[2]
            );
            assert!(!shell.owes_retint() && shell.owes_document());
            assert!(failures.pending_recovery, "the tear was not counted as one");

            commit_frame(
                &mut shell,
                &mut band,
                &mut out,
                &mut failures,
                at(now, 8),
                Reconciled,
            )
            .expect("the rows behind it");
            assert_eq!(out.1.len(), 4, "{:?}", out.1);
            assert_eq!(out.1[3].matches("a row behind it").count(), 1);
            assert!(!out.1[3].contains(&recoloured), "{:?}", out.1[3]);
            assert!(!shell.owes_document() && !failures.pending_recovery);
        }

        // One byte into the row, and some of it may be in the scrollback.
        let (ended, out, ..) =
            torn_at(|update| update.find("a row behind it").expect("the row") + 1);
        ended.expect_err("a torn row ends the session");
        assert_eq!(out.1.len(), 2, "{:?}", out.1);
    }

    #[test]
    fn a_theme_query_that_lands_does_not_mend_the_frame_budget() {
        // The budget is a claim about **frames**: a screen that has refused
        // every one of them for `FRAME_BUDGET` ends the session rather than
        // retrying invisibly. Seven bytes with no cells behind them are not
        // evidence against that, and a `succeeded` here would let a session
        // whose screen is gone reset the run every time a resync slipped
        // through -- which is the one failure the budget exists to make
        // impossible to hide.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let start = Instant::now();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("the first frame");
        assert!(
            shell.render.begin().is_none(),
            "the session still owes a frame, so the tick below would land one \
             and mend the budget for a reason this case is not about"
        );

        // A run of refusals begins, and then a query lands in the middle of it.
        assert!(failures
            .failed(refused(io::ErrorKind::BrokenPipe), start)
            .is_none());
        shell.resync_theme();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            at(start, 100),
            Reconciled,
        )
        .expect("the query");

        // The run is still the one that began at `start`, so the budget is
        // spent on schedule rather than restarted.
        assert!(
            failures
                .failed(refused(io::ErrorKind::BrokenPipe), at(start, 501))
                .is_some(),
            "a query that landed mended a budget the screen had not"
        );
    }

    // -----------------------------------------------------------------------
    // the document rows a theme report finds already on the screen
    // -----------------------------------------------------------------------
    //
    // The greys and the report are spelled out rather than imported, for the
    // reason every needle in this module's tests is: an expectation built from
    // the accessor under test passes for whatever that accessor says.

    /// What a terminal with mode 2031 sends when its background goes light,
    /// and back.
    const WENT_LIGHT: &[u8] = b"\x1b[?997;2n";
    const WENT_DARK: &[u8] = b"\x1b[?997;1n";

    /// What xfx's own lines are painted in, in both modes -- the rows a
    /// recolour has to find: the answer carries no palette colour of its own.
    const NOTICE_DARK: &str = "\u{1b}[38;5;250m";
    const NOTICE_LIGHT: &str = "\u{1b}[38;5;241m";

    /// One tick of the loop's writer, onto a screen that takes everything.
    fn tick(
        shell: &mut Fixture,
        band: &mut Band,
        out: &mut FlakyScreen,
        failures: &mut FrameFailures,
        now: Instant,
    ) -> String {
        out.written.clear();
        commit_frame(shell, band, out, failures, now, Reconciled).expect("a tick");
        String::from_utf8(out.written.clone()).expect("a frame is text and escapes")
    }

    /// A session whose document holds the echo of a prompt, one finished
    /// answer row and one of xfx's own lines -- every byte of it delivered.
    ///
    /// The band is painted **first**, because that is the frame that sizes the
    /// band's shadow: rows appended before a session has drawn anything land on
    /// the screen without the band ever recording them, which is a session with
    /// no document it can describe rather than the one these cases are about.
    fn a_document_on_the_screen(
        shell: &mut Fixture,
        band: &mut Band,
        out: &mut FlakyScreen,
        failures: &mut FrameFailures,
        now: Instant,
    ) {
        tick(shell, band, out, failures, now);
        shell.route_bytes(b"hello\r");
        shell.apply(UiEvent::Delta("a streamed answer\n".to_string()));
        // A notice with a label and a body, so the row carries two of xfx's
        // greys -- the label's and the body's -- and both are recoloured.
        shell.apply(UiEvent::Notice(super::super::notice::Notice::warning(
            "tool",
            "read_file ok",
        )));
        shell.flush_paced();
        let landed = tick(shell, band, out, failures, now);
        for wanted in [
            // In the answer's two-column gutter, and in no grey of xfx's.
            "  a streamed answer".to_string(),
            format!("{NOTICE_DARK} read_file ok"),
        ] {
            assert!(
                landed.contains(&wanted),
                "the document this case is about never reached the screen: {landed:?}"
            );
        }
    }

    #[test]
    fn a_theme_report_recolours_the_document_rows_that_are_still_on_the_screen() {
        // The whole of what U-B is for. A background that went light leaves
        // every one of xfx's own rows already on the screen painted in the dark
        // palette's pale grey -- on white -- and this phase repaints no
        // document row, so without this they stay that way for as long as the
        // session lasts.
        //
        // What may move is the colour around a row and nothing inside one: the
        // text, its place, the answer and the user's own echo are what they
        // were.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        a_document_on_the_screen(&mut shell, &mut band, &mut out, &mut failures, now);

        shell.route_bytes(WENT_LIGHT);
        let written = tick(&mut shell, &mut band, &mut out, &mut failures, now);

        assert!(
            written.contains(&format!("{NOTICE_LIGHT} read_file ok")),
            "xfx's own line kept the palette the session started in: {written:?}"
        );
        // And the notice's label -- glyph and topic, upstream's 252 on dark --
        // in the light theme's 238 (`theme.zig:129-131`), the glyph still bold.
        assert!(
            written.contains("\u{1b}[38;5;238m\u{1b}[1m! \u{1b}[0m\u{1b}[38;5;238mtool:\u{1b}[0m"),
            "the notice's label kept the palette the session started in: {written:?}"
        );
        assert!(
            !written.contains("a streamed answer"),
            "the recolour rewrote the answer, which carries no grey of xfx's \
             to recolour: {written:?}"
        );
        assert!(
            !written.contains('\n'),
            "the recolour scrolled the screen, which puts a row into native \
             scrollback that nothing can take back: {written:?}"
        );
        assert!(
            !written.contains("hello"),
            "the recolour rewrote the user's own echo, which this surface \
             never painted a colour onto: {written:?}"
        );
        assert!(
            !written.contains("\u{1b}[2J")
                && !written.contains("\u{1b}[3J")
                && !written.contains("\u{1b}[?1049"),
            "the recolour erased a screen or moved a plane: {written:?}"
        );
    }

    #[test]
    fn a_theme_report_recolours_an_answered_questions_record_as_the_answer() {
        // The answer under an answered question is the dark grey a turn's
        // summary is (245) and a different light one (241 against 247), and
        // its row opens with the same painted blank -- so only the kind the
        // record was written with makes it come out right
        // (`super::super::theme::DocumentRow::Answer`).
        use crate::tools::question::{QuestionEntry, QuestionOption};
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        shell.route_bytes(b"ask me\r");
        shell.start_turn();
        shell.apply(UiEvent::Question(super::super::question::QuestionRequest {
            id: super::super::question::QuestionId(1),
            entries: vec![QuestionEntry {
                question: "Proceed?".to_string(),
                options: vec![
                    QuestionOption {
                        label: "Go ahead".to_string(),
                        description: None,
                    },
                    QuestionOption {
                        label: "Stop".to_string(),
                        description: None,
                    },
                ],
            }],
        }));
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        shell.route_bytes(b"1");
        shell.flush_paced();
        let landed = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert!(
            landed.contains("\u{1b}[38;5;245m     Go ahead"),
            "the record never reached the screen: {landed:?}"
        );

        shell.route_bytes(WENT_LIGHT);
        let written = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert!(
            written.contains("\u{1b}[38;5;241m     Go ahead"),
            "the answer was repainted as something other than the answer: {written:?}"
        );
        assert!(
            !written.contains("\u{1b}[38;5;247m     Go ahead"),
            "the answer was taken for a turn's summary: {written:?}"
        );
    }

    /// The 256-colour foreground the first run of `needle` is written under,
    /// read off the bytes: the last colour set before it, unless a reset came
    /// after. `None` when `needle` is not in `written` at all, or is written
    /// under no colour.
    fn fg_of(written: &str, needle: &str) -> Option<u8> {
        fg_before(written, written.find(needle)?)
    }

    /// The 256-colour foreground in force at byte `at` of `written`.
    fn fg_before(written: &str, at: usize) -> Option<u8> {
        let mut fg = None;
        for (index, _) in written[..at].match_indices("\u{1b}[") {
            let rest = &written[index + 2..at];
            let Some(end) = rest.find(|c: char| c.is_ascii_alphabetic()) else {
                continue;
            };
            if rest.as_bytes()[end] != b'm' {
                continue;
            }
            let params = &rest[..end];
            if params == "0" || params == "39" || params.is_empty() {
                fg = None;
            } else if let Some(n) = params.strip_prefix("38;5;") {
                fg = n.parse().ok();
            }
        }
        fg
    }

    /// A shell with a prompt submitted and its turn under way, on a screen
    /// that has painted its band.
    fn a_turn_under_way(
        shell: &mut Fixture,
        band: &mut Band,
        out: &mut FlakyScreen,
        failures: &mut FrameFailures,
        now: Instant,
    ) {
        tick(shell, band, out, failures, now);
        shell.route_bytes(b"hello\r");
        shell.start_turn();
    }

    #[test]
    fn a_theme_report_recolours_an_answers_code_as_upstream_draws_it_again() {
        // fx v0.0.16 (`5e32bce2`): inline code is the brightest neutral, 255
        // dark and 235 light, which upstream's retint table maps to each other
        // (`store.zig:3784-3800`); and a code block is drawn again in the new
        // palette (`transcript_blocks.zig:2023-2029`), so its comment goes
        // from 245 to the light comment grey 243 -- not to the 247 a turn's
        // summary in the same dark grey goes to -- and back.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        shell.route_bytes(b"hello\r");
        shell.apply(UiEvent::Delta(
            "Run `zig build` first.\n\n```sh\n# build it\nzig build\n```\n\nDone.\n".to_string(),
        ));
        shell.flush_paced();
        let landed = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        // `zig build` in one run is the inline code: the block's `zig` is a
        // word of its own, in the keyword grey.
        assert_eq!(fg_of(&landed, "zig build"), Some(255), "{landed:?}");
        assert_eq!(fg_of(&landed, "# build it"), Some(245), "{landed:?}");

        shell.route_bytes(WENT_LIGHT);
        let written = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(
            fg_of(&written, "zig build"),
            Some(235),
            "the answer's inline code kept the dark grey: {written:?}"
        );
        assert_eq!(
            fg_of(&written, "# build it"),
            Some(243),
            "the code block's comment was not given the light comment grey \
             (247 is a turn's summary's): {written:?}"
        );

        shell.route_bytes(WENT_DARK);
        let back = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(fg_of(&back, "zig build"), Some(255), "{back:?}");
        assert_eq!(fg_of(&back, "# build it"), Some(245), "{back:?}");
    }

    /// The foreground the first run of `needle` is written under, **as it is
    /// spelt** (`38;5;N` or `38;2;R;G;B`), read off the bytes: the last
    /// foreground set before it, unless a reset or a `39` came after. `None`
    /// when `needle` is not in `written`, or is written under no colour.
    fn fg_spelt(written: &str, needle: &str) -> Option<String> {
        let at = written.find(needle)?;
        let mut fg = None;
        for (index, _) in written[..at].match_indices("\u{1b}[") {
            let rest = &written[index + 2..at];
            let Some(end) = rest.find(|c: char| c.is_ascii_alphabetic()) else {
                continue;
            };
            if rest.as_bytes()[end] != b'm' {
                continue;
            }
            let params: Vec<&str> = rest[..end].split(';').collect();
            let mut i = 0;
            while i < params.len() {
                match params[i] {
                    "" | "0" | "39" => fg = None,
                    "38" if params.get(i + 1) == Some(&"5") && i + 2 < params.len() => {
                        fg = Some(params[i..=i + 2].join(";"));
                        i += 2;
                    }
                    "38" if params.get(i + 1) == Some(&"2") && i + 4 < params.len() => {
                        fg = Some(params[i..=i + 4].join(";"));
                        i += 4;
                    }
                    _ => {}
                }
                i += 1;
            }
        }
        fg
    }

    #[test]
    fn an_answers_code_and_its_summary_are_spelt_as_upstream_spells_them_across_a_switch() {
        // fx's builtins are `38;5` literals at every depth, the palette's
        // greys and the highlighter's alike (`theme.zig:75-159@481104fd`), and
        // a switch rewrites them through a table that names `38;5` alone
        // (`store.zig:3784-3800`) or draws a code block again in the new
        // theme (`transcript_blocks.zig:2023-2029`) -- whatever the terminal
        // claimed. So every grey here is spelt `38;5`, before and after each
        // switch: the inline code, the code block's comment and the turn's
        // summary (read as spelt, so a direct spelling of the same grey fails).
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        a_turn_under_way(&mut shell, &mut band, &mut out, &mut failures, now);
        shell.apply(UiEvent::Delta(
            "Run `zig build` first.\n\n```sh\n# build it\nzig build\n```\n\nDone.\n".to_string(),
        ));
        shell.apply(UiEvent::TurnEnded { failure: None });
        shell.flush_paced();
        let landed = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(
            fg_spelt(&landed, "zig build").as_deref(),
            Some("38;5;255"),
            "{landed:?}"
        );
        assert_eq!(
            fg_spelt(&landed, "# build it").as_deref(),
            Some("38;5;245"),
            "{landed:?}"
        );
        assert_eq!(
            fg_spelt(&landed, "0s (").as_deref(),
            Some("38;5;245"),
            "{landed:?}"
        );

        shell.route_bytes(WENT_LIGHT);
        let written = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(
            fg_spelt(&written, "zig build").as_deref(),
            Some("38;5;235"),
            "the answer's inline code kept the dark grey, or changed notation: {written:?}"
        );
        assert_eq!(
            fg_spelt(&written, "# build it").as_deref(),
            Some("38;5;243"),
            "the code block's comment was not given the light comment grey: {written:?}"
        );
        assert_eq!(
            fg_spelt(&written, "0s (").as_deref(),
            Some("38;5;247"),
            "the summary was not given the light dim grey as upstream spells it: {written:?}"
        );

        shell.route_bytes(WENT_DARK);
        let back = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(
            fg_spelt(&back, "zig build").as_deref(),
            Some("38;5;255"),
            "{back:?}"
        );
        assert_eq!(
            fg_spelt(&back, "# build it").as_deref(),
            Some("38;5;245"),
            "{back:?}"
        );
        assert_eq!(
            fg_spelt(&back, "0s (").as_deref(),
            Some("38;5;245"),
            "{back:?}"
        );
    }

    #[test]
    fn a_groups_long_rows_stay_what_their_text_lays_through_scrolls_themes_and_a_resize() {
        // GRID-ROW-COST: the frames keep, for each row they place, the text it
        // was laid from, and an append that leaves a row in place is told it
        // holds the text without reading it again. That holds only while
        // every change to a row's cells forgets its text -- so a whole session
        // of a group with long rows (one letter under 64 Ki marks, coloured
        // as a tool row is) is held, after every tick, to two things: no
        // vector was refused by the output check, and every row the shadow
        // says was laid from a text holds what a fresh placement of it leaves.
        // Through appends that leave the rows in place and scroll them, Ctrl-O
        // opened and closed over them, a theme report each way (a retint,
        // then the group drawn again), a resize, the long calls finishing, the
        // turn ending, and collapse switched on.
        let mut shell = shell_of(30, 100);
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        let held = |shell: &Fixture, band: &Band, failures: &FrameFailures, step: &str| {
            assert!(
                failures.first.is_none(),
                "{step}: a vector was refused: {:?}",
                failures.first
            );
            assert_eq!(
                band.shadow().stale_laid_rows(&shell.geometry),
                Vec::<u16>::new(),
                "{step}: rows that are not what their text lays"
            );
        };
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        shell.route_bytes(b"go\r");
        shell.start_turn();
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        let marks = "\u{301}".repeat(64 * 1024);
        for k in 0..2 {
            shell.apply(
                UiEvent::ToolStart {
                    call_id: format!("g{k}"),
                    tool: "glob_files".to_string(),
                    shown: crate::tools::read::GLOB_FILES
                        .shown(&serde_json::json!({ "pattern": format!("{k}a{marks}") })),
                }
                .made_inert(),
            );
            tick(&mut shell, &mut band, &mut out, &mut failures, now);
            held(&shell, &band, &failures, "a long call started");
        }
        let mut read = 0;
        let mut reads = |shell: &mut Fixture,
                         band: &mut Band,
                         out: &mut FlakyScreen,
                         failures: &mut FrameFailures,
                         count: usize,
                         step: &str| {
            for _ in 0..count {
                let id = format!("r{read}");
                read += 1;
                for event in [
                    UiEvent::ToolStart {
                        call_id: id.clone(),
                        tool: "read_file".to_string(),
                        shown: crate::tools::read::READ_FILE
                            .shown(&serde_json::json!({ "path": "a.txt" })),
                    },
                    UiEvent::ToolResult {
                        call_id: id.clone(),
                        tool: "read_file".to_string(),
                        ok: true,
                        detail: String::new(),
                        outcome: crate::tools::Outcome::Finished,
                        changes: None,
                        file: None,
                    },
                ] {
                    shell.apply(event.made_inert());
                    tick(shell, band, out, failures, now);
                    held(shell, band, failures, step);
                }
            }
        };
        reads(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            4,
            "reads joined",
        );
        // The case's own premise: the long rows are on the screen, laid from
        // their text, and the appends above left them where they are.
        assert!(
            band.shadow().longest_laid() > marks.len(),
            "no row on the screen was laid from a long call's text"
        );
        // Ctrl-O over the group and back: the plane is taken and given back,
        // and the primary screen's frame is planned from the shadow it saved.
        shell.route_bytes(b"\x0f");
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert!(band.on_alternate(), "Ctrl-O did not take the plane");
        shell.route_bytes(b"\x0f");
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert!(!band.on_alternate(), "Ctrl-O did not give the plane back");
        held(&shell, &band, &failures, "Ctrl-O opened and closed");
        shell.route_bytes(WENT_LIGHT);
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        held(&shell, &band, &failures, "the theme went light");
        reads(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            4,
            "reads joined, light",
        );
        // A theme report recolours the long rows where they are, so what they
        // were laid from no longer holds; the appends after it find the rows
        // drawn in the new palette already on the screen, and from then on
        // know it -- or every later append reads them whole again.
        assert!(
            band.shadow().longest_laid() > marks.len(),
            "after a theme report, no long row on the screen is known to be laid from its text"
        );
        shell.route_bytes(WENT_DARK);
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        held(&shell, &band, &failures, "the theme went dark");
        adopt_resize(&mut shell, &mut band, || (30, 80));
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        held(&shell, &band, &failures, "a resize");
        reads(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            12,
            "reads scrolled the rows",
        );
        for k in 0..2 {
            shell.apply(
                UiEvent::ToolResult {
                    call_id: format!("g{k}"),
                    tool: "glob_files".to_string(),
                    ok: true,
                    detail: String::new(),
                    outcome: crate::tools::Outcome::Finished,
                    changes: None,
                    file: None,
                }
                .made_inert(),
            );
            tick(&mut shell, &mut band, &mut out, &mut failures, now);
            held(&shell, &band, &failures, "a long call finished");
        }
        shell.apply(UiEvent::TurnEnded { failure: None }.made_inert());
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        held(&shell, &band, &failures, "the turn ended");
        // Collapse switched on: the closed group's call rows are taken off the
        // screen where they stand, and every row under them moves up
        // (`Grid::remove_rows` on the shadow), with what it was laid from.
        let calls = |band: &Band| {
            (1..=30)
                .filter(|&line| {
                    band.shadow().kind(line) == crate::tui::theme::DocumentRow::ToolGroup
                })
                .count()
        };
        assert_eq!(calls(&band), 3, "the group's header and its two kinds");
        shell.route_bytes(b"/settings\r");
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        shell.route_bytes(b"\x1b[B\x1b[B\x1b[B\x1b[B\x1b[C");
        assert!(shell.owes_collapse(), "the switch owed the screen nothing");
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert!(!shell.owes_collapse(), "the collapse is still owed");
        // Of the screen's rows and not of the document's count, which the
        // switch's own notice adds to.
        assert_eq!(calls(&band), 1, "the collapse took no row off the screen");
        held(&shell, &band, &failures, "collapse switched on");
    }

    /// A turn that runs one command whose words the shell highlighter paints
    /// -- a string, a number, an operator and a comment -- and then answers,
    /// which closes the group (`p5-toolgroup-retint`'s turn).
    fn a_command_then_an_answer(shell: &mut Fixture) {
        shell.apply(UiEvent::ToolStart {
            call_id: "1".to_string(),
            tool: "terminal".to_string(),
            shown: crate::tools::terminal::TERMINAL.shown(&serde_json::json!({
                "action": "exec",
                "command": "echo \"hi\" 42 # note",
            })),
        });
        shell.apply(UiEvent::ToolResult {
            call_id: "1".to_string(),
            tool: "terminal".to_string(),
            ok: true,
            detail: String::new(),
            outcome: crate::tools::Outcome::Exited(0),
            changes: None,
            file: None,
        });
        shell.apply(UiEvent::Delta("Done with it.\n".to_string()));
        shell.apply(UiEvent::TurnEnded { failure: None });
        shell.flush_paced();
    }

    #[test]
    fn a_theme_report_draws_a_tool_groups_rows_again_as_upstream_projects_them() {
        // fx does not recolour a tool group's rows on a switch: it projects
        // the group again in the new theme (`formatGroupBlock`,
        // `tool_group_projection.zig:558-640@481104fd`, the command through
        // `highlightCommandPhrase` with the theme then in force, `:742-784`).
        // At 256 colours two of the highlighter's greys are the statusline's
        // in one mode -- a string's light 241, a comment's dark 245 -- so a
        // recolouring by colour gives them the statusline's other grey (245,
        // 241) where fx's fresh projection gives the highlighter's (250, 243).
        // Drawn dark, then light, then dark again (`p5-toolgroup-retint`).
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        a_turn_under_way(&mut shell, &mut band, &mut out, &mut failures, now);
        a_command_then_an_answer(&mut shell);
        let landed = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(fg_of(&landed, "Ran "), Some(245), "{landed:?}");
        assert_eq!(fg_of(&landed, "\"hi"), Some(250), "{landed:?}");
        assert_eq!(fg_of(&landed, "# note"), Some(245), "{landed:?}");

        shell.route_bytes(WENT_LIGHT);
        let light = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(fg_of(&light, "Ran "), Some(241), "{light:?}");
        assert_eq!(fg_of(&light, "\"hi"), Some(241), "{light:?}");
        assert_eq!(
            fg_of(&light, "# note"),
            Some(243),
            "a comment drawn dark (245, the dark statusline's grey) was not \
             given the light comment grey upstream projects it in: {light:?}"
        );

        shell.route_bytes(WENT_DARK);
        let back = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(fg_of(&back, "Ran "), Some(245), "{back:?}");
        assert_eq!(
            fg_of(&back, "\"hi"),
            Some(250),
            "a string on a light screen (241, the light statusline's grey) was \
             not given the dark string grey upstream projects it in: {back:?}"
        );
        assert_eq!(fg_of(&back, "# note"), Some(245), "{back:?}");
    }

    fn a_failed_read(id: &str, path: &str) -> [UiEvent; 2] {
        let [start, _] = a_call(id, path);
        let ended = UiEvent::ToolResult {
            call_id: id.to_string(),
            tool: "read_file".to_string(),
            ok: false,
            detail: format!("Path not found: {path}"),
            outcome: crate::tools::Outcome::Finished,
            changes: None,
            file: None,
        };
        [start, ended]
    }

    #[test]
    fn a_turns_last_failure_says_why_where_it_stands_once_the_turn_has_ended() {
        // `fx-search-roots-40x120-live`: the reason is for the person once no
        // other call followed, and by then the answer is under the row.
        let row = "\u{25cf} Couldn't read gone.txt";
        for another_call in [false, true] {
            let mut shell = shell();
            let mut band = Band::new();
            let mut failures = FrameFailures::default();
            let mut out = screen();
            let now = Instant::now();
            a_turn_under_way(&mut shell, &mut band, &mut out, &mut failures, now);
            for event in a_failed_read("1", "gone.txt") {
                shell.apply(event);
            }
            shell.apply(UiEvent::Delta("It is not there.\n\n".to_string()));
            shell.flush_paced();
            tick(&mut shell, &mut band, &mut out, &mut failures, now);
            assert_eq!(row_on_screen(&band, row).as_deref(), Some(row));
            if another_call {
                a_command_ran(&mut shell, "2", "ls");
            }
            shell.apply(UiEvent::TurnEnded { failure: None });
            shell.flush_paced();
            tick(&mut shell, &mut band, &mut out, &mut failures, now);
            assert!(shell.owes_reword().is_empty(), "the row is still owed");
            let wanted = match another_call {
                true => row.to_string(),
                false => format!("{row} \u{b7} Path not found: gone.txt"),
            };
            assert_eq!(row_on_screen(&band, row), Some(wanted));
            // And it is a row like any other: a theme report draws it again.
            if !another_call {
                shell.route_bytes(WENT_LIGHT);
                tick(&mut shell, &mut band, &mut out, &mut failures, now);
                assert_eq!(on_screen(&band, row, "Path not found"), Some(247));
            }
        }
    }

    #[test]
    fn a_last_failure_whose_turn_ends_in_the_same_update_says_why() {
        // A slow machine draws the call, the answer and the turn's end at once,
        // and the band they push down is not where it was when they began.
        let mut shell = floating();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        a_turn_under_way(&mut shell, &mut band, &mut out, &mut failures, now);
        // What came before the call is on the screen.
        shell.apply(UiEvent::Delta("Let me look.\n\n".to_string()));
        shell.flush_paced();
        for _ in 0..3 {
            tick(&mut shell, &mut band, &mut out, &mut failures, now);
        }
        for event in a_failed_read("1", "gone.txt") {
            shell.apply(event);
        }
        shell.apply(UiEvent::Delta("It is not there.\n\n".to_string()));
        shell.apply(UiEvent::TurnEnded { failure: None });
        shell.flush_paced();
        for _ in 0..3 {
            tick(&mut shell, &mut band, &mut out, &mut failures, now);
        }
        let row = "\u{25cf} Couldn't read gone.txt";
        assert_eq!(
            row_on_screen(&band, row),
            Some(format!("{row} \u{b7} Path not found: gone.txt"))
        );
    }

    #[test]
    fn a_last_failures_reason_that_could_not_be_written_at_the_turns_end_is_written_after_it() {
        // The band has just lost track of the screen when the turn ends, as a
        // torn frame leaves it, and nothing else is written afterwards.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        a_turn_under_way(&mut shell, &mut band, &mut out, &mut failures, now);
        for event in a_failed_read("1", "gone.txt") {
            shell.apply(event);
        }
        shell.apply(UiEvent::Delta("It is not there.\n\n".to_string()));
        shell.flush_paced();
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        shell.apply(UiEvent::TurnEnded { failure: None });
        shell.flush_paced();
        band.force_redraw(&shell.geometry);
        for _ in 0..3 {
            tick(&mut shell, &mut band, &mut out, &mut failures, now);
        }
        let row = "\u{25cf} Couldn't read gone.txt";
        assert_eq!(
            row_on_screen(&band, row),
            Some(format!("{row} \u{b7} Path not found: gone.txt"))
        );
    }

    #[test]
    fn a_review_takes_the_rows_its_changes_group_gave_up_before_it_scrolls_the_document() {
        // `fx-toolgroup-24x120-edit-ask` and `-again-ask`: the change's own row
        // goes when its review opens, and the group with it when it had no
        // other, and the review ends on the screen's last row. Scrolled for
        // the taller group, the document lost those rows and left them blank
        // under the review.
        for beside_a_read in [true, false] {
            let mut shell = shell();
            let mut band = Band::new();
            let mut failures = FrameFailures::default();
            let mut out = screen();
            let now = Instant::now();
            a_turn_under_way(&mut shell, &mut band, &mut out, &mut failures, now);
            let text = "one\n\ntwo\n\nthree\n\nfour\n\n";
            shell.apply(UiEvent::Delta(text.to_string()));
            shell.flush_paced();
            if beside_a_read {
                for event in a_call("1", "a.txt") {
                    shell.apply(event);
                }
            }
            shell.apply(UiEvent::ToolWritten {
                call_id: "2".to_string(),
                shown: crate::tools::mutate::EDIT_FILE.shown(&serde_json::json!({
                    "path": "notes.txt",
                    "old_string": "a",
                    "new_string": "b",
                })),
            });
            tick(&mut shell, &mut band, &mut out, &mut failures, now);
            let writing = match beside_a_read {
                true => "\u{2514} Writing an edit for notes.txt",
                false => "\u{25cf} Writing an edit for notes.txt",
            };
            assert!(row_on_screen(&band, writing).is_some());
            shell.apply(asked_inline());
            tick(&mut shell, &mut band, &mut out, &mut failures, now);
            assert!(row_on_screen(&band, writing).is_none());
            assert_eq!(
                row_on_screen(&band, "\u{25cf} Read a.txt").is_some(),
                beside_a_read
            );
            let grid = band.shadow();
            let row = |line: u16| -> String {
                (1..=grid.cols())
                    .filter_map(|column| match grid.cell(line, column) {
                        Some(super::super::grid::Cell::Lead { grapheme, .. }) => {
                            Some(grapheme.clone())
                        }
                        _ => None,
                    })
                    .collect()
            };
            let last = (1..=grid.rows()).rev().find(|&line| !row(line).is_empty());
            assert_eq!(last, Some(grid.rows()), "beside a read: {beside_a_read}");
            assert!(row(grid.rows()).contains("esc cancel"));
        }
    }

    #[test]
    fn collapsing_a_group_on_the_screen_gives_its_header_the_words_of_the_rows_it_lost() {
        // `fx-settings-collapse-40x120-collapse-on`: `Read a.txt, b.txt` reads
        // `Read files`.
        let mut shell = shell_of(40, 120);
        shell.document_landed(0);
        let mut band = Band::new();
        let now = Instant::now();
        shell.route_bytes(b"look\r");
        committed(&mut shell, &mut band);
        shell.start_turn();
        for event in a_call("call-1", "a.txt")
            .into_iter()
            .chain(a_call("call-2", "b.txt"))
        {
            shell.apply(event);
        }
        shell.apply(UiEvent::Delta("Read both.\n".to_string()));
        shell.apply(UiEvent::TurnEnded { failure: None });
        shell.flush_paced();
        shell.settle_band(now);
        committed(&mut shell, &mut band);
        assert!(row_on_screen(&band, "\u{25cf} Read a.txt, b.txt").is_some());
        shell.route_bytes(b"/settings\r");
        committed(&mut shell, &mut band);
        shell.route_bytes(b"\x1b[B\x1b[B\x1b[B\x1b[B\x1b[C");
        committed(&mut shell, &mut band);
        assert_eq!(
            row_on_screen(&band, "\u{25cf} Read").as_deref(),
            Some("\u{25cf} Read files")
        );
        assert!(!shell.owes_collapse());
    }

    #[test]
    fn a_tool_group_drawn_light_is_drawn_again_dark_and_light_as_upstream_projects_it() {
        // `p5-toolgroup-retint-light`: the group drawn on a light screen, then
        // dark and light again. The string drawn light is the light
        // statusline's 241 and the comment drawn dark the dark statusline's
        // 245; fx gives them the highlighter's 250 and 243.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        a_turn_under_way(&mut shell, &mut band, &mut out, &mut failures, now);
        shell.route_bytes(WENT_LIGHT);
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        a_command_then_an_answer(&mut shell);
        let landed = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(fg_of(&landed, "Ran "), Some(241), "{landed:?}");
        assert_eq!(fg_of(&landed, "\"hi"), Some(241), "{landed:?}");
        assert_eq!(fg_of(&landed, "# note"), Some(243), "{landed:?}");

        shell.route_bytes(WENT_DARK);
        let dark = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(fg_of(&dark, "Ran "), Some(245), "{dark:?}");
        assert_eq!(
            fg_of(&dark, "\"hi"),
            Some(250),
            "a string drawn light was taken for the statusline: {dark:?}"
        );
        assert_eq!(fg_of(&dark, "# note"), Some(245), "{dark:?}");

        shell.route_bytes(WENT_LIGHT);
        let again = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(fg_of(&again, "Ran "), Some(241), "{again:?}");
        assert_eq!(fg_of(&again, "\"hi"), Some(241), "{again:?}");
        assert_eq!(
            fg_of(&again, "# note"),
            Some(243),
            "a comment moved to the dark statusline's grey was taken for the \
             statusline on the next switch: {again:?}"
        );
    }

    /// The command [`a_command_then_an_answer`] runs, started and not yet
    /// returned: the group's block open, its running call its last row.
    fn a_command_running(shell: &mut Fixture) {
        shell.apply(UiEvent::ToolStart {
            call_id: "1".to_string(),
            tool: "terminal".to_string(),
            shown: crate::tools::terminal::TERMINAL.shown(&serde_json::json!({
                "action": "exec",
                "command": "echo \"hi\" 42 # note",
            })),
        });
    }

    #[test]
    fn an_open_tool_group_is_drawn_again_on_a_switch_and_settles_in_the_new_palette() {
        // An open group's block is on the screen too, its running call the
        // last row; upstream projects it again in the new theme as it does a
        // closed one (`buildCompactTranscriptProjectionInterruptible`,
        // `source_preparation.zig:1533@481104fd`, on every transcript build).
        // Here the block's rows are drawn again by the report, and the call's
        // result rewrites them in the palette then in force.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        a_turn_under_way(&mut shell, &mut band, &mut out, &mut failures, now);
        a_command_running(&mut shell);
        let landed = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(fg_of(&landed, "Running "), Some(245), "{landed:?}");

        shell.route_bytes(WENT_LIGHT);
        let light = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(fg_of(&light, "Running "), Some(241), "{light:?}");
        assert_eq!(fg_of(&light, "# note"), Some(243), "{light:?}");

        shell.route_bytes(WENT_DARK);
        let dark = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(fg_of(&dark, "\"hi"), Some(250), "{dark:?}");

        the_command_fails(&mut shell);
        let settled = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(fg_of(&settled, "Exited 3 "), Some(245), "{settled:?}");
        assert_eq!(fg_of(&settled, "\"hi"), Some(250), "{settled:?}");

        shell.route_bytes(WENT_LIGHT);
        let again = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(fg_of(&again, "Exited 3 "), Some(241), "{again:?}");
        assert_eq!(fg_of(&again, "# note"), Some(243), "{again:?}");
    }

    #[test]
    fn a_tool_group_queued_before_a_report_lands_in_the_palette_the_report_set() {
        // The recolour a report owes is paid before the appends of the same
        // tick (`commit_document`), so a group whose block was queued in the
        // dark palette and lands after a report to light is not on the screen
        // for that recolour to reach. Its rows are written as the group draws
        // them in the palette in force when they land.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        a_turn_under_way(&mut shell, &mut band, &mut out, &mut failures, now);
        a_command_running(&mut shell);
        shell.route_bytes(WENT_LIGHT);
        let landed = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(
            fg_of(&landed, "Running "),
            Some(241),
            "the group landed in the palette it was queued in: {landed:?}"
        );
        assert_eq!(fg_of(&landed, "\"hi"), Some(241), "{landed:?}");
        assert_eq!(fg_of(&landed, "# note"), Some(243), "{landed:?}");
        // And it is a row drawn again like any other: back to dark.
        shell.route_bytes(WENT_DARK);
        let dark = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(fg_of(&dark, "Running "), Some(245), "{dark:?}");
        assert_eq!(fg_of(&dark, "\"hi"), Some(250), "{dark:?}");
    }

    /// A file change that has not returned: stopped, the line under its group
    /// names it.
    fn a_change_running(shell: &mut Fixture) {
        shell.apply(UiEvent::ToolStart {
            call_id: "1".to_string(),
            tool: "edit_file".to_string(),
            shown: crate::tools::mutate::EDIT_FILE.shown(&serde_json::json!({
                "path": "notes.txt",
                "old_string": "a",
                "new_string": "b",
            })),
        });
    }

    /// [`a_change_running`], then a notice written under its open group and
    /// the turn's end stopping the change -- each a block of the group's,
    /// queued and none of them drained: the group's row, the notice under
    /// it, and the group's own `▪ Cancelled` line.
    fn a_stopped_group_and_a_notice_queued(shell: &mut Fixture) {
        a_change_running(shell);
        a_notice_a_card_and_the_stop_queued(shell);
    }

    /// The writes under a group whose call is running: a notice, a card
    /// (what the user said at an approval, `Trailed::Card`) and the turn's
    /// end stopping the call, queued and not drained.
    fn a_notice_a_card_and_the_stop_queued(shell: &mut Fixture) {
        shell.apply(UiEvent::Notice(super::super::notice::Notice::warning(
            "tool",
            "read_file ok",
        )));
        shell.apply(UiEvent::ToolFeedback {
            call_id: "1".to_string(),
            text: "keep the header".to_string(),
        });
        shell.apply(UiEvent::TurnEnded { failure: None });
        shell.flush_paced();
    }

    /// The 256-colour foreground of the cell where `needle` starts on the
    /// bottom-most row of the screen that opens with `row`, read off the
    /// band's record of the screen ([`Band::shadow`]): what the terminal holds
    /// once every write of a tick has landed, cells no write touched included.
    fn on_screen(band: &Band, row: &str, needle: &str) -> Option<u8> {
        use super::super::grid::Cell;
        let grid = band.shadow();
        let mut found = None;
        for line in 1..=grid.rows() {
            let mut text = String::new();
            let mut starts = Vec::new();
            for column in 1..=grid.cols() {
                match grid.cell(line, column) {
                    Some(Cell::Lead { grapheme, .. }) => {
                        starts.push((text.len(), column));
                        text.push_str(grapheme);
                    }
                    Some(Cell::Empty) => {
                        starts.push((text.len(), column));
                        text.push(' ');
                    }
                    _ => {}
                }
            }
            if !text.starts_with(row) {
                continue;
            }
            let Some(at) = text.find(needle) else {
                continue;
            };
            let column = starts.iter().find(|(start, _)| *start == at)?.1;
            found = match grid.cell(line, column) {
                Some(Cell::Lead { sgr, .. }) => match sgr.color() {
                    Ok(crate::tui::check::Color::Indexed(index)) => Some(index),
                    _ => None,
                },
                _ => None,
            };
        }
        found
    }

    /// What the screen holds of a stopped group and what was written under it
    /// ([`a_stopped_group_and_a_notice_queued`]): the group's row, the mark of
    /// the line under it, its `Cancelled` and the file it names, the notice's
    /// label and body, and the card's rail -- its text is bold in no colour,
    /// which no report moves.
    fn stopped_and_notice(band: &Band) -> [Option<u8>; 7] {
        let line = "\u{25aa} Cancelled";
        [
            on_screen(band, "\u{25cf} Cancelled ", "Cancelled"),
            on_screen(band, line, "\u{25aa}"),
            on_screen(band, line, "Cancelled"),
            on_screen(band, line, "notes.txt"),
            on_screen(band, "! tool:", "tool:"),
            on_screen(band, "! tool:", "read_file ok"),
            on_screen(band, "\u{2503} keep the header", "\u{2503}"),
        ]
    }

    /// Dark to light: what [`stopped_and_notice`] reads once a block queued
    /// dark has landed light. What the stopped line names is 245 on either
    /// screen (`tool_stdout_style`, `theme.zig:144,189@v0.0.21`).
    const STOPPED_LIGHT: [u8; 7] = [241, 238, 235, 245, 238, 241, 235];
    /// And light to dark.
    const STOPPED_DARK: [u8; 7] = [245, 252, 255, 245, 252, 250, 255];

    #[test]
    fn a_stopped_call_and_a_notice_queued_before_a_report_land_in_the_palette_the_report_set() {
        // The recolour a report owes is paid before the tick's appends
        // (`commit_document`), so a block queued before the report and landing
        // after it is never on the screen to be recoloured: it lands in the
        // new theme because its rows name slots.
        //
        // Dark to light.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        a_turn_under_way(&mut shell, &mut band, &mut out, &mut failures, now);
        a_stopped_group_and_a_notice_queued(&mut shell);
        shell.route_bytes(WENT_LIGHT);
        let light = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(
            stopped_and_notice(&band),
            STOPPED_LIGHT.map(Some),
            "row, mark, Cancelled, name, label, notice, rail: {light:?}"
        );
    }

    #[test]
    fn a_stopped_call_and_a_notice_queued_light_land_in_the_dark_palette_the_report_set() {
        // [`a_stopped_call_and_a_notice_queued_before_a_report_land_in_the_palette_the_report_set`],
        // light to dark: the stopped line drawn light keeps its name's 245,
        // which is in no pair of upstream's table.
        let mut other = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        a_turn_under_way(&mut other, &mut band, &mut out, &mut failures, now);
        other.route_bytes(WENT_LIGHT);
        tick(&mut other, &mut band, &mut out, &mut failures, now);
        a_stopped_group_and_a_notice_queued(&mut other);
        other.route_bytes(WENT_DARK);
        let dark = tick(&mut other, &mut band, &mut out, &mut failures, now);
        assert_eq!(
            stopped_and_notice(&band),
            STOPPED_DARK.map(Some),
            "row, mark, Cancelled, name, label, notice, rail: {dark:?}"
        );
    }

    /// The call [`a_command_running`] started, returned with a status its row
    /// says at once.
    fn the_command_fails(shell: &mut Fixture) {
        shell.apply(UiEvent::ToolResult {
            call_id: "1".to_string(),
            tool: "terminal".to_string(),
            ok: true,
            detail: String::new(),
            outcome: crate::tools::Outcome::Exited(3),
            changes: None,
            file: None,
        });
    }

    /// The text of the screen's bottom-most row that opens with `row`, read
    /// off the band's record of the screen.
    fn row_on_screen(band: &Band, row: &str) -> Option<String> {
        use super::super::grid::Cell;
        let grid = band.shadow();
        (1..=grid.rows())
            .rev()
            .map(|line| {
                (1..=grid.cols())
                    .filter_map(|column| match grid.cell(line, column) {
                        Some(Cell::Lead { grapheme, .. }) => Some(grapheme.clone()),
                        Some(Cell::Empty) => Some(" ".to_string()),
                        _ => None,
                    })
                    .collect::<String>()
            })
            .find(|text| text.starts_with(row))
            .map(|text| text.trim_end().to_string())
    }

    #[test]
    fn a_switch_then_a_narrower_screen_before_a_groups_rewrite_lands_cuts_both_drawings_there() {
        // A report and then a resize, both between a group's rewrite being
        // queued and its landing. The resize drops the recolour owed against
        // the screen that was (`Shell::resize`) and the rewrite lands on the
        // narrower one in the palette in force, its call row cut with an
        // ellipsis -- and both drawings it records are cut at that width, so
        // the next switch draws the cut row again rather than leaving it.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        a_turn_under_way(&mut shell, &mut band, &mut out, &mut failures, now);
        a_command_running(&mut shell);
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        the_command_fails(&mut shell);
        shell.route_bytes(WENT_LIGHT);
        assert!(matches!(shell.resize(24, 26), Resize::Repaint(_)));
        band.invalidate(24, 26);
        shell.damage_told();
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        let cut = row_on_screen(&band, "\u{25cf} Exited 3 ").expect("the call row");
        assert!(cut.ends_with('\u{2026}'), "the row was not cut: {cut:?}");
        assert_eq!(on_screen(&band, "\u{25cf} Exited 3 ", "Exited"), Some(241));
        assert_eq!(on_screen(&band, "\u{25cf} Exited 3 ", "\"hi"), Some(241));

        shell.route_bytes(WENT_DARK);
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(row_on_screen(&band, "\u{25cf} Exited 3 "), Some(cut));
        assert_eq!(on_screen(&band, "\u{25cf} Exited 3 ", "Exited"), Some(245));
        assert_eq!(on_screen(&band, "\u{25cf} Exited 3 ", "\"hi"), Some(250));
    }

    #[test]
    fn a_group_closed_and_a_switch_before_any_of_it_lands_is_drawn_in_the_new_palette() {
        // The call, its result and the answer that closes the group, all
        // queued, and a report before the tick: the group's rows land as the
        // group draws them in the palette in force, and the closed block is
        // drawn again on the next switch.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        a_turn_under_way(&mut shell, &mut band, &mut out, &mut failures, now);
        a_command_then_an_answer(&mut shell);
        shell.route_bytes(WENT_LIGHT);
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(on_screen(&band, "\u{25cf} Ran ", "Ran"), Some(241));
        assert_eq!(on_screen(&band, "\u{25cf} Ran ", "\"hi"), Some(241));
        assert_eq!(on_screen(&band, "\u{25cf} Ran ", "# note"), Some(243));
        shell.route_bytes(WENT_DARK);
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(on_screen(&band, "\u{25cf} Ran ", "Ran"), Some(245));
        assert_eq!(on_screen(&band, "\u{25cf} Ran ", "\"hi"), Some(250));
        assert_eq!(on_screen(&band, "\u{25cf} Ran ", "# note"), Some(245));
    }

    #[test]
    fn a_rewrite_queued_before_a_switch_keeps_the_rows_the_switch_drew_and_their_drawings() {
        // The group is on the screen; its call's result is queued; the
        // terminal reports light. The recolour draws the landed rows light
        // first, and the rewrite then lands in light too -- the row of the
        // read before it the same the recolour left, so it is kept rather than
        // written again
        // (`Grid::row_matches`), and recorded with the rewrite's drawings: the
        // next switch draws it dark.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        a_turn_under_way(&mut shell, &mut band, &mut out, &mut failures, now);
        for event in a_call("0", "a.txt") {
            shell.apply(event);
        }
        a_command_running(&mut shell);
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        the_command_fails(&mut shell);
        shell.route_bytes(WENT_LIGHT);
        let light = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(
            light.matches("Read a.txt").count(),
            1,
            "the read's row was written again rather than kept: {light:?}"
        );
        assert_eq!(on_screen(&band, "\u{251c} Read a.txt", "Read"), Some(241));
        assert_eq!(on_screen(&band, "\u{2514} Exited 3 ", "\"hi"), Some(241));
        shell.route_bytes(WENT_DARK);
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(on_screen(&band, "\u{251c} Read a.txt", "Read"), Some(245));
        assert_eq!(on_screen(&band, "\u{2514} Exited 3 ", "\"hi"), Some(250));
    }

    #[test]
    fn a_stopped_call_queued_while_ctrl_o_is_up_lands_in_the_palette_the_report_set() {
        // The same rows held back while the full transcript has the other
        // plane: the group is on the primary screen, Ctrl-O opens, the notice
        // and the stop are queued, the terminal reports light, and Ctrl-O
        // closes. The recolour waits for the primary plane, is paid there
        // first, and the held appends land after it. Both ways.
        for (light_first, report, wanted) in [
            (false, WENT_LIGHT, STOPPED_LIGHT),
            (true, WENT_DARK, STOPPED_DARK),
        ] {
            let mut shell = shell();
            let mut band = Band::new();
            let mut failures = FrameFailures::default();
            let mut out = screen();
            let now = Instant::now();
            a_turn_under_way(&mut shell, &mut band, &mut out, &mut failures, now);
            if light_first {
                shell.route_bytes(WENT_LIGHT);
                tick(&mut shell, &mut band, &mut out, &mut failures, now);
            }
            a_change_running(&mut shell);
            tick(&mut shell, &mut band, &mut out, &mut failures, now);
            shell.route_bytes(b"\x0f");
            tick(&mut shell, &mut band, &mut out, &mut failures, now);
            assert!(band.on_alternate(), "Ctrl-O did not take the plane");
            a_notice_a_card_and_the_stop_queued(&mut shell);
            shell.route_bytes(report);
            tick(&mut shell, &mut band, &mut out, &mut failures, now);
            shell.route_bytes(b"\x0f");
            let mut back = tick(&mut shell, &mut band, &mut out, &mut failures, now);
            back.push_str(&tick(&mut shell, &mut band, &mut out, &mut failures, now));
            assert!(!band.on_alternate(), "Ctrl-O did not give the plane back");
            assert_eq!(
                stopped_and_notice(&band),
                wanted.map(Some),
                "light first {light_first}: row, mark, Cancelled, name, \
                 label, notice, rail: {back:?}"
            );
        }
    }

    #[test]
    fn a_tool_groups_rows_are_spelt_as_upstream_spells_them_across_a_switch() {
        // A group's rows drawn again are what the group draws in the new
        // mode, every grey spelt `38;5` as fx's builtins are at every depth
        // (`theme.zig:75-159@481104fd`): the statusline grey `245`/`241`
        // (`:81,124`), the highlighter's string `250`/`241` and comment
        // `245`/`243` (`:109-111,152-154`) (`p5-toolgroup-retint`, `-tc`).
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        a_turn_under_way(&mut shell, &mut band, &mut out, &mut failures, now);
        a_command_then_an_answer(&mut shell);
        let landed = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        let read = |written: &str| {
            [
                fg_spelt(written, "Ran "),
                fg_spelt(written, "\"hi"),
                fg_spelt(written, "# note"),
            ]
        };
        let spelt = |wanted: [&str; 3]| wanted.map(|wanted| Some(wanted.to_string()));
        assert_eq!(
            read(&landed),
            spelt(["38;5;245", "38;5;250", "38;5;245"]),
            "{landed:?}"
        );

        shell.route_bytes(WENT_LIGHT);
        let light = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(
            read(&light),
            spelt(["38;5;241", "38;5;241", "38;5;243"]),
            "{light:?}"
        );

        shell.route_bytes(WENT_DARK);
        let back = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(
            read(&back),
            spelt(["38;5;245", "38;5;250", "38;5;245"]),
            "{back:?}"
        );
    }

    #[test]
    fn a_code_blocks_kind_ends_with_the_block_so_the_summary_after_it_is_a_summary() {
        // The rows after a code block are not the block's: the summary under
        // an answer that ends in one is a dark 245 like a comment, and goes to
        // the summary's 247 on a light screen, not to the comment's 243.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        a_turn_under_way(&mut shell, &mut band, &mut out, &mut failures, now);
        shell.apply(UiEvent::Delta(
            "Run it.\n\n```sh\n# build it\nzig build\n```\n".to_string(),
        ));
        shell.apply(UiEvent::TurnEnded { failure: None });
        shell.flush_paced();
        let landed = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(fg_of(&landed, "# build it"), Some(245), "{landed:?}");
        assert_eq!(fg_of(&landed, "0s ("), Some(245), "{landed:?}");

        shell.route_bytes(WENT_LIGHT);
        let written = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(fg_of(&written, "# build it"), Some(243), "{written:?}");
        assert_eq!(
            fg_of(&written, "0s ("),
            Some(247),
            "the summary under a code block was taken for the block's: {written:?}"
        );

        shell.route_bytes(WENT_DARK);
        let back = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(fg_of(&back, "# build it"), Some(245), "{back:?}");
        assert_eq!(fg_of(&back, "0s ("), Some(245), "{back:?}");
    }

    #[test]
    fn a_fence_the_turn_left_open_is_a_code_block_and_ends_as_one() {
        // A turn that ends inside a fence: the presenter gives the block up
        // when the answer closes (`close_answer`, `markdown.finish`), on the
        // turn's end -- the same `present` arm, so the same kind, and the
        // summary written after it is plain.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        a_turn_under_way(&mut shell, &mut band, &mut out, &mut failures, now);
        shell.apply(UiEvent::Delta("```sh\n# build it\nzig build\n".to_string()));
        shell.apply(UiEvent::TurnEnded { failure: None });
        shell.flush_paced();
        let landed = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(fg_of(&landed, "# build it"), Some(245), "{landed:?}");
        assert_eq!(fg_of(&landed, "0s ("), Some(245), "{landed:?}");

        shell.route_bytes(WENT_LIGHT);
        let written = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(fg_of(&written, "# build it"), Some(243), "{written:?}");
        assert_eq!(fg_of(&written, "0s ("), Some(247), "{written:?}");
    }

    #[test]
    fn an_indented_code_block_is_a_code_block_and_ends_as_one() {
        // Four columns of indent after a blank line is a code block with no
        // fence and no info word; this one's language is inferred (ts), so it
        // has a comment to recolour. The prose after it is plain.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        a_turn_under_way(&mut shell, &mut band, &mut out, &mut failures, now);
        shell.apply(UiEvent::Delta(
            concat!(
                "Steps:\n\n    // resume it\n",
                "    const hook = await resumeHook(token, { cleanup: true } as CleanupSignal);\n",
                "\nDone with `it`.\n",
            )
            .to_string(),
        ));
        shell.apply(UiEvent::TurnEnded { failure: None });
        shell.flush_paced();
        let landed = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(fg_of(&landed, "// resume it"), Some(245), "{landed:?}");
        assert_eq!(fg_of(&landed, "const"), Some(252), "{landed:?}");
        assert_eq!(fg_of(&landed, "it\u{1b}[39m."), Some(255), "{landed:?}");
        assert_eq!(fg_of(&landed, "0s ("), Some(245), "{landed:?}");

        shell.route_bytes(WENT_LIGHT);
        let written = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(fg_of(&written, "// resume it"), Some(243), "{written:?}");
        assert_eq!(fg_of(&written, "const"), Some(238), "{written:?}");
        assert_eq!(fg_of(&written, "0s ("), Some(247), "{written:?}");
    }

    #[test]
    fn a_resumed_answers_code_block_is_recorded_and_recoloured_as_a_live_ones() {
        // A resumed session's answer goes through the same presenter
        // (`Shell::hydrate` -> `write_answer` -> `present`), so its code block
        // is recorded as one and the summary the replay writes after it is
        // plain.
        use super::super::hydration::{Ending, HydratedStep, HydratedTurn, Hydration};
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        shell.hydrate(
            Hydration {
                title: Some("saved".to_string()),
                turns: vec![HydratedTurn {
                    sent: "saved".to_string(),
                    steps: vec![HydratedStep::Text(
                        "Run `zig build` first.\n\n```sh\n# build it\nzig build\n```\n".to_string(),
                    )],
                    ending: Ending::Concluded {
                        seconds: 0,
                        output: Some(40),
                    },
                    started_at_ms: 0,
                    concluded_at_ms: None,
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
                next_image: 1,
            },
            false,
        );
        shell.flush_paced();
        let landed = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(fg_of(&landed, "zig build"), Some(255), "{landed:?}");
        assert_eq!(fg_of(&landed, "# build it"), Some(245), "{landed:?}");
        assert_eq!(fg_of(&landed, "0s ("), Some(245), "{landed:?}");

        shell.route_bytes(WENT_LIGHT);
        let written = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(fg_of(&written, "zig build"), Some(235), "{written:?}");
        assert_eq!(fg_of(&written, "# build it"), Some(243), "{written:?}");
        assert_eq!(fg_of(&written, "0s ("), Some(247), "{written:?}");
    }

    #[test]
    fn a_report_recolours_the_page_on_the_other_plane_once() {
        // `p5-toolgroup-ctrlo` `full-light`: Ctrl-O's page is up while the
        // terminal goes light. Its rows name their slots, so they are the same
        // rows, and only the theme says that the screen does not hold them.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        a_turn_under_way(&mut shell, &mut band, &mut out, &mut failures, now);
        shell.route_bytes(b"\x0f");
        let page = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert!(band.on_alternate(), "Ctrl-O did not take the plane");
        assert_eq!(fg_of(&page, "esc close"), Some(245), "{page:?}");
        for (report, grey) in [(WENT_LIGHT, 241), (WENT_DARK, 245)] {
            shell.route_bytes(report);
            let page = tick(&mut shell, &mut band, &mut out, &mut failures, now);
            assert_eq!(fg_of(&page, "esc close"), Some(grey), "{page:?}");
            let again = tick(&mut shell, &mut band, &mut out, &mut failures, now);
            assert_eq!(again, "", "the page was written twice");
        }
    }

    #[test]
    fn a_theme_that_is_picked_repaints_what_is_on_the_screen() {
        // Each kind of row the document holds: prose, a table's cell and its
        // rules, a quote, a list, code, and a tool group's rows.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        a_turn_under_way(&mut shell, &mut band, &mut out, &mut failures, now);
        shell.apply(UiEvent::Delta(
            "Run `zig build`.\n\n| Step | Command |\n|---|---|\n| test | `zig test` |\n\n\
             > quoted\n\n- item\n\n"
                .to_string(),
        ));
        a_change_running(&mut shell);
        shell.apply(UiEvent::TurnEnded { failure: None });
        shell.flush_paced();
        let _ = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        let picks = |name: &str| format!("/theme {name}\r").into_bytes();
        shell.route_bytes(&picks("geist"));
        let written = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        // `geist-dark.json`: inline_code, divider (a rule and a quote's rail),
        // list_marker, statusline (a call's row) and user_card_marker (a
        // group's mark).
        for (ink, text) in [
            ("161;161;161", "zig build"),
            ("161;161;161", "zig test"),
            ("135;135;135", "\u{250c}"),
            ("135;135;135", "\u{2502} \u{1b}"),
            ("161;161;161", "\u{2022} "),
            ("10;199;180", "\u{25cf}"),
        ] {
            // Behind the last colour before it, whatever moved between them.
            let at = written.find(text).expect(text);
            let colour = written[..at].rfind("\u{1b}[38;").expect("a colour");
            assert!(
                written[colour..].starts_with(&format!("\u{1b}[38;2;{ink}m")),
                "{text:?} is not in {ink}: {written:?}"
            );
        }
        // And back: nothing of it stays.
        shell.route_bytes(&picks("fx"));
        let written = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(fg_of(&written, "zig test"), Some(255), "{written:?}");
        assert!(!written.contains("38;2;"), "{written:?}");
    }

    #[test]
    fn a_tables_cells_follow_a_report_as_the_prose_beside_it_does() {
        // fx v0.0.21 rewrites a table's cells on a switch
        // (`retintEntriesForTheme`, `store.zig:4675-4684`), where v0.0.16 left
        // them in the shade they were drawn in (`p5-inline-code-table`).
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        a_turn_under_way(&mut shell, &mut band, &mut out, &mut failures, now);
        shell.apply(UiEvent::Delta(
            "Run `zig build` first.\n\n| Step | Command |\n|---|---|\n| test | `zig test` |\n\nDone.\n"
                .to_string(),
        ));
        shell.apply(UiEvent::TurnEnded { failure: None });
        shell.flush_paced();
        let landed = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(fg_of(&landed, "zig build"), Some(255), "{landed:?}");
        assert_eq!(fg_of(&landed, "zig test"), Some(255), "{landed:?}");

        shell.route_bytes(WENT_LIGHT);
        let written = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(fg_of(&written, "zig build"), Some(235), "{written:?}");
        assert_eq!(fg_of(&written, "zig test"), Some(235), "{written:?}");
        assert_eq!(fg_of(&written, "0s ("), Some(247), "{written:?}");

        // And a table drawn light goes dark with the screen.
        shell.route_bytes(b"again\r");
        shell.start_turn();
        shell.apply(UiEvent::Delta(
            "| Step | Command |\n|---|---|\n| lint | `zig fmt` |\n\nDone.\n".to_string(),
        ));
        shell.apply(UiEvent::TurnEnded { failure: None });
        shell.flush_paced();
        let landed = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(fg_of(&landed, "zig fmt"), Some(235), "{landed:?}");
        shell.route_bytes(WENT_DARK);
        let back = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert_eq!(fg_of(&back, "zig fmt"), Some(255), "{back:?}");
    }

    #[test]
    fn a_report_that_flipped_and_flipped_back_before_it_was_paid_costs_nothing() {
        // The debt carries no palette of its own -- it is "the document, in
        // whatever palette is in force when it is paid" -- so a terminal that
        // reported light and dark again inside one tick is a terminal whose
        // document is already right. A debt that remembered an old-to-new pair
        // would repaint every cell twice and end on the wrong grey.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        a_document_on_the_screen(&mut shell, &mut band, &mut out, &mut failures, now);

        shell.route_bytes(WENT_LIGHT);
        shell.route_bytes(WENT_DARK);
        let written = tick(&mut shell, &mut band, &mut out, &mut failures, now);

        assert!(
            !written.contains("a streamed answer") && !written.contains("read_file ok"),
            "a report that changed nothing in the end still rewrote the \
             document: {written:?}"
        );
        assert!(
            !shell.owes_retint(),
            "the recolour was left owed after the tick that settled it"
        );
    }

    #[test]
    fn a_recolour_the_screen_refused_is_offered_again_on_the_next_tick() {
        // Nothing takes the debt, so nothing has to re-arm it: a refused
        // vector moved no byte, and the next tick offers exactly the same one
        // -- under the same frame budget every other refused write spends.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        a_document_on_the_screen(&mut shell, &mut band, &mut out, &mut failures, now);

        shell.route_bytes(WENT_LIGHT);
        out.refusals = 1;
        let refused = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert!(
            refused.is_empty(),
            "the refused tick wrote something: {refused:?}"
        );
        assert!(
            shell.owes_retint(),
            "a refused recolour was recorded as if it had landed"
        );

        let written = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert!(
            written.contains(&format!("{NOTICE_LIGHT} read_file ok")),
            "the recolour the screen refused was never offered again: {written:?}"
        );
        assert!(!shell.owes_retint());

        // And a report that arrives while one is still owed **moves** what is
        // owed rather than queueing behind it: the debt is the document in the
        // palette that is in force, so a retry writes where the terminal is
        // now rather than where it was when the refusal happened.
        shell.route_bytes(WENT_DARK);
        out.refusals = 1;
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        shell.route_bytes(WENT_LIGHT);
        let converged = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert!(
            !converged.contains(&format!("{NOTICE_DARK} read_file ok")),
            "the retry wrote the palette of the report that was refused rather \
             than the one the terminal has now: {converged:?}"
        );
    }

    #[test]
    fn a_report_while_a_question_owns_the_other_plane_waits_for_the_plane_to_come_back() {
        // A document row cannot be written on the buffer a question borrowed:
        // the terminal hands that buffer back on the way out, so those bytes
        // would be lost, and the rows they were meant for are still in the dark
        // palette when the user comes back to them. The debt waits instead.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        a_document_on_the_screen(&mut shell, &mut band, &mut out, &mut failures, now);

        shell.apply(a_change_too_big_for_the_band());
        assert_eq!(
            shell.screen_owner(),
            ScreenOwner::Alternate,
            "the question did not take the plane, so this case proves nothing"
        );
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        shell.reconcile_approval();

        shell.route_bytes(WENT_LIGHT);
        let borrowed = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert!(
            !borrowed.contains("read_file ok"),
            "the document was repainted onto the buffer the question borrowed: \
             {borrowed:?}"
        );
        assert!(
            shell.owes_retint(),
            "the recolour was dropped while the question was up"
        );

        // Answered: the plane comes back under a whole repaint of the band,
        // and the tick after it pays what the primary plane still owes.
        shell.route_bytes(b"3");
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        let back = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert!(
            back.contains(&format!("{NOTICE_LIGHT} read_file ok")),
            "the recolour never landed after the plane came back: {back:?}"
        );
    }

    #[test]
    fn a_reset_while_a_question_owns_the_other_plane_waits_for_the_plane_to_come_back() {
        // The screen a reset hands to scrollback is the one `1049h` saved, and
        // it is not on the terminal while the question is: scrolled there, it
        // would be the question's buffer that moved and the document that
        // stayed. Upstream defers the same way
        // (`SessionScrollbackHandoffUnavailable`,
        // `app_session_runtime.zig:1784-1793`).
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        a_document_on_the_screen(&mut shell, &mut band, &mut out, &mut failures, now);

        shell.apply(a_change_too_big_for_the_band());
        assert_eq!(
            shell.screen_owner(),
            ScreenOwner::Alternate,
            "the question did not take the plane, so this case proves nothing"
        );
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        shell.reconcile_approval();

        // The question has the keys, so the reset is reached the way the
        // router reaches it.
        crate::tui::router::CommandHandlers::reset(&mut shell.shell);
        let borrowed = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert!(
            !borrowed.contains("\u{1b}[24;1H\n") && !borrowed.contains("Run /help for commands"),
            "the reset was written onto the buffer the question borrowed: {borrowed:?}"
        );
        assert!(
            shell.owes_handoff(),
            "the handoff was dropped while the question was up"
        );

        // Answered: the plane comes back, and then the document goes to
        // scrollback and the welcome line lands on the screen it left.
        shell.route_bytes(b"3");
        let given_back = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert!(given_back.contains(LEAVES_ALTERNATE), "{given_back:?}");
        let back = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        // The document ends on the blank row under its notice, which is
        // erased with the band rather than carried.
        let handoff = format!(
            "\u{1b}[?2026h\u{1b}[?25l\u{1b}[21;1H\u{1b}[J\u{1b}[24;1H{}\u{1b}[?2026l",
            "\n".repeat(20)
        );
        assert!(back.starts_with(&handoff), "{back:?}");
        assert!(back.contains("Run /help for commands"), "{back:?}");
        assert!(!shell.owes_handoff());
    }

    #[test]
    fn a_reset_and_a_report_in_one_tick_never_repaint_the_document_handed_to_scrollback() {
        // The ordering that makes this a real hazard: a reset hands the
        // document to scrollback *before* the document writer runs, and the
        // recolour a report owes is paid by that writer. Paid against rows
        // the band still believed were on the screen, it would paint the
        // answer back onto the screen the reset emptied -- and it must not
        // matter which of the two the batch carried first. The handoff leaves
        // the band knowing the screen holds no document row, so the recolour
        // finds nothing to repaint.
        for report_first in [true, false] {
            let mut shell = shell();
            let mut band = Band::new();
            let mut failures = FrameFailures::default();
            let mut out = screen();
            let now = Instant::now();
            a_document_on_the_screen(&mut shell, &mut band, &mut out, &mut failures, now);

            if report_first {
                shell.route_bytes(WENT_LIGHT);
                shell.route_bytes(b"/clear\r");
            } else {
                shell.route_bytes(b"/clear\r");
                shell.route_bytes(WENT_LIGHT);
            }
            for tick_number in 0..2 {
                let written = tick(&mut shell, &mut band, &mut out, &mut failures, now);
                assert!(
                    !written.contains("a streamed answer") && !written.contains("read_file ok"),
                    "tick {tick_number} with the report {} the reset repainted \
                     the document it handed to scrollback: {written:?}",
                    if report_first { "before" } else { "after" }
                );
            }
        }
    }

    #[test]
    fn a_resize_and_a_report_in_one_tick_write_the_document_once_in_the_new_colours() {
        // The same hazard on the other road. A terminal that changed size
        // re-wrapped its own document by rules this crate does not model, so
        // every cell the shadow describes is a claim about a screen that is
        // gone -- and a recolour is a claim made out of exactly those cells.
        // The document is written again from its lines, in the palette the
        // report set, and nothing recolours it after that.
        for report_first in [true, false] {
            let mut shell = shell();
            let mut band = Band::new();
            let mut failures = FrameFailures::default();
            let mut out = screen();
            let now = Instant::now();
            a_document_on_the_screen(&mut shell, &mut band, &mut out, &mut failures, now);

            if report_first {
                shell.route_bytes(WENT_LIGHT);
                adopt_resize(&mut shell, &mut band, || (30, 100));
            } else {
                adopt_resize(&mut shell, &mut band, || (30, 100));
                shell.route_bytes(WENT_LIGHT);
            }
            let first = report_first;
            let written = tick(&mut shell, &mut band, &mut out, &mut failures, now);
            assert_eq!(written.matches("a streamed answer").count(), 1, "{first}");
            assert_eq!(
                fg_spelt(&written, "read_file ok").as_deref(),
                Some("38;5;241"),
                "the report first, {first}: {written:?}"
            );
            let written = tick(&mut shell, &mut band, &mut out, &mut failures, now);
            assert_eq!(written, "", "{first}");
        }
    }

    #[test]
    fn a_recolour_armed_before_a_resume_never_repaints_the_screen_somebody_else_had() {
        // A stop hands the terminal to the user's shell and a continue takes it
        // back, so every row on it -- the document's included -- is a claim
        // this session can no longer make. A recolour still owed from before
        // that is owed against a screen somebody else has been writing on, and
        // the band is only *told* when the frame is built, which is after the
        // recolour would have been paid.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        a_document_on_the_screen(&mut shell, &mut band, &mut out, &mut failures, now);

        shell.route_bytes(WENT_LIGHT);
        assert!(shell.owes_retint(), "the report armed nothing to defend");
        // The same screen the session was stopped on: nothing here is a resize.
        adopt_resume(&mut shell, &mut band, false);

        for tick_number in 0..2 {
            let written = tick(&mut shell, &mut band, &mut out, &mut failures, now);
            assert!(
                !written.contains("a streamed answer") && !written.contains("read_file ok"),
                "tick {tick_number} after a resume repainted the document out of \
                 a shadow describing a screen somebody else had: {written:?}"
            );
        }
    }

    #[test]
    fn a_block_landing_behind_a_resume_in_another_palette_owes_no_recolour_of_the_old_screen() {
        // A block painted dark lands after a report to light, behind a
        // resume: the shadow describes a screen somebody else has been
        // writing on, and the band has not been told, so nothing of the old
        // screen is repainted -- the report's recolour was dropped with it
        // (`Shell::external_damage`). The block's own rows are written in the
        // palette in force regardless. Both ways: the mark of the stopped
        // group's line, the file it names -- one grey in both -- and the
        // notice's body.
        for (light_first, report, wanted) in [
            (false, WENT_LIGHT, [238, 245, 241]),
            (true, WENT_DARK, [252, 245, 250]),
        ] {
            let mut shell = shell();
            let mut band = Band::new();
            let mut failures = FrameFailures::default();
            let mut out = screen();
            let now = Instant::now();
            a_document_on_the_screen(&mut shell, &mut band, &mut out, &mut failures, now);
            if light_first {
                shell.route_bytes(WENT_LIGHT);
                tick(&mut shell, &mut band, &mut out, &mut failures, now);
            }
            shell.route_bytes(b"next\r");
            shell.start_turn();
            a_change_running(&mut shell);
            shell.apply(UiEvent::Notice(super::super::notice::Notice::warning(
                "tool",
                "queued under the group",
            )));
            shell.apply(UiEvent::TurnEnded { failure: None });
            shell.flush_paced();
            shell.route_bytes(report);
            adopt_resume(&mut shell, &mut band, false);
            let mut landed = String::new();
            for tick_number in 0..2 {
                let written = tick(&mut shell, &mut band, &mut out, &mut failures, now);
                assert!(
                    !written.contains("a streamed answer") && !written.contains("read_file ok"),
                    "light first {light_first}, tick {tick_number} after a resume \
                     repainted the old screen's rows from a shadow describing a \
                     screen somebody else had: {written:?}"
                );
                landed.push_str(&written);
            }
            // And the rows that landed are in the palette in force all the
            // same: they were recoloured as they were written, not by a
            // recolour of the screen.
            let line = &landed[landed.find("\u{25aa}").expect("the stopped line")..];
            assert_eq!(
                [
                    fg_of(&landed, "\u{25aa}"),
                    fg_of(line, "notes.txt"),
                    fg_of(&landed, " queued under"),
                ],
                wanted.map(Some),
                "light first {light_first}: mark, name, notice: {landed:?}"
            );
        }
    }

    #[test]
    fn a_report_that_arrives_behind_a_resume_owes_no_recolour_at_all() {
        // The other order, and the one the arming guard is for: the report is
        // decoded after the resume was adopted and before any frame has told
        // the band what that means, so the shadow it would be paid from still
        // describes the screen that was.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        a_document_on_the_screen(&mut shell, &mut band, &mut out, &mut failures, now);

        adopt_resume(&mut shell, &mut band, false);
        shell.route_bytes(WENT_LIGHT);
        assert!(
            !shell.owes_retint(),
            "a report behind a resume owed a recolour of a screen this session \
             can no longer describe"
        );
        let written = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert!(
            !written.contains("a streamed answer") && !written.contains("read_file ok"),
            "the tick after a resume brought the old document back: {written:?}"
        );
    }

    #[test]
    fn a_recolour_deferred_by_damage_is_settled_by_the_frame_that_repairs_the_screen() {
        // Deferred is not the same answer as done. While the band cannot
        // describe the screen the recolour is **kept** -- and the tick goes on,
        // because the frame below it is exactly what makes the screen
        // describable again, and an early return here would starve the repair
        // that settles it. It terminates rather than looping: once that frame
        // has landed the band owns no document row of its own, and the debt is
        // settled with no bytes at all.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        a_document_on_the_screen(&mut shell, &mut band, &mut out, &mut failures, now);

        // Ctrl-L on a tick the screen refuses: the band is told -- its own
        // `damaged` is raised -- and the frame that would clear it never lands.
        shell.route_bytes(&[0x0c]);
        out.refusals = 1;
        tick(&mut shell, &mut band, &mut out, &mut failures, now);

        shell.route_bytes(WENT_LIGHT);
        assert!(
            shell.owes_retint(),
            "the report armed nothing, so this case proves nothing"
        );
        let repairing = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert!(
            !repairing.contains("read_file ok"),
            "a deferred recolour was paid out of a shadow that is not this \
             screen's: {repairing:?}"
        );
        assert!(
            repairing.contains("\u{1b}[?2026h"),
            "the tick that deferred the recolour never reached the frame that \
             repairs the screen: {repairing:?}"
        );
        assert!(
            shell.owes_retint(),
            "a deferred recolour was recorded as done"
        );

        // The frame has landed, so the next tick can answer: the band owns no
        // document row now, and settling the debt costs nothing.
        let settling = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert!(
            settling.is_empty(),
            "settling a deferred recolour wrote to the screen: {settling:?}"
        );
        assert!(
            !shell.owes_retint(),
            "the debt outlived the tick that settled it"
        );
        let idle = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert!(idle.is_empty(), "the session kept writing: {idle:?}");
    }

    #[test]
    fn a_report_in_the_middle_of_a_stream_leaves_nothing_in_the_old_palette() {
        // The row already on the screen is recoloured like any other document
        // row -- and what the pacer releases behind the report is written in
        // the palette that is in force when it lands (U-A's
        // `Transcript::emit_front`). The two halves must not disagree: a
        // session that recoloured only the rows on the screen, or painted only
        // what came after, would leave one of them in the greys of the
        // terminal that was. The answer carries no palette colour of its own,
        // so the rows on either side of the report are xfx's own lines.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        tick(&mut shell, &mut band, &mut out, &mut failures, now);
        shell.apply(UiEvent::Delta("half an answer".to_string()));
        shell.apply(UiEvent::Notice(super::super::notice::Notice::warning(
            "tool", "read",
        )));
        shell.flush_paced();
        let dark = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert!(
            dark.contains(&format!("{NOTICE_DARK} read")),
            "the line before the report never reached the screen: {dark:?}"
        );

        shell.route_bytes(WENT_LIGHT);
        shell.apply(UiEvent::Notice(super::super::notice::Notice::warning(
            "tool", "ran",
        )));
        shell.apply(UiEvent::Delta(" and the rest".to_string()));
        shell.flush_paced();
        let written = tick(&mut shell, &mut band, &mut out, &mut failures, now);

        assert!(
            written.contains(&format!("{NOTICE_LIGHT} read")),
            "the row on the screen kept the old palette: {written:?}"
        );
        assert!(
            written.contains(&format!("{NOTICE_LIGHT} ran")),
            "the notice that arrived with the report is not in the palette it \
             landed in: {written:?}"
        );
        assert!(
            // The notices are named rather than their grey alone: the light
            // palette paints the **divider** in the same 250 that a dark
            // notice is, and the divider is the band's own row.
            !written.contains(&format!("{NOTICE_DARK} read"))
                && !written.contains(&format!("{NOTICE_DARK} ran")),
            "a row went to the screen in the palette the session has left: \
             {written:?}"
        );
        assert!(
            written.contains("  and the rest"),
            "the answer behind the report never landed: {written:?}"
        );
    }

    #[test]
    fn the_error_a_session_leaves_with_is_the_one_that_started_the_run() {
        // A later failure describes a descriptor the first one already lost.
        let mut failures = FrameFailures::default();
        let start = Instant::now();
        assert!(failures
            .failed(refused(io::ErrorKind::PermissionDenied), start)
            .is_none());
        assert!(failures
            .failed(refused(io::ErrorKind::BrokenPipe), at(start, 499))
            .is_none());
        let fatal = failures
            .failed(refused(io::ErrorKind::BrokenPipe), at(start, 500))
            .expect("the budget ran out");
        assert_eq!(fatal.kind(), io::ErrorKind::PermissionDenied, "{fatal}");
    }

    #[test]
    fn a_frame_that_lands_gives_the_whole_budget_back() {
        // Otherwise a screen that hiccuped for four hundred milliseconds, then
        // worked for an hour, then hiccuped again would end a session that was
        // working the whole time.
        let mut failures = FrameFailures::default();
        let start = Instant::now();
        assert!(failures
            .failed(refused(io::ErrorKind::BrokenPipe), start)
            .is_none());
        assert!(failures
            .failed(refused(io::ErrorKind::BrokenPipe), at(start, 400))
            .is_none());
        failures.succeeded();

        assert!(
            failures
                .failed(refused(io::ErrorKind::BrokenPipe), at(start, 800))
                .is_none(),
            "the budget was not given back by the frame that landed"
        );
        assert!(
            failures
                .failed(refused(io::ErrorKind::BrokenPipe), at(start, 1_299))
                .is_none(),
            "the second run was measured from the first run's start"
        );
        assert!(failures
            .failed(refused(io::ErrorKind::BrokenPipe), at(start, 1_300))
            .is_some());
    }

    // -----------------------------------------------------------------------
    // the screen changing size under the loop
    // -----------------------------------------------------------------------

    /// A window size a test hands the loop, and a count of how often it was
    /// asked for one.
    ///
    /// A closure rather than `term::reported_window_size`, for the reason every screen
    /// in this module is a parameter: "the loop reads the terminal's size once
    /// per burst of winches" is a claim about how often a question is asked,
    /// and a function that asked the process's own terminal could only be
    /// tested by resizing the developer's window.
    fn sized(size: (u16, u16), asked: &std::cell::Cell<usize>) -> impl FnOnce() -> (u16, u16) + '_ {
        move || {
            asked.set(asked.get() + 1);
            size
        }
    }

    /// One tick through the session's own counted commit
    /// ([`commit_counted`]), on a clock that does not move.
    fn counted_tick(
        shell: &mut Shell,
        band: &mut Band,
        out: &mut FlakyScreen,
        failures: &mut FrameFailures,
    ) -> io::Result<()> {
        commit_counted(shell, band, out, failures, Instant::now(), Reconciled)
    }

    /// A screen that keeps every vector it takes apart from the others, and
    /// refuses a vector made only of bells `refusals` times, taking nothing.
    ///
    /// Apart, because the byte a bell is also ends every window title a frame
    /// writes (`OSC 0 ; … ST`): a count over the whole stream would count
    /// titles. And the refusal is aimed, because a frame goes out in the same
    /// tick and a case about a refused bell must not be one about a refused
    /// frame.
    #[derive(Default)]
    struct BellScreen {
        refusals: usize,
        vectors: Vec<Vec<u8>>,
    }

    impl BellScreen {
        /// The vectors that were bells and nothing else, as their lengths.
        fn rung(&self) -> Vec<usize> {
            self.vectors
                .iter()
                .filter(|vector| is_bells(vector))
                .map(Vec::len)
                .collect()
        }
    }

    fn is_bells(bytes: &[u8]) -> bool {
        !bytes.is_empty() && bytes.iter().all(|byte| *byte == BEL)
    }

    impl Sink for BellScreen {
        fn emit(&mut self, bytes: &[u8]) -> Result<(), Emit> {
            if self.refusals > 0 && is_bells(bytes) {
                self.refusals -= 1;
                return Err(Emit::ZeroProgress(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "not now",
                )));
            }
            self.vectors.push(bytes.to_vec());
            Ok(())
        }
    }

    #[test]
    fn the_model_columns_frame_asks_for_a_failed_catalog_again_and_an_idle_tick_does_not() {
        // The column's own redraw is what asks again, as upstream's render
        // path is (`footerContext` -> `ensureModelCache`,
        // `app_render_runtime.zig:559-568@481104fd`): through the counted
        // commit every frame goes out by, and only on a tick that owes one --
        // here past the failure's hold.
        let mut shell = shell_of(40, 120);
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        shell.apply(UiEvent::CatalogUnread {
            provider: crate::provider::ProviderId::Gateway,
            retry: Some(crate::provider::model::CatalogRetry::Unreachable),
            retry_at: catalog_due_ago(std::time::Duration::from_secs(2)),
        });
        shell.route_bytes(b"/model ");
        assert!(shell._control.try_recv().is_err(), "the edit asked");
        counted_tick(&mut shell, &mut band, &mut out, &mut failures).expect("the tick");
        assert_eq!(
            shell._control.try_recv().ok(),
            Some(crate::tui::bridge::TurnControl::Catalog(
                crate::tui::bridge::CatalogAsk::ACTIVITY
            ))
        );
        // The tick after it owes nothing, paints nothing and asks nothing.
        counted_tick(&mut shell, &mut band, &mut out, &mut failures).expect("the tick");
        assert!(shell._control.try_recv().is_err(), "an idle tick asked");
    }

    #[test]
    fn the_model_columns_frame_reads_the_catalogs_clock() {
        // The frame's ask is decided on the catalog's clock, the one that
        // counts sleep (`commit_counted` -> `Shell::settle_column`): a
        // failure just now holds the next read off for its backoff, and a
        // sleep past it ends the hold.
        let machine = crate::provider::catalog_clock::FakeMachine::new();
        let clock = machine.clock();
        let mut shell = shell_of(40, 120);
        shell.set_catalog_clock_for_test(clock.clone());
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let failed = clock.now();
        shell.apply(UiEvent::CatalogUnread {
            provider: crate::provider::ProviderId::Gateway,
            retry: Some(crate::provider::model::CatalogRetry::Unreachable),
            retry_at: crate::provider::catalog_clock::CatalogDue {
                since: Some(failed),
                at: failed + crate::provider::model::failure_backoff(1),
            },
        });
        shell.route_bytes(b"/model ");
        counted_tick(&mut shell, &mut band, &mut out, &mut failures).expect("the tick");
        assert!(
            shell._control.try_recv().is_err(),
            "the frame asked inside the failure's hold"
        );
        machine.sleep(Duration::from_secs(6));
        shell.route_bytes(b"a");
        counted_tick(&mut shell, &mut band, &mut out, &mut failures).expect("the tick");
        assert_eq!(
            shell._control.try_recv().ok(),
            Some(crate::tui::bridge::TurnControl::Catalog(
                crate::tui::bridge::CatalogAsk::ACTIVITY
            )),
            "the frame did not ask past a hold that ended asleep"
        );
    }

    #[test]
    fn owed_bells_go_out_after_the_frame_on_their_own_and_are_counted() {
        // Upstream writes the one byte through its frame sink, counted with
        // every other (`writeNotificationBell`, `runtime.zig:10152-10163`).
        // Here it is the tick's last vector: the rows a turn's bell announces
        // are in this tick's appends, and they land first.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = BellScreen::default();
        // Two owed, through the seam the loop hands refused bells back by.
        shell.restore_bells(2);
        commit_counted(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the tick");
        assert!(
            out.vectors.len() > 1,
            "no frame went out, so this proves nothing"
        );
        assert_eq!(
            out.vectors.last().map(Vec::as_slice),
            Some(&b"\x07\x07"[..]),
            "the bells were not the tick's last vector, or were not alone in it"
        );
        assert_eq!(out.rung(), [2], "a bell went out twice");
        let wrote: usize = out.vectors.iter().map(Vec::len).sum();
        assert_eq!(
            shell.metrics.ansi_bytes, wrote as u64,
            "/stats missed the bells"
        );
        assert_eq!(shell.take_bells(), 0, "the bells are still owed");

        // And a tick with none owed rings none.
        shell.route_bytes(b"x");
        commit_counted(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the tick");
        assert_eq!(out.rung(), [2]);
    }

    #[test]
    fn a_refused_bell_is_owed_again_and_rings_once() {
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = BellScreen {
            refusals: 1,
            ..BellScreen::default()
        };
        shell.restore_bells(1);
        commit_counted(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("a refusal inside the budget");
        assert!(out.rung().is_empty(), "the refused bell rang");
        commit_counted(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the bell owed");
        assert_eq!(out.rung(), [1], "the bell was forgotten, or rung twice");
    }

    #[test]
    fn a_bell_rings_on_the_other_plane_and_on_a_screen_no_band_fits_on() {
        // Both are states a session waits on the user in, which is when a
        // question's bell is for -- and a bell carries no coordinates, so
        // neither has a reason to hold it back.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();
        on_the_alternate_plane(&mut shell, &mut band, &mut out, &mut failures);
        // The question that took the plane owed one of its own; whatever it
        // owed, the ones owed now are the ones this case counts.
        let _ = shell.take_bells();
        shell.restore_bells(1);
        let mut out = BellScreen::default();
        commit_counted(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the tick on the other plane");
        assert_eq!(shell.screen_owner(), ScreenOwner::Alternate);
        assert_eq!(out.rung(), [1], "no bell on the other plane");

        let mut blind = self::shell();
        let mut band = Band::new();
        let mut out = screen();
        counted_tick(&mut blind, &mut band, &mut out, &mut failures).expect("the first frame");
        let _ = blind.resize(3, 10);
        assert!(blind.blind(), "the screen still fits a band");
        blind.restore_bells(1);
        let before = out.written.len();
        counted_tick(&mut blind, &mut band, &mut out, &mut failures).expect("the blind tick");
        assert_eq!(
            &out.written[before..],
            &[BEL],
            "a blind screen wrote more, or no bell"
        );
    }

    #[test]
    fn the_bell_vector_is_checked_for_its_count_and_for_nothing_else() {
        check_bells(b"\x07", 1).expect("one bell, declared");
        check_bells(b"\x07\x07\x07", 3).expect("three, declared");
        check_bells(b"\x07\x07", 1).expect_err("one more than declared");
        check_bells(b"", 1).expect_err("one fewer than declared");
        check_bells(b"\x07\x1b[1;1Hx", 1).expect_err("a bell that also wrote a cell");
        check_bells(b"\x07\x1b[2;1H", 1).expect_err("a bell that also moved the caret");
    }

    #[test]
    fn stats_counts_the_bytes_the_session_delivered_and_none_it_was_refused() {
        // `ansi_bytes` is the wire: after any run of ticks it is the length of
        // what the terminal took, refused frames contributing nothing until
        // the tick that lands them.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = FlakyScreen {
            refusals: 0,
            kind: io::ErrorKind::BrokenPipe,
            written: Vec::new(),
        };
        assert_eq!(shell.metrics.ansi_bytes, 0, "a session that wrote nothing");

        counted_tick(&mut shell, &mut band, &mut out, &mut failures).expect("the first frame");
        let first = out.written.len() as u64;
        assert!(
            first > 0,
            "the first frame wrote nothing, so this proves nothing"
        );
        assert_eq!(shell.metrics.ansi_bytes, first);

        // A frame the terminal refuses: owed again, and nothing counted.
        shell.route_bytes(b"x");
        out.refusals = 1;
        counted_tick(&mut shell, &mut band, &mut out, &mut failures)
            .expect("a refusal inside the budget");
        assert_eq!(
            out.written.len() as u64,
            first,
            "the refusal wrote something"
        );
        assert_eq!(
            shell.metrics.ansi_bytes, first,
            "a refused frame was counted"
        );

        // And the tick that lands it counts exactly what it put on the wire.
        counted_tick(&mut shell, &mut band, &mut out, &mut failures).expect("the frame owed");
        assert!(
            out.written.len() as u64 > first,
            "the owed frame never landed"
        );
        assert_eq!(shell.metrics.ansi_bytes, out.written.len() as u64);
    }

    #[test]
    fn stats_counts_a_whole_repaint_once_when_it_lands() {
        // `redraws`: a frame whose screen somebody else wrote on. The launch's
        // whole first frame is not one, an ordinary difference is not one, and
        // a damaged frame the terminal refused is counted by the tick that
        // finally lands it -- once.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();

        counted_tick(&mut shell, &mut band, &mut out, &mut failures).expect("the first frame");
        shell.route_bytes(b"x");
        counted_tick(&mut shell, &mut band, &mut out, &mut failures).expect("an ordinary frame");
        assert_eq!(shell.metrics.redraws, 0, "nothing damaged the screen yet");

        shell.external_damage();
        out.refusals = 2;
        for _ in 0..2 {
            counted_tick(&mut shell, &mut band, &mut out, &mut failures)
                .expect("a refusal inside the budget");
        }
        assert_eq!(
            shell.metrics.redraws, 0,
            "a repaint nobody received was counted"
        );

        counted_tick(&mut shell, &mut band, &mut out, &mut failures).expect("the whole repaint");
        assert_eq!(shell.metrics.redraws, 1);
        assert!(
            String::from_utf8_lossy(&out.written).contains(COMPOSER_MARKER),
            "the band was never repainted"
        );

        shell.route_bytes(b"y");
        counted_tick(&mut shell, &mut band, &mut out, &mut failures)
            .expect("an ordinary frame after it");
        assert_eq!(
            shell.metrics.redraws, 1,
            "a difference was counted as a repaint"
        );
    }

    #[test]
    fn stats_counts_the_footers_rows_a_frame_wrote_and_the_pieces_of_a_reply() {
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        counted_tick(&mut shell, &mut band, &mut out, &mut failures).expect("the first frame");
        let footer = shell.geometry.footer().count() as u64;
        assert_eq!(shell.metrics.footer_updates, footer, "a whole repaint");
        // One row changed: the composer's.
        shell.route_bytes(b"x");
        counted_tick(&mut shell, &mut band, &mut out, &mut failures).expect("a key's frame");
        assert_eq!(shell.metrics.footer_updates, footer + 1);
        // A frame the terminal refused wrote none, and one with nothing to say
        // is no frame.
        shell.route_bytes(b"y");
        out.refusals = 1;
        for _ in 0..3 {
            counted_tick(&mut shell, &mut band, &mut out, &mut failures).expect("the frame owed");
        }
        assert_eq!(shell.metrics.footer_updates, footer + 2);

        assert_eq!(shell.metrics.stream_chunks, 0);
        shell.start_turn();
        shell.apply(UiEvent::Delta(
            "One.\n\n```\ncode\n```\n\n| a |\n| --- |\n| b |\n\n---\n\n".to_string(),
        ));
        shell.flush_paced();
        let live = shell.metrics.stream_chunks;
        assert!(live >= 4, "text, a panel, a table and a rule: {live}");
        // A session read back is not a reply that came.
        shell.hydrate(one_saved_turn(), true);
        shell.flush_paced();
        assert_eq!(shell.metrics.stream_chunks, live);
    }

    #[test]
    fn stats_counts_a_burst_of_winches_as_one_resize_and_a_no_change_as_none() {
        let mut shell = shell();
        let mut band = Band::new();
        let asked = std::cell::Cell::new(0usize);
        let start = Instant::now();

        // A size that is not news: asked, and nothing counted.
        shell.render.mark_resize(start);
        resolve_resize(
            &mut shell,
            &mut band,
            start + RESIZE_DEBOUNCE,
            sized((24, 80), &asked),
        );
        assert_eq!(asked.get(), 1);
        assert_eq!(shell.metrics.debounced_resizes, 0);

        // A drag: four signals, one re-solve, one count.
        let later = start + Duration::from_secs(1);
        for at in [0, 10, 20, 30] {
            shell.render.mark_resize(later + Duration::from_millis(at));
        }
        resolve_resize(
            &mut shell,
            &mut band,
            later + RESIZE_DEBOUNCE,
            sized((30, 100), &asked),
        );
        assert_eq!(asked.get(), 2);
        assert_eq!(shell.metrics.debounced_resizes, 1);

        // A screen no band fits on is still a size the session now knows.
        let after = later + Duration::from_secs(1);
        shell.render.mark_resize(after);
        resolve_resize(
            &mut shell,
            &mut band,
            after + RESIZE_DEBOUNCE,
            sized((3, 10), &asked),
        );
        assert_eq!(shell.metrics.debounced_resizes, 2);
        // And a resize is not a damaged repaint: that is the other counter.
        assert_eq!(shell.metrics.redraws, 0);
    }

    #[test]
    fn a_burst_of_winches_costs_one_resolve() {
        // A person dragging a window edge produces a `SIGWINCH` per row it
        // passes through, and each one would otherwise cost a `TIOCGWINSZ`, a
        // re-solve, a re-wrap of the tail and a whole-screen repaint. The
        // debounce is a **deadline**, never a sleep: the UI thread is the only
        // reader of the terminal, and a thread asleep in the resize path is a
        // session that has stopped reading its keyboard.
        let mut shell = shell();
        let mut band = Band::new();
        let asked = std::cell::Cell::new(0usize);
        let start = Instant::now();

        for at in [0, 10, 20, 30] {
            shell.render.mark_resize(start + Duration::from_millis(at));
        }
        resolve_resize(&mut shell, &mut band, start, sized((30, 100), &asked));
        assert_eq!(
            asked.get(),
            0,
            "the loop read the terminal before it was due"
        );

        resolve_resize(
            &mut shell,
            &mut band,
            start + RESIZE_DEBOUNCE,
            sized((30, 100), &asked),
        );
        assert_eq!(asked.get(), 1, "the burst was not resolved");
        assert_eq!(shell.geometry.rows, 30);

        resolve_resize(
            &mut shell,
            &mut band,
            start + Duration::from_secs(60),
            sized((30, 100), &asked),
        );
        assert_eq!(asked.get(), 1, "the burst was resolved twice");
    }

    #[test]
    fn zero_by_zero_after_launch_is_no_new_information() {
        // A screen the terminal will not describe is not a screen of 24x80.
        // At launch that fallback is the only number there is; here there is a
        // band on a screen whose size is known, and replacing it would move the
        // band for a measurement that said nothing.
        let mut shell = shell();
        let mut band = Band::new();
        let asked = std::cell::Cell::new(0usize);
        let start = Instant::now();
        let before = shell.geometry;
        // The first frame every session owes, so what is left pending below is
        // whatever this case put there.
        let _ = shell.render.begin();

        shell.render.mark_resize(start);
        resolve_resize(
            &mut shell,
            &mut band,
            start + RESIZE_DEBOUNCE,
            sized((0, 0), &asked),
        );
        assert_eq!(asked.get(), 1);
        assert_eq!(shell.geometry, before, "the band was solved from nothing");
        assert!(
            shell.render.begin().is_none(),
            "a measurement that said nothing asked for a frame"
        );
    }

    #[test]
    fn resize_invalidates_the_shadow_for_one_full_repaint() {
        // The Task 1 seam, and the reason a resize may not be a difference: the
        // shadow is a claim about what is on the terminal's rows, and a
        // terminal that changed size re-wrapped its own document by rules xfx
        // does not model. The update after one is therefore the whole screen,
        // every row of it erased first, and exactly one of them.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let asked = std::cell::Cell::new(0usize);
        let start = Instant::now();

        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("the first frame");
        out.written.clear();

        shell.render.mark_resize(start);
        resolve_resize(
            &mut shell,
            &mut band,
            start + RESIZE_DEBOUNCE,
            sized((30, 100), &asked),
        );
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("the frame after the resize");

        let text = String::from_utf8(out.written.clone()).expect("utf-8");
        let blanked = |row: u16| text.contains(&format!("\u{1b}[{row};1H\u{1b}[K"));
        assert!(
            (7..=30).all(blanked),
            "the frame after a resize was a difference from a screen that no \
             longer exists: {text:?}"
        );
        let composer = shell.geometry.input_first;
        assert!(
            text.contains(&format!("\u{1b}[{composer};1H\u{1b}[38;5;255m\u{2503}")),
            "the composer was not repainted: {text:?}"
        );

        // And exactly one of them: the damage is answered by the frame that
        // paid for it, so the tick after it is silent again.
        out.written.clear();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("the tick after the repaint");
        assert!(
            out.written.is_empty(),
            "the resize left the band repainting whole for ever: {:?}",
            String::from_utf8_lossy(&out.written)
        );
    }

    // -------------------------------------------------------------------
    // text that has not landed is wrapped for the screen it lands on
    // -------------------------------------------------------------------
    //
    // The defect these were written red against: rows were measured when the
    // delta *arrived* and held as frozen strings until a tick could write
    // them. A write refused on one tick is retried on the next
    // (`commit_document`), and a screen that narrowed in between got rows
    // wrapped for the screen it used to be -- which
    // `Band::append_document` -> `render_append` -> `place` -> `row_text` ->
    // `clip` (`frame.rs:2631,1156,1626,1696,1758`) cuts to `geometry.cols`
    // **as it is now**. A row wrapped to 80 columns and clipped to 40 does not
    // get a second, narrower row for what fell off the end, and Phase 1 never
    // repaints a document row: the overhang was gone from the session rather
    // than from the frame.
    //
    // The repair is that the transcript keeps the **text** until the terminal
    // takes it and measures it inside the write itself
    // (`Transcript::emit_front`), so the width a row is wrapped at is always
    // the width it is written at. Only text the terminal has really seen is
    // left alone by a resize, which is the boundary `resize_unfinished`
    // already drew for the open tail.

    #[test]
    fn a_refusal_that_outlives_a_narrowing_resize_is_rewrapped_for_the_screen_the_retry_lands_on() {
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let start = Instant::now();
        let mut screen = FlakyScreen {
            refusals: 1,
            kind: io::ErrorKind::BrokenPipe,
            written: Vec::new(),
        };

        // One finished line, three distinct marker blocks so a partial loss
        // names exactly what went missing. At the fixture's 80-column start
        // this single (space-free) word hard-wraps at cols 80 -- word rule
        // `wrap.rs:293-301` -- into exactly `"A"*40 + "B"*40` and `"C"*10`,
        // with no clipping yet: 80 columns holds 80 cells.
        let a = "A".repeat(40);
        let b = "B".repeat(40);
        let c = "C".repeat(10);
        shell.write_transcript(&format!("{a}{b}{c}\n"));

        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("a zero-progress refusal is not fatal");
        assert!(
            screen.written.is_empty(),
            "the refusal must not have moved a single byte -- otherwise this \
             case is testing `Partial`, not `ZeroProgress`"
        );

        // The screen narrows to 40 columns strictly between the refusal and
        // the retry -- the same window `resize_unfinished` answers for the
        // *tail*, and which this text, never offered to any terminal, is
        // entitled to as well.
        shell.render.mark_resize(start);
        let asked = std::cell::Cell::new(0usize);
        resolve_resize(
            &mut shell,
            &mut band,
            start + RESIZE_DEBOUNCE,
            sized((24, 40), &asked),
        );

        // After the debounce the resize was resolved at, because that is the
        // order the loop can really produce: a retry timed before the resize
        // it is retrying across is a clock no session runs on, and the budget
        // `commit_frame` measures against would be reading it backwards.
        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            at(start, 58),
            Reconciled,
        )
        .expect("the retry");

        let text = String::from_utf8(screen.written).expect("utf-8");
        // Not asserted through `frame::clip`/`row_text` -- that would be the
        // clipping helper grading its own homework. This reads the literal
        // bytes the sink received, the same way every other case in this
        // module tells a landed row from a dropped one.
        for (marker, what) in [
            (&a, "the first 40 columns, which no width ever moved"),
            (
                &b,
                "the middle 40, which only a re-wrap for the narrower screen \
                 can place -- clipping the 80-column row loses it for good",
            ),
            (&c, "the tail of the line, on a row of its own"),
        ] {
            assert_eq!(
                text.matches(marker.as_str()).count(),
                1,
                "{what}: expected exactly once in {text:?}"
            );
        }
        // And in the order the line was written in. Three rows that each
        // landed once but in the wrong order is a different defect with the
        // same marker count.
        let (at_a, at_b, at_c) = (
            text.find(a.as_str()).expect("the first marker"),
            text.find(b.as_str()).expect("the second marker"),
            text.find(c.as_str()).expect("the third marker"),
        );
        assert!(
            at_a < at_b && at_b < at_c,
            "the re-wrapped rows did not keep the order of the line they came \
             from: {text:?}"
        );
    }

    #[test]
    fn text_queued_before_the_first_frame_is_wrapped_for_the_screen_that_frame_paints() {
        // The same guarantee without a refusal in it: a session whose terminal
        // reports its real size only after the first delta has been applied --
        // a `SIGWINCH` a pty delivers on attach, or a multiplexer settling.
        // Nothing has been offered to any terminal yet, so every row is owed at
        // the width the first frame is painted at.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut screen = screen();
        let start = Instant::now();

        let a = "A".repeat(40);
        let b = "B".repeat(40);
        let c = "C".repeat(10);
        shell.write_transcript(&format!("{a}{b}{c}\n"));

        shell.render.mark_resize(start);
        let asked = std::cell::Cell::new(0usize);
        resolve_resize(
            &mut shell,
            &mut band,
            start + RESIZE_DEBOUNCE,
            sized((24, 40), &asked),
        );

        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            at(start, 58),
            Reconciled,
        )
        .expect("the first frame");

        let text = String::from_utf8(screen.written).expect("utf-8");
        for marker in [&a, &b, &c] {
            assert_eq!(
                text.matches(marker.as_str()).count(),
                1,
                "a row of the first line was clipped or repeated: {text:?}"
            );
        }
    }

    #[test]
    fn a_refusal_that_outlives_a_widening_resize_is_rewrapped_for_the_screen_the_retry_lands_on() {
        // The other direction, and it fails differently: a narrowing loses
        // text, a widening leaves the answer in a column of the width it was
        // queued at while the screen around it is twice that. Both are the same
        // defect -- rows measured against a screen that is not the one they are
        // written on.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let start = Instant::now();
        let asked = std::cell::Cell::new(0usize);
        let mut screen = FlakyScreen {
            refusals: 1,
            kind: io::ErrorKind::BrokenPipe,
            written: Vec::new(),
        };

        // Narrow first, with nothing owed: this is the width the text is
        // queued at and has nothing to do with the width it lands at.
        shell.render.mark_resize(start);
        resolve_resize(
            &mut shell,
            &mut band,
            start + RESIZE_DEBOUNCE,
            sized((24, 40), &asked),
        );

        let a = "A".repeat(40);
        let b = "B".repeat(40);
        let c = "C".repeat(10);
        shell.write_transcript(&format!("{a}{b}{c}\n"));

        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            at(start, 58),
            Reconciled,
        )
        .expect("a zero-progress refusal is not fatal");
        assert!(screen.written.is_empty(), "the refusal moved bytes");

        shell.render.mark_resize(at(start, 100));
        resolve_resize(
            &mut shell,
            &mut band,
            at(start, 100) + RESIZE_DEBOUNCE,
            sized((24, 80), &asked),
        );

        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            at(start, 160),
            Reconciled,
        )
        .expect("the retry");

        let text = String::from_utf8(screen.written).expect("utf-8");
        assert_eq!(
            text.matches(format!("{a}{b}").as_str()).count(),
            1,
            "the 80 columns the screen now has were written as two 40-column \
             rows -- the text was wrapped for a screen it did not land on: \
             {text:?}"
        );
        assert_eq!(
            text.matches(c.as_str()).count(),
            1,
            "the rest of the line did not land exactly once: {text:?}"
        );
    }

    #[test]
    fn a_write_that_landed_is_not_remeasured_when_the_one_behind_it_is() {
        // The cross-product of the two mechanisms: a batch whose first row
        // lands and whose second is refused by its own check, with a resize
        // before the retry. What already reached the terminal is the
        // terminal's -- at the width it was written at, never offered again --
        // and only what did not is measured against the new screen. A repair
        // that re-measured "what is owed" without knowing where the batch
        // stopped would write the first row twice.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let start = Instant::now();
        let asked = std::cell::Cell::new(0usize);
        let mut screen = EveryVector::default();

        let a = "A".repeat(40);
        let b = "B".repeat(40);
        let c = "C".repeat(10);
        shell.write_transcript("LANDED\n");
        shell.write_transcript(&format!("{a}{b}{c}\n"));
        band.tamper_with(refusing_the_long_line);

        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("a refusal within budget is not fatal");
        assert_eq!(
            screen.0.len(),
            1,
            "the batch must stop at the refusal: {:?}",
            screen.0
        );

        band.untamper();
        shell.render.mark_resize(start);
        resolve_resize(
            &mut shell,
            &mut band,
            start + RESIZE_DEBOUNCE,
            sized((24, 40), &asked),
        );
        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            at(start, 58),
            Reconciled,
        )
        .expect("the retry");

        let whole: String = screen
            .0
            .iter()
            .map(|call| String::from_utf8_lossy(call).into_owned())
            .collect();
        // Once as the append that landed, and once with the document a screen
        // of another size is given: never as an append offered again.
        assert_eq!(whole.matches("LANDED").count(), 2, "{whole:?}");
        assert!(whole.contains("\u{1b}[1;1HLANDED"), "{whole:?}");
        let retried: String = screen.0[1..]
            .iter()
            .map(|call| String::from_utf8_lossy(call).into_owned())
            .collect();
        for marker in [&a, &b, &c] {
            assert_eq!(
                retried.matches(marker.as_str()).count(),
                1,
                "the refused write was not re-measured for the narrower \
                 screen: {retried:?}"
            );
        }
    }

    #[test]
    fn an_update_the_screen_refused_is_offered_again_whole_and_remeasured_after_a_resize() {
        // The other road to a retry: the update was refused as a whole -- the
        // descriptor took none of it -- so nothing it carried is on the
        // terminal, the row that had been staged first included. Every row is
        // owed again, and a resize before the retry re-measures all of them.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let start = Instant::now();
        let asked = std::cell::Cell::new(0usize);
        let mut screen = ScriptedSink::new([Err(Emit::ZeroProgress(io::Error::new(
            io::ErrorKind::WouldBlock,
            "the screen took nothing",
        )))]);

        let a = "A".repeat(40);
        let b = "B".repeat(40);
        shell.write_transcript("STAGED-FIRST\n");
        shell.write_transcript(&format!("{a}{b}\n"));

        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("a zero-progress refusal is not fatal");
        assert_eq!(screen.calls.len(), 1, "{:?}", screen.calls);
        assert!(
            shell.owes_document() && band.owes_primary_frame(),
            "a refused update left its rows or its band recorded as landed"
        );

        shell.render.mark_resize(start);
        resolve_resize(
            &mut shell,
            &mut band,
            start + RESIZE_DEBOUNCE,
            sized((24, 40), &asked),
        );
        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            at(start, 58),
            Reconciled,
        )
        .expect("the retry");
        assert_eq!(screen.calls.len(), 2, "{:?}", screen.calls);
        let retried = String::from_utf8_lossy(&screen.calls[1]).into_owned();
        assert_eq!(retried.matches("STAGED-FIRST").count(), 1, "{retried:?}");
        for marker in [&a, &b] {
            assert_eq!(
                retried.matches(marker.as_str()).count(),
                1,
                "the refused update was not re-measured for the narrower screen: {retried:?}"
            );
        }
        one_update(&retried, &b, shell.geometry.band_top());
    }

    #[test]
    fn without_a_resize_the_same_zero_progress_retry_keeps_every_marker() {
        // The positive control for the case above: same refusal, same finished
        // line, no resize in between. If this ever failed, the case above
        // would be proving something about the assertion method (a plain
        // substring search on the emitted bytes) rather than about the
        // resize -- this pins the method down first.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let start = Instant::now();
        let mut screen = FlakyScreen {
            refusals: 1,
            kind: io::ErrorKind::BrokenPipe,
            written: Vec::new(),
        };

        let a = "A".repeat(40);
        let b = "B".repeat(40);
        let c = "C".repeat(10);
        shell.write_transcript(&format!("{a}{b}{c}\n"));

        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("a zero-progress refusal is not fatal");
        assert!(screen.written.is_empty());

        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            at(start, 8),
            Reconciled,
        )
        .expect("the retry");

        let text = String::from_utf8(screen.written).expect("utf-8");
        for marker in [&a, &b, &c] {
            assert!(
                text.contains(marker.as_str()),
                "without a resize in between, the retry must keep every \
                 marker: {text:?}"
            );
        }
    }

    #[test]
    fn a_second_delta_of_a_still_open_line_recomputes_its_scroll_from_the_tail_a_resize_just_remeasured(
    ) {
        // Characterization, not a defect: this is the mechanism the case
        // above shows a *finished* line has none of. While a line is still
        // open, `Transcript::painted` (`transcript.rs`'s own field, not
        // anything `Shell` tracks) is the row count `resize_unfinished`
        // keeps current, and every further `push` measures its `scroll`
        // against *that*, not against columns or the append's own row count
        // alone -- which is exactly the state a fix for the case above would
        // have to reconstruct for rows that already left the tail.
        // `layout::MIN_COLS` is 20, so every width below is a real,
        // fittable screen and not `Resize::TooSmall` silently declining to
        // touch the transcript at all.
        let mut shell = shell();

        // The fixture starts at 80 columns. "A" * 40 fits one row there,
        // painted = 1.
        shell.write_transcript(&"A".repeat(40));
        let first = shell.take_pending();
        assert_eq!(first.len(), 1, "one push, one append: {first:?}");
        assert_eq!(first[0].rows, vec!["A".repeat(40)]);
        assert_eq!(first[0].scroll, 1, "the only row this line has, freshly");

        // Narrows to 20 columns strictly before the next delta.
        // `resize_unfinished` re-wraps the *open* tail now, not later:
        // 40 `A`s at 20 columns is two rows, so painted becomes 2 -- a fact
        // this narrowing alone produced, before the next delta adds a
        // single byte.
        shell.resize(24, 20);

        // A second, unrelated-length delta on the same still-open line: 25
        // `B`s land after the 40 `A`s, wrapped fresh as one 65-character
        // tail at 20 columns -- four rows in total (20, 20, 20, 5). A fix
        // that read only "how many rows does this delta's own text make"
        // (4, the same as the true total) or "how many columns are there
        // now" (20, which says nothing about how much of the tail a
        // previous width already accounted for) has no way to recover that
        // two of those four rows were already counted painted by the
        // resize, before this delta existed.
        shell.write_transcript(&"B".repeat(25));
        let second = shell.take_pending();
        assert_eq!(second.len(), 1, "one push, one append: {second:?}");
        assert_eq!(
            second[0].rows,
            vec![
                "A".repeat(20),
                "A".repeat(20),
                "B".repeat(20),
                "B".repeat(5),
            ],
            "the tail is re-wrapped whole, from both deltas, at the new width"
        );
        assert_eq!(
            second[0].scroll, 2,
            "two new rows beyond the two the resize had already re-measured \
             as painted -- not four, which is this delta's own row total, \
             and not a function of columns alone, which cannot distinguish \
             this session's `painted = 2` from a session that had painted \
             nothing at this same width"
        );
    }

    #[test]
    fn a_screen_that_shrank_leaves_the_exit_a_row_it_can_clear_from() {
        // `Band::painted_top` is what `term::shutdown` clears from, and after a
        // resize it is a row number in the screen that was. A session that
        // shrank and then left before its next frame landed would hand the exit
        // a row below the terminal's last one.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let asked = std::cell::Cell::new(0usize);
        let start = Instant::now();

        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("the first frame");
        assert_eq!(band.painted_top(), Some(22));

        shell.render.mark_resize(start);
        resolve_resize(
            &mut shell,
            &mut band,
            start + RESIZE_DEBOUNCE,
            sized((10, 40), &asked),
        );
        assert!(
            band.painted_top().is_some_and(|top| top <= 10),
            "the exit would clear from row {:?} of a ten-row screen",
            band.painted_top()
        );
    }

    #[test]
    fn a_winch_that_changed_nothing_costs_no_frame() {
        // A terminal that reports its size for a font change, and the second
        // winch of a burst whose first one already resolved. A repaint for
        // either would make an idle session's cost a function of how often its
        // terminal talks about itself.
        let mut shell = shell();
        let mut band = Band::new();
        let asked = std::cell::Cell::new(0usize);
        let start = Instant::now();
        let _ = shell.render.begin();

        shell.render.mark_resize(start);
        resolve_resize(
            &mut shell,
            &mut band,
            start + RESIZE_DEBOUNCE,
            sized((24, 80), &asked),
        );
        assert_eq!(asked.get(), 1, "the terminal was never asked");
        assert!(
            shell.render.begin().is_none(),
            "a resize to the size the screen already is asked for a frame"
        );
    }

    #[test]
    fn a_screen_no_band_fits_on_is_not_written_on_at_all() {
        // The window `Resize::TooSmall` opens. The geometry still describes the
        // screen the band was last solved for and the screen is smaller than
        // that, so every row the band would paint is addressed at a coordinate
        // the terminal no longer has -- and a terminal answers a `CUP` past its
        // last row by **clamping** it, silently, so the whole band lands on the
        // bottom row on top of itself. Nothing else asks for that frame; a
        // keystroke does.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let asked = std::cell::Cell::new(0usize);
        let start = Instant::now();

        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("the first frame");
        assert!(!out.written.is_empty(), "the band never painted at all");

        shell.render.mark_resize(start);
        resolve_resize(
            &mut shell,
            &mut band,
            start + RESIZE_DEBOUNCE,
            sized((4, 80), &asked),
        );
        assert_eq!(shell.geometry.rows, 24, "the band was solved for 4 rows");

        // A keystroke, which is what really asks for a frame in this window.
        out.written.clear();
        shell.route_bytes(b"z");
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("the tick on a screen too small for the band");
        assert!(
            out.written.is_empty(),
            "the band painted rows 22-24 onto a four-row screen: {:?}",
            String::from_utf8_lossy(&out.written)
        );

        // And it is **owed**, not lost: the screen grows back and the frame the
        // keystroke asked for is painted, with the keystroke in it.
        shell.render.mark_resize(start);
        resolve_resize(
            &mut shell,
            &mut band,
            start + RESIZE_DEBOUNCE,
            sized((24, 80), &asked),
        );
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("the frame after the screen grew back");
        let text = String::from_utf8(out.written.clone()).expect("utf-8");
        assert!(
            text.contains("\u{2503}\u{1b}[0m z"),
            "the frame the keystroke asked for never arrived: {text:?}"
        );
    }

    #[test]
    fn what_the_document_is_owed_waits_for_a_screen_to_be_written_on() {
        // The half that cannot be taken back. A document append is a **scroll**
        // followed by the rows it made room for, and a row that leaves the top
        // of the screen is in the terminal's native scrollback for good -- so an
        // append placed at coordinates the screen does not have does not merely
        // look wrong, it puts the wrong thing somewhere nothing can ever
        // rewrite. Held instead, exactly as a refused one is.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let asked = std::cell::Cell::new(0usize);
        let start = Instant::now();

        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("the first frame");

        shell.render.mark_resize(start);
        resolve_resize(
            &mut shell,
            &mut band,
            start + RESIZE_DEBOUNCE,
            sized((4, 80), &asked),
        );

        out.written.clear();
        shell.write_transcript("ANSWER-WITH-NO-SCREEN-TO-PUT-IT-ON");
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("the tick on a screen too small for the band");
        assert!(
            out.written.is_empty(),
            "an append was scrolled into a terminal it does not fit: {:?}",
            String::from_utf8_lossy(&out.written)
        );

        shell.render.mark_resize(start);
        resolve_resize(
            &mut shell,
            &mut band,
            start + RESIZE_DEBOUNCE,
            sized((24, 80), &asked),
        );
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("the frame after the screen grew back");
        let text = String::from_utf8(out.written.clone()).expect("utf-8");
        assert!(
            text.contains("ANSWER-WITH-NO-SCREEN-TO-PUT-IT-ON"),
            "the answer was dropped rather than held: {text:?}"
        );
    }

    #[test]
    fn a_screen_that_holds_the_band_is_never_blind() {
        // The bound on the rule above, and the reason it is derived rather than
        // flagged: a session whose screen holds its band must not be able to
        // reach the state that paints nothing. Every reading that is not
        // `TooSmall` leaves the geometry describing the screen.
        let mut shell = shell();
        let mut band = Band::new();
        let asked = std::cell::Cell::new(0usize);
        let start = Instant::now();
        assert!(!shell.blind(), "a fresh session cannot be painted on");

        for size in [(30, 100), (24, 80), (7, 20), (40, 132)] {
            shell.render.mark_resize(start);
            resolve_resize(
                &mut shell,
                &mut band,
                start + RESIZE_DEBOUNCE,
                sized(size, &asked),
            );
            assert!(
                !shell.blind(),
                "{size:?} holds a band and was treated as a screen that does not"
            );
        }
    }

    #[test]
    fn a_winch_nobody_has_resolved_yet_holds_the_screen_too() {
        // The window the debounce itself opens, and it is the same defect one
        // tick earlier. A `SIGWINCH` means the terminal has **already** changed
        // size; the band is not re-solved for `RESIZE_DEBOUNCE` afterwards, so
        // for that whole interval every row number the band would write is a
        // coordinate out of the screen that *was*. A frame there lands clamped
        // onto the bottom row, and an append there scrolls -- into native
        // scrollback, where nothing can take it back.
        //
        // Withholding is not the same as acting on the signal at once, which is
        // the thing the debounce exists to prevent: nothing is measured, nothing
        // is re-solved, and the frame is simply owed until the deadline comes
        // round.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let asked = std::cell::Cell::new(0usize);
        let start = Instant::now();

        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("the first frame");

        shell.render.mark_resize(start);
        out.written.clear();
        shell.route_bytes(b"z");
        shell.write_transcript("ANSWER-MID-DRAG");
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            start + Duration::from_millis(8),
            Reconciled,
        )
        .expect("a tick inside the debounce");
        assert!(
            out.written.is_empty(),
            "the band wrote to a screen whose size it has been told is stale: {:?}",
            String::from_utf8_lossy(&out.written)
        );
        assert_eq!(asked.get(), 0, "this case never measured anything");

        // And nothing is lost by the wait: the resolve comes round and both the
        // keystroke and the answer are still owed.
        resolve_resize(
            &mut shell,
            &mut band,
            start + RESIZE_DEBOUNCE,
            sized((30, 100), &asked),
        );
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            start + RESIZE_DEBOUNCE,
            Reconciled,
        )
        .expect("the frame the resize asked for");
        let text = String::from_utf8(out.written.clone()).expect("utf-8");
        assert!(
            text.contains("ANSWER-MID-DRAG"),
            "the answer released mid-drag was dropped: {text:?}"
        );
        assert!(
            text.contains("\u{2503}\u{1b}[0m z"),
            "the keystroke typed mid-drag was dropped: {text:?}"
        );
    }

    #[test]
    fn an_exit_with_a_winch_still_pending_measures_once_and_writes_the_tail() {
        // The hole the withheld-write rule opens at the one moment it cannot be
        // made up later. Nothing is written while a `SIGWINCH` is outstanding,
        // because until the band is re-solved every row number is a coordinate
        // out of the screen that was -- and the resolve is deliberately
        // `RESIZE_DEBOUNCE` away. A user who drags a window and then presses
        // Ctrl-D lands inside that window, and the exit is the **last** moment
        // the answer they were reading can reach the terminal at all: Phase 1
        // never repaints a document row.
        //
        // So an exit answers an outstanding winch *now*, deadline or not. That
        // is not the debounce being broken: the debounce exists to stop a drag
        // costing a re-solve per signal, and there is no drag left to protect
        // -- there is one measurement and then the session is over.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let asked = std::cell::Cell::new(0usize);
        shell.apply(UiEvent::Delta("TAIL-BEHIND-A-PENDING-WINCH".to_string()));
        shell.apply(UiEvent::TurnEnded { failure: None });
        assert!(shell.paced_backlog() > 0, "the stream was empty");

        // The winch, and no tick between it and the exit.
        shell.render.mark_resize(Instant::now());
        assert!(shell.blind(), "this case does not start where it means to");

        let broken = shut_down(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            true,
            Shutdown {
                reconcile: |_, _| Ok(Reconciled),
                drain: |_taken| {},
                size: sized((30, 100), &asked),
            },
        );

        assert!(broken.is_none(), "the screen refused: {broken:?}");
        assert_eq!(asked.get(), 1, "the exit never measured the screen");
        let written = String::from_utf8_lossy(&out.written).to_string();
        assert!(
            written.contains("TAIL-BEHIND-A-PENDING-WINCH"),
            "the band came down on an answer the runtime had already handed over: {written:?}"
        );
        // And at the coordinates the screen really has: the hint row of a
        // thirty-row screen is row 30, not row 24.
        assert!(
            written.contains("\u{1b}[30;1H"),
            "the tail was written at the coordinates of the screen that was: {written:?}"
        );
        assert!(
            !shell.blind(),
            "the exit left the session still refusing to write"
        );
    }

    #[test]
    fn an_exit_onto_a_screen_no_band_fits_on_writes_nothing_at_all() {
        // The exception the rule above must keep. A window dragged below the
        // smallest screen a band fits on is not a coordinate problem the exit
        // can measure its way out of: there is nowhere to put the answer. The
        // forced measurement happens, finds a screen that cannot hold a band,
        // and the session comes down silent -- which is the same trade the
        // running session makes, and for the harder reason: an append is a
        // scroll, and what it pushes into native scrollback at coordinates that
        // mean nothing can never be taken back.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let asked = std::cell::Cell::new(0usize);
        shell.apply(UiEvent::Delta("TAIL-WITH-NOWHERE-TO-GO".to_string()));
        shell.apply(UiEvent::TurnEnded { failure: None });
        shell.render.mark_resize(Instant::now());

        let broken = shut_down(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            true,
            Shutdown {
                reconcile: |_, _| Ok(Reconciled),
                drain: |_taken| {},
                size: sized((4, 80), &asked),
            },
        );

        assert!(broken.is_none(), "the screen refused: {broken:?}");
        assert_eq!(asked.get(), 1, "the exit never measured the screen");
        assert!(
            out.written.is_empty(),
            "the exit scrolled an answer into a terminal it does not fit: {:?}",
            String::from_utf8_lossy(&out.written)
        );
        assert!(shell.blind(), "a screen no band fits on was written on");
    }

    #[test]
    fn an_exit_with_no_winch_pending_measures_nothing() {
        // The bound on the forced resolve: it answers an **outstanding** signal
        // and does not invent one. An exit that measured unconditionally would
        // re-solve the band from a fresh reading on every shutdown, which is a
        // whole repaint on the way out for a screen nothing said had changed.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let asked = std::cell::Cell::new(0usize);
        shell.apply(UiEvent::Delta("ORDINARY-TAIL".to_string()));
        shell.apply(UiEvent::TurnEnded { failure: None });

        let broken = shut_down(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            true,
            Shutdown {
                reconcile: |_, _| Ok(Reconciled),
                drain: |_taken| {},
                size: sized((30, 100), &asked),
            },
        );

        assert!(broken.is_none(), "the screen refused: {broken:?}");
        assert_eq!(
            asked.get(),
            0,
            "an exit measured a screen nobody said had changed"
        );
        assert!(
            String::from_utf8_lossy(&out.written).contains("ORDINARY-TAIL"),
            "the ordinary exit stopped writing what the pacer held"
        );
    }

    #[test]
    fn a_turn_that_starts_does_not_erase_the_row_the_document_was_just_given() {
        // The controller found this as a scenario-13 flake: two builds, the same
        // facts, and a document that differed by the prompt echo. The race is
        // between two things the loop does not order:
        //
        //   * a submitted line is echoed into the document **immediately**
        //     (`Shell::echo` -> `Mark::Card`), and an append places the
        //     document's newest row at `band_top - 1`;
        //   * the turn it started is announced by the **runtime** a moment later
        //     (`UiEvent::TurnStarted`), and the activity row that appears grows
        //     the band by one -- so `band_top` becomes the row that echo is on.
        //
        // Every frame opens with `CUP(band_top,1)` + `ED`, so whichever run lost
        // that race had the row the user submitted erased: off the screen, and
        // never in scrollback, because this phase never repaints a document row.
        // The band has to carry the document up out of its way first, and the
        // carry has to be on the wire **before** the frame that takes the row.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();

        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            now,
            Reconciled,
        )
        .expect("the first frame");
        let idle_top = shell.geometry.band_top();

        // The echo, written the instant the line is submitted and while no turn
        // is running: it lands on the bottom row of the document.
        shell.route_bytes(b"say hello\r");
        out.written.clear();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            now,
            Reconciled,
        )
        .expect("the frame that appends the echo");
        let echoed = String::from_utf8_lossy(&out.written).into_owned();
        // The card's row: the rail in the hint grey, and the text in bold.
        assert!(
            echoed.contains(&format!(
                "\u{1b}[{};1H\u{1b}[38;5;255m\u{2503}\u{1b}[0m \u{1b}[1msay hello",
                idle_top - 1
            )),
            "the echo was not appended to the bottom document row: {echoed:?}"
        );

        // And now the runtime says the turn started, so the band grows onto it.
        shell.start_turn();
        shell.settle_band(now);
        let running_top = shell.geometry.band_top();
        assert_eq!(
            running_top + 2,
            idle_top,
            "the turn's rows did not grow the band, so this case proves nothing"
        );

        out.written.clear();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            now,
            Reconciled,
        )
        .expect("the frame the turn's row asked for");
        let written = String::from_utf8_lossy(&out.written).into_owned();

        let scrolled = written
            .find(&format!("\u{1b}[{};1H\n", shell.geometry.rows))
            .unwrap_or_else(|| {
                panic!("the band took a document row and carried nothing up: {written:?}")
            });
        // Whatever the frame writes on the band's new top -- the activity row
        // itself on a diffed frame, an `ED` on a whole one -- has to come after
        // the carry. Either way that row was the document's a moment ago.
        let taken = written
            .find(&format!("\u{1b}[{running_top};1H"))
            .unwrap_or_else(|| panic!("the frame never painted the band's new top: {written:?}"));
        assert!(
            scrolled < taken,
            "the document was carried up after the band had already taken its row: {written:?}"
        );
        assert!(
            !written.contains("say hello"),
            "the carry repainted a document row, which this phase never does: {written:?}"
        );
    }

    #[test]
    fn a_prompt_taller_than_the_room_under_the_document_shows_its_newest_rows_for_one_frame() {
        // fx v0.0.16's pending card (70611a91): the frame that clears the
        // composer paints only the newest rows of the card that fit between
        // the document's last row and the fixed content bottom, `rows - 4`,
        // and at least one (`buildPendingCardProjection`,
        // `src/core/app/app_render_runtime.zig:220-277@481104fd`); the frame
        // after that one commits writes the whole card
        // (`noteCommittedFrame` -> `adoptPendingSubmission`,
        // `src/core/app/input_submit_runtime.zig:289-307`, `:572-584`). On a
        // full 40-row screen a three-line draft leaves the document's last
        // row at 35, room for one row; a five-line one leaves it at 33, room
        // for three (`fx-p5-submit-preview-full-40x120-five`, frame 1).
        for (lines, shown) in [(3usize, 1usize), (5, 3)] {
            let mut shell = shell_of(40, 120);
            let mut band = Band::new();
            let mut failures = FrameFailures::default();
            let mut out = screen();
            let now = Instant::now();
            commit_frame(
                &mut shell,
                &mut band,
                &mut out,
                &mut failures,
                now,
                Reconciled,
            )
            .expect("the first frame");
            let words: Vec<String> = (1..=lines).map(|n| format!("PREVIEW-LINE-{n}")).collect();
            shell.route_bytes(format!("\x1b[200~{}\x1b[201~", words.join("\n")).as_bytes());
            commit_frame(
                &mut shell,
                &mut band,
                &mut out,
                &mut failures,
                now,
                Reconciled,
            )
            .expect("the frame that shows the draft");

            out.written.clear();
            shell.route_bytes(b"\r");
            commit_frame(
                &mut shell,
                &mut band,
                &mut out,
                &mut failures,
                now,
                Reconciled,
            )
            .expect("the frame that clears the composer");
            let first = String::from_utf8_lossy(&out.written).into_owned();
            for (index, word) in words.iter().enumerate() {
                assert_eq!(
                    first.contains(word.as_str()),
                    index >= lines - shown,
                    "{lines} lines, the frame that clears the composer, {word}: {first:?}"
                );
            }

            out.written.clear();
            commit_frame(
                &mut shell,
                &mut band,
                &mut out,
                &mut failures,
                now,
                Reconciled,
            )
            .expect("the frame after it");
            let second = String::from_utf8_lossy(&out.written).into_owned();
            for word in &words {
                assert!(
                    second.contains(&format!(
                        "\u{1b}[38;5;255m\u{2503}\u{1b}[0m \u{1b}[1m{word}\u{1b}[0m"
                    )),
                    "{lines} lines, the frame after it did not write the card's {word}: {second:?}"
                );
            }
        }
    }

    /// A terminal with a history, for what a preview leaves behind: the
    /// rows on the screen, the rows scrolled off its top, and the alternate
    /// buffer `?1049` saves the screen behind.
    ///
    /// A resize is tmux's, the terminal every capture of this crate runs in,
    /// as measured (`.prd/tui-phase5/receipts/submit-card-preview/round2/
    /// tmux-resize-probe.txt`): a shorter screen drops the rows under the
    /// cursor first, then moves rows off the top into the history; a taller
    /// one brings rows back from the history to the top; a narrower one cuts
    /// rows, and none of xfx's rows is a wrapped one for it to reflow. (The
    /// probe measured a shorter screen and a taller one, not a narrower one:
    /// cutting is this model's choice, and every row it cuts is short.)
    ///
    /// Bytes are parsed as one stream across reads, as a terminal's parser
    /// does: a character or an escape sequence a torn write left unfinished
    /// waits for the next bytes, which finish it or -- an `ESC` where a
    /// sequence's next byte should be -- abort it ([`Self::catch_up`]).
    struct Terminal {
        rows: usize,
        cols: usize,
        lines: Vec<Vec<char>>,
        history: Vec<String>,
        row: usize,
        col: usize,
        saved: Option<(Vec<Vec<char>>, usize, usize)>,
        fed: usize,
        /// Read but not yet parsed: the start of a character or of an escape
        /// sequence whose end has not been written.
        pending: Vec<u8>,
    }

    impl Terminal {
        fn new(rows: u16, cols: u16) -> Self {
            Self {
                rows: usize::from(rows),
                cols: usize::from(cols),
                lines: vec![Vec::new(); usize::from(rows)],
                history: Vec::new(),
                row: 0,
                col: 0,
                saved: None,
                fed: 0,
                pending: Vec::new(),
            }
        }

        /// Everything `written` holds past what this terminal has read, after
        /// what it read before and has not parsed yet. A character torn
        /// before its last byte waits; one the next bytes do not finish is
        /// a replacement character, as a terminal shows it.
        fn catch_up(&mut self, written: &[u8]) {
            self.pending.extend_from_slice(&written[self.fed..]);
            self.fed = written.len();
            let whole = self.pending.len() - unfinished_character(&self.pending);
            let text = String::from_utf8_lossy(&self.pending[..whole]).into_owned();
            let parsed = self.feed(&text);
            // What `feed` left is an unfinished sequence at the text's end:
            // the bytes it came from, character for character, unless one
            // of them was not UTF-8.
            assert!(
                !text[parsed..].contains('\u{fffd}'),
                "an unfinished sequence holds a byte that is not UTF-8: {:?}",
                &text[parsed..]
            );
            let left = text.len() - parsed;
            self.pending.drain(..whole - left);
        }

        /// Parses `text`, and returns how many of its bytes: all of them, or
        /// those before an escape sequence that has not ended yet.
        fn feed(&mut self, text: &str) -> usize {
            let chars: Vec<(usize, char)> = text.char_indices().collect();
            let mut at = 0;
            while at < chars.len() {
                let c = chars[at].1;
                at += 1;
                match c {
                    '\u{1b}' => match self.escape(&chars, at) {
                        Some(next) => at = next,
                        None => return chars[at - 1].0,
                    },
                    '\n' => self.linefeed(),
                    '\r' => self.col = 0,
                    '\u{8}' => self.col = self.col.saturating_sub(1),
                    c if c.is_control() => {}
                    c => self.put(c),
                }
            }
            text.len()
        }

        /// The sequence an `ESC` at `at - 1` opens: where parsing goes on,
        /// or `None` when the text ends before the sequence does. A CSI's
        /// parameters and intermediates run to its final byte; anything else
        /// where one should be -- the next update's `ESC` -- aborts it, and
        /// parsing goes on at that byte. An OSC runs to its BEL or ST, and an
        /// `ESC` that is not the ST's aborts it the same way.
        fn escape(&mut self, chars: &[(usize, char)], at: usize) -> Option<usize> {
            match chars.get(at).map(|&(_, c)| c) {
                Some('[') => {
                    let mut end = at + 1;
                    while end < chars.len() && ('\u{20}'..='\u{3f}').contains(&chars[end].1) {
                        end += 1;
                    }
                    let last = chars.get(end)?.1;
                    if !('\u{40}'..='\u{7e}').contains(&last) {
                        return Some(end);
                    }
                    let params: String = chars[at + 1..end].iter().map(|&(_, c)| c).collect();
                    self.csi(&params, last);
                    Some(end + 1)
                }
                Some(']') => {
                    let mut end = at + 1;
                    loop {
                        match chars.get(end)?.1 {
                            '\u{7}' => return Some(end + 1),
                            '\u{1b}' => {
                                return match chars.get(end + 1)?.1 {
                                    '\\' => Some(end + 2),
                                    _ => Some(end),
                                };
                            }
                            _ => end += 1,
                        }
                    }
                }
                // A second `ESC` aborts the first, and the escape starts again
                // there: the next update's, after a tear one byte past an `ESC`.
                Some('\u{1b}') => Some(at),
                Some(_) => Some(at + 1),
                None => None,
            }
        }

        fn csi(&mut self, params: &str, last: char) {
            let numbers: Vec<usize> = params
                .trim_start_matches(['?', '>', '<', '='])
                .split(';')
                .map(|n| n.parse().unwrap_or(0))
                .collect();
            let first = numbers.first().copied().unwrap_or(0);
            match last {
                'H' | 'f' => {
                    self.row = first.max(1).min(self.rows) - 1;
                    self.col = numbers.get(1).copied().unwrap_or(1).max(1).min(self.cols) - 1;
                }
                'G' => self.col = first.max(1).min(self.cols) - 1,
                'C' => self.col = (self.col + first.max(1)).min(self.cols - 1),
                'K' => {
                    let line = &mut self.lines[self.row];
                    if first == 2 {
                        line.clear();
                    } else {
                        line.truncate(self.col);
                    }
                }
                'J' => {
                    if first == 2 || first == 3 {
                        self.lines.iter_mut().for_each(Vec::clear);
                    } else {
                        self.lines[self.row].truncate(self.col);
                        self.lines[self.row + 1..].iter_mut().for_each(Vec::clear);
                    }
                }
                'X' => {
                    for offset in 0..first.max(1) {
                        if let Some(cell) = self.lines[self.row].get_mut(self.col + offset) {
                            *cell = ' ';
                        }
                    }
                }
                'h' if params == "?1049" => {
                    let screen = std::mem::replace(&mut self.lines, vec![Vec::new(); self.rows]);
                    self.saved = Some((screen, self.row, self.col));
                }
                'l' if params == "?1049" => {
                    if let Some((screen, row, col)) = self.saved.take() {
                        self.lines = screen;
                        self.row = row;
                        self.col = col;
                    }
                }
                _ => {}
            }
        }

        fn put(&mut self, c: char) {
            let line = &mut self.lines[self.row];
            while line.len() < self.col {
                line.push(' ');
            }
            if self.col < line.len() {
                line[self.col] = c;
            } else {
                line.push(c);
            }
            if self.col + 1 < self.cols {
                self.col += 1;
            }
        }

        fn linefeed(&mut self) {
            if self.row + 1 < self.rows {
                self.row += 1;
                return;
            }
            let top = self.lines.remove(0);
            if self.saved.is_none() {
                self.history.push(top.into_iter().collect());
            }
            self.lines.push(Vec::new());
        }

        fn resize(&mut self, rows: u16, cols: u16) {
            // The screen under the other buffer is the one with a history.
            if let Some((screen, row, col)) = self.saved.take() {
                self.lines = screen;
                (self.row, self.col) = (row, col);
                self.resize(rows, cols);
                let screen = std::mem::replace(&mut self.lines, vec![Vec::new(); self.rows]);
                self.saved = Some((screen, self.row, self.col));
                (self.row, self.col) = (0, 0);
                return;
            }
            let (rows, cols) = (usize::from(rows), usize::from(cols));
            if rows < self.rows {
                let mut cut = self.rows - rows;
                let below = (self.rows - 1 - self.row).min(cut);
                self.lines.truncate(self.rows - below);
                cut -= below;
                for line in self.lines.drain(..cut) {
                    self.history.push(line.into_iter().collect());
                }
                self.row -= cut;
            } else {
                for _ in 0..(rows - self.rows) {
                    match self.history.pop() {
                        Some(line) => {
                            self.lines.insert(0, line.chars().collect());
                            self.row += 1;
                        }
                        None => self.lines.push(Vec::new()),
                    }
                }
            }
            // A row that is too long runs on over the next, as in every
            // terminal that keeps what it cannot show, and pushes what is over
            // it off the top.
            let mut lines = Vec::new();
            for (row, line) in self.lines.drain(..).enumerate() {
                if row == self.row {
                    self.row = lines.len() + self.col / cols;
                    self.col %= cols;
                }
                match line.len() {
                    0 => lines.push(line),
                    _ => lines.extend(line.chunks(cols).map(<[char]>::to_vec)),
                }
            }
            for line in lines.drain(..lines.len() - rows) {
                self.history.push(line.into_iter().collect());
                self.row = self.row.saturating_sub(1);
            }
            self.lines = lines;
            self.rows = rows;
            self.cols = cols;
        }

        /// How large it is and where its cursor is, as it says it.
        fn says(&self) -> String {
            let (rows, cols, row, col) = (self.rows, self.cols, self.row + 1, self.col + 1);
            format!("\x1b[8;{rows};{cols}t\x1b[{row};{col}R")
        }

        /// Answers that, if `written` ends on the question.
        fn say_where(&self, shell: &mut Fixture, written: &[u8]) {
            if written.ends_with(super::super::resized::QUERY.as_bytes()) {
                shell.route_bytes(self.says().as_bytes());
            }
        }

        /// The history and then the screen, each row as its text.
        fn everything(&self) -> Vec<String> {
            let mut rows = self.history.clone();
            rows.extend(
                self.lines
                    .iter()
                    .map(|line| line.iter().collect::<String>()),
            );
            rows.iter().map(|row| row.trim_end().to_string()).collect()
        }
    }

    #[test]
    fn the_test_terminal_parses_one_stream_across_reads() {
        // A character and a CSI torn across two reads are read whole; a CSI
        // the next update's `ESC` cuts short is aborted, and that update is
        // read from its `ESC`; so is a lone `ESC` the next one follows.
        let mut terminal = Terminal::new(4, 20);
        let mut written = "\u{2503} A\u{1b}[2".as_bytes().to_vec();
        written.truncate(1);
        terminal.catch_up(&written);
        written = "\u{2503} A\u{1b}[2".as_bytes().to_vec();
        terminal.catch_up(&written);
        written.extend_from_slice(b";1HB\x1b[3");
        terminal.catch_up(&written);
        written.extend_from_slice(b"\x1b[3;1HC");
        terminal.catch_up(&written);
        // And a tear one byte past an `ESC`: the next update's `ESC` starts
        // the escape again rather than ending it.
        written.extend_from_slice(b"\x1b");
        terminal.catch_up(&written);
        written.extend_from_slice(b"\x1b[4;1HD");
        terminal.catch_up(&written);
        assert_eq!(
            terminal.everything(),
            ["\u{2503} A", "B", "C", "D"],
            "the reads were not parsed as one stream"
        );
        assert!(terminal.pending.is_empty(), "bytes left unparsed");
    }

    /// How many bytes at the end of `bytes` start a UTF-8 character they do
    /// not finish.
    fn unfinished_character(bytes: &[u8]) -> usize {
        for back in 1..=bytes.len().min(3) {
            let byte = bytes[bytes.len() - back];
            if byte & 0xc0 == 0x80 {
                continue;
            }
            let length = match byte {
                0xf0.. => 4,
                0xe0.. => 3,
                0xc0.. => 2,
                _ => 1,
            };
            return if length > back { back } else { 0 };
        }
        0
    }

    /// Asserts that `words` stand once each, in order, on rows of their own
    /// behind the card's rail, in the history and on the screen together,
    /// and on no other row.
    fn card_once(terminal: &Terminal, words: &[String], what: &str) {
        let rows = terminal.everything();
        let carrying: Vec<(usize, &String)> = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| words.iter().any(|word| row.contains(word.as_str())))
            .collect();
        let expected: Vec<String> = words
            .iter()
            .map(|word| format!("\u{2503} {word}"))
            .collect();
        let found: Vec<String> = carrying.iter().map(|(_, row)| (*row).clone()).collect();
        assert_eq!(
            found, expected,
            "{what}: the card's rows, history and screen: {rows:#?}"
        );
        let first = carrying[0].0;
        assert!(
            carrying
                .iter()
                .enumerate()
                .all(|(n, (at, _))| *at == first + n),
            "{what}: the card's rows are not one after another: {rows:#?}"
        );
    }

    /// A 40x120 session whose screen a turn's answer has filled, the frame
    /// that shows it landed, and `lines` pasted into the composer and shown.
    fn full_with_draft(lines: &[String]) -> (Fixture, Band, FrameFailures, FlakyScreen, Terminal) {
        let mut shell = shell_of(40, 120);
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let mut terminal = Terminal::new(40, 120);
        let now = Instant::now();
        shell.apply(UiEvent::Delta("FILLER\n\n".repeat(30)));
        shell.apply(UiEvent::TurnEnded { failure: None });
        shell.flush_paced();
        for _ in 0..2 {
            commit_frame(
                &mut shell,
                &mut band,
                &mut out,
                &mut failures,
                now,
                Reconciled,
            )
            .expect("a frame of the answer");
        }
        shell.route_bytes(format!("\x1b[200~{}\x1b[201~", lines.join("\n")).as_bytes());
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            now,
            Reconciled,
        )
        .expect("the frame that shows the draft");
        terminal.catch_up(&out.written);
        (shell, band, failures, out, terminal)
    }

    /// Frames until one writes nothing, each read by `terminal`.
    fn settle(
        shell: &mut Fixture,
        band: &mut Band,
        failures: &mut FrameFailures,
        out: &mut FlakyScreen,
        terminal: &mut Terminal,
    ) {
        for _ in 0..6 {
            let before = out.written.len();
            commit_frame(shell, band, out, failures, Instant::now(), Reconciled).expect("a frame");
            terminal.catch_up(&out.written);
            if out.written.len() == before {
                return;
            }
        }
    }

    /// Every `Reconciled` in `code` that is a value rather than a type, with
    /// its line ([`only_collect_facts_makes_a_reconciled`]). A type is behind
    /// a `<`, an `->`, a `&` that is itself a type's, or a `:` -- the last
    /// only in a fn's signature, a struct's definition, a `let` or a
    /// closure's parameters: anywhere else `name: Reconciled` is a struct
    /// literal's field, a value.
    fn reconciled_made(code: &str) -> Vec<(usize, String)> {
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let mut made = Vec::new();
        let (mut signature, mut definition) = (false, None::<usize>);
        for (n, line) in code.lines().enumerate() {
            let line = line.split("//").next().unwrap_or("");
            let indent = line.len() - line.trim_start().len();
            let trimmed = line.trim();
            if trimmed.contains("fn ") {
                signature = true;
            }
            if definition.is_none()
                && trimmed.ends_with('{')
                && trimmed
                    .split_whitespace()
                    .take_while(|token| *token != "{")
                    .any(|token| token == "struct")
            {
                definition = Some(indent);
            }
            let mut from = 0;
            while let Some(at) = line[from..].find("Reconciled").map(|at| at + from) {
                from = at + "Reconciled".len();
                let before = line[..at].trim_end();
                if (before.ends_with(word) && !before.ends_with("struct"))
                    || line[from..].starts_with(word)
                {
                    continue;
                }
                // A borrow is a type behind a `:`, a `<` or an `->`, and a
                // value anywhere else (`f(&Reconciled)`).
                let behind = before.strip_suffix('&').map_or(before, str::trim_end);
                // A `let`'s annotation is before its `=`; a closure's
                // parameters are between its first two bars.
                // A signature ends at its line's first `{`: past it is the
                // body, even on the line that opened it.
                let in_signature = signature && line.find('{').is_none_or(|open| at < open);
                let declared = in_signature
                    || definition.is_some()
                    || (trimmed.starts_with("let ") && !line[..at].contains('='))
                    || line[..at].matches('|').count() % 2 == 1;
                let typed = (behind.ends_with(':') && declared)
                    || behind.ends_with('<')
                    || behind.ends_with("->")
                    || (before == behind && before.ends_with("struct"));
                if !typed {
                    made.push((n + 1, trimmed.to_string()));
                }
            }
            if signature && (trimmed.contains('{') || trimmed.ends_with(';')) {
                signature = false;
            }
            if definition.is_some_and(|at| at == indent && trimmed == "}") {
                definition = None;
            }
        }
        made
    }

    #[test]
    fn only_collect_facts_makes_a_reconciled() {
        // The token's promise ([`Reconciled`]) holds only while nothing but
        // `collect_facts` makes one, and inside this module the compiler
        // cannot say so: a unit struct is a value anywhere it is in scope.
        // So this test does. Every `Reconciled` in the code ahead of these
        // tests is a type -- a parameter's, a return's, a borrow's, the
        // struct's own -- except `collect_facts`' one `Ok(Reconciled)`.
        let source = include_str!("event_loop.rs");
        let code = &source[..source.find("\nmod tests {").expect("the tests module")];
        let made = reconciled_made(code);
        assert!(
            made.len() == 1 && made[0].1 == "Ok(Reconciled)",
            "a Reconciled made outside collect_facts: {made:#?}"
        );
        // And the scan itself, on each shape: the types are not counted, and
        // every value is, a struct literal's field and a borrow among them.
        let shapes = "fn f(\n    token: Reconciled,\n    other: &Reconciled,\n) -> io::Result<Reconciled> {\n\
                      struct Holder {\n    token: Reconciled,\n}\n\
                      let kept: Reconciled = make();\n\
                      let each = |token: Reconciled| token;\n\
                      Holder {\n    token: Reconciled,\n};\n\
                      commit(&Reconciled);\n\
                      Ok(Reconciled)\n\
                      let held = Holder { token: Reconciled };\n\
                      let made = items.map(|_| Holder { token: Reconciled });\n\
                      fn make() -> Holder { Holder { token: Reconciled } }\n";
        let lines: Vec<usize> = reconciled_made(shapes).iter().map(|(n, _)| *n).collect();
        // Lines 11 (the literal's field), 13 (the borrow), 14 (`Ok`), and 15
        // and 16 (a literal's field after a `let`'s `=` and in a closure's
        // body), and 17 (a literal's field in a one-line fn's body).
        assert_eq!(
            lines,
            [11, 13, 14, 15, 16, 17],
            "the scan's shapes: {:#?}",
            reconciled_made(shapes)
        );
    }

    #[test]
    fn a_painted_preview_leaves_the_card_once_across_a_resize_before_the_card() {
        // The preview's frame has landed -- its row is on the screen -- and
        // the screen changes size before the frame that writes the card:
        // shorter, and narrower. The card is on the terminal once, every row
        // in order, and nothing of the preview is left beside it, in the
        // history or on the screen.
        //
        // These frames are `commit_frame`'s, one each, never the session's
        // tick, which writes the card's frame right after the preview's
        // ([`commit_tick`]): this is the window a write that fails leaves
        // open, for a one-row preview the band's repaint covers. A tall one
        // is `a_failed_write_and_a_shrink_before_the_retry_leave_only_what_
        // the_shrink_took`.
        for (rows, cols, what) in [(24, 120, "shorter"), (40, 100, "narrower")] {
            let words: Vec<String> = ["RESIZE-ONE", "RESIZE-TWO", "RESIZE-THREE"]
                .map(String::from)
                .to_vec();
            let (mut shell, mut band, mut failures, mut out, mut terminal) =
                full_with_draft(&words);
            shell.route_bytes(b"\r");
            assert!(
                shell.previewing(),
                "{what}: no preview, so this case proves nothing"
            );
            commit_frame(
                &mut shell,
                &mut band,
                &mut out,
                &mut failures,
                Instant::now(),
                Reconciled,
            )
            .expect("the preview's frame");
            terminal.catch_up(&out.written);
            assert!(
                terminal
                    .everything()
                    .iter()
                    .any(|row| row == "\u{2503} RESIZE-THREE")
                    && !terminal
                        .everything()
                        .iter()
                        .any(|row| row.contains("RESIZE-ONE")),
                "{what}: the preview is not what the screen shows: {:#?}",
                terminal.everything()
            );
            terminal.resize(rows, cols);
            adopt_resize(&mut shell, &mut band, || (rows, cols));
            settle(
                &mut shell,
                &mut band,
                &mut failures,
                &mut out,
                &mut terminal,
            );
            card_once(&terminal, &words, what);
        }
    }

    /// One tick's commit, as the session's loop makes it ([`commit_counted`]),
    /// each byte read by `terminal`.
    fn loop_tick(
        shell: &mut Fixture,
        band: &mut Band,
        failures: &mut FrameFailures,
        out: &mut FlakyScreen,
        terminal: &mut Terminal,
    ) {
        commit_counted(shell, band, out, failures, Instant::now(), Reconciled).expect("a tick");
        terminal.catch_up(&out.written);
    }

    /// A session, and the terminal its answer streams onto.
    struct Streamed {
        shell: Fixture,
        band: Band,
        failures: FrameFailures,
        out: FlakyScreen,
        terminal: Terminal,
        now: Instant,
    }

    impl Streamed {
        /// One whose turn has begun, on an empty screen.
        fn new(rows: u16, cols: u16) -> Self {
            let mut shell = shell_of(rows, cols);
            shell.document_landed(0);
            let mut streamed = Self {
                shell,
                band: Band::new(),
                failures: FrameFailures::default(),
                out: screen(),
                terminal: Terminal::new(rows, cols),
                now: Instant::now(),
            };
            streamed.shell.route_bytes(b"question\r");
            streamed.frame();
            streamed.shell.start_turn();
            streamed.frame();
            streamed
        }

        /// The next frame, all of it.
        fn frame(&mut self) {
            self.now += crate::tui::pacer::REVEAL_FRAME;
            self.shell.settle_band(self.now);
            settle(
                &mut self.shell,
                &mut self.band,
                &mut self.failures,
                &mut self.out,
                &mut self.terminal,
            );
        }

        /// `text`, `step` characters to a frame.
        fn stream(&mut self, text: &str, step: usize) {
            let characters: Vec<char> = text.chars().collect();
            for piece in characters.chunks(step) {
                self.shell.apply(UiEvent::Delta(piece.iter().collect()));
                self.frame();
            }
        }

        /// The rows of the screen, blank ones too.
        fn screen(&self) -> Vec<String> {
            let row = |line: &Vec<char>| line.iter().collect::<String>().trim_end().to_string();
            self.terminal.lines.iter().map(row).collect()
        }

        /// [`Self::screen`] without what the clock says: how many seconds the
        /// turn took, and the dot that blinks while it runs. To hold one
        /// session's to another's.
        fn still(&self) -> Vec<String> {
            let timeless = |row: String| {
                let row = match row.strip_prefix("\u{2022} ") {
                    Some(said) => format!("  {said}"),
                    None => row,
                };
                let Some(at) = row.find("s (\u{2191}") else {
                    return row;
                };
                let head = row[..at].trim_end_matches(|c: char| c.is_ascii_digit());
                format!("{head}0{}", &row[at..])
            };
            self.screen().into_iter().map(timeless).collect()
        }

        /// Everything the user can scroll back to and the screen, down to the
        /// turn's summary.
        fn kept(&self) -> Vec<String> {
            let mut rows: Vec<String> = self
                .terminal
                .history
                .iter()
                .map(|row| row.trim_end().to_string())
                .chain(self.screen())
                .collect();
            let summary = rows.iter().position(|row| row.contains('\u{2193}'));
            rows.truncate(summary.expect("the turn's summary"));
            rows
        }
    }

    const STREAMED: &str = "An opening line with **bold words that go on past the end of a row \
        and close** after it, and a [link](https://example.com/a/long/address) in it.\n\n\
        ## A heading\n\n1. first `item of code`\n2. second *item* with more words than a row \
        has room for, so it wraps\n\n- a bullet\n  - and one inside it\n\n\
        | Name | Value |\n| --- | --- |\n| one | **two** |\n\n```rust\nlet a = 1;\nlet b = 2;\n\
        ```\n\n> a quoted **line** that is long enough to wrap onto a second row\n\n\
        Use `a | b` for or.\nAnd \u{65e5}\u{672c}\u{8a9e}\u{306e}**\u{592a}\u{5b57}**\u{3067}\u{3059}.\n\n---\n\nThe end, \
        without a break after it";

    #[test]
    fn what_a_stream_leaves_is_what_the_whole_answer_writes() {
        // Every row that left the top of the screen, and every one still on
        // it: a row that was still changing when it scrolled away, or stayed
        // behind when its line was written, would be here twice. On a screen
        // with room for the answer, on one it scrolls off, and on one a
        // single line of it fills.
        for (rows, cols) in [(60, 60), (16, 40), (10, 24)] {
            let mut whole = Streamed::new(rows, cols);
            whole.stream(STREAMED, usize::MAX);
            whole.shell.apply(UiEvent::TurnEnded { failure: None });
            whole.frame();
            for step in [1, 3, 11] {
                let mut streamed = Streamed::new(rows, cols);
                streamed.stream(STREAMED, step);
                streamed.shell.apply(UiEvent::TurnEnded { failure: None });
                streamed.frame();
                assert_eq!(
                    streamed.kept(),
                    whole.kept(),
                    "{step} characters a frame on {rows}x{cols}"
                );
            }
        }
    }

    #[test]
    fn a_blank_row_stands_under_the_card_when_the_answer_waits_for_its_table() {
        // `fulltranscript-response-split`, `table`: the paragraph before the
        // table is whole in the first piece and the table is not. On a screen
        // with room, and on one the document fills.
        for before in [1, 60] {
            let mut streamed = Streamed::new(24, 80);
            for line in 0..before {
                streamed.stream(&format!("line {line}\n\n"), usize::MAX);
            }
            streamed.shell.apply(UiEvent::TurnEnded { failure: None });
            streamed.frame();
            streamed.shell.route_bytes(b"the table\r");
            streamed.frame();
            streamed.shell.start_turn();
            streamed.frame();
            let head = "| name | size |\n|---|---|\n| alpha | 1 |\n";
            streamed.stream(&format!("Before the table.\n\n{head}"), usize::MAX);
            streamed.stream("| beta | 2 |\n", usize::MAX);
            streamed.stream("\nAfter the table.\n", usize::MAX);
            streamed.shell.apply(UiEvent::TurnEnded { failure: None });
            streamed.frame();
            let screen = streamed.screen();
            let card = screen.iter().position(|row| row.ends_with("the table"));
            let card = card.expect("the card");
            assert_eq!(
                screen[card + 1..card + 4],
                ["", "  Before the table.", ""],
                "after {before} lines: {screen:#?}"
            );
        }
    }

    #[test]
    fn a_stream_never_moves_the_composer_up_nor_shows_a_mark() {
        // What a reader would see as a flicker: a row that comes and goes
        // while its mark decides what it is, or a mark shown until its partner
        // takes it away.
        for (rows, cols) in [(60, 60), (16, 40), (10, 24)] {
            let mut streamed = Streamed::new(rows, cols);
            let mut composer = 0;
            for (at, character) in STREAMED.char_indices() {
                streamed.stream(&character.to_string(), 1);
                let screen = streamed.screen();
                let now = screen.iter().rposition(|row| row.starts_with('\u{2503}'));
                let now = now.expect("the composer");
                let so_far = &STREAMED[..at + character.len_utf8()];
                assert!(now >= composer, "{so_far:?} moved it up: {screen:#?}");
                composer = now;
                let shown = screen[..now].join("\n");
                for mark in ["**", "`", "](", "##"] {
                    assert!(!shown.contains(mark), "{so_far:?} shows {screen:#?}");
                }
            }
        }
    }

    #[test]
    fn a_theme_picked_while_a_line_is_unfinished_repaints_that_line_too() {
        let mut streamed = Streamed::new(24, 80);
        streamed.stream("Run `zig build` and", 3);
        let ink_of = |streamed: &mut Streamed, name: &str| {
            let from = streamed.out.written.len();
            let line = format!("/theme {name}\r");
            streamed.shell.route_bytes(line.as_bytes());
            streamed.frame();
            let written = String::from_utf8_lossy(&streamed.out.written[from..]).into_owned();
            let at = written.find("zig build").expect("the line");
            let ink = written[..at].rfind("\u{1b}[38;").expect("a colour");
            written[ink..at].to_string()
        };
        assert_eq!(ink_of(&mut streamed, "geist"), "\u{1b}[38;2;161;161;161m");
        // And the rest of it goes on in that theme, then back in fx's own.
        streamed.stream(" then `zig test`", 3);
        assert!(streamed.screen().join("\n").contains("zig test"));
        assert_eq!(ink_of(&mut streamed, "fx"), "\u{1b}[38;5;255m");
    }

    #[test]
    fn a_notice_behind_a_paragraph_leaves_one_blank_row_on_each_side() {
        // Of one that ends inside a frame, after the answer's first line is
        // the document's with the break behind it still held.
        let mut streamed = Streamed::new(24, 80);
        streamed.stream("so\n\n", usize::MAX);
        streamed
            .shell
            .apply(UiEvent::Delta("the first half\n\n".to_string()));
        streamed
            .shell
            .apply(UiEvent::Notice(super::super::notice::Notice::warning(
                "tool",
                "read_file ok",
            )));
        streamed.stream("and the second\n\n", usize::MAX);
        let screen = streamed.screen();
        let from = screen.iter().position(|row| row == "  so").expect("so");
        assert_eq!(
            screen[from - 1..from + 8],
            [
                "",
                "  so",
                "",
                "  the first half",
                "",
                "! tool: read_file ok",
                "",
                "  and the second",
                "",
            ],
            "{screen:#?}"
        );
    }

    #[test]
    fn a_count_that_moved_with_text_waiting_for_its_frame_waits_with_it() {
        let mut streamed = Streamed::new(24, 80);
        streamed.stream("some words of an answer ", 5);
        streamed.out.written.clear();
        streamed.terminal.fed = 0;
        streamed
            .shell
            .apply(UiEvent::Delta("and many more of them, which count ".into()));
        streamed.shell.settle_band(streamed.now + TICK);
        commit_frame(
            &mut streamed.shell,
            &mut streamed.band,
            &mut streamed.out,
            &mut streamed.failures,
            streamed.now + TICK,
            Reconciled,
        )
        .expect("a tick");
        assert!(
            streamed.out.written.is_empty(),
            "a frame for the count alone: {:?}",
            String::from_utf8_lossy(&streamed.out.written)
        );
        streamed.frame();
        assert!(!streamed.out.written.is_empty());
    }

    #[test]
    fn an_answer_cut_inside_a_line_goes_whole_and_the_next_one_takes_its_place() {
        for half in ["Only **half a li", "Whole line.\n\nThen **half a li"] {
            let mut streamed = Streamed::new(24, 80);
            streamed.stream(half, 4);
            let drawn = streamed.screen();
            let last = "half a li";
            let at = |rows: &[String]| rows.iter().position(|row| row.ends_with(last));
            assert!(at(&drawn).is_some(), "{drawn:#?}");
            streamed
                .shell
                .apply(UiEvent::Output(crate::agent::tokens::Progress::Settled(9)));
            streamed.shell.apply(UiEvent::Retrying {
                cause: "Connection lost".to_string(),
                attempt: 2,
                wants_model: false,
                delay: Duration::from_secs(1),
            });
            streamed.frame();
            // It stays where it was, as it was drawn, while the turn waits.
            let waiting = streamed.screen();
            assert_eq!(at(&waiting), at(&drawn), "{waiting:#?}");
            assert!(!waiting.iter().any(|row| row.contains("**")));
            streamed.shell.apply(UiEvent::Restarted);
            streamed.stream("The WHOLE answer", 4);
            streamed.shell.apply(UiEvent::TurnEnded { failure: None });
            streamed.frame();
            let kept = streamed.kept();
            let card = kept.iter().position(|row| row.contains("question"));
            let card = card.expect("the card");
            assert_eq!(
                kept[card + 1..],
                ["", "  The WHOLE answer", ""],
                "{half:?}: {kept:#?}"
            );
        }
    }

    #[test]
    fn a_blank_row_stands_between_an_unfinished_answer_and_the_turns_row_at_every_step() {
        // A row that came and went with the end of each line would move the
        // composer up and down under the reader.
        let mut streamed = Streamed::new(24, 80);
        let mut last = 0;
        for piece in [
            "On", "e.", "\n", "\n", "- ", "a", " b\n", "- c", "\n\n", "T",
        ] {
            streamed.stream(piece, 9);
            let screen = streamed.screen();
            let turn = screen.iter().position(|row| row.contains("Generating"));
            let turn = turn.unwrap_or_else(|| panic!("no turn's row: {screen:#?}"));
            assert_eq!(screen[turn - 1], "", "after {piece:?}: {screen:#?}");
            assert_ne!(screen[turn - 2], "", "after {piece:?}: {screen:#?}");
            assert!(turn >= last, "{piece:?} moved it up: {screen:#?}");
            last = turn;
        }
    }

    #[test]
    fn a_stop_keeps_the_line_as_it_was_drawn() {
        let mut streamed = Streamed::new(24, 80);
        streamed.stream("One.\n\nStop **here mi", 4);
        streamed.shell.route_bytes(b"\x03");
        streamed.frame();
        let screen = streamed.screen();
        let at = screen.iter().position(|row| row == "  Stop here mi");
        let at = at.unwrap_or_else(|| panic!("the line went: {screen:#?}"));
        assert!(screen[at + 2].contains("Cancelled"), "{screen:#?}");
    }

    /// What is on the screen while its size changes.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Over {
        Nothing,
        /// An answer that has stopped inside a line.
        Stream,
        Menu,
        Question,
        Approval,
    }

    /// A session on a screen of this size with everything a document is made
    /// of in it, and `over`.
    fn with_a_document(rows: u16, cols: u16, over: Over) -> Streamed {
        let mut it = Streamed::new(rows, cols);
        it.stream(STREAMED, usize::MAX);
        for id in ["1", "2"] {
            it.shell.apply(UiEvent::ToolStart {
                call_id: id.to_string(),
                tool: "terminal".to_string(),
                shown: crate::tools::terminal::TERMINAL.shown(&serde_json::json!({
                    "action": "exec",
                    "command": format!("printf '{}' | wc -c", id.repeat(70)),
                })),
            });
            it.shell.apply(UiEvent::ToolResult {
                call_id: id.to_string(),
                tool: "terminal".to_string(),
                ok: id == "1",
                detail: String::new(),
                outcome: crate::tools::Outcome::Exited(i32::from(id != "1")),
                changes: None,
                file: None,
            });
        }
        it.frame();
        it.stream(
            "\n\nAnd what it comes to, in more words than one row of a narrow screen has \
                   room for.\n\n",
            5,
        );
        match over {
            Over::Stream => it.stream("It goes on, and has not come to the end of this line", 5),
            Over::Question => {
                it.shell
                    .apply(UiEvent::Question(super::super::question::QuestionRequest {
                        id: super::super::question::QuestionId(1),
                        entries: vec![crate::tools::question::QuestionEntry {
                            question: "Which of the two is it to be, the first or the second one?"
                                .to_string(),
                            options: ["The first", "The second"]
                                .map(|label| crate::tools::question::QuestionOption {
                                    label: label.to_string(),
                                    description: None,
                                })
                                .to_vec(),
                        }],
                    }))
            }
            Over::Approval => it.shell.apply(asked_inline()),
            Over::Nothing | Over::Menu => {
                it.shell.apply(UiEvent::TurnEnded { failure: None });
                if over == Over::Menu {
                    it.shell.route_bytes(b"/");
                }
            }
        }
        for _ in 0..3 {
            it.frame();
        }
        it
    }

    impl Streamed {
        /// Its window becomes this one. The terminal says where its cursor is
        /// when it is asked.
        fn resize(&mut self, rows: u16, cols: u16) {
            self.terminal.resize(rows, cols);
            self.is_told(rows, cols);
        }

        /// The session's half of [`Self::resize`].
        fn is_told(&mut self, rows: u16, cols: u16) {
            adopt_resize(&mut self.shell, &mut self.band, || (rows, cols));
            self.answer();
            self.answer();
        }

        fn answer(&mut self) {
            let asked = self.out.written.len();
            self.frame();
            if self.out.written.len() > asked {
                self.terminal.say_where(&mut self.shell, &self.out.written);
            }
        }
    }

    #[test]
    fn a_screen_of_another_size_holds_what_one_of_that_size_from_the_start_does() {
        // Every row: none that was painted for the old width, and none short of
        // what a document laid out for this one shows.
        for over in [
            Over::Nothing,
            Over::Stream,
            Over::Menu,
            Over::Question,
            Over::Approval,
        ] {
            for (rows, cols) in [(24, 50), (24, 120), (14, 80), (45, 80), (16, 44), (60, 130)] {
                let wanted = with_a_document(rows, cols, over).still();
                for says in [true, false] {
                    let sized = |sizes: &[(u16, u16)]| {
                        let mut it = with_a_document(24, 80, over);
                        it.shell.says_cursor = says;
                        for (rows, cols) in sizes {
                            it.resize(*rows, *cols);
                        }
                        it.still()
                    };
                    assert_eq!(
                        sized(&[(rows, cols)]),
                        wanted,
                        "{over:?} {rows}x{cols}, {says}"
                    );
                    // And back: what the smaller screen had is not all it has.
                    assert_eq!(
                        sized(&[(rows, cols), (24, 80)]),
                        with_a_document(24, 80, over).still(),
                        "{over:?} back from {rows}x{cols}, {says}"
                    );
                }
            }
        }
    }

    /// `count` numbered paragraphs, each of two rows at eighty columns.
    fn numbered(count: usize) -> String {
        (1..=count)
            .map(|n| format!("L{n:02} {}\n\n", "of the words of this line ".repeat(4)))
            .collect()
    }

    /// The numbers of the paragraphs that are not on `terminal` or over it, and
    /// of the ones that are there more than once.
    fn lost_and_twice(terminal: &Terminal, count: usize) -> (Vec<usize>, Vec<usize>) {
        let all = terminal.everything();
        let times = |n: usize| {
            let head = format!("  L{n:02} ");
            all.iter().filter(|row| row.starts_with(&head)).count()
        };
        (
            (1..=count).filter(|n| times(*n) == 0).collect(),
            (1..=count).filter(|n| times(*n) > 1).collect(),
        )
    }

    #[test]
    fn no_size_a_window_goes_through_loses_a_line_of_the_document() {
        let down_and_up: Vec<(u16, u16)> = (14..24).rev().chain(15..=24).map(|r| (r, 80)).collect();
        for (what, sizes) in [
            ("a row at a time", down_and_up),
            ("shorter", vec![(12, 80), (24, 80), (18, 80)]),
            ("taller", vec![(40, 80), (24, 80), (50, 80), (24, 80)]),
            ("narrower", vec![(24, 60), (24, 40), (24, 80)]),
            ("wider", vec![(24, 120), (24, 80), (30, 100)]),
        ] {
            for says in [true, false] {
                let mut it = Streamed::new(24, 80);
                it.shell.says_cursor = says;
                it.stream(&numbered(20), usize::MAX);
                it.shell.apply(UiEvent::TurnEnded { failure: None });
                it.frame();
                for (rows, cols) in &sizes {
                    it.resize(*rows, *cols);
                    let (lost, twice) = lost_and_twice(&it.terminal, 20);
                    assert_eq!(lost, [0; 0], "{what}, {rows}x{cols}, {says}");
                    // A height moves whole rows, and a terminal that says where
                    // its cursor is says how many.
                    if says && *cols == 80 && !what.ends_with("er") {
                        assert_eq!(twice, [0; 0], "{what}, {rows}x{cols}");
                    }
                }
            }
        }
    }

    #[test]
    fn what_a_taller_window_gives_back_from_before_the_session_goes_back() {
        // Rows the shell printed before xfx ran are in the scrollback, and a
        // window that grows shows them over the document. They are not the
        // document's to write over.
        for says in [true, false] {
            let mut it = Streamed::new(14, 80);
            it.shell.says_cursor = says;
            it.terminal
                .history
                .extend((0..30).map(|n| format!("shell {n}")));
            it.stream("A short answer.", usize::MAX);
            it.shell.apply(UiEvent::TurnEnded { failure: None });
            it.frame();
            for rows in [30, 14, 20] {
                it.resize(rows, 80);
                let all = it.terminal.everything();
                for n in 0..30 {
                    let row = format!("shell {n}");
                    assert_eq!(
                        all.iter().filter(|r| **r == row).count(),
                        1,
                        "{row}, {says}"
                    );
                }
                assert!(
                    it.screen().iter().all(|row| !row.starts_with("shell")),
                    "{rows}, {says}: {:#?}",
                    it.screen()
                );
            }
        }
    }

    #[test]
    fn a_window_that_went_to_another_size_and_back_is_written_again() {
        // The signal is all there is to say so: its size is the one it was.
        let mut it = Streamed::new(24, 80);
        it.shell.says_cursor = true;
        it.stream(&numbered(20), usize::MAX);
        it.shell.apply(UiEvent::TurnEnded { failure: None });
        it.frame();
        let before = it.screen();
        it.terminal.resize(12, 80);
        it.terminal.resize(24, 80);
        assert_ne!(it.screen(), before, "the terminal moved nothing");
        adopt_resize(&mut it.shell, &mut it.band, || (24, 80));
        it.answer();
        it.frame();
        assert_eq!(it.screen(), before);
        assert_eq!(lost_and_twice(&it.terminal, 20), (vec![], vec![]));

        // And one that never left, a font that changed, costs the question.
        let quiet = it.out.written.len();
        adopt_resize(&mut it.shell, &mut it.band, || (24, 80));
        it.answer();
        it.frame();
        assert_eq!(it.out.written[quiet..], *b"\x1b[18t\x1b[6n");
    }

    #[test]
    fn a_size_the_terminal_has_left_already_is_not_written_for() {
        // tmux takes a second size at once and says so a quarter of a second
        // later: the session is told of the first with the screen on the next.
        for (rows, cols) in [(14, 80), (20, 80), (30, 80), (24, 60)] {
            let mut it = Streamed::new(24, 80);
            it.shell.says_cursor = true;
            it.stream(&numbered(20), usize::MAX);
            it.shell.apply(UiEvent::TurnEnded { failure: None });
            it.frame();
            let before = it.screen();
            it.terminal.resize(rows, cols);
            it.terminal.resize(24, 80);
            let quiet = it.out.written.len();
            it.is_told(rows, cols);
            assert_eq!(
                it.out.written[quiet..],
                *b"\x1b[18t\x1b[6n",
                "{rows}x{cols}"
            );
            it.is_told(24, 80);
            assert_eq!(it.screen(), before, "{rows}x{cols}");
            let (lost, _) = lost_and_twice(&it.terminal, 20);
            assert_eq!(lost, [0; 0], "{rows}x{cols}");
        }
        // And one it goes to after it has answered, with the rows for the
        // other on their way.
        for ((rows, cols), then) in [
            ((14, 80), (24, 80)),
            ((18, 80), (30, 80)),
            ((30, 80), (18, 80)),
            ((24, 60), (24, 80)),
            ((24, 100), (20, 70)),
        ] {
            let mut it = Streamed::new(24, 80);
            it.shell.says_cursor = true;
            it.stream(&numbered(20), usize::MAX);
            it.shell.apply(UiEvent::TurnEnded { failure: None });
            it.frame();
            it.terminal.resize(rows, cols);
            adopt_resize(&mut it.shell, &mut it.band, || (rows, cols));
            it.answer();
            it.terminal.resize(then.0, then.1);
            it.answer();
            it.is_told(then.0, then.1);
            let (lost, _) = lost_and_twice(&it.terminal, 20);
            assert_eq!(lost, [0; 0], "{rows}x{cols} and then {then:?}");
        }
        // One that is never told of it is held no longer than a while.
        let mut it = Streamed::new(24, 80);
        it.shell.says_cursor = true;
        it.stream(&numbered(20), usize::MAX);
        it.terminal.resize(30, 80);
        it.is_told(20, 80);
        let quiet = it.out.written.len();
        it.now += Duration::from_secs(3600);
        it.frame();
        assert!(it.out.written.len() > quiet + 100);
    }

    #[test]
    fn a_first_paragraph_that_comes_whole_leaves_the_blank_row_over_it() {
        // On a screen the document fills: under a prompt, and under a group of
        // calls.
        for calls in [false, true] {
            let mut it = Streamed::new(24, 80);
            it.stream(&numbered(20), usize::MAX);
            it.shell.apply(UiEvent::TurnEnded { failure: None });
            it.frame();
            it.shell.route_bytes(b"next\r");
            it.frame();
            it.shell.start_turn();
            it.frame();
            if calls {
                it.shell.apply(UiEvent::ToolStart {
                    call_id: "1".to_string(),
                    tool: "read_file".to_string(),
                    shown: crate::tools::read::READ_FILE
                        .shown(&serde_json::json!({ "path": "a.txt" })),
                });
                it.frame();
                it.shell.apply(UiEvent::ToolResult {
                    call_id: "1".to_string(),
                    tool: "read_file".to_string(),
                    ok: true,
                    detail: String::new(),
                    outcome: crate::tools::Outcome::Finished,
                    changes: None,
                    file: None,
                });
                it.frame();
            }
            it.shell.apply(UiEvent::Delta("Whole.\n\n".to_string()));
            it.frame();
            it.frame();
            let screen = it.screen();
            let at = screen.iter().position(|row| row == "  Whole.").expect("it");
            assert_eq!(screen[at - 1], "", "{calls}: {screen:#?}");
            assert_ne!(screen[at - 2], "", "{calls}: {screen:#?}");
            assert_eq!(
                lost_and_twice(&it.terminal, 20),
                (vec![], vec![]),
                "{calls}"
            );
        }
    }

    #[test]
    fn a_late_answer_is_not_taken_for_a_later_questions() {
        // The one to the question behind the rows, withheld until after the next
        // size: before that one's question, before its answer, once that has
        // been waited for in vain, and once another size has come after it.
        let turn = |rows, cols| {
            let mut it = Streamed::new(rows, cols);
            it.shell.says_cursor = true;
            it.stream(&numbered(20), usize::MAX);
            it.shell.apply(UiEvent::TurnEnded { failure: None });
            it.frame();
            it
        };
        let asks = |it: &Streamed, from: usize| {
            let query = super::super::resized::QUERY.as_bytes();
            it.out.written[from..].ends_with(query)
        };
        #[derive(Debug, Clone, Copy, PartialEq)]
        enum Comes {
            BeforeTheQuestion,
            BeforeTheAnswer,
            AfterTheWait,
            AfterTheNextSize,
        }
        for comes in [
            Comes::BeforeTheQuestion,
            Comes::BeforeTheAnswer,
            Comes::AfterTheWait,
            Comes::AfterTheNextSize,
        ] {
            // And whether the rows met another size, which that answer says.
            for met in [(18, 80), (24, 80)] {
                let what = format!("{comes:?}, met {met:?}");
                let whole = |it: &Streamed, rows, cols, step: &str| {
                    assert_eq!(it.still(), turn(rows, cols).still(), "{what}: {step}");
                    let (lost, _) = lost_and_twice(&it.terminal, 20);
                    assert_eq!(lost, [0; 0], "{what}: {step}");
                };
                let mut it = turn(24, 80);
                it.terminal.resize(18, 80);
                adopt_resize(&mut it.shell, &mut it.band, || (18, 80));
                it.answer();
                it.terminal.resize(met.0, met.1);
                it.frame();
                let from = it.out.written.len();
                assert!(asks(&it, 0), "{what}: not asked behind the rows");
                let late = it.terminal.says();
                let deliver = |it: &mut Streamed, late: &str| {
                    it.shell.route_bytes(late.as_bytes());
                };

                it.terminal.resize(30, 80);
                adopt_resize(&mut it.shell, &mut it.band, || (30, 80));
                if comes == Comes::BeforeTheQuestion {
                    deliver(&mut it, &late);
                }
                it.frame();
                assert!(asks(&it, from), "{what}: not asked of the next size");
                let next = it.terminal.says();
                match comes {
                    Comes::BeforeTheQuestion => deliver(&mut it, &next),
                    Comes::BeforeTheAnswer => {
                        deliver(&mut it, &late);
                        deliver(&mut it, &next);
                    }
                    Comes::AfterTheWait | Comes::AfterTheNextSize => {
                        it.now += Duration::from_secs(3600);
                    }
                }
                it.answer();
                whole(&it, 30, 80, "the next size");
                if comes == Comes::AfterTheNextSize {
                    it.terminal.resize(20, 80);
                    adopt_resize(&mut it.shell, &mut it.band, || (20, 80));
                    deliver(&mut it, &late);
                    it.answer();
                    deliver(&mut it, &next);
                    it.answer();
                    it.answer();
                    whole(&it, 20, 80, "a size before the late ones");
                } else if comes == Comes::AfterTheWait {
                    deliver(&mut it, &late);
                    deliver(&mut it, &next);
                    it.frame();
                    whole(&it, 30, 80, "the late ones");
                }

                // And from then on it is asked as ever, before and behind.
                let from = it.out.written.len();
                it.terminal.resize(26, 80);
                adopt_resize(&mut it.shell, &mut it.band, || (26, 80));
                it.answer();
                assert!(asks(&it, from), "{what}: not asked again");
                let from = it.out.written.len();
                it.answer();
                assert!(asks(&it, from), "{what}: not asked behind the rows again");
                whole(&it, 26, 80, "the last size");
            }
        }
    }

    #[test]
    fn a_late_answer_does_not_take_a_size_that_is_still_owed_to_the_screen() {
        // The size changes while the full transcript has the other buffer, and
        // the answer to an earlier question comes before it is given back.
        let turn = |rows, cols| {
            let mut it = Streamed::new(rows, cols);
            it.shell.says_cursor = true;
            it.stream(&numbered(20), usize::MAX);
            it.shell.apply(UiEvent::TurnEnded { failure: None });
            it.frame();
            it
        };
        let mut it = turn(24, 80);
        it.terminal.resize(20, 80);
        adopt_resize(&mut it.shell, &mut it.band, || (20, 80));
        it.frame();
        let late = it.terminal.says();
        it.now += Duration::from_secs(3600);
        it.frame();
        it.shell.route_bytes(b"\x0f");
        it.frame();
        assert!(it.band.on_alternate(), "no other buffer, no case");
        it.terminal.resize(24, 60);
        adopt_resize(&mut it.shell, &mut it.band, || (24, 60));
        it.shell.route_bytes(late.as_bytes());
        it.frame();
        it.shell.route_bytes(b"\x0f");
        it.answer();
        it.answer();
        it.answer();
        assert!(!it.band.on_alternate(), "the buffer was not given back");
        assert_eq!(it.still(), turn(24, 60).still());
        assert_eq!(lost_and_twice(&it.terminal, 20).0, [0; 0]);
    }

    #[test]
    fn an_answer_that_never_comes_holds_the_screen_no_longer_than_its_time() {
        let mut it = Streamed::new(24, 80);
        it.shell.says_cursor = true;
        it.frame();
        it.terminal.resize(30, 60);
        adopt_resize(&mut it.shell, &mut it.band, || (30, 60));
        let asked = it.out.written.len();
        it.frame();
        assert_eq!(
            it.out.written[asked..],
            *b"\x1b[18t\x1b[6n",
            "written blind"
        );
        // The question was written on the process's own clock.
        it.now += Duration::from_secs(3600);
        it.frame();
        assert!(it.out.written.len() > asked + 100, "nothing after the wait");
        assert_eq!(it.screen()[29], "", "{:#?}", it.screen());
        // It is not asked again until it has answered.
        let quiet = it.out.written.len();
        it.resize(24, 80);
        assert!(!it.out.written[quiet..].ends_with(b"\x1b[6n"));
        it.shell.route_bytes(b"\x1b[3;3R");
        let quiet = it.out.written.len();
        it.terminal.resize(30, 60);
        adopt_resize(&mut it.shell, &mut it.band, || (30, 60));
        it.frame();
        assert_eq!(it.out.written[quiet..], *b"\x1b[18t\x1b[6n");
    }

    #[test]
    fn a_screen_resized_inside_a_line_gets_the_line_once() {
        for (rows, cols) in [(12, 80), (24, 40), (30, 100)] {
            let mut streamed = Streamed::new(24, 80);
            streamed.stream(STREAMED, 9);
            streamed.stream("\n\nThe last line, half of it", 9);
            streamed.terminal.resize(rows, cols);
            streamed.shell.render.mark_resize(streamed.now);
            streamed.now += Duration::from_secs(1);
            let now = streamed.now;
            resolve_resize(&mut streamed.shell, &mut streamed.band, now, || {
                (rows, cols)
            });
            streamed.frame();
            streamed.stream(" and then the rest", 9);
            streamed.shell.apply(UiEvent::TurnEnded { failure: None });
            streamed.frame();
            let kept = streamed.kept();
            let whole = "The last line, half of it and then the rest";
            let joined = kept
                .join(" ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            assert_eq!(
                joined.matches("The last line").count(),
                1,
                "{rows}x{cols}: {kept:#?}"
            );
            assert!(joined.contains(whole), "{rows}x{cols}: {kept:#?}");
        }
    }

    #[test]
    fn the_tick_that_shows_a_preview_writes_the_card_in_the_next_frame() {
        // fx adopts the card once its preview's frame has committed, and its
        // next frame writes it (`noteCommittedFrame`,
        // `src/core/app/input_submit_runtime.zig:289-307@481104fd`). xfx
        // writes both in one tick, with no read and no resize between them:
        // the preview's frame and then the card's -- two updates, the
        // preview the first.
        let words: Vec<String> = ["TICK-ONE", "TICK-TWO", "TICK-THREE"]
            .map(String::from)
            .to_vec();
        let (mut shell, mut band, mut failures, mut out, mut terminal) = full_with_draft(&words);
        out.written.clear();
        terminal.fed = 0;
        shell.route_bytes(b"\r");
        loop_tick(
            &mut shell,
            &mut band,
            &mut failures,
            &mut out,
            &mut terminal,
        );
        let written = String::from_utf8_lossy(&out.written).into_owned();
        let updates: Vec<&str> = written.split("\u{1b}[?2026h").skip(1).collect();
        assert!(updates.len() >= 2, "the tick wrote one update: {written:?}");
        assert!(
            updates[0].contains("TICK-THREE") && !updates[0].contains("TICK-ONE"),
            "the tick's first update is not the preview: {:?}",
            updates[0]
        );
        assert!(
            updates[1..]
                .iter()
                .any(|update| update.contains("TICK-ONE")),
            "the tick did not write the card after its preview: {written:?}"
        );
        assert!(
            !shell.owes_document(),
            "the card is still owed after the tick"
        );
    }

    #[test]
    fn a_tall_preview_leaves_the_card_once_across_a_resize_after_its_tick() {
        // A first prompt of 60 lines under two rows of document: the
        // preview is 32 rows, most of the screen. The screen shrinks after
        // the tick that showed it: what the terminal moves into its history
        // and what the card's frame writes leave the card there once, in
        // order, and no row of the preview beside it.
        for (rows, cols) in [(24, 120), (30, 120), (40, 100)] {
            let words: Vec<String> = (1..=60)
                .map(|n| format!("TALL-PREVIEW-ROW-{n:02}"))
                .collect();
            let mut shell = shell_of(40, 120);
            shell.with_document_rows(2);
            let mut band = Band::new();
            let mut failures = FrameFailures::default();
            let mut out = screen();
            let mut terminal = Terminal::new(40, 120);
            loop_tick(
                &mut shell,
                &mut band,
                &mut failures,
                &mut out,
                &mut terminal,
            );
            shell.route_bytes(format!("\x1b[200~{}\x1b[201~", words.join("\n")).as_bytes());
            loop_tick(
                &mut shell,
                &mut band,
                &mut failures,
                &mut out,
                &mut terminal,
            );
            shell.route_bytes(b"\r");
            assert!(
                shell.previewing(),
                "{rows}x{cols}: no preview, so this case proves nothing"
            );
            loop_tick(
                &mut shell,
                &mut band,
                &mut failures,
                &mut out,
                &mut terminal,
            );
            shell.says_cursor = true;
            terminal.resize(rows, cols);
            adopt_resize(&mut shell, &mut band, || (rows, cols));
            for _ in 0..4 {
                loop_tick(
                    &mut shell,
                    &mut band,
                    &mut failures,
                    &mut out,
                    &mut terminal,
                );
                terminal.say_where(&mut shell, &out.written);
            }
            card_once(&terminal, &words, &format!("{rows}x{cols}"));
        }
    }

    /// What one write of a scripted terminal does.
    #[derive(Clone, Copy)]
    enum Step {
        Take,
        Refuse,
        /// Takes this many bytes, then fails: the update lands torn.
        Tear(usize),
        /// Takes half the update, then fails.
        Half,
    }

    /// A terminal that does what `script` says to its writes, one update
    /// after another, and takes everything once the script is spent.
    struct Scripted {
        script: Vec<Step>,
        update: usize,
        torn: bool,
        written: Vec<u8>,
        /// What each write took, the script's steps and the writes after.
        took: Vec<usize>,
    }

    impl RawWrite for Scripted {
        fn write_once(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if std::mem::take(&mut self.torn) {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "torn"));
            }
            let step = self.script.get(self.update).copied().unwrap_or(Step::Take);
            self.update += 1;
            match step {
                Step::Take => {
                    self.written.extend_from_slice(bytes);
                    self.took.push(bytes.len());
                    Ok(bytes.len())
                }
                Step::Refuse => {
                    self.took.push(0);
                    Err(io::Error::new(io::ErrorKind::BrokenPipe, "not now"))
                }
                Step::Tear(_) | Step::Half => {
                    let taken = match step {
                        Step::Tear(taken) => taken,
                        _ => bytes.len() / 2,
                    };
                    let taken = taken.min(bytes.len().saturating_sub(1)).max(1);
                    self.written.extend_from_slice(&bytes[..taken]);
                    self.took.push(taken);
                    self.torn = true;
                    Ok(taken)
                }
            }
        }
    }

    impl Sink for Scripted {
        fn emit(&mut self, bytes: &[u8]) -> Result<(), Emit> {
            emit_counted(self, bytes)
        }
    }

    #[test]
    fn a_refused_or_torn_write_at_the_preview_or_the_card_still_leaves_the_card_once() {
        // The tick's two updates -- the preview's frame and the card's -- each
        // refused or torn: whatever the terminal took, the ticks after it put
        // the card there once, in order, with nothing of the preview beside
        // it. (With no resize between: that is
        // `a_failed_write_and_a_shrink_before_the_retry_leave_only_what_the_
        // shrink_took`.)
        for (script, what) in [
            (vec![Step::Refuse], "the preview's frame refused"),
            (vec![Step::Take, Step::Refuse], "the card's frame refused"),
            (
                vec![Step::Take, Step::Tear(4)],
                "the card's frame torn before its rows",
            ),
            (
                vec![Step::Take, Step::Half],
                "the card's frame torn in its rows",
            ),
            (vec![Step::Tear(40)], "the preview's frame torn"),
        ] {
            let words: Vec<String> = ["RETRY-ONE", "RETRY-TWO", "RETRY-THREE"]
                .map(String::from)
                .to_vec();
            let (mut shell, mut band, mut failures, out, mut terminal) = full_with_draft(&words);
            let mut out = Scripted {
                script,
                update: 0,
                torn: false,
                written: out.written,
                took: Vec::new(),
            };
            shell.route_bytes(b"\r");
            assert!(
                shell.previewing(),
                "{what}: no preview, so this case proves nothing"
            );
            let steps = out.script.clone();
            let (sent, shown) = (out.written.len(), terminal.everything());
            let mut ended = false;
            for tick in 0..4 {
                let committed = commit_counted(
                    &mut shell,
                    &mut band,
                    &mut out,
                    &mut failures,
                    Instant::now(),
                    Reconciled,
                );
                terminal.catch_up(&out.written);
                if tick > 0 {
                    assert!(committed.is_ok(), "{what}: tick {tick}: {committed:?}");
                    continue;
                }
                // A document update torn inside its rows ends the session,
                // as any does (`commit_primary`;
                // `an_update_torn_inside_its_rows_ends_the_session_and_closes_
                // the_update`): no tick comes after it to write the card.
                if matches!(steps[..], [Step::Take, Step::Half]) {
                    assert!(committed.is_err(), "{what}: the session went on");
                    ended = true;
                    break;
                }
                assert!(committed.is_ok(), "{what}: the tick: {committed:?}");
                // Which write each step met, from what the first tick left.
                // (The composer draws the draft behind the same rail as the
                // card, so the screen before the tick shows all three rows.)
                let screen = terminal.everything();
                let shows =
                    |word: &str| screen.iter().any(|row| *row == format!("\u{2503} {word}"));
                let up = shows("RETRY-THREE") && !shows("RETRY-ONE");
                match steps[..] {
                    [Step::Refuse] => assert!(
                        out.took == [0] && out.written.len() == sent && screen == shown,
                        "{what}: the terminal took something of the preview ({:?}): {screen:#?}",
                        out.took
                    ),
                    [Step::Take, Step::Refuse] => assert!(
                        out.took.len() == 2 && out.took[0] > 0 && out.took[1] == 0 && up,
                        "{what}: not the preview's frame taken and the card's refused, its \
                         preview up ({:?}): {screen:#?}",
                        out.took
                    ),
                    // Nothing of the update but its opener: it is closed and
                    // offered again whole by the next tick, its preview up
                    // until then.
                    [Step::Take, Step::Tear(taken)] => assert!(
                        out.took.len() >= 2 && out.took[0] > 0 && out.took[1] == taken && up,
                        "{what}: not the preview's frame taken and the card's torn, its preview \
                         up ({:?}): {screen:#?}",
                        out.took
                    ),
                    // The tick's recovery repaints the torn frame
                    // (`failed_band`), and that is all: the card waits for the
                    // next tick, its preview up until then.
                    [Step::Tear(taken)] => assert!(
                        out.took.first() == Some(&taken) && up,
                        "{what}: not the preview's frame torn and its preview up after the \
                         tick's recovery ({:?}): {screen:#?}",
                        out.took
                    ),
                    _ => unreachable!("{what}: a script this test does not read"),
                }
            }
            if ended {
                continue;
            }
            card_once(&terminal, &words, what);
            assert!(
                !shell.previewing() && !shell.owes_document(),
                "{what}: the card is still owed"
            );
        }
    }

    #[test]
    fn a_failed_write_and_a_shrink_before_the_retry_leave_only_what_the_shrink_took() {
        // The window the tick's card frame cannot close: the preview's rows
        // are on the screen and the card is not, because the card's frame
        // was refused or torn, or the preview's own frame was torn, and the
        // screen shrinks before the retry. tmux moves rows off the top into
        // its history before xfx can know ([`Terminal::resize`]). fx has the
        // same window, between its preview's frame and its card's
        // (`noteCommittedFrame`, `src/core/app/input_submit_runtime.zig:
        // 289-307@481104fd`): what its terminal took is not its to take back.
        //
        // What is true: the retry writes the card once, whole and in order,
        // and the only other rows of it on the terminal are the shrink's:
        // those it moved into the history, and those of the preview it kept
        // on the screen above the band xfx paints after it. None is a row xfx
        // wrote after the shrink.
        //
        // (A card's frame torn inside its rows ends the session, as any
        // document update torn there does, so no retry comes after it for a
        // shrink to come before: `a_refused_or_torn_write_at_the_preview_or_
        // the_card_still_leaves_the_card_once`.)
        for (script, what) in [
            (vec![Step::Take, Step::Refuse], "the card's frame refused"),
            (
                vec![Step::Take, Step::Tear(4)],
                "the card's frame torn before its rows",
            ),
            (vec![Step::Half], "the preview's frame torn"),
        ] {
            let words: Vec<String> = (1..=60).map(|n| format!("TALL-RETRY-ROW-{n:02}")).collect();
            let expected: Vec<String> = words
                .iter()
                .map(|word| format!("\u{2503} {word}"))
                .collect();
            let carries = |row: &String| words.iter().any(|word| row.contains(word.as_str()));
            let mut shell = shell_of(40, 120);
            shell.with_document_rows(2);
            let mut band = Band::new();
            let mut failures = FrameFailures::default();
            let mut out = Scripted {
                script: Vec::new(),
                update: 0,
                torn: false,
                written: Vec::new(),
                took: Vec::new(),
            };
            let mut terminal = Terminal::new(40, 120);
            let mut tick = |shell: &mut Fixture, band: &mut Band, out: &mut Scripted| {
                commit_counted(shell, band, out, &mut failures, Instant::now(), Reconciled)
                    .expect("a tick, its failed write recovered");
                terminal.catch_up(&out.written);
            };
            tick(&mut shell, &mut band, &mut out);
            shell.route_bytes(format!("\x1b[200~{}\x1b[201~", words.join("\n")).as_bytes());
            tick(&mut shell, &mut band, &mut out);
            out.script = script;
            out.update = 0;
            out.took.clear();
            shell.route_bytes(b"\r");
            assert!(
                shell.previewing(),
                "{what}: no preview, so this case proves nothing"
            );
            tick(&mut shell, &mut band, &mut out);
            drop(tick);
            // Which write each step met, from what the tick left: in every
            // case the preview's newest row is up and the card's first row is
            // nowhere -- the window this test is about.
            let screen = terminal.everything();
            let up = screen
                .iter()
                .any(|row| *row == expected[expected.len() - 1])
                && !screen.iter().any(|row| *row == expected[0]);
            match out.script[..] {
                [Step::Take, Step::Refuse] => assert!(
                    out.took.len() == 2 && out.took[0] > 0 && out.took[1] == 0 && up,
                    "{what}: not the preview's frame taken and the card's refused, the \
                     preview up ({:?}): {screen:#?}",
                    out.took
                ),
                [Step::Take, Step::Tear(taken)] => assert!(
                    out.took.len() > 2 && out.took[0] > 0 && out.took[1] == taken && up,
                    "{what}: not the preview's frame taken and the card's torn before its \
                     rows, closed, the preview up ({:?}): {screen:#?}",
                    out.took
                ),
                // The recovery repaints the torn preview, and lands no band.
                [Step::Half] => assert!(
                    out.took.len() > 1 && out.took[0] > 0 && up,
                    "{what}: not the preview's frame torn and repainted, the preview up \
                     ({:?}): {screen:#?}",
                    out.took
                ),
                _ => unreachable!("{what}: a script this test does not read"),
            }
            let before = terminal.history.len();
            terminal.resize(24, 120);
            let took: Vec<String> = terminal.history[before..]
                .iter()
                .map(|row| row.trim_end().to_string())
                .filter(|row| carries(row))
                .collect();
            let kept: Vec<String> = terminal.everything()[terminal.history.len()..]
                .iter()
                .filter(|row| carries(row))
                .cloned()
                .collect();
            adopt_resize(&mut shell, &mut band, || (24, 120));
            let shrunk = out.written.len();
            for _ in 0..4 {
                commit_counted(
                    &mut shell,
                    &mut band,
                    &mut out,
                    &mut failures,
                    Instant::now(),
                    Reconciled,
                )
                .expect("a tick after the shrink");
                terminal.catch_up(&out.written);
            }
            let rows = terminal.everything();
            let start = rows
                .iter()
                .rposition(|row| *row == expected[0])
                .unwrap_or_else(|| panic!("{what}: no card: {rows:#?}"));
            let found = rows[start..]
                .iter()
                .zip(&expected)
                .take_while(|(row, expected)| row == expected)
                .count();
            // Written whole: every row of the card, in the card's own style,
            // once and in order in what xfx wrote after the shrink -- the
            // card's frame. (The tall preview's own frame paints its rows
            // behind the same rail, as band rows.)
            let written = String::from_utf8_lossy(&out.written[shrunk..]).into_owned();
            let mut from = 0;
            for word in &words {
                let row = format!("\u{1b}[38;5;255m\u{2503}\u{1b}[0m \u{1b}[1m{word}\u{1b}[0m");
                assert_eq!(
                    written.matches(&row).count(),
                    1,
                    "{what}: the card's {word} not written once"
                );
                from += written[from..]
                    .find(&row)
                    .unwrap_or_else(|| panic!("{what}: the card's {word} written out of order"))
                    + row.len();
            }
            // Still visible whole, a separate claim: every row of it on the
            // terminal from its first. The card's frame comes after the
            // shrink, so no repaint for the shorter screen covers its last
            // row (that is a row written before a shrink, the tall test's).
            assert_eq!(
                found,
                expected.len(),
                "{what}: the card on the terminal from its first row: {rows:#?}"
            );
            assert!(
                !rows[start + found..].iter().any(carries),
                "{what}: rows of the card after it: {rows:#?}"
            );
            let besides: Vec<String> = rows[..start]
                .iter()
                .filter(|row| carries(row))
                .cloned()
                .collect();
            // The shrink's own rows, in the order it took them, and no other:
            // the ones of the preview it kept on the screen are blanked with it.
            assert!(
                besides.len() >= took.len()
                    && besides[..took.len()] == took[..]
                    && kept.starts_with(&besides[took.len()..]),
                "{what}: rows of the card besides it {besides:#?}, against those the shrink \
                 took {took:#?} and kept {kept:#?}"
            );
            // And how many, for this screen and this card.
            assert_eq!(
                (took.len(), besides.len() - took.len()),
                (10, 0),
                "{what}: the rows the shrink took, and those it kept above the band"
            );
        }
    }

    #[test]
    fn ctrl_o_read_with_the_enter_takes_the_plane_after_the_card() {
        // Ctrl-O read with the Enter that previews the card: the full
        // transcript takes the other plane before any frame shows the
        // preview, so the barrier pays the card whole first, and the screen
        // Ctrl-O gives back holds it once.
        let words: Vec<String> = ["CTRLO-ONE", "CTRLO-TWO", "CTRLO-THREE"]
            .map(String::from)
            .to_vec();
        let (mut shell, mut band, mut failures, mut out, mut terminal) = full_with_draft(&words);
        shell.route_bytes(b"\r\x0f");
        loop_tick(
            &mut shell,
            &mut band,
            &mut failures,
            &mut out,
            &mut terminal,
        );
        assert!(
            band.on_alternate(),
            "Ctrl-O did not take the plane, so this case proves nothing"
        );
        shell.route_bytes(b"\x0f");
        for _ in 0..3 {
            loop_tick(
                &mut shell,
                &mut band,
                &mut failures,
                &mut out,
                &mut terminal,
            );
        }
        assert!(!band.on_alternate(), "Ctrl-O did not give the plane back");
        card_once(&terminal, &words, "Ctrl-O with the Enter");
    }

    #[test]
    fn an_answer_that_starts_with_the_preview_follows_the_card() {
        // The turn starts and its first words arrive in the tick that shows
        // the preview: the card is written, whole and once, and the answer
        // under it.
        let words: Vec<String> = ["STREAM-ONE", "STREAM-TWO", "STREAM-THREE"]
            .map(String::from)
            .to_vec();
        let (mut shell, mut band, mut failures, mut out, mut terminal) = full_with_draft(&words);
        shell.route_bytes(b"\r");
        shell.start_turn();
        shell.apply(UiEvent::Delta("STREAM-ANSWER first words.\n".to_string()));
        shell.settle_band(Instant::now() + Duration::from_secs(5));
        assert!(
            shell.previewing(),
            "no preview, so this case proves nothing"
        );
        loop_tick(
            &mut shell,
            &mut band,
            &mut failures,
            &mut out,
            &mut terminal,
        );
        assert!(!shell.previewing(), "the tick did not write the card");
        // The rest of the answer, as a pacer that has caught up writes it,
        // and the turn's end.
        shell.apply(UiEvent::TurnEnded { failure: None });
        shell.flush_paced();
        for _ in 0..3 {
            loop_tick(
                &mut shell,
                &mut band,
                &mut failures,
                &mut out,
                &mut terminal,
            );
        }
        card_once(&terminal, &words, "an answer with the preview");
        let rows = terminal.everything();
        let card = rows
            .iter()
            .position(|row| row.contains("STREAM-THREE"))
            .expect("the card");
        let answer = rows
            .iter()
            .position(|row| row.contains("STREAM-ANSWER"))
            .unwrap_or_else(|| panic!("the answer was never written: {rows:#?}"));
        assert!(card < answer, "the answer is above the card: {rows:#?}");
    }

    #[test]
    fn a_draft_and_its_enter_in_one_read_measure_the_room_the_last_frame_left() {
        // fx measures the preview from the last committed frame's flow
        // endpoint (`buildPendingCardProjection`'s `presentation_shell
        // .cursor_row`, committed at `runtime.zig:9929-9932@481104fd`). Five
        // lines typed and their Enter in one read: no frame showed the
        // five-row composer, so the room is the one the one-row composer's
        // frame left -- one row on a full screen, not three
        // (`fx-p5-submit-preview-oneread-40x120-oneread`, the frame that
        // clears the composer).
        let (mut shell, mut band, mut failures, mut out, _terminal) = full_with_draft(&[]);
        out.written.clear();
        shell.route_bytes(b"ONEREAD-ONE\nONEREAD-TWO\nONEREAD-THREE\nONEREAD-FOUR\nONEREAD-FIVE\r");
        assert!(
            shell.previewing(),
            "no preview, so this case proves nothing"
        );
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the frame that clears the composer");
        let first = String::from_utf8_lossy(&out.written).into_owned();
        assert!(first.contains("ONEREAD-FIVE"), "no preview row: {first:?}");
        for word in [
            "ONEREAD-ONE",
            "ONEREAD-TWO",
            "ONEREAD-THREE",
            "ONEREAD-FOUR",
        ] {
            assert!(
                !first.contains(word),
                "the preview was measured from a composer no frame showed: {word}: {first:?}"
            );
        }
    }

    #[test]
    fn a_question_that_takes_the_plane_before_the_preview_lands_gets_the_card_first() {
        // The barrier ahead of `1049h` pays what the primary plane owes
        // (`commit_frame`): a card held behind a preview its frame never
        // showed is owed too. Written whole before the plane changes hands,
        // as it was before there was a preview -- not left under the
        // question until it is answered.
        let words: Vec<String> = ["PLANE-ONE", "PLANE-TWO", "PLANE-THREE"]
            .map(String::from)
            .to_vec();
        let (mut shell, mut band, mut failures, mut out, _terminal) = full_with_draft(&words);
        shell.route_bytes(b"\r");
        assert!(
            shell.previewing(),
            "no preview, so this case proves nothing"
        );
        shell.apply(a_change_too_big_for_the_band());
        assert_eq!(
            shell.screen_owner(),
            ScreenOwner::Alternate,
            "the question did not take the plane, so this case proves nothing"
        );
        out.written.clear();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the frame that takes the plane");
        let written = String::from_utf8_lossy(&out.written).into_owned();
        let taken = written
            .find("\u{1b}[?1049h")
            .unwrap_or_else(|| panic!("the plane was not taken: {written:?}"));
        for word in &words {
            let at = written.find(&format!("\u{2503}\u{1b}[0m \u{1b}[1m{word}\u{1b}[0m"));
            assert!(
                at.is_some_and(|at| at < taken),
                "the card's {word} was not written before the plane changed hands: {written:?}"
            );
        }
        assert!(
            !shell.previewing(),
            "the preview outlived the plane's change"
        );
    }

    #[test]
    fn a_card_is_held_from_the_document_while_its_preview_is_up() {
        // Whatever path asks: a frame whose band carries the document up
        // stages the document whatever `owes_document` says (`commit_primary`,
        // `owes_document_write`), and the card must not be written under its
        // own preview there either. Under the runtime that is every frame
        // that clears the composer: the turn's row arrives with the Enter and
        // the band grows past the rows the composer gave back
        // (`p5-submit-preview-*`, two carried rows in frame 1).
        let mut shell = shell_of(40, 120);
        shell.route_bytes(b"\x1b[200~HELD-ONE\nHELD-TWO\nHELD-THREE\x1b[201~");
        // The frame that shows the draft has landed.
        shell.band_landed();
        shell.route_bytes(b"\r");
        shell.start_turn();
        assert!(
            shell.previewing(),
            "no preview, so this case proves nothing"
        );
        assert!(!shell.owes_document(), "the document owes a held card");
        let mut offered = false;
        let emitted = shell.emit_document_front(|_append| {
            offered = true;
            Landed::<std::convert::Infallible>::All
        });
        assert!(
            emitted.is_none() && !offered,
            "the card was offered to the terminal under its own preview"
        );
        shell.preview_landed();
        assert!(
            shell.owes_document(),
            "the card is not owed once the preview has gone"
        );
    }

    #[test]
    fn a_resize_before_the_preview_lands_writes_the_card_whole() {
        // The preview's rows were cut for the screen that is gone: the frame
        // a resize owes writes the card with no preview in front of it.
        let mut shell = shell_of(40, 120);
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            now,
            Reconciled,
        )
        .expect("the first frame");
        shell.route_bytes(b"\x1b[200~WIDE-ONE\nWIDE-TWO\nWIDE-THREE\x1b[201~");
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            now,
            Reconciled,
        )
        .expect("the frame that shows the draft");
        shell.route_bytes(b"\r");
        assert!(
            shell.previewing(),
            "no preview, so this case proves nothing"
        );
        shell.resize(40, 100);
        assert!(
            !shell.previewing(),
            "the preview outlived the screen it was cut for"
        );
        out.written.clear();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            now,
            Reconciled,
        )
        .expect("the frame the resize owes");
        let written = String::from_utf8_lossy(&out.written).into_owned();
        for word in ["WIDE-ONE", "WIDE-TWO", "WIDE-THREE"] {
            assert!(
                written.contains(&format!(
                    "\u{1b}[38;5;255m\u{2503}\u{1b}[0m \u{1b}[1m{word}\u{1b}[0m"
                )),
                "the card's {word} was not written: {written:?}"
            );
        }
    }

    #[test]
    fn an_exit_before_the_preview_lands_still_writes_the_card() {
        // The band clears from its top on the way out, and that is the
        // preview's first row: a session that leaves in the tick its Enter
        // was read in -- the preview's frame never written -- would leave the
        // terminal with no card at all, so the exit's own frame writes it.
        let mut shell = shell_of(40, 120);
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            now,
            Reconciled,
        )
        .expect("the first frame");
        shell.route_bytes(b"\x1b[200~EXIT-ONE\nEXIT-TWO\nEXIT-THREE\x1b[201~");
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            now,
            Reconciled,
        )
        .expect("the frame that shows the draft");
        shell.route_bytes(b"\r");
        assert!(
            shell.previewing(),
            "a three-line card on a full screen was not previewed, so this case proves nothing"
        );

        out.written.clear();
        let asked = std::cell::Cell::new(0usize);
        let broken = shut_down(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            true,
            Shutdown {
                reconcile: |_, _| Ok(Reconciled),
                drain: |_taken| {},
                size: sized((40, 120), &asked),
            },
        );
        assert!(broken.is_none(), "the screen refused: {broken:?}");
        let written = String::from_utf8_lossy(&out.written).into_owned();
        for word in ["EXIT-ONE", "EXIT-TWO", "EXIT-THREE"] {
            assert!(
                written.contains(&format!(
                    "\u{1b}[38;5;255m\u{2503}\u{1b}[0m \u{1b}[1m{word}\u{1b}[0m"
                )),
                "the exit left without the card's {word}: {written:?}"
            );
        }
    }

    /// Asserts that each of `words` is on exactly one row of the terminal,
    /// history and screen together, and that those rows are in `words`'
    /// order.
    fn each_once_in_order(terminal: &Terminal, words: &[&str], what: &str) {
        let rows = terminal.everything();
        let mut at = Vec::new();
        for word in words {
            let found: Vec<usize> = rows
                .iter()
                .enumerate()
                .filter(|(_, row)| row.contains(word))
                .map(|(n, _)| n)
                .collect();
            assert_eq!(
                found.len(),
                1,
                "{what}: {word} on {} rows: {rows:#?}",
                found.len()
            );
            at.push(found[0]);
        }
        assert!(
            at.windows(2).all(|pair| pair[0] < pair[1]),
            "{what}: {words:?} out of order at rows {at:?}: {rows:#?}"
        );
    }

    /// The exit whose drain carried nothing ([`shut_down`]), each byte read
    /// by `terminal`.
    fn exit_nothing_drained(
        shell: &mut Fixture,
        band: &mut Band,
        failures: &mut FrameFailures,
        out: &mut impl Sink,
        size: (u16, u16),
    ) {
        let asked = std::cell::Cell::new(0usize);
        let broken = shut_down(
            shell,
            band,
            out,
            failures,
            true,
            Shutdown {
                reconcile: |_, _| Ok(Reconciled),
                drain: |_taken| {},
                size: sized(size, &asked),
            },
        );
        assert!(broken.is_none(), "the screen refused: {broken:?}");
    }

    #[test]
    fn an_exit_writes_answer_rows_a_refused_frame_left_owed() {
        // Not a card: the answer's last rows, owed by a frame the terminal
        // refused, with nothing paced and no preview. The exit's own frame
        // writes them, once and in order -- as it writes the pacer's tail, and
        // for the same reason: no later frame will.
        let mut shell = shell_of(40, 120);
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = Scripted {
            script: Vec::new(),
            update: 0,
            torn: false,
            written: Vec::new(),
            took: Vec::new(),
        };
        let mut terminal = Terminal::new(40, 120);
        commit_counted(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the first frame");
        shell.apply(UiEvent::Delta(
            "OWED-ANSWER-ONE\nOWED-ANSWER-TWO\nOWED-ANSWER-THREE\n".to_string(),
        ));
        shell.apply(UiEvent::TurnEnded { failure: None });
        shell.flush_paced();
        out.script = vec![Step::Refuse];
        out.update = 0;
        out.took.clear();
        commit_counted(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the refused frame");
        assert!(
            out.took == [0]
                && shell.owes_document()
                && shell.paced_backlog() == 0
                && !shell.previewing(),
            "not a refused frame leaving only the document owed, so this case proves nothing: \
             {:?}",
            out.took
        );
        exit_nothing_drained(&mut shell, &mut band, &mut failures, &mut out, (40, 120));
        terminal.catch_up(&out.written);
        each_once_in_order(
            &terminal,
            &["OWED-ANSWER-ONE", "OWED-ANSWER-TWO", "OWED-ANSWER-THREE"],
            "an exit after a refused frame",
        );
    }

    #[test]
    fn an_exit_with_a_winch_outstanding_writes_the_card_it_was_holding() {
        // A card held behind its preview, and a winch no tick has answered:
        // the exit answers the winch first (`resolve_resize_on_exit`), and the
        // resize drops the preview (`Shell::resize`), so nothing previews the
        // card any more. It is still owed, and the exit's frame writes it
        // once, at the new screen's coordinates. A rule that wrote only a card
        // still previewed would lose it here.
        let words: Vec<String> = ["WINCH-ONE", "WINCH-TWO", "WINCH-THREE"]
            .map(String::from)
            .to_vec();
        let (mut shell, mut band, mut failures, mut out, _terminal) = full_with_draft(&words);
        shell.route_bytes(b"\r");
        assert!(
            shell.previewing(),
            "no card held, so this case proves nothing"
        );
        shell.render.mark_resize(Instant::now());
        let at = out.written.len();
        exit_nothing_drained(&mut shell, &mut band, &mut failures, &mut out, (30, 120));
        // Read off the exit's own bytes, in the card's own style: the screen
        // the exit leaves still holds the draft the composer drew behind the
        // same rail, whatever the exit wrote.
        let written = String::from_utf8_lossy(&out.written[at..]).into_owned();
        let mut from = 0;
        for word in &words {
            let row = format!("\u{1b}[38;5;255m\u{2503}\u{1b}[0m \u{1b}[1m{word}\u{1b}[0m");
            assert_eq!(
                written.matches(&row).count(),
                1,
                "the exit did not write the card's {word} once: {written:?}"
            );
            from += written[from..]
                .find(&row)
                .unwrap_or_else(|| panic!("the card's {word} out of order: {written:?}"))
                + row.len();
        }
        assert!(!shell.owes_document(), "the exit left the card owed");
    }

    #[test]
    fn an_exit_from_the_other_plane_writes_what_the_document_owed_behind_it() {
        // Rows that arrived while Ctrl-O held the other plane are owed: no
        // document row can be written there. The exit gives the plane back
        // and then writes them, once and in order, on the screen the user's
        // shell is on.
        let mut shell = shell_of(40, 120);
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let mut terminal = Terminal::new(40, 120);
        loop_tick(
            &mut shell,
            &mut band,
            &mut failures,
            &mut out,
            &mut terminal,
        );
        shell.route_bytes(b"\x0f");
        loop_tick(
            &mut shell,
            &mut band,
            &mut failures,
            &mut out,
            &mut terminal,
        );
        assert!(
            band.on_alternate(),
            "Ctrl-O did not take the plane, so this case proves nothing"
        );
        shell.apply(UiEvent::Delta("BEHIND-ONE\nBEHIND-TWO\n".to_string()));
        shell.apply(UiEvent::TurnEnded { failure: None });
        shell.flush_paced();
        loop_tick(
            &mut shell,
            &mut band,
            &mut failures,
            &mut out,
            &mut terminal,
        );
        assert!(
            band.on_alternate() && shell.owes_document(),
            "nothing owed behind the other plane, so this case proves nothing"
        );
        exit_nothing_drained(&mut shell, &mut band, &mut failures, &mut out, (40, 120));
        terminal.catch_up(&out.written);
        each_once_in_order(
            &terminal,
            &["BEHIND-ONE", "BEHIND-TWO"],
            "an exit from Ctrl-O",
        );
    }

    #[test]
    fn an_exit_writes_nothing_a_stop_or_a_reset_threw_away() {
        // What the exit writes is what the document owes, and nothing a stop
        // or a reset threw away is in it. Three sentinels, each where the
        // stop finds it: the line on the screen, unfinished, which stays as it
        // was drawn (`freeze_answer`); the text the pacer has not released
        // (`abandon_answer`: `pacer.forget`); and text that arrives after the
        // stop, which waits in `late` and is not the document's. Then the
        // pacer's text at a reset (`reset_session`).
        let mut shell = shell_of(40, 120);
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let mut terminal = Terminal::new(40, 120);
        loop_tick(
            &mut shell,
            &mut band,
            &mut failures,
            &mut out,
            &mut terminal,
        );
        // A prompt in hand, so Ctrl-C stops a turn (`Shell::interrupt`).
        shell.route_bytes(b"STOP-PROMPT\r");
        loop_tick(
            &mut shell,
            &mut band,
            &mut failures,
            &mut out,
            &mut terminal,
        );
        shell.start_turn();
        shell.apply(UiEvent::Delta("KEPT-ROW\n".to_string()));
        shell.flush_paced();
        loop_tick(
            &mut shell,
            &mut band,
            &mut failures,
            &mut out,
            &mut terminal,
        );
        // The presenter's sentinel: an unfinished line, released by the
        // pacer's clock (`Shell::pace`), which the band shows and the document
        // does not have until it ends. What was drawn of it stays: once, above
        // the stop's own line.
        shell.apply(UiEvent::Delta("DRAWN-HALF".to_string()));
        let now = Instant::now();
        shell.settle_band(now + Duration::from_secs(10));
        loop_tick(
            &mut shell,
            &mut band,
            &mut failures,
            &mut out,
            &mut terminal,
        );
        assert!(
            shell.paced_backlog() == 0
                && shell.presenter_holds("DRAWN-HALF")
                && !shell.owes_document(),
            "the unfinished line is not the presenter's, drawn and unwritten, so this case \
             proves nothing"
        );
        // The pacer's sentinel: text the clock has not released.
        shell.apply(UiEvent::Delta("PACER-THROWN\n".to_string()));
        assert!(
            shell.paced_backlog() > 0 && !shell.presenter_holds("PACER-THROWN"),
            "the pacer's text is not still paced, so this case proves nothing"
        );
        shell.route_bytes(b"\x03");
        // The late sentinel: text that arrives after the stop.
        shell.apply(UiEvent::Delta("LATE-THROWN".to_string()));
        exit_nothing_drained(&mut shell, &mut band, &mut failures, &mut out, (40, 120));
        terminal.catch_up(&out.written);
        each_once_in_order(
            &terminal,
            &["KEPT-ROW", "DRAWN-HALF", "Cancelled"],
            "an exit after a stop",
        );
        let rows = terminal.everything();
        for thrown in ["PACER-THROWN", "LATE-THROWN"] {
            assert!(
                !rows.iter().any(|row| row.contains(thrown)),
                "an exit after a stop wrote {thrown}: {rows:#?}"
            );
        }

        let mut shell = shell_of(40, 120);
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let mut terminal = Terminal::new(40, 120);
        loop_tick(
            &mut shell,
            &mut band,
            &mut failures,
            &mut out,
            &mut terminal,
        );
        shell.route_bytes(b"RESET-PROMPT\r");
        loop_tick(
            &mut shell,
            &mut band,
            &mut failures,
            &mut out,
            &mut terminal,
        );
        shell.start_turn();
        shell.apply(UiEvent::Delta("RESET-THROWN-AWAY".to_string()));
        assert!(
            shell.paced_backlog() > 0,
            "nothing paced, so this case proves nothing"
        );
        shell.route_bytes(b"/clear\r");
        exit_nothing_drained(&mut shell, &mut band, &mut failures, &mut out, (40, 120));
        terminal.catch_up(&out.written);
        let rows = terminal.everything();
        assert!(
            !rows.iter().any(|row| row.contains("RESET-THROWN-AWAY")),
            "an exit after a reset wrote what the reset threw away: {rows:#?}"
        );
    }

    #[test]
    fn an_exit_before_the_band_painted_paints_nothing_for_what_the_document_owes() {
        // A session that leaves before its first frame owes its welcome, and
        // the exit must not paint a band it never drew to write it
        // (`a_keystroke_that_arrives_with_the_answer_is_deferred_rather_than_
        // swallowed`, `tests/tui.rs`): the exit writes what the document owes
        // only once a band has painted.
        let mut shell = shell_of(40, 120);
        shell.with_document_rows(2);
        shell.route_bytes(b"/unknown\r");
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        assert!(
            shell.owes_document() && band.painted_top().is_none(),
            "nothing owed, or a band painted, so this case proves nothing"
        );
        let asked = std::cell::Cell::new(0usize);
        let broken = shut_down(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            true,
            Shutdown {
                reconcile: |_, _| Ok(Reconciled),
                drain: |_taken| {},
                size: sized((40, 120), &asked),
            },
        );
        assert!(broken.is_none(), "the screen refused: {broken:?}");
        let written = String::from_utf8_lossy(&out.written).into_owned();
        assert!(
            !written.contains("\u{1b}[?2026h") && !written.contains("Unknown command"),
            "an exit before the band painted wrote a frame: {written:?}"
        );
    }

    #[test]
    fn an_exit_after_the_cards_frame_was_refused_still_writes_the_card() {
        // The card's frame refused in the tick that showed its preview: the
        // card is owed, and nothing previews it any more. A session that
        // leaves before another tick, its drain carrying nothing, writes it
        // in the exit's own frame, as it writes a card still previewed.
        let words: Vec<String> = ["EXITR-ONE", "EXITR-TWO", "EXITR-THREE"]
            .map(String::from)
            .to_vec();
        let (mut shell, mut band, mut failures, out, mut terminal) = full_with_draft(&words);
        let mut out = Scripted {
            script: vec![Step::Take, Step::Refuse],
            update: 0,
            torn: false,
            written: out.written,
            took: Vec::new(),
        };
        shell.route_bytes(b"\r");
        commit_counted(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the tick, its card's frame refused");
        assert!(
            out.took.len() == 2 && out.took[1] == 0 && !shell.previewing() && shell.owes_document(),
            "the card's frame was not what was refused, so this case proves nothing: {:?}",
            out.took
        );
        let asked = std::cell::Cell::new(0usize);
        let broken = shut_down(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            true,
            Shutdown {
                reconcile: |_, _| Ok(Reconciled),
                drain: |_taken| {},
                size: sized((40, 120), &asked),
            },
        );
        assert!(broken.is_none(), "the screen refused: {broken:?}");
        terminal.catch_up(&out.written);
        card_once(
            &terminal,
            &words,
            "an exit after the card's frame was refused",
        );
    }

    #[test]
    fn a_band_that_did_not_grow_scrolls_the_document_for_nothing() {
        // The bound, and it is the expensive direction to get wrong: a scroll
        // cannot be taken back -- what leaves the top of the screen is in the
        // terminal's own scrollback for good -- so a carry on a band that took
        // no row would walk the user's document up one row per frame.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let now = Instant::now();

        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            now,
            Reconciled,
        )
        .expect("the first frame");
        shell.route_bytes(b"say hello\r");
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            now,
            Reconciled,
        )
        .expect("the frame that appends the echo");

        out.written.clear();
        shell.render.request(Reason::ExternalDamage);
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            now,
            Reconciled,
        )
        .expect("a frame on a band that did not grow");
        let written = String::from_utf8_lossy(&out.written).into_owned();
        assert!(
            !written.contains(&format!("\u{1b}[{};1H\n", shell.geometry.rows)),
            "a band that took no row scrolled the document anyway: {written:?}"
        );
    }

    // -----------------------------------------------------------------------
    // the other plane, and the one write that gives it back
    // -----------------------------------------------------------------------

    use super::super::shell::ScreenOwner;

    /// `CSI ? 1049 h` / `l`, spelled here rather than imported.
    /// What the band's hint row says about the model, and therefore the
    /// cheapest proof that the **band** is on the screen rather than only the
    /// document. The same needle `scripts/smoke-tui.sh` reads the saved primary
    /// buffer for.
    const HINT_MODEL: &str = "glm-5.2";

    const ENTERS_ALTERNATE: &str = "\u{1b}[?1049h";
    const LEAVES_ALTERNATE: &str = "\u{1b}[?1049l";

    /// A screen that counts the vectors, not the bytes and not the syscalls.
    ///
    /// The one-write invariant is about **vectors**: a sampled snapshot of a
    /// pty that happened to look atomic satisfies nothing, because a terminal
    /// presents whatever it has whenever it is scheduled to. So the seam counts
    /// `emit`, which is what the loop is required to call exactly once for the
    /// restore. It counts no syscalls, and cannot: one emit may cost several
    /// short writes on a busy descriptor without the loop having offered
    /// anything twice (`super::super::deliver`), and the old `write_all`
    /// override here existed only to hide that difference behind `Write`.
    #[derive(Default)]
    struct CountingScreen {
        calls: usize,
        written: Vec<u8>,
    }

    impl Sink for CountingScreen {
        fn emit(&mut self, bytes: &[u8]) -> Result<(), Emit> {
            self.calls += 1;
            self.written.extend_from_slice(bytes);
            Ok(())
        }
    }

    /// A question the band can ask on its own rows: no diff, so
    /// `ApprovalSurface::for_request` keeps it inline.
    ///
    /// This module's own, because the shell's fixtures are private to the
    /// shell's tests -- and a second copy of a request is a copy of data, not of
    /// behaviour.
    fn a_question() -> crate::permission::ApprovalRequest {
        crate::permission::ApprovalRequest {
            tool: "edit_file",
            target: "notes.txt".to_string(),
            summary: "edit `notes.txt`: replace \"alpha\" with \"beta\"".to_string(),
            always_scope:
                "allow every future edit_file to `notes.txt` for the rest of this session"
                    .to_string(),
            why: None,
            diff: None,
            subject: crate::permission::ApprovalSubject::Path("notes.txt".to_string()),
        }
    }

    /// The envelope that question reaches the shell in.
    fn asked_inline() -> UiEvent {
        UiEvent::Approval(crate::tui::approval::ApprovalAsked {
            id: crate::tui::approval_readiness::ApprovalId(1),
            request: a_question(),
        })
    }

    /// A second, different question that still fits the band -- content the
    /// panel genuinely differs on (target, summary), not a repeat of
    /// [`asked_inline`]'s own. `Shell::ask` replaces the one pending panel
    /// rather than queuing a second, so this is what stands in for "the
    /// document changed" without leaving the primary plane or touching the
    /// document at all.
    fn a_second_question_inline() -> UiEvent {
        UiEvent::Approval(crate::tui::approval::ApprovalAsked {
            id: crate::tui::approval_readiness::ApprovalId(2),
            request: crate::permission::ApprovalRequest {
                tool: "edit_file",
                target: "readme.md".to_string(),
                summary: "edit `readme.md`: replace \"old\" with \"new\"".to_string(),
                always_scope: "allow every future edit_file to `readme.md`".to_string(),
                why: None,
                diff: None,
                subject: crate::permission::ApprovalSubject::Path("readme.md".to_string()),
            },
        })
    }

    /// A question about a change no band review could show: forty lines
    /// replaced, eighty rows of review (`super::approval::BAND_REVIEW_LINES`).
    fn a_change_too_big_for_the_band() -> UiEvent {
        UiEvent::Approval(crate::tui::approval::ApprovalAsked {
            id: crate::tui::approval_readiness::ApprovalId(1),
            request: crate::permission::ApprovalRequest {
                tool: "edit_file",
                target: "notes.txt".to_string(),
                summary: "edit `notes.txt`: replace \"alpha\" with \"beta\"".to_string(),
                always_scope: "allow every future edit_file to `notes.txt`".to_string(),
                why: None,
                diff: Some(crate::permission::ApprovalDiff {
                    before: "alpha\n".repeat(40),
                    after: "beta\n".repeat(40),
                    first_line: 1,
                    lines_below: 0,
                }),
                subject: crate::permission::ApprovalSubject::Path("notes.txt".to_string()),
            },
        })
    }

    /// A session whose first frame is on the screen and whose second is the
    /// approval plane.
    fn on_the_alternate_plane(
        shell: &mut Fixture,
        band: &mut Band,
        out: &mut CountingScreen,
        failures: &mut FrameFailures,
    ) {
        commit_frame(shell, band, out, failures, Instant::now(), Reconciled)
            .expect("the first frame");
        shell.apply(a_change_too_big_for_the_band());
        assert_eq!(
            shell.screen_owner(),
            ScreenOwner::Alternate,
            "the question did not take the plane, so this case proves nothing"
        );
        out.written.clear();
        out.calls = 0;
        commit_frame(shell, band, out, failures, Instant::now(), Reconciled)
            .expect("the frame that takes the plane");
        // What the next tick does with the frame that just landed
        // (`collect_facts`). Without it the question is on the plane and has no
        // receipt, so an affirmative typed by any case below is refused -- which
        // is correct, and is a different case from the ones here.
        shell.reconcile_approval();
    }

    /// A screen that takes `prefix` bytes of the first vector it is offered,
    /// fails once, and takes everything after that -- the shape a terminal
    /// holding a synchronized frame's prefix leaves for whatever this loop
    /// tries next, real accounting and all (`super::super::deliver`).
    struct TornScreen {
        prefix: usize,
        failed: bool,
        written: Vec<u8>,
    }

    impl TornScreen {
        fn taking(prefix: usize) -> Self {
            Self {
                prefix,
                failed: false,
                written: Vec::new(),
            }
        }
    }

    /// Refuses the very first byte of every vector, always with the same
    /// `errno` -- one no other fixture in this file shares -- so a case that
    /// needs a run's *first* failure and a later tear to be provably
    /// different errors, not just different variants, can tell them apart by
    /// more than luck.
    struct RefusesFromTheFirstByte;

    impl RawWrite for RefusesFromTheFirstByte {
        fn write_once(&mut self, _bytes: &[u8]) -> io::Result<usize> {
            Err(io::Error::from_raw_os_error(libc::EACCES))
        }
    }

    impl Sink for RefusesFromTheFirstByte {
        fn emit(&mut self, bytes: &[u8]) -> Result<(), Emit> {
            emit_counted(self, bytes)
        }
    }

    impl RawWrite for TornScreen {
        fn write_once(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.failed {
                self.written.extend_from_slice(bytes);
                return Ok(bytes.len());
            }
            if self.prefix > 0 {
                let taken = self.prefix.min(bytes.len());
                self.prefix -= taken;
                self.written.extend_from_slice(&bytes[..taken]);
                return Ok(taken);
            }
            self.failed = true;
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the screen stopped taking bytes",
            ))
        }
    }

    impl Sink for TornScreen {
        fn emit(&mut self, bytes: &[u8]) -> Result<(), Emit> {
            emit_counted(self, bytes)
        }
    }

    // P3-COMMIT RED, written and run before `Band::recover_primary` existed:
    // a screen that tears the first primary-band frame must not end the
    // session -- `commit_band` is expected to recover in this same call and
    // report `false` (no readiness this tick), not fail. Against the
    // unmodified code this fails, because every `Emit::Partial` reaches
    // `disposed`, which is unconditionally fatal.
    #[test]
    fn a_torn_primary_band_frame_is_recovered_in_the_same_call() {
        let mut fixture = shell();
        fixture.shell.apply(asked_inline());
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut screen = TornScreen::taking(5);

        let landed = commit_band(
            &mut fixture.shell,
            &mut band,
            &mut screen,
            &mut failures,
            Instant::now(),
        )
        .expect("a torn primary-band frame is recovered in the same call, not fatal");

        assert!(
            !landed,
            "a recovered frame must not itself grant readiness this tick"
        );
    }

    /// A screen that tears the first vector at `prefix`, heals for exactly one
    /// vector after that -- the recovery cleanup a caller may try next -- and
    /// then refuses everything again, so a rebuild written right behind the
    /// cleanup finds a screen that is gone once more.
    struct HealsOnlyForTheCleanupVector {
        prefix: usize,
        stage: u8,
        written: Vec<u8>,
    }

    impl HealsOnlyForTheCleanupVector {
        fn taking(prefix: usize) -> Self {
            Self {
                prefix,
                stage: 0,
                written: Vec::new(),
            }
        }
    }

    impl RawWrite for HealsOnlyForTheCleanupVector {
        fn write_once(&mut self, bytes: &[u8]) -> io::Result<usize> {
            match self.stage {
                0 => {
                    if self.prefix > 0 {
                        let taken = self.prefix.min(bytes.len());
                        self.prefix -= taken;
                        self.written.extend_from_slice(&bytes[..taken]);
                        return Ok(taken);
                    }
                    self.stage = 1;
                    Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "the screen stopped taking bytes",
                    ))
                }
                1 => {
                    self.stage = 2;
                    self.written.extend_from_slice(bytes);
                    Ok(bytes.len())
                }
                _ => Err(io::Error::new(io::ErrorKind::BrokenPipe, "gone again")),
            }
        }
    }

    impl Sink for HealsOnlyForTheCleanupVector {
        fn emit(&mut self, bytes: &[u8]) -> Result<(), Emit> {
            emit_counted(self, bytes)
        }
    }

    #[test]
    fn a_torn_frame_whose_cleanup_vector_is_refused_ends_the_session() {
        // Cleanup, specifically. `IrrecoverablyTorn` never heals -- it takes
        // `prefix` bytes of the first vector it is offered and then refuses
        // every vector after that, forever, including the fixed cleanup
        // vector `recover_primary` tries next. That alone does not tell a
        // cleanup refusal apart from a refusal further downstream (a rebuild
        // that was tried and lost too), so `offered` -- every whole vector
        // this screen was asked to send, not just the bytes it kept -- is
        // asserted directly below: exactly two vectors reached it, the torn
        // frame and then the cleanup, and the cleanup is the *last* one,
        // which is what proves no rebuild was ever attempted behind it.
        let mut fixture = shell();
        fixture.shell.apply(asked_inline());
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut screen = IrrecoverablyTorn::taking(5);

        let err = commit_band(
            &mut fixture.shell,
            &mut band,
            &mut screen,
            &mut failures,
            Instant::now(),
        )
        .expect_err("a cleanup vector the screen refuses ends the session, not just the tick");
        // The exact wording `Emit::Partial`'s `Display` produces
        // (`super::super::deliver::describe_prefix`), not a bare digit a
        // wider match could also find in an address or an errno.
        assert!(
            err.to_string().contains("accepted 5 bytes"),
            "the original tear's own accepted count was lost: {err}"
        );
        assert_eq!(
            screen.offered.len(),
            2,
            "a vector was offered after the cleanup, so a rebuild was attempted too: \
             {:?}",
            screen.offered
        );
        assert_eq!(
            screen.offered[1],
            super::super::check::RECOVERY_CLEANUP.as_bytes(),
            "the second vector offered was not the fixed cleanup vector"
        );
        assert_eq!(
            screen.written.len(),
            5,
            "the cleanup vector put bytes on the screen before it was refused, so it did \
             not fail before any of its own landed: {:?}",
            String::from_utf8_lossy(&screen.written)
        );
    }

    #[test]
    fn a_torn_frame_recovered_by_cleanup_but_lost_again_on_the_rebuild_ends_the_session() {
        // Redraw, specifically: the cleanup vector lands, and the rebuild
        // `recover_primary` writes right behind it does not.
        let mut fixture = shell();
        fixture.shell.apply(asked_inline());
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut screen = HealsOnlyForTheCleanupVector::taking(5);

        let err = commit_band(
            &mut fixture.shell,
            &mut band,
            &mut screen,
            &mut failures,
            Instant::now(),
        )
        .expect_err("a rebuild the screen refuses after a landed cleanup ends the session");
        // Same exact wording as the cleanup-refusal case above, not a bare
        // digit: this is the *original* tear's own count, still named after
        // the cleanup landed and the rebuild behind it failed too.
        assert!(
            err.to_string().contains("accepted 5 bytes"),
            "the original tear's own accepted count was lost: {err}"
        );
        assert_eq!(
            screen.stage, 2,
            "the cleanup vector was not the one vector that actually landed"
        );
    }

    #[test]
    fn recovery_makes_exactly_one_attempt_even_though_the_healed_screen_could_take_a_second() {
        // Zero-recovery recursion. `TornScreen` heals after its first failure,
        // so if `recover_primary` (or its caller) ever tried a second sweep,
        // this screen would happily take it -- the only thing that can catch
        // that is counting vectors, not just checking the outcome is `Ok`.
        let mut fixture = shell();
        fixture.shell.apply(asked_inline());
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut torn = TornScreen::taking(5);

        commit_band(
            &mut fixture.shell,
            &mut band,
            &mut torn,
            &mut failures,
            Instant::now(),
        )
        .expect("a torn frame is recovered in one call");

        // The recovery wrote exactly two vectors: the fixed cleanup, then the
        // one rebuilt frame. A second attempt would be a third.
        let text = String::from_utf8(torn.written).expect("utf-8");
        assert_eq!(
            text.matches(super::super::check::RECOVERY_CLEANUP).count(),
            1,
            "the cleanup vector was not written exactly once: {text:?}"
        );
        assert_eq!(
            text.matches("\u{1b}[?2026h\u{1b}[?25l").count(),
            1,
            "the rebuilt frame was not written exactly once, so more than one attempt was made: \
             {text:?}"
        );
    }

    #[test]
    fn the_budgets_clock_does_not_reset_across_a_successful_recovery() {
        // A recovered tear is spent on the ORIGINAL failure exactly as a
        // refused write is: `failures.failed`, never `failures.succeeded`.
        // So a screen that keeps tearing frames still runs the budget out,
        // even though every individual tear is recovered -- which is only
        // true if the clock a first tear starts survives a recovered one.
        let mut fixture = shell();
        fixture.shell.apply(asked_inline());
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut screen = TornScreen::taking(5);

        commit_band(
            &mut fixture.shell,
            &mut band,
            &mut screen,
            &mut failures,
            Instant::now(),
        )
        .expect("a torn frame is recovered in one call");

        assert!(
            failures.began.is_some(),
            "a successful recovery reset the budget's clock as though nothing had failed"
        );
        assert!(
            failures.first.is_some(),
            "a successful recovery discarded the failure the budget would report if it ran out"
        );
    }

    #[test]
    fn a_same_shape_tick_after_a_recovered_tear_does_not_reset_the_budget_and_a_second_tear_still_exhausts_it(
    ) {
        // The regression the single-call assertions above cannot see:
        // `shell.render.restore` re-arms the exact reasons a recovered tear's
        // own failed attempt carried, unconditionally, in `commit_band`'s
        // `Err(emit)` arm -- so the very next tick offers the *same* pending
        // frame again, driven by nothing this test does by hand. That tick
        // is not guaranteed to land: a screen that tears again before any
        // frame has been independently painted must still be charged against
        // the *original* tear's clock, not a fresh one -- `failures.failed`
        // is `get_or_insert`, but only a test that drives two real tears in a
        // row, both through `commit_band` itself, can see whether the second
        // one actually goes through that path rather than accidentally
        // resetting it.
        let mut fixture = shell();
        fixture.shell.apply(asked_inline());
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut first_tear = TornScreen::taking(5);

        let t0 = Instant::now();
        commit_band(
            &mut fixture.shell,
            &mut band,
            &mut first_tear,
            &mut failures,
            t0,
        )
        .expect("a torn frame is recovered in one call");
        let began = failures
            .began
            .expect("the tear did not start the budget's clock");
        assert!(
            failures.first.is_some(),
            "the tear's own error was not kept"
        );

        // The next tick: no manual `band.invalidate`, no new content -- the
        // same shape, offered again only because `restore` re-armed it, and
        // `FrameFailures::pending_recovery` forces it through
        // `Band::force_redraw` rather than a trusted no-op diff. This second
        // screen tears too, before that write can land -- so this tick is a
        // second failure, not an independently painted frame, and must not
        // touch the clock the first tear started.
        let mut second_tear = TornScreen::taking(5);
        commit_band(
            &mut fixture.shell,
            &mut band,
            &mut second_tear,
            &mut failures,
            t0,
        )
        .expect("the second tear is recovered in the same call, same as the first");
        assert_eq!(
            failures.began,
            Some(began),
            "a second tear before any frame independently landed reset the budget's clock"
        );
        assert!(
            failures.first.is_some(),
            "a second tear before any frame independently landed discarded the original failure"
        );
        assert!(
            failures.pending_recovery,
            "a recovered second tear must still owe the next tick a real, verified write"
        );

        // A third tear, on genuinely different content
        // (`a_second_question_inline`, not a repeat of either tick above), at
        // exactly the first tear's own clock plus the whole budget. This is
        // fatal only if neither tick above ever reset that clock.
        fixture.shell.apply(a_second_question_inline());
        let mut third_tear = TornScreen::taking(5);
        let err = commit_band(
            &mut fixture.shell,
            &mut band,
            &mut third_tear,
            &mut failures,
            began + FRAME_BUDGET,
        )
        .expect_err(
            "a third tear at the first tear's clock plus the whole budget did not exhaust it",
        );
        assert_eq!(
            err.kind(),
            io::ErrorKind::BrokenPipe,
            "the third tear was not charged against the first tear's own clock: {err}"
        );
    }

    // P3-DIAGNOSTIC RED, Trinity R2: `FrameFailures::failed` only ever hands
    // back the run's *first* failure. When the budget expires on a tear
    // (`Emit::Partial`) that arrives behind an earlier, unrelated first
    // failure, the unmodified branch reported that first failure's own kind
    // under `Reason::Exhausted` -- losing the tear that actually ended this
    // tick, both in the returned `io::Error` and in the independent report
    // `diagnostic::report` writes from it.
    #[test]
    fn a_budget_expired_by_an_earlier_failure_still_reports_the_current_tear_as_partial() {
        let mut fixture = shell();
        fixture.shell.apply(asked_inline());
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let t0 = Instant::now();

        // The run's first failure: `ZeroProgress`, `EACCES`/`PermissionDenied`
        // -- a kind and errno no other case in this test needs, so a report
        // that leaked it back out could not be mistaken for the tear below.
        commit_band(
            &mut fixture.shell,
            &mut band,
            &mut RefusesFromTheFirstByte,
            &mut failures,
            t0,
        )
        .expect("the first failure of a run never ends the session");
        assert_eq!(
            failures.first.as_ref().map(io::Error::kind),
            Some(io::ErrorKind::PermissionDenied),
            "the fixture this case depends on did not start the budget the way it expects"
        );

        // A torn primary-band frame, at the first failure's own clock plus
        // the whole budget: the budget is already spent when this tear
        // arrives, so no recovery may be attempted on it either.
        let mut tear = TornScreen::taking(5);
        let err = commit_band(
            &mut fixture.shell,
            &mut band,
            &mut tear,
            &mut failures,
            t0 + FRAME_BUDGET,
        )
        .expect_err("a tear at the first failure's clock plus the whole budget did not exhaust it");

        assert_eq!(
            err.kind(),
            io::ErrorKind::BrokenPipe,
            "the exhausted budget reported the run's first, unrelated failure's kind instead \
             of the current tear's own: {err}"
        );
        assert!(
            err.to_string().contains("accepted 5 bytes"),
            "the current tear's own accepted count was lost behind the run's first failure: {err}"
        );
        assert_eq!(
            tear.written.len(),
            5,
            "a cleanup or rebuild vector was offered to an already-exhausted budget: {:?}",
            String::from_utf8_lossy(&tear.written)
        );

        // The independent record this session's exit writes must agree: the
        // *current* tear's kind, under `Reason::Partial` -- not the first
        // failure's kind under `Reason::Exhausted` -- and still exactly the
        // closed four-key schema, with none of the tear's own words in it.
        let home = tempfile::tempdir().expect("a home");
        let workspace = tempfile::tempdir().expect("a workspace");
        let config = RuntimeConfig::load_with(
            &Environment::new(Some(home.path().to_path_buf()), BTreeMap::new()),
            workspace.path(),
        )
        .expect("load a configuration against a fresh home");
        super::super::diagnostic::report(&config, &err).expect("the report was written");
        let body = std::fs::read_to_string(home.path().join(".xfx").join("last-tui-error.json"))
            .expect("read the report");
        let parsed: serde_json::Value =
            serde_json::from_str(&body).unwrap_or_else(|err| panic!("not valid JSON: {err}"));
        // The exact object, not a substring check: the current tear's own
        // kind under `Reason::Partial`, a wrapped `Prefix` errno of `null`,
        // and nothing else -- no schema key an incidental digit or word
        // check could miss, and no room for the tear's own "accepted 5
        // bytes" sentence to hide in an unchecked extra field.
        assert_eq!(
            parsed,
            serde_json::json!({
                "schema": 1,
                "reason": "partial",
                "error_kind": "BrokenPipe",
                "errno": null,
            }),
            "the report is not exactly the expected object: {body:?}"
        );
    }

    #[test]
    fn a_recovered_tick_grants_no_readiness_and_the_next_ordinary_frame_does() {
        // No readiness grant on recovery, and the next normal repaint still
        // verifies it the ordinary way -- the same causal shape as
        // `a_refused_frame_grants_no_readiness_and_the_next_one_does`, driven
        // by a recovered tear instead of a plain refusal.
        let mut fixture = shell();
        fixture.shell.apply(asked_inline());
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut screen = TornScreen::taking(5);

        commit_band(
            &mut fixture.shell,
            &mut band,
            &mut screen,
            &mut failures,
            Instant::now(),
        )
        .expect("a torn frame is recovered in one call");
        fixture.shell.reconcile_approval();
        assert!(
            !fixture
                .shell
                .approval_ready(crate::tui::approval_readiness::ApprovalId(1)),
            "a recovered tear granted a receipt on the same tick it tore on"
        );

        // No manual invalidate and no new content: the recovery already
        // rebuilt the band correctly, so a tick that asked for the very same
        // content again would have nothing left to paint by its own diff
        // alone. What drives this next tick for real is `commit_band` itself
        // -- `shell.render.restore` re-armed the original reasons in the
        // `Err(emit)` arm the tear took, and `FrameFailures::pending_recovery`
        // (set when recovery landed) forces this call to a real write
        // (`Band::force_redraw`) rather than trust a diff against a shadow
        // that is already correct. Only *that* independently painted frame
        // may grant readiness -- an unchanged repaint could not, by the same
        // rule `a_refused_frame_grants_no_readiness_and_the_next_one_does`
        // rests on.
        let landed2 = commit_band(
            &mut fixture.shell,
            &mut band,
            &mut screen,
            &mut failures,
            Instant::now(),
        )
        .expect("the next ordinary frame lands");
        assert!(
            landed2,
            "the next ordinary frame after a recovered tear did not land"
        );
        fixture.shell.reconcile_approval();
        assert!(
            fixture
                .shell
                .approval_ready(crate::tui::approval_readiness::ApprovalId(1)),
            "the next ordinary frame after a recovered tear still did not grant readiness"
        );
    }

    #[test]
    fn a_refused_frame_grants_no_readiness_and_the_next_one_does() {
        // **The causal boundary, deterministically.** The screen refuses the
        // first frame's bytes, so nothing about the question reached it; the
        // second lands, and only then is there a screen for an affirmative to be
        // given against. No sleep and no timing: the refusal is the cause and
        // the receipt is read directly.
        let mut fixture = shell();
        fixture.shell.apply(asked_inline());
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut screen = FlakyScreen {
            refusals: 1,
            kind: io::ErrorKind::WouldBlock,
            written: Vec::new(),
        };

        commit_band(
            &mut fixture.shell,
            &mut band,
            &mut screen,
            &mut failures,
            Instant::now(),
        )
        .expect("a refused frame is counted, not fatal");
        fixture.shell.reconcile_approval();
        assert!(
            !fixture
                .shell
                .approval_ready(crate::tui::approval_readiness::ApprovalId(1)),
            "bytes the screen refused granted a receipt"
        );

        commit_band(
            &mut fixture.shell,
            &mut band,
            &mut screen,
            &mut failures,
            Instant::now(),
        )
        .expect("the second frame lands");
        fixture.shell.reconcile_approval();
        assert!(fixture
            .shell
            .approval_ready(crate::tui::approval_readiness::ApprovalId(1)));
        assert!(
            !screen.written.is_empty(),
            "nothing was ever written, so this proves nothing"
        );
    }

    #[test]
    fn a_winch_between_the_write_and_the_reconcile_revokes_the_frame() {
        // The window the post-write check exists for. A `SIGWINCH` that lands
        // inside the write is drained on the tick *after* it (`collect_facts`),
        // and `geometry` still reports the old size for the whole debounce -- so
        // a receipt kept here would match those dimensions and grant against a
        // screen that has already reflowed.
        let mut fixture = shell();
        fixture.shell.apply(asked_inline());
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut screen = FlakyScreen {
            refusals: 0,
            kind: io::ErrorKind::WouldBlock,
            written: Vec::new(),
        };

        commit_band(
            &mut fixture.shell,
            &mut band,
            &mut screen,
            &mut failures,
            Instant::now(),
        )
        .expect("the frame lands");
        let winched = Instant::now();
        fixture.shell.render.mark_resize(winched);
        fixture.shell.reconcile_approval();
        assert!(!fixture
            .shell
            .approval_ready(crate::tui::approval_readiness::ApprovalId(1)));

        // And it comes back the ordinary way once the resize has settled and a
        // frame for the screen the user is now looking at has landed. Without
        // this half, a `reconcile` that revoked for ever would pass.
        //
        // Driven through `resolve_resize`, which is what the loop really does
        // with a settled deadline: re-solve the band, invalidate the shadow,
        // and let the next frame be a whole one.
        let settled = winched + RESIZE_DEBOUNCE;
        resolve_resize(&mut fixture.shell, &mut band, settled, || (30, 100));
        commit_band(
            &mut fixture.shell,
            &mut band,
            &mut screen,
            &mut failures,
            settled,
        )
        .expect("the redraw lands");
        fixture.shell.reconcile_approval();
        assert!(
            fixture
                .shell
                .approval_ready(crate::tui::approval_readiness::ApprovalId(1)),
            "a settled resize never earned a new receipt"
        );
    }

    #[test]
    fn a_document_row_owed_when_the_plane_changes_hands_is_written_before_it_does() {
        // **One tick takes a batch of events, and a batch can cross a plane.**
        // `take_ui_events` drains up to `bridge::UI_EVENTS` of them and the tick
        // composes exactly one frame afterwards, so a tool result and the
        // question that follows it are both applied before anything is
        // written -- and that one frame, seeing the question already owns the
        // screen, is routed to the other buffer. What the primary plane owes
        // stays owed (`paint_alternate`), so the tool's own row never reaches
        // the document at all: the user is asked about a change whose tool call
        // left no trace, and the row lands minutes later when the plane comes
        // back.
        //
        // Slow scheduling splits the two events across two ticks and hides it,
        // which is exactly what happened: this passed locally and on one CI
        // runner and failed on the two faster ones (run 33256925472, exact head
        // f45d005 -- Linux and arm64 macOS waited out scenario 20's
        // `[tool] read_file ok` while the alternate screen was already up).
        //
        // Driven through the real drain with the call's two events and the
        // question already in the channel, so the batch is a fact rather than
        // a race: no sleep, no scheduler, nothing this test has to hope for.
        // The row is the call's line in the tool group (`super::toolgroup`),
        // which is what a tool call leaves in the document now.
        let (events, mut receiver) = mpsc::channel(bridge::UI_EVENTS);
        events
            .try_send(UiEvent::ToolStart {
                call_id: "call-0".to_string(),
                tool: "read_file".to_string(),
                shown: crate::tools::read::READ_FILE.shown(&serde_json::json!({"path": "a.txt"})),
            })
            .expect("the channel is empty");
        events
            .try_send(UiEvent::ToolResult {
                call_id: "call-0".to_string(),
                tool: "read_file".to_string(),
                ok: true,
                detail: String::new(),
                outcome: crate::tools::Outcome::Finished,
                changes: None,
                file: None,
            })
            .expect("the channel has room");
        events
            .try_send(a_change_too_big_for_the_band())
            .expect("the channel has room");

        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the first frame");
        out.written.clear();
        out.calls = 0;

        // The tick's own order (`run`): the batch, then the settle, then the
        // one frame.
        take_ui_events(&mut shell, &mut receiver);
        shell.settle_band(Instant::now());
        assert_eq!(
            shell.screen_owner(),
            ScreenOwner::Alternate,
            "the batch did not reach the question, so this case proves nothing"
        );
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the frame");

        // **Three things in one order**, because paying the document is only
        // the first half of what the primary plane is owed. An append is a
        // *scroll*: it moves the band's own rows up and leaves the band where
        // it no longer is, so a tick that appended and then took the plane
        // hands the terminal a buffer to save that carries the document and a
        // hole where the band was. That is what `1049h` freezes, and what the
        // user is given back when the question is answered.
        let written = String::from_utf8_lossy(&out.written).into_owned();
        let row = written
            .find("Read a.txt")
            .unwrap_or_else(|| panic!("the tool's row never reached the document: {written:?}"));
        let band_row = written
            .find(HINT_MODEL)
            .unwrap_or_else(|| panic!("the band was never repainted: {written:?}"));
        let took = written
            .find(ENTERS_ALTERNATE)
            .unwrap_or_else(|| panic!("the plane was never taken: {written:?}"));
        assert!(
            row < band_row,
            "the band was painted before the append scrolled it: {written:?}"
        );
        assert!(
            band_row < took,
            "the plane changed hands over a band the scroll had moved: {written:?}"
        );
        assert!(band.on_alternate(), "the loop forgot which plane it is on");
        assert!(
            shell.take_pending().is_empty(),
            "the document is still owed rows the plane was taken over"
        );
        assert!(
            shell.render.begin().is_none(),
            "the primary plane is still owed a frame the alternate cannot paint"
        );
    }

    #[test]
    fn the_barrier_is_about_an_owed_row_rather_than_about_the_event_that_made_it() {
        // The fix is a property of the **plane transition**, not of `read_file`
        // and not of a tool call: anything that puts a row in the document in
        // the same batch as the question has the same claim on the primary
        // buffer. A guard written around the event that happened to expose it
        // would leave every other producer -- a notice, a turn's failure line,
        // the sentence a refusal writes -- with the defect intact.
        let (events, mut receiver) = mpsc::channel(bridge::UI_EVENTS);
        events
            .try_send(UiEvent::Notice(super::super::notice::Notice::neutral(
                "test",
                "something worth saying",
            )))
            .expect("the channel is empty");
        events
            .try_send(a_change_too_big_for_the_band())
            .expect("the channel has room");

        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the first frame");
        out.written.clear();

        take_ui_events(&mut shell, &mut receiver);
        shell.settle_band(Instant::now());
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the frame");

        let written = String::from_utf8_lossy(&out.written).into_owned();
        let row = written
            .find("something worth saying")
            .unwrap_or_else(|| panic!("the notice never reached the document: {written:?}"));
        let took = written
            .find(ENTERS_ALTERNATE)
            .unwrap_or_else(|| panic!("the plane was never taken: {written:?}"));
        assert!(
            row < took,
            "the plane changed hands with a row owed: {written:?}"
        );
    }

    #[test]
    fn a_refused_row_keeps_the_plane_as_well_as_the_row() {
        // The barrier's own failure path. A write that was refused leaves the
        // document owed, and taking the plane anyway would put the question on
        // the other buffer with the row still waiting -- the very state the
        // barrier exists to prevent, reached through the door it added. So the
        // tick ends: the rows stay owed, the plane stays where it is, and the
        // next tick offers both again in this order.
        // **Two** rows, to prove the order survives a refusal mid-batch, not
        // just that something does. `FlakyScreen`'s refusal is a
        // `ZeroProgress` (`commit_document`): the refused row moved no bytes,
        // so it and the one behind it are both still owed and both land on
        // the next tick, oldest first -- only the second is asserted below,
        // since the first landing exactly once is what the zero-progress
        // append tests above already cover.
        let (events, mut receiver) = mpsc::channel(bridge::UI_EVENTS);
        events
            .try_send(UiEvent::Notice(super::super::notice::Notice::neutral(
                "test",
                "a row that will not land",
            )))
            .expect("the channel is empty");
        events
            .try_send(UiEvent::Notice(super::super::notice::Notice::neutral(
                "test",
                "the row behind it",
            )))
            .expect("the channel has room");
        events
            .try_send(a_change_too_big_for_the_band())
            .expect("the channel has room");

        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        commit_frame(
            &mut shell,
            &mut band,
            &mut CountingScreen::default(),
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the first frame");

        take_ui_events(&mut shell, &mut receiver);
        shell.settle_band(Instant::now());
        // A screen that refuses **the append and nothing else**, which is the
        // only writer that can tell the two behaviours apart: one that refused
        // everything would leave the plane untaken whatever the loop decided,
        // because the bytes that take it would be refused too.
        let mut out = FlakyScreen {
            refusals: 1,
            kind: io::ErrorKind::BrokenPipe,
            written: Vec::new(),
        };
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("a refused write is counted, not fatal on its own");

        assert!(
            !band.on_alternate(),
            "the plane was taken over a row the terminal refused"
        );
        assert!(
            !String::from_utf8_lossy(&out.written).contains(ENTERS_ALTERNATE),
            "the plane was offered the terminal over a row that did not land"
        );
        assert!(
            shell.owes_document(),
            "the rows behind the refused one were dropped instead of staying owed"
        );
        assert_eq!(
            shell.screen_owner(),
            ScreenOwner::Alternate,
            "the question was forgotten with the frame"
        );
        // And the next tick, onto a screen that works, pays the document and
        // then takes the plane -- in that order, which is the whole rule.
        let mut out = CountingScreen::default();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the frame after the refusal");
        let written = String::from_utf8_lossy(&out.written).into_owned();
        let row = written
            .find("the row behind it")
            .unwrap_or_else(|| panic!("the surviving row never landed: {written:?}"));
        let took = written
            .find(ENTERS_ALTERNATE)
            .unwrap_or_else(|| panic!("the plane was never taken: {written:?}"));
        assert!(row < took, "the retry took the plane first: {written:?}");
    }

    #[test]
    fn the_scroll_the_barrier_makes_is_itself_a_reason_for_the_frame_it_pays() {
        // The barrier pays the band by asking [`RenderRequest::begin`] for an
        // attempt, and a tick whose reasons were already taken has none to
        // give. Every event in this suite happens to raise one, which is
        // exactly the kind of coincidence that holds on three runners and not
        // on the fourth -- so the **scroll** raises its own: the append moved
        // the band, and that is a reason for a frame whatever else is pending.
        let (events, mut receiver) = mpsc::channel(bridge::UI_EVENTS);
        events
            .try_send(UiEvent::Notice(super::super::notice::Notice::neutral(
                "test",
                "a row that scrolls",
            )))
            .expect("the channel is empty");
        events
            .try_send(a_change_too_big_for_the_band())
            .expect("the channel has room");

        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        commit_frame(
            &mut shell,
            &mut band,
            &mut CountingScreen::default(),
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the first frame");

        take_ui_events(&mut shell, &mut receiver);
        shell.settle_band(Instant::now());
        // Taken and **dropped**, which is the one thing production may never do
        // with an attempt: it is how this case says "a frame has already
        // accounted for everything these events asked for", leaving the tick
        // below with a document to pay and nothing else claiming a frame.
        let _taken_and_dropped = shell.render.begin();

        let mut out = CountingScreen::default();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the frame that takes the plane");

        let written = String::from_utf8_lossy(&out.written).into_owned();
        let row = written
            .find("a row that scrolls")
            .unwrap_or_else(|| panic!("the row was never written: {written:?}"));
        let band_row = written.find(HINT_MODEL).unwrap_or_else(|| {
            panic!("the scroll asked for no frame, so the band stayed moved: {written:?}")
        });
        let took = written
            .find(ENTERS_ALTERNATE)
            .unwrap_or_else(|| panic!("the plane was never taken: {written:?}"));
        assert!(
            row < band_row,
            "the band was painted before the scroll: {written:?}"
        );
        assert!(
            band_row < took,
            "the plane changed hands over a band the scroll had moved: {written:?}"
        );
    }

    /// A screen that refuses the one write carrying `needle`, and works either
    /// side of it.
    ///
    /// The band's frame is the only write in a barrier tick that carries the
    /// band's own text: the document's rows are the notice, and the plane's are
    /// the mode sequence. So this refuses **the primary frame and nothing
    /// else** -- the one writer that can tell "the rows landed and the band did
    /// not" apart from "nothing landed".
    struct DeafToTheBand {
        needle: &'static str,
        refused: bool,
        written: Vec<u8>,
    }

    impl RawWrite for DeafToTheBand {
        fn write_once(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if !self.refused && String::from_utf8_lossy(bytes).contains(self.needle) {
                self.refused = true;
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "not now"));
            }
            self.written.extend_from_slice(bytes);
            Ok(bytes.len())
        }
    }

    impl Sink for DeafToTheBand {
        fn emit(&mut self, bytes: &[u8]) -> Result<(), Emit> {
            emit_counted(self, bytes)
        }
    }

    #[test]
    fn a_refused_band_keeps_the_plane_too() {
        // The second half of the barrier's failure path, and the reason the
        // barrier pays the band at all. The rows landed, so the screen has
        // scrolled and the band is a row above where it belongs; the repaint
        // that would fix it was refused. Taking the plane now would save
        // exactly the buffer this round is about -- document rows, and a hole
        // where the band was -- so the tick ends instead, and the next one
        // repaints before it offers the terminal to the question.
        let (events, mut receiver) = mpsc::channel(bridge::UI_EVENTS);
        events
            .try_send(UiEvent::Notice(super::super::notice::Notice::neutral(
                "test",
                "a row that lands",
            )))
            .expect("the channel is empty");
        events
            .try_send(a_change_too_big_for_the_band())
            .expect("the channel has room");

        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        commit_frame(
            &mut shell,
            &mut band,
            &mut CountingScreen::default(),
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the first frame");

        take_ui_events(&mut shell, &mut receiver);
        shell.settle_band(Instant::now());
        // The band's frame refused by its own output check, and nothing else:
        // the rows staged ahead of it in the update still go out, in an update
        // of their own that leaves the caret for the frame still owed.
        band.tamper_with(refusing_the_hint);
        let mut out = CountingScreen::default();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("a refused write is counted, not fatal on its own");
        band.untamper();

        let written = String::from_utf8_lossy(&out.written).into_owned();
        assert!(
            written.contains("a row that lands"),
            "the row the barrier pays first never landed: {written:?}"
        );
        assert!(
            written.starts_with(OPENS)
                && written.ends_with(CLOSES_HIDDEN)
                && !written.contains(HINT_MODEL),
            "the rows did not land as an update of their own, without the band: {written:?}"
        );
        assert!(
            !band.on_alternate(),
            "the plane was taken over a band the screen refused"
        );
        assert!(
            !written.contains(ENTERS_ALTERNATE),
            "the plane was offered the terminal over a band that did not land: {written:?}"
        );
        assert_eq!(
            shell.screen_owner(),
            ScreenOwner::Alternate,
            "the question was forgotten with the frame"
        );
        // Taken and put back, which is what `restore` is for: there is no way
        // to ask without taking, and a test that took the frame the retry below
        // is about would be testing its own bookkeeping.
        let owed = shell.render.begin();
        assert!(
            owed.is_some(),
            "the refused frame was counted as delivered instead of owed again"
        );
        if let Some(attempt) = owed {
            shell.render.restore(attempt);
        }

        // And the next tick, onto a screen that works, repaints the band and
        // then takes the plane -- in that order, which is the whole rule.
        let mut out = CountingScreen::default();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the frame after the refusal");
        let written = String::from_utf8_lossy(&out.written).into_owned();
        let band_row = written
            .find(HINT_MODEL)
            .unwrap_or_else(|| panic!("the band was never repainted: {written:?}"));
        let took = written
            .find(ENTERS_ALTERNATE)
            .unwrap_or_else(|| panic!("the plane was never taken: {written:?}"));
        assert!(
            band_row < took,
            "the retry took the plane first: {written:?}"
        );
    }

    #[test]
    fn a_refused_update_keeps_the_plane_and_the_rows_it_carried() {
        // The barrier's rows and band are one update, so a screen that refuses
        // the band refuses the rows with it: nothing landed, both are owed,
        // and the plane is not taken over a screen that has neither.
        let (events, mut receiver) = mpsc::channel(bridge::UI_EVENTS);
        events
            .try_send(UiEvent::Notice(super::super::notice::Notice::neutral(
                "test",
                "a row that waits",
            )))
            .expect("the channel is empty");
        events
            .try_send(a_change_too_big_for_the_band())
            .expect("the channel has room");

        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        commit_frame(
            &mut shell,
            &mut band,
            &mut CountingScreen::default(),
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the first frame");

        take_ui_events(&mut shell, &mut receiver);
        shell.settle_band(Instant::now());
        let mut out = DeafToTheBand {
            needle: HINT_MODEL,
            refused: false,
            written: Vec::new(),
        };
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("a refused write is counted, not fatal on its own");
        assert!(
            out.refused && out.written.is_empty(),
            "a write went out after the update was refused: {:?}",
            String::from_utf8_lossy(&out.written)
        );
        assert!(
            shell.owes_document(),
            "the refused update's row is no longer owed"
        );
        assert!(
            !band.on_alternate(),
            "the plane was taken over a refused update"
        );

        let mut out = CountingScreen::default();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the frame after the refusal");
        let written = String::from_utf8_lossy(&out.written).into_owned();
        let row = written
            .find("a row that waits")
            .unwrap_or_else(|| panic!("the row was never written: {written:?}"));
        let band_row = written
            .find(HINT_MODEL)
            .unwrap_or_else(|| panic!("the band was never repainted: {written:?}"));
        let took = written
            .find(ENTERS_ALTERNATE)
            .unwrap_or_else(|| panic!("the plane was never taken: {written:?}"));
        assert!(row < band_row && band_row < took, "{written:?}");
    }

    #[test]
    fn the_barrier_writes_nothing_on_a_screen_no_band_fits_on() {
        // The one place the barrier may not pay what is owed. `blind` means the
        // row numbers are claims about a screen that may not exist, and an
        // append is a **scroll**: what leaves the top of the screen is in the
        // terminal's own scrollback for good, so a row placed by a coordinate
        // the terminal no longer has cannot be taken back by any later frame.
        // Those rows keep waiting for a screen, exactly as they do when no
        // question is pending.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let asked = std::cell::Cell::new(0usize);
        let start = Instant::now();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("the first frame");

        shell.render.mark_resize(start);
        resolve_resize(
            &mut shell,
            &mut band,
            start + RESIZE_DEBOUNCE,
            sized((4, 80), &asked),
        );
        assert!(
            shell.blind(),
            "the fixture is not on a screen it must not write"
        );

        shell.apply(UiEvent::Notice(super::super::notice::Notice::neutral(
            "test",
            "a row with nowhere to go",
        )));
        shell.apply(a_change_too_big_for_the_band());
        assert!(
            shell.owes_document(),
            "the fixture owes no row, so this proves nothing"
        );
        out.written.clear();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("the frame");

        let written = String::from_utf8_lossy(&out.written).into_owned();
        assert!(
            !written.contains("a row with nowhere to go"),
            "a document row was scrolled onto a screen the band does not fit on: {written:?}"
        );
        assert!(
            shell.owes_document(),
            "the row was taken and dropped instead of staying owed"
        );
    }

    #[test]
    fn a_frame_asked_for_on_a_screen_no_band_fits_on_waits_for_one_that_does() {
        // The other half of the blind rule, and the one the integration suite
        // leans on: not "nothing happened to want a frame", but **a frame was
        // genuinely owed and still nothing was written**. Ctrl-L at the
        // composer is the shape of it a user can produce at will --
        // `Action::Redraw` raises `Reason::ExternalDamage` (`super::shell`), so
        // a frame is asked for by a keystroke that changes no state. (At a
        // permission question Ctrl-L does nothing, as fx v0.0.16's does; the
        // pty case asks there with Down.)
        //
        // Written because the pty case that used to carry this claim could pass
        // on a session that wanted nothing. It cannot any more, and this is
        // where the claim is deterministic: no signal, no scheduler, no clock
        // but the one this test hands in.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let asked = std::cell::Cell::new(0usize);
        let start = Instant::now();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            start,
            Reconciled,
        )
        .expect("the first frame");

        shell.render.mark_resize(start);
        resolve_resize(
            &mut shell,
            &mut band,
            start + RESIZE_DEBOUNCE,
            sized((4, 80), &asked),
        );
        assert!(
            shell.blind(),
            "the fixture is not on a screen it must not write"
        );

        out.written.clear();
        shell.render.request(Reason::ExternalDamage);
        // Three ticks, because one proves only that the tick after the resolve
        // is quiet: the rule is that the screen stays unwritten for as long as
        // it cannot hold a band, not that the first frame after the news is.
        for tick in 0..3 {
            commit_frame(
                &mut shell,
                &mut band,
                &mut out,
                &mut failures,
                start + RESIZE_DEBOUNCE + Duration::from_millis(tick * 8),
                Reconciled,
            )
            .expect("a tick on a screen no band fits on");
        }
        assert!(
            out.written.is_empty(),
            "a frame a keystroke asked for was painted onto a screen no band fits on: {:?}",
            String::from_utf8_lossy(&out.written)
        );

        // And it is **held**, not dropped. The screen grows to a different one
        // from the one it left, so what comes back is a re-solve rather than
        // the frame that was owed -- and it lands at the coordinates the
        // terminal really has.
        shell.render.mark_resize(start + RESIZE_DEBOUNCE);
        resolve_resize(
            &mut shell,
            &mut band,
            start + RESIZE_DEBOUNCE + RESIZE_DEBOUNCE,
            sized((30, 100), &asked),
        );
        assert!(!shell.blind(), "the session is still refusing to write");
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            start + RESIZE_DEBOUNCE + RESIZE_DEBOUNCE,
            Reconciled,
        )
        .expect("the frame the screen can hold");

        let written = String::from_utf8_lossy(&out.written).into_owned();
        assert!(
            !written.is_empty(),
            "the frame the small screen held was dropped instead of owed"
        );
        assert!(
            written.contains("\u{1b}[30;1H"),
            "the held frame landed at the coordinates of the screen that was: {written:?}"
        );
    }

    #[test]
    fn a_question_the_band_cannot_show_takes_the_plane_in_one_frame() {
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();

        on_the_alternate_plane(&mut shell, &mut band, &mut out, &mut failures);

        let written = String::from_utf8_lossy(&out.written).into_owned();
        assert_eq!(out.calls, 1, "the enter was not one write: {written:?}");
        assert!(
            written.starts_with(ENTERS_ALTERNATE),
            "the plane was painted before it was taken: {written:?}"
        );
        assert!(
            written.contains("Permission needed"),
            "the plane was taken and the question was not painted on it: {written:?}"
        );
        assert!(band.on_alternate(), "the loop forgot which plane it is on");
    }

    #[test]
    fn a_tick_on_the_other_plane_that_changed_nothing_writes_nothing_at_all() {
        // Scenario 14's claim, on the plane it does not cover. The band asks for
        // a frame twice a second while a turn is running, and a question is up
        // for as long as a person takes to read a change -- so a loop that wrote
        // whatever the band handed it would put a whole unchanged screen on the
        // wire, twice a second, for minutes.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();
        on_the_alternate_plane(&mut shell, &mut band, &mut out, &mut failures);

        shell.render.request(Reason::Animation);
        out.written.clear();
        out.calls = 0;
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("a tick on the other plane");
        assert_eq!(
            out.calls,
            0,
            "a screen the terminal already holds was written again: {:?}",
            String::from_utf8_lossy(&out.written)
        );

        // And a marker that moved is still a frame, so the skip is a skip
        // rather than a surface that stopped painting.
        shell.route_bytes(&[0x1b, b'[', b'B']);
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the frame the moved marker asked for");
        assert_eq!(out.calls, 1, "the marker moved and nothing was written");
    }

    #[test]
    fn an_empty_alternate_repaint_still_clears_a_budget_no_recovery_owns() {
        // The positive companion to the seam test below: the same empty
        // alternate-plane repaint, but with no primary recovery pending,
        // still resets the budget exactly as it did before the narrowing.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();
        on_the_alternate_plane(&mut shell, &mut band, &mut out, &mut failures);

        let began = Instant::now();
        assert!(
            failures
                .failed(refused(io::ErrorKind::WouldBlock), began)
                .is_none(),
            "a single counted failure ended the session on its own"
        );
        assert!(!failures.pending_recovery, "no recovery is owed here");

        shell.render.request(Reason::Animation);
        out.written.clear();
        out.calls = 0;
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            began,
            Reconciled,
        )
        .expect("a tick on the other plane");
        assert_eq!(
            out.calls, 0,
            "an unchanged alternate screen was written again"
        );

        assert!(
            failures.began.is_none(),
            "an empty alternate repaint with no recovery pending did not reset the budget's clock"
        );
        assert!(
            failures.first.is_none(),
            "an empty alternate repaint with no recovery pending kept the counted failure"
        );
    }

    #[test]
    fn a_pending_recovery_forces_the_owned_plane_to_a_real_repaint_and_only_that_clears_it() {
        // A **constructed test seam**: `pending_recovery` raised by hand on a
        // screen nothing tore. It pins how the already-there arm *reads* the
        // flag, whoever raised it. The real road, a recovered tear of this
        // plane, is the `a_recovered_alternate_tick_grants_no_readiness_…`
        // case below.
        //
        // This case used to assert the opposite half of the same rule: that an
        // **empty** repaint could not clear a pending recovery, because
        // nothing on this arm forced a real write. Something does now
        // (`Band::force_alternate_repaint`), so a tick that owes a verified
        // write never gets to be empty -- and what is pinned instead is that
        // the unchanged screen is written whole once, and that this write,
        // not the tick, is what gives the budget back.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();
        on_the_alternate_plane(&mut shell, &mut band, &mut out, &mut failures);

        let began = Instant::now();
        assert!(
            failures
                .failed(refused(io::ErrorKind::WouldBlock), began)
                .is_none(),
            "a single counted failure ended the session on its own"
        );
        failures.pending_recovery = true; // the seam -- see the comment above

        shell.render.request(Reason::Animation);
        out.written.clear();
        out.calls = 0;
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            began,
            Reconciled,
        )
        .expect("a tick on the other plane");
        let written = String::from_utf8_lossy(&out.written).into_owned();
        assert_eq!(
            out.calls, 1,
            "a tick that owes a verified repaint wrote nothing: {written:?}"
        );
        assert!(
            written.contains("\u{1b}[2J") && written.contains("Permission needed"),
            "the forced repaint is not the whole question: {written:?}"
        );
        assert!(
            !failures.pending_recovery && failures.began.is_none() && failures.first.is_none(),
            "the repaint that landed did not give the budget back"
        );
    }

    /// Where the alternate-plane recovery cases below tear the repaint.
    ///
    /// Long enough to carry the repaint's whole head -- the frame's open, the
    /// `CUP` home and the screen erase -- and the start of its first row, so
    /// "the rebuild is the vector the tear was of" compares more than an escape
    /// introducer.
    const ALTERNATE_TEAR: usize = 48;

    /// A marker that moved on a question that already owns the other plane:
    /// the one thing that asks the `(true, Approval)` arm for a repaint with
    /// bytes in it, and the tick every case below tears.
    fn a_repaint_of_the_owned_plane(
        shell: &mut Fixture,
        band: &mut Band,
        out: &mut impl Sink,
        failures: &mut FrameFailures,
        now: Instant,
    ) -> io::Result<()> {
        shell.route_bytes(&[0x1b, b'[', b'B']);
        commit_frame(shell, band, out, failures, now, Reconciled)
    }

    /// The independent record a session that ended on `err` leaves behind,
    /// parsed: the closed four-key object `diagnostic::report` writes.
    fn reported(err: &io::Error) -> serde_json::Value {
        let home = tempfile::tempdir().expect("a home");
        let workspace = tempfile::tempdir().expect("a workspace");
        let config = RuntimeConfig::load_with(
            &Environment::new(Some(home.path().to_path_buf()), BTreeMap::new()),
            workspace.path(),
        )
        .expect("load a configuration against a fresh home");
        super::super::diagnostic::report(&config, err).expect("the report was written");
        let body = std::fs::read_to_string(home.path().join(".xfx").join("last-tui-error.json"))
            .expect("read the report");
        serde_json::from_str(&body).unwrap_or_else(|err| panic!("not valid JSON: {err}: {body:?}"))
    }

    // P3-COMMIT (alternate plane) RED, written and run before the
    // `(true, Approval)` arm had a recovery road: a screen that tears a
    // repaint of the plane this session already owns must not end the session
    // -- the arm is expected to recover in this same call, the way
    // `commit_band` recovers a torn primary band. Against the unmodified code
    // this fails, because that arm hands every `Emit::Partial` to `disposed`,
    // which is unconditionally fatal.
    #[test]
    fn a_torn_repaint_of_the_plane_the_session_owns_is_recovered_in_the_same_call() {
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();
        on_the_alternate_plane(&mut shell, &mut band, &mut out, &mut failures);

        let mut torn = TornScreen::taking(ALTERNATE_TEAR);
        a_repaint_of_the_owned_plane(
            &mut shell,
            &mut band,
            &mut torn,
            &mut failures,
            Instant::now(),
        )
        .expect("a torn repaint of a plane this session already owns is recovered, not fatal");

        let text = String::from_utf8_lossy(&torn.written).into_owned();
        let (prefix, rest) = torn.written.split_at(ALTERNATE_TEAR);
        let cleanup = super::super::check::RECOVERY_CLEANUP.as_bytes();
        assert!(
            rest.starts_with(cleanup),
            "the fixed cleanup vector was not the next thing on the wire after the tear: {text:?}"
        );
        // **The same vector, whole.** The repaint is built from the rows,
        // geometry and cursor the torn attempt was, and nothing in the paint
        // reads the cache recovery dropped -- so the rebuild opens with
        // exactly the bytes the terminal already took and then finishes them.
        let rebuilt = &rest[cleanup.len()..];
        assert!(
            rebuilt.starts_with(prefix) && rebuilt.len() > prefix.len(),
            "the rebuild is not the vector the tear was of: {text:?}"
        );
        let rebuilt = String::from_utf8_lossy(rebuilt).into_owned();
        assert_eq!(
            rebuilt.matches("\u{1b}[?2026h\u{1b}[?25l").count(),
            1,
            "more than one rebuild was written, so more than one attempt was made: {text:?}"
        );
        assert!(
            rebuilt.ends_with("\u{1b}[?2026l\u{1b}[?25h"),
            "the rebuild did not close its frame: {rebuilt:?}"
        );
        assert!(
            rebuilt.contains("\u{1b}[2J") && rebuilt.contains("Permission needed"),
            "the rebuild is not a whole repaint of the question: {rebuilt:?}"
        );
        assert!(
            !text.contains("\u{1b}[?1049"),
            "recovering a repaint moved the terminal between its planes: {text:?}"
        );
        assert!(band.on_alternate(), "recovery lost the plane it was on");
        assert!(
            failures.pending_recovery,
            "a recovered tear does not owe the next tick a verified repaint"
        );
        assert!(
            failures.began.is_some() && failures.first.is_some(),
            "the tear was not spent on the budget the way a refused write is"
        );
    }

    #[test]
    fn a_refused_repaint_of_the_owned_plane_is_still_counted_and_offered_again() {
        // The two roads that moved no byte are not this unit's: a refusal and
        // a zero-progress write leave the screen as it was, so the repaint is
        // owed again under the budget -- and no cleanup vector is ever written
        // for a screen nothing reached.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();
        on_the_alternate_plane(&mut shell, &mut band, &mut out, &mut failures);

        let mut screen = FlakyScreen {
            refusals: 1,
            kind: io::ErrorKind::WouldBlock,
            written: Vec::new(),
        };
        a_repaint_of_the_owned_plane(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            Instant::now(),
        )
        .expect("a refused repaint is counted, not fatal");
        assert!(
            screen.written.is_empty(),
            "a refused repaint put bytes on the wire"
        );
        assert!(
            !failures.pending_recovery,
            "a write that moved no byte was treated as a recovered tear"
        );

        commit_frame(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the repaint offered again lands");
        let written = String::from_utf8_lossy(&screen.written).into_owned();
        assert!(
            written.contains("Permission needed"),
            "the refused repaint was not offered again: {written:?}"
        );
        assert!(
            !written.contains(super::super::check::RECOVERY_CLEANUP),
            "a cleanup vector was written for a screen nothing reached: {written:?}"
        );
        assert!(
            failures.began.is_none(),
            "the repaint that landed did not mend the budget"
        );
    }

    #[test]
    fn a_torn_alternate_repaint_whose_cleanup_vector_is_refused_ends_the_session_naming_the_tear() {
        // Cleanup, specifically: `IrrecoverablyTorn` takes the prefix and then
        // refuses everything, the fixed cleanup vector included -- and
        // `offered` says the cleanup was the last vector it was asked for, so
        // no rebuild was attempted behind a cleanup that never landed.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();
        on_the_alternate_plane(&mut shell, &mut band, &mut out, &mut failures);

        let mut screen = IrrecoverablyTorn::taking(ALTERNATE_TEAR);
        let err = a_repaint_of_the_owned_plane(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            Instant::now(),
        )
        .expect_err("a cleanup vector the screen refuses ends the session, not just the tick");

        let text = err.to_string();
        assert!(
            text.contains(&format!("accepted {ALTERNATE_TEAR} bytes")),
            "the original tear's own accepted count was lost: {text}"
        );
        assert!(
            text.contains("could not be recovered"),
            "the error does not say a recovery was attempted and failed: {text}"
        );
        assert_eq!(
            screen.offered.len(),
            2,
            "a vector was offered after the refused cleanup, so a rebuild was attempted too: \
             {:?}",
            screen.offered
        );
        assert_eq!(
            screen.offered[1],
            super::super::check::RECOVERY_CLEANUP.as_bytes(),
            "the second vector offered was not the fixed cleanup vector"
        );
        assert_eq!(
            screen.written.len(),
            ALTERNATE_TEAR,
            "the cleanup put bytes on the screen before it was refused: {:?}",
            String::from_utf8_lossy(&screen.written)
        );
        assert_eq!(
            reported(&err)["reason"],
            "partial",
            "an alternate repaint that could not be recovered was not recorded as a tear"
        );
    }

    #[test]
    fn a_torn_alternate_repaint_recovered_by_cleanup_but_lost_on_the_rebuild_ends_the_session() {
        // Rebuild, specifically: the cleanup vector lands, and the repaint
        // written right behind it does not.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();
        on_the_alternate_plane(&mut shell, &mut band, &mut out, &mut failures);

        let mut screen = HealsOnlyForTheCleanupVector::taking(ALTERNATE_TEAR);
        let err = a_repaint_of_the_owned_plane(
            &mut shell,
            &mut band,
            &mut screen,
            &mut failures,
            Instant::now(),
        )
        .expect_err("a rebuild the screen refuses after a landed cleanup ends the session");

        let text = err.to_string();
        assert!(
            text.contains(&format!("accepted {ALTERNATE_TEAR} bytes")),
            "the original tear's own accepted count was lost: {text}"
        );
        assert!(
            text.contains("could not be recovered"),
            "the error does not say a recovery was attempted and failed: {text}"
        );
        assert_eq!(
            screen.stage, 2,
            "the cleanup vector was not the one vector that actually landed"
        );
        assert_eq!(reported(&err)["reason"], "partial");
    }

    #[test]
    fn a_recovered_alternate_tick_grants_no_readiness_and_the_next_tick_forces_a_repaint_that_does()
    {
        // The readiness half. The recovered tick writes a whole, correct
        // question -- and still mints no receipt, because the only frame that
        // may grant one is a frame this loop verifies on its own account. The
        // tick after it is the one that does, and it has to be a **real**
        // repaint: recovery left the cache describing exactly what the rebuild
        // painted, so without something forcing the write the next repaint
        // would be the empty "screen already holds this" one, which keeps a
        // receipt and never mints one -- a question nobody could say yes to.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();
        on_the_alternate_plane(&mut shell, &mut band, &mut out, &mut failures);
        assert!(
            shell.approval_ready(crate::tui::approval_readiness::ApprovalId(1)),
            "the question was never answerable, so losing readiness below proves nothing"
        );

        let mut torn = TornScreen::taking(ALTERNATE_TEAR);
        a_repaint_of_the_owned_plane(
            &mut shell,
            &mut band,
            &mut torn,
            &mut failures,
            Instant::now(),
        )
        .expect("a torn repaint is recovered in one call");
        shell.reconcile_approval();
        assert!(
            !shell.approval_ready(crate::tui::approval_readiness::ApprovalId(1)),
            "a recovered tear granted a receipt on the tick it tore on"
        );

        // No input and no new content: the next tick is driven by the reasons
        // the torn attempt re-armed, and by nothing this case does by hand.
        out.written.clear();
        out.calls = 0;
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the tick after a recovered tear");
        let written = String::from_utf8_lossy(&out.written).into_owned();
        assert_eq!(
            out.calls, 1,
            "the tick after a recovered tear was not one real repaint: {written:?}"
        );
        assert!(
            written.contains("\u{1b}[2J") && written.contains("Permission needed"),
            "the forced repaint is not a whole repaint of the question: {written:?}"
        );
        shell.reconcile_approval();
        assert!(
            shell.approval_ready(crate::tui::approval_readiness::ApprovalId(1)),
            "the verified repaint after a recovered tear still did not grant readiness"
        );
        assert!(
            !failures.pending_recovery && failures.began.is_none() && failures.first.is_none(),
            "the verified repaint did not give the budget back"
        );
    }

    #[test]
    fn a_tear_on_the_owned_plane_after_the_budget_ran_out_is_fatal_with_no_recovery_attempt() {
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();
        on_the_alternate_plane(&mut shell, &mut band, &mut out, &mut failures);
        let t0 = Instant::now();

        // The run's first failure, of a kind and errno no tear shares.
        a_repaint_of_the_owned_plane(
            &mut shell,
            &mut band,
            &mut RefusesFromTheFirstByte,
            &mut failures,
            t0,
        )
        .expect("the first failure of a run never ends the session");
        assert_eq!(
            failures.first.as_ref().map(io::Error::kind),
            Some(io::ErrorKind::PermissionDenied),
            "the fixture this case depends on did not start the budget the way it expects"
        );

        // The same repaint, still owed, torn at the first failure's clock plus
        // the whole budget: spent before this tear arrives, so no cleanup and
        // no rebuild may be offered, and the session ends on the tear's own
        // error rather than on the run's first.
        let mut tear = TornScreen::taking(ALTERNATE_TEAR);
        let err = commit_frame(
            &mut shell,
            &mut band,
            &mut tear,
            &mut failures,
            t0 + FRAME_BUDGET,
            Reconciled,
        )
        .expect_err("a tear past the budget is fatal");
        assert_eq!(
            err.kind(),
            io::ErrorKind::BrokenPipe,
            "the session left with the run's first failure instead of the tear: {err}"
        );
        assert!(
            err.to_string()
                .contains(&format!("accepted {ALTERNATE_TEAR} bytes")),
            "the tear's own accepted count was lost: {err}"
        );
        assert_eq!(
            tear.written.len(),
            ALTERNATE_TEAR,
            "a cleanup or rebuild was offered to an already-spent budget: {:?}",
            String::from_utf8_lossy(&tear.written)
        );
        assert_eq!(reported(&err)["reason"], "partial");
    }

    #[test]
    fn a_second_tear_on_the_owned_plane_before_a_verified_repaint_still_exhausts_the_budget() {
        // A screen that keeps tearing is not a screen that keeps working:
        // every recovered tear is spent on the clock the first one started,
        // so a third one at that clock plus the budget ends the session.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();
        on_the_alternate_plane(&mut shell, &mut band, &mut out, &mut failures);
        let t0 = Instant::now();

        a_repaint_of_the_owned_plane(
            &mut shell,
            &mut band,
            &mut TornScreen::taking(ALTERNATE_TEAR),
            &mut failures,
            t0,
        )
        .expect("the first tear is recovered");
        let began = failures
            .began
            .expect("the tear did not start the budget's clock");

        // The tick the recovery forces, torn too: a second failure, not a
        // verified repaint, so it may not touch the clock.
        let mut second = TornScreen::taking(ALTERNATE_TEAR);
        commit_frame(
            &mut shell,
            &mut band,
            &mut second,
            &mut failures,
            t0,
            Reconciled,
        )
        .expect("the second tear is recovered in the same call, as the first was");
        assert!(
            String::from_utf8_lossy(&second.written)
                .contains(super::super::check::RECOVERY_CLEANUP),
            "the tick behind a recovery wrote nothing to tear, so this case proves nothing"
        );
        assert_eq!(
            failures.began,
            Some(began),
            "a second tear before any verified repaint reset the budget's clock"
        );
        assert!(
            failures.pending_recovery,
            "a recovered second tear must still owe the next tick a verified repaint"
        );

        let err = a_repaint_of_the_owned_plane(
            &mut shell,
            &mut band,
            &mut TornScreen::taking(ALTERNATE_TEAR),
            &mut failures,
            began + FRAME_BUDGET,
        )
        .expect_err("a third tear at the first tear's clock plus the whole budget is fatal");
        assert_eq!(
            err.kind(),
            io::ErrorKind::BrokenPipe,
            "the third tear was not charged against the first tear's own clock: {err}"
        );
    }

    #[test]
    fn a_torn_frame_that_takes_the_plane_is_still_fatal_with_no_recovery_attempt() {
        // The boundary of the recovery above, pinned from the other side: the
        // `1049h` frame is a plane transition, and a terminal that took part
        // of one may be showing either buffer -- no rebuild is right on both.
        // `TornScreen` heals right after the tear, so a cleanup or a rebuild
        // offered here would land and show up in `written`.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the first frame");
        shell.apply(a_change_too_big_for_the_band());

        let mut torn = TornScreen::taking(ALTERNATE_TEAR);
        let err = commit_frame(
            &mut shell,
            &mut band,
            &mut torn,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect_err("a torn plane transition ends the session");
        let written = String::from_utf8_lossy(&torn.written).into_owned();
        assert!(
            written.starts_with(ENTERS_ALTERNATE) && torn.written.len() == ALTERNATE_TEAR,
            "the torn vector was not the frame that takes the plane, or something followed it: \
             {written:?}"
        );
        assert!(
            !err.to_string().contains("could not be recovered"),
            "a recovery was attempted on a plane transition: {err}"
        );
        assert_eq!(reported(&err)["reason"], "partial");
    }

    #[test]
    fn a_torn_frame_that_gives_the_plane_back_is_still_fatal_with_no_recovery_attempt() {
        // The other transition: the `1049l` restore, which leaves the terminal
        // on whichever buffer the fragment did -- the same reason, and the
        // same road out.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();
        on_the_alternate_plane(&mut shell, &mut band, &mut out, &mut failures);
        shell.route_bytes(b"3");
        assert_eq!(
            shell.screen_owner(),
            ScreenOwner::Primary,
            "the answer did not give the plane back, so this case proves nothing"
        );

        let mut torn = TornScreen::taking(ALTERNATE_TEAR);
        let err = commit_frame(
            &mut shell,
            &mut band,
            &mut torn,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect_err("a torn plane transition ends the session");
        let written = String::from_utf8_lossy(&torn.written).into_owned();
        assert!(
            written.starts_with(LEAVES_ALTERNATE) && torn.written.len() == ALTERNATE_TEAR,
            "the torn vector was not the restore, or something followed it: {written:?}"
        );
        assert!(
            !err.to_string().contains("could not be recovered"),
            "a recovery was attempted on a plane transition: {err}"
        );
        assert_eq!(reported(&err)["reason"], "partial");
    }

    #[test]
    fn a_resume_after_a_recovered_alternate_tear_takes_the_plane_again_in_one_write() {
        // What recovery may not disturb: the primary plane's own records. The
        // torn repaint and its cleanup never left the borrowed plane, so the
        // buffer the terminal saved -- and the caret it saved with it -- are
        // exactly what they were, and a resume at this question still takes
        // the plane back in **one** write rather than first painting a band
        // onto a buffer nothing tore.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();
        on_the_alternate_plane(&mut shell, &mut band, &mut out, &mut failures);
        a_repaint_of_the_owned_plane(
            &mut shell,
            &mut band,
            &mut TornScreen::taking(ALTERNATE_TEAR),
            &mut failures,
            Instant::now(),
        )
        .expect("a torn repaint is recovered in one call");

        band.plane_given_back();
        shell.render.request(Reason::ExternalDamage);
        out.written.clear();
        out.calls = 0;
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the frame the resume asked for");
        let written = String::from_utf8_lossy(&out.written).into_owned();
        assert_eq!(
            out.calls, 1,
            "the plane was not taken back in one write: {written:?}"
        );
        assert!(
            written.starts_with(ENTERS_ALTERNATE) && written.contains("Permission needed"),
            "the resume did not take the plane and paint the question on it: {written:?}"
        );
        assert!(
            band.on_alternate(),
            "the loop did not record the retaken plane"
        );
    }

    #[test]
    fn a_resume_takes_the_approval_plane_again_before_it_paints_anything_on_it() {
        // The one path on which the terminal changes plane without a frame
        // saying so. A `SIGTSTP` at a question runs `signals`'s
        // `stop_for_job_control`, which writes the abnormal restore --
        // `1049l` unconditionally (`term::abnormal_restore`) -- and stops the process on
        // the user's own screen. The resume re-announces the mode set
        // (`super::resume`), and that carries **no** `1049h`.
        //
        // So on the first tick after a resume the session still owns the
        // question and the terminal is on the normal buffer. A loop that read
        // only its own record would take the `(true, Approval)` arm and either
        // write nothing at all -- the screen "already holds this" -- leaving the
        // user staring at a shell with no band and no question, or erase and
        // repaint the whole approval screen **onto the user's own buffer**.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();
        on_the_alternate_plane(&mut shell, &mut band, &mut out, &mut failures);

        // What `collect_facts` does on the tick a resume is noticed, minus the
        // real `termios` and the real standard output: the handler gave the
        // plane back, and the screen is the shell's to describe now.
        band.plane_given_back();
        shell.render.request(Reason::ExternalDamage);

        out.written.clear();
        out.calls = 0;
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the frame the resume asked for");

        let written = String::from_utf8_lossy(&out.written).into_owned();
        assert!(
            written.starts_with(ENTERS_ALTERNATE),
            "the plane was not taken again before anything was painted: {written:?}"
        );
        assert!(
            written.contains("Permission needed"),
            "the question was not painted back onto the plane: {written:?}"
        );
        // And the erase that opens an alternate paint is inside the plane it
        // belongs to, never on the buffer the user was just given back.
        let took = written.find(ENTERS_ALTERNATE).expect("the enter");
        let erased = written.find("\u{1b}[2J").expect("the erase");
        assert!(
            took < erased,
            "the whole screen was erased on the user's own buffer: {written:?}"
        );
        assert!(
            band.on_alternate(),
            "the loop did not record the retaken plane"
        );
    }

    #[test]
    fn a_continue_no_handler_answered_takes_no_plane_back() {
        // `SIGCONT`'s handler sets the resume flag for **any** continue: a
        // `SIGSTOP`, which is uncatchable and runs no handler at all, and an
        // operator's bare `kill -CONT` on a process that was never stopped, as
        // well as the `SIGTSTP` this session handles (`signals.rs`'s own
        // `Held::stopped_before_the_session_began` says so). On those two the
        // terminal is exactly where it was -- still on the approval plane,
        // because no `1049l` was ever written.
        //
        // Re-entering raw mode and re-announcing the mode set for one of them
        // costs a mode set and is idempotent. Taking the plane again is not:
        // `1049h` saves the normal buffer over the save holding the user's real
        // screen, and leaves the session two enters to one leave.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();
        on_the_alternate_plane(&mut shell, &mut band, &mut out, &mut failures);

        // A continue that no handler answered: the resume flag is set and the
        // plane was never given back.
        adopt_resume(&mut shell, &mut band, false);
        assert!(
            band.on_alternate(),
            "a continue nothing restored took the plane away from the band"
        );

        out.written.clear();
        out.calls = 0;
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the frame after a continue");

        let written = String::from_utf8_lossy(&out.written).into_owned();
        assert!(
            !written.contains(ENTERS_ALTERNATE),
            "a plane that was never given back was taken a second time: {written:?}"
        );
    }

    #[test]
    fn a_continue_a_handler_did_answer_takes_the_plane_back() {
        // The other half, so the gate is a gate rather than an off switch: the
        // `SIGTSTP` this session handles really does write `1049l` on its way
        // down (`signals.rs`'s `stop_for_job_control`), so the plane really is
        // the terminal's again and has to be taken back.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();
        on_the_alternate_plane(&mut shell, &mut band, &mut out, &mut failures);

        adopt_resume(&mut shell, &mut band, true);
        assert!(
            !band.on_alternate(),
            "the band was not told the handler gave the plane back"
        );

        out.written.clear();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the frame the resume asked for");
        let written = String::from_utf8_lossy(&out.written).into_owned();
        assert!(
            written.starts_with(ENTERS_ALTERNATE),
            "the plane a handler gave back was not taken again: {written:?}"
        );
    }

    #[test]
    fn the_event_loop_issues_exactly_one_emit_for_the_restore_frame() {
        // The invariant this seam exists for. Two vectors is two presentations
        // on a terminal that does not implement synchronized output: the plane
        // given back, and then -- a scheduler quantum later -- the band.
        //
        // **Vectors, not syscalls.** The seam counts what this loop decides to
        // offer; a kernel that takes one vector in three short writes has not
        // made the loop write twice, and the case that pins *that* difference
        // lives with the counting itself (`super::super::deliver`).
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();
        on_the_alternate_plane(&mut shell, &mut band, &mut out, &mut failures);

        shell.route_bytes(b"3");
        assert_eq!(
            shell.screen_owner(),
            ScreenOwner::Primary,
            "the answer did not give the plane back"
        );
        out.written.clear();
        out.calls = 0;
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the frame that gives the plane back");

        let written = String::from_utf8_lossy(&out.written).into_owned();
        assert_eq!(
            out.calls, 1,
            "the restore was offered as {} vectors: {written:?}",
            out.calls
        );
        assert!(
            written.starts_with(LEAVES_ALTERNATE),
            "the restore did not lead with the leave: {written:?}"
        );
        assert!(
            written.contains(COMPOSER_MARKER),
            "the restore gave the plane back and painted no band: {written:?}"
        );
        assert!(
            !band.on_alternate(),
            "the loop still believes it is on the plane it gave back"
        );
    }

    #[test]
    fn restoration_never_shows_an_intermediate_blank_grid() {
        // Every snapshot a terminal can take between the leave and the repaint
        // is one this loop never produces: the two are one vector, so there is
        // no moment at which this session has given the plane back and not
        // painted the band. Asserted as the byte fact that makes it true --
        // one emit, and the band inside it, after the leave.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();
        on_the_alternate_plane(&mut shell, &mut band, &mut out, &mut failures);

        shell.route_bytes(b"1");
        out.written.clear();
        out.calls = 0;
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the frame that gives the plane back");

        let written = String::from_utf8_lossy(&out.written).into_owned();
        assert_eq!(out.calls, 1);
        let leaves = written.find(LEAVES_ALTERNATE).expect("the leave");
        let band_at = written.find(COMPOSER_MARKER).expect("the band");
        assert!(
            leaves < band_at,
            "the band was painted on the plane being left: {written:?}"
        );
    }

    #[test]
    fn normal_exit_while_alternate_is_owned_restores_the_primary() {
        // A session can end with a question still up -- a `Fatal` from the
        // runtime, a supervisor's `SIGTERM` answered by the drain -- and the
        // exit is then the only thing left that can give the plane back. It
        // happens before the drain writes anything, because everything the
        // drain paints belongs on the primary plane.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();
        on_the_alternate_plane(&mut shell, &mut band, &mut out, &mut failures);
        out.written.clear();
        out.calls = 0;

        let broken = shut_down(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            true,
            Shutdown {
                reconcile: |_, _| Ok(Reconciled),
                drain: |taken| {
                    taken(UiEvent::TurnEnded {
                        failure: Some("WHY-THE-TURN-ENDED".to_string()),
                    });
                },
                size: || panic!("an exit with no winch outstanding measured the screen"),
            },
        );

        assert!(broken.is_none(), "the screen refused: {broken:?}");
        let written = String::from_utf8_lossy(&out.written).into_owned();
        let leaves = written.find(LEAVES_ALTERNATE).expect("the leave");
        let drained_at = written
            .find("WHY-THE-TURN-ENDED")
            .expect("the drain's own row");
        assert!(
            leaves < drained_at,
            "the exit painted the drain's rows on the plane it had not given back: {written:?}"
        );
        assert_eq!(
            written.matches(LEAVES_ALTERNATE).count(),
            1,
            "the exit left the alternate screen more than once: {written:?}"
        );
        assert!(
            !band.on_alternate(),
            "the exit left the session on the other plane"
        );
        assert_eq!(
            shell.screen_owner(),
            ScreenOwner::Primary,
            "the exit gave the screen back and did not say so"
        );
    }

    #[test]
    fn an_exit_that_never_took_the_other_plane_writes_no_leave_at_all() {
        // The bound on the rule above. A `1049l` written by every exit would
        // reset an alternate screen the session never entered, which on a
        // terminal that models one swaps in a buffer the user was not looking
        // at -- and that is what `term::RESTORE` deliberately omits.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();
        shell.apply(UiEvent::Delta("ORDINARY-TAIL".to_string()));
        shell.apply(UiEvent::TurnEnded { failure: None });

        let broken = shut_down(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            true,
            Shutdown {
                reconcile: |_, _| Ok(Reconciled),
                drain: |_taken| {},
                size: || panic!("an exit with no winch outstanding measured the screen"),
            },
        );

        assert!(broken.is_none(), "the screen refused: {broken:?}");
        let written = String::from_utf8_lossy(&out.written).into_owned();
        assert!(
            !written.contains(LEAVES_ALTERNATE),
            "the exit reset an alternate screen it never entered: {written:?}"
        );
    }

    #[test]
    fn a_resize_while_the_other_plane_is_owned_repaints_it_at_the_size_it_now_has() {
        // The alternate screen is the whole terminal, so a screen that changed
        // size is a screen every row of it is now at the wrong coordinates on.
        // And the return recomputes the primary: the band is solved from the
        // geometry the resize adopted, not from the one the question arrived
        // under.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();
        on_the_alternate_plane(&mut shell, &mut band, &mut out, &mut failures);

        let now = Instant::now();
        shell.render.mark_resize(now);
        let asked = std::cell::Cell::new(0usize);
        resolve_resize(
            &mut shell,
            &mut band,
            now + RESIZE_DEBOUNCE + Duration::from_millis(1),
            sized((30, 100), &asked),
        );
        assert_eq!(asked.get(), 1, "the resize was never measured");
        out.written.clear();
        out.calls = 0;
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the repaint on the other plane");

        let written = String::from_utf8_lossy(&out.written).into_owned();
        assert!(
            !written.contains(ENTERS_ALTERNATE),
            "a repaint took a plane it was already on: {written:?}"
        );
        assert!(
            written.contains("\u{1b}[30;1H"),
            "the alternate screen was not repainted to the screen's last row: {written:?}"
        );

        shell.route_bytes(b"3");
        out.written.clear();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the frame that gives the plane back");
        let written = String::from_utf8_lossy(&out.written).into_owned();
        assert!(
            written.contains("\u{1b}[30;1H"),
            "the band came back at the coordinates of the screen that was: {written:?}"
        );
    }

    #[test]
    fn nothing_the_primary_plane_owes_is_written_onto_the_other_one() {
        // A document append is a **scroll** of whatever plane it lands on, and
        // what leaves the top of the alternate screen is gone: the terminal
        // gives that buffer back on the way out. So the rows the document is
        // owed stay owed, exactly as they do on a screen no band fits on.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();
        on_the_alternate_plane(&mut shell, &mut band, &mut out, &mut failures);

        shell.apply(UiEvent::Delta("ANSWER-TEXT-WHILE-DECIDING".to_string()));
        shell.flush_paced();
        out.written.clear();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("a frame on the other plane");
        let written = String::from_utf8_lossy(&out.written).into_owned();
        assert!(
            !written.contains("ANSWER-TEXT-WHILE-DECIDING"),
            "the document was appended to the plane it does not live on: {written:?}"
        );

        // And it is owed rather than dropped: the answer arrives on the primary
        // plane the moment the question gives it back.
        shell.route_bytes(b"3");
        out.written.clear();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the frame that gives the plane back");
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the frame after it");
        let written = String::from_utf8_lossy(&out.written).into_owned();
        assert!(
            written.contains("ANSWER-TEXT-WHILE-DECIDING"),
            "the document rows a question held back were dropped: {written:?}"
        );
    }

    // --- P3-WRAP: the shipped painter, measured -----------------------------
    //
    // `.prd/tui-phase2/loop.md:127` re-defers transcript wrap memoization
    // until "a benchmark exceeds 8 ms/frame at 80x24 or 32 ms/frame at
    // 300x200 ... run that benchmark on the shipped painter; below the
    // threshold the memoization is work with no receipt". The existing
    // `check::tests::a_preflight_costs_a_small_fraction_of_one_frames_budget`
    // is not that benchmark: it times `check::preflight` alone, against a
    // vector it builds by hand from a `Grid`, and never calls
    // `Shell::write_transcript`, never reaches `Transcript::prepare_push` (the
    // wrap this row is actually about) and never reaches `commit_band`. What
    // follows drives `commit_frame` -- the function a real session calls --
    // with a `Vec`-backed counting [`Sink`] rather than a real descriptor, so
    // what is measured is this crate's own wrap/append/preflight/diff work and
    // not a `write(2)`'s latency.
    //
    // No line below compares a duration to the threshold. The row says "run
    // that benchmark", not "gate the build on it": a hard ceiling here would
    // fail on whatever machine happens to run it slower (`editor::tests`'
    // `an_edit_and_a_submit_stay_inside_the_ceiling_on_this_machine` takes the
    // same `#[ignore]` stance, for the same reason), and it would quietly
    // become the RED half of a memoization fix nobody has decided to build
    // yet. This is a receipt to read against the PRD row by hand, not a gate.
    //
    // It is also not a claim that every input this session can see is bounded
    // by these numbers: five workloads, two geometries, one text shape apiece.
    // A different shape (many short finished lines, a deeply wrapped CJK
    // line, ...) is not measured here and this benchmark says nothing about
    // it.

    /// A `Vec<u8>` and a call count -- what a fake [`Sink`] needs to be, so
    /// that what a sample's clock includes is this crate's own work and
    /// nothing a real descriptor could stall on.
    struct CountingSink {
        written: Vec<u8>,
        calls: usize,
    }

    impl CountingSink {
        fn new() -> Self {
            Self {
                written: Vec::new(),
                calls: 0,
            }
        }

        /// Back to empty, so a sample's assertions and byte counts are about
        /// *this* sample's own output and nothing an earlier sample left
        /// behind. Called outside every sample's clock, never inside it: a
        /// real `Sink` never accumulates across frames the way an unreset
        /// fake one would, so leaving this call inside the timed window would
        /// measure a `Vec`'s amortized growth instead of the painter.
        fn reset(&mut self) {
            self.written.clear();
            self.calls = 0;
        }
    }

    impl Sink for CountingSink {
        fn emit(&mut self, bytes: &[u8]) -> Result<(), Emit> {
            self.calls += 1;
            self.written.extend_from_slice(bytes);
            Ok(())
        }
    }

    /// Whether `needle` appears anywhere in `haystack`, byte for byte.
    ///
    /// The falsification device every sample below is built around: the
    /// marker is unique to the sample that produced it, so a painter that got
    /// memoized into producing nothing -- or the wrong thing -- fails this
    /// rather than only reading fast.
    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        !needle.is_empty()
            && haystack
                .windows(needle.len())
                .any(|window| window == needle)
    }

    /// `frame.rs`'s own `ERASE_LINE` (`frame.rs:102`) is private to that
    /// module, so this is a test-only copy of the same three bytes -- the
    /// escape `place()` (`frame.rs:2734-2772`) writes once per document row,
    /// and `grid.rs`'s band-diff painter (`grid.rs:47`) writes the identical
    /// bytes for its own reasons, so counting this in a sample's output
    /// bounds "rows repainted this tick" for the document *and* the band
    /// together, not the document alone.
    const ERASE_LINE: &[u8] = b"\x1b[K";

    /// min/median/p95/max of one workload's samples. There is no acceptance
    /// bound attached to this type on purpose -- see the section comment
    /// above.
    #[derive(Debug)]
    struct Stats {
        min: Duration,
        median: Duration,
        p95: Duration,
        max: Duration,
    }

    /// Sorts `samples` and reads the three named percentiles out of them by
    /// index, in integer arithmetic: nothing here is worth a float.
    fn stats(mut samples: Vec<Duration>) -> Stats {
        samples.sort();
        let last = samples.len() - 1;
        let at = |permille: usize| samples[last * permille / 1000];
        Stats {
            min: samples[0],
            median: at(500),
            p95: at(950),
            max: samples[last],
        }
    }

    /// A handful of unmeasured warmup calls, then the samples the report is
    /// built from -- bounded on both sides, because this is a receipt read
    /// once by a human and not a suite that pays for a thousand iterations on
    /// every `cargo test`.
    const WARMUP: usize = 5;
    const SAMPLES: usize = 30;

    fn measure(mut sample: impl FnMut(usize) -> Duration) -> Stats {
        for i in 0..WARMUP {
            sample(i);
        }
        let mut samples = Vec::with_capacity(SAMPLES);
        for i in 0..SAMPLES {
            samples.push(sample(WARMUP + i));
        }
        stats(samples)
    }

    /// A shell and band solved for `(rows, cols)`, with the one frame every
    /// session's first tick owes already landed and cleared from the sink --
    /// so what a sample measures is the steady-state cost of one more tick,
    /// the shape every tick after the first really has, not the whole-band
    /// repaint every session pays exactly once.
    fn painter_at(rows: u16, cols: u16) -> (Fixture, Band, CountingSink, FrameFailures) {
        let mut shell = shell();
        let mut band = Band::new();
        if (rows, cols) != (shell.geometry.rows, shell.geometry.cols) {
            adopt_resize(&mut shell, &mut band, || (rows, cols));
        }
        let mut out = CountingSink::new();
        let mut failures = FrameFailures::default();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the untimed baseline frame");
        out.reset();
        (shell, band, out, failures)
    }

    /// The control: a tick with nothing owed. Reported for scale beside the
    /// other four -- **not** used, alone or otherwise, to accept or reject the
    /// painter: an idle tick doing anything close to `commit_band`'s real work
    /// only proves this fixture is broken.
    fn run_idle(rows: u16, cols: u16) -> Stats {
        let (mut shell, mut band, mut out, mut failures) = painter_at(rows, cols);
        measure(|_i| {
            out.reset();
            let started = Instant::now();
            shell.settle_input(started);
            shell.settle_band(started);
            commit_frame(
                &mut shell,
                &mut band,
                &mut out,
                &mut failures,
                started,
                Reconciled,
            )
            .expect("an idle tick");
            let elapsed = started.elapsed();
            assert!(
                out.calls == 0 && out.written.is_empty(),
                "an idle tick wrote {} call(s), {} byte(s) -- this fixture owes \
                 something it should not: {:?}",
                out.calls,
                out.written.len(),
                String::from_utf8_lossy(&out.written)
            );
            elapsed
        })
    }

    /// One keystroke into the composer: band assembly with nothing owed on
    /// the document side. Isolates what `commit_band` alone costs from what
    /// the transcript's wrap adds on top of it.
    fn run_band_dirty(rows: u16, cols: u16) -> Stats {
        let (mut shell, mut band, mut out, mut failures) = painter_at(rows, cols);
        measure(|i| {
            // Backspace the previous sample's character and type this one, so
            // the composer's own content stays one character wide for every
            // sample rather than growing across the run.
            let ch = (b'a' + (i % 26) as u8) as char;
            let keys = format!("{}{ch}", '\u{7f}');
            out.reset();
            let started = Instant::now();
            shell.route_bytes(keys.as_bytes());
            shell.settle_input(started);
            shell.settle_band(started);
            commit_frame(
                &mut shell,
                &mut band,
                &mut out,
                &mut failures,
                started,
                Reconciled,
            )
            .expect("a band-dirty tick");
            let elapsed = started.elapsed();
            assert!(
                out.calls > 0 && !out.written.is_empty(),
                "a band-dirty tick produced no bytes at all"
            );
            assert!(
                contains(&out.written, ch.to_string().as_bytes()),
                "the keystroke {ch:?} never reached the painted bytes: {:?}",
                String::from_utf8_lossy(&out.written)
            );
            elapsed
        })
    }

    /// A normal streamed delta: a few dozen characters, the shape a
    /// token-by-token provider stream really arrives in, landing on a tail
    /// nowhere near the retention cap. The line is never ended, so this is
    /// mid-stream, not a finished paragraph.
    fn run_finite_chunk(rows: u16, cols: u16) -> Stats {
        let (mut shell, mut band, mut out, mut failures) = painter_at(rows, cols);
        measure(|i| {
            let marker = format!("chunk-{i:04}-");
            let text = format!("{marker}the quick brown fox jumps over the lazy dog ");
            out.reset();
            let started = Instant::now();
            shell.write_transcript(&text);
            shell.settle_input(started);
            shell.settle_band(started);
            commit_frame(
                &mut shell,
                &mut band,
                &mut out,
                &mut failures,
                started,
                Reconciled,
            )
            .expect("a finite-chunk tick");
            let elapsed = started.elapsed();
            assert!(
                out.calls > 0 && !out.written.is_empty(),
                "a finite-chunk tick produced no bytes at all"
            );
            assert!(
                contains(&out.written, marker.as_bytes()),
                "the chunk {marker:?} never reached the painted bytes: {:?}",
                String::from_utf8_lossy(&out.written)
            );
            elapsed
        })
    }

    /// A finished line: text followed by `end_transcript_line`, the shape a
    /// completed sentence or paragraph lands in. Two queued operations
    /// (`Push` then `EndLine`), drained by the one `commit_document` call
    /// inside the timed `commit_frame`.
    fn run_completed_line(rows: u16, cols: u16) -> Stats {
        let (mut shell, mut band, mut out, mut failures) = painter_at(rows, cols);
        measure(|i| {
            let marker = format!("line-{i:04}-done");
            let text = format!("{marker} a finished sentence lands as one row. ");
            out.reset();
            let started = Instant::now();
            shell.write_transcript(&text);
            shell.end_transcript_line();
            shell.settle_input(started);
            shell.settle_band(started);
            commit_frame(
                &mut shell,
                &mut band,
                &mut out,
                &mut failures,
                started,
                Reconciled,
            )
            .expect("a completed-line tick");
            let elapsed = started.elapsed();
            assert!(
                out.calls > 0 && !out.written.is_empty(),
                "a completed-line tick produced no bytes at all"
            );
            assert!(
                contains(&out.written, marker.as_bytes()),
                "the completed line {marker:?} never reached the painted bytes: {:?}",
                String::from_utf8_lossy(&out.written)
            );
            elapsed
        })
    }

    /// How many rows one seed push holds the streamed line at: safely under
    /// `transcript.rs:348`'s `MAX_TAIL_ROWS` (256, private to that module and
    /// pinned here as a literal for the reason every needle in this crate's
    /// tests is), and safely over either geometry's own document area, so the
    /// push a sample times always has more rows behind it than the screen can
    /// show in one frame.
    const NEAR_CAP_ROWS: usize = 250;

    /// The case the retention cap exists for: an unfinished line whose
    /// currently re-wrappable portion sits just under
    /// [`super::super::transcript`]'s `MAX_TAIL_ROWS` (256).
    ///
    /// **A single seed push does not keep it there.** Read
    /// `Transcript::prepare_push` and the `freeze` it calls before trusting
    /// otherwise: once the pushed line's row count crosses the cap, `freeze`
    /// does not pin the tail at 256 rows -- it drops every row already
    /// settled and keeps only the one still-open row (`kept = last.start` in
    /// `transcript.rs`'s `fn freeze`). A tail seeded past the cap once and
    /// never refilled collapses, after that one push, to a *one-row* re-wrap
    /// for every sample that follows -- the cheapest case this module has,
    /// not the near-cap one the PRD row is about. So every sample below
    /// re-seeds the line, untimed, back up to [`NEAR_CAP_ROWS`] before its
    /// own timed push, and then checks -- outside its own clock -- that the
    /// untimed refill actually landed exactly [`NEAR_CAP_ROWS`] committed
    /// tail rows and the timed push landed exactly one more
    /// (`Shell::tail_rows`, the transcript's own committed answer, not a
    /// repaint proxy): a tail that had silently collapsed back to a handful
    /// of rows would fail those exact counts and be caught here instead of
    /// only reading suspiciously fast. The `\x1b[K`-run count is still
    /// collected and printed per sample, but only as a diagnostic of how
    /// much settled-row reuse skipped -- it no longer carries the
    /// pass/fail.
    fn run_streaming_near_cap(rows: u16, cols: u16) -> Stats {
        let (mut shell, mut band, mut out, mut failures) = painter_at(rows, cols);
        let filler = "x".repeat(usize::from(cols) * NEAR_CAP_ROWS);
        // This geometry's real document area, from the two real inputs this
        // fixture already has -- the row count it was solved for, and
        // `Shell::band_rows`'s own length -- not a guessed constant. A push
        // whose tail genuinely has more rows than this can address at most
        // `area` document rows in one tick (`render_append`'s `shown =
        // min(settled, area)`), which is what makes it the upper bound on
        // `\x1b[K` runs below -- not a target a repaint should saturate at.
        // With settled-row reuse, a tick's actual repaint may write far
        // fewer: any settled row that already matches is omitted entirely.
        let band_rows = shell.band_rows().len();
        let area = usize::from(rows).saturating_sub(band_rows);
        // Upper bound unchanged from before settled-row reuse existed: the
        // document area's share of `ERASE_LINE` plus the band's own, plus a
        // small named slack for the one or two extra rows a push landing
        // exactly at the cap may add before its own `freeze` would fire.
        let upper = area + band_rows + 8;
        // Every sample's own `\x1b[K` count, timed samples only (`i >=
        // WARMUP`), so the distribution printed below matches the same
        // `SAMPLES` the duration stats above it are built from.
        let mut el_samples: Vec<usize> = Vec::with_capacity(SAMPLES);

        let stats = measure(|i| {
            // The untimed refill: end whatever the previous sample's small
            // push left open, then push a fresh near-cap-sized unbroken line,
            // and land both before the clock starts.
            shell.end_transcript_line();
            shell.write_transcript(&filler);
            let refill_now = Instant::now();
            shell.settle_input(refill_now);
            shell.settle_band(refill_now);
            commit_frame(
                &mut shell,
                &mut band,
                &mut out,
                &mut failures,
                refill_now,
                Reconciled,
            )
            .expect("landing the untimed near-cap refill");
            // Before the clock starts: `filler`'s length is an exact
            // multiple of `cols` with no whitespace in it at all, so it
            // hard-wraps into exactly `NEAR_CAP_ROWS` (250) committed rows
            // with none left over -- true for any `cols`, checked here
            // rather than assumed, at both this receipt's geometries (80 and
            // 300). What the assertion below the clock relies on is this one
            // landing exactly at 250, not somewhere near it.
            assert_eq!(
                shell.tail_rows(),
                NEAR_CAP_ROWS,
                "sample {i}: the untimed refill landed {} committed tail rows for a \
                 {cols}x{rows} screen, not the {NEAR_CAP_ROWS} an exact-multiple filler \
                 always wraps to",
                shell.tail_rows()
            );
            out.reset();

            let marker = format!("tail-{i:04}-");
            // The leading space matters: the filler above has no whitespace
            // in it at all, so without one the marker would join the
            // filler's trailing `x`s into a single word (`wrap.rs`: a word
            // moves whole), and that combined word is long enough to hard-
            // wrap mid-marker -- splitting it across two escaped rows and
            // breaking `contains`'s contiguous-byte match on the very first
            // sample.
            let text = format!(" {marker}more unbroken text keeps the retained tail near its cap ");
            let started = Instant::now();
            shell.write_transcript(&text);
            shell.settle_input(started);
            shell.settle_band(started);
            commit_frame(
                &mut shell,
                &mut band,
                &mut out,
                &mut failures,
                started,
                Reconciled,
            )
            .expect("a near-cap streaming tick");
            let elapsed = started.elapsed();
            // Outside the clock: the filler's last word ends exactly on the
            // last column of row 250 (checked above), so `text` -- which
            // opens with a space and is far shorter than either geometry's
            // width -- can only open one fresh row and fit inside it,
            // never zero rows and never two, at 80 or 300 columns alike.
            assert_eq!(
                shell.tail_rows(),
                NEAR_CAP_ROWS + 1,
                "sample {i}: the timed push landed {} committed tail rows for a \
                 {cols}x{rows} screen, not the {} exactly one more than the refill",
                shell.tail_rows(),
                NEAR_CAP_ROWS + 1
            );
            assert!(
                out.calls > 0 && !out.written.is_empty(),
                "a near-cap streaming tick produced no bytes at all"
            );
            assert!(
                contains(&out.written, marker.as_bytes()),
                "the near-cap chunk {marker:?} never reached the painted bytes: {:?}",
                String::from_utf8_lossy(&out.written)
            );
            let erase_line_runs = out
                .written
                .windows(ERASE_LINE.len())
                .filter(|window| *window == ERASE_LINE)
                .count();
            if i >= WARMUP {
                el_samples.push(erase_line_runs);
            }
            // Lower bound is now the loosest one that still says something:
            // at least one row -- the changed marker row itself, which is
            // never eligible for reuse -- is always repainted. The old
            // lower bound (`area` minus a small slack) assumed every
            // settled row is repainted every tick; that assumption is
            // exactly what settled-row reuse (`Grid::row_matches`,
            // `Band::render_append` in `frame.rs`) removes, so a sample
            // whose settled block already matches `target` may now legally
            // emit far fewer than `area` erases. Upper bound is unchanged.
            assert!(
                (1..=upper).contains(&erase_line_runs),
                "sample {i}: {erase_line_runs} `\\x1b[K` runs is outside \
                 [1, {upper}] for a {cols}x{rows} screen with a \
                 {band_rows}-row band ({area}-row document area)"
            );
            elapsed
        });

        // The reuse optimization's measurable effect: how far below the old,
        // now-removed lower bound (`area` minus a small slack) this receipt's
        // own emitted `\x1b[K` counts actually land, printed rather than
        // merely bounded, so a reduced count is something a reader can see
        // and not only something the loosened assertion above lets pass.
        let mut sorted = el_samples.clone();
        sorted.sort_unstable();
        let last = sorted.len().saturating_sub(1);
        let old_lower = area.saturating_sub(6);
        println!(
            "near-cap {cols}x{rows} emitted `\\x1b[K` runs per sample ({} samples, bound \
             [1, {upper}], old lower bound was {old_lower}): min={} median={} max={}",
            sorted.len(),
            sorted.first().copied().unwrap_or_default(),
            sorted.get(last / 2).copied().unwrap_or_default(),
            sorted.get(last).copied().unwrap_or_default(),
        );

        stats
    }

    /// Where the near-cap budget goes, split into the phases production
    /// data can't otherwise tell apart -- added after an independent
    /// controller reproduced [`run_streaming_near_cap`]'s 300x200 threshold
    /// crossing and asked for attribution before any optimization is
    /// considered. **Diagnostic, not a second acceptance gate**: it does not
    /// change what the main receipt above accepts, and its numbers are not
    /// meant to be subtracted against that receipt's own totals as exact
    /// causality -- this is a separate run with its own call overhead, not a
    /// decomposition of the same sample.
    ///
    /// The same [`NEAR_CAP_ROWS`]-row untimed reseed as
    /// [`run_streaming_near_cap`], so the push being split up here is the
    /// same shape that workload times as one number, broken into:
    ///
    /// * **enqueue** -- `Shell::write_transcript` queuing the text, plus
    ///   `settle_input`/`settle_band`, before anything is offered to the
    ///   terminal.
    /// * **prepare** -- the gap between calling `Shell::emit_document_front`
    ///   and this closure's own first instruction running inside it. That gap
    ///   is `Transcript::prepare_front`/`prepare_push`'s clone-and-re-wrap of
    ///   the retained tail -- the cost the PRD row is about -- plus
    ///   `Band::carry_document`, called first for the same reason
    ///   `commit_document` calls it first: this workload never grows or
    ///   shrinks the band, so that call costs nothing measurable here and is
    ///   folded into this bucket rather than broken out on its own.
    /// * **append** -- `Band::append_document` alone, timed from inside that
    ///   same closure: `check::preflight` plus the write to the counting
    ///   [`Sink`].
    /// * **band** -- `commit_band`, timed separately afterwards: composer,
    ///   divider and activity-row assembly, which this text never touches.
    ///
    /// Built beside `commit_document` rather than by calling it, because
    /// `commit_document` owns the one closure that tells prepare and append
    /// apart and there is no hook to time around it from outside. So this
    /// calls `Shell::emit_document_front` directly, with the same closure
    /// body `commit_document` uses -- `Ok(()) => Landed::All`, a `Partial`
    /// error kept as `Landed::Prefix`, anything else `Landed::None` -- which
    /// keeps the real refusal semantics rather than assuming success.
    #[test]
    #[ignore = "P3-WRAP diagnostic: release only, see xfx-painter-cost.log"]
    fn the_near_cap_tick_breaks_down_into_enqueue_prepare_append_and_band() {
        for (rows, cols) in [(24u16, 80u16), (200u16, 300u16)] {
            let (mut shell, mut band, mut out, mut failures) = painter_at(rows, cols);
            let filler = "x".repeat(usize::from(cols) * NEAR_CAP_ROWS);
            let mut enqueue = Vec::with_capacity(SAMPLES);
            let mut prepare = Vec::with_capacity(SAMPLES);
            let mut append = Vec::with_capacity(SAMPLES);
            let mut band_only = Vec::with_capacity(SAMPLES);

            for i in 0..WARMUP + SAMPLES {
                // The untimed reseed: identical in shape to
                // `run_streaming_near_cap`'s, so this closure's push lands
                // against the same near-cap tail that workload measures.
                shell.end_transcript_line();
                shell.write_transcript(&filler);
                let refill_now = Instant::now();
                shell.settle_input(refill_now);
                shell.settle_band(refill_now);
                commit_frame(
                    &mut shell,
                    &mut band,
                    &mut out,
                    &mut failures,
                    refill_now,
                    Reconciled,
                )
                .expect("landing the untimed near-cap refill");
                out.reset();

                let marker = format!("tail-{i:04}-");
                let text =
                    format!(" {marker}more unbroken text keeps the retained tail near its cap ");

                let enqueue_started = Instant::now();
                shell.write_transcript(&text);
                shell.settle_input(enqueue_started);
                shell.settle_band(enqueue_started);
                let enqueue_elapsed = enqueue_started.elapsed();

                band.carry_document(&mut out, &shell.geometry)
                    .expect("no carry is owed: the band never grew or shrank");

                let geometry = shell.geometry;
                let doc_started = Instant::now();
                let mut prepare_elapsed = Duration::ZERO;
                let mut append_elapsed = Duration::ZERO;
                let landed = shell.emit_document_front(|doc_append| {
                    prepare_elapsed = doc_started.elapsed();
                    let append_started = Instant::now();
                    let result = band.append_document(
                        &mut out,
                        doc_append.scroll,
                        &doc_append.rows,
                        &geometry,
                    );
                    append_elapsed = append_started.elapsed();
                    match result {
                        Ok(()) => Landed::All,
                        Err(emit) => {
                            if matches!(emit, Emit::Partial { .. }) {
                                Landed::Prefix(emit)
                            } else {
                                Landed::None(emit)
                            }
                        }
                    }
                });
                assert!(
                    matches!(landed, Some(Ok(()))),
                    "the near-cap push was not landed cleanly: {landed:?}"
                );

                let band_started = Instant::now();
                commit_band(&mut shell, &mut band, &mut out, &mut failures, band_started)
                    .expect("a near-cap band tick");
                let band_elapsed = band_started.elapsed();

                assert!(
                    contains(&out.written, marker.as_bytes()),
                    "the near-cap chunk {marker:?} never reached the painted bytes: {:?}",
                    String::from_utf8_lossy(&out.written)
                );

                if i >= WARMUP {
                    enqueue.push(enqueue_elapsed);
                    prepare.push(prepare_elapsed);
                    append.push(append_elapsed);
                    band_only.push(band_elapsed);
                }
            }

            for (label, samples) in [
                ("enqueue (write_transcript + settle)", enqueue),
                (
                    "prepare (Transcript::prepare_push, before the append callback runs)",
                    prepare,
                ),
                (
                    "append (Band::append_document: preflight + write-to-Vec)",
                    append,
                ),
                ("band (commit_band)", band_only),
            ] {
                let breakdown = stats(samples);
                println!(
                    "painter-cost-breakdown {cols}x{rows} {label}: {SAMPLES} samples \
                     min={:?} median={:?} p95={:?} max={:?} -- diagnostic, not summed \
                     against run_streaming_near_cap's own number (separate run, separate \
                     call overhead)",
                    breakdown.min, breakdown.median, breakdown.p95, breakdown.max
                );
            }
        }
    }

    /// The receipt itself. Ignored by default for the same reason
    /// `editor::tests`' timing case is: a debug build measures the compiler,
    /// not the code, and this is read by a human against
    /// `.prd/tui-phase2/loop.md:127`, not by CI.
    ///
    /// Run it with:
    /// `cargo test --release --lib --exact \
    ///   tui::event_loop::tests::the_shipped_painter_stays_measured_against_the_re_deferred_wrap_thresholds \
    ///   -- --ignored --nocapture`
    #[test]
    #[ignore = "P3-WRAP timing receipt: release only, see xfx-painter-cost.log"]
    fn the_shipped_painter_stays_measured_against_the_re_deferred_wrap_thresholds() {
        /// One workload's label and the function that runs it -- named so
        /// the array below is a list of these rather than a bare
        /// `fn(u16, u16) -> Stats` clippy's `type_complexity` lint reads as
        /// two nested types.
        type Workload = (&'static str, fn(u16, u16) -> Stats);
        let workloads: [Workload; 5] = [
            ("idle (control -- not an acceptance input)", run_idle),
            (
                "band-dirty (composer keystroke, no document work)",
                run_band_dirty,
            ),
            (
                "finite chunk (mid-stream delta, tail well under the cap)",
                run_finite_chunk,
            ),
            (
                "completed line (a finished paragraph lands as a row)",
                run_completed_line,
            ),
            (
                "streaming unfinished tail near its 256-row cap, reseeded to 250 rows every sample",
                run_streaming_near_cap,
            ),
        ];

        for (rows, cols, budget_ms) in [(24u16, 80u16, 8u64), (200u16, 300u16, 32u64)] {
            for (name, run) in workloads {
                let stats = run(rows, cols);
                println!(
                    "painter-cost {cols}x{rows} {name}: {SAMPLES} samples \
                     min={:?} median={:?} p95={:?} max={:?} (PRD budget {budget_ms} ms/frame, \
                     .prd/tui-phase2/loop.md:127)",
                    stats.min, stats.median, stats.p95, stats.max
                );
            }
        }
    }

    // -----------------------------------------------------------------------
    // P3-LAYOUT: one settled Shell/Band transition sequence, replayed idle
    // -----------------------------------------------------------------------
    //
    // Bounded acceptance slice (scratchpad `xfx-layout-acceptance.md`): seed
    // distinct document rows, grow a multirow draft, start a turn, ask a real
    // inline approval question, deny it, end the turn, then shrink the draft
    // back down. After each transition lands, `commit_frame` is replayed once
    // more **at the same instant**, with nothing new queued. This is a
    // no-op-on-a-settled-state check, nothing more: it says an ordinary
    // reconciliation of state that has not changed writes zero bytes and
    // leaves the geometry alone. It is **not** coverage of the `ZeroProgress`
    // write-refusal/retry path (`FlakyScreen`'s cases, elsewhere in this
    // module, own that) -- no write is ever refused here, so nothing here
    // says anything about what happens when one is.
    //
    // `frame.rs`'s own `Screen` decoder (`frame.rs`'s test module) parses only
    // `CUP` column 1 / `EL` / `LF` and no whole-band frame, is private to that
    // module, and is out of this file's ownership for this slice, so it is
    // neither extended nor exposed here. What follows checks the wire
    // directly and only as far as that lets it: each marker is asserted
    // present, in document order, in the one frame that lands it, and then
    // **not re-emitted** by any later frame that only changes the band. That
    // is weaker than preservation -- an `ED`/erase could still remove a row
    // without ever re-emitting its marker bytes, and this file cannot tell
    // the two apart from the wire alone. Proving the marker's *final* content
    // and position (as opposed to "was never written a second time") needs a
    // real screen/scrollback decode and is this acceptance's tracked next
    // step (a PTY scenario), not this one. Literal coordinates are checked
    // only where the shell exposes them directly (`Shell::cursor`,
    // `Geometry::band_top`/`divider`/`input_rows`), not by decoding painted
    // cells.

    /// The shell, band and sink one transition sequence plays out on, all at
    /// one fixed instant -- so no transition below is ever mistaken for
    /// instability caused by the clock rather than by an event.
    struct Rig {
        shell: Fixture,
        band: Band,
        out: CountingScreen,
        failures: FrameFailures,
        now: Instant,
    }

    impl std::ops::Deref for Rig {
        type Target = Fixture;
        fn deref(&self) -> &Fixture {
            &self.shell
        }
    }

    impl std::ops::DerefMut for Rig {
        fn deref_mut(&mut self) -> &mut Fixture {
            &mut self.shell
        }
    }

    impl Rig {
        fn new() -> Self {
            Self {
                shell: shell(),
                band: Band::new(),
                out: CountingScreen::default(),
                failures: FrameFailures::default(),
                now: Instant::now(),
            }
        }

        /// Settles the shell and lands one frame, and hands back what it
        /// wrote -- the shape every transition below lands with.
        fn land(&mut self) -> String {
            self.out.written.clear();
            self.out.calls = 0;
            self.shell.settle_input(self.now);
            self.shell.settle_band(self.now);
            commit_frame(
                &mut self.shell,
                &mut self.band,
                &mut self.out,
                &mut self.failures,
                self.now,
                Reconciled,
            )
            .expect("a settled frame lands");
            String::from_utf8_lossy(&self.out.written).into_owned()
        }

        /// The no-progress check every transition below runs once landed:
        /// `commit_frame` again, at the same instant and with nothing new
        /// queued, must write nothing and leave the geometry unchanged.
        fn assert_idle(&mut self, label: &str) {
            let before = self.shell.geometry;
            self.out.written.clear();
            self.out.calls = 0;
            commit_frame(
                &mut self.shell,
                &mut self.band,
                &mut self.out,
                &mut self.failures,
                self.now,
                Reconciled,
            )
            .expect("an idle replay at the same instant lands");
            assert!(
                self.out.calls == 0 && self.out.written.is_empty(),
                "{label}: an idle replay wrote {} call(s), {} byte(s): {:?}",
                self.out.calls,
                self.out.written.len(),
                String::from_utf8_lossy(&self.out.written)
            );
            assert_eq!(
                self.shell.geometry, before,
                "{label}: an idle replay changed the geometry"
            );
        }
    }

    /// None of `markers` appear a second time in `written` -- the check
    /// every band-only transition below runs against the rows seeded
    /// earlier. **Proves no re-emission, not preservation**: an `ED` this
    /// frame issues could still erase a marked row without ever writing the
    /// marker's bytes again, and this check cannot see that either way. A
    /// VT/PTY decode of the real screen is what a preservation claim needs.
    fn assert_document_not_reemitted(label: &str, written: &str, markers: [&str; 3]) {
        for marker in markers {
            assert!(
                !written.contains(marker),
                "{label}: re-emitted a document row's marker ({marker:?}): {written:?}"
            );
        }
    }

    #[test]
    fn document_and_band_transitions_settle_without_reemitting_document_rows() {
        let mut rig = Rig::new();
        rig.land();
        rig.assert_idle("the first frame");

        // --- seed distinct document rows ------------------------------------
        let markers = ["DOC-ROW-ALPHA", "DOC-ROW-BRAVO", "DOC-ROW-CHARLIE"];
        for marker in markers {
            rig.write_transcript(&format!("{marker} a committed document row"));
            rig.end_transcript_line();
        }
        let written = rig.land();
        let positions: Vec<usize> = markers
            .iter()
            .map(|marker| {
                written.find(marker).unwrap_or_else(|| {
                    panic!("{marker:?} never reached the painted bytes: {written:?}")
                })
            })
            .collect();
        assert!(
            positions.windows(2).all(|pair| pair[0] < pair[1]),
            "the seeded rows did not land in document order: {positions:?} in {written:?}"
        );
        rig.assert_idle("the seeded document rows");

        // --- grow a multirow draft -------------------------------------------
        let draft = "first draft line\nsecond draft line\nthird draft line";
        rig.route_bytes(draft.as_bytes());
        let written = rig.land();
        assert!(!written.is_empty(), "a multirow draft painted nothing");
        assert_document_not_reemitted("the multirow draft", &written, markers);
        let (caret_row, _caret_col) = rig.cursor();
        assert!(
            caret_row >= rig.geometry.band_top(),
            "the draft's caret (row {caret_row}) overlaps the document (band starts at row {})",
            rig.geometry.band_top()
        );
        // Two `\n` (`InsertNewline`, `editor.rs:554`) over three lines: this
        // is really a *multirow* draft and not just a wide one-row composer.
        assert_eq!(
            rig.geometry.input_rows(),
            3,
            "the two newlines did not grow the composer to three rows"
        );
        rig.assert_idle("the multirow draft");

        // --- TurnStarted: the activity row grows the band ---------------------
        rig.start_turn();
        let written = rig.land();
        assert!(!written.is_empty(), "the turn's own row painted nothing");
        assert_document_not_reemitted("the started turn", &written, markers);
        rig.assert_idle("the started turn");

        // --- a real inline approval panel --------------------------------------
        rig.apply(asked_inline());
        // **Not `ScreenOwner::Alternate`.** That owner is only for a question
        // too big for the band (`Asked::Alternate`, `shell.rs`'s `ask`); an
        // inline one keeps the primary plane and grows the band around its
        // own panel instead (`Asked::Inline` sets `owner = Primary`).
        assert_eq!(
            rig.screen_owner(),
            ScreenOwner::Primary,
            "an inline question is not the one that takes the plane"
        );
        assert!(
            !rig.band.on_alternate(),
            "a diff-less question took the alternate screen instead of the band's own panel"
        );
        assert!(
            rig.geometry.panel > 0,
            "asking installed no panel: the geometry never grew to hold one"
        );
        let written = rig.land();
        assert!(!written.is_empty(), "the inline panel painted nothing");
        assert_document_not_reemitted("the inline approval panel", &written, markers);
        let (caret_row, _) = rig.cursor();
        assert!(
            (rig.geometry.band_top()..=rig.geometry.divider).contains(&caret_row),
            "the panel's caret (row {caret_row}) is not inside the band ({}..={})",
            rig.geometry.band_top(),
            rig.geometry.divider
        );
        rig.assert_idle("the inline approval panel");

        // --- deny/close it -------------------------------------------------------
        // Digit `3` is `CHOICES[2]` (`approval.rs`'s `keyed`) -- `Deny`,
        // answerable without the readiness gate that guards `Once`/`Always`
        // (`shell.rs`'s `decide`), so this is deterministic with no need to
        // first earn or wait out a disclosure receipt.
        rig.route_bytes(b"3");
        assert_eq!(
            rig.geometry.panel, 0,
            "the panel is closed but the geometry still reserves rows for it"
        );
        let written = rig.land();
        assert!(!written.is_empty(), "closing the panel painted nothing");
        assert_document_not_reemitted("the denied approval panel", &written, markers);
        rig.assert_idle("the denied approval panel");

        // --- TurnEnded -------------------------------------------------------
        rig.apply(UiEvent::TurnEnded { failure: None });
        let written = rig.land();
        assert!(!written.is_empty(), "ending the turn painted nothing");
        assert_document_not_reemitted("the ended turn", &written, markers);
        rig.assert_idle("the ended turn");

        // --- shrink the draft back down ----------------------------------------
        for _ in 0..draft.len() {
            rig.route_bytes(b"\x7f");
        }
        let written = rig.land();
        assert!(!written.is_empty(), "shrinking the draft painted nothing");
        assert_document_not_reemitted("the shrunk draft", &written, markers);
        assert_eq!(
            rig.geometry.input_rows(),
            1,
            "backspacing the whole draft did not shrink the composer back to one row"
        );
        rig.assert_idle("the shrunk draft");
    }

    // -----------------------------------------------------------------------
    // P3-LAYOUT: the retained body is the committed source, and only that
    // -----------------------------------------------------------------------
    //
    // The sibling of the acceptance slice above, for the question it says it
    // cannot answer: that comment pins *no re-emission* and states outright
    // that preservation needs a decode of the real screen. This case makes the
    // narrow version of that decode -- of the bytes the sink **took**, in
    // order, onto an in-memory screen -- and so can say what is on the rows
    // rather than only what was written to them a second time.
    //
    // What it is about is one join the controller already makes and nothing
    // here may loosen: the document's newest row is a function of the source
    // the transcript has **committed**, and a refused append commits nothing
    // (`transcript.rs:1078-1104` adopts only on `Landed::All`). So an append the
    // terminal refused must leave the retained row reading exactly what the
    // last accepted vector put there -- and the frame that would have followed
    // it must not run at all (`event_loop.rs:1157-1160`). Nothing here caches a
    // source anywhere: the freshness is read off the screen the accepted bytes
    // make.
    //
    // It is **not** a claim about a real terminal. No pty, no process, no
    // clock: one fixed instant and a modelled screen, which is the same
    // instrument every other case in this module uses and carries the same
    // limit -- what a terminal does with these bytes is `scripts/smoke-tui.sh`
    // and the tracked pty scenario's question, not this one's.
    //
    // And the screen below is narrower than a terminal in three further ways,
    // all of which the fixture stays inside rather than papering over: the
    // text is fixed ASCII, so no width beyond one column per `char` is
    // modelled; the rows arrive **already wrapped** by the transcript, so
    // there is no autowrap at the right margin and none is implemented; and
    // `CR` (and every other control this loop does not write) is unmodelled
    // and refused loudly rather than ignored. A vector that needed any of the
    // three would panic here instead of being scored wrong.

    /// A [`Sink`] scripted like [`ScriptedSink`] that also keeps **what the
    /// terminal took**.
    ///
    /// Neither seam above answers this on its own, and the difference is the
    /// whole point of the case: [`ScriptedSink`] records every vector it was
    /// *offered*, refused ones included, and [`CountingScreen`] keeps bytes it
    /// has no way to refuse. What a screen is holding is neither of those --
    /// it is the concatenation of the vectors that were **accepted**, in the
    /// order they were accepted, and a refused vector is not in it. A case
    /// that read `calls` would score a refused append as if it had landed.
    #[derive(Default)]
    struct TakenScreen {
        answers: std::collections::VecDeque<Result<(), Emit>>,
        /// Every vector offered, taken or not. Read only for *how many* and
        /// what shape: whether a band frame followed a refused append is a
        /// question about what was offered, not about what the screen holds.
        offered: Vec<Vec<u8>>,
        /// The vectors this sink answered `Ok` to, concatenated. The screen.
        taken: Vec<u8>,
    }

    impl TakenScreen {
        /// The bytes accepted since `mark` -- one tick's worth, when `mark` was
        /// taken before it.
        fn taken_since(&self, mark: usize) -> &[u8] {
            &self.taken[mark..]
        }
    }

    impl Sink for TakenScreen {
        fn emit(&mut self, bytes: &[u8]) -> Result<(), Emit> {
            self.offered.push(bytes.to_vec());
            match self.answers.pop_front().unwrap_or(Ok(())) {
                Ok(()) => {
                    self.taken.extend_from_slice(bytes);
                    Ok(())
                }
                Err(emit) => Err(emit),
            }
        }
    }

    /// An accepted byte stream, replayed onto an in-memory screen.
    ///
    /// `frame.rs`'s own `Screen` models four rules for *append* vectors alone,
    /// is private to that module, and `frame.rs` is not this slice's to touch
    /// -- so the loop's whole accepted stream, band frames and appends
    /// together, has no decoder in this file. This is that decoder and no more
    /// than that: exactly the sequences this loop really writes, each one
    /// either modelled or refused loudly, so that a vector which grows a new
    /// shape cannot be silently mis-scored into a passing assertion.
    ///
    /// * `CUP(row, column)` places the cursor, clamped to the screen.
    /// * a linefeed on the bottom row scrolls, and the top row leaves into
    ///   native scrollback; anywhere else it walks the cursor down.
    /// * `ED` (no parameter) erases from the cursor to the end of the screen,
    ///   `EL` (no parameter) to the end of its row.
    /// * `SGR` and **the two private modes `?25` and `?2026`** -- those two by
    ///   name, and no other private mode -- paint no cell and are ignored:
    ///   this models **content**, not attributes.
    /// * printable text overwrites from the cursor rightwards, and a control
    ///   character inside it is refused rather than stored as a cell.
    struct Wire {
        rows: u16,
        lines: Vec<Vec<char>>,
        row: u16,
        column: usize,
        scrolled_off: Vec<String>,
    }

    impl Wire {
        /// The screen a session opens on: blank, with the caret at its origin.
        fn blank(geometry: &crate::tui::layout::Geometry) -> Self {
            Self {
                rows: geometry.rows,
                lines: vec![Vec::new(); usize::from(geometry.rows)],
                row: 1,
                column: 0,
                scrolled_off: Vec::new(),
            }
        }

        fn feed(&mut self, bytes: &[u8]) {
            let mut rest = std::str::from_utf8(bytes).expect("the loop writes text and escapes");
            while !rest.is_empty() {
                if let Some(tail) = rest.strip_prefix('\n') {
                    self.linefeed();
                    rest = tail;
                } else if let Some(tail) = rest.strip_prefix("\u{1b}]0;") {
                    // The window title: a string that moves no cell, so this
                    // screen reads past it.
                    let end = tail
                        .find("\u{1b}\\")
                        .unwrap_or_else(|| panic!("an unterminated title: {tail:?}"));
                    rest = &tail[end + 2..];
                } else if let Some(tail) = rest.strip_prefix('\u{1b}') {
                    let tail = tail.strip_prefix('[').unwrap_or_else(|| {
                        panic!("an escape this screen does not model: {tail:?}")
                    });
                    let end = tail
                        .find(|glyph: char| !matches!(glyph, '0'..='9' | ';' | '?'))
                        .unwrap_or_else(|| panic!("an unterminated control sequence: {tail:?}"));
                    let (params, tail) = tail.split_at(end);
                    let (ending, tail) = tail.split_at(1);
                    self.control(params, ending);
                    rest = tail;
                } else {
                    let end = rest.find(['\u{1b}', '\n']).unwrap_or(rest.len());
                    let (text, tail) = rest.split_at(end);
                    self.print(text);
                    rest = tail;
                }
            }
        }

        fn control(&mut self, params: &str, ending: &str) {
            match ending {
                "H" => {
                    let mut coordinates = params.split(';');
                    let row = coordinates
                        .next()
                        .and_then(|at| at.parse().ok())
                        .unwrap_or(1);
                    let column: usize = coordinates
                        .next()
                        .and_then(|at| at.parse().ok())
                        .unwrap_or(1);
                    self.row = row.clamp(1, self.rows);
                    self.column = column.max(1) - 1;
                }
                "J" => {
                    assert!(
                        params.is_empty() || params == "0",
                        "an erase this screen does not model: CSI {params}J"
                    );
                    self.erase_below();
                }
                "K" => {
                    assert!(
                        params.is_empty() || params == "0",
                        "an erase this screen does not model: CSI {params}K"
                    );
                    self.erase_to_end_of_row();
                }
                // Attributes paint no cell of their own, and neither does the
                // caret (`?25`) or synchronized output (`?2026`): all three
                // are read by the cases that are about them, and this one is
                // about content.
                //
                // **Exactly those two modes, by name.** A mode is not
                // ignorable for being private: `?1049` hands the terminal a
                // different buffer, and a stream that switched planes and went
                // on writing would have its cells scored onto the primary
                // screen this models
                // (`the_screen_takes_the_two_private_modes_it_models_and_refuses_every_other`).
                "m" => {}
                "h" | "l" => assert!(
                    matches!(params, "?25" | "?2026"),
                    "a mode this screen does not model: CSI {params}{ending}"
                ),
                _ => {
                    panic!("the loop wrote CSI {params}{ending}, which this screen does not model")
                }
            }
        }

        fn print(&mut self, text: &str) {
            // Before a cell is touched: `feed` splits on `LF` and `ESC` and
            // gives everything else to this function, so every *other* control
            // -- `CR`, `TAB`, `BEL`, `NUL` -- would arrive here and be stored
            // as an ordinary glyph. A terminal moves the caret (or rings, or
            // does nothing) for those, so a row holding one is a row this
            // screen has scored wrong rather than one it has refused
            // (`the_screen_refuses_a_control_character_inside_ordinary_text`).
            assert!(
                !text.chars().any(char::is_control),
                "the loop wrote a control this screen does not model, inside \
                 text it would otherwise store as cells: {text:?}"
            );
            let line = &mut self.lines[usize::from(self.row) - 1];
            for (offset, glyph) in text.chars().enumerate() {
                let at = self.column + offset;
                while line.len() <= at {
                    line.push(' ');
                }
                line[at] = glyph;
            }
            self.column += text.chars().count();
        }

        fn erase_to_end_of_row(&mut self) {
            let column = self.column;
            self.lines[usize::from(self.row) - 1].truncate(column);
        }

        fn erase_below(&mut self) {
            self.erase_to_end_of_row();
            for line in &mut self.lines[usize::from(self.row)..] {
                line.clear();
            }
        }

        fn linefeed(&mut self) {
            if self.row < self.rows {
                self.row += 1;
                return;
            }
            let leaving: String = self.lines.remove(0).into_iter().collect();
            self.scrolled_off.push(leaving);
            self.lines.push(Vec::new());
        }

        /// What row `line` -- one-based, as the terminal counts -- says.
        fn row(&self, line: u16) -> String {
            self.lines[usize::from(line) - 1].iter().collect()
        }

        /// How many rows the session owns anywhere -- native scrollback
        /// included -- mention `needle`.
        ///
        /// Scrollback is counted because an append is a scroll: a row written
        /// twice could have had its first copy carried off the top of the
        /// screen, where it is the user's for good and where a check that read
        /// only the visible rows would not see it.
        fn rows_mentioning(&self, needle: &str) -> usize {
            self.scrolled_off
                .iter()
                .filter(|line| line.contains(needle))
                .count()
                + (1..=self.rows)
                    .filter(|line| self.row(*line).contains(needle))
                    .count()
        }
    }

    /// The head of a band frame, and therefore the needle that says one
    /// followed an append in the same accepted stream.
    ///
    /// Pinned as a literal here for the reason every needle in this module is:
    /// a case that imported the constant it checks would pass for whatever the
    /// emitter happened to declare.
    const OPENS_A_FRAME: &str = "\u{1b}[?2026h";

    #[test]
    fn the_screen_refuses_a_control_character_inside_ordinary_text() {
        // The clause above says every control this loop does not write is
        // refused rather than ignored, and that has to be true of the *text*
        // path too, not only of the parser's: `feed` splits on `LF` and `ESC`
        // and hands everything else to `print`, so a `CR`, a `TAB`, a `BEL` or
        // a `NUL` would otherwise be stored as an ordinary cell -- a row that
        // reads `"a\rb"` where the terminal would read `"b"`, which is a wrong
        // score rather than a loud one.
        let geometry = crate::tui::layout::solve(24, 80, 1).expect("a band");
        for text in ["a\rb", "a\tb", "a\u{7}b", "a\0b"] {
            let mut wire = Wire::blank(&geometry);
            let refused = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                wire.feed(text.as_bytes());
            }));
            assert!(
                refused.is_err(),
                "{text:?} was stored as ordinary cells by a screen that does \
                 not model its control"
            );
        }
        // And the ordinary ASCII this loop really writes still lands.
        let mut wire = Wire::blank(&geometry);
        wire.feed(b"ab");
        assert_eq!(wire.row(1), "ab", "plain text stopped landing");
    }

    #[test]
    fn the_screen_takes_the_two_private_modes_it_models_and_refuses_every_other() {
        // **`?1049` is why this is an exact list rather than "anything
        // private".** It hands the terminal a *different buffer*, so a stream
        // that entered the alternate plane and went on writing would have
        // those cells scored onto the primary screen [`Wire`] models -- and
        // that is silence in the one direction this file's cases read as
        // preservation: a row nobody touched and a row touched on a buffer
        // nobody can see look identical. `?25` and `?2026` move no cell and no
        // plane, which is the whole reason they are ignorable at all.
        let geometry = crate::tui::layout::solve(24, 80, 1).expect("a band");
        for vector in [
            "\u{1b}[?25l",
            "\u{1b}[?25h",
            "\u{1b}[?2026h",
            "\u{1b}[?2026l",
        ] {
            let mut wire = Wire::blank(&geometry);
            wire.feed(vector.as_bytes());
            assert_eq!(wire.row(1), "", "{vector:?} painted a cell");
        }
        for vector in ["\u{1b}[?1049h", "\u{1b}[?1049l", "\u{1b}[?7h", "\u{1b}[4h"] {
            let mut wire = Wire::blank(&geometry);
            let refused = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                wire.feed(vector.as_bytes());
            }));
            assert!(
                refused.is_err(),
                "{vector:?} was taken quietly by a screen that does not model it"
            );
        }
    }

    /// One refusal, made fresh for the run that uses it.
    ///
    /// A function rather than a value because an [`Emit`] carries an
    /// `io::Error`, which is not `Clone`: the same refusal cannot be handed to
    /// two runs of the sequence below, and a list of them would be consumed by
    /// the first.
    type Refusal = fn() -> Emit;

    #[test]
    fn retained_primary_body_tracks_only_successfully_committed_document_source() {
        // Parameterised over the two refusals that provably moved **no bytes**
        // -- the checker's own (`Rejected`) and the descriptor's
        // (`ZeroProgress`). They reach `commit_document`'s batch loop by
        // different routes and are required to leave the same screen behind,
        // which is a statement neither one of them makes alone. `Partial` is
        // deliberately not in this list: it put a prefix on the terminal, so
        // the retained row is *not* what the last accepted vector wrote, and
        // its own case above owns that.
        let refusals: [(&str, Refusal); 2] = [
            ("a rejected append", || {
                Emit::Rejected(io::Error::other("the output check refused this vector"))
            }),
            ("a zero-progress append", || {
                Emit::ZeroProgress(io::Error::new(io::ErrorKind::BrokenPipe, "not now"))
            }),
        ];

        for (label, refusal) in refusals {
            let mut shell = shell();
            let mut band = Band::new();
            let mut failures = FrameFailures::default();
            // One instant for the whole sequence, as the acceptance rig above
            // takes one: nothing below may be mistaken for the clock moving,
            // and the retry has to be inside the frame budget rather than
            // outside it.
            let now = Instant::now();
            let mut out = TakenScreen::default();
            let mut land = |shell: &mut Fixture, band: &mut Band, out: &mut TakenScreen| {
                shell.settle_input(now);
                shell.settle_band(now);
                commit_frame(shell, band, out, &mut failures, now, Reconciled)
                    .unwrap_or_else(|err| panic!("{label}: a frame ended the session: {err}"))
            };

            // --- the band's own first frame, and the screen it leaves --------
            land(&mut shell, &mut band, &mut out);
            // Fixed for the whole case: nothing below resizes, so every row
            // number read out of it means the same thing at every step.
            let geometry = shell.geometry;
            let mut wire = Wire::blank(&geometry);
            wire.feed(&out.taken);
            let mut mark = out.taken.len();

            // --- land an unfinished answer -----------------------------------
            // No `end_transcript_line`: the line stays open, which is what
            // makes the continuation below a second delta of the same row
            // rather than a new one.
            shell.write_transcript("SOURCE-A");
            land(&mut shell, &mut band, &mut out);
            wire.feed(out.taken_since(mark));
            mark = out.taken.len();
            assert_eq!(
                wire.row(geometry.content_bottom),
                "SOURCE-A",
                "{label}: the unfinished answer is not on the document's last row",
            );

            // --- queue the continuation and an edit the band has to repaint ---
            shell.write_transcript("-B");
            shell.route_bytes(b"z");
            out.answers.push_back(Err(refusal()));
            let offered = out.offered.len();
            land(&mut shell, &mut band, &mut out);

            // Nothing reached the screen, so nothing about it may have moved.
            assert_eq!(
                out.taken.len(),
                mark,
                "{label}: a refused append still put bytes on the screen: {:?}",
                String::from_utf8_lossy(out.taken_since(mark)),
            );
            let refused: Vec<String> = out.offered[offered..]
                .iter()
                .map(|vector| String::from_utf8_lossy(vector).into_owned())
                .collect();
            assert_eq!(
                refused.len(),
                1,
                "{label}: the tick did not stop at the refused append: {refused:?}",
            );
            // The one vector is the update that carries the append and the
            // band behind it.
            assert!(
                refused[0].contains("SOURCE-A-B") && refused[0].starts_with(OPENS_A_FRAME),
                "{label}: the one refused vector was not the append's update: {refused:?}",
            );
            // The continuation of an open line rewrites the row it is already
            // on: no linefeed, so no scroll, so the row number below is the
            // same one the first half landed on.
            assert!(
                !refused[0].contains('\n'),
                "{label}: the continuation scrolled the screen instead of \
                 rewriting the row it was already on: {refused:?}",
            );
            wire.feed(out.taken_since(mark));
            assert_eq!(
                wire.row(geometry.content_bottom),
                "SOURCE-A",
                "{label}: a refused append changed the retained row",
            );

            // --- the retry, inside the budget --------------------------------
            land(&mut shell, &mut band, &mut out);
            let retried = String::from_utf8_lossy(out.taken_since(mark)).into_owned();
            wire.feed(out.taken_since(mark));
            mark = out.taken.len();
            let landed_at = retried
                .find("SOURCE-A-B")
                .unwrap_or_else(|| panic!("{label}: the refused append was never retried"));
            let (document, frame) = parts(&retried, &band);
            assert!(
                document.contains("SOURCE-A-B")
                    && !frame.is_empty()
                    && landed_at < retried.len() - frame.len(),
                "{label}: the band was painted before the append it follows: {retried:?}",
            );
            assert_eq!(
                wire.row(geometry.content_bottom),
                "SOURCE-A-B",
                "{label}: the retained row is not what the accepted append wrote",
            );
            assert_eq!(
                wire.rows_mentioning("SOURCE"),
                1,
                "{label}: the answer is on more than one row of the session",
            );

            // --- a frame that changes only the band ---------------------------
            shell.route_bytes(b"y");
            land(&mut shell, &mut band, &mut out);
            let footer = String::from_utf8_lossy(out.taken_since(mark)).into_owned();
            wire.feed(out.taken_since(mark));
            mark = out.taken.len();
            assert!(
                !footer.is_empty() && !footer.contains("SOURCE"),
                "{label}: a band-only frame rewrote the document: {footer:?}",
            );
            assert_eq!(
                wire.row(geometry.content_bottom),
                "SOURCE-A-B",
                "{label}: a band-only frame did not leave the document row alone",
            );

            // --- an idle replay of the very same state -------------------------
            let offered = out.offered.len();
            land(&mut shell, &mut band, &mut out);
            assert_eq!(
                (out.offered.len() - offered, out.taken.len() - mark),
                (0, 0),
                "{label}: an idle replay at the same instant wrote to the screen",
            );
        }
    }

    // -----------------------------------------------------------------------
    // the full transcript (`C-o`) on the other plane
    // -----------------------------------------------------------------------

    #[test]
    fn ctrl_o_takes_the_plane_in_one_checked_frame_and_gives_back_the_band_it_had() {
        // The screen is the review's plane (`super::super::full_transcript`):
        // the same three transitions, through the same output check -- with
        // rows that carry what no review does: a highlighted code panel, a
        // bold card, a notice's label, a command's output.
        let mut shell = shell();
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = CountingScreen::default();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
            Reconciled,
        )
        .expect("the first frame");
        shell.route_bytes(b"run it\r");
        shell.start_turn();
        shell.apply(UiEvent::Notice(super::super::notice::Notice::warning(
            "session",
            "a warning",
        )));
        let input = serde_json::json!({"action": "exec", "command": "echo boom"});
        shell.apply(UiEvent::ToolStart {
            call_id: "c".into(),
            tool: "terminal".into(),
            shown: crate::tools::terminal::TERMINAL.shown(&input),
        });
        shell.apply(UiEvent::ToolResult {
            call_id: "c".into(),
            tool: "terminal".into(),
            ok: true,
            detail: "echo boom (exit 0)".into(),
            outcome: crate::tools::Outcome::Exited(0),
            changes: None,
            file: None,
        });
        shell.apply(UiEvent::ToolDetail {
            call_id: "c".into(),
            detail: super::super::full_transcript::Detail::Command {
                output: "boom-from-the-command".into(),
                status: None,
            },
        });
        shell.apply(UiEvent::Delta(
            "**Done**.\n\n```rust\nfn main() { let x = 1; }\n```\n".into(),
        ));
        shell.apply(UiEvent::TurnEnded { failure: None });
        shell.flush_paced();
        let now = Instant::now();
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            now,
            Reconciled,
        )
        .expect("the document");
        let before = shell.band_rows();
        out.written.clear();
        out.calls = 0;

        shell.route_bytes(b"\x0f");
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            now,
            Reconciled,
        )
        .expect("the frame that takes the plane");
        let written = String::from_utf8_lossy(&out.written).into_owned();
        assert_eq!(out.calls, 1, "the enter was not one write: {written:?}");
        assert!(written.starts_with(ENTERS_ALTERNATE), "{written:?}");
        assert!(band.on_alternate(), "the loop forgot which plane it is on");
        for needle in [
            super::super::full_transcript::KEYS,
            "boom-from-the-command",
            "fn",
        ] {
            assert!(
                written.contains(needle),
                "{needle:?} is not on the screen: {written:?}"
            );
        }
        assert!(
            !written.contains(LEAVES_ALTERNATE),
            "the plane was given back while it was up: {written:?}"
        );

        // A page is a repaint of the plane it already has.
        out.written.clear();
        out.calls = 0;
        shell.route_bytes(b"\x1b[5~");
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            now,
            Reconciled,
        )
        .expect("the page");
        assert!(!String::from_utf8_lossy(&out.written).contains(ENTERS_ALTERNATE));

        out.written.clear();
        out.calls = 0;
        shell.route_bytes(b"\x0f");
        commit_frame(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            now,
            Reconciled,
        )
        .expect("the frame that gives the plane back");
        let written = String::from_utf8_lossy(&out.written).into_owned();
        assert_eq!(out.calls, 1, "the leave was not one write: {written:?}");
        assert!(written.starts_with(LEAVES_ALTERNATE), "{written:?}");
        assert!(!band.on_alternate());
        assert!(
            written.contains(HINT_MODEL),
            "the band did not come back: {written:?}"
        );
        assert_eq!(shell.band_rows(), before, "the band came back different");
    }

    /// A frame the check refuses when it carries `/mcp`'s Remove question.
    fn refusing_the_mcp_question(bytes: &mut Vec<u8>) {
        refusing_rows_with(bytes, b"Remove keep");
    }

    /// A screen that takes every write -- but, while `refuses`, none of one
    /// carrying `/mcp`'s Remove question.
    struct QuestionScreen {
        refuses: bool,
    }

    impl Sink for QuestionScreen {
        fn emit(&mut self, bytes: &[u8]) -> Result<(), Emit> {
            if self.refuses && bytes.windows(11).any(|window| window == b"Remove keep") {
                return Err(Emit::ZeroProgress(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "the screen took nothing",
                )));
            }
            Ok(())
        }
    }

    #[test]
    fn a_menu_question_no_frame_painted_takes_no_answer_and_ctrl_o_leaves_it_up() {
        // opus-B (b): the menu marks `/mcp`'s question drawn as its row is
        // composed. Refused -- by the frame's own check, or by the screen --
        // that frame was never painted, so an Enter answers nothing until one
        // that lands draws it again. And a menu that searches with the
        // composer takes the plane back before the frame
        // (`footerMenuTakesFrame`, `app_render_runtime.zig` v0.0.21), so under
        // Ctrl-O the question never leaves the screen, and an Enter answers
        // what the person still reads.
        let fixture =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/mcp_fixture.sh");
        for screen_refuses in [false, true] {
            let home = tempfile::tempdir().expect("a home");
            let root = home.path().join("work");
            std::fs::create_dir(&root).expect("the workspace directory");
            let xfx = home.path().join(".xfx");
            std::fs::create_dir(&xfx).expect("~/.xfx");
            let profile = xfx.join("mcp.json");
            let entry = serde_json::json!({"command": "/bin/sh", "args": [&fixture]});
            let written = serde_json::json!({"mcpServers": {"keep": entry}}).to_string();
            std::fs::write(&profile, &written).expect("the profile");
            let saved = || std::fs::read_to_string(&profile).expect("the profile");
            let runtime = crate::mcp::McpRuntime::new(crate::mcp::Paths {
                profile: Some(profile.clone()),
                settings: Some(xfx.join("settings.json")),
                workspace: root.clone(),
            });
            runtime.start_and_wait(Duration::from_secs(60));
            let config = RuntimeConfig::load_with(
                &Environment::new(Some(home.path().to_path_buf()), BTreeMap::new()),
                &root,
            )
            .expect("load a configuration");
            let (work, _sent, _control) = crate::tui::worker::WorkHandle::detached();
            let mut shell = Shell::new(
                &config,
                crate::tui::layout::solve(24, 80, 1).expect("a band"),
                crate::tui::theme::Palette {
                    mode: crate::tui::theme::Mode::Dark,
                },
                false,
                work.with_mcp(std::sync::Arc::clone(&runtime)),
            )
            .anchored();
            let mut band = Band::new();
            let mut failures = FrameFailures::default();
            let mut frame = |shell: &mut Shell, band: &mut Band, refuses: bool| {
                shell.settle_band(Instant::now());
                let mut out = QuestionScreen { refuses };
                commit_frame(
                    shell,
                    band,
                    &mut out,
                    &mut failures,
                    Instant::now(),
                    Reconciled,
                )
                .expect("a refused frame is counted, not fatal on its own");
            };
            // An Enter more than `MCP_ENTER_HELD` after the one before it.
            let enter = |shell: &mut Shell| {
                std::thread::sleep(Duration::from_millis(600));
                shell.route_read(b"\r");
            };
            frame(&mut shell, &mut band, false);
            shell.route_read(b"/mcp\r");
            shell.settle_band(Instant::now() + Duration::from_secs(1));
            enter(&mut shell);
            enter(&mut shell);
            let asked =
                super::super::mcp_menu::Screen::Confirm(super::super::mcp_menu::Choice::Remove);
            assert_eq!(
                shell.mcp_screen(),
                Some(asked),
                "the question was never asked"
            );
            // The frame that would paint it is refused.
            if screen_refuses {
                frame(&mut shell, &mut band, true);
            } else {
                band.tamper_with(refusing_the_mcp_question);
                frame(&mut shell, &mut band, false);
                band.untamper();
            }
            enter(&mut shell);
            // Read without composing a frame: `band_rows` would mark the
            // question drawn, and the rest would prove nothing (opus-Y).
            assert_eq!(
                shell.mcp_screen(),
                Some(asked),
                "a question no frame painted was answered (screen refuses: {screen_refuses})"
            );
            assert_eq!(saved(), written);
            // The next frame lands and draws it, and Ctrl-O leaves it there.
            frame(&mut shell, &mut band, false);
            shell.route_read(b"\x0f");
            assert_eq!(shell.screen_owner(), ScreenOwner::Alternate);
            frame(&mut shell, &mut band, false);
            assert!(!band.on_alternate(), "the full transcript took the plane");
            assert_eq!(shell.mcp_screen(), Some(asked));
            assert_eq!(saved(), written);
            enter(&mut shell);
            assert_ne!(
                shell.mcp_screen(),
                Some(asked),
                "a painted question took no answer"
            );
        }
    }

    /// A screen that keeps every vector apart, and refuses a vector that is
    /// a program status report `refusals` times, taking nothing.
    #[derive(Default)]
    struct StatusScreen {
        refusals: usize,
        vectors: Vec<Vec<u8>>,
    }

    const REPORT: &[u8] = b"\x1b]7501;";

    fn holds(haystack: &[u8], needle: &[u8]) -> bool {
        haystack
            .windows(needle.len())
            .any(|window| window == needle)
    }

    /// Where `needle` first is in `haystack`.
    fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
    }

    impl StatusScreen {
        /// The vectors that carry a report.
        fn reports(&self) -> Vec<String> {
            self.vectors
                .iter()
                .filter(|vector| holds(vector, REPORT))
                .map(|vector| String::from_utf8(vector.clone()).expect("utf-8"))
                .collect()
        }
    }

    impl Sink for StatusScreen {
        fn emit(&mut self, bytes: &[u8]) -> Result<(), Emit> {
            if self.refusals > 0 && bytes.starts_with(REPORT) {
                self.refusals -= 1;
                return Err(Emit::ZeroProgress(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "not now",
                )));
            }
            self.vectors.push(bytes.to_vec());
            Ok(())
        }
    }

    const IDLE: &str = "\u{1b}]7501;state=idle:app=xfx\u{1b}\\";

    fn status_tick(shell: &mut Shell, band: &mut Band, out: &mut StatusScreen) {
        commit_counted(
            shell,
            band,
            out,
            &mut FrameFailures::default(),
            Instant::now(),
            Reconciled,
        )
        .expect("the tick");
    }

    #[test]
    fn a_program_status_goes_out_before_the_frame_on_its_own_and_is_counted() {
        // Upstream's order: the worker tick reports while it collects facts,
        // and the frame is committed after it (`src/main.zig:2983`,
        // `src/ui/event_loop.zig:80`, `:116-117@481104fd`). A tick whose band
        // owes no title from before it -- this one: nothing handed the band
        // the launch's title ([`launch_title`]) -- writes its report on its
        // own, ahead of the frame and its title.
        let mut shell = shell();
        let mut band = Band::new();
        let mut out = StatusScreen::default();
        status_tick(&mut shell, &mut band, &mut out);
        assert!(
            out.vectors.len() > 1,
            "no frame went out, so this proves nothing"
        );
        assert_eq!(
            out.vectors.first().map(Vec::as_slice),
            Some(IDLE.as_bytes()),
            "the report was not the tick's first vector, or not alone in it"
        );
        assert_eq!(out.reports(), [IDLE], "a report inside a frame, or two");
        let wrote: usize = out.vectors.iter().map(Vec::len).sum();
        assert_eq!(
            shell.metrics.ansi_bytes, wrote as u64,
            "/stats missed the report"
        );

        // A tick that changed nothing reports nothing; one whose work did,
        // reports that, and nothing else in the same vector -- once the
        // prompt's turn has started ([`a_working_a_keystroke_caused_…`]).
        status_tick(&mut shell, &mut band, &mut out);
        assert_eq!(out.reports(), [IDLE]);
        shell.route_bytes(b"go\r");
        status_tick(&mut shell, &mut band, &mut out);
        shell.start_turn();
        status_tick(&mut shell, &mut band, &mut out);
        assert_eq!(
            out.reports(),
            [IDLE, "\u{1b}]7501;state=working:app=xfx\u{1b}\\"]
        );
    }

    /// Where `vector` ends its title's lead, when it leads with one.
    fn after_title(vector: &[u8]) -> Option<usize> {
        if !vector.starts_with(b"\x1b]0;") {
            return None;
        }
        vector
            .windows(2)
            .position(|pair| pair == b"\x1b\\")
            .map(|end| end + 2)
    }

    #[test]
    fn the_launchs_report_follows_the_title_it_starts_with_and_leads_its_first_update() {
        // Upstream's bootstrap writes the title before its loop runs
        // (`src/main.zig:728`, `app_bootstrap_runtime.zig:701@481104fd`), so
        // its launch is `OSC 2`, `idle`, then the first `?2026h`
        // (`osc/w00-start`). Here the title rides the first frame's lead, and
        // the report rides it too, after the title and before the update.
        let mut shell = shell();
        let mut band = Band::new();
        let mut out = StatusScreen::default();
        launch_title(&mut shell, &mut band);
        status_tick(&mut shell, &mut band, &mut out);
        let carrying: Vec<&Vec<u8>> = out
            .vectors
            .iter()
            .filter(|vector| holds(vector, REPORT))
            .collect();
        assert_eq!(carrying.len(), 1, "{:?}", out.vectors);
        let vector = carrying[0];
        let title = after_title(vector).unwrap_or_else(|| {
            panic!(
                "the report's vector does not lead with the title: {:?}",
                String::from_utf8_lossy(vector)
            )
        });
        assert_eq!(
            vector.get(title..title + IDLE.len()),
            Some(IDLE.as_bytes()),
            "the report does not follow the title: {:?}",
            String::from_utf8_lossy(vector)
        );
        assert!(
            vector[title + IDLE.len()..].starts_with(BEGIN_FRAME.as_bytes()),
            "the update does not follow the report: {:?}",
            String::from_utf8_lossy(vector)
        );
        let wrote: usize = out.vectors.iter().map(Vec::len).sum();
        assert_eq!(shell.metrics.ansi_bytes, wrote as u64);
        // And the title and the report are each written once.
        status_tick(&mut shell, &mut band, &mut out);
        let titles = out
            .vectors
            .iter()
            .filter(|vector| holds(vector, b"\x1b]0;"))
            .count();
        assert_eq!(titles, 1, "{:?}", out.vectors);
        assert_eq!(
            out.vectors
                .iter()
                .filter(|vector| holds(vector, REPORT))
                .count(),
            1
        );
    }

    #[test]
    fn a_title_its_own_tick_asked_for_follows_that_ticks_report() {
        // At a turn's end upstream reports `done` and then sets the title the
        // turn gave the session (`osc/w02-done` on both products: the report,
        // then `OSC 2`, then the frame), so a title decided by the tick's own
        // events is the frame's and the report goes out ahead of it.
        let mut shell = shell();
        let mut band = Band::new();
        let mut out = StatusScreen::default();
        launch_title(&mut shell, &mut band);
        status_tick(&mut shell, &mut band, &mut out);
        shell.route_bytes(b"go\r");
        status_tick(&mut shell, &mut band, &mut out);
        shell.start_turn();
        status_tick(&mut shell, &mut band, &mut out);
        let before = out.vectors.len();
        shell.apply(UiEvent::TurnEnded { failure: None });
        status_tick(&mut shell, &mut band, &mut out);
        let tick = &out.vectors[before..];
        let done = "\u{1b}]7501;state=done:app=xfx\u{1b}\\";
        let report = tick
            .iter()
            .position(|vector| vector.as_slice() == done.as_bytes())
            .unwrap_or_else(|| panic!("no report of its own: {tick:?}"));
        let titled = tick
            .iter()
            .position(|vector| after_title(vector).is_some())
            .unwrap_or_else(|| panic!("the turn gave the session no title: {tick:?}"));
        assert!(report < titled, "{tick:?}");
    }

    #[test]
    fn a_resumes_report_follows_the_frame_the_resume_repaints() {
        // Upstream repaints inside `suspendToJobControl` and invalidates the
        // reporter on the way out of it (`defer`, `main.zig:1050-1055@481104fd`),
        // so the record the stop cleared is written after the resume's frame
        // (`osc/s02-resumed`: the frame, then `idle`).
        let mut shell = shell();
        let mut band = Band::new();
        let mut out = StatusScreen::default();
        launch_title(&mut shell, &mut band);
        status_tick(&mut shell, &mut band, &mut out);
        status_tick(&mut shell, &mut band, &mut out);
        let before = out.vectors.len();
        adopt_resume(&mut shell, &mut band, true);
        status_tick(&mut shell, &mut band, &mut out);
        let tick = &out.vectors[before..];
        let frame = tick
            .iter()
            .position(|vector| holds(vector, BEGIN_FRAME.as_bytes()))
            .unwrap_or_else(|| panic!("the resume repainted nothing: {tick:?}"));
        let report = tick
            .iter()
            .position(|vector| holds(vector, REPORT))
            .unwrap_or_else(|| panic!("the cleared record was not written again: {tick:?}"));
        assert!(
            frame < report,
            "the report went ahead of the frame: {tick:?}"
        );
        assert_eq!(tick[report], IDLE.as_bytes(), "{tick:?}");
    }

    const WORKING: &str = "\u{1b}]7501;state=working:app=xfx\u{1b}\\";

    #[test]
    fn a_working_a_keystroke_caused_follows_the_frame_that_shows_the_keystroke() {
        // Upstream's loop reports while it collects facts and handles the
        // keys after (`src/ui/event_loop.zig:78-117@481104fd`), so what a key
        // does is on the frame that key's turn commits -- the prompt and its
        // `Thinking` -- and the report of it is the next turn's
        // (`osc/w02-done`: the `Thinking` frame, then `working`).
        let mut shell = shell();
        let mut band = Band::new();
        let mut out = StatusScreen::default();
        launch_title(&mut shell, &mut band);
        status_tick(&mut shell, &mut band, &mut out);
        status_tick(&mut shell, &mut band, &mut out);
        let before = out.vectors.len();
        shell.route_bytes(b"go\r");
        status_tick(&mut shell, &mut band, &mut out);
        // The runtime has not started the prompt: no frame shows its
        // `Thinking` yet, and no report goes.
        assert!(
            !out.vectors[before..]
                .iter()
                .any(|vector| holds(vector, REPORT)),
            "a working ahead of any frame that shows the turn: {:?}",
            &out.vectors[before..]
        );
        let started = out.vectors.len();
        shell.start_turn();
        // The loop settles the band before it commits (`session`).
        shell.settle_band(Instant::now());
        status_tick(&mut shell, &mut band, &mut out);
        let tick = &out.vectors[started..];
        let frame = tick
            .iter()
            .position(|vector| holds(vector, b"Working"))
            .unwrap_or_else(|| panic!("the started turn painted no Working: {tick:?}"));
        let report = tick
            .iter()
            .position(|vector| holds(vector, REPORT))
            .unwrap_or_else(|| panic!("no working: {tick:?}"));
        assert!(
            frame < report,
            "the keystroke's working went ahead of the frame that shows it: {tick:?}"
        );
        assert_eq!(tick[report], WORKING.as_bytes(), "{tick:?}");

        // And when the runtime's word lands in the keystroke's own tick, the
        // report follows that tick's frame.
        shell.apply(UiEvent::TurnEnded { failure: None });
        status_tick(&mut shell, &mut band, &mut out);
        let before = out.vectors.len();
        shell.route_bytes(b"again\r");
        shell.start_turn();
        shell.settle_band(Instant::now());
        status_tick(&mut shell, &mut band, &mut out);
        let tick = &out.vectors[before..];
        let frame = tick.iter().position(|vector| holds(vector, b"Working"));
        let report = tick
            .iter()
            .position(|vector| vector.as_slice() == WORKING.as_bytes());
        assert!(
            frame.is_some() && report.is_some() && frame < report,
            "{tick:?}"
        );
    }

    #[test]
    fn a_turn_read_whole_in_one_drain_is_working_after_a_frame_that_shows_its_thinking() {
        // Upstream never sees a prompt's turn start and end within one pass:
        // the keystroke holds the worker's next start (`installPendingSubmission`,
        // `tryHoldTurnStart`, `input_submit_runtime.zig:1123-1150@481104fd`),
        // its frame shows the prompt's `Thinking`, and the next pass reports
        // `working` with the prompt queued (`finalizePendingSubmission` ->
        // `syncState`, `main.zig:1263-1274`) before it lets the worker start
        // (`markQueued`, `releaseTurnStartHold`, `input_submit_runtime.zig:
        // 391-405`). So `working` always comes, after a frame showing
        // `Thinking`, however fast the turn is (`osc/w01-working`). Here the
        // runtime starts the prompt itself, and a UI thread that was not
        // scheduled can find the turn's start, its answer and its end on the
        // channel at once -- after the keystroke's tick, or in that tick's own
        // drain, which follows its keys (`session`). CI saw both: `idle`,
        // `done` and no `working`; and a `working` behind a frame that showed
        // `Generating`, with no `Thinking` ever painted. The tick that reads
        // the start reads what came before it, and nothing after it.
        for same_tick in [false, true] {
            let mut shell = shell();
            let mut band = Band::new();
            let mut out = StatusScreen::default();
            let (events, mut receiver) = mpsc::channel(bridge::UI_EVENTS);
            launch_title(&mut shell, &mut band);
            status_tick(&mut shell, &mut band, &mut out);
            shell.route_bytes(b"go\r");
            if !same_tick {
                take_ui_events(&mut shell, &mut receiver);
                shell.settle_band(Instant::now());
                status_tick(&mut shell, &mut band, &mut out);
            }
            for event in [
                UiEvent::Notice(super::super::notice::Notice::neutral(
                    "test",
                    "NOTICE-BEFORE-THE-START",
                )),
                shell.turn_starts(),
                UiEvent::Delta("ANSWER".to_string()),
                UiEvent::TurnEnded { failure: None },
            ] {
                events.try_send(event).expect("room on the channel");
            }
            let mut ticks = Vec::new();
            for _ in 0..3 {
                let before = out.vectors.len();
                take_ui_events(&mut shell, &mut receiver);
                shell.flush_paced();
                shell.settle_band(Instant::now());
                status_tick(&mut shell, &mut band, &mut out);
                ticks.push(out.vectors[before..].concat());
            }
            let shown = |tick: &[u8]| String::from_utf8_lossy(tick).into_owned();
            let start = &ticks[0];
            assert!(
                holds(start, b"NOTICE-BEFORE-THE-START") && !holds(start, b"ANSWER"),
                "same tick {same_tick}: the start's tick did not read up to the start and stop: {:?}",
                shown(start)
            );
            let thinking = find(start, b"Working");
            let working = find(start, WORKING.as_bytes());
            assert!(
                thinking.is_some() && working.is_some() && thinking < working,
                "same tick {same_tick}: no working after a frame showing Working: {:?}",
                shown(start)
            );
            assert!(
                !holds(start, DONE.as_bytes()) && holds(&ticks[1], DONE.as_bytes()),
                "same tick {same_tick}: the end was not the next tick's: {:?}",
                ticks.iter().map(|tick| shown(tick)).collect::<Vec<_>>()
            );
            let reports: Vec<String> = ticks
                .concat()
                .split(|byte| *byte == 0x1b)
                .filter(|piece| piece.starts_with(b"]7501;"))
                .map(|piece| String::from_utf8_lossy(piece).into_owned())
                .collect();
            assert_eq!(
                reports,
                ["]7501;state=working:app=xfx", "]7501;state=done:app=xfx"],
                "same tick {same_tick}"
            );
        }
    }

    /// One turn of the session's loop ([`loop_turn`]) with `keys` as what
    /// the terminal has to read: a check finds them, reads take them, and the
    /// next check finds nothing. `pause` is slept after the reads, before the
    /// loop settles them -- the time a lone `ESC` needs to be the Escape key.
    fn keyed_turn(
        shell: &mut Shell,
        band: &mut Band,
        events: &mut Receiver<UiEvent>,
        out: &mut StatusScreen,
        failures: &mut FrameFailures,
        keys: &[u8],
        pause: Duration,
    ) {
        let left = std::cell::RefCell::new(keys.to_vec());
        let mut buffer = [0u8; BURST_BYTES];
        loop_turn(
            shell,
            band,
            events,
            out,
            failures,
            |shell| {
                burst(
                    shell,
                    &mut buffer,
                    || Ok(!left.borrow().is_empty()),
                    |into| {
                        let mut left = left.borrow_mut();
                        let n = left.len().min(into.len());
                        into[..n].copy_from_slice(&left[..n]);
                        left.drain(..n);
                        Ok(n)
                    },
                )?;
                std::thread::sleep(pause);
                Ok(())
            },
            |_, _| Ok(Reconciled),
        )
        .expect("a turn of the loop");
    }

    /// The program status reports on `out`'s wire, in order, each as the
    /// state it names -- a report may ride a frame's lead, so read from the
    /// bytes rather than one per vector.
    fn states(out: &StatusScreen) -> Vec<String> {
        let wire = String::from_utf8_lossy(&out.vectors.concat()).into_owned();
        wire.split("\u{1b}]7501;state=")
            .skip(1)
            .map(|rest| rest.split([':', '\u{1b}']).next().unwrap_or("").to_string())
            .collect()
    }

    /// `row` with every count of seconds -- digits and an `s` -- as `#s`.
    fn without_seconds(row: &str) -> String {
        let mut out = String::new();
        let mut digits = String::new();
        for c in row.chars() {
            if c.is_ascii_digit() {
                digits.push(c);
                continue;
            }
            if !digits.is_empty() {
                out.push_str(if c == 's' { "#" } else { &digits });
                digits.clear();
            }
            out.push(c);
        }
        out.push_str(&digits);
        out
    }

    /// The screen and its history as a terminal shows `out`'s wire, with
    /// every count of seconds as `#s`: a turn's clock counts the run's own
    /// wall time, which a loaded machine can push past one in either run.
    fn painted(out: &StatusScreen) -> Vec<String> {
        let mut terminal = Terminal::new(24, 80);
        terminal.catch_up(&out.vectors.concat());
        terminal
            .everything()
            .iter()
            .map(|row| without_seconds(row))
            .collect()
    }

    /// The last row of `screen` that is not blank: the band's hint row.
    fn hint_row(screen: &[String]) -> String {
        screen
            .iter()
            .rev()
            .find(|row| !row.is_empty())
            .cloned()
            .unwrap_or_default()
    }

    /// What a run of the loop came to, for one run to be compared with
    /// another: the reports in order, the screen and its history as a
    /// terminal shows them, whether the session is leaving, and everything
    /// the shell told the runtime.
    #[derive(Debug, PartialEq)]
    struct Ran {
        reports: Vec<String>,
        /// The hint row as the keys' own tick painted it. Read there, not at
        /// the end: its cues expire on the clock (`press ctrl+c again to
        /// exit` after 3 s, the Escape cue after 1 s), and a stall inside one
        /// run would compare a cue with its expiry.
        cue: String,
        /// The screen at the end, the hint row left out for that reason.
        screen: Vec<String>,
        leaving: bool,
        controls: Vec<crate::tui::bridge::TurnControl>,
        work: Vec<crate::tui::bridge::TurnWork>,
    }

    /// A prompt sent, then its turn -- its start, its answer and its end --
    /// on the runtime's channel, then `keys` typed, through the session's own
    /// loop.
    ///
    /// With `split`, everything is on the channel before the tick that reads
    /// the start: the turn ran whole while the UI thread was not looking,
    /// the drain stops behind the start (`drain_ui_events`), and the rest
    /// waits on the channel while the keys are read. Without it, the start
    /// alone is there for that tick and the rest arrives right after it --
    /// the schedule a fast turn already had at the base, the end landing just
    /// after the drain that read the start. The runtime is the same in both:
    /// the turn is over and its place given back before the keys are read.
    fn split_run(split: bool, keys: &[u8], pause: Duration) -> Ran {
        let mut shell = shell();
        let mut band = Band::new();
        let mut out = StatusScreen::default();
        let mut failures = FrameFailures::default();
        let (events, mut receiver) = mpsc::channel(bridge::UI_EVENTS);
        launch_title(&mut shell, &mut band);
        let none = Duration::ZERO;
        keyed_turn(
            &mut shell,
            &mut band,
            &mut receiver,
            &mut out,
            &mut failures,
            b"",
            none,
        );
        keyed_turn(
            &mut shell,
            &mut band,
            &mut receiver,
            &mut out,
            &mut failures,
            b"go\r",
            none,
        );
        let mut turn = vec![shell.turn_starts()];
        turn.push(UiEvent::Delta("THE-ANSWER".to_string()));
        turn.push(UiEvent::TurnEnded { failure: None });
        let rest = turn.split_off(1);
        for event in &turn {
            events.try_send(event.clone()).expect("room on the channel");
        }
        if split {
            for event in &rest {
                events.try_send(event.clone()).expect("room on the channel");
            }
            shell.handle.give_back();
        }
        keyed_turn(
            &mut shell,
            &mut band,
            &mut receiver,
            &mut out,
            &mut failures,
            b"",
            none,
        );
        if split {
            assert!(
                receiver.len() == rest.len(),
                "the start's tick read past the start: {} of {} left",
                receiver.len(),
                rest.len()
            );
        } else {
            for event in &rest {
                events.try_send(event.clone()).expect("room on the channel");
            }
            shell.handle.give_back();
        }
        keyed_turn(
            &mut shell,
            &mut band,
            &mut receiver,
            &mut out,
            &mut failures,
            keys,
            pause,
        );
        let cue = hint_row(&painted(&out));
        // Then the loop runs on until the channel is empty, the answer has
        // been let go of and a tick more has painted it -- or the keys ended
        // the session, where the loop stops turning.
        for _ in 0..4 {
            if shell.leaving() {
                break;
            }
            shell.flush_paced();
            keyed_turn(
                &mut shell,
                &mut band,
                &mut receiver,
                &mut out,
                &mut failures,
                b"",
                none,
            );
        }
        assert!(
            receiver.is_empty() || shell.leaving(),
            "the turn was never read"
        );
        // A session the keys ended goes out the way `run` takes it out: what
        // the pacer still holds is flushed onto a last frame ([`flushed`]),
        // so neither run's screen depends on how much the clock had let go of.
        if shell.leaving() {
            flushed(
                &mut shell,
                &mut band,
                &mut out,
                &mut failures,
                Instant::now(),
                Reconciled,
            )
            .expect("the exit's flush");
        }
        let mut screen = painted(&out);
        if let Some(hint) = screen.iter().rposition(|row| !row.is_empty()) {
            screen.remove(hint);
        }
        let mut controls = Vec::new();
        while let Ok(control) = shell._control.try_recv() {
            controls.push(control);
        }
        let mut work = Vec::new();
        while let Ok(sent) = shell._work.try_recv() {
            work.push(sent);
        }
        Ran {
            reports: states(&out),
            cue,
            screen,
            leaving: shell.leaving(),
            controls,
            work,
        }
    }

    #[test]
    fn keys_between_a_split_turns_start_and_its_queued_end_do_what_they_do_when_the_end_is_late() {
        // Round-1 review (gpt6, SHOULD 1): the drain now stops behind a start
        // with the turn's answer and end already on the channel, and the keys
        // of the next tick are read before that drain reads them (`session`:
        // the keys, then the events). Through the loop's own turn
        // (`loop_turn`), each kind of key read in that gap -- typing, a stop,
        // a second stop, an Escape, Ctrl-D, `/quit` -- comes to what it comes
        // to when the same turn's answer and end land right after the drain
        // that read the start: the reports, the screen, whether the session
        // leaves, and what went to the runtime are the same.
        let escape = crate::tui::input::Decoder::ESC_TIMEOUT + Duration::from_millis(20);
        let keys: [(&str, &[u8], Duration); 6] = [
            ("typing", b"ab", Duration::ZERO),
            ("a stop", &[0x03], Duration::ZERO),
            ("two stops", &[0x03, 0x03], Duration::ZERO),
            ("escape", &[0x1b], escape),
            ("ctrl-d", &[0x04], Duration::ZERO),
            ("quit", b"/quit\r", Duration::ZERO),
        ];
        for (what, keys, pause) in keys {
            let split = split_run(true, keys, pause);
            let late = split_run(false, keys, pause);
            assert_eq!(split, late, "{what}");
            assert_eq!(
                split.cue == "press ctrl+c again to exit",
                matches!(what, "a stop" | "two stops"),
                "{what}: {:?}",
                split.cue
            );
            assert_eq!(
                split.leaving,
                matches!(what, "two stops" | "quit"),
                "{what}: {split:?}"
            );
            assert_eq!(
                split.reports.get(..2),
                Some(&["idle".to_string(), "working".to_string()][..]),
                "{what}: {:?}",
                split.reports
            );
        }
        // And the typed keys are in the composer, under the answer, with the
        // turn's result reported after its `working`.
        let typed = split_run(true, b"ab", Duration::ZERO);
        assert_eq!(typed.reports, ["idle", "working", "done"], "{typed:?}");
        assert!(
            typed.screen.iter().any(|row| row.contains("THE-ANSWER")),
            "{typed:?}"
        );
        assert!(
            typed
                .screen
                .iter()
                .any(|row| row.trim_end() == "\u{2503} ab"),
            "{typed:?}"
        );
    }

    #[test]
    fn under_a_sustained_stream_a_split_turn_stops_the_drain_once_and_every_tick_reads_its_keys() {
        // The same review's sustained case, through the loop's own turn: a
        // turn that ran whole and then streams three channels' worth of text.
        // The start's tick reads nothing past the start; every tick after it
        // reads the keys typed in it and then empties the channel -- only the
        // drain's own bound decides how much it takes, and no other event
        // stops it -- and the whole answer lands in order behind one
        // `working` and one `done`.
        let mut shell = shell();
        let mut band = Band::new();
        let mut out = StatusScreen::default();
        let mut failures = FrameFailures::default();
        let (events, mut receiver) = mpsc::channel(bridge::UI_EVENTS);
        let none = Duration::ZERO;
        launch_title(&mut shell, &mut band);
        keyed_turn(
            &mut shell,
            &mut band,
            &mut receiver,
            &mut out,
            &mut failures,
            b"",
            none,
        );
        keyed_turn(
            &mut shell,
            &mut band,
            &mut receiver,
            &mut out,
            &mut failures,
            b"go\r",
            none,
        );
        events
            .try_send(shell.turn_starts())
            .expect("room on the channel");
        let total = 3 * bridge::UI_EVENTS;
        let mut sent = 0;
        let mut ended = false;
        // The runtime's side: as much more of the answer as the channel has
        // room for, then the end once it has all gone, its place given back.
        fn top_up(
            events: &mpsc::Sender<UiEvent>,
            shell: &mut Fixture,
            sent: &mut usize,
            ended: &mut bool,
            total: usize,
        ) {
            while *sent < total && events.try_send(UiEvent::Delta(format!("w{sent} "))).is_ok() {
                *sent += 1;
            }
            if *sent == total
                && !*ended
                && events
                    .try_send(UiEvent::TurnEnded { failure: None })
                    .is_ok()
            {
                *ended = true;
                shell.handle.give_back();
            }
        }
        top_up(&events, &mut shell, &mut sent, &mut ended, total);
        let queued = receiver.len();
        keyed_turn(
            &mut shell,
            &mut band,
            &mut receiver,
            &mut out,
            &mut failures,
            b"",
            none,
        );
        assert_eq!(
            receiver.len(),
            queued - 1,
            "the start's tick read past the start"
        );
        let mut typed = String::new();
        for tick in 0..100 {
            top_up(&events, &mut shell, &mut sent, &mut ended, total);
            let key = char::from(b'a' + (tick % 26) as u8);
            if typed.len() < 20 {
                typed.push(key);
            }
            let keys = if typed.len() <= 20 && tick < 20 {
                vec![key as u8]
            } else {
                Vec::new()
            };
            keyed_turn(
                &mut shell,
                &mut band,
                &mut receiver,
                &mut out,
                &mut failures,
                &keys,
                none,
            );
            assert!(
                receiver.is_empty(),
                "tick {tick}: the drain stopped short of an emptied channel"
            );
            if tick < 20 {
                assert!(
                    shell.band_rows().iter().any(|row| row.contains(&typed)),
                    "tick {tick}: the keys typed are not in the composer: {:?}",
                    shell.band_rows()
                );
            }
            if ended && tick >= 20 {
                break;
            }
        }
        assert!(ended, "the stream never ended");
        shell.flush_paced();
        keyed_turn(
            &mut shell,
            &mut band,
            &mut receiver,
            &mut out,
            &mut failures,
            b"",
            none,
        );
        assert_eq!(states(&out), ["idle", "working", "done"]);
        let mut terminal = Terminal::new(24, 80);
        terminal.catch_up(&out.vectors.concat());
        let text = terminal.everything().join(" ");
        let mut at = 0;
        for word in 0..total {
            let token = format!("w{word} ");
            at = text[at..]
                .find(&token)
                .map(|found| at + found + token.len())
                .unwrap_or_else(|| panic!("{token:?} is not on the screen in order: {text:?}"));
        }
    }

    #[test]
    fn the_drain_reads_past_a_start_that_owes_no_frame() {
        // Round-1 review (opus, NIT 3): a start the drain stops behind is one
        // whose `working` waits for its frame, and no other. A prompt queued
        // behind a running turn is reported on that turn's `working` and owes
        // its own start no frame (`Shell::take_status_moved_by_input`), so
        // the drain that reads the running turn's end and that prompt's start
        // reads on through the prompt's answer and end, as before.
        let mut shell = shell();
        let mut band = Band::new();
        let mut out = StatusScreen::default();
        let (events, mut receiver) = mpsc::channel(bridge::UI_EVENTS);
        launch_title(&mut shell, &mut band);
        status_tick(&mut shell, &mut band, &mut out);
        shell.route_bytes(b"first\r");
        status_tick(&mut shell, &mut band, &mut out);
        shell.start_turn();
        shell.settle_band(Instant::now());
        status_tick(&mut shell, &mut band, &mut out);
        assert_eq!(out.reports().last().map(String::as_str), Some(WORKING));
        shell.route_bytes(b"second\r");
        status_tick(&mut shell, &mut band, &mut out);
        let second = shell.turn_starts();
        for event in [
            UiEvent::TurnEnded { failure: None },
            second,
            UiEvent::Delta("SECOND-ANSWER".to_string()),
            UiEvent::TurnEnded { failure: None },
        ] {
            events.try_send(event).expect("room on the channel");
        }
        take_ui_events(&mut shell, &mut receiver);
        assert!(
            receiver.is_empty(),
            "the drain stopped behind a start that owes no frame: {} left",
            receiver.len()
        );
    }

    #[test]
    fn the_drain_stops_behind_a_start_only_and_not_on_a_tick_whose_keys_owe_a_report() {
        // The stop is behind a turn's start that owes its frame, and nowhere
        // else. A tick whose keys move the status to work -- here the model's
        // question answered while the turn runs -- owes its report after its frame too
        // (`Keyed::AfterFrame`), so the predicate is true for the whole tick;
        // but no start is among what the drain reads, and it reads them all.
        let mut shell = shell();
        let mut band = Band::new();
        let mut out = StatusScreen::default();
        let (events, mut receiver) = mpsc::channel(bridge::UI_EVENTS);
        launch_title(&mut shell, &mut band);
        status_tick(&mut shell, &mut band, &mut out);
        shell.route_bytes(b"go\r");
        status_tick(&mut shell, &mut band, &mut out);
        shell.start_turn();
        shell.settle_band(Instant::now());
        status_tick(&mut shell, &mut band, &mut out);
        use super::super::question::{QuestionId, QuestionRequest};
        use crate::tools::question::{QuestionEntry, QuestionOption};
        shell.apply(UiEvent::Question(QuestionRequest {
            id: QuestionId(1),
            entries: vec![QuestionEntry {
                question: "Proceed?".to_string(),
                options: vec![
                    QuestionOption {
                        label: "Go ahead".to_string(),
                        description: None,
                    },
                    QuestionOption {
                        label: "Stop".to_string(),
                        description: None,
                    },
                ],
            }],
        }));
        shell.settle_band(Instant::now());
        status_tick(&mut shell, &mut band, &mut out);
        assert!(
            out.reports()
                .last()
                .is_some_and(|report| report.contains("blocked:kind=question")),
            "{:?}",
            out.reports()
        );
        shell.route_bytes(b"1");
        assert!(
            shell.turn_start_owes_its_frame(),
            "the answer owes no report after its frame, so this proves nothing: {:?}",
            shell.band_rows()
        );
        for word in ["ONE ", "TWO ", "THREE "] {
            events
                .try_send(UiEvent::Delta(word.to_string()))
                .expect("room on the channel");
        }
        take_ui_events(&mut shell, &mut receiver);
        assert!(
            receiver.is_empty(),
            "the drain stopped where no start was: {} left",
            receiver.len()
        );
    }

    #[test]
    fn a_stop_a_keystroke_asked_for_is_reported_ahead_of_the_frame_that_shows_it() {
        // The other half: upstream's stop is on its screen only when the turn
        // says it has stopped (`osc/i01-after-esc`: `idle`, then the
        // `Cancelled` line), and xfx writes that line at the keystroke -- so
        // the stop's `idle` stays ahead of the frame that carries it.
        let mut shell = shell();
        let mut band = Band::new();
        let mut out = StatusScreen::default();
        launch_title(&mut shell, &mut band);
        status_tick(&mut shell, &mut band, &mut out);
        shell.route_bytes(b"go\r");
        status_tick(&mut shell, &mut band, &mut out);
        shell.start_turn();
        status_tick(&mut shell, &mut band, &mut out);
        let before = out.vectors.len();
        shell.route_bytes(&[0x03]);
        status_tick(&mut shell, &mut band, &mut out);
        let tick = &out.vectors[before..];
        let report = tick
            .iter()
            .position(|vector| vector.as_slice() == IDLE.as_bytes())
            .unwrap_or_else(|| panic!("the stop reported nothing: {tick:?}"));
        let cancelled = tick
            .iter()
            .position(|vector| holds(vector, "Cancelled".as_bytes()))
            .unwrap_or_else(|| panic!("the stop wrote no Cancelled line: {tick:?}"));
        assert!(report < cancelled, "{tick:?}");
    }

    #[test]
    fn a_prompt_typed_before_a_stopped_turn_ends_is_reported_ahead_of_the_frame_that_shows_its_turn(
    ) {
        // Upstream's stop stays requested until the worker takes the next
        // item (`takeNextWorkLocked`, `worker_runtime.zig:1512@481104fd`; the
        // stopped turn's `finishProcessing` leaves it, `:1541-1563`), and
        // while it is, nothing is busy (`cancellation_stops_turn`,
        // `app_worker_runtime.zig:734-735`, `:762-765`). A prompt typed under
        // it shows nothing of its turn until the worker takes it, and that
        // pass reports `working` and then paints the prompt and its activity
        // (`p5-lifecycle-osc-stopnext` on fx v0.0.16, three runs: `idle`, the
        // `Cancelled` frame, `working`, then the frame with the prompt). So
        // here: `working` ahead of every frame that shows the prompt's
        // `Thinking`, whether the stopped turn's end and the prompt's start
        // land in one drain -- the runtime sends the two with no wait on this
        // thread (`super::worker`'s `run_turn`, `turn_loop`) -- or in two.
        for one_drain in [true, false] {
            let mut shell = shell();
            let mut band = Band::new();
            let mut out = StatusScreen::default();
            launch_title(&mut shell, &mut band);
            status_tick(&mut shell, &mut band, &mut out);
            shell.route_bytes(b"go\r");
            status_tick(&mut shell, &mut band, &mut out);
            shell.start_turn();
            status_tick(&mut shell, &mut band, &mut out);
            shell.route_bytes(&[0x03]);
            status_tick(&mut shell, &mut band, &mut out);
            assert_eq!(out.reports().last().map(String::as_str), Some(IDLE));
            // Typed before the stopped turn has said it ended.
            shell.route_bytes(b"next\r");
            status_tick(&mut shell, &mut band, &mut out);
            let before = out.vectors.len();
            shell.apply(UiEvent::TurnEnded {
                failure: Some(super::super::bridge::TURN_CANCELLED.to_string()),
            });
            if !one_drain {
                shell.settle_band(Instant::now());
                status_tick(&mut shell, &mut band, &mut out);
            }
            shell.start_turn();
            for _ in 0..2 {
                shell.settle_band(Instant::now());
                status_tick(&mut shell, &mut band, &mut out);
            }
            let ticks = &out.vectors[before..];
            let shown: Vec<_> = ticks
                .iter()
                .map(|vector| String::from_utf8_lossy(vector))
                .collect();
            // In the wire's order: a report may ride a frame's lead.
            let wire = ticks.concat();
            let report = find(&wire, WORKING.as_bytes());
            let frame = find(&wire, b"Working");
            assert!(
                report.is_some() && frame.is_some() && report < frame,
                "one drain {one_drain}: the prompt's working is not ahead of the frame \
                 that shows its turn: {shown:?}"
            );
            assert_eq!(
                ticks.iter().filter(|vector| holds(vector, REPORT)).count(),
                1,
                "one drain {one_drain}: {shown:?}"
            );
        }
    }

    #[test]
    fn a_stopped_turns_title_goes_out_ahead_of_the_next_prompts_working() {
        // Upstream commits the stopped turn `.interrupted` when it drains its
        // end, and its title is set there (`ensureCachedSessionTitle`,
        // `app_session_runtime.zig:2766-2769@481104fd`), on the pass before
        // the one whose worker takes the next prompt and reports `working`
        // (`p5-lifecycle-osc-stopnext` on fx v0.0.16, three runs: `idle`, the
        // `Cancelled` frame, `OSC 2`, `working`). So the stopped turn's title
        // is on the wire ahead of the next prompt's `working`, whether the
        // stopped turn's end and the prompt's start land in one drain or in
        // two. (A finished turn's title follows its `done`, as upstream's
        // does: `a_title_its_own_tick_asked_for_follows_that_ticks_report`.)
        let mut ahead = Vec::new();
        let mut shown = Vec::new();
        for one_drain in [true, false] {
            let mut shell = shell();
            let mut band = Band::new();
            let mut out = StatusScreen::default();
            launch_title(&mut shell, &mut band);
            status_tick(&mut shell, &mut band, &mut out);
            shell.route_bytes(b"go\r");
            status_tick(&mut shell, &mut band, &mut out);
            shell.start_turn();
            status_tick(&mut shell, &mut band, &mut out);
            shell.route_bytes(&[0x03]);
            status_tick(&mut shell, &mut band, &mut out);
            shell.route_bytes(b"next\r");
            status_tick(&mut shell, &mut band, &mut out);
            let before = out.vectors.len();
            shell.apply(UiEvent::TurnEnded {
                failure: Some(super::super::bridge::TURN_CANCELLED.to_string()),
            });
            if !one_drain {
                shell.settle_band(Instant::now());
                status_tick(&mut shell, &mut band, &mut out);
            }
            shell.start_turn();
            for _ in 0..2 {
                shell.settle_band(Instant::now());
                status_tick(&mut shell, &mut band, &mut out);
            }
            let wire = out.vectors[before..].concat();
            let title = find(&wire, b"\x1b]0;go\x1b\\");
            let working = find(&wire, WORKING.as_bytes());
            ahead.push((
                one_drain,
                title.is_some() && working.is_some() && title < working,
            ));
            shown.push(String::from_utf8_lossy(&wire).into_owned());
        }
        assert_eq!(
            ahead,
            [(true, true), (false, true)],
            "one drain, two: the stopped turn's title ahead of the next prompt's \
             working: {shown:?}"
        );
    }

    #[test]
    fn a_prompt_queued_behind_a_running_turn_writes_nothing_new_when_its_turn_starts() {
        // Upstream's `busy` counts a queued prompt (`queued_count`,
        // `app_worker_runtime.zig:762-765@481104fd`), so a prompt typed while a
        // turn runs is under that turn's `working` until its own turn starts,
        // and the turn it starts writes nothing more -- whether the runtime's
        // end and start land in one tick or two.
        for same_tick in [false, true] {
            let mut shell = shell();
            let mut band = Band::new();
            let mut out = StatusScreen::default();
            status_tick(&mut shell, &mut band, &mut out);
            shell.route_bytes(b"go\r");
            status_tick(&mut shell, &mut band, &mut out);
            shell.start_turn();
            shell.settle_band(Instant::now());
            status_tick(&mut shell, &mut band, &mut out);
            assert_eq!(out.reports(), [IDLE, WORKING], "same tick {same_tick}");
            shell.route_bytes(b"next\r");
            shell.settle_band(Instant::now());
            status_tick(&mut shell, &mut band, &mut out);
            shell.apply(UiEvent::TurnEnded { failure: None });
            if !same_tick {
                shell.settle_band(Instant::now());
                status_tick(&mut shell, &mut band, &mut out);
            }
            let before = out.vectors.len();
            shell.start_turn();
            for _ in 0..2 {
                shell.settle_band(Instant::now());
                status_tick(&mut shell, &mut band, &mut out);
            }
            assert!(
                out.vectors[before..]
                    .iter()
                    .any(|vector| holds(vector, b"Working")),
                "same tick {same_tick}: the queued prompt's turn painted no Working"
            );
            assert_eq!(
                out.reports(),
                [IDLE, WORKING],
                "same tick {same_tick}: the queued prompt's turn wrote a report"
            );
            assert_eq!(
                shell.take_status_moved_by_input(),
                super::super::shell::Keyed::No,
                "same tick {same_tick}: a hold outlived the turn it was for"
            );
        }
    }

    const ERROR: &str = "\u{1b}]7501;state=error:app=xfx\u{1b}\\";

    #[test]
    fn a_steer_a_failed_compactions_turn_hands_on_is_reported_when_that_turn_ends() {
        // A steer the turn never took is upstream's queued work: the finished
        // turn's `finishProcessing` defers it to the next turn as a
        // continuation (`worker_runtime.zig:1548-1551@481104fd`) and `busy`
        // counts it (`queued_count`, `app_worker_runtime.zig:762-765`). After
        // an automatic compaction failed its turn (`error`), the steer the
        // turn hands on is `working` on the next pass, ahead of the frame that
        // shows its turn -- the compaction's failure and the turn's end each
        // read on a tick of their own. (The frame that starts the steer's turn
        // still shows the compaction's failure on the row, so the claim is
        // the tick: `working` on the end's, not held for the start's.)
        let mut shell = shell();
        let mut band = Band::new();
        let mut out = StatusScreen::default();
        status_tick(&mut shell, &mut band, &mut out);
        shell.route_bytes(b"go\r");
        status_tick(&mut shell, &mut band, &mut out);
        shell.start_turn();
        shell.settle_band(Instant::now());
        status_tick(&mut shell, &mut band, &mut out);
        let steering = shell.handle.steering();
        steering.open();
        shell.route_bytes(b"steer me\r");
        status_tick(&mut shell, &mut band, &mut out);
        shell.apply(UiEvent::Compaction(crate::tui::compaction::Update::Began {
            automatic: true,
        }));
        shell.settle_band(Instant::now());
        status_tick(&mut shell, &mut band, &mut out);
        shell.apply(UiEvent::Compaction(
            crate::tui::compaction::Update::Settled(crate::tui::compaction::Feedback::Failed),
        ));
        shell.settle_band(Instant::now());
        status_tick(&mut shell, &mut band, &mut out);
        assert_eq!(
            out.reports().last().map(String::as_str),
            Some(ERROR),
            "{:?}",
            out.reports()
        );
        steering.close();
        let before = out.vectors.len();
        shell.apply(UiEvent::TurnEnded { failure: None });
        shell.handle.give_back();
        shell.settle_band(Instant::now());
        status_tick(&mut shell, &mut band, &mut out);
        let ended = out.vectors.len();
        shell.start_turn();
        shell.settle_band(Instant::now());
        status_tick(&mut shell, &mut band, &mut out);
        let shown: Vec<_> = out.vectors[before..]
            .iter()
            .map(|vector| String::from_utf8_lossy(vector))
            .collect();
        let at = out.vectors[before..]
            .iter()
            .position(|vector| vector.as_slice() == WORKING.as_bytes())
            .map(|at| before + at);
        assert!(
            at.is_some_and(|at| at < ended),
            "the handed-on steer's working was held for its turn's start: {shown:?}"
        );
    }

    #[test]
    fn a_prompt_the_runtime_drops_after_a_stop_reports_no_work() {
        // A prompt typed behind a running turn, the turn ended by the runtime
        // and its place given back, then a stop the runtime reads before it
        // takes the prompt: it drops the prompt (`Taken::Abandon`,
        // `super::worker`'s `turn_loop`) and says nothing of it. Nothing runs,
        // so nothing is reported as work: the stop covered the prompt
        // (`a_turn_that_finished_before_a_stop_that_dropped_the_prompt_behind_it_is_done`).
        let mut shell = shell();
        let mut band = Band::new();
        let mut out = StatusScreen::default();
        status_tick(&mut shell, &mut band, &mut out);
        shell.route_bytes(b"first\r");
        status_tick(&mut shell, &mut band, &mut out);
        shell.start_turn();
        shell.settle_band(Instant::now());
        status_tick(&mut shell, &mut band, &mut out);
        shell.route_bytes(b"second\r");
        shell.settle_band(Instant::now());
        status_tick(&mut shell, &mut band, &mut out);
        shell.handle.give_back();
        shell.route_bytes(&[0x03]);
        shell.settle_band(Instant::now());
        status_tick(&mut shell, &mut band, &mut out);
        assert_eq!(out.reports(), [IDLE, WORKING, IDLE]);
        shell.handle.give_back();
        shell.apply(UiEvent::TurnEnded { failure: None });
        for _ in 0..3 {
            shell.settle_band(Instant::now());
            status_tick(&mut shell, &mut band, &mut out);
        }
        assert!(
            !out.reports()[3..].iter().any(|report| report == WORKING),
            "working with nothing running: {:?}",
            out.reports()
        );
    }

    const DONE: &str = "\u{1b}]7501;state=done:app=xfx\u{1b}\\";

    #[test]
    fn a_turn_that_finished_before_a_stop_that_dropped_the_prompt_behind_it_is_done() {
        // The schedule above. The stop covers the prompt -- it was submitted
        // before the keystroke -- so the prompt is off the band at the
        // keystroke and no work from then on, whether the runtime drops it
        // or stops its turn. What is left is the first turn's end: it
        // finished before the stop reached it, and upstream's drain presents
        // it as it finished (`batchSegmentIsInterrupted`,
        // `app_worker_runtime.zig:301-325@481104fd`): `done`
        // (`program_status.zig:62-64`). (Upstream's stop drops no queued
        // prompt -- `requestInteractiveCancel`, `worker_runtime.zig:753-773`
        // -- so its prompt would run next; xfx's stop drops its queue by its
        // own design.)
        let mut shell = shell();
        let mut band = Band::new();
        let mut out = StatusScreen::default();
        status_tick(&mut shell, &mut band, &mut out);
        shell.route_bytes(b"first\r");
        status_tick(&mut shell, &mut band, &mut out);
        shell.start_turn();
        shell.settle_band(Instant::now());
        status_tick(&mut shell, &mut band, &mut out);
        shell.route_bytes(b"second\r");
        shell.settle_band(Instant::now());
        status_tick(&mut shell, &mut band, &mut out);
        shell.handle.give_back();
        shell.route_bytes(&[0x03]);
        shell.settle_band(Instant::now());
        status_tick(&mut shell, &mut band, &mut out);
        shell.handle.give_back();
        shell.apply(UiEvent::TurnEnded { failure: None });
        for _ in 0..3 {
            shell.settle_band(Instant::now());
            status_tick(&mut shell, &mut band, &mut out);
        }
        assert_eq!(
            out.reports(),
            [IDLE, WORKING, IDLE, DONE].map(str::to_string),
            "the reports"
        );
    }

    #[test]
    fn a_prompt_typed_in_the_stops_read_shows_nothing_of_itself_until_its_turn_starts() {
        // `p5-lifecycle-osc-stopnext`: Ctrl-C and a prompt in one read, with
        // the stopped turn still in hand. Upstream queues such a prompt at
        // once (`installPendingSubmission` cannot hold it while a turn
        // streams, `input_submit_runtime.zig:1135-1149@481104fd`, so
        // `enqueuePromptForSubmit` queues it, `:1103-1121`); its band lists
        // only steering prompts (`snapshotSteeringPresentation`,
        // `worker_runtime.zig:1749-1792`), and the card is the `begin_prompt`
        // its worker pushes when it takes the prompt
        // (`takeNextPromptLocked`, `:1484-1505`). So the `Cancelled` frame
        // has nothing of the prompt -- fx v0.0.16's three runs:
        // `▪ Cancelled · …` and nothing else (`stop-late-event/
        // osc-stopnext.txt`) -- and the prompt's card comes with its turn,
        // after its `working`.
        let mut shell = shell();
        let mut band = Band::new();
        let mut out = StatusScreen::default();
        launch_title(&mut shell, &mut band);
        status_tick(&mut shell, &mut band, &mut out);
        shell.route_bytes(b"first question\r");
        status_tick(&mut shell, &mut band, &mut out);
        shell.start_turn();
        shell.settle_band(Instant::now());
        status_tick(&mut shell, &mut band, &mut out);
        let before = out.vectors.len();
        shell.route_bytes(b"\x03second question\r");
        shell.settle_band(Instant::now());
        status_tick(&mut shell, &mut band, &mut out);
        let stop = out.vectors[before..].concat();
        let started = out.vectors.len();
        shell.apply(UiEvent::TurnEnded {
            failure: Some(super::super::bridge::TURN_CANCELLED.to_string()),
        });
        shell.apply(UiEvent::TurnStarted { submission: 2 });
        for _ in 0..2 {
            shell.settle_band(Instant::now());
            status_tick(&mut shell, &mut band, &mut out);
        }
        let turn = out.vectors[started..].concat();
        let working = find(&turn, WORKING.as_bytes());
        let card = find(&turn, b"second question");
        assert_eq!(
            (
                holds(&stop, b"Cancelled"),
                holds(&stop, b"second question"),
                working.is_some() && card.is_some() && working < card,
            ),
            (true, false, true),
            "the stop's frame: a Cancelled line, the prompt; its turn: working ahead of \
             its card. The stop: {:?}; the turn: {:?}",
            String::from_utf8_lossy(&stop),
            String::from_utf8_lossy(&turn)
        );
    }

    #[test]
    fn a_title_another_event_owed_in_a_stopped_turns_tick_follows_its_report() {
        // A stopped turn's end leads the tick's report with the title it gave
        // the session (`a_stopped_turns_title_goes_out_ahead_of_the_next_prompts_working`).
        // Only that title: a session that has one already takes none from
        // the stopped turn (`ensureCachedSessionTitle`,
        // `app_session_runtime.zig:2997-3010@481104fd`), and a title another
        // event of the same drain asked for -- a model naming the session,
        // read before the stopped turn's end or after it -- follows the
        // tick's report. (Read after it, the end's title still leads:
        // `a_model_title_after_a_stopped_end_in_one_tick_follows_the_ends_title_and_the_report`.)
        let mut got = Vec::new();
        for model_first in [true, false] {
            let mut shell = shell();
            let mut band = Band::new();
            let mut out = StatusScreen::default();
            launch_title(&mut shell, &mut band);
            status_tick(&mut shell, &mut band, &mut out);
            shell.route_bytes(b"go\r");
            status_tick(&mut shell, &mut band, &mut out);
            shell.start_turn();
            shell.settle_band(Instant::now());
            status_tick(&mut shell, &mut band, &mut out);
            shell.route_bytes(&[0x03]);
            status_tick(&mut shell, &mut band, &mut out);
            shell.route_bytes(b"after\r");
            status_tick(&mut shell, &mut band, &mut out);
            let before = out.vectors.len();
            let named = UiEvent::SessionTitled("Named".into());
            if model_first {
                shell.apply(named.clone());
            }
            shell.apply(UiEvent::TurnEnded {
                failure: Some(super::super::bridge::TURN_CANCELLED.to_string()),
            });
            if !model_first {
                shell.apply(named);
            }
            shell.start_turn();
            for _ in 0..2 {
                shell.settle_band(Instant::now());
                status_tick(&mut shell, &mut band, &mut out);
            }
            let wire = out.vectors[before..].concat();
            let title = find(&wire, b"\x1b]0;Named\x1b\\");
            let working = find(&wire, WORKING.as_bytes());
            got.push((
                model_first,
                title.is_some() && working.is_some() && working < title,
                String::from_utf8_lossy(&wire).into_owned(),
            ));
        }
        assert!(
            got.iter().all(|(_, behind, _)| *behind),
            "the model's title behind the tick's working, read before the stopped end \
             and after it: {got:?}"
        );
    }

    // -----------------------------------------------------------------------
    // STOP-NEXT-2
    // -----------------------------------------------------------------------

    /// A session with `prompt`'s turn started and every report and frame of it
    /// on `out`.
    fn status_running(prompt: &[u8]) -> (Fixture, Band, StatusScreen) {
        let mut shell = shell();
        let mut band = Band::new();
        let mut out = StatusScreen::default();
        launch_title(&mut shell, &mut band);
        status_tick(&mut shell, &mut band, &mut out);
        shell.route_bytes(prompt);
        status_tick(&mut shell, &mut band, &mut out);
        shell.start_turn();
        shell.settle_band(Instant::now());
        status_tick(&mut shell, &mut band, &mut out);
        (shell, band, out)
    }

    #[test]
    fn a_model_title_after_a_stopped_end_in_one_tick_follows_the_ends_title_and_the_report() {
        // One title per tick no more. Upstream writes each title when it is
        // set (`syncTerminalTitleWith`, `app_session_runtime.zig:2965-2987@481104fd`):
        // the stopped turn's on the pass that drains its end, ahead of the
        // next prompt's `working` (`p5-lifecycle-osc-stopnext`), and a model's
        // when it lands, on a pass of its own after that. Read in one tick
        // here, the end's title still leads the report and the model's
        // follows it.
        let (mut shell, mut band, mut out) = status_running(b"go\r");
        shell.route_bytes(&[0x03]);
        status_tick(&mut shell, &mut band, &mut out);
        shell.route_bytes(b"after\r");
        status_tick(&mut shell, &mut band, &mut out);
        let before = out.vectors.len();
        shell.apply(UiEvent::TurnEnded {
            failure: Some(super::super::bridge::TURN_CANCELLED.to_string()),
        });
        shell.apply(UiEvent::SessionTitled("Named".into()));
        shell.start_turn();
        for _ in 0..2 {
            shell.settle_band(Instant::now());
            status_tick(&mut shell, &mut band, &mut out);
        }
        let wire = out.vectors[before..].concat();
        let ended = find(&wire, b"\x1b]0;go\x1b\\");
        let working = find(&wire, WORKING.as_bytes());
        let named = find(&wire, b"\x1b]0;Named\x1b\\");
        assert!(
            ended.is_some()
                && working.is_some()
                && named.is_some()
                && ended < working
                && working < named,
            "the stopped turn's title, working, the model's title: {:?}",
            String::from_utf8_lossy(&wire)
        );
    }

    #[test]
    fn a_stop_and_its_turns_end_in_one_tick_put_the_title_after_the_cancelled_frame() {
        // Item 7. Upstream handles keys after a pass collects its facts
        // (`src/ui/event_loop.zig:77-117@481104fd`), so the stopped turn's end
        // is drained on a pass after the keystroke's: `idle`, the `Cancelled`
        // frame, then the title (`stop-late-event/osc-stopnext.txt`: @1256,
        // @1340, @1404). Read in the keystroke's own tick here, the title is
        // held past that tick's frame and the next tick writes it.
        let (mut shell, mut band, mut out) = status_running(b"go\r");
        let before = out.vectors.len();
        shell.route_bytes(&[0x03]);
        shell.apply(UiEvent::TurnEnded {
            failure: Some(super::super::bridge::TURN_CANCELLED.to_string()),
        });
        shell.handle.give_back();
        shell.settle_band(Instant::now());
        status_tick(&mut shell, &mut band, &mut out);
        status_tick(&mut shell, &mut band, &mut out);
        let wire = out.vectors[before..].concat();
        let idle = find(&wire, IDLE.as_bytes());
        let cancelled = find(&wire, b"Cancelled");
        let title = find(&wire, b"\x1b]0;go\x1b\\");
        assert!(
            idle.is_some()
                && cancelled.is_some()
                && title.is_some()
                && idle < cancelled
                && cancelled < title,
            "idle, the Cancelled frame, the title: {:?}",
            String::from_utf8_lossy(&wire)
        );
    }

    #[test]
    fn a_stop_its_end_and_a_model_title_write_each_title_once_in_upstreams_order() {
        // MUST 2 of STOP-NEXT-2's review: item 7 and T1 together. The end of
        // a turn stopped in this tick gives the session its title, and a
        // model names the session -- in the same tick, or on the next before
        // that tick's frame. Upstream writes each title when it is set
        // (`syncTerminalTitleWith`, `app_session_runtime.zig:2965-2987@481104fd`):
        // the end's on the pass that drains it, after the `Cancelled` frame
        // (`src/ui/event_loop.zig:77-117`), and the model's after that. So
        // after the frame, `go` and then `Named`, each once.
        let mut got = Vec::new();
        for case in ["one tick", "the next tick, before its frame"] {
            let (mut shell, mut band, mut out) = status_running(b"go\r");
            let before = out.vectors.len();
            shell.route_bytes(&[0x03]);
            shell.apply(UiEvent::TurnEnded {
                failure: Some(super::super::bridge::TURN_CANCELLED.to_string()),
            });
            if case == "one tick" {
                shell.apply(UiEvent::SessionTitled("Named".into()));
            }
            shell.handle.give_back();
            shell.settle_band(Instant::now());
            status_tick(&mut shell, &mut band, &mut out);
            if case != "one tick" {
                shell.apply(UiEvent::SessionTitled("Named".into()));
            }
            for _ in 0..3 {
                shell.settle_band(Instant::now());
                status_tick(&mut shell, &mut band, &mut out);
            }
            let wire = out.vectors[before..].concat();
            let after = &wire[find(&wire, b"Cancelled").unwrap_or(wire.len())..];
            let count =
                |needle: &[u8]| after.windows(needle.len()).filter(|w| *w == needle).count();
            got.push((
                case,
                count(b"\x1b]0;go\x1b\\"),
                count(b"\x1b]0;Named\x1b\\"),
                matches!(
                    (find(after, b"\x1b]0;go\x1b\\"), find(after, b"\x1b]0;Named\x1b\\")),
                    (Some(go), Some(named)) if go < named
                ),
            ));
        }
        assert_eq!(
            got,
            [
                ("one tick", 1, 1, true),
                ("the next tick, before its frame", 1, 1, true),
            ],
            "each: `go` after the Cancelled frame, `Named`, `go` first"
        );
    }

    #[test]
    fn a_compactions_stop_and_its_turns_end_in_one_tick_put_the_title_on_the_next_tick() {
        // Item 7 for the other stop. Ctrl-C on a turn's automatic compaction
        // stops the compaction and the turn with it (`cancelActiveOperation`,
        // `input_interrupt_runtime.zig:77-90@481104fd`); the turn's end is
        // drained on a pass after the keystroke's, as any stopped turn's is
        // (`src/ui/event_loop.zig:77-117`), and the stopped compaction's turn
        // titles the session (`persistCompactionInterruptedTurnOnce`,
        // `orchestrator.zig:7847-7862`). Read in the keystroke's own tick
        // here, the title is held past that tick's frame: `idle` on it, the
        // title on the next.
        let (mut shell, mut band, mut out) = status_running(b"go\r");
        shell.apply(UiEvent::Compaction(crate::tui::compaction::Update::Began {
            automatic: true,
        }));
        shell.settle_band(Instant::now());
        status_tick(&mut shell, &mut band, &mut out);
        let before = out.vectors.len();
        shell.route_bytes(&[0x03]);
        shell.apply(UiEvent::Compaction(
            crate::tui::compaction::Update::Settled(crate::tui::compaction::Feedback::Cancelled),
        ));
        shell.apply(UiEvent::TurnEnded { failure: None });
        shell.handle.give_back();
        shell.settle_band(Instant::now());
        status_tick(&mut shell, &mut band, &mut out);
        let first = out.vectors[before..].concat();
        status_tick(&mut shell, &mut band, &mut out);
        let wire = out.vectors[before..].concat();
        let idle = find(&wire, IDLE.as_bytes());
        let title = find(&wire, b"\x1b]0;go\x1b\\");
        assert!(
            find(&first, b"\x1b]0;go\x1b\\").is_none()
                && idle.is_some()
                && title.is_some()
                && idle < title,
            "idle on the keystroke's tick, the title on the next: {:?}",
            String::from_utf8_lossy(&wire)
        );
    }

    #[test]
    fn a_finished_turns_late_text_is_presented_with_its_end_in_one_drain() {
        // Item 8. Upstream's drain presents a batch that holds the turn's own
        // completed finish, or that its worker had already let go of
        // (`batchSegmentIsInterrupted`, `app_worker_runtime.zig:301-325@481104fd`;
        // `takeEventBatch`'s `cancelled_turn_id`, `worker_runtime.zig:923-937`,
        // `active_turn_id` 0 after `finishProcessing`), and drops the text of
        // a batch taken while the stopped turn still ran
        // (`cancelledEventAdmission`, `app_worker_runtime.zig:339-389`). xfx's
        // drain is its batch: text read in the drain that reads the turn's
        // finished end is presented -- below the keystroke's `Cancelled` line,
        // above the summary -- and text whose drain emptied the channel before
        // the end came is dropped. A drain cut short by its bound
        // (`bridge::UI_EVENTS`) is no batch boundary: text read in it is
        // presented with the end the next drain reads.
        let mut got = Vec::new();
        for case in ["one drain", "two drains", "a cut drain"] {
            let (mut shell, mut band, mut out) = status_running(b"first question\r");
            let before = out.vectors.len();
            shell.route_bytes(&[0x03]);
            status_tick(&mut shell, &mut band, &mut out);
            let (events, mut receiver) = tokio::sync::mpsc::channel(4 * bridge::UI_EVENTS);
            events
                .try_send(UiEvent::Delta("LATE-ANSWER\n".to_string()))
                .expect("room");
            if case == "a cut drain" {
                // The text is in the drain the bound cuts, the end in the next.
                for _ in 0..bridge::UI_EVENTS {
                    events
                        .try_send(UiEvent::Delta(" ".to_string()))
                        .expect("room");
                }
            }
            if case == "two drains" {
                take_ui_events(&mut shell, &mut receiver);
            }
            events
                .try_send(UiEvent::TurnEnded { failure: None })
                .expect("room");
            for _ in 0..3 {
                take_ui_events(&mut shell, &mut receiver);
            }
            shell.handle.give_back();
            shell.flush_paced();
            shell.settle_band(Instant::now());
            status_tick(&mut shell, &mut band, &mut out);
            let wire = out.vectors[before..].concat();
            let (cancelled, text, summary) = (
                find(&wire, b"Cancelled"),
                find(&wire, b"LATE-ANSWER"),
                find(&wire, b"0s ("),
            );
            got.push((
                case,
                text.is_some(),
                cancelled.is_some() && summary.is_some() && cancelled < summary,
                text.is_none() || (cancelled < text && text < summary),
            ));
        }
        assert_eq!(
            got,
            [
                ("one drain", true, true, true),
                ("two drains", false, true, true),
                ("a cut drain", true, true, true),
            ],
            "each: the late text, the Cancelled line above the summary, the text between them"
        );
    }

    #[test]
    fn late_text_a_stop_holds_never_keeps_the_drain_from_its_turns_end() {
        // MUST 1 of STOP-NEXT-2's review. Text a stop's turn is still to place
        // is no stream the pacer releases against a clock: only the turn's
        // end, or a drain that empties the channel, lets go of it. Counted
        // against the drain's bound it would shut the door on the one event
        // that opens it, and the loop would never read the turn's end -- a
        // wedge, where the pacer's bound is backpressure
        // (`the_loop_stops_taking_events_while_the_stream_it_already_has_is_deep_enough`).
        // So the end behind 64 KiB of it is read, in one drain or across
        // drains cut by their count, and the text is presented under a finish
        // and dropped under the stop's own end, as upstream's batch is
        // (`batchSegmentIsInterrupted`, `app_worker_runtime.zig:301-325@481104fd`).
        let mut got = Vec::new();
        for case in [
            "the stop's own end",
            "a finish",
            "a finish, across cut drains",
        ] {
            let (mut shell, mut band, mut out) = status_running(b"go\r");
            let before = out.vectors.len();
            shell.route_bytes(&[0x03]);
            status_tick(&mut shell, &mut band, &mut out);
            let (events, mut receiver) = tokio::sync::mpsc::channel(4 * bridge::UI_EVENTS);
            if case == "a finish, across cut drains" {
                // Past the bound after the first of three drains the count
                // cuts.
                for _ in 0..(5 * bridge::UI_EVENTS / 2) {
                    events
                        .try_send(UiEvent::Delta(
                            "x".repeat(PACED_BACKLOG / bridge::UI_EVENTS),
                        ))
                        .expect("room");
                }
            } else {
                events
                    .try_send(UiEvent::Delta("x".repeat(PACED_BACKLOG)))
                    .expect("room");
            }
            events
                .try_send(UiEvent::Delta("\nLATE-ANSWER\n".to_string()))
                .expect("room");
            let failure =
                (case == "the stop's own end").then(|| bridge::TURN_CANCELLED.to_string());
            events
                .try_send(UiEvent::TurnEnded { failure })
                .expect("room");
            for _ in 0..4 {
                take_ui_events(&mut shell, &mut receiver);
                shell.flush_paced();
                shell.settle_band(Instant::now());
                status_tick(&mut shell, &mut band, &mut out);
            }
            shell.handle.give_back();
            shell.flush_paced();
            shell.settle_band(Instant::now());
            status_tick(&mut shell, &mut band, &mut out);
            let wire = out.vectors[before..].concat();
            got.push((
                case,
                receiver.try_recv().is_err(),
                find(&wire, b"\x1b]0;go\x1b\\").is_some(),
                find(&wire, b"LATE-ANSWER").is_some(),
            ));
        }
        assert_eq!(
            got,
            [
                ("the stop's own end", true, true, false),
                ("a finish", true, true, true),
                ("a finish, across cut drains", true, true, true),
            ],
            "each: the channel drained, the end read (its title), the late text shown"
        );
    }

    #[test]
    fn a_tool_row_read_with_text_a_stop_drops_is_still_written() {
        // The other half of opus's SHOULD 1 on STOP-NEXT-2: a tool row read
        // after the stop waits behind the text read before it, and when that
        // text is dropped -- by a drain that empties the channel, upstream's
        // batch taken while the stopped turn still ran, or by the stop's own
        // end read with it (`cancelledEventAdmission`,
        // `app_worker_runtime.zig:339-389@481104fd`) -- the row is still
        // written, as it was when rows went out at once.
        let mut got = Vec::new();
        for case in ["an emptied drain", "the stop's own end, in the same drain"] {
            let (mut shell, mut band, mut out) = status_running(b"go\r");
            let before = out.vectors.len();
            shell.route_bytes(&[0x03]);
            status_tick(&mut shell, &mut band, &mut out);
            let spec = crate::tools::Registry::builtin()
                .spec("read_file")
                .expect("a tool the registry has");
            let (events, mut receiver) = tokio::sync::mpsc::channel(bridge::UI_EVENTS);
            for event in [
                UiEvent::Delta("DROPPED-TEXT\n\n".to_string()),
                UiEvent::ToolStart {
                    call_id: "r".to_string(),
                    tool: "read_file".to_string(),
                    shown: spec.shown(&serde_json::json!({"path": "notes.txt"})),
                },
                UiEvent::ToolResult {
                    call_id: "r".to_string(),
                    tool: "read_file".to_string(),
                    ok: true,
                    detail: String::new(),
                    outcome: crate::tools::Outcome::Finished,
                    changes: None,
                    file: None,
                },
            ] {
                events.try_send(event).expect("room");
            }
            if case == "an emptied drain" {
                take_ui_events(&mut shell, &mut receiver);
            }
            events
                .try_send(UiEvent::TurnEnded {
                    failure: Some(bridge::TURN_CANCELLED.to_string()),
                })
                .expect("room");
            take_ui_events(&mut shell, &mut receiver);
            shell.handle.give_back();
            shell.flush_paced();
            shell.settle_band(Instant::now());
            status_tick(&mut shell, &mut band, &mut out);
            let wire = out.vectors[before..].concat();
            got.push((
                case,
                find(&wire, b"notes.txt").is_some(),
                find(&wire, b"DROPPED-TEXT").is_some(),
            ));
        }
        assert_eq!(
            got,
            [
                ("an emptied drain", true, false),
                ("the stop's own end, in the same drain", true, false),
            ],
            "each: the row, the dropped text"
        );
    }

    #[test]
    fn a_covered_turn_that_finished_before_the_stop_presents_its_text() {
        // Item 8 for a turn the stop covered: the runtime took it before it
        // read the stop, and it finished first. Upstream's worker had let go
        // of it, so its batch is no interrupted segment and is presented
        // whole (`app_worker_runtime.zig:301-325@481104fd`).
        let (mut shell, mut band, mut out) = status_running(b"first\r");
        shell.route_bytes(b"second\r");
        status_tick(&mut shell, &mut band, &mut out);
        shell.handle.give_back();
        shell.route_bytes(&[0x03]);
        status_tick(&mut shell, &mut band, &mut out);
        let before = out.vectors.len();
        let (events, mut receiver) = tokio::sync::mpsc::channel(bridge::UI_EVENTS);
        for event in [
            UiEvent::TurnEnded { failure: None },
            UiEvent::TurnStarted { submission: 2 },
            UiEvent::Delta("SECOND-ANSWER\n".to_string()),
            UiEvent::TurnEnded { failure: None },
        ] {
            events.try_send(event).expect("room");
        }
        take_ui_events(&mut shell, &mut receiver);
        shell.handle.give_back();
        shell.flush_paced();
        shell.settle_band(Instant::now());
        status_tick(&mut shell, &mut band, &mut out);
        let wire = out.vectors[before..].concat();
        assert!(
            holds(&wire, b"SECOND-ANSWER"),
            "the covered turn's text was dropped: {:?}",
            String::from_utf8_lossy(&wire)
        );
    }

    #[test]
    fn a_held_prompt_reports_nothing_until_its_turn_starts_and_nothing_if_it_never_does() {
        // A prompt the runtime has not started -- behind a provider switch, a
        // `/workspace` or a fork, which are runtime work here -- is upstream's
        // pending submission: its card is adopted at the keystroke and it is
        // queued once it may run (`adoptPendingUserPrompt`,
        // `finalizePendingSubmission`, `main.zig:1234-1266@481104fd`), held
        // meanwhile while the provider is prepared
        // (`collectPendingSubmissionFacts`, `input_submit_runtime.zig:310-405`;
        // `providerPreparationPending`, `app_auth_runtime.zig:1829-1834`), and
        // until it is queued nothing is busy (`app_worker_runtime.zig:762-765`).
        // So no report while it is held, `working` after the frame that shows
        // its turn once it starts, and nothing at all when it is dropped
        // before that -- a stop, a reset, a session replaced.
        #[derive(Debug, Clone, Copy)]
        enum Exit {
            Start,
            Stop,
            Reset,
            Replace,
        }
        for exit in [Exit::Start, Exit::Stop, Exit::Reset, Exit::Replace] {
            let mut shell = shell();
            let mut band = Band::new();
            let mut out = StatusScreen::default();
            status_tick(&mut shell, &mut band, &mut out);
            shell.route_bytes(b"go\r");
            for _ in 0..3 {
                shell.settle_band(Instant::now());
                status_tick(&mut shell, &mut band, &mut out);
            }
            assert_eq!(
                out.reports(),
                [IDLE],
                "{exit:?}: the held prompt was reported"
            );
            let before = out.vectors.len();
            match exit {
                Exit::Start => shell.start_turn(),
                Exit::Stop => shell.route_bytes(&[0x03]),
                Exit::Reset => shell.route_bytes(b"/new\r"),
                Exit::Replace => shell.apply(UiEvent::Resumed(one_saved_turn())),
            }
            for _ in 0..2 {
                shell.settle_band(Instant::now());
                status_tick(&mut shell, &mut band, &mut out);
            }
            let ticks = &out.vectors[before..];
            match exit {
                Exit::Start => {
                    let frame = ticks.iter().position(|vector| holds(vector, b"Working"));
                    let report = ticks
                        .iter()
                        .position(|vector| vector.as_slice() == WORKING.as_bytes());
                    assert!(
                        frame.is_some() && report.is_some() && frame < report,
                        "{exit:?}: {ticks:?}"
                    );
                    assert_eq!(out.reports(), [IDLE, WORKING], "{exit:?}");
                }
                Exit::Stop | Exit::Reset | Exit::Replace => {
                    assert_eq!(out.reports(), [IDLE], "{exit:?}: {ticks:?}");
                }
            }
            // And the hold is over: nothing of it is left for a later tick.
            assert_eq!(
                shell.take_status_moved_by_input(),
                super::super::shell::Keyed::No,
                "{exit:?}"
            );
        }
    }

    #[test]
    fn keys_typed_ahead_of_the_session_are_read_after_its_launch_reports_idle() {
        // Upstream's bootstrap writes the title before its loop runs, and the
        // loop's first pass reports before it handles a key
        // (`src/ui/event_loop.zig:78-117@481104fd`): `idle` first whatever
        // was typed while the launch probe read the terminal, on the first
        // frame's lead, and the keys' `working` after the frame that shows
        // their turn. The probe's leftovers are routed before the first tick
        // ([`session`]).
        let mut shell = shell();
        let mut band = Band::new();
        let mut out = StatusScreen::default();
        launch_title(&mut shell, &mut band);
        shell.route_read(b"typed ahead\r");
        status_tick(&mut shell, &mut band, &mut out);
        assert_eq!(
            out.reports().len(),
            1,
            "the launch's idle went missing, or more went with it"
        );
        let first = out
            .vectors
            .iter()
            .position(|vector| holds(vector, REPORT))
            .expect("a report");
        assert_eq!(
            after_title(&out.vectors[first]).map(|end| &out.vectors[first][end..][..IDLE.len()]),
            Some(IDLE.as_bytes()),
            "the launch's idle is not on the first frame's lead: {:?}",
            out.vectors[first]
        );
        let started = out.vectors.len();
        shell.start_turn();
        shell.settle_band(Instant::now());
        status_tick(&mut shell, &mut band, &mut out);
        let tick = &out.vectors[started..];
        let frame = tick.iter().position(|vector| holds(vector, b"Working"));
        let report = tick
            .iter()
            .position(|vector| vector.as_slice() == WORKING.as_bytes());
        assert!(
            frame.is_some() && report.is_some() && frame < report,
            "{tick:?}"
        );
    }

    #[test]
    fn a_title_its_tick_asked_for_over_one_still_owed_follows_the_report() {
        // A title an earlier frame did not land is still the band's when a
        // tick's own events ask for another and a report is owed: upstream
        // wrote the first when it was set, and writes the report and then the
        // new one (`osc/w02-done`'s order: the report, `OSC 2`, the frame).
        struct RefusesOnce {
            armed: bool,
            vectors: Vec<Vec<u8>>,
        }
        impl Sink for RefusesOnce {
            fn emit(&mut self, bytes: &[u8]) -> Result<(), Emit> {
                if self.armed && bytes.starts_with(b"\x1b]0;first") {
                    self.armed = false;
                    return Err(Emit::ZeroProgress(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "not now",
                    )));
                }
                self.vectors.push(bytes.to_vec());
                Ok(())
            }
        }
        let tick = |shell: &mut Shell, band: &mut Band, out: &mut RefusesOnce| {
            commit_counted(
                shell,
                band,
                out,
                &mut FrameFailures::default(),
                Instant::now(),
                Reconciled,
            )
            .expect("the tick");
        };
        let mut shell = shell();
        let mut band = Band::new();
        let mut out = RefusesOnce {
            armed: true,
            vectors: Vec::new(),
        };
        launch_title(&mut shell, &mut band);
        tick(&mut shell, &mut band, &mut out);
        shell.apply(UiEvent::SessionTitled("first".into()));
        tick(&mut shell, &mut band, &mut out);
        assert!(!out.armed, "no frame carried the first title");
        assert_eq!(
            band.title_owed(),
            Some("first"),
            "the refused title is not owed"
        );
        let before = out.vectors.len();
        shell.apply(UiEvent::SessionTitled("second".into()));
        shell.start_turn();
        tick(&mut shell, &mut band, &mut out);
        let tick = &out.vectors[before..];
        let report = tick
            .iter()
            .position(|vector| vector.as_slice() == WORKING.as_bytes())
            .unwrap_or_else(|| {
                panic!(
                    "the report did not go out on its own: {:?}",
                    tick.iter()
                        .map(|v| String::from_utf8_lossy(v))
                        .collect::<Vec<_>>()
                )
            });
        let titled = tick
            .iter()
            .position(|vector| vector.starts_with(b"\x1b]0;second"))
            .unwrap_or_else(|| panic!("no frame led with the new title: {tick:?}"));
        assert!(report < titled, "{tick:?}");
    }

    #[test]
    fn a_refused_program_status_is_dropped_as_upstreams_is() {
        // Upstream records a report as written before it tries the write
        // (`program_status.zig:124-127@481104fd`) and only traces a failed
        // one (`transcript/runtime.zig:10422-10428`): the report is gone, and
        // the next one written is the next change.
        let mut shell = shell();
        let mut band = Band::new();
        let mut out = StatusScreen {
            refusals: 1,
            ..StatusScreen::default()
        };
        status_tick(&mut shell, &mut band, &mut out);
        assert!(out.reports().is_empty(), "the refused report landed");
        status_tick(&mut shell, &mut band, &mut out);
        assert!(
            out.reports().is_empty(),
            "the refused report was offered again: {:?}",
            out.reports()
        );
        shell.route_bytes(b"go\r");
        status_tick(&mut shell, &mut band, &mut out);
        shell.start_turn();
        status_tick(&mut shell, &mut band, &mut out);
        assert_eq!(
            out.reports(),
            ["\u{1b}]7501;state=working:app=xfx\u{1b}\\"],
            "the next change was not written"
        );
    }

    #[test]
    fn a_resume_writes_the_record_its_stop_cleared_again() {
        // The stop handler's restore carries the clear, so after a continue
        // the record is gone and an unchanged status is still owed
        // (`main.zig:1050-1055@481104fd`).
        let mut shell = shell();
        let mut band = Band::new();
        let mut out = StatusScreen::default();
        status_tick(&mut shell, &mut band, &mut out);
        status_tick(&mut shell, &mut band, &mut out);
        assert_eq!(out.reports(), [IDLE]);
        adopt_resume(&mut shell, &mut band, true);
        status_tick(&mut shell, &mut band, &mut out);
        assert_eq!(
            out.reports(),
            [IDLE, IDLE],
            "the cleared record was not written again"
        );
    }

    #[test]
    fn a_continue_no_handler_answered_leaves_the_record_as_it_was() {
        // A bare `kill -CONT`, or an uncatchable `SIGSTOP` and its `CONT`,
        // ran no handler and cleared nothing: the record still says the last
        // result, and no report is written -- upstream invalidates only
        // around its own suspend (`main.zig:1050-1055@481104fd`).
        let mut shell = shell();
        let mut band = Band::new();
        let mut out = StatusScreen::default();
        status_tick(&mut shell, &mut band, &mut out);
        shell.route_bytes(b"go\r");
        status_tick(&mut shell, &mut band, &mut out);
        shell.start_turn();
        shell.apply(UiEvent::TurnEnded { failure: None });
        status_tick(&mut shell, &mut band, &mut out);
        let done = "\u{1b}]7501;state=done:app=xfx\u{1b}\\";
        assert_eq!(out.reports().last().map(String::as_str), Some(done));
        let before = out.reports().len();
        adopt_resume(&mut shell, &mut band, false);
        status_tick(&mut shell, &mut band, &mut out);
        assert_eq!(
            out.reports().len(),
            before,
            "a continue nothing cleared rewrote the record: {:?}",
            out.reports()
        );
        // And one the handler answered turns the seen result back into idle.
        adopt_resume(&mut shell, &mut band, true);
        status_tick(&mut shell, &mut band, &mut out);
        assert_eq!(out.reports().last().map(String::as_str), Some(IDLE));
    }

    #[test]
    fn every_report_the_encoder_makes_of_hostile_text_passes_the_output_check() {
        // The encoder (`program_status`) and the check's own parser
        // (`check::program_status_command`) agree: a report built from text
        // carrying controls, bidi marks, zero-width marks, invalid-looking
        // runs or a length past the bound is admitted as written -- so no
        // hostile label or question is a report the loop drops -- and is the
        // state it was declared as.
        use super::super::program_status::{Activity, Blocked, Reporter};
        let cases = [
            "  Run\n\ttests?\x1b]2;owned\x07 \u{9b} now ok  ",
            "rm -rf / \u{202e}gnp.exe\u{202c}",
            "\u{2066}isolated\u{2069} \u{200f}rtl\u{200e}",
            "a\x1b[2J\x1b]52;c;aGVsbG8=\x07b",
            "c\u{7f}d\u{85}e\u{9b}1m\u{9d}f",
            "zero\u{200b}width\u{feff}",
            "",
            " \n\t ",
        ];
        let long_bidi = "\u{202e}x".repeat(300);
        let long_wide = "é".repeat(200);
        let mut reporter = Reporter::default();
        for (n, text) in cases
            .iter()
            .copied()
            .chain([long_bidi.as_str(), long_wide.as_str()])
            .enumerate()
        {
            for kind in [Blocked::Permission, Blocked::Question] {
                // A working report between, so each blocked one is new.
                let _ = reporter.update(Activity::Working);
                let report = reporter
                    .update(Activity::Blocked {
                        kind,
                        message: text,
                    })
                    .expect("a report");
                check_program_status(&report)
                    .unwrap_or_else(|err| panic!("case {n} {kind:?} {text:?}: {err}"));
            }
        }
        for activity in [Activity::Working, Activity::Settled] {
            let mut reporter = Reporter::default();
            if let Some(report) = reporter.update(activity) {
                check_program_status(&report).expect("a plain report");
            }
        }
    }

    /// What a terminal's parser makes of `bytes`, as far as strings go: the
    /// `OSC` strings it ended, in order, and whether it is back in its ground
    /// state at the end.
    ///
    /// The string half of the VT500-series parser (Paul Williams' state
    /// machine, `vt100.net/emu/dec_ansi_parser`): `ESC` from any state ends a
    /// string and begins an escape, `CAN` and `SUB` abort a sequence
    /// outright, and `BEL` ends an `OSC` as xterm's does. A model, not a
    /// terminal -- it is what "the restore ends the string" claims, and no
    /// more.
    fn strings_ended(bytes: &[u8]) -> (Vec<Vec<u8>>, bool) {
        #[derive(PartialEq)]
        enum Parser {
            Ground,
            Escape,
            Csi,
            Osc,
        }
        let mut state = Parser::Ground;
        let mut string = Vec::new();
        let mut ended = Vec::new();
        for &byte in bytes {
            if byte == 0x18 || byte == 0x1a {
                string.clear();
                state = Parser::Ground;
                continue;
            }
            state = match state {
                Parser::Ground if byte == 0x1b => Parser::Escape,
                Parser::Ground => Parser::Ground,
                Parser::Escape => match byte {
                    b']' => {
                        string.clear();
                        Parser::Osc
                    }
                    b'[' => Parser::Csi,
                    0x1b => Parser::Escape,
                    _ => Parser::Ground,
                },
                Parser::Csi if byte == 0x1b => Parser::Escape,
                Parser::Csi if (0x40..=0x7e).contains(&byte) => Parser::Ground,
                Parser::Csi => Parser::Csi,
                Parser::Osc if byte == 0x1b => {
                    ended.push(std::mem::take(&mut string));
                    Parser::Escape
                }
                Parser::Osc if byte == 0x07 => {
                    ended.push(std::mem::take(&mut string));
                    Parser::Ground
                }
                Parser::Osc => {
                    string.push(byte);
                    Parser::Osc
                }
            };
        }
        (ended, state == Parser::Ground)
    }

    /// A screen that takes part of the first vector carrying a report -- up
    /// to a few bytes into the report -- and everything else whole, keeping
    /// what it was handed.
    struct TearsReports {
        armed: bool,
        wire: Vec<u8>,
    }

    impl Sink for TearsReports {
        fn emit(&mut self, bytes: &[u8]) -> Result<(), Emit> {
            if self.armed {
                if let Some(at) = bytes
                    .windows(REPORT.len())
                    .position(|window| window == REPORT)
                {
                    self.armed = false;
                    let delivered = at + REPORT.len() + 3;
                    self.wire.extend_from_slice(&bytes[..delivered]);
                    return Err(Emit::Partial {
                        delivered,
                        cause: io::Error::new(io::ErrorKind::WriteZero, "torn"),
                    });
                }
            }
            self.wire.extend_from_slice(bytes);
            Ok(())
        }
    }

    #[test]
    fn a_report_the_terminal_took_part_of_ends_the_session_and_the_restore_ends_the_string() {
        // A report written on its own and torn leaves the terminal inside a
        // string sequence. It ends the session, as every torn coordinate-free
        // vector does (the `docs/parity.md` torn-write table), and the
        // restore that follows opens with `ESC`: replayed through a parser,
        // what the terminal took and then each restore end the torn string
        // before any of the restore is read as its argument, the restore's
        // own clear is a whole string of its own, and the parser ends in its
        // ground state.
        let mut shell = shell();
        let mut band = Band::new();
        let mut out = TearsReports {
            armed: true,
            wire: Vec::new(),
        };
        let torn = commit_counted(
            &mut shell,
            &mut band,
            &mut out,
            &mut FrameFailures::default(),
            Instant::now(),
            Reconciled,
        );
        assert!(torn.is_err(), "a torn report did not end the session");
        assert!(out.wire.starts_with(REPORT), "{:?}", out.wire);
        for restore in [
            super::super::term::RESTORE,
            super::super::term::RESTORE_TMUX,
            super::super::term::ABNORMAL_RESTORE,
            super::super::term::ABNORMAL_RESTORE_TMUX,
        ] {
            let mut replayed = out.wire.clone();
            replayed.extend_from_slice(restore.as_bytes());
            let (ended, ground) = strings_ended(&replayed);
            assert!(ground, "{restore:?} left the parser inside a sequence");
            let clear = &super::super::program_status::CLEAR.as_bytes()
                [2..super::super::program_status::CLEAR.len() - 2];
            assert_eq!(
                ended
                    .iter()
                    .filter(|string| string.as_slice() == clear)
                    .count(),
                1,
                "{restore:?}: the clear did not arrive as a string of its own: {ended:?}"
            );
            assert!(
                ended
                    .iter()
                    .all(|string| !string.contains(&0x1b) && !holds(string, b"[?")),
                "{restore:?}: a string took the restore's bytes as its argument: {ended:?}"
            );
        }
    }

    #[test]
    fn a_report_torn_in_the_lead_of_an_update_is_ended_by_the_cleanup_and_dropped() {
        // A report riding the launch update's lead ([`commit_primary`]) and
        // torn there is a tear ahead of the opener: no cell moved, so it is a
        // recovered tear and not the session's end, and the cleanup vector
        // opens with `CAN`, which aborts the string the terminal was left
        // in. The report is gone, as upstream's failed write is.
        let mut shell = shell();
        let mut band = Band::new();
        let mut out = TearsReports {
            armed: true,
            wire: Vec::new(),
        };
        launch_title(&mut shell, &mut band);
        commit_counted(
            &mut shell,
            &mut band,
            &mut out,
            &mut FrameFailures::default(),
            Instant::now(),
            Reconciled,
        )
        .expect("a tear in the lead is recovered");
        assert!(
            out.wire.starts_with(b"\x1b]0;"),
            "the report did not ride the title's lead: {:?}",
            String::from_utf8_lossy(&out.wire)
        );
        assert!(
            holds(&out.wire, super::super::check::RECOVERY_CLEANUP.as_bytes()),
            "no cleanup followed the tear: {:?}",
            String::from_utf8_lossy(&out.wire)
        );
        let (ended, ground) = strings_ended(&out.wire);
        assert!(ground, "the cleanup left the parser inside a sequence");
        assert!(
            ended
                .iter()
                .all(|string| !string.starts_with(b"7501;") && !string.contains(&0x18)),
            "the torn report reached the terminal as a string: {ended:?}"
        );
        // Dropped: the next tick writes no report of the same state.
        let before = out.wire.len();
        commit_counted(
            &mut shell,
            &mut band,
            &mut out,
            &mut FrameFailures::default(),
            Instant::now(),
            Reconciled,
        )
        .expect("the next tick");
        assert!(
            !holds(&out.wire[before..], REPORT),
            "the torn report was offered again"
        );
    }

    // -- a tool group's row drawn again through the diff's bracket ----------
    //
    // A theme switch draws a tool group's rows again as cells whose
    // attributes change (`Grid::retint_document`, TG-REDRAW), and the band
    // writes those cells through `Grid::diff`, which writes each one through
    // `put_unit` and `write_cell` (ENGINE-VS-ANCHOR: fx's frame writer,
    // `src/core/terminal/engine.zig:2548-2589@481104fd`), before
    // `check::preflight` reads the vector (`Band::retint_document`). A call row
    // holding a unit with a variation selector is where the two meet.

    /// One command call, started and settled.
    fn a_command_ran(shell: &mut Fixture, id: &str, command: &str) {
        a_command_came_to(shell, id, command, 0);
    }

    /// One that failed, which keeps a row of its own.
    fn a_command_failed(shell: &mut Fixture, id: &str, command: &str) {
        a_command_came_to(shell, id, command, 3);
    }

    fn a_command_came_to(shell: &mut Fixture, id: &str, command: &str, code: i32) {
        shell.apply(UiEvent::ToolStart {
            call_id: id.to_string(),
            tool: "terminal".to_string(),
            shown: crate::tools::terminal::TERMINAL.shown(&serde_json::json!({
                "action": "exec",
                "command": command,
            })),
        });
        shell.apply(UiEvent::ToolResult {
            call_id: id.to_string(),
            tool: "terminal".to_string(),
            ok: true,
            detail: String::new(),
            outcome: crate::tools::Outcome::Exited(code),
            changes: None,
            file: None,
        });
    }

    /// A group of three calls that failed, so that each has a row, which holds a
    /// unit with a variation selector, and the answer that closes it:
    /// - `├ Exited 3 echo "⚡️" 42 # note`: U+26A1 U+FE0F, two cells, mid-row,
    ///   inside the highlighter's string;
    /// - `├ Exited 3 echo "☀"️ x`: a U+FE0F after the string's closing quote, which
    ///   the grid joins to the quote's one cell across the highlighter's
    ///   sequences (`Grid::place_row`) -- a cell split by a sequence on a real
    ///   tool row, one cell written together as well;
    /// - `└ Couldn't read xx…x⚡️`: U+26A1 U+FE0F in columns 79-80 of an 80-column
    ///   screen, the right margin.
    fn three_selector_calls_then_an_answer(shell: &mut Fixture) {
        a_command_failed(shell, "1", "echo \"\u{26a1}\u{fe0f}\" 42 # note");
        a_command_failed(shell, "2", "echo \"\u{2600}\"\u{fe0f} x");
        let [start, _] = a_call("3", &format!("{}\u{26a1}\u{fe0f}", "x".repeat(62)));
        shell.apply(start);
        shell.apply(UiEvent::ToolResult {
            call_id: "3".to_string(),
            tool: "read_file".to_string(),
            ok: false,
            detail: String::new(),
            outcome: crate::tools::Outcome::Finished,
            changes: None,
            file: None,
        });
        shell.apply(UiEvent::Delta("Done with it.\n".to_string()));
        shell.apply(UiEvent::TurnEnded { failure: None });
        shell.flush_paced();
    }

    const SELECTOR_ROWS: [&str; 3] = [
        "\u{251c} Exited 3 echo \"\u{26a1}\u{fe0f}\"",
        "\u{251c} Exited 3 echo \"\u{2600}\"\u{fe0f}",
        "\u{2514} Couldn't read xxx",
    ];

    /// The cells of the screen's bottom-most row that opens with `row`, and
    /// its line, read off the band's record of the screen.
    fn row_cells(band: &Band, row: &str) -> Option<(u16, Vec<super::super::grid::Cell>)> {
        use super::super::grid::Cell;
        let grid = band.shadow();
        (1..=grid.rows()).rev().find_map(|line| {
            let cells: Vec<Cell> = (1..=grid.cols())
                .filter_map(|column| grid.cell(line, column).cloned())
                .collect();
            let text: String = cells
                .iter()
                .map(|cell| match cell {
                    Cell::Lead { grapheme, .. } => grapheme.as_str(),
                    Cell::Empty => " ",
                    Cell::Continuation => "",
                })
                .collect();
            text.starts_with(row).then_some((line, cells))
        })
    }

    /// The one-based column of the cell on that row whose grapheme is
    /// `grapheme`, and its width.
    fn column_holding(band: &Band, row: &str, grapheme: &str) -> Option<(usize, usize)> {
        use super::super::grid::Cell;
        let (_, cells) = row_cells(band, row)?;
        cells
            .iter()
            .enumerate()
            .find_map(|(index, cell)| match cell {
                Cell::Lead {
                    grapheme: held,
                    width,
                    ..
                } if held == grapheme => Some((index + 1, usize::from(*width))),
                _ => None,
            })
    }

    #[test]
    fn a_tool_rows_selector_glyph_is_drawn_again_in_the_frame_writers_bracket_and_accepted() {
        // Both reviews' join check (train 3). Dark to light and back, each
        // call row's switch is accepted by the check (the debt is paid, and
        // the band records the screen only once the vector has landed); it
        // leaves the row as a fresh landing in that palette leaves it, cell
        // for cell; and the selector units are written as fx's frame writer
        // writes them: `ECH 2` and a `CHA` to the column after a two-cell one
        // mid-row, a `CHA` after a one-cell one, and `?7h` `ECH 2` the unit
        // `?7l`, no anchor, at the margin. The append that landed the rows
        // wrote them as they stand (`frame.rs`'s `place`, upstream's document
        // append).
        //
        // Train 3 ran this at both depths. Since TC-NOTATION the palette is a
        // mode and nothing else, every builtin grey spelt `38;5` at every
        // depth, and the launch reads no `COLORTERM` for it (train 4): one run
        // is both depths', so the greys below hold with no depth to gate them.
        let now = Instant::now();
        let mut failures = FrameFailures::default();
        let mut out = screen();

        // The group drawn fresh on a light screen: what the switch owes.
        let mut fresh = shell_of(24, 80);
        let mut fresh_band = Band::new();
        a_turn_under_way(&mut fresh, &mut fresh_band, &mut out, &mut failures, now);
        fresh.route_bytes(WENT_LIGHT);
        tick(&mut fresh, &mut fresh_band, &mut out, &mut failures, now);
        three_selector_calls_then_an_answer(&mut fresh);
        tick(&mut fresh, &mut fresh_band, &mut out, &mut failures, now);

        let mut shell = shell_of(24, 80);
        let mut band = Band::new();
        a_turn_under_way(&mut shell, &mut band, &mut out, &mut failures, now);
        three_selector_calls_then_an_answer(&mut shell);
        let landed = tick(&mut shell, &mut band, &mut out, &mut failures, now);
        assert!(
            landed.contains("\u{26a1}\u{fe0f}") && !landed.contains("\u{1b}[2X"),
            "the append did not write the rows as they stand: {landed:?}"
        );
        let dark: Vec<_> = SELECTOR_ROWS
            .iter()
            .map(|row| row_cells(&band, row).expect("the call row on the screen").1)
            .collect();

        let (mid, mid_width) = column_holding(&band, SELECTOR_ROWS[0], "\u{26a1}\u{fe0f}")
            .expect("the two-cell selector glyph mid-row");
        let (quote, quote_width) = column_holding(&band, SELECTOR_ROWS[1], "\"\u{fe0f}")
            .expect("the quote the selector was joined to");
        let (margin, margin_width) = column_holding(&band, SELECTOR_ROWS[2], "\u{26a1}\u{fe0f}")
            .expect("the two-cell selector glyph at the margin");
        assert_eq!((mid, mid_width), (18, 2));
        assert_eq!((quote, quote_width), (19, 1));
        assert_eq!(
            (margin, margin_width),
            (79, 2),
            "the glyph does not end in the last column"
        );

        for (report, wanted) in [(WENT_LIGHT, None), (WENT_DARK, Some(&dark))] {
            tick(&mut shell, &mut band, &mut out, &mut failures, now);
            assert!(!shell.owes_retint(), "nothing was owed yet");
            shell.route_bytes(report);
            let written = tick(&mut shell, &mut band, &mut out, &mut failures, now);
            assert!(
                !shell.owes_retint(),
                "the switch's vector was refused: {written:?}"
            );
            assert!(
                written.contains(&format!(
                    "\u{1b}[2X\u{26a1}\u{fe0f}\u{1b}[{}G",
                    mid + mid_width
                )),
                "the mid-row glyph is not cleared and anchored: {written:?}"
            );
            assert!(
                written.contains(&format!("\"\u{fe0f}\u{1b}[{}G", quote + quote_width)),
                "the joined one-cell unit is not anchored: {written:?}"
            );
            let bracket = "\u{1b}[?7h\u{1b}[2X\u{26a1}\u{fe0f}\u{1b}[?7l";
            let at = written
                .find(bracket)
                .unwrap_or_else(|| panic!("no bracket at the margin: {written:?}"));
            let after = &written[at + bracket.len()..];
            let anchored = after.strip_prefix("\u{1b}[").is_some_and(|rest| {
                let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
                digits > 0 && rest[digits..].starts_with('G')
            });
            assert!(!anchored, "anchored past the margin: {written:?}");
            for (index, row) in SELECTOR_ROWS.iter().enumerate() {
                let (_, now_held) = row_cells(&band, row).expect("the call row");
                let owed = match wanted {
                    Some(dark) => dark[index].clone(),
                    None => row_cells(&fresh_band, row).expect("the fresh row").1,
                };
                assert!(
                    now_held == owed,
                    "{row:?}: drawn again, not as a fresh landing:\n{now_held:?}\n{owed:?}"
                );
            }
        }
        // Back on the dark screen: the string's and the statusline's greys,
        // as the group's first landing had them.
        assert_eq!(on_screen(&band, SELECTOR_ROWS[0], "\u{26a1}"), Some(250));
        assert_eq!(on_screen(&band, SELECTOR_ROWS[1], "\"\u{fe0f}"), Some(250));
        assert_eq!(on_screen(&band, SELECTOR_ROWS[2], "\u{26a1}"), Some(245));
    }

    /// Every SGR a frame wrote that names a colour in the direct notation
    /// (`38;2;...`, `48;2;...`): none, as fx's builtins are `38;5` at every
    /// depth.
    fn direct_colours(written: &str) -> Vec<String> {
        let mut found = Vec::new();
        for (index, _) in written.match_indices("\u{1b}[") {
            let rest = &written[index + 2..];
            let Some(end) = rest.find(|c: char| c.is_ascii_alphabetic()) else {
                continue;
            };
            if rest.as_bytes()[end] != b'm' {
                continue;
            }
            let params: Vec<&str> = rest[..end].split(';').collect();
            if params
                .windows(2)
                .any(|pair| matches!(pair, ["38" | "48", "2"]))
            {
                found.push(rest[..end].to_string());
            }
        }
        found
    }

    #[test]
    fn a_2026_servers_version_and_protocol_rows_are_spelt_as_upstream_spells_its_greys() {
        // Train 4's join of MCP-E and TC-NOTATION: a stdio server that meets
        // fx's `server/discover` probe as a 2026-07-28 server (MCP-E's era,
        // `tests/support/mcp_discover_fixture.sh` `modern`), its version as
        // `/mcp show` says it (a neutral notice, `mcp::command::show`) and as
        // the `/mcp` menu's server screen says it (`protocol`, `fact_row`),
        // written by the frame and drawn again across a theme switch. Every
        // grey there is spelt `38;5`, fx's literal (`theme.zig:75-159`
        // `@481104fd`): the notice grey 250 dark, 241 light, and the menu's
        // dim label 247 light. The palette is a mode and nothing else, and the
        // launch reads `COLORTERM` for the Ultra mark alone (`tui::run`), so
        // this palette is the one a truecolor launch builds too.
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/support/mcp_discover_fixture.sh");
        let home = tempfile::tempdir().expect("a home");
        let workspace = tempfile::tempdir().expect("a workspace");
        let root = workspace.path().join("work");
        std::fs::create_dir(&root).expect("the workspace directory");
        let xfx = home.path().join(".xfx");
        std::fs::create_dir(&xfx).expect("~/.xfx");
        let profile = xfx.join("mcp.json");
        let entry = serde_json::json!({
            "command": "/bin/sh",
            "args": [&fixture],
            "env": {"MCP_DISCOVER_MODE": "modern"},
        });
        std::fs::write(
            &profile,
            serde_json::json!({"mcpServers": {"probe": entry}}).to_string(),
        )
        .expect("the profile");
        let runtime = crate::mcp::McpRuntime::new(crate::mcp::Paths {
            profile: Some(profile),
            settings: Some(xfx.join("settings.json")),
            workspace: root.clone(),
        });
        runtime.start_and_wait(Duration::from_secs(60));
        // The startup reload is over; the server's connection is its own
        // thread's: up to a minute for a state correct code reaches at once.
        let deadline = Instant::now() + Duration::from_secs(60);
        let view = loop {
            let view = runtime
                .views()
                .into_iter()
                .find(|view| view.name == "probe")
                .expect("the server");
            if !matches!(
                view.connection,
                crate::mcp::runtime::Connection::Connecting
                    | crate::mcp::runtime::Connection::Retrying
            ) {
                break view;
            }
            assert!(Instant::now() < deadline, "never settled: {view:?}");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(
            view.protocol_version.as_deref(),
            Some("2026-07-28"),
            "not served in its era: {view:?}"
        );
        let config = RuntimeConfig::load_with(
            &Environment::new(Some(home.path().to_path_buf()), BTreeMap::new()),
            &root,
        )
        .expect("load a configuration");
        let (work, _work, _control) = crate::tui::worker::WorkHandle::detached();
        let mut shell = Fixture {
            handle: work.clone(),
            shell: Shell::new(
                &config,
                crate::tui::layout::solve(24, 120, 1).expect("a band"),
                crate::tui::theme::Palette {
                    mode: crate::tui::theme::Mode::Dark,
                },
                false,
                work.with_mcp(std::sync::Arc::clone(&runtime)),
            )
            .anchored(),
            _work,
            _control,
            _home: home,
            _workspace: workspace,
        };
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        tick(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
        );

        // Frames until one has written `needle`, the MCP runtime's answer
        // being another thread's: what every frame wrote, in order.
        let until = |shell: &mut Fixture,
                     band: &mut Band,
                     out: &mut FlakyScreen,
                     failures: &mut FrameFailures,
                     needle: &str| {
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut written = String::new();
            while !written.contains(needle) {
                assert!(
                    Instant::now() < deadline,
                    "never written: {needle:?}\n{written:?}"
                );
                std::thread::sleep(Duration::from_millis(20));
                shell.settle_band(Instant::now());
                written.push_str(&tick(shell, band, out, failures, Instant::now()));
            }
            written
        };

        shell.route_read(b"/mcp show probe\r");
        let shown = until(&mut shell, &mut band, &mut out, &mut failures, "2026-07-28");
        assert_eq!(
            fg_spelt(&shown, "version    2026-07-28").as_deref(),
            Some("38;5;250"),
            "{shown:?}"
        );
        assert_eq!(direct_colours(&shown), Vec::<String>::new(), "{shown:?}");

        shell.route_bytes(WENT_LIGHT);
        let light = tick(
            &mut shell,
            &mut band,
            &mut out,
            &mut failures,
            Instant::now(),
        );
        assert_eq!(
            fg_spelt(&light, "2026-07-28").as_deref(),
            Some("38;5;241"),
            "the version row was not drawn again in the light notice grey: {light:?}"
        );
        assert_eq!(direct_colours(&light), Vec::<String>::new(), "{light:?}");

        shell.route_read(b"/mcp\r");
        shell.settle_band(Instant::now() + Duration::from_secs(1));
        // An Enter more than `MCP_ENTER_HELD` after the one before it.
        std::thread::sleep(Duration::from_millis(600));
        shell.route_read(b"\r");
        let server = until(&mut shell, &mut band, &mut out, &mut failures, "protocol");
        assert_eq!(
            shell.mcp_screen(),
            Some(super::super::mcp_menu::Screen::Server)
        );
        assert!(server.contains("2026-07-28"), "{server:?}");
        assert_eq!(
            fg_spelt(&server, "protocol").as_deref(),
            Some("38;5;247"),
            "{server:?}"
        );
        assert_eq!(direct_colours(&server), Vec::<String>::new(), "{server:?}");
        runtime.shutdown();
    }

    // -----------------------------------------------------------------------
    // Train 7, join check 1 (a): MODELS-REASK's catalog answer x STOP-NEXT-2's
    // stop window
    // -----------------------------------------------------------------------

    /// The catalog row the join's answer lists.
    fn joined_row() -> crate::provider::model::CatalogEntry {
        crate::provider::model::CatalogEntry {
            id: "vendor/joined".to_string(),
            aliases: Vec::new(),
            name: None,
            efforts: Vec::new(),
            max_context: None,
            facts: crate::provider::model::ModelFacts::default(),
        }
    }

    /// The program status reports and window titles `wire` holds, in order.
    fn reports_and_titles(wire: &[u8]) -> Vec<String> {
        let text = String::from_utf8_lossy(wire);
        let mut found = Vec::new();
        let mut rest: &str = &text;
        loop {
            let report = rest.find("\u{1b}]7501;");
            let title = rest.find("\u{1b}]0;");
            let at = match (report, title) {
                (Some(r), Some(t)) => r.min(t),
                (Some(r), None) => r,
                (None, Some(t)) => t,
                (None, None) => break,
            };
            let tail = &rest[at..];
            let end = tail.find("\u{1b}\\").map_or(tail.len(), |e| e + 2);
            found.push(tail[..end].to_string());
            rest = &tail[end..];
        }
        found
    }

    /// Every control message the shell has sent since the last call.
    fn controls(shell: &mut Fixture) -> Vec<crate::tui::bridge::TurnControl> {
        let mut sent = Vec::new();
        while let Ok(message) = shell._control.try_recv() {
            sent.push(message);
        }
        sent
    }

    #[test]
    fn a_catalog_answer_read_in_a_stops_window_reaches_the_band_and_leaves_the_stop_as_it_was() {
        // MODELS-REASK: a prompt past a failed catalog's hold asks the
        // runtime to read it again (`noteModelCatalogActivity`,
        // `src/main.zig:1225-1232@481104fd`), and `/model` over the failure
        // says `loading models…` until the answer lands (`refreshMenuLocked`,
        // `model_cache_runtime.zig:1046-1050`); the answer is told by the
        // read's own thread, whatever the work is doing. STOP-NEXT-2: after a
        // Ctrl-C the stopped turn's text is held for its end (`Shell::late`),
        // dropped with the stop's own end or an emptied drain, presented with
        // a finish; and the stop reports `idle`, its `Cancelled` frame, then
        // the title. The catalog's answer is neither text nor a row: read in
        // the stop's window -- with the stop's own end, with a finish, in a
        // drain that empties before the end, or in the keystroke's own tick --
        // it reaches the band at once (the menu lists its row, and activity
        // may ask again: `catalog_nudged` cleared), and every report, title
        // and `Cancelled` line the stop writes is what it writes without it.
        let row = joined_row();
        let mut got = Vec::new();
        for case in [
            "with the stop's own end",
            "with a finished end",
            "in a drain that empties before the end",
            "in the keystroke's own tick",
        ] {
            let mut runs = Vec::new();
            for answered in [false, true] {
                let mut shell = shell_of(40, 120);
                let mut band = Band::new();
                let mut out = StatusScreen::default();
                shell.apply(UiEvent::CatalogUnread {
                    provider: crate::provider::ProviderId::Gateway,
                    retry: Some(crate::provider::model::CatalogRetry::Unreachable),
                    // A hold that ends as it is told: due on any boot clock,
                    // where a minute back is not on a machine booted less
                    // than a minute ago.
                    retry_at: catalog_due(Duration::ZERO),
                });
                launch_title(&mut shell, &mut band);
                status_tick(&mut shell, &mut band, &mut out);
                shell.route_bytes(b"go\r");
                status_tick(&mut shell, &mut band, &mut out);
                shell.start_turn();
                shell.settle_band(Instant::now());
                status_tick(&mut shell, &mut band, &mut out);
                // The prompt asked, and the ask is pending: the runtime reads
                // beside the turn and tells its answer when it lands.
                let asked = controls(&mut shell);
                assert!(
                    asked.contains(&crate::tui::bridge::TurnControl::Catalog(
                        crate::tui::bridge::CatalogAsk::ACTIVITY
                    )),
                    "{case}: the prompt asked nothing: {asked:?}"
                );
                let before = out.vectors.len();
                let own_tick = case == "in the keystroke's own tick";
                shell.route_bytes(&[0x03]);
                if !own_tick {
                    status_tick(&mut shell, &mut band, &mut out);
                }
                // `/model` while the stopped turn unwinds: over the failure,
                // `loading models…`, and asked again.
                shell.route_bytes(b"/model\r");
                if !own_tick {
                    status_tick(&mut shell, &mut band, &mut out);
                }
                let loading = holds(
                    &out.vectors[before..].concat(),
                    "loading models\u{2026}".as_bytes(),
                );
                let stop = controls(&mut shell);
                let (events, mut receiver) = tokio::sync::mpsc::channel(bridge::UI_EVENTS);
                events
                    .try_send(UiEvent::Delta("LATE-ANSWER\n".to_string()))
                    .expect("room");
                if answered {
                    events
                        .try_send(UiEvent::CatalogLoaded {
                            provider: crate::provider::ProviderId::Gateway,
                            entries: vec![row.clone()],
                            // Activity is owed the next read at once.
                            due: catalog_due(Duration::ZERO),
                        })
                        .expect("room");
                }
                let mut before_the_end = false;
                if case == "in a drain that empties before the end" {
                    take_ui_events(&mut shell, &mut receiver);
                    shell.settle_band(Instant::now());
                    status_tick(&mut shell, &mut band, &mut out);
                    before_the_end = holds(&out.vectors[before..].concat(), b"vendor/joined");
                }
                let end = if case == "with a finished end"
                    || case == "in a drain that empties before the end"
                {
                    None
                } else {
                    Some(super::super::bridge::TURN_CANCELLED.to_string())
                };
                events
                    .try_send(UiEvent::TurnEnded { failure: end })
                    .expect("room");
                for _ in 0..3 {
                    take_ui_events(&mut shell, &mut receiver);
                }
                shell.handle.give_back();
                shell.flush_paced();
                for _ in 0..3 {
                    shell.settle_band(Instant::now());
                    status_tick(&mut shell, &mut band, &mut out);
                }
                let wire = out.vectors[before..].concat();
                let shown = holds(&wire, b"vendor/joined");
                // Activity after it: the menu closed, a prompt submitted.
                shell.route_bytes(b"\x1b");
                shell.settle_input(Instant::now() + Duration::from_millis(60));
                let _ = controls(&mut shell);
                shell.route_bytes(b"next\r");
                let after = controls(&mut shell);
                let asks_again = after.contains(&crate::tui::bridge::TurnControl::Catalog(
                    crate::tui::bridge::CatalogAsk::ACTIVITY,
                ));
                let order = reports_and_titles(&wire);
                let idle = find(&wire, IDLE.as_bytes());
                let cancelled = find(&wire, b"Cancelled");
                let title = find(&wire, b"\x1b]0;go\x1b\\");
                runs.push((
                    order,
                    wire.windows(b"Cancelled".len())
                        .filter(|w| *w == b"Cancelled")
                        .count(),
                    holds(&wire, b"LATE-ANSWER"),
                    matches!((idle, cancelled, title), (Some(i), Some(c), Some(t)) if i < c && c < t),
                    stop.iter()
                        .filter(|m| matches!(m, crate::tui::bridge::TurnControl::Cancel { .. }))
                        .count(),
                    (
                        // With the answer: whether a frame said `loading
                        // models…` before it came (none comes between
                        // `/model` and the answer in the keystroke's own
                        // tick); without it, whether any did.
                        if answered {
                            loading
                        } else {
                            holds(&wire, "loading models\u{2026}".as_bytes())
                        },
                        shown,
                        before_the_end,
                        asks_again,
                    ),
                ));
            }
            let (without, with) = (&runs[0], &runs[1]);
            got.push((
                case,
                // The stop's reports and titles, its Cancelled lines, its
                // late text and its one stop: as without the answer.
                with.0 == without.0,
                with.1 == without.1,
                with.2 == without.2,
                with.3 && without.3,
                with.4 == 1 && without.4 == 1,
                // Without the answer: `loading models…`, no row, no ask.
                without.5,
                // With it: the row, before the end where the drain came
                // first, and activity asks again.
                with.5,
            ));
            assert!(
                with.0 == without.0,
                "{case}: the reports and titles moved: {:?} against {:?}",
                with.0,
                without.0
            );
        }
        let before_the_end = |case: &str| case == "in a drain that empties before the end";
        let framed = |case: &str| case != "in the keystroke's own tick";
        assert_eq!(
            got,
            got.iter()
                .map(|(case, ..)| (
                    *case,
                    true,
                    true,
                    true,
                    true,
                    true,
                    (true, false, false, false),
                    (framed(case), true, before_the_end(case), true),
                ))
                .collect::<Vec<_>>(),
            "each: the stop as without the answer (reports and titles, Cancelled lines, late \
             text, idle < Cancelled < title, one stop); without the answer the menu says \
             `loading models…` and nothing asks again; with it the menu said so until the \
             answer (when a frame came between), the row is shown (before the end when its \
             drain came first) and activity asks again"
        );
    }

    #[test]
    fn a_stops_held_rows_over_a_groups_long_rows_are_written_as_their_text_lays() {
        // Train 8, join check 1 (GRID-ROW-COST x STOP-NEXT-2). GRID-ROW-COST:
        // the frames keep, for each row they place, the text it was laid
        // from, and answer for a row left in place from that record, which
        // holds only while every change to a row's cells forgets its text.
        // STOP-NEXT-2: after a Ctrl-C the stopped turn's text is held for its
        // end, and a tool row read behind held text is held with it
        // (`Shell::late`), then written -- with the stop's own end, with a
        // finish (the text too), or when a drain empties before the end.
        // Here the stop comes over an open group of two long calls (one
        // letter under 64 Ki marks each, as GRID-ROW-COST's session case has
        // them); behind it, late text, a read joining the group and the
        // first long call's result. A tick while they are held (a drain its
        // bound cut short) leaves the group as it was; the ticks after they
        // are written show the read and the result. After every tick: no
        // vector refused, and every row the shadow says was laid from a text
        // holds a fresh placement of it (`Grid::stale_laid_rows`).
        let marks = "\u{301}".repeat(64 * 1024);
        let mut got = Vec::new();
        for case in [
            "the stop's own end",
            "a finished end",
            "a drain that empties before the end",
        ] {
            let mut shell = shell_of(30, 100);
            let mut band = Band::new();
            let mut failures = FrameFailures::default();
            let mut out = screen();
            let now = Instant::now();
            let held = |shell: &Fixture, band: &Band, failures: &FrameFailures, step: &str| {
                assert!(
                    failures.first.is_none(),
                    "{case}, {step}: a vector was refused: {:?}",
                    failures.first
                );
                assert_eq!(
                    band.shadow().stale_laid_rows(&shell.geometry),
                    Vec::<u16>::new(),
                    "{case}, {step}: rows that are not what their text lays"
                );
            };
            let read = |id: &str, path: &str| UiEvent::ToolStart {
                call_id: id.to_string(),
                tool: "read_file".to_string(),
                shown: crate::tools::read::READ_FILE.shown(&serde_json::json!({ "path": path })),
            };
            let result = |id: &str, tool: &str| UiEvent::ToolResult {
                call_id: id.to_string(),
                tool: tool.to_string(),
                ok: true,
                detail: String::new(),
                outcome: crate::tools::Outcome::Finished,
                changes: None,
                file: None,
            };
            tick(&mut shell, &mut band, &mut out, &mut failures, now);
            shell.route_bytes(b"go\r");
            shell.start_turn();
            tick(&mut shell, &mut band, &mut out, &mut failures, now);
            for k in 0..2 {
                shell.apply(
                    UiEvent::ToolStart {
                        call_id: format!("g{k}"),
                        tool: "glob_files".to_string(),
                        shown: crate::tools::read::GLOB_FILES
                            .shown(&serde_json::json!({ "pattern": format!("{k}a{marks}") })),
                    }
                    .made_inert(),
                );
                tick(&mut shell, &mut band, &mut out, &mut failures, now);
                held(&shell, &band, &failures, "a long call started");
            }
            for k in 0..3 {
                let id = format!("r{k}");
                for event in [read(&id, "early.txt"), result(&id, "read_file")] {
                    shell.apply(event.made_inert());
                    tick(&mut shell, &mut band, &mut out, &mut failures, now);
                    held(&shell, &band, &failures, "a read joined");
                }
            }
            // The case's premise: the long rows are on the screen, laid from
            // their text, and the appends above left them where they are.
            let premise = band.shadow().longest_laid() > marks.len();
            // The stop, over the open group.
            shell.route_bytes(&[0x03]);
            tick(&mut shell, &mut band, &mut out, &mut failures, now);
            held(&shell, &band, &failures, "the stop");
            // Behind it: late text, a read joining, the first long call's
            // result -- in a drain its bound cut short, so held.
            shell.apply(UiEvent::Delta("LATE-TEXT\n".to_string()).made_inert());
            shell.apply(read("late", "late.txt").made_inert());
            shell.apply(result("g0", "glob_files").made_inert());
            shell.ui_events_taken(false);
            let holding = tick(&mut shell, &mut band, &mut out, &mut failures, now);
            held(&shell, &band, &failures, "the rows held");
            let mut after = String::new();
            if case == "a drain that empties before the end" {
                shell.ui_events_taken(true);
                after.push_str(&tick(&mut shell, &mut band, &mut out, &mut failures, now));
                held(&shell, &band, &failures, "a drain emptied");
            }
            let end = (case == "the stop's own end")
                .then(|| super::super::bridge::TURN_CANCELLED.to_string());
            shell.apply(UiEvent::TurnEnded { failure: end }.made_inert());
            shell.ui_events_taken(true);
            shell.flush_paced();
            for step in ["the end", "the next tick"] {
                after.push_str(&tick(&mut shell, &mut band, &mut out, &mut failures, now));
                held(&shell, &band, &failures, step);
            }
            // The second long call, still running when the turn ended, was
            // stopped with it; both long rows were written again, and the
            // frames after them know them by their text.
            let known_after = band.shadow().longest_laid() > marks.len();
            got.push((
                case,
                premise,
                holding.contains("late.txt"),
                holding.contains("LATE-TEXT"),
                after.contains("late.txt"),
                after.contains("LATE-TEXT"),
                known_after,
            ));
        }
        assert_eq!(
            got,
            vec![
                ("the stop's own end", true, false, false, true, false, true),
                ("a finished end", true, false, false, true, true, true),
                (
                    "a drain that empties before the end",
                    true,
                    false,
                    false,
                    true,
                    false,
                    true
                ),
            ],
            "each: the long rows laid from their text before the stop; nothing held written \
             while held; then the held read written, the late text only with a finish, and \
             the long rows known by their text again"
        );
    }

    /// A terminal holding `bytes` that stays readable until all of them are
    /// read: [`burst`]'s `ready` is true while any is left, and a read takes
    /// up to a buffer of them. [`Self::turn`] runs one turn and says how many
    /// have been read in all.
    struct Readable {
        bytes: Vec<u8>,
        at: std::cell::Cell<usize>,
    }

    impl Readable {
        fn turn(&self, shell: &mut Shell) -> usize {
            let mut buffer = [0u8; BURST_BYTES];
            burst(
                shell,
                &mut buffer,
                || Ok(self.at.get() < self.bytes.len()),
                |buffer| {
                    let at = self.at.get();
                    let taken = buffer.len().min(self.bytes.len() - at);
                    buffer[..taken].copy_from_slice(&self.bytes[at..at + taken]);
                    self.at.set(at + taken);
                    Ok(taken)
                },
            )
            .expect("a turn's reads");
            self.at.get()
        }
    }

    /// The composer's row as plain text: the band's row that starts with
    /// its marker once its colours are taken out, its padding cut.
    fn composer(shell: &Shell) -> String {
        shell
            .band_rows()
            .into_iter()
            .map(|row| plain(&row))
            .find(|row| row.starts_with(COMPOSER_MARKER))
            .map(|row| row.trim_end().to_string())
            .unwrap_or_default()
    }

    /// `row` without its `CSI … m` colour sequences.
    fn plain(row: &str) -> String {
        let mut out = String::new();
        let mut chars = row.chars();
        while let Some(c) = chars.next() {
            if c == '\u{1b}' {
                for c in chars.by_ref() {
                    if c == 'm' {
                        break;
                    }
                }
                continue;
            }
            out.push(c);
        }
        out
    }

    #[test]
    fn a_delivery_past_the_32nd_read_goes_on_into_the_next_turn_unsettled() {
        // fx carries a burst still readable after its 32nd read into the next
        // turn without settling it (`event_loop.zig:109-112@481104fd`), so
        // input behind a paste's end marker more than 4 KiB down one delivery
        // is still behind it. A pty cannot hold that much at once -- macOS's
        // raw input queue takes 1 022 bytes (the receipt's `pty-queue.txt`)
        // -- so this is the loop's own turn, fed by a terminal that stays
        // readable until every byte is read.
        let mut shell = shell();
        shell.route_read(b"prior");
        shell.end_delivery();
        let mut bytes = b"\x1b[200~new\x1b[201~".to_vec();
        bytes.extend(std::iter::repeat_n(b'x', READ_BURSTS * BURST_BYTES));
        bytes.extend(b"\r");
        let terminal = Readable {
            bytes,
            at: std::cell::Cell::new(0),
        };

        // The first turn stops at the cap with input still waiting, and the
        // paste has not ended: its end is the delivery's, and the delivery
        // goes on.
        assert_eq!(terminal.turn(&mut shell), READ_BURSTS * BURST_BYTES);
        assert_eq!(
            composer(&shell),
            format!("{COMPOSER_MARKER} prior"),
            "the delivery was settled at the 32nd read"
        );
        assert!(shell._work.try_recv().is_err(), "a turn was started");

        // The second reads the rest, the Enter among it, and finds nothing:
        // the paste stands, the Enter behind its marker is counted, and the
        // warning is said.
        assert_eq!(terminal.turn(&mut shell), terminal.bytes.len());
        assert_eq!(composer(&shell), format!("{COMPOSER_MARKER} priornew"));
        assert!(
            shell._work.try_recv().is_err(),
            "the Enter more than 32 reads behind the end marker submitted the draft"
        );
        assert_eq!(
            shell.status_noted(),
            Some("Input that arrived right after the paste was ignored.")
        );

        // An Enter of its own, once the input has been quiet, sends the draft.
        shell.end_delivery_at(Instant::now() + super::super::input::Decoder::PASTE_QUIET);
        shell.route_read(b"\r");
        shell.end_delivery();
        assert!(
            matches!(
                shell._work.try_recv(),
                Ok(crate::tui::bridge::TurnWork::Submit(prompt)) if prompt == "priornew"
            ),
            "an Enter of its own did not send the draft"
        );
    }

    // -----------------------------------------------------------------------
    // COMPACT-NOTICE-LATE
    // -----------------------------------------------------------------------

    /// Upstream's sentence for a stopped compaction (`compactionFeedbackLabel`,
    /// `src/core/output/activity_status.zig:43-67@481104fd`).
    const COMPACTION_CANCELLED: &str = "Compaction cancelled. Try /compact again when ready.";

    /// Whether one of the band's rows says `needle`.
    fn band_says(shell: &Shell, needle: &str) -> bool {
        shell.band_rows().iter().any(|row| row.contains(needle))
    }

    /// [`shell`], with a turn in its conversation as `/status` reads it, so a
    /// `/compact` has something to compact.
    fn shell_with_a_turn() -> Fixture {
        let shell = shell();
        let config = RuntimeConfig::load_with(
            &Environment::new(Some(shell._home.path().to_path_buf()), BTreeMap::new()),
            &shell._workspace.path().join("work"),
        )
        .expect("load a configuration");
        let mut snapshot = crate::output::StatusSnapshot::new(
            &config,
            crate::build_info(),
            crate::output::SessionFacts::default(),
        );
        snapshot.history_turns = 1;
        shell.handle.publish_status(snapshot);
        shell
    }

    #[test]
    fn a_stopped_compactions_sentence_the_next_line_took_away_stays_away() {
        // PR #82's CI, `ctrl_c_stops_a_compaction_that_is_waiting_for_its_notes`
        // (`tests/tui.rs`): the row said the sentence, the line sent took it
        // away, and it was back in the same frame, under `third question`, and
        // stayed. The runtime sends a compaction's ending before it gives its
        // place back (`run_compact`, then `turn_loop`'s `fetch_sub`), so a tick
        // whose drain came before both and whose settle came after them finds
        // nothing in hand with the ending still on the channel. Upstream's
        // line dismisses the sentence for good: its settle reaches only an
        // operation that is still running (`State.settle`,
        // `src/core/output/compaction_activity.zig:118-120@481104fd`), and a
        // dismissed one stays dismissed (`:129-137`, `visible`, `:52-53`).
        //
        // The schedule is the loop's own (`session`): the keys, then the
        // drain, then the settle, with the runtime's two steps between one
        // tick's drain and its settle. The next line is typed as a person
        // types it: once the row says the sentence. The lines: a prompt;
        // `/compact`, whose new compaction the stale ending would settle; a
        // command that sends the runtime nothing; a prompt after an automatic
        // compaction stopped inside its turn. And the Escape, which takes the
        // sentence away too (`dismissCompactionFeedback`,
        // `src/core/app/input_interrupt_runtime.zig:57-65@481104fd`).
        let mut got = Vec::new();
        for case in [
            "a prompt",
            "/compact",
            "/version",
            "an Escape",
            "a prompt after an automatic one",
        ] {
            let automatic = case.ends_with("automatic one");
            let mut shell = if automatic {
                let (mut shell, _, _) = status_running(b"go\r");
                shell.apply(UiEvent::Compaction(crate::tui::compaction::Update::Began {
                    automatic: true,
                }));
                shell
            } else {
                let mut shell = shell_with_a_turn();
                shell.route_bytes(b"/compact\r");
                // The runtime took it: it is waiting for its notes.
                assert_eq!(
                    shell._work.try_recv().ok(),
                    Some(crate::tui::bridge::TurnWork::Compact),
                    "{case}"
                );
                shell
            };
            shell.settle_band(Instant::now());
            shell.route_bytes(&[0x03]);
            shell.settle_band(Instant::now());
            assert!(band_says(&shell, "Stopping compaction"), "{case}");
            let (events, mut receiver) = mpsc::channel(bridge::UI_EVENTS);
            // The tick the runtime ends in. Its drain finds nothing...
            take_ui_events(&mut shell, &mut receiver);
            // ...the runtime says how it ended and gives its place back...
            events
                .try_send(UiEvent::Compaction(
                    crate::tui::compaction::Update::Settled(
                        crate::tui::compaction::Feedback::Cancelled,
                    ),
                ))
                .expect("room");
            if automatic {
                events
                    .try_send(UiEvent::TurnEnded {
                        failure: Some(bridge::TURN_CANCELLED.to_string()),
                    })
                    .expect("room");
            }
            shell.handle.give_back();
            // ...and the tick settles.
            shell.settle_band(Instant::now());
            let mut ticks = 0;
            while !band_says(&shell, COMPACTION_CANCELLED) {
                ticks += 1;
                assert!(
                    ticks <= 3,
                    "{case}: the sentence never came: {:?}",
                    shell.band_rows()
                );
                take_ui_events(&mut shell, &mut receiver);
                shell.settle_band(Instant::now());
            }
            match case {
                "/compact" => shell.route_bytes(b"/compact\r"),
                "/version" => shell.route_bytes(b"/version\r"),
                "an Escape" => {
                    shell.route_bytes(&[0x1b]);
                    // Alone long enough to be the key (`settle_input`).
                    shell.settle_input(
                        Instant::now()
                            + crate::tui::input::Decoder::ESC_TIMEOUT
                            + Duration::from_millis(1),
                    );
                }
                _ => shell.route_bytes(b"third question\r"),
            }
            // The row as the line or the Escape left it, before anything more
            // is read.
            shell.settle_band(Instant::now());
            let cleared = !band_says(&shell, COMPACTION_CANCELLED);
            for _ in 0..3 {
                take_ui_events(&mut shell, &mut receiver);
                shell.settle_band(Instant::now());
            }
            got.push((
                case,
                cleared,
                band_says(&shell, COMPACTION_CANCELLED),
                band_says(&shell, "Compacting 0%"),
            ));
        }
        assert_eq!(
            got,
            [
                ("a prompt", true, false, false),
                ("/compact", true, false, true),
                ("/version", true, false, false),
                ("an Escape", true, false, false),
                ("a prompt after an automatic one", true, false, false),
            ],
            "each: (the line or the Escape took the sentence away, the sentence on the row \
             three drains later, the new compaction's own row)"
        );
    }

    #[test]
    fn a_line_after_a_stop_that_dropped_the_compaction_has_its_turn_to_itself() {
        // Upstream settles a queued compaction cancelled at the stop's own
        // keystroke (`cancelActiveOperation` -> `cancelContextCompaction`,
        // `src/core/app/input_interrupt_runtime.zig:77-90@481104fd`,
        // `src/core/agent/worker_runtime.zig:1007-1009`), so the next line
        // takes its sentence away (`submit`,
        // `src/core/app/input_submit_runtime.zig:639-647`) and that line's
        // turn has the row to itself. The drop here is the real runtime loop's
        // (`super::super::worker::loop_reads_its_control`); the line's turn is
        // the band's events. Two schedules: the line pasted into the tick after
        // the drop, read before that tick's drain; and the line typed with the
        // stop, before the runtime read it.
        let mut got = Vec::new();
        for case in [
            "the line in the tick after the drop",
            "the line with the stop",
        ] {
            let mut shell = shell_with_a_turn();
            let (events, mut receiver) = mpsc::channel(bridge::UI_EVENTS);
            shell.route_bytes(b"/compact\r");
            shell.route_bytes(&[0x03]);
            if case == "the line with the stop" {
                shell.route_bytes(b"next question\r");
            }
            shell.settle_band(Instant::now());
            // A tick. Its drain finds nothing, the runtime reads the stop and
            // drops the compaction it never took, and the tick settles.
            take_ui_events(&mut shell, &mut receiver);
            let stop = shell._control.try_recv().expect("the stop went out");
            crate::tui::worker::loop_reads_its_control(
                &shell.handle,
                &mut shell._work,
                vec![stop],
                &events,
            );
            shell.settle_band(Instant::now());
            if case == "the line in the tick after the drop" {
                shell.route_bytes(b"next question\r");
            }
            take_ui_events(&mut shell, &mut receiver);
            shell.settle_band(Instant::now());
            // The line's turn: the runtime takes it, starts it, ends it.
            assert!(
                matches!(
                    shell._work.try_recv(),
                    Ok(crate::tui::bridge::TurnWork::Submit(_))
                ),
                "{case}: the line is the work left"
            );
            shell.start_turn();
            take_ui_events(&mut shell, &mut receiver);
            shell.settle_band(Instant::now());
            let during = (
                band_says(&shell, "Stopping compaction"),
                band_says(&shell, COMPACTION_CANCELLED),
            );
            shell.apply(UiEvent::TurnEnded { failure: None });
            shell.handle.give_back();
            for _ in 0..3 {
                take_ui_events(&mut shell, &mut receiver);
                shell.settle_band(Instant::now());
            }
            let after = (
                band_says(&shell, "Stopping compaction"),
                band_says(&shell, COMPACTION_CANCELLED),
            );
            got.push((case, during, after));
        }
        assert_eq!(
            got,
            [
                (
                    "the line in the tick after the drop",
                    (false, false),
                    (false, false)
                ),
                ("the line with the stop", (false, false), (false, false)),
            ],
            "each: (`Stopping compaction`, the sentence) during the line's turn, then after it"
        );
    }

    // -----------------------------------------------------------------------
    // the `@` list's height and scroll
    // -----------------------------------------------------------------------

    /// The `@` list's rows as the band paints them now: each row's path and
    /// whether the grey bar is on it.
    fn at_rows(shell: &Shell) -> Vec<(String, bool)> {
        const PATH: usize = "items/f-01.txt".len();
        shell
            .band_rows()
            .iter()
            .filter_map(|row| {
                // The letters the query matched are bold inside the path.
                let mut text = String::new();
                let mut rest = row.as_str();
                while let Some(at) = rest.find('\u{1b}') {
                    text.push_str(&rest[..at]);
                    rest = &rest[at..];
                    rest = rest.find('m').map_or("", |end| &rest[end + 1..]);
                }
                text.push_str(rest);
                let at = text.find("items/f-")?;
                let path = text.get(at..at + PATH)?.to_string();
                Some((path, row.contains(shell.palette().selected().as_str())))
            })
            .collect()
    }

    /// The paths `first..=last` of the thirty, and which of them has the bar.
    fn at_window(first: usize, last: usize, marked: usize) -> Vec<(String, bool)> {
        (first..=last)
            .map(|n| (format!("items/f-{n:02}.txt"), n == marked))
            .collect()
    }

    /// A session at `rows` x `cols` in a workspace of thirty files every
    /// ranking ties on (`items/f-01.txt` .. `items/f-30.txt`, the scenarios'
    /// `p5-input-at-height-ws`), with `@f-` typed and its ten rows painted.
    struct AtList {
        shell: Fixture,
        band: Band,
        out: FlakyScreen,
        failures: FrameFailures,
    }

    impl AtList {
        fn open(rows: u16, cols: u16) -> Self {
            let shell = shell_of(rows, cols);
            let items = shell._workspace.path().join("work").join("items");
            std::fs::create_dir(&items).expect("a folder");
            for n in 1..=30 {
                std::fs::write(items.join(format!("f-{n:02}.txt")), "x\n").expect("a file");
            }
            let mut list = Self {
                shell,
                band: Band::new(),
                out: screen(),
                failures: FrameFailures::default(),
            };
            list.shell.route_bytes(b"@f-");
            let deadline = Instant::now() + crate::process::START_PATIENCE;
            while at_rows(&list.shell).len() < 6 {
                assert!(
                    Instant::now() < deadline,
                    "the list never arrived: {:?}",
                    list.shell.band_rows()
                );
                list.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
            list.tick();
            list
        }

        /// One turn of the loop: what the keys and the index owe, then the
        /// frame.
        fn tick(&mut self) {
            let now = Instant::now();
            self.shell.settle_input(now);
            self.shell.settle_band(now);
            commit_frame(
                &mut self.shell,
                &mut self.band,
                &mut self.out,
                &mut self.failures,
                now,
                Reconciled,
            )
            .expect("a frame");
        }

        /// `bytes` typed, and the frame after them.
        fn keys(&mut self, bytes: &[u8]) -> Vec<(String, bool)> {
            self.shell.route_bytes(bytes);
            self.tick();
            at_rows(&self.shell)
        }

        fn resize(&mut self, rows: u16, cols: u16) -> Vec<(String, bool)> {
            adopt_resize(&mut self.shell, &mut self.band, || (rows, cols));
            self.tick();
            at_rows(&self.shell)
        }
    }

    const DOWN: &[u8] = b"\x1b[B";
    const UP: &[u8] = b"\x1b[A";

    #[test]
    fn the_at_list_scrolls_by_the_rows_the_frame_that_landed_painted() {
        // fx v0.0.16 gives the `@` list ten rows on a 40-row screen
        // (`filePickerReservedRows`, `picker_presentation.zig:661-666`), and
        // its arrows scroll the window the last committed frame painted
        // (`paintedFilePickerReceipt`, `app_render_runtime.zig:2357-2360`;
        // `acknowledge`, `file_completion_state.zig:294`; `navigate`, `:248`)
        // -- the captures `p5-input-at-height` and `p5-input-at-resize`, over
        // thirty names every ranking ties on.
        let mut list = AtList::open(40, 120);
        assert_eq!(at_rows(&list.shell), at_window(1, 10, 1), "ten rows at 40");

        // Down twelve times: the bar on the last row, the window on 4-13.
        assert_eq!(
            list.keys(&DOWN.repeat(12)),
            at_window(4, 13, 13),
            "after Down x12"
        );
        // Up six: the bar moves and the window stays.
        assert_eq!(list.keys(&UP.repeat(6)), at_window(4, 13, 7), "after Up x6");
        // Up three more: the bar reaches the window's top row, f-04, and the
        // window stays (`fx-p5-input-at-height-40x120-up9`; on 18 rows the
        // window is 6-13 and moves to 4-11, `-18x120-up9`).
        assert_eq!(list.keys(&UP.repeat(3)), at_window(4, 13, 4), "after Up x9");

        // Back to f-13 and onto a 16-row screen: six rows, painted to keep
        // the bar in view, while the window navigation left stays where it
        // was (`paint_plan.zig:936-937`) -- so the first Up after it moves
        // the window, scrolling the six rows that frame painted.
        list.keys(&DOWN.repeat(9));
        assert_eq!(list.resize(16, 120), at_window(8, 13, 13), "at 16 rows");
        assert_eq!(list.keys(UP), at_window(7, 12, 12), "Up at 16 rows");
    }

    #[test]
    fn a_new_at_words_arrows_wait_for_the_frame_that_shows_its_rows() {
        // fx's arrows move the bar only over rows a committed frame has shown
        // (`navigate` returns while `!trusted`, `file_completion_state.zig:
        // 239-240@481104fd`): a changed query clears it (`reconcile`, `:175`)
        // and only `acknowledge` sets it (`:295`), from a committed frame that
        // showed the picker (`app_render_runtime.zig:1022-1026`). So a new `@`
        // word and three Downs in one read, before any frame: the Downs are
        // spent and the bar is on the first row; after that frame, three
        // Downs move it three rows.
        let mut list = AtList::open(40, 120);
        let mut typed = b"\x15@f-".to_vec();
        typed.extend(DOWN.repeat(3));
        assert_eq!(
            list.keys(&typed),
            at_window(1, 10, 1),
            "the Downs moved the bar"
        );
        assert_eq!(list.keys(&DOWN.repeat(3)), at_window(1, 10, 4));
        // A query changed inside the word is a new query too: one more
        // letter and a Down in one read leave the bar on the first row of the
        // new rows.
        let mut typed = b"0".to_vec();
        typed.extend(DOWN);
        assert_eq!(
            list.keys(&typed),
            at_window(1, 10, 1),
            "@f-0's Down moved the bar"
        );
        assert_eq!(list.keys(DOWN), at_window(1, 10, 2));
    }

    #[test]
    fn a_refused_frame_leaves_the_at_lists_arrows_waiting_for_one_that_lands() {
        // fx distrusts the picker when a frame is not committed
        // (`app_render_runtime.zig:1002-1003@481104fd`), so the next arrow is
        // spent until a committed frame shows the rows again (`:1022-1023`).
        let mut list = AtList::open(40, 120);
        list.out.refusals = 1;
        list.shell.route_bytes(DOWN);
        list.tick();
        list.shell.route_bytes(DOWN);
        list.tick();
        assert_eq!(
            at_rows(&list.shell),
            at_window(1, 10, 2),
            "after a refused frame"
        );
        assert_eq!(list.keys(DOWN), at_window(1, 10, 3));

        // A resize whose first frame is refused: the arrow after it is spent,
        // the frame that lands shows six rows from the window the 10-row
        // moves left (rank 3), and the next Up scrolls those six.
        list.keys(&UP.repeat(2));
        assert_eq!(list.keys(&DOWN.repeat(12)), at_window(4, 13, 13));
        list.out.refusals = 1;
        adopt_resize(&mut list.shell, &mut list.band, || (16, 120));
        list.tick();
        list.shell.route_bytes(UP);
        list.tick();
        assert_eq!(
            at_rows(&list.shell),
            at_window(8, 13, 13),
            "the frame that landed"
        );
        assert_eq!(list.keys(UP), at_window(7, 12, 12));
    }

    #[test]
    fn a_resize_spends_the_at_lists_keys_until_its_frame_lands() {
        // fx distrusts the list from the screen's signal to the frame at its
        // new size, and while no layout fits the screen
        // (`resizeLifecyclePending`, `terminal_dimensions_invalid`,
        // `input_completion_runtime.zig:803-806@481104fd`).
        let mut list = AtList::open(40, 120);
        // A signal not answered yet: the Down is spent.
        list.shell.render.mark_resize(Instant::now());
        list.shell.route_bytes(DOWN);
        // Answered, as the loop answers it (`take_resize`, then the resolve).
        assert!(list.shell.render.force_resize());
        assert_eq!(
            list.resize(40, 121),
            at_window(1, 10, 1),
            "a Down moved the bar mid-resize"
        );
        assert_eq!(list.keys(DOWN), at_window(1, 10, 2));
        // A screen no band fits on, a Down, and the screen back: spent.
        list.resize(5, 121);
        list.shell.route_bytes(DOWN);
        assert_eq!(
            list.resize(40, 121),
            at_window(1, 10, 2),
            "a Down moved the bar off screen"
        );
    }

    #[test]
    fn a_key_spent_mid_resize_asks_for_the_frame_that_shows_the_list_again() {
        // fx asks for a frame after every key the list takes, whether it
        // moved anything or not: the arrows and page keys
        // (`app_input_runtime.zig:310-330`, `:1013-1020@481104fd`), Tab on a
        // file query (`:1317-1321`), and Enter the list answers (`:1405-1410`).
        // So a key spent while a resize is pending, on a resize that comes
        // back the same size (which asks for no frame of its own), still gets
        // the frame that shows the list and trusts it again.
        let mut list = AtList::open(40, 120);
        for key in [DOWN, b"\t".as_slice(), b"\r".as_slice()] {
            list.shell.render.mark_resize(Instant::now());
            list.shell.route_bytes(key);
            assert!(list.shell.render.force_resize());
            adopt_resize(&mut list.shell, &mut list.band, || (40, 120));
            list.tick();
            let marked = at_rows(&list.shell)
                .iter()
                .position(|(_, bar)| *bar)
                .expect("a bar");
            assert_eq!(
                list.keys(DOWN),
                at_window(1, 10, marked + 2),
                "after {key:?} spent mid-resize, the Down was spent too"
            );
        }
    }

    #[test]
    fn the_frame_of_a_keystroke_that_lists_a_folder_waits_for_its_rows() {
        // fx's loop commits no frame while `holdFrameForFileListing` says so
        // (`loopCommitFrame`, `main.zig:3007@481104fd`), and waits a
        // millisecond rather than a tick while the listing is in its first
        // tick (`nativeLoopPollTimeoutMs`, `main.zig:191-207`, `:1140`;
        // `fileListingHoldPending`, `input_completion_runtime.zig:841-844`).
        // So the `indexing files...` a listing shows before its rows never
        // reaches the screen (09d2e934). The listing is driven by the case.
        let mut fixture = shell_of(40, 120);
        let listing =
            super::super::file_index::tests::driven_listing(fixture.shell.files_for_test(), "tree");
        let mut band = Band::new();
        let mut out = screen();
        let mut failures = FrameFailures::default();
        fixture.shell.route_bytes(b"@tree/");
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        commit_or_hold(
            &mut fixture.shell,
            &mut band,
            &mut out,
            &mut failures,
            t0,
            Reconciled,
        )
        .expect("a turn");
        // The frame waits; the launch's report does not (round 2: fx holds
        // only `flushRequestedFrame`).
        assert!(
            !holds(&out.written, BEGIN_FRAME.as_bytes()),
            "a frame went out before the folder's rows: {:?}",
            String::from_utf8_lossy(&out.written)
        );
        assert_eq!(
            wait_timeout(&fixture.shell, at(1)),
            Duration::from_millis(1),
            "the loop waits a tick for rows it is holding a frame for"
        );
        listing
            .send(Ok(vec![(
                "leaf.txt".to_string(),
                super::super::file_index::Kind::File,
            )]))
            .expect("the listing");
        commit_or_hold(
            &mut fixture.shell,
            &mut band,
            &mut out,
            &mut failures,
            at(2),
            Reconciled,
        )
        .expect("a turn");
        let painted = String::from_utf8_lossy(&out.written);
        assert!(painted.contains("tree/leaf.txt"), "{painted:?}");
        assert!(!painted.contains("indexing files"), "{painted:?}");
        assert_eq!(wait_timeout(&fixture.shell, at(2)), TICK);
    }

    #[test]
    fn a_listing_still_out_at_8_ms_lets_the_owed_frame_go_and_its_rows_follow() {
        // gpt6 r1 SHOULD 1: the wait ends at 8 ms whether the rows are in or
        // not (`withinHold`, `picker_state.zig:135-138@481104fd`), so the
        // frame owed since the keystroke goes out then, saying `indexing
        // files...`, and the rows go out with the frame after they land.
        let mut fixture = shell_of(40, 120);
        let listing =
            super::super::file_index::tests::driven_listing(fixture.shell.files_for_test(), "tree");
        let mut band = Band::new();
        let mut out = StatusScreen::default();
        let mut failures = FrameFailures::default();
        fixture.shell.route_bytes(b"@tree/");
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut turn = |shell: &mut Shell, out: &mut StatusScreen, now: Instant| {
            let before = out.vectors.len();
            commit_or_hold(shell, &mut band, out, &mut failures, now, Reconciled).expect("a turn");
            out.vectors[before..].concat()
        };
        for ms in [0, 4, 7] {
            let wrote = turn(&mut fixture.shell, &mut out, at(ms));
            assert!(
                !holds(&wrote, BEGIN_FRAME.as_bytes()),
                "a frame went out at {ms} ms: {:?}",
                String::from_utf8_lossy(&wrote)
            );
        }
        let expired = turn(&mut fixture.shell, &mut out, at(8));
        let expired = String::from_utf8_lossy(&expired).into_owned();
        assert!(
            expired.contains(BEGIN_FRAME) && expired.contains("indexing files"),
            "the owed frame did not go out at 8 ms: {expired:?}"
        );
        assert!(!expired.contains("tree/leaf.txt"));
        listing
            .send(Ok(vec![(
                "leaf.txt".to_string(),
                super::super::file_index::Kind::File,
            )]))
            .expect("the listing");
        let rows = turn(&mut fixture.shell, &mut out, at(20));
        let rows = String::from_utf8_lossy(&rows).into_owned();
        assert!(
            rows.contains("tree/leaf.txt"),
            "the rows did not follow: {rows:?}"
        );
    }

    /// What a run of ticks published besides its frames, in order: each
    /// report, each title (a frame's lead, or on its own) and each bell, and
    /// `frame` for every vector that carries an update.
    fn published(vectors: &[Vec<u8>]) -> Vec<String> {
        let mut out = Vec::new();
        for vector in vectors {
            let mut rest = vector.as_slice();
            if let Some(end) = after_title(rest) {
                out.push(format!(
                    "title {}",
                    String::from_utf8_lossy(&rest[4..end - 1])
                ));
                rest = &rest[end..];
            }
            if let Some(at) = find(rest, REPORT) {
                let end = find(&rest[at..], b"\x1b\\").map_or(rest.len(), |end| at + end + 2);
                out.push(String::from_utf8_lossy(&rest[at..end]).into_owned());
            }
            if holds(rest, BEGIN_FRAME.as_bytes()) {
                out.push("frame".to_string());
            }
            if rest.iter().all(|&byte| byte == BEL) && !rest.is_empty() {
                out.push(format!("bell x{}", rest.len()));
            }
        }
        out
    }

    /// A turn from its prompt to its end, with `/sound` on, while `@tree/`'s
    /// listing is out: through the loop's hold when `held`, and through the
    /// commit no listing holds otherwise. What the window's ticks published,
    /// and then what the tick after the rows land does. The turn's bell is
    /// owed where a session owes it, when the pacer has presented everything
    /// (`Shell::settle_band`; this turn left it nothing to pace).
    fn a_turn_inside_a_listing(held: bool) -> (Vec<String>, Vec<String>, Vec<String>) {
        let mut fixture = shell_of(40, 120);
        fixture.shell.sound_for_test(true);
        // Sized before the first tick, as a session's is (`mod.rs:479`).
        let mut band = Band::new();
        band.invalidate(40, 120);
        let mut out = StatusScreen::default();
        let mut failures = FrameFailures::default();
        launch_title(&mut fixture.shell, &mut band);
        status_tick(&mut fixture.shell, &mut band, &mut out);
        fixture.shell.route_bytes(b"go\r");
        status_tick(&mut fixture.shell, &mut band, &mut out);
        let listing =
            super::super::file_index::tests::driven_listing(fixture.shell.files_for_test(), "tree");
        fixture.shell.route_bytes(b"@tree/");
        let t0 = Instant::now();
        let before = out.vectors.len();
        let mut tick = |shell: &mut Shell, out: &mut StatusScreen, ms: u64| {
            let now = t0 + Duration::from_millis(ms);
            // What the loop does before it commits: the workers' results in,
            // and the pacer's drain, which owes the turn's bell.
            shell.settle_band(now);
            if held {
                commit_or_hold(shell, &mut band, out, &mut failures, now, Reconciled)
            } else {
                commit_counted(shell, &mut band, out, &mut failures, now, Reconciled)
            }
            .expect("a tick");
        };
        tick(&mut fixture.shell, &mut out, 0);
        fixture.shell.start_turn();
        tick(&mut fixture.shell, &mut out, 2);
        fixture.shell.apply(UiEvent::TurnEnded { failure: None });
        tick(&mut fixture.shell, &mut out, 4);
        listing
            .send(Ok(vec![(
                "leaf.txt".to_string(),
                super::super::file_index::Kind::File,
            )]))
            .expect("the listing");
        let window = out.vectors.len();
        tick(&mut fixture.shell, &mut out, 6);
        // gpt6 r3 SHOULD 2: and one idle tick after the release.
        let released = out.vectors.len();
        tick(&mut fixture.shell, &mut out, 8);
        (
            published(&out.vectors[before..window]),
            published(&out.vectors[window..released]),
            published(&out.vectors[released..]),
        )
    }

    #[test]
    fn a_frame_held_for_a_folder_holds_its_bell_but_no_report_or_title() {
        // fx holds `flushRequestedFrame` only (`main.zig:3007@481104fd`). Its
        // status reports are written while the worker's facts are collected
        // (`reportProgramStatus` from `WorkerAppRuntime.tick`,
        // `app_worker_runtime.zig:762-791`, `:809-815`; `main.zig:2983`) and
        // its title when it changes (`syncTerminalTitleWith`,
        // `app_session_runtime.zig:2965-2987`) -- outside the frame. Its bell
        // is not: `flushNotifications` runs inside `flushRequestedFrame`,
        // after the frame is committed (`app_render_runtime.zig:1059-1063`).
        // So a turn that starts and ends inside a held window reports
        // `working` and then `done`, and its title goes out, in the order an
        // unheld run writes them; the frames and the bell wait, and the bell
        // follows the frame that releases them -- the answer's rows first.
        let (unheld, unheld_after, unheld_idle) = a_turn_inside_a_listing(false);
        let (held, held_after, held_idle) = a_turn_inside_a_listing(true);
        let neither = |run: &[String]| -> Vec<String> {
            run.iter()
                .filter(|e| *e != "frame" && !e.starts_with("bell"))
                .cloned()
                .collect()
        };
        assert!(
            unheld.iter().any(|e| e.contains("state=working"))
                && unheld.iter().any(|e| e.contains("state=done"))
                && unheld.iter().any(|e| e.starts_with("title "))
                && unheld.iter().any(|e| e == "bell x1"),
            "the unheld run publishes too little to prove anything: {unheld:?}"
        );
        assert_eq!(
            neither(&held),
            neither(&unheld),
            "held {held:?}\nunheld {unheld:?}"
        );
        assert!(
            !held.iter().any(|e| e == "frame" || e.starts_with("bell")),
            "a frame or a bell went out inside the hold: {held:?}"
        );
        // The rows land: the owed frame goes, its title already told, and the
        // bell after it.
        assert_eq!(held_after, ["frame", "bell x1"], "the tick after the hold");
        assert_eq!(unheld_after, ["frame"]);
        // Nothing doubled: the idle tick after rings no bell, held or not.
        for idle in [&held_idle, &unheld_idle] {
            assert!(
                !idle.iter().any(|e| e.starts_with("bell")),
                "the idle tick rang again: {idle:?}"
            );
        }
    }

    #[test]
    fn a_held_tick_that_owes_a_title_writes_the_title_then_the_report() {
        // opus r2 SHOULD 2: the launch's title owed when the tick begins, and
        // a typed-ahead `@tree/` whose listing holds the first frame. An
        // unheld tick leads its update with the title and then the report
        // (`the_launchs_report_follows_the_title_it_starts_with_…`); a held
        // one writes the same two on their own, in that order, and the frame
        // after the rows land does not lead with the title again.
        let mut fixture = shell_of(40, 120);
        let listing =
            super::super::file_index::tests::driven_listing(fixture.shell.files_for_test(), "tree");
        // opus r3 SHOULD 1: sized before the first tick, as a session's band
        // is (`mod.rs:479`), not the unsized band no session runs.
        let mut band = Band::new();
        band.invalidate(40, 120);
        let mut out = StatusScreen::default();
        let mut failures = FrameFailures::default();
        launch_title(&mut fixture.shell, &mut band);
        fixture.shell.route_bytes(b"@tree/");
        let t0 = Instant::now();
        commit_or_hold(
            &mut fixture.shell,
            &mut band,
            &mut out,
            &mut failures,
            t0,
            Reconciled,
        )
        .expect("a tick");
        let held = published(&out.vectors);
        assert_eq!(held.len(), 2, "{held:?}");
        assert!(held[0].starts_with("title xfx v"), "{held:?}");
        assert_eq!(held[1], IDLE, "{held:?}");
        listing
            .send(Ok(vec![(
                "leaf.txt".to_string(),
                super::super::file_index::Kind::File,
            )]))
            .expect("the listing");
        let before = out.vectors.len();
        commit_or_hold(
            &mut fixture.shell,
            &mut band,
            &mut out,
            &mut failures,
            t0 + Duration::from_millis(2),
            Reconciled,
        )
        .expect("a tick");
        assert_eq!(published(&out.vectors[before..]), ["frame"]);
    }

    #[test]
    fn a_key_the_list_hands_on_mid_resize_asks_for_the_frame_too() {
        // A key outside the list's arm -- an unbound C-g, a Redo with nothing
        // to redo -- pressed while a resize is pending, on a resize that comes
        // back the same size. fx's resize signal asks for a frame of its own
        // (`observeResizeSignal`, `render_request.zig:196-200@481104fd`), and
        // that frame's commit trusts the list again (`app_render_runtime.zig:
        // 1022-1023`), so its next Down moves the bar. xfx's signal asks for
        // none, so the key that distrusts the list asks for it. Each key on
        // a list of its own, so each is measured alone.
        let spent: Vec<&[u8]> = [b"\x07".as_slice(), b"\x1b[122;10u".as_slice()]
            .into_iter()
            .filter(|key| {
                let mut list = AtList::open(40, 120);
                list.shell.render.mark_resize(Instant::now());
                list.shell.route_bytes(key);
                assert!(list.shell.render.force_resize());
                adopt_resize(&mut list.shell, &mut list.band, || (40, 120));
                list.tick();
                list.keys(DOWN) != at_window(1, 10, 2)
            })
            .collect();
        assert!(
            spent.is_empty(),
            "after these keys were handed on mid-resize, the Down was spent: {spent:?}"
        );
    }

    #[test]
    fn a_resume_spends_the_at_lists_keys_until_its_frame_lands() {
        // A job-control resume resets fx's terminal (`requestTerminalReset`,
        // `app_lifecycle.zig:1200-1211@481104fd`, which sets
        // `terminal_reset_pending`, `transcript/runtime.zig:7167`), and fx
        // distrusts the list while that is pending
        // (`input_completion_runtime.zig:805-806`).
        let mut list = AtList::open(40, 120);
        adopt_resume(&mut list.shell, &mut list.band, false);
        list.shell.route_bytes(DOWN);
        list.tick();
        assert_eq!(
            at_rows(&list.shell),
            at_window(1, 10, 1),
            "a Down moved the bar after a resume"
        );
        assert_eq!(list.keys(DOWN), at_window(1, 10, 2));
    }

    #[test]
    fn a_key_handed_on_under_the_full_transcript_writes_nothing() {
        // The distrust block asks for a frame under the full transcript too.
        // That frame paints nothing new: the transcript plane is unchanged,
        // so not a byte goes out for an unbound key there.
        let mut list = AtList::open(40, 120);
        list.keys(b"\x0f");
        assert!(list.band.on_alternate(), "Ctrl-O did not take the plane");
        list.tick();
        let before = list.out.written.len();
        list.keys(b"\x07");
        assert_eq!(
            String::from_utf8_lossy(&list.out.written[before..]),
            "",
            "an unbound key under Ctrl-O wrote to the screen"
        );
        assert!(list.band.on_alternate());
    }

    #[test]
    fn under_the_full_transcript_the_at_list_takes_no_key() {
        // fx's list is not eligible while the full transcript is up
        // (`filePickerEligible`, `input_completion_runtime.zig:783`, `:798-799
        // @481104fd`), and every frame of it lands without the list
        // (`app_render_runtime.zig:1024-1026`). The keys the transcript
        // leaves unbound -- Tab here -- reach the list's handler; it takes
        // none. Ctrl-O and Tab in one read: nothing is chosen, and after the
        // plane comes back the list is there with the bar on f-01.
        let mut list = AtList::open(40, 120);
        list.keys(b"\x0f\t");
        assert!(list.band.on_alternate(), "Ctrl-O did not take the plane");
        assert_eq!(
            list.keys(b"\x0f"),
            at_window(1, 10, 1),
            "Tab chose a row under Ctrl-O"
        );
        // And the return, with a Down in the same read: the last frame that
        // landed was the transcript's, so the Down is spent; after the frame
        // that gives the plane back, it moves the bar.
        list.keys(b"\x0f");
        assert!(list.band.on_alternate());
        let mut typed = b"\x0f".to_vec();
        typed.extend(DOWN);
        assert_eq!(
            list.keys(&typed),
            at_window(1, 10, 1),
            "the Down moved the bar"
        );
        assert_eq!(list.keys(DOWN), at_window(1, 10, 2));
    }

    #[test]
    fn the_frame_that_gives_the_plane_back_is_one_the_at_lists_arrows_scroll() {
        // Ctrl-O over the `@` list, a resize while the transcript is up, and
        // Ctrl-O again: the frame that gives the plane back paints the band,
        // the list in six rows, and it is a committed frame like any other
        // (`paintedFilePickerReceipt` for any committed frame that showed the
        // picker, `app_render_runtime.zig:1854-1857@481104fd`). Two Ups after
        // it: the first scrolls six rows from where the window was left
        // (rank 3) to 6, and the second keeps the window there. Had the
        // return not counted, the first would have scrolled ten from 3, kept
        // 3, and the second moved the window to 5.
        let mut list = AtList::open(40, 120);
        assert_eq!(list.keys(&DOWN.repeat(12)), at_window(4, 13, 13));
        list.keys(b"\x0f");
        assert!(list.band.on_alternate(), "Ctrl-O did not take the plane");
        list.resize(16, 120);
        list.keys(b"\x0f");
        assert!(!list.band.on_alternate(), "Ctrl-O did not give it back");
        assert_eq!(
            at_rows(&list.shell),
            at_window(8, 13, 13),
            "the band it gave back"
        );
        assert_eq!(list.keys(UP), at_window(7, 12, 12), "the first Up");
        assert_eq!(list.keys(UP), at_window(7, 12, 11), "the second Up");
    }

    #[test]
    fn a_paste_into_the_at_word_with_an_enter_behind_its_marker_is_kept_trusted_and_sends_nothing()
    {
        // Train 10, join check 3 (AT-HEIGHT x PASTE-AFTER-END). PASTE-AFTER-END:
        // the bytes behind a paste's end marker in its read are no keys -- the
        // paste is kept and the warning written (`Decoder::feed`'s early
        // return, `input.rs`; fx's `app_input_runtime.zig:9686-9740@481104fd`).
        // AT-HEIGHT: the `@` list's keys act only over rows a frame showed, and
        // a changed query is a new list, trusted again only by the frame that
        // shows it. A paste into the word changes its query; the frame it asks
        // for shows the new rows, and the Enter behind its marker neither takes
        // the marked row nor sends the line.
        let mut list = AtList::open(40, 120);
        assert_eq!(list.keys(&DOWN.repeat(2)), at_window(1, 10, 3));
        let before = list.out.written.len();
        let rows = list.keys(b"\x1b[200~0\x1b[201~\r");
        assert_eq!(
            composer(&list.shell),
            format!("{COMPOSER_MARKER} @f-0"),
            "the paste was lost, or the Enter behind its marker took the marked row"
        );
        assert!(
            list.shell._work.try_recv().is_err(),
            "the Enter behind the end marker sent the line"
        );
        let painted = String::from_utf8_lossy(&list.out.written[before..]).to_string();
        assert!(
            painted.contains("Input that arrived right after the paste was ignored."),
            "no warning"
        );
        assert_eq!(rows, at_window(1, 10, 1), "the new query's rows");
        // Trusted by the paste's own frame: the first Down moves the bar.
        assert_eq!(
            list.keys(DOWN),
            at_window(1, 10, 2),
            "the list the paste left waited for another frame"
        );

        // A paste with nothing behind it, the same way; then an Enter of its
        // own takes the row the list marks.
        let rows = list.keys(b"\x1b[200~1\x1b[201~");
        assert_eq!(composer(&list.shell), format!("{COMPOSER_MARKER} @f-01"));
        assert_eq!(rows.first(), Some(&("items/f-01.txt".to_string(), true)));
        list.keys(b"\r");
        assert!(
            composer(&list.shell).contains("items/f-01.txt"),
            "{}",
            composer(&list.shell)
        );
        assert!(
            list.shell._work.try_recv().is_err(),
            "the Enter on a marked row sent the line"
        );
    }

    #[test]
    fn a_readiness_gap_inside_one_paste_does_not_turn_the_rest_of_it_into_keys() {
        // One paste, written by its terminal in two goes, and a turn's check
        // that finds the queue empty between them: two turns of the loop, the
        // first drained by its own end marker, the second carrying what the
        // clipboard held after it. fx settles at the first turn's empty check
        // and reads the second as keys (`event_loop.zig:94-119@481104fd`).
        let mut shell = shell();
        shell.route_read(b"prior");
        shell.end_delivery();
        let first = Readable {
            bytes: b"\x1b[200~new\x1b[201~".to_vec(),
            at: std::cell::Cell::new(0),
        };
        first.turn(&mut shell);
        assert_eq!(composer(&shell), format!("{COMPOSER_MARKER} priornew"));

        let rest = Readable {
            bytes: b"x\r".to_vec(),
            at: std::cell::Cell::new(0),
        };
        rest.turn(&mut shell);
        assert!(
            shell._work.try_recv().is_err(),
            "the Enter after the gap submitted the draft"
        );
        assert_eq!(
            composer(&shell),
            format!("{COMPOSER_MARKER} priornew"),
            "the bytes after the gap were typed"
        );
        // Said once, as the same bytes in one delivery are.
        assert_eq!(
            shell.status_noted(),
            Some("Input that arrived right after the paste was ignored.")
        );
        assert!(shell.take_pending().is_empty(), "said in the document too");

        // An idle turn finds nothing, and so does one a quiet period later:
        // the quarantine is over, and an Enter is a key again.
        let idle = Readable {
            bytes: Vec::new(),
            at: std::cell::Cell::new(0),
        };
        idle.turn(&mut shell);
        assert!(shell._work.try_recv().is_err());
        shell.end_delivery_at(Instant::now() + super::super::input::Decoder::PASTE_QUIET);
        let enter = Readable {
            bytes: b"\r".to_vec(),
            at: std::cell::Cell::new(0),
        };
        enter.turn(&mut shell);
        assert!(
            matches!(
                shell._work.try_recv(),
                Ok(crate::tui::bridge::TurnWork::Submit(prompt)) if prompt == "priornew"
            ),
            "an Enter after the quiet did not send the draft"
        );
    }

    /// What a scripted turn's checks answer, in order.
    type Checks = Vec<io::Result<bool>>;
    /// What a scripted turn's reads return, in order.
    type Reads = Vec<rustix::io::Result<Vec<u8>>>;

    /// One turn of [`burst`] over scripted answers: `ready` answers from
    /// `checks` in order (then `Ok(false)`), `read` from `reads`.
    fn scripted(shell: &mut Shell, checks: Checks, reads: Reads) -> io::Result<()> {
        let mut checks = checks.into_iter();
        let mut reads = reads.into_iter();
        let mut buffer = [0u8; BURST_BYTES];
        burst(
            shell,
            &mut buffer,
            || checks.next().unwrap_or(Ok(false)),
            |buffer| {
                let bytes = reads.next().expect("a read nobody scripted")?;
                buffer[..bytes.len()].copy_from_slice(&bytes);
                Ok(bytes.len())
            },
        )
    }

    #[test]
    fn a_turn_cut_short_by_a_signal_or_a_read_that_would_wait_settles_nothing() {
        // `burst`'s other arms (`event_loop.zig:94-119@481104fd` has the same
        // three): a readiness check interrupted by a signal, and a read that
        // was interrupted or would have waited, end the turn **without**
        // ending the delivery -- the next turn's check does that -- so a paste
        // whose end marker arrived before them has not settled, and an Enter
        // behind its marker in the next turn is still behind it.
        let cut_short: [(Checks, Reads); 3] = [
            (
                vec![Ok(true), Err(io::ErrorKind::Interrupted.into())],
                vec![Ok(b"\x1b[200~new\x1b[201~".to_vec())],
            ),
            (
                vec![Ok(true), Ok(true)],
                vec![
                    Ok(b"\x1b[200~new\x1b[201~".to_vec()),
                    Err(rustix::io::Errno::INTR),
                ],
            ),
            (
                vec![Ok(true), Ok(true)],
                vec![
                    Ok(b"\x1b[200~new\x1b[201~".to_vec()),
                    Err(rustix::io::Errno::WOULDBLOCK),
                ],
            ),
        ];
        for (case, (checks, reads)) in cut_short.into_iter().enumerate() {
            let mut shell = shell();
            shell.route_read(b"prior");
            shell.end_delivery();
            scripted(&mut shell, checks, reads).expect("the turn is not an error");
            assert_eq!(
                composer(&shell),
                format!("{COMPOSER_MARKER} prior"),
                "case {case}: the cut-short turn settled the paste"
            );
            assert!(!shell.leaving(), "case {case}: the session was left");
            scripted(&mut shell, vec![Ok(true)], vec![Ok(b"\r".to_vec())]).expect("a turn");
            assert_eq!(composer(&shell), format!("{COMPOSER_MARKER} priornew"));
            assert!(
                shell._work.try_recv().is_err(),
                "case {case}: the Enter behind the marker submitted the draft"
            );
        }
    }

    #[test]
    fn a_read_of_nothing_leaves_the_session_and_settles_nothing() {
        // `Ok(0)` is no writer left on the terminal: the session is over
        // (`event_loop.zig:95-99@481104fd`), and the delivery is not ended on
        // the way out -- nothing will be read again.
        let mut shell = shell();
        shell.route_read(b"prior");
        shell.end_delivery();
        scripted(
            &mut shell,
            vec![Ok(true), Ok(true)],
            vec![Ok(b"\x1b[200~new\x1b[201~".to_vec()), Ok(Vec::new())],
        )
        .expect("the turn is not an error");
        assert!(shell.leaving(), "the end of input did not end the session");
        assert_eq!(
            composer(&shell),
            format!("{COMPOSER_MARKER} prior"),
            "the end of input settled the paste"
        );
    }

    #[test]
    fn a_stream_that_fills_every_read_after_a_paste_is_still_said_at_the_read_cap() {
        // opus on PASTE-GAP round 2: what the quarantine drops is said at a
        // check that finds nothing, and a turn that reaches its 32-read cap
        // with input still waiting makes none -- so a stream after a paste that
        // never let a check find nothing was dropped with nothing said. The
        // cap says what is owed, and settles and ends nothing.
        let mut shell = shell();
        shell.route_read(b"prior");
        shell.end_delivery();
        let paste = Readable {
            bytes: b"\x1b[200~new\x1b[201~".to_vec(),
            at: std::cell::Cell::new(0),
        };
        paste.turn(&mut shell);
        assert_eq!(composer(&shell), format!("{COMPOSER_MARKER} priornew"));
        let _ = shell.take_pending();
        let stream = Readable {
            bytes: vec![b'y'; READ_BURSTS * BURST_BYTES + 1],
            at: std::cell::Cell::new(0),
        };
        assert_eq!(stream.turn(&mut shell), READ_BURSTS * BURST_BYTES);
        assert_eq!(
            shell.status_noted(),
            Some("Input that arrived right after the paste was ignored.")
        );
        assert_eq!(composer(&shell), format!("{COMPOSER_MARKER} priornew"));
        assert!(shell._work.try_recv().is_err(), "a turn was started");
    }

    // -----------------------------------------------------------------------
    // P5 train 11's join checks
    // -----------------------------------------------------------------------

    #[test]
    fn a_tall_paste_with_enters_behind_its_marker_and_in_its_quarantine_previews_once_after_it() {
        // P5 train 11, join check 1 (SUBMIT-CARD-PREVIEW x PASTE-GAP): what
        // one Enter does. Covered apart before: PASTE-GAP's
        // `a_readiness_gap_inside_one_paste_does_not_turn_the_rest_of_it_into_keys`
        // and PASTE-AFTER-END's carry-over test send nothing for an Enter
        // behind a paste's end marker or inside the quarantine after it (the
        // composer and the work channel, no frame); SUBMIT-CARD-PREVIEW's
        // `the_tick_that_shows_a_preview_writes_the_card_in_the_next_frame`
        // previews a pasted draft whose Enter is typed apart (`route_bytes`:
        // a whole delivery and its quiet). Neither sends a paste taller than
        // the room through the loop's reads (`burst`). Here, on a full screen:
        // a twelve-line paste and an Enter behind its marker in one delivery
        // (PASTE-AFTER-END's rule), then an Enter in the next turn, after the
        // readiness check that settled the paste and before the input has
        // been quiet (PASTE-GAP's quarantine): nothing sent, no preview, fx's
        // warning written. Once the input has been quiet, an Enter of its own
        // sends the draft once, and the tick after it writes one preview --
        // the newest rows only -- then the card, once, in order.
        let words: Vec<String> = (1..=12).map(|n| format!("GAP-ROW-{n:02}")).collect();
        let mut shell = shell_of(40, 120);
        let mut band = Band::new();
        let mut failures = FrameFailures::default();
        let mut out = screen();
        let mut terminal = Terminal::new(40, 120);
        shell.apply(UiEvent::Delta("FILLER\n\n".repeat(30)));
        shell.apply(UiEvent::TurnEnded { failure: None });
        shell.flush_paced();
        for _ in 0..2 {
            loop_tick(
                &mut shell,
                &mut band,
                &mut failures,
                &mut out,
                &mut terminal,
            );
        }

        let delivery = Readable {
            bytes: format!("\x1b[200~{}\x1b[201~\r", words.join("\n")).into_bytes(),
            at: std::cell::Cell::new(0),
        };
        delivery.turn(&mut shell);
        shell.settle_input(Instant::now());
        shell.settle_band(Instant::now());
        assert!(
            !shell.previewing(),
            "the Enter behind the marker started a preview"
        );
        loop_tick(
            &mut shell,
            &mut band,
            &mut failures,
            &mut out,
            &mut terminal,
        );
        assert!(
            shell._work.try_recv().is_err(),
            "the Enter behind the marker sent the draft"
        );
        assert!(
            !shell.previewing(),
            "the tick after the quarantined Enter is a preview's"
        );
        assert!(
            terminal
                .everything()
                .iter()
                .any(|row| row.contains("Input that arrived right after the paste was ignored.")),
            "the warning was not written: {:#?}",
            terminal.everything()
        );

        // The next turn, behind the check that settled the paste: an Enter
        // inside the quarantine is dropped, not typed.
        let quarantined = Readable {
            bytes: b"\r".to_vec(),
            at: std::cell::Cell::new(0),
        };
        quarantined.turn(&mut shell);
        shell.settle_input(Instant::now());
        shell.settle_band(Instant::now());
        assert!(
            !shell.previewing(),
            "the Enter inside the quarantine started a preview"
        );
        loop_tick(
            &mut shell,
            &mut band,
            &mut failures,
            &mut out,
            &mut terminal,
        );
        assert!(
            shell._work.try_recv().is_err(),
            "the Enter inside the quarantine sent the draft"
        );

        // The input goes quiet: an idle turn's check, and one a quiet period
        // later, end the quarantine; an Enter of its own is a key again.
        let idle = Readable {
            bytes: Vec::new(),
            at: std::cell::Cell::new(0),
        };
        idle.turn(&mut shell);
        shell.end_delivery_at(Instant::now() + super::super::input::Decoder::PASTE_QUIET);
        loop_tick(
            &mut shell,
            &mut band,
            &mut failures,
            &mut out,
            &mut terminal,
        );
        assert!(shell._work.try_recv().is_err(), "the quiet sent the draft");
        out.written.clear();
        terminal.fed = 0;
        let enter = Readable {
            bytes: b"\r".to_vec(),
            at: std::cell::Cell::new(0),
        };
        enter.turn(&mut shell);
        shell.settle_input(Instant::now());
        shell.settle_band(Instant::now());
        assert!(
            shell.previewing(),
            "the Enter of its own started no preview"
        );
        loop_tick(
            &mut shell,
            &mut band,
            &mut failures,
            &mut out,
            &mut terminal,
        );
        assert!(
            matches!(
                shell._work.try_recv(),
                Ok(crate::tui::bridge::TurnWork::Submit(prompt)) if prompt == words.join("\n")
            ),
            "the Enter of its own did not send the pasted draft"
        );
        assert!(shell._work.try_recv().is_err(), "the draft was sent twice");
        let written = String::from_utf8_lossy(&out.written).into_owned();
        let updates: Vec<&str> = written.split("\u{1b}[?2026h").skip(1).collect();
        let preview =
            |update: &str| update.contains("GAP-ROW-12") && !update.contains("GAP-ROW-01");
        assert!(
            updates.len() >= 2 && preview(updates[0]),
            "the tick's first update is not the preview: {written:?}"
        );
        assert_eq!(
            updates.iter().filter(|update| preview(update)).count(),
            1,
            "not exactly one preview: {written:?}"
        );
        card_once(&terminal, &words, "the pasted card");
        assert!(
            !shell.owes_document(),
            "the card is still owed after the tick"
        );
        let before = out.written.len();
        loop_tick(
            &mut shell,
            &mut band,
            &mut failures,
            &mut out,
            &mut terminal,
        );
        assert!(
            !String::from_utf8_lossy(&out.written[before..]).contains("GAP-ROW-"),
            "the next tick wrote the card's rows again"
        );
    }

    /// What `shell` has asked the runtime for the catalog since the last
    /// call, in order.
    fn catalog_asks_sent(shell: &mut Fixture) -> Vec<crate::tui::bridge::CatalogAsk> {
        let mut asks = Vec::new();
        while let Ok(message) = shell._control.try_recv() {
            if let crate::tui::bridge::TurnControl::Catalog(ask) = message {
                asks.push(ask);
            }
        }
        asks
    }

    #[test]
    fn a_submit_that_previews_asks_a_due_catalog_once_and_writes_the_bytes_it_writes_without_one() {
        // P5 train 11, join check 2 (SUBMIT-CARD-PREVIEW x CATALOG-REFRESH).
        // A submitted prompt is catalog activity (`Shell::send` ->
        // `note_catalog_activity`, on the catalog's clock), and the same
        // Enter starts the preview, whose frame and the card's the tick after
        // it writes (`commit_counted`, whose `settle_column` asks only for an
        // open `/model` column). Covered apart before: the ask by
        // `a_prompt_past_a_failed_catalogs_backoff_asks_for_it_and_one_inside_asks_nothing`
        // (`shell.rs`, a one-line prompt and no frame), the preview by
        // `the_tick_that_shows_a_preview_writes_the_card_in_the_next_frame`
        // (no catalog told). Here one Enter does both: a catalog past its
        // failure's hold is asked once, by the Enter, and by nothing the
        // preview's tick or the next one does; inside the hold, or with no
        // catalog told, nothing is asked; and the bytes the tick writes --
        // the preview's update, then the card's -- are the same in all three,
        // the first being SUBMIT-CARD-PREVIEW's own case.
        let words: Vec<String> = ["CATALOG-ONE", "CATALOG-TWO", "CATALOG-THREE"]
            .map(String::from)
            .to_vec();
        let failed = |retry_at| UiEvent::CatalogUnread {
            provider: crate::provider::ProviderId::Gateway,
            retry: Some(crate::provider::model::CatalogRetry::Unreachable),
            retry_at,
        };
        let cases = [
            ("no catalog told", None, 0),
            (
                "inside the failure's hold",
                Some(failed(catalog_due(Duration::from_secs(60)))),
                0,
            ),
            (
                // A hold that ends as it is told: due on any boot clock.
                "past the failure's hold",
                Some(failed(catalog_due(Duration::ZERO))),
                1,
            ),
        ];
        let mut ticks = Vec::new();
        for (what, told, owed) in cases {
            let (mut shell, mut band, mut failures, mut out, mut terminal) =
                full_with_draft(&words);
            if let Some(event) = told {
                shell.apply(event);
            }
            loop_tick(
                &mut shell,
                &mut band,
                &mut failures,
                &mut out,
                &mut terminal,
            );
            assert_eq!(
                catalog_asks_sent(&mut shell),
                [],
                "{what}: asked before the Enter"
            );
            out.written.clear();
            terminal.fed = 0;
            shell.route_bytes(b"\r");
            assert!(
                shell.previewing(),
                "{what}: no preview, so this case proves nothing"
            );
            assert_eq!(
                catalog_asks_sent(&mut shell),
                vec![crate::tui::bridge::CatalogAsk::ACTIVITY; owed],
                "{what}: the Enter's asks"
            );
            loop_tick(
                &mut shell,
                &mut band,
                &mut failures,
                &mut out,
                &mut terminal,
            );
            let written = out.written.clone();
            assert_eq!(
                catalog_asks_sent(&mut shell),
                [],
                "{what}: the preview's tick asked"
            );
            loop_tick(
                &mut shell,
                &mut band,
                &mut failures,
                &mut out,
                &mut terminal,
            );
            assert_eq!(
                catalog_asks_sent(&mut shell),
                [],
                "{what}: the tick after the card's asked"
            );
            card_once(&terminal, &words, what);
            assert!(
                matches!(
                    shell._work.try_recv(),
                    Ok(crate::tui::bridge::TurnWork::Submit(prompt)) if prompt == words.join("\n")
                ),
                "{what}: the draft was not sent"
            );
            ticks.push((what, written));
        }
        let unit = String::from_utf8_lossy(&ticks[0].1).into_owned();
        let updates: Vec<&str> = unit.split("\u{1b}[?2026h").skip(1).collect();
        assert!(
            updates.len() >= 2
                && updates[0].contains("CATALOG-THREE")
                && !updates[0].contains("CATALOG-ONE")
                && updates[1..]
                    .iter()
                    .any(|update| update.contains("CATALOG-ONE")),
            "the unit's own case is not a preview, then the card: {unit:?}"
        );
        for (what, written) in &ticks[1..] {
            assert!(
                *written == ticks[0].1,
                "{what}: the tick wrote other bytes than with no catalog told: {:?}",
                String::from_utf8_lossy(written)
            );
        }
    }

    #[test]
    fn ctrl_o_over_the_catalog_writes_no_plane_change_in_its_turn() {
        // CTRLO-OTHER-PICKERS (opus NIT 4): fx's frame closes the screen
        // Ctrl-O opened over the catalog (`reconcileBeforeFrameRender`,
        // `app_render_runtime.zig:1206-1215@481104fd`), and here the tick
        // does before the frame ([`Shell::settle_band`]), so the turn's bytes
        // hold no `?1049h` and no `?1049l`, and the band stays on the normal
        // plane with the catalog in it.
        let mut shell = shell_of(40, 120);
        let mut band = Band::new();
        let mut out = screen();
        let mut failures = FrameFailures::default();
        let mut tick = |shell: &mut Fixture, band: &mut Band, out: &mut FlakyScreen| {
            let now = Instant::now();
            shell.settle_input(now);
            shell.settle_band(now);
            commit_frame(shell, band, out, &mut failures, now, Reconciled).expect("a frame");
        };
        tick(&mut shell, &mut band, &mut out);
        shell.route_bytes(b"/help\r");
        tick(&mut shell, &mut band, &mut out);
        assert!(
            shell.band_rows().join("\n").contains("Commands "),
            "no catalog"
        );
        let before = out.written.len();
        shell.route_bytes(b"\x0f");
        tick(&mut shell, &mut band, &mut out);
        let turn = String::from_utf8_lossy(&out.written[before..]).into_owned();
        assert!(
            !turn.contains(ENTERS_ALTERNATE),
            "the turn took the plane: {turn:?}"
        );
        assert!(
            !turn.contains(LEAVES_ALTERNATE),
            "the turn gave a plane back: {turn:?}"
        );
        assert!(!band.on_alternate(), "the band is on the other plane");
        assert!(
            shell.band_rows().join("\n").contains("Commands "),
            "the catalog went"
        );
    }

    #[test]
    fn an_escape_pair_settled_in_the_tick_that_reads_a_held_prompts_start_leaves_the_start_ending_the_drain(
    ) {
        // The join with META-PREFIX-DECODE (train 16). Two `ESC` bytes in one
        // read are a meta prefix the decoder holds; only the clock makes them
        // keys -- an Escape at `PAIR_TIMEOUT`, the second at `ESC_TIMEOUT`
        // (`input::Decoder::flush`) -- and the loop's turn asks the clock once,
        // in `settle_input`, after the read and before the drain
        // (`loop_turn`). fx's pass also resolves its keys before the worker's
        // events (`loopCollectFacts`, `main.zig:2975-2982@481104fd`). So in
        // the tick that reads a held prompt's start, a pair still pending is
        // no key yet, and a pair settled there is two Escapes at a prompt the
        // runtime has not started -- they clear the draft, as two Escapes over
        // a draft do with nothing running (`Gestures::escape`) -- and either
        // way the start ends the drain, so `working` follows the frame that
        // shows its `Thinking`. Settled after the drain instead, the same two
        // would be an Escape pair at a running turn: its interrupt. This case
        // is the pair settled in that tick; the next two, the pair still
        // pending there, by hand and through the loop's turns.
        //
        // Settled in that tick, through the loop's own turn: the reads are
        // over at least `ESC_TIMEOUT` before the turn settles them, however
        // the clock falls.
        {
            let mut shell = shell();
            let mut band = Band::new();
            let mut out = StatusScreen::default();
            let mut failures = FrameFailures::default();
            let (events, mut receiver) = mpsc::channel(bridge::UI_EVENTS);
            let none = Duration::ZERO;
            launch_title(&mut shell, &mut band);
            for keys in [&b""[..], b"go\r"] {
                keyed_turn(
                    &mut shell,
                    &mut band,
                    &mut receiver,
                    &mut out,
                    &mut failures,
                    keys,
                    none,
                );
            }
            whole_turn(&mut shell, &events);
            let before = out.vectors.len();
            keyed_turn(
                &mut shell,
                &mut band,
                &mut receiver,
                &mut out,
                &mut failures,
                b"ab\x1b\x1b",
                crate::tui::input::Decoder::ESC_TIMEOUT + Duration::from_millis(20),
            );
            let tick = out.vectors[before..].concat();
            assert_eq!(
                receiver.len(),
                2,
                "the start's tick read past the start: {:?}",
                shows(&tick)
            );
            assert_eq!(
                composer(&shell),
                COMPOSER_MARKER,
                "the pair was not two Escapes ahead of the start"
            );
            let thinking = find(&tick, b"Working");
            let working = find(&tick, WORKING.as_bytes());
            assert!(
                thinking.is_some() && working.is_some() && thinking < working,
                "no working after a frame showing Working: {:?}",
                shows(&tick)
            );
            for _ in 0..3 {
                shell.flush_paced();
                keyed_turn(
                    &mut shell,
                    &mut band,
                    &mut receiver,
                    &mut out,
                    &mut failures,
                    b"",
                    none,
                );
            }
            assert!(receiver.is_empty(), "the turn was never read");
            assert_eq!(states(&out), ["idle", "working", "done"]);
            assert!(
                shell._control.try_recv().is_err(),
                "the pair stopped the turn"
            );
        }
    }

    #[test]
    fn an_escape_pair_still_pending_in_the_tick_that_reads_a_held_prompts_start_is_no_key_and_the_start_ends_the_drain(
    ) {
        // The join with META-PREFIX-DECODE, the pair still pending in the tick
        // that reads a held prompt's start, by hand: the turn's steps called
        // in `loop_turn`'s order, settling the reads at the clock they were
        // read at, which no timeout has passed. The next case drives the same
        // through the loop's own turns.
        let mut shell = shell();
        let mut band = Band::new();
        let mut out = StatusScreen::default();
        let (events, mut receiver) = mpsc::channel(bridge::UI_EVENTS);
        launch_title(&mut shell, &mut band);
        status_tick(&mut shell, &mut band, &mut out);
        shell.route_bytes(b"go\r");
        take_ui_events(&mut shell, &mut receiver);
        shell.settle_band(Instant::now());
        status_tick(&mut shell, &mut band, &mut out);
        whole_turn(&mut shell, &events);
        let before = out.vectors.len();
        let read_at = Instant::now();
        shell.route_read(b"ab\x1b\x1b");
        shell.settle_input(read_at);
        take_ui_events(&mut shell, &mut receiver);
        shell.settle_band(read_at);
        status_tick(&mut shell, &mut band, &mut out);
        let tick = out.vectors[before..].concat();
        assert_eq!(
            receiver.len(),
            2,
            "the start's tick read past the start: {:?}",
            shows(&tick)
        );
        assert_eq!(
            composer(&shell),
            format!("{COMPOSER_MARKER} ab"),
            "the pair was a key"
        );
        let thinking = find(&tick, b"Working");
        let working = find(&tick, WORKING.as_bytes());
        assert!(
            thinking.is_some() && working.is_some() && thinking < working,
            "no working after a frame showing Working: {:?}",
            shows(&tick)
        );
    }

    #[test]
    fn an_escape_pair_pending_through_one_loop_turn_settles_in_the_next_ahead_of_the_start_it_reads(
    ) {
        // The pending pair through the loop's own turns (`loop_turn`), not by
        // hand (join review, SHOULD 2). The turn that reads the pair settles
        // it at a clock no deadline has passed, so it is no key there. The
        // next turn reads nothing, and the clock it settles at has passed both
        // deadlines; the held prompt's start, its answer and its end are on
        // the channel by then. In the production order that turn delivers the
        // pair's two Escapes first, at a prompt the runtime has not started:
        // the draft is cleared and no stop is sent. Then the drain stops
        // behind the start, and the frame showing its `Thinking` goes ahead
        // of `working`. Settled after the drain instead, the two would be an
        // Escape pair at a running turn: its interrupt, with the draft kept.
        //
        // The clock is the case's on the decoder's side. The pair is read
        // stamped `LEAD` ahead of the clock ([`Shell::route_read_at`]). So the
        // reading turn's settle, at the clock inside the turn, finds no
        // deadline passed however long the thread is held in between (under
        // `LEAD`). The next turn's read then waits until both deadlines past
        // the stamp have passed, before that turn settles.
        const LEAD: Duration = Duration::from_millis(250);
        let mut shell = shell();
        let mut band = Band::new();
        let mut out = StatusScreen::default();
        let mut failures = FrameFailures::default();
        let (events, mut receiver) = mpsc::channel(bridge::UI_EVENTS);
        let none = Duration::ZERO;
        launch_title(&mut shell, &mut band);
        for keys in [&b""[..], b"go\r"] {
            keyed_turn(
                &mut shell,
                &mut band,
                &mut receiver,
                &mut out,
                &mut failures,
                keys,
                none,
            );
        }
        let read_at = Instant::now() + LEAD;
        loop_turn(
            &mut shell,
            &mut band,
            &mut receiver,
            &mut out,
            &mut failures,
            |shell| {
                shell.route_read_at(b"ab\x1b\x1b", read_at);
                Ok(())
            },
            |_, _| Ok(Reconciled),
        )
        .expect("the turn that reads the pair");
        assert_eq!(
            composer(&shell),
            format!("{COMPOSER_MARKER} ab"),
            "the pair was a key in the turn that read it"
        );
        whole_turn(&mut shell, &events);
        let settled = read_at + crate::tui::input::Decoder::ESC_TIMEOUT + Duration::from_millis(20);
        let before = out.vectors.len();
        keyed_turn(
            &mut shell,
            &mut band,
            &mut receiver,
            &mut out,
            &mut failures,
            b"",
            settled.saturating_duration_since(Instant::now()),
        );
        let tick = out.vectors[before..].concat();
        assert_eq!(
            receiver.len(),
            2,
            "the settling turn read past the start: {:?}",
            shows(&tick)
        );
        assert_eq!(
            composer(&shell),
            COMPOSER_MARKER,
            "the pair was not two Escapes ahead of the start"
        );
        let thinking = find(&tick, b"Working");
        let working = find(&tick, WORKING.as_bytes());
        assert!(
            thinking.is_some() && working.is_some() && thinking < working,
            "no working after a frame showing Working: {:?}",
            shows(&tick)
        );
        for _ in 0..3 {
            shell.flush_paced();
            keyed_turn(
                &mut shell,
                &mut band,
                &mut receiver,
                &mut out,
                &mut failures,
                b"",
                none,
            );
        }
        assert!(receiver.is_empty(), "the turn was never read");
        assert_eq!(states(&out), ["idle", "working", "done"]);
        assert!(
            shell._control.try_recv().is_err(),
            "the pair stopped the turn"
        );
    }

    /// A held prompt's turn run whole while the UI thread was not looking:
    /// its start, its answer and its end on the channel, and its place given
    /// back.
    fn whole_turn(shell: &mut Fixture, events: &mpsc::Sender<UiEvent>) {
        for event in [
            shell.turn_starts(),
            UiEvent::Delta("THE-ANSWER".to_string()),
            UiEvent::TurnEnded { failure: None },
        ] {
            events.try_send(event).expect("room on the channel");
        }
        shell.handle.give_back();
    }

    /// A tick's bytes as text, for a failure's message.
    fn shows(tick: &[u8]) -> String {
        String::from_utf8_lossy(tick).into_owned()
    }
}
