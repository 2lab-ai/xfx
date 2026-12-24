//! `/copy`: the last thing the model said, onto the system clipboard.
//!
//! Upstream's command (`commandCopyLast`, `vercel-labs/fx@c1db9191
//! src/core/app/app_commands.zig:1974-2001`) is three answers, and each is
//! given here once for both shells:
//!
//! - **What** is copied: [`last_reply`], the last assistant step that said
//!   anything, exactly as the model wrote it (`lastAssistantReply`,
//!   `src/core/session/session.zig:2067-2079`), or since v0.0.21 a block of the
//!   newest [`replies`] by its name ([`wanted`]). The markdown, not the document
//!   it was rendered into: no gutter, no colour, no line break added.
//! - **How**: [`Clipboard::copy`], `pbcopy` on macOS and `xclip -selection
//!   clipboard` on Linux, found on `PATH`, fed the bytes on its standard input
//!   and judged by its exit status alone (`src/core/hosts/native.zig:15-52`,
//!   `:229-242`).
//! - **What is said** about it: [`NO_REPLY`], [`NO_TARGET`], [`COPIED`],
//!   [`COPY_FAILED`] and [`STILL_COPYING`].
//!
//! **Where** it runs is each shell's own business. The line shell copies on
//! its read loop, which waits for a line anyway; the TUI hands the copy to a
//! thread of its own, because its UI thread holds the terminal and a clipboard
//! tool that does not exit must not be something the screen waits for.
//!
//! `/trace` uses the same clipboard for a **file** rather than for text
//! ([`Clipboard::copy_file`]): upstream's second clipboard operation, which on
//! macOS is a script for `osascript` rather than bytes for `pbcopy`.

use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use crate::session::{DurableState, TurnStep};

/// What `/copy` says when the conversation has no reply in it
/// (`app_commands.zig:1979`).
pub const NO_REPLY: &str = "No assistant reply to copy.";

/// What `/copy` says when the clipboard tool took the bytes and exited 0
/// (`app_commands.zig:1996`).
pub const COPIED: &str = "Copied to clipboard.";

/// What `/copy` says about every other outcome: no tool for this system, one
/// that could not be started or fed, and one that exited with anything but 0
/// (`app_commands.zig:1988`). Upstream says the same sentence for all of them,
/// and so does this: which of them it was is a fact about the machine, not
/// something the user can act on from inside a session.
pub const COPY_FAILED: &str = "Failed to copy to clipboard.";

/// What `/copy` says about a name no block of the newest replies has
/// (`src/core/app/app_commands.zig:2050@1790ba8e6`), and what it adds where a
/// list shows them.
pub const NO_TARGET: &str = "Copy target not found.";
pub const SEE_TARGETS: &str = "Type /copy followed by a space to see targets.";

/// What a `/copy` says while the one before it is on its way (`:1996`).
pub const STILL_COPYING: &str = "/copy is still running. Wait for it to finish.";

/// Why `/copy` has nothing to put on the clipboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoCopy {
    NoReply,
    NoTarget,
}

/// What `/copy <target>` copies out of `replies`, newest first: the newest one
/// for no target or `all`, and else the block of that name
/// ([`crate::markdown::copy_targets`]).
pub fn wanted<R: AsRef<str>>(replies: &[R], target: &str) -> Result<String, NoCopy> {
    let newest = replies.first().ok_or(NoCopy::NoReply)?;
    if matches!(target, "" | "all") {
        return Ok(newest.as_ref().to_string());
    }
    crate::markdown::copy_targets::collect(replies)
        .into_iter()
        .find(|block| block.name == target)
        .map(|block| block.text)
        .ok_or(NoCopy::NoTarget)
}

/// How many of the newest replies `/copy` offers the blocks of
/// (`max_copy_replies`, `src/core/input/picker_state.zig:47@1790ba8e6`).
const RECENT_REPLIES: usize = 3;

/// The last thing the model said in `state`, as it said it: the newest of
/// [`replies`].
pub fn last_reply(state: &DurableState) -> Option<&str> {
    replies(state).next()
}

/// The newest replies of `state`, newest first and [`RECENT_REPLIES`] at most
/// (`copyReplies`, `src/core/session/session.zig:1958@1790ba8e6`).
///
/// A turn's reply is its newest assistant step whose text is not empty -- so a
/// turn that ended on a tool call, or one whose last step was only calls, still
/// yields the text the model wrote before them -- and a turn with none has no
/// reply. Not trimmed: the bytes are the model's, and a reply that ended
/// without a line break is copied without one. Only the marker that closes a
/// goal is left out, as it is on the screen.
pub fn replies(state: &DurableState) -> impl Iterator<Item = &str> {
    state
        .turns
        .iter()
        .rev()
        .filter_map(|turn| {
            turn.steps.iter().rev().find_map(|step| match step {
                TurnStep::Assistant { text, .. } => {
                    Some(turn.shown(text)).filter(|text| !text.is_empty())
                }
                _ => None,
            })
        })
        .take(RECENT_REPLIES)
}

/// The tool this system copies with, and its arguments
/// (`clipboardCommand`, `native.zig:229-235`).
///
/// `None` where upstream has none either, which makes every copy a failure
/// there rather than a guess at what a third system calls its clipboard.
const TOOL: Option<(&str, &[&str])> = if cfg!(target_os = "macos") {
    Some(("pbcopy", &[]))
} else if cfg!(target_os = "linux") {
    Some(("xclip", &["-selection", "clipboard"]))
} else {
    None
};

/// What puts a file on the macOS pasteboard, byte for byte upstream's
/// (`copy_file_to_clipboard`, `native.zig:177-199`).
///
/// The file's URL as `public.file-url` and its path as `NSFilenamesPboardType`,
/// each read back and compared, so a pasteboard that took neither -- or took
/// something else -- is a failure rather than a success nobody can paste.
/// Eager representations, so the pasteboard server owns them once this
/// short-lived process has gone. The path is the script's one argument.
const FILE_SCRIPT: &str = r#"function run(argv) {
  ObjC.import("AppKit");
  var url = $.NSURL.fileURLWithPath(argv[0]).standardizedURL;
  var expected = ObjC.unwrap(url.absoluteString);
  var pb = $.NSPasteboard.generalPasteboard;
  pb.clearContents;
  if (!pb.setStringForType(expected, "public.file-url")) {
    throw new Error("public.file-url materialization failed");
  }
  var files = $.NSArray.arrayWithObject(argv[0]);
  if (!pb.setPropertyListForType(files, "NSFilenamesPboardType")) {
    throw new Error("NSFilenamesPboardType materialization failed");
  }
  var copiedValue = pb.stringForType("public.file-url");
  if (!copiedValue) throw new Error("public.file-url readback missing");
  var copied = ObjC.unwrap(copiedValue);
  if (copied !== expected) throw new Error("public.file-url readback mismatch");
  var copiedFiles = ObjC.deepUnwrap(pb.propertyListForType("NSFilenamesPboardType"));
  if (!copiedFiles || copiedFiles.length !== 1 || copiedFiles[0] !== argv[0]) {
    throw new Error("NSFilenamesPboardType readback mismatch");
  }
}"#;

/// How long a file copy may take before its tool is killed and the copy is a
/// failure (`copy_file_to_clipboard`'s five seconds, `native.zig:201-205`).
const FILE_DEADLINE: Duration = Duration::from_secs(5);

/// How long the tool may take over a text before it is killed and the copy is a
/// failure. fx gives it two seconds (`clipboard_child_timeout_seconds`,
/// `src/core/hosts/native.zig:256@1790ba8e6`); a machine slow enough to need
/// longer loses the copy there.
const TEXT_DEADLINE: Duration = Duration::from_secs(5);

/// The longest text read off the clipboard (`max_clipboard_text_bytes`,
/// `src/core/hosts/native.zig:253@1790ba8e6`). What the composer takes of it is
/// a paste's budget (`crate::tui`'s `paste`).
const MAX_TEXT_BYTES: usize = 16 * 1024 * 1024;

/// What is kept of what the tool says went wrong.
const MAX_COMPLAINT_BYTES: usize = 1024;

/// How long the tool may take to write the clipboard's image
/// (`default_timeout`, `src/core/images/clipboard_read.zig:39` at v0.0.21).
const IMAGE_DEADLINE: Duration = Duration::from_secs(5);

/// The system clipboard, reached through the tool on `PATH`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Clipboard {
    /// Where the tool is looked for, when it is not the process's own `PATH`.
    ///
    /// Set on the child alone ([`Command::env`]), which is also the path the
    /// standard library resolves the program against -- so a test can put a
    /// fake `pbcopy` first without touching the environment every other test
    /// in the process is reading.
    search: Option<OsString>,
    /// How long a tool gets, when it is not [`FILE_DEADLINE`],
    /// [`TEXT_DEADLINE`] or [`IMAGE_DEADLINE`]: a test of the deadline should
    /// not cost five seconds.
    deadline: Option<Duration>,
}

impl Clipboard {
    /// The clipboard the user has: the tool found on the process's `PATH`.
    pub fn system() -> Self {
        Self::default()
    }

    /// The tool found on `search` instead.
    pub fn searching(search: impl Into<OsString>) -> Self {
        Self {
            search: Some(search.into()),
            deadline: None,
        }
    }

    /// The same clipboard, giving each tool `deadline` rather than five
    /// seconds.
    #[cfg(test)]
    pub(crate) fn waiting(mut self, deadline: Duration) -> Self {
        self.deadline = Some(deadline);
        self
    }

    /// Puts the **file** at `path` on the clipboard -- what a paste into a
    /// mail, a chat or an issue attaches -- and says whether it worked
    /// (`copy_file_to_clipboard`, `native.zig:172-225`).
    ///
    /// macOS only, as upstream's is: `osascript -l JavaScript` found on `PATH`
    /// runs [`FILE_SCRIPT`] with the path as its last argument. Everywhere else
    /// there is no file clipboard to put it on, nothing is run, and the answer
    /// is `false` (`:176`).
    ///
    /// **Blocks** until the tool exits or [`FILE_DEADLINE`] passes, when it is
    /// killed and the copy is a failure; the TUI calls it from a thread of its
    /// own ([`Self::copy_file_until`]). Its output goes nowhere, for the reason
    /// [`Self::copy`]'s does, and only an exit status of 0 is a success.
    pub fn copy_file(&self, path: &Path) -> bool {
        self.copy_file_until(path, &Stop::default())
    }

    /// [`Self::copy_file`], given up -- the tool killed, the copy a failure --
    /// once `stop` is.
    pub fn copy_file_until(&self, path: &Path, stop: &Stop) -> bool {
        if !cfg!(target_os = "macos") {
            return false;
        }
        let mut command = crate::process::command("osascript");
        command
            .args(["-l", "JavaScript", "-e", FILE_SCRIPT])
            .arg(path)
            .stdin(Stdio::null());
        self.run(command, &[], FILE_DEADLINE, stop)
    }

    /// Puts `text` on the clipboard, byte for byte, and says whether it worked.
    ///
    /// **Blocks until the tool exits**, or [`TEXT_DEADLINE`] passes and it is
    /// killed, and that is why the TUI never calls this on its UI thread
    /// ([`Self::copy_until`]).
    ///
    /// Everything that is not "the tool took every byte and exited 0" is
    /// `false`: a system with no tool, a tool that is not on the path, a pipe
    /// it closed before the bytes were through, one it did not read in time,
    /// and any end but an exit status of 0 -- a signal included (`copySucceeded`, `native.zig:237-242`). Standard output and
    /// error go nowhere, because the only thing the tool is asked is its exit
    /// status -- and because the TUI owns the terminal they would land on.
    pub fn copy(&self, text: &str) -> bool {
        self.copy_until(text, &Stop::default())
    }

    /// [`Self::copy`], given up -- the tool killed, the copy a failure -- once
    /// `stop` is.
    pub fn copy_until(&self, text: &str, stop: &Stop) -> bool {
        let Some((program, args)) = TOOL else {
            return false;
        };
        let mut command = crate::process::command(program);
        command.args(args).stdin(Stdio::piped());
        self.run(command, text.as_bytes(), TEXT_DEADLINE, stop)
    }

    /// Runs one clipboard tool to its end: fed `input` on its standard input,
    /// and waited for until it exits, `limit` passes or `stop` is given up.
    ///
    /// Work already given up is refused before the tool is started, not
    /// started and then killed: a kill that lands a moment after the start
    /// still leaves the tool time to act.
    ///
    /// The child is held by `stop` while it runs ([`Stop::stop`]), and is only
    /// ever reaped under that hold -- so a kill from another thread always
    /// reaches this tool and never a process that has since taken its id. The
    /// write takes what fits the pipe and never waits for the tool to read it,
    /// so the time counts for one that does not.
    fn run(&self, mut command: Command, input: &[u8], limit: Duration, stop: &Stop) -> bool {
        command.stdout(Stdio::null()).stderr(Stdio::null());
        if let Some(search) = &self.search {
            command.env("PATH", search);
        }
        // Looked at twice: here, so work already given up refuses without
        // waiting on another start, and under the lock every start takes, so
        // a stop that lands while another start holds it refuses the tool
        // rather than starting it to kill it. Each look is a flag's, never
        // the stop's lock, so a stop never waits on a start -- which macOS
        // can take seconds over for a fresh executable. A stop that lands
        // after the second look is caught by the hold or by the stop itself,
        // whichever takes the stop's lock second.
        if stop.stopped() {
            return false;
        }
        let Ok(Some(mut child)) = crate::process::spawn_unless(&mut command, || stop.stopped())
        else {
            return false;
        };
        let mut stdin = child.stdin.take();
        if !stop.hold(child) {
            return false;
        }
        if let Some(stdin) = &stdin {
            // A write that could wait would wait past the deadline.
            if rustix::io::ioctl_fionbio(stdin, true).is_err() {
                stop.stop();
            }
        }
        let until = Instant::now() + self.deadline.unwrap_or(limit);
        let mut left = input;
        loop {
            while let Some(pipe) = &mut stdin {
                match pipe.write(left) {
                    // Nothing left: dropped, for the tool sees its end of input
                    // there, and only then can it exit.
                    Ok(0) => stdin = None,
                    Ok(taken) => left = &left[taken..],
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                    // It will read no more of it.
                    Err(_) => stdin = None,
                }
            }
            if let Some(exited) = stop.settle(|| Instant::now() >= until) {
                return left.is_empty() && exited;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// A way to give up clipboard work running on another thread, from the thread
/// that started it: the tool it is waiting for is killed and the work says it
/// failed.
///
/// What a session that is ending does with a copy still in flight
/// (`crate::tui`'s `copy` and `trace`): the terminal is about to be given back,
/// and a tool that never exits must not keep a thread of xfx's alive past
/// that. One `Stop` per piece of work.
#[derive(Debug, Clone, Default)]
pub struct Stop(Arc<StopState>);

#[derive(Debug, Default)]
struct StopState {
    stopped: AtomicBool,
    /// The tool the work is waiting for, while it runs.
    child: Mutex<Option<Child>>,
}

impl Stop {
    /// Gives the work up: a tool it is running is killed, one it has not
    /// reached yet is never started, and one it is starting at that moment is
    /// killed as soon as it has been. Idempotent, and it never waits on a
    /// process start: only on the lock, while the work hands a tool over or
    /// reaps one that was killed.
    pub fn stop(&self) {
        self.0.stopped.store(true, Ordering::Release);
        if let Some(child) = self.lock().as_mut() {
            // Not reaped yet -- only `settle` reaps, under this lock -- so the
            // id is still this tool's.
            end(child);
        }
    }

    /// Whether [`Self::stop`] has been called.
    pub fn stopped(&self) -> bool {
        self.0.stopped.load(Ordering::Acquire)
    }

    /// Takes the tool that was just started, or kills and reaps it when the
    /// work was given up while it was starting. `false` when it was.
    fn hold(&self, mut child: Child) -> bool {
        let mut slot = self.lock();
        if self.stopped() {
            end(&mut child);
            let _ = child.wait();
            return false;
        }
        *slot = Some(child);
        true
    }

    /// How the held tool ended -- `Some(true)` for an exit status of 0 --
    /// once it has; or, given up or `overdue`, kills and reaps it and says
    /// `Some(false)`; `None` while it is still running.
    fn settle(&self, overdue: impl FnOnce() -> bool) -> Option<bool> {
        let mut slot = self.lock();
        let child = slot.as_mut()?;
        let ended = match child.try_wait() {
            Ok(Some(status)) => Some(status.success()),
            Ok(None) if !self.stopped() && !overdue() => None,
            // Given up, past its deadline, or a wait that failed: either way
            // the tool is not answering, and it is not left running.
            _ => {
                end(child);
                let _ = child.wait();
                Some(false)
            }
        };
        if ended.is_some() {
            *slot = None;
        }
        ended
    }

    fn lock(&self) -> MutexGuard<'_, Option<Child>> {
        self.0.child.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Starts the tool that reads an image at the head of a process group of its
/// own, for [`end`].
fn start(command: &mut Command) -> std::io::Result<Child> {
    use std::os::unix::process::CommandExt;
    crate::process::spawn(command.process_group(0))
}

/// Kills a tool nobody has reaped, and with one of [`start`]'s whatever it
/// started: what is on the path can be a script around the tool, and the tool
/// itself would then go on, and go on writing.
fn end(tool: &mut Child) {
    if let Some(group) = rustix::process::Pid::from_raw(tool.id() as i32) {
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
    }
    let _ = tool.kill();
}

/// Takes what a tool has written to `pipe` by now, until there is more than
/// `most` of it, and lets go of a pipe that has ended.
fn take_written(pipe: &mut Option<impl Read>, into: &mut Vec<u8>, most: usize) {
    let mut chunk = Zeroizing::new([0; 16 * 1024]);
    while let Some(open) = pipe.as_mut().filter(|_| into.len() <= most) {
        match open.read(&mut chunk[..]) {
            Ok(0) => *pipe = None,
            Ok(read) => into.extend_from_slice(&chunk[..read]),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => return,
            Err(_) => *pipe = None,
        }
    }
}

/// Whether `xclip` failed because what is on the clipboard has no text:
/// `Error: target STRING not available` (`noTextTarget`,
/// `src/core/hosts/native.zig:330@1790ba8e6`).
fn no_text_target(complaint: &[u8]) -> bool {
    let complaint = complaint.trim_ascii();
    complaint.starts_with(b"Error: target ") && complaint.ends_with(b" not available")
}

/// Why the clipboard gave no image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageReadError {
    /// It holds none: the tool said so by its exit status.
    NoImage,
    /// The tool did not exit in time and was killed.
    TimedOut,
    /// This system has no way to read one that xfx knows of. Upstream says
    /// nothing at all here (`image_commands.zig:91`).
    Unsupported,
    /// Anything else, by upstream's name for it: the tool could not be
    /// started (`FileNotFound`), it said it wrote a file that is not there,
    /// what it gave is no image this build reads, or it is too large.
    Failed(&'static str),
}

/// Why the clipboard's text was not read. One that holds none is no error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextReadError {
    TimedOut,
    /// It is longer than [`MAX_TEXT_BYTES`].
    TooLarge,
    Failed,
}

/// The AppleScript upstream reads the clipboard with
/// (`loadClipboardImageAttachment`, `image_attachments.zig:1998-2006@481104fd`):
/// the clipboard as PNG, written to `path`. The clipboard converts whatever
/// image it holds on the way out, so what comes back is always a PNG.
///
/// `path` goes into the script as one AppleScript string
/// ([`applescript_string`]), so no path can end that string and become
/// script. Upstream's goes in as it is; it is always under the real `/tmp`
/// and named by upstream itself, as xfx's is ([`snapshot_root`]). `None` for
/// a path the string cannot hold as it is.
fn clipboard_script(path: &std::path::Path) -> Option<String> {
    let path = applescript_string(path)?;
    Some(format!(
        "set outFile to POSIX file {path}\n\
         set pngData to the clipboard as \u{ab}class PNGf\u{bb}\n\
         set fileRef to open for access outFile with write permission\n\
         set eof fileRef to 0\n\
         write pngData to fileRef\n\
         close access fileRef\n"
    ))
}

/// `path` as an AppleScript string literal, quotes and all: its `\` and `"`
/// escaped, the backslashes first, so neither can end the string. `None`
/// for a path that is not UTF-8, which would name another file, or one with
/// a control character in it.
fn applescript_string(path: &std::path::Path) -> Option<String> {
    let path = path.to_str()?;
    if path.chars().any(char::is_control) {
        return None;
    }
    Some(format!(
        "\"{}\"",
        path.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

impl Clipboard {
    /// The image on the clipboard, as its format and bytes.
    ///
    /// **Blocks until the tool exits**, as [`Self::copy`] does, or
    /// [`IMAGE_DEADLINE`] passes, so the TUI never calls it on its UI thread
    /// (`crate::tui`'s `clipboard_image`).
    ///
    /// On macOS, upstream's way: `osascript` found on the path writes the
    /// clipboard as PNG. On Linux, the copy tool's other half: `xclip
    /// -selection clipboard -t image/png -o`, its standard output the file --
    /// where upstream has nothing (`error.Unsupported`), and a command that
    /// answered nothing at all would be one that did not work. Elsewhere,
    /// [`ImageReadError::Unsupported`].
    pub fn read_image(&self) -> Result<(crate::image::MediaType, Vec<u8>), ImageReadError> {
        self.read_image_until(&Stop::default())
    }

    /// [`Self::read_image`], given up -- the tool killed -- once `stop` is.
    pub fn read_image_until(
        &self,
        stop: &Stop,
    ) -> Result<(crate::image::MediaType, Vec<u8>), ImageReadError> {
        if cfg!(target_os = "macos") {
            self.read_image_through(Self::osascript, stop)
        } else if cfg!(target_os = "linux") {
            self.read_image_through(Self::xclip, stop)
        } else {
            Err(ImageReadError::Unsupported)
        }
    }

    /// The text on the clipboard, or `None` when it holds none: `pbpaste` on
    /// macOS, `xclip -selection clipboard -o` on Linux
    /// (`read_clipboard_text`, `src/core/hosts/native.zig:379@1790ba8e6`).
    ///
    /// **Blocks until the tool exits**, [`TEXT_DEADLINE`] passes or `stop` is
    /// given up, as [`Self::read_image`] does. The text can be a password
    /// somebody copied, so it is wiped once it is dropped.
    pub fn read_text_until(
        &self,
        stop: &Stop,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, TextReadError> {
        let mut command = if cfg!(target_os = "macos") {
            self.command("pbpaste")
        } else if cfg!(target_os = "linux") {
            self.command("xclip")
        } else {
            return Ok(None);
        };
        if cfg!(target_os = "linux") {
            command.args(["-selection", "clipboard", "-o"]);
        }
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        // The image read before it may have ended because the session did.
        if stop.stopped() {
            return Err(TextReadError::Failed);
        }
        let mut child = start(&mut command).map_err(|_| TextReadError::Failed)?;
        let (mut out, mut err) = (child.stdout.take(), child.stderr.take());
        let waits = out
            .iter()
            .map(AsFd::as_fd)
            .chain(err.iter().map(AsFd::as_fd));
        // A read that could wait would wait past the deadline.
        if waits
            .into_iter()
            .any(|pipe| rustix::io::ioctl_fionbio(pipe, true).is_err())
        {
            stop.stop();
        }
        if !stop.hold(child) {
            return Err(TextReadError::Failed);
        }
        let until = Instant::now() + self.deadline.unwrap_or(TEXT_DEADLINE);
        let mut text = Zeroizing::new(Vec::new());
        let mut complaint = Vec::new();
        let mut late = false;
        let ended = loop {
            // Looked at before the pipes, so what a tool that has ended wrote
            // last is still read from them.
            let ended = stop.settle(|| {
                late = Instant::now() >= until;
                late || text.len() > MAX_TEXT_BYTES
            });
            take_written(&mut out, &mut text, MAX_TEXT_BYTES);
            take_written(&mut err, &mut complaint, MAX_COMPLAINT_BYTES);
            match ended {
                Some(ended) => break ended,
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        };
        if text.len() > MAX_TEXT_BYTES {
            Err(TextReadError::TooLarge)
        } else if late {
            Err(TextReadError::TimedOut)
        } else if ended {
            Ok(Some(text).filter(|text| !text.is_empty()))
        } else if no_text_target(&complaint) {
            Ok(None)
        } else {
            Err(TextReadError::Failed)
        }
    }

    fn command(&self, program: &str) -> Command {
        let mut command = crate::process::command(program);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(search) = &self.search {
            command.env("PATH", search);
        }
        command
    }

    fn osascript(&self, path: &Path) -> std::io::Result<Command> {
        let script = clipboard_script(path).ok_or(std::io::ErrorKind::InvalidInput)?;
        let mut command = self.command("osascript");
        command.arg("-e").arg(script);
        Ok(command)
    }

    fn xclip(&self, path: &Path) -> std::io::Result<Command> {
        let mut command = self.command("xclip");
        command
            .args(["-selection", "clipboard", "-t", "image/png", "-o"])
            .stdout(std::fs::File::create_new(path)?);
        Ok(command)
    }

    /// Runs the `tool` that writes the clipboard's image to the file it is
    /// given, and reads that file. An exit status other than 0 is a clipboard
    /// with no image.
    ///
    /// The file is in a directory of this read's own under the real `/tmp`,
    /// owner-only, and removed again before this returns.
    fn read_image_through(
        &self,
        tool: fn(&Self, &Path) -> std::io::Result<Command>,
        stop: &Stop,
    ) -> Result<(crate::image::MediaType, Vec<u8>), ImageReadError> {
        let failed =
            |err: std::io::Error| ImageReadError::Failed(crate::image::io_name(err.kind()));
        // Under upstream's root, the real `/tmp` (`createTempSnapshotDir`,
        // `image_attachments.zig:1990@481104fd`), and not `$TMPDIR`: a relative
        // one would put the read in the working tree, and what it names is
        // not xfx's to put in a script.
        let dir = snapshot_root()
            .and_then(|root| private_directory_in(&root, "xfx-clipboard"))
            .map_err(failed)?;
        let path = dir.join("clipboard.png");
        let read = tool(self, &path)
            .and_then(|mut command| start(&mut command))
            .map_err(failed)
            .and_then(|child| self.image_written(child, &path, stop));
        // Gone whichever way it went: what the clipboard held is the session's
        // to keep, in its own copy, and not this directory's.
        let _ = std::fs::remove_dir_all(&dir);
        read
    }

    /// The image `child` wrote to `path`, once it has exited. One that is not
    /// done in time, or has written more than an image may hold, is killed.
    fn image_written(
        &self,
        child: Child,
        path: &Path,
        stop: &Stop,
    ) -> Result<(crate::image::MediaType, Vec<u8>), ImageReadError> {
        let too_large = || {
            let written = std::fs::metadata(path).map_or(0, |file| file.len());
            written > crate::image::MAX_IMAGE_BYTES
        };
        let until = Instant::now() + self.deadline.unwrap_or(IMAGE_DEADLINE);
        let mut late = false;
        let wrote = stop.hold(child)
            && loop {
                let ended = stop.settle(|| {
                    late = Instant::now() >= until;
                    late || too_large()
                });
                match ended {
                    Some(exited) => break exited,
                    None => std::thread::sleep(Duration::from_millis(10)),
                }
            };
        if wrote || too_large() {
            crate::image::read(path).map_err(|err| ImageReadError::Failed(err.name()))
        } else if late {
            Err(ImageReadError::TimedOut)
        } else {
            Err(ImageReadError::NoImage)
        }
    }
}

/// Where a session's images go (`crate::tui`'s paste copies, an unsaved
/// session's copy of an attached file, and a clipboard read's file): the real
/// path of `/tmp`, as upstream's (`createTempSnapshotDir`,
/// `src/core/images/image_attachments.zig:248-275@481104fd`, which takes
/// `realpath("/tmp")`), never `$TMPDIR` as given -- a relative or in-project
/// `TMPDIR` would put them in the working tree.
pub(crate) fn snapshot_root() -> std::io::Result<std::path::PathBuf> {
    std::fs::canonicalize("/tmp")
}

/// A new directory only this user can enter, named `<prefix>-<random>`,
/// under `base`, which must be an absolute path: a relative one names
/// somewhere under whatever folder xfx is in, and no directory is made there.
pub(crate) fn private_directory_in(
    base: &std::path::Path,
    prefix: &str,
) -> std::io::Result<std::path::PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    if !base.is_absolute() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "the temporary directory {} is not an absolute path",
                base.display()
            ),
        ));
    }
    let mut last = None;
    for _ in 0..16 {
        let dir = base.join(format!("{prefix}-{}", crate::session::new_identifier()));
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => return Ok(dir),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => last = Some(err),
            Err(err) => return Err(err),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::from(std::io::ErrorKind::AlreadyExists)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PermissionMode;
    use crate::session::{
        NewSession, RecordedToolCall, SessionEvent, SessionId, SessionRecorder, SessionStore,
    };

    /// A session written through the real log, so the state a reply is read
    /// out of is the one replay builds rather than one a test put together.
    struct Recorded {
        _home: tempfile::TempDir,
        recorder: SessionRecorder,
    }

    impl Recorded {
        fn new() -> Self {
            let home = tempfile::tempdir().expect("a home");
            // A directory the store creates, so it is created private.
            let store = SessionStore::open(&home.path().join(".xfx")).expect("a store");
            let session = store
                .create(
                    SessionId::generate(),
                    NewSession {
                        origin_workspace_root: home.path().to_path_buf(),
                        workspace_root: home.path().to_path_buf(),
                        model: "fake/model-a".to_string(),
                        permission_mode: PermissionMode::Ask,
                        provider: None,
                    },
                )
                .expect("a session");
            Self {
                recorder: SessionRecorder::new(store, session),
                _home: home,
            }
        }

        fn commit(mut self, event: SessionEvent) -> Self {
            self.recorder.commit(event);
            assert_eq!(self.recorder.failure(), None, "the log refused it");
            self
        }

        fn asked(self) -> Self {
            self.commit(SessionEvent::UserMessage {
                text: "asked".to_string(),
            })
        }

        /// One assistant step: `text`, and one tool call when `calls`.
        fn said(self, text: &str, calls: bool) -> Self {
            let tool_calls = if calls {
                vec![RecordedToolCall {
                    id: "call-1".to_string(),
                    name: "read_file".to_string(),
                    input: serde_json::json!({"path": "a"}),
                }]
            } else {
                Vec::new()
            };
            self.commit(SessionEvent::AssistantMessage {
                text: text.to_string(),
                tool_calls,
                raw_content: Vec::new(),
                responses_state: Vec::new(),
                wire: None,
                model: None,
            })
        }

        fn ran(self) -> Self {
            self.commit(SessionEvent::ToolResult {
                ending: None,
                lines: None,
                change: None,
                call_id: "call-1".to_string(),
                tool: "read_file".to_string(),
                ok: true,
                output: "the file".to_string(),
            })
        }

        fn reply(&self) -> Option<&str> {
            last_reply(self.recorder.state())
        }
    }

    #[test]
    fn a_conversation_with_nothing_said_in_it_has_no_reply() {
        assert_eq!(Recorded::new().reply(), None);
        // A turn whose model only called a tool, or said an empty step, has
        // not replied either.
        let quiet = Recorded::new().asked().said("", true).ran().said("", false);
        assert_eq!(quiet.reply(), None);
    }

    #[test]
    fn the_reply_is_the_newest_text_the_model_wrote_byte_for_byte() {
        // `fx-sessions-40x120-sh.log`: the backticks stay and no line break is
        // added. The tab and the escape are what the TUI's own copy of the
        // stream no longer has (`tui::bridge::inert`), which is why the reply
        // is read from here.
        let answer = "ALPHA answer line one.\n\nSecond paragraph with `code`.\t\u{1b}[1m";
        let recorded = Recorded::new()
            .asked()
            .said("an older answer", false)
            .asked()
            .said(answer, false);
        assert_eq!(recorded.reply(), Some(answer));
    }

    #[test]
    fn a_turn_that_ended_on_a_tool_still_has_the_text_written_before_it() {
        // `session.zig:2067-2079`: the walk passes over every entry that is not
        // an assistant entry with text, wherever it is.
        let said_then_called = Recorded::new()
            .asked()
            .said("the previous answer", false)
            .asked()
            .said("let me look", true)
            .ran()
            .said("", true);
        assert_eq!(said_then_called.reply(), Some("let me look"));
        let only_called = Recorded::new()
            .asked()
            .said("the previous answer", false)
            .asked()
            .said("", true)
            .ran();
        assert_eq!(only_called.reply(), Some("the previous answer"));
    }

    #[test]
    fn the_newest_three_replies_are_one_of_each_turn_that_has_one() {
        // `copyReplies` (`src/core/session/session.zig:1958@1790ba8e6`): the
        // newest first, and past a turn that said nothing.
        let recorded = Recorded::new()
            .asked()
            .said("one", false)
            .asked()
            .said("two", false)
            .asked()
            .said("let me look", true)
            .ran()
            .said("three", false)
            .asked()
            .said("", true)
            .ran()
            .asked()
            .said("four", false);
        let found: Vec<&str> = replies(recorded.recorder.state()).collect();
        assert_eq!(found, ["four", "three", "two"]);
        assert_eq!(recorded.reply(), Some("four"));
        assert_eq!(replies(Recorded::new().recorder.state()).count(), 0);
    }

    #[test]
    fn a_target_is_a_block_by_its_whole_name_and_none_is_the_newest_reply() {
        let replies = ["# One\n\n```\ncode\n```\n", "# Two\n"];
        for all in ["", "all"] {
            assert_eq!(wanted(&replies, all).as_deref(), Ok(replies[0]));
        }
        assert_eq!(wanted(&replies, "code_code").as_deref(), Ok("code\n"));
        assert_eq!(wanted(&replies, "heading_two").as_deref(), Ok("# Two\n"));
        for none in ["code", "ALL", "heading_three"] {
            assert_eq!(wanted(&replies, none), Err(NoCopy::NoTarget), "{none}");
        }
        let none: [&str; 0] = [];
        assert_eq!(wanted(&none, "code"), Err(NoCopy::NoReply));
    }

    #[test]
    fn the_clipboard_reads_path_is_one_string_in_its_script_or_none() {
        // Upstream's script, with the path as one AppleScript string
        // (`image_attachments.zig:1998-2006@481104fd`): a `"` or `\` in it
        // is escaped, so it cannot end the string; a control character, or a
        // path that is not UTF-8, is refused.
        let script =
            clipboard_script(std::path::Path::new("/t\"mp\\x/clipboard.png")).expect("a script");
        assert_eq!(
            script.lines().next(),
            Some("set outFile to POSIX file \"/t\\\"mp\\\\x/clipboard.png\"")
        );
        assert_eq!(
            script.lines().skip(1).collect::<Vec<_>>(),
            [
                "set pngData to the clipboard as \u{ab}class PNGf\u{bb}",
                "set fileRef to open for access outFile with write permission",
                "set eof fileRef to 0",
                "write pngData to fileRef",
                "close access fileRef",
            ]
        );
        for refused in ["/tmp/a\nb/clipboard.png", "/tmp/a\rb", "/tmp/a\tb"] {
            assert_eq!(
                clipboard_script(std::path::Path::new(refused)),
                None,
                "{refused:?}"
            );
        }
        use std::os::unix::ffi::OsStrExt;
        let not_utf8 = std::ffi::OsStr::from_bytes(b"/tmp/\xff/clipboard.png");
        assert_eq!(clipboard_script(std::path::Path::new(not_utf8)), None);
    }

    /// Runs `script` through the real `/usr/bin/osascript`, given a minute,
    /// and gives back whether it exited 0 and what it printed; `None` when
    /// this system has no such program.
    #[cfg(target_os = "macos")]
    fn real_osascript(script: &str) -> Option<(bool, String)> {
        use std::io::Read;
        let program = std::path::Path::new("/usr/bin/osascript");
        if !program.exists() {
            return None;
        }
        let mut command = crate::process::command(program);
        command
            .arg("-e")
            .arg(script)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        let mut child = crate::process::spawn(&mut command).expect("start osascript");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let status = loop {
            if let Some(status) = child.try_wait().expect("wait for osascript") {
                break status;
            }
            if std::time::Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("osascript ran past a minute");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        let mut printed = String::new();
        child
            .stdout
            .take()
            .expect("its output")
            .read_to_string(&mut printed)
            .expect("read its output");
        Some((status.success(), printed))
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_hostile_path_is_one_string_to_the_real_applescript_interpreter() {
        // The escaping, through the interpreter rather than by its text: a
        // path holding `\`, `"`, `\"` and `" & (do shell script "touch …") & "`
        // comes back from AppleScript exactly as it went in, the clipboard
        // script with its clipboard read swapped for a constant writes to
        // exactly that file, and the shell command never runs.
        let dir = tempfile::tempdir().expect("a directory");
        let root = dir.path().canonicalize().expect("its real path");
        let canary = root.join("canary");
        let hostile = format!(
            "x\" & (do shell script \"touch {}\") & \"y\\\\z\\\"w",
            canary.display()
        );
        let path = root.join(&hostile).join("clipboard.png");
        let text = path.to_str().expect("UTF-8");
        assert!(text.contains('"') && text.contains('\\'), "{text:?}");

        let literal = applescript_string(&path).expect("a literal");
        let Some((ok, printed)) = real_osascript(&format!("return {literal}")) else {
            eprintln!("skipped: no /usr/bin/osascript");
            return;
        };
        assert!(ok, "osascript refused {literal:?}");
        assert_eq!(printed.strip_suffix('\n'), Some(text));
        assert!(!canary.exists(), "the path ran a shell command");

        let read = "set pngData to the clipboard as \u{ab}class PNGf\u{bb}";
        let script = clipboard_script(&path).expect("a script");
        assert!(script.contains(read), "{script:?}");
        let script = script.replace(read, "set pngData to \"probe\"");
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("its folder");
        let (ok, _) = real_osascript(&script).expect("osascript");
        assert!(ok, "osascript refused {script:?}");
        assert_eq!(std::fs::read(&path).expect("the file it named"), b"probe");
        assert!(!canary.exists(), "the script ran a shell command");
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    mod tool {
        use super::super::fake::FakeTool;

        #[test]
        fn the_tool_on_the_path_is_fed_the_exact_bytes() {
            let tool = FakeTool::keeping();
            let text = "ALPHA answer line one.\n\nSecond paragraph with `code`.\t\u{1b}[1m";
            assert!(tool.clipboard().copy(text));
            assert_eq!(
                tool.copied().expect("the fake was fed"),
                text.as_bytes(),
                "the clipboard did not get the reply byte for byte"
            );
        }

        #[test]
        fn a_tool_that_exits_with_anything_but_zero_is_a_failure() {
            let tool = FakeTool::keeping();
            tool.fail();
            assert!(!tool.clipboard().copy("reply"));
            assert_eq!(tool.copied(), None, "the failing tool kept the bytes");
        }

        #[test]
        fn a_tool_that_never_takes_the_text_is_killed_at_the_deadline() {
            // Run once first and left alone: macOS assesses a fresh script, for
            // longer than the deadline here.
            let tool = FakeTool::running(
                "[ -f \"${0%/*}/warm\" ] || { : > \"${0%/*}/warm\"; exit 0; }\n\
                 echo $$ > \"${0%/*}/hung\"\nexec sleep 30",
            );
            assert!(tool.clipboard().copy(""));
            // More than a pipe holds, so the write is what waits; and a tool
            // that has it all and does not exit.
            for text in ["x".repeat(1 << 20), "x".to_string()] {
                let pid = hung_within(&tool, |clipboard| {
                    let began = std::time::Instant::now();
                    assert!(!clipboard.copy(&text), "{} bytes", text.len());
                    let took = began.elapsed();
                    assert!(took < std::time::Duration::from_secs(25), "{took:?}");
                });
                until(|| !FakeTool::alive(pid));
                let _ = std::fs::remove_file(tool.path("hung"));
            }
        }

        #[test]
        fn a_tool_that_is_slow_to_read_gets_every_byte() {
            let tool = FakeTool::running("sleep 0.3\ncat > \"${0%/*}/copied\"");
            let text: String = (0..200_000).map(|index| format!("{index} ")).collect();
            assert!(tool.clipboard().copy(&text));
            assert_eq!(tool.copied().as_deref(), Some(text.as_bytes()));
        }

        #[test]
        fn an_image_on_the_clipboard_is_read_whole_and_typed_by_its_bytes() {
            let tool = FakeTool::holding(Some(crate::image::fixture::SHOT_PNG));
            assert_eq!(
                tool.clipboard().read_image(),
                Ok((
                    crate::image::MediaType::Png,
                    crate::image::fixture::SHOT_PNG.to_vec()
                ))
            );
        }

        #[test]
        fn a_clipboard_with_no_image_says_so_by_the_tools_exit_status() {
            let tool = FakeTool::holding(None);
            assert_eq!(
                tool.clipboard().read_image(),
                Err(super::super::ImageReadError::NoImage)
            );
        }

        /// What `tool`'s clipboard holds as text.
        fn text(tool: &FakeTool) -> Result<Option<Vec<u8>>, super::super::TextReadError> {
            tool.clipboard()
                .read_text_until(&Default::default())
                .map(|text| text.map(|text| text.to_vec()))
        }

        #[test]
        fn the_text_on_the_clipboard_is_read_byte_for_byte_or_there_is_none() {
            use super::super::TextReadError;
            let tool = FakeTool::holding(None);
            assert_eq!(text(&tool), Ok(None));
            tool.hold_text(b"");
            assert_eq!(text(&tool), Ok(None));
            // More than a pipe holds, a byte that is not UTF-8 and one no
            // composer takes included: what of it is content is the paste's
            // to say.
            let held: Vec<u8> = (0..300_000).map(|at| (at % 251) as u8).collect();
            tool.hold_text(&held);
            assert!(text(&tool) == Ok(Some(held)), "not byte for byte");

            let failing =
                FakeTool::running("echo partial\necho \"Can't open display\" >&2\nexit 1");
            assert_eq!(text(&failing), Err(TextReadError::Failed));
            let missing = tempfile::tempdir().expect("an empty directory");
            let clipboard = super::super::Clipboard::searching(missing.path().as_os_str());
            assert_eq!(
                clipboard.read_text_until(&Default::default()).err(),
                Some(TextReadError::Failed)
            );
        }

        #[test]
        fn a_read_given_up_before_its_turn_starts_no_tool() {
            // The image read before it ends with the session, and the text is
            // next.
            let tool = FakeTool::running(": > \"${0%/*}/ran\"");
            let stop = super::super::Stop::default();
            stop.stop();
            let read = tool.clipboard().read_text_until(&stop);
            assert_eq!(read.err(), Some(super::super::TextReadError::Failed));
            assert!(!tool.path("ran").exists(), "the tool ran");
        }

        #[test]
        fn a_text_that_is_late_or_too_long_is_given_up_with_its_tool() {
            use super::super::TextReadError;
            // Its text, and then no end of it.
            let tool = FakeTool::running(
                "[ -f \"${0%/*}/warm\" ] || { : > \"${0%/*}/warm\"; exit 0; }\n\
                 echo $$ > \"${0%/*}/hung\"\necho text\nexec sleep 30",
            );
            assert_eq!(text(&tool), Ok(None));
            let pid = hung_within(&tool, |clipboard| {
                assert_eq!(
                    clipboard.read_text_until(&Default::default()).err(),
                    Some(TextReadError::TimedOut)
                );
            });
            until(|| !FakeTool::alive(pid));

            // A tool's own child writes it, which goes with the tool.
            let tool = FakeTool::running(
                "dd if=/dev/zero bs=1048576 count=17 2>/dev/null &\n\
                 echo $! > \"${0%/*}/hung\"\nwait\nexec sleep 30",
            );
            assert_eq!(text(&tool), Err(TextReadError::TooLarge));
            let pid = tool.hung().expect("the tool said who it is");
            until(|| !FakeTool::alive(pid));
        }

        #[test]
        fn what_the_clipboard_gave_that_is_no_image_is_refused_by_upstreams_name() {
            let tool = FakeTool::holding(Some(b"just some text"));
            assert_eq!(
                tool.clipboard().read_image(),
                Err(super::super::ImageReadError::Failed("UnsupportedImageType"))
            );
        }

        #[test]
        fn a_reader_that_is_not_on_the_path_is_upstreams_file_not_found() {
            let empty = tempfile::tempdir().expect("an empty directory");
            assert_eq!(
                super::super::Clipboard::searching(empty.path().as_os_str()).read_image(),
                Err(super::super::ImageReadError::Failed("FileNotFound"))
            );
        }

        #[test]
        fn a_tool_that_never_gives_the_image_is_killed_at_the_deadline_or_when_given_up() {
            // Both systems' tools, on whichever this runs: a clipboard whose
            // owner does not answer leaves either waiting for ever.
            use super::super::{Clipboard, ImageReadError, Stop};
            let tool = FakeTool::running("echo $$ > \"${0%/*}/hung\"\nexec sleep 30");
            tool.hang();
            for with in [Clipboard::osascript as fn(&_, &_) -> _, Clipboard::xclip] {
                let clipboard = tool.clipboard();
                let soon = clipboard
                    .clone()
                    .waiting(std::time::Duration::from_millis(50));
                let read = soon.read_image_through(with, &Stop::default());
                assert_eq!(read, Err(ImageReadError::TimedOut));

                let _ = std::fs::remove_file(tool.path("hung"));
                let stop = Stop::default();
                let reading = std::thread::spawn({
                    let stop = stop.clone();
                    move || clipboard.read_image_through(with, &stop)
                });
                until(|| tool.hung().is_some());
                let pid = tool.hung().expect("the tool said who it is");
                stop.stop();
                assert!(reading.join().expect("the read's thread").is_err());
                assert!(!FakeTool::alive(pid), "the tool was left running");
            }
        }

        #[test]
        fn a_tool_that_writes_more_than_an_image_holds_is_not_waited_for() {
            // A script around the tool, which must not outlive it either: it
            // writes for as long as it lives.
            let tool = FakeTool::running("cat /dev/zero &\necho $! > \"${0%/*}/hung\"\nwait");
            let read = tool
                .clipboard()
                .read_image_through(super::super::Clipboard::xclip, &Default::default());
            assert_eq!(
                read,
                Err(super::super::ImageReadError::Failed("ImageTooLarge"))
            );
            let pid = tool.hung().expect("the tool said who it is");
            until(|| !FakeTool::alive(pid));
        }

        /// The capture harness's shim: `osascript` that exits 0 and writes
        /// nothing. Upstream then fails to load the file it was promised, and
        /// says so by that name (`fx-paste-40x120-paste.ansi`).
        #[cfg(target_os = "macos")]
        #[test]
        fn an_osascript_that_writes_nothing_is_a_file_not_found() {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().expect("a directory");
            let shim = dir.path().join("osascript");
            std::fs::write(&shim, "#!/bin/sh\nexit 0\n").expect("a shim");
            std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755))
                .expect("executable");
            let clipboard =
                super::super::Clipboard::searching(format!("{}:/bin", dir.path().display()))
                    .waiting(std::time::Duration::from_secs(60));
            assert_eq!(
                clipboard.read_image(),
                Err(super::super::ImageReadError::Failed("FileNotFound"))
            );
        }

        #[test]
        fn a_tool_that_is_not_on_the_path_is_a_failure() {
            let empty = tempfile::tempdir().expect("an empty directory");
            assert!(!super::super::Clipboard::searching(empty.path().as_os_str()).copy("reply"));
        }

        #[test]
        fn a_tool_that_leaves_before_reading_is_a_failure_and_not_a_hang() {
            let tool = FakeTool::running("exit 0");
            // Far more than a pipe holds, so the write cannot be through before
            // the tool has gone: the broken pipe is an error here, not a signal
            // (the runtime ignores `SIGPIPE`), and an exit status of 0 does not
            // make a copy that never arrived a success.
            let text = "x".repeat(4 << 20);
            assert!(!tool.clipboard().copy(&text));
        }

        /// A report's path, as `/trace` would hand one over.
        const REPORT: &str = "/private/tmp/xfx-trace-2026-10-07-031245-0123456789ab.md";

        #[test]
        #[cfg(target_os = "macos")]
        fn a_file_copy_hands_the_tool_the_path_as_its_last_argument() {
            // Upstream's e2e reads the fixture's last argument and expects the
            // report's path (`tui-command-permissions.test.ts:1880-1881`).
            let tool = FakeTool::keeping();
            assert!(tool.clipboard().copy_file(std::path::Path::new(REPORT)));
            assert_eq!(tool.copied_file().as_deref(), Some(REPORT));
            assert_eq!(tool.copied(), None, "a file copy fed the text tool");
        }

        #[test]
        #[cfg(target_os = "macos")]
        fn a_file_copy_whose_tool_fails_or_is_missing_is_a_failure() {
            let tool = FakeTool::keeping();
            tool.fail();
            assert!(!tool.clipboard().copy_file(std::path::Path::new(REPORT)));
            assert_eq!(tool.copied_file(), None);
            let empty = tempfile::tempdir().expect("an empty directory");
            assert!(
                !super::super::Clipboard::searching(empty.path().as_os_str())
                    .copy_file(std::path::Path::new(REPORT))
            );
        }

        #[test]
        #[cfg(target_os = "macos")]
        fn a_file_copy_that_outlives_its_deadline_is_killed_and_a_failure() {
            // The deadline counts from the tool's start (`run`), and so does
            // this case's clock: the start itself -- which waits out any other
            // start in the process (`SPAWNING`) -- is in neither. Before, the
            // clock began ahead of the copy, so a slow start elsewhere could
            // use up its ten seconds (FLAKE-COPYEND r2).
            let tool = FakeTool::keeping();
            tool.hang();
            let copying = {
                let clipboard = tool
                    .clipboard()
                    .waiting(std::time::Duration::from_millis(200));
                std::thread::spawn(move || clipboard.copy_file(std::path::Path::new(REPORT)))
            };
            // A tool killed at its deadline before it got as far as saying
            // who it is leaves nothing to time from: the copy is over first.
            until(|| copying.is_finished() || tool.hung().is_some());
            let started = std::time::Instant::now();
            let pid = tool.hung();
            assert!(
                !copying.join().expect("the copy's thread"),
                "a copy past its deadline was a success"
            );
            assert!(
                started.elapsed() < std::time::Duration::from_secs(10),
                "the copy waited for a tool that never answered"
            );
            if let Some(pid) = pid {
                assert!(!FakeTool::alive(pid), "the tool outlived its deadline");
            }
        }

        /// Has `tool` hang under a deadline, and gives its process id. A machine
        /// so loaded that the tool is killed before it has said who it is does
        /// it again under a longer one.
        fn hung_within(tool: &FakeTool, hang: impl Fn(super::super::Clipboard)) -> i32 {
            for wait in [500, 2_000, 10_000] {
                hang(
                    tool.clipboard()
                        .waiting(std::time::Duration::from_millis(wait)),
                );
                if let Some(pid) = tool.hung() {
                    return pid;
                }
            }
            panic!("the tool never said who it is");
        }

        /// Waits, up to a minute, until `ready` says so: a fresh fake tool is
        /// assessed by macOS the first time it runs, slowly under load.
        fn until(ready: impl Fn() -> bool) {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while !ready() {
                assert!(std::time::Instant::now() < deadline, "never happened");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }

        /// Waits, up to a minute, for a copy's thread to be over, and fails
        /// naming the tool still running -- by `pid`, so a run that failed
        /// here can be cleaned up after.
        fn over_or_name(copying: &std::thread::JoinHandle<bool>, tool: Option<i32>, what: &str) {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while !copying.is_finished() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "{what} (tool pid {tool:?})"
                );
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }

        #[test]
        fn a_gate_nobody_opens_gives_up_and_says_so() {
            // A case whose tool waits at a gate the case never opens -- a start
            // that waits for its tool, an end that never kills it -- is over
            // when the gate gives up, and says why, rather than hanging
            // (FLAKE-COPYEND r2).
            let tool = FakeTool::running(&format!(
                "cat >/dev/null\necho $$ > \"${{0%/*}}/hung\"\n{}",
                FakeTool::gate_after(3)
            ));
            let copying = {
                let clipboard = tool.clipboard();
                std::thread::spawn(move || clipboard.copy("reply"))
            };
            until(|| tool.hung().is_some());
            over_or_name(&copying, tool.hung(), "the gate never gave up");
            assert!(
                !copying.join().expect("the copy's thread"),
                "a tool whose gate gave up was a success"
            );
            assert!(tool.gave_up(), "the gate gave up without saying so");
        }

        #[test]
        fn a_tool_at_its_gate_ends_itself_once_its_case_is_gone() {
            // A case that fails before it opens its tool's gate drops the
            // tool's directory on the way out; a tool still waiting there ends
            // rather than polling for ever (FLAKE-COPYEND r2).
            let tool = FakeTool::running(&format!(
                "cat >/dev/null\necho $$ > \"${{0%/*}}/hung\"\n{}",
                FakeTool::gate()
            ));
            let copying = {
                let clipboard = tool.clipboard();
                std::thread::spawn(move || clipboard.copy("reply"))
            };
            until(|| tool.hung().is_some());
            let pid = tool.hung().expect("the tool started");
            drop(tool);
            over_or_name(
                &copying,
                Some(pid),
                "the tool kept waiting at a gate whose case was gone",
            );
            assert!(
                !copying.join().expect("the copy's thread"),
                "a tool that left its gate was a success"
            );
            assert!(!FakeTool::alive(pid), "the tool outlived its case");
        }

        #[test]
        fn a_copy_given_up_from_another_thread_kills_its_tool_and_fails() {
            // What a session that is ending does with a copy still waiting on a
            // tool that will not exit (`crate::tui`'s `Errands`).
            let tool =
                FakeTool::running("cat >/dev/null\necho $$ > \"${0%/*}/hung\"\nexec sleep 30");
            let stop = super::super::Stop::default();
            let copying = {
                let (clipboard, stop) = (tool.clipboard(), stop.clone());
                std::thread::spawn(move || clipboard.copy_until("reply", &stop))
            };
            until(|| tool.hung().is_some());
            let pid = tool.hung().expect("the tool started");
            let started = std::time::Instant::now();
            stop.stop();
            assert!(
                !copying.join().expect("the copy's thread"),
                "a killed copy succeeded"
            );
            assert!(started.elapsed() < std::time::Duration::from_secs(5));
            assert!(!FakeTool::alive(pid), "the tool outlived the copy");
        }

        /// Runs `work` on a thread of its own while this case holds `stop`'s
        /// lock -- the one a started tool is handed over under -- and says
        /// what it returned.
        ///
        /// Work that starts its tool waits in the hand-over for as long as the
        /// case keeps the lock, so the tool always has the time to say it ran
        /// (`started`); work that refuses first never needs the lock and is
        /// done at once.
        fn held(
            stop: &super::super::Stop,
            started: impl Fn() -> bool,
            work: impl FnOnce(super::super::Stop) -> bool + Send + 'static,
        ) -> bool {
            let lock = stop.lock();
            let working = {
                let stop = stop.clone();
                std::thread::spawn(move || work(stop))
            };
            until(|| working.is_finished() || started());
            drop(lock);
            working.join().expect("the work's thread")
        }

        #[test]
        fn work_given_up_before_its_tool_starts_never_starts_it() {
            // Not started and then killed: a kill a moment after the start
            // still leaves the tool time to act, and on a Linux runner its
            // shell had made its file before the kill landed (PR #32). Held,
            // a tool that is started always gets that time.
            let tool = FakeTool::running("echo $$ > \"${0%/*}/hung\"\nexec cat >/dev/null");
            let stop = super::super::Stop::default();
            stop.stop();
            assert!(stop.stopped());
            let clipboard = tool.clipboard();
            assert!(!held(
                &stop,
                || tool.hung().is_some(),
                move |stop| clipboard.copy_until("reply", &stop)
            ));
            assert_eq!(tool.hung(), None, "a copy given up started its tool");
            // A tool of its own, so what the first copy did cannot answer for it.
            let tool = FakeTool::keeping();
            tool.hang();
            let clipboard = tool.clipboard();
            assert!(!held(
                &stop,
                || tool.hung().is_some(),
                move |stop| clipboard.copy_file_until(std::path::Path::new(REPORT), &stop)
            ));
            assert_eq!(tool.hung(), None, "a file copy given up started its tool");
        }

        #[test]
        fn work_already_given_up_refuses_without_waiting_on_another_start() {
            // A start waits for any other start in flight (`crate::process`'s
            // lock). Work given up before it got there is refused before
            // that wait, so a session's exit, which joins it with no limit
            // (`crate::tui`'s `Errands`), does not wait out another start.
            let tool = FakeTool::running("echo $$ > \"${0%/*}/hung\"\nexec cat >/dev/null");
            let stop = super::super::Stop::default();
            stop.stop();
            let starts = crate::process::hold_every_start();
            let copying = {
                let (clipboard, stop) = (tool.clipboard(), stop.clone());
                std::thread::spawn(move || clipboard.copy_until("reply", &stop))
            };
            until(|| copying.is_finished() || crate::process::has_arrived(copying.thread().id()));
            let refused_at_once = copying.is_finished();
            drop(starts);
            assert!(
                !copying.join().expect("the copy's thread"),
                "a copy given up succeeded"
            );
            assert!(
                refused_at_once,
                "work already given up waited on another start before it refused"
            );
            assert_eq!(tool.hung(), None, "a copy given up started its tool");
        }

        #[test]
        fn a_stop_that_lands_while_the_start_waits_on_another_never_starts_the_tool() {
            // The stop lands while the copy waits for another start to be
            // done. It is seen under the start lock, so the tool is refused,
            // not started and then killed. The case holds the hand-over lock
            // as well, so a tool that was started has the time to say so.
            let tool = FakeTool::running("echo $$ > \"${0%/*}/hung\"\nexec cat >/dev/null");
            let stop = super::super::Stop::default();
            let starts = crate::process::hold_every_start();
            let copying = {
                let (clipboard, stop) = (tool.clipboard(), stop.clone());
                std::thread::spawn(move || clipboard.copy_until("reply", &stop))
            };
            until(|| crate::process::has_arrived(copying.thread().id()));
            stop.stop();
            let hand_over = stop.lock();
            drop(starts);
            until(|| copying.is_finished() || tool.hung().is_some());
            drop(hand_over);
            assert!(
                !copying.join().expect("the copy's thread"),
                "a copy given up succeeded"
            );
            assert_eq!(
                tool.hung(),
                None,
                "a copy given up in its wait for the start lock started its tool"
            );
        }

        #[test]
        fn a_stop_that_lands_after_the_tool_starts_still_kills_it() {
            // Between the start and the hand-over: the look before the start
            // has passed, so it is the hand-over's own look that catches it.
            let tool = FakeTool::running("echo $$ > \"${0%/*}/hung\"\nexec cat >/dev/null");
            let stop = super::super::Stop::default();
            let lock = stop.lock();
            let copying = {
                let (clipboard, stop) = (tool.clipboard(), stop.clone());
                std::thread::spawn(move || clipboard.copy_until("reply", &stop))
            };
            until(|| tool.hung().is_some());
            let pid = tool.hung().expect("the tool started");
            // It gives the copy up, then waits for the lock this case holds.
            let stopping = {
                let stop = stop.clone();
                std::thread::spawn(move || stop.stop())
            };
            until(|| stop.stopped());
            drop(lock);
            stopping.join().expect("the stop's thread");
            assert!(
                !copying.join().expect("the copy's thread"),
                "a copy given up succeeded"
            );
            assert!(!FakeTool::alive(pid), "the tool outlived the copy");
        }

        #[test]
        #[cfg(target_os = "macos")]
        fn a_file_copy_given_up_kills_its_tool_long_before_its_deadline() {
            let tool = FakeTool::keeping();
            tool.hang();
            let stop = super::super::Stop::default();
            let copying = {
                let (clipboard, stop) = (tool.clipboard(), stop.clone());
                std::thread::spawn(move || {
                    clipboard.copy_file_until(std::path::Path::new(REPORT), &stop)
                })
            };
            until(|| tool.hung().is_some());
            let pid = tool.hung().expect("the tool started");
            stop.stop();
            assert!(!copying.join().expect("the copy's thread"));
            assert!(!FakeTool::alive(pid), "the tool outlived the copy");
        }

        #[test]
        #[cfg(not(target_os = "macos"))]
        fn a_file_copy_off_macos_runs_nothing_and_is_not_a_success() {
            // `copy_file_to_clipboard` returns false before it spawns anything
            // on any other system (`native.zig:176`).
            let tool = FakeTool::keeping();
            assert!(!tool.clipboard().copy_file(std::path::Path::new(REPORT)));
            assert_eq!(tool.copied_file(), None, "a tool was run");
        }

        #[test]
        #[cfg(target_os = "macos")]
        fn a_file_copy_given_up_while_its_tool_starts_fails_though_the_tool_finished() {
            // The hand-over's own look at the stop, and nothing else. The tool
            // has exited 0 before it is handed over, so `settle` would call the
            // copy a success, and the stop finds no tool to kill. The stop is
            // given up before the lock is let go, so whichever of the stop and
            // the hand-over takes the lock first, the hand-over sees it. macOS
            // only: elsewhere a file copy starts nothing, and a text copy's
            // write to a tool that has gone fails it anyway.
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().expect("a directory");
            let shim = dir.path().join("osascript");
            std::fs::write(&shim, "#!/bin/sh\necho $$ > \"${0%/*}/ran\"\n").expect("a shim");
            std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755))
                .expect("executable");
            let ran = || {
                std::fs::read_to_string(dir.path().join("ran"))
                    .ok()
                    .and_then(|pid| pid.trim().parse::<i32>().ok())
            };
            let clipboard =
                super::super::Clipboard::searching(format!("{}:/bin", dir.path().display()))
                    .waiting(std::time::Duration::from_secs(60));
            let stop = super::super::Stop::default();
            let lock = stop.lock();
            let copying = {
                let stop = stop.clone();
                std::thread::spawn(move || {
                    clipboard.copy_file_until(std::path::Path::new(REPORT), &stop)
                })
            };
            until(|| ran().is_some());
            let pid = rustix::process::Pid::from_raw(ran().expect("the tool started"))
                .expect("a process id");
            // Exited and not reaped: only the copy reaps it, after the lock.
            until(|| {
                rustix::process::waitid(
                    rustix::process::WaitId::Pid(pid),
                    rustix::process::WaitIdOptions::EXITED
                        | rustix::process::WaitIdOptions::NOWAIT
                        | rustix::process::WaitIdOptions::NOHANG,
                )
                .is_ok_and(|status| status.is_some())
            });
            let stopping = {
                let stop = stop.clone();
                std::thread::spawn(move || stop.stop())
            };
            until(|| stop.stopped());
            drop(lock);
            stopping.join().expect("the stop's thread");
            assert!(
                !copying.join().expect("the copy's thread"),
                "a file copy given up while its tool started was a success"
            );
        }
    }
}

/// A clipboard tool for a test to run instead of the user's.
#[cfg(all(test, unix))]
pub(crate) mod fake {
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    use super::Clipboard;

    /// One directory holding a `pbcopy`, a `pbpaste` and an `xclip` that are the
    /// same script, so a case reads the same whichever system runs it -- and an
    /// `osascript` for a file copy, which keeps the path it was given
    /// ([`Self::copied_file`]).
    pub(crate) struct FakeTool {
        dir: tempfile::TempDir,
    }

    impl FakeTool {
        /// A tool that keeps what it was fed ([`Self::copied`]), or reads it
        /// and exits 1 once [`Self::fail`] has been called.
        pub(crate) fn keeping() -> Self {
            Self::running(concat!(
                "if [ -f \"${0%/*}/fail\" ]; then cat >/dev/null; exit 1; fi\n",
                "cat > \"${0%/*}/copied\"",
            ))
        }

        /// A tool that runs `body` under `/bin/sh`.
        pub(crate) fn running(body: &str) -> Self {
            let dir = tempfile::tempdir().expect("a directory for the fake tools");
            for tool in ["pbcopy", "pbpaste", "xclip"] {
                let path = dir.path().join(tool);
                std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write a fake tool");
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                    .expect("make it executable");
            }
            // The file copy's tool takes the path as its last argument, as
            // upstream's own fixture reads it
            // (`tests/e2e/tui-command-permissions.test.ts:1842-1845`); `exec`
            // so a deadline's kill reaches the `sleep` and leaves nothing.
            let osascript = dir.path().join("osascript");
            let body = format!(
                concat!(
                    "#!/bin/sh\n",
                    "if [ -f \"${{0%/*}}/fail\" ]; then exit 1; fi\n",
                    "if [ -f \"${{0%/*}}/hang\" ]; then echo $$ > \"${{0%/*}}/hung\"; exec sleep 30; fi\n",
                    "if [ -f \"${{0%/*}}/gated\" ]; then\n",
                    "echo $$ > \"${{0%/*}}/hung\"\n",
                    "{gate}",
                    "fi\n",
                    "for arg in \"$@\"; do last=$arg; done\n",
                    "printf '%s' \"$last\" > \"${{0%/*}}/copied-file\"\n",
                ),
                gate = Self::gate()
            );
            std::fs::write(&osascript, body).expect("write a fake osascript");
            std::fs::set_permissions(&osascript, std::fs::Permissions::from_mode(0o755))
                .expect("make it executable");
            Self { dir }
        }

        /// The clipboard that finds this tool: its directory, then `/bin` for
        /// the `sh` and `cat` it runs -- and not `/usr/bin`, where macOS keeps
        /// the real `pbcopy`.
        ///
        /// A file copy gets a minute rather than five seconds: a deadline is
        /// what a case about the deadline sets ([`Clipboard::waiting`]), and
        /// every other case is about what the copy did, not how fast a loaded
        /// machine ran it. macOS assesses an executable the first time it
        /// runs -- 0.5 to 2.4 s for a fresh script on an idle machine, past
        /// five under the suite's load -- and each fake here is fresh.
        pub(crate) fn clipboard(&self) -> Clipboard {
            Clipboard::searching(format!("{}:/bin", self.dir.path().display()))
                .waiting(std::time::Duration::from_secs(60))
        }

        /// A clipboard holding `image`: an `osascript` that writes it to the
        /// file its script names (`POSIX file "<path>"`) and an `xclip` that
        /// prints it, so a case reads the same on either system. With no
        /// image, both exit 1 -- a clipboard that holds none. Its text is
        /// what [`Self::hold_text`] says: with none, `pbpaste` prints nothing
        /// and `xclip` says that there is no such target, as the real ones do.
        pub(crate) fn holding(image: Option<&[u8]>) -> Self {
            let dir = tempfile::tempdir().expect("a directory for the fake tools");
            let held = dir.path().join("held");
            if let Some(image) = image {
                std::fs::write(&held, image).expect("the clipboard's image");
            }
            // The path is cut out of the script with the shell's own
            // expansions, so the fake needs nothing but `cat` from `/bin`.
            let osascript = format!(
                "[ -f '{held}' ] || exit 1\n\
                 out=${{2#*POSIX file \\\"}}\n\
                 out=${{out%%\\\"*}}\n\
                 cat '{held}' > \"$out\"\n",
                held = held.display()
            );
            let xclip = format!(
                "case \"$*\" in\n\
                 *image/png*) [ -f '{held}' ] || exit 1; cat '{held}';;\n\
                 *) [ -f \"${{0%/*}}/text\" ] || {{ echo 'Error: target STRING not available' >&2; exit 1; }}\n\
                 cat \"${{0%/*}}/text\";;\n\
                 esac\n",
                held = held.display()
            );
            let pbpaste = "[ ! -f \"${0%/*}/text\" ] || cat \"${0%/*}/text\"\n".to_string();
            for (tool, body) in [
                ("osascript", osascript),
                ("xclip", xclip),
                ("pbpaste", pbpaste),
            ] {
                let path = dir.path().join(tool);
                std::fs::write(&path, format!("#!/bin/sh\n{body}")).expect("write a fake tool");
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                    .expect("make it executable");
            }
            Self { dir }
        }

        /// Puts `text` on a clipboard made by [`Self::holding`].
        pub(crate) fn hold_text(&self, text: &[u8]) {
            std::fs::write(self.path("text"), text).expect("the clipboard's text");
        }

        /// What the tool was last fed, or `None` when it has kept nothing.
        pub(crate) fn copied(&self) -> Option<Vec<u8>> {
            std::fs::read(self.path("copied")).ok()
        }

        /// The path the file copy's tool was last given, or `None` when it
        /// has been given none.
        pub(crate) fn copied_file(&self) -> Option<String> {
            std::fs::read_to_string(self.path("copied-file")).ok()
        }

        /// Makes every copy from now on exit 1.
        pub(crate) fn fail(&self) {
            std::fs::write(self.path("fail"), "").expect("arm the failure");
        }

        /// Lines of a tool's body that wait, polling, until [`Self::open`]
        /// is called: what comes after them runs at a point in the case's
        /// order of events rather than after a second count.
        ///
        /// A wait nobody ends is not a hang. The tool gives up after
        /// [`Self::GATE_LOOKS`] looks, says so ([`Self::gave_up`]) and exits
        /// 1, so a case that never opens its gate -- a start that waits for
        /// its tool, an end that never kills it -- fails rather than waits
        /// for ever. And it ends as soon as its directory is gone: a case
        /// that failed, or a test binary killed, leaves no tool polling.
        pub(crate) fn gate() -> String {
            Self::gate_after(Self::GATE_LOOKS)
        }

        /// How many times a tool looks for its gate before it gives up. Each
        /// look sleeps 0.01 s, so at least two minutes: past the minute a
        /// case gives a tool to start or to answer (`START_PATIENCE`,
        /// `crate::tui::copy`'s `LOADED`), whose watchdogs open a gate
        /// first.
        pub(crate) const GATE_LOOKS: u32 = 12_000;

        /// [`Self::gate`], giving up after `looks` looks.
        pub(crate) fn gate_after(looks: u32) -> String {
            format!(
                concat!(
                    "n=0\n",
                    "until [ -f \"${{0%/*}}/open\" ]; do\n",
                    "  [ -d \"${{0%/*}}\" ] || exit 1\n",
                    "  [ \"$n\" -lt {looks} ] || {{ : > \"${{0%/*}}/gave-up\"; exit 1; }}\n",
                    "  n=$((n + 1))\n",
                    "  sleep 0.01\n",
                    "done\n",
                ),
                looks = looks
            )
        }

        /// Whether a tool gave up waiting at its gate ([`Self::gate`]):
        /// nobody opened it in [`Self::GATE_LOOKS`] looks.
        pub(crate) fn gave_up(&self) -> bool {
            self.path("gave-up").exists()
        }

        /// Lets every tool waiting at [`Self::gate`] go on.
        pub(crate) fn open(&self) {
            std::fs::write(self.path("open"), "").expect("open the gate");
        }

        /// Makes every file copy from now on wait far past any deadline.
        pub(crate) fn hang(&self) {
            std::fs::write(self.path("hang"), "").expect("arm the wait");
        }

        /// Makes every file copy from now on say who it is ([`Self::hung`])
        /// and wait at the gate ([`Self::gate`]) before it keeps its path.
        pub(crate) fn gate_file_copies(&self) {
            std::fs::write(self.path("gated"), "").expect("arm the gate");
        }

        /// The process id of the last tool that hung -- a file copy armed
        /// with [`Self::hang`], or a tool whose body writes `$$` to `hung`
        /// before it waits -- once it has started.
        pub(crate) fn hung(&self) -> Option<i32> {
            std::fs::read_to_string(self.path("hung"))
                .ok()
                .and_then(|pid| pid.trim().parse().ok())
        }

        /// Whether process `pid` still exists.
        pub(crate) fn alive(pid: i32) -> bool {
            rustix::process::Pid::from_raw(pid)
                .is_some_and(|pid| rustix::process::test_kill_process(pid).is_ok())
        }

        pub(crate) fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }
    }
}
