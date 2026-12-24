//! What a panic leaves behind: one private record of it,
//! `~/.xfx/diagnostics/last-crash.jsonl`, for a person to attach to a report,
//! and one line on the screen that names it. The file and the line are fx's
//! (`src/core/app/crash_panic.zig`, `vercel-labs/fx` v0.0.21).
//!
//! The standard library's own report is printed before anything here runs, so
//! nothing that goes wrong here hides a panic. The TUI's hook gives the
//! terminal back before that (`crate::tui`'s `panic`).
//!
//! **Nothing of the session is in it.** A panic's message can quote a prompt,
//! a command's output, a path or a value from the environment, and no mask
//! finds a prompt, so only words that are the program's own are kept
//! ([`message`]). The source location stands for the rest.

use std::any::Any;
use std::backtrace::Backtrace;
use std::io::{self, Write as _};
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use crate::config::{Environment, PROFILE_DIR_NAME};
use crate::profile_home;
use crate::provider::profile::replace_private_file;
use crate::trace::{clipped, generated_stamp, mask_secrets, one_line};

/// The longest a crash waits for its record. A disk that does not answer
/// costs this and no more. A debug build looks the names of its stack up in all
/// of its debug information, which alone can take a loaded machine longer.
const DEADLINE: Duration = Duration::from_secs(if cfg!(debug_assertions) { 30 } else { 3 });

/// The most of a message, of a name and of a stack that is kept.
const MAX_MESSAGE: usize = 512;
const MAX_NAME: usize = 200;
const MAX_FRAMES: usize = 64;

/// Where the record goes: read when the hook is installed, so a panic reads
/// no environment.
static PROFILE: OnceLock<PathBuf> = OnceLock::new();

/// Set by the first panic. A later one is most often its consequence, and one
/// raised by the work here must not start it again.
static TAKEN: AtomicBool = AtomicBool::new(false);

/// The line about the record, until it is said.
static UNSAID: Mutex<Option<String>> = Mutex::new(None);

/// Has every panic of this process report itself as it always did, and the
/// first one leave a record.
pub fn install() {
    if let Some(home) = Environment::from_process().home() {
        let _ = PROFILE.set(home.join(PROFILE_DIR_NAME));
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // First, and in bounded time: what the previous hook writes to can
        // take nothing more, and then it never comes back.
        let recorded = record(info);
        previous(info);
        if recorded {
            say();
        }
    }));
}

/// Records `info` if it is the first panic, and answers whether it was. The
/// line about it is [`say`]'s to print, once the terminal is the person's.
pub(crate) fn record(info: &PanicHookInfo<'_>) -> bool {
    if TAKEN.swap(true, Ordering::AcqRel) {
        return false;
    }
    let crash = Crash {
        thread: std::thread::current().name().map(str::to_string),
        message: message(info.payload()),
        location: info
            .location()
            .map(|at| format!("{}:{}:{}", source(at.file()), at.line(), at.column())),
        stack: Backtrace::force_capture(),
    };
    let saved = match PROFILE.get() {
        Some(profile) => within(DEADLINE, move || save(profile, &crash.line())),
        None => Err("there is no home directory".to_string()),
    };
    let line = match saved {
        Ok(path) => format!("crash report saved to {}", path.display()),
        Err(why) => format!("crash report not saved: {why}"),
    };
    *UNSAID.lock().unwrap_or_else(PoisonError::into_inner) = Some(one_line(&line));
    true
}

/// Prints the line about the record, once.
pub(crate) fn say() {
    let line = UNSAID.lock().unwrap_or_else(PoisonError::into_inner).take();
    if let Some(line) = line {
        let _ = writeln!(io::stderr(), "xfx: {line}");
    }
}

/// What `work` answers, unless it takes longer than `limit`. A write that
/// hangs cannot be stopped, so it is left to a thread of its own.
fn within<T: Send + 'static>(
    limit: Duration,
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (done, outcome) = mpsc::channel();
    std::thread::Builder::new()
        .name("xfx-crash".to_string())
        .spawn(move || done.send(work()))
        .map_err(|err| err.to_string())?;
    outcome
        .recv_timeout(limit)
        .unwrap_or_else(|_| Err("it took too long".to_string()))
}

/// Puts `line` in the place of the last record. A link, or anything but a
/// file, is refused rather than replaced: xfx did not make it.
fn save(profile: &Path, line: &str) -> Result<PathBuf, String> {
    let folder = profile.join("diagnostics");
    let path = folder.join("last-crash.jsonl");
    profile_home::ensure(profile, &folder).map_err(|err| err.to_string())?;
    if std::fs::symlink_metadata(&path).is_ok_and(|there| !there.is_file()) {
        return Err(format!("{} is not a regular file", path.display()));
    }
    replace_private_file(&folder, &path, line.as_bytes()).map_err(|err| err.to_string())?;
    Ok(path)
}

struct Crash {
    thread: Option<String>,
    message: String,
    location: Option<String>,
    stack: Backtrace,
}

impl Crash {
    /// The record: one line of JSON. Finding the names of the stack's
    /// functions is the slow part, so it happens here, off the panicking
    /// thread.
    fn line(&self) -> String {
        let build = crate::build_info();
        let now = crate::session::event::system_now_ms();
        let record = serde_json::json!({
            "type": "crash",
            "format_version": 1,
            "version": build.version(),
            "revision": build.revision(),
            "platform": format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
            "at": generated_stamp(now),
            "thread": self.thread,
            "message": self.message,
            "location": self.location,
            "backtrace": frames(&format!("{:#}", self.stack)),
        });
        format!("{record}\n")
    }
}

/// What stands for a message that is not kept.
const LEFT_OUT: &str = "left out: it was put together while xfx ran and may quote the session";

/// The standard library's messages about an index, a range and an error, as
/// far as they are its own words; `#` is a number. What follows can be the
/// text that was cut or the error itself.
const STANDARD: &[&str] = &[
    "index out of bounds: the len is # but the index is #",
    "range start index # out of range for slice of length #",
    "range end index # out of range for slice of length #",
    "slice index starts at # but ends at #",
    "start byte index # is out of bounds",
    "end byte index # is out of bounds",
    "start byte index # is not a char boundary",
    "end byte index # is not a char boundary",
    "called `Result::unwrap()` on an `Err` value",
];

/// A panic's message, when it is a literal of the program's or as far as it
/// is one of [`STANDARD`].
fn message(payload: &(dyn Any + Send)) -> String {
    let kept = if let Some(literal) = payload.downcast_ref::<&'static str>() {
        Some(*literal)
    } else {
        let text = payload.downcast_ref::<String>();
        text.and_then(|text| STANDARD.iter().find_map(|words| starting(text, words)))
    };
    clipped(&mask_secrets(kept.unwrap_or(LEFT_OUT)), MAX_MESSAGE).into_owned()
}

/// The start of `text` that is `words`, with a number for each `#`.
fn starting<'t>(text: &'t str, words: &str) -> Option<&'t str> {
    let mut rest = text;
    for (index, part) in words.split('#').enumerate() {
        if index > 0 {
            let number = rest.trim_start_matches(|c: char| c.is_ascii_digit());
            if number.len() == rest.len() {
                return None;
            }
            rest = number;
        }
        rest = rest.strip_prefix(part)?;
    }
    Some(&text[..text.len() - rest.len()])
}

/// A source file without the folders of the machine that built it: xfx's own
/// are relative already, and a dependency's is named from its package on.
fn source(file: &str) -> &str {
    if !Path::new(file).is_absolute() {
        return file;
    }
    ["/registry/src/", "/git/checkouts/", "/library/"]
        .iter()
        .find_map(|root| file.rsplit_once(root))
        .or_else(|| file.rsplit_once('/'))
        .map_or(file, |(_, inside)| inside)
}

/// The functions on a stack, the innermost first: each one's name, and how far
/// it is from [`install`]. The published build has no names in it, so there
/// the distance is all. `cargo rustc --release --bin xfx -- -C strip=none`,
/// at the same revision and toolchain, builds one that has them at the same
/// distances. `CARGO_PROFILE_RELEASE_STRIP` does not: it moves the code. A
/// distance is where a call returns to, so its function is the one that holds
/// the byte before.
///
/// Read from what the standard library prints, `<n>: <address> - <name>`,
/// which is all it gives. Its `at <file>` lines are left: they hold paths of
/// the machine that built this.
fn frames(printed: &str) -> Vec<String> {
    let here = install as *const () as usize;
    printed
        .lines()
        .filter_map(|line| {
            let (address, name) = line.split_once(": ")?.1.trim_start().split_once(" - ")?;
            let address = usize::from_str_radix(address.strip_prefix("0x")?, 16).ok()?;
            let sign = if address < here { '-' } else { '+' };
            let place = format!("install{sign}{:#x}", address.abs_diff(here));
            // What stands for a name that is not there, on Linux and on macOS.
            if matches!(name, "<unknown>" | "__mh_execute_header") {
                return Some(place);
            }
            Some(format!("{} ({place})", clipped(name, MAX_NAME)))
        })
        .take(MAX_FRAMES)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a panic with this closure's words leaves as its message.
    fn kept(panics: impl FnOnce() + std::panic::UnwindSafe) -> String {
        message(&*std::panic::catch_unwind(panics).expect_err("it did not panic"))
    }

    #[test]
    fn a_message_is_kept_only_as_far_as_it_is_the_programs_own_words() {
        let secret = String::from("\u{d55c} the prompt");
        let numbers = [1, 2, 3];
        let past = secret.len();
        let failed = || std::hint::black_box(Err::<(), String>(secret.clone()));
        assert_eq!(kept(|| panic!("a literal")), "a literal");
        assert_eq!(kept(|| panic!("over {secret}")), LEFT_OUT);
        assert_eq!(kept(|| std::panic::panic_any(secret.clone())), LEFT_OUT);
        assert_eq!(kept(|| std::panic::panic_any(7u32)), LEFT_OUT);
        assert_eq!(
            kept(|| assert_eq!(secret, "another", "over {secret}")),
            LEFT_OUT
        );
        assert_eq!(kept(|| failed().expect("a literal")), LEFT_OUT);
        // Raised by the standard library itself, so this fails when its words
        // change.
        assert_eq!(
            kept(|| failed().unwrap()),
            "called `Result::unwrap()` on an `Err` value"
        );
        assert_eq!(
            kept(|| {
                std::hint::black_box(numbers[std::hint::black_box(past)]);
            }),
            format!("index out of bounds: the len is 3 but the index is {past}")
        );
        assert_eq!(
            kept(|| {
                std::hint::black_box(&numbers[past..]);
            }),
            format!("range start index {past} out of range for slice of length 3")
        );
        assert_eq!(
            kept(|| {
                std::hint::black_box(&numbers[..past]);
            }),
            format!("range end index {past} out of range for slice of length 3")
        );
        assert_eq!(
            kept(|| {
                std::hint::black_box(&secret[..1]);
            }),
            "end byte index 1 is not a char boundary"
        );
        assert_eq!(
            kept(|| {
                std::hint::black_box(&secret[past + 1..]);
            }),
            format!("start byte index {} is out of bounds", past + 1)
        );
    }

    #[test]
    fn a_literal_is_masked_and_short() {
        let key = "deploy with PASSWORD=hunter2-not-for-the-record";
        assert_eq!(message(&key), "deploy with PASSWORD=[redacted]");
        let long: &'static str = "x".repeat(9000).leak();
        assert!(message(&long).len() < MAX_MESSAGE + 40);
    }

    #[test]
    fn a_source_file_loses_the_folders_of_the_machine_that_built_it() {
        for (file, named) in [
            ("src/tui/mod.rs", "src/tui/mod.rs"),
            (
                "/home/me/.cargo/registry/src/index.crates.io-1949cf8c/tokio-1.47.0/src/lib.rs",
                "index.crates.io-1949cf8c/tokio-1.47.0/src/lib.rs",
            ),
            (
                "/home/me/.cargo/git/checkouts/tokio-0a1b/9c8d/src/lib.rs",
                "tokio-0a1b/9c8d/src/lib.rs",
            ),
            (
                "/rustc/31fca3adb283/library/core/src/slice/index.rs",
                "core/src/slice/index.rs",
            ),
            ("/home/me/work/patched/lib.rs", "lib.rs"),
        ] {
            assert_eq!(source(file), named);
        }
    }

    #[test]
    fn a_stack_is_names_and_distances_and_never_a_path() {
        let here = install as *const () as usize;
        let printed = format!(
            "   0:        {:#x} - xfx::one\n                        at /home/me/xfx/src/a.rs:1:2\n\
             \x20  1:        {:#x} - __mh_execute_header\n   2:                0x0 - <unknown>\n",
            here + 0x20,
            here - 0x10,
        );
        assert_eq!(
            frames(&printed)[..2],
            ["xfx::one (install+0x20)", "install-0x10"]
        );
        let many = format!("  9: {here:#x} - {}\n", "n".repeat(9000)).repeat(500);
        let many = frames(&many);
        assert_eq!(many.len(), MAX_FRAMES);
        assert!(many.concat().len() < 32 * 1024);
        // And the standard library still prints what is read here.
        let real = frames(&format!("{:#}", Backtrace::force_capture()));
        assert!(
            real.iter().any(|frame| frame.contains("crash::tests")),
            "{real:?}"
        );
    }

    #[test]
    fn a_disk_that_does_not_answer_costs_the_limit_and_no_more() {
        let (_never, held) = mpsc::channel::<()>();
        let answer = within(Duration::from_millis(50), move || {
            let _ = held.recv();
            Ok(())
        });
        assert_eq!(answer, Err("it took too long".to_string()));
        assert_eq!(within(Duration::from_secs(60), || Ok(7)), Ok(7));
    }
}
