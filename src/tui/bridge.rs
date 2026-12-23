//! The seam between the UI thread and the runtime: three channels, one
//! cancellation pair, and a mini-executor for the two producers that are
//! synchronous and cannot be made otherwise.
//!
//! The topology is the spec's (`.prd/03-tui-port.md` §"Runtime topology"), and
//! its shape is one rule: **the UI thread never blocks on the runtime and the
//! runtime never touches the terminal.** What crosses between them is data, on
//! channels whose capacities are themselves the policy:
//!
//! | Channel | Direction | Capacity | Full or closed |
//! |---|---|---|---|
//! | [`UiEvent`] | runtime -> UI | [`UI_EVENTS`] | the producer **awaits** a permit -- nothing is dropped while the UI lives |
//! | [`TurnControl`] | UI -> runtime | unbounded | never blocks the UI, consumed mid-turn |
//! | [`TurnWork`] | UI -> runtime | [`super::worker::WORK_LIMIT`] | a full channel is a visible refusal, never a silent drop |
//!
//! Backpressure on the first one is the point rather than an inconvenience: a
//! producer parked in [`send_ui`] is a socket that is not being read, which is
//! what makes a model that streams faster than a terminal can paint slow down
//! instead of filling memory. The UI applies it deliberately as well as by
//! being slow: it stops taking events at all while the pacer's queue is at
//! `super::event_loop::PACED_BACKLOG`, which is what bounds that queue.
//!
//! **Cancellation is a pair**, because half of the code that has to observe it
//! cannot await: the transport polls an atomic ([`CancelToken`], which is
//! `gateway`'s and is not this plan's to change), and a task parked on a full
//! channel or a quiet socket needs a future that *wakes* it
//! ([`CancellationToken`]). [`Cancellation`] keeps the two in one place and
//! fixes the order they are written in -- the mirror first, then the token --
//! so that a waiter the token wakes cannot read a mirror that still says
//! "running".
//!
//! **Two producers are synchronous and stay that way.** `output::EventSink`
//! and `permission::ApprovalPrompter` are `fn`s, not `async fn`s, and both are
//! defined outside this plan's boundary. The tempting bridge --
//! `tokio::sync::mpsc::Sender::blocking_send` -- **panics** when it is called
//! from inside a runtime rather than applying backpressure, and both of these
//! are called from inside one. [`park_on`] polls the real future on the calling
//! thread instead, which keeps every property the awaited producer has.
//!
//! **Nothing foreign reaches the terminal still able to command it.** Every
//! event goes through [`UiEvent::made_inert`] or the streaming equivalent
//! [`sanitize::ReplyStream`] first. A model's answer, a tool's report and an
//! approval's excerpt are *text*, and `frame::place` writes a row's bytes
//! through -- it strips `CR` and `LF` and nothing else, so an `ESC [ 2 J` in a
//! transcript row is a screen the model cleared. The strip is here, at the
//! channel, rather than in the renderer, because the renderer is where Task 13
//! deliberately *puts* `SGR` sequences of its own; a blanket strip there would
//! have to be undone the moment colour arrives.

// Task 11's worker is what spawns these channels and what hands the two
// synchronous seams to a turn. They are declared as one module a task early
// because the topology is one design -- capacities, cancellation order, and
// the sync bridge are the same decision -- and splitting it across the commit
// that uses each piece is how the pieces stop agreeing.
#![allow(dead_code)]

use std::borrow::Cow;
use std::future::Future;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};

use tokio::sync::mpsc::Sender;
use tokio_util::sync::CancellationToken;

use super::sanitize;
use crate::gateway::CancelToken;
use crate::output::{Event, EventSink};
use crate::permission::{ApprovalAnswer, ApprovalDiff, ApprovalRequest, ApprovalSubject};
use crate::tools::{LineChanges, Outcome, Shown};

/// The most answer text one `UiEvent` may carry.
///
/// **This is what makes the UI's queue finite**, and without it that queue has
/// no bound at all. `super::event_loop::PACED_BACKLOG` stops the loop taking
/// the *next* event, which bounds the backlog to itself plus whatever one event
/// carried -- and nothing on this side of the channel promised that a delta is
/// any particular size. A provider is free to answer in one frame, `gateway/`
/// has no delta-size contract, and a `Shell::apply` cannot refuse an event it
/// has already been handed. So the size is settled *here*, before the text ever
/// becomes an event: a delta longer than this is divided and each piece waits
/// for its own permit, exactly as the table above says every event does. The
/// UI's queue is then never larger than `PACED_BACKLOG + DELTA_SLICE`, which is
/// a number rather than a hope -- for every input but one, and [`slices`] names
/// that one and what is done about it.
///
/// Dividing is free of consequence, which is why it is the lever: a transcript
/// push is invariant under chunking (`super::transcript`, proven at every split
/// of every stream it is given), so what the document ends up holding does not
/// depend on where the pieces were cut. What it *is* sensitive to is cutting
/// inside one of the terminal's own units, and [`slices`] does not.
///
/// Sized so that dividing is the rare case rather than the rule: ordinary
/// deltas are bytes to kilobytes, so nothing a real provider streams is ever
/// cut at all, and the ceiling is only reached by an answer that arrived whole.
pub(crate) const DELTA_SLICE: usize = 64 * 1024;

/// How many `UiEvent`s may be in flight before the runtime is made to wait.
///
/// Deep enough that a burst of deltas does not park the decode for one frame's
/// worth of painting, shallow enough that a UI which has stopped painting stops
/// the turn rather than buffering an answer no one is reading.
pub(crate) const UI_EVENTS: usize = 256;

/// What a turn the user stopped ends with when the stop is all that ended it
/// ([`UiEvent::TurnEnded`]): the runtime's one word for it, whichever layer
/// read the cancellation first, so the band can tell the stop's own end --
/// which it has already answered at the keystroke -- from a real failure
/// that came after the stop, which upstream still reports
/// (`interruption.zig:208-223`, `app_process_runtime.zig:157-169@481104fd`).
pub(crate) const TURN_CANCELLED: &str = "the turn was cancelled";

/// Something the runtime did that the UI has to show.
///
/// Every `String` in here is text the UI will eventually place on a row, and
/// none of it is xfx's own: it is a model's, a tool's, or a panic's. The two
/// normal sends and streaming encoder prepare it, so a variant inherits the
/// policy by being sent rather than by its author remembering it -- add its
/// text fields to [`UiEvent::made_inert`] and that is all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UiEvent {
    /// A turn has begun on the runtime thread.
    ///
    /// **Not** the submission, and the difference is the whole reason this
    /// event exists. A prompt is accepted the moment it is typed and may then
    /// wait behind another turn for a minute; the runtime picking it up is a
    /// fact only the runtime has, and it is the fact the band's activity row
    /// is about ([`super::activity`]). Told rather than inferred: the place a
    /// concluded turn holds is given back *after* its conclusion is sent
    /// (`super::worker`'s `turn_loop`), so a UI counting places would read
    /// either number depending on which thread ran last.
    ///
    /// `submission` is which piece of work this turn is: its place among
    /// everything the UI ever submitted, counted from 1 -- the runtime's
    /// `Queue::taken` once it has taken the item, which is the UI's
    /// `WorkHandle::accepted` once it submitted it, the work channel having
    /// one sender (`super::worker`). A stop quotes the same count
    /// (`TurnControl::Cancel`'s `through`), so the UI can tell a turn the
    /// runtime took before it read a stop, and stops, from one typed after it
    /// -- without guessing from what it still holds.
    TurnStarted { submission: usize },
    /// A fragment of the answer, in arrival order.
    Delta(String),
    /// A sentence the runtime adds to the answer about how it is being served
    /// -- upstream's operational text (`TextEmission.operational`,
    /// `orchestrator.zig:7253-7262`, `:8015-8022`): written as the answer's own
    /// prose, ahead of whatever line the answer's presenter is still holding,
    /// and never part of what the model said.
    Operational(String),
    /// A tool call was admitted and is about to run, and what the transcript
    /// names it by.
    ToolStart {
        call_id: String,
        tool: String,
        shown: Shown,
    },
    /// The model has begun to reason.
    Reasoning,
    /// The model has written a tool call, or enough of one to say what it is,
    /// and it has not begun ([`EventSink::tool_written`]).
    ToolWritten { call_id: String, shown: Shown },
    /// A tool call finished, correlated to its start by `call_id`, and how it
    /// ended for the person watching ([`Outcome`]) beside how it ended for the
    /// model (`ok`).
    ToolResult {
        call_id: String,
        tool: String,
        ok: bool,
        /// Why it failed, in the few words its row has room for, or nothing.
        detail: String,
        outcome: Outcome,
        changes: Option<LineChanges>,
        /// The file it read or changed, which its row's name links to.
        file: Option<String>,
    },
    /// Something the session wants said that is not part of an answer, as a
    /// notice whose tone and topic the side that knows what happened chose
    /// ([`super::notice`]).
    Notice(super::notice::Notice),
    /// What the user said when they answered an approval, on its way to the
    /// document.
    ///
    /// **Not an echo of the keystroke.** It is produced where the journal frame
    /// and the user message are (`crate::agent::machine`'s `flush_amendments`),
    /// so what the transcript shows is what the model was really told: a
    /// sentence the user typed and then interrupted out of reaches neither, and
    /// a sentence that reached one reached all three.
    ToolFeedback { call_id: String, text: String },
    /// What the session's journal recorded about a call that the document is
    /// never shown -- its arguments, its whole result -- for the full
    /// transcript (`super::full_transcript::Teed`).
    ///
    /// Its own variant rather than more fields on [`Self::ToolStart`] and
    /// [`Self::ToolResult`]: those are the turn machine's events and carry
    /// what the inline transcript draws; this is the journal's record, read
    /// at the moment it is written down, and nothing but the full transcript
    /// reads it.
    ToolDetail {
        call_id: String,
        detail: super::full_transcript::Detail,
    },
    /// A notice only the full transcript shows, where the stream had got to
    /// when it was said: what a turn's skills left out.
    FullDetail(super::notice::Notice),
    /// A request to a model settled, for its line on the full transcript
    /// (upstream's `model_call` event).
    Called(crate::session::ModelCall),
    /// A question only the person at the terminal can answer (Task 17).
    ///
    /// Carries the id it was asked under
    /// ([`super::approval_readiness::ApprovalId`]) for the reason
    /// [`Self::Question`] carries its batch's: this channel has no other way to
    /// tell an answer to *this* question from a keystroke left over at one the
    /// turn has already given up on, and two identical-looking questions really
    /// are two questions.
    Approval(super::approval::ApprovalAsked),
    /// A batch of multiple-choice questions the **model** asked
    /// (`crate::tools::question`).
    ///
    /// Not an [`Self::Approval`] and not a variant of one: it grants nothing,
    /// refusing it is not a denial, and what comes back is text rather than an
    /// answer from a fixed set. The id is what makes a late answer discardable
    /// -- the request outlives the keystroke that answers it only if the turn is
    /// still asking.
    Question(super::question::QuestionRequest),
    /// A provider switch committed and the configuration was re-read.
    ///
    /// Sent **after** the reload, never after the write: what it carries is what
    /// the configuration now says, not what the writer intended. The two differ
    /// exactly when a layer above the profile outranks it, which is the case an
    /// operator most needs told about and the one an event built from the
    /// report would get wrong.
    ProviderSelected {
        provider: crate::provider::ProviderId,
        model: String,
        /// Whether the **new** provider has nothing to authenticate with.
        ///
        /// Carried rather than recomputed by the UI, because the question is
        /// `crate::provider::resolve_credential_for`'s and it needs the whole
        /// reloaded configuration to answer -- which lives on the runtime
        /// thread. Without it the hint row's leading segment would keep
        /// answering for the provider the session *used* to have: a machine
        /// with no Gateway key that has just switched to a keyless local daemon
        /// would go on being told to run `xfx setup`.
        missing_credential: bool,
    },
    /// What `/model <query>` came back as, from the selector that owns the rule.
    ///
    /// Sent **after** the decision, and it carries the model in force
    /// afterwards -- the id the query resolved to, or the standing one when it
    /// was refused -- for the reason [`Self::ProviderSelected`] carries the
    /// reloaded configuration's: the UI cannot know what a query becomes,
    /// because it is resolved against the **catalog** and the catalog is on the
    /// runtime thread. A band that adopted the query it submitted would put
    /// `opus` on its hint row while the turn after it was held in
    /// `anthropic/claude-opus-5`.
    ///
    /// Structured rather than a sentence: which model is in force is a fact the
    /// hint row reads, and a UI given only prose would have to parse it back
    /// out. The wording is the surface's ([`super::shell`]), exactly as the
    /// line shell's is its own (`crate::interactive`'s `apply_model`).
    ModelAnswered {
        model: String,
        /// The session's effort and speed switches afterwards: what the change
        /// chose, or what it left standing -- the switches off for a query
        /// that changed the model.
        settings: crate::provider::effort::TurnSettings,
        outcome: ModelAnswer,
        /// Whether a turn was running when the change was asked for, so it
        /// takes effect from the turn after it: upstream's `Next turn will use`
        /// rather than `Switched to` (`announceModelSelection`,
        /// `session_commands.zig:1266-1279`). Decided where the request was
        /// made -- the UI knows whether a turn was running; the runtime only
        /// ever applies a change between turns -- and carried back, so the
        /// answer is worded for the moment it was asked in.
        next_turn: bool,
        /// Whether the band already said so ([`ModelChange::announced`]), in
        /// which case this answer moves the band's own record of the model and
        /// says nothing more about a change that was accepted.
        announced: bool,
    },
    /// The reasoning effort alone, as the runtime applied it
    /// ([`ModelChange::effort_only`]): `/settings`' row or `/effort`. The band
    /// chose it and said so already; this moves the band's own record back to
    /// it after a model change applied before it -- one held behind the same
    /// turn -- moved the band to that change's level.
    EffortApplied {
        effort: crate::provider::effort::Effort,
    },
    /// The provider's model catalog, bounded to what the UI will render.
    ///
    /// One event per load. The load happens on the runtime thread because it
    /// opens a socket, and the UI thread must never be the thread that waits.
    ///
    /// `due` is when activity -- a submitted prompt, a frame of the inline
    /// column -- next owes these rows a read by the runtime's clock, the
    /// catalog's, which counts sleep: the refresh interval after the read
    /// that brought them **began**, as upstream's `beginLoad` counts it
    /// (`expired`, `model_cache_runtime.zig:609-611@481104fd`;
    /// `crate::provider::model::LoadClock::activity_due`), or any reading
    /// earlier than that start.
    CatalogLoaded {
        provider: crate::provider::ProviderId,
        entries: Vec<crate::provider::model::CatalogEntry>,
        due: crate::provider::catalog_clock::CatalogDue,
    },
    /// The provider's catalog could not be read.
    ///
    /// No reason rides with it: what `/model`'s menu says is upstream's
    /// `Unable to load models.` -- or, for a failure asking again could
    /// change, its `xfx retries automatically.` sentence, which `retry` names
    /// (`crate::provider::model::CatalogRetry`). The selector remembers the
    /// failure, so a `/model <id>` still applies the id as typed, and the
    /// model cache's next trigger reads it again -- the menu opening, a
    /// prompt, the column's frame, a resume or a fork -- once `retry_at` has
    /// come: the end of the hold the failure put on the next read, as
    /// upstream's backoff holds it (`crate::provider::model::failure_backoff`).
    CatalogUnread {
        provider: crate::provider::ProviderId,
        retry: Option<crate::provider::model::CatalogRetry>,
        retry_at: crate::provider::catalog_clock::CatalogDue,
    },
    /// A read of the provider's catalog **behind the rows the band holds**
    /// failed, and the rows stand (`applyFetchLocked`,
    /// `model_cache_runtime.zig:969-975@481104fd`): the menu says `retry`'s
    /// sentence in its note's place when asking again could change it
    /// (`loadedCatalogStatusText`, `model_menu_presentation.zig:403-404`),
    /// and activity reads again at `due`, by the runtime's clock: once the
    /// failure's hold is over -- and, for a failure asking again could not
    /// change, once the rows are the refresh interval old, counted from the
    /// failed read's start -- or at once at a reading earlier than that start
    /// (`beginLoad`, `model_cache_runtime.zig:609-623`;
    /// `crate::provider::model::LoadClock::activity_due`, `CatalogDue`).
    CatalogRefreshFailed {
        provider: crate::provider::ProviderId,
        retry: Option<crate::provider::model::CatalogRetry>,
        due: crate::provider::catalog_clock::CatalogDue,
    },
    /// What a **completed** turn's answering request read: the context
    /// meter's numerator.
    ///
    /// Optional because a provider really may not publish it
    /// (`gateway::protocol::Usage::input_tokens` is an `Option`), and an absent
    /// number must stay absent: a meter that showed nought per cent for a turn
    /// nobody measured would be reporting a measurement that was never taken.
    /// It leaves the meter at the last count there was.
    /// What the turn wrote is not here: that is every request's, and arrives
    /// as each one ends ([`Self::Output`]).
    Usage { input: Option<u64> },
    /// The turn's out has moved, as its summary row counts it
    /// ([`crate::agent::tokens::Progress`]).
    Output(crate::agent::tokens::Progress),
    /// A request failed and goes again after `delay`, as try `attempt`
    /// (`crate::output::EventSink::resending`): what the row that says so is
    /// made of ([`super::retry`]). The cause may quote the server and the
    /// model's name, so it is made inert like every other foreign string here.
    Retrying {
        cause: String,
        attempt: u32,
        /// The model is not going to answer ([`crate::output::Resend::refused`]).
        wants_model: bool,
        delay: std::time::Duration,
    },
    /// The answer was cut and starts over with the next text: the half that
    /// was shown is to be taken back
    /// ([`crate::output::Event::AssistantRestarted`]).
    Restarted,
    /// The turn's prompt never left this process, for this reason; the turn's
    /// end follows.
    NotSent { cause: String },
    /// The turn took these steers -- prompts the person sent into it while it
    /// ran -- and the model is being told them (`crate::agent::steering`): the
    /// band writes each one's card now, at its delivery, as upstream writes a
    /// steer's (`append_user_feedback`, `worker_runtime.zig:1233-1240`).
    Steered { ids: Vec<u64> },
    /// The prompt that opened the turn is in the session's log.
    Recorded,
    /// The answer stopped at its output limit
    /// ([`crate::output::Event::Final`]'s `finish_reason`). Not a
    /// [`Self::Notice`], which goes above the line the presenter still holds:
    /// this is about that line's missing rest, so it goes under it.
    CutShort,
    /// The turn is over, whichever way it went. **Terminal.** `failure` is
    /// `None` for a turn that finished, [`TURN_CANCELLED`] for one a stop
    /// ended, and what went wrong otherwise.
    TurnEnded { failure: Option<String> },
    /// The conversation has been dropped: a [`TurnControl::Reset`] was acted
    /// on, and the next prompt opens a new session.
    ///
    /// **The fence a reset waits on**, and the only reason it is sent. The work
    /// a reset cancelled can still be reporting -- the tail of an answer, a tool
    /// row, the turn's conclusion -- and those events belong to the
    /// conversation the reset handed to scrollback, not to the fresh screen.
    /// The runtime takes work in order and this is sent only once everything
    /// before the drop has been sent, so on the UI's side everything that
    /// arrives ahead of it is the old conversation's and everything after it is
    /// the new one's (`super::shell`'s `draining`). Not terminal: no turn ends
    /// here, and the drain at exit does not wait for it.
    ///
    /// `through` is the reset's own count, so that two resets in a row -- with
    /// a prompt submitted between them, which the second one drops -- are told
    /// apart: the UI drains until the fence of the **last** reset it sent.
    /// Two resets that reached the same turn are answered by one fence, the
    /// later count's.
    Fresh { through: usize },
    /// The saved sessions a `/resume` picker lists, or `None` when the store
    /// could not be read (`Unable to load sessions.`).
    ///
    /// Read on the runtime thread because a listing reads one manifest per
    /// session, and the thread holding the terminal reads no file
    /// ([`super::session_picker`]). Not terminal: like a `/model` answer it
    /// ends no turn.
    Sessions(Option<super::session_picker::Listing>),
    /// The session `/resume` asked for is now the runtime's conversation, and
    /// this is what it replays as ([`super::hydration`]).
    ///
    /// Sent **after** the swap, through `send_terminal`, for the reason a
    /// provider switch's answer is: the conversation the next prompt goes to
    /// has already changed, and a cancellation that dropped the one event
    /// saying so would leave the screen showing the session that was.
    Resumed(super::hydration::Hydration),
    /// The session `/resume` asked for could not be opened, and why. The
    /// conversation is the one it was.
    ResumeFailed {
        id: String,
        failure: super::session_picker::ResumeFailure,
    },
    /// What `/fork` can start before ([`TurnWork::ForkPoints`]): the
    /// conversation's prompts, oldest first, or why there are none to offer
    /// (`openForkMenu`, `vercel-labs/fx@481104fd
    /// src/core/app/app_session_runtime.zig:2072-2096`). Read on the runtime
    /// thread because the conversation is the runtime's. Not terminal.
    ForkPoints(super::fork_menu::ForkPoints),
    /// The runtime is in a fork of the conversation now
    /// ([`TurnWork::Fork`]), and this is what it replays as -- with the id of
    /// the session it was forked from, for the line that resumes that one.
    ///
    /// Sent **after** the swap, through `send_terminal`, for
    /// [`Self::Resumed`]'s reason: the conversation the next prompt goes to
    /// has already changed.
    Forked {
        replay: super::hydration::Hydration,
        source: String,
    },
    /// The fork [`TurnWork::Fork`] asked for could not be made: upstream's
    /// `Unable to fork the session.` (`submitForkMenuSelection`,
    /// `app_input_runtime.zig:1667-1680@481104fd`). The conversation is the
    /// one it was, its log untouched.
    ForkFailed,
    /// A `/rename` the shell had already applied could not be written into
    /// the session's log, for this reason (`renamed for this process but not
    /// saved`, `app_commands.zig:3833-3846`).
    ///
    /// Its own event rather than a notice, because a reset's drain drops the
    /// notices of the conversation it handed to scrollback, and a title typed
    /// for that conversation is written just before it goes.
    RenameUnsaved(String),
    /// A `/rename` the shell had not said anything about yet
    /// ([`TurnControl::Rename`]'s `announced`) is in the session's log under
    /// this title: the shell's `renamed to "…"` (`app_commands.zig:3852-3857`)
    /// is said now, the one notice the rename gets. Its own event for
    /// [`Self::RenameUnsaved`]'s reason.
    Renamed(String),
    /// A model named the session from its first prompt (`super::titles`):
    /// the session is called this from here on -- the window, the status
    /// line's session segment -- and nothing is written into the document,
    /// as upstream's poll only asks for a footer frame
    /// (`pollSessionTitleGeneration`, `app_session_runtime.zig:3706-3779`).
    SessionTitled(String),
    /// What a `/rename` with no title came to: the title a model gave the
    /// session, which is the person's from here on, or why the session keeps
    /// the one it has ([`super::titles::Unavailable::said`]).
    NamedAgain(Result<String, String>),
    /// What `/undo` did ([`TurnControl::Undo`]): upstream's `» undo: …`
    /// notice, always neutral (`commandUndoLast`, `app_commands.zig:1286-1290`).
    ///
    /// **Not a [`Self::Notice`]**, and the one difference is the reason: a
    /// notice the old conversation's work sends after a reset is dropped
    /// (`super::shell`'s `drained`), and this one is never dropped, because a
    /// file has changed -- or was refused -- by the time it is sent. An undo
    /// typed before a `/new` that the runtime got to after it is still an undo
    /// that happened, and one nobody was told of is a file that changed
    /// invisibly.
    Undone {
        notice: super::notice::Notice,
        /// Paths still in the live journal, oldest first. No preimages.
        /// None means no record was consumed. These paths are lookup hints,
        /// never display text, and can only reorder already indexed rows.
        remaining: Option<Vec<String>>,
    },
    /// A `/workspace` change reached the runtime: what it says, and -- when it
    /// happened -- the saved directories now in force, for the picker and the
    /// `@` index the band keeps. **Terminal**, like every answer to a piece of
    /// work.
    ///
    /// Structured rather than a notice alone for the reason [`Self::Renamed`]
    /// is: the band's copy of the directories changes only for a change that
    /// happened, and a change a Ctrl-C dropped from the queue before it ran is
    /// not one.
    Workspace {
        notice: super::notice::Notice,
        access: Option<crate::workspace::access::WorkspaceAccess>,
    },
    /// Where a compaction is: begun, how far its notes have come, or over
    /// ([`super::compaction`]). The band's row, and one line in the
    /// transcript for one that succeeded. Not terminal: an
    /// automatic one ends inside a turn, and a manual one ends no turn.
    Compaction(super::compaction::Update),
    /// The runtime cannot continue. **Terminal.**
    Fatal(String),
}

/// What the selector made of one `/model <id>`.
///
/// The three answers [`crate::provider::model::ModelOutcome`] gives a caller
/// that asked it to *select* something, carried across the channel without the
/// fields the UI has no use for: `Reported` belongs to a bare `/model`, which
/// this front end answers on its own thread and follows with a catalog load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ModelAnswer {
    /// Applied, and recorded where a resumed session will read it.
    ///
    /// `unverified` is the reason the catalog could not confirm the id -- a
    /// provider with no catalog to ask, or a load that failed -- and `None`
    /// when it did. It is not a refusal, and the band says nothing of it:
    /// upstream applies an id it could not check without a word.
    Applied { unverified: Option<String> },
    /// Already the model in force. Nothing was written down.
    Unchanged,
    /// Refused, in xfx's own words, with nothing changed and nothing recorded.
    Refused { reason: String },
}

impl UiEvent {
    /// Whether this event ends the turn it belongs to.
    ///
    /// The UI's drain loop leaves on exactly this, so the set has to be the two
    /// events a turn really cannot continue past: its conclusion, and a runtime
    /// that is gone. An event that answered `true` too eagerly would end the
    /// drain while the worker was still publishing its session log.
    pub(crate) fn is_terminal(&self) -> bool {
        matches!(self, Self::TurnEnded { .. } | Self::Fatal(_))
    }

    /// Spell foreign controls, with separate policies for labels, Markdown,
    /// reviewable instructions and call details.
    ///
    /// Exhaustive on purpose: a variant added later does not compile until its
    /// text has been given an answer here. `pub(crate)` for the shell's tests,
    /// which hand it events the way the channel does.
    pub(crate) fn made_inert(self) -> Self {
        match self {
            // No text at all: what it carries is the fact that it arrived,
            // and a count.
            Self::TurnStarted { submission } => Self::TurnStarted { submission },
            Self::CutShort => Self::CutShort,
            Self::Delta(text) => Self::Delta(sanitize::reply(&text)),
            Self::Operational(text) => Self::Operational(display(text)),
            // `call_id` and `tool` are the registry's and the provider's, and
            // the provider's half is exactly why they are not exempt.
            // The target is the model's own argument -- a path, a pattern, a
            // command -- and is about to be painted into a row, so it is the
            // least exempt string here: it crosses **spelled** as that row
            // spells it ([`spelled_shown`]), not blanked, so an `ESC` is still
            // `\x1b` where the row names it. The verbs are this crate's
            // `'static` words and carry nothing to make inert.
            Self::Reasoning => Self::Reasoning,
            Self::ToolWritten { call_id, shown } => Self::ToolWritten {
                call_id: inert_owned(call_id),
                shown: spelled_shown(shown),
            },
            Self::ToolStart {
                call_id,
                tool,
                shown,
            } => Self::ToolStart {
                call_id: inert_owned(call_id),
                tool: sanitize::terminal_safe(&tool),
                shown: spelled_shown(shown),
            },
            Self::ToolResult {
                call_id,
                tool,
                ok,
                detail,
                outcome,
                changes,
                file,
            } => Self::ToolResult {
                call_id: inert_owned(call_id),
                tool: sanitize::terminal_safe(&tool),
                ok,
                // The tool's reason, which the call's row quotes after its
                // argument and which can quote the argument back: spelled as
                // that row spells it (`super::toolgroup::flattened`, fx's
                // `encodeTerminalSafeInline`), not blanked.
                detail: spelled_reason(&detail),
                outcome,
                changes,
                // Only ever a link, which is made of it percent-encoded and
                // not at all where a control is in it.
                file: file.filter(|file| !file.chars().any(char::is_control)),
            },
            // The topic is this crate's word and the body may quote a file, a
            // daemon or a settings layer; both are made inert, because a rule
            // that exempted one field would be a rule about which field a
            // future sender puts foreign text in.
            Self::Notice(notice) => Self::Notice(super::notice::Notice {
                tone: notice.tone,
                topic: inert_owned(notice.topic),
                body: display(notice.body),
            }),
            // The body quotes a path, which is a file's name and therefore
            // anybody's; it arrives spelled out already
            // (`crate::tools::undo::display_path`), and the rule here is about
            // the channel rather than about whoever built the value.
            Self::Undone { notice, remaining } => Self::Undone {
                notice: super::notice::Notice {
                    tone: notice.tone,
                    topic: inert_owned(notice.topic),
                    body: display(notice.body),
                },
                remaining: remaining.map(|mut paths| {
                    paths.retain(|path| super::file_index::is_terminal_safe(path));
                    paths
                }),
            },
            // **The most foreign text on this channel.** It is typed at a
            // terminal by a person, so it is the one string here that a user
            // can put an `ESC` into on purpose -- and it is about to be painted
            // into the document. The `call_id` is the registry's and is not
            // exempt for it.
            Self::ToolFeedback { call_id, text } => Self::ToolFeedback {
                call_id: inert_owned(call_id),
                text: inert_owned(text),
            },
            // A call's arguments and a tool's output are the model's and the
            // tool's, and are about to be laid out into rows.
            Self::ToolDetail { call_id, detail } => Self::ToolDetail {
                call_id: inert_owned(call_id),
                detail: display_detail(detail),
            },
            // The model id is a settings file's or a catalog's, as foreign as
            // the notice's own body.
            Self::FullDetail(notice) => Self::FullDetail(super::notice::Notice {
                tone: notice.tone,
                topic: inert_owned(notice.topic),
                body: display(notice.body),
            }),
            Self::Called(call) => Self::Called(inert_call(call)),
            // The provider is an enum this crate wrote; the model id is a
            // string that came out of a settings file or a daemon's catalog,
            // and is therefore exactly as foreign as a delta.
            Self::ProviderSelected {
                provider,
                model,
                missing_credential,
            } => Self::ProviderSelected {
                provider,
                model: sanitize::terminal_safe(&model),
                missing_credential,
            },
            // The model id came off a settings file, a daemon's catalog or the
            // composer, and the reason quotes the id it is about -- so both are
            // as foreign as a delta, and neither is exempt for having been
            // decided by xfx's own selector.
            Self::ModelAnswered {
                model,
                settings,
                outcome,
                next_turn,
                announced,
            } => Self::ModelAnswered {
                next_turn,
                announced,
                model: sanitize::terminal_safe(&model),
                // A level's name is limited to a word upstream would parse
                // when it is read, but it comes off a settings file or a
                // catalog all the same, and the rule here is about the
                // channel rather than about whoever built the value.
                settings: crate::provider::effort::TurnSettings {
                    effort: match settings.effort {
                        crate::provider::effort::Effort::Named(name) => {
                            crate::provider::effort::Effort::Named(inert_owned(name))
                        }
                        auto => auto,
                    },
                    ..settings
                },
                outcome: match outcome {
                    ModelAnswer::Applied { unverified } => ModelAnswer::Applied {
                        unverified: unverified.map(display),
                    },
                    ModelAnswer::Unchanged => ModelAnswer::Unchanged,
                    ModelAnswer::Refused { reason } => ModelAnswer::Refused {
                        reason: display(reason),
                    },
                },
            },
            // The level's name is one upstream would parse when it is read,
            // and the channel's rule is held all the same, as for
            // `ModelAnswered`'s.
            Self::EffortApplied { effort } => Self::EffortApplied {
                effort: match effort {
                    crate::provider::effort::Effort::Named(name) => {
                        crate::provider::effort::Effort::Named(inert_owned(name))
                    }
                    auto => auto,
                },
            },
            // **Every string of every row.** A catalog is a document a daemon
            // on a port serves, so its ids, its display names and its effort
            // labels are all text the terminal would obey if it were let
            // through -- and they are about to be painted, one per row.
            Self::CatalogLoaded {
                provider,
                entries,
                due,
            } => Self::CatalogLoaded {
                provider,
                due,
                entries: entries
                    .into_iter()
                    .map(|entry| crate::provider::model::CatalogEntry {
                        id: sanitize::terminal_safe(&entry.id),
                        aliases: entry.aliases.into_iter().map(inert_owned).collect(),
                        name: entry.name.map(inert_owned),
                        efforts: entry.efforts.into_iter().map(inert_owned).collect(),
                        max_context: entry.max_context,
                        facts: crate::provider::model::ModelFacts {
                            owned_by: entry.facts.owned_by.map(inert_owned),
                            fast_variant_of: entry
                                .facts
                                .fast_variant_of
                                .map(|base| sanitize::terminal_safe(&base)),
                            ..entry.facts
                        },
                    })
                    .collect(),
            },
            // A provider tag, a category and an instant. Nothing here is text.
            Self::CatalogUnread {
                provider,
                retry,
                retry_at,
            } => Self::CatalogUnread {
                provider,
                retry,
                retry_at,
            },
            Self::CatalogRefreshFailed {
                provider,
                retry,
                due,
            } => Self::CatalogRefreshFailed {
                provider,
                retry,
                due,
            },
            // Numbers. There is nothing here a terminal can be made to obey.
            Self::Usage { input } => Self::Usage { input },
            Self::Output(progress) => Self::Output(progress),
            // A count. There is nothing here a terminal can be made to obey.
            Self::Fresh { through } => Self::Fresh { through },
            // `tool` is a `&'static str` this crate wrote. The rest quotes a
            // path and a bounded excerpt of the content a call would change --
            // a file, in other words, which is the most likely place in the
            // whole product for an escape sequence to be sitting.
            //
            // **Both sides of the diff too**, and they are the largest quotation
            // of a file this product carries: 64 KiB each. The permission
            // boundary escapes them where the change is known
            // (`crate::permission::bounded_diff_side`) and this seam escapes
            // them again where they enter the UI, because the property this
            // channel promises is about every event it carries rather than about
            // the producers that happened to build them correctly.
            //
            // What survives both passes is the **line structure**: `inert`
            // keeps a line break as LF, and a diff's breaks are the
            // change's own lines, which the review screen turns into rows. A
            // seam that flattened them here would take the shape out of the one
            // surface built to show it.
            //
            // The id is a number this crate minted, so there is nothing in it a
            // terminal can be made to obey.
            Self::Approval(asked) => Self::Approval(super::approval::ApprovalAsked {
                id: asked.id,
                request: ApprovalRequest {
                    tool: asked.request.tool,
                    target: inert_owned(asked.request.target),
                    summary: inert_owned(asked.request.summary),
                    // What `2` would grant quotes the command, so for a command
                    // it is spelled as the command is (below): the panel shows
                    // one command in one spelling, above the choices and under
                    // them. Everything else in the sentence is printable text
                    // the spelling leaves as it is.
                    always_scope: if matches!(
                        asked.request.subject,
                        ApprovalSubject::Command { .. }
                    ) {
                        super::approval_view::command_text(&asked.request.always_scope)
                    } else {
                        inert_owned(asked.request.always_scope)
                    },
                    // Where the window sits is two numbers this crate counted,
                    // so it crosses as it was.
                    why: asked.request.why.map(inert_owned),
                    diff: asked.request.diff.map(|diff| ApprovalDiff {
                        before: inert_owned(diff.before),
                        after: inert_owned(diff.after),
                        first_line: diff.first_line,
                        lines_below: diff.lines_below,
                    }),
                    // The path a review lays out on rows of its own: the same
                    // quotation as the summary, so the same policy.
                    //
                    // **The command is spelled rather than blanked**, as
                    // upstream's approval spells it
                    // (`super::approval_view::command_text`,
                    // `approval_ui.zig:228-247`): an `ESC` is the four
                    // characters `\x1b`, a tab `\x09`, a `CR` `\x0d`, a C1
                    // control its `\u{…}`. The channel's promise holds, and
                    // more strictly than `inert`'s: every character `inert`
                    // would blank is spelled, every token is printable ASCII,
                    // and only the line break crosses as itself. What changes is
                    // what the reviewer reads: a command with an escape
                    // sequence in it shows the sequence, where a space would
                    // show a command that is not the one being asked about.
                    // The command is read for display only, by
                    // `super::approval_view`'s `subject_rows`, which spells it
                    // again -- and a spelling is its own answer, so twice is
                    // once.
                    subject: match asked.request.subject {
                        ApprovalSubject::Path(path) => ApprovalSubject::Path(inert_owned(path)),
                        ApprovalSubject::Call(argument) => {
                            ApprovalSubject::Call(inert_owned(argument))
                        }
                        ApprovalSubject::Command {
                            command,
                            shell,
                            cwd,
                        } => ApprovalSubject::Command {
                            command: super::approval_view::command_text(&command),
                            shell: shell.map(inert_owned),
                            cwd: inert_owned(cwd),
                        },
                    },
                },
            }),
            // **A belt on an encoded payload.** `crate::tools::question`'s
            // encoder has already turned every sequence a terminal would obey
            // into a literal escape before the request left the tools layer, so
            // this arm changes nothing on the path a real question travels. It
            // is here because `made_inert` is total by design: a variant that
            // named no text would be an exemption, and the next producer of one
            // of these requests -- a test, a future non-tool asker -- would
            // inherit the exemption rather than the policy.
            Self::Question(request) => Self::Question(super::question::QuestionRequest {
                id: request.id,
                entries: request
                    .entries
                    .into_iter()
                    .map(|entry| crate::tools::question::QuestionEntry {
                        question: inert_owned(entry.question),
                        options: entry
                            .options
                            .into_iter()
                            .map(|option| crate::tools::question::QuestionOption {
                                label: inert_owned(option.label),
                                description: option.description.map(inert_owned),
                            })
                            .collect(),
                    })
                    .collect(),
            }),
            Self::Retrying {
                cause,
                attempt,
                wants_model,
                delay,
            } => Self::Retrying {
                cause: display(cause),
                attempt,
                wants_model,
                delay,
            },
            Self::Restarted => Self::Restarted,
            Self::NotSent { cause } => Self::NotSent {
                cause: display(cause),
            },
            // Numbers the band gave out.
            Self::Steered { ids } => Self::Steered { ids },
            Self::Recorded => Self::Recorded,
            Self::TurnEnded { failure } => Self::TurnEnded {
                failure: failure.map(display),
            },
            // Every title and every path a session store holds: a title is a
            // prompt somebody typed, or a `/rename` of one, and a path is a
            // directory's own name.
            Self::Sessions(listing) => {
                Self::Sessions(listing.map(|listing| super::session_picker::Listing {
                    current: listing.current.into_iter().map(inert_session).collect(),
                    all: listing.all.into_iter().map(inert_session).collect(),
                    now_ms: listing.now_ms,
                }))
            }
            // A whole conversation read back off a disk ([`inert_hydration`]).
            Self::Resumed(hydration) => Self::Resumed(inert_hydration(hydration)),
            // The id is the store's own name for a directory, read back off a
            // listing; the failure is this crate's word.
            Self::ResumeFailed { id, failure } => Self::ResumeFailed {
                id: inert_owned(id),
                failure,
            },
            // Every prompt the session's log holds: what somebody typed, read
            // back off a disk. Line breaks survive, as a prompt's card keeps
            // them; the menu lays its rows out of them.
            Self::ForkPoints(points) => Self::ForkPoints(match points {
                super::fork_menu::ForkPoints::Unsaved => super::fork_menu::ForkPoints::Unsaved,
                super::fork_menu::ForkPoints::Points(points) => {
                    super::fork_menu::ForkPoints::Points(
                        points
                            .into_iter()
                            .map(|point| super::fork_menu::ForkPoint {
                                turn: point.turn,
                                prompt: inert_owned(point.prompt),
                            })
                            .collect(),
                    )
                }
            }),
            // A conversation read back off a disk, as a resume's is; the id is
            // the store's own name for the source's directory, checked by
            // `SessionId::parse` when it was opened, and spelled inert anyway.
            Self::Forked { replay, source } => Self::Forked {
                replay: inert_hydration(replay),
                source: inert_owned(source),
            },
            Self::ForkFailed => Self::ForkFailed,
            // The reason quotes a path and an I/O error, which are the
            // filesystem's words.
            Self::RenameUnsaved(problem) => Self::RenameUnsaved(inert_owned(problem)),
            // The title passed the store's own validation, which refuses a
            // control character; the same policy anyway, as every text does.
            Self::Renamed(title) => Self::Renamed(inert_owned(title)),
            // A model's words, cleaned of controls already
            // (`super::titles::sanitize`); not exempt.
            Self::SessionTitled(title) => Self::SessionTitled(inert_owned(title)),
            Self::NamedAgain(answer) => {
                Self::NamedAgain(answer.map(inert_owned).map_err(inert_owned))
            }
            // The notice quotes paths, which are the filesystem's words. The
            // directories travel as paths rather than text: the picker spells
            // each one through `access::terminal_safe` when it paints it,
            // which writes a control character out as its code point -- a
            // stronger rule than this one, and the one upstream paints a path
            // by (`encodeTerminalSafe`).
            Self::Workspace { notice, access } => Self::Workspace {
                notice: super::notice::Notice {
                    tone: notice.tone,
                    topic: inert_owned(notice.topic),
                    body: display(notice.body),
                },
                access,
            },
            // No text: phases and outcomes this crate names.
            Self::Compaction(update) => Self::Compaction(update),
            Self::Fatal(text) => Self::Fatal(display(text)),
        }
    }
}

/// A saved session's replay with its text made inert -- **the one step both
/// ways a session is resumed go through**: the picker's, which crosses the
/// channel as [`UiEvent::Resumed`], and the launch's, which never crosses it
/// (`super::worker::Resumption::hydration`, built before the terminal is
/// taken).
///
/// A whole conversation read back off a disk: every prompt, every answer,
/// every argument a model gave a tool, every result its full-transcript
/// record shows. A log is file input -- anyone who can write the file can put
/// an escape in it -- so none of it reaches the terminal as written. The line
/// breaks survive, as a delta's do: a prompt's and an answer's rows are made
/// of them.
pub(crate) fn inert_hydration(
    hydration: super::hydration::Hydration,
) -> super::hydration::Hydration {
    super::hydration::Hydration {
        title: hydration.title.map(inert_owned),
        turns: hydration
            .turns
            .into_iter()
            .map(|turn| super::hydration::HydratedTurn {
                // Image numbers and the paths the session's own store gave
                // them, which nothing paints.
                images: turn.images,
                sent: inert_owned(turn.sent),
                steps: turn.steps.into_iter().map(inert_step).collect(),
                ending: turn.ending,
                started_at_ms: turn.started_at_ms,
                concluded_at_ms: turn.concluded_at_ms,
                details: turn
                    .details
                    .into_iter()
                    .map(|(id, detail)| (inert_owned(id), display_detail(detail)))
                    .collect(),
            })
            .collect(),
        model: hydration.model.map(inert_owned),
        // A level's name is a word upstream would parse, read off the
        // log all the same.
        settings: hydration
            .settings
            .map(|settings| crate::provider::effort::TurnSettings {
                effort: match settings.effort {
                    crate::provider::effort::Effort::Named(name) => {
                        crate::provider::effort::Effort::Named(inert_owned(name))
                    }
                    auto => auto,
                },
                ..settings
            }),
        // A number.
        next_image: hydration.next_image,
        keeps_fast_binding: hydration.keeps_fast_binding,
        // Enums this crate wrote, and a yes or a no.
        provider: hydration.provider,
        unauthenticated: hydration.unauthenticated,
        model_replaced: hydration.model_replaced,
        moved: hydration.moved.map(inert_owned),
        context_used: hydration.context_used,
        cut: hydration.cut,
    }
}

/// A request with its words made safe to show: the model is a settings file's,
/// what failed the provider's, and all of it any log's that is replayed. Each
/// is a part of one line, which none of them is long enough to push off it.
pub(crate) fn inert_call(call: crate::session::ModelCall) -> crate::session::ModelCall {
    use crate::session::{CallEnd, ModelCall, Resent};
    let clean = |text: String| {
        let line = crate::output::safe_one_line(&sanitize::mask(&text), 256);
        sanitize::terminal_safe(&line)
    };
    ModelCall {
        provider: clean(call.provider),
        model: clean(call.model),
        served_by: call.served_by.map(clean),
        generation_id: call.generation_id.map(clean),
        end: match call.end {
            CallEnd::Answered { finish, on_try } => CallEnd::Answered {
                finish: clean(finish),
                on_try,
            },
            CallEnd::Failed {
                failure,
                detail,
                retry_after_s,
                resent,
            } => CallEnd::Failed {
                failure: clean(failure),
                detail: detail.map(clean),
                retry_after_s,
                resent: resent.map(|resent| Resent {
                    cause: clean(resent.cause),
                    ..resent
                }),
            },
            end => end,
        },
        ..call
    }
}

/// One listed session with its text made inert.
pub(crate) fn inert_session(
    session: super::session_picker::ListedSession,
) -> super::session_picker::ListedSession {
    super::session_picker::ListedSession {
        id: inert_owned(session.id),
        title: session.title.map(inert_owned),
        workspace: inert_owned(session.workspace),
        updated_at_ms: session.updated_at_ms,
        turns: session.turns,
    }
}

/// One replayed step with its text made inert, as the live event it stands
/// for would have been.
fn inert_step(step: super::hydration::HydratedStep) -> super::hydration::HydratedStep {
    use super::hydration::HydratedStep;
    match step {
        HydratedStep::Text(text) => HydratedStep::Text(sanitize::reply(&text)),
        HydratedStep::ToolStart { id, shown } => HydratedStep::ToolStart {
            id: inert_owned(id),
            shown: spelled_shown(shown),
        },
        HydratedStep::ToolResult {
            id,
            ok,
            outcome,
            changes,
            end,
        } => HydratedStep::ToolResult {
            id: inert_owned(id),
            ok,
            outcome,
            changes,
            end: crate::tools::row::End {
                reason: end.reason.as_deref().map(spelled_reason),
                ..end
            },
        },
        // A saved document's questions and answers, as the panel's own
        // entries would have crossed: the rows that show them tame them again
        // (`super::question`'s `resolution_rows`).
        HydratedStep::Answered { id, answers } => HydratedStep::Answered {
            id: inert_owned(id),
            answers: answers
                .into_iter()
                .map(|saved| crate::tools::question::SavedAnswer {
                    question: inert_owned(saved.question),
                    answer: inert_owned(saved.answer),
                })
                .collect(),
        },
        HydratedStep::Asked { id } => HydratedStep::Asked {
            id: inert_owned(id),
        },
        HydratedStep::Called(call) => HydratedStep::Called(Box::new(inert_call(*call))),
        HydratedStep::Feedback(text) => HydratedStep::Feedback(inert_owned(text)),
        HydratedStep::Steer(text) => HydratedStep::Steer(inert_owned(text)),
    }
}

/// Keep native argument and command tab stops. Mask complete values before
/// the full transcript spells, wraps or clips the resulting display copy.
fn display_detail(mut detail: super::full_transcript::Detail) -> super::full_transcript::Detail {
    use super::full_transcript::Detail;
    let clean = |text: &mut String| *text = sanitize::reply(text);
    match &mut detail {
        Detail::Arguments(args) => {
            for arg in args {
                if sanitize::secret_key(&arg.name) && !arg.value.is_empty() {
                    arg.value = sanitize::REDACTED.into();
                } else {
                    clean(&mut arg.value);
                }
                clean(&mut arg.name);
            }
        }
        Detail::Command { output, status } => {
            clean(output);
            if let Some(status) = status {
                clean(status);
            }
        }
        Detail::Result(text) => clean(text),
        Detail::At(_) => {}
        Detail::Change(diff) => {
            clean(&mut diff.before);
            clean(&mut diff.after);
        }
    }
    detail.made_inert()
}

fn display(text: String) -> String {
    sanitize::reply(&text)
}

/// Why a call failed, as its row quotes it after its argument, which it can
/// quote back.
fn spelled_reason(reason: &str) -> String {
    sanitize::terminal_safe(&super::toolgroup::flattened(&sanitize::mask(reason)))
}

/// A call's argument as its own row spells it (`super::toolgroup::spelled`:
/// fx's `encodeTerminalSafe`, a command's line breaks one space first): what
/// that row and Ctrl-O's heading show, with nothing in it a terminal obeys or
/// that reorders the row. Spelled here rather than blanked, because a blank
/// is a space no row can name again; and spelled again by the row unchanged.
fn spelled_shown(shown: Shown) -> Shown {
    use crate::tools::row::About;
    let presentation = shown.presentation;
    let spell = |text: &str| sanitize::terminal_safe(&sanitize::mask(text));
    let about = match (shown.about, &shown.target) {
        // Read again out of a command that a secret was masked in: a secret is
        // told by the words around it, and a step has none of them.
        (about @ About::Command { .. }, Some(command)) => {
            let masked = sanitize::mask(command);
            let about = if *masked == **command {
                about
            } else {
                About::command(&masked)
            };
            match about {
                About::Command { steps, key } => About::Command {
                    steps: steps.spelled(spell),
                    key,
                },
                other => other,
            }
        }
        (About::Folder(folder), _) => About::Folder(spell(&folder)),
        (About::Mcp(words), _) => About::Mcp(spell(&words)),
        (about, _) => about,
    };
    Shown {
        presentation,
        about,
        target: shown.target.map(|target| {
            sanitize::terminal_safe(&super::toolgroup::spelled(
                &sanitize::mask(&target),
                presentation,
            ))
        }),
    }
}

/// What asked the runtime for the catalog ([`TurnControl::Catalog`]): which
/// of upstream's triggers, if any, and whether the band waits on the answer --
/// it says `Loading models…` or `loading models...` until one comes -- or lists
/// what it holds meanwhile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CatalogAsk {
    /// `None`: none of upstream's triggers, so no refresh and no retry starts
    /// for it -- only the first load nothing has made ([`Self::TOLD`]).
    pub(crate) trigger: Option<crate::provider::model::LoadTrigger>,
    /// The band waits on an answer: one is told even when no read starts.
    pub(crate) awaited: bool,
}

impl CatalogAsk {
    /// `/model`'s menu opening over nothing it can list, waiting on the
    /// answer.
    pub(crate) const MENU: Self = Self {
        trigger: Some(crate::provider::model::LoadTrigger::PickerOpen),
        awaited: true,
    };
    /// `/model`'s menu opening over the rows it lists meanwhile.
    pub(crate) const REVALIDATE: Self = Self {
        trigger: Some(crate::provider::model::LoadTrigger::PickerOpen),
        awaited: false,
    };
    /// A submitted prompt or steer, a frame of the column over rows it
    /// lists, a resume or a fork: upstream's activity
    /// (`noteModelCatalogActivity`, `src/main.zig:1201`, `:1255`;
    /// `modelCompletions` -> `ensureModelCache`, `:2167-2169`;
    /// `startResumedSessionWarmup`, `app_session_runtime.zig:2065`, `:2123
    /// @481104fd`).
    pub(crate) const ACTIVITY: Self = Self {
        trigger: Some(crate::provider::model::LoadTrigger::Activity),
        awaited: false,
    };
    /// A frame of the inline column over nothing it can list, waiting on the
    /// answer.
    pub(crate) const AWAITED: Self = Self {
        trigger: Some(crate::provider::model::LoadTrigger::Activity),
        awaited: true,
    };
    /// `/settings`' rows, `/fast` or `/ultrafast` over nothing they can
    /// decide by, waiting on the answer and **starting no refresh and no
    /// retry**: upstream's read the capabilities its cache holds and load
    /// nothing (`settingsCatalogSnapshot` -> `resolvedModelCapabilities`,
    /// `app_commands.zig:3230-3246`, `src/main.zig:2060-2066@481104fd`;
    /// `handleFast`'s `resolveForApp`, `session_commands.zig:827`). The
    /// answer they wait for is the first load the runtime owes at launch and
    /// on a provider switch, as upstream's warmup is -- which this ask may
    /// start itself, over a selector nothing has read yet
    /// (`super::worker`'s `trigger_over`).
    pub(crate) const TOLD: Self = Self {
        trigger: None,
        awaited: true,
    };
}

/// What the UI tells a turn that is already running.
///
/// Unbounded and drained mid-turn: an answer to a question the turn is blocked
/// on cannot be made to wait for the turn to finish, and a UI that blocked
/// while telling the runtime to stop would be a UI that cannot stop it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TurnControl {
    /// The user answered an approval request.
    ///
    /// Carries the id the question was asked under, for the same reason
    /// [`Self::QuestionAnswer`] does: the prompter takes it only when it is its
    /// own, and consumes anything else rather than leaving it for the next
    /// question to inherit as though it had been typed at that one.
    Answer {
        id: super::approval_readiness::ApprovalId,
        answer: ApprovalAnswer,
        /// The amendment typed at the draft for `answer`, if there was one.
        ///
        /// The other side's draft is discarded at submit and never travels, and
        /// neither does the one belonging to a refusal the user bailed out of
        /// with Escape ([`super::approval_amendment::Drafts::submit`]). It is
        /// **context, not authority**: nothing downstream reads it to widen,
        /// narrow or re-key a grant, and the call that runs is the call that
        /// was judged (`crate::permission::ApprovalResponse`).
        feedback: Option<String>,
    },
    /// The user answered every question of one batch, in entry order.
    ///
    /// Carries the id the batch was asked under, because this channel has no
    /// other way to tell an answer to *this* question from one the user typed at
    /// a question the turn has since given up on: the answer is applied only by
    /// a requester that is still waiting for that id, and discarded otherwise
    /// (`super::worker`, Task 5's requester).
    QuestionAnswer {
        id: super::question::QuestionId,
        answers: Vec<String>,
    },
    /// The user refused a batch. **Not a denial of anything**: the tool mints no
    /// authority, and what the model reads back is its own cancellation
    /// sentinel.
    QuestionCancelled { id: super::question::QuestionId },
    /// Stop this turn, and drop what was queued behind it. The session
    /// continues.
    ///
    /// `through` is how many submissions the UI had made when the key was
    /// pressed, and it is what keeps the second half of that sentence honest
    /// across two channels. The UI writes this message and goes on painting;
    /// the runtime may not read it for another turn's worth of time, and in
    /// that window the user can type a **new** prompt onto the work channel. A
    /// cancellation that simply emptied the queue would eat it -- the interrupt
    /// would silently swallow the question the user asked *after* deciding to
    /// stop, which is the one they most certainly meant. Work submitted through
    /// this count is dropped; anything past it is a new intention and runs.
    Cancel { through: usize },
    /// `/model`'s change of model or effort ([`ModelChange`]).
    ///
    /// **A control message rather than work**, for the reason [`Self::Reset`]
    /// is one: as work it took a place in the queue, so a model chosen while a
    /// turn ran and a prompt waited was refused as busy -- and upstream
    /// applies it at once (`setResolvedModel`, `session_commands.zig:1168-1190`)
    /// and says `Next turn will use` while a turn is still streaming. Here it
    /// costs no place and is never refused: between turns it is applied when
    /// it is read, and while work runs it is put aside -- by the turn loop, or
    /// by a prompter parked on a question, which **does not** answer the
    /// question with it (`super::approval::ControlChannel::defer`) -- and
    /// applied the moment that work has said its last word, before anything
    /// queued behind it is taken. An interrupt does not drop it: it is not a
    /// piece of work, and the turn after the interrupt is the one it was for.
    Model(ModelChange),
    /// `/fast` and `/ultrafast on|off` ([`SpeedChange`]): a control message
    /// for [`Self::Model`]'s reasons, put aside while work runs and applied
    /// between turns in the order it came with any model change.
    Speed(SpeedChange),
    /// `/undo` ([`crate::tools::mutate::undo_through`]), answered with
    /// [`UiEvent::Undone`].
    ///
    /// **A control message rather than work**, for the reason [`Self::Model`]
    /// is one: as work it would take a place in the queue and be refused as
    /// busy behind a waiting prompt, and upstream never refuses it
    /// (`commandUndoLast`, `app_commands.zig:1242-1290`, runs from the
    /// command handler whatever the worker is doing). Between turns it is done
    /// when it is read. While work runs it is put aside and done the moment
    /// that work has said its last word (`super::approval::ControlChannel::defer_undo`)
    /// -- **not at once, as upstream's is**: the files a running turn is
    /// changing are the runtime thread's to change, and an undo there,
    /// between one call's commit and the next call's read, is exactly the
    /// interleaving a single thread exists to rule out.
    ///
    /// **What it takes back is decided at the keystroke all the same.**
    /// `through` is the journal's position when the key was pressed
    /// ([`crate::tools::undo::Mark::now`], read on the UI thread), and the
    /// undo takes back the newest change at or before it -- the one upstream's
    /// would have -- whatever the turn has committed since. A later change to
    /// the same file makes it `Could not undo` rather than a restore that
    /// discards that change.
    Undo { through: crate::tools::undo::Mark },
    /// `/rename <title>`, the title already validated
    /// (`crate::session::validate_title`): the shell has titled the window, as
    /// upstream caches the title before it writes (`renameActiveSession`,
    /// `app_session_runtime.zig:3807`). The runtime writes it into the
    /// conversation's session -- at once between turns; while work runs, put
    /// aside like [`Self::Undo`] (`super::approval::ControlChannel::defer_rename`)
    /// and written the moment that work has said its last word, the log being
    /// the running turn's until then.
    ///
    /// Upstream says one thing per rename, what became of the write
    /// (`handleRenameCommand`, `app_commands.zig:3815-3858`). `announced` is
    /// whether the shell has said `renamed to "…"` already -- it does while
    /// work runs, where upstream's notice comes at once and this write
    /// cannot -- and the runtime answers a write that worked only when it has
    /// not ([`UiEvent::Renamed`]), and one that did not always
    /// ([`UiEvent::RenameUnsaved`]).
    ///
    /// **A control message rather than work**, for [`Self::Undo`]'s reasons,
    /// and for one of its own: it is ordered with [`Self::Reset`] on one
    /// channel, so a title typed before a `/new` is the session the reset
    /// drops and one typed after it is the session the reset starts.
    Rename { title: String, announced: bool },
    /// One of upstream's model-cache triggers ([`CatalogAsk`]): `/model`'s
    /// menu opening, a submitted prompt, a frame of the inline column, or a
    /// resume or a fork -- or an ask with none, `/settings`' and the speed
    /// commands' ([`CatalogAsk::TOLD`]), which starts only the first load
    /// nothing has made. The runtime reads the configured provider's catalog
    /// when that trigger is due -- a first load, a failure past its backoff,
    /// rows the menu last read five seconds ago or that are five minutes old,
    /// rows whose refresh failed in a way asking again could change, past its
    /// hold, and any of them at a reading earlier than the last read's start
    /// (`crate::provider::model::LoadTrigger`) -- and tells the answer the
    /// moment it arrives ([`UiEvent::CatalogLoaded`],
    /// [`UiEvent::CatalogUnread`], [`UiEvent::CatalogRefreshFailed`]);
    /// otherwise it tells the catalog as it holds it, when the band waits on
    /// an answer, and nothing when it does not.
    ///
    /// **A control message rather than work**, because upstream's is not
    /// queued behind anything: the trigger starts the load on a thread of its
    /// own at once, a turn streaming or not (`revalidateModelCache` from
    /// `openModelMenu`, `src/core/app/app_input_runtime.zig:1897-1902
    /// @481104fd`; `startWarmup`, `src/core/app/model_cache_runtime.zig:
    /// 519-551`), and the open menu is refreshed when it lands
    /// (`pollLoadTransition`, `:745-760`). The read is a task beside whatever
    /// the runtime is doing ([`crate::provider::model::CatalogReader`]), so
    /// the socket is still not the UI thread's.
    Catalog(CatalogAsk),
    /// `/clear`, `/new` and `/reset`: everything [`Self::Cancel`] does, and
    /// then the conversation is dropped -- the recorder closed, the tool
    /// context's grants and read proofs with it -- so the next prompt opens a
    /// new session. The runtime says so with [`UiEvent::Fresh`].
    ///
    /// **A control message rather than work**, which is upstream's "cancel
    /// first, then apply once the worker is idle"
    /// (`decideLiveSessionTransition`, `app_session_runtime.zig:137-170`) in
    /// this channel's terms. As work it would take a place in the queue, so a
    /// reset typed behind a turn and a waiting prompt would have nowhere to go
    /// -- and a prompt typed straight after one would be refused while the
    /// cancelled turn was still unwinding. Here it is never refused and costs
    /// no place: the turn it reaches is stopped, the drop is made the moment
    /// that turn has sent its conclusion and before anything else is taken,
    /// and a prompt submitted after it -- past `through` -- runs in the new
    /// conversation.
    Reset { through: usize },
    /// Stop this turn and end the session.
    Shutdown,
}

/// One `/model` change, as the band asks for it ([`TurnControl::Model`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModelChange {
    /// The model: the id itself when [`Self::announced`] is set -- a row the
    /// picker or the menu named, an id the explicit form spelled, a query the
    /// band resolved against the rows it holds
    /// (`crate::provider::model::resolve_in_order`) -- and otherwise the query
    /// as typed, which the selector resolves against the catalog it holds or
    /// loads (`super::worker`'s `change_model`).
    pub(crate) name: String,
    /// The reasoning effort chosen with it, by the effort column or the
    /// explicit form, for a model the catalog lists levels for. `None` leaves
    /// the session's effort as it is -- upstream's router form changes only
    /// the model (`setResolvedModel`), and a model with no levels takes none
    /// (`selectModelFromPicker`, `session_commands.zig:886-915`).
    pub(crate) effort: Option<crate::provider::effort::Effort>,
    /// Chosen in a picker -- the column, the menu or the explicit form --
    /// rather than typed as a query: what upstream's settings line names the
    /// change (`model picker` against `model`, `session_commands.zig:914`, `:1187`).
    pub(crate) picker: bool,
    /// The band has already said `Switched to` or `Next turn will use` for
    /// it, because it knew the id. Upstream says so the moment the change is
    /// made; a change the band could not resolve is announced by the runtime's
    /// answer instead.
    pub(crate) announced: bool,
    /// A turn was running, or waiting to, when it was asked for.
    pub(crate) next_turn: bool,
    /// The speed the picker's third column or the explicit form's third word
    /// chose. `None` from a picker is upstream's "the Fast mode the session is
    /// in, no Ultra" (`selectModelFromPicker(…, app.fast_mode, false)`); a
    /// query ignores it, and turns both off when the model changes
    /// ([`crate::provider::effort::TurnSettings::after_query`]).
    pub(crate) speed: Option<crate::provider::effort::Speed>,
    /// The provider the change was chosen under. A change put aside while a
    /// `/provider` switch ran is applied to **that** provider's preference
    /// and not to the provider the switch left in force (`super::worker`'s
    /// `change_model`).
    pub(crate) provider: crate::provider::ProviderId,
    /// The effort alone: `/settings`' `Reasoning effort` row, which keeps the
    /// model and leaves the runtime nothing to select, load or write
    /// (`selectEffortFromSettings`, `session_commands.zig:882-884`) -- the band
    /// has written `effort` itself and said so. Carried as a model change so
    /// it waits behind a running turn exactly as one does, and keeps its place
    /// among them.
    pub(crate) effort_only: bool,
}

/// `/fast` or `/ultrafast on|off`, as the band decided it
/// ([`TurnControl::Speed`]).
///
/// **The switches as they are to be**, not the command: the decision --
/// whether the model offers the mode, which switch the other turns off -- is
/// made on the band, where the catalog rows and the announcement are, by the
/// one rule ([`crate::provider::effort::TurnSettings::after_fast`] and
/// [`crate::provider::effort::TurnSettings::after_ultrafast`]). The runtime
/// applies, records and saves it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SpeedChange {
    pub(crate) fast: bool,
    pub(crate) ultrafast: bool,
    /// Upstream's label for the write (`fast` or `ultrafast`,
    /// `session_commands.zig:790`, `:849`), which is what a failed save says.
    pub(crate) topic: &'static str,
    /// The provider the band decided it under: a change a `/provider` switch
    /// overtook is dropped, because the switches go off with the model.
    pub(crate) provider: crate::provider::ProviderId,
}

/// What the UI asks the runtime to do next.
///
/// Capacity [`super::worker::WORK_LIMIT`] -- two -- because that is what the
/// session holds: the turn in flight, and one prompt waiting behind it. The
/// channel is that deep rather than one deep so the two numbers cannot
/// disagree: a permit is freed the instant the runtime **takes** an item, which
/// is where a turn begins rather than where it ends
/// (`super::worker::WorkHandle::outstanding`), so a one-deep channel would
/// accept or refuse a second prompt depending on whether the runtime had got
/// round to picking the first one up. Past those two the submission is refused
/// where the user can read it. The waiting one is never a surprise, because the
/// band says `queued 1` for as long as it is there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TurnWork {
    /// Only an explicitly typed goal command enters this path. What a task
    /// holds goes with it, as an [`Self::Attached`] prompt's does.
    Goal {
        action: crate::goal::Action,
        images: Vec<crate::image::Image>,
        skills: Vec<crate::skills::Binding>,
    },
    /// Run a turn on this prompt.
    Submit(String),
    /// Run a turn on this prompt and the images its `[Image #N]` name, in the
    /// order they were attached.
    ///
    /// A variant of its own rather than a field on [`Self::Submit`]: a prompt
    /// with nothing attached is the case every other surface and test sends,
    /// and it stays the one-word value it always was.
    Attached {
        prompt: String,
        images: Vec<crate::image::Image>,
        /// The skills its `$` tokens bound, each to the exact directory the
        /// composer chose (`crate::skills::Binding`), in the order they stand.
        skills: Vec<crate::skills::Binding>,
    },
    /// Switch to this provider: prepare, commit, reload, swap.
    ///
    /// A piece of *work* rather than a control message like `/model`'s
    /// ([`TurnControl::Model`]): it performs network I/O, it writes a file, and it replaces the
    /// configuration, the bundle and the conversation together. None of that may
    /// happen under a running turn, and none of it may happen on the thread
    /// holding the terminal.
    Setup(crate::provider::ProviderId),
    /// List the saved sessions a `/resume` picker offers
    /// ([`UiEvent::Sessions`]). Work because it reads the store, which the
    /// thread holding the terminal does not.
    Sessions,
    /// Ask the question the session was left at again, and go on with its turn
    /// (`crate::session::store::left`). The runtime's own, once a session it
    /// has opened was left so: nobody submits it.
    AskAgain,
    /// Make the saved session with this id the conversation
    /// ([`UiEvent::Resumed`], or [`UiEvent::ResumeFailed`]). Work rather than
    /// control because it must happen *between* turns: the picker that asks
    /// for it is refused while one runs, and the conversation it replaces is
    /// one a turn would be writing into.
    Resume(String),
    /// The same for a session of another folder, which [`Self::Resume`]
    /// refuses: the person was asked, and it is opened here.
    ResumeHere(String),
    /// Read the prompts a `/fork` can start before
    /// ([`UiEvent::ForkPoints`]). Work rather than control for
    /// [`Self::Sessions`]' reason, and because the answer is about the
    /// conversation the queue has reached: a prompt typed before it is in it.
    ForkPoints,
    /// Fork the conversation there and make the fork the conversation
    /// ([`UiEvent::Forked`], or [`UiEvent::ForkFailed`]):
    /// `crate::session::SessionStore::fork`, then [`Self::Resume`]'s switch.
    /// Work for that one's reason.
    Fork(crate::session::ForkAt),
    /// Fork the saved session with this id, which another xfx has open, and
    /// make the fork the conversation: [`UiEvent::Forked`], or
    /// [`UiEvent::ResumeFailed`] naming the session, or the fork when that one
    /// works in another folder. Work for [`Self::Resume`]'s reason.
    ForkSaved(String),
    /// Make one `/workspace` change ([`UiEvent::Workspace`]).
    ///
    /// Work rather than control because it changes the scope a turn's tools
    /// run in, so it must land **between** turns -- upstream refuses it while
    /// anything runs or waits (`tryBeginWorkspaceMutation`,
    /// `app_commands.zig:219-222`), and so does the band before it sends one --
    /// and because a prompt typed after it must run in the scope it made: the
    /// queue is what orders the two. It writes the profile, which the thread
    /// holding the terminal does not wait on.
    Workspace(crate::workspace::access::Action),
    /// `/compact`: compact the conversation, between turns. Work because it
    /// asks the model for notes and writes the session's log; answered with
    /// [`UiEvent::Compaction`] updates.
    Compact,
}

/// The session's cancellation: an awaitable token and the atomic the transport
/// polls, written in a fixed order.
///
/// Cloning shares both -- there is one cancellation per session, and a clone is
/// another handle on it rather than another cancellation.
#[derive(Debug, Clone)]
pub(crate) struct Cancellation {
    /// `gateway`'s flag, handed to each turn's `TurnRequest`. Not awaitable,
    /// which is the entire reason the token below exists beside it.
    mirror: CancelToken,
    /// The session's root. Each turn awaits a child of it, so cancelling the
    /// session cancels whatever turn is running with it.
    root: CancellationToken,
}

impl Cancellation {
    pub(crate) fn new(mirror: CancelToken) -> Self {
        Self {
            mirror,
            root: CancellationToken::new(),
        }
    }

    /// A handle on the session's root, for a producer that has to await it.
    pub(crate) fn token(&self) -> CancellationToken {
        self.root.clone()
    }

    /// `gateway`'s flag, for a conversation bound before any turn has begun.
    ///
    /// The same flag every [`Cancellation::turn`] hands its turn, so a tool
    /// context made from it is stopped by the same keystroke as one
    /// `worker`'s `ready` made from a turn's.
    pub(crate) fn mirror(&self) -> CancelToken {
        self.mirror.clone()
    }

    /// Ends the session's work: the mirror first, then the token.
    pub(crate) fn cancel(&self) {
        self.cancel_between(|| {});
    }

    /// [`cancel`](Self::cancel), with [`stop`]'s seam exposed.
    fn cancel_between(&self, between: impl FnOnce()) {
        stop(&self.mirror, &self.root, between);
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.root.is_cancelled()
    }

    /// The cancellation for one turn: a fresh child token, and the mirror reset.
    ///
    /// The mirror is reset before the child is taken, and the child is then
    /// asked whether it was born cancelled -- which is what a turn beginning
    /// after a shutdown is. Nothing here clears the *session's* cancellation:
    /// a cancelled root stays cancelled, and every child of it is cancelled
    /// from birth.
    pub(crate) fn turn(&self) -> TurnCancel {
        self.mirror.reset();
        let token = self.root.child_token();
        if token.is_cancelled() {
            self.mirror.cancel();
        }
        TurnCancel {
            mirror: self.mirror.clone(),
            token,
        }
    }
}

/// One turn's half of the session's cancellation.
#[derive(Debug, Clone)]
pub(crate) struct TurnCancel {
    /// Handed to the turn's `TurnRequest`, which is what the provider and the
    /// SSE decode poll.
    pub(crate) mirror: CancelToken,
    /// What this turn's producers await. A child, so the session's own
    /// cancellation reaches it, and only this turn's so that cancelling a turn
    /// does not end the session.
    pub(crate) token: CancellationToken,
}

impl TurnCancel {
    /// Stops this turn and nothing else, in the session's own order.
    pub(crate) fn cancel(&self) {
        self.cancel_between(|| {});
    }

    /// [`cancel`](Self::cancel), with [`stop`]'s seam exposed.
    fn cancel_between(&self, between: impl FnOnce()) {
        stop(&self.mirror, &self.token, between);
    }
}

/// Ends one cancellation pair, in the order the topology fixes.
///
/// **The mirror first, then the token.** A task parked in [`send_ui`] is woken
/// *by* the token and the first thing it does is stop; anything it reads on the
/// way out -- including `gateway`'s own flag, which the transport polls between
/// reads -- must already agree that this work is over.
///
/// **And the mirror again, after the token.** The leading write leaves a window
/// open: [`Cancellation::turn`] *resets* the mirror, so a turn that starts
/// inside this call -- after the mirror was set, before the token was -- would
/// take a child that is not yet cancelled, reset the flag on its way past, and
/// leave a cancelled session with a flag that says it is running. The transport
/// would keep streaming until the next event's send failed. Writing the flag
/// again after the token means every interleaving ends with the two agreeing.
///
/// `between` is how that interleaving is *demonstrated* rather than argued
/// about; production passes a closure that does nothing.
fn stop(mirror: &CancelToken, token: &CancellationToken, between: impl FnOnce()) {
    mirror.cancel();
    between();
    token.cancel();
    mirror.cancel();
}

/// Why a producer stopped.
///
/// Two reasons rather than one flag, told apart where they happen: reading the
/// token afterwards to decide would be a second look at a value that can change
/// between the two, and the caller turns them into two different `io::Error`s.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Stopped {
    /// The turn was cancelled.
    Cancelled,
    /// The UI is gone -- the receiver was dropped.
    UiGone,
}

/// Hands one event to the UI, waiting for a permit, unless the turn ends first.
///
/// `biased`, so a cancelled turn stops even when there is room: the alternative
/// is a race in which a cancellation and a free permit arrive together and the
/// event wins half the time, which is a test that passes half the time.
pub(crate) async fn send_ui(
    events: &Sender<UiEvent>,
    cancel: &CancellationToken,
    event: UiEvent,
) -> Result<(), Stopped> {
    send_prepared(events, cancel, event.made_inert()).await
}

async fn send_prepared(
    events: &Sender<UiEvent>,
    cancel: &CancellationToken,
    event: UiEvent,
) -> Result<(), Stopped> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(Stopped::Cancelled),
        result = events.send(event) => result.map_err(|_| Stopped::UiGone),
    }
}

/// Hands the UI the event that ends a turn. **Not cancellable, on purpose.**
///
/// This is the acknowledgement the UI's drain loop is waiting for, and
/// cancellation is usually the reason it is being sent -- selecting it against
/// the token would abandon the send exactly when it matters and leave the UI
/// draining until its deadline. It is bounded instead by that deadline: the UI
/// drops the receiver when it expires, which resolves this send as an error
/// that there is nothing left to do about.
pub(crate) async fn send_terminal(events: &Sender<UiEvent>, event: UiEvent) {
    let _ = events.send(event.made_inert()).await;
}

/// [`send_terminal`] for a caller that cannot await: the event goes now if the
/// channel has room for it, and says whether it went. One that did not is the
/// caller's to send again with [`send_terminal`].
pub(crate) fn try_send_terminal(events: &Sender<UiEvent>, event: UiEvent) -> bool {
    events.try_send(event.made_inert()).is_ok()
}

/// Drives `future` to completion on the calling thread.
///
/// The two synchronous seams the turn machine owns -- `output::EventSink` and
/// `permission::ApprovalPrompter`, both defined outside this module -- have to
/// reach an async channel. `tokio::sync::mpsc::Sender::blocking_send` is not
/// the answer: called from inside a runtime it **panics** rather than applying
/// backpressure. Polling the real future here instead keeps every property the
/// awaited producer has -- cancellation wins by wakeup, order is preserved,
/// nothing is dropped, and the socket is not polled while the thread is parked,
/// which is exactly the backpressure the decode should feel.
pub(crate) fn park_on<F: Future>(future: F) -> F::Output {
    struct Unpark {
        thread: std::thread::Thread,
        /// Whether a wakeup has arrived and not yet been acted on.
        ///
        /// **Not** what saves a wakeup that lands before the park.
        /// `Thread::unpark` leaves a *token* on the thread and the next `park`
        /// consumes it and returns at once, so that case is the standard
        /// library's guarantee and holds with or without this flag -- replacing
        /// the loop below with one bare `park()` fails no test, and was run as
        /// such. What the flag is for is the other direction: `park` may return
        /// **spuriously**, having been given no token at all, and the flag is
        /// how the loop tells that apart from a real wakeup and re-parks
        /// instead of re-polling a future nothing has moved.
        woken: AtomicBool,
    }
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.wake_by_ref();
        }
        fn wake_by_ref(self: &Arc<Self>) {
            self.woken.store(true, Ordering::Release);
            self.thread.unpark();
        }
    }

    let mut future = std::pin::pin!(future);
    let unpark = Arc::new(Unpark {
        thread: std::thread::current(),
        woken: AtomicBool::new(false),
    });
    let waker = Waker::from(Arc::clone(&unpark));
    let mut context = Context::from_waker(&waker);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }
        // `park` may return without a wakeup at all, so the flag rather than
        // the return is what says the future is worth polling again.
        while !unpark.woken.swap(false, Ordering::AcqRel) {
            std::thread::park();
        }
    }
}

/// Editable text and metadata keep the existing one-cell replacement for
/// terminal controls. Normalize CRLF, spell a bare CR and invisible marks.
/// Model replies instead pass through [`sanitize::reply`] before Markdown.
pub(crate) fn inert(text: &str) -> Cow<'_, str> {
    let flattened: Cow<'_, str> = if text.chars().any(obeyed) {
        Cow::Owned(
            text.chars()
                .map(|c| if obeyed(c) { ' ' } else { c })
                .collect(),
        )
    } else {
        Cow::Borrowed(text)
    };
    // Keep the historical whitespace projection for callers that edit
    // text, but never pass through invisible direction and tag characters.
    match sanitize::spelled(&flattened, true) {
        Cow::Borrowed(_) => flattened,
        Cow::Owned(s) => Cow::Owned(s),
    }
}

/// [`inert`], keeping the allocation the caller already made when there is
/// nothing to change.
fn inert_owned(text: String) -> String {
    match inert(&text) {
        Cow::Borrowed(_) => text,
        Cow::Owned(cleaned) => cleaned,
    }
}

/// Whether the terminal would act on this character rather than draw it.
fn obeyed(character: char) -> bool {
    character.is_control() && character != '\n' && character != '\r'
}

/// `text` in pieces, none of them longer than [`DELTA_SLICE`].
///
/// Cut only where a terminal can be cut -- never inside a grapheme cluster,
/// never inside an escape sequence -- so a piece is a thing that can be written
/// on its own. A sequence that would have straddled a boundary is pushed whole
/// into the next piece, which makes that piece's predecessor shorter than the
/// ceiling rather than making anything longer than it.
///
/// One piece, borrowed, for everything that already fits: dividing is the rare
/// case and it should cost the common one nothing.
/// # The one unit that is bigger than a slice
///
/// A grapheme cluster and an escape sequence are **indivisible and have no
/// maximum size** (`super::pacer::unit_at` says why, and says that
/// `super::input`'s 32-byte cap is the keyboard's rather than the provider's).
/// So a text can begin with a single unit larger than [`DELTA_SLICE`], and
/// three things could be done about it: split it, hand it over whole as an
/// oversized piece, or make no progress at all.
///
/// **Ruled: it is handed over whole**, and the bound for that text becomes
/// `PACED_BACKLOG + max(DELTA_SLICE, that unit)`. Splitting is what this used
/// to do and it is the worst of the three: the halves of a cut sequence are two
/// fragments, and the second one is printable text nobody wrote -- the exact
/// defect the render layer was fixed for, reintroduced at the ingress. Making
/// no progress is a hang. Atomicity and progress are the two things worth more
/// than the bound here, and the corner is degenerate by construction: sixty-four
/// kilobytes of parameter bytes is not a colour any terminal will honour, and
/// nothing that is really one glyph is that long. The bound is exact for every
/// input that is not that.
pub(crate) fn slices(text: &str) -> Vec<&str> {
    if text.len() <= DELTA_SLICE {
        return vec![text];
    }
    let mut pieces = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let fits = super::pacer::cut(rest, DELTA_SLICE, super::pacer::Unfinished::Take);
        // Zero means the very first unit is longer than a whole slice. It goes
        // whole, per the ruling above -- and `unit_at` answers at least one
        // byte for any non-empty text, so the loop cannot fail to advance.
        let end = if fits == 0 {
            super::pacer::unit_at(rest, super::pacer::Unfinished::Take)
        } else {
            fits
        };
        let (piece, tail) = rest.split_at(end.clamp(1, rest.len()));
        pieces.push(piece);
        rest = tail;
    }
    pieces
}

/// The turn machine's event sink, writing to the UI's channel.
///
/// The turn calls this from a `fn`, inside the runtime, on the worker thread;
/// [`park_on`] is what makes that legal.
pub(crate) struct UiEventSink {
    events: Sender<UiEvent>,
    /// This turn's token, not the session's: a cancelled turn stops streaming
    /// into a session that is still alive.
    cancel: CancellationToken,
    reply: sanitize::ReplyStream,
}

impl UiEventSink {
    pub(crate) fn new(events: Sender<UiEvent>, cancel: CancellationToken) -> Self {
        Self {
            events,
            cancel,
            reply: sanitize::ReplyStream::default(),
        }
    }
}

/// The `UiEvent` a turn event becomes, or `None` for the ones the UI must not
/// be told twice.
///
/// `Final` and `Error` are the turn's conclusion, emitted here by
/// `agent::machine` (`machine.rs:849-860`) *and* returned from the same call as
/// a `Result` the worker turns into exactly one `UiEvent::TurnEnded`. Sending
/// one from here as well would put two conclusions on the channel, and the
/// drain loop stops at the first -- before the worker has published its session
/// log. `Final`'s text is the deltas already streamed, concatenated, so nothing
/// is lost by dropping it; `Error`'s message is `err.to_string()`, which is the
/// same string the worker's `TurnEnded { failure }` carries. A `Final` that says
/// its answer was cut is a notice under that answer, which the conclusion does
/// not repeat.
fn translate(event: &Event) -> Option<UiEvent> {
    match event {
        // Handled by ReplyStream before this translation.
        Event::AssistantDelta { .. } => None,
        Event::AssistantRestarted { .. } => Some(UiEvent::Restarted),
        Event::ToolStart {
            call_id,
            tool,
            shown,
        } => Some(UiEvent::ToolStart {
            call_id: call_id.clone(),
            tool: tool.clone(),
            shown: shown.clone(),
        }),
        Event::ToolResult {
            call_id,
            tool,
            ok,
            outcome,
            changes,
            end,
            // The one line of `ask`'s; a row says why in its own few words.
            detail: _,
        } => Some(UiEvent::ToolResult {
            call_id: call_id.clone(),
            tool: tool.clone(),
            ok: *ok,
            detail: end.reason.clone().unwrap_or_default(),
            outcome: *outcome,
            changes: *changes,
            file: end.file.clone(),
        }),
        // Carried through, unlike `Final` and `Error`: nothing else on this
        // channel says it, and the worker's `TurnEnded` is about the turn
        // rather than about what the user said inside it.
        Event::ToolFeedback { call_id, text } => Some(UiEvent::ToolFeedback {
            call_id: call_id.clone(),
            text: text.clone(),
        }),
        Event::Final {
            finish_reason: Some(_),
            ..
        } => Some(UiEvent::CutShort),
        Event::Final { .. } | Event::Error { .. } => None,
    }
}

impl UiEventSink {
    /// Hands one event over, waiting for a permit.
    fn send(&mut self, event: UiEvent) -> io::Result<()> {
        self.send_prepared(event.made_inert())
    }

    fn send_reply(&self, ready: &str) -> io::Result<()> {
        // Slice the visible text only after the stream redactor has joined
        // fragments. Re-scanning slices would lose cross-cut context.
        if !ready.is_empty() {
            for piece in slices(ready) {
                self.send_prepared(UiEvent::Delta(piece.to_owned()))?;
            }
        }
        Ok(())
    }

    fn send_prepared(&self, event: UiEvent) -> io::Result<()> {
        match park_on(send_prepared(&self.events, &self.cancel, event)) {
            Ok(()) => Ok(()),
            // The two the turn machine already knows how to report: it takes
            // the sink's error as the turn's own (`machine.rs:1752-1766`), so the
            // kind is what a reader will be shown. An interrupted turn was
            // stopped on purpose; a broken pipe is a session that ended under
            // it.
            Err(Stopped::Cancelled) => {
                Err(io::Error::new(io::ErrorKind::Interrupted, TURN_CANCELLED))
            }
            Err(Stopped::UiGone) => Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the terminal session is gone",
            )),
        }
    }
}

impl EventSink for UiEventSink {
    fn emit(&mut self, event: &Event) -> io::Result<()> {
        // A withheld partial credential needs no permit, but cancellation
        // and a disconnected channel must still stop the producer promptly.
        if matches!(event, Event::AssistantDelta { text } if !text.is_empty()) {
            if self.cancel.is_cancelled() {
                return Err(io::Error::new(io::ErrorKind::Interrupted, TURN_CANCELLED));
            }
            if self.events.is_closed() {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "the terminal session is gone",
                ));
            }
        }
        // A final, error or tool event ends a run of deltas. The worker
        // sends the actual terminal event only once, after the journal.
        let ready = match event {
            Event::AssistantDelta { text } => self.reply.push(text),
            _ => self.reply.finish(),
        };
        self.send_reply(&ready)?;
        if let Some(event) = translate(event) {
            self.send(event)?;
        }
        Ok(())
    }

    /// Upstream's operational text, a line of the answer's block.
    fn remark(&mut self, sentence: &str) {
        let _ = self.send(UiEvent::Operational(format!("{sentence}\n")));
    }

    /// The two answers are one run of deltas here, with nothing drawn between
    /// them, so their paragraphs are parted by one of its own.
    fn answer_follows(&mut self) -> io::Result<()> {
        self.emit(&Event::AssistantDelta {
            text: crate::goal::BETWEEN_ANSWERS.to_string(),
        })
    }

    /// The row that counts down to the next try, told as the event it is drawn
    /// from.
    ///
    /// Through the same permit every other event waits for, and its failure
    /// dropped: a turn that was cancelled or a UI that is gone is told so by
    /// the wait and the next emit, and this hook changes nothing about either
    /// ([`EventSink::resending`]).
    fn resending(&mut self, resend: &crate::output::Resend<'_>) {
        let _ = self.send(UiEvent::Retrying {
            cause: resend.cause(),
            attempt: resend.attempt,
            wants_model: resend.refused.is_some(),
            delay: resend.delay,
        });
    }

    /// Which of the band's steers the turn took.
    fn steered(&mut self, steers: &[crate::agent::Steer]) {
        let _ = self.send(UiEvent::Steered {
            ids: steers.iter().map(|steer| steer.id).collect(),
        });
    }

    fn reasoning(&mut self) {
        let _ = self.send(UiEvent::Reasoning);
    }

    /// Behind any text of the answer still held, which came before it.
    fn tool_written(&mut self, call_id: &str, shown: &Shown) {
        let ready = self.reply.finish();
        let _ = self.send_reply(&ready);
        let _ = self.send(UiEvent::ToolWritten {
            call_id: call_id.to_string(),
            shown: shown.clone(),
        });
    }

    /// The turn's out, for the activity row and the summary under the answer,
    /// through the same permit as the deltas it is counted beside -- so it
    /// arrives after the text of the request it settles and before the next
    /// one's. Its failure dropped, as the hook's contract says.
    fn output_tokens(&mut self, progress: crate::agent::tokens::Progress) {
        // Settled replaces the running estimate. Deliver any held tail
        // before that replacement and before the next steering card.
        if matches!(progress, crate::agent::tokens::Progress::Settled(_)) {
            let ready = self.reply.finish();
            let _ = self.send_reply(&ready);
        }
        let _ = self.send(UiEvent::Output(progress));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::io;
    use std::sync::mpsc as std_mpsc;
    use std::time::Duration;

    use tokio::sync::mpsc::Receiver;
    use tokio_util::sync::CancellationToken;

    /// The next event, or a failure. Never a suite that does not end: a change
    /// that stops sending must be a red test rather than a hang, which is what
    /// an unbounded `recv().await` on a channel whose sender is still alive
    /// would be.
    async fn next(events: &mut Receiver<UiEvent>) -> Option<UiEvent> {
        tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("the event never arrived")
    }

    use crate::gateway::CancelToken;
    use crate::output::{Event, EventSink};
    use crate::tui::frame::Band;
    use crate::tui::layout;
    use crate::tui::transcript::Transcript;

    #[test]
    fn park_on_returns_a_ready_value_without_a_runtime() {
        assert_eq!(park_on(async { 7 }), 7);
    }

    #[test]
    fn park_on_wakes_when_another_thread_completes_the_future() {
        let (tx, rx) = tokio::sync::oneshot::channel::<u8>();
        let sender = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            tx.send(9).expect("the receiver is parked");
        });
        assert_eq!(park_on(rx).expect("the sender ran"), 9);
        sender.join().expect("the sender thread");
    }

    #[test]
    fn park_on_does_not_sleep_through_a_wakeup_that_arrived_before_the_park() {
        // The wake happens *inside* the poll, on this very thread, before the
        // park is reached -- the hardest ordering for the executor and the one
        // a wrongly wired waker loses. It is `Thread::unpark`'s token that
        // carries it, not the `woken` flag (deleting the flag's loop fails
        // nothing; handing `park_on` a `Waker::noop` fails this), so what is
        // pinned here is that the future's own waker really is the one this
        // thread parks on. Run on a thread of its own with a bounded wait, so
        // the failure is a failure rather than a suite that never ends.
        struct WakesItselfOnce {
            polled: bool,
        }
        impl Future for WakesItselfOnce {
            type Output = u8;
            fn poll(mut self: std::pin::Pin<&mut Self>, context: &mut Context<'_>) -> Poll<u8> {
                if self.polled {
                    return Poll::Ready(5);
                }
                self.polled = true;
                context.waker().wake_by_ref();
                Poll::Pending
            }
        }

        let (done, parked) = std_mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(park_on(WakesItselfOnce { polled: false }));
        });
        assert_eq!(
            parked.recv_timeout(Duration::from_secs(5)),
            Ok(5),
            "the wakeup that arrived before the park was slept through"
        );
    }

    #[test]
    fn a_wait_is_the_rows_event_alone() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(UI_EVENTS);
        let mut sink = UiEventSink::new(tx, CancellationToken::new());
        let error = crate::gateway::ProviderError::Status {
            subject: crate::gateway::GATEWAY_SUBJECT,
            status: 503,
            body: "busy \u{1b}[2J".to_string(),
            retryable: true,
            retry_after: None,
        };
        sink.resending(&crate::output::Resend {
            error: &error,
            attempt: 4,
            delay: Duration::from_secs(2),
            refused: Some("m\u{1b}1"),
        });
        drop(sink);
        assert_eq!(
            rx.blocking_recv(),
            Some(UiEvent::Retrying {
                cause: "m 1 refused: HTTP 503: busy  [2J".to_string(),
                attempt: 4,
                wants_model: true,
                delay: Duration::from_secs(2),
            })
        );
        // What failed is the request's own line, which the journal tells
        // (`super::super::full_transcript::Teed`).
        assert_eq!(rx.blocking_recv(), None);
    }

    #[test]
    fn an_empty_delta_costs_the_ui_nothing() {
        // A permit and a frame spent on no text. The turn machine emits one
        // whenever a step decoded nothing.
        let (tx, mut rx) = tokio::sync::mpsc::channel(UI_EVENTS);
        let mut sink = UiEventSink::new(tx, CancellationToken::new());
        sink.emit(&Event::AssistantDelta {
            text: String::new(),
        })
        .expect("accepted");
        drop(sink);
        assert_eq!(rx.blocking_recv(), None, "an empty delta reached the UI");
    }

    #[tokio::test]
    async fn a_cancelled_turn_stops_sending_even_when_there_is_room() {
        // `biased` makes cancellation win a tie.
        let (tx, _rx) = tokio::sync::mpsc::channel(UI_EVENTS);
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert!(send_ui(&tx, &cancel, UiEvent::Delta("x".into()))
            .await
            .is_err());
    }

    #[tokio::test]
    async fn a_full_channel_parks_the_producer_and_drops_nothing() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(2);
        let cancel = CancellationToken::new();
        send_ui(&tx, &cancel, UiEvent::Delta("a".into()))
            .await
            .expect("room");
        send_ui(&tx, &cancel, UiEvent::Delta("b".into()))
            .await
            .expect("room");
        let parked = tokio::spawn({
            let tx = tx.clone();
            let cancel = cancel.clone();
            async move { send_ui(&tx, &cancel, UiEvent::Delta("c".into())).await }
        });
        assert_eq!(next(&mut rx).await, Some(UiEvent::Delta("a".into())));
        parked
            .await
            .expect("the task")
            .expect("the send completed once a permit freed");
        assert_eq!(next(&mut rx).await, Some(UiEvent::Delta("b".into())));
        assert_eq!(
            next(&mut rx).await,
            Some(UiEvent::Delta("c".into())),
            "order was not preserved"
        );
    }

    #[tokio::test]
    async fn the_terminal_event_is_sent_even_though_the_turn_was_cancelled() {
        // The acknowledgement the UI's drain loop waits for. Selecting it
        // against the token would be circular: cancellation is usually the
        // reason it is being sent.
        let (tx, mut rx) = tokio::sync::mpsc::channel(UI_EVENTS);
        let cancel = CancellationToken::new();
        cancel.cancel();
        send_terminal(&tx, UiEvent::TurnEnded { failure: None }).await;
        assert_eq!(
            next(&mut rx).await,
            Some(UiEvent::TurnEnded { failure: None })
        );
    }

    #[test]
    fn cancellation_sets_the_mirror_before_the_token() {
        // A waiter woken by the token immediately reads the mirror, so the
        // flag must already say "cancelled" when the wakeup lands.
        let mirror = CancelToken::new();
        let cancellation = Cancellation::new(mirror.clone());
        let root = cancellation.token();
        let (seen, observed) = std_mpsc::channel();
        let watcher = std::thread::spawn(move || {
            park_on(root.cancelled());
            seen.send(mirror.is_cancelled())
                .expect("the test is listening");
        });
        cancellation.cancel();
        assert!(
            observed.recv().expect("the watcher woke"),
            "the mirror still said running"
        );
        watcher.join().expect("the watcher thread");
    }

    #[test]
    fn the_sink_sends_a_delta_from_a_synchronous_callback() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(UI_EVENTS);
        let mut sink = UiEventSink::new(tx, CancellationToken::new());
        sink.emit(&Event::AssistantDelta { text: "hi".into() })
            .expect("sent");
        assert_eq!(rx.blocking_recv(), Some(UiEvent::Delta("hi".into())));
    }

    #[test]
    fn an_answer_that_arrived_whole_is_handed_over_in_pieces_that_each_wait() {
        // The finite bound, at the door it has to be made finite at. The UI
        // refuses to take the *next* event past its mark, which bounds its
        // queue to that mark plus whatever one event carried -- so a provider
        // that answers in a single frame would put the whole answer in the UI's
        // hands in one go and the mark would mean nothing. The size is settled
        // here instead, and each piece waits for its own permit like every
        // other event.
        //
        // A channel one deep is what makes "waits" a fact rather than a claim:
        // three pieces cannot all be in flight, so the only way all three
        // arrive is one permit at a time.
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let text = "y".repeat(DELTA_SLICE * 2 + 7);
        let expected = text.clone();
        let sender = std::thread::spawn(move || {
            let mut sink = UiEventSink::new(tx, CancellationToken::new());
            sink.emit(&Event::AssistantDelta { text }).expect("sent");
        });

        let mut seen = String::new();
        let mut pieces = 0usize;
        while let Some(event) = rx.blocking_recv() {
            let UiEvent::Delta(piece) = event else {
                panic!("a delta arrived as something else");
            };
            assert!(
                piece.len() <= DELTA_SLICE,
                "a piece was {} bytes, past the ceiling",
                piece.len()
            );
            seen.push_str(&piece);
            pieces += 1;
        }
        sender.join().expect("the sending thread");

        assert_eq!(pieces, 3, "the answer was not divided as expected");
        assert_eq!(seen, expected, "dividing the answer changed it");
    }

    #[test]
    fn a_sequence_that_would_straddle_a_boundary_goes_whole_into_the_next_piece() {
        // Dividing may not cut one of the terminal's own units in half. A
        // sequence split across two events is two fragments: the first ends a
        // piece with half a `CSI` in it and the second begins with the
        // printable tail of one. The boundary moves rather than the sequence.
        let colour = "\u{1b}[38;5;200m";
        // Put the sequence across the ceiling: two bytes of it before, the rest
        // after.
        let head = "a".repeat(DELTA_SLICE - 2);
        let text = format!("{head}{colour}{}", "b".repeat(16));
        let pieces = slices(&text);

        assert!(pieces.len() > 1, "the case did not divide anything");
        assert_eq!(pieces.concat(), text, "dividing changed the text");
        for piece in &pieces {
            assert!(piece.len() <= DELTA_SLICE, "a piece was past the ceiling");
        }
        assert_eq!(
            pieces.iter().filter(|piece| piece.contains(colour)).count(),
            1,
            "the colour is not whole inside exactly one piece: {pieces:?}"
        );
        // and it is the *second* one that has it, because the first stopped
        // short rather than cutting it
        assert_eq!(pieces[0], head);
    }

    #[test]
    fn a_glyph_is_never_divided_either() {
        // The same rule for the other unit. A cut inside a cluster is a
        // different glyph or none, and a cut inside a scalar is not text at
        // all.
        let text = "\u{c548}".repeat(DELTA_SLICE);
        let pieces = slices(&text);
        assert!(pieces.len() > 1, "the case did not divide anything");
        assert_eq!(pieces.concat(), text);
        for piece in &pieces {
            assert!(piece.len() <= DELTA_SLICE);
            assert_eq!(
                piece.len() % 3,
                0,
                "a three-byte glyph was cut: {} bytes",
                piece.len()
            );
        }
    }

    #[test]
    fn a_single_unit_bigger_than_a_slice_goes_whole_rather_than_being_cut() {
        // The corner the bound cannot cover, ruled rather than left to
        // whichever branch happened to run. Neither a grapheme cluster nor an
        // escape sequence has a maximum size, so a text can begin with one
        // indivisible unit larger than the whole ceiling. Splitting it is the
        // worst answer -- the second half of a cut sequence is printable text
        // nobody wrote, which is the defect the render layer exists to prevent,
        // reintroduced here -- and making no progress is a hang. It goes whole.
        //
        // Both kinds, because "indivisible" has two meanings here.
        let escape = format!("\u{1b}[{}m", "1;".repeat(DELTA_SLICE));
        let cluster = format!("a{}", "\u{301}".repeat(DELTA_SLICE));
        for (what, unit) in [("an escape sequence", escape), ("a cluster", cluster)] {
            let tail = "b".repeat(64);
            let text = format!("{unit}{tail}");
            assert!(unit.len() > DELTA_SLICE, "{what} was not oversized");

            let pieces = slices(&text);

            assert_eq!(pieces.concat(), text, "{what} was changed by dividing");
            assert_eq!(pieces[0], unit, "{what} was cut in half");
            assert_eq!(
                pieces.len(),
                2,
                "{what} did not leave the rest in one piece: {} pieces",
                pieces.len()
            );
            // and the documented bound still holds for everything that is not
            // the oversized unit itself
            for piece in &pieces[1..] {
                assert!(piece.len() <= DELTA_SLICE, "{what}: a later piece is over");
            }
        }
    }

    #[test]
    fn dividing_always_makes_progress() {
        // The hang the ruling above rules out, as a property rather than as two
        // examples: whatever the text, every piece has something in it and the
        // pieces put the text back together. A loop that could answer "nothing
        // fits" would spin here instead of failing.
        let big = DELTA_SLICE + 1;
        for text in [
            "\u{1b}[".to_string() + &"9".repeat(big),
            "\u{1b}]0;".to_string() + &"t".repeat(big),
            "\u{c548}".repeat(big),
            "x".repeat(big),
            format!("{}\u{1b}[31m{}", "a".repeat(big), "b".repeat(big)),
        ] {
            let pieces = slices(&text);
            assert!(!pieces.is_empty());
            assert!(pieces.iter().all(|piece| !piece.is_empty()));
            assert_eq!(pieces.concat(), text);
        }
    }

    #[test]
    fn an_answer_that_already_fits_is_not_divided_or_copied() {
        // The common case pays nothing: one piece, borrowed from the text.
        let text = "an ordinary delta";
        let pieces = slices(text);
        assert_eq!(pieces, vec![text]);
        assert!(std::ptr::eq(pieces[0], text));
    }

    #[test]
    fn the_sink_reports_a_cancelled_turn_as_an_interruption() {
        let (tx, _rx) = tokio::sync::mpsc::channel(UI_EVENTS);
        let cancel = CancellationToken::new();
        cancel.cancel();
        let mut sink = UiEventSink::new(tx, cancel);
        let err = sink
            .emit(&Event::AssistantDelta { text: "hi".into() })
            .expect_err("a cancelled turn kept streaming");
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    fn the_sink_reports_a_gone_ui_as_a_broken_pipe() {
        // The other half of the same seam: a turn that is still live writing
        // to a session that is not. `machine.rs:1766` reports the sink's error
        // as the turn's own, so the two have to be told apart at the source.
        let (tx, rx) = tokio::sync::mpsc::channel(UI_EVENTS);
        drop(rx);
        let mut sink = UiEventSink::new(tx, CancellationToken::new());
        let err = sink
            .emit(&Event::AssistantDelta { text: "hi".into() })
            .expect_err("the sink wrote into a closed channel");
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn the_turn_machines_own_terminal_events_are_not_ui_terminal_events() {
        // `Final`/`Error` are the turn's conclusion emitted through the sink
        // (`machine.rs:849-860`), and the worker sends exactly one `TurnEnded`
        // derived from the very same `Result`. Translating them here would put
        // a second conclusion on the channel, and the UI's drain loop stops at
        // the first terminal event -- before the worker published its log.
        let (tx, mut rx) = tokio::sync::mpsc::channel(UI_EVENTS);
        let mut sink = UiEventSink::new(tx, CancellationToken::new());
        sink.emit(&Event::Final {
            output: "the answer".into(),
            finish_reason: None,
        })
        .expect("accepted");
        sink.emit(&Event::Error {
            message: "it failed".into(),
        })
        .expect("accepted");
        drop(sink);
        assert_eq!(
            rx.blocking_recv(),
            None,
            "a conclusion reached the UI twice"
        );
    }

    #[test]
    fn an_answer_cut_at_the_output_limit_is_told_once_and_is_still_no_conclusion() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(UI_EVENTS);
        let mut sink = UiEventSink::new(tx, CancellationToken::new());
        sink.emit(&Event::Final {
            output: "the first half".into(),
            finish_reason: Some("length"),
        })
        .expect("accepted");
        drop(sink);
        assert_eq!(rx.blocking_recv(), Some(UiEvent::CutShort));
        assert_eq!(rx.blocking_recv(), None);
    }

    #[test]
    fn only_the_two_terminal_events_end_a_turn() {
        assert!(UiEvent::TurnEnded { failure: None }.is_terminal());
        assert!(UiEvent::Fatal("gone".into()).is_terminal());
        for event in [
            UiEvent::Delta("d".into()),
            UiEvent::ToolStart {
                call_id: "1".into(),
                tool: "read".into(),
                shown: crate::tools::read::READ_FILE.shown(&serde_json::json!({})),
            },
            UiEvent::ToolResult {
                call_id: "1".into(),
                tool: "read".into(),
                ok: true,
                detail: "done".into(),
                outcome: Outcome::Finished,
                changes: None,
                file: None,
            },
            UiEvent::Notice(super::super::notice::Notice::neutral("", "n")),
            // A turn beginning is the *opposite* of one ending, and a drain
            // loop that stopped at it would leave before the answer.
            UiEvent::TurnStarted { submission: 1 },
        ] {
            assert!(!event.is_terminal(), "{event:?} ended the turn");
        }
    }

    #[test]
    fn a_new_turn_gets_a_reset_mirror_and_a_child_that_dies_with_the_root() {
        let mirror = CancelToken::new();
        let cancellation = Cancellation::new(mirror.clone());

        let first = cancellation.turn();
        first.cancel();
        assert!(mirror.is_cancelled(), "the turn's mirror is the session's");
        assert!(first.token.is_cancelled());
        assert!(
            !cancellation.is_cancelled(),
            "cancelling one turn ended the session"
        );

        let second = cancellation.turn();
        assert!(
            !second.mirror.is_cancelled(),
            "the new turn started cancelled"
        );
        assert!(!second.token.is_cancelled());

        cancellation.cancel();
        assert!(second.token.is_cancelled(), "the child outlived its root");
        assert!(second.mirror.is_cancelled());
        assert!(cancellation.is_cancelled());
    }

    #[test]
    fn the_mirror_is_already_set_when_the_token_is_cancelled() {
        // The same order, held still. The watcher above observes it from the
        // outside and can only see the window if it is scheduled inside it;
        // this one stands in the window.
        let mirror = CancelToken::new();
        let cancellation = Cancellation::new(mirror.clone());
        let root = cancellation.token();
        let mut inside = None;
        cancellation.cancel_between(|| inside = Some((mirror.is_cancelled(), root.is_cancelled())));
        assert_eq!(
            inside,
            Some((true, false)),
            "the token was cancelled before the flag it is read with"
        );

        // A turn's own cancellation is the same pair and the same order: Task
        // 12's Ctrl-C stops a turn while the session keeps running.
        let mirror = CancelToken::new();
        let cancellation = Cancellation::new(mirror.clone());
        let turn = cancellation.turn();
        let mut inside = None;
        turn.cancel_between(|| {
            inside = Some((turn.mirror.is_cancelled(), turn.token.is_cancelled()))
        });
        assert_eq!(
            inside,
            Some((true, false)),
            "a turn cancelled its token before its flag"
        );
        assert!(turn.mirror.is_cancelled());
        assert!(turn.token.is_cancelled());
    }

    #[test]
    fn a_turn_that_starts_while_the_session_is_ending_does_not_clear_the_mirror() {
        // The interleaving `cancel` is written around: the mirror is set, the
        // turn begins and resets it, and only then is the token cancelled. Held
        // still by the seam instead of being hoped for on a busy machine.
        let mirror = CancelToken::new();
        let cancellation = Cancellation::new(mirror.clone());
        let mut turn = None;
        cancellation.cancel_between(|| turn = Some(cancellation.turn()));

        let turn = turn.expect("the turn started");
        assert!(
            mirror.is_cancelled(),
            "the session was cancelled and its flag said running"
        );
        assert!(turn.mirror.is_cancelled());
        assert!(turn.token.is_cancelled(), "the child outlived its root");
    }

    #[test]
    fn a_turn_taken_after_the_session_ended_is_born_cancelled() {
        let mirror = CancelToken::new();
        let cancellation = Cancellation::new(mirror.clone());
        cancellation.cancel();

        let turn = cancellation.turn();
        assert!(turn.token.is_cancelled());
        assert!(
            turn.mirror.is_cancelled(),
            "the reset outlived the cancellation"
        );
    }

    #[test]
    fn controls_the_terminal_would_obey_never_reach_the_ui() {
        // Metadata retains the single-space projection for ASCII controls.
        // Line breaks survive because they are the transcript's own vocabulary
        // and `frame::row_text` strips them from a row; everything else --
        // `ESC`, `TAB`, the C1 range -- becomes a space.
        assert_eq!(inert("plain"), "plain");
        assert_eq!(inert("\x1b[2Jgone"), " [2Jgone");
        assert_eq!(inert("a\tb"), "a b");
        assert_eq!(inert("a\u{9b}[2Jb"), "a [2Jb", "C1 CSI survived");
        assert_eq!(inert("one\r\ntwo\n"), "one\ntwo\n");
    }

    #[tokio::test]
    async fn the_send_makes_every_event_inert_whoever_built_it() {
        // The guarantee is structural rather than a rule producers remember:
        // the two sends are the only ways an event reaches the UI, and every
        // variant that carries text is checked here so that a variant added
        // later cannot quietly skip the policy.
        let (tx, mut rx) = tokio::sync::mpsc::channel(UI_EVENTS);
        let cancel = CancellationToken::new();

        for event in [
            UiEvent::Delta("\x1b[2Jd".into()),
            UiEvent::ToolStart {
                call_id: "\x1b[2Jc".into(),
                tool: "\x1b[2Jt".into(),
                // The model's own argument, which is what the row will quote.
                shown: crate::tools::terminal::TERMINAL
                    .shown(&serde_json::json!({"action": "exec", "command": "\x1b[2Jls"})),
            },
            UiEvent::ToolResult {
                call_id: "\x1b[2Jc".into(),
                tool: "\x1b[2Jt".into(),
                ok: false,
                detail: "\x1b[2Jd".into(),
                outcome: Outcome::Denied,
                changes: None,
                file: Some("/w/\x1b[2Jf.txt".into()),
            },
            // A call the model is still writing, and the name of a server's
            // tool, which its row says in the server's own words.
            UiEvent::ToolWritten {
                call_id: "\x1b[2Jc".into(),
                shown: Shown {
                    about: crate::tools::row::About::Mcp("\x1b[2Jm".into()),
                    ..crate::tools::read::READ_FILE.shown(&serde_json::json!({"path": "\x1b[2Jp"}))
                },
            },
            UiEvent::Notice(super::super::notice::Notice::warning(
                "\x1b[2Jtopic",
                "\x1b]0;retitled\x07",
            )),
            UiEvent::Approval(super::super::approval::ApprovalAsked {
                id: super::super::approval_readiness::ApprovalId(4),
                request: ApprovalRequest {
                    tool: "write",
                    target: "\x1b[2Jsrc/main.rs".into(),
                    summary: "write \x1b[2Jsomething".into(),
                    always_scope: "\x1b[2Jsrc".into(),
                    // Both sides of the diff, because they are the largest
                    // quotation of a file this product ever carries and the
                    // policy has to hold for a payload built by a caller that
                    // did not escape it -- the permission boundary's own
                    // bounding is the first seam, and this is the second.
                    why: Some("`\x1b[2Ja` leads".into()),
                    diff: Some(ApprovalDiff {
                        before: "\x1b[2Jold".into(),
                        after: "\x1b]0;new\x07".into(),
                        first_line: 1,
                        lines_below: 0,
                    }),
                    subject: ApprovalSubject::Command {
                        command: "\x1b[2Jrm".into(),
                        shell: Some("\x1b[2Jsh".into()),
                        cwd: "\x1b]0;.\x07".into(),
                    },
                },
            }),
        ] {
            send_ui(&tx, &cancel, event).await.expect("room");
        }

        assert_eq!(
            next(&mut rx).await,
            Some(UiEvent::Delta("\\x1b[2Jd".into()))
        );
        assert_eq!(
            next(&mut rx).await,
            Some(UiEvent::ToolStart {
                call_id: " [2Jc".into(),
                tool: "\\x1b[2Jt".into(),
                // The argument spelled as its row spells it, the `ESC`
                // named rather than blanked.
                shown: Shown {
                    about: match crate::tools::row::About::command("\x1b[2Jls") {
                        crate::tools::row::About::Command { steps, key } => {
                            crate::tools::row::About::Command {
                                steps: steps.spelled(sanitize::terminal_safe),
                                key,
                            }
                        }
                        other => other,
                    },
                    ..crate::tools::terminal::TERMINAL
                        .shown(&serde_json::json!({"action": "exec", "command": "\\x1b[2Jls"}))
                },
            })
        );
        assert_eq!(
            next(&mut rx).await,
            Some(UiEvent::ToolResult {
                call_id: " [2Jc".into(),
                tool: "\\x1b[2Jt".into(),
                ok: false,
                // Spelled as the call's row spells a reason.
                detail: "\\x1b[2Jd".into(),
                outcome: Outcome::Denied,
                changes: None,
                // Only a link can be made of it, and none is of this one.
                file: None,
            })
        );
        assert_eq!(
            next(&mut rx).await,
            Some(UiEvent::ToolWritten {
                call_id: " [2Jc".into(),
                shown: Shown {
                    about: crate::tools::row::About::Mcp("\\x1b[2Jm".into()),
                    target: Some("\\x1b[2Jp".into()),
                    presentation: crate::tools::read::READ_FILE.presentation(),
                },
            })
        );
        assert_eq!(
            next(&mut rx).await,
            Some(UiEvent::Notice(super::super::notice::Notice::warning(
                " [2Jtopic",
                "\\x1b]0;retitled\\x07",
            )))
        );
        assert_eq!(
            next(&mut rx).await,
            Some(UiEvent::Approval(super::super::approval::ApprovalAsked {
                // The id is a number this crate minted, so it crosses the seam
                // as it was: there is nothing in it a terminal can be made to
                // obey, and an id changed in flight would address the answer to
                // a question nobody asked.
                id: super::super::approval_readiness::ApprovalId(4),
                request: ApprovalRequest {
                    tool: "write",
                    target: " [2Jsrc/main.rs".into(),
                    summary: "write  [2Jsomething".into(),
                    // A command's grant quotes the command, so it is spelled
                    // as the command is.
                    always_scope: "\\x1b[2Jsrc".into(),
                    why: Some("` [2Ja` leads".into()),
                    diff: Some(ApprovalDiff {
                        before: " [2Jold".into(),
                        after: " ]0;new ".into(),
                        first_line: 1,
                        lines_below: 0,
                    }),
                    // The command spelled as upstream's approval spells it,
                    // the `ESC` named rather than blanked; nothing in it is a
                    // character a terminal obeys.
                    subject: ApprovalSubject::Command {
                        command: "\\x1b[2Jrm".into(),
                        shell: Some(" [2Jsh".into()),
                        cwd: " ]0;. ".into(),
                    },
                },
            })),
            "an approval quotes a file, which is where an escape would be"
        );

        // The uncancellable send is held to the same policy, and it is the one
        // that carries a failure message xfx did not write.
        send_terminal(
            &tx,
            UiEvent::TurnEnded {
                failure: Some("\x1b[2Jbroke".into()),
            },
        )
        .await;
        assert_eq!(
            next(&mut rx).await,
            Some(UiEvent::TurnEnded {
                failure: Some("\\x1b[2Jbroke".into())
            })
        );
        send_terminal(&tx, UiEvent::Fatal("\x1b[2Jpanicked".into())).await;
        assert_eq!(
            next(&mut rx).await,
            Some(UiEvent::Fatal("\\x1b[2Jpanicked".into()))
        );
    }

    #[test]
    fn an_injected_escape_sequence_reaches_the_document_inert() {
        // The composed proof the control policy is really about: answer text
        // carrying `ESC [ 2 J` travels the whole path a delta travels -- sink,
        // channel, transcript, band -- and what would be written to the
        // terminal contains no clear-screen.
        let (tx, mut rx) = tokio::sync::mpsc::channel(UI_EVENTS);
        let mut sink = UiEventSink::new(tx, CancellationToken::new());
        sink.emit(&Event::AssistantDelta {
            text: "\x1b[2Jgone".into(),
        })
        .expect("sent");
        let Some(UiEvent::Delta(text)) = rx.blocking_recv() else {
            panic!("the delta never arrived");
        };

        let geometry = layout::solve(24, 80, 1).expect("a band");
        let mut transcript = Transcript::new(geometry.cols);
        let append = transcript.push(&text);
        let mut band = Band::new();
        let mut out = Vec::new();
        band.append_document(&mut out, append.scroll, &append.rows, &geometry)
            .expect("a vector accepts every write");

        assert!(
            !out.windows(4).any(|window| window == b"\x1b[2J"),
            "a clear-screen reached the terminal"
        );
        assert!(
            out.windows(11).any(|window| window == b"\\x1b[2Jgone"),
            "the text itself did not land: {}",
            String::from_utf8_lossy(&out)
        );
    }
    /// A catalog row carrying an escape sequence in every string it has.
    fn hostile_entry() -> crate::provider::model::CatalogEntry {
        crate::provider::model::CatalogEntry {
            id: "id\u{1b}[2J".to_string(),
            aliases: vec!["alias\u{1b}]0;pwned\u{7}".to_string()],
            name: Some("name\u{1b}[H".to_string()),
            efforts: vec!["high\u{1b}[3J".to_string()],
            max_context: Some(200_000),
            facts: crate::provider::model::ModelFacts {
                owned_by: Some("vendor\u{1b}[2J".to_string()),
                ..Default::default()
            },
        }
    }

    #[test]
    fn a_forks_prompts_title_and_source_id_are_made_inert() {
        // Each prompt `/fork` lists and the fork's replay are read back off a
        // log, which is a file: the channel spells them inert, line breaks
        // kept -- a prompt's rows are laid out of them.
        use super::super::fork_menu::{ForkPoint, ForkPoints};
        assert_eq!(
            UiEvent::ForkPoints(ForkPoints::Points(vec![ForkPoint {
                turn: 2,
                prompt: "a\x1b[2Jb\nc\u{9b}d".into(),
            }]))
            .made_inert(),
            UiEvent::ForkPoints(ForkPoints::Points(vec![ForkPoint {
                turn: 2,
                prompt: "a [2Jb\nc d".into(),
            }]))
        );
        let replay = |title: &str| super::super::hydration::Hydration {
            title: Some(title.to_string()),
            turns: Vec::new(),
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
        };
        assert_eq!(
            UiEvent::Forked {
                replay: replay("t\x1b]2;x\x07 (fork)"),
                source: "id\x1b[2J".into(),
            }
            .made_inert(),
            UiEvent::Forked {
                replay: replay("t ]2;x  (fork)"),
                source: "id [2J".into(),
            }
        );
    }

    #[test]
    fn an_effort_the_runtime_applied_is_made_inert_and_the_default_passes() {
        // `EffortApplied` carries one string, the level -- no model id -- and
        // a level is a name `Effort::parse` read before it got here; the
        // channel holds it to the policy anyway, so a forged one comes out
        // spelled: every control a space, the rest as it was.
        use crate::provider::effort::Effort;
        assert_eq!(
            UiEvent::EffortApplied {
                effort: Effort::Named("hi\x1b]0;x\x07gh\x1b[2J".into()),
            }
            .made_inert(),
            UiEvent::EffortApplied {
                effort: Effort::Named("hi ]0;x gh [2J".into()),
            }
        );
        assert_eq!(
            UiEvent::EffortApplied {
                effort: Effort::Named("high".into()),
            }
            .made_inert(),
            UiEvent::EffortApplied {
                effort: Effort::Named("high".into()),
            }
        );
        assert_eq!(
            UiEvent::EffortApplied {
                effort: Effort::Auto
            }
            .made_inert(),
            UiEvent::EffortApplied {
                effort: Effort::Auto
            }
        );
    }

    #[test]
    fn both_answers_to_a_rename_are_made_inert() {
        // A title the store's validation passed, and an I/O error's words:
        // the same policy for both, at the channel.
        assert_eq!(
            UiEvent::Renamed("a\x1b[2Jb".into()).made_inert(),
            UiEvent::Renamed("a [2Jb".into())
        );
        assert_eq!(
            UiEvent::RenameUnsaved("a\x1b[2Jb".into()).made_inert(),
            UiEvent::RenameUnsaved("a [2Jb".into())
        );
    }

    #[test]
    fn a_commands_grant_is_spelled_as_its_command_and_a_files_is_blanked() {
        // One panel, one spelling of the command: the rows under `$` and the
        // `2 = ...` grant that quotes it. A file's grant keeps `inert`'s.
        let asked = |subject| {
            UiEvent::Approval(super::super::approval::ApprovalAsked {
                id: super::super::approval_readiness::ApprovalId(1),
                request: ApprovalRequest {
                    tool: "terminal",
                    target: "t".into(),
                    summary: "s".into(),
                    always_scope: "allow `a\x1b[2Jb\r`".into(),
                    why: None,
                    diff: None,
                    subject,
                },
            })
            .made_inert()
        };
        let UiEvent::Approval(command) = asked(ApprovalSubject::Command {
            command: "a\x1b[2Jb\r".into(),
            shell: None,
            cwd: ".".into(),
        }) else {
            panic!("an approval stayed an approval");
        };
        assert_eq!(command.request.always_scope, "allow `a\\x1b[2Jb\\x0d`");
        let ApprovalSubject::Command {
            command: spelled, ..
        } = &command.request.subject
        else {
            panic!("a command stayed a command");
        };
        assert!(command.request.always_scope.contains(spelled.as_str()));
        let UiEvent::Approval(file) = asked(ApprovalSubject::Path("a.txt".into())) else {
            panic!("an approval stayed an approval");
        };
        assert_eq!(file.request.always_scope, "allow `a [2Jb\\x0d`");
    }

    #[test]
    fn catalog_rows_are_made_inert_in_every_string_they_carry() {
        // A catalog is a document a daemon on a port serves. Its ids, its
        // display names and its effort labels are all about to become rows on a
        // terminal, so all of them are exactly as foreign as a delta -- and the
        // policy is applied at the channel rather than at the painter, so a
        // later reader of this event inherits it.
        let event = UiEvent::CatalogLoaded {
            due: crate::provider::catalog_clock::CatalogDue::at(
                crate::provider::catalog_clock::CatalogClock::system().now()
                    + crate::provider::model::REFRESH_INTERVAL,
            ),
            provider: crate::provider::ProviderId::Llmux,
            entries: vec![hostile_entry()],
        }
        .made_inert();
        let UiEvent::CatalogLoaded { entries, .. } = event else {
            panic!("the variant changed");
        };
        let entry = &entries[0];
        for text in std::iter::once(&entry.id)
            .chain(entry.aliases.iter())
            .chain(entry.name.iter())
            .chain(entry.efforts.iter())
            .chain(entry.facts.owned_by.iter())
        {
            assert!(!text.contains('\u{1b}'), "{text:?} still carries an escape");
            assert!(
                !text.chars().any(char::is_control),
                "{text:?} still carries a control character"
            );
        }
        assert_eq!(entry.max_context, Some(200_000), "a number is not text");
    }

    #[test]
    fn every_string_a_question_batch_carries_is_made_inert() {
        // The payload really is encoded before it gets here
        // (`crate::tools::question::terminal_safe`, run inside `parse`), so this
        // arm is a belt rather than the braces. It is asserted anyway because
        // `made_inert` is **total**: this type is constructible anywhere in the
        // crate, and a variant that named no text would exempt every later
        // producer of one from a policy the channel is supposed to guarantee.
        // Every string of every option, because a row is what each of them
        // becomes.
        let hostile = "a\u{1b}[2Jb".to_string();
        let event = UiEvent::Question(crate::tui::question::QuestionRequest {
            id: crate::tui::question::QuestionId(7),
            entries: vec![crate::tools::question::QuestionEntry {
                question: hostile.clone(),
                options: vec![
                    crate::tools::question::QuestionOption {
                        label: hostile.clone(),
                        description: Some("d\u{1b}]0;pwned\u{7}".to_string()),
                    },
                    crate::tools::question::QuestionOption {
                        label: "plain".to_string(),
                        description: None,
                    },
                ],
            }],
        })
        .made_inert();
        let UiEvent::Question(request) = event else {
            panic!("the variant changed");
        };
        assert_eq!(
            request.id,
            crate::tui::question::QuestionId(7),
            "the id is a number, not text"
        );
        let entry = &request.entries[0];
        for text in std::iter::once(&entry.question)
            .chain(entry.options.iter().map(|option| &option.label))
            .chain(
                entry
                    .options
                    .iter()
                    .filter_map(|option| option.description.as_ref()),
            )
        {
            assert!(!text.contains('\u{1b}'), "{text:?} still carries an escape");
            assert!(
                !text.chars().any(char::is_control),
                "{text:?} still carries a control character"
            );
        }
        assert_eq!(
            entry.options[1].description, None,
            "a missing half stayed missing"
        );
    }

    #[test]
    fn a_question_batch_is_not_a_terminal_event() {
        // A question is asked *inside* a turn, and the drain leaves on exactly
        // the two events a turn cannot continue past. One that ended the drain
        // would leave while the turn was still waiting to be answered.
        assert!(!UiEvent::Question(crate::tui::question::QuestionRequest {
            id: crate::tui::question::QuestionId(1),
            entries: Vec::new(),
        })
        .is_terminal());
    }

    #[test]
    fn a_selected_providers_model_is_made_inert_and_its_two_facts_are_not_text() {
        let event = UiEvent::ProviderSelected {
            provider: crate::provider::ProviderId::Llmux,
            model: "model\u{1b}[2J".to_string(),
            missing_credential: true,
        }
        .made_inert();
        let UiEvent::ProviderSelected {
            model,
            missing_credential,
            provider,
        } = event
        else {
            panic!("the variant changed");
        };
        assert!(!model.contains('\u{1b}'), "{model:?}");
        assert!(missing_credential, "the fact survived the sanitizing");
        assert_eq!(provider, crate::provider::ProviderId::Llmux);
    }

    #[test]
    fn every_string_a_model_answer_carries_is_made_inert() {
        // A model id comes off a settings file, a daemon's catalog or the
        // composer, and both of the sentences beside it quote it back -- so an
        // answer that let one through would paint an escape sequence onto a
        // document row, having been built by xfx's own selector rather than by
        // a model, which is exactly the producer a reader stops suspecting.
        let hostile = "model\u{1b}[2J".to_string();
        let UiEvent::ModelAnswered {
            model,
            settings,
            outcome,
            next_turn,
            announced,
        } = (UiEvent::ModelAnswered {
            model: hostile.clone(),
            settings: crate::provider::effort::TurnSettings {
                effort: crate::provider::effort::Effort::Named(hostile.clone()),
                fast: true,
                ultrafast: false,
            },
            outcome: ModelAnswer::Applied {
                unverified: Some(hostile.clone()),
            },
            next_turn: true,
            announced: true,
        })
        .made_inert()
        else {
            panic!("the variant changed");
        };
        assert!(!model.contains('\u{1b}'), "{model:?}");
        assert!(
            !settings.effort.display().contains('\u{1b}'),
            "{settings:?}"
        );
        assert!(settings.fast, "a fact, not text, and carried through");
        assert!(next_turn, "a fact, not text, and carried through");
        assert!(announced, "a fact, not text, and carried through");
        let ModelAnswer::Applied { unverified } = outcome else {
            panic!("the answer changed");
        };
        let unverified = unverified.expect("the caveat survived");
        assert!(!unverified.contains('\u{1b}'), "{unverified:?}");

        // And the refusal, which is the arm that quotes the id back by name.
        let UiEvent::ModelAnswered { outcome, .. } = (UiEvent::ModelAnswered {
            model: "plain".to_string(),
            settings: crate::provider::effort::TurnSettings::default(),
            outcome: ModelAnswer::Refused {
                reason: hostile.clone(),
            },
            next_turn: false,
            announced: false,
        })
        .made_inert() else {
            panic!("the variant changed");
        };
        let ModelAnswer::Refused { reason } = outcome else {
            panic!("the answer changed");
        };
        assert!(!reason.contains('\u{1b}'), "{reason:?}");

        // The answer with nothing to say is carried through unchanged.
        let UiEvent::ModelAnswered { outcome, .. } = (UiEvent::ModelAnswered {
            model: "plain".to_string(),
            settings: crate::provider::effort::TurnSettings::default(),
            outcome: ModelAnswer::Unchanged,
            next_turn: false,
            announced: false,
        })
        .made_inert() else {
            panic!("the variant changed");
        };
        assert_eq!(outcome, ModelAnswer::Unchanged);
    }

    #[test]
    fn a_model_answer_is_not_a_terminal_event() {
        // `/model` is not a turn and owes no conclusion; a drain that left on
        // one would end while the worker was still publishing.
        assert!(!UiEvent::ModelAnswered {
            model: "m-1".to_string(),
            settings: crate::provider::effort::TurnSettings::default(),
            outcome: ModelAnswer::Unchanged,
            next_turn: false,
            announced: false,
        }
        .is_terminal());
    }

    #[test]
    fn neither_new_work_item_nor_usage_is_a_terminal_event() {
        // The drain leaves on exactly the two events a turn cannot continue
        // past. A catalog or a usage number that answered `true` would end the
        // drain while the worker still owed its conclusion.
        assert!(!UiEvent::Usage { input: Some(1) }.is_terminal());
        assert!(!UiEvent::Output(crate::agent::tokens::Progress::Settled(2)).is_terminal());
        assert!(!UiEvent::CatalogLoaded {
            due: crate::provider::catalog_clock::CatalogDue::at(
                crate::provider::catalog_clock::CatalogClock::system().now()
                    + crate::provider::model::REFRESH_INTERVAL,
            ),
            provider: crate::provider::ProviderId::Gateway,
            entries: Vec::new()
        }
        .is_terminal());
        assert!(!UiEvent::CatalogUnread {
            provider: crate::provider::ProviderId::Gateway,
            retry: None,
            retry_at: crate::provider::catalog_clock::CatalogDue::at(
                crate::provider::catalog_clock::CatalogClock::system().now(),
            ),
        }
        .is_terminal());
        assert!(!UiEvent::CatalogRefreshFailed {
            provider: crate::provider::ProviderId::Gateway,
            retry: None,
            due: crate::provider::catalog_clock::CatalogDue::at(
                crate::provider::catalog_clock::CatalogClock::system().now(),
            ),
        }
        .is_terminal());
        assert!(!UiEvent::ProviderSelected {
            provider: crate::provider::ProviderId::Gateway,
            model: "m".to_string(),
            missing_credential: false
        }
        .is_terminal());
        assert!(UiEvent::TurnEnded { failure: None }.is_terminal());
    }

    #[test]
    fn an_amendment_reaches_the_band_as_the_users_sentence_and_reaches_it_inert() {
        // The one string on this channel a **person** typed on purpose, and the
        // band is about to paint it into the document. `made_inert` is
        // exhaustive precisely so that a variant carrying text cannot be added
        // without answering this.
        let translated = translate(&Event::ToolFeedback {
            call_id: "c1".to_string(),
            text: "keep the header".to_string(),
        });
        assert_eq!(
            translated,
            Some(UiEvent::ToolFeedback {
                call_id: "c1".to_string(),
                text: "keep the header".to_string(),
            }),
            "the amendment never reached the UI at all"
        );

        let UiEvent::ToolFeedback { call_id, text } = UiEvent::ToolFeedback {
            call_id: "c\u{1b}[2J1".to_string(),
            text: "keep\nthe\u{1b}[2Jheader".to_string(),
        }
        .made_inert() else {
            panic!("made_inert changed the variant");
        };
        assert!(
            !text.contains('\u{1b}'),
            "a sentence typed at a terminal reached the band able to paint it: {text:?}"
        );
        assert!(!call_id.contains('\u{1b}'), "{call_id:?}");
        // The newline survives here **on purpose**, and this is the case that
        // says so rather than leaving it to be discovered: [`obeyed`] exempts
        // `\n` because a streamed answer's line breaks are the rows the
        // transcript exists to make. An amendment is one row, and it is
        // `super::shell` that makes it one -- with the same `safe_one_line` it
        // already flattens a tool's detail with.
        assert!(
            text.contains('\n'),
            "the channel started flattening text the transcript needs whole: {text:?}"
        );
    }

    #[test]
    fn a_calls_argument_crosses_spelled_as_its_own_row_will_show_it() {
        // CALLROW-SAFE: the argument is the call's row in the transcript and
        // Ctrl-O's heading, which fx spells with `encodeTerminalSafe`
        // (`src/core/tooling/tool_presentation.zig:432-447@481104fd`) -- so
        // it crosses spelled rather than blanked: an `ESC` blanked here is a
        // space no row can name again. Live and resumed alike, and twice
        // (a resumed session's crosses the seam again) the same.
        let command =
            "printf '%s' 'A\u{202e}B\u{2066}C\u{061c}D\u{1b}[2JE\rF\tG\u{9b}H' >/dev/null";
        let spelled =
            r"printf '%s' 'A\u{202e}B\u{2066}C\u{061c}D\x1b[2JE F\x09G\u{009b}H' >/dev/null";
        let shown = crate::tools::terminal::TERMINAL
            .shown(&serde_json::json!({"action": "exec", "command": command}));
        let live = UiEvent::ToolStart {
            call_id: "c".into(),
            tool: "terminal".into(),
            shown: shown.clone(),
        }
        .made_inert();
        let UiEvent::ToolStart { shown: crossed, .. } = &live else {
            panic!("{live:?}");
        };
        assert_eq!(crossed.target.as_deref(), Some(spelled));
        assert_eq!(live.clone().made_inert(), live);
        let super::super::hydration::HydratedStep::ToolStart { shown: resumed, .. } =
            inert_step(super::super::hydration::HydratedStep::ToolStart {
                id: "c".into(),
                shown,
            })
        else {
            panic!("inert_step changed the variant");
        };
        assert_eq!(resumed.target.as_deref(), Some(spelled));
        // Not a command: no projection, the carriage return named too.
        let shown = crate::tools::read::READ_FILE
            .shown(&serde_json::json!({"path": "m\u{202e}n\u{1b}[2Jq\tr\rt.txt"}));
        let UiEvent::ToolStart { shown, .. } = (UiEvent::ToolStart {
            call_id: "r".into(),
            tool: "read_file".into(),
            shown,
        })
        .made_inert() else {
            panic!("made_inert changed the variant");
        };
        assert_eq!(
            shown.target.as_deref(),
            Some(r"m\u{202e}n\x1b[2Jq\x09r\x0dt.txt")
        );
        // The tool's reason, which the row quotes after the argument, the
        // same way as `encodeTerminalSafeInline` writes it: white space one
        // space, the rest spelled, 256 bytes at most (`failureStatusDetail`,
        // `src/core/agent/runtime/tool_presentation.zig:1445-1493@481104fd`).
        let reason = |detail: String| {
            let event = UiEvent::ToolResult {
                call_id: "r".into(),
                tool: "read_file".into(),
                ok: false,
                detail,
                outcome: Outcome::Finished,
                changes: None,
                file: None,
            }
            .made_inert();
            assert_eq!(event.clone().made_inert(), event);
            let UiEvent::ToolResult { detail, .. } = event else {
                panic!("made_inert changed the variant");
            };
            detail
        };
        assert_eq!(
            reason("Path not found:\n m\u{202e}n\u{1b}[2Jq\tr\u{9b}s\rt.txt ".into()),
            r"Path not found: m\u{202e}n\x1b[2Jq r\u{009b}s t.txt"
        );
        let long = reason("\u{202e}".repeat(100));
        assert_eq!(long, format!("{}...", r"\u{202e}".repeat(31)));
    }

    fn streamed(chunks: &[&str]) -> String {
        let (tx, mut rx) = tokio::sync::mpsc::channel(UI_EVENTS);
        let mut sink = UiEventSink::new(tx, CancellationToken::new());
        let mut seen = String::new();
        for event in chunks
            .iter()
            .map(|text| Event::AssistantDelta {
                text: (*text).into(),
            })
            .chain([Event::Final {
                output: chunks.concat(),
                finish_reason: None,
            }])
        {
            sink.emit(&event).expect("live channel");
            while let Ok(event) = rx.try_recv() {
                let UiEvent::Delta(text) = event else {
                    panic!("unexpected event")
                };
                assert!(text.len() <= DELTA_SLICE);
                seen.push_str(&text);
            }
        }
        seen
    }

    #[test]
    fn t3_1_controls_are_spelled_before_markdown_in_live_and_replayed_answers() {
        use super::super::hydration::HydratedStep;
        let raw = "**한글**\t👩‍💻\r\n\u{061c}a\u{202e}b\u{e007f}c\u{e0100}\x1b]2;title\x07\u{9b}2J\r";
        let safe = "**한글**\t👩‍💻\n\\u{061c}a\\u{202e}b\\u{e007f}c\\u{e0100}\\x1b]2;title\\x07\\u{009b}2J\\x0d";
        assert_eq!(streamed(&[raw]), safe);
        assert_eq!(
            streamed(&["**한글**\t👩‍💻\r", &raw[raw.find('\n').unwrap()..]]),
            safe
        );
        let HydratedStep::Text(replayed) = inert_step(HydratedStep::Text(raw.into())) else {
            panic!("wrong replay step");
        };
        assert_eq!(replayed, safe);
    }

    #[test]
    fn t3_1_secret_protection_is_independent_of_provider_boundaries() {
        for (raw, safe) in [
            (
                "OK API_KEY='part A;part B' end",
                "OK API_KEY='[redacted]' end",
            ),
            (
                "OK API_KEY=FICTIONAL\n  TAIL3333 end",
                "OK API_KEY=[redacted]\n  [redacted] end",
            ),
            (
                r#"OK API_KEY=\"fictional stuff\" end"#,
                r#"OK API_KEY=\"[redacted]\" end"#,
            ),
            ("OK Bearer SOME_FAKE_VALUE end", "OK [redacted] end"),
            (
                "OK https://a.test,https://u:FICTIONAL@b.test/p end",
                "OK [redacted URL] end",
            ),
            (
                "OK [docs](https://e.test/?token=FICTIONAL&ok=1) end",
                "OK [docs](https://e.test/?token=[redacted]&ok=1) end",
            ),
            (
                "OK https://a.test/r/https://u:FICTIONAL@b.test/p end",
                "OK https://a.test/r/https://[redacted]@b.test/p end",
            ),
        ] {
            for split in 0..=raw.len() {
                assert_eq!(
                    streamed(&[&raw[..split], &raw[split..]]),
                    safe,
                    "at {split}"
                );
            }
            let bytes: Vec<_> = (0..raw.len()).map(|i| &raw[i..=i]).collect();
            assert_eq!(streamed(&bytes), safe);
        }
    }

    #[test]
    fn t3_1_no_fragment_crosses_the_internal_size_cut() {
        let lead = "a".repeat(DELTA_SLICE - 10);
        let raw = format!("{lead} TOKEN=not_for_show end");
        assert_eq!(streamed(&[&raw]), format!("{lead} TOKEN=[redacted] end"));
        let controls = "\x1b".repeat(DELTA_SLICE);
        assert_eq!(streamed(&[&controls]), "\\x1b".repeat(DELTA_SLICE));
    }

    #[test]
    fn t3_1_a_tool_row_detail_and_a_failure_quote_no_credential_or_hidden_tags() {
        let text = "TOKEN=FICTIONAL before\u{e0000}after";
        let UiEvent::TurnEnded {
            failure: Some(failure),
        } = (UiEvent::TurnEnded {
            failure: Some(text.into()),
        })
        .made_inert()
        else {
            panic!("failed turn")
        };
        assert_eq!(failure, r"TOKEN=[redacted] before\u{e0000}after");
        let UiEvent::ToolDetail {
            detail: super::super::full_transcript::Detail::Result(result),
            ..
        } = (UiEvent::ToolDetail {
            call_id: "call".into(),
            detail: super::super::full_transcript::Detail::Result(text.into()),
        })
        .made_inert()
        else {
            panic!("tool output")
        };
        assert_eq!(result, failure);
        let UiEvent::ToolStart { tool, shown, .. } = (UiEvent::ToolStart {
            call_id: "call".into(),
            tool: "tool\u{e0001}".into(),
            shown: crate::tools::terminal::TERMINAL
                .shown(&serde_json::json!({"action": "exec", "command": text})),
        })
        .made_inert() else {
            panic!("tool header")
        };
        assert_eq!(tool, r"tool\u{e0001}");
        assert_eq!(shown.target.as_deref(), Some(failure.as_str()));
    }

    #[test]
    fn t3_1_harmless_prose_code_and_links_stream_unchanged() {
        let raw = "한글 **e\u{301}** 👩‍💻\n[docs](https://e.test:443/p?q=rust&ok=1)\nTOKEN=$FROM_ENV\n| a | b |\n|---|---|\n";
        for (split, _) in raw.char_indices() {
            assert_eq!(streamed(&[&raw[..split], &raw[split..]]), raw);
        }
    }

    #[test]
    fn t3_1_mask_holds_across_every_boundary_even_for_escape_sequences_and_grouped_keys() {
        for line in [
            "TOKEN=FIRST\nCFG.API_KEY='LEAK_SECOND' end",
            "TOKEN=FIRST\nAuthorization:Bearer LEAK_SECOND_LONG end",
            "TOKEN=FIRST\n  API_KEY='LEAK_SECOND' end",
            r#"TOKEN=FIRST\n  API_KEY=\"LEAK_SECOND\" end"#,
            r#"{"q":"TOKEN=\"LEAK_SECRET\"","ok":"shown"}"#,
            "TOKEN=FIRST\n   https://u:LEAK_CREDENTIAL@e.test end",
            "TOKEN=FIRST\r\n  TAILONLY end",
            "TOKEN='part one'\"LEAK_SECOND\" end",
            "Authorization: Bearer LEAK_CREDENTIAL.abcdef end",
            "MY_API_KEY=LEAK_SECOND end",
            "TOKEN='LEAK_ONE\\nTOKEN='LEAK_SECOND' end",
            "TOKEN=FIRST\\nKEY=7;TOKEN='LEAK_SECOND' end",
            "TOKEN=FIRST\n  LEAK_TAIL end",
            "my **TOKEN=LEAK_VALUE** now",
        ] {
            for split in 0..=line.len() {
                let visible = streamed(&[&line[..split], &line[split..]]);
                for marker in ["LEAK_", "TAILONLY", "FIRST", "SECOND"] {
                    assert!(!visible.contains(marker), "{split} {line:?} -> {visible:?}");
                }
            }
        }
    }

    #[test]
    fn t3_1_a_buffered_delta_still_observes_a_disconnected_or_cancelled_ui() {
        for cancelled in [true, false] {
            let (tx, rx) = tokio::sync::mpsc::channel(UI_EVENTS);
            let cancel = CancellationToken::new();
            let mut sink = UiEventSink::new(tx, cancel.clone());
            if cancelled {
                cancel.cancel();
            } else {
                drop(rx);
            }
            let error = sink
                .emit(&Event::AssistantDelta {
                    text: "TOKEN=not_yet_closed".into(),
                })
                .unwrap_err();
            assert_eq!(
                error.kind(),
                if cancelled {
                    io::ErrorKind::Interrupted
                } else {
                    io::ErrorKind::BrokenPipe
                }
            );
        }
    }

    #[test]
    fn t3_1_network_records_keep_the_count_but_hide_embedded_credentials() {
        let given = "network\n  tokens: 1,200 in · 40 out\n  password=FICTIONAL end";
        let UiEvent::FullDetail(notice) =
            UiEvent::FullDetail(super::super::notice::Notice::warning("network", given))
                .made_inert()
        else {
            panic!("expected network row")
        };
        assert_eq!(
            notice.body,
            "network\n  tokens: 1,200 in · 40 out\n  password=[redacted] end"
        );
    }

    #[test]
    fn a_calls_line_is_inert_masked_and_one_line_wherever_its_words_came_from() {
        // A model's name is a settings file's or a gateway's, a failure's words
        // the provider's, and a replayed log's anybody's.
        use crate::session::{CallEnd, ModelCall, Resent};
        let hostile = |name: &str| format!("{name}\u{1b}[2J\nTOKEN=FICTIONAL \u{202e}x");
        let safe = |shown: &str| {
            !shown.contains("FICTIONAL")
                && !shown
                    .chars()
                    .any(|c| c.is_control() || matches!(c, '\u{202a}'..='\u{202e}'))
        };
        let call = ModelCall {
            provider: hostile("p"),
            model: hostile("m"),
            served_by: Some(hostile("s")),
            generation_id: Some(hostile("g")),
            end: CallEnd::Failed {
                failure: hostile("f"),
                detail: Some(hostile("d")),
                retry_after_s: None,
                resent: Some(Resent {
                    on_try: 2,
                    cause: hostile("c"),
                }),
            },
            ..ModelCall::default()
        };
        let UiEvent::Called(shown) = UiEvent::Called(call.clone()).made_inert() else {
            panic!("another event");
        };
        assert_eq!(inert_call(call.clone()), shown, "a replayed one");
        let CallEnd::Failed {
            failure,
            detail,
            resent,
            ..
        } = &shown.end
        else {
            panic!("another end");
        };
        for text in [
            &shown.provider,
            &shown.model,
            shown.served_by.as_ref().expect("who served it"),
            shown.generation_id.as_ref().expect("its id"),
            failure,
            detail.as_ref().expect("the provider's words"),
            &resent.as_ref().expect("the next try").cause,
        ] {
            assert!(safe(text), "{text:?}");
            assert!(text.contains("[redacted]"), "{text:?}");
        }
        let answered = ModelCall {
            end: CallEnd::Answered {
                finish: hostile("stop"),
                on_try: None,
            },
            model: "m".repeat(4_000),
            ..call
        };
        let shown = inert_call(answered);
        assert!(shown.model.len() <= 260, "{}", shown.model.len());
        assert!(
            matches!(&shown.end, CallEnd::Answered { finish, .. } if safe(finish)),
            "{shown:?}"
        );
    }

    #[test]
    fn t3_1_wrapped_table_pieces_use_the_same_budget_across_provider_events() {
        let source = "TOKEN='ALPHAmidTOKENendOMEGA' done\n";
        let cells = "  name  ALPHA  x\n  next  midTOKENend  y\n  last  OMEGA  z\n";
        let expected = "TOKEN='[redacted]' done\n  name  [redacted]  x\n  next  [redacted]  y\n  last  [redacted]  z\n";
        for (cut, _) in cells.char_indices() {
            assert_eq!(
                streamed(&[source, &cells[..cut], &cells[cut..]]),
                expected,
                "split {cut}"
            );
        }
    }

    #[test]
    fn t3_1_tail_resembling_a_key_is_still_part_of_the_value() {
        for tail in [
            "SECRET_SUFFIX",
            "MY_TOKEN_TAIL",
            "BearerSuffix",
            "API_KEY_NOT_A_KEY",
        ] {
            let input = format!("TOKEN=FIRST\n{tail} done");
            assert_eq!(streamed(&[&input]), "TOKEN=[redacted]\n[redacted] done");
        }
    }

    #[test]
    fn t3_1_short_bearer_and_url_credentials_stay_hidden_across_events() {
        for raw in [
            "Authorization: Bearer HIDDEN end",
            "Authorization: Bearer   HIDDEN end",
            "Authorization: BEARER HIDDEN end",
            "Authorization: Basic HIDDEN end",
            "normal\\r\\n\\tTOKEN='HIDDEN' end",
            "TOKEN=FIRST\\r\\n\\tTOKEN='HIDDEN' end",
            "Authorization: bearer HIDDEN end",
            "Authorization: Bearer\tHIDDEN end",
            "https://e.test/?access_token=HIDDEN\nPARTTWO ok",
            "https://site.test/?a=b&next=https://user:plaintext&token=HIDDEN@e.test OK",
        ] {
            for (at, _) in raw.char_indices() {
                let seen = streamed(&[&raw[..at], &raw[at..]]);
                assert!(
                    !seen.contains("HIDDEN") && !seen.contains("PARTTWO"),
                    "{at} {raw:?} -> {seen:?}"
                );
            }
        }
    }

    #[test]
    fn t3_1_a_tool_argument_name_can_mark_its_value_as_sensitive() {
        use super::super::full_transcript::{Argument, Detail};
        let arg = |name: &str, value: &str| Argument {
            name: name.into(),
            value: value.into(),
            text: true,
        };
        let detail = Detail::Arguments(vec![
            arg("api_key", "display-only-canary"),
            arg("name", "ordinary"),
        ]);
        let event = UiEvent::ToolDetail {
            call_id: "call".into(),
            detail,
        }
        .made_inert();
        let UiEvent::ToolDetail {
            detail: Detail::Arguments(args),
            ..
        } = event
        else {
            panic!("tool arguments")
        };
        assert_eq!(
            args,
            [arg("api_key", "[redacted]"), arg("name", "ordinary")]
        );
    }
    #[test]
    fn t3_1_posted_notices_and_provider_diagnostics_do_not_bypass_redaction() {
        let source = "API_KEY='inspect-me' detail\u{e0000}";
        for event in [
            UiEvent::Operational(source.into()),
            UiEvent::Fatal(source.into()),
            UiEvent::ModelAnswered {
                model: "test".into(),
                settings: crate::provider::effort::TurnSettings::default(),
                outcome: ModelAnswer::Refused {
                    reason: source.into(),
                },
                next_turn: false,
                announced: true,
            },
        ] {
            let got = match event.made_inert() {
                UiEvent::Operational(body)
                | UiEvent::Fatal(body)
                | UiEvent::ModelAnswered {
                    outcome: ModelAnswer::Refused { reason: body },
                    ..
                } => body,
                _ => panic!("wrong event"),
            };
            assert_eq!(got, r"API_KEY='[redacted]' detail\u{e0000}");
        }
    }

    #[test]
    fn the_last_display_bytes_arrive_before_settlement_and_a_steer() {
        use crate::agent::tokens::Progress;
        for (delta, expected) in [
            ("hello world", "hello world"),
            ("TOKEN=FICTIONAL", "TOKEN=[redacted]"),
        ] {
            let (tx, mut rx) = tokio::sync::mpsc::channel(UI_EVENTS);
            let mut sink = UiEventSink::new(tx, CancellationToken::new());
            sink.emit(&Event::AssistantDelta { text: delta.into() })
                .unwrap();
            sink.output_tokens(Progress::Settled(40));
            sink.steered(&[crate::agent::Steer {
                id: 17,
                text: "next".into(),
            }]);
            sink.emit(&Event::Final {
                output: delta.into(),
                finish_reason: None,
            })
            .unwrap();
            let mut shown = String::new();
            while let Ok(event) = rx.try_recv() {
                match event {
                    UiEvent::Delta(text) => shown.push_str(&text),
                    UiEvent::Output(Progress::Settled(40)) => {
                        assert_eq!(shown, expected);
                        assert_eq!(rx.try_recv().unwrap(), UiEvent::Steered { ids: vec![17] });
                        assert!(rx.try_recv().is_err(), "late delta after a steer");
                        shown.clear();
                        break;
                    }
                    _ => panic!("expected a delta or settlement"),
                }
            }
            assert!(shown.is_empty());
        }
    }

    #[test]
    fn a_provisional_count_does_not_end_a_partial_credential() {
        use crate::agent::tokens::Progress;
        let (tx, mut rx) = tokio::sync::mpsc::channel(UI_EVENTS);
        let mut sink = UiEventSink::new(tx, CancellationToken::new());
        sink.emit(&Event::AssistantDelta {
            text: "TOKEN=UN".into(),
        })
        .unwrap();
        sink.output_tokens(Progress::Unshown(7));
        assert_eq!(
            rx.try_recv().unwrap(),
            UiEvent::Output(Progress::Unshown(7))
        );
        assert!(rx.try_recv().is_err());
        sink.emit(&Event::AssistantDelta {
            text: "FINISHED".into(),
        })
        .unwrap();
        sink.output_tokens(Progress::Settled(40));
        assert_eq!(
            rx.try_recv().unwrap(),
            UiEvent::Delta("TOKEN=[redacted]".into())
        );
        assert_eq!(
            rx.try_recv().unwrap(),
            UiEvent::Output(Progress::Settled(40))
        );
    }
}
