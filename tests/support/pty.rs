//! The pseudoterminal harness both acceptance suites drive the real binary
//! through.
//!
//! It lives here rather than in one suite because a copy is not a harness: the
//! retained slave descriptor, the non-blocking master, and the field-by-field
//! `TerminalState` comparator are each the answer to a way an earlier version
//! of these tests passed while proving nothing, and a second copy would drift
//! back into that. The reasons travel with the code, in the doc comments below.

use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rustix::fs::{fcntl_getfl, fcntl_setfl, Mode, OFlags};
use rustix::process::{waitid, Pid, Signal, WaitId, WaitIdOptions};
use rustix::pty::{grantpt, openpt, ptsname, unlockpt, OpenptFlags};
use rustix::termios::{
    tcgetattr, tcgetwinsize, ControlModes, InputModes, LocalModes, OutputModes, SpecialCodeIndex,
    Termios, Winsize,
};

/// How long a test waits for expected output before failing.
pub const WAIT: Duration = Duration::from_secs(20);

/// How long the harness sleeps when a non-blocking descriptor has nothing yet.
pub const IDLE_POLL: Duration = Duration::from_millis(2);

/// Waits `wait` out on a timer the system does not fire late on purpose,
/// and never returns before it is out.
///
/// For a wait the paste measure counts ([`Session::write_raw_traced`]): a
/// full queue's [`IDLE_POLL`], and a paced paste's planned pause. A
/// `thread::sleep` is a timer macOS may coalesce with others and fire late,
/// by as much as the thread's QoS allows, and CI's macOS runners run every
/// test thread at the priority of a utility clamp (20T). There a 12 ms
/// sleep took 12.1-109 ms (median 31-57), a full queue's 2 ms sleep up to
/// 30 ms, and the paced paste's planned pause was the whole of every pause
/// that rejected its sessions (CI-PTY-WAIT §13). A kqueue timer marked
/// `NOTE_CRITICAL` is held to its deadline instead: 12.0-18.1 ms for 12 ms
/// on the same rows. A wait that spins would be as exact, but the full
/// queue's poll runs for most of a paste, and the TUI that drains the queue
/// needs the CPU it would take.
///
/// A signal landing on the thread ends the `kevent` early (`EINTR`); the
/// timer is set again for what is left, so the wait is never short. Linux
/// does not stretch a sleep (12.04-12.14 ms for 12 ms on CI), so there it
/// is `thread::sleep`.
#[cfg(target_os = "macos")]
pub fn sleep_on_time(wait: Duration) {
    use std::os::fd::{AsRawFd, FromRawFd};

    let deadline = Instant::now() + wait;
    // SAFETY: `kqueue` takes nothing and returns a new descriptor or -1. A
    // kqueue is not inherited by a child created with fork(2), so no start
    // in another thread carries it.
    let queue = unsafe { libc::kqueue() };
    assert!(queue >= 0, "kqueue: {}", io::Error::last_os_error());
    // SAFETY: `queue` is a descriptor just opened here and owned by nothing
    // else; `OwnedFd` closes it once, on any way out.
    let queue = unsafe { OwnedFd::from_raw_fd(queue) };
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        // SAFETY: `kevent` is plain data, for which all zeroes is a value.
        let (mut change, mut event): (libc::kevent, libc::kevent) =
            unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
        change.ident = 1;
        change.filter = libc::EVFILT_TIMER;
        change.flags = libc::EV_ADD | libc::EV_ONESHOT;
        change.fflags = libc::NOTE_USECONDS | libc::NOTE_CRITICAL;
        change.data = libc::intptr_t::try_from(left.as_micros().max(1)).expect("a wait in range");
        // SAFETY: one change to read and room for one event to write, both
        // alive for the call; a null timeout waits for the event.
        let got = unsafe {
            libc::kevent(
                queue.as_raw_fd(),
                &change,
                1,
                &mut event,
                1,
                std::ptr::null(),
            )
        };
        if got < 0 {
            let err = io::Error::last_os_error();
            assert_eq!(
                err.kind(),
                io::ErrorKind::Interrupted,
                "the kqueue timer: {err}"
            );
            continue;
        }
        assert_eq!(got, 1, "the kqueue timer returned {got} events");
        assert_eq!(
            event.flags & libc::EV_ERROR,
            0,
            "the kqueue timer: {}",
            io::Error::from_raw_os_error(i32::try_from(event.data).unwrap_or(0))
        );
    }
}

/// [`sleep_on_time`] where a sleep is not stretched: `thread::sleep`, which
/// already sleeps again for what is left when a signal ends it early.
#[cfg(not(target_os = "macos"))]
pub fn sleep_on_time(wait: Duration) {
    thread::sleep(wait);
}

/// How long [`Session::type_bytes`] lets the terminal stay quiet after a write
/// that ended a bracketed paste, before it types anything more.
///
/// The TUI drops input that follows a paste, whoever typed it, until the input
/// has been quiet for about 50 ms plus a turn of its loop (8 ms) plus that
/// turn's work, counted from when it reads the paste's last byte and started
/// again by every byte it drops (`PASTE_QUIET` and `TICK` in `src/tui/`, not
/// visible from here, so spelled out). Fast input there is lost by design, and
/// said. **These harnesses model paced input**: a test's next key comes after
/// this pause, as a person's does once they have seen the paste land. The
/// whole pause is taken at the next write -- after whatever the test waited to
/// see -- rather than counted from the paste's own write, which a debug build
/// on a loaded machine can spend most of reading and settling the paste. About
/// four times the window. `paste_quiet_stays_within_what_was_measured` in
/// `src/tui/input.rs` assumes this 250 ms, spelled out there, and nothing
/// checks that the two (and `scripts/smoke-tui.sh`'s) agree: change all three
/// together. A test about input *inside* the window uses
/// [`Session::write_raw`], which takes no pause.
pub const PASTE_PAUSE: Duration = Duration::from_millis(250);

/// How many times a pty allocation is attempted before the harness gives up.
///
/// Allocating a pty is not purely a function of this process: `/dev/ptmx` is a
/// shared, bounded resource, and on a host running several test suites (and
/// several terminals) at once the kernel can refuse an allocation that would
/// succeed a few milliseconds later. Observed on macOS as
/// `open a pty master: Os { code: -6 }` in roughly one full
/// `--features fault-injection --test tui` run in eighteen, taking two tests
/// down in the same run, with `kern.tty.ptmx_max` at 511 and a steady draw of
/// about 160 -- spike contention, not exhaustion.
///
/// Ten attempts spaced by `PTY_RETRY_PAUSE` cover such a spike without hiding
/// anything: a shortage that is real outlives eighty milliseconds, and
/// `retrying` still panics with the kernel's own error and the number of
/// attempts behind it.
const PTY_ATTEMPTS: u32 = 10;

/// How long the harness waits before re-attempting a refused pty allocation.
const PTY_RETRY_PAUSE: Duration = Duration::from_millis(8);

// ---------------------------------------------------------------------------
// the pseudoterminal harness
// ---------------------------------------------------------------------------

/// A pty pair: the side a test writes to and reads from, the device name the
/// child opens as its stdin, stdout, and stderr, and **one slave descriptor
/// held open for the pty's whole life**.
///
/// That retained descriptor is the difference between a real test and a
/// comforting one. A pty's line discipline is reinitialized to the system
/// defaults when its **last** slave descriptor closes, so a harness that opened
/// a slave, read `termios`, and closed it again was measuring freshly reset
/// defaults both before the child ran and after it exited -- and would have
/// reported "the terminal was left exactly as it was found" for a child that
/// left it in raw mode with echo off.
/// `the_harness_can_tell_when_a_child_leaves_the_terminal_changed` is the proof
/// that it no longer does.
///
/// The master is non-blocking. With a slave held open the child's exit no
/// longer closes the last one, so a read on the master never reaches EOF; a
/// blocking reader thread would then never return and every `Session` would
/// hang on drop.
pub struct Pty {
    pub master: Arc<File>,
    /// Held, never read from. Its only job is to exist.
    ///
    /// `None` only in the harness's own self-test, which reproduces the earlier
    /// version's blind spot deliberately.
    pub slave: Option<File>,
    pub slave_path: PathBuf,
    /// Whether the harness answers `CSI 6n` ([`Self::open_silent`]).
    answers: bool,
}

/// The question where the cursor is, asked at launch and after a change of size.
const CURSOR_QUERY: &[u8] = b"\x1b[6n";

/// Where the cursor is on a terminal that was given `output`: where it was last
/// put, which is where a frame leaves it, or on the first row of one with
/// nothing on it. As the terminal of a window that changed size without moving
/// a row says it.
fn cursor_after(output: &[u8]) -> Vec<u8> {
    let placed = output
        .split(|byte| *byte == 0x1b)
        .rev()
        .filter_map(|sequence| {
            let end = sequence.iter().position(|byte| *byte == b'H')?;
            let place = sequence[..end].strip_prefix(b"[")?;
            let digits = |byte: &u8| byte.is_ascii_digit() || *byte == b';';
            (place.contains(&b';') && place.iter().all(digits)).then_some(place)
        })
        .next()
        .unwrap_or(b"1;1");
    [b"\x1b[", placed, b"R"].concat()
}

impl Pty {
    /// A terminal that does not say where its cursor is, for a case that
    /// answers for it or is about one that never does.
    pub fn open_silent() -> Self {
        let mut pty = Self::open();
        pty.answers = false;
        pty
    }

    /// A terminal with nothing on it, which says so when it is asked where
    /// its cursor is: the first row. A session starts there at once, where
    /// one on a silent terminal waits a second and starts at the bottom.
    pub fn open() -> Self {
        let master = retrying("allocate a pty master", Self::allocate);
        let name: CString = ptsname(&master, Vec::new()).expect("name the pty slave");
        let slave_path = PathBuf::from(name.to_str().expect("the slave name is utf-8").to_string());
        let flags = fcntl_getfl(&master).expect("read the master's flags");
        fcntl_setfl(&master, flags | OFlags::NONBLOCK).expect("make the master non-blocking");
        let slave = open_slave(&slave_path);
        Self {
            master: Arc::new(File::from(master)),
            slave: Some(slave),
            slave_path,
            answers: true,
        }
    }

    /// One attempt at a fresh, granted, unlocked master.
    ///
    /// The three calls are retried as a single unit rather than one by one: a
    /// `grantpt` or `unlockpt` that failed did so for the master this attempt
    /// had just been handed, and re-running it against that same master asks
    /// the kernel the question it has already refused. Returning the error
    /// drops the `OwnedFd`, which hands the pty back before the next attempt --
    /// so a retry cannot itself become the contention it is waiting out.
    fn allocate() -> Result<OwnedFd, rustix::io::Errno> {
        let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
        grantpt(&master)?;
        unlockpt(&master)?;
        Ok(master)
    }

    /// The pty as an earlier version of this harness had it: nothing retained,
    /// every reading opening a slave and closing it again.
    ///
    /// It exists so that the blind spot can be demonstrated rather than
    /// described. See
    /// `on_macos_a_harness_that_retains_nothing_cannot_see_the_change`, which is
    /// its only caller and, for the reason given there, runs only on macOS --
    /// hence the `cfg`, which keeps this from being dead code elsewhere.
    #[cfg(target_os = "macos")]
    pub fn open_without_a_retained_slave() -> Self {
        let mut pty = Self::open();
        pty.slave = None;
        pty
    }

    /// The line-discipline state of the terminal, as a caller would see it.
    ///
    /// Read through the retained slave. Not through the master: BSD-derived
    /// kernels, macOS among them, answer `tcgetattr` on a pty master with
    /// `ENOTTY`. Not through a freshly opened one either, for the reason in the
    /// type's own documentation.
    pub fn try_termios(&self) -> Result<Termios, rustix::io::Errno> {
        match &self.slave {
            Some(slave) => tcgetattr(slave.as_fd()),
            None => tcgetattr(open_slave(&self.slave_path).as_fd()),
        }
    }

    /// The terminal's dimensions. A shell that resized the window would be
    /// changing state it was lent, exactly like a mode flag.
    pub fn try_winsize(&self) -> Result<Winsize, rustix::io::Errno> {
        match &self.slave {
            Some(slave) => tcgetwinsize(slave.as_fd()),
            None => tcgetwinsize(open_slave(&self.slave_path).as_fd()),
        }
    }
}

/// Opens a pty slave without letting it become this process's terminal.
///
/// `O_NOCTTY` matters on both sides: the test process must not acquire the
/// child's terminal by holding a descriptor on it, and the child claims it
/// deliberately with `TIOCSCTTY` rather than by accident of opening.
///
/// Retried like the master's allocation, and for the same reason: the pressure
/// that makes `/dev/ptmx` refuse an allocation is descriptor and device
/// pressure, and opening the slave it just handed out draws on the same pool.
/// A slave device that is genuinely not there is still an error -- eighty
/// milliseconds later, with the count in the message.
pub fn open_slave(path: &Path) -> File {
    let fd = retrying("open the pty slave", || {
        rustix::fs::open(path, OFlags::RDWR | OFlags::NOCTTY, Mode::empty())
    });
    File::from(fd)
}

/// Runs `attempt` until it succeeds, up to `PTY_ATTEMPTS` times, and panics
/// with the kernel's own error and the number of attempts when it never does.
///
/// The panic is the point. A harness that quietly returned something usable
/// after a failure -- or that retried without a bound -- would turn "this host
/// cannot allocate a pty" into a mystery somewhere downstream, or into a suite
/// that hangs instead of failing. Retrying only widens the window in which a
/// *transient* shortage resolves; a persistent one still ends the test, and the
/// attempt count in the message is what tells the two apart afterwards.
///
/// There is no unit test below this. Making `openpt` fail on demand means
/// substituting the syscall, and a test against a substituted `openpt` would
/// prove that the substitute returns what it was told to -- not that this
/// harness survives a real shortage. The evidence for that is the field
/// observation quoted on `PTY_ATTEMPTS` and the suite runs that no longer
/// reproduce it.
fn retrying<T>(what: &str, mut attempt: impl FnMut() -> Result<T, rustix::io::Errno>) -> T {
    let mut refused = None;
    for tried in 1..=PTY_ATTEMPTS {
        if tried > 1 {
            thread::sleep(PTY_RETRY_PAUSE);
        }
        match attempt() {
            Ok(value) => return value,
            Err(err) => refused = Some(err),
        }
    }
    let refused = refused.expect("a pty is attempted at least once");
    panic!("{what}: {refused:?}, after {PTY_ATTEMPTS} attempts {PTY_RETRY_PAUSE:?} apart")
}

/// The real `xfx` binary running on a pty, with everything it wrote captured.
pub struct Session {
    pub child: Child,
    pub master: Arc<File>,
    pub output: Arc<Mutex<Vec<u8>>>,
    pub reading: Arc<AtomicBool>,
    pub reader: Option<JoinHandle<()>>,
    pub exited: Option<ExitStatus>,
    /// Whether the last write ended a bracketed paste ([`PASTE_PAUSE`]).
    pasted: AtomicBool,
    /// [`Pty::answers`], and how far into [`Self::output`] the query has been
    /// looked for.
    answers: bool,
    asked_to: Arc<Mutex<usize>>,
}

impl Session {
    /// Spawns `command` with a pty on all three standard streams.
    ///
    /// The child gets its own session and claims the pty as its controlling
    /// terminal, because that is what makes a typed Ctrl-C become a real SIGINT
    /// in the child's foreground process group rather than a byte in a buffer.
    pub fn spawn(pty: &Pty, command: Command) -> Self {
        Self::spawn_owning(pty, command, true, None)
    }

    /// [`Self::spawn`] with standard output in a pipe, which the caller reads
    /// from [`Self::child`]: `xfx ... | reader` typed at a terminal.
    pub fn spawn_piping_stdout(pty: &Pty, command: Command) -> Self {
        Self::spawn_owning(pty, command, true, Some(Stdio::piped()))
    }

    /// Spawns a child on the pty that does **not** take it as a controlling
    /// terminal.
    ///
    /// A session leader's terminal is revoked when it exits on BSD-derived
    /// kernels, which makes "what did the child leave behind" unanswerable
    /// there; a child that never claimed the terminal leaves it inspectable.
    ///
    /// That property is what two different kinds of test are built on, and both
    /// are real callers: the harness's own self-test in `tests/interactive.rs`,
    /// where it is what makes the harness's blind spot demonstrable, and every
    /// launch case in `tests/tui.rs`, whose whole claim is read off the terminal
    /// with `modes(&pty)` after the child has been reaped. Use [`Self::spawn`]
    /// when the *child's* controlling terminal is the thing under test -- a
    /// typed Ctrl-C becoming a real `SIGINT` needs one, and this constructor
    /// cannot prove that.
    pub fn spawn_without_taking_the_terminal(pty: &Pty, command: Command) -> Self {
        Self::spawn_owning(pty, command, false, None)
    }

    fn spawn_owning(
        pty: &Pty,
        mut command: Command,
        take_terminal: bool,
        stdout: Option<Stdio>,
    ) -> Self {
        let slave = open_slave(&pty.slave_path);
        let stdin = slave.try_clone().expect("clone the pty slave");
        let stdout =
            stdout.unwrap_or_else(|| Stdio::from(slave.try_clone().expect("clone the pty slave")));
        command
            .stdin(Stdio::from(stdin))
            .stdout(stdout)
            .stderr(Stdio::from(slave));
        if take_terminal {
            // SAFETY: both calls are async-signal-safe and touch only this
            // child's own session and controlling terminal. `std` has already
            // dup'd the pty onto 0/1/2 by the time a `pre_exec` closure runs,
            // so fd 0 is the terminal being claimed.
            unsafe {
                command.pre_exec(|| {
                    rustix::process::setsid()?;
                    rustix::process::ioctl_tiocsctty(BorrowedFd::borrow_raw(0))?;
                    Ok(())
                });
            }
        }
        let child = xfx::process::spawn(&mut command).expect("spawn xfx on the pty");

        let mut session = Self {
            child,
            master: Arc::clone(&pty.master),
            output: Arc::new(Mutex::new(Vec::new())),
            reading: Arc::new(AtomicBool::new(false)),
            reader: None,
            exited: None,
            pasted: AtomicBool::new(false),
            answers: pty.answers,
            asked_to: Arc::new(Mutex::new(0)),
        };
        session.start_reading();
        session
    }

    /// Reads the terminal from here on, into [`Self::text`].
    pub fn start_reading(&mut self) {
        self.reading.store(true, Ordering::SeqCst);
        let thread_master = Arc::clone(&self.master);
        let thread_output = Arc::clone(&self.output);
        let thread_reading = Arc::clone(&self.reading);
        let asked_to = self.answers.then(|| Arc::clone(&self.asked_to));
        self.reader = Some(thread::spawn(move || {
            let mut buffer = [0u8; 4096];
            while thread_reading.load(Ordering::SeqCst) {
                match (&*thread_master).read(&mut buffer) {
                    // A pty whose last slave has closed reads as EOF on some
                    // platforms and as EIO on others. Neither happens here --
                    // the harness holds a slave open on purpose -- so the loop
                    // ends on the flag instead, which is why the master is
                    // non-blocking. Both cases are still handled: the reader
                    // must not spin on a descriptor that is genuinely finished.
                    Ok(0) => break,
                    Ok(read) => {
                        let mut output = thread_output.lock().expect("output lock");
                        output.extend_from_slice(&buffer[..read]);
                        let Some(asked_to) = &asked_to else {
                            continue;
                        };
                        let mut from = asked_to.lock().expect("query lock");
                        while let Some(at) = output[*from..]
                            .windows(CURSOR_QUERY.len())
                            .position(|window| window == CURSOR_QUERY)
                        {
                            let answer = cursor_after(&output[..*from + at]);
                            *from += at + CURSOR_QUERY.len();
                            // A few bytes into a queue that is all but empty.
                            let _ = (&*thread_master).write(&answer);
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(IDLE_POLL);
                    }
                    Err(_) => break,
                }
            }
        }));
    }

    /// Everything the terminal has received so far, decoded leniently: a test
    /// asserts on text, and a partially read multibyte character is not a
    /// failure.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.output.lock().expect("output lock")).into_owned()
    }

    /// Types `bytes` on the terminal, exactly as a keyboard would.
    ///
    /// Written in a loop because the master is non-blocking: a full input queue
    /// is a `WouldBlock`, not a failure, and the reader on the other side is a
    /// real process that will get to it. The write after one that ended a
    /// bracketed paste waits [`PASTE_PAUSE`] first, as a person's next key
    /// would; what one write carries behind an end marker is still written
    /// with it.
    pub fn type_bytes(&self, bytes: &[u8]) {
        if self.pasted.swap(false, Ordering::SeqCst) {
            thread::sleep(PASTE_PAUSE);
        }
        self.write_raw(bytes);
        if bytes.windows(6).any(|window| window == b"\x1b[201~") {
            self.pasted.store(true, Ordering::SeqCst);
        }
    }

    /// Writes `bytes` on the terminal **unpaced**: no [`PASTE_PAUSE`] before
    /// it, whatever was written last, and none armed after it, whatever it
    /// carries -- a terminal writing a paste as fast as the reader takes it,
    /// for a test about what the TUI does with input inside a paste's
    /// quarantine. Bounded as `type_bytes` is: [`WAIT`] for the terminal to
    /// take each part of it.
    pub fn write_raw(&self, bytes: &[u8]) {
        self.write_raw_measured(bytes, &mut None);
    }

    /// [`Self::write_raw`], and the longest the terminal can have gone
    /// without a byte from this writer: from the start of one write attempt
    /// to the return of the next, `previous` carrying the last attempt's start
    /// from one call to the next. Every attempt finds the input queue holding
    /// something -- one that took bytes has just put them there, one that
    /// would block found it full -- so it was empty, if ever, only between two
    /// attempts, and never for longer than this.
    pub fn write_raw_measured(&self, bytes: &[u8], previous: &mut Option<Instant>) -> Duration {
        self.write_raw_traced(bytes, previous).longest
    }

    /// [`Self::write_raw_measured`], and where its longest gap fell: at this
    /// call's first attempt -- a gap that spans the end of the last call, and
    /// whatever its caller did between the two -- or at a later one, behind
    /// a full queue's [`IDLE_POLL`] sleep ([`sleep_on_time`]), with how long
    /// that sleep took.
    pub fn write_raw_traced(&self, bytes: &[u8], previous: &mut Option<Instant>) -> Written {
        let deadline = Instant::now() + WAIT;
        let mut longest = Duration::ZERO;
        let mut traced = Written::default();
        let mut slept = Duration::ZERO;
        let mut rest = bytes;
        while !rest.is_empty() {
            let started = Instant::now();
            let wrote = (&*self.master).write(rest);
            let returned = started.elapsed();
            traced.attempts += 1;
            if let Some(before) = previous.replace(started) {
                let gap = before.elapsed();
                if gap > longest {
                    traced.at = traced.attempts;
                    traced.slept = slept;
                    traced.wrote = returned;
                }
                longest = longest.max(gap);
            }
            match wrote {
                Ok(0) => panic!("the terminal accepted nothing"),
                Ok(written) => rest = &rest[written..],
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < deadline,
                        "the terminal never accepted input; terminal so far:\n{}",
                        self.text()
                    );
                    let polled = Instant::now();
                    sleep_on_time(IDLE_POLL);
                    slept = polled.elapsed();
                }
                Err(err) => panic!("write to the terminal: {err}"),
            }
        }
        traced.longest = longest;
        traced
    }

    /// Types a line and presses Return. Return is a carriage return on a
    /// terminal; the line discipline is what turns it into a newline.
    pub fn type_line(&self, line: &str) {
        self.type_bytes(line.as_bytes());
        self.type_bytes(b"\r");
    }

    /// Waits until the terminal has received `needle`, and returns everything
    /// received so far.
    pub fn wait_for(&self, needle: &str) -> String {
        self.wait_until(&format!("{needle:?} on the terminal"), |text| {
            text.contains(needle)
        })
    }

    /// Waits for `needle`, the TUI's answer, and then for the turn that wrote
    /// it to end on the screen. An answer shows while it is being written, and
    /// a key typed under a turn that still runs is another key: a prompt is
    /// a steer, and Ctrl-D leaves nothing.
    pub fn wait_for_answer(&self, needle: &str) -> String {
        self.wait_until(&format!("{needle:?} and the end of its turn"), |text| {
            text.contains(needle)
                && text
                    .rsplit_once("\u{1b}]7501;state=")
                    .is_some_and(|(_, last)| !last.starts_with("working"))
        })
    }

    /// Waits until `needle` has been received `count` times.
    pub fn wait_for_count(&self, needle: &str, count: usize) -> String {
        self.wait_until(&format!("{count} x {needle:?} on the terminal"), |text| {
            text.matches(needle).count() >= count
        })
    }

    pub fn wait_until(&self, what: &str, ready: impl Fn(&str) -> bool) -> String {
        let deadline = Instant::now() + WAIT;
        loop {
            let text = self.text();
            if ready(&text) {
                return text;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; terminal so far:\n{text}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Leaves with Ctrl-D once no turn runs, under which that key does nothing:
    /// an answer is on the screen before its turn has ended.
    pub fn leave(&mut self) -> ExitStatus {
        self.wait_until("the turn to end", |text| {
            !text
                .rsplit_once("\u{1b}]7501;state=")
                .is_some_and(|(_, last)| last.starts_with("working"))
        });
        self.type_bytes(&[0x04]);
        self.wait_exit()
    }

    /// Waits for the process to exit and returns its status.
    pub fn wait_exit(&mut self) -> ExitStatus {
        if let Some(status) = self.exited {
            return status;
        }
        let deadline = Instant::now() + WAIT;
        loop {
            match self.child.try_wait().expect("poll the child") {
                Some(status) => {
                    self.exited = Some(status);
                    return status;
                }
                None => {
                    assert!(
                        Instant::now() < deadline,
                        "xfx did not exit; terminal so far:\n{}",
                        self.text()
                    );
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }

    /// Everything the terminal will **ever** receive, for assertions about what
    /// is *absent*.
    ///
    /// [`text`](Self::text) is a snapshot of a stream that is still being read,
    /// and an absence asserted against a snapshot is not an absence: a child
    /// that wrote the forbidden bytes an instant later passes it. Waiting for
    /// some other marker first does not fix that either -- the marker arrives
    /// when it arrives, and the bytes after it are exactly the ones in
    /// question.
    ///
    /// This is the same text with the race removed, and it can only be answered
    /// once the child has been **reaped**: with the writer gone, what is still
    /// in the pty is all there will ever be. So the reader thread is stopped
    /// and joined -- two readers on one non-blocking master would each take
    /// part of the remainder -- and then the master is drained until it would
    /// block, which with no writer left means empty.
    ///
    /// There is no EOF to drain to, and there cannot be: the harness holds a
    /// slave open for the pty's whole life on purpose (see [`Pty`]), so the
    /// master never reports one. `EAGAIN` after the writer is reaped is the
    /// same fact, and the only one this pty can offer.
    pub fn settled_text(&mut self) -> String {
        assert!(
            self.exited.is_some(),
            "settled_text before the child was reaped: a live writer has no last byte"
        );
        self.reading.store(false, Ordering::SeqCst);
        if let Some(reader) = self.reader.take() {
            reader.join().expect("join the pty reader");
        }
        let mut buffer = [0u8; 4096];
        let deadline = Instant::now() + WAIT;
        loop {
            assert!(
                Instant::now() < deadline,
                "the pty never ran dry after the child was reaped; terminal so far:\n{}",
                self.text()
            );
            match (&*self.master).read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => self
                    .output
                    .lock()
                    .expect("output lock")
                    .extend_from_slice(&buffer[..read]),
                // The writer is gone, so "nothing right now" is "nothing ever".
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) => panic!("read the pty master dry: {err}"),
            }
        }
        self.text()
    }

    /// Reads nothing more off the terminal, and closes nothing: what a frozen
    /// window, a stopped relay or a dead link is to the program on it. Keys
    /// still reach the child.
    pub fn stop_reading(&mut self) {
        self.reading.store(false, Ordering::SeqCst);
        if let Some(reader) = self.reader.take() {
            reader.join().expect("join the pty reader");
        }
    }

    /// Exits through `/quit` and requires a clean status.
    pub fn quit(&mut self) -> ExitStatus {
        self.type_line("/quit");
        self.wait_exit()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.exited.is_none() {
            let _ = self.child.kill();
            // Read while it dies: on macOS a process that leads its session is
            // not gone, killed or not, before the terminal took what it wrote,
            // and a case that stopped reading ([`Session::stop_reading`]) left
            // that here.
            let mut unread = [0u8; 4096];
            let deadline = Instant::now() + WAIT;
            while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < deadline {
                if !matches!((&*self.master).read(&mut unread), Ok(read) if read > 0) {
                    thread::sleep(IDLE_POLL);
                }
            }
        }
        self.reading.store(false, Ordering::SeqCst);
        if let Some(reader) = self.reader.take() {
            // The reader ends when the last slave descriptor closes, which the
            // child's exit guarantees.
            let _ = reader.join();
        }
    }
}

// ---------------------------------------------------------------------------
// what the terminal looks like
// ---------------------------------------------------------------------------

/// Every terminal fact a shell must not silently change.
///
/// Compared field by field as an exact tuple. An earlier version OR-ed the
/// input and output flags into one integer before comparing, which was wrong in
/// the direction that matters: the two words have overlapping bit values, so a
/// bit gained in one and lost in the other cancels out and a changed terminal
/// compares equal. There is no reason to fold them at all.
///
/// `VMIN` and `VTIME` are in here because they are precisely what raw mode
/// rewrites -- a shell can leave `ICANON` looking untouched and still have left
/// the read behaviour changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalState {
    pub input: InputModes,
    pub output: OutputModes,
    pub control: ControlModes,
    pub local: LocalModes,
    pub min: u8,
    pub time: u8,
    pub size: (u16, u16),
}

/// The terminal's state, when the kernel still allows the question to be asked.
pub fn try_modes(pty: &Pty) -> Option<TerminalState> {
    let state = pty.try_termios().ok()?;
    let size = pty.try_winsize().ok()?;
    Some(TerminalState {
        input: state.input_modes,
        output: state.output_modes,
        control: state.control_modes,
        local: state.local_modes,
        min: state.special_codes[SpecialCodeIndex::VMIN],
        time: state.special_codes[SpecialCodeIndex::VTIME],
        size: (size.ws_row, size.ws_col),
    })
}

/// The terminal's state, for a terminal that is still one.
pub fn modes(pty: &Pty) -> TerminalState {
    try_modes(pty).expect("the pty is still a terminal")
}

impl Session {
    /// The child's process id, for a test that has to signal it rather than
    /// type at it.
    pub fn pid(&self) -> Pid {
        Pid::from_raw(self.child.id() as i32).expect("the child has a pid")
    }

    /// Sends `signal` to the child, exactly as an operator or a supervisor
    /// would.
    pub fn signal(&self, signal: Signal) {
        rustix::process::kill_process(self.pid(), signal).expect("signal the child");
    }

    /// What the child is doing, answered from this session's own record of the
    /// status once there is one.
    ///
    /// `wait_exit` and `Drop` collect the child, and a collected child is one
    /// the kernel will not answer questions about any more: `waitid` fails with
    /// `ECHILD`, because there is no longer a process or a zombie to describe.
    /// The recorded `ExitStatus` is then the only truthful answer, so it is
    /// consulted first. While the child is still uncollected the kernel is
    /// asked instead, without consuming anything -- see `wait_state`.
    pub fn state(&self) -> Wait {
        match self.exited {
            Some(status) => collected_state(status),
            None => wait_state(self.pid()),
        }
    }

    /// Waits until `ready` describes the child, so a test can assert on a
    /// process that is *stopped* -- which `Child::try_wait` cannot report,
    /// because it does not pass `WUNTRACED`.
    pub fn wait_state(&self, what: &str, ready: impl Fn(&Wait) -> bool) -> Wait {
        let deadline = Instant::now() + WAIT;
        loop {
            let state = self.state();
            if ready(&state) {
                return state;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; child is {state:?}; terminal so far:\n{}",
                self.text()
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Sends `signal`, which is to stop the child, and waits until the stop has
    /// **finished** -- the only state a `SIGCONT` may be sent from.
    ///
    /// On macOS a stop `waitid` reports and a stop that has finished are two
    /// moments, and a `SIGCONT` sent between them is lost for good. Sent the
    /// instant `waitid` reported the stop, it hung the child in 2 of about 4,560
    /// stop/continue cycles run inside the full suite under load: `waitid`
    /// said the child was running again, the thread that took the stop never
    /// came back out of its handler's `raise(SIGSTOP)` (`sample`: parked at a
    /// `_sigtramp` frame it never entered), and neither a second `SIGCONT` nor
    /// a fresh `SIGSTOP` and `SIGCONT` revived it. Waiting for no thread of the
    /// child to be running as well (`proc_taskinfo`'s `pti_numrunning`) still
    /// hung 1 in 3,600.
    ///
    /// What closes it is the parent's `SIGCHLD` for the stop (`CLD_STOPPED`,
    /// this child's pid), which comes after the stop has taken hold: waiting
    /// for it, nothing hung in 10,800 cycles. But `SIGCHLD` is not queued, so
    /// another child's notice landing before this one is delivered takes its
    /// place -- eight stops of those 10,800 waited out the whole [`WAIT`] for a
    /// notice that never came. So a reported stop whose notice has not come in
    /// [`NOTICE_GRACE`] is taken as finished anyway: in a second run of 10,800
    /// cycles ten stops took that path and none of them hung. Elsewhere the
    /// report is the stop.
    pub fn stop_with(&self, signal: Signal, what: &str) -> Wait {
        let since = stops::mark();
        self.signal(signal);
        let stopped = self.wait_state(what, |state| matches!(state, Wait::Stopped(_)));
        let reported = Instant::now();
        while !stops::finished_since(since, self.pid()) && reported.elapsed() < NOTICE_GRACE {
            thread::sleep(IDLE_POLL);
        }
        stopped
    }
}

/// How long a reported stop waits for its `SIGCHLD` before it is taken as
/// finished anyway ([`Session::stop_with`]).
///
/// Long enough that what it outlasts is a notice another child's replaced
/// rather than a stop still under way: the hang it guards against needs a
/// continue within microseconds of the report.
pub const NOTICE_GRACE: Duration = Duration::from_secs(1);

/// The `SIGCHLD`s this process has been sent, for [`Session::stop_with`].
#[cfg(target_os = "macos")]
mod stops {
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::Once;

    use rustix::process::Pid;

    /// How many notices are kept: more than any test sends between the mark
    /// and the wait, by orders of magnitude.
    const KEPT: usize = 1024;

    /// The child and the code of each notice, `pid << 32 | code`.
    static NOTICE: [AtomicU64; KEPT] = [const { AtomicU64::new(0) }; KEPT];
    /// The ordinal each slot holds, plus one, written after the notice: a slot
    /// whose ordinal is not the one being read is a notice not yet written, or
    /// one from a lap ago.
    static ORDINAL: [AtomicUsize; KEPT] = [const { AtomicUsize::new(0) }; KEPT];
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    static INSTALL: Once = Once::new();

    /// Atomics only, so it is async-signal-safe.
    extern "C" fn record(_: libc::c_int, info: *mut libc::siginfo_t, _: *mut libc::c_void) {
        // SAFETY: an `SA_SIGINFO` handler is handed a valid `siginfo_t`.
        let (pid, code) = unsafe { ((*info).si_pid, (*info).si_code) };
        let ordinal = NEXT.fetch_add(1, Ordering::SeqCst);
        let slot = ordinal % KEPT;
        NOTICE[slot].store(
            (u64::from(pid as u32) << 32) | u64::from(code as u32),
            Ordering::SeqCst,
        );
        ORDINAL[slot].store(ordinal + 1, Ordering::SeqCst);
    }

    /// Where the notices stand, with the handler installed first.
    ///
    /// `SA_RESTART`, so a call another test's thread is blocked in resumes
    /// rather than failing with `EINTR`; and no `SA_NOCLDSTOP`, because the
    /// stop notice is the point.
    pub(super) fn mark() -> usize {
        INSTALL.call_once(|| {
            // SAFETY: `action` is a zeroed `sigaction` owned here, given a
            // valid handler, an empty mask and flags this platform defines.
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = record as *const () as usize;
                libc::sigemptyset(&mut action.sa_mask);
                action.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
                assert_eq!(
                    libc::sigaction(libc::SIGCHLD, &action, std::ptr::null_mut()),
                    0,
                    "install the SIGCHLD recorder: {}",
                    std::io::Error::last_os_error()
                );
            }
        });
        NEXT.load(Ordering::SeqCst)
    }

    /// Whether `pid`'s stop notice has arrived since `since`.
    pub(super) fn finished_since(since: usize, pid: Pid) -> bool {
        let wanted = (u64::from(pid.as_raw_nonzero().get() as u32) << 32)
            | u64::from(libc::CLD_STOPPED as u32);
        (since..NEXT.load(Ordering::SeqCst)).any(|ordinal| {
            let slot = ordinal % KEPT;
            ORDINAL[slot].load(Ordering::SeqCst) == ordinal + 1
                && NOTICE[slot].load(Ordering::SeqCst) == wanted
        })
    }
}

/// Elsewhere the stop `waitid` reports is the stop.
#[cfg(not(target_os = "macos"))]
mod stops {
    use rustix::process::Pid;

    pub(super) fn mark() -> usize {
        0
    }

    pub(super) fn finished_since(_since: usize, _pid: Pid) -> bool {
        true
    }
}

/// What a child is doing, including the three states `Child::try_wait` hides.
///
/// `Continued` is a state of its own rather than a flavour of `Running`. A
/// child that was stopped and resumed is *running again*, which is a different
/// claim from "was never interrupted", and a test that resumes a job asserts on
/// exactly that difference; folding the two together would let
/// "the resume never happened" pass as "the child is fine".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wait {
    /// Running, with nothing to report since the last reading.
    Running,
    /// Resumed by `SIGCONT` since it was last stopped, and running now.
    Continued,
    /// Stopped by the given signal, and still stopped.
    Stopped(i32),
    /// Exited with the given status code.
    Exited(i32),
    /// Killed by the given signal.
    Signalled(i32),
}

/// What the child `pid` is doing, **without consuming the answer**.
///
/// `waitid` with `NOWAIT`, not `waitpid`, and the difference is the whole
/// correctness of this function:
///
/// * `waitpid` *consumes* the event it reports. Asked twice about one stopped
///   child it answers "stopped" once and "nothing to report" afterwards, so a
///   second reading of a child that is still stopped came back as `Running` --
///   a lie, and precisely the lie a test that asserts on a stopped process
///   exists to catch.
/// * `waitpid` also *reaps* a child whose status is terminal, which steals the
///   status `Session::wait_exit` and `Session::drop` collect through
///   `Child::try_wait`. `std` would then fail with `ECHILD` on a child this
///   harness had already buried behind its back.
///
/// With `NOWAIT` the kernel keeps both the notification and the zombie, so
/// every reading is repeatable and `std` still owns the burial. Nothing else
/// here can consume a stop or a resume either: `Child::try_wait` passes
/// `WNOHANG` alone -- neither `WUNTRACED` nor `WCONTINUED` -- so it can only
/// ever collect a child that has terminated.
///
/// Every error is a panic rather than a state. An earlier version answered
/// `Running` for any `Err`, which turned "this pid is not mine" into "your
/// child is fine" and left the caller to blame the resulting timeout on the
/// child. A harness may fail, but it may not lie.
pub fn wait_state(pid: Pid) -> Wait {
    let reported = match waitid(
        WaitId::Pid(pid),
        WaitIdOptions::NOHANG
            | WaitIdOptions::EXITED
            | WaitIdOptions::STOPPED
            | WaitIdOptions::CONTINUED
            | WaitIdOptions::NOWAIT,
    ) {
        Ok(reported) => reported,
        Err(rustix::io::Errno::CHILD) => panic!(
            "{pid:?} is not a child of this process, or has already been collected; \
             a collected child is only knowable through the `Session` that kept its status"
        ),
        Err(err) => panic!("waitid on {pid:?}: {err}"),
    };
    // Nothing reported means the kernel has nothing to say about a child it
    // still has: it is running. Neither a stopped child nor a zombie can hide
    // here, because `NOWAIT` leaves both of their reports standing.
    let Some(reported) = reported else {
        return Wait::Running;
    };
    if let Some(signal) = reported.stopping_signal() {
        Wait::Stopped(signal)
    } else if let Some(signal) = reported.terminating_signal() {
        Wait::Signalled(signal)
    } else if let Some(code) = reported.exit_status() {
        Wait::Exited(code)
    } else if reported.continued() {
        Wait::Continued
    } else {
        panic!(
            "waitid reported a child state this harness does not model: si_code {}",
            reported.raw_code()
        )
    }
}

/// The `Wait` an already-collected `ExitStatus` describes.
fn collected_state(status: ExitStatus) -> Wait {
    if let Some(signal) = status.signal() {
        Wait::Signalled(signal)
    } else if let Some(code) = status.code() {
        Wait::Exited(code)
    } else {
        panic!("a collected child neither exited nor was signalled: {status:?}")
    }
}

impl Pty {
    /// Fixes the terminal's dimensions before a child is spawned, so a layout
    /// assertion is about geometry rather than about whatever window the
    /// developer happened to have open.
    pub fn resize(&self, rows: u16, cols: u16) {
        let size = Winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let slave = self.slave.as_ref().expect("the harness retains a slave");
        rustix::termios::tcsetwinsize(slave.as_fd(), size).expect("set the pty size");
    }
}

/// What one [`Session::write_raw_traced`] call came to: the longest the
/// terminal can have gone without a byte from this writer (as
/// [`Session::write_raw_measured`] says it), the attempt it fell at (1 is
/// the call's first: the gap since the last call; 0, no gap measured), the
/// [`IDLE_POLL`] sleep right before that attempt, if a full queue made one,
/// how long that attempt's own `write` took to return, and how many attempts
/// the call made. What the gap holds besides the sleep and that write is the
/// attempt before it -- its `write` -- and whatever held this thread off a
/// CPU in between.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Written {
    pub longest: Duration,
    pub at: usize,
    pub slept: Duration,
    pub wrote: Duration,
    pub attempts: usize,
}
