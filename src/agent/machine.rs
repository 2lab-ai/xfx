//! The bounded turn state machine.
//!
//! A turn is a loop over model steps. Each step builds one request from the
//! conversation so far, spends at most `max_attempts` transport attempts on it,
//! and then either finishes the turn or extends the conversation. A completion
//! with no tool calls ends the turn; a completion with tool calls is executed
//! locally, appended to the conversation as one assistant message plus one
//! correlated result per call, and the loop asks the model what to do next
//! (`vercel-labs/fx@580a0c5d src/core/agent/runtime/orchestrator.zig:4624-4765`).
//!
//! Three rules are structural rather than conventional:
//!
//! - **Exactly one terminal event.** [`TurnMachine::drive`] emits only
//!   `assistant_delta`; the single `match` in [`TurnMachine::run`] emits
//!   exactly one `final` or one `error`. There is no path that emits both and
//!   no path that emits neither, and a machine refuses to run twice.
//! - **No blind replay.** An attempt is replayed only when the failure proves
//!   nothing was delivered *and* nothing has yet been written to the user this
//!   step. Upstream forces the transport's retry count to one when the agent
//!   owns attempts (`vercel-labs/fx@580a0c5d src/gateway/client.zig:1169-1172`);
//!   this is the layer that then decides.
//! - **No immediate replay.** A retry that fires the instant the last one failed
//!   is not a retry, it is a second request to a server that just said it could
//!   not take one. The turn waits, preferring the server's own `Retry-After`
//!   over its own guess, and the wait is interruptible.
//! - **Exactly once per call.** Every tool call is checked -- unique id, known
//!   tool -- before any of them runs, and then each runs once and appends
//!   exactly one correlated result. A call that cannot be checked stops the turn
//!   before the first execution, so a turn never half-runs a step.
//!
//! # The shape of a request
//!
//! A prompt is assembled in one fixed order, and each slot means something
//! different (`vercel-labs/fx@580a0c5d src/core/agent/runtime/prompt_context.zig:27-43`):
//!
//! | Slot | What it is | When it changes |
//! |---|---|---|
//! | xfx's own text | how to work, the same for every session ([`super::instructions`]) | never |
//! | static system/project | the user's and the project's instructions, the skills and the MCP servers as of the turn's start | never, within a turn |
//! | context block | the folder, platform, date, branch, permission mode and model now | when one of them does |
//! | transient overlay | instructions for a scope a tool call has just reached | grows before a target is admitted |
//! | durable history | earlier turns, restored from a session | never, within a turn |
//! | current user message | what was asked now | never |
//! | within-turn suffix | this turn's assistant steps and tool results | after each step |
//!
//! The order is load-bearing rather than cosmetic. The static prefix is never
//! rewritten mid-turn, so a scope discovered at step three arrives as an
//! *additional* message instead of silently editing something the model has
//! already read. The context block is the one part that says what is true now,
//! so it stands after everything a provider's prompt cache should keep.

use std::borrow::Cow;
use std::io;
use std::path::PathBuf;
use std::task::Poll;
use std::time::{Duration, Instant};

use super::instructions::Context;
use super::steering::Steering;
use super::tokens::{self, Progress, Streamed};
use crate::gateway::protocol::{
    Completion, CompletionRequest, ContentPart, FinishReason, Message, ResultStatus, ToolChoice,
};
use crate::gateway::{CancelToken, DeltaSink, Provider, ProviderError};
use crate::goal::Status;
use crate::output::{Event, EventSink};
use crate::session::{
    CancellationOrigin, LineCounts, RecordedChange, RecordedToolCall, SessionEvent, SteerSource,
    TerminalReason, ToolEnding, TurnConclusion,
};
use crate::tools::{Outcome, Registry};
use crate::workspace::ProjectContext;

use super::types::{
    NoJournal, StepCheck, StepCompaction, StepCompactor, TurnError, TurnJournal, TurnOutcome,
    TurnRequest, MAX_CUT_REPLIES,
};

/// What the model is told of a call its output limit cut: the first line, which
/// a person watching reads too, says what happened, and the rest how to go on
/// (`output_limit_smaller_steps`, `orchestrator.zig:253-254` at v0.0.21).
const CUT_CALL: &str = "the reply reached its output limit before this call was complete, so xfx \
     did not run it\nContinue the task in smaller steps: at most one or two edits per reply, and \
     split a large file or change across several calls.";

/// The first backoff, doubled per failed attempt when the server names no delay.
///
/// An xfx value. Upstream backs off linearly from 150 ms
/// (`vercel-labs/fx@580a0c5d src/gateway/client.zig:180`, `:1827-1830`); xfx
/// starts a little later and doubles, so a second failure costs the server less.
const RETRY_BACKOFF_BASE: Duration = Duration::from_millis(250);

/// The longest a turn will wait between attempts, however long the server asks.
///
/// Upstream's ceiling (`src/gateway/client.zig:182`). A server may legitimately
/// ask for minutes; a foreground command that appears to hang for minutes is
/// indistinguishable from a broken one, so the turn fails instead of obeying.
const MAX_RETRY_DELAY: Duration = Duration::from_secs(5);

/// How often a wait notices that the turn was cancelled.
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Whether a turn bounded by `limit` may take the step with index `step`.
///
/// `0` is unbounded (`vercel-labs/fx@580a0c5d src/core/config/agent_steps.zig:3-31`).
/// Records one assistant step, when there is one worth recording.
///
/// The one place that decides. "Is there a step here" is three questions rather
/// than one -- visible text, tool calls, or the provider's own content blocks --
/// and the terminal path used to ask only the first. A completion that reasoned
/// and hit `max_tokens` before saying anything visible has empty text, no calls,
/// and a signed `thinking` block; gating on the text dropped it from the session
/// entirely, so a later `--resume` replayed a history missing a block Anthropic
/// requires back unchanged, and the two user turns on either side of the hole
/// merged into one.
///
/// Nothing at all is still not evidence, and is still not recorded.
fn record_assistant(journal: &mut dyn TurnJournal, completion: &Completion, model: &str) {
    if completion.text.is_empty()
        && completion.tool_calls.is_empty()
        && completion.raw_content.is_empty()
    {
        return;
    }
    journal.record(SessionEvent::AssistantMessage {
        text: completion.text.clone(),
        tool_calls: completion
            .tool_calls
            .iter()
            .map(|call| RecordedToolCall {
                id: call.id.clone(),
                name: call.name.clone(),
                input: call.input.clone(),
            })
            .collect(),
        // A terminal step has no continuation to satisfy, but a resumed
        // conversation replays it too, and the authority is checked there.
        raw_content: completion.raw_content.clone(),
        // Nothing on either of today's wires produces Responses items. The field
        // is written empty rather than omitted from the code, so the day a
        // Responses decoder exists there is one line to change and no second
        // recording path to discover.
        responses_state: Vec::new(),
        wire: (!completion.raw_content.is_empty()).then(|| completion.wire.clone()),
        // And the model the request named, beside the state as the wire is:
        // a state replays only to the model that sealed it
        // (`ProviderReplay.matches`, `types.zig:1609-1611@481104fd`).
        model: (!completion.raw_content.is_empty()).then(|| model.to_string()),
    });
}

/// What a result's row said beyond `ok`, as the log keeps it: nothing for a
/// call that simply finished, which is what an older log's reader assumes.
fn recorded_ending(outcome: Outcome) -> Option<ToolEnding> {
    match outcome {
        Outcome::Finished => None,
        Outcome::Unchanged => Some(ToolEnding::Unchanged),
        Outcome::Denied => Some(ToolEnding::Denied),
        Outcome::Exited(code) => Some(ToolEnding::Exited { code }),
        Outcome::Signalled(signal) => Some(ToolEnding::Signalled { signal }),
        Outcome::Running => Some(ToolEnding::Running),
        Outcome::TimedOut => Some(ToolEnding::TimedOut),
        Outcome::Cancelled => Some(ToolEnding::Cancelled),
    }
}

pub fn allows_step(limit: u32, step: u32) -> bool {
    limit == 0 || step < limit
}

/// The filesystem target a tool call names, if it names one.
///
/// Every advertised tool spells its target `path`, so this reads one field
/// rather than knowing eight schemas. A call with no `path` -- `terminal`, or a
/// workspace-wide `glob_files` -- has no scope of its own to admit, and returns
/// `None` rather than being guessed at from a command line.
///
/// The value is *not* resolved here. This is a hint used to widen the model's
/// context; the security decision about the same path happens later, inside the
/// executor, against the scope. Confusing the two would make a rules lookup a
/// permission check.
/// Whether a request that failed this way may still have been billed.
///
/// The ones that provably never reached a model -- refused before it was
/// sent, never connected, answered with a status -- were not
/// (`DeliveryOutcome.unbilled`, `vercel-labs/fx@c1db9191
/// src/core/session/session_usage.zig:43-53`). Everything else left and was
/// lost on the way back, and a model that started answering bills for it.
pub(crate) fn may_have_billed(err: &ProviderError) -> bool {
    match err {
        ProviderError::Endpoint(_)
        | ProviderError::Request { .. }
        | ProviderError::InvalidHeader { .. }
        | ProviderError::Connect { .. }
        | ProviderError::Status { .. }
        | ProviderError::Image(_) => false,
        ProviderError::Transport { .. }
        | ProviderError::Protocol(_)
        | ProviderError::Sink(_)
        | ProviderError::Cancelled => true,
    }
}

fn target_path(value: Option<&serde_json::Value>) -> Option<PathBuf> {
    let raw = value?.as_str()?.trim();
    (!raw.is_empty()).then(|| PathBuf::from(raw))
}

/// How long to wait before replaying `attempt`, which has just failed.
///
/// `attempt` is 1-based. A server-supplied delay always wins over the local
/// guess -- it is the only party that knows when it will be ready -- but it is
/// still capped, so a hostile or mistaken `Retry-After` cannot stall the turn.
pub fn retry_delay(attempt: u32, retry_after: Option<Duration>) -> Duration {
    if let Some(requested) = retry_after {
        return requested.min(MAX_RETRY_DELAY);
    }
    let doubling = attempt.saturating_sub(1).min(u32::BITS - 1);
    RETRY_BACKOFF_BASE
        .checked_mul(1u32 << doubling)
        .unwrap_or(MAX_RETRY_DELAY)
        .min(MAX_RETRY_DELAY)
}

/// Hands control back to whatever is driving this turn, exactly once.
///
/// **Not `tokio::task::yield_now`**, and the difference is the point: this turn
/// is driven from four places -- a current-thread runtime on the TUI's worker
/// thread, `xfx ask`, the line shell, and unit tests that poll it by hand --
/// and a yield that reached for a runtime context would be a yield that
/// depended on which of them was driving. All this needs is one `Pending` with
/// the waker already woken, which is a fact about futures rather than about
/// tokio.
async fn yield_once() {
    let mut yielded = false;
    std::future::poll_fn(move |cx| {
        if yielded {
            return Poll::Ready(());
        }
        yielded = true;
        // Woken before returning `Pending`, so nothing depends on another task
        // waking this one: the driver is free to poll whatever else it holds --
        // the control channel it is racing this turn against -- and then come
        // straight back.
        cx.waker().wake_by_ref();
        Poll::Pending
    })
    .await;
}

/// Waits `delay`, or stops early when the turn is cancelled.
///
/// The token is a flag rather than a channel, so the wait is sliced instead of
/// awaited once. A user who presses Ctrl-C during a backoff should not have to
/// wait out a delay that exists for the server's benefit.
async fn wait_before_retry(delay: Duration, cancel: &CancelToken) -> Result<(), TurnError> {
    let deadline = Instant::now() + delay;
    loop {
        if cancel.is_cancelled() {
            return Err(TurnError::Cancelled);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(());
        }
        tokio::time::sleep(remaining.min(CANCEL_POLL_INTERVAL)).await;
    }
}

/// Runs one turn to a terminal state, emitting exactly one terminal event.
///
/// Nothing is recorded: this is the entry point for a turn that carries no
/// project context and no session. [`run_turn_saved`] is the one `ask` uses.
pub async fn run_turn(
    request: TurnRequest,
    provider: &dyn Provider,
    events: &mut dyn EventSink,
) -> Result<TurnOutcome, TurnError> {
    TurnMachine::new(request).run(provider, events).await
}

/// What a flush of one step's amendments does when the stream refuses one.
///
/// The two callers want opposite things from the same failure, and the reason
/// is what each of them still has to lose.
///
/// A turn that is otherwise fine is about to ask for another completion, so a
/// reader who cannot be told what the user said is a turn that should stop --
/// and stopping before the journal keeps "recorded" meaning "delivered".
///
/// A turn that is already ending has no second request and no reader left to
/// protect: the log is the only copy of the sentence a resumed session can
/// read, so a broken stream must cost the echo and nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SinkRefusal {
    /// Report it at once. Nothing after the refusal is journaled or queued.
    Stop,
    /// Go on journaling the rest of the batch, and hand the failure back at
    /// the end for the caller to weigh against its own.
    JournalOn,
}

/// Runs one turn with project context and a durable journal.
pub async fn run_turn_saved(
    request: TurnRequest,
    context: ProjectContext,
    provider: &dyn Provider,
    events: &mut dyn EventSink,
    journal: &mut dyn TurnJournal,
) -> Result<TurnOutcome, TurnError> {
    run_turn_with_skills(
        request,
        context,
        &crate::skills::TurnSkills::default(),
        provider,
        events,
        journal,
    )
    .await
}

/// [`run_turn_saved`], telling the model about the workspace's skills and
/// the ones its prompt named ([`crate::skills::TurnSkills`]): what `ask` and
/// the line shell run.
pub async fn run_turn_with_skills(
    request: TurnRequest,
    context: ProjectContext,
    skills: &crate::skills::TurnSkills,
    provider: &dyn Provider,
    events: &mut dyn EventSink,
    journal: &mut dyn TurnJournal,
) -> Result<TurnOutcome, TurnError> {
    TurnMachine::new(request)
        .with_context(context)
        .with_skills(skills)
        .run_journaled(provider, events, journal)
        .await
}

/// The turn's user message: its text, then its images, each with the copy
/// the log saved of it in `saved` when it saved one.
///
/// Each image is named by xfx's own copy of it: the session's, in `saved`,
/// when the log kept one; otherwise its own copy outside a session
/// ([`crate::image::Image::own_copy`]: a paste's, or an unsaved session's
/// temporary copy of an attached file). Never the file it was attached from,
/// as upstream names
/// only its own copy (`savedImagePath`, `noteAttachmentLocations`,
/// `src/core/images/image_attachments.zig:1050-1062@481104fd`) -- and as the
/// history names each on every later turn
/// ([`crate::session::store::Snapshot::Loaded`]).
fn user_message(request: &TurnRequest, saved: Option<&std::path::Path>) -> Message {
    if request.images.is_empty() {
        return Message::user(request.prompt.clone());
    }
    Message::user_with_images(
        request.prompt.clone(),
        request.images.iter().map(|image| {
            image.part(match saved {
                Some(dir) => Some(std::sync::Arc::from(dir.join(image.snapshot_name()))),
                None => image.own_copy().map(std::sync::Arc::from),
            })
        }),
    )
}

/// One turn's conversation and bounds.
#[derive(Debug)]
pub struct TurnMachine {
    request: TurnRequest,
    goal: Option<crate::goal::Goal>,
    /// xfx's own text ([`super::instructions::base`]), which leads every
    /// request of every turn: here rather than in what a caller adds, so a
    /// resumed, compacted or cleared conversation cannot go without it.
    base: String,
    /// The project's instructions, and the machinery to widen them when a tool
    /// call reaches a scope that has its own.
    context: ProjectContext,
    /// The static system message: the user's and the project's instructions as
    /// of the turn's start.
    /// Empty when there is none.
    static_context: String,
    /// The configured MCP servers as they stood when the turn began
    /// ([`crate::mcp::catalog::servers_block`]), or empty where no MCP client
    /// runs. A system message of its own after the project's, as upstream
    /// sends it (`cap/fx-mcp-fixture-40x120-bodies/001-completion.json`,
    /// `prompt[3]`), and like the project's never rewritten within a turn.
    mcp_servers: String,
    /// Instructions admitted mid-turn, in the order they were admitted. Each is
    /// its own message, so nothing already delivered is rewritten.
    overlay: Vec<String>,
    /// The skills catalog (`<available_skills>`), when there are skills: a
    /// system message after the instructions (`crate::skills::catalog`), where
    /// upstream's stable prefix has it ahead of the project's rules. A skill is
    /// added more often than a rule is changed.
    skills_catalog: String,
    /// The instructions of the skills this query named, whole: a system
    /// message after the context block and before anything admitted mid-turn,
    /// on every request of this turn and none after it -- upstream's
    /// per-request overlay (`crate::skills::invocation`).
    skills_explicit: String,
    /// Earlier turns, restored from a session. Never changes within a turn.
    history: Vec<Message>,
    /// What was asked now.
    user: Message,
    /// This turn's own assistant steps and tool results.
    suffix: Vec<Message>,
    /// Where in [`Self::suffix`] the request starts: past the steps a
    /// compaction in this turn took into its compacted form.
    suffix_start: usize,
    /// Where in [`Self::suffix`] each tool step's results end -- and with
    /// them its exchange, the steers after them going with the next
    /// ([`crate::session::HistoryTurn::exchange_starts`]).
    exchange_ends: Vec<usize>,
    /// The request the next step sends, as the compactor was shown it, for
    /// the provider's count of it ([`StepCompactor::answered`]).
    measured: Option<crate::agent::compact::RequestCost>,
    /// The sentence a stopped compaction stopped the turn with
    /// ([`StepCompactor::stopped`]).
    compaction_stop: Option<String>,
    /// A compaction ran in this turn.
    compacted_in_turn: bool,
    /// Every assistant fragment this turn delivered, concatenated. A turn that
    /// spans several steps answers with all of them, because that is what the
    /// user watched arrive.
    output: String,
    /// The text a step delivered before it failed, when one did.
    ///
    /// Recorded as the turn's last assistant step when the turn ends on that
    /// failure ([`Self::run_journaled`]), because it is what the user read and
    /// what upstream keeps: the next request carries the partial answer, closed
    /// by the sentence that says it ended early (`session.zig:3057-3069`;
    /// `crate::session::store`'s `close_interrupted`).
    partial: String,
    /// What the person sends into the turn while it runs, when the caller
    /// lets them ([`Self::with_steering`]).
    steering: Option<Steering>,
    steps: u32,
    finalized: bool,
    /// A request of this turn -- a step's, or a notes request of a
    /// compaction it ran -- completed, or was sent and lost (a broken stream,
    /// a stop): the turn has a `usage_recorded` frame to write even if it
    /// fails, so a replay's summary row reads what this one said
    /// ([`Self::written`]). It was the local usage ledger's test for a turn
    /// with something to record (US-U5 retired the ledger, not the frame).
    spent: bool,
    /// Out as the turn's summary row counts it, over every request that has
    /// ended: attempts, not steps, and failed or stopped ones too
    /// ([`super::tokens`]).
    written: u64,
    /// The `tools` array every request of this turn carries: the registry
    /// less what the configured table refuses at every target, taken once
    /// when the turn begins ([`Registry::advertisement_under`]).
    ///
    /// **Once per turn, as upstream's is**: it projects the tool set when a
    /// prompt's job starts, from the mode and the table in force then
    /// (`snapshotModelToolProjection`, `vercel-labs/fx@c1db9191
    /// src/core/app/app_agent_runtime.zig:1048-1052`, under the authority
    /// mutex, `src/main.zig:1982-1994`), and every request of that job sends
    /// the same functions (`orchestrator.zig:7270-7278`). A rule changed
    /// mid-turn is in force for the turn's next call at once -- the decision
    /// reads the live table -- and in the list the model is offered from the
    /// next turn on.
    tools: Vec<serde_json::Value>,
    /// Asked before each step whether to compact first; `None` for a turn
    /// that never compacts.
    compactor: Option<Compactor>,
}

/// The finish reason a turn a compaction ended is concluded with: upstream's
/// word for its presentation (`TurnPresentationOutcome.failed`,
/// `types.zig:198-203`). Read by nothing but a person looking at the log.
pub const COMPACTION_ENDED: &str = "failed";

/// A [`StepCompactor`], so the machine stays `Debug`.
struct Compactor(Box<dyn StepCompactor>);

impl std::fmt::Debug for Compactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Compactor")
    }
}

/// A request as a compaction check measures it ([`TurnMachine::measure`]).
struct Measured {
    request: crate::agent::compact::RequestCost,
    fixed: Option<crate::agent::compact::RequestCost>,
}

/// `request` measured as upstream measures one before deciding to compact
/// (`measureProviderRequest`, `prompt_context.zig:71-151`): its whole body's
/// length, images too; its text by the token estimate with every image left
/// out, so a picture's bytes are not counted as words; and a digest of its
/// images, which is what says a provider's count of an earlier request still
/// describes this one. And the same request with nothing but its
/// instructions, measured the same way: the part compaction cannot shrink.
fn measure(request: &CompletionRequest) -> Measured {
    use sha2::{Digest, Sha256};

    let mut request = request.clone();
    let bytes = request.body().map_or(0, |body| body.len());
    let mut images: Option<Sha256> = None;
    for message in &mut request.messages {
        message.content.retain(|part| {
            let ContentPart::Image {
                media_type, data, ..
            } = part
            else {
                return true;
            };
            let digest = images.get_or_insert_with(Sha256::new);
            for value in [media_type.label().as_bytes(), data.as_ref()] {
                digest.update((value.len() as u64).to_le_bytes());
                digest.update(value);
            }
            false
        });
    }
    let body = request.body().unwrap_or_default();
    let cost = |body: &str, images| crate::agent::compact::RequestCost {
        bytes: body.len(),
        text_tokens: super::compact::text_tokens(body),
        images,
    };
    let mut measured = cost(&body, images.map(|digest| digest.finalize().into()));
    measured.bytes = bytes;
    // Its instructions stay: they are not the conversation.
    request
        .messages
        .retain(|message| message.role == crate::gateway::protocol::Role::System);
    Measured {
        request: measured,
        fixed: request.body().ok().map(|body| cost(&body, None)),
    }
}

/// What was asked of the compactor before the turn opened in the log
/// ([`TurnMachine::run_journaled`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Start {
    /// Nothing: there is no compactor.
    Fresh,
    /// The first request was measured and nothing was compacted.
    Checked,
    /// A compaction rebuilt the first request, which is measured again
    /// before it goes and not compacted again.
    Rebuilt,
}

/// Where a turn is in its one recovery from a request the provider refused as
/// too large (`ContextOverflowRecoveryState`, `orchestrator.zig:4447-4451`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Overflow {
    Ready,
    /// Refused: the next check compacts, and the turn ends with
    /// `ContextCapacityExceeded` if it cannot.
    Pending,
    Used,
}

/// Whether a provider's refusal says the request was too large for the
/// model's window (`isContextOverflowFailure`, `orchestrator.zig:4428-4445`):
/// a `413`, or a `400` whose words say so.
pub(crate) fn is_context_overflow(err: &ProviderError) -> bool {
    let ProviderError::Status { status, body, .. } = err else {
        return false;
    };
    match status {
        413 => true,
        400 => {
            let body = body.to_ascii_lowercase();
            [
                "context_length_exceeded",
                "exceeds the context window",
                "exceeded the context window",
                "maximum context length",
                "maximum prompt length",
                "input is too long",
                "prompt is too long",
                "too many input tokens",
            ]
            .iter()
            .any(|needle| body.contains(needle))
        }
        _ => false,
    }
}

/// How one model step ended.
enum Stepped {
    /// The provider completed it. Boxed: a completion carries the provider's
    /// own blocks and its bill, and a step that was cut short carries a string.
    Completed(Box<Completion>),
    /// A steer cut it short (`crate::agent::steering`): `partial` is the
    /// answer as far as it had got, `sent` whether a request had gone out for
    /// it, and the turn goes on with the steer.
    Steered { partial: String, sent: bool },
}

impl TurnMachine {
    pub fn new(request: TurnRequest) -> Self {
        let mut request = request;
        // A turn starts with no MCP tool selected (`orchestrator.zig:6785`).
        request.tools.begin_mcp_turn();
        let mcp_servers = request
            .tools
            .mcp()
            .map(|link| crate::mcp::catalog::servers_block(&link.runtime))
            .unwrap_or_default();
        let history = request.history.clone();
        let user = user_message(&request, None);
        let tools = Registry::builtin().advertisement_for(&request.tools);
        let base = super::instructions::base(request.tools.bash_only() && !tools.is_empty());
        Self {
            request,
            goal: None,
            base,
            context: ProjectContext::none(),
            static_context: String::new(),
            mcp_servers,
            overlay: Vec::new(),
            skills_catalog: String::new(),
            skills_explicit: String::new(),
            history,
            user,
            suffix: Vec::new(),
            suffix_start: 0,
            exchange_ends: Vec::new(),
            measured: None,
            compaction_stop: None,
            compacted_in_turn: false,
            output: String::new(),
            partial: String::new(),
            steering: None,
            steps: 0,
            finalized: false,
            spent: false,
            written: 0,
            tools,
            compactor: None,
        }
    }

    /// The same machine, asking `compactor` before each step whether to
    /// compact the conversation first.
    pub fn with_compactor(mut self, compactor: Box<dyn StepCompactor>) -> Self {
        self.compactor = Some(Compactor(compactor));
        self
    }

    /// The same machine, taking the prompts the person sends into it while
    /// it runs, at upstream's boundaries ([`crate::agent::steering`]).
    pub fn with_steering(mut self, steering: Steering) -> Self {
        self.request.tools = self.request.tools.with_steering(steering.clone());
        self.steering = Some(steering);
        self
    }

    /// The same machine, carrying `context` as its static system message.
    ///
    /// Rendered once, here, rather than per request: the static prefix is a
    /// snapshot of the project as the turn began, and re-rendering it each step
    /// would let a file edited mid-turn change what the model was told earlier.
    pub fn with_context(mut self, context: ProjectContext) -> Self {
        self.static_context = context.render();
        self.context = context;
        self
    }

    /// The same machine, telling the model about skills: the catalog every
    /// request carries and the instructions this query named
    /// ([`crate::skills::TurnSkills`]). Both empty is no message at all.
    pub fn with_skills(mut self, skills: &crate::skills::TurnSkills) -> Self {
        if self.request.tools.bash_only() {
            return self;
        }
        self.skills_catalog = skills.catalog_block().unwrap_or_default().to_string();
        self.skills_explicit = skills.explicit_block().unwrap_or_default().to_string();
        self
    }

    /// The prompt as it currently stands, in wire order.
    pub fn messages(&self) -> Vec<Message> {
        let mut messages = Vec::with_capacity(self.history.len() + self.suffix.len() + 8);
        let tools = &self.request.tools;
        let mode = tools.permissions().mode();
        let now = Context::now(tools.scope().primary(), mode, &self.request.model).render();
        let told = [
            &self.base,
            &self.static_context,
            &self.skills_catalog,
            &self.mcp_servers,
            &now,
            &self.skills_explicit,
        ];
        messages.extend(
            told.into_iter()
                .chain(&self.overlay)
                .filter(|text| !text.is_empty())
                .map(|text| Message::system(text.clone())),
        );
        messages.extend(self.history.iter().cloned());
        if let Some(goal) = &self.goal {
            messages.push(Message::user(goal.context()));
        }
        messages.push(self.user.clone());
        messages.extend(
            self.suffix[self.suffix_start.min(self.suffix.len())..]
                .iter()
                .cloned(),
        );
        messages
    }

    /// How many model steps have run.
    pub fn steps(&self) -> u32 {
        self.steps
    }

    /// Runs the turn and finalizes it exactly once, recording nothing.
    pub async fn run(
        &mut self,
        provider: &dyn Provider,
        events: &mut dyn EventSink,
    ) -> Result<TurnOutcome, TurnError> {
        self.run_journaled(provider, events, &mut NoJournal).await
    }

    /// Runs the turn, finalizes it exactly once, and records what happened.
    pub async fn run_journaled(
        &mut self,
        provider: &dyn Provider,
        events: &mut dyn EventSink,
        journal: &mut dyn TurnJournal,
    ) -> Result<TurnOutcome, TurnError> {
        if self.finalized {
            return Err(TurnError::AlreadyFinalized);
        }
        self.finalized = true;
        // Keep the objective outside history, otherwise compaction could
        // silently drop it. No session means no inherited goal.
        self.goal = journal
            .state()
            .and_then(|state| state.goal.clone())
            .filter(crate::goal::Goal::carried);
        let mut reactivated = None;
        if let Some(goal) = &mut self.goal {
            if goal.status != Status::Active {
                goal.status = Status::Active;
                reactivated = Some(goal.clone());
            }
        }

        // **A compaction the first request needs comes before the turn opens
        // in the log**, as upstream's does: one that fails leaves no turn
        // behind -- upstream persists a failed turn only once it has
        // execution to keep (`finishExecutionOnlyFailureIfNeeded`,
        // `finalization.zig:213-246`) -- and nothing is written of it. One
        // the user stopped is a turn that was asked and
        // stopped, and is recorded as one (`persistCompactionInterruptedTurnOnce`,
        // `orchestrator.zig:7413-7423`).
        let mut start = Start::Fresh;
        let mut stopped = None;
        // **A turn stopped before it began is asked and stopped, and measures
        // nothing**: upstream's turn checks its stop before it plans the
        // request, a compaction included, and ends interrupted there, its
        // prompt kept (`orchestrator.zig:5923-5948@481104fd`).
        if self.request.cancel.is_cancelled() {
            stopped = Some(TurnError::Cancelled);
        } else if self.compactor.is_some() {
            match self
                .compact_before_step(provider, journal, false, false)
                .await
            {
                Ok(Some(compaction)) => {
                    self.compacted(compaction);
                    start = Start::Rebuilt;
                }
                Ok(None) => start = Start::Checked,
                Err(TurnError::Cancelled) => stopped = Some(TurnError::Cancelled),
                Err(err) => {
                    events
                        .emit(&Event::Error {
                            message: err.to_string(),
                        })
                        .map_err(TurnError::Sink)?;
                    return Err(err);
                }
            }
        }

        // Ahead of the message, which opens the turn: the log then says the
        // turn works on the goal ([`crate::session::HistoryTurn::goal`]).
        if let Some(goal) = reactivated {
            journal.record(SessionEvent::GoalChanged { goal: Some(goal) });
        }
        // The user's message opens the turn in the log before anything can go
        // wrong, so a turn that fails on its first request is still a turn that
        // was asked.
        journal.record(SessionEvent::UserMessage {
            text: self.request.prompt.clone(),
        });
        // Where the log saved them, for the note a request that cannot carry
        // one says in its place ([`crate::image::withhold`]).
        if let Some(saved) = journal.attach_images(&self.request.images) {
            self.user = user_message(&self.request, Some(&saved));
        }

        let result = match stopped {
            Some(err) => Err(err),
            None => self.drive(provider, events, journal, start).await,
        };

        if let Some(mut goal) = self.goal.take() {
            match &result {
                // Left by the answer that ended the turn.
                Ok(_) => {}
                // Whichever layer read the stop first: a sink refuses a
                // stopped turn's text with an error of its own.
                Err(err)
                    if matches!(err, TurnError::Cancelled)
                        || self.request.cancel.is_cancelled() =>
                {
                    goal.status = Status::Interrupted;
                }
                Err(TurnError::StepLimit { .. }) => goal.status = Status::Budget,
                Err(_) => goal.status = Status::Failed,
            }
            journal.record(SessionEvent::GoalChanged { goal: Some(goal) });
        }
        // The answer a failed step had put in front of the user, as the turn's
        // last step: the conclusion closes it.
        if result.is_err() {
            let partial = std::mem::take(&mut self.partial);
            if !partial.is_empty() {
                journal.record(SessionEvent::AssistantMessage {
                    text: partial,
                    tool_calls: Vec::new(),
                    raw_content: Vec::new(),
                    responses_state: Vec::new(),
                    wire: None,
                    model: None,
                });
            }
        }

        // What the turn used, after its last step and just before it is
        // concluded. A turn that failed records one only when it has something
        // to say -- a request that completed before the failure, or one that
        // was lost after it was sent ([`Self::spent`]) -- because a turn
        // refused before any request was made used nothing, and a frame saying
        // so would be a frame about nothing. Its two totals stay absent: they
        // are the answering step's, and it had none.
        let (input_tokens, output_tokens) = match &result {
            Ok(outcome) => (outcome.usage.input_tokens, outcome.usage.output_tokens),
            Err(_) => (None, None),
        };
        if result.is_ok() || self.spent {
            journal.record(SessionEvent::UsageRecorded {
                input_tokens,
                output_tokens,
                turn_output_tokens: Some(self.written),
            });
        }

        // Exactly one conclusion, whichever way the turn went.
        journal.record(SessionEvent::TurnConcluded {
            outcome: match &result {
                Ok(outcome) => TurnConclusion::Final {
                    finish_reason: outcome.finish_reason.label().to_string(),
                    steps: outcome.steps,
                },
                // Upstream keeps the steps of a turn a compaction ended as a
                // turn that answered nothing, with no error of its own to show
                // or to replay (`finishExecutionOnlyFailureIfNeeded`,
                // `finalization.zig:213-246`: an empty reply, `.failed`).
                Err(TurnError::CompactionEnded { .. }) => TurnConclusion::Final {
                    finish_reason: COMPACTION_ENDED.to_string(),
                    steps: self.steps,
                },
                // Stopped with the compaction it was waiting on: the sentence
                // the person was shown, and whose stop it was in a field of
                // its own, which a resume reads to replay the turn as its card
                // alone (`persistCompactionInterruptedTurnOnce`,
                // `orchestrator.zig:7413-7423`; `app_session_runtime.zig:
                // 4796-4800`).
                Err(TurnError::Cancelled) if self.compaction_stop.is_some() => {
                    TurnConclusion::Interrupted {
                        reason: self.compaction_stop.clone().unwrap_or_default(),
                        terminal_reason: Some(TerminalReason::Cancelled),
                        cancellation_origin: CancellationOrigin::Compaction,
                    }
                }
                Err(err) => TurnConclusion::Interrupted {
                    reason: err.to_string(),
                    // A stop is the one interruption upstream calls
                    // cancelled; every other is a failure
                    // (`persistFailedPartialTurnOnce`,
                    // `runtime/interruption.zig:254`).
                    terminal_reason: Some(if matches!(err, TurnError::Cancelled) {
                        TerminalReason::Cancelled
                    } else {
                        TerminalReason::Failed
                    }),
                    cancellation_origin: CancellationOrigin::Turn,
                },
            },
        });

        // The only place a terminal event is written. One match, two arms, no
        // early return in between: the "exactly once" property is the shape of
        // this code rather than a rule someone has to remember.
        let terminal = match &result {
            Ok(outcome) => Event::Final {
                output: outcome.output.clone(),
                finish_reason: (outcome.finish_reason == FinishReason::Length)
                    .then(|| outcome.finish_reason.label()),
            },
            Err(err) => Event::Error {
                message: err.to_string(),
            },
        };
        events.emit(&terminal).map_err(TurnError::Sink)?;
        result
    }

    /// Runs the turn to a terminal state.
    ///
    /// Emits `assistant_delta`, `tool_start`, and `tool_result` events. Never
    /// emits a terminal event.
    ///
    /// The loop turns over on exactly one thing: a completion that named tool
    /// calls. Everything else -- an answer, a refusal, an exhausted budget --
    /// returns. Upstream draws the same line: zero tool calls is the terminal
    /// case and any tool call continues the turn
    /// (`orchestrator.zig:4624`, `:4761-4765`). xfx adds two: a steer waiting
    /// at the answer, and a goal the answer neither closed nor stalled
    /// ([`crate::goal::Progress`]).
    async fn drive(
        &mut self,
        provider: &dyn Provider,
        events: &mut dyn EventSink,
        journal: &mut dyn TurnJournal,
        start: Start,
    ) -> Result<TurnOutcome, TurnError> {
        let mut progress = crate::goal::Progress::new();
        let mut overflow = Overflow::Ready;
        // A compaction has rebuilt the request, which has not gone yet.
        let mut rebuilt = start == Start::Rebuilt;
        // The first request was measured before the turn opened.
        let mut checked = start == Start::Checked;
        // Replies in a row that stopped at the output limit.
        let mut cut_replies = 0;
        loop {
            if self.request.cancel.is_cancelled() {
                return Err(TurnError::Cancelled);
            }
            // The turn's own budget, consulted before spending a model call.
            // This is where the loop re-enters, so a tool loop that never
            // finishes stops here rather than running forever.
            if !allows_step(self.request.max_steps, self.steps) {
                return Err(TurnError::StepLimit {
                    limit: self.request.max_steps,
                });
            }

            if self.compactor.is_some() && !std::mem::take(&mut checked) {
                let pending = overflow == Overflow::Pending;
                match self
                    .compact_before_step(provider, journal, pending, rebuilt)
                    .await?
                {
                    Some(compaction) => {
                        self.compacted(compaction);
                        progress.compacted();
                        rebuilt = true;
                        if pending {
                            overflow = Overflow::Used;
                        }
                        // Measured again before it goes: a request that still
                        // does not fit is not sent (`orchestrator.zig:7347-7350`).
                        continue;
                    }
                    // Nothing could be compacted, so the request cannot be
                    // sent: the turn ends with upstream's error rather than
                    // the provider's refusal (`overflow_recovery_incomplete`,
                    // `orchestrator.zig:7487-7490`).
                    None if pending => {
                        return Err(TurnError::ContextNotReduced {
                            reason: "ContextCapacityExceeded",
                        });
                    }
                    None => {}
                }
            }

            let measured = self.measured.take();
            let completion = match self.step(provider, events).await {
                Ok(Stepped::Completed(completion)) => {
                    self.spent = true;
                    if let (Some(request), Some(input), Some(Compactor(compactor))) = (
                        measured,
                        completion.usage.input_tokens,
                        self.compactor.as_mut(),
                    ) {
                        compactor.answered(&request, input);
                    }
                    *completion
                }
                // Cut short by a steer: the answer as far as it got is the
                // assistant's message, and the turn goes on with the steer
                // (`append_immediate_steering_after_cancel`,
                // `orchestrator.zig:240-261`) -- no `ended before completion`,
                // because it did not end (`fx-interrupt-steer-40x120-bodies/
                // 004-completion.json`). The step after it is measured like
                // any other before it goes.
                Ok(Stepped::Steered { partial, sent }) => {
                    // A request a steer cut off was sent and dropped, so it
                    // may have been billed with nothing to say for how much
                    // (`ambiguous_delivery`, `session_usage.zig:43-53`).
                    if sent {
                        self.spent = true;
                    }
                    self.steps += 1;
                    self.output.push_str(&partial);
                    if !partial.is_empty() {
                        journal.record(SessionEvent::AssistantMessage {
                            text: partial.clone(),
                            tool_calls: Vec::new(),
                            raw_content: Vec::new(),
                            responses_state: Vec::new(),
                            wire: None,
                            model: None,
                        });
                        self.suffix
                            .push(Message::assistant(Some(&partial), Vec::new()));
                    }
                    let steers = self.waiting_steers(false);
                    self.tell_steers(steers, events, journal);
                    progress.asked();
                    rebuilt = false;
                    continue;
                }
                // Too large for the model's window: compacted once and asked
                // again, when there is something to compact and nothing of
                // the answer was shown (`shouldRecoverContextOverflow`,
                // `orchestrator.zig:4453-4466`, `:8099-8124`).
                Err(TurnError::Provider(err))
                    if self.compactor.is_some()
                        && overflow == Overflow::Ready
                        && self.has_compactable_context()
                        && self.partial.is_empty()
                        && !self.request.cancel.is_cancelled()
                        && is_context_overflow(&err) =>
                {
                    overflow = Overflow::Pending;
                    rebuilt = false;
                    continue;
                }
                Err(err) => return Err(err),
            };
            rebuilt = false;
            self.steps += 1;
            self.output.push_str(&completion.text);
            cut_replies = match completion.finish_reason {
                FinishReason::Length => cut_replies + 1,
                _ => 0,
            };

            // A provider failure is terminal whatever else the completion
            // carried; running tools it named would be acting on a step the
            // provider says did not finish.
            if completion.finish_reason == FinishReason::ProviderError {
                return Err(TurnError::ProviderFailure {
                    detail: completion
                        .provider_detail
                        .unwrap_or_else(|| "the provider gave no detail".to_string()),
                });
            }

            if completion.tool_calls.is_empty() {
                // The answering step's own evidence, recorded through the same
                // guard the tool-calling step uses.
                record_assistant(journal, &completion, &self.request.model);
                // **The last boundary a steer can reach the turn at**: one sent
                // while this answer arrived is told now, after it, and the turn
                // goes on (`append_pending_steering_after_assistant`,
                // `orchestrator.zig:215-238`). Finding none closes the turn to
                // steers, so a prompt sent from here on is the next turn's.
                if completion.finish_reason != FinishReason::ToolCalls {
                    progress.answered();
                    // What this answer leaves the goal at, or nothing: the
                    // turn then goes on with it.
                    let left = crate::goal::closing(&completion.text).1.or_else(|| {
                        if progress.stalled() {
                            Some(Status::NoProgress)
                        } else {
                            (!allows_step(self.request.max_steps, self.steps))
                                .then_some(Status::Budget)
                        }
                    });
                    let stopped = self.request.cancel.is_cancelled();
                    let follow = self.goal.is_some() && left.is_none() && !stopped;
                    let steers = self.waiting_steers(!follow);
                    if follow || !steers.is_empty() {
                        self.suffix.push(if completion.raw_content.is_empty() {
                            Message::assistant(Some(&completion.text), Vec::new())
                        } else {
                            Message::assistant_raw(completion.raw_content.clone(), Vec::new())
                        });
                    }
                    if !steers.is_empty() {
                        self.tell_steers(steers, events, journal);
                        progress.asked();
                        continue;
                    }
                    if follow {
                        self.suffix.push(Message::user(crate::goal::CONTINUE));
                        journal.record(SessionEvent::Steered {
                            text: crate::goal::CONTINUE.into(),
                            source: SteerSource::Goal,
                        });
                        let text = crate::goal::BETWEEN_ANSWERS;
                        events
                            .emit(&Event::AssistantDelta { text: text.into() })
                            .map_err(TurnError::Sink)?;
                        self.output.push_str(text);
                        continue;
                    }
                    if let (Some(goal), Some(left)) = (&mut self.goal, left) {
                        goal.status = left;
                    }
                    if stopped && self.goal.is_some() {
                        return Err(TurnError::Cancelled);
                    }
                }
                return match completion.finish_reason {
                    FinishReason::ToolCalls => Err(TurnError::EmptyToolCallFinish),
                    // `stop`, `length`, `content-filter`, and `other` all end
                    // the turn with whatever text arrived. Only `length` and
                    // `content-filter` mean the answer is cut short, and the
                    // finish reason travels in the outcome so a caller can say
                    // so.
                    _ => Ok(self.outcome(completion)),
                };
            }

            // The model ran out of room mid-call. It is told so in place of the
            // call's result and goes on ([`Completion::settle_cut_calls`]),
            // until it has done it once too often: then nothing of the reply
            // runs, and what it said is the turn's last step (`decide`,
            // `output_limit.zig:56-67` at v0.0.21).
            if let (MAX_CUT_REPLIES.., Some(cut)) = (cut_replies, completion.tool_calls.last()) {
                let tool = cut.name.clone();
                self.partial = completion.text;
                return Err(TurnError::ToolCallTruncated { tool });
            }

            // A steer sent while the calls run waits for their results
            // (`hasSteeringWaitBoundaryLocked`, `worker_runtime.zig:1688`), and
            // until then the person may still take it back.
            if let Some(steering) = &self.steering {
                steering.tool_running(true);
            }
            let before = self.suffix.len();
            let ran = self.execute_tool_calls(&completion, events, journal).await;
            if let Some(steering) = &self.steering {
                steering.tool_running(false);
            }
            ran?;
            self.exchange_ends.push(self.suffix.len());
            let stalled = self.goal.is_some() && {
                progress.worked(&completion.tool_calls, &self.suffix[before..]);
                progress.stalled()
            };
            // After the results, before the next request
            // (`observe_steering_boundary`, `orchestrator.zig:157-178`).
            let steers = self.waiting_steers(stalled);
            if !steers.is_empty() {
                self.tell_steers(steers, events, journal);
                progress.asked();
            } else if let Some(goal) = self.goal.as_mut().filter(|_| stalled) {
                goal.status = Status::NoProgress;
                return Ok(self.outcome(completion));
            }
        }
    }

    /// The turn as `completion`, its last step, ended it.
    fn outcome(&mut self, completion: Completion) -> TurnOutcome {
        TurnOutcome {
            output: std::mem::take(&mut self.output),
            steps: self.steps,
            usage: completion.usage,
            finish_reason: completion.finish_reason,
        }
    }

    /// What the person has sent into the turn and the turn has not yet told
    /// the model, taken now. `last` is the model's answer's boundary, where
    /// finding nothing closes the turn to steers ([`Steering::take_or_close`]).
    ///
    /// A turn the person has stopped takes none: the stop outranks the steer,
    /// and the band drops it with the queue.
    fn waiting_steers(&self, last: bool) -> Vec<crate::agent::Steer> {
        let Some(steering) = &self.steering else {
            return Vec::new();
        };
        if self.request.cancel.is_cancelled() {
            return Vec::new();
        }
        if last {
            steering.take_or_close()
        } else {
            steering.take()
        }
    }

    /// Tells the model `steers`: each as a user message in upstream's wrapper,
    /// recorded as the words the person typed, and announced to whoever shows
    /// the turn.
    fn tell_steers(
        &mut self,
        steers: Vec<crate::agent::Steer>,
        events: &mut dyn EventSink,
        journal: &mut dyn TurnJournal,
    ) {
        if steers.is_empty() {
            return;
        }
        for steer in &steers {
            self.suffix
                .push(Message::user(crate::agent::steering::message(&steer.text)));
            journal.record(SessionEvent::Steered {
                text: steer.text.clone(),
                source: SteerSource::User,
            });
        }
        events.steered(&steers);
    }

    /// Runs one step's tool calls and extends the conversation with the result.
    ///
    /// Checks first, executions second. Both checks cover the whole step before
    /// anything runs, so a step with one bad call does not leave the workspace
    /// half-read and the conversation half-written.
    ///
    /// **What the user said while approving travels with the step, not with the
    /// call.** A sentence typed beside an approval is buffered per call and
    /// delivered after every result of the step; [`Self::flush_amendments`]
    /// says why after, and which exits deliver it. It is context and never
    /// authority: the call that ran is the call that was judged.
    ///
    /// **Async for one reason: the step has to be interruptible between its
    /// calls.** Every executor here is synchronous, and one of them --
    /// `ask_user_question`, and an `ask`-mode approval inside any of the others
    /// -- parks this thread for as long as a person takes to answer. The stop
    /// the person then types arrives while this loop is between two calls, and
    /// a loop with no await in it gives whoever is driving this turn no moment
    /// to record it: the flag this function reads is set by that driver
    /// (`crate::tui::worker`'s `raced_against_control`, `crate::app`'s signal
    /// handler), so without the yield below the check would read a flag nobody
    /// has been able to write yet and the rest of the step would run.
    async fn execute_tool_calls(
        &mut self,
        completion: &Completion,
        events: &mut dyn EventSink,
        journal: &mut dyn TurnJournal,
    ) -> Result<(), TurnError> {
        let registry = Registry::builtin();
        let mut settled = Cow::Borrowed(completion);
        let cut = match completion.finish_reason {
            FinishReason::Length => settled.to_mut().settle_cut_calls(),
            _ => Vec::new(),
        };
        let completion = settled.as_ref();

        // A result correlates to a call by id, so two calls sharing one id
        // cannot both be answered. Ids already in the prompt count too: the
        // Gateway rejects a prompt that reuses one.
        let mut announced = self.announced_call_ids();
        for call in &completion.tool_calls {
            if self.request.tools.bash_only() && (call.name != "terminal" || self.tools.is_empty())
            {
                return Err(TurnError::ToolCallUnsupported {
                    tool: call.name.clone(),
                });
            }
            if announced.contains(&call.id) {
                return Err(TurnError::DuplicateToolCallId {
                    call_id: call.id.clone(),
                });
            }
            announced.push(call.id.clone());
        }
        for call in &completion.tool_calls {
            // A server's own tool is known once this turn has selected it --
            // its schema went out with the request
            // ([`Registry::advertisement_for`]) -- or, called without that, once
            // it resolves to a live tool and is selected now; either way the
            // call is judged as every MCP call is
            // ([`crate::tools::mcp::select_unselected`]).
            if registry.spec(&call.name).is_none()
                && !crate::tools::mcp::select_unselected(&self.request.tools, &call.name)
            {
                return Err(TurnError::ToolCallUnsupported {
                    tool: call.name.clone(),
                });
            }
        }

        // The assistant turn goes in exactly as the provider sent it: its text,
        // then its calls in order. The next request has to show the model what
        // it asked for, not xfx's paraphrase of it.
        //
        // When the provider sent its own content blocks, "exactly as it sent
        // them" stops being a figure of speech. Anthropic signs its reasoning
        // blocks and verifies the signature when they come back in a tool
        // continuation, so a rebuilt-from-text assistant turn is answered with a
        // 400 at the next step. The blocks are replayed verbatim instead.
        self.suffix.push(if completion.raw_content.is_empty() {
            Message::assistant(Some(&completion.text), completion.tool_calls.clone())
        } else {
            Message::assistant_raw(
                completion.raw_content.clone(),
                completion.tool_calls.clone(),
            )
        });
        record_assistant(journal, completion, &self.request.model);

        // What the user said while answering this step's approvals, in call
        // order. **Function-local, never a field**: a buffer on `self` would
        // survive an early return and hand one call's sentence to the next
        // call, or to the next step. Here, a panic unwinds it, a cancellation
        // drops it, and the two flush sites below consume it exactly once.
        let mut amendments: Vec<(String, String)> = Vec::new();

        for call in &completion.tool_calls {
            // **Before this call is admitted at all.** The turn was stopped
            // while an earlier call of this same step was running -- a Ctrl-C
            // typed at the panel that call was parked in, a shutdown, a signal
            // -- and the calls behind it are work nobody asked for any more. The
            // step is abandoned here rather than at the top of `drive`, because
            // by then the file would already be written.
            if self.request.cancel.is_cancelled() {
                return Err(TurnError::Cancelled);
            }

            let spec = registry.spec(&call.name);
            // Before the call is admitted, not after it runs: a rule about the
            // directory this call is about to touch is worth nothing once the
            // file has already been written. A server's own tool names no
            // path of this workspace's, whatever its arguments call `path`.
            if spec.is_some() {
                if let Some(target) = target_path(call.input.get("path")) {
                    if let Some(delta) = self.context.admit_target(&target) {
                        self.overlay.push(delta);
                    }
                }
            }

            let shown = match spec {
                Some(spec) => self.request.tools.shown(spec, &call.input),
                None => crate::tools::mcp::shown(&call.name),
            };
            events
                .emit(&Event::ToolStart {
                    call_id: call.id.clone(),
                    tool: call.name.clone(),
                    shown,
                })
                .map_err(TurnError::Sink)?;

            // Checked above, so the registry cannot refuse the name here; the
            // error is still mapped rather than unwrapped, because a panic in a
            // turn would lose the terminal event the caller is owed.
            let result = match spec {
                _ if cut.contains(&call.id) => crate::tools::ToolResult::failure(CUT_CALL),
                Some(_) => registry
                    .execute(call, &self.request.tools)
                    .map_err(|err| TurnError::ToolCallUnsupported { tool: err.name })?,
                None => crate::tools::mcp::call(call, &self.request.tools)
                    .clipped(&call.name, self.request.tools.limits().max_output_bytes),
            };

            events
                .emit(&Event::ToolResult {
                    call_id: call.id.clone(),
                    tool: call.name.clone(),
                    ok: result.ok,
                    detail: result.detail.to_string(),
                    outcome: result.outcome,
                    changes: result.changes,
                })
                .map_err(TurnError::Sink)?;

            // With what the row said beyond `ok`, so a resumed session's row
            // says it again (`crate::session::ToolEnding`).
            journal.record(SessionEvent::ToolResult {
                call_id: call.id.clone(),
                tool: call.name.clone(),
                ok: result.ok,
                output: result.output.clone(),
                ending: recorded_ending(result.outcome),
                lines: result.changes.map(|changes| LineCounts {
                    added: changes.added as u64,
                    removed: changes.removed as u64,
                }),
                change: result.change.as_deref().map(|change| RecordedChange {
                    before: change.before.clone(),
                    after: change.after.clone(),
                    first_line: change.first_line as u64,
                    lines_below: change.lines_below as u64,
                }),
            });
            let images: Vec<crate::image::ToolImage> = result
                .image
                .filter(|_| result.ok)
                .map(|image| vec![*image])
                .unwrap_or_default();
            if !images.is_empty() {
                journal.attach_tool_images(&call.id, &images);
            }
            if let Some(change) = &result.change {
                journal.change_made(&call.id, change);
            }
            if let Some(presented) = &result.presented {
                journal.presented(&call.id, &call.name, presented);
            }
            // A call that failed is said as one on the wire, and one that was
            // refused as a refusal, as upstream says each (`error-text`,
            // `execution-denied`; `vercel-labs/fx@c1db9191
            // src/gateway/vercel_protocol.zig:742-747`). Only a result that
            // succeeded carries the images it returned.
            let status = if result.ok {
                ResultStatus::Success
            } else if result.outcome == crate::tools::Outcome::Denied {
                ResultStatus::Denied
            } else {
                ResultStatus::Failure
            };
            self.suffix.push(if status == ResultStatus::Success {
                Message::tool_result_with_images(&call.id, &call.name, result.output, images)
            } else {
                Message::tool_ended(&call.id, &call.name, result.output, status)
            });

            // Buffered here, delivered after the loop. Directly after the
            // result push, so only a call that actually ran and was answered
            // can contribute one -- which is what makes the disposition of
            // every exit below decidable rather than incidental.
            if let Some(text) = result.feedback {
                amendments.push((call.id.clone(), String::from(text)));
            }

            // Almost every refusal goes back to the model, which can correct
            // itself. One does not: an authority that stopped describing the
            // filesystem means the premise of the exchange is void, so the turn
            // ends here rather than running the rest of the step or asking for
            // another one.
            if result.fatal {
                // A turn that ends still owes the journal and the reader what
                // the user said about the calls that ran. Nothing is sent --
                // this returns an error, so there is no next request -- but a
                // resumed session can read it.
                //
                // **[`SinkRefusal::JournalOn`], and the journal is why.** This
                // turn is already ending for a reason of its own, and the log
                // is the only copy left: a stream that has gone must cost the
                // echo and nothing else, or a display failure would silently
                // take the sentence about the very call whose authority was
                // revoked. Under `Stop` the first refusal would drop every
                // amendment of the step, which is the defect this arm exists
                // to not have.
                let shown =
                    self.flush_amendments(events, journal, amendments, SinkRefusal::JournalOn);
                let revoked = TurnError::ToolAuthorityRevoked {
                    tool: call.name.clone(),
                    detail: result.detail.into_string(),
                };
                // Two failures and one `TurnError`, so one of them is reported
                // and the other is **superseded** -- which is a different claim
                // from "handled", and is only defensible because the line above
                // has already put every sentence in the journal. The revocation
                // is what ends the turn and what the user must act on; a reader
                // whose stream refused the sentence cannot be told anything
                // either way. Written as a branch rather than as a discarded
                // binding so the ruling is read at the point it is made, and
                // total rather than wildcarded so an error kind added to the
                // flush later cannot be folded into the revocation by default.
                return Err(match shown {
                    Ok(()) | Err(TurnError::Sink(_)) => revoked,
                    Err(other) => other,
                });
            }

            // **The moment a stop can be recorded.** The call above ran to
            // completion and its result is already in the conversation and the
            // journal, so nothing is half-done; what this hands back is the
            // chance for the driver to see the message the user sent while that
            // call had this thread -- and, with it, to set the flag the top of
            // the next iteration reads. One poll, taken once per call, and the
            // only cost on a turn nobody interrupted.
            yield_once().await;
        }

        // **The last call needs this, or the cancellation contract is a
        // fiction.** A stop is *observed* at the yield above and *acted on* at
        // the top of the next iteration -- and after the final call there is no
        // next iteration. Without this check the loop would fall straight into
        // the flush and journal, then send, sentences from a turn the user had
        // already stopped. It is the same predicate the loop head reads, so the
        // one-call case behaves like every multi-call one.
        if self.request.cancel.is_cancelled() {
            drop(amendments);
            return Err(TurnError::Cancelled);
        }
        // **[`SinkRefusal::Stop`] on the ordinary path**, unchanged: this turn
        // is otherwise fine and is about to ask for another completion, so a
        // reader who cannot be told what the user said is a turn that should
        // not go on -- and the sentence is left out of the journal and the
        // prompt rather than recorded as delivered to somebody who never saw
        // it.
        self.flush_amendments(events, journal, amendments, SinkRefusal::Stop)
    }

    /// Puts every amendment of one step into the journal and the prompt, in
    /// call order, **after** every result of that step.
    ///
    /// After, because `llmux/protocol.rs:24-32` merges consecutive user
    /// messages and hoists `tool_result` blocks to the front of the merged one:
    /// a sentence interleaved between two results of a batch would arrive above
    /// the result it was about. The `call_id` keeps the origin, since the
    /// position no longer can.
    ///
    /// Called from exactly two places -- the normal end of a step, and the
    /// `fatal` return -- so that every other exit drops the buffer as a
    /// contract rather than as an accident of where the code happens to return.
    ///
    /// **The stream is written here and nowhere else**, which is what makes the
    /// transcript honest rather than merely prompt. A UI that echoed the
    /// sentence when the key was pressed would be claiming a delivery that had
    /// not happened yet -- and for the two exits that drop the buffer, one that
    /// never will. So all three copies of an amendment are made in this loop:
    /// the reader's, the journal's and the model's, per call, in call order.
    ///
    /// The **emit comes first**, which is the order the result of a call
    /// already uses a few lines above ([`Self::execute_tool_calls`]): a stream
    /// that has gone ends the turn with its own error, and the sentence is left
    /// out of the journal and out of the prompt rather than recorded as
    /// delivered to a reader who never saw it.
    fn flush_amendments(
        &mut self,
        events: &mut dyn EventSink,
        journal: &mut dyn TurnJournal,
        amendments: Vec<(String, String)>,
        refusal: SinkRefusal,
    ) -> Result<(), TurnError> {
        // The first refusal, kept rather than returned at once under
        // [`SinkRefusal::JournalOn`]. Once the stream has refused, the rest of
        // the batch is journaled without being offered to it again: a second
        // write to a pipe that has gone is noise, and this is what keeps
        // "shown" and "journaled" two answers rather than one.
        let mut refused: Option<io::Error> = None;
        for (call_id, text) in amendments {
            if refused.is_none() {
                if let Err(err) = events.emit(&Event::ToolFeedback {
                    call_id: call_id.clone(),
                    text: text.clone(),
                }) {
                    match refusal {
                        SinkRefusal::Stop => return Err(TurnError::Sink(err)),
                        SinkRefusal::JournalOn => refused = Some(err),
                    }
                }
            }
            journal.record(SessionEvent::ToolFeedback {
                call_id,
                text: text.clone(),
            });
            self.suffix.push(Message::user(text));
        }
        match refused {
            Some(err) => Err(TurnError::Sink(err)),
            None => Ok(()),
        }
    }

    /// Every tool call id already in the prompt.
    fn announced_call_ids(&self) -> Vec<String> {
        self.history
            .iter()
            .chain(self.suffix.iter())
            .flat_map(|message| message.content.iter())
            .filter_map(|part| match part {
                ContentPart::ToolCall(call) => Some(call.id.clone()),
                _ => None,
            })
            .collect()
    }

    /// Runs one model step, spending at most `max_attempts` transport attempts.
    /// Asks the compactor about the request this step would send, and counts
    /// its notes requests among the turn's ([`Self::spent`]).
    async fn compact_before_step(
        &mut self,
        provider: &dyn Provider,
        journal: &mut dyn TurnJournal,
        overflow: bool,
        rebuilt: bool,
    ) -> Result<Option<StepCompaction>, TurnError> {
        let conversation = self.completion_request();
        let measured = measure(&conversation);
        let Some(Compactor(compactor)) = self.compactor.as_mut() else {
            return Ok(None);
        };
        let answer = compactor
            .before_step(StepCheck {
                request: measured.request,
                fixed: measured.fixed,
                conversation: &conversation,
                overflow,
                compactable: !rebuilt,
                step: self.steps,
                provider,
                journal,
            })
            .await;
        self.spent |= compactor.spent();
        if matches!(answer, Err(TurnError::Cancelled)) {
            self.compaction_stop = compactor.stopped();
        }
        // The request goes as it was measured, unless a compaction rebuilt
        // it, and then it is measured again before it goes.
        self.measured = matches!(answer, Ok(None)).then_some(measured.request);
        answer
    }

    /// Whether anything is left that a compaction could take: before one in
    /// this turn, any history or any step of the turn's own; after one, a step
    /// the turn has made since (`has_compactable_context`,
    /// `orchestrator.zig:8095-8098`).
    fn has_compactable_context(&self) -> bool {
        if self.compacted_in_turn {
            self.suffix_start < self.suffix.len()
        } else {
            !self.history.is_empty() || !self.suffix.is_empty()
        }
    }

    /// Takes a compaction's history, and its share of this turn's own steps.
    fn compacted(&mut self, compaction: StepCompaction) {
        self.compacted_in_turn = true;
        self.history = compaction.history;
        // The start of exchange `exchanges`, counted from the turn's first:
        // right after the results of the step before it, so the steers that
        // followed those results stay with the step they came before -- or
        // past every step, and the steers after the last, when it took them
        // all (`retainedMessageOffset`, `orchestrator.zig:7432-7433`). None of
        // the turn's own when it took none.
        self.suffix_start = match compaction.exchanges {
            0 => 0,
            taken if taken >= self.exchange_ends.len() => self.suffix.len(),
            taken => self.exchange_ends[taken - 1],
        };
    }

    async fn step(
        &mut self,
        provider: &dyn Provider,
        events: &mut dyn EventSink,
    ) -> Result<Stepped, TurnError> {
        let request = self.completion_request();
        let mut attempt = 0u32;
        loop {
            // A steer already waiting is told before anything is sent: a
            // request the model would answer without it is a request spent on
            // a question the person has since changed.
            if self.steering.as_ref().is_some_and(Steering::pending) {
                return Ok(Stepped::Steered {
                    partial: String::new(),
                    sent: false,
                });
            }
            if attempt >= self.request.max_attempts {
                return Err(TurnError::AttemptLimit {
                    limit: self.request.max_attempts,
                });
            }
            attempt += 1;
            if attempt > 1 {
                events.retry_started(attempt, self.request.max_attempts);
            }

            let mut deltas = StepDeltas {
                events: &mut *events,
                delivered: false,
                tail: self.goal.is_some().then(String::new),
                text: String::new(),
                error: None,
                streamed: Streamed::default(),
            };
            // Raced against a steer, which cuts the answer where it has got
            // to: the stream is dropped -- and its connection with it -- and
            // what was delivered of it is the assistant's message. The stream
            // is preferred when both are ready: an answer that has completed
            // takes the steer at its own boundary instead.
            let outcome = match self.steering.clone() {
                Some(steering) => {
                    tokio::select! {
                        biased;
                        outcome = provider.stream(&request, &mut deltas) => Some(outcome),
                        () = steering.arrived() => None,
                    }
                }
                None => Some(provider.stream(&request, &mut deltas).await),
            };
            let flushed = deltas.flush();
            let Some(outcome) = outcome else {
                let sink_failure = deltas.error.take().or(flushed.err());
                let partial = std::mem::take(&mut deltas.text);
                // Cut short, it is settled as a stopped attempt is: at the
                // estimate of what it streamed, for no usage will come
                // (`finishTokenRequestWithoutUsage`, `telemetry.zig:149-155`).
                self.written = self
                    .written
                    .saturating_add(tokens::settled_output(None, &deltas.streamed));
                events.output_tokens(Progress::Settled(self.written));
                if let Some(err) = sink_failure {
                    return Err(TurnError::Sink(err));
                }
                self.partial.clear();
                return Ok(Stepped::Steered {
                    partial,
                    sent: true,
                });
            };
            let delivered = deltas.delivered;
            let streamed = deltas.streamed;
            // What reached the user, kept for a turn that ends here; a step
            // that completes records its own text instead.
            self.partial = std::mem::take(&mut deltas.text);
            // An attempt that failed is reported as that, not as the words it
            // left behind.
            let sink_failure = deltas
                .error
                .take()
                .or(flushed.err().filter(|_| outcome.is_ok()));
            // The attempt is over whichever way it went, and it is settled
            // here, before any of the ways out below: at what the provider
            // reported, or at the estimate of what it streamed when the
            // provider said nothing or the attempt failed or was stopped
            // (`vercel-labs/fx@c1db9191
            // src/core/agent/runtime/orchestrator.zig:7577`, `:8176`). A
            // retried step therefore counts what its lost attempt had written.
            let reported = outcome
                .as_ref()
                .ok()
                .and_then(|completion| completion.usage.output_tokens);
            self.written = self
                .written
                .saturating_add(tokens::settled_output(reported, &streamed));
            events.output_tokens(Progress::Settled(self.written));
            // A sink failure is reported as itself rather than as whatever the
            // provider made of it, so a closed stdout is never read as a
            // protocol failure.
            if let Some(err) = sink_failure {
                return Err(TurnError::Sink(err));
            }

            match outcome {
                Ok(completion) => {
                    self.partial.clear();
                    if attempt > 1 {
                        events.recovered(attempt, self.request.max_attempts);
                    }
                    return Ok(Stepped::Completed(Box::new(completion)));
                }
                Err(err) => {
                    // `delivered` is the decisive fact: once part of an answer
                    // is in front of the user, a replay would produce a second
                    // answer to one question and bill for both.
                    if delivered || !err.is_replayable() || attempt >= self.request.max_attempts {
                        // A request that left and was lost may have been
                        // billed, and nothing will ever say for how much
                        // (`ambiguous_delivery`, `session_usage.zig:43-53`).
                        // One the endpoint refused, or that never left, was
                        // not.
                        if may_have_billed(&err) {
                            self.spent = true;
                        }
                        return Err(TurnError::from(err));
                    }
                    // The failure survived every "do not replay" test, so this
                    // is the one place a retry is allowed -- and it waits first.
                    // Said before the wait, to whoever is showing the turn: the
                    // decision is already made, and the delay is the one
                    // `wait_for_retry` is about to spend (`retry_delay` is a
                    // function of exactly these two values).
                    events.retrying(
                        &err,
                        attempt,
                        self.request.max_attempts,
                        retry_delay(attempt, err.retry_after()),
                    );
                    self.wait_for_retry(&err, attempt).await?;
                }
            }
        }
    }

    /// Waits out the backoff between two attempts.
    ///
    /// Split from [`Self::step`] so the wait is one named decision rather than
    /// something buried in a retry branch.
    async fn wait_for_retry(&self, err: &ProviderError, attempt: u32) -> Result<(), TurnError> {
        let delay = retry_delay(attempt, err.retry_after());
        if delay.is_zero() {
            // Still an explicit cancellation point: a zero delay must not be a
            // hole through which a cancelled turn issues another request.
            return if self.request.cancel.is_cancelled() {
                Err(TurnError::Cancelled)
            } else {
                Ok(())
            };
        }
        wait_before_retry(delay, &self.request.cancel).await
    }

    /// The request for the next model step -- before the first, the request
    /// the turn would open with, which is what an automatic compaction
    /// measures (`crate::agent::compact::Size::due`).
    pub fn completion_request(&self) -> CompletionRequest {
        CompletionRequest {
            model: self.request.model.clone(),
            // Every image too large for this request taken out and named in
            // the text in its place, as upstream projects each request
            // (`withholdOversizedAttachments`, `orchestrator.zig:7215-7226`).
            messages: crate::image::withhold(self.messages()),
            // The turn's list, every step, and after it every MCP tool this
            // turn has selected that the table in force still lets through,
            // decided again at each step as upstream re-reads each selected
            // definition ([`crate::tools::mcp::offered_selected`]).
            // Re-advertising is not redundant: the Gateway is stateless, so a
            // schema omitted from step two is a tool the model no longer has.
            tools: {
                let mut tools = self.tools.clone();
                tools.extend(crate::tools::mcp::offered_selected(&self.request.tools));
                tools
            },
            // `auto`, because every advertised tool is real. Upstream sends
            // it over an empty list too (`vercel_protocol.zig:365-368`).
            tool_choice: ToolChoice::Auto,
        }
    }
}

/// Forwards decoded assistant text to the turn's event sink.
///
/// It also records the one fact the retry decision needs: whether anything was
/// put in front of the user during this attempt.
struct StepDeltas<'a> {
    events: &'a mut dyn EventSink,
    delivered: bool,
    /// In a turn that carries a goal, the end of the text so far that may be
    /// the marker closing it ([`crate::goal::showable`]): held until more of
    /// the answer, or its end, says which.
    tail: Option<String>,
    /// The text the user was shown, in order -- only what was emitted.
    text: String,
    /// The first write failure, kept so the turn can report it as its own.
    error: Option<io::Error>,
    /// What this attempt has written, as the estimates its settlement falls
    /// back on ([`super::tokens::Streamed`]).
    streamed: Streamed,
}

impl StepDeltas<'_> {
    /// Hands over what was held back, once the answer has ended: its closing
    /// marker, or words that only began like one.
    fn flush(&mut self) -> io::Result<()> {
        let tail = self.tail.take().unwrap_or_default();
        if tail.is_empty() || self.error.is_some() {
            return Ok(());
        }
        if crate::goal::closing(&tail).1.is_some() {
            self.events.goal_marker(&tail)?;
        } else {
            self.events
                .emit(&Event::AssistantDelta { text: tail.clone() })?;
        }
        self.text.push_str(&tail);
        Ok(())
    }

    /// Tells the reader what the attempt is writing that it is not shown,
    /// when that has moved: the answer it counts for itself
    /// ([`super::tokens::Progress`]).
    fn unshown_moved(&mut self, before: u64) {
        let now = self.streamed.unshown();
        if now != before {
            self.events.output_tokens(Progress::Unshown(now));
        }
    }
}

impl DeltaSink for StepDeltas<'_> {
    fn reasoning_delta(&mut self, text: &str) {
        let before = self.streamed.unshown();
        self.streamed.reasoning(text);
        self.unshown_moved(before);
    }

    fn tool_input_delta(&mut self, text: &str) {
        let before = self.streamed.unshown();
        self.streamed.tool_input(text);
        self.unshown_moved(before);
    }

    fn text_delta(&mut self, text: &str) -> io::Result<()> {
        self.delivered = true;
        // Counted as it arrived, whether or not the reader took it: the
        // model wrote it either way (`assistant_stream.zig:235-246` counts
        // before it presents).
        self.streamed.content(text);
        let ready = match &mut self.tail {
            None => text.to_string(),
            Some(tail) => {
                tail.push_str(text);
                let ready: String = tail.drain(..crate::goal::showable(tail)).collect();
                if ready.is_empty() {
                    return Ok(());
                }
                ready
            }
        };
        let event = Event::AssistantDelta {
            text: ready.clone(),
        };
        match self.events.emit(&event) {
            Ok(()) => {
                self.text.push_str(&ready);
                Ok(())
            }
            Err(err) => {
                let reported = io::Error::new(err.kind(), err.to_string());
                if self.error.is_none() {
                    self.error = Some(err);
                }
                Err(reported)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::ToolContext;
    use crate::workspace::AccessScope;

    /// A tool context rooted at a real, empty directory.
    ///
    /// The `TempDir` is returned so the caller keeps it alive: a scope whose
    /// root has been deleted is a different test than the one being written.
    fn tools() -> (tempfile::TempDir, ToolContext) {
        let dir = tempfile::tempdir().expect("temporary workspace");
        let scope = AccessScope::primary_only(dir.path()).expect("a usable root");
        (dir, ToolContext::new(scope))
    }

    /// A provider that answers from a script and keeps what it was asked.
    struct Script {
        replies: std::cell::RefCell<Vec<Result<Completion, ProviderError>>>,
        asked: std::cell::RefCell<Vec<CompletionRequest>>,
    }

    impl Script {
        fn new(replies: Vec<Result<Completion, ProviderError>>) -> Self {
            Self {
                replies: std::cell::RefCell::new(replies),
                asked: std::cell::RefCell::new(Vec::new()),
            }
        }
    }

    #[async_trait::async_trait(?Send)]
    impl Provider for Script {
        async fn stream(
            &self,
            request: &CompletionRequest,
            _deltas: &mut dyn DeltaSink,
        ) -> Result<Completion, ProviderError> {
            self.asked.borrow_mut().push(request.clone());
            self.replies.borrow_mut().remove(0)
        }
    }

    fn answer(text: &str) -> Result<Completion, ProviderError> {
        Ok(Completion {
            text: text.to_string(),
            tool_calls: Vec::new(),
            finish_reason: FinishReason::Stop,
            usage: crate::gateway::protocol::Usage::default(),
            provider_detail: None,
            raw_content: Vec::new(),
            wire: crate::provider::Wire::VercelGateway,
            billing: None,
            service_tier: None,
        })
    }

    fn too_large() -> Result<Completion, ProviderError> {
        Err(ProviderError::Status {
            subject: "the Gateway",
            status: 400,
            body: "AI_APICallError: input exceeds the context window".to_string(),
            retryable: false,
            retry_after: None,
        })
    }

    struct Quiet;

    impl EventSink for Quiet {
        fn emit(&mut self, _event: &Event) -> io::Result<()> {
            Ok(())
        }
    }

    /// Each check a compactor was asked: the request's tokens, `overflow`,
    /// `compactable` and the step.
    type Checks = std::rc::Rc<std::cell::RefCell<Vec<(usize, bool, bool, u32)>>>;

    /// Compacts when asked to, replacing the history with one message, and
    /// keeps every question it was asked.
    struct Compacting {
        asked: Checks,
        /// Which checks compact, by their order.
        compact_on: Vec<usize>,
    }

    /// Each count a compactor was told of: the request as it was measured,
    /// and the provider's count of it.
    type Answers = std::rc::Rc<std::cell::RefCell<Vec<(crate::agent::compact::RequestCost, u64)>>>;

    /// Compacts nothing and keeps the counts it is told of.
    struct Counting(Answers);

    #[async_trait::async_trait(?Send)]
    impl StepCompactor for Counting {
        async fn before_step(
            &mut self,
            _check: StepCheck<'_>,
        ) -> Result<Option<StepCompaction>, TurnError> {
            Ok(None)
        }

        fn answered(&mut self, request: &crate::agent::compact::RequestCost, input_tokens: u64) {
            self.0.borrow_mut().push((*request, input_tokens));
        }
    }

    #[async_trait::async_trait(?Send)]
    impl StepCompactor for Compacting {
        async fn before_step(
            &mut self,
            check: StepCheck<'_>,
        ) -> Result<Option<StepCompaction>, TurnError> {
            let mut asked = self.asked.borrow_mut();
            asked.push((
                check.request.text_tokens,
                check.overflow,
                check.compactable,
                check.step,
            ));
            Ok(self
                .compact_on
                .contains(&(asked.len() - 1))
                .then(|| StepCompaction {
                    history: vec![Message::user("<compacted_conversation>")],
                    exchanges: 0,
                }))
        }

        fn spent(&mut self) -> bool {
            self.asked.borrow().len() == 1
        }
    }

    /// What a request says after the instructions: the conversation's texts.
    fn conversation(messages: &[Message]) -> Vec<String> {
        messages
            .iter()
            .filter(|message| message.role != crate::gateway::protocol::Role::System)
            .map(Message::text)
            .collect()
    }

    fn machine(tools: crate::tools::ToolContext) -> TurnMachine {
        TurnMachine::new(TurnRequest {
            images: Vec::new(),
            model: "m".to_string(),
            prompt: "now".to_string(),
            history: vec![
                Message::user("before"),
                Message::assistant(Some("BEFORE"), Vec::new()),
            ],
            max_steps: 4,
            max_attempts: 1,
            cancel: crate::gateway::CancelToken::new(),
            tools,
        })
    }

    #[tokio::test]
    async fn a_compaction_before_a_step_replaces_the_history_that_step_sends() {
        let (_dir, tools) = tools();
        let asked = std::rc::Rc::default();
        let mut turn = machine(tools).with_compactor(Box::new(Compacting {
            asked: std::rc::Rc::clone(&asked),
            compact_on: vec![0],
        }));
        let provider = Script::new(vec![answer("done")]);
        let outcome = turn.run(&provider, &mut Quiet).await.expect("answered");
        assert_eq!(outcome.output, "done");
        // Asked before the step, then again for the rebuilt request, which
        // may not be compacted again before it goes (`orchestrator.zig:7304`).
        let asked = asked.borrow();
        assert_eq!(asked.len(), 2, "{asked:?}");
        assert!(asked[0].2 && !asked[1].2, "{asked:?}");
        assert!(asked[1].0 < asked[0].0, "the rebuilt request is smaller");
        let sent = provider.asked.borrow();
        assert_eq!(
            conversation(&sent[0].messages),
            ["<compacted_conversation>", "now"]
        );
        assert_eq!(
            sent[0].messages[0].text(),
            crate::agent::instructions::base(false),
            "a compaction took xfx's own text"
        );
        // A notes request is the turn's: it has a frame to write.
        assert!(turn.spent);
    }

    #[tokio::test]
    async fn a_request_refused_as_too_large_is_compacted_and_asked_again_once() {
        let (_dir, tools) = tools();
        let asked = std::rc::Rc::default();
        let mut turn = machine(tools).with_compactor(Box::new(Compacting {
            asked: std::rc::Rc::clone(&asked),
            compact_on: vec![1],
        }));
        let provider = Script::new(vec![too_large(), answer("done")]);
        let outcome = turn.run(&provider, &mut Quiet).await.expect("recovered");
        assert_eq!(outcome.output, "done");
        let asked = asked.borrow();
        // Not due before the first; told of the refusal before the second.
        assert_eq!(
            asked
                .iter()
                .map(|(_, overflow, ..)| *overflow)
                .collect::<Vec<_>>(),
            [false, true, false]
        );
        assert_eq!(provider.asked.borrow().len(), 2);
        assert_eq!(
            conversation(&provider.asked.borrow()[1].messages)[0],
            "<compacted_conversation>"
        );
    }

    #[tokio::test]
    async fn a_refusal_nothing_can_be_compacted_for_ends_in_upstream_s_error_and_a_second_is_not_recovered(
    ) {
        let (_one, context) = tools();
        // Nothing compacted: the request cannot go, and the turn ends with
        // upstream's error rather than the provider's words
        // (`overflow_recovery_incomplete`, `orchestrator.zig:7487-7490`;
        // `formatErrorBody`, `app_process_runtime.zig:113-126`).
        let mut turn = machine(context).with_compactor(Box::new(Compacting {
            asked: std::rc::Rc::default(),
            compact_on: Vec::new(),
        }));
        let provider = Script::new(vec![too_large()]);
        let err = turn.run(&provider, &mut Quiet).await.expect_err("refused");
        assert_eq!(err.to_string(), "request failed: ContextCapacityExceeded");
        assert_eq!(provider.asked.borrow().len(), 1);

        // Compacted once and refused again: the second stands.
        let (_two, context) = tools();
        let mut turn = machine(context).with_compactor(Box::new(Compacting {
            asked: std::rc::Rc::default(),
            compact_on: vec![1],
        }));
        let provider = Script::new(vec![too_large(), too_large()]);
        assert!(turn.run(&provider, &mut Quiet).await.is_err());
        assert_eq!(provider.asked.borrow().len(), 2);

        // And a turn with no compactor is not recovered at all.
        let (_three, context) = tools();
        let provider = Script::new(vec![too_large()]);
        assert!(machine(context).run(&provider, &mut Quiet).await.is_err());
    }

    /// Fails every check with `error`.
    struct Failing(fn() -> TurnError);

    #[async_trait::async_trait(?Send)]
    impl StepCompactor for Failing {
        async fn before_step(
            &mut self,
            _check: StepCheck<'_>,
        ) -> Result<Option<StepCompaction>, TurnError> {
            Err((self.0)())
        }
    }

    #[derive(Default)]
    struct Kept(Vec<SessionEvent>);

    impl TurnJournal for Kept {
        fn record(&mut self, event: SessionEvent) {
            self.0.push(event);
        }

        fn change_made(&mut self, _call_id: &str, _change: &crate::permission::ApprovalDiff) {}

        fn presented(&mut self, _call_id: &str, _tool: &str, _text: &str) {}

        fn attach_images(&mut self, _images: &[crate::image::Image]) -> Option<std::path::PathBuf> {
            None
        }

        fn attach_tool_images(&mut self, _call_id: &str, _images: &[crate::image::ToolImage]) {}

        fn state(&self) -> Option<&crate::session::DurableState> {
            None
        }
    }

    /// A turn whose compaction sent a notes request has a `usage_recorded`
    /// frame to write even when its own first request is then refused -- a
    /// status, which reached no model -- as the turn's frame was due when
    /// the notes request was a ledger entry. Its totals stay absent.
    #[tokio::test]
    async fn a_turn_a_compaction_spent_on_writes_its_frame_though_its_request_is_refused() {
        let (_dir, context) = tools();
        let asked = std::rc::Rc::default();
        let mut turn = machine(context).with_compactor(Box::new(Compacting {
            asked: std::rc::Rc::clone(&asked),
            compact_on: vec![0],
        }));
        let provider = Script::new(vec![Err(ProviderError::Status {
            subject: "the Gateway",
            status: 400,
            body: "bad request".to_string(),
            retryable: false,
            retry_after: None,
        })]);
        let mut journal = Kept::default();
        turn.run_journaled(&provider, &mut Quiet, &mut journal)
            .await
            .expect_err("refused");
        let frames: Vec<&SessionEvent> = journal
            .0
            .iter()
            .filter(|event| matches!(event, SessionEvent::UsageRecorded { .. }))
            .collect();
        assert_eq!(
            frames,
            [&SessionEvent::UsageRecorded {
                input_tokens: None,
                output_tokens: None,
                turn_output_tokens: Some(0),
            }]
        );

        // Without the compaction it is a turn refused before any request
        // reached a model: no frame.
        let (_two, context) = tools();
        let mut turn = machine(context);
        let provider = Script::new(vec![Err(ProviderError::Status {
            subject: "the Gateway",
            status: 400,
            body: "bad request".to_string(),
            retryable: false,
            retry_after: None,
        })]);
        let mut journal = Kept::default();
        turn.run_journaled(&provider, &mut Quiet, &mut journal)
            .await
            .expect_err("refused");
        assert!(!journal
            .0
            .iter()
            .any(|event| matches!(event, SessionEvent::UsageRecorded { .. })));
    }

    #[tokio::test]
    async fn a_compaction_the_first_request_needed_that_failed_leaves_no_turn_and_a_stopped_one_does(
    ) {
        // `finishExecutionOnlyFailureIfNeeded`, `finalization.zig:213-246`:
        // nothing ran, so nothing of the turn is kept.
        let (_one, context) = tools();
        let mut turn =
            machine(context).with_compactor(Box::new(Failing(|| TurnError::ContextNotReduced {
                reason: "ModelFailed",
            })));
        let provider = Script::new(Vec::new());
        let mut journal = Kept::default();
        let err = turn
            .run_journaled(&provider, &mut Quiet, &mut journal)
            .await
            .expect_err("refused");
        assert!(matches!(err, TurnError::ContextNotReduced { .. }));
        assert!(journal.0.is_empty(), "{:?}", journal.0);
        assert!(provider.asked.borrow().is_empty());

        // Stopped: asked and stopped (`persistCompactionInterruptedTurnOnce`,
        // `orchestrator.zig:7413-7423`).
        let (_two, context) = tools();
        let mut turn = machine(context).with_compactor(Box::new(Failing(|| TurnError::Cancelled)));
        let mut journal = Kept::default();
        assert!(matches!(
            turn.run_journaled(&provider, &mut Quiet, &mut journal)
                .await,
            Err(TurnError::Cancelled)
        ));
        let kinds: Vec<&str> = journal.0.iter().map(SessionEvent::kind).collect();
        assert_eq!(kinds, ["user_message", "turn_concluded"]);
        assert!(provider.asked.borrow().is_empty());
    }

    #[tokio::test]
    async fn a_turn_stopped_before_it_began_is_asked_and_stopped_and_measures_nothing() {
        // `orchestrator.zig:5923-5948@481104fd`: a stop that came before the
        // turn plans its request -- in the catalog's wait, say -- ends it
        // interrupted, its prompt kept, before any compaction is measured.
        // Here a compactor that would compact the first request is never
        // asked, nothing is sent, and the log has the prompt and the stop.
        let (_dir, context) = tools();
        let asked: Checks = std::rc::Rc::default();
        let mut turn = machine(context).with_compactor(Box::new(Compacting {
            asked: std::rc::Rc::clone(&asked),
            compact_on: vec![0],
        }));
        turn.request.cancel.cancel();
        let provider = Script::new(vec![answer("never")]);
        let mut journal = Kept::default();
        assert!(matches!(
            turn.run_journaled(&provider, &mut Quiet, &mut journal)
                .await,
            Err(TurnError::Cancelled)
        ));
        assert!(asked.borrow().is_empty(), "measured: {:?}", asked.borrow());
        assert!(provider.asked.borrow().is_empty());
        assert_eq!(
            journal.0,
            [
                SessionEvent::UserMessage {
                    text: "now".to_string()
                },
                SessionEvent::TurnConcluded {
                    outcome: TurnConclusion::Interrupted {
                        reason: TurnError::Cancelled.to_string(),
                        terminal_reason: Some(TerminalReason::Cancelled),
                        cancellation_origin: CancellationOrigin::Turn,
                    }
                }
            ]
        );
    }

    #[tokio::test]
    async fn a_step_a_steer_continues_is_measured_and_compacted_like_any_other() {
        // The steer is told at the step's boundary and the step after it is a
        // new request (`append_immediate_steering_after_cancel`,
        // `orchestrator.zig:240-261`), which the per-step check measures as
        // it measures every request (`orchestrator.zig:7286-7322`).
        let (_dir, tools) = tools();
        let steering = crate::agent::Steering::new();
        steering.open();
        assert!(steering.offer(1, "also this".to_string()));
        let asked: Checks = std::rc::Rc::default();
        let mut turn = machine(tools)
            .with_steering(steering)
            .with_compactor(Box::new(Compacting {
                asked: std::rc::Rc::clone(&asked),
                compact_on: vec![1],
            }));
        let provider = Script::new(vec![answer("done")]);
        let outcome = turn.run(&provider, &mut Quiet).await.expect("answered");
        assert_eq!(outcome.output, "done");
        let asked = asked.borrow();
        // Before the step the steer cut, before the step it continued with
        // (compacted), and before the rebuilt request.
        assert_eq!(asked.len(), 3, "{asked:?}");
        assert!(asked[1].2 && !asked[2].2, "{asked:?}");
        let sent = provider.asked.borrow();
        assert_eq!(sent.len(), 1);
        let texts = conversation(&sent[0].messages);
        assert_eq!(texts[0], "<compacted_conversation>");
        assert_eq!(texts[1], "now");
        assert!(texts[2].contains("also this"), "{texts:?}");
    }

    #[tokio::test]
    async fn the_provider_s_count_of_each_request_is_told_with_the_request_as_it_was_measured() {
        // `storeRequestTokenCalibration`, `orchestrator.zig:8873-8885`: the
        // count pairs with what was measured of the request it counted.
        let (_dir, context) = tools();
        let told: Answers = std::rc::Rc::default();
        let mut turn =
            machine(context).with_compactor(Box::new(Counting(std::rc::Rc::clone(&told))));
        let mut counted = answer("done").expect("an answer");
        counted.usage.input_tokens = Some(1234);
        let provider = Script::new(vec![Ok(counted)]);
        turn.run(&provider, &mut Quiet).await.expect("answered");
        let (request, input) = {
            let told = told.borrow();
            assert_eq!(told.len(), 1, "{told:?}");
            told[0]
        };
        assert_eq!(input, 1234);
        let sent = provider.asked.borrow()[0].body().expect("a body");
        assert_eq!(request.bytes, sent.len());
        assert_eq!(
            request.text_tokens,
            crate::agent::compact::text_tokens(&sent)
        );
        assert_eq!(request.images, None);

        // A request with no count is told of nothing.
        let (_two, context) = tools();
        let told: Answers = std::rc::Rc::default();
        let mut turn =
            machine(context).with_compactor(Box::new(Counting(std::rc::Rc::clone(&told))));
        turn.run(&Script::new(vec![answer("done")]), &mut Quiet)
            .await
            .expect("answered");
        assert!(told.borrow().is_empty());
    }

    #[test]
    fn a_request_s_images_are_measured_apart_from_its_text_and_known_by_their_bytes() {
        // `measureProviderRequest`, `prompt_context.zig:71-151`.
        let with = |bytes: &[u8]| CompletionRequest {
            model: "m".to_string(),
            messages: vec![
                Message::system("be brief"),
                Message::user_with_images(
                    "look",
                    [ContentPart::Image {
                        id: 1,
                        media_type: crate::image::MediaType::Png,
                        data: std::sync::Arc::from(bytes),
                        saved: None,
                    }],
                ),
            ],
            tools: Vec::new(),
            tool_choice: crate::gateway::protocol::ToolChoice::None,
        };
        let one = measure(&with(b"picture one"));
        let same = measure(&with(b"picture one"));
        let other = measure(&with(b"picture two"));
        assert!(one.request.images.is_some());
        assert_eq!(one.request.images, same.request.images);
        assert_ne!(one.request.images, other.request.images);
        let text_only = measure(&CompletionRequest {
            messages: vec![Message::system("be brief"), Message::user("look")],
            ..with(b"")
        });
        assert_eq!(text_only.request.images, None);
        assert_eq!(one.request.text_tokens, text_only.request.text_tokens);
        assert!(one.request.bytes > text_only.request.bytes);
        // The part a compaction cannot shrink: the instructions alone.
        assert_eq!(one.fixed, text_only.fixed);
        assert!(one.fixed.expect("built").bytes < text_only.request.bytes);
    }

    #[test]
    fn a_compaction_inside_a_turn_keeps_a_steer_with_the_step_after_it() {
        // `selectRecentContext`, `window.zig:219-224`: a steer after step
        // one's results goes with step two, so a compaction of one exchange
        // keeps it; one of both keeps nothing of the turn's own.
        let (_dir, tools) = tools();
        let mut turn = machine(tools);
        let call = |id: &str| crate::gateway::protocol::ToolCall {
            id: id.to_string(),
            name: "read_file".to_string(),
            input: serde_json::json!({ "path": "a.txt" }),
        };
        turn.suffix.push(Message::assistant(None, vec![call("c1")]));
        turn.suffix
            .push(Message::tool_result("c1", "read_file", "one"));
        turn.exchange_ends.push(turn.suffix.len());
        turn.suffix.push(Message::user("also this"));
        turn.suffix.push(Message::assistant(None, vec![call("c2")]));
        turn.suffix
            .push(Message::tool_result("c2", "read_file", "two"));
        turn.exchange_ends.push(turn.suffix.len());
        let compaction = |exchanges| StepCompaction {
            history: vec![Message::user("<compacted_conversation>")],
            exchanges,
        };
        turn.compacted(compaction(1));
        let texts = conversation(&turn.messages());
        assert_eq!(texts[..3], ["<compacted_conversation>", "now", "also this"]);
        assert_eq!(texts.len(), 5);
        turn.compacted(compaction(2));
        assert_eq!(conversation(&turn.messages()).len(), 2);
        turn.compacted(compaction(0));
        assert_eq!(conversation(&turn.messages()).len(), 7);
    }

    #[test]
    fn a_refusal_is_an_overflow_by_its_status_or_its_words() {
        // `isContextOverflowFailure`, `orchestrator.zig:4428-4445`.
        let refused = |status: u16, body: &str| ProviderError::Status {
            subject: "the Gateway",
            status,
            body: body.to_string(),
            retryable: false,
            retry_after: None,
        };
        assert!(is_context_overflow(&refused(413, "")));
        for words in [
            "{\"error\":{\"code\":\"context_length_exceeded\"}}",
            "This model's MAXIMUM CONTEXT LENGTH is 8192 tokens",
            "prompt is too long: 220000 tokens > 200000 maximum",
            "Too many input tokens",
        ] {
            assert!(is_context_overflow(&refused(400, words)), "{words}");
        }
        assert!(!is_context_overflow(&refused(400, "invalid tool schema")));
        assert!(!is_context_overflow(&refused(429, "prompt is too long")));
        assert!(!is_context_overflow(&ProviderError::Cancelled));
    }

    #[test]
    fn zero_is_unbounded_and_a_bound_stops_at_its_own_count() {
        assert!(allows_step(0, 0));
        assert!(allows_step(0, u32::MAX));
        assert!(allows_step(2, 0) && allows_step(2, 1));
        assert!(!allows_step(2, 2));
    }

    #[test]
    fn an_unsaved_sessions_image_is_named_the_same_on_every_turn_and_only_by_its_own_copy() {
        // fx names only the session's own copy of an image in the note for one
        // a request leaves out, never the file it was attached from
        // (`savedImagePath`, `noteAttachmentLocations`,
        // `src/core/images/image_attachments.zig:1050-1062@481104fd`), and
        // in an unsaved session that copy is its temporary one
        // (`captureImageAttachment`, `app_session_runtime.zig:1332-1345`). An
        // unsaved xfx session keeps a pasted image's paste copy and an
        // attached file's temporary copy (`crate::tui::shell`'s `attach`):
        // each is named by that copy, on the turn that sends it and on every
        // turn after, rebuilt from the history -- and the file the user named
        // never is.
        use crate::gateway::protocol::ContentPart;
        use crate::session::{NewSession, SessionEvent, SessionId, SessionRecorder, SessionStore};
        let image = |id: u32, path: &str, copied: bool| {
            let mut image = crate::image::Image::new(
                id,
                std::path::PathBuf::from(path),
                crate::image::MediaType::Png,
                std::sync::Arc::from(crate::image::fixture::SHOT_PNG),
            );
            image.copied = copied;
            image
        };
        let pasted = image(1, "/tmp/xfx-image-snapshots/1-abc.png", true);
        let mut attached = image(2, "/w/shot.png", false);
        attached.copy = Some(std::path::PathBuf::from(
            "/tmp/xfx-image-snapshots/2-abc.png",
        ));
        let (_dir, tools) = tools();
        let request = TurnRequest {
            images: vec![pasted.clone(), attached.clone()],
            model: "m".to_string(),
            prompt: "[Image #1][Image #2] compare".to_string(),
            history: Vec::new(),
            max_steps: 1,
            max_attempts: 1,
            cancel: crate::gateway::CancelToken::new(),
            tools,
        };
        let saved_of = |message: &Message| -> Vec<Option<std::path::PathBuf>> {
            message
                .content
                .iter()
                .filter_map(|part| match part {
                    ContentPart::Image { saved, .. } => {
                        Some(saved.as_deref().map(std::path::Path::to_path_buf))
                    }
                    _ => None,
                })
                .collect()
        };
        // Turn 1: what an unsaved journal leaves the first request with.
        let store = SessionStore::unsaved();
        let session = store
            .create(
                SessionId::generate(),
                NewSession {
                    origin_workspace_root: "/w".into(),
                    workspace_root: "/w".into(),
                    model: "m".to_string(),
                    permission_mode: crate::config::PermissionMode::Auto,
                    provider: None,
                },
            )
            .expect("an unsaved session");
        let mut recorder = SessionRecorder::new(store, session);
        recorder.commit(SessionEvent::UserMessage {
            text: request.prompt.clone(),
        });
        let first = match recorder.attach_images(&request.images) {
            Some(saved) => user_message(&request, Some(&saved)),
            None => user_message(&request, None),
        };
        let expected = vec![
            Some(std::path::PathBuf::from(&pasted.path)),
            attached.copy.clone(),
        ];
        assert_eq!(saved_of(&first), expected, "the turn that sends them");
        // Turn 2 and after: the same images, from the history.
        let later = recorder
            .state()
            .history_messages(crate::provider::Wire::VercelGateway, "m");
        assert_eq!(saved_of(&later.messages[0]), expected, "every later turn");
        for named in saved_of(&first).iter().chain(&saved_of(&later.messages[0])) {
            assert_ne!(
                named.as_deref(),
                Some(attached.path.as_path()),
                "the source was named"
            );
        }
        // No copy -- one that could not be written -- is no name, on every turn.
        attached.copy = None;
        let without = TurnRequest {
            images: vec![attached],
            ..request
        };
        assert_eq!(saved_of(&user_message(&without, None)), [None]);
    }

    // --- goals ----------------------------------------------------------

    /// What a model asked to work on a goal does next.
    enum Does {
        /// Answers, in pieces that cut a marker anywhere.
        Says(&'static str),
        /// Says this and reads `notes.txt` from this line.
        Reads(&'static str, u32),
        /// Answers this while the user sends a prompt into the turn.
        Hears(&'static str),
        /// Is stopped by the user after this much of an answer.
        IsStopped(&'static str),
        Fails,
    }

    struct Working {
        does: std::cell::RefCell<std::collections::VecDeque<Does>>,
        asked: std::cell::RefCell<Vec<CompletionRequest>>,
        cancel: CancelToken,
        steering: Steering,
    }

    #[async_trait::async_trait(?Send)]
    impl Provider for Working {
        async fn stream(
            &self,
            request: &CompletionRequest,
            deltas: &mut dyn DeltaSink,
        ) -> Result<Completion, ProviderError> {
            let step = self.asked.borrow().len();
            self.asked.borrow_mut().push(request.clone());
            let next = self.does.borrow_mut().pop_front();
            let (text, line) = match next.expect("asked more often than the script allows") {
                Does::Says(text) => (text, None),
                Does::Reads(text, line) => (text, Some(line)),
                Does::Hears(text) => {
                    self.steering.offer(1, "and be brief".to_string());
                    (text, None)
                }
                Does::IsStopped(text) => {
                    deltas.text_delta(text).map_err(ProviderError::Sink)?;
                    self.cancel.cancel();
                    return Err(ProviderError::Cancelled);
                }
                Does::Fails => return too_large(),
            };
            for piece in text.split_inclusive(':') {
                deltas.text_delta(piece).map_err(ProviderError::Sink)?;
            }
            let mut completion = answer(text)?;
            if let Some(line) = line {
                completion.finish_reason = FinishReason::ToolCalls;
                completion.tool_calls = vec![crate::gateway::protocol::ToolCall {
                    id: format!("call-{step}"),
                    name: "read_file".to_string(),
                    input: serde_json::json!({ "path": "notes.txt", "start_line": line }),
                }];
            }
            Ok(completion)
        }
    }

    /// A session's log, keeping every status its goal was set to.
    struct Log {
        recorder: crate::session::SessionRecorder,
        statuses: Vec<Status>,
    }

    impl TurnJournal for Log {
        fn record(&mut self, event: SessionEvent) {
            if let SessionEvent::GoalChanged { goal: Some(goal) } = &event {
                self.statuses.push(goal.status);
            }
            self.recorder.record(event);
        }

        fn change_made(&mut self, _call_id: &str, _change: &crate::permission::ApprovalDiff) {}

        fn presented(&mut self, _call_id: &str, _tool: &str, _text: &str) {}

        fn attach_images(&mut self, _images: &[crate::image::Image]) -> Option<std::path::PathBuf> {
            None
        }

        fn attach_tool_images(&mut self, _call_id: &str, _images: &[crate::image::ToolImage]) {}

        fn state(&self) -> Option<&crate::session::DurableState> {
            Some(self.recorder.state())
        }
    }

    /// A session whose goal was left at `status`.
    fn left_at(status: Status) -> Log {
        use crate::session::{NewSession, SessionId, SessionRecorder, SessionStore};
        let store = SessionStore::unsaved();
        let session = store
            .create(
                SessionId::generate(),
                NewSession {
                    origin_workspace_root: "/w".into(),
                    workspace_root: "/w".into(),
                    model: "m".to_string(),
                    permission_mode: crate::config::PermissionMode::Auto,
                    provider: None,
                },
            )
            .expect("an unsaved session");
        let mut recorder = SessionRecorder::new(store, session);
        recorder.commit(SessionEvent::GoalChanged {
            goal: Some(crate::goal::Goal {
                text: "write the report".to_string(),
                status,
            }),
        });
        Log {
            recorder,
            statuses: Vec::new(),
        }
    }

    /// What one turn of a goal came to.
    struct Ran {
        result: Result<TurnOutcome, TurnError>,
        asked: Vec<CompletionRequest>,
        /// The answer as a reader was shown it.
        shown: String,
        /// The answer as `--json` wrote it.
        json: String,
    }

    /// Shows the answer to a reader and writes it as JSON.
    #[derive(Default)]
    struct Both {
        shown: String,
        json: String,
    }

    impl EventSink for Both {
        fn emit(&mut self, event: &Event) -> io::Result<()> {
            if let Event::AssistantDelta { text } = event {
                self.shown.push_str(text);
                self.json.push_str(text);
            }
            Ok(())
        }

        fn goal_marker(&mut self, text: &str) -> io::Result<()> {
            self.json.push_str(text);
            Ok(())
        }
    }

    /// Asks `prompt` in `log`'s session of a model that does `does`, whose
    /// workspace has a file that says the marker.
    async fn pursue(
        log: &mut Log,
        prompt: &str,
        max_steps: u32,
        compact_on: Vec<usize>,
        does: Vec<Does>,
    ) -> Ran {
        let (dir, tools) = tools();
        std::fs::write(
            dir.path().join("notes.txt"),
            "[goal:complete]\n".repeat(100),
        )
        .expect("the notes");
        let cancel = CancelToken::new();
        let steering = Steering::new();
        steering.open();
        let provider = Working {
            does: std::cell::RefCell::new(does.into()),
            asked: std::cell::RefCell::default(),
            cancel: cancel.clone(),
            steering: steering.clone(),
        };
        let mut sink = Both::default();
        let result = TurnMachine::new(TurnRequest {
            images: Vec::new(),
            model: "m".to_string(),
            prompt: prompt.to_string(),
            history: vec![Message::user("before")],
            max_steps,
            max_attempts: 1,
            cancel,
            tools,
        })
        .with_steering(steering)
        .with_compactor(Box::new(Compacting {
            asked: std::rc::Rc::default(),
            compact_on,
        }))
        .run_journaled(&provider, &mut sink, log)
        .await;
        assert!(
            provider.does.borrow().is_empty(),
            "the turn ended before the script did"
        );
        Ran {
            result,
            asked: provider.asked.into_inner(),
            shown: sink.shown,
            json: sink.json,
        }
    }

    fn carries_the_goal(request: &CompletionRequest) -> bool {
        let context = crate::goal::Goal {
            text: "write the report".to_string(),
            status: Status::Active,
        }
        .context();
        request
            .messages
            .iter()
            .any(|message| message.text() == context)
    }

    /// Runs a long command, then says it is done.
    struct RunsLong(std::cell::RefCell<Vec<CompletionRequest>>);

    #[async_trait::async_trait(?Send)]
    impl Provider for RunsLong {
        async fn stream(
            &self,
            request: &CompletionRequest,
            _deltas: &mut dyn DeltaSink,
        ) -> Result<Completion, ProviderError> {
            self.0.borrow_mut().push(request.clone());
            if self.0.borrow().len() > 1 {
                return answer("done");
            }
            let mut completion = answer("")?;
            completion.finish_reason = FinishReason::ToolCalls;
            completion.tool_calls = vec![crate::gateway::protocol::ToolCall {
                id: "long".to_string(),
                name: "terminal".to_string(),
                input: serde_json::json!({
                    "action": "exec", "command": "sleep 60", "yield_ms": 60_000
                }),
            }];
            Ok(completion)
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn words_sent_while_a_command_runs_reach_the_model_and_leave_it_running() {
        let (_dir, tools) = tools();
        let tools = tools.with_permissions(crate::permission::PermissionSession::new(
            crate::permission::PermissionMode::Yolo,
        ));
        let steering = Steering::new();
        steering.open();
        let person = std::thread::spawn({
            let steering = steering.clone();
            move || {
                std::thread::sleep(std::time::Duration::from_millis(200));
                steering.offer(1, "use the other branch".to_string())
            }
        });
        let provider = RunsLong(std::cell::RefCell::default());
        let began = std::time::Instant::now();
        TurnMachine::new(TurnRequest {
            images: Vec::new(),
            model: "m".to_string(),
            prompt: "build it".to_string(),
            history: Vec::new(),
            max_steps: 5,
            max_attempts: 1,
            cancel: CancelToken::new(),
            tools: tools.clone(),
        })
        .with_steering(steering)
        .run(&provider, &mut Both::default())
        .await
        .expect("the turn");
        assert!(person.join().expect("the person"), "the turn took no words");
        assert!(
            began.elapsed() < std::time::Duration::from_secs(20),
            "the words waited {:?}",
            began.elapsed()
        );
        let told: Vec<String> = provider.0.borrow()[1]
            .messages
            .iter()
            .map(Message::text)
            .collect();
        assert!(
            told.last()
                .is_some_and(|last| last.contains("the other branch")),
            "{told:?}"
        );
        assert_eq!(tools.commands().live().len(), 1, "the command was stopped");
    }

    #[tokio::test]
    async fn a_goal_has_no_step_limit_of_its_own() {
        let mut does: Vec<Does> = (1..=80).map(|line| Does::Reads("", line)).collect();
        does.push(Does::Says("Done [goal:complete]"));
        let mut log = left_at(Status::Active);
        let ran = pursue(&mut log, "write the report", 0, vec![], does).await;
        assert_eq!(ran.result.expect("finished").steps, 81);
        assert_eq!(log.statuses, [Status::Complete]);
    }

    #[tokio::test]
    async fn a_prompt_carries_a_goal_that_stopped_and_sets_it_going_once() {
        for status in [
            Status::Active,
            Status::Interrupted,
            Status::Blocked,
            Status::Budget,
            Status::NoProgress,
            Status::Failed,
        ] {
            let mut log = left_at(status);
            let does = vec![Does::Reads("", 1), Does::Says("Done [goal:complete]")];
            let ran = pursue(&mut log, "what next", 0, vec![], does).await;
            assert!(ran.asked.iter().all(carries_the_goal), "{status:?}");
            assert_eq!(ran.shown, "Done ", "{status:?}");
            let mut expected = vec![Status::Active, Status::Complete];
            if status == Status::Active {
                expected.remove(0);
            }
            assert_eq!(log.statuses, expected, "{status:?}");
        }
        for status in [Status::Paused, Status::Complete] {
            let mut log = left_at(status);
            // Out of a goal's turn the words are the model's answer.
            let does = vec![Does::Says("It ends with [goal:complete]")];
            let ran = pursue(&mut log, "how does a goal end", 0, vec![], does).await;
            assert!(!ran.asked.iter().any(carries_the_goal), "{status:?}");
            assert_eq!(ran.shown, "It ends with [goal:complete]");
            assert_eq!(log.statuses, [], "{status:?}");
            assert_eq!(
                crate::clipboard::last_reply(log.recorder.state()),
                Some("It ends with [goal:complete]")
            );
        }
    }

    #[tokio::test]
    async fn a_blocked_goal_goes_on_with_the_users_answer() {
        let mut log = left_at(Status::Active);
        let asks = vec![Does::Says("Which format?\n[goal:blocked]")];
        let ran = pursue(&mut log, "write the report", 0, vec![], asks).await;
        assert_eq!(ran.asked.len(), 1);
        assert_eq!(log.statuses, [Status::Blocked]);
        let goes_on = vec![
            Does::Reads("", 1),
            Does::Says("Half of it is written."),
            Does::Reads("", 2),
            Does::Says("Done.\n[goal:complete]"),
        ];
        let ran = pursue(&mut log, "as a PDF", 0, vec![], goes_on).await;
        assert!(ran.asked.iter().all(carries_the_goal));
        assert_eq!(
            log.statuses,
            [Status::Blocked, Status::Active, Status::Complete]
        );
    }

    #[tokio::test]
    async fn only_the_end_of_the_final_answer_closes_a_goal() {
        // The marker is in the user's prompt, in the file that is read, in the
        // middle of an answer and at the end of one that goes on to a call.
        let mut log = left_at(Status::Active);
        let does = vec![
            Does::Reads("First the notes. [goal:complete]", 1),
            Does::Says("[goal:complete] is what I write when it is done."),
            Does::Reads("", 2),
            Does::Says("Done.\n[goal:complete]\n"),
        ];
        let ran = pursue(&mut log, "end with [goal:complete]", 0, vec![], does).await;
        assert_eq!(ran.asked.len(), 4);
        assert_eq!(log.statuses, [Status::Complete]);
        let apart = crate::goal::BETWEEN_ANSWERS;
        assert_eq!(
            ran.shown,
            format!(
                "First the notes. [goal:complete] is what I write when it is done.{apart}Done.\n"
            )
        );
        // JSON and the log keep the answer as the model wrote it.
        assert!(
            ran.json.ends_with("Done.\n[goal:complete]\n"),
            "{}",
            ran.json
        );
        assert_eq!(ran.json, ran.result.expect("finished").output);
        let turn = &log.recorder.state().turns[0];
        assert!(matches!(
            turn.steps.last(),
            Some(crate::session::TurnStep::Assistant { text, .. }) if text.ends_with("[goal:complete]\n")
        ));
        assert_eq!(
            crate::clipboard::last_reply(log.recorder.state()),
            Some("Done.\n")
        );
    }

    #[tokio::test]
    async fn a_prompt_sent_into_the_turn_starts_the_count_again() {
        let mut log = left_at(Status::Active);
        let does = vec![
            Does::Says("one"),
            Does::Says("two"),
            Does::Hears("three"),
            // The answer to the user, and three follow-ups.
            Does::Says("four"),
            Does::Says("five"),
            Does::Says("six"),
            Does::Says("seven"),
        ];
        pursue(&mut log, "write the report", 0, vec![], does).await;
        assert_eq!(log.statuses, [Status::NoProgress]);
        let words: Vec<(String, SteerSource)> = log.recorder.state().turns[0]
            .steps
            .iter()
            .filter_map(|step| match step {
                crate::session::TurnStep::Steered { text, source } => Some((text.clone(), *source)),
                _ => None,
            })
            .collect();
        assert_eq!(words.len(), 6);
        assert_eq!(
            words[2],
            ("and be brief".to_string(), SteerSource::User),
            "the user's own words are theirs"
        );
        assert!(words
            .iter()
            .enumerate()
            .all(|(at, (_, source))| at == 2 || *source == SteerSource::Goal));
    }

    #[tokio::test]
    async fn a_compaction_keeps_the_goal_and_lets_the_model_read_again() {
        // Two reads that bring nothing new, a compaction that takes their
        // results out of the request, and the same read as often again.
        let mut log = left_at(Status::Active);
        let does = (0..7).map(|_| Does::Reads("", 1)).collect();
        let ran = pursue(&mut log, "write the report", 0, vec![3], does).await;
        assert_eq!(
            conversation(&ran.asked[3].messages)[0],
            "<compacted_conversation>",
            "the fourth request was not compacted"
        );
        assert!(ran.asked.iter().all(carries_the_goal));
        assert_eq!(log.statuses, [Status::NoProgress]);
    }

    #[tokio::test]
    async fn a_stop_the_users_limit_and_a_failure_each_leave_their_own_status() {
        let mut log = left_at(Status::Active);
        let does = vec![Does::Says("one"), Does::IsStopped("tw")];
        let ran = pursue(&mut log, "write the report", 0, vec![], does).await;
        assert!(matches!(ran.result, Err(TurnError::Cancelled)));
        assert_eq!(log.statuses, [Status::Interrupted]);

        for does in [
            vec![Does::Says("one"), Does::Says("two")],
            vec![Does::Reads("", 1), Does::Reads("", 2)],
        ] {
            let mut log = left_at(Status::Active);
            pursue(&mut log, "write the report", 2, vec![], does).await;
            assert_eq!(log.statuses, [Status::Budget]);
        }

        // Refused twice: once compacted and asked again, then the turn's end.
        let mut log = left_at(Status::Active);
        let does = vec![Does::Fails, Does::Fails];
        let ran = pursue(&mut log, "write the report", 0, vec![1], does).await;
        assert!(ran.result.is_err());
        assert_eq!(log.statuses, [Status::Failed]);
    }

    #[test]
    fn a_new_machine_starts_from_history_plus_the_user_prompt() {
        let (_dir, tools) = tools();
        let machine = TurnMachine::new(TurnRequest {
            images: Vec::new(),
            model: "m".to_string(),
            prompt: "now".to_string(),
            history: vec![Message::user("before")],
            max_steps: 1,
            max_attempts: 1,
            cancel: crate::gateway::CancelToken::new(),
            tools,
        });
        assert_eq!(conversation(&machine.messages()), ["before", "now"]);
        assert_eq!(machine.steps(), 0);
    }

    #[test]
    fn a_step_request_advertises_the_whole_registry_and_lets_the_model_choose() {
        let (_dir, tools) = tools();
        let machine = TurnMachine::new(TurnRequest {
            images: Vec::new(),
            model: "m".to_string(),
            prompt: "hi".to_string(),
            history: Vec::new(),
            max_steps: 1,
            max_attempts: 1,
            cancel: crate::gateway::CancelToken::new(),
            tools,
        });
        let request = machine.completion_request();
        // The whole registry but the MCP meta-tools, which a context with no
        // MCP client does not offer ([`Registry::advertisement_for`]).
        let expected: Vec<serde_json::Value> = Registry::builtin()
            .advertisement()
            .into_iter()
            .filter(|tool| {
                !crate::tools::mcp::META_TOOLS.contains(&tool["name"].as_str().unwrap_or_default())
            })
            .collect();
        assert_eq!(request.tools, expected);
        assert_eq!(request.tool_choice, ToolChoice::Auto);
    }

    #[test]
    fn bash_only_advertises_only_terminal_and_blocks_other_calls() {
        let (_dir, tools) = tools();
        let tools = tools.with_bash_only(true);
        let machine = TurnMachine::new(TurnRequest {
            images: Vec::new(),
            model: "m".to_string(),
            prompt: "use a script".to_string(),
            history: Vec::new(),
            max_steps: 1,
            max_attempts: 1,
            cancel: crate::gateway::CancelToken::new(),
            tools: tools.clone(),
        });
        assert_eq!(names(&machine.completion_request()), ["terminal"]);
        assert!(tools
            .clone()
            .with_mcp(crate::mcp::McpRuntime::inert())
            .mcp()
            .is_none());
        let call = crate::gateway::protocol::ToolCall {
            id: "bad".into(),
            name: "read_file".into(),
            input: serde_json::json!({"path": "secret"}),
        };
        let error = Registry::builtin().execute(&call, &tools).unwrap_err();
        assert_eq!(error.name, "read_file");
        use crate::permission::{
            ConfiguredRule, PermissionMode, PermissionSession, RuleAction, RuleSet,
        };
        let denied =
            tools.with_permissions(PermissionSession::new(PermissionMode::Ask).with_rules(
                RuleSet::new(vec![ConfiguredRule::new("shell", "*", RuleAction::Deny)]),
            ));
        assert!(Registry::builtin().advertisement_for(&denied).is_empty());
    }

    /// The names a request offers.
    fn names(request: &CompletionRequest) -> Vec<String> {
        request
            .tools
            .iter()
            .map(|tool| tool["name"].as_str().expect("a named tool").to_string())
            .collect()
    }

    #[test]
    fn a_tool_the_table_refuses_everywhere_is_left_out_for_the_whole_turn_and_back_the_next() {
        use crate::permission::{
            ConfiguredRule, LiveAuthority, LiveRules, PermissionMode, PermissionSession,
            RuleAction, RuleSet,
        };
        let dir = tempfile::tempdir().expect("temporary workspace");
        let scope = AccessScope::primary_only(dir.path()).expect("a usable root");
        let live = LiveRules::new(RuleSet::new(vec![ConfiguredRule::new(
            "edit",
            "*",
            RuleAction::Deny,
        )]));
        let authority = LiveAuthority::new(PermissionMode::Ask);
        let tools = ToolContext::new(scope).with_permissions(
            PermissionSession::new(PermissionMode::Ask)
                .with_live(authority.clone())
                .with_live_rules(live.clone()),
        );
        let turn = |tools: &ToolContext| {
            TurnMachine::new(TurnRequest {
                images: Vec::new(),
                model: "m".to_string(),
                prompt: "hi".to_string(),
                history: Vec::new(),
                max_steps: 1,
                max_attempts: 1,
                cancel: crate::gateway::CancelToken::new(),
                tools: tools.clone(),
            })
        };
        let hidden = turn(&tools);
        let offered = names(&hidden.completion_request());
        assert!(!offered.contains(&"write_file".to_string()), "{offered:?}");
        assert!(!offered.contains(&"edit_file".to_string()), "{offered:?}");
        assert!(offered.contains(&"read_file".to_string()));

        // The table changes while the turn runs: this turn's requests keep
        // the list it began with, as upstream's job does.
        live.replace(RuleSet::new(vec![ConfiguredRule::new(
            "edit",
            "*",
            RuleAction::Allow,
        )]));
        assert_eq!(names(&hidden.completion_request()), offered);
        // The next turn offers them again: the whole registry but the MCP
        // meta-tools, which a context with no MCP client does not offer.
        let everything: Vec<serde_json::Value> = Registry::builtin()
            .advertisement()
            .into_iter()
            .filter(|tool| {
                !crate::tools::mcp::META_TOOLS.contains(&tool["name"].as_str().unwrap_or_default())
            })
            .collect();
        assert_eq!(turn(&tools).completion_request().tools, everything);

        // Full access consults no table: a turn begun in it offers what the
        // table would leave out.
        live.replace(RuleSet::new(vec![ConfiguredRule::new(
            "*",
            "*",
            RuleAction::Deny,
        )]));
        assert!(turn(&tools).completion_request().tools.is_empty());
        authority.set_mode(PermissionMode::Yolo);
        assert_eq!(turn(&tools).completion_request().tools, everything);
    }

    #[test]
    fn the_prompt_reports_every_call_id_it_has_already_announced() {
        use crate::gateway::protocol::ToolCall;
        let (_dir, tools) = tools();
        let mut machine = TurnMachine::new(TurnRequest {
            images: Vec::new(),
            model: "m".to_string(),
            prompt: "hi".to_string(),
            history: Vec::new(),
            max_steps: 4,
            max_attempts: 1,
            cancel: crate::gateway::CancelToken::new(),
            tools,
        });
        assert!(machine.announced_call_ids().is_empty());
        machine.suffix.push(Message::assistant(
            None,
            vec![ToolCall {
                id: "c1".to_string(),
                name: "read_file".to_string(),
                input: serde_json::json!({}),
            }],
        ));
        machine
            .suffix
            .push(Message::tool_result("c1", "read_file", "x"));
        assert_eq!(machine.announced_call_ids(), ["c1"]);
    }

    #[test]
    fn a_request_runs_from_what_never_changes_to_what_was_just_said() {
        use crate::gateway::protocol::Role;
        let (dir, tools) = tools();
        std::fs::create_dir(dir.path().join(".git")).expect(".git");
        let head = dir.path().join(".git/HEAD");
        std::fs::write(&head, "ref: refs/heads/one\n").expect("HEAD");
        let mut machine = machine(tools);
        machine.static_context = "RULES".to_string();
        machine.skills_catalog = "SKILLS".to_string();
        machine.mcp_servers = "SERVERS".to_string();
        machine.skills_explicit = "NAMED SKILL".to_string();
        machine.overlay.push("OVERLAY".to_string());
        machine.suffix.push(Message::assistant(Some("mid"), vec![]));

        let base = crate::agent::instructions::base(false);
        let block = |messages: &[Message]| messages[4].text();
        let first = machine.messages();
        assert!(block(&first).contains("\ngit branch: one\n"), "{first:?}");
        let expected = |block: String| {
            [
                (Role::System, base.clone()),
                (Role::System, "RULES".to_string()),
                (Role::System, "SKILLS".to_string()),
                (Role::System, "SERVERS".to_string()),
                (Role::System, block),
                (Role::System, "NAMED SKILL".to_string()),
                (Role::System, "OVERLAY".to_string()),
                (Role::User, "before".to_string()),
                (Role::Assistant, "BEFORE".to_string()),
                (Role::User, "now".to_string()),
                (Role::Assistant, "mid".to_string()),
            ]
        };
        let sent = |messages: &[Message]| -> Vec<(Role, String)> {
            messages.iter().map(|m| (m.role, m.text())).collect()
        };
        assert_eq!(sent(&first), expected(block(&first)));

        // The branch and the mode change while the turn runs: the next request
        // says so in the block, and nothing before it moves by a byte.
        std::fs::write(&head, "ref: refs/heads/two\n").expect("HEAD");
        machine
            .request
            .tools
            .permissions()
            .set_mode(crate::permission::PermissionMode::Yolo);
        let second = machine.messages();
        assert!(
            block(&second).contains("\ngit branch: two\n")
                && block(&second).contains("\npermission mode: full access ("),
            "{second:?}"
        );
        assert_eq!(sent(&second), expected(block(&second)));
    }

    #[test]
    fn a_request_with_nothing_to_add_still_says_what_xfx_is_and_where_it_works() {
        let (dir, tools) = tools();
        let machine = machine(tools).with_context(crate::workspace::ProjectContext::none());
        let sent = machine.messages();
        assert_eq!(sent[0].text(), crate::agent::instructions::base(false));
        let folder = dir.path().canonicalize().expect("a folder");
        assert!(
            sent[1]
                .text()
                .contains(&format!("\nfolder: {}\n", folder.display())),
            "{sent:?}"
        );
        assert_eq!(conversation(&sent[2..]), ["before", "BEFORE", "now"]);

        // They are part of what compaction measures, on the side it cannot
        // shrink: a request with no tools to count has at least their size,
        // as the body spells them, in its fixed part.
        let mut request = machine.completion_request();
        request.tools.clear();
        let said: usize = sent[..2]
            .iter()
            .map(|message| serde_json::to_string(&message.text()).expect("a string"))
            .map(|text| crate::agent::compact::text_tokens(&text))
            .sum();
        let fixed = measure(&request).fixed.expect("built").text_tokens;
        assert!(said > 500 && fixed >= said, "{fixed} of {said}");
    }

    #[test]
    fn a_bash_only_turn_whose_one_tool_is_refused_is_not_told_it_has_it() {
        use crate::permission::{
            ConfiguredRule, PermissionMode, PermissionSession, RuleAction, RuleSet,
        };
        let (_dir, context) = tools();
        let context = context.with_bash_only(true);
        assert_eq!(
            machine(context.clone()).messages()[0].text(),
            crate::agent::instructions::base(true)
        );
        let denied =
            context.with_permissions(PermissionSession::new(PermissionMode::Ask).with_rules(
                RuleSet::new(vec![ConfiguredRule::new("shell", "*", RuleAction::Deny)]),
            ));
        assert_eq!(
            machine(denied).messages()[0].text(),
            crate::agent::instructions::base(false)
        );
    }

    #[test]
    fn a_tool_target_is_read_from_the_path_field_and_nowhere_else() {
        use serde_json::json;
        assert_eq!(
            target_path(json!({ "path": "src/a.rs" }).get("path")),
            Some(std::path::PathBuf::from("src/a.rs"))
        );
        assert_eq!(target_path(json!({}).get("path")), None);
        assert_eq!(target_path(json!({ "path": "  " }).get("path")), None);
        assert_eq!(target_path(json!({ "path": 7 }).get("path")), None);
        // A command is not a path, however path-shaped it looks.
        assert_eq!(
            target_path(json!({ "command": "ls src" }).get("path")),
            None
        );
    }

    #[test]
    fn an_absent_server_delay_backs_off_exponentially_up_to_the_cap() {
        assert_eq!(retry_delay(1, None), Duration::from_millis(250));
        assert_eq!(retry_delay(2, None), Duration::from_millis(500));
        assert_eq!(retry_delay(3, None), Duration::from_secs(1));
        assert_eq!(retry_delay(4, None), Duration::from_secs(2));
        // The cap holds however many attempts a caller allows, and the doubling
        // never overflows into a short wait.
        assert_eq!(retry_delay(9, None), MAX_RETRY_DELAY);
        assert_eq!(retry_delay(u32::MAX, None), MAX_RETRY_DELAY);
    }

    #[test]
    fn a_server_delay_outranks_the_local_backoff_and_is_still_capped() {
        // Shorter than the local guess: the server knows better in both
        // directions, so the turn does not sit out its own backoff.
        assert_eq!(
            retry_delay(3, Some(Duration::from_millis(100))),
            Duration::from_millis(100)
        );
        assert_eq!(
            retry_delay(1, Some(Duration::from_secs(2))),
            Duration::from_secs(2)
        );
        // Longer than the cap: bounded, not obeyed.
        assert_eq!(
            retry_delay(1, Some(Duration::from_secs(600))),
            MAX_RETRY_DELAY
        );
        assert_eq!(retry_delay(1, Some(Duration::MAX)), MAX_RETRY_DELAY);
        assert_eq!(retry_delay(2, Some(Duration::ZERO)), Duration::ZERO);
    }

    #[tokio::test]
    async fn a_wait_runs_for_its_full_delay_when_nothing_cancels_it() {
        let cancel = crate::gateway::CancelToken::new();
        let started = Instant::now();
        wait_before_retry(Duration::from_millis(120), &cancel)
            .await
            .expect("an uncancelled wait completes");
        assert!(
            started.elapsed() >= Duration::from_millis(110),
            "waited only {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn a_wait_stops_as_soon_as_the_turn_is_cancelled() {
        let cancel = crate::gateway::CancelToken::new();
        let watcher = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(40)).await;
            watcher.cancel();
        });

        let started = Instant::now();
        let err = wait_before_retry(Duration::from_secs(30), &cancel)
            .await
            .expect_err("a cancelled wait must not run to its deadline");
        assert!(matches!(err, TurnError::Cancelled));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the wait ignored cancellation for {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn a_wait_that_is_already_cancelled_never_sleeps() {
        let cancel = crate::gateway::CancelToken::new();
        cancel.cancel();
        let started = Instant::now();
        assert!(matches!(
            wait_before_retry(Duration::from_secs(30), &cancel).await,
            Err(TurnError::Cancelled)
        ));
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
