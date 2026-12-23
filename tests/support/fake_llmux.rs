//! A local stand-in for a llmux daemon, and the Anthropic frames it sends.
//!
//! Two things live here. The frame builders below render the exact
//! `event: <name>\ndata: <json>\n\n` shape a real daemon writes, so a decoder
//! test reads like the wire it is about. The server is a sibling of
//! `fake_gateway`: it binds an ephemeral loopback port, records every request
//! verbatim, and answers by *path* rather than in script order, because
//! `xfx setup llmux` makes two probe requests before it makes any other kind.
//!
//! Nothing here holds or expects a credential. That is the point of the backend
//! under test: a keyless loopback request is what llmux accepts, so a fake that
//! demanded a key would be testing something xfx must never send.

use std::collections::VecDeque;
use std::io::BufReader;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde_json::{json, Value};

use super::fake_gateway::{
    close_cleanly, read_request, write_reply, write_status, CapturedRequest, Reply,
    TITLE_INSTRUCTIONS,
};

/// How long the accept loop waits between shutdown checks.
const ACCEPT_POLL: Duration = Duration::from_millis(5);

/// The path the Anthropic Messages data plane lives at.
const MESSAGES_PATH: &str = "/v1/messages";

/// What a real daemon answers `GET /` with, byte for byte.
///
/// It is the probe's whole identification of llmux: any HTTP server on loopback
/// can answer 200, and only this one answers this word.
pub const ROOT_BODY: &str = "llmux";

/// How the fake answers the two probe endpoints.
struct Probes {
    root: (u16, String),
    catalog: (u16, String),
    /// When set, `GET /models` answers this redirect instead of the catalog.
    catalog_redirect: Option<(u16, String)>,
    /// The path whose answer ends early.
    cut: Option<&'static str>,
}

struct State {
    requests: Mutex<Vec<CapturedRequest>>,
    script: Mutex<VecDeque<Reply>>,
    probes: Mutex<Probes>,
    /// What a session-title request is answered with, or a stream with no
    /// text; and every one received, kept apart from [`Self::requests`] as
    /// [`super::fake_gateway::FakeGateway::with_title`] keeps them.
    title: Mutex<Option<String>>,
    title_requests: Mutex<Vec<CapturedRequest>>,
}

/// A scripted llmux daemon listening on a loopback port.
///
/// Unlike the fake Gateway it answers by **path**, because `xfx setup llmux`
/// probes `GET /` and `GET /models` before anything else happens, and a script
/// keyed by arrival order would make the probe's own requests consume the
/// replies meant for a turn. Only `POST /v1/messages` reads the script.
///
/// Dropping it stops the listener and joins its thread, so a test cannot leak a
/// server into the next test.
pub struct FakeLlmux {
    addr: SocketAddr,
    state: Arc<State>,
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl FakeLlmux {
    /// A healthy daemon that answers `script` on the data plane, in order.
    pub fn start(script: Vec<Reply>) -> Self {
        Self::with_probes(
            script,
            Probes {
                root: (200, ROOT_BODY.to_string()),
                catalog: (
                    200,
                    catalog(&[("claude-fable-5[1m]", &["fable"])]).to_string(),
                ),
                catalog_redirect: None,
                cut: None,
            },
        )
    }

    fn with_probes(script: Vec<Reply>, probes: Probes) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback port");
        let addr = listener.local_addr().expect("resolve local address");
        listener
            .set_nonblocking(true)
            .expect("set the listener non-blocking");

        let state = Arc::new(State {
            requests: Mutex::new(Vec::new()),
            script: Mutex::new(script.into()),
            probes: Mutex::new(probes),
            title: Mutex::new(None),
            title_requests: Mutex::new(Vec::new()),
        });
        let shutdown = Arc::new(AtomicBool::new(false));

        let thread_state = Arc::clone(&state);
        let thread_shutdown = Arc::clone(&shutdown);
        let thread = thread::spawn(move || {
            while !thread_shutdown.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => serve(&thread_state, &thread_shutdown, stream),
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(ACCEPT_POLL);
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            addr,
            state,
            shutdown,
            thread: Some(thread),
        }
    }

    /// Answers `GET /` with something other than the daemon's own word.
    pub fn with_root_body(self, status: u16, body: &str) -> Self {
        self.state.probes.lock().expect("probes lock").root = (status, body.to_string());
        self
    }

    /// Ends `GET /`, or `GET /models` for `catalog`, before the last byte its
    /// head promised: a daemon that restarts under a probe.
    pub fn with_cut_probe(self, catalog: bool) -> Self {
        let mut probes = self.state.probes.lock().expect("probes lock");
        probes.cut = Some(if catalog { "/models" } else { "/" });
        drop(probes);
        self
    }

    /// Answers `GET /models` with this exact document.
    pub fn with_catalog(self, catalog: Value) -> Self {
        self.state.probes.lock().expect("probes lock").catalog = (200, catalog.to_string());
        self
    }

    /// Answers `GET /models` with a status and a raw body.
    pub fn with_catalog_response(self, status: u16, body: &str) -> Self {
        self.state.probes.lock().expect("probes lock").catalog = (status, body.to_string());
        self
    }

    /// Answers `GET /models` with a redirect, which a following client replays to.
    pub fn with_catalog_redirect(self, status: u16, location: &str) -> Self {
        self.state
            .probes
            .lock()
            .expect("probes lock")
            .catalog_redirect = Some((status, location.to_string()));
        self
    }

    /// Answers a session-title request with `title`.
    pub fn with_title(self, title: &str) -> Self {
        *self.state.title.lock().expect("title lock") = Some(title.to_string());
        self
    }

    /// Every session-title request received so far, in arrival order.
    pub fn title_requests(&self) -> Vec<CapturedRequest> {
        self.state
            .title_requests
            .lock()
            .expect("title lock")
            .clone()
    }

    /// The daemon's base URL, which is what `llmux_url` holds.
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.addr.port())
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// Every request received so far, in arrival order.
    pub fn requests(&self) -> Vec<CapturedRequest> {
        self.state.requests.lock().expect("requests lock").clone()
    }

    /// The paths requested, in order: what a probe did before a turn ran.
    pub fn paths(&self) -> Vec<String> {
        self.requests()
            .into_iter()
            .map(|request| request.path)
            .collect()
    }

    /// Every data-plane request, ignoring the probes.
    pub fn message_requests(&self) -> Vec<CapturedRequest> {
        self.requests()
            .into_iter()
            .filter(|request| request.path == MESSAGES_PATH)
            .collect()
    }

    /// The single data-plane request. Panics when the count is not exactly one.
    pub fn only_message_request(&self) -> CapturedRequest {
        let requests = self.message_requests();
        assert_eq!(
            requests.len(),
            1,
            "expected exactly one `{MESSAGES_PATH}` request, got {}",
            requests.len()
        );
        requests.into_iter().next().expect("one request")
    }
}

impl Drop for FakeLlmux {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Reads one request, records it, and answers it by path.
fn serve(state: &Arc<State>, shutdown: &Arc<AtomicBool>, stream: TcpStream) {
    stream
        .set_nonblocking(false)
        .expect("serve each connection in blocking mode");
    stream
        .set_nodelay(true)
        .expect("disable Nagle so a piece is its own packet");
    let mut reader = BufReader::new(stream.try_clone().expect("clone the stream"));

    let Some(request) = read_request(&mut reader) else {
        return;
    };
    if request.path == MESSAGES_PATH && request.body.contains(TITLE_INSTRUCTIONS) {
        let title = state.title.lock().expect("title lock").clone();
        state
            .title_requests
            .lock()
            .expect("title lock")
            .push(request);
        let said: Vec<&str> = title.as_deref().into_iter().collect();
        let mut writer = stream;
        let reply = Reply::Sse(anthropic_answer(&said));
        write_reply(&mut writer, Some(reply), shutdown);
        close_cleanly(&mut writer);
        return;
    }
    state
        .requests
        .lock()
        .expect("requests lock")
        .push(request.clone());

    let mut writer = stream;
    let cut = state.probes.lock().expect("probes lock").cut;
    match request.path.as_str() {
        path if cut == Some(path) => {
            use std::io::Write;
            let _ = writer.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 99\r\n\r\nllm");
        }
        MESSAGES_PATH => {
            let reply = state.script.lock().expect("script lock").pop_front();
            write_reply(&mut writer, reply, shutdown);
        }
        "/" => {
            let (status, body) = state.probes.lock().expect("probes lock").root.clone();
            write_status(&mut writer, status, &[], &body);
        }
        "/models" => {
            let probes = state.probes.lock().expect("probes lock");
            match probes.catalog_redirect.clone() {
                Some((status, location)) => {
                    drop(probes);
                    write_status(
                        &mut writer,
                        status,
                        &[("location".to_string(), location)],
                        "",
                    );
                }
                None => {
                    let (status, body) = probes.catalog.clone();
                    drop(probes);
                    write_status(&mut writer, status, &[], &body);
                }
            }
        }
        _ => write_status(&mut writer, 404, &[], "fake llmux: no such path"),
    }
    close_cleanly(&mut writer);
}

/// A `GET /models` document in the daemon's own shape.
///
/// Every entry gets the same effort list and the same window, which is what the
/// probe and the setup tests need: they are about ids and aliases and do not
/// look at either column.
pub fn catalog(entries: &[(&str, &[&str])]) -> Value {
    let described: Vec<CatalogModel> = entries
        .iter()
        .map(|(id, aliases)| CatalogModel {
            id,
            aliases,
            efforts: &[],
            max_context: Some(200_000),
        })
        .collect();
    described_catalog(&described)
}

/// One row of a `GET /models` document, with the two columns the browser shows.
///
/// `efforts` and `max_context` are what the model catalog UI renders beside a
/// name, and both are genuinely optional on the wire
/// (`2lab-ai/llmux@79f66748656b src/catalog.rs:44-63`: `max_context` is an
/// `Option<u64>` and `efforts` is empty for a model that takes no reasoning
/// field). A fixture that could only produce one shape could not drive the
/// `unknown` and `none` columns the browser has to render for the other.
pub struct CatalogModel<'a> {
    pub id: &'a str,
    pub aliases: &'a [&'a str],
    pub efforts: &'a [&'a str],
    pub max_context: Option<u64>,
}

/// A `GET /models` document whose rows carry their own efforts and window.
pub fn described_catalog(entries: &[CatalogModel<'_>]) -> Value {
    let models: Vec<Value> = entries
        .iter()
        .map(|entry| {
            json!({
                "id": entry.id,
                "name": entry.id,
                "aliases": entry.aliases,
                "group": "anthropic",
                "efforts": entry.efforts,
                // Omitted rather than nulled when there is none: an absent key
                // is what a real daemon sends for a model with no published
                // window, and it is what makes the `unknown` column reachable.
                "max_context": entry.max_context,
            })
        })
        .map(|mut model| {
            if model["max_context"].is_null() {
                model
                    .as_object_mut()
                    .expect("an object")
                    .remove("max_context");
            }
            model
        })
        .collect();
    json!({ "models": models })
}

// ---------------------------------------------------------------------------
// Anthropic SSE body construction
// ---------------------------------------------------------------------------

/// One named SSE frame, in the shape the live daemon writes it.
pub fn anthropic_event(name: &str, payload: Value) -> String {
    format!("event: {name}\ndata: {payload}\n\n")
}

/// The `message_start` frame, which is where the input token count arrives.
pub fn anthropic_start(model: &str, input_tokens: u64) -> String {
    anthropic_event(
        "message_start",
        json!({
            "type": "message_start",
            "message": {
                "id": "msg_fake",
                "type": "message",
                "role": "assistant",
                "model": model,
                "content": [],
                "stop_reason": null,
                "usage": { "input_tokens": input_tokens, "output_tokens": 1 },
            },
        }),
    )
}

/// The `message_delta` frame that names the stop reason and the output tokens.
///
/// This is the frame that decides whether a stream was an answer: `message_stop`
/// says the stream ended, and only this one says why the model stopped.
pub fn anthropic_stop(reason: &str, input_tokens: u64, output_tokens: u64) -> String {
    anthropic_event(
        "message_delta",
        json!({
            "type": "message_delta",
            "delta": { "stop_reason": reason, "stop_sequence": null },
            "usage": { "input_tokens": input_tokens, "output_tokens": output_tokens },
        }),
    )
}

/// One text block: start, one delta per fragment, stop.
pub fn anthropic_text_block(index: u64, fragments: &[&str]) -> String {
    let mut out = anthropic_event(
        "content_block_start",
        json!({
            "type": "content_block_start",
            "index": index,
            "content_block": { "type": "text", "text": "" },
        }),
    );
    for fragment in fragments {
        out.push_str(&anthropic_event(
            "content_block_delta",
            json!({
                "type": "content_block_delta",
                "index": index,
                "delta": { "type": "text_delta", "text": fragment },
            }),
        ));
    }
    out.push_str(&anthropic_event(
        "content_block_stop",
        json!({ "type": "content_block_stop", "index": index }),
    ));
    out
}

/// One `thinking` block: start, thinking deltas, a signature delta, stop.
///
/// The signature is what Anthropic verifies on replay, so a fixture without one
/// would not exercise the thing that actually breaks.
pub fn anthropic_thinking_block(index: u64, thoughts: &[&str], signature: &str) -> String {
    let mut out = anthropic_event(
        "content_block_start",
        json!({
            "type": "content_block_start",
            "index": index,
            "content_block": { "type": "thinking", "thinking": "" },
        }),
    );
    for fragment in thoughts {
        out.push_str(&anthropic_event(
            "content_block_delta",
            json!({
                "type": "content_block_delta",
                "index": index,
                "delta": { "type": "thinking_delta", "thinking": fragment },
            }),
        ));
    }
    out.push_str(&anthropic_event(
        "content_block_delta",
        json!({
            "type": "content_block_delta",
            "index": index,
            "delta": { "type": "signature_delta", "signature": signature },
        }),
    ));
    out.push_str(&anthropic_event(
        "content_block_stop",
        json!({ "type": "content_block_stop", "index": index }),
    ));
    out
}

/// A `redacted_thinking` block, whose payload arrives whole at block start.
pub fn anthropic_redacted_block(index: u64, data: &str) -> String {
    let mut out = anthropic_event(
        "content_block_start",
        json!({
            "type": "content_block_start",
            "index": index,
            "content_block": { "type": "redacted_thinking", "data": data },
        }),
    );
    out.push_str(&anthropic_event(
        "content_block_stop",
        json!({ "type": "content_block_stop", "index": index }),
    ));
    out
}

/// A complete answer that thinks first, then calls a tool -- the shape whose
/// continuation Anthropic rejects if the thinking is not replayed.
pub fn anthropic_thinking_then_tool(
    thoughts: &str,
    signature: &str,
    id: &str,
    name: &str,
    input: &str,
) -> String {
    let mut out = anthropic_start("claude-fake", 3);
    out.push_str(&anthropic_thinking_block(0, &[thoughts], signature));
    out.push_str(&anthropic_tool_block(1, id, name, &[input]));
    out.push_str(&anthropic_stop("tool_use", 3, 5));
    out.push_str(&anthropic_event(
        "message_stop",
        json!({ "type": "message_stop" }),
    ));
    out
}

/// One `tool_use` block whose input arrives as JSON fragments.
pub fn anthropic_tool_block(index: u64, id: &str, name: &str, fragments: &[&str]) -> String {
    let mut out = anthropic_event(
        "content_block_start",
        json!({
            "type": "content_block_start",
            "index": index,
            "content_block": { "type": "tool_use", "id": id, "name": name },
        }),
    );
    for fragment in fragments {
        out.push_str(&anthropic_event(
            "content_block_delta",
            json!({
                "type": "content_block_delta",
                "index": index,
                "delta": { "type": "input_json_delta", "partial_json": fragment },
            }),
        ));
    }
    out.push_str(&anthropic_event(
        "content_block_stop",
        json!({ "type": "content_block_stop", "index": index }),
    ));
    out
}

/// A complete content-only answer, from `message_start` to `message_stop`.
pub fn anthropic_answer(fragments: &[&str]) -> String {
    let mut out = anthropic_start("claude-fake", 3);
    out.push_str(&anthropic_text_block(0, fragments));
    out.push_str(&anthropic_stop("end_turn", 3, 5));
    out.push_str(&anthropic_event(
        "message_stop",
        json!({ "type": "message_stop" }),
    ));
    out
}

/// A complete answer as llmux streams a GPT model's: noughts when the message
/// opens, because the provider has counted nothing yet, and every counter of
/// the prompt -- `fresh`, read from the cache, written to it -- when it closes
/// (`2lab-ai/llmux@152db987 src/provider/responses.rs:589-600`, `:1009-1017`).
pub fn gpt_answer(text: &str, (fresh, read, written): (u64, u64, u64)) -> String {
    let mut out = anthropic_event(
        "message_start",
        json!({
            "type": "message_start",
            "message": {
                "id": "msg_fake",
                "type": "message",
                "role": "assistant",
                "model": "gpt-fake",
                "content": [],
                "stop_reason": null,
                "usage": { "input_tokens": 0, "output_tokens": 0 },
            },
        }),
    );
    out.push_str(&anthropic_text_block(0, &[text]));
    out.push_str(&anthropic_event(
        "message_delta",
        json!({
            "type": "message_delta",
            "delta": { "stop_reason": "end_turn", "stop_sequence": null },
            "usage": {
                "input_tokens": fresh,
                "cache_read_input_tokens": read,
                "cache_creation_input_tokens": written,
                "output_tokens": 5,
            },
        }),
    ));
    out.push_str(&anthropic_event(
        "message_stop",
        json!({ "type": "message_stop" }),
    ));
    out
}

/// A complete answer whose only content is one tool call.
pub fn anthropic_tool_answer(id: &str, name: &str, input: &str) -> String {
    let mut out = anthropic_start("claude-fake", 3);
    out.push_str(&anthropic_tool_block(0, id, name, &[input]));
    out.push_str(&anthropic_stop("tool_use", 3, 5));
    out.push_str(&anthropic_event(
        "message_stop",
        json!({ "type": "message_stop" }),
    ));
    out
}

/// The `error` frame a daemon sends inside a 200 response.
pub fn anthropic_error(message: &str) -> String {
    anthropic_event(
        "error",
        json!({
            "type": "error",
            "error": { "type": "api_error", "message": message },
        }),
    )
}
