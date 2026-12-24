//! One line a person types on the terminal to decide something: the answer to
//! a question of the line shell, `xfx ask` or `xfx goal`.
//!
//! **Only a line typed after the question showed decides**, as upstream has it
//! (`src/core/cli/decision_line.zig`, `vercel-labs/fx@v0.0.21`). What waits when
//! a question is about to show was meant for something else, so it is dropped:
//! what the kernel holds, a line nobody has ended yet, and what xfx's own
//! buffer holds.
//!
//! A paste can be on its way while the question shows, and pause there for any
//! length of time, so no clock tells its rest from an answer. The terminal is
//! asked to mark where a paste starts and ends for as long as a turn runs
//! ([`mark_pastes`]), and from the first mark to the last nothing decides. From
//! a terminal that marks none, a yes with more already behind it is a paste's
//! ([`followed`]).

use std::io;

#[cfg(unix)]
pub(crate) use on_unix::{ask, followed, leave_paste_marks_for_good, mark_pastes, submitted};

/// What a paste starts and ends with, from a terminal asked to mark it.
#[cfg(unix)]
const PASTE_START: &str = "\x1b[200~";
#[cfg(unix)]
const PASTE_END: &str = "\x1b[201~";

/// Said when a question's answer is no because a paste was arriving
/// (`tainted_notice`, `decision_line.zig`).
#[cfg(unix)]
const PASTED: &str = "Input from a paste was still arriving, so this counts as no.\n";

/// Where pastes start and end in what xfx reads from its terminal, in order,
/// over every read: a paste one read starts is the same paste in the next.
#[cfg(unix)]
struct Pastes {
    /// A paste has started and not ended.
    open: bool,
    /// The open paste's start was dropped for a question, so its rest is
    /// nobody's line.
    cut: bool,
    /// What may be the start of a mark, so far.
    mark: Vec<u8>,
}

#[cfg(unix)]
impl Pastes {
    const fn new() -> Self {
        Self {
            open: false,
            cut: false,
            mark: Vec::new(),
        }
    }

    /// Reads `bytes`; whether any of them was a paste's, or one of its marks.
    fn read(&mut self, bytes: &[u8]) -> bool {
        let mut pasted = self.open;
        for &byte in bytes {
            if byte == 0x1b {
                self.mark.clear();
            } else if self.mark.is_empty() {
                continue;
            }
            self.mark.push(byte);
            let mark = self.mark.as_slice();
            if mark == PASTE_START.as_bytes() || mark == PASTE_END.as_bytes() {
                self.open = mark == PASTE_START.as_bytes();
                self.cut &= self.open;
                pasted = true;
                self.mark.clear();
            } else if !PASTE_START.as_bytes().starts_with(mark)
                && !PASTE_END.as_bytes().starts_with(mark)
            {
                self.mark.clear();
            }
        }
        pasted
    }

    /// A line for the shell's prompt, read here as every line is: without the
    /// marks, and without what is left of a paste a question dropped the start
    /// of. `None` when it is not UTF-8.
    fn submitted(&mut self, line: &[u8]) -> Option<String> {
        let cut = self.cut;
        self.read(line);
        let line = std::str::from_utf8(line).ok()?;
        let line = match line.split_once(PASTE_END) {
            Some((_, after)) if cut => after,
            None if cut => "",
            _ => line,
        };
        Some(line.replace(PASTE_START, "").replace(PASTE_END, ""))
    }
}

/// Where there is no terminal to set, a line is read as it comes.
#[cfg(not(unix))]
pub(crate) fn ask(question: &str) -> io::Result<Option<String>> {
    use io::Write;
    let mut stderr = io::stderr();
    stderr.write_all(question.as_bytes())?;
    stderr.flush()?;
    let mut line = String::new();
    match io::stdin().read_line(&mut line)? {
        0 => Err(closed()),
        _ => Ok(Some(line)),
    }
}

#[cfg(not(unix))]
pub(crate) fn followed() -> bool {
    false
}

#[cfg(not(unix))]
pub(crate) fn mark_pastes() {}

#[cfg(not(unix))]
pub(crate) fn leave_paste_marks_for_good() {}

#[cfg(not(unix))]
pub(crate) fn submitted(line: Vec<u8>) -> Option<String> {
    String::from_utf8(line).ok()
}

/// Zero bytes means the terminal went away mid-question. That is "no answer"
/// and not an empty one, which would ask for ever on a closed stdin.
fn closed() -> io::Error {
    io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "the terminal closed before answering",
    )
}

#[cfg(unix)]
mod on_unix {
    use std::io::{self, BufRead, IsTerminal, StdinLock, Write};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, MutexGuard, PoisonError};
    use std::time::{Duration, Instant};

    use rustix::termios::{LocalModes, OptionalActions, SpecialCodeIndex, Termios};

    use super::{closed, Pastes, PASTED};

    /// What asks the terminal to mark pastes, and what asks it to stop.
    const MARK_PASTES: &str = "\x1b[?2004h";
    const LEAVE_PASTES: &str = "\x1b[?2004l";

    /// The most one drop reads (`drop_max_bytes`): input that never stops
    /// cannot hold a question, which then counts as no.
    const MAX_DROPPED: usize = 64 * 1024;

    /// The one standard input's.
    static PASTES: Mutex<Pastes> = Mutex::new(Pastes::new());

    /// The one terminal's.
    static MARKS: Marks = Marks::new();

    /// Held while the terminal is asked to mark or to stop, so that a second
    /// Ctrl-C, which ends xfx from a thread of its own, never comes between a
    /// look at [`MARKS`] and the write that follows it. A signal's handler may
    /// take no lock and goes without.
    static TERMINAL: Mutex<()> = Mutex::new(());

    fn terminal() -> MutexGuard<'static, ()> {
        TERMINAL.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the terminal marks pastes for xfx.
    pub(super) struct Marks {
        /// It is to: a question asks for it again.
        on: AtomicBool,
        /// It was asked to, and what asks it to stop is not written yet. A
        /// signal that ends the process between the turn's look at `on` and
        /// its write would leave the terminal marking pastes for the shell
        /// after xfx. Said twice it does nothing.
        owed: AtomicBool,
    }

    impl Marks {
        pub(super) const fn new() -> Self {
            Self {
                on: AtomicBool::new(false),
                owed: AtomicBool::new(false),
            }
        }

        pub(super) fn begin(&self) {
            self.owed.store(true, Ordering::Release);
            self.on.store(true, Ordering::Release);
        }

        /// `write`s what asks the terminal to stop, unless that is written. Safe
        /// in a signal's handler when `write` is.
        pub(super) fn end(&self, write: impl FnOnce()) {
            self.on.store(false, Ordering::Release);
            if self.owed.load(Ordering::Acquire) {
                write();
                self.owed.store(false, Ordering::Release);
            }
        }
    }

    fn pastes() -> MutexGuard<'static, Pastes> {
        PASTES.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Asks `question` on standard error and reads the line typed after it, or
    /// `None` when the answer is no because it came from a paste, which the
    /// terminal then says.
    pub(crate) fn ask(question: &str) -> io::Result<Option<String>> {
        let mut input = io::stdin().lock();
        let mut stderr = io::stderr();
        let before = drop_waiting(&mut input);
        {
            let _held = terminal();
            if MARKS.on.load(Ordering::Acquire) {
                // Again, for a shell that took the mode back while xfx was
                // stopped.
                stderr.write_all(MARK_PASTES.as_bytes())?;
            }
        }
        stderr.write_all(question.as_bytes())?;
        stderr.flush()?;
        if before.pasted {
            write!(stderr, "\n{PASTED}")?;
            return Ok(None);
        }
        let mut line = Vec::new();
        if input.read_until(b'\n', &mut line)? == 0 {
            return Err(closed());
        }
        let pasted = pastes().read(&line);
        if pasted {
            drop_waiting(&mut input);
            stderr.write_all(PASTED.as_bytes())?;
            return Ok(None);
        }
        Ok(Some(String::from_utf8_lossy(&line).into_owned()))
    }

    /// Whether more text was already behind the line [`ask`] read, which makes
    /// it a paste's from a terminal that marks none: a person's next key is far
    /// behind their Enter. Drops it and says so. Asked of a yes alone, so that
    /// what was typed after a no is kept.
    pub(crate) fn followed() -> bool {
        let followed = drop_waiting(&mut io::stdin().lock()).text;
        if followed {
            let _ = io::stderr().write_all(PASTED.as_bytes());
        }
        followed
    }

    /// `line`, read at the shell's own prompt ([`Pastes::submitted`]).
    pub(crate) fn submitted(line: Vec<u8>) -> Option<String> {
        pastes().submitted(&line)
    }

    /// What one drop found.
    struct Dropped {
        /// There was more than the ends of lines, which one Enter can send two
        /// of.
        text: bool,
        /// Some of it was a paste's whose rest may still come.
        pasted: bool,
    }

    /// The terminal's own modes, put back when dropped.
    struct Restore(Termios);

    impl Drop for Restore {
        fn drop(&mut self) {
            let _ =
                rustix::termios::tcsetattr(rustix::stdio::stdin(), OptionalActions::Now, &self.0);
        }
    }

    /// Reads and forgets all that waits, never waiting for more
    /// (`dropWaiting`). Line editing is off meanwhile, so that a line nobody
    /// ended is read too. A terminal that cannot be set is one whose waiting
    /// input nobody can tell from an answer: that counts as a paste.
    fn drop_waiting(input: &mut StdinLock<'_>) -> Dropped {
        let mut dropped = Dropped {
            text: false,
            pasted: true,
        };
        let Ok(own) = rustix::termios::tcgetattr(rustix::stdio::stdin()) else {
            return dropped;
        };
        let mut reading = own.clone();
        reading
            .local_modes
            .remove(LocalModes::ICANON | LocalModes::ECHO);
        reading.special_codes[SpecialCodeIndex::VMIN] = 0;
        reading.special_codes[SpecialCodeIndex::VTIME] = 0;
        let _restore = Restore(own);
        if rustix::termios::tcsetattr(rustix::stdio::stdin(), OptionalActions::Now, &reading)
            .is_err()
        {
            return dropped;
        }
        let mut pastes = pastes();
        dropped.pasted = pastes.open;
        let mut read = 0;
        loop {
            let count = match input.fill_buf() {
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Ok([]) | Err(_) => break,
                Ok(bytes) => {
                    dropped.pasted |= pastes.read(bytes);
                    dropped.text |= bytes.iter().any(|byte| !matches!(byte, b'\r' | b'\n'));
                    bytes.len()
                }
            };
            input.consume(count);
            read += count;
            if read >= MAX_DROPPED {
                dropped.pasted = true;
                break;
            }
        }
        pastes.cut |= pastes.open;
        dropped
    }

    /// Asks the terminal to mark pastes until the value is dropped, when there
    /// is one to ask a question on. A signal that ends xfx leaves it as it was
    /// too.
    pub(crate) fn mark_pastes() -> Option<PasteMarks> {
        if !(io::stdin().is_terminal() && io::stderr().is_terminal()) {
            return None;
        }
        let owned = ENDING.map(|signal| own(signal).then_some(signal));
        let _held = terminal();
        MARKS.begin();
        let _ = io::stderr().write_all(MARK_PASTES.as_bytes());
        Some(PasteMarks { owned })
    }

    /// The terminal marks pastes while this is held.
    pub(crate) struct PasteMarks {
        /// The signals whose default this replaced.
        owned: [Option<libc::c_int>; ENDING.len()],
    }

    impl Drop for PasteMarks {
        fn drop(&mut self) {
            let held = terminal();
            leave_paste_marks();
            drop(held);
            for signal in self.owned.iter().flatten() {
                // SAFETY: the default disposition, which is what was there.
                unsafe { libc::signal(*signal, libc::SIG_DFL) };
            }
        }
    }

    /// [`leave_paste_marks`], for an exit no drop sees. The terminal is never let
    /// go of: a turn that begins meanwhile waits for the process to end, and
    /// does not ask it to mark again.
    pub(crate) fn leave_paste_marks_for_good() {
        std::mem::forget(terminal());
        leave_paste_marks();
    }

    /// Asks the terminal to stop, if it was asked. The caller holds it.
    fn leave_paste_marks() {
        MARKS.end(|| {
            // A Ctrl-C makes the system throw away what the terminal has not
            // read, and nothing tells that from its having read it. So it is
            // said again once the first is gone: one key cannot take both.
            for _ in 0..2 {
                let _ = io::stderr().write_all(LEAVE_PASTES.as_bytes());
                until_gone();
            }
        });
    }

    /// Waits until nothing that was written waits for the terminal, for a moment
    /// at most. Linux's holds nothing back and says 0 at once.
    fn until_gone() {
        let until = Instant::now() + Duration::from_millis(200);
        loop {
            let mut unread: libc::c_int = 0;
            // SAFETY: `TIOCOUTQ` writes one `int` to the address it is given.
            let asked = unsafe { libc::ioctl(libc::STDERR_FILENO, libc::TIOCOUTQ, &mut unread) };
            if asked != 0 || unread <= 0 || Instant::now() >= until {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// The signals that end xfx with no turn of its own code. Ctrl-C is the
    /// caller's.
    const ENDING: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT];

    /// Puts [`leave_and_end`] on `signal`, unless something else is there: an
    /// ignore of `nohup`'s stays.
    fn own(signal: libc::c_int) -> bool {
        // SAFETY: `sigaction` reads and writes the two structures it is given,
        // and the handler does only what is safe in one.
        unsafe {
            let mut current: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(signal, std::ptr::null(), &mut current) != 0
                || current.sa_sigaction != libc::SIG_DFL
            {
                return false;
            }
            let mut ours: libc::sigaction = std::mem::zeroed();
            ours.sa_sigaction = leave_and_end as extern "C" fn(libc::c_int) as usize;
            // The default comes back before the handler runs, for its `raise`.
            ours.sa_flags = libc::SA_RESETHAND;
            libc::sigemptyset(&mut ours.sa_mask);
            libc::sigaction(signal, &ours, std::ptr::null_mut()) == 0
        }
    }

    extern "C" fn leave_and_end(signal: libc::c_int) {
        MARKS.end(|| {
            // SAFETY: `write` and `raise` are async-signal-safe.
            unsafe {
                libc::write(
                    libc::STDERR_FILENO,
                    LEAVE_PASTES.as_ptr().cast(),
                    LEAVE_PASTES.len(),
                );
            }
        });
        // SAFETY: as above.
        unsafe { libc::raise(signal) };
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn an_exit_between_a_turns_look_and_its_write_still_leaves_no_paste_marked() {
        use std::cell::Cell;
        let written = Cell::new(0);
        let write = || written.set(written.get() + 1);
        let marks = on_unix::Marks::new();
        marks.end(write);
        assert_eq!(written.get(), 0, "never asked to mark any");
        marks.begin();
        // The turn is about to write when the exit comes, which writes first.
        marks.end(|| {
            marks.end(write);
            assert_eq!(
                written.get(),
                1,
                "the exit left it to a write that never came"
            );
            write();
        });
        marks.end(write);
        assert_eq!(written.get(), 2, "it was written, so nothing is owed");
    }

    #[test]
    fn a_paste_is_open_from_its_start_mark_to_its_end_over_every_read() {
        let mut pastes = Pastes::new();
        assert!(!pastes.read(b"y\n"));
        // An arrow key is no mark, and half a mark is none yet.
        assert!(!pastes.read(b"\x1b[A\x1b[20"));
        assert!(pastes.read(b"0~first\n"));
        assert!(pastes.read(b"y\n"), "its later lines are its own");
        assert!(pastes.read(b"\x1b\x1b[201~"));
        assert!(!pastes.read(b"y\n"));
    }

    #[test]
    fn a_prompt_line_has_no_mark_and_nothing_of_a_paste_cut_by_a_question() {
        let mut pastes = Pastes::new();
        let mut line = |bytes: &str| pastes.submitted(bytes.as_bytes()).expect("text");
        assert_eq!(line("say \x1b[200~two\x1b[201~ words\n"), "say two words\n");
        assert_eq!(line("\x1b[200~one\n"), "one\n");
        assert_eq!(line("two\x1b[201~\n"), "two\n");
        pastes.read(b"\x1b[200~dropped");
        pastes.cut = true;
        let mut line = |bytes: &str| pastes.submitted(bytes.as_bytes()).expect("text");
        assert_eq!(line("rest\n"), "");
        assert_eq!(line("end\x1b[201~next\n"), "next\n");
        assert_eq!(line("typed\n"), "typed\n");
        assert_eq!(pastes.submitted(b"\xff\n"), None);
    }
}
