//! One request to a model, from the moment it goes to the line that is kept of
//! it ([`ModelCall`]): the log's, and the full transcript's.
//!
//! Upstream makes the same record of a settled request
//! (`src/core/agent/runtime/model_call_record.zig`, `settledCallRecord` of
//! `orchestrator.zig`, `vercel-labs/fx` v0.0.21).

use std::time::Instant;

use crate::gateway::protocol::{Completion, FinishReason};
use crate::gateway::sse::SseError;
use crate::gateway::ProviderError;
use crate::session::event::system_now_ms;
use crate::session::{CallEnd, ModelCall};

/// The most of a provider's own words one call keeps
/// (`model_call_text_max_bytes`, `types.zig`).
const DETAIL_BYTES: usize = 256;

/// A request on its way.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Asked {
    at: Instant,
}

impl Asked {
    pub(crate) fn now() -> Self {
        Self { at: Instant::now() }
    }

    /// What is kept of the request, now that it has settled as `outcome` --
    /// or was dropped, with none. Nothing for one that never left.
    pub(crate) fn settled(
        self,
        model: &str,
        outcome: Option<&Result<Completion, ProviderError>>,
    ) -> Option<ModelCall> {
        let elapsed = u64::try_from(self.at.elapsed().as_millis()).unwrap_or(u64::MAX);
        settled(model, elapsed, outcome)
    }
}

/// [`Asked::settled`], for a request somebody else timed.
pub(crate) fn settled(
    model: &str,
    elapsed_ms: u64,
    outcome: Option<&Result<Completion, ProviderError>>,
) -> Option<ModelCall> {
    let mut call = ModelCall {
        at_ms: system_now_ms(),
        elapsed_ms,
        model: model.to_string(),
        ..ModelCall::default()
    };
    match outcome {
        Some(Ok(completion)) => {
            if let Some(served) = &completion.served {
                call.served_by.clone_from(&served.by);
                call.generation_id.clone_from(&served.generation);
            }
            call.input_tokens = completion.usage.input_tokens;
            call.output_tokens = completion.usage.output_tokens;
            call.end = match unanswered(completion) {
                Some(failure) => CallEnd::Failed {
                    failure: failure.to_string(),
                    detail: completion.provider_detail.as_deref().and_then(one_line),
                    retry_after_s: None,
                    resent: None,
                },
                None => CallEnd::Answered {
                    finish: completion.finish_reason.label().to_string(),
                    on_try: None,
                },
            };
        }
        Some(Err(err)) => call.end = failed(err)?,
        None => {}
    }
    Some(call)
}

/// What a reply that did not answer its request failed with, or nothing for
/// one that answered, even at its length limit (`unansweredReply`).
fn unanswered(completion: &Completion) -> Option<&'static str> {
    let calls = !completion.tool_calls.is_empty();
    match completion.finish_reason {
        FinishReason::ProviderError => Some("provider_error"),
        FinishReason::ContentFilter => Some("content_filter"),
        FinishReason::ToolCalls if !calls => Some("invalid_completion"),
        FinishReason::Stop | FinishReason::Other if calls => Some("invalid_completion"),
        _ => None,
    }
}

/// How a request that ended in `err` ended, or nothing when none was sent.
fn failed(err: &ProviderError) -> Option<CallEnd> {
    let failure = match err {
        ProviderError::Endpoint(_)
        | ProviderError::Request { .. }
        | ProviderError::InvalidHeader { .. }
        | ProviderError::Image(_) => return None,
        // The reader of the answer went, or stopped it.
        ProviderError::Cancelled
        | ProviderError::Sink(_)
        | ProviderError::Protocol(SseError::Cancelled | SseError::Sink(_)) => {
            return Some(CallEnd::Stopped)
        }
        ProviderError::Connect { .. } => "connection_failed",
        ProviderError::Transport { .. } => "read_failed",
        ProviderError::Status {
            status, retryable, ..
        } => refusal(*status, *retryable),
        ProviderError::Protocol(SseError::MissingFinish) => "interrupted",
        ProviderError::Protocol(SseError::ProviderFailure { .. }) => "provider_error",
        ProviderError::Protocol(_) => "invalid_completion",
    };
    Some(CallEnd::Failed {
        failure: failure.to_string(),
        detail: one_line(&err.words()),
        retry_after_s: err.retry_after().map(|asked| asked.as_secs()),
        resent: None,
    })
}

/// Upstream's name for a refusing status (`FailureKind.fromHttpStatus`,
/// `stream_provider.zig`): a 429 that waiting does not lift is a used-up
/// quota.
fn refusal(status: u16, retryable: bool) -> &'static str {
    match status {
        400 => "invalid_request",
        401 => "unauthorized",
        403 => "forbidden",
        413 => "request_too_large",
        429 if retryable => "rate_limited",
        429 => "quota_exhausted",
        500 => "server_error",
        502 => "bad_gateway",
        503 => "unavailable",
        504 => "gateway_timeout",
        _ if retryable => "server_error",
        _ => "provider_error",
    }
}

fn one_line(words: &str) -> Option<String> {
    let line = crate::output::safe_one_line(words, DETAIL_BYTES);
    (!line.is_empty()).then_some(line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway::protocol::{Served, Usage};
    use crate::gateway::Trouble;
    use std::time::Duration;

    fn answer(finish_reason: FinishReason) -> Completion {
        Completion {
            text: "hi".to_string(),
            tool_calls: Vec::new(),
            finish_reason,
            usage: Usage {
                input_tokens: Some(1_200),
                output_tokens: Some(40),
            },
            provider_detail: None,
            raw_content: Vec::new(),
            wire: crate::provider::Wire::VercelGateway,
            billing: None,
            service_tier: None,
            served: None,
        }
    }

    fn end(outcome: Result<Completion, ProviderError>) -> Option<CallEnd> {
        let call = Asked::now().settled("m", Some(&outcome))?;
        assert!(call.at_ms > 0 && call.model == "m", "{call:?}");
        Some(call.end)
    }

    #[test]
    fn an_answer_keeps_its_tokens_and_who_gave_it() {
        let mut completion = answer(FinishReason::Stop);
        completion.served = Some(Box::new(Served {
            by: Some("bedrock".to_string()),
            generation: Some("gen_1".to_string()),
        }));
        let call = Asked::now()
            .settled("a/m", Some(&Ok(completion)))
            .expect("a request that left");
        assert_eq!(
            (call.input_tokens, call.output_tokens),
            (Some(1_200), Some(40))
        );
        assert_eq!(call.served_by.as_deref(), Some("bedrock"));
        assert_eq!(call.generation_id.as_deref(), Some("gen_1"));
        assert_eq!(
            call.end,
            CallEnd::Answered {
                finish: "stop".to_string(),
                on_try: None
            }
        );
    }

    #[test]
    fn a_reply_that_did_not_answer_is_a_failure_and_one_cut_at_its_length_is_not() {
        for (finish, failure) in [
            (FinishReason::Length, None),
            (FinishReason::Other, None),
            (FinishReason::ProviderError, Some("provider_error")),
            (FinishReason::ContentFilter, Some("content_filter")),
            (FinishReason::ToolCalls, Some("invalid_completion")),
        ] {
            let said = match end(Ok(answer(finish))) {
                Some(CallEnd::Failed { failure, .. }) => Some(failure),
                Some(CallEnd::Answered { .. }) => None,
                other => panic!("{finish:?}: {other:?}"),
            };
            assert_eq!(said.as_deref(), failure, "{finish:?}");
        }
    }

    #[test]
    fn a_failure_is_named_as_upstream_names_it_with_the_providers_words_on_one_line() {
        let status = |status, retryable| ProviderError::Status {
            subject: crate::gateway::GATEWAY_SUBJECT,
            status,
            body: r#"{"error":{"message":"slow\ndown"}}"#.to_string(),
            retryable,
            retry_after: Some(Duration::from_secs(12)),
        };
        for (err, named) in [
            (status(429, true), "rate_limited"),
            (status(429, false), "quota_exhausted"),
            (status(500, true), "server_error"),
            (status(503, true), "unavailable"),
            (status(529, true), "server_error"),
            (status(404, false), "provider_error"),
        ] {
            let Some(CallEnd::Failed {
                failure,
                detail,
                retry_after_s,
                resent,
            }) = end(Err(err))
            else {
                panic!("{named} is a failure");
            };
            assert_eq!(failure, named);
            let detail = detail.expect("the words");
            assert!(
                detail.contains("slow down") && !detail.contains('\n'),
                "{detail:?}"
            );
            assert_eq!((retry_after_s, resent), (Some(12), None));
        }
        let cut = ProviderError::Protocol(SseError::MissingFinish);
        assert_eq!(cut.trouble(), Some(Trouble::Dropped));
        assert!(
            matches!(end(Err(cut)), Some(CallEnd::Failed { failure, .. }) if failure == "interrupted")
        );
    }

    #[test]
    fn a_stop_is_no_failure_and_a_request_that_never_left_is_no_call() {
        assert_eq!(end(Err(ProviderError::Cancelled)), Some(CallEnd::Stopped));
        let dropped = Asked::now().settled("m", None).expect("it left");
        assert_eq!(dropped.end, CallEnd::Stopped);
        let header = ProviderError::InvalidHeader { name: "x" };
        assert_eq!(end(Err(header)), None);
    }

    #[test]
    fn a_provider_that_talks_too_much_is_cut() {
        let err = ProviderError::Transport {
            subject: crate::gateway::GATEWAY_SUBJECT,
            detail: "word ".repeat(200),
        };
        let Some(CallEnd::Failed {
            detail: Some(detail),
            ..
        }) = end(Err(err))
        else {
            panic!("a lost connection is a failure");
        };
        assert!(detail.len() <= DETAIL_BYTES + 3, "{}", detail.len());
    }
}
