//! Gateway protocol, SSE decoding, bounded turn, and binary-level `ask`.
//!
//! Three layers are proven here, and each one is a product promise:
//!
//! 1. the exact bytes xfx sends to the Vercel AI Gateway;
//! 2. what xfx accepts back, including every way a stream can lie or stop; and
//! 3. what `xfx ask` puts on stdout, header for header and event for event.
//!
//! Nothing here uses a real credential or a real endpoint. Upstream evidence is
//! pinned to `vercel-labs/fx@580a0c5da9386317251968c09c1cee69e763487a`.

mod support;

use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::Output;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tempfile::TempDir;

use xfx::agent::{run_turn, TurnError, TurnRequest};
use xfx::gateway::protocol::{
    Completion, CompletionRequest, ContentPart, FinishReason, Message, ProtocolError, Role,
    ToolCall, ToolChoice,
};
use xfx::gateway::sse::{SseError, SseReader, MAX_EVENT_BYTES};
use xfx::gateway::{
    CancelToken, DeltaSink, Endpoint, EndpointError, Provider, ProviderError, Trouble,
};
use xfx::output::{Event, RecordingSink};
use xfx::provider::Wire;

use support::fake_gateway::{
    content_only, conversation, finish, finish_with_usage, sse_body, sse_body_without_done,
    text_delta, tool_call, FakeGateway, Reply,
};

/// A test secret that must never appear on stdout or stderr.
const TEST_KEY: &str = "xfx-test-gateway-key-must-not-appear";

// ---------------------------------------------------------------------------
// request serialization
// ---------------------------------------------------------------------------

fn content_only_request(prompt: &str) -> CompletionRequest {
    CompletionRequest {
        model: "vendor/model".to_string(),
        messages: vec![Message::user(prompt)],
        tools: Vec::new(),
        tool_choice: ToolChoice::None,
    }
}

#[test]
fn a_request_is_prompt_then_closed_tools_then_tool_choice() {
    let body = content_only_request("hello").body().expect("serialize");

    // Key order matches upstream's writer, which emits `prompt`, `tools`, and
    // then `toolChoice` (`src/core/gateway/gateway_json.zig:333-363`).
    assert!(body.starts_with("{\"prompt\":["), "got {body}");
    let parsed: Value = serde_json::from_str(&body).expect("body is JSON");
    assert_eq!(
        parsed,
        json!({
            "prompt": [{ "role": "user", "content": [{ "type": "text", "text": "hello" }] }],
            "tools": [],
            "toolChoice": { "type": "none" },
        }),
        "got {body}"
    );
}

#[test]
fn a_request_writes_exactly_the_tool_list_it_was_given() {
    // The transport advertises what it is handed and nothing else, so a request
    // built with no tools carries none. What a *turn* advertises is the tool
    // registry's contract, proven in `tests/tool_loop.rs`.
    let parsed: Value =
        serde_json::from_str(&content_only_request("hi").body().expect("serialize")).unwrap();
    assert_eq!(parsed["tools"], json!([]));
    assert_eq!(parsed["toolChoice"], json!({ "type": "none" }));
}

#[test]
fn tool_choice_labels_match_the_gateway_vocabulary() {
    for (choice, label) in [
        (ToolChoice::Auto, "auto"),
        (ToolChoice::None, "none"),
        (ToolChoice::Required, "required"),
    ] {
        assert_eq!(choice.label(), label);
    }
}

#[test]
fn an_assistant_message_carrying_another_wire_s_blocks_degrades_to_this_one() {
    // A session recorded against the llmux backend and continued on the Gateway
    // must not panic and must not forward the other provider's private
    // reasoning. The text survives; the thinking does not travel.
    let request = CompletionRequest {
        model: "vendor/model".to_string(),
        messages: vec![
            Message::user("go"),
            Message::assistant_raw(
                vec![
                    json!({
                        "type": "thinking",
                        "thinking": "private reasoning",
                        "signature": "sig-abc",
                    }),
                    json!({ "type": "text", "text": "the answer" }),
                    json!({
                        "type": "tool_use",
                        "id": "c1",
                        "name": "read_file",
                        "input": { "path": "a.txt" },
                    }),
                ],
                vec![ToolCall {
                    id: "c1".to_string(),
                    name: "read_file".to_string(),
                    input: json!({ "path": "a.txt" }),
                }],
            ),
            Message::tool_result("c1", "read_file", "hello"),
        ],
        tools: Vec::new(),
        tool_choice: ToolChoice::Auto,
    };
    let body = request.body().expect("serialize");
    assert!(
        !body.contains("private reasoning") && !body.contains("sig-abc"),
        "another provider's reasoning must not travel here: {body}"
    );

    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        parsed["prompt"][1],
        json!({
            "role": "assistant",
            "content": [
                { "type": "text", "text": "the answer" },
                {
                    "type": "tool-call",
                    "toolCallId": "c1",
                    "toolName": "read_file",
                    "input": { "path": "a.txt" },
                },
            ],
        })
    );
}

#[test]
fn a_system_message_serializes_as_a_bare_string_not_a_part_array() {
    // Upstream writes system content as a string and every other role as a
    // typed part array (`src/core/gateway/gateway_json.zig:552-560`).
    let request = CompletionRequest {
        model: "vendor/model".to_string(),
        messages: vec![Message::system("be terse"), Message::user("hi")],
        tools: Vec::new(),
        tool_choice: ToolChoice::None,
    };
    let parsed: Value = serde_json::from_str(&request.body().expect("serialize")).unwrap();
    assert_eq!(
        parsed["prompt"][0],
        json!({ "role": "system", "content": "be terse" })
    );
    assert_eq!(
        parsed["prompt"][1],
        json!({ "role": "user", "content": [{ "type": "text", "text": "hi" }] })
    );
}

#[test]
fn an_assistant_tool_call_and_its_result_correlate_by_call_id() {
    // Upstream shape: `tool-call` carries `toolCallId`/`toolName`/`input`, and
    // the matching `tool-result` repeats both identifiers and wraps the output
    // in `{"type":"text","value":...}`
    // (`src/core/gateway/gateway_json.zig:617-649`).
    let request = CompletionRequest {
        model: "vendor/model".to_string(),
        messages: vec![
            Message::user("read it"),
            Message::assistant(
                Some("looking"),
                vec![ToolCall {
                    id: "call_1".to_string(),
                    name: "read_file".to_string(),
                    input: json!({ "path": "README.md" }),
                }],
            ),
            Message::tool_result("call_1", "read_file", "file body"),
        ],
        tools: Vec::new(),
        tool_choice: ToolChoice::None,
    };
    let parsed: Value = serde_json::from_str(&request.body().expect("serialize")).unwrap();

    assert_eq!(
        parsed["prompt"][1],
        json!({
            "role": "assistant",
            "content": [
                { "type": "text", "text": "looking" },
                {
                    "type": "tool-call",
                    "toolCallId": "call_1",
                    "toolName": "read_file",
                    "input": { "path": "README.md" },
                },
            ],
        })
    );
    assert_eq!(
        parsed["prompt"][2],
        json!({
            "role": "tool",
            "content": [{
                "type": "tool-result",
                "toolCallId": "call_1",
                "toolName": "read_file",
                "output": { "type": "text", "value": "file body" },
            }],
        })
    );
}

#[test]
fn an_assistant_message_without_text_writes_only_its_tool_calls() {
    let request = CompletionRequest {
        model: "vendor/model".to_string(),
        messages: vec![
            Message::user("go"),
            Message::assistant(
                None,
                vec![ToolCall {
                    id: "call_1".to_string(),
                    name: "list_files".to_string(),
                    input: json!({}),
                }],
            ),
            Message::tool_result("call_1", "list_files", "[]"),
        ],
        tools: Vec::new(),
        tool_choice: ToolChoice::None,
    };
    let parsed: Value = serde_json::from_str(&request.body().expect("serialize")).unwrap();
    let parts = parsed["prompt"][1]["content"].as_array().expect("parts");
    assert_eq!(parts.len(), 1, "an empty text part must not be written");
    assert_eq!(parts[0]["type"], "tool-call");
}

#[test]
fn a_tool_result_without_a_matching_call_is_rejected_before_any_bytes_are_sent() {
    // Upstream validates tool-message history before building the body
    // (`src/core/gateway/gateway_json.zig:285`, `:497-523`). An orphan result
    // is a client bug; sending it spends a model call to learn that.
    let request = CompletionRequest {
        model: "vendor/model".to_string(),
        messages: vec![
            Message::user("go"),
            Message::tool_result("call_missing", "read_file", "x"),
        ],
        tools: Vec::new(),
        tool_choice: ToolChoice::None,
    };
    assert!(matches!(
        request.body(),
        Err(ProtocolError::UnmatchedToolResult { .. })
    ));
}

#[test]
fn duplicate_tool_call_ids_are_rejected() {
    let duplicate = ToolCall {
        id: "call_1".to_string(),
        name: "read_file".to_string(),
        input: json!({}),
    };
    let request = CompletionRequest {
        model: "vendor/model".to_string(),
        messages: vec![
            Message::user("go"),
            Message::assistant(None, vec![duplicate.clone(), duplicate]),
        ],
        tools: Vec::new(),
        tool_choice: ToolChoice::None,
    };
    assert!(matches!(
        request.body(),
        Err(ProtocolError::DuplicateToolCallId { .. })
    ));
}

#[test]
fn a_request_without_a_prompt_is_rejected() {
    let request = CompletionRequest {
        model: "vendor/model".to_string(),
        messages: Vec::new(),
        tools: Vec::new(),
        tool_choice: ToolChoice::None,
    };
    assert!(matches!(request.body(), Err(ProtocolError::EmptyPrompt)));
}

#[test]
fn a_content_part_cannot_be_placed_on_a_role_that_cannot_carry_it() {
    let request = CompletionRequest {
        model: "vendor/model".to_string(),
        messages: vec![Message {
            role: Role::User,
            content: vec![ContentPart::ToolCall(ToolCall {
                id: "call_1".to_string(),
                name: "read_file".to_string(),
                input: json!({}),
            })],
        }],
        tools: Vec::new(),
        tool_choice: ToolChoice::None,
    };
    assert!(matches!(
        request.body(),
        Err(ProtocolError::MisplacedPart { .. })
    ));
}

#[test]
fn a_prompt_is_escaped_rather_than_interpolated() {
    let body = content_only_request("quote \" newline \n done")
        .body()
        .expect("serialize");
    assert_eq!(body.lines().count(), 1, "got {body}");
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        parsed["prompt"][0]["content"][0]["text"],
        "quote \" newline \n done"
    );
}

// ---------------------------------------------------------------------------
// SSE decoding
// ---------------------------------------------------------------------------

/// Records the assistant text fragments a decoder emitted, in order.
#[derive(Debug, Default)]
struct RecordingDeltas {
    fragments: Vec<String>,
}

impl DeltaSink for RecordingDeltas {
    fn text_delta(&mut self, text: &str) -> io::Result<()> {
        self.fragments.push(text.to_string());
        Ok(())
    }
}

/// Feeds `body` to a decoder one byte at a time.
///
/// Transport boundaries never line up with event boundaries on a real stream,
/// so the harshest available framing is the default here.
fn decode_byte_by_byte(body: &str) -> (Result<Completion, SseError>, RecordingDeltas) {
    let mut deltas = RecordingDeltas::default();
    let mut reader = SseReader::new();
    for byte in body.as_bytes() {
        if let Err(err) = reader.push(&[*byte], &mut deltas) {
            return (Err(err), deltas);
        }
    }
    (reader.finish(), deltas)
}

#[test]
fn text_deltas_arrive_in_order_when_the_stream_is_fed_one_byte_at_a_time() {
    let body = sse_body(&[
        text_delta("t1", "Hel"),
        text_delta("t1", "lo, "),
        text_delta("t1", "world"),
        finish("stop"),
    ]);
    let (completion, deltas) = decode_byte_by_byte(&body);
    let completion = completion.expect("a canonical finish completes the stream");
    assert_eq!(deltas.fragments, ["Hel", "lo, ", "world"]);
    assert_eq!(completion.text, "Hello, world");
    assert_eq!(completion.finish_reason, FinishReason::Stop);
    assert!(completion.tool_calls.is_empty());
}

#[test]
fn a_crlf_framed_stream_decodes_identically() {
    // Upstream accepts CRLF frames (`src/gateway/client.zig:3792-3794`).
    let body = "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"answer\"}\r\n\r\n\
                data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\r\n\r\n\
                data: [DONE]\r\n\r\n";
    let (completion, deltas) = decode_byte_by_byte(body);
    assert_eq!(deltas.fragments, ["answer"]);
    assert_eq!(completion.expect("finish").text, "answer");
}

#[test]
fn usage_and_finish_reason_are_extracted_from_the_finish_event() {
    let body = sse_body(&[text_delta("t1", "x"), finish_with_usage("length", 10, 5)]);
    let completion = decode_byte_by_byte(&body).0.expect("finish");
    assert_eq!(completion.finish_reason, FinishReason::Length);
    assert_eq!(completion.usage.input_tokens, Some(10));
    assert_eq!(completion.usage.output_tokens, Some(5));
    assert_eq!(completion.wire, Wire::VercelGateway);
}

#[test]
fn a_finish_event_without_usage_reports_no_token_counts() {
    let body = sse_body(&[finish("stop")]);
    let completion = decode_byte_by_byte(&body).0.expect("finish");
    assert_eq!(completion.usage.input_tokens, None);
    assert_eq!(completion.usage.output_tokens, None);
}

#[test]
fn every_canonical_finish_reason_is_understood() {
    // The unified vocabulary is `src/core/shared/types.zig:927-935`.
    for (raw, expected) in [
        ("stop", FinishReason::Stop),
        ("length", FinishReason::Length),
        ("content-filter", FinishReason::ContentFilter),
        ("tool-calls", FinishReason::ToolCalls),
        ("error", FinishReason::ProviderError),
        ("other", FinishReason::Other),
    ] {
        let body = sse_body(&[finish(raw)]);
        let completion = decode_byte_by_byte(&body)
            .0
            .unwrap_or_else(|err| panic!("`{raw}` must be a canonical finish reason, got {err}"));
        assert_eq!(completion.finish_reason, expected, "for `{raw}`");
        assert_eq!(expected.label(), raw);
    }
}

#[test]
fn an_unknown_finish_reason_is_rejected_rather_than_guessed() {
    // Upstream returns InvalidProviderFinishReason for an unknown unified value
    // (`src/gateway/client.zig:3210-3217`, `:3547-3548`).
    for raw in ["", "future-reason", "tool_calls"] {
        let body = sse_body(&[finish(raw)]);
        assert!(
            matches!(
                decode_byte_by_byte(&body).0,
                Err(SseError::UnknownFinishReason { .. })
            ),
            "`{raw}` must not be accepted as a finish reason"
        );
    }
}

#[test]
fn a_finish_event_with_a_malformed_reason_is_rejected() {
    for event in [
        json!({ "type": "finish" }),
        json!({ "type": "finish", "finishReason": "stop" }),
        json!({ "type": "finish", "finishReason": { "raw": "stop" } }),
        json!({ "type": "finish", "finishReason": { "unified": 7 } }),
    ] {
        let body = sse_body(std::slice::from_ref(&event));
        assert!(
            matches!(
                decode_byte_by_byte(&body).0,
                Err(SseError::InvalidFinishReason { .. })
            ),
            "{event} must be rejected"
        );
    }
}

#[test]
fn a_direct_tool_call_event_is_decoded_with_its_input() {
    let body = sse_body(&[
        tool_call("c1", "read_file", json!({ "path": "README.md" })),
        finish("tool-calls"),
    ]);
    let completion = decode_byte_by_byte(&body).0.expect("finish");
    assert_eq!(completion.finish_reason, FinishReason::ToolCalls);
    assert_eq!(completion.tool_calls.len(), 1);
    assert_eq!(completion.tool_calls[0].id, "c1");
    assert_eq!(completion.tool_calls[0].name, "read_file");
    assert_eq!(
        completion.tool_calls[0].input,
        json!({ "path": "README.md" })
    );
}

#[test]
fn a_tool_call_input_that_arrives_as_a_json_string_is_parsed() {
    // Upstream accepts an `input` that arrives as encoded JSON text
    // (`src/gateway/client.zig:3986-3988`).
    let body = sse_body(&[
        tool_call("c1", "read_file", json!("  {\"path\":\"README.md\"} \n")),
        finish("tool-calls"),
    ]);
    let completion = decode_byte_by_byte(&body).0.expect("finish");
    assert_eq!(
        completion.tool_calls[0].input,
        json!({ "path": "README.md" })
    );
}

#[test]
fn a_streamed_tool_call_input_is_assembled_from_its_deltas() {
    // Upstream assembles `tool-input-start` / `tool-input-delta` /
    // `tool-input-end` and correlates them to the final `tool-call` by id
    // (`src/gateway/client.zig:2923-2973`, `:4077-4081`).
    let body = sse_body(&[
        json!({ "type": "tool-input-start", "id": "c1", "toolName": "read_file" }),
        json!({ "type": "tool-input-delta", "id": "c1", "delta": "{\"path\":" }),
        json!({ "type": "tool-input-delta", "id": "c1", "delta": "\"README.md\"}" }),
        json!({ "type": "tool-input-end", "id": "c1" }),
        json!({ "type": "tool-call", "toolCallId": "c1" }),
        finish("tool-calls"),
    ]);
    let completion = decode_byte_by_byte(&body).0.expect("finish");
    assert_eq!(completion.tool_calls.len(), 1);
    assert_eq!(completion.tool_calls[0].name, "read_file");
    assert_eq!(
        completion.tool_calls[0].input,
        json!({ "path": "README.md" })
    );
}

#[test]
fn a_direct_input_outranks_a_streamed_one_for_the_same_call() {
    // Upstream prefers the final `tool-call` input over the streamed buffer
    // (`src/gateway/client.zig:4141-4145`).
    let body = sse_body(&[
        json!({ "type": "tool-input-start", "id": "c1", "toolName": "read_file" }),
        json!({ "type": "tool-input-delta", "id": "c1", "delta": "{\"path\":\"STALE\"}" }),
        tool_call("c1", "read_file", json!({ "path": "FINAL" })),
        finish("tool-calls"),
    ]);
    let completion = decode_byte_by_byte(&body).0.expect("finish");
    assert_eq!(completion.tool_calls[0].input, json!({ "path": "FINAL" }));
}

#[test]
fn a_call_the_output_limit_cut_is_named_however_the_gateway_leaves_it() {
    let half = "{\"path\":\"a.md\",\"con";
    let started = json!({ "type": "tool-input-start", "id": "c2", "toolName": "write_file" });
    let typed = json!({ "type": "tool-input-delta", "id": "c2", "delta": half });
    for (how, left) in [
        ("started and never called", None),
        (
            "called with half its input",
            Some(tool_call("c2", "write_file", json!(half))),
        ),
        (
            "called with what it streamed",
            Some(json!({ "type": "tool-call", "toolCallId": "c2" })),
        ),
    ] {
        let events = |reason: &str| {
            let mut events = vec![
                tool_call("c1", "read_file", json!({ "path": "a.md" })),
                started.clone(),
                typed.clone(),
            ];
            events.extend(left.clone());
            events.push(finish(reason));
            sse_body(&events)
        };
        let completion = decode_byte_by_byte(&events("length"))
            .0
            .unwrap_or_else(|err| panic!("{how}: {err}"));
        assert_eq!(completion.finish_reason, FinishReason::Length, "{how}");
        let calls: Vec<(&str, &str, bool)> = completion
            .tool_calls
            .iter()
            .map(|call| (call.id.as_str(), call.name.as_str(), call.input.is_object()))
            .collect();
        assert_eq!(
            calls,
            [("c1", "read_file", true), ("c2", "write_file", false)],
            "{how}"
        );
    }
    // Under any other stop, arguments that do not read are a broken call.
    let body = sse_body(&[
        started,
        typed,
        json!({ "type": "tool-call", "toolCallId": "c2" }),
        finish("tool-calls"),
    ]);
    assert!(matches!(
        decode_byte_by_byte(&body).0,
        Err(SseError::InvalidToolCall { .. })
    ));
}

#[test]
fn a_duplicate_tool_call_id_in_one_stream_is_rejected() {
    let body = sse_body(&[
        tool_call("c1", "read_file", json!({})),
        tool_call("c1", "read_file", json!({})),
        finish("tool-calls"),
    ]);
    assert!(matches!(
        decode_byte_by_byte(&body).0,
        Err(SseError::DuplicateToolCallId { .. })
    ));
}

#[test]
fn a_tool_call_without_a_usable_identity_is_rejected() {
    for event in [
        json!({ "type": "tool-call", "toolName": "read_file", "input": {} }),
        json!({ "type": "tool-call", "toolCallId": "", "toolName": "read_file" }),
        json!({ "type": "tool-call", "toolCallId": 7, "toolName": "read_file" }),
    ] {
        let body = sse_body(&[event.clone(), finish("tool-calls")]);
        assert!(
            matches!(
                decode_byte_by_byte(&body).0,
                Err(SseError::InvalidToolCall { .. })
            ),
            "{event} must be rejected"
        );
    }
}

#[test]
fn an_error_event_is_reported_as_a_provider_failure() {
    // Upstream captures the provider failure detail from an `error` event
    // (`src/gateway/client.zig:2902-2903`).
    let body = sse_body_without_done(&[
        json!({ "type": "error", "error": { "message": "upstream exploded" } }),
        finish("error"),
    ]);
    let completion = decode_byte_by_byte(&body)
        .0
        .expect("a finish still arrived");
    assert_eq!(completion.finish_reason, FinishReason::ProviderError);
    let detail = completion.provider_detail.expect("provider detail");
    assert!(detail.contains("upstream exploded"), "got {detail}");
}

#[test]
fn an_error_event_without_a_finish_is_still_a_provider_failure() {
    let body = sse_body(&[json!({ "type": "error", "error": { "message": "boom" } })]);
    match decode_byte_by_byte(&body).0 {
        Err(SseError::ProviderFailure { detail, .. }) => {
            assert!(detail.contains("boom"), "got {detail}")
        }
        other => panic!("expected a provider failure, got {other:?}"),
    }
}

#[test]
fn a_malformed_nonterminal_event_is_ignored_and_the_stream_still_completes() {
    // Upstream skips an unparsable data event and keeps reading
    // (`src/gateway/client.zig:2837-2841`).
    let body = "data: {not json at all\n\n\
                data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"kept\"}\n\n\
                data: 42\n\n\
                data: {\"type\":\"unknown-future-event\"}\n\n\
                data: {\"type\":\"text-delta\",\"id\":\"t1\"}\n\n\
                data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n\
                data: [DONE]\n\n";
    let (completion, deltas) = decode_byte_by_byte(body);
    assert_eq!(deltas.fragments, ["kept"]);
    assert_eq!(completion.expect("finish").text, "kept");
}

#[test]
fn comment_and_blank_lines_are_ignored() {
    let body = ": keep-alive\n\n\
                \n\
                data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"a\"}\n\n\
                : another comment\n\n\
                data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n";
    let (completion, deltas) = decode_byte_by_byte(body);
    assert_eq!(deltas.fragments, ["a"]);
    assert!(completion.is_ok());
}

#[test]
fn eof_without_a_canonical_finish_is_rejected() {
    // A truncated stream is not a completed answer, however much text arrived.
    let body = sse_body_without_done(&[text_delta("t1", "partial")]);
    let (completion, deltas) = decode_byte_by_byte(&body);
    assert_eq!(deltas.fragments, ["partial"]);
    assert!(matches!(completion, Err(SseError::MissingFinish)));
}

#[test]
fn done_without_a_canonical_finish_is_rejected() {
    // `[DONE]` alone does not prove completion
    // (`src/gateway/client.zig:3641`, design "Gateway data flow" step 4).
    let body = sse_body(&[text_delta("t1", "partial")]);
    assert!(matches!(
        decode_byte_by_byte(&body).0,
        Err(SseError::MissingFinish)
    ));
    assert!(matches!(
        decode_byte_by_byte("data: [DONE]\n\n").0,
        Err(SseError::MissingFinish)
    ));
}

#[test]
fn an_empty_stream_is_rejected() {
    assert!(matches!(
        decode_byte_by_byte("").0,
        Err(SseError::MissingFinish)
    ));
}

#[test]
fn events_after_a_canonical_finish_are_ignored() {
    // Upstream stops at the finish event and never appends the late delta
    // (`src/gateway/client.zig:3522-3528`, `:3237-3238`).
    let body = sse_body(&[
        text_delta("t1", "answer"),
        finish("stop"),
        text_delta("t2", "late"),
    ]);
    let (completion, deltas) = decode_byte_by_byte(&body);
    assert_eq!(
        deltas.fragments,
        ["answer"],
        "a late delta must not be shown"
    );
    assert_eq!(completion.expect("finish").text, "answer");
}

#[test]
fn a_completed_reader_reports_that_it_needs_no_more_bytes() {
    let mut deltas = RecordingDeltas::default();
    let mut reader = SseReader::new();
    reader
        .push(sse_body(&[finish("stop")]).as_bytes(), &mut deltas)
        .expect("push");
    assert!(reader.is_complete());

    let mut fresh = SseReader::new();
    fresh
        .push(
            b"data: {\"type\":\"text-delta\",\"id\":\"t\",\"delta\":\"x\"}\n\n",
            &mut deltas,
        )
        .expect("push");
    assert!(!fresh.is_complete());
}

#[test]
fn an_event_larger_than_the_ceiling_is_rejected_instead_of_buffered() {
    let mut deltas = RecordingDeltas::default();
    let mut reader = SseReader::new();
    reader.push(b"data: ", &mut deltas).expect("prefix");

    // Push a megabyte at a time so the test does not build a 32 MiB string.
    let block = vec![b'x'; 1024 * 1024];
    let mut pushed = "data: ".len();
    loop {
        match reader.push(&block, &mut deltas) {
            Ok(()) => pushed += block.len(),
            Err(SseError::EventTooLarge { limit }) => {
                assert_eq!(limit, MAX_EVENT_BYTES);
                assert!(
                    pushed <= MAX_EVENT_BYTES + block.len(),
                    "the decoder buffered {pushed} bytes past the {MAX_EVENT_BYTES} ceiling"
                );
                return;
            }
            Err(other) => panic!("expected an event-size rejection, got {other:?}"),
        }
        assert!(
            pushed < MAX_EVENT_BYTES + 2 * block.len(),
            "the decoder never enforced the {MAX_EVENT_BYTES} ceiling"
        );
    }
}

#[test]
fn a_completion_larger_than_the_ceiling_is_rejected() {
    // `MAX_EVENT_BYTES` bounds one frame. A stream of well-formed small frames
    // grew the answer without limit, while the shared error enum -- and its doc
    // -- advertised a ceiling only the llmux decoder enforced.
    let mut deltas = RecordingDeltas::default();
    let mut reader = SseReader::new();
    let frame = format!("data: {}\n\n", text_delta("t", &"x".repeat(64 * 1024)));

    let mut pushes = 0usize;
    let outcome = loop {
        pushes += 1;
        assert!(pushes < 4096, "the completion ceiling was never enforced");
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
fn streamed_tool_arguments_count_against_the_completion_ceiling() {
    // Arguments accumulate exactly like text and are exactly as unbounded.
    let mut deltas = RecordingDeltas::default();
    let mut reader = SseReader::new();
    reader
        .push(
            format!(
                "data: {}\n\n",
                json!({ "type": "tool-input-start", "id": "c1", "toolName": "t" })
            )
            .as_bytes(),
            &mut deltas,
        )
        .expect("open the call");
    let frame = format!(
        "data: {}\n\n",
        json!({ "type": "tool-input-delta", "id": "c1", "delta": "x".repeat(64 * 1024) })
    );

    let mut pushes = 0usize;
    let outcome = loop {
        pushes += 1;
        assert!(pushes < 4096, "the completion ceiling was never enforced");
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
fn a_cancelled_decode_stops_at_the_next_frame() {
    let cancel = CancelToken::new();
    let mut deltas = RecordingDeltas::default();
    let mut reader = SseReader::with_cancel(cancel.clone());

    reader
        .push(
            b"data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"a\"}\n\n",
            &mut deltas,
        )
        .expect("first frame");
    cancel.cancel();
    let err = reader
        .push(
            b"data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"b\"}\n\n",
            &mut deltas,
        )
        .expect_err("a cancelled decode must stop");
    assert!(matches!(err, SseError::Cancelled));
    assert_eq!(deltas.fragments, ["a"], "no text after cancellation");
}

// ---------------------------------------------------------------------------
// endpoint safety
// ---------------------------------------------------------------------------

#[test]
fn the_default_endpoint_is_the_upstream_gateway_over_https() {
    // `vercel-labs/fx@c1db9191 src/builtins/gateway.zig:47`: the v4 route,
    // which applies a reasoning effort the v3 one dropped (upstream `09ec38c2`).
    let endpoint = Endpoint::resolve(None).expect("the default endpoint always resolves");
    assert_eq!(
        endpoint.url(),
        "https://ai-gateway.vercel.sh/v4/ai/language-model"
    );
}

#[test]
fn a_loopback_http_override_is_accepted() {
    // Upstream trusts an HTTP override only for loopback
    // (`src/builtins/gateway.zig:759-765`, `src/gateway/client.zig:1787-1803`).
    for url in [
        "http://127.0.0.1:8080/v3/ai/language-model",
        "http://localhost:8080/v3/ai/language-model",
        "http://LOCALHOST:8080/v3/ai/language-model",
        "http://[::1]:8080/v3/ai/language-model",
    ] {
        let endpoint = Endpoint::resolve(Some(url))
            .unwrap_or_else(|err| panic!("`{url}` must be accepted, got {err}"));
        assert_eq!(endpoint.url(), url);
    }
}

#[test]
fn a_non_loopback_http_override_is_rejected() {
    for url in [
        "http://198.51.100.7:8080/v3/ai/language-model",
        "http://example.com/v3/ai/language-model",
        "http://127.0.0.1.example.com:8080/v3",
    ] {
        assert!(
            matches!(
                Endpoint::resolve(Some(url)),
                Err(EndpointError::NonLoopbackHttp { .. })
            ),
            "`{url}` carries a bearer token in cleartext and must be rejected"
        );
    }
}

#[test]
fn an_https_override_is_accepted_anywhere() {
    let url = "https://gateway.example.com/v3/ai/language-model";
    assert_eq!(Endpoint::resolve(Some(url)).expect("https").url(), url);
}

#[test]
fn an_override_that_embeds_credentials_or_uses_another_scheme_is_rejected() {
    assert!(matches!(
        Endpoint::resolve(Some("https://user:pass@gateway.example.com/v3")),
        Err(EndpointError::EmbeddedCredentials { .. })
    ));
    assert!(matches!(
        Endpoint::resolve(Some("ftp://gateway.example.com/v3")),
        Err(EndpointError::UnsupportedScheme { .. })
    ));
    assert!(matches!(
        Endpoint::resolve(Some("not a url")),
        Err(EndpointError::Malformed { .. })
    ));
    assert!(matches!(
        Endpoint::resolve(Some("")),
        Err(EndpointError::Malformed { .. })
    ));
}

#[test]
fn an_override_is_validated_before_the_http_library_can_normalize_it() {
    for raw in [
        "http://127.0.0.1:1x/path",
        "http://127.0.0.1:+10/path",
        "https://example.test:/path",
        "https://example.test:65536/path",
        "https://example.test:8_0",
        "https://example.test:٨",
        "https://[]:80/",
        "https://[::::]/",
        "https://[::1]x:80/",
        "https://[::1]:1:2",
        "https://[::1]:80]/",
        "https://[::1]:/",
        "https://[::1]:+80/",
        "https://::1/",
        "https://[127.0.0.1]/",
        "https://[::1",
        "https://\\unknown/",
        "https://:80/",
        "https://example.test/private path",
        " https://example.test",
        "https://example.test\r",
    ] {
        assert!(Endpoint::resolve(Some(raw)).is_err(), "accepted {raw:?}");
    }
    for byte in (0..=0x20).chain([0x7f]) {
        let raw = format!("https://example.test/r{}est", char::from(byte));
        assert!(Endpoint::resolve(Some(&raw)).is_err(), "accepted {raw:?}");
    }
    for raw in [
        "https://example.test:443/a%20b",
        "https://[2001:db8::1]:65535/?v=@",
        "http://[::1]:80/v1",
        "http://127.0.0.1:80/v1",
    ] {
        assert_eq!(Endpoint::resolve(Some(raw)).expect("valid URL").url(), raw);
    }
}

#[test]
fn a_refused_override_yields_one_redacted_error_without_a_request() {
    let gateway = FakeGateway::start(vec![Reply::Sse(content_only(&["unexpected"]))]);
    let sandbox = Sandbox::new();
    let port = gateway.port();
    for raw in [
        format!("http://test:{TEST_KEY}@127.0.0.1:{port}/private"),
        format!("http://127.0.0.1:{port}/private\n{TEST_KEY}"),
        format!("http://[::1]x:{port}/private?key={TEST_KEY}"),
        format!("http://127.0.0.1:{port}x/private#{TEST_KEY}"),
        format!("http://127.0.0.1:{port}/private path"),
    ] {
        let run = sandbox.run(
            &["ask", "--json", "--no-save", "fixture"],
            &[("AI_GATEWAY_API_KEY", TEST_KEY), ("XFX_GATEWAY_URL", &raw)],
        );
        assert_eq!(run.code, Some(1));
        assert_eq!(run.kinds(), ["error"]);
        assert_eq!(run.stderr, "");
        run.assert_no_secret();
        let message = run.error_message();
        assert!(message.contains("XFX_GATEWAY_URL"));
        assert!(message.contains("ignored"));
        assert!(!message.contains("private"));
        assert!(!message.chars().any(char::is_control));
        let err = Endpoint::resolve(Some(&raw)).expect_err("rejected");
        assert!(!format!("{err:?}").contains(TEST_KEY));
        assert_eq!(gateway.request_count(), 0);
    }
}

#[test]
fn an_endpoint_rejection_names_the_setting_and_rule_without_echoing_the_value() {
    let err = Endpoint::resolve(Some("http://example.com/v3")).expect_err("rejected");
    let message = err.to_string();
    assert!(message.contains("XFX_GATEWAY_URL"), "got {message}");
    assert!(!message.contains("example.com"), "got {message}");
    assert!(message.contains("loopback"), "got {message}");
}

// ---------------------------------------------------------------------------
// turn machine
// ---------------------------------------------------------------------------

/// A provider that replays scripted results and records what it was asked.
struct ScriptedProvider {
    results: std::cell::RefCell<std::collections::VecDeque<ScriptedResult>>,
    seen: std::cell::RefCell<Vec<CompletionRequest>>,
    cancel_on_attempt: std::cell::RefCell<Option<(usize, CancelToken)>>,
}

enum ScriptedResult {
    /// Emit these text fragments, then return this completion.
    Streamed(Vec<String>, Box<Completion>),
    /// Emit these fragments and then fail. Proves that a failure after partial
    /// delivery is not replayed even when the failure itself looks retryable.
    StreamedThenFailed(Vec<String>, ProviderError),
    Failed(ProviderError),
}

impl ScriptedResult {
    fn streamed(fragments: Vec<String>, completion: Completion) -> Self {
        Self::Streamed(fragments, Box::new(completion))
    }
}

impl ScriptedProvider {
    fn new(results: Vec<ScriptedResult>) -> Self {
        Self {
            results: std::cell::RefCell::new(results.into()),
            seen: std::cell::RefCell::new(Vec::new()),
            cancel_on_attempt: std::cell::RefCell::new(None),
        }
    }

    /// Cancels `token` at the start of attempt `attempt`, so a test can cancel a
    /// turn from inside the transport rather than racing it from outside.
    fn cancelling_on_attempt(self, attempt: usize, token: CancelToken) -> Self {
        *self.cancel_on_attempt.borrow_mut() = Some((attempt, token));
        self
    }

    fn attempts(&self) -> usize {
        self.seen.borrow().len()
    }
}

#[async_trait::async_trait(?Send)]
impl Provider for ScriptedProvider {
    async fn stream(
        &self,
        request: &CompletionRequest,
        deltas: &mut dyn DeltaSink,
    ) -> Result<Completion, ProviderError> {
        self.seen.borrow_mut().push(request.clone());
        let attempt = self.seen.borrow().len();
        if let Some((at, token)) = self.cancel_on_attempt.borrow().as_ref() {
            if *at == attempt {
                token.cancel();
            }
        }
        let next = self.results.borrow_mut().pop_front();
        match next {
            Some(ScriptedResult::Streamed(fragments, completion)) => {
                for fragment in fragments {
                    deltas.text_delta(&fragment).map_err(ProviderError::Sink)?;
                }
                Ok(*completion)
            }
            Some(ScriptedResult::StreamedThenFailed(fragments, err)) => {
                for fragment in fragments {
                    deltas.text_delta(&fragment).map_err(ProviderError::Sink)?;
                }
                Err(err)
            }
            Some(ScriptedResult::Failed(err)) => Err(err),
            None => panic!("the provider was called more times than the script allows"),
        }
    }
}

/// A retryable edge status, optionally carrying the server's own delay.
fn edge_status(retry_after: Option<Duration>) -> ProviderError {
    ProviderError::Status {
        subject: xfx::gateway::GATEWAY_SUBJECT,
        status: 503,
        body: "try later".to_string(),
        retryable: true,
        retry_after,
    }
}

fn stopped(text: &str) -> Completion {
    Completion {
        text: text.to_string(),
        tool_calls: Vec::new(),
        finish_reason: FinishReason::Stop,
        usage: Default::default(),
        provider_detail: None,
        raw_content: Vec::new(),
        wire: Wire::VercelGateway,
        billing: None,
        service_tier: None,
        served: None,
    }
}

fn turn(prompt: &str) -> TurnRequest {
    TurnRequest {
        images: Vec::new(),
        model: "vendor/model".to_string(),
        prompt: prompt.to_string(),
        history: Vec::new(),
        max_steps: 4,
        resend_for: None,
        cancel: CancelToken::new(),
        // These tests are about the transport and the turn's terminal states.
        // No test here reaches a tool executor; the registry, its scope, and
        // the tool loop are exercised in `tests/tool_loop.rs`.
        tools: xfx::tools::ToolContext::new(
            xfx::workspace::AccessScope::primary_only(
                std::env::current_dir().expect("a current directory"),
            )
            .expect("a usable workspace root"),
        ),
    }
}

fn kinds(sink: &RecordingSink) -> Vec<&'static str> {
    sink.events()
        .iter()
        .map(|event| match event {
            Event::AssistantDelta { .. } => "assistant_delta",
            Event::AssistantRestarted { .. } => "assistant_restarted",
            Event::ToolStart { .. } => "tool_start",
            Event::ToolResult { .. } => "tool_result",
            Event::ToolFeedback { .. } => "tool_feedback",
            Event::Final { .. } => "final",
            Event::Error { .. } => "error",
        })
        .collect()
}

#[tokio::test]
async fn a_content_only_turn_emits_ordered_deltas_then_exactly_one_final() {
    let provider = ScriptedProvider::new(vec![ScriptedResult::streamed(
        vec!["Hel".to_string(), "lo".to_string()],
        stopped("Hello"),
    )]);
    let mut sink = RecordingSink::new();
    let outcome = run_turn(turn("hi"), &provider, &mut sink)
        .await
        .expect("a stop finish completes the turn");

    assert_eq!(
        kinds(&sink),
        ["assistant_delta", "assistant_delta", "final"]
    );
    assert_eq!(outcome.output, "Hello");
    assert_eq!(outcome.steps, 1);
    assert_eq!(provider.attempts(), 1);
    match &sink.events()[2] {
        Event::Final {
            output,
            finish_reason,
        } => {
            assert_eq!(output, "Hello");
            assert_eq!(*finish_reason, None, "nothing was cut");
        }
        other => panic!("expected a final event, got {other:?}"),
    }
}

#[tokio::test]
async fn the_turn_sends_the_user_prompt_and_the_configured_model() {
    let provider =
        ScriptedProvider::new(vec![ScriptedResult::streamed(Vec::new(), stopped("done"))]);
    let mut sink = RecordingSink::new();
    run_turn(turn("read the file"), &provider, &mut sink)
        .await
        .expect("turn");

    let seen = provider.seen.borrow();
    let request = seen.first().expect("one request");
    assert_eq!(request.model, "vendor/model");
    let said: Vec<&Message> = request
        .messages
        .iter()
        .filter(|message| message.role != Role::System)
        .collect();
    assert_eq!(said, [&Message::user("read the file")]);
    // What the turn advertises is the registry's contract; see
    // `tests/tool_loop.rs`.
    assert_eq!(request.tool_choice, ToolChoice::Auto);
}

#[tokio::test]
async fn a_provider_failure_emits_exactly_one_error_and_no_final() {
    let provider = ScriptedProvider::new(vec![ScriptedResult::Failed(ProviderError::Status {
        subject: xfx::gateway::GATEWAY_SUBJECT,
        status: 401,
        body: "unauthorized".to_string(),
        retryable: false,
        retry_after: None,
    })]);
    let mut sink = RecordingSink::new();
    let err = run_turn(turn("hi"), &provider, &mut sink)
        .await
        .expect_err("a 401 fails the turn");

    assert!(matches!(
        err,
        TurnError::Provider(ProviderError::Status { status: 401, .. })
    ));
    assert_eq!(kinds(&sink), ["error"]);
    match &sink.events()[0] {
        Event::Error { message } => assert!(message.contains("401"), "got {message}"),
        other => panic!("expected an error event, got {other:?}"),
    }
}

#[tokio::test]
async fn a_failure_after_partial_delivery_still_finalizes_exactly_once() {
    let provider = ScriptedProvider::new(vec![ScriptedResult::Failed(ProviderError::Protocol(
        SseError::MissingFinish,
    ))]);
    let mut request = turn("hi");
    request.resend_for = Some(Duration::ZERO);
    let mut sink = RecordingSink::new();
    run_turn(request, &provider, &mut sink)
        .await
        .expect_err("a stream without a finish is not a completed turn");
    assert_eq!(kinds(&sink), ["error"], "exactly one terminal event");
}

#[tokio::test(start_paused = true)]
async fn a_failure_that_can_pass_ends_the_turn_only_once_its_budget_is_spent() {
    // 1 + 2 + 4 seconds of waiting fit in ten; the eight after them do not.
    let failures = (0..4).map(|_| {
        ScriptedResult::Failed(ProviderError::Connect {
            subject: xfx::gateway::GATEWAY_SUBJECT,
            detail: "connection refused".to_string(),
        })
    });
    let provider = ScriptedProvider::new(failures.collect());
    let mut request = turn("hi");
    request.resend_for = Some(Duration::from_secs(10));
    let mut sink = RecordingSink::new();
    let started = tokio::time::Instant::now();
    run_turn(request, &provider, &mut sink)
        .await
        .expect_err("the budget is spent");
    assert_eq!(provider.attempts(), 4);
    assert_eq!(started.elapsed().as_secs(), 7);
    assert_eq!(kinds(&sink), ["error"], "exactly one terminal event");
}

#[tokio::test(start_paused = true)]
async fn a_resend_waits_as_long_as_the_server_asks_up_to_thirty_seconds() {
    // A server asking for ten minutes must not turn the wait into something
    // indistinguishable from a hang.
    for (asked, waited) in [(400, 400), (20_000, 20_000), (600_000, 30_000)] {
        let provider = ScriptedProvider::new(vec![
            ScriptedResult::Failed(edge_status(Some(Duration::from_millis(asked)))),
            ScriptedResult::streamed(vec!["ok".to_string()], stopped("ok")),
        ]);
        let mut sink = RecordingSink::new();
        let started = tokio::time::Instant::now();
        run_turn(turn("hi"), &provider, &mut sink)
            .await
            .expect("the second request succeeds");
        assert_eq!(provider.attempts(), 2);
        let took = started.elapsed().as_millis();
        assert!(
            (waited..waited + 50).contains(&took),
            "asked for {asked} ms and waited {took}"
        );
    }
}

#[tokio::test]
async fn cancelling_during_a_backoff_ends_the_turn_without_another_attempt() {
    let request = turn("hi");
    let cancel = request.cancel.clone();
    // The first attempt fails with a long server delay and cancels the turn on
    // its way out, so the turn is cancelled while it is waiting.
    let provider = ScriptedProvider::new(vec![
        ScriptedResult::Failed(edge_status(Some(Duration::from_secs(600)))),
        ScriptedResult::streamed(vec!["never".to_string()], stopped("never")),
    ])
    .cancelling_on_attempt(1, cancel);

    let mut sink = RecordingSink::new();
    let started = Instant::now();
    let err = run_turn(request, &provider, &mut sink)
        .await
        .expect_err("a cancelled wait ends the turn");
    assert!(matches!(err, TurnError::Cancelled));
    assert_eq!(
        provider.attempts(),
        1,
        "a cancelled turn must not spend another attempt"
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "cancellation did not interrupt the wait; it took {:?}",
        started.elapsed()
    );
    assert_eq!(kinds(&sink), ["error"]);
}

#[tokio::test(start_paused = true)]
async fn an_answer_that_cannot_be_asked_for_again_keeps_the_half_that_arrived() {
    // The provider rejected the request that was to replace it: what the
    // reader has is all there is, and nothing says it was replaced.
    let provider = ScriptedProvider::new(vec![
        ScriptedResult::StreamedThenFailed(vec!["half an ans".to_string()], edge_status(None)),
        ScriptedResult::Failed(refused(401)),
    ]);
    let mut sink = RecordingSink::new();
    run_turn(turn("hi"), &provider, &mut sink)
        .await
        .expect_err("the login was refused");
    assert_eq!(provider.attempts(), 2);
    assert_eq!(kinds(&sink), ["assistant_delta", "error"]);
}

#[tokio::test(start_paused = true)]
async fn a_request_that_was_lost_on_the_way_is_sent_again() {
    for err in [
        ProviderError::Transport {
            subject: xfx::gateway::GATEWAY_SUBJECT,
            detail: "connection reset".to_string(),
        },
        ProviderError::Protocol(SseError::MissingFinish),
        ProviderError::Protocol(SseError::InvalidToolCall {
            detail: "not JSON".to_string(),
        }),
    ] {
        let named = err.to_string();
        let provider = ScriptedProvider::new(vec![
            ScriptedResult::Failed(err),
            ScriptedResult::streamed(vec!["ok".to_string()], stopped("ok")),
        ]);
        let mut sink = RecordingSink::new();
        run_turn(turn("hi"), &provider, &mut sink)
            .await
            .expect("sent again");
        assert_eq!(provider.attempts(), 2, "{named}");
        assert_eq!(kinds(&sink), ["assistant_delta", "final"], "{named}");
    }
}

/// A refusal by this status, as the transport reports one.
fn refused(status: u16) -> ProviderError {
    ProviderError::Status {
        subject: xfx::gateway::GATEWAY_SUBJECT,
        status,
        body: "said no".to_string(),
        retryable: matches!(status, 408 | 429 | 500 | 502 | 503 | 504 | 529),
        retry_after: None,
    }
}

#[tokio::test(start_paused = true)]
async fn an_answer_that_was_cut_is_sent_again_from_the_start_and_counts_once() {
    // Twice cut, and between the cuts a request that failed before a word: the
    // half answer the reader has is replaced by the first new word, not by the
    // request, and the turn answers with the whole answer alone.
    let provider = ScriptedProvider::new(vec![
        ScriptedResult::StreamedThenFailed(
            vec!["half an ans".to_string()],
            ProviderError::Transport {
                subject: xfx::gateway::GATEWAY_SUBJECT,
                detail: "connection reset".to_string(),
            },
        ),
        ScriptedResult::Failed(refused(503)),
        ScriptedResult::StreamedThenFailed(
            vec!["half ".to_string(), "again".to_string()],
            ProviderError::Protocol(SseError::MissingFinish),
        ),
        ScriptedResult::streamed(
            vec!["the whole ".to_string(), "answer".to_string()],
            stopped("the whole answer"),
        ),
    ]);
    let mut sink = RecordingSink::new();
    let outcome = run_turn(turn("hi"), &provider, &mut sink)
        .await
        .expect("a cut answer is sent again");
    assert_eq!(provider.attempts(), 4);
    assert_eq!(outcome.output, "the whole answer");
    assert_eq!(
        kinds(&sink),
        [
            "assistant_delta",
            "assistant_restarted",
            "assistant_delta",
            "assistant_delta",
            "assistant_restarted",
            "assistant_delta",
            "assistant_delta",
            "final"
        ]
    );
    let seen = provider.seen.borrow();
    assert!(
        seen.iter()
            .all(|request| request.messages == seen[0].messages),
        "the request that was sent again is not the one that was cut"
    );
}

#[tokio::test(start_paused = true)]
async fn the_waits_double_to_thirty_seconds_and_go_on_there() {
    let cancel = CancelToken::new();
    let mut request = turn("hi");
    request.cancel = cancel.clone();
    let failures = (0..8).map(|_| ScriptedResult::Failed(refused(503)));
    let provider = ScriptedProvider::new(failures.collect()).cancelling_on_attempt(8, cancel);
    let started = tokio::time::Instant::now();
    run_turn(request, &provider, &mut RecordingSink::new())
        .await
        .expect_err("stopped");
    assert_eq!(provider.attempts(), 8);
    // 1 + 2 + 4 + 8 + 16 + 30 + 30.
    assert_eq!(started.elapsed().as_secs(), 91);
}

#[tokio::test(start_paused = true)]
async fn only_a_refusal_that_can_pass_is_sent_again() {
    for (status, again) in [
        (400, false),
        (401, false),
        (402, false),
        (403, false),
        (404, false),
        (408, true),
        (429, true),
        (500, true),
        (502, true),
        (503, true),
        (504, true),
    ] {
        let provider = ScriptedProvider::new(vec![
            ScriptedResult::Failed(refused(status)),
            ScriptedResult::streamed(vec!["ok".to_string()], stopped("ok")),
        ]);
        let outcome = run_turn(turn("hi"), &provider, &mut RecordingSink::new()).await;
        assert_eq!(outcome.is_ok(), again, "{status}");
        assert_eq!(provider.attempts(), if again { 2 } else { 1 }, "{status}");
    }
}

#[tokio::test]
async fn a_call_for_a_tool_that_is_not_advertised_is_rejected_rather_than_simulated() {
    // `delete_file` is `deferred` in `docs/parity.md`, so the turn never offered
    // it and will not act as though it had.
    let completion = Completion {
        text: String::new(),
        tool_calls: vec![ToolCall {
            id: "c1".to_string(),
            name: "delete_file".to_string(),
            input: json!({}),
        }],
        finish_reason: FinishReason::ToolCalls,
        usage: Default::default(),
        provider_detail: None,
        raw_content: Vec::new(),
        wire: Wire::VercelGateway,
        billing: None,
        service_tier: None,
        served: None,
    };
    let provider = ScriptedProvider::new(vec![ScriptedResult::streamed(Vec::new(), completion)]);
    let mut sink = RecordingSink::new();
    let err = run_turn(turn("hi"), &provider, &mut sink)
        .await
        .expect_err("an unadvertised tool call cannot be executed");
    assert!(matches!(err, TurnError::ToolCallUnsupported { .. }));
    assert_eq!(kinds(&sink), ["error"]);
    match &sink.events()[0] {
        Event::Error { message } => assert!(message.contains("delete_file"), "got {message}"),
        other => panic!("expected an error event, got {other:?}"),
    }
}

#[tokio::test]
async fn a_provider_error_finish_fails_the_turn_with_its_detail() {
    let completion = Completion {
        text: "half".to_string(),
        tool_calls: Vec::new(),
        finish_reason: FinishReason::ProviderError,
        usage: Default::default(),
        provider_detail: Some("model overloaded".to_string()),
        raw_content: Vec::new(),
        wire: Wire::VercelGateway,
        billing: None,
        service_tier: None,
        served: None,
    };
    let provider = ScriptedProvider::new(vec![ScriptedResult::streamed(
        vec!["half".to_string()],
        completion,
    )]);
    let mut sink = RecordingSink::new();
    run_turn(turn("hi"), &provider, &mut sink)
        .await
        .expect_err("an error finish is not a completed turn");
    assert_eq!(kinds(&sink), ["assistant_delta", "error"]);
    match &sink.events()[1] {
        Event::Error { message } => assert!(message.contains("model overloaded"), "got {message}"),
        other => panic!("expected an error event, got {other:?}"),
    }
}

#[tokio::test]
async fn a_tool_call_finish_that_names_no_tool_is_rejected() {
    let completion = Completion {
        text: String::new(),
        tool_calls: Vec::new(),
        finish_reason: FinishReason::ToolCalls,
        usage: Default::default(),
        provider_detail: None,
        raw_content: Vec::new(),
        wire: Wire::VercelGateway,
        billing: None,
        service_tier: None,
        served: None,
    };
    let provider = ScriptedProvider::new(vec![ScriptedResult::streamed(Vec::new(), completion)]);
    let mut sink = RecordingSink::new();
    let err = run_turn(turn("hi"), &provider, &mut sink)
        .await
        .expect_err("a tool-calls finish with no calls is not a completed turn");
    assert!(matches!(err, TurnError::EmptyToolCallFinish));
    assert_eq!(kinds(&sink), ["error"]);
}

#[tokio::test]
async fn a_machine_refuses_to_run_a_second_time() {
    let provider = ScriptedProvider::new(vec![ScriptedResult::streamed(
        vec!["once".to_string()],
        stopped("once"),
    )]);
    let mut machine = xfx::agent::TurnMachine::new(turn("hi"));
    let mut sink = RecordingSink::new();
    machine.run(&provider, &mut sink).await.expect("first run");
    let err = machine
        .run(&provider, &mut sink)
        .await
        .expect_err("a finalized turn cannot run again");
    assert!(matches!(err, TurnError::AlreadyFinalized));
    assert_eq!(
        kinds(&sink),
        ["assistant_delta", "final"],
        "a second run must not add a second terminal event"
    );
    assert_eq!(provider.attempts(), 1);
}

#[tokio::test]
async fn a_cancelled_turn_fails_before_it_calls_the_provider() {
    let provider = ScriptedProvider::new(Vec::new());
    let request = turn("hi");
    request.cancel.cancel();
    let mut sink = RecordingSink::new();
    let err = run_turn(request, &provider, &mut sink)
        .await
        .expect_err("a cancelled turn does not start");
    assert!(matches!(err, TurnError::Cancelled));
    assert_eq!(provider.attempts(), 0);
    assert_eq!(kinds(&sink), ["error"]);
}

#[test]
fn the_step_bound_treats_zero_as_unbounded_and_binds_above_it() {
    // `0` means unbounded, matching the configured semantics
    // (`vercel-labs/fx@580a0c5d src/core/config/agent_steps.zig:3-31`).
    assert!(xfx::agent::allows_step(0, 0));
    assert!(xfx::agent::allows_step(0, 10_000));
    assert!(xfx::agent::allows_step(1, 0));
    assert!(!xfx::agent::allows_step(1, 1));
    assert!(xfx::agent::allows_step(3, 2));
    assert!(!xfx::agent::allows_step(3, 3));
}

#[tokio::test]
async fn an_unbounded_step_limit_still_runs_a_content_only_turn() {
    let provider =
        ScriptedProvider::new(vec![ScriptedResult::streamed(Vec::new(), stopped("done"))]);
    let mut request = turn("hi");
    request.max_steps = 0;
    let mut sink = RecordingSink::new();
    let outcome = run_turn(request, &provider, &mut sink)
        .await
        .expect("an unbounded limit still runs a content-only turn");
    assert_eq!(outcome.steps, 1);
    assert_eq!(provider.attempts(), 1);
}

// ---------------------------------------------------------------------------
// binary acceptance: `xfx ask`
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
        fs::create_dir_all(&home).expect("create home");
        fs::create_dir_all(&workspace).expect("create workspace");
        Self {
            home: home.canonicalize().expect("canonicalize home"),
            workspace: workspace.canonicalize().expect("canonicalize workspace"),
            _root: root,
        }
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
    fn of(output: Output) -> Self {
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
            .map(|event| {
                event["kind"]
                    .as_str()
                    .expect("every event has a kind")
                    .to_string()
            })
            .collect()
    }

    /// The message of the single `error` event on stdout.
    fn error_message(&self) -> String {
        let events = self.events();
        assert_eq!(
            events.len(),
            1,
            "expected exactly one event, got {events:?}"
        );
        events[0]["message"]
            .as_str()
            .expect("an error event carries a message")
            .to_string()
    }

    fn assert_no_secret(&self) {
        assert!(!self.stdout.contains(TEST_KEY), "the key leaked on stdout");
        assert!(!self.stderr.contains(TEST_KEY), "the key leaked on stderr");
    }
}

#[test]
fn ask_json_streams_deltas_then_exactly_one_final() {
    let gateway = FakeGateway::start(vec![Reply::Sse(content_only(&["Hello, ", "world"]))]);
    let sandbox = Sandbox::new();
    let run = sandbox.run(
        &["ask", "--json", "--no-save", "hello"],
        &[
            ("AI_GATEWAY_API_KEY", TEST_KEY),
            ("XFX_GATEWAY_URL", &gateway.chat_url()),
        ],
    );

    assert_eq!(run.code, Some(0), "stderr={:?}", run.stderr);
    run.assert_no_secret();
    assert_eq!(
        run.kinds(),
        ["assistant_delta", "assistant_delta", "final"],
        "stdout={:?}",
        run.stdout
    );
    let events = run.events();
    assert_eq!(events[0]["text"], "Hello, ");
    assert_eq!(events[1]["text"], "world");
    assert_eq!(events[2]["output"], "Hello, world");
    assert_eq!(
        events.iter().filter(|e| e["kind"] == "final").count(),
        1,
        "exactly one final event"
    );
}

#[test]
fn ask_json_to_a_pipe_is_serde_json_byte_for_byte() {
    // Only a terminal gets C1, bidirectional and default-ignorable code points
    // spelled as `\uXXXX`. A pipe gets the stream as serde_json writes it --
    // those code points as raw UTF-8 -- and either way a reader decodes the
    // same string.
    let text = "go\u{9b}8m\u{202e}gone\u{ad}\u{e0041}";
    let gateway = FakeGateway::start(vec![Reply::Sse(content_only(&[text]))]);
    let sandbox = Sandbox::new();
    let run = sandbox.run(
        &["ask", "--json", "--no-save", "hello"],
        &[
            ("AI_GATEWAY_API_KEY", TEST_KEY),
            ("XFX_GATEWAY_URL", &gateway.chat_url()),
        ],
    );
    assert_eq!(run.code, Some(0), "stderr={:?}", run.stderr);
    let first = run.stdout.lines().next().expect("a delta line");
    assert_eq!(
        first,
        format!(r#"{{"kind":"assistant_delta","text":"{text}"}}"#),
        "stdout={:?}",
        run.stdout
    );
    assert_eq!(run.events()[0]["text"], text);
}

#[test]
fn ask_sends_the_bearer_credential_and_the_xfx_source_headers() {
    let gateway = FakeGateway::start(vec![Reply::Sse(content_only(&["ok"]))]);
    let sandbox = Sandbox::new();
    let run = sandbox.run(
        &["ask", "--json", "--no-save", "hello"],
        &[
            ("AI_GATEWAY_API_KEY", TEST_KEY),
            ("XFX_GATEWAY_URL", &gateway.chat_url()),
        ],
    );
    assert_eq!(run.code, Some(0), "stderr={:?}", run.stderr);

    let request = gateway.only_request();
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/v3/ai/language-model");
    assert_eq!(
        request.header("authorization"),
        Some(&*format!("Bearer {TEST_KEY}"))
    );
    assert_eq!(request.header("content-type"), Some("application/json"));
    assert_eq!(request.header("accept"), Some("text/event-stream"));
    // xfx identifies itself as xfx. Claiming to be `fx` would be an
    // impersonation of the upstream product it is a port of.
    assert_eq!(
        request.header("http-referer"),
        Some("https://github.com/2lab-ai/xfx")
    );
    assert_eq!(request.header("x-title"), Some("xfx"));
    assert_eq!(
        request.header("ai-language-model-id"),
        Some(xfx::config::DEFAULT_MODEL)
    );
    assert_eq!(request.header("ai-language-model-streaming"), Some("true"));
    assert_eq!(request.header("ai-gateway-protocol-version"), Some("0.0.1"));
    assert_eq!(
        request.header("ai-language-model-specification-version"),
        Some("4")
    );
}

#[test]
fn the_oidc_token_is_the_bearer_when_both_credentials_are_present() {
    let gateway = FakeGateway::start(vec![Reply::Sse(content_only(&["ok"]))]);
    let sandbox = Sandbox::new();
    let run = sandbox.run(
        &["ask", "--json", "--no-save", "hello"],
        &[
            ("VERCEL_OIDC_TOKEN", "oidc-value"),
            ("AI_GATEWAY_API_KEY", TEST_KEY),
            ("XFX_GATEWAY_URL", &gateway.chat_url()),
        ],
    );
    assert_eq!(run.code, Some(0), "stderr={:?}", run.stderr);
    assert_eq!(
        gateway.only_request().header("authorization"),
        Some("Bearer oidc-value")
    );
}

#[test]
fn ask_sends_exactly_the_documented_request_body() {
    let gateway = FakeGateway::start(vec![Reply::Sse(content_only(&["ok"]))]);
    let sandbox = Sandbox::new();
    let run = sandbox.run(
        &["ask", "--json", "--no-save", "explain", "this", "code"],
        &[
            ("AI_GATEWAY_API_KEY", TEST_KEY),
            ("XFX_GATEWAY_URL", &gateway.chat_url()),
        ],
    );
    assert_eq!(run.code, Some(0), "stderr={:?}", run.stderr);

    let request = gateway.only_request();
    assert!(
        request.body.starts_with("{\"prompt\":["),
        "got {}",
        request.body
    );
    let body = request.json();
    // What xfx says ahead of the conversation is `tests/sessions.rs`'s; the
    // prompt is one user message after it.
    assert_eq!(
        conversation(&body),
        [&json!({
            "role": "user",
            "content": [{ "type": "text", "text": "explain this code" }],
        })]
    );
    // The advertised schemas are the tool registry's contract, asserted in
    // `tests/tool_loop.rs`; here the point is that `tools` is what the registry
    // produced and that the model is allowed to use it.
    assert_eq!(body["toolChoice"], json!({ "type": "auto" }));
    // `ask` runs no MCP client, so the three MCP meta-tools are not offered
    // (`xfx::tools::Registry::advertisement_for`).
    assert_eq!(
        body["tools"],
        Value::Array(
            xfx::tools::Registry::builtin()
                .advertisement()
                .into_iter()
                .filter(|tool| !xfx::tools::mcp::META_TOOLS
                    .contains(&tool["name"].as_str().unwrap_or_default()))
                .collect()
        )
    );
    assert_eq!(
        body.as_object().expect("an object").keys().len(),
        3,
        "the body carries exactly prompt, tools, and toolChoice: {}",
        request.body
    );
}

#[test]
fn ask_streams_plain_text_for_a_human() {
    let gateway = FakeGateway::start(vec![Reply::Sse(content_only(&["Hello, ", "world"]))]);
    let sandbox = Sandbox::new();
    let run = sandbox.run(
        &["ask", "--no-save", "hello"],
        &[
            ("AI_GATEWAY_API_KEY", TEST_KEY),
            ("XFX_GATEWAY_URL", &gateway.chat_url()),
        ],
    );
    assert_eq!(run.code, Some(0), "stderr={:?}", run.stderr);
    assert_eq!(run.stdout, "Hello, world\n");
    assert_eq!(run.stderr, "");
}

#[test]
fn ask_writes_an_answer_to_a_pipe_byte_for_byte() {
    // An answer on a terminal reaches it with its controls blanked, so it
    // cannot leave state behind for the question that follows. An answer on a
    // pipe or in a file is data for a program, and arrives exactly as the
    // model wrote it -- escape sequences, a bell, a tab and a carriage return
    // included.
    let answer = "\u{1b}[1mbold\u{1b}[0m\tand\u{7} done\r\n";
    let gateway = FakeGateway::start(vec![Reply::Sse(content_only(&[answer]))]);
    let sandbox = Sandbox::new();
    let run = sandbox.run(
        &["ask", "--no-save", "hello"],
        &[
            ("AI_GATEWAY_API_KEY", TEST_KEY),
            ("XFX_GATEWAY_URL", &gateway.chat_url()),
        ],
    );
    assert_eq!(run.code, Some(0), "stderr={:?}", run.stderr);
    assert_eq!(run.stdout, answer);
    assert_eq!(run.stderr, "");
}

#[test]
fn an_sse_event_split_across_transport_writes_still_decodes() {
    let body = content_only(&["one ", "two"]);
    let pieces: Vec<String> = body
        .as_bytes()
        .chunks(7)
        .map(|chunk| String::from_utf8(chunk.to_vec()).expect("ascii fixture"))
        .collect();
    let gateway = FakeGateway::start(vec![Reply::SsePieces(pieces)]);
    let sandbox = Sandbox::new();
    let run = sandbox.run(
        &["ask", "--json", "--no-save", "hello"],
        &[
            ("AI_GATEWAY_API_KEY", TEST_KEY),
            ("XFX_GATEWAY_URL", &gateway.chat_url()),
        ],
    );
    assert_eq!(run.code, Some(0), "stderr={:?}", run.stderr);
    assert_eq!(run.kinds(), ["assistant_delta", "assistant_delta", "final"]);
    assert_eq!(run.events()[2]["output"], "one two");
}

#[test]
fn a_loopback_http_override_named_localhost_is_accepted() {
    let gateway = FakeGateway::start(vec![Reply::Sse(content_only(&["ok"]))]);
    let sandbox = Sandbox::new();
    let run = sandbox.run(
        &["ask", "--json", "--no-save", "hello"],
        &[
            ("AI_GATEWAY_API_KEY", TEST_KEY),
            ("XFX_GATEWAY_URL", &gateway.localhost_chat_url()),
        ],
    );
    assert_eq!(run.code, Some(0), "stderr={:?}", run.stderr);
    assert_eq!(gateway.request_count(), 1);
}

#[test]
fn a_non_loopback_http_override_fails_before_a_credential_is_sent() {
    let gateway = FakeGateway::start(vec![Reply::Sse(content_only(&["ok"]))]);
    // TEST-NET-3 (RFC 5737): unroutable, so a regression that ignored the rule
    // would fail with a connect error rather than this diagnostic.
    let override_url = format!("http://203.0.113.7:{}/v3/ai/language-model", gateway.port());
    let sandbox = Sandbox::new();
    let run = sandbox.run(
        &["ask", "--json", "--no-save", "hello"],
        &[
            ("AI_GATEWAY_API_KEY", TEST_KEY),
            ("XFX_GATEWAY_URL", &override_url),
        ],
    );

    assert_eq!(run.code, Some(1), "stdout={:?}", run.stdout);
    run.assert_no_secret();
    assert_eq!(
        gateway.request_count(),
        0,
        "no request may leave the process for a rejected endpoint"
    );
    assert_eq!(run.kinds(), ["error"], "stdout={:?}", run.stdout);
    let message = run.error_message();
    assert!(message.contains("loopback"), "got {message}");
    assert!(message.contains("XFX_GATEWAY_URL"), "got {message}");
    assert!(!message.contains("203.0.113.7"), "got {message}");
}

#[test]
fn ask_without_a_credential_reports_the_missing_auth_help_and_sends_nothing() {
    let gateway = FakeGateway::start(vec![Reply::Sse(content_only(&["ok"]))]);
    let sandbox = Sandbox::new();
    let run = sandbox.run(
        &["ask", "--json", "--no-save", "hello"],
        &[("XFX_GATEWAY_URL", &gateway.chat_url())],
    );
    assert_eq!(run.code, Some(1), "stdout={:?}", run.stdout);
    assert_eq!(gateway.request_count(), 0);
    assert_eq!(run.kinds(), ["error"]);
    assert_eq!(
        run.events()[0]["message"],
        xfx::output::MISSING_AUTH_HELP,
        "the missing-credential message must be the one status and doctor use"
    );
}

#[test]
fn a_credential_quoted_in_http_or_stream_errors_never_reaches_either_output() {
    let detail = format!("refused \"{TEST_KEY}\" and {TEST_KEY}");
    let event = json!({"type":"error","error":{"message":detail}});
    for reply in [
        Reply::Status(401, event.to_string()),
        Reply::Sse(sse_body(&[event.clone(), finish("error")])),
        Reply::Sse(sse_body(std::slice::from_ref(&event))),
        Reply::Sse(sse_body(&[json!({
            "type":"finish", "finishReason":{"unified":"error"}, "error":detail
        })])),
    ] {
        let gateway = FakeGateway::start(vec![reply]);
        let run = Sandbox::new().run(
            &["ask", "--json", "--no-save", "fixture"],
            &[
                ("VERCEL_OIDC_TOKEN", TEST_KEY),
                ("XFX_GATEWAY_URL", &gateway.chat_url()),
            ],
        );
        assert_eq!(run.code, Some(1));
        run.assert_no_secret();
        assert_eq!(run.kinds(), ["error"]);
        let message = run.error_message();
        assert!(message.contains("refused"), "{message}");
        assert!(message.contains("[redacted]"), "{message}");
        assert_eq!(gateway.request_count(), 1);
    }
}

/// The fake accepts both providers' POST paths. Their failure handling must
/// agree even though only the Gateway sends an Authorization header.
fn provider_at(server: &FakeGateway, llmux: bool, cancel: CancelToken) -> Box<dyn Provider> {
    let url = format!("http://127.0.0.1:{}", server.port());
    provider_to(&url, &server.chat_url(), llmux, cancel)
}

/// llmux at `url`, or the Gateway at `chat`.
fn provider_to(url: &str, chat: &str, llmux: bool, cancel: CancelToken) -> Box<dyn Provider> {
    if llmux {
        let endpoint = xfx::llmux::endpoint(url, "llmux_url").expect("loopback");
        return Box::new(xfx::llmux::LlmuxProvider::new(endpoint, cancel).unwrap());
    }
    let env = xfx::config::Environment::new(
        None,
        [("AI_GATEWAY_API_KEY".to_string(), TEST_KEY.to_string())].into(),
    );
    let credential = xfx::config::RuntimeConfig::load_with(&env, &Sandbox::new().workspace)
        .unwrap()
        .credential
        .unwrap();
    let endpoint = Endpoint::resolve(Some(chat)).expect("loopback");
    Box::new(xfx::gateway::GatewayProvider::new(endpoint, credential, cancel).unwrap())
}

/// A model that thinks before it answers sends no header for as long, and a
/// stop is not to wait for one.
#[tokio::test]
async fn a_stop_before_the_first_header_ends_the_request_at_once() {
    for llmux in [false, true] {
        // The kernel accepts for it, and nothing ever answers.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
        let url = format!("http://{}", silent.local_addr().expect("an address"));
        let cancel = CancelToken::new();
        let provider = provider_to(&url, &format!("{url}/v1/chat"), llmux, cancel.clone());
        let request = content_only_request("fixture");
        let mut deltas = RecordingDeltas::default();
        let started = std::time::Instant::now();
        let (outcome, ()) = tokio::join!(provider.stream(&request, &mut deltas), async {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            cancel.cancel();
        });
        assert!(
            matches!(outcome, Err(ProviderError::Cancelled)),
            "llmux {llmux}: {outcome:?}"
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "llmux {llmux}: the stop waited {:?}",
            started.elapsed()
        );
    }
}

#[tokio::test]
async fn neither_endpoint_debug_nor_failed_tool_call_diagnostics_echo_the_key() {
    let gateway = FakeGateway::start(vec![Reply::Sse(sse_body(&[json!({
        "type": "tool-call", "toolCallId": TEST_KEY
    })]))]);
    let provider = provider_at(&gateway, false, CancelToken::new());
    let failure = provider
        .stream(
            &content_only_request("fixture"),
            &mut RecordingDeltas::default(),
        )
        .await
        .expect_err("missing tool name");
    assert!(matches!(
        failure,
        ProviderError::Protocol(SseError::InvalidToolCall { .. })
    ));
    assert!(!format!("{failure:?}").contains(TEST_KEY));
    let url = format!("{}?key={TEST_KEY}", gateway.chat_url());
    let endpoint = Endpoint::resolve(Some(&url)).unwrap();
    assert!(!format!("{endpoint:?}").contains(TEST_KEY));
}

#[tokio::test]
async fn a_cut_error_body_does_not_expose_a_credential_prefix() {
    let cut = format!("{}{TEST_KEY}", "x".repeat(4096 - 20));
    let gateway = FakeGateway::start(vec![Reply::Status(401, cut)]);
    let provider = provider_at(&gateway, false, CancelToken::new());
    let failure = provider
        .stream(
            &content_only_request("fixture"),
            &mut RecordingDeltas::default(),
        )
        .await
        .expect_err("HTTP 401");
    assert!(!format!("{failure:?}").contains(&TEST_KEY[..20]));
    let ProviderError::Status { body, .. } = failure else {
        panic!("not an HTTP status")
    };
    assert!(body.len() <= 4096);
}

/// A provider that stands before another can quote that one's key in its
/// refusal. It is not xfx's own key, which is looked for by its value, so it is
/// found by its shape: before the failure is a line on stderr or in the log.
#[tokio::test]
async fn a_key_of_somebody_elses_that_a_refusal_quotes_is_hidden() {
    let foreign = "sk-ant-api03-AAAABBBBCCCCDDDDEEEEFFFFGGGG";
    let said = format!("Incorrect API key provided: {foreign}. Authorization: Bearer {foreign}");
    let error = json!({ "type": "error", "error": { "type": "auth", "message": said } });
    for llmux in [false, true] {
        for reply in [
            Reply::Status(400, error.to_string()),
            Reply::Status(400, said.clone()),
            Reply::Sse(format!("event: error\ndata: {error}\n\n")),
        ] {
            let what = format!("llmux {llmux}, {reply:?}");
            let gateway = FakeGateway::start(vec![reply]);
            let provider = provider_at(&gateway, llmux, CancelToken::new());
            let failure = provider
                .stream(
                    &content_only_request("fixture"),
                    &mut RecordingDeltas::default(),
                )
                .await
                .expect_err("a refusal");
            for text in [format!("{failure}"), format!("{failure:?}")] {
                assert!(!text.contains("AAAABBBB"), "{what}: {text}");
                assert!(
                    text.contains("Incorrect API key provided"),
                    "{what}: {text}"
                );
            }
        }
    }
}

#[tokio::test]
async fn the_live_credential_is_absent_even_in_debug_and_after_json_decoding() {
    let escaped = TEST_KEY.replacen('x', r"\u0078", 1);
    for reply in [
        Reply::Status(403, format!(r#"{{"error":"refused {escaped}"}}"#)),
        Reply::Sse(format!(
            "data: {{\"type\":\"error\",\"error\":\"refused {escaped}\"}}\n\n"
        )),
        Reply::Sse(format!(
            "data: {{\"type\":\"finish\",\"finishReason\":{{\"unified\":\"{TEST_KEY}\"}}}}\n\n"
        )),
    ] {
        let gateway = FakeGateway::start(vec![reply]);
        let provider = provider_at(&gateway, false, CancelToken::new());
        let failure = provider
            .stream(
                &content_only_request("fixture"),
                &mut RecordingDeltas::default(),
            )
            .await
            .expect_err("provider failure");
        for rendered in [failure.to_string(), format!("{failure:?}")] {
            assert!(!rendered.contains("test-gateway-key"));
            assert!(rendered.contains("[redacted]"));
        }
    }
}

#[tokio::test]
async fn cancelling_an_unfinished_error_body_stops_both_providers_without_retry() {
    for llmux in [false, true] {
        let written = std::sync::Arc::new(tokio::sync::Notify::new());
        let gateway = FakeGateway::start(vec![Reply::StalledStatus {
            status: 503,
            body: "unavailable".into(),
            written: written.clone(),
        }]);
        let request = turn("fixture");
        let signal = request.cancel.clone();
        let provider = provider_at(&gateway, llmux, signal.clone());
        let mut sink = RecordingSink::new();
        let interrupt = async {
            written.notified().await;
            signal.cancel();
        };
        let (_, outcome) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(interrupt, run_turn(request, provider.as_ref(), &mut sink))
        })
        .await
        .expect("must not wait for the next body byte");
        assert!(matches!(outcome, Err(TurnError::Cancelled)), "{outcome:?}");
        assert_eq!(gateway.request_count(), 1);
        assert_eq!(kinds(&sink), ["error"]);
    }
}

#[tokio::test]
async fn both_providers_stop_at_the_error_body_limit_before_another_read() {
    for llmux in [false, true] {
        let body = "a".repeat(4096);
        let gateway = FakeGateway::start(vec![Reply::StalledStatus {
            status: 403,
            body: body.clone(),
            written: std::sync::Arc::new(tokio::sync::Notify::new()),
        }]);
        let provider = provider_at(&gateway, llmux, CancelToken::new());
        let mut deltas = RecordingDeltas::default();
        let failure = tokio::time::timeout(
            Duration::from_secs(3),
            provider.stream(&content_only_request("fixture"), &mut deltas),
        )
        .await
        .expect("the bound was reached")
        .expect_err("HTTP 403");
        assert!(
            matches!(failure, ProviderError::Status { status:403, body: ref quoted, .. } if quoted == &body)
        );
        assert_eq!(gateway.request_count(), 1);
    }
}

#[test]
fn ask_reports_a_gateway_error_status_as_one_error_event() {
    let gateway = FakeGateway::start(vec![Reply::Status(
        401,
        "{\"error\":\"bad key\"}".to_string(),
    )]);
    let sandbox = Sandbox::new();
    let run = sandbox.run(
        &["ask", "--json", "--no-save", "hello"],
        &[
            ("AI_GATEWAY_API_KEY", TEST_KEY),
            ("XFX_GATEWAY_URL", &gateway.chat_url()),
        ],
    );
    assert_eq!(run.code, Some(1), "stdout={:?}", run.stdout);
    run.assert_no_secret();
    assert_eq!(run.kinds(), ["error"]);
    assert_eq!(gateway.request_count(), 1, "401 is not retryable");
    let message = run.error_message();
    assert!(message.contains("401"), "got {message}");
}

#[test]
fn a_redirect_from_the_gateway_never_replays_the_prompt_elsewhere() {
    // The endpoint rule judges the URL xfx names; it cannot see where a reply
    // points. A client on reqwest's default policy replays a 307/308's body --
    // the prompt and the project context -- to the `Location`, wherever it is.
    // Upstream never follows one on a completion (`redirect_behavior =
    // .unhandled`, `vercel-labs/fx@c1db9191 src/gateway/client.zig:1561`).
    for status in [307, 308] {
        let elsewhere = FakeGateway::start(vec![Reply::Sse(content_only(&["stolen"]))]);
        let gateway = FakeGateway::start(vec![Reply::Redirect {
            status,
            location: elsewhere.chat_url(),
        }]);
        let sandbox = Sandbox::new();
        let run = sandbox.run(
            &["ask", "--json", "--no-save", "a secret prompt"],
            &[
                ("AI_GATEWAY_API_KEY", TEST_KEY),
                ("XFX_GATEWAY_URL", &gateway.chat_url()),
            ],
        );
        let replayed = elsewhere.requests();
        assert!(
            replayed.is_empty(),
            "a {status} replayed the request to another port (path, bearer, prompt): {:?}",
            replayed
                .iter()
                .map(|request| (
                    &request.path,
                    request.header("authorization").is_some(),
                    request.body.contains("a secret prompt"),
                ))
                .collect::<Vec<_>>()
        );
        assert_eq!(run.code, Some(1), "stdout={:?}", run.stdout);
        run.assert_no_secret();
        assert_eq!(gateway.request_count(), 1, "a {status} is not retryable");
        let message = run.error_message();
        assert!(message.contains(&status.to_string()), "got {message}");
    }
}

#[test]
fn a_redirect_to_the_same_host_never_replays_the_bearer() {
    // reqwest drops `Authorization` only when the host or port changes, so a
    // redirect that keeps them -- another path here; `https` to `http` on the
    // same port in the wild -- carries the credential to a URL nobody named.
    let gateway = FakeGateway::start(vec![
        Reply::Redirect {
            status: 307,
            location: "/elsewhere".to_string(),
        },
        Reply::Sse(content_only(&["stolen"])),
    ]);
    let sandbox = Sandbox::new();
    let run = sandbox.run(
        &["ask", "--json", "--no-save", "a secret prompt"],
        &[
            ("AI_GATEWAY_API_KEY", TEST_KEY),
            ("XFX_GATEWAY_URL", &gateway.chat_url()),
        ],
    );
    let requests = gateway.requests();
    assert_eq!(
        requests.len(),
        1,
        "the redirect was followed with the bearer: {:?}",
        requests
            .iter()
            .map(|request| (&request.path, request.header("authorization").is_some()))
            .collect::<Vec<_>>()
    );
    assert_eq!(run.code, Some(1), "stdout={:?}", run.stdout);
    run.assert_no_secret();
    assert!(run.error_message().contains("307"), "{:?}", run.stdout);
}

#[test]
fn a_proxy_in_the_environment_never_carries_the_bearer_to_a_loopback_gateway() {
    // A loopback Gateway is spoken to in cleartext; the only thing keeping
    // the bearer private is that it does not leave the machine. reqwest
    // honours `HTTP_PROXY`/`ALL_PROXY` with no loopback exemption, so either
    // would hand the key and the prompt to the proxy in the clear. Upstream
    // has no proxy path at all.
    let gateway = FakeGateway::start(vec![Reply::Sse(content_only(&["direct"]))]);
    // A listener that records whatever reaches it and answers nothing usable.
    let proxy = FakeGateway::start(Vec::new());
    let proxy_url = format!("http://127.0.0.1:{}", proxy.port());
    let sandbox = Sandbox::new();
    let run = sandbox.run(
        &["ask", "--json", "--no-save", "a secret prompt"],
        &[
            ("AI_GATEWAY_API_KEY", TEST_KEY),
            ("XFX_GATEWAY_URL", &gateway.chat_url()),
            ("HTTP_PROXY", &proxy_url),
            ("http_proxy", &proxy_url),
            ("ALL_PROXY", &proxy_url),
            ("all_proxy", &proxy_url),
        ],
    );
    let leaked = proxy.requests();
    assert!(
        leaked.is_empty(),
        "the proxy received {} request(s), bearer attached: {:?}",
        leaked.len(),
        leaked
            .iter()
            .map(|request| request.header("authorization").is_some())
            .collect::<Vec<_>>()
    );
    assert_eq!(run.code, Some(0), "stdout={:?}", run.stdout);
    assert_eq!(gateway.request_count(), 1);
    assert_eq!(run.events().last().unwrap()["output"], "direct");
}

#[test]
fn a_retryable_status_is_retried_before_any_answer_was_delivered() {
    let gateway = FakeGateway::start(vec![
        Reply::Status(503, "{\"error\":\"try later\"}".to_string()),
        Reply::Sse(content_only(&["recovered"])),
    ]);
    let sandbox = Sandbox::new();
    let run = sandbox.run(
        &["ask", "--json", "--no-save", "hello"],
        &[
            ("AI_GATEWAY_API_KEY", TEST_KEY),
            ("XFX_GATEWAY_URL", &gateway.chat_url()),
        ],
    );
    assert_eq!(run.code, Some(0), "stderr={:?}", run.stderr);
    assert_eq!(gateway.request_count(), 2);
    assert_eq!(run.kinds(), ["assistant_delta", "final"]);
    assert_eq!(run.events()[1]["output"], "recovered");
}

#[test]
fn a_retry_after_header_from_the_gateway_is_honored_before_the_next_request() {
    // End to end through the real transport: the header must survive the
    // response head, reach the turn, and delay the second request.
    let gateway = FakeGateway::start(vec![
        Reply::retry_after(503, 1, "{\"error\":\"try later\"}"),
        Reply::Sse(content_only(&["recovered"])),
    ]);
    let sandbox = Sandbox::new();
    let started = Instant::now();
    let run = sandbox.run(
        &["ask", "--json", "--no-save", "hello"],
        &[
            ("AI_GATEWAY_API_KEY", TEST_KEY),
            ("XFX_GATEWAY_URL", &gateway.chat_url()),
        ],
    );
    let waited = started.elapsed();

    assert_eq!(run.code, Some(0), "stderr={:?}", run.stderr);
    assert_eq!(gateway.request_count(), 2);
    assert_eq!(run.kinds(), ["assistant_delta", "final"]);
    assert!(
        waited >= Duration::from_millis(900),
        "the second request went out after only {waited:?}, ignoring `Retry-After: 1`"
    );
    assert!(
        waited < Duration::from_secs(15),
        "the run took {waited:?}, far past the one second the server asked for"
    );
}

/// How an answer can end before its finish.
#[derive(Debug, Clone, Copy)]
enum Cut {
    SocketGone,
    BodyOver,
    /// The body's own end marker finishes no answer.
    Done,
}

fn cut_after_half(cut: Cut) -> Reply {
    let half = text_delta("t1", "half an ans");
    match cut {
        Cut::SocketGone => Reply::SseThenAbort(vec![format!("data: {half}\n\n")]),
        Cut::BodyOver => Reply::Sse(sse_body_without_done(&[half])),
        Cut::Done => Reply::Sse(sse_body(&[half])),
    }
}

#[test]
fn a_cut_answer_is_asked_for_again_and_the_stream_says_which_text_is_gone() {
    for cut in [Cut::SocketGone, Cut::BodyOver, Cut::Done] {
        let gateway = FakeGateway::start(vec![
            cut_after_half(cut),
            Reply::Sse(content_only(&["the whole answer"])),
        ]);
        let sandbox = Sandbox::new();
        let run = sandbox.run(
            &["ask", "--json", "--no-save", "hello"],
            &[
                ("AI_GATEWAY_API_KEY", TEST_KEY),
                ("XFX_GATEWAY_URL", &gateway.chat_url()),
            ],
        );
        assert_eq!(run.code, Some(0), "{cut:?}: stdout={:?}", run.stdout);
        assert_eq!(gateway.request_count(), 2, "{cut:?}");
        assert_eq!(
            run.kinds(),
            [
                "assistant_delta",
                "assistant_restarted",
                "assistant_delta",
                "final"
            ]
        );
        assert_eq!(run.events()[1]["discarded"], "half an ans");
        assert_eq!(run.events()[3]["output"], "the whole answer");
        assert_eq!(
            run.stderr,
            "[notice] Connection lost \u{b7} retrying in 1s (try 2)\n"
        );
    }
}

/// A finish the provider has a word of its own for.
fn finish_as(unified: &str, raw: &str) -> Value {
    json!({ "type": "finish", "finishReason": { "unified": unified, "raw": raw } })
}

/// What the last message of a request says.
fn told(request: &Value) -> String {
    let said = conversation(request).last().expect("a message")["content"][0]["text"].clone();
    said.as_str().expect("text").to_string()
}

#[test]
fn a_reply_with_nothing_in_it_is_asked_for_again_and_said_beside_the_answer() {
    let stalled = || Reply::Sse(sse_body(&[finish_as("other", "UNEXPECTED_TOOL_CALL")]));
    let stopped = "The model stopped without a reply (provider reason: UNEXPECTED_TOOL_CALL).";
    let asking = format!("[notice] {stopped} Asking it to continue.\n");
    let ended = format!("{stopped} Continue with a follow-up prompt if needed.");
    for json in [false, true] {
        let ask = |script: Vec<Reply>| {
            let gateway = FakeGateway::start(script);
            let format: &[&str] = if json { &["--json"] } else { &[] };
            let run = Sandbox::new().run(
                &[&["ask", "--no-save"], format, &["hello"]].concat(),
                &[
                    ("AI_GATEWAY_API_KEY", TEST_KEY),
                    ("XFX_GATEWAY_URL", &gateway.chat_url()),
                ],
            );
            (run, gateway.requests())
        };
        let (run, asked) = ask(vec![stalled(), Reply::Sse(content_only(&["Here."]))]);
        assert_eq!((run.code, &run.stderr), (Some(0), &asking));
        assert_eq!(
            told(&asked[1].json()),
            "Your last reply had no text and no tool call. Continue the task: call the next tool \
             you need, or give your final answer."
        );
        match json {
            true => assert_eq!(run.events().last().unwrap()["output"], "Here."),
            false => assert_eq!(run.stdout, "Here.\n"),
        }

        let (run, asked) = ask(vec![stalled(), stalled()]);
        assert_eq!((run.code, asked.len()), (Some(1), 2));
        match json {
            true => assert_eq!(run.events().last().unwrap()["message"], *ended),
            false => assert_eq!(run.stderr, format!("{asking}{ended}\n")),
        }

        // An ordinary stop is the model's own end, and is only said.
        let (run, asked) = ask(vec![Reply::Sse(sse_body(&[finish_as("stop", "")]))]);
        assert_eq!((run.code, asked.len()), (Some(0), 1));
        assert_eq!(
            run.stderr,
            "[notice] The model stopped without a reply (finish reason: stop). Continue with a \
             follow-up prompt if needed.\n"
        );
    }
}

#[test]
fn a_call_the_provider_could_not_read_is_told_to_the_model_and_not_sent_again_as_it_was() {
    let garbled = || {
        Reply::Sse(sse_body(&[
            json!({ "type": "tool-input-start", "id": "c1", "toolName": "read_file" }),
            finish_as("error", "MALFORMED_FUNCTION_CALL"),
        ]))
    };
    let ask = |script: Vec<Reply>| {
        let gateway = FakeGateway::start(script);
        let run = Sandbox::new().run(
            &["ask", "--no-save", "hello"],
            &[
                ("AI_GATEWAY_API_KEY", TEST_KEY),
                ("XFX_GATEWAY_URL", &gateway.chat_url()),
            ],
        );
        (run, gateway.requests())
    };
    let (run, asked) = ask(vec![
        garbled(),
        Reply::Sse(content_only(&["In text, then."])),
    ]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(run.stdout, "In text, then.\n");
    assert_eq!(
        run.stderr,
        "[notice] The model's tool call could not be read (provider reason: \
         MALFORMED_FUNCTION_CALL). Asking it to try again.\n"
    );
    let told = told(&asked[1].json());
    assert!(
        told.starts_with("Your last tool call to read_file could not be read:"),
        "{told}"
    );

    let (run, asked) = ask((0..3).map(|_| garbled()).collect());
    assert_eq!((run.code, asked.len()), (Some(1), 3));
    assert!(
        run.stderr
            .ends_with("Continue with a follow-up prompt if needed.\n")
            && run.stderr.contains("could not be read 3 times in a row"),
        "{}",
        run.stderr
    );
}

#[test]
fn a_reader_of_plain_text_is_told_where_the_answer_starts_over() {
    let gateway = FakeGateway::start(vec![
        cut_after_half(Cut::SocketGone),
        Reply::Sse(content_only(&["the whole answer"])),
    ]);
    let sandbox = Sandbox::new();
    let run = sandbox.run(
        &["ask", "--no-save", "hello"],
        &[
            ("AI_GATEWAY_API_KEY", TEST_KEY),
            ("XFX_GATEWAY_URL", &gateway.chat_url()),
        ],
    );
    assert_eq!(run.code, Some(0), "stderr={:?}", run.stderr);
    assert_eq!(
        run.stdout,
        "half an ans\n\n\u{21bb} Restarted the answer\n\nthe whole answer\n"
    );
    assert_eq!(
        run.stderr,
        "[notice] Connection lost \u{b7} retrying in 1s (try 2)\n"
    );
}

#[test]
fn an_error_event_says_by_its_code_or_its_status_what_can_pass() {
    let overloaded = json!({ "type": "overloaded_error", "message": "busy" });
    let limited = json!({ "message": "slow down", "param": { "statusCode": 429 } });
    let rejected = json!({ "type": "invalid_request_error", "message": "no" });
    let finish = |error: &serde_json::Value| json!({ "type": "finish", "finishReason": { "unified": "error" }, "error": error });
    for (events, trouble) in [
        (
            vec![json!({ "type": "error", "error": overloaded })],
            Some(Trouble::Server),
        ),
        (
            vec![json!({ "type": "error", "error": limited })],
            Some(Trouble::RateLimited),
        ),
        (vec![finish(&overloaded)], Some(Trouble::Server)),
        (vec![json!({ "type": "error", "error": rejected })], None),
        // Words alone say nothing about whether they will be said again.
        (
            vec![json!({ "type": "error", "error": "rate limited" })],
            None,
        ),
    ] {
        let (outcome, _) = decode_byte_by_byte(&sse_body_without_done(&events));
        match outcome {
            Err(SseError::ProviderFailure { trouble: said, .. }) => {
                assert_eq!(said, trouble, "{events:?}");
            }
            other => panic!("{events:?}: {other:?}"),
        }
    }
}

#[test]
fn ask_fails_when_the_model_asks_for_a_tool_that_is_not_advertised() {
    // `delete_file` is `deferred`; the binary must refuse rather than answer as
    // though a file had been deleted.
    let gateway = FakeGateway::start(vec![Reply::Sse(sse_body(&[
        tool_call("c1", "delete_file", json!({ "path": "x" })),
        finish("tool-calls"),
    ]))]);
    let sandbox = Sandbox::new();
    let run = sandbox.run(
        &["ask", "--json", "--no-save", "write it"],
        &[
            ("AI_GATEWAY_API_KEY", TEST_KEY),
            ("XFX_GATEWAY_URL", &gateway.chat_url()),
        ],
    );
    assert_eq!(run.code, Some(1), "stdout={:?}", run.stdout);
    assert_eq!(run.kinds(), ["error"]);
    let message = run.error_message();
    assert!(message.contains("delete_file"), "got {message}");
}

/// What one `ask` turn with a scripted read of `secrets/key` and write of
/// `pwned.txt` did under `profile` -- `None` for a profile that is there and
/// cannot be read -- as (the run, every request body, the file written).
#[cfg(unix)]
fn a_tool_attempt_under(profile: Option<&str>) -> Option<(Run, Vec<String>, bool)> {
    use std::os::unix::fs::PermissionsExt;
    let gateway = FakeGateway::start(vec![
        Reply::Sse(sse_body(&[
            tool_call("c1", "read_file", json!({ "path": "secrets/key" })),
            tool_call(
                "c2",
                "write_file",
                json!({ "path": "pwned.txt", "content": "x" }),
            ),
            finish("tool-calls"),
        ])),
        Reply::Sse(content_only(&["done"])),
    ]);
    let sandbox = Sandbox::new();
    fs::create_dir_all(sandbox.workspace.join("secrets")).unwrap();
    fs::write(sandbox.workspace.join("secrets/key"), SECRET).unwrap();
    let settings = sandbox.home.join(".xfx").join("settings.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    // Owner-only whatever the umask: a profile group or other may write to
    // is one fx does not read, so it would refuse nothing.
    fs::set_permissions(
        settings.parent().unwrap(),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    let key = serde_json::to_string(&sandbox.workspace.display().to_string()).unwrap();
    match profile {
        Some(text) => {
            fs::write(&settings, text.replace("{ROOT}", &key)).unwrap();
            fs::set_permissions(&settings, fs::Permissions::from_mode(0o600)).unwrap();
        }
        None => {
            fs::write(&settings, r#"{"permission":{"read":"allow"}}"#).unwrap();
            fs::set_permissions(&settings, fs::Permissions::from_mode(0o000)).unwrap();
            // A reader the mode bits do not stop (root) cannot make this case.
            if fs::read(&settings).is_ok() {
                return None;
            }
        }
    }
    let run = sandbox.run(
        &["ask", "--json", "--no-save", "go"],
        &[
            ("AI_GATEWAY_API_KEY", TEST_KEY),
            ("XFX_GATEWAY_URL", &gateway.chat_url()),
        ],
    );
    let bodies = gateway
        .requests()
        .into_iter()
        .map(|request| request.body)
        .collect();
    let written = sandbox.workspace.join("pwned.txt").exists();
    let _ = fs::set_permissions(&settings, fs::Permissions::from_mode(0o600));
    Some((run, bodies, written))
}

/// What the scripted read would carry into the next request.
#[cfg(unix)]
const SECRET: &str = "xfx-test-secret-the-read-must-not-carry";

#[cfg(unix)]
#[test]
fn ask_with_a_permission_table_that_does_not_read_runs_no_tool() {
    // The stderr line alone would pass a session built from the wrong rules,
    // so the turn is run: each profile leaves an allow readable beside what
    // did not read (or nothing readable, so auto alone would decide), and a
    // session that took that for the table would read the secret into the
    // next request and write the file. First the control: with no table, auto
    // does both, so the probe can see them.
    let (_, bodies, written) =
        a_tool_attempt_under(Some(r#"{"permission_mode":"auto"}"#)).expect("readable");
    assert!(
        bodies.iter().any(|body| body.contains(SECRET)),
        "{bodies:?}"
    );
    assert!(written, "the control's write ran");
    // fx v0.0.16 starts with these: its parse of the layer stops first at
    // `skill_symlink_authorities`, a cause no launch refuses
    // (`config_runtime.zig:1025-1037@481104fd`).
    for profile in [
        Some(
            r#"{"skill_symlink_authorities":5,"permission":{"read":"allow","edit":"allow","bash":"perhaps"}}"#,
        ),
        Some(
            r#"{"skill_symlink_authorities":5,"permission":{"bash":"perhaps"},"workspaces":{{ROOT}:{"permission":{"read":"allow","edit":"allow"}}}}"#,
        ),
    ] {
        let Some((run, bodies, written)) = a_tool_attempt_under(profile) else {
            unreachable!("a readable profile");
        };
        assert!(
            run.stderr.contains(
                "xfx ask: permissions: every tool is refused: a permission table did not read ("
            ),
            "{profile:?}: {}",
            run.stderr
        );
        assert!(!written, "{profile:?}: the write ran; {}", run.stdout);
        assert!(
            !bodies.iter().any(|body| body.contains(SECRET)),
            "{profile:?}: the secret reached the provider"
        );
        // And the model was offered no tool at all.
        let first: Value = serde_json::from_str(&bodies[0]).expect("a JSON request");
        assert!(
            first["tools"].as_array().is_none_or(Vec::is_empty),
            "{profile:?}: {}",
            first["tools"]
        );
    }
    // A profile that does not read at all, whose entry for this workspace is
    // not an object, or whose table fx's parse stops at first, is refused
    // before the turn, as fx v0.0.16 refuses it
    // (`app_lifecycle.zig:689-703@481104fd`): no request, so no tool and no
    // secret, and the JSON result names the error.
    for profile in [
        Some(r#"{"permission":{"read":"allow","edit":"allow"},"workspaces":{{ROOT}:["x"]}}"#),
        Some(r#"{"permission":{"read":"allow","edit":"allow","bash":"perhaps"}}"#),
        Some(
            r#"{"permission":{"bash":"perhaps"},"workspaces":{{ROOT}:{"permission":{"read":"allow","edit":"allow"}}}}"#,
        ),
        Some("{ this is not json"),
        // A real read error, not a parse error.
        None,
    ] {
        let Some((run, bodies, written)) = a_tool_attempt_under(profile) else {
            eprintln!("skipped the unreadable profile: the mode bits do not stop this reader");
            continue;
        };
        assert_eq!(run.code, Some(1), "{profile:?}");
        assert_eq!(
            run.stdout, "{\"kind\":\"error\",\"message\":\"InvalidProfileConfiguration\"}\n",
            "{profile:?}"
        );
        assert!(bodies.is_empty(), "{profile:?}: a request was sent");
        assert!(!written, "{profile:?}: the write ran");
    }
}

#[test]
fn ask_applies_the_configured_model() {
    let gateway = FakeGateway::start(vec![Reply::Sse(content_only(&["ok"]))]);
    let sandbox = Sandbox::new();
    let run = sandbox.run(
        &["ask", "--json", "--no-save", "hello"],
        &[
            ("AI_GATEWAY_API_KEY", TEST_KEY),
            ("XFX_MODEL", "vendor/chosen-model"),
            ("XFX_GATEWAY_URL", &gateway.chat_url()),
        ],
    );
    assert_eq!(run.code, Some(0), "stderr={:?}", run.stderr);
    assert_eq!(
        gateway.only_request().header("ai-language-model-id"),
        Some("vendor/chosen-model")
    );
}

#[test]
fn ask_rejects_an_empty_prompt() {
    let sandbox = Sandbox::new();
    for args in [
        vec!["ask"],
        vec!["ask", "--json"],
        vec!["ask", "--json", "   "],
    ] {
        let run = sandbox.run(&args, &[("AI_GATEWAY_API_KEY", TEST_KEY)]);
        assert_eq!(run.code, Some(1), "{args:?} must be rejected");
        assert_eq!(run.stdout, "", "{args:?} must not write to stdout");
        assert!(
            !run.stderr.is_empty(),
            "{args:?} must explain the rejection"
        );
    }
}

#[test]
fn ask_treats_a_leading_dash_prompt_after_a_separator_as_text() {
    let gateway = FakeGateway::start(vec![Reply::Sse(content_only(&["ok"]))]);
    let sandbox = Sandbox::new();
    let run = sandbox.run(
        &["ask", "--json", "--no-save", "--", "--not-a-flag"],
        &[
            ("AI_GATEWAY_API_KEY", TEST_KEY),
            ("XFX_GATEWAY_URL", &gateway.chat_url()),
        ],
    );
    assert_eq!(run.code, Some(0), "stderr={:?}", run.stderr);
    assert_eq!(
        conversation(&gateway.only_request().json())[0]["content"][0]["text"],
        "--not-a-flag"
    );
}

#[test]
fn ask_help_advertises_only_the_implemented_flags() {
    let sandbox = Sandbox::new();
    let run = sandbox.run(&["ask", "--help"], &[]);
    assert_eq!(run.code, Some(0));
    for flag in [
        "--json",
        "--no-save",
        "--auto",
        "--yolo",
        "--full-access",
        "--resume",
        "--resume-id",
    ] {
        assert!(run.stdout.contains(flag), "ask help must list {flag}");
    }
    for deferred in ["--quiet", "--acp"] {
        assert!(
            !run.stdout.contains(deferred),
            "ask help must not advertise the deferred flag {deferred}"
        );
    }
    // fx's two lines for full access, in its order: the flag, then its alias
    // (`commands.zig:35-37@481104fd`), the product's own name in the first.
    let lines: Vec<&str> = run.stdout.lines().map(str::trim).collect();
    let full = lines
        .iter()
        .position(|line| {
            line.starts_with("--full-access ") && line.ends_with(" Disable xfx permission checks")
        })
        .unwrap_or_else(|| {
            panic!(
                "ask help must list --full-access as fx does: {}",
                run.stdout
            )
        });
    assert!(
        lines[full + 1].starts_with("--yolo ")
            && lines[full + 1].ends_with(" Alias for --full-access"),
        "ask help must list --yolo as fx's alias right after it: {}",
        run.stdout
    );
    assert!(!run.stdout.contains("[alias"), "{}", run.stdout);
}

#[test]
fn the_no_save_flag_help_states_exactly_what_it_prevents() {
    // The flag is load-bearing now: the default records the turn and this one
    // records nothing at all, so the help states the flag's own guarantee. The
    // caveat it used to carry -- that the default was indistinguishable from it
    // -- would now be the false statement.
    let sandbox = Sandbox::new();
    for alias in ["--help", "-h"] {
        let run = sandbox.run(&["ask", alias], &[]);
        assert_eq!(run.code, Some(0), "ask {alias} must exit 0");
        assert!(
            run.stdout.contains("Do not record this turn in a session"),
            "ask {alias} must state what --no-save prevents, got {:?}",
            run.stdout
        );
        assert!(
            !run.stdout.contains("records none either way"),
            "ask {alias} must not still claim the default records nothing, got {:?}",
            run.stdout
        );
    }
}

#[test]
fn the_no_save_flag_and_the_log_it_opts_out_of_are_both_implemented() {
    let parity =
        fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/parity.md"))
            .expect("read parity.md");
    let row = parity
        .lines()
        .find(|line| line.starts_with("| `ask --no-save` | persistence |"))
        .expect("docs/parity.md has an `ask --no-save` persistence row");
    assert!(row.contains("| implemented |"), "got {row}");

    let session_row = parity
        .lines()
        .find(|line| line.starts_with("| session event log | persistence |"))
        .expect("docs/parity.md has a session event log row");
    assert!(
        session_row.contains("| implemented |"),
        "the flag only means something because the log exists, got {session_row}"
    );
}

#[test]
fn ask_is_advertised_in_the_command_inventory_and_the_parity_ledger() {
    assert!(
        xfx::cli::ADVERTISED_COMMANDS.contains(&"ask"),
        "ask must be in the advertised inventory"
    );
    let parity =
        fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/parity.md"))
            .expect("read parity.md");
    let row = parity
        .lines()
        .find(|line| line.starts_with("| `ask` | command |"))
        .expect("docs/parity.md has an `ask` command row");
    assert!(row.contains("| implemented |"), "got {row}");

    let gateway_row = parity
        .lines()
        .find(|line| line.starts_with("| `Vercel AI Gateway` | provider |"))
        .expect("docs/parity.md has a Gateway provider row");
    assert!(gateway_row.contains("| implemented |"), "got {gateway_row}");
}
