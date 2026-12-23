//! The durable session store: an append-only log, a published boundary, and the
//! projections rebuilt from them.
//!
//! # The one rule
//!
//! **A reader believes the manifest, and nothing past it.** Writing is two
//! steps that cannot be reordered:
//!
//! 1. append one encoded frame to `events.jsonl`, flush it, and `fsync` it;
//! 2. atomically replace `session.json` with a manifest naming the exact byte
//!    count and SHA-256 of the log it just made durable.
//!
//! Between those two steps the new bytes exist and are not yet true. A crash
//! there leaves a *tail*: bytes past the published boundary. Every reader stops
//! at the boundary, so the tail is invisible whether it is a well-formed event,
//! a half-written line, or garbage. A writer removes it, because a writer is
//! about to append and two truths cannot share one offset
//! (`vercel-labs/fx@580a0c5d src/core/session/session_log.zig:2185-2195`,
//! `src/core/session/session_projection.zig:248-256`).
//!
//! Everything else fails closed. A sequence gap, a repeated event id, a digest
//! that does not match, a boundary past the end of the file, a manifest whose
//! summary disagrees with the log it claims to describe, or a session id that
//! could name a path outside the store are all refusals with names -- never a
//! best-effort partial read, because a partial conversation resumed as if it
//! were whole is worse than no conversation at all.
//!
//! # Projections
//!
//! The manifest is a rebuildable projection of the log, and the listing is a
//! projection of the manifests. Nothing in a projection is authoritative: the
//! log is. That is why [`SessionStore::detail`] replays and cross-checks, while
//! [`SessionStore::list`] can reuse stamped summaries. It falls back to the
//! published manifest and reports skipped entries rather than failing a listing.

use std::collections::{BTreeSet, VecDeque};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
// Only the `flock` grace period measures time, and only unix has `flock`.
#[cfg(unix)]
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::agent::TurnJournal;
use crate::config::PermissionMode;
use crate::gateway::protocol::{Message, ResultStatus, ToolCall};
use crate::permission::Grant;
use crate::provider::Wire;

use folder::Standing;
pub use folder::{Elsewhere, Moved};

use super::event::{
    new_identifier, system_now_ms, EventEnvelope, ModelCall, RecordedImage, RecordedToolCall,
    SessionEvent, SteerSource, TurnConclusion, EVENT_SCHEMA_VERSION,
};

/// The directory beside a session's log that holds the copies of its images.
pub const IMAGES_DIR: &str = "images";

/// The directory holding every session, under the profile home.
pub const SESSIONS_DIR_NAME: &str = "sessions";

/// The canonical event log of one session.
pub const EVENTS_FILE: &str = "events.jsonl";

/// The manifest that publishes a boundary in that log.
pub const MANIFEST_FILE: &str = "session.json";

/// The manifest schema this build writes and reads.
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;

/// The storage format the manifest names, so a future format is refused rather
/// than misread (`session_projection.zig:91`).
pub const STORAGE_FORMAT: &str = "event_log_v1";

/// The most characters a session id may have.
const MAX_SESSION_ID_BYTES: usize = 64;

/// How much of a log's end an opened session holds in memory
/// (`max_open_cycle_bytes_default`, `src/core/session/session_adapter.zig`,
/// `vercel-labs/fx` v0.0.21). A log has no size of its own to stop at.
const LOADED_BYTES: u64 = 20 * 1024 * 1024;

/// What the model reads in place of the turns an open left in the log
/// (`open_cut_model_note`).
pub(crate) const NOT_LOADED: &str = "Older turns of this conversation were not loaded because \
they are too large. Ask the person if you need them.";

/// What the person reads of the same (`open_cut_notice`).
pub(crate) const TOO_LARGE_TO_LOAD: &str = "This session is too large to load whole: xfx shows \
the newest 20 MB of turns. Older turns stay saved.";

/// The same where no turn is shown: what `ask` says of what the model has.
pub(crate) const NOT_ALL_READ: &str = "This session is too large to load whole: the model reads \
the newest 20 MB of turns. Older turns stay saved.";

/// The most bytes a manifest may occupy (`session_projection.zig:11`).
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;

/// How many sessions a listing shows when the caller does not say.
pub const DEFAULT_LIST_LIMIT: usize = 20;

/// The most a listing will ever show, however large a limit is asked for.
pub const MAX_LIST_LIMIT: usize = 200;

/// The most directory entries one listing will consider.
const MAX_SCANNED_SESSIONS: usize = 5_000;

/// The most words of a prompt a derived title keeps (`max_title_words`,
/// `vercel-labs/fx@c1db9191 src/core/session/session_display_metadata.zig:11`).
const MAX_TITLE_WORDS: usize = 8;

/// The most bytes any session title has (`max_title_bytes`,
/// `vercel-labs/fx@c1db9191 src/core/session/session_display_metadata.zig:12`):
/// one a prompt gives, which is clipped to it ([`title_of`]), and one the user
/// chose, which is refused past it rather than clipped ([`validate_title`]).
pub const MAX_RENAMED_TITLE_BYTES: usize = 240;

/// The tail every staged manifest name ends in, so a leftover one is
/// recognizable as xfx's and never mistaken for session state.
pub const STAGE_SUFFIX: &str = ".staged";

// ---------------------------------------------------------------------------
// identity
// ---------------------------------------------------------------------------

/// A session id that has been proven safe to use as a directory name.
///
/// It can only be built by [`SessionId::parse`] or [`SessionId::generate`], so a
/// value of this type is itself the proof that joining it onto the sessions
/// directory cannot escape it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionId(String);

impl SessionId {
    /// Accepts `[A-Za-z0-9_-]{1,64}` and nothing else.
    ///
    /// The charset is deliberately smaller than "what a filesystem allows". A
    /// separator, a dot, a tilde, or a space each have a meaning to some layer
    /// between here and the disk, and none of them buy anything an id needs.
    pub fn parse(raw: &str) -> Result<Self, SessionError> {
        let unsafe_id = |detail: &'static str| SessionError::UnsafeId {
            requested: raw.to_string(),
            detail,
        };
        if raw.is_empty() {
            return Err(unsafe_id("a session id must not be empty"));
        }
        if raw.len() > MAX_SESSION_ID_BYTES {
            return Err(unsafe_id("a session id is at most 64 characters"));
        }
        if !raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        {
            return Err(unsafe_id(
                "a session id may only contain letters, digits, `-`, and `_`",
            ));
        }
        Ok(Self(raw.to_string()))
    }

    /// A fresh id: the creation time, then random bytes.
    ///
    /// The time prefix makes a directory listing sort chronologically, which is
    /// a convenience for a human reading the store by hand. It is not relied on:
    /// ordering comes from the manifest.
    pub fn generate() -> Self {
        let now = system_now_ms().max(0) as u64;
        Self(format!("{now:013}-{}", &new_identifier()[..16]))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Which session a command is talking about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selector {
    /// The most recent session of the current workspace. Never another one.
    Last,
    /// Exactly this session, wherever it is bound.
    Id(SessionId),
}

impl Selector {
    /// Parses the `<last|id>` grammar shared by `session` and `ask --resume`.
    pub fn parse(raw: &str) -> Result<Self, SessionError> {
        if raw == "last" {
            return Ok(Self::Last);
        }
        Ok(Self::Id(SessionId::parse(raw)?))
    }

    /// How a diagnostic names what the caller asked for.
    pub fn describe(&self) -> String {
        match self {
            Self::Last => "the most recent session of this workspace".to_string(),
            Self::Id(id) => format!("session `{id}`"),
        }
    }
}

// ---------------------------------------------------------------------------
// failures
// ---------------------------------------------------------------------------

/// Why a session operation could not be completed.
///
/// The `Display` text is what the user sees, so each variant says what happened
/// and, where there is one, what to do instead.
#[derive(Debug)]
pub enum SessionError {
    /// The requested id could name something other than a session directory.
    UnsafeId {
        requested: String,
        detail: &'static str,
    },
    /// A session with this id already exists; ids are claimed once.
    AlreadyExists { id: String },
    /// There is no such session.
    NoSession { detail: String },
    /// The session exists and cannot be trusted.
    Corrupt { id: String, detail: String },
    /// A prompt image's saved copy is not there or not a regular file, or its
    /// folder cannot be read: `error` is upstream's for the same session,
    /// which reads every prompt image's blob as it reads the conversation,
    /// `InvalidSessionFormat` or `Io` ([`read_snapshots`]).
    Unreadable { id: String, error: &'static str },
    /// The session works in another folder than this one, `here`, and that
    /// folder still exists: opening it here is the person's to say
    /// ([`Elsewhere`]).
    OtherFolder {
        session: Box<SessionSummary>,
        here: String,
    },
    /// Another process holds this session open for writing.
    ///
    /// Distinct from [`Self::Corrupt`] on purpose: nothing is wrong with the
    /// session, and the right thing to do is wait or use another one.
    Busy { id: String },
    /// The log is not the length the open session believes it is, so someone
    /// else changed it underneath this writer.
    ///
    /// Refused rather than reconciled: writing at an offset that no longer means
    /// what it meant would interleave two conversations into one log.
    LogDiverged {
        id: String,
        expected: u64,
        actual: u64,
    },
    /// A file that must be private to its owner is not.
    InsecurePermissions { path: PathBuf, mode: u32 },
    /// A directory the store lives in is not a plain, private, owned directory.
    ///
    /// Separate from [`Self::InsecurePermissions`] because the consequence is
    /// different: a symlinked or foreign-owned `~/.xfx` does not leak one file,
    /// it redirects or exposes the whole store.
    InsecureParent { path: PathBuf, detail: String },
    /// A fork was asked for at a point the session does not have: before a
    /// turn 0, past its turns, or keeping a turn that has not ended
    /// (upstream's `InvalidForkPoint`, `vercel-labs/fx@481104fd
    /// src/core/session_manager/session.zig:1708`).
    InvalidForkPoint { id: String, detail: String },
    /// The store cannot be used at all: no home directory, or a read-only store
    /// asked to write.
    Unavailable { detail: String },
    /// The filesystem refused.
    Io { path: PathBuf, source: io::Error },
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsafeId { requested, detail } => {
                write!(f, "`{requested}` is not a usable session id: {detail}")
            }
            Self::AlreadyExists { id } => write!(f, "session `{id}` already exists"),
            Self::NoSession { detail } => write!(f, "{detail}"),
            // The detail quotes what the session's files say -- a model, a
            // workspace, a permission mode -- and is printed to a terminal
            // (`tui::fail`, the binary's `fail`), so it is said on one line
            // with every control character a space.
            Self::Corrupt { id, detail } => write!(
                f,
                "session `{id}` cannot be trusted and was not read: {}",
                crate::output::safe_one_line(detail, usize::MAX)
            ),
            // Upstream says `saved session is unreadable` for the first and
            // prints the name of the other, `fx: io`
            // (`app_entry_runtime.zig:278-301@481104fd`). Both are about the
            // session's images here, so both say so. `--json` keeps the name.
            Self::Unreadable { id, error } => {
                let why = match *error {
                    "InvalidSessionFormat" => "an image it holds is missing from",
                    _ => "xfx cannot read the images in",
                };
                write!(
                    f,
                    "session `{id}` cannot be opened: {why} its `images` folder"
                )
            }
            // The folder is a file's words, said as `Corrupt`'s detail is.
            Self::OtherFolder { session, here } => {
                let theirs = crate::output::safe_one_line(&session.workspace_root, usize::MAX);
                let id = &session.id;
                write!(
                    f,
                    "session `{id}` works in {theirs}, and this is {here}; run it from {theirs}, \
                     or open the session here with `xfx --resume {id}`"
                )
            }
            Self::Busy { id } => write!(
                f,
                "session `{id}` is already open for writing by another xfx process; \
                 finish or stop that turn first, or start a new session"
            ),
            Self::LogDiverged {
                id,
                expected,
                actual,
            } => write!(
                f,
                "session `{id}` was {expected} bytes when xfx opened it and is {actual} now, \
                 so something else is writing to it; this turn was not recorded"
            ),
            Self::InsecurePermissions { path, mode } => write!(
                f,
                "{} is mode {mode:o}, but session state must be private to its owner; \
                 xfx will not write through a file other accounts can read",
                path.display()
            ),
            Self::InsecureParent { path, detail } => {
                f.write_str(&crate::profile_home::refusal(path, detail))
            }
            Self::InvalidForkPoint { id, detail } => {
                write!(f, "session `{id}` cannot be forked there: {detail}")
            }
            Self::Unavailable { detail } => write!(f, "{detail}"),
            Self::Io { path, source } => write!(f, "cannot use {}: {source}", path.display()),
        }
    }
}

impl std::error::Error for SessionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

fn io_error(path: &Path, source: io::Error) -> SessionError {
    SessionError::Io {
        path: path.to_path_buf(),
        source,
    }
}

// ---------------------------------------------------------------------------
// time
// ---------------------------------------------------------------------------

/// Where an event's timestamp comes from.
///
/// [`Clock::manual`] exists so a test can order two sessions deterministically
/// instead of sleeping. Nothing in the product builds one: [`SessionStore::open`]
/// and [`SessionStore::read_only`] both start from [`Clock::system`].
#[derive(Debug, Clone)]
pub struct Clock(ClockKind);

#[derive(Debug, Clone)]
enum ClockKind {
    System,
    Manual(Arc<AtomicI64>),
}

impl Clock {
    pub fn system() -> Self {
        Self(ClockKind::System)
    }

    /// A clock that only moves when a test moves it.
    pub fn manual(start_ms: i64) -> Self {
        Self(ClockKind::Manual(Arc::new(AtomicI64::new(start_ms))))
    }

    /// Moves a manual clock. A system clock ignores this.
    pub fn set(&self, ms: i64) {
        if let ClockKind::Manual(value) = &self.0 {
            value.store(ms, Ordering::SeqCst);
        }
    }

    pub fn now_ms(&self) -> i64 {
        match &self.0 {
            ClockKind::System => system_now_ms(),
            ClockKind::Manual(value) => value.load(Ordering::SeqCst),
        }
    }
}

impl Default for Clock {
    fn default() -> Self {
        Self::system()
    }
}

// ---------------------------------------------------------------------------
// the replayed state
// ---------------------------------------------------------------------------

/// One step inside a turn, in the order it happened.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum TurnStep {
    Assistant {
        text: String,
        tool_calls: Vec<RecordedToolCall>,
        /// Anthropic Messages content blocks, verbatim, in arrival order.
        ///
        /// **Only ever written by the `anthropic_messages` wire** -- which is
        /// why an older record that has it can only have come from that wire,
        /// and why a second wire's replay state does not go here. Anthropic
        /// signs its reasoning blocks and verifies the signature when they come
        /// back in a continuation, so a rebuilt-from-text assistant turn is a
        /// 400 at the next step: xfx cannot reconstruct a signature it did not
        /// keep. Never displayed by any renderer; it exists to go back on the
        /// wire, and it can be large.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        raw_content: Vec<serde_json::Value>,
        /// OpenAI Responses replay items (`reasoning` with `encrypted_content`),
        /// verbatim, in arrival order.
        ///
        /// Disjoint from `raw_content` by construction: a turn writes at most
        /// one of the two. A separate field rather than a tagged shared one,
        /// because a tag's compatibility argument is **syntactic only** -- an
        /// older binary ignores an unknown tag, finds a non-empty `raw_content`,
        /// concludes "Anthropic blocks", and replays Responses items onto the
        /// Messages wire. Separated storage makes that binary see nothing at all
        /// and rebuild from text: degraded, never mis-wired.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        responses_state: Vec<serde_json::Value>,
        /// Which wire *and which authority* produced the state above.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wire: Option<crate::provider::Wire>,
        /// The model that produced the state above: the one the record names
        /// ([`SessionEvent::AssistantMessage`]'s `model`), or for an older
        /// record that names none, the model the log had in force when it was
        /// written -- the session's own, which every model change is written
        /// into before the next request. `None` beside no state.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    ToolResult {
        call_id: String,
        tool: String,
        ok: bool,
        output: String,
        /// The images the result carried (`tool_images_attached`).
        #[serde(skip_serializing_if = "Vec::is_empty")]
        images: Vec<TurnImage>,
        /// What the row said beyond `ok` ([`super::event::ToolEnding`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ending: Option<super::event::ToolEnding>,
        /// The lines a change added and removed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lines: Option<super::event::LineCounts>,
        /// The change, as its review showed it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        change: Option<super::event::RecordedChange>,
    },
    /// What the user said when they answered the approval `call_id` needed.
    ///
    /// A step of the open turn rather than a turn of its own: a user message
    /// opens a turn here, and one opened mid-batch would leave the results still
    /// to come with no call ahead of them.
    ToolFeedback { call_id: String, text: String },
    /// A prompt the person sent into the turn while it ran
    /// ([`SessionEvent::Steered`]), in the words they typed -- or xfx's own
    /// words to go on with a goal, which only the model is told.
    Steered {
        text: String,
        #[serde(default, skip_serializing_if = "SteerSource::is_user")]
        source: SteerSource,
    },
}

/// What the model is told after a turn that did not finish, before the next
/// prompt (`interrupted_turn_context`, `vercel-labs/fx@c1db9191
/// src/core/session/session.zig:52-56`).
pub const TURN_ABORTED: &str = "<turn_aborted>\nThe previous turn ended before completion. \
Any tools or commands may have partially executed. Do not continue this request unless the \
user explicitly asks to continue.\n</turn_aborted>";

/// What closes the answer of a turn that did not finish
/// (`interrupted_before_completion_output`, `session.zig:63`).
pub const ENDED_BEFORE_COMPLETION: &str = "The previous response ended before completion.";

/// What a call its turn stopped under is answered with (`aborted_tool_output`,
/// `session.zig:64`) -- the same words a question the user cancelled answers
/// with, so there is one copy of them.
pub const ABORTED_TOOL_OUTPUT: &str = crate::tools::question::ABORTED_OUTPUT;

/// A history rebuilt for one active wire, its images read from the session's
/// copies as a turn's request is built.
///
/// Nothing in it is said to the screen. A reasoning state left behind for
/// another provider or model is dropped without a word, as upstream drops it
/// (`projectProviderReplay`, `types.zig:1668-1682@481104fd`); a tool's image
/// that cannot go is told to the model in front of its result, as upstream
/// tells it ([`turn_messages`]); and a prompt image's copy is read again by
/// every request, which fails when its bytes are not the ones recorded
/// ([`CopiesChecked`]).
#[derive(Debug, Clone, PartialEq)]
pub struct ReplayedHistory {
    pub messages: Vec<Message>,
    /// The copies beside the log the prompt images were read from.
    pub copies: Vec<SavedCopy>,
}

/// A prompt image's copy beside the log, and what it was recorded as.
#[derive(Debug, Clone, PartialEq)]
pub struct SavedCopy {
    path: Arc<Path>,
    sha256: String,
    size: u64,
}

/// One byte past the most one image may be in a request
/// ([`crate::image::fits_encoded`]): as far as the history reads a copy, enough
/// for its header, and to see it is past.
const PAST_A_REQUEST: u64 = (crate::image::MAX_ENCODED_BYTES / 4 * 3 + 1) as u64;

/// What a request a prompt image's changed copy is part of fails with:
/// upstream's name for bytes that are not the digest's (`loadVerifiedSnapshot`,
/// `image_attachments.zig:1260-1320@481104fd`).
pub const COPY_CHANGED: &str = "ImageSnapshotCorrupt";

/// `inner`, every request it is asked projected first as upstream projects
/// each one: each image in it read from a [`SavedCopy`] is opened again. One
/// that cannot be opened, or whose size is now past what one request carries,
/// is left out with upstream's note -- its pixel size as the turn first read
/// it -- and the request goes (`withholdOversizedAttachments`,
/// `attachmentRawBytes`, `image_attachments.zig:805-850@481104fd`,
/// `:1011-1045`, from `orchestrator.zig:7612-7632`). Any other is read to its
/// end, as upstream's `loadVerifiedSnapshot` reads it, and only the bytes just
/// checked are sent. The request fails with upstream's error otherwise
/// (`:1260-1320`, a `try` from `vercel_protocol.zig:873-890` and
/// `orchestrator.zig:7712-7716`): `ImageTooLarge` for a copy past the limit
/// when it is read, [`COPY_CHANGED`] for bytes that are not the digest's, and
/// `ReadFailed` for a read that fails. No byte the history read is ever sent.
/// It is built after the turn's prompt is recorded, as upstream's
/// (`p5-image-loss-changed`), so that turn stays in the log.
pub struct CopiesChecked<'a> {
    pub inner: &'a dyn crate::gateway::Provider,
    pub copies: Vec<SavedCopy>,
    /// The name a request was failed with, for `ask` to print it as
    /// upstream's does.
    pub failed: std::rc::Rc<std::cell::Cell<Option<&'static str>>>,
}

/// A test's hand between a copy's open and its read in [`CopiesChecked`]: what
/// the file does then -- grows, or cannot be read -- is the read's to find.
#[cfg(test)]
type BeforeTheRead = Box<dyn FnMut(&Path, &mut File)>;

#[cfg(test)]
thread_local! {
    static BEFORE_THE_READ: std::cell::RefCell<Option<BeforeTheRead>> =
        const { std::cell::RefCell::new(None) };
}

#[async_trait::async_trait(?Send)]
impl crate::gateway::Provider for CopiesChecked<'_> {
    async fn stream(
        &self,
        request: &crate::gateway::protocol::CompletionRequest,
        deltas: &mut dyn crate::gateway::DeltaSink,
    ) -> Result<crate::gateway::protocol::Completion, crate::gateway::ProviderError> {
        use crate::gateway::protocol::ContentPart;
        let copied = |part: &ContentPart| {
            matches!(part, ContentPart::Image { saved: Some(saved), .. }
                if self.copies.iter().any(|copy| copy.path == *saved))
        };
        if !request
            .messages
            .iter()
            .flat_map(|message| &message.content)
            .any(copied)
        {
            return self.inner.stream(request, deltas).await;
        }
        let limit = crate::image::request_max_dimension(crate::image::count(&request.messages));
        let mut fresh = request.clone();
        for message in &mut fresh.messages {
            let mut notes = String::new();
            let mut failed = None;
            message.content.retain_mut(|part| {
                let ContentPart::Image {
                    id,
                    media_type,
                    data,
                    saved: Some(saved),
                } = part
                else {
                    return true;
                };
                let Some(copy) = self.copies.iter().find(|copy| copy.path == *saved) else {
                    return true;
                };
                // What the history read gives the note its pixel size, and
                // goes no further: only bytes this request checks are sent.
                let size = crate::image::dimensions(data);
                *data = Arc::from(Vec::new());
                let opened = open_copy(saved).ok().filter(|(_, length)| {
                    usize::try_from(*length).is_ok_and(crate::image::fits_encoded)
                });
                let Some((file, length)) = opened else {
                    notes.push_str(&crate::image::withheld_note(
                        *id,
                        *media_type,
                        size,
                        limit,
                        Some(saved),
                    ));
                    return false;
                };
                if length != copy.size {
                    failed = Some(COPY_CHANGED);
                    return true;
                }
                #[cfg(test)]
                let mut file = file;
                #[cfg(test)]
                BEFORE_THE_READ.with(|hook| {
                    if let Some(hook) = hook.borrow_mut().as_mut() {
                        hook(saved, &mut file);
                    }
                });
                match read_from(file, length, crate::image::MAX_IMAGE_BYTES + 1) {
                    Ok(bytes) if bytes.len() as u64 > crate::image::MAX_IMAGE_BYTES => {
                        failed = Some("ImageTooLarge");
                    }
                    Ok(bytes)
                        if bytes.len() as u64 == copy.size
                            && crate::image::digest(&bytes) == copy.sha256 =>
                    {
                        *data = Arc::from(bytes);
                    }
                    Ok(_) => failed = Some(COPY_CHANGED),
                    Err(_) => failed = Some("ReadFailed"),
                }
                true
            });
            if let Some(error) = failed {
                self.failed.set(Some(error));
                return Err(crate::gateway::ProviderError::Image(error));
            }
            crate::image::put_notes(message, notes);
        }
        self.inner.stream(&fresh, deltas).await
    }

    fn set_options(&self, options: crate::gateway::protocol::RequestOptions) {
        self.inner.set_options(options);
    }
}

/// One image a turn's prompt carried, and its saved copy once read back.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TurnImage {
    #[serde(flatten)]
    pub recorded: RecordedImage,
    /// The copy the session kept, as far as this process knows it.
    #[serde(skip)]
    pub snapshot: Snapshot,
}

/// Where a turn image's bytes stand.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Snapshot {
    /// Not read: a listing reads the log and not the images beside it.
    #[default]
    Unread,
    /// Read, and the digest it was recorded with: what a later request sends,
    /// and xfx's own copy of it -- the session's, or a paste's -- when it
    /// keeps one, which is the only file a note for an image a request leaves
    /// out names: never the file it was attached from, which can change after
    /// it was attached, as upstream names only its own copy (`savedImagePath`,
    /// `noteAttachmentLocations`,
    /// `src/core/images/image_attachments.zig:1050-1062@481104fd`).
    Loaded {
        bytes: Arc<[u8]>,
        path: Option<Arc<Path>>,
    },
    /// Beside the log, found there when the session was opened, and read when
    /// a turn's request is built, as upstream reads a resumed session's blob
    /// for each request rather than once ([`turn_messages`]).
    Saved(Arc<Path>),
}

/// Why a saved copy cannot be used, told apart as upstream's readers tell
/// their failures apart: what fails a request, and what a tool's result says
/// in its place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Loss {
    /// Nothing by that name.
    Missing,
    /// Something by that name that is not a regular file -- a link, a
    /// directory, a pipe. Upstream's blob check `stat`s it without following
    /// and finds no file (`blobExists`, `session.zig:1666-1681@481104fd`).
    NotAFile,
    /// A regular file past the image limit.
    TooLarge,
    /// A regular file whose length or digest is not the one recorded.
    Changed,
    /// The system refused to open or read it, in its own words.
    Denied(String),
    /// Opening or reading it failed otherwise, in the system's words.
    Failed(String),
}

impl Loss {
    /// The error a tool's image lost so is told to the model with: the blob
    /// read's, which finds the blob by its name and checks its bytes against
    /// it (`readBlob`, `session.zig:1642-1665@481104fd`; `blobReadFailed`,
    /// `session_adapter.zig:1134-1160`; `readStoredTextManaged`,
    /// `result_store.zig:728-742`): not there is `ResultHandleNotFound`, its
    /// length or bytes not the ones named `BlobDamaged`, anything else
    /// `BlobStoreFailed`.
    fn tool_error(&self) -> &'static str {
        match self {
            Self::Missing => "ResultHandleNotFound",
            Self::TooLarge | Self::Changed => "BlobDamaged",
            Self::NotAFile | Self::Denied(_) | Self::Failed(_) => "BlobStoreFailed",
        }
    }
}

impl fmt::Display for Loss {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("its saved copy is missing"),
            Self::NotAFile | Self::TooLarge | Self::Changed => {
                f.write_str("its saved copy is not the file that was saved")
            }
            Self::Denied(reason) | Self::Failed(reason) => f.write_str(reason),
        }
    }
}

/// One complete exchange: what was asked, what happened, and how it ended.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HistoryTurn {
    pub user: String,
    /// The images the prompt carried, in the order they were attached.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<TurnImage>,
    /// Whether the turn worked on the session's goal, so that the markers in
    /// its answers are xfx's to read ([`Self::shown`]).
    #[serde(skip)]
    pub goal: bool,
    pub steps: Vec<TurnStep>,
    /// `None` for a turn whose conclusion has not reached the log: one still
    /// running, or the newest of a session its process left, until the next
    /// open concludes it ([`SessionRecorder::conclude_left_turn`]).
    pub outcome: Option<TurnConclusion>,
    /// When it was asked and when it ended, and what the provider said it
    /// wrote: the facts a resumed screen's turn summary is made of
    /// ([`TurnTiming`]).
    #[serde(skip)]
    pub timing: TurnTiming,
    /// Where the turn is in its log: what a [`SessionEvent::ContextCheckpoint`]
    /// is measured against ([`TurnSeqs`]).
    #[serde(skip)]
    pub seqs: TurnSeqs,
}

impl HistoryTurn {
    /// Whether the turn failed before the model had written anything: no text,
    /// no thinking and no tool call.
    ///
    /// **Its prompt is the person's again**, given back to be sent or edited,
    /// so the model is told of none of it: sent once more it would read the
    /// same request twice, the first time under a note not to carry it on. The
    /// log keeps the turn, and a resumed screen shows it. Upstream keeps no such
    /// turn at all (`answeredNothing`, `vercel-labs/fx@v0.0.21
    /// src/core/agent/runtime/orchestrator.zig`). A turn the person stopped was
    /// asked and is not one.
    pub fn answered_nothing(&self) -> bool {
        let failed = match &self.outcome {
            Some(TurnConclusion::Interrupted {
                terminal_reason, ..
            }) => *terminal_reason == Some(super::TerminalReason::Failed),
            Some(TurnConclusion::Final { finish_reason, .. }) => {
                finish_reason == crate::agent::machine::COMPACTION_ENDED
            }
            None => false,
        };
        // A turn its process left kept its prompt: nobody gave it back.
        let failed = failed && !self.outcome.as_ref().is_some_and(TurnConclusion::is_left);
        let wrote = self.timing.output_tokens.is_some_and(|tokens| tokens > 0);
        failed
            && !wrote
            && !self.steps.iter().any(|step| {
                matches!(
                    step,
                    TurnStep::Assistant { .. } | TurnStep::ToolResult { .. }
                )
            })
    }

    /// `answer`, one of this turn's, as the person is shown it: in a turn
    /// that worked on a goal, without the marker that closes it.
    pub(crate) fn shown<'a>(&self, answer: &'a str) -> &'a str {
        if self.goal {
            crate::goal::closing(answer).0
        } else {
            answer
        }
    }

    /// Adds a step recorded in `envelope`'s frame.
    fn push_step(&mut self, envelope: &EventEnvelope, step: TurnStep) {
        self.steps.push(step);
        self.seqs.steps.push(envelope.seq);
        self.seqs.steps_at_ms.push(envelope.timestamp_ms);
    }

    /// The turn from its step `first` on: its message and images, and the
    /// steps a checkpoint that cut before `first` left.
    pub fn from_step(&self, first: usize) -> HistoryTurn {
        let first = first.min(self.steps.len());
        let mut seqs = self.seqs.clone();
        seqs.steps = seqs.steps.get(first..).unwrap_or_default().to_vec();
        seqs.steps_at_ms = seqs.steps_at_ms.get(first..).unwrap_or_default().to_vec();
        seqs.calls.clear();
        HistoryTurn {
            user: self.user.clone(),
            images: self.images.clone(),
            goal: self.goal,
            steps: self.steps[first..].to_vec(),
            outcome: self.outcome.clone(),
            timing: self.timing,
            seqs,
        }
    }

    /// The turn up to its step `end`, as an unfinished turn: what a
    /// checkpoint that cuts there covers of it, with no conclusion to close.
    pub fn until_step(&self, end: usize) -> HistoryTurn {
        let end = end.min(self.steps.len());
        let mut seqs = self.seqs.clone();
        seqs.steps.truncate(end);
        seqs.steps_at_ms.truncate(end);
        seqs.calls.clear();
        if let Some(last) = seqs.steps.last() {
            seqs.last = *last;
        }
        HistoryTurn {
            user: self.user.clone(),
            images: self.images.clone(),
            goal: self.goal,
            steps: self.steps[..end].to_vec(),
            outcome: None,
            timing: self.timing,
            seqs,
        }
    }

    /// Whether step `index` is an assistant step that called tools: the step
    /// each exchange is built around (upstream's `ToolExecutionStep`).
    pub fn calls_tools(&self, index: usize) -> bool {
        matches!(
            self.steps.get(index),
            Some(TurnStep::Assistant { tool_calls, .. }) if !tool_calls.is_empty()
        )
    }

    /// Where each of the turn's exchanges starts: the first at its first
    /// step, each later one right after the results of the step before it.
    /// So a steer, and the answer it cut short, go with the tool step that
    /// came after them -- upstream keeps a steer with the step its
    /// `after_tool_step_count` reaches, and those after the last step with
    /// the last (`selectRecentContext`, `window.zig:219-224`). Empty for a
    /// turn that called no tools. A cut inside a turn falls at one of these
    /// but the first, or at the end of a turn still running
    /// (`ContextHistoryCut`'s `tool_steps` and `steering`).
    pub fn exchange_starts(&self) -> Vec<usize> {
        let calls: Vec<usize> = (0..self.steps.len())
            .filter(|index| self.calls_tools(*index))
            .collect();
        let Some((_, before_last)) = calls.split_last() else {
            return Vec::new();
        };
        std::iter::once(0)
            .chain(before_last.iter().map(|call| self.results_end(*call)))
            .collect()
    }

    /// The step after the results of the tool step at `call`, and after what
    /// the user said beside them.
    fn results_end(&self, call: usize) -> usize {
        let mut end = call + 1;
        while matches!(
            self.steps.get(end),
            Some(TurnStep::ToolResult { .. } | TurnStep::ToolFeedback { .. })
        ) {
            end += 1;
        }
        end
    }
}

/// The sequence numbers of a turn's first and last frames.
///
/// A checkpoint names the last frame it covers, as upstream's does
/// (`covers_through_seq`, `vercel-labs/fx@c1db9191
/// src/core/session/session_event.zig:169-172`); these are what say which
/// turns that is. Read off the envelopes, so nothing new is written for them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnSeqs {
    /// The `user_message` frame's.
    pub opened: u64,
    /// The last frame that belongs to the turn.
    pub last: u64,
    /// Each step's frame, in [`HistoryTurn::steps`] order: where a checkpoint
    /// that cuts inside the turn falls among them.
    pub steps: Vec<u64>,
    /// When each of them was written, in the same order.
    pub steps_at_ms: Vec<i64>,
    /// The requests the turn made, in order, each with how many steps were
    /// written before it. They are no steps: the model is told nothing of
    /// them, and a checkpoint covers none.
    pub calls: Vec<(usize, ModelCall)>,
}

/// The compaction in force: which turns it covers and what replaces them in
/// what the model reads ([`SessionEvent::ContextCheckpoint`]).
#[derive(Debug, Clone, PartialEq)]
pub struct Checkpoint {
    /// The last frame it covers.
    pub covers_through_seq: u64,
    /// How many of [`DurableState::turns`] it covers whole, oldest first.
    pub covered_turns: usize,
    /// How many steps of the turn after those it covers, when it cut inside
    /// that turn: the turn's first user message, and its steps from this
    /// one on, are what the model reads after the compacted form.
    pub covered_steps: usize,
    pub compacted: super::checkpoint::Compacted,
    /// How many compactions the session has had, this one counted: what
    /// `/trace` calls `compaction_count` (`compactor.zig:207`).
    pub count: usize,
}

/// When one turn was asked, when it ended, and the tokens its provider
/// reported writing, as its frames recorded them.
///
/// Read off the envelopes' own timestamps and the turn's `usage_recorded`
/// frame, so nothing new is written for it: a log from before this existed
/// replays with the same numbers. What a resumed TUI writes under each turn
/// (`  0s (↑6 ↓40)`), and nothing else reads it -- which is why it is not part
/// of a turn's serialized shape.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TurnTiming {
    /// The `user_message` frame's timestamp.
    pub started_at_ms: i64,
    /// The `turn_concluded` frame's, for a turn that has one.
    pub concluded_at_ms: Option<i64>,
    /// How much of the time between was spent on compactions, which the
    /// turn's summary row leaves out: from the frame before each checkpoint
    /// to the checkpoint.
    pub compacted_ms: i64,
    /// Out as the turn's summary row said it (`turn_output_tokens`), or, on
    /// a frame from before that was kept, what the provider reported for the
    /// answering step. `None` when its `usage_recorded` frame said neither or
    /// there was none.
    pub output_tokens: Option<u64>,
}

/// Everything a session's log adds up to.
#[derive(Debug, Clone, PartialEq)]
pub struct DurableState {
    pub id: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    /// Where the session was first opened. Never rewritten.
    pub origin_workspace_root: String,
    /// Where it is bound now. Only a [`SessionEvent::WorkspaceRebound`] moves it.
    pub workspace_root: String,
    pub model: String,
    /// The provider the session last ran under, as its log names it -- the
    /// label as written, so one a later binary wrote is kept rather than
    /// refused -- or `None` for a log written before the provider was
    /// recorded ([`SessionEvent::SessionStarted`]).
    pub provider: Option<String>,
    pub permission_mode: PermissionMode,
    pub turns: Vec<HistoryTurn>,
    /// How many of the oldest [`Self::turns`] have their steps in the log
    /// alone: the session was too large to load whole. Each keeps its place,
    /// its prompt and how it ended, so a fork, a count and a title are what
    /// they are of a session loaded whole.
    pub in_log: usize,
    pub grants: Vec<Grant>,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    /// The project-instruction files that were in force at the last turn. Kept
    /// as provenance for `session` output; never used as context, because
    /// context is rediscovered.
    pub context_sources: Vec<String>,
    pub last_event_seq: u64,
    /// The title the user gave the session, the last `session_renamed` in the
    /// log. Outranks the one derived from the first prompt ([`Self::title`]).
    pub renamed: Option<String>,
    pub goal: Option<crate::goal::Goal>,
    /// The effort and speed switches the session last recorded, or `None` for
    /// a session that never recorded them -- a resume then keeps what the
    /// profile says. The TUI records them at a session's first save
    /// (`crate::tui::worker`'s `open_next`), so `None` is a log an older
    /// build wrote, `ask` or the line shell, which send no effort.
    pub turn_settings: Option<crate::provider::effort::TurnSettings>,
    /// The last `context_checkpoint` in the log, when there is one: the turns
    /// it covers are still in [`Self::turns`] -- a resumed screen shows them
    /// -- and [`Self::history_messages`] sends its compacted form instead.
    pub checkpoint: Option<Checkpoint>,
    /// How much of the model's window the conversation took when a provider
    /// last said so: what the context meter shows, which moves on a turn's
    /// count alone, as the live one does. A count of nought is none: a build
    /// before 1.0 wrote it for a provider that gave no count.
    pub context_used: Option<u64>,
    /// The provider's count of the last measured request, for estimates to be
    /// scaled by ([`crate::agent::compact::Calibration`]). Gone with a
    /// compaction, as in the process that made it.
    pub calibration: Option<crate::agent::compact::Calibration>,
}

impl DurableState {
    fn empty() -> Self {
        Self {
            id: String::new(),
            created_at_ms: 0,
            updated_at_ms: 0,
            origin_workspace_root: String::new(),
            workspace_root: String::new(),
            model: String::new(),
            provider: None,
            permission_mode: PermissionMode::Ask,
            turns: Vec::new(),
            in_log: 0,
            grants: Vec::new(),
            total_input_tokens: 0,
            total_output_tokens: 0,
            context_sources: Vec::new(),
            last_event_seq: 0,
            renamed: None,
            goal: None,
            turn_settings: None,
            checkpoint: None,
            context_used: None,
            calibration: None,
        }
    }

    /// An empty state, for a test that builds one by hand.
    #[cfg(test)]
    pub(crate) fn empty_for_tests() -> Self {
        Self::empty()
    }

    /// The loaded turns: what a screen can show of the session.
    pub fn loaded_turns(&self) -> &[HistoryTurn] {
        &self.turns[self.in_log..]
    }

    /// Lets go of the steps of the oldest turn that has them.
    fn leave_in_log(&mut self) {
        if let Some(turn) = self.turns.get_mut(self.in_log) {
            turn.steps = Vec::new();
            turn.seqs.steps = Vec::new();
            turn.seqs.steps_at_ms = Vec::new();
            turn.seqs.calls = Vec::new();
            self.in_log += 1;
        }
    }

    fn covered_turns(&self) -> usize {
        self.checkpoint
            .as_ref()
            .map_or(0, |checkpoint| checkpoint.covered_turns)
    }

    /// How many turns the model has neither word for word nor compacted,
    /// because they were not loaded ([`NOT_LOADED`]).
    pub fn left_out(&self) -> usize {
        self.in_log.saturating_sub(self.covered_turns())
    }

    /// The turns a compaction has not covered yet: what the model reads word
    /// for word, and what the next compaction may compact.
    pub fn uncovered_turns(&self) -> &[HistoryTurn] {
        let from = self.covered_turns().max(self.in_log);
        &self.turns[from.min(self.turns.len())..]
    }

    /// [`Self::uncovered_turns`] as the model reads them: the first one cut
    /// to what a checkpoint that cut inside it left -- its first user
    /// message, its images, and its steps from the first one the checkpoint
    /// does not cover (`split`'s `retained_history`,
    /// `vercel-labs/fx@c1db9191 src/core/compactor/window.zig:286-290`). Not one
    /// that answered nothing ([`HistoryTurn::answered_nothing`]).
    pub fn retained_turns(&self) -> Vec<std::borrow::Cow<'_, HistoryTurn>> {
        // The turn a checkpoint cut inside may itself be in the log alone.
        let covered_steps = self
            .checkpoint
            .as_ref()
            .filter(|_| self.left_out() == 0)
            .map_or(0, |checkpoint| checkpoint.covered_steps);
        self.uncovered_turns()
            .iter()
            .enumerate()
            .map(|(index, turn)| {
                if index == 0 && covered_steps > 0 {
                    std::borrow::Cow::Owned(turn.from_step(covered_steps))
                } else {
                    std::borrow::Cow::Borrowed(turn)
                }
            })
            .filter(|turn| !turn.answered_nothing())
            .collect()
    }

    /// What the session is called: the title the user gave it, or else the
    /// one the first prompt that can give one gives ([`title_of`]).
    ///
    /// The order is upstream's (`readNativeResumeDisplay`,
    /// `app_session_runtime.zig:4644-4655`: the conversation title when there
    /// is one, a title derived from the history when there is not --
    /// `deriveFromHistory`, `session_display_metadata.zig:33-55`, whose search
    /// passes over a prompt that is blank or a slash command alone), and the
    /// manifest publishes this, so a listing, a resume and the window title all
    /// say the same thing. `None` where no prompt gives one, which a surface
    /// names `Untitled session`, as upstream's fallback does.
    pub fn title(&self) -> Option<String> {
        self.renamed.clone().or_else(|| self.derived_title())
    }

    /// The title the session's prompts give it, whatever title is on record:
    /// the first prompt that gives one (D1's derivation, `title_of`). Also
    /// what a generated title may replace -- upstream compares the title on
    /// record with its derived one (`installGeneratedTitle`,
    /// `vercel-labs/fx@c1db9191 src/core/session/session_title_generation.zig:378-394`),
    /// and this is the one derivation both read.
    pub fn derived_title(&self) -> Option<String> {
        self.turns.iter().find_map(|turn| title_of(&turn.user))
    }

    /// The durable history, as the messages a next request would carry on
    /// `active`.
    ///
    /// Replay is keyed by **authority, not by shape**. Two wires can serialize
    /// state identically and still not be interchangeable, because the state is
    /// sealed by whoever issued the credential -- so the question is never "does
    /// this look like something I could send", it is "did the provider I am
    /// about to talk to produce it".
    ///
    /// Dropping shapes a *request*; it never mutates a record. The items stay on
    /// disk and a later resume back onto the original authority replays them.
    ///
    /// **A turn that did not finish is closed the way upstream closes one**
    /// (`appendHistoryMessages`' `.interrupted` arm, `vercel-labs/fx@c1db9191
    /// src/core/session/session.zig:2695-2747`) -- whether the user stopped it
    /// or it failed, as upstream's arm reads neither reason: a call that never
    /// got its result is answered `aborted by user` as an error, and otherwise
    /// the turn's last answer is closed by a sentence saying it ended before
    /// completion; then the model is told, in a message of its own, not to
    /// carry the turn on unasked ([`TURN_ABORTED`]). A turn its process left
    /// is closed the same way, but nobody aborted its calls: the one that was
    /// running may have run, and is said so ([`left`]).
    ///
    /// **A compacted conversation is sent in place of the turns it covers**
    /// ([`Self::checkpoint`]): one user message holding its text, then the
    /// turns after it as they are -- the shape upstream sends after a
    /// compaction (`receipts/w4/README.md`, "The next request").
    pub fn history_messages(&self, active: Wire, model: &str) -> ReplayedHistory {
        self.history_of(&self.retained_turns(), active, model)
    }

    /// The history a turn still in progress carries once a compaction in its
    /// middle has replaced what came before: the compacted form and every
    /// later turn but the open one, whose own messages the turn keeps -- and
    /// trims itself, when the compaction took its earlier steps.
    pub fn history_messages_before_open(&self, active: Wire, model: &str) -> ReplayedHistory {
        let mut turns = self.retained_turns();
        if turns.last().is_some_and(|turn| turn.outcome.is_none()) {
            turns.pop();
        }
        self.history_of(&turns, active, model)
    }

    /// Whether the log says that `model` has answered in this session: the
    /// steps that keep a provider's own blocks name the model that sealed them.
    pub fn answered_by(&self, model: &str) -> bool {
        self.turns
            .iter()
            .flat_map(|turn| &turn.steps)
            .any(|step| matches!(step, TurnStep::Assistant { model: Some(by), .. } if by == model))
    }

    fn history_of(
        &self,
        turns: &[std::borrow::Cow<'_, HistoryTurn>],
        active: Wire,
        model: &str,
    ) -> ReplayedHistory {
        let mut out = Vec::new();
        if let Some(checkpoint) = &self.checkpoint {
            out.push(Message::user(super::checkpoint::render(
                &checkpoint.compacted,
            )));
        }
        if self.left_out() > 0 {
            // The compacted form of a turn cut inside says that its message
            // follows, which was kept.
            if let Some(Checkpoint { covered_turns, .. }) = self
                .checkpoint
                .as_ref()
                .filter(|past| past.compacted.open.is_some())
            {
                out.push(Message::user(self.turns[*covered_turns].user.as_str()));
            }
            out.push(Message::user(NOT_LOADED));
        }
        let mut copies = Vec::new();
        for turn in turns {
            out.extend(turn_messages(
                turn.as_ref(),
                &active,
                model,
                Some(&mut copies),
            ));
        }
        ReplayedHistory {
            messages: out,
            copies,
        }
    }
}

/// Whether a recorded result is the answer of a call its turn was stopped
/// under: a failure whose first line is [`ABORTED_TOOL_OUTPUT`] -- alone, or
/// followed by xfx's own note that a stopped command left something running
/// (`crate::tools::terminal`). No tool's own failure begins with those words:
/// every other failure is a sentence xfx writes about the call.
fn stopped_answer(ok: bool, output: &str) -> bool {
    !ok && output.split('\n').next() == Some(ABORTED_TOOL_OUTPUT)
}

/// What upstream's tool results may hold, the note in front included
/// (`default_max_tool_result_bytes`, `tool_result_limits.zig:7@481104fd`).
const TOOL_RESULT_LIMIT: usize = 64 * 1024;

/// A result's tool image, read: its bytes, or what the model is told in place
/// of all of that result's images, in upstream's words -- its stored images
/// load whole or not at all (`loadToolImages`,
/// `result_store.zig:286-302@481104fd`), and one it cannot load is `[Stored
/// tool image unavailable: <error>]`, or, with nothing to load it from,
/// `[Stored tool image is unavailable in this session.]`
/// (`materializeToolImages`, `execution_memory.zig:993-1022`). Nothing goes
/// on screen. Read when a turn's request is built, not again by its later
/// requests.
fn tool_image(image: &TurnImage) -> Result<crate::image::ToolImage, String> {
    let unavailable = |error: &str| format!("[Stored tool image unavailable: {error}]\n");
    // A type it cannot name: what the artifact's own check says
    // (`loadToolImages`, `:296-301`).
    let media_type = crate::image::MediaType::parse(&image.recorded.media_type)
        .ok_or_else(|| unavailable("InvalidImageArtifact"))?;
    let data = match &image.snapshot {
        Snapshot::Loaded { bytes, .. } => Arc::clone(bytes),
        Snapshot::Saved(path) => read_snapshot(path, &image.recorded.sha256, image.recorded.bytes)
            .map_err(|loss| unavailable(loss.tool_error()))?,
        Snapshot::Unread => {
            return Err("[Stored tool image is unavailable in this session.]\n".into())
        }
    };
    Ok(crate::image::ToolImage {
        media_type,
        data,
        path: image.recorded.path.clone(),
    })
}

/// `note`, then as much of `output` as fits beside it in
/// [`TOOL_RESULT_LIMIT`], cut where a character ends (`prependImageNotice`,
/// `execution_memory.zig:1071-1076@481104fd`).
fn prepend_note(note: &str, output: &str) -> String {
    let note = &note[..note.floor_char_boundary(TOOL_RESULT_LIMIT)];
    let keep = output.floor_char_boundary(TOOL_RESULT_LIMIT.saturating_sub(note.len()));
    format!("{note}{}", &output[..keep])
}

/// One turn as the messages a request carries for it on `active`, its user
/// message first ([`DurableState::history_messages`]). A reasoning state that
/// does not replay on `active` is dropped without a word, as upstream's is.
///
/// With `copies`, the images go with the turn: a prompt image's copy beside
/// the log is read now as far as its header and its size, for
/// [`crate::image::withhold`] to decide on, and added to `copies` for every
/// request to open again and send only checked bytes of ([`CopiesChecked`]);
/// a result whose tool images cannot all go is sent without them and with
/// upstream's note in front ([`tool_image`]). Without, as the compaction reads
/// a turn (`crate::agent::compact`), no image goes and nothing is read: the
/// prompt's text, the steps and the results' text.
pub fn turn_messages(
    turn: &HistoryTurn,
    active: &Wire,
    model: &str,
    copies: Option<&mut Vec<SavedCopy>>,
) -> Vec<Message> {
    let Replayed {
        mut out,
        pending,
        awaiting,
        named,
        finished,
        stopped,
        ..
    } = replay_steps(turn, active, model, copies);
    if turn.outcome.as_ref().is_some_and(TurnConclusion::is_left) {
        left::close(turn, &mut out, pending);
    } else if matches!(turn.outcome, Some(TurnConclusion::Interrupted { .. })) {
        let stopped_under = stopped || !awaiting.is_empty();
        close_interrupted(
            &mut out,
            1,
            pending,
            &awaiting,
            &named,
            &finished,
            stopped_under,
        );
    }
    out
}

/// A turn's steps as messages, before anything closes it.
struct Replayed {
    /// The user message, then every step whose calls all came back.
    out: Vec<Message>,
    /// The step still waiting for results.
    pending: Vec<Message>,
    /// The calls it waits for, by id.
    awaiting: Vec<String>,
    /// Every call of the turn, by id, with its tool.
    named: Vec<(String, String)>,
    /// The tools that returned, in order.
    finished: Vec<String>,
    /// Whether the last step holds a call that was stopped rather than
    /// finished.
    stopped: bool,
    /// How many messages of the turn's own there are after each step.
    after: Vec<usize>,
}

/// [`turn_messages`], less what closes a turn that did not finish.
fn replay_steps(
    turn: &HistoryTurn,
    active: &Wire,
    model: &str,
    mut copies: Option<&mut Vec<SavedCopy>>,
) -> Replayed {
    let mut out = Vec::new();
    // Every image the prompt carried goes with it again, as upstream
    // re-sends the history's images on every request
    // (`cap/fx-image-40x120-bodies/002-completion.json`). One with no bytes
    // -- its copy cannot be opened, or there is none -- is no image a request
    // can carry, and [`crate::image::withhold`] leaves it out with upstream's
    // note naming the copy, as upstream leaves out one whose file it cannot
    // vouch for before it builds the request (`withholdOversizedAttachments`,
    // `attachmentDimensions`, `image_attachments.zig:1011-1045@481104fd`,
    // `:814-850`); so does one past the limit, read no further than it.
    let mut images = Vec::new();
    for image in &turn.images {
        let Some(copies) = copies.as_deref_mut() else {
            break;
        };
        let Some(media_type) = crate::image::MediaType::parse(&image.recorded.media_type) else {
            continue;
        };
        let (data, saved) = match &image.snapshot {
            Snapshot::Loaded { bytes, path } => (Arc::clone(bytes), path.clone()),
            Snapshot::Saved(path) => {
                copies.push(SavedCopy {
                    path: Arc::clone(path),
                    sha256: image.recorded.sha256.clone(),
                    size: image.recorded.bytes,
                });
                let bytes = open_copy(path)
                    .and_then(|(file, length)| read_from(file, length, PAST_A_REQUEST))
                    .unwrap_or_default();
                (Arc::from(bytes), Some(Arc::clone(path)))
            }
            Snapshot::Unread => (Arc::from(Vec::new()), None),
        };
        images.push(crate::gateway::protocol::ContentPart::Image {
            id: image.recorded.id,
            media_type,
            data,
            saved,
        });
    }
    out.push(if images.is_empty() {
        Message::user(turn.user.clone())
    } else {
        Message::user_with_images(turn.user.clone(), images)
    });
    let opened = out.len();
    let mut after = Vec::with_capacity(turn.steps.len());
    let mut pending: Vec<Message> = Vec::new();
    let mut awaiting: Vec<String> = Vec::new();
    // The calls of the step being answered, by id, for the aborted
    // results an interrupted turn owes them; and every tool that did
    // return in this turn, in order, for the sentence that names them.
    let mut named: Vec<(String, String)> = Vec::new();
    let mut finished: Vec<String> = Vec::new();
    // Whether the step being answered has a call that was stopped
    // rather than finished (see the `ToolResult` arm).
    let mut stopped = false;
    for step in &turn.steps {
        match step {
            TurnStep::Assistant {
                text,
                tool_calls,
                raw_content,
                responses_state,
                wire,
                model: sealed_by,
            } => {
                stopped = false;
                if text.is_empty()
                    && tool_calls.is_empty()
                    && raw_content.is_empty()
                    && responses_state.is_empty()
                {
                    after.push(out.len() - opened + pending.len());
                    continue;
                }
                let calls: Vec<ToolCall> = tool_calls
                    .iter()
                    .map(|call| ToolCall {
                        id: call.id.clone(),
                        name: call.name.clone(),
                        input: call.input.clone(),
                    })
                    .collect();
                awaiting.extend(calls.iter().map(|call| call.id.clone()));
                named.extend(
                    calls
                        .iter()
                        .map(|call| (call.id.clone(), call.name.clone())),
                );
                // The replay table of `.prd/04-providers.md` §Provenance,
                // in one expression. `None` with blocks is legacy
                // Anthropic, because that is the only wire that ever
                // wrote the field; everything else must match exactly.
                let recorded = wire.clone().unwrap_or_else(|| {
                    if !raw_content.is_empty() {
                        Wire::AnthropicMessages
                    } else if !responses_state.is_empty() {
                        // Wire-less responses_state is invalid: no pre-wire binary
                        // wrote this field. Treat as unknown wire so it drops.
                        Wire::Unrecognized("unknown_wire_with_responses_state".to_string())
                    } else {
                        active.clone()
                    }
                });
                let on_wire: &[serde_json::Value] = match (&recorded, active) {
                    (Wire::AnthropicMessages, Wire::AnthropicMessages) => raw_content,
                    (Wire::CodexResponses, Wire::CodexResponses)
                    | (Wire::GrokResponses, Wire::GrokResponses) => responses_state,
                    _ => &[],
                };
                // **And the model**: a state goes back only to the model that
                // sealed it, as upstream's does (`ProviderReplay.matches`,
                // `vercel-labs/fx@481104fd src/core/shared/types.zig:1609-1611`,
                // the same authority **and** `std.mem.eql` of the model): a
                // daemon asked by one model to verify a signature another
                // model made can refuse the request. The step is then sent as
                // upstream sends one whose replay it dropped
                // (`projectProviderReplay`, `:1668-1682`) -- its text and its
                // calls -- and **without a word**, as upstream's projection
                // drops it (the encoder writes a debug trace,
                // `src/builtins/gateway.zig:178-180@481104fd`).
                let same_model = sealed_by.as_deref().is_none_or(|sealed| sealed == model);
                let state: &[serde_json::Value] = if same_model { on_wire } else { &[] };
                pending.push(if state.is_empty() {
                    Message::assistant(Some(text), calls)
                } else {
                    Message::assistant_raw(state.to_vec(), calls)
                });
            }
            TurnStep::ToolResult {
                call_id,
                tool,
                ok,
                output,
                images,
                ..
            } => {
                // The images it carried go again with it, read back like a
                // prompt's -- all of them, or none and upstream's note.
                let mut carried = Vec::new();
                let mut note = None;
                for image in images.iter().filter(|_| copies.is_some()) {
                    match tool_image(image) {
                        Ok(image) => carried.push(image),
                        Err(said) => {
                            note.get_or_insert(said);
                        }
                    }
                }
                // Replayed as it was sent: a failure as a failure, a
                // refusal as a refusal.
                let status = if *ok {
                    ResultStatus::Success
                } else if crate::tools::is_refusal(tool, output) {
                    ResultStatus::Denied
                } else {
                    ResultStatus::Failure
                };
                pending.push(match (status, note) {
                    (ResultStatus::Success, None) => {
                        Message::tool_result_with_images(call_id, tool, output.clone(), carried)
                    }
                    (ResultStatus::Success, Some(note)) => Message::tool_result_with_images(
                        call_id,
                        tool,
                        prepend_note(&note, output),
                        Vec::new(),
                    ),
                    (status, _) => Message::tool_ended(call_id, tool, output.clone(), status),
                });
                awaiting.retain(|id| id != call_id);
                // A call that answered `aborted by user` did not
                // finish: its turn was stopped under it (a question the
                // user cancelled, `crate::tools::question`; a command
                // the user stopped, `crate::tools::terminal`). It is the
                // call upstream keeps on the interrupted turn rather
                // than among the completed ones
                // (`InterruptedHistoryTurn.tool_call`,
                // `session.zig:2701-2736`).
                if stopped_answer(*ok, output) {
                    stopped = true;
                } else {
                    finished.push(tool.clone());
                }
            }
            TurnStep::ToolFeedback { text, .. } => {
                // Into `pending`, with `awaiting` untouched: this is
                // not an answer to a call, so it cannot complete a
                // group. The machine emits it only after every result
                // of its step, so `awaiting` is already empty here on a
                // complete step and the flush below carries the
                // sentence out with its group -- and on an incomplete
                // one it is dropped with the group, rather than
                // arriving as a user message about a result the model
                // was never shown.
                pending.push(Message::user(text.clone()));
            }
            // The person's words as a user message of their own, as
            // upstream's history replays a steer: plain, not in the
            // wrapper the model was given live (`fx-interrupt-steer-
            // 40x120-bodies/005-completion.json`: `user "what are you
            // doing"`). Delivered only after every result of its step,
            // so it goes out with the group. A goal's follow-up goes as it was
            // sent: it never had the wrapper.
            TurnStep::Steered { text, .. } => {
                pending.push(Message::user(text.clone()));
            }
        }
        if awaiting.is_empty() {
            out.append(&mut pending);
        }
        after.push(out.len() - opened + pending.len());
    }
    Replayed {
        out,
        pending,
        awaiting,
        named,
        finished,
        stopped,
        after,
    }
}

/// Closes a turn that did not finish, as upstream's history does
/// ([`DurableState::history_messages`]): `opened` is where the turn's own
/// messages begin in `out`, `pending` and `awaiting` are the step that was
/// still waiting for results, `named` every call of the turn by id,
/// `finished` the tools that returned, and `stopped_under` whether the turn
/// stopped under a call -- one never answered, or one that answered
/// `aborted by user`.
///
/// Upstream's two shapes (`session.zig:2695-2747`): a turn stopped under a
/// call ends with that call answered `aborted by user` as a failure, the tools
/// that did return named on the message that made it; any other ends with an
/// assistant message closing the answer that was cut off. Both are followed by
/// the [`TURN_ABORTED`] user message.
fn close_interrupted(
    out: &mut Vec<Message>,
    opened: usize,
    mut pending: Vec<Message>,
    awaiting: &[String],
    named: &[(String, String)],
    finished: &[String],
    stopped_under: bool,
) {
    use crate::gateway::protocol::{ContentPart, Role};
    // `formatCompletedToolSummary` (`session.zig:3020-3032`).
    let summary = (!finished.is_empty()).then(|| {
        format!(
            "Interrupted by user after completing {} tool call{}: {}.",
            finished.len(),
            if finished.len() == 1 { "" } else { "s" },
            finished.join(", ")
        )
    });
    if stopped_under {
        // The call the turn stopped under, answered as an error so the group
        // is whole (`formatInterruptedToolOutput`, `session.zig:82-108`) --
        // beside the step's other results, ahead of any sentence the user said
        // about them, so no user message stands between a call and an answer.
        let aborted: Vec<Message> = awaiting
            .iter()
            .map(|id| {
                let tool = named
                    .iter()
                    .rev()
                    .find(|(call, _)| call == id)
                    .map(|(_, tool)| tool.as_str())
                    .unwrap_or_default();
                Message::tool_error(id.clone(), tool, ABORTED_TOOL_OUTPUT)
            })
            .collect();
        let at = pending
            .iter()
            .rposition(|message| message.role != Role::User)
            .map_or(pending.len(), |last| last + 1);
        pending.splice(at..at, aborted);
        out.append(&mut pending);
        // `formatInterruptedAssistantToolContent` (`session.zig:3034-3055`):
        // the tools that did return are named after the text of the message
        // that made the call. Not on a message carried as the provider's own
        // blocks, which are sent back exactly as they arrived or not at all.
        if let Some(summary) = summary {
            let caller = out[opened..].iter_mut().rev().find(|message| {
                message.role == Role::Assistant
                    && message
                        .content
                        .iter()
                        .any(|part| matches!(part, ContentPart::ToolCall(_)))
            });
            if let Some(caller) = caller.filter(|caller| caller.raw_blocks().is_none()) {
                match caller.content.first_mut() {
                    Some(ContentPart::Text { text }) => {
                        text.push_str("\n\n");
                        text.push_str(&summary);
                    }
                    _ => caller
                        .content
                        .insert(0, ContentPart::Text { text: summary }),
                }
            }
        }
    } else {
        // The answer that was cut off: the turn's last message when it is the
        // assistant's text and nothing else -- a step that answered with text
        // alone would have ended the turn, so one here is the partial answer
        // the turn stopped in.
        let partial = match out.last() {
            Some(last)
                if out.len() > opened
                    && last.role == Role::Assistant
                    && last
                        .content
                        .iter()
                        .all(|part| matches!(part, ContentPart::Text { .. })) =>
            {
                out.pop().map(|message| message.text())
            }
            _ => None,
        }
        .filter(|text| !text.is_empty());
        // `formatInterruptedAssistantClosedContent` (`session.zig:3057-3069`).
        let closing = match (partial, summary) {
            (Some(text), Some(summary)) => format!("{text}\n\n{summary}"),
            (None, Some(summary)) => summary,
            (Some(text), None) => format!("{text}\n\n{ENDED_BEFORE_COMPLETION}"),
            (None, None) => ENDED_BEFORE_COMPLETION.to_string(),
        };
        out.push(Message::assistant(Some(&closing), Vec::new()));
    }
    out.push(Message::user(TURN_ABORTED));
}

/// The title a prompt gives its session, upstream's way
/// (`vercel-labs/fx@c1db9191 src/core/session/session_display_metadata.zig`):
/// its first line that is not blank (`firstNonEmptyLine`, `:117-124`), as at
/// most [`MAX_TITLE_WORDS`] words joined by one space and at most
/// [`MAX_RENAMED_TITLE_BYTES`] bytes, the last word cut at a character
/// boundary if it does not fit (`cappedTitle`, `:126-147`). `None` for a
/// prompt that gives none: one that is blank, or a slash command on a line
/// of its own (`promptCandidateFromUser`, `:84-90`).
///
/// Also the TUI's window title for a session (`crate::tui`'s shell), so the
/// window and a listing of the session say the same thing.
pub(crate) fn title_of(text: &str) -> Option<String> {
    let trimmed = text.trim_matches([' ', '\t', '\r', '\n']);
    if trimmed.is_empty() || (trimmed.starts_with('/') && !trimmed.contains('\n')) {
        return None;
    }
    let line = text
        .split('\n')
        .map(|line| line.trim_matches([' ', '\t', '\r']))
        .find(|line| !line.is_empty())?;
    let mut title = String::new();
    // `std.ascii.isWhitespace`, which is Rust's ASCII whitespace and the
    // vertical tab.
    let words = line
        .split(|character: char| character.is_ascii_whitespace() || character == '\u{b}')
        .filter(|word| !word.is_empty())
        .take(MAX_TITLE_WORDS);
    for word in words {
        let separator = usize::from(!title.is_empty());
        let room = MAX_RENAMED_TITLE_BYTES.saturating_sub(title.len() + separator);
        let mut take = word.len().min(room);
        while !word.is_char_boundary(take) {
            take -= 1;
        }
        if take == 0 {
            break;
        }
        if separator == 1 {
            title.push(' ');
        }
        title.push_str(&word[..take]);
    }
    (!title.is_empty()).then_some(title)
}

/// Why a title the user typed cannot be a session's title.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleError {
    /// Nothing but blanks.
    Empty,
    /// Over [`MAX_RENAMED_TITLE_BYTES`].
    TooLong,
    /// A line break inside it.
    Multiline,
    /// Any other control character: a tab, an escape, a DEL.
    NotPrintable,
}

/// The title `raw` names, trimmed, or why it cannot be one
/// (`validateSessionTitle`, `vercel-labs/fx@c1db9191
/// src/core/app/app_session_runtime.zig:3790-3799`).
///
/// Trimmed of spaces, tabs and line breaks at both ends, then refused when
/// nothing is left, when it is over [`MAX_RENAMED_TITLE_BYTES`], or when any
/// byte of it is below `0x20` or is `0x7f` -- in that order, so a title that is
/// both too long and unprintable is called too long, as upstream calls it. A
/// `&str` is UTF-8 already, which is upstream's fourth refusal.
///
/// The store's own rule, because the store is what the title is written into:
/// both shells and the runtime ask it rather than keeping a copy each.
pub fn validate_title(raw: &str) -> Result<&str, TitleError> {
    let title = raw.trim_matches([' ', '\t', '\r', '\n']);
    if title.is_empty() {
        return Err(TitleError::Empty);
    }
    if title.len() > MAX_RENAMED_TITLE_BYTES {
        return Err(TitleError::TooLong);
    }
    if title.contains(['\r', '\n']) {
        return Err(TitleError::Multiline);
    }
    if title.bytes().any(|byte| byte < 0x20 || byte == 0x7f) {
        return Err(TitleError::NotPrintable);
    }
    Ok(title)
}

// ---------------------------------------------------------------------------
// the manifest
// ---------------------------------------------------------------------------

/// What the store publishes about a log: a summary, and the exact boundary the
/// summary was computed from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionManifest {
    pub schema_version: u32,
    pub storage_format: String,
    pub id: String,
    pub log_generation: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub origin_workspace_root: String,
    pub workspace_root: String,
    pub model: String,
    pub permission_mode: String,
    pub title: Option<String>,
    pub history_turns: u64,
    pub permission_grants: u64,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    /// The sequence number of the last published event.
    pub last_event_seq: u64,
    /// How many bytes of `events.jsonl` are published. Everything past this is
    /// not part of the session.
    pub event_log_bytes: u64,
    /// SHA-256 of exactly those bytes.
    pub event_log_sha256: String,
}

impl SessionManifest {
    fn from_state(state: &DurableState, bytes: u64, digest: String, generation: &str) -> Self {
        Self {
            schema_version: MANIFEST_SCHEMA_VERSION,
            storage_format: STORAGE_FORMAT.to_string(),
            id: state.id.clone(),
            log_generation: generation.to_string(),
            created_at_ms: state.created_at_ms,
            updated_at_ms: state.updated_at_ms,
            origin_workspace_root: state.origin_workspace_root.clone(),
            workspace_root: state.workspace_root.clone(),
            model: state.model.clone(),
            permission_mode: state.permission_mode.label().to_string(),
            title: state.title(),
            history_turns: state.turns.len() as u64,
            permission_grants: state.grants.len() as u64,
            total_input_tokens: state.total_input_tokens,
            total_output_tokens: state.total_output_tokens,
            last_event_seq: state.last_event_seq,
            event_log_bytes: bytes,
            event_log_sha256: digest,
        }
    }

    /// Checks what the manifest says about itself, before it is believed.
    fn validate(&self, id: &SessionId) -> Result<(), String> {
        if self.schema_version != MANIFEST_SCHEMA_VERSION {
            return Err(format!(
                "manifest schema version {} is not the {MANIFEST_SCHEMA_VERSION} this build reads",
                self.schema_version
            ));
        }
        if self.storage_format != STORAGE_FORMAT {
            return Err(format!(
                "manifest storage format `{}` is not `{STORAGE_FORMAT}`",
                self.storage_format
            ));
        }
        if self.id != id.as_str() {
            return Err(format!(
                "the manifest names session `{}` but it is stored as `{id}`",
                self.id
            ));
        }
        if self.last_event_seq == 0 || self.event_log_bytes == 0 {
            return Err("the manifest publishes an empty boundary".to_string());
        }
        if !is_digest(&self.event_log_sha256) {
            return Err("the manifest digest is not 64 lowercase hex characters".to_string());
        }
        if PermissionMode::parse(&self.permission_mode).is_none() {
            return Err(format!(
                "the manifest names an unknown permission mode `{}`",
                self.permission_mode
            ));
        }
        Ok(())
    }

    /// Whether the manifest agrees with the log it claims to summarize.
    ///
    /// This is the check that makes the manifest a *projection* rather than a
    /// second source of truth: if the two ever disagree, the session is refused
    /// instead of one of them being quietly preferred.
    fn agrees_with(&self, state: &DurableState) -> Result<(), String> {
        let mismatch = |field: &str, published: String, replayed: String| {
            Err(format!(
                "the manifest says {field}={published} but the log replays {field}={replayed}"
            ))
        };
        if self.id != state.id {
            return mismatch("id", self.id.clone(), state.id.clone());
        }
        if self.origin_workspace_root != state.origin_workspace_root {
            return mismatch(
                "origin_workspace_root",
                self.origin_workspace_root.clone(),
                state.origin_workspace_root.clone(),
            );
        }
        if self.workspace_root != state.workspace_root {
            return mismatch(
                "workspace_root",
                self.workspace_root.clone(),
                state.workspace_root.clone(),
            );
        }
        if self.model != state.model {
            return mismatch("model", self.model.clone(), state.model.clone());
        }
        if self.permission_mode != state.permission_mode.label() {
            return mismatch(
                "permission_mode",
                self.permission_mode.clone(),
                state.permission_mode.label().to_string(),
            );
        }
        if self.history_turns != state.turns.len() as u64 {
            return mismatch(
                "history_turns",
                self.history_turns.to_string(),
                state.turns.len().to_string(),
            );
        }
        if self.permission_grants != state.grants.len() as u64 {
            return mismatch(
                "permission_grants",
                self.permission_grants.to_string(),
                state.grants.len().to_string(),
            );
        }
        if self.total_input_tokens != state.total_input_tokens
            || self.total_output_tokens != state.total_output_tokens
        {
            return mismatch(
                "usage",
                format!("{}/{}", self.total_input_tokens, self.total_output_tokens),
                format!("{}/{}", state.total_input_tokens, state.total_output_tokens),
            );
        }
        if self.last_event_seq != state.last_event_seq {
            return mismatch(
                "last_event_seq",
                self.last_event_seq.to_string(),
                state.last_event_seq.to_string(),
            );
        }
        if self.created_at_ms != state.created_at_ms || self.updated_at_ms != state.updated_at_ms {
            return mismatch(
                "timestamps",
                format!("{}/{}", self.created_at_ms, self.updated_at_ms),
                format!("{}/{}", state.created_at_ms, state.updated_at_ms),
            );
        }
        Ok(())
    }
}

fn is_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

// ---------------------------------------------------------------------------
// listing
// ---------------------------------------------------------------------------

/// What a listing shows about one session, without replaying its log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionSummary {
    pub id: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub workspace_root: String,
    pub origin_workspace_root: String,
    pub history_turns: u64,
    pub title: Option<String>,
}

impl SessionSummary {
    fn from_manifest(manifest: &SessionManifest) -> Self {
        Self {
            id: manifest.id.clone(),
            created_at_ms: manifest.created_at_ms,
            updated_at_ms: manifest.updated_at_ms,
            workspace_root: manifest.workspace_root.clone(),
            origin_workspace_root: manifest.origin_workspace_root.clone(),
            history_turns: manifest.history_turns,
            title: manifest.title.clone(),
        }
    }
}

/// Which sessions a listing considers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListScope {
    /// Only sessions currently bound to this workspace.
    CurrentWorkspace(PathBuf),
    /// Every session in the store.
    AllWorkspaces,
}

impl ListScope {
    pub fn label(&self) -> &'static str {
        match self {
            Self::CurrentWorkspace(_) => "workspace",
            Self::AllWorkspaces => "all",
        }
    }
}

/// A bounded listing request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListFilter {
    pub scope: ListScope,
    pub limit: usize,
}

impl ListFilter {
    pub fn new(scope: ListScope) -> Self {
        Self {
            scope,
            limit: DEFAULT_LIST_LIMIT,
        }
    }

    /// A bound of at most [`MAX_LIST_LIMIT`]; zero means the default.
    pub fn with_limit(mut self, limit: usize) -> Self {
        self.limit = if limit == 0 {
            DEFAULT_LIST_LIMIT
        } else {
            limit.min(MAX_LIST_LIMIT)
        };
        self
    }
}

/// What a listing found.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionList {
    pub scope: &'static str,
    pub sessions: Vec<SessionSummary>,
    /// Whether the caller's limit cut the list short.
    pub has_more: bool,
    /// Whether the store's own scan cap cut the *candidate set* short, so there
    /// are sessions this listing did not even consider.
    ///
    /// Separate from `has_more` because the two mean different things to a user:
    /// one says "ask for more", the other says "this store is bigger than xfx
    /// will look at in one go".
    pub truncated: bool,
    /// How many session directories were skipped because they could not be
    /// trusted. Reported rather than hidden: a store that is quietly losing
    /// sessions should say so.
    pub skipped_invalid: usize,
}

/// One session read in full.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionDetail {
    pub summary: SessionSummary,
    pub manifest: SessionManifest,
    pub state: DurableState,
}

// ---------------------------------------------------------------------------
// the store
// ---------------------------------------------------------------------------

/// The facts needed to open a new session.
#[derive(Debug, Clone, PartialEq)]
pub struct NewSession {
    pub origin_workspace_root: PathBuf,
    pub workspace_root: PathBuf,
    pub model: String,
    pub permission_mode: PermissionMode,
    /// The provider the session is opened under, recorded beside the model
    /// as upstream's `session_started` records it; `None` records none.
    pub provider: Option<crate::provider::ProviderId>,
}

/// A resumed session, and whether resuming it moved it.
#[derive(Debug)]
pub struct Resumed {
    pub session: WritableSession,
    /// The folder it worked in until this resume took it to another one, which
    /// is a durable event ([`SessionEvent::WorkspaceRebound`]) and is said.
    pub moved: Option<Moved>,
}

/// `~/.xfx/sessions`, and everything that may be done to it.
#[derive(Debug, Clone)]
pub struct SessionStore {
    profile_dir: PathBuf,
    sessions_dir: PathBuf,
    writable: bool,
    /// The store of a session with no usable home ([`Self::unsaved`]): every
    /// session it opens lives in memory, and every read and write of a
    /// directory is refused.
    unsaved: bool,
    clock: Clock,
    scan_cap: usize,
    loaded_bytes: u64,
}

/// Why a store with no home ([`SessionStore::unsaved`]) did nothing: upstream's
/// error name, which its notices say as it is (`error.SessionStoreUnavailable`,
/// `src/core/app/app_session_runtime.zig:1895@481104fd`).
pub const NO_STORE: &str = "SessionStoreUnavailable";

/// Where an unsaved store's paths point: under `/dev/null`, which is not a
/// directory, so nothing can be made, opened or read below it (`ENOTDIR`).
/// Nothing is meant to reach it -- every path that would is refused first --
/// and a path that did would fail there rather than land relative to the
/// folder xfx was started in.
const NOWHERE: &str = "/dev/null/.xfx";

impl SessionStore {
    /// Opens the store for writing, creating the private directories it needs.
    ///
    /// Both directories are checked before they are used, not only when they are
    /// created: a `~/.xfx` that has become a symlink, or that someone else owns,
    /// or that the group can write, redirects or exposes the entire store rather
    /// than one file, so it is refused instead of repaired.
    pub fn open(profile_dir: &Path) -> Result<Self, SessionError> {
        let store = Self::read_only(profile_dir);
        // `~/.xfx` is made, and an existing one held to the rule below, the one
        // way every writer in the profile makes it.
        crate::profile_home::ensure(&store.profile_dir, &store.profile_dir)
            .map_err(|err| profile_error(&store.profile_dir, err))?;
        ensure_private_dir(&store.sessions_dir)?;
        Ok(Self {
            writable: true,
            ..store
        })
    }

    /// Opens the store for reading. Creates nothing, ever.
    ///
    /// `status`, `doctor`, `sessions`, and `session` all use this, so a machine
    /// that has never run `ask` still has an empty home after running them.
    pub fn read_only(profile_dir: &Path) -> Self {
        Self {
            profile_dir: profile_dir.to_path_buf(),
            sessions_dir: profile_dir.join(SESSIONS_DIR_NAME),
            writable: false,
            unsaved: false,
            clock: Clock::system(),
            scan_cap: MAX_SCANNED_SESSIONS,
            loaded_bytes: LOADED_BYTES,
        }
    }

    /// The store of a session with no usable home -- `HOME` unset, empty or
    /// relative (`crate::config::home_dir`) -- which upstream runs unsaved
    /// (its `v2_store` is null, `initializePersistence`,
    /// `src/core/app/app_session_runtime.zig:1438-1449@481104fd`).
    ///
    /// [`Self::create`] opens a session that lives in memory: its events are
    /// appended and reduced as a saved session's are, and written nowhere --
    /// no directory, no log, no lock, no manifest, no image copies, no rules
    /// file. Everything else is refused with [`NO_STORE`]: listing, reading,
    /// resuming and forking, and the read-only store's own refusal of every
    /// other write.
    pub fn unsaved() -> Self {
        let nowhere = Path::new(NOWHERE);
        Self {
            unsaved: true,
            ..Self::read_only(nowhere)
        }
    }

    /// Whether this is [`Self::unsaved`]'s store.
    pub fn is_unsaved(&self) -> bool {
        self.unsaved
    }

    /// The same store, timestamping events from `clock`.
    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    /// The same store, considering at most `cap` session directories at once.
    ///
    /// A test seam. Proving the cap's behaviour with the shipped 5000 would mean
    /// building 5001 sessions, so the number is injectable and the *behaviour* --
    /// sort everything, keep the newest, say so -- is what gets tested.
    pub fn with_scan_cap(mut self, cap: usize) -> Self {
        self.scan_cap = cap.max(1);
        self
    }

    pub fn sessions_dir(&self) -> &Path {
        &self.sessions_dir
    }

    pub fn profile_dir(&self) -> &Path {
        &self.profile_dir
    }

    /// Where one session's files live. Safe by construction: the id is proven.
    pub fn session_dir(&self, id: &SessionId) -> PathBuf {
        self.sessions_dir.join(id.as_str())
    }

    // -- writing ------------------------------------------------------------

    /// Opens a new session, whose first event is its own creation.
    pub fn create(&self, id: SessionId, spec: NewSession) -> Result<WritableSession, SessionError> {
        self.create_with(id, spec, |_| Ok(()))
    }

    /// [`Self::create`], with `seed` run on the session's new, empty, owner-only
    /// directory **before its log exists**: a file the session keeps beside
    /// its log -- the saved-session rules a person confirmed before the first
    /// prompt -- is in place before anyone can see the session, as upstream's
    /// first turn writes what it held in the one staged publish that makes
    /// the session visible (`writeFirstTurn`, `stage`,
    /// `src/core/session_manager/session.zig:503-539@481104fd`). A seed that
    /// fails fails the create, and nothing is published.
    pub fn create_with(
        &self,
        id: SessionId,
        spec: NewSession,
        seed: impl FnOnce(&Path) -> io::Result<()>,
    ) -> Result<WritableSession, SessionError> {
        if self.unsaved {
            // No directory, so no seed: what it would have written stays where
            // the caller holds it.
            drop(seed);
            return self.start(id, spec, None);
        }
        self.require_writable()?;
        let dir = self.session_dir(&id);
        match fs::create_dir(&dir) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                return Err(SessionError::AlreadyExists {
                    id: id.as_str().to_string(),
                })
            }
            Err(err) => return Err(io_error(&dir, err)),
        }
        set_private_dir_mode(&dir)?;
        seed(&dir).map_err(|err| io_error(&dir, err))?;

        let log_path = dir.join(EVENTS_FILE);
        let file = create_private_file(&log_path)?;
        // Held for the whole life of the handle. A fresh id cannot already be
        // open, but taking the lock here rather than only in `resume` means
        // "a `WritableSession` owns its log" is a property of the type instead
        // of a property of one of its two constructors.
        lock_exclusive(&file, &log_path, &id)?;
        self.start(id, spec, Some(Disk { dir, file }))
    }

    /// A new session's first event, appended and published, on `disk` or --
    /// for [`Self::unsaved`]'s -- nowhere.
    fn start(
        &self,
        id: SessionId,
        spec: NewSession,
        disk: Option<Disk>,
    ) -> Result<WritableSession, SessionError> {
        let mut session = WritableSession {
            id: id.clone(),
            disk,
            log_generation: new_identifier(),
            written_bytes: 0,
            published_bytes: 0,
            hasher: Sha256::new(),
            next_seq: 1,
            event_ids: BTreeSet::new(),
            state: DurableState::empty(),
            manifest: None,
            poisoned: None,
        };

        self.append(
            &mut session,
            SessionEvent::SessionStarted {
                id: id.as_str().to_string(),
                origin_workspace_root: workspace_key(&spec.origin_workspace_root),
                workspace_root: workspace_key(&spec.workspace_root),
                model: spec.model,
                permission_mode: spec.permission_mode.label().to_string(),
                provider: spec.provider.map(|provider| provider.label().to_string()),
                forked_from: None,
            },
        )?;
        self.publish(&mut session)?;
        Ok(session)
    }

    /// Appends one event and makes it durable, without publishing it.
    ///
    /// After this returns, the bytes are on the disk and `fsync`ed, and no
    /// reader can see them. That gap is the whole point: it is where a crash is
    /// allowed to happen.
    pub fn append(
        &self,
        session: &mut WritableSession,
        event: SessionEvent,
    ) -> Result<(), SessionError> {
        // An unsaved session is appended to by the store that opened it, which
        // is not writable: the one write it takes is to its own memory.
        if session.disk.is_some() {
            self.require_writable()?;
        }
        session.check_usable()?;

        let mut event_id = new_identifier();
        while session.event_ids.contains(&event_id) {
            event_id = new_identifier();
        }
        let envelope = EventEnvelope {
            schema_version: EVENT_SCHEMA_VERSION,
            log_generation: session.log_generation.clone(),
            seq: session.next_seq,
            event_id,
            timestamp_ms: self.clock.now_ms(),
            event,
        };
        let line = envelope.encode().map_err(|err| SessionError::Corrupt {
            id: session.id.as_str().to_string(),
            detail: err.to_string(),
        })?;
        if let Some(disk) = session.disk.as_mut() {
            disk.append(
                &session.id,
                session.written_bytes,
                line.as_bytes(),
                &mut session.poisoned,
            )?;
        }

        session.hasher.update(line.as_bytes());
        session.written_bytes += line.len() as u64;
        session.next_seq += 1;
        session.event_ids.insert(envelope.event_id.clone());

        // The event xfx just wrote is one xfx built, so a reduction failure here
        // is a defect rather than a bad input. It still fails closed: the
        // session stops accepting writes and the unpublished bytes stay
        // invisible to every reader.
        if let Err(detail) = apply(&mut session.state, &envelope) {
            session.poisoned = Some(detail.clone());
            return Err(SessionError::Corrupt {
                id: session.id.as_str().to_string(),
                detail,
            });
        }
        Ok(())
    }

    /// Publishes everything appended so far by atomically replacing the manifest.
    ///
    /// This is the only operation that changes what a reader sees.
    pub fn publish(&self, session: &mut WritableSession) -> Result<(), SessionError> {
        session.check_usable()?;
        // An unsaved session has no reader: what it appended is all there is.
        let Some(disk) = session.disk.as_ref() else {
            session.published_bytes = session.written_bytes;
            return Ok(());
        };
        self.require_writable()?;
        if session.written_bytes == session.published_bytes {
            return Ok(());
        }

        let digest = hex(&session.hasher.clone().finalize());
        let manifest = SessionManifest::from_state(
            &session.state,
            session.written_bytes,
            digest,
            &session.log_generation,
        );
        self.write_manifest(&disk.dir, &manifest)?;
        session.published_bytes = session.written_bytes;
        session.manifest = Some(manifest);
        Ok(())
    }

    fn write_manifest(&self, dir: &Path, manifest: &SessionManifest) -> Result<(), SessionError> {
        let mut body = serde_json::to_string(manifest).map_err(|err| SessionError::Corrupt {
            id: manifest.id.clone(),
            detail: format!("cannot encode the manifest: {err}"),
        })?;
        body.push('\n');
        if body.len() as u64 > MAX_MANIFEST_BYTES {
            return Err(SessionError::Corrupt {
                id: manifest.id.clone(),
                detail: format!("the manifest exceeds its {MAX_MANIFEST_BYTES}-byte limit"),
            });
        }

        replace_private_file(dir, MANIFEST_FILE, body.as_bytes())?;
        // Failed or staged publications must not lend a row to a future ID.
        #[cfg(unix)]
        if dir.parent() == Some(self.sessions_dir.as_path()) {
            super::index::publish(
                &self.profile_dir,
                dir,
                SessionSummary::from_manifest(manifest),
                body.as_bytes(),
            );
        }
        Ok(())
    }

    // -- reading ------------------------------------------------------------

    /// Every session the filter admits, newest first.
    ///
    /// A session that cannot be trusted is counted and skipped rather than
    /// failing the listing: one damaged directory must not make the other
    /// twenty unreadable.
    ///
    /// # Determinism under the scan cap
    ///
    /// The whole directory is read and sorted *before* anything is dropped. A
    /// cap applied to `read_dir`'s own order would make which sessions exist a
    /// function of the filesystem's iteration order, which is the worst possible
    /// answer: `xfx session last` would silently continue an arbitrary old
    /// conversation on one run and a different one on the next.
    ///
    /// When the cap does bite, the *lexicographically greatest* names survive.
    /// A generated id begins with a zero-padded creation time, so that keeps the
    /// newest candidates, which is what `last` and a listing both want. The
    /// caller is told with `truncated` rather than left to infer it from a round
    /// number of rows.
    pub fn list(&self, filter: &ListFilter) -> Result<SessionList, SessionError> {
        self.list_with(filter, true, || false)
            .map(|result| result.expect("the caller never cancels"))
    }

    /// The picker may stop a scan when it closes. A cancelled scan returns
    /// no partial page, even when some summaries were already read.
    pub fn list_cancellable(
        &self,
        filter: &ListFilter,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<Option<SessionList>, SessionError> {
        // A notification may be consumed exactly once by the index reader
        // or by replay. Preserve it until the outer scan returns no page.
        let mut stopped = false;
        self.list_with(filter, true, || {
            stopped = stopped || cancelled();
            stopped
        })
    }

    fn list_with(
        &self,
        filter: &ListFilter,
        use_index: bool,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<Option<SessionList>, SessionError> {
        if cancelled() {
            return Ok(None);
        }
        // Before `read_dir`, and on both directories. Checking after the open
        // would mean following the link first and objecting afterwards, and
        // checking only `sessions` would leave a swapped `~/.xfx` unexamined --
        // which redirects `sessions` along with everything else under it.
        self.verify_store_dirs()?;

        let mut summaries: Vec<SessionSummary> = Vec::new();
        let mut skipped = 0usize;

        let entries = match fs::read_dir(&self.sessions_dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Ok(Some(SessionList {
                    scope: filter.scope.label(),
                    sessions: Vec::new(),
                    has_more: false,
                    truncated: false,
                    skipped_invalid: 0,
                }))
            }
            Err(err) => return Err(io_error(&self.sessions_dir, err)),
        };

        let mut names: Vec<String> = Vec::new();
        for entry in entries {
            if cancelled() {
                return Ok(None);
            }
            let entry = entry.map_err(|err| io_error(&self.sessions_dir, err))?;
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
        // Deterministic before anything else: two runs consider the same
        // directories in the same order, whatever the filesystem felt like.
        names.sort();
        let truncated = names.len() > self.scan_cap;
        if truncated {
            // Keep the tail, which is the newest under the id scheme.
            names.drain(..names.len() - self.scan_cap);
        }

        #[cfg(unix)]
        let mut index = if use_index && !names.is_empty() {
            super::index::Catalog::load(&self.profile_dir, &mut cancelled)
        } else {
            super::index::Catalog::default()
        };
        #[cfg(not(unix))]
        let _ = use_index;

        for name in names {
            if cancelled() {
                return Ok(None);
            }
            let Ok(id) = SessionId::parse(&name) else {
                skipped += 1;
                continue;
            };
            #[cfg(unix)]
            let stale = match index.take(&id, &self.session_dir(&id)) {
                super::index::Lookup::Hit(summary) => {
                    summaries.push(summary);
                    continue;
                }
                super::index::Lookup::Stale => true,
                super::index::Lookup::Missing => false,
            };
            #[cfg(not(unix))]
            let stale = false;
            match self.summary_of(&id, stale, &mut cancelled) {
                Ok(summary) => summaries.push(summary),
                Err(_) => skipped += 1,
            }
        }

        if cancelled() {
            return Ok(None);
        }
        if let ListScope::CurrentWorkspace(root) = &filter.scope {
            let key = workspace_key(root);
            summaries.retain(|summary| summary.workspace_root == key);
        }

        // Newest first; ties broken by id, descending, so the order is total.
        summaries.sort_by(|left, right| {
            right
                .updated_at_ms
                .cmp(&left.updated_at_ms)
                .then_with(|| right.id.cmp(&left.id))
        });

        let has_more = summaries.len() > filter.limit;
        summaries.truncate(filter.limit);
        if cancelled() {
            return Ok(None);
        }
        Ok(Some(SessionList {
            scope: filter.scope.label(),
            sessions: summaries,
            has_more,
            truncated,
            skipped_invalid: skipped,
        }))
    }

    /// One session, replayed and cross-checked against its manifest.
    pub fn detail(
        &self,
        selector: &Selector,
        workspace: &Path,
    ) -> Result<SessionDetail, SessionError> {
        // At the entry, for every selector. `Selector::Last` reaches this check
        // through `list`, but an exact id does not go anywhere near a listing --
        // so relying on that would mean `xfx session --id X` read through a
        // swapped `~/.xfx` that `xfx sessions` had already refused.
        self.verify_store_dirs()?;
        let id = self.resolve(selector, workspace)?;
        let manifest = self.read_manifest(&id)?;
        let load = Load {
            bytes: 0,
            turns: crate::output::MAX_DETAIL_TURNS,
        };
        let replay = self.replay(&id, &manifest, load)?;
        Ok(SessionDetail {
            summary: SessionSummary::from_manifest(&replay.manifest),
            manifest: replay.manifest,
            state: replay.state,
        })
    }

    /// Whether some process has session `id` open for writing: a look at the
    /// lock a writer holds for as long as it is ([`lock_exclusive`]).
    pub(crate) fn is_open(&self, id: &SessionId) -> bool {
        #[cfg(unix)]
        {
            use rustix::fs::{flock, FlockOperation};
            // Let go of with the file, as this returns.
            File::open(self.session_dir(id).join(EVENTS_FILE)).is_ok_and(|log| {
                flock(&log, FlockOperation::NonBlockingLockShared)
                    == Err(rustix::io::Errno::WOULDBLOCK)
            })
        }
        #[cfg(not(unix))]
        {
            let _ = id;
            false
        }
    }

    /// Reopens a session for writing, truncating any unpublished crash tail.
    ///
    /// `Selector::Last` is scoped to `workspace` and never leaves it. An exact
    /// id names a session of any folder, and one of a folder that still exists
    /// and is not this one is refused with nothing written
    /// ([`SessionError::OtherFolder`]). A folder that is gone leaves its
    /// session here: a [`SessionEvent::WorkspaceRebound`] before the turn
    /// runs, so the move is a fact in the log rather than a silent
    /// reinterpretation of every relative path in the history.
    pub fn resume(&self, selector: &Selector, workspace: &Path) -> Result<Resumed, SessionError> {
        self.resume_within(selector, workspace, Wait::Grace, Elsewhere::Refuse)
    }

    /// [`Self::resume`], refusing at once when another process holds the
    /// session rather than waiting out [`LOCK_RETRY_BUDGET`] for it.
    ///
    /// The `/resume` picker's (`resumeSelectedSession` takes the lock with a
    /// zero deadline, `app_session_runtime.zig:2263-2265`): what a person
    /// picking from a list is owed for a session open elsewhere is the reason,
    /// at once, on the row they picked -- and the runtime thread that asks is
    /// one a prompt typed next would otherwise wait behind.
    ///
    /// `elsewhere` is what the person has said of a session of another folder.
    pub fn resume_without_waiting(
        &self,
        selector: &Selector,
        workspace: &Path,
        elsewhere: Elsewhere,
    ) -> Result<Resumed, SessionError> {
        self.resume_within(selector, workspace, Wait::None, elsewhere)
    }

    /// The folder session `id` works in, as its manifest names it.
    pub(crate) fn folder(&self, id: &SessionId) -> Result<PathBuf, SessionError> {
        self.verify_store_dirs()?;
        Ok(self.read_manifest(id)?.manifest.workspace_root.into())
    }

    fn resume_within(
        &self,
        selector: &Selector,
        workspace: &Path,
        wait: Wait,
        elsewhere: Elsewhere,
    ) -> Result<Resumed, SessionError> {
        self.require_writable()?;
        self.verify_store_dirs()?;
        let id = self.resolve(selector, workspace)?;
        let dir = self.session_dir(&id);
        verify_private(&dir, 0o700)?;
        verify_private(&dir.join(EVENTS_FILE), 0o600)?;
        verify_private(&dir.join(MANIFEST_FILE), 0o600)?;

        // The lock comes before the manifest is read and long before the log is
        // truncated. Ordering it the other way would let two writers each read
        // the same boundary, and then the loser would still have removed the
        // winner's unpublished bytes on its way to being refused.
        let log_path = dir.join(EVENTS_FILE);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&log_path)
            .map_err(|err| io_error(&log_path, err))?;
        lock_exclusive_within(&file, &log_path, &id, wait)?;

        let manifest = self.read_manifest(&id)?;
        // Before the log is read, and long before anything is written. The
        // replay below holds the log to the folder the manifest names.
        let standing = folder::standing(&manifest.manifest.workspace_root, workspace);
        if standing == Standing::Elsewhere && elsewhere == Elsewhere::Refuse {
            return Err(SessionError::OtherFolder {
                session: Box::new(SessionSummary::from_manifest(&manifest.manifest)),
                here: workspace_key(workspace),
            });
        }
        let replay = self.replay(&id, &manifest, self.load())?;
        let upgrade = manifest.incomplete();
        let manifest = replay.manifest;

        // The images its prompts carried, found beside the log now and read
        // by each request of the continued conversation -- and before
        // anything below writes, so a session one of them makes unreadable is
        // refused exactly as it was found.
        let mut state = replay.state;
        if let Some(error) = read_snapshots(&dir, &mut state) {
            return Err(SessionError::Unreadable {
                id: id.as_str().to_string(),
                error,
            });
        }

        // The tail past the boundary is not part of this session and never will
        // be: the next append has to own the offset it starts at. Only when
        // there is one: a same-length truncate still moves the log's
        // modification time on some filesystems (APFS does), and a session
        // opened and left is one nobody changed.
        let length = file
            .metadata()
            .map_err(|err| io_error(&log_path, err))?
            .len();
        if length != manifest.event_log_bytes {
            file.set_len(manifest.event_log_bytes)
                .map_err(|err| io_error(&log_path, err))?;
            file.sync_data().map_err(|err| io_error(&log_path, err))?;
        }

        // Only a verified, locked writable open upgrades absent summary
        // counts (fx@1da8221ca src/core/session_manager/session.zig:1459).
        // A rebind will already publish a complete manifest.
        let requested = workspace_key(workspace);
        let rebound = state.workspace_root != requested;
        if upgrade && !rebound {
            self.write_manifest(&dir, &manifest)?;
        }
        let mut session = WritableSession {
            id,
            disk: Some(Disk { dir, file }),
            log_generation: manifest.log_generation.clone(),
            written_bytes: manifest.event_log_bytes,
            published_bytes: manifest.event_log_bytes,
            hasher: replay.hasher,
            next_seq: manifest.last_event_seq + 1,
            event_ids: replay.event_ids,
            state,
            manifest: Some(manifest),
            poisoned: None,
        };

        let mut moved = None;
        if rebound {
            let previous = session.state.workspace_root.clone();
            // Another name for the same folder is written down and moves
            // nothing.
            moved = (standing != Standing::Here).then(|| Moved {
                from: previous.clone(),
                to: requested.clone(),
                gone: standing == Standing::Gone,
            });
            self.append(
                &mut session,
                SessionEvent::WorkspaceRebound {
                    previous_workspace_root: previous,
                    workspace_root: requested,
                },
            )?;
            self.publish(&mut session)?;
        }
        Ok(Resumed { session, moved })
    }

    // -- internals ----------------------------------------------------------

    /// What an open for writing holds: the newest turns within
    /// [`LOADED_BYTES`], and the newest of all whatever its size.
    fn load(&self) -> Load {
        Load {
            bytes: self.loaded_bytes,
            turns: 1,
        }
    }

    fn require_writable(&self) -> Result<(), SessionError> {
        if self.writable {
            return Ok(());
        }
        if self.unsaved {
            return Err(SessionError::Unavailable {
                detail: NO_STORE.to_string(),
            });
        }
        Err(SessionError::Unavailable {
            detail: "this session store was opened read-only".to_string(),
        })
    }

    /// Checks both directories the store lives in, outermost first.
    ///
    /// Both, because they nest: a safe `sessions` inside a symlinked `~/.xfx` is
    /// not safe, it is somebody else's `sessions`. Outermost first, so the
    /// diagnostic names the outer problem rather than a symptom of it.
    ///
    /// Absence is not a failure -- a machine that has never run `ask` has
    /// neither directory, and reading from it is an empty answer rather than an
    /// error.
    fn verify_store_dirs(&self) -> Result<(), SessionError> {
        if self.unsaved {
            return Err(SessionError::Unavailable {
                detail: NO_STORE.to_string(),
            });
        }
        verify_store_dir(&self.profile_dir)?;
        verify_store_dir(&self.sessions_dir)
    }

    /// Turns a selector into an id, without reading any log.
    fn resolve(&self, selector: &Selector, workspace: &Path) -> Result<SessionId, SessionError> {
        match selector {
            Selector::Last => {
                // A checksum detects damage, not authorship. Never let even
                // a forged, self-consistent cache row select another session.
                let listed = self
                    .list_with(
                        &ListFilter::new(ListScope::CurrentWorkspace(workspace.to_path_buf())),
                        false,
                        || false,
                    )?
                    .expect("the selector never cancels");
                let Some(summary) = listed.sessions.first() else {
                    return Err(SessionError::NoSession {
                        detail: format!(
                            "no saved session belongs to {}; run `xfx ask` here first, \
                             or name a session id",
                            workspace.display()
                        ),
                    });
                };
                SessionId::parse(&summary.id)
            }
            Selector::Id(id) => {
                let dir = self.session_dir(id);
                if !dir.is_dir() {
                    return Err(SessionError::NoSession {
                        detail: format!("there is no session `{id}`"),
                    });
                }
                Ok(id.clone())
            }
        }
    }

    /// Without an index, a complete manifest and log length still suffice.
    /// If a previously indexed pair changed or a legacy count is absent,
    /// verify the published bytes before using it.
    fn summary_of(
        &self,
        id: &SessionId,
        stale: bool,
        cancelled: &mut impl FnMut() -> bool,
    ) -> Result<SessionSummary, SessionError> {
        let projection = self.read_manifest(id)?;
        if stale || projection.incomplete() {
            let load = Load { bytes: 0, turns: 1 };
            let replay = self.replay_with(id, &projection, load, cancelled)?;
            return Ok(SessionSummary::from_manifest(&replay.manifest));
        }
        let log = self.session_dir(id).join(EVENTS_FILE);
        let metadata = fs::symlink_metadata(&log).map_err(|err| io_error(&log, err))?;
        if !metadata.is_file() || metadata.len() < projection.manifest.event_log_bytes {
            return Err(SessionError::Corrupt {
                id: id.as_str().to_string(),
                detail: "the log is not a regular file holding the published bytes".to_string(),
            });
        }
        Ok(SessionSummary::from_manifest(&projection.manifest))
    }

    fn read_manifest(&self, id: &SessionId) -> Result<Projection, SessionError> {
        let dir = self.session_dir(id);
        let corrupt = |detail: String| SessionError::Corrupt {
            id: id.as_str().to_string(),
            detail,
        };
        match fs::symlink_metadata(&dir) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(corrupt(
                    "the session path is not a directory; xfx will not follow it".to_string(),
                ))
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(SessionError::NoSession {
                    detail: format!("there is no session `{id}`"),
                })
            }
            Err(err) => return Err(io_error(&dir, err)),
        }

        let path = dir.join(MANIFEST_FILE);
        let file = match open_regular(&path) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(corrupt("the session has no published manifest".to_string()))
            }
            Err(err) => return Err(io_error(&path, err)),
        };
        let mut body = Vec::new();
        file.take(MAX_MANIFEST_BYTES + 1)
            .read_to_end(&mut body)
            .map_err(|err| io_error(&path, err))?;
        if body.len() as u64 > MAX_MANIFEST_BYTES {
            return Err(corrupt(
                "the manifest is not a bounded regular file".to_string(),
            ));
        }
        let projection = Projection::decode(&body).map_err(|err| corrupt(err.to_string()))?;
        projection.manifest.validate(id).map_err(corrupt)?;
        Ok(projection)
    }

    fn replay(
        &self,
        id: &SessionId,
        projection: &Projection,
        load: Load,
    ) -> Result<Replay, SessionError> {
        self.replay_with(id, projection, load, &mut || false)
    }

    /// Reads exactly the published bytes, once, and rebuilds the state from
    /// them, holding the steps of the turns `load` asks for.
    fn replay_with(
        &self,
        id: &SessionId,
        projection: &Projection,
        load: Load,
        cancelled: &mut impl FnMut() -> bool,
    ) -> Result<Replay, SessionError> {
        let mut manifest = projection.manifest.clone();
        let corrupt = |detail: String| SessionError::Corrupt {
            id: id.as_str().to_string(),
            detail,
        };
        let floor = manifest.event_log_bytes.saturating_sub(load.bytes);
        let mut state = DurableState::empty();
        let mut held = Held::default();
        let read = self.read_log(id, &manifest, cancelled, &mut |at, envelope| {
            if matches!(envelope.event, SessionEvent::UserMessage { .. }) {
                held.begin(&mut state, at, floor, load.turns);
            }
            apply(&mut state, &envelope).map_err(corrupt)
        })?;
        if projection.missing[0] {
            manifest.history_turns = state.turns.len() as u64;
        }
        if projection.missing[1] {
            manifest.permission_grants = state.grants.len() as u64;
        }
        if projection.missing[2] {
            manifest.total_input_tokens = state.total_input_tokens;
        }
        if projection.missing[3] {
            manifest.total_output_tokens = state.total_output_tokens;
        }
        manifest.agrees_with(&state).map_err(corrupt)?;

        Ok(Replay {
            manifest,
            state,
            event_ids: read.event_ids,
            hasher: read.hasher,
        })
    }

    /// Hands every published frame of `id`'s log to `each`, in order, with the
    /// byte it starts at, and checks the log against its manifest: its length,
    /// its digest and the order of its frames. One pass, which holds one frame
    /// at a time.
    ///
    /// A log whose bytes are not the published ones is refused as that,
    /// whatever its frames were taken for on the way.
    fn read_log(
        &self,
        id: &SessionId,
        manifest: &SessionManifest,
        cancelled: &mut impl FnMut() -> bool,
        each: &mut dyn FnMut(u64, EventEnvelope) -> Result<(), SessionError>,
    ) -> Result<ReadLog, SessionError> {
        let path = self.session_dir(id).join(EVENTS_FILE);
        let corrupt = |detail: String| SessionError::Corrupt {
            id: id.as_str().to_string(),
            detail,
        };
        let published = manifest.event_log_bytes;
        let file = open_regular(&path).map_err(|err| io_error(&path, err))?;
        let length = file.metadata().map_err(|err| io_error(&path, err))?.len();
        if length < published {
            return Err(corrupt(format!(
                "the manifest publishes {published} bytes but the log holds {length}"
            )));
        }

        let mut log = BufReader::with_capacity(64 * 1024, file).take(published);
        let mut hasher = Sha256::new();
        let mut event_ids: BTreeSet<String> = BTreeSet::new();
        let mut last_seq = 0u64;
        let mut line = Vec::new();
        let mut at = 0u64;
        let mut refused = None;
        while at < published {
            if cancelled() {
                return Err(io_error(&path, io::ErrorKind::Interrupted.into()));
            }
            line.clear();
            let read = Read::take(
                &mut log,
                crate::session::event::MAX_EVENT_FRAME_BYTES as u64,
            )
            .read_until(b'\n', &mut line)
            .map_err(|err| io_error(&path, err))?;
            if read == 0 {
                return Err(io_error(&path, io::ErrorKind::UnexpectedEof.into()));
            }
            hasher.update(&line);
            let starts = at;
            at += read as u64;
            if refused.is_some() {
                continue;
            }
            let checked = frame_of(&line, at == published).and_then(|envelope| {
                last_seq += 1;
                if envelope.seq != last_seq {
                    return Err(format!(
                        "the log jumps from sequence {} to {}",
                        last_seq - 1,
                        envelope.seq
                    ));
                }
                if envelope.log_generation != manifest.log_generation {
                    return Err(format!(
                        "event {} belongs to another log generation",
                        envelope.seq
                    ));
                }
                if !event_ids.insert(envelope.event_id.clone()) {
                    return Err(format!(
                        "event id {} appears more than once",
                        envelope.event_id
                    ));
                }
                Ok(envelope)
            });
            refused = checked
                .map_err(corrupt)
                .and_then(|envelope| each(starts, envelope))
                .err();
        }
        let digest = hex(&hasher.clone().finalize());
        if digest != manifest.event_log_sha256 {
            return Err(corrupt(format!(
                "the published bytes hash to {digest}, not the {} the manifest names",
                manifest.event_log_sha256
            )));
        }
        if let Some(refused) = refused {
            return Err(refused);
        }
        if last_seq != manifest.last_event_seq {
            return Err(corrupt(format!(
                "the manifest publishes through sequence {} but the log ends at {last_seq}",
                manifest.last_event_seq
            )));
        }
        Ok(ReadLog { hasher, event_ids })
    }
}

/// One line of a log, its newline included, as the frame it is; `last` is the
/// last of the published bytes.
fn frame_of(line: &[u8], last: bool) -> Result<EventEnvelope, String> {
    let Some(frame) = line.strip_suffix(b"\n") else {
        return Err(if last {
            "the published boundary does not land on the end of a frame".to_string()
        } else {
            "a frame of the log is over the frame limit".to_string()
        });
    };
    let text =
        std::str::from_utf8(frame).map_err(|_| "the published bytes are not UTF-8".to_string())?;
    EventEnvelope::decode(text).map_err(|err| err.to_string())
}

/// What [`SessionStore::read_log`] leaves its caller: what the next append
/// goes on from.
struct ReadLog {
    hasher: Sha256,
    event_ids: BTreeSet<String>,
}

/// How much of a log is held as its turns' steps: a turn's when it began
/// within the log's last `bytes`, or is one of its last `turns`. What else the
/// log says -- the title, the grants, each older turn's prompt and end -- is
/// read off the whole of it.
#[derive(Debug, Clone, Copy)]
struct Load {
    bytes: u64,
    turns: usize,
}

/// Where in a log each turn that has its steps in a state began, oldest first.
#[derive(Default)]
struct Held(VecDeque<u64>);

impl Held {
    /// A turn begins at byte `at`: those that began before `floor` leave their
    /// steps in the log, but for the newest, `turns` of them with this one.
    fn begin(&mut self, state: &mut DurableState, at: u64, floor: u64, turns: usize) {
        while self.0.len() >= turns && self.0.front().is_some_and(|began| *began < floor) {
            self.0.pop_front();
            state.leave_in_log();
        }
        self.0.push_back(at);
    }
}

/// Retain which counts were absent until replay has checked the digest,
/// event order and all fields the writer actually published.
struct Projection {
    manifest: SessionManifest,
    missing: [bool; 4],
}

impl Projection {
    fn incomplete(&self) -> bool {
        self.missing.contains(&true)
    }

    fn decode(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        let original = match serde_json::from_slice(bytes) {
            Ok(manifest) => {
                return Ok(Self {
                    manifest,
                    missing: [false; 4],
                })
            }
            Err(err) => err,
        };
        let value: serde_json::Value = serde_json::from_slice(bytes)?;
        let Some(fields) = value.as_object() else {
            return Err(original);
        };
        let keys = [
            "history_turns",
            "permission_grants",
            "total_input_tokens",
            "total_output_tokens",
        ];
        let missing = keys.map(|k| !fields.contains_key(k));
        if !missing.contains(&true) {
            return Err(original);
        }
        // Supply only absent keys, then run the original strict decoder on
        // the original fields. Round-tripping a Value would collapse duplicate
        // keys and could turn a corrupt manifest into an accepted one.
        let mut body = bytes.trim_ascii_end().to_vec();
        body.pop(); // closing brace of the object parsed above
        for (key, absent) in keys.iter().zip(missing) {
            if absent {
                write!(&mut body, ",\"{key}\":0").expect("write to Vec");
            }
        }
        body.push(b'}');
        Ok(Self {
            manifest: serde_json::from_slice(&body)?,
            missing,
        })
    }
}

fn open_regular(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a regular session file",
        ));
    }
    Ok(file)
}

struct Replay {
    manifest: SessionManifest,
    state: DurableState,
    event_ids: BTreeSet<String>,
    hasher: Sha256,
}

// ---------------------------------------------------------------------------
// the writable handle
// ---------------------------------------------------------------------------

/// An open session that may be appended to.
///
/// It owns the log's file handle, its running digest, and the state as of the
/// last appended event. Only [`SessionStore`] can move it forward, so a caller
/// cannot write a frame without going through the append/publish protocol.
#[derive(Debug)]
pub struct WritableSession {
    id: SessionId,
    /// Its directory and its open, locked log -- or, for a session
    /// [`SessionStore::unsaved`] opened, `None`: it is in memory only.
    disk: Option<Disk>,
    log_generation: String,
    /// Bytes appended and `fsync`ed, published or not.
    written_bytes: u64,
    /// Bytes a reader is allowed to see.
    published_bytes: u64,
    hasher: Sha256,
    next_seq: u64,
    event_ids: BTreeSet<String>,
    state: DurableState,
    manifest: Option<SessionManifest>,
    /// Set when an append produced a state xfx could not reduce. The session
    /// then accepts nothing more, so the damage cannot be published.
    poisoned: Option<String>,
}

impl WritableSession {
    pub fn id(&self) -> &SessionId {
        &self.id
    }

    /// The session's directory; `None` for an unsaved one, which has none.
    pub fn dir(&self) -> Option<&Path> {
        self.disk.as_ref().map(|disk| disk.dir.as_path())
    }

    /// The state as of the last appended event, published or not.
    pub fn state(&self) -> &DurableState {
        &self.state
    }

    /// The last published manifest, when one exists.
    pub fn manifest(&self) -> Option<&SessionManifest> {
        self.manifest.as_ref()
    }

    /// How many bytes of the log a reader would currently see.
    pub fn published_bytes(&self) -> u64 {
        self.published_bytes
    }

    /// How many durable bytes are not yet published -- the crash window.
    pub fn pending_bytes(&self) -> u64 {
        self.written_bytes - self.published_bytes
    }

    fn check_usable(&self) -> Result<(), SessionError> {
        match &self.poisoned {
            None => Ok(()),
            Some(detail) => Err(SessionError::Corrupt {
                id: self.id.as_str().to_string(),
                detail: detail.clone(),
            }),
        }
    }
}

/// Lets go of the log's lock as the handle goes, rather than when the last
/// descriptor for its file description closes.
///
/// Those are not the same moment. A child another thread is starting holds a
/// copy of every descriptor from its `fork` (or Linux's `posix_spawn`, which
/// is a `clone` too) until its `execve`, and the lock is the file
/// description's, so it outlives this handle by that window. A resume that
/// does not wait -- the `/resume` picker's -- would refuse a session nobody
/// is writing. An explicit unlock on any descriptor of the description
/// releases it for all of them (`flock(2)`, on Linux and on macOS alike).
#[cfg(unix)]
impl Drop for Disk {
    fn drop(&mut self) {
        // Nothing to do about a failure: the descriptor closes next, and the
        // kernel releases the lock at the last close as it always did.
        let _ = rustix::fs::flock(&self.file, rustix::fs::FlockOperation::Unlock);
    }
}

/// A saved session's half on the disk: its directory, and its log, open and
/// locked for the life of the handle.
#[derive(Debug)]
struct Disk {
    dir: PathBuf,
    file: File,
}

impl Disk {
    /// Writes `line` at `offset` and makes it durable.
    ///
    /// The offset this append is about to claim has to still mean what it
    /// meant when the handle was opened. The advisory lock keeps another
    /// *xfx* out; this keeps anything else -- an editor, a sync client, a
    /// second writer on a filesystem that does not honor `flock` -- from being
    /// written over in silence. Refusing here is what makes the log's "one
    /// writer per session" claim a checked fact rather than a hope.
    fn append(
        &mut self,
        id: &SessionId,
        offset: u64,
        line: &[u8],
        poisoned: &mut Option<String>,
    ) -> Result<(), SessionError> {
        let log_path = self.dir.join(EVENTS_FILE);
        let actual = self
            .file
            .metadata()
            .map_err(|err| io_error(&log_path, err))?
            .len();
        if actual != offset {
            *poisoned = Some(format!(
                "the log was {offset} bytes when this turn started and is {actual} now"
            ));
            return Err(SessionError::LogDiverged {
                id: id.as_str().to_string(),
                expected: offset,
                actual,
            });
        }
        self.file
            .seek(SeekFrom::Start(offset))
            .map_err(|err| io_error(&log_path, err))?;
        self.file
            .write_all(line)
            .map_err(|err| io_error(&log_path, err))?;
        self.file.flush().map_err(|err| io_error(&log_path, err))?;
        // Durable before it is published, never the other way round.
        self.file
            .sync_data()
            .map_err(|err| io_error(&log_path, err))
    }
}

// ---------------------------------------------------------------------------
// the journal adapter
// ---------------------------------------------------------------------------

/// Writes a running turn's events into a session, one durable step at a time.
///
/// Persistence is best-effort *from the turn's point of view*: a failure is
/// remembered here and reported by the caller rather than changing the turn's
/// outcome. That is the honest split. The user's answer already arrived; the
/// truthful report is "here is your answer, and xfx could not record it", not a
/// turn retroactively declared to have failed. Nothing is silently lost either:
/// unpublished bytes are invisible, so a partial record is never resumed as a
/// whole one.
#[derive(Debug)]
pub struct SessionRecorder {
    store: SessionStore,
    session: WritableSession,
    failure: Option<String>,
}

impl SessionRecorder {
    pub fn new(store: SessionStore, session: WritableSession) -> Self {
        Self {
            store,
            session,
            failure: None,
        }
    }

    pub fn id(&self) -> &SessionId {
        self.session.id()
    }

    /// Where this session's saved-session permission rules are kept
    /// (`crate::permission::session_rules`), beside its log.
    pub fn permission_rules_path(&self) -> std::path::PathBuf {
        crate::permission::session_rules::path_in(&self.store.session_dir(self.session.id()))
    }

    pub fn state(&self) -> &DurableState {
        self.session.state()
    }

    /// The first persistence failure, if there was one.
    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    /// Appends one event and publishes it.
    pub fn commit(&mut self, event: SessionEvent) {
        if self.failure.is_some() {
            return;
        }
        let kind = event.kind();
        let outcome = self
            .store
            .append(&mut self.session, event)
            .and_then(|()| self.store.publish(&mut self.session));
        if let Err(err) = outcome {
            self.failure = Some(format!("cannot record the `{kind}` session event: {err}"));
        }
    }

    /// Concludes the turn the session's last process left, if it left one:
    /// said by whoever opened the session, before the first thing it does with
    /// the conversation. Until then the log is as it was found.
    pub fn conclude_left_turn(&mut self) {
        if self.state().open_turn().is_some() {
            self.commit(SessionEvent::TurnConcluded {
                outcome: TurnConclusion::left(),
            });
        }
    }

    /// Makes durable every approval in `granted` this log does not already
    /// carry, so an "always" answered during a turn survives to the next
    /// resume.
    ///
    /// **One method rather than one per front end.** `xfx ask`, the line shell
    /// and the TUI all collect approvals into a shared permission ledger and
    /// all owe the same step after the turn; three copies of it is three places
    /// for a surface to quietly stop taking it, which is exactly how the TUI
    /// shipped without one. Callers pass the ledger's grants (`to_vec` first --
    /// a commit is a disk write and the ledger is behind a lock) and this
    /// decides what is new.
    ///
    /// **Judged against the log's own grants, not against a snapshot the caller
    /// took.** The log is what a resume reads, so "already recorded" is a
    /// question only the log can answer -- and a surface that holds one
    /// conversation across many turns would otherwise have to keep its snapshot
    /// in step by hand, turn after turn, forever.
    pub fn record_new_grants(&mut self, granted: &[Grant]) {
        let unrecorded: Vec<Grant> = {
            let recorded = &self.state().grants;
            granted
                .iter()
                .filter(|grant| !recorded.contains(grant))
                .cloned()
                .collect()
        };
        for grant in unrecorded {
            self.commit(SessionEvent::PermissionGrantRecorded {
                tool: grant.tool,
                target: grant.target,
            });
        }
    }
}

impl SessionRecorder {
    /// Saves a copy of each of `images` beside the log and records them on the
    /// turn the last user message opened.
    ///
    /// The copies come first and the record after, so a log never names a copy
    /// that is not there; each is `images/` + [`crate::image::snapshot_name`],
    /// owner-only, written once and `fsync`ed, as upstream keeps its own
    /// (`session_store.zig:102-118`, mode 0600). A copy that cannot be written
    /// is this recorder's failure, reported after the turn like any other --
    /// the turn still sends the images, which it holds in memory.
    pub fn attach_images(&mut self, images: &[crate::image::Image]) -> Option<PathBuf> {
        if images.is_empty() || self.failure.is_some() {
            return None;
        }
        // An unsaved session keeps no copies of its own: the turn holds the
        // bytes it was handed, so every later request sends them again, each
        // named by xfx's copy outside the session -- a paste's, or an attached
        // file's temporary one (`crate::image::Image::own_copy`) -- and never
        // by the file it was attached from. Upstream's turn keeps
        // the bytes whether or not the session is saved (D44,
        // `src/core/session/session_store.zig:44-51@481104fd`; captured for
        // every session, inlined only into a saved one,
        // `src/core/app/app_session_runtime.zig:1332-1345@481104fd`).
        let Some(dir) = self.session.dir() else {
            self.commit(SessionEvent::ImagesAttached {
                images: images.iter().map(recorded_as_handed).collect(),
            });
            if self.failure.is_none() {
                if let Some(turn) = self.session.state.turns.last_mut() {
                    for (kept, image) in turn.images.iter_mut().zip(images) {
                        kept.snapshot = Snapshot::Loaded {
                            bytes: Arc::clone(&image.bytes),
                            // xfx's own copy: a paste's, or an attached
                            // file's temporary one -- never the file itself.
                            path: image.own_copy().map(Arc::from),
                        };
                    }
                }
            }
            return None;
        };
        if let Err(err) = save_snapshots(dir, images) {
            self.failure = Some(format!("cannot save the attached images: {err}"));
            return None;
        }
        let folder = dir.join(IMAGES_DIR);
        self.commit(SessionEvent::ImagesAttached {
            images: images
                .iter()
                .map(|image| RecordedImage {
                    id: image.id,
                    // A pasted clipboard image by the copy kept here, which a
                    // resumed card links and which outlives the paste's own.
                    path: if image.copied {
                        folder.join(image.snapshot_name()).display().to_string()
                    } else {
                        image.path.display().to_string()
                    },
                    media_type: image.media_type.label().to_string(),
                    sha256: image.sha256.clone(),
                    bytes: image.bytes.len() as u64,
                })
                .collect(),
        });
        if self.failure.is_some() {
            return None;
        }
        // The bytes are the ones just saved, so the state that re-sends them
        // holds them without reading them back.
        if let Some(turn) = self.session.state.turns.last_mut() {
            for (kept, image) in turn.images.iter_mut().zip(images) {
                kept.snapshot = Snapshot::Loaded {
                    bytes: Arc::clone(&image.bytes),
                    path: Some(Arc::from(folder.join(image.snapshot_name()))),
                };
            }
        }
        Some(folder)
    }
}

/// An image as an unsaved session records it: by the path it was handed
/// over from, there being no copy of it anywhere.
fn recorded_as_handed(image: &crate::image::Image) -> RecordedImage {
    RecordedImage {
        id: image.id,
        path: image.path.display().to_string(),
        media_type: image.media_type.label().to_string(),
        sha256: image.sha256.clone(),
        bytes: image.bytes.len() as u64,
    }
}

impl SessionRecorder {
    /// Saves a copy of each image the result of `call_id` carried and records
    /// them right behind that result, as [`Self::attach_images`] does a
    /// prompt's: the copies first, under [`crate::image::snapshot_name`] of
    /// each one's place in the result.
    pub fn attach_tool_images(&mut self, call_id: &str, images: &[crate::image::ToolImage]) {
        if images.is_empty() || self.failure.is_some() {
            return;
        }
        let recorded: Vec<RecordedImage> = images
            .iter()
            .zip(1u32..)
            .map(|(image, id)| RecordedImage {
                id,
                path: image.path.clone(),
                media_type: image.media_type.label().to_string(),
                sha256: crate::image::digest(&image.data),
                bytes: image.data.len() as u64,
            })
            .collect();
        let copies = recorded.iter().zip(images).map(|(record, image)| {
            (
                crate::image::snapshot_name(record.id, &record.sha256),
                record.sha256.as_str(),
                &image.data[..],
            )
        });
        let Some(dir) = self.session.dir() else {
            // Unsaved: the result's images are held as they were handed over,
            // and go out again as a prompt's do ([`Self::attach_images`]).
            self.commit(SessionEvent::ToolImagesAttached {
                call_id: call_id.to_string(),
                images: recorded,
            });
            if self.failure.is_none() {
                if let Some(TurnStep::ToolResult { images: kept, .. }) = self
                    .session
                    .state
                    .turns
                    .last_mut()
                    .and_then(|turn| turn.steps.last_mut())
                {
                    for (kept, image) in kept.iter_mut().zip(images) {
                        kept.snapshot = Snapshot::Loaded {
                            bytes: Arc::clone(&image.data),
                            path: None,
                        };
                    }
                }
            }
            return;
        };
        if let Err(err) = save_copies(dir, copies) {
            self.failure = Some(format!("cannot save a tool's images: {err}"));
            return;
        }
        let folder = dir.join(IMAGES_DIR);
        self.commit(SessionEvent::ToolImagesAttached {
            call_id: call_id.to_string(),
            images: recorded,
        });
        if self.failure.is_some() {
            return;
        }
        // Held as they were handed over, as a prompt's are.
        if let Some(TurnStep::ToolResult { images: kept, .. }) = self
            .session
            .state
            .turns
            .last_mut()
            .and_then(|turn| turn.steps.last_mut())
        {
            for (kept, image) in kept.iter_mut().zip(images) {
                kept.snapshot = Snapshot::Loaded {
                    bytes: Arc::clone(&image.data),
                    path: Some(Arc::from(folder.join(crate::image::snapshot_name(
                        kept.recorded.id,
                        &kept.recorded.sha256,
                    )))),
                };
            }
        }
    }
}

impl TurnJournal for SessionRecorder {
    fn record(&mut self, event: SessionEvent) {
        self.commit(event);
    }

    // The log keeps a change in its result's record
    // (`SessionEvent::ToolResult`'s `change`); this hand-over is for a
    // surface watching the turn, which a recorder is not.
    fn change_made(&mut self, _call_id: &str, _change: &crate::permission::ApprovalDiff) {}

    // What the screen showed in a result's place is the screen's; the log
    // keeps the result.
    fn presented(&mut self, _call_id: &str, _tool: &str, _text: &str) {}

    fn called(&mut self, call: &ModelCall) {
        self.commit(SessionEvent::UsageRecorded {
            input_tokens: None,
            output_tokens: None,
            turn_output_tokens: None,
            counted: None,
            call: Some(Box::new(call.clone())),
        });
    }

    fn state(&self) -> Option<&DurableState> {
        Some(SessionRecorder::state(self))
    }

    fn attach_images(&mut self, images: &[crate::image::Image]) -> Option<PathBuf> {
        SessionRecorder::attach_images(self, images)
    }

    fn attach_tool_images(&mut self, call_id: &str, images: &[crate::image::ToolImage]) {
        SessionRecorder::attach_tool_images(self, call_id, images);
    }
}

/// Writes each image's copy into `dir`'s [`IMAGES_DIR`], creating it
/// owner-only. A copy already there with the same name is the same bytes by
/// construction -- the name carries the digest -- and is checked rather than
/// trusted.
fn save_snapshots(dir: &Path, images: &[crate::image::Image]) -> Result<(), SessionError> {
    save_copies(
        dir,
        images.iter().map(|image| {
            (
                image.snapshot_name(),
                image.sha256.as_str(),
                &image.bytes[..],
            )
        }),
    )
}

/// Writes each `(name, sha256, bytes)` into `dir`'s [`IMAGES_DIR`] as
/// [`save_snapshots`] says.
fn save_copies<'a>(
    dir: &Path,
    copies: impl Iterator<Item = (String, &'a str, &'a [u8])>,
) -> Result<(), SessionError> {
    let folder = dir.join(IMAGES_DIR);
    match fs::create_dir(&folder) {
        Ok(()) => set_private_dir_mode(&folder)?,
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
        Err(err) => return Err(io_error(&folder, err)),
    }
    verify_private(&folder, 0o700)?;
    for (name, sha256, bytes) in copies {
        let path = folder.join(name);
        match create_private_file(&path) {
            Ok(mut file) => {
                file.write_all(bytes)
                    .and_then(|()| file.sync_all())
                    .map_err(|err| io_error(&path, err))?;
            }
            Err(SessionError::Io { source, .. })
                if source.kind() == io::ErrorKind::AlreadyExists =>
            {
                if let Err(reason) = read_snapshot(&path, sha256, bytes.len() as u64) {
                    return Err(SessionError::Io {
                        path,
                        source: io::Error::new(io::ErrorKind::AlreadyExists, reason.to_string()),
                    });
                }
            }
            Err(err) => return Err(err),
        }
    }
    sync_directory(&folder)
}

/// Whether a recorded image is one xfx could have written: a type it
/// attaches, a digest, and a size within the ceiling.
fn check_recorded(image: &RecordedImage) -> Result<(), String> {
    if crate::image::MediaType::parse(&image.media_type).is_none() {
        return Err(format!("an image names the type `{}`", image.media_type));
    }
    if !is_digest(&image.sha256) || image.bytes > crate::image::MAX_IMAGE_BYTES {
        return Err(format!(
            "image #{} has a digest or a size xfx would not have written",
            image.id
        ));
    }
    Ok(())
}

/// Points every image `state`'s turns carried at its copy in `dir`, read when
/// a request is built ([`Snapshot::Saved`]), and names the error a prompt
/// image's copy refuses the session with.
///
/// Upstream reads a prompt image's blob path as it reads the conversation and
/// checks only that the blob is a file there: it opens the session's blob
/// folder for reading without following a link and `stat`s the blob in it,
/// also without following one. Not there, or not a regular file, is
/// `InvalidSessionFormat`; a folder or `stat` that fails otherwise -- a link,
/// no permission -- is `Io`, handed up unchanged; either way the session does
/// not open (`decodeUser`, `imageBlobFailed`,
/// `session_adapter.zig:2871-2893@481104fd`; `blobExists`, `notFoundOr`,
/// `session.zig:1666-1681`; `openDir`, `storage.zig:135-143`; `stat`,
/// `:341-346`). Its bytes are the request's, and a tool's images are not
/// looked at until a request loads them (`materializeToolImages`,
/// `execution_memory.zig:993-1022`).
fn read_snapshots(dir: &Path, state: &mut DurableState) -> Option<&'static str> {
    let folder = dir.join(IMAGES_DIR);
    let at =
        |image: &TurnImage| crate::image::snapshot_name(image.recorded.id, &image.recorded.sha256);
    let mut opened = None;
    let mut refusal = None;
    // A turn left in the log sends no image.
    for turn in &mut state.turns[state.in_log..] {
        for image in &mut turn.images {
            let name = at(image);
            if refusal.is_none() {
                let found = opened
                    .get_or_insert_with(|| {
                        use rustix::fs::{Mode, OFlags};
                        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW;
                        rustix::fs::open(&folder, flags | OFlags::CLOEXEC, Mode::empty())
                    })
                    .as_ref()
                    .map_err(|err| *err)
                    .and_then(|folder| {
                        rustix::fs::statat(folder, &name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW)
                    });
                refusal = match found {
                    Err(rustix::io::Errno::NOENT) => Some("InvalidSessionFormat"),
                    Err(_) => Some("Io"),
                    Ok(stat)
                        if rustix::fs::FileType::from_raw_mode(stat.st_mode)
                            != rustix::fs::FileType::RegularFile =>
                    {
                        Some("InvalidSessionFormat")
                    }
                    Ok(_) => None,
                };
            }
            image.snapshot = Snapshot::Saved(Arc::from(folder.join(name)));
        }
        for step in &mut turn.steps {
            if let TurnStep::ToolResult { images, .. } = step {
                for image in images {
                    image.snapshot = Snapshot::Saved(Arc::from(folder.join(at(image))));
                }
            }
        }
    }
    refusal
}

/// Why a copy cannot be opened or read, in the system's words.
fn refused(what: &str, err: io::Error) -> Loss {
    let reason = format!("its saved copy cannot be {what}: {err}");
    if err.kind() == io::ErrorKind::PermissionDenied {
        Loss::Denied(reason)
    } else {
        Loss::Failed(reason)
    }
}

/// A copy beside the log, opened as upstream opens a blob -- its name
/// `lstat`ed first, as the blob check `stat`s one (`blobExists`,
/// `session.zig:1666-1681@481104fd`; `storage.zig:341-346`), so a pipe by that
/// name is not waited on; the file then opened without following a link and
/// judged by what was opened -- and its length.
fn open_copy(path: &Path) -> Result<(File, u64), Loss> {
    match fs::symlink_metadata(path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Err(Loss::Missing),
        Err(err) => return Err(refused("read", err)),
        Ok(metadata) if !metadata.is_file() => return Err(Loss::NotAFile),
        Ok(_) => {}
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|err| match err.kind() {
        io::ErrorKind::NotFound => Loss::Missing,
        _ if err.raw_os_error() == Some(libc::ELOOP) => Loss::NotAFile,
        _ => refused("opened", err),
    })?;
    let metadata = file.metadata().map_err(|err| refused("read", err))?;
    if !metadata.is_file() {
        return Err(Loss::NotAFile);
    }
    Ok((file, metadata.len()))
}

/// At most `limit` bytes of an opened copy.
fn read_from(file: File, length: u64, limit: u64) -> Result<Vec<u8>, Loss> {
    let mut bytes = Vec::with_capacity(usize::try_from(length.min(limit)).unwrap_or(0));
    file.take(limit)
        .read_to_end(&mut bytes)
        .map_err(|err| refused("read", err))?;
    Ok(bytes)
}

/// One copy, checked -- a regular file within the image limit, of the size it
/// was recorded with and the digest -- or why it cannot be used. The size is
/// judged from the file's metadata before a byte is read
/// (`loadVerifiedSnapshot`, `image_attachments.zig:1260-1320@481104fd`).
fn read_snapshot(path: &Path, sha256: &str, size: u64) -> Result<Arc<[u8]>, Loss> {
    let (file, length) = open_copy(path)?;
    if length > crate::image::MAX_IMAGE_BYTES {
        return Err(Loss::TooLarge);
    }
    if length != size {
        return Err(Loss::Changed);
    }
    let bytes = read_from(file, length, size)?;
    if bytes.len() as u64 != size || crate::image::digest(&bytes) != sha256 {
        return Err(Loss::Changed);
    }
    Ok(Arc::from(bytes))
}

// ---------------------------------------------------------------------------
// reduction
// ---------------------------------------------------------------------------

/// Folds one event into the state, or says why it cannot be part of this log.
///
/// Every refusal here is a structural impossibility rather than a taste: an
/// assistant step with no turn to belong to, a turn that concludes twice, a
/// rebind that names a binding the session never had. A log that contains one is
/// not a log xfx wrote.
fn apply(state: &mut DurableState, envelope: &EventEnvelope) -> Result<(), String> {
    let is_start = matches!(envelope.event, SessionEvent::SessionStarted { .. });
    if (envelope.seq == 1) != is_start {
        return Err(
            "the first event of a log is `session_started`, and only the first one is".to_string(),
        );
    }

    match &envelope.event {
        SessionEvent::SessionStarted {
            id,
            origin_workspace_root,
            workspace_root,
            model,
            permission_mode,
            provider,
            forked_from,
        } => {
            let mode = PermissionMode::parse(permission_mode)
                .ok_or_else(|| format!("unknown permission mode `{permission_mode}`"))?;
            // The origin a fork names is an id a session could be stored
            // under, another session's, and a frame of its log: what
            // [`SessionStore::fork`] writes, and nothing a reader would have
            // to second-guess before it names it.
            if let Some(origin) = forked_from {
                if SessionId::parse(&origin.id).is_err() || origin.id == *id || origin.seq == 0 {
                    return Err("a fork names an origin xfx would not have written".to_string());
                }
            }
            state.id = id.clone();
            state.created_at_ms = envelope.timestamp_ms;
            state.origin_workspace_root = origin_workspace_root.clone();
            state.workspace_root = workspace_root.clone();
            state.model = model.clone();
            state.provider = provider.clone();
            state.permission_mode = mode;
        }
        SessionEvent::WorkspaceRebound {
            previous_workspace_root,
            workspace_root,
        } => {
            if *previous_workspace_root != state.workspace_root {
                return Err(format!(
                    "a rebind names `{previous_workspace_root}` as the previous workspace, \
                     but the session was bound to `{}`",
                    state.workspace_root
                ));
            }
            state.workspace_root = workspace_root.clone();
        }
        SessionEvent::PreferencesChanged {
            model,
            permission_mode,
            provider,
            effort,
            fast_mode,
            ultrafast_mode,
        } => {
            if let Some(model) = model {
                state.model = model.clone();
            }
            if let Some(provider) = provider {
                state.provider = Some(provider.clone());
            }
            if let Some(raw) = permission_mode {
                state.permission_mode = PermissionMode::parse(raw)
                    .ok_or_else(|| format!("unknown permission mode `{raw}`"))?;
            }
            if effort.is_some() || fast_mode.is_some() || ultrafast_mode.is_some() {
                let mut settings = state.turn_settings.clone().unwrap_or_default();
                if let Some(raw) = effort {
                    settings.effort = crate::provider::effort::Effort::parse(raw)
                        .ok_or_else(|| format!("unknown reasoning effort `{raw}`"))?;
                }
                if let Some(on) = fast_mode {
                    settings.fast = *on;
                }
                if let Some(on) = ultrafast_mode {
                    settings.ultrafast = *on;
                }
                state.turn_settings = Some(settings);
            }
        }
        SessionEvent::ProjectContextRecorded { sources, .. } => {
            state.context_sources = sources.clone();
        }
        SessionEvent::UserMessage { text } => {
            // A turn another one follows is not running. A log from before a
            // left turn was concluded has it so.
            if let Some(before) = state.turns.last_mut().filter(|turn| turn.outcome.is_none()) {
                before.outcome = Some(TurnConclusion::left());
            }
            state.turns.push(HistoryTurn {
                user: text.clone(),
                images: Vec::new(),
                // A turn sets the goal it carries active before it opens.
                goal: state
                    .goal
                    .as_ref()
                    .is_some_and(|goal| goal.status == crate::goal::Status::Active),
                steps: Vec::new(),
                outcome: None,
                timing: TurnTiming {
                    started_at_ms: envelope.timestamp_ms,
                    ..TurnTiming::default()
                },
                seqs: TurnSeqs {
                    opened: envelope.seq,
                    last: envelope.seq,
                    ..TurnSeqs::default()
                },
            });
        }
        SessionEvent::ImagesAttached { images } => {
            let turn = open_turn(state, "an image", envelope.seq)?;
            // Right behind the message that names them, once: anything else is
            // not the order a turn writes them in.
            if !turn.steps.is_empty() || !turn.images.is_empty() {
                return Err("a turn's images appear after its first step or twice".to_string());
            }
            for image in images {
                check_recorded(image)?;
                turn.images.push(TurnImage {
                    recorded: image.clone(),
                    snapshot: Snapshot::Unread,
                });
            }
        }
        SessionEvent::AssistantMessage {
            text,
            tool_calls,
            raw_content,
            responses_state,
            wire,
            model,
        } => {
            let sealed = !(raw_content.is_empty() && responses_state.is_empty());
            let model = sealed.then(|| model.clone().unwrap_or_else(|| state.model.clone()));
            open_turn(state, "an assistant step", envelope.seq)?.push_step(
                envelope,
                TurnStep::Assistant {
                    text: text.clone(),
                    tool_calls: tool_calls.clone(),
                    raw_content: raw_content.clone(),
                    responses_state: responses_state.clone(),
                    wire: wire.clone(),
                    model,
                },
            );
        }
        SessionEvent::ToolResult {
            call_id,
            tool,
            ok,
            output,
            ending,
            lines,
            change,
        } => {
            open_turn(state, "a tool result", envelope.seq)?.push_step(
                envelope,
                TurnStep::ToolResult {
                    call_id: call_id.clone(),
                    tool: tool.clone(),
                    ok: *ok,
                    output: output.clone(),
                    images: Vec::new(),
                    ending: *ending,
                    lines: *lines,
                    change: change.clone(),
                },
            );
        }
        SessionEvent::ToolImagesAttached { call_id, images } => {
            let turn = open_turn(state, "a tool's images", envelope.seq)?;
            // Right behind the result they belong to, once, and only on one
            // that succeeded: the order the machine writes them in.
            let Some(TurnStep::ToolResult {
                call_id: result,
                ok: true,
                images: kept,
                ..
            }) = turn.steps.last_mut()
            else {
                return Err("a tool's images do not follow a result that succeeded".to_string());
            };
            if result != call_id || !kept.is_empty() || images.is_empty() {
                return Err("a tool's images name another result, or appear twice".to_string());
            }
            for image in images {
                check_recorded(image)?;
                kept.push(TurnImage {
                    recorded: image.clone(),
                    snapshot: Snapshot::Unread,
                });
            }
        }
        SessionEvent::ToolFeedback { call_id, text } => {
            // A step of the open turn, exactly as a result is. Reducing it the
            // way a `UserMessage` is reduced would push a new turn and leave
            // the rest of the batch's results with no call ahead of them.
            open_turn(state, "an approval amendment", envelope.seq)?.push_step(
                envelope,
                TurnStep::ToolFeedback {
                    call_id: call_id.clone(),
                    text: text.clone(),
                },
            );
        }
        SessionEvent::Steered { text, source } => {
            let turn = open_turn(state, "a steer", envelope.seq)?;
            // A build before the field wrote a goal's follow-up without one.
            let source = match source {
                SteerSource::User if turn.goal && text == crate::goal::CONTINUE => {
                    SteerSource::Goal
                }
                source => *source,
            };
            let text = text.clone();
            turn.push_step(envelope, TurnStep::Steered { text, source });
        }
        SessionEvent::PermissionGrantRecorded { tool, target } => {
            let grant = Grant::new(tool.clone(), target.clone());
            if !state.grants.contains(&grant) {
                state.grants.push(grant);
            }
        }
        // Every approval recorded so far is withdrawn; one recorded after
        // this is a new answer and stands.
        SessionEvent::PermissionGrantsCleared => state.grants.clear(),
        // A frame a build before the retired ledger wrote may carry its
        // fields, or be one of the runtime's answers about a bill with no
        // totals at all: both are read past at the decode
        // ([`SessionEvent::UsageRecorded`]), and replay as their totals --
        // nought, for an answer.
        SessionEvent::UsageRecorded {
            input_tokens,
            output_tokens,
            turn_output_tokens,
            counted,
            call,
        } => {
            state.context_used = input_tokens.filter(|used| *used > 0).or(state.context_used);
            if let Some(counted) = counted {
                let compactions = state
                    .checkpoint
                    .as_ref()
                    .map_or(0, |past| past.count as u64);
                state.calibration = crate::agent::compact::Calibration::kept(counted, compactions);
            }
            state.total_input_tokens = state
                .total_input_tokens
                .saturating_add(input_tokens.unwrap_or(0));
            state.total_output_tokens = state
                .total_output_tokens
                .saturating_add(output_tokens.unwrap_or(0));
            // The turn it is about, when one is open: it is written just
            // before that turn's conclusion (`agent::machine`'s
            // `run_journaled`). One outside a turn still counts toward the
            // totals, as it always has. What its summary row said, where the
            // frame kept it; an older frame's answering step otherwise, which
            // is what the row said when that binary wrote it.
            let provider = state.provider.clone().unwrap_or_default();
            if let Some(turn) = state.turns.last_mut().filter(|turn| turn.outcome.is_none()) {
                if let Some(call) = call {
                    let call = ModelCall {
                        provider,
                        ..(**call).clone()
                    };
                    turn.seqs.calls.push((turn.steps.len(), call));
                }
                if let Some(output) = turn_output_tokens.or(*output_tokens) {
                    turn.timing.output_tokens = Some(
                        turn.timing
                            .output_tokens
                            .unwrap_or(0)
                            .saturating_add(output),
                    );
                }
            }
        }
        SessionEvent::TurnConcluded { outcome } => {
            let turn = open_turn(state, "a turn conclusion", envelope.seq)?;
            turn.outcome = Some(outcome.clone());
            turn.timing.concluded_at_ms = Some(envelope.timestamp_ms);
        }
        SessionEvent::GoalChanged { goal } => {
            if let Some(value) = goal {
                crate::goal::validate(&value.text)?;
            }
            state.goal.clone_from(goal);
        }
        SessionEvent::SessionRenamed { title, .. } => {
            // A title the reader would have to second-guess is not one this
            // build wrote: [`validate_title`] runs before every write.
            if validate_title(title) != Ok(title.as_str()) {
                return Err("a rename names a title xfx would not have written".to_string());
            }
            state.renamed = Some(title.clone());
        }
        SessionEvent::ContextCheckpoint {
            covers_through_seq,
            compacted,
        } => {
            // Upstream's coverage rule (`session_event.zig:245-256`): never
            // behind the checkpoint in force, never past the log's end -- and
            // never over itself, since this frame is not in the log yet.
            let in_force = state
                .checkpoint
                .as_ref()
                .map_or(0, |checkpoint| checkpoint.covers_through_seq);
            if *covers_through_seq < in_force || *covers_through_seq > state.last_event_seq {
                return Err(format!(
                    "a checkpoint covers through frame {covers_through_seq}, outside frames \
                     {in_force} to {}",
                    state.last_event_seq
                ));
            }
            // Upstream's coverage is a frame, and it may fall inside a turn
            // (`appendContextCompaction`, `session_log.zig:343-360`): the
            // turns it covers whole are the concluded ones it reaches the
            // end of; the turn after them it may cover the first steps of, up
            // to where an exchange starts, or every step so far of a turn
            // still running. That turn's first message stays after the
            // compacted form, so a running turn is never covered whole.
            let covered = state
                .turns
                .iter()
                .take_while(|turn| turn.outcome.is_some() && turn.seqs.last <= *covers_through_seq)
                .count();
            let covered_steps = match state.turns.get(covered) {
                // Its steps are in the log alone, so none of them is sent.
                Some(_) if covered < state.in_log => 0,
                Some(turn) if turn.seqs.opened <= *covers_through_seq => {
                    let steps = turn
                        .seqs
                        .steps
                        .iter()
                        .take_while(|seq| **seq <= *covers_through_seq)
                        .count();
                    // A running turn's steps so far end an exchange: its
                    // reply would have ended it.
                    let ends_exchange = matches!(
                        turn.steps.get(steps.wrapping_sub(1)),
                        Some(
                            TurnStep::ToolResult { .. }
                                | TurnStep::ToolFeedback { .. }
                                | TurnStep::Steered { .. }
                        )
                    );
                    let at_boundary = turn
                        .exchange_starts()
                        .get(1..)
                        .is_some_and(|starts| starts.contains(&steps))
                        // Where a cut fell when a steer went with the step
                        // before it: a log written then still reads.
                        || turn.calls_tools(steps)
                        || (turn.outcome.is_none() && steps == turn.steps.len() && ends_exchange);
                    if steps == 0 || !at_boundary {
                        return Err("a checkpoint covers part of a turn".to_string());
                    }
                    steps
                }
                _ => 0,
            };
            if covered == 0 && covered_steps == 0 && state.in_log == 0 {
                return Err("a checkpoint covers no turn".to_string());
            }
            // Never less than the one in force covered of the same turn.
            if let Some(in_force) = &state.checkpoint {
                if covered == in_force.covered_turns
                    && covered_steps < in_force.covered_steps
                    && covered >= state.in_log
                {
                    return Err("a checkpoint covers less than the one in force".to_string());
                }
            }
            let count = state
                .checkpoint
                .as_ref()
                .map_or(0, |checkpoint| checkpoint.count)
                + 1;
            state.calibration = None;
            state.checkpoint = Some(Checkpoint {
                covers_through_seq: *covers_through_seq,
                covered_turns: covered,
                covered_steps,
                compacted: compacted.clone(),
                count,
            });
            if let Some(turn) = state.turns.last_mut().filter(|turn| turn.outcome.is_none()) {
                let spent = envelope.timestamp_ms - state.updated_at_ms;
                turn.timing.compacted_ms += spent.max(0);
            }
        }
    }

    state.updated_at_ms = envelope.timestamp_ms;
    state.last_event_seq = envelope.seq;
    Ok(())
}

/// The turn currently open, or why there is not one, with `seq` recorded as
/// its last frame.
///
/// A turn a checkpoint covers takes nothing more: the checkpoint is what the
/// model reads for it, and a step the compacted form does not hold would be a
/// step no request ever carries.
fn open_turn<'a>(
    state: &'a mut DurableState,
    what: &str,
    seq: u64,
) -> Result<&'a mut HistoryTurn, String> {
    let covered = state
        .checkpoint
        .as_ref()
        .map_or(0, |checkpoint| checkpoint.covered_turns);
    let count = state.turns.len();
    let Some(turn) = state.turns.last_mut() else {
        return Err(format!("{what} appears before any user message"));
    };
    if turn.outcome.is_some() {
        return Err(format!("{what} appears after its turn already concluded"));
    }
    if count <= covered {
        return Err(format!("{what} appears in a turn a checkpoint covers"));
    }
    turn.seqs.last = seq;
    Ok(turn)
}

// ---------------------------------------------------------------------------
// filesystem
// ---------------------------------------------------------------------------

/// How a workspace root is written into a session, and compared.
///
/// Trailing separators are removed so that two spellings of one directory are
/// one key (`session_store_paths.zig:43-49`).
pub fn workspace_key(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim_end_matches('/');
    if trimmed.is_empty() {
        raw.into_owned()
    } else {
        trimmed.to_string()
    }
}

/// Ensures `path` is a real, private, owned directory, creating it if absent.
///
/// The existing case is checked rather than trusted. `~/.xfx` and
/// `~/.xfx/sessions` are the two directories every session's privacy rests on:
/// if one is a symlink, every later `0600` file is created wherever the link
/// points; if another account owns it or can write it, that account chooses what
/// xfx resumes. Neither is repaired -- silently `chmod`ing a directory xfx does
/// not own would be a worse answer than stopping.
///
/// `path` is a directory **in** `~/.xfx`, and its parent must already be there:
/// nothing here makes one. A `~/.xfx` that went away since the store was opened
/// is an error rather than a home made again with the umask's mode -- only
/// [`crate::profile_home::ensure`] makes the profile home.
fn ensure_private_dir(path: &Path) -> Result<(), SessionError> {
    match fs::symlink_metadata(path) {
        Ok(_) => return verify_store_dir(path),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(io_error(path, err)),
    }
    match create_private_dir(path) {
        Ok(()) => {
            set_private_dir_mode(path)?;
            verify_store_dir(path)
        }
        // Lost a race with another xfx creating the same directory. It still
        // has to pass the same check.
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => verify_store_dir(path),
        Err(err) => Err(io_error(path, err)),
    }
}

/// Requires an existing store directory to be a plain directory, owned by this
/// user, with nothing granted to group or other.
///
/// The rule is [`crate::profile_home::problem`]'s, the one every writer in the
/// profile holds `~/.xfx` to; a directory that is not there passes, being the
/// caller's to make.
fn verify_store_dir(path: &Path) -> Result<(), SessionError> {
    match crate::profile_home::problem(path) {
        Ok(None) => Ok(()),
        Ok(Some(problem)) => Err(SessionError::InsecureParent {
            path: path.to_path_buf(),
            detail: problem.detail(path),
        }),
        Err(err) => Err(io_error(path, err)),
    }
}

/// What [`crate::profile_home::ensure`] answered, as a store error: a refused
/// home is the insecure parent it always was.
fn profile_error(path: &Path, err: io::Error) -> SessionError {
    match crate::profile_home::Refused::of(&err) {
        Some(refused) => SessionError::InsecureParent {
            path: refused.path.clone(),
            detail: refused.problem.detail(&refused.path),
        },
        None => io_error(path, err),
    }
}

#[cfg(unix)]
fn set_private_dir_mode(path: &Path) -> Result<(), SessionError> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|err| io_error(path, err))
}

#[cfg(not(unix))]
fn set_private_dir_mode(_path: &Path) -> Result<(), SessionError> {
    Ok(())
}

/// Makes one directory, owner-only from the moment it exists: the mode is the
/// creation's, not a chmod's after it, so no umask leaves it open to anyone
/// in between. Callers chmod it to `0700` afterwards all the same.
#[cfg(unix)]
fn create_private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(not(unix))]
fn create_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}

/// Creates a new, empty, owner-only file, refusing to reuse an existing one.
fn create_private_file(path: &Path) -> Result<File, SessionError> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).map_err(|err| io_error(path, err))
}

/// A staged file that removes itself unless it was renamed into place.
///
/// The stage exists for the few microseconds between "written" and "renamed". If
/// anything in between fails, the partial file must not be left behind to be
/// mistaken for state -- and equally must not be cleaned up by *deleting a fixed
/// name*, because a fixed name is something another process might own.
struct StagedFile {
    path: PathBuf,
    committed: bool,
}

impl StagedFile {
    fn commit(mut self) {
        self.committed = true;
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        if !self.committed {
            // Only ever this process's own uniquely named stage.
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Replaces `name` inside `dir` with `bytes`, atomically and privately.
///
/// Staged in the same directory so the rename cannot cross a filesystem, and the
/// directory itself is synced afterwards so the *name* is durable and not only
/// the bytes it points at.
///
/// The stage name carries this process's id and a fresh nonce. A fixed
/// `<name>.new` would have to be deleted before use, and deleting a fixed name
/// means deleting a file another writer may be in the middle of -- the exact
/// interference the writer lock exists to prevent, reintroduced by the cleanup
/// path. xfx therefore never unlinks a stage it did not create; a leftover one
/// from a killed process is inert (it is not `session.json`, so no reader looks
/// at it) and is reported by `doctor` rather than silently removed.
fn replace_private_file(dir: &Path, name: &str, bytes: &[u8]) -> Result<(), SessionError> {
    let staged = StagedFile {
        path: dir.join(format!(
            "{name}.{}.{}{STAGE_SUFFIX}",
            std::process::id(),
            &new_identifier()[..16]
        )),
        committed: false,
    };
    {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&staged.path)
            .map_err(|err| io_error(&staged.path, err))?;
        file.write_all(bytes)
            .map_err(|err| io_error(&staged.path, err))?;
        file.sync_all().map_err(|err| io_error(&staged.path, err))?;
    }
    let target = dir.join(name);
    fs::rename(&staged.path, &target).map_err(|err| io_error(&target, err))?;
    staged.commit();
    sync_directory(dir)
}

/// Claims a session's log for this handle, or reports who has it.
///
/// `flock(LOCK_EX | LOCK_NB)` on the log's own file description. Two properties
/// make it the right primitive here:
///
/// - **It is released by the kernel**, when the last descriptor for the open
///   file description closes -- or sooner, by the handle's own `Drop`, which
///   unlocks it explicitly. A `WritableSession` therefore cannot leak a lock
///   by panicking, by being forgotten, or by the process being killed -- which
///   is exactly the situation a crash-safe store has to survive.
/// - **It is per open file description, not per process.** Opening the same
///   session twice in one process is refused too, which is what makes the
///   guarantee testable without spawning anything.
///
/// It is advisory: it stops xfx, not `cat`. That is why [`SessionStore::append`]
/// also verifies the log's length before every write -- the lock is the polite
/// mechanism, the length check is the one that cannot be talked out of.
///
/// # Why a refusal is not immediate
///
/// The same property that makes the lock crash-safe -- it lives on the open
/// file description, and the kernel drops it when the *last* descriptor for
/// that description closes -- means a `fork` can outlive the writer that took
/// it. `fork` duplicates every open descriptor into the child, and `O_CLOEXEC`
/// closes those copies at `execve`, not at `fork`. xfx forks constantly: every
/// `terminal` command is a child, and a child forked by one thread inherits the
/// session another thread has open. In the window between that `fork` and its
/// `exec`, the lock is held by a process that is not writing to the session and
/// never will. A writer that drops its handle unlocks explicitly
/// ([`WritableSession`]'s `Drop`), which releases the lock for the child's copy
/// too; one whose process ends without dropping it -- an `exit`, a crash, a
/// kill -- leaves the lock to the last close, and a child mid-spawn is still
/// holding a copy then.
///
/// So `WOULDBLOCK` opens a **bounded grace period** rather than a refusal: the
/// lock is retried across [`LOCK_RETRY_BUDGET`] by [`acquire_with_grace`], and
/// only a lock still held when the budget runs out is reported as
/// [`SessionError::Busy`]. What that buys, exactly:
///
/// - A fork-inheritance window of ordinary length is suppressed, because it is
///   over long before the budget is.
/// - Contention that clears inside the budget is serialized instead of refused
///   -- including a genuine writer that finishes in that time. That is the
///   right outcome for a lock: the second writer waited its turn and then had
///   it.
/// - A `Busy` that is really warranted is reported roughly a budget later than
///   it used to be -- a budget, plus whatever the last `sleep` overslept by.
///   That is the price, and it is why the budget is milliseconds rather than
///   seconds.
///
/// What it does **not** do is tell the two kinds of holder apart. Nothing here
/// can: `flock` says a lock is held, never by whom or why. A forked child that
/// is descheduled long enough will still produce a `Busy` about a session
/// nobody is writing, and this only makes that rarer. The grace period is a
/// reduction in a race's blast radius, not a classifier.
///
/// Blocking `flock` is a different instrument, and the wrong one: it would wait
/// out a writer that holds the session for a whole turn instead of reporting
/// it, which is the answer a person needs.
#[cfg(unix)]
fn lock_exclusive(file: &File, path: &Path, id: &SessionId) -> Result<(), SessionError> {
    lock_exclusive_within(file, path, id, Wait::Grace)
}

/// How long a resume waits for a lock someone else holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wait {
    /// [`LOCK_RETRY_BUDGET`]: long enough for a child that is about to let go.
    Grace,
    /// Not at all: one attempt, and `Busy` if it is held.
    None,
}

#[cfg(test)]
thread_local! {
    /// How many times this thread has tried a session's writer lock
    /// ([`lock_attempts_on_this_thread`]).
    static LOCK_ATTEMPTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many times this thread has tried a session's writer lock: how a test
/// tells a resume that did not wait -- one try -- from one that waited out
/// the grace period, without a wall clock a loaded machine can stretch.
#[cfg(test)]
pub(crate) fn lock_attempts_on_this_thread() -> usize {
    LOCK_ATTEMPTS.with(std::cell::Cell::get)
}

#[cfg(unix)]
fn lock_exclusive_within(
    file: &File,
    path: &Path,
    id: &SessionId,
    wait: Wait,
) -> Result<(), SessionError> {
    use rustix::fs::{flock, FlockOperation};

    let attempt = || {
        #[cfg(test)]
        LOCK_ATTEMPTS.with(|attempts| attempts.set(attempts.get() + 1));
        match flock(file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => AttemptOutcome::Acquired,
            // `EAGAIN` and `EWOULDBLOCK` are the same value on every platform
            // xfx builds for, so matching one covers both.
            Err(rustix::io::Errno::WOULDBLOCK) => AttemptOutcome::WouldBlock,
            Err(err) => AttemptOutcome::Failed(io::Error::from(err)),
        }
    };
    let outcome = match wait {
        Wait::Grace => acquire_with_grace(attempt, std::thread::sleep, Instant::now),
        Wait::None => acquire_within(Duration::ZERO, attempt, std::thread::sleep, Instant::now),
    };
    match outcome {
        Ok(()) => Ok(()),
        Err(AcquireFailure::HeldThroughGrace) => Err(SessionError::Busy {
            id: id.as_str().to_string(),
        }),
        Err(AcquireFailure::Failed(err)) => Err(io_error(path, err)),
    }
}

/// What one attempt at a lock did, in the only three shapes the grace period
/// distinguishes.
#[cfg(unix)]
enum AttemptOutcome {
    /// The lock is now held by the caller.
    Acquired,
    /// Someone else holds it at this instant.
    WouldBlock,
    /// The attempt could not be made at all, which is not a lock question.
    Failed(io::Error),
}

/// Why a grace period ended without the lock.
#[cfg(unix)]
enum AcquireFailure {
    /// Someone held it for the whole budget. The caller names the session and
    /// reports [`SessionError::Busy`].
    HeldThroughGrace,
    Failed(io::Error),
}

/// Retries `attempt` across [`LOCK_RETRY_BUDGET`], waiting through `sleep`.
///
/// Separate from [`lock_exclusive`], with all three of its effects injected --
/// the attempt, the pause, and the clock -- because the part worth being sure
/// about is arithmetic: the backoff sequence, that a failure is not retried,
/// and that no pause is ever requested once the deadline has passed. Arithmetic
/// should be provable without a lock, a real clock, or a second thread to race,
/// and the tests below drive this directly.
///
/// The deadline is fixed once, from the clock, and the time left is re-read
/// from the clock before every pause. That matters because neither a `sleep`
/// nor a thread is punctual: an oversleeping pause, or a descheduling long
/// enough to cross the deadline, ends the grace at the next look instead of
/// asking for another pause the deadline can no longer pay for. That is the
/// guarantee, and it is deliberately the modest one -- this function never
/// *asks* to wait past the budget, and it cannot promise that the elapsed time
/// stayed under it, because a `sleep` returns when the OS says so. A caller who
/// has a real refusal coming is kept waiting for one budget plus whatever the
/// last pause overran by.
#[cfg(unix)]
fn acquire_with_grace(
    attempt: impl FnMut() -> AttemptOutcome,
    sleep: impl FnMut(Duration),
    now: impl FnMut() -> Instant,
) -> Result<(), AcquireFailure> {
    acquire_within(LOCK_RETRY_BUDGET, attempt, sleep, now)
}

/// [`acquire_with_grace`] over a budget of the caller's: zero is one attempt
/// and no pause, since the deadline has passed the first time it is read.
#[cfg(unix)]
fn acquire_within(
    budget: Duration,
    mut attempt: impl FnMut() -> AttemptOutcome,
    mut sleep: impl FnMut(Duration),
    mut now: impl FnMut() -> Instant,
) -> Result<(), AcquireFailure> {
    let deadline = now() + budget;
    let mut backoff = LOCK_FIRST_BACKOFF;
    loop {
        match attempt() {
            AttemptOutcome::Acquired => return Ok(()),
            AttemptOutcome::Failed(err) => return Err(AcquireFailure::Failed(err)),
            AttemptOutcome::WouldBlock => {
                let remaining = deadline.saturating_duration_since(now());
                if remaining.is_zero() {
                    return Err(AcquireFailure::HeldThroughGrace);
                }
                // Clamped, so the last pause of a grace period cannot spend
                // time the deadline does not have.
                let pause = backoff.min(remaining);
                sleep(pause);
                backoff = (backoff * 2).min(LOCK_MAX_BACKOFF);
            }
        }
    }
}

/// How long [`lock_exclusive`] waits out a held lock before calling it `Busy`.
///
/// A compromise between two costs, not a threshold with meaning. Longer covers
/// more fork windows on a loaded machine; longer also delays every `Busy` a
/// person is actually waiting on, and blurs a real refusal further into a
/// wait. This is enough for a child that reaches `execve` promptly, and short
/// enough to stay under the time a keystroke feels answered -- give or take
/// however long the final `sleep` overran, which is not this code's to bound.
#[cfg(unix)]
const LOCK_RETRY_BUDGET: Duration = Duration::from_millis(250);

/// The first pause between attempts, doubled up to [`LOCK_MAX_BACKOFF`].
///
/// It starts small because the hold this is aimed at is usually already
/// closing, and grows so that a longer hold is not spun on.
#[cfg(unix)]
const LOCK_FIRST_BACKOFF: Duration = Duration::from_millis(1);

/// The longest pause between attempts, so the budget is spent on several looks
/// rather than one long nap that could end well after the lock was released.
#[cfg(unix)]
const LOCK_MAX_BACKOFF: Duration = Duration::from_millis(50);

/// No advisory locking is available, so concurrent writers are caught by the
/// length check in [`SessionStore::append`] instead of being prevented.
#[cfg(not(unix))]
fn lock_exclusive(_file: &File, _path: &Path, _id: &SessionId) -> Result<(), SessionError> {
    Ok(())
}

#[cfg(not(unix))]
fn lock_exclusive_within(
    _file: &File,
    _path: &Path,
    _id: &SessionId,
    _wait: Wait,
) -> Result<(), SessionError> {
    Ok(())
}

#[cfg(unix)]
fn sync_directory(dir: &Path) -> Result<(), SessionError> {
    let handle = File::open(dir).map_err(|err| io_error(dir, err))?;
    handle.sync_all().map_err(|err| io_error(dir, err))
}

#[cfg(not(unix))]
fn sync_directory(_dir: &Path) -> Result<(), SessionError> {
    Ok(())
}

/// Requires `path` to be exactly `expected` mode before it is written through.
#[cfg(unix)]
fn verify_private(path: &Path, expected: u32) -> Result<(), SessionError> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        // Absence is not an insecurity; the caller reports it as "no session".
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(io_error(path, err)),
    };
    let mode = metadata.permissions().mode() & 0o777;
    if mode != expected {
        return Err(SessionError::InsecurePermissions {
            path: path.to_path_buf(),
            mode,
        });
    }
    Ok(())
}

#[cfg(not(unix))]
fn verify_private(_path: &Path, _expected: u32) -> Result<(), SessionError> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway::protocol::{ContentPart, Role};
    use crate::session::event::{TitleSource, TurnConclusion};

    fn frame(seq: u64, event: SessionEvent) -> EventEnvelope {
        EventEnvelope {
            schema_version: EVENT_SCHEMA_VERSION,
            log_generation: "a".repeat(32),
            seq,
            event_id: format!("{seq:032x}"),
            timestamp_ms: 1_000 + seq as i64,
            event,
        }
    }

    fn started() -> SessionEvent {
        SessionEvent::SessionStarted {
            id: "s1".to_string(),
            origin_workspace_root: "/w".to_string(),
            workspace_root: "/w".to_string(),
            model: "m".to_string(),
            permission_mode: "auto".to_string(),
            provider: None,
            forked_from: None,
        }
    }

    fn reduce(events: Vec<SessionEvent>) -> Result<DurableState, String> {
        let mut state = DurableState::empty();
        for (index, event) in events.into_iter().enumerate() {
            apply(&mut state, &frame(index as u64 + 1, event))?;
        }
        Ok(state)
    }

    #[test]
    fn a_turns_calls_stand_where_it_made_them_with_the_provider_of_the_moment() {
        let step = |text: &str| SessionEvent::AssistantMessage {
            text: text.to_string(),
            tool_calls: Vec::new(),
            raw_content: Vec::new(),
            responses_state: Vec::new(),
            wire: None,
            model: None,
        };
        let on = |provider: &str| SessionEvent::PreferencesChanged {
            model: None,
            permission_mode: None,
            provider: Some(provider.to_string()),
            effort: None,
            fast_mode: None,
            ultrafast_mode: None,
        };
        let call = |model: &str| SessionEvent::UsageRecorded {
            input_tokens: None,
            output_tokens: None,
            turn_output_tokens: None,
            counted: None,
            call: Some(Box::new(ModelCall {
                model: model.to_string(),
                input_tokens: Some(9),
                ..ModelCall::default()
            })),
        };
        let ends = SessionEvent::TurnConcluded {
            outcome: TurnConclusion::Final {
                finish_reason: "stop".to_string(),
                steps: 1,
            },
        };
        let state = reduce(vec![
            started(),
            on("gateway"),
            SessionEvent::UserMessage {
                text: "ask".to_string(),
            },
            call("a"),
            step("one"),
            on("llmux"),
            call("b"),
            step("two"),
            ends,
            // One outside a turn is nobody's.
            call("c"),
        ])
        .expect("a well-formed log");
        let turn = &state.turns[0];
        let calls: Vec<(usize, &str, &str)> = turn
            .seqs
            .calls
            .iter()
            .map(|(steps, call)| (*steps, call.provider.as_str(), call.model.as_str()))
            .collect();
        assert_eq!(calls, [(0, "gateway", "a"), (1, "llmux", "b")]);
        assert_eq!(turn.steps.len(), 2);
        assert_eq!(turn.seqs.steps_at_ms.len(), 2);
        // It counts for nothing the session adds up: the turn's own frame does.
        assert_eq!((state.total_input_tokens, state.context_used), (0, None));
        assert_eq!(turn.timing.output_tokens, None);
    }

    #[test]
    fn the_provider_is_the_last_one_the_log_named_and_none_for_an_older_log() {
        // An older log names none, and nothing later makes one up.
        let older = reduce(vec![
            started(),
            SessionEvent::PreferencesChanged {
                model: Some("m2".to_string()),
                permission_mode: None,
                provider: None,
                effort: None,
                fast_mode: None,
                ultrafast_mode: None,
            },
        ])
        .expect("an older log");
        assert_eq!(older.provider, None);
        let SessionEvent::SessionStarted {
            id,
            origin_workspace_root,
            workspace_root,
            model,
            permission_mode,
            ..
        } = started()
        else {
            unreachable!()
        };
        let opened_under = |provider: &str| SessionEvent::SessionStarted {
            id: id.clone(),
            origin_workspace_root: origin_workspace_root.clone(),
            workspace_root: workspace_root.clone(),
            model: model.clone(),
            permission_mode: permission_mode.clone(),
            provider: Some(provider.to_string()),
            forked_from: None,
        };
        assert_eq!(
            reduce(vec![opened_under("gateway")])
                .expect("a log")
                .provider
                .as_deref(),
            Some("gateway")
        );
        // A change that names one moves it; one that does not leaves it. A
        // label this build does not know is kept as written.
        let moved = reduce(vec![
            opened_under("gateway"),
            SessionEvent::PreferencesChanged {
                model: None,
                permission_mode: None,
                provider: Some("a-later-provider".to_string()),
                effort: None,
                fast_mode: None,
                ultrafast_mode: None,
            },
            SessionEvent::PreferencesChanged {
                model: Some("m3".to_string()),
                permission_mode: None,
                provider: None,
                effort: None,
                fast_mode: None,
                ultrafast_mode: None,
            },
        ])
        .expect("a log");
        assert_eq!(moved.provider.as_deref(), Some("a-later-provider"));
    }

    #[test]
    fn a_log_must_start_with_exactly_one_creation_event() {
        assert!(reduce(vec![SessionEvent::UserMessage {
            text: "x".to_string()
        }])
        .is_err());
        assert!(reduce(vec![started(), started()]).is_err());
        assert!(reduce(vec![started()]).is_ok());
    }

    #[test]
    fn a_step_without_a_turn_is_refused() {
        for event in [
            SessionEvent::AssistantMessage {
                text: "a".to_string(),
                tool_calls: Vec::new(),
                raw_content: Vec::new(),
                responses_state: Vec::new(),
                wire: None,
                model: None,
            },
            SessionEvent::ToolResult {
                ending: None,
                lines: None,
                change: None,
                call_id: "c".to_string(),
                tool: "t".to_string(),
                ok: true,
                output: "o".to_string(),
            },
            // An amendment is a step of a turn like any other: there is no
            // approval to answer before a turn has been asked for.
            SessionEvent::ToolFeedback {
                call_id: "c".to_string(),
                text: "say it differently".to_string(),
            },
            SessionEvent::TurnConcluded {
                outcome: TurnConclusion::Final {
                    finish_reason: "stop".to_string(),
                    steps: 1,
                },
            },
        ] {
            assert!(
                reduce(vec![started(), event.clone()]).is_err(),
                "{:?} must need an open turn",
                event.kind()
            );
        }
    }

    #[test]
    fn an_amendment_stays_inside_the_turn_whose_approval_it_answered() {
        // Reduced as a step, not as a turn. Were it reduced the way a
        // `UserMessage` is, this log would end with two turns and the second
        // one would hold a result whose call is in the first.
        let state = reduce(vec![
            started(),
            SessionEvent::UserMessage {
                text: "draft two files".to_string(),
            },
            SessionEvent::AssistantMessage {
                text: "drafting".to_string(),
                tool_calls: vec![
                    RecordedToolCall {
                        id: "c1".to_string(),
                        name: "write_file".to_string(),
                        input: serde_json::json!({ "path": "a.md" }),
                    },
                    RecordedToolCall {
                        id: "c2".to_string(),
                        name: "write_file".to_string(),
                        input: serde_json::json!({ "path": "b.md" }),
                    },
                ],
                raw_content: Vec::new(),
                responses_state: Vec::new(),
                wire: None,
                model: None,
            },
            SessionEvent::ToolResult {
                ending: None,
                lines: None,
                change: None,
                call_id: "c1".to_string(),
                tool: "write_file".to_string(),
                ok: true,
                output: "wrote a.md".to_string(),
            },
            SessionEvent::ToolResult {
                ending: None,
                lines: None,
                change: None,
                call_id: "c2".to_string(),
                tool: "write_file".to_string(),
                ok: true,
                output: "wrote b.md".to_string(),
            },
            SessionEvent::ToolFeedback {
                call_id: "c1".to_string(),
                text: "prefer bullet points".to_string(),
            },
        ])
        .expect("an amendment inside an open turn is accepted");

        assert_eq!(state.turns.len(), 1, "{:?}", state.turns);
        let steps = &state.turns[0].steps;
        assert_eq!(steps.len(), 4, "{steps:?}");
        assert!(
            matches!(
                &steps[3],
                TurnStep::ToolFeedback { call_id, text }
                    if call_id == "c1" && text == "prefer bullet points"
            ),
            "{steps:?}"
        );

        // And it replays behind both results, in the group they belong to.
        let replay = state.history_messages(crate::provider::Wire::VercelGateway, &state.model);
        assert_eq!(
            replay
                .messages
                .iter()
                .map(|message| message.role)
                .collect::<Vec<_>>(),
            [
                Role::User,
                Role::Assistant,
                Role::Tool,
                Role::Tool,
                Role::User
            ]
        );
        assert_eq!(replay.messages[4].text(), "prefer bullet points");
    }

    #[test]
    fn a_turn_concludes_once() {
        let concluded = SessionEvent::TurnConcluded {
            outcome: TurnConclusion::Final {
                finish_reason: "stop".to_string(),
                steps: 1,
            },
        };
        assert!(reduce(vec![
            started(),
            SessionEvent::UserMessage {
                text: "u".to_string()
            },
            concluded.clone(),
            concluded,
        ])
        .is_err());
    }

    #[test]
    fn a_rebind_must_name_the_binding_it_replaces() {
        assert!(reduce(vec![
            started(),
            SessionEvent::WorkspaceRebound {
                previous_workspace_root: "/somewhere-else".to_string(),
                workspace_root: "/x".to_string(),
            },
        ])
        .is_err());

        let state = reduce(vec![
            started(),
            SessionEvent::WorkspaceRebound {
                previous_workspace_root: "/w".to_string(),
                workspace_root: "/x".to_string(),
            },
        ])
        .expect("a truthful rebind is accepted");
        assert_eq!(state.workspace_root, "/x");
        assert_eq!(
            state.origin_workspace_root, "/w",
            "the origin is never rewritten"
        );
    }

    #[test]
    fn usage_accumulates_and_an_absent_count_adds_nothing() {
        let state = reduce(vec![
            started(),
            SessionEvent::UsageRecorded {
                input_tokens: Some(3),
                output_tokens: Some(4),
                turn_output_tokens: None,
                counted: None,
                call: None,
            },
            SessionEvent::UsageRecorded {
                input_tokens: None,
                output_tokens: Some(1),
                turn_output_tokens: None,
                counted: None,
                call: None,
            },
        ])
        .expect("reduces");
        assert_eq!(state.total_input_tokens, 3);
        assert_eq!(state.total_output_tokens, 5);
    }

    /// The session the local usage ledger was kept in
    /// (`tests/fixtures/ledger-120f7b20`) replays as it always did: five
    /// turns, the totals of the answering steps (15600 in, 920 out), and each
    /// turn's summary-row output -- the cut-off turn's 6 from its own frame.
    /// The runtime's `settled` and `rejected` frames, written between turns,
    /// add nothing to a turn or to a total.
    #[test]
    fn a_session_the_ledger_build_wrote_replays_its_turns_and_totals() {
        let log = include_str!(
            "../../tests/fixtures/ledger-120f7b20/sessions/1793983613244-206c9ac7f3059b4a/events.jsonl"
        )
        .replace("@WS_A@", "/w")
        .replace("@ORIGIN@", "http://127.0.0.1:4100");
        let mut state = DurableState::empty();
        for line in log.lines() {
            apply(&mut state, &EventEnvelope::decode(line).expect("a frame")).expect("it applies");
        }
        assert_eq!(state.turns.len(), 5);
        assert_eq!(
            (state.total_input_tokens, state.total_output_tokens),
            (15_600, 920)
        );
        let outputs: Vec<Option<u64>> = state
            .turns
            .iter()
            .map(|turn| turn.timing.output_tokens)
            .collect();
        assert_eq!(outputs, [Some(800), Some(40), Some(40), Some(6), Some(40)]);
        assert_eq!(state.last_event_seq, 29);

        // And the frame a compaction between turns wrote -- no totals, its
        // notes request -- after the last conclusion: no turn takes it, and
        // it adds nothing.
        let extra = format!(
            r#"{{"schema_version":1,"log_generation":"{}","seq":30,"event_id":"ffffffffffffffffffffffffffffffff","timestamp_ms":1793983614000,"event":{{"kind":"usage_recorded","input_tokens":null,"output_tokens":null,"requests":[{{"at_ms":1793983613999,"duration_ms":9,"model":"zai/glm-5.2","input_tokens":900,"output_tokens":60}}]}}}}"#,
            EventEnvelope::decode(log.lines().next().expect("a frame"))
                .expect("a frame")
                .log_generation
        );
        apply(&mut state, &EventEnvelope::decode(&extra).expect("decodes")).expect("applies");
        assert_eq!(
            (state.total_input_tokens, state.total_output_tokens),
            (15_600, 920)
        );
        assert_eq!(state.turns[4].timing.output_tokens, Some(40));
    }

    #[test]
    fn a_reset_withdraws_every_grant_before_it_and_none_after_it() {
        let grant = |tool: &str, target: &str| SessionEvent::PermissionGrantRecorded {
            tool: tool.to_string(),
            target: target.to_string(),
        };
        let state = reduce(vec![
            started(),
            grant("edit_file", "/w/a.txt"),
            grant("terminal", "ls in /w"),
            SessionEvent::PermissionGrantsCleared,
            grant("edit_file", "/w/a.txt"),
        ])
        .expect("reduces");
        assert_eq!(state.grants, vec![Grant::new("edit_file", "/w/a.txt")]);

        let cleared = reduce(vec![
            started(),
            grant("edit_file", "/w/a.txt"),
            SessionEvent::PermissionGrantsCleared,
        ])
        .expect("reduces");
        assert!(cleared.grants.is_empty());
    }

    #[test]
    fn a_repeated_grant_is_recorded_once() {
        let state = reduce(vec![
            started(),
            SessionEvent::PermissionGrantRecorded {
                tool: "edit_file".to_string(),
                target: "a.txt".to_string(),
            },
            SessionEvent::PermissionGrantRecorded {
                tool: "edit_file".to_string(),
                target: "a.txt".to_string(),
            },
        ])
        .expect("reduces");
        assert_eq!(state.grants.len(), 1);
    }

    /// The roles and the text of each message, for a case about the shape.
    fn shape(messages: &[Message]) -> Vec<(Role, String)> {
        messages
            .iter()
            .map(|message| {
                let text = message
                    .content
                    .iter()
                    .map(|part| match part {
                        ContentPart::Text { text } => text.clone(),
                        ContentPart::ToolCall(call) => format!("call {}", call.id),
                        ContentPart::ToolResult {
                            call_id,
                            output,
                            status,
                            ..
                        } => match status {
                            ResultStatus::Denied => format!("result {call_id} {output} denied"),
                            _ => format!(
                                "result {call_id} {output} error={}",
                                *status != ResultStatus::Success
                            ),
                        },
                        ContentPart::RawBlocks(_) => "raw".to_string(),
                        ContentPart::Image { media_type, .. } => {
                            format!("image {}", media_type.label())
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" | ");
                (message.role, text)
            })
            .collect()
    }

    fn interrupted() -> SessionEvent {
        SessionEvent::TurnConcluded {
            outcome: TurnConclusion::Interrupted {
                reason: "the turn was cancelled".to_string(),
                terminal_reason: None,
                cancellation_origin: crate::session::CancellationOrigin::Turn,
            },
        }
    }

    fn assistant(text: &str, calls: &[(&str, &str)]) -> SessionEvent {
        SessionEvent::AssistantMessage {
            text: text.to_string(),
            tool_calls: calls
                .iter()
                .map(|(id, name)| RecordedToolCall {
                    id: id.to_string(),
                    name: name.to_string(),
                    input: serde_json::json!({}),
                })
                .collect(),
            raw_content: Vec::new(),
            responses_state: Vec::new(),
            wire: None,
            model: None,
        }
    }

    #[test]
    fn history_answers_a_call_its_interrupted_turn_never_finished_as_aborted() {
        // Claim changed (was `history_drops_a_tool_call_that_never_got_its_
        // result`): fx's next request after a command the user stopped
        // (`fx-interrupt-40x120-bodies/006-completion.json`) carries the call,
        // its result as `error-text` `aborted by user` (`session.zig:64`,
        // `:2725-2737`) and then the `<turn_aborted>` message (`:52-56`).
        let state = reduce(vec![
            started(),
            SessionEvent::UserMessage {
                text: "go".to_string(),
            },
            assistant("reading", &[("c1", "read_file")]),
            interrupted(),
        ])
        .expect("reduces");
        let replay = state.history_messages(Wire::AnthropicMessages, &state.model);
        assert_eq!(
            shape(&replay.messages),
            vec![
                (Role::User, "go".to_string()),
                (Role::Assistant, "reading | call c1".to_string()),
                (
                    Role::Tool,
                    "result c1 aborted by user error=true".to_string()
                ),
                (Role::User, TURN_ABORTED.to_string()),
            ]
        );
        assert_eq!(
            TURN_ABORTED,
            "<turn_aborted>\nThe previous turn ended before completion. Any tools or commands may \
             have partially executed. Do not continue this request unless the user explicitly asks \
             to continue.\n</turn_aborted>"
        );
    }

    #[test]
    fn history_closes_an_interrupted_answer_with_upstreams_sentence() {
        // `fx-interrupt-40x120-bodies/003-completion.json`: the partial
        // answer, a blank line, `The previous response ended before
        // completion.` (`session.zig:63`, `:3067-3069`), then `<turn_aborted>`.
        let state = reduce(vec![
            started(),
            SessionEvent::UserMessage {
                text: "stream please".to_string(),
            },
            assistant("MARKER-HEAD word0 ", &[]),
            interrupted(),
            SessionEvent::UserMessage {
                text: "next".to_string(),
            },
            assistant("After interrupt answer.", &[]),
            SessionEvent::TurnConcluded {
                outcome: TurnConclusion::Final {
                    finish_reason: "stop".to_string(),
                    steps: 1,
                },
            },
        ])
        .expect("reduces");
        let replay = state.history_messages(Wire::VercelGateway, &state.model);
        assert_eq!(
            shape(&replay.messages),
            vec![
                (Role::User, "stream please".to_string()),
                (
                    Role::Assistant,
                    "MARKER-HEAD word0 \n\nThe previous response ended before completion."
                        .to_string()
                ),
                (Role::User, TURN_ABORTED.to_string()),
                (Role::User, "next".to_string()),
                (Role::Assistant, "After interrupt answer.".to_string()),
            ]
        );
    }

    #[test]
    fn history_closes_an_interrupted_turn_that_said_nothing_with_the_sentence_alone() {
        // `formatInterruptedAssistantClosedContent` (`session.zig:3057-3065`):
        // no partial answer and no finished tool -- the sentence by itself.
        let state = reduce(vec![
            started(),
            SessionEvent::UserMessage {
                text: "go".to_string(),
            },
            interrupted(),
        ])
        .expect("reduces");
        let replay = state.history_messages(Wire::VercelGateway, &state.model);
        assert_eq!(
            shape(&replay.messages),
            vec![
                (Role::User, "go".to_string()),
                (
                    Role::Assistant,
                    "The previous response ended before completion.".to_string()
                ),
                (Role::User, TURN_ABORTED.to_string()),
            ]
        );
    }

    #[test]
    fn history_says_which_tools_finished_before_the_interruption() {
        // `formatInterruptedAssistantToolContent` and
        // `formatCompletedToolSummary` (`session.zig:3020-3055`): tools that
        // finished are named, after whatever partial answer followed them.
        let state = reduce(vec![
            started(),
            SessionEvent::UserMessage {
                text: "go".to_string(),
            },
            assistant("", &[("c1", "read_file"), ("c2", "glob_files")]),
            SessionEvent::ToolResult {
                call_id: "c1".to_string(),
                tool: "read_file".to_string(),
                ok: true,
                output: "bytes".to_string(),
                ending: None,
                lines: None,
                change: None,
            },
            SessionEvent::ToolResult {
                call_id: "c2".to_string(),
                tool: "glob_files".to_string(),
                ok: true,
                output: "a.txt".to_string(),
                ending: None,
                lines: None,
                change: None,
            },
            assistant("so far", &[]),
            interrupted(),
        ])
        .expect("reduces");
        let replay = state.history_messages(Wire::VercelGateway, &state.model);
        let shown = shape(&replay.messages);
        assert_eq!(
            shown[4],
            (
                Role::Assistant,
                "so far\n\nInterrupted by user after completing 2 tool calls: read_file, glob_files."
                    .to_string()
            ),
            "{shown:#?}"
        );
        assert_eq!(shown[5], (Role::User, TURN_ABORTED.to_string()));
        assert_eq!(shown.len(), 6, "{shown:#?}");
    }

    fn result(call_id: &str, tool: &str, ok: bool, output: &str) -> SessionEvent {
        SessionEvent::ToolResult {
            call_id: call_id.to_string(),
            tool: tool.to_string(),
            ok,
            output: output.to_string(),
            ending: None,
            lines: None,
            change: None,
        }
    }

    #[test]
    fn history_answers_a_question_the_user_cancelled_as_the_call_its_turn_stopped_under() {
        // A question cancelled with Ctrl-C or Escape answers `aborted by user`
        // as a failure (`crate::tools::question`), and upstream keeps that
        // call on the interrupted turn (`session.zig:2701-2736`): the call,
        // its answer as `error-text`, then `<turn_aborted>` -- no closing
        // assistant message, and the question is not a tool that completed.
        let state = reduce(vec![
            started(),
            SessionEvent::UserMessage {
                text: "ask me".to_string(),
            },
            assistant("", &[("q1", "ask_user_question")]),
            result("q1", "ask_user_question", false, ABORTED_TOOL_OUTPUT),
            interrupted(),
        ])
        .expect("reduces");
        let replay = state.history_messages(Wire::VercelGateway, &state.model);
        assert_eq!(
            shape(&replay.messages),
            vec![
                (Role::User, "ask me".to_string()),
                (Role::Assistant, "call q1".to_string()),
                (
                    Role::Tool,
                    "result q1 aborted by user error=true".to_string()
                ),
                (Role::User, TURN_ABORTED.to_string()),
            ]
        );
    }

    #[test]
    fn history_answers_a_command_the_user_stopped_as_the_call_its_turn_stopped_under() {
        // A command stopped under its turn answers `aborted by user`
        // (`crate::tools::terminal`), with xfx's note after it when its group
        // could not be emptied; either way it is the call the turn stopped
        // under, not a tool that completed (`fx-interrupt-next-cmd-40x120-
        // bodies/003-completion.json`).
        for output in [
            ABORTED_TOOL_OUTPUT.to_string(),
            format!("{ABORTED_TOOL_OUTPUT}\n... [the command's process group was still there]\n"),
        ] {
            let state = reduce(vec![
                started(),
                SessionEvent::UserMessage {
                    text: "run cmd".to_string(),
                },
                assistant("", &[("c1", "terminal")]),
                result("c1", "terminal", false, &output),
                interrupted(),
            ])
            .expect("reduces");
            let shown = shape(
                &state
                    .history_messages(Wire::VercelGateway, &state.model)
                    .messages,
            );
            assert_eq!(shown.len(), 4, "{shown:#?}");
            assert_eq!(shown[1], (Role::Assistant, "call c1".to_string()));
            assert_eq!(shown[3], (Role::User, TURN_ABORTED.to_string()));
        }
        // A tool's own failure that merely mentions the words is not one.
        assert!(!stopped_answer(false, "no such file: aborted by user"));
        assert!(!stopped_answer(true, ABORTED_TOOL_OUTPUT));
    }

    #[test]
    fn history_names_the_finished_tools_on_the_call_its_turn_stopped_under() {
        // `formatInterruptedAssistantToolContent` (`session.zig:3034-3055`):
        // when the turn stopped under a call, the tools that finished before
        // it are named after the text of the message that made that call.
        let state = reduce(vec![
            started(),
            SessionEvent::UserMessage {
                text: "go".to_string(),
            },
            assistant("", &[("c1", "read_file")]),
            result("c1", "read_file", true, "bytes"),
            assistant("checking", &[("c2", "terminal")]),
            interrupted(),
        ])
        .expect("reduces");
        let replay = state.history_messages(Wire::VercelGateway, &state.model);
        assert_eq!(
            shape(&replay.messages),
            vec![
                (Role::User, "go".to_string()),
                (Role::Assistant, "call c1".to_string()),
                (Role::Tool, "result c1 bytes error=false".to_string()),
                (
                    Role::Assistant,
                    "checking\n\nInterrupted by user after completing 1 tool call: read_file. \
                     | call c2"
                        .to_string()
                ),
                (
                    Role::Tool,
                    "result c2 aborted by user error=true".to_string()
                ),
                (Role::User, TURN_ABORTED.to_string()),
            ]
        );
    }

    #[test]
    fn a_turn_that_failed_before_the_model_wrote_anything_is_not_told_to_it() {
        let ended = |reason| SessionEvent::TurnConcluded {
            outcome: TurnConclusion::Interrupted {
                reason: "the Gateway returned HTTP 401".to_string(),
                terminal_reason: Some(reason),
                cancellation_origin: Default::default(),
            },
        };
        let user = |text: &str| SessionEvent::UserMessage {
            text: text.to_string(),
        };
        let wrote = |tokens| SessionEvent::UsageRecorded {
            input_tokens: None,
            output_tokens: None,
            turn_output_tokens: Some(tokens),
            counted: None,
            call: None,
        };
        let steered = SessionEvent::Steered {
            text: "in French".to_string(),
            source: SteerSource::User,
        };
        use crate::session::TerminalReason::{Cancelled, Failed};
        let too_large = SessionEvent::TurnConcluded {
            outcome: TurnConclusion::Final {
                finish_reason: crate::agent::machine::COMPACTION_ENDED.to_string(),
                steps: 0,
            },
        };
        for (told, turn) in [
            (false, vec![user("lost"), ended(Failed)]),
            (false, vec![user("lost"), steered, wrote(0), ended(Failed)]),
            (false, vec![user("lost"), too_large]),
            // Thinking and nothing else, half an answer, a call: each was
            // asked. So was a turn the person stopped, and one a crash cut.
            (true, vec![user("lost"), wrote(3), ended(Failed)]),
            (
                true,
                vec![user("lost"), assistant("half", &[]), ended(Failed)],
            ),
            (
                true,
                vec![
                    user("lost"),
                    assistant("", &[("c1", "read_file")]),
                    result("c1", "read_file", true, "bytes"),
                    ended(Failed),
                ],
            ),
            (true, vec![user("lost"), ended(Cancelled)]),
            (true, vec![user("lost")]),
        ] {
            let mut events = vec![started(), user("first"), assistant("one", &[]), concluded()];
            events.extend(turn.clone());
            let state = reduce(events).expect("reduces");
            let replay = state.history_messages(Wire::VercelGateway, &state.model);
            let said = shape(&replay.messages);
            assert_eq!(
                said.contains(&(Role::User, "lost".to_string())),
                told,
                "{turn:?}: {said:?}"
            );
            if !told {
                assert_eq!(said.len(), 2, "something of it was told: {said:?}");
            }
            assert_eq!(state.turns.len(), 2, "the log lost the turn");
        }
    }

    #[test]
    fn history_replays_a_failed_result_as_a_failure_and_as_a_call_that_finished() {
        // Upstream sends every result whose status is a failure as
        // `error-text` (`vercel_protocol.zig:742-747`); a call that failed on
        // its own still returned, so it is among the completed ones.
        let state = reduce(vec![
            started(),
            SessionEvent::UserMessage {
                text: "go".to_string(),
            },
            assistant("", &[("c1", "read_file")]),
            result("c1", "read_file", false, "no such file"),
            interrupted(),
        ])
        .expect("reduces");
        let replay = state.history_messages(Wire::VercelGateway, &state.model);
        assert_eq!(
            shape(&replay.messages),
            vec![
                (Role::User, "go".to_string()),
                (Role::Assistant, "call c1".to_string()),
                (Role::Tool, "result c1 no such file error=true".to_string()),
                (
                    Role::Assistant,
                    "Interrupted by user after completing 1 tool call: read_file.".to_string()
                ),
                (Role::User, TURN_ABORTED.to_string()),
            ]
        );
    }

    #[test]
    fn the_aborted_answer_is_the_questions_own_words() {
        assert_eq!(ABORTED_TOOL_OUTPUT, "aborted by user");
    }

    #[test]
    fn history_keeps_a_complete_group_that_precedes_an_incomplete_one() {
        let state = reduce(vec![
            started(),
            SessionEvent::UserMessage {
                text: "go".to_string(),
            },
            SessionEvent::AssistantMessage {
                text: "first".to_string(),
                tool_calls: vec![RecordedToolCall {
                    id: "c1".to_string(),
                    name: "read_file".to_string(),
                    input: serde_json::json!({}),
                }],
                raw_content: Vec::new(),
                responses_state: Vec::new(),
                wire: None,
                model: None,
            },
            SessionEvent::ToolResult {
                ending: None,
                lines: None,
                change: None,
                call_id: "c1".to_string(),
                tool: "read_file".to_string(),
                ok: true,
                output: "bytes".to_string(),
            },
            SessionEvent::AssistantMessage {
                text: "second".to_string(),
                tool_calls: vec![RecordedToolCall {
                    id: "c2".to_string(),
                    name: "read_file".to_string(),
                    input: serde_json::json!({}),
                }],
                raw_content: Vec::new(),
                responses_state: Vec::new(),
                wire: None,
                model: None,
            },
        ])
        .expect("reduces");
        let replay = state.history_messages(Wire::AnthropicMessages, &state.model);
        assert_eq!(replay.messages.len(), 3, "{:?}", replay.messages);
        assert_eq!(replay.messages[1].text(), "first");
    }

    #[test]
    fn a_title_is_the_first_line_of_the_first_prompt_and_is_bounded() {
        assert_eq!(title_of("  hello \n world "), Some("hello".to_string()));
        assert_eq!(
            title_of("\n\n  second line\nthird"),
            Some("second line".to_string())
        );
        assert_eq!(title_of("   "), None);
        // Eight words, joined by one space whatever separated them.
        assert_eq!(
            title_of("one  two\tthree four five six seven eight nine ten").as_deref(),
            Some("one two three four five six seven eight")
        );
        // 240 bytes, the word that does not fit cut where a character ends.
        let long =
            title_of(&format!("{} {}", "x".repeat(200), "\u{e9}".repeat(30))).expect("a title");
        assert_eq!(long.len(), 239, "{long}");
        assert!(long.ends_with('\u{e9}'));
        assert_eq!(title_of(&"x".repeat(300)), Some("x".repeat(240)));
        // A slash command alone gives none; one with more lines under it does.
        assert_eq!(title_of("  /compact  "), None);
        assert_eq!(title_of("/plan\nthe migration").as_deref(), Some("/plan"));
    }

    #[test]
    fn a_session_is_titled_by_the_first_prompt_that_gives_a_title() {
        let state = reduce(vec![
            started(),
            SessionEvent::UserMessage {
                text: "/status".to_string(),
            },
            SessionEvent::TurnConcluded {
                outcome: TurnConclusion::Interrupted {
                    reason: "x".to_string(),
                    terminal_reason: None,
                    cancellation_origin: crate::session::CancellationOrigin::Turn,
                },
            },
            SessionEvent::UserMessage {
                text: "fix the parser please".to_string(),
            },
        ])
        .expect("reduces");
        assert_eq!(state.title().as_deref(), Some("fix the parser please"));
    }

    #[test]
    fn a_title_the_user_chose_outranks_the_first_prompt_and_the_last_one_wins() {
        let asked = vec![
            started(),
            SessionEvent::UserMessage {
                text: "first question alpha".to_string(),
            },
            SessionEvent::TurnConcluded {
                outcome: TurnConclusion::Final {
                    finish_reason: "stop".to_string(),
                    steps: 1,
                },
            },
        ];
        let derived = reduce(asked.clone()).expect("a valid log");
        assert_eq!(derived.title().as_deref(), Some("first question alpha"));

        let mut renamed = asked.clone();
        renamed.push(SessionEvent::SessionRenamed {
            title: "My Title".to_string(),
            source: TitleSource::User,
        });
        assert_eq!(
            reduce(renamed.clone())
                .expect("a valid log")
                .title()
                .as_deref(),
            Some("My Title")
        );
        renamed.push(SessionEvent::SessionRenamed {
            title: "Second name".to_string(),
            source: TitleSource::User,
        });
        assert_eq!(
            reduce(renamed).expect("a valid log").title().as_deref(),
            Some("Second name")
        );

        // A session renamed before anything was asked in it has a title and
        // no turn -- upstream keeps exactly that one on exit.
        let empty = reduce(vec![
            started(),
            SessionEvent::SessionRenamed {
                title: "Before asking".to_string(),
                source: TitleSource::User,
            },
        ])
        .expect("a valid log");
        assert_eq!(empty.title().as_deref(), Some("Before asking"));
        assert!(empty.turns.is_empty());

        // An explicit title is not clipped at the derived title's 80 bytes.
        let wide = "w".repeat(MAX_RENAMED_TITLE_BYTES);
        let state = reduce(vec![
            started(),
            SessionEvent::SessionRenamed {
                title: wide.clone(),
                source: TitleSource::User,
            },
        ])
        .expect("a valid log");
        assert_eq!(state.title(), Some(wide));
    }

    #[test]
    fn a_rename_the_validation_would_refuse_is_not_a_log_xfx_wrote() {
        // An escape too: a title is file input on its way to a terminal, and
        // one holding a sequence never reaches the screen -- the log it is in
        // is refused before any of it is replayed.
        for title in [
            "",
            "  padded ",
            "line\nbreak",
            "set \u{1b}]0;pwned\u{7}",
            &"x".repeat(241),
        ] {
            let refused = reduce(vec![
                started(),
                SessionEvent::SessionRenamed {
                    title: title.to_string(),
                    source: TitleSource::User,
                },
            ]);
            assert!(refused.is_err(), "{title:?} was replayed");
        }
    }

    #[test]
    fn a_title_is_trimmed_and_refused_as_upstreams_is() {
        // `validateSessionTitle`, `app_session_runtime.zig:3790-3799`.
        assert_eq!(validate_title("   My Title  "), Ok("My Title"));
        assert_eq!(validate_title("\t\r\nMy Title\n"), Ok("My Title"));
        assert_eq!(validate_title(""), Err(TitleError::Empty));
        assert_eq!(validate_title(" \t\r\n "), Err(TitleError::Empty));
        assert_eq!(
            validate_title(&"x".repeat(240)),
            Ok("x".repeat(240).as_str())
        );
        assert_eq!(validate_title(&"x".repeat(241)), Err(TitleError::TooLong));
        // Bytes, not characters: 81 three-byte characters are 243 bytes.
        assert_eq!(
            validate_title(&"\u{ac00}".repeat(81)),
            Err(TitleError::TooLong)
        );
        assert_eq!(validate_title("a\nb"), Err(TitleError::Multiline));
        assert_eq!(validate_title("a\tb"), Err(TitleError::NotPrintable));
        assert_eq!(
            validate_title("a\u{1b}]2;x\u{7}"),
            Err(TitleError::NotPrintable)
        );
        assert_eq!(validate_title("a\u{7f}"), Err(TitleError::NotPrintable));
        // Upstream checks the length first.
        assert_eq!(
            validate_title(&format!("{}\u{1b}", "x".repeat(241))),
            Err(TitleError::TooLong)
        );
        assert_eq!(
            validate_title("caf\u{e9} \u{1f600}"),
            Ok("caf\u{e9} \u{1f600}")
        );
    }

    #[test]
    fn a_turn_remembers_when_it_was_asked_when_it_ended_and_what_it_wrote() {
        // `frame` stamps each event at 1000 + its sequence number.
        let state = reduce(vec![
            started(),
            SessionEvent::UserMessage {
                text: "q".to_string(),
            },
            SessionEvent::UsageRecorded {
                input_tokens: Some(6),
                output_tokens: Some(40),
                turn_output_tokens: None,
                counted: None,
                call: None,
            },
            SessionEvent::TurnConcluded {
                outcome: TurnConclusion::Final {
                    finish_reason: "stop".to_string(),
                    steps: 1,
                },
            },
            SessionEvent::UserMessage {
                text: "r".to_string(),
            },
            SessionEvent::TurnConcluded {
                outcome: TurnConclusion::Interrupted {
                    reason: "the turn was cancelled".to_string(),
                    terminal_reason: None,
                    cancellation_origin: crate::session::CancellationOrigin::Turn,
                },
            },
            SessionEvent::UserMessage {
                text: "s".to_string(),
            },
        ])
        .expect("a valid log");
        assert_eq!(
            state.turns[0].timing,
            TurnTiming {
                started_at_ms: 1_002,
                concluded_at_ms: Some(1_004),
                compacted_ms: 0,
                output_tokens: Some(40),
            }
        );
        assert_eq!(
            state.turns[1].timing,
            TurnTiming {
                started_at_ms: 1_005,
                concluded_at_ms: Some(1_006),
                compacted_ms: 0,
                output_tokens: None,
            }
        );
        assert_eq!(state.turns[2].timing.concluded_at_ms, None);
        assert_eq!(state.total_output_tokens, 40);
    }

    #[test]
    fn a_turn_replays_the_out_its_summary_said_and_an_older_frame_its_answering_step() {
        // A turn of two requests, 40 each, said `↓80` under it: the frame
        // keeps that beside the answering step's 40, and the replay reads the
        // 80. The session's own total is still the answering steps', as the
        // meter has always counted it.
        let usage = |output: u64, turn: Option<u64>| SessionEvent::UsageRecorded {
            input_tokens: Some(1300),
            output_tokens: Some(output),
            turn_output_tokens: turn,
            counted: None,
            call: None,
        };
        let concluded = || SessionEvent::TurnConcluded {
            outcome: TurnConclusion::Final {
                finish_reason: "stop".to_string(),
                steps: 2,
            },
        };
        let asked = || SessionEvent::UserMessage {
            text: "q".to_string(),
        };
        let state = reduce(vec![
            started(),
            asked(),
            usage(40, Some(80)),
            concluded(),
            asked(),
            usage(40, None),
            concluded(),
            asked(),
            usage(40, Some(0)),
            concluded(),
        ])
        .expect("a valid log");
        let outs: Vec<Option<u64>> = state
            .turns
            .iter()
            .map(|turn| turn.timing.output_tokens)
            .collect();
        assert_eq!(outs, [Some(80), Some(40), Some(0)]);
        assert_eq!(state.total_output_tokens, 120);
    }

    #[test]
    fn a_seed_is_in_the_session_before_its_log_and_one_that_fails_leaves_none_to_see() {
        // What the TUI held before a session's first save goes into its
        // directory before its log exists (`create_with`), as upstream's
        // first turn writes its held lines in the one publish that makes the
        // session visible (`writeFirstTurn`, `src/core/session_manager/
        // session.zig:503-539@481104fd`): a seed that fails opens nothing,
        // and nothing is listed.
        let root = tempfile::TempDir::new().expect("a profile root");
        let store = SessionStore::open(&root.path().join("profile")).expect("a store");
        let workspace = root.path().join("work");
        std::fs::create_dir(&workspace).expect("a workspace");
        let spec = || NewSession {
            origin_workspace_root: workspace.clone(),
            workspace_root: workspace.clone(),
            model: "m".to_string(),
            permission_mode: PermissionMode::Auto,
            provider: None,
        };
        let refused = SessionId::generate();
        let failed = store.create_with(refused.clone(), spec(), |dir| {
            assert!(
                std::fs::read_dir(dir)
                    .expect("the directory")
                    .next()
                    .is_none(),
                "the seed ran after the log was made"
            );
            Err(io::Error::other("no room"))
        });
        assert!(failed.is_err());
        assert!(!store.session_dir(&refused).join(EVENTS_FILE).exists());
        assert!(!store.session_dir(&refused).join(MANIFEST_FILE).exists());
        let listed = store
            .list(&ListFilter::new(ListScope::AllWorkspaces))
            .expect("a listing");
        assert!(listed.sessions.is_empty(), "{:?}", listed.sessions);

        let id = SessionId::generate();
        let session = store
            .create_with(id.clone(), spec(), |dir| {
                std::fs::write(dir.join("seeded"), b"before the log")
            })
            .expect("a session");
        assert_eq!(
            std::fs::read(store.session_dir(&id).join("seeded")).expect("the seed"),
            b"before the log"
        );
        drop(session);
        let listed = store
            .list(&ListFilter::new(ListScope::AllWorkspaces))
            .expect("a listing");
        assert_eq!(listed.sessions.len(), 1);
    }

    #[test]
    fn a_renamed_session_publishes_its_title_and_a_resume_reads_it_back() {
        let root = tempfile::TempDir::new().expect("a profile root");
        // A directory the store creates, so it is private; the temporary
        // root around it is not.
        let store = SessionStore::open(&root.path().join("profile")).expect("a store");
        let workspace = root.path().join("work");
        std::fs::create_dir(&workspace).expect("a workspace");
        let id = SessionId::generate();
        let mut session = store
            .create(
                id.clone(),
                NewSession {
                    origin_workspace_root: workspace.clone(),
                    workspace_root: workspace.clone(),
                    model: "m".to_string(),
                    permission_mode: PermissionMode::Auto,
                    provider: None,
                },
            )
            .expect("a session");
        store
            .append(
                &mut session,
                SessionEvent::SessionRenamed {
                    title: "My Title".to_string(),
                    source: TitleSource::User,
                },
            )
            .expect("appended");
        store.publish(&mut session).expect("published");
        assert_eq!(
            session
                .manifest()
                .and_then(|manifest| manifest.title.as_deref()),
            Some("My Title")
        );
        drop(session);

        // Listed under it with no turn in it, and resumed with it.
        let listed = store
            .list(&ListFilter::new(ListScope::AllWorkspaces))
            .expect("a listing");
        assert_eq!(listed.sessions.len(), 1);
        assert_eq!(listed.sessions[0].title.as_deref(), Some("My Title"));
        assert_eq!(listed.sessions[0].history_turns, 0);
        let resumed = store
            .resume_without_waiting(&Selector::Id(id.clone()), &workspace, Elsewhere::Refuse)
            .expect("resumed");
        assert_eq!(resumed.session.state().title().as_deref(), Some("My Title"));

        // Held now, so a second resume that does not wait is refused at once
        // as the session another process has open.
        match store.resume_without_waiting(&Selector::Id(id.clone()), &workspace, Elsewhere::Refuse)
        {
            Err(SessionError::Busy { id: busy }) => assert_eq!(busy, id.as_str()),
            other => panic!("a held session was not refused as busy: {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_closed_writer_is_not_kept_holding_by_a_copy_of_its_descriptor() {
        // A child another thread is starting holds a copy of every descriptor
        // until its `execve` -- on Linux even through `posix_spawn` -- and the
        // lock is the file description's. `try_clone` makes that same copy
        // without a fork, so the case is the race with the timing taken out.
        // Red before: the copy kept the lock after the writer was dropped, and
        // the picker's one try refused a session nobody was writing
        // (`resuming_from_the_picker_swaps_the_conversation_and_refuses_a_held_one_at_once`,
        // aarch64 Linux CI).
        let root = tempfile::TempDir::new().expect("a profile root");
        let store = SessionStore::open(&root.path().join("profile")).expect("a store");
        let workspace = root.path().join("work");
        std::fs::create_dir(&workspace).expect("a workspace");
        let id = SessionId::generate();
        let session = store
            .create(
                id.clone(),
                NewSession {
                    origin_workspace_root: workspace.clone(),
                    workspace_root: workspace.clone(),
                    model: "m".to_string(),
                    permission_mode: PermissionMode::Auto,
                    provider: None,
                },
            )
            .expect("a session");
        let inherited = session
            .disk
            .as_ref()
            .expect("a saved session")
            .file
            .try_clone()
            .expect("a copy of the descriptor");
        drop(session);

        let resumed = store
            .resume_without_waiting(&Selector::Id(id.clone()), &workspace, Elsewhere::Refuse)
            .expect("a closed writer's session resumes at once");
        // And the lock is the new writer's now, copy or no copy.
        match store.resume_without_waiting(&Selector::Id(id.clone()), &workspace, Elsewhere::Refuse)
        {
            Err(SessionError::Busy { id: busy }) => assert_eq!(busy, id.as_str()),
            other => panic!("a held session was not refused as busy: {other:?}"),
        }
        drop(inherited);
        drop(resumed);
    }

    #[test]
    fn a_refusal_that_quotes_a_session_file_says_it_without_its_control_characters() {
        // The refusal is written to a terminal -- the TUI's `fail` and the
        // binary's both print it as it displays -- and what it quotes is read
        // from the session's files: here a manifest whose model disagrees with
        // the log's. Red before: the escapes reached the message as written.
        let root = tempfile::TempDir::new().expect("a profile root");
        let (store, recorder, id, workspace) = recorder_in(root.path());
        drop(recorder);
        let path = store.session_dir(&id).join(MANIFEST_FILE);
        let mut manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("a manifest"))
                .expect("JSON");
        manifest["model"] =
            serde_json::Value::String("x\u{1b}]0;pwned\u{7}\u{1b}[2J\u{9b}31m\ny".to_string());
        std::fs::write(&path, format!("{manifest}\n")).expect("rewritten");

        let refusal =
            match store.resume_without_waiting(&Selector::Id(id), &workspace, Elsewhere::Refuse) {
                Err(err @ SessionError::Corrupt { .. }) => err.to_string(),
                other => panic!("a manifest that disagrees was not refused: {other:?}"),
            };
        assert!(refusal.contains("model="), "{refusal:?}");
        assert!(
            refusal.contains("]0;pwned"),
            "still says what it read: {refusal:?}"
        );
        assert!(!refusal.chars().any(char::is_control), "{refusal:?}");
    }

    /// A recorder on a fresh session in a private profile under `root`, and
    /// the workspace it was opened in.
    fn recorder_in(root: &Path) -> (SessionStore, SessionRecorder, SessionId, PathBuf) {
        let store = SessionStore::open(&root.join("profile")).expect("a store");
        let workspace = root.join("work");
        std::fs::create_dir_all(&workspace).expect("a workspace");
        let id = SessionId::generate();
        let session = store
            .create(
                id.clone(),
                NewSession {
                    origin_workspace_root: workspace.clone(),
                    workspace_root: workspace.clone(),
                    model: "m".to_string(),
                    permission_mode: PermissionMode::Auto,
                    provider: None,
                },
            )
            .expect("a session");
        let recorder = SessionRecorder::new(store.clone(), session);
        (store, recorder, id, workspace)
    }

    fn shot(id: u32) -> crate::image::Image {
        crate::image::Image::new(
            id,
            PathBuf::from("/w/shot.png"),
            crate::image::MediaType::Png,
            Arc::from(crate::image::fixture::SHOT_PNG),
        )
    }

    fn images_of(message: &Message) -> usize {
        message
            .content
            .iter()
            .filter(|part| matches!(part, crate::gateway::protocol::ContentPart::Image { .. }))
            .count()
    }

    fn saved_paths(message: &Message) -> Vec<PathBuf> {
        message
            .content
            .iter()
            .filter_map(|part| match part {
                crate::gateway::protocol::ContentPart::Image {
                    saved: Some(path), ..
                } => Some(path.to_path_buf()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn an_unsaved_store_keeps_its_session_in_memory_and_refuses_the_rest() {
        // Upstream's session with no store (`initializePersistence`,
        // `src/core/app/app_session_runtime.zig:1438-1449@481104fd`): the
        // conversation runs, nothing is kept, and anything that needs the
        // store says `SessionStoreUnavailable`.
        let store = SessionStore::unsaved();
        assert!(store.is_unsaved());
        let workspace = PathBuf::from("/w");
        let id = SessionId::generate();
        let session = store
            .create_with(
                id.clone(),
                NewSession {
                    origin_workspace_root: workspace.clone(),
                    workspace_root: workspace.clone(),
                    model: "m".to_string(),
                    permission_mode: PermissionMode::Auto,
                    provider: None,
                },
                |_| panic!("an unsaved session has no directory to seed"),
            )
            .expect("an unsaved session opens");
        assert_eq!(session.dir(), None);
        let mut recorder = SessionRecorder::new(store.clone(), session);
        recorder.commit(SessionEvent::UserMessage {
            text: "hello".to_string(),
        });
        assert_eq!(recorder.attach_images(&[shot(1)]), None);
        recorder.commit(SessionEvent::AssistantMessage {
            text: "kept in memory".to_string(),
            tool_calls: Vec::new(),
            raw_content: Vec::new(),
            responses_state: Vec::new(),
            wire: None,
            model: None,
        });
        assert_eq!(recorder.failure(), None);
        let turn = &recorder.state().turns[0];
        assert_eq!(turn.user, "hello");
        assert_eq!(turn.images.len(), 1, "the image is the turn's");
        assert_eq!(turn.images[0].recorded.path, "/w/shot.png");

        let unavailable = |err: SessionError| match err {
            SessionError::Unavailable { detail } => assert_eq!(detail, NO_STORE),
            other => panic!("not upstream's refusal: {other}"),
        };
        unavailable(
            store
                .list(&ListFilter::new(ListScope::AllWorkspaces))
                .expect_err("nothing to list"),
        );
        unavailable(
            store
                .detail(&Selector::Last, &workspace)
                .expect_err("nothing to read"),
        );
        unavailable(
            store
                .resume_without_waiting(&Selector::Id(id.clone()), &workspace, Elsewhere::Refuse)
                .expect_err("nothing to resume"),
        );
        unavailable(
            store
                .fork(&id, fork::ForkAt::Now, &workspace)
                .expect_err("nothing to fork"),
        );
        // Its paths name nowhere a write could land: below a file.
        assert!(store.profile_dir().starts_with("/dev/null"));
        assert!(!store.session_dir(&id).exists());
    }

    #[test]
    fn an_unsaved_sessions_images_are_sent_again_on_every_later_turn() {
        // A turn's images go out again with each later request, as a saved
        // session's do from their copies (the next test): an unsaved
        // session keeps no copy of its own, so it holds the bytes it was
        // handed -- an attached file's, a paste's, a tool's -- and names
        // each only by a copy xfx keeps outside it (`Image::own_copy`): this
        // attached file has none here, so it is named by nothing.
        let store = SessionStore::unsaved();
        let session = store
            .create(
                SessionId::generate(),
                NewSession {
                    origin_workspace_root: PathBuf::from("/w"),
                    workspace_root: PathBuf::from("/w"),
                    model: "m".to_string(),
                    permission_mode: PermissionMode::Auto,
                    provider: None,
                },
            )
            .expect("an unsaved session");
        let mut recorder = SessionRecorder::new(store, session);
        recorder.commit(SessionEvent::UserMessage {
            text: "[Image #3][Image #4] what is in this image?".to_string(),
        });
        assert_eq!(recorder.attach_images(&[shot(3), shot(4)]), None);
        recorder.commit(SessionEvent::AssistantMessage {
            text: String::new(),
            tool_calls: vec![RecordedToolCall {
                id: "c1".to_string(),
                name: "read_file".to_string(),
                input: serde_json::json!({"path": "shot.png"}),
            }],
            raw_content: Vec::new(),
            responses_state: Vec::new(),
            wire: None,
            model: None,
        });
        recorder.commit(SessionEvent::ToolResult {
            call_id: "c1".to_string(),
            tool: "read_file".to_string(),
            ok: true,
            output: "image attached".to_string(),
            ending: None,
            lines: None,
            change: None,
        });
        let image = crate::image::ToolImage {
            media_type: crate::image::MediaType::Png,
            data: Arc::from(crate::image::fixture::SHOT_PNG),
            path: "shot.png".to_string(),
        };
        recorder.attach_tool_images("c1", std::slice::from_ref(&image));
        recorder.commit(SessionEvent::TurnConcluded {
            outcome: TurnConclusion::Final {
                finish_reason: "stop".to_string(),
                steps: 2,
            },
        });
        assert_eq!(recorder.failure(), None);

        // The next turn's history: both prompt images and the tool's, with
        // nothing withheld.
        let live = recorder
            .state()
            .history_messages(Wire::VercelGateway, &recorder.state().model);
        assert_eq!(images_of(&live.messages[0]), 2, "{:?}", live.messages[0]);
        assert!(
            live.copies.is_empty(),
            "a live image was read from its copy"
        );
        // An attached file is xfx's to send, not to name: the note for an
        // image left out names only a copy xfx keeps, and this session keeps
        // none of it.
        assert!(
            saved_paths(&live.messages[0]).is_empty(),
            "{:?}",
            live.messages[0]
        );
        let carried: Vec<crate::image::ToolImage> = live
            .messages
            .iter()
            .flat_map(|message| message.content.iter())
            .flat_map(|part| match part {
                crate::gateway::protocol::ContentPart::ToolResult { images, .. } => images.clone(),
                _ => Vec::new(),
            })
            .collect();
        assert_eq!(carried, [image]);
    }

    #[test]
    fn a_turns_images_are_saved_beside_the_log_and_sent_again_after_a_resume() {
        let root = tempfile::TempDir::new().expect("a root");
        let (store, mut recorder, id, workspace) = recorder_in(root.path());
        recorder.commit(SessionEvent::UserMessage {
            text: "[Image #3][Image #4] what is in this image?".to_string(),
        });
        let saved = recorder.attach_images(&[shot(3), shot(4)]);
        recorder.commit(SessionEvent::TurnConcluded {
            outcome: TurnConclusion::Final {
                finish_reason: "stop".to_string(),
                steps: 1,
            },
        });
        assert_eq!(recorder.failure(), None);

        // The live state sends them without reading them back.
        let live = recorder
            .state()
            .history_messages(Wire::VercelGateway, &recorder.state().model);
        assert_eq!(images_of(&live.messages[0]), 2);
        assert!(
            live.copies.is_empty(),
            "a live image was read from its copy"
        );

        // Each copy is owner-only, in an owner-only directory, under the name
        // the digest gives it, and byte for byte what was attached.
        let folder = store.session_dir(&id).join(IMAGES_DIR);
        assert_eq!(saved.as_deref(), Some(folder.as_path()));
        let name = shot(3).snapshot_name();
        let copy = folder.join(&name);
        // An image withheld at send is named by this copy.
        assert_eq!(saved_paths(&live.messages[0])[0], copy);
        assert_eq!(
            std::fs::read(&copy).expect("a copy"),
            crate::image::fixture::SHOT_PNG
        );
        {
            use std::os::unix::fs::PermissionsExt;
            let mode =
                |path: &Path| std::fs::metadata(path).expect("mode").permissions().mode() & 0o777;
            assert_eq!(mode(&folder), 0o700);
            assert_eq!(mode(&copy), 0o600);
        }
        // The log names them by reference: no bytes in it.
        let log = std::fs::read_to_string(store.session_dir(&id).join(EVENTS_FILE)).expect("log");
        assert!(log.contains("\"kind\":\"images_attached\""), "{log}");
        assert!(
            !log.contains(crate::image::fixture::SHOT_PNG_BASE64),
            "{log}"
        );
        drop(recorder);

        let resumed = store
            .resume(&Selector::Id(id.clone()), &workspace)
            .expect("resumed");
        let state = resumed.session.state();
        assert_eq!(state.turns[0].images.len(), 2);
        assert_eq!(state.turns[0].images[0].recorded.id, 3);
        let replay = state.history_messages(Wire::AnthropicMessages, &state.model);
        assert_eq!(images_of(&replay.messages[0]), 2, "{:?}", replay.messages);
        assert_eq!(
            replay.copies.len(),
            2,
            "a resumed image is read from its copy"
        );
        assert_eq!(saved_paths(&replay.messages[0])[0], copy);
    }

    #[test]
    fn a_pasted_clipboard_image_is_recorded_by_the_copy_the_session_keeps() {
        // Its paste-time copy is removed with the process; a resumed card
        // links the session's own.
        let root = tempfile::TempDir::new().expect("a root");
        let (store, mut recorder, id, _workspace) = recorder_in(root.path());
        recorder.commit(SessionEvent::UserMessage {
            text: "[Image #1]".to_string(),
        });
        let mut pasted = shot(1);
        pasted.path = PathBuf::from("/tmp/xfx-image-snapshots-x/image-1-0.bin");
        pasted.copied = true;
        recorder.attach_images(&[pasted.clone(), shot(2)]);
        let recorded = &recorder.state().turns[0].images;
        let folder = store.session_dir(&id).join(IMAGES_DIR);
        assert_eq!(
            recorded[0].recorded.path,
            folder.join(pasted.snapshot_name()).display().to_string()
        );
        assert_eq!(recorded[1].recorded.path, "/w/shot.png");
    }

    /// Every file under `dir`, by its path from `dir`: its mode and its bytes
    /// -- what a refused resume must leave as it found it.
    fn every_file(dir: &Path) -> Vec<(String, u32, Vec<u8>)> {
        use std::os::unix::fs::PermissionsExt;
        let mut out = Vec::new();
        let mut pending = vec![dir.to_path_buf()];
        while let Some(at) = pending.pop() {
            for entry in std::fs::read_dir(&at).expect("a listing") {
                let path = entry.expect("an entry").path();
                let meta = std::fs::symlink_metadata(&path).expect("metadata");
                let name = path
                    .strip_prefix(dir)
                    .expect("inside")
                    .display()
                    .to_string();
                let mode = meta.permissions().mode();
                if meta.is_dir() {
                    out.push((name, mode, Vec::new()));
                    pending.push(path);
                } else if meta.file_type().is_symlink() {
                    let target = std::fs::read_link(&path).expect("a link");
                    out.push((name, mode, target.display().to_string().into_bytes()));
                } else {
                    out.push((name, mode, std::fs::read(&path).expect("bytes")));
                }
            }
        }
        out.sort();
        out
    }

    #[test]
    fn a_prompt_images_copy_gone_or_not_a_file_refuses_the_resume_in_upstreams_words_and_changes_nothing(
    ) {
        // Upstream reads every prompt image's blob path as it reads the
        // conversation (`decodeUser`, `session_adapter.zig:2871-2893@481104fd`):
        // a blob that is not there, or not a regular file -- its `stat` does
        // not follow a link (`blobExists`, `session.zig:1666-1681`;
        // `storage.zig:341-346`) -- is `InvalidSessionFormat`, and the launch
        // says `saved session is unreadable` (`app_entry_runtime.zig:278-285`).
        // Its bytes are not read there (`api.zig:433-442`). The log has a tail
        // past its published end, which a resume that went on would cut off.
        for how in ["removed", "a symlink to a good copy", "a directory"] {
            let root = tempfile::TempDir::new().expect("a root");
            let (store, mut recorder, id, workspace) = recorder_in(root.path());
            recorder.commit(SessionEvent::UserMessage {
                text: "[Image #1][Image #2] compare".to_string(),
            });
            recorder.attach_images(&[shot(1), shot(2)]);
            assert_eq!(recorder.failure(), None);
            drop(recorder);
            let dir = store.session_dir(&id);
            let copy = dir.join(IMAGES_DIR).join(shot(2).snapshot_name());
            std::fs::remove_file(&copy).expect("remove");
            match how {
                "removed" => {}
                "a symlink to a good copy" => {
                    let elsewhere = root.path().join("elsewhere.png");
                    std::fs::write(&elsewhere, crate::image::fixture::SHOT_PNG).expect("a decoy");
                    std::os::unix::fs::symlink(&elsewhere, &copy).expect("a symlink");
                }
                _ => std::fs::create_dir(&copy).expect("a directory"),
            }
            {
                use std::io::Write as _;
                let mut log = std::fs::OpenOptions::new()
                    .append(true)
                    .open(dir.join(EVENTS_FILE))
                    .expect("the log");
                log.write_all(b"{\"seq\":99,\"torn\":").expect("a tail");
            }
            let before = every_file(&dir);
            for waiting in [true, false] {
                let refused = if waiting {
                    store.resume(&Selector::Id(id.clone()), &workspace)
                } else {
                    store.resume_without_waiting(
                        &Selector::Id(id.clone()),
                        &workspace,
                        Elsewhere::Refuse,
                    )
                };
                match refused {
                    Err(err) => assert_eq!(
                        err.to_string(),
                        format!(
                            "session `{id}` cannot be opened: an image it holds is missing from \
                             its `images` folder"
                        ),
                        "{how}, waiting: {waiting}"
                    ),
                    Ok(_) => panic!("{how}, waiting: {waiting}: the resume went on"),
                }
                assert_eq!(
                    every_file(&dir),
                    before,
                    "{how}, waiting: {waiting}: a refused resume changed the session"
                );
            }
        }
    }

    /// The bytes of each image part of `message`, and the copy it names.
    fn image_parts(message: &Message) -> Vec<(Vec<u8>, Option<PathBuf>)> {
        message
            .content
            .iter()
            .filter_map(|part| match part {
                ContentPart::Image { data, saved, .. } => {
                    Some((data.to_vec(), saved.as_deref().map(Path::to_path_buf)))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_resumed_prompt_images_copy_is_read_when_the_history_is_built_and_resumes_whatever_its_bytes(
    ) {
        // The resume checks only that the copy is a file (`blobExists` reads no
        // byte, `session.zig:1666-1681@481104fd`); its bytes are read when a
        // request is built, and every request after reads them again
        // ([`CopiesChecked`]). What the history holds is what was read then --
        // no bytes when the copy cannot be opened, at most one byte past what
        // one request can carry (upstream reads the header and the size,
        // `image_attachments.zig:814-850@481104fd`) -- for
        // [`crate::image::withhold`] to decide on; no byte of it is sent.
        let root_user = rustix::process::geteuid().as_raw() == 0;
        let mut tampered = crate::image::fixture::SHOT_PNG.to_vec();
        tampered[40] ^= 0xff;
        let whole = crate::image::fixture::SHOT_PNG.to_vec();
        let fit = crate::image::MAX_ENCODED_BYTES / 4 * 3;
        let mut cases = vec![
            ("whole", whole.clone(), whole.len()),
            ("other bytes", tampered.clone(), tampered.len()),
            ("cut short", whole[..10].to_vec(), 10),
            ("past what one request carries", whole.clone(), fit + 1),
        ];
        if !root_user {
            cases.push(("unreadable", Vec::new(), 0));
        }
        for (how, head, length) in cases {
            let root = tempfile::TempDir::new().expect("a root");
            let (store, mut recorder, id, workspace) = recorder_in(root.path());
            recorder.commit(SessionEvent::UserMessage {
                text: "[Image #1] look".to_string(),
            });
            recorder.attach_images(&[shot(1)]);
            drop(recorder);
            let copy = store
                .session_dir(&id)
                .join(IMAGES_DIR)
                .join(shot(1).snapshot_name());
            match how {
                "other bytes" => std::fs::write(&copy, &tampered).expect("tamper"),
                // 20 MiB and one byte: read no further than one byte past the
                // most one request can carry.
                "past what one request carries" => std::fs::OpenOptions::new()
                    .write(true)
                    .open(&copy)
                    .and_then(|file| file.set_len(crate::image::MAX_IMAGE_BYTES + 1))
                    .expect("resize"),
                "cut short" => std::fs::OpenOptions::new()
                    .write(true)
                    .open(&copy)
                    .and_then(|file| file.set_len(length as u64))
                    .expect("resize"),
                "unreadable" => {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o000))
                        .expect("chmod");
                }
                _ => {}
            }
            let resumed = store
                .resume(&Selector::Id(id.clone()), &workspace)
                .expect("its copy is a file, so the session reads");
            let state = resumed.session.state();
            let replay = state.history_messages(Wire::VercelGateway, &state.model);
            let parts = image_parts(&replay.messages[0]);
            assert_eq!(parts.len(), 1, "{how}");
            let (data, saved) = &parts[0];
            assert_eq!(saved.as_deref(), Some(copy.as_path()), "{how}");
            assert_eq!(data.len(), length, "{how}");
            assert!(data.starts_with(&head), "{how}");
            assert_eq!(replay.copies.len(), 1, "{how}");
        }
    }

    #[test]
    fn a_prompt_image_never_read_back_goes_without_bytes_or_a_copy() {
        // `imageFile` finds neither bytes nor a file (`image_attachments.zig:
        // 1239-1243@481104fd`): left out with the note that names no file
        // ([`crate::image::withhold`]), and no copy to check again.
        let record = |id: u32| RecordedImage {
            id,
            path: "/w/shot.png".to_string(),
            media_type: "image/png".to_string(),
            sha256: crate::image::digest(crate::image::fixture::SHOT_PNG),
            bytes: crate::image::fixture::SHOT_PNG.len() as u64,
        };
        let state = reduce(vec![
            started(),
            SessionEvent::UserMessage {
                text: "[Image #1] look".to_string(),
            },
            SessionEvent::ImagesAttached {
                images: vec![record(1)],
            },
        ])
        .expect("reduced");
        let replay = state.history_messages(Wire::VercelGateway, "m");
        assert_eq!(image_parts(&replay.messages[0]), [(Vec::new(), None)]);
        assert!(replay.copies.is_empty());
    }

    #[tokio::test]
    async fn each_request_sends_a_copy_upstream_has_just_checked_holds_it_back_or_fails() {
        // Upstream, for every request: an image whose file it cannot open, or
        // whose size from `stat` is past 5 MiB encoded, is held back with its
        // note -- the pixel size kept from the turn's first look -- and the
        // request goes (`withholdOversizedAttachments`, `attachmentRawBytes`,
        // `image_attachments.zig:805-850@481104fd`, `:1011-1045`, each request
        // from `orchestrator.zig:7612-7632`); one it keeps is sent as the bytes
        // `loadVerifiedSnapshot` has just hashed, and bytes that are not the
        // digest's fail the request, `ImageSnapshotCorrupt` (`:1260-1320`,
        // `vercel_protocol.zig:873-890`). So no byte read when the history was
        // built is ever sent: not a changed copy's after it is gone, and not
        // after a repair, which a later request reads again.
        use crate::gateway::Provider as _;
        struct Sent(std::cell::RefCell<Vec<crate::gateway::protocol::CompletionRequest>>);
        #[async_trait::async_trait(?Send)]
        impl crate::gateway::Provider for Sent {
            async fn stream(
                &self,
                request: &crate::gateway::protocol::CompletionRequest,
                _deltas: &mut dyn crate::gateway::DeltaSink,
            ) -> Result<crate::gateway::protocol::Completion, crate::gateway::ProviderError>
            {
                self.0.borrow_mut().push(request.clone());
                Err(crate::gateway::ProviderError::Cancelled)
            }
        }
        struct Quiet;
        impl crate::gateway::DeltaSink for Quiet {
            fn text_delta(&mut self, _text: &str) -> io::Result<()> {
                Ok(())
            }
        }
        let whole = crate::image::fixture::SHOT_PNG.to_vec();
        let mut tampered = whole.clone();
        tampered[40] ^= 0xff;
        let fit = crate::image::MAX_ENCODED_BYTES / 4 * 3;
        let note = |copy: &Path| {
            format!(
                "[Image #1 not sent: image/png is 4x4 pixels. This request permits at most 8000 \
                 per side and 5 MiB encoded per image. The original is saved at {}. Use an \
                 available image tool to save a smaller copy to a new file ending in .png, then \
                 read_file the copy. If no image tool is available, ask the user before \
                 installing one.]\n[Image #1] look",
                copy.display()
            )
        };
        // What the copy holds when the history is built, and before each of
        // two requests; what each request sent, its image's bytes or its text.
        enum Copy {
            Is(Vec<u8>),
            Grown,
            Gone,
            // Between the open and the read: the copy is made this long, longer or
            // shorter, or the descriptor the read is given cannot be read.
            ResizedInTheRead(u64),
            UnreadableInTheRead,
        }
        let cases = [
            ("changed, then gone", tampered.clone(), vec![Copy::Gone]),
            (
                "changed, repaired, then gone",
                tampered.clone(),
                vec![Copy::Is(whole.clone()), Copy::Gone],
            ),
            (
                "whole, then grown past the limit",
                whole.clone(),
                vec![Copy::Grown],
            ),
            (
                "whole, then changed",
                whole.clone(),
                vec![Copy::Is(tampered.clone())],
            ),
            // Upstream reads to the end, past the size it `stat`ed: a byte more
            // is not the digest's, and past the limit is `ImageTooLarge`
            // (`loadVerifiedSnapshot`, `image_attachments.zig:1260-1320@481104fd`).
            (
                "whole, then a byte more in the read",
                whole.clone(),
                vec![Copy::ResizedInTheRead(74)],
            ),
            (
                "whole, then past the limit in the read",
                whole.clone(),
                vec![Copy::ResizedInTheRead(crate::image::MAX_IMAGE_BYTES + 1)],
            ),
            (
                "whole, then a read that fails",
                whole.clone(),
                vec![Copy::UnreadableInTheRead],
            ),
            // Fewer bytes than the open found are not the digest's either: the
            // request fails before the model is asked, and nothing is sent.
            (
                "whole, then cut short in the read",
                whole.clone(),
                vec![Copy::ResizedInTheRead(10)],
            ),
        ];
        for (how, built, before) in cases {
            let root = tempfile::TempDir::new().expect("a root");
            let (store, mut recorder, id, workspace) = recorder_in(root.path());
            recorder.commit(SessionEvent::UserMessage {
                text: "[Image #1] look".to_string(),
            });
            recorder.attach_images(&[shot(1)]);
            drop(recorder);
            let copy = store
                .session_dir(&id)
                .join(IMAGES_DIR)
                .join(shot(1).snapshot_name());
            std::fs::write(&copy, &built).expect("the copy at the build");
            let resumed = store
                .resume(&Selector::Id(id.clone()), &workspace)
                .expect("resumed");
            let state = resumed.session.state();
            let replay = state.history_messages(Wire::VercelGateway, &state.model);
            let request = crate::gateway::protocol::CompletionRequest {
                model: "m".to_string(),
                messages: crate::image::withhold(replay.messages),
                tools: Vec::new(),
                tool_choice: crate::gateway::protocol::ToolChoice::Auto,
            };
            let sent = Sent(std::cell::RefCell::new(Vec::new()));
            let checked = CopiesChecked {
                inner: &sent,
                copies: replay.copies,
                failed: Default::default(),
            };
            let mut got = Vec::new();
            for change in before {
                let mut during: Option<BeforeTheRead> = None;
                match change {
                    Copy::Is(bytes) => std::fs::write(&copy, bytes).expect("rewrite"),
                    Copy::Grown => std::fs::OpenOptions::new()
                        .write(true)
                        .open(&copy)
                        .and_then(|file| file.set_len(fit as u64 + 1))
                        .expect("grow"),
                    Copy::Gone => std::fs::remove_file(&copy).expect("remove"),
                    Copy::ResizedInTheRead(to) => {
                        during = Some(Box::new(move |path, _| {
                            std::fs::OpenOptions::new()
                                .write(true)
                                .open(path)
                                .and_then(|file| file.set_len(to))
                                .expect("resize in the read");
                        }))
                    }
                    Copy::UnreadableInTheRead => {
                        during = Some(Box::new(|path, file| {
                            *file = std::fs::OpenOptions::new()
                                .write(true)
                                .open(path)
                                .expect("a descriptor that cannot be read");
                        }))
                    }
                }
                BEFORE_THE_READ.with(|hook| *hook.borrow_mut() = during);
                let asked = sent.0.borrow().len();
                let result = checked.stream(&request, &mut Quiet).await;
                BEFORE_THE_READ.with(|hook| *hook.borrow_mut() = None);
                got.push(match sent.0.borrow().get(asked) {
                    Some(sent) => match image_parts(&sent.messages[0]).as_slice() {
                        [(data, _)] => {
                            format!("sent {} bytes", data.len())
                                + if *data == whole { ", whole" } else { "" }
                        }
                        [] => sent.messages[0].text(),
                        _ => "two images".to_string(),
                    },
                    None => format!("{:?}", result.err()),
                });
            }
            let held = note(&copy);
            let failed = |name| format!("{:?}", Some(crate::gateway::ProviderError::Image(name)));
            let want: Vec<String> = match how {
                "changed, then gone" => vec![held],
                "changed, repaired, then gone" => vec!["sent 73 bytes, whole".to_string(), held],
                "whole, then grown past the limit" => vec![held],
                "whole, then past the limit in the read" => vec![failed("ImageTooLarge")],
                "whole, then a read that fails" => vec![failed("ReadFailed")],
                _ => vec![failed("ImageSnapshotCorrupt")],
            };
            assert_eq!(got, want, "{how}");
        }
        // The TUI says each as upstream's does (`formatErrorBody`,
        // `detailedErrorSummary`, `app_process_runtime.zig:99-136@481104fd`;
        // `image_too_large_notice`, `image_attachments.zig:24`).
        for (name, said) in [
            (
                "ImageSnapshotCorrupt",
                "request failed: ImageSnapshotCorrupt",
            ),
            ("ReadFailed", "request failed: ReadFailed"),
            (
                "ImageTooLarge",
                "request failed: image exceeds the 20 MiB limit (ImageTooLarge)",
            ),
        ] {
            assert_eq!(crate::gateway::ProviderError::Image(name).to_string(), said);
        }
    }

    /// A `read_file` result and its tool images, recorded by `recorder` in
    /// the turn it is in: call `call_id`, output `output`, one image per
    /// entry of `images`.
    fn a_result_with_images(
        recorder: &mut SessionRecorder,
        call_id: &str,
        output: &str,
        images: &[crate::image::ToolImage],
    ) {
        recorder.commit(SessionEvent::AssistantMessage {
            text: String::new(),
            tool_calls: vec![RecordedToolCall {
                id: call_id.to_string(),
                name: "read_file".to_string(),
                input: serde_json::json!({"path": "shot.png"}),
            }],
            raw_content: Vec::new(),
            responses_state: Vec::new(),
            wire: None,
            model: None,
        });
        recorder.commit(SessionEvent::ToolResult {
            call_id: call_id.to_string(),
            tool: "read_file".to_string(),
            ok: true,
            output: output.to_string(),
            ending: None,
            lines: None,
            change: None,
        });
        recorder.attach_tool_images(call_id, images);
    }

    /// A PNG's bytes told apart by their last byte, so each has a copy of its
    /// own.
    fn tool_shot(last: u8) -> crate::image::ToolImage {
        let mut bytes = crate::image::fixture::SHOT_PNG.to_vec();
        *bytes.last_mut().expect("bytes") = last;
        crate::image::ToolImage {
            media_type: crate::image::MediaType::Png,
            data: Arc::from(bytes),
            path: "shot.png".to_string(),
        }
    }

    /// Each tool result of `messages`: its call, its output, and how many
    /// images go with it.
    fn results_of(messages: &[Message]) -> Vec<(String, String, usize)> {
        messages
            .iter()
            .flat_map(|message| message.content.iter())
            .filter_map(|part| match part {
                ContentPart::ToolResult {
                    call_id,
                    output,
                    images,
                    ..
                } => Some((call_id.clone(), output.clone(), images.len())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_tool_images_lost_copy_is_told_to_the_model_in_front_of_its_result() {
        // Upstream keeps a result's images under one handle and loads them
        // whole or not at all (`retainToolImages`,
        // `execution_memory.zig:975-991@481104fd`; `loadToolImages`,
        // `result_store.zig:286-302`). One it cannot load is told to the
        // model in front of the result, `[Stored tool image unavailable:
        // <error>]`, and nothing goes on screen (`materializeToolImages`,
        // `execution_memory.zig:993-1022`): a blob that is not there is
        // `ResultHandleNotFound` (`result_store.zig:728-742`), one whose bytes
        // changed `BlobDamaged`, and one its read cannot open as a file
        // `BlobStoreFailed` (`session_adapter.zig:1134-1160`,
        // `session.zig:1642-1665`). Here the first result's two images lose
        // one copy, the second's its bytes, the third's are whole, and the
        // fourth's copy is a directory.
        let root = tempfile::TempDir::new().expect("a root");
        let (store, mut recorder, id, workspace) = recorder_in(root.path());
        recorder.commit(SessionEvent::UserMessage {
            text: "look at the pictures".to_string(),
        });
        a_result_with_images(
            &mut recorder,
            "c1",
            "two images",
            &[tool_shot(1), tool_shot(2)],
        );
        a_result_with_images(&mut recorder, "c2", "one image", &[tool_shot(3)]);
        a_result_with_images(&mut recorder, "c3", "a whole one", &[tool_shot(4)]);
        a_result_with_images(&mut recorder, "c4", "a folder", &[tool_shot(5)]);
        recorder.commit(SessionEvent::TurnConcluded {
            outcome: TurnConclusion::Final {
                finish_reason: "stop".to_string(),
                steps: 5,
            },
        });
        assert_eq!(recorder.failure(), None);
        drop(recorder);
        let folder = store.session_dir(&id).join(IMAGES_DIR);
        let name = |image: &crate::image::ToolImage, id: u32| {
            crate::image::snapshot_name(id, &crate::image::digest(&image.data))
        };
        std::fs::remove_file(folder.join(name(&tool_shot(2), 2))).expect("remove");
        let mut changed = tool_shot(3).data.to_vec();
        changed[40] ^= 0xff;
        std::fs::write(folder.join(name(&tool_shot(3), 1)), &changed).expect("tamper");
        let replaced = folder.join(name(&tool_shot(5), 1));
        std::fs::remove_file(&replaced).expect("remove");
        std::fs::create_dir(&replaced).expect("a directory");

        let resumed = store
            .resume(&Selector::Id(id.clone()), &workspace)
            .expect("a tool image's copy does not stop a resume");
        let replay = resumed
            .session
            .state()
            .history_messages(Wire::AnthropicMessages, &resumed.session.state().model);
        assert_eq!(
            results_of(&replay.messages),
            [
                (
                    "c1".to_string(),
                    "[Stored tool image unavailable: ResultHandleNotFound]\ntwo images".to_string(),
                    0
                ),
                (
                    "c2".to_string(),
                    "[Stored tool image unavailable: BlobDamaged]\none image".to_string(),
                    0
                ),
                ("c3".to_string(), "a whole one".to_string(), 1),
                (
                    "c4".to_string(),
                    "[Stored tool image unavailable: BlobStoreFailed]\na folder".to_string(),
                    0
                ),
            ]
        );
    }

    #[test]
    fn a_tool_image_never_read_back_is_unavailable_in_this_session_and_the_note_fits_the_limit() {
        // A stored image with nothing to load it from is upstream's other
        // note (`execution_memory.zig:1009-1011@481104fd`), and the note goes
        // first, the result cut to fit what is left of the limit
        // (`prependImageNotice`, `:1071-1076`; 64 KiB,
        // `tool_result_limits.zig:7`).
        let image = RecordedImage {
            id: 1,
            path: "shot.png".to_string(),
            media_type: "image/png".to_string(),
            sha256: crate::image::digest(crate::image::fixture::SHOT_PNG),
            bytes: crate::image::fixture::SHOT_PNG.len() as u64,
        };
        let note = "[Stored tool image is unavailable in this session.]\n";
        for output in ["an image".to_string(), "é".repeat(40 * 1024)] {
            let state = reduce(vec![
                started(),
                SessionEvent::UserMessage {
                    text: "look".to_string(),
                },
                SessionEvent::AssistantMessage {
                    text: String::new(),
                    tool_calls: vec![RecordedToolCall {
                        id: "c1".to_string(),
                        name: "read_file".to_string(),
                        input: serde_json::json!({"path": "shot.png"}),
                    }],
                    raw_content: Vec::new(),
                    responses_state: Vec::new(),
                    wire: None,
                    model: None,
                },
                SessionEvent::ToolResult {
                    call_id: "c1".to_string(),
                    tool: "read_file".to_string(),
                    ok: true,
                    output: output.clone(),
                    ending: None,
                    lines: None,
                    change: None,
                },
                SessionEvent::ToolImagesAttached {
                    call_id: "c1".to_string(),
                    images: vec![image.clone()],
                },
            ])
            .expect("reduced");
            let replay = state.history_messages(Wire::VercelGateway, "m");
            let results = results_of(&replay.messages);
            assert_eq!(results.len(), 1);
            let (_, sent, images) = &results[0];
            assert_eq!(*images, 0);
            assert!(sent.starts_with(note), "{:?}", &sent[..80.min(sent.len())]);
            let limit = 64 * 1024;
            let kept = &output[..output.floor_char_boundary(limit - note.len())];
            assert_eq!(sent, &format!("{note}{kept}"), "the note, then what fits");
            assert!(sent.len() <= limit);
        }
    }

    #[test]
    fn a_tool_results_image_is_saved_and_sent_again_with_its_result_after_a_resume() {
        // Upstream retains a result's tool images for later requests
        // (`retainToolImages`, `execution_memory.zig:672-688`).
        let root = tempfile::TempDir::new().expect("a root");
        let (store, mut recorder, id, workspace) = recorder_in(root.path());
        recorder.commit(SessionEvent::UserMessage {
            text: "look at the picture".to_string(),
        });
        recorder.commit(SessionEvent::AssistantMessage {
            text: String::new(),
            tool_calls: vec![RecordedToolCall {
                id: "c1".to_string(),
                name: "read_file".to_string(),
                input: serde_json::json!({"path": "shot.png"}),
            }],
            raw_content: Vec::new(),
            responses_state: Vec::new(),
            wire: None,
            model: None,
        });
        recorder.commit(SessionEvent::ToolResult {
            call_id: "c1".to_string(),
            tool: "read_file".to_string(),
            ok: true,
            output: "image attached".to_string(),
            ending: None,
            lines: None,
            change: None,
        });
        let image = crate::image::ToolImage {
            media_type: crate::image::MediaType::Png,
            data: Arc::from(crate::image::fixture::SHOT_PNG),
            path: "shot.png".to_string(),
        };
        recorder.attach_tool_images("c1", std::slice::from_ref(&image));
        recorder.commit(SessionEvent::TurnConcluded {
            outcome: TurnConclusion::Final {
                finish_reason: "stop".to_string(),
                steps: 2,
            },
        });
        assert_eq!(recorder.failure(), None);
        let carried = |messages: &[Message]| -> Vec<crate::image::ToolImage> {
            messages
                .iter()
                .flat_map(|message| message.content.iter())
                .flat_map(|part| match part {
                    crate::gateway::protocol::ContentPart::ToolResult { images, .. } => {
                        images.clone()
                    }
                    _ => Vec::new(),
                })
                .collect()
        };
        let live = recorder
            .state()
            .history_messages(Wire::VercelGateway, &recorder.state().model);
        assert_eq!(carried(&live.messages), std::slice::from_ref(&image));
        let log = std::fs::read_to_string(store.session_dir(&id).join(EVENTS_FILE)).expect("log");
        assert!(log.contains("\"kind\":\"tool_images_attached\""), "{log}");
        assert!(
            !log.contains(crate::image::fixture::SHOT_PNG_BASE64),
            "{log}"
        );
        drop(recorder);
        let resumed = store
            .resume(&Selector::Id(id.clone()), &workspace)
            .expect("resumed");
        let replay = resumed
            .session
            .state()
            .history_messages(Wire::AnthropicMessages, &resumed.session.state().model);
        assert_eq!(carried(&replay.messages), [image]);
    }

    #[test]
    fn a_tools_images_belong_right_behind_the_result_that_succeeded() {
        let record = RecordedImage {
            id: 1,
            path: "shot.png".to_string(),
            media_type: "image/png".to_string(),
            sha256: crate::image::digest(crate::image::fixture::SHOT_PNG),
            bytes: crate::image::fixture::SHOT_PNG.len() as u64,
        };
        let images = |call_id: &str| SessionEvent::ToolImagesAttached {
            call_id: call_id.to_string(),
            images: vec![record.clone()],
        };
        let result = |ok: bool| SessionEvent::ToolResult {
            call_id: "c1".to_string(),
            tool: "read_file".to_string(),
            ok,
            output: "x".to_string(),
            ending: None,
            lines: None,
            change: None,
        };
        let opened = |extra: Vec<SessionEvent>| {
            let mut events = vec![
                started(),
                SessionEvent::UserMessage {
                    text: "look".to_string(),
                },
            ];
            events.extend(extra);
            reduce(events)
        };
        let state = opened(vec![result(true), images("c1")]).expect("reduced");
        assert!(matches!(
            &state.turns[0].steps[0],
            TurnStep::ToolResult { images, .. } if images.len() == 1
        ));
        assert!(opened(vec![images("c1")]).is_err());
        assert!(opened(vec![result(false), images("c1")]).is_err());
        assert!(opened(vec![result(true), images("c2")]).is_err());
        assert!(opened(vec![result(true), images("c1"), images("c1")]).is_err());
    }

    #[test]
    fn a_prompt_images_copy_the_resume_cannot_stat_refuses_it_with_io_and_one_it_cannot_open_does_not(
    ) {
        // Upstream's blob check opens the session's blob folder for reading --
        // without following a link -- and `stat`s the blob in it: any failure
        // but `NotFound` is `Io` (`blobExists`, `notFoundOr`,
        // `session.zig:1666-1681@481104fd`; `openDir`, `storage.zig:135-143`;
        // `translate`), which `imageBlobFailed` hands up unchanged
        // (`session_adapter.zig:2881-2893`): the session does not open, and
        // the launch and `ask` name the error, `Io`
        // (`formatUnexpectedError`, `app_entry_runtime.zig:537-539`). A folder
        // it can search but not read is refused too, and so is a link. A blob
        // it can `stat` but not open is the request's business. Root opens
        // anything, so this is asked of everyone else.
        if rustix::process::geteuid().as_raw() == 0 {
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path, bits: u32| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(bits)).expect("chmod")
        };
        let root = tempfile::TempDir::new().expect("a root");
        let (store, mut recorder, id, workspace) = recorder_in(root.path());
        recorder.commit(SessionEvent::UserMessage {
            text: "[Image #1] look".to_string(),
        });
        recorder.attach_images(&[shot(1)]);
        drop(recorder);
        let dir = store.session_dir(&id);
        let folder = dir.join(IMAGES_DIR);
        let before = every_file(&dir);
        let cannot_read = format!(
            "session `{id}` cannot be opened: xfx cannot read the images in its `images` folder"
        );
        for bits in [0o000, 0o100, 0o400] {
            mode(&folder, bits);
            let refused = store.resume(&Selector::Id(id.clone()), &workspace);
            mode(&folder, 0o700);
            match refused {
                Err(err) => assert_eq!(err.to_string(), cannot_read, "{bits:o}"),
                Ok(_) => panic!("{bits:o}: a copy the resume cannot stat let it go on"),
            }
            assert_eq!(
                every_file(&dir),
                before,
                "{bits:o}: the refused resume changed the session"
            );
        }
        let moved = dir.join("moved");
        std::fs::rename(&folder, &moved).expect("move");
        std::os::unix::fs::symlink(&moved, &folder).expect("link");
        let refused = store.resume(&Selector::Id(id.clone()), &workspace);
        std::fs::remove_file(&folder).expect("unlink");
        std::fs::rename(&moved, &folder).expect("move back");
        match refused {
            Err(err) => assert_eq!(err.to_string(), cannot_read, "a linked folder"),
            Ok(_) => panic!("a linked folder let it go on"),
        }
        let copy = folder.join(shot(1).snapshot_name());
        mode(&copy, 0o000);
        let resumed = store.resume(&Selector::Id(id.clone()), &workspace);
        mode(&copy, 0o600);
        resumed.expect("a copy the resume can stat is the request's to read");
    }

    #[test]
    fn images_belong_right_behind_the_message_that_names_them() {
        let record = |id: u32| RecordedImage {
            id,
            path: "/w/shot.png".to_string(),
            media_type: "image/png".to_string(),
            sha256: crate::image::digest(crate::image::fixture::SHOT_PNG),
            bytes: crate::image::fixture::SHOT_PNG.len() as u64,
        };
        let opened = |extra: Vec<SessionEvent>| {
            let mut events = vec![
                started(),
                SessionEvent::UserMessage {
                    text: "[Image #1]".to_string(),
                },
            ];
            events.extend(extra);
            reduce(events)
        };
        let state = opened(vec![SessionEvent::ImagesAttached {
            images: vec![record(1)],
        }])
        .expect("reduced");
        assert_eq!(state.turns[0].images.len(), 1);
        assert_eq!(state.turns[0].images[0].snapshot, Snapshot::Unread);
        // Before any message, twice, or after a step: not the order a turn
        // writes them in.
        assert!(reduce(vec![
            started(),
            SessionEvent::ImagesAttached {
                images: vec![record(1)]
            }
        ])
        .is_err());
        assert!(opened(vec![
            SessionEvent::ImagesAttached {
                images: vec![record(1)]
            },
            SessionEvent::ImagesAttached {
                images: vec![record(2)]
            },
        ])
        .is_err());
        assert!(opened(vec![
            SessionEvent::AssistantMessage {
                text: "hi".to_string(),
                tool_calls: Vec::new(),
                raw_content: Vec::new(),
                responses_state: Vec::new(),
                wire: None,
                model: None,
            },
            SessionEvent::ImagesAttached {
                images: vec![record(1)]
            },
        ])
        .is_err());
        // A type, a digest or a size xfx would not have written.
        let mut bmp = record(1);
        bmp.media_type = "image/bmp".to_string();
        let mut short = record(1);
        short.sha256 = "abc".to_string();
        let mut huge = record(1);
        huge.bytes = crate::image::MAX_IMAGE_BYTES + 1;
        for bad in [bmp, short, huge] {
            assert!(opened(vec![SessionEvent::ImagesAttached { images: vec![bad] }]).is_err());
        }
    }

    #[test]
    fn a_workspace_key_ignores_trailing_separators() {
        assert_eq!(workspace_key(Path::new("/w/x/")), "/w/x");
        assert_eq!(workspace_key(Path::new("/w/x")), "/w/x");
        assert_eq!(workspace_key(Path::new("/")), "/");
    }

    #[test]
    fn a_list_limit_is_bounded_and_zero_means_the_default() {
        let filter = ListFilter::new(ListScope::AllWorkspaces);
        assert_eq!(filter.limit, DEFAULT_LIST_LIMIT);
        assert_eq!(filter.clone().with_limit(0).limit, DEFAULT_LIST_LIMIT);
        assert_eq!(filter.clone().with_limit(5).limit, 5);
        assert_eq!(filter.with_limit(100_000).limit, MAX_LIST_LIMIT);
    }

    #[test]
    fn a_selector_parses_the_last_keyword_and_nothing_unsafe() {
        assert_eq!(Selector::parse("last").unwrap(), Selector::Last);
        assert_eq!(
            Selector::parse("abc").unwrap(),
            Selector::Id(SessionId::parse("abc").unwrap())
        );
        assert!(Selector::parse("../escape").is_err());
        assert!(Selector::parse("").is_err());
    }

    #[test]
    fn a_generated_id_is_safe_and_sorts_by_time() {
        let id = SessionId::generate();
        SessionId::parse(id.as_str()).expect("a generated id is a safe id");
        assert!(id.as_str().len() > 13, "{id}");
    }

    #[test]
    fn a_manifest_disagreeing_with_its_log_is_refused_field_by_field() {
        let state = reduce(vec![
            started(),
            SessionEvent::UserMessage {
                text: "u".to_string(),
            },
        ])
        .expect("reduces");
        let good = SessionManifest::from_state(&state, 100, "0".repeat(64), &"a".repeat(32));
        assert!(good.agrees_with(&state).is_ok());

        for mutate in [
            |m: &mut SessionManifest| m.history_turns = 9,
            |m: &mut SessionManifest| m.model = "other".to_string(),
            |m: &mut SessionManifest| m.workspace_root = "/elsewhere".to_string(),
            |m: &mut SessionManifest| m.total_input_tokens = 5,
            |m: &mut SessionManifest| m.last_event_seq = 7,
            |m: &mut SessionManifest| m.updated_at_ms = 0,
            |m: &mut SessionManifest| m.permission_grants = 3,
        ] {
            let mut manifest = good.clone();
            mutate(&mut manifest);
            assert!(manifest.agrees_with(&state).is_err());
        }
    }

    #[test]
    fn a_manifest_validates_its_own_bounds_before_it_is_believed() {
        let state = reduce(vec![started()]).expect("reduces");
        let id = SessionId::parse("s1").expect("id");
        let good = SessionManifest::from_state(&state, 100, "0".repeat(64), &"a".repeat(32));
        assert!(good.validate(&id).is_ok());

        for mutate in [
            |m: &mut SessionManifest| m.schema_version = 2,
            |m: &mut SessionManifest| m.storage_format = "other".to_string(),
            |m: &mut SessionManifest| m.id = "elsewhere".to_string(),
            |m: &mut SessionManifest| m.event_log_bytes = 0,
            |m: &mut SessionManifest| m.event_log_sha256 = "NOTHEX".to_string(),
            |m: &mut SessionManifest| m.permission_mode = "sideways".to_string(),
        ] {
            let mut manifest = good.clone();
            mutate(&mut manifest);
            assert!(manifest.validate(&id).is_err());
        }
    }

    #[test]
    fn a_log_keeps_the_last_count_of_a_provider_and_what_it_was_a_count_of() {
        let counted = |input_tokens, bytes| crate::session::CountedRequest {
            model: "m".to_string(),
            input_tokens,
            bytes,
            text_tokens: 10,
            images: Some("ab".repeat(32)),
        };
        let turn = |input_tokens, counted| {
            let usage = SessionEvent::UsageRecorded {
                input_tokens,
                output_tokens: None,
                turn_output_tokens: None,
                counted,
                call: None,
            };
            [user("asked"), answer("said"), usage, concluded()]
        };
        let known = |state: &DurableState| {
            let calibration = state.calibration.as_ref();
            (state.context_used, calibration.map(|kept| kept.exact))
        };
        let mut events = vec![started()];
        // What a build before 1.0 wrote for a provider that gave no count.
        events.extend(turn(Some(0), None));
        assert_eq!(
            known(&reduce(events.clone()).expect("reduces")),
            (None, None)
        );
        events.extend(turn(Some(90), Some(counted(90, 400))));
        // Neither a turn nobody counted nor a count of nought is a newer one.
        events.extend(turn(None, None));
        events.extend(turn(Some(0), None));
        let state = reduce(events.clone()).expect("reduces");
        assert_eq!(known(&state), (Some(90), Some(90)));
        let kept = state.calibration.expect("a count");
        assert_eq!(kept.request.images, Some([0xab; 32]));
        assert_eq!((kept.request.bytes, kept.compactions), (400, 0));
        // A compaction replaces what was counted. The meter waits for a turn,
        // as the live one does.
        let through = events.len() as u64;
        events.push(SessionEvent::ContextCheckpoint {
            covers_through_seq: through,
            compacted: compacted_first(),
        });
        let compacted = reduce(events.clone()).expect("reduces");
        assert_eq!(known(&compacted), (Some(90), None));
        events.extend(turn(Some(30), Some(counted(30, 100))));
        let after = reduce(events.clone()).expect("reduces");
        assert_eq!(known(&after), (Some(30), Some(30)));
        assert_eq!(after.calibration.expect("a count").compactions, 1);
        // What cannot have been one is none.
        for broken in [
            counted(0, 100),
            counted(30, 0),
            crate::session::CountedRequest {
                images: Some("\u{e9}".repeat(32)),
                ..counted(30, 100)
            },
        ] {
            let mut events = vec![started()];
            events.extend(turn(None, Some(broken)));
            assert_eq!(known(&reduce(events).expect("reduces")), (None, None));
        }
    }

    #[test]
    fn hex_renders_lowercase_fixed_width_bytes() {
        assert_eq!(hex(&[0x00, 0x0f, 0xff]), "000fff");
        assert!(is_digest(&hex(&Sha256::digest(b"x"))));
        assert!(!is_digest("abc"));
    }

    // --- the lock's grace period ------------------------------------------
    //
    // Driven through `acquire_with_grace`'s injected effects, so every case
    // here is a decision the machine made rather than a race it won: no lock,
    // no real clock, no second thread. The clock is a cell these tests move,
    // and how far it moves for a requested pause is the interesting variable --
    // a punctual sleep advances it by exactly what was asked, and a real one is
    // free not to.

    /// Runs the grace period against a scripted sequence of attempts on a
    /// punctual clock, and reports what it decided, every pause it asked for,
    /// and how many looks it took.
    #[cfg(unix)]
    fn grace(outcomes: Vec<AttemptOutcome>) -> (Result<(), AcquireFailure>, Vec<Duration>, usize) {
        grace_on_a_clock(outcomes, |pause| pause)
    }

    /// The same, with `advance` deciding how much time each requested pause
    /// really costs -- which is where an oversleep is expressed.
    #[cfg(unix)]
    fn grace_on_a_clock(
        outcomes: Vec<AttemptOutcome>,
        mut advance: impl FnMut(Duration) -> Duration,
    ) -> (Result<(), AcquireFailure>, Vec<Duration>, usize) {
        use std::cell::Cell;
        use std::rc::Rc;

        // Only the origin comes from the real clock; every reading after it is
        // arithmetic these tests did.
        let clock = Rc::new(Cell::new(Instant::now()));
        let reader = Rc::clone(&clock);
        let mut remaining = outcomes.into_iter();
        let mut attempts = 0usize;
        let mut slept = Vec::new();
        let result = acquire_with_grace(
            || {
                attempts += 1;
                remaining
                    .next()
                    .unwrap_or_else(|| panic!("the machine attempted more times than scripted"))
            },
            |pause| {
                slept.push(pause);
                clock.set(clock.get() + advance(pause));
            },
            move || reader.get(),
        );
        (result, slept, attempts)
    }

    #[cfg(unix)]
    fn would_block(times: usize) -> Vec<AttemptOutcome> {
        (0..times).map(|_| AttemptOutcome::WouldBlock).collect()
    }

    #[cfg(unix)]
    #[test]
    fn a_lock_that_frees_during_the_grace_is_acquired_after_the_documented_backoff() {
        let mut script = would_block(6);
        script.push(AttemptOutcome::Acquired);
        let (result, slept, attempts) = grace(script);

        assert!(result.is_ok(), "the lock came free inside the budget");
        assert_eq!(
            slept,
            [1, 2, 4, 8, 16, 32].map(Duration::from_millis),
            "the backoff doubles from `LOCK_FIRST_BACKOFF`"
        );
        assert_eq!(attempts, 7, "one attempt more than there were pauses");
    }

    #[cfg(unix)]
    #[test]
    fn a_lock_held_throughout_spends_the_budget_exactly_and_then_reports_busy() {
        let (result, slept, attempts) = grace(would_block(32));

        assert!(
            matches!(result, Err(AcquireFailure::HeldThroughGrace)),
            "a lock held for the whole budget is the caller's `Busy`"
        );
        assert_eq!(
            slept,
            [1, 2, 4, 8, 16, 32, 50, 50, 50, 37].map(Duration::from_millis),
            "the backoff caps at `LOCK_MAX_BACKOFF`, and the last pause is \
             clamped to what the budget had left"
        );
        assert_eq!(
            slept.iter().sum::<Duration>(),
            LOCK_RETRY_BUDGET,
            "on a punctual clock the pauses add up to the budget, and no further"
        );
        assert_eq!(
            attempts,
            slept.len() + 1,
            "every pause is followed by a look"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_pause_that_overshoots_the_deadline_ends_the_grace_instead_of_pausing_again() {
        // One 1ms pause that really costs twice the whole budget: a sleep that
        // overslept, or a thread that was descheduled through it.
        let (result, slept, attempts) =
            grace_on_a_clock(would_block(32), |_| LOCK_RETRY_BUDGET * 2);

        assert!(
            matches!(result, Err(AcquireFailure::HeldThroughGrace)),
            "past the deadline there is nothing left to wait with"
        );
        assert_eq!(
            slept,
            [Duration::from_millis(1)],
            "the machine must not issue pauses the deadline can no longer pay for"
        );
        assert_eq!(attempts, 2, "one look, one pause, one look that gives up");
    }

    #[cfg(unix)]
    #[test]
    fn a_free_lock_costs_no_wait_at_all() {
        let (result, slept, attempts) = grace(vec![AttemptOutcome::Acquired]);

        assert!(result.is_ok());
        assert!(slept.is_empty(), "an uncontended lock must not pause");
        assert_eq!(attempts, 1);
    }

    #[cfg(unix)]
    #[cfg(unix)]
    #[test]
    fn a_budget_of_nothing_is_one_attempt_and_no_pause() {
        let start = Instant::now();
        let mut attempts = 0;
        let mut slept = Vec::new();
        let result = acquire_within(
            Duration::ZERO,
            || {
                attempts += 1;
                AttemptOutcome::WouldBlock
            },
            |pause| slept.push(pause),
            || start,
        );
        assert!(matches!(result, Err(AcquireFailure::HeldThroughGrace)));
        assert_eq!(attempts, 1);
        assert!(slept.is_empty(), "{slept:?}");
    }

    #[test]
    fn an_error_that_is_not_contention_is_not_retried() {
        let (result, slept, attempts) = grace(vec![AttemptOutcome::Failed(io::Error::from(
            io::ErrorKind::PermissionDenied,
        ))]);

        match result {
            Err(AcquireFailure::Failed(err)) => {
                assert_eq!(err.kind(), io::ErrorKind::PermissionDenied)
            }
            _ => panic!("a failed attempt is the caller's io error, not a wait"),
        }
        assert!(slept.is_empty(), "waiting cannot fix a refused syscall");
        assert_eq!(attempts, 1);
    }

    // -- context checkpoints ------------------------------------------------

    fn user(text: &str) -> SessionEvent {
        SessionEvent::UserMessage {
            text: text.to_string(),
        }
    }

    fn answer(text: &str) -> SessionEvent {
        SessionEvent::AssistantMessage {
            text: text.to_string(),
            tool_calls: Vec::new(),
            raw_content: Vec::new(),
            responses_state: Vec::new(),
            wire: None,
            model: None,
        }
    }

    fn concluded() -> SessionEvent {
        SessionEvent::TurnConcluded {
            outcome: TurnConclusion::Final {
                finish_reason: "stop".to_string(),
                steps: 1,
            },
        }
    }

    fn compacted_first() -> super::super::checkpoint::Compacted {
        use super::super::checkpoint::{Compacted, CompactedTurn};
        Compacted {
            entries: Vec::new(),
            turns: vec![CompactedTurn {
                number: 1,
                users: vec!["one".to_string()],
                work: String::new(),
                final_reply: "ONE".to_string(),
                first_tool: 0,
                last_tool: 0,
                tools: Vec::new(),
            }],
            open: None,
            turn_count: 1,
            tool_count: 0,
        }
    }

    /// Two answered turns: frames 2-4 and 5-7.
    fn two_turns() -> Vec<SessionEvent> {
        vec![
            started(),
            user("one"),
            answer("ONE"),
            concluded(),
            user("two"),
            answer("TWO"),
            concluded(),
        ]
    }

    #[test]
    fn a_checkpoint_replaces_the_turns_it_covers_in_the_next_request_only() {
        let mut events = two_turns();
        events.push(SessionEvent::ContextCheckpoint {
            covers_through_seq: 4,
            compacted: compacted_first(),
        });
        let state = reduce(events).expect("a valid log");
        // The log keeps both turns -- a resumed screen shows them.
        assert_eq!(state.turns.len(), 2);
        assert_eq!(state.uncovered_turns().len(), 1);
        let checkpoint = state.checkpoint.as_ref().expect("in force");
        assert_eq!(checkpoint.covered_turns, 1);
        // The request: the compacted form, then the turn after it as it was.
        let messages = state
            .history_messages(Wire::VercelGateway, &state.model)
            .messages;
        assert_eq!(
            messages,
            vec![
                Message::user(super::super::checkpoint::render(&compacted_first())),
                Message::user("two"),
                Message::assistant(Some("TWO"), Vec::new()),
            ]
        );
    }

    #[test]
    fn a_checkpoint_written_inside_a_turn_covers_the_turns_before_it_and_the_turn_goes_on() {
        // What a compaction between a turn's steps writes
        // (`crate::tui::worker`'s `TurnCompactor`): the second turn's prompt
        // (frame 5), a checkpoint covering the first turn, then the rest of
        // the second turn.
        let mut events = two_turns();
        events.truncate(5);
        events.push(SessionEvent::ContextCheckpoint {
            covers_through_seq: 4,
            compacted: compacted_first(),
        });
        let open = reduce(events.clone()).expect("a checkpoint inside a turn");
        // The turn in progress goes on without the turns before it.
        assert_eq!(
            open.history_messages_before_open(Wire::VercelGateway, &open.model)
                .messages,
            vec![Message::user(super::super::checkpoint::render(
                &compacted_first()
            ))]
        );
        events.push(answer("TWO"));
        events.push(concluded());
        let state = reduce(events).expect("the turn's later frames are taken");
        assert_eq!(state.checkpoint.as_ref().map(|c| c.covered_turns), Some(1));
        // The frame before the checkpoint to the checkpoint, and only of the
        // turn it stopped: `frame` stamps them a millisecond apart.
        let compacted: Vec<_> = state.turns.iter().map(|t| t.timing.compacted_ms).collect();
        assert_eq!(compacted, [0, 1]);
        assert_eq!(
            state
                .history_messages(Wire::VercelGateway, &state.model)
                .messages,
            vec![
                Message::user(super::super::checkpoint::render(&compacted_first())),
                Message::user("two"),
                Message::assistant(Some("TWO"), Vec::new()),
            ]
        );
    }

    #[test]
    fn a_checkpoint_that_covers_part_of_a_turn_or_none_is_refused() {
        // Frame 3 is inside the first turn, whose conclusion is frame 4.
        let mut part = two_turns();
        part.push(SessionEvent::ContextCheckpoint {
            covers_through_seq: 3,
            compacted: compacted_first(),
        });
        assert_eq!(
            reduce(part).err().as_deref(),
            Some("a checkpoint covers part of a turn")
        );
        let mut none = two_turns();
        none.push(SessionEvent::ContextCheckpoint {
            covers_through_seq: 1,
            compacted: compacted_first(),
        });
        assert_eq!(
            reduce(none).err().as_deref(),
            Some("a checkpoint covers no turn")
        );
    }

    #[test]
    fn a_checkpoint_never_covers_frames_past_the_log_or_behind_the_one_in_force() {
        let mut ahead = two_turns();
        ahead.push(SessionEvent::ContextCheckpoint {
            covers_through_seq: 8,
            compacted: compacted_first(),
        });
        assert!(reduce(ahead).is_err(), "covered itself");
        let mut behind = two_turns();
        behind.push(SessionEvent::ContextCheckpoint {
            covers_through_seq: 7,
            compacted: compacted_first(),
        });
        behind.push(SessionEvent::ContextCheckpoint {
            covers_through_seq: 4,
            compacted: compacted_first(),
        });
        assert!(reduce(behind).is_err(), "went back");
    }

    #[test]
    fn a_checkpoint_inside_a_concluded_turn_leaves_its_message_and_later_steps() {
        // Upstream's coverage may fall at an exchange inside a turn
        // (`appendContextCompaction`, `session_log.zig:343-360`; `split`,
        // `window.zig:286-290`): the turn's first message stays, then its
        // steps from the first exchange the checkpoint does not cover.
        let call = |id: &str| SessionEvent::AssistantMessage {
            text: String::new(),
            tool_calls: vec![RecordedToolCall {
                id: id.to_string(),
                name: "read_file".to_string(),
                input: serde_json::json!({"path": "a.txt"}),
            }],
            raw_content: Vec::new(),
            responses_state: Vec::new(),
            wire: None,
            model: None,
        };
        // Frames: 2 the prompt; 3-4 and 5-6 two reads; 7 the reply; 8 done.
        let turn = vec![
            started(),
            user("read twice"),
            call("r1"),
            result("r1", "read_file", true, "FIRST-READ"),
            call("r2"),
            result("r2", "read_file", true, "SECOND-READ"),
            answer("READ"),
            concluded(),
        ];
        let mut events = turn.clone();
        events.push(SessionEvent::ContextCheckpoint {
            covers_through_seq: 4,
            compacted: compacted_first(),
        });
        let state = reduce(events).expect("a cut at an exchange");
        let checkpoint = state.checkpoint.as_ref().expect("in force");
        assert_eq!((checkpoint.covered_turns, checkpoint.covered_steps), (0, 2));
        let messages = state
            .history_messages(Wire::VercelGateway, &state.model)
            .messages;
        assert_eq!(messages.len(), 5, "{messages:#?}");
        assert_eq!(messages[1], Message::user("read twice"));
        assert!(
            !messages
                .iter()
                .any(|message| format!("{message:?}").contains("FIRST-READ")),
            "the covered read came back: {messages:#?}"
        );
        assert_eq!(messages[4], Message::assistant(Some("READ"), Vec::new()));
        // Not between a call and its result, nor at the reply.
        for inside in [3, 6] {
            let mut events = turn.clone();
            events.push(SessionEvent::ContextCheckpoint {
                covers_through_seq: inside,
                compacted: compacted_first(),
            });
            assert_eq!(
                reduce(events).err().as_deref(),
                Some("a checkpoint covers part of a turn"),
                "frame {inside}"
            );
        }
    }

    #[test]
    fn a_follow_up_a_build_before_the_field_wrote_is_xfxs_own_in_a_goals_turn_only() {
        let bare = || SessionEvent::Steered {
            text: crate::goal::CONTINUE.to_string(),
            source: SteerSource::User,
        };
        let goal = SessionEvent::GoalChanged {
            goal: Some(crate::goal::Goal {
                text: "write the report".to_string(),
                status: crate::goal::Status::Active,
            }),
        };
        let source = |mut events: Vec<SessionEvent>| {
            events.extend([user("write the report"), answer("Half."), bare()]);
            match reduce(events).expect("reduces").turns[0].steps.last() {
                Some(TurnStep::Steered { source, .. }) => *source,
                other => panic!("not a steer: {other:?}"),
            }
        };
        assert_eq!(source(vec![started(), goal]), SteerSource::Goal);
        assert_eq!(source(vec![started()]), SteerSource::User);
    }

    #[test]
    fn a_steer_goes_with_the_tool_step_after_it_and_a_cut_falls_before_it() {
        // `selectRecentContext`, `window.zig:219-224`: a steer whose
        // `after_tool_step_count` is one goes with step two, so the exchange
        // boundary is right after step one's result.
        let call = |id: &str| SessionEvent::AssistantMessage {
            text: String::new(),
            tool_calls: vec![RecordedToolCall {
                id: id.to_string(),
                name: "read_file".to_string(),
                input: serde_json::json!({"path": "a.txt"}),
            }],
            raw_content: Vec::new(),
            responses_state: Vec::new(),
            wire: None,
            model: None,
        };
        let steered = |text: &str| SessionEvent::Steered {
            text: text.to_string(),
            source: Default::default(),
        };
        // Frames: 2 the prompt; 3-4 a read; 5 a steer; 6-7 a read; 8 a steer
        // after the last; 9 the reply; 10 done.
        let turn = vec![
            started(),
            user("read twice"),
            call("r1"),
            result("r1", "read_file", true, "FIRST-READ"),
            steered("also the second"),
            call("r2"),
            result("r2", "read_file", true, "SECOND-READ"),
            steered("and sum up"),
            answer("READ"),
            concluded(),
        ];
        let state = reduce(turn.clone()).expect("a valid log");
        let read = &state.turns[0];
        assert_eq!(read.exchange_starts(), [0, 2]);
        // The cut before the steer, and -- written when a steer went with the
        // step before it -- the one after it: both read.
        for (covers, steps) in [(4, 2), (5, 3)] {
            let mut events = turn.clone();
            events.push(SessionEvent::ContextCheckpoint {
                covers_through_seq: covers,
                compacted: compacted_first(),
            });
            let state = reduce(events).expect("a cut at an exchange");
            let checkpoint = state.checkpoint.as_ref().expect("in force");
            assert_eq!(checkpoint.covered_steps, steps, "frame {covers}");
        }
        // Not between the second read and the reply: the steer after the
        // last step goes with it.
        let mut events = turn.clone();
        events.push(SessionEvent::ContextCheckpoint {
            covers_through_seq: 7,
            compacted: compacted_first(),
        });
        assert_eq!(
            reduce(events).err().as_deref(),
            Some("a checkpoint covers part of a turn")
        );
    }

    #[test]
    fn a_compacted_turns_images_go_with_it_and_a_cut_turns_stay_with_its_message() {
        // Upstream sends a compacted turn as text (`turnsFrom` takes the
        // message's text, `compactor.zig:266`), and a turn cut inside of keeps
        // its first message whole, images and all (`contextHistoryRange`,
        // `history_range.zig:36`).
        use crate::gateway::protocol::ContentPart;
        let image = |id: u32| TurnImage {
            recorded: RecordedImage {
                id,
                path: format!("shot{id}.png"),
                media_type: "image/png".to_string(),
                sha256: "0".repeat(64),
                bytes: 3,
            },
            snapshot: Snapshot::Loaded {
                bytes: std::sync::Arc::from(&b"png"[..]),
                path: Some(std::sync::Arc::from(std::path::Path::new(&format!(
                    "shot{id}.png"
                )))),
            },
        };
        let step = |calls: bool, text: &str| TurnStep::Assistant {
            text: text.to_string(),
            tool_calls: if calls {
                vec![RecordedToolCall {
                    id: "c1".to_string(),
                    name: "read_file".to_string(),
                    input: serde_json::json!({"path": "a"}),
                }]
            } else {
                Vec::new()
            },
            raw_content: Vec::new(),
            responses_state: Vec::new(),
            wire: None,
            model: None,
        };
        let turn = |user: &str, id: u32, seq: u64| HistoryTurn {
            user: user.to_string(),
            images: vec![image(id)],
            goal: false,
            steps: vec![
                step(true, ""),
                TurnStep::ToolResult {
                    call_id: "c1".to_string(),
                    tool: "read_file".to_string(),
                    ok: true,
                    output: "x".to_string(),
                    images: Vec::new(),
                    ending: None,
                    lines: None,
                    change: None,
                },
                step(false, "done"),
            ],
            outcome: Some(TurnConclusion::Final {
                finish_reason: "stop".to_string(),
                steps: 2,
            }),
            timing: TurnTiming::default(),
            seqs: TurnSeqs {
                opened: seq,
                last: seq + 4,
                steps: vec![seq + 1, seq + 2, seq + 3],
                ..TurnSeqs::default()
            },
        };
        let mut state = DurableState::empty_for_tests();
        state.turns = vec![
            turn("[Image #1] first", 1, 2),
            turn("[Image #2] second", 2, 7),
        ];
        // The first turn whole, and the second cut at its reply's step --
        // as a cut at an exchange of a longer turn would leave it.
        state.checkpoint = Some(Checkpoint {
            covers_through_seq: 9,
            covered_turns: 1,
            covered_steps: 2,
            compacted: compacted_first(),
            count: 1,
        });
        let messages = state
            .history_messages(Wire::VercelGateway, &state.model)
            .messages;
        let images: Vec<usize> = messages
            .iter()
            .map(|message| {
                message
                    .content
                    .iter()
                    .filter(|part| matches!(part, ContentPart::Image { .. }))
                    .count()
            })
            .collect();
        assert_eq!(images, [0, 1, 0], "{messages:#?}");
        assert_eq!(messages[1].text(), "[Image #2] second");
    }

    #[test]
    fn an_older_log_replays_as_it_did_and_a_part_in_progress_is_omitted_when_absent() {
        // The frame a whole-turn checkpoint writes has no `open`: written
        // and read back exactly as before the field existed.
        let mut events = two_turns();
        events.push(SessionEvent::ContextCheckpoint {
            covers_through_seq: 4,
            compacted: compacted_first(),
        });
        let line = serde_json::to_string(events.last().expect("the checkpoint")).unwrap();
        assert!(!line.contains("\"open\""), "{line}");
        let older = r#"{"kind":"context_checkpoint","covers_through_seq":4,"compacted":{"turns":[],"turn_count":1,"tool_count":0}}"#;
        let read: SessionEvent = serde_json::from_str(older).expect("an older frame");
        assert!(matches!(
            read,
            SessionEvent::ContextCheckpoint { ref compacted, .. } if compacted.open.is_none()
        ));
    }

    #[test]
    fn a_checkpoint_over_a_running_turns_reply_is_refused() {
        // A running turn may be covered through its last exchange, and goes
        // on; never through a reply, which would have ended it -- a request
        // would carry a step the compacted form never held.
        let events = vec![
            started(),
            user("one"),
            answer("ONE"),
            SessionEvent::ContextCheckpoint {
                covers_through_seq: 3,
                compacted: compacted_first(),
            },
            answer("late"),
        ];
        assert_eq!(
            reduce(events).err().as_deref(),
            Some("a checkpoint covers part of a turn")
        );
    }

    #[test]
    fn the_latest_checkpoint_is_the_one_in_force() {
        let mut events = two_turns();
        events.push(SessionEvent::ContextCheckpoint {
            covers_through_seq: 4,
            compacted: compacted_first(),
        });
        let mut both = compacted_first();
        both.turns.push(super::super::checkpoint::CompactedTurn {
            number: 2,
            users: vec!["two".to_string()],
            work: String::new(),
            final_reply: "TWO".to_string(),
            first_tool: 0,
            last_tool: 0,
            tools: Vec::new(),
        });
        both.turn_count = 2;
        events.push(SessionEvent::ContextCheckpoint {
            covers_through_seq: 7,
            compacted: both.clone(),
        });
        events.push(user("three"));
        let state = reduce(events).expect("a valid log");
        assert_eq!(state.checkpoint.as_ref().map(|c| c.covered_turns), Some(2));
        let messages = state
            .history_messages(Wire::VercelGateway, &state.model)
            .messages;
        assert_eq!(
            messages[0],
            Message::user(super::super::checkpoint::render(&both))
        );
        assert_eq!(messages[1], Message::user("three"));
        assert_eq!(messages.len(), 2);
    }

    #[test]
    fn a_checkpoint_frame_round_trips_under_its_kind() {
        let event = SessionEvent::ContextCheckpoint {
            covers_through_seq: 4,
            compacted: compacted_first(),
        };
        assert_eq!(event.kind(), "context_checkpoint");
        let line = frame(8, event.clone()).encode().expect("encodes");
        assert!(line.contains("\"kind\":\"context_checkpoint\""), "{line}");
        assert!(line.contains("\"covers_through_seq\":4"), "{line}");
        assert_eq!(
            EventEnvelope::decode(line.trim_end())
                .expect("decodes")
                .event,
            event
        );
    }
}

/// A conversation carried across a provider switch, as each wire is sent it.
#[cfg(test)]
mod carry_tests;

/// A new session that starts from an earlier prompt of another (`/fork`).
mod fork;
pub use fork::ForkAt;

/// The folder a session works in, and what opening it from another one does.
mod folder;

/// A turn its process left, and the question it may have been left at.
pub(crate) mod left;
