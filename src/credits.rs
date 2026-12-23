//! `/credits`: what the Gateway account has left.
//!
//! Upstream's `commandShowCredits` asks the Gateway one authenticated question
//! -- `GET {origin}/coding-agent/v1/credits` with the bearer a turn sends --
//! and prints the balance, spend, plan and any usable Token Pass fields
//! in gateway order (fx v0.0.20, gateway.zig:1110–1191).
//! A provider with no such account answers with a sentence instead
//! (`gateway_provider.zig:89-101`).
//!
//! **llmux has no balance to ask for.** The daemon's routes
//! (`llmux/src/proxy/server.rs:1583-1613` at `4b3d4a4`) carry nothing that is
//! one: `/llmux/reset-credits?account=` is a single account's rate-limit reset
//! entitlements, read from the upstream provider on each call, and
//! `/llmux/keys/usage` is per-proxy-key usage priced by llmux's own estimate
//! table. Neither is the money left on an account, so `/credits` on llmux says
//! upstream's sentence for a provider without credits.
//!
//! The answer is worked out here and nowhere else, so the full-screen shell
//! (which asks it on a thread of its own, never the one holding the terminal
//! and never behind a turn) and the line shell say the same thing.

use std::time::Duration;

use serde_json::Value;

use crate::config::{Credential, RuntimeConfig};
use crate::gateway::{read_bounded, read_capped, CappedRead, Endpoint, USER_AGENT};
use crate::provider::ProviderId;

/// What every `/credits` notice is filed under.
pub const TOPIC: &str = "credits";

/// What `/credits` says while the provider is asked, and to a second one typed
/// before the first is answered (`startCreditsLookup`,
/// `app_commands.zig:2144-2165@v0.0.21`).
pub const ASKING: &str = "Checking credits\u{2026}";
pub const STILL_ASKING: &str = "Credits are still loading.";

/// Where the Gateway answers it, under the origin a turn is sent to
/// (`credits_path`, `gateway.zig:49`).
pub const CREDITS_PATH: &str = "/coding-agent/v1/credits";

/// What a provider with no credits account says (`fetchCreditsUnavailable`,
/// `gateway_provider.zig:89-101`).
pub const UNAVAILABLE: &str = "Credits are unavailable for the selected provider.";

/// What an answer with none of the three fields says
/// (`renderInteractiveBody`, `output_contracts.zig:1535-1539`).
pub const NO_DATA: &str = "no data returned by gateway";

/// What a body that is not JSON says (`gateway.zig:796-798`).
const INVALID_JSON: &str = "invalid JSON response from gateway";

/// What JSON that is not an object says (`gateway.zig:807-809`).
const NOT_AN_OBJECT: &str = "unexpected response format from gateway";

/// What a request that never got an answer says (`gateway.zig:780-782`).
const FETCH_FAILED: &str = "failed to fetch credits from gateway";

/// The most of an answer that is read. Three short strings; anything past this
/// is not a credits answer.
const MAX_BODY_BYTES: usize = 64 * 1024;

/// The most of a quoted error body that is shown (`max_published_error_bytes`,
/// `gateway_error_format.zig:6`).
const MAX_ERROR_BYTES: usize = 1024;

/// How long the question may take to connect, and to be answered. Bounded,
/// because somebody is waiting for the answer.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const TIMEOUT: Duration = Duration::from_secs(30);

/// The gateway distinguishes an omitted or unrecognized field from a team
/// with no active pass. An active pass may have an unknown balance.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum TokenPass {
    #[default]
    Unknown,
    Inactive,
    Active {
        remaining: Option<String>,
        resets_at: Option<String>,
    },
}

/// What `/credits` found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// The account's fields, each as the Gateway wrote it.
    Credits {
        balance: Option<String>,
        used: Option<String>,
        plan: Option<String>,
        token_pass: TokenPass,
    },
    /// Why there is nothing to show.
    Failed(String),
}

impl Answer {
    /// Whether this is said in the error tone.
    pub fn is_error(&self) -> bool {
        matches!(self, Self::Failed(_))
    }

    /// The notice's body: one `key=value` line per field the Gateway sent, in
    /// upstream's order, or the reason there are none
    /// (`renderInteractiveBody`, `output_contracts.zig:1513-1541`).
    pub fn body(&self) -> String {
        match self {
            Self::Failed(reason) => reason.clone(),
            Self::Credits {
                balance,
                used,
                plan,
                token_pass,
            } => {
                let mut lines = Vec::new();
                let mut field = |key: &str, value: &Option<String>| {
                    if let Some(value) = value {
                        lines.push(format!("{key}={value}"));
                    }
                };
                field("balance", balance);
                field("used", used);
                field("plan", plan);
                if let TokenPass::Active {
                    remaining,
                    resets_at,
                } = token_pass
                {
                    field("token_pass_remaining", remaining);
                    field("token_pass_resets_at", resets_at);
                }
                if lines.is_empty() {
                    NO_DATA.to_string()
                } else {
                    lines.join("\n")
                }
            }
        }
    }

    /// The line shell's rendering: `[credits] key=value`, or
    /// `[credits] error: …` (`renderText`, `output_contracts.zig:1483-1511`).
    pub fn render_text(&self) -> String {
        match self {
            Self::Failed(reason) => format!("[{TOPIC}] error: {reason}\n"),
            Self::Credits { .. } => self
                .body()
                .lines()
                .map(|line| format!("[{TOPIC}] {line}\n"))
                .collect(),
        }
    }
}

/// The credits URL for a completion endpoint: its scheme and authority, and
/// [`CREDITS_PATH`].
///
/// Derived rather than configured, as the model catalog's is: the question goes
/// to exactly the host a turn already sends the same credential to, so no new
/// place is trusted with the key.
pub fn credits_url(endpoint: &Endpoint) -> String {
    format!("{}{CREDITS_PATH}", endpoint.origin())
}

/// The question `/credits` asks: where, and with which key.
#[derive(Debug, Clone)]
pub struct Question {
    url: String,
    credential: Credential,
}

/// What `/credits` would ask with `config`, or the answer it has without
/// asking anybody.
///
/// The Gateway is asked only **with** a credential, and only at the endpoint a
/// turn would use: xfx does not contact a remote host on its own initiative,
/// and a Gateway with no credential could not run a turn either.
///
/// **Nor where no provider was chosen.** A provider selection xfx could not
/// read leaves `provider` on the compiled default, the Gateway, and poisons
/// every turn ([`crate::config::RuntimeConfig::provider_rejected`]): the
/// default is no choice, so its key is not sent for the balance either. The
/// answer is the turn's own refusal, on one line -- the value it quotes is
/// the settings file's text.
pub fn question(config: &RuntimeConfig) -> Result<Question, Answer> {
    if let Some(rejected) = &config.provider_rejected {
        return Err(Answer::Failed(crate::output::safe_one_line(
            &crate::output::rejected_provider_help(rejected),
            usize::MAX,
        )));
    }
    match config.provider {
        ProviderId::Llmux => Err(Answer::Failed(UNAVAILABLE.to_string())),
        ProviderId::Gateway => {
            let Some(credential) = config.credential.as_ref() else {
                return Err(Answer::Failed(crate::output::MISSING_AUTH_HELP.to_string()));
            };
            let endpoint =
                Endpoint::from_process().map_err(|err| Answer::Failed(err.to_string()))?;
            Ok(Question {
                url: credits_url(&endpoint),
                credential: credential.clone(),
            })
        }
    }
}

/// Asks the configured provider what the account has left.
pub async fn fetch(config: &RuntimeConfig) -> Answer {
    match question(config) {
        Ok(question) => ask(&question).await,
        Err(answer) => answer,
    }
}

/// Asks `question`: one authenticated `GET`, bounded while it reads.
///
/// **No redirect is followed**: the URL was judged by the bearer rule and the
/// key goes to it alone, so a `3xx` is an answer that is not a credits answer
/// rather than a second host the key is replayed to; nor is a proxy used over
/// cleartext (`crate::gateway::bearer_rules`).
pub async fn ask(question: &Question) -> Answer {
    ask_at(&question.url, question.credential.secret()).await
}

async fn ask_at(url: &str, secret: &str) -> Answer {
    let failed = || Answer::Failed(FETCH_FAILED.to_string());
    let Ok(client) = crate::gateway::bearer_rules(
        reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(TIMEOUT)
            .user_agent(USER_AGENT),
        url,
    )
    .build() else {
        return failed();
    };
    let Ok(authorization) = crate::secret::bearer(secret) else {
        return failed();
    };
    let Ok(response) = client
        .get(url)
        .header(reqwest::header::AUTHORIZATION, authorization)
        .send()
        .await
    else {
        return failed();
    };
    let status = response.status().as_u16();
    if status != 200 {
        // A refusal's body is only quoted, so a bounded start of it will do.
        let body = read_bounded(response, MAX_BODY_BYTES, secret).await;
        return Answer::Failed(http_error(status, &body));
    }
    // An answer is read whole or not at all. Past the cap it is no credits
    // answer, which fx -- reading without one -- would say of a body it could
    // not parse; a read that stops partway is fx's failed fetch
    // (`gateway.zig:813-815,825-827@481104fd`).
    match read_capped(response, MAX_BODY_BYTES).await {
        Ok(body) => match std::str::from_utf8(&crate::secret::Secret(body).0) {
            Ok(body) => answer(status, body, secret),
            Err(_) => Answer::Failed(INVALID_JSON.to_string()),
        },
        Err(CappedRead::TooLarge) => Answer::Failed(INVALID_JSON.to_string()),
        Err(CappedRead::Read(_)) => failed(),
    }
}

/// What a Gateway answer of `status` with `body` says.
///
/// `secret` is the credential the question was asked with: an endpoint that
/// echoes it into an error body does not get it printed.
pub fn answer(status: u16, body: &str, secret: &str) -> Answer {
    if status != 200 {
        return Answer::Failed(http_error(
            status,
            &crate::secret::error_detail(body, secret),
        ));
    }
    let Ok(value) = serde_json::from_str::<Value>(body).map(crate::secret::Json) else {
        return Answer::Failed(INVALID_JSON.to_string());
    };
    let Some(object) = value.0.as_object() else {
        return Answer::Failed(NOT_AN_OBJECT.to_string());
    };
    // Only strings: a number in one of these fields is not the shape upstream
    // reads, and is left out rather than reformatted (`gateway.zig:800-812`).
    let field = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .map(|text| crate::output::safe_one_line(&mask(text, secret), MAX_BODY_BYTES))
    };
    let token_pass = match object.get("token_pass") {
        Some(Value::Null) => TokenPass::Inactive,
        Some(Value::Object(credit)) => {
            let take = |key: &str, valid: fn(&str) -> bool| {
                credit
                    .get(key)
                    .and_then(Value::as_str)
                    .filter(|text| valid(text))
                    .map(|text| mask(text, secret))
            };
            TokenPass::Active {
                remaining: take("remaining", credit_amount),
                resets_at: take("resets_at", reset_time),
            }
        }
        _ => TokenPass::Unknown,
    };
    Answer::Credits {
        balance: field("balance"),
        used: field("total_used").or_else(|| field("used")),
        plan: field("plan"),
        token_pass,
    }
}

/// The protocol accepts a signed decimal with at most one point and at
/// least one digit. Preserve the original precision and the sign of zero.
fn credit_amount(text: &str) -> bool {
    if text.len() > 32 {
        return false;
    }
    let digits = text.strip_prefix('-').unwrap_or(text);
    let mut point = false;
    let mut digit = false;
    for byte in digits.bytes() {
        match byte {
            b'0'..=b'9' => digit = true,
            b'.' if !point => point = true,
            _ => return false,
        }
    }
    digit
}

/// fx validates the timestamp's alphabet and byte limit, leaving calendar
/// interpretation to the gateway.
fn reset_time(text: &str) -> bool {
    (1..=40).contains(&text.len())
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'T' | b'Z' | b':' | b'.' | b'-' | b'+'))
}

/// `text` with every occurrence of the credential replaced.
fn mask(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        text.to_string()
    } else {
        text.replace(secret, "[redacted]")
    }
}

/// A failed status, the way upstream words one (`formatHttpErrorMessage`,
/// `vercel-labs/fx@c1db9191 src/core/shared/gateway_error_format.zig:64-145`).
///
/// A body that is the Gateway's JSON error says what it says, behind a title
/// -- `API access denied` for 401 and 403, `API request failed` otherwise --
/// as `title · HTTP n[ · Provider: p][ · code[: message]]`. Anything else is
/// quoted as it came, `HTTP n: body`, on one line and bounded; an empty body
/// is the status alone.
pub fn http_error(status: u16, body: &str) -> String {
    if body.is_empty() {
        return format!("HTTP {status}");
    }
    let parsed = serde_json::from_str::<Value>(body).ok();
    let Some(error) = parsed
        .as_ref()
        .and_then(Value::as_object)
        .and_then(|root| root.get("error"))
        .and_then(Value::as_object)
    else {
        return safe(&format!("HTTP {status}: {body}"));
    };
    let text = |object: &serde_json::Map<String, Value>, key: &str| {
        object.get(key).and_then(Value::as_str).map(str::to_string)
    };
    let param = error.get("param").and_then(Value::as_object);
    let code = text(error, "code")
        .or_else(|| text(error, "type"))
        .or_else(|| param.and_then(|param| text(param, "name")));
    let message = text(error, "message").or_else(|| param.and_then(|param| text(param, "message")));
    let provider = text(error, "provider").or_else(|| provider_named_in(message.as_deref()));
    let title = if status == 401 || status == 403 {
        "API access denied"
    } else {
        "API request failed"
    };
    let mut out = format!("{title} · HTTP {status}");
    if let Some(provider) = provider {
        out.push_str(&format!(" · Provider: {provider}"));
    }
    match (code, message) {
        (Some(code), Some(message)) if code != message => {
            out.push_str(&format!(" · {code}: {message}"))
        }
        (Some(code), _) => out.push_str(&format!(" · {code}")),
        (None, Some(message)) => out.push_str(&format!(" · {message}")),
        (None, None) => {}
    }
    safe(&out)
}

/// The provider a Gateway message names after `Providers considered: `, up to
/// the first full stop or line break (`providerFromGatewayMessage`).
fn provider_named_in(message: Option<&str>) -> Option<String> {
    let text = message?;
    let start = text.find("Providers considered: ")? + "Providers considered: ".len();
    let rest = text[start..].trim_start();
    let end = rest.find(['.', '\n', '\r', '\t']).unwrap_or(rest.len());
    (end > 0).then(|| rest[..end].to_string())
}

/// Text from the other end of a socket, made one bounded line.
fn safe(text: &str) -> String {
    crate::output::safe_one_line(text, MAX_ERROR_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "xfx-credits-test-key-must-not-appear";

    #[test]
    fn m23_credits_prefer_total_used_and_render_token_pass_in_order() {
        let response = answer(
            200,
            r#"{"balance":"10","used":"9","total_used":"0.5","plan":"pro",
            "token_pass":{"remaining":"79.92906","resets_at":"2026-12-05T08:00:00.000Z"}}"#,
            KEY,
        );
        assert_eq!(response.body(),"balance=10\nused=0.5\nplan=pro\ntoken_pass_remaining=79.92906\ntoken_pass_resets_at=2026-12-05T08:00:00.000Z");
        assert_eq!(response.render_text(),"[credits] balance=10\n[credits] used=0.5\n[credits] plan=pro\n[credits] token_pass_remaining=79.92906\n[credits] token_pass_resets_at=2026-12-05T08:00:00.000Z\n");
        assert_eq!(
            answer(
                200,
                r#"{"total_used":7,"used":"8","token_pass":{"remaining":"0"}}"#,
                KEY
            )
            .body(),
            "used=8\ntoken_pass_remaining=0"
        );
        assert_eq!(
            answer(
                200,
                r#"{"token_pass":{"remaining":null,"resets_at":"2026-12-05T08:00:00Z"}}"#,
                KEY
            )
            .body(),
            "token_pass_resets_at=2026-12-05T08:00:00Z"
        );
    }

    #[test]
    fn m23_credit_fields_are_independently_validated_and_never_echo_the_credential() {
        for invalid in [
            "+1",
            "-",
            ".",
            "1..5",
            "1e3",
            "2\nforged=7",
            "\u{1b}[31m0",
            &"1".repeat(33),
        ] {
            let body = serde_json::json!({"token_pass":{"remaining":invalid, "resets_at":"2027-01-01T12:00:00+00:00"}}).to_string();
            assert_eq!(
                answer(200, &body, KEY).body(),
                "token_pass_resets_at=2027-01-01T12:00:00+00:00"
            );
        }
        for invalid in ["", "recent", "12\n", "\u{1b}", &"T".repeat(41)] {
            let body = serde_json::json!({"token_pass":{"remaining":"-1","resets_at":invalid}})
                .to_string();
            assert_eq!(answer(200, &body, KEY).body(), "token_pass_remaining=-1");
        }
        for extra in [
            r#"{"token_pass":null}"#,
            r#"{"token_pass":"yes"}"#,
            r#"{"token_pass":{"remaining":4}}"#,
        ] {
            assert_eq!(answer(200, extra, KEY).body(), NO_DATA);
        }
        let masked = answer(
            200,
            r#"{"total_used":"123456","token_pass":{"remaining":"123456","resets_at":"123456"}}"#,
            "123456",
        )
        .render_text();
        assert!(!masked.contains("123456"));
        assert!(masked.contains("[redacted]"));
    }

    #[test]
    fn three_fields_are_three_lines_in_upstreams_order() {
        let answer = answer(
            200,
            r#"{"plan":"pro","used":"7.83","balance":"42.17"}"#,
            KEY,
        );
        assert!(!answer.is_error());
        assert_eq!(answer.body(), "balance=42.17\nused=7.83\nplan=pro");
        assert_eq!(
            answer.render_text(),
            "[credits] balance=42.17\n[credits] used=7.83\n[credits] plan=pro\n"
        );
    }

    #[test]
    fn total_used_counts_as_spend_and_non_string_balance_is_ignored() {
        // Newer gateways publish spend as `total_used`.
        let answer = answer(200, r#"{"balance":"42.17","total_used":"7.83"}"#, KEY);
        assert_eq!(answer.body(), "balance=42.17\nused=7.83");
        // A number where a string belongs is left out, not reformatted.
        let answer = super::answer(200, r#"{"balance":42.17,"plan":"pro"}"#, KEY);
        assert_eq!(answer.body(), "plan=pro");
    }

    #[test]
    fn an_answer_with_nothing_in_it_says_so() {
        let answer = answer(200, "{}", KEY);
        assert!(!answer.is_error());
        assert_eq!(answer.body(), "no data returned by gateway");
    }

    #[test]
    fn what_is_not_a_credits_answer_is_an_error_in_upstreams_words() {
        assert_eq!(
            answer(200, "not json", KEY),
            Answer::Failed("invalid JSON response from gateway".to_string())
        );
        assert_eq!(
            answer(200, "[1,2]", KEY),
            Answer::Failed("unexpected response format from gateway".to_string())
        );
        assert_eq!(
            answer(404, "not found", KEY),
            Answer::Failed("HTTP 404: not found".to_string())
        );
        assert_eq!(answer(502, "", KEY), Answer::Failed("HTTP 502".to_string()));
        assert_eq!(
            Answer::Failed("HTTP 404: not found".to_string()).render_text(),
            "[credits] error: HTTP 404: not found\n"
        );
    }

    #[test]
    fn a_gateway_error_object_is_titled_by_its_status() {
        assert_eq!(
            http_error(
                401,
                r#"{"error":{"type":"authentication_error","message":"Invalid API key"}}"#
            ),
            "API access denied · HTTP 401 · authentication_error: Invalid API key"
        );
        assert_eq!(
            http_error(429, r#"{"error":{"message":"slow down"}}"#),
            "API request failed · HTTP 429 · slow down"
        );
        assert_eq!(
            http_error(
                500,
                r#"{"error":{"code":"x","message":"No route. Providers considered: openai. Try later"}}"#
            ),
            "API request failed · HTTP 500 · Provider: openai · x: No route. Providers considered: openai. Try later"
        );
        assert_eq!(
            http_error(
                403,
                r#"{"error":{"code":"forbidden","message":"forbidden"}}"#
            ),
            "API access denied · HTTP 403 · forbidden"
        );
    }

    #[test]
    fn an_escaped_credential_cannot_reappear_when_credits_decodes_the_message() {
        let body = r#"{"error":{"message":"refused fixture\u002dkey"}}"#;
        let Answer::Failed(reason) = answer(400, body, "fixture-key") else {
            panic!("a refusal")
        };
        assert!(reason.contains("refused"));
        assert!(!reason.contains("fixture-key"));
    }

    #[test]
    fn an_error_body_is_one_bounded_line_without_the_credential() {
        let answer = answer(400, &format!("bad\nkey {KEY}\n{}", "x".repeat(4000)), KEY);
        let Answer::Failed(reason) = answer else {
            panic!("an error");
        };
        assert!(!reason.contains(KEY), "{reason}");
        assert!(!reason.contains('\n'), "{reason}");
        assert!(reason.len() <= MAX_ERROR_BYTES + 3, "{}", reason.len());
        assert!(
            reason.starts_with("HTTP 400: bad key [redacted]"),
            "{reason}"
        );
    }

    fn on_a_runtime<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime")
            .block_on(future)
    }

    const BALANCE: &str = r#"{"balance":"42.17","used":"7.83","plan":"pro"}"#;

    #[test]
    fn the_question_takes_no_proxy_to_a_loopback_gateway() {
        // Cleartext to loopback: a proxy from the environment would read the
        // key as sent (`crate::gateway::bearer_rules`).
        if let Some(origin) = crate::test_net::server_in_this_copy() {
            let answer = on_a_runtime(ask_at(&format!("{origin}{CREDITS_PATH}"), KEY));
            assert_eq!(answer.body(), "balance=42.17\nused=7.83\nplan=pro");
            return;
        }
        crate::test_net::assert_no_proxy_is_used(
            "credits::tests::the_question_takes_no_proxy_to_a_loopback_gateway",
            crate::test_net::json_answer(BALANCE),
        );
    }

    #[test]
    fn an_answer_past_64_kib_or_cut_short_is_not_read_as_one() {
        // Read whole or not at all. With the padding after it, the first
        // 64 KiB of a longer answer is a credits answer, and so is what came
        // before the end of a body that stops short of its declared length.
        use crate::test_net::Listener;
        let answer_of = |sent: String| {
            let gateway = Listener::answering(sent);
            let answer = on_a_runtime(ask_at(&format!("{}{CREDITS_PATH}", gateway.origin()), KEY));
            gateway.finish();
            answer
        };
        let padded = |bytes: usize| format!("{BALANCE}{}", " ".repeat(bytes - BALANCE.len()));
        let sized = |body: &str| {
            format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
        };
        let at_cap = answer_of(sized(&padded(MAX_BODY_BYTES)));
        let past = answer_of(sized(&padded(MAX_BODY_BYTES + 1)));
        let cut = sized(&padded(BALANCE.len() + 100));
        let cut = answer_of(cut[..cut.len() - 100].to_string());
        assert!(
            matches!(at_cap, Answer::Credits { .. }),
            "an answer of exactly the cap is read: {at_cap:?}"
        );
        // Past the cap, and cut short: fx's GET fails there, and it says so
        // (`gateway.zig:813-815@481104fd`).
        assert_eq!(
            [past, cut],
            [
                Answer::Failed(INVALID_JSON.to_string()),
                Answer::Failed(FETCH_FAILED.to_string())
            ]
        );
    }

    #[test]
    fn an_answer_that_is_not_utf8_is_invalid_json() {
        // Not decoded lossily into a balance: fx's parser refuses the bytes
        // (`gateway.zig:825-827@481104fd`).
        let body = b"{\"balance\":\"42.\xff\",\"used\":\"7.83\",\"plan\":\"pro\"}";
        let mut sent = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        sent.extend_from_slice(body);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
        let origin = format!(
            "http://127.0.0.1:{}",
            listener.local_addr().expect("an address").port()
        );
        let server = std::thread::spawn(move || {
            use std::io::Write;
            let (mut stream, _) = listener.accept().expect("a connection");
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            crate::test_net::read_request(&mut stream);
            let _ = stream.write_all(&sent);
        });
        let answer = on_a_runtime(ask_at(&format!("{origin}{CREDITS_PATH}"), KEY));
        server.join().expect("the server");
        assert_eq!(answer, Answer::Failed(INVALID_JSON.to_string()));
    }

    #[test]
    fn a_redirect_is_an_error_and_never_followed_with_the_key() {
        use crate::test_net::{json_answer, redirect, Listener};
        for status in [307u16, 308] {
            let elsewhere = Listener::answering(json_answer(BALANCE));
            let gateway = Listener::answering(redirect(
                status,
                &format!("{}{CREDITS_PATH}", elsewhere.origin()),
            ));
            let answer = on_a_runtime(ask_at(&format!("{}{CREDITS_PATH}", gateway.origin()), KEY));
            assert_eq!(gateway.finish().len(), 1);
            let followed = elsewhere.finish();
            assert!(followed.is_empty(), "a {status} was followed: {followed:?}");
            assert_eq!(answer, Answer::Failed(format!("HTTP {status}")));
        }
    }

    #[test]
    fn an_unreadable_provider_asks_nobody_and_says_so_in_the_turns_words() {
        // A provider selection xfx could not read poisons the turn
        // (`Bundle::select`); the Gateway it falls back to is no choice, so
        // its key is not sent for the balance either. The value is the
        // settings file's text, said on one line with no control in it.
        use crate::config::{Environment, ProviderRejection};
        let workspace = tempfile::tempdir().expect("a workspace");
        let mut config = RuntimeConfig::load_with(
            &Environment::new(
                None,
                [("AI_GATEWAY_API_KEY".to_string(), KEY.to_string())].into(),
            ),
            workspace.path(),
        )
        .expect("a configuration");
        // At the compiled endpoint: a process that names none (`crate::test_env`).
        let asked = crate::test_env::FakeProcess::new().run(|| question(&config));
        assert!(asked.is_ok(), "a Gateway with a key asks");
        let rejected = ProviderRejection {
            key: "provider",
            value: "not-a-provider".to_string(),
        };
        config.provider_rejected = Some(rejected.clone());
        assert_eq!(config.provider, ProviderId::Gateway);
        let Err(answer) = question(&config) else {
            panic!("asked the Gateway with a provider nobody chose");
        };
        assert_eq!(
            answer,
            Answer::Failed(crate::output::rejected_provider_help(&rejected))
        );

        config.provider_rejected = Some(ProviderRejection {
            key: "provider",
            value: "gate\u{1b}[2Jway\nnext".to_string(),
        });
        let Err(Answer::Failed(reason)) = question(&config) else {
            panic!("asked the Gateway with a provider nobody chose");
        };
        assert!(!reason.chars().any(char::is_control), "{reason:?}");
        // P-status-b: a value that is not a provider name is told by its
        // length, never shown -- so none of its bytes reach the line.
        assert!(
            !reason.contains("[2J") && !reason.contains("next"),
            "{reason:?}"
        );
        assert!(reason.contains("(not shown)"), "{reason:?}");
    }

    #[test]
    fn the_question_goes_to_the_origin_a_turn_is_sent_to() {
        for (chat, credits) in [
            (
                "https://ai-gateway.vercel.sh/v3/ai/language-model",
                "https://ai-gateway.vercel.sh/coding-agent/v1/credits",
            ),
            (
                "http://127.0.0.1:4100/v3/ai/language-model",
                "http://127.0.0.1:4100/coding-agent/v1/credits",
            ),
        ] {
            let endpoint = Endpoint::resolve(Some(chat)).expect("an endpoint");
            assert_eq!(credits_url(&endpoint), credits);
        }
    }
}
