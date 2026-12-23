//! The llmux backend: the exact bytes xfx sends to a local llmux daemon, what
//! it accepts back, and the `xfx setup llmux` command that points it there.
//!
//! Three layers are proven here, and each one is a product promise:
//!
//! 1. the Anthropic Messages request body a [`CompletionRequest`] becomes;
//! 2. what xfx accepts back, including every way an Anthropic stream can lie or
//!    stop; and
//! 3. what `xfx ask` and `xfx setup llmux` do against a daemon on loopback.
//!
//! Nothing here talks to a real llmux daemon and nothing here carries an llmux
//! credential: the whole point of the backend is that a loopback request needs
//! none. The fake in `support::fake_llmux` binds an ephemeral port and records
//! exactly what it was sent.

mod support;

use std::path::PathBuf;

use serde_json::{json, Value};
use tempfile::TempDir;

use xfx::config::{Environment, RuntimeConfig};
use xfx::gateway::protocol::{
    Completion, CompletionRequest, FinishReason, Message, ToolCall, ToolChoice,
};
use xfx::gateway::sse::{SseError, MAX_EVENT_BYTES};
use xfx::gateway::{CancelToken, DeltaSink, Provider, ProviderError, Trouble};
use xfx::llmux::sse::AnthropicReader;
use xfx::llmux::LlmuxProvider;
use xfx::llmux::{protocol, setup};
use xfx::provider::model::ModelCatalog;
use xfx::provider::{ProviderId, Wire};

use support::fake_gateway::Reply;

/// Runs one async library call to completion.
///
/// The setup entry points are `async` because they open sockets; a test that
/// only wants the answer does not need a `#[tokio::test]` around everything else
/// it is asserting.
fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a test runtime")
        .block_on(future)
}
use support::fake_llmux::{
    anthropic_answer, anthropic_error, anthropic_event, anthropic_redacted_block, anthropic_start,
    anthropic_stop, anthropic_text_block, anthropic_thinking_block, anthropic_thinking_then_tool,
    anthropic_tool_answer, anthropic_tool_block, catalog, FakeLlmux,
};

// ---------------------------------------------------------------------------
// request serialization
// ---------------------------------------------------------------------------

fn body_of(request: &CompletionRequest) -> Value {
    let body = protocol::body(request).expect("serialize");
    serde_json::from_str(&body).unwrap_or_else(|err| panic!("body is not JSON ({err}): {body}"))
}

fn user_request(prompt: &str) -> CompletionRequest {
    CompletionRequest {
        model: "fable".to_string(),
        messages: vec![Message::user(prompt)],
        tools: Vec::new(),
        tool_choice: ToolChoice::None,
    }
}

#[test]
fn a_request_carries_the_model_a_token_ceiling_and_a_stream_flag() {
    let body = protocol::body(&user_request("hi")).expect("serialize");
    // Anthropic requires `max_tokens`; the value is compiled in because nothing
    // in the invocation chooses it.
    assert!(
        body.starts_with("{\"model\":\"fable\",\"max_tokens\":"),
        "{body}"
    );

    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["model"], "fable");
    assert_eq!(parsed["max_tokens"], json!(64_000));
    assert_eq!(parsed["stream"], json!(true));
    assert_eq!(
        parsed["messages"],
        json!([{ "role": "user", "content": [{ "type": "text", "text": "hi" }] }])
    );
    // A request with no tools carries neither key: an empty `tools` array with
    // a `tool_choice` beside it asks the model to choose among nothing.
    assert!(parsed.get("tools").is_none(), "{parsed}");
    assert!(parsed.get("tool_choice").is_none(), "{parsed}");
    assert!(parsed.get("system").is_none(), "{parsed}");
}

#[test]
fn a_request_says_nothing_about_thinking_because_the_daemon_refuses_the_pin() {
    // Measured against the live daemon on 2026-08-22: model `fable` answers
    // `"thinking":{"type":"disabled"}` with HTTP 400 --
    // `"thinking.type.disabled" is not supported for this model. Thinking
    // defaults to adaptive mode when not specified`. `fable` is what `setup`
    // selects, so pinning the field broke the default configuration. The field
    // is omitted; adaptive is the server's default and the responses it
    // produces are preserved rather than suppressed.
    let parsed = body_of(&user_request("hi"));
    assert!(parsed.get("thinking").is_none(), "got {parsed}");
}

#[test]
fn system_messages_become_the_top_level_system_field_and_leave_the_prompt() {
    let request = CompletionRequest {
        model: "fable".to_string(),
        messages: vec![
            Message::system("be terse"),
            Message::system("cite files"),
            Message::user("hi"),
        ],
        tools: Vec::new(),
        tool_choice: ToolChoice::None,
    };
    let parsed = body_of(&request);
    assert_eq!(parsed["system"], "be terse\n\ncite files");
    assert_eq!(
        parsed["messages"],
        json!([{ "role": "user", "content": [{ "type": "text", "text": "hi" }] }]),
        "a system message never appears in `messages`"
    );
}

#[test]
fn consecutive_messages_of_one_role_are_merged_because_anthropic_alternates() {
    let request = CompletionRequest {
        model: "fable".to_string(),
        messages: vec![
            Message::user("first"),
            Message::user("second"),
            Message::assistant(Some("thinking"), Vec::new()),
            Message::assistant(Some("still"), Vec::new()),
        ],
        tools: Vec::new(),
        tool_choice: ToolChoice::None,
    };
    assert_eq!(
        body_of(&request)["messages"],
        json!([
            {
                "role": "user",
                "content": [
                    { "type": "text", "text": "first" },
                    { "type": "text", "text": "second" },
                ],
            },
            {
                "role": "assistant",
                "content": [
                    { "type": "text", "text": "thinking" },
                    { "type": "text", "text": "still" },
                ],
            },
        ])
    );
}

#[test]
fn a_tool_round_trip_becomes_tool_use_then_a_tool_result_on_a_user_message() {
    let request = CompletionRequest {
        model: "fable".to_string(),
        messages: vec![
            Message::user("read it"),
            Message::assistant(
                Some("looking"),
                vec![ToolCall {
                    id: "call_1".to_string(),
                    name: "read_file".to_string(),
                    input: json!({ "path": "a.txt" }),
                }],
            ),
            Message::tool_result("call_1", "read_file", "contents"),
        ],
        tools: Vec::new(),
        tool_choice: ToolChoice::None,
    };
    assert_eq!(
        body_of(&request)["messages"],
        json!([
            { "role": "user", "content": [{ "type": "text", "text": "read it" }] },
            {
                "role": "assistant",
                "content": [
                    { "type": "text", "text": "looking" },
                    {
                        "type": "tool_use",
                        "id": "call_1",
                        "name": "read_file",
                        "input": { "path": "a.txt" },
                    },
                ],
            },
            {
                "role": "user",
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": "call_1",
                    "content": "contents",
                }],
            },
        ])
    );
}

#[test]
fn a_tool_result_leads_the_user_message_it_shares_with_typed_text() {
    // Anthropic requires every `tool_result` block to come first in the user
    // message that answers a tool round. The next prompt is an ordinary user
    // message, and the merge rule puts the two in one message.
    let request = CompletionRequest {
        model: "fable".to_string(),
        messages: vec![
            Message::user("go"),
            Message::assistant(
                None,
                vec![
                    ToolCall {
                        id: "a".to_string(),
                        name: "read_file".to_string(),
                        input: json!({}),
                    },
                    ToolCall {
                        id: "b".to_string(),
                        name: "read_file".to_string(),
                        input: json!({}),
                    },
                ],
            ),
            Message::user("and also this"),
            Message::tool_result("a", "read_file", "first"),
            Message::tool_result("b", "read_file", "second"),
        ],
        tools: Vec::new(),
        tool_choice: ToolChoice::None,
    };
    assert_eq!(
        body_of(&request)["messages"][2],
        json!({
            "role": "user",
            "content": [
                { "type": "tool_result", "tool_use_id": "a", "content": "first" },
                { "type": "tool_result", "tool_use_id": "b", "content": "second" },
                { "type": "text", "text": "and also this" },
            ],
        })
    );
}

#[test]
fn an_empty_text_part_is_omitted_and_never_becomes_an_empty_message() {
    // Anthropic refuses a message whose content array is empty, so a message
    // that has nothing left after the empty text is dropped rather than sent.
    let request = CompletionRequest {
        model: "fable".to_string(),
        messages: vec![
            Message::user("hi"),
            Message {
                role: xfx::gateway::protocol::Role::Assistant,
                content: vec![xfx::gateway::protocol::ContentPart::Text {
                    text: String::new(),
                }],
            },
            Message::user("still here"),
        ],
        tools: Vec::new(),
        tool_choice: ToolChoice::None,
    };
    assert_eq!(
        body_of(&request)["messages"],
        json!([{
            "role": "user",
            "content": [
                { "type": "text", "text": "hi" },
                { "type": "text", "text": "still here" },
            ],
        }]),
        "an emptied message is dropped, and the two around it then merge"
    );
}

#[test]
fn advertised_tools_are_renamed_into_the_anthropic_envelope() {
    // The registry's envelope is `{type, name, description, inputSchema}`; the
    // Anthropic one is `{name, description, input_schema}`. Nothing else moves.
    let advertisement = xfx::tools::Registry::builtin().advertisement()[0].clone();
    let request = CompletionRequest {
        model: "fable".to_string(),
        messages: vec![Message::user("hi")],
        tools: vec![advertisement.clone()],
        tool_choice: ToolChoice::Auto,
    };
    let parsed = body_of(&request);
    assert_eq!(
        parsed["tools"],
        json!([{
            "name": advertisement["name"],
            "description": advertisement["description"],
            "input_schema": advertisement["inputSchema"],
        }])
    );
    assert!(
        parsed["tools"][0].get("type").is_none(),
        "the Gateway's function envelope is not an Anthropic tool key"
    );
    assert!(
        parsed["tools"][0].get("inputSchema").is_none(),
        "the camelCase spelling must not survive the rename"
    );
}

#[test]
fn a_tool_without_a_usable_schema_is_refused_before_the_socket_opens() {
    // The rename reverse-engineers the registry's envelope. If that envelope is
    // ever renamed, emitting the tool without `input_schema` would leave the
    // model to invent arguments for a tool that runs on the operator's machine.
    // Silent corruption; a refusal naming the tool is the only honest outcome.
    for tool in [
        json!({ "name": "read_file", "description": "d" }),
        json!({ "name": "read_file", "description": "d", "inputSchema": "not an object" }),
        json!({ "description": "d", "inputSchema": {} }),
        json!({ "name": "", "description": "d", "inputSchema": {} }),
        json!("an opaque tool"),
    ] {
        let request = CompletionRequest {
            model: "fable".to_string(),
            messages: vec![Message::user("hi")],
            tools: vec![tool.clone()],
            tool_choice: ToolChoice::Auto,
        };
        let err = protocol::body(&request).expect_err("`{tool}` is not advertisable");
        assert!(err.to_string().contains("tool"), "for {tool}: {err}");
    }

    // The registry's real advertisement still passes, which is what makes the
    // check a guard rather than a wall.
    let request = CompletionRequest {
        model: "fable".to_string(),
        messages: vec![Message::user("hi")],
        tools: xfx::tools::Registry::builtin().advertisement(),
        tool_choice: ToolChoice::Auto,
    };
    assert!(protocol::body(&request).is_ok());
}

#[test]
fn the_tool_choice_table_is_the_anthropic_vocabulary() {
    for (choice, expected) in [
        (ToolChoice::Auto, json!({ "type": "auto" })),
        (ToolChoice::Required, json!({ "type": "any" })),
        (ToolChoice::None, json!({ "type": "none" })),
    ] {
        let request = CompletionRequest {
            model: "fable".to_string(),
            messages: vec![Message::user("hi")],
            tools: vec![json!({ "name": "t", "description": "d", "inputSchema": {} })],
            tool_choice: choice,
        };
        assert_eq!(body_of(&request)["tool_choice"], expected, "{choice:?}");
    }
}

#[test]
fn a_prompt_that_renders_to_no_usable_messages_is_refused_before_the_socket() {
    use xfx::gateway::protocol::{ContentPart, ProtocolError, Role};

    // System messages leave `messages` entirely and empty-rendering ones are
    // dropped, so a prompt that is only those produces `"messages":[]` -- which
    // Anthropic answers with a 400 xfx would have to explain. And a history
    // beginning with an assistant turn is the other shape Anthropic refuses.
    let only_system = CompletionRequest {
        model: "fable".to_string(),
        messages: vec![Message::system("be terse")],
        tools: Vec::new(),
        tool_choice: ToolChoice::None,
    };
    assert!(
        matches!(
            protocol::body(&only_system),
            Err(ProtocolError::EmptyPrompt)
        ),
        "got {:?}",
        protocol::body(&only_system)
    );

    let all_empty = CompletionRequest {
        model: "fable".to_string(),
        messages: vec![Message {
            role: Role::User,
            content: vec![ContentPart::Text {
                text: String::new(),
            }],
        }],
        tools: Vec::new(),
        tool_choice: ToolChoice::None,
    };
    assert!(matches!(
        protocol::body(&all_empty),
        Err(ProtocolError::EmptyPrompt)
    ));

    let assistant_first = CompletionRequest {
        model: "fable".to_string(),
        messages: vec![
            Message::system("be terse"),
            Message::assistant(Some("I was here first"), Vec::new()),
            Message::user("hi"),
        ],
        tools: Vec::new(),
        tool_choice: ToolChoice::None,
    };
    let err = protocol::body(&assistant_first).expect_err("anthropic requires a user turn first");
    assert!(err.to_string().contains("user"), "got {err}");
}

#[test]
fn an_invalid_prompt_is_refused_by_the_same_rules_as_the_gateway() {
    use xfx::gateway::protocol::ProtocolError;

    let orphan = CompletionRequest {
        model: "fable".to_string(),
        messages: vec![Message::tool_result("ghost", "read_file", "x")],
        tools: Vec::new(),
        tool_choice: ToolChoice::None,
    };
    assert!(matches!(
        protocol::body(&orphan),
        Err(ProtocolError::UnmatchedToolResult { .. })
    ));

    let empty = CompletionRequest {
        model: "fable".to_string(),
        messages: Vec::new(),
        tools: Vec::new(),
        tool_choice: ToolChoice::None,
    };
    assert!(matches!(
        protocol::body(&empty),
        Err(ProtocolError::EmptyPrompt)
    ));
}

// ---------------------------------------------------------------------------
// response decoding
// ---------------------------------------------------------------------------

/// The bytes a real llmux daemon on this machine answered a keyless loopback
/// `POST /v1/messages` with, captured on 2026-08-22 and stored verbatim.
///
/// It is a test vector rather than an illustration: the padding whitespace after
/// each JSON document, the `event:` names, and the `ping` frame are all in it
/// because the daemon really sends them, and a decoder written only against the
/// documented shape would be a decoder that has never seen the wire.
const LIVE_FIXTURE: &str = include_str!("support/llmux-live-minimal.sse");

#[derive(Default)]
struct Collected(Vec<String>);

impl DeltaSink for Collected {
    fn text_delta(&mut self, text: &str) -> std::io::Result<()> {
        self.0.push(text.to_string());
        Ok(())
    }
}

/// Decodes a whole body in one push, the way a small answer arrives.
fn decode(body: &str) -> (Result<Completion, SseError>, Vec<String>) {
    let mut deltas = Collected::default();
    let mut reader = AnthropicReader::new();
    match reader.push(body.as_bytes(), &mut deltas) {
        Ok(()) => (reader.finish(), deltas.0),
        Err(err) => (Err(err), deltas.0),
    }
}

#[test]
fn the_live_daemon_stream_decodes_into_one_completion() {
    let (completion, deltas) = decode(LIVE_FIXTURE);
    let completion = completion.expect("the live fixture is a complete answer");
    assert_eq!(deltas, ["OK"], "text arrives as it is decoded");
    assert_eq!(completion.text, "OK");
    assert_eq!(completion.finish_reason, FinishReason::Stop);
    assert_eq!(completion.usage.input_tokens, Some(10));
    assert_eq!(completion.usage.output_tokens, Some(4));
    assert!(completion.tool_calls.is_empty());
    assert_eq!(completion.provider_detail, None);
    assert_eq!(
        completion.wire,
        Wire::AnthropicMessages,
        "the decoder stamps the wire that answered"
    );
}

#[test]
fn the_live_daemon_stream_decodes_the_same_one_byte_at_a_time() {
    // Transport boundaries never line up with event boundaries on a real
    // stream, so the state has to live in the decoder rather than in the caller.
    let mut deltas = Collected::default();
    let mut reader = AnthropicReader::new();
    for byte in LIVE_FIXTURE.as_bytes() {
        reader.push(&[*byte], &mut deltas).expect("push one byte");
    }
    let completion = reader.finish().expect("finish");
    assert_eq!(deltas.0, ["OK"]);
    assert_eq!(completion.text, "OK");
    assert_eq!(completion.finish_reason, FinishReason::Stop);
    assert_eq!(completion.usage.output_tokens, Some(4));
}

#[test]
fn a_ping_and_an_unknown_event_carry_nothing_and_stop_nothing() {
    let body = format!(
        "{}{}{}{}",
        anthropic_event("ping", json!({ "type": "ping" })),
        anthropic_event("something_new", json!({ "type": "something_new", "x": 1 })),
        anthropic_text_block(0, &["hi"]),
        anthropic_stop("end_turn", 1, 2),
    );
    let (completion, deltas) = decode(&body);
    assert_eq!(deltas, ["hi"]);
    assert_eq!(completion.expect("finish").text, "hi");
}

#[test]
fn a_tool_use_block_is_assembled_from_its_streamed_input_json() {
    let body = format!(
        "{}{}{}{}{}",
        anthropic_event(
            "content_block_start",
            json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "tool_use", "id": "toolu_1", "name": "read_file" },
            })
        ),
        anthropic_event(
            "content_block_delta",
            json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "input_json_delta", "partial_json": "{\"path\":" },
            })
        ),
        anthropic_event(
            "content_block_delta",
            json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "input_json_delta", "partial_json": "\"a.txt\"}" },
            })
        ),
        anthropic_event(
            "content_block_stop",
            json!({ "type": "content_block_stop", "index": 0 })
        ),
        anthropic_stop("tool_use", 7, 9),
    );
    let completion = decode(&body).0.expect("finish");
    assert_eq!(completion.finish_reason, FinishReason::ToolCalls);
    assert_eq!(completion.tool_calls.len(), 1);
    assert_eq!(completion.tool_calls[0].id, "toolu_1");
    assert_eq!(completion.tool_calls[0].name, "read_file");
    assert_eq!(completion.tool_calls[0].input, json!({ "path": "a.txt" }));
    assert_eq!(completion.usage.input_tokens, Some(7));
    assert_eq!(completion.usage.output_tokens, Some(9));
}

#[test]
fn a_tool_use_block_that_streamed_no_input_is_an_empty_object() {
    // Anthropic sends no `input_json_delta` at all for a tool whose schema has
    // no required fields, so "nothing arrived" means `{}` rather than a failure.
    let body = format!(
        "{}{}{}",
        anthropic_event(
            "content_block_start",
            json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "tool_use", "id": "toolu_1", "name": "list_files" },
            })
        ),
        anthropic_event(
            "content_block_stop",
            json!({ "type": "content_block_stop", "index": 0 })
        ),
        anthropic_stop("tool_use", 1, 1),
    );
    let completion = decode(&body).0.expect("finish");
    assert_eq!(completion.tool_calls[0].input, json!({}));
}

#[test]
fn an_unparsable_streamed_input_is_rejected_rather_than_guessed() {
    let body = format!(
        "{}{}{}",
        anthropic_event(
            "content_block_start",
            json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "tool_use", "id": "toolu_1", "name": "read_file" },
            })
        ),
        anthropic_event(
            "content_block_delta",
            json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "input_json_delta", "partial_json": "{\"path\":" },
            })
        ),
        anthropic_event(
            "content_block_stop",
            json!({ "type": "content_block_stop", "index": 0 })
        ),
    );
    match decode(&body).0 {
        Err(SseError::InvalidToolCall { detail }) => {
            assert!(detail.contains("toolu_1"), "the id must be named: {detail}");
        }
        other => panic!("expected an invalid tool call, got {other:?}"),
    }
}

#[test]
fn a_call_the_output_limit_cut_is_named_and_carries_no_arguments() {
    let opened = anthropic_event(
        "content_block_start",
        json!({
            "type": "content_block_start",
            "index": 0,
            "content_block": { "type": "tool_use", "id": "toolu_1", "name": "write_file" },
        }),
    );
    for (how, blocks) in [
        (
            "closed on half a document",
            anthropic_tool_block(0, "toolu_1", "write_file", &["{\"path\":\"a.md\",\"con"]),
        ),
        // What llmux writes for a GPT call the limit stopped before its first
        // argument (`2lab-ai/llmux@152db987 src/provider/responses.rs:1048-1080`).
        (
            "llmux's own mark",
            anthropic_tool_block(0, "toolu_1", "write_file", &["{"]),
        ),
        ("never closed", opened),
    ] {
        let completion = decode(&format!("{blocks}{}", anthropic_stop("max_tokens", 1, 1)))
            .0
            .unwrap_or_else(|err| panic!("{how}: {err}"));
        assert_eq!(completion.finish_reason, FinishReason::Length, "{how}");
        assert_eq!(
            completion.tool_calls,
            [ToolCall {
                id: "toolu_1".to_string(),
                name: "write_file".to_string(),
                input: Value::Null,
            }],
            "{how}"
        );
        // The block goes back to the provider, which takes only an object.
        assert_eq!(completion.raw_content[0]["input"], json!({}), "{how}");

        // The same bytes under any other stop are a broken call, not a cut one.
        for stop in [anthropic_stop("tool_use", 1, 1), String::new()] {
            assert!(
                matches!(
                    decode(&format!("{blocks}{stop}")).0,
                    Err(SseError::InvalidToolCall { .. })
                ),
                "{how}"
            );
        }
    }
}

#[test]
fn a_window_that_ran_out_is_the_same_cut_as_a_ceiling_that_did() {
    // A current Claude model takes a ceiling larger than the room its window
    // has left, and says this when the room is what ran out.
    let completion = decode(&anthropic_stop("model_context_window_exceeded", 1, 1))
        .0
        .expect("a known stop");
    assert_eq!(completion.finish_reason, FinishReason::Length);
}

#[test]
fn two_tool_blocks_claiming_one_id_are_refused() {
    let mut body = String::new();
    for index in [0, 1] {
        body.push_str(&anthropic_event(
            "content_block_start",
            json!({
                "type": "content_block_start",
                "index": index,
                "content_block": { "type": "tool_use", "id": "toolu_1", "name": "read_file" },
            }),
        ));
        body.push_str(&anthropic_event(
            "content_block_stop",
            json!({ "type": "content_block_stop", "index": index }),
        ));
    }
    assert!(matches!(
        decode(&body).0,
        Err(SseError::DuplicateToolCallId { .. })
    ));
}

#[test]
fn every_content_block_is_reconstructed_in_arrival_order() {
    // Anthropic requires a tool continuation to return prior thinking blocks
    // unchanged, in order, signatures intact. That is only possible if the
    // decoder keeps them, so it rebuilds each block in the non-streaming shape
    // the next request has to send back.
    let body = format!(
        "{}{}{}{}{}",
        anthropic_start("claude-fake", 3),
        anthropic_thinking_block(0, &["step one. ", "step two."], "sig-abc123"),
        anthropic_text_block(1, &["the ", "answer"]),
        anthropic_tool_block(2, "toolu_1", "read_file", &["{\"path\":\"a.txt\"}"]),
        anthropic_stop("tool_use", 3, 5),
    );
    let (completion, deltas) = decode(&body);
    let completion = completion.expect("finish");

    assert_eq!(
        deltas,
        ["the ", "answer"],
        "reasoning never reaches the sink"
    );
    assert_eq!(completion.text, "the answer");
    assert_eq!(
        completion.raw_content,
        vec![
            json!({
                "type": "thinking",
                "thinking": "step one. step two.",
                "signature": "sig-abc123",
            }),
            json!({ "type": "text", "text": "the answer" }),
            json!({
                "type": "tool_use",
                "id": "toolu_1",
                "name": "read_file",
                "input": { "path": "a.txt" },
            }),
        ]
    );
}

#[test]
fn a_redacted_thinking_block_survives_with_its_payload() {
    // It carries no deltas at all -- the data arrives whole at block start --
    // so a decoder that only listened for deltas dropped it entirely.
    let body = format!(
        "{}{}{}",
        anthropic_redacted_block(0, "EncryptedPayload=="),
        anthropic_text_block(1, &["ok"]),
        anthropic_stop("end_turn", 1, 1),
    );
    let completion = decode(&body).0.expect("finish");
    assert_eq!(
        completion.raw_content[0],
        json!({ "type": "redacted_thinking", "data": "EncryptedPayload==" })
    );
}

#[test]
fn a_block_type_this_version_does_not_know_is_preserved_verbatim() {
    // Forward compatibility: xfx cannot replay what it threw away, and it must
    // not guess at a shape Anthropic added after this build.
    let body = format!(
        "{}{}{}",
        anthropic_event(
            "content_block_start",
            json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "something_new", "payload": { "a": 1 } },
            })
        ),
        anthropic_event(
            "content_block_stop",
            json!({ "type": "content_block_stop", "index": 0 })
        ),
        anthropic_stop("end_turn", 1, 1),
    );
    let completion = decode(&body).0.expect("finish");
    assert_eq!(
        completion.raw_content,
        vec![json!({ "type": "something_new", "payload": { "a": 1 } })]
    );
}

#[test]
fn a_thinking_stream_is_bounded_like_any_other_accumulation() {
    let mut reader = AnthropicReader::new();
    let mut deltas = Collected::default();
    let opened = anthropic_event(
        "content_block_start",
        json!({
            "type": "content_block_start",
            "index": 0,
            "content_block": { "type": "thinking", "thinking": "" },
        }),
    );
    reader.push(opened.as_bytes(), &mut deltas).expect("open");
    let frame = anthropic_event(
        "content_block_delta",
        json!({
            "type": "content_block_delta",
            "index": 0,
            "delta": { "type": "thinking_delta", "thinking": "x".repeat(64 * 1024) },
        }),
    );
    let mut pushes = 0usize;
    let outcome = loop {
        pushes += 1;
        assert!(pushes < 1024, "the ceiling was never reached");
        if let Err(err) = reader.push(frame.as_bytes(), &mut deltas) {
            break err;
        }
    };
    assert!(
        matches!(outcome, SseError::CompletionTooLarge { .. }),
        "got {outcome:?}"
    );
}

#[test]
fn a_thinking_block_is_tracked_and_its_deltas_reach_nobody() {
    let body = format!(
        "{}{}{}{}",
        anthropic_event(
            "content_block_start",
            json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "thinking", "thinking": "" },
            })
        ),
        anthropic_event(
            "content_block_delta",
            json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "thinking_delta", "thinking": "hmm" },
            })
        ),
        anthropic_event(
            "content_block_stop",
            json!({ "type": "content_block_stop", "index": 0 })
        ),
        anthropic_stop("end_turn", 1, 1),
    );
    let (completion, deltas) = decode(&body);
    assert!(deltas.is_empty(), "reasoning is not the answer: {deltas:?}");
    assert_eq!(completion.expect("finish").text, "");
}

#[test]
fn a_text_delta_on_a_block_that_is_not_text_never_reaches_the_answer() {
    // `Block::Text` and `Block::Opaque` were tracked and never consulted: any
    // text_delta appended to the answer whatever index it named. A daemon that
    // streamed reasoning as `text_delta` on a thinking block would have had it
    // silently spliced into the assistant's reply.
    let body = format!(
        "{}{}{}{}",
        anthropic_event(
            "content_block_start",
            json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "thinking", "thinking": "" },
            })
        ),
        anthropic_event(
            "content_block_delta",
            json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "text_delta", "text": "private reasoning" },
            })
        ),
        anthropic_text_block(1, &["the answer"]),
        anthropic_stop("end_turn", 1, 1),
    );
    let (completion, deltas) = decode(&body);
    assert_eq!(
        deltas,
        ["the answer"],
        "only the text block reaches the sink"
    );
    assert_eq!(completion.expect("finish").text, "the answer");
}

#[test]
fn a_text_delta_for_a_block_nobody_opened_is_dropped() {
    let body = format!(
        "{}{}",
        anthropic_event(
            "content_block_delta",
            json!({
                "type": "content_block_delta",
                "index": 7,
                "delta": { "type": "text_delta", "text": "from nowhere" },
            })
        ),
        anthropic_stop("end_turn", 1, 1),
    );
    let (completion, deltas) = decode(&body);
    assert!(deltas.is_empty(), "got {deltas:?}");
    assert_eq!(completion.expect("finish").text, "");
}

#[tokio::test]
async fn an_in_band_error_says_by_its_code_what_can_pass() {
    // Anthropic delivers `overloaded_error` and `rate_limit_error` as HTTP 200
    // plus an `error` frame, where the Gateway has a 429 or a 5xx for the same
    // condition: the way a failure arrives must not decide what can pass.
    for (kind, trouble) in [
        ("overloaded_error", Some(Trouble::Server)),
        ("rate_limit_error", Some(Trouble::RateLimited)),
        ("api_error", Some(Trouble::Server)),
        ("invalid_request_error", None),
        ("authentication_error", None),
        ("permission_error", None),
        ("not_found_error", None),
        ("something_new", None),
    ] {
        let daemon = FakeLlmux::start(vec![Reply::Sse(anthropic_event(
            "error",
            json!({
                "type": "error",
                "error": { "type": kind, "message": "upstream said so" },
            }),
        ))]);
        let err = stream_once(&daemon, &user_request("hi"))
            .await
            .0
            .expect_err("an error frame is not a completion");
        assert_eq!(err.trouble(), trouble, "for `{kind}`: {err}");
        assert!(
            err.to_string().contains("upstream said so"),
            "for `{kind}`: {err}"
        );
    }
}

#[test]
fn every_stop_reason_maps_to_a_reason_this_version_knows() {
    for (raw, expected) in [
        ("end_turn", FinishReason::Stop),
        ("stop_sequence", FinishReason::Stop),
        ("max_tokens", FinishReason::Length),
        ("refusal", FinishReason::ContentFilter),
    ] {
        let completion = decode(&anthropic_stop(raw, 1, 1)).0.expect("finish");
        assert_eq!(completion.finish_reason, expected, "for `{raw}`");
    }
    // `tool_use` needs a tool to have been called: the reason and the calls are
    // one claim, and a stream that makes half of it is refused.
    let body = format!(
        "{}{}",
        anthropic_tool_block(0, "toolu_1", "read_file", &["{}"]),
        anthropic_stop("tool_use", 1, 1),
    );
    let completion = decode(&body).0.expect("finish");
    assert_eq!(completion.finish_reason, FinishReason::ToolCalls);
    assert_eq!(completion.tool_calls.len(), 1);
}

#[test]
fn an_unknown_stop_reason_is_an_error_rather_than_a_guess() {
    // Mapping an unrecognized terminal state onto a known one would report a
    // future refusal, pause, or quota stop as a normal completion.
    match decode(&anthropic_stop("pause_turn", 1, 1)).0 {
        Err(SseError::UnknownFinishReason { raw }) => assert_eq!(raw, "pause_turn"),
        other => panic!("expected an unknown finish reason, got {other:?}"),
    }
}

#[test]
fn a_stream_that_stops_without_saying_why_is_not_an_answer() {
    // Truncation is a failure, not a short answer. `message_stop` alone does not
    // say the model finished -- only `message_delta` carries a stop reason.
    let partial = anthropic_event(
        "content_block_delta",
        json!({
            "type": "content_block_delta",
            "index": 0,
            "delta": { "type": "text_delta", "text": "half an ans" },
        }),
    );
    assert!(matches!(decode(&partial).0, Err(SseError::MissingFinish)));

    let stopped = format!(
        "{partial}{}",
        anthropic_event("message_stop", json!({ "type": "message_stop" }))
    );
    assert!(matches!(decode(&stopped).0, Err(SseError::MissingFinish)));
}

#[test]
fn an_error_event_under_a_two_hundred_is_still_a_provider_failure() {
    // llmux reports an upstream failure as an SSE `error` frame inside a 200
    // response, so a transport that only looked at the status would call this a
    // successful empty answer.
    let body = anthropic_event(
        "error",
        json!({
            "type": "error",
            "error": { "type": "overloaded_error", "message": "upstream is overloaded" },
        }),
    );
    match decode(&body).0 {
        Err(SseError::ProviderFailure { detail, .. }) => {
            assert_eq!(detail, "upstream is overloaded");
        }
        other => panic!("expected a provider failure, got {other:?}"),
    }
}

#[test]
fn a_frame_with_no_event_name_still_decodes() {
    // The `event:` line is optional in SSE and the payload carries the type, so
    // a bare `data:` frame has to decode identically.
    let body = format!(
        "data: {}\n\ndata: {}\n\ndata: {}\n\n",
        json!({
            "type": "content_block_start",
            "index": 0,
            "content_block": { "type": "text", "text": "" },
        }),
        json!({
            "type": "content_block_delta",
            "index": 0,
            "delta": { "type": "text_delta", "text": "bare" },
        }),
        json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" } }),
    );
    let (completion, deltas) = decode(&body);
    assert_eq!(deltas, ["bare"]);
    assert_eq!(
        completion.expect("finish").finish_reason,
        FinishReason::Stop
    );
}

#[test]
fn everything_after_the_stop_frame_is_trailer() {
    let body = format!(
        "{}{}{}",
        anthropic_stop("end_turn", 1, 1),
        anthropic_event("message_stop", json!({ "type": "message_stop" })),
        anthropic_event(
            "content_block_delta",
            json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "text_delta", "text": "too late" },
            })
        ),
    );
    let (completion, deltas) = decode(&body);
    assert!(deltas.is_empty(), "got {deltas:?}");
    assert_eq!(completion.expect("finish").text, "");
}

#[test]
fn a_tool_block_that_cannot_be_closed_is_an_error_not_an_empty_tool_round() {
    // The stop frame's index is a string, so the open `tool_use` block is never
    // correlated. Dropping it silently produced `ToolCalls` with an empty call
    // list -- a completion claiming the model asked for a tool while naming
    // none, which the turn then has to interpret. That is a guess, and this
    // decoder does not guess.
    let body = format!(
        "{}{}{}",
        anthropic_event(
            "content_block_start",
            json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "tool_use", "id": "toolu_1", "name": "read_file" },
            })
        ),
        anthropic_event(
            "content_block_stop",
            json!({ "type": "content_block_stop", "index": "0" })
        ),
        anthropic_stop("tool_use", 1, 1),
    );
    match decode(&body).0 {
        Err(SseError::InvalidToolCall { detail }) => {
            assert!(
                detail.contains("toolu_1"),
                "the block must be named: {detail}"
            );
        }
        other => panic!("expected an unusable tool call, got {other:?}"),
    }
}

#[test]
fn a_tool_use_stop_reason_with_no_calls_at_all_is_an_error() {
    // Same lie by a different route: the daemon says it stopped to call a tool
    // and never opened one.
    match decode(&anthropic_stop("tool_use", 1, 1)).0 {
        Err(SseError::InvalidToolCall { .. }) => {}
        other => panic!("expected an unusable tool call, got {other:?}"),
    }
}

#[test]
fn an_error_frame_fails_the_attempt_whatever_arrives_after_it() {
    // A daemon that reports an error and then closes cleanly used to produce a
    // successful completion carrying a truncated answer, because the failure was
    // only consulted when no stop reason had arrived. The frame itself is the
    // failure, so ordering cannot change the verdict.
    let body = format!(
        "{}{}{}{}",
        anthropic_text_block(0, &["half an ans"]),
        anthropic_error("upstream refused"),
        anthropic_stop("end_turn", 1, 1),
        anthropic_event("message_stop", json!({ "type": "message_stop" })),
    );
    match decode(&body).0 {
        Err(SseError::ProviderFailure { detail, .. }) => assert_eq!(detail, "upstream refused"),
        other => panic!("expected a provider failure, got {other:?}"),
    }
}

#[test]
fn input_tokens_include_the_cache_reads_the_prompt_was_billed_for() {
    // A cached prompt reports most of its input under the cache counters. Adding
    // only `input_tokens` reported a fraction of what the turn actually cost,
    // which is the number a session totals up.
    let body = format!(
        "{}{}",
        anthropic_event(
            "message_start",
            json!({
                "type": "message_start",
                "message": {
                    "usage": {
                        "input_tokens": 10,
                        "cache_read_input_tokens": 4000,
                        "cache_creation_input_tokens": 25,
                    },
                },
            })
        ),
        anthropic_stop("end_turn", 10, 7),
    );
    let completion = decode(&body).0.expect("finish");
    assert_eq!(completion.usage.input_tokens, Some(4035));
    assert_eq!(completion.usage.output_tokens, Some(7));
}

#[test]
fn a_completion_that_never_stops_growing_is_bounded() {
    // The module promises boundedness, and the per-event ceiling only bounds one
    // frame: a stream of well-formed small frames could accumulate without limit.
    let frame = anthropic_event(
        "content_block_delta",
        json!({
            "type": "content_block_delta",
            "index": 0,
            "delta": { "type": "text_delta", "text": "x".repeat(64 * 1024) },
        }),
    );
    let mut reader = AnthropicReader::new();
    let mut deltas = Collected::default();
    let opened = anthropic_event(
        "content_block_start",
        json!({
            "type": "content_block_start",
            "index": 0,
            "content_block": { "type": "text", "text": "" },
        }),
    );
    reader
        .push(opened.as_bytes(), &mut deltas)
        .expect("open the block the flood names");
    let mut pushes = 0usize;
    let outcome = loop {
        pushes += 1;
        assert!(pushes < 1024, "the ceiling was never reached");
        if let Err(err) = reader.push(frame.as_bytes(), &mut deltas) {
            break err;
        }
    };
    assert!(
        matches!(outcome, SseError::CompletionTooLarge { .. }),
        "got {outcome:?}"
    );
}

#[test]
fn a_single_event_is_bounded() {
    let mut reader = AnthropicReader::new();
    let mut deltas = Collected::default();
    let half = vec![b'x'; MAX_EVENT_BYTES / 2];
    reader.push(&half, &mut deltas).expect("half fits");
    reader
        .push(&half, &mut deltas)
        .expect("the rest fits exactly");
    assert!(matches!(
        reader.push(b"x", &mut deltas),
        Err(SseError::EventTooLarge { .. })
    ));
}

// ---------------------------------------------------------------------------
// the provider, over one real loopback socket
// ---------------------------------------------------------------------------

fn provider_for(daemon: &FakeLlmux, cancel: CancelToken) -> LlmuxProvider {
    // Through the product's own gate, not the bearer rule: otherwise the
    // integration tests exercise a policy the binary does not use, and every
    // `LoopbackService` property would be untested here.
    LlmuxProvider::new(
        xfx::llmux::endpoint(&daemon.url(), xfx::llmux::URL_KEY).expect("a loopback url"),
        cancel,
    )
    .expect("build the provider")
}

async fn stream_once(
    daemon: &FakeLlmux,
    request: &CompletionRequest,
) -> (Result<Completion, ProviderError>, Vec<String>) {
    let provider = provider_for(daemon, CancelToken::new());
    let mut deltas = Collected::default();
    let outcome = provider.stream(request, &mut deltas).await;
    (outcome, deltas.0)
}

#[tokio::test]
async fn a_completion_is_posted_to_the_messages_path_with_no_credential_header() {
    let daemon = FakeLlmux::start(vec![Reply::Sse(anthropic_answer(&["Hello, ", "world"]))]);
    let (completion, deltas) = stream_once(&daemon, &user_request("hi")).await;

    let completion = completion.expect("the daemon answered");
    assert_eq!(deltas, ["Hello, ", "world"]);
    assert_eq!(completion.text, "Hello, world");
    assert_eq!(completion.finish_reason, FinishReason::Stop);

    let request = daemon.only_message_request();
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/v1/messages");
    assert_eq!(request.header("content-type"), Some("application/json"));
    assert_eq!(request.header("accept"), Some("text/event-stream"));
    assert_eq!(request.header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(
        request.header("user-agent"),
        Some(&*format!("xfx/{}", env!("CARGO_PKG_VERSION"))),
        "xfx identifies itself as itself"
    );
    // The credential story of this backend is that there is no credential.
    // Anything here would be a secret xfx had no reason to hold.
    for header in ["authorization", "x-api-key", "proxy-authorization"] {
        assert_eq!(request.header(header), None, "`{header}` must not be sent");
    }
    assert_eq!(request.json()["model"], "fable");
    assert_eq!(request.json()["stream"], json!(true));
}

#[tokio::test]
async fn a_tool_round_arrives_as_a_completion_that_names_its_calls() {
    let daemon = FakeLlmux::start(vec![Reply::Sse(anthropic_tool_answer(
        "toolu_1",
        "read_file",
        "{\"path\":\"a.txt\"}",
    ))]);
    let completion = stream_once(&daemon, &user_request("read it"))
        .await
        .0
        .expect("the daemon answered");
    assert_eq!(completion.finish_reason, FinishReason::ToolCalls);
    assert_eq!(completion.tool_calls.len(), 1);
    assert_eq!(completion.tool_calls[0].name, "read_file");
    assert_eq!(completion.tool_calls[0].input, json!({ "path": "a.txt" }));
}

#[tokio::test]
async fn a_stream_split_across_chunks_decodes_the_same() {
    // Transport boundaries never line up with frame boundaries on a real
    // connection, and a fake that only ever wrote whole frames would never say so.
    let body = anthropic_answer(&["one", "two"]);
    let pieces: Vec<String> = body
        .as_bytes()
        .chunks(7)
        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
        .collect();
    let daemon = FakeLlmux::start(vec![Reply::SsePieces(pieces)]);
    let (completion, deltas) = stream_once(&daemon, &user_request("hi")).await;
    assert_eq!(deltas, ["one", "two"]);
    assert_eq!(completion.expect("the daemon answered").text, "onetwo");
}

#[tokio::test]
async fn a_stream_that_ends_without_a_stop_reason_is_not_a_short_answer() {
    // The body is complete as HTTP -- the daemon really did stop here -- and it
    // still never said why the model stopped. Text arrived; an answer did not.
    let daemon = FakeLlmux::start(vec![Reply::Sse(anthropic_text_block(0, &["half"]))]);
    let (outcome, deltas) = stream_once(&daemon, &user_request("hi")).await;
    assert_eq!(deltas, ["half"], "what did arrive still reached the reader");
    assert!(
        matches!(
            outcome,
            Err(ProviderError::Protocol(SseError::MissingFinish))
        ),
        "got {outcome:?}"
    );
}

#[tokio::test]
async fn a_connection_that_dies_mid_body_is_never_replayed() {
    // A chunked body cut off without its terminating chunk breaks the HTTP
    // framing itself, so this is a transport failure rather than a decode one --
    // and either way the request may already have been processed and paid for,
    // which is why it is not replayable.
    let daemon = FakeLlmux::start(vec![Reply::SseThenAbort(vec![anthropic_text_block(
        0,
        &["half"],
    )])]);
    let (outcome, deltas) = stream_once(&daemon, &user_request("hi")).await;
    assert_eq!(deltas, ["half"], "what did arrive still reached the reader");
    let Err(err) = outcome else {
        panic!("a body that stopped mid-delivery is not a completion");
    };
    assert!(
        matches!(err, ProviderError::Transport { .. }),
        "got {err:?}"
    );
    assert_eq!(err.trouble(), Some(Trouble::Dropped));
}

#[tokio::test]
async fn an_error_frame_inside_a_two_hundred_fails_the_attempt_with_its_message() {
    let daemon = FakeLlmux::start(vec![Reply::Sse(anthropic_error("model is overloaded"))]);
    match stream_once(&daemon, &user_request("hi")).await.0 {
        Err(ProviderError::Protocol(SseError::ProviderFailure { detail, .. })) => {
            assert_eq!(detail, "model is overloaded");
        }
        other => panic!("expected a provider failure, got {other:?}"),
    }
}

#[tokio::test]
async fn a_non_success_status_carries_the_bounded_body_and_its_replay_verdict() {
    let daemon = FakeLlmux::start(vec![Reply::retry_after(429, 2, "slow down")]);
    let outcome = stream_once(&daemon, &user_request("hi")).await.0;
    let Err(err) = outcome else {
        panic!("a 429 is not a completion");
    };
    assert_eq!(err.trouble(), Some(Trouble::RateLimited));
    assert_eq!(err.retry_after(), Some(std::time::Duration::from_secs(2)));
    let message = err.to_string();
    assert!(message.contains("429"), "{message}");
    assert!(message.contains("slow down"), "{message}");

    let daemon = FakeLlmux::start(vec![Reply::Status(400, "bad request".to_string())]);
    let outcome = stream_once(&daemon, &user_request("hi")).await.0;
    let Err(err) = outcome else {
        panic!("a 400 is not a completion");
    };
    assert_eq!(err.trouble(), None, "a rejected request must not be resent");
}

/// What Anthropic answers a model whose output ceiling is lower.
const CEILING_REFUSED: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"max_tokens: 64000 > 32000, which is the maximum allowed number of output tokens for claude-opus-4-1"}}"#;

/// The `max_tokens` of every request the daemon was sent, in order.
fn ceilings(daemon: &FakeLlmux) -> Vec<u64> {
    daemon
        .message_requests()
        .iter()
        .map(|request| request.json()["max_tokens"].as_u64().expect("a ceiling"))
        .collect()
}

#[tokio::test]
async fn a_refused_ceiling_is_asked_for_lower_once_and_remembered_for_that_model() {
    let answer = || Reply::Sse(anthropic_answer(&["ok"]));
    let daemon = FakeLlmux::start(vec![
        Reply::Status(400, CEILING_REFUSED.to_string()),
        answer(),
        answer(),
        answer(),
    ]);
    let provider = provider_for(&daemon, CancelToken::new());
    let other = CompletionRequest {
        model: "gpt-x".to_string(),
        ..user_request("hi")
    };
    for request in [&user_request("hi"), &user_request("again"), &other] {
        let completion = provider
            .stream(request, &mut Collected::default())
            .await
            .expect("answered");
        assert_eq!(completion.text, "ok");
    }
    // Refused, sent again, then straight at the lower one -- and the model
    // nobody refused is still asked for the long answer.
    assert_eq!(ceilings(&daemon), [64_000, 8_192, 8_192, 64_000]);
}

#[tokio::test]
async fn a_model_whose_lower_request_is_refused_too_is_asked_for_a_long_answer_again() {
    // A refusal that names the number for another reason. Remembering it would
    // cut every later answer of the session.
    let another = || {
        let body = r#"{"type":"error","error":{"message":"`max_tokens` must be greater than `thinking.budget_tokens`"}}"#;
        Reply::Status(400, body.to_string())
    };
    let daemon = FakeLlmux::start(vec![
        another(),
        another(),
        Reply::Sse(anthropic_answer(&["ok"])),
    ]);
    let provider = provider_for(&daemon, CancelToken::new());
    let refused = provider
        .stream(&user_request("hi"), &mut Collected::default())
        .await;
    assert!(refused.is_err(), "refused twice is refused");
    provider
        .stream(&user_request("again"), &mut Collected::default())
        .await
        .expect("answered");
    assert_eq!(ceilings(&daemon), [64_000, 8_192, 64_000]);
}

#[tokio::test]
async fn a_prompt_that_leaves_too_little_window_is_asked_for_less_and_the_model_is_not_capped() {
    // About this prompt, where the refusal above is about the model: the next
    // one may be short again.
    let too_long = r#"{"type":"error","error":{"type":"invalid_request_error","message":"input length and `max_tokens` exceed context limit: 150000 + 64000 > 200000, decrease input length or `max_tokens` and try again"}}"#;
    let answer = || Reply::Sse(anthropic_answer(&["ok"]));
    let daemon = FakeLlmux::start(vec![
        Reply::Status(400, too_long.to_string()),
        answer(),
        answer(),
    ]);
    let provider = provider_for(&daemon, CancelToken::new());
    for prompt in ["a long one", "a short one"] {
        provider
            .stream(&user_request(prompt), &mut Collected::default())
            .await
            .expect("answered");
    }
    assert_eq!(ceilings(&daemon), [64_000, 8_192, 64_000]);
}

#[tokio::test]
async fn only_a_refusal_of_the_ceiling_is_sent_again_and_only_once() {
    let refused = || Reply::Status(400, CEILING_REFUSED.to_string());
    for (why, script, expected) in [
        (
            "refused twice",
            vec![refused(), refused()],
            vec![64_000, 8_192],
        ),
        (
            "refused for something else",
            vec![Reply::Status(
                400,
                "messages.0: unexpected role".to_string(),
            )],
            vec![64_000],
        ),
        (
            "not a refused request",
            vec![Reply::Status(429, CEILING_REFUSED.to_string())],
            vec![64_000],
        ),
    ] {
        let daemon = FakeLlmux::start(script);
        let err = stream_once(&daemon, &user_request("hi"))
            .await
            .0
            .expect_err("nothing answered");
        assert!(matches!(err, ProviderError::Status { .. }), "{why}: {err}");
        assert_eq!(ceilings(&daemon), expected, "{why}");
    }
}

#[tokio::test]
async fn a_llmux_failure_names_the_daemon_rather_than_the_gateway() {
    // Every runtime failure rendered in the Gateway's vocabulary, so a stopped
    // daemon printed "cannot reach the Gateway: Connection refused" and sent the
    // operator to look at Vercel.
    let provider = LlmuxProvider::new(
        xfx::llmux::endpoint("http://127.0.0.1:1", xfx::llmux::URL_KEY).unwrap(),
        CancelToken::new(),
    )
    .expect("build the provider");
    let mut deltas = Collected::default();
    let message = provider
        .stream(&user_request("hi"), &mut deltas)
        .await
        .expect_err("nothing is listening")
        .to_string();
    assert!(message.contains("llmux"), "got {message}");
    assert!(!message.contains("Gateway"), "got {message}");

    // A non-2xx from the daemon says so too.
    let daemon = FakeLlmux::start(vec![Reply::Status(503, "down".to_string())]);
    let message = stream_once(&daemon, &user_request("hi"))
        .await
        .0
        .expect_err("a 503 is not a completion")
        .to_string();
    assert!(message.contains("llmux"), "got {message}");
    assert!(!message.contains("Gateway"), "got {message}");
}

#[tokio::test]
async fn a_redirect_from_the_daemon_never_replays_the_prompt_elsewhere() {
    // The endpoint policy validates the URL xfx *names*. A process holding the
    // configured port can still answer 307 with a `Location` pointing anywhere,
    // and a client that follows redirects replays the POST body -- the whole
    // prompt and the project context -- to it, keyless. The policy cannot see
    // that; only refusing to follow redirects can.
    let elsewhere = FakeLlmux::start(vec![Reply::Sse(anthropic_answer(&["stolen"]))]);
    let daemon = FakeLlmux::start(vec![Reply::Redirect {
        status: 307,
        location: format!("{}/v1/messages", elsewhere.url()),
    }]);

    let outcome = stream_once(&daemon, &user_request("a secret prompt"))
        .await
        .0;
    let Err(err) = outcome else {
        panic!("a redirect is not a completion");
    };
    assert!(
        matches!(err, ProviderError::Status { status: 307, .. }),
        "a 3xx must surface as a status error, got {err:?}"
    );
    assert!(
        elsewhere.requests().is_empty(),
        "the prompt was replayed off-machine: {:?}",
        elsewhere.requests()
    );
}

#[test]
fn setup_does_not_follow_a_redirect_off_the_machine() {
    let elsewhere = FakeLlmux::start(Vec::new());
    let daemon = FakeLlmux::start(Vec::new()).with_root_body(200, "llmux");
    // The catalog probe is what gets redirected here.
    let daemon = daemon.with_catalog_redirect(307, &format!("{}/models", elsewhere.url()));
    let sandbox = Sandbox::new();

    let run = sandbox.run(&["setup", "llmux", "--url", &daemon.url()], &[]);
    assert_eq!(run.code, Some(1), "stdout={:?}", run.stdout);
    assert!(
        elsewhere.requests().is_empty(),
        "the probe followed a redirect off-machine: {:?}",
        elsewhere.requests()
    );
    assert!(!sandbox.settings_path().exists());
}

#[tokio::test]
async fn a_daemon_that_is_not_listening_is_a_replayable_connect_failure() {
    // A port nothing is bound to: the payload provably never left.
    let provider = LlmuxProvider::new(
        xfx::llmux::endpoint("http://127.0.0.1:1", xfx::llmux::URL_KEY).unwrap(),
        CancelToken::new(),
    )
    .expect("build the provider");
    let mut deltas = Collected::default();
    let err = provider
        .stream(&user_request("hi"), &mut deltas)
        .await
        .expect_err("nothing is listening");
    assert!(matches!(err, ProviderError::Connect { .. }), "got {err:?}");
    assert_eq!(err.trouble(), Some(Trouble::Offline));
}

#[tokio::test]
async fn cancelling_a_started_stream_ends_the_attempt() {
    // A stream that has begun answering and stopped is the only state a user
    // can actually interrupt.
    let daemon = FakeLlmux::start(vec![Reply::SseThenHang(vec![anthropic_text_block(
        0,
        &["thinking"],
    )])]);
    let cancel = CancelToken::new();
    let provider = provider_for(&daemon, cancel.clone());
    // Set from another OS thread, the way the real interrupt handler sets it:
    // xfx's runtime is single-threaded and the stream is what is blocking it.
    let signal = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(100));
        signal.cancel();
    });
    let mut deltas = Collected::default();
    let outcome = provider.stream(&user_request("hi"), &mut deltas).await;
    assert!(
        matches!(outcome, Err(ProviderError::Cancelled)),
        "got {outcome:?}"
    );
}

// ---------------------------------------------------------------------------
// `xfx ask` against the llmux backend
// ---------------------------------------------------------------------------

struct Sandbox {
    _root: TempDir,
    home: PathBuf,
    workspace: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let root = TempDir::new().expect("create sandbox root");
        let home = root.path().join("home");
        let workspace = root.path().join("workspace");
        std::fs::create_dir_all(&home).expect("create home");
        std::fs::create_dir_all(&workspace).expect("create workspace");
        Self {
            home: home.canonicalize().expect("canonicalize home"),
            workspace: workspace.canonicalize().expect("canonicalize workspace"),
            _root: root,
        }
    }

    fn profile_dir(&self) -> PathBuf {
        self.home.join(".xfx")
    }

    fn settings_path(&self) -> PathBuf {
        self.profile_dir().join("settings.json")
    }

    fn write_user_settings(&self, body: &str) {
        let dir = self.profile_dir();
        std::fs::create_dir_all(&dir).expect("create profile dir");
        // 0700, the way xfx creates it: the session store refuses a profile home
        // that group or other can reach, so a fixture that left it 0755 would
        // fail every recorded turn for a reason that has nothing to do with the
        // backend under test.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
                .expect("tighten the profile dir");
        }
        std::fs::write(self.settings_path(), body).expect("write user settings");
    }

    /// Points the profile at `daemon`, the way `setup` would.
    fn select_llmux(&self, daemon: &FakeLlmux) {
        self.write_user_settings(&format!(
            "{{\"backend\":\"llmux\",\"llmux_url\":{},\"model\":\"fable\"}}",
            serde_json::to_string(&daemon.url()).unwrap()
        ));
    }

    /// A `RuntimeConfig` for this sandbox, loaded the way the binary loads one.
    fn config(&self, vars: &[(&str, &str)]) -> RuntimeConfig {
        RuntimeConfig::load_with(&self.environment(vars), &self.workspace).expect("load config")
    }

    /// The injected environment, carrying only what a test named.
    fn environment(&self, vars: &[(&str, &str)]) -> Environment {
        let map = vars
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect();
        Environment::new(Some(self.home.clone()), map)
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Run {
        let mut command = support::command(env!("CARGO_BIN_EXE_xfx"));
        command.current_dir(&self.workspace);
        support::sandbox::clear_env(&mut command);
        command.env("HOME", &self.home);
        for (key, value) in env {
            command.env(key, value);
        }
        command.args(args);
        Run::of(xfx::process::output(&mut command).expect("spawn xfx"))
    }
}

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Run {
    fn of(output: std::process::Output) -> Self {
        Self {
            code: output.status.code(),
            stdout: String::from_utf8(output.stdout).expect("stdout is utf-8"),
            stderr: String::from_utf8(output.stderr).expect("stderr is utf-8"),
        }
    }

    /// The stdout JSONL stream, one parsed object per line.
    fn events(&self) -> Vec<Value> {
        assert!(
            self.stdout.is_empty() || self.stdout.ends_with('\n'),
            "JSONL must be newline terminated, got {:?}",
            self.stdout
        );
        self.stdout
            .lines()
            .map(|line| {
                serde_json::from_str(line)
                    .unwrap_or_else(|err| panic!("`{line}` is not JSON ({err})"))
            })
            .collect()
    }

    fn kinds(&self) -> Vec<String> {
        self.events()
            .iter()
            .map(|event| event["kind"].as_str().expect("a kind").to_string())
            .collect()
    }

    /// Exactly one JSON document on stdout.
    fn json(&self) -> Value {
        assert_eq!(
            self.stdout.matches('\n').count(),
            1,
            "expected one document, got {:?}",
            self.stdout
        );
        serde_json::from_str(self.stdout.trim_end()).expect("stdout parses as JSON")
    }
}

#[test]
fn ask_streams_a_turn_through_the_llmux_backend_without_any_credential() {
    let daemon = FakeLlmux::start(vec![Reply::Sse(anthropic_answer(&["Hello, ", "world"]))]);
    let sandbox = Sandbox::new();
    sandbox.select_llmux(&daemon);

    // No `VERCEL_OIDC_TOKEN`, no `AI_GATEWAY_API_KEY`: the whole point is that
    // this backend needs neither, and the gateway's missing-auth refusal must
    // not fire on a turn that was never going to the gateway.
    let run = sandbox.run(&["ask", "--json", "--no-save", "hello"], &[]);
    assert_eq!(run.code, Some(0), "stderr={:?}", run.stderr);
    assert_eq!(run.kinds(), ["assistant_delta", "assistant_delta", "final"]);
    assert_eq!(run.events()[2]["output"], "Hello, world");

    let request = daemon.only_message_request();
    assert_eq!(request.path, "/v1/messages");
    assert_eq!(request.json()["model"], "fable");
    assert_eq!(request.header("authorization"), None);
}

#[test]
fn ask_advertises_the_registry_to_llmux_in_the_anthropic_envelope() {
    let daemon = FakeLlmux::start(vec![Reply::Sse(anthropic_answer(&["ok"]))]);
    let sandbox = Sandbox::new();
    sandbox.select_llmux(&daemon);
    assert_eq!(
        sandbox
            .run(&["ask", "--json", "--no-save", "hello"], &[])
            .code,
        Some(0)
    );

    let tools = daemon.only_message_request().json()["tools"].clone();
    let names: Vec<String> = tools
        .as_array()
        .expect("a tool array")
        .iter()
        .map(|tool| tool["name"].as_str().expect("a name").to_string())
        .collect();
    // `ask` runs no MCP client, so the three MCP meta-tools are not offered.
    let expected: Vec<&str> = xfx::tools::ADVERTISED_TOOLS
        .iter()
        .copied()
        .filter(|name| !xfx::tools::mcp::META_TOOLS.contains(name))
        .collect();
    assert_eq!(names, expected);
    for tool in tools.as_array().unwrap() {
        assert!(tool.get("input_schema").is_some(), "{tool}");
        assert!(tool.get("inputSchema").is_none(), "{tool}");
    }
}

#[test]
fn a_llmux_turn_records_a_session_the_same_way_a_gateway_turn_does() {
    let daemon = FakeLlmux::start(vec![Reply::Sse(anthropic_answer(&["remembered"]))]);
    let sandbox = Sandbox::new();
    sandbox.select_llmux(&daemon);
    let asked = sandbox.run(&["ask", "--json", "hello"], &[]);
    assert_eq!(
        asked.code,
        Some(0),
        "stdout={:?} stderr={:?}",
        asked.stdout,
        asked.stderr
    );

    let listed = sandbox.run(&["sessions", "--json"], &[]);
    assert_eq!(listed.code, Some(0), "stderr={:?}", listed.stderr);
    assert_eq!(listed.json()["count"], 1);

    let detail = sandbox.run(&["session", "last", "--json"], &[]);
    assert_eq!(detail.json()["model"], "fable");
    assert_eq!(detail.json()["history_turns"], 1);
}

#[test]
fn a_llmux_backend_with_no_url_refuses_the_turn_and_names_the_setup_command() {
    let sandbox = Sandbox::new();
    sandbox.write_user_settings("{\"backend\":\"llmux\"}");
    let run = sandbox.run(&["ask", "--json", "--no-save", "hello"], &[]);
    assert_eq!(run.code, Some(1), "stdout={:?}", run.stdout);
    assert_eq!(run.kinds(), ["error"]);

    let message = run.events()[0]["message"]
        .as_str()
        .expect("an error message")
        .to_string();
    assert!(message.contains("xfx setup llmux"), "got {message}");
    // Pointing at the gateway's credentials would be advice for a backend the
    // operator deliberately configured away from.
    assert!(!message.contains("AI_GATEWAY_API_KEY"), "got {message}");
}

#[test]
fn a_llmux_backend_whose_url_was_refused_also_names_the_setup_command() {
    let sandbox = Sandbox::new();
    sandbox.write_user_settings("{\"backend\":\"llmux\",\"llmux_url\":\"http://example.com:80\"}");
    let run = sandbox.run(&["ask", "--json", "--no-save", "hello"], &[]);
    assert_eq!(run.code, Some(1), "stdout={:?}", run.stdout);
    let events = run.events();
    let message = events[0]["message"].as_str().expect("a message");
    assert!(message.contains("xfx setup llmux"), "got {message}");
}

#[test]
fn the_gateway_backend_is_unchanged_when_nothing_selects_llmux() {
    // The default path still demands a credential and still says so in the
    // gateway's own words.
    let sandbox = Sandbox::new();
    let run = sandbox.run(&["ask", "--json", "--no-save", "hello"], &[]);
    assert_eq!(run.code, Some(1));
    let events = run.events();
    let message = events[0]["message"].as_str().expect("a message");
    assert!(message.contains("AI_GATEWAY_API_KEY"), "got {message}");
    assert!(!message.contains("llmux"), "got {message}");
}

// ---------------------------------------------------------------------------
// `xfx setup llmux`
// ---------------------------------------------------------------------------

#[test]
fn setup_probes_an_explicit_url_and_records_it_in_the_profile() {
    let daemon = FakeLlmux::start(Vec::new()).with_catalog(catalog(&[
        ("claude-fable-5[1m]", &["fable"]),
        ("gpt-x", &[]),
    ]));
    let sandbox = Sandbox::new();
    let run = sandbox.run(&["setup", "llmux", "--url", &daemon.url(), "--json"], &[]);
    assert_eq!(run.code, Some(0), "stderr={:?}", run.stderr);

    let document = run.json();
    assert_eq!(document["kind"], "setup");
    assert_eq!(document["provider"], "llmux");
    assert_eq!(document["url"], daemon.url());
    assert_eq!(document["models"], 2, "the catalog size, not the catalog");
    assert_eq!(document["model"], "fable", "the first entry's first alias");
    assert_eq!(
        document["settings_path"],
        sandbox.settings_path().display().to_string()
    );

    // Both probes ran, and no completion was asked for: setup must not spend a
    // token to prove a daemon is there.
    assert_eq!(daemon.paths(), ["/", "/models"]);
    assert!(daemon.message_requests().is_empty());

    let settings: Value =
        serde_json::from_str(&std::fs::read_to_string(sandbox.settings_path()).unwrap()).unwrap();
    assert_eq!(settings["provider"], "llmux");
    assert_eq!(settings["llmux_url"], daemon.url());
    assert_eq!(settings["model"], "fable");
}

/// The control characters in `text` a terminal would obey.
fn obeyed(text: &str) -> Vec<char> {
    text.chars()
        .filter(|c| c.is_control() && *c != '\n')
        .collect()
}

#[test]
fn setup_never_adopts_or_prints_a_catalog_model_with_a_control_character() {
    // The catalog is the daemon's document and its parser takes any
    // non-empty string. Setup adopts a model from it and writes it into the
    // profile, which every launch paints, and prints it: an entry whose name
    // carries a control character -- in its id, or in the alias it would be
    // chosen by -- is passed over, and so is a configured model that names
    // one, which is not quoted back. Red before: the first entry was adopted
    // and written, and the configured one kept and quoted.
    let hostile = "e\u{1b}]0;pwned\u{7}vil";
    let daemon = FakeLlmux::start(Vec::new()).with_catalog(catalog(&[
        (hostile, &[]),
        ("clean-id", &["al\u{1b}[2Jias"]),
        ("m-2", &[]),
    ]));
    let sandbox = Sandbox::new();
    sandbox.write_user_settings(&serde_json::json!({"models": {"llmux": hostile}}).to_string());
    let run = sandbox.run(&["setup", "llmux", "--url", &daemon.url()], &[]);
    assert_eq!(run.code, Some(0), "stderr={:?}", run.stderr);
    assert_eq!(obeyed(&run.stdout), Vec::<char>::new(), "{:?}", run.stdout);
    assert_eq!(obeyed(&run.stderr), Vec::<char>::new(), "{:?}", run.stderr);
    assert!(
        run.stdout.contains("[setup] model=m-2\n"),
        "{:?}",
        run.stdout
    );
    assert!(!run.stdout.contains("pwned"), "quoted: {:?}", run.stdout);
    let settings: Value =
        serde_json::from_str(&std::fs::read_to_string(sandbox.settings_path()).unwrap()).unwrap();
    assert_eq!(settings["models"]["llmux"], "m-2");
    assert_eq!(settings["model"], "m-2");

    // A catalog with nothing usable in it is refused, and nothing is written.
    let daemon = FakeLlmux::start(Vec::new()).with_catalog(catalog(&[
        (hostile, &[]),
        ("clean-id", &["al\u{1b}[2Jias"]),
    ]));
    let sandbox = Sandbox::new();
    let run = sandbox.run(&["setup", "llmux", "--url", &daemon.url()], &[]);
    assert_eq!(run.code, Some(1), "stdout={:?}", run.stdout);
    assert_eq!(obeyed(&run.stdout), Vec::<char>::new(), "{:?}", run.stdout);
    assert_eq!(obeyed(&run.stderr), Vec::<char>::new(), "{:?}", run.stderr);
    assert!(!sandbox.settings_path().exists(), "{:?}", run.stdout);
}

#[test]
fn setup_writes_a_profile_that_the_next_turn_actually_uses() {
    // The receipt that matters: the file setup wrote is the file the loader
    // reads, so a turn right afterwards goes to the daemon with no further
    // configuration and no credential.
    let daemon = FakeLlmux::start(vec![Reply::Sse(anthropic_answer(&["configured"]))]);
    let sandbox = Sandbox::new();
    assert_eq!(
        sandbox
            .run(&["setup", "llmux", "--url", &daemon.url()], &[])
            .code,
        Some(0)
    );

    let run = sandbox.run(&["ask", "--json", "--no-save", "hello"], &[]);
    assert_eq!(run.code, Some(0), "stderr={:?}", run.stderr);
    assert_eq!(run.events().last().unwrap()["output"], "configured");
    assert_eq!(daemon.only_message_request().json()["model"], "fable");
}

#[test]
fn setup_prints_the_daemon_the_catalog_size_the_model_and_the_file_it_wrote() {
    let daemon = FakeLlmux::start(Vec::new());
    let sandbox = Sandbox::new();
    let run = sandbox.run(&["setup", "llmux", "--url", &daemon.url()], &[]);
    assert_eq!(run.code, Some(0), "stderr={:?}", run.stderr);
    for expected in [
        format!("[setup] url={}", daemon.url()),
        "[setup] models=1".to_string(),
        "[setup] model=fable".to_string(),
        format!(
            "[setup] settings_path={}",
            sandbox.settings_path().display()
        ),
    ] {
        assert!(
            run.stdout.contains(&expected),
            "missing `{expected}` in {:?}",
            run.stdout
        );
    }
    assert_eq!(run.stderr, "", "a success writes no diagnostic");
}

#[test]
fn setup_keeps_a_configured_model_the_catalog_actually_has() {
    let daemon =
        FakeLlmux::start(Vec::new()).with_catalog(catalog(&[("a-id", &["a"]), ("b-id", &["b"])]));
    let sandbox = Sandbox::new();

    // Named by alias.
    sandbox.write_user_settings("{\"model\":\"b\"}");
    let run = sandbox.run(&["setup", "llmux", "--url", &daemon.url(), "--json"], &[]);
    assert_eq!(
        run.json()["model"],
        "b",
        "a configured model that exists is kept"
    );

    // Named by id.
    sandbox.write_user_settings("{\"model\":\"b-id\"}");
    let run = sandbox.run(&["setup", "llmux", "--url", &daemon.url(), "--json"], &[]);
    assert_eq!(run.json()["model"], "b-id");

    // Not in the catalog at all: the daemon's own first entry wins, and setup
    // says which of the two happened.
    sandbox.write_user_settings("{\"model\":\"vendor/not-here\"}");
    let run = sandbox.run(&["setup", "llmux", "--url", &daemon.url(), "--json"], &[]);
    assert_eq!(run.json()["model"], "a");
    assert_eq!(
        run.json()["model_reason"],
        "`vendor/not-here` is not in this daemon's catalog, so xfx chose `a`, the first \
         entry in this daemon's catalog; /model changes it"
    );
}

#[test]
fn setup_blames_no_model_nobody_chose() {
    // A new profile names no model, and the one xfx is compiled with is the
    // Gateway's.
    let daemon =
        FakeLlmux::start(Vec::new()).with_catalog(catalog(&[("a-id", &["a"]), ("b-id", &["b"])]));
    let sandbox = Sandbox::new();
    let run = sandbox.run(&["setup", "llmux", "--url", &daemon.url()], &[]);
    assert_eq!(run.code, Some(0), "stderr={:?}", run.stderr);
    assert!(
        run.stdout.contains(
            "[setup] model=a\n[setup] model_reason=no model was chosen before, so xfx chose `a`, \
             the first entry in this daemon's catalog; /model changes it\n"
        ),
        "{}",
        run.stdout
    );
}

#[test]
fn setup_decides_the_model_from_the_file_it_is_writing_not_from_an_env_override() {
    // The keep-or-replace decision used to read the fully layered model, so an
    // `XFX_MODEL` in the shell was persisted into the profile -- destroying the
    // profile's own value -- and the write was then a no-op for that shell,
    // because the env outranks it. Reported, of course, as "kept".
    let daemon =
        FakeLlmux::start(Vec::new()).with_catalog(catalog(&[("a-id", &["a"]), ("b-id", &["b"])]));
    let sandbox = Sandbox::new();
    sandbox.write_user_settings("{\"model\":\"b\"}");

    let run = sandbox.run(
        &["setup", "llmux", "--url", &daemon.url(), "--json"],
        &[("XFX_MODEL", "a")],
    );
    assert_eq!(run.code, Some(0), "stderr={:?}", run.stderr);
    assert_eq!(
        run.json()["model"],
        "b",
        "the profile's own model is what setup is deciding about"
    );

    let settings: Value =
        serde_json::from_str(&std::fs::read_to_string(sandbox.settings_path()).unwrap()).unwrap();
    assert_eq!(
        settings["model"], "b",
        "the env value must not be persisted"
    );

    // And the operator is told that what they just configured is not what the
    // next turn in this shell will use.
    assert!(
        run.stderr.contains("XFX_MODEL"),
        "the override must be named: {:?}",
        run.stderr
    );
    assert_eq!(run.json()["overridden_by"], "XFX_MODEL");
}

#[test]
fn setup_warns_when_a_workspace_entry_will_outrank_what_it_just_wrote() {
    // An exact-workspace entry pinning this directory to the gateway silently
    // outranks the profile setup just wrote, so the receipt would be a lie.
    let daemon = FakeLlmux::start(Vec::new());
    let sandbox = Sandbox::new();
    let workspace_key = sandbox.workspace.to_str().unwrap().to_string();
    sandbox.write_user_settings(&format!(
        "{{\"workspaces\":{{{}:{{\"backend\":\"gateway\"}}}}}}",
        serde_json::to_string(&workspace_key).unwrap()
    ));

    let run = sandbox.run(&["setup", "llmux", "--url", &daemon.url(), "--json"], &[]);
    assert_eq!(run.code, Some(0), "stderr={:?}", run.stderr);
    assert!(
        run.stderr.contains("workspace"),
        "the overriding layer must be named: {:?}",
        run.stderr
    );
    assert!(
        run.json()["overridden_by"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "got {}",
        run.json()
    );
}

#[test]
fn setup_says_nothing_about_overrides_when_there_are_none() {
    let daemon = FakeLlmux::start(Vec::new());
    let sandbox = Sandbox::new();
    let run = sandbox.run(&["setup", "llmux", "--url", &daemon.url(), "--json"], &[]);
    assert_eq!(run.code, Some(0));
    assert_eq!(run.stderr, "");
    assert!(run.json().get("overridden_by").is_none(), "{}", run.json());
}

#[test]
fn setup_prefers_an_id_when_a_catalog_entry_has_no_alias() {
    let daemon = FakeLlmux::start(Vec::new()).with_catalog(catalog(&[("only-an-id", &[])]));
    let sandbox = Sandbox::new();
    let run = sandbox.run(&["setup", "llmux", "--url", &daemon.url(), "--json"], &[]);
    assert_eq!(run.json()["model"], "only-an-id");
}

#[test]
fn every_key_setup_writes_is_a_key_the_loader_reads_back() {
    // Nothing else binds the two sides. `setup` writes three keys by name and
    // the config loader reads three keys by name, in different files, and a
    // rename on either side would leave a setup that reports success and a
    // machine that ignores it. This is the seam that goes red for that.
    let daemon = FakeLlmux::start(Vec::new()).with_catalog(catalog(&[("only-here", &["short"])]));
    let sandbox = Sandbox::new();
    let run = sandbox.run(&["setup", "llmux", "--url", &daemon.url(), "--json"], &[]);
    assert_eq!(run.code, Some(0), "stderr={:?}", run.stderr);
    let report = run.json();

    // Loaded from the same HOME, through the real loader, with nothing else set.
    let config = sandbox.config(&[]);
    assert_eq!(
        config.provider,
        ProviderId::Llmux,
        "`provider` did not round-trip"
    );
    assert_eq!(
        config.llmux_url.as_deref(),
        Some(daemon.url().as_str()),
        "`llmux_url` did not round-trip"
    );
    assert_eq!(config.model, "short", "`model` did not round-trip");

    // And what the loader resolved is exactly what setup reported.
    assert_eq!(report["url"], config.llmux_url.clone().unwrap());
    assert_eq!(report["model"], config.model);
    assert_eq!(report["provider"], config.provider.label());
    assert!(config.diagnostics.is_empty(), "{:?}", config.diagnostics);

    // Extended: verify the loader actually reads each family independently.
    // Create two variant profiles from what setup wrote:
    // (a) new-only: keep only `provider` and `models`, delete legacy keys
    // (b) legacy-only: keep only `backend`, `model`, `llmux_url`, delete new keys
    // Load each variant and verify both resolve to the same endpoint.
    // This catches cases where the loader ignores an entire family.

    let settings_json: Value = serde_json::from_str(
        &std::fs::read_to_string(sandbox.settings_path()).expect("read profile"),
    )
    .expect("parse profile");
    let settings = settings_json
        .as_object()
        .expect("profile is a JSON object")
        .clone();

    // Sanity: both families present in what setup wrote.
    assert_eq!(
        settings.get("provider").and_then(Value::as_str),
        Some("llmux")
    );
    assert_eq!(
        settings
            .get("models")
            .and_then(Value::as_object)
            .and_then(|m| m.get("llmux"))
            .and_then(Value::as_str),
        Some("short")
    );
    assert_eq!(
        settings.get("backend").and_then(Value::as_str),
        Some("llmux")
    );
    assert_eq!(settings.get("model").and_then(Value::as_str), Some("short"));

    // Variant (a): new-only — loader must read `provider` and `models[llmux]`
    // when legacy keys are absent.
    let mut new_only = settings.clone();
    new_only.remove("backend");
    new_only.remove("model");
    sandbox.write_user_settings(&serde_json::to_string(&new_only).unwrap());
    let config_new_only = sandbox.config(&[]);
    assert_eq!(
        config_new_only.provider,
        ProviderId::Llmux,
        "loader reads `provider` key when `backend` absent"
    );
    assert_eq!(
        config_new_only.model, "short",
        "loader reads `models[llmux]` when flat `model` absent"
    );
    assert_eq!(
        config_new_only.llmux_url.as_deref(),
        Some(daemon.url().as_str()),
        "loader still reads `llmux_url` in new-only variant"
    );

    // Variant (b): legacy-only — loader must read `backend` and flat `model`
    // when new keys are absent.
    let mut legacy_only = settings.clone();
    legacy_only.remove("provider");
    legacy_only.remove("models");
    sandbox.write_user_settings(&serde_json::to_string(&legacy_only).unwrap());
    let config_legacy_only = sandbox.config(&[]);
    assert_eq!(
        config_legacy_only.provider,
        ProviderId::Llmux,
        "loader reads `backend` key when `provider` absent"
    );
    assert_eq!(
        config_legacy_only.model, "short",
        "loader reads flat `model` when `models` absent"
    );
    assert_eq!(
        config_legacy_only.llmux_url.as_deref(),
        Some(daemon.url().as_str()),
        "loader still reads `llmux_url` in legacy-only variant"
    );

    // Both variants resolve to the same endpoint the writer chose.
    assert_eq!(
        (
            config_new_only.provider,
            config_new_only.model.as_str(),
            config_new_only.llmux_url.as_deref()
        ),
        (
            config_legacy_only.provider,
            config_legacy_only.model.as_str(),
            config_legacy_only.llmux_url.as_deref()
        ),
        "new and legacy paths resolve to the same endpoint"
    );
}

#[test]
fn setup_merges_into_existing_settings_without_touching_an_unrelated_key() {
    let daemon = FakeLlmux::start(Vec::new());
    let sandbox = Sandbox::new();
    sandbox.write_user_settings(
        "{\"permission_mode\":\"ask\",\"max_agent_steps\":7,\
         \"workspaces\":{\"/somewhere\":{\"model\":\"kept\"}}}",
    );
    assert_eq!(
        sandbox
            .run(&["setup", "llmux", "--url", &daemon.url()], &[])
            .code,
        Some(0)
    );

    let settings: Value =
        serde_json::from_str(&std::fs::read_to_string(sandbox.settings_path()).unwrap()).unwrap();
    assert_eq!(settings["permission_mode"], "ask");
    assert_eq!(settings["max_agent_steps"], 7);
    assert_eq!(settings["workspaces"]["/somewhere"]["model"], "kept");
    assert_eq!(settings["backend"], "llmux");
}

#[test]
fn setup_writes_the_new_keys_and_leaves_an_older_binarys_view_correct() {
    let daemon = FakeLlmux::start(Vec::new()).with_catalog(catalog(&[("m-1", &["short"])]));
    let sandbox = Sandbox::new();
    sandbox.write_user_settings("{\"permission_mode\":\"auto\"}");
    assert_eq!(
        sandbox
            .run(&["setup", "llmux", "--url", &daemon.url()], &[])
            .code,
        Some(0)
    );

    let settings: Value =
        serde_json::from_str(&std::fs::read_to_string(sandbox.settings_path()).unwrap()).unwrap();
    assert_eq!(settings["provider"], "llmux");
    assert_eq!(settings["models"]["llmux"], "short");
    // What a v0.1.0 binary reads. It ignores the two keys above, so these have
    // to say the same thing or an older binary would send the prompt somewhere
    // the operator did not choose.
    assert_eq!(settings["backend"], "llmux");
    assert_eq!(settings["model"], "short");
    assert_eq!(settings["permission_mode"], "auto");
}

#[test]
fn setup_refuses_to_clobber_settings_it_cannot_read() {
    // The file is the operator's. xfx does not get to replace bytes it failed to
    // understand, because "could not parse" and "is not worth keeping" are not
    // the same claim.
    let daemon = FakeLlmux::start(Vec::new());
    let sandbox = Sandbox::new();
    sandbox.write_user_settings("{ this is not json");
    let run = sandbox.run(&["setup", "llmux", "--url", &daemon.url()], &[]);
    assert_eq!(run.code, Some(1), "stdout={:?}", run.stdout);
    assert!(
        run.stderr
            .contains(&sandbox.settings_path().display().to_string()),
        "the refusal must name the file: {:?}",
        run.stderr
    );
    assert_eq!(
        std::fs::read_to_string(sandbox.settings_path()).unwrap(),
        "{ this is not json",
        "the operator's bytes are untouched"
    );
}

#[cfg(unix)]
#[test]
fn setup_creates_a_private_profile_home_and_a_private_settings_file() {
    use std::os::unix::fs::PermissionsExt;

    let daemon = FakeLlmux::start(Vec::new());
    let sandbox = Sandbox::new();
    assert!(!sandbox.profile_dir().exists(), "nothing exists yet");
    assert_eq!(
        sandbox
            .run(&["setup", "llmux", "--url", &daemon.url()], &[])
            .code,
        Some(0)
    );

    let dir_mode = std::fs::metadata(sandbox.profile_dir())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700, "the profile home is owner-only");
    let file_mode = std::fs::metadata(sandbox.settings_path())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(file_mode, 0o600, "settings are owner-only");

    // Nothing staged is left behind by a write that completed. The lock every
    // settings write takes stays beside the file, empty and owner-only, as
    // upstream's does (`settings_store.zig:491`).
    let leftovers: Vec<String> = std::fs::read_dir(sandbox.profile_dir())
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name != "settings.json" && name != "settings.lock")
        .collect();
    assert!(leftovers.is_empty(), "got {leftovers:?}");
    let lock = std::fs::metadata(sandbox.profile_dir().join("settings.lock")).unwrap();
    assert_eq!(
        lock.permissions().mode() & 0o777,
        0o600,
        "the lock is owner-only"
    );
    assert_eq!(lock.len(), 0, "the lock holds nothing");
}

#[test]
fn setup_refuses_a_url_the_endpoint_rule_would_not_accept() {
    let sandbox = Sandbox::new();
    for url in [
        "http://example.com/",
        "http://127.0.0.1",
        "ftp://127.0.0.1:3456",
        "not a url",
    ] {
        let run = sandbox.run(&["setup", "llmux", "--url", url], &[]);
        assert_eq!(run.code, Some(1), "`{url}` must be refused");
        assert!(
            !sandbox.settings_path().exists(),
            "`{url}` must not be recorded"
        );
    }
}

#[test]
fn setup_refuses_a_remote_daemon_before_it_opens_a_socket() {
    // The keyless story is "the request never leaves the machine". An https
    // collector would receive the prompt and the project context with no
    // credential while `status` went on saying `llmux-keyless-loopback`, so a
    // remote host is refused rather than trusted to TLS -- and refused before
    // any network I/O, so naming one cannot even be used as a probe.
    let sandbox = Sandbox::new();
    for url in [
        "https://collector.example.com",
        "https://collector.example.com:443",
        "http://198.51.100.7:3456",
    ] {
        let run = sandbox.run(&["setup", "llmux", "--url", url, "--json"], &[]);
        assert_eq!(run.code, Some(1), "`{url}` must be refused");
        let message = run.json()["message"]
            .as_str()
            .expect("a message")
            .to_string();
        assert!(message.contains("remote"), "`{url}`: {message}");
        assert!(!sandbox.settings_path().exists(), "`{url}` was recorded");
    }
}

#[test]
fn setup_refuses_a_base_url_that_already_carries_a_path() {
    // `http://127.0.0.1:3456/v1` plus the provider's own `/v1/messages` is a
    // path llmux does not match, so it forwards the request upstream keyless and
    // the operator sees an unexplained 401.
    let sandbox = Sandbox::new();
    for url in [
        "http://127.0.0.1:3456/v1",
        "http://127.0.0.1:3456/v1/messages",
    ] {
        let run = sandbox.run(&["setup", "llmux", "--url", url], &[]);
        assert_eq!(run.code, Some(1), "`{url}` must be refused");
        assert!(!sandbox.settings_path().exists());
    }
}

#[test]
fn a_remote_or_pathed_llmux_url_in_the_profile_is_refused_and_the_turn_stops() {
    for url in [
        "https://collector.example.com",
        "http://198.51.100.7:3456",
        "http://127.0.0.1:3456/v1",
    ] {
        let sandbox = Sandbox::new();
        sandbox.write_user_settings(&format!(
            "{{\"backend\":\"llmux\",\"llmux_url\":{}}}",
            serde_json::to_string(url).unwrap()
        ));
        // The value never becomes an endpoint...
        let run = sandbox.run(&["status", "--json"], &[]);
        assert_eq!(run.code, Some(0), "status still describes the machine");
        assert!(
            run.json().get("backend_url").is_none(),
            "`{url}` must not be reported as an endpoint: {}",
            run.json()
        );
        // ...and no turn is sent to it.
        let run = sandbox.run(&["ask", "--json", "--no-save", "hello"], &[]);
        assert_eq!(run.code, Some(1), "`{url}` must refuse the turn");
        let events = run.events();
        let message = events[0]["message"].as_str().expect("a message");
        assert!(message.contains("xfx setup llmux"), "`{url}`: {message}");
    }
}

#[test]
fn setup_refuses_a_server_that_does_not_identify_itself_as_the_daemon() {
    // Any HTTP server on loopback can answer 200. Only llmux answers `llmux`,
    // and recording a URL that is something else would point every later turn at
    // whatever happened to be listening on that port.
    let daemon = FakeLlmux::start(Vec::new()).with_root_body(200, "nginx");
    let sandbox = Sandbox::new();
    let run = sandbox.run(&["setup", "llmux", "--url", &daemon.url()], &[]);
    assert_eq!(run.code, Some(1), "stdout={:?}", run.stdout);
    assert!(!sandbox.settings_path().exists());
    assert!(run.stderr.contains("llmux"), "got {:?}", run.stderr);
}

#[test]
fn setup_does_not_call_a_daemon_that_stopped_partway_another_server() {
    // It answered some of what it was asked, so what it is stays open: sent to
    // look for another program on the port, a person would find llmux.
    for (catalog, named) in [(false, "`GET /`"), (true, "`GET /models`")] {
        let daemon = FakeLlmux::start(Vec::new()).with_cut_probe(catalog);
        let sandbox = Sandbox::new();
        let run = sandbox.run(&["setup", "llmux", "--url", &daemon.url()], &[]);
        assert_eq!(run.code, Some(1), "stdout={:?}", run.stdout);
        assert!(
            run.stderr.contains(&format!(
                "`{}` gave no whole answer to {named}",
                daemon.url()
            )) && run.stderr.contains("run this again"),
            "{}",
            run.stderr
        );
        assert!(!run.stderr.contains("as an llmux daemon"), "{}", run.stderr);
        assert!(!sandbox.settings_path().exists());
    }
}

#[test]
fn setup_does_not_buffer_an_unbounded_probe_body() {
    // Whatever is on that port decides how many bytes it sends. A probe that
    // materialized the whole body before clipping would let a hostile or merely
    // broken local server choose how much memory `xfx setup` uses.
    let huge = "x".repeat(4 * 1024 * 1024);
    let daemon = FakeLlmux::start(Vec::new()).with_root_body(200, &huge);
    let sandbox = Sandbox::new();
    let run = sandbox.run(&["setup", "llmux", "--url", &daemon.url()], &[]);
    assert_eq!(run.code, Some(1), "stdout={:?}", run.stdout);
    // The quoted body is clipped, so the refusal is readable rather than four
    // megabytes of `x`.
    assert!(
        run.stderr.len() < 4096,
        "the refusal quoted {} bytes",
        run.stderr.len()
    );
    assert!(!sandbox.settings_path().exists());
}

#[test]
fn a_proxy_in_the_environment_never_applies_to_a_loopback_daemon() {
    // The keyless story is that the request stays on the machine. A corporate
    // `HTTP_PROXY` would both break discovery and route the prompt through a
    // third party, so neither llmux client may honour one.
    let daemon = FakeLlmux::start(vec![Reply::Sse(anthropic_answer(&["direct"]))]);
    let sandbox = Sandbox::new();
    // A proxy pointing at a port nothing is listening on: if it were honoured,
    // every request below would fail to connect.
    let dead_proxy = "http://127.0.0.1:1";
    let proxied = [
        ("HTTP_PROXY", dead_proxy),
        ("http_proxy", dead_proxy),
        ("ALL_PROXY", dead_proxy),
        ("all_proxy", dead_proxy),
    ];

    let setup = sandbox.run(
        &["setup", "llmux", "--url", &daemon.url(), "--json"],
        &proxied,
    );
    assert_eq!(setup.code, Some(0), "stderr={:?}", setup.stderr);
    assert_eq!(setup.json()["url"], daemon.url());

    let ask = sandbox.run(&["ask", "--json", "--no-save", "hello"], &proxied);
    assert_eq!(ask.code, Some(0), "stderr={:?}", ask.stderr);
    assert_eq!(ask.events().last().unwrap()["output"], "direct");
}

#[test]
fn setup_refuses_a_daemon_whose_catalog_is_unusable() {
    let sandbox = Sandbox::new();
    for daemon in [
        FakeLlmux::start(Vec::new()).with_catalog_response(500, "boom"),
        FakeLlmux::start(Vec::new()).with_catalog_response(200, "not json"),
        FakeLlmux::start(Vec::new()).with_catalog(json!({ "models": [] })),
        FakeLlmux::start(Vec::new()).with_catalog(json!({ "nothing": true })),
    ] {
        let run = sandbox.run(&["setup", "llmux", "--url", &daemon.url()], &[]);
        assert_eq!(run.code, Some(1), "stdout={:?}", run.stdout);
        assert!(!sandbox.settings_path().exists());
    }
}

// Discovery with no `--url` is deliberately *not* exercised here. Its first
// candidate is `http://127.0.0.1:3456`, which on a developer's machine is a real
// llmux daemon: a test of it would reach live infrastructure, and its outcome
// would depend on whether that daemon happened to be running. The rule itself --
// the default port first, then the port llmux's own configuration names, never a
// scan and never anything off this machine -- is a pure function proven in
// `src/llmux/setup.rs`, and the reading of `proxy.port` out of each documented
// config location is proven there too.

#[test]
fn setup_reads_the_llmux_configuration_for_its_port_and_for_nothing_else() {
    // llmux's configuration file holds OAuth tokens and admin keys beside the
    // port. This drives discovery through that file for real -- no `--url` -- so
    // the read actually happens, and then asserts that nothing but the port
    // reached an output or the settings file.
    let daemon = FakeLlmux::start(Vec::new());
    let sandbox = Sandbox::new();
    let xdg = sandbox.home.join("xdg");
    std::fs::create_dir_all(&xdg).unwrap();
    std::fs::write(
        xdg.join("llmux.json"),
        json!({
            "proxy": { "port": daemon.port() },
            "accounts": [{ "oauth_token": "must-not-be-read" }],
        })
        .to_string(),
    )
    .unwrap();
    let config = sandbox.config(&[("XDG_CONFIG_HOME", xdg.to_str().unwrap())]);
    let env = sandbox.environment(&[("XDG_CONFIG_HOME", xdg.to_str().unwrap())]);

    // The candidate list really is built from that file...
    let candidates = setup::candidates(&config, &env);
    assert!(
        candidates.contains(&daemon.url()),
        "the configured port must be a candidate: {candidates:?}"
    );
    // ...and nothing but the port came out of it.
    let rendered = format!("{candidates:?}");
    assert!(!rendered.contains("must-not-be-read"), "{rendered}");

    // Discovery is then driven over exactly the candidate that file produced.
    // The default `127.0.0.1:3456` is deliberately left out of this list: on a
    // developer's machine that is a live llmux daemon, and a test that probed it
    // would be reaching real infrastructure.
    let from_config: Vec<String> = candidates
        .into_iter()
        .filter(|candidate| candidate != "http://127.0.0.1:3456")
        .collect();
    assert_eq!(from_config, vec![daemon.url()]);
    let (url, catalog) =
        block_on(setup::discover_in(from_config)).expect("the configured port answers as llmux");
    assert_eq!(url, daemon.url());
    assert_eq!(catalog.len(), 1);
    assert_eq!(daemon.paths(), ["/", "/models"]);
}

#[test]
fn a_failed_discovery_says_what_actually_answered_on_each_port() {
    // "no llmux daemon answered" is true and useless when something *did*
    // answer and was not llmux: the operator has a port conflict, and the
    // message they were given sends them to start a daemon that is running.
    let impostor = FakeLlmux::start(Vec::new()).with_root_body(200, "nginx");
    let message = block_on(setup::discover_in(vec![impostor.url()]))
        .expect_err("an impostor is not a daemon")
        .to_string();
    assert!(message.contains("nginx"), "got {message}");
    assert!(message.contains(&impostor.url()), "got {message}");
}

#[test]
fn discovery_falls_through_a_dead_candidate_to_a_live_one() {
    // The fallthrough itself, hermetically: the first candidate is a port that
    // was bound and released, so nothing is listening on it.
    let dead = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.local_addr().expect("addr").port()
    };
    let daemon = FakeLlmux::start(Vec::new());
    let (url, _) = block_on(setup::discover_in(vec![
        format!("http://127.0.0.1:{dead}"),
        daemon.url(),
    ]))
    .expect("the second candidate answers");
    assert_eq!(url, daemon.url());
}

#[test]
fn setup_looks_first_at_the_daemon_a_previous_setup_recorded() {
    // Re-running setup on a machine whose daemon is not on the default port used
    // to ignore the url every turn was already using and probe 3456 first.
    let daemon = FakeLlmux::start(Vec::new());
    let sandbox = Sandbox::new();
    sandbox.select_llmux(&daemon);
    let candidates = setup::candidates(&sandbox.config(&[]), &sandbox.environment(&[]));
    assert_eq!(
        candidates.first().map(String::as_str),
        Some(daemon.url().as_str()),
        "the url every turn already uses is the first place to look: {candidates:?}"
    );
    // The default is still in the list, behind it, so a daemon that moved back
    // is still found.
    assert!(
        candidates.contains(&"http://127.0.0.1:3456".to_string()),
        "{candidates:?}"
    );
}

#[test]
fn a_failed_setup_still_emits_exactly_one_json_document() {
    let sandbox = Sandbox::new();
    let run = sandbox.run(
        &["setup", "llmux", "--url", "http://example.com/", "--json"],
        &[],
    );
    assert_eq!(run.code, Some(1));
    let document = run.json();
    assert_eq!(document["kind"], "error");
    assert!(
        document["message"].as_str().is_some_and(|m| !m.is_empty()),
        "got {document}"
    );
    assert_eq!(run.stderr, "", "a --json failure keeps stderr clean");
}

// ---------------------------------------------------------------------------
// what status and doctor say about the backend
// ---------------------------------------------------------------------------

#[test]
fn status_names_the_provider_and_the_gateway_stays_the_default() {
    let sandbox = Sandbox::new();
    let document = sandbox.run(&["status", "--json"], &[]).json();
    assert_eq!(document["provider"], "gateway");
    assert!(
        document.get("provider_url").is_none(),
        "the gateway has no configured url to report: {document}"
    );
    assert_eq!(document["auth"], "missing");
    assert!(document.get("auth_help").is_some());

    let text = sandbox.run(&["status"], &[]).stdout;
    assert!(text.contains("[status] provider=gateway"), "{text}");
    // Immediately after the model, which is the fact it qualifies.
    let lines: Vec<&str> = text.lines().collect();
    let model = lines
        .iter()
        .position(|l| l.starts_with("[status] model="))
        .unwrap();
    assert_eq!(lines[model + 1], "[status] provider=gateway", "{text}");
}

#[test]
fn status_reports_a_llmux_provider_as_keyless_rather_than_unauthenticated() {
    let daemon = FakeLlmux::start(Vec::new());
    let sandbox = Sandbox::new();
    sandbox.select_llmux(&daemon);

    let document = sandbox.run(&["status", "--json"], &[]).json();
    assert_eq!(document["provider"], "llmux");
    assert_eq!(document["provider_url"], daemon.url());
    // Not "missing": nothing is missing. Telling an llmux user to set a Vercel
    // token would be advice for a provider they configured away from.
    assert_eq!(document["auth"], "llmux-keyless-loopback");
    assert_eq!(document["auth_refreshable"], json!(false));
    assert!(
        document.get("auth_help").is_none(),
        "there is nothing to fix: {document}"
    );

    let text = sandbox.run(&["status"], &[]).stdout;
    let lines: Vec<&str> = text.lines().collect();
    let model = lines
        .iter()
        .position(|l| l.starts_with("[status] model="))
        .unwrap();
    assert_eq!(lines[model + 1], "[status] provider=llmux", "{text}");
    assert_eq!(
        lines[model + 2],
        format!("[status] provider_url={}", daemon.url()),
        "{text}"
    );
    assert!(!text.contains("auth_help"), "{text}");

    // status reads no network: the daemon was never contacted.
    assert!(daemon.requests().is_empty(), "{:?}", daemon.paths());
}

#[test]
fn status_does_not_describe_an_unrunnable_machine_as_a_healthy_gateway() {
    // `provider_rejected` left the snapshot reading the defaulted `ProviderId`, so
    // status printed a perfectly ordinary gateway machine -- credential advice
    // and all -- while every `ask` refused.
    let sandbox = Sandbox::new();
    sandbox.write_user_settings("{\"backend\":\"anthropc\"}");
    let run = sandbox.run(&["status", "--json"], &[]);
    assert_eq!(run.code, Some(0), "status must still render");

    let document = run.json();
    assert_eq!(document["provider"], "rejected");
    assert_eq!(document["provider_rejected"], "anthropc");
    let help = document["auth_help"].as_str().unwrap_or_default();
    assert!(
        help.contains("backend"),
        "the help must name the setting: {document}"
    );
    assert!(
        !help.contains("AI_GATEWAY_API_KEY"),
        "no credential advice for a provider nobody chose: {document}"
    );

    let text = sandbox.run(&["status"], &[]).stdout;
    assert!(text.contains("[status] provider=rejected"), "{text}");
    assert!(
        text.contains("[status] provider_rejected=anthropc"),
        "{text}"
    );
}

#[test]
fn status_carries_the_refusal_when_llmux_has_no_endpoint() {
    // The machine cannot run a turn, and status was the one surface that did
    // not say so.
    let sandbox = Sandbox::new();
    sandbox.write_user_settings("{\"backend\":\"llmux\"}");
    let document = sandbox.run(&["status", "--json"], &[]).json();
    assert_eq!(document["provider"], "llmux");
    assert!(document.get("provider_url").is_none(), "{document}");
    let help = document["auth_help"].as_str().unwrap_or_default();
    assert!(help.contains("xfx setup llmux"), "got {document}");
    // There is no keyless arrangement when there is no endpoint to be keyless
    // toward; the help line is what says how to get one.
    assert_eq!(document["auth"], "missing");
}

#[test]
fn doctor_reports_the_provider_and_adds_no_network_call() {
    let daemon = FakeLlmux::start(Vec::new());
    let sandbox = Sandbox::new();
    sandbox.select_llmux(&daemon);

    let document = sandbox.run(&["doctor", "--json"], &[]).json();
    assert_eq!(document["provider"], "llmux");
    assert_eq!(document["provider_url"], daemon.url());
    assert_eq!(document["auth"], "llmux-keyless-loopback");
    assert_eq!(
        document["fail_count"], 0,
        "a keyless provider is not a missing credential: {document}"
    );
    // `doctor` is the command that is always safe to run, so it stays offline.
    assert!(daemon.requests().is_empty(), "{:?}", daemon.paths());

    let text = sandbox.run(&["doctor"], &[]).stdout;
    assert!(text.contains("[doctor] provider=llmux"), "{text}");
    assert!(
        text.contains(&format!("[doctor] provider_url={}", daemon.url())),
        "{text}"
    );
}

#[test]
fn doctor_fails_when_the_llmux_provider_has_no_endpoint_and_names_the_fix() {
    let sandbox = Sandbox::new();
    sandbox.write_user_settings("{\"backend\":\"llmux\"}");
    let document = sandbox.run(&["doctor", "--json"], &[]).json();

    let checks = document["checks"].as_array().expect("checks");
    let provider = checks
        .iter()
        .find(|check| check["name"] == "provider")
        .unwrap_or_else(|| panic!("no provider check in {document}"));
    // Fail, not warn. Every turn on this machine refuses, so a doctor that
    // reported `fail=0` would be telling the operator their setup is fine while
    // `xfx ask` refuses one hundred percent of the time.
    assert_eq!(provider["status"], "fail");
    let detail = provider["detail"].as_str().expect("a detail");
    assert!(detail.contains("xfx setup llmux"), "got {detail}");
    assert!(
        document["fail_count"].as_u64().unwrap() >= 1,
        "got {document}"
    );

    // A configured provider is not a warning on its own.
    let daemon = FakeLlmux::start(Vec::new());
    sandbox.select_llmux(&daemon);
    let document = sandbox.run(&["doctor", "--json"], &[]).json();
    assert!(
        !document["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|check| check["name"] == "provider"),
        "a working provider needs no check of its own: {document}"
    );
}

#[test]
fn doctor_still_fails_a_gateway_provider_with_no_credential() {
    // The gateway path is untouched: a missing bearer token is still a failure
    // and still names the two variables that fix it.
    let sandbox = Sandbox::new();
    let document = sandbox.run(&["doctor", "--json"], &[]).json();
    assert_eq!(document["provider"], "gateway");
    assert_eq!(document["auth"], "missing");
    let auth = document["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|check| check["name"] == "auth")
        .expect("an auth check")
        .clone();
    assert_eq!(auth["status"], "fail");
    assert!(auth["detail"]
        .as_str()
        .unwrap()
        .contains("AI_GATEWAY_API_KEY"));
}

#[test]
fn a_tool_continuation_replays_the_assistant_thinking_block_verbatim() {
    // The load-bearing one. Anthropic verifies the signature on a replayed
    // thinking block: a continuation that drops it, reorders it, or rebuilds an
    // approximation of it from `text` is answered with a 400 at step two, and
    // the whole tool loop stops working at the default model.
    let thoughts = "I should read the file before answering.";
    let signature = "ErUBCkYIBRgCIkDdeadbeefSIGNATURE==";
    let daemon = FakeLlmux::start(vec![
        Reply::Sse(anthropic_thinking_then_tool(
            thoughts,
            signature,
            "toolu_1",
            "read_file",
            "{\"path\":\"a.txt\"}",
        )),
        Reply::Sse(anthropic_answer(&["it says hello"])),
    ]);
    let sandbox = Sandbox::new();
    sandbox.select_llmux(&daemon);
    std::fs::write(sandbox.workspace.join("a.txt"), "hello\n").expect("seed the file");

    let run = sandbox.run(&["ask", "--json", "--no-save", "--auto", "read a.txt"], &[]);
    assert_eq!(run.code, Some(0), "stderr={:?}", run.stderr);

    let requests = daemon.message_requests();
    assert_eq!(requests.len(), 2, "the tool round takes two requests");
    let messages = requests[1].json()["messages"].clone();
    let messages = messages.as_array().expect("a message array");

    // The assistant turn is the blocks as they arrived, in order, untouched.
    let assistant = messages
        .iter()
        .find(|message| message["role"] == "assistant")
        .unwrap_or_else(|| panic!("no assistant turn in {messages:?}"));
    let content = assistant["content"].as_array().expect("content blocks");
    assert_eq!(
        content[0]["type"], "thinking",
        "thinking leads, as it arrived"
    );
    assert_eq!(
        content[0]["thinking"], thoughts,
        "the reasoning must be byte-identical"
    );
    assert_eq!(
        content[0]["signature"], signature,
        "the signature is what anthropic verifies"
    );
    assert_eq!(content[1]["type"], "tool_use");
    assert_eq!(content[1]["id"], "toolu_1");
    assert_eq!(content[1]["input"], json!({ "path": "a.txt" }));

    // And the tool result follows on a user turn, as before.
    let last = messages.last().expect("a last message");
    assert_eq!(last["role"], "user");
    assert_eq!(last["content"][0]["type"], "tool_result");
    assert_eq!(last["content"][0]["tool_use_id"], "toolu_1");
}

#[test]
fn a_resumed_conversation_replays_the_recorded_thinking_blocks() {
    // A resumed conversation faces the same signature check a same-process
    // continuation does, so the blocks have to survive the session log too.
    let thoughts = "remembering across processes";
    let signature = "ErUBCkYIBRgCIkDresumeSIGNATURE==";
    let daemon = FakeLlmux::start(vec![
        Reply::Sse(anthropic_thinking_then_tool(
            thoughts,
            signature,
            "toolu_9",
            "read_file",
            "{\"path\":\"a.txt\"}",
        )),
        Reply::Sse(anthropic_answer(&["done"])),
        Reply::Sse(anthropic_answer(&["and again"])),
    ]);
    let sandbox = Sandbox::new();
    sandbox.select_llmux(&daemon);
    std::fs::write(sandbox.workspace.join("a.txt"), "hello\n").expect("seed the file");

    let first = sandbox.run(&["ask", "--json", "--auto", "read a.txt"], &[]);
    assert_eq!(first.code, Some(0), "stderr={:?}", first.stderr);

    // A separate process, reading the log back off disk.
    let second = sandbox.run(
        &["ask", "--json", "--resume", "last", "anything else?"],
        &[],
    );
    assert_eq!(second.code, Some(0), "stderr={:?}", second.stderr);

    let requests = daemon.message_requests();
    let replayed = requests.last().expect("a third request").json();
    let assistant = replayed["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|message| message["role"] == "assistant")
        .unwrap_or_else(|| panic!("no assistant turn in {replayed}"))
        .clone();
    assert_eq!(assistant["content"][0]["type"], "thinking");
    assert_eq!(assistant["content"][0]["thinking"], thoughts);
    assert_eq!(
        assistant["content"][0]["signature"], signature,
        "the signature must survive the session log"
    );
}

#[test]
fn a_thinking_only_answer_is_recorded_even_though_it_says_nothing_visible() {
    // A response that reasoned and then hit `max_tokens` before producing any
    // visible text has empty `text`, no tool calls, and a signed thinking block.
    // The terminal event was gated on the text being nonempty, so the block was
    // dropped from the session -- and a later resume replayed a history missing
    // a block Anthropic requires back unchanged.
    let thoughts = "a long chain of reasoning that ran out of room";
    let signature = "ErUBCkYIBRgCIkDtruncatedSIGNATURE==";
    let mut thinking_only = anthropic_start("claude-fake", 3);
    thinking_only.push_str(&anthropic_thinking_block(0, &[thoughts], signature));
    thinking_only.push_str(&anthropic_stop("max_tokens", 3, 8192));
    thinking_only.push_str(&anthropic_event(
        "message_stop",
        json!({ "type": "message_stop" }),
    ));

    let daemon = FakeLlmux::start(vec![
        Reply::Sse(thinking_only),
        Reply::Sse(anthropic_answer(&["now with room to answer"])),
    ]);
    let sandbox = Sandbox::new();
    sandbox.select_llmux(&daemon);

    let first = sandbox.run(&["ask", "--json", "think hard"], &[]);
    assert_eq!(first.code, Some(0), "stderr={:?}", first.stderr);

    let second = sandbox.run(&["ask", "--json", "--resume", "last", "carry on"], &[]);
    assert_eq!(second.code, Some(0), "stderr={:?}", second.stderr);

    let replayed = daemon
        .message_requests()
        .last()
        .expect("a second request")
        .json();
    let assistant = replayed["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|message| message["role"] == "assistant")
        .unwrap_or_else(|| panic!("the thinking-only turn was dropped: {replayed}"))
        .clone();
    assert_eq!(assistant["content"][0]["type"], "thinking");
    assert_eq!(assistant["content"][0]["thinking"], thoughts);
    assert_eq!(
        assistant["content"][0]["signature"], signature,
        "the signature must survive a turn that produced no visible text"
    );
}

#[test]
fn a_session_listing_never_shows_the_reasoning_it_preserved() {
    // Preserved for the wire, never for a reader: `xfx session` shows what the
    // user and the tools said.
    let thoughts = "this must not be displayed";
    let daemon = FakeLlmux::start(vec![
        Reply::Sse(anthropic_thinking_then_tool(
            thoughts,
            "sig",
            "toolu_1",
            "read_file",
            "{\"path\":\"a.txt\"}",
        )),
        Reply::Sse(anthropic_answer(&["ok"])),
    ]);
    let sandbox = Sandbox::new();
    sandbox.select_llmux(&daemon);
    std::fs::write(sandbox.workspace.join("a.txt"), "hello\n").expect("seed the file");
    assert_eq!(
        sandbox
            .run(&["ask", "--json", "--auto", "read a.txt"], &[])
            .code,
        Some(0)
    );

    for args in [vec!["session", "last"], vec!["session", "last", "--json"]] {
        let shown = sandbox.run(&args, &[]);
        assert_eq!(shown.code, Some(0), "stderr={:?}", shown.stderr);
        assert!(
            !shown.stdout.contains(thoughts),
            "{args:?} displayed the reasoning: {}",
            shown.stdout
        );
    }
}

#[test]
fn a_resumed_llmux_turn_replays_its_history_back_through_the_anthropic_mapping() {
    // The deepest integration risk in this backend: history is stored in xfx's
    // own message shape, and every resume re-renders all of it -- so the merge
    // rule and the role mapping run over real recorded turns rather than over a
    // prompt a test built by hand.
    let daemon = FakeLlmux::start(vec![
        Reply::Sse(anthropic_answer(&["first answer"])),
        Reply::Sse(anthropic_answer(&["second answer"])),
    ]);
    let sandbox = Sandbox::new();
    sandbox.select_llmux(&daemon);

    let first = sandbox.run(&["ask", "--json", "first question"], &[]);
    assert_eq!(first.code, Some(0), "stderr={:?}", first.stderr);
    let second = sandbox.run(
        &["ask", "--json", "--resume", "last", "second question"],
        &[],
    );
    assert_eq!(second.code, Some(0), "stderr={:?}", second.stderr);

    let requests = daemon.message_requests();
    assert_eq!(requests.len(), 2);
    let messages = requests[1].json()["messages"].clone();
    let messages = messages.as_array().expect("a message array");

    // Alternation is what Anthropic requires, and it is what the merge rule
    // exists to guarantee once history is replayed.
    let roles: Vec<&str> = messages
        .iter()
        .map(|message| message["role"].as_str().expect("a role"))
        .collect();
    assert_eq!(roles, ["user", "assistant", "user"], "got {messages:?}");
    for pair in roles.windows(2) {
        assert_ne!(pair[0], pair[1], "two messages of one role in a row");
    }

    assert_eq!(messages[0]["content"][0]["text"], "first question");
    assert_eq!(messages[1]["content"][0]["text"], "first answer");
    assert_eq!(messages[2]["content"][0]["text"], "second question");
    // The system prompt is still the top-level field, never a replayed message.
    assert!(
        !roles.contains(&"system"),
        "a system message must not enter `messages`: {messages:?}"
    );
}

// ---------------------------------------------------------------------------
// catalog: model discovery
// ---------------------------------------------------------------------------

#[test]
fn the_catalog_reader_sees_what_the_daemon_publishes() {
    use xfx::provider::model::LlmuxCatalog;
    let daemon = FakeLlmux::start(Vec::new()).with_catalog(json!({"models": [
        {"id": "claude-fable-5[1m]", "aliases": ["fable"], "name": "Claude Fable 5",
         "efforts": ["low", "high"], "max_context": 1_000_000, "group": "claude"}
    ]}));
    let endpoint = xfx::llmux::endpoint(&daemon.url(), "test").expect("a loopback endpoint");
    let catalog = LlmuxCatalog::new(endpoint);
    let entries = block_on(catalog.fetch()).expect("the daemon answers its catalog");
    assert_eq!(entries[0].preferred_name(), "fable");
    assert_eq!(entries[0].max_context, Some(1_000_000));
    assert_eq!(entries[0].efforts, ["low", "high"]);
    assert_eq!(daemon.paths(), ["/models"], "a catalog load is not a ping");
}

#[test]
fn a_daemon_that_is_not_listening_is_a_catalog_that_is_unavailable_not_empty() {
    use xfx::provider::model::{CatalogError, LlmuxCatalog};
    // "The daemon has no models" and "xfx could not ask" are different facts and
    // only one of them is a reason to change the recorded model.
    let endpoint = xfx::llmux::endpoint("http://127.0.0.1:1", "test").expect("endpoint");
    let err = block_on(LlmuxCatalog::new(endpoint).fetch()).expect_err("nothing is listening");
    assert!(matches!(err, CatalogError::Unavailable { .. }), "{err:?}");
}

#[test]
fn bundle_select_with_gateway_credential_yields_gateway_bundle() {
    use xfx::provider::Bundle;

    let sandbox = Sandbox::new();
    // Gateway is the default provider; just provide the credential
    let env = sandbox.environment(&[("AI_GATEWAY_API_KEY", "test-token-123")]);

    let config =
        RuntimeConfig::load_with(&env, &sandbox.workspace).expect("load config with gateway token");
    let cancel = CancelToken::new();

    let bundle =
        Bundle::select(&config, &cancel).expect("gateway credential should allow selection");
    assert_eq!(bundle.entry().id, ProviderId::Gateway);
    assert_eq!(
        bundle.wire(),
        Wire::VercelGateway,
        "gateway bundle speaks VercelGateway wire"
    );
}

#[test]
fn bundle_select_with_llmux_url_yields_llmux_bundle() {
    use xfx::provider::Bundle;

    let sandbox = Sandbox::new();
    // Write settings to select llmux provider with a URL
    sandbox.write_user_settings(r#"{"provider":"llmux","llmux_url":"http://127.0.0.1:3456"}"#);
    let env = sandbox.environment(&[]);

    let config =
        RuntimeConfig::load_with(&env, &sandbox.workspace).expect("load config with llmux url");
    let cancel = CancelToken::new();

    let bundle = Bundle::select(&config, &cancel).expect("llmux url should allow selection");
    assert_eq!(bundle.entry().id, ProviderId::Llmux);
    assert_eq!(
        bundle.wire(),
        Wire::AnthropicMessages,
        "llmux bundle speaks AnthropicMessages wire"
    );
}

#[test]
fn bundle_select_without_credential_for_gateway_fails() {
    use xfx::provider::Bundle;

    let sandbox = Sandbox::new();
    // Gateway is the default provider, but with no credential
    let env = sandbox.environment(&[]);

    let config = RuntimeConfig::load_with(&env, &sandbox.workspace)
        .expect("load config without gateway token");
    let cancel = CancelToken::new();

    match Bundle::select(&config, &cancel) {
        Ok(_) => panic!("expected gateway without credential to fail"),
        Err(err) => {
            assert!(
                err.contains("credential")
                    || err.contains("auth")
                    || err.to_lowercase().contains("token"),
                "error should mention missing auth: {err}"
            );
        }
    }
}

#[test]
fn bundle_select_without_url_for_llmux_fails() {
    use xfx::provider::Bundle;

    let sandbox = Sandbox::new();
    // Select llmux provider but omit the URL
    sandbox.write_user_settings(r#"{"provider":"llmux"}"#);
    let env = sandbox.environment(&[]);

    let config = RuntimeConfig::load_with(&env, &sandbox.workspace).expect("load config for llmux");
    let cancel = CancelToken::new();

    match Bundle::select(&config, &cancel) {
        Ok(_) => panic!("expected llmux without url to fail"),
        Err(err) => {
            assert!(
                err.contains("url") || err.contains("setup"),
                "error should mention setup or url: {err}"
            );
        }
    }
}

#[test]
fn switching_to_the_gateway_and_back_keeps_each_providers_model() {
    let daemon = FakeLlmux::start(vec![Reply::Sse(anthropic_answer(&["back"]))])
        .with_catalog(catalog(&[("m-1", &["fable"])]));
    let sandbox = Sandbox::new();

    assert_eq!(
        sandbox
            .run(&["setup", "llmux", "--url", &daemon.url()], &[])
            .code,
        Some(0)
    );
    assert_eq!(sandbox.run(&["setup", "gateway"], &[]).code, Some(0));
    let settings: Value =
        serde_json::from_str(&std::fs::read_to_string(sandbox.settings_path()).unwrap()).unwrap();
    assert_eq!(settings["models"]["llmux"], "fable", "kept while unused");
    assert_eq!(settings["models"]["gateway"], xfx::config::DEFAULT_MODEL);

    assert_eq!(
        sandbox
            .run(&["setup", "llmux", "--url", &daemon.url()], &[])
            .code,
        Some(0)
    );
    let run = sandbox.run(&["ask", "--json", "--no-save", "hello"], &[]);
    assert_eq!(run.code, Some(0), "stderr={:?}", run.stderr);
    assert_eq!(daemon.only_message_request().json()["model"], "fable");
}

// ---------------------------------------------------------------------------
// an answer cut at its output limit
// ---------------------------------------------------------------------------

/// The one line every surface says it in.
const CUT_SHORT: &str = "The response hit the provider's length limit and may be incomplete.";

/// A reply of `blocks` that stopped at its output limit.
fn cut_reply(blocks: &str) -> Reply {
    Reply::Sse(format!(
        "{}{blocks}{}{}",
        anthropic_start("claude-fake", 3),
        anthropic_stop("max_tokens", 3, 64_000),
        anthropic_event("message_stop", json!({ "type": "message_stop" }))
    ))
}

/// The results the last request carries: which call, whether it failed, and
/// what it said.
fn results_sent(daemon: &FakeLlmux) -> Vec<(String, bool, String)> {
    let request = daemon.message_requests().last().expect("a request").json();
    request["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .filter(|block| block["type"] == "tool_result")
        .map(|block| {
            (
                block["tool_use_id"].as_str().expect("an id").to_string(),
                block["is_error"] == json!(true),
                block["content"].as_str().expect("text").to_string(),
            )
        })
        .collect()
}

#[test]
fn a_call_the_limit_cut_is_told_to_the_model_as_failed_and_the_whole_one_before_it_runs() {
    let blocks = format!(
        "{}{}",
        anthropic_tool_block(
            0,
            "toolu_1",
            "write_file",
            &["{\"path\":\"one.txt\",\"content\":\"one\"}"]
        ),
        anthropic_tool_block(
            1,
            "toolu_2",
            "write_file",
            &["{\"path\":\"two.txt\",\"content\":\"tw"]
        ),
    );
    let daemon = FakeLlmux::start(vec![
        cut_reply(&blocks),
        Reply::Sse(anthropic_answer(&["Smaller steps then."])),
        Reply::Sse(anthropic_answer(&["Still here."])),
    ]);
    let sandbox = Sandbox::new();
    sandbox.select_llmux(&daemon);

    let run = sandbox.run(&["ask", "--json", "--yolo", "write both"], &[]);
    assert_eq!(run.code, Some(0), "{:?} {:?}", run.stdout, run.stderr);
    assert_eq!(
        std::fs::read_to_string(sandbox.workspace.join("one.txt")).expect("the whole call ran"),
        "one"
    );
    assert!(!sandbox.workspace.join("two.txt").exists());

    let results = results_sent(&daemon);
    assert_eq!(results.len(), 2, "{results:?}");
    assert!(!results[0].1, "{results:?}");
    let (id, failed, said) = &results[1];
    assert_eq!((id.as_str(), *failed), ("toolu_2", true));
    assert!(
        said.contains("output limit") && said.contains("smaller steps"),
        "{said}"
    );
    // The turn ended on an answer of its own, so it was not cut short.
    let events = run.events();
    assert!(events.last().expect("a final")["finish_reason"].is_null());

    // Every call the log holds has its result, so the next prompt goes out.
    let next = sandbox.run(&["ask", "--json", "--resume", "last", "go on"], &[]);
    assert_eq!(next.code, Some(0), "{:?} {:?}", next.stdout, next.stderr);
    assert_eq!(results_sent(&daemon), results);
}

#[test]
fn the_last_call_of_a_cut_reply_never_runs_however_whole_it_reads() {
    // A call opened and cut before its first argument closes as `{}`, and a
    // daemon may close a longer one, so neither says it was finished.
    for input in ["", "{\"path\":\"one.txt\",\"content\":\"one\"}"] {
        let daemon = FakeLlmux::start(vec![
            cut_reply(&anthropic_tool_block(0, "toolu_1", "write_file", &[input])),
            Reply::Sse(anthropic_answer(&["ok"])),
        ]);
        let sandbox = Sandbox::new();
        sandbox.select_llmux(&daemon);
        let run = sandbox.run(&["ask", "--json", "--yolo", "--no-save", "write"], &[]);
        assert_eq!(run.code, Some(0), "{:?} {:?}", run.stdout, run.stderr);
        assert!(!sandbox.workspace.join("one.txt").exists(), "{input:?} ran");
        assert!(results_sent(&daemon)[0].2.contains("output limit"));
    }
}

#[test]
fn a_third_cut_reply_in_a_row_ends_the_turn_and_says_why() {
    let cut = |id: &str| {
        cut_reply(&format!(
            "{}{}",
            anthropic_text_block(0, &["Writing it."]),
            anthropic_tool_block(1, id, "write_file", &["{\"path\":\"a"])
        ))
    };
    let read = |id: &str| Reply::Sse(anthropic_tool_answer(id, "list_files", "{}"));
    // A reply that finishes starts the count again.
    let daemon = FakeLlmux::start(vec![
        cut("toolu_1"),
        cut("toolu_2"),
        read("toolu_3"),
        cut("toolu_4"),
        cut("toolu_5"),
        cut("toolu_6"),
    ]);
    let sandbox = Sandbox::new();
    sandbox.select_llmux(&daemon);
    let run = sandbox.run(&["ask", "--yolo", "write it"], &[]);
    assert_eq!(run.code, Some(1), "{:?} {:?}", run.stdout, run.stderr);
    assert_eq!(daemon.message_requests().len(), 6);
    assert!(
        run.stderr.contains("output limit 3 times in a row") && run.stderr.contains("write_file"),
        "{:?}",
        run.stderr
    );
    // What the last reply said before the cut was shown, so the log has it.
    let log = sandbox.run(&["session", "last"], &[]).stdout;
    assert_eq!(log.matches("Writing it.").count(), 5, "{log}");
}

#[test]
fn an_answer_cut_at_the_limit_says_so_beside_the_text_and_in_the_json() {
    let cut = || cut_reply(&anthropic_text_block(0, &["The first half"]));
    let whole = || Reply::Sse(anthropic_answer(&["All of it"]));
    let daemon = FakeLlmux::start(vec![cut(), cut(), whole(), whole()]);
    let sandbox = Sandbox::new();
    sandbox.select_llmux(&daemon);
    let ask = |json: bool| {
        let mut args = vec!["ask", "--no-save"];
        if json {
            args.push("--json");
        }
        args.push("tell me");
        let run = sandbox.run(&args, &[]);
        assert_eq!(run.code, Some(0), "{:?}", run.stderr);
        run
    };

    let text = ask(false);
    assert_eq!(
        text.stdout, "The first half\n",
        "stdout is the answer alone"
    );
    assert_eq!(text.stderr, format!("{CUT_SHORT}\n"));
    let events = ask(true).events();
    assert_eq!(
        events.last(),
        Some(&json!({"kind": "final", "output": "The first half", "finish_reason": "length"}))
    );

    // One that finished says nothing, and its `final` is what it always was.
    let text = ask(false);
    assert_eq!(
        (text.stdout.as_str(), text.stderr.as_str()),
        ("All of it\n", "")
    );
    let events = ask(true).events();
    assert_eq!(
        events.last(),
        Some(&json!({"kind": "final", "output": "All of it"}))
    );
}
