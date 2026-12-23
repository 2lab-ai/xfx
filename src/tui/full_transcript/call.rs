//! The grey lines of the full transcript that say when something happened, and
//! for a request to a model what it cost (`src/core/output/
//! full_transcript_metadata.zig`, `vercel-labs/fx` v0.0.21). Only the words:
//! the screen places the lines.

use crate::session::{CallEnd, ModelCall, Resent};
use crate::tui::notice::Notice;

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// `14:05:52`, the local time of `at_ms`, with the date first (`Dec 23
/// 14:05:52`) when `before_ms`, the time of what stands above it, is on another
/// local day (`formatLineTime`). Nothing for a moment before 1970, at its first
/// instant, or past 9999.
pub(super) fn clock(at_ms: i64, before_ms: Option<i64>) -> Option<String> {
    let at = reading(at_ms)?;
    let time = format!("{:02}:{:02}:{:02}", at.hour, at.minute, at.second);
    let same_day = before_ms.and_then(reading).is_none_or(|before| {
        (before.year, before.month, before.day) == (at.year, at.month, at.day)
    });
    if same_day {
        return Some(time);
    }
    dated(at_ms)
}

/// `Dec 23 14:05:52` (`formatDateClock`).
pub(super) fn dated(at_ms: i64) -> Option<String> {
    let at = reading(at_ms)?;
    let month = MONTHS.get(usize::try_from(at.month - 1).ok()?)?;
    Some(format!(
        "{month} {} {:02}:{:02}:{:02}",
        at.day, at.hour, at.minute, at.second
    ))
}

fn reading(at_ms: i64) -> Option<crate::local_time::Reading> {
    (at_ms > 0).then(|| crate::local_time::local(at_ms))?
}

/// `0.4 s`, `41.8 s`, `2m 44s`, `1h 3m` (`writeDuration`).
fn duration(elapsed_ms: u64) -> String {
    let seconds = elapsed_ms / 1_000;
    match seconds {
        0..60 => format!("{seconds}.{} s", elapsed_ms % 1_000 / 100),
        60..3_600 => format!("{}m {}s", seconds / 60, seconds % 60),
        _ => format!("{}h {}m", seconds / 3_600, seconds % 3_600 / 60),
    }
}

/// `33,542` (`writeCount`).
fn count(count: u64) -> String {
    let digits = count.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// A failure's name in words: `rate limited` for `rate_limited`
/// (`error_words.zig`).
fn words(failure: &str) -> String {
    failure.replace('_', " ")
}

/// Whether nothing goes again after the failure this was: the one call whose
/// line is an error (`modelCallTone`).
pub(super) fn is_error(call: &ModelCall) -> bool {
    matches!(&call.end, CallEnd::Failed { resent: None, .. })
}

/// Whether the call's line stands on the row under the text it wrote: a
/// failed one's stands apart (`attachesBelow`).
pub(super) fn attaches(call: &ModelCall) -> bool {
    !matches!(call.end, CallEnd::Failed { .. })
}

/// What a call's line says after its time (`writeModelCallText`).
///
/// One line for one that answered or was stopped, `claude-opus-4.8 · 2.1 s ·
/// in 1,204 · out 188`, with the provider the Gateway passed it to when it
/// says, and the send that worked when an earlier one failed. Two for one that
/// failed: what failed, and whether it went again; then where it had gone.
pub(super) fn text(call: &ModelCall) -> String {
    let model = call.model.rsplit('/').next().unwrap_or_default();
    let via = call
        .served_by
        .as_ref()
        .map_or(String::new(), |by| format!(" via {by}"));
    let mut parts = Vec::new();
    if let CallEnd::Failed {
        failure,
        retry_after_s,
        resent,
        ..
    } = &call.end
    {
        let said = match resent {
            Some(Resent { on_try, cause }) => {
                format!("{cause} \u{b7} retrying (try {on_try})")
            }
            None => words(failure),
        };
        parts.extend(Some(call.provider.clone()).filter(|label| !label.is_empty()));
        parts.push(format!("{model}{via}"));
        parts.extend(resent.as_ref().map(|_| words(failure)));
        parts.extend(retry_after_s.map(|wait| format!("server asked to wait {wait} s")));
        parts.extend(call.generation_id.clone());
        return format!("{said}\n{}", parts.join(" \u{b7} "));
    }
    parts.push(format!("{model}{via}"));
    parts.push(duration(call.elapsed_ms));
    parts.extend(
        call.input_tokens
            .map(|tokens| format!("in {}", count(tokens))),
    );
    parts.extend(
        call.output_tokens
            .map(|tokens| format!("out {}", count(tokens))),
    );
    if let CallEnd::Answered {
        on_try: Some(on_try),
        ..
    } = &call.end
    {
        parts.push(format!("recovered on try {on_try}"));
    }
    parts.extend(call.generation_id.clone());
    if call.end == CallEnd::Stopped {
        parts.push("cancelled".to_string());
    }
    let notes = if call.notes { " (compaction)" } else { "" };
    format!("{}{notes}", parts.join(" \u{b7} "))
}

/// The same request as `/trace` lists it, with why the answer ended.
pub(super) fn reported(call: &ModelCall) -> Notice {
    let mut body = format!(
        "provider: {} \u{b7} model: {} \u{b7} {}ms",
        call.provider, call.model, call.elapsed_ms
    );
    let CallEnd::Failed {
        failure,
        retry_after_s,
        ..
    } = &call.end
    else {
        body.push_str(&match &call.end {
            CallEnd::Answered { finish, .. } => format!("\nfinish: {finish}"),
            _ => "\nstopped".to_string(),
        });
        // Only what the provider reported: zero included, an absent count
        // left out.
        let counts: Vec<String> = [("in", call.input_tokens), ("out", call.output_tokens)]
            .into_iter()
            .filter_map(|(name, count)| count.map(|count| format!("{count} {name}")))
            .collect();
        if !counts.is_empty() {
            body.push_str(&format!("\ntokens: {}", counts.join(" \u{b7} ")));
        }
        return Notice::neutral("network", body);
    };
    body.push_str(&format!("\nfailed: {failure}"));
    if let Some(wait) = retry_after_s {
        body.push_str(&format!(" \u{b7} retry after: {wait}s"));
    }
    Notice::warning("network", body)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `full_transcript_metadata.zig`'s own moment, 2024-01-02 03:04:05 UTC: a
    /// test reads its zone from `local_time`'s test zone, UTC.
    const AT: i64 = 1_704_164_645_006;

    #[test]
    fn a_line_shows_its_date_only_on_another_day_than_the_line_above() {
        assert_eq!(clock(AT, None).as_deref(), Some("03:04:05"));
        assert_eq!(dated(AT).as_deref(), Some("Jan 2 03:04:05"));
        let evening = 1_704_236_398_000; // 2024-01-02 22:59:58
        assert_eq!(
            clock(evening, Some(evening - 60_000)).as_deref(),
            Some("22:59:58")
        );
        // An hour and five seconds later it is the next day.
        assert_eq!(
            clock(evening + 3_605_000, Some(evening)).as_deref(),
            Some("Jan 3 00:00:03")
        );
        // The day is the reader's, not UTC's.
        let est = crate::local_time::Zone {
            offset_s: -5 * 3600,
            name: b"EST",
        };
        crate::local_time::with_test_zone(Some(est), || {
            assert_eq!(dated(AT).as_deref(), Some("Jan 1 22:04:05"));
            assert_eq!(
                clock(evening + 3_605_000, Some(evening)).as_deref(),
                Some("19:00:03")
            );
        });
    }

    #[test]
    fn a_moment_no_clock_can_show_has_no_time() {
        for at in [0, -1, crate::local_time::MAX_TIMESTAMP_MS + 1] {
            assert_eq!(clock(at, None), None, "{at}");
            assert_eq!(dated(at), None, "{at}");
        }
        assert!(clock(AT, Some(0)).is_some_and(|time| time == "03:04:05"));
    }

    #[test]
    fn durations_and_counts_read_as_upstreams_do() {
        let said: Vec<String> = [0, 380, 2_140, 41_800, 164_000, 3_780_000]
            .into_iter()
            .map(duration)
            .collect();
        assert_eq!(
            said,
            ["0.0 s", "0.3 s", "2.1 s", "41.8 s", "2m 44s", "1h 3m"]
        );
        let said: Vec<String> = [0, 188, 1_204, 33_542, 1_000_000]
            .into_iter()
            .map(count)
            .collect();
        assert_eq!(said, ["0", "188", "1,204", "33,542", "1,000,000"]);
    }

    fn answered(on_try: Option<u32>) -> ModelCall {
        ModelCall {
            elapsed_ms: 2_140,
            provider: "gateway".to_string(),
            model: "anthropic/claude-opus-4.8".to_string(),
            input_tokens: Some(1_204),
            output_tokens: Some(188),
            end: CallEnd::Answered {
                finish: "stop".to_string(),
                on_try,
            },
            ..ModelCall::default()
        }
    }

    fn failed(resent: Option<(u32, &str)>) -> ModelCall {
        ModelCall {
            input_tokens: None,
            output_tokens: None,
            end: CallEnd::Failed {
                failure: "rate_limited".to_string(),
                detail: Some("HTTP 429 \u{b7} slow down".to_string()),
                retry_after_s: Some(12),
                resent: resent.map(|(on_try, cause)| Resent {
                    on_try,
                    cause: cause.to_string(),
                }),
            },
            ..answered(None)
        }
    }

    #[test]
    fn a_call_that_answered_is_one_line_with_what_is_known_of_it() {
        assert_eq!(
            text(&answered(None)),
            "claude-opus-4.8 \u{b7} 2.1 s \u{b7} in 1,204 \u{b7} out 188"
        );
        assert_eq!(
            text(&ModelCall {
                served_by: Some("bedrock".to_string()),
                generation_id: Some("gen_1".to_string()),
                ..answered(Some(3))
            }),
            "claude-opus-4.8 via bedrock \u{b7} 2.1 s \u{b7} in 1,204 \u{b7} out 188 \u{b7} recovered on try 3 \u{b7} gen_1"
        );
        // A provider that counts nothing, and a compaction's notes.
        assert_eq!(
            text(&ModelCall {
                notes: true,
                input_tokens: None,
                output_tokens: None,
                ..answered(None)
            }),
            "claude-opus-4.8 \u{b7} 2.1 s (compaction)"
        );
        assert_eq!(
            text(&ModelCall {
                end: CallEnd::Stopped,
                input_tokens: None,
                output_tokens: None,
                ..answered(None)
            }),
            "claude-opus-4.8 \u{b7} 2.1 s \u{b7} cancelled"
        );
    }

    #[test]
    fn a_call_that_failed_says_what_failed_and_then_where_it_had_gone() {
        let again = failed(Some((2, "Rate limited")));
        assert_eq!(
            text(&again),
            "Rate limited \u{b7} retrying (try 2)\n\
             gateway \u{b7} claude-opus-4.8 \u{b7} rate limited \u{b7} server asked to wait 12 s"
        );
        assert!(!is_error(&again) && !attaches(&again));
        let last = failed(None);
        assert_eq!(
            text(&last),
            "rate limited\ngateway \u{b7} claude-opus-4.8 \u{b7} server asked to wait 12 s"
        );
        assert!(is_error(&last) && !attaches(&last));
        // A log that does not say which provider it was.
        assert_eq!(
            text(&ModelCall {
                provider: String::new(),
                ..last
            }),
            "rate limited\nclaude-opus-4.8 \u{b7} server asked to wait 12 s"
        );
    }

    #[test]
    fn a_report_says_how_the_request_ended_in_the_providers_own_terms() {
        let report = reported(&failed(Some((2, "Rate limited"))));
        assert_eq!(report.tone, crate::tui::notice::Tone::Warning);
        assert_eq!(
            report.body,
            "provider: gateway \u{b7} model: anthropic/claude-opus-4.8 \u{b7} 2140ms\n\
             failed: rate_limited \u{b7} retry after: 12s"
        );
        let report = reported(&answered(None));
        assert_eq!(report.tone, crate::tui::notice::Tone::Neutral);
        assert_eq!(
            report.body,
            "provider: gateway \u{b7} model: anthropic/claude-opus-4.8 \u{b7} 2140ms\n\
             finish: stop\ntokens: 1204 in \u{b7} 188 out"
        );
    }
}
