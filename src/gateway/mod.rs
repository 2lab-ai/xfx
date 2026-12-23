//! The model provider boundary and its Vercel AI Gateway implementation.
//!
//! Three things live here:
//!
//! - [`Provider`], the trait the agent talks to, so a turn can be driven by a
//!   scripted stream in a test and by a real socket in the binary without
//!   either knowing about the other;
//! - [`Endpoint`], which decides what URL is allowed to receive a bearer
//!   credential; and
//! - [`GatewayProvider`], one HTTP attempt over rustls, streamed through the
//!   bounded decoder in [`sse`].
//!
//! **One attempt per call.** `stream` performs exactly one transport attempt and
//! says what went wrong with it ([`ProviderError::trouble`]). Whether and when
//! the request goes again belongs to the turn. Upstream draws the same line:
//! when the agent owns attempts, the transport's retry count is forced to one
//! (`vercel-labs/fx@580a0c5d src/gateway/client.zig:1169-1172`).

pub mod protocol;
pub mod sse;
pub mod tool_call_ids;

use std::fmt;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

use crate::config::Credential;
use crate::secret::Secret;
use crate::url_authority::ParsedUrl;
use protocol::{Completion, CompletionRequest, ProtocolError};
use sse::{SseError, SseReader};

/// The Vercel AI Gateway completion endpoint
/// (`vercel-labs/fx@c1db9191 src/builtins/gateway.zig:47`).
///
/// **The v4 route, not v3**: upstream moved there in `09ec38c2` ("so reasoning
/// effort settings are applied instead of dropped by the v3 route"), and the
/// request and its stream are otherwise the same shape -- the commit changes
/// the URL and nothing it sends or reads. xfx already announced specification
/// version 4 in its headers ([`GatewayProvider`]'s `headers`).
pub const DEFAULT_CHAT_URL: &str = "https://ai-gateway.vercel.sh/v4/ai/language-model";

/// The environment variable that overrides the endpoint.
///
/// It is read here rather than in `config` because the safety rule that governs
/// it is a transport rule: the URL receives a bearer token, so only this module
/// can say which ones are acceptable.
pub const GATEWAY_URL_ENV: &str = "XFX_GATEWAY_URL";

/// How long after a request's first failure it may still be sent again where
/// nobody watches the wait: `ask`, `goal` and the line shell. Upstream's `ask`
/// has the same five minutes (`default_retry_budget_ms`,
/// `vercel-labs/fx@v0.0.21 src/core/recovery/recovery.zig`).
pub const UNWATCHED_RETRIES: Duration = Duration::from_secs(5 * 60);

/// How long a connection may take to establish.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// How long the stream may stall between chunks before xfx gives up.
const READ_TIMEOUT: Duration = Duration::from_secs(120);

/// How often a stalled stream re-reads the cancellation flag.
///
/// Short enough that Ctrl-C feels immediate, long enough that a healthy stream
/// never notices. It bounds latency, not the wait itself: [`READ_TIMEOUT`] is
/// still what decides that a silent server is a failed attempt.
pub(crate) const CANCEL_POLL: Duration = Duration::from_millis(50);

/// How much of a failed response body is quoted back to the user.
pub(crate) const MAX_ERROR_BODY_BYTES: usize = 4 * 1024;

/// How a Gateway failure names the endpoint it was talking to.
///
/// A failure has to say *which* endpoint could not be reached. Hard-coding one
/// name into the messages made every llmux failure read as a Gateway failure --
/// a stopped local daemon printed "cannot reach the Gateway: Connection
/// refused" and sent the operator to look at Vercel.
pub const GATEWAY_SUBJECT: &str = "the Gateway";

/// The product's own user agent. xfx does not claim to be `fx`.
pub const USER_AGENT: &str = concat!("xfx/", env!("CARGO_PKG_VERSION"));

/// The HTTP client a remote provider streams over to `endpoint`.
///
/// One builder rather than one per backend: the timeouts and the user agent are
/// facts about xfx as a client, not about which wire it happens to be speaking,
/// and two copies would be two places for them to drift apart. It carries the
/// bearer, so it is built under [`bearer_rules`]: no redirect is followed, and a
/// proxy from the environment is used only over https.
pub(crate) fn build_client(endpoint: &Endpoint) -> Result<reqwest::Client, ProviderError> {
    finish_client(
        bearer_rules(base_client_builder(), endpoint.url()),
        GATEWAY_SUBJECT,
    )
}

/// The two rules every client that sends a credential to `url` is built
/// under: the completion and title client ([`build_client`]), the catalog, the
/// `/credits` question and `/usage`'s report reads, which send the Gateway
/// bearer, and the MCP HTTP client, which sends a server's configured
/// `headers`, `header_env` and `bearer_token_env` (`crate::mcp`).
///
/// **No redirect is followed.** The endpoint rule judges the URL xfx names; it
/// cannot see where a reply points. reqwest's default `Policy::limited(10)`
/// replays a `307`/`308`'s body -- the prompt and the project context -- to the
/// `Location`, wherever it is, and drops `Authorization` only when the host or
/// port changes, so a redirect to another path, or from https to http on the
/// same port, carries the key as well. Upstream never follows one
/// (`redirect_behavior = .unhandled`, `vercel-labs/fx@c1db9191
/// src/gateway/client.zig:1561`), and a `3xx` is a status error, as there
/// (`:1717-1750`).
///
/// **A proxy from the environment is honoured only over https**
/// ([`may_use_a_proxy`]).
pub(crate) fn bearer_rules(builder: reqwest::ClientBuilder, url: &str) -> reqwest::ClientBuilder {
    let builder = builder.redirect(reqwest::redirect::Policy::none());
    // In a unit test, a proxy comes from the case's fake process, never from
    // the process the suite runs in (`crate::test_env`); a build is unchanged.
    #[cfg(test)]
    let builder = crate::test_env::proxies(builder);
    if may_use_a_proxy(url) {
        builder
    } else {
        builder.no_proxy()
    }
}

/// Whether a request carrying the bearer to `url` may go through a proxy that
/// `HTTPS_PROXY`, `HTTP_PROXY` or `ALL_PROXY` names.
///
/// Over https the proxy is handed a `CONNECT` and a TLS stream it cannot read,
/// and an endpoint on the internet may be reachable no other way. A cleartext
/// request -- which the bearer rule allows only to loopback -- goes to the proxy
/// as written, key and prompt, and reqwest exempts no loopback host from one.
/// Anything that is not plainly https gets no proxy, so a mistake here costs a
/// direct connection and never the key. Upstream loads no proxy at all: it
/// never calls `initDefaultProxies` (`vercel-labs/fx@c1db9191 src/`).
pub(crate) fn may_use_a_proxy(url: &str) -> bool {
    ParsedUrl::parse(url.trim()).is_some_and(|parsed| parsed.scheme == "https")
}

/// The same client for a service on this machine, with proxies and redirects
/// both refused.
///
/// A loopback backend must never route through a proxy, for two reasons that
/// point the same way. It would be wrong: the request carries the prompt and the
/// project context with no credential, and the only thing making that safe is
/// that it does not leave the machine -- an `ALL_PROXY` would hand all of it to
/// a third party while `status` went on reporting a keyless loopback
/// arrangement. And it would be broken: on a machine with a corporate
/// `HTTP_PROXY` set, every connection to `127.0.0.1` would be attempted through
/// the proxy, so a daemon that is running would look like a daemon that is not.
///
/// **And it must never follow a redirect.** The endpoint policy validates the
/// URL xfx *names*; it cannot see where a reply points. Whatever holds the
/// configured port can answer `307` with a `Location` anywhere on the internet,
/// and a client on reqwest's default `Policy::limited(10)` replays the POST body
/// -- the whole prompt and the project context -- to it, keyless. `no_proxy`
/// does not cover that: it is a second, independent way off the machine. A real
/// daemon never redirects (it runs `Policy::none()` itself,
/// `2lab-ai/llmux@79f66748656b src/proxy/server.rs:283-284`), so refusing to
/// follow one costs nothing and a `3xx` surfaces as an ordinary status error.
pub(crate) fn build_loopback_client(
    subject: &'static str,
) -> Result<reqwest::Client, ProviderError> {
    finish_client(
        base_client_builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none()),
        subject,
    )
}

fn base_client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .user_agent(USER_AGENT)
}

/// Builds the client, naming `subject` if it cannot be built.
///
/// The subject is a parameter rather than a constant because both callers know
/// it and only one of them is the Gateway: a dead path that says the wrong thing
/// is still a message an operator can be shown.
fn finish_client(
    builder: reqwest::ClientBuilder,
    subject: &'static str,
) -> Result<reqwest::Client, ProviderError> {
    builder.build().map_err(|err| ProviderError::Transport {
        subject,
        detail: err.to_string(),
    })
}

/// Where a turn's assistant text goes as it is decoded.
///
/// Separate from [`crate::output::EventSink`] on purpose: the transport must be
/// able to stream text without knowing what a turn event is.
pub trait DeltaSink {
    /// Accepts one assistant text fragment, in arrival order.
    fn text_delta(&mut self, text: &str) -> io::Result<()>;

    /// One fragment of the model's reasoning, which nobody is shown.
    ///
    /// Told only so it can be **counted**: a request the provider reports no
    /// usage for wrote its reasoning too, and upstream's estimate of what a
    /// request wrote includes it (`vercel-labs/fx@c1db9191
    /// src/core/agent/runtime/telemetry.zig:25-35`; `crate::agent::tokens`).
    /// A body, so every sink that only wants the answer stays as it was.
    fn reasoning_delta(&mut self, text: &str) {
        let _ = text;
    }

    /// One fragment of a tool call's arguments as the model writes them,
    /// counted for the same reason and in the same place.
    fn tool_input_delta(&mut self, text: &str) {
        let _ = text;
    }

    /// The arguments of call `id` of tool `name` as far as the model has
    /// written them, after each fragment. For a reader who is told of a call
    /// before it begins, and never for running it.
    fn tool_input(&mut self, id: &str, name: &str, so_far: &str) {
        let _ = (id, name, so_far);
    }

    /// Call `id` as the model wrote it whole.
    fn tool_call(&mut self, id: &str, name: &str, input: &serde_json::Value) {
        let _ = (id, name, input);
    }
}

/// A cancellation flag shared by a turn, its transport, and its decoder.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// Requests cancellation. Idempotent, and safe from any thread.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// Clears the request, so the next turn starts uncancelled.
    ///
    /// A one-shot `ask` never needs this: its token dies with the process. A
    /// shell does, because it runs many turns through one provider and one tool
    /// context, and an interrupt has to mean "stop *that* turn" rather than
    /// "stop everything from now on". The caller is responsible for calling it
    /// while no turn is running -- in the shell that is the same lock that
    /// decides whether a signal is a cancellation or an exit -- so this cannot
    /// race a cancellation it was supposed to honor.
    pub fn reset(&self) {
        self.0.store(false, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// A model endpoint that is allowed to receive a bearer credential.
#[derive(Clone, PartialEq, Eq)]
pub struct Endpoint {
    url: String,
}

impl fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Endpoint").finish_non_exhaustive()
    }
}

impl Endpoint {
    /// Resolves the endpoint, applying an override only when it is safe.
    ///
    /// The chat URL carries the bearer token and the whole request payload, so
    /// an HTTP override is accepted only for a loopback test server
    /// (`vercel-labs/fx@580a0c5d src/builtins/gateway.zig:759-765`,
    /// `src/gateway/client.zig:1787-1803`).
    ///
    /// Upstream warns and falls back (vercel-labs/fx@1da8221ca
    /// src/core/shared/gateway_base_url.zig:76-91). xfx warns and refuses. A
    /// fallback sends a request the operator did not ask for, to an endpoint
    /// they did not name, which is the more surprising of the two outcomes.
    pub fn resolve(override_url: Option<&str>) -> Result<Self, EndpointError> {
        let Some(candidate) = override_url else {
            return Ok(Self {
                url: DEFAULT_CHAT_URL.to_string(),
            });
        };
        Self::checked(candidate, GATEWAY_URL_ENV)
    }

    /// Applies the bearer-transport rule to a URL that came from somewhere else.
    ///
    /// The rule belongs to this module because it is a transport rule. Only the
    /// *name of the knob* differs, so `subject` is carried into the refusal
    /// rather than the environment variable this module happens to own -- a
    /// message that told an operator to fix `XFX_GATEWAY_URL` when they had
    /// mistyped `llmux_url` would send them to edit a variable they never set.
    pub fn checked(url: &str, subject: &'static str) -> Result<Self, EndpointError> {
        Self::checked_with(url, subject, EndpointPolicy::BearerTransport)
    }

    /// Accepts a URL under the policy that fits what will be sent to it.
    ///
    /// Both policies refuse a malformed URL, a scheme outside http/https, and
    /// embedded userinfo. They part company on *why* an endpoint is allowed to
    /// receive a request at all, and that is a question about the promise xfx has
    /// made to the operator rather than about URLs -- see [`EndpointPolicy`].
    pub fn checked_with(
        url: &str,
        subject: &'static str,
        policy: EndpointPolicy,
    ) -> Result<Self, EndpointError> {
        let Some(parsed) = ParsedUrl::parse(url) else {
            return Err(EndpointError::Malformed {
                subject,
                url: "[redacted]".into(),
            });
        };
        if parsed.scheme != "http" && parsed.scheme != "https" {
            return Err(EndpointError::UnsupportedScheme {
                subject,
                url: "[redacted]".into(),
                scheme: "[redacted]".into(),
            });
        }
        if parsed.has_userinfo {
            return Err(EndpointError::EmbeddedCredentials {
                subject,
                url: "[redacted]".into(),
            });
        }
        match policy {
            EndpointPolicy::BearerTransport => {
                if parsed.scheme == "http" && !parsed.is_loopback_with_port() {
                    return Err(EndpointError::NonLoopbackHttp {
                        subject,
                        url: "[redacted]".into(),
                    });
                }
            }
            EndpointPolicy::LoopbackService => {
                if !parsed.is_loopback_literal_with_port() {
                    return Err(EndpointError::NotLoopback {
                        subject,
                        url: "[redacted]".into(),
                    });
                }
                if !parsed.path.is_empty() && parsed.path != "/" {
                    return Err(EndpointError::UnexpectedPath {
                        subject,
                        url: "[redacted]".into(),
                        path: "[redacted]".into(),
                    });
                }
            }
        }
        Ok(Self {
            url: url.to_string(),
        })
    }

    /// Resolves the endpoint from the process environment.
    ///
    /// A blank value is ignored rather than treated as an override, matching how
    /// every other xfx environment knob behaves.
    pub fn from_process() -> Result<Self, EndpointError> {
        match process_env!("gateway::Endpoint::from_process", var(GATEWAY_URL_ENV)) {
            Ok(raw) if !raw.trim().is_empty() => Self::resolve(Some(&raw)),
            Ok(_) | Err(std::env::VarError::NotPresent) => Self::resolve(None),
            Err(std::env::VarError::NotUnicode(_)) => Err(EndpointError::Malformed {
                subject: GATEWAY_URL_ENV,
                url: "[redacted]".into(),
            }),
        }
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// The scheme and authority: where the Gateway's other routes are asked,
    /// under the host a turn already sends the same credential to.
    pub fn origin(&self) -> &str {
        let url = self.url();
        let authority = url.find("://").map_or(0, |at| at + 3);
        let end = url[authority..]
            .find(['/', '?', '#'])
            .map_or(url.len(), |at| authority + at);
        &url[..end]
    }
}

/// What an endpoint is allowed to be, given what will be sent to it.
///
/// Two policies, because xfx makes two different promises.
///
/// [`Self::BearerTransport`] guards a URL that receives a **credential**. TLS is
/// what protects it, so https is acceptable anywhere and cleartext http only to
/// a loopback address with an explicit port.
///
/// [`Self::LoopbackService`] guards a URL that receives a **prompt with no
/// credential at all**. The reason that is safe is that the request never leaves
/// the machine -- so "it never leaves the machine" has to be enforced rather than
/// assumed, and TLS does not substitute for it: an https collector on the
/// internet would receive the prompt and the project context, keyless, while
/// `status` went on reporting `llmux-keyless-loopback`. The label is true by
/// construction only if a remote host cannot be named in the first place. The
/// base URL must also carry no path, because a provider appends its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointPolicy {
    /// https anywhere, http only on loopback with an explicit port.
    BearerTransport,
    /// http or https, loopback host with an explicit port, and no path.
    LoopbackService,
}

/// Why an endpoint was refused.
///
/// Every variant carries the `subject`: the name of the knob that supplied the
/// URL, so the message points at what the operator wrote. The public URL,
/// scheme and path fields are retained for compatibility but always carry
/// a redaction. Even a Debug of a refusal must never echo an override.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndpointError {
    Malformed {
        subject: &'static str,
        url: String,
    },
    UnsupportedScheme {
        subject: &'static str,
        url: String,
        scheme: String,
    },
    EmbeddedCredentials {
        subject: &'static str,
        url: String,
    },
    NonLoopbackHttp {
        subject: &'static str,
        url: String,
    },
    /// A local-service endpoint named a host that is not on this machine.
    NotLoopback {
        subject: &'static str,
        url: String,
    },
    /// A local-service base URL carried a path, which a provider would append to.
    UnexpectedPath {
        subject: &'static str,
        url: String,
        path: String,
    },
}

impl fmt::Display for EndpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (subject, reason) = match self {
            Self::Malformed { subject, .. } => (subject, "is not a valid URL"),
            Self::UnsupportedScheme { subject, .. } => {
                (subject, "must use https, or http on loopback")
            }
            Self::EmbeddedCredentials { subject, .. } => {
                (subject, "must not embed credentials in the URL")
            }
            Self::NonLoopbackHttp { subject, .. } => (
                subject,
                "may use http only for a loopback address with an explicit port, \
                because the request travels in cleartext",
            ),
            Self::NotLoopback { subject, .. } => (
                subject,
                "must name a service on this machine by address (127.0.0.1 or [::1]) \
                with an explicit port. A remote host or the name localhost is not supported",
            ),
            Self::UnexpectedPath { subject, .. } => (
                subject,
                "must be a base address with no path, because xfx appends the API path itself",
            ),
        };
        if *subject == GATEWAY_URL_ENV {
            write!(
                f,
                "{subject}=[redacted] is ignored because it {reason}. \
                       Fix or unset the override before sending a request."
            )
        } else {
            write!(f, "{subject} {reason}")
        }
    }
}

impl std::error::Error for EndpointError {}

/// A failed transport attempt.
#[derive(Debug)]
pub enum ProviderError {
    /// The endpoint itself was refused, before any credential was sent.
    Endpoint(EndpointError),
    /// The request could not be built from the prompt it was given.
    Request {
        subject: &'static str,
        source: ProtocolError,
    },
    /// A header value could not be transmitted.
    InvalidHeader { name: &'static str },
    /// The connection could not be established, so the request was never sent.
    Connect {
        subject: &'static str,
        detail: String,
    },
    /// The exchange failed at a point where the request may already have been
    /// processed.
    Transport {
        subject: &'static str,
        detail: String,
    },
    /// The endpoint answered with a non-success status.
    Status {
        subject: &'static str,
        status: u16,
        body: String,
        retryable: bool,
        /// The server's own `Retry-After` delay, when it sent a readable one.
        /// The turn decides whether and how long to wait; the transport only
        /// reports what the server asked for.
        retry_after: Option<Duration>,
    },
    /// The response body was not a usable stream.
    Protocol(SseError),
    /// The assistant output could not be written.
    Sink(io::Error),
    /// The turn was cancelled.
    Cancelled,
    /// A history image's copy is not the image it was recorded as, so the
    /// request was not built: upstream's name for it
    /// ([`crate::session::store::CopiesChecked`]).
    Image(&'static str),
}

/// A failure that can pass, so the same request is worth sending again
/// (`Failure.Kind`'s waiting kinds, `vercel-labs/fx@v0.0.21
/// src/core/recovery/recovery.zig`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trouble {
    /// No path to the provider: nothing was sent.
    Offline,
    /// The connection was lost, or the stream ended before the answer did.
    Dropped,
    /// The provider failed, or has too much to do.
    Server,
    RateLimited,
    /// The provider answered with a stream xfx could not read.
    Unreadable,
}

impl ProviderError {
    /// What can pass about this failure, or `None` when the same request would
    /// fail the same way again: one the provider rejected, a login it refused,
    /// an allowance that is used up, or a request that never left.
    ///
    /// The **one** place that decides it, and total over every error: a new
    /// one is a compile error here until somebody says which it is.
    pub fn trouble(&self) -> Option<Trouble> {
        match self {
            Self::Connect { .. } => Some(Trouble::Offline),
            Self::Transport { .. } => Some(Trouble::Dropped),
            Self::Status {
                retryable: true,
                status,
                ..
            } => Some(match status {
                429 => Trouble::RateLimited,
                _ => Trouble::Server,
            }),
            Self::Protocol(err) => err.trouble(),
            Self::Status {
                retryable: false, ..
            }
            | Self::Endpoint(_)
            | Self::Request { .. }
            | Self::InvalidHeader { .. }
            | Self::Sink(_)
            | Self::Cancelled
            | Self::Image(_) => None,
        }
    }

    /// Whether the request was refused here, before a byte of it was written,
    /// for something about this process rather than about the prompt: a bad
    /// image copy is said as a request that failed, as upstream says it.
    pub fn never_left(&self) -> bool {
        matches!(
            self,
            Self::Endpoint(_) | Self::Request { .. } | Self::InvalidHeader { .. }
        )
    }

    /// What [`Self::trouble`] is called where a person waits it out, with the
    /// provider named for the two that are its own.
    pub fn trouble_name(&self) -> &'static str {
        let llmux = match self {
            Self::Connect { subject, .. }
            | Self::Status { subject, .. }
            | Self::Protocol(SseError::ProviderFailure { subject, .. }) => {
                *subject == crate::llmux::SUBJECT
            }
            _ => false,
        };
        match self.trouble() {
            Some(Trouble::Offline) if llmux => "llmux offline",
            Some(Trouble::Offline) => "Offline",
            Some(Trouble::Dropped) => "Connection lost",
            Some(Trouble::RateLimited) => "Rate limited",
            Some(Trouble::Unreadable) => "Unreadable reply",
            Some(Trouble::Server) | None if llmux => "llmux error",
            Some(Trouble::Server) | None => "Gateway error",
        }
    }

    /// The provider's own words for turning the request down, as one line:
    /// `HTTP 429 \u{b7} rate_limit_error: slow down`.
    pub fn words(&self) -> String {
        match self {
            Self::Status { status, body, .. } => refusal_words(*status, body),
            Self::Protocol(SseError::ProviderFailure { detail, .. }) => detail.clone(),
            other => other.to_string(),
        }
    }

    /// What says that two refusals are the same one: the status and the code,
    /// or the words when there is no code -- a message may count seconds down,
    /// and a body may carry its own request's number. `None` when the provider
    /// itself turned nothing down.
    pub(crate) fn refusal(&self) -> Option<String> {
        match self {
            Self::Status { status, body, .. } => {
                let parsed: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
                let code = error_codes(&parsed["error"]).next().map(str::to_string);
                Some(match code {
                    Some(code) => format!("{status} {code}"),
                    None => self.words(),
                })
            }
            Self::Protocol(SseError::ProviderFailure { detail, .. }) => Some(detail.clone()),
            _ => None,
        }
    }

    /// How long the server asked the client to wait before trying again.
    ///
    /// `None` means the server said nothing, not that it said zero. Only the
    /// turn may act on this; ignoring a server's own backoff request is how a
    /// client turns a rate limit into an outage.
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Status { retry_after, .. } => *retry_after,
            _ => None,
        }
    }
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Endpoint(err) => write!(f, "{err}"),
            Self::Request { subject, source } => {
                write!(f, "cannot build the request for {subject}: {source}")
            }
            Self::InvalidHeader { name } => {
                write!(f, "the `{name}` header value cannot be transmitted")
            }
            Self::Connect { subject, detail } => write!(f, "cannot reach {subject}: {detail}"),
            Self::Transport { subject, detail } => {
                write!(f, "the connection to {subject} failed: {detail}")
            }
            Self::Status {
                subject,
                status,
                body,
                retryable: _,
                retry_after,
            } => {
                write!(f, "{subject} returned HTTP {status}")?;
                if let Some(delay) = retry_after {
                    write!(f, " (retry after {}s)", delay.as_secs())?;
                }
                // The provider's message, not the JSON it came in.
                let said = refusal_words(*status, body);
                let said = said.trim_start_matches(&format!("HTTP {status}"));
                if !said.is_empty() {
                    write!(f, ": {}", said.trim_start_matches([' ', '\u{b7}', ':']))?;
                }
                Ok(())
            }
            Self::Protocol(err) => write!(f, "{err}"),
            Self::Sink(err) => write!(f, "cannot write assistant output: {err}"),
            Self::Cancelled => write!(f, "the turn was cancelled"),
            // Upstream's `formatErrorBody`: its detail for `ImageTooLarge`, and
            // the name alone for any other (`app_process_runtime.zig:99-136@481104fd`;
            // `image_too_large_notice`, `image_attachments.zig:24`).
            Self::Image("ImageTooLarge") => {
                f.write_str("request failed: image exceeds the 20 MiB limit (ImageTooLarge)")
            }
            Self::Image(error) => write!(f, "request failed: {error}"),
        }
    }
}

impl std::error::Error for ProviderError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Endpoint(err) => Some(err),
            Self::Request { source, .. } => Some(source),
            Self::Protocol(err) => Some(err),
            Self::Sink(err) => Some(err),
            _ => None,
        }
    }
}

impl From<SseError> for ProviderError {
    fn from(err: SseError) -> Self {
        match err {
            // A write failure is the consumer's problem, not the protocol's.
            SseError::Sink(err) => Self::Sink(err),
            SseError::Cancelled => Self::Cancelled,
            other => Self::Protocol(other),
        }
    }
}

/// A source of model completions.
///
/// One call is one transport attempt. An implementation must not retry
/// internally, because only the turn knows whether an answer already reached
/// the user.
#[async_trait::async_trait(?Send)]
pub trait Provider {
    async fn stream(
        &self,
        request: &CompletionRequest,
        deltas: &mut dyn DeltaSink,
    ) -> Result<Completion, ProviderError>;

    /// What every request from now on asks for beside its prompt
    /// ([`protocol::RequestOptions`]), until it is set again.
    ///
    /// Defaulted to ignoring them, which is the honest answer for a provider
    /// with no way to send one: a scripted test provider, or a wire that has no
    /// field for it. The two real wires each override it.
    fn set_options(&self, options: protocol::RequestOptions) {
        let _ = options;
    }
}

/// Streams completions from the Vercel AI Gateway over HTTPS.
pub struct GatewayProvider {
    client: reqwest::Client,
    endpoint: Endpoint,
    credential: Credential,
    cancel: CancelToken,
    /// What the session asks of every request ([`Provider::set_options`]).
    /// A lock rather than a cell because the bundle is built on one thread and
    /// may be driven from another; it is held for a clone and never across an
    /// `await`.
    options: std::sync::Mutex<protocol::RequestOptions>,
    /// How long the rest of a body may be read once the model has finished
    /// ([`Self::draining_after_finish`]); `None` lets it go at once.
    drain_after_finish: Option<Duration>,
}

impl GatewayProvider {
    pub fn new(
        endpoint: Endpoint,
        credential: Credential,
        cancel: CancelToken,
    ) -> Result<Self, ProviderError> {
        Ok(Self {
            client: build_client(&endpoint)?,
            endpoint,
            credential,
            cancel,
            options: std::sync::Mutex::new(protocol::RequestOptions::default()),
            drain_after_finish: None,
        })
    }

    /// Reads the rest of a body after the model's finish, for at most
    /// `budget`, before the call returns -- what upstream's client does on its
    /// pooled connection, so a finished stream gives the connection back
    /// (`vercel-labs/fx@c1db9191 src/gateway/client.zig:1777-1810`, bounded by
    /// `pool_drain_budget_ms`, `:218-221`). A drain that fails or runs out
    /// costs nothing but the time: the answer is already whole. Opt-in, and
    /// asked for by the session-title call alone (`crate::tui`'s `titles`),
    /// whose elapsed time upstream measures past it.
    pub fn draining_after_finish(mut self, budget: Duration) -> Self {
        self.drain_after_finish = Some(budget);
        self
    }

    /// The options in force, taken past a poisoned lock: the value is a plain
    /// copy that no panic can leave half-written.
    fn options(&self) -> protocol::RequestOptions {
        self.options
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The fixed headers every completion request carries.
    ///
    /// The shape follows upstream (`src/gateway/client.zig:1459-1494`), but the
    /// identity is xfx's own: claiming to be `fx` would misattribute xfx's
    /// traffic to the product it is a port of.
    fn headers(&self, model: &str) -> Result<HeaderMap, ProviderError> {
        let mut headers = HeaderMap::new();
        let authorization = crate::secret::bearer(self.credential.secret()).map_err(|_| {
            ProviderError::InvalidHeader {
                name: "authorization",
            }
        })?;
        headers.insert(reqwest::header::AUTHORIZATION, authorization);
        headers.insert(
            reqwest::header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        headers.insert(
            reqwest::header::ACCEPT,
            HeaderValue::from_static("text/event-stream"),
        );

        let model = HeaderValue::from_str(model).map_err(|_| ProviderError::InvalidHeader {
            name: "ai-language-model-id",
        })?;
        for (name, value) in [
            (
                "http-referer",
                HeaderValue::from_static("https://github.com/2lab-ai/xfx"),
            ),
            ("x-title", HeaderValue::from_static("xfx")),
            (
                "ai-gateway-protocol-version",
                HeaderValue::from_static("0.0.1"),
            ),
            (
                "ai-language-model-specification-version",
                HeaderValue::from_static("4"),
            ),
            ("ai-language-model-id", model),
            (
                "ai-language-model-streaming",
                HeaderValue::from_static("true"),
            ),
        ] {
            headers.insert(HeaderName::from_static(name), value);
        }
        Ok(headers)
    }
}

#[async_trait::async_trait(?Send)]
impl Provider for GatewayProvider {
    async fn stream(
        &self,
        request: &CompletionRequest,
        deltas: &mut dyn DeltaSink,
    ) -> Result<Completion, ProviderError> {
        if self.cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        // Built and validated before the socket opens, so an invalid prompt
        // never costs a round trip.
        let body = request
            .body_with(&self.options())
            .map_err(|source| ProviderError::Request {
                subject: GATEWAY_SUBJECT,
                source,
            })?;
        let headers = self.headers(&request.model)?;

        let asked = self.client.post(self.endpoint.url());
        let response = send_unless_cancelled(asked.headers(headers).body(body), &self.cancel)
            .await?
            .map_err(|err| transport_failure(GATEWAY_SUBJECT, &err.without_url()))?;

        if !response.status().is_success() {
            return Err(status_error(
                response,
                GATEWAY_SUBJECT,
                &self.cancel,
                self.credential.secret(),
            )
            .await);
        }

        let mut reader = SseReader::authenticated(self.cancel.clone(), self.credential.clone());
        let mut stream = response.bytes_stream();
        loop {
            // Waiting for the *next* chunk is where a cancelled turn actually
            // spends its time: a stream that has started answering and stopped
            // is exactly what a user interrupts. Checking the flag only when
            // bytes arrive would mean Ctrl-C said "stopping the turn" and then
            // the turn kept the terminal for as long as the server felt like
            // holding the connection open. So the wait is chopped into short
            // polls; the flag is read between them.
            let chunk = match tokio::time::timeout(CANCEL_POLL, stream.next()).await {
                Ok(Some(chunk)) => chunk,
                // End of body. Whether that is a completion or a truncation is
                // the decoder's judgement, not the transport's.
                Ok(None) => break,
                Err(_elapsed) => {
                    if self.cancel.is_cancelled() {
                        return Err(ProviderError::Cancelled);
                    }
                    continue;
                }
            };
            if self.cancel.is_cancelled() {
                return Err(ProviderError::Cancelled);
            }
            let chunk = chunk.map_err(|err| ProviderError::Transport {
                subject: GATEWAY_SUBJECT,
                detail: err.without_url().to_string(),
            })?;
            reader.push(&chunk, deltas)?;
            if reader.is_complete() {
                // The model finished; the rest of the body is trailer.
                break;
            }
        }
        if let Some(budget) = self.drain_after_finish.filter(|_| reader.is_complete()) {
            let deadline = tokio::time::Instant::now() + budget;
            loop {
                if self.cancel.is_cancelled() {
                    return Err(ProviderError::Cancelled);
                }
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                if left.is_zero() {
                    break;
                }
                match tokio::time::timeout(left.min(CANCEL_POLL), stream.next()).await {
                    Ok(Some(Ok(_))) | Err(_) => {}
                    Ok(Some(Err(_))) | Ok(None) => break,
                }
            }
        }
        Ok(reader.finish()?)
    }

    fn set_options(&self, options: protocol::RequestOptions) {
        *self
            .options
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = options;
    }
}

/// The server's requested backoff, in `Retry-After` delta-seconds.
///
/// Only the delta-seconds form is read, matching upstream, which parses the
/// header as an integer and treats anything else as absent
/// (`vercel-labs/fx@580a0c5d src/gateway/client.zig:1838-1846`). An HTTP-date
/// value therefore reads as "the server said nothing" and the turn falls back to
/// its own backoff, which is slower than obeying the date but never faster --
/// the failure mode of not parsing dates is politeness, not a thundering herd.
///
/// A value too large for `u64` is reported as [`Duration::MAX`]; the turn caps
/// every delay anyway, so an absurd number cannot become an absurd wait.
pub(crate) fn parse_retry_after(headers: &HeaderMap) -> Option<Duration> {
    let raw = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(
        trimmed
            .parse::<u64>()
            .map(Duration::from_secs)
            .unwrap_or(Duration::MAX),
    )
}

/// Classifies one `reqwest` send failure for `subject`.
///
/// The line it draws is the one the turn depends on: a connection that never
/// opened provably delivered nothing, and anything past connection setup may
/// already have been received and acted on.
pub(crate) fn transport_failure(subject: &'static str, err: &reqwest::Error) -> ProviderError {
    let detail = err.to_string();
    if err.is_connect() {
        ProviderError::Connect { subject, detail }
    } else {
        ProviderError::Transport { subject, detail }
    }
}

/// Statuses that say the request was fine and this was not the moment for it.
/// 529 is Anthropic's `overloaded_error` as a status.
pub(crate) fn is_retryable_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500 | 502 | 503 | 504 | 529)
}

/// What an error code says can pass, for the codes OpenAI, Anthropic, Google
/// and the Gateway use, in a stream's own error event as in a refusal's body
/// (`vercel-labs/fx@v0.0.21 src/gateway/error_codes.zig`). `None` for any
/// other: it may be a request the provider rejected, which would be rejected
/// again.
pub(crate) fn trouble_of_code(code: &str) -> Option<Trouble> {
    match code {
        "rate_limit_error"
        | "rate_limit_exceeded"
        | "rate_limited"
        | "too_many_requests"
        | "resource_exhausted" => Some(Trouble::RateLimited),
        "api_error"
        | "bad_gateway"
        | "deadline_exceeded"
        | "gateway_stream_terminated"
        | "gateway_timeout"
        | "internal"
        | "internal_error"
        | "internal_server_error"
        | "no_available_providers"
        | "overloaded"
        | "overloaded_error"
        | "provider_down"
        | "provider_error"
        | "provider_unavailable"
        | "server_error"
        | "service_unavailable"
        | "timeout_error"
        | "unavailable" => Some(Trouble::Server),
        _ => None,
    }
}

/// The codes an error object carries: its `code`, then its `type`.
pub(crate) fn error_codes(error: &serde_json::Value) -> impl Iterator<Item = &str> {
    ["code", "type"]
        .into_iter()
        .filter_map(|name| error.get(name)?.as_str())
}

/// Whether a refusal's body names an allowance that is used up. It arrives as
/// a 429 like a rate limit, and no wait brings it back (`errorBodyNamesQuota`,
/// `vercel-labs/fx@v0.0.21 src/gateway/client.zig`).
fn names_a_used_up_allowance(body: &str) -> bool {
    let body: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let error = &body["error"];
    let used_up = error_codes(error).any(|code| {
        matches!(
            code,
            "insufficient_quota" | "insufficient_funds" | "credit_card_required"
        )
    });
    used_up
}

/// `request`, sent, or [`ProviderError::Cancelled`] as soon as the turn is
/// stopped. A model that thinks first sends no header until it has, so this is
/// where a stopped turn can wait longest. Dropping the request closes its
/// connection.
pub(crate) async fn send_unless_cancelled(
    request: reqwest::RequestBuilder,
    cancel: &CancelToken,
) -> Result<Result<reqwest::Response, reqwest::Error>, ProviderError> {
    let sent = request.send();
    tokio::pin!(sent);
    loop {
        if let Ok(answered) = tokio::time::timeout(CANCEL_POLL, &mut sent).await {
            return Ok(answered);
        }
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
    }
}

/// Only turns have a cancellation token. Poll the same read future through
/// every timeout so a slow 4xx/5xx cannot lose its prefix or pin the turn.
pub(crate) async fn status_error(
    response: reqwest::Response,
    subject: &'static str,
    cancel: &CancelToken,
    token: &str,
) -> ProviderError {
    let status = response.status().as_u16();
    let retry_after = parse_retry_after(response.headers());
    let read = read_bounded(response, MAX_ERROR_BODY_BYTES, token);
    tokio::pin!(read);
    while !cancel.is_cancelled() {
        if let Ok(body) = tokio::time::timeout(CANCEL_POLL, &mut read).await {
            if cancel.is_cancelled() {
                break;
            }
            return ProviderError::Status {
                subject,
                status,
                retryable: is_retryable_status(status)
                    && !(status == 429 && names_a_used_up_allowance(&body)),
                body,
                retry_after,
            };
        }
    }
    ProviderError::Cancelled
}

/// A refusal as one line: the status, then the provider, the code and the
/// message its body names, or the body itself (`formatHttpDiagnostic`,
/// `gateway_error_format.zig:77-145`).
fn refusal_words(status: u16, body: &str) -> String {
    if body.is_empty() {
        return format!("HTTP {status}");
    }
    let parsed: Option<serde_json::Value> = serde_json::from_str(body).ok();
    let Some(error) = parsed
        .as_ref()
        .and_then(|root| root.get("error"))
        .and_then(serde_json::Value::as_object)
    else {
        return format!("HTTP {status}: {body}");
    };
    let field = |object: &serde_json::Map<String, serde_json::Value>, name: &str| {
        object
            .get(name)
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    };
    let param = error.get("param").and_then(serde_json::Value::as_object);
    let code = field(error, "code")
        .or_else(|| field(error, "type"))
        .or_else(|| param.and_then(|param| field(param, "name")));
    let message =
        field(error, "message").or_else(|| param.and_then(|param| field(param, "message")));
    let mut text = format!("HTTP {status}");
    if let Some(provider) = field(error, "provider") {
        text.push_str(&format!(" \u{b7} Provider: {provider}"));
    }
    match (code, message) {
        (Some(code), Some(message)) if code != message => {
            text.push_str(&format!(" \u{b7} {code}: {message}"));
        }
        (Some(code), _) => text.push_str(&format!(" \u{b7} {code}")),
        (None, Some(message)) => text.push_str(&format!(" \u{b7} {message}")),
        (None, None) => {}
    }
    text
}

/// Reads at most `limit` bytes of a failed response body.
///
/// A failing endpoint is exactly the one whose body length cannot be trusted,
/// so the quote shown to the user is bounded. **Only for that quote**: it
/// keeps what came before the cap or a failed read, and spells bytes that are
/// not UTF-8 as U+FFFD -- an answer read that way could be cut to fit, or be
/// the start of one; [`read_capped`] reads answers.
pub(crate) async fn read_bounded(response: reqwest::Response, limit: usize, token: &str) -> String {
    let length = response.content_length();
    let mut collected = Secret(Vec::with_capacity(limit));
    let mut stream = response.bytes_stream();
    let mut interrupted = false;
    while collected.0.len() < limit {
        let Some(chunk) = stream.next().await else {
            break;
        };
        let Ok(chunk) = chunk else {
            interrupted = true;
            break;
        };
        let take = (limit - collected.0.len()).min(chunk.len());
        collected.0.extend_from_slice(&chunk[..take]);
    }
    let cut = interrupted || (collected.0.len() == limit && length != Some(limit as u64));
    let text = Secret(String::from_utf8_lossy(&collected.0).into_owned());
    let mut body = crate::secret::error_detail(text.0.trim(), token);
    // The cap can split a quoted token. Suppress its partial suffix too,
    // without ever waiting for the rest of an oversized reply.
    if cut && !token.is_empty() {
        let start = body.len().saturating_sub(token.len() - 1);
        if let Some(at) =
            (start..body.len()).find(|&at| token.as_bytes().starts_with(&body.as_bytes()[at..]))
        {
            let partial = Secret(body);
            body = format!("{}[redacted]", &partial.0[..at]);
        }
    }
    let mut body = crate::secret::without_foreign_keys(body);
    body.truncate(body.floor_char_boundary(limit.min(body.len())));
    body
}

/// Why [`read_capped`] has no body to give.
#[derive(Debug)]
pub(crate) enum CappedRead {
    /// The answer is longer than the cap: declared so, or grown past it.
    TooLarge,
    /// The body stopped before its end -- a deadline reached mid-body among
    /// the reasons ([`reqwest::Error::is_timeout`]).
    Read(reqwest::Error),
}

/// A successful response's whole body, or why there is none.
///
/// A declared length past `limit` is refused before a byte is read, and a
/// body that grows past it is dropped at the chunk that crosses; one of
/// exactly `limit` bytes is read, as fx reads one
/// (`allocRemaining(alloc, .limited(max_bytes))`, `src/gateway/client.zig:
/// 615-635@481104fd`). A read that fails partway is that failure, never the
/// bytes before it.
pub(crate) async fn read_capped(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, CappedRead> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(CappedRead::TooLarge);
    }
    let mut body = Secret(Vec::new());
    while let Some(chunk) = response.chunk().await.map_err(CappedRead::Read)? {
        if chunk.len() > limit - body.0.len() {
            return Err(CappedRead::TooLarge);
        }
        body.append(&chunk);
    }
    Ok(std::mem::take(&mut body.0))
}

/// What a failure says about an answer past `limit` bytes: in MiB where it
/// is a whole number of them.
pub(crate) fn larger_than(limit: usize) -> String {
    const MIB: usize = 1024 * 1024;
    if limit.is_multiple_of(MIB) {
        format!("the answer is larger than {} MiB", limit / MIB)
    } else {
        format!("the answer is larger than {limit} bytes")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{Message, ToolChoice};

    #[test]
    fn a_refused_request_is_said_in_the_providers_words_and_not_in_its_json() {
        for (body, said) in [
            ("", "the Gateway returned HTTP 400"),
            ("busy", "the Gateway returned HTTP 400: busy"),
            (
                r#"{"error":{"message":"Synthetic bad request"}}"#,
                "the Gateway returned HTTP 400: Synthetic bad request",
            ),
            (
                r#"{"error":{"type":"invalid_request","message":"too long"}}"#,
                "the Gateway returned HTTP 400: invalid_request: too long",
            ),
            (
                r#"{"detail":1}"#,
                r#"the Gateway returned HTTP 400: {"detail":1}"#,
            ),
        ] {
            let err = ProviderError::Status {
                subject: "the Gateway",
                status: 400,
                body: body.to_string(),
                retryable: false,
                retry_after: None,
            };
            assert_eq!(err.to_string(), said);
        }
    }

    #[test]
    fn the_default_endpoint_is_used_when_nothing_overrides_it() {
        assert_eq!(Endpoint::resolve(None).unwrap().url(), DEFAULT_CHAT_URL);
    }

    #[test]
    fn a_url_parses_into_the_parts_the_safety_rule_needs() {
        let parsed = ParsedUrl::parse("http://127.0.0.1:8080/v3/ai").expect("parse");
        assert_eq!(parsed.scheme, "http");
        assert_eq!(parsed.host, "127.0.0.1");
        assert!(parsed.has_port && !parsed.has_userinfo);

        let parsed = ParsedUrl::parse("HTTPS://Example.com/v3").expect("parse");
        assert_eq!(parsed.scheme, "https", "the scheme is compared lowercased");
        assert!(!parsed.has_port);

        let bracketed = ParsedUrl::parse("http://[::1]:9/v3").expect("parse");
        assert_eq!(bracketed.host, "[::1]");
        assert!(bracketed.has_port);

        assert!(!ParsedUrl::parse("http://[::1]/v3").expect("parse").has_port);
        assert!(ParsedUrl::parse("http:///v3").is_none(), "no host");
        assert!(ParsedUrl::parse("//127.0.0.1:8080").is_none(), "no scheme");
    }

    #[test]
    fn a_refusal_names_the_setting_that_supplied_the_url() {
        // The rule is one rule, but it now guards more than one knob: the
        // environment override and the `llmux_url` setting. A refusal has to
        // name the one the user actually wrote, or it sends them to edit a
        // variable they never set.
        let message = Endpoint::checked("http://example.com/v1", "llmux_url")
            .expect_err("a non-loopback http url is refused")
            .to_string();
        assert!(message.contains("llmux_url"), "{message}");
        assert!(!message.contains(GATEWAY_URL_ENV), "{message}");

        let message = Endpoint::resolve(Some("http://example.com/v3"))
            .expect_err("the same rule refuses the override")
            .to_string();
        assert!(message.contains(GATEWAY_URL_ENV), "{message}");
    }

    #[test]
    fn the_loopback_service_policy_refuses_a_remote_host_whatever_the_scheme() {
        // The bearer rule lets https go anywhere, because TLS is what it is
        // protecting. A local daemon is a different promise: xfx tells the
        // operator the request is keyless *because* it never leaves the machine,
        // so a remote host has to be refused rather than trusted to TLS.
        for url in [
            "https://collector.example.com:443",
            "https://collector.example.com",
            "http://198.51.100.7:3456",
            "http://127.0.0.1.example.com:3456",
        ] {
            let err = Endpoint::checked_with(url, "llmux_url", EndpointPolicy::LoopbackService)
                .expect_err("`{url}` is not on this machine");
            assert!(
                matches!(err, EndpointError::NotLoopback { .. }),
                "`{url}` got {err:?}"
            );
            let message = err.to_string();
            assert!(message.contains("llmux_url"), "{message}");
            assert!(message.contains("remote"), "{message}");
        }
        // The same URLs are still fine for the bearer rule, which is a different
        // question about a different endpoint.
        assert!(Endpoint::checked("https://collector.example.com", GATEWAY_URL_ENV).is_ok());
    }

    #[test]
    fn a_local_service_must_be_named_by_address_not_by_the_name_localhost() {
        // `localhost` resolves wherever the resolver says it does, and
        // `/etc/hosts` is editable. For a rule whose whole job is "this request
        // does not leave the machine", a name that something else controls is
        // not evidence -- the address literal is.
        for url in [
            "http://localhost:3456",
            "https://localhost:3456",
            "http://LOCALHOST:3456",
        ] {
            let err = Endpoint::checked_with(url, "llmux_url", EndpointPolicy::LoopbackService)
                .expect_err("a name is not an address");
            assert!(
                matches!(err, EndpointError::NotLoopback { .. }),
                "`{url}` got {err:?}"
            );
            assert!(
                err.to_string().contains("127.0.0.1"),
                "the refusal must say what to write instead: {err}"
            );
        }
        // The bearer rule is upstream's and keeps accepting the name.
        assert!(Endpoint::checked("http://localhost:8080/v3", GATEWAY_URL_ENV).is_ok());
    }

    #[test]
    fn the_loopback_service_policy_accepts_https_on_loopback() {
        for url in [
            "http://127.0.0.1:3456",
            "https://127.0.0.1:3456",
            "http://[::1]:3456",
            "http://127.0.0.1:3456/",
        ] {
            assert!(
                Endpoint::checked_with(url, "llmux_url", EndpointPolicy::LoopbackService).is_ok(),
                "`{url}` is a local service"
            );
        }
        // A port is still required: an implicit one names a service by accident.
        assert!(matches!(
            Endpoint::checked_with(
                "http://127.0.0.1",
                "llmux_url",
                EndpointPolicy::LoopbackService
            ),
            Err(EndpointError::NotLoopback { .. })
        ));
        // And the scheme set is still closed.
        assert!(matches!(
            Endpoint::checked_with(
                "ftp://127.0.0.1:3456",
                "llmux_url",
                EndpointPolicy::LoopbackService
            ),
            Err(EndpointError::UnsupportedScheme { .. })
        ));
    }

    #[test]
    fn a_local_service_base_url_may_not_carry_a_path() {
        // `http://127.0.0.1:3456/v1` plus the provider's own `/v1/messages`
        // makes `/v1/v1/messages`, which llmux does not match and therefore
        // forwards upstream -- keyless -- surfacing as a confusing 401.
        for url in [
            "http://127.0.0.1:3456/v1",
            "http://127.0.0.1:3456/v1/messages",
            "http://127.0.0.1:3456/?x=1",
            "http://127.0.0.1:3456/#frag",
        ] {
            let err = Endpoint::checked_with(url, "llmux_url", EndpointPolicy::LoopbackService)
                .expect_err("a base url carries no path");
            assert!(
                matches!(err, EndpointError::UnexpectedPath { .. }),
                "`{url}` got {err:?}"
            );
            assert!(err.to_string().contains("llmux_url"), "{err}");
        }
    }

    #[test]
    fn a_loopback_http_url_needs_an_explicit_port() {
        // Upstream requires the port (`src/gateway/client.zig:1792`), which
        // keeps a local test endpoint from being named by accident.
        assert!(matches!(
            Endpoint::resolve(Some("http://localhost/v3")),
            Err(EndpointError::NonLoopbackHttp { .. })
        ));
        assert!(Endpoint::resolve(Some("http://localhost:1/v3")).is_ok());
    }

    #[test]
    fn userinfo_after_an_at_sign_in_the_path_is_not_mistaken_for_credentials() {
        let endpoint =
            Endpoint::resolve(Some("https://gateway.example.com/v3/a@b")).expect("accepted");
        assert_eq!(endpoint.url(), "https://gateway.example.com/v3/a@b");
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_override_never_selects_the_default() {
        use std::os::unix::ffi::OsStrExt;
        let invalid = std::ffi::OsStr::from_bytes(b"http://127.0.0.1:1/\xff");
        let result = crate::test_env::FakeProcess::new()
            .var(GATEWAY_URL_ENV, invalid)
            .run(Endpoint::from_process);
        assert!(matches!(result, Err(EndpointError::Malformed { .. })));
    }

    #[test]
    fn a_blank_environment_override_is_unset_but_a_padded_url_is_refused() {
        let resolve = |raw: &str| {
            crate::test_env::FakeProcess::new()
                .var(GATEWAY_URL_ENV, raw)
                .run(Endpoint::from_process)
        };
        assert_eq!(resolve(" \t\r\n").unwrap().url(), DEFAULT_CHAT_URL);
        assert!(resolve("  https://gateway.example.com/v3  ").is_err());
    }

    fn retry_after_header(value: &str) -> Option<Duration> {
        let mut headers = HeaderMap::new();
        headers.insert(
            reqwest::header::RETRY_AFTER,
            HeaderValue::from_str(value).expect("a testable header value"),
        );
        parse_retry_after(&headers)
    }

    #[test]
    fn a_retry_after_delta_seconds_value_is_read() {
        assert_eq!(retry_after_header("1"), Some(Duration::from_secs(1)));
        assert_eq!(retry_after_header("  30  "), Some(Duration::from_secs(30)));
        assert_eq!(retry_after_header("0"), Some(Duration::ZERO));
    }

    #[test]
    fn a_retry_after_value_that_is_not_delta_seconds_reads_as_absent() {
        // Upstream parses the header as an integer and ignores anything else
        // (`src/gateway/client.zig:1838-1846`), so an HTTP-date is not obeyed.
        for value in [
            "",
            "   ",
            "-5",
            "1.5",
            "soon",
            "Wed, 21 Oct 2026 07:28:00 GMT",
        ] {
            assert_eq!(retry_after_header(value), None, "for `{value}`");
        }
        assert_eq!(parse_retry_after(&HeaderMap::new()), None);
    }

    #[test]
    fn an_unrepresentable_retry_after_is_reported_as_the_longest_possible_wait() {
        // The caller caps every delay, so an absurd number becomes the cap
        // rather than an absurd wait or a silently ignored header.
        assert_eq!(
            retry_after_header("99999999999999999999999999"),
            Some(Duration::MAX)
        );
    }

    #[test]
    fn only_a_status_error_carries_a_server_delay() {
        assert_eq!(
            ProviderError::Status {
                subject: GATEWAY_SUBJECT,
                status: 429,
                body: String::new(),
                retryable: true,
                retry_after: Some(Duration::from_secs(2)),
            }
            .retry_after(),
            Some(Duration::from_secs(2))
        );
        assert_eq!(
            ProviderError::Connect {
                subject: GATEWAY_SUBJECT,
                detail: "refused".to_string()
            }
            .retry_after(),
            None
        );
    }

    #[test]
    fn a_status_message_names_the_server_delay_it_will_wait_for() {
        let message = ProviderError::Status {
            subject: GATEWAY_SUBJECT,
            status: 429,
            body: "slow down".to_string(),
            retryable: true,
            retry_after: Some(Duration::from_secs(2)),
        }
        .to_string();
        assert!(message.contains("429"), "{message}");
        assert!(message.contains("retry after 2s"), "{message}");
        assert!(message.contains("slow down"), "{message}");
    }

    #[test]
    fn a_status_that_can_pass_is_told_from_a_rejected_request() {
        for status in [408, 429, 500, 502, 503, 504, 529] {
            assert!(is_retryable_status(status), "{status}");
        }
        for status in [400, 401, 402, 403, 404, 409, 413, 422, 501, 505] {
            assert!(!is_retryable_status(status), "{status}");
        }
    }

    #[test]
    fn a_used_up_allowance_is_told_from_a_rate_limit_by_its_code() {
        for body in [
            r#"{"error":{"type":"insufficient_quota","message":"You exceeded your quota"}}"#,
            r#"{"error":{"code":"insufficient_funds","type":"billing"}}"#,
        ] {
            assert!(names_a_used_up_allowance(body), "{body}");
        }
        for body in [
            r#"{"error":{"type":"rate_limit_error","message":"insufficient_quota"}}"#,
            r#"{"error":"insufficient_quota"}"#,
            "insufficient_quota",
            "",
        ] {
            assert!(!names_a_used_up_allowance(body), "{body}");
        }
    }

    #[test]
    fn each_failure_says_what_can_pass_about_it() {
        let subject = GATEWAY_SUBJECT;
        let status = |status, retryable| ProviderError::Status {
            subject,
            status,
            body: String::new(),
            retryable,
            retry_after: None,
        };
        let detail = String::new;
        for (err, trouble) in [
            (
                ProviderError::Connect {
                    subject,
                    detail: detail(),
                },
                Some(Trouble::Offline),
            ),
            (
                ProviderError::Transport {
                    subject,
                    detail: detail(),
                },
                Some(Trouble::Dropped),
            ),
            (status(503, true), Some(Trouble::Server)),
            (status(408, true), Some(Trouble::Server)),
            (status(429, true), Some(Trouble::RateLimited)),
            (status(429, false), None),
            (status(401, false), None),
            (
                ProviderError::Protocol(SseError::MissingFinish),
                Some(Trouble::Dropped),
            ),
            (
                ProviderError::Protocol(SseError::InvalidToolCall { detail: detail() }),
                Some(Trouble::Unreadable),
            ),
            (
                ProviderError::Protocol(SseError::CompletionTooLarge { limit: 1 }),
                None,
            ),
            (ProviderError::Cancelled, None),
            (ProviderError::Sink(io::Error::other("closed")), None),
            (ProviderError::Image("ImageTooLarge"), None),
        ] {
            assert_eq!(err.trouble(), trouble, "{err:?}");
        }
    }

    #[test]
    fn a_sink_failure_from_the_decoder_is_not_reported_as_a_protocol_failure() {
        let converted = ProviderError::from(SseError::Sink(io::Error::other("closed")));
        assert!(matches!(converted, ProviderError::Sink(_)));
        assert!(matches!(
            ProviderError::from(SseError::Cancelled),
            ProviderError::Cancelled
        ));
        assert!(matches!(
            ProviderError::from(SseError::MissingFinish),
            ProviderError::Protocol(SseError::MissingFinish)
        ));
    }

    /// A sink for tests that do not inspect the assistant text.
    struct NullDeltas;

    impl DeltaSink for NullDeltas {
        fn text_delta(&mut self, _text: &str) -> io::Result<()> {
            Ok(())
        }
    }

    /// A credential built through the real configuration path, so the test
    /// cannot construct one the product could not.
    fn test_credential() -> Credential {
        let workspace = tempfile::tempdir().expect("temp workspace");
        let env = crate::config::Environment::new(
            None,
            std::collections::BTreeMap::from([(
                "AI_GATEWAY_API_KEY".to_string(),
                "test-key".to_string(),
            )]),
        );
        crate::config::RuntimeConfig::load_with(&env, workspace.path())
            .expect("load config")
            .credential
            .expect("credential resolved")
    }

    #[tokio::test]
    async fn an_invalid_prompt_fails_before_the_socket_opens() {
        let provider = GatewayProvider::new(
            // A URL that would fail loudly if it were ever contacted.
            Endpoint::resolve(Some("http://127.0.0.1:1/v3")).unwrap(),
            test_credential(),
            CancelToken::new(),
        )
        .expect("build the provider");

        let request = CompletionRequest {
            model: "vendor/model".to_string(),
            messages: vec![Message::tool_result("orphan", "read_file", "x")],
            tools: Vec::new(),
            tool_choice: ToolChoice::None,
        };
        let mut deltas = NullDeltas;
        let err = provider
            .stream(&request, &mut deltas)
            .await
            .expect_err("an orphan tool result is not sendable");
        assert!(matches!(
            err,
            ProviderError::Request {
                source: ProtocolError::UnmatchedToolResult { .. },
                ..
            }
        ));
    }

    #[test]
    fn only_an_https_request_may_take_a_proxy_from_the_environment() {
        // Over https a proxy sees a tunnel it cannot read; over cleartext it
        // would read the bearer. Anything not plainly https is direct.
        for url in [
            DEFAULT_CHAT_URL,
            "https://ai-gateway.vercel.sh",
            "HTTPS://gateway.example.com/v4/ai/language-model",
            "  https://gateway.example.com  ",
        ] {
            assert!(may_use_a_proxy(url), "{url} is https");
        }
        for url in [
            "http://127.0.0.1:8080/v4/ai/language-model",
            "HTTP://localhost:8080",
            "http://[::1]:9",
            "http://127.0.0.1:8080/coding-agent/v1/models",
            "ftp://gateway.example.com",
            "gateway.example.com",
            "",
        ] {
            assert!(!may_use_a_proxy(url), "{url:?} must not use a proxy");
        }
    }

    #[test]
    fn a_reset_token_is_shared_with_every_clone_of_itself() {
        let cancel = CancelToken::new();
        let clone = cancel.clone();
        cancel.cancel();
        assert!(clone.is_cancelled());
        // The shell resets between turns, and the tool context that holds a
        // clone has to see it: a copy that stayed cancelled would refuse every
        // later tool call in the same session.
        clone.reset();
        assert!(!cancel.is_cancelled());
        assert!(!clone.is_cancelled());
    }

    #[tokio::test]
    async fn a_cancelled_provider_does_not_open_a_socket() {
        let cancel = CancelToken::new();
        cancel.cancel();
        let provider = GatewayProvider::new(
            Endpoint::resolve(Some("http://127.0.0.1:1/v3")).unwrap(),
            test_credential(),
            cancel,
        )
        .expect("build the provider");
        let request = CompletionRequest {
            model: "vendor/model".to_string(),
            messages: vec![Message::user("hi")],
            tools: Vec::new(),
            tool_choice: ToolChoice::None,
        };
        let mut deltas = NullDeltas;
        assert!(matches!(
            provider.stream(&request, &mut deltas).await,
            Err(ProviderError::Cancelled)
        ));
    }

    #[tokio::test]
    async fn a_model_name_that_cannot_be_a_header_is_rejected() {
        let provider = GatewayProvider::new(
            Endpoint::resolve(Some("http://127.0.0.1:1/v3")).unwrap(),
            test_credential(),
            CancelToken::new(),
        )
        .expect("build the provider");
        let request = CompletionRequest {
            model: "vendor/\nmodel".to_string(),
            messages: vec![Message::user("hi")],
            tools: Vec::new(),
            tool_choice: ToolChoice::None,
        };
        let mut deltas = NullDeltas;
        assert!(matches!(
            provider.stream(&request, &mut deltas).await,
            Err(ProviderError::InvalidHeader {
                name: "ai-language-model-id"
            })
        ));
    }
}
