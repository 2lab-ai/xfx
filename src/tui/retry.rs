//! The row that says why a turn is not going on: its request failed and goes
//! again by itself, or never left and is the person's to send again.
//!
//! When and how often is the turn's (`crate::agent::machine`'s `step`). What
//! this module is for is that the wait is **said**: a turn that went quiet
//! because its provider is failing looks exactly like one that went quiet
//! because its provider is slow, unless it says so. Upstream replaces the
//! activity row for as long as it lasts -- `⚠ Gateway error · retrying in 2s
//! (try 3)`, the count gone once the request is on its way -- and gives the
//! row back at the answer's first byte (`waitingStatus`, `retryingStatus`,
//! `onResponding`, `vercel-labs/fx@v0.0.21 src/core/recovery/recovery.zig`).
//! What the provider said is on the full transcript ([`record`]).

use std::time::Instant;

use crate::output::{resend_line, Resend};

use super::history::HistoryEntry;
use super::notice::Notice;

/// What the activity row says in place of the turn's own row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Row {
    /// The request failed and goes again.
    Waiting(Waiting),
    /// The last prompt never left, for this reason. The turn is over, and the
    /// prompt -- the line as the composer held it -- is the person's to send
    /// again, edit or let go (`notSentStatus`, in the same file).
    NotSent { cause: String, prompt: HistoryEntry },
}

/// A request waiting to go again, or on its way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Waiting {
    pub(crate) cause: String,
    pub(crate) attempt: u32,
    /// The model is not going to answer ([`Resend::refused`]): another one
    /// chosen now takes this request over.
    pub(crate) wants_model: bool,
    pub(crate) deadline: Instant,
}

impl Row {
    /// The row's text at `now`. The seconds are rounded **up**: a wait of
    /// 250 ms is `in 1s`, not `in 0s`.
    pub(crate) fn label(&self, now: Instant) -> String {
        match self {
            Self::Waiting(waiting) => {
                let left = waiting.deadline.saturating_duration_since(now);
                let line = resend_line(&waiting.cause, left, waiting.attempt);
                let offer = if waiting.wants_model {
                    " \u{b7} /model to use another"
                } else {
                    ""
                };
                format!("\u{26a0} {line}{offer}")
            }
            Self::NotSent { cause, .. } => format!(
                "\u{26a0} Not sent: {cause} \u{b7} Enter to send again, \u{2191} to edit, Esc to stop"
            ),
        }
    }
}

/// The most rows it takes (`max_static_status_activity_rows`,
/// `render_input.zig:406`).
const MAX_ROWS: usize = 3;

/// What the full transcript keeps of one failure: the row's line as the wait
/// began, and the failure in full under it.
pub(crate) fn record(resend: &Resend<'_>) -> Notice {
    let line = resend_line(&resend.cause(), resend.delay, resend.attempt);
    Notice::warning("recovery", format!("{line}\n{}", resend.error))
}

/// `label` on as many rows of `cols` cells as it needs, up to three, as
/// upstream lays out a status row (`wrappedStaticActivityLabel`,
/// `shimmer_runtime.zig:89-149`).
///
/// The first row keeps the label's leading mark and the space after it (`⚠ `,
/// `statusPrefixEnd`); each row after it is indented by that width. Rows break
/// at the last space that fits, or inside a word that does not. A label still
/// too long for the third row puts `...` in front of its tail there: the end
/// says what happens next, which is what the row is for. A label that fits is
/// one row, untouched.
pub(crate) fn wrapped(label: &str, cols: u16) -> Vec<String> {
    let cols = usize::from(cols).max(1);
    if usize::from(super::wrap::width(label)) <= cols {
        return vec![label.to_string()];
    }
    let prefix_end = status_prefix_end(label);
    let prefix = &label[..prefix_end];
    let prefix_width = usize::from(super::wrap::width(prefix));
    let indent = prefix_width.max(1);
    let mut remaining = &label[prefix_end..];
    let mut rows: Vec<String> = Vec::new();
    while !remaining.is_empty() && rows.len() < MAX_ROWS {
        let first = rows.is_empty();
        let lead = if first {
            prefix.to_string()
        } else {
            " ".repeat(indent)
        };
        let lead_width = if first { prefix_width } else { indent };
        let available = cols.saturating_sub(lead_width).max(1);
        let last = rows.len() + 1 == MAX_ROWS;
        if last && usize::from(super::wrap::width(remaining)) > available {
            let marker = match available {
                1 => ".",
                2 => "..",
                _ => "...",
            };
            let content = available.saturating_sub(marker.len());
            rows.push(format!(
                "{lead}{marker}{}",
                suffix_by_width(remaining, content)
            ));
            remaining = "";
        } else {
            let mut chunk = wrap_cut(remaining, available);
            if chunk.is_empty() {
                chunk = super::wrap::first_cluster(remaining).unwrap_or(remaining);
            }
            rows.push(format!("{lead}{chunk}"));
            remaining = remaining[chunk.len()..].trim_start_matches([' ', '\t']);
        }
    }
    rows
}

/// Where a status label's leading mark ends, the space after it included, or
/// zero when it has none (`statusPrefixEnd`, `display_width.zig`).
fn status_prefix_end(label: &str) -> usize {
    let Some(first) = super::wrap::first_cluster(label) else {
        return 0;
    };
    if first.len() >= label.len() {
        return 0;
    }
    if label.as_bytes()[first.len()] == b' ' {
        first.len() + 1
    } else {
        0
    }
}

/// The longest start of `text` that is at most `width` cells.
fn prefix_by_width(text: &str, width: usize) -> &str {
    let mut used = 0usize;
    let mut end = 0usize;
    while let Some(cluster) = super::wrap::first_cluster(&text[end..]) {
        let cells = usize::from(super::wrap::width(cluster));
        if used + cells > width {
            break;
        }
        used += cells;
        end += cluster.len();
    }
    &text[..end]
}

/// The longest end of `text` that is at most `width` cells.
fn suffix_by_width(text: &str, width: usize) -> &str {
    let mut starts = Vec::new();
    let mut at = 0usize;
    while let Some(cluster) = super::wrap::first_cluster(&text[at..]) {
        starts.push((at, usize::from(super::wrap::width(cluster))));
        at += cluster.len();
    }
    let mut used = 0usize;
    let mut start = text.len();
    for (index, cells) in starts.into_iter().rev() {
        if used + cells > width {
            break;
        }
        used += cells;
        start = index;
    }
    &text[start..]
}

/// The start of `text` that fits `width` cells, broken at its last space when
/// there is one past the start (`wrapCutIgnoringAnsi`, `display_width.zig`).
fn wrap_cut(text: &str, width: usize) -> &str {
    let prefix = prefix_by_width(text, width);
    if prefix.len() == text.len() {
        return prefix;
    }
    match prefix.rfind([' ', '\t']) {
        Some(space) if space > 0 => &text[..space],
        _ => prefix,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::gateway::ProviderError;

    fn waiting(cause: &str, wants_model: bool, deadline: Instant) -> Row {
        Row::Waiting(Waiting {
            cause: cause.to_string(),
            attempt: 2,
            wants_model,
            deadline,
        })
    }

    #[test]
    fn the_row_names_the_cause_the_wait_and_the_try() {
        let now = Instant::now();
        let row = waiting("Gateway error", false, now + Duration::from_millis(1_250));
        assert_eq!(
            row.label(now),
            "\u{26a0} Gateway error \u{b7} retrying in 2s (try 2)"
        );
        // Rounded up, and gone once the request is on its way.
        assert_eq!(
            row.label(now + Duration::from_millis(1_249)),
            "\u{26a0} Gateway error \u{b7} retrying in 1s (try 2)"
        );
        assert_eq!(
            row.label(now + Duration::from_millis(1_250)),
            "\u{26a0} Gateway error \u{b7} retrying (try 2)"
        );
    }

    #[test]
    fn a_model_that_keeps_refusing_is_offered_a_way_out() {
        let now = Instant::now();
        assert_eq!(
            waiting("m1 refused: HTTP 429", true, now).label(now),
            "\u{26a0} m1 refused: HTTP 429 \u{b7} retrying (try 2) \u{b7} /model to use another"
        );
    }

    #[test]
    fn a_prompt_that_never_left_says_what_each_key_does() {
        assert_eq!(
            Row::NotSent {
                cause: "no key".to_string(),
                prompt: HistoryEntry::default(),
            }
            .label(Instant::now()),
            "\u{26a0} Not sent: no key \u{b7} Enter to send again, \u{2191} to edit, Esc to stop"
        );
    }

    #[test]
    fn the_full_transcript_keeps_what_the_provider_said() {
        let error = ProviderError::Status {
            subject: crate::gateway::GATEWAY_SUBJECT,
            status: 503,
            body: "busy".to_string(),
            retryable: true,
            retry_after: None,
        };
        let kept = record(&Resend {
            error: &error,
            attempt: 2,
            delay: Duration::from_secs(1),
            refused: None,
        });
        assert_eq!(kept.topic, "recovery");
        assert_eq!(
            kept.body,
            "Gateway error \u{b7} retrying in 1s (try 2)\nthe Gateway returned HTTP 503: busy"
        );
    }

    #[test]
    fn a_label_too_wide_wraps_under_its_mark_as_upstreams_does() {
        // `fx-interrupt-retry-24x80-r0.15`: the label broken at the last space
        // that fits 80 columns, the rest under it two columns in.
        let label = "\u{26a0} Provider unavailable \u{b7} HTTP 500 \u{b7} server_error: upstream \
                     exploded \u{b7} retrying request in 1s";
        assert_eq!(
            wrapped(label, 80),
            [
                "\u{26a0} Provider unavailable \u{b7} HTTP 500 \u{b7} server_error: upstream exploded \u{b7} retrying",
                "  request in 1s",
            ]
        );
        assert_eq!(wrapped(label, 120), [label]);
    }

    #[test]
    fn a_label_longer_than_three_rows_keeps_its_tail() {
        let label = format!(
            "\u{26a0} {} \u{b7} retrying request in 9s",
            "word ".repeat(30)
        );
        let rows = wrapped(&label, 30);
        assert_eq!(rows.len(), 3, "{rows:#?}");
        assert!(rows[0].starts_with("\u{26a0} word"), "{rows:#?}");
        assert!(rows[1].starts_with("  word"), "{rows:#?}");
        assert!(rows[2].starts_with("  ..."), "{rows:#?}");
        assert!(rows[2].ends_with("retrying request in 9s"), "{rows:#?}");
        for row in &rows {
            assert!(usize::from(super::super::wrap::width(row)) <= 30, "{row:?}");
        }
    }
}
