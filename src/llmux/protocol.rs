//! The Anthropic Messages wire contract, as llmux speaks it.
//!
//! This module owns the exact bytes xfx sends to a llmux daemon. It performs no
//! I/O, so every wire question can be answered by a test that never opens a
//! socket -- the same split [`crate::gateway::protocol`] makes for the Gateway.
//!
//! The request is `{"model", "max_tokens", "stream", "system"?, "messages",
//! "tools"?, "tool_choice"?}`, in that order.
//!
//! There is deliberately **no `thinking` field**. Pinning it to `disabled` was
//! tried and refused by the daemon for the default model: `fable` answers HTTP
//! 400 `"thinking.type.disabled" is not supported for this model. Thinking
//! defaults to adaptive mode when not specified` (measured 2026-08-22). Adaptive
//! is therefore what xfx gets, responses can carry `thinking` blocks, and the
//! decoder preserves them rather than suppressing them -- see
//! [`crate::llmux::sse`] and the replay contract it exists to keep. Serialization is written by hand
//! rather than derived, for the reason the Gateway writer gives: the shape is an
//! external contract with another implementation, so it has to be readable next
//! to the evidence it mirrors, and it must not drift when an internal field is
//! renamed.
//!
//! Two shapes of that contract are load-bearing and are not obvious from a
//! request that happens to work:
//!
//! 1. **Roles alternate.** Anthropic rejects two consecutive messages of the
//!    same role, and xfx's own history routinely produces them -- a tool result
//!    is a `tool` message that becomes a *user* message here, and the next
//!    prompt is another one. Consecutive wire messages of one role are therefore
//!    merged into a single message with several content blocks.
//! 2. **`tool_result` blocks lead the message that carries them.** When a merge
//!    puts tool results and ordinary prompt text in one user message, the
//!    results come first.
//!
//! Evidence for the round trip, including the `tool_use` / `input_json_delta` /
//! `stop_reason: "tool_use"` triple this file's decoder counterpart reads back,
//! is llmux's own end-to-end test (`2lab-ai/llmux@79f66748656b tests/e2e.rs:1117-1169`).

use serde::ser::{SerializeMap, SerializeSeq, Serializer};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::gateway::protocol::{
    CompletionRequest, ContentPart, ProtocolError, RequestOptions, Role, ToolChoice,
};
use crate::gateway::tool_call_ids::Projection;

/// The output ceiling xfx asks for, in tokens.
///
/// Anthropic requires `max_tokens` on every request and llmux forwards the field
/// as written, so xfx has to name a number, and it is compiled in because
/// nothing in an invocation chooses one.
///
/// The catalog publishes no model's ceiling, so this is a number most of them
/// take rather than one read from it: the GPT and Grok models a live llmux
/// served accepted it (measured 2026-12-22), and current Claude models document
/// 128,000. A model whose ceiling is lower refuses the request, and is asked for
/// [`FALLBACK_MAX_TOKENS`] instead ([`super::LlmuxProvider`]).
///
/// A completion that *reaches* the ceiling is a different case and is not a
/// failure: it stops with `max_tokens`, which the decoder reports as
/// [`crate::gateway::protocol::FinishReason::Length`] rather than as a normal
/// stop, and the turn says so.
pub const MAX_TOKENS: u32 = 64_000;

/// The ceiling a model that refused [`MAX_TOKENS`] is asked for: within that of
/// every entry the live catalog served when it was measured (2026-08-22).
pub const FALLBACK_MAX_TOKENS: u32 = 8_192;

/// The share of a model's context window its answer may take.
///
/// A provider holds the prompt and the answer to one window, so what is asked
/// for is room the prompt cannot have (`crate::agent::compact::Size::of`). A
/// quarter leaves every window from 256,000 tokens up the whole
/// [`MAX_TOKENS`], a 200,000 one 50,000, and a small one most of itself.
const WINDOW_SHARE: u64 = 4;

/// The ceiling to ask of a model whose catalog row gives it `window`: the
/// whole [`MAX_TOKENS`] when nothing does.
pub fn ceiling(window: Option<u64>) -> u32 {
    let share = window.map_or(u64::MAX, |window| (window / WINDOW_SHARE).max(1));
    u32::try_from(share).map_or(MAX_TOKENS, |share| share.min(MAX_TOKENS))
}

/// Validates the prompt and renders the exact request body.
///
/// Validation is the Gateway's, unchanged and deliberately shared: an orphan
/// tool result or a duplicate call id is a client bug on either wire, and two
/// validators would be two things to keep in step.
pub fn body(request: &CompletionRequest) -> Result<String, ProtocolError> {
    body_with(request, &RequestOptions::default())
}

/// [`body`], with what the session asks of every request.
///
/// The effort travels as Anthropic's `output_config.effort`, because that is
/// the one field llmux reads an effort from, on every route it serves
/// (`2lab-ai/llmux@4b3d4a4`): `src/provider/codex.rs:387-420`
/// (`resolve_reasoning_effort`, the request's value at `:413-419` when the
/// daemon has none configured), `src/provider/grok.rs:327-345` (the same
/// precedence, read at `:333-337`), and for a Claude model the body is
/// forwarded as written (`src/proxy/forward.rs:488-505` reads the same field
/// for its own record). Sent as the catalog spells it: llmux clamps a value a
/// backend does not take itself, and `max` -- which the Gateway's route
/// refuses -- is one llmux's own catalog publishes.
///
/// **No speed is sent**, because llmux reads none from a request: its codex
/// "fast" tier is the daemon's own setting (`src/config/schema.rs:545-550`,
/// applied from the shape at `src/provider/codex.rs:422-437` and
/// `src/provider/responses_request.rs:248`), and its catalog marks no model
/// as offering Fast or Ultra -- so `/model`'s speed column never opens for a
/// llmux model, and `/fast` says the model has none.
pub fn body_with(
    request: &CompletionRequest,
    options: &RequestOptions,
) -> Result<String, ProtocolError> {
    request.validate()?;
    for tool in &request.tools {
        check_tool(tool)?;
    }
    // The mapping drops things -- system messages leave `messages` entirely and
    // an emptied message is dropped -- so a prompt the shared validator accepts
    // can still render to something Anthropic refuses. Checking the *rendered*
    // shape is the only way to catch that before it costs a round trip and
    // arrives as a 400 xfx would then have to explain.
    //
    // The ids first: Anthropic's `tool_use.id` takes only a portable id, and a
    // call the Gateway recorded may not have one, so it goes under an alias
    // (`Projection.init`, `vercel-labs/fx@c1db9191
    // src/gateway/tool_call_ids.zig:14-87`). A message carrying this wire's
    // own blocks keeps every id it names, because the blocks go back as they
    // arrived.
    let ids = Projection::of(&request.messages, true)?;
    let messages = wire_messages(&request.messages, &ids);
    if messages.is_empty() {
        return Err(ProtocolError::EmptyPrompt);
    }
    if messages[0].role != "user" {
        return Err(ProtocolError::AssistantFirst);
    }
    Ok(serde_json::to_string(&WireRequest(request, options, &ids))
        .expect("a validated request is always serializable"))
}

/// Refuses an advertised tool this wire cannot render honestly.
///
/// The mapping below reverse-engineers the registry's envelope by key name. That
/// is fine while the two agree and silently corrupting when they stop: a renamed
/// `inputSchema` used to produce a tool with **no** `input_schema` at all, and a
/// model handed a schema-less tool invents arguments for something that runs on
/// the operator's machine. Refusing before the socket opens turns a future
/// rename into a failed request instead of a wrong one.
fn check_tool(tool: &Value) -> Result<(), ProtocolError> {
    let quoted = |tool: &Value| {
        tool.get("name")
            .and_then(Value::as_str)
            .map(|name| format!("`{name}`"))
            .unwrap_or_else(|| "with no name".to_string())
    };
    let Some(object) = tool.as_object() else {
        return Err(ProtocolError::UnusableTool {
            tool: "of an unreadable shape".to_string(),
            reason: "is not a JSON object, so its schema cannot be found",
        });
    };
    if !matches!(object.get("name"), Some(Value::String(name)) if !name.is_empty()) {
        return Err(ProtocolError::UnusableTool {
            tool: quoted(tool),
            reason: "has no name, so the provider could not correlate a call to it",
        });
    }
    if !matches!(schema_of(object), Some(Value::Object(_))) {
        return Err(ProtocolError::UnusableTool {
            tool: quoted(tool),
            reason: "carries no `inputSchema` object, and a tool advertised without \
                     one invites the model to invent its arguments",
        });
    }
    Ok(())
}

/// The registry's schema, under either spelling.
fn schema_of(tool: &Map<String, Value>) -> Option<&Value> {
    tool.get("inputSchema").or_else(|| tool.get("input_schema"))
}

/// The request body, in the key order above.
struct WireRequest<'a>(&'a CompletionRequest, &'a RequestOptions, &'a Projection);

impl Serialize for WireRequest<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let system = system_text(&self.0.messages);
        let messages = wire_messages(&self.0.messages, self.2);
        // An empty tool list is omitted rather than written as `[]`: an empty
        // array beside a `tool_choice` asks the model to choose among nothing,
        // which is a request Anthropic can legitimately refuse.
        let tools = (!self.0.tools.is_empty()).then_some(&self.0.tools);

        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("model", &self.0.model)?;
        map.serialize_entry(
            "max_tokens",
            &self.1.max_output_tokens.unwrap_or(MAX_TOKENS),
        )?;
        map.serialize_entry("stream", &true)?;
        if let Some(system) = &system {
            map.serialize_entry("system", system)?;
        }
        map.serialize_entry("messages", &WireMessages(&messages))?;
        if let Some(tools) = tools {
            map.serialize_entry("tools", &WireTools(tools))?;
            map.serialize_entry("tool_choice", &ToolChoiceBody(self.0.tool_choice))?;
        }
        if let Some(effort) = &self.1.reasoning {
            map.serialize_entry("output_config", &serde_json::json!({ "effort": effort }))?;
        }
        map.end()
    }
}

/// The `system` field: every system message's text, oldest first.
///
/// A turn emits exactly one system message and it leads the prompt. Any others
/// are folded in here rather than dropped or left in `messages`, because
/// Anthropic has no `system` role in the message list at all -- a system message
/// left there would be rejected, and a dropped one would silently remove an
/// instruction the caller meant to send. `None` when there is nothing to say, so
/// the key is omitted rather than written as `""`.
fn system_text(messages: &[crate::gateway::protocol::Message]) -> Option<String> {
    let mut sections: Vec<String> = Vec::new();
    for message in messages {
        if message.role != Role::System {
            continue;
        }
        let text = message.text();
        if !text.is_empty() {
            sections.push(text);
        }
    }
    (!sections.is_empty()).then(|| sections.join("\n\n"))
}

/// One message on the Anthropic wire, after mapping and merging.
struct WireMessage {
    role: &'static str,
    /// The `tool_result` blocks, which lead the message.
    results: Vec<Value>,
    /// Everything else, in the order it was written.
    blocks: Vec<Value>,
}

impl WireMessage {
    fn is_empty(&self) -> bool {
        self.results.is_empty() && self.blocks.is_empty()
    }
}

/// Maps xfx's prompt onto Anthropic's message list.
///
/// Three steps, in this order, because each one depends on the last: map every
/// message to its blocks, drop the ones that have no blocks left, then merge the
/// consecutive same-role runs the drop may have created.
fn wire_messages(
    messages: &[crate::gateway::protocol::Message],
    ids: &Projection,
) -> Vec<WireMessage> {
    let mut merged: Vec<WireMessage> = Vec::new();
    for message in messages {
        let mapped = match message.role {
            // System content is the top-level `system` field, never a message.
            Role::System => continue,
            Role::User | Role::Assistant | Role::Tool => map_message(message, ids),
        };
        if mapped.is_empty() {
            continue;
        }
        match merged.last_mut() {
            Some(previous) if previous.role == mapped.role => {
                previous.results.extend(mapped.results);
                previous.blocks.extend(mapped.blocks);
            }
            _ => merged.push(mapped),
        }
    }
    merged
}

/// One xfx message's content blocks, before merging.
fn map_message(message: &crate::gateway::protocol::Message, ids: &Projection) -> WireMessage {
    // When the provider's own blocks are present they *are* the message, tool
    // calls included; emitting the parallel `ToolCall` parts as well would send
    // every call twice.
    let raw = message.raw_blocks().is_some();
    // A tool result is answered by the *user* on this wire: Anthropic has no
    // `tool` role, and the result of a call the assistant made comes back as
    // user content.
    let role = match message.role {
        Role::Assistant => "assistant",
        _ => "user",
    };
    let mut wire = WireMessage {
        role,
        results: Vec::new(),
        blocks: Vec::new(),
    };
    for part in &message.content {
        match part {
            // An empty text part is omitted rather than written as `""`, which
            // is what the Gateway writer does and what Anthropic requires.
            ContentPart::Text { text } if text.is_empty() => {}
            ContentPart::Text { text } => wire.blocks.push(json_block([
                ("type", Value::from("text")),
                ("text", Value::from(text.as_str())),
            ])),
            ContentPart::ToolCall(_) if raw => {}
            ContentPart::ToolCall(call) => wire.blocks.push(json_block([
                ("type", Value::from("tool_use")),
                ("id", Value::from(ids.resolve(&call.id))),
                ("name", Value::from(call.name.as_str())),
                ("input", call.input.clone()),
            ])),
            // The provider's own blocks go back exactly as they arrived: this
            // wire verifies a signature on the thinking blocks it sent, and a
            // signature cannot survive being paraphrased. The tool calls that
            // travel alongside them are skipped below, because these blocks
            // already contain them.
            ContentPart::RawBlocks(blocks) => wire.blocks.extend(blocks.iter().cloned()),
            ContentPart::ToolResult {
                call_id,
                tool: _,
                output,
                status,
                images,
            } => {
                // A result with images is Anthropic's content array -- its text,
                // then an `image` block each -- which llmux carries on as the
                // nested `input_image` both of its Responses backends read
                // (`2lab-ai/llmux@4b3d4a4 src/provider/responses_request.rs:1137-1190`,
                // `:1484-1500`). Without images it is the string it always was.
                let content = if images.is_empty() {
                    Value::from(output.as_str())
                } else {
                    let mut parts = vec![json_block([
                        ("type", Value::from("text")),
                        ("text", Value::from(output.as_str())),
                    ])];
                    parts.extend(
                        images
                            .iter()
                            .map(|image| image_block(image.media_type, &image.data)),
                    );
                    Value::Array(parts)
                };
                let mut block = json_block([
                    ("type", Value::from("tool_result")),
                    ("tool_use_id", Value::from(ids.resolve(call_id))),
                    ("content", content),
                ]);
                // Anthropic's own flag for a result that is an error
                // (`tool_result.is_error`), written only when it is one, so
                // every other result is the bytes it always was. A refusal is
                // one too: the Messages tool result has no word for a denial
                // of its own, and llmux reads exactly this boolean
                // (`2lab-ai/llmux src/provider/responses_request.rs:1148-1151`).
                // What it was refused for is the content.
                if *status != crate::gateway::protocol::ResultStatus::Success {
                    if let Value::Object(map) = &mut block {
                        map.insert("is_error".to_string(), Value::Bool(true));
                    }
                }
                wire.results.push(block);
            }
            // Anthropic's base64 image block, which llmux reads on a user
            // message and nowhere else (`2lab-ai/llmux@4b3d4a4
            // src/provider/responses_request.rs:44`, `:109-135`, `:736-830`):
            // up to 20 MiB decoded, png/jpeg/webp/gif -- what
            // [`crate::image`] attaches -- and never a `url` source. Whether the
            // model behind the daemon reads images is the daemon's to say; its
            // catalog has no field for it, so a refusal arrives as its 400.
            ContentPart::Image {
                media_type, data, ..
            } => wire.blocks.push(image_block(*media_type, data)),
        }
    }
    wire
}

/// Anthropic's base64 `image` block.
fn image_block(media_type: crate::image::MediaType, data: &[u8]) -> Value {
    json_block([
        ("type", Value::from("image")),
        (
            "source",
            json_block([
                ("type", Value::from("base64")),
                ("media_type", Value::from(media_type.label())),
                ("data", Value::from(crate::image::base64(data))),
            ]),
        ),
    ])
}

fn json_block<const N: usize>(entries: [(&str, Value); N]) -> Value {
    let mut map = Map::with_capacity(N);
    for (key, value) in entries {
        map.insert(key.to_string(), value);
    }
    Value::Object(map)
}

struct WireMessages<'a>(&'a [WireMessage]);

impl Serialize for WireMessages<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for message in self.0 {
            seq.serialize_element(&WireMessageBody(message))?;
        }
        seq.end()
    }
}

struct WireMessageBody<'a>(&'a WireMessage);

impl Serialize for WireMessageBody<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(2))?;
        map.serialize_entry("role", self.0.role)?;
        map.serialize_entry("content", &ContentBlocks(self.0))?;
        map.end()
    }
}

/// The content array: results first, then everything else.
struct ContentBlocks<'a>(&'a WireMessage);

impl Serialize for ContentBlocks<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let message = self.0;
        let mut seq =
            serializer.serialize_seq(Some(message.results.len() + message.blocks.len()))?;
        for block in message.results.iter().chain(&message.blocks) {
            seq.serialize_element(block)?;
        }
        seq.end()
    }
}

/// The advertised tool list, renamed into Anthropic's envelope.
struct WireTools<'a>(&'a [Value]);

impl Serialize for WireTools<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for tool in self.0 {
            seq.serialize_element(&anthropic_tool(tool))?;
        }
        seq.end()
    }
}

/// One advertised tool as Anthropic spells it.
///
/// The registry's envelope is `{type, name, description, inputSchema}`
/// (`src/tools/spec.rs` `advertisement`); Anthropic's is
/// `{name, description, input_schema}`. This is a rename and a drop of the
/// Gateway's `function` marker, nothing more -- the schema itself belongs to the
/// registry that owns each tool and is copied through untouched.
///
/// Every tool reaching here has passed [`check_tool`], so the name and the
/// schema are known to be present: this function renames, it does not decide.
fn anthropic_tool(tool: &Value) -> Value {
    let Some(object) = tool.as_object() else {
        return tool.clone();
    };
    let mut mapped = Map::new();
    for key in ["name", "description"] {
        if let Some(value) = object.get(key) {
            mapped.insert(key.to_string(), value.clone());
        }
    }
    if let Some(schema) = schema_of(object) {
        mapped.insert("input_schema".to_string(), schema.clone());
    }
    Value::Object(mapped)
}

struct ToolChoiceBody(ToolChoice);

impl Serialize for ToolChoiceBody {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        // Anthropic spells "the model must call something" `any`, where the
        // Gateway spells it `required`; `auto` and `none` are shared spellings.
        let label = match self.0 {
            ToolChoice::Auto => "auto",
            ToolChoice::None => "none",
            ToolChoice::Required => "any",
        };
        let mut map = serializer.serialize_map(Some(1))?;
        map.serialize_entry("type", label)?;
        map.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_message_with_only_empty_text_contributes_nothing() {
        let message = crate::gateway::protocol::Message {
            role: Role::Assistant,
            content: vec![ContentPart::Text {
                text: String::new(),
            }],
        };
        assert!(map_message(&message, &Projection::identity()).is_empty());
    }

    #[test]
    fn a_call_that_never_produced_a_result_is_answered_as_an_error() {
        let message =
            crate::gateway::protocol::Message::tool_error("toolu_1", "terminal", "aborted by user");
        let wire = map_message(&message, &Projection::identity());
        assert_eq!(
            wire.results,
            vec![json!({
                "type": "tool_result",
                "tool_use_id": "toolu_1",
                "content": "aborted by user",
                "is_error": true
            })]
        );
        // A refusal too: the Messages tool result has no denial of its own.
        let refused = map_message(
            &crate::gateway::protocol::Message::tool_ended(
                "toolu_1",
                "write_file",
                "write_file was not permitted: no",
                crate::gateway::protocol::ResultStatus::Denied,
            ),
            &Projection::identity(),
        );
        assert_eq!(refused.results[0]["is_error"], json!(true));
        let ordinary = map_message(
            &crate::gateway::protocol::Message::tool_result("toolu_1", "terminal", "ok"),
            &Projection::identity(),
        );
        assert!(ordinary.results[0].get("is_error").is_none());
    }

    #[test]
    fn a_tool_already_spelling_input_schema_is_not_renamed_twice() {
        assert_eq!(
            anthropic_tool(&json!({ "name": "t", "input_schema": { "type": "object" } })),
            json!({ "name": "t", "input_schema": { "type": "object" } })
        );
        assert!(check_tool(&json!({ "name": "t", "input_schema": {} })).is_ok());
    }

    #[test]
    fn a_refusal_names_the_tool_it_could_not_advertise() {
        let err =
            check_tool(&json!({ "name": "read_file", "description": "d" })).expect_err("no schema");
        let message = err.to_string();
        assert!(message.contains("read_file"), "{message}");
        assert!(message.contains("inputSchema"), "{message}");
    }

    #[test]
    fn an_effort_rides_as_output_config_effort_and_nothing_is_sent_without_one() {
        let request = CompletionRequest {
            model: "fable".to_string(),
            messages: vec![crate::gateway::protocol::Message::user("hi")],
            tools: Vec::new(),
            tool_choice: ToolChoice::Auto,
        };
        let plain: Value = serde_json::from_str(&body(&request).expect("valid")).expect("json");
        assert_eq!(plain.get("output_config"), None);
        // Spelled as the catalog spells it: no `max` -> `xhigh` here, which is
        // the Gateway route's rule and not llmux's.
        let max: Value = serde_json::from_str(
            &body_with(
                &request,
                &RequestOptions {
                    reasoning: Some("max".to_string()),
                    // llmux reads no per-request speed (its codex tier is the
                    // daemon's own `fast` setting), so these are not sent.
                    fast: true,
                    ultrafast: true,
                    ..RequestOptions::default()
                },
            )
            .expect("valid"),
        )
        .expect("json");
        assert_eq!(max["output_config"], json!({ "effort": "max" }));
        assert_eq!(max.get("service_tier"), None);
        assert_eq!(max.get("providerOptions"), None);
    }

    #[test]
    fn an_image_is_anthropics_base64_block_on_the_user_message_after_its_text() {
        let shot: std::sync::Arc<[u8]> = std::sync::Arc::from(crate::image::fixture::SHOT_PNG);
        let request = CompletionRequest {
            model: "fable".to_string(),
            messages: vec![
                crate::gateway::protocol::Message::user_with_images(
                    "[Image #1] what?",
                    [ContentPart::Image {
                        id: 1,
                        media_type: crate::image::MediaType::Png,
                        data: std::sync::Arc::clone(&shot),
                        saved: None,
                    }],
                ),
                crate::gateway::protocol::Message::assistant(Some("red"), Vec::new()),
                crate::gateway::protocol::Message::user("and now?"),
            ],
            tools: Vec::new(),
            tool_choice: ToolChoice::Auto,
        };
        let parsed: Value = serde_json::from_str(&body(&request).expect("valid")).expect("json");
        assert_eq!(
            parsed["messages"][0],
            json!({"role": "user", "content": [
                {"type": "text", "text": "[Image #1] what?"},
                {"type": "image", "source": {
                    "type": "base64",
                    "media_type": "image/png",
                    "data": crate::image::fixture::SHOT_PNG_BASE64,
                }},
            ]})
        );
        // Never a `url` source: the bytes travel, and nothing names a place
        // the daemon would have to fetch them from.
        assert!(!parsed.to_string().contains("\"url\""), "{parsed}");
    }

    #[test]
    fn a_tool_results_image_is_an_image_block_inside_its_tool_result() {
        // Anthropic's content array, which llmux carries on as a nested
        // `input_image` (`2lab-ai/llmux@4b3d4a4
        // src/provider/responses_request.rs:1484-1500`); a result without an
        // image is the string it always was.
        let call = |id: &str| crate::gateway::protocol::ToolCall {
            id: id.to_string(),
            name: "read_file".to_string(),
            input: json!({"path": "shot.png"}),
        };
        let request = CompletionRequest {
            model: "fable".to_string(),
            messages: vec![
                crate::gateway::protocol::Message::user("look"),
                crate::gateway::protocol::Message::assistant(None, vec![call("c1"), call("c2")]),
                crate::gateway::protocol::Message::tool_result_with_images(
                    "c1",
                    "read_file",
                    "attached",
                    vec![crate::image::ToolImage {
                        media_type: crate::image::MediaType::Png,
                        data: std::sync::Arc::from(crate::image::fixture::SHOT_PNG),
                        path: "shot.png".to_string(),
                    }],
                ),
                crate::gateway::protocol::Message::tool_result("c2", "read_file", "labels"),
            ],
            tools: Vec::new(),
            tool_choice: ToolChoice::Auto,
        };
        let parsed: Value = serde_json::from_str(&body(&request).expect("valid")).expect("json");
        assert_eq!(
            parsed["messages"][2],
            json!({"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "c1", "content": [
                    {"type": "text", "text": "attached"},
                    {"type": "image", "source": {
                        "type": "base64",
                        "media_type": "image/png",
                        "data": crate::image::fixture::SHOT_PNG_BASE64,
                    }},
                ]},
                {"type": "tool_result", "tool_use_id": "c2", "content": "labels"},
            ]})
        );
    }

    #[test]
    fn system_text_is_absent_rather_than_empty() {
        assert_eq!(
            system_text(&[crate::gateway::protocol::Message::system("")]),
            None
        );
        assert_eq!(
            system_text(&[crate::gateway::protocol::Message::user("hi")]),
            None
        );
    }
}
