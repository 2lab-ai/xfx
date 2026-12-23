//! What a session records, and the exact bytes one record occupies.
//!
//! A session is an append-only log of typed events, one JSON object per line.
//! Nothing in this module touches the filesystem: a frame can be encoded,
//! decoded, and validated by a test that never opens a file, and the on-disk
//! format is therefore a thing that can be argued about in isolation.
//!
//! Three properties are structural rather than conventional:
//!
//! - **Every frame carries its own position.** Schema version, log generation,
//!   sequence number, event id, and timestamp travel with the payload, so a
//!   reader can prove a log is contiguous without consulting anything else
//!   (`vercel-labs/fx@580a0c5d src/core/session/session_event.zig:169-202`).
//! - **Encoding is deterministic.** Field order is declaration order and the
//!   line ends in exactly one newline, so the same event always produces the
//!   same bytes and a digest over the log means something.
//! - **The payload is typed, and it never carries xfx's own Gateway
//!   credential.** There is no free-form "state blob" event and no field for the
//!   token xfx authenticated with; what can be written is exactly the list in
//!   [`SessionEvent`]. That is a promise about *xfx's* secret and not about the
//!   reader's: [`SessionEvent::ToolResult`] stores a file's contents or a
//!   command's output verbatim, as owner-only plaintext, so a secret the model
//!   was asked to read is on disk until the session is deleted, and `--no-save`
//!   is the only way to record nothing at all.

use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// The event frame schema this build writes and is willing to read.
///
/// A frame that names any other version is refused rather than guessed at: an
/// older xfx must not half-read a newer log and report the prefix as the whole
/// conversation.
///
/// **A new variant does not bump this, and the asymmetry is deliberate.**
/// [`EventEnvelope::validate`] compares versions for equality, so bumping would
/// make every log written before the bump unreadable by the new binary -- a
/// total break, to avoid a partial one. Adding [`SessionEvent::ToolFeedback`]
/// under version 1 instead means a new binary reads every old log, while an
/// older binary reading a log that contains a `tool_feedback` frame refuses that
/// frame as an unknown variant. Preview and stable mix forward, not backward,
/// across a session whose approvals were amended.
pub const EVENT_SCHEMA_VERSION: u32 = 1;

/// The most bytes one encoded frame may occupy.
///
/// A tool result is already capped at 256 KiB by the registry, so this is a
/// backstop against a pathological payload rather than the working bound.
pub const MAX_EVENT_FRAME_BYTES: usize = 1024 * 1024;

/// One model tool call, as it was actually requested.
///
/// The arguments are kept verbatim so a resumed conversation shows the model
/// what it asked for rather than xfx's paraphrase of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordedToolCall {
    pub id: String,
    pub name: String,
    pub input: Value,
}

/// How one tool call ended for the person watching it, as its row said.
///
/// The screen's half of a result, kept so a resumed session's row says what
/// the live one did (`Exited 3`, `Denied file`) rather than only the model's
/// half, `ok` -- which is what upstream's replay reads its outcome from
/// (`writeCompletedToolResult`, `vercel-labs/fx@c1db9191
/// src/core/app/app_session_runtime.zig:4954-5080`: the command's recorded
/// process presentation, the denial in the result). Nothing reads it back for
/// the model. A kind a later build adds reads here as [`Self::Other`], which
/// replays as the plain row, rather than refusing the log it is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolEnding {
    /// A file change that would have left the file as it was.
    Unchanged,
    /// A permission decision refused it.
    Denied,
    /// A command ran to its end with this status.
    Exited { code: i32 },
    /// A command a signal stopped.
    Signalled { signal: i32 },
    /// A command that was still running when the call came back.
    Running,
    /// A command stopped for running past its deadline.
    TimedOut,
    /// Stopped because the turn was.
    Cancelled,
    /// A kind this build does not know.
    #[serde(other)]
    Other,
}

/// How many lines a file change added and removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineCounts {
    pub added: u64,
    pub removed: u64,
}

/// The change a call made to a file, as the review of it showed it: the
/// window of the file it touched, both sides escaped and bounded
/// (`crate::permission::ApprovalDiff`, 64 KiB a side), and where that window
/// sits.
///
/// Kept so a resumed session's full transcript shows the diff a live one
/// did, where upstream persists its file presentation beside the result
/// (`writeCommittedFilePresentation`, `vercel-labs/fx@c1db9191
/// src/core/app/app_session_runtime.zig:4954`). Never read back for the
/// model, which was told the result's output and nothing else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedChange {
    pub before: String,
    pub after: String,
    /// The file's line number, one-based, of both sides' first line.
    pub first_line: u64,
    /// How many unchanged lines of the file follow both sides' last.
    pub lines_below: u64,
}

/// One image a user message carried, as the log remembers it: which one, where
/// it came from, and how to know its saved copy when it is read back.
///
/// **References, never bytes.** The bytes are in a file of the session's own
/// -- `images/` + [`crate::image::snapshot_name`] of `id` and `sha256` -- which
/// a frame of at most [`MAX_EVENT_FRAME_BYTES`] could not hold, and the name of
/// that file is **derived** from these fields rather than written in them, so a
/// log cannot point a resume at any other file. Upstream records the same
/// facts on its user event (`images: [{id, path, media_type, snapshot_path,
/// snapshot_sha256}]`, `vercel-labs/fx@c1db9191
/// src/core/session/session_store.zig:102-118`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedImage {
    /// The number the prompt's `[Image #N]` names it by.
    pub id: u32,
    /// The file it was read from, or the name of its saved copy for one that
    /// came off the clipboard.
    pub path: String,
    /// Its MIME type, one of [`crate::image::MediaType`]'s.
    pub media_type: String,
    /// The SHA-256 of its bytes, lowercase hex.
    pub sha256: String,
    /// How many bytes it is.
    pub bytes: u64,
}

/// How a turn ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TurnConclusion {
    /// The turn reached a terminal completion.
    Final { finish_reason: String, steps: u32 },
    /// The turn stopped before it finished: cancelled, out of budget, or
    /// refused. `reason` is the same sentence the user was shown.
    Interrupted {
        reason: String,
        /// Whether the turn was stopped or failed, as upstream records it
        /// beside every interruption ([`TerminalReason`]). Absent from a log
        /// written before the field, whose turn is then told by `reason`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        terminal_reason: Option<TerminalReason>,
        /// Whose stop it was, written only when it was not the turn's own,
        /// as upstream writes its field (`ConversationInterruption.jsonStringify`,
        /// `session_event.zig:138-160`) -- so a log from before the field
        /// reads, and replays, as it always did.
        #[serde(default, skip_serializing_if = "CancellationOrigin::is_turn")]
        cancellation_origin: CancellationOrigin,
    },
}

/// How an interrupted turn ended: stopped, or failed -- upstream's
/// `InterruptedTerminalReason` (`vercel-labs/fx@c1db9191
/// src/core/shared/types.zig:2296-2299`). Upstream writes it on every
/// interruption -- `failed` from `persistFailedPartialTurnOnce`
/// (`runtime/interruption.zig:254`), `cancelled` by default -- as the event's
/// `reason` (`session_event.zig:101`, written `:537`, read back
/// `session_log.zig:2621`), and its replay chooses the turn's line by it
/// alone (`app_session_runtime.zig:4796-4803`, `interruptedTurnNotice`
/// `session.zig:45-50`). A name it does not know is refused, as upstream's
/// reader refuses one (`session_codec.zig:820-821`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalReason {
    /// Stopped: a Ctrl-C, a `/stop`, a compaction's cancel.
    Cancelled,
    /// Ended by anything else: the provider, a budget, a refusal.
    Failed,
}

/// Which stop interrupted a turn: its own, or that of the automatic compaction
/// that ran before its request could be sent -- upstream's `CancellationOrigin`
/// (`vercel-labs/fx@c1db9191 src/core/shared/types.zig:2301-2304`), written by
/// `persistCompactionInterruptedTurnOnce` (`runtime/interruption.zig:51-77`)
/// and read by the replay (`app_session_runtime.zig:4796-4800`), which shows a
/// turn the compaction stopped without the turn's cancellation line. As
/// upstream's reader does (`session_event.zig:121-125`), a name it does not
/// know is refused rather than guessed at.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CancellationOrigin {
    /// The turn's own stop: a Ctrl-C, a `/stop`, a failure.
    #[default]
    Turn,
    /// The stop of the automatic compaction the turn was waiting on.
    Compaction,
}

impl CancellationOrigin {
    /// For `skip_serializing_if`: the turn's own stop is the one not written.
    fn is_turn(&self) -> bool {
        *self == Self::Turn
    }
}

/// Why a turn its process left did not finish: what its conclusion says when
/// the next open writes one for it.
const LEFT: &str = "xfx stopped before this turn finished";

impl TurnConclusion {
    /// How a turn its process left ended: it was killed, it crashed, or its
    /// window went, so the turn wrote no conclusion of its own
    /// ([`super::store::left`]). Told by its sentence, which only xfx writes
    /// here, so an older build reads it as the failure it is.
    pub fn left() -> Self {
        Self::Interrupted {
            reason: LEFT.to_string(),
            terminal_reason: Some(TerminalReason::Failed),
            cancellation_origin: CancellationOrigin::Turn,
        }
    }

    pub fn is_left(&self) -> bool {
        matches!(self, Self::Interrupted { reason, .. } if reason == LEFT)
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Final { .. } => "final",
            Self::Interrupted { .. } => "interrupted",
        }
    }
}

/// A request as xfx measured it before it went, and the provider's count of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CountedRequest {
    pub model: String,
    pub input_tokens: u64,
    pub bytes: u64,
    pub text_tokens: u64,
    /// The digest of its images, in order; absent when it carried none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<String>,
}

/// One request to a model, once it settled: what the full transcript's line for
/// it says (`ModelCallRecord`, `src/core/shared/types.zig`, `vercel-labs/fx`
/// v0.0.21).
///
/// Never sent to a model. Every word in it but the numbers is a provider's or
/// a settings file's, so whoever shows it makes it safe to show.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCall {
    /// When it settled, in Unix milliseconds.
    pub at_ms: i64,
    pub elapsed_ms: u64,
    /// The label of the provider it went to. Not written: the log says which
    /// one the session was on when the call was made, and a reader puts it
    /// back from there.
    #[serde(skip)]
    pub provider: String,
    /// The model the request named.
    pub model: String,
    /// Whether it asked for a compaction's notes rather than for the turn's
    /// next step.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub notes: bool,
    /// Whose servers the Gateway says answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub served_by: Option<String>,
    /// The Gateway's id for the answer, when it sent one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    /// Whether any text of it was shown, which its line then stands under.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub showed_text: bool,
    pub end: CallEnd,
}

/// How a [`ModelCall`] ended.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CallEnd {
    Answered {
        /// The provider's reason for stopping, as it is named elsewhere in
        /// the log.
        finish: String,
        /// Which send of the request it was, when an earlier one had failed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_try: Option<u32>,
    },
    Failed {
        /// What kind of failure, as upstream names it: `rate_limited`.
        failure: String,
        /// The provider's own words, on one line.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        /// How long the server asked to wait.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_after_s: Option<u64>,
        /// The send that came after it, when xfx made one on its own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resent: Option<Resent>,
    },
    /// Cut off by the person watching: a stop, or a steer.
    #[default]
    Stopped,
    /// A kind this build does not know.
    #[serde(other)]
    Other,
}

/// The send that followed a failed call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resent {
    /// Counted from 1, the first send.
    pub on_try: u32,
    /// What the row that waited for it called the failure: `Gateway error`.
    pub cause: String,
}

/// Where a fork came from ([`SessionEvent::SessionStarted`]'s `forked_from`):
/// upstream's `ForkOrigin { id, seq }` (`vercel-labs/fx@481104fd
/// src/core/session_manager/schema.zig:113`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkOrigin {
    /// The session the fork was made from.
    pub id: String,
    /// The last frame of that session's log the fork holds: the one that
    /// ended the turn before the prompt it was made at.
    pub seq: u64,
}

/// Who gave a session the title a [`SessionEvent::SessionRenamed`] records.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TitleSource {
    /// The user, with `/rename`. Not written: a rename frame without a
    /// source is the user's, as every one written before this field was.
    #[default]
    User,
    /// A model, asked for one from the session's first prompt
    /// (`crate::tui::titles`).
    Generated,
}

impl TitleSource {
    /// For `skip_serializing_if`: the user's is the frame `/rename` always
    /// wrote, byte for byte.
    pub fn is_user(&self) -> bool {
        *self == Self::User
    }
}

/// Whose words a [`SessionEvent::Steered`] holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteerSource {
    /// The person's, sent into the running turn. Not written, so their frame
    /// is the one every earlier build wrote.
    #[default]
    User,
    /// xfx's, going on with a goal (`crate::goal::CONTINUE`): sent to the
    /// model as the person's are, and shown to nobody as theirs. A field
    /// rather than the text itself, which a person can type too.
    Goal,
}

impl SteerSource {
    pub fn is_user(&self) -> bool {
        *self == Self::User
    }
}

/// Everything a session is allowed to remember.
///
/// The set is closed, and has no field for xfx's own Gateway credential, no
/// endpoint, and no environment capture. A session records what was asked, what
/// was done, and what it cost -- never what xfx authenticated with. What a tool
/// returned is recorded too, in [`SessionEvent::ToolResult`], so the reader's
/// own secrets can be in the log even though xfx's never are.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionEvent {
    /// The first event of every log. Establishes identity and both workspace
    /// roots (`session_event.zig:36-53`).
    ///
    /// `provider` is the provider the session was opened under -- what
    /// upstream's `session_started` carries in its preferences beside the model
    /// (`DurableSessionPreferences.provider`, `session_codec.zig:17-23`,
    /// written by `writePreferences`, `session_event.zig:1979-1995`) and what
    /// a resume judges a restored Fast binding by
    /// (`restoredFastModeModelBound`, `app_session_runtime.zig:6318-6328`).
    /// Its label (`gateway`, `llmux`), kept as written so a label a later
    /// binary writes does not make the log unreadable. Absent from logs
    /// written before it was recorded, and an older binary ignores it.
    ///
    /// `forked_from` is written on a fork's first frame alone
    /// ([`SessionStore::fork`](super::store::SessionStore::fork)): the session
    /// it was made from, and the last frame of that session's log it holds --
    /// upstream's `session_created.forked_from` (`vercel-labs/fx@481104fd
    /// src/core/session_manager/schema.zig:113`, `:136`), which D58 calls the
    /// format the feature needed and did not add. A field and not a variant
    /// for the reason `provider` is one: an older binary reads past it and
    /// resumes a fork as a plain session, where a new variant would make it
    /// refuse the whole log; and every frame that is not a fork's encodes to
    /// exactly the bytes it always did.
    SessionStarted {
        id: String,
        origin_workspace_root: String,
        workspace_root: String,
        model: String,
        permission_mode: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        forked_from: Option<ForkOrigin>,
    },
    /// The session was deliberately moved to a different workspace
    /// (`session_event.zig:67-76`).
    WorkspaceRebound {
        previous_workspace_root: String,
        workspace_root: String,
    },
    /// A preference changed for later turns. Absent fields are unchanged.
    ///
    /// The last three are the session's effort and speed switches -- what
    /// upstream's `session.json` carries beside the model (`effort`,
    /// `fast_mode`, `ultrafast_mode`) and what its resume restores
    /// (`restoreRuntimePreferences`, `app_session_runtime.zig:6126-6175`).
    /// Written as a group, and absent from logs written before they existed.
    ///
    /// `provider` is the provider the session goes on under, when that has
    /// changed since the log last said -- upstream's `preferences_changed`
    /// carries it from the same patches as the model and the switches
    /// (`session_event.zig:734`, `app_session_runtime.zig:3541-3552`). Absent
    /// when unchanged and from older logs, and ignored by an older binary.
    PreferencesChanged {
        model: Option<String>,
        permission_mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fast_mode: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ultrafast_mode: Option<bool>,
    },
    /// Which project-instruction files were in force for the turn that follows.
    ///
    /// Provenance and size only. The bytes are not persisted: project context is
    /// rediscovered on resume, so storing it would create a second, staler copy
    /// of a file that is already on disk.
    ProjectContextRecorded { sources: Vec<String>, bytes: u64 },
    /// The user's message. This is what opens a turn.
    UserMessage { text: String },
    /// The images the message just opened carries, in the order they were
    /// attached -- written immediately after it and before anything else of
    /// its turn, with their copies already saved beside the log.
    ///
    /// A frame of its own rather than a field on [`Self::UserMessage`], under
    /// schema 1 like [`Self::ToolFeedback`] and for its reason: a new binary
    /// reads every old log, and an older one refuses a log that holds this
    /// frame rather than resuming the conversation without the images its
    /// prompts name.
    ImagesAttached { images: Vec<RecordedImage> },
    /// The images a tool result carried for the model -- `read_file` of an
    /// image file -- saved beside the log as a prompt's are, written right
    /// after that [`Self::ToolResult`] so a later request and a resume send
    /// them again, as upstream retains a result's tool images
    /// (`retainToolImages`, `execution_memory.zig:672-688`). Each `id` is its
    /// place in the result, from 1; `path` is the file it was read from.
    ToolImagesAttached {
        call_id: String,
        images: Vec<RecordedImage>,
    },
    /// One assistant step: its text, then the tools it asked for, in order.
    ///
    AssistantMessage {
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
        /// The model that produced the state above, as the request named it:
        /// a reasoning state goes back only to the provider **and the model**
        /// that sealed it (upstream records both with it, `ProviderReplay.
        /// source`, and matches both, `matches`, `vercel-labs/fx@c1db9191
        /// src/core/shared/types.zig:1507-1515`). Written only beside a
        /// state, as `wire` is; a record that has a state and no model is an
        /// older one, read as the model the log had in force when it was
        /// written ([`crate::session::TurnStep::Assistant`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    /// The evidence one tool call produced, correlated by `call_id`.
    ///
    /// `output` is what the tool actually returned -- a file's bytes, a
    /// command's output -- kept verbatim, which is why this is the one variant a
    /// reader's own secret can reach.
    ToolResult {
        call_id: String,
        tool: String,
        ok: bool,
        output: String,
        /// How the call ended for the person watching, where that is more
        /// than `ok` says: an exit status, a denial, a stop
        /// ([`ToolEnding`]). Absent for a call that simply did or did not do
        /// what it was asked -- and in every log written before the field
        /// existed, which a resume replays as it always did.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ending: Option<ToolEnding>,
        /// The lines a file change added and removed, when it made one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lines: Option<LineCounts>,
        /// The change itself, as its review showed it ([`RecordedChange`]),
        /// for the full transcript of a resumed session.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        change: Option<RecordedChange>,
    },
    /// What the user said when they answered the approval one call needed.
    ///
    /// Correlated by `call_id` and deliberately **not** a [`Self::UserMessage`]:
    /// a user message opens a turn in the reducer, and opening one in the middle
    /// of a tool batch would leave the batch's remaining results in a turn with
    /// no call ahead of them -- orphan results, refused on the next resume.
    ///
    /// Written only after every result of the step it belongs to, so a replayed
    /// prompt puts the sentence behind the result it was about. It is context,
    /// never authority: nothing reads it to widen a grant or re-run a call.
    ToolFeedback { call_id: String, text: String },
    /// A prompt the person sent into the running turn, which the turn took at
    /// one of its boundaries (`crate::agent::steering`).
    ///
    /// A step of the open turn, not a [`Self::UserMessage`], for the reason
    /// [`Self::ToolFeedback`] is one: the turn goes on after it. The person's
    /// words as typed -- what upstream's history keeps and replays
    /// (`execution_memory.zig:28-43`) -- rather than the wrapper the model was
    /// given live. Added under schema 1 for the reason given there.
    ///
    /// Or xfx's own words, when it goes on with a goal ([`SteerSource::Goal`]).
    Steered {
        text: String,
        #[serde(default, skip_serializing_if = "SteerSource::is_user")]
        source: SteerSource,
    },
    /// An approval the user gave for the rest of the session.
    PermissionGrantRecorded { tool: String, target: String },
    /// `/permissions reset`: every approval recorded before this one is
    /// withdrawn, so a resume does not give it back.
    ///
    /// Upstream's reset clears its session grants (`permission_engine.clear`,
    /// `app_permission_runtime.zig:144-159`), which upstream never persists;
    /// xfx persists them ([`Self::PermissionGrantRecorded`]), so it persists
    /// their withdrawal. Added under [`EVENT_SCHEMA_VERSION`] 1 like
    /// [`Self::ToolFeedback`], for the reason given there: a new binary reads
    /// every old log, and an older binary refuses this frame as an unknown
    /// variant -- forward but not backward across a session that was reset.
    PermissionGrantsCleared,
    /// Tokens the provider reported for the turn that is ending. Added to the
    /// running totals; absent is "the provider did not say", not zero.
    ///
    /// The two totals are the **answering step's**, as they always were, and
    /// mean what they always meant: the context meter reads them, and so does
    /// a replayed turn's summary row on a frame from before
    /// `turn_output_tokens`.
    ///
    /// **The local usage ledger is retired** (US-U5): `/usage` reads the
    /// provider's reports, and xfx no longer keeps what each request cost,
    /// as fx v0.0.16 keeps no usage ledger of its own (`vercel-labs/fx@a41fc2d4`,
    /// "saved sessions with old usage data still load and resume; old usage
    /// fields and files are left in place and ignored"). A frame a build
    /// before it wrote may hold `requests` (one per model request, with its
    /// cost), `unaccounted`, `lines_added` and `lines_removed`, or be the
    /// runtime's own answer about a bill, `settled` or `rejected` and no
    /// totals. Those fields are **read past** -- a field this variant does not
    /// know is ignored, the envelope alone denies unknown fields -- so the
    /// frame still decodes and replays as its totals, and is written back,
    /// by a fork, without them. This build writes none of them.
    UsageRecorded {
        input_tokens: Option<u64>,
        output_tokens: Option<u64>,
        /// Out as the turn's summary row said it: every request the turn made,
        /// each at what the provider reported or at the estimate of what it
        /// streamed (`crate::agent::tokens`). Kept because a replay cannot
        /// work it out again -- a lost attempt's text and every request's
        /// reasoning are in no other frame -- and upstream keeps its summary
        /// with the turn for the same reason (`turn_summary`,
        /// `vercel-labs/fx@c1db9191 src/core/session/session_event.zig:107`).
        /// Absent on a frame written before it was.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_output_tokens: Option<u64>,
        /// The turn's last request the provider counted, beside xfx's own
        /// measure of it, for the next process to go on estimating by
        /// (`request_estimate` of a call's record,
        /// `restoreRequestTokenCalibration`, `src/core/agent/runtime/agent.zig`,
        /// `vercel-labs/fx` v0.0.21). An older build reads past it. Absent
        /// where nothing measured the turn's requests, and when a compaction
        /// has replaced what was measured.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        counted: Option<CountedRequest>,
        /// One request the turn made. **A frame of its own, written when the
        /// request settled**, with no totals beside it: an older build reads
        /// past the field and finds a frame that says nothing, where a new
        /// kind of event would make it refuse the log. So a turn a crash cut
        /// off keeps the calls it had made.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call: Option<Box<ModelCall>>,
    },
    /// The turn ended. Exactly one per opened turn.
    TurnConcluded { outcome: TurnConclusion },
    /// The session was named: by the user (`/rename <title>`), or by a model
    /// asked for a title from its first prompt (`source`).
    ///
    /// A title the user chose outranks the one a listing derives from the
    /// first prompt, and the last of these in a log is the one in force
    /// (`renameConversation`, `vercel-labs/fx@c1db9191
    /// src/core/session/session_log.zig:3298-3335`, which rewrites the title
    /// in the session's metadata). An event rather than a field the manifest
    /// alone carries, because the manifest is a projection of the log
    /// ([`super::store::SessionManifest`]): a title only the projection held
    /// would be the one fact a resume could not rebuild.
    ///
    /// Written under schema 1 for the reason [`Self::ToolFeedback`] is: a new
    /// binary reads every old log, and an older one refuses a log that holds
    /// this frame rather than half-reading it.
    ///
    /// **A generated title is this frame with a `source`, not a frame of its
    /// own.** Upstream installs one through the same `renameConversation` a
    /// `/rename` goes through (`installGeneratedTitle`,
    /// `src/core/session/session_title_generation.zig:378-394`), so a session
    /// has one title fact and the last one written is in force -- and the
    /// runtime writes a generated one only while the log holds no title at
    /// all, so a user's is never overwritten by one. A field rather than a
    /// variant for [`Self::UsageRecorded`]'s reason: a binary that knows
    /// `session_renamed` and not `source` ignores the field and shows the
    /// title, where a new variant would make it refuse the whole log for a
    /// cosmetic fact; and a user's rename, which carries no source, encodes
    /// to exactly the bytes it always did.
    SessionRenamed {
        title: String,
        #[serde(default, skip_serializing_if = "TitleSource::is_user")]
        source: TitleSource,
    },
    /// Independent of the replay window. Only sessions that use goals
    /// write this additional event.
    GoalChanged { goal: Option<crate::goal::Goal> },
    /// The conversation was compacted (`/compact`, or a turn that reached the
    /// automatic compaction point): every turn opened at or before
    /// `covers_through_seq` is replaced, in what the model reads from here on,
    /// by `compacted` ([`super::checkpoint::render`]).
    ///
    /// Upstream's `context_checkpoint { covers_through_seq, summary }`
    /// (`vercel-labs/fx@c1db9191 src/core/session/session_event.zig:169-172`,
    /// `:182`), with the payload typed rather than a string behind a marker --
    /// see the module header on why there is no blob event here. The turns it
    /// covers stay in the log and on a resumed screen; only the next request
    /// carries the compacted form instead of them. The latest one in a log is
    /// the one in force, and each one carries everything the one before it
    /// kept.
    ///
    /// Written under schema 1 for the reason [`Self::ToolFeedback`] is: a new
    /// binary reads every old log, and an older one refuses a log that holds
    /// this frame rather than half-reading it -- which would be resuming with
    /// the whole history after the user compacted it.
    ContextCheckpoint {
        covers_through_seq: u64,
        compacted: super::checkpoint::Compacted,
    },
}

impl SessionEvent {
    /// The wire tag, for diagnostics that name what was refused.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::SessionStarted { .. } => "session_started",
            Self::WorkspaceRebound { .. } => "workspace_rebound",
            Self::PreferencesChanged { .. } => "preferences_changed",
            Self::ProjectContextRecorded { .. } => "project_context_recorded",
            Self::UserMessage { .. } => "user_message",
            Self::ImagesAttached { .. } => "images_attached",
            Self::ToolImagesAttached { .. } => "tool_images_attached",
            Self::AssistantMessage { .. } => "assistant_message",
            Self::ToolResult { .. } => "tool_result",
            Self::ToolFeedback { .. } => "tool_feedback",
            Self::Steered { .. } => "steered",
            Self::PermissionGrantRecorded { .. } => "permission_grant_recorded",
            Self::PermissionGrantsCleared => "permission_grants_cleared",
            Self::UsageRecorded { .. } => "usage_recorded",
            Self::TurnConcluded { .. } => "turn_concluded",
            Self::SessionRenamed { .. } => "session_renamed",
            Self::GoalChanged { .. } => "goal_changed",
            Self::ContextCheckpoint { .. } => "context_checkpoint",
        }
    }
}

/// One frame of the log: an event plus its position in it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventEnvelope {
    pub schema_version: u32,
    /// Identifies the log this frame belongs to. Every frame of one log carries
    /// the same value, so a frame copied in from elsewhere is detectable.
    pub log_generation: String,
    /// 1-based, contiguous. A gap is corruption, not a missing optional record.
    pub seq: u64,
    /// Unique within the log.
    pub event_id: String,
    pub timestamp_ms: i64,
    pub event: SessionEvent,
}

/// Why a frame could not be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameError {
    pub detail: String,
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for FrameError {}

impl EventEnvelope {
    /// The exact bytes of one log line, terminated by a single newline.
    pub fn encode(&self) -> Result<String, FrameError> {
        let mut line = serde_json::to_string(self).map_err(|err| FrameError {
            detail: format!("cannot encode a `{}` event: {err}", self.event.kind()),
        })?;
        line.push('\n');
        if line.len() > MAX_EVENT_FRAME_BYTES {
            return Err(FrameError {
                detail: format!(
                    "a `{}` event encodes to {} bytes, over the {MAX_EVENT_FRAME_BYTES}-byte frame limit",
                    self.event.kind(),
                    line.len()
                ),
            });
        }
        Ok(line)
    }

    /// Decodes one line, without its newline, and checks its own fields.
    pub fn decode(line: &str) -> Result<Self, FrameError> {
        let envelope: Self = serde_json::from_str(line).map_err(|err| FrameError {
            detail: format!("cannot decode an event frame: {err}"),
        })?;
        envelope.validate()?;
        Ok(envelope)
    }

    /// Checks the facts a frame asserts about itself.
    fn validate(&self) -> Result<(), FrameError> {
        if self.schema_version != EVENT_SCHEMA_VERSION {
            return Err(FrameError {
                detail: format!(
                    "event schema version {} is not the {EVENT_SCHEMA_VERSION} this build reads",
                    self.schema_version
                ),
            });
        }
        if self.seq == 0 {
            return Err(FrameError {
                detail: "an event sequence number starts at 1".to_string(),
            });
        }
        for (name, value) in [
            ("log_generation", &self.log_generation),
            ("event_id", &self.event_id),
        ] {
            if !is_identifier(value) {
                return Err(FrameError {
                    detail: format!("`{name}` must be 32 lowercase hex characters"),
                });
            }
        }
        Ok(())
    }
}

/// Whether `value` is the 32 lowercase hex characters an identifier is written as.
fn is_identifier(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// A fresh 128-bit identifier, written as 32 lowercase hex characters.
///
/// The entropy is the process's own randomly seeded hasher plus the current
/// nanosecond, the process id, and a monotonic counter, run through SHA-256. It
/// does not need to be unguessable -- an identifier is a correlation key inside
/// a private directory, never a capability -- but two of them must not collide
/// within a log, and a collision would be a refusal rather than silent reuse.
pub fn new_identifier() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    thread_local! {
        static SEED: RandomState = RandomState::new();
    }

    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_nanos())
        .unwrap_or(0);
    let seeded = SEED.with(|state| state.hash_one(counter));

    let mut hasher = Sha256::new();
    hasher.update(b"xfx:session-identifier:v1\0");
    hasher.update(seeded.to_be_bytes());
    hasher.update(nanos.to_be_bytes());
    hasher.update(std::process::id().to_be_bytes());
    hasher.update(counter.to_be_bytes());
    let digest = hasher.finalize();

    let mut out = String::with_capacity(32);
    for byte in &digest[..16] {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// The current wall clock in milliseconds since the Unix epoch.
pub fn system_now_ms() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(since) => i64::try_from(since.as_millis()).unwrap_or(i64::MAX),
        // A clock set before 1970 is not a reason to refuse to record a turn.
        Err(err) => -i64::try_from(err.duration().as_millis()).unwrap_or(i64::MAX),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn envelope(seq: u64, event: SessionEvent) -> EventEnvelope {
        EventEnvelope {
            schema_version: EVENT_SCHEMA_VERSION,
            log_generation: "0".repeat(32),
            seq,
            event_id: "1".repeat(32),
            timestamp_ms: 1_700_000_000_000,
            event,
        }
    }

    #[test]
    fn a_frame_is_one_line_and_round_trips() {
        let frame = envelope(
            1,
            SessionEvent::UserMessage {
                text: "line one\nline two".to_string(),
            },
        );
        let encoded = frame.encode().expect("encodes");
        assert!(encoded.ends_with('\n'));
        assert_eq!(encoded.matches('\n').count(), 1, "{encoded:?}");
        assert_eq!(
            EventEnvelope::decode(encoded.trim_end()).expect("decodes"),
            frame
        );
    }

    #[test]
    fn encoding_is_deterministic_and_starts_with_its_own_version() {
        let frame = envelope(
            2,
            SessionEvent::AssistantMessage {
                text: "hi".to_string(),
                tool_calls: vec![RecordedToolCall {
                    id: "c1".to_string(),
                    name: "read_file".to_string(),
                    input: json!({ "path": "a.txt" }),
                }],
                raw_content: Vec::new(),
                responses_state: Vec::new(),
                wire: None,
                model: None,
            },
        );
        assert_eq!(frame.encode().unwrap(), frame.encode().unwrap());
        assert!(
            frame
                .encode()
                .unwrap()
                .starts_with("{\"schema_version\":1,"),
            "{}",
            frame.encode().unwrap()
        );
    }

    #[test]
    fn a_frame_from_another_schema_version_is_refused_rather_than_read() {
        let mut frame = envelope(
            1,
            SessionEvent::UserMessage {
                text: "x".to_string(),
            },
        );
        frame.schema_version = 2;
        let line = serde_json::to_string(&frame).unwrap();
        let err = EventEnvelope::decode(&line).expect_err("a future schema is refused");
        assert!(err.to_string().contains("schema version 2"), "{err}");
    }

    #[test]
    fn a_frame_with_an_unknown_envelope_field_is_refused() {
        let line = r#"{"schema_version":1,"log_generation":"00000000000000000000000000000000","seq":1,"event_id":"11111111111111111111111111111111","timestamp_ms":0,"event":{"kind":"user_message","text":"x"},"extra":true}"#;
        assert!(EventEnvelope::decode(line).is_err());
    }

    #[test]
    fn a_fork_origin_is_written_on_a_fork_alone_and_an_older_build_reads_past_it() {
        let started = |forked_from: Option<ForkOrigin>| {
            envelope(
                1,
                SessionEvent::SessionStarted {
                    id: "s".to_string(),
                    origin_workspace_root: "/w".to_string(),
                    workspace_root: "/w".to_string(),
                    model: "m".to_string(),
                    permission_mode: "auto".to_string(),
                    provider: Some("gateway".to_string()),
                    forked_from,
                },
            )
            .encode()
            .expect("encodes")
        };
        // A session that is not a fork is the frame it always was, byte for
        // byte; a fork's names its origin last, as upstream's
        // `session_created` does (`schema.zig:183-186@481104fd`).
        let plain = started(None);
        assert!(!plain.contains("forked_from"), "{plain}");
        let origin = ForkOrigin {
            id: "src".to_string(),
            seq: 9,
        };
        let fork = started(Some(origin.clone()));
        assert!(
            fork.ends_with(
                ",\"provider\":\"gateway\",\"forked_from\":{\"id\":\"src\",\"seq\":9}}}\n"
            ),
            "{fork}"
        );
        let SessionEvent::SessionStarted { forked_from, .. } =
            EventEnvelope::decode(fork.trim_end())
                .expect("decodes")
                .event
        else {
            panic!("not a start");
        };
        assert_eq!(forked_from, Some(origin));

        // What the build before it reads -- `SessionStarted` as Phase 4
        // (`e0d97bd5`) declares it, under the same closed envelope: the same
        // frame, the origin passed over, so an older xfx opens a fork as a
        // plain session.
        #[derive(Deserialize)]
        #[serde(tag = "kind", rename_all = "snake_case")]
        enum Older {
            SessionStarted {
                id: String,
                origin_workspace_root: String,
                workspace_root: String,
                model: String,
                permission_mode: String,
                #[serde(default)]
                provider: Option<String>,
            },
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        #[allow(dead_code)]
        struct OlderEnvelope {
            schema_version: u32,
            log_generation: String,
            seq: u64,
            event_id: String,
            timestamp_ms: i64,
            event: Older,
        }
        let older: OlderEnvelope = serde_json::from_str(fork.trim_end()).expect("read past it");
        let Older::SessionStarted {
            id,
            origin_workspace_root,
            workspace_root,
            model,
            permission_mode,
            provider,
        } = older.event;
        assert_eq!(
            [
                id,
                origin_workspace_root,
                workspace_root,
                model,
                permission_mode
            ],
            ["s", "/w", "/w", "m", "auto"]
        );
        assert_eq!(provider.as_deref(), Some("gateway"));
    }

    #[test]
    fn the_provider_is_additive_on_both_frames_and_an_unknown_event_field_is_ignored() {
        // Written only when known: a frame with none is byte-for-byte the
        // frame an older binary wrote.
        let started = |provider: Option<&str>| {
            envelope(
                1,
                SessionEvent::SessionStarted {
                    id: "s".to_string(),
                    origin_workspace_root: "/w".to_string(),
                    workspace_root: "/w".to_string(),
                    model: "m".to_string(),
                    permission_mode: "auto".to_string(),
                    provider: provider.map(str::to_string),
                    forked_from: None,
                },
            )
            .encode()
            .expect("encodes")
        };
        assert!(!started(None).contains("provider"), "{}", started(None));
        assert!(
            started(Some("gateway")).contains(r#","provider":"gateway"}"#),
            "{}",
            started(Some("gateway"))
        );
        // A log written before it existed reads as one without it.
        let older = r#"{"schema_version":1,"log_generation":"00000000000000000000000000000000","seq":1,"event_id":"11111111111111111111111111111111","timestamp_ms":0,"event":{"kind":"session_started","id":"s","origin_workspace_root":"/w","workspace_root":"/w","model":"m","permission_mode":"auto"}}"#;
        let SessionEvent::SessionStarted { provider, .. } =
            EventEnvelope::decode(older).expect("an older frame").event
        else {
            panic!("not a start");
        };
        assert_eq!(provider, None);
        let changed = r#"{"schema_version":1,"log_generation":"00000000000000000000000000000000","seq":2,"event_id":"11111111111111111111111111111111","timestamp_ms":0,"event":{"kind":"preferences_changed","model":"m2","permission_mode":null}}"#;
        let SessionEvent::PreferencesChanged { provider, .. } = EventEnvelope::decode(changed)
            .expect("an older frame")
            .event
        else {
            panic!("not a change");
        };
        assert_eq!(provider, None);
        // And the other way: a field this binary does not know, inside an
        // event it does, is read past -- which is what an older binary does
        // with `provider` (`deny_unknown_fields` is the envelope's alone).
        let newer = r#"{"schema_version":1,"log_generation":"00000000000000000000000000000000","seq":1,"event_id":"11111111111111111111111111111111","timestamp_ms":0,"event":{"kind":"session_started","id":"s","origin_workspace_root":"/w","workspace_root":"/w","model":"m","permission_mode":"auto","a_later_field":{"x":1}}}"#;
        assert!(EventEnvelope::decode(newer).is_ok());
    }

    #[test]
    fn an_unknown_event_kind_is_refused_rather_than_skipped() {
        let line = r#"{"schema_version":1,"log_generation":"00000000000000000000000000000000","seq":1,"event_id":"11111111111111111111111111111111","timestamp_ms":0,"event":{"kind":"credential_stored","value":"x"}}"#;
        assert!(EventEnvelope::decode(line).is_err());
    }

    #[test]
    fn an_identifier_is_thirty_two_lowercase_hex_characters_and_does_not_repeat() {
        let first = new_identifier();
        let second = new_identifier();
        assert!(is_identifier(&first), "{first}");
        assert!(is_identifier(&second), "{second}");
        assert_ne!(first, second);
        assert!(!is_identifier("ABCDEF00000000000000000000000000"));
        assert!(!is_identifier("abc"));
    }

    #[test]
    fn a_zero_sequence_number_is_refused() {
        let frame = envelope(
            0,
            SessionEvent::UserMessage {
                text: "x".to_string(),
            },
        );
        let line = serde_json::to_string(&frame).unwrap();
        assert!(EventEnvelope::decode(&line).is_err());
    }

    #[test]
    fn an_oversized_frame_is_refused_before_it_reaches_a_file() {
        let frame = envelope(
            1,
            SessionEvent::ToolResult {
                ending: None,
                lines: None,
                change: None,
                call_id: "c1".to_string(),
                tool: "read_file".to_string(),
                ok: true,
                output: "x".repeat(MAX_EVENT_FRAME_BYTES + 1),
            },
        );
        let err = frame.encode().expect_err("an oversized frame is refused");
        assert!(err.to_string().contains("frame limit"), "{err}");
    }

    #[test]
    fn a_result_keeps_how_its_row_ended_and_an_older_or_newer_one_still_reads() {
        let result = SessionEvent::ToolResult {
            call_id: "c".to_string(),
            tool: "terminal".to_string(),
            ok: true,
            output: "boom".to_string(),
            ending: Some(ToolEnding::Exited { code: 3 }),
            lines: Some(LineCounts {
                added: 2,
                removed: 1,
            }),
            change: Some(RecordedChange {
                before: "a\n".to_string(),
                after: "b\nc\n".to_string(),
                first_line: 4,
                lines_below: 2,
            }),
        };
        let encoded = serde_json::to_string(&result).expect("encodes");
        assert!(
            encoded
                .contains(r#""ending":{"kind":"exited","code":3},"lines":{"added":2,"removed":1}"#),
            "{encoded}"
        );
        assert_eq!(
            serde_json::from_str::<SessionEvent>(&encoded).expect("decodes"),
            result
        );
        // Written before the fields existed: nothing more than `ok` to say.
        let older: SessionEvent = serde_json::from_str(
            r#"{"kind":"tool_result","call_id":"c","tool":"t","ok":false,"output":"o"}"#,
        )
        .expect("an older result still reads");
        assert!(matches!(
            older,
            SessionEvent::ToolResult {
                ending: None,
                lines: None,
                ..
            }
        ));
        // A field this build does not write -- an earlier build of this
        // branch's `created_at_ms` -- is no reason to refuse the frame.
        assert!(serde_json::from_str::<SessionEvent>(
            r#"{"kind":"tool_result","call_id":"c","tool":"t","ok":true,"output":"o","created_at_ms":1790899201000}"#,
        )
        .is_ok());
        // A kind a later build adds is not a reason to refuse the log.
        let newer: SessionEvent = serde_json::from_str(
            r#"{"kind":"tool_result","call_id":"c","tool":"t","ok":true,"output":"o","ending":{"kind":"paused","for":3}}"#,
        )
        .expect("a newer ending still reads");
        assert!(matches!(
            newer,
            SessionEvent::ToolResult {
                ending: Some(ToolEnding::Other),
                ..
            }
        ));
    }

    #[test]
    fn how_a_turn_ended_is_written_beside_its_sentence_and_an_older_frame_reads_without_it() {
        // Upstream's event field, `reason: cancelled|failed`
        // (`session_event.zig:101`), under xfx's name for it, since xfx's
        // `reason` is the sentence.
        let ended = |terminal_reason| SessionEvent::TurnConcluded {
            outcome: TurnConclusion::Interrupted {
                reason: "r".to_string(),
                terminal_reason,
                cancellation_origin: CancellationOrigin::Turn,
            },
        };
        for (reason, name) in [
            (TerminalReason::Cancelled, "cancelled"),
            (TerminalReason::Failed, "failed"),
        ] {
            let line = serde_json::to_string(&ended(Some(reason))).expect("encodes");
            assert_eq!(
                line,
                format!(
                    r#"{{"kind":"turn_concluded","outcome":{{"kind":"interrupted","reason":"r","terminal_reason":"{name}"}}}}"#
                )
            );
            assert_eq!(
                serde_json::from_str::<SessionEvent>(&line).expect("decodes"),
                ended(Some(reason))
            );
        }
        let older = r#"{"kind":"turn_concluded","outcome":{"kind":"interrupted","reason":"r"}}"#;
        assert_eq!(
            serde_json::to_string(&ended(None)).expect("encodes"),
            older,
            "a frame without it is written as before"
        );
        assert_eq!(
            serde_json::from_str::<SessionEvent>(older).expect("decodes"),
            ended(None)
        );
        assert!(serde_json::from_str::<SessionEvent>(
            r#"{"kind":"turn_concluded","outcome":{"kind":"interrupted","reason":"r","terminal_reason":"future"}}"#
        )
        .is_err());
    }

    #[test]
    fn a_stop_the_compaction_took_says_so_and_any_other_reads_as_it_always_did() {
        // Upstream writes the origin only when it is the compaction's
        // (`session_event.zig:138-160`) and reads a missing one as the turn's.
        let stopped = |cancellation_origin| SessionEvent::TurnConcluded {
            outcome: TurnConclusion::Interrupted {
                reason: "r".to_string(),
                terminal_reason: None,
                cancellation_origin,
            },
        };
        let own = serde_json::to_string(&stopped(CancellationOrigin::Turn)).expect("encodes");
        assert_eq!(
            own,
            r#"{"kind":"turn_concluded","outcome":{"kind":"interrupted","reason":"r"}}"#
        );
        let compaction =
            serde_json::to_string(&stopped(CancellationOrigin::Compaction)).expect("encodes");
        assert_eq!(
            compaction,
            r#"{"kind":"turn_concluded","outcome":{"kind":"interrupted","reason":"r","cancellation_origin":"compaction"}}"#
        );
        for (line, origin) in [
            (own, CancellationOrigin::Turn),
            (compaction, CancellationOrigin::Compaction),
            (
                r#"{"kind":"turn_concluded","outcome":{"kind":"interrupted","reason":"r","cancellation_origin":"turn"}}"#
                    .to_string(),
                CancellationOrigin::Turn,
            ),
        ] {
            assert_eq!(
                serde_json::from_str::<SessionEvent>(&line).expect("decodes"),
                stopped(origin)
            );
        }
        // A name it does not know is refused, as upstream's reader refuses it
        // (`session_event.zig:121-125`), not read as either.
        assert!(serde_json::from_str::<SessionEvent>(
            r#"{"kind":"turn_concluded","outcome":{"kind":"interrupted","reason":"r","cancellation_origin":"tool"}}"#
        )
        .is_err());
    }

    #[test]
    fn every_event_kind_names_itself() {
        let events = [
            SessionEvent::SessionStarted {
                id: "s".to_string(),
                origin_workspace_root: "/w".to_string(),
                workspace_root: "/w".to_string(),
                model: "m".to_string(),
                permission_mode: "auto".to_string(),
                provider: Some("gateway".to_string()),
                forked_from: None,
            },
            SessionEvent::WorkspaceRebound {
                previous_workspace_root: "/w".to_string(),
                workspace_root: "/x".to_string(),
            },
            SessionEvent::PreferencesChanged {
                model: Some("m2".to_string()),
                permission_mode: None,
                provider: Some("llmux".to_string()),
                effort: Some("low".to_string()),
                fast_mode: Some(true),
                ultrafast_mode: Some(false),
            },
            SessionEvent::ProjectContextRecorded {
                sources: Vec::new(),
                bytes: 0,
            },
            SessionEvent::UserMessage {
                text: "u".to_string(),
            },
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
            SessionEvent::ToolFeedback {
                call_id: "c".to_string(),
                text: "say it differently".to_string(),
            },
            SessionEvent::Steered {
                text: "change tone".to_string(),
                source: Default::default(),
            },
            SessionEvent::PermissionGrantRecorded {
                tool: "t".to_string(),
                target: "x".to_string(),
            },
            SessionEvent::PermissionGrantsCleared,
            SessionEvent::UsageRecorded {
                input_tokens: None,
                output_tokens: Some(1),
                turn_output_tokens: None,
                counted: None,
                call: None,
            },
            SessionEvent::TurnConcluded {
                outcome: TurnConclusion::Interrupted {
                    reason: "cancelled".to_string(),
                    terminal_reason: None,
                    cancellation_origin: crate::session::CancellationOrigin::Turn,
                },
            },
            SessionEvent::SessionRenamed {
                title: "My Title".to_string(),
                source: TitleSource::User,
            },
        ];
        for event in events {
            let kind = event.kind();
            let frame = envelope(1, event);
            let encoded = frame.encode().expect("encodes");
            assert!(
                encoded.contains(&format!("\"kind\":\"{kind}\"")),
                "{kind}: {encoded}"
            );
            assert_eq!(
                EventEnvelope::decode(encoded.trim_end()).expect("decodes"),
                frame
            );
        }
    }

    #[test]
    fn an_amendment_is_its_own_kind_and_not_a_user_message() {
        // The distinction is the whole point of the variant: a `user_message`
        // opens a turn when it is replayed, and one opened in the middle of a
        // tool batch orphans the results still to come.
        let amendment = SessionEvent::ToolFeedback {
            call_id: "c1".to_string(),
            text: "use tabs, not spaces".to_string(),
        };
        assert_eq!(amendment.kind(), "tool_feedback");
        assert_ne!(
            amendment.kind(),
            SessionEvent::UserMessage {
                text: "use tabs, not spaces".to_string()
            }
            .kind()
        );

        // Written under schema 1, so a new binary reads every old log. The
        // frame keeps its correlation, which is all that says which call the
        // sentence answered once it sits behind every result of its step.
        let frame = envelope(1, amendment);
        let encoded = frame.encode().expect("encodes");
        assert!(encoded.starts_with("{\"schema_version\":1,"), "{encoded}");
        assert!(encoded.contains("\"call_id\":\"c1\""), "{encoded}");
        assert_eq!(
            EventEnvelope::decode(encoded.trim_end()).expect("decodes"),
            frame
        );
    }

    #[test]
    fn a_rename_is_one_frame_with_the_title_and_nothing_else() {
        // The shape `/rename` writes, byte for byte: the kind and the title.
        let frame = envelope(
            7,
            SessionEvent::SessionRenamed {
                title: "My Title".to_string(),
                source: TitleSource::User,
            },
        );
        let encoded = frame.encode().expect("encodes");
        assert!(
            encoded.contains(r#""event":{"kind":"session_renamed","title":"My Title"}}"#),
            "{encoded}"
        );
        assert_eq!(
            EventEnvelope::decode(encoded.trim_end()).expect("decodes"),
            frame
        );
    }

    #[test]
    fn a_goals_follow_up_is_a_steer_that_says_it_is_not_the_persons() {
        // The person's is the frame every earlier build wrote.
        for (source, written) in [
            (SteerSource::User, r#"{"kind":"steered","text":"go on"}"#),
            (
                SteerSource::Goal,
                r#"{"kind":"steered","text":"go on","source":"goal"}"#,
            ),
        ] {
            let frame = envelope(
                9,
                SessionEvent::Steered {
                    text: "go on".to_string(),
                    source,
                },
            );
            let encoded = frame.encode().expect("encodes");
            assert!(encoded.contains(written), "{encoded}");
            assert_eq!(
                EventEnvelope::decode(encoded.trim_end()).expect("decodes"),
                frame
            );
        }
    }

    #[test]
    fn a_generated_title_is_a_rename_that_says_where_it_came_from() {
        let frame = envelope(
            8,
            SessionEvent::SessionRenamed {
                title: "Fix the renderer".to_string(),
                source: TitleSource::Generated,
            },
        );
        let encoded = frame.encode().expect("encodes");
        assert!(
            encoded.contains(
                r#""event":{"kind":"session_renamed","title":"Fix the renderer","source":"generated"}}"#
            ),
            "{encoded}"
        );
        assert_eq!(
            EventEnvelope::decode(encoded.trim_end()).expect("decodes"),
            frame
        );
        // A rename frame written before the field existed is the user's.
        let older = r#"{"schema_version":1,"log_generation":"00000000000000000000000000000000","seq":7,"event_id":"11111111111111111111111111111111","timestamp_ms":1700000000000,"event":{"kind":"session_renamed","title":"My Title"}}"#;
        assert_eq!(
            EventEnvelope::decode(older)
                .expect("an older rename decodes")
                .event,
            SessionEvent::SessionRenamed {
                title: "My Title".to_string(),
                source: TitleSource::User,
            }
        );
    }

    #[test]
    fn a_calls_frame_says_nothing_to_a_build_without_the_field_and_is_absent_from_an_older_log() {
        let said = |call| {
            envelope(
                4,
                SessionEvent::UsageRecorded {
                    input_tokens: None,
                    output_tokens: None,
                    turn_output_tokens: None,
                    counted: None,
                    call,
                },
            )
            .encode()
            .expect("encodes")
        };
        // The bytes a frame with no call always had.
        let without = said(None);
        assert!(
            without.contains(
                r#""event":{"kind":"usage_recorded","input_tokens":null,"output_tokens":null}}"#
            ),
            "{without}"
        );
        let call = ModelCall {
            at_ms: 1_700_000_000_000,
            elapsed_ms: 812,
            provider: "gateway".to_string(),
            model: "a/m".to_string(),
            input_tokens: Some(1_200),
            end: CallEnd::Failed {
                failure: "rate_limited".to_string(),
                detail: None,
                retry_after_s: Some(12),
                resent: Some(Resent {
                    on_try: 2,
                    cause: "Rate limited".to_string(),
                }),
            },
            ..ModelCall::default()
        };
        let with = said(Some(Box::new(call.clone())));
        assert!(
            with.contains(
                r#""call":{"at_ms":1700000000000,"elapsed_ms":812,"model":"a/m","input_tokens":1200,"end":{"kind":"failed","failure":"rate_limited","retry_after_s":12,"resent":{"on_try":2,"cause":"Rate limited"}}}"#
            ),
            "{with}"
        );
        let SessionEvent::UsageRecorded {
            call: Some(read), ..
        } = EventEnvelope::decode(with.trim_end())
            .expect("decodes")
            .event
        else {
            panic!("the call was lost: {with}");
        };
        // The provider is the session's to say (`crate::session::store`).
        assert_eq!(
            *read,
            ModelCall {
                provider: String::new(),
                ..call
            }
        );
        // An older build has no slot for the field, which is what this build
        // makes of one it does not know: a frame with no totals at all.
        let unknown = with.replace(r#""call":"#, r#""of_a_later_build":"#);
        assert_eq!(
            EventEnvelope::decode(unknown.trim_end()).expect("decodes"),
            EventEnvelope::decode(without.trim_end()).expect("decodes")
        );
        // And an ending a later build may add is read past, not refused.
        let ending = with.replace(r#""kind":"failed""#, r#""kind":"queued""#);
        assert!(matches!(
            EventEnvelope::decode(ending.trim_end()).expect("decodes").event,
            SessionEvent::UsageRecorded { call: Some(call), .. } if call.end == CallEnd::Other
        ));
    }

    #[test]
    fn a_rename_frame_with_a_field_this_build_does_not_know_still_opens() {
        // What a binary from before `source` meets in a log this one wrote: a
        // field it has no slot for, in a variant it knows. It is skipped, so
        // that binary opens the log and shows the title -- the compatibility
        // the generated title's shape was chosen for. Proven on this build
        // with a field it does not know either, which is the same derive.
        let line = r#"{"schema_version":1,"log_generation":"00000000000000000000000000000000","seq":7,"event_id":"11111111111111111111111111111111","timestamp_ms":1700000000000,"event":{"kind":"session_renamed","title":"My Title","origin_of_a_later_build":"x"}}"#;
        assert_eq!(
            EventEnvelope::decode(line)
                .expect("an unknown field in a known variant is skipped")
                .event,
            SessionEvent::SessionRenamed {
                title: "My Title".to_string(),
                source: TitleSource::User,
            }
        );
        // And a source this build does not know is not read as the user's.
        let unknown = line.replace(
            r#""origin_of_a_later_build":"x""#,
            r#""source":"somebody_else""#,
        );
        assert!(EventEnvelope::decode(&unknown).is_err());
    }

    #[test]
    fn a_usage_frame_with_its_totals_alone_encodes_exactly_as_it_always_did() {
        // The shape a binary before `/usage` wrote, byte for byte: the two
        // totals and nothing else. It still decodes, and says nothing new when
        // written back.
        let line = r#"{"schema_version":1,"log_generation":"00000000000000000000000000000000","seq":3,"event_id":"11111111111111111111111111111111","timestamp_ms":1700000000000,"event":{"kind":"usage_recorded","input_tokens":11,"output_tokens":7}}"#;
        let frame = EventEnvelope::decode(line).expect("an older usage frame decodes");
        assert_eq!(
            frame.event,
            SessionEvent::UsageRecorded {
                input_tokens: Some(11),
                output_tokens: Some(7),
                turn_output_tokens: None,
                counted: None,
                call: None,
            }
        );
        assert_eq!(frame.encode().expect("encodes").trim_end(), line);
    }

    #[test]
    fn a_usage_frame_keeps_what_the_turn_summary_said_beside_the_answering_step() {
        let frame = envelope(
            4,
            SessionEvent::UsageRecorded {
                input_tokens: Some(1300),
                output_tokens: Some(40),
                turn_output_tokens: Some(80),
                counted: None,
                call: None,
            },
        );
        let encoded = frame.encode().expect("encodes");
        assert!(
            encoded.contains(r#""input_tokens":1300,"output_tokens":40,"turn_output_tokens":80}"#),
            "{encoded}"
        );
        assert_eq!(
            EventEnvelope::decode(encoded.trim_end()).expect("decodes"),
            frame
        );
    }

    #[test]
    fn a_usage_frame_the_ledger_wrote_reads_as_its_totals() {
        // A turn's frame from the build before the ledger was retired: a
        // request with its bill, a request lost after it was sent, the lines
        // the turn changed. Read as its totals; the rest is read past.
        let turn = r#"{"schema_version":1,"log_generation":"00000000000000000000000000000000","seq":4,"event_id":"11111111111111111111111111111111","timestamp_ms":1700000000000,"event":{"kind":"usage_recorded","input_tokens":52000,"output_tokens":3100,"requests":[{"at_ms":1700000000123,"duration_ms":812,"model":"anthropic/claude-opus-5","input_tokens":52000,"output_tokens":3100,"cache_read_tokens":30000,"cache_write_tokens":0,"reasoning_tokens":900,"cost":0.421,"generation_id":"gen_01JABCDEFGHJKMNPQRSTVWXYZ1"}],"unaccounted":true,"lines_added":3,"lines_removed":1}}"#;
        let frame = EventEnvelope::decode(turn).expect("a ledger frame decodes");
        assert_eq!(
            frame.event,
            SessionEvent::UsageRecorded {
                input_tokens: Some(52000),
                output_tokens: Some(3100),
                turn_output_tokens: None,
                counted: None,
                call: None,
            }
        );
        assert!(
            frame.encode().expect("encodes").ends_with(
                r#""event":{"kind":"usage_recorded","input_tokens":52000,"output_tokens":3100}}
"#
            ),
            "{}",
            frame.encode().expect("encodes")
        );
        // The runtime's own frame about a bill -- no totals, a `settled`
        // request or a `rejected` id -- and a compaction's between turns --
        // no totals, its notes request. Nothing at all to this build.
        for answer in [
            r#""requests":[{"at_ms":1,"duration_ms":9,"model":"zai/glm-5.2","input_tokens":900,"output_tokens":60}]"#,
            r#""requests":[],"unaccounted":true"#,
            r#""settled":[{"at_ms":1,"duration_ms":0,"model":"m","input_tokens":1,"output_tokens":1,"cost":0.1,"generation_id":"gen_01JABCDEFGHJKMNPQRSTVWXYZ1"}]"#,
            r#""rejected":["gen_01JABCDEFGHJKMNPQRSTVWXYZ1"]"#,
        ] {
            let line = format!(
                r#"{{"schema_version":1,"log_generation":"00000000000000000000000000000000","seq":5,"event_id":"22222222222222222222222222222222","timestamp_ms":1700000000001,"event":{{"kind":"usage_recorded","input_tokens":null,"output_tokens":null,{answer}}}}}"#
            );
            assert_eq!(
                EventEnvelope::decode(&line)
                    .expect("an answer frame decodes")
                    .event,
                SessionEvent::UsageRecorded {
                    input_tokens: None,
                    output_tokens: None,
                    turn_output_tokens: None,
                    counted: None,
                    call: None,
                },
                "{line}"
            );
        }
    }

    #[test]
    fn a_conclusion_labels_itself_for_a_human_reader() {
        assert_eq!(
            TurnConclusion::Final {
                finish_reason: "stop".to_string(),
                steps: 2
            }
            .label(),
            "final"
        );
        assert_eq!(
            TurnConclusion::Interrupted {
                reason: "cancelled".to_string(),
                terminal_reason: None,
                cancellation_origin: crate::session::CancellationOrigin::Turn,
            }
            .label(),
            "interrupted"
        );
    }

    /// A session the local usage ledger was kept in: the log the build before
    /// it was retired wrote (`120f7b20`, `tests/ledger_compat.rs`), with a
    /// billed request, a pending one, a cut-off turn (`unaccounted`) and the
    /// runtime's `settled` and `rejected` frames. Every frame of it decodes,
    /// and a `usage_recorded` frame written again -- what a fork does with
    /// it -- holds only the two totals and the summary row's output: the
    /// ledger's fields are read past, as fx v0.0.16 reads its old usage
    /// fields past (`a41fc2d4`; `session_event.zig:1808@481104fd`).
    #[test]
    fn a_frame_the_ledger_wrote_decodes_and_encodes_without_the_ledger() {
        let log = include_str!(
            "../../tests/fixtures/ledger-120f7b20/sessions/1793983613244-206c9ac7f3059b4a/events.jsonl"
        );
        let mut usage = 0;
        for line in log.lines() {
            let envelope =
                EventEnvelope::decode(line).expect("every frame the ledger wrote decodes");
            if !matches!(envelope.event, SessionEvent::UsageRecorded { .. }) {
                continue;
            }
            usage += 1;
            let written: serde_json::Value =
                serde_json::from_str(&envelope.encode().expect("encodes")).expect("JSON");
            let keys: Vec<&str> = written["event"]
                .as_object()
                .expect("an event")
                .keys()
                .map(String::as_str)
                .filter(|key| {
                    ![
                        "kind",
                        "input_tokens",
                        "output_tokens",
                        "turn_output_tokens",
                    ]
                    .contains(key)
                })
                .collect();
            assert_eq!(keys, Vec::<&str>::new(), "{line}");
        }
        assert_eq!(usage, 7);
    }
}
