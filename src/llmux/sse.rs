//! A bounded decoder for the Anthropic `text/event-stream` response.
//!
//! A sibling of [`crate::gateway::sse`], not a variant of it. The two streams
//! disagree about almost everything that matters: the Gateway sends one flat
//! `tool-call` event, Anthropic opens an indexed content block and streams its
//! arguments in as `partial_json`; the Gateway's `finish` carries the reason and
//! the totals together, Anthropic splits them across `message_delta` and
//! `message_stop`. Contorting one decoder to answer both would make every branch
//! in it conditional on a wire nobody reading it can see.
//!
//! What *is* shared is the discipline, deliberately, because these are the rules
//! that make a decoder safe rather than merely convenient:
//!
//! 1. **A stop reason is required.** End of stream does not prove the model
//!    finished, and neither does `message_stop`: only `message_delta` says why
//!    generation ended. A truncated stream is a failure, not a short answer.
//! 2. **Both the frame and the answer are bounded** -- one frame by
//!    [`MAX_EVENT_BYTES`], the whole accumulation by [`MAX_COMPLETION_BYTES`].
//!    The second is not implied by the first: a stream of well-formed small
//!    frames grows without limit.
//! 3. **An unknown terminal state is an error.** A future `stop_reason` mapped
//!    onto a known one would report a refusal, a pause, or a quota stop as a
//!    normal completion.
//! 4. **A tool round is one claim.** `stop_reason: "tool_use"` and the calls it
//!    refers to stand or fall together: a stream that says it stopped to call a
//!    tool and names none, or opens a `tool_use` block xfx cannot close, is
//!    refused rather than handed on as a completion with an empty call list.
//!
//! And one rule this stream needs that the Gateway's does not: an `error` frame
//! arrives inside an HTTP 200
//! (`2lab-ai/llmux@79f66748656b src/provider/responses.rs:569-583`),
//! so a transport that only read the status would call an upstream failure a
//! successful empty answer. It fails **at the frame**, not at the end, because
//! consulting it later made the verdict depend on what happened to arrive
//! afterwards.
//!
//! A malformed nonterminal event is skipped rather than fatal, matching the
//! Gateway decoder; a malformed terminal one is fatal, because that is the one
//! event whose meaning cannot be guessed.

use serde_json::{Map, Value};

use crate::gateway::protocol::{Completion, FinishReason, ToolCall, Usage};
use crate::gateway::sse::{SseError, MAX_COMPLETION_BYTES, MAX_EVENT_BYTES};
use crate::gateway::{error_codes, trouble_of_code, CancelToken, DeltaSink};
use crate::provider::Wire;

/// The most content blocks a single message may have open or tracked at once.
///
/// A stream of `content_block_start` frames with distinct indexes grows the
/// block map without bound, and their ids and names are strings the daemon
/// chooses. Real messages use single digits; 64 is far past anything Anthropic
/// emits and far short of a number that costs a machine anything.
pub const MAX_OPEN_BLOCKS: usize = 64;

/// What an open content block is accumulating.
#[derive(Debug)]
enum Block {
    /// A text block. Its deltas are the answer.
    Text { text: String },
    /// A tool call whose arguments are arriving as JSON fragments.
    ToolUse {
        id: String,
        name: String,
        arguments: String,
        /// The parsed arguments, once the block closes.
        input: Value,
    },
    /// Reasoning. Never rendered, always preserved: Anthropic verifies the
    /// signature when the block is replayed in a continuation.
    Thinking { thinking: String, signature: String },
    /// A block this version does not act on and cannot interpret --
    /// `redacted_thinking`, or a type added after this build.
    ///
    /// The `content_block` object from the start frame is kept exactly as it
    /// arrived. xfx cannot replay what it threw away, and it must not guess at
    /// a shape it does not know, so verbatim is the only safe representation.
    Opaque { block: Value },
}

impl Block {
    /// The block in the non-streaming shape a follow-up request sends back.
    fn rendered(&self) -> Option<Value> {
        match self {
            Self::Text { text } => Some(json_block([
                ("type", Value::from("text")),
                ("text", Value::from(text.as_str())),
            ])),
            Self::ToolUse {
                id, name, input, ..
            } => Some(json_block([
                ("type", Value::from("tool_use")),
                ("id", Value::from(id.as_str())),
                ("name", Value::from(name.as_str())),
                ("input", input.clone()),
            ])),
            Self::Thinking {
                thinking,
                signature,
            } => Some(json_block([
                ("type", Value::from("thinking")),
                ("thinking", Value::from(thinking.as_str())),
                ("signature", Value::from(signature.as_str())),
            ])),
            Self::Opaque { block } => Some(block.clone()),
        }
    }
}

fn json_block<const N: usize>(entries: [(&str, Value); N]) -> Value {
    let mut map = Map::with_capacity(N);
    for (key, value) in entries {
        map.insert(key.to_string(), value);
    }
    Value::Object(map)
}

/// One open content block and the index the stream addresses it by.
#[derive(Debug)]
struct TrackedBlock {
    index: u64,
    /// Whether the stream has closed it. A closed block still has to be kept:
    /// `raw_content` is the whole message, not the part still arriving.
    closed: bool,
    block: Block,
}

/// Decodes an Anthropic SSE response into one [`Completion`].
#[derive(Debug)]
pub struct AnthropicReader {
    /// The bytes of the current, not-yet-terminated line.
    line: Vec<u8>,
    /// The name from the most recent `event:` line, if there was one.
    ///
    /// The payload carries its own `type` and that is what dispatch keys off,
    /// so this is only consulted for a frame whose data says nothing -- which is
    /// how an `error` frame can still be recognized.
    pending_event: Option<String>,
    text: String,
    blocks: Vec<TrackedBlock>,
    tool_calls: Vec<ToolCall>,
    /// The first call that closed on arguments nobody can read, until the stop
    /// reason says whether the output limit cut it ([`Self::finish`]).
    unreadable: Option<SseError>,
    /// Bytes counted against [`MAX_COMPLETION_BYTES`]: text plus tool arguments.
    accumulated: usize,
    finish_reason: Option<FinishReason>,
    prompt: PromptCounts,
    output_tokens: Option<u64>,
    complete: bool,
    cancel: CancelToken,
}

/// How much of a prompt the daemon said it read from, and wrote to, a cache.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheTokens {
    pub read: Option<u64>,
    pub write: Option<u64>,
}

/// The three counters Anthropic splits a prompt's input across, each at what
/// the latest event that reported it said (`Counts`,
/// `anthropic_messages_protocol.zig:554-560` at v0.0.21).
#[derive(Debug, Clone, Copy, Default)]
struct PromptCounts {
    fresh: Option<u64>,
    cache: CacheTokens,
}

impl PromptCounts {
    /// Takes the counters `usage` reports; one it leaves out keeps its value.
    ///
    /// Counter by counter, because either event may hold the real count. For a
    /// GPT model llmux opens the message with a placeholder nought and counts
    /// the prompt in `message_delta`; a Claude `message_delta` may restate
    /// `input_tokens` alone, and taking that as the whole prompt turned a
    /// cache-inclusive 4035 back into 10 (`accept_usage`, `:853-863`).
    fn accept(&mut self, usage: &Map<String, Value>) {
        for (counter, key) in [
            (&mut self.fresh, "input_tokens"),
            (&mut self.cache.read, "cache_read_input_tokens"),
            (&mut self.cache.write, "cache_creation_input_tokens"),
        ] {
            *counter = token_total(usage, key).or(*counter);
        }
    }

    /// Everything the prompt was billed as input: the sum of what was
    /// reported (`final_usage`, `:872-883`), saturating, because a total that
    /// wrapped would be worse than one that is merely large.
    ///
    /// `None` for a sum of nought as well as for no counter at all. No request
    /// is empty, so a nought is the placeholder nobody replaced and not a
    /// measurement. Upstream keeps it and then shows no meter for it.
    fn total(&self) -> Option<u64> {
        [self.fresh, self.cache.read, self.cache.write]
            .into_iter()
            .flatten()
            .reduce(u64::saturating_add)
            .filter(|total| *total > 0)
    }
}

impl Default for AnthropicReader {
    fn default() -> Self {
        Self::new()
    }
}

impl AnthropicReader {
    pub fn new() -> Self {
        Self::with_cancel(CancelToken::new())
    }

    /// A reader that stops at the next frame boundary once `cancel` is set.
    pub fn with_cancel(cancel: CancelToken) -> Self {
        Self {
            line: Vec::new(),
            pending_event: None,
            text: String::new(),
            blocks: Vec::new(),
            tool_calls: Vec::new(),
            unreadable: None,
            accumulated: 0,
            finish_reason: None,
            prompt: PromptCounts::default(),
            output_tokens: None,
            complete: false,
            cancel,
        }
    }

    /// What the daemon said about the prompt's cache: part of the input
    /// total, never added to it.
    pub fn cache_tokens(&self) -> CacheTokens {
        self.prompt.cache
    }

    /// Whether `message_stop` has arrived.
    ///
    /// The transport uses this to stop reading: once the message has ended,
    /// remaining bytes are trailer, and waiting for them delays the answer.
    pub fn is_complete(&self) -> bool {
        self.complete
    }

    /// Consumes one transport chunk.
    ///
    /// Text deltas are handed to `deltas` as they are decoded, in arrival order,
    /// because a delta that arrives after the turn is useless to a reader.
    pub fn push(&mut self, chunk: &[u8], deltas: &mut dyn DeltaSink) -> Result<(), SseError> {
        if self.complete {
            return Ok(());
        }
        if self.cancel.is_cancelled() {
            return Err(SseError::Cancelled);
        }

        let mut rest = chunk;
        while let Some(position) = rest.iter().position(|byte| *byte == b'\n') {
            let (head, tail) = rest.split_at(position);
            self.buffer(head)?;
            let line = std::mem::take(&mut self.line);
            self.consume_line(&line, deltas)?;
            if self.complete {
                return Ok(());
            }
            if self.cancel.is_cancelled() {
                return Err(SseError::Cancelled);
            }
            rest = &tail[1..];
        }
        self.buffer(rest)
    }

    /// Ends the stream and produces the completion it proved.
    pub fn finish(mut self) -> Result<Completion, SseError> {
        // A final line without a trailing newline is still an event.
        if !self.complete && !self.line.is_empty() {
            let line = std::mem::take(&mut self.line);
            let mut discard = DiscardDeltas;
            self.consume_line(&line, &mut discard)?;
        }

        if self.finish_reason == Some(FinishReason::Length) {
            // The limit cut a call wherever it had got to, so one whose
            // arguments cannot be read is named and never run.
            for tracked in &self.blocks {
                let Block::ToolUse { id, name, .. } = &tracked.block else {
                    continue;
                };
                if !self.tool_calls.iter().any(|call| call.id == *id) {
                    self.tool_calls.push(ToolCall {
                        id: id.clone(),
                        name: name.clone(),
                        input: Value::Null,
                    });
                }
            }
        } else {
            if let Some(err) = self.unreadable {
                return Err(err);
            }
            // An open `tool_use` block at end of stream was never closed, so its
            // arguments are half a JSON document xfx must not guess at.
            self.refuse_open_tool_block("the stream ended while it was still open")?;
        }
        if self.finish_reason == Some(FinishReason::ToolCalls) && self.tool_calls.is_empty() {
            return Err(SseError::InvalidToolCall {
                detail: "the daemon stopped to call a tool and named none".to_string(),
            });
        }

        match self.finish_reason {
            Some(finish_reason) => Ok(Completion {
                text: self.text,
                tool_calls: self.tool_calls,
                finish_reason,
                usage: Usage {
                    input_tokens: self.prompt.total(),
                    output_tokens: self.output_tokens,
                },
                raw_content: self
                    .blocks
                    .iter()
                    .filter_map(|tracked| tracked.block.rendered())
                    .collect(),
                // Never set on this wire: an `error` frame fails the decode
                // where it arrives, so a stream that reaches here reported no
                // failure to carry.
                provider_detail: None,
                wire: Wire::AnthropicMessages,
                // The reader does not know which model was asked for, and a
                // bill names one: the provider adds it ([`super::bill`]).
                billing: None,
                service_tier: None,
                served: None,
            }),
            None => Err(SseError::MissingFinish),
        }
    }

    fn buffer(&mut self, bytes: &[u8]) -> Result<(), SseError> {
        if self.line.len() + bytes.len() > MAX_EVENT_BYTES {
            return Err(SseError::EventTooLarge {
                limit: MAX_EVENT_BYTES,
            });
        }
        self.line.extend_from_slice(bytes);
        Ok(())
    }

    fn consume_line(&mut self, line: &[u8], deltas: &mut dyn DeltaSink) -> Result<(), SseError> {
        let line = String::from_utf8_lossy(line);
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with(':') {
            return Ok(());
        }
        if let Some(name) = line.strip_prefix("event:") {
            self.pending_event = Some(name.trim().to_string());
            return Ok(());
        }
        let Some(payload) = line.strip_prefix("data:") else {
            return Ok(());
        };
        // The SSE field grammar strips one optional leading space after the
        // colon, and llmux writes that space. The rest is trimmed as well: the
        // live daemon pads every frame with trailing spaces after the JSON
        // document, and while `serde_json` happens to tolerate that today, the
        // padding is not part of the value and this decoder should not depend on
        // a parser's tolerance to say so.
        let payload = payload.strip_prefix(' ').unwrap_or(payload).trim();
        let event_name = self.pending_event.take();

        // A nonterminal event that cannot be parsed is skipped, not fatal --
        // except that a frame the daemon *named* an error still fails the
        // stream, because that is the one name whose meaning cannot be guessed
        // from a body xfx could not read.
        let Ok(Value::Object(event)) = serde_json::from_str::<Value>(payload) else {
            if event_name.as_deref() == Some("error") {
                return Err(SseError::ProviderFailure {
                    subject: super::SUBJECT,
                    detail: "the daemon reported an unreadable error".to_string(),
                    // Unreadable means unclassifiable, and replaying a failure
                    // that might have been a rejected request is the expensive
                    // direction to be wrong in.
                    trouble: None,
                });
            }
            return Ok(());
        };
        let event_type = match event.get("type") {
            Some(Value::String(kind)) => kind.as_str(),
            _ => event_name.as_deref().unwrap_or_default(),
        };

        match event_type {
            "message_start" => {
                self.on_message_start(&event);
                Ok(())
            }
            "content_block_start" => self.on_block_start(&event),
            "content_block_delta" => self.on_block_delta(&event, deltas),
            "content_block_stop" => self.on_block_stop(&event, deltas),
            "message_delta" => self.on_message_delta(&event),
            "message_stop" => {
                self.complete = true;
                Ok(())
            }
            // The frame *is* the failure. Recording it and deciding later made
            // the verdict depend on what arrived afterwards: a daemon that
            // reported an error and then closed cleanly produced a successful
            // completion carrying a truncated answer.
            "error" => Err(SseError::ProviderFailure {
                subject: super::SUBJECT,
                detail: failure_detail(&event)
                    .unwrap_or_else(|| "the daemon reported an error".to_string()),
                trouble: event
                    .get("error")
                    .and_then(|error| error_codes(error).find_map(trouble_of_code)),
            }),
            // `ping` and every future event carry nothing xfx acts on.
            _ => Ok(()),
        }
    }

    /// What the prompt counted, as far as the daemon knows it before any
    /// content. The output here is the first token's, or a placeholder.
    fn on_message_start(&mut self, event: &Map<String, Value>) {
        let Some(Value::Object(message)) = event.get("message") else {
            return;
        };
        if let Some(Value::Object(usage)) = message.get("usage") {
            self.prompt.accept(usage);
        }
    }

    fn on_block_start(&mut self, event: &Map<String, Value>) -> Result<(), SseError> {
        let Some(index) = event.get("index").and_then(Value::as_u64) else {
            return Ok(());
        };
        let kind = match event.get("content_block") {
            Some(Value::Object(block)) => block,
            _ => return Ok(()),
        };
        // A flood of distinct indexes would grow this map without bound, and the
        // ids and names inside are strings the daemon chooses.
        if self.blocks.len() >= MAX_OPEN_BLOCKS
            && !self.blocks.iter().any(|open| open.index == index)
        {
            return Err(SseError::CompletionTooLarge {
                limit: MAX_COMPLETION_BYTES,
            });
        }
        let opaque = || Block::Opaque {
            block: Value::Object(kind.clone()),
        };
        let block = match kind.get("type").and_then(Value::as_str) {
            Some("text") => Block::Text {
                text: String::new(),
            },
            Some("thinking") => Block::Thinking {
                thinking: String::new(),
                signature: String::new(),
            },
            Some("tool_use") => {
                // A tool call with no identity cannot be correlated to a result,
                // so it is kept verbatim rather than invented.
                match (string_field(kind, "id"), string_field(kind, "name")) {
                    (Some(id), Some(name)) => {
                        self.charge(id.len() + name.len())?;
                        Block::ToolUse {
                            id: id.to_string(),
                            name: name.to_string(),
                            arguments: String::new(),
                            input: Value::Object(Map::new()),
                        }
                    }
                    _ => opaque(),
                }
            }
            // `redacted_thinking` lands here and that is deliberate: its payload
            // arrives whole at block start and it has no deltas, so keeping the
            // start object verbatim keeps all of it. Anything newer is kept the
            // same way, for the same reason.
            _ => {
                self.charge(
                    kind.iter()
                        .map(|(k, v)| k.len() + v.to_string().len())
                        .sum(),
                )?;
                opaque()
            }
        };
        // A reused index replaces the block it addresses: the stream owns the
        // numbering, and keeping a stale entry would misroute later deltas.
        self.blocks.retain(|tracked| tracked.index != index);
        self.blocks.push(TrackedBlock {
            index,
            closed: false,
            block,
        });
        Ok(())
    }

    /// The still-open block a delta at `index` addresses.
    fn open_at(&mut self, index: u64) -> Option<&mut Block> {
        self.blocks
            .iter_mut()
            .find(|tracked| tracked.index == index && !tracked.closed)
            .map(|tracked| &mut tracked.block)
    }

    /// Charges `bytes` against the completion ceiling.
    fn charge(&mut self, bytes: usize) -> Result<(), SseError> {
        self.accumulated = self.accumulated.saturating_add(bytes);
        if self.accumulated > MAX_COMPLETION_BYTES {
            return Err(SseError::CompletionTooLarge {
                limit: MAX_COMPLETION_BYTES,
            });
        }
        Ok(())
    }

    fn on_block_delta(
        &mut self,
        event: &Map<String, Value>,
        deltas: &mut dyn DeltaSink,
    ) -> Result<(), SseError> {
        let Some(index) = event.get("index").and_then(Value::as_u64) else {
            return Ok(());
        };
        let Some(Value::Object(delta)) = event.get("delta") else {
            return Ok(());
        };
        match delta.get("type").and_then(Value::as_str) {
            Some("text_delta") => {
                let Some(text) = string_field(delta, "text") else {
                    return Ok(());
                };
                // Routed by index, not accepted on sight. `Block::Text` and
                // `Block::Opaque` were tracked and never consulted, so a
                // `text_delta` naming a thinking block -- or naming nothing --
                // was spliced into the assistant's reply. Dropping it is the
                // documented meaning of an opaque block: xfx tracks the index
                // precisely so that its deltas go nowhere. Dropping rather than
                // failing, because a nonconforming daemon sending reasoning
                // this way is a stream xfx can still answer from correctly,
                // and refusing the turn would be a harsher response to the
                // daemon's mistake than the operator's problem warrants.
                if !matches!(self.open_at(index), Some(Block::Text { .. })) {
                    return Ok(());
                }
                self.charge(text.len())?;
                if let Some(Block::Text { text: block }) = self.open_at(index) {
                    block.push_str(text);
                }
                self.text.push_str(text);
                // Handed to the sink borrowed: this is the hot path of every
                // streamed answer, and a fresh allocation per token buys nothing.
                deltas.text_delta(text).map_err(SseError::Sink)
            }
            Some("input_json_delta") => {
                let Some(fragment) = string_field(delta, "partial_json") else {
                    return Ok(());
                };
                self.charge(fragment.len())?;
                // A fragment for an unopened block is dropped: correlating it
                // would invent a call the daemon never opened. What is kept is
                // counted toward the turn's summary, as the Gateway's is
                // (`crate::gateway::DeltaSink::tool_input_delta`).
                if let Some(Block::ToolUse {
                    id,
                    name,
                    arguments,
                    ..
                }) = self.open_at(index)
                {
                    arguments.push_str(fragment);
                    deltas.tool_input_delta(fragment);
                    deltas.tool_input(id, name, arguments);
                }
                Ok(())
            }
            // Reasoning is never rendered and always kept: the continuation has
            // to send it back, and the signature is what Anthropic verifies.
            Some("thinking_delta") => {
                let Some(fragment) = string_field(delta, "thinking") else {
                    return Ok(());
                };
                self.charge(fragment.len())?;
                if let Some(Block::Thinking { thinking, .. }) = self.open_at(index) {
                    thinking.push_str(fragment);
                    deltas.reasoning_delta(fragment);
                }
                Ok(())
            }
            Some("signature_delta") => {
                let Some(fragment) = string_field(delta, "signature") else {
                    return Ok(());
                };
                self.charge(fragment.len())?;
                if let Some(Block::Thinking { signature, .. }) = self.open_at(index) {
                    signature.push_str(fragment);
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn on_block_stop(
        &mut self,
        event: &Map<String, Value>,
        deltas: &mut dyn DeltaSink,
    ) -> Result<(), SseError> {
        let Some(index) = event.get("index").and_then(Value::as_u64) else {
            // A stop frame xfx cannot correlate is harmless while nothing is
            // being assembled, and a silent lie while a tool call is: the block
            // would be dropped, the daemon would still say it stopped to call a
            // tool, and the turn would be handed `ToolCalls` with no calls in it.
            return self.refuse_open_tool_block("a `content_block_stop` carried no usable `index`");
        };
        let Some(position) = self
            .blocks
            .iter()
            .position(|tracked| tracked.index == index && !tracked.closed)
        else {
            return Ok(());
        };
        // Marked closed rather than removed: `raw_content` is the whole message,
        // so a block that finished still has to be replayable.
        self.blocks[position].closed = true;
        let Block::ToolUse {
            id,
            name,
            arguments,
            ..
        } = &self.blocks[position].block
        else {
            return Ok(());
        };
        let (id, name, arguments) = (id.clone(), name.clone(), arguments.clone());

        if self.tool_calls.iter().any(|call| call.id == id) {
            return Err(SseError::DuplicateToolCallId { call_id: id });
        }
        // A tool whose schema needs no arguments streams no fragments at all, so
        // "nothing arrived" is an empty object rather than a failure. Anything
        // that did arrive has to parse: guessing at half a JSON document would
        // run a tool with arguments the model did not send.
        let parsed = if arguments.trim().is_empty() {
            Value::Object(Map::new())
        } else {
            match serde_json::from_str(&arguments) {
                Ok(parsed) => parsed,
                Err(err) => {
                    self.unreadable
                        .get_or_insert_with(|| SseError::InvalidToolCall {
                            detail: format!("tool call `{id}` streamed unusable input: {err}"),
                        });
                    return Ok(());
                }
            }
        };
        if let Block::ToolUse { input, .. } = &mut self.blocks[position].block {
            *input = parsed.clone();
        }
        deltas.tool_call(&id, &name, &parsed);
        self.tool_calls.push(ToolCall {
            id,
            name,
            input: parsed,
        });
        Ok(())
    }

    /// Fails the decode when a tool block is open and cannot be closed.
    ///
    /// Nothing to assemble means nothing to lie about, so this is a no-op unless
    /// a `tool_use` block is still open.
    fn refuse_open_tool_block(&self, reason: &str) -> Result<(), SseError> {
        let open = self.blocks.iter().find_map(|tracked| match &tracked.block {
            Block::ToolUse { id, .. } if !tracked.closed => Some(id.as_str()),
            _ => None,
        });
        match open {
            Some(id) => Err(SseError::InvalidToolCall {
                detail: format!("tool call `{id}` was never closed: {reason}"),
            }),
            None => Ok(()),
        }
    }

    fn on_message_delta(&mut self, event: &Map<String, Value>) -> Result<(), SseError> {
        if let Some(Value::Object(usage)) = event.get("usage") {
            self.output_tokens = token_total(usage, "output_tokens").or(self.output_tokens);
            self.prompt.accept(usage);
        }
        let Some(Value::Object(delta)) = event.get("delta") else {
            return Ok(());
        };
        match delta.get("stop_reason") {
            // Anthropic sends `"stop_reason": null` while generation continues,
            // which is not a terminal state and not a malformed one.
            None | Some(Value::Null) => Ok(()),
            Some(Value::String(raw)) => match parse_stop_reason(raw) {
                Some(reason) => {
                    self.finish_reason = Some(reason);
                    Ok(())
                }
                None => Err(SseError::UnknownFinishReason { raw: raw.clone() }),
            },
            Some(other) => Err(SseError::InvalidFinishReason {
                detail: format!("`delta.stop_reason` is not a string: {other}"),
            }),
        }
    }
}

/// Anthropic's stop vocabulary, mapped onto the unified one.
///
/// Closed on purpose, like [`FinishReason::parse_unified`]: an unrecognized
/// value is refused rather than folded into `Other`, because the values that do
/// not exist yet are exactly the ones that mean something unusual happened.
fn parse_stop_reason(raw: &str) -> Option<FinishReason> {
    match raw {
        "end_turn" | "stop_sequence" => Some(FinishReason::Stop),
        // The second is a current Claude model whose window, and not the ceiling
        // it was asked for, is what ran out.
        "max_tokens" | "model_context_window_exceeded" => Some(FinishReason::Length),
        "tool_use" => Some(FinishReason::ToolCalls),
        "refusal" => Some(FinishReason::ContentFilter),
        _ => None,
    }
}

/// A sink for text that has nowhere left to go.
struct DiscardDeltas;

impl DeltaSink for DiscardDeltas {
    fn text_delta(&mut self, _text: &str) -> std::io::Result<()> {
        Ok(())
    }
}

/// A nonempty string field.
fn string_field<'a>(event: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    match event.get(key) {
        Some(Value::String(value)) if !value.is_empty() => Some(value),
        _ => None,
    }
}

/// The daemon's own description of a failure, if it gave one.
fn failure_detail(event: &Map<String, Value>) -> Option<String> {
    let error = event.get("error")?;
    let said = match error {
        Value::String(text) if !text.is_empty() => text.clone(),
        Value::Object(object) => match object.get("message") {
            Some(Value::String(message)) if !message.is_empty() => message.clone(),
            _ => error.to_string(),
        },
        Value::Null => return None,
        other => other.to_string(),
    };
    Some(crate::secret::without_foreign_keys(said))
}

/// One token total, when the provider reported a readable one.
///
/// A negative or non-integer value reads as absent rather than as zero, matching
/// the Gateway decoder: "the provider did not say" and "the provider said zero"
/// are different facts.
fn token_total(usage: &Map<String, Value>, key: &str) -> Option<u64> {
    usage.get(key)?.as_u64()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn decode(body: &str) -> Result<Completion, SseError> {
        let mut reader = AnthropicReader::new();
        let mut discard = DiscardDeltas;
        reader.push(body.as_bytes(), &mut discard)?;
        reader.finish()
    }

    #[test]
    fn the_anthropic_stop_vocabulary_is_closed() {
        assert_eq!(parse_stop_reason("end_turn"), Some(FinishReason::Stop));
        assert_eq!(parse_stop_reason("stop_sequence"), Some(FinishReason::Stop));
        assert_eq!(parse_stop_reason("max_tokens"), Some(FinishReason::Length));
        assert_eq!(parse_stop_reason("tool_use"), Some(FinishReason::ToolCalls));
        assert_eq!(
            parse_stop_reason("refusal"),
            Some(FinishReason::ContentFilter)
        );
        // The Gateway's own spellings are a different vocabulary.
        assert_eq!(parse_stop_reason("tool-calls"), None);
        assert_eq!(parse_stop_reason("stop"), None);
        assert_eq!(parse_stop_reason(""), None);
    }

    #[test]
    fn a_negative_or_non_integer_token_total_reads_as_absent() {
        let body = format!(
            "data: {}\n\ndata: {}\n\n",
            json!({
                "type": "message_start",
                "message": { "usage": { "input_tokens": -1 } },
            }),
            json!({
                "type": "message_delta",
                "delta": { "stop_reason": "end_turn" },
                "usage": { "output_tokens": "5" },
            }),
        );
        let usage = decode(&body).expect("finish").usage;
        assert_eq!(usage.input_tokens, None);
        assert_eq!(usage.output_tokens, None);
    }

    #[test]
    fn the_prompts_cached_part_is_read_beside_its_total() {
        let body = format!(
            "data: {}\n\ndata: {}\n\n",
            json!({
                "type": "message_start",
                "message": { "usage": {
                    "input_tokens": 10,
                    "cache_read_input_tokens": 4000,
                    "cache_creation_input_tokens": 25
                } },
            }),
            json!({
                "type": "message_delta",
                "delta": { "stop_reason": "end_turn" },
                "usage": { "output_tokens": 5, "input_tokens": 10 },
            }),
        );
        let mut reader = AnthropicReader::new();
        reader
            .push(body.as_bytes(), &mut DiscardDeltas)
            .expect("decodes");
        assert_eq!(
            reader.cache_tokens(),
            CacheTokens {
                read: Some(4000),
                write: Some(25)
            }
        );
        // The total the cache is part of, as the meter has always read it.
        assert_eq!(
            reader.finish().expect("finish").usage.input_tokens,
            Some(4035)
        );
    }

    /// What a reader says of a message whose `message_start` and
    /// `message_delta` carried these usage objects: its input total, and the
    /// cached part of it.
    fn counted(start: Value, delta: Value) -> (Option<u64>, CacheTokens) {
        let body = format!(
            "data: {}\n\ndata: {}\n\n",
            json!({ "type": "message_start", "message": { "usage": start } }),
            json!({
                "type": "message_delta",
                "delta": { "stop_reason": "end_turn" },
                "usage": delta,
            }),
        );
        let mut reader = AnthropicReader::new();
        reader
            .push(body.as_bytes(), &mut DiscardDeltas)
            .expect("decodes");
        let cache = reader.cache_tokens();
        (reader.finish().expect("finish").usage.input_tokens, cache)
    }

    #[test]
    fn a_placeholder_at_the_start_gives_way_to_the_counts_the_delta_brings() {
        // What llmux sends for a GPT model
        // (`2lab-ai/llmux@152db987 src/provider/responses.rs:589-600`,
        // `:1009-1017`): noughts when the message opens, before the provider
        // has counted anything, and all three counters when it closes.
        assert_eq!(
            counted(
                json!({ "input_tokens": 0, "output_tokens": 0 }),
                json!({
                    "input_tokens": 1200,
                    "cache_read_input_tokens": 9000,
                    "cache_creation_input_tokens": 300,
                    "output_tokens": 40,
                }),
            ),
            (
                Some(10_500),
                CacheTokens {
                    read: Some(9000),
                    write: Some(300)
                }
            )
        );
    }

    #[test]
    fn each_counter_a_later_event_reports_replaces_its_own_earlier_value_alone() {
        // `accept_usage`, `anthropic_messages_protocol.zig:853-863` at v0.0.21,
        // and the capture its tests carry: 8 when the message opens, then 1
        // fresh beside 35 read from the cache.
        let read = |read| CacheTokens { read, write: None };
        assert_eq!(
            counted(
                json!({ "input_tokens": 8, "output_tokens": 0 }),
                json!({ "input_tokens": 1, "cache_read_input_tokens": 35, "output_tokens": 3 }),
            ),
            (Some(36), read(Some(35)))
        );
        // A Claude delta that restates every counter is the later word on each.
        let claude = json!({
            "input_tokens": 10,
            "cache_read_input_tokens": 4000,
            "cache_creation_input_tokens": 25
        });
        let cached = CacheTokens {
            read: Some(4000),
            write: Some(25),
        };
        assert_eq!(
            counted(
                claude.clone(),
                json!({
                    "input_tokens": 12,
                    "cache_read_input_tokens": 4000,
                    "cache_creation_input_tokens": 25,
                    "output_tokens": 5
                }),
            ),
            (Some(4037), cached)
        );
        // One that says nothing of the prompt leaves what the start said, and
        // so does one whose count cannot be read.
        for delta in [
            json!({ "output_tokens": 5 }),
            json!({ "output_tokens": 5, "input_tokens": -1, "cache_read_input_tokens": "x" }),
        ] {
            assert_eq!(counted(claude.clone(), delta), (Some(4035), cached));
        }
        // A nought is a count like any other, and replaces the one before it:
        // the same fresh part, now read from the cache.
        assert_eq!(
            counted(claude, json!({ "input_tokens": 0, "output_tokens": 5 })),
            (Some(4025), cached)
        );
    }

    #[test]
    fn a_prompt_nobody_counted_is_unknown_and_never_nought() {
        let silent = CacheTokens::default();
        assert_eq!(counted(json!({}), json!({})), (None, silent));
        // The placeholder alone, and the noughts llmux sends when the provider
        // reported no usage: no request is empty, so neither is a measurement.
        let placeholder = json!({ "input_tokens": 0, "output_tokens": 0 });
        assert_eq!(
            counted(placeholder.clone(), json!({ "output_tokens": 5 })),
            (None, silent)
        );
        assert_eq!(
            counted(
                placeholder,
                json!({
                    "input_tokens": 0,
                    "cache_read_input_tokens": 0,
                    "cache_creation_input_tokens": 0,
                    "output_tokens": 5
                }),
            )
            .0,
            None
        );
        // Nor is a real count a later event took back: upstream replaces it
        // too, and draws no meter for the nought it is left with
        // (`render.zig:600` at v0.0.21).
        assert_eq!(
            counted(json!({ "input_tokens": 8 }), json!({ "input_tokens": 0 })).0,
            None
        );
    }

    #[test]
    fn a_stop_reason_that_is_not_a_string_is_refused_rather_than_ignored() {
        let body = format!(
            "data: {}\n\n",
            json!({ "type": "message_delta", "delta": { "stop_reason": 7 } })
        );
        assert!(matches!(
            decode(&body),
            Err(SseError::InvalidFinishReason { .. })
        ));
    }

    #[test]
    fn a_null_stop_reason_is_not_a_terminal_state() {
        let body = format!(
            "data: {}\n\n",
            json!({ "type": "message_delta", "delta": { "stop_reason": null } })
        );
        assert!(matches!(decode(&body), Err(SseError::MissingFinish)));
    }

    #[test]
    fn a_tool_block_with_no_identity_is_tracked_as_opaque_rather_than_invented() {
        let body = format!(
            "data: {}\n\ndata: {}\n\ndata: {}\n\n",
            json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "tool_use", "name": "read_file" },
            }),
            json!({ "type": "content_block_stop", "index": 0 }),
            json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" } }),
        );
        assert!(decode(&body).expect("finish").tool_calls.is_empty());
    }

    #[test]
    fn a_frame_the_daemon_named_an_error_fails_even_when_its_body_is_unreadable() {
        // An ordinary malformed frame is skipped; one the daemon *named* an
        // error is not, because that is the one name whose meaning cannot be
        // guessed from a body xfx could not read. It fails at the frame, so
        // nothing that arrives afterwards can turn it back into a success.
        let mut reader = AnthropicReader::new();
        let mut discard = DiscardDeltas;
        assert!(matches!(
            reader.push(b"event: error\ndata: not json\n\n", &mut discard),
            Err(SseError::ProviderFailure { .. })
        ));
    }

    #[test]
    fn a_sink_failure_stops_the_decode() {
        struct Broken;
        impl DeltaSink for Broken {
            fn text_delta(&mut self, _text: &str) -> std::io::Result<()> {
                Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "closed",
                ))
            }
        }
        let mut reader = AnthropicReader::new();
        // The block has to be opened first: a `text_delta` is routed by index,
        // so one naming no open text block never reaches a sink at all.
        let frames = format!(
            "data: {}\n\ndata: {}\n\n",
            json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "text", "text": "" },
            }),
            json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "text_delta", "text": "x" },
            })
        );
        assert!(matches!(
            reader.push(frames.as_bytes(), &mut Broken),
            Err(SseError::Sink(_))
        ));
    }

    #[test]
    fn thinking_and_an_opened_calls_arguments_are_told_to_be_counted_and_nothing_else() {
        // What the turn's summary estimates when nobody reports usage
        // (`crate::agent::tokens`): the thinking text -- not its signature --
        // and the arguments of a block that was opened as a call. A fragment
        // naming no open block is dropped here as it is from the call.
        #[derive(Default)]
        struct Streams {
            reasoning: Vec<String>,
            tool_input: Vec<String>,
            /// A call as far as it is written, and whole.
            calls: Vec<String>,
        }
        impl DeltaSink for Streams {
            fn text_delta(&mut self, _text: &str) -> std::io::Result<()> {
                Ok(())
            }
            fn reasoning_delta(&mut self, text: &str) {
                self.reasoning.push(text.to_string());
            }
            fn tool_input_delta(&mut self, text: &str) {
                self.tool_input.push(text.to_string());
            }
            fn tool_input(&mut self, id: &str, name: &str, so_far: &str) {
                self.calls.push(format!("{id} {name} {so_far}"));
            }
            fn tool_call(&mut self, id: &str, name: &str, input: &serde_json::Value) {
                self.calls.push(format!("{id} {name} = {input}"));
            }
        }
        let delta = |index: u64, delta: serde_json::Value| json!({ "type": "content_block_delta", "index": index, "delta": delta });
        let body = [
            json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "thinking", "thinking": "" },
            }),
            delta(
                0,
                json!({ "type": "thinking_delta", "thinking": "let me look" }),
            ),
            delta(0, json!({ "type": "signature_delta", "signature": "c2ln" })),
            json!({ "type": "content_block_stop", "index": 0 }),
            delta(
                9,
                json!({ "type": "input_json_delta", "partial_json": "{\"a\":1}" }),
            ),
            json!({
                "type": "content_block_start",
                "index": 1,
                "content_block": { "type": "tool_use", "id": "c1", "name": "read_file" },
            }),
            delta(
                1,
                json!({ "type": "input_json_delta", "partial_json": "{\"path\":" }),
            ),
            delta(
                1,
                json!({ "type": "input_json_delta", "partial_json": "\"a.md\"}" }),
            ),
            json!({ "type": "content_block_stop", "index": 1 }),
            json!({ "type": "message_delta", "delta": { "stop_reason": "tool_use" } }),
        ]
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect::<String>();
        let mut streams = Streams::default();
        let mut reader = AnthropicReader::new();
        reader.push(body.as_bytes(), &mut streams).expect("decodes");
        let completion = reader.finish().expect("finish");
        assert_eq!(completion.tool_calls[0].input, json!({ "path": "a.md" }));
        assert_eq!(streams.reasoning, ["let me look"]);
        assert_eq!(streams.tool_input, ["{\"path\":", "\"a.md\"}"]);
        assert_eq!(
            streams.calls,
            [
                r#"c1 read_file {"path":"#,
                r#"c1 read_file {"path":"a.md"}"#,
                r#"c1 read_file = {"path":"a.md"}"#,
            ]
        );
    }

    #[test]
    fn a_cancelled_reader_stops_at_the_next_frame_boundary() {
        let cancel = CancelToken::new();
        cancel.cancel();
        let mut reader = AnthropicReader::with_cancel(cancel);
        assert!(matches!(
            reader.push(b"data: {}\n\n", &mut DiscardDeltas),
            Err(SseError::Cancelled)
        ));
    }
}
