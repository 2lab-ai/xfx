//! One owner per signal, and nothing in a handler that is not async-signal-safe.
//!
//! A handler restores and re-raises, or it sets a flag. It never repaints and
//! never returns into the UI's frame state: a cooked terminal with a stale band
//! is a recoverable annoyance, a terminal left raw is not
//! (`.prd/03-tui-port.md` §"Signals").
//!
//! Ownership has a **beginning**, and it is the part that is easy to leave out.
//! Between the `tcsetattr` that makes the terminal raw and the last `sigaction`
//! that gives a signal its owner there is a window in which a `SIGTERM` finds
//! the default disposition and a raw terminal, and kills xfx without restoring
//! anything. The window is closed by blocking those signals across the whole
//! transition -- see [`block_owned`], whose result [`install`] consumes -- so
//! that a signal arriving during it is *held* and delivered into the handler a
//! moment later, rather than taken by the kernel.
//!
//! The stop signal needs more than that, because it has an ending the others do
//! not: `SIGTSTP` does not end the process, it hands the terminal back and
//! *pauses*, and the session has to re-take the terminal when it comes back. If
//! it were delivered anywhere but inside a wait, there would be an instant in
//! which the terminal is cooked and the code believes it is reading a raw one --
//! and nothing would ever say otherwise, because the notification is a flag and
//! the reader is parked. So it stays blocked from [`block_owned`] until
//! [`wait_for_input`], which lets it in with `pselect(2)` for the length of the
//! wait and no longer.
//!
//! The invariant the rest of this module exists to keep:
//!
//! > While the terminal is raw, `SIGTSTP` is either blocked or the process is
//! > inside [`wait_for_input`].
//!
//! Which makes the stop always land where a resume can be answered: the wait
//! returns `EINTR`, the caller re-enters raw mode, and only then waits again.

use std::io;
use std::marker::PhantomData;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::Duration;

use super::term;

static RESUMED: AtomicBool = AtomicBool::new(false);
/// Whether a handler has written the abnormal restore -- and with it the
/// `1049l` that sequence leads with -- since this was last asked.
///
/// **Not the same fact as [`RESUMED`], and the difference is a byte on the
/// wire.** `SIGCONT`'s handler sets the resume flag for *any* continue: a
/// `SIGSTOP`, which is uncatchable and therefore runs no handler at all, and a
/// bare `kill -CONT` on a process that was never stopped, as well as the
/// `SIGTSTP` this session handles. Re-entering raw mode and re-announcing the
/// mode set for one of those is harmless -- both are idempotent. Taking the
/// alternate screen again is **not**: `1049h` saves the normal buffer over the
/// save that is holding the user's real screen, and leaves the pair two enters
/// to one leave. So the thing the band needs to know is not "did something
/// continue this process" but "did a handler give the plane back", and only
/// [`stop_for_job_control`] can answer that -- it is the one place
/// [`term::restore_pair`] is written on the way down.
static PLANE_RESTORED: AtomicBool = AtomicBool::new(false);
static WINCH: AtomicBool = AtomicBool::new(false);
/// The write end, for the handlers. `-1` until [`install`] runs, and `-1` again
/// once [`release`] has run.
static POKE: AtomicI32 = AtomicI32::new(-1);

/// The signals whose default disposition would destroy something while the
/// terminal is raw: three that end the process and one that stops it, each
/// leaving a terminal nobody will cook again.
///
/// `SIGCONT` and `SIGWINCH` are deliberately absent. Their handlers only set a
/// flag, and their defaults -- resume, and ignore -- damage nothing, so there
/// is nothing to protect the transition from.
const OWNED_DEATHS: [libc::c_int; 4] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGTSTP];

/// Every signal this module takes an owner's responsibility for, and hands back
/// in [`release`].
const OWNED: [libc::c_int; 6] = [
    libc::SIGINT,
    libc::SIGTERM,
    libc::SIGHUP,
    libc::SIGTSTP,
    libc::SIGCONT,
    libc::SIGWINCH,
];

/// Every handler, in one table, so that "the set is installed or it is not" is
/// a loop rather than six statements with six chances to grow a seventh that
/// forgets the failure path.
const HANDLERS: [(libc::c_int, extern "C" fn(libc::c_int)); 6] = [
    (libc::SIGINT, restore_and_reraise),
    (libc::SIGTERM, restore_and_reraise),
    (libc::SIGHUP, restore_and_reraise),
    (libc::SIGTSTP, stop_for_job_control),
    (libc::SIGCONT, flag_resumed),
    (libc::SIGWINCH, flag_winch),
];

/// The self-pipe a handler pokes so a parked `poll(2)` wakes now rather than at
/// the next tick.
pub(crate) struct Wakeup {
    read: OwnedFd,
    write: OwnedFd,
}

impl Wakeup {
    /// Both ends non-blocking and close-on-exec.
    ///
    /// `pipe2` is not portable (macOS has no such call), so the flags are set
    /// with `fcntl` afterwards. Close-on-exec keeps a spawned command from
    /// inheriting either end, and is set under the lock every start takes
    /// ([`crate::process::pipe`]), so no start's `fork` lands before it.
    /// Non-blocking on the **write** end is the load-bearing one: a full pipe
    /// must make the handler drop the byte, not block the UI thread with the
    /// terminal raw.
    pub(crate) fn new() -> io::Result<Self> {
        let (read, write) = crate::process::pipe()?;
        for end in [read.as_fd(), write.as_fd()] {
            let flags = rustix::fs::fcntl_getfl(end)?;
            rustix::fs::fcntl_setfl(end, flags | rustix::fs::OFlags::NONBLOCK)?;
        }
        Ok(Self { read, write })
    }

    /// The second descriptor the event loop waits on: a handler's poke wakes
    /// the wait now rather than at the next tick.
    pub(crate) fn read_fd(&self) -> BorrowedFd<'_> {
        self.read.as_fd()
    }

    /// Reads until `EAGAIN` and discards everything: the bytes are a wakeup,
    /// never data.
    ///
    /// It runs in the same turn of the loop that waits on the read end, and
    /// that pairing is not optional: a poked pipe nobody read stays readable,
    /// and the wait it is part of returns immediately, forever.
    pub(crate) fn drain(&self) {
        let mut scratch = [0u8; 64];
        while let Ok(read) = rustix::io::read(&self.read, &mut scratch) {
            if read == 0 {
                break;
            }
        }
    }
}

/// Proof that no owned death signal can be delivered right now.
///
/// It exists to be a *token*: [`block_owned`] is the only way to make one and
/// [`install`] is the only thing that takes one, so "every `sigaction` happens
/// while delivery is blocked" is a fact the compiler keeps rather than a
/// comment an edit can quietly falsify. Lifting the block is `Drop`'s job and
/// nothing else's, which is what makes the error paths safe: a `capture` or an
/// `enter_raw` that fails between the block and the installation drops the
/// token on the way out and leaves the mask as it was found.
pub(crate) struct Blocked {
    previous: libc::sigset_t,
    /// `Blocked` is **not** `Send`, and the mask is the reason: `pthread_sigmask`
    /// changes the calling *thread*'s mask, so a token carried to another thread
    /// would be proving something about a thread that never blocked anything.
    /// Keeping it on the thread that made it keeps the proof honest.
    _thread_bound: PhantomData<*const ()>,
}

/// Blocks the owned death signals on the calling thread, returning the proof.
///
/// `pthread_sigmask` rather than `sigprocmask`: POSIX leaves the latter's
/// behaviour unspecified in a process that has more than one thread, and this
/// binary has a Tokio runtime elsewhere in it. The UI thread is the one that
/// owns the terminal, and it is the one whose delivery has to stop.
pub(crate) fn block_owned() -> io::Result<Blocked> {
    // SAFETY: every argument is a valid, initialized `sigset_t` this function
    // owns for the whole call, and the signal numbers are the platform's own.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for signal in OWNED_DEATHS {
            libc::sigaddset(&mut set, signal);
        }
        let mut previous: libc::sigset_t = std::mem::zeroed();
        // `pthread_sigmask` reports failure as the errno itself, not as -1.
        let code = libc::pthread_sigmask(libc::SIG_BLOCK, &set, &mut previous);
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code));
        }
        Ok(Blocked {
            previous,
            _thread_bound: PhantomData,
        })
    }
}

impl Blocked {
    /// Lifts the block on the signals whose default would *end* the process,
    /// and keeps holding the one whose default would *stop* it.
    ///
    /// A pending `SIGINT`, `SIGTERM`, or `SIGHUP` is delivered on the way out of
    /// here, into the handler that was just installed -- which is the point of
    /// having held it. `SIGTSTP` is not, because there is nowhere safe to take a
    /// stop outside a wait; it stays blocked until [`wait_for_input`] lets it in
    /// atomically.
    ///
    /// Returns the mask a wait runs under: the one the thread arrived with, in
    /// which the stop is deliverable. If the caller had already blocked the stop
    /// themselves it stays blocked there too -- their mask is theirs.
    fn lift_deaths_keeping_the_stop(self) -> io::Result<libc::sigset_t> {
        let previous = self.previous;
        // `Drop` must not run: it restores `previous` wholesale, which would let
        // the stop through *here* -- the window this whole design closes.
        std::mem::forget(self);
        // SAFETY: `waiting` is a copy of a set this thread's own `pthread_sigmask`
        // wrote, valid for the whole call.
        unsafe {
            let mut waiting = previous;
            libc::sigaddset(&mut waiting, libc::SIGTSTP);
            let code = libc::pthread_sigmask(libc::SIG_SETMASK, &waiting, std::ptr::null_mut());
            if code != 0 {
                // Deliberately no fallback: leaving the owned signals blocked
                // for the few instructions between here and the caller's restore
                // is strictly safer than unblocking them onto a raw terminal.
                return Err(io::Error::from_raw_os_error(code));
            }
        }
        Ok(previous)
    }
}

impl Drop for Blocked {
    /// Puts back the mask that was there before, rather than an empty one: what
    /// xfx blocked is xfx's to unblock, and a caller who had blocked something
    /// of their own must still have it blocked afterwards.
    ///
    /// This is the *abandon* path -- a transition that failed before the
    /// handlers were in place. The successful one goes through
    /// [`Blocked::lift_deaths_keeping_the_stop`], which does not run this.
    fn drop(&mut self) {
        // SAFETY: `previous` is the set this thread's own `pthread_sigmask`
        // wrote, and it is still owned by this value.
        unsafe {
            libc::pthread_sigmask(libc::SIG_SETMASK, &self.previous, std::ptr::null_mut());
        }
    }
}

/// What a completed installation hands the session.
///
/// Two things, because they are the same fact seen from two sides: whether the
/// session was already resumed before it began, and the proof that the stop
/// signal is still held. It is `!Send` for the same reason [`Blocked`] is -- the
/// mask it describes belongs to one thread.
#[must_use]
pub(crate) struct Held {
    /// The resume flag as it stood the moment the death signals were let
    /// through, which is the last instant anything could have changed it before
    /// the first wait.
    resumed: bool,
    /// The mask a wait runs under: the one the process arrived with, in which
    /// the stop signal is deliverable.
    during_wait: libc::sigset_t,
    _thread_bound: PhantomData<*const ()>,
}

impl Held {
    /// Whether raw mode has to be entered again before the session announces
    /// itself.
    ///
    /// The snapshot is **authoritative**, and the mask is why: between the
    /// moment it was taken and the first [`wait_for_input`], `SIGTSTP` cannot be
    /// delivered, so nothing can stop and resume this process in between and
    /// leave the answer stale. What it still catches is a bare `SIGCONT` --
    /// an operator's `kill -CONT` on a process that was never stopped -- whose
    /// handler sets the flag anyway; re-entering raw mode for one of those costs
    /// a mode set and is right for the same reason the real case is.
    pub(crate) fn stopped_before_the_session_began(&self) -> bool {
        self.resumed
    }
}

impl Drop for Held {
    /// Gives the stop signal back at the end of the session.
    ///
    /// The handlers are still installed here and the caller's restore has not
    /// run yet, so a `SIGTSTP` landing in this gap is *handled*: it cooks the
    /// terminal and stops, and the restore that follows on resume is idempotent.
    fn drop(&mut self) {
        // SAFETY: `during_wait` is a set this thread's own `pthread_sigmask`
        // wrote, and it is still owned by this value.
        unsafe {
            libc::pthread_sigmask(libc::SIG_SETMASK, &self.during_wait, std::ptr::null_mut());
        }
    }
}

/// Installs every handler the TUI owns, without `SA_RESTART`, and lifts the
/// block on everything except the stop.
///
/// The missing `SA_RESTART` is deliberate: a `pselect(2)` or `read(2)` parked
/// when a signal arrives must return `EINTR` so the UI thread gets a turn.
///
/// `blocked` is taken **by value** because the ordering is the point. It cannot
/// be produced except by [`block_owned`], and nothing is let through until the
/// last `sigaction` has returned, so a signal that arrived any time after the
/// terminal went raw is still pending here and is delivered into a handler the
/// instant this function lets it through.
///
/// On failure the terminal is given back **before** any mask is: a half-installed
/// set means some of these signals still have their default disposition, and
/// unblocking first would let one of them end the process on a terminal that is
/// still raw. The caller's restore runs afterwards as well, and a second restore
/// costs nothing -- but it must not be the first one.
pub(crate) fn install(wakeup: &Wakeup, blocked: Blocked) -> io::Result<Held> {
    POKE.store(wakeup.write.as_raw_fd(), Ordering::Release);
    if let Err(err) = install_handlers(&blocked) {
        term::restore_pair();
        // Explicit and after the restore, because the order is the fix.
        drop(blocked);
        return Err(err);
    }
    let during_wait = match blocked.lift_deaths_keeping_the_stop() {
        Ok(mask) => mask,
        Err(err) => {
            // Same ordering as above: the terminal goes back before a mask does.
            term::restore_pair();
            return Err(err);
        }
    };
    // The delivery point for everything except the stop: a `SIGTERM` held across
    // the transition ends the process on the line above. The flag is read after
    // it, and it cannot change again until the first wait -- see
    // `Held::stopped_before_the_session_began`.
    //
    // And the stop handler's record of a restore is taken with it: a stop on
    // the way in is answered by the caller's `resume` before anything is drawn,
    // so that record is about a band that never painted, and left standing it
    // would answer the next bare `kill -CONT` as a plane given back
    // ([`take_plane_restored`]).
    let _ = take_plane_restored();
    Ok(Held {
        resumed: take_resumed(),
        during_wait,
        _thread_bound: PhantomData,
    })
}

/// Waits until one of `fds` has something to read or `timeout` passes, letting
/// the stop signal in for the length of the wait and no longer.
///
/// `pselect(2)` rather than `poll(2)`, because the unmask and the wait have to
/// be **one** operation. With a plain `poll` the sequence would be unmask, then
/// wait, and a `SIGTSTP` arriving between the two would be delivered outside the
/// wait -- exactly the window this call exists to close. `pselect` installs the
/// mask, waits, and puts the old mask back, and the kernel does not let anything
/// in between. The event loop's fixed tick is expressed as this call's
/// `timeout` for that reason and no other: a `poll` with an 8 ms timeout would
/// be the same wait with the window back in it.
///
/// `pselect` and not `ppoll`, because macOS has no `ppoll(2)`. `pselect` is
/// POSIX, is a real syscall on both targets (Darwin links `pselect$1050`), and
/// is the portable spelling of the same atomicity.
///
/// `Ok(true)` means at least one descriptor is readable; `Ok(false)` means the
/// timeout passed with nothing to read. `ErrorKind::Interrupted` means a signal
/// was delivered *inside* the wait, which is where every stop and every resume
/// in this design happens. A `None` timeout waits without a deadline.
pub(crate) fn wait_for_input(
    fds: &[BorrowedFd<'_>],
    timeout: Option<Duration>,
    held: &Held,
) -> io::Result<bool> {
    let mut highest = -1;
    for fd in fds {
        let raw = fd.as_raw_fd();
        // `FD_SET` on a descriptor at or past `FD_SETSIZE` writes outside the
        // set. The TUI only ever waits on standard input and its own self-pipe,
        // but the check is what makes the `unsafe` below true for every caller
        // rather than for the current one.
        if raw < 0 || raw as usize >= libc::FD_SETSIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the descriptor is out of range for pselect",
            ));
        }
        highest = highest.max(raw);
    }
    if highest < 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a wait on no descriptors would never end",
        ));
    }
    let deadline = timeout.map(|timeout| libc::timespec {
        tv_sec: libc::time_t::try_from(timeout.as_secs()).unwrap_or(libc::time_t::MAX),
        // `subsec_nanos` is under a billion by construction, so this is the
        // whole remainder rather than a clamp of it.
        tv_nsec: libc::c_long::from(timeout.subsec_nanos()),
    });
    // SAFETY: `readable` is zeroed before use and every descriptor in it was
    // just range-checked; the mask is a set this thread wrote; `deadline` is
    // owned here and lives across the call, and a null one means "no deadline";
    // the null write/error sets mean "not interested".
    let waited = unsafe {
        let mut readable: libc::fd_set = std::mem::zeroed();
        libc::FD_ZERO(&mut readable);
        for fd in fds {
            libc::FD_SET(fd.as_raw_fd(), &mut readable);
        }
        libc::pselect(
            highest + 1,
            &mut readable,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            deadline
                .as_ref()
                .map_or(std::ptr::null(), |deadline| deadline),
            &held.during_wait,
        )
    };
    if waited < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(waited > 0)
}

/// Every `sigaction` the TUI owns.
///
/// It takes the block by reference and never uses it: the parameter is the
/// requirement, spelled so that a future edit cannot install a handler outside
/// the window the mask protects without first removing an argument it would
/// have to explain.
///
/// **A `SIGINT` this process was started ignoring is left ignored**, as fx
/// c1db919 leaves it: fx installs its restore for `SIGTERM` and `SIGHUP` only
/// (`installAbnormalExitHandlers`, `app_lifecycle.zig:82-104` -- "SIGINT is not
/// included because raw mode disables terminal-generated SIGINT"). An ignore is
/// the launcher's choice -- `nohup … &` from a non-interactive shell makes it,
/// so that everything under it inherits the ignore -- and a handler here would
/// undo it for every command the session runs, because `exec` gives a caught
/// signal its default. An ignored signal cannot reach a raw terminal, so there
/// is nothing for a handler to protect. `SIGHUP` and `SIGTERM` are owned
/// whatever the launcher said, as fx's are: a hangup or a supervisor's stop
/// still restores the terminal before the process ends.
fn install_handlers(_blocked: &Blocked) -> io::Result<()> {
    // SAFETY: every handler installed below is `extern "C"`, allocates nothing,
    // takes no lock, and calls only `write`, `signal`, `raise`, and an atomic
    // swap -- each of which POSIX lists as async-signal-safe.
    unsafe {
        for (signal, func) in HANDLERS {
            if signal == libc::SIGINT && launcher_ignored(signal) {
                continue;
            }
            handler(signal, func)?;
        }
        // The UI owns one terminal; a failed write is handled by its return
        // value, not by dying.
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    Ok(())
}

/// Reinstalls the SIGTSTP handler after a resume.
///
/// Not optional: [`stop_for_job_control`] resets the disposition to default
/// before raising, so after one `SIGTSTP` a second would stop the process with
/// the terminal still raw. `sigaction` on the UI thread is unconstrained, which
/// is why this belongs here and not in the handler.
///
/// It needs no [`Blocked`] because it reopens no window: the terminal is cooked
/// from the moment the stop handler restored it until `resume` enters raw mode
/// again, and `resume` calls this **first**, so the default disposition and a
/// raw terminal are never true at the same time.
pub(crate) fn install_tstp() -> io::Result<()> {
    // SAFETY: as `install`; the handler is the same one, reinstated.
    unsafe { handler(libc::SIGTSTP, stop_for_job_control) }
}

/// Gives every owned signal back, once the terminal has been given back.
///
/// Two things end here. The dispositions: after `term::shutdown` there is
/// nothing left for a handler to restore, and a `SIGTERM` arriving during the
/// exit should end the process rather than write another restore sequence over
/// a terminal the user has back. And the poke: the handlers are process-wide
/// state, but the pipe they were given is a **session-local** descriptor, so a
/// `SIGCONT` or `SIGWINCH` arriving after the session ended would otherwise
/// write a byte into whatever the process had opened at that number since.
///
/// The order is the safety argument. Dispositions first, so no *new* handler
/// invocation can begin; then the poke, so no handler can read a stale
/// descriptor. A handler already executing cannot be in flight, because every
/// handler runs on the UI thread and the UI thread is the one running this
/// function: every other thread of a session is started through
/// [`spawn_unsignalled`] -- or by a thread that was -- and so with the whole
/// owned set blocked, and a process-directed signal is delivered only to a
/// thread that does not block it.
///
/// `SIGPIPE` is left alone on purpose: the Rust runtime sets it to `SIG_IGN`
/// before `main`, so "restoring the default" would hand back a process more
/// fragile than the one xfx was given.
///
/// A `SIGINT` the session left ignored ([`install_handlers`]) is left ignored
/// here too: it is still the launcher's, and the default would undo the ignore
/// for whatever the process does after the session.
pub(crate) fn release() {
    // SAFETY: `signal` with `SIG_DFL` on a platform signal number; a failure is
    // reported by return value and there is nothing to do about one here.
    unsafe {
        for signal in OWNED {
            if signal == libc::SIGINT && launcher_ignored(signal) {
                continue;
            }
            libc::signal(signal, libc::SIG_DFL);
        }
    }
    POKE.store(-1, Ordering::Release);
}

/// After [`release`], for what is left of a process that is ending: a death by
/// signal still lets the terminal go first ([`term::let_go`]). A third Ctrl+C,
/// which the terminal makes a signal of again by now, comes ahead of the
/// exit's own.
pub(crate) fn let_go_on_death() {
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        if signal == libc::SIGINT && launcher_ignored(signal) {
            continue;
        }
        // SAFETY: the handler makes async-signal-safe calls alone. One that
        // cannot be installed leaves the default, which ends the process too.
        let _ = unsafe { handler(signal, let_go_and_reraise) };
    }
}

/// Whether `signal` is ignored right now -- before [`install_handlers`], the
/// disposition this process was started with; after it, for `SIGINT`, the same
/// one, since nothing here sets an ignore on it.
fn launcher_ignored(signal: libc::c_int) -> bool {
    // SAFETY: a null new action makes `sigaction` a pure query, and `current`
    // is a valid out-parameter for the call.
    unsafe {
        let mut current: libc::sigaction = std::mem::zeroed();
        libc::sigaction(signal, std::ptr::null(), &mut current) == 0
            && current.sa_sigaction == libc::SIG_IGN
    }
}

/// Starts a thread on which no owned signal can ever be delivered: **the way
/// every thread of a session other than the UI thread is started**.
///
/// A thread is born with its creator's mask, so the whole owned set is blocked
/// on the calling thread for the length of the spawn and put back after: the
/// new thread -- and every thread it starts in turn, a runtime's blocking pool
/// and a resolver's included -- never runs a handler, which is what makes
/// [`release`]'s argument true. It is also what lets a thread be **left to
/// finish on its own** rather than waited for before [`release`]: a socket a
/// user stopped caring about is not a reason to hold the terminal.
///
/// **A child process such a thread starts would inherit the mask too**: the
/// standard library's `Command` does not reset it (pinned by
/// `a_child_process_inherits_the_mask_its_thread_was_started_with`), and a
/// command born with `SIGTERM` blocked ignores a `timeout`. So every child xfx
/// starts is made by [`crate::process::command`], which empties the mask
/// between `fork` and `exec`.
///
/// A signal that arrives during the spawn stays pending on this thread and is
/// delivered into its handler the moment the mask is put back.
pub(crate) fn spawn_unsignalled<F, T>(name: &str, body: F) -> io::Result<std::thread::JoinHandle<T>>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    // SAFETY: every argument is a valid, initialized `sigset_t` this function
    // owns for the whole call, and the signal numbers are the platform's own.
    let previous = unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for signal in OWNED {
            libc::sigaddset(&mut set, signal);
        }
        let mut previous: libc::sigset_t = std::mem::zeroed();
        let code = libc::pthread_sigmask(libc::SIG_BLOCK, &set, &mut previous);
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code));
        }
        previous
    };
    // In a unit test the thread runs in the case's fake process, as the
    // thread that starts it does (`crate::test_env`); a build is unchanged.
    #[cfg(test)]
    let body = crate::test_env::carried(body);
    let spawned = std::thread::Builder::new()
        .name(name.to_string())
        .spawn(body);
    // SAFETY: `previous` is the set this thread's own `pthread_sigmask` wrote.
    unsafe {
        libc::pthread_sigmask(libc::SIG_SETMASK, &previous, std::ptr::null_mut());
    }
    spawned
}

/// Each owned signal, and whether it is blocked on the calling thread: what a
/// case runs on a thread it wants to know the mask of.
#[cfg(test)]
pub(crate) fn owned_blocked_here() -> Vec<(libc::c_int, bool)> {
    // SAFETY: a `NULL` `set` makes this a pure query, and `current` is a valid
    // out-parameter for the whole call.
    let current = unsafe {
        let mut current: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut current);
        libc::pthread_sigmask(libc::SIG_BLOCK, std::ptr::null(), &mut current);
        current
    };
    OWNED
        .iter()
        // SAFETY: `current` is a set this function initialized.
        .map(|signal| {
            (
                *signal,
                unsafe { libc::sigismember(&current, *signal) } == 1,
            )
        })
        .collect()
}

/// # Safety
///
/// `func` must be async-signal-safe for every context `signal` can be delivered
/// in, because it is installed with an empty mask and no `SA_RESTART`.
unsafe fn handler(signal: libc::c_int, func: extern "C" fn(libc::c_int)) -> io::Result<()> {
    let mut action: libc::sigaction = std::mem::zeroed();
    action.sa_sigaction = func as usize;
    libc::sigemptyset(&mut action.sa_mask);
    action.sa_flags = 0;
    if libc::sigaction(signal, &action, std::ptr::null_mut()) != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

extern "C" fn restore_and_reraise(signal: libc::c_int) {
    limit_the_end();
    term::restore_pair();
    die_by(signal);
}

/// The end of a process whose terminal has been given back.
extern "C" fn let_go_and_reraise(signal: libc::c_int) {
    limit_the_end();
    die_by(signal);
}

fn die_by(signal: libc::c_int) {
    term::let_go();
    // SAFETY: both calls are async-signal-safe, and the disposition being
    // restored is the default one, so the re-raise terminates this process with
    // the signal rather than re-entering its handler.
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
    }
}

/// Ends the process in a second and a half whatever the handler that called
/// this is still doing.
///
/// Each step of the restore has a limit of its own ([`term::restore_pair`],
/// [`term::let_go`]), so this is for the one nobody thought of: a signal that
/// asks a process to end has to end it, and a terminal left as it was is the
/// smaller loss. The kernel keeps the time and `SIGALRM`'s default does it, so
/// a process that ends this way says `SIGALRM` rather than the signal it was
/// sent.
fn limit_the_end() {
    // SAFETY: every argument is owned here and lives across its call, and each
    // call is a bare system call, which allocates nothing and takes no lock.
    unsafe {
        libc::signal(libc::SIGALRM, libc::SIG_DFL);
        let mut alarm: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut alarm);
        libc::sigaddset(&mut alarm, libc::SIGALRM);
        libc::pthread_sigmask(libc::SIG_UNBLOCK, &alarm, std::ptr::null_mut());
        let mut limit: libc::itimerval = std::mem::zeroed();
        limit.it_value.tv_sec = 1;
        limit.it_value.tv_usec = 500_000;
        libc::setitimer(libc::ITIMER_REAL, &limit, std::ptr::null_mut());
    }
}

extern "C" fn stop_for_job_control(_signal: libc::c_int) {
    let restored = term::restore_pair();
    // Those bytes carry `1049l` ([`term::abnormal_restore`]), so a session
    // that was reviewing a change on the alternate screen is on the normal
    // buffer now. Recorded **here**, where the restore is really written,
    // rather than inferred from the resume that follows: an uncatchable
    // `SIGSTOP` never reaches this function and a bare `kill -CONT` never
    // follows a stop at all, and both of those set the resume flag too.
    if restored {
        flag_plane_restored();
    }
    // SAFETY: as above. `SIGSTOP` is raised rather than `SIGTSTP` re-raised
    // because only an unblockable stop is a *genuine* stop; the disposition
    // reset is what keeps `install_tstp` honest work rather than ceremony.
    unsafe {
        libc::signal(libc::SIGTSTP, libc::SIG_DFL);
        libc::raise(libc::SIGSTOP);
    }
}

/// Records that the abnormal restore has been written, so the plane it gave
/// back can be taken again by the thread that owns the terminal.
///
/// A plain relaxed-ordering store on a lock-free atomic, which is what makes it
/// usable from a handler -- the same shape [`flag_resumed`] uses. Written
/// **after** [`term::restore_pair`] says so, because what it records is that
/// those bytes went out.
fn flag_plane_restored() {
    PLANE_RESTORED.store(true, Ordering::Release);
}

extern "C" fn flag_resumed(_signal: libc::c_int) {
    if !RESUMED.swap(true, Ordering::AcqRel) {
        poke();
    }
}

extern "C" fn flag_winch(_signal: libc::c_int) {
    if !WINCH.swap(true, Ordering::AcqRel) {
        poke();
    }
}

/// One byte, best effort. A full pipe means a wakeup is already queued, and the
/// *fact* of the signal lives in the atomic rather than in the byte.
fn poke() {
    let fd = POKE.load(Ordering::Acquire);
    if fd >= 0 {
        let byte = [1u8];
        // SAFETY: `write` is async-signal-safe; a short write and `EAGAIN` are
        // both ignored on purpose.
        unsafe {
            libc::write(fd, byte.as_ptr().cast(), 1);
        }
    }
}

pub(crate) fn take_resumed() -> bool {
    RESUMED.swap(false, Ordering::AcqRel)
}

/// Whether a handler gave the alternate screen back since this was last asked.
///
/// **Taken rather than read**, like every other flag here: the fact is consumed
/// by the one turn that acts on it, so a later bare `SIGCONT` cannot be answered
/// by a stop this loop has already dealt with.
pub(crate) fn take_plane_restored() -> bool {
    PLANE_RESTORED.swap(false, Ordering::AcqRel)
}

/// Whether the window changed size since this was last asked.
///
/// Phase 1 does not re-layout: the event loop takes the flag and drops it, and
/// `docs/parity.md` says so. The one thing that does act on it is the *launch*
/// measurement, which cannot: it reads where the cursor is and how big the
/// screen is and pushes the shell's output above the band from both, so a
/// resize landing between the two readings would aim the push at a row that no
/// longer exists. Re-layout is Phase 2 item 12.
pub(crate) fn take_winch() -> bool {
    WINCH.swap(false, Ordering::AcqRel)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Mutex;

    /// Serializes the tests that install the real handler set.
    ///
    /// Masks are per-thread and need no lock, but dispositions and [`POKE`] are
    /// the *process's*, so two of these running at once would each see the
    /// other's teardown.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    /// Whether `signal` is blocked on the calling thread right now.
    fn masked(signal: libc::c_int) -> bool {
        // SAFETY: a `NULL` `set` makes this a pure query, and `current` is a
        // valid out-parameter for the whole call.
        unsafe {
            let mut current: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut current);
            assert_eq!(
                libc::pthread_sigmask(libc::SIG_BLOCK, std::ptr::null(), &mut current),
                0,
                "read this thread's signal mask"
            );
            libc::sigismember(&current, signal) == 1
        }
    }

    /// Whether `signal` has been raised and not yet delivered.
    fn pending(signal: libc::c_int) -> bool {
        // SAFETY: `set` is a valid out-parameter this function owns.
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            assert_eq!(libc::sigpending(&mut set), 0, "read the pending set");
            libc::sigismember(&set, signal) == 1
        }
    }

    /// Takes a pending signal off this thread without running any disposition.
    ///
    /// Required rather than tidy: this is a test binary, whose `SIGTERM`
    /// disposition is the default one, so unblocking with a `SIGTERM` still
    /// pending would kill the runner.
    fn consume(signal: libc::c_int) {
        // SAFETY: `signal` is pending and blocked on this thread -- asserted by
        // the caller -- so `sigwait` returns immediately rather than parking.
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::sigaddset(&mut set, signal);
            let mut taken: libc::c_int = 0;
            assert_eq!(libc::sigwait(&set, &mut taken), 0, "sigwait");
            assert_eq!(taken, signal, "sigwait took the wrong signal");
        }
    }

    #[test]
    fn a_thread_started_unsignalled_can_take_no_owned_signal_and_its_creator_is_unchanged() {
        let before: Vec<bool> = OWNED.iter().map(|signal| masked(*signal)).collect();
        let (own, started) = spawn_unsignalled("xfx-test", || {
            // And a thread it starts in turn, as a runtime starts its blocking
            // pool, is born with the same mask.
            let started = std::thread::spawn(owned_blocked_here)
                .join()
                .expect("joined");
            (owned_blocked_here(), started)
        })
        .expect("a thread")
        .join()
        .expect("joined");
        for (signal, blocked) in own.into_iter().chain(started) {
            assert!(blocked, "signal {signal} is deliverable off the UI thread");
        }
        let after: Vec<bool> = OWNED.iter().map(|signal| masked(*signal)).collect();
        assert_eq!(after, before);
    }

    /// A TUI thread a unit test starts reads the case's fake process, as
    /// the case does (`crate::test_env`): a worker the case launches is held
    /// to what the case gave it, and refused if it gave nothing.
    #[test]
    fn a_thread_started_unsignalled_is_in_the_process_of_the_case_that_started_it() {
        let model = || {
            crate::config::Environment::from_process()
                .var("XFX_MODEL")
                .map(str::to_string)
        };
        let seen = crate::test_env::FakeProcess::new()
            .var("XFX_MODEL", "xfx-fake-carried")
            .run(|| spawn_unsignalled("xfx-test", model))
            .expect("a thread")
            .join()
            .expect("joined");
        // Compared, never printed (`crate::test_env`).
        assert!(
            seen.as_deref() == Some("xfx-fake-carried"),
            "the started thread's XFX_MODEL is not the case's"
        );
        let refused = spawn_unsignalled("xfx-test", model)
            .expect("a thread")
            .join()
            .is_err();
        assert!(
            refused,
            "a thread started outside a fake process read the real one"
        );
    }

    /// Why [`crate::process::command`] exists: a child made by a bare
    /// `Command` is born with its thread's mask -- so a `SIGTERM` stays
    /// pending and the child keeps running. Pinned, so a standard library that
    /// starts resetting the mask fails here and that module is read again.
    #[test]
    fn a_child_process_inherits_the_mask_its_thread_was_started_with() {
        let mut child = spawn_unsignalled("xfx-test", || {
            // Bare on purpose -- the mask a bare `Command`'s child inherits is
            // this case's subject -- and given no environment;
            // scripts/check-env-reads.py lists it.
            #[allow(
                clippy::disallowed_methods,
                reason = "the bare Command this case is about, its environment cleared"
            )]
            let mut sleep = std::process::Command::new("/bin/sleep");
            crate::process::spawn(sleep.arg("30").env_clear()).expect("a child")
        })
        .expect("a thread")
        .join()
        .expect("joined");
        let pid = libc::pid_t::try_from(child.id()).expect("a pid");
        // SAFETY: `kill` on a child this case started and has not reaped.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
        std::thread::sleep(std::time::Duration::from_secs(1));
        let running = child.try_wait().expect("a status").is_none();
        let _ = child.kill();
        let _ = child.wait();
        assert!(running, "the child took a SIGTERM its thread had blocked");
    }

    #[test]
    fn a_death_signal_that_arrives_while_the_terminal_changes_is_held_not_taken() {
        // The window this closes is the one between `tcsetattr` and the last
        // `sigaction`. There is no assertion that can be laundered into passing
        // here: if the block were not real, `raise` would run the default
        // disposition and the test *binary* would die by SIGTERM, which the
        // runner reports as a signal death rather than a failed assertion.
        let blocked = block_owned().expect("block the owned signals");
        // SAFETY: `raise` targets the calling thread, where SIGTERM is now
        // blocked, so it can reach neither a handler nor a default disposition.
        unsafe {
            libc::raise(libc::SIGTERM);
        }
        assert!(
            pending(libc::SIGTERM),
            "SIGTERM was neither taken nor held, so the block did nothing"
        );
        consume(libc::SIGTERM);
        drop(blocked);
        assert!(
            !masked(libc::SIGTERM),
            "the block outlived the token that proves it"
        );
    }

    #[test]
    fn every_signal_whose_default_would_strand_a_raw_terminal_is_in_the_block() {
        // Names the set, so removing one of them is a failing test rather than
        // a window nobody notices until a supervisor sends that one signal.
        let blocked = block_owned().expect("block the owned signals");
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGTSTP] {
            assert!(
                masked(signal),
                "signal {signal} can still be delivered while the terminal changes"
            );
        }
        drop(blocked);
    }

    /// Whether `T` is `Send`, answered at compile time.
    ///
    /// Rust has no negative bounds, so the answer comes from the inherent
    /// constant applying only when the bound holds and the trait's default
    /// answering when it does not.
    struct IsSend<T>(std::marker::PhantomData<T>);
    trait Fallback {
        const SEND: bool = false;
    }
    impl<T> Fallback for IsSend<T> {}
    impl<T: Send> IsSend<T> {
        const SEND: bool = true;
    }

    #[test]
    fn the_proof_cannot_travel_to_a_thread_that_never_blocked_anything() {
        // `const` blocks, so this is decided when the crate is compiled: a
        // `Blocked` that became `Send` would not fail this test, it would fail
        // the build.
        const {
            assert!(
                !IsSend::<Blocked>::SEND,
                "`Blocked` is Send, so a per-thread mask could be proven by the wrong thread"
            );
        }
        const {
            assert!(
                !IsSend::<Held>::SEND,
                "`Held` is Send, so a wait could run under another thread's mask"
            );
        }
        // The control. Without it this would pass for a check that answers
        // `false` for every type, including one that really is `Send`.
        const {
            assert!(IsSend::<u8>::SEND, "the check itself is broken");
        }
    }

    /// Puts the process's dispositions and the poke back, so a test that
    /// installed the real handler set does not leave it on the runner.
    struct Installed;

    impl Drop for Installed {
        fn drop(&mut self) {
            release();
        }
    }

    #[test]
    fn only_the_handler_that_gave_the_plane_back_says_so() {
        // The provenance the band's plane bookkeeping is gated on. The resume
        // flag answers "did something continue this process"; this one answers
        // "did a handler write the abnormal restore", and only the second is a
        // reason to take the alternate screen again -- `1049h` is not
        // idempotent, and a spurious one leaves the pair two enters to one
        // leave.
        let _serialized = ONE_AT_A_TIME
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Whatever an earlier case left behind.
        let _ = take_plane_restored();
        let _ = take_resumed();

        // A bare `SIGCONT`, and a `SIGSTOP` that ran no handler at all, reach
        // the loop as exactly this: resumed, and nothing given back.
        flag_resumed(libc::SIGCONT);
        assert!(take_resumed(), "the continue was not recorded");
        assert!(
            !take_plane_restored(),
            "a continue no handler answered claimed the plane had been given back"
        );

        // And the stop this session handles, which writes `term::restore_pair`
        // -- `1049l` unconditionally -- before it raises `SIGSTOP`.
        flag_plane_restored();
        flag_resumed(libc::SIGCONT);
        assert!(take_resumed());
        assert!(
            take_plane_restored(),
            "the handler gave the plane back and did not say so"
        );
        // **Taken, not read**: the next continue must not be answered by a stop
        // this loop has already dealt with.
        assert!(
            !take_plane_restored(),
            "the flag was read rather than consumed, so one stop answers every \
             later continue"
        );
    }

    #[test]
    fn a_session_stopped_before_it_read_a_byte_is_reported_by_the_installation() {
        // `install` reads the resume flag on the far side of letting the death
        // signals through, and `hold` branches on what it says: re-enter raw
        // mode, or announce. An answer of `false` for a session that was resumed
        // is a session announcing itself on a cooked terminal.
        let _serialized = ONE_AT_A_TIME
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let wakeup = Wakeup::new().expect("open the self-pipe");
        let installed = Installed;

        flag_resumed(libc::SIGCONT);
        let held =
            install(&wakeup, block_owned().expect("block")).expect("install the handler set");
        assert!(
            held.stopped_before_the_session_began(),
            "a resume that happened during the transition was not reported, \
             so the session would announce itself on a cooked terminal"
        );
        drop(held);

        // And the ordinary session, which must not re-enter raw mode it never
        // left: the flag is taken, not merely read, so it is false again here.
        let quiet = install(&wakeup, block_owned().expect("block")).expect("install again");
        assert!(
            !quiet.stopped_before_the_session_began(),
            "an undisturbed session was told to resume"
        );
        drop(quiet);

        drop(installed);
        assert_eq!(
            POKE.load(Ordering::Acquire),
            -1,
            "the handlers were left holding a descriptor the session is about to close"
        );
    }

    #[test]
    fn a_stop_before_the_session_began_gives_no_plane_back_to_a_later_continue() {
        // A session stopped on its way in is answered by `hold`'s `resume`
        // before anything is drawn. Its handler's record of the restore is
        // about a band that never painted, and left standing it is what the
        // next bare `kill -CONT` would read: the plane "given back" and the
        // program status record rewritten for a stop nothing cleared.
        let _serialized = ONE_AT_A_TIME
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = take_plane_restored();
        let _ = take_resumed();
        let wakeup = Wakeup::new().expect("open the self-pipe");
        let installed = Installed;

        // What `stop_for_job_control` records, and the continue after it.
        flag_plane_restored();
        flag_resumed(libc::SIGCONT);
        let held =
            install(&wakeup, block_owned().expect("block")).expect("install the handler set");
        assert!(held.stopped_before_the_session_began());
        drop(held);

        // A later bare continue: resumed, and nothing given back.
        flag_resumed(libc::SIGCONT);
        assert!(take_resumed());
        assert!(
            !take_plane_restored(),
            "the stop before the session began answered a continue no handler did"
        );
        drop(installed);
    }

    #[test]
    fn the_installation_lets_the_deaths_through_and_keeps_holding_the_stop() {
        let _serialized = ONE_AT_A_TIME
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Fixture guard: a runner that arrived with these blocked would make
        // every assertion below vacuous.
        for signal in [libc::SIGTSTP, libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            assert!(
                !masked(signal),
                "this thread arrived with signal {signal} blocked"
            );
        }

        let wakeup = Wakeup::new().expect("open the self-pipe");
        let installed = Installed;
        let held =
            install(&wakeup, block_owned().expect("block")).expect("install the handler set");

        assert!(
            masked(libc::SIGTSTP),
            "the stop was let out of the transition, so it can be delivered \
             somewhere other than inside the wait"
        );
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            assert!(
                !masked(signal),
                "signal {signal} was left blocked, so a supervisor could not end xfx at all"
            );
        }

        drop(held);
        assert!(
            !masked(libc::SIGTSTP),
            "the session kept the stop after it ended"
        );
        drop(installed);
    }

    #[test]
    fn a_stop_pending_before_the_wait_is_delivered_inside_it() {
        // This is the window the whole design turns on, made reproducible: a
        // signal that is *already pending and blocked* when the wait begins is
        // indistinguishable, from the wait's point of view, from one that
        // arrives a nanosecond after the caller last looked at the flag. If
        // `wait_for_input` does not hand its mask to the kernel, such a signal
        // is never delivered at all and the session parks forever on a terminal
        // it no longer owns.
        //
        // `SIGWINCH` stands in for `SIGTSTP` because the mechanism under test is
        // the atomicity, not the disposition -- and a real `SIGTSTP` here would
        // stop the test binary with no thread left running to resume it
        // (`SIGSTOP` stops them all). The handler is the real one.
        let _serialized = ONE_AT_A_TIME
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let wakeup = Wakeup::new().expect("open the self-pipe");
        let installed = Installed;
        let held =
            install(&wakeup, block_owned().expect("block")).expect("install the handler set");

        // Blocked *after* `block_owned` recorded the mask, so the mask the wait
        // runs under is one in which it is deliverable -- exactly the shape the
        // stop has.
        let outside_the_wait = unsafe {
            let mut winch: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut winch);
            libc::sigaddset(&mut winch, libc::SIGWINCH);
            let mut before: libc::sigset_t = std::mem::zeroed();
            assert_eq!(
                libc::pthread_sigmask(libc::SIG_BLOCK, &winch, &mut before),
                0,
                "block SIGWINCH outside the wait"
            );
            before
        };
        take_winch();
        // SAFETY: `raise` targets this thread, where SIGWINCH is blocked.
        unsafe {
            libc::raise(libc::SIGWINCH);
        }
        assert!(pending(libc::SIGWINCH), "the signal is not pending");

        // A byte turns up shortly. It is the reason a broken wait *fails* here
        // instead of hanging: without the mask the signal never arrives, the
        // wait sits until the byte does, and the assertion below reports a
        // readable descriptor rather than an interruption.
        let (read, write) = crate::process::pipe().expect("open a pipe");
        let writer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            let _ = rustix::io::write(&write, b"x");
        });

        let outcome = wait_for_input(&[read.as_fd()], None, &held);

        writer.join().expect("the writer thread");
        // SAFETY: `outside_the_wait` is the mask this thread had before the test
        // blocked SIGWINCH on top of it.
        unsafe {
            libc::pthread_sigmask(libc::SIG_SETMASK, &outside_the_wait, std::ptr::null_mut());
        }
        take_winch();
        drop(held);
        drop(installed);

        let err = outcome.expect_err(
            "the wait returned readable, so the pending signal was never let in: \
             the mask was not handed to the kernel and the wait is not atomic",
        );
        assert_eq!(
            err.kind(),
            io::ErrorKind::Interrupted,
            "the wait failed for a reason that is not a delivered signal: {err}"
        );
    }

    #[test]
    fn lifting_the_block_puts_the_previous_mask_back_rather_than_an_empty_one() {
        // Something unrelated is blocked first, so "restored" cannot be
        // confused with "cleared".
        // SAFETY: valid sets, owned for the whole call.
        let entry = unsafe {
            let mut mine: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut mine);
            libc::sigaddset(&mut mine, libc::SIGUSR1);
            let mut entry: libc::sigset_t = std::mem::zeroed();
            assert_eq!(
                libc::pthread_sigmask(libc::SIG_BLOCK, &mine, &mut entry),
                0,
                "block SIGUSR1"
            );
            entry
        };

        {
            let _blocked = block_owned().expect("block the owned signals");
            assert!(masked(libc::SIGTERM), "the owned signal was not blocked");
            assert!(
                masked(libc::SIGUSR1),
                "the block replaced the caller's mask instead of adding to it"
            );
        }
        assert!(!masked(libc::SIGTERM), "the block was never lifted");
        assert!(
            masked(libc::SIGUSR1),
            "lifting the block cleared a mask xfx never set"
        );

        // SAFETY: `entry` is the mask this thread had before the test touched
        // it, and putting it back is what keeps the runner's other tests
        // running on the thread they were handed.
        unsafe {
            libc::pthread_sigmask(libc::SIG_SETMASK, &entry, std::ptr::null_mut());
        }
    }

    /// What `signal` is disposed to right now: `SIG_DFL`, `SIG_IGN`, or the
    /// address of a handler. Read only -- a null new action makes `sigaction`
    /// a query.
    fn disposition(signal: libc::c_int) -> libc::sighandler_t {
        // SAFETY: `current` is a valid out-parameter for the call.
        unsafe {
            let mut current: libc::sigaction = std::mem::zeroed();
            assert_eq!(
                libc::sigaction(signal, std::ptr::null(), &mut current),
                0,
                "query signal {signal}'s disposition"
            );
            current.sa_sigaction
        }
    }

    /// The case [`an_inherited_sigint_ignore_outlives_the_session`] runs
    /// again in a runner started ignoring `SIGINT`, `SIGHUP` and `SIGTERM`.
    const INHERITED_SIGINT_CASE: &str =
        "tui::signals::tests::the_installation_keeps_an_ignored_sigint_and_owns_the_rest";

    #[test]
    fn the_installation_keeps_an_ignored_sigint_and_owns_the_rest() {
        // A launcher's `SIGINT` ignore is kept, as fx c1db919 keeps it: fx
        // installs its restore for `SIGTERM` and `SIGHUP` only
        // (`installAbnormalExitHandlers`, `app_lifecycle.zig:82-104`, "SIGINT
        // is not included because raw mode disables terminal-generated
        // SIGINT"), so `nohup … &`'s ignore reaches every command it runs and
        // a `kill -INT` changes nothing. Whatever this runner was started
        // with is the case: ignoring `SIGINT`, `SIGHUP` and `SIGTERM` (the copy
        // the next case starts) or not (the ordinary run), and both are
        // asserted. The keep is `SIGINT`'s alone: `SIGHUP` and `SIGTERM` get the
        // restore over an ignore too, so a skip widened past `SIGINT` fails in
        // that copy.
        let _serialized = ONE_AT_A_TIME
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let inherited = disposition(libc::SIGINT) == libc::SIG_IGN;
        // The copy's premise, checked rather than trusted: a runner that did
        // not really start these ignored would make the two checks below about
        // signals at their default.
        for signal in told_ignored_at_entry() {
            assert_eq!(
                disposition(signal),
                libc::SIG_IGN,
                "the copy was not started ignoring signal {signal}"
            );
        }
        let wakeup = Wakeup::new().expect("open the self-pipe");
        let installed = Installed;
        let restore: extern "C" fn(libc::c_int) = restore_and_reraise;
        let restore = restore as libc::sighandler_t;
        let held =
            install(&wakeup, block_owned().expect("block")).expect("install the handler set");
        if inherited {
            assert_eq!(
                disposition(libc::SIGINT),
                libc::SIG_IGN,
                "the installation replaced the SIGINT ignore this process was started with"
            );
        } else {
            assert_eq!(
                disposition(libc::SIGINT),
                restore,
                "a SIGINT at its default was not given the restore"
            );
        }
        // The two fx owns whatever the launcher said, and xfx with it.
        for signal in [libc::SIGTERM, libc::SIGHUP] {
            assert_eq!(
                disposition(signal),
                restore,
                "signal {signal} has no restore to run on a raw terminal"
            );
        }
        drop(held);
        drop(installed);
        assert_eq!(
            disposition(libc::SIGINT),
            if inherited {
                libc::SIG_IGN
            } else {
                libc::SIG_DFL
            },
            "the end of the session did not leave SIGINT as the process was started with it"
        );
        for signal in [libc::SIGTERM, libc::SIGHUP] {
            assert_ne!(
                disposition(signal),
                restore,
                "signal {signal} kept the session's handler after it ended"
            );
        }
    }

    /// The signals the copy [`an_inherited_sigint_ignore_outlives_the_session`]
    /// starts was told it is started ignoring; none in the ordinary run.
    fn told_ignored_at_entry() -> Vec<libc::c_int> {
        env_exception!(var("XFX_TEST_IGNORED_AT_ENTRY"))
            .map(|names| {
                names
                    .split(',')
                    .filter_map(|name| name.parse().ok())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Where the copy is told which signals it was started ignoring.
    const IGNORED_AT_ENTRY: &str = "XFX_TEST_IGNORED_AT_ENTRY";

    /// The case above, in a copy of this test binary started the way `nohup …
    /// &` starts one and further -- `SIGINT`, `SIGHUP` and `SIGTERM` ignored --
    /// so its ignore branch is the one that runs, and the two signals xfx owns
    /// over an ignore are asked to be owned. Counted, not only exited-zero: a
    /// filter that matched nothing passes.
    #[test]
    fn an_inherited_sigint_ignore_outlives_the_session() {
        use std::os::unix::process::CommandExt;

        // SAFETY: `ignore` is a plain struct for which all-zero is valid, then
        // given `SIG_IGN`.
        let ignore = unsafe {
            let mut ignore: libc::sigaction = std::mem::zeroed();
            ignore.sa_sigaction = libc::SIG_IGN;
            libc::sigemptyset(&mut ignore.sa_mask);
            ignore
        };
        let mut runner =
            crate::process::command(std::env::current_exe().expect("this test binary"));
        const IGNORED: [libc::c_int; 3] = [libc::SIGINT, libc::SIGHUP, libc::SIGTERM];
        runner.args(["--exact", "--test-threads=1", INHERITED_SIGINT_CASE]);
        runner.env(
            IGNORED_AT_ENTRY,
            IGNORED.map(|signal| signal.to_string()).join(","),
        );
        // SAFETY: the child only calls `sigaction` on a value it owns by copy.
        unsafe {
            runner.pre_exec(move || {
                for signal in IGNORED {
                    if libc::sigaction(signal, &ignore, std::ptr::null_mut()) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let output = crate::process::output(&mut runner).expect("a runner");
        let report = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            output.status.success() && report.contains("test result: ok. 1 passed"),
            "{report}"
        );
    }
}
